//! Dev tooling. `cargo xtask <cmd>`:
//!
//!   sdk [host]            fetch everything the camera build needs into .toolchain/ and .sdk/:
//!                         thingino uClibc gcc toolchain, Ingenic T31 1.1.6 headers,
//!                         libimp/libalog copied off the camera, uClibc compat symlinks
//!   build [bin...]        cross-build release binaries (default: all of wb-tools)
//!   deploy <bin> [host]   build + stream the binary to /tmp/<bin> on the camera
//!   run <bin> [host] [-- args]   deploy, then run it in the foreground
//!   daemon [host]         build + deploy whiteboxd, stop the running one (SIGTERM, wait for exit),
//!                         start it with /etc/whitebox/env, show the first log lines
//!   proto                 regenerate TypeScript protocol types (proto/ts) from crates/wb-proto
//!   harden [host]         LAN hardening (install runs it too): ONVIF off, thingino web UI on
//!                         localhost only, root password only in developer mode, thingino account locked,
//!                         anti-spoofing sysctls
//!   stop-stock [host]     stop thingino's streamer + motors-daemon so we own the hardware
//!                         (never rmmod motor: see docs/hardware.md)
//!   firmware              build the whitebox firmware image: thingino (checkout in
//!                         $THINGINO_DIR, default ../thingino-firmware, at THINGINO_REV) with
//!                         whiteboxd baked into the rootfs, ready for setup (see firmware/README.md).
//!                         SSH is on; the image takes WHITEBOX_SSH_KEY=<pubkey file> (default
//!                         ~/.ssh/id_ed25519.pub, if there; WHITEBOX_SSH_KEY=none for no key).
//!
//! Default host: $WB_HOST or 192.168.0.162.
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};

const TARGET_JSON: &str = "targets/mipsel-thingino-linux-uclibc.json";
const TARGET_DIR: &str = "target/mipsel-thingino-linux-uclibc/release";
const TOOLCHAIN_URL: &str = "https://github.com/themactep/thingino-firmware/releases/download/toolchain-x86_64/thingino-toolchain-x86_64_xburst1_uclibc_gcc16-linux-mipsel.tar.gz";
const TOOLCHAIN_DIR: &str = ".toolchain/mipsel-thingino-linux-uclibc_sdk-buildroot";
/// The thingino commit the firmware is built from (and tested on).
const THINGINO_REV: &str = "00414a19d";
const THINGINO_CAMERA: &str = "wyze_campan3_t31x_gc2053_atbm6031";
const HEADERS_REPO: &str = "https://github.com/gtxaspec/ingenic-headers.git";

