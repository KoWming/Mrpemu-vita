use mrp_vita_host::{input::KeyEdge, interaction::{
    game_keys, InteractionLayout, InteractionRouter, Output, PointerEdge, TouchContact, SELECT,
}};

const GUEST: (u32, u32) = (240, 320);
fn touch(id: u32, x: f32, y: f32) -> TouchContact { TouchContact { id, x, y } }
fn key(key: u8, down: bool) -> KeyEdge { KeyEdge { key, down } }
fn step(r: &mut InteractionRouter, buttons: u32, touches: &[TouchContact]) -> Output {
    r.update(true, buttons, touches, GUEST)
}
fn ready() -> InteractionRouter {
    let mut r = InteractionRouter::default();
    assert_eq!(step(&mut r, 0, &[]), Output::default());
    assert!(r.is_armed());
    r
}
fn control(id: u32, key: u8) -> TouchContact {
    let layout = InteractionLayout::shared();
    let c = layout.controls.iter().find(|c| c.key == key).unwrap();
    touch(id, (c.rect.x + c.rect.width / 2.) * 2., (c.rect.y + c.rect.height / 2.) * 2.)
}
fn menu(id: u32) -> TouchContact {
    let m = InteractionLayout::shared().menu;
    touch(id, (m.x + m.width / 2.) * 2., (m.y + m.height / 2.) * 2.)
}

#[test]
fn shared_layout_portrait_and_landscape_stay_inside_reserved_game_area() {
    let layout = InteractionLayout::shared();
    let v = layout.viewport(GUEST).unwrap();
    assert_eq!((v.x, v.y, v.width, v.height), (276., 0., 408., 544.));
    let wide = layout.viewport((320, 240)).unwrap();
    assert_eq!((wide.x, wide.y, wide.width, wide.height), (276., 119., 408., 306.));
    assert!(layout.viewport((0, 320)).is_err());
    assert_eq!(layout.controls.len(), 19);
}

#[test]
fn physical_mapping_matches_original_and_select_has_no_guest_key() {
    for (button, mrp) in [(0x10,12),(0x40,13),(0x80,14),(0x20,15),
        (0x4000,20),(0x8000,17),(0x2000,18),(0x1000,5),(0x100,1),(0x200,3),(0x8,11)] {
        assert_eq!(game_keys(button), 1 << mrp);
    }
    assert_eq!(game_keys(SELECT), 0);
    assert_eq!(game_keys(0x4000 | 0x1000), (1 << 20) | (1 << 5));
}

#[test]
fn startup_and_resume_require_active_neutral_snapshot() {
    let mut r = InteractionRouter::default();
    assert_eq!(step(&mut r, 0x4000, &[control(2, 1)]), Output::default());
    assert_eq!(step(&mut r, 0, &[control(2, 1)]), Output::default());
    step(&mut r, 0, &[]);
    assert_eq!(step(&mut r, 0x4000, &[]).keys, vec![key(20, true)]);
    assert_eq!(r.update(false, 0x4000, &[], GUEST).keys, vec![key(20, false)]);
    r.update(false, 0, &[], GUEST); // Menu-neutral does not arm the guest.
    assert!(step(&mut r, 0x4000, &[]).keys.is_empty());
    step(&mut r, 0, &[]);
    assert_eq!(step(&mut r, 0x4000, &[]).keys, vec![key(20, true)]);
}

#[test]
fn all_shared_virtual_controls_route_exactly_the_declared_key() {
    for c in InteractionLayout::shared().controls {
        let mut r = ready();
        assert_eq!(step(&mut r, 0, &[control(9, c.key)]).keys, vec![key(c.key, true)]);
        assert_eq!(step(&mut r, 0, &[]).keys, vec![key(c.key, false)]);
    }
}

#[test]
fn physical_and_multiple_touch_sources_are_ored_atomically() {
    let mut r = ready();
    assert_eq!(step(&mut r, 0x100, &[]).keys, vec![key(1, true)]);
    // Physical release and touch press in the SAME snapshot cannot pulse up/down.
    let a = control(1, 1);
    let b = control(2, 1);
    assert!(step(&mut r, 0, &[a, b]).keys.is_empty());
    assert!(step(&mut r, 0, &[b]).keys.is_empty());
    assert!(step(&mut r, 0x100, &[]).keys.is_empty());
    assert_eq!(r.held_key_mask(), 1 << 1);
    assert_eq!(step(&mut r, 0, &[]).keys, vec![key(1, false)]);
    assert_eq!(r.held_key_mask(), 0);
}

#[test]
fn side_slide_releases_before_press_and_cannot_enter_game_or_menu() {
    let mut r = ready();
    step(&mut r, 0, &[control(4, 9)]);
    assert_eq!(step(&mut r, 0, &[control(4, 1)]).keys,
        vec![key(9, false), key(1, true)]);
    let out = step(&mut r, 0, &[touch(4, 480., 272.)]);
    assert_eq!(out.keys, vec![key(1, false)]);
    assert!(out.pointer.is_empty());
    assert!(!step(&mut r, 0, &[menu(4)]).request_menu);
    assert_eq!(step(&mut r, 0, &[control(4, 2)]).keys, vec![key(2, true)]);
}

