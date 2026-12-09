fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/mrp_net.c");
    println!("cargo:rerun-if-changed=src/mrp_ime.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        cc::Build::new()
            .file("src/mrp_net.c")
            .file("src/mrp_ime.c")
            .compile("mrp_net");
        println!("cargo:rustc-link-lib=SceCommonDialog_stub");
    }
}