fn main() {
    let root = workspace_root();
    std::env::set_current_dir(&root).expect("cd workspace root");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = args
        .split_first()
        .map(|(c, r)| (c.as_str(), r))
        .unwrap_or(("help", &[]));
    let default_host = std::env::var("WB_HOST").unwrap_or_else(|_| "192.168.0.162".into());
    match cmd {
        "sdk" => sdk(rest.first().map_or(default_host.as_str(), String::as_str)),
        "build" => build(rest),
        "deploy" => {
            let bin = rest.first().unwrap_or_else(|| usage());
            build(&[bin.clone()]);
            deploy(
                bin,
                rest.get(1).map_or(default_host.as_str(), String::as_str),
            );
        }
        "run" => {
            let bin = rest.first().unwrap_or_else(|| usage());
            let (pos, extra) = split_dashdash(&rest[1..]);
            let host = pos.first().map_or(default_host.as_str(), String::as_str);
            build(&[bin.clone()]);
            deploy(bin, host);
            let cmdline = format!("cd /tmp && ./{bin} {}", extra.join(" "));
            ssh_status(host, &cmdline);
        }
        // Install whiteboxd as the camera's boot service (S95whitebox + supervisor)
        // and restart it. `daemon` is the same: a hand-started instance would
        // fight the supervisor for the instance lock.
        "install" | "daemon" => install(rest.first().map_or(default_host.as_str(), String::as_str)),
        "proto" => {
            let out = workspace_root().join("proto/ts");
            let _ = std::fs::remove_dir_all(&out);
            let ok = Command::new("cargo")
                .args(["test", "-q", "-p", "wb-proto", "--features", "ts", "export_bindings"])
                .env("TS_RS_EXPORT_DIR", &out)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                eprintln!("[xtask] ts-rs export failed");
                exit(1);
            }
            // One barrel file so consumers import from a single module.
            let mut names: Vec<String> = std::fs::read_dir(&out)
                .expect("proto/ts")
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter_map(|n| n.strip_suffix(".ts").map(str::to_string))
                .collect();
            names.sort();
            let index: String = names.iter().map(|n| format!("export type {{ {n} }} from \"./{n}\";\n")).collect();
            std::fs::write(out.join("index.ts"), format!("// Generated by `cargo xtask proto` from crates/wb-proto. Do not edit.\n{index}"))
                .expect("write index.ts");
            println!("[xtask] wrote {} protocol types to proto/ts", names.len());
        }
        "harden" => harden(rest.first().map_or(default_host.as_str(), String::as_str)),
        "stop-stock" => stop_stock(rest.first().map_or(default_host.as_str(), String::as_str)),
        "bench" => bench(
            rest.first().map_or(default_host.as_str(), String::as_str),
            rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(70),
        ),
        "firmware" => firmware(),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: cargo xtask [sdk|build|deploy|run|install|bench|stop-stock|proto|firmware] ...  (see xtask/src/main.rs)");
    exit(2)
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn split_dashdash(a: &[String]) -> (Vec<String>, Vec<String>) {
    match a.iter().position(|s| s == "--") {
        Some(i) => (a[..i].to_vec(), a[i + 1..].to_vec()),
        None => (a.to_vec(), vec![]),
    }
}

fn sdk(host: &str) {
    // 1. Toolchain.
    if !Path::new(TOOLCHAIN_DIR)
        .join("bin/mipsel-linux-gcc")
        .exists()
    {
        println!("[xtask] fetching thingino toolchain");
        run("mkdir", &["-p", ".toolchain"]);
        run(
            "sh",
            &[
                "-c",
                &format!("curl -fL {TOOLCHAIN_URL} | tar xz -C .toolchain"),
            ],
        );
        run(&format!("{TOOLCHAIN_DIR}/relocate-sdk.sh"), &[]);
    }
    // 2. Headers (Ingenic ships these without a license grant: fetched, never committed).
    if !Path::new(".sdk/include/imp/imp_encoder.h").exists() {
        println!("[xtask] fetching Ingenic T31 1.1.6 headers");
        let tmp = ".sdk/.headers";
        run("rm", &["-rf", tmp]);
        run("git", &["clone", "-q", "--depth", "1", HEADERS_REPO, tmp]);
        run("mkdir", &["-p", ".sdk"]);
        run("rm", &["-rf", ".sdk/include"]);
        run(
            "cp",
            &["-r", &format!("{tmp}/T31/1.1.6/en"), ".sdk/include"],
        );
        run("rm", &["-rf", tmp]);
    }
    // 3. Vendor libs, copied from the exact firmware we run against.
    run("mkdir", &["-p", ".sdk/lib"]);
    for lib in ["libimp.so", "libalog.so", "libopus.so.0"] {
        let dest = format!(".sdk/lib/{lib}");
        if !Path::new(&dest).exists() {
            println!("[xtask] copying {lib} from {host}");
            let out = std::fs::File::create(&dest).expect("create lib");
            let ok = Command::new("ssh")
                .args([
                    "-o",
                    "BatchMode=yes",
                    &format!("root@{host}"),
                    &format!("cat /usr/lib/{lib}"),
                ])
                .stdout(out)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                let _ = std::fs::remove_file(&dest);
                eprintln!("[xtask] failed to copy {lib} from {host}");
                exit(1);
            }
        }
    }
    let _ = std::fs::remove_file(".sdk/lib/libopus.so");
    std::os::unix::fs::symlink("libopus.so.0", ".sdk/lib/libopus.so").expect("symlink libopus.so");
    // 4. uClibc-ng 1.0.59 folds libpthread/libdl into libc; mirror the device's symlinks.
    let libc0 = std::fs::canonicalize(format!(
        "{TOOLCHAIN_DIR}/mipsel-thingino-linux-uclibc/sysroot/lib/libc.so.0"
    ))
    .expect("sysroot libc.so.0");
    for l in ["libpthread.so.0", "libdl.so.0"] {
        let p = PathBuf::from(".sdk/lib").join(l);
        let _ = std::fs::remove_file(&p);
        std::os::unix::fs::symlink(&libc0, &p).expect("symlink");
    }
    println!("[xtask] sdk ready");
}

