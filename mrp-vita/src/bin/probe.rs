//! Headless integration probe: measures host-visible frames, not Vita performance.
use mrp_vita_host::frame::{Frame, FrameMailbox};
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use std::time::{Duration, Instant};

struct Probe {
    frames: Arc<AtomicU64>,
    mailbox: FrameMailbox,
    deadline: Instant,
    started: Instant,
    script: Vec<(u64, skymrp::Event)>,
    script_idx: usize,
    heap_kb: Option<usize>,
}
impl skymrp::Host for Probe {
    fn present_rgb565(&mut self, pixels: &[u8], width: u32, height: u32) {
        match Frame::rgb565(width, height, pixels).and_then(|f| self.mailbox.publish(f)) {
            Ok(()) => { self.frames.fetch_add(1, Ordering::Relaxed); }
            Err(error) => eprintln!("frame rejected: {error}"),
        }
    }
    fn poll_event(&mut self) -> Option<skymrp::Event> {
        if let Some((at_ms, ev)) = self.script.get(self.script_idx) {
            if self.started.elapsed() >= Duration::from_millis(*at_ms) {
                self.script_idx += 1;
                return Some(ev.clone());
            }
        }
        None
    }
    fn heap_size_kb(&self) -> Option<usize> { self.heap_kb }
    fn should_stop(&mut self) -> bool { Instant::now() >= self.deadline }
    // Same opt-in switch the Vita worker uses, so host analysis can exercise
    // the profiler and the sampling reports without a device.
    fn runtime_profiling_enabled(&self) -> bool {
        std::env::var_os("MRP_EXEC_PROFILE").is_some_and(|value| value == "1")
    }
}
fn parse_key(name: &str) -> Option<skymrp::MrKey> {
    use skymrp::MrKey;
    match name {
        "select" | "ok" => Some(MrKey::Select),
        "softleft" | "sl" => Some(MrKey::SoftLeft),
        "softright" | "sr" => Some(MrKey::SoftRight),
        "up" => Some(MrKey::Up),
        "down" => Some(MrKey::Down),
        "left" => Some(MrKey::Left),
        "right" => Some(MrKey::Right),
        "0" => Some(MrKey::Num0), "1" => Some(MrKey::Num1), "2" => Some(MrKey::Num2),
        "3" => Some(MrKey::Num3), "4" => Some(MrKey::Num4), "5" => Some(MrKey::Num5),
        "6" => Some(MrKey::Num6), "7" => Some(MrKey::Num7), "8" => Some(MrKey::Num8),
        "9" => Some(MrKey::Num9),
        _ => None,
    }
}
fn parse_script() -> Vec<(u64, skymrp::Event)> {
    let mut out = Vec::new();
    if let Ok(raw) = std::env::var("MRP_PROBE_KEYS") {
        for item in raw.split(',').filter(|s| !s.is_empty()) {
            if let Some((ms_s, key_s)) = item.split_once(':') {
                if let (Ok(ms), Some(k)) = (ms_s.parse::<u64>(), parse_key(key_s)) {
                    out.push((ms, skymrp::Event::KeyDown(k)));
                    out.push((ms + 100, skymrp::Event::KeyUp(k)));
                }
            }
        }
    } else if std::env::var_os("MRP_PROBE_SELECT").is_some() {
        let at = std::env::var("MRP_PROBE_SELECT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
        out.push((at, skymrp::Event::KeyDown(skymrp::MrKey::Select)));
        out.push((at + 100, skymrp::Event::KeyUp(skymrp::MrKey::Select)));
    }
    out.sort_by_key(|(ms, _)| *ms);
    out
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    skymrp::set_log_sink(|msg| eprintln!("{msg}"));
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("usage: mrp-probe PATH_TO_MRP [SECONDS] [OUTPUT.bmp]")?;
    let seconds: u64 = args.next().unwrap_or_else(|| "5".into()).parse()?;
    if seconds == 0 || seconds > 3600 { return Err("seconds must be 1..3600".into()); }
    let output=args.next();
    if args.next().is_some() { return Err("too many arguments".into()); }
    if !std::path::Path::new(&path).is_file() { return Err("MRP file does not exist".into()); }
    let started = Instant::now();
    let frames = Arc::new(AtomicU64::new(0));
    let mailbox = FrameMailbox::default();
    let host = Probe {
        frames: frames.clone(),
        mailbox: mailbox.clone(),
        deadline: started + Duration::from_secs(seconds),
        started,
        script: parse_script(),
        script_idx: 0,
        heap_kb: std::env::var("MRP_PROBE_HEAP_KB").ok().and_then(|v| v.parse().ok()),
    };
    let outcome = skymrp::run_hosted(&path, host)?;
    println!("outcome={outcome:?} elapsed_ms={} frames={}", started.elapsed().as_millis(), frames.load(Ordering::Relaxed));
    if let Some(frame) = mailbox.take_latest()? {
        println!("last_frame={}x{} bytes={}", frame.width, frame.height, frame.pixels.len());
        if let Some(path)=output {
            use std::io::Write;
            let stride=(frame.width*3+3)&!3;
            let size=54+stride*frame.height;
            let mut bmp=vec![0u8;size as usize];
            bmp[..2].copy_from_slice(b"BM"); bmp[2..6].copy_from_slice(&size.to_le_bytes());
            bmp[10..14].copy_from_slice(&54u32.to_le_bytes()); bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
            bmp[18..22].copy_from_slice(&frame.width.to_le_bytes()); bmp[22..26].copy_from_slice(&frame.height.to_le_bytes());
            bmp[26..28].copy_from_slice(&1u16.to_le_bytes()); bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
            for y in 0..frame.height {for x in 0..frame.width {
                let i=((y*frame.width+x)*2) as usize;
                let p=u16::from_le_bytes([frame.pixels[i],frame.pixels[i+1]]);
                let o=(54+(frame.height-1-y)*stride+x*3) as usize;
                let r=((p>>11)&31) as u8;let g=((p>>5)&63) as u8;let b=(p&31) as u8;
                bmp[o..o+3].copy_from_slice(&[(b<<3)|(b>>2),(g<<2)|(g>>4),(r<<3)|(r>>2)]);
            }}
            // Never overwrite an existing screenshot or game file.
            std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?.write_all(&bmp)?;
            println!("frame saved: {path}");
        }
    }
    Ok(())
}
