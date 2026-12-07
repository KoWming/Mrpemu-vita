//! Isolated real-package background reproduction. Run only a COPY of an MRP:
//! cargo run --release --features skymrp --example background_probe -- 
//!   /tmp/mrp-bg-013/gymls/gymls.mrp /tmp/mrp-bg-013/gymls-frames 30 
//!   '2000:select,4000:select,6000:select,8000:select,10000:select'
//! Timings are milliseconds since startup acknowledgment, not process launch.
//! Saves complete unscaled RGB565 frames as BMP without external dependencies.
use skymrp::{Event, Host, MrKey};
use std::{collections::VecDeque, fs::OpenOptions, io::Write, path::{Path, PathBuf}, time::{Duration, Instant}};

fn key(s: &str) -> Result<MrKey, String> {
    Ok(match s { "select" => MrKey::Select, "leftsoft" => MrKey::SoftLeft,
        "rightsoft" => MrKey::SoftRight, "up" => MrKey::Up, "down" => MrKey::Down,
        "left" => MrKey::Left, "right" => MrKey::Right, "5" => MrKey::Num5,
        _ => return Err(format!("unknown key {s}")) })
}
fn bmp(path: &Path, pixels: &[u8], width: u32, height: u32) -> std::io::Result<()> {
    let stride = (width * 3 + 3) & !3;
    let size = 54 + stride * height;
    let mut bytes = vec![0; size as usize];
    bytes[..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&size.to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&width.to_le_bytes());
    bytes[22..26].copy_from_slice(&height.to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
    for y in 0..height { for x in 0..width {
        let i = ((y * width + x) * 2) as usize;
        let p = u16::from_ne_bytes([pixels[i], pixels[i + 1]]);
        let o = (54 + (height - 1 - y) * stride + x * 3) as usize;
        let (r,g,b) = (((p >> 11) & 31) as u8, ((p >> 5) & 63) as u8, (p & 31) as u8);
        bytes[o..o+3].copy_from_slice(&[(b << 3) | (b >> 2), (g << 2) | (g >> 4), (r << 3) | (r >> 2)]);
    }}
    OpenOptions::new().write(true).create_new(true).open(path)?.write_all(&bytes)
}
struct Probe {
    born: Instant, started: Option<Instant>, seconds: u64, output: PathBuf,
    events: VecDeque<(u64, Event)>, frames: u64, next_capture: u128,
    last: Vec<u8>, last_size: (u32,u32), error: Option<String>,
}
impl Host for Probe {
    fn on_started(&mut self) { self.started = Some(Instant::now()); println!("STARTED process_ms={}", self.born.elapsed().as_millis()); }
    fn on_cpu_progress(&mut self, instructions: u64, svc: u64) {
        if instructions / 1_000_000 % 10 == 0 { println!("CPU process_ms={} instructions={instructions} svc={svc}", self.born.elapsed().as_millis()); }
    }
    fn present_rgb565(&mut self, pixels: &[u8], width: u32, height: u32) {
        self.frames += 1;
        let ms = self.started.unwrap_or(self.born).elapsed().as_millis();
        let changed = self.last.chunks_exact(2).zip(pixels.chunks_exact(2)).filter(|(a,b)| a != b).count();
        let black = pixels.chunks_exact(2).filter(|p| p[0] == 0 && p[1] == 0).count();
        if self.frames == 1 || ms >= self.next_capture {
            let file = self.output.join(format!("frame-{:05}-{:06}ms.bmp", self.frames, ms));
            if let Err(e) = bmp(&file, pixels, width, height) { self.error = Some(e.to_string()); }
            println!("FRAME {} ms={ms} size={width}x{height} black={black} changed={changed} file={}", self.frames, file.display());
            self.next_capture = ms + 500;
        }
        self.last.clear(); self.last.extend_from_slice(pixels); self.last_size = (width,height);
    }
    fn poll_event(&mut self) -> Option<Event> {
        let ms = self.started?.elapsed().as_millis();
        if self.events.front().is_some_and(|(time,_)| ms >= *time as u128) {
            let (_,event) = self.events.pop_front().unwrap();
            println!("INPUT ms={ms} frame={} event={event:?}", self.frames);
            return Some(event);
        }
        None
    }
    fn should_stop(&mut self) -> bool {
        self.error.is_some() || self.started.is_some_and(|s| s.elapsed() >= Duration::from_secs(self.seconds))
            || self.born.elapsed() >= Duration::from_secs(self.seconds + 30)
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        if !self.last.is_empty() {
            if let Err(e) = bmp(&self.output.join("final.bmp"), &self.last, self.last_size.0, self.last_size.1) { eprintln!("final frame: {e}"); }
        }
        println!("SUMMARY frames={} process_ms={} remaining_events={} error={:?}", self.frames, self.born.elapsed().as_millis(), self.events.len(), self.error);
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mrp = PathBuf::from(args.next().ok_or("usage: background_probe COPIED_MRP NEW_OUTPUT_DIR [seconds] [ms:key,...]")?);
    let output = PathBuf::from(args.next().ok_or("missing output directory")?);
    let seconds = args.next().unwrap_or_else(|| "30".into()).parse::<u64>()?;
    if seconds == 0 || seconds > 3600 { return Err("seconds must be 1..3600".into()); }
    let script = args.next().unwrap_or_default();
    if args.next().is_some() { return Err("too many arguments".into()); }
    let mut events = Vec::new();
    for step in script.split(',').filter(|s| !s.is_empty()) {
        let (ms,k) = step.split_once(':').ok_or("expected ms:key")?;
        let ms: u64 = ms.parse()?; let k = key(k)?;
        events.push((ms, Event::KeyDown(k))); events.push((ms + 100, Event::KeyUp(k)));
    }
    events.sort_by_key(|(ms,_)| *ms);
    std::fs::create_dir(&output)?; // Refuse to overwrite any previous evidence.
    println!("PACKAGE {} OUTPUT {} seconds={seconds} script={script}", mrp.canonicalize()?.display(), output.display());
    let probe = Probe { born: Instant::now(), started: None, seconds, output, events: events.into(), frames: 0, next_capture: 0, last: Vec::new(), last_size: (0,0), error: None };
    let outcome = skymrp::run_hosted(mrp, probe)?;
    println!("OUTCOME {outcome:?}");
    Ok(())
}
