//! Weapon clip sync: sends `ClientSetClipAmmo` whenever the server drops a client-predicted shot or reload.
use crate::players;
use crate::rpc::{self, RetryInstall, Wrapped};
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{WEAPON_SYNC_JSON, WEAPON_SYNC_JSONL, WEAPON_SYNC_SELFTEST, WEAPON_SYNC_SELFTEST_RES};
use ark_server_abi::offsets::{DESTROY_ACTOR, SPAWN_ACTOR};
use ark_server_abi::reflect;
use ark_server_abi::ue::FActorSpawnParameters;
use ark_server_abi::watch::Changed;
use ark_server_abi::world::{game_world, load_class};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

/// `bPendingReload` is bit 6 of the bitfield byte starting at `bDontActuallyConsumeItemAmmo`.
const PENDING_RELOAD_MASK: u8 = 1 << 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Fire,
    Reload,
}

struct Hook {
    class: &'static str,
    func: &'static str,
    kind: Kind,
    wrapper: extern "C" fn(usize, usize, usize),
    orig: &'static AtomicUsize,
}

static ORIG_FIRE_PROJ: AtomicUsize = AtomicUsize::new(0);
static ORIG_FIRE_PROJ_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_NOTIFY_SHOT: AtomicUsize = AtomicUsize::new(0);
static ORIG_NOTIFY_SHOT_ORIGIN: AtomicUsize = AtomicUsize::new(0);
static ORIG_START_RELOAD: AtomicUsize = AtomicUsize::new(0);

extern "C" fn w_fire_proj(o: usize, s: usize, r: usize) {
    wrapped(Kind::Fire, &ORIG_FIRE_PROJ, o, s, r)
}
extern "C" fn w_fire_proj_ex(o: usize, s: usize, r: usize) {
    wrapped(Kind::Fire, &ORIG_FIRE_PROJ_EX, o, s, r)
}
extern "C" fn w_notify_shot(o: usize, s: usize, r: usize) {
    wrapped(Kind::Fire, &ORIG_NOTIFY_SHOT, o, s, r)
}
extern "C" fn w_notify_shot_origin(o: usize, s: usize, r: usize) {
    wrapped(Kind::Fire, &ORIG_NOTIFY_SHOT_ORIGIN, o, s, r)
}
extern "C" fn w_start_reload(o: usize, s: usize, r: usize) {
    wrapped(Kind::Reload, &ORIG_START_RELOAD, o, s, r)
}

const HOOKS: &[Hook] = &[
    Hook { class: "ShooterWeapon_Projectile", func: "ServerFireProjectile", kind: Kind::Fire, wrapper: w_fire_proj, orig: &ORIG_FIRE_PROJ },
    Hook { class: "ShooterWeapon_Projectile", func: "ServerFireProjectileEx", kind: Kind::Fire, wrapper: w_fire_proj_ex, orig: &ORIG_FIRE_PROJ_EX },
    Hook { class: "ShooterWeapon_Instant", func: "ServerNotifyShot", kind: Kind::Fire, wrapper: w_notify_shot, orig: &ORIG_NOTIFY_SHOT },
    Hook { class: "ShooterWeapon_Instant", func: "ServerNotifyShotOrigin", kind: Kind::Fire, wrapper: w_notify_shot_origin, orig: &ORIG_NOTIFY_SHOT_ORIGIN },
    Hook { class: "ShooterWeapon", func: "ServerStartReload", kind: Kind::Reload, wrapper: w_start_reload, orig: &ORIG_START_RELOAD },
];

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Snap {
    pub clip: i32,
    pub last_fire_time: f64,
    pub state: u32,
    pub pending_reload: bool,
}

pub fn dropped(kind: Kind, before: Snap, after: Snap) -> bool {
    match kind {
        Kind::Fire => after.clip == before.clip && after.last_fire_time == before.last_fire_time,
        Kind::Reload => !after.pending_reload && after.state != 2 && after.clip == before.clip,
    }
}

#[derive(Default)]
struct Counts {
    fire_ok: u64,
    fire_dropped: u64,
    reload_ok: u64,
    reload_dropped: u64,
    corrections: u64,
    correction_failed: u64,
}

struct Log {
    dir: Option<PathBuf>,
    counts: Counts,
}

