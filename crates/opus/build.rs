//! Link the device's libopus.so (copied into WB_IMP_LIBS by `cargo xtask sdk`).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("mips") {
        let libs = std::env::var("WB_IMP_LIBS").expect("WB_IMP_LIBS (run `cargo xtask sdk`)");
        println!("cargo:rustc-link-search=native={libs}");
        println!("cargo:rustc-link-lib=dylib=opus");
    }
    println!("cargo:rerun-if-env-changed=WB_IMP_LIBS");
}
