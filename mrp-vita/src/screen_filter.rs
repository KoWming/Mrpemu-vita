//! Official MopO APK (`libMrpoid_V2034`) 5-mode display filter engine:
//! - `None` (`normal.shader` / 无): unmodified frame with smooth hardware scaling
//! - `Hd` (`hd.shader` / 高清): exact 2× edge-directed smoothing + micro-sharpening
//! - `Lcd` (`lcd3x.shader` / 液晶): true multiplicative physical-viewport 2D TFT-LCD RGB subpixel & scanline matrix
//! - `Retro` (`retro.shader` / 复古): exact BT.601 luminance monochrome via 64K RGB565 LUT
//! - `Texture` (`texture.shader` / 质感): ghost-free warm matte film tone curve + fine paper-grain/vignette overlay

use std::sync::OnceLock;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ScreenFilter {
    #[default]
    None = 0,
    Hd = 1,
    Lcd = 2,
    Retro = 3,
    Texture = 4,
}

impl ScreenFilter {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Hd,
        Self::Lcd,
        Self::Retro,
        Self::Texture,
    ];

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Hd,
            2 => Self::Lcd,
            3 => Self::Retro,
            4 => Self::Texture,
            _ => Self::None,
        }
    }

    /// Parse canonical or legacy filter values (`"linear"` / `"point"` / `"normal"` map to `None`).
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hd" | "高清" => Self::Hd,
            "lcd" | "lcd3x" | "液晶" => Self::Lcd,
            "retro" | "复古" => Self::Retro,
            "texture" | "质感" => Self::Texture,
            _ => Self::None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Hd => "hd",
            Self::Lcd => "lcd",
            Self::Retro => "retro",
            Self::Texture => "texture",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::None => "无",
            Self::Hd => "高清",
            Self::Lcd => "液晶",
            Self::Retro => "复古",
            Self::Texture => "质感",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::None => Self::Hd,
            Self::Hd => Self::Lcd,
            Self::Lcd => Self::Retro,
            Self::Retro => Self::Texture,
            Self::Texture => Self::None,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::None => Self::Texture,
            Self::Hd => Self::None,
            Self::Lcd => Self::Hd,
            Self::Retro => Self::Lcd,
            Self::Texture => Self::Retro,
        }
    }

    /// LCD mode renders at exact 1:1 physical viewport pixels (`POINT` sampling) so every
    /// RGB subpixel column and scanline gap aligns razor-sharply with zero moiré.
    pub const fn uses_point_sampling(self) -> bool {
        matches!(self, Self::Lcd)
    }

    /// Whether this mode draws a pre-baked RGBA8888 GPU overlay over the game viewport.
    pub const fn has_overlay(self) -> bool {
        matches!(self, Self::Texture)
    }
}

#[inline(always)]
fn unpack_rgb565(p: u16) -> (i32, i32, i32) {
    let r5 = ((p >> 11) & 0x1f) as i32;
    let g6 = ((p >> 5) & 0x3f) as i32;
    let b5 = (p & 0x1f) as i32;
    ((r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2))
}

#[inline(always)]
fn pack_rgb565(r: i32, g: i32, b: i32) -> u16 {
    let r = r.clamp(0, 255) as u16;
    let g = g.clamp(0, 255) as u16;
    let b = b.clamp(0, 255) as u16;
    ((r & 0xf8) << 8) | ((g & 0xfc) << 3) | (b >> 3)
}

fn retro_lut() -> &'static [u16; 65536] {
    static LUT: OnceLock<Box<[u16; 65536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = vec![0u16; 65536].into_boxed_slice();
        for (i, slot) in table.iter_mut().enumerate() {
            let (r, g, b) = unpack_rgb565(i as u16);
            // Exact `retro.shader` weights: dot(rgb, vec3(0.299, 0.587, 0.114))
            let y = (r * 299 + g * 587 + b * 114 + 500) / 1000;
            *slot = pack_rgb565(y, y, y);
        }
        table.try_into().expect("exact 65536 entries")
    })
}

fn texture_tone_lut() -> &'static [u16; 65536] {
    static LUT: OnceLock<Box<[u16; 65536]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = vec![0u16; 65536].into_boxed_slice();
        for (i, slot) in table.iter_mut().enumerate() {
            let (r, g, b) = unpack_rgb565(i as u16);
            // Subtle warm matte film tone curve (gentle S-curve contrast + warm highlight tint)
            let curve = |v: i32| -> i32 {
                let centered = v - 128;
                (128 + (centered * 276) / 256).clamp(0, 255)
            };
            let wr = (curve(r) * 262 + 128) >> 8;
            let wg = (curve(g) * 250 + 128) >> 8;
            let wb = (curve(b) * 236 + 128) >> 8;
            *slot = pack_rgb565(wr, wg, wb);
        }
        table.try_into().expect("exact 65536 entries")
    })
}

