use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use crate::viewport::DisplayScaleMode;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EmulatorSettings {
    // 音频设置 (Audio)
    #[serde(default = "default_true")]
    pub sound_enabled: bool,
    #[serde(default = "default_volume")]
    pub sound_volume: u8, // 0..=100
    #[serde(default = "default_audio_player")]
    pub audio_player: String, // "tinysynth" | "simple"

    // 显示尺寸与画面缩放 (Display)
    #[serde(default = "default_theme")]
    pub theme: String, // "dark" (曜石深色·默认) | "light" (陶瓷浅色)
    #[serde(default = "default_resolution")]
    pub resolution: String, // "auto" | "240x320" | "320x240" | "176x220" | "fit"
    #[serde(default = "default_zoom")]
    pub zoom: String, // "auto" | "1" | "fit"
    #[serde(default = "default_zero")]
    pub rotation: u8, // 0, 1 (90°), 2 (180°), 3 (270°)
    #[serde(default = "default_filter")]
    pub filter: String, // "none" (无) | "hd" (高清) | "lcd" (液晶) | "retro" (复古) | "texture" (质感)
    #[serde(default = "default_false")]
    pub show_fps: bool,
    #[serde(default = "default_false")]
    pub pure_wings: bool,

    // 运行倍速与性能 (Performance)
    #[serde(default = "default_speed")]
    pub speed: String, // "0.5" | "1" | "1.5" | "2" | "3"
    #[serde(default = "default_heap_size")]
    pub heap_size: usize, // 8192 (KB)
    #[serde(default = "default_true")]
    pub jit: bool, // JIT 硬件直通 (默认开启，提升 PS Vita 原生运行帧率)

    // 键盘交互与自定义按键映射 (Controls & Key Mappings)
    #[serde(default = "default_keypad_side")]
    pub keypad_side: String, // "normal" (方向键在左) | "reverse" (方向键在右)
    #[serde(default = "default_btn_cross")]
    pub btn_cross: u8, // default: 18 (右软键/返回) | 20 (确认中键) | 5 (数字5) | 17 (左软键)
    #[serde(default = "default_btn_circle")]
    pub btn_circle: u8, // default: 20 (确认中键) | 18 (右软键) | 5 (数字5) | 17 (左软键)
    #[serde(default = "default_btn_square")]
    pub btn_square: u8, // default: 17 (左软键) | 5 (数字5) | 1 (数字1) | 20 (确认中键)
    #[serde(default = "default_btn_triangle")]
    pub btn_triangle: u8, // default: 5 (数字5) | 18 (右软键) | 10 (星号*) | 11 (井号#)
    #[serde(default = "default_btn_shoulders")]
    pub btn_shoulders: String, // "1_3" | "softkeys" | "star_hash" | "4_6"

    // 画廊筛选与排序 (Gallery)
    #[serde(default = "default_gallery_sort")]
    pub gallery_sort: String, // "default" | "recent" | "name_asc" | "name_desc"
    #[serde(default)]
    pub recent_games: Vec<String>, // 最近游玩的游戏文件名（按最近优先，最多 64 条）
}

const MAX_RECENT_GAMES: usize = 64;

fn default_true() -> bool { true }
fn default_false() -> bool { false }
fn default_volume() -> u8 { 100 }
fn default_audio_player() -> String { "tinysynth".into() }
fn default_theme() -> String { "dark".into() }
fn default_resolution() -> String { "auto".into() }
fn default_zoom() -> String { "auto".into() }
fn default_zero() -> u8 { 0 }
fn default_filter() -> String { "none".into() }
fn default_speed() -> String { "1".into() }
fn default_heap_size() -> usize { 8192 }
fn default_keypad_side() -> String { "normal".into() }
fn default_btn_cross() -> u8 { 18 }
fn default_btn_circle() -> u8 { 20 }
fn default_btn_square() -> u8 { 17 }
fn default_btn_triangle() -> u8 { 5 }
fn default_btn_shoulders() -> String { "1_3".into() }
fn default_gallery_sort() -> String { "default".into() }