fn build(bins: &[String]) {
    let mut a = vec![
        "build",
        "--release",
        "--target",
        TARGET_JSON,
        "-Z",
        "build-std=std,panic_abort",
        "-Z",
        "json-target-spec",
    ];
    if bins.is_empty() {
        a.extend(["-p", "wb-tools"]);
    }
    for b in bins {
        a.extend(["--bin", b.as_str()]);
    }
    run("cargo", &a);
}

/// Strip a copy of a release binary for the camera; returns its path.
fn stripped(bin: &str) -> String {
    let out = format!("{TARGET_DIR}/{bin}.stripped");
    let strip = workspace_root().join(".toolchain/mipsel-thingino-linux-uclibc_sdk-buildroot/bin/mipsel-linux-strip");
    run(strip.to_str().unwrap(), &["-o", &out, &format!("{TARGET_DIR}/{bin}")]);
    out
}

fn deploy(bin: &str, host: &str) {
    // thingino's dropbear has no sftp-server: stream over an ssh pipe.
    let local = stripped(bin);
    let f = std::fs::File::open(&local).unwrap_or_else(|e| {
        eprintln!("[xtask] open {local}: {e}");
        exit(1)
    });
    let ok = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            &format!("root@{host}"),
            &format!(
                "cat > /tmp/{bin}.new && chmod +x /tmp/{bin}.new && mv /tmp/{bin}.new /tmp/{bin}"
            ),
        ])
        .stdin(Stdio::from(f))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("[xtask] deploy failed");
        exit(1);
    }
    println!("[xtask] deployed /tmp/{bin} to {host}");
}

