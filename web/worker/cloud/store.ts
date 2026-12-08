// Durable Object SQLite accounting for per-camera E2E encrypted R2 storage.

import type {
	CloudCameraUsage,
	CloudListResponse,
	CloudObjectInfo,
	CloudObjectKind,
} from "../../shared/api.ts";

const DEFAULT_QUOTA_BYTES = 10 * 1024 * 1024 * 1024; // 10 GiB
const MIN_QUOTA_BYTES = 64 * 1024 * 1024; // 64 MiB
const FALLBACK_MAX_QUOTA_BYTES = 512 * 1024 * 1024 * 1024; // 512 GiB

export interface CloudQuotaConfig {
	defaultQuotaMb?: string;
	maxQuotaMb?: string;
}

export interface PutObjectParams {
	camera: string;
	objKey: string;
	bytes: number;
	kind: CloudObjectKind;
	epoch: number;
	startMs: number;
	endMs: number;
	enforceQuota: boolean;
}

export type CommitPutOutcome =
	| { status: "ok"; used_bytes: number; quota_bytes: number }
	| { status: "quota"; used_bytes: number; quota_bytes: number };

interface CloudObjectRow {
	[key: string]: SqlStorageValue;
	obj_key: string;
	bytes: number;
	kind: string;
	epoch: number;
	start_ms: number;
	end_ms: number;
	updated_ms: number;
}

export class CloudStorageStore {
	private initialized = false;
	private readonly sql: SqlStorage;
	private readonly config: CloudQuotaConfig;

	constructor(sql: SqlStorage, config: CloudQuotaConfig) {
		this.sql = sql;
		this.config = config;
	}

	private ensureSchema(): SqlStorage {
		if (!this.initialized) {
			this.sql.exec(`CREATE TABLE IF NOT EXISTS cloud_objects (
				camera TEXT NOT NULL,
				obj_key TEXT NOT NULL,
				bytes INTEGER NOT NULL,
				kind TEXT NOT NULL,
				epoch INTEGER NOT NULL,
				start_ms INTEGER NOT NULL,
				end_ms INTEGER NOT NULL,
				updated_ms INTEGER NOT NULL,
				PRIMARY KEY (camera, obj_key)
			)`);
			this.sql.exec("CREATE INDEX IF NOT EXISTS idx_cloud_objects_cam_start ON cloud_objects (camera, start_ms)");
			this.sql.exec(`CREATE TABLE IF NOT EXISTS cloud_quotas (
				camera TEXT PRIMARY KEY,
				quota_bytes INTEGER NOT NULL,
				updated_ms INTEGER NOT NULL
			)`);
			this.initialized = true;
		}
		return this.sql;
	}

	private defaultQuotaBytes(): number {
		const mb = Number(this.config.defaultQuotaMb);
		return Number.isFinite(mb) && mb > 0 ? Math.floor(mb * 1024 * 1024) : DEFAULT_QUOTA_BYTES;
	}

	private maxQuotaBytes(): number {
		const mb = Number(this.config.maxQuotaMb);
		return Number.isFinite(mb) && mb > 0 ? Math.floor(mb * 1024 * 1024) : FALLBACK_MAX_QUOTA_BYTES;
	}

	getQuotaBytes(camera: string): number {
		const rows = this.ensureSchema()
			.exec<{ quota_bytes: number }>("SELECT quota_bytes FROM cloud_quotas WHERE camera = ?", camera)
			.toArray();
		return rows[0]?.quota_bytes ?? this.defaultQuotaBytes();
	}

	getUsedBytes(camera: string): number {
		const row = this.ensureSchema()
			.exec<{ total: number | null }>("SELECT COALESCE(SUM(bytes), 0) AS total FROM cloud_objects WHERE camera = ?", camera)
			.one();
		return row.total ?? 0;
	}

	/** Update a camera's cloud storage cap (clamped to server min/max). */
	setQuota(camera: string, requestedBytes: number): { quota_bytes: number; used_bytes: number } {
		const clamped = Math.max(MIN_QUOTA_BYTES, Math.min(Math.floor(requestedBytes), this.maxQuotaBytes()));
		this.ensureSchema().exec(
			"INSERT OR REPLACE INTO cloud_quotas (camera, quota_bytes, updated_ms) VALUES (?, ?, ?)",
			camera,
			clamped,
			Date.now(),
		);
		return { quota_bytes: clamped, used_bytes: this.getUsedBytes(camera) };
	}