impl Default for EmulatorSettings {
    fn default() -> Self {
        Self {
            sound_enabled: true,
            sound_volume: 100,
            audio_player: default_audio_player(),
            theme: default_theme(),
            resolution: default_resolution(),
            zoom: default_zoom(),
            rotation: 0,
            filter: default_filter(),
            show_fps: false,
            pure_wings: false,
            speed: default_speed(),
            heap_size: 8192,
            jit: true,
            keypad_side: default_keypad_side(),
            btn_cross: default_btn_cross(),
            btn_circle: default_btn_circle(),
            btn_square: default_btn_square(),
            btn_triangle: default_btn_triangle(),
            btn_shoulders: default_btn_shoulders(),
            gallery_sort: default_gallery_sort(),
            recent_games: Vec::new(),
        }
    }
}

static CURRENT_SETTINGS: Mutex<Option<EmulatorSettings>> = Mutex::new(None);
static CURRENT_SETTINGS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

#[derive(Default)]
struct SaveQueue {
    pending: Option<(PathBuf, EmulatorSettings)>,
    writing: bool,
}

struct SaveWorker {
    queue: Mutex<SaveQueue>,
    wake: Condvar,
    drained: Condvar,
    spawned: bool,
}

static SAVE_WORKER: OnceLock<Arc<SaveWorker>> = OnceLock::new();

fn save_worker() -> &'static Arc<SaveWorker> {
    SAVE_WORKER.get_or_init(|| {
        let queue = Mutex::new(SaveQueue::default());
        let wake = Condvar::new();
        let drained = Condvar::new();
        let worker = Arc::new(SaveWorker {
            queue,
            wake,
            drained,
            spawned: true,
        });
        let bg = Arc::clone(&worker);
        let spawn_ok = std::thread::Builder::new()
            .name("mrp-settings-io".into())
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
                    let _ = sceKernelChangeThreadCpuAffinityMask(thid, 0x0004_0000);
                    let _ = sceKernelChangeThreadPriority(thid, 124);
                }
                loop {
                    let job = {
                        let Ok(mut q) = bg.queue.lock() else { return; };
                        while q.pending.is_none() {
                            q.writing = false;
                            bg.drained.notify_all();
                            let Ok(next) = bg.wake.wait(q) else { return; };
                            q = next;
                        }
                        q.writing = true;
                        q.pending.take()
                    };
                    if let Some((dir, settings)) = job {
                        let _ = write_settings_to_disk(&dir, &settings);
                    }
                    if let Ok(mut q) = bg.queue.lock() {
                        if q.pending.is_none() {
                            q.writing = false;
                            bg.drained.notify_all();
                        }
                    }
                }
            })
            .is_ok();
        if spawn_ok {
            worker
        } else {
            Arc::new(SaveWorker {
                queue: Mutex::new(SaveQueue::default()),
                wake: Condvar::new(),
                drained: Condvar::new(),
                spawned: false,
            })
        }
    })
}

fn enqueue_async_save(base_dir: &Path, settings: &EmulatorSettings) {
    let worker = save_worker();
    if !worker.spawned {
        let _ = write_settings_to_disk(base_dir, settings);
        return;
    }
    if let Ok(mut q) = worker.queue.lock() {
        q.pending = Some((base_dir.to_path_buf(), settings.clone()));
        worker.wake.notify_one();
    }
}

/// Wait for any queued background settings save to finish flushing to storage.
pub fn flush_pending_saves() {
    let Some(worker) = SAVE_WORKER.get() else { return; };
    if !worker.spawned {
        return;
    }
    if let Ok(mut q) = worker.queue.lock() {
        while q.pending.is_some() || q.writing {
            let Ok(next) = worker.drained.wait(q) else { return; };
            q = next;
        }
    }
}

