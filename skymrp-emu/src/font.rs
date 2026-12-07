/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::fs::{Fs, GuestPath};
use crate::mem::{ConstPtr, Memory, MutPtr};
use crate::Environment;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

const FONT_12_PATH: &str = "/mythroad/system/gb12.uc2";
const FONT_16_PATH: &str = "/mythroad/system/gb16.uc2";
const FONT_BITMAP_BUF_LEN: u32 = 64;
const FONT_CACHE_MAX_ENTRIES: usize = 4;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct FontCacheKey {
    path: PathBuf,
    pixel_size: u32,
    file_len: u64,
    modified: Option<SystemTime>,
}

#[derive(Default)]
struct FontCacheState {
    entries: HashMap<FontCacheKey, (Arc<BitmapFont>, u64)>,
    access_seq: u64,
}

static FONT_CACHE: OnceLock<Mutex<FontCacheState>> = OnceLock::new();

fn font_cache() -> &'static Mutex<FontCacheState> {
    FONT_CACHE.get_or_init(|| Mutex::new(FontCacheState::default()))
}

fn font_cache_get(key: &FontCacheKey) -> Option<Arc<BitmapFont>> {
    let mut state = font_cache().lock().unwrap_or_else(|e| e.into_inner());
    state.access_seq = state.access_seq.wrapping_add(1);
    let seq = state.access_seq;
    if let Some((font, last_used)) = state.entries.get_mut(key) {
        *last_used = seq;
        return Some(Arc::clone(font));
    }
    None
}

fn font_cache_insert(key: FontCacheKey, font: Arc<BitmapFont>) {
    let mut state = font_cache().lock().unwrap_or_else(|e| e.into_inner());
    // Evict stale revisions of the same (path, pixel_size) before checking capacity.
    state
        .entries
        .retain(|k, _| !(k.path == key.path && k.pixel_size == key.pixel_size && k != &key));
    if !state.entries.contains_key(&key) && state.entries.len() >= FONT_CACHE_MAX_ENTRIES {
        if let Some(lru_key) = state
            .entries
            .iter()
            .min_by_key(|(_, (_, seq))| *seq)
            .map(|(k, _)| k.clone())
        {
            state.entries.remove(&lru_key);
        }
    }
    state.access_seq = state.access_seq.wrapping_add(1);
    let seq = state.access_seq;
    state.entries.insert(key, (font, seq));
}

struct BitmapFont {
    data: Vec<u8>,
    cell_size: u32,
    variable_width_row_stride: u32,
    /// Pre-packed ASCII (0..128) bitmaps (9 B for 12px, 16 B for 16px) so ASCII
    /// glyph lookups skip per-pixel bit-repacking loops.
    ascii_packed: [[u8; 16]; 128],
    ascii_valid: [bool; 128],
    ascii_packed_len: usize,
}

impl BitmapFont {
    fn new(data: Vec<u8>, cell_size: u32, variable_width_row_stride: u32) -> Self {
        let width = cell_size / 2;
        let height = cell_size;
        let glyph_len = Font::glyph_bitmap_len(cell_size);
        let packed_len = ((width * height).div_ceil(8) as usize).min(16);
        let mut ascii_packed = [[0u8; 16]; 128];
        let mut ascii_valid = [false; 128];
        for ch in 0u32..128 {
            let offset = ch.saturating_mul(glyph_len);
            let end = offset.saturating_add(glyph_len);
            if (end as usize) > data.len() {
                continue;
            }
            let source = &data[offset as usize..end as usize];
            let dst = &mut ascii_packed[ch as usize][..packed_len];
            if variable_width_row_stride == width && source.len() >= packed_len {
                dst.copy_from_slice(&source[..packed_len]);
            } else {
                for y in 0..height {
                    for x in 0..width {
                        if Font::glyph_bit(source, variable_width_row_stride, x, y) {
                            Font::set_glyph_bit(dst, width, x, y);
                        }
                    }
                }
            }
            ascii_valid[ch as usize] = true;
        }
        Self {
            data,
            cell_size,
            variable_width_row_stride,
            ascii_packed,
            ascii_valid,
            ascii_packed_len: packed_len,
        }
    }
}

pub(crate) struct GlyphBitmap {
    pub(crate) width: u32,
    pub(crate) height: u32,
    bits: [u8; FONT_BITMAP_BUF_LEN as usize],
    len: usize,
}

impl GlyphBitmap {
    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bits[..self.len]
    }
}

#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FontSize {
    Small,
    Medium,
    Big,
}

impl FontSize {
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "small" => Ok(Self::Small),
            "medium" => Ok(Self::Medium),
            "big" => Ok(Self::Big),
            _ => Err("Invalid font size, expected small, medium, or big".to_string()),
        }
    }

    fn from_mythroad_font_size(font_size: u16) -> Self {
        match font_size {
            0 => Self::Small,
            1 => Self::Medium,
            _ => Self::Big,
        }
    }

    fn pixel_size(self) -> u32 {
        match self {
            Self::Small => 12,
            Self::Medium => 16,
            Self::Big => 16,
        }
    }
}

