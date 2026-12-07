use mrp_vita_host::{
    input::KeyEdge,
    interaction::{
        InteractionLayout, InteractionRouter, Output, TouchContact, SELECT,
        WING_BIT_MENU, WING_BIT_NAV_FOOT, WING_BIT_NUM_FOOT,
    },
    settings::{self, EmulatorSettings},
    wing_feedback::WingFeedback,
};
use std::{sync::{Mutex, MutexGuard}, time::{Duration, Instant}};

const GUEST: (u32, u32) = (240, 320);
static SETTINGS: Mutex<()> = Mutex::new(());

// These tests change hot settings. Serialize them within this integration binary
// and restore the caller's values, including the transient pure-key visibility.
struct SettingsGuard {
    previous: EmulatorSettings,
    pure_keys: bool,
    _lock: MutexGuard<'static, ()>,
}
impl SettingsGuard {
    fn new() -> Self {
        let lock = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
        let guard = Self {
            previous: settings::get_current_settings(),
            pure_keys: settings::is_pure_keys(),
            _lock: lock,
        };
        settings::apply_settings(&EmulatorSettings::default());
        settings::set_pure_keys(false);
        guard
    }
}
impl Drop for SettingsGuard {
    fn drop(&mut self) {
        settings::apply_settings(&self.previous);
        settings::set_pure_keys(self.pure_keys);
    }
}

fn at(start: Instant, millis: u64) -> Instant {
    start + Duration::from_millis(millis)
}
fn visual(feedback: &mut WingFeedback, active: bool, output: &Output, now: Instant) -> u32 {
    feedback.update(active, output.held_key_mask, output.wing_touch_mask, now)
}
fn ready() -> InteractionRouter {
    let mut router = InteractionRouter::default();
    assert_eq!(router.update(true, 0, &[], GUEST), Output::default());
    assert!(router.is_armed());
    router
}
fn point(id: u32, x: f32, y: f32, reversed: bool) -> TouchContact {
    let x = if reversed {
        if x < 138. { x + 342. } else if x >= 342. { x - 342. } else { x }
    } else { x };
    TouchContact { id, x: x * 2., y: y * 2. }
}
fn control(id: u32, key: u8, reversed: bool) -> TouchContact {
    let layout = InteractionLayout::shared();
    let control = layout.controls.iter().find(|c| c.key == key).unwrap();
    point(id, control.rect.x + control.rect.width / 2.,
        control.rect.y + control.rect.height / 2., reversed)
}

#[test]
fn physical_touch_and_footer_feedback_keep_semantic_bits_in_normal_pure_and_reversed_modes() {
    let _settings = SettingsGuard::new();
    for reversed in [false, true] {
        for (pure_wings, pure_keys) in [(false, false), (true, false), (true, true)] {
            let mut config = EmulatorSettings::default();
            config.keypad_side = if reversed { "reverse" } else { "normal" }.into();
            config.pure_wings = pure_wings;
            settings::apply_settings(&config);
            settings::set_pure_keys(pure_keys);
            let mut router = ready();
            router.set_pure_mode(pure_wings, pure_keys);
            let mut feedback = WingFeedback::default();
            let start = Instant::now();
            let touch_enabled = !pure_wings || pure_keys;
            let expected = (1 << 12) | if touch_enabled { 1 << 5 } else { 0 };
            let down = router.update(true, 0x10, &[control(1, 5, reversed)], GUEST);
            assert_eq!(down.held_key_mask, expected);
            assert_eq!(down.wing_touch_mask, if touch_enabled { 1 << 5 } else { 0 });
            assert_eq!(visual(&mut feedback, true, &down, start), expected);
            let up = router.update(true, 0, &[], GUEST);
            assert!(up.keys.iter().all(|edge| !edge.down));
            assert_eq!(up.keys.len(), expected.count_ones() as usize);
            assert_eq!(up.held_key_mask, 0);
            assert_eq!(visual(&mut feedback, true, &up, at(start, 1)), expected);
            assert_eq!(visual(&mut feedback, true, &up, at(start, 75)), 0);

            // Pure mode may hide nav footer; the num footer stays available to
            // open/close keys. Reversal moves geometry, never feedback bit IDs.
            for (id, x, expected) in [
                (2, 69., if pure_wings && !pure_keys { 0 } else { WING_BIT_NAV_FOOT }),
                (3, 411., WING_BIT_NUM_FOOT),
            ] {
                feedback.clear();
                let down = router.update(true, 0, &[point(id, x, 255., reversed)], GUEST);
                assert_eq!(down.wing_touch_mask, expected);
                assert_eq!(visual(&mut feedback, true, &down, start), expected);
                let up = router.update(true, 0, &[], GUEST);
                assert_eq!(up.wing_touch_mask, 0);
                assert_eq!(visual(&mut feedback, true, &up, at(start, 1)), expected);
                assert_eq!(visual(&mut feedback, true, &up, at(start, 75)), 0);
            }
        }
    }
}

