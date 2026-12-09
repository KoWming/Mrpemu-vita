//! Vita-only composition adapter; UI assets and VPK packaging are separate.
//! Caller owns one PocketJS runtime and keeps all calls on its render thread.
use mrp_vita_host::{
    frame::Frame,
    interaction::InteractionLayout,
    screen_filter::{
        apply_hd_2x_rgb565, apply_lcd_viewport_rgb565, apply_retro_rgb565, apply_texture_rgb565,
        generate_texture_overlay_rgba, ScreenFilter,
    },
};
use vita2d_sys::*;

pub struct GameTexture {
    texture: *mut vita2d_texture,
    /// Guest logical dimensions (e.g. 240x320) used for viewport layout & touch mapping.
    raw_dimensions: (u32, u32),
    /// Backing GPU texture dimensions (e.g. 480x640 when `ScreenFilter::Hd` 2x is active).
    tex_dimensions: (u32, u32),
    filter: ScreenFilter,
    applied_point: Option<bool>,
    has_valid_frame: bool,
    needs_reupload: bool,
    /// Zero-copy owned handle to the latest guest `Frame` from `FrameMailbox`.
    /// Replacing it automatically recycles the previous `Vec<u8>` back into the
    /// triple-buffer pool while preserving instant live re-filtering while Paused.
    last_frame: Option<Frame>,
    /// Rare alignment fallback buffer used only if a `Frame` byte buffer is not 2-byte aligned.
    aligned_fallback_rgb565: Vec<u16>,
    /// Filtered output scratch buffer reused across uploads (zero steady-state allocs).
    scratch_rgb565: Vec<u16>,
    /// Pre-baked physical-viewport RGBA8888 overlay texture for `Texture` mode.
    overlay_texture: *mut vita2d_texture,
    overlay_key: Option<(ScreenFilter, u32, u32)>,
}

impl Default for GameTexture {
    fn default() -> Self {
        // Initialized from `settings::get_screen_filter()` immediately after construction.
        Self {
            texture: std::ptr::null_mut(),
            raw_dimensions: (0, 0),
            tex_dimensions: (0, 0),
            filter: ScreenFilter::None,
            applied_point: None,
            has_valid_frame: false,
            needs_reupload: false,
            last_frame: None,
            aligned_fallback_rgb565: Vec::new(),
            scratch_rgb565: Vec::new(),
            overlay_texture: std::ptr::null_mut(),
            overlay_key: None,
        }
    }
}

impl GameTexture {
    pub fn has_texture(&self) -> bool {
        !self.texture.is_null()
    }

    /// Mark the texture contents stale on game exit/reload while keeping its
    /// CDRAM allocation alive for reuse by the next game (avoids GPU wait + realloc).
    pub fn mark_stale(&mut self) {
        self.has_valid_frame = false;
        self.needs_reupload = false;
        // Release the cached `Frame` so its mailbox pool can drop immediately on game exit.
        self.last_frame = None;
    }

    pub fn filter(&self) -> ScreenFilter {
        self.filter
    }

    pub fn is_point_filter(&self) -> bool {
        self.filter.uses_point_sampling()
    }

