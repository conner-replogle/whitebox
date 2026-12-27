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
  network, Apple push (APNs). A malicious hub can drop or delay messages
  (denial of service), but cannot read media, SDP or control messages, cannot
  impersonate a device or the camera, and cannot add a device.
* **Physical access** to the camera is not defended: holding its button for
  5 s lets whoever then shows it a setup code become its only owner (by
  design), and its keys (including the recording key) are on its flash with
  no secure element to protect them. Recordings are sealed, so a card taken
  *without* the camera reveals only timing and sizes (see "Recordings").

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
repeated `n` (it remembers the last 512). `ts` is the sender's clock; the
camera's own clock may be wrong before NTP, so it never compares `ts` with
it. Instead it keeps, per paired device, the newest `ts` seen (on flash in
`replay.json`, saved when it moves 5 min) and refuses a box more than 10 min
older than that, so a box recorded before a restart can't be replayed after
it, when the nonce memory is empty. A replayed offer is harmless anyway: the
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
| `notify` | `settings: {token, env, key, mode}` | registered device (see "Push alerts") |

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

* **camera**: `Authorization: WhiteboxCamera <token>`, signed with the
  camera's identity key: `token = b64u(payload) + "." + b64u(sig)`,
  `payload = {"k":"<b64u sig_pub>","t":<unix ms>,"n":"<b64u 12 random bytes>"}`,
  `sig = ECDSA-P256-SHA256(camera sig, "whitebox.v2 camera-auth\0" ‖ b64u(payload))`.
  The hub checks the signature against `k`, the time (±5 minutes) and that
  the nonce is new, and names the camera `key_id(k)`: its hub id is its
  identity id, so only the key's holder can be that camera, and there is
  no secret to share or install. A made-up identity costs nothing, so camera
  sign-ins are rate-limited (10 a minute per client address, 120 in all).
  Its own context string keeps a device token from passing as a camera's.
  Legacy: `Authorization: Bearer <CAMERA_TOKEN>` is the camera named
  `CAMERA_ID`, for a camera paired under that name (whiteboxd uses it while
  `/etc/whitebox/token` exists). After `welcome` the camera publishes the
  device registry to the hub:
  `{"v":2,"type":"devices","devices":[{"id":"…","sig_pub":"…"}]}` (no `to`).
  The hub stores it and closes the sockets of devices no longer listed.
* **device**: `GET /api/ws?camera=<hub id>` with
  `Authorization: Whitebox <token>`, where
  `token = b64u(payload) + "." + b64u(sig)`,
  `payload = {"d":"<device id>","t":<unix ms>,"c":"<camera hub id>","p":"ws"|"ice","n":"<b64u 12 random bytes>"}` (JSON), and
  `sig = ECDSA_Sign(dev_sig, "whitebox.v2 hub-auth" ‖ 0x00 ‖ b64u(payload))` over the ASCII of the
  first part. The hub requires `|t − now| ≤ 5 min`, `d` in the registry, `c`
  the requested camera, `p` the endpoint (`ws` here, `ice` for
  `GET /api/ice`), and a nonce `n` it hasn't seen (it keeps them, in its
  SQLite, until they expire), and verifies with the registered `sig_pub`. So a
  captured token can't be reused. The socket's hub id is the device id; a new
  socket for the same device replaces the old one. A device socket may address
  only the camera it connected for, and a camera's `devices` closes only its
  own devices' sockets. Clients use `https` only (invite links naming an
  `http` relay are refused).
  This check only keeps strangers off the relay. Security comes from the
  sealed boxes.
* **guest**: `GET /api/ws?camera=<hub id>&guest=1` with no credentials, used
  for `join` and setup (`&rendezvous=<rv>`: it receives the camera's
  `setup_hello`) only. Hub id `g-<uuid>`. Guests are what a stranger can use
  to make the camera work (it must open every box), so they are bounded:
  * The camera tells the hub `{"v":2,"type":"guests","open":<bool>}` whenever
    it starts or stops expecting a guest (it read a setup code, or an invite or
    a join request is open). While closed, the hub refuses new invite guests
    (403) and drops every guest's `sealed` frames. Setup guests may still
    connect (the phone waits before the camera reads its code).
  * At most 6 new guest sockets a minute per client address (IPv4, or IPv6
    /64) and 60 in all (429).
  * Setup guests and invite guests have separate pools of 8. A client holds
    at most 2 in a pool (its own oldest is closed); when a pool is full, new
    guests are refused (503), never pushed out.
  * Each socket closes after 3 minutes or 16 frames (every frame counts,
    malformed or not). Guests may send `hello`, `ping` and `sealed` only.
