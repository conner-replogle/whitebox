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
//!   voice [id,...]        regenerate the camera's spoken prompts (crates/whiteboxd/voice/*.wbv)
//!                         from phrases.txt: Kokoro-82M via uv, then ffmpeg/libopus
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
const DEFAULT_THINGINO_CAMERA: &str = "t31x_gc2053_atbm6031";
/// Fixed rootfs partition size (KiB, 64 KiB-aligned) so OTA updates can flash
/// kernel + rootfs in place without moving `/overlay` (`data`, 4096 KiB).
const ROOTFS_PARTITION_KB: u32 = 10240;
const OTA_REPO: &str = "conner-replogle/whitebox";
const HEADERS_REPO: &str = "https://github.com/gtxaspec/ingenic-headers.git";
const NCNN_REPO: &str = "https://github.com/Tencent/ncnn.git";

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
        "voice" => voice(rest.first().map(String::as_str)),
        "harden" => harden(rest.first().map_or(default_host.as_str(), String::as_str)),
        "stop-stock" => stop_stock(rest.first().map_or(default_host.as_str(), String::as_str)),
        "bench" => bench(
            rest.first().map_or(default_host.as_str(), String::as_str),
            rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(70),
        ),
        "firmware" => firmware(None),
        "ota-keygen" => ota_keygen(rest.first().map(String::as_str)),
        "release" => release(rest),
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!("usage: cargo xtask [sdk|build|deploy|run|install|bench|stop-stock|proto|firmware|ota-keygen|release] ...  (see xtask/src/main.rs)");
    exit(2)
}

/// Regenerate the spoken prompts (all, or the comma-separated ids): render
/// phrases.txt with Kokoro-82M (generate.py, run by uv with its model cache
/// in .sdk/voice), then pack each WAV into a .wbv clip (pack.py, ffmpeg).
fn voice(only: Option<&str>) {
    let root = workspace_root();
    let dir = root.join("crates/whiteboxd/voice");
    let cache = root.join(".sdk/voice");
    let wavs = cache.join("wav");
    let _ = std::fs::remove_dir_all(&wavs);
    std::fs::create_dir_all(&wavs).expect(".sdk/voice/wav");
    let mut gen = Command::new("uv");
    gen.arg("run").arg(dir.join("generate.py")).arg(&wavs).env("HF_HOME", cache.join("hf")).env("UV_CACHE_DIR", cache.join("uv"));
    if let Some(ids) = only {
        gen.args(["--only", ids]);
    }
    if !gen.status().is_ok_and(|s| s.success()) {
        eprintln!("[xtask] generate.py failed (needs uv; downloads Kokoro on first run)");
        exit(1);
    }
    let packed = Command::new("python3").arg("-I").arg(dir.join("pack.py")).arg(&wavs).arg(&dir).status();
    if !packed.is_ok_and(|s| s.success()) {
        eprintln!("[xtask] pack.py failed (needs ffmpeg with libopus)");
        exit(1);
    }
    println!("[xtask] voice clips in {} (listen: {})", dir.display(), wavs.display());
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
    // 5. Minimal MXU2-accelerated ncnn static library for on-camera object detection.
    if !Path::new(".sdk/ncnn/lib/libncnn_mxu2.a").exists() {
        build_ncnn_mxu2();
    }
    // 6. YOLO11n INT8 model weights (~2.6 MB raw, ~1.96 MB xz).
    if !Path::new(".sdk/models/yolo11n_int8.bin").exists()
        || !Path::new(".sdk/models/yolo11n_int8.param").exists()
    {
        eprintln!(
            "[xtask] warning: .sdk/models/yolo11n_int8.{{param,bin}} missing; \
             quantize yolo11n.ncnn.{{param,bin}} with ncnn2table + ncnn2int8 into .sdk/models/"
        );
    }
    println!("[xtask] sdk ready");
}

