import { DurableObject } from "cloudflare:workers";
import type { CameraPresence, HubDevice, HubFrame, HubMsg } from "../../proto/ts";
import { type ApnsEnv, sendPush } from "./apns";
import { fromB64u, MAX_SKEW_MS, type Purpose, verifyCameraToken, verifyDeviceToken } from "./auth";

// One Hub per location. Cameras, paired devices and guests attach over the
// WebSocket Hibernation API: the object sleeps between messages, keepalive
// pings are answered at the edge (auto-response) without waking it, and all
// per-socket state lives in socket attachments, so nothing is lost across
// hibernation. Clients also send an occasional ping *with an id*: it bypasses
// the edge auto-response, so it wakes this object — which is when an old
// version discovers it was redeployed and drops its sockets (checkGeneration).
//
// Protocol: crates/wb-proto (whitebox.v2) and docs/security.md. The hub is
// an untrusted relay: everything between a device and a camera is a sealed
// box it can neither read nor forge. It only routes by `to`, always stamps
// `from`, and keeps strangers off: a device socket needs a token signed by a
// key in the camera's registry (published by the camera), and guests (pairing
// or asking to join) are few, short-lived and may only send sealed boxes.

export const VERSION = 2;
export const SUBPROTOCOL = "whitebox.v2";
// Must equal wb_proto::PING_TEXT / PONG_TEXT byte for byte (auto-response).
export const PING_TEXT = '{"v":2,"type":"ping"}';
export const PONG_TEXT = '{"v":2,"type":"pong"}';

export type Kind = "camera" | "device" | "guest";
interface Attachment {
	kind: Kind;
	id: string;
	client?: string;
	/** Guests: when the socket must close (ms), and frames sent so far. */
	expires?: number;
	frames?: number;
	/** Guests mid-setup: the rendezvous they wait at. */
	rv?: string;
	/** Guests: the client's address (IPv4, or IPv6 /64), for per-client limits. */
	ip?: string;
	/** Devices and invite guests: the one camera they may address. */
	camera?: string;
}

// Guests need no credentials, so they are what a stranger can use to make the
// camera work (it must open every box it gets). They are bounded here, and
// the camera has its own budget. Setup guests (at a rendezvous) and invite
// guests have separate slots: neither can push the other out.
const GUEST_MAX = 8;
const RV_GUEST_MAX = 8;
const GUEST_MAX_PER_IP = 2;
const GUEST_TTL_MS = 3 * 60 * 1000;
const GUEST_MAX_FRAMES = 16;
/** New guest sockets per minute: per client address, and in all. */
const GUEST_CONNECTS_PER_IP = 6;
const GUEST_CONNECTS_TOTAL = 60;
const MINUTE_MS = 60 * 1000;
/** Camera sign-ins per minute, per client address and in all. A camera
 * identity costs nothing to make, so these keep a flood of made-up cameras
 * from crowding the hub. A real camera reconnects with backoff. */
const CAMERA_CONNECTS_PER_IP = 10;
const CAMERA_CONNECTS_TOTAL = 120;
/** Push alerts a camera may ask for per minute (it sends at most one per
 * phone a minute itself). */
const PUSHES_PER_MINUTE = 30;
/** Largest frame relayed. Sealed SDP is a few KiB. */
export const MAX_FRAME = 64 * 1024;

/** Alert pictures (sealed for the alerted phones; docs/security.md, "Push
 * alerts"): every blob is the same size, kept this long (alerts expire after
 * 5 minutes), at most this many a minute and this many held per camera. */
const ALERT_IMAGE_BYTES = 12 + 40 * 1024 + 16;
const ALERT_IMAGE_TTL_MS = 10 * MINUTE_MS;
const ALERT_IMAGES_PER_MINUTE = 10;
const ALERT_IMAGES_HELD = 20;
/** Picture fetches per client address per minute (the id is the only key). */
const ALERT_IMAGE_FETCHES_PER_IP = 60;

/** Presence reports per device per hour (a geofence crossing sends one per camera). */
const PRESENCE_PER_HOUR = 30;
const HOUR_MS = 60 * MINUTE_MS;