const UNICODE_GLYPH_CACHE_SLOTS: usize = 256;

#[derive(Clone, Copy)]
struct CachedGlyphSlot {
    tag: u32,
    width: u8,
    height: u8,
    len: u8,
    bits: [u8; 32],
}

impl Default for CachedGlyphSlot {
    fn default() -> Self {
        Self {
            tag: u32::MAX,
            width: 0,
            height: 0,
            len: 0,
            bits: [0u8; 32],
        }
    }
}

pub struct Font {
    font12: Option<Arc<BitmapFont>>,
    font16: Option<Arc<BitmapFont>>,
    font12_missing: bool,
    font16_missing: bool,
    current_pixel_size: u32,
    bitmap_buf: MutPtr<u8>,
    glyph_cache: Box<[CachedGlyphSlot; UNICODE_GLYPH_CACHE_SLOTS]>,
}

impl Font {
    pub fn new(mem: &mut Memory) -> Self {
        Self {
            font12: None,
            font16: None,
            font12_missing: false,
            font16_missing: false,
            current_pixel_size: FontSize::Medium.pixel_size(),
            bitmap_buf: mem.calloc(FONT_BITMAP_BUF_LEN).cast(),
            glyph_cache: Box::new([CachedGlyphSlot::default(); UNICODE_GLYPH_CACHE_SLOTS]),
        }
    }

    fn glyph_bitmap_len(pixel_size: u32) -> u32 {
        (pixel_size * pixel_size).div_ceil(8)
    }

    fn font_cache_for_pixel_size(
        &mut self,
        pixel_size: u32,
    ) -> (&mut Option<Arc<BitmapFont>>, &mut bool, &'static str) {
        match pixel_size {
            12 => (&mut self.font12, &mut self.font12_missing, FONT_12_PATH),
            _ => (&mut self.font16, &mut self.font16_missing, FONT_16_PATH),
        }
    }

    fn load_font_data(
        font_data_cache: &mut Option<Arc<BitmapFont>>,
        missing_flag: &mut bool,
        fs: &Fs,
        path: &str,
        pixel_size: u32,
    ) -> bool {
        if font_data_cache.is_some() {
            return true;
        }
        if *missing_flag {
            return false;
        }

        let guest_path = GuestPath::new(path);
        let resolved_font = fs.host_file_path_and_meta(guest_path);
        let cache_key = resolved_font
            .as_ref()
            .map(|(_, norm_path, file_len, modified)| FontCacheKey {
                path: norm_path.clone(),
                pixel_size,
                file_len: *file_len,
                modified: *modified,
            });

        if let Some(ref key) = cache_key {
            if let Some(cached) = font_cache_get(key) {
                log!(
                    "Font: reused cached {:?} ({} bytes, cell={}px)",
                    path,
                    cached.data.len(),
                    pixel_size
                );
                *font_data_cache = Some(cached);
                return true;
            }
        }

        let read_res = match resolved_font {
            Some((ref host_path, _, _, _)) => std::fs::read(host_path).map_err(|_| ()),
            None => fs.read(guest_path),
        };
        match read_res {
            Ok(font_data) => {
                let min_glyph_len = Self::glyph_bitmap_len(pixel_size);
                if font_data.len() < min_glyph_len as usize {
                    log_dbg!(
                        "Font: ignored {:?}, file is too small ({:#x} bytes)",
                        path,
                        font_data.len()
                    );
                    *missing_flag = true;
                    return false;
                }
                let variable_width_row_stride =
                    Self::detect_variable_width_row_stride(&font_data, pixel_size);
                log!(
                    "Font: loaded {:?} ({} bytes, cell={}px, glyph={} bytes, ASCII row stride={} bits, Unicode row stride={} bits)",
                    path,
                    font_data.len(),
                    pixel_size,
                    min_glyph_len,
                    variable_width_row_stride,
                    pixel_size
                );
                let font = Arc::new(BitmapFont::new(
                    font_data,
                    pixel_size,
                    variable_width_row_stride,
                ));
                if let Some(key) = cache_key {
                    font_cache_insert(key, Arc::clone(&font));
                }
                *font_data_cache = Some(font);
                true
            }
            Err(()) => {
                log_dbg!("Font: {:?} not found", path);
                *missing_flag = true;
                false
            }
        }
    }

    fn ensure_font_loaded(&mut self, fs: &Fs, pixel_size: u32) -> bool {
        let (font_data_cache, missing_flag, path) = self.font_cache_for_pixel_size(pixel_size);
        Self::load_font_data(font_data_cache, missing_flag, fs, path, pixel_size)
    }

    fn select_mythroad_font(&mut self, font_size: u16, font_size_override: Option<FontSize>) {
        self.current_pixel_size = font_size_override
            .unwrap_or_else(|| FontSize::from_mythroad_font_size(font_size))
            .pixel_size();
    }

    fn current_pixel_size(&self) -> u32 {
        self.current_pixel_size
    }

    fn glyph_width(pixel_size: u32, ch: u16) -> i32 {
        if ch < 0x80 {
            (pixel_size / 2) as i32
        } else {
            pixel_size as i32
        }
    }

