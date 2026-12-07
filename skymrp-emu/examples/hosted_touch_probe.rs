//! Real-package touch probe. Host validation only, not Vita input/performance evidence.
//! Usage: hosted_touch_probe isolated.mrp output-dir [actions] [seconds]
//! Actions are comma-separated: softleft, down, up, left, right, or x:y taps.
//! Each tap emits MouseDown then MouseUp 180ms later, in guest screen coordinates.
use skymrp::{run_hosted, Event, Host, MrKey};
use std::{path::PathBuf, time::Instant};

#[derive(Clone, Debug)]
enum Input { Key(MrKey), Touch(f32, f32) }
impl Input {
    fn event(&self, down: bool) -> Event {
        match *self {
            Self::Key(key) => if down { Event::KeyDown(key) } else { Event::KeyUp(key) },
            Self::Touch(x, y) => if down { Event::MouseDown((x,y)) } else { Event::MouseUp((x,y)) },
        }
    }
}
struct Probe {
    start: Instant, next: usize, frames: usize, inputs: Vec<Input>,
    release: Option<(Input, u128)>, out: PathBuf, duration: u64,
    previous: Vec<u8>, changes: usize,
}
impl Host for Probe {
    fn on_started(&mut self) { println!("TOUCH_PROBE started host-only=true guest-coordinate-input=true"); }
    fn present_rgb565(&mut self, pixels: &[u8], w: u32, h: u32) {
        self.frames += 1;
        let hash = pixels.iter().fold(0xcbf29ce484222325u64, |h,b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3));
        let changed = if self.previous.len() == pixels.len() {
            self.previous.chunks_exact(2).zip(pixels.chunks_exact(2)).filter(|(a,b)| a != b).count()
        } else { (w*h) as usize };
        println!("TOUCH_PROBE frame={} elapsed_ms={} input_count={} changed_pixels={changed} hash={hash:016x}",
            self.frames,self.start.elapsed().as_millis(),self.next);
        if changed != 0 {
            self.changes += 1;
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
        if let Some((ref input, deadline)) = self.release {
            if now < deadline { return None; }
            let event = input.event(false);
            self.release = None;
            println!("TOUCH_PROBE release {event:?} elapsed_ms={now}");
            return Some(event);
        }
        if self.next < self.inputs.len() && now >= 1800 + self.next as u128 * 1200 {
            let input = self.inputs[self.next].clone();
            self.next += 1;
            let event = input.event(true);
            self.release = Some((input,now+180));
            println!("TOUCH_PROBE input={} event={event:?} elapsed_ms={now}",self.next);
            return Some(event);
        }
        None
    }
    fn should_stop(&mut self) -> bool { self.start.elapsed().as_secs() >= self.duration }
}
impl Drop for Probe {
    fn drop(&mut self) {
        println!("TOUCH_PROBE summary frames={} changed_frames={} delivered_inputs={} elapsed_ms={}",
            self.frames,self.changes,self.next,self.start.elapsed().as_millis());
    }
}
fn input(value: &str) -> Input {
    if let Some((x,y)) = value.split_once(':') {
        return Input::Touch(x.parse().expect("touch x"),y.parse().expect("touch y"));
    }
    Input::Key(match value {
        "softleft" => MrKey::SoftLeft, "softright" => MrKey::SoftRight,
        "select" => MrKey::Select, "5" => MrKey::Num5,
        "up" => MrKey::Up, "down" => MrKey::Down, "left" => MrKey::Left, "right" => MrKey::Right,
        "2" => MrKey::Num2, "4" => MrKey::Num4, "6" => MrKey::Num6, "8" => MrKey::Num8,
        _ => panic!("unknown input {value}"),
    })
}
fn main() {
    let mut args = std::env::args_os().skip(1);
    let mrp = PathBuf::from(args.next().expect("isolated MRP path"));
    let out = PathBuf::from(args.next().expect("output directory"));
    let actions = args.next().map(|v|v.to_string_lossy().into_owned())
        .unwrap_or_else(||"softleft,120:160,120:180,120:240,120:280,30:280,210:280,down".into());
    let inputs: Vec<_> = actions.split(',').filter(|k|!k.is_empty()).map(input).collect();
    let duration = args.next().map(|v|v.to_string_lossy().parse().expect("seconds")).unwrap_or(4+inputs.len() as u64*2);
    std::fs::create_dir_all(&out).unwrap();
    let result = run_hosted(mrp,Probe { start:Instant::now(),next:0,frames:0,
        inputs,release:None,out,duration,previous:Vec::new(),changes:0 });
    println!("TOUCH_PROBE result={result:?}");
    if result.is_err() { std::process::exit(1); }
}