static LOG: Mutex<Log> = Mutex::new(Log {
    dir: None,
    counts: Counts { fire_ok: 0, fire_dropped: 0, reload_ok: 0, reload_dropped: 0, corrections: 0, correction_failed: 0 },
});

#[derive(Clone, Copy, Debug)]
struct Layout {
    clip: usize,
    state: usize,
    last_fire_time: usize,
    flags: usize,
    per_clip: usize,
}

fn layout(weapon: usize) -> Option<Layout> {
    let ammo = reflect::offset(weapon, "CurrentAmmo")?;
    let clip = reflect::offset(weapon, "CurrentAmmoInClip")?;
    let (flags, first_bit) = reflect::bool_spec(weapon, "bDontActuallyConsumeItemAmmo")?;
    let config = reflect::offset(weapon, "WeaponConfig")?;
    // `CurrentState` and `LastFireTime` sit at fixed offsets before `CurrentAmmo` on Linux.
    (clip == ammo + 4 && first_bit == 1 && ammo >= 0x10).then_some(Layout {
        clip,
        state: ammo - 0x10,
        last_fire_time: ammo - 0x8,
        flags,
        per_clip: config + 8,
    })
}

fn snap(weapon: usize, l: Layout) -> Snap {
    let at = |off: usize| weapon + off;
    Snap {
        clip: unsafe { *(at(l.clip) as *const i32) },
        last_fire_time: unsafe { *(at(l.last_fire_time) as *const f64) },
        state: unsafe { *(at(l.state) as *const u32) },
        pending_reload: unsafe { *(at(l.flags) as *const u8) } & PENDING_RELOAD_MASK != 0,
    }
}

fn wrapped(kind: Kind, orig: &AtomicUsize, this: usize, stack: usize, result: usize) {
    let l = if this != 0 && reflect::get_bool(this, "bClientTriggersHandleFiring") == Some(true) { layout(this) } else { None };
    let Some(l) = l else {
        rpc::call_orig(orig, this, stack, result);
        return;
    };
    let before = snap(this, l);
    rpc::call_orig(orig, this, stack, result);
    let after = snap(this, l);
    let drop = dropped(kind, before, after);
    let mut corrected = None;
    if drop {
        corrected = Some(players::call_on(this, &format!("ClientSetClipAmmo {} false", after.clip)));
    }
    record(this, l, kind, drop, corrected, before, after);
}

fn record(weapon: usize, l: Layout, kind: Kind, drop: bool, corrected: Option<bool>, before: Snap, after: Snap) {
    let mut g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let c = &mut g.counts;
    match (kind, drop) {
        (Kind::Fire, false) => c.fire_ok += 1,
        (Kind::Fire, true) => c.fire_dropped += 1,
        (Kind::Reload, false) => c.reload_ok += 1,
        (Kind::Reload, true) => c.reload_dropped += 1,
    }
    match corrected {
        Some(true) => c.corrections += 1,
        Some(false) => c.correction_failed += 1,
        None => {}
    }
    let summary = format!(
        "{{\"fire_ok\":{},\"fire_dropped\":{},\"reload_ok\":{},\"reload_dropped\":{},\"corrections\":{},\"correction_failed\":{}}}\n",
        c.fire_ok, c.fire_dropped, c.reload_ok, c.reload_dropped, c.corrections, c.correction_failed
    );
    let Some(dir) = g.dir.clone() else { return };
    atomic_write_logged("livemods", &dir.join(WEAPON_SYNC_JSON), &summary);
    if drop {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let current_ammo = reflect::get::<i32>(weapon, "CurrentAmmo").unwrap_or(-1);
        let per_clip = unsafe { *((weapon + l.per_clip) as *const i32) };
        let line = format!(
            "{{\"t\":{unix:.3},\"kind\":\"{}\",\"weapon\":\"{}\",\"clip\":{},\"per_clip\":{per_clip},\"ammo\":{current_ammo},\"state\":{},\"pending_reload\":{},\"corrected\":{}}}\n",
            if kind == Kind::Fire { "fire" } else { "reload" },
            reflect::class_name(weapon),
            after.clip,
            before.state,
            before.pending_reload,
            corrected == Some(true),
        );
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(WEAPON_SYNC_JSONL)) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WeaponSyncTelemetry {
    pub fire_dropped: u64,
    pub reload_dropped: u64,
    pub corrections: u64,
}

/// O(1) snapshot of weapon clip sync counters for live server telemetry.
pub fn telemetry_snapshot() -> WeaponSyncTelemetry {
    let g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    WeaponSyncTelemetry {
        fire_dropped: g.counts.fire_dropped,
        reload_dropped: g.counts.reload_dropped,
        corrections: g.counts.corrections,
    }
}

static INSTALL: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());

