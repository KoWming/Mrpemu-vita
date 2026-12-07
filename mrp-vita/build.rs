fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/mrp_net.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        cc::Build::new()
            .file("src/mrp_net.c")
            .compile("mrp_net");
    }
}
