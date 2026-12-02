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
  `join` and `claim`, which carry the sender's `DeviceInfo`. The camera then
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
| `claim` | `secret`, `device: DeviceInfo` | the phone whose setup code the camera read |
| `join` | `secret`, `device: DeviceInfo` | anyone holding an owner's invite |

Camera → device:

| type | fields |
|---|---|
| `answer` | `session`, `sdp` |
| `error` | `session?`, `code` (ErrorCode), `message` |
| `paired` | `camera: CameraInfo`, `role` (`owner`/`member`): setup or join finished |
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
* **device**: `GET /api/ws?camera=<hub id>` with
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
  for `join` and setup (`&rendezvous=<rv>`: it receives the camera's
  `setup_hello`) only. Hub id `g-<uuid>`. Limits: at most 4 guest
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
it. The code carries a 128-bit secret that only the phone and the camera
know; everything after that is bound to it.

1. The camera is in **setup mode** while it has no owner (and hasn't read a
   code yet), and for 5 minutes after its button is held for 5 seconds
   (thingino-button touches `/run/whitebox/setup`; 20 seconds still
   factory-resets). It beeps, then ticks every 3 s while it looks. It searches
   about 3 frames a second (rxing, ~60 ms per 960×540 frame on the T31), holds
   day mode (the IR lights glare off a phone's glass), cycles its exposure
   target darker (a screen in a dark room blows out), and **does not record**
   (the footage would show the code and any Wi-Fi password in it).
2. The app (**Set Up a Camera**) shows `WB2:<secret>[:<ssid>:<password>]`:
   16 random bytes b64u, plus percent-encoded Wi-Fi details if the camera
   should join a network. 26–70 characters, QR version 2–5, small enough for
   the fixed-focus lens to read a blurry close-up.
3. The camera reads it, chimes, and starts saying **hello** every 2 s (kept on
   flash, so a Wi-Fi switch and restart don't lose it): a hub frame
   `{"type":"setup_hello","to":"rv:<rendezvous>","hello":"<b64u>"}` where
   `rendezvous = b64u(HKDF-SHA256(secret, info "whitebox.v2 setup rendezvous")[0..12])`
   and `hello = nonce[12] ‖ AES-256-GCM(HKDF(secret, info "whitebox.v2 setup key"),
   CameraInfo JSON, aad "whitebox.v2 setup hello")`. If the code has Wi-Fi
   details and the camera is on another network, it runs `wlan configure`
   and restarts.
4. The phone waits as a guest at the rendezvous (`?guest=1&rendezvous=<rv>`).
   It opens the hello (only a camera that read its code can seal one), pins
   that camera's keys, and sends a normal sealed `claim {secret, device}`.
5. The camera checks the secret (constant time), makes that device its only
   **owner** (any previous devices are revoked; invites and pending requests
   are dropped), publishes the registry, and answers `paired`.

Trade-off: unlike a code that carries the phone's own keys, someone who
photographs the screen while it is showing could race the phone to the claim.
The phone claims on the first hello (within about 2 s of the camera reading
the code), the secret is single-use, and a lost race shows as an error on the
phone.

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
* `/etc/whitebox/setup.json`: the setup secret, between reading a code and the claim.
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