    fn detect_variable_width_row_stride(data: &[u8], pixel_size: u32) -> u32 {
        let width = pixel_size / 2;
        let candidates = [
            width,
            width.div_ceil(8) * 8,
            pixel_size,
            pixel_size.div_ceil(8) * 8,
        ];

        let mut best_stride = width;
        let mut best_score = 0;
        let glyph_bits = Self::glyph_bitmap_len(pixel_size) * 8;
        for stride in candidates {
            // Every visible row must fit inside the fixed-size glyph record.
            // In particular, a 12px record has 18 bytes, so a 16-bit row
            // stride would read its last three rows outside the record.
            if stride < width || (pixel_size - 1) * stride + width > glyph_bits {
                continue;
            }

            let score = Self::score_font_layout(data, pixel_size, stride, width);
            if score > best_score {
                best_score = score;
                best_stride = stride;
            }
        }
        best_stride
    }

    fn score_font_layout(data: &[u8], pixel_size: u32, bit_stride: u32, width: u32) -> u32 {
        let glyph_len = Self::glyph_bitmap_len(pixel_size);
        let mut score = 0;

        for ch in 0x21..0x7f {
            let offset = ch * glyph_len;
            let end = offset + glyph_len;
            if end as usize > data.len() {
                break;
            }
            score += Self::score_glyph_layout(
                &data[offset as usize..end as usize],
                pixel_size,
                bit_stride,
                width,
            );
        }

        score
    }

    fn score_glyph_layout(bitmap: &[u8], height: u32, bit_stride: u32, width: u32) -> u32 {
        let mut score = 0u32;

        for y in 0..height {
            let mut row_has_pixel = false;
            let mut prev = false;
            for x in 0..width {
                let set = Self::glyph_bit(bitmap, bit_stride, x, y);
                if set {
                    row_has_pixel = true;
                    score += 1;
                }
                if x != 0 && set != prev {
                    score += 1;
                }
                prev = set;
            }
            if row_has_pixel {
                score += 10;
            }
        }

        score
    }

    fn glyph_bit(bitmap: &[u8], bit_stride: u32, x: u32, y: u32) -> bool {
        let bit_index = y * bit_stride + x;
        let Some(byte) = bitmap.get((bit_index / 8) as usize) else {
            return false;
        };
        byte & (0x80 >> (bit_index % 8)) != 0
    }

    pub(crate) fn edit_glyph(&mut self, fs: &Fs, ch: u16) -> Option<GlyphBitmap> {
        let pixel_size = FontSize::Medium.pixel_size();
        self.ensure_font_loaded(fs, pixel_size);
        self.rasterize_glyph(pixel_size, ch)
    }

    pub(crate) fn edit_glyph_width(ch: u16) -> u32 {
        Self::glyph_width(FontSize::Medium.pixel_size(), ch) as u32
    }

    pub(crate) fn edit_glyph_bit(glyph: &GlyphBitmap, x: u32, y: u32) -> bool {
        Self::glyph_bit(glyph.as_bytes(), glyph.width, x, y)
    }

    fn set_glyph_bit(bitmap: &mut [u8], bit_stride: u32, x: u32, y: u32) {
        let bit_index = y * bit_stride + x;
        bitmap[(bit_index / 8) as usize] |= 0x80 >> (bit_index % 8);
    }

    fn font_for_pixel_size(&self, pixel_size: u32) -> Option<&BitmapFont> {
        match pixel_size {
            12 => self.font12.as_deref(),
            _ => self.font16.as_deref(),
        }
    }

    fn glyph_bitmap(&self, pixel_size: u32, ch: u16) -> Option<&[u8]> {
        let data = &self.font_for_pixel_size(pixel_size)?.data;
        let glyph_len = Self::glyph_bitmap_len(pixel_size);
        let offset = u32::from(ch).saturating_mul(glyph_len);
        let end = offset.saturating_add(glyph_len);
        if end as usize > data.len() {
            return None;
        }

        Some(&data[offset as usize..end as usize])
    }

    fn glyph_row_stride(font: &BitmapFont, width: u32) -> u32 {
        if width == font.cell_size {
            font.cell_size
        } else {
            font.variable_width_row_stride
        }
    }

    fn rasterize_glyph(&self, pixel_size: u32, ch: u16) -> Option<GlyphBitmap> {
        let font = self.font_for_pixel_size(pixel_size)?;
        let width = Self::glyph_width(pixel_size, ch) as u32;
        let height = pixel_size;
        if ch < 0x80 {
            let idx = ch as usize;
            if !font.ascii_valid[idx] {
                return None;
            }
            let len = font.ascii_packed_len;
            let mut bits = [0u8; FONT_BITMAP_BUF_LEN as usize];
            bits[..len].copy_from_slice(&font.ascii_packed[idx][..len]);
            return Some(GlyphBitmap {
                width,
                height,
                bits,
                len,
            });
        }
        let source = self.glyph_bitmap(pixel_size, ch)?;
        let source_stride = Self::glyph_row_stride(font, width);
        let len = (width * height).div_ceil(8) as usize;
        if len > FONT_BITMAP_BUF_LEN as usize {
            return None;
        }
        let mut bits = [0u8; FONT_BITMAP_BUF_LEN as usize];

        if source_stride == width && source.len() >= len {
            bits[..len].copy_from_slice(&source[..len]);
        } else {
            for y in 0..height {
                for x in 0..width {
                    if Self::glyph_bit(source, source_stride, x, y) {
                        Self::set_glyph_bit(&mut bits[..len], width, x, y);
                    }
                }
            }
        }

        Some(GlyphBitmap {
            width,
            height,
            bits,
            len,
        })
    }

