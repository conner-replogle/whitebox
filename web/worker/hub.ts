import { DurableObject } from "cloudflare:workers";
import type { CameraPresence, HubFrame, HubMsg } from "../../proto/ts";

// One Hub per location. Cameras and viewers attach over the WebSocket
// Hibernation API: the object sleeps between messages, keepalive pings are
// answered at the edge (auto-response) without waking it, and all per-socket
// state lives in socket attachments, so nothing is lost across hibernation.
// Clients also send an occasional ping *with an id*: it bypasses the edge
// auto-response, so it wakes this object — which is when an old version
// discovers it was redeployed and drops its sockets (see checkGeneration).
//
// Protocol: crates/wb-proto (whitebox.v1). The hub routes by `to`, always
// stamps `from`, and rejects frames from another major version.

export const VERSION = 1;
export const SUBPROTOCOL = "whitebox.v1";
// Must equal wb_proto::PING_TEXT / PONG_TEXT byte for byte (auto-response).
export const PING_TEXT = '{"v":1,"type":"ping"}';
export const PONG_TEXT = '{"v":1,"type":"pong"}';

export type Kind = "camera" | "viewer";
interface Attachment {
	kind: Kind;
	id: string;
	client?: string;
}

const tagOf = (kind: Kind, id: string) => `${kind}:${id}`;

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

	async fetch(req: Request): Promise<Response> {
		const kind = req.headers.get("X-Entity-Kind") as Kind | null;
		const id = req.headers.get("X-Entity-Id");
		if ((kind !== "camera" && kind !== "viewer") || !id) return new Response("bad entity", { status: 400 });

		// A camera reconnecting replaces its previous socket.
		if (kind === "camera") {
			for (const old of this.ctx.getWebSockets(tagOf(kind, id))) old.close(4000, "replaced");
		}

		const [client, server] = Object.values(new WebSocketPair());
		this.ctx.acceptWebSocket(server, [tagOf(kind, id), kind]);
		server.serializeAttachment({ kind, id } satisfies Attachment);

		// The build of *this object instance*: during a rollout a new Worker can
		// still hand sockets to an old-version object, which is then evicted.
		this.send(server, { type: "welcome", peer_id: id, server: "whitebox-cloud", build: this.env.CF_VERSION.id });
		if (kind === "camera") this.broadcastCameras();
		else this.send(server, { type: "cameras", cameras: this.cameraList() }, "hub");

		return new Response(null, { status: 101, webSocket: client, headers: { "Sec-WebSocket-Protocol": SUBPROTOCOL } });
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
		}

		// Everything else is routed. Viewers may only address cameras; cameras
		// may address one viewer or "*" (all viewers).
		const to = frame.to;
		if (!to) return this.error(ws, "bad_request", "missing `to`");
		const out = JSON.stringify({ ...frame, from: me.id });
		const targets =
			me.kind === "viewer"
				? this.ctx.getWebSockets(tagOf("camera", to))
				: to === "*"
					? this.ctx.getWebSockets("viewer")
					: this.ctx.getWebSockets(tagOf("viewer", to));
		if (targets.length === 0 && me.kind === "viewer") {
			const session = "session" in frame ? (frame.session as string) : undefined;
			return this.send(ws, { type: "error", session, code: "camera_offline", message: `${to} is offline` });
		}
		for (const t of targets) {
			try {
				t.send(out);
			} catch {}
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
		return this.ctx
			.getWebSockets("camera")
			.map((ws) => {
				const a = ws.deserializeAttachment() as Attachment;
				return { id: a.id, online: true, client: a.client ?? null };
			});
	}

	private broadcastCameras() {
		const cameras = this.cameraList();
		for (const ws of this.ctx.getWebSockets("viewer")) this.send(ws, { type: "cameras", cameras }, "hub");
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
