import { zValidator } from "@hono/zod-validator";
import { Hono } from "hono";
import { createMiddleware } from "hono/factory";
import { z } from "zod";
import type { IceResponse, IceServer, MeResponse, OkResponse, VersionResponse } from "../shared/api";
import { clearSessionCookie, hasBearer, hasValidSession, makeSessionCookie, safeEqual } from "./auth";
import { Hub, SUBPROTOCOL } from "./hub";

export { Hub };

type Bindings = Env & {
  /** Optional Cloudflare TURN key (Realtime → TURN) for viewers behind strict NATs. */
  TURN_KEY_ID?: string;
  TURN_KEY_API_TOKEN?: string;
};
type AppEnv = { Bindings: Bindings };

// Single account, single location for now.
const LOCATION = "home";
const STUN: IceServer = { urls: ["stun:stun.cloudflare.com:3478"] };

const hub = (env: Bindings) => env.HUB.get(env.HUB.idFromName(LOCATION)) as DurableObjectStub<Hub>;

const requireSession = createMiddleware<AppEnv>(async (c, next) => {
  if (!(await hasValidSession(c.req.raw, c.env.SESSION_SECRET))) return c.json({ error: "login required" }, 401);
  await next();
});

//   POST /api/login   {password}
//   POST /api/logout
//   GET  /api/version deployment version {build} (no auth)
//   GET  /api/ws      WebSocket, subprotocol whitebox.v1: camera (Bearer) or viewer (cookie)
//   GET  /api/me      session check + camera ids
//   GET  /api/ice     ICE servers for viewers (STUN, plus Cloudflare TURN when configured)
const api = new Hono<AppEnv>()
  .use(async (c, next) => {
    await next();
    c.header("Cache-Control", "no-store");
  })
  .post("/login", zValidator("json", z.object({ password: z.string() }), (r, c) => {
    if (!r.success) return c.json({ error: "password required" }, 400);
  }), async (c) => {
    const { password } = c.req.valid("json");
    if (!c.env.VIEWER_PASSWORD || !(await safeEqual(password, c.env.VIEWER_PASSWORD))) {
      return c.json({ error: "Wrong password" }, 401);
    }
    c.header("Set-Cookie", await makeSessionCookie(c.env.SESSION_SECRET));
    return c.json<OkResponse>({ ok: true });
  })
  .post("/logout", (c) => {
    c.header("Set-Cookie", clearSessionCookie());
    return c.json<OkResponse>({ ok: true });
  })
  // Unauthenticated: clients compare it with their socket's `welcome.build`
  // to detect a split brain after a deploy.
  .get("/version", (c) => c.json<VersionResponse>({ build: c.env.CF_VERSION.id }))
  .get("/ws", async (c) => {
    if (c.req.header("Upgrade") !== "websocket") return c.json({ error: "expected websocket" }, 426);
    const offered = (c.req.header("Sec-WebSocket-Protocol") ?? "").split(",").map((s) => s.trim());
    if (!offered.includes(SUBPROTOCOL)) return c.json({ error: `subprotocol ${SUBPROTOCOL} required` }, 400);
    let kind: "camera" | "viewer";
    let id: string;
    if (await hasBearer(c.req.raw, c.env.CAMERA_TOKEN)) {
      kind = "camera";
      id = c.env.CAMERA_ID;
    } else if (await hasValidSession(c.req.raw, c.env.SESSION_SECRET)) {
      kind = "viewer";
      id = `v-${crypto.randomUUID()}`; // one id per viewer connection
    } else {
      return c.json({ error: "unauthorized" }, 401);
    }
    // Rebuild headers so a client can never supply X-Entity-* itself.
    const headers = new Headers({ Upgrade: "websocket", "X-Entity-Kind": kind, "X-Entity-Id": id });
    return hub(c.env).fetch(new Request("https://hub/ws", { headers }));
  })
  .use(requireSession)
  .get("/me", (c) => c.json<MeResponse>({ ok: true, cameras: [c.env.CAMERA_ID] }))
  .get("/ice", async (c) => c.json<IceResponse>({ iceServers: await iceServers(c.env) }))
  .get("/debug/sockets", async (c) => c.json(await hub(c.env).debugSockets()));

const app = new Hono<AppEnv>()
  .route("/api", api)
  .all("/api/*", (c) => c.json({ error: "not found" }, 404))
  // Everything else is the React app (static assets, SPA fallback).
  .all("*", (c) => c.env.ASSETS.fetch(c.req.raw));

app.onError((e, c) => {
  console.error(e);
  return c.json({ error: "internal error" }, 500);
});

export default app satisfies ExportedHandler<Bindings>;

/** STUN always; TURN credentials (24 h) when a Cloudflare TURN key is configured. */
async function iceServers(env: Bindings): Promise<IceServer[]> {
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