    /// Borrow packed `(width, height, bitmap_bytes)` directly from `BitmapFont` (zero copy
    /// for ASCII and standard full-width `12x12`/`16x16` CJK records) or from the 256-slot
    /// direct-mapped cache when stride repacking is needed.
    #[inline]
    fn packed_glyph_slice(&mut self, pixel_size: u32, ch: u16) -> Option<(u32, u32, &[u8])> {
        let width = Self::glyph_width(pixel_size, ch) as u32;
        let height = pixel_size;
        {
            let font = match pixel_size {
                12 => self.font12.as_deref(),
                _ => self.font16.as_deref(),
            }?;
            if ch < 0x80 {
                let idx = ch as usize;
                if !font.ascii_valid[idx] {
                    return None;
                }
                let len = font.ascii_packed_len;
                return Some((width, height, &font.ascii_packed[idx][..len]));
            }
            let glyph_len = Self::glyph_bitmap_len(pixel_size);
            let offset = u32::from(ch).saturating_mul(glyph_len);
            let end = offset.saturating_add(glyph_len);
            if (end as usize) > font.data.len() {
                return None;
            }
            let source = &font.data[offset as usize..end as usize];
            let source_stride = Self::glyph_row_stride(font, width);
            let len = (width * height).div_ceil(8) as usize;
            if source_stride == width && source.len() >= len {
                return Some((width, height, &source[..len]));
            }
        }

        let tag = (pixel_size << 16) | u32::from(ch);
        let slot_idx = ((u32::from(ch).wrapping_mul(0x9e37_79b1) >> 24) as usize)
            & (UNICODE_GLYPH_CACHE_SLOTS - 1);
        if self.glyph_cache[slot_idx].tag == tag {
            let slot = &self.glyph_cache[slot_idx];
            return Some((
                u32::from(slot.width),
                u32::from(slot.height),
                &slot.bits[.. usize::from(slot.len)],
            ));
        }

        let glyph = self.rasterize_glyph(pixel_size, ch)?;
        if glyph.len <= 32 {
            let mut cached = CachedGlyphSlot {
                tag,
                width: glyph.width as u8,
                height: glyph.height as u8,
                len: glyph.len as u8,
                bits: [0u8; 32],
            };
            cached.bits[..glyph.len].copy_from_slice(&glyph.bits[..glyph.len]);
            self.glyph_cache[slot_idx] = cached;
            let slot = &self.glyph_cache[slot_idx];
            return Some((
                u32::from(slot.width),
                u32::from(slot.height),
                &slot.bits[.. usize::from(slot.len)],
            ));
        }
        None
    }

    fn copy_glyph_bitmap_to_guest(
        &mut self,
        mem: &mut Memory,
        pixel_size: u32,
        ch: u16,
    ) -> ConstPtr<u8> {
        debug_assert!(Self::glyph_bitmap_len(pixel_size) <= FONT_BITMAP_BUF_LEN);
        let buf_ptr = self.bitmap_buf;
        if let Some((_, _, packed)) = self.packed_glyph_slice(pixel_size, ch) {
            let len = packed.len();
            if len <= FONT_BITMAP_BUF_LEN as usize {
                let dst = mem.bytes_at_mut(buf_ptr, 32.max(len as u32).min(FONT_BITMAP_BUF_LEN));
                dst[..len].copy_from_slice(packed);
                dst[len..].fill(0);
                return buf_ptr.cast_const();
            }
        }
        let dst = mem.bytes_at_mut(buf_ptr, FONT_BITMAP_BUF_LEN);
        dst.fill(0);
        if let Some(glyph) = self.rasterize_glyph(pixel_size, ch) {
            let bytes = glyph.as_bytes();
            dst[..bytes.len()].copy_from_slice(bytes);
        }
        buf_ptr.cast_const()
    }
}

pub(crate) fn get_char_bitmap(
    env: &mut Environment,
    ch: u16,
    font_size: u16,
    width: MutPtr<i32>,
    height: MutPtr<i32>,
) -> ConstPtr<u8> {
    let font_size_override = env.options.font_size_override;
    env.mythroad
        .font
        .select_mythroad_font(font_size, font_size_override);
    let pixel_size = env.mythroad.font.current_pixel_size();
    env.mythroad.font.ensure_font_loaded(&env.fs, pixel_size);
    #[cfg(not(target_os="vita"))]
    if std::env::var_os("MRP_TRACE_FONT").is_some() {
        log!("glyph U+{ch:04X} requested={font_size} override={font_size_override:?} returned={}x{pixel_size}",Font::glyph_width(pixel_size,ch));
    }

    if !width.is_null() {
        env.mem.write(width, Font::glyph_width(pixel_size, ch));
    }
    if !height.is_null() {
        env.mem.write(height, pixel_size as i32);
    }

    env.mythroad
        .font
        .copy_glyph_bitmap_to_guest(&mut env.mem, pixel_size, ch)
}