// Lock-free atomic shadow of hot per-frame / per-audio / per-SVC settings.
// Uses <=32-bit atomics for single-instruction LDR/LDRB on ARMv7 Cortex-A9.
static HOT_ROTATION: AtomicU8 = AtomicU8::new(0);
static HOT_ZOOM_MODE: AtomicU8 = AtomicU8::new(0); // 0=AspectFit, 1=Integer1x, 2=Fill
static HOT_SPEED_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0f32.to_bits()
static HOT_KEYPAD_REVERSED: AtomicBool = AtomicBool::new(false);
static HOT_SCREEN_FILTER: AtomicU8 = AtomicU8::new(0); // ScreenFilter as u8
static HOT_SHOW_FPS: AtomicBool = AtomicBool::new(false);
static HOT_PURE_WINGS: AtomicBool = AtomicBool::new(false);
static HOT_PURE_KEYS: AtomicBool = AtomicBool::new(false);
static HOT_WING_PRESS_MASK: AtomicU32 = AtomicU32::new(0);
static HOT_AUDIO_SIMPLE: AtomicBool = AtomicBool::new(false);
static HOT_SETTINGS_VERSION: AtomicU32 = AtomicU32::new(1);
// Packed [btn_cross, btn_circle, btn_square, btn_triangle] in bytes 0..4.
static HOT_FACE_BUTTONS: AtomicU32 = AtomicU32::new(
    18u32 | (20u32 << 8) | (17u32 << 16) | (5u32 << 24),
);
// Packed [l_key, r_key] in bytes 0..2 (default "1_3" -> (1, 3)).
static HOT_SHOULDER_KEYS: AtomicU32 = AtomicU32::new(1u32 | (3u32 << 8));

fn sync_hot_settings(s: &EmulatorSettings) {
    HOT_ROTATION.store(s.rotation, Ordering::Relaxed);
    let zoom_mode = match s.zoom.as_str() {
        "1" | "1x" => 1,
        "fit" | "fill" => 2,
        _ => 0,
    };
    HOT_ZOOM_MODE.store(zoom_mode, Ordering::Relaxed);
    let speed = match s.speed.as_str() {
        "0.5" => 0.5f32,
        "1.5" => 1.5f32,
        "2" => 2.0f32,
        "3" => 3.0f32,
        _ => 1.0f32,
    };
    HOT_SPEED_BITS.store(speed.to_bits(), Ordering::Relaxed);
    HOT_KEYPAD_REVERSED.store(s.keypad_side == "reverse", Ordering::Relaxed);
    HOT_SCREEN_FILTER.store(
        crate::screen_filter::ScreenFilter::from_str_lossy(&s.filter) as u8,
        Ordering::Relaxed,
    );
    HOT_SHOW_FPS.store(s.show_fps, Ordering::Relaxed);
    HOT_PURE_WINGS.store(s.pure_wings, Ordering::Relaxed);
    HOT_AUDIO_SIMPLE.store(s.audio_player == "simple", Ordering::Relaxed);
    let face = (s.btn_cross.min(27) as u32)
        | ((s.btn_circle.min(27) as u32) << 8)
        | ((s.btn_square.min(27) as u32) << 16)
        | ((s.btn_triangle.min(27) as u32) << 24);
    HOT_FACE_BUTTONS.store(face, Ordering::Relaxed);
    let (l_key, r_key): (u8, u8) = match s.btn_shoulders.as_str() {
        "softkeys" => (17, 18),
        "star_hash" => (10, 11),
        "4_6" => (4, 6),
        _ => (1, 3),
    };
    HOT_SHOULDER_KEYS.store((l_key as u32) | ((r_key as u32) << 8), Ordering::Relaxed);
    HOT_SETTINGS_VERSION.fetch_add(1, Ordering::Relaxed);
}

pub fn get_settings_version() -> u32 {
    HOT_SETTINGS_VERSION.load(Ordering::Relaxed)
}

pub fn settings_path(base_dir: &Path) -> PathBuf {
    base_dir.join("config.json")
}

pub fn get_current_settings() -> EmulatorSettings {
    if let Ok(guard) = CURRENT_SETTINGS.lock() {
        if let Some(ref s) = *guard {
            return s.clone();
        }
    }
    EmulatorSettings::default()
}

pub fn reset_current_settings_for_tests() {
    if let Ok(mut guard) = CURRENT_SETTINGS.lock() {
        *guard = None;
    }
    HOT_PURE_KEYS.store(false, Ordering::Relaxed);
    sync_hot_settings(&EmulatorSettings::default());
}

