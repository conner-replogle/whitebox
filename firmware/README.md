# whitebox firmware (Ingenic T31)

Minimal [thingino](https://github.com/themactep/thingino-firmware) firmware for
Ingenic T31 cameras with `whiteboxd` baked into the rootfs as the camera's only
service, ready to be set up from the mobile app: no Wi-Fi, no owner, no
identity. SSH is on while in development (`WB_SSH=1` in `whitebox.env`), with
your SSH key baked in if present.

```sh
THINGINO_CAMERA=<profile> cargo xtask firmware                            # SSH with ~/.ssh/id_ed25519.pub baked in
THINGINO_CAMERA=<profile> WHITEBOX_SSH_KEY=other.pub cargo xtask firmware # another key
THINGINO_CAMERA=<profile> WHITEBOX_SSH_KEY=none cargo xtask firmware      # no key
```

Needs a thingino checkout in `$THINGINO_DIR` (default `../thingino-firmware`)
at the commit pinned in `xtask` (`THINGINO_REV`), and thingino's host packages
(`scripts/dep_check.sh` lists them). The first build takes ~30 min, mostly the
kernel download; later ones are incremental.

Output: `<thingino>/output/master/<camera>-3.10.14-uclibc/images/thingino-<camera>.bin`
(16 MiB, the whole NOR flash).

## What's in here

* `thingino/t31/local.fragment`: thingino's user config layer (copied for any
  board that doesn't have a board-specific override directory under
  `thingino/<profile>/`). No streamer, web server, MQTT, Home Assistant, agent
  or VPN; keeps `libimp`, `libalog` and `libopus` for `whiteboxd`.
* `thingino/t31/local.mk`: caps the SD card's MMC0 clock at 24 MHz (thingino's
  48 MHz default can cause errors/hangs on some T31 SD slots).
* `post-build.sh`: installs `whiteboxd`, its supervisor and boot script, the
  default env, the button actions (5 s: setup mode; 20 s: factory reset),
  keeps thingino's Wi-Fi setup hotspot (`THINGINO-xxxx`, open, 10 minutes
  after boot while there is no Wi-Fi; its httpd runs only then) beside the
  setup code, sets root's initial password (developer mode changes or clears
  it: `docs/security.md`) and deletes what thingino's hard-selected web UI and
  ONVIF install. Every edit is checked; an upstream change fails the build.

`cargo xtask firmware` then checks what the build can't: the kernel really has
the 24 MHz clock, `libimp` is the blob `whiteboxd` links against, `libalog`
still has the symbols it needs, and the image is a 16 MiB NOR image with
squashfs at `0x200000`.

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
cargo xtask ota-keygen                                               # once: create keypair
THINGINO_CAMERA=<profile> cargo xtask release v0.2.0 --notes "..."   # build, sign, publish to GitHub Releases
```

* In the iOS app, owners can open **••• → Software Update** on a camera to
  check GitHub Releases and install updates (behind Face ID) with live
  download, verification and flash progress.

## Not done yet

* The relay must run a Worker with identity sign-in (`web/`) for a fresh camera
  to reach it.