pub(crate) fn measure_char(env: &mut Environment, ch: u16, font_size: u16) -> (i32, i32) {
    let font_size_override = env.options.font_size_override;
    env.mythroad
        .font
        .select_mythroad_font(font_size, font_size_override);
    let pixel_size = env.mythroad.font.current_pixel_size();
    env.mythroad.font.ensure_font_loaded(&env.fs, pixel_size);

    (Font::glyph_width(pixel_size, ch), pixel_size as i32)
}

fn blit_glyph_slice_clipped(
    mem: &mut Memory,
    screen_buf: MutPtr<u16>,
    screen_w: i32,
    screen_h: i32,
    x: i32,
    y: i32,
    glyph_w: u32,
    glyph_h: u32,
    bytes: &[u8],
    color: u16,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
) {
    if min_x > max_x || min_y > max_y {
        return;
    }
    let dy_start = (min_y - y).max(0) as u32;
    let dy_end = ((max_y - y + 1).min(glyph_h as i32)).max(0) as u32;
    let dx_start = (min_x - x).max(0) as u32;
    let dx_end = ((max_x - x + 1).min(glyph_w as i32)).max(0) as u32;
    if dy_start >= dy_end || dx_start >= dx_end {
        return;
    }

    let stride = glyph_w;
    let screen_bytes = (screen_w as u64) * (screen_h as u64) * 2;
    let buf_addr = screen_buf.to_bits();
    let fast_raw = (buf_addr & 1 == 0)
        && (buf_addr as u64).saturating_add(screen_bytes) <= crate::mem::LINEAR_MEMORY_SIZE as u64;

    if fast_raw {
        let base_ptr = unsafe { mem.raw_data_ptr_mut().add(buf_addr as usize) as *mut u16 };
        let sw = screen_w as usize;
        // Fast MSB bit-scan for unclipped horizontal rows (16px CJK = u16/row, 8px ASCII = u8/row):
        // skips empty rows in 1 check and writes only foreground `1` pixels.
        if dx_start == 0 && dx_end == 16 && stride == 16 && bytes.len() >= (dy_end as usize) * 2 {
            let x_usize = x as usize;
            for dy in dy_start..dy_end {
                let b_idx = (dy as usize) * 2;
                let mut row_bits = u16::from_be_bytes([bytes[b_idx], bytes[b_idx + 1]]);
                if row_bits == 0 {
                    continue;
                }
                let py = (y + dy as i32) as usize;
                let row_ptr = unsafe { base_ptr.add(py * sw + x_usize) };
                while row_bits != 0 {
                    let col = row_bits.leading_zeros() as usize;
                    unsafe {
                        *row_ptr.add(col) = color;
                    }
                    row_bits &= !(0x8000u16 >> col);
                }
            }
            return;
        }
        if dx_start == 0 && dx_end == 8 && stride == 8 && bytes.len() >= dy_end as usize {
            let x_usize = x as usize;
            for dy in dy_start..dy_end {
                let mut row_bits = bytes[dy as usize];
                if row_bits == 0 {
                    continue;
                }
                let py = (y + dy as i32) as usize;
                let row_ptr = unsafe { base_ptr.add(py * sw + x_usize) };
                while row_bits != 0 {
                    let col = row_bits.leading_zeros() as usize;
                    unsafe {
                        *row_ptr.add(col) = color;
                    }
                    row_bits &= !(0x80u8 >> col);
                }
            }
            return;
        }
        for dy in dy_start..dy_end {
            let py = (y + dy as i32) as usize;
            let row_ptr = unsafe { base_ptr.add(py * sw) };
            let row_bit_base = dy * stride;
            for dx in dx_start..dx_end {
                let bit_index = row_bit_base + dx;
                if let Some(&b) = bytes.get((bit_index >> 3) as usize) {
                    if (b & (0x80 >> (bit_index & 7))) != 0 {
                        let px = (x + dx as i32) as usize;
                        unsafe { *row_ptr.add(px) = color; }
                    }
                }
            }
        }
    } else {
        for dy in dy_start..dy_end {
            let py = (y + dy as i32) as u32;
            for dx in dx_start..dx_end {
                if !Font::glyph_bit(bytes, stride, dx, dy) {
                    continue;
                }
                let px = (x + dx as i32) as u32;
                mem.write(screen_buf + (py * screen_w as u32 + px), color);
            }
        }
    }
}

