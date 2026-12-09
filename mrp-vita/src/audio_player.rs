//! Audio player for MRP applications, supporting WAV (PCM & IMA-ADPCM)
//! and MIDI synthesis with playback into the host audio ring buffer.

#[cfg(any(feature = "skymrp", test))]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
#[cfg(feature = "skymrp")]
use std::sync::Condvar;
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(feature = "skymrp")]
use skymrp::audio::SoundType;

/// Hardware output sample rate in Hz.
/// PS Vita `SCE_AUDIO_OUT_PORT_TYPE_MAIN` requires 48000 Hz (44100 Hz returns
/// `SCE_AUDIO_OUT_ERROR_INVALID_SAMPLE_FREQ` = 0x80260008 and forces a BGM fallback).
pub const OUTPUT_SAMPLE_RATE: u32 = 48000;

/// Largest hardware grain used by the Vita frontend (stereo i16 frames).
pub const OUTPUT_BLOCK_FRAMES: usize = 1024;

/// Two stable, DMA-aligned grains for `sceAudioOutOutput`.
///
/// A successful blocking output call has *accepted* its grain; it does not mean
/// the device has finished reading it. Only prepare the other grain after the
/// call returns. Once the following call returns, the older grain is reusable.
/// Keep this object in place and alive until the port has been drained/released.
#[repr(C, align(64))]
pub struct AudioOutputBuffers {
    // Each grain is 4096 bytes, so both starts retain the struct's 64-byte alignment.
    samples: [[i16; OUTPUT_BLOCK_FRAMES * 2]; 2],
    frames: usize,
    next: usize,
}

impl AudioOutputBuffers {
    pub fn new(frames: usize) -> Self {
        assert!(frames > 0 && frames <= OUTPUT_BLOCK_FRAMES && frames % 64 == 0);
        Self {
            samples: [[0; OUTPUT_BLOCK_FRAMES * 2]; 2],
            frames,
            next: 0,
        }
    }

    /// Prepare and submit one grain. Rotate only if the port accepted it, so an
    /// error/retry cannot accidentally recycle the preceding, still-playing grain.
    pub fn submit_next(&mut self, submit: impl FnOnce(&mut [i16]) -> i32) -> i32 {
        let result = submit(&mut self.samples[self.next][..self.frames * 2]);
        if result >= 0 {
            self.next ^= 1;
        }
        result
    }
}

static AUDIO_ENABLED: AtomicBool = AtomicBool::new(true);
static AUDIO_VOLUME: AtomicU8 = AtomicU8::new(100);
static AUDIO_GENERATION: AtomicU32 = AtomicU32::new(1);
static BGM_GENERATION: AtomicU32 = AtomicU32::new(1);

pub fn set_audio_enabled(enabled: bool) {
    AUDIO_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn is_audio_enabled() -> bool {
    AUDIO_ENABLED.load(Ordering::Relaxed)
}

pub fn set_audio_volume(volume: u8) {
    AUDIO_VOLUME.store(volume.min(100), Ordering::Relaxed);
}

pub fn get_audio_volume() -> u8 {
    AUDIO_VOLUME.load(Ordering::Relaxed)
}

/// Number of non-retiring voices currently queued for the output thread.
///
/// Reported from the Vita audio thread so a silent device log can distinguish
/// "nothing was ever queued" from "queued but the port rejected the buffer".
pub fn active_voice_count() -> usize {
    VOICES
        .lock()
        .map(|guard| guard.iter().filter(|v| !v.fading_out).count())
        .unwrap_or(0)
}

// IMA-ADPCM step and index tables (reference: FlyMRP ima-wav.ts)
const IMA_STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];
const IMA_INDICES: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

const MS_ADPCM_ADAPT: [i32; 16] = [
    230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230,
];
const MS_ADPCM_DEFAULT_COEFFS: [(i32, i32); 7] = [
    (256, 0),
    (512, -256),
    (0, 0),
    (192, 64),
    (240, 0),
    (460, -208),
    (392, -232),
];

/// De-click fade-out length (`256` frames = `5.33 ms` at `48 kHz`) applied whenever an
/// audible voice is stopped or replaced mid-waveform so speakers never suffer a step pop.
const DECLICK_FADE_FRAMES: u16 = 256;
#[allow(dead_code)]
const MAX_FADING_VOICES: usize = 4;

/// Active audio voice in the mixer (`OUTPUT_SAMPLE_RATE` mono or stereo i16).
struct ActiveVoice {
    #[allow(dead_code)]
    is_bgm: bool,
    /// Test chimes bypass the global mute gate so Settings "试听" always verifies hardware speakers.
    ignore_mute: bool,
    /// `1` = mono `48 kHz` (`L = R`), `2` = stereo interleaved `48 kHz` (`L, R, L, R...`).
    channels: u8,
    samples: Arc<Vec<i16>>,
    cursor: usize,
    looped: bool,
    volume: u8,
    fading_out: bool,
    fade_out_left: u16,
    fade_out_total: u16,
}

impl ActiveVoice {
    fn new_stereo(
        is_bgm: bool,
        ignore_mute: bool,
        samples: Arc<Vec<i16>>,
        looped: bool,
        volume: u8,
    ) -> Self {
        Self {
            is_bgm,
            ignore_mute,
            channels: 2,
            samples,
            cursor: 0,
            looped,
            volume,
            fading_out: false,
            fade_out_left: 0,
            fade_out_total: 0,
        }
    }

    #[cfg(any(feature = "skymrp", test))]
    fn new_with_channels(
        is_bgm: bool,
        channels: u8,
        samples: Arc<Vec<i16>>,
        looped: bool,
        volume: u8,
    ) -> Self {
        Self {
            is_bgm,
            ignore_mute: false,
            channels: channels.clamp(1, 2),
            samples,
            cursor: 0,
            looped,
            volume,
            fading_out: false,
            fade_out_left: 0,
            fade_out_total: 0,
        }
    }

    /// Converts an already-audible voice into a short fade-out tail instead of cutting
    /// instantaneously to zero. Voices that have not emitted any samples yet (`cursor == 0`)
    /// or are silent return `false` so callers retire them immediately with zero overhead.
    #[allow(dead_code)]
    fn begin_fade_out(&mut self) -> bool {
        if self.cursor == 0 || self.volume == 0 || self.samples.is_empty() {
            return false;
        }
        self.is_bgm = false;
        if !self.fading_out {
            self.fading_out = true;
            self.fade_out_left = DECLICK_FADE_FRAMES;
            self.fade_out_total = DECLICK_FADE_FRAMES;
        }
        self.fade_out_left > 0
    }
}

#[allow(dead_code)]
fn cap_fading_voices(guard: &mut Vec<ActiveVoice>, retired: &mut Vec<ActiveVoice>) {
    while guard.iter().filter(|v| v.fading_out).count() > MAX_FADING_VOICES {
        if let Some((drop_idx, _)) = guard
            .iter()
            .enumerate()
            .filter(|(_, v)| v.fading_out)
            .min_by_key(|(_, v)| v.fade_out_left)
        {
            retired.push(guard.swap_remove(drop_idx));
        } else {
            break;
        }
    }
}

static VOICES: Mutex<Vec<ActiveVoice>> = Mutex::new(Vec::new());

// Pre-baked 256-point Q15 harmonic wavetable (0.85 * sin(t) + 0.15 * sin(2t), 512 B, L1-resident)
// and 128-note MIDI pitch -> 32-bit phase-increment table for zero-float MIDI synthesis on Cortex-A9.
static WAVE_TABLE_Q15: OnceLock<[i16; 256]> = OnceLock::new();
static MIDI_PHASE_STEPS: OnceLock<[u32; 128]> = OnceLock::new();

#[inline(always)]
fn wave_table_q15() -> &'static [i16; 256] {
    WAVE_TABLE_Q15.get_or_init(|| {
        let mut t = [0i16; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let angle = (i as f64 / 256.0) * 2.0 * std::f64::consts::PI;
            let wave = angle.sin() * 0.85 + (angle * 2.0).sin() * 0.15;
            *slot = (wave * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
        }
        t
    })
}

#[inline(always)]
fn midi_phase_steps() -> &'static [u32; 128] {
    MIDI_PHASE_STEPS.get_or_init(|| {
        let synth_rate = MIDI_SYNTH_SAMPLE_RATE as f64;
        let mut steps = [0u32; 128];
        for (pitch, slot) in steps.iter_mut().enumerate() {
            let freq = 440.0f64 * 2.0f64.powf((pitch as f64 - 69.0) / 12.0);
            *slot = ((freq / synth_rate).fract() * 4_294_967_296.0) as u32;
        }
        steps
    })
}

#[allow(dead_code)]
const MAX_ACTIVE_VOICES: usize = 16;

/// Pure-integer C1-smooth rational soft limiter (zero float / zero `exp()` on Cortex-A9).
/// Bit-exact linear within [-28672, 28672] with unit derivative at the knee, smoothly
/// compressing multi-voice peaks toward [-32767, 32767] without hard brickwall corners.
#[inline(always)]
fn soft_clamp(x: i32) -> i16 {
    if (-28672..=28672).contains(&x) {
        return x as i16;
    }
    let sign = if x < 0 { -1 } else { 1 };
    let d = (x.unsigned_abs() - 28672) as u64;
    let compressed = 28672 + ((4096 * d) / (d + 4096)).min(4095) as i32;
    (sign * compressed) as i16
}

/// Mixes currently active sounds into the provided stereo buffer (1024 frames = 2048 i16s).
/// Uses a fixed stack accumulator (zero heap allocation per audio callback), native mono/stereo
/// voice mixing, smooth per-voice de-click fade-out, and Q15 multiply-shift volume scaling.
pub fn render_audio_block(output: &mut [i16]) {
    output.fill(0);

    let enabled = is_audio_enabled();
    let master_volume = get_audio_volume() as i32;

    let mut retired: Vec<ActiveVoice> = Vec::new();
    let mut guard = match VOICES.lock() {
        Ok(g) => g,
        Err(_) => return,
    };

    if guard.is_empty() {
        return;
    }

    // Vita's hardware audio callback is 1024 stereo frames = 2048 samples.
    const CHUNK_SAMPLES: usize = 2048;
    let mut accum = [0i32; CHUNK_SAMPLES];

    for chunk in output.chunks_mut(CHUNK_SAMPLES) {
        let frames_needed = chunk.len() / 2;
        if frames_needed == 0 {
            break;
        }
        let acc = &mut accum[..frames_needed * 2];
        acc.fill(0);

        let mut idx = 0;
        while idx < guard.len() {
            let keep = {
                let voice = &mut guard[idx];
                let ch = (voice.channels as usize).clamp(1, 2);
                if !voice.ignore_mute && (!enabled || master_volume == 0) {
                    if voice.fading_out {
                        false
                    } else if voice.looped {
                        true
                    } else {
                        voice.cursor = voice.cursor.saturating_add(frames_needed * ch);
                        voice.samples.len().saturating_sub(voice.cursor) >= ch
                    }
                } else {
                    let effective_master = if voice.ignore_mute {
                        master_volume.max(70)
                    } else {
                        master_volume
                    };
                    // Compute Q15 gain once per voice per block: avoids __aeabi_idiv inside steady-state loop.
                    let gain_q15 = ((voice.volume as i32 * effective_master * 32768 + 5000) / 10000).clamp(0, 32768);
                    let mut mixed_frames = 0;
                    let mut alive = true;

                    while mixed_frames < frames_needed {
                        if voice.fading_out && voice.fade_out_left == 0 {
                            alive = false;
                            break;
                        }
                        let samples_left = voice.samples.len().saturating_sub(voice.cursor);
                        if samples_left < ch {
                            if voice.looped && voice.samples.len() >= ch {
                                voice.cursor = 0;
                                continue;
                            } else {
                                alive = false; // Done playing, remove voice
                                break;
                            }
                        }

                        let avail_frames = samples_left / ch;
                        let mut frames_to_copy = avail_frames.min(frames_needed - mixed_frames);
                        if voice.fading_out {
                            frames_to_copy = frames_to_copy.min(voice.fade_out_left as usize);
                        }

                        let src = &voice.samples[voice.cursor..voice.cursor + frames_to_copy * ch];
                        let dst = &mut acc[mixed_frames * 2..(mixed_frames + frames_to_copy) * 2];

                        if !voice.fading_out {
                            if ch == 2 {
                                if gain_q15 == 32768 {
                                    for (d, &s) in dst.iter_mut().zip(src.iter()) {
                                        *d += s as i32;
                                    }
                                } else if gain_q15 > 0 {
                                    for (d, &s) in dst.iter_mut().zip(src.iter()) {
                                        *d += (s as i32 * gain_q15) >> 15;
                                    }
                                }
                            } else if gain_q15 == 32768 {
                                for (f, &s) in src.iter().enumerate() {
                                    let v = s as i32;
                                    dst[f * 2] += v;
                                    dst[f * 2 + 1] += v;
                                }
                            } else if gain_q15 > 0 {
                                for (f, &s) in src.iter().enumerate() {
                                    let v = (s as i32 * gain_q15) >> 15;
                                    dst[f * 2] += v;
                                    dst[f * 2 + 1] += v;
                                }
                            }
                        } else {
                            let denom = i32::from(voice.fade_out_total.max(1));
                            if ch == 2 {
                                for f in 0..frames_to_copy {
                                    let fg = (gain_q15 * i32::from(voice.fade_out_left)) / denom;
                                    voice.fade_out_left = voice.fade_out_left.saturating_sub(1);
                                    dst[f * 2] += (src[f * 2] as i32 * fg) >> 15;
                                    dst[f * 2 + 1] += (src[f * 2 + 1] as i32 * fg) >> 15;
                                }
                            } else {
                                for (f, &s) in src.iter().enumerate() {
                                    let fg = (gain_q15 * i32::from(voice.fade_out_left)) / denom;
                                    voice.fade_out_left = voice.fade_out_left.saturating_sub(1);
                                    let v = (s as i32 * fg) >> 15;
                                    dst[f * 2] += v;
                                    dst[f * 2 + 1] += v;
                                }
                            }
                            if voice.fade_out_left == 0 {
                                voice.cursor += frames_to_copy * ch;
                                alive = false;
                                break;
                            }
                        }

                        voice.cursor += frames_to_copy * ch;
                        mixed_frames += frames_to_copy;
                    }

                    alive
                }
            };
            if keep {
                idx += 1;
            } else {
                // Defer Arc<Vec<i16>> drop until after releasing VOICES to avoid
                // taking newlib's global _malloc_lock while holding the mixer mutex.
                retired.push(guard.swap_remove(idx));
            }
        }

        for (out_s, &sum) in chunk.iter_mut().zip(acc.iter()) {
            *out_s = soft_clamp(sum);
        }
    }
    drop(guard);
    drop(retired);
}

