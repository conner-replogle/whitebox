# whitebox firmware (Wyze Cam Pan v3)

thingino for the Pan v3 with whiteboxd baked into the rootfs as the camera's
only service, ready to be set up from the iPhone app: no Wi-Fi, no owner, no
identity, no root password. SSH is on (for now: `WB_SSH=1` in `whitebox.env`),
with your key baked in.

```sh
cargo xtask firmware                                  # SSH with ~/.ssh/id_ed25519.pub baked in
WHITEBOX_SSH_KEY=other.pub cargo xtask firmware       # another key
WHITEBOX_SSH_KEY=none cargo xtask firmware            # no key
```

Needs a thingino checkout in `$THINGINO_DIR` (default `../thingino-firmware`)
at the commit pinned in `xtask` (`THINGINO_REV`), and thingino's host packages
(`scripts/dep_check.sh` lists them). The first build takes ~30 min, mostly the
kernel download; later ones are incremental.

Output: `<thingino>/output/master/wyze_campan3_t31x_gc2053_atbm6031-3.10.14-uclibc/images/thingino-wyze_campan3_t31x_gc2053_atbm6031.bin`
(16 MiB, the whole NOR flash).

## What's in here

* `thingino/wyze_campan3_t31x_gc2053_atbm6031/local.fragment`: thingino's
  user config layer. No streamer, web server, MQTT, Home Assistant, agent or
  VPN; keeps libimp, libalog and libopus for whiteboxd.
* `thingino/.../local.mk`: the SD card's MMC0 clock at 24 MHz (thingino's
  48 MHz breaks this slot).
* `post-build.sh`: installs whiteboxd, its supervisor and boot script, the
  default env, the button actions (5 s: setup mode; 20 s: factory reset),
  keeps thingino's Wi-Fi setup hotspot (THINGINO-xxxx, open, 10 minutes
  after boot while there is no Wi-Fi; its httpd runs only then) beside the
  setup code, clears
  root's password (developer mode sets one: docs/security.md) and deletes
  what thingino's hard-selected web UI and ONVIF install. Every edit is
  checked; an upstream change fails the build.

`cargo xtask firmware` then checks what the build can't: the kernel really
has the 24 MHz clock, libimp is the blob whiteboxd links against, libalog
still has the symbols it needs, and the image suits wyze-v3-ota.

## Installing

* **Stock Wyze firmware** (first install): [`joeblack2k/wyze-v3-ota`](https://github.com/joeblack2k/wyze-v3-ota)
  `flash --image <image>`, without `--ssid/--psk` (its Wi-Fi patch assumes a
  5.3 MB rootfs; ours is 7 MB, and Wi-Fi comes from the setup code). Back up
  the stock flash first: it is the only way back to Wyze.
* **Already on thingino/whitebox**: copy the image to the SD card as
  `autoupdate-full.bin` and power-cycle (the bootloader flashes it, then
  writes `autoupdate-full.done`), or `sysupgrade -x <image>` on the camera.
  Both write the whole flash: identity, pairing and Wi-Fi are erased.

## OTA updates (GitHub Releases)

* `cargo xtask firmware` fixes `ROOTFS_PARTITION_KB=10240` (10 MiB rootfs,
  4 MiB `/overlay` data), so normal OTA updates flash only `rootfs` (and
  `kernel` if changed) in place without touching the bootloader or `/overlay`
  (Wi-Fi, identity, paired devices, prefs and recording key stay intact).
* Older cameras with a dynamic rootfs layout automatically perform a
  config-preserving full migration (`cfg-backup` saves `/etc/whitebox` +
  Wi-Fi to the 64 KiB `backup` partition and restores on first boot).
* Releases are signed offline with ECDSA P-256 (`firmware/ota-signing.pub`
  is baked into `whiteboxd`; private key in `~/.config/whitebox/ota-signing.key`):

```sh
cargo xtask ota-keygen                           # once: create keypair
cargo xtask release v0.2.0 --notes "Release..."  # build, sign, publish to GitHub Releases
```

* In the iOS app, owners can open **••• → Software Update** on a camera to
  check GitHub Releases and install updates (behind Face ID) with live
  download, verification and flash progress.

## Not done yet

* The relay must run a Worker with identity sign-in (web/) for a fresh camera
  to reach it.