/// Build the whitebox firmware image (firmware/README.md): thingino for the
/// Pan v3 with whiteboxd in the rootfs and nothing else listening, then check
/// what the build can't: the SD clock override took, and the libimp in the
/// image is the one whiteboxd was linked against.
fn firmware() {
    let root = workspace_root();
    let thingino = std::env::var("THINGINO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.parent().unwrap().join("thingino-firmware"));
    if !thingino.join("Makefile").exists() {
        eprintln!(
            "[xtask] no thingino checkout in {}: git clone --recurse-submodules https://github.com/themactep/thingino-firmware.git {0} && git -C {0} checkout {THINGINO_REV} && git -C {0} submodule update",
            thingino.display()
        );
        exit(1);
    }
    let head = Command::new("git")
        .args(["-C", thingino.to_str().unwrap(), "rev-parse", "HEAD"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if !head.starts_with(THINGINO_REV) {
        eprintln!("[xtask] warning: thingino is at {head}, the firmware is tested on {THINGINO_REV}");
    }

    build(&["whiteboxd".to_string()]);
    stripped("whiteboxd");

    // thingino only repacks when an image file is missing, and its rootfs
    // (where post-build.sh puts whiteboxd) only when no package changed:
    // remove them so this build's whiteboxd and scripts always go in.
    let out = thingino.join(format!("output/master/{THINGINO_CAMERA}-3.10.14-uclibc"));
    for f in ["rootfs.squashfs", "data.jffs2", &format!("thingino-{THINGINO_CAMERA}.bin")] {
        let _ = std::fs::remove_file(out.join("images").join(f));
    }

    // The setup hotspot needs BusyBox httpd with CGI (local.fragment). BusyBox
    // doesn't reconfigure when that option changes, so a build dir without it
    // is removed and BusyBox rebuilt.
    if let Ok(dirs) = std::fs::read_dir(out.join("build")) {
        for d in dirs.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("busybox-")) {
            let cfg = std::fs::read_to_string(d.path().join(".config")).unwrap_or_default();
            if !cfg.lines().any(|l| l == "CONFIG_FEATURE_HTTPD_CGI=y") {
                println!("[xtask] rebuilding busybox with httpd (setup hotspot)");
                let _ = std::fs::remove_dir_all(d.path());
            }
        }
    }
    // The SD clock cap (local.mk) is a kernel config fixup, applied only when
    // the kernel is configured: a kernel built with another value is
    // reconfigured and rebuilt.
    if let Ok(dirs) = std::fs::read_dir(out.join("build")) {
        for d in dirs.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("linux-") && e.path().join(".config").exists()) {
            let cfg = std::fs::read_to_string(d.path().join(".config")).unwrap_or_default();
            if !cfg.lines().any(|l| l == "CONFIG_MMC0_MAX_FREQ=24000000") {
                println!("[xtask] reconfiguring the kernel (SD clock cap)");
                for st in [".stamp_dotconfig", ".stamp_kconfig_fixup_done", ".stamp_configured", ".stamp_built", ".stamp_target_installed", ".stamp_images_installed", ".stamp_staging_installed", ".stamp_installed"] {
                    let _ = std::fs::remove_file(d.path().join(st));
                }
            }
        }
    }
    // thingino-webui installs the portal-aware S90httpd only when it is built
    // with BusyBox httpd on; without it, BusyBox's own S90httpd (long options,
    // refused by thingino's checks) is left in the image.
    let webui_httpd = out.join("per-package/thingino-webui/target/etc/init.d/S90httpd");
    if out.join("build/thingino-webui").exists()
        && !std::fs::read_to_string(&webui_httpd).is_ok_and(|s| s.contains("httpd-portal.conf"))
    {
        println!("[xtask] rebuilding thingino-webui (portal httpd script)");
        let _ = std::fs::remove_dir_all(out.join("build/thingino-webui"));
        let _ = std::fs::remove_dir_all(out.join("per-package/thingino-webui"));
    }

    let user = root.join("firmware/thingino");
    let mut make = Command::new("make");
    make.current_dir(&thingino)
        .env("GROUP", "exp")
        .env("CAMERA", THINGINO_CAMERA)
        .env("WORKFLOW", "1")
        .env("THINGINO_USER_DIR", &user)
        .env("WHITEBOX_ROOT", &root)
        .env("WHITEBOX_THINGINO", &thingino);
    // SSH key for the image: WHITEBOX_SSH_KEY, else ~/.ssh/id_ed25519.pub;
    // "none" for no key.
    let key = match std::env::var("WHITEBOX_SSH_KEY") {
        Ok(k) if k == "none" || k.is_empty() => None,
        Ok(k) => Some(PathBuf::from(k)),
        Err(_) => std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".ssh/id_ed25519.pub")).filter(|p| p.exists()),
    };
    match &key {
        Some(k) => println!("[xtask] SSH key for the image: {}", k.display()),
        None => println!("[xtask] no SSH key in the image (root has no password: SSH only after the hotspot or developer mode sets one)"),
    }
    make.env("WHITEBOX_SSH_KEY", key.map(|k| k.into_os_string()).unwrap_or_default());
    if !make.status().is_ok_and(|s| s.success()) {
        eprintln!("[xtask] thingino build failed");
        exit(1);
    }

    let kconfig = std::fs::read_to_string(out.join("build/linux-custom/.config"))
        .or_else(|_| {
            // The kernel build dir is named after its version.
            std::fs::read_dir(out.join("build"))?
                .flatten()
                .find(|e| e.file_name().to_string_lossy().starts_with("linux-") && e.path().join(".config").exists())
                .map(|e| std::fs::read_to_string(e.path().join(".config")))
                .unwrap_or_else(|| Err(std::io::Error::other("no kernel build dir")))
        })
        .unwrap_or_else(|e| {
            eprintln!("[xtask] kernel .config: {e}");
            exit(1)
        });
    if !kconfig.lines().any(|l| l == "CONFIG_MMC0_MAX_FREQ=24000000") {
        eprintln!("[xtask] the kernel's MMC0 clock is not 24 MHz: the SD card will fail (firmware/thingino/*/local.mk)");
        exit(1);
    }
    // libimp must be the exact blob whiteboxd was linked against (its ABI is
    // undocumented). libalog may be thingino's newer build, as long as it
    // still defines every symbol libimp and whiteboxd take from it.
    let md5 = |p: &Path| {
        Command::new("md5sum")
            .arg(p)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next().unwrap_or("").to_string())
            .unwrap_or_default()
    };
    if md5(&out.join("target/usr/bin/whiteboxd")) != md5(&root.join(TARGET_DIR).join("whiteboxd.stripped")) {
        eprintln!("[xtask] the image's whiteboxd is not the one just built (post-build.sh didn't run?)");
        exit(1);
    }
    let lib = out.join("target/usr/lib");
    let sdk = root.join(".sdk/lib");
    let (img, want) = (md5(&lib.join("libimp.so")), md5(&sdk.join("libimp.so")));
    if img.is_empty() || img != want {
        eprintln!("[xtask] libimp.so in the image ({img}) is not the one whiteboxd links against ({want})");
        exit(1);
    }
    let readelf = root.join(".toolchain/mipsel-thingino-linux-uclibc_sdk-buildroot/bin/mipsel-linux-readelf");
    let syms = |f: &Path, defined: bool| -> std::collections::BTreeSet<String> {
        let o = Command::new(&readelf).args(["--dyn-syms", "-W"]).arg(f).output().map(|o| o.stdout).unwrap_or_default();
        String::from_utf8_lossy(&o)
            .lines()
            .filter_map(|l| {
                let c: Vec<&str> = l.split_whitespace().collect();
                // Num: Value Size Type Bind Vis Ndx Name
                (c.len() >= 8 && c[4] != "LOCAL" && (c[6] == "UND") != defined).then(|| c[7].split('@').next().unwrap_or("").to_string())
            })
            .filter(|n| !n.is_empty())
            .collect()
    };
    let mut needed = syms(&lib.join("libimp.so"), false);
    needed.extend(syms(&root.join(TARGET_DIR).join("whiteboxd"), false));
    let from_alog: Vec<String> = needed.intersection(&syms(&sdk.join("libalog.so"), true)).cloned().collect();
    let have = syms(&lib.join("libalog.so"), true);
    let missing: Vec<&String> = from_alog.iter().filter(|n| !have.contains(*n)).collect();
    if from_alog.is_empty() || !missing.is_empty() {
        eprintln!("[xtask] libalog.so in the image lacks {missing:?} (needed: {from_alog:?})");
        exit(1);
    }
    // First install on a stock Wyze Pan v3 goes through joeblack2k/wyze-v3-ota
    // (`flash --image <this>`): it wants exactly 16 MiB with the squashfs at
    // 0x200000 and writes every byte (bootloader and layout included).
    let image = out.join(format!("images/thingino-{THINGINO_CAMERA}.bin"));
    let bytes = std::fs::read(&image).unwrap_or_else(|e| {
        eprintln!("[xtask] {}: {e}", image.display());
        exit(1)
    });
    if bytes.len() != 16 << 20 || bytes.get(0x200000..0x200004) != Some(b"hsqs".as_slice()) {
        eprintln!("[xtask] {} is not a 16 MiB image with squashfs at 0x200000: wyze-v3-ota can't install it", image.display());
        exit(1);
    }
    println!("[xtask] SD clock 24 MHz, libimp matches .sdk, libalog has {from_alog:?}");
    println!("[xtask] stock Wyze -> whitebox: wyze-v3-ota flash --image {} (no --ssid/--psk: Wi-Fi comes from the setup code)", image.display());
    println!("[xtask] images:");
    let _ = Command::new("sh")
        .arg("-c")
        .arg(format!("ls -l {}/images/*.bin; true", out.display()))
        .status();
}

