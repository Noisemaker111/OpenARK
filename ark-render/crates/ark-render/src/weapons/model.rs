//! The pure half of reload sync: ARK's own clip math, matching a predicted reload with the
//! server's answer, and the timeline of each reload as the player lives it.
//!
//! ARK's reload, read from `ShooterGame.pdb` (`AShooterWeapon::StartReload`, `ReloadWeapon`,
//! `ClientSetClipAmmo_Implementation`, `GetLifetimeReplicatedProps`):
//! - The player's game plays the reload and, `max(0.01, d - 0.1)` s later, runs its own
//!   `ReloadWeapon`, which only clears `bPendingReload` off the server.
//! - The server starts the same reload when `ServerStartReload` arrives and fills the clip in its
//!   own `ReloadWeapon`, then tells the owner with `ClientSetClipAmmo(clip, false)`. For weapons
//!   with `bClientTriggersHandleFiring` (crossbow, longneck, ...) that RPC is the only way the clip
//!   reaches the owner: `CurrentAmmoInClip` replicates `COND_InitialOnly` for them.
//! So the player's crossbow finished its reload a full round trip before it held a bolt: idle,
//! empty, and every click in that window (`HandleFiring` -> `StartReload`) was swallowed by
//! `bClientAlreadyReloaded`. `reloaded_clip` lets the player's game fill the clip itself at the
//! moment its reload ends, the way the server will; `Pending` matches the server's answer.

/// `FWeaponData` and weapon flags `ReloadWeapon` reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub per_clip: i32,
    pub dont_take_ammo: bool,
    pub full_from_single: bool,
    pub allow_full_clip: bool,
}

/// The clip `AShooterWeapon::ReloadWeapon` leaves on the server (its authority branch, without
/// the mission override), or `None` when it would not grow.
pub fn reloaded_clip(c: Config, clip: i32, ammo: i32) -> Option<i32> {
    let new = if c.dont_take_ammo {
        c.per_clip
    } else if c.full_from_single {
        if ammo > 0 && (c.allow_full_clip || clip < c.per_clip) { c.per_clip } else { clip }
    } else {
        clip + (c.per_clip - clip).min(ammo)
    };
    (new > clip).then_some(new)
}

/// A reload this game filled before the server said so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending {
    pub weapon: usize,
    pub clip: i32,
    pub at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The server filled the clip the same way: keep this game's clip (shots since count).
    Agrees,
    /// The server says otherwise (it refused the reload, or had less ammo): its clip wins.
    Overrules,
}

/// The next `ClientSetClipAmmo` for `weapon` answers the pending reload. Server-to-owner RPCs on
/// one actor arrive in order and the stock server sends none on a normal shot, so the first
/// clip it sends after the reload is the reload's own (or a refusal sent before it).
pub fn answer(p: &Pending, weapon: usize, server_clip: i32) -> Option<Answer> {
    (p.weapon == weapon).then(|| if server_clip == p.clip { Answer::Agrees } else { Answer::Overrules })
}

/// The held weapon, once per frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub weapon: usize,
    pub clip: i32,
    /// `EWeaponState`: 0 idle, 1 firing, 2 reloading, 3 equipping, 4 unequipping.
    pub state: u32,
    pub pending: bool,
    /// `bClientAlreadyReloaded`: reload presses are ignored while it is set.
    pub blocked: bool,
    pub wants_fire: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Loaded and ready to fire.
    Ready,
    /// The weapon was put away or changed before it was ready.
    Swapped,
    /// Never became ready within `GIVE_UP_MS`.
    Stuck,
}

/// One reload as the player lived it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub weapon: usize,
    pub outcome: Outcome,
    /// From the reload starting to its animation ending (this game's `ReloadWeapon`).
    pub anim_ms: u64,
    /// From the animation ending to holding ammo: the "reloaded but won't fire" time.
    pub dead_ms: u64,
    /// Fire presses in that window (each one lost).
    pub fire_lost: u32,
    /// Reloads started again before the first one gave ammo (a double reload).
    pub restarts: u32,
    pub predicted: bool,
    pub refused: bool,
}

