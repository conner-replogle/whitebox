//! Generate libimp bindings and emit link flags.
//! Inputs (set in .cargo/config.toml, populated by `cargo xtask sdk`):
//!   WB_IMP_INCLUDE  dir containing imp/*.h  (Ingenic T31 SDK 1.1.6 headers)
//!   WB_IMP_LIBS     dir containing libimp.so + libalog.so (copied from the device)
//!   WB_SYSROOT      uClibc-ng sysroot of the thingino toolchain
use std::{env, path::PathBuf};

fn main() {
    let inc = env::var("WB_IMP_INCLUDE").expect("WB_IMP_INCLUDE (run `cargo xtask sdk`)");
    let libs = env::var("WB_IMP_LIBS").expect("WB_IMP_LIBS (run `cargo xtask sdk`)");
    let sysroot = env::var("WB_SYSROOT").expect("WB_SYSROOT");

    // Bindings describe the mipsel o32 ABI. Their compile-time layout checks
    // only hold on that target; host builds (tests of upper layers) skip them.
    let on_target = env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("mips");
    let bindings = bindgen::Builder::default()
        .header("wrapper.h")
        .clang_args([
            "-target",
            "mipsel-linux-gnu",
            &format!("--sysroot={sysroot}"),
            &format!("-I{inc}"),
        ])
        .allowlist_function("IMP_.*")
        .allowlist_type("IMP.*|imp.*")
        .allowlist_var("IMP_.*|PIX_FMT_.*|DEV_ID_.*|FS_.*|TX_SENSOR_.*")
        .derive_default(true)
        .derive_debug(true)
        .layout_tests(on_target)
        .generate_comments(false)
        .prepend_enum_name(false)
        .generate()
        .expect("bindgen libimp");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    bindings
        .write_to_file(out.join("imp.rs"))
        .expect("write imp.rs");

    // Only link when building for the camera; host builds (docs, tests of
    // pure-Rust logic) never resolve these symbols.
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("mips") {
        println!("cargo:rustc-link-search=native={libs}");
        for l in ["imp", "alog", "pthread", "dl", "m"] {
            println!("cargo:rustc-link-lib=dylib={l}");
        }
    }
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=build.rs");
    for v in ["WB_IMP_INCLUDE", "WB_IMP_LIBS", "WB_SYSROOT"] {
        println!("cargo:rerun-if-env-changed={v}");
    }
}