/// Install whiteboxd as the boot service. Also points the button's 5-second
/// hold (thingino: "reset Wi-Fi and reboot") at whitebox setup mode; the
/// 20-second hold still factory-resets the camera. thingino's init script
/// records the wrong pid (the pre-fork one), so `restart` would leave the old
/// daemon running with the old action: kill it by name and check exactly one
/// copy runs with the new action.
fn install(host: &str) {
    build(&["whiteboxd".to_string()]);
    let root = workspace_root();
    let scripts = root.join("deploy/thingino");
    let bin = stripped("whiteboxd");
    // Keep the unstripped twin of what the camera runs, to resolve crash addresses:
    // mipsel-linux-addr2line -fipCe target/deployed/whiteboxd <addr>
    let keep = root.join("target/deployed");
    std::fs::create_dir_all(&keep).expect("target/deployed");
    std::fs::copy(format!("{TARGET_DIR}/whiteboxd"), keep.join("whiteboxd")).expect("keep unstripped whiteboxd");
    harden(host);
    install_binary(&bin, "/usr/bin/whiteboxd", host);
    upload(scripts.join("whitebox-supervise").to_str().unwrap(), "/usr/sbin/whitebox-supervise", host);
    upload(scripts.join("S95whitebox").to_str().unwrap(), "/etc/init.d/S95whitebox", host);
    ssh_status(
        host,
        "set -e; [ -s /etc/whitebox/env ] || { echo 'no /etc/whitebox/env: create it first (see docs/architecture.md)'; exit 1; }; \
         for s in /etc/init.d/S31raptor /etc/init.d/S32raptor-motion; do \
           [ -x \"$s\" ] && { $s stop >/dev/null 2>&1 || true; chmod -x \"$s\"; echo \"disabled $s\"; }; done; \
         sed -i 's#^KEY_ENTER TIMED 5 .*#KEY_ENTER TIMED 5 mkdir -p /run/whitebox; touch /run/whitebox/setup#' /etc/thingino-button.conf; \
         grep -q 'TIMED 5 .*whitebox/setup' /etc/thingino-button.conf || { echo 'thingino-button.conf: 5 s hold not changed'; exit 1; }; \
         killall thingino-button 2>/dev/null; sleep 1; /etc/init.d/S15thingino-button start >/dev/null 2>&1; sleep 1; \
         for i in 1 2 3 4 5 6 7 8 9 10; do n=$(ps | grep -v grep | grep -c 'thingino-button'); [ \"$n\" = 1 ] && break; sleep 0.5; done; \
         [ \"$n\" = 1 ] || { echo \"thingino-button: $n copies running\"; exit 1; }; \
         logread | grep 'thingino-button' | grep 'TIMED, time=5' | tail -1 | grep -q 'whitebox/setup' || { echo 'thingino-button did not load the setup action'; exit 1; }; \
         /etc/init.d/S95whitebox restart; rm -f /tmp/whiteboxd /tmp/whiteboxd.log; \
         for i in $(seq 1 40); do logread | grep -q 'whiteboxd.*welcome from' && break; sleep 0.5; done; \
         /etc/init.d/S95whitebox status; logread | grep whitebox | grep -v 'FPGA\\|Board\\|-----' | tail -12",
    );
}

