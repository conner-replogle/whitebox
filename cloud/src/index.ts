import { clearSessionCookie, hasBearer, hasValidSession, makeSessionCookie, safeEqual } from "./auth";
import { Hub, SUBPROTOCOL } from "./hub";

export { Hub };

export interface Env {
	ASSETS: Fetcher;
	HUB: DurableObjectNamespace<Hub>;
	CAMERA_ID: string;
	CF_VERSION: WorkerVersionMetadata;
	CAMERA_TOKEN: string;
	VIEWER_PASSWORD: string;
	SESSION_SECRET: string;
	/** Optional Cloudflare TURN key (Realtime → TURN) for viewers behind strict NATs. */
	TURN_KEY_ID?: string;
	TURN_KEY_API_TOKEN?: string;
}

// Single account, single location for now.
const LOCATION = "home";
type IceServer = { urls: string | string[]; username?: string; credential?: string };
const STUN: IceServer = { urls: ["stun:stun.cloudflare.com:3478"] };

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
//   GET  /api/ws      WebSocket, subprotocol whitebox.v1: camera (Bearer) or viewer (cookie)
//   GET  /api/version deployment version {build} (no auth)
//   GET  /api/ice     ICE servers for viewers (STUN, plus Cloudflare TURN when configured)

async function api(req: Request, env: Env, url: URL): Promise<Response> {
	const path = url.pathname.slice("/api/".length);

	if (path === "login" && req.method === "POST") {
		const body = await req.json<{ password?: string }>().catch(() => ({}) as { password?: string });
		if (!env.VIEWER_PASSWORD || !(await safeEqual(body.password ?? "", env.VIEWER_PASSWORD))) {
			return err(401, "wrong password");
		}
		return json({ ok: true }, 200, { "Set-Cookie": await makeSessionCookie(env.SESSION_SECRET) });
	}
	// Unauthenticated: the deployment version clients compare with their
	// socket's `welcome.build` to detect a split brain after a deploy.
	if (path === "version") return json({ build: env.CF_VERSION.id });

	if (path === "logout" && req.method === "POST") {
		return json({ ok: true }, 200, { "Set-Cookie": clearSessionCookie() });
	}

	if (path === "ws") {
		if (req.headers.get("Upgrade") !== "websocket") return err(426, "expected websocket");
		const offered = (req.headers.get("Sec-WebSocket-Protocol") ?? "").split(",").map((s) => s.trim());
		if (!offered.includes(SUBPROTOCOL)) return err(400, `subprotocol ${SUBPROTOCOL} required`);
		let kind: "camera" | "viewer";
		let id: string;
		if (await hasBearer(req, env.CAMERA_TOKEN)) {
			kind = "camera";
			id = env.CAMERA_ID;
		} else if (await hasValidSession(req, env.SESSION_SECRET)) {
			kind = "viewer";
			id = `v-${crypto.randomUUID()}`; // one id per viewer connection
		} else {
			return err(401, "unauthorized");
		}
		// Rebuild headers so a client can never supply X-Entity-* itself.
		const headers = new Headers({ Upgrade: "websocket", "X-Entity-Kind": kind, "X-Entity-Id": id });
		return hub(env).fetch(new Request("https://hub/ws", { headers }));
	}

	if (!(await hasValidSession(req, env.SESSION_SECRET))) return err(401, "login required");

	if (path === "me") return json({ ok: true, cameras: [env.CAMERA_ID] });
	if (path === "ice") return json({ iceServers: await iceServers(env) });
	if (path === "debug/sockets") return json(await hub(env).debugSockets());

	return err(404, "not found");
}

/** STUN always; TURN credentials (24 h) when a Cloudflare TURN key is configured. */
async function iceServers(env: Env): Promise<IceServer[]> {
	if (!env.TURN_KEY_ID || !env.TURN_KEY_API_TOKEN) return [STUN];
	try {
		const res = await fetch(`https://rtc.live.cloudflare.com/v1/turn/keys/${env.TURN_KEY_ID}/credentials/generate-ice-servers`, {
			method: "POST",
			headers: { Authorization: `Bearer ${env.TURN_KEY_API_TOKEN}`, "Content-Type": "application/json" },
			body: JSON.stringify({ ttl: 86400 }),
		});
		if (!res.ok) throw new Error(`TURN ${res.status}: ${await res.text()}`);
		const body = await res.json<{ iceServers: IceServer[] | IceServer }>();
		const servers = Array.isArray(body.iceServers) ? body.iceServers : [body.iceServers];
		return [STUN, ...servers];
	} catch (e) {
		console.error("turn credentials", e);
		return [STUN];
	}
}
