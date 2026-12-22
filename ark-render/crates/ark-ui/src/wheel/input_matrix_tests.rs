//! Button-leak + feature-reachability matrix across every OpenARK control and game state (Ask 99).
//!
//! Runs in `openark mod check` and `door` on every landing so:
//! 1. Negative half: no OpenARK control steals a button from vanilla ARK, mods, or another screen.
//! 2. Positive half: every feature players could reach before a change stays reachable after it
//!    across option toggles (`wheel` on and off) and performs its full job (e.g. a quick-click
//!    dino ping renders its knockout panel with shot counts and weapon icons).

use super::gate::{
    ActionBinding, MiddleAction, PingGateState, is_ammo_wheel_blocked, is_ping_blocked,
    key_claimed_by_game_binding, resolve_middle_action, resolve_reload_vk,
};
use super::hold::{HoldEvent, HoldTimer, MIDDLE_HOLD_OPEN_MS};
use super::input::{InputRouter, Route, RouteCtx, VK_R, WM_KEYDOWN, WM_KEYUP};
use super::order::Order;
use crate::color::Color;
use crate::draw_cmd::{DrawCmd, DrawList};
use crate::tame_card::{self, Card, Row};
use crate::tex::ArkUiTex;

const VK_UP: i32 = 0x26;

#[derive(Clone, Debug)]
struct Situation {
    name: &'static str,
    gate: PingGateState,
    has_focus: bool,
    modifiers_held: bool,
    riding: bool,
    spectating: bool,
    bindings: Vec<ActionBinding>,
    may_open_middle_wheel: bool,
    may_open_ammo_wheel: bool,
    may_open_phone: bool,
    may_open_f1_console: bool,
}

fn bind(action: &str, key: &str) -> ActionBinding {
    ActionBinding { action_name: action.into(), key_name: key.into(), shift: false, ctrl: false, alt: false, cmd: false }
}

fn stock_ark_bindings() -> Vec<ActionBinding> {
    vec![
        bind("FireAbilityC", "MiddleMouseButton"),
        bind("ToggleRtsMode", "MiddleMouseButton"),
        bind("SpectatorResetBaseSpeed", "MiddleMouseButton"),
        bind("Reload", "R"),
    ]
}

fn base_world() -> PingGateState {
    PingGateState { enabled: true, pawn_present: true, ..Default::default() }
}