/// Shrink what the camera exposes on the LAN (idempotent; `install` runs it).
/// * ONVIF discovery + events are stopped and disabled: whitebox doesn't use
///   them and they accept thingino's factory `thingino`/`thingino` login.
/// * thingino's web UI (and the ONVIF CGI it serves) listens on localhost only:
///   reach it with `ssh -L 8443:127.0.0.1:443 root@<camera>`. Portal mode (the
///   recovery hotspot, 172.16.0.1) has its own listen addresses and still works.
/// * SSH: root has no password (`*`) unless developer mode is on (the owner
///   sets one in the app; whiteboxd's devmode.rs), so dropbear accepts
///   passwords (no `-s`) and only a set one can match. Before changing
///   anything, check there is a key in authorized_keys, so this can't lock us
///   out.
/// * thingino's `thingino` account (ONVIF/RTSP, factory password `thingino`)
///   is locked.
/// * This kernel has no netfilter (no firewall possible without rebuilding
///   it), so sysctls refuse spoofed sources, ICMP redirects and source routing.
fn harden(host: &str) {
    ssh_status(
        host,
        "set -e; \
         for s in /etc/init.d/S96onvif_discovery /etc/init.d/S97onvif_notify; do \
           [ -x \"$s\" ] && { $s stop >/dev/null 2>&1 || true; chmod -x \"$s\"; echo \"disabled $s\"; }; done; \
         killall wsd_simple_server onvif_notify_server 2>/dev/null || true; \
         d=/etc/default/uhttpd; \
         if ! grep -q '^UHTTPD_HTTP_LISTEN=\"127.0.0.1:80\"' $d || ! grep -q '^UHTTPD_HTTPS_LISTEN=\"127.0.0.1:443\"' $d; then \
           sed -i -e '/^UHTTPD_HTTP_LISTEN=/d' -e '/^UHTTPD_HTTPS_LISTEN=/d' $d; \
           printf 'UHTTPD_HTTP_LISTEN=\"127.0.0.1:80\"\\nUHTTPD_HTTPS_LISTEN=\"127.0.0.1:443\"\\n' >> $d; \
           [ -f /run/portal_mode ] || { /etc/init.d/S60uhttpd stop >/dev/null 2>&1 || true; killall uhttpd 2>/dev/null || true; sleep 1; /etc/init.d/S60uhttpd start >/dev/null 2>&1 || true; }; \
           echo 'web UI: localhost only'; fi; \
         grep -q '^ssh-' /root/.ssh/authorized_keys || { echo 'no key in /root/.ssh/authorized_keys: not touching SSH'; exit 1; }; \
         if ! grep -q '\"dev_mode\":true' /etc/whitebox/prefs.json 2>/dev/null && ! grep -q '^root:\\*:' /etc/shadow; then \
           sed -i 's/^root:[^:]*:/root:*:/' /etc/shadow; echo 'ssh: root has no password (developer mode is off)'; fi; \
         if grep -q '^DAEMON_ARGS=\"-k -K 300 -R -s\"' /etc/init.d/S30dropbear; then \
           sed -i 's/^DAEMON_ARGS=\"-k -K 300 -R -s\"$/DAEMON_ARGS=\"-k -K 300 -R\"/' /etc/init.d/S30dropbear; \
           kill $(cat /run/dropbear.pid) 2>/dev/null || true; sleep 1; /etc/init.d/S30dropbear start >/dev/null 2>&1; \
           echo 'ssh: passwords allowed (only a developer-mode one can match)'; fi; \
         if ! grep -q '^thingino:!' /etc/shadow; then passwd -l thingino >/dev/null 2>&1; grep -q '^thingino:!' /etc/shadow && echo 'thingino account: locked'; fi; \
         mkdir -p /etc/sysctl.d; \
         printf '%s\\n' '# whitebox (cargo xtask harden): no netfilter in this kernel, so at least' \
           '# refuse spoofed sources, ICMP redirects and source routing.' \
           'net.ipv4.conf.all.rp_filter = 1' 'net.ipv4.conf.default.rp_filter = 1' \
           'net.ipv4.conf.all.accept_redirects = 0' 'net.ipv4.conf.default.accept_redirects = 0' \
           'net.ipv4.conf.all.send_redirects = 0' 'net.ipv4.conf.all.accept_source_route = 0' \
           'net.ipv6.conf.all.accept_redirects = 0' 'net.ipv6.conf.default.accept_redirects = 0' \
           'net.ipv4.icmp_echo_ignore_broadcasts = 1' \
           'net.core.wmem_max = 1048576' 'net.core.rmem_max = 524288' > /etc/sysctl.d/90-whitebox.conf; \
         sysctl -q -p /etc/sysctl.d/90-whitebox.conf >/dev/null 2>&1 || echo 'some sysctls not supported by this kernel'; \
         netstat -tuln | grep -v '127.0.0.1\\|::1' | grep LISTEN || true",
    );
}