const tagOf = (kind: Kind, id: string) => `${kind}:${id}`;
const presenceKey = (camera: string, device: string) => `presence:${camera}:${device}`;
const registryKey = (camera: string) => `devices:${camera}`;
const guestsKey = (camera: string) => `guests:${camera}`;

/** Per-client key: the IPv4 address, or the /64 of an IPv6 one. */
export function clientKey(ip: string): string {
	if (!ip.includes(":")) return ip;
	return ip.split(":").slice(0, 4).join(":") + "::/64";
}

interface HubEnv extends ApnsEnv {
	CF_VERSION: WorkerVersionMetadata;
}

export class Hub extends DurableObject<HubEnv> {
	/** Recent guest connects (ms), per client key and in all. In memory: the
	 * object only hibernates when idle, and then the window has passed anyway. */
	private guestConnects = new Map<string, number[]>();
	private allGuestConnects: number[] = [];
	/** Recent camera sign-ins (ms), per client key and in all. */
	private cameraConnects = new Map<string, number[]>();
	private allCameraConnects: number[] = [];
	/** Whether each camera is expecting a guest (`guests` from the camera). */
	private guestsOpen = new Map<string, boolean>();
	/** Recent pushes (ms) per camera. */
	private pushes = new Map<string, number[]>();
	/** Recent presence reports (ms) per device. */
	private presences = new Map<string, number[]>();
	/** Recent alert pictures (ms) per camera, and fetches per client key. */
	private alertImages = new Map<string, number[]>();
	private alertImageFetches = new Map<string, number[]>();