/// Apply `retro.shader` (`0.299R + 0.587G + 0.114B` monochrome) via a precomputed 64K LUT.
pub fn apply_retro_rgb565(src: &[u16], dst: &mut [u16]) {
    debug_assert_eq!(src.len(), dst.len());
    let lut = retro_lut();
    for (&px, out) in src.iter().zip(dst.iter_mut()) {
        *out = lut[px as usize];
    }
}

/// Apply `Texture` (质感) warm matte film tone curve via 64K RGB565 LUT.
/// Pure single-frame spatial processing (zero temporal frame-history ghosting when moving cursors,
/// matching official `libMrpoid_V2034` where `historyTexture` is unbound).
pub fn apply_texture_rgb565(src: &[u16], dst: &mut [u16]) {
    debug_assert_eq!(src.len(), dst.len());
    let lut = texture_tone_lut();
    for (&px, out) in src.iter().zip(dst.iter_mut()) {
        *out = lut[px as usize];
    }
}

/// L1-cache-resident per-channel multiplicative LUTs for the 3×3 physical-viewport `lcd3x` matrix.
/// Pre-shifted into RGB565 bit positions so each pixel only needs 3 lookups + 2 bitwise ORs.
struct LcdMatrixLuts {
    r: [[[u16; 32]; 3]; 3],
    g: [[[u16; 64]; 3]; 3],
    b: [[[u16; 32]; 3]; 3],
}

fn lcd_matrix_luts() -> &'static LcdMatrixLuts {
    static LUTS: OnceLock<LcdMatrixLuts> = OnceLock::new();
    LUTS.get_or_init(|| {
        // Vertical scanline profile per 3-row LCD cell (bright body + crisp row-2 LCD gap).
        const Y_MULTS: [f32; 3] = [1.00, 0.95, 0.80];
        // Horizontal 120°-phase RGB subpixel triad matching `lcd3x.shader`, with subtle col-2
        // cell boundary so neutral whites display a crisp square TFT dot-matrix grid with zero tint.
        const COL_RGB_MULTS: [[f32; 3]; 3] = [
            [1.00, 0.95, 0.84],
            [0.84, 1.00, 0.95],
            [0.86, 0.78, 0.88],
        ];
        let mut r = [[[0u16; 32]; 3]; 3];
        let mut g = [[[0u16; 64]; 3]; 3];
        let mut b = [[[0u16; 32]; 3]; 3];
        for row in 0..3 {
            let yf = Y_MULTS[row];
            for col in 0..3 {
                let rg = yf * COL_RGB_MULTS[col][0];
                let gg = yf * COL_RGB_MULTS[col][1];
                let bg = yf * COL_RGB_MULTS[col][2];
                for v in 0..32 {
                    let ro = ((v as f32) * rg).round().clamp(0.0, 31.0) as u16;
                    let bo = ((v as f32) * bg).round().clamp(0.0, 31.0) as u16;
                    r[row][col][v] = ro << 11;
                    b[row][col][v] = bo;
                }
                for v in 0..64 {
                    let go = ((v as f32) * gg).round().clamp(0.0, 63.0) as u16;
                    g[row][col][v] = go << 5;
                }
            }
        }
        LcdMatrixLuts { r, g, b }
    })
}