/// Install the daemon binary without needing room for two copies on the
/// flash (~9 MB, the binary ~6 MB): a running binary's blocks stay allocated
/// until it exits, so writing beside it can fill the flash. Stream it to
/// tmpfs, skip it if unchanged, else stop the daemon (freeing the old
/// copy) and copy it in. `install` starts the daemon again afterwards.
fn install_binary(local: &str, remote: &str, host: &str) {
    let staged = "/tmp/whitebox-install.bin";
    upload(local, staged, host);
    ssh_status(
        host,
        &format!(
            "set -e; if [ -f {remote} ] && [ \"$(md5sum < {staged})\" = \"$(md5sum < {remote})\" ]; then \
               rm -f {staged}; echo '[xtask] {remote} unchanged'; exit 0; fi; \
             [ -x /etc/init.d/S95whitebox ] && /etc/init.d/S95whitebox stop >/dev/null 2>&1 || true; \
             rm -f {remote} {remote}.new; \
             if cp {staged} {remote}.new && chmod 755 {remote}.new && mv {remote}.new {remote}; then rm -f {staged}; echo '[xtask] installed {remote}'; \
             else rm -f {remote}.new; echo 'copy to flash failed: the binary is still in {staged}'; df -h /overlay; exit 1; fi"
        ),
    );
}

/// Stream a local file to `remote` over ssh (no sftp on thingino), atomically
/// and executable. Writing beside the target then renaming is safe while the
/// old binary is running.
fn upload(local: &str, remote: &str, host: &str) {
    let f = std::fs::File::open(local).unwrap_or_else(|e| {
        eprintln!("[xtask] open {local}: {e}");
        exit(1)
    });
    let ok = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            &format!("root@{host}"),
            &format!("cat > {remote}.new && chmod 755 {remote}.new && mv {remote}.new {remote} || {{ rm -f {remote}.new; exit 1; }}"),
        ])
        .stdin(Stdio::from(f))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("[xtask] upload {local} -> {remote} failed");
        exit(1);
    }
    println!("[xtask] installed {remote}");
}