	/** Check whether uploading `bytes` for `(camera, objKey)` fits within the camera's quota. */
	canPut(camera: string, objKey: string, bytes: number): { ok: boolean; used_bytes: number; quota_bytes: number } {
		const sql = this.ensureSchema();
		const used = this.getUsedBytes(camera);
		const quota = this.getQuotaBytes(camera);
		const existing =
			sql.exec<{ bytes: number }>("SELECT bytes FROM cloud_objects WHERE camera = ? AND obj_key = ?", camera, objKey).toArray()[0]
				?.bytes ?? 0;
		const projected = Math.max(0, used - existing) + Math.max(0, Math.floor(bytes));
		return { ok: projected <= quota, used_bytes: used, quota_bytes: quota };
	}

	/** Enforce quota (when `enforceQuota`) and record an uploaded R2 object. */
	commitPut(params: PutObjectParams): CommitPutOutcome {
		const sql = this.ensureSchema();
		const size = Math.max(0, Math.floor(params.bytes));
		const quota = this.getQuotaBytes(params.camera);

		if (params.enforceQuota) {
			const check = this.canPut(params.camera, params.objKey, size);
			if (!check.ok) {
				return { status: "quota", used_bytes: check.used_bytes, quota_bytes: check.quota_bytes };
			}
		}

		sql.exec(
			`INSERT OR REPLACE INTO cloud_objects (camera, obj_key, bytes, kind, epoch, start_ms, end_ms, updated_ms)
			 VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
			params.camera,
			params.objKey,
			size,
			params.kind,
			Math.max(0, Math.floor(params.epoch)),
			Math.max(0, Math.floor(params.startMs)),
			Math.max(0, Math.floor(params.endMs)),
			Date.now(),
		);
		return { status: "ok", used_bytes: this.getUsedBytes(params.camera), quota_bytes: quota };
	}

	/** Remove deleted R2 objects from accounting and return updated totals. */
	recordDelete(camera: string, objKeys: string[]): { deleted: number; used_bytes: number; quota_bytes: number } {
		const sql = this.ensureSchema();
		let deleted = 0;
		for (const key of objKeys) {
			const exists = sql.exec("SELECT 1 FROM cloud_objects WHERE camera = ? AND obj_key = ?", camera, key).toArray().length > 0;
			if (exists) {
				sql.exec("DELETE FROM cloud_objects WHERE camera = ? AND obj_key = ?", camera, key);
				deleted++;
			}
		}
		return { deleted, used_bytes: this.getUsedBytes(camera), quota_bytes: this.getQuotaBytes(camera) };
	}

	/** List tracked cloud objects for `camera`, optionally filtered by key prefix. */
	listObjects(camera: string, prefix = "", limit = 2000): CloudListResponse {
		const sql = this.ensureSchema();
		const cap = Math.max(1, Math.min(limit, 5000));
		const rows = prefix
			? sql
					.exec<CloudObjectRow>(
						`SELECT obj_key, bytes, kind, epoch, start_ms, end_ms, updated_ms
						 FROM cloud_objects WHERE camera = ? AND obj_key LIKE ? ORDER BY start_ms ASC, obj_key ASC LIMIT ?`,
						camera,
						`${prefix.replace(/[%_]/g, "")}%`,
						cap,
					)
					.toArray()
			: sql
					.exec<CloudObjectRow>(
						`SELECT obj_key, bytes, kind, epoch, start_ms, end_ms, updated_ms
						 FROM cloud_objects WHERE camera = ? ORDER BY start_ms ASC, obj_key ASC LIMIT ?`,
						camera,
						cap,
					)
					.toArray();

		const objects: CloudObjectInfo[] = rows.map((row) => ({
			key: row.obj_key,
			bytes: row.bytes,
			kind: row.kind as CloudObjectKind,
			epoch: row.epoch,
			start_ms: row.start_ms,
			end_ms: row.end_ms,
			updated_ms: row.updated_ms,
		}));

		return { objects, used_bytes: this.getUsedBytes(camera), quota_bytes: this.getQuotaBytes(camera) };
	}

	/** Authoritative cloud storage summary for a single camera. */
	cameraUsage(camera: string): CloudCameraUsage {
		const sql = this.ensureSchema();
		const agg = sql
			.exec<{ used: number | null; objs: number }>(
				"SELECT COALESCE(SUM(bytes), 0) AS used, COUNT(*) AS objs FROM cloud_objects WHERE camera = ?",
				camera,
			)
			.one();
		const segs = sql
			.exec<{ cnt: number; oldest: number | null; newest: number | null }>(
				"SELECT COUNT(*) AS cnt, MIN(start_ms) AS oldest, MAX(end_ms) AS newest FROM cloud_objects WHERE camera = ? AND kind = 'seg'",
				camera,
			)
			.one();

		return {
			camera,
			used_bytes: agg.used ?? 0,
			quota_bytes: this.getQuotaBytes(camera),
			object_count: agg.objs ?? 0,
			segment_count: segs.cnt ?? 0,
			oldest_ms: segs.cnt > 0 ? segs.oldest : null,
			newest_ms: segs.cnt > 0 ? segs.newest : null,
		};
	}
}