fn build_ncnn_mxu2() {
    println!("[xtask] building minimal MXU2-accelerated ncnn");
    let root = workspace_root();
    let tc = root.join(TOOLCHAIN_DIR);
    let src = root.join(".sdk/.ncnn-src");
    let bld = root.join(".sdk/.ncnn-build");
    let shim_dir = root.join(".sdk/.mxu2-inc");
    let dst = root.join(".sdk/ncnn");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&bld);
    let _ = std::fs::remove_dir_all(&shim_dir);
    run("git", &["clone", "-q", "--depth", "1", NCNN_REPO, src.to_str().unwrap()]);
    // Guard raw MSA CSR inline asm in mips_usability.h (stubbed in mxu2_msa_shim.h).
    let usab = src.join("src/layer/mips/mips_usability.h");
    let text = std::fs::read_to_string(&usab).expect("read mips_usability.h");
    let patched = text
        .replace(
            "static NCNN_FORCEINLINE int __msa_cfcmsa_msacsr()",
            "#if !defined(__mips_mxu2)\nstatic NCNN_FORCEINLINE int __msa_cfcmsa_msacsr()",
        )
        .replace(
            "#endif // __mips_msa\n\nstatic NCNN_FORCEINLINE signed char float2int8",
            "#endif // !__mips_mxu2\n#endif // __mips_msa\n\nstatic NCNN_FORCEINLINE signed char float2int8",
        );
    assert_ne!(text, patched, "mips_usability.h patch did not match");
    std::fs::write(&usab, patched).expect("write patched mips_usability.h");

    std::fs::create_dir_all(&shim_dir).expect("mkdir .mxu2-inc");
    std::fs::copy(root.join("crates/detect/csrc/mxu2_msa_shim.h"), shim_dir.join("msa.h"))
        .expect("copy msa.h shim");

    // First configure once to discover all WITH_LAYER_* options, then disable unused ones.
    let flags = format!(
        "-march=mips32r2 -mmxu2 -D__mips_msa=1 -I{} -O3 -ffunction-sections -fdata-sections",
        shim_dir.display()
    );
    let keep_layers = [
        "bias", "binaryop", "cast", "clip", "concat", "convolution",
        "convolutiondepthwise", "crop", "dequantize", "flatten", "gemm",
        "innerproduct", "input", "interp", "matmul", "noop", "packing",
        "padding", "permute", "pooling", "quantize", "relu", "requantize",
        "reshape", "scale", "sigmoid", "slice", "softmax", "split", "swish",
    ];
    let base_args = |extra: &[String]| {
        let mut a = vec![
            "-S".into(), src.display().to_string(),
            "-B".into(), bld.display().to_string(),
            "-G".into(), "Ninja".into(),
            "-DCMAKE_SYSTEM_NAME=Linux".into(),
            "-DCMAKE_SYSTEM_PROCESSOR=mips".into(),
            format!("-DCMAKE_C_COMPILER={}/bin/mipsel-thingino-linux-uclibc-gcc", tc.display()),
            format!("-DCMAKE_CXX_COMPILER={}/bin/mipsel-thingino-linux-uclibc-g++", tc.display()),
            format!("-DCMAKE_C_FLAGS={flags}"),
            format!("-DCMAKE_CXX_FLAGS={flags}"),
            "-DCMAKE_BUILD_TYPE=Release".into(),
            "-DNCNN_OPENMP=OFF".into(),
            "-DNCNN_THREADS=OFF".into(),
            "-DNCNN_MSA=OFF".into(),
            "-DNCNN_MMI=OFF".into(),
            "-DNCNN_GNU_INLINE_ASM=OFF".into(),
            "-DNCNN_VULKAN=OFF".into(),
            "-DNCNN_BUILD_BENCHMARK=OFF".into(),
            "-DNCNN_BUILD_TOOLS=OFF".into(),
            "-DNCNN_BUILD_EXAMPLES=OFF".into(),
            "-DNCNN_BUILD_TESTS=OFF".into(),
            "-DNCNN_SIMPLEOCV=OFF".into(),
            "-DNCNN_PIXEL=ON".into(),
            "-DNCNN_PIXEL_ROTATE=OFF".into(),
            "-DNCNN_PIXEL_AFFINE=OFF".into(),
            "-DNCNN_PIXEL_DRAWING=OFF".into(),
            "-DNCNN_DISABLE_RTTI=ON".into(),
            "-DNCNN_DISABLE_EXCEPTION=ON".into(),
            // Keep NCNN_BF16=ON: upstream ncnn's MIPS INT8 Winograd path breaks
            // (and crop_mips fails to compile) when BF16 is disabled.
            "-DNCNN_BF16=ON".into(),
            "-DNCNN_INT8=ON".into(),
            "-DNCNN_RUNTIME_CPU=OFF".into(),
        ];
        a.extend_from_slice(extra);
        a
    };
    let a1 = base_args(&[]);
    let refs1: Vec<&str> = a1.iter().map(String::as_str).collect();
    run("cmake", &refs1);
    let cache = std::fs::read_to_string(bld.join("CMakeCache.txt")).expect("CMakeCache.txt");
    let off: Vec<String> = cache
        .lines()
        .filter_map(|l| l.strip_prefix("WITH_LAYER_"))
        .filter_map(|l| l.split(':').next())
        .filter(|name| !keep_layers.contains(name))
        .map(|name| format!("-DWITH_LAYER_{name}=OFF"))
        .collect();
    let a2 = base_args(&off);
    let refs2: Vec<&str> = a2.iter().map(String::as_str).collect();
    run("cmake", &refs2);
    run("ninja", &["-C", bld.to_str().unwrap(), "ncnn"]);

    std::fs::create_dir_all(dst.join("lib")).expect("mkdir .sdk/ncnn/lib");
    std::fs::create_dir_all(dst.join("include")).expect("mkdir .sdk/ncnn/include");
    std::fs::copy(bld.join("src/libncnn.a"), dst.join("lib/libncnn_mxu2.a")).expect("copy libncnn_mxu2.a");
    for h in [
        "allocator.h", "benchmark.h", "blob.h", "c_api.h", "command.h", "cpu.h",
        "datareader.h", "expression.h", "gpu.h", "layer.h", "layer_type.h", "mat.h",
        "modelbin.h", "net.h", "option.h", "paramdict.h", "pipeline.h",
        "pipelinecache.h", "simplemath.h", "simpleomp.h", "simplestl.h", "simplevk.h",
    ] {
        let p = src.join("src").join(h);
        if p.exists() {
            std::fs::copy(&p, dst.join("include").join(h)).expect("copy ncnn header");
        }
    }
    for h in ["ncnn_export.h", "platform.h", "layer_type_enum.h"] {
        let p = bld.join("src").join(h);
        if p.exists() {
            std::fs::copy(&p, dst.join("include").join(h)).expect("copy generated ncnn header");
        }
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&bld);
    let _ = std::fs::remove_dir_all(&shim_dir);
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

