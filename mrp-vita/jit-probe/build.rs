fn main() {
    println!("cargo:rerun-if-changed=src/trampoline.S");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        println!("cargo:rustc-link-arg=-Wl,--undefined=sceUserMainThreadStackSize");
        println!("cargo:rustc-link-arg=-Wl,--defsym=__sce_headroom=0x1000");
    }
}
