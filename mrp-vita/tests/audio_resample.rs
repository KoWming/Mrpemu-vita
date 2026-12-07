//! Targeted full-scale interpolation regressions; these tests never touch global
//! audio voices, callback registration, decoder workers, or output devices.
use mrp_vita_host::audio_player::{resample_to_output_stereo, OUTPUT_SAMPLE_RATE};

/// Preserve the production frame-count and 48.16 stepping policy, but calculate
/// the interpolation product in i64 so every legal i16 endpoint is representable.
fn reference_resample(src: &[i16], rate: u32, channels: usize) -> Vec<i16> {
    let frames_in = src.len() / channels;
    let output_rate = u64::from(OUTPUT_SAMPLE_RATE);
    let frames_out = ((frames_in as u64 * output_rate + u64::from(rate) / 2)
        / u64::from(rate)) as usize;
    let step = (u64::from(rate) << 16) / output_rate;
    let mut pos = 0u64;
    let mut out = Vec::with_capacity(frames_out * 2);
    for _ in 0..frames_out {
        let frame = ((pos >> 16) as usize).min(frames_in - 1);
        let next = (frame + 1).min(frames_in - 1);
        let frac = (pos & 0xffff) as i64;
        for output_channel in 0..2 {
            let channel = if channels == 1 { 0 } else { output_channel };
            let a = i64::from(src[frame * channels + channel]);
            let b = i64::from(src[next * channels + channel]);
            let interpolated = a + (((b - a) * frac) >> 16);
            assert!(interpolated >= i64::from(i16::MIN));
            assert!(interpolated <= i64::from(i16::MAX));
            out.push(interpolated as i16);
        }
        pos += step;
    }
    out
}

fn assert_full_scale_matches_reference(rate: u32, channels: usize) {
    let mono = [i16::MIN, i16::MAX, i16::MIN, 30_000, -30_000, i16::MAX,
        i16::MIN, i16::MAX, 0, i16::MIN, i16::MAX, i16::MIN];
    let source = if channels == 1 {
        mono.to_vec()
    } else {
        mono.iter().flat_map(|&left| [left, left.saturating_neg()]).collect()
    };
    let expected = reference_resample(&source, rate, channels);
    let actual = resample_to_output_stereo(&source, rate, channels as u32);
    assert_eq!(actual, expected, "{rate} Hz/{channels} channels full-scale interpolation");
}

#[test]
fn full_scale_mono_16000_matches_wide_reference() {
    assert_full_scale_matches_reference(16_000, 1);
}

#[test]
fn full_scale_stereo_16000_matches_wide_reference() {
    assert_full_scale_matches_reference(16_000, 2);
}

#[test]
fn full_scale_mono_44100_matches_wide_reference() {
    assert_full_scale_matches_reference(44_100, 1);
}

#[test]
fn full_scale_stereo_44100_matches_wide_reference() {
    assert_full_scale_matches_reference(44_100, 2);
}
