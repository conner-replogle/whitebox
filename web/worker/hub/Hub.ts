import { DurableObject } from "cloudflare:workers";
import type { CameraPresence, HubDevice, HubFrame, HubMsg } from "../../../proto/ts";
import type {
	CameraNonce,
	CloudCameraUsage,
	CloudCommitPutResult,
	CloudDeleteRpcResult,
	CloudListResponse,
	CloudObjectKind,
	CloudQuotaRpcResult,
	CloudUsageResponse,
	DebugSocketInfo,
	PresenceStatus,
} from "../../shared/api.ts";
import { type AuthPurpose, verifyCameraToken, verifyDeviceToken } from "../auth/crypto.ts";
import { CloudStorageStore } from "../cloud/store.ts";
import type { HubEnv } from "../env.ts";
import { utf8Decoder } from "../lib/base64.ts";
import { GlobalAndKeyedRateLimiter, KeyedRateLimiter } from "../lib/rate-limit.ts";
import { sendPush } from "../services/apns.ts";
import { AlertImageStore } from "./alert-images.ts";
import { NonceStore } from "./nonces.ts";
import { DeviceRegistryStore } from "./registry.ts";
import {
	APNS_TOKEN_PATTERN,
	CAMERA_CONNECTS_PER_IP,
	CAMERA_CONNECTS_TOTAL,
	clientKey,
	type EntityKind,
	GUEST_ALLOWED_FRAME_TYPES,
	GUEST_CONNECTS_PER_IP,
	GUEST_CONNECTS_TOTAL,
	GUEST_MAX,
	GUEST_MAX_FRAMES,
	GUEST_MAX_PER_IP,
	GUEST_TTL_MS,
	HOUR_MS,
	MAX_FRAME_BYTES,
	MINUTE_MS,
	PING_TEXT,
	PONG_TEXT,
	PRESENCE_BLOB_PATTERN,
	PRESENCE_PER_HOUR,
	PROTOCOL_VERSION,
	PUSHES_PER_MINUTE,
	RENDEZVOUS_TARGET_PATTERN,
	RV_GUEST_MAX,
	SUBPROTOCOL,
	type SocketAttachment,
	presenceKey,
	socketTag,
} from "./types.ts";

// One Hub per location. Cameras, paired devices, and guests attach over the
// WebSocket Hibernation API: the object sleeps between messages, keepalive
// pings are answered at the edge (auto-response) without waking it, and all
// per-socket state lives in socket attachments across hibernation.
//
// Protocol: crates/wb-proto (whitebox.v2) and docs/security.md. The hub is
// an untrusted relay: everything between a device and a camera is sealed
// end-to-end. It routes by `to`, stamps `from`, and enforces admission limits.

interface GenerationRecord {
	id: string;
	at: number;
}

export class Hub extends DurableObject<HubEnv> {
	private readonly nonces: NonceStore;
	private readonly cloudStore: CloudStorageStore;
	private readonly alertImages: AlertImageStore;
	private readonly registry: DeviceRegistryStore;

	private readonly guestConnectLimiter = new GlobalAndKeyedRateLimiter(
		MINUTE_MS,
		GUEST_CONNECTS_PER_IP,
		GUEST_CONNECTS_TOTAL,
	);
	private readonly cameraConnectLimiter = new GlobalAndKeyedRateLimiter(
		MINUTE_MS,
		CAMERA_CONNECTS_PER_IP,
		CAMERA_CONNECTS_TOTAL,
	);
	private readonly pushLimiter = new KeyedRateLimiter(MINUTE_MS, PUSHES_PER_MINUTE);
	private readonly presenceLimiter = new KeyedRateLimiter(HOUR_MS, PRESENCE_PER_HOUR);