* Any frame over 64 KiB closes its socket (1009); the camera accepts at most
  256 KiB.

The camera also limits itself: a box from a sender that isn't a paired device
is dropped unopened unless the camera expects a guest, and such boxes are
opened at most 6 at once, then one per 2 s. Boxes the hub labels as from a
paired device have their own budget (20 at once, then one a second): a hostile
hub could put a paired id on junk to make the camera open it. Sealing and opening run without
the registry lock, so the media loop never waits on them.

* **presence**: `POST /api/presence`, no credentials (see "Push alerts"):
  relayed only for a device in the named camera's registry.

Routing: devices and guests may address only the camera. The camera may
address one device or guest id (no broadcast: each box is encrypted to one
recipient). Hub-level messages: `hello`, `welcome`, `ping`/`pong`, `cameras`
(presence, to devices), `error` (hub errors such as `camera_offline`,
`unauthorized`), `sealed`, `devices`, and for alerts `push` (camera → hub),
`push_failed` and `presence` (hub → camera).

Removed from v1: `offer`, `answer`, `hangup`, `event` as hub messages (they
are sealed now); the password login, session cookie and the PWA.

## Setting up a camera (first owner)

The camera reads a QR code the phone shows it, through its own lens. Being
close enough to hold a phone up to the camera is the proof that you may own
it. The code carries a 128-bit secret that only the phone and the camera
know; everything after that is bound to it.