pub fn get_rotation() -> u8 {
    HOT_ROTATION.load(Ordering::Relaxed)
}

pub fn get_rotation_rad() -> f32 {
    match get_rotation() {
        1 => std::f32::consts::FRAC_PI_2, // 90°
        2 => std::f32::consts::PI,          // 180°
        3 => 3.0 * std::f32::consts::FRAC_PI_2, // 270°
        _ => 0.0,
    }
}

pub fn get_display_scale_mode() -> DisplayScaleMode {
    match HOT_ZOOM_MODE.load(Ordering::Relaxed) {
        1 => DisplayScaleMode::Integer1x,
        2 => DisplayScaleMode::Fill,
        _ => DisplayScaleMode::AspectFit,
    }
}

/// Try parsing an explicit resolution label into guest `(width, height)` pixels.
/// Returns `None` for `"auto"` or unrecognized values so callers can pick a context-appropriate default.
pub fn try_parse_screen_size(resolution: &str) -> Option<(u32, u32)> {
    match resolution.trim().to_ascii_lowercase().as_str() {
        "320x480" => Some((320, 480)),
        "320x240" => Some((320, 240)),
        "176x220" => Some((176, 220)),
        "240x320" => Some((240, 320)),
        _ => None,
    }
}

/// Parse a configured resolution label into guest `(width, height)` pixels (defaults to `240x320`).
pub fn parse_screen_size(resolution: &str) -> (u32, u32) {
    try_parse_screen_size(resolution).unwrap_or((240, 320))
}

pub fn get_configured_screen_size() -> (u32, u32) {
    parse_screen_size(&get_current_settings().resolution)
}

pub fn get_speed_multiplier() -> f32 {
    f32::from_bits(HOT_SPEED_BITS.load(Ordering::Relaxed))
}

pub fn is_keypad_reversed() -> bool {
    HOT_KEYPAD_REVERSED.load(Ordering::Relaxed)
}

pub fn get_screen_filter() -> crate::screen_filter::ScreenFilter {
    crate::screen_filter::ScreenFilter::from_u8(HOT_SCREEN_FILTER.load(Ordering::Relaxed))
}

pub fn is_point_filter() -> bool {
    get_screen_filter().uses_point_sampling()
}

pub fn should_show_fps() -> bool {
    HOT_SHOW_FPS.load(Ordering::Relaxed)
}

pub fn is_pure_wings() -> bool {
    HOT_PURE_WINGS.load(Ordering::Relaxed)
}

pub fn is_pure_keys() -> bool {
    HOT_PURE_KEYS.load(Ordering::Relaxed)
}

pub fn set_pure_keys(open: bool) {
    HOT_PURE_KEYS.store(open, Ordering::Relaxed);
}

pub fn toggle_pure_keys() -> bool {
    let next = !is_pure_keys();
    set_pure_keys(next);
    next
}

pub fn get_wing_press_mask() -> u32 {
    HOT_WING_PRESS_MASK.load(Ordering::Relaxed)
}

pub fn set_wing_press_mask(mask: u32) {
    HOT_WING_PRESS_MASK.store(mask, Ordering::Relaxed);
}

pub fn is_simple_audio_player() -> bool {
    HOT_AUDIO_SIMPLE.load(Ordering::Relaxed)
}

/// Returns `(cross, circle, square, triangle, l_key, r_key)` without locking or allocating.
pub fn get_button_mapping() -> (u8, u8, u8, u8, u8, u8) {
    let face = HOT_FACE_BUTTONS.load(Ordering::Relaxed);
    let shoulders = HOT_SHOULDER_KEYS.load(Ordering::Relaxed);
    (
        (face & 0xff) as u8,
        ((face >> 8) & 0xff) as u8,
        ((face >> 16) & 0xff) as u8,
        ((face >> 24) & 0xff) as u8,
        (shoulders & 0xff) as u8,
        ((shoulders >> 8) & 0xff) as u8,
    )
}