/// Stops all active audio voices and cancels any pending/in-flight async decodes.
pub fn stop_all() {
    AUDIO_GENERATION.fetch_add(1, Ordering::AcqRel);
    BGM_GENERATION.fetch_add(1, Ordering::AcqRel);
    #[cfg(feature = "skymrp")]
    let mut retired_jobs: Vec<DecodeJob> = Vec::new();
    #[cfg(feature = "skymrp")]
    if let Some(q) = DECODE_QUEUE.get() {
        if let Ok(mut pending) = q.0.lock() {
            retired_jobs.extend(pending.drain(..));
        }
    }
    let retired_voices: Vec<ActiveVoice> = if let Ok(mut guard) = VOICES.lock() {
        std::mem::take(&mut *guard)
    } else {
        Vec::new()
    };
    #[cfg(feature = "skymrp")]
    drop(retired_jobs);
    drop(retired_voices);
}

/// Generate a test chime arpeggio (C5 - E5 - G5 - C6) for audio verification.
pub fn play_test_chime() {
    crate::diagnostics::record(&format!(
        "audio::play_test_chime enabled={} volume={} voices_before={}",
        is_audio_enabled(),
        get_audio_volume(),
        active_voice_count()
    ));
    let sample_rate = OUTPUT_SAMPLE_RATE as usize;
    let notes = [523.25f32, 659.25f32, 783.99f32, 1046.50f32]; // C5, E5, G5, C6
    let note_duration = (sample_rate as f32 * 0.12) as usize; // ~120ms per note
    let total_samples = note_duration * notes.len() + (sample_rate as f32 * 0.2) as usize; // with tail

    let mut samples = vec![0i16; total_samples * 2];

    for (i, &freq) in notes.iter().enumerate() {
        let start_sample = i * note_duration;
        let tone_len = (sample_rate as f32 * 0.25) as usize; // 250ms with release

        for s in 0..tone_len {
            let out_idx = (start_sample + s) * 2;
            if out_idx + 1 >= samples.len() { break; }

            let t = s as f32 / sample_rate as f32;
            let wave = (2.0 * std::f32::consts::PI * freq * t).sin() * 0.85
                + (4.0 * std::f32::consts::PI * freq * t).sin() * 0.15;
            let env = (1.0 - (s as f32 / tone_len as f32)).powf(1.4);
            let val = (wave * 15000.0 * env) as i32;

            let prev_l = samples[out_idx] as i32;
            let prev_r = samples[out_idx + 1] as i32;
            samples[out_idx] = soft_clamp(prev_l + val);
            samples[out_idx + 1] = soft_clamp(prev_r + val);
        }
    }

    if let Ok(mut guard) = VOICES.lock() {
        // Replace any in-flight previous test chime so repeated taps stay crisp and bounded.
        guard.retain(|v| !v.ignore_mute);
        guard.push(ActiveVoice::new_stereo(false, true, Arc::new(samples), false, 100));
    }
}

/// Resample source samples to `OUTPUT_SAMPLE_RATE` (48000 Hz) Stereo using integer 48.16 fixed-point stepping.
pub fn resample_to_output_stereo(
    src_samples: &[i16],
    src_rate: u32,
    src_channels: u32,
) -> Vec<i16> {
    if src_samples.is_empty() || src_rate < 4000 || src_rate > 96000 {
        return Vec::new();
    }

    let frames_in = match src_channels {
        1 => src_samples.len(),
        2 => src_samples.len() / 2,
        _ => return Vec::new(),
    };
    if frames_in == 0 {
        return Vec::new();
    }

    // Cap output to 90 seconds of 48000Hz stereo (~17.3 MiB) to stay safely inside Vita's heap.
    const OUT_RATE: u64 = OUTPUT_SAMPLE_RATE as u64;
    const MAX_FRAMES_OUT: usize = (OUTPUT_SAMPLE_RATE as usize) * 90;
    let frames_out = (((frames_in as u64) * OUT_RATE + (src_rate as u64 / 2)) / src_rate as u64) as usize;
    if frames_out == 0 || frames_out > MAX_FRAMES_OUT {
        return Vec::new();
    }

    if src_rate == OUTPUT_SAMPLE_RATE {
        if src_channels == 2 {
            return src_samples[..frames_in * 2].to_vec();
        }
        let mut out = Vec::with_capacity(frames_in * 2);
        for &s in src_samples {
            out.push(s);
            out.push(s);
        }
        return out;
    }

    let step_fp: u64 = ((src_rate as u64) << 16) / OUT_RATE;
    let mut pos_fp: u64 = 0;
    let mut out = Vec::with_capacity(frames_out * 2);
    let last_frame = frames_in - 1;

    if src_channels == 1 {
        for _ in 0..frames_out {
            let idx = ((pos_fp >> 16) as usize).min(last_frame);
            let next = (idx + 1).min(last_frame);
            // Full-scale i16 endpoints can differ by 65535; multiplying by
            // a 16-bit fraction needs more than signed i32, even though the
            // interpolated sample itself always remains in the i16 range.
            let frac = (pos_fp & 0xffff) as i64;
            let s0 = i64::from(src_samples[idx]);
            let s1 = i64::from(src_samples[next]);
            let s = (s0 + (((s1 - s0) * frac) >> 16)) as i16;
            out.push(s);
            out.push(s);
            pos_fp += step_fp;
        }
    } else {
        for _ in 0..frames_out {
            let idx = ((pos_fp >> 16) as usize).min(last_frame);
            let next = (idx + 1).min(last_frame);
            let frac = (pos_fp & 0xffff) as i64;
            let l0 = i64::from(src_samples[idx * 2]);
            let r0 = i64::from(src_samples[idx * 2 + 1]);
            let l1 = i64::from(src_samples[next * 2]);
            let r1 = i64::from(src_samples[next * 2 + 1]);
            let l = (l0 + (((l1 - l0) * frac) >> 16)) as i16;
            let r = (r0 + (((r1 - r0) * frac) >> 16)) as i16;
            out.push(l);
            out.push(r);
            pos_fp += step_fp;
        }
    }

    out
}

#[inline(always)]
fn decode_ima_nibble(nibble: u8, predictor: &mut i32, index: &mut i32) -> i16 {
    let step = IMA_STEPS[*index as usize];
    let delta = ((2 * (nibble as i32 & 7) + 1) * step) >> 3;
    if (nibble & 8) != 0 {
        *predictor -= delta;
    } else {
        *predictor += delta;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *index = (*index + IMA_INDICES[(nibble & 7) as usize]).clamp(0, 88);
    *predictor as i16
}

fn decode_ima_adpcm(raw_data: &[u8], channels: u16, block_align: usize) -> Vec<i16> {
    let mut samples = Vec::new();
    let ch = if channels == 2 { 2usize } else { 1usize };
    let header_bytes = ch * 4;
    if raw_data.len() < header_bytes {
        return samples;
    }
    let effective_block = if block_align >= header_bytes {
        block_align
    } else {
        raw_data.len()
    };
    samples.reserve(raw_data.len() * 2);

    let mut pos = 0usize;
    while pos + header_bytes <= raw_data.len() {
        let block_end = (pos + effective_block).min(raw_data.len());
        let block = &raw_data[pos..block_end];
        pos = block_end;

        if ch == 1 {
            let mut predictor = i16::from_le_bytes([block[0], block[1]]) as i32;
            let mut index = (block[2] as i32).clamp(0, 88);
            samples.push(predictor as i16);
            for &byte in &block[4..] {
                samples.push(decode_ima_nibble(byte & 0x0F, &mut predictor, &mut index));
                samples.push(decode_ima_nibble((byte >> 4) & 0x0F, &mut predictor, &mut index));
            }
        } else {
            // Stereo WAV IMA-ADPCM: 4-byte L header, 4-byte R header, then
            // alternating 4-byte (8-nibble) L word and 4-byte (8-nibble) R word.
            let mut pred_l = i16::from_le_bytes([block[0], block[1]]) as i32;
            let mut idx_l = (block[2] as i32).clamp(0, 88);
            let mut pred_r = i16::from_le_bytes([block[4], block[5]]) as i32;
            let mut idx_r = (block[6] as i32).clamp(0, 88);
            samples.push(pred_l as i16);
            samples.push(pred_r as i16);

            let mut bp = 8usize;
            while bp + 8 <= block.len() {
                let mut left = [0i16; 8];
                let mut right = [0i16; 8];
                for i in 0..4 {
                    let b = block[bp + i];
                    left[i * 2] = decode_ima_nibble(b & 0x0F, &mut pred_l, &mut idx_l);
                    left[i * 2 + 1] = decode_ima_nibble((b >> 4) & 0x0F, &mut pred_l, &mut idx_l);
                }
                for i in 0..4 {
                    let b = block[bp + 4 + i];
                    right[i * 2] = decode_ima_nibble(b & 0x0F, &mut pred_r, &mut idx_r);
                    right[i * 2 + 1] = decode_ima_nibble((b >> 4) & 0x0F, &mut pred_r, &mut idx_r);
                }
                for i in 0..8 {
                    samples.push(left[i]);
                    samples.push(right[i]);
                }
                bp += 8;
            }
        }
    }

    samples
}

#[inline(always)]
fn decode_ulaw(u_val: u8) -> i16 {
    let u = !u_val;
    let sign = u & 0x80;
    let exponent = (u >> 4) & 0x07;
    let mantissa = (u & 0x0f) as i32;
    let t = (((mantissa << 3) + 0x84) << exponent) - 0x84;
    (if sign != 0 { -t } else { t }).clamp(-32768, 32767) as i16
}

#[inline(always)]
fn decode_alaw(a_val: u8) -> i16 {
    let a = a_val ^ 0x55;
    let sign = a & 0x80;
    let exponent = (a >> 4) & 0x07;
    let mantissa = (a & 0x0f) as i32;
    let t = if exponent == 0 {
        (mantissa << 4) + 8
    } else {
        ((mantissa << 4) + 0x108) << (exponent - 1)
    };
    (if sign != 0 { t } else { -t }).clamp(-32768, 32767) as i16
}

#[inline(always)]
fn decode_ms_adpcm_nibble(
    nibble: u8,
    coeff1: i32,
    coeff2: i32,
    delta: &mut i32,
    samp1: &mut i32,
    samp2: &mut i32,
) -> i16 {
    let snib = if nibble >= 8 {
        (nibble as i32) - 16
    } else {
        nibble as i32
    };
    let pred = (((*samp1 * coeff1 + *samp2 * coeff2) >> 8) + snib * *delta).clamp(-32768, 32767);
    *samp2 = *samp1;
    *samp1 = pred;
    *delta = ((MS_ADPCM_ADAPT[(nibble & 0x0f) as usize] * *delta) >> 8).max(16);
    pred as i16
}

fn decode_ms_adpcm(
    raw_data: &[u8],
    channels: u16,
    block_align: usize,
    coeffs: &[(i32, i32)],
) -> Vec<i16> {
    let mut samples = Vec::new();
    let ch = if channels == 2 { 2usize } else { 1usize };
    let header_bytes = ch * 7;
    if raw_data.len() < header_bytes || coeffs.is_empty() {
        return samples;
    }
    let effective_block = if block_align >= header_bytes {
        block_align
    } else {
        raw_data.len()
    };
    samples.reserve(raw_data.len() * 2);

    let mut pos = 0usize;
    while pos + header_bytes <= raw_data.len() {
        let block_end = (pos + effective_block).min(raw_data.len());
        let block = &raw_data[pos..block_end];
        pos = block_end;

        if ch == 1 {
            let pred_idx = (block[0] as usize).min(coeffs.len() - 1);
            let (c1, c2) = coeffs[pred_idx];
            let mut delta = (i16::from_le_bytes([block[1], block[2]]) as i32).max(16);
            let mut samp1 = i16::from_le_bytes([block[3], block[4]]) as i32;
            let mut samp2 = i16::from_le_bytes([block[5], block[6]]) as i32;
            samples.push(samp2 as i16);
            samples.push(samp1 as i16);
            for &b in &block[7..] {
                samples.push(decode_ms_adpcm_nibble(
                    (b >> 4) & 0x0f,
                    c1,
                    c2,
                    &mut delta,
                    &mut samp1,
                    &mut samp2,
                ));
                samples.push(decode_ms_adpcm_nibble(
                    b & 0x0f,
                    c1,
                    c2,
                    &mut delta,
                    &mut samp1,
                    &mut samp2,
                ));
            }
        } else {
            let pred_l = (block[0] as usize).min(coeffs.len() - 1);
            let pred_r = (block[1] as usize).min(coeffs.len() - 1);
            let (c1_l, c2_l) = coeffs[pred_l];
            let (c1_r, c2_r) = coeffs[pred_r];
            let mut delta_l = (i16::from_le_bytes([block[2], block[3]]) as i32).max(16);
            let mut delta_r = (i16::from_le_bytes([block[4], block[5]]) as i32).max(16);
            let mut s1_l = i16::from_le_bytes([block[6], block[7]]) as i32;
            let mut s1_r = i16::from_le_bytes([block[8], block[9]]) as i32;
            let mut s2_l = i16::from_le_bytes([block[10], block[11]]) as i32;
            let mut s2_r = i16::from_le_bytes([block[12], block[13]]) as i32;
            samples.push(s2_l as i16);
            samples.push(s2_r as i16);
            samples.push(s1_l as i16);
            samples.push(s1_r as i16);
            for &b in &block[14..] {
                samples.push(decode_ms_adpcm_nibble(
                    (b >> 4) & 0x0f,
                    c1_l,
                    c2_l,
                    &mut delta_l,
                    &mut s1_l,
                    &mut s2_l,
                ));
                samples.push(decode_ms_adpcm_nibble(
                    b & 0x0f,
                    c1_r,
                    c2_r,
                    &mut delta_r,
                    &mut s1_r,
                    &mut s2_r,
                ));
            }
        }
    }

    samples
}

fn looks_like_mpeg_audio_frame(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes[0] != 0xff || (bytes[1] & 0xe0) != 0xe0 {
        return false;
    }
    let version_bits = (bytes[1] >> 3) & 0x03;
    let layer_bits = (bytes[1] >> 1) & 0x03;
    let bitrate_idx = (bytes[2] >> 4) & 0x0f;
    let sr_idx = (bytes[2] >> 2) & 0x03;
    version_bits != 0x01
        && matches!(layer_bits, 0x01 | 0x02)
        && (1..=14).contains(&bitrate_idx)
        && sr_idx != 0x03
}

/// Guards raw 16-bit PCM fallback from reinterpreting compressed audio bitstreams
/// or binary resource containers as full-scale white-noise static.
fn looks_like_non_pcm_container(bytes: &[u8]) -> bool {
    bytes.starts_with(b"MThd")
        || bytes.starts_with(b"RIFF")
        || bytes.starts_with(b"#!AMR")
        || bytes.starts_with(b"ID3")
        || bytes.starts_with(b"MMMD")
        || bytes.starts_with(b"OggS")
        || bytes.starts_with(b"fLaC")
        || bytes.starts_with(b"MRPG")
        || bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(&[0x1f, 0x8b])
        || bytes.starts_with(b"v1.0")
        || looks_like_mpeg_audio_frame(bytes)
}

fn maybe_gunzip_audio(bytes: &[u8]) -> Option<Vec<u8>> {
    const MAX_GUNZIP_BYTES: u64 = 2 * 1024 * 1024;
    if bytes.len() < 10 || bytes[0] != 0x1f || bytes[1] != 0x8b {
        return None;
    }
    use std::io::Read;
    let mut decoder = flate2::read::GzDecoder::new(bytes).take(MAX_GUNZIP_BYTES + 1);
    let mut out = Vec::new();
    if decoder.read_to_end(&mut out).is_ok()
        && !out.is_empty()
        && (out.len() as u64) <= MAX_GUNZIP_BYTES
    {
        Some(out)
    } else {
        None
    }
}

/// Applies a 2.5 ms (`120`-frame) linear micro-fade at non-zero start/end edges of
/// decoded WAV/PCM buffers (`>= 512` frames) so DC-offset 8-bit SFX and looped clips
/// never click at onset, completion, or loop wrap.
fn apply_stereo_edge_microfade(samples: &mut [i16]) {
    const MIN_FRAMES_FOR_EDGE_FADE: usize = 512;
    const EDGE_FADE_FRAMES: usize = 120;
    let frames = samples.len() / 2;
    if frames < MIN_FRAMES_FOR_EDGE_FADE {
        return;
    }
    let fade = EDGE_FADE_FRAMES.min(frames / 4);
    if fade == 0 {
        return;
    }
    if samples[0] != 0 || samples[1] != 0 {
        let denom = fade as i32;
        for i in 0..fade {
            let num = i as i32;
            samples[i * 2] = ((samples[i * 2] as i32 * num) / denom) as i16;
            samples[i * 2 + 1] = ((samples[i * 2 + 1] as i32 * num) / denom) as i16;
        }
    }
    let last_base = (frames - 1) * 2;
    if samples[last_base] != 0 || samples[last_base + 1] != 0 {
        let denom = fade as i32;
        for i in 0..fade {
            let f = frames - 1 - i;
            let num = i as i32;
            samples[f * 2] = ((samples[f * 2] as i32 * num) / denom) as i16;
            samples[f * 2 + 1] = ((samples[f * 2 + 1] as i32 * num) / denom) as i16;
        }
    }
}

/// Decodes standard RIFF WAV (Linear PCM 8/16/24/32-bit, MS-ADPCM, G.711 A-law/u-law,
/// or IMA-ADPCM) into `OUTPUT_SAMPLE_RATE` (48000 Hz) stereo.
fn decode_wav(bytes: &[u8]) -> Option<Vec<i16>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }

    let mut pos: usize = 12;
    let mut fmt_format = 1u16;
    let mut channels = 1u16;
    let mut sample_rate = 22050u32;
    let mut block_align = 0usize;
    let mut bits_per_sample = 16u16;
    let mut ms_coeffs: Vec<(i32, i32)> = MS_ADPCM_DEFAULT_COEFFS.to_vec();
    let mut data_start = 0;
    let mut data_len = 0;

    while let Some(next_pos) = pos.checked_add(8) {
        if next_pos > bytes.len() {
            break;
        }
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos = next_pos;

        if chunk_id == b"fmt " && chunk_size >= 14 && pos.saturating_add(chunk_size) <= bytes.len() {
            fmt_format = u16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
            channels = u16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap());
            sample_rate = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
            block_align = u16::from_le_bytes(bytes[pos + 12..pos + 14].try_into().unwrap()) as usize;
            if chunk_size >= 16 {
                bits_per_sample = u16::from_le_bytes(bytes[pos + 14..pos + 16].try_into().unwrap());
            }
            if fmt_format == 2 && chunk_size >= 22 {
                let num_coefs = u16::from_le_bytes(bytes[pos + 20..pos + 22].try_into().unwrap()) as usize;
                let coef_bytes_end = 22usize.saturating_add(num_coefs.saturating_mul(4));
                if num_coefs > 0 && num_coefs <= 32 && coef_bytes_end <= chunk_size {
                    ms_coeffs.clear();
                    for c in 0..num_coefs {
                        let base = pos + 22 + c * 4;
                        let c1 = i16::from_le_bytes([bytes[base], bytes[base + 1]]) as i32;
                        let c2 = i16::from_le_bytes([bytes[base + 2], bytes[base + 3]]) as i32;
                        ms_coeffs.push((c1, c2));
                    }
                }
            }
        } else if chunk_id == b"data" {
            data_start = pos;
            data_len = chunk_size.min(bytes.len().saturating_sub(pos));
        }
        let step = chunk_size.saturating_add(chunk_size & 1);
        match pos.checked_add(step) {
            Some(new_pos) if new_pos > pos => pos = new_pos,
            _ => break,
        }
    }

    if !matches!(channels, 1 | 2) || data_start == 0 || data_len == 0 {
        return None;
    }

    let raw_data = &bytes[data_start..data_start + data_len];
    let ch = channels as usize;
    let decoded_samples: Vec<i16> = match fmt_format {
        1 => {
            // Linear PCM (frame-aligned so stereo channels never swap on truncated tails)
            let mut samples = Vec::new();
            match bits_per_sample {
                8 => {
                    let aligned_len = raw_data.len() - (raw_data.len() % ch);
                    samples.reserve(aligned_len);
                    for &b in &raw_data[..aligned_len] {
                        samples.push(((b as i16) - 128) * 256);
                    }
                }
                16 => {
                    let frame_bytes = 2 * ch;
                    let aligned_len = raw_data.len() - (raw_data.len() % frame_bytes);
                    samples.reserve(aligned_len / 2);
                    for chunk in raw_data[..aligned_len].chunks_exact(2) {
                        samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
                    }
                }
                24 => {
                    let frame_bytes = 3 * ch;
                    let aligned_len = raw_data.len() - (raw_data.len() % frame_bytes);
                    samples.reserve(aligned_len / 3);
                    for chunk in raw_data[..aligned_len].chunks_exact(3) {
                        samples.push(i16::from_le_bytes([chunk[1], chunk[2]]));
                    }
                }
                32 => {
                    let frame_bytes = 4 * ch;
                    let aligned_len = raw_data.len() - (raw_data.len() % frame_bytes);
                    samples.reserve(aligned_len / 4);
                    for chunk in raw_data[..aligned_len].chunks_exact(4) {
                        samples.push(i16::from_le_bytes([chunk[2], chunk[3]]));
                    }
                }
                _ => return None,
            }
            samples
        }
        2 => decode_ms_adpcm(raw_data, channels, block_align, &ms_coeffs),
        6 => {
            let aligned_len = raw_data.len() - (raw_data.len() % ch);
            raw_data[..aligned_len].iter().map(|&b| decode_alaw(b)).collect()
        }
        7 => {
            let aligned_len = raw_data.len() - (raw_data.len() % ch);
            raw_data[..aligned_len].iter().map(|&b| decode_ulaw(b)).collect()
        }
        17 => decode_ima_adpcm(raw_data, channels, block_align),
        _ => return None,
    };

    if decoded_samples.is_empty() {
        return None;
    }
    let mut out = resample_to_output_stereo(&decoded_samples, sample_rate, channels as u32);
    if out.is_empty() {
        return None;
    }
    apply_stereo_edge_microfade(&mut out);
    Some(out)
}

