//! Pure input-gating and `UPlayerInput::ActionMappings` arbitration for OpenARK controls.
//!
//! Lives in `ark-ui` (platform-independent) so both `openark mod check` and `door` execute the
//! full vanilla-parity and button-leak test matrices on Linux and Windows before any commit lands.

use super::input::VK_R;

/// Pure UI/input gate for pinging & the middle-mouse command wheel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PingGateState {
    pub enabled: bool,
    pub pawn_present: bool,
    pub show_mouse_cursor: bool,
    pub opened_inventory: bool,
    pub opened_hub_ui: bool,
    pub radial_selector: bool,
    pub ui_consuming_input: bool,
    pub map_interactive_open: bool,
    pub chat_open: bool,
    pub phone_open: bool,
    pub placing_structure: bool,
    pub aiming_or_scoped: bool,
    pub spectating: bool,
    pub key_claimed_by_game: bool,
}

/// Gate for middle-mouse command wheel / world ping / waypoint: allowed whenever playing in the
/// world (on foot, riding any dino as driver or passenger on ground/air/water, and aiming/scoped),
/// while blocking typing, menus/overlays, structure placement, spectating, and custom/mod bindings.
pub fn is_ping_blocked(g: PingGateState) -> Option<&'static str> {
    if !g.enabled {
        return Some("pings disabled in settings");
    }
    if !g.pawn_present {
        return Some("no active pawn");
    }
    if g.spectating {
        return Some("spectator mode active");
    }
    if g.map_interactive_open {
        return Some("interactive map cursor open");
    }
    if g.chat_open {
        return Some("OpenARK chat input is open");
    }
    if g.phone_open {
        return Some("tame phone is open");
    }
    if g.ui_consuming_input {
        return Some("ARK UI is consuming input");
    }
    if g.show_mouse_cursor {
        return Some("mouse cursor is showing");
    }
    if g.opened_inventory {
        return Some("inventory is open");
    }
    if g.opened_hub_ui {
        return Some("hub UI is open");
    }
    if g.radial_selector {
        return Some("radial menu is open");
    }
    if g.placing_structure {
        return Some("placing a structure");
    }
    if g.key_claimed_by_game {
        return Some("button is bound to an active game or mod action");
    }
    None
}

/// Gate for the hold-R ammo wheel: blocks UI screens, chat, phone, map, structure placement, and
/// spectating, while explicitly ALLOWING aiming/scoped, moving, riding (mounted weapons), and
/// mid-reload so the player can switch ammo seamlessly in combat.
pub fn is_ammo_wheel_blocked(g: PingGateState) -> Option<&'static str> {
    if !g.pawn_present {
        return Some("no active pawn");
    }
    if g.spectating {
        return Some("spectator mode active");
    }
    if g.map_interactive_open {
        return Some("interactive map cursor open");
    }
    if g.chat_open {
        return Some("OpenARK chat input is open");
    }
    if g.phone_open {
        return Some("tame phone is open");
    }
    if g.ui_consuming_input {
        return Some("ARK UI is consuming input");
    }
    if g.show_mouse_cursor {
        return Some("mouse cursor is showing");
    }
    if g.opened_inventory {
        return Some("inventory is open");
    }
    if g.opened_hub_ui {
        return Some("hub UI is open");
    }
    if g.radial_selector {
        return Some("radial menu is open");
    }
    if g.placing_structure {
        return Some("placing a structure");
    }
    None
}

/// One action binding read from `UPlayerInput::ActionMappings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionBinding {
    pub action_name: String,
    pub key_name: String,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
}

/// Maps Windows virtual-key codes to UE4 `FKey` names used in `UPlayerInput::ActionMappings`.
pub fn vk_to_ue_key_name(vk: i32) -> Option<&'static str> {
    match vk {
        0x01 => Some("LeftMouseButton"),
        0x02 => Some("RightMouseButton"),
        0x04 => Some("MiddleMouseButton"),
        0x05 => Some("ThumbMouseButton"),
        0x06 => Some("ThumbMouseButton2"),
        0x25 => Some("Left"),
        0x26 => Some("Up"),
        0x27 => Some("Right"),
        0x28 => Some("Down"),
        0x30 => Some("Zero"),
        0x31 => Some("One"),
        0x32 => Some("Two"),
        0x33 => Some("Three"),
        0x34 => Some("Four"),
        0x35 => Some("Five"),
        0x36 => Some("Six"),
        0x37 => Some("Seven"),
        0x38 => Some("Eight"),
        0x39 => Some("Nine"),
        0x41 => Some("A"),
        0x42 => Some("B"),
        0x43 => Some("C"),
        0x44 => Some("D"),
        0x45 => Some("E"),
        0x46 => Some("F"),
        0x47 => Some("G"),
        0x48 => Some("H"),
        0x49 => Some("I"),
        0x4A => Some("J"),
        0x4B => Some("K"),
        0x4C => Some("L"),
        0x4D => Some("M"),
        0x4E => Some("N"),
        0x4F => Some("O"),
        0x50 => Some("P"),
        0x51 => Some("Q"),
        0x52 => Some("R"),
        0x53 => Some("S"),
        0x54 => Some("T"),
        0x55 => Some("U"),
        0x56 => Some("V"),
        0x57 => Some("W"),
        0x58 => Some("X"),
        0x59 => Some("Y"),
        0x5A => Some("Z"),
        0x70 => Some("F1"),
        0x71 => Some("F2"),
        0x72 => Some("F3"),
        0x73 => Some("F4"),
        0x74 => Some("F5"),
        0x75 => Some("F6"),
        0x76 => Some("F7"),
        0x77 => Some("F8"),
        0x78 => Some("F9"),
        0x79 => Some("F10"),
        0x7A => Some("F11"),
        0x7B => Some("F12"),
        _ => None,
    }
}