fn write_file_synced(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    // Explicit set_len(0): device/libc paths on Vita may ignore O_TRUNC.
    // Write to `.tmp`, fsync, then rename so crash/power-loss never leaves a 0-byte config.
    let _ = file.set_len(0);
    file.write_all(content)?;
    file.flush()?;
    let _ = file.sync_all();
    drop(file);
    fs::rename(&tmp, path)
}

fn read_settings_from_disk(base_dir: &Path) -> Option<EmulatorSettings> {
    let mut candidates = Vec::new();
    // 1. Parent directory of base_dir (e.g. ux0:data/Mrpemu when base_dir is ux0:data/Mrpemu/mythroad)
    if let Some(parent) = base_dir.parent() {
        if parent != std::env::temp_dir() {
            let p = parent.join("config.json");
            if !candidates.contains(&p) {
                candidates.push(p);
            }
        }
    }

    #[cfg(target_os = "vita")]
    {
        // 2. Canonical Vita configuration paths
        let vita_mr = PathBuf::from("ux0:data/Mrpemu/config.json");
        if !candidates.contains(&vita_mr) {
            candidates.push(vita_mr);
        }
        let vita_mr_slash = PathBuf::from("ux0:/data/Mrpemu/config.json");
        if !candidates.contains(&vita_mr_slash) {
            candidates.push(vita_mr_slash);
        }

        // 3. Legacy fallbacks (games directory or old mrp-vita paths)
        let vita_std = PathBuf::from("ux0:data/mrp-vita/config.json");
        if !candidates.contains(&vita_std) {
            candidates.push(vita_std);
        }
        let vita_slash = PathBuf::from("ux0:/data/mrp-vita/config.json");
        if !candidates.contains(&vita_slash) {
            candidates.push(vita_slash);
        }
    }

    let p_base = base_dir.join("config.json");
    if !candidates.contains(&p_base) {
        candidates.push(p_base);
    }

    for candidate_path in &candidates {
        let tmp_path = candidate_path.with_extension("json.tmp");
        for path in [candidate_path, &tmp_path] {
            if let Ok(bytes) = fs::read(path) {
                if bytes.is_empty() {
                    crate::diagnostics::record(&format!("settings file {:?} is empty, checking next", path));
                    continue;
                }
                // First attempt direct slice deserialization
                let parsed = serde_json::from_slice::<EmulatorSettings>(&bytes).or_else(|direct_err| {
                    // Secondary attempt: use stream deserializer to take the first valid object, ignoring trailing characters
                    if let Some(Ok(s)) = serde_json::Deserializer::from_slice(&bytes).into_iter::<EmulatorSettings>().next() {
                        return Ok(s);
                    }
                    // Tertiary attempt: slice from first '{' to last '}' to handle potential trailing bytes
                    if let Ok(text) = std::str::from_utf8(&bytes) {
                        let trimmed = text.trim();
                        if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
                            if start <= end {
                                return serde_json::from_str::<EmulatorSettings>(&trimmed[start..=end]);
                            }
                        }
                    }
                    Err(direct_err)
                });

                match parsed {
                    Ok(settings) => {
                        crate::diagnostics::record(&format!("settings loaded successfully from {:?}: {} bytes", path, bytes.len()));
                        // Clean up redundant config.json in base_dir (mythroad) if config was loaded from parent
                        let redundant = base_dir.join("config.json");
                        if path != &redundant && redundant.is_file() {
                            let _ = fs::remove_file(&redundant);
                        }
                        return Some(settings);
                    }
                    Err(err) => {
                        crate::diagnostics::record(&format!("settings parse error at {:?}: {}", path, err));
                    }
                }
            }
        }
    }

    // Record every candidate so a device log shows whether the file was never
    // written, written somewhere else, or unreadable from this launch.
    for path in &candidates {
        crate::diagnostics::record(&format!(
            "settings candidate {path:?}: exists={}",
            path.is_file()
        ));
    }
    None
}