fn decode_raw_pcm(bytes: &[u8]) -> Option<Vec<i16>> {
    if bytes.len() < 2 || bytes.len() % 2 != 0 || looks_like_non_pcm_container(bytes) {
        return None;
    }
    let mut samples = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
    }
    let mut out = resample_to_output_stereo(&samples, 16000, 1);
    if out.is_empty() {
        return None;
    }
    apply_stereo_edge_microfade(&mut out);
    Some(out)
}

/// Decodes standard RIFF WAV (linear PCM, MS/IMA ADPCM, G.711 A-law/u-law) or guarded raw PCM
/// bytes into `OUTPUT_SAMPLE_RATE` (48000 Hz) stereo.
pub fn decode_wav_or_pcm(bytes: &[u8]) -> Option<Vec<i16>> {
    let unzipped;
    let data = if let Some(u) = maybe_gunzip_audio(bytes) {
        unzipped = u;
        unzipped.as_slice()
    } else {
        bytes
    };
    if data.len() < 12 {
        return None;
    }
    if &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        return decode_wav(data);
    }
    decode_raw_pcm(data)
}

/// Internal MIDI synthesis sample rate (24 kHz = half of 48 kHz hardware output).
/// Synthesizing at 24 kHz and linear-upsampling 2x cuts cold MIDI CPU cost roughly
/// in half on Cortex-A9 while preserving exact 48 kHz pitch and duration.
const MIDI_SYNTH_SAMPLE_RATE: u32 = OUTPUT_SAMPLE_RATE / 2;
/// Full-track MIDI synthesis horizon (90s = 2,160,000 synth samples = ~8.2 MiB mono 48 kHz PCM),
/// allowing 30-75s MRP background tracks to play completely without mid-song cutoff.
const MAX_MIDI_SECS: usize = 90;
const MAX_MIDI_SAMPLES: usize = MAX_MIDI_SECS * MIDI_SYNTH_SAMPLE_RATE as usize;
const MIDI_CANCEL_CHECK_STRIDE: usize = 256;

#[cfg(any(feature = "skymrp", test))]
const MIDI_CACHE_MAX_ENTRIES: usize = 3;
#[cfg(any(feature = "skymrp", test))]
const MIDI_CACHE_MAX_BYTES: usize = 12 * 1024 * 1024; // 12 MiB hard cap for cached 48 kHz mono MIDI PCM (~131s)

/// Upsamples interleaved 24 kHz stereo PCM to 48 kHz stereo PCM (2x) using
/// overflow-free `i32` linear midpoint interpolation:
/// `(L0, R0) -> (L1, R1)` emits `(L0, R0)` then `((L0 + L1) / 2, (R0 + R1) / 2)`.
#[cfg(test)]
fn upsample_2x_stereo(src: &[i16]) -> Vec<i16> {
    let frames = src.len() / 2;
    if frames == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(frames * 4);
    for i in 0..frames - 1 {
        let base = i * 2;
        let l0 = src[base];
        let r0 = src[base + 1];
        let l1 = src[base + 2];
        let r1 = src[base + 3];
        out.push(l0);
        out.push(r0);
        out.push(((l0 as i32 + l1 as i32) / 2) as i16);
        out.push(((r0 as i32 + r1 as i32) / 2) as i16);
    }
    let last = (frames - 1) * 2;
    let l = src[last];
    let r = src[last + 1];
    out.push(l);
    out.push(r);
    out.push(l);
    out.push(r);
    out
}

/// Upsamples headroom-bounded 24 kHz mono `i32` mix samples 2x to 48 kHz mono `i16`.
fn upsample_2x_mono(src: &[i32]) -> Vec<i16> {
    let frames = src.len();
    if frames == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(frames * 2);
    let mut prev = src[0].clamp(-32767, 32767) as i16;
    for &raw_next in &src[1..] {
        let next = raw_next.clamp(-32767, 32767) as i16;
        let mid = ((prev as i32 + next as i32) / 2) as i16;
        out.push(prev);
        out.push(mid);
        prev = next;
    }
    out.push(prev);
    out.push(prev);
    out
}

#[cfg(any(feature = "skymrp", test))]
struct MidiCacheEntry {
    midi_bytes: Vec<u8>,
    pcm: Arc<Vec<i16>>,
    pcm_bytes: usize,
}

/// Bounded LRU cache of synthesized 48 kHz mono MIDI PCM buffers.
/// Owned exclusively by the decoder thread (zero lock contention on Core 0/1).
/// Stores exact original MIDI bytes (~2-10 KiB) as the key for zero hash-collision
/// risk and shares decoded PCM via `Arc` so cache hits avoid copying multi-MiB buffers.
#[cfg(any(feature = "skymrp", test))]
struct MidiPcmCache {
    /// Ordered from least-recently-used (front) to most-recently-used (back).
    entries: VecDeque<MidiCacheEntry>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

#[cfg(any(feature = "skymrp", test))]
impl MidiPcmCache {
    fn new() -> Self {
        Self::with_limits(MIDI_CACHE_MAX_ENTRIES, MIDI_CACHE_MAX_BYTES)
    }

    fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_entries),
            total_bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    fn get(&mut self, midi_bytes: &[u8]) -> Option<Arc<Vec<i16>>> {
        let idx = self
            .entries
            .iter()
            .position(|e| e.midi_bytes.len() == midi_bytes.len() && e.midi_bytes.as_slice() == midi_bytes)?;
        let entry = self.entries.remove(idx)?;
        let pcm = Arc::clone(&entry.pcm);
        self.entries.push_back(entry);
        Some(pcm)
    }