	constructor(ctx: DurableObjectState, env: HubEnv) {
		super(ctx, env);
		this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair(PING_TEXT, PONG_TEXT));
		// Announce this deployment (newest timestamp wins), or step aside if
		// a newer one already took over.
		this.ctx.blockConcurrencyWhile(() => this.checkGeneration());
	}

	/**
	 * Rollover. During a deploy, sockets accepted by the old version can stay
	 * attached to it (the edge keeps auto-answering their pings) while new
	 * clients reach the new version — a split brain. The newest version
	 * records itself in storage; an old instance that wakes and finds a newer
	 * record closes all its sockets (1012) so their clients reconnect to the
	 * new version. Clients' occasional id-pings guarantee such a wake-up.
	 */
	private async checkGeneration(): Promise<boolean> {
		const mine = { id: this.env.CF_VERSION.id, at: Date.parse(this.env.CF_VERSION.timestamp) || 0 };
		const current = await this.ctx.storage.get<{ id: string; at: number }>("generation");
		if (!current || mine.at > current.at) {
			await this.ctx.storage.put("generation", mine);
			return true;
		}
		if (current.id === mine.id) return true;
		const sockets = this.ctx.getWebSockets();
		console.log(`hub: superseded by ${current.id}; closing ${sockets.length} sockets`);
		for (const ws of sockets) {
			try {
				ws.close(1012, "service restart: redeployed");
			} catch {}
		}
		return false;
	}

	/** The device id a token proves, if its key is in `camera`'s registry,
	 * it is for this camera and endpoint, and its nonce is new. */
	async verifyDevice(camera: string, token: string, purpose: Purpose): Promise<string | null> {
		if (!camera) return null;
		const registry = (await this.ctx.storage.get<HubDevice[]>(registryKey(camera))) ?? [];
		const v = await verifyDeviceToken(token, camera, purpose, (id) => registry.find((d) => d.id === id)?.sig_pub ?? null);
		if (!v || !this.useNonce(v.nonce, v.t)) return null;
		return v.device;
	}

	/** The camera a sign-in token proves (its identity id), if its nonce is new. */
	private async verifyCamera(token: string): Promise<string | null> {
		const v = await verifyCameraToken(token);
		if (!v || !this.useNonce(v.nonce, v.t)) return null;
		return v.camera;
	}

	/** One use per token: remember its nonce for as long as its time is
	 * valid. False if it was used already. */
	private useNonce(nonce: string, t: number): boolean {
		const sql = this.ctx.storage.sql;
		sql.exec("CREATE TABLE IF NOT EXISTS token_nonces (n TEXT PRIMARY KEY, expires INTEGER NOT NULL)");
		sql.exec("DELETE FROM token_nonces WHERE expires < ?", Date.now());
		if (sql.exec("SELECT 1 FROM token_nonces WHERE n = ?", nonce).toArray().length > 0) return false;
		sql.exec("INSERT INTO token_nonces (n, expires) VALUES (?, ?)", nonce, t + MAX_SKEW_MS);
		return true;
	}

	async fetch(req: Request): Promise<Response> {
		const kind = req.headers.get("X-Entity-Kind") as Kind | null;
		let id = req.headers.get("X-Entity-Id") ?? "";
		const camera = req.headers.get("X-Camera") ?? "";
		let attachment: Attachment;
		switch (kind) {
			case "camera": {
				const token = req.headers.get("X-Camera-Token");
				if (token !== null) {
					const ip = clientKey(req.headers.get("X-Client-IP") ?? "");
					if (!this.allowConnect(this.cameraConnects, this.allCameraConnects, ip, CAMERA_CONNECTS_PER_IP, CAMERA_CONNECTS_TOTAL, Date.now())) {
						return new Response("too many requests", { status: 429 });
					}
					const camera = await this.verifyCamera(token);
					if (!camera) return new Response("unauthorized", { status: 401 });
					id = camera;
				}
				if (!id) return new Response("bad entity", { status: 400 });
				// A camera reconnecting replaces its previous socket.
				for (const old of this.ctx.getWebSockets(tagOf("camera", id))) old.close(4000, "replaced");
				attachment = { kind, id };
				break;
			}
			case "device": {
				const device = await this.verifyDevice(camera, req.headers.get("X-Device-Token") ?? "", "ws");
				if (!device) return new Response("unauthorized", { status: 401 });
				id = device;
				for (const old of this.ctx.getWebSockets(tagOf("device", id))) old.close(4000, "replaced");
				attachment = { kind, id, camera };
				break;
			}
			case "guest": {
				id = `g-${crypto.randomUUID()}`;
				// A phone mid-setup waits at the rendezvous its setup code names.
				const rv = req.headers.get("X-Rendezvous");
				const ip = clientKey(req.headers.get("X-Client-IP") ?? "");
				const now = Date.now();
				if (!this.allowConnect(this.guestConnects, this.allGuestConnects, ip, GUEST_CONNECTS_PER_IP, GUEST_CONNECTS_TOTAL, now)) {
					return new Response("too many requests", { status: 429 });
				}
				// An invite guest (joining) is only useful while the camera
				// expects one. A setup guest connects before the camera has
				// read its code, so it is always let in (its boxes are
				// dropped until the camera expects a claim).
				if (!rv && !(await this.isGuestsOpen(camera))) {
					return new Response("the camera isn't expecting anyone to join", { status: 403 });
				}
				const pool = this.ctx.getWebSockets("guest").filter((ws) => !!(ws.deserializeAttachment() as Attachment).rv === !!rv);
				// One client may hold only a few: its oldest makes room.
				const mine = pool.filter((ws) => (ws.deserializeAttachment() as Attachment).ip === ip);
				for (const old of mine.slice(0, Math.max(0, mine.length - GUEST_MAX_PER_IP + 1))) {
					try {
						old.close(4008, "too many guests from this address");
					} catch {}
				}
				// Others' guests are never pushed out: when full, refuse.
				if (pool.length - Math.max(0, mine.length - GUEST_MAX_PER_IP + 1) >= (rv ? RV_GUEST_MAX : GUEST_MAX)) {
					return new Response("too many guests; try again shortly", { status: 503 });
				}
				// A setup guest doesn't know its camera's hub id until the hello.
				attachment = { kind, id, expires: now + GUEST_TTL_MS, frames: 0, ip, ...(rv ? { rv } : { camera }) };
				const alarm = await this.ctx.storage.getAlarm();
				if (alarm == null || alarm > attachment.expires!) await this.ctx.storage.setAlarm(attachment.expires!);
				break;
			}
			default:
				return new Response("bad entity", { status: 400 });
		}

		const [client, server] = Object.values(new WebSocketPair());
		const tags = [tagOf(attachment.kind, id), attachment.kind];
		if (attachment.rv) tags.push(`rv:${attachment.rv}`);
		this.ctx.acceptWebSocket(server, tags);
		server.serializeAttachment(attachment);

		// The build of *this object instance*: during a rollout a new Worker can
		// still hand sockets to an old-version object, which is then evicted.
		this.send(server, { type: "welcome", peer_id: id, server: "whitebox-cloud", build: this.env.CF_VERSION.id });
		if (attachment.kind === "camera") {
			this.broadcastCameras();
			// Each phone's latest presence, in case the camera missed it.
			const stored = await this.ctx.storage.list<string>({ prefix: `presence:${id}:` });
			for (const [key, blob] of stored) {
				this.send(server, { type: "presence", device: key.slice(`presence:${id}:`.length), blob });
			}
		} else this.send(server, { type: "cameras", cameras: this.cameraList() }, "hub");

		return new Response(null, { status: 101, webSocket: client, headers: { "Sec-WebSocket-Protocol": SUBPROTOCOL } });
	}

	/** Count a connect (guest or camera sign-in); false if over the
	 * per-client or total rate for the last minute. `all` is pruned in place. */
	private allowConnect(byIp: Map<string, number[]>, all: number[], ip: string, perIp: number, total: number, now: number): boolean {
		const since = now - MINUTE_MS;
		const recent = all.filter((t) => t > since);
		all.splice(0, all.length, ...recent);
		const mine = (byIp.get(ip) ?? []).filter((t) => t > since);
		if (byIp.size > 1000) {
			for (const [k, v] of byIp) if (!v.some((t) => t > since)) byIp.delete(k);
		}
		if (mine.length >= perIp || all.length >= total) {
			byIp.set(ip, mine);
			return false;
		}
		mine.push(now);
		byIp.set(ip, mine);
		all.push(now);
		return true;
	}

	private async isGuestsOpen(camera: string): Promise<boolean> {
		if (!camera) return false;
		const known = this.guestsOpen.get(camera);
		if (known !== undefined) return known;
		const stored = (await this.ctx.storage.get<boolean>(guestsKey(camera))) ?? false;
		this.guestsOpen.set(camera, stored);
		return stored;
	}

	private imagesTable() {
		const sql = this.ctx.storage.sql;
		sql.exec("CREATE TABLE IF NOT EXISTS alert_images (id TEXT PRIMARY KEY, camera TEXT NOT NULL, data BLOB NOT NULL, expires INTEGER NOT NULL)");
		return sql;
	}

	/** Earliest alert picture expiry, if any are held. */
	private nextImageExpiry(): number {
		const row = this.imagesTable().exec<{ e: number | null }>("SELECT MIN(expires) AS e FROM alert_images").one();
		return row.e ?? Infinity;
	}

	/** A camera's sealed alert picture, kept until its alerts are stale. */
	private async storeAlertImage(ws: WebSocket, camera: string, image: unknown, blob: unknown) {
		if (typeof image !== "string" || !/^[A-Za-z0-9_-]{22}$/.test(image) || typeof blob !== "string" || !/^[A-Za-z0-9_-]+$/.test(blob)) {
			return this.error(ws, "bad_request", "bad alert image");
		}
		const data = fromB64u(blob);
		if (data.byteLength !== ALERT_IMAGE_BYTES) return this.error(ws, "bad_request", "alert image has the wrong size");
		const now = Date.now();
		const recent = (this.alertImages.get(camera) ?? []).filter((t) => t > now - MINUTE_MS);
		if (recent.length >= ALERT_IMAGES_PER_MINUTE) return this.error(ws, "bad_request", "too many alert images");
		recent.push(now);
		this.alertImages.set(camera, recent);
		const sql = this.imagesTable();
		sql.exec("DELETE FROM alert_images WHERE expires < ?", now);
		sql.exec("INSERT OR REPLACE INTO alert_images (id, camera, data, expires) VALUES (?, ?, ?, ?)", image, camera, data.buffer, now + ALERT_IMAGE_TTL_MS);
		sql.exec(
			"DELETE FROM alert_images WHERE camera = ? AND id NOT IN (SELECT id FROM alert_images WHERE camera = ? ORDER BY expires DESC LIMIT ?)",
			camera,
			camera,
			ALERT_IMAGES_HELD,
		);
		const alarm = await this.ctx.storage.getAlarm();
		const expires = now + ALERT_IMAGE_TTL_MS;
		if (alarm == null || alarm > expires) await this.ctx.storage.setAlarm(expires);
	}

	/** `GET /api/alert-image`: a sealed alert picture by its id (only the
	 * alerted phones hold the key). `null` if unknown or expired; 429 when a
	 * client asks too often. */
	async alertImage(camera: string, image: string, ip: string): Promise<ArrayBuffer | null | 429> {
		if (!/^[A-Za-z0-9_-]{22}$/.test(image)) return null;
		const now = Date.now();
		const who = clientKey(ip);
		const recent = (this.alertImageFetches.get(who) ?? []).filter((t) => t > now - MINUTE_MS);
		if (recent.length >= ALERT_IMAGE_FETCHES_PER_IP) return 429;
		recent.push(now);
		this.alertImageFetches.set(who, recent);
		const rows = this.imagesTable()
			.exec<{ data: ArrayBuffer }>("SELECT data FROM alert_images WHERE id = ? AND camera = ? AND expires >= ?", image, camera, now)
			.toArray();
		return rows[0]?.data ?? null;
	}

	/** Close guests past their time; drop stale alert pictures. */
	async alarm() {
		const now = Date.now();
		this.imagesTable().exec("DELETE FROM alert_images WHERE expires < ?", now);
		let next = this.nextImageExpiry();
		for (const ws of this.ctx.getWebSockets("guest")) {
			const a = ws.deserializeAttachment() as Attachment;
			if ((a.expires ?? 0) <= now) {
				try {
					ws.close(4008, "guest time is up");
				} catch {}
			} else next = Math.min(next, a.expires!);
		}
		if (next !== Infinity) await this.ctx.storage.setAlarm(next);
	}

	async webSocketMessage(ws: WebSocket, raw: string | ArrayBuffer) {
		if (!(await this.checkGeneration())) return; // superseded: sockets are closing
		const me = ws.deserializeAttachment() as Attachment;
		// Every guest frame counts, well-formed or not.
		if (me.kind === "guest") {
			me.frames = (me.frames ?? 0) + 1;
			ws.serializeAttachment(me);
			if (me.frames > GUEST_MAX_FRAMES || (me.expires ?? 0) < Date.now()) {
				try {
					ws.close(4008, "guest limit reached");
				} catch {}
				return;
			}
		}
		const size = typeof raw === "string" ? raw.length : raw.byteLength;
		if (size > MAX_FRAME) {
			try {
				ws.close(1009, "frame too large");
			} catch {}
			return;
		}
		let frame: HubFrame;
		try {
			frame = JSON.parse(typeof raw === "string" ? raw : new TextDecoder().decode(raw));
		} catch {
			return this.error(ws, "bad_request", "not JSON");
		}
		if (frame?.v !== VERSION) return this.error(ws, "unsupported_version", `hub speaks v${VERSION}`);
		// Guests may say hello, ping, and send sealed boxes; nothing else.
		if (me.kind === "guest" && !["hello", "ping", "pong", "sealed"].includes(frame.type)) {
			return this.error(ws, "unauthorized", `guests may not send ${frame.type}`);
		}

		switch (frame.type) {
			case "hello":
				ws.serializeAttachment({ ...me, client: frame.client } satisfies Attachment);
				if (me.kind === "camera") this.broadcastCameras();
				return;
			case "ping":
				// A ping with an `id` doesn't match the edge auto-response, so it
				// proves this object (not just the runtime) still holds the socket.
				// Clients use it to detect sockets orphaned by a deploy.
				return this.send(ws, { type: "pong" }, undefined, frame.id ?? undefined);
			case "pong":
				return;
			case "devices":
				if (me.kind !== "camera") return this.error(ws, "unauthorized", "only a camera publishes devices");
				return this.setRegistry(me.id, frame.devices);
			case "guests":
				if (me.kind !== "camera") return this.error(ws, "unauthorized", "only a camera opens to guests");
				this.guestsOpen.set(me.id, frame.open === true);
				await this.ctx.storage.put(guestsKey(me.id), frame.open === true);
				return;
			case "setup_hello": {
				// Camera → the phone waiting at a setup rendezvous (opaque to us).
				if (me.kind !== "camera") return this.error(ws, "unauthorized", "only a camera says setup hello");
				const to = frame.to ?? "";
				if (!/^rv:[A-Za-z0-9_-]{8,32}$/.test(to)) return this.error(ws, "bad_request", "bad rendezvous");
				const out = JSON.stringify({ v: VERSION, type: "setup_hello", to, from: me.id, hello: frame.hello });
				for (const t of this.ctx.getWebSockets(to)) {
					try {
						t.send(out);
					} catch {}
				}
				return;
			}
			case "push":
				if (me.kind !== "camera") return this.error(ws, "unauthorized", "only a camera sends push alerts");
				return this.push(ws, me.id, frame);
			case "alert_image":
				if (me.kind !== "camera") return this.error(ws, "unauthorized", "only a camera sends alert images");
				return this.storeAlertImage(ws, me.id, frame.image, frame.blob);
			case "sealed":
				break;
			default:
				return this.error(ws, "bad_request", `${frame.type} is not relayed`);
		}

		// Sealed boxes are routed. Devices and guests may only address a camera;
		// a camera addresses one device or guest.
		const to = frame.to;
		if (!to) return this.error(ws, "bad_request", "missing `to`");
		// A device (or invite guest) talks only to the camera it connected for.
		if (me.kind !== "camera" && me.camera !== undefined && to !== me.camera) {
			return this.error(ws, "unauthorized", "not your camera");
		}
		// A guest's box would make the camera do an ECDH: pass it on only
		// while the camera expects a guest.
		if (me.kind === "guest" && !(await this.isGuestsOpen(to))) {
			return this.error(ws, "unauthorized", "the camera isn't expecting a guest");
		}
		const out = JSON.stringify({ v: VERSION, type: "sealed", to, from: me.id, enc: frame.enc, ct: frame.ct });
		const targets =
			me.kind === "camera"
				? [...this.ctx.getWebSockets(tagOf("device", to)), ...this.ctx.getWebSockets(tagOf("guest", to))]
				: this.ctx.getWebSockets(tagOf("camera", to));
		if (targets.length === 0 && me.kind !== "camera") {
			return this.send(ws, { type: "error", code: "camera_offline", message: `${to} is offline` });
		}
		for (const t of targets) {
			try {
				t.send(out);
			} catch {}
		}
	}

	/** A phone's presence report (`POST /api/presence`): sealed for the camera,
	 * so we only check it comes from one of the camera's devices, keep the
	 * latest, and pass it on. Returns an HTTP status. */
	async presence(camera: string, device: string, blob: string): Promise<204 | 400 | 404 | 429> {
		if (!camera || !/^[A-Za-z0-9_-]{8,700}$/.test(blob)) return 400;
		const registry = (await this.ctx.storage.get<HubDevice[]>(registryKey(camera))) ?? [];
		if (!registry.some((d) => d.id === device)) return 404;
		const now = Date.now();
		const recent = (this.presences.get(device) ?? []).filter((t) => t > now - HOUR_MS);
		if (recent.length >= PRESENCE_PER_HOUR) return 429;
		recent.push(now);
		this.presences.set(device, recent);
		await this.ctx.storage.put(presenceKey(camera, device), blob);
		for (const ws of this.ctx.getWebSockets(tagOf("camera", camera))) this.send(ws, { type: "presence", device, blob });
		return 204;
	}

	/** A camera asks for a push alert to one of its paired devices. The note
	 * is sealed for the phone; we only hand it to Apple. */
	private async push(ws: WebSocket, camera: string, frame: Extract<HubFrame, { type: "push" }>) {
		const device = frame.to ?? "";
		const fail = (status: number, reason: string, gone = false) =>
			this.send(ws, { type: "push_failed", device, status, reason, gone });
		const registry = (await this.ctx.storage.get<HubDevice[]>(registryKey(camera))) ?? [];
		if (!registry.some((d) => d.id === device)) return fail(0, "not one of this camera's devices");
		if (!/^[0-9a-fA-F]{32,200}$/.test(frame.token ?? "") || (frame.env !== "sandbox" && frame.env !== "production")) {
			return fail(0, "bad token");
		}
		if (typeof frame.payload !== "string" || frame.payload.length > 2048 || typeof frame.camera !== "string" || frame.camera.length > 64) {
			return fail(0, "bad payload");
		}
		const now = Date.now();
		const recent = (this.pushes.get(camera) ?? []).filter((t) => t > now - MINUTE_MS);
		if (recent.length >= PUSHES_PER_MINUTE) return fail(429, "too many pushes");
		recent.push(now);
		this.pushes.set(camera, recent);
		const r = await sendPush(this.env, { token: frame.token, env: frame.env, camera: frame.camera, payload: frame.payload });
		if (!r.ok) {
			console.warn(`push to ${device}: ${r.status} ${r.reason}`);
			fail(r.status, r.reason, r.gone);
		}
	}

	/** Store a camera's registry and drop the sockets of devices no longer in it. */
	private async setRegistry(camera: string, devices: HubDevice[]) {
		if (!Array.isArray(devices)) return;
		const clean = devices
			.filter((d) => typeof d?.id === "string" && typeof d?.sig_pub === "string")
			.map((d) => ({ id: d.id, sig_pub: d.sig_pub }));
		await this.ctx.storage.put(registryKey(camera), clean);
		const allowed = new Set(clean.map((d) => d.id));
		// Forget removed devices' presence.
		const stored = await this.ctx.storage.list({ prefix: `presence:${camera}:` });
		const stale = [...stored.keys()].filter((k) => !allowed.has(k.slice(`presence:${camera}:`.length)));
		if (stale.length) await this.ctx.storage.delete(stale);
		for (const ws of this.ctx.getWebSockets("device")) {
			const a = ws.deserializeAttachment() as Attachment;
			// Only this camera's devices: another camera's registry is its own.
			if (a.camera === camera && !allowed.has(a.id)) {
				try {
					ws.close(4003, "device removed");
				} catch {}
			}
		}
	}

	async webSocketClose(ws: WebSocket, code: number, reason: string) {
		const me = ws.deserializeAttachment() as Attachment;
		try {
			ws.close(code, reason);
		} catch {}
		if (me.kind === "camera") this.broadcastCameras();
	}

	async webSocketError(ws: WebSocket) {
		const me = ws.deserializeAttachment() as Attachment;
		if (me.kind === "camera") this.broadcastCameras();
	}

	/** Diagnostics: every socket the object holds, with tags and attachment. */
	debugSockets() {
		return this.ctx.getWebSockets().map((ws) => ({
			tags: this.ctx.getTags(ws),
			attachment: ws.deserializeAttachment() as Attachment,
			readyState: ws.readyState,
		}));
	}

	/** Cameras with a live socket. */
	cameraList(): CameraPresence[] {
		// No readyState filter: sockets restored after hibernation don't report
		// OPEN, and the runtime already drops closed sockets from this list.
		return this.ctx.getWebSockets("camera").map((ws) => {
			const a = ws.deserializeAttachment() as Attachment;
			return { id: a.id, online: true, client: a.client ?? null };
		});
	}

	private broadcastCameras() {
		const cameras = this.cameraList();
		for (const ws of [...this.ctx.getWebSockets("device"), ...this.ctx.getWebSockets("guest")]) {
			this.send(ws, { type: "cameras", cameras }, "hub");
		}
	}

	private error(ws: WebSocket, code: Extract<HubMsg, { type: "error" }>["code"], message: string) {
		this.send(ws, { type: "error", code, message });
	}

	private send(ws: WebSocket, msg: HubMsg, from?: string, id?: number) {
		const frame: HubFrame = { v: VERSION, ...(id != null ? { id } : {}), ...(from ? { from } : {}), ...msg };
		try {
			ws.send(JSON.stringify(frame));
		} catch {}
	}
}
