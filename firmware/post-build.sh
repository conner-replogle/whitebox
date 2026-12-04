#!/bin/sh
# whitebox: Buildroot post-build script for the thingino rootfs (runs after
# thingino's own rootfs_script.sh). $1 is the target directory.
#
# Puts whiteboxd into the squashfs as the camera's only service, ready to be
# set up from a phone: no Wi-Fi, no owner, no identity. It is what
# `cargo xtask install` + `harden` do to a running camera, done once at build
# time. Every edit to a thingino file is checked, so a change upstream fails
# the build instead of shipping a camera that boots into thingino's portal.
set -eu

TARGET="$1"
FW="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$FW")"
BIN="$ROOT/target/mipsel-thingino-linux-uclibc/release/whiteboxd.stripped"

die() { echo "whitebox post-build: $*" >&2; exit 1; }

[ -s "$BIN" ] || die "$BIN missing: build it with cargo xtask firmware"

# The daemon, its supervisor and its boot script.
install -D -m 0755 "$BIN" "$TARGET/usr/bin/whiteboxd"
install -D -m 0755 "$ROOT/deploy/thingino/whitebox-supervise" "$TARGET/usr/sbin/whitebox-supervise"
install -D -m 0755 "$ROOT/deploy/thingino/S95whitebox" "$TARGET/etc/init.d/S95whitebox"

# Defaults; the camera's own files (identity, devices, prefs, token) are
# created at runtime in the overlay and survive an OTA that keeps /overlay.
install -d -m 0700 "$TARGET/etc/whitebox"
install -m 0600 "$FW/whitebox.env" "$TARGET/etc/whitebox/env"

# Button: a 5 s hold enters whitebox setup mode (thingino: forget Wi-Fi and
# reboot); the 20 s hold still factory-resets (firstboot -f), which also
# forgets the camera's identity and owner.
conf="$TARGET/etc/thingino-button.conf"
sed -i 's#^KEY_ENTER TIMED 5 .*#KEY_ENTER TIMED 5 mkdir -p /run/whitebox; touch /run/whitebox/setup#' "$conf"
grep -q '^KEY_ENTER TIMED 5 .*whitebox/setup' "$conf" || die "$conf: 5 s hold not changed"
grep -q '^KEY_ENTER TIMED 20 firstboot' "$conf" || die "$conf: 20 s factory reset missing"

# No Wi-Fi configured: stay off the air. thingino would open its setup
# hotspot (a web portal, another way in); whitebox takes the network from the
# setup code a phone shows the lens, then runs `wlan configure` and reboots.
wifi="$TARGET/etc/init.d/S38wpa_supplicant"
grep -q 'whitebox: no Wi-Fi yet' "$wifi" ||
	sed -i '/^\techo "Starting in \$mode mode"$/i\
\tif [ "$mode" = "portal" ]; then\
\t\techo "whitebox: no Wi-Fi yet; the setup code shown to the lens brings it"\
\t\texit 0\
\tfi' "$wifi"
grep -q 'whitebox: no Wi-Fi yet' "$wifi" || die "$wifi: portal not disabled (upstream script changed?)"

# SSH: root has no password (`*`: nothing matches; not `!`, which dropbear
# treats as locked for keys too). The owner turns on developer mode in the
# app (behind Face ID) to set one; whiteboxd stops dropbear while it is off
# (devmode.rs). A dev image bakes in a key with WHITEBOX_SSH_KEY (a public
# key file) and keeps SSH on.
sed -i 's/^root:[^:]*:/root:*:/' "$TARGET/etc/shadow"
grep -q '^root:\*:' "$TARGET/etc/shadow" || die "/etc/shadow: root still has a password"
grep -q '^DAEMON_ARGS="-k -K 300 -R"$' "$TARGET/etc/init.d/S30dropbear" ||
	die "S30dropbear: DAEMON_ARGS not as expected (passwords must be allowed for developer mode)"
if [ -n "${WHITEBOX_SSH_KEY:-}" ]; then
	install -d -m 0700 "$TARGET/root/.ssh"
	install -m 0600 "$WHITEBOX_SSH_KEY" "$TARGET/root/.ssh/authorized_keys"
	echo "whitebox post-build: dev image, SSH key from $WHITEBOX_SSH_KEY"
fi

# No netfilter in this kernel: at least refuse spoofed sources, ICMP
# redirects and source routing.
install -d "$TARGET/etc/sysctl.d"
install -m 0644 "$FW/90-whitebox.conf" "$TARGET/etc/sysctl.d/90-whitebox.conf"

# thingino hard-selects its web UI and ONVIF (local.fragment): remove what
# they install. With no web server neither could be reached, but ONVIF's
# discovery and event daemons would listen, and it is all flash we need.
rm -rf "$TARGET/var/www" "$TARGET/var/www-portal"
rm -f "$TARGET/etc/init.d/S48webui-config" "$TARGET/etc/init.d/S91mqttsub" \
	"$TARGET/etc/init.d/S90httpd" "$TARGET/etc/init.d/S97onvif_notify" \
	"$TARGET/usr/sbin/mqtt-sub-dispatcher" "$TARGET/usr/sbin/onvif_notify_server" \
	"$TARGET/usr/sbin/wsd_simple_server" "$TARGET/usr/sbin/telegram-cam-register" \
	"$TARGET/usr/sbin/telegram-cam-agent" "$TARGET/usr/bin/gpio-diag"
rm -rf "$TARGET/usr/libexec/thingino-webui"

# Nothing may be left to listen on the LAN or fight whiteboxd for the ISP.
for s in S31raptor S32raptor-motion S31prudynt S96onvif_discovery S97onvif_notify \
	S60uhttpd S90httpd S91mqttsub S93ha S95agent; do
	[ ! -e "$TARGET/etc/init.d/$s" ] || die "/etc/init.d/$s is still in the image"
done
for b in raptor rvd uhttpd wsd_simple_server onvif_notify_server mosquitto wg; do
	for d in usr/bin usr/sbin bin sbin; do
		[ ! -e "$TARGET/$d/$b" ] || die "/$d/$b is still in the image"
	done
done

echo "whitebox post-build: whiteboxd $(wc -c <"$BIN") bytes installed"
