# whitebox-wyze

Our own camera stack for the Wyze Cam Pan v3 (Ingenic T31X) running thingino:
a safe Rust SDK and daemon on the camera, a Cloudflare Workers relay, and a
native iPhone app. Only paired iPhones can view or control the camera, end to
end encrypted ([docs/security.md](docs/security.md)).

* `crates/`: the Rust camera SDK and tools (see [docs/architecture.md](docs/architecture.md))
* `web/`: one Cloudflare Worker: the relay (Hono API + Durable Object hub) that
  forwards sealed messages it cannot read (see [web/README.md](web/README.md))
* `ios/`: the Whitebox iPhone app (Swift, SwiftUI, WebRTC; see [ios/README.md](ios/README.md))
* `android/`: the Whitebox Android app (Kotlin, Compose, WebRTC; see [android/README.md](android/README.md))
* `docs/security.md`: pairing, device approval and end-to-end encryption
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