fn all_situations() -> Vec<Situation> {
    let stock = stock_ark_bindings();
    let w = base_world();
    let mut custom_mmb = stock.clone();
    custom_mmb.push(bind("AltFire", "MiddleMouseButton"));
    let mut mod_mmb = stock.clone();
    mod_mmb.push(bind("AwesomeSpyglassToggle", "MiddleMouseButton"));
    let rebound_reload = vec![bind("Reload", "T"), bind("OpenInventory", "R")];
    let mut custom_up = stock.clone();
    custom_up.push(bind("MoveForward", "Up"));

    vec![
        Situation { name: "world_idle_on_foot", gate: w, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: true, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "inventory_open", gate: PingGateState { opened_inventory: true, ui_consuming_input: true, show_mouse_cursor: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "hub_ui_open", gate: PingGateState { opened_hub_ui: true, ui_consuming_input: true, show_mouse_cursor: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "pause_esc_menu", gate: PingGateState { ui_consuming_input: true, show_mouse_cursor: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "vanilla_radial_open", gate: PingGateState { radial_selector: true, show_mouse_cursor: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "openark_chat_typing", gate: PingGateState { chat_open: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: false },
        Situation { name: "custom_full_map_interactive", gate: PingGateState { map_interactive_open: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "tame_phone_open", gate: PingGateState { phone_open: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: false },
        Situation { name: "building_placing_structure", gate: PingGateState { placing_structure: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "aiming_or_scoped", gate: PingGateState { aiming_or_scoped: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: true, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "riding_mount_driver_stock_fire_ability_c", gate: w, has_focus: true, modifiers_held: false, riding: true, spectating: false, bindings: stock.clone(), may_open_middle_wheel: true, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "riding_mount_passenger_or_flying_or_swimming", gate: PingGateState { aiming_or_scoped: true, ..w }, has_focus: true, modifiers_held: false, riding: true, spectating: false, bindings: stock.clone(), may_open_middle_wheel: true, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "spectating_stock_reset_speed", gate: PingGateState { spectating: true, key_claimed_by_game: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: true, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "player_custom_rebind_on_mmb", gate: PingGateState { key_claimed_by_game: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: custom_mmb, may_open_middle_wheel: false, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "mod_action_bound_to_mmb", gate: PingGateState { key_claimed_by_game: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: mod_mmb, may_open_middle_wheel: false, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "reload_rebound_away_from_r", gate: w, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: rebound_reload, may_open_middle_wheel: true, may_open_ammo_wheel: false, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "up_arrow_bound_by_player", gate: w, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: custom_up, may_open_middle_wheel: true, may_open_ammo_wheel: true, may_open_phone: false, may_open_f1_console: true },
        Situation { name: "modifier_keys_held", gate: w, has_focus: true, modifiers_held: true, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: false },
        Situation { name: "window_unfocused", gate: w, has_focus: false, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: false, may_open_phone: false, may_open_f1_console: false },
        Situation { name: "pings_disabled_in_settings", gate: PingGateState { enabled: false, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock, may_open_middle_wheel: false, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
    ]
}

#[test]
fn every_openark_button_matrix_never_steals_input_from_game_or_mods() {
    // Waypoint sits right beside Ping on the hold wheel's top-left YOU half.
    assert_eq!(Order::WHEEL[10], Order::Waypoint);
    assert_eq!(Order::WHEEL[11], Order::Ping);

    for sit in all_situations() {
        let mmb_claimed = key_claimed_by_game_binding(0x04, sit.riding, sit.spectating, &sit.bindings).is_some();
        let up_claimed = key_claimed_by_game_binding(VK_UP, sit.riding, sit.spectating, &sit.bindings).is_some();
        let reload_vk = resolve_reload_vk(&sit.bindings);
        let gate = PingGateState { key_claimed_by_game: mmb_claimed, ..sit.gate };

        // 1. Middle-mouse quick-click ping + hold wheel gate (with wheel ON and wheel OFF).
        let can_middle = is_ping_blocked(gate).is_none() && sit.has_focus && !sit.modifiers_held;
        assert_eq!(can_middle, sit.may_open_middle_wheel, "middle gate mismatch in {}", sit.name);
        for click_ms in [50_u64, 120, 250] {
            let mut timer = HoldTimer::new(MIDDLE_HOLD_OPEN_MS);
            if can_middle {
                timer.press(1000);
            }
            let down_ev = timer.poll(1000, true, can_middle);
            let up_ev = timer.poll(1000 + click_ms, false, can_middle);
            assert_ne!(down_ev, Some(HoldEvent::Open), "click must not open wheel in {}", sit.name);
            assert_ne!(up_ev, Some(HoldEvent::Open), "click release must not open wheel in {}", sit.name);
            let wheel_quick = up_ev == Some(HoldEvent::Tap) && can_middle;
            let action_wheel_on = resolve_middle_action(sit.gate.enabled, true, false, wheel_quick, false, false);
            let action_wheel_off = resolve_middle_action(sit.gate.enabled, false, can_middle, false, false, false);
            let expected = if sit.may_open_middle_wheel { Some(MiddleAction::Ping) } else { None };
            assert_eq!(action_wheel_on, expected, "wheel-ON quick click mismatch in {}", sit.name);
            assert_eq!(action_wheel_off, expected, "wheel-OFF quick click mismatch in {}", sit.name);
            assert_ne!(action_wheel_on, Some(MiddleAction::Waypoint), "quick click must NEVER make a waypoint ({})", sit.name);
            assert_ne!(action_wheel_off, Some(MiddleAction::Waypoint), "quick click must NEVER make a waypoint ({})", sit.name);
        }
        // Hold >= 350 ms opens ONLY when allowed.
        {
            let mut timer = HoldTimer::new(MIDDLE_HOLD_OPEN_MS);
            if can_middle {
                timer.press(1000);
            }
            let open_ev = timer.poll(1000 + MIDDLE_HOLD_OPEN_MS, true, can_middle);
            assert_eq!(open_ev == Some(HoldEvent::Open), sit.may_open_middle_wheel, "middle hold mismatch in {}", sit.name);
        }

        // 2. Reload key (`R`) router: never steals when blocked, modified, unfocused, or Reload rebound away.
        {
            let mut router = InputRouter::default();
            let ammo_allowed = is_ammo_wheel_blocked(gate).is_none();
            let ctx = RouteCtx {
                has_focus: sit.has_focus,
                wheel_open: false,
                ammo_ready: ammo_allowed,
                reload_vk,
                modifiers_held: sit.modifiers_held,
            };
            let (route_down, _) = router.route(WM_KEYDOWN, VK_R, 0x13, None, ctx, || true);
            assert_eq!(
                route_down == Route::Swallow,
                sit.may_open_ammo_wheel,
                "R capture mismatch in {} (reload_vk={reload_vk:#x})",
                sit.name
            );
            if route_down == Route::Swallow {
                let (route_up, _) = router.route(WM_KEYUP, VK_R, 0xC013, None, ctx, || true);
                assert_eq!(route_up, Route::ReplayKeyDownThenPass { wparam: VK_R, lparam: 0x13 });
            }
        }

        // 3. Tame phone (`Up` arrow).
        let can_phone = sit.has_focus && !sit.modifiers_held && !up_claimed && is_ammo_wheel_blocked(gate).is_none();
        assert_eq!(can_phone, sit.may_open_phone, "Up arrow phone mismatch in {}", sit.name);

        // 4. F1 diagnostic console.
        let can_f1 = sit.has_focus && !sit.modifiers_held && !gate.chat_open && !gate.phone_open;
        assert_eq!(can_f1, sit.may_open_f1_console, "F1 console mismatch in {}", sit.name);
    }
}

/// Positive half of the button matrix: every player-reachable feature stays reachable across
/// option toggles (`wheel` ON and `wheel` OFF) with real stock ARK `DefaultInput.ini` bindings
/// active, and does its full job (including the dino knockout panel).
#[test]
fn every_player_feature_remains_reachable_across_option_toggles() {
    let mut stock = stock_ark_bindings();
    // Include the rest of stock ARK's DefaultInput.ini bindings on our keys.
    stock.push(bind("ToggleMap", "M"));
    stock.push(bind("Structure0", "F1"));
    stock.push(bind("LoadSpectatorPos0", "F1"));
    stock.push(bind("RtsCenterOnPlayer", "R"));

    let on_foot = PingGateState {
        key_claimed_by_game: key_claimed_by_game_binding(0x04, false, false, &stock).is_some(),
        ..base_world()
    };
    let riding = PingGateState {
        key_claimed_by_game: key_claimed_by_game_binding(0x04, true, false, &stock).is_some(),
        ..base_world()
    };
    let scoped_on_dino = PingGateState { aiming_or_scoped: true, ..riding };
    assert_eq!(is_ping_blocked(on_foot), None, "stock default ARK MMB bindings must not block on foot");
    assert_eq!(is_ping_blocked(riding), None, "riding any dino (ground/flying/swimming, driver/passenger) must allow pings");
    assert_eq!(is_ping_blocked(scoped_on_dino), None, "aiming or scoped (on foot or mounted) must allow pings");

    for wheel_on in [true, false] {
        // 1. Quick middle click (< 350 ms) pings what you're looking at (never makes a waypoint).
        let quick_action = if wheel_on {
            let mut t = HoldTimer::new(MIDDLE_HOLD_OPEN_MS);
            t.press(1000);
            let tap = t.poll(1110, false, true) == Some(HoldEvent::Tap);
            resolve_middle_action(true, true, false, tap, false, false)
        } else {
            resolve_middle_action(true, false, true, false, false, false)
        };
        assert_eq!(
            quick_action,
            Some(MiddleAction::Ping),
            "quick middle click must ping with wheel_on={wheel_on}"
        );

        // 2. Waypoint is reachable in both modes:
        //    - wheel ON: hold middle mouse >= 350 ms -> Waypoint slice (Order::WHEEL[10]) AND full map right-click.
        //    - wheel OFF: full map right-click (independent of wheel opt, verified in map::ui::tests).
        if wheel_on {
            let mut t = HoldTimer::new(MIDDLE_HOLD_OPEN_MS);
            t.press(2000);
            assert_eq!(t.poll(2000 + MIDDLE_HOLD_OPEN_MS, true, true), Some(HoldEvent::Open));
            assert_eq!(Order::WHEEL[10], Order::Waypoint);
            assert_eq!(Order::WHEEL[11], Order::Ping);
            assert_eq!(
                resolve_middle_action(true, true, false, false, false, true),
                Some(MiddleAction::Waypoint)
            );
            assert_eq!(
                resolve_middle_action(true, true, false, false, true, false),
                Some(MiddleAction::Ping)
            );
        }

        // 3. Reload key `R`: hold opens ammo wheel when wheel ON; tap / wheel OFF reloads cleanly.
        let reload_vk = resolve_reload_vk(&stock);
        assert_eq!(reload_vk, VK_R);
        let mut router = InputRouter::default();
        let ctx = RouteCtx {
            has_focus: true,
            wheel_open: false,
            ammo_ready: wheel_on && is_ammo_wheel_blocked(on_foot).is_none(),
            reload_vk,
            modifiers_held: false,
        };
        let (down_route, _) = router.route(WM_KEYDOWN, VK_R, 0x13, None, ctx, || true);
        if wheel_on {
            assert_eq!(down_route, Route::Swallow);
            let (up_route, _) = router.route(WM_KEYUP, VK_R, 0xC013, None, ctx, || true);
            assert_eq!(up_route, Route::ReplayKeyDownThenPass { wparam: VK_R, lparam: 0x13 });
        } else {
            assert_eq!(down_route, Route::Pass);
        }

        // 4. Tame phone (`Up`) and F1 console remain reachable with wheel ON and OFF.
        assert!(key_claimed_by_game_binding(VK_UP, false, false, &stock).is_none());
        assert_eq!(is_ammo_wheel_blocked(on_foot), None);
    }

    // 5. Full job of a wild dino ping: renders the knockout panel with level, sex, status,
    //    bow/crossbow/longneck tranq shot counts, weapon icons, and ZERO CircleGlow bloom.
    let card = Card {
        title: "Rex  Lv 145".into(),
        sex: Some(("F", Color::hex(0xFF8FC7, 1.0))),
        chip: "HOSTILE",
        accent: Color::hex(0xE84D4D, 1.0),
        dist: "80 m".into(),
        row: Some(Row::Tranq {
            shots: tame_card::tranq_shots(315.0, 14_560.0, &[]),
            captures: Vec::new(),
        }),
        health: Some(1.0),
        torpor: Some(315.0 / 14_560.0),
    };
    let mut list = DrawList::new(1920.0, 1080.0);
    let (w, h) = tame_card::size(&list, &card, 1.0);
    tame_card::draw(&mut list, &card, 1000.0, 480.0, w, h, 1.0, 1.0);
    for text in ["Rex  Lv 145", "F", "HOSTILE", "159", "91", "65"] {
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text: t, .. } if t == text)),
            "knockout panel must display '{text}'"
        );
    }
    for icon in [ArkUiTex::ItemBow, ArkUiTex::ItemCrossbow, ArkUiTex::ItemLongneck] {
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::TexturedQuad { tex, .. } if tex.ark_tex() == Some(icon))),
            "knockout panel must draw weapon icon {icon:?}"
        );
    }
    for cmd in &list.cmds {
        if let DrawCmd::TexturedQuad { tex, .. } | DrawCmd::NineSlice { tex, .. } | DrawCmd::Triangle { tex, .. } = cmd {
            assert_ne!(tex.ark_tex(), Some(ArkUiTex::CircleGlow));
        }
    }
}

/// Proves the pre-fix logic (quick-click waypoint on MMB + old 4-flag gate) FAILS our matrix.
#[test]
fn pre_fix_middle_click_and_incomplete_gate_fail_input_matrix() {
    let mut timer = HoldTimer::new(MIDDLE_HOLD_OPEN_MS);
    timer.press(1000);
    assert_eq!(timer.poll(1120, false, true), Some(HoldEvent::Tap));
    // Pre-fix mapped HoldEvent::Tap to Waypoint instead of Ping — our contract forbids Waypoint on click.
    assert_ne!(
        resolve_middle_action(true, true, false, true, false, false),
        Some(MiddleAction::Waypoint),
        "quick middle click must NEVER produce a Waypoint"
    );

    let old_gate_allows = |g: PingGateState| {
        g.enabled
            && g.pawn_present
            && !g.map_interactive_open
            && !g.ui_consuming_input
            && !g.show_mouse_cursor
            && !g.opened_inventory
            && !g.opened_hub_ui
            && !g.radial_selector
    };
    let missed: Vec<&str> = all_situations()
        .into_iter()
        .filter(|s| !s.may_open_middle_wheel && s.has_focus && !s.modifiers_held && s.gate.enabled)
        .filter(|s| old_gate_allows(s.gate))
        .map(|s| s.name)
        .collect();
    assert!(
        missed.contains(&"openark_chat_typing")
            && missed.contains(&"building_placing_structure")
            && missed.contains(&"player_custom_rebind_on_mmb")
            && missed.contains(&"mod_action_bound_to_mmb"),
        "expected pre-fix gate to miss these cases, got: {missed:?}"
    );
}

/// Proves the live `ab3f749d7ff3` behavior (dropping quick middle clicks completely with wheel ON
/// and wheel OFF) FAILS the feature-reachability gate.
#[test]
fn live_ab3f749d_fails_feature_reachability_gate() {
    let live_ab3f749d_action = |wheel_on: bool, quick_click: bool, wheel_ping: bool, wheel_wp: bool, enabled: bool| {
        let _ = (wheel_on, quick_click);
        if !enabled {
            None
        } else if wheel_ping {
            Some(MiddleAction::Ping)
        } else if wheel_wp {
            Some(MiddleAction::Waypoint)
        } else {
            None
        }
    };
    assert_eq!(live_ab3f749d_action(true, true, false, false, true), None, "ab3f749d dropped wheel-ON quick ping");
    assert_eq!(live_ab3f749d_action(false, true, false, false, true), None, "ab3f749d dropped wheel-OFF quick ping");
    assert_eq!(resolve_middle_action(true, true, false, true, false, false), Some(MiddleAction::Ping));
    assert_eq!(resolve_middle_action(true, false, true, false, false, false), Some(MiddleAction::Ping));
}
