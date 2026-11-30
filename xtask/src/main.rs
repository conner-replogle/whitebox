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
//!   stop-stock [host]     stop thingino's streamer + motors-daemon so we own the hardware
//!                         (never rmmod motor: see docs/hardware.md)
//!
//! Default host: $WB_HOST or 192.168.0.162.
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};

const TARGET_JSON: &str = "targets/mipsel-thingino-linux-uclibc.json";
const TARGET_DIR: &str = "target/mipsel-thingino-linux-uclibc/release";
const TOOLCHAIN_URL: &str = "https://github.com/themactep/thingino-firmware/releases/download/toolchain-x86_64/thingino-toolchain-x86_64_xburst1_uclibc_gcc16-linux-mipsel.tar.gz";
const TOOLCHAIN_DIR: &str = ".toolchain/mipsel-thingino-linux-uclibc_sdk-buildroot";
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
        "daemon" => {
            let host = rest.first().map_or(default_host.as_str(), String::as_str);
            build(&["whiteboxd".to_string()]);
            deploy("whiteboxd", host);
            ssh_status(
                host,
                "P=$(pidof whiteboxd); if [ -n \"$P\" ]; then kill -TERM $P; \
                 for i in $(seq 1 100); do [ -d /proc/$P ] || break; sleep 0.2; done; fi; \
                 [ -n \"$(pidof whiteboxd)\" ] && { echo 'old whiteboxd did not exit; not starting'; exit 1; }; \
                 set -a; . /etc/whitebox/env; set +a; cd /tmp && nohup ./whiteboxd > /tmp/whiteboxd.log 2>&1 & \
                 sleep 8; grep -v 'FPGA\\|Board\\|-----' /tmp/whiteboxd.log | head -20",
            );
        }
        "stop-stock" => stop_stock(rest.first().map_or(default_host.as_str(), String::as_str)),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: cargo xtask [sdk|build|deploy|run|stop-stock] ...  (see xtask/src/main.rs)");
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

fn deploy(bin: &str, host: &str) {
    // thingino's dropbear has no sftp-server: stream over an ssh pipe.
    let local = format!("{TARGET_DIR}/{bin}");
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

fn stop_stock(host: &str) {
    ssh_status(
        host,
        "for s in /etc/init.d/S*raptor*; do [ -x \"$s\" ] && $s stop; done; \
         kill $(pidof motors-daemon) 2>/dev/null; sleep 1; \
         pidof rvd motors-daemon && echo 'still running' || echo 'stock streamer + motors-daemon stopped'",
    );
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
