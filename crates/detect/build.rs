//! Build the C++ FastestDet/ncnn bridge when cross-building for the T31X camera.
//! Prebuilt minimal MXU2 `libncnn_mxu2.a` and headers are populated in `.sdk/ncnn`
//! by `cargo xtask sdk`.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=csrc/wb_detect.h");
    println!("cargo:rerun-if-changed=csrc/wb_detect.cpp");
    println!("cargo:rerun-if-changed=csrc/mxu2_msa_shim.h");
    println!("cargo:rerun-if-env-changed=WB_NCNN_DIR");

    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("mips") {
        return;
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let ncnn_dir = std::env::var("WB_NCNN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| root.join(".sdk/ncnn"));
    let ncnn_inc = ncnn_dir.join("include");
    let ncnn_lib = ncnn_dir.join("lib");
    let lib_file = ncnn_lib.join("libncnn_mxu2.a");
    println!("cargo:rerun-if-changed={}", lib_file.display());
    println!("cargo:rerun-if-changed={}", ncnn_inc.join("layer_type_enum.h").display());
    assert!(
        lib_file.exists(),
        "missing {} (run `cargo xtask sdk`)",
        lib_file.display()
    );

    let gxx = root.join(
        ".toolchain/mipsel-thingino-linux-uclibc_sdk-buildroot/bin/mipsel-thingino-linux-uclibc-g++",
    );
    let ar = root.join(
        ".toolchain/mipsel-thingino-linux-uclibc_sdk-buildroot/bin/mipsel-thingino-linux-uclibc-ar",
    );

    // Put our MXU2-as-MSA shim in an include dir named `msa.h` so ncnn's headers
    // find it without touching upstream ncnn source.
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let shim_dir = out_dir.join("mxu2-inc");
    std::fs::create_dir_all(&shim_dir).expect("mkdir mxu2-inc");
    std::fs::copy("csrc/mxu2_msa_shim.h", shim_dir.join("msa.h")).expect("copy msa.h shim");

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .compiler(&gxx)
        .archiver(&ar)
        .file("csrc/wb_detect.cpp")
        .include("csrc")
        .include(&ncnn_inc)
        .include(&shim_dir)
        .flag("-march=mips32r2")
        .flag("-mmxu2")
        .flag("-D__mips_msa=1")
        .flag("-O3")
        .flag("-fno-rtti")
        .flag("-fno-exceptions")
        .flag("-ffunction-sections")
        .flag("-fdata-sections")
        .cpp_link_stdlib(None);
    build.compile("wb_detect");

    println!("cargo:rustc-link-search=native={}", ncnn_lib.display());
    println!("cargo:rustc-link-lib=static=ncnn_mxu2");
    println!("cargo:rustc-link-lib=dylib=stdc++");
    println!("cargo:rustc-link-lib=dylib=m");
}
