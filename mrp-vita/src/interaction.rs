//! Host-testable physical input routing. Touch coordinates are physical pixels,
//! NOT PocketJS's packed 480x272 logical coordinates (multiply those by two).
//!
//! Call once per complete input snapshot, including while a menu obscures the
//! game. `active` means Running AND unobscured. Before replacing a running game,
//! call with `active = false` and deliver its releases to the old guest.
use crate::{input::{InputRouter, KeyEdge}, viewport::Viewport};
use serde::Deserialize;

pub use crate::viewport::DisplayScaleMode;

pub const SCREEN: (u32, u32) = (960, 544);
pub const SELECT: u32 = 1;

/// Neutral axis coordinate for PS Vita analog sticks (`0..=255`).
pub const ANALOG_CENTER: u8 = 128;
/// PS Vita hardware D-Pad button bits matching `SceCtrlButtons` and `game_keys`.
pub const DPAD_UP: u32 = 0x10;
pub const DPAD_RIGHT: u32 = 0x20;
pub const DPAD_DOWN: u32 = 0x40;
pub const DPAD_LEFT: u32 = 0x80;

/// Default radial deadzone enter threshold (`0..=128` axis displacement).
pub const STICK_DEADZONE_ENTER: u8 = 42;
/// Default deadzone exit threshold matching `MenuInputGate`'s `abs_diff(128) < 32`
/// neutral check so active stick output always implies non-neutral analog state.
pub const STICK_DEADZONE_EXIT: u8 = 32;

fn stick_direction_buttons(dx: i32, dy: i32) -> u32 {
    if dx == 0 && dy == 0 {
        return 0;
    }
    let ax = dx.abs();
    let ay = dy.abs();
    let sum_sq = (ax + ay) * (ax + ay);
    let mut buttons = 0u32;
    // Exact ±22.5° 8-way sector boundaries (tan(22.5°) = sqrt(2) - 1):
    //   |dx| / |dy| >= sqrt(2) - 1  <=>  (|dx| + |dy|)^2 >= 2 * |dy|^2
    //   |dy| / |dx| >= sqrt(2) - 1  <=>  (|dx| + |dy|)^2 >= 2 * |dx|^2
    if sum_sq >= 2 * ay * ay {
        buttons |= if dx < 0 { DPAD_LEFT } else { DPAD_RIGHT };
    }
    if sum_sq >= 2 * ax * ax {
        buttons |= if dy < 0 { DPAD_UP } else { DPAD_DOWN };
    }
    buttons
}

/// Stateless 8-way conversion from Vita left-stick axes (`0..=255`, center `128`)
/// to Vita D-Pad button bits (`0x10` Up, `0x20` Right, `0x40` Down, `0x80` Left).
pub fn left_stick_to_dpad_buttons(lx: u8, ly: u8) -> u32 {
    let dx = lx as i32 - ANALOG_CENTER as i32;
    let dy = ly as i32 - ANALOG_CENTER as i32;
    let ax = dx.abs();
    let ay = dy.abs();
    let enter = STICK_DEADZONE_ENTER as i32;
    let exit = STICK_DEADZONE_EXIT as i32;
    if dx * dx + dy * dy < enter * enter || (ax < exit && ay < exit) {
        return 0;
    }
    stick_direction_buttons(dx, dy)
}

/// Stateful 8-way left-stick-to-D-Pad converter with deadzone hysteresis
/// (default enter radius 42 / exit radius 32) so hovering near the deadzone
/// edge never chatters and active output always stays outside `abs_diff(128) < 32`.
#[derive(Clone, Copy, Debug)]
pub struct LeftStickDpad {
    enter_radius: u8,
    exit_radius: u8,
    active: bool,
}

impl Default for LeftStickDpad {
    fn default() -> Self {
        Self::with_deadzone(STICK_DEADZONE_ENTER, STICK_DEADZONE_EXIT)
    }
}

impl LeftStickDpad {
    pub const fn with_deadzone(enter_radius: u8, exit_radius: u8) -> Self {
        let clamped_exit = if exit_radius <= enter_radius { exit_radius } else { enter_radius };
        Self { enter_radius, exit_radius: clamped_exit, active: false }
    }

