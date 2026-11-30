import { clearSessionCookie, hasBearer, hasValidSession, makeSessionCookie, safeEqual } from "./auth";
import { Hub } from "./hub";

export { Hub };

export interface Env {
	ASSETS: Fetcher;
	HUB: DurableObjectNamespace<Hub>;
	CAMERA_ID: string;
	CAMERA_TOKEN: string;
	VIEWER_PASSWORD: string;
	SESSION_SECRET: string;
}

// Single account, single location for now.
const LOCATION = "home";

const json = (data: unknown, status = 200, headers: HeadersInit = {}) =>
	Response.json(data, { status, headers: { "Cache-Control": "no-store", ...headers } });
const err = (status: number, message: string) => json({ error: message }, status);

export default {
	async fetch(req: Request, env: Env): Promise<Response> {
		const url = new URL(req.url);
		try {
			if (url.pathname.startsWith("/api/")) return await api(req, env, url);
			return env.ASSETS.fetch(req);
		} catch (e) {
			console.error(e);
			return err(500, "internal error");
		}
	},
} satisfies ExportedHandler<Env>;

const hub = (env: Env) => env.HUB.get(env.HUB.idFromName(LOCATION));

//   POST /api/login   {password}
//   POST /api/logout
//   GET  /api/me
//   GET  /api/ws      websocket: camera (Bearer CAMERA_TOKEN) or user (session cookie)
//   GET  /api/ice     ICE servers for the browser

async function api(req: Request, env: Env, url: URL): Promise<Response> {
	const path = url.pathname.slice("/api/".length);

	if (path === "login" && req.method === "POST") {
		const body = await req.json<{ password?: string }>().catch(() => ({}) as { password?: string });
		if (!env.VIEWER_PASSWORD || !(await safeEqual(body.password ?? "", env.VIEWER_PASSWORD))) {
			return err(401, "wrong password");
		}
		return json({ ok: true }, 200, { "Set-Cookie": await makeSessionCookie(env.SESSION_SECRET) });
	}
	if (path === "logout" && req.method === "POST") {
		return json({ ok: true }, 200, { "Set-Cookie": clearSessionCookie() });
	}

	if (path === "ws") {
		if (req.headers.get("Upgrade") !== "websocket") return err(426, "expected websocket");
		let kind: "camera" | "user";
		let id: string;
		if (await hasBearer(req, env.CAMERA_TOKEN)) {
			kind = "camera";
			id = env.CAMERA_ID;
		} else if (await hasValidSession(req, env.SESSION_SECRET)) {
			kind = "user";
			id = `u-${crypto.randomUUID()}`; // one id per browser connection
		} else {
			return err(401, "unauthorized");
		}
		// Rebuild the headers so a client can never supply X-Entity-* itself.
		const headers = new Headers({ Upgrade: "websocket", "X-Entity-Kind": kind, "X-Entity-Id": id });
		return hub(env).fetch(new Request("https://hub/ws", { headers }));
	}

	if (!(await hasValidSession(req, env.SESSION_SECRET))) return err(401, "login required");

	if (path === "me") return json({ ok: true, cameras: [env.CAMERA_ID] });
	if (path === "ice") return json({ iceServers: [{ urls: "stun:stun.cloudflare.com:3478" }] });

	return err(404, "not found");
}