    pub fn set_filter(&mut self, filter: ScreenFilter) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        if self.has_valid_frame {
            self.needs_reupload = true;
        }
        let point = filter.uses_point_sampling();
        if !self.texture.is_null() && self.applied_point != Some(point) {
            let gxm_filter = if point {
                SceGxmTextureFilter_SCE_GXM_TEXTURE_FILTER_POINT
            } else {
                SceGxmTextureFilter_SCE_GXM_TEXTURE_FILTER_LINEAR
            };
            unsafe {
                vita2d_texture_set_filters(self.texture, gxm_filter, gxm_filter);
            }
            self.applied_point = Some(point);
        }
    }

    pub fn cycle_filter(&mut self) -> ScreenFilter {
        let next = self.filter.next();
        self.set_filter(next);
        next
    }

    pub fn needs_reupload(&self) -> bool {
        self.needs_reupload && self.has_valid_frame && self.last_frame.is_some()
    }

    /// Upload a raw little-endian RGB565 byte buffer (dimensions `out_w x out_h`) directly into
    /// the GPU texture with zero intermediate RAM copies.
    /// Caller must invoke after `graphics::begin_frame` has ensured GPU idle.
    unsafe fn upload_rgb565_bytes(
        &mut self,
        src_bytes: &[u8],
        out_w: u32,
        out_h: u32,
    ) -> Result<(), &'static str> {
        let expected_bytes = out_w as usize * out_h as usize * 2;
        if src_bytes.len() != expected_bytes {
            return Err("invalid RGB565 upload length");
        }
        if self.texture.is_null() || self.tex_dimensions != (out_w, out_h) {
            if !self.texture.is_null() {
                vita2d_free_texture(self.texture);
            }
            self.texture = vita2d_create_empty_texture_format(
                out_w,
                out_h,
                SceGxmTextureFormat_SCE_GXM_TEXTURE_FORMAT_U5U6U5_RGB,
            );
            self.tex_dimensions = (out_w, out_h);
            self.applied_point = None;
        }
        if self.texture.is_null() {
            return Err("Vita texture allocation failed");
        }

        let point = self.filter.uses_point_sampling();
        if self.applied_point != Some(point) {
            let gxm_filter = if point {
                SceGxmTextureFilter_SCE_GXM_TEXTURE_FILTER_POINT
            } else {
                SceGxmTextureFilter_SCE_GXM_TEXTURE_FILTER_LINEAR
            };
            vita2d_texture_set_filters(self.texture, gxm_filter, gxm_filter);
            self.applied_point = Some(point);
        }

        let stride = vita2d_texture_get_stride(self.texture) as usize;
        let dst = vita2d_texture_get_datap(self.texture).cast::<u8>();
        let line_bytes = out_w as usize * 2;
        if dst.is_null() || stride < line_bytes {
            return Err("invalid texture storage");
        }
        let src_ptr = src_bytes.as_ptr();
        if stride == line_bytes {
            std::ptr::copy_nonoverlapping(src_ptr, dst, expected_bytes);
        } else {
            for y in 0..out_h as usize {
                std::ptr::copy_nonoverlapping(
                    src_ptr.add(y * line_bytes),
                    dst.add(y * stride),
                    line_bytes,
                );
            }
        }
        Ok(())
    }

    /// Upload a raw RGB565 `u16` buffer (dimensions `out_w x out_h`) into the GPU texture.
    unsafe fn upload_rgb565_words(
        &mut self,
        words: &[u16],
        out_w: u32,
        out_h: u32,
    ) -> Result<(), &'static str> {
        // Vita ARMv7 is little-endian, matching `Frame`'s LE RGB565 byte order.
        let bytes = std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), words.len() * 2);
        self.upload_rgb565_bytes(bytes, out_w, out_h)
    }

    /// Trigger re-render if physical viewport size changed while viewport-native `Lcd` mode is active.
    pub fn sync_layout(&mut self, layout: &InteractionLayout) {
        if self.filter == ScreenFilter::Lcd && self.has_valid_frame {
            if let Ok(view) = layout.viewport(self.raw_dimensions) {
                let vw = (view.width.round() as u32).clamp(1, 960);
                let vh = (view.height.round() as u32).clamp(1, 544);
                if self.tex_dimensions != (vw, vh) {
                    self.needs_reupload = true;
                }
            }
        }
    }

    /// Borrow `frame.pixels` as `&[u16]` with zero copy whenever the heap buffer is 2-byte aligned
    /// (standard `malloc` guarantees >=8-byte alignment on Vita), falling back safely otherwise.
    #[inline]
    unsafe fn with_raw_u16_slice<R>(
        raw_bytes: &[u8],
        fallback: &mut Vec<u16>,
        f: impl FnOnce(&[u16]) -> R,
    ) -> R {
        let word_count = raw_bytes.len() / 2;
        if (raw_bytes.as_ptr() as usize) & 1 == 0 {
            let words = std::slice::from_raw_parts(raw_bytes.as_ptr().cast::<u16>(), word_count);
            f(words)
        } else {
            fallback.resize(word_count, 0);
            std::ptr::copy_nonoverlapping(
                raw_bytes.as_ptr(),
                fallback.as_mut_ptr().cast::<u8>(),
                word_count * 2,
            );
            f(fallback)
        }
    }

    unsafe fn process_and_upload_cached(&mut self, layout: &InteractionLayout) -> Result<(), &'static str> {
        let Some(frame) = self.last_frame.take() else {
            return Ok(());
        };
        let (w, h) = (frame.width, frame.height);
        let pixel_count = w as usize * h as usize;
        if w == 0 || h == 0 || frame.pixels.len() != pixel_count * 2 {
            self.last_frame = Some(frame);
            return Ok(());
        }

        let res = match self.filter {
            ScreenFilter::None => self.upload_rgb565_bytes(frame.pixels.as_ref(), w, h),
            ScreenFilter::Lcd => {
                let (vw, vh) = match layout.viewport(self.raw_dimensions) {
                    Ok(view) => (
                        (view.width.round() as u32).clamp(1, 960),
                        (view.height.round() as u32).clamp(1, 544),
                    ),
                    Err(_) => (w.min(960), h.min(544)),
                };
                let mut out = std::mem::take(&mut self.scratch_rgb565);
                out.resize(vw as usize * vh as usize, 0);
                Self::with_raw_u16_slice(
                    frame.pixels.as_ref(),
                    &mut self.aligned_fallback_rgb565,
                    |raw| apply_lcd_viewport_rgb565(raw, w as usize, h as usize, vw as usize, vh as usize, &mut out),
                );
                let upload_res = self.upload_rgb565_words(&out, vw, vh);
                self.scratch_rgb565 = out;
                upload_res
            }
            ScreenFilter::Retro => {
                let mut out = std::mem::take(&mut self.scratch_rgb565);
                out.resize(pixel_count, 0);
                Self::with_raw_u16_slice(
                    frame.pixels.as_ref(),
                    &mut self.aligned_fallback_rgb565,
                    |raw| apply_retro_rgb565(raw, &mut out),
                );
                let upload_res = self.upload_rgb565_words(&out, w, h);
                self.scratch_rgb565 = out;
                upload_res
            }
            ScreenFilter::Texture => {
                let mut out = std::mem::take(&mut self.scratch_rgb565);
                out.resize(pixel_count, 0);
                Self::with_raw_u16_slice(
                    frame.pixels.as_ref(),
                    &mut self.aligned_fallback_rgb565,
                    |raw| apply_texture_rgb565(raw, &mut out),
                );
                let upload_res = self.upload_rgb565_words(&out, w, h);
                self.scratch_rgb565 = out;
                upload_res
            }
            ScreenFilter::Hd => {
                if w <= 512 && h <= 512 {
                    let out_w = w * 2;
                    let out_h = h * 2;
                    let mut out = std::mem::take(&mut self.scratch_rgb565);
                    out.resize(out_w as usize * out_h as usize, 0);
                    Self::with_raw_u16_slice(
                        frame.pixels.as_ref(),
                        &mut self.aligned_fallback_rgb565,
                        |raw| apply_hd_2x_rgb565(raw, w as usize, h as usize, &mut out),
                    );
                    let upload_res = self.upload_rgb565_words(&out, out_w, out_h);
                    self.scratch_rgb565 = out;
                    upload_res
                } else {
                    self.upload_rgb565_bytes(frame.pixels.as_ref(), w, h)
                }
            }
        };
        self.last_frame = Some(frame);
        res?;
        self.has_valid_frame = true;
        self.needs_reupload = false;
        Ok(())
    }

    /// Upload a host-owned snapshot while no GPU work can read this texture.
    /// Call after `graphics::begin_frame` has waited for the previous submission.
    /// Takes `Frame` by value so caching the latest raw frame for Pause filter preview
    /// performs zero extra RAM copies and recycles the previous buffer back to `FrameMailbox`.
    pub unsafe fn upload(&mut self, frame: Frame, layout: &InteractionLayout) -> Result<(), &'static str> {
        if frame.width == 0
            || frame.height == 0
            || frame.width > 1024
            || frame.height > 1024
            || frame.pixels.len() != frame.width as usize * frame.height as usize * 2
        {
            return Err("invalid RGB565 frame");
        }
        self.raw_dimensions = (frame.width, frame.height);
        self.last_frame = Some(frame);
        self.process_and_upload_cached(layout)
    }

    /// Re-apply the active filter to the cached raw frame (used when switching filters or zoom while Paused).
    pub unsafe fn reupload_cached(&mut self, layout: &InteractionLayout) -> Result<(), &'static str> {
        if !self.needs_reupload() {
            return Ok(());
        }
        self.process_and_upload_cached(layout)
    }

    /// Ensure the pre-baked GPU overlay texture matches the current filter and physical viewport.
    /// Must be called after `graphics::begin_frame` (GPU idle) and before `draw`.
    pub unsafe fn prepare_overlay(&mut self, layout: &InteractionLayout) {
        if !self.filter.has_overlay() {
            if !self.overlay_texture.is_null() {
                vita2d_free_texture(self.overlay_texture);
                self.overlay_texture = std::ptr::null_mut();
                self.overlay_key = None;
            }
            return;
        }
        if !self.has_valid_frame {
            return;
        }
        let Ok(view) = layout.viewport(self.raw_dimensions) else {
            return;
        };
        let vw = (view.width.round() as u32).clamp(1, 960);
        let vh = (view.height.round() as u32).clamp(1, 544);
        let key = (self.filter, vw, vh);
        if self.overlay_key == Some(key) && !self.overlay_texture.is_null() {
            return;
        }
        if !self.overlay_texture.is_null() {
            vita2d_free_texture(self.overlay_texture);
            self.overlay_texture = std::ptr::null_mut();
            self.overlay_key = None;
        }
        let rgba = match self.filter {
            ScreenFilter::Texture => generate_texture_overlay_rgba(vw, vh),
            _ => return,
        };
        let tex = vita2d_create_empty_texture_format(
            vw,
            vh,
            SceGxmTextureFormat_SCE_GXM_TEXTURE_FORMAT_U8U8U8U8_ABGR,
        );
        if tex.is_null() {
            return;
        }
        let stride = vita2d_texture_get_stride(tex) as usize;
        let dst = vita2d_texture_get_datap(tex).cast::<u8>();
        let row_bytes = vw as usize * 4;
        if !dst.is_null() && stride >= row_bytes {
            for y in 0..vh as usize {
                std::ptr::copy_nonoverlapping(
                    rgba.as_ptr().add(y * row_bytes),
                    dst.add(y * stride),
                    row_bytes,
                );
            }
            vita2d_texture_set_filters(
                tex,
                SceGxmTextureFilter_SCE_GXM_TEXTURE_FILTER_LINEAR,
                SceGxmTextureFilter_SCE_GXM_TEXTURE_FILTER_LINEAR,
            );
            self.overlay_texture = tex;
            self.overlay_key = Some(key);
        } else {
            vita2d_free_texture(tex);
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        if !self.has_valid_frame || self.raw_dimensions.0 == 0 {
            (240, 320)
        } else {
            self.raw_dimensions
        }
    }

    pub unsafe fn draw(&self, layout: &InteractionLayout) {
        if !self.has_valid_frame || self.texture.is_null() || self.tex_dimensions.0 == 0 {
            return;
        }
        let view = layout
            .viewport(self.raw_dimensions)
            .expect("validated texture dimensions");
        let rad = mrp_vita_host::settings::get_rotation_rad();
        let scale_x = view.width / self.tex_dimensions.0 as f32;
        let scale_y = view.height / self.tex_dimensions.1 as f32;

        if rad.abs() > 0.001 {
            let center_x = view.x + view.width * 0.5;
            let center_y = view.y + view.height * 0.5;
            vita2d_draw_texture_scale_rotate_hotspot(
                self.texture,
                center_x,
                center_y,
                scale_x,
                scale_y,
                rad,
                self.tex_dimensions.0 as f32 * 0.5,
                self.tex_dimensions.1 as f32 * 0.5,
            );
        } else {
            vita2d_draw_texture_scale(self.texture, view.x, view.y, scale_x, scale_y);
        }

        if self.filter.has_overlay() && !self.overlay_texture.is_null() {
            if let Some((_, ow, oh)) = self.overlay_key {
                let osx = view.width / ow as f32;
                let osy = view.height / oh as f32;
                if rad.abs() > 0.001 {
                    let center_x = view.x + view.width * 0.5;
                    let center_y = view.y + view.height * 0.5;
                    vita2d_draw_texture_scale_rotate_hotspot(
                        self.overlay_texture,
                        center_x,
                        center_y,
                        osx,
                        osy,
                        rad,
                        ow as f32 * 0.5,
                        oh as f32 * 0.5,
                    );
                } else {
                    vita2d_draw_texture_scale(self.overlay_texture, view.x, view.y, osx, osy);
                }
            }
        }
    }

    /// Must run after GPU completion, before vita2d shutdown. Explicit rather
    /// than Drop: a destructor on a worker or during GPU use would be unsafe.
    pub unsafe fn release(&mut self) {
        if !self.texture.is_null() {
            vita2d_free_texture(self.texture);
        }
        if !self.overlay_texture.is_null() {
            vita2d_free_texture(self.overlay_texture);
        }
        self.texture = std::ptr::null_mut();
        self.overlay_texture = std::ptr::null_mut();
        self.overlay_key = None;
        self.raw_dimensions = (0, 0);
        self.tex_dimensions = (0, 0);
        self.applied_point = None;
        self.has_valid_frame = false;
        self.needs_reupload = false;
        self.last_frame = None;
        self.aligned_fallback_rgb565.clear();
        self.scratch_rgb565.clear();
    }
}

