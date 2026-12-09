/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
// Adapted for SDL2 and the RGB565 Mythroad framebuffer from:
// https://github.com/libsdl-org/SDL_ttf/blob/main/examples/editbox.c
use crate::font::{Font, GlyphBitmap};
use crate::fs::Fs;
use crate::t9_pinyin::{self, T9Candidate};
use crate::window::{Event, Window};
use crate::window_types::{Keycode, MrKey};
use std::ops::Range;
use std::time::{Duration, Instant};

const MARGIN: i32 = 8;
const HEADER_HEIGHT: i32 = 25;
const FOOTER_HEIGHT: i32 = 25;
const SYLLABLE_BAR_HEIGHT: i32 = 20;
const CANDIDATE_BAR_HEIGHT: i32 = 24;
const HINT_BAR_HEIGHT: i32 = 18;
const LINE_HEIGHT: i32 = 19;
const GLYPH_HEIGHT: i32 = 16;
const CAND_ARROW_WIDTH: i32 = 22;
const MODE_PILL_WIDTH: i32 = 46;

const MULTITAP_TIMEOUT: Duration = Duration::from_millis(750);
const DELETE_HOLD_DELAY: Duration = Duration::from_millis(320);
const DELETE_REPEAT_INTERVAL: Duration = Duration::from_millis(60);
const DELETE_PHASE_PAUSE: Duration = Duration::from_millis(180);

// Mythroad `mr_editCreate` `type` constants.
pub(crate) const MR_EDIT_ANY: i32 = 0;
pub(crate) const MR_EDIT_NUMERIC: i32 = 1;
pub(crate) const MR_EDIT_PASSWORD: i32 = 2;

const COLOR_PANEL: u16 = 0xffff;
const COLOR_HEADER: u16 = 0x2104;
const COLOR_TEXT: u16 = 0x1082;
const COLOR_MUTED: u16 = 0x6b4d;
const COLOR_SELECTION: u16 = 0x9e7f;
const COLOR_COMPOSITION: u16 = 0x045f;
const COLOR_BAR_BG: u16 = 0xef7d;
const COLOR_CAND_BG: u16 = 0xf7be;
const COLOR_BORDER: u16 = 0xce59;
const COLOR_ACCENT_RED: u16 = 0xd1a5;
const COLOR_ACCENT_BLUE: u16 = 0x1b7c;
const COLOR_ACCENT_TEAL: u16 = 0x1ca9;
const COLOR_FOOTER_MID: u16 = 0xbdf7;

const PUNCTUATION_LIST: &[char] = &[
    '，', '。', '！', '？', '：', '；', '、', '~', '～', '（', '）', '“', '”', '…', '·', '—',
    '《', '》', '.', ',', '!', '?', ':', '@', '-', '_', '/', '+', '*', '#', '(', ')', ' ',
];

