//! Run via RUSTFLAGS='-C panic=abort' cargo run --no-default-features --features embedded --example hosted_abort_probe
#[path = "support/fixture.rs"]
mod fixture;
use skymrp::{run_hosted, Host, RunOutcome};
struct Probe { frames: usize, stop: bool }
impl Host for Probe {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) { self.frames += 1; }
    fn should_stop(&mut self) -> bool { self.stop && self.frames >= 3 }
}
// Native ARM fixture calls the actual function-table export with a wrapped
// length. Both pointers are valid code addresses; n=-1 is the RX failure class.
fn invalid_copy_package(slot: u32) -> Vec<u8> {
    assert!(slot == 3 || slot == 4);
    let words = [
        0u32, 0,
        // Register callback at byte offset 40 through mr_c_function_new (slot 25).
        0xe92d4010, 0xe51f4014, 0xe28f0010, 0xe3a01004,
        0xe5943064, 0xe1a0e00f, 0xe12fff13, 0xe8bd8010,
        // callback: table in r4, dst=r0, src=r1, n=0xffffffff in r2.
        0xe92d4010, 0xe51f4034,
        0xe1a0000f, // mov r0,pc
        0xe1a0100f, // mov r1,pc
        0xe3e02000, // mvn r2,#0
        0xe594c000 | (slot * 4), // ldr r12,[r4,#slot*4]
        0xe1a0e00f, 0xe12fff1c, // mov lr,pc; bx r12
        0xe7ffdefe, // Undefined instruction: failed call must never resume guest.
    ];
    let code: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let name = b"cfunction.ext\0";
    let mut data = b"MRPG".to_vec();
    data.extend_from_slice(&232u32.to_le_bytes());
    data.resize(240, 0);
    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
    data.extend_from_slice(name);
    data.extend_from_slice(&(code.len() as u32).to_le_bytes());
    data.extend_from_slice(&code);
    let len = data.len() as u32;
    data[8..12].copy_from_slice(&len.to_le_bytes());
    data
}

fn main() {
    let dir = std::env::temp_dir().join(format!("skymrp-abort-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (mode, expected) in [(fixture::Mode::Exit, RunOutcome::Exited), (fixture::Mode::NestedStop, RunOutcome::Stopped)] {
        let path = dir.join("probe.mrp");
        std::fs::write(&path, fixture::package(mode)).unwrap();
        assert_eq!(run_hosted(&path, Probe { frames: 0, stop: expected == RunOutcome::Stopped }), Ok(expected));
    }
    for (slot, operation) in [(3, "mr_memcpy"), (4, "mr_memmove")] {
        let path = dir.join("invalid-copy.mrp");
        std::fs::write(&path, invalid_copy_package(slot)).unwrap();
        let error = run_hosted(&path, Probe { frames: 0, stop: false })
            .expect_err("invalid guest copy must return Err, not abort or succeed");
        assert!(error.contains(operation), "wrong error: {error}");
        assert!(error.contains("invalid guest memory range"), "wrong error: {error}");
        assert!(error.contains("n=0xffffffff"), "guest length was not preserved: {error}");
        // Restart in this same process after each fault to catch leaked terminal state.
        let path = dir.join("after-copy-failure.mrp");
        std::fs::write(&path, fixture::package(fixture::Mode::Exit)).unwrap();
        assert_eq!(run_hosted(&path, Probe { frames: 0, stop: false }), Ok(RunOutcome::Exited));
        println!("abort-profile {operation} failure + subsequent good run passed");
    }
    println!("abort-profile normal exit + nested cancellation + invalid copies passed");
}