pub fn load_settings(base_dir: &Path) -> EmulatorSettings {
    if let Some(settings) = read_settings_from_disk(base_dir) {
        apply_settings(&settings);
        if let Ok(mut dir) = CURRENT_SETTINGS_DIR.lock() {
            *dir = Some(base_dir.to_path_buf());
        }
        return settings;
    }
    crate::diagnostics::record("settings not found on any candidate path, using defaults");
    let settings = EmulatorSettings::default();
    apply_settings(&settings);
    if let Ok(mut dir) = CURRENT_SETTINGS_DIR.lock() {
        *dir = Some(base_dir.to_path_buf());
    }
    settings
}

fn write_settings_to_disk(base_dir: &Path, settings: &EmulatorSettings) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;

    let mut targets = Vec::new();
    // 1. Parent directory of base_dir (e.g. ux0:data/Mrpemu when base_dir is ux0:data/Mrpemu/mythroad)
    if let Some(parent) = base_dir.parent() {
        if parent != std::env::temp_dir() {
            let p = parent.join("config.json");
            if !targets.contains(&p) {
                targets.push(p);
            }
        }
    }
    #[cfg(target_os = "vita")]
    {
        // 2. Explicit Vita paths
        let vita_mr = PathBuf::from("ux0:data/Mrpemu/config.json");
        if !targets.contains(&vita_mr) {
            targets.push(vita_mr);
        }
        let vita_mr_slash = PathBuf::from("ux0:/data/Mrpemu/config.json");
        if !targets.contains(&vita_mr_slash) {
            targets.push(vita_mr_slash);
        }
        let vita_std = PathBuf::from("ux0:data/mrp-vita/config.json");
        if !targets.contains(&vita_std) {
            targets.push(vita_std);
        }
        let vita_slash = PathBuf::from("ux0:/data/mrp-vita/config.json");
        if !targets.contains(&vita_slash) {
            targets.push(vita_slash);
        }
    }
    // Fallback only if no parent exists or always keep games base
    let p_base = base_dir.join("config.json");
    if !targets.contains(&p_base) {
        targets.push(p_base);
    }

    let mut saved_to = None;
    let mut last_err = None;

    for path in &targets {
        match write_file_synced(path, &json) {
            Ok(_) => {
                crate::diagnostics::record(&format!("settings saved and synced to {:?}", path));
                saved_to = Some(path.clone());
                // Successfully saved to primary candidate path; avoid redundant repeated overwrites
                break;
            }
            Err(e) => {
                crate::diagnostics::record(&format!("failed to save settings to {:?}: {}", path, e));
                last_err = Some(e);
            }
        }
    }

    if let Some(saved) = saved_to {
        // Clean up redundant config.json in base_dir (mythroad) so mythroad only holds games
        let redundant = base_dir.join("config.json");
        if redundant != saved && redundant.is_file() {
            let _ = fs::remove_file(&redundant);
        }
        Ok(())
    } else if let Some(e) = last_err {
        Err(format!("failed to write config to any path: {e}"))
    } else {
        Err("no target path to write settings".into())
    }
}

pub fn save_settings(base_dir: &Path, settings: &EmulatorSettings) -> Result<(), String> {
    apply_settings(settings);
    if let Ok(mut dir) = CURRENT_SETTINGS_DIR.lock() {
        *dir = Some(base_dir.to_path_buf());
    }
    #[cfg(target_os = "vita")]
    {
        // Persist asynchronously on Core 2 so Core 0 never stalls on ux0: fsync.
        enqueue_async_save(base_dir, settings);
        Ok(())
    }
    #[cfg(not(target_os = "vita"))]
    {
        write_settings_to_disk(base_dir, settings)
    }
}

pub fn apply_settings(settings: &EmulatorSettings) {
    sync_hot_settings(settings);
    if let Ok(mut guard) = CURRENT_SETTINGS.lock() {
        *guard = Some(settings.clone());
    }

    // Apply audio settings
    crate::audio_player::set_audio_enabled(settings.sound_enabled);
    crate::audio_player::set_audio_volume(settings.sound_volume);
    crate::diagnostics::record(&format!(
        "settings applied: sound_enabled={} sound_volume={} speed={} jit={} heap_kb={}",
        settings.sound_enabled, settings.sound_volume, settings.speed, settings.jit, settings.heap_size
    ));

    #[cfg(feature = "skymrp")]
    {
        skymrp::audio::set_audio_enabled(settings.sound_enabled);
        skymrp::audio::set_audio_volume(settings.sound_volume);
    }
}

