import { DurableObject } from "cloudflare:workers";
import type { CameraPresence, HubDevice, HubFrame, HubMsg } from "../../proto/ts";
import { verifyDeviceToken } from "./auth";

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
}

const GUEST_MAX = 4;
const GUEST_TTL_MS = 3 * 60 * 1000;
const GUEST_MAX_FRAMES = 16;

const tagOf = (kind: Kind, id: string) => `${kind}:${id}`;
const registryKey = (camera: string) => `devices:${camera}`;

interface HubEnv {
	CF_VERSION: WorkerVersionMetadata;
}

export class Hub extends DurableObject<HubEnv> {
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

	/**
	 * The device id a token proves, if its key is in `camera`'s registry, or
	 * (no camera given: a phone that just set a camera up and doesn't know
	 * its id yet) in any camera's registry here.
	 */
	async verifyDevice(camera: string, token: string): Promise<string | null> {
		const registries = camera
			? [(await this.ctx.storage.get<HubDevice[]>(registryKey(camera))) ?? []]
			: [...(await this.ctx.storage.list<HubDevice[]>({ prefix: "devices:" })).values()];
		const all = registries.flat();
		return verifyDeviceToken(token, (id) => all.find((d) => d.id === id)?.sig_pub ?? null);
	}

	async fetch(req: Request): Promise<Response> {
		const kind = req.headers.get("X-Entity-Kind") as Kind | null;
		let id = req.headers.get("X-Entity-Id") ?? "";
		const camera = req.headers.get("X-Camera") ?? "";
		let attachment: Attachment;
		switch (kind) {
			case "camera":
				if (!id) return new Response("bad entity", { status: 400 });
				// A camera reconnecting replaces its previous socket.
				for (const old of this.ctx.getWebSockets(tagOf("camera", id))) old.close(4000, "replaced");
				attachment = { kind, id };
				break;
			case "device": {
				const device = await this.verifyDevice(camera, req.headers.get("X-Device-Token") ?? "");
				if (!device) return new Response("unauthorized", { status: 401 });
				id = device;
				for (const old of this.ctx.getWebSockets(tagOf("device", id))) old.close(4000, "replaced");
				attachment = { kind, id };
				break;
			}
			case "guest": {
				id = `g-${crypto.randomUUID()}`;
				// A phone mid-setup waits at the rendezvous its setup code names.
				const rv = req.headers.get("X-Rendezvous");
				const guests = this.ctx.getWebSockets("guest");
				// Oldest first: make room for this one.
				for (const old of guests.slice(0, Math.max(0, guests.length - GUEST_MAX + 1))) {
					try {
						old.close(4008, "too many guests");
					} catch {}
				}
				attachment = { kind, id, expires: Date.now() + GUEST_TTL_MS, frames: 0, ...(rv ? { rv } : {}) };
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
		if (attachment.kind === "camera") this.broadcastCameras();
		else this.send(server, { type: "cameras", cameras: this.cameraList() }, "hub");

		return new Response(null, { status: 101, webSocket: client, headers: { "Sec-WebSocket-Protocol": SUBPROTOCOL } });
	}

	/** Close guests past their time. */
	async alarm() {
		const now = Date.now();
		let next = Infinity;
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
		let frame: HubFrame;
		try {
			frame = JSON.parse(typeof raw === "string" ? raw : new TextDecoder().decode(raw));
		} catch {
			return this.error(ws, "bad_request", "not JSON");
		}
		if (frame?.v !== VERSION) return this.error(ws, "unsupported_version", `hub speaks v${VERSION}`);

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
			case "sealed":
				break;
			default:
				return this.error(ws, "bad_request", `${frame.type} is not relayed`);
		}

		// Sealed boxes are routed. Devices and guests may only address a camera;
		// a camera addresses one device or guest.
		const to = frame.to;
		if (!to) return this.error(ws, "bad_request", "missing `to`");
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

	/** Store a camera's registry and drop the sockets of devices no longer in it. */
	private async setRegistry(camera: string, devices: HubDevice[]) {
		if (!Array.isArray(devices)) return;
		const clean = devices
			.filter((d) => typeof d?.id === "string" && typeof d?.sig_pub === "string")
			.map((d) => ({ id: d.id, sig_pub: d.sig_pub }));
		await this.ctx.storage.put(registryKey(camera), clean);
		const allowed = new Set(clean.map((d) => d.id));
		for (const ws of this.ctx.getWebSockets("device")) {
			const a = ws.deserializeAttachment() as Attachment;
			if (!allowed.has(a.id)) {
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