    pub const fn is_active(&self) -> bool { self.active }

    pub fn reset(&mut self) { self.active = false; }

    pub fn update(&mut self, lx: u8, ly: u8) -> u32 {
        let dx = lx as i32 - ANALOG_CENTER as i32;
        let dy = ly as i32 - ANALOG_CENTER as i32;
        if dx == 0 && dy == 0 {
            self.active = false;
            return 0;
        }
        let ax = dx.abs();
        let ay = dy.abs();
        let mag_sq = dx * dx + dy * dy;
        let enter = self.enter_radius as i32;
        let exit = self.exit_radius as i32;
        let outside_exit = ax >= exit || ay >= exit;
        let engaged = if self.active {
            mag_sq >= exit * exit && outside_exit
        } else {
            mag_sq >= enter * enter && outside_exit
        };
        self.active = engaged;
        if !engaged {
            return 0;
        }
        stick_direction_buttons(dx, dy)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchContact { pub id: u32, pub x: f32, pub y: f32 }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerEdge {
    Down { x: f32, y: f32 },
    Move { x: f32, y: f32 },
    Up { x: f32, y: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WingAction {
    TogglePureWings,
    TogglePureKeys,
    ToggleReversed,
}

/// Non-MRP side-wing button feedback bits packed into `Output::wing_touch_mask`
/// alongside MRP key bits `0..=20`.
pub const WING_BIT_NAV_FOOT: u32 = 1 << 24;
pub const WING_BIT_NUM_FOOT: u32 = 1 << 25;
pub const WING_BIT_MENU: u32 = 1 << 26;

/// Dispatch `keys` in vector order, then `pointer`, then handle `request_menu`.
/// Key releases precede presses. On a menu request there are only releases;
/// dispatch them before sending Pause, even if the Pause command might fail.
#[derive(Debug, Default, PartialEq)]
pub struct Output {
    pub keys: Vec<KeyEdge>,
    pub pointer: Vec<PointerEdge>,
    pub request_menu: bool,
    pub wing_action: Option<WingAction>,
    pub held_key_mask: u32,
    pub wing_touch_mask: u32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Rect { pub x: f32, pub y: f32, pub width: f32, pub height: f32 }
impl Rect {
    fn contains(self, x: f32, y: f32) -> bool {
        x.is_finite() && y.is_finite() && x >= self.x && y >= self.y
            && x < self.x + self.width && y < self.y + self.height
    }
}
#[derive(Clone, Debug, Deserialize)]
pub struct Control { pub key: u8, #[serde(flatten)] pub rect: Rect }
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionLayout {
    pub logical_width: f32,
    pub logical_height: f32,
    pub game: Rect,
    pub menu: Rect,
    pub controls: Vec<Control>,
    #[serde(skip)]
    pub scale_mode: DisplayScaleMode,
    #[serde(skip)]
    pub pure_wings: bool,
    #[serde(skip)]
    pub pure_keys: bool,
}
impl InteractionLayout {
    /// The UI and host consume the same maintained layout, not copied hitboxes.
    pub fn shared() -> Self {
        let mut layout: Self = serde_json::from_str(include_str!("../ui/src/interaction-layout.json"))
            .expect("bundled interaction layout must be valid");
        layout.scale_mode = crate::settings::get_display_scale_mode();
        layout
    }
    pub fn toggle_scale_mode(&mut self) -> DisplayScaleMode {
        self.scale_mode = match self.scale_mode {
            DisplayScaleMode::AspectFit => DisplayScaleMode::Integer1x,
            DisplayScaleMode::Integer1x => DisplayScaleMode::Fill,
            DisplayScaleMode::Fill => DisplayScaleMode::AspectFit,
        };
        self.scale_mode
    }
    pub fn viewport(&self, guest: (u32, u32)) -> Result<Viewport, &'static str> {
        let sx = SCREEN.0 as f32 / self.logical_width;
        let sy = SCREEN.1 as f32 / self.logical_height;
        let mode = self.scale_mode;
        Viewport::fit_rect_mode(self.game.x * sx, self.game.y * sy,
            self.game.width * sx, self.game.height * sy, guest, mode)
    }
    fn logical(&self, touch: TouchContact) -> (f32, f32) {
        (touch.x * self.logical_width / SCREEN.0 as f32,
         touch.y * self.logical_height / SCREEN.1 as f32)
    }
    fn key_at(&self, touch: TouchContact) -> Option<u8> {
        if self.pure_wings && !self.pure_keys {
            return None;
        }
        let (x, y) = self.logical(touch);
        let x_mapped = if crate::settings::is_keypad_reversed() {
            if x < 138.0 { x + 342.0 }
            else if x >= 342.0 { x - 342.0 }
            else { x }
        } else {
            x
        };
        self.controls.iter().find(|c| c.key < 32 && c.rect.contains(x_mapped, y)).map(|c| c.key)
    }
    fn menu_at(&self, touch: TouchContact) -> bool {
        let (x, y) = self.logical(touch);
        let menu_rect = if crate::settings::is_keypad_reversed() {
            Rect { x: 350.0, y: self.menu.y, width: self.menu.width, height: self.menu.height }
        } else {
            self.menu
        };
        menu_rect.contains(x, y)
    }
    fn wing_foot_at(&self, touch: TouchContact) -> Option<(WingAction, u32)> {
        let (x, y) = self.logical(touch);
        let x_mapped = if crate::settings::is_keypad_reversed() {
            if x < 138.0 { x + 342.0 }
            else if x >= 342.0 { x - 342.0 }
            else { x }
        } else {
            x
        };
        let nav_foot = Rect { x: 8.0, y: 238.0, width: 122.0, height: 34.0 };
        let num_foot = Rect { x: 350.0, y: 238.0, width: 122.0, height: 34.0 };
        let pure = self.pure_wings;
        let keys_open = self.pure_keys;
        if nav_foot.contains(x_mapped, y) {
            if !pure { Some((WingAction::TogglePureWings, WING_BIT_NAV_FOOT)) }
            else if keys_open { Some((WingAction::ToggleReversed, WING_BIT_NAV_FOOT)) }
            else { None }
        } else if num_foot.contains(x_mapped, y) {
            if pure { Some((WingAction::TogglePureKeys, WING_BIT_NUM_FOOT)) }
            else { Some((WingAction::ToggleReversed, WING_BIT_NUM_FOOT)) }
        } else {
            None
        }
    }
}

/// Stable Vita button bits, with customizable action and shoulder key mapping.
/// SELECT is exclusively a menu edge; no shutdown chord is implemented here.
pub fn game_keys(buttons: u32) -> u32 {
    game_keys_with_mapping(buttons, crate::settings::get_button_mapping())
}

fn game_keys_with_mapping(buttons: u32, mapping_cfg: (u8, u8, u8, u8, u8, u8)) -> u32 {
    let (btn_cross, btn_circle, btn_square, btn_triangle, l_key, r_key) = mapping_cfg;

    let mapping = [
        (DPAD_UP, 12),          // Up
        (DPAD_DOWN, 13),        // Down
        (DPAD_LEFT, 14),        // Left
        (DPAD_RIGHT, 15),       // Right
        (0x2000, btn_cross),    // Cross (default: 18)
        (0x4000, btn_circle),   // Circle (default: 20)
        (0x8000, btn_square),   // Square (default: 17)
        (0x1000, btn_triangle), // Triangle (default: 5)
        (0x100, l_key),         // L
        (0x200, r_key),         // R
        (0x8, 11),              // Start -> #
    ];

    mapping.into_iter().fold(0, |keys, (button, key)| {
        keys | if buttons & button != 0 && key < 32 { 1u32 << key } else { 0 }
    })
}

#[derive(Clone, Copy)]
enum ContactRole { Side, WingFoot(u32), Pointer, Ignored }

pub struct InteractionRouter {
    layout: InteractionLayout,
    keys: InputRouter,
    contacts: Vec<(u32, ContactRole)>,
    scratch_touches: Vec<TouchContact>,
    pointer: Option<(u32, f32, f32)>,
    armed: bool,
    previous_buttons: u32,
    guest: Option<(u32, u32)>,
}
impl Default for InteractionRouter {
    fn default() -> Self {
        Self { layout: InteractionLayout::shared(), keys: InputRouter::default(),
            contacts: Vec::with_capacity(8), scratch_touches: Vec::with_capacity(8),
            pointer: None, armed: false, previous_buttons: 0, guest: None }
    }
}
impl InteractionRouter {
    #[inline]
    fn has_contact(&self, id: u32) -> bool {
        self.contacts.iter().any(|(cid, _)| *cid == id)
    }
    #[inline]
    fn get_contact(&self, id: u32) -> Option<ContactRole> {
        self.contacts.iter().find(|(cid, _)| *cid == id).map(|&(_, r)| r)
    }
    #[inline]
    fn set_contact(&mut self, id: u32, role: ContactRole) {
        if let Some((_, slot)) = self.contacts.iter_mut().find(|(cid, _)| *cid == id) {
            *slot = role;
        } else {
            self.contacts.push((id, role));
        }
    }
    pub fn held_key_mask(&self) -> u32 { self.keys.held() }
    pub fn is_armed(&self) -> bool { self.armed }
    pub fn toggle_scale_mode(&mut self) -> DisplayScaleMode { self.layout.toggle_scale_mode() }
    pub fn scale_mode(&self) -> DisplayScaleMode { self.layout.scale_mode }
    pub fn set_scale_mode(&mut self, mode: DisplayScaleMode) { self.layout.scale_mode = mode; }
    pub fn set_pure_mode(&mut self, pure_wings: bool, pure_keys: bool) {
        self.layout.pure_wings = pure_wings;
        self.layout.pure_keys = pure_keys;
    }

    fn release(&mut self, output: &mut Output) {
        output.keys = self.keys.replace_sources(std::iter::empty());
        if let Some((_, x, y)) = self.pointer.take() {
            output.pointer.push(PointerEdge::Up { x, y });
        }
        self.contacts.clear();
        self.armed = false;
    }

    /// Empty snapshots are significant: an ID disappearing emits Up, and only
    /// a later appearance of that ID can start a new contact. Snapshot order is
    /// irrelevant (lowest new ID wins simultaneous pointer ownership).
    ///
    /// Startup, any inactive snapshot, menu request, or guest dimension change
    /// require one ACTIVE fully neutral snapshot before routing can resume.
    /// This also recovers after a failed Pause without a sticky menu latch.
    pub fn update(&mut self, active: bool, buttons: u32, touches: &[TouchContact],
                  guest_dims: (u32, u32)) -> Output {
        let mut out = Output::default();
        let pressed = buttons & !self.previous_buttons;
        self.previous_buttons = buttons;
        let changed_guest = self.guest.is_some_and(|g| g != guest_dims);
        self.guest = Some(guest_dims);
        let viewport = self.layout.viewport(guest_dims);
        if !active || viewport.is_err() || changed_guest {
            self.release(&mut out);
            return out;
        }
        if !self.armed {
            // Even invalid contacts count as held until their IDs disappear.
            if buttons == 0 && touches.is_empty() { self.armed = true; }
            return out;
        }
        let viewport = viewport.expect("validated viewport");
        self.scratch_touches.clear();
        // Duplicate IDs are malformed. Keep their first sample deterministically
        // and iterate in ascending ID order (lowest new ID wins pointer ownership).
        for &touch in touches {
            if !self.scratch_touches.iter().any(|t| t.id == touch.id) {
                self.scratch_touches.push(touch);
            }
        }
        if self.scratch_touches.len() > 1 {
            self.scratch_touches.sort_unstable_by_key(|t| t.id);
        }
        let menu_touch = self.scratch_touches.iter().any(|touch|
            !self.has_contact(touch.id) && self.layout.menu_at(*touch));
        if pressed & SELECT != 0 || menu_touch {
            self.release(&mut out);
            out.request_menu = true;
            if menu_touch {
                out.wing_touch_mask |= WING_BIT_MENU;
            }
            return out;
        }
        for i in 0..self.scratch_touches.len() {
            let touch = self.scratch_touches[i];
            if !self.has_contact(touch.id) {
                if let Some((action, foot_bit)) = self.layout.wing_foot_at(touch) {
                    self.set_contact(touch.id, ContactRole::WingFoot(foot_bit));
                    out.wing_action = Some(action);
                }
            }
        }

        // Remove a lost owner before considering new contacts, emitting old Up
        // before a fresh Down even when both occur in the same frame.
        if let Some((id, x, y)) = self.pointer {
            if !self.scratch_touches.iter().any(|t| t.id == id) {
                self.pointer = None;
                out.pointer.push(PointerEdge::Up { x, y });
            }
        }
        self.contacts.retain(|(id, _)| self.scratch_touches.iter().any(|t| t.id == *id));
        let mut virtual_keys = 0;
        let mut wing_touch_mask = 0;
        for i in 0..self.scratch_touches.len() {
            let touch = self.scratch_touches[i];
            let id = touch.id;
            let point = guest_point(&viewport, guest_dims, touch);
            let role = match self.get_contact(id) {
                Some(r) => r,
                None => {
                    let r = if self.layout.key_at(touch).is_some() { ContactRole::Side }
                        else if point.is_some() && self.pointer.is_none() { ContactRole::Pointer }
                        else { ContactRole::Ignored };
                    self.set_contact(id, r);
                    r
                }
            };
            match role {
                ContactRole::Side => {
                    // Side-origin contacts may slide across keys but never
                    // become guest pointers or menu clicks before release.
                    if let Some(key) = self.layout.key_at(touch) {
                        virtual_keys |= 1 << key;
                        wing_touch_mask |= 1 << key;
                    }
                }
                ContactRole::WingFoot(foot_bit) => {
                    wing_touch_mask |= foot_bit;
                }
                ContactRole::Pointer => {
                    if let Some((x, y)) = point {
                        match self.pointer {
                            None => out.pointer.push(PointerEdge::Down { x, y }),
                            Some((_, old_x, old_y)) if (x, y) != (old_x, old_y) =>
                                out.pointer.push(PointerEdge::Move { x, y }),
                            _ => {}
                        }
                        self.pointer = Some((id, x, y));
                    } else {
                        // Leaving the viewport (including NaN/Inf) releases at
                        // the last valid coordinate. Re-entry cannot click.
                        if let Some((_, x, y)) = self.pointer.take() {
                            out.pointer.push(PointerEdge::Up { x, y });
                        }
                        self.set_contact(id, ContactRole::Ignored);
                    }
                }
                ContactRole::Ignored => {}
            }
        }
        out.keys = self.keys.replace_sources([(0, game_keys(buttons)), (1, virtual_keys)]);
        out.held_key_mask = self.keys.held();
        out.wing_touch_mask = wing_touch_mask;
        out
    }
}

fn guest_point(viewport: &Viewport, guest: (u32, u32), touch: TouchContact) -> Option<(f32, f32)> {
    let rotation = crate::settings::get_rotation();
    let (tx, ty) = if rotation == 0 {
        (touch.x, touch.y)
    } else {
        let center_x = viewport.x + viewport.width * 0.5;
        let center_y = viewport.y + viewport.height * 0.5;
        let dx = touch.x - center_x;
        let dy = touch.y - center_y;
        let (rx, ry) = match rotation {
            1 => (dy, -dx),  // counter-rotate -90°
            2 => (-dx, -dy), // 180°
            3 => (-dy, dx),  // counter-rotate -270° (+90°)
            _ => (dx, dy),
        };
        (center_x + rx, center_y + ry)
    };

    viewport.to_guest(tx, ty)?; // finite and half-open bounds check
    Some((((tx - viewport.x) * guest.0 as f32 / viewport.width)
            .clamp(0.0, guest.0.saturating_sub(1) as f32),
          ((ty - viewport.y) * guest.1 as f32 / viewport.height)
            .clamp(0.0, guest.1.saturating_sub(1) as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::KeyEdge;

    fn axis(delta: i32) -> u8 {
        (ANALOG_CENTER as i32 + delta).clamp(0, 255) as u8
    }

    fn down(key: u8) -> KeyEdge { KeyEdge { key, down: true } }
    fn up(key: u8) -> KeyEdge { KeyEdge { key, down: false } }

    #[test]
    fn center_and_deadzone_return_zero_and_respect_neutral_box() {
        assert_eq!(left_stick_to_dpad_buttons(ANALOG_CENTER, ANALOG_CENTER), 0);
        // Just inside enter radius (42) on cardinals.
        assert_eq!(left_stick_to_dpad_buttons(axis(41), ANALOG_CENTER), 0);
        assert_eq!(left_stick_to_dpad_buttons(axis(-41), ANALOG_CENTER), 0);
        assert_eq!(left_stick_to_dpad_buttons(ANALOG_CENTER, axis(41)), 0);
        assert_eq!(left_stick_to_dpad_buttons(ANALOG_CENTER, axis(-41)), 0);
        // Inside vita/src/main.rs analog_neutral box (abs_diff < 32 on both axes),
        // even at 45 degrees where sqrt(31^2 + 31^2) = 43.8 > 42.
        assert_eq!(left_stick_to_dpad_buttons(axis(31), axis(31)), 0);
        assert_eq!(left_stick_to_dpad_buttons(axis(-31), axis(-31)), 0);
        assert_eq!(left_stick_to_dpad_buttons(axis(31), axis(-31)), 0);
        assert_eq!(left_stick_to_dpad_buttons(axis(-31), axis(31)), 0);

        // Exhaustive check across all 65,536 (lx, ly) samples:
        // 1. Non-zero output implies !analog_neutral (abs_diff >= 32 on >= 1 axis).
        // 2. Opposite D-Pad directions are never set simultaneously.
        // 3. Only valid D-Pad bits are ever emitted.
        let valid_mask = DPAD_UP | DPAD_RIGHT | DPAD_DOWN | DPAD_LEFT;
        for lx in 0u8..=255 {
            for ly in 0u8..=255 {
                let bits = left_stick_to_dpad_buttons(lx, ly);
                assert_eq!(bits & !valid_mask, 0);
                assert_ne!(bits & (DPAD_UP | DPAD_DOWN), DPAD_UP | DPAD_DOWN);
                assert_ne!(bits & (DPAD_LEFT | DPAD_RIGHT), DPAD_LEFT | DPAD_RIGHT);
                let analog_neutral = lx.abs_diff(ANALOG_CENTER) < 32 && ly.abs_diff(ANALOG_CENTER) < 32;
                if analog_neutral {
                    assert_eq!(bits, 0, "({lx}, {ly}) is analog_neutral but emitted {bits:#x}");
                }
            }
        }
    }

    #[test]
    fn all_eight_sectors_and_corners() {
        // Cardinals
        assert_eq!(left_stick_to_dpad_buttons(ANALOG_CENTER, axis(-80)), DPAD_UP);
        assert_eq!(left_stick_to_dpad_buttons(axis(80), ANALOG_CENTER), DPAD_RIGHT);
        assert_eq!(left_stick_to_dpad_buttons(ANALOG_CENTER, axis(80)), DPAD_DOWN);
        assert_eq!(left_stick_to_dpad_buttons(axis(-80), ANALOG_CENTER), DPAD_LEFT);
        // Exact enter threshold on cardinals
        assert_eq!(left_stick_to_dpad_buttons(ANALOG_CENTER, axis(-42)), DPAD_UP);
        assert_eq!(left_stick_to_dpad_buttons(axis(42), ANALOG_CENTER), DPAD_RIGHT);
        assert_eq!(left_stick_to_dpad_buttons(ANALOG_CENTER, axis(42)), DPAD_DOWN);
        assert_eq!(left_stick_to_dpad_buttons(axis(-42), ANALOG_CENTER), DPAD_LEFT);

        // Diagonals
        assert_eq!(left_stick_to_dpad_buttons(axis(80), axis(-80)), DPAD_UP | DPAD_RIGHT);
        assert_eq!(left_stick_to_dpad_buttons(axis(80), axis(80)), DPAD_DOWN | DPAD_RIGHT);
        assert_eq!(left_stick_to_dpad_buttons(axis(-80), axis(80)), DPAD_DOWN | DPAD_LEFT);
        assert_eq!(left_stick_to_dpad_buttons(axis(-80), axis(-80)), DPAD_UP | DPAD_LEFT);

        // Extreme corners (0..=255)
        assert_eq!(left_stick_to_dpad_buttons(0, 0), DPAD_UP | DPAD_LEFT);
        assert_eq!(left_stick_to_dpad_buttons(255, 0), DPAD_UP | DPAD_RIGHT);
        assert_eq!(left_stick_to_dpad_buttons(255, 255), DPAD_DOWN | DPAD_RIGHT);
        assert_eq!(left_stick_to_dpad_buttons(0, 255), DPAD_DOWN | DPAD_LEFT);
    }

    #[test]
    fn exact_sector_boundaries_around_22_5_and_67_5_degrees() {
        // atan2(41, 99) = 22.4964° < 22.5° -> pure horizontal
        // atan2(29, 70) = 22.5035° > 22.5° -> diagonal
        // atan2(41, 100) = 22.29°  < 22.5° -> pure horizontal
        // atan2(42, 100) = 22.78°  > 22.5° -> diagonal
        for (sx, horiz) in [(1, DPAD_RIGHT), (-1, DPAD_LEFT)] {
            for (sy, vert) in [(1, DPAD_DOWN), (-1, DPAD_UP)] {
                // Around 22.5° from horizontal axis
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 100), axis(sy * 41)), horiz);
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 99), axis(sy * 41)), horiz);
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 70), axis(sy * 29)), horiz | vert);
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 100), axis(sy * 42)), horiz | vert);

                // Around 67.5° from horizontal axis (22.5° from vertical axis)
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 42), axis(sy * 100)), horiz | vert);
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 29), axis(sy * 70)), horiz | vert);
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 41), axis(sy * 99)), vert);
                assert_eq!(left_stick_to_dpad_buttons(axis(sx * 41), axis(sy * 100)), vert);
            }
        }
    }

    #[test]
    fn stateful_hysteresis_prevents_chatter_and_respects_neutral() {
        let mut stick = LeftStickDpad::default();
        assert!(!stick.is_active());
        assert_eq!(stick.update(ANALOG_CENTER, ANALOG_CENTER), 0);

        // Rising edge: stays off below enter radius (42), activates at 42.
        assert_eq!(stick.update(axis(35), ANALOG_CENTER), 0);
        assert_eq!(stick.update(axis(41), ANALOG_CENTER), 0);
        assert!(!stick.is_active());
        assert_eq!(stick.update(axis(42), ANALOG_CENTER), DPAD_RIGHT);
        assert!(stick.is_active());

        // Hysteresis band [32..=41]: stays engaged without chattering.
        assert_eq!(stick.update(axis(38), ANALOG_CENTER), DPAD_RIGHT);
        assert_eq!(stick.update(axis(32), ANALOG_CENTER), DPAD_RIGHT);
        assert!(stick.is_active());

        // Direction can still smoothly transition while in the hysteresis band.
        assert_eq!(stick.update(axis(32), axis(-32)), DPAD_UP | DPAD_RIGHT);
        assert_eq!(stick.update(ANALOG_CENTER, axis(-32)), DPAD_UP);
        assert!(stick.is_active());

        // Falling below exit radius (32) disengages.
        assert_eq!(stick.update(ANALOG_CENTER, axis(-31)), 0);
        assert!(!stick.is_active());

        // Bouncing back into [32..=41] does NOT re-engage until enter radius (42).
        assert_eq!(stick.update(ANALOG_CENTER, axis(-36)), 0);
        assert_eq!(stick.update(ANALOG_CENTER, axis(-41)), 0);
        assert!(!stick.is_active());
        assert_eq!(stick.update(ANALOG_CENTER, axis(-42)), DPAD_UP);
        assert!(stick.is_active());

        // reset() drops latched state immediately.
        stick.reset();
        assert!(!stick.is_active());
        assert_eq!(stick.update(ANALOG_CENTER, axis(-36)), 0);

        // Even while active, any sample inside the analog_neutral square disengages.
        for lx in (ANALOG_CENTER - 31)..=(ANALOG_CENTER + 31) {
            for ly in (ANALOG_CENTER - 31)..=(ANALOG_CENTER + 31) {
                assert_eq!(stick.update(axis(80), ANALOG_CENTER), DPAD_RIGHT);
                assert_eq!(stick.update(lx, ly), 0, "active stick must disengage at neutral ({lx}, {ly})");
                assert!(!stick.is_active());
            }
        }
    }

    #[test]
    fn interaction_router_diagonal_stick_and_physical_dpad_union() {
        let mut router = InteractionRouter::default();
        let mut stick = LeftStickDpad::default();
        let guest = (240, 320);

        // Arm router with a neutral snapshot.
        let armed = router.update(true, 0, &[], guest);
        assert!(armed.keys.is_empty());
        assert!(router.is_armed());

        // Push left stick Up-Right -> emits both KEY_UP(12) and KEY_RIGHT(15).
        let diag = stick.update(axis(90), axis(-90));
        assert_eq!(diag, DPAD_UP | DPAD_RIGHT);
        let out = router.update(true, diag, &[], guest);
        assert_eq!(out.keys, vec![down(12), down(15)]);
        assert_eq!(out.held_key_mask, (1 << 12) | (1 << 15));

        // Roll stick from Up-Right to pure Right -> releases ONLY KEY_UP(12).
        let right = stick.update(axis(90), ANALOG_CENTER);
        assert_eq!(right, DPAD_RIGHT);
        let out = router.update(true, right, &[], guest);
        assert_eq!(out.keys, vec![up(12)]);
        assert_eq!(out.held_key_mask, 1 << 15);

        // Also press physical DPAD_RIGHT while stick holds Right -> zero duplicate edges.
        let out = router.update(true, DPAD_RIGHT | right, &[], guest);
        assert!(out.keys.is_empty());
        assert_eq!(out.held_key_mask, 1 << 15);

        // Center stick while physical DPAD_RIGHT stays held -> Right remains held with zero edges.
        let neutral = stick.update(ANALOG_CENTER, ANALOG_CENTER);
        assert_eq!(neutral, 0);
        let out = router.update(true, DPAD_RIGHT | neutral, &[], guest);
        assert!(out.keys.is_empty());
        assert_eq!(out.held_key_mask, 1 << 15);

        // Release physical DPAD_RIGHT -> single Up(15).
        let out = router.update(true, 0, &[], guest);
        assert_eq!(out.keys, vec![up(15)]);
        assert_eq!(out.held_key_mask, 0);

        // Push stick Down-Left and then release -> emits both Down(13, 14) then both Up(13, 14).
        let down_left = stick.update(axis(-90), axis(90));
        assert_eq!(down_left, DPAD_DOWN | DPAD_LEFT);
        let out = router.update(true, down_left, &[], guest);
        assert_eq!(out.keys, vec![down(13), down(14)]);
        let out = router.update(true, stick.update(ANALOG_CENTER, ANALOG_CENTER), &[], guest);
        assert_eq!(out.keys, vec![up(13), up(14)]);
        assert_eq!(out.held_key_mask, 0);
    }

    #[test]
    fn game_keys_with_out_of_range_mapping_does_not_panic() {
        let mask = game_keys_with_mapping(0x2000 | 0x4000, (99, 32, 17, 5, 1, 2));
        assert_eq!(mask, 0);
    }
}
