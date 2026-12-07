//! Isolated real-input Tile probe; host validation, not Vita performance evidence.
//! Usage: hosted_tile_probe isolated.mrp output-dir [comma-separated keys] [seconds]
//! Keys: softleft, select, 5, up, down, left, right, 2, 4, 6, 8, softright.
use skymrp::{run_hosted, Event, Host, MrKey};
use std::{path::PathBuf, time::Instant};

struct Probe {
    start: Instant,
    next: usize,
    frames: usize,
    inputs: Vec<MrKey>,
    release: Option<(MrKey, u128)>,
    out: PathBuf,
    duration: u64,
    previous: Vec<u8>,
    changes: usize,
}
impl Host for Probe {
    fn on_started(&mut self) { println!("TILE_PROBE started host-only=true"); }
    fn present_rgb565(&mut self, pixels: &[u8], w: u32, h: u32) {
        self.frames += 1;
        let hash = pixels.iter().fold(0xcbf29ce484222325u64, |h,b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3));
        let changed = if self.previous.len() == pixels.len() {
            self.previous.chunks_exact(2).zip(pixels.chunks_exact(2)).filter(|(a,b)| a != b).count()
        } else { (w*h) as usize };
        println!("TILE_PROBE frame={} elapsed_ms={} input_count={} changed_pixels={changed} hash={hash:016x}",
            self.frames,self.start.elapsed().as_millis(),self.next);
        if changed != 0 {
            self.changes += 1;
            // Every distinct presented frame is retained, including pre/post movement.
            let stem = format!("frame-{:04}-input-{:02}",self.frames,self.next);
            std::fs::write(self.out.join(format!("{stem}.rgb565")),pixels).unwrap();
            let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
            for p in pixels.chunks_exact(2) {
                let v = u16::from_ne_bytes([p[0],p[1]]);
                ppm.extend_from_slice(&[((v>>11)*255/31) as u8,(((v>>5)&63)*255/63) as u8,((v&31)*255/31) as u8]);
            }
            std::fs::write(self.out.join(format!("{stem}.ppm")),ppm).unwrap();
            self.previous = pixels.to_vec();
        }
    }
    fn poll_event(&mut self) -> Option<Event> {
        let now = self.start.elapsed().as_millis();
        if let Some((key, deadline)) = self.release {
            if now >= deadline {
                self.release = None;
                println!("TILE_PROBE release {key:?} elapsed_ms={now}");
                return Some(Event::KeyUp(key));
            }
            return None;
        }
        if self.next < self.inputs.len() && now >= 1800 + self.next as u128 * 1500 {
            let key = self.inputs[self.next];
            self.next += 1;
            self.release = Some((key,now+180));
            println!("TILE_PROBE input={} key={key:?} elapsed_ms={now}",self.next);
            return Some(Event::KeyDown(key));
        }
        None
    }
    fn should_stop(&mut self) -> bool { self.start.elapsed().as_secs() >= self.duration }
}
impl Drop for Probe {
    fn drop(&mut self) {
        println!("TILE_PROBE summary frames={} changed_frames={} delivered_inputs={} elapsed_ms={}",
            self.frames,self.changes,self.next,self.start.elapsed().as_millis());
    }
}
fn key(value: &str) -> MrKey {
    match value {
        "softleft" => MrKey::SoftLeft, "softright" => MrKey::SoftRight,
        "select" => MrKey::Select, "5" => MrKey::Num5,
        "up" => MrKey::Up, "down" => MrKey::Down, "left" => MrKey::Left, "right" => MrKey::Right,
        "2" => MrKey::Num2, "4" => MrKey::Num4, "6" => MrKey::Num6, "8" => MrKey::Num8,
        _ => panic!("unknown key {value}"),
    }
}
fn main() {
    let mut args = std::env::args_os().skip(1);
    let mrp = PathBuf::from(args.next().expect("isolated MRP path"));
    let out = PathBuf::from(args.next().expect("output directory"));
    let keys = args.next().map(|v|v.to_string_lossy().into_owned())
        .unwrap_or_else(||"softleft,select,softleft,select,5,select,right,6,down,8,left,4,up,2".into());
    let duration = args.next().map(|v|v.to_string_lossy().parse().expect("seconds")).unwrap_or(25);
    std::fs::create_dir_all(&out).unwrap();
    let result = run_hosted(mrp,Probe { start:Instant::now(),next:0,frames:0,
        inputs:keys.split(',').filter(|k|!k.is_empty()).map(key).collect(),release:None,
        out,duration,previous:Vec::new(),changes:0 });
    println!("TILE_PROBE result={result:?}");
    if result.is_err() { std::process::exit(1); }
}
