# Security: paired devices and end-to-end encryption (protocol v2)

Only iPhones paired with a camera can watch it, play its recordings, take
photos from it or control it. The cloud (Cloudflare Worker + Durable Object
hub, TURN) relays bytes but cannot read or forge any of them. A camera is set up by showing it a QR code from the iPhone app (the
camera reads it through its own lens); every later device must be approved by
an owner device. The web viewer is removed.

## Threat model

* **Trusted:** the camera (root on it is game over anyway) and each paired
  device's Secure Enclave / keychain.
* **Untrusted:** the Worker, the hub Durable Object, Cloudflare TURN, the
  network, Apple push (later). A malicious hub can drop or delay messages
  (denial of service), but cannot read media, SDP or control messages, cannot
  impersonate a device or the camera, and cannot add a device.
* **Out of scope for this pass:** recordings at rest on the SD card are not
  encrypted (an attacker who takes the card can read it); push notifications.

## Why this is end to end

Media and control already run over WebRTC: DTLS-SRTP for audio and video, and
DTLS-SCTP for the `control` data channel. Their keys are negotiated directly
between the camera and the phone. The only weak point was that the DTLS
certificate fingerprints travel in the SDP through the hub, so a hub could
swap them and sit in the middle. In v2 every SDP travels **inside a sealed
box**: encrypted to the recipient's key and signed by the sender's key. The
fingerprints are therefore authenticated. That makes every DTLS session (and
so all live video, audio, talk-back, playback, photos and control) end to end
between the camera and one known device. TURN relays only ciphertext.

## Primitives

| | |
|---|---|
| Curve | NIST P-256 everywhere (the Secure Enclave only does P-256) |
| Public key encoding | X9.63 uncompressed point, 65 bytes (`04‖x‖y`) |
| Signature | ECDSA P-256 / SHA-256, raw `r‖s` (64 bytes). Verifiers must accept high-S (CryptoKit does not normalise) |
| Encryption | HPKE (RFC 9180), mode base, DHKEM(P-256, HKDF-SHA256) `0x0010`, HKDF-SHA256 `0x0001`, AES-256-GCM `0x0002` (CryptoKit `P256_SHA256_AES_GCM_256`) |
| Hash | SHA-256 |
| Text encoding of bytes | `b64u` = base64url without padding |
| Key id | `b64u(SHA-256(sig_pub)[0..16])`: 22 characters. A device's id and the camera's key id |

Each party has two key pairs: a **signing** key (`sig`) and an HPKE
**key agreement** key (`kem`). On the iPhone both live in the Secure Enclave
when one is available (keychain fallback in the simulator), stored
`WhenUnlockedThisDeviceOnly`, so they never leave the phone and are not
backed up. On the camera they are in `/etc/whitebox/identity.json` (mode 600,
on the flash overlay), and are generated on first start.

## Sealed box

The one message format that crosses the hub between a device and the camera:

```json
{"v":2,"type":"sealed","to":"<hub id>","enc":"<b64u 65 bytes>","ct":"<b64u>"}
```