/// Render official `lcd3x.shader`-style true multiplicative RGB subpixel & 2D dot-matrix LCD grid
/// directly at physical viewport dimensions (`dst_w × dst_h`), preserving pitch-black pixels and
/// vivid colors with zero moiré on 960×544 displays.
pub fn apply_lcd_viewport_rgb565(
    src: &[u16],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    dst: &mut [u16],
) {
    debug_assert_eq!(src.len(), src_w * src_h);
    debug_assert_eq!(dst.len(), dst_w * dst_h);
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    let luts = lcd_matrix_luts();
    // Precompute nearest-neighbor source X coordinate per destination column (avoids division in inner loop).
    let mut x_map = [0u16; 960];
    let x_slice = if dst_w <= x_map.len() {
        for (px, slot) in x_map[..dst_w].iter_mut().enumerate() {
            *slot = ((px * src_w) / dst_w).min(src_w - 1) as u16;
        }
        &x_map[..dst_w]
    } else {
        // Fallback unreachable on Vita (viewport clamped <= 960), handled safely anyway.
        return;
    };

    for py in 0..dst_h {
        let sy = ((py * src_h) / dst_h).min(src_h - 1);
        let src_row = &src[sy * src_w..(sy + 1) * src_w];
        let dst_row = &mut dst[py * dst_w..(py + 1) * dst_w];
        let row_phase = py % 3;
        let r0 = &luts.r[row_phase][0];
        let g0 = &luts.g[row_phase][0];
        let b0 = &luts.b[row_phase][0];
        let r1 = &luts.r[row_phase][1];
        let g1 = &luts.g[row_phase][1];
        let b1 = &luts.b[row_phase][1];
        let r2 = &luts.r[row_phase][2];
        let g2 = &luts.g[row_phase][2];
        let b2 = &luts.b[row_phase][2];

        let mut chunks_dst = dst_row.chunks_exact_mut(3);
        let mut chunks_x = x_slice.chunks_exact(3);
        for (out3, sx3) in (&mut chunks_dst).zip(&mut chunks_x) {
            let p0 = src_row[sx3[0] as usize];
            out3[0] = r0[(p0 >> 11) as usize]
                | g0[((p0 >> 5) & 0x3f) as usize]
                | b0[(p0 & 0x1f) as usize];

            let p1 = src_row[sx3[1] as usize];
            out3[1] = r1[(p1 >> 11) as usize]
                | g1[((p1 >> 5) & 0x3f) as usize]
                | b1[(p1 & 0x1f) as usize];

            let p2 = src_row[sx3[2] as usize];
            out3[2] = r2[(p2 >> 11) as usize]
                | g2[((p2 >> 5) & 0x3f) as usize]
                | b2[(p2 & 0x1f) as usize];
        }
        let rem_dst = chunks_dst.into_remainder();
        let rem_x = chunks_x.remainder();
        for (col, (out, &sx)) in rem_dst.iter_mut().zip(rem_x.iter()).enumerate() {
            let p = src_row[sx as usize];
            *out = luts.r[row_phase][col][(p >> 11) as usize]
                | luts.g[row_phase][col][((p >> 5) & 0x3f) as usize]
                | luts.b[row_phase][col][(p & 0x1f) as usize];
        }
    }
}

/// Exact integer-scaled implementation of one 2× quadrant of official `hd.shader`
/// (`mx=0.325, k=-0.250, max_w=0.25, min_w=-0.05, lum_add=0.25`, `dg1=0.5/size`, `filter=nearest`).
#[inline(always)]
fn hd_quadrant(e: u16, h: u16, v: u16, d: u16) -> u16 {
    if ((h ^ e) | (v ^ e) | (d ^ e)) == 0 {
        return e;
    }
    let (er, eg, eb) = unpack_rgb565(e);
    let (hr, hg, hb) = unpack_rgb565(h);
    let (vr, vg, vb) = unpack_rgb565(v);
    let (dr, dg, db) = unpack_rgb565(d);

    let md1 = (dr - er).abs() + (dg - eg).abs() + (db - eb).abs();
    let md2 = (hr - vr).abs() + (hg - vg).abs() + (hb - vb).abs();
    let dh = (hr - er).abs() + (hg - eg).abs() + (hb - eb).abs();
    let dv = (vr - er).abs() + (vg - eg).abs() + (vb - eb).abs();

    let w2 = dh * md1;
    let w3 = md1 * md2;
    let w4 = dv * md1;
    let t1 = w3;
    let t2 = w2 + w4;
    let ww = t1.max(t2) + 65; // 0.001 * 255^2 ≈ 65
    let denom = t1 + t2 + ww;
    let we = w3 + ww;
    let half = denom >> 1;

    let cr = (w2 * vr + w4 * hr + we * er + half) / denom;
    let cg = (w2 * vg + w4 * hg + we * eg + half) / denom;
    let cb = (w2 * vb + w4 * hb + we * eb + half) / denom;

    // Cross smoothing / micro-sharpening pass (`hd.shader` lines 71–79)
    let sum_c = cr + cg + cb;
    let sum_e = er + eg + eb;
    let sum_v = vr + vg + vb;
    let sum_h = hr + hg + hb;

    let den1 = 12 * (sum_v + sum_e + sum_c) + 6375;
    let den2 = 12 * (sum_h + sum_e + sum_c) + 6375;

    let diff_cv = (cr - vr).abs() + (cg - vg).abs() + (cb - vb).abs();
    let diff_ce = (cr - er).abs() + (cg - eg).abs() + (cb - eb).abs();
    let diff_ch = (cr - hr).abs() + (cg - hg).abs() + (cb - hb).abs();

    let sw_v = (83 - (6400 * diff_cv) / den1).clamp(-13, 64);
    let sw_e1 = (83 - (6400 * diff_ce) / den1).clamp(-13, 64);
    let sw_h = (83 - (6400 * diff_ch) / den2).clamp(-13, 64);
    let sw_e2 = (83 - (6400 * diff_ce) / den2).clamp(-13, 64);
    let sw_e = sw_e1 + sw_e2;
    let sw_c = 256 - sw_v - sw_h - sw_e;

    let out_r = (sw_v * vr + sw_h * hr + sw_e * er + sw_c * cr + 128) >> 8;
    let out_g = (sw_v * vg + sw_h * hg + sw_e * eg + sw_c * cg + 128) >> 8;
    let out_b = (sw_v * vb + sw_h * hb + sw_e * eb + sw_c * cb + 128) >> 8;
    pack_rgb565(out_r, out_g, out_b)
}

