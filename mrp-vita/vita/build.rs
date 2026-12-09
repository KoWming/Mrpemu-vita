fn main() {
    println!("cargo:rerun-if-changed=../../VERSION");
    println!("cargo:rerun-if-env-changed=MRP_APP_VER");
    let app_ver = std::env::var("MRP_APP_VER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let ver_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../VERSION");
            std::fs::read_to_string(ver_path).ok()
        })
        .map(|s| s.trim().trim_start_matches('v').to_owned())
        .unwrap_or_else(|| "01.30".to_owned());
    println!("cargo:rustc-env=MRP_APP_VER={app_ver}");
    println!("cargo:rustc-env=MRP_BUILD_PROFILE={}",std::env::var("PROFILE").unwrap());
    println!("cargo:rustc-env=MRP_OPT_LEVEL={}",std::env::var("OPT_LEVEL").unwrap());
    // cargo-vita/vita-elf-create reads this symbol. Retain it even if no Rust
    // code references it so QuickJS cannot fall back to a tiny default stack.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        println!("cargo:rustc-link-lib=curl");
        println!("cargo:rustc-link-lib=ssl");
        println!("cargo:rustc-link-lib=crypto");
        println!("cargo:rustc-link-lib=z");
        println!("cargo:rustc-link-lib=zstd");
        println!("cargo:rustc-link-lib=pthread");
        println!("cargo:rustc-link-lib=SceCommonDialog_stub");
        println!("cargo:rustc-link-arg-bin=mrp-vita-native=-Wl,--undefined=sceUserMainThreadStackSize");
        // The SDK's active armvita linker script honors this before aligning
        // the next load segment. Reserve space for vita-elf-create metadata;
        // packaging checks the actual PT_LOAD gap, not a fixed metadata size.
        println!("cargo:rustc-link-arg-bin=mrp-vita-native=-Wl,--defsym=__sce_headroom=0x1000");
    }
}
