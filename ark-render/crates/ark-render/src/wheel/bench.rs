//! The bench script's `wheel-open` / `wheel-close`: the ping key (middle mouse) or R held down by
//! the script and let go, through the same hold timers and key routing a player's press goes
//! through (`poll_middle`, `route_message`). A headless client has no window focus, so a held
//! bench key stands in for it, as an agent-pipe wheel does. Game thread.

use core::ffi::c_void;
use std::sync::atomic::{AtomicU8, Ordering::{AcqRel, Acquire}};

use super::input::{InputRouter, WM_KEYDOWN, WM_KEYUP};
use super::{Kind, OPEN_FADE_MS, RESOLVED, enabled, game, kind_name, with_state};
use crate::opt_registry::{ids, is_enabled, set_enabled_live};

pub const MIDDLE: u8 = 1;
pub const RELOAD: u8 = 2;
const VK_R: usize = super::input::VK_R;

static HELD: AtomicU8 = AtomicU8::new(0);

/// The bench keys held right now (`MIDDLE`, `RELOAD`).
pub fn held() -> u8 {
    HELD.load(Acquire)
}

/// What a bench step holds: the ping key opens the command wheel (or the aimed tame's), R the ammo wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Middle,
    Reload,
}

/// Resolves the wheel's game calls and turns its opt on: a bench run skips both at load
/// (`wheel::install`), and the opt is off until a player turns it on.
pub fn prepare() -> Result<(), String> {
    if crate::host::is_deactivated() {
        return Err("the payload is deactivated".into());
    }
    if !RESOLVED.load(Acquire) {
        if !game::resolve() {
            return Err("the wheel's game calls did not resolve in this ShooterGame.pdb".into());
        }
        RESOLVED.store(true, std::sync::atomic::Ordering::Release);
        crate::log("wheel: game calls resolved for a bench script");
    }
    if !is_enabled(ids::WHEEL) {
        if !set_enabled_live(ids::WHEEL, true) || !is_enabled(ids::WHEEL) {
            return Err("the wheel opt could not be turned on".into());
        }
        crate::log("wheel: opt on for a bench script");
    }
    Ok(())
}

/// Holds `key` down (again every tick is fine: a held key repeats nothing).
pub fn press(key: Key) {
    match key {
        Key::Middle => {
            HELD.fetch_or(MIDDLE, AcqRel);
        }
        Key::Reload => {
            HELD.fetch_or(RELOAD, AcqRel);
            // R's press arrives as a window message; the router holds it back while the ammo wheel can open.
            let on = enabled();
            with_state(|st| st.route_message(WM_KEYDOWN, VK_R, 0, on, true, false, |_| None));
        }
    }
}

/// Lets go of every held bench key. `cancel` (the step failed): the release is no click and no
/// tap, so no quick waypoint lands and no reload is pressed.
pub fn release(cancel: bool) {
    let was = HELD.swap(0, AcqRel);
    let on = enabled();
    with_state(|st| {
        if cancel {
            st.cancel("bench step failed");
            st.middle.cancel();
            st.reload.cancel();
            st.router = InputRouter::default();
        } else if was & RELOAD != 0 {
            // A tap would hand ARK the R press here; the script pressed no real key, so there is none to give.
            let _ = st.route_message(WM_KEYUP, VK_R, 0, on, true, false, |_| None);
        }
    });
}

/// The open wheel's kind (`command`, `ammo`, `tame`) once it has faded fully in.
pub fn open_wheel() -> Option<&'static str> {
    with_state(|st| st.open.filter(|w| st.now_ms().saturating_sub(w.opened_ms) as f32 >= OPEN_FADE_MS).map(|w| kind_name(w.kind))).flatten()
}

/// The ammo wheel's slot for the type in the gun (`EQUIPPED`), if one is.
pub fn equipped_ammo() -> Option<String> {
    with_state(|st| st.ammo.iter().find(|a| a.equipped).map(|a| a.name.clone())).flatten()
}

pub fn is_open() -> bool {
    with_state(|st| st.open.is_some()).unwrap_or(false)
}

/// Which wheel `key` opens when it does.
pub fn opens(key: Key, kind: &str) -> bool {
    match key {
        Key::Middle => kind == kind_name(Kind::Orders) || kind == kind_name(Kind::Tame),
        Key::Reload => kind == kind_name(Kind::Ammo),
    }
}

/// The open wheel's slices, as the agent pipe lists them (`EQUIPPED` marks the ammo in the gun).
pub fn describe() -> String {
    with_state(|st| super::agent::describe(st)).unwrap_or_default()
}

/// Why holding `key` opened nothing, in plain words.
pub fn why_not(pc: *mut c_void, key: Key) -> String {
    if !enabled() {
        return "the wheel opt is off or its game calls did not resolve".into();
    }
    if let Some(why) = crate::pings::wheel_blocked(pc) {
        return format!("the wheel is blocked: {why}");
    }
    match key {
        Key::Middle if !crate::map::settings::snapshot().ping.enabled => "pings are off in the map settings (the ping key opens the wheel)".into(),
        Key::Middle => "the ping key was held past the hold time but no wheel opened".into(),
        Key::Reload => match game::scan_ammo(pc) {
            None => "no weapon with ammo in hand (equip one first)".into(),
            Some(scan) if super::ammo::build_options(&scan.stacks, &scan.loaded).is_empty() => {
                format!("the {} in hand has no second ammo type in the inventory (the ammo wheel needs two)", game::item_name(scan.weapon_item))
            }
            Some(_) => "R was held past the hold time but the ammo wheel did not open".into(),
        },
    }
}