/// Apply official `hd.shader` at 2× (`w×h` -> `2w×2h`) with a fast flat-neighborhood bypass.
pub fn apply_hd_2x_rgb565(src: &[u16], w: usize, h: usize, dst: &mut [u16]) {
    debug_assert_eq!(src.len(), w * h);
    debug_assert_eq!(dst.len(), w * 2 * h * 2);
    if w == 0 || h == 0 {
        return;
    }
    let out_w = w * 2;
    for y in 0..h {
        let y_prev = y.saturating_sub(1);
        let y_next = (y + 1).min(h - 1);
        let row_prev = &src[y_prev * w..(y_prev + 1) * w];
        let row_curr = &src[y * w..(y + 1) * w];
        let row_next = &src[y_next * w..(y_next + 1) * w];

        let (top_half, bot_half) = dst[y * 2 * out_w..(y * 2 + 2) * out_w].split_at_mut(out_w);
        for x in 0..w {
            let x_prev = x.saturating_sub(1);
            let x_next = (x + 1).min(w - 1);

            let e = row_curr[x];
            let n = row_prev[x];
            let s = row_next[x];
            let l = row_curr[x_prev];
            let r = row_curr[x_next];
            let nw = row_prev[x_prev];
            let ne = row_prev[x_next];
            let sw = row_next[x_prev];
            let se = row_next[x_next];

            let ox = x * 2;
            if ((n ^ e) | (s ^ e) | (l ^ e) | (r ^ e) | (nw ^ e) | (ne ^ e) | (sw ^ e) | (se ^ e)) == 0 {
                top_half[ox] = e;
                top_half[ox + 1] = e;
                bot_half[ox] = e;
                bot_half[ox + 1] = e;
            } else {
                top_half[ox] = hd_quadrant(e, l, n, nw);
                top_half[ox + 1] = hd_quadrant(e, r, n, ne);
                bot_half[ox] = hd_quadrant(e, l, s, sw);
                bot_half[ox + 1] = hd_quadrant(e, r, s, se);
            }
        }
    }
}