1. The camera is in **setup mode** while it has no owner (and hasn't read a
   code yet), and for 5 minutes after its button is held for 5 seconds and
   released (whiteboxd's button.rs touches `/run/whitebox/setup`; held 20
   seconds and released, it factory-resets with `firstboot -f`). The button
   blips when pressed, double-beeps at 5 s and gives three low beeps at 20 s.
   Setup mode beeps, then ticks every 3 s while it looks. It searches
   about 3 frames a second (rxing, ~60 ms per 960×540 frame on the T31), holds
   day mode (the IR lights glare off a phone's glass), cycles its exposure
   target darker (a screen in a dark room blows out), and **does not record**
   (the footage would show the code and any Wi-Fi password in it).
2. The app (**Set Up a Camera**) shows `WB2:<secret>[:<ssid>:<password>]`:
   16 random bytes b64u, plus percent-encoded Wi-Fi details if the camera
   should join a network. Anyone who can show the lens a code in setup mode
   controls those details, and thingino's `wlan configure` writes the name
   into `wpa_supplicant.conf` unescaped, so both sides require: a name of
   1–32 bytes without control characters, `"` or `\`, not starting with
   `-`; a password of 8–63 printable ASCII characters, not starting with `-`. 26–70 characters, QR version 2–5, small enough for
   the fixed-focus lens to read a blurry close-up.
3. The camera reads it, chimes, and starts saying **hello** every 2 s (kept on
   flash, so a Wi-Fi switch and restart don't lose it): a hub frame
   `{"type":"setup_hello","to":"rv:<rendezvous>","hello":"<b64u>"}` where
   `rendezvous = b64u(HKDF-SHA256(secret, info "whitebox.v2 setup rendezvous")[0..12])`
   and `hello = nonce[12] ‖ AES-256-GCM(HKDF(secret, info "whitebox.v2 setup key"),
   CameraInfo JSON, aad "whitebox.v2 setup hello")`. If the code has Wi-Fi
   details and the camera is on another network, it runs `wlan configure`
   and restarts. The switch is a trial (`wifi.rs`): the old
   `wpa_supplicant.conf` is kept in `/etc/whitebox/wifi-previous.conf` until
   the new network connects; if it hasn't within 45 s, the camera says why
   (not in range, or the password may be wrong), puts the old network back,
   restarts and listens for a new code. Normal setup and button cues use
   chimes only; spoken prompts (`onboard.rs`, `voice.rs`) play only to
   diagnose problems (bad/unusable QR code, network not in range or wrong
   password, restoring previous Wi-Fi, no router address, server unreachable,
   or setup timed out).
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
removes it, ends its sessions, sends it `revoked`, then publishes the
registry (the hub drops its socket). A phone forgets a camera only on that
sealed `revoked`: a relay refusal (401) is not authenticated, so it shows an
error and keeps the pairing. Members can watch and control but cannot
invite, approve or revoke.

## Push alerts (motion) and "quiet at home"

When motion starts, the camera alerts paired phones through Apple push. The
camera decides who is alerted, so the relay never learns who is home.

**Settings (phone → camera, sealed).** On every hub connect the app sends
`notify {settings: {token, env, key, mode}}`: its APNs token (hex; empty for
none) and gateway (`sandbox` for development builds), a **push key** (32
random bytes it made for this camera), and a mode:

| mode | alert when motion starts… |
|---|---|
| `always` | every time |
| `away` | unless this phone is home |
| `everyone_away` (default) | unless any phone paired with the camera is home |
| `off` | never |

The camera keeps these in `/etc/whitebox/notify.json` (mode 600: it holds the
push keys), drops a device's entry when it is revoked, sends at most one alert
per phone a minute, and forgets a token Apple reports dead.

**Alert (camera → hub → Apple → phone).** The camera seals a note
`{camera, name, kind: "motion", at_ms}` with the phone's push key:
`b64u(nonce[12] ‖ AES-256-GCM(key, note JSON, aad "whitebox.v2 push" ‖ 0x00 ‖ camera key id))`,
and sends the hub `{"type":"push","to":<device id>,"token","env","camera","payload"}`.
The hub refuses devices not in that camera's registry, allows 30 a minute per
camera, and posts to APNs (token auth: `APNS_KEY`, `APNS_KEY_ID`,
`APNS_TEAM_ID`, `APNS_TOPIC`) a generic alert ("Motion detected",
`mutable-content`, collapse id per camera, expiring after 5 minutes) with
`{"c": camera key id, "p": payload}`. On the phone the **WhiteboxNotify**
notification service extension opens the note with the push key and shows
the camera's name. If it can't, the generic text shows. Failures come back
to the camera as `push_failed {device, status, reason, gone}`.

**Alert picture.** A push holds 4 KB, so an alert's picture is kept by the
relay, sealed. About 0.7 s after motion starts the camera takes a 640x360 JPEG
(see "Thumbnails"), makes a fresh 32-byte key K and 16-byte id for this alert,
and sends the hub `{"type":"alert_image","image":<id>,"blob":b64u(nonce[12] ‖
AES-256-GCM(K, len u32 LE ‖ JPEG ‖ zeros to 40 KiB, aad "whitebox.v2
alert-image" ‖ 0x00 ‖ camera key id ‖ 0x00 ‖ id ‖ 0x00 ‖ at_ms))}`, then the
pushes. Each alerted phone's note (sealed with its own push key) carries
`img: {id, key: K}`, unless that phone turned pictures off (`images: false`
in its settings). The alerts wait up to 3 s for the picture and go without one
if it doesn't come. The hub keeps blobs (all exactly the same size) for 10
minutes, at most 10 a minute and 20 per camera, and serves them by id at
`GET /api/alert-image?camera=<hub id>&id=<id>` (no signature: the extension
runs on a locked phone; 60 fetches a minute per client address). The
extension finds the relay in a keychain item shared with it (`push-relays`:
server and hub id per camera, no secrets), checks the AAD, and attaches the
picture. The relay learns that an alert had a picture and when phones fetch
it; it can't open it, swap in another alert's picture, or forge one. A phone
not alerted never gets K. Lock-screen previews follow iOS's Show Previews.

**Presence (phone → hub → camera).** The app can keep a **home** geofence
(`CLMonitor`, about 150 m, "Always" location access). The phone's location
never leaves it; it reports only home/away, on each crossing. A geofence
usually wakes the app while the phone is locked, when its Secure Enclave keys
(`WhenUnlockedThisDeviceOnly`) can't sign a hub token or seal a box, so
presence uses the push key instead:
`POST /api/presence?camera=<hub id>` with `{"d": <device id>, "p": blob}`,
`blob = b64u(nonce[12] ‖ AES-256-GCM(HKDF-SHA256(push key, info "whitebox.v2 presence"), {"home","ts"} JSON, aad "whitebox.v2 presence" ‖ 0x00 ‖ device key id))`.
The hub checks only that `d` is in the camera's registry (30 an hour per
device and camera), keeps the latest blob per device (repeated to the camera
when it connects, deleted when the device is removed), and relays
`{"type":"presence","device","blob"}`. The camera opens it with that
device's push key and ignores any report whose `ts` is not newer than the
last, so a replayed "home" can't silence alerts. A phone that never reported
counts as away.

What each party learns: **Apple and the relay** see when a push goes to which
phone (that is, when motion starts and who wants alerts), and when a phone
crosses its geofence (not which way). They can't read either, or forge an
alert or a report. They can drop or delay either (a hostile relay could
withhold alerts, as it can withhold everything). **The camera** learns each
phone's home/away state. **Other paired phones** learn nothing.

On the phone the push keys are in a keychain item shared with the extension
(`<team>.sh.whitebox.shared`, `AfterFirstUnlockThisDeviceOnly`, so alerts
open on a locked phone); the camera list for presence (hub, ids, no keys) is
in the app's defaults for the same reason. Removing a camera deletes its key.

## Control channel additions (DTLS data channel, `ControlFrame` v2)

Requests (device → camera, owner-only marked ✱): `list_devices`,
`create_invite`✱, `approve_join {request_id, owner}`✱, `deny_join {request_id}`✱,
`revoke_device {device_id}`✱, `set_dev_mode {on, password?}`✱ (see "Developer
mode").
Responses/pushes: `devices {devices: [DeviceSummary], pending: [PendingJoin], you}`,
`invite {secret, expires_ms}`, `join_request {request}`.

```
DeviceSummary {id, name, model, role, added_ms, added_by?}
```

The camera knows which device each data channel belongs to: the device that
sealed the offer that created the peer.

## On the camera

* LAN exposure (`cargo xtask harden`, also run by `install`): ONVIF and its
  discovery are disabled (they took thingino's factory `thingino`/`thingino`
  login), thingino's web UI listens on localhost only (use
  `ssh -L 8443:127.0.0.1:443 root@<camera>`; the recovery hotspot portal is
  unchanged), root has no password unless developer mode is on (below), and
  thingino's `thingino` account is locked. From the LAN, only SSH and the
  media UDP port are open. The whitebox firmware image (`firmware/`) ships
  without the web UI, ONVIF, MQTT or a VPN at all. The kernel
  has no netfilter, so there is no firewall; sysctls refuse spoofed sources
  (`rp_filter`), ICMP redirects and source routing.

* `/etc/whitebox/identity.json`: `{"sig":"<b64u 32-byte scalar>","kem":"<b64u 32-byte scalar>"}`, mode 600.
* `/etc/whitebox/devices.json`: the registry (atomic replace), and `WB_NAME`
  (camera name, default `Camera`).
* `/etc/whitebox/setup.json`: the setup secret and the hellos sent so far
  (saved every 15, so restarts don't extend its 15 minutes), between reading a
  code and the claim.
* `/etc/whitebox/replay.json`: the newest `ts` seen from each paired device.
* `/etc/whitebox/recording.key`: 32 random bytes, mode 600 (see "Recordings").
* Every private file is written to a fresh temp file (mode 600) and renamed.
* Setup diagnostics (`touch /run/whitebox/setup-dump`) keep frames, which can
  show the code and its Wi-Fi password, in `/run/whitebox`, mode 600.
* Code: `crates/wb-trust` (keys, sealed boxes, registry, pairing and invite
  policy). It is pure and tested on the host; whiteboxd only wires it in.

## Developer mode

SSH into the camera as root, for working on it. Off by default.

* Only an owner device can change it (`set_dev_mode`), and the app asks for
  Face ID (or the passcode) before sending either change. The message travels
  on the DTLS data channel, so the relay never sees the password.
* On: the password (12 to 128 characters, no `:` or control characters) is
  set with `chpasswd -c sha512`, given on stdin so it never appears in a
  process list, and dropbear is restarted. `CameraState` then carries
  `dev_mode: true` and `ssh_address`.
* Off: root's password field becomes `*`, which no password can match, and
  dropbear stops unless a key is installed (a dev image built with
  `WHITEBOX_SSH_KEY`, or `cargo xtask install`). `*` rather than `passwd -l`:
  dropbear treats a `!` hash as a locked account and refuses keys too.
* Kept in `prefs.json`; at startup whiteboxd re-applies "off" (clears the
  password, stops dropbear with no key) so a stale password can't outlive it.
* Risk while on: anyone on the camera's LAN who learns the password is root,
  with every key on the camera. dropbear has no rate limit here. Turn it off
  when done.
* Code: `crates/whiteboxd/src/devmode.rs`, `ios/Whitebox/Views/DeveloperModeView.swift`.

## Recordings

Segments on the SD card are sealed (`crates/wb-media/src/container.rs`):
the `.wbrec` layout is unchanged, but each record's data is
ChaCha20-Poly1305 ciphertext and tag. The camera keeps an epoch-indexed keyring
in `/etc/whitebox/recording-keys.json` (mode 0600, auto-migrating legacy
`/etc/whitebox/recording.key` as epoch `0`). Version 1 headers (`32` bytes) use
epoch `0`; version 2 headers (`36` bytes) append `key_epoch: u32 LE`. The
segment key is `HKDF-SHA256(epoch_key, salt = 12-byte random file id in the
header, info "whitebox.v1 recording")`, the nonce is the record's file offset,
and the record header is the AAD. Record headers (kind, keyframe flag, time,
length) stay readable, so indexing, salvage and seeking work without the key; a
card on its own shows only when and how much was recorded. ChaCha, not AES: the
T31 has no AES hardware (AES-GCM cost about 10% CPU while recording, ChaCha
about 2–3%). Segments from before sealing stay readable until they age out.

## Cloud storage (Cloudflare R2)

Optional 24/7 continuous or events-only cloud backup uploads the exact sealed
`.wbrec`, `.wbidx`, and `.wbthm` files straight to Cloudflare R2 (zero
re-encryption on the camera), plus two E2E-authenticated structures
(`crates/wb-trust/src/cloud.rs`):

* **Keyring (`<camera>/keyring.json`)**: wraps the camera's epoch keys
  individually to each paired device's `kem_pub` with the same HPKE + ECDSA
  sealed box used for signaling, plus a top-level ECDSA signature over the
  canonical entry digest. Because it lives in R2, paired phones can decrypt
  cloud recordings even when the camera is offline or stolen. Whenever a device
  is revoked, the camera rotates to a new `key_epoch` and re-publishes
  `keyring.json` without the revoked device, guaranteeing forward secrecy.
* **Hourly manifests (`<camera>/manifests/<bucket>.wbman`)**: segment lists and
  motion bookmarks/labels sealed with AES-256-GCM under
  `HKDF-SHA256(epoch_key, info "whitebox.v2 cloud-manifest")` and signed by the
  camera's `sig` key, so the Worker and R2 never learn motion labels or event
  counts and cannot forge or swap manifests.

Camera writes require `WhiteboxCamera` signed tokens; device reads require
`Whitebox` signed tokens (`p: "cloud"`) verified against the camera's device
registry in the Hub Durable Object. Authoritative per-camera and aggregate user
storage usage is tracked in the Hub DO's SQLite (`cloud_objects` /
`cloud_quotas`) and exposed via `GET /api/cloud/usage`. Cross-language vectors
live in `proto/fixtures/crypto/cloud.json`.

## Thumbnails

While it records, the camera takes a 640x360 JPEG every 10 s
(`WB_THUMB_SECS`; 0 turns thumbnails off), and one when motion starts, from a
hardware JPEG channel chained after the motion detectors (FrameSource 1 →
IVS → encoder group 1, so it costs no CPU). None are taken in setup mode,
when the lens may see a setup code with a Wi-Fi password in it. They are kept
in `<start_ms>.wbthm` beside each segment and retired with it, sealed like
segments with their own key per file: `HKDF-SHA256(recording.key, salt = the
file's random id, info "whitebox.v1 thumbnail")`, ChaCha20-Poly1305, nonce =
record offset, AAD = record header (`crates/wb-media/src/thumbs.rs`). A card
on its own shows when pictures were taken and their sizes.

A paired phone asks with `thumbs {req, times_ms, tolerance_ms}` on the
control channel (at most 64 times) and gets one binary reply per time on a
second DTLS data channel, `thumbs` (`ver | status | flags | pad | req u32 |
asked_ms u64 | wall_ms u64 | JPEG`). A thread reads the card, never the media
loop; a viewer's newer request replaces its older one. The phone keeps them
in memory only, for the filmstrip, the scrub preview and the motion list.

## Privacy mode

`set_privacy {on}` on the control channel, from any paired device; the camera
tells every connected viewer with `privacy {on}`, and `state` carries
`privacy`. While it is on, the camera:

* sends no live video or sound (viewers stay connected; the encoder keeps
  running but its frames go nowhere),
* records nothing, takes no thumbnails, and detects no motion, so it sends
  no alerts (an event in progress ends),
* keeps the night lights off (a night-vision change applies when it ends),
* refuses pan/tilt and doesn't track, and
* turns the lens down into its base (bottom of tilt travel), so anyone in the
  room can see it isn't looking. Where it looked is saved, and the lens goes
  back there when privacy mode ends.

Recordings made before stay viewable. The setting and the return pose are
kept in `/etc/whitebox/prefs.json`, so privacy survives a restart (the lens
is turned away again at startup). Holding the camera's button for setup mode
ends privacy mode: the lens has to see the setup code, and the person holding
the button is in the room. Code: `crates/whiteboxd/src/privacy.rs` and the
media loop.

## On the iPhone

* Keys in the Secure Enclave (`SecureEnclave.P256.Signing` and `.KeyAgreement`);
  their opaque handles are in the keychain, `WhenUnlockedThisDeviceOnly`.
* Paired cameras (hub, ids, pinned keys, role) are in the keychain.
* Photos are frames taken from the decrypted stream on the phone and stored
  in the app's container with `NSFileProtectionComplete`. Exporting to the
  photo library is an explicit user action.
* Approving a join and revoking a device require Face ID / passcode
  (LocalAuthentication).

## On Android

* Keys in the Android Keystore: an ECDSA P-256 key and an ECDH P-256 key
  (`PURPOSE_AGREE_KEY`), hardware-backed where the phone has a TEE or
  StrongBox. HPKE runs on the JCA with its DH step inside the Keystore. A
  phone whose Keystore can't do ECDH keeps software keys, sealed with a
  Keystore AES key. Unlike iOS, the keys are usable while the phone is locked:
  motion alerts come over the app's own hub connection, which signs in and
  opens the camera's `event` boxes in the background (android/README.md).
* Pairings and push keys are files sealed with a Keystore AES key, in
  storage that is never backed up or transferred.
* Approving or declining a join, removing a device and developer mode require
  biometrics or the screen lock (BiometricPrompt).

## Test vectors

`proto/fixtures/crypto/` holds fixed keys and sealed boxes produced by Rust
(`wb-trust`), by Swift (`WhiteboxKit`) and by Kotlin (`android/kit`), and
`push.json`: a push note and a presence blob with a fixed nonce, which Swift
and Kotlin open and reproduce byte for byte. Rust's tests open Swift's and
Kotlin's boxes, Swift's open Rust's, and Kotlin's open both, each verifying
the signatures and safety codes, so the three implementations cannot drift
apart.