pub const GIVE_UP_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug)]
struct Episode {
    weapon: usize,
    start_ms: u64,
    anim_end_ms: Option<u64>,
    fire_lost: u32,
    restarts: u32,
    predicted: bool,
    refused: bool,
}

#[derive(Default)]
pub struct Tracker {
    last: Option<Sample>,
    ep: Option<Episode>,
}

impl Tracker {
    pub const fn new() -> Self {
        Self { last: None, ep: None }
    }

    pub fn mark_predicted(&mut self) {
        if let Some(e) = self.ep.as_mut() {
            e.predicted = true;
        }
    }

    pub fn mark_refused(&mut self) {
        if let Some(e) = self.ep.as_mut() {
            e.refused = true;
        }
    }

    fn close(&mut self, now: u64, outcome: Outcome) -> Option<Report> {
        let e = self.ep.take()?;
        let anim_end = e.anim_end_ms.unwrap_or(now);
        Some(Report {
            weapon: e.weapon,
            outcome,
            anim_ms: anim_end.saturating_sub(e.start_ms),
            dead_ms: now.saturating_sub(anim_end),
            fire_lost: e.fire_lost,
            restarts: e.restarts,
            predicted: e.predicted,
            refused: e.refused,
        })
    }

    /// Advances one frame; returns a reload that just ended.
    pub fn step(&mut self, now: u64, s: Option<Sample>) -> Option<Report> {
        let last = self.last;
        self.last = s;
        let Some(s) = s else { return self.close(now, Outcome::Swapped) };
        let prev = last.filter(|l| l.weapon == s.weapon);
        if self.ep.is_some_and(|e| e.weapon != s.weapon) {
            return self.close(now, Outcome::Swapped);
        }
        let started = s.pending && !prev.is_some_and(|p| p.pending);
        let Some(e) = self.ep.as_mut() else {
            if started {
                self.ep = Some(Episode { weapon: s.weapon, start_ms: now, anim_end_ms: None, fire_lost: 0, restarts: 0, predicted: false, refused: false });
            }
            return None;
        };
        if started && e.anim_end_ms.is_some() {
            e.restarts += 1;
            e.anim_end_ms = None;
        }
        if !s.pending && e.anim_end_ms.is_none() && s.state != 2 {
            e.anim_end_ms = Some(now);
        }
        if e.anim_end_ms.is_some() {
            if s.clip > 0 && !s.pending && s.state != 2 {
                return self.close(now, Outcome::Ready);
            }
            if s.wants_fire && !prev.is_some_and(|p| p.wants_fire) {
                e.fire_lost += 1;
            }
        }
        if now.saturating_sub(e.start_ms) > GIVE_UP_MS {
            return self.close(now, Outcome::Stuck);
        }
        None
    }
}

/// Running totals for the session summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub reloads: u32,
    /// Reloads that left the weapon empty and idle for 50 ms or more.
    pub dead: u32,
    pub dead_ms_sum: u64,
    pub dead_ms_max: u64,
    pub fire_lost: u32,
    pub restarts: u32,
    pub stuck: u32,
    pub swapped: u32,
    pub predicted: u32,
    pub refused: u32,
}

pub const DEAD_MS: u64 = 50;

impl Totals {
    pub const ZERO: Self = Self { reloads: 0, dead: 0, dead_ms_sum: 0, dead_ms_max: 0, fire_lost: 0, restarts: 0, stuck: 0, swapped: 0, predicted: 0, refused: 0 };

    pub fn add(&mut self, r: &Report) {
        self.reloads += 1;
        match r.outcome {
            Outcome::Ready => {
                self.dead_ms_sum += r.dead_ms;
                self.dead_ms_max = self.dead_ms_max.max(r.dead_ms);
                if r.dead_ms >= DEAD_MS {
                    self.dead += 1;
                }
            }
            Outcome::Swapped => self.swapped += 1,
            Outcome::Stuck => self.stuck += 1,
        }
        self.fire_lost += r.fire_lost;
        self.restarts += r.restarts;
        self.predicted += u32::from(r.predicted);
        self.refused += u32::from(r.refused);
    }
}

#[cfg(test)]
mod tests;