fn stop_stock(host: &str) {
    ssh_status(
        host,
        "for s in /etc/init.d/S*raptor*; do [ -x \"$s\" ] && $s stop; done; \
         kill $(pidof motors-daemon) 2>/dev/null; sleep 1; \
         pidof rvd motors-daemon && echo 'still running' || echo 'stock streamer + motors-daemon stopped'",
    );
}

/// Definitive camera benchmark: runs `perfbench` micro/loopback suite on the
/// camera, then captures `secs` (default 70 s, spanning ≥1 segment rotation)
/// of live `whiteboxd` steady-state telemetry, saving the report to target/bench/.
fn bench(host: &str, secs: u64) {
    build(&["perfbench".to_string()]);
    deploy("perfbench", host);
    let script = format!(
        "set -e; \
         /tmp/perfbench; \
         echo ''; \
         echo '=== LIVE WHITEBOXD STEADY-STATE ({secs}s, spanning segment rotation) ==='; \
         PID=$(pidof whiteboxd || true); \
         if [ -z \"$PID\" ]; then echo 'whiteboxd not running'; exit 0; fi; \
         ls -lh /usr/bin/whiteboxd; \
         df -h /overlay | tail -1; \
         grep -E 'VmSize|VmRSS|Threads' /proc/$PID/status; \
         snap() {{ \
           for t in /proc/$PID/task/*; do \
             tid=$(basename $t); name=$(cat $t/comm 2>/dev/null); \
             awk -v tid=$tid -v name=\"$name\" '{{print tid, name, $14+$15, $14, $15, $19}}' $t/stat 2>/dev/null; \
           done; \
         }}; \
         CS1=$(awk '/voluntary_ctxt_switches/{{v=$2}} /nonvoluntary_ctxt_switches/{{n=$2}} END{{print v, n}}' /proc/$PID/status); \
         S1=$(snap); sleep {secs}; S2=$(snap); \
         CS2=$(awk '/voluntary_ctxt_switches/{{v=$2}} /nonvoluntary_ctxt_switches/{{n=$2}} END{{print v, n}}' /proc/$PID/status); \
         echo \"Context switches ({secs}s): start=($CS1) end=($CS2)\"; \
         echo \"$S1\" > /tmp/wb_s1; echo \"$S2\" > /tmp/wb_s2; \
         awk -v secs={secs} 'NR==FNR{{a[$1]=$3; u[$1]=$4; s[$1]=$5; b[$1]=$2; n[$1]=$6; next}} {{d=$3-a[$1]; du=$4-u[$1]; ds=$5-s[$1]; if(d>0) printf \"  %6s %-18s nice=%3d delta=%5d (u=%4d s=%4d) ~%5.1f%%\\n\", $1, b[$1], n[$1], d, du, ds, d/secs}}' /tmp/wb_s1 /tmp/wb_s2 | sort -t= -k3 -rn; \
         rm -f /tmp/wb_s1 /tmp/wb_s2; \
         echo '=== STATS LOGS ==='; \
         logread | grep 'whiteboxd::media: stats:' | tail -n 10"
    );
    let out = Command::new("ssh")
        .args(["-o", "BatchMode=yes", &format!("root@{host}"), &script])
        .output()
        .unwrap_or_else(|e| {
            eprintln!("[xtask] ssh bench failed: {e}");
            exit(1);
        });
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    print!("{text}");
    let dir = workspace_root().join("target/bench");
    let _ = std::fs::create_dir_all(&dir);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("cam-bench-{ts}.txt"));
    if std::fs::write(&path, &text).is_ok() {
        println!("\n[xtask] saved {}", path.display());
    }
    if !out.status.success() {
        exit(1);
    }
}

fn ssh_status(host: &str, script: &str) {
    let ok = Command::new("ssh")
        .args(["-o", "BatchMode=yes", &format!("root@{host}"), script])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        exit(1);
    }
}

fn run(p: &str, a: &[&str]) {
    if !Command::new(p)
        .args(a)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        eprintln!("[xtask] failed: {p} {a:?}");
        exit(1);
    }
}