The hub sets `from` (the sender's hub id). `to`/`from` are routing only: they
are not trusted.

Sealing, with recipient KEM public key `R` and sender signing key `S`:

1. `(enc, ctx) = HPKE.SetupBaseS(R, info = "whitebox.v2 sealed")`
2. `body` = UTF-8 JSON (below)
3. `sig = ECDSA_Sign(S, "whitebox.v2 sealed-body" ‖ 0x00 ‖ enc ‖ body)` (64 bytes)
4. `ct = ctx.Seal(aad = "", pt = sig ‖ body)`

Body:

```json
{"from":"<sender key id>","to":"<recipient key id>","ts":1764547200000,"n":"<b64u 16 random bytes>","msg":{"type":"offer", ...}}
```

Opening: decrypt with the recipient's KEM private key; split off the first 64
bytes as `sig`; parse `body`; require `body.to` == own key id; find the
sender's signing key for `body.from` (below); verify `sig` over
`"whitebox.v2 sealed-body" ‖ 0x00 ‖ enc ‖ body` (the exact received bytes). The camera rejects a
repeated `n` (it remembers the last 512). `ts` is informational: the camera's
clock may be wrong before NTP. A replayed offer is harmless anyway: the
attacker cannot finish the DTLS handshake without the device's DTLS key.

Sender keys:

* Camera opening: `body.from` must be a registered device, **except** for
  `join`, which carries the sender's `DeviceInfo`. The camera then
  uses `device.sig_pub`, and requires `keyid(device.sig_pub) == body.from`.
* Device opening: `body.from` must be the camera's key id pinned at pairing
  (from the invite, or from the setup answer, see below), verified with the
  pinned camera `sig_pub`.

### Messages inside a sealed box (`msg.type`)

Device → camera:

| type | fields | who |
|---|---|---|
| `offer` | `session`, `sdp` | registered device |
| `hangup` | `session` | registered device |
| `setup_done` | (none) | the phone that set the camera up: stop announcing |
| `join` | `secret`, `device: DeviceInfo` | anyone holding an owner's invite |

Camera → device:

| type | fields |
|---|---|
| `answer` | `session`, `sdp` |
| `error` | `session?`, `code` (ErrorCode), `message` |
| `paired` | `camera: CameraInfo`, `role` (`owner`/`member`), `setup?`: set up (with the setup code's secret) or join approved |
| `join_pending` | `request_id`, `safety`: waiting for an owner |
| `join_denied` | `request_id` |
| `join_request` | `request: PendingJoin`: to owners, when someone asks to join |
| `event` | `event: CameraEvent` (motion) |
| `revoked` | (none): this device was removed |

```
DeviceInfo  {id, name, model, sig_pub, kem_pub}
CameraInfo  {id (key id), hub_id, name, sig_pub, kem_pub}
PendingJoin {request_id, device: DeviceInfo, safety, requested_ms}
```

## Hub (Worker + Durable Object), v2

WebSocket subprotocol `whitebox.v2`; frames carry `"v":2`. Three kinds of
socket:

* **camera**: `Authorization: Bearer <CAMERA_TOKEN>` (unchanged). After
  `welcome` it publishes the device registry to the hub:
  `{"v":2,"type":"devices","devices":[{"id":"…","sig_pub":"…"}]}` (no `to`).
  The hub stores it and closes the sockets of devices no longer listed.
  The camera's hub id is `CAMERA_ID`, as before.
* **device**: `GET /api/ws?camera=<hub id>` (the camera may be left out: a
  phone that just set a camera up doesn't know its id, and the hub looks in
  every registry) with
  `Authorization: Whitebox <token>`, where
  `token = b64u(payload) + "." + b64u(sig)`,
  `payload = {"d":"<device id>","t":<unix ms>}` (JSON), and
  `sig = ECDSA_Sign(dev_sig, "whitebox.v2 hub-auth" ‖ 0x00 ‖ b64u(payload))` over the ASCII of the
  first part. The hub requires `|t − now| ≤ 5 min` and `d` in the registry, and
  verifies with the registered `sig_pub`. The socket's hub id is the device
  id; a new socket for the same device replaces the old one. The same header
  authorises `GET /api/ice`.
  This check only keeps strangers off the relay. Security comes from the
  sealed boxes.
* **guest**: `GET /api/ws?camera=<hub id>&guest=1` with no credentials, used
  for `join` only. Hub id `g-<uuid>`. Limits: at most 4 guest
  sockets (the oldest is closed), each closed after 3 minutes, and at most 16
  frames per socket. A guest may send only `sealed` frames.

Routing: devices and guests may address only the camera. The camera may
address one device or guest id (no broadcast: each box is encrypted to one
recipient). Hub-level messages: `hello`, `welcome`, `ping`/`pong`, `cameras`
(presence, to devices), `error` (hub errors such as `camera_offline`,
`unauthorized`), `sealed`, `devices`.

Removed from v1: `offer`, `answer`, `hangup`, `event` as hub messages (they
are sealed now); the password login, session cookie and the PWA.

## Setting up a camera (first owner)

The camera reads a QR code the phone shows it, through its own lens. Being
close enough to hold a phone up to the camera is the proof that you may own
it; the code carries the phone's keys, so nothing on the network (the hub
included) can claim the camera or stand in for the phone.

1. The camera is in **setup mode** while it has no owner, and for 5 minutes
   after its button is held for 5 seconds (thingino-button touches
   `/run/whitebox/setup`; holding 20 seconds still factory-resets). It beeps
   (two rising tones) and searches a frame about once a second.
2. In the app, **Set Up a Camera**: the Wi-Fi name and password, then a code:
   `whitebox://setup?v=2&n=<phone name>&m=<model>&k=<sig key>&e=<kem key>&s=<secret>[&w=<ssid>&p=<password>]`
   (keys as compressed P-256 points, b64u; `s` 16 random bytes; values
   percent-encoded; about 230 characters, QR version 11). The phone holds it
   up to the lens at full brightness.
3. The camera reads it (`crates/wb-trust/src/setup.rs`), makes that phone its
   only **owner** (any previous devices are revoked; invites and pending
   requests are dropped), publishes the registry to the hub, chimes, and joins
   the Wi-Fi network (`wlan configure`, then a restart) unless it is already on it.
4. Meanwhile the phone keeps opening a device socket without a camera id; the
   hub lets it in once the registry names it. The camera sends `paired
   {camera, role, setup: <secret>}` sealed to the phone's KEM key from the code,
   every 3 s (kept on flash across the Wi-Fi restart) until the phone answers
   `setup_done`. The phone accepts it only if it decrypts, echoes the secret
   (only a camera that read the code knows it) and is signed by the key it
   names; it then pins that camera.

## Adding a device (owner approval)

1. On an owner phone: **Devices → Add iPhone** sends `create_invite` on the
   control channel. The camera returns `invite {secret, expires_ms}` (10 min,
   one use, at most 3 open). The owner phone shows a QR code / share link:
   `whitebox://join?v=2&hub=…&cam=…&name=…&sig=…&kem=…&s=<invite secret>&by=<owner name>`
2. The new phone scans it, connects as a guest and sends sealed
   `join {secret, device}`.
3. The camera checks the invite and keeps a pending request (at most 4, 10 min).
   It answers `join_pending {request_id, safety}` to the new phone, and sends
   `join_request {request}` to every owner (on open control channels and
   sealed through the hub).
4. Both phones show the **safety code**: 8 digits shown as `1234 5678`,
   `u64_be(SHA-256("whitebox.v2 safety" ‖ 0x00 ‖ camera sig_pub ‖ device sig_pub)[0..8]) mod 10^8`,
   zero-padded. The owner checks the codes match (in person or over a call),
   then approves with Face ID: `approve_join {request_id, owner}` on the control
   channel (or `deny_join`).
5. The camera registers the device, publishes the registry, and sends
   `paired {camera, role}` sealed to the new device, which stays connected as a
   guest until then (or retries `join` with the same secret, which returns
   the request's current state).

Owners can `revoke_device {device_id}` (not the last owner). The camera
removes it, ends its sessions, publishes the registry (the hub drops its
socket) and sends it `revoked`. Members can watch and control but cannot
invite, approve or revoke.

## Control channel additions (DTLS data channel, `ControlFrame` v2)

Requests (device → camera, owner-only marked ✱): `list_devices`,
`create_invite`✱, `approve_join {request_id, owner}`✱, `deny_join {request_id}`✱,
`revoke_device {device_id}`✱.
Responses/pushes: `devices {devices: [DeviceSummary], pending: [PendingJoin], you}`,
`invite {secret, expires_ms}`, `join_request {request}`.

```
DeviceSummary {id, name, model, role, added_ms, added_by?}
```

The camera knows which device each data channel belongs to: the device that
sealed the offer that created the peer.

## On the camera

* `/etc/whitebox/identity.json`: `{"sig":"<b64u 32-byte scalar>","kem":"<b64u 32-byte scalar>"}`, mode 600.
* `/etc/whitebox/devices.json`: the registry (atomic replace), and `WB_NAME`
  (camera name, default `Pan v3`).
* `/etc/whitebox/setup.json`: while announcing `paired` after setup.
* Code: `crates/wb-trust` (keys, sealed boxes, registry, pairing and invite
  policy). It is pure and tested on the host; whiteboxd only wires it in.

## On the iPhone

* Keys in the Secure Enclave (`SecureEnclave.P256.Signing` and `.KeyAgreement`);
  their opaque handles are in the keychain, `WhenUnlockedThisDeviceOnly`.
* Paired cameras (hub, ids, pinned keys, role) are in the keychain.
* Photos are frames taken from the decrypted stream on the phone and stored
  in the app's container with `NSFileProtectionComplete`. Exporting to the
  photo library is an explicit user action.
* Approving a join and revoking a device require Face ID / passcode
  (LocalAuthentication).

## Test vectors

`proto/fixtures/crypto/` holds fixed keys and sealed boxes produced by Rust
(`wb-trust`) and by Swift (`WhiteboxKit`). Each side's tests open the other
side's boxes and verify its signatures and safety codes, so the two
implementations cannot drift apart.