fn thingino_camera() -> String {
    std::env::var("THINGINO_CAMERA")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_THINGINO_CAMERA.to_string())
}

/// Prepare a `THINGINO_USER_DIR` for `camera`: uses `firmware/thingino/<camera>`
/// if present, otherwise stages the generic `firmware/thingino/t31` template
/// under `target/thingino-user/<camera>`.
fn prepare_thingino_user_dir(root: &Path, camera: &str) -> PathBuf {
    let base = root.join("firmware/thingino");
    if base.join(camera).is_dir() {
        return base;
    }
    let tmpl = base.join("t31");
    let staged_root = root.join("target/thingino-user");
    let staged_cam = staged_root.join(camera);
    let _ = std::fs::remove_dir_all(&staged_cam);
    std::fs::create_dir_all(&staged_cam).expect("mkdir target/thingino-user/<camera>");
    for name in ["local.fragment", "local.mk"] {
        let src = tmpl.join(name);
        if src.exists() {
            std::fs::copy(&src, staged_cam.join(name)).expect("copy thingino template");
        }
    }
    staged_root
}

/// Build the whitebox firmware image (firmware/README.md): thingino for an
/// Ingenic T31 camera with whiteboxd in the rootfs and nothing else listening,
/// then check what the build can't: the SD clock override took, and the libimp
/// in the image is the one whiteboxd was linked against.
fn firmware(version_override: Option<&str>) {
    let root = workspace_root();
    let camera = thingino_camera();
    let version = version_override
        .map(str::to_string)
        .or_else(|| std::env::var("WHITEBOX_VERSION").ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(default_firmware_version);
    println!("[xtask] firmware camera: {camera}, version: {version}");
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
    let out = thingino.join(format!("output/master/{camera}-3.10.14-uclibc"));
    for f in ["rootfs.squashfs", "data.jffs2", &format!("thingino-{camera}.bin")] {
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

    let user = prepare_thingino_user_dir(&root, &camera);
    let mut make = Command::new("make");
    make.current_dir(&thingino)
        .env("GROUP", "exp")
        .env("CAMERA", &camera)
        .env("WORKFLOW", "1")
        .env("ROOTFS_PARTITION_KB", ROOTFS_PARTITION_KB.to_string())
        .env("THINGINO_USER_DIR", &user)
        .env("WHITEBOX_ROOT", &root)
        .env("WHITEBOX_THINGINO", &thingino)
        .env("WHITEBOX_VERSION", &version);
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
    // whiteboxd reads the button through evdev (button.rs). thingino-button's
    // package turns these on; its daemon is removed in post-build.sh, so this
    // catches the package being dropped from the build.
    for opt in ["CONFIG_INPUT_EVDEV=y", "CONFIG_KEYBOARD_GPIO=y"] {
        if !kconfig.lines().any(|l| l == opt) {
            eprintln!("[xtask] the kernel lacks {opt}: the camera's button would do nothing (keep BR2_PACKAGE_THINGINO_BUTTON)");
            exit(1);
        }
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
    // Verify the full NOR flash image is 16 MiB with the squashfs rootfs at 0x200000.
    let image = out.join(format!("images/thingino-{camera}.bin"));
    let bytes = std::fs::read(&image).unwrap_or_else(|e| {
        eprintln!("[xtask] {}: {e}", image.display());
        exit(1)
    });
    if bytes.len() != 16 << 20 || bytes.get(0x200000..0x200004) != Some(b"hsqs".as_slice()) {
        eprintln!("[xtask] {} is not a 16 MiB image with squashfs at 0x200000", image.display());
        exit(1);
    }
    let rootfs_len = std::fs::metadata(out.join("images/rootfs.squashfs")).map(|m| m.len()).unwrap_or(0);
    let max_rootfs = u64::from(ROOTFS_PARTITION_KB) * 1024;
    if rootfs_len == 0 || rootfs_len > max_rootfs {
        eprintln!("[xtask] rootfs.squashfs ({rootfs_len} B) does not fit in ROOTFS_PARTITION_KB={ROOTFS_PARTITION_KB} ({max_rootfs} B)");
        exit(1);
    }
    let tjson = std::fs::read_to_string(out.join("target/etc/thingino.json")).unwrap_or_default();
    if tjson.contains("\"gpio_tilt\": \"63 62 61 59\"") {
        eprintln!("[xtask] target/etc/thingino.json still has inverted gpio_tilt = \"63 62 61 59\"");
        exit(1);
    }
    println!("[xtask] SD clock 24 MHz, rootfs {rootfs_len}/{max_rootfs} B, libimp matches .sdk, libalog has {from_alog:?}");
    println!("[xtask] full image: {}", image.display());
    println!("[xtask] images:");
    let _ = Command::new("sh")
        .arg("-c")
        .arg(format!("ls -l {}/images/*.bin {0}/images/uImage {0}/images/rootfs.squashfs; true", out.display()))
        .status();
}

fn default_firmware_version() -> String {
    Command::new("git")
        .args(["describe", "--tags", "--always", "--dirty"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0.1.0".into())
}

fn default_ota_key_path() -> PathBuf {
    if let Ok(p) = std::env::var("WB_OTA_SIGNING_KEY") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config/whitebox/ota-signing.key")
}

/// Generate a P-256 release signing keypair (or print the existing public key).
/// Private key lives outside the repo (`~/.config/whitebox/ota-signing.key`,
/// mode 0600); public key is committed at `firmware/ota-signing.pub`.
fn ota_keygen(key_arg: Option<&str>) {
    let root = workspace_root();
    let key_path = key_arg.map(PathBuf::from).unwrap_or_else(default_ota_key_path);
    let pub_path = root.join("firmware/ota-signing.pub");
    let key = if key_path.exists() {
        println!("[xtask] loading existing OTA signing key from {}", key_path.display());
        wb_trust::ota::OtaSigningKey::load(&key_path).unwrap_or_else(|e| {
            eprintln!("[xtask] load {}: {e}", key_path.display());
            exit(1);
        })
    } else {
        let k = wb_trust::ota::OtaSigningKey::generate();
        k.save(&key_path).unwrap_or_else(|e| {
            eprintln!("[xtask] save {}: {e}", key_path.display());
            exit(1);
        });
        println!("[xtask] generated new OTA signing key at {} (keep this private & backed up!)", key_path.display());
        k
    };
    let pub_b64u = key.pub_key_b64u();
    std::fs::write(&pub_path, format!("{pub_b64u}\n")).unwrap_or_else(|e| {
        eprintln!("[xtask] write {}: {e}", pub_path.display());
        exit(1);
    });
    println!("[xtask] wrote public key to {}", pub_path.display());
    println!("[xtask] pubkey: {pub_b64u}");
}

/// Build, sign and publish a GitHub Release for Whitebox OTA updates:
///   cargo xtask release <tag> [--notes "..."] [--draft] [--no-push] [--skip-build]
fn release(args: &[String]) {
    let mut tag: Option<String> = None;
    let mut notes: Option<String> = None;
    let mut draft = false;
    let mut no_push = false;
    let mut skip_build = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--draft" => draft = true,
            "--no-push" => no_push = true,
            "--skip-build" => skip_build = true,
            "--notes" => {
                i += 1;
                notes = Some(args.get(i).cloned().unwrap_or_else(|| {
                    eprintln!("[xtask] --notes requires a value");
                    exit(2);
                }));
            }
            s if s.starts_with('-') => {
                eprintln!("[xtask] unknown option: {s}");
                exit(2);
            }
            s if tag.is_none() => tag = Some(s.to_string()),
            s => {
                eprintln!("[xtask] unexpected argument: {s}");
                exit(2);
            }
        }
        i += 1;
    }
    let Some(tag) = tag else {
        eprintln!("usage: cargo xtask release <tag> [--notes \"...\"] [--draft] [--no-push] [--skip-build]");
        exit(2);
    };
    if !wb_trust::ota::is_valid_tag(&tag) {
        eprintln!("[xtask] invalid release tag: {tag:?}");
        exit(2);
    }

    let root = workspace_root();
    let key_path = default_ota_key_path();
    let pub_path = root.join("firmware/ota-signing.pub");
    let key = wb_trust::ota::OtaSigningKey::load(&key_path).unwrap_or_else(|e| {
        eprintln!("[xtask] cannot load OTA signing key at {} ({e}); run `cargo xtask ota-keygen` first", key_path.display());
        exit(1);
    });
    let repo_pub = std::fs::read_to_string(&pub_path).unwrap_or_else(|e| {
        eprintln!("[xtask] cannot read {} ({e}); run `cargo xtask ota-keygen` first", pub_path.display());
        exit(1);
    });
    if repo_pub.trim() != key.pub_key_b64u() {
        eprintln!("[xtask] {} does not match signing key {}", pub_path.display(), key_path.display());
        exit(1);
    }

    if !skip_build {
        firmware(Some(&tag));
    }

    let camera = thingino_camera();
    let thingino = std::env::var("THINGINO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.parent().unwrap().join("thingino-firmware"));
    let images = thingino.join(format!("output/master/{camera}-3.10.14-uclibc/images"));
    let stage = root.join("target/release-ota").join(&tag);
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).expect("stage dir");

    let full_name = format!("whitebox-t31-{tag}.bin");
    let kernel_name = format!("whitebox-t31-{tag}-kernel.uimage");
    let rootfs_name = format!("whitebox-t31-{tag}-rootfs.squashfs");

    let copy_asset = |src: PathBuf, name: &str| -> wb_trust::ota::ReleaseAsset {
        let dst = stage.join(name);
        std::fs::copy(&src, &dst).unwrap_or_else(|e| {
            eprintln!("[xtask] copy {} -> {}: {e}", src.display(), dst.display());
            exit(1);
        });
        let size = std::fs::metadata(&dst).expect("metadata").len();
        let sha256 = wb_trust::ota::sha256_file(&dst).unwrap_or_else(|e| {
            eprintln!("[xtask] sha256 {}: {e}", dst.display());
            exit(1);
        });
        wb_trust::ota::ReleaseAsset { asset: name.to_string(), size, sha256 }
    };

    let full = copy_asset(images.join(format!("thingino-{camera}.bin")), &full_name);
    let kernel = copy_asset(images.join("uImage"), &kernel_name);
    let rootfs = copy_asset(images.join("rootfs.squashfs"), &rootfs_name);

    let published_at = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let manifest = wb_trust::ota::ReleaseManifest {
        version: tag.clone(),
        camera: wb_trust::ota::T31_CAMERA.into(),
        published_at,
        notes: notes.clone(),
        rootfs_partition_kb: ROOTFS_PARTITION_KB,
        full,
        kernel,
        rootfs,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).expect("manifest json");
    let sig_b64u = key.sign_manifest(&manifest_bytes);

    // Self-verify against the baked-in public key before uploading anything.
    wb_trust::ota::verify_manifest(repo_pub.trim(), &manifest_bytes, &sig_b64u, wb_trust::ota::T31_CAMERA)
        .unwrap_or_else(|e| {
            eprintln!("[xtask] manifest self-verification failed: {e}");
            exit(1);
        });

    let manifest_path = stage.join(wb_trust::ota::MANIFEST_ASSET);
    let sig_path = stage.join(wb_trust::ota::SIGNATURE_ASSET);
    std::fs::write(&manifest_path, &manifest_bytes).expect("write manifest");
    std::fs::write(&sig_path, format!("{sig_b64u}\n")).expect("write sig");

    let mut release_files: Vec<String> = vec![
        full_name.clone(),
        kernel_name.clone(),
        rootfs_name.clone(),
        wb_trust::ota::MANIFEST_ASSET.to_string(),
        wb_trust::ota::SIGNATURE_ASSET.to_string(),
    ];

    // Bridge cameras still on <=v0.3.3 (which looked up whitebox-pan3-manifest.json
    // with camera == "wyze_campan3_t31x_gc2053_atbm6031") onto the unified t31 manifest.
    if camera == "wyze_campan3_t31x_gc2053_atbm6031" {
        let mut legacy = manifest.clone();
        legacy.camera = camera.clone();
        let legacy_bytes = serde_json::to_vec_pretty(&legacy).expect("legacy manifest json");
        let legacy_sig = key.sign_manifest(&legacy_bytes);
        wb_trust::ota::verify_manifest(repo_pub.trim(), &legacy_bytes, &legacy_sig, &camera)
            .unwrap_or_else(|e| {
                eprintln!("[xtask] legacy manifest self-verification failed: {e}");
                exit(1);
            });
        std::fs::write(stage.join("whitebox-pan3-manifest.json"), &legacy_bytes).expect("write legacy manifest");
        std::fs::write(stage.join("whitebox-pan3-manifest.sig"), format!("{legacy_sig}\n")).expect("write legacy sig");
        release_files.push("whitebox-pan3-manifest.json".into());
        release_files.push("whitebox-pan3-manifest.sig".into());
    }

    println!("[xtask] staged signed release in {}:", stage.display());
    for f in &release_files {
        let len = std::fs::metadata(stage.join(f)).map(|m| m.len()).unwrap_or(0);
        println!("  {f} ({len} bytes)");
    }

    if no_push {
        println!("[xtask] --no-push set; skipping `gh release create`");
        return;
    }

    let repo = std::env::var("WB_OTA_REPO").unwrap_or_else(|_| OTA_REPO.into());
    let mut gh = Command::new("gh");
    gh.args(["release", "create", &tag, "--repo", &repo, "--title", &format!("Whitebox {tag}")]);
    if draft {
        gh.arg("--draft");
    }
    if let Some(n) = &notes {
        gh.args(["--notes", n]);
    } else {
        gh.arg("--generate-notes");
    }
    for f in &release_files {
        gh.arg(stage.join(f));
    }
    if !gh.status().is_ok_and(|s| s.success()) {
        eprintln!("[xtask] gh release create failed");
        exit(1);
    }
    println!("[xtask] published GitHub Release {tag} on {repo}");
}

/// Install whiteboxd as the boot service. whiteboxd handles the camera's
/// button itself (button.rs), so thingino-button is stopped and removed from
/// the overlay (the firmware image no longer has it). Its init script records
/// the pre-fork pid, so it is killed by name and checked gone.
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
    let models = root.join(".sdk/models");
    if models.join("yolo11n_int8.param").exists() && models.join("yolo11n_int8.bin").exists() {
        ssh_status(host, "mkdir -p /usr/share/whitebox");
        upload_data(models.join("yolo11n_int8.param").to_str().unwrap(), "/usr/share/whitebox/yolo11n_int8.param", host);
        upload_data(models.join("yolo11n_int8.bin").to_str().unwrap(), "/usr/share/whitebox/yolo11n_int8.bin", host);
    } else {
        eprintln!("[xtask] warning: .sdk/models/yolo11n_int8.{{param,bin}} missing");
    }
    let voice_dir = root.join("crates/whiteboxd/voice");
    let mut clips: Vec<PathBuf> = std::fs::read_dir(&voice_dir)
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "wbv")).collect())
        .unwrap_or_default();
    clips.sort();
    if clips.is_empty() {
        eprintln!("[xtask] warning: no voice clips (cargo xtask voice): setup prompts will be tones");
    } else {
        ssh_status(host, "mkdir -p /usr/share/whitebox/voice");
        for c in &clips {
            let name = c.file_name().unwrap().to_string_lossy();
            upload_data(c.to_str().unwrap(), &format!("/usr/share/whitebox/voice/{name}"), host);
        }
    }
    ssh_status(
        host,
        "set -e; [ -s /etc/whitebox/env ] || { echo 'no /etc/whitebox/env: create it first (see docs/architecture.md)'; exit 1; }; \
         for s in /etc/init.d/S31raptor /etc/init.d/S32raptor-motion; do \
           [ -x \"$s\" ] && { $s stop >/dev/null 2>&1 || true; chmod -x \"$s\"; echo \"disabled $s\"; }; done; \
         killall thingino-button 2>/dev/null || true; \
         rm -f /etc/init.d/S15thingino-button /etc/thingino-button.conf /usr/bin/thingino-button; \
         n=1; for i in 1 2 3 4 5 6 7 8 9 10; do n=$(ps | grep -v grep | grep -c thingino-button || true); [ \"$n\" = 0 ] && break; sleep 0.5; done; \
         [ \"$n\" = 0 ] || { echo \"thingino-button: $n copies still running\"; exit 1; }; \
         /etc/init.d/S95whitebox restart; rm -f /tmp/whiteboxd /tmp/whiteboxd.log; \
         for i in $(seq 1 40); do logread | grep -q 'whiteboxd.*welcome from' && break; sleep 0.5; done; \
         logread | grep 'whiteboxd' | grep -q 'button: hold 5 s' || { echo 'whiteboxd is not watching the button'; exit 1; }; \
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
         if [ -f $d ] && ( ! grep -q '^UHTTPD_HTTP_LISTEN=\"127.0.0.1:80\"' $d || ! grep -q '^UHTTPD_HTTPS_LISTEN=\"127.0.0.1:443\"' $d ); then \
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
         if grep -q '^thingino:' /etc/shadow && ! grep -q '^thingino:!' /etc/shadow; then passwd -l thingino >/dev/null 2>&1; grep -q '^thingino:!' /etc/shadow && echo 'thingino account: locked'; fi; \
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
    upload_mode(local, remote, host, "755");
}

fn upload_data(local: &str, remote: &str, host: &str) {
    upload_mode(local, remote, host, "644");
}

fn upload_mode(local: &str, remote: &str, host: &str, mode: &str) {
    let f = std::fs::File::open(local).unwrap_or_else(|e| {
        eprintln!("[xtask] open {local}: {e}");
        exit(1)
    });
    let ok = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            &format!("root@{host}"),
            &format!("cat > {remote}.new && chmod {mode} {remote}.new && mv {remote}.new {remote} || {{ rm -f {remote}.new; exit 1; }}"),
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
