//! Real-input, bounded host probe. Not a Vita performance or hardware test.
use skymrp::{run_hosted, Event, Host, MrKey};
use std::{collections::VecDeque, path::PathBuf, time::Instant};
struct Probe { start: Instant, next: usize, frames: usize, queue: VecDeque<Event>, out: PathBuf }
impl Host for Probe {
    fn on_started(&mut self) { println!("SPRITE_PROBE started"); }
    fn present_rgb565(&mut self, pixels: &[u8], w: u32, h: u32) {
        self.frames += 1;
        let hash = pixels.iter().fold(0xcbf29ce484222325u64, |h,b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3));
        println!("SPRITE_PROBE frame={} elapsed_ms={} hash={hash:016x}",self.frames,self.start.elapsed().as_millis());
        std::fs::write(self.out.join("latest.rgb565"),pixels).unwrap();
        if self.frames <= 20 || self.frames % 20 == 0 {
            let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
            for p in pixels.chunks_exact(2) {
                let v = u16::from_ne_bytes([p[0],p[1]]);
                ppm.extend_from_slice(&[((v>>11)*255/31) as u8,(((v>>5)&63)*255/63) as u8,((v&31)*255/31) as u8]);
            }
            std::fs::write(self.out.join(format!("frame-{:04}.ppm",self.frames)),ppm).unwrap();
        }
    }
    fn poll_event(&mut self) -> Option<Event> {
        if let Some(event) = self.queue.pop_front() { return Some(event); }
        // Start on the Vita maps to SoftLeft; Select/confirm maps to MrKey::Select.
        let keys = [MrKey::SoftLeft,MrKey::Select,MrKey::SoftLeft,MrKey::Select,MrKey::Num5,MrKey::Select];
        if self.next < keys.len() && self.start.elapsed().as_millis() >= 1800 + self.next as u128*1500 {
            let key = keys[self.next]; self.next += 1;
            println!("SPRITE_PROBE input {key:?}");
            self.queue.push_back(Event::KeyUp(key));
            return Some(Event::KeyDown(key));
        }
        None
    }
    fn should_stop(&mut self) -> bool { self.start.elapsed().as_secs() >= 13 }
}
fn main() {
    let mut args = std::env::args_os().skip(1);
    let mrp = PathBuf::from(args.next().expect("isolated MRP path"));
    let out = PathBuf::from(args.next().expect("output directory"));
    std::fs::create_dir_all(&out).unwrap();
    let result = run_hosted(mrp,Probe { start:Instant::now(),next:0,frames:0,queue:VecDeque::new(),out });
    println!("SPRITE_PROBE result={result:?}");
    if result.is_err() { std::process::exit(1); }
}
