//! Reloads and shots that never desync: the server half (the client half is
//! crates/ark-render/src/weapons).
//!
//! Crossbow, longneck and every `bClientTriggersHandleFiring` weapon fire and reload on the
//! player's machine first; the server repeats each step when its RPC arrives
//! (`ServerFireProjectile(Ex)`, `ServerNotifyShot(Origin)`, `ServerStartReload`). Stock ARK drops
//! any it cannot do at that instant without telling the player, and the two copies of the weapon
//! part ways: a shot that never left, a reload that never happened, an empty weapon that will not
//! reload. Here each step the server's rules refuse is held and run again every frame (`hold.rs`)
//! until they allow it; only one refused for good gets the server's real clip sent back
//! (`ClientSetClipAmmo`) and, for a reload, `reload_refused` so the player's game stops it.
//! Players running our client are told `weapons v1`: with shots held, their game can fill its clip
//! the moment its own reload ends instead of a round trip later.
pub mod ammo_switch;
pub mod hold;
#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
pub use live::{WeaponSyncTelemetry, frame, telemetry_snapshot, tick};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Fire,
    Reload,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Snap {
    pub clip: i32,
    pub ammo: i32,
    pub last_fire_time: f64,
    pub state: u32,
    pub pending_reload: bool,
}

/// The server did not do the step: no shot left (clip and `LastFireTime` unchanged), or no
/// reload started (not pending, not `Reloading`, clip unchanged).
pub fn dropped(kind: Kind, before: Snap, after: Snap) -> bool {
    match kind {
        Kind::Fire => after.clip == before.clip && after.last_fire_time == before.last_fire_time,
        Kind::Reload => !after.pending_reload && after.state != 2 && after.clip == before.clip,
    }
}

/// Why a reload was refused for good, for the player's log and ours.
pub fn refusal(s: Snap, per_clip: i32) -> &'static str {
    match s.state {
        2 => "already_reloading",
        3 => "equipping",
        4 => "unequipping",
        _ if s.clip >= per_clip => "clip_full",
        _ if s.ammo <= 0 => "no_ammo",
        _ => "refused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(clip: i32, t: f64, state: u32, pending: bool) -> Snap {
        Snap { clip, ammo: 10, last_fire_time: t, state, pending_reload: pending }
    }

    #[test]
    fn shot_the_server_took_is_not_dropped() {
        assert!(!dropped(Kind::Fire, s(1, 10.0, 0, false), s(0, 12.0, 0, false)));
        assert!(!dropped(Kind::Fire, s(1, 10.0, 0, false), s(1, 12.0, 0, false)));
    }

    #[test]
    fn shot_that_changed_nothing_is_dropped() {
        assert!(dropped(Kind::Fire, s(1, 10.0, 2, false), s(1, 10.0, 2, false)));
    }

    #[test]
    fn reload_outcomes() {
        assert!(!dropped(Kind::Reload, s(0, 0.0, 0, false), s(0, 0.0, 2, true)));
        assert!(dropped(Kind::Reload, s(1, 0.0, 0, false), s(1, 0.0, 0, false)));
        assert!(!dropped(Kind::Reload, s(0, 0.0, 0, false), s(1, 0.0, 0, false)));
    }

    #[test]
    fn refusal_names_the_server_state() {
        assert_eq!(refusal(s(1, 0.0, 0, false), 1), "clip_full");
        assert_eq!(refusal(Snap { ammo: 0, ..s(0, 0.0, 0, false) }, 1), "no_ammo");
        assert_eq!(refusal(s(0, 0.0, 4, false), 1), "unequipping");
        assert_eq!(refusal(s(0, 0.0, 2, true), 1), "already_reloading");
    }
}