	constructor(ctx: DurableObjectState, env: HubEnv) {
		super(ctx, env);
		this.nonces = new NonceStore(ctx.storage.sql);
		this.cloudStore = new CloudStorageStore(ctx.storage.sql, {
			defaultQuotaMb: env.DEFAULT_CLOUD_QUOTA_MB,
			maxQuotaMb: env.MAX_CLOUD_QUOTA_MB,
		});
		this.alertImages = new AlertImageStore(ctx.storage.sql);
		this.registry = new DeviceRegistryStore(ctx.storage);

		this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair(PING_TEXT, PONG_TEXT));
		// Announce this deployment (newest timestamp wins), or step aside if a newer one already took over.
		this.ctx.blockConcurrencyWhile(() => this.checkGeneration());
	}

	// ──────────────────────── Deployment Rollover ──────────────────────────

	/**
	 * Prevent split-brain across deploys. The newest version records itself in
	 * storage; an older instance that wakes and sees a newer record closes all
	 * sockets (1012) so clients reconnect to the new deployment.
	 */
	private async checkGeneration(): Promise<boolean> {
		const mine: GenerationRecord = {
			id: this.env.CF_VERSION.id,
			at: Date.parse(this.env.CF_VERSION.timestamp) || 0,
		};
		const current = await this.ctx.storage.get<GenerationRecord>("generation");
		if (!current || mine.at > current.at) {
			await this.ctx.storage.put("generation", mine);
			return true;
		}
		if (current.id === mine.id) return true;

		const sockets = this.ctx.getWebSockets();
		console.log(`hub: superseded by ${current.id}; closing ${sockets.length} sockets`);
		for (const ws of sockets) {
			this.safeClose(ws, 1012, "service restart: redeployed");
		}
		return false;
	}

	// ───────────────────────────── Auth RPCs ───────────────────────────────

	/** Verify a device token against `camera`'s registry and consume its nonce. */
	async verifyDevice(camera: string, token: string, purpose: AuthPurpose): Promise<string | null> {
		if (!camera) return null;
		const devices = await this.registry.getDevices(camera);
		const verified = await verifyDeviceToken(
			token,
			camera,
			purpose,
			(id) => devices.find((d) => d.id === id)?.sig_pub ?? null,
		);
		if (!verified || !this.nonces.consume(verified.nonce, verified.t)) return null;
		return verified.device;
	}

	/** Verify a camera's self-certifying sign-in token and consume its nonce. */
	async verifyCameraAuth(token: string): Promise<string | null> {
		const verified = await verifyCameraToken(token);
		if (!verified || !this.nonces.consume(verified.nonce, verified.t)) return null;
		return verified.camera;
	}

	private acceptCameraNonce(nonce?: CameraNonce | null): boolean {
		return !nonce || this.nonces.consume(nonce.n, nonce.t);
	}

	// ──────────────────── Cloud Storage Accounting RPCs ────────────────────

	/** Update a camera's configured cloud storage cap (clamped to server min/max). */
	async setCloudQuota(
		camera: string,
		requestedBytes: number,
		nonce?: CameraNonce | null,
	): Promise<CloudQuotaRpcResult> {
		if (!this.acceptCameraNonce(nonce)) return { ok: false };
		const result = this.cloudStore.setQuota(camera, requestedBytes);
		return { ok: true, ...result };
	}

	/** Atomically verify replay nonce, enforce quota (if enabled), and record an R2 PUT. */
	async cloudCommitPut(
		camera: string,
		nonce: CameraNonce | null,
		objKey: string,
		bytes: number,
		kind: CloudObjectKind,
		epoch: number,
		startMs: number,
		endMs: number,
		enforceQuota: boolean,
	): Promise<CloudCommitPutResult> {
		if (!this.acceptCameraNonce(nonce)) return { status: "unauthorized" };
		return this.cloudStore.commitPut({ camera, objKey, bytes, kind, epoch, startMs, endMs, enforceQuota });
	}

	/** Check whether uploading `bytes` for `(camera, objKey)` fits within the camera's quota. */
	async cloudCanPut(
		camera: string,
		objKey: string,
		bytes: number,
	): Promise<{ ok: boolean; used_bytes: number; quota_bytes: number }> {
		return this.cloudStore.canPut(camera, objKey, bytes);
	}

	/** Record an uploaded R2 object without quota check. */
	async cloudRecordPut(
		camera: string,
		objKey: string,
		bytes: number,
		kind: CloudObjectKind,
		epoch: number,
		startMs: number,
		endMs: number,
	): Promise<{ used_bytes: number; quota_bytes: number }> {
		const res = this.cloudStore.commitPut({
			camera,
			objKey,
			bytes,
			kind,
			epoch,
			startMs,
			endMs,
			enforceQuota: false,
		});
		return { used_bytes: res.used_bytes, quota_bytes: res.quota_bytes };
	}

	/** Remove deleted R2 objects from accounting and return updated totals. */
	async cloudRecordDelete(
		camera: string,
		objKeys: string[],
		nonce?: CameraNonce | null,
	): Promise<CloudDeleteRpcResult> {
		if (!this.acceptCameraNonce(nonce)) return { ok: false };
		return { ok: true, ...this.cloudStore.recordDelete(camera, objKeys) };
	}

	/** List tracked cloud objects for `camera`, optionally filtered by key prefix. */
	async cloudListObjects(
		camera: string,
		prefix = "",
		limit = 2000,
		nonce?: CameraNonce | null,
	): Promise<CloudListResponse | null> {
		if (!this.acceptCameraNonce(nonce)) return null;
		return this.cloudStore.listObjects(camera, prefix, limit);
	}

	/** Authoritative cloud storage summary for one camera. */
	async cloudCameraUsage(camera: string, nonce?: CameraNonce | null): Promise<CloudCameraUsage | null> {
		if (!this.acceptCameraNonce(nonce)) return null;
		return this.cloudStore.cameraUsage(camera);
	}

	/** Authoritative cloud storage summary across every camera paired with `deviceId`. */
	async cloudUsageForDevice(deviceId: string): Promise<CloudUsageResponse> {
		const cameraIds = await this.registry.camerasForDevice(deviceId);
		const cameras: CloudCameraUsage[] = [];
		let totalUsed = 0;
		let totalQuota = 0;
		for (const cameraId of cameraIds) {
			const usage = this.cloudStore.cameraUsage(cameraId);
			cameras.push(usage);
			totalUsed += usage.used_bytes;
			totalQuota += usage.quota_bytes;
		}
		return { total_used_bytes: totalUsed, total_quota_bytes: totalQuota, cameras };
	}

	// ──────────────────── Presence & Alert Images RPCs ─────────────────────

	/** Store and forward a phone's sealed presence report (`POST /api/presence`). */
	async presence(camera: string, device: string, blob: string): Promise<PresenceStatus> {
		if (!camera || !PRESENCE_BLOB_PATTERN.test(blob)) return 400;
		if (!(await this.registry.hasDevice(camera, device))) return 404;

		const rateKey = presenceKey(camera, device);
		if (!this.presenceLimiter.allow(rateKey)) return 429;

		await this.registry.savePresence(camera, device, blob);
		for (const ws of this.ctx.getWebSockets(socketTag("camera", camera))) {
			this.send(ws, { type: "presence", device, blob });
		}
		return 204;
	}

	/** Fetch a sealed alert image by id (`GET /api/alert-image`). */
	async alertImage(camera: string, imageId: string, ip: string): Promise<ArrayBuffer | null | 429> {
		return this.alertImages.fetch(camera, imageId, ip);
	}

	// ───────────────────── WebSocket Upgrade & Admission ───────────────────

	async fetch(req: Request): Promise<Response> {
		const kind = req.headers.get("X-Entity-Kind") as EntityKind | null;
		const admitted = await this.admitWebSocket(kind, req);
		if (admitted instanceof Response) return admitted;

		const [client, server] = Object.values(new WebSocketPair());
		const tags = [socketTag(admitted.kind, admitted.id), admitted.kind];
		if (admitted.rv) tags.push(`rv:${admitted.rv}`);

		this.ctx.acceptWebSocket(server, tags);
		server.serializeAttachment(admitted);

		this.send(server, {
			type: "welcome",
			peer_id: admitted.id,
			server: "whitebox-cloud",
			build: this.env.CF_VERSION.id,
		});

		if (admitted.kind === "camera") {
			this.broadcastCameras();
			const presenceEntries = await this.registry.listPresence(admitted.id);
			for (const entry of presenceEntries) {
				this.send(server, { type: "presence", device: entry.device, blob: entry.blob });
			}
		} else {
			this.send(server, { type: "cameras", cameras: this.cameraList() }, "hub");
		}

		return new Response(null, {
			status: 101,
			webSocket: client,
			headers: { "Sec-WebSocket-Protocol": SUBPROTOCOL },
		});
	}

	private async admitWebSocket(kind: EntityKind | null, req: Request): Promise<SocketAttachment | Response> {
		const camera = req.headers.get("X-Camera") ?? "";
		switch (kind) {
			case "camera":
				return this.admitCamera(req);
			case "device":
				return this.admitDevice(req, camera);
			case "guest":
				return this.admitGuest(req, camera);
			default:
				return new Response("bad entity", { status: 400 });
		}
	}

	private async admitCamera(req: Request): Promise<SocketAttachment | Response> {
		let id = req.headers.get("X-Entity-Id") ?? "";
		const token = req.headers.get("X-Camera-Token");
		if (token !== null) {
			const ip = clientKey(req.headers.get("X-Client-IP") ?? "");
			if (!this.cameraConnectLimiter.allow(ip)) {
				return new Response("too many requests", { status: 429 });
			}
			const cameraId = await this.verifyCameraAuth(token);
			if (!cameraId) return new Response("unauthorized", { status: 401 });
			id = cameraId;
		}
		if (!id) return new Response("bad entity", { status: 400 });

		// A reconnecting camera replaces its previous socket.
		for (const old of this.ctx.getWebSockets(socketTag("camera", id))) {
			this.safeClose(old, 4000, "replaced");
		}
		return { kind: "camera", id };
	}

	private async admitDevice(req: Request, camera: string): Promise<SocketAttachment | Response> {
		const deviceId = await this.verifyDevice(camera, req.headers.get("X-Device-Token") ?? "", "ws");
		if (!deviceId) return new Response("unauthorized", { status: 401 });

		// Only replace a previous socket for the same (device, camera) pair so a phone
		// connected to multiple cameras doesn't disconnect its other cameras.
		for (const old of this.ctx.getWebSockets(socketTag("device", deviceId))) {
			if (this.attachmentOf(old).camera === camera) {
				this.safeClose(old, 4000, "replaced");
			}
		}
		return { kind: "device", id: deviceId, camera };
	}

	private async admitGuest(req: Request, camera: string): Promise<SocketAttachment | Response> {
		const id = `g-${crypto.randomUUID()}`;
		const rv = req.headers.get("X-Rendezvous");
		const ip = clientKey(req.headers.get("X-Client-IP") ?? "");
		const now = Date.now();

		if (!this.guestConnectLimiter.allow(ip, now)) {
			return new Response("too many requests", { status: 429 });
		}

		// Invite guests are only admitted while the camera expects a join; setup guests
		// connect at a rendezvous before the camera scans their QR code.
		if (!rv && !(await this.registry.isGuestsOpen(camera))) {
			return new Response("the camera isn't expecting anyone to join", { status: 403 });
		}

		const pool = this.ctx.getWebSockets("guest").filter((ws) => Boolean(this.attachmentOf(ws).rv) === Boolean(rv));
		const mine = pool.filter((ws) => this.attachmentOf(ws).ip === ip);
		const evictedCount = Math.max(0, mine.length - GUEST_MAX_PER_IP + 1);
		for (const old of mine.slice(0, evictedCount)) {
			this.safeClose(old, 4008, "too many guests from this address");
		}

		const maxPool = rv ? RV_GUEST_MAX : GUEST_MAX;
		if (pool.length - evictedCount >= maxPool) {
			return new Response("too many guests; try again shortly", { status: 503 });
		}

		const expires = now + GUEST_TTL_MS;
		await this.scheduleAlarmAt(expires);
		return { kind: "guest", id, expires, frames: 0, ip, ...(rv ? { rv } : { camera }) };
	}

	// ─────────────────── Alarms & WebSocket Lifecycle ──────────────────────

	/** Close expired guest sockets and prune expired alert images. */
	async alarm(): Promise<void> {
		const now = Date.now();
		let nextWake = this.alertImages.purgeExpired(now);

		for (const ws of this.ctx.getWebSockets("guest")) {
			const attachment = this.attachmentOf(ws);
			if ((attachment.expires ?? 0) <= now) {
				this.safeClose(ws, 4008, "guest time is up");
			} else if (attachment.expires !== undefined) {
				nextWake = Math.min(nextWake, attachment.expires);
			}
		}

		if (nextWake !== Number.POSITIVE_INFINITY) {
			await this.ctx.storage.setAlarm(nextWake);
		}
	}

	async webSocketMessage(ws: WebSocket, raw: string | ArrayBuffer): Promise<void> {
		if (!(await this.checkGeneration())) return;

		const me = this.attachmentOf(ws);
		if (me.kind === "guest" && !this.consumeGuestFrameBudget(ws, me)) return;

		const byteSize = typeof raw === "string" ? raw.length : raw.byteLength;
		if (byteSize > MAX_FRAME_BYTES) {
			this.safeClose(ws, 1009, "frame too large");
			return;
		}

		const frame = this.parseFrame(raw);
		if (!frame) {
			this.sendError(ws, "bad_request", "not JSON");
			return;
		}
		if (frame.v !== PROTOCOL_VERSION) {
			this.sendError(ws, "unsupported_version", `hub speaks v${PROTOCOL_VERSION}`);
			return;
		}
		if (me.kind === "guest" && !GUEST_ALLOWED_FRAME_TYPES.has(frame.type)) {
			this.sendError(ws, "unauthorized", `guests may not send ${frame.type}`);
			return;
		}

		await this.dispatchFrame(ws, me, frame);
	}

	async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
		const me = this.attachmentOf(ws);
		this.safeClose(ws, code, reason);
		if (me.kind === "camera") this.broadcastCameras();
	}

	async webSocketError(ws: WebSocket): Promise<void> {
		const me = this.attachmentOf(ws);
		if (me.kind === "camera") this.broadcastCameras();
	}

	// ────────────────────────── Frame Dispatch ─────────────────────────────

	private async dispatchFrame(ws: WebSocket, me: SocketAttachment, frame: HubFrame): Promise<void> {
		switch (frame.type) {
			case "hello":
				ws.serializeAttachment({ ...me, client: frame.client } satisfies SocketAttachment);
				if (me.kind === "camera") this.broadcastCameras();
				return;

			case "ping":
				// Pings carrying an `id` bypass edge auto-response to prove this DO instance is current.
				this.send(ws, { type: "pong" }, undefined, frame.id ?? undefined);
				return;

			case "pong":
				return;

			case "devices":
				if (me.kind !== "camera") {
					this.sendError(ws, "unauthorized", "only a camera publishes devices");
					return;
				}
				await this.handleDevicesUpdate(me.id, frame.devices);
				return;

			case "guests":
				if (me.kind !== "camera") {
					this.sendError(ws, "unauthorized", "only a camera opens to guests");
					return;
				}
				await this.registry.setGuestsOpen(me.id, frame.open === true);
				return;

			case "setup_hello":
				this.handleSetupHello(ws, me, frame);
				return;

			case "push":
				if (me.kind !== "camera") {
					this.sendError(ws, "unauthorized", "only a camera sends push alerts");
					return;
				}
				await this.handlePush(ws, me.id, frame);
				return;

			case "alert_image":
				if (me.kind !== "camera") {
					this.sendError(ws, "unauthorized", "only a camera sends alert images");
					return;
				}
				await this.handleAlertImage(ws, me.id, frame.image, frame.blob);
				return;

			case "sealed":
				await this.handleSealed(ws, me, frame);
				return;

			default:
				this.sendError(ws, "bad_request", `${frame.type} is not relayed`);
		}
	}

	private handleSetupHello(
		ws: WebSocket,
		me: SocketAttachment,
		frame: Extract<HubFrame, { type: "setup_hello" }>,
	): void {
		if (me.kind !== "camera") {
			this.sendError(ws, "unauthorized", "only a camera says setup hello");
			return;
		}
		const to = frame.to ?? "";
		if (!RENDEZVOUS_TARGET_PATTERN.test(to)) {
			this.sendError(ws, "bad_request", "bad rendezvous");
			return;
		}
		const out = JSON.stringify({
			v: PROTOCOL_VERSION,
			type: "setup_hello",
			to,
			from: me.id,
			hello: frame.hello,
		});
		for (const target of this.ctx.getWebSockets(to)) {
			this.safeSendRaw(target, out);
		}
	}

	private async handleAlertImage(ws: WebSocket, camera: string, image: unknown, blob: unknown): Promise<void> {
		const result = this.alertImages.store(camera, image, blob);
		if (!result.ok) {
			this.sendError(ws, "bad_request", result.message);
			return;
		}
		await this.scheduleAlarmAt(result.expiresAt);
	}

	private async handleSealed(
		ws: WebSocket,
		me: SocketAttachment,
		frame: Extract<HubFrame, { type: "sealed" }>,
	): Promise<void> {
		const to = frame.to;
		if (!to) {
			this.sendError(ws, "bad_request", "missing `to`");
			return;
		}
		if (me.kind !== "camera" && me.camera !== undefined && to !== me.camera) {
			this.sendError(ws, "unauthorized", "not your camera");
			return;
		}
		if (me.kind === "guest" && !(await this.registry.isGuestsOpen(to))) {
			this.sendError(ws, "unauthorized", "the camera isn't expecting a guest");
			return;
		}

		const out = JSON.stringify({
			v: PROTOCOL_VERSION,
			type: "sealed",
			to,
			from: me.id,
			enc: frame.enc,
			ct: frame.ct,
		});
		const targets =
			me.kind === "camera"
				? [
						...this.ctx
							.getWebSockets(socketTag("device", to))
							.filter((sock) => this.attachmentOf(sock).camera === me.id),
						...this.ctx.getWebSockets(socketTag("guest", to)),
					]
				: this.ctx.getWebSockets(socketTag("camera", to));

		if (targets.length === 0 && me.kind !== "camera") {
			this.send(ws, { type: "error", code: "camera_offline", message: `${to} is offline` });
			return;
		}
		for (const target of targets) {
			this.safeSendRaw(target, out);
		}
	}

	private async handlePush(
		ws: WebSocket,
		camera: string,
		frame: Extract<HubFrame, { type: "push" }>,
	): Promise<void> {
		const device = frame.to ?? "";
		const reportFailure = (status: number, reason: string, gone = false) =>
			this.send(ws, { type: "push_failed", device, status, reason, gone });

		if (!(await this.registry.hasDevice(camera, device))) {
			reportFailure(0, "not one of this camera's devices");
			return;
		}
		if (!APNS_TOKEN_PATTERN.test(frame.token ?? "") || (frame.env !== "sandbox" && frame.env !== "production")) {
			reportFailure(0, "bad token");
			return;
		}
		if (
			typeof frame.payload !== "string" ||
			frame.payload.length > 2048 ||
			typeof frame.camera !== "string" ||
			frame.camera.length > 64
		) {
			reportFailure(0, "bad payload");
			return;
		}
		if (!this.pushLimiter.allow(camera)) {
			reportFailure(429, "too many pushes");
			return;
		}

		const result = await sendPush(this.env, {
			token: frame.token,
			env: frame.env,
			camera: frame.camera,
			payload: frame.payload,
		});
		if (!result.ok) {
			console.warn(`push to ${device}: ${result.status} ${result.reason}`);
			reportFailure(result.status, result.reason, result.gone);
		}
	}

	private async handleDevicesUpdate(camera: string, devices: HubDevice[]): Promise<void> {
		if (!Array.isArray(devices)) return;
		const allowed = await this.registry.replaceDevices(camera, devices);
		for (const ws of this.ctx.getWebSockets("device")) {
			const attachment = this.attachmentOf(ws);
			if (attachment.camera === camera && !allowed.has(attachment.id)) {
				this.safeClose(ws, 4003, "device removed");
			}
		}
	}

	// ──────────────────── Diagnostics & Socket Helpers ─────────────────────

	/** Diagnostics: every socket held by this Hub instance. */
	debugSockets(): DebugSocketInfo[] {
		return this.ctx.getWebSockets().map((ws) => ({
			tags: this.ctx.getTags(ws),
			attachment: this.attachmentOf(ws),
			readyState: ws.readyState,
		}));
	}

	/** Cameras with an active WebSocket in this Hub. */
	cameraList(): CameraPresence[] {
		return this.ctx.getWebSockets("camera").map((ws) => {
			const attachment = this.attachmentOf(ws);
			return { id: attachment.id, online: true, client: attachment.client ?? null };
		});
	}

	private broadcastCameras(): void {
		const cameras = this.cameraList();
		for (const ws of [...this.ctx.getWebSockets("device"), ...this.ctx.getWebSockets("guest")]) {
			this.send(ws, { type: "cameras", cameras }, "hub");
		}
	}

	private consumeGuestFrameBudget(ws: WebSocket, me: SocketAttachment): boolean {
		me.frames = (me.frames ?? 0) + 1;
		ws.serializeAttachment(me);
		if (me.frames > GUEST_MAX_FRAMES || (me.expires ?? 0) < Date.now()) {
			this.safeClose(ws, 4008, "guest limit reached");
			return false;
		}
		return true;
	}

	private async scheduleAlarmAt(timestampMs: number): Promise<void> {
		const existing = await this.ctx.storage.getAlarm();
		if (existing == null || existing > timestampMs) {
			await this.ctx.storage.setAlarm(timestampMs);
		}
	}

	private attachmentOf(ws: WebSocket): SocketAttachment {
		return ws.deserializeAttachment() as SocketAttachment;
	}

	private parseFrame(raw: string | ArrayBuffer): HubFrame | null {
		try {
			const text = typeof raw === "string" ? raw : utf8Decoder.decode(raw);
			return JSON.parse(text) as HubFrame;
		} catch {
			return null;
		}
	}

	private sendError(ws: WebSocket, code: Extract<HubMsg, { type: "error" }>["code"], message: string): void {
		this.send(ws, { type: "error", code, message });
	}

	private send(ws: WebSocket, msg: HubMsg, from?: string, id?: number): void {
		const frame: HubFrame = {
			v: PROTOCOL_VERSION,
			...(id != null ? { id } : {}),
			...(from ? { from } : {}),
			...msg,
		};
		this.safeSendRaw(ws, JSON.stringify(frame));
	}

	private safeSendRaw(ws: WebSocket, payload: string): void {
		try {
			ws.send(payload);
		} catch {
			// Ignore send errors on closing/broken sockets.
		}
	}

	private safeClose(ws: WebSocket, code: number, reason: string): void {
		try {
			ws.close(code, reason);
		} catch {
			// Ignore close errors on already-closed sockets.
		}
	}
}