/// Generate a physical-viewport RGBA8888 (`[R, G, B, A]`) matte paper-grain + soft vignette
/// overlay for `Texture` (质感) mode. Kept finely balanced so black UI text retains high contrast
/// while adding tactile matte paper depth and soft warm corners.
pub fn generate_texture_overlay_rgba(w: u32, h: u32) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
    let mut out = vec![0u8; w * h * 4];
    let inv_w = if w > 1 { 2.0 / (w as f32 - 1.0) } else { 0.0 };
    let inv_h = if h > 1 { 2.0 / (h as f32 - 1.0) } else { 0.0 };
    for py in 0..h {
        let ny = py as f32 * inv_h - 1.0;
        let ny2 = ny * ny;
        let row_off = py * w * 4;
        for px in 0..w {
            let nx = px as f32 * inv_w - 1.0;
            let dist2 = (nx * nx + ny2) * 0.5; // 0 at center, 1 at corners
            // Deterministic fine paper micro-grain + subtle linen cross-weave
            let mut hval = (px as u32).wrapping_mul(374_761_393)
                ^ (py as u32).wrapping_mul(668_265_263);
            hval = (hval ^ (hval >> 13)).wrapping_mul(1_274_126_177);
            let grain = ((hval >> 24) & 0xff) as i32; // 0..255
            let weave = if ((px ^ py) & 1) == 0 { 3 } else { -3 };
            let vig_alpha = (dist2 * dist2 * 40.0).clamp(0.0, 44.0) as i32;

            let idx = row_off + px * 4;
            if vig_alpha > 10 {
                // Soft warm-dark corner vignette
                let a = (vig_alpha + ((grain - 128) >> 5)).clamp(0, 52) as u8;
                out[idx] = 24;
                out[idx + 1] = 19;
                out[idx + 2] = 14;
                out[idx + 3] = a;
            } else {
                // Crisp subtle tactile grain (low alpha preserves sharp black text & rich colors)
                let delta = (grain - 128) / 22 + weave;
                if delta >= 0 {
                    out[idx] = 246;
                    out[idx + 1] = 236;
                    out[idx + 2] = 216;
                    out[idx + 3] = (delta + 2).clamp(0, 14) as u8;
                } else {
                    out[idx] = 22;
                    out[idx + 1] = 17;
                    out[idx + 2] = 12;
                    out[idx + 3] = (-delta + 2).clamp(0, 15) as u8;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_filter_parses_official_and_legacy_values() {
        assert_eq!(ScreenFilter::from_str_lossy("none"), ScreenFilter::None);
        assert_eq!(ScreenFilter::from_str_lossy("linear"), ScreenFilter::None);
        assert_eq!(ScreenFilter::from_str_lossy("point"), ScreenFilter::None);
        assert_eq!(ScreenFilter::from_str_lossy("normal"), ScreenFilter::None);
        assert_eq!(ScreenFilter::from_str_lossy("无"), ScreenFilter::None);
        assert_eq!(ScreenFilter::from_str_lossy("hd"), ScreenFilter::Hd);
        assert_eq!(ScreenFilter::from_str_lossy("高清"), ScreenFilter::Hd);
        assert_eq!(ScreenFilter::from_str_lossy("lcd"), ScreenFilter::Lcd);
        assert_eq!(ScreenFilter::from_str_lossy("lcd3x"), ScreenFilter::Lcd);
        assert_eq!(ScreenFilter::from_str_lossy("液晶"), ScreenFilter::Lcd);
        assert_eq!(ScreenFilter::from_str_lossy("retro"), ScreenFilter::Retro);
        assert_eq!(ScreenFilter::from_str_lossy("复古"), ScreenFilter::Retro);
        assert_eq!(ScreenFilter::from_str_lossy("texture"), ScreenFilter::Texture);
        assert_eq!(ScreenFilter::from_str_lossy("质感"), ScreenFilter::Texture);

        // Full cycle order matches official APK: 无 -> 高清 -> 液晶 -> 复古 -> 质感 -> 无
        let mut f = ScreenFilter::None;
        let mut labels = Vec::new();
        for _ in 0..5 {
            labels.push(f.label_zh());
            f = f.next();
        }
        assert_eq!(labels, vec!["无", "高清", "液晶", "复古", "质感"]);
        assert_eq!(f, ScreenFilter::None);
        assert_eq!(f.prev(), ScreenFilter::Texture);
    }

    #[test]
    fn retro_filter_converts_primaries_to_bt601_grayscale() {
        let red = pack_rgb565(255, 0, 0);
        let green = pack_rgb565(0, 255, 0);
        let blue = pack_rgb565(0, 0, 255);
        let white = pack_rgb565(255, 255, 255);
        let black = pack_rgb565(0, 0, 0);
        let src = [red, green, blue, white, black];
        let mut dst = [0u16; 5];
        apply_retro_rgb565(&src, &mut dst);

        let luma_r = unpack_rgb565(dst[0]);
        let luma_g = unpack_rgb565(dst[1]);
        let luma_b = unpack_rgb565(dst[2]);
        // Each output pixel must be neutral gray (R≈G≈B within RGB565 quantization)
        for &(r, g, b) in &[luma_r, luma_g, luma_b] {
            assert!((r - b).abs() <= 4 && (r - g).abs() <= 8, "not gray: ({r},{g},{b})");
        }
        // Green luminance (~150) > Red luminance (~76) > Blue luminance (~29)
        assert!(luma_g.1 > luma_r.1 && luma_r.1 > luma_b.1);
        assert_eq!(dst[3], white);
        assert_eq!(dst[4], black);
    }

    #[test]
    fn hd_2x_preserves_flat_blocks_and_smooths_diagonal_edges() {
        // 4×4 diagonal white-on-black edge
        let b = pack_rgb565(0, 0, 0);
        let w = pack_rgb565(255, 255, 255);
        let src = [
            w, w, b, b,
            w, b, b, b,
            b, b, b, b,
            b, b, b, b,
        ];
        let mut dst = vec![0u16; 8 * 8];
        apply_hd_2x_rgb565(&src, 4, 4, &mut dst);

        // Flat black corner (3,3) stays pure black across all 4 subpixels
        assert_eq!(dst[6 * 8 + 6], b);
        assert_eq!(dst[6 * 8 + 7], b);
        assert_eq!(dst[7 * 8 + 6], b);
        assert_eq!(dst[7 * 8 + 7], b);

        // Diagonal corner subpixel at (x=1, y=1) top-left (dst[2*8 + 2]) touches N=w, W=w, NW=w
        // so `hd.shader` smooths the staircase into an intermediate bright gray!
        let diag_px = unpack_rgb565(dst[2 * 8 + 2]);
        assert!(diag_px.1 > 60 && diag_px.1 < 240, "expected smoothed diagonal, got {diag_px:?}");
    }

    #[test]
    fn texture_filter_is_ghost_free_and_applies_warm_matte_tone() {
        let black = pack_rgb565(0, 0, 0);
        let white = pack_rgb565(255, 255, 255);
        let mid = pack_rgb565(128, 128, 128);
        let src = [black, mid, white];
        let mut dst = [0u16; 3];
        apply_texture_rgb565(&src, &mut dst);
        // Pure black stays pure black (zero haze/ghosting)
        assert_eq!(dst[0], black);
        // Mid-gray and white get subtle warm matte tone (r >= g >= b)
        let (mr, mg, mb) = unpack_rgb565(dst[1]);
        assert!(mr >= mg && mg >= mb, "expected warm mid-tone, got ({mr},{mg},{mb})");
        let (wr, wg, wb) = unpack_rgb565(dst[2]);
        assert!(wr >= wg && wg >= wb && wr >= 248, "expected crisp warm white, got ({wr},{wg},{wb})");
    }

    #[test]
    fn lcd_viewport_matrix_preserves_black_and_modulates_rgb_triads() {
        let black = pack_rgb565(0, 0, 0);
        let white = pack_rgb565(255, 255, 255);
        // 4×4 source: left half black, right half white -> rendered to 13×11 (odd dims test remainder loop)
        let src = [
            black, black, white, white,
            black, black, white, white,
            black, black, white, white,
            black, black, white, white,
        ];
        let mut dst = vec![0u16; 13 * 11];
        apply_lcd_viewport_rgb565(&src, 4, 4, 13, 11, &mut dst);

        // Black region stays 100% pitch black (true multiplicative, zero alpha lift)
        for py in 0..11 {
            for px in 0..6 {
                assert_eq!(dst[py * 13 + px], black, "black pixel lifted at ({px},{py})");
            }
        }
        // White region at row 0 exhibits 120° RGB subpixel triad differences across cols 9, 10, 11 (phases 0, 1, 2)
        let c0 = unpack_rgb565(dst[9]);
        let c1 = unpack_rgb565(dst[10]);
        let c2 = unpack_rgb565(dst[11]);
        assert!(c0.0 > c0.2, "col 0 must emphasize R over B, got {c0:?}");
        assert!(c1.1 > c1.0, "col 1 must emphasize G over R, got {c1:?}");
        assert!(c2.2 > c2.1, "col 2 must emphasize B over G, got {c2:?}");
        // Row 2 scanline gap is strictly darker than row 0
        let r0 = unpack_rgb565(dst[9]);
        let r2 = unpack_rgb565(dst[2 * 13 + 9]);
        assert!(r2.0 < r0.0 && r2.1 < r0.1 && r2.2 < r0.2, "row 2 scanline must darken: r0={r0:?} r2={r2:?}");
    }

    #[test]
    fn texture_overlay_generates_exact_dimensions_with_nonzero_effect() {
        let tex = generate_texture_overlay_rgba(16, 16);
        assert_eq!(tex.len(), 16 * 16 * 4);
        assert!(tex.chunks_exact(4).any(|px| px[3] > 0));
        // Center pixels keep subtle alpha so text stays razor sharp
        let center = &tex[(8 * 16 + 8) * 4..(8 * 16 + 9) * 4];
        assert!(center[3] <= 16, "center grain alpha too heavy: {}", center[3]);
    }
}