pub(crate) const EDIT_HANDLE: i32 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EditResult {
    None,
    Ok,
    Cancel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputMode {
    Pinyin,
    Lower,
    Upper,
    Numeric,
}

impl InputMode {
    fn label(self) -> &'static str {
        match self {
            Self::Pinyin => "拼",
            Self::Lower => "abc",
            Self::Upper => "ABC",
            Self::Numeric => "123",
        }
    }

    fn badge_color(self) -> u16 {
        match self {
            Self::Pinyin => COLOR_ACCENT_RED,
            Self::Lower | Self::Upper => COLOR_ACCENT_BLUE,
            Self::Numeric => COLOR_ACCENT_TEAL,
        }
    }

    fn next(self, edit_type: i32) -> Self {
        match edit_type {
            MR_EDIT_NUMERIC => Self::Numeric,
            MR_EDIT_PASSWORD => match self {
                Self::Lower => Self::Upper,
                Self::Upper => Self::Numeric,
                Self::Numeric | Self::Pinyin => Self::Lower,
            },
            _ => match self {
                Self::Pinyin => Self::Lower,
                Self::Lower => Self::Upper,
                Self::Upper => Self::Numeric,
                Self::Numeric => Self::Pinyin,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FooterZone {
    Left,
    Center,
    Right,
}

struct Line {
    range: Range<usize>,
    width: i32,
}

struct PageLayout {
    page_index: usize,
    total_pages: usize,
    cells: Vec<(usize, i32, i32)>,
}

pub(crate) struct EditBox {
    title: Vec<u16>,
    edit_type: i32,
    mode: InputMode,

    // Committed UCS-2 text and selection state.
    text: Vec<u16>,
    cursor: usize,
    anchor: usize,

    // Selects the visual side of an ambiguous cursor at a soft wrap.
    cursor_downstream: bool,

    // IME / multi-tap preedit text is kept separate from committed text.
    composition: Vec<u16>,
    composition_cursor: usize,

    // Built-in smart T9 continuous Pinyin state.
    t9_digits: String,
    t9_syllables: Vec<String>,
    t9_syllable_idx: usize,
    t9_syllable_locked: bool,
    t9_candidates: Vec<T9Candidate>,
    t9_cand_idx: usize,

    // Contextual next-word association state (联想输入).
    assoc_items: Vec<String>,
    assoc_idx: usize,
    assoc_focused: bool,

    // Built-in punctuation picker state (`*` or `1`).
    punct_open: bool,
    punct_idx: usize,

    // Classic 9-key multi-tap state (`abc` / `ABC`).
    multitap_key: Option<MrKey>,
    multitap_idx: usize,
    multitap_at: Option<Instant>,

    max_units: usize,
    width: u32,
    height: u32,

    // The editor is composited over a snapshot of the guest framebuffer.
    background: Vec<u8>,
    frame: Vec<u8>,

    // View, redraw dirty tracking, and pointer interaction state.
    scroll_line: usize,
    dragging: bool,
    footer_pressed: Option<FooterZone>,
    delete_key_held: bool,
    delete_touch_held: bool,
    delete_touch_repeated: bool,
    delete_next_repeat: Option<Instant>,
    finished: bool,
    dirty: bool,
    last_blink_on: bool,
    last_action: Instant,
}

impl EditBox {
    pub(crate) fn new(
        title: Vec<u16>,
        mut text: Vec<u16>,
        edit_type: i32,
        max_size: i32,
        width: u32,
        height: u32,
        background: Vec<u8>,
    ) -> Self {
        let max_units = usize::try_from(max_size.clamp(1, 65_535)).unwrap_or(1);
        text.truncate(max_units);
        let cursor = text.len();
        let mode = match edit_type {
            MR_EDIT_NUMERIC => InputMode::Numeric,
            MR_EDIT_PASSWORD => InputMode::Lower,
            _ => InputMode::Pinyin,
        };
        let mut edit = Self {
            title,
            edit_type,
            mode,
            text,
            cursor,
            anchor: cursor,
            cursor_downstream: false,
            composition: Vec::new(),
            composition_cursor: 0,
            t9_digits: String::new(),
            t9_syllables: Vec::new(),
            t9_syllable_idx: 0,
            t9_syllable_locked: false,
            t9_candidates: Vec::new(),
            t9_cand_idx: 0,
            assoc_items: Vec::new(),
            assoc_idx: 0,
            assoc_focused: false,
            punct_open: false,
            punct_idx: 0,
            multitap_key: None,
            multitap_idx: 0,
            multitap_at: None,
            max_units,
            width,
            height,
            frame: background.clone(),
            background,
            scroll_line: 0,
            dragging: false,
            footer_pressed: None,
            delete_key_held: false,
            delete_touch_held: false,
            delete_touch_repeated: false,
            delete_next_repeat: None,
            finished: false,
            dirty: true,
            last_blink_on: true,
            last_action: Instant::now(),
        };
        edit.normalize_cursor();
        edit
    }

    pub(crate) fn text(&self) -> &[u16] {
        &self.text
    }

    pub(crate) fn frame(&self) -> &[u8] {
        &self.frame
    }

    pub(crate) fn background(&self) -> &[u8] {
        &self.background
    }

    /// Refresh the saved background snapshot while the modal editbox is open
    /// so closing it reveals the latest live online game frame immediately.
    pub(crate) fn update_background(&mut self, display_buf: &[u8]) {
        if display_buf.len() == self.background.len() {
            self.background.copy_from_slice(display_buf);
        }
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(crate) fn is_delete_repeating(&self) -> bool {
        self.delete_next_repeat.is_some()
    }

    fn can_repeat_delete(&self) -> bool {
        !self.punct_open
            && !(self.is_assoc_visible() && self.assoc_focused)
            && (self.is_t9_active()
                || self.multitap_key.is_some()
                || self.selection().is_some()
                || !self.text.is_empty())
    }

    fn start_delete_hold(&mut self, now: Instant) {
        self.delete_next_repeat = Some(now + DELETE_HOLD_DELAY);
    }

    fn stop_delete_hold(&mut self) {
        self.delete_key_held = false;
        self.delete_touch_held = false;
        self.delete_touch_repeated = false;
        self.delete_next_repeat = None;
    }

    /// Delete one unit during long-press rapid deletion.
    /// Never cancels/closes the dialog when text becomes empty.
    /// Returns `(text_changed, keep_repeating, phase_pause)`.
    fn delete_step_for_repeat(&mut self) -> (bool, bool, bool) {
        if self.is_t9_active() {
            self.t9_digits.pop();
            self.t9_syllable_locked = false;
            if self.t9_digits.is_empty() {
                self.clear_t9();
                self.refresh_associations();
                return (false, !self.text.is_empty(), true);
            }
            self.refresh_t9_query();
            return (false, true, false);
        }
        if self.cancel_multitap() {
            return (false, !self.text.is_empty(), true);
        }
        if self.selection().is_some() || !self.text.is_empty() {
            self.clear_assoc();
            if self.cursor > 0 || self.selection().is_some() {
                self.backspace();
            } else {
                self.delete_forward();
            }
            return (true, !self.text.is_empty(), false);
        }
        (false, false, false)
    }

    /// Periodic tick check for on-demand redraw, multi-tap auto-commit, and hold-delete repeat.
    /// Returns `(needs_render, text_changed)`.
    pub(crate) fn tick_needs_render(&mut self) -> (bool, bool) {
        self.tick_needs_render_at(Instant::now())
    }

    fn tick_needs_render_at(&mut self, now: Instant) -> (bool, bool) {
        let mut text_changed = false;
        if let Some(at) = self.multitap_at {
            if now.saturating_duration_since(at) >= MULTITAP_TIMEOUT {
                if self.commit_multitap() {
                    text_changed = true;
                }
                self.dirty = true;
            }
        }
        if (self.delete_key_held || self.delete_touch_held)
            && self.delete_next_repeat.is_some_and(|next_at| now >= next_at)
        {
            let (changed, keep_repeating, phase_pause) = self.delete_step_for_repeat();
            if self.delete_touch_held {
                self.delete_touch_repeated = true;
            }
            if changed {
                text_changed = true;
            }
            self.normalize_cursor();
            self.last_action = now;
            self.dirty = true;
            if keep_repeating {
                let step_delay = if phase_pause {
                    DELETE_PHASE_PAUSE
                } else {
                    DELETE_REPEAT_INTERVAL
                };
                self.delete_next_repeat = Some(now + step_delay);
            } else {
                self.delete_next_repeat = None;
            }
        }
        let blink_on = self.cursor_blink_on_at(now);
        let needs_render = self.dirty || blink_on != self.last_blink_on;
        (needs_render, text_changed)
    }

    fn cursor_blink_on(&self) -> bool {
        self.cursor_blink_on_at(Instant::now())
    }

    fn cursor_blink_on_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_action).as_millis() % 1000 < 550
    }

    fn is_t9_active(&self) -> bool {
        !self.t9_digits.is_empty()
    }

    fn is_assoc_visible(&self) -> bool {
        self.mode == InputMode::Pinyin
            && !self.punct_open
            && !self.is_t9_active()
            && !self.assoc_items.is_empty()
    }

    fn is_two_row_bar_visible(&self) -> bool {
        self.punct_open || self.is_t9_active() || self.is_assoc_visible()
    }

    fn is_selecting_candidate(&self) -> bool {
        self.punct_open || self.is_t9_active() || (self.is_assoc_visible() && self.assoc_focused)
    }

    fn has_cancel_center(&self) -> bool {
        self.punct_open
            || self.is_t9_active()
            || self.multitap_key.is_some()
            || !self.text.is_empty()
    }

    fn panel_height(&self) -> i32 {
        if self.is_two_row_bar_visible() {
            SYLLABLE_BAR_HEIGHT + CANDIDATE_BAR_HEIGHT
        } else {
            HINT_BAR_HEIGHT
        }
    }

    fn clear_t9(&mut self) {
        self.t9_digits.clear();
        self.t9_syllables.clear();
        self.t9_syllable_idx = 0;
        self.t9_syllable_locked = false;
        self.t9_candidates.clear();
        self.t9_cand_idx = 0;
    }

    fn clear_assoc(&mut self) {
        self.assoc_items.clear();
        self.assoc_idx = 0;
        self.assoc_focused = false;
    }

    fn refresh_t9_query(&mut self) {
        if self.t9_digits.is_empty() {
            self.clear_t9();
            return;
        }
        let selected = if self.t9_syllable_locked {
            self.t9_syllables.get(self.t9_syllable_idx).map(String::as_str)
        } else {
            None
        };
        let res = t9_pinyin::query_t9(&self.t9_digits, selected);
        if !self.t9_syllable_locked {
            self.t9_syllables = res.syllables;
            self.t9_syllable_idx = 0;
        } else if self.t9_syllable_idx >= self.t9_syllables.len() {
            self.t9_syllables = res.syllables;
            self.t9_syllable_idx = 0;
            self.t9_syllable_locked = false;
        }
        self.t9_candidates = res.candidates;
        self.t9_cand_idx = 0;
    }

    fn refresh_associations(&mut self) {
        if self.mode != InputMode::Pinyin || self.edit_type == MR_EDIT_PASSWORD {
            self.clear_assoc();
            return;
        }
        let end = self.cursor.min(self.text.len());
        let start = end.saturating_sub(4);
        let prefix = String::from_utf16_lossy(&self.text[start..end]);
        self.assoc_items = t9_pinyin::associate_t9(&prefix);
        self.assoc_idx = 0;
        self.assoc_focused = false;
    }

    fn commit_multitap(&mut self) -> bool {
        let had = self.multitap_key.take().is_some();
        self.multitap_idx = 0;
        self.multitap_at = None;
        if had && !self.composition.is_empty() {
            let comp = std::mem::take(&mut self.composition);
            self.composition_cursor = 0;
            self.insert_units(&comp);
            return true;
        }
        false
    }

    fn cancel_multitap(&mut self) -> bool {
        let had = self.multitap_key.take().is_some();
        self.multitap_idx = 0;
        self.multitap_at = None;
        if had {
            self.composition.clear();
            self.composition_cursor = 0;
        }
        had
    }

    fn cycle_mode(&mut self) {
        if self.edit_type == MR_EDIT_NUMERIC {
            return;
        }
        self.commit_multitap();
        self.clear_t9();
        self.clear_assoc();
        self.punct_open = false;
        self.mode = self.mode.next(self.edit_type);
    }

    fn open_punctuation(&mut self) {
        if self.edit_type == MR_EDIT_NUMERIC {
            return;
        }
        self.commit_multitap();
        self.clear_t9();
        self.clear_assoc();
        self.punct_open = true;
        self.punct_idx = 0;
    }

    fn commit_selected_t9(&mut self) -> bool {
        let Some(cand) = self.t9_candidates.get(self.t9_cand_idx).cloned() else {
            self.clear_t9();
            return false;
        };
        self.insert_utf8(&cand.text);
        let consumed = cand.consumed_digits.min(self.t9_digits.len());
        let remainder = self.t9_digits[consumed..].to_owned();
        if remainder.is_empty() {
            self.clear_t9();
            self.refresh_associations();
        } else {
            self.t9_digits = remainder;
            self.t9_syllable_locked = false;
            self.t9_syllable_idx = 0;
            self.refresh_t9_query();
        }
        true
    }

    fn commit_selected_assoc(&mut self) -> bool {
        let Some(word) = self.assoc_items.get(self.assoc_idx).cloned() else {
            self.clear_assoc();
            return false;
        };
        self.insert_utf8(&word);
        self.refresh_associations();
        true
    }

    fn commit_selected_punct(&mut self) -> bool {
        if let Some(&ch) = PUNCTUATION_LIST.get(self.punct_idx) {
            self.insert_char(ch);
            self.punct_open = false;
            true
        } else {
            self.punct_open = false;
            false
        }
    }

    fn insert_char(&mut self, ch: char) {
        let value = ch as u32;
        if value == 0 {
            return;
        }
        let unit = if value <= u16::MAX as u32 {
            value as u16
        } else {
            0xfffd
        };
        self.insert_units(&[unit]);
    }

    fn active_candidate_labels(&self) -> Vec<String> {
        if self.punct_open {
            PUNCTUATION_LIST.iter().map(|c| c.to_string()).collect()
        } else if self.is_t9_active() {
            self.t9_candidates.iter().map(|c| c.text.clone()).collect()
        } else if self.is_assoc_visible() {
            self.assoc_items.clone()
        } else {
            Vec::new()
        }
    }

    fn compute_candidate_page_layout(&self, labels: &[String], active_idx: usize) -> PageLayout {
        let usable = (self.width as i32 - CAND_ARROW_WIDTH * 2).max(24);
        let mut pages: Vec<Vec<(usize, i32, i32)>> = Vec::new();
        let mut cur_page: Vec<(usize, i32, i32)> = Vec::new();
        let mut x = CAND_ARROW_WIDTH;

        for (idx, label) in labels.iter().enumerate() {
            let units: Vec<u16> = label.encode_utf16().collect();
            let w = (text_width(&units).max(16) + 8).min(usable);
            if !cur_page.is_empty() && (x - CAND_ARROW_WIDTH) + w > usable {
                pages.push(cur_page);
                cur_page = Vec::new();
                x = CAND_ARROW_WIDTH;
            }
            cur_page.push((idx, x, x + w));
            x += w;
        }
        if !cur_page.is_empty() {
            pages.push(cur_page);
        }
        if pages.is_empty() {
            return PageLayout {
                page_index: 0,
                total_pages: 1,
                cells: Vec::new(),
            };
        }
        let total_pages = pages.len();
        let clamped_active = active_idx.min(labels.len().saturating_sub(1));
        let page_index = pages
            .iter()
            .position(|p| p.iter().any(|&(i, _, _)| i == clamped_active))
            .unwrap_or(0);
        PageLayout {
            page_index,
            total_pages,
            cells: pages.swap_remove(page_index),
        }
    }

    fn move_picker_candidate(&mut self, delta: isize) {
        let len = if self.punct_open {
            PUNCTUATION_LIST.len()
        } else if self.is_t9_active() {
            self.t9_candidates.len()
        } else if self.is_assoc_visible() {
            self.assoc_items.len()
        } else {
            0
        };
        if len == 0 {
            return;
        }
        let idx = if self.punct_open {
            &mut self.punct_idx
        } else if self.is_t9_active() {
            &mut self.t9_cand_idx
        } else {
            &mut self.assoc_idx
        };
        *idx = (*idx as isize + delta).rem_euclid(len as isize) as usize;
    }

    fn page_picker(&mut self, delta_pages: isize) {
        let labels = self.active_candidate_labels();
        if labels.is_empty() {
            return;
        }
        let usable = (self.width as i32 - CAND_ARROW_WIDTH * 2).max(24);
        let mut page_starts: Vec<usize> = Vec::new();
        let mut x = 0i32;
        for (idx, label) in labels.iter().enumerate() {
            let units: Vec<u16> = label.encode_utf16().collect();
            let w = (text_width(&units).max(16) + 8).min(usable);
            if idx == 0 || x + w > usable {
                page_starts.push(idx);
                x = w;
            } else {
                x += w;
            }
        }
        if page_starts.len() <= 1 {
            return;
        }
        let active = if self.punct_open {
            &mut self.punct_idx
        } else if self.is_t9_active() {
            &mut self.t9_cand_idx
        } else {
            &mut self.assoc_idx
        };
        let cur_page = page_starts
            .iter()
            .rposition(|&start| start <= *active)
            .unwrap_or(0);
        let next_page = (cur_page as isize + delta_pages).rem_euclid(page_starts.len() as isize) as usize;
        *active = page_starts[next_page];
    }

    fn handle_mr_key(&mut self, key: MrKey) -> EditResult {
        // Expire any timed-out multi-tap character before handling a new keypress.
        if let Some(at) = self.multitap_at {
            if at.elapsed() >= MULTITAP_TIMEOUT {
                self.commit_multitap();
            }
        }

        match key {
            MrKey::Pound => {
                self.cycle_mode();
                EditResult::None
            }
            MrKey::Star => {
                if self.edit_type == MR_EDIT_NUMERIC {
                    return EditResult::None;
                }
                if self.punct_open {
                    self.punct_open = false;
                } else {
                    self.open_punctuation();
                }
                EditResult::None
            }
            MrKey::Left => {
                if self.punct_open || self.is_t9_active() {
                    self.move_picker_candidate(-1);
                } else if self.is_assoc_visible() && self.assoc_focused {
                    self.move_picker_candidate(-1);
                } else {
                    self.clear_assoc();
                    self.commit_multitap();
                    self.move_horizontal(false, false);
                }
                EditResult::None
            }
            MrKey::Right => {
                if self.punct_open || self.is_t9_active() {
                    self.move_picker_candidate(1);
                } else if self.is_assoc_visible() {
                    if !self.assoc_focused {
                        self.assoc_focused = true;
                        self.assoc_idx = 0;
                    } else {
                        self.move_picker_candidate(1);
                    }
                } else {
                    self.commit_multitap();
                    self.move_horizontal(true, false);
                }
                EditResult::None
            }
            MrKey::Up => {
                if self.punct_open {
                    self.page_picker(-1);
                } else if self.is_t9_active() {
                    if !self.t9_syllables.is_empty() {
                        self.t9_syllable_locked = true;
                        self.t9_syllable_idx = (self.t9_syllable_idx + self.t9_syllables.len() - 1)
                            % self.t9_syllables.len();
                        self.refresh_t9_query();
                    }
                } else if self.is_assoc_visible() && self.assoc_focused {
                    self.assoc_focused = false;
                } else {
                    self.clear_assoc();
                    self.commit_multitap();
                    self.move_vertical(-1, false);
                }
                EditResult::None
            }
            MrKey::Down => {
                if self.punct_open {
                    self.page_picker(1);
                } else if self.is_t9_active() {
                    if !self.t9_syllables.is_empty() {
                        self.t9_syllable_locked = true;
                        self.t9_syllable_idx = (self.t9_syllable_idx + 1) % self.t9_syllables.len();
                        self.refresh_t9_query();
                    }
                } else if self.is_assoc_visible() && !self.assoc_focused {
                    self.assoc_focused = true;
                    self.assoc_idx = 0;
                } else if self.is_assoc_visible() && self.assoc_focused {
                    self.page_picker(1);
                } else {
                    self.commit_multitap();
                    self.move_vertical(1, false);
                }
                EditResult::None
            }
            MrKey::Select => {
                if self.punct_open {
                    self.commit_selected_punct();
                    EditResult::None
                } else if self.is_t9_active() {
                    self.commit_selected_t9();
                    EditResult::None
                } else if self.is_assoc_visible() && self.assoc_focused {
                    self.commit_selected_assoc();
                    EditResult::None
                } else if self.multitap_key.is_some() {
                    self.commit_multitap();
                    EditResult::None
                } else {
                    self.finish(EditResult::Ok)
                }
            }
            MrKey::SoftLeft => self.trigger_soft_left(),
            MrKey::SoftRight | MrKey::Clear => self.trigger_soft_right(),
            MrKey::Num0
            | MrKey::Num1
            | MrKey::Num2
            | MrKey::Num3
            | MrKey::Num4
            | MrKey::Num5
            | MrKey::Num6
            | MrKey::Num7
            | MrKey::Num8
            | MrKey::Num9 => self.handle_digit_key(key),
            _ => EditResult::None,
        }
    }

    fn trigger_soft_left(&mut self) -> EditResult {
        if self.punct_open {
            self.commit_selected_punct();
            EditResult::None
        } else if self.is_t9_active() {
            self.commit_selected_t9();
            EditResult::None
        } else if self.is_assoc_visible() && self.assoc_focused {
            self.commit_selected_assoc();
            EditResult::None
        } else {
            self.commit_multitap();
            self.finish(EditResult::Ok)
        }
    }

    fn trigger_soft_right(&mut self) -> EditResult {
        if self.punct_open {
            self.punct_open = false;
            EditResult::None
        } else if self.is_t9_active() {
            self.t9_digits.pop();
            self.t9_syllable_locked = false;
            if self.t9_digits.is_empty() {
                self.clear_t9();
                self.refresh_associations();
            } else {
                self.refresh_t9_query();
            }
            EditResult::None
        } else if self.is_assoc_visible() && self.assoc_focused {
            self.assoc_focused = false;
            EditResult::None
        } else if self.cancel_multitap() {
            EditResult::None
        } else if self.selection().is_some() || !self.text.is_empty() {
            self.clear_assoc();
            if self.cursor > 0 || self.selection().is_some() {
                self.backspace();
            } else {
                self.delete_forward();
            }
            EditResult::None
        } else {
            EditResult::Cancel
        }
    }

    fn handle_digit_key(&mut self, key: MrKey) -> EditResult {
        // When punctuation picker is open, 0 flips page and 1..=9 picks visible punctuation on current page.
        if self.punct_open {
            if key == MrKey::Num0 {
                self.page_picker(1);
                return EditResult::None;
            }
            if let Some(digit) = mrkey_digit(key) {
                let slot = (digit - b'1') as usize;
                let labels = self.active_candidate_labels();
                let layout = self.compute_candidate_page_layout(&labels, self.punct_idx);
                if let Some(&(real_idx, _, _)) = layout.cells.get(slot) {
                    self.punct_idx = real_idx;
                    self.commit_selected_punct();
                }
            }
            return EditResult::None;
        }

        match self.mode {
            InputMode::Numeric => {
                if let Some(d) = mrkey_digit(key) {
                    self.insert_char(d as char);
                }
            }
            InputMode::Lower | InputMode::Upper => {
                let Some(chars) = multitap_chars(key, self.mode == InputMode::Upper) else {
                    return EditResult::None;
                };
                if self.multitap_key == Some(key) {
                    self.multitap_idx = (self.multitap_idx + 1) % chars.len();
                } else {
                    self.commit_multitap();
                    self.delete_selection();
                    self.multitap_key = Some(key);
                    self.multitap_idx = 0;
                }
                let ch = chars.as_bytes()[self.multitap_idx] as char;
                self.composition = vec![ch as u16];
                self.composition_cursor = 1;
                self.multitap_at = Some(Instant::now());
            }
            InputMode::Pinyin => match key {
                MrKey::Num0 => {
                    if self.is_t9_active() || (self.is_assoc_visible() && self.assoc_focused) {
                        self.page_picker(1);
                    } else {
                        self.clear_assoc();
                        self.insert_char(' ');
                    }
                }
                MrKey::Num1 => {
                    if self.is_t9_active() {
                        if !self.t9_syllables.is_empty() {
                            self.t9_syllable_locked = true;
                            self.t9_syllable_idx =
                                (self.t9_syllable_idx + 1) % self.t9_syllables.len();
                            self.refresh_t9_query();
                        }
                    } else {
                        self.open_punctuation();
                    }
                }
                MrKey::Num2
                | MrKey::Num3
                | MrKey::Num4
                | MrKey::Num5
                | MrKey::Num6
                | MrKey::Num7
                | MrKey::Num8
                | MrKey::Num9 => {
                    if self.t9_digits.len() >= t9_pinyin::MAX_T9_DIGITS {
                        return EditResult::None;
                    }
                    let Some(d) = mrkey_digit(key) else {
                        return EditResult::None;
                    };
                    let mut next = self.t9_digits.clone();
                    next.push(d as char);
                    if t9_pinyin::has_t9_continuation(&next) {
                        self.clear_assoc();
                        self.t9_digits = next;
                        self.t9_syllable_locked = false;
                        self.t9_syllable_idx = 0;
                        self.refresh_t9_query();
                    }
                }
                _ => {}
            },
        }
        EditResult::None
    }

    fn footer_zone_at(&self, x: f32, y: f32) -> Option<FooterZone> {
        let footer_y = (self.height as i32 - FOOTER_HEIGHT) as f32;
        if y < footer_y {
            return None;
        }
        let w = self.width as f32;
        if self.has_cancel_center() {
            if x < w / 3.0 {
                Some(FooterZone::Left)
            } else if x < w * 2.0 / 3.0 {
                Some(FooterZone::Center)
            } else {
                Some(FooterZone::Right)
            }
        } else if x < w / 2.0 {
            Some(FooterZone::Left)
        } else {
            Some(FooterZone::Right)
        }
    }

    /// Compute horizontal pill layouts `(syllable_index, x_start, x_end)` for visible syllables.
    fn visible_syllable_pills(&self) -> Vec<(usize, i32, i32)> {
        if !self.is_t9_active() || self.t9_syllables.is_empty() {
            return Vec::new();
        }
        let digits_w = (self.t9_digits.len().min(8) as i32 * 8) + 12;
        let max_x = (self.width as i32 - digits_w).max(60);
        let mut start = 0usize;
        loop {
            let mut x = 4i32;
            let mut fits_selected = false;
            let mut pills = Vec::new();
            for (idx, syl) in self.t9_syllables.iter().enumerate().skip(start) {
                let w = ((syl.len() as i32) * 8 + 8).min(max_x - 4);
                if x + w > max_x && !pills.is_empty() {
                    break;
                }
                pills.push((idx, x, x + w));
                if idx == self.t9_syllable_idx {
                    fits_selected = true;
                }
                x += w + 3;
            }
            if fits_selected || start >= self.t9_syllable_idx {
                return pills;
            }
            start += 1;
        }
    }

    fn handle_picker_touch(&mut self, x: i32, y: i32) -> bool {
        if !self.is_two_row_bar_visible() {
            return false;
        }
        let footer_y = self.height as i32 - FOOTER_HEIGHT;
        let cand_y = footer_y - CANDIDATE_BAR_HEIGHT;
        let syl_y = cand_y - SYLLABLE_BAR_HEIGHT;
        if y < syl_y || y >= footer_y {
            return false;
        }
        if y < cand_y {
            // Syllable row tap
            if self.is_t9_active() {
                for (idx, x0, x1) in self.visible_syllable_pills() {
                    if x >= x0 && x < x1 {
                        self.t9_syllable_locked = true;
                        self.t9_syllable_idx = idx;
                        self.refresh_t9_query();
                        break;
                    }
                }
            }
            return true;
        }
        // Candidate row tap
        if x < CAND_ARROW_WIDTH {
            self.page_picker(-1);
            return true;
        }
        if x >= self.width as i32 - CAND_ARROW_WIDTH {
            self.page_picker(1);
            return true;
        }
        let labels = self.active_candidate_labels();
        let active = if self.punct_open {
            self.punct_idx
        } else if self.is_t9_active() {
            self.t9_cand_idx
        } else {
            self.assoc_idx
        };
        let layout = self.compute_candidate_page_layout(&labels, active);
        for (idx, x0, x1) in layout.cells {
            if x >= x0 && x < x1 {
                if self.punct_open {
                    self.punct_idx = idx;
                    self.commit_selected_punct();
                } else if self.is_t9_active() {
                    self.t9_cand_idx = idx;
                    self.commit_selected_t9();
                } else if self.is_assoc_visible() {
                    self.assoc_idx = idx;
                    self.commit_selected_assoc();
                }
                break;
            }
        }
        true
    }

    // Handle one input event (keypad, touch, or desktop IME) and report dialog completion.
    pub(crate) fn handle_event(&mut self, event: &Event, window: &Window) -> EditResult {
        if self.finished {
            return EditResult::None;
        }
        let result = match event {
            Event::KeyDown(key) => {
                if matches!(key, MrKey::SoftRight | MrKey::Clear) {
                    let arm_hold = self.can_repeat_delete();
                    let res = self.handle_mr_key(*key);
                    if arm_hold && res == EditResult::None && self.can_repeat_delete() {
                        self.delete_key_held = true;
                        self.start_delete_hold(Instant::now());
                    } else {
                        self.delete_key_held = false;
                        if !self.delete_touch_held {
                            self.delete_next_repeat = None;
                        }
                    }
                    res
                } else {
                    self.stop_delete_hold();
                    self.handle_mr_key(*key)
                }
            }
            Event::KeyUp(key) => {
                if matches!(key, MrKey::SoftRight | MrKey::Clear) && self.delete_key_held {
                    self.delete_key_held = false;
                    if !self.delete_touch_held {
                        self.delete_next_repeat = None;
                    }
                }
                return EditResult::None;
            }
            Event::TextInput(text) => {
                self.stop_delete_hold();
                self.cancel_multitap();
                self.clear_t9();
                self.clear_assoc();
                self.punct_open = false;
                self.composition.clear();
                self.insert_utf8(text);
                EditResult::None
            }
            Event::TextEditing {
                text,
                start,
                length,
            } => {
                self.stop_delete_hold();
                self.cancel_multitap();
                self.update_composition(text, *start, *length);
                EditResult::None
            }
            Event::TextKeyDown {
                keycode,
                shift,
                ctrl,
            } => {
                self.stop_delete_hold();
                self.cancel_multitap();
                self.clear_assoc();
                self.handle_key(*keycode, *shift, *ctrl, window)
            }
            Event::MouseDown((x, y)) => {
                // Header right badge cycles input mode on tap.
                if *y < HEADER_HEIGHT as f32
                    && *x >= (self.width as i32 - MODE_PILL_WIDTH - 6) as f32
                {
                    self.stop_delete_hold();
                    self.dragging = false;
                    self.footer_pressed = None;
                    self.cycle_mode();
                    EditResult::None
                } else if let Some(zone) = self.footer_zone_at(*x, *y) {
                    self.dragging = false;
                    self.footer_pressed = Some(zone);
                    if zone == FooterZone::Right && self.can_repeat_delete() {
                        self.delete_touch_held = true;
                        self.delete_touch_repeated = false;
                        self.start_delete_hold(Instant::now());
                    } else {
                        self.stop_delete_hold();
                    }
                    EditResult::None
                } else if self.handle_picker_touch(*x as i32, *y as i32) {
                    self.stop_delete_hold();
                    self.dragging = false;
                    self.footer_pressed = None;
                    EditResult::None
                } else if *y >= HEADER_HEIGHT as f32
                    && *y < (self.height as i32 - FOOTER_HEIGHT - self.panel_height()) as f32
                {
                    self.stop_delete_hold();
                    self.commit_multitap();
                    self.clear_assoc();
                    (self.cursor, self.cursor_downstream) = self.hit_test(*x as i32, *y as i32);
                    self.anchor = self.cursor;
                    self.dragging = true;
                    self.footer_pressed = None;
                    self.composition.clear();
                    window.start_text_input();
                    EditResult::None
                } else {
                    self.stop_delete_hold();
                    self.dragging = false;
                    self.footer_pressed = None;
                    EditResult::None
                }
            }
            Event::MouseMove((x, y)) if self.dragging => {
                (self.cursor, self.cursor_downstream) = self.hit_test(*x as i32, *y as i32);
                EditResult::None
            }
            Event::MouseMove((x, y)) if self.delete_touch_held => {
                if self.footer_zone_at(*x, *y) != Some(FooterZone::Right) {
                    self.delete_touch_held = false;
                    if !self.delete_key_held {
                        self.delete_next_repeat = None;
                    }
                }
                return EditResult::None;
            }
            Event::MouseUp((x, y)) => {
                let was_touch_repeated = self.delete_touch_repeated;
                if self.delete_touch_held || self.delete_touch_repeated {
                    self.delete_touch_held = false;
                    self.delete_touch_repeated = false;
                    if !self.delete_key_held {
                        self.delete_next_repeat = None;
                    }
                }
                if let Some(pressed) = self.footer_pressed.take() {
                    let released = self.footer_zone_at(*x, *y);
                    if released == Some(pressed) {
                        match pressed {
                            FooterZone::Left => self.trigger_soft_left(),
                            FooterZone::Center => EditResult::Cancel,
                            FooterZone::Right => {
                                if was_touch_repeated {
                                    EditResult::None
                                } else {
                                    self.trigger_soft_right()
                                }
                            }
                        }
                    } else {
                        EditResult::None
                    }
                } else if self.dragging {
                    (self.cursor, self.cursor_downstream) = self.hit_test(*x as i32, *y as i32);
                    self.dragging = false;
                    EditResult::None
                } else {
                    return EditResult::None;
                }
            }
            _ => return EditResult::None,
        };
        self.normalize_cursor();
        self.last_action = Instant::now();
        self.dirty = true;
        self.finished = result != EditResult::None;
        result
    }

    fn handle_key(&mut self, key: Keycode, shift: bool, ctrl: bool, window: &Window) -> EditResult {
        if ctrl {
            match key {
                Keycode::A => {
                    self.anchor = 0;
                    self.cursor = self.text.len();
                }
                Keycode::C => {
                    if let Some(range) = self.selection() {
                        window.set_clipboard_text(&String::from_utf16_lossy(&self.text[range]));
                    }
                }
                Keycode::X => {
                    if let Some(range) = self.selection() {
                        window.set_clipboard_text(&String::from_utf16_lossy(&self.text[range]));
                        self.delete_selection();
                    }
                }
                Keycode::V => {
                    if let Some(text) = window.clipboard_text() {
                        self.insert_utf8(&text);
                    }
                }
                Keycode::Return | Keycode::KpEnter => return self.finish(EditResult::Ok),
                _ => {}
            }
            return EditResult::None;
        }

        self.composition.clear();
        match key {
            Keycode::Escape => return EditResult::Cancel,
            Keycode::Backspace => self.backspace(),
            Keycode::Delete => self.delete_forward(),
            Keycode::Left => self.move_horizontal(false, shift),
            Keycode::Right => self.move_horizontal(true, shift),
            Keycode::Up => self.move_vertical(-1, shift),
            Keycode::Down => self.move_vertical(1, shift),
            Keycode::Home => self.move_line_edge(false, shift),
            Keycode::End => self.move_line_edge(true, shift),
            Keycode::Return | Keycode::KpEnter => self.insert_units(&[b'\n' as u16]),
            _ => {}
        }
        EditResult::None
    }

    fn insert_utf8(&mut self, text: &str) {
        let units = normalized_utf16(text);
        self.insert_units(&units);
    }

    // Replace the selection before anchoring a new IME composition.
    fn update_composition(&mut self, text: &str, start: i32, length: i32) {
        self.delete_selection();
        self.composition = normalized_utf16(text);
        self.composition_cursor = if start > 0 || length > 0 {
            usize::try_from(start.max(0))
                .unwrap_or(0)
                .min(self.composition.len())
        } else {
            self.composition.len()
        };
    }

    fn insert_units(&mut self, units: &[u16]) {
        self.delete_selection();
        let available = self.max_units.saturating_sub(self.text.len());
        let mut insert_len = available.min(units.len());
        if insert_len > 0
            && insert_len < units.len()
            && is_high_surrogate(units[insert_len - 1])
            && is_low_surrogate(units[insert_len])
        {
            insert_len -= 1;
        }
        self.text.splice(
            self.cursor..self.cursor,
            units[..insert_len].iter().copied(),
        );
        self.cursor += insert_len;
        self.anchor = self.cursor;
        self.cursor_downstream = false;
    }

    // Preserve visible preedit text when the user accepts the dialog.
    fn finish(&mut self, result: EditResult) -> EditResult {
        if result == EditResult::Ok && !self.composition.is_empty() {
            let composition = std::mem::take(&mut self.composition);
            self.composition_cursor = 0;
            self.multitap_key = None;
            self.multitap_at = None;
            self.insert_units(&composition);
        }
        result
    }

    fn backspace(&mut self) {
        if self.delete_selection() || self.cursor == 0 {
            return;
        }
        let start = previous_boundary(&self.text, self.cursor);
        self.text.drain(start..self.cursor);
        self.cursor = start;
        self.anchor = start;
        self.cursor_downstream = false;
    }

    fn delete_forward(&mut self) {
        if self.delete_selection() || self.cursor == self.text.len() {
            return;
        }
        let end = next_boundary(&self.text, self.cursor);
        self.text.drain(self.cursor..end);
        self.anchor = self.cursor;
        self.cursor_downstream = false;
    }

    fn delete_selection(&mut self) -> bool {
        let Some(range) = self.selection() else {
            return false;
        };
        self.cursor = range.start;
        self.anchor = range.start;
        self.cursor_downstream = false;
        self.text.drain(range);
        true
    }

    fn selection(&self) -> Option<Range<usize>> {
        if self.cursor == self.anchor {
            None
        } else {
            Some(self.cursor.min(self.anchor)..self.cursor.max(self.anchor))
        }
    }

    fn move_horizontal(&mut self, forward: bool, extend: bool) {
        if !extend {
            if let Some(range) = self.selection() {
                self.cursor = if forward { range.end } else { range.start };
                self.anchor = self.cursor;
                self.cursor_downstream = !forward;
                return;
            }
        }
        self.cursor = if forward {
            next_boundary(&self.text, self.cursor)
        } else {
            previous_boundary(&self.text, self.cursor)
        };
        if !extend {
            self.anchor = self.cursor;
        }
        self.cursor_downstream = !forward;
    }

    fn move_vertical(&mut self, delta: isize, extend: bool) {
        let display = self.masked_committed_text();
        let lines = layout(&display, self.body_width());
        let (line_index, x) =
            cursor_position(&display, &lines, self.cursor, self.cursor_downstream);
        let target = line_index
            .saturating_add_signed(delta)
            .min(lines.len().saturating_sub(1));
        self.cursor = index_at_x(&display, &lines[target], x);
        self.cursor_downstream = is_soft_wrap_start(&lines, target, self.cursor);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    fn move_line_edge(&mut self, end: bool, extend: bool) {
        let display = self.masked_committed_text();
        let lines = layout(&display, self.body_width());
        let (line_index, _) =
            cursor_position(&display, &lines, self.cursor, self.cursor_downstream);
        self.cursor = if end {
            lines[line_index].range.end
        } else {
            lines[line_index].range.start
        };
        self.cursor_downstream = !end && is_soft_wrap_start(&lines, line_index, self.cursor);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    fn hit_test(&self, x: i32, y: i32) -> (usize, bool) {
        let display = self.masked_committed_text();
        let lines = layout(&display, self.body_width());
        let relative_y = (y - HEADER_HEIGHT - MARGIN).max(0);
        let line = self
            .scroll_line
            .saturating_add((relative_y / LINE_HEIGHT) as usize)
            .min(lines.len().saturating_sub(1));
        let cursor = index_at_x(&display, &lines[line], (x - MARGIN).max(0));
        (cursor, is_soft_wrap_start(&lines, line, cursor))
    }

    fn masked_committed_text(&self) -> Vec<u16> {
        if self.edit_type == MR_EDIT_PASSWORD {
            self.text
                .iter()
                .map(|&u| if u == b'\n' as u16 { u } else { b'*' as u16 })
                .collect()
        } else {
            self.text.clone()
        }
    }

    fn normalize_cursor(&mut self) {
        self.cursor = valid_boundary(&self.text, self.cursor.min(self.text.len()));
        self.anchor = valid_boundary(&self.text, self.anchor.min(self.text.len()));
    }

    fn body_width(&self) -> i32 {
        self.width as i32 - MARGIN * 2
    }

    fn visible_line_count(&self) -> usize {
        ((self.height as i32 - HEADER_HEIGHT - FOOTER_HEIGHT - self.panel_height() - MARGIN * 2)
            / LINE_HEIGHT)
            .max(1) as usize
    }

    // Compose the complete editor UI into the RGB565 host frame.
    pub(crate) fn render(&mut self, font: &mut Font, fs: &Fs) {
        self.frame.clone_from(&self.background);
        fill_rect(
            &mut self.frame,
            self.width,
            self.height,
            0,
            0,
            self.width as i32,
            self.height as i32,
            COLOR_PANEL,
        );
        fill_rect(
            &mut self.frame,
            self.width,
            self.height,
            0,
            0,
            self.width as i32,
            HEADER_HEIGHT,
            COLOR_HEADER,
        );

        let pill_x = self.width as i32 - MODE_PILL_WIDTH - 4;
        let title = if self.title.is_empty() {
            "输入内容".encode_utf16().collect::<Vec<_>>()
        } else {
            self.title.clone()
        };
        draw_units(
            &mut self.frame,
            self.width,
            self.height,
            font,
            fs,
            &title,
            MARGIN,
            4,
            0xffff,
            Some(pill_x - 4),
        );

        // Input mode pill on header right (`[拼]` / `[abc]` / `[ABC]` / `[123]`).
        fill_rect(
            &mut self.frame,
            self.width,
            self.height,
            pill_x,
            3,
            MODE_PILL_WIDTH,
            HEADER_HEIGHT - 6,
            self.mode.badge_color(),
        );
        let mode_units: Vec<u16> = self.mode.label().encode_utf16().collect();
        let mode_w = text_width(&mode_units);
        draw_units(
            &mut self.frame,
            self.width,
            self.height,
            font,
            fs,
            &mode_units,
            pill_x + ((MODE_PILL_WIDTH - mode_w) / 2).max(0),
            4,
            0xffff,
            Some(pill_x + MODE_PILL_WIDTH),
        );

        let mut display = self.masked_committed_text();
        display.splice(self.cursor..self.cursor, self.composition.iter().copied());
        let composition_range = self.cursor..self.cursor + self.composition.len();
        let display_cursor = self.cursor + self.composition_cursor.min(self.composition.len());
        let lines = layout(&display, self.body_width());
        let cursor_downstream = self.cursor_downstream && self.composition.is_empty();
        let (cursor_line, _) = cursor_position(&display, &lines, display_cursor, cursor_downstream);
        let visible = self.visible_line_count();
        if cursor_line < self.scroll_line {
            self.scroll_line = cursor_line;
        } else if cursor_line >= self.scroll_line + visible {
            self.scroll_line = cursor_line + 1 - visible;
        }
        self.scroll_line = self
            .scroll_line
            .min(lines.len().saturating_sub(visible.min(lines.len())));

        let selection = self.selection().map(|range| {
            let start = if range.start > self.cursor {
                range.start + self.composition.len()
            } else {
                range.start
            };
            let end = if range.end > self.cursor {
                range.end + self.composition.len()
            } else {
                range.end
            };
            start..end
        });

        for (visible_index, line) in lines
            .iter()
            .enumerate()
            .skip(self.scroll_line)
            .take(visible)
        {
            let y = HEADER_HEIGHT
                + MARGIN
                + (visible_index.saturating_sub(self.scroll_line) as i32 * LINE_HEIGHT);
            draw_line(
                &mut self.frame,
                self.width,
                self.height,
                font,
                fs,
                &display,
                line,
                selection.as_ref(),
                &composition_range,
                MARGIN,
                y,
            );
        }

        let blink_on = self.cursor_blink_on();
        if blink_on {
            let (line_index, cursor_x) =
                cursor_position(&display, &lines, display_cursor, cursor_downstream);
            if line_index >= self.scroll_line && line_index < self.scroll_line + visible {
                let y =
                    HEADER_HEIGHT + MARGIN + ((line_index - self.scroll_line) as i32 * LINE_HEIGHT);
                let caret_x = (MARGIN + cursor_x).min((self.width as i32 - 2).max(0));
                fill_rect(
                    &mut self.frame,
                    self.width,
                    self.height,
                    caret_x,
                    y,
                    2,
                    GLYPH_HEIGHT,
                    COLOR_ACCENT_RED,
                );
            }
        }

        let footer_y = self.height as i32 - FOOTER_HEIGHT;
        self.render_input_bar(font, fs, footer_y);
        self.render_footer(font, fs, footer_y);

        self.dirty = false;
        self.last_blink_on = blink_on;
    }

    fn render_input_bar(&mut self, font: &mut Font, fs: &Fs, footer_y: i32) {
        if self.is_two_row_bar_visible() {
            let cand_y = footer_y - CANDIDATE_BAR_HEIGHT;
            let syl_y = cand_y - SYLLABLE_BAR_HEIGHT;
            let labels = self.active_candidate_labels();
            let active_idx = if self.punct_open {
                self.punct_idx
            } else if self.is_t9_active() {
                self.t9_cand_idx
            } else {
                self.assoc_idx
            };
            let page = self.compute_candidate_page_layout(&labels, active_idx);

            // Top bar: Pinyin syllables / Association header / Punctuation header.
            fill_rect(
                &mut self.frame,
                self.width,
                self.height,
                0,
                syl_y,
                self.width as i32,
                1,
                COLOR_BORDER,
            );
            fill_rect(
                &mut self.frame,
                self.width,
                self.height,
                0,
                syl_y + 1,
                self.width as i32,
                SYLLABLE_BAR_HEIGHT - 1,
                COLOR_BAR_BG,
            );

            if self.punct_open {
                let header = format!(
                    "标点符号 {}/{}  (0翻页)",
                    page.page_index + 1,
                    page.total_pages
                );
                let units: Vec<u16> = header.encode_utf16().collect();
                draw_units(
                    &mut self.frame,
                    self.width,
                    self.height,
                    font,
                    fs,
                    &units,
                    6,
                    syl_y + 2,
                    COLOR_TEXT,
                    Some(self.width as i32 - 4),
                );
            } else if self.is_t9_active() {
                let pills = self.visible_syllable_pills();
                for (idx, x0, x1) in pills {
                    let selected = idx == self.t9_syllable_idx;
                    if selected {
                        fill_rect(
                            &mut self.frame,
                            self.width,
                            self.height,
                            x0,
                            syl_y + 2,
                            x1 - x0,
                            SYLLABLE_BAR_HEIGHT - 3,
                            COLOR_ACCENT_BLUE,
                        );
                    }
                    let py_units: Vec<u16> = self.t9_syllables[idx].encode_utf16().collect();
                    draw_units(
                        &mut self.frame,
                        self.width,
                        self.height,
                        font,
                        fs,
                        &py_units,
                        x0 + 4,
                        syl_y + 2,
                        if selected { 0xffff } else { COLOR_TEXT },
                        Some(x1 - 2),
                    );
                }
                let digits_preview = if self.t9_digits.len() > 8 {
                    &self.t9_digits[self.t9_digits.len() - 8..]
                } else {
                    &self.t9_digits
                };
                let digits_units: Vec<u16> = digits_preview.encode_utf16().collect();
                let dw = text_width(&digits_units);
                draw_units(
                    &mut self.frame,
                    self.width,
                    self.height,
                    font,
                    fs,
                    &digits_units,
                    self.width as i32 - dw - 6,
                    syl_y + 2,
                    COLOR_MUTED,
                    None,
                );
            } else {
                // Contextual association bar header
                let header = if self.assoc_focused {
                    format!(
                        "联想 {}/{}  OK上屏",
                        page.page_index + 1,
                        page.total_pages
                    )
                } else {
                    "联想 (↓/→选词 触摸直选)".to_owned()
                };
                let units: Vec<u16> = header.encode_utf16().collect();
                draw_units(
                    &mut self.frame,
                    self.width,
                    self.height,
                    font,
                    fs,
                    &units,
                    6,
                    syl_y + 2,
                    if self.assoc_focused {
                        COLOR_ACCENT_BLUE
                    } else {
                        COLOR_MUTED
                    },
                    Some(self.width as i32 - 4),
                );
            }

            // Bottom candidate strip (`<` + variable-width candidate pills + `>`).
            fill_rect(
                &mut self.frame,
                self.width,
                self.height,
                0,
                cand_y,
                self.width as i32,
                1,
                COLOR_BORDER,
            );
            fill_rect(
                &mut self.frame,
                self.width,
                self.height,
                0,
                cand_y + 1,
                self.width as i32,
                CANDIDATE_BAR_HEIGHT - 1,
                COLOR_CAND_BG,
            );

            let has_prev = page.page_index > 0;
            let has_next = page.page_index + 1 < page.total_pages;

            let left_arrow = [b'<' as u16];
            draw_units(
                &mut self.frame,
                self.width,
                self.height,
                font,
                fs,
                &left_arrow,
                7,
                cand_y + 4,
                if has_prev { COLOR_TEXT } else { COLOR_BORDER },
                None,
            );
            let right_arrow = [b'>' as u16];
            draw_units(
                &mut self.frame,
                self.width,
                self.height,
                font,
                fs,
                &right_arrow,
                self.width as i32 - 15,
                cand_y + 4,
                if has_next { COLOR_TEXT } else { COLOR_BORDER },
                None,
            );

            let highlight_active = self.punct_open || self.is_t9_active() || self.assoc_focused;
            for (idx, x0, x1) in page.cells {
                let selected = highlight_active && idx == active_idx;
                let cell_w = x1 - x0;
                if selected {
                    fill_rect(
                        &mut self.frame,
                        self.width,
                        self.height,
                        x0 + 1,
                        cand_y + 2,
                        cell_w - 2,
                        CANDIDATE_BAR_HEIGHT - 4,
                        COLOR_ACCENT_RED,
                    );
                }
                let units: Vec<u16> = labels[idx].encode_utf16().collect();
                let gw = text_width(&units);
                draw_units(
                    &mut self.frame,
                    self.width,
                    self.height,
                    font,
                    fs,
                    &units,
                    x0 + ((cell_w - gw) / 2).max(2),
                    cand_y + 4,
                    if selected { 0xffff } else { COLOR_TEXT },
                    Some(x1 - 1),
                );
            }
            return;
        }

        // Single-line compact helper / multi-tap preview bar.
        let bar_y = footer_y - HINT_BAR_HEIGHT;
        fill_rect(
            &mut self.frame,
            self.width,
            self.height,
            0,
            bar_y,
            self.width as i32,
            1,
            COLOR_BORDER,
        );
        fill_rect(
            &mut self.frame,
            self.width,
            self.height,
            0,
            bar_y + 1,
            self.width as i32,
            HINT_BAR_HEIGHT - 1,
            COLOR_BAR_BG,
        );

        if let Some(mkey) = self.multitap_key {
            if let Some(chars) = multitap_chars(mkey, self.mode == InputMode::Upper) {
                let mut x = 8i32;
                for (idx, b) in chars.bytes().enumerate() {
                    let selected = idx == self.multitap_idx;
                    let w = 14i32;
                    if selected {
                        fill_rect(
                            &mut self.frame,
                            self.width,
                            self.height,
                            x,
                            bar_y + 1,
                            w,
                            HINT_BAR_HEIGHT - 2,
                            COLOR_ACCENT_BLUE,
                        );
                    }
                    let u = [b as u16];
                    draw_units(
                        &mut self.frame,
                        self.width,
                        self.height,
                        font,
                        fs,
                        &u,
                        x + 3,
                        bar_y + 1,
                        if selected { 0xffff } else { COLOR_TEXT },
                        Some(self.width as i32 - 4),
                    );
                    x += w + 4;
                }
                return;
            }
        }

        let hint = match self.mode {
            InputMode::Pinyin => "连拼/简拼 #模式 *标点 长按删",
            InputMode::Lower | InputMode::Upper => "#切模式 *标点 长按右软键连删",
            InputMode::Numeric => {
                if self.edit_type == MR_EDIT_NUMERIC {
                    "数字输入 0-9 长按右软键连删"
                } else {
                    "#切模式 *标点 长按右软键连删"
                }
            }
        };
        let hint_units: Vec<u16> = hint.encode_utf16().collect();
        draw_units(
            &mut self.frame,
            self.width,
            self.height,
            font,
            fs,
            &hint_units,
            MARGIN,
            bar_y + 1,
            COLOR_MUTED,
            Some(self.width as i32 - MARGIN),
        );
    }

    fn render_footer(&mut self, font: &mut Font, fs: &Fs, footer_y: i32) {
        fill_rect(
            &mut self.frame,
            self.width,
            self.height,
            0,
            footer_y,
            self.width as i32,
            FOOTER_HEIGHT,
            COLOR_HEADER,
        );
        let left_label = if self.is_selecting_candidate() {
            "选定"
        } else {
            "确定"
        };
        let right_label = if self.has_cancel_center() {
            "删除"
        } else {
            "取消"
        };
        let left_units: Vec<u16> = left_label.encode_utf16().collect();
        let right_units: Vec<u16> = right_label.encode_utf16().collect();

        draw_units(
            &mut self.frame,
            self.width,
            self.height,
            font,
            fs,
            &left_units,
            MARGIN,
            footer_y + 5,
            COLOR_PANEL,
            None,
        );
        if self.has_cancel_center() {
            let cancel_units: Vec<u16> = "取消".encode_utf16().collect();
            let cw = text_width(&cancel_units);
            draw_units(
                &mut self.frame,
                self.width,
                self.height,
                font,
                fs,
                &cancel_units,
                (self.width as i32 - cw) / 2,
                footer_y + 5,
                COLOR_FOOTER_MID,
                None,
            );
        }
        draw_units(
            &mut self.frame,
            self.width,
            self.height,
            font,
            fs,
            &right_units,
            self.width as i32 - MARGIN - text_width(&right_units),
            footer_y + 5,
            COLOR_PANEL,
            None,
        );
    }

    pub(crate) fn cursor_rect(&self) -> (i32, i32, u32, u32) {
        let mut display = self.masked_committed_text();
        display.splice(self.cursor..self.cursor, self.composition.iter().copied());
        let lines = layout(&display, self.body_width());
        let cursor = self.cursor + self.composition_cursor.min(self.composition.len());
        let cursor_downstream = self.cursor_downstream && self.composition.is_empty();
        let (line, x) = cursor_position(&display, &lines, cursor, cursor_downstream);
        let visible_line = line.saturating_sub(self.scroll_line);
        (
            (MARGIN + x).min((self.width as i32 - 2).max(0)),
            HEADER_HEIGHT + MARGIN + visible_line as i32 * LINE_HEIGHT,
            2,
            GLYPH_HEIGHT as u32,
        )
    }
}

fn mrkey_digit(key: MrKey) -> Option<u8> {
    match key {
        MrKey::Num0 => Some(b'0'),
        MrKey::Num1 => Some(b'1'),
        MrKey::Num2 => Some(b'2'),
        MrKey::Num3 => Some(b'3'),
        MrKey::Num4 => Some(b'4'),
        MrKey::Num5 => Some(b'5'),
        MrKey::Num6 => Some(b'6'),
        MrKey::Num7 => Some(b'7'),
        MrKey::Num8 => Some(b'8'),
        MrKey::Num9 => Some(b'9'),
        _ => None,
    }
}

fn multitap_chars(key: MrKey, upper: bool) -> Option<&'static str> {
    match (key, upper) {
        (MrKey::Num1, _) => Some(".,?!@-_1"),
        (MrKey::Num2, false) => Some("abc2"),
        (MrKey::Num2, true) => Some("ABC2"),
        (MrKey::Num3, false) => Some("def3"),
        (MrKey::Num3, true) => Some("DEF3"),
        (MrKey::Num4, false) => Some("ghi4"),
        (MrKey::Num4, true) => Some("GHI4"),
        (MrKey::Num5, false) => Some("jkl5"),
        (MrKey::Num5, true) => Some("JKL5"),
        (MrKey::Num6, false) => Some("mno6"),
        (MrKey::Num6, true) => Some("MNO6"),
        (MrKey::Num7, false) => Some("pqrs7"),
        (MrKey::Num7, true) => Some("PQRS7"),
        (MrKey::Num8, false) => Some("tuv8"),
        (MrKey::Num8, true) => Some("TUV8"),
        (MrKey::Num9, false) => Some("wxyz9"),
        (MrKey::Num9, true) => Some("WXYZ9"),
        (MrKey::Num0, _) => Some(" 0"),
        _ => None,
    }
}

// Convert host UTF-8 into the UCS-2 subset supported by Mythroad.
fn normalized_utf16(text: &str) -> Vec<u16> {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter_map(|ch| {
            let value = ch as u32;
            if value == 0 {
                None
            } else if value <= u16::MAX as u32 {
                Some(value as u16)
            } else {
                Some(0xfffd)
            }
        })
        .collect()
}

fn is_high_surrogate(unit: u16) -> bool {
    (0xd800..=0xdbff).contains(&unit)
}

fn is_low_surrogate(unit: u16) -> bool {
    (0xdc00..=0xdfff).contains(&unit)
}

fn valid_boundary(text: &[u16], mut index: usize) -> usize {
    if index > 0
        && index < text.len()
        && is_high_surrogate(text[index - 1])
        && is_low_surrogate(text[index])
    {
        index -= 1;
    }
    index
}

fn previous_boundary(text: &[u16], index: usize) -> usize {
    if index == 0 {
        return 0;
    }
    let mut previous = index - 1;
    if previous > 0 && is_low_surrogate(text[previous]) && is_high_surrogate(text[previous - 1]) {
        previous -= 1;
    }
    previous
}

fn next_boundary(text: &[u16], index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    if index + 1 < text.len() && is_high_surrogate(text[index]) && is_low_surrogate(text[index + 1])
    {
        index + 2
    } else {
        index + 1
    }
}

fn unit_width(unit: u16) -> i32 {
    Font::edit_glyph_width(unit) as i32
}

fn text_width(text: &[u16]) -> i32 {
    text.iter().map(|unit| unit_width(*unit)).sum()
}

// Build visual lines while preserving explicit empty lines.
fn layout(text: &[u16], max_width: i32) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut index = 0;
    let mut width = 0;
    while index < text.len() {
        if text[index] == b'\n' as u16 {
            lines.push(Line {
                range: start..index,
                width,
            });
            index += 1;
            start = index;
            width = 0;
            continue;
        }
        let next = next_boundary(text, index);
        let glyph_width = unit_width(text[index]);
        if width + glyph_width > max_width && index > start {
            lines.push(Line {
                range: start..index,
                width,
            });
            start = index;
            width = 0;
            continue;
        }
        width += glyph_width;
        index = next;
    }
    lines.push(Line {
        range: start..text.len(),
        width,
    });
    lines
}

// A soft wrap has two visual cursor positions for the same text offset.
fn is_soft_wrap_start(lines: &[Line], line: usize, cursor: usize) -> bool {
    line > 0 && lines[line].range.start == cursor && lines[line - 1].range.end == cursor
}

fn cursor_position(text: &[u16], lines: &[Line], cursor: usize, downstream: bool) -> (usize, i32) {
    for (index, line) in lines.iter().enumerate() {
        if cursor <= line.range.end {
            if downstream
                && cursor == line.range.end
                && lines
                    .get(index + 1)
                    .is_some_and(|next| next.range.start == cursor)
            {
                continue;
            }
            return (
                index,
                text_width(&text[line.range.start..cursor.min(line.range.end)]),
            );
        }
    }
    let index = lines.len().saturating_sub(1);
    (index, lines[index].width)
}

fn index_at_x(text: &[u16], line: &Line, x: i32) -> usize {
    let mut index = line.range.start;
    let mut current_x = 0;
    while index < line.range.end {
        let width = unit_width(text[index]);
        if x < current_x + width / 2 {
            return index;
        }
        current_x += width;
        index = next_boundary(text, index);
    }
    line.range.end
}

#[allow(clippy::too_many_arguments)]
fn draw_line(
    frame: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    font: &mut Font,
    fs: &Fs,
    text: &[u16],
    line: &Line,
    selection: Option<&Range<usize>>,
    composition: &Range<usize>,
    x: i32,
    y: i32,
) {
    let mut index = line.range.start;
    let mut draw_x = x;
    while index < line.range.end {
        let next = next_boundary(text, index);
        let width = unit_width(text[index]);
        if selection.is_some_and(|range| index < range.end && next > range.start) {
            fill_rect(
                frame,
                frame_width,
                frame_height,
                draw_x,
                y,
                width,
                GLYPH_HEIGHT,
                COLOR_SELECTION,
            );
        }
        if let Some(glyph) = font.edit_glyph(fs, text[index]) {
            draw_glyph(
                frame,
                frame_width,
                frame_height,
                &glyph,
                draw_x,
                y,
                COLOR_TEXT,
            );
        }
        if index < composition.end && next > composition.start {
            fill_rect(
                frame,
                frame_width,
                frame_height,
                draw_x,
                y + GLYPH_HEIGHT,
                width,
                1,
                COLOR_COMPOSITION,
            );
        }
        draw_x += width;
        index = next;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_units(
    frame: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    font: &mut Font,
    fs: &Fs,
    text: &[u16],
    mut x: i32,
    y: i32,
    color: u16,
    clip_right: Option<i32>,
) {
    let mut index = 0;
    while index < text.len() {
        let width = unit_width(text[index]);
        if clip_right.is_some_and(|right| x + width > right) {
            break;
        }
        if let Some(glyph) = font.edit_glyph(fs, text[index]) {
            draw_glyph(frame, frame_width, frame_height, &glyph, x, y, color);
        }
        x += width;
        index = next_boundary(text, index);
    }
}

fn draw_glyph(
    frame: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    glyph: &GlyphBitmap,
    x: i32,
    y: i32,
    color: u16,
) {
    for dy in 0..glyph.height {
        for dx in 0..glyph.width {
            if Font::edit_glyph_bit(glyph, dx, dy) {
                set_pixel(
                    frame,
                    frame_width,
                    frame_height,
                    x + dx as i32,
                    y + dy as i32,
                    color,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    frame: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    color: u16,
) {
    for py in y.max(0)..(y + height).min(frame_height as i32) {
        for px in x.max(0)..(x + width).min(frame_width as i32) {
            set_pixel(frame, frame_width, frame_height, px, py, color);
        }
    }
}

fn set_pixel(frame: &mut [u8], frame_width: u32, frame_height: u32, x: i32, y: i32, color: u16) {
    if x < 0 || y < 0 || x >= frame_width as i32 || y >= frame_height as i32 {
        return;
    }
    let offset = (y as usize * frame_width as usize + x as usize) * 2;
    frame[offset..offset + 2].copy_from_slice(&color.to_ne_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editbox_with_type(text: &str, edit_type: i32, max_size: i32) -> EditBox {
        EditBox::new(
            Vec::new(),
            normalized_utf16(text),
            edit_type,
            max_size,
            240,
            320,
            vec![0; 240 * 320 * 2],
        )
    }

    fn editbox(text: &str, max_size: i32) -> EditBox {
        editbox_with_type(text, MR_EDIT_ANY, max_size)
    }

    #[test]
    fn normalizes_line_endings_and_non_bmp_characters() {
        assert_eq!(
            normalized_utf16("a\r\nb\rc\u{1f600}"),
            vec![
                b'a' as u16,
                b'\n' as u16,
                b'b' as u16,
                b'\n' as u16,
                b'c' as u16,
                0xfffd
            ]
        );
    }

    #[test]
    fn insertion_replaces_selection_and_honors_limit() {
        let mut edit = editbox("abcd", 5);
        edit.anchor = 1;
        edit.cursor = 3;
        edit.insert_utf8("XYZ");
        assert_eq!(String::from_utf16_lossy(edit.text()), "aXYZd");
        assert_eq!(edit.cursor, 4);
    }

    #[test]
    fn layout_preserves_explicit_empty_lines() {
        let text = normalized_utf16("a\n\nb");
        let lines = layout(&text, 100);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].range, 0..1);
        assert_eq!(lines[1].range, 2..2);
        assert_eq!(lines[2].range, 3..4);
    }

    #[test]
    fn layout_wraps_at_glyph_boundaries() {
        let text = normalized_utf16("abcd");
        let lines = layout(&text, 16);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].range, 0..2);
        assert_eq!(lines[1].range, 2..4);
    }

    #[test]
    fn cursor_affinity_distinguishes_both_sides_of_soft_wrap() {
        let text = normalized_utf16("abcd");
        let lines = layout(&text, 16);

        assert_eq!(cursor_position(&text, &lines, 2, false), (0, 16));
        assert_eq!(cursor_position(&text, &lines, 2, true), (1, 0));
    }

    #[test]
    fn accepting_commits_active_composition() {
        let mut edit = editbox("ab", 8);
        edit.composition = normalized_utf16("中文");
        edit.composition_cursor = edit.composition.len();

        assert_eq!(edit.finish(EditResult::Ok), EditResult::Ok);
        assert_eq!(String::from_utf16_lossy(edit.text()), "ab中文");
        assert!(edit.composition.is_empty());
    }

    #[test]
    fn composition_replaces_selection_from_its_start() {
        let mut edit = editbox("abcdef", 16);
        edit.anchor = 2;
        edit.cursor = 4;

        edit.update_composition("zhong", 0, 0);

        assert_eq!(String::from_utf16_lossy(edit.text()), "abef");
        assert_eq!(edit.cursor, 2);
        assert_eq!(edit.anchor, 2);
        assert_eq!(String::from_utf16_lossy(&edit.composition), "zhong");
    }

    #[test]
    fn t9_continuous_pinyin_and_associations_work_end_to_end() {
        let mut edit = editbox("", 32);
        assert_eq!(edit.mode, InputMode::Pinyin);
        // Continuous 5-digit phrase: "64426" -> 你好 in ONE select!
        for k in [MrKey::Num6, MrKey::Num4, MrKey::Num4, MrKey::Num2, MrKey::Num6] {
            assert_eq!(edit.handle_mr_key(k), EditResult::None);
        }
        assert_eq!(edit.handle_mr_key(MrKey::Select), EditResult::None);
        assert_eq!(String::from_utf16_lossy(edit.text()), "你好");

        // Association bar automatically appears (unfocused, so SoftLeft would still submit cleanly),
        // and pressing Down focuses associations so Select commits an associated word!
        assert!(edit.is_assoc_visible());
        assert!(!edit.assoc_focused);
        assert_eq!(edit.handle_mr_key(MrKey::Down), EditResult::None);
        assert!(edit.assoc_focused);
        let first_assoc = edit.assoc_items[0].clone();
        assert_eq!(edit.handle_mr_key(MrKey::Select), EditResult::None);
        assert_eq!(
            String::from_utf16_lossy(edit.text()),
            format!("你好{first_assoc}")
        );

        // Unfocused SoftLeft immediately submits without adding another association!
        assert!(!edit.assoc_focused);
        assert_eq!(edit.handle_mr_key(MrKey::SoftLeft), EditResult::Ok);
    }

    #[test]
    fn t9_partial_commit_retains_remaining_digits() {
        let mut edit = editbox("", 32);
        // Type "64426" (ni'hao) -> pick single-char "你" (consumes 2 digits) -> leaves "426" (hao)!
        for k in [MrKey::Num6, MrKey::Num4, MrKey::Num4, MrKey::Num2, MrKey::Num6] {
            edit.handle_mr_key(k);
        }
        let ni_idx = edit
            .t9_candidates
            .iter()
            .position(|c| c.text == "你" && c.consumed_digits == 2)
            .expect("single-char partial candidate 你 must exist");
        edit.t9_cand_idx = ni_idx;
        edit.handle_mr_key(MrKey::Select);
        assert_eq!(String::from_utf16_lossy(edit.text()), "你");
        assert_eq!(edit.t9_digits, "426");
        assert_eq!(edit.t9_candidates[0].text, "好");
        edit.handle_mr_key(MrKey::Select);
        assert_eq!(String::from_utf16_lossy(edit.text()), "你好");
    }

    #[test]
    fn pound_cycles_modes_and_multitap_and_numeric_work() {
        let mut edit = editbox("", 32);
        assert_eq!(edit.mode, InputMode::Pinyin);

        // Pinyin -> Lower (`abc`)
        edit.handle_mr_key(MrKey::Pound);
        assert_eq!(edit.mode, InputMode::Lower);
        edit.handle_mr_key(MrKey::Num2); // 'a'
        edit.handle_mr_key(MrKey::Num2); // 'b'
        edit.handle_mr_key(MrKey::Num3); // commits 'b', starts 'd'
        edit.handle_mr_key(MrKey::Pound); // commits 'd', switches to Upper (`ABC`)
        assert_eq!(edit.mode, InputMode::Upper);
        edit.handle_mr_key(MrKey::Num4); // 'G'
        edit.handle_mr_key(MrKey::Pound); // commits 'G', switches to Numeric (`123`)
        assert_eq!(edit.mode, InputMode::Numeric);
        edit.handle_mr_key(MrKey::Num9);
        edit.handle_mr_key(MrKey::Num5);
        assert_eq!(String::from_utf16_lossy(edit.text()), "bdG95");

        // SoftRight deletes one by one, then cancels when empty
        for _ in 0..5 {
            assert_eq!(edit.handle_mr_key(MrKey::SoftRight), EditResult::None);
        }
        assert!(edit.text().is_empty());
        assert_eq!(edit.handle_mr_key(MrKey::SoftRight), EditResult::Cancel);
    }

    #[test]
    fn numeric_and_password_edit_types_enforce_constraints() {
        let mut num = editbox_with_type("", MR_EDIT_NUMERIC, 16);
        assert_eq!(num.mode, InputMode::Numeric);
        num.handle_mr_key(MrKey::Pound);
        assert_eq!(num.mode, InputMode::Numeric);
        num.handle_mr_key(MrKey::Num1);
        num.handle_mr_key(MrKey::Num2);
        assert_eq!(String::from_utf16_lossy(num.text()), "12");

        let mut pwd = editbox_with_type("", MR_EDIT_PASSWORD, 16);
        assert_eq!(pwd.mode, InputMode::Lower);
        pwd.handle_mr_key(MrKey::Pound);
        assert_eq!(pwd.mode, InputMode::Upper);
        pwd.handle_mr_key(MrKey::Pound);
        assert_eq!(pwd.mode, InputMode::Numeric);
        pwd.handle_mr_key(MrKey::Pound);
        assert_eq!(pwd.mode, InputMode::Lower); // skips Pinyin
        pwd.handle_mr_key(MrKey::Num2);
        pwd.commit_multitap();
        assert_eq!(String::from_utf16_lossy(pwd.text()), "a");
        assert_eq!(String::from_utf16_lossy(&pwd.masked_committed_text()), "*");
    }

    #[test]
    fn long_press_delete_clears_digits_pauses_then_erases_text_without_closing() {
        let mut edit = editbox("仙剑问情", 32);
        edit.handle_mr_key(MrKey::Num6);
        edit.handle_mr_key(MrKey::Num4);
        assert_eq!(edit.t9_digits, "64");

        // Simulate SoftRight held down after first digit pop ("64" -> "6").
        let t0 = Instant::now();
        assert_eq!(edit.handle_mr_key(MrKey::SoftRight), EditResult::None);
        assert_eq!(edit.t9_digits, "6");
        edit.delete_key_held = true;
        edit.start_delete_hold(t0);
        assert!(edit.is_delete_repeating());

        // Before initial hold delay, no repeat fires.
        let (_, changed_early) =
            edit.tick_needs_render_at(t0 + DELETE_HOLD_DELAY - Duration::from_millis(1));
        assert!(!changed_early);
        assert_eq!(edit.t9_digits, "6");

        // First repeat pops last T9 digit and inserts a phase pause before deleting text.
        let t1 = t0 + DELETE_HOLD_DELAY;
        let (needs_render, changed_t9) = edit.tick_needs_render_at(t1);
        assert!(needs_render);
        assert!(!changed_t9);
        assert!(edit.t9_digits.is_empty());
        assert_eq!(String::from_utf16_lossy(edit.text()), "仙剑问情");

        // During the phase pause, committed text is still preserved.
        let (_, changed_pause) =
            edit.tick_needs_render_at(t1 + DELETE_PHASE_PAUSE - Duration::from_millis(1));
        assert!(!changed_pause);
        assert_eq!(String::from_utf16_lossy(edit.text()), "仙剑问情");

        // After the phase pause, committed characters delete rapidly every DELETE_REPEAT_INTERVAL.
        let mut now = t1 + DELETE_PHASE_PAUSE;
        for expected in ["仙剑问", "仙剑", "仙", ""] {
            let (render, changed) = edit.tick_needs_render_at(now);
            assert!(render);
            assert!(changed);
            assert_eq!(String::from_utf16_lossy(edit.text()), expected);
            now += DELETE_REPEAT_INTERVAL;
        }

        // Once empty, repeat stops cleanly and NEVER cancels/closes the dialog.
        assert!(!edit.is_delete_repeating());
        assert!(!edit.finished);
        let (_, changed_after_empty) = edit.tick_needs_render_at(now + DELETE_REPEAT_INTERVAL);
        assert!(!changed_after_empty);
    }
}