/// Maps a UE4 `FKey` name to a keyboard Windows virtual-key code (excludes mouse buttons).
pub fn ue_keyboard_key_name_to_vk(name: &str) -> Option<usize> {
    if name.len() == 1 {
        let b = name.as_bytes()[0].to_ascii_uppercase();
        if b.is_ascii_uppercase() {
            return Some(b as usize);
        }
    }
    match name {
        "Left" => Some(0x25),
        "Up" => Some(0x26),
        "Right" => Some(0x27),
        "Down" => Some(0x28),
        "Zero" => Some(0x30),
        "One" => Some(0x31),
        "Two" => Some(0x32),
        "Three" => Some(0x33),
        "Four" => Some(0x34),
        "Five" => Some(0x35),
        "Six" => Some(0x36),
        "Seven" => Some(0x37),
        "Eight" => Some(0x38),
        "Nine" => Some(0x39),
        _ => None,
    }
}

/// Pure check: does an unmodified game or mod binding in `UPlayerInput::ActionMappings` claim
/// `key_vk` right now?
///
/// Stock ARK's `Input.ini` binds `MiddleMouseButton` to three built-in actions:
/// - `FireAbilityC` / `ToggleRtsMode`: never block pings or the wheel — we poll without swallowing
///   middle mouse, so riding any dino (driver or passenger, ground/flying/swimming) pings cleanly
///   and if the mount has a middle-mouse move, that move still happens too.
/// - `SpectatorResetBaseSpeed`: active only while spectating.
/// Any OTHER unmodified binding on `key_vk` (player custom rebinds or mod bindings) still claims
/// the button.
pub fn key_claimed_by_game_binding(
    key_vk: i32,
    _riding: bool,
    spectating: bool,
    bindings: &[ActionBinding],
) -> Option<String> {
    let want_key = vk_to_ue_key_name(key_vk)?;
    for b in bindings {
        if b.shift || b.ctrl || b.alt || b.cmd {
            continue;
        }
        if !b.key_name.eq_ignore_ascii_case(want_key) {
            continue;
        }
        if b.action_name.eq_ignore_ascii_case("FireAbilityC")
            || b.action_name.eq_ignore_ascii_case("ToggleRtsMode")
        {
            continue;
        }
        if b.action_name.eq_ignore_ascii_case("SpectatorResetBaseSpeed") {
            if spectating {
                return Some(b.action_name.clone());
            }
            continue;
        }
        return Some(b.action_name.clone());
    }
    None
}

/// What a middle-mouse interaction resolves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiddleAction {
    /// Quick middle click (or hold wheel Ping slice): ping what you're looking at (dino with
    /// knockout panel or plain ground). Never creates a waypoint.
    Ping,
    /// Hold wheel Waypoint slice: open the shared waypoint naming box at the captured crosshair spot.
    Waypoint,
}

/// Resolves what the ping key asks for on this tick, whether the `wheel` opt is on or off.
///
/// - `wheel_on == true`: quick middle click (`wheel_quick_ping`) and the hold wheel's `Ping` slice
///   both emit `MiddleAction::Ping` (never `Waypoint`); the hold wheel's `Waypoint` slice emits
///   `MiddleAction::Waypoint`.
/// - `wheel_on == false`: a direct middle-click press (`direct_click`) emits `MiddleAction::Ping`
///   (never `Waypoint`); waypoints remain reachable via the full map (`M` -> right-click).
pub fn resolve_middle_action(
    enabled: bool,
    wheel_on: bool,
    direct_click: bool,
    wheel_quick_ping: bool,
    wheel_ping_slice: bool,
    wheel_waypoint_slice: bool,
) -> Option<MiddleAction> {
    if !enabled {
        return None;
    }
    if wheel_on {
        if wheel_ping_slice || wheel_quick_ping {
            Some(MiddleAction::Ping)
        } else if wheel_waypoint_slice {
            Some(MiddleAction::Waypoint)
        } else {
            None
        }
    } else if direct_click {
        Some(MiddleAction::Ping)
    } else {
        None
    }
}

/// Resolves which keyboard VK should open the hold-for-ammo wheel from `ActionMappings`.
/// Follows custom `Reload` bindings and steps off `R` if the player rebound `Reload` elsewhere.
pub fn resolve_reload_vk(bindings: &[ActionBinding]) -> usize {
    if bindings.is_empty() {
        return VK_R;
    }
    for b in bindings {
        if !b.shift && !b.ctrl && !b.alt && !b.cmd && b.action_name.eq_ignore_ascii_case("Reload") {
            if let Some(vk) = ue_keyboard_key_name_to_vk(&b.key_name) {
                return vk;
            }
        }
    }
    0
}