/// Update `recent_games` in the in-memory settings snapshot immediately without
/// re-applying audio/hot settings or blocking `ux0:` with a synchronous/async `sync_all`.
/// Returns `Some(updated)` if `recent_games` changed and should be persisted later.
pub fn update_recent_game_in_memory(base_dir: &Path, file_name: &str) -> Option<EmulatorSettings> {
    let key = file_name.trim();
    if key.is_empty() {
        return None;
    }
    let same_dir = CURRENT_SETTINGS_DIR
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|p| p == base_dir))
        .unwrap_or(false);
    let mut updated = if same_dir {
        get_current_settings()
    } else {
        read_settings_from_disk(base_dir).unwrap_or_else(get_current_settings)
    };
    if updated
        .recent_games
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case(key))
    {
        return None;
    }
    updated.recent_games.retain(|entry| !entry.eq_ignore_ascii_case(key));
    updated.recent_games.insert(0, key.to_string());
    updated.recent_games.truncate(MAX_RECENT_GAMES);
    if let Ok(mut guard) = CURRENT_SETTINGS.lock() {
        *guard = Some(updated.clone());
    }
    if let Ok(mut dir) = CURRENT_SETTINGS_DIR.lock() {
        *dir = Some(base_dir.to_path_buf());
    }
    HOT_SETTINGS_VERSION.fetch_add(1, Ordering::Relaxed);
    Some(updated)
}

/// Persist an already-applied settings snapshot to storage without re-running `apply_settings`.
pub fn persist_settings_background(base_dir: &Path, settings: &EmulatorSettings) {
    #[cfg(target_os = "vita")]
    {
        enqueue_async_save(base_dir, settings);
    }
    #[cfg(not(target_os = "vita"))]
    {
        let _ = write_settings_to_disk(base_dir, settings);
    }
}

