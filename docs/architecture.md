# Architecture

whitebox is an end-to-end stack for Ingenic T31 cameras: a Rust camera
daemon on thingino's kernel, a Cloudflare Workers relay, and a native iPhone app.
Only paired iPhones can view or control a camera, end to end encrypted
(docs/security.md).

## Layers (camera)

```
L5  apps        whiteboxd (daemon)          wb-tools (bring-up/diagnostics)
L4  services    wb-media (recording/playback)   wb-trust (paired devices, sealed boxes)
L3  device      wb-device-t31  ── Ingenic T31 camera as a wb-core device
L2  contract    wb-core        ── traits + types + pure policy, no unsafe
L1  drivers     imp (safe libimp)   t31-hal (kernel)   opus (libopus)   wb-os (poll/signals/lock/entropy)
L0  ffi         imp-sys (bindgen over vendor headers)
```

Rules:
* A crate depends only on layers below it. Only `wb-device-*` may use `imp` or
  `t31-hal`. `wb-tools` may reach L1 directly, for diagnostics only.
* `unsafe` lives in L0/L1 only (`wb-os` exists so apps can poll, catch signals and lock without it). `wb-core`, `wb-device-t31` and everything above are
  `#![forbid(unsafe_code)]`.
* L2 and L4 build and test on the host with no vendor SDK (`cargo test -p wb-core`).
  Policy (day/night hysteresis, motion debouncing) is pure: time is an input.

## Safety model (L1)

* **Ownership graph.** Each handle holds an `Rc` to what it depends on
  (`Encoder` → `EncoderGroup` → `System`; `Binding` → both ends; `MotionDetector` →
  `IvsGroup` → `System`). A parent can never be destroyed before a child, in any drop order.
* **Vendor teardown order inside `Drop`.** Whichever object goes first stops the root
  FrameSource before anything downstream is unbound or destroyed. Teardown never aborts:
  failures are logged and the rest still runs. Partial bring-up failures unwind exactly
  the completed stages.
* **Single owner.** libimp handles are `!Send`/`!Sync`; one thread drives them.
  `System::init` succeeds once per process.
* **Zero-copy frames.** `Encoder::get_stream` borrows the channel mutably and returns a
  `Stream` over encoder memory: one outstanding frame, released in order on drop. The
  `wb-core::VideoSource` trait keeps this across the abstraction via a GAT
  (`type Frame<'a>`).
* **Vendor quirks absorbed in L1**, not in callers (e.g. non-blocking `GetStream`).
* Kernel resources (`/dev/motor`, GPIOs we exported, LEDs, IR-cut, watchdog) are
  released/de-energised on drop.

## Device composition (L3)

`wb_device_t31::T31Camera::open(&Config)` brings up only the requested subsystems:

| Subsystem | Pipeline | Trait |
|---|---|---|
| video | FrameSource 0 (1080p) → encoder group 0 / chn 0 (H.264/H.265) | `VideoSource` |
| motion | FrameSource 1 (640×360, scaled) → IVS group 0 / chn 0 (move) | `MotionSensor` |
| night | IR-cut + IR LED + ISP running mode | `NightVision` |
| ptz | `/dev/motor` | `Ptz` |
| snapshots | JPEG chn 2 in encoder group 0 | `Snapshot` |
| mic / speaker | AI dev 1 / AO dev 0 (independent of the video system) | `AudioSource` / `AudioSink` |

Struct field order is the drop order; `Drop` impls stop sources before fields unbind.

## Build

```
cargo xtask sdk                  # toolchain, vendor headers, device libs (once)
cargo xtask build                # cross-build wb-tools
cargo xtask stop-stock           # free the hardware from thingino's daemons
cargo xtask run h264dump -- /tmp/x.h264 150 --night
cargo test -p wb-core            # host tests
```

Vendor headers and libraries are fetched, never committed (Ingenic grants no license).
Target spec: `targets/mipsel-thingino-linux-uclibc.json` (hard-float, matches thingino gcc).

## whiteboxd

```
signaling thread ── TLS WebSocket (rustls+ring, webpki roots) ── cloud hub DO
        │  opens/seals boxes, runs pairing/join policy (wb-trust, shared with the media loop)
        │ channel + wake pipe
media thread: poll(udp, encoder eventfd, wake pipe; ≤10 ms while audio is live)
   ├─ str0m Rtc per viewer (≤3), one UDP socket, demux via Rtc::accepts
   ├─ video: encoder frame (zero-copy slice) → each viewer's live video mid
   ├─ audio: mic (non-blocking) → Opus (complexity 3) → live audio mid
   ├─ "control" data channel: ptz | night | state | recordings/playback | devices (owner: invite/approve/revoke)
   ├─ STUN (own client on the media socket) → server-reflexive candidate
   └─ AutoDayNight policy every 1 s (IR-cut + illuminator + ISP mode)
```

Signaling (non-trickle, protocol v2): every message between a device and the camera is a
sealed box (HPKE to the recipient, ECDSA-signed by the sender; docs/security.md), so the
DTLS fingerprints in the SDP are authenticated end to end. Device → `offer {session, sdp}`;
camera → `answer {session, sdp}` or `error`; device → `hangup {session}`. Offers come only
from devices in the camera's registry (`/etc/whitebox/devices.json`). The device offers 4
m-lines (live video, live audio sendrecv for talk-back, recorded video, recorded audio) per
whitebox-rebirth; the recorded pair carries playback.

Config: `/etc/whitebox/env` (`WB_SERVER`, optional `WB_FPS`, `WB_BITRATE`, `WB_AUDIO=0`,
`WB_NIGHT=auto|day|night`, `WB_NAME` (camera name shown in the app), `WB_MAX_VIEWERS` (default 2; a viewer in playback counts and gets no
live stream; at the cap new viewers are refused with `busy`), `WB_OPUS_COMPLEXITY`, `WB_STUN`). The camera's keys
are in `/etc/whitebox/identity.json` (made on first start); it signs in to the relay with them. A legacy
`/etc/whitebox/token`, if present, is used instead (a camera paired under the relay's `CAMERA_ID`). `cargo xtask daemon` deploys and restarts it safely (and removes
thingino-button: whiteboxd handles the button itself, button.rs). Setup: the camera reads a QR code from the
iPhone app through its lens (setup.rs, docs/security.md).

Vendored patches (in `vendor/`, see each README): `getrandom` 0.2 uClibc fallback,
`str0m-rust-crypto` without aws-lc.

## Cloud and app

`web/` is a single Cloudflare Worker: a Hono API with a Durable Object hub that
relays sealed boxes between paired devices and the camera, and hands out TURN
credentials to paired devices. It is untrusted: it cannot read or forge what it
relays. See [web/README.md](../web/README.md).

`ios/` is the iPhone app (Swift 6, SwiftUI, WebRTC): pairing by QR code, live
view, talk-back, PTZ, night mode, recordings timeline and playback, photos,
and device management (owners invite new iPhones and approve them with Face
ID). Its keys live in the Secure Enclave. A camera is set up by holding the
app's setup code up to its lens. See [ios/README.md](../ios/README.md).
