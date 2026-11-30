# whitebox-wyze

Our own camera stack for the Wyze Cam Pan v3 (Ingenic T31X) running thingino:
a safe Rust SDK and daemon on the camera, a Cloudflare Workers backend, and a PWA.

* `crates/`: the Rust camera SDK and tools (see [docs/architecture.md](docs/architecture.md))
* `web/`: one Cloudflare Worker: Hono API + Durable Object signaling hub, and the
  React (shadcn/ui) PWA it serves. Built and deployed together (see [web/README.md](web/README.md))
* `docs/hardware.md`: everything learned about this camera's hardware and vendor SDK
* `legacy/go-agent/`: the first Go prototype (P2P WebRTC via raptor's RTSP), parked

Quick start (camera at `$WB_HOST`, default 192.168.0.162, root SSH key installed):

```
cargo xtask sdk
cargo xtask stop-stock
cargo xtask run hwtest
cargo xtask run h264dump -- /tmp/dump.h264 150 --night
cargo xtask run motiontest -- 20
cargo test -p wb-core
```