#[test]
fn feedback_observes_remapped_physical_keys_without_creating_guest_edges() {
    let _settings = SettingsGuard::new();
    let mut config = EmulatorSettings::default();
    config.btn_triangle = 10;
    settings::apply_settings(&config);
    let mut router = ready();
    let mut feedback = WingFeedback::default();
    let start = Instant::now();
    let down = router.update(true, 0x1000, &[], GUEST);
    assert_eq!(down.keys, vec![KeyEdge { key: 10, down: true }]);
    assert_eq!(down.wing_touch_mask, 0);
    assert_eq!(visual(&mut feedback, true, &down, start), 1 << 10);
    let held = router.update(true, 0x1000, &[], GUEST);
    assert!(held.keys.is_empty());
    assert_eq!(visual(&mut feedback, true, &held, at(start, 500)), 1 << 10);
    let up = router.update(true, 0, &[], GUEST);
    assert_eq!(up.keys, vec![KeyEdge { key: 10, down: false }]);
    assert_eq!(visual(&mut feedback, true, &up, at(start, 501)), 0);
}

#[test]
fn cancel_and_menu_release_guest_keys_before_feedback_can_survive_pause() {
    let _settings = SettingsGuard::new();
    for menu_touch in [false, true] {
        let mut router = ready();
        let mut feedback = WingFeedback::default();
        let start = Instant::now();
        let down = router.update(true, 0x10, &[control(1, 5, false)], GUEST);
        visual(&mut feedback, true, &down, start);
        let menu = InteractionLayout::shared().menu;
        let menu_contact = point(2, menu.x + menu.width / 2., menu.y + menu.height / 2., false);
        let contacts = if menu_touch { vec![menu_contact] } else { vec![] };
        let out = router.update(true, if menu_touch { 0 } else { SELECT }, &contacts, GUEST);
        assert!(out.request_menu);
        assert!(out.keys.iter().all(|edge| !edge.down));
        assert_eq!(out.keys.len(), 2);
        assert_eq!(out.held_key_mask, 0);
        assert_eq!(out.wing_touch_mask, if menu_touch { WING_BIT_MENU } else { 0 });
        if menu_touch {
            assert_ne!(visual(&mut feedback, true, &out, at(start, 1)) & WING_BIT_MENU, 0);
        }
        let paused = router.update(false, 0, &[], GUEST);
        assert_eq!(visual(&mut feedback, false, &paused, at(start, 2)), 0);
        // Held input cannot re-arm on resume, nor replay a cancelled flash.
        let held = router.update(true, 0x10, &[], GUEST);
        assert!(held.keys.is_empty());
        assert_eq!(visual(&mut feedback, true, &held, at(start, 3)), 0);
        router.update(true, 0, &[], GUEST);
        let down = router.update(true, 0x10, &[], GUEST);
        assert_eq!(down.keys, vec![KeyEdge { key: 12, down: true }]);
        assert_eq!(visual(&mut feedback, true, &down, at(start, 4)), 1 << 12);
        let cancelled = router.update(false, 0x10, &[], GUEST);
        assert_eq!(cancelled.keys, vec![KeyEdge { key: 12, down: false }]);
        assert_eq!(visual(&mut feedback, false, &cancelled, at(start, 5)), 0);
    }
}
