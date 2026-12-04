import { Hono } from "hono";
import type { IceResponse, IceServer, VersionResponse } from "../shared/api";
import { cameraToken, deviceToken, hasBearer } from "./auth";
import { Hub, SUBPROTOCOL } from "./hub";

export { Hub };

type Bindings = Env & {
  /** Optional Cloudflare TURN key (Realtime → TURN) for devices behind strict NATs. */
  TURN_KEY_ID?: string;
  TURN_KEY_API_TOKEN?: string;
};
type AppEnv = { Bindings: Bindings };

// Single location for now; a location's hub can hold several cameras.
const LOCATION = "home";
const STUN: IceServer = { urls: ["stun:stun.cloudflare.com:3478"] };

const hub = (env: Bindings) => env.HUB.get(env.HUB.idFromName(LOCATION)) as DurableObjectStub<Hub>;

// The relay for the whitebox iPhone app (docs/security.md). There is no web
// viewer: only paired devices can watch, and only through sealed boxes.
//
//   GET /api/version  deployment version {build} (no auth)
//   GET /api/ws       WebSocket, subprotocol whitebox.v2:
//                       camera  Authorization: WhiteboxCamera <token signed with its identity key>
//                               (legacy: Authorization: Bearer <CAMERA_TOKEN>, the camera named CAMERA_ID)
//                       device  ?camera=<id>, Authorization: Whitebox <signed token>
//                       guest   ?camera=<id>&guest=1 (asking to join with an invite), or
//                               ?guest=1&rendezvous=<rv> (setting a camera up: waits for its hello)
//   GET /api/ice      ICE servers (STUN, plus Cloudflare TURN when configured): devices only
//   POST /api/presence?camera=<id>  {"d":<device id>,"p":<sealed presence>}: a paired
//                     phone says whether it is home (sealed for the camera; no device
//                     signature, since a locked phone can't use its Secure Enclave keys)
//   GET /api/alert-image?camera=<id>&id=<image id>  an alert's picture, sealed for the
//                     phones that alert went to (fetched by their notification extension,
//                     which can't sign either); kept 10 minutes
const api = new Hono<AppEnv>()
  .use(async (c, next) => {
    await next();
    c.header("Cache-Control", "no-store");
  })
  // Unauthenticated: clients compare it with their socket's `welcome.build`
  // to detect a split brain after a deploy.
  .get("/version", (c) => c.json<VersionResponse>({ build: c.env.CF_VERSION.id }))
  .get("/ws", async (c) => {
    if (c.req.header("Upgrade") !== "websocket") return c.json({ error: "expected websocket" }, 426);
    const offered = (c.req.header("Sec-WebSocket-Protocol") ?? "").split(",").map((s) => s.trim());
    if (!offered.includes(SUBPROTOCOL)) return c.json({ error: `subprotocol ${SUBPROTOCOL} required` }, 400);
    // Devices name the camera they want (and must be in its registry).
    const camera = c.req.query("camera") ?? "";
    // Rebuild headers so a client can never supply X-Entity-* itself.
    const headers = new Headers({ Upgrade: "websocket", "X-Camera": camera });
    const token = deviceToken(c.req.raw);
    const camToken = cameraToken(c.req.raw);
    if (camToken) {
      // Checked by the hub (it must remember the nonce).
      headers.set("X-Entity-Kind", "camera");
      headers.set("X-Camera-Token", camToken);
      headers.set("X-Client-IP", c.req.header("CF-Connecting-IP") ?? "");
    } else if (await hasBearer(c.req.raw, c.env.CAMERA_TOKEN)) {
      headers.set("X-Entity-Kind", "camera");
      headers.set("X-Entity-Id", c.env.CAMERA_ID);
    } else if (token) {
      headers.set("X-Entity-Kind", "device");
      headers.set("X-Device-Token", token);
    } else if (c.req.query("guest") === "1") {
      headers.set("X-Entity-Kind", "guest");
      headers.set("X-Client-IP", c.req.header("CF-Connecting-IP") ?? "");
      const rv = c.req.query("rendezvous");
      if (rv && /^[A-Za-z0-9_-]{8,32}$/.test(rv)) headers.set("X-Rendezvous", rv);
    } else {
      return c.json({ error: "unauthorized" }, 401);
    }
    return hub(c.env).fetch(new Request("https://hub/ws", { headers }));
  })
  .get("/ice", async (c) => {
    const token = deviceToken(c.req.raw);
    const camera = c.req.query("camera") ?? "";
    if (!token || !(await hub(c.env).verifyDevice(camera, token, "ice"))) return c.json({ error: "unauthorized" }, 401);
    return c.json<IceResponse>({ iceServers: await iceServers(c.env) });
  })
  .post("/presence", async (c) => {
    const camera = c.req.query("camera") ?? "";
    const body = await c.req.json<{ d?: unknown; p?: unknown }>().catch(() => null);
    if (!body || typeof body.d !== "string" || typeof body.p !== "string") return c.json({ error: "bad request" }, 400);
    const status = await hub(c.env).presence(camera, body.d, body.p);
    return status === 204 ? c.body(null, 204) : c.json({ error: status === 404 ? "unknown device" : status === 429 ? "too many" : "bad request" }, status);
  })
  .get("/alert-image", async (c) => {
    const r = await hub(c.env).alertImage(c.req.query("camera") ?? "", c.req.query("id") ?? "", c.req.header("CF-Connecting-IP") ?? "");
    if (r === 429) return c.json({ error: "too many" }, 429);
    if (r === null) return c.json({ error: "not found" }, 404);
    return c.body(r, 200, { "Content-Type": "application/octet-stream" });
  })
  .get("/debug/sockets", async (c) => {
    if (!(await hasBearer(c.req.raw, c.env.CAMERA_TOKEN))) return c.json({ error: "unauthorized" }, 401);
    return c.json(await hub(c.env).debugSockets());
  });

const app = new Hono<AppEnv>()
  .route("/api", api)
  .all("/api/*", (c) => c.json({ error: "not found" }, 404))
  .get("/", (c) => c.text("whitebox relay. Cameras are viewed in the Whitebox iPhone app.\n"))
  .all("*", (c) => c.text("not found\n", 404));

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