pub fn record_recent_game(base_dir: &Path, file_name: &str) {
    if let Some(updated) = update_recent_game_in_memory(base_dir, file_name) {
        persist_settings_background(base_dir, &updated);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_MUTEX: Mutex<()> = Mutex::new(());

    #[test]
    fn test_settings_serialization_roundtrip() {
        let original = EmulatorSettings {
            sound_enabled: false,
            sound_volume: 75,
            audio_player: "simple".into(),
            theme: "light".into(),
            resolution: "240x320".into(),
            zoom: "fit".into(),
            rotation: 1,
            filter: "point".into(),
            show_fps: true,
            pure_wings: true,
            speed: "1.5".into(),
            heap_size: 16384,
            jit: true,
            keypad_side: "reverse".into(),
            btn_cross: 20,
            btn_circle: 18,
            btn_square: 5,
            btn_triangle: 17,
            btn_shoulders: "softkeys".into(),
            gallery_sort: "recent".into(),
            recent_games: vec!["gymls.mrp".into(), "mpc.mrp".into()],
        };

        let json = serde_json::to_string_pretty(&original).unwrap();
        let loaded: EmulatorSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.sound_enabled, false);
        assert_eq!(loaded.sound_volume, 75);
        assert_eq!(loaded.audio_player, "simple");
        assert_eq!(loaded.theme, "light");
        assert_eq!(loaded.resolution, "240x320");
        assert_eq!(loaded.zoom, "fit");
        assert_eq!(loaded.rotation, 1);
        assert_eq!(loaded.filter, "point");
        assert_eq!(loaded.show_fps, true);
        assert_eq!(loaded.speed, "1.5");
        assert_eq!(loaded.heap_size, 16384);
        assert_eq!(loaded.keypad_side, "reverse");
        assert_eq!(loaded.btn_cross, 20);
        assert_eq!(loaded.btn_circle, 18);
        assert_eq!(loaded.btn_square, 5);
        assert_eq!(loaded.btn_triangle, 17);
        assert_eq!(loaded.btn_shoulders, "softkeys");
        assert_eq!(loaded.gallery_sort, "recent");
        assert_eq!(loaded.recent_games, vec!["gymls.mrp".to_string(), "mpc.mrp".to_string()]);
    }

    #[test]
    fn test_partial_json_deserialization() {
        let json = r#"{"soundVolume": 50, "showFps": true}"#;
        let loaded: EmulatorSettings = serde_json::from_str(json).unwrap();
        assert_eq!(loaded.sound_volume, 50);
        assert_eq!(loaded.show_fps, true);
        assert_eq!(loaded.sound_enabled, true); // default
        assert_eq!(loaded.speed, "1"); // default
        assert_eq!(loaded.gallery_sort, "default");
        assert!(loaded.recent_games.is_empty());
    }

    #[test]
    fn test_record_recent_game_dedup_and_cap() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let temp_dir = std::env::temp_dir().join(format!("mrp-test-recent-{}", std::process::id()));
        let games_dir = temp_dir.join("games");
        let _ = fs::create_dir_all(&games_dir);

        let mut base = EmulatorSettings::default();
        base.gallery_sort = "recent".into();
        save_settings(&games_dir, &base).unwrap();

        record_recent_game(&games_dir, "alpha.mrp");
        record_recent_game(&games_dir, "beta.mrp");
        record_recent_game(&games_dir, "ALPHA.MRP");

        let reloaded = load_settings(&games_dir);
        assert_eq!(reloaded.gallery_sort, "recent");
        assert_eq!(reloaded.recent_games, vec!["ALPHA.MRP".to_string(), "beta.mrp".to_string()]);

        for i in 0..80 {
            record_recent_game(&games_dir, &format!("game-{i:03}.mrp"));
        }
        let capped = load_settings(&games_dir);
        assert_eq!(capped.recent_games.len(), MAX_RECENT_GAMES);
        assert_eq!(capped.recent_games[0], "game-079.mrp");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_save_and_load_settings_file() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let temp_dir = std::env::temp_dir().join(format!("mrp-test-settings-{}", std::process::id()));
        let games_dir = temp_dir.join("games");
        let _ = fs::create_dir_all(&games_dir);

        let mut s = EmulatorSettings::default();
        s.sound_volume = 42;
        s.speed = "2".into();
        s.show_fps = true;

        assert!(save_settings(&games_dir, &s).is_ok());

        let reloaded = load_settings(&games_dir);
        assert_eq!(reloaded.sound_volume, 42);
        assert_eq!(reloaded.speed, "2");
        assert_eq!(reloaded.show_fps, true);

        // Test corruption recovery: if games/config.json is 0 bytes or corrupted, it falls back to parent config
        let _ = fs::write(games_dir.join("config.json"), b"");
        let recovered = load_settings(&games_dir);
        assert_eq!(recovered.sound_volume, 42);
        assert_eq!(recovered.speed, "2");
        assert_eq!(recovered.show_fps, true);

        // Test trailing junk recovery (simulate libc ignoring O_TRUNC and leaving old trailing bytes)
        let corrupt_json = b"{\"soundVolume\": 88, \"theme\": \"light\"} trailing garbage! \0\0";
        let _ = fs::write(temp_dir.join("config.json"), corrupt_json);
        let recovered_junk = load_settings(&games_dir);
        assert_eq!(recovered_junk.sound_volume, 88);
        assert_eq!(recovered_junk.theme, "light");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_async_settings_saver_coalesces_and_flushes() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let temp_dir = std::env::temp_dir().join(format!("mrp-test-async-settings-{}", std::process::id()));
        let games_dir = temp_dir.join("games");
        let _ = fs::create_dir_all(&games_dir);

        for vol in [10u8, 30, 55, 77] {
            let mut s = EmulatorSettings::default();
            s.sound_volume = vol;
            s.gallery_sort = "name_asc".into();
            enqueue_async_save(&games_dir, &s);
        }
        flush_pending_saves();

        let reloaded = load_settings(&games_dir);
        assert_eq!(reloaded.sound_volume, 77);
        assert_eq!(reloaded.gallery_sort, "name_asc");
        let _ = fs::remove_dir_all(&temp_dir);
    }
}