    fn insert(&mut self, midi_bytes: Vec<u8>, pcm: Arc<Vec<i16>>) {
        let pcm_bytes = pcm.len().saturating_mul(std::mem::size_of::<i16>());
        if self.max_entries == 0 || pcm_bytes > self.max_bytes {
            return;
        }
        if let Some(idx) = self
            .entries
            .iter()
            .position(|e| e.midi_bytes.len() == midi_bytes.len() && e.midi_bytes.as_slice() == midi_bytes.as_slice())
        {
            if let Some(old) = self.entries.remove(idx) {
                self.total_bytes = self.total_bytes.saturating_sub(old.pcm_bytes);
            }
        }
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(pcm_bytes) > self.max_bytes
        {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.pcm_bytes);
        }
        self.total_bytes += pcm_bytes;
        self.entries.push_back(MidiCacheEntry {
            midi_bytes,
            pcm,
            pcm_bytes,
        });
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

struct ParsedNote {
    start_sample: usize,
    end_sample: usize,
    pitch: u8,
    velocity: u8,
    is_drum: bool,
}

#[derive(Clone, Copy)]
struct TempoSegment {
    start_tick: u64,
    base_samples: f64,
    samples_per_tick: f64,
}

#[inline(always)]
fn read_midi_vlq(data: &[u8], pos: &mut usize, end: usize) -> u32 {
    let mut val: u32 = 0;
    let mut count = 0u8;
    while *pos < end && count < 4 {
        let b = data[*pos];
        *pos += 1;
        count += 1;
        val = (val << 7) | ((b & 0x7f) as u32);
        if (b & 0x80) == 0 {
            break;
        }
    }
    val
}

/// Pass 1 over all SMF `MTrk` chunks: collects `FF 51` Set Tempo events across every track
/// so SMF Format 1 accompaniment/drum tracks share Track 0's conductor tempo map, and
/// mid-song tempo changes integrate piecewise-monotonically instead of rescaling past ticks.
fn build_midi_tempo_map(data: &[u8], ticks_per_quarter: f64, synth_rate: f64) -> Vec<TempoSegment> {
    let mut events: Vec<(u64, u32)> = vec![(0, 500_000)];
    let mut pos = 8usize;
    while pos + 8 <= data.len() {
        if &data[pos..pos + 4] == b"MTrk" {
            let trk_len = u32::from_be_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            pos += 8;
            let trk_end = pos.saturating_add(trk_len).min(data.len());
            let mut trk_pos = pos;
            let mut running_status: u8 = 0;
            let mut current_ticks: u64 = 0;

            while trk_pos < trk_end {
                let delta = read_midi_vlq(data, &mut trk_pos, trk_end);
                current_ticks = current_ticks.saturating_add(u64::from(delta));
                if trk_pos >= trk_end {
                    break;
                }
                let next_byte = data[trk_pos];
                let status = if (next_byte & 0x80) != 0 {
                    trk_pos += 1;
                    if next_byte < 0xf0 {
                        running_status = next_byte;
                    }
                    next_byte
                } else {
                    running_status
                };

                if status == 0xff && trk_pos < trk_end {
                    let meta_type = data[trk_pos];
                    trk_pos += 1;
                    let meta_len = read_midi_vlq(data, &mut trk_pos, trk_end) as usize;
                    if meta_type == 0x51 && meta_len == 3 && trk_pos.saturating_add(3) <= trk_end {
                        let parsed = u32::from_be_bytes([
                            0,
                            data[trk_pos],
                            data[trk_pos + 1],
                            data[trk_pos + 2],
                        ]);
                        if parsed > 0 {
                            events.push((current_ticks, parsed));
                        }
                    }
                    trk_pos = trk_pos.saturating_add(meta_len).min(trk_end);
                } else if (0xc0..=0xdf).contains(&status) && trk_pos < trk_end {
                    trk_pos += 1;
                } else if ((0x80..=0xbf).contains(&status) || (0xe0..=0xef).contains(&status))
                    && trk_pos.saturating_add(1) < trk_end
                {
                    trk_pos += 2;
                } else if status == 0xf0 || status == 0xf7 {
                    let sysex_len = read_midi_vlq(data, &mut trk_pos, trk_end) as usize;
                    trk_pos = trk_pos.saturating_add(sysex_len).min(trk_end);
                } else {
                    trk_pos += 1;
                }
            }
            pos = trk_end;
        } else {
            pos += 1;
        }
    }

    events.sort_by_key(|&(tick, _)| tick);
    let mut dedup: Vec<(u64, u32)> = Vec::with_capacity(events.len());
    for (tick, tempo) in events {
        if let Some(last) = dedup.last_mut() {
            if last.0 == tick {
                last.1 = tempo;
                continue;
            }
        }
        dedup.push((tick, tempo));
    }

    let mut segments = Vec::with_capacity(dedup.len());
    let mut acc_samples = 0.0f64;
    for i in 0..dedup.len() {
        let (tick, tempo_micros) = dedup[i];
        if i > 0 {
            let prev: &TempoSegment = &segments[i - 1];
            acc_samples += ((tick - prev.start_tick) as f64) * prev.samples_per_tick;
        }
        let samples_per_tick =
            (tempo_micros as f64 / (ticks_per_quarter * 1_000_000.0)) * synth_rate;
        segments.push(TempoSegment {
            start_tick: tick,
            base_samples: acc_samples,
            samples_per_tick,
        });
    }
    segments
}

#[inline]
fn tick_to_sample(segments: &[TempoSegment], tick: u64) -> usize {
    let idx = segments
        .partition_point(|s| s.start_tick <= tick)
        .saturating_sub(1);
    let seg = &segments[idx];
    let raw = seg.base_samples + ((tick - seg.start_tick) as f64) * seg.samples_per_tick;
    if raw <= 0.0 {
        0
    } else if raw >= (usize::MAX / 2) as f64 {
        usize::MAX / 2
    } else {
        raw as usize
    }
}

#[inline]
fn drum_duration_samples(pitch: u8) -> usize {
    const SR: usize = MIDI_SYNTH_SAMPLE_RATE as usize;
    match pitch {
        35 | 36 => (SR * 80) / 1000,                             // Bass drum: 80 ms
        37 | 39 => (SR * 45) / 1000,                             // Side stick / clap: 45 ms
        38 | 40 => (SR * 72) / 1000,                             // Acoustic / electric snare: 72 ms
        42 | 44 => (SR * 32) / 1000,                             // Closed / pedal hi-hat: 32 ms
        41 | 43 | 45 | 47 | 48 | 50 => (SR * 95) / 1000,         // Toms: 95 ms
        46 | 49 | 51 | 52 | 55 | 57 | 59 => (SR * 115) / 1000,   // Open hat / cymbals: 115 ms
        _ => (SR * 48) / 1000,                                   // Other GM percussion: 48 ms
    }
}

/// Pure-integer General MIDI Channel 10 (`channel == 9`) percussion synthesis at 24 kHz.
/// Replaces the old 3-second pitched sine drone on drum tracks with short, musical
/// kick/tom pitch-sweeps and filtered noise snares/hi-hats.
fn synthesize_drum_hit(
    dst: &mut [i32],
    pitch: u8,
    velocity: u8,
    seed_offset: usize,
    table: &[i16; 256],
) {
    let len = drum_duration_samples(pitch).min(dst.len());
    if len == 0 || velocity == 0 {
        return;
    }
    let vel = i32::from(velocity);
    let attack = 24usize.min(len);
    let len_i64 = len as i64;
    let mut rng = (0x9E37_79B9u32
        .wrapping_add((u32::from(pitch) << 16) | u32::from(velocity))
        ^ (seed_offset as u32).wrapping_mul(0x85EB_CA6B))
        | 1;

    match pitch {
        // Kick drums: fast downward sine pitch sweep (150 Hz -> 48 Hz), quadratic decay.
        35 | 36 => {
            let max_amp = (vel * 2700) / 127;
            let step_hi = ((150u64 << 32) / u64::from(MIDI_SYNTH_SAMPLE_RATE)) as u32;
            let step_lo = ((48u64 << 32) / u64::from(MIDI_SYNTH_SAMPLE_RATE)) as u32;
            let mut phase = 0u32;
            for (s, slot) in dst[..len].iter_mut().enumerate() {
                let rem = (len - s) as i64;
                let env = (((max_amp as i64) * rem * rem) / (len_i64 * len_i64)) as i32;
                let env = if s < attack {
                    (env * (s as i32)) / (attack as i32)
                } else {
                    env
                };
                let step = step_lo
                    + (((u64::from(step_hi - step_lo)) * (rem as u64) * (rem as u64))
                        / ((len_i64 * len_i64) as u64)) as u32;
                let w = i32::from(table[(phase >> 24) as usize]);
                phase = phase.wrapping_add(step);
                *slot += (w * env) >> 15;
            }
        }
        // Toms: pitched downward sweep scaled by GM tom note.
        41 | 43 | 45 | 47 | 48 | 50 => {
            let base_hz = match pitch {
                41 => 75u64,
                43 => 92,
                45 => 110,
                47 => 130,
                48 => 148,
                _ => 168,
            };
            let max_amp = (vel * 2100) / 127;
            let step_hi = (((base_hz * 3 / 2) << 32) / u64::from(MIDI_SYNTH_SAMPLE_RATE)) as u32;
            let step_lo = ((base_hz << 32) / u64::from(MIDI_SYNTH_SAMPLE_RATE)) as u32;
            let mut phase = 0u32;
            for (s, slot) in dst[..len].iter_mut().enumerate() {
                let rem = (len - s) as i64;
                let env = (((max_amp as i64) * rem * rem) / (len_i64 * len_i64)) as i32;
                let env = if s < attack {
                    (env * (s as i32)) / (attack as i32)
                } else {
                    env
                };
                let step = step_lo
                    + (((u64::from(step_hi - step_lo)) * (rem as u64)) / (len_i64 as u64)) as u32;
                let w = i32::from(table[(phase >> 24) as usize]);
                phase = phase.wrapping_add(step);
                *slot += (w * env) >> 15;
            }
        }
        // Snare / rimshot / clap: body tone + band-passed xorshift noise.
        37..=40 => {
            let max_amp = (vel * 1850) / 127;
            let tone_step = ((185u64 << 32) / u64::from(MIDI_SYNTH_SAMPLE_RATE)) as u32;
            let mut phase = 0u32;
            let mut prev_noise = 0i32;
            for (s, slot) in dst[..len].iter_mut().enumerate() {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                let raw_n = ((rng >> 16) as i16) as i32;
                let hp_n = (raw_n - prev_noise) >> 1;
                prev_noise = raw_n;

                let rem = (len - s) as i64;
                let noise_env = (((max_amp as i64) * rem * rem) / (len_i64 * len_i64)) as i32;
                let tone_env = (noise_env * (rem as i32)) / (len as i32);
                let w = i32::from(table[(phase >> 24) as usize]);
                phase = phase.wrapping_add(tone_step);
                let mut sample = ((hp_n * noise_env) >> 15) + ((w * tone_env) >> 16);
                if s < attack {
                    sample = (sample * (s as i32)) / (attack as i32);
                }
                *slot += sample;
            }
        }
        // Hi-hats, cymbals, shakers, and remaining GM percussion: crisp high-passed noise.
        _ => {
            let max_amp = (vel * 1150) / 127;
            let mut prev_noise = 0i32;
            for (s, slot) in dst[..len].iter_mut().enumerate() {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                let raw_n = ((rng >> 16) as i16) as i32;
                let hp_n = (raw_n - prev_noise) >> 1;
                prev_noise = raw_n;

                let rem = (len - s) as i64;
                let mut env = (((max_amp as i64) * rem * rem) / (len_i64 * len_i64)) as i32;
                if s < attack {
                    env = (env * (s as i32)) / (attack as i32);
                }
                *slot += (hp_n * env) >> 15;
            }
        }
    }
}

#[inline]
fn is_midi_cancelled(cancel: Option<(u32, u32)>) -> bool {
    if let Some((audio_gen, bgm_gen)) = cancel {
        AUDIO_GENERATION.load(Ordering::Acquire) != audio_gen
            || BGM_GENERATION.load(Ordering::Acquire) != bgm_gen
    } else {
        false
    }
}

/// Polyphonic MIDI synthesizer generating `OUTPUT_SAMPLE_RATE` stereo audio with Running Status support.
/// Internally renders at `MIDI_SYNTH_SAMPLE_RATE` (24 kHz) and applies 2x linear upsampling to 48 kHz.
pub fn synthesize_midi(data: &[u8]) -> Option<Vec<i16>> {
    let mono = synthesize_midi_mono_cancellable(data, None)?;
    let mut stereo = Vec::with_capacity(mono.len() * 2);
    for s in mono {
        stereo.push(s);
        stereo.push(s);
    }
    Some(stereo)
}

fn synthesize_midi_mono_cancellable(data: &[u8], cancel: Option<(u32, u32)>) -> Option<Vec<i16>> {
    if data.len() < 14 || &data[0..4] != b"MThd" {
        return None;
    }

    let division = u16::from_be_bytes([data[12], data[13]]) as u32;
    let ticks_per_quarter = if division == 0 || (division & 0x8000) != 0 {
        120
    } else {
        division
    };

    let synth_rate_usize = MIDI_SYNTH_SAMPLE_RATE as usize;
    let synth_rate_f64 = MIDI_SYNTH_SAMPLE_RATE as f64;
    let min_note_samples = synth_rate_usize / 10;

    let tempo_map = build_midi_tempo_map(data, ticks_per_quarter as f64, synth_rate_f64);

    let mut all_notes: Vec<ParsedNote> = Vec::new();
    let mut max_sample = 0usize;
    let mut hit_cap = false;

    let mut pos = 8; // skip MThd header
    while pos + 8 <= data.len() {
        if &data[pos..pos + 4] == b"MTrk" {
            let trk_len = u32::from_be_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            pos += 8;
            let trk_end = pos.saturating_add(trk_len).min(data.len());
            let mut trk_pos = pos;

            let mut running_status: u8 = 0;
            let mut current_ticks: u64 = 0;
            let mut ch_vol = [100u8; 16];
            let mut ch_expr = [127u8; 16];
            let mut active_channel_notes: Box<[[Option<(usize, u8)>; 128]; 16]> =
                Box::new([[None; 128]; 16]);
            let mut track_capped = false;

            while trk_pos < trk_end {
                let delta = read_midi_vlq(data, &mut trk_pos, trk_end);
                current_ticks = current_ticks.saturating_add(u64::from(delta));
                let current_sample = tick_to_sample(&tempo_map, current_ticks);

                // Never clamp future notes onto MAX_MIDI_SAMPLES: stop parsing this track cleanly
                // once it crosses the 90s horizon so zero notes pile up at the end of the buffer.
                if current_sample >= MAX_MIDI_SAMPLES {
                    hit_cap = true;
                    track_capped = true;
                    for ch in 0..16 {
                        if ch == 9 {
                            continue;
                        }
                        for p in 0..128 {
                            if let Some((start, v)) = active_channel_notes[ch][p].take() {
                                if start < MAX_MIDI_SAMPLES {
                                    let end = MAX_MIDI_SAMPLES;
                                    max_sample = max_sample.max(end);
                                    all_notes.push(ParsedNote {
                                        start_sample: start,
                                        end_sample: end,
                                        pitch: p as u8,
                                        velocity: v,
                                        is_drum: false,
                                    });
                                }
                            }
                        }
                    }
                    break;
                }

                if trk_pos >= trk_end {
                    break;
                }

                // Running status resolution
                let next_byte = data[trk_pos];
                let status = if next_byte & 0x80 != 0 {
                    trk_pos += 1;
                    if next_byte < 0xf0 {
                        running_status = next_byte;
                    }
                    next_byte
                } else {
                    running_status
                };

                let event_type = status & 0xf0;
                let channel = (status & 0x0f) as usize;

                if event_type == 0x90 && trk_pos + 1 < trk_end {
                    // Note On
                    let pitch = (data[trk_pos] & 0x7f) as usize;
                    let vel = data[trk_pos + 1] & 0x7f;
                    trk_pos += 2;

                    if vel > 0 {
                        let eff_vel = ((u32::from(vel)
                            * u32::from(ch_vol[channel])
                            * u32::from(ch_expr[channel])
                            + 6350)
                            / (100 * 127))
                            .min(127) as u8;
                        if channel == 9 {
                            if eff_vel > 0 {
                                let end = current_sample
                                    .saturating_add(drum_duration_samples(pitch as u8))
                                    .min(MAX_MIDI_SAMPLES);
                                if end >= MAX_MIDI_SAMPLES {
                                    hit_cap = true;
                                }
                                max_sample = max_sample.max(end);
                                all_notes.push(ParsedNote {
                                    start_sample: current_sample,
                                    end_sample: end,
                                    pitch: pitch as u8,
                                    velocity: eff_vel,
                                    is_drum: true,
                                });
                            }
                        } else {
                            if let Some((start, v)) = active_channel_notes[channel][pitch].take() {
                                let end = current_sample
                                    .max(start + min_note_samples)
                                    .min(MAX_MIDI_SAMPLES);
                                max_sample = max_sample.max(end);
                                all_notes.push(ParsedNote {
                                    start_sample: start,
                                    end_sample: end,
                                    pitch: pitch as u8,
                                    velocity: v,
                                    is_drum: false,
                                });
                            }
                            if eff_vel > 0 {
                                active_channel_notes[channel][pitch] =
                                    Some((current_sample, eff_vel));
                            }
                        }
                    } else if channel != 9 {
                        // Note On with velocity 0 is Note Off
                        if let Some((start, v)) = active_channel_notes[channel][pitch].take() {
                            let end = current_sample
                                .max(start + min_note_samples)
                                .min(MAX_MIDI_SAMPLES);
                            max_sample = max_sample.max(end);
                            all_notes.push(ParsedNote {
                                start_sample: start,
                                end_sample: end,
                                pitch: pitch as u8,
                                velocity: v,
                                is_drum: false,
                            });
                        }
                    }
                } else if event_type == 0x80 && trk_pos + 1 < trk_end {
                    // Note Off
                    let pitch = (data[trk_pos] & 0x7f) as usize;
                    trk_pos += 2;
                    if channel != 9 {
                        if let Some((start, v)) = active_channel_notes[channel][pitch].take() {
                            let end = current_sample
                                .max(start + min_note_samples)
                                .min(MAX_MIDI_SAMPLES);
                            max_sample = max_sample.max(end);
                            all_notes.push(ParsedNote {
                                start_sample: start,
                                end_sample: end,
                                pitch: pitch as u8,
                                velocity: v,
                                is_drum: false,
                            });
                        }
                    }
                } else if status == 0xff && trk_pos < trk_end {
                    // Meta event
                    let _meta_type = data[trk_pos];
                    trk_pos += 1;
                    let meta_len = read_midi_vlq(data, &mut trk_pos, trk_end) as usize;
                    trk_pos = trk_pos.saturating_add(meta_len).min(trk_end);
                } else if (0xc0..=0xdf).contains(&status) && trk_pos < trk_end {
                    // Program change, Channel Aftertouch
                    trk_pos += 1;
                } else if event_type == 0xb0 && trk_pos.saturating_add(1) < trk_end {
                    // Control Change: track Channel Volume (CC 7), Expression (CC 11), and All Sound/Notes Off (CC 120/123)
                    let cc = data[trk_pos] & 0x7f;
                    let val = data[trk_pos + 1] & 0x7f;
                    trk_pos += 2;
                    match cc {
                        7 => ch_vol[channel] = val,
                        11 => ch_expr[channel] = val,
                        120 | 123 if channel != 9 => {
                            for p in 0..128 {
                                if let Some((start, v)) = active_channel_notes[channel][p].take() {
                                    let end = current_sample
                                        .max(start + min_note_samples)
                                        .min(MAX_MIDI_SAMPLES);
                                    max_sample = max_sample.max(end);
                                    all_notes.push(ParsedNote {
                                        start_sample: start,
                                        end_sample: end,
                                        pitch: p as u8,
                                        velocity: v,
                                        is_drum: false,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                } else if ((0xa0..=0xaf).contains(&status) || (0xe0..=0xef).contains(&status))
                    && trk_pos.saturating_add(1) < trk_end
                {
                    // Polyphonic Key Pressure, Pitch Bend
                    trk_pos += 2;
                } else if status == 0xf0 || status == 0xf7 {
                    let sysex_len = read_midi_vlq(data, &mut trk_pos, trk_end) as usize;
                    trk_pos = trk_pos.saturating_add(sysex_len).min(trk_end);
                } else {
                    // Truncated or unknown event byte: always advance to prevent infinite loop.
                    trk_pos += 1;
                }
            }

            // Flush remaining active melodic notes at track end
            if !track_capped {
                let tail_samples = synth_rate_usize / 5;
                let track_end_sample = tick_to_sample(&tempo_map, current_ticks)
                    .saturating_add(tail_samples)
                    .min(MAX_MIDI_SAMPLES);
                for ch in 0..16 {
                    if ch == 9 {
                        continue;
                    }
                    for p in 0..128 {
                        if let Some((start, v)) = active_channel_notes[ch][p] {
                            if start < MAX_MIDI_SAMPLES {
                                let end = track_end_sample
                                    .max(start.saturating_add(tail_samples))
                                    .min(MAX_MIDI_SAMPLES);
                                if end >= MAX_MIDI_SAMPLES {
                                    hit_cap = true;
                                }
                                max_sample = max_sample.max(end);
                                all_notes.push(ParsedNote {
                                    start_sample: start,
                                    end_sample: end,
                                    pitch: p as u8,
                                    velocity: v,
                                    is_drum: false,
                                });
                            }
                        }
                    }
                }
            }

            pos = trk_end;
        } else {
            pos += 1;
        }
    }

    if all_notes.is_empty() || max_sample == 0 {
        return None;
    }

    // Mix in mono i32 using pre-baked Q15 wavetable + pure-integer ADSR (zero float ops per sample).
    let attack_samples = (synth_rate_usize / 100).max(1); // 10ms attack
    let release_guard_samples = (synth_rate_usize / 250).max(1); // 4ms anti-click tail guard
    let total_synth_samples = if hit_cap || max_sample >= MAX_MIDI_SAMPLES {
        MAX_MIDI_SAMPLES
    } else {
        max_sample + synth_rate_usize / 10
    };
    let mut mono_mix = vec![0i32; total_synth_samples];
    let table = wave_table_q15();
    let phase_steps = midi_phase_steps();

    for note in all_notes {
        if is_midi_cancelled(cancel) {
            return None;
        }
        if note.start_sample >= total_synth_samples {
            continue;
        }
        if note.is_drum {
            synthesize_drum_hit(
                &mut mono_mix[note.start_sample..],
                note.pitch,
                note.velocity,
                note.start_sample,
                table,
            );
            continue;
        }

        let note_len =
            (note.end_sample.saturating_sub(note.start_sample)).min(synth_rate_usize * 3);
        if note_len == 0 {
            continue;
        }
        let vol_i32 = (i32::from(note.velocity) * 3400) / 127;
        if vol_i32 == 0 {
            continue;
        }
        let phase_step = phase_steps[(note.pitch & 0x7f) as usize];
        // Decorrelate chord initial phases (while s=0 envelope amplitude is 0) so simultaneous
        // polyphonic chords add with natural sqrt(N) acoustic crest factor instead of N*vol spikes.
        let mut phase: u32 = if note.start_sample == 0 {
            0
        } else {
            u32::from(note.pitch).wrapping_mul(0x9E37_79B9)
                ^ (note.start_sample as u32).wrapping_mul(0x85EB_CA6B)
        };

        let max_s = note_len.min(total_synth_samples - note.start_sample);
        let dst = &mut mono_mix[note.start_sample..note.start_sample + max_s];
        let attack_end = attack_samples.min(max_s);
        let note_len_i64 = note_len as i64;
        let attack_i64 = attack_samples as i64;
        let clipped_by_horizon = max_s < note_len;
        let guard_start = if clipped_by_horizon {
            max_s.saturating_sub(release_guard_samples)
        } else {
            max_s
        };

        // Phase 1: short 10ms attack ramp (at most 240 samples)
        let mut s = 0usize;
        while s < attack_end {
            let w = i32::from(table[(phase >> 24) as usize]);
            phase = phase.wrapping_add(phase_step);
            let rel_num = (note_len - s) as i64;
            let mut amp =
                (((i64::from(vol_i32) * (s as i64)) / attack_i64) * rel_num / note_len_i64) as i32;
            if s >= guard_start {
                let rem = (max_s - s) as i32;
                amp = (amp * rem) / (release_guard_samples as i32);
            }
            dst[s] += (w * amp) >> 15;
            s += 1;
        }

        // Phase 2: linear release decay with Q16 fixed-point stepping (zero divisions, zero floats)
        let env_step_q16 = (i64::from(vol_i32) << 16) / note_len_i64;
        let mut env_q16 = ((i64::from(vol_i32) * ((note_len - s) as i64)) << 16) / note_len_i64;
        while s < guard_start {
            if s > 0 && is_midi_cancelled(cancel) {
                return None;
            }
            let chunk_end = (s + MIDI_CANCEL_CHECK_STRIDE).min(guard_start);
            for slot in &mut dst[s..chunk_end] {
                let w = i32::from(table[(phase >> 24) as usize]);
                phase = phase.wrapping_add(phase_step);
                let amp = (env_q16 >> 16) as i32;
                env_q16 = (env_q16 - env_step_q16).max(0);
                *slot += (w * amp) >> 15;
            }
            s = chunk_end;
        }
        // Optional 4ms anti-click tail when a sustained note reaches the 90s horizon.
        while s < max_s {
            let w = i32::from(table[(phase >> 24) as usize]);
            phase = phase.wrapping_add(phase_step);
            let base_amp = (env_q16 >> 16) as i32;
            env_q16 = (env_q16 - env_step_q16).max(0);
            let rem = (max_s - s) as i32;
            let amp = (base_amp * rem) / (release_guard_samples as i32);
            dst[s] += (w * amp) >> 15;
            s += 1;
        }
    }

    if is_midi_cancelled(cancel) {
        return None;
    }

    // Guarantee click-free loop boundaries (`0 -> 0`) and linear distortion-free headroom.
    let head_fade = (synth_rate_usize * 3 / 1000).min(mono_mix.len() / 4); // 3ms head guard
    if head_fade > 0 && mono_mix[0] != 0 {
        let denom = head_fade as i32;
        for (i, slot) in mono_mix[..head_fade].iter_mut().enumerate() {
            *slot = (*slot * (i as i32)) / denom;
        }
    }
    let tail_fade = (synth_rate_usize * 18 / 1000).min(mono_mix.len() / 4); // 18ms loop-seam fade-out
    if tail_fade > 0 {
        let tail_start = mono_mix.len() - tail_fade;
        if mono_mix[tail_start..].iter().any(|&v| v != 0) {
            let denom = tail_fade as i64;
            for i in 0..tail_fade {
                let idx = mono_mix.len() - 1 - i;
                mono_mix[idx] = ((mono_mix[idx] as i64 * (i as i64)) / denom) as i32;
            }
        }
    }

    // Distortionless whole-track ceiling: keep dense polyphonic climaxes strictly below
    // 26,000 (-2.0 dBFS) without square-wave clipping or double soft_clamp compression.
    const MIDI_HEADROOM_CEILING: u32 = 26_000;
    let max_abs = mono_mix.iter().map(|&v| v.unsigned_abs()).max().unwrap_or(0);
    if max_abs > MIDI_HEADROOM_CEILING {
        let num = i64::from(MIDI_HEADROOM_CEILING);
        let den = i64::from(max_abs);
        for slot in &mut mono_mix {
            *slot = ((i64::from(*slot) * num) / den) as i32;
        }
    }

    Some(upsample_2x_mono(&mono_mix))
}

#[cfg(feature = "skymrp")]
struct DecodeJob {
    audio_gen: u32,
    bgm_gen: u32,
    sound_type: SoundType,
    data: Vec<u8>,
    looped: bool,
    volume: u8,
}

#[cfg(feature = "skymrp")]
const MAX_DECODE_QUEUE: usize = 12;

#[cfg(feature = "skymrp")]
static DECODE_QUEUE: OnceLock<Arc<(Mutex<VecDeque<DecodeJob>>, Condvar)>> = OnceLock::new();

#[cfg(feature = "skymrp")]
fn decode_queue() -> &'static Arc<(Mutex<VecDeque<DecodeJob>>, Condvar)> {
    DECODE_QUEUE.get_or_init(|| {
        let pair = Arc::new((Mutex::new(VecDeque::<DecodeJob>::with_capacity(MAX_DECODE_QUEUE)), Condvar::new()));
        let worker_pair = Arc::clone(&pair);
        let _ = std::thread::Builder::new()
            .name("mrp-audio-decode".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                #[cfg(target_os = "vita")]
                unsafe {
                    extern "C" {
                        fn sceKernelGetThreadId() -> i32;
                        fn sceKernelChangeThreadCpuAffinityMask(thid: i32, mask: i32) -> i32;
                        fn sceKernelChangeThreadPriority(thid: i32, priority: i32) -> i32;
                    }
                    let thid = sceKernelGetThreadId();
                    // Pin decode/MIDI synthesis to Core 2 below real-time audio mixer (prio 64)
                    // so gameplay (Core 1) and rendering (Core 0) never stall on MIDI synthesis.
                    let _ = sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                    let _ = sceKernelChangeThreadPriority(thid, 128);
                }

                let (lock, cvar) = &*worker_pair;
                let mut midi_cache = MidiPcmCache::new();
                loop {
                    let job = {
                        let Ok(mut pending) = lock.lock() else { break };
                        while pending.is_empty() {
                            match cvar.wait(pending) {
                                Ok(guard) => pending = guard,
                                Err(_) => return,
                            }
                        }
                        pending.pop_front()
                    };

                    let Some(job) = job else { continue };
                    let payload = maybe_gunzip_audio(&job.data).unwrap_or(job.data);
                    let payload_len = payload.len();
                    let effective_type = effective_sound_type(job.sound_type, &payload);
                    let is_bgm = effective_type == SoundType::Midi;
                    if AUDIO_GENERATION.load(Ordering::Acquire) != job.audio_gen
                        || (is_bgm && BGM_GENERATION.load(Ordering::Acquire) != job.bgm_gen)
                    {
                        continue;
                    }

                    // Never allow MIDI/WAV/MP3/AMR to fall back to headerless 16-bit raw PCM,
                    // which previously turned compressed bitstreams into full-scale white noise.
                    let decoded: Option<(u8, Arc<Vec<i16>>)> = match effective_type {
                        SoundType::Wav => decode_wav(&payload).map(|v| (2, Arc::new(v))),
                        SoundType::Pcm => decode_wav_or_pcm(&payload).map(|v| (2, Arc::new(v))),
                        SoundType::Midi => {
                            if let Some(cached) = midi_cache.get(&payload) {
                                let frames = cached.len();
                                crate::diagnostics::record(&format!(
                                    "audio midi cache hit: bytes={} frames={}",
                                    payload.len(),
                                    frames
                                ));
                                Some((1, cached))
                            } else {
                                let midi_len = payload.len();
                                let started = std::time::Instant::now();
                                let cancel = Some((job.audio_gen, job.bgm_gen));
                                if let Some(pcm) = synthesize_midi_mono_cancellable(&payload, cancel) {
                                    let frames = pcm.len();
                                    let pcm = Arc::new(pcm);
                                    midi_cache.insert(payload, Arc::clone(&pcm));
                                    crate::diagnostics::record(&format!(
                                        "audio midi synthesized: bytes={} frames={} elapsed_ms={}",
                                        midi_len,
                                        frames,
                                        started.elapsed().as_millis()
                                    ));
                                    Some((1, pcm))
                                } else if is_midi_cancelled(cancel) {
                                    None
                                } else {
                                    decode_wav(&payload).map(|v| (2, Arc::new(v)))
                                }
                            }
                        }
                        SoundType::Mp3 | SoundType::Amr => {
                            decode_wav(&payload).map(|v| (2, Arc::new(v)))
                        }
                    };

                    if AUDIO_GENERATION.load(Ordering::Acquire) != job.audio_gen
                        || (is_bgm && BGM_GENERATION.load(Ordering::Acquire) != job.bgm_gen)
                    {
                        continue;
                    }

                    if let Some((channels, samples)) = decoded {
                        let mut retired: Vec<ActiveVoice> = Vec::new();
                        if let Ok(mut guard) = VOICES.lock() {
                            if is_bgm {
                                // Many MRP games issue back-to-back duplicate mr_playSound calls for the
                                // same BGM within milliseconds; keep the already-running voice smoothly
                                // instead of resetting its phase and clicking.
                                let recent_window =
                                    (OUTPUT_SAMPLE_RATE as usize / 4) * (channels as usize);
                                if let Some(existing) = guard.iter_mut().find(|v| {
                                    v.is_bgm
                                        && !v.fading_out
                                        && v.looped == job.looped
                                        && v.cursor < recent_window
                                        && Arc::ptr_eq(&v.samples, &samples)
                                }) {
                                    existing.volume = job.volume;
                                    continue;
                                }

                                let mut i = 0;
                                while i < guard.len() {
                                    if guard[i].is_bgm {
                                        if guard[i].begin_fade_out() {
                                            i += 1;
                                        } else {
                                            retired.push(guard.swap_remove(i));
                                        }
                                    } else {
                                        i += 1;
                                    }
                                }
                                cap_fading_voices(&mut guard, &mut retired);
                            } else if guard.iter().filter(|v| !v.fading_out).count() >= MAX_ACTIVE_VOICES {
                                if let Some(pos) = guard.iter().position(|v| !v.is_bgm && !v.fading_out) {
                                    if !guard[pos].begin_fade_out() {
                                        retired.push(guard.remove(pos));
                                    }
                                } else if !guard.is_empty() && !guard[0].begin_fade_out() {
                                    retired.push(guard.remove(0));
                                }
                                cap_fading_voices(&mut guard, &mut retired);
                            }
                            guard.push(ActiveVoice::new_with_channels(
                                is_bgm,
                                channels,
                                samples,
                                job.looped,
                                job.volume,
                            ));
                            let total_voices = guard.iter().filter(|v| !v.fading_out).count();
                            // Never hold the mixer lock across deallocation, formatting, or logging:
                            // the real-time output thread needs it every hardware grain.
                            drop(guard);
                            drop(retired);
                            crate::diagnostics::record(&format!(
                                "audio voice added: is_bgm={} total_voices={}",
                                is_bgm,
                                total_voices
                            ));
                        }
                    } else {
                        crate::diagnostics::record(&format!(
                            "audio decode skipped/unsupported for type={:?} effective={:?} bytes={}",
                            job.sound_type,
                            effective_type,
                            payload_len
                        ));
                    }
                }
            });
        pair
    })
}

#[cfg(feature = "skymrp")]
pub(crate) fn effective_sound_type(sound_type: SoundType, data: &[u8]) -> SoundType {
    let mut header_buf = [0u8; 16];
    let probe: &[u8] = if data.len() >= 10 && data[0] == 0x1f && data[1] == 0x8b {
        use std::io::Read;
        let mut gz = flate2::read::GzDecoder::new(data);
        let mut n = 0usize;
        while n < header_buf.len() {
            match gz.read(&mut header_buf[n..]) {
                Ok(0) | Err(_) => break,
                Ok(read_n) => n += read_n,
            }
        }
        &header_buf[..n]
    } else {
        data
    };

    if probe.starts_with(b"MThd") {
        SoundType::Midi
    } else if probe.len() >= 12 && &probe[0..4] == b"RIFF" && &probe[8..12] == b"WAVE" {
        SoundType::Wav
    } else if probe.starts_with(b"#!AMR") {
        SoundType::Amr
    } else if probe.starts_with(b"ID3")
        || (sound_type != SoundType::Pcm && looks_like_mpeg_audio_frame(probe))
    {
        SoundType::Mp3
    } else {
        sound_type
    }
}

#[cfg(feature = "skymrp")]
pub fn handle_play_sound(sound_type: SoundType, data: &[u8], looped: bool, volume: u8) -> Result<(), &'static str> {
    let sound_type = effective_sound_type(sound_type, data);
    crate::diagnostics::record(&format!(
        "audio::handle_play_sound type={:?} bytes={} loop={} vol={}",
        sound_type,
        data.len(),
        looped,
        volume
    ));
    if data.is_empty() {
        return Ok(());
    }

    let is_bgm = sound_type == SoundType::Midi;
    let audio_gen = AUDIO_GENERATION.load(Ordering::Acquire);
    let bgm_gen = if is_bgm {
        BGM_GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    } else {
        BGM_GENERATION.load(Ordering::Acquire)
    };

    // Allocate outside DECODE_QUEUE lock so Core 1 never stalls Core 2 on _malloc_lock.
    let owned_data = data.to_vec();
    let mut retired_jobs: Vec<DecodeJob> = Vec::new();
    let queue = decode_queue();
    if let Ok(mut pending) = queue.0.lock() {
        if is_bgm {
            // Supersede any queued older BGM so Core 2 never wastes CPU on stale tracks.
            let mut i = 0;
            while i < pending.len() {
                if pending[i].sound_type == SoundType::Midi {
                    if let Some(removed) = pending.remove(i) {
                        retired_jobs.push(removed);
                    }
                } else {
                    i += 1;
                }
            }
        }
        while pending.len() >= MAX_DECODE_QUEUE {
            if let Some(pos) = pending.iter().position(|j| j.sound_type != SoundType::Midi) {
                if let Some(removed) = pending.remove(pos) {
                    retired_jobs.push(removed);
                }
            } else if let Some(removed) = pending.pop_front() {
                retired_jobs.push(removed);
            }
        }
        pending.push_back(DecodeJob {
            audio_gen,
            bgm_gen,
            sound_type,
            data: owned_data,
            looped,
            volume,
        });
        queue.1.notify_one();
    }
    drop(retired_jobs);

    Ok(())
}

#[cfg(feature = "skymrp")]
pub fn handle_stop_sound(sound_type: SoundType) -> Result<(), &'static str> {
    crate::diagnostics::record(&format!("audio::handle_stop_sound type={:?}", sound_type));
    let mut retired_jobs: Vec<DecodeJob> = Vec::new();
    if sound_type == SoundType::Midi {
        BGM_GENERATION.fetch_add(1, Ordering::AcqRel);
        if let Some(q) = DECODE_QUEUE.get() {
            if let Ok(mut pending) = q.0.lock() {
                let mut i = 0;
                while i < pending.len() {
                    if pending[i].sound_type == SoundType::Midi {
                        if let Some(removed) = pending.remove(i) {
                            retired_jobs.push(removed);
                        }
                    } else {
                        i += 1;
                    }
                }
            }
        }
    } else {
        AUDIO_GENERATION.fetch_add(1, Ordering::AcqRel);
        BGM_GENERATION.fetch_add(1, Ordering::AcqRel);
        if let Some(q) = DECODE_QUEUE.get() {
            if let Ok(mut pending) = q.0.lock() {
                retired_jobs.extend(pending.drain(..));
            }
        }
    }
    let mut retired_voices: Vec<ActiveVoice> = Vec::new();
    if let Ok(mut guard) = VOICES.lock() {
        let mut i = 0;
        while i < guard.len() {
            let should_stop = if sound_type == SoundType::Midi {
                guard[i].is_bgm
            } else {
                !guard[i].fading_out
            };
            if should_stop {
                if guard[i].begin_fade_out() {
                    i += 1;
                } else {
                    retired_voices.push(guard.swap_remove(i));
                }
            } else {
                i += 1;
            }
        }
        cap_fading_voices(&mut guard, &mut retired_voices);
    }
    drop(retired_jobs);
    drop(retired_voices);
    Ok(())
}

/// Initialize the audio system and link with skymrp's embedded audio hooks.
pub fn init_audio_system() {
    #[cfg(feature = "skymrp")]
    {
        skymrp::audio::register_callbacks(handle_play_sound, handle_stop_sound);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_AUDIO_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_output_buffers_preserve_accepted_pcm_until_next_submission() {
        for frames in [512, 1024] {
            let mut buffers = AudioOutputBuffers::new(frames);
            let mut playing: Option<(*const i16, Vec<i16>)> = None;
            let mut first_address = std::ptr::null();
            for grain in 0..6 {
                let mut accepted = None;
                buffers.submit_next(|next| {
                    assert_eq!(next.len(), frames * 2);
                    assert_eq!(next.as_ptr() as usize % 64, 0);
                    if grain == 0 {
                        first_address = next.as_ptr();
                    } else if grain == 2 {
                        assert_eq!(next.as_ptr(), first_address, "reuse only after the following submission");
                    }
                    // Model render_audio_block's clear, then mixing the next grain,
                    // while hardware still reads the preceding accepted pointer.
                    next.fill(0);
                    for (i, sample) in next.iter_mut().enumerate() {
                        *sample = ((grain + 1) * 1000 + i % 97) as i16;
                    }
                    if let Some((address, _)) = &playing {
                        assert_ne!(next.as_ptr(), *address, "must not remix the playing buffer");
                    }
                    // Acceptance retires the old grain but may keep reading this one
                    // after returning (the actual Vita API contract).
                    accepted = Some((next.as_ptr(), next.to_vec()));
                    if grain % 2 == 0 { 0 } else { frames as i32 }
                });
                if let Some((address, ref expected)) = playing {
                    // Inspect the device's old pointer through its owning array rather
                    // than retaining a Rust reference across the next mutable borrow.
                    let heard = buffers.samples.iter().find(|b| b.as_ptr() == address).unwrap();
                    assert_eq!(&heard[..expected.len()], expected.as_slice(), "accepted PCM changed before playback completed");
                }
                playing = accepted;
            }
        }
    }

    #[test]
    fn test_output_buffer_retries_do_not_recycle_the_playing_grain() {
        let mut buffers = AudioOutputBuffers::new(1024);
        let mut playing = std::ptr::null();
        buffers.submit_next(|block| {
            block.fill(12345);
            playing = block.as_ptr();
            0
        });
        for _ in 0..3 {
            assert_eq!(buffers.submit_next(|retry| {
                assert_ne!(retry.as_ptr(), playing);
                retry.fill(-1000);
                -1 // rejected: the next attempt must still use this idle grain
            }), -1);
            let heard = buffers.samples.iter().find(|b| b.as_ptr() == playing).unwrap();
            assert!(heard.iter().all(|&sample| sample == 12345));
        }
    }

    #[test]
    fn test_chime_pcm_is_unclipped_and_block_continuous() {
        let _guard = TEST_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (expected, rendered) = loop {
            stop_all();
            set_audio_enabled(true);
            set_audio_volume(100);
            let gen_before = AUDIO_GENERATION.load(Ordering::Acquire);
            play_test_chime();
            let Some(expected) = VOICES.lock().unwrap().first().map(|v| v.samples.clone()) else {
                continue;
            };
            let mut rendered = Vec::new();
            let mut block = [0i16; 2048];
            while rendered.len() < expected.len() {
                render_audio_block(&mut block);
                rendered.extend_from_slice(&block);
            }
            if AUDIO_GENERATION.load(Ordering::Acquire) == gen_before {
                break (expected, rendered);
            }
        };
        assert_eq!(&rendered[..expected.len()], expected.as_slice(), "grain boundaries must not alter chime PCM");
        assert!(rendered[expected.len()..].iter().all(|&s| s == 0));
        let peak = rendered.iter().map(|&s| (s as i32).abs()).max().unwrap();
        assert!((18000..19000).contains(&peak), "unchanged chime level should reproduce the device's peak_seen=18817, got {peak}");
        assert!(rendered.chunks_exact(2).all(|lr| lr[0] == lr[1]));
        stop_all();
    }

    #[test]
    fn test_midi_a4_pitch_and_duration_use_output_sample_rate() {
        // Format 0, 96 ticks/quarter, default 120 BPM: one 0.5s A4 note.
        let midi = [
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 0, 0, 1, 0, 96,
            b'M', b'T', b'r', b'k', 0, 0, 0, 12,
            0, 0x90, 69, 100, 96, 0x80, 69, 0, 0, 0xff, 0x2f, 0,
        ];
        let pcm = synthesize_midi(&midi).expect("valid single-note MIDI");
        let rate = OUTPUT_SAMPLE_RATE as usize;
        assert_eq!(pcm.len(), (rate / 2 + rate / 10) * 2);
        assert!(pcm.chunks_exact(2).all(|lr| lr[0] == lr[1]));
        let peak = pcm.iter().map(|&s| (s as i32).abs()).max().unwrap();
        assert!((1000..28672).contains(&peak));
        let window: Vec<i16> = pcm.chunks_exact(2)
            .skip(rate / 20).take(rate * 2 / 5).map(|lr| lr[0]).collect();
        let crossings = window.windows(2).filter(|pair| pair[0] <= 0 && pair[1] > 0).count();
        let measured_hz = crossings as f64 * OUTPUT_SAMPLE_RATE as f64 / window.len() as f64;
        assert!((measured_hz - 440.0).abs() < 3.0, "A4 at hardware rate should be 440Hz, got {measured_hz}");
    }

    #[test]
    fn test_malformed_riff_chunk_wrap_around_does_not_hang() {
        let mut malformed = Vec::new();
        malformed.extend_from_slice(b"RIFF\x14\x00\x00\x00WAVE");
        malformed.extend_from_slice(b"fmt \xf8\xff\xff\xff");
        assert!(decode_wav_or_pcm(&malformed).is_none());
    }

    #[test]
    fn test_unbounded_sample_rate_does_not_oom() {
        let samples = vec![1000i16; 100];
        let res1 = resample_to_output_stereo(&samples, 1, 1);
        assert!(res1.is_empty());
        let res2 = resample_to_output_stereo(&samples, 192000, 1);
        assert!(res2.is_empty());
    }

    #[test]
    fn test_soft_clamp_is_monotonic_and_bounded() {
        assert_eq!(soft_clamp(0), 0);
        assert_eq!(soft_clamp(28672), 28672);
        assert_eq!(soft_clamp(-28672), -28672);
        assert_eq!(soft_clamp(i32::MAX), 32767);
        assert_eq!(soft_clamp(i32::MIN + 1), -32767);
        let mut prev = soft_clamp(28672);
        for x in (28673..=65536).step_by(64) {
            let cur = soft_clamp(x);
            assert!(cur >= prev);
            prev = cur;
        }
    }

    #[test]
    fn test_fixed_point_resampler_and_mixer_scaling() {
        let _guard = TEST_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mono_24k = vec![10000i16; 2400]; // 0.1s at 24000Hz -> 4800 frames at 48000Hz
        let resampled = resample_to_output_stereo(&mono_24k, 24000, 1);
        assert_eq!(resampled.len(), 4800 * 2);
        assert_eq!(resampled[0], 10000);
        assert_eq!(resampled[1], 10000);

        stop_all();
        set_audio_enabled(true);
        set_audio_volume(50);
        if let Ok(mut g) = VOICES.lock() {
            g.push(ActiveVoice::new_stereo(
                false,
                false,
                Arc::new(vec![10000i16; 16]),
                false,
                100,
            ));
        }
        let mut out = [0i16; 16];
        render_audio_block(&mut out);
        assert!((out[0] - 5000).abs() <= 2, "expected ~5000 got {}", out[0]);
        set_audio_volume(100);
        stop_all();
    }

    #[test]
    fn test_chime_audible_when_muted_and_muted_sfx_drains() {
        let _guard = TEST_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        stop_all();
        set_audio_enabled(false);
        set_audio_volume(0);

        // Queue a normal one-shot SFX while muted -> should produce silence and drain cleanly.
        if let Ok(mut g) = VOICES.lock() {
            g.push(ActiveVoice::new_stereo(
                false,
                false,
                Arc::new(vec![12000i16; 16]),
                false,
                100,
            ));
        }
        let mut out = [0i16; 2048];
        render_audio_block(&mut out);
        assert!(out.iter().all(|&s| s == 0), "muted game SFX must stay silent");
        assert_eq!(active_voice_count(), 0, "muted one-shot SFX must drain instead of leaking");

        // Trigger Settings test chime while muted -> must produce non-zero audio output!
        play_test_chime();
        render_audio_block(&mut out);
        let peak = out.iter().map(|s| (*s as i32).abs()).max().unwrap_or(0);
        assert!(peak > 1000, "test chime must be audible even while muted, got peak={peak}");

        set_audio_enabled(true);
        set_audio_volume(100);
        stop_all();
    }

    #[test]
    fn test_ima_adpcm_multi_block_alignment() {
        // Two mono IMA-ADPCM blocks, each nBlockAlign = 8 bytes (4-byte header + 4 data bytes = 9 samples/block).
        let mut data = Vec::new();
        // Block 1: predictor = 1000, index = 0, 4 zero data bytes (8 nibbles -> tiny delta around 1000)
        data.extend_from_slice(&1000i16.to_le_bytes());
        data.extend_from_slice(&[0u8, 0u8, 0, 0, 0, 0]);
        // Block 2: predictor = -20000, index = 0, 4 zero data bytes
        data.extend_from_slice(&(-20000i16).to_le_bytes());
        data.extend_from_slice(&[0u8, 0u8, 0, 0, 0, 0]);

        let decoded = decode_ima_adpcm(&data, 1, 8);
        assert_eq!(decoded.len(), 18);
        assert_eq!(decoded[0], 1000);
        // Sample 9 MUST reset to Block 2's header predictor (-20000) rather than drifting from Block 1.
        assert_eq!(decoded[9], -20000);
    }

    #[cfg(feature = "skymrp")]
    #[test]
    fn test_async_play_sound_and_stop_all_cancellation() {
        let _guard = TEST_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Tiny valid 44100Hz 16-bit mono WAV with 8 samples of value 8000.
        let mut wav = Vec::new();
        let data_len = 16u32;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&88200u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for _ in 0..8 {
            wav.extend_from_slice(&8000i16.to_le_bytes());
        }

        let mut arrived = false;
        // Other parallel tests (e.g. session_race_tests) may call stop_all(), so retry if
        // AUDIO_GENERATION changed externally during our decode wait.
        for _attempt in 0..5 {
            stop_all();
            let gen_before = AUDIO_GENERATION.load(Ordering::Acquire);
            handle_play_sound(SoundType::Wav, &wav, false, 100).unwrap();

            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                if AUDIO_GENERATION.load(Ordering::Acquire) != gen_before {
                    break;
                }
                if let Ok(g) = VOICES.lock() {
                    if !g.is_empty() {
                        arrived = true;
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if arrived {
                break;
            }
        }
        assert!(arrived, "async audio decode worker did not deliver voice in time");
        stop_all();
        assert!(VOICES.lock().unwrap().is_empty());
    }

    #[test]
    fn test_upsample_2x_stereo_midpoints_and_extremes() {
        assert!(upsample_2x_stereo(&[]).is_empty());
        assert!(upsample_2x_stereo(&[42]).is_empty());

        // Single stereo frame doubles cleanly to 2 identical stereo frames.
        assert_eq!(upsample_2x_stereo(&[100, -200]), vec![100, -200, 100, -200]);

        // Independent L/R linear interpolation with exact 2x output length.
        let src = [0i16, 1000, 100, 500, 200, 0];
        let up = upsample_2x_stereo(&src);
        assert_eq!(up.len(), src.len() * 2);
        assert_eq!(
            up,
            vec![
                0, 1000,
                50, 750,
                100, 500,
                150, 250,
                200, 0,
                200, 0,
            ]
        );

        // Full-scale i16::MIN / i16::MAX transitions must never overflow.
        let extremes = [
            i16::MIN, i16::MAX,
            i16::MIN, i16::MAX,
            i16::MAX, i16::MIN,
        ];
        let up_ext = upsample_2x_stereo(&extremes);
        assert_eq!(up_ext.len(), extremes.len() * 2);
        assert_eq!(
            up_ext,
            vec![
                i16::MIN, i16::MAX,
                i16::MIN, i16::MAX,
                i16::MIN, i16::MAX,
                0, 0,
                i16::MAX, i16::MIN,
                i16::MAX, i16::MIN,
            ]
        );
    }

    #[test]
    fn test_midi_cache_hit_shares_arc_and_respects_lru_and_byte_cap() {
        // Real MIDI hit must share identical Arc without re-synthesizing.
        let midi_a4 = [
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 0, 0, 1, 0, 96,
            b'M', b'T', b'r', b'k', 0, 0, 0, 12,
            0, 0x90, 69, 100, 96, 0x80, 69, 0, 0, 0xff, 0x2f, 0,
        ];
        let mut default_cache = MidiPcmCache::new();
        let mut synth_calls = 0usize;
        let first = if let Some(hit) = default_cache.get(&midi_a4) {
            hit
        } else {
            synth_calls += 1;
            let pcm = Arc::new(synthesize_midi(&midi_a4).expect("valid MIDI"));
            default_cache.insert(midi_a4.to_vec(), Arc::clone(&pcm));
            pcm
        };
        let second = if let Some(hit) = default_cache.get(&midi_a4) {
            hit
        } else {
            synth_calls += 1;
            let pcm = Arc::new(synthesize_midi(&midi_a4).expect("valid MIDI"));
            default_cache.insert(midi_a4.to_vec(), Arc::clone(&pcm));
            pcm
        };
        assert_eq!(synth_calls, 1, "cache hit must not re-synthesize");
        assert!(Arc::ptr_eq(&first, &second), "cache hit must reuse the exact Arc allocation");
        assert_eq!(default_cache.len(), 1);
        assert_eq!(default_cache.total_bytes(), first.len() * std::mem::size_of::<i16>());

        // Max-entries LRU eviction: touch A so B becomes least-recently-used.
        let mut lru = MidiPcmCache::with_limits(3, 1024);
        let a = Arc::new(vec![1i16; 4]);
        let b = Arc::new(vec![2i16; 4]);
        let c = Arc::new(vec![3i16; 4]);
        let d = Arc::new(vec![4i16; 4]);
        lru.insert(b"track-A".to_vec(), Arc::clone(&a));
        lru.insert(b"track-B".to_vec(), Arc::clone(&b));
        lru.insert(b"track-C".to_vec(), Arc::clone(&c));
        assert!(Arc::ptr_eq(&lru.get(b"track-A").unwrap(), &a));
        lru.insert(b"track-D".to_vec(), Arc::clone(&d));
        assert_eq!(lru.len(), 3);
        assert!(lru.get(b"track-B").is_none(), "LRU entry B must be evicted");
        assert!(Arc::ptr_eq(&lru.get(b"track-A").unwrap(), &a));
        assert!(Arc::ptr_eq(&lru.get(b"track-C").unwrap(), &c));
        assert!(Arc::ptr_eq(&lru.get(b"track-D").unwrap(), &d));

        // Strict total PCM byte cap eviction (16 bytes = 8 i16 samples).
        let mut capped = MidiPcmCache::with_limits(3, 16);
        let k1 = Arc::new(vec![10i16; 4]); // 8 bytes
        let k2 = Arc::new(vec![20i16; 4]); // 8 bytes
        let k3 = Arc::new(vec![30i16; 6]); // 12 bytes -> forces eviction of both k1 and k2
        let oversized = Arc::new(vec![40i16; 10]); // 20 bytes > 16 byte cap
        capped.insert(b"k1".to_vec(), Arc::clone(&k1));
        capped.insert(b"k2".to_vec(), Arc::clone(&k2));
        assert_eq!(capped.total_bytes(), 16);
        capped.insert(b"k3".to_vec(), Arc::clone(&k3));
        assert_eq!(capped.len(), 1);
        assert_eq!(capped.total_bytes(), 12);
        assert!(capped.get(b"k1").is_none());
        assert!(capped.get(b"k2").is_none());
        assert!(Arc::ptr_eq(&capped.get(b"k3").unwrap(), &k3));

        // Oversized entry must not be cached and must not evict existing entries.
        capped.insert(b"oversized".to_vec(), oversized);
        assert_eq!(capped.len(), 1);
        assert_eq!(capped.total_bytes(), 12);
        assert!(capped.get(b"oversized").is_none());
        assert!(Arc::ptr_eq(&capped.get(b"k3").unwrap(), &k3));

        // Replacing an existing key updates total_bytes cleanly without duplication.
        let k3_new = Arc::new(vec![31i16; 2]); // 4 bytes
        capped.insert(b"k3".to_vec(), Arc::clone(&k3_new));
        assert_eq!(capped.len(), 1);
        assert_eq!(capped.total_bytes(), 4);
        assert!(Arc::ptr_eq(&capped.get(b"k3").unwrap(), &k3_new));
    }

    #[cfg(feature = "skymrp")]
    #[test]
    fn test_async_midi_cache_hit_reuses_same_pcm_allocation() {
        let _guard = TEST_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let midi = [
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 0, 0, 1, 0, 96,
            b'M', b'T', b'r', b'k', 0, 0, 0, 12,
            0, 0x90, 69, 100, 48, 0x80, 69, 0, 0, 0xff, 0x2f, 0,
        ];

        let wait_bgm_pcm = || -> Option<Arc<Vec<i16>>> {
            let gen_before = AUDIO_GENERATION.load(Ordering::Acquire);
            handle_play_sound(SoundType::Midi, &midi, true, 100).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
            while std::time::Instant::now() < deadline {
                if AUDIO_GENERATION.load(Ordering::Acquire) != gen_before {
                    return None;
                }
                if let Ok(g) = VOICES.lock() {
                    if let Some(v) = g.iter().find(|v| v.is_bgm) {
                        return Some(Arc::clone(&v.samples));
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            None
        };

        let mut matched = false;
        for _attempt in 0..5 {
            stop_all();
            let Some(first) = wait_bgm_pcm() else { continue };
            handle_stop_sound(SoundType::Midi).unwrap();
            let Some(second) = wait_bgm_pcm() else { continue };
            assert!(Arc::ptr_eq(&first, &second), "second play of identical MIDI must hit LRU cache");
            matched = true;
            break;
        }
        assert!(matched, "async MIDI decode worker did not deliver cached voice in time");
        stop_all();
    }

    #[test]
    fn truncated_midi_two_byte_event_terminates_cleanly() {
        // Channel event 0xB0 (Control Change, 2 data bytes) with only 1 byte remaining
        // before trk_end previously looped forever without advancing trk_pos.
        let truncated_cc = [
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 0, 0, 1, 0, 96,
            b'M', b'T', b'r', b'k', 0, 0, 0, 3,
            0x00, 0xB0, 0x07,
        ];
        assert!(synthesize_midi(&truncated_cc).is_none());

        // Same check for 0xE0 (Pitch Bend) and 0xA0 (Poly Pressure) truncated at trk_end - 1.
        let truncated_pb = [
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 0, 0, 1, 0, 96,
            b'M', b'T', b'r', b'k', 0, 0, 0, 3,
            0x00, 0xE0, 0x40,
        ];
        assert!(synthesize_midi(&truncated_pb).is_none());
    }

    #[cfg(feature = "skymrp")]
    #[test]
    fn effective_sound_type_detects_midi_and_wav_magic_headers() {
        let midi = b"MThd\x00\x00\x00\x06\x00\x00\x00\x01\x00\x60";
        let wav = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        let amr = b"#!AMR\n\x3c\x00\x00\x00";
        let mp3_id3 = b"ID3\x03\x00\x00\x00\x00\x00\x00";
        let mp3_sync = [0xffu8, 0xfb, 0x90, 0x64, 0x00, 0x00];
        let raw_pcm = [0xffu8, 0xff, 0xfe, 0xff]; // [-1, -2] signed 16-bit LE PCM
        assert_eq!(effective_sound_type(SoundType::Mp3, midi), SoundType::Midi);
        assert_eq!(effective_sound_type(SoundType::Wav, midi), SoundType::Midi);
        assert_eq!(effective_sound_type(SoundType::Mp3, wav), SoundType::Wav);
        assert_eq!(effective_sound_type(SoundType::Wav, amr), SoundType::Amr);
        assert_eq!(effective_sound_type(SoundType::Pcm, mp3_id3), SoundType::Mp3);
        assert_eq!(effective_sound_type(SoundType::Wav, &mp3_sync), SoundType::Mp3);
        assert_eq!(effective_sound_type(SoundType::Pcm, &raw_pcm), SoundType::Pcm);
    }

    fn push_vlq(out: &mut Vec<u8>, mut v: u32) {
        let mut bytes = [0u8; 4];
        let mut n = 0usize;
        bytes[0] = (v & 0x7f) as u8;
        n += 1;
        v >>= 7;
        while v > 0 && n < 4 {
            bytes[n] = ((v & 0x7f) as u8) | 0x80;
            n += 1;
            v >>= 7;
        }
        for i in (0..n).rev() {
            out.push(bytes[i]);
        }
    }

    #[test]
    fn long_midi_beyond_20s_plays_fully_and_beyond_90s_never_piles_up_notes_at_tail() {
        // Build a 100-second MIDI (200 notes spaced every 0.5s at 120 BPM, 96 ticks/quarter).
        // Previously MAX_MIDI_SECS=20 clamped all 160 notes after 20s onto sample 480,000,
        // detonating them simultaneously at t=20.0s (peak_seen=30719).
        let mut trk = Vec::new();
        for i in 0..200u32 {
            let pitch = 60u8 + ((i % 12) as u8);
            push_vlq(&mut trk, 0);
            trk.extend_from_slice(&[0x90, pitch, 95]);
            push_vlq(&mut trk, 48); // 0.25s note on
            trk.extend_from_slice(&[0x80, pitch, 0]);
            push_vlq(&mut trk, 48); // 0.25s rest -> 0.5s per step = 100s total
            trk.extend_from_slice(&[0xb0, 0x07, 100]);
        }
        trk.extend_from_slice(&[0x00, 0xff, 0x2f, 0x00]);

        let mut midi = Vec::new();
        midi.extend_from_slice(b"MThd\x00\x00\x00\x06\x00\x00\x00\x01\x00\x60");
        midi.extend_from_slice(b"MTrk");
        midi.extend_from_slice(&(trk.len() as u32).to_be_bytes());
        midi.extend_from_slice(&trk);

        let mono = synthesize_midi_mono_cancellable(&midi, None).expect("100s MIDI should synthesize");
        // Capped cleanly at 90s (90 * 48,000 = 4,320,000 mono frames), well above old 20s limit.
        assert_eq!(mono.len(), MAX_MIDI_SECS * OUTPUT_SAMPLE_RATE as usize);
        assert_eq!(mono[0], 0);
        assert_eq!(*mono.last().unwrap(), 0, "loop tail must fade cleanly to 0");

        let early_peak = mono[..OUTPUT_SAMPLE_RATE as usize * 10]
            .iter()
            .map(|&s| (s as i32).abs())
            .max()
            .unwrap();
        let tail_peak = mono[mono.len() - OUTPUT_SAMPLE_RATE as usize * 2..]
            .iter()
            .map(|&s| (s as i32).abs())
            .max()
            .unwrap();
        assert!(
            tail_peak <= early_peak + 100,
            "notes past 90s must be dropped, never piled up at tail: early_peak={early_peak} tail_peak={tail_peak}"
        );
    }

    #[test]
    fn smf_format1_conductor_tempo_and_mid_track_tempo_change_sync_across_tracks() {
        // Format 1, 2 tracks, division = 100 ticks/quarter.
        // Track 0 sets tempo = 1,000,000 us/quarter (60 BPM -> 1s per 100 ticks),
        // then at tick 100 changes tempo to 500,000 us/quarter (120 BPM -> 0.5s per 100 ticks).
        // Track 1 has NO tempo events and plays a note from tick 100 to tick 200 (t = 1.0s .. 1.5s).
        let mut trk0 = Vec::new();
        trk0.extend_from_slice(&[0x00, 0xff, 0x51, 0x03, 0x0f, 0x42, 0x40]); // 1,000,000 us @ tick 0
        trk0.extend_from_slice(&[100, 0xff, 0x51, 0x03, 0x07, 0xa1, 0x20]);  // 500,000 us @ tick 100
        trk0.extend_from_slice(&[0x00, 0xff, 0x2f, 0x00]);

        let mut trk1 = Vec::new();
        trk1.extend_from_slice(&[100, 0x90, 69, 100]); // Note On @ tick 100 (must be t = 1.0s!)
        trk1.extend_from_slice(&[100, 0x80, 69, 0]);   // Note Off @ tick 200 (must be t = 1.5s!)
        trk1.extend_from_slice(&[0x00, 0xff, 0x2f, 0x00]);

        let mut midi = Vec::new();
        midi.extend_from_slice(b"MThd\x00\x00\x00\x06\x00\x01\x00\x02\x00\x64");
        midi.extend_from_slice(b"MTrk");
        midi.extend_from_slice(&(trk0.len() as u32).to_be_bytes());
        midi.extend_from_slice(&trk0);
        midi.extend_from_slice(b"MTrk");
        midi.extend_from_slice(&(trk1.len() as u32).to_be_bytes());
        midi.extend_from_slice(&trk1);

        let mono = synthesize_midi_mono_cancellable(&midi, None).expect("Format 1 MIDI");
        let sr = OUTPUT_SAMPLE_RATE as usize;
        // Total duration = 1.5s + 0.1s tail = 1.6s (76,800 frames).
        assert_eq!(mono.len(), (sr * 3 / 2) + (sr / 10));
        // Before 1.0s (first 47,500 samples) must be completely silent!
        assert!(
            mono[..sr - 500].iter().all(|&s| s == 0),
            "Track 1 must wait 1.0s using Track 0's 60 BPM tempo instead of 120 BPM default"
        );
        // Between 1.05s and 1.35s must be audible.
        let active_peak = mono[sr + 2400..sr + 16800]
            .iter()
            .map(|&s| (s as i32).abs())
            .max()
            .unwrap();
        assert!(active_peak > 1000, "expected audible note in [1.0s, 1.5s], got {active_peak}");
    }

    #[test]
    fn gm_channel10_percussion_and_cc7_volume_balance_cleanly() {
        // Unclosed GM Channel 10 (index 9) closed hi-hat (42) + bass drum (36) followed by 1s wait:
        // must decay completely within 150ms instead of droning as low sine tones to track end.
        let mut trk = Vec::new();
        trk.extend_from_slice(&[0x00, 0x99, 36, 110]); // Kick on ch 9 (no Note Off!)
        trk.extend_from_slice(&[0x00, 0x99, 42, 110]); // Closed hat on ch 9 (no Note Off!)
        trk.extend_from_slice(&[0x00, 0xb0, 0x07, 0x00]); // CC7 = 0 on ch 0 (muted!)
        trk.extend_from_slice(&[0x00, 0x90, 69, 127]); // Muted note on ch 0
        push_vlq(&mut trk, 192); // 1.0s @ 120 BPM (div=96)
        trk.extend_from_slice(&[0x80, 69, 0]);
        trk.extend_from_slice(&[0x00, 0xff, 0x2f, 0x00]);

        let mut midi = Vec::new();
        midi.extend_from_slice(b"MThd\x00\x00\x00\x06\x00\x00\x00\x01\x00\x60");
        midi.extend_from_slice(b"MTrk");
        midi.extend_from_slice(&(trk.len() as u32).to_be_bytes());
        midi.extend_from_slice(&trk);

        let mono = synthesize_midi_mono_cancellable(&midi, None).expect("drum MIDI");
        let sr = OUTPUT_SAMPLE_RATE as usize;
        let onset_peak = mono[..sr / 8].iter().map(|&s| (s as i32).abs()).max().unwrap();
        assert!(onset_peak > 300, "drum hit should be audible, got {onset_peak}");
        // After 150ms, both drums and the CC7=0 channel 0 note must be completely silent!
        assert!(
            mono[sr / 6..].iter().all(|&s| s == 0),
            "unclosed drum notes and CC7=0 notes must be silent after 150ms"
        );
    }

    #[test]
    fn compressed_amr_mp3_and_invalid_containers_never_fallback_to_raw_pcm_static() {
        let payloads: [&[u8]; 6] = [
            b"#!AMR\n\x3c\x55\xaa\x12\x34\x56\x78\x9a\xbc\xde",
            b"ID3\x03\x00\x00\x00\x00\x00\x10\xff\xfb\x90\x64\xaa\x55",
            &[0xff, 0xfb, 0x90, 0x64, 0xde, 0xad, 0xbe, 0xef, 0x12, 0x34, 0x56, 0x78],
            b"MMMD\x00\x00\x00\x10CNTI\xaa\xbb\xcc\xdd",
            b"v1.0.1\x01\x03$\r\xfe\x00\x11\x00\x00\x00",
            b"RIFF\x10\x00\x00\x00JUNK\xaa\xbb\xcc\xdd\xee\xff",
        ];
        for p in payloads {
            assert_eq!(p.len() % 2, 0, "even-length compressed payload");
            assert!(
                decode_wav_or_pcm(p).is_none(),
                "compressed/container header {:?} must never decode as raw PCM static",
                &p[..4]
            );
            assert!(decode_wav(p).is_none());
        }
    }

    #[test]
    fn alaw_ulaw_ms_adpcm_and_gzipped_wav_decode_cleanly() {
        // 1. G.711 u-law WAV (fmt = 7, mono, 8000 Hz, 4 bytes of 0xFF = silence 0)
        let mut ulaw_wav = Vec::new();
        ulaw_wav.extend_from_slice(b"RIFF\x28\x00\x00\x00WAVEfmt ");
        ulaw_wav.extend_from_slice(&16u32.to_le_bytes());
        ulaw_wav.extend_from_slice(&7u16.to_le_bytes()); // u-law
        ulaw_wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        ulaw_wav.extend_from_slice(&8000u32.to_le_bytes());
        ulaw_wav.extend_from_slice(&8000u32.to_le_bytes());
        ulaw_wav.extend_from_slice(&1u16.to_le_bytes());
        ulaw_wav.extend_from_slice(&8u16.to_le_bytes());
        ulaw_wav.extend_from_slice(b"data\x04\x00\x00\x00\xff\xff\xff\xff");
        let ulaw_pcm = decode_wav_or_pcm(&ulaw_wav).expect("u-law WAV");
        assert!(ulaw_pcm.iter().all(|&s| s == 0));

        // 2. G.711 A-law WAV (fmt = 6, mono, 8000 Hz) + gzip wrapper roundtrip!
        let mut alaw_wav = ulaw_wav.clone();
        alaw_wav[20..22].copy_from_slice(&6u16.to_le_bytes());
        alaw_wav[40..44].copy_from_slice(&[0xd5, 0x55, 0xaa, 0x2a]);
        let mut gz_enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz_enc, &alaw_wav).unwrap();
        let gz_wav = gz_enc.finish().unwrap();
        let alaw_pcm = decode_wav_or_pcm(&gz_wav).expect("gzipped A-law WAV");
        assert!(!alaw_pcm.is_empty());

        // 3. MS-ADPCM WAV (fmt = 2, mono, 11025 Hz, 1 block: predictor=0, delta=64, s1=1000, s2=900, 2 data bytes)
        let mut ms_wav = Vec::new();
        ms_wav.extend_from_slice(b"RIFF\x2d\x00\x00\x00WAVEfmt ");
        ms_wav.extend_from_slice(&16u32.to_le_bytes());
        ms_wav.extend_from_slice(&2u16.to_le_bytes()); // MS-ADPCM
        ms_wav.extend_from_slice(&1u16.to_le_bytes());
        ms_wav.extend_from_slice(&11025u32.to_le_bytes());
        ms_wav.extend_from_slice(&5600u32.to_le_bytes());
        ms_wav.extend_from_slice(&9u16.to_le_bytes()); // block_align = 9
        ms_wav.extend_from_slice(&4u16.to_le_bytes());
        ms_wav.extend_from_slice(b"data\x09\x00\x00\x00");
        ms_wav.push(0); // predictor index 0
        ms_wav.extend_from_slice(&64i16.to_le_bytes());
        ms_wav.extend_from_slice(&1000i16.to_le_bytes());
        ms_wav.extend_from_slice(&900i16.to_le_bytes());
        ms_wav.extend_from_slice(&[0x1f, 0x02]);
        let ms_pcm = decode_wav_or_pcm(&ms_wav).expect("MS-ADPCM WAV");
        assert!(!ms_pcm.is_empty());
    }

    #[cfg(feature = "skymrp")]
    #[test]
    fn declick_fade_out_eliminates_step_discontinuity_on_stop_sound() {
        let _guard = TEST_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        stop_all();
        set_audio_enabled(true);
        set_audio_volume(100);

        // Active BGM voice playing a steady +14,000 DC level so any hard cut would jump 14,000 -> 0 in 1 frame.
        if let Ok(mut g) = VOICES.lock() {
            let mut v = ActiveVoice::new_with_channels(
                true,
                1,
                Arc::new(vec![14000i16; 4096]),
                true,
                100,
            );
            v.cursor = 512; // Already audible on hardware
            g.push(v);
        }

        handle_stop_sound(SoundType::Midi).unwrap();
        assert_eq!(active_voice_count(), 0, "stopped BGM must immediately leave logical active count");

        let mut block = [0i16; 2048];
        render_audio_block(&mut block);
        // Frame 0 starts near +14,000 and ramps smoothly down to 0 over DECLICK_FADE_FRAMES (256 frames).
        assert!(block[0] > 13000, "fade-out must start from current amplitude, got {}", block[0]);
        assert_eq!(block[DECLICK_FADE_FRAMES as usize * 2], 0, "fade-out must reach exact 0");
        let mut prev = 14000i32;
        for pair in block[..DECLICK_FADE_FRAMES as usize * 2 + 4].chunks_exact(2) {
            let cur = pair[0] as i32;
            let step = (prev - cur).abs();
            assert!(
                step <= 100,
                "anti-click ramp must never have a large step jump: prev={prev} cur={cur} step={step}"
            );
            prev = cur;
        }
        stop_all();
    }

    #[test]
    fn real_tested_mrp_game_midis_synthesize_full_length_without_tail_blast() {
        // When the local game corpus is present, validate the exact 3 MRP games from run-1796530375605-0.log
        // whose >20s MIDIs previously truncated to 964,800 frames and blasted to peak_seen=30719.
        let games_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("dist/games");
        if !games_dir.is_dir() {
            return;
        }
        for (mrp_name, entry_name, min_expected_secs) in [
            ("中国象棋大师.mrp", "background.mid", 65usize),
            ("ＣＳ反恐特警.mrp", "background.mid", 25usize),
            ("gymls.mrp", "bg.mid", 40usize),
        ] {
            let mrp_path = games_dir.join(mrp_name);
            let Ok(data) = std::fs::read(&mrp_path) else { continue };
            if data.len() < 240 || &data[0..4] != b"MRPG" {
                continue;
            }
            let list_end = (u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize + 8).min(data.len());
            let mut pos = 240usize;
            let mut midi_raw: Option<Vec<u8>> = None;
            while pos + 16 <= list_end {
                let nlen = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + nlen + 12 > list_end {
                    break;
                }
                let name_bytes = &data[pos..pos + nlen];
                let end_nul = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
                let name = String::from_utf8_lossy(&name_bytes[..end_nul]);
                pos += nlen;
                let off = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
                let sz = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
                pos += 12;
                if name == entry_name && off + sz <= data.len() {
                    let slice = &data[off..off + sz];
                    midi_raw = maybe_gunzip_audio(slice).or_else(|| Some(slice.to_vec()));
                    break;
                }
            }
            let Some(midi_bytes) = midi_raw else { continue };
            let pcm = synthesize_midi_mono_cancellable(&midi_bytes, None)
                .unwrap_or_else(|| panic!("{mrp_name}:{entry_name} failed to synthesize"));
            let secs = pcm.len() / OUTPUT_SAMPLE_RATE as usize;
            let peak = pcm.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0);
            assert!(
                secs >= min_expected_secs,
                "{mrp_name}:{entry_name} must render full song (>= {min_expected_secs}s), got {secs}s ({} frames)",
                pcm.len()
            );
            assert!(
                peak > 1000 && peak <= 26_000,
                "{mrp_name}:{entry_name} peak must stay unclipped <= 26000 (was 30719!), got {peak}"
            );
            assert_eq!(pcm[0], 0, "{mrp_name} must start at 0");
            assert_eq!(*pcm.last().unwrap(), 0, "{mrp_name} must end at 0 for seamless looping");
        }
    }
}
