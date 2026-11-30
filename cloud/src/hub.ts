import { DurableObject } from "cloudflare:workers";

// One Hub per location (port of sudocam's apps/server/websocket hub).
// Cameras and browser connections attach here; messages use sudocam's
// envelope { to, from, data_type, data } and are routed by `to`.
// `from` is always overwritten with the authenticated sender.

export type Entity = { kind: "camera" | "user"; id: string };

interface Envelope {
	to?: string;
	from?: string;
	data_type?: string;
	data?: unknown;
}

const tagOf = (e: Entity) => `${e.kind}:${e.id}`;

export class Hub extends DurableObject {
	async fetch(req: Request): Promise<Response> {
		if (req.headers.get("Upgrade") !== "websocket") return new Response("expected websocket", { status: 426 });
		const kind = req.headers.get("X-Entity-Kind");
		const id = req.headers.get("X-Entity-Id");
		if ((kind !== "camera" && kind !== "user") || !id) return new Response("bad entity", { status: 400 });
		const entity: Entity = { kind, id };

		// A camera reconnecting replaces its previous socket.
		if (kind === "camera") {
			for (const old of this.ctx.getWebSockets(tagOf(entity))) old.close(4000, "replaced");
		}

		const pair = new WebSocketPair();
		const [client, server] = Object.values(pair);
		this.ctx.acceptWebSocket(server, [tagOf(entity), kind]);
		server.serializeAttachment(entity);

		if (kind === "camera") this.broadcastCameras();
		else this.send(server, { from: "server", to: id, data_type: "CameraList", data: this.cameraList() });

		return new Response(null, { status: 101, webSocket: client });
	}

	async webSocketMessage(ws: WebSocket, raw: string | ArrayBuffer) {
		const from = ws.deserializeAttachment() as Entity;
		let msg: Envelope;
		try {
			msg = JSON.parse(typeof raw === "string" ? raw : new TextDecoder().decode(raw));
		} catch {
			return;
		}
		if (msg.data_type === "Ping") {
			this.send(ws, { from: "server", to: from.id, data_type: "Pong", data: {} });
			return;
		}
		if (!msg.to || typeof msg.to !== "string") return;

		// Users may only talk to cameras; cameras may only talk to users.
		const targetKind = from.kind === "user" ? "camera" : "user";
		const targets = this.ctx.getWebSockets(`${targetKind}:${msg.to}`);
		const out = JSON.stringify({ ...msg, from: from.id });
		for (const t of targets) {
			try {
				t.send(out);
			} catch {}
		}
	}

	async webSocketClose(ws: WebSocket, code: number, reason: string) {
		const e = ws.deserializeAttachment() as Entity;
		try {
			ws.close(code, reason);
		} catch {}
		if (e.kind === "camera") this.broadcastCameras();
	}

	async webSocketError(ws: WebSocket) {
		const e = ws.deserializeAttachment() as Entity;
		if (e.kind === "camera") this.broadcastCameras();
	}

	/** Camera ids with a live socket. */
	cameraList(): string[] {
		return this.ctx
			.getWebSockets("camera")
			.filter((ws) => ws.readyState === WebSocket.OPEN)
			.map((ws) => (ws.deserializeAttachment() as Entity).id);
	}

	private broadcastCameras() {
		const list = this.cameraList();
		for (const ws of this.ctx.getWebSockets("user")) {
			const u = ws.deserializeAttachment() as Entity;
			this.send(ws, { from: "server", to: u.id, data_type: "CameraList", data: list });
		}
	}

	private send(ws: WebSocket, msg: Envelope) {
		try {
			ws.send(JSON.stringify(msg));
		} catch {}
	}
}
