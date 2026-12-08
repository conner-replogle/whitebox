# web: the whitebox relay

One Cloudflare Worker: a Hono API and the `Hub` Durable Object that relays
sealed messages between paired mobile apps and cameras, accounts for E2E cloud
recordings in R2, delivers APNs push alerts, and collects debug feedback in D1.
It cannot read or forge sealed messages (`docs/security.md`).

```
npm install
npm run dev        # wrangler dev: API + Hub DO on http://localhost:8787
npm run typecheck  # tsc -p tsconfig.worker.json
npm test           # node --test worker/tests/*.test.ts
npm run deploy     # wrangler deploy
npm run cf-typegen # regenerate worker/worker-configuration.d.ts after editing wrangler.jsonc
```

Cameras sign in with their identity keys and need no secret. The legacy
`CAMERA_TOKEN` (`.dev.vars` locally, `wrangler secret put` in production) only
serves a camera paired under `CAMERA_ID`; optionally `TURN_KEY_ID` +
`TURN_KEY_API_TOKEN`, `APNS_KEY_ID` + `APNS_KEY`, and `DASH_TOKEN` for the
`/feedback` diagnostics dashboard.

## Structure

```
shared/api.ts                Strongly-typed HTTP request/response & Hub RPC contracts
worker/
  index.ts                   Worker entrypoint: exports default fetch handler, Hub DO, and AppType
  app.ts                     Hono application composition (importable in Node tests without workerd)
  env.ts                     Bindings, HubEnv, AppVariables, and Hub DO stub helper
  lib/
    base64.ts                Base64url + UTF-8 helpers
    http.ts                  Typed JSON body parsing, error responses, cookies, HTTP byte-range parser
    rate-limit.ts            Reusable sliding-window rate limiters
  auth/
    crypto.ts                Constant-time compare, keyId, ECDSA P-256 camera & device token verification
    headers.ts               Authorization header extractors (Bearer, Whitebox, WhiteboxCamera)
    middleware.ts            Hono auth & binding guard middlewares (R2, D1, camera, dashboard admin)
  services/
    apns.ts                  APNs JWT provider token cache and HTTP/2 push delivery
    turn.ts                  STUN + Cloudflare Realtime TURN credential fetcher
  cloud/
    keys.ts                  R2 key validation, object kinds, and size limits
    store.ts                 DO SQLite accounting for cloud_objects and cloud_quotas
  feedback/
    store.ts                 D1 feedback_reports CRUD repository
    dashboard.ts             Built-in /feedback diagnostics HTML dashboard
  hub/
    Hub.ts                   Hub Durable Object: WebSocket hibernation, admission, routing, alarms, RPCs
    types.ts                 Protocol constants, limits, socket attachment types, client IP bucketing
    nonces.ts                DO SQLite single-use token nonce store
    alert-images.ts          DO SQLite sealed alert-image store with TTL and retention
    registry.ts              DO KV persistence for camera device registries, guest open state, and presence
  routes/
    validators.ts            Runtime request body validators producing strongly-typed payloads
    relay.ts                 /api/version, /api/ws, /api/ice, /api/presence, /api/alert-image, /api/debug/sockets
    cloud.ts                 /api/cloud/{keyring,object,delete,list,usage,quota}
    feedback.ts              /api/feedback, /api/feedback/{login,logout,reports,reports/:id}
  tests/                     Unit tests (auth, cloud, validators, rate limiters) and HTTP route tests
../proto/ts                  Protocol types (generated: cargo xtask proto)
```

## Who may connect

* **camera**: `Authorization: WhiteboxCamera <token>` signed with its identity
  key; it is named by its key id (legacy: `Bearer <CAMERA_TOKEN>`, named
  `CAMERA_ID`). It publishes its device registry (`devices`); the hub closes
  sockets of devices no longer in it.
* **device**: `?camera=<id>` and `Authorization: Whitebox <token>`, signed by a
  key in that camera's registry, within 5 minutes of the hub's clock.
* **guest**: `?camera=<id>&guest=1` (invite join) or `?guest=1&rendezvous=<rv>`
  (setup), capped per IP and pool, limited to 3 minutes and 16 frames, sealed
  frames only.