/// One scene, one presentation. UI overlays must leave the game viewport clear.
/// Fetches the latest guest frame AFTER `begin_frame()` waits for GPU idle so
/// frames produced during UI/VSync work display on the current frame instead of
/// waiting an extra 16.7 ms.
/// Requirements: runtime/texture are owned by this render thread; no scene open.
pub unsafe fn compose_latest(
    runtime: &mut pocketjs_vita::Runtime,
    texture: &mut GameTexture,
    take_frame: impl FnOnce() -> Result<Option<Frame>, String>,
    layout: &InteractionLayout,
    show_game: bool,
) -> Result<(bool, std::time::Duration), String> {
    compose_latest_with_dialog(runtime, texture, take_frame, layout, show_game, false)
}

pub unsafe fn compose_latest_with_dialog(
    runtime: &mut pocketjs_vita::Runtime,
    texture: &mut GameTexture,
    take_frame: impl FnOnce() -> Result<Option<Frame>, String>,
    layout: &InteractionLayout,
    show_game: bool,
    common_dialog_active: bool,
) -> Result<(bool, std::time::Duration), String> {
    pocketjs_vita::graphics::begin_frame(0xff00_0000);
    texture.sync_layout(layout);
    let newest = take_frame();
    let (has_frame, upload_time, result) = match newest {
        Ok(Some(frame)) => {
            let upload_start = std::time::Instant::now();
            let res = texture.upload(frame, layout).map_err(str::to_owned);
            (true, upload_start.elapsed(), res)
        }
        Ok(None) => {
            if texture.needs_reupload() {
                let upload_start = std::time::Instant::now();
                let res = texture.reupload_cached(layout).map_err(str::to_owned);
                (false, upload_start.elapsed(), res)
            } else {
                (false, std::time::Duration::ZERO, Ok(()))
            }
        }
        Err(err) => (false, std::time::Duration::ZERO, Err(err)),
    };
    if result.is_ok() {
        if show_game {
            texture.prepare_overlay(layout);
            texture.draw(layout);
        }
        runtime.render_over();
    }
    // Always close the scene, including on allocation failure.
    pocketjs_vita::graphics::present_with_common_dialog(common_dialog_active);
    result.map(|()| (has_frame, upload_time))
}
