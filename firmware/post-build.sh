#!/bin/sh
# whitebox: Buildroot post-build script for the thingino rootfs (runs after
# thingino's own rootfs_script.sh). $1 is the target directory.
#
# Puts whiteboxd into the squashfs as the camera's only service, ready to be
# set up from a phone: no Wi-Fi, no owner, no identity. It is what
# `cargo xtask install` + `harden` do to a running camera, done once at build
# time. Every edit to a thingino file is checked, so a change upstream fails
# the build instead of shipping a camera with a stray service.
set -eu

TARGET="$1"
FW="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$FW")"
BIN="$ROOT/target/mipsel-thingino-linux-uclibc/release/whiteboxd.stripped"

die() { echo "whitebox post-build: $*" >&2; exit 1; }

[ -s "$BIN" ] || die "$BIN missing: build it with cargo xtask firmware"

# The daemon, its supervisor, OTA flasher and boot script.
install -D -m 0755 "$BIN" "$TARGET/usr/bin/whiteboxd"
install -D -m 0755 "$ROOT/deploy/thingino/whitebox-supervise" "$TARGET/usr/sbin/whitebox-supervise"
install -D -m 0755 "$ROOT/deploy/thingino/whitebox-ota-apply" "$TARGET/usr/sbin/whitebox-ota-apply"
install -D -m 0755 "$ROOT/deploy/thingino/S95whitebox" "$TARGET/etc/init.d/S95whitebox"

# On-camera object detection model (YOLO11n INT8, calibrated for color + night IR).
MODEL_DIR="$ROOT/.sdk/models"
rm -f "$TARGET/usr/share/whitebox/fastestdet.param" "$TARGET/usr/share/whitebox/fastestdet.bin"
[ -s "$MODEL_DIR/yolo11n_int8.param" ] && [ -s "$MODEL_DIR/yolo11n_int8.bin" ] || die "YOLO11n INT8 model missing in $MODEL_DIR"
install -D -m 0644 "$MODEL_DIR/yolo11n_int8.param" "$TARGET/usr/share/whitebox/yolo11n_int8.param"
install -D -m 0644 "$MODEL_DIR/yolo11n_int8.bin" "$TARGET/usr/share/whitebox/yolo11n_int8.bin"

