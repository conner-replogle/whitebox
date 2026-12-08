# whitebox

Open-source firmware for Ingenic T31 cameras, built for privacy.

Whitebox builds on a minimal [thingino](https://github.com/themactep/thingino-firmware)
image that runs one service, `whiteboxd`, written in Rust. Only phones you have
paired can see or control the camera, and everything between the camera and
those phones is end-to-end encrypted. There is no vendor account, no vendor cloud,
no RTSP or ONVIF, and no web UI.

## Target hardware

| | |
|---|---|
| SoC | Ingenic T31 (MIPS32r2, 128 MB RAM, 16 MB NOR flash) |
| Reference board | Ingenic T31X, GalaxyCore GC2053 (1080p), AltoBeam ATBM6031 (2.4 GHz Wi-Fi) |
| Firmware base | [thingino](https://github.com/themactep/thingino-firmware) (Linux 3.10.14, uClibc-ng) |

## Features

- Video, audio, controls and pairing are encrypted end to end between the
  camera and your phones. The relay is a Cloudflare Worker that forwards bytes
  it can't read or forge. See [docs/security.md](docs/security.md).
- You set the camera up by showing it a QR code from the app. The camera reads
  the code through its own lens, joins your Wi-Fi, and makes your phone its
  owner. Other phones can join only if an owner approves them.
- Native apps for iPhone (SwiftUI, iOS 26+) and Android (Jetpack Compose,
  Android 12+), both using WebRTC.
- Live 1080p30 H.264 video with Opus audio, and hold-to-talk.
- Pan and tilt, motion tracking, and object detection on the camera itself
  (YOLO11n INT8 on the T31's MXU2 SIMD unit).
- Recordings on the microSD card are encrypted with ChaCha20-Poly1305. The app
  shows them on a timeline with thumbnails.
- In privacy mode the camera sends no video or sound, records nothing, sends no
  alerts, and turns the lens down into its base so you can see it isn't looking.
- Over-the-air updates come from GitHub Releases and are signature-checked on
  the camera. An update keeps your Wi-Fi, pairing and recordings.
- Nothing extra listens on your network. There's no web server except
  thingino's setup hotspot, which runs only while the camera has no Wi-Fi, and
  no ONVIF, MQTT or VPN. On the LAN, only SSH and the WebRTC media port are open.

## First boot

Once a Whitebox image is flashed to the camera, it boots into setup mode and
ticks every 3 seconds. In the Whitebox app, tap **Set Up a Camera**, enter your
Wi-Fi details, and hold the QR code 20 to 30 cm from the lens.

> **Note:** current development images ship with SSH turned on (`WB_SSH=1`) and
> root's password set to `root`. Change or disable it with Developer Mode in the
> app (see [docs/security.md](docs/security.md)).

## Building from source

You need Linux on x86_64, Rust through rustup (`rust-toolchain.toml` pins the
nightly), and a [thingino](https://github.com/themactep/thingino-firmware)
checkout at the commit pinned in `xtask` (`THINGINO_REV`). Put the checkout in
`../thingino-firmware` or point `$THINGINO_DIR` at it, and set
`THINGINO_CAMERA` to your board's thingino profile.

```sh
WB_HOST=<camera-ip> cargo xtask sdk                             # toolchain, headers; copies libimp/libalog off a running camera
THINGINO_CAMERA=<profile> cargo xtask firmware                  # full 16 MiB image (~30 min the first time)
THINGINO_CAMERA=<profile> WHITEBOX_SSH_KEY=none cargo xtask firmware   # without your SSH key baked in
```

The build also needs the YOLO11n INT8 model (`yolo11n_int8.param` and `.bin`)
in `.sdk/models/`.

To work on a running camera at `$WB_HOST` (default `192.168.0.162`) with your
root SSH key installed:

```sh
cargo xtask stop-stock                 # stop thingino's streamer + motors-daemon
cargo xtask run hwtest                 # build, copy and run a test tool
cargo xtask daemon                     # build and restart whiteboxd
cargo test -p wb-core                  # host tests
```

### Repository layout

| Path | What |
|---|---|
| `crates/` | the Rust camera SDK (`imp`, `wb-device-t31`, `wb-media`, `wb-trust`, …) and `whiteboxd` ([architecture](docs/architecture.md)) |
| `firmware/` | the thingino config layer and post-build script for the image ([README](firmware/README.md)) |
| `deploy/thingino/` | boot script, supervisor and OTA flasher |
| `ios/`, `android/` | the phone apps ([iOS](ios/README.md), [Android](android/README.md)) |
| `web/` | the relay: Cloudflare Worker + Durable Object ([README](web/README.md)) |
| `proto/` | generated TypeScript protocol types and shared test fixtures |
| `docs/` | [architecture](docs/architecture.md), [hardware](docs/hardware.md), [security](docs/security.md) |
| `xtask/` | `cargo xtask`: SDK, cross builds, deploy, firmware, releases |

## Project status

Whitebox is early and changes quickly; the latest release is v0.2.x. Known
gaps:

- SSH is on by default, with a default password, while the project is in
  development (`WB_SSH=1`).
- Only the iOS app can install software updates.
- You have to build the phone apps yourself from `ios/` and `android/`.

## Contributing

Issues and pull requests are welcome.

- Read [docs/architecture.md](docs/architecture.md) and
  [docs/hardware.md](docs/hardware.md) before you change the camera code.
  libimp has a lot of undocumented behavior, and those docs record what we
  found on real hardware.
- If you change pairing, crypto or the protocol, the cross-language test
  vectors must still pass: `cargo test -p wb-trust`, `swift test` in
  `ios/WhiteboxKit`, and `./gradlew :kit:test` in `android/`.
- Please report security issues privately, not in a public issue.

## License

TODO: the project doesn't have a license yet. Vendored crates in `vendor/`
keep their own licenses, as do thingino and the Ingenic libraries.
