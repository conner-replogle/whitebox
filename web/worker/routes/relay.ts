// Relay, WebSocket signaling, TURN ICE, presence, alert image, and debug routes.

import { Hono } from "hono";
import type { DebugSocketsResponse, IceResponse, PresenceStatus, VersionResponse } from "../../shared/api.ts";
import { extractCameraToken, extractDeviceToken, hasBearer } from "../auth/headers.ts";
import { type AppEnv, getHub } from "../env.ts";
import { RENDEZVOUS_ID_PATTERN, SUBPROTOCOL } from "../hub/types.ts";
import { jsonError, parseJsonBody } from "../lib/http.ts";
import { fetchIceServers } from "../services/turn.ts";
import { validatePresenceRequest } from "./validators.ts";

const PRESENCE_ERROR_MESSAGES: Record<Exclude<PresenceStatus, 204>, string> = {
	400: "bad request",
	404: "unknown device",
	429: "too many",
};

export const relayRoutes = new Hono<AppEnv>()
	// Unauthenticated: clients compare with `welcome.build` to detect split-brain after deploy.
	.get("/version", (c) => {
		return c.json<VersionResponse>({ build: c.env.CF_VERSION.id });
	})
	.get("/ws", async (c) => {
		if (c.req.header("Upgrade") !== "websocket") {
			return jsonError(c, "expected websocket", 426);
		}
		const offered = (c.req.header("Sec-WebSocket-Protocol") ?? "").split(",").map((s) => s.trim());
		if (!offered.includes(SUBPROTOCOL)) {
			return jsonError(c, `subprotocol ${SUBPROTOCOL} required`, 400);
		}

		// Rebuild headers from scratch so clients can never spoof internal X-Entity-* headers.
		const headers = new Headers({
			Upgrade: "websocket",
			"X-Camera": c.req.query("camera") ?? "",
		});
		const clientIp = c.req.header("CF-Connecting-IP") ?? "";
		const deviceTok = extractDeviceToken(c.req.raw);
		const cameraTok = extractCameraToken(c.req.raw);

		if (cameraTok) {
			headers.set("X-Entity-Kind", "camera");
			headers.set("X-Camera-Token", cameraTok);
			headers.set("X-Client-IP", clientIp);
		} else if (await hasBearer(c.req.raw, c.env.CAMERA_TOKEN)) {
			headers.set("X-Entity-Kind", "camera");
			headers.set("X-Entity-Id", c.env.CAMERA_ID);
		} else if (deviceTok) {
			headers.set("X-Entity-Kind", "device");
			headers.set("X-Device-Token", deviceTok);
		} else if (c.req.query("guest") === "1") {
			headers.set("X-Entity-Kind", "guest");
			headers.set("X-Client-IP", clientIp);
			const rendezvous = c.req.query("rendezvous");
			if (rendezvous && RENDEZVOUS_ID_PATTERN.test(rendezvous)) {
				headers.set("X-Rendezvous", rendezvous);
			}
		} else {
			return jsonError(c, "unauthorized", 401);
		}

		return getHub(c.env).fetch(new Request("https://hub/ws", { headers }));
	})
	.get("/ice", async (c) => {
		const token = extractDeviceToken(c.req.raw);
		const camera = c.req.query("camera") ?? "";
		if (!token || !(await getHub(c.env).verifyDevice(camera, token, "ice"))) {
			return jsonError(c, "unauthorized", 401);
		}
		return c.json<IceResponse>({ iceServers: await fetchIceServers(c.env) });
	})
	.post("/presence", async (c) => {
		const parsed = await parseJsonBody(c, validatePresenceRequest);
		if (!parsed.ok) return jsonError(c, parsed.error, 400);

		const camera = c.req.query("camera") ?? "";
		const status = await getHub(c.env).presence(camera, parsed.data.d, parsed.data.p);
		if (status === 204) return c.body(null, 204);
		return jsonError(c, PRESENCE_ERROR_MESSAGES[status], status);
	})
	.get("/alert-image", async (c) => {
		const result = await getHub(c.env).alertImage(
			c.req.query("camera") ?? "",
			c.req.query("id") ?? "",
			c.req.header("CF-Connecting-IP") ?? "",
		);
		if (result === 429) return jsonError(c, "too many", 429);
		if (result === null) return jsonError(c, "not found", 404);
		return c.body(result, 200, { "Content-Type": "application/octet-stream" });
	})
	.get("/debug/sockets", async (c) => {
		if (!(await hasBearer(c.req.raw, c.env.CAMERA_TOKEN))) {
			return jsonError(c, "unauthorized", 401);
		}
		const sockets: DebugSocketsResponse = await getHub(c.env).debugSockets();
		return c.json<DebugSocketsResponse>(sockets);
	});