pub(crate) fn draw_char(env: &mut Environment, x: i32, y: i32, ch: u16, color: u16) {
    let screen_buf: MutPtr<u16> = env.mythroad.state.mr_screen_buf.get(&env.mem);
    if screen_buf.is_null() {
        return;
    }
    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);
    if screen_w <= 0 || screen_h <= 0 {
        return;
    }

    let pixel_size = env.mythroad.font.current_pixel_size();
    if !env.mythroad.font.ensure_font_loaded(&env.fs, pixel_size) {
        return;
    }

    if let Some((gw, gh, bytes)) = env.mythroad.font.packed_glyph_slice(pixel_size, ch) {
        blit_glyph_slice_clipped(
            &mut env.mem,
            screen_buf,
            screen_w,
            screen_h,
            x,
            y,
            gw,
            gh,
            bytes,
            color,
            0,
            0,
            screen_w - 1,
            screen_h - 1,
        );
        return;
    }

    let Some(glyph) = env.mythroad.font.rasterize_glyph(pixel_size, ch) else {
        return;
    };
    blit_glyph_slice_clipped(
        &mut env.mem,
        screen_buf,
        screen_w,
        screen_h,
        x,
        y,
        glyph.width,
        glyph.height,
        glyph.as_bytes(),
        color,
        0,
        0,
        screen_w - 1,
        screen_h - 1,
    );
}

/// Batch-render a horizontal span of decoded UTF-16 code units for `draw_text`:
/// selects & validates the font once, fetches screen dimensions once, and blits
/// each visible glyph in a single pass until `sx > screen_w`.
pub(crate) fn draw_char_span(
    env: &mut Environment,
    x: i32,
    y: i32,
    chars: &[u16],
    color: u16,
    font_size: u16,
    screen_w: i32,
) {
    if chars.is_empty() || screen_w <= 0 {
        return;
    }
    let font_size_override = env.options.font_size_override;
    env.mythroad
        .font
        .select_mythroad_font(font_size, font_size_override);
    let pixel_size = env.mythroad.font.current_pixel_size();
    let font_ready = env.mythroad.font.ensure_font_loaded(&env.fs, pixel_size);
    let screen_buf: MutPtr<u16> = env.mythroad.state.mr_screen_buf.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);
    if !font_ready || screen_buf.is_null() || screen_h <= 0 {
        return;
    }

    let mut sx = x;
    for &ch in chars {
        let fw = Font::glyph_width(pixel_size, ch);
        if let Some((gw, gh, bytes)) = env.mythroad.font.packed_glyph_slice(pixel_size, ch) {
            blit_glyph_slice_clipped(
                &mut env.mem,
                screen_buf,
                screen_w,
                screen_h,
                sx,
                y,
                gw,
                gh,
                bytes,
                color,
                0,
                0,
                screen_w - 1,
                screen_h - 1,
            );
        } else if let Some(glyph) = env.mythroad.font.rasterize_glyph(pixel_size, ch) {
            blit_glyph_slice_clipped(
                &mut env.mem,
                screen_buf,
                screen_w,
                screen_h,
                sx,
                y,
                glyph.width,
                glyph.height,
                glyph.as_bytes(),
                color,
                0,
                0,
                screen_w - 1,
                screen_h - 1,
            );
        }
        sx += fw;
        if sx > screen_w {
            break;
        }
    }
}

