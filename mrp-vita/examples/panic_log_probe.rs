//! Intentionally panics: invoke as a subprocess with panic=abort to test logging.
fn main() {
    let path=std::env::args().nth(1).expect("panic log path");
    mrp_vita_host::diagnostics::install_panic_log(path);
    panic!("intentional abort diagnostic probe");
}