#[test]
fn pointer_lifecycle_id_disappearance_and_reuse() {
    let mut r = ready();
    assert_eq!(step(&mut r, 0, &[touch(7, 480., 272.)]).pointer,
        vec![PointerEdge::Down { x: 120., y: 160. }]);
    assert!(step(&mut r, 0, &[touch(7, 480., 272.)]).pointer.is_empty());
    let moved = step(&mut r, 0, &[touch(7, 276., 0.)]);
    assert_eq!(moved.pointer, vec![PointerEdge::Move { x: 0., y: 0. }]);
    assert_eq!(step(&mut r, 0, &[]).pointer, vec![PointerEdge::Up { x: 0., y: 0. }]);
    assert_eq!(step(&mut r, 0, &[touch(7, 480., 272.)]).pointer,
        vec![PointerEdge::Down { x: 120., y: 160. }]);
}

#[test]
fn single_pointer_owner_cannot_be_stolen_or_inherited_by_held_finger() {
    let mut r = ready();
    let a = touch(9, 480., 272.);
    let b = touch(1, 276., 0.);
    step(&mut r, 0, &[a]);
    assert!(step(&mut r, 0, &[b, a]).pointer.is_empty());
    assert_eq!(step(&mut r, 0, &[b]).pointer, vec![PointerEdge::Up { x: 120., y: 160. }]);
    assert!(step(&mut r, 0, &[b]).pointer.is_empty());
    step(&mut r, 0, &[]);
    assert_eq!(step(&mut r, 0, &[b, a]).pointer, vec![PointerEdge::Down { x: 0., y: 0. }]);
}

#[test]
fn old_pointer_up_precedes_new_pointer_down() {
    let mut r = ready();
    step(&mut r, 0, &[touch(9, 480., 272.)]);
    assert_eq!(step(&mut r, 0, &[touch(2, 276., 0.)]).pointer,
        vec![PointerEdge::Up { x: 120., y: 160. }, PointerEdge::Down { x: 0., y: 0. }]);
}

#[test]
fn pointer_drag_out_releases_and_reentry_needs_a_new_contact() {
    for (x, y) in [(684., 272.), (480., 544.), (275.99, 272.),
        (480., -1.), (f32::NAN, 20.), (20., f32::INFINITY), (f32::NEG_INFINITY, 0.)] {
        let mut r = ready();
        step(&mut r, 0, &[touch(1, 480., 272.)]);
        assert_eq!(step(&mut r, 0, &[touch(1, x, y)]).pointer,
            vec![PointerEdge::Up { x: 120., y: 160. }]);
        assert!(step(&mut r, 0, &[touch(1, 480., 272.)]).pointer.is_empty());
        assert!(step(&mut r, 0, &[control(1, 2)]).keys.is_empty());
        assert!(step(&mut r, 0, &[]).pointer.is_empty());
    }
}

#[test]
fn invalid_initial_coordinates_and_half_open_boundaries_never_click() {
    for (x, y) in [(684., 0.), (276., 544.), (-1., 0.), (960., 544.),
        (f32::NAN, 100.), (f32::INFINITY, 0.), (0., f32::NEG_INFINITY)] {
        let mut r = ready();
        assert_eq!(step(&mut r, 0, &[touch(1, x, y)]), Output::default());
        assert!(step(&mut r, 0, &[touch(1, 480., 272.)]).pointer.is_empty());
    }
    let mut r = ready();
    assert_eq!(step(&mut r, 0, &[touch(1, 683.999, 543.999)]).pointer,
        vec![PointerEdge::Down { x: 239., y: 319. }]);
}

#[test]
fn menu_request_releases_everything_before_pause_and_only_edges() {
    for physical in [true, false] {
        let mut r = ready();
        let game = touch(9, 480., 272.);
        let side = control(3, 2);
        step(&mut r, 0x4000, &[game, side]);
        let out = if physical { step(&mut r, SELECT | 0x4000, &[game, side]) }
            else { step(&mut r, 0x4000, &[game, side, menu(4)]) };
        assert!(out.request_menu);
        assert_eq!(out.keys, vec![key(2, false), key(20, false)]);
        assert_eq!(out.pointer, vec![PointerEdge::Up { x: 120., y: 160. }]);
        assert_eq!(out.held_key_mask, 0);
        assert_eq!(step(&mut r, SELECT, &[menu(4)]), Output::default());
        // Simulate Pause failure: active remains true; neutral re-arms, no latch.
        step(&mut r, 0, &[]);
        assert_eq!(step(&mut r, 0x4000, &[]).keys, vec![key(20, true)]);
    }
}

