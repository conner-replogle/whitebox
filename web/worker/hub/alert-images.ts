import { fromBase64Url } from "../lib/base64.ts";
import { KeyedRateLimiter } from "../lib/rate-limit.ts";
import {
	ALERT_IMAGE_BYTES,
	ALERT_IMAGE_FETCHES_PER_IP,
	ALERT_IMAGE_ID_PATTERN,
	ALERT_IMAGE_TTL_MS,
	ALERT_IMAGES_HELD,
	ALERT_IMAGES_PER_MINUTE,
	BASE64URL_PATTERN,
	clientKey,
	MINUTE_MS,
} from "./types.ts";

export type StoreAlertImageResult = { ok: true; expiresAt: number } | { ok: false; message: string };

/**
 * Temporary SQLite store for sealed alert thumbnails attached to push notifications.
 * Every blob is fixed-size, rate-limited per camera, capped per camera, and expired via DO alarms.
 */
export class AlertImageStore {
	private initialized = false;
	private readonly sql: SqlStorage;
	private readonly cameraUploads = new KeyedRateLimiter(MINUTE_MS, ALERT_IMAGES_PER_MINUTE);
	private readonly clientFetches = new KeyedRateLimiter(MINUTE_MS, ALERT_IMAGE_FETCHES_PER_IP);

	constructor(sql: SqlStorage) {
		this.sql = sql;
	}

	private ensureSchema(): SqlStorage {
		if (!this.initialized) {
			this.sql.exec(
				"CREATE TABLE IF NOT EXISTS alert_images (id TEXT PRIMARY KEY, camera TEXT NOT NULL, data BLOB NOT NULL, expires INTEGER NOT NULL)",
			);
			this.initialized = true;
		}
		return this.sql;
	}

	/** Validate and store a camera's sealed alert picture. */
	store(camera: string, imageId: unknown, blob: unknown, now = Date.now()): StoreAlertImageResult {
		if (
			typeof imageId !== "string" ||
			!ALERT_IMAGE_ID_PATTERN.test(imageId) ||
			typeof blob !== "string" ||
			!BASE64URL_PATTERN.test(blob)
		) {
			return { ok: false, message: "bad alert image" };
		}

		const data = fromBase64Url(blob);
		if (data.byteLength !== ALERT_IMAGE_BYTES) {
			return { ok: false, message: "alert image has the wrong size" };
		}

		if (!this.cameraUploads.allow(camera, now)) {
			return { ok: false, message: "too many alert images" };
		}

		const expiresAt = now + ALERT_IMAGE_TTL_MS;
		const sql = this.ensureSchema();
		sql.exec("DELETE FROM alert_images WHERE expires < ?", now);
		sql.exec(
			"INSERT OR REPLACE INTO alert_images (id, camera, data, expires) VALUES (?, ?, ?, ?)",
			imageId,
			camera,
			data.buffer,
			expiresAt,
		);
		sql.exec(
			"DELETE FROM alert_images WHERE camera = ? AND id NOT IN (SELECT id FROM alert_images WHERE camera = ? ORDER BY expires DESC LIMIT ?)",
			camera,
			camera,
			ALERT_IMAGES_HELD,
		);
		return { ok: true, expiresAt };
	}

	/** Fetch a sealed alert image by id; returns 429 on rate limit or null if missing/expired. */
	fetch(camera: string, imageId: string, ip: string, now = Date.now()): ArrayBuffer | null | 429 {
		if (!ALERT_IMAGE_ID_PATTERN.test(imageId)) return null;
		if (!this.clientFetches.allow(clientKey(ip), now)) return 429;

		const rows = this.ensureSchema()
			.exec<{ data: ArrayBuffer }>(
				"SELECT data FROM alert_images WHERE id = ? AND camera = ? AND expires >= ?",
				imageId,
				camera,
				now,
			)
			.toArray();
		return rows[0]?.data ?? null;
	}

	/** Delete expired alert images and return the earliest remaining expiry (or Infinity). */
	purgeExpired(now = Date.now()): number {
		const sql = this.ensureSchema();
		sql.exec("DELETE FROM alert_images WHERE expires < ?", now);
		const row = sql.exec<{ e: number | null }>("SELECT MIN(expires) AS e FROM alert_images").one();
		return row.e ?? Number.POSITIVE_INFINITY;
	}
}
