//! Self-authored fixed-work ARM loop. Host timing is NOT a Vita FPS prediction.
//! cargo run --release --no-default-features --features embedded --example hosted_perf_probe
use skymrp::{Host,run_hosted,RunOutcome};
use std::time::Instant;
struct Probe;
impl Host for Probe {fn present_rgb565(&mut self,_:&[u8],_:u32,_:u32){}}
fn main(){
    // Standard extension registration stub, followed by a startup-only loop.
    // r0=0x100000; subs r0,r0,#1; bne loop = 2,097,152 measured loop instructions.
    let words:[u32;24]=[
        0,0,0xe92d4010,0xe51f4014,0xe28f0010,0xe3a01004,
        0xe5943064,0xe1a0e00f,0xe12fff13,0xe8bd8010,
        0xe92d4010,0xe51f4034,0xe3510000,0x1a000006,
        0xe3a00601,0xe2500001,0x1afffffd,
        0xe594c0d8,0xe1a0e00f,0xe12fff1c,0xe7ffdefe,
        0xe3a00000,0xe8bd8010,0xe7ffdefe];
    let code:Vec<_>=words.iter().flat_map(|w|w.to_le_bytes()).collect();
    let mut data=b"MRPG".to_vec();data.extend_from_slice(&232u32.to_le_bytes());data.resize(240,0);
    let name=b"cfunction.ext\0";data.extend_from_slice(&(name.len() as u32).to_le_bytes());data.extend_from_slice(name);
    data.extend_from_slice(&(code.len() as u32).to_le_bytes());data.extend_from_slice(&code);
    let length=data.len() as u32;data[8..12].copy_from_slice(&length.to_le_bytes());
    let dir=std::env::temp_dir().join(format!("mrp-arm-perf-{}",std::process::id()));std::fs::create_dir_all(&dir).unwrap();
    let path=dir.join("loop.mrp");std::fs::write(&path,data).unwrap();
    let rounds:u32=std::env::var("MRP_PERF_ROUNDS").ok().and_then(|v|v.parse().ok()).unwrap_or(3);
    let mut best=f64::MAX;
    for round in 0..rounds {
        let start=Instant::now();assert_eq!(run_hosted(&path,Probe),Ok(RunOutcome::Exited));
        let elapsed=start.elapsed();let ms=elapsed.as_secs_f64()*1000.0;best=best.min(ms);
        println!("round={round} loop_instructions=2097152 total_ms={ms:.3} loop_mips_lower_bound={:.3}",2.097152/elapsed.as_secs_f64());
    }
    println!("best_ms={best:.3} best_loop_mips_lower_bound={:.3}",2.097152/(best/1000.0));
}
