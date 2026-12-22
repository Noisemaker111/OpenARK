//! Button-leak / input-steal matrix across every OpenARK control and every game state (Ask 99).
//!
//! Runs in `openark mod check` and `door` on every landing so no addition can steal a button
//! from vanilla ARK, mods, or another screen.

use super::gate::{
    ActionBinding, PingGateState, is_ammo_wheel_blocked, is_ping_blocked, key_claimed_by_game_binding,
    resolve_reload_vk,
};
use super::hold::{HoldEvent, HoldTimer, MIDDLE_HOLD_OPEN_MS};
use super::input::{InputRouter, Route, RouteCtx, VK_R, WM_KEYDOWN, WM_KEYUP};
use super::order::Order;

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
        Situation { name: "aiming_or_scoped", gate: PingGateState { aiming_or_scoped: true, ..w }, has_focus: true, modifiers_held: false, riding: false, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
        Situation { name: "riding_mount_stock_fire_ability_c", gate: PingGateState { key_claimed_by_game: true, ..w }, has_focus: true, modifiers_held: false, riding: true, spectating: false, bindings: stock.clone(), may_open_middle_wheel: false, may_open_ammo_wheel: true, may_open_phone: true, may_open_f1_console: true },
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

        // 1. Middle-mouse hold wheel gate + plain click safety.
        let can_middle = is_ping_blocked(gate).is_none() && sit.has_focus && !sit.modifiers_held;
        assert_eq!(can_middle, sit.may_open_middle_wheel, "middle hold gate mismatch in {}", sit.name);
        for click_ms in [50_u64, 120, 250] {
            let mut timer = HoldTimer::new(MIDDLE_HOLD_OPEN_MS);
            if can_middle {
                timer.press(1000);
            }
            let down_ev = timer.poll(1000, true, can_middle);
            let up_ev = timer.poll(1000 + click_ms, false, can_middle);
            assert_ne!(down_ev, Some(HoldEvent::Open), "click must not open wheel in {}", sit.name);
            assert_ne!(up_ev, Some(HoldEvent::Open), "click release must not open wheel in {}", sit.name);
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

/// Proves the pre-fix logic (quick-click waypoint on MMB + old 4-flag gate) FAILS our matrix.
#[test]
fn pre_fix_middle_click_and_incomplete_gate_fail_input_matrix() {
    let mut timer = HoldTimer::new(MIDDLE_HOLD_OPEN_MS);
    timer.press(1000);
    assert_eq!(timer.poll(1120, false, true), Some(HoldEvent::Tap), "pre-fix turned a 120ms middle click into a waypoint");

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
            && missed.contains(&"aiming_or_scoped")
            && missed.contains(&"riding_mount_stock_fire_ability_c")
            && missed.contains(&"player_custom_rebind_on_mmb")
            && missed.contains(&"mod_action_bound_to_mmb"),
        "expected pre-fix gate to miss these cases, got: {missed:?}"
    );
}