#[test]
fn pause_drag_and_blocked_touch_reuse_cannot_click_through() {
    let mut r = ready();
    step(&mut r, 0x100, &[touch(7, 480., 272.)]);
    let out = r.update(false, 0x100, &[touch(7, 500., 280.)], GUEST);
    assert_eq!(out.keys, vec![key(1, false)]);
    assert_eq!(out.pointer, vec![PointerEdge::Up { x: 120., y: 160. }]);
    assert_eq!(r.update(false, 0, &[control(7, 2)], GUEST), Output::default());
    assert_eq!(step(&mut r, 0, &[control(7, 2)]), Output::default());
    assert_eq!(step(&mut r, 0, &[touch(8, 480., 272.)]), Output::default());
    step(&mut r, 0, &[]);
    assert_eq!(step(&mut r, 0, &[control(7, 2)]).keys, vec![key(2, true)]);
}

#[test]
fn invalid_or_changed_guest_dimensions_release_and_require_neutral() {
    for dims in [(0, 320), (320, 240)] {
        let mut r = ready();
        step(&mut r, 0x100, &[touch(1, 480., 272.)]);
        let out = r.update(true, 0x100, &[touch(1, 480., 272.)], dims);
        assert_eq!(out.keys, vec![key(1, false)]);
        assert_eq!(out.pointer, vec![PointerEdge::Up { x: 120., y: 160. }]);
        assert_eq!(r.held_key_mask(), 0);
    }
}

#[test]
fn duplicate_ids_never_emit_multiple_pointer_downs() {
    let mut r = ready();
    let out = step(&mut r, 0, &[touch(1, 480., 272.), touch(1, 276., 0.)]);
    assert_eq!(out.pointer, vec![PointerEdge::Down { x: 120., y: 160. }]);
}

#[test]
fn pure_wings_gates_hidden_keys_and_footer_actions_respect_mode() {
    use mrp_vita_host::interaction::WingAction;
    let mut r = ready();
    // Normal mode: left footer toggles pure wings, right footer toggles reversed.
    assert_eq!(step(&mut r, 0, &[touch(1, 138., 510.)]).wing_action, Some(WingAction::TogglePureWings));
    assert_eq!(step(&mut r, 0, &[touch(2, 820., 510.)]).wing_action, Some(WingAction::ToggleReversed));

    // Pure wings with keys closed: virtual keys do not fire, right footer toggles keys.
    let mut r = ready();
    r.set_pure_mode(true, false);
    assert!(step(&mut r, 0, &[control(3, 1)]).keys.is_empty());
    assert_eq!(step(&mut r, 0, &[touch(4, 138., 510.)]).wing_action, None);
    assert_eq!(step(&mut r, 0, &[touch(5, 820., 510.)]).wing_action, Some(WingAction::TogglePureKeys));

    // Pure wings with keys open: virtual keys work and left footer toggles reversed.
    let mut r = ready();
    r.set_pure_mode(true, true);
    assert_eq!(step(&mut r, 0, &[control(6, 1)]).keys, vec![key(1, true)]);
    assert_eq!(step(&mut r, 0, &[touch(7, 138., 510.)]).wing_action, Some(WingAction::ToggleReversed));
}

#[test]
fn wing_touch_mask_tracks_touch_controls_footers_and_menu_not_physical() {
    use mrp_vita_host::interaction::{WING_BIT_MENU, WING_BIT_NAV_FOOT, WING_BIT_NUM_FOOT};
    let mut r = ready();
    // Physical Vita buttons do not light up touch-only side-wing feedback.
    let phys = step(&mut r, 0x4000, &[]);
    assert_eq!(phys.held_key_mask, 1 << 20);
    assert_eq!(phys.wing_touch_mask, 0);
    step(&mut r, 0, &[]);

    // Touching virtual key 5 + left softkey lights up both bits and clears on release.
    let down = step(&mut r, 0, &[control(1, 5), control(2, 17)]);
    assert_eq!(down.wing_touch_mask, (1 << 5) | (1 << 17));
    let up = step(&mut r, 0, &[]);
    assert_eq!(up.wing_touch_mask, 0);

    // Holding nav/num footer buttons reports their dedicated feedback bits until released.
    let nav_hold = step(&mut r, 0, &[touch(3, 138., 510.)]);
    assert_eq!(nav_hold.wing_touch_mask, WING_BIT_NAV_FOOT);
    let nav_still = step(&mut r, 0, &[touch(3, 138., 510.)]);
    assert_eq!(nav_still.wing_touch_mask, WING_BIT_NAV_FOOT);
    assert_eq!(step(&mut r, 0, &[]).wing_touch_mask, 0);

    let num_hold = step(&mut r, 0, &[touch(4, 820., 510.)]);
    assert_eq!(num_hold.wing_touch_mask, WING_BIT_NUM_FOOT);
    assert_eq!(step(&mut r, 0, &[]).wing_touch_mask, 0);

    // Tapping the top-left Menu button reports WING_BIT_MENU alongside request_menu.
    let menu_hit = step(&mut r, 0, &[menu(5)]);
    assert!(menu_hit.request_menu);
    assert_eq!(menu_hit.wing_touch_mask, WING_BIT_MENU);
}