pub(crate) fn draw_char_clipped(
    env: &mut Environment,
    x: i32,
    y: i32,
    ch: u16,
    color: u16,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) {
    let pixel_size = env.mythroad.font.current_pixel_size();
    if !env.mythroad.font.ensure_font_loaded(&env.fs, pixel_size) {
        return;
    }
    let screen_buf: MutPtr<u16> = env.mythroad.state.mr_screen_buf.get(&env.mem);
    if screen_buf.is_null() {
        return;
    }
    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);
    if screen_w <= 0 || screen_h <= 0 {
        return;
    }

    let min_x = left.max(0);
    let min_y = top.max(0);
    let max_x = right.min(screen_w - 1);
    let max_y = bottom.min(screen_h - 1);

    if let Some((gw, gh, bytes)) = env.mythroad.font.packed_glyph_slice(pixel_size, ch) {
        blit_glyph_slice_clipped(
            &mut env.mem,
            screen_buf,
            screen_w,
            screen_h,
            x,
            y,
            gw,
            gh,
            bytes,
            color,
            min_x,
            min_y,
            max_x,
            max_y,
        );
        return;
    }

    let Some(glyph) = env.mythroad.font.rasterize_glyph(pixel_size, ch) else {
        return;
    };
    blit_glyph_slice_clipped(
        &mut env.mem,
        screen_buf,
        screen_w,
        screen_h,
        x,
        y,
        glyph.width,
        glyph.height,
        glyph.as_bytes(),
        color,
        min_x,
        min_y,
        max_x,
        max_y,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT12: &[u8] = include_bytes!("../fonts/gb12.uc2");
    const FONT16: &[u8] = include_bytes!("../fonts/gb16.uc2");

    fn font_with_data(pixel_size: u32, data: &[u8]) -> Font {
        let bitmap = Arc::new(BitmapFont::new(
            data.to_vec(),
            pixel_size,
            Font::detect_variable_width_row_stride(data, pixel_size),
        ));
        let mut font = Font {
            font12: None,
            font16: None,
            font12_missing: false,
            font16_missing: false,
            current_pixel_size: pixel_size,
            // Rasterization does not access guest memory.
            bitmap_buf: MutPtr::null(),
            glyph_cache: Box::new([CachedGlyphSlot::default(); UNICODE_GLYPH_CACHE_SLOTS]),
        };
        match pixel_size {
            12 => font.font12 = Some(bitmap),
            16 => font.font16 = Some(bitmap),
            _ => unreachable!(),
        }
        font
    }

    #[test]
    fn bundled_fonts_use_distinct_ascii_row_layouts() {
        assert_eq!(FONT12.len(), 65_535 * 18);
        assert_eq!(FONT16.len(), 65_536 * 32);
        assert_eq!(Font::detect_variable_width_row_stride(FONT12, 12), 8);
        assert_eq!(Font::detect_variable_width_row_stride(FONT16, 16), 16);
        for (size, data, expected) in [
            (12, FONT12, vec![0x00, 0x03, 0x91, 0x45, 0x14, 0x51, 0x45, 0x13, 0x80]),
            (16, FONT16, vec![0, 0, 0, 0, 0x0c, 0x12, 0x21, 0x21, 0x21, 0x21, 0x21, 0x21, 0x12, 0x0c, 0, 0]),
        ] {
            let font = font_with_data(size, data);
            let glyph = font.rasterize_glyph(size, b'0' as u16).unwrap();
            assert_eq!((glyph.width, glyph.height), (size / 2, size));
            assert_eq!(glyph.as_bytes(), expected.as_slice());
        }
    }

    #[test]
    fn twelve_pixel_unicode_rows_are_contiguous_not_byte_aligned() {
        let font = font_with_data(12, FONT12);
        let glyph = font.rasterize_glyph(12, 0x4e2d).unwrap();
        assert_eq!((glyph.width, glyph.height), (12, 12));
        assert_eq!(glyph.as_bytes(), [
            0x04, 0x00, 0x40, 0x7f, 0xc4, 0x44, 0x44, 0x44, 0x44,
            0x7f, 0xc0, 0x40, 0x04, 0x00, 0x40, 0x04, 0x00, 0x00,
        ]);
        // Odd rows begin in the low nibble of a byte, not at a byte boundary.
        assert!(Font::edit_glyph_bit(&glyph, 5, 1));
        assert!(!Font::edit_glyph_bit(&glyph, 1, 1));
        assert!(Font::edit_glyph_bit(&glyph, 1, 2));
    }

    #[test]
    fn unicode_codepoints_index_records_without_byte_swapping() {
        let font = font_with_data(16, FONT16);
        let glyph = font.rasterize_glyph(16, 0x4e0a).unwrap();
        assert_eq!((glyph.width, glyph.height), (16, 16));
        assert_eq!(glyph.as_bytes(), [
            0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x00,
            0x01, 0x00, 0x01, 0x08, 0x01, 0xfc, 0x01, 0x00,
            0x01, 0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x00,
            0x01, 0x04, 0x7f, 0xfe, 0x00, 0x00, 0x00, 0x00,
        ]);
        assert_ne!(glyph.as_bytes(), font.rasterize_glyph(16, 0x0a4e).unwrap().as_bytes());
    }

    #[test]
    fn ascii_stride_must_fit_all_rows_in_the_glyph_record() {
        // The previous score-only detector chose stride 16 (score 145),
        // ahead of stride 12 (127), 6 (124), and 8 (94), even though the
        // last three rows cannot fit in this 18-byte record at stride 16.
        let record = [
            0xc5, 0, 0xd7, 0, 0x14, 0, 0x84, 0, 0xf8, 0,
            0xcf, 0, 0x9b, 0, 0xf4, 0, 0xb7, 0,
        ];
        assert_eq!(Font::score_glyph_layout(&record, 12, 16, 6), 145);
        let data = record.repeat(128);
        assert_eq!(Font::detect_variable_width_row_stride(&data, 12), 12);
    }

    #[test]
    fn missing_or_truncated_glyph_records_are_not_read() {
        let font = font_with_data(12, FONT12);
        assert!(font.rasterize_glyph(12, 0xffff).is_none());
        let font = font_with_data(16, &[0xff; 31]);
        assert!(font.rasterize_glyph(16, 0).is_none());
    }

    #[test]
    fn font_cache_reuses_arc_and_invalidates_on_file_modification() {
        let base = std::env::temp_dir().join(format!(
            "skymrp-font-cache-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let mythroad = base.join("mythroad");
        let sys_dir = mythroad.join("system");
        std::fs::create_dir_all(&sys_dir).unwrap();
        let mrp_path = mythroad.join("app.mrp");
        std::fs::write(&mrp_path, b"MRPG").unwrap();
        let font16_path = sys_dir.join("gb16.uc2");
        let initial_bytes = vec![0xAAu8; 32 * 128];
        std::fs::write(&font16_path, &initial_bytes).unwrap();

        let (fs1, _) = Fs::new(&mrp_path);
        let mut font_a = Font {
            font12: None,
            font16: None,
            font12_missing: false,
            font16_missing: false,
            current_pixel_size: 16,
            bitmap_buf: MutPtr::null(),
            glyph_cache: Box::new([CachedGlyphSlot::default(); UNICODE_GLYPH_CACHE_SLOTS]),
        };
        assert!(font_a.ensure_font_loaded(&fs1, 16));
        let arc_a = Arc::clone(font_a.font16.as_ref().unwrap());

        let (fs2, _) = Fs::new(&mrp_path);
        let mut font_b = Font {
            font12: None,
            font16: None,
            font12_missing: false,
            font16_missing: false,
            current_pixel_size: 16,
            bitmap_buf: MutPtr::null(),
            glyph_cache: Box::new([CachedGlyphSlot::default(); UNICODE_GLYPH_CACHE_SLOTS]),
        };
        assert!(font_b.ensure_font_loaded(&fs2, 16));
        let arc_b = Arc::clone(font_b.font16.as_ref().unwrap());
        assert!(
            Arc::ptr_eq(&arc_a, &arc_b),
            "second load of unchanged font file must reuse cached Arc<BitmapFont>"
        );

        // Modify the font file (different content and length -> distinct cache key).
        let modified_bytes = vec![0x55u8; 32 * 129];
        std::fs::write(&font16_path, &modified_bytes).unwrap();

        let (fs3, _) = Fs::new(&mrp_path);
        let mut font_c = Font {
            font12: None,
            font16: None,
            font12_missing: false,
            font16_missing: false,
            current_pixel_size: 16,
            bitmap_buf: MutPtr::null(),
            glyph_cache: Box::new([CachedGlyphSlot::default(); UNICODE_GLYPH_CACHE_SLOTS]),
        };
        assert!(font_c.ensure_font_loaded(&fs3, 16));
        let arc_c = Arc::clone(font_c.font16.as_ref().unwrap());
        assert!(
            !Arc::ptr_eq(&arc_a, &arc_c),
            "modifying font file must invalidate cached Arc<BitmapFont>"
        );
        assert_eq!(arc_c.data.len(), modified_bytes.len());
        assert_eq!(arc_c.data[0], 0x55);

        let cache_len = font_cache().lock().unwrap_or_else(|e| e.into_inner()).entries.len();
        assert!(cache_len <= FONT_CACHE_MAX_ENTRIES);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn packed_glyph_cache_and_unclipped_msb_blit_match_clipped_reference() {
        let mut mem_fast = Memory::new();
        let mut mem_slow = Memory::new();
        let fb_fast: MutPtr<u16> = mem_fast.alloc(32 * 32 * 2).cast();
        let fb_slow: MutPtr<u16> = mem_slow.alloc(32 * 32 * 2).cast();

        for (size, data) in [(16u32, FONT16), (12u32, FONT12)] {
            let mut font = font_with_data(size, data);
            for ch in [b'0' as u16, b'A' as u16, 0x4e0a, 0x4e2d] {
                let ref_glyph = font.rasterize_glyph(size, ch).unwrap();
                let (w, h, slice_hit1) = font.packed_glyph_slice(size, ch).unwrap();
                assert_eq!((w, h), (ref_glyph.width, ref_glyph.height));
                assert_eq!(slice_hit1, ref_glyph.as_bytes());
                let slice_copy = slice_hit1.to_vec();
                // Second lookup exercises the CachedGlyphSlot direct-mapped cache for Unicode.
                let (_, _, slice_hit2) = font.packed_glyph_slice(size, ch).unwrap();
                assert_eq!(slice_hit2, slice_copy.as_slice());

                // Compare unclipped fast MSB bit-scan against edge-clipped slow path on [0..w-1).
                mem_fast.bytes_at_mut(fb_fast.cast(), 32 * 32 * 2).fill(0x34);
                mem_slow.bytes_at_mut(fb_slow.cast(), 32 * 32 * 2).fill(0x34);
                blit_glyph_slice_clipped(
                    &mut mem_fast, fb_fast, 32, 32, 4, 5, w, h, &slice_copy, 0xf800, 0, 0, 31, 31,
                );
                blit_glyph_slice_clipped(
                    &mut mem_slow,
                    fb_slow,
                    32,
                    32,
                    4,
                    5,
                    w,
                    h,
                    &slice_copy,
                    0xf800,
                    4,
                    5,
                    4 + w as i32 - 2,
                    5 + h as i32 - 1,
                );
                for row in 0..h as u32 {
                    for col in 0..(w as u32 - 1) {
                        let idx = (5 + row) * 32 + (4 + col);
                        let p_fast: u16 = mem_fast.read(fb_fast + idx);
                        let p_slow: u16 = mem_slow.read(fb_slow + idx);
                        assert_eq!(
                            p_fast, p_slow,
                            "pixel mismatch at size={size} ch={ch:#x} row={row} col={col}"
                        );
                    }
                }
            }
        }
    }
}