# Spoken setup prompts (whiteboxd voice.rs; made by `cargo xtask voice`).
# Without them setup still works, with tones in place of speech.
# Drop thingino's own .opus prompts (/usr/share/sounds): this image has no
# `play` binary to play them, and they are ~150 KiB of incompressible audio.
rm -rf "$TARGET/usr/share/sounds"
VOICE="$ROOT/crates/whiteboxd/voice"
rm -rf "$TARGET/usr/share/whitebox/voice"
if ls "$VOICE"/*.wbv >/dev/null 2>&1; then
	install -d -m 0755 "$TARGET/usr/share/whitebox/voice"
	install -m 0644 "$VOICE"/*.wbv "$TARGET/usr/share/whitebox/voice/"
	n=$(grep -c '^[a-z_]*|' "$VOICE/phrases.txt")
	m=$(ls "$TARGET/usr/share/whitebox/voice/"*.wbv | wc -l)
	[ "$n" = "$m" ] || die "voice: $m clips for $n phrases (run cargo xtask voice)"
else
	echo "whitebox post-build: WARNING: no voice clips (cargo xtask voice): setup prompts will be tones"
fi

# Defaults; the camera's own files (identity, devices, prefs, token) are
# created at runtime in the overlay and survive an OTA that keeps /overlay.
install -d -m 0700 "$TARGET/etc/whitebox"
install -m 0600 "$FW/whitebox.env" "$TARGET/etc/whitebox/env"
# Kept outside /etc/whitebox so cfg-backup never overwrites it with an older
# version across a full-image OTA migration.
printf '%s\n' "${WHITEBOX_VERSION:-0.1.0}" > "$TARGET/etc/whitebox-version"
chmod 0644 "$TARGET/etc/whitebox-version"

# Preserve /etc/whitebox across full-image OTA layout migrations (cfg-backup
# writes these to the 64 KiB backup MTD partition; S37cfg-autorestore restores
# them before Wi-Fi and whiteboxd start).
if [ -f "$TARGET/etc/cfg-backup.list" ] && ! grep -q '^/etc/whitebox$' "$TARGET/etc/cfg-backup.list"; then
	printf '\n# Whitebox identity, paired devices, prefs and recording key\n/etc/whitebox\n' >> "$TARGET/etc/cfg-backup.list"
fi
grep -q '^/etc/whitebox$' "$TARGET/etc/cfg-backup.list" || die "/etc/cfg-backup.list: /etc/whitebox not added"

# Motors: keep non-inverted tilt phase order on T31 PTZ profiles where upstream
# reversed "59 61 62 63" to "63 62 61 59" (which inverted vertical tilt,
# breaking PTZ, motion tracking and privacy mode).
tjson="$TARGET/etc/thingino.json"
[ -f "$tjson" ] || die "$tjson missing"
if grep -q '"gpio_tilt":[[:space:]]*"63 62 61 59"' "$tjson"; then
	sed -i 's/"gpio_tilt":[[:space:]]*"63 62 61 59"/"gpio_tilt": "59 61 62 63"/' "$tjson"
	grep -q '"gpio_tilt":[[:space:]]*"59 61 62 63"' "$tjson" || die "$tjson: failed to normalize gpio_tilt"
fi

# Button: whiteboxd handles it (crates/whiteboxd/src/button.rs), with sounds
# from its own speaker: 5 s hold for setup mode, 20 s to factory-reset.
# thingino-button stays selected only for the kernel options it turns on
# (evdev, gpio-keys); its daemon, init script and config are removed, so
# nothing else acts on the button. (Its chimes called `play`, which this
# image doesn't have: a hold was silent.)
rm -f "$TARGET/usr/bin/thingino-button" "$TARGET/etc/init.d/S15thingino-button" "$TARGET/etc/thingino-button.conf"
for f in usr/bin/thingino-button etc/init.d/S15thingino-button etc/thingino-button.conf; do
	[ ! -e "$TARGET/$f" ] || die "$f: still in the image"
done
[ -x "$TARGET/usr/sbin/firstboot" ] || die "no /usr/sbin/firstboot (the button's factory reset runs it)"

# No Wi-Fi configured: thingino opens its setup hotspot (THINGINO-xxxx, open,
# 10 minutes after each boot) beside whitebox's setup code. Either brings the
# network. The hotspot's page can also set root's password and an SSH key:
# anyone in range of an unconfigured camera can, until it has Wi-Fi.
# (Earlier builds patched the hotspot out; the target dir persists across
# builds, so take that patch back out if it is there.)
wifi="$TARGET/etc/init.d/S38wpa_supplicant"
sed -i '/^\tif \[ "\$mode" = "portal" \]; then$/{N;/whitebox: no Wi-Fi yet/{N;N;d}}' "$wifi"
! grep -q 'whitebox: no Wi-Fi yet' "$wifi" || die "$wifi: still has the hotspot disabled"
grep -q '^prepare_portal()' "$wifi" || die "$wifi: no prepare_portal (upstream script changed?)"

# The hotspot's pages and httpd's init script. Earlier builds deleted them and
# their packages won't reinstall into the persistent target dir, so copy them
# from the thingino tree. httpd starts only in portal mode: off the hotspot,
# nothing serves HTTP.
TH="${WHITEBOX_THINGINO:?set by cargo xtask firmware}"
for f in dnsd-portal.conf httpd-portal.conf udhcpd-portal.conf; do
	install -D -m 0644 "$TH/package/wifi/files/$f" "$TARGET/etc/$f"
done
for f in favicon.ico index.html portal.min.js portal.min.css logo.svg; do
	install -D -m 0644 "$TH/package/wifi/files/$f" "$TARGET/var/www-portal/$f"
done
install -D -m 0755 "$TH/package/wifi/files/portal.cgi" "$TARGET/var/www-portal/x/portal.cgi"
install -D -m 0755 "$TH/package/wifi/files/api.cgi" "$TARGET/var/www-portal/x/api.cgi"
httpd="$TARGET/etc/init.d/S90httpd"
install -D -m 0755 "$TH/package/thingino-webui/files/S90httpd" "$httpd"
sed -i '/^start() {$/a\
\t[ -f "$PORTAL_MODE_FLAG" ] || return 0 # whitebox: only on the setup hotspot' "$httpd"
grep -q 'whitebox: only on the setup hotspot' "$httpd" || die "$httpd: not limited to the hotspot"
grep -q 'httpd-portal.conf' "$httpd" || die "$httpd: no portal config (upstream script changed?)"
[ -x "$TARGET/usr/sbin/httpd" ] || [ -L "$TARGET/usr/sbin/httpd" ] || die "no busybox httpd (busybox needs a rebuild: cargo xtask firmware does it)"

# The buildroot target dir persists across builds, so a wpa_supplicant.conf
# from an earlier build can linger. Remove it so the shipped image truly has
# no Wi-Fi (it waits for the QR code); a debug build re-creates it below.
rm -f "$TARGET/etc/wpa_supplicant.conf"

# Private/debug build only: bake in Wi-Fi so the camera joins without the app
# (the shipped image has none and waits for the QR code). Set
# WHITEBOX_WIFI_SSID and WHITEBOX_WIFI_PSK. The PSK is a secret: never set it
# on a release image, and it is never stored in this repo.
if [ -n "${WHITEBOX_WIFI_SSID:-}" ]; then
	[ -n "${WHITEBOX_WIFI_PSK:-}" ] || die "WHITEBOX_WIFI_SSID set without WHITEBOX_WIFI_PSK"
	{
		echo "ctrl_interface=/var/run/wpa_supplicant"
		echo "ap_scan=1"
		echo "network={"
		echo "  ssid=\"$WHITEBOX_WIFI_SSID\""
		echo "  psk=\"$WHITEBOX_WIFI_PSK\""
		echo "  key_mgmt=WPA-PSK"
		echo "}"
	} > "$TARGET/etc/wpa_supplicant.conf"
	chmod 0600 "$TARGET/etc/wpa_supplicant.conf"
	echo "whitebox post-build: TEST image, Wi-Fi '$WHITEBOX_WIFI_SSID' baked in"
fi

# SSH: on by default (WB_SSH=1 in whitebox.env; devmode.rs leaves dropbear
# and root's password alone). Set root's default password to `root` (SHA-512)
# so SSH password login works out of the box alongside any baked-in SSH key;
# developer mode in the app can change or clear it later.
root_hash=$(openssl passwd -6 root)
awk -F: -v OFS=: -v h="$root_hash" '$1 == "root" { $2 = h } 1' "$TARGET/etc/shadow" > "$TARGET/etc/shadow.tmp"
mv "$TARGET/etc/shadow.tmp" "$TARGET/etc/shadow"
chmod 0600 "$TARGET/etc/shadow"
grep -q '^root:\$6\$' "$TARGET/etc/shadow" || die "/etc/shadow: root password not set"
grep -q '^DAEMON_ARGS="-k -K 300 -R"$' "$TARGET/etc/init.d/S30dropbear" ||
	die "S30dropbear: DAEMON_ARGS not as expected (passwords must be allowed for developer mode)"
# The target dir persists across builds: a key from an earlier build must
# not linger in one built without.
rm -f "$TARGET/root/.ssh/authorized_keys"
if [ -n "${WHITEBOX_SSH_KEY:-}" ]; then
	install -d -m 0700 "$TARGET/root/.ssh"
	install -m 0600 "$WHITEBOX_SSH_KEY" "$TARGET/root/.ssh/authorized_keys"
	echo "whitebox post-build: SSH key from $WHITEBOX_SSH_KEY"
else
	echo "whitebox post-build: no SSH key baked in"
fi

# Time: whiteboxd waits for it (TLS, the relay's sign-in, recording names).
# thingino's default names one server by IP; any outage there left the
# camera with its build-date clock. Several, the relay's own provider
# first. S49ntpd copies this to /tmp/ntp.conf (/etc/ntp.conf) at boot.
ntp="$TARGET/etc/default/ntp.conf"
[ -f "$ntp" ] || die "$ntp missing (upstream changed how S49ntpd finds its servers?)"
old_server=$(grep -m1 '^server ' "$ntp" | awk '{print $2}')
{
	echo "server time.cloudflare.com iburst"
	echo "server 0.pool.ntp.org iburst"
	echo "server 1.pool.ntp.org iburst"
	[ -n "$old_server" ] && echo "server $old_server iburst"
} >"$ntp"
grep -q '^server time.cloudflare.com' "$ntp" || die "$ntp: servers not written"
# thingino replaces that list with the DHCP lease's NTP server (often a single
# one, and unauthenticated like the rest of NTP): keep ours.
rm -f "$TARGET/usr/share/udhcpc/default.script.d/ntp"

# No netfilter in this kernel: at least refuse spoofed sources, ICMP
# redirects and source routing.
install -d "$TARGET/etc/sysctl.d"
install -m 0644 "$FW/90-whitebox.conf" "$TARGET/etc/sysctl.d/90-whitebox.conf"

# thingino hard-selects its web UI and ONVIF (local.fragment): remove what
# they install. With no web server neither could be reached, but ONVIF's
# discovery and event daemons would listen, and it is all flash we need.
rm -rf "$TARGET/var/www"
rm -f "$TARGET/etc/init.d/S48webui-config" "$TARGET/etc/init.d/S91mqttsub" \
	"$TARGET/etc/init.d/S50httpd-ssl" "$TARGET/usr/sbin/httpd-ssl" \
	"$TARGET/etc/httpd.conf" "$TARGET/etc/init.d/S97onvif_notify" \
	"$TARGET/usr/sbin/mqtt-sub-dispatcher" "$TARGET/usr/sbin/onvif_notify_server" \
	"$TARGET/usr/sbin/wsd_simple_server" "$TARGET/usr/sbin/telegram-cam-register" \
	"$TARGET/usr/sbin/telegram-cam-agent"
rm -rf "$TARGET/usr/libexec/thingino-webui"

# gpio-diag must stay: mmc_gpio (run by S36wireless) muxes the Wi-Fi chip's
# SDIO pins (PB08-PB14) with it, and S05gpio and S09mmc use it too. Without
# it MMC1 probes unmuxed pins and the Wi-Fi chip never appears ("mmc1: host
# doesn't support card's voltages"). Earlier builds deleted it, and the
# target dir persists across builds: put it back from its package.
if [ ! -x "$TARGET/usr/bin/gpio-diag" ] && [ -n "${BASE_DIR:-}" ]; then
	install -D -m 0755 "$BASE_DIR/per-package/ingenic-diag-tools/target/usr/bin/gpio-diag" "$TARGET/usr/bin/gpio-diag" ||
		die "gpio-diag missing and not restorable"
fi
[ -x "$TARGET/usr/bin/gpio-diag" ] || die "/usr/bin/gpio-diag missing: the Wi-Fi chip's pins would not be set up"
grep -q 'gpio-diag' "$TARGET/sbin/mmc_gpio" || die "/sbin/mmc_gpio no longer uses gpio-diag (upstream changed?): re-check this"

# Nothing may be left to listen on the LAN or fight whiteboxd for the ISP.
for s in S31raptor S32raptor-motion S31prudynt S96onvif_discovery S97onvif_notify \
	S60uhttpd S50httpd-ssl S91mqttsub S93ha S95agent; do
	[ ! -e "$TARGET/etc/init.d/$s" ] || die "/etc/init.d/$s is still in the image"
done
for b in raptor rvd uhttpd httpd-ssl wsd_simple_server onvif_notify_server mosquitto wg; do
	for d in usr/bin usr/sbin bin sbin; do
		[ ! -e "$TARGET/$d/$b" ] || die "/$d/$b is still in the image"
	done
done

echo "whitebox post-build: whiteboxd $(wc -c <"$BIN") bytes installed"
