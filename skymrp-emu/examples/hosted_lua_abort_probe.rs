//! Synthetic integration probe: RUSTFLAGS='-C panic=abort' cargo run
//! --no-default-features --features embedded,lua --example hosted_lua_abort_probe
#[cfg(all(feature = "embedded", feature = "lua"))]
fn main() {
    use skymrp::{run_hosted, Host, RunOutcome};
    struct Probe { checks: usize, cancel: bool, deadline: std::time::Instant }
    impl Host for Probe {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
        fn should_stop(&mut self) -> bool {
            self.checks += 1;
            (self.cancel && self.checks >= 30) || self.deadline.elapsed().as_secs() >= 5
        }
    }
    let dir = std::path::Path::new("/tmp").join(format!("skymrp-lua-abort-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (source, expected) in [
        ("while true do end", Ok(RunOutcome::Stopped)),
        ("function tick() while true do end end; _timerStart(nil, 1, 'tick')", Ok(RunOutcome::Stopped)),
        ("_exit(); while true do end", Ok(RunOutcome::Exited)),
        ("function tick() error('abort-profile fault') end; _timerStart(nil,1,'tick')", Err("abort-profile fault")),
        ("TileSet(0,0,0,2,2,2); assert(not pcall(GetTile,0,2,0)); SetTile(0,1,1,7); assert(GetTile(0,1,1)==7); _exit()", Ok(RunOutcome::Exited)),
    ] {
        let mut package = b"MRPG".to_vec();
        package.extend_from_slice(&232u32.to_le_bytes());
        package.resize(240, 0);
        package.extend_from_slice(&9u32.to_le_bytes());
        package.extend_from_slice(b"start.mr\0");
        package.extend_from_slice(&(source.len() as u32).to_le_bytes());
        package.extend_from_slice(source.as_bytes());
        let size = package.len() as u32;
        package[8..12].copy_from_slice(&size.to_le_bytes());
        let path = dir.join("probe.mrp");
        std::fs::write(&path, package).unwrap();
        let result = run_hosted(path, Probe { checks: 0, cancel: expected == Ok(RunOutcome::Stopped), deadline:std::time::Instant::now() });
        match expected {
            Ok(outcome) => assert_eq!(result, Ok(outcome)),
            Err(message) => assert!(result.unwrap_err().contains(message)),
        }
    }
    println!("Lua abort-profile cancellation + normal exit + runtime fault + Tile bounds passed");
}

#[cfg(not(all(feature = "embedded", feature = "lua")))]
fn main() { eprintln!("This probe requires embedded,lua features"); }