pub fn tick(dir: &Path, ch: &Changed) {
    let mut inst = INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    let just_installed = inst.try_step(|| {
        LOG.lock().unwrap_or_else(|e| e.into_inner()).dir = Some(dir.to_path_buf());
        let mut hooked = Vec::new();
        for h in HOOKS {
            match rpc::wrap(h.class, h.func, &format!("WEAPONSYNC_{}", h.func), h.wrapper, h.orig) {
                Wrapped::NoClass => {
                    eprintln!("livemods: weapon sync: class {} not found yet", h.class);
                    return false;
                }
                Wrapped::Failed(why) => eprintln!("livemods: weapon sync: {why}; not hooking"),
                Wrapped::Ok => hooked.push(format!("{}({:?})", h.func, h.kind)),
            }
        }
        eprintln!("livemods: weapon sync on: {}", hooked.join(", "));
        true
    });
    let ready = inst.done;
    drop(inst);
    if (just_installed || ch.has(WEAPON_SYNC_SELFTEST)) && ready {
        self_test(dir);
    }
}

fn counts_line() -> String {
    let g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let c = &g.counts;
    format!(
        "fire_ok={} fire_dropped={} reload_ok={} reload_dropped={} corrections={} correction_failed={}",
        c.fire_ok, c.fire_dropped, c.reload_ok, c.reload_dropped, c.corrections, c.correction_failed
    )
}

fn self_test(dir: &Path) {
    let req = dir.join(WEAPON_SYNC_SELFTEST);
    if !req.exists() {
        return;
    }
    let _ = std::fs::remove_file(&req);
    let res = dir.join(WEAPON_SYNC_SELFTEST_RES);
    let _ = std::fs::write(&res, "");
    let step = |line: String| {
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&res) {
            let _ = writeln!(f, "{line}");
            let _ = f.sync_all();
        }
    };
    step(format!("before: {}", counts_line()));
    let world = game_world();
    step(format!("loading class (world {world:#x})"));
    let cls = load_class("/Game/PrimalEarth/CoreBlueprints/Weapons/WeapCrossbow.WeapCrossbow_C").unwrap_or(0);
    if world == 0 || cls == 0 {
        step(format!("no world ({world:#x}) or class ({cls:#x})"));
    } else {
        let loc = [0f32, 0.0, 25000.0];
        let rot = [0f32; 3];
        let params = FActorSpawnParameters::no_fail(0x40);
        let spawn: extern "C" fn(usize, usize, *const [f32; 3], *const [f32; 3], *const FActorSpawnParameters) -> usize =
            unsafe { std::mem::transmute(SPAWN_ACTOR) };
        step(format!("spawning {cls:#x}"));
        let w = spawn(world, cls, &loc, &rot, &params);
        if w == 0 {
            step("spawn failed".into());
        } else {
            let l = layout(w);
            step(format!("spawned {} layout={l:?} client_triggers={:?}", reflect::class_name(w), reflect::get_bool(w, "bClientTriggersHandleFiring")));
            if let Some(l) = l {
                step(format!("snap {:?}", snap(w, l)));
            }
            step("calling ServerStartReload".into());
            step(format!("ServerStartReload called={}", players::call_on(w, "ServerStartReload")));
            step(format!("after reload: {}", counts_line()));
            let destroy: extern "C" fn(usize, usize, bool, bool) -> bool = unsafe { std::mem::transmute(DESTROY_ACTOR) };
            step(format!("destroyed={}", destroy(world, w, true, false)));
        }
    }
    step("done".into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(clip: i32, t: f64, state: u32, pending: bool) -> Snap {
        Snap { clip, last_fire_time: t, state, pending_reload: pending }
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
}
