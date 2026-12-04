# web: the whitebox relay

One Cloudflare Worker: a Hono API and the hub Durable Object that relays
sealed messages between paired iPhones and cameras. It cannot read or forge
them (docs/security.md). There is no web viewer: cameras are viewed in the
iPhone app (../ios).

```
npm install
npm run dev        # wrangler dev: API + Hub DO on http://localhost:8787
npm run typecheck
npm run deploy     # wrangler deploy
npm run cf-typegen # regenerate worker/worker-configuration.d.ts after editing wrangler.jsonc
```

Cameras sign in with their identity keys and need no secret. The legacy
`CAMERA_TOKEN` (`.dev.vars` locally, `wrangler secret put` in production) only
serves a camera paired under `CAMERA_ID`; optionally `TURN_KEY_ID` +
`TURN_KEY_API_TOKEN`. `npm test` checks camera tokens made by wb-trust. `VIEWER_PASSWORD` and `SESSION_SECRET` are no longer
used and can be deleted.

```
worker/index.ts    routes: /api/version, /api/ws (camera | device | guest), /api/ice (devices)
worker/hub.ts      Hub DO: sockets, the camera's device registry, sealed-only routing, guest limits
worker/auth.ts     camera and device tokens (ECDSA P-256, WebCrypto); legacy bearer token
shared/api.ts      HTTP response shapes
../proto/ts        protocol types (generated: cargo xtask proto)
```

Who may connect:

* **camera**: `Authorization: WhiteboxCamera <token>` signed with its identity
  key; it is named by its key id (legacy: `Bearer <CAMERA_TOKEN>`, named
  `CAMERA_ID`). It publishes its device
  registry (`devices`); the hub closes sockets of devices no longer in it.
* **device**: `?camera=<id>` and `Authorization: Whitebox <token>`, signed by a
  key in that camera's registry, within 5 minutes of the hub's clock.
* **guest**: `?camera=<id>&guest=1`, for pairing and asking to join: at most 4,
  each for 3 minutes and 16 frames, sealed frames only.
