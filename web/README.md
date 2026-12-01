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

Local secrets go in `.dev.vars` (`CAMERA_TOKEN`); production secrets via
`wrangler secret put` (`CAMERA_TOKEN`, optionally `TURN_KEY_ID` +
`TURN_KEY_API_TOKEN`). `VIEWER_PASSWORD` and `SESSION_SECRET` are no longer
used and can be deleted.

```
worker/index.ts    routes: /api/version, /api/ws (camera | device | guest), /api/ice (devices)
worker/hub.ts      Hub DO: sockets, the camera's device registry, sealed-only routing, guest limits
worker/auth.ts     camera bearer token; device tokens (ECDSA P-256, WebCrypto)
shared/api.ts      HTTP response shapes
../proto/ts        protocol types (generated: cargo xtask proto)
```

Who may connect:

* **camera**: `Authorization: Bearer <CAMERA_TOKEN>`. It publishes its device
  registry (`devices`); the hub closes sockets of devices no longer in it.
* **device**: `?camera=<id>` and `Authorization: Whitebox <token>`, signed by a
  key in that camera's registry, within 5 minutes of the hub's clock.
* **guest**: `?camera=<id>&guest=1`, for pairing and asking to join: at most 4,
  each for 3 minutes and 16 frames, sealed frames only.
