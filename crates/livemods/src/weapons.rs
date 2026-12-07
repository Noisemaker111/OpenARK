//! Weapon clip sync: the server tells a player's game its real clip whenever it drops one
//! of that player's shots or reloads, so a crossbow or longneck can't get stuck empty.
//!
//! Weapons with `bClientTriggersHandleFiring` (crossbow, longneck, bows' arrows) fire and
//! reload on the player's machine first, then ask the server. The server drops a shot it
//! won't allow (`ServerFireProjectile*` / `ServerNotifyShot*`: blocked muzzle, `CanFire`
//! false, empty clip) and a reload it won't allow (`ServerStartReload`: clip already full,
//! wrong state) without telling the player. The player's game has then spent the arrow
//! (clip 0) while the server still holds it (clip 1); its reload is refused as "already
//! full", and `bClientAlreadyReloaded` blocks every retry until a 2x-reload-time timer:
//! "can't shoot, can't reload" for seconds, or until the weapon is put away. Read from
//! ShooterGame.pdb: `AShooterWeapon::StartReload`, `CanReload`, `Tick`,
//! `AShooterWeapon_Projectile::ServerFireProjectile_Implementation`, `ClientSetClipAmmo_Implementation`.
//!
//! The fix wraps those RPCs' native exec thunks (`UFunction::Func`) and, when one changed
//! nothing on the server, sends the existing `ClientSetClipAmmo(clip, false)` RPC with the
//! server's clip. Every outcome is counted in `<map>/weapon-sync.json`; each drop is a line
//! in `weapon-sync.jsonl`.
use crate::{players, reflect};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const STATIC_FIND_OBJECT: usize = 0x1d4b6f0;
const STATIC_LOAD_CLASS: usize = 0x1d4e950;
const SPAWN_ACTOR: usize = 0x26f4d40;
const DESTROY_ACTOR: usize = 0x26f5310;
const GENGINE: usize = 0x59958f8;
const OBJ_CLASS: usize = 0x10;
const OBJ_NAME: usize = 0x18;
const STRUCT_SUPER: usize = 0x30;
const STRUCT_CHILDREN: usize = 0x38;
const FIELD_NEXT: usize = 0x28;
/// `UFunction::Func`: a GCC pointer-to-member (address, this-adjust).
const FUNCTION_FUNC: usize = 0xa8;
/// The Linux server is not position independent; its code sits below this.
const EXE_END: usize = 0x0600_0000;

/// `bPendingReload` is bit 6 of the bitfield byte that starts with the reflected
/// `bDontActuallyConsumeItemAmmo` (bit 0).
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

/// What the server held before and after one RPC.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Snap {
    pub clip: i32,
    pub last_fire_time: f64,
    pub state: u32,
    pub pending_reload: bool,
}

/// True when the RPC changed nothing the player's game predicted: the server dropped it.
pub fn dropped(kind: Kind, before: Snap, after: Snap) -> bool {
    match kind {
        Kind::Fire => after.clip == before.clip && after.last_fire_time == before.last_fire_time,
        // Reloading (2) or a pending reload means the server took it; an instant reload
        // (bIgnoreReloadState) shows as a changed clip.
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

static LOG: Mutex<Log> = Mutex::new(Log { dir: None, counts: Counts { fire_ok: 0, fire_dropped: 0, reload_ok: 0, reload_dropped: 0, corrections: 0, correction_failed: 0 } });

/// Where one weapon class keeps the fields a snapshot reads.
///
/// The Linux build's layout differs from ShooterGameServer.pdb (AShooterWeapon fields sit
/// 0x18-0x20 lower), so nothing here is a PDB offset. Reflected fields come from the
/// engine; the three it doesn't reflect sit at fixed distances from reflected neighbours,
/// the same in the PDB and in the Linux code (`CanFire`, `CanReload`, `HandleFiring`):
/// `CurrentState` and `LastFireTime` at `CurrentAmmo` - 0x10 / - 0x8, `bPendingReload`
/// in `bDontActuallyConsumeItemAmmo`'s byte.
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
    (clip == ammo + 4 && first_bit == 1 && ammo >= 0x10).then_some(Layout { clip, state: ammo - 0x10, last_fire_time: ammo - 0x8, flags, per_clip: config + 8 })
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
    let f: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(orig.load(Ordering::Relaxed)) };
    let l = if this != 0 && reflect::get_bool(this, "bClientTriggersHandleFiring") == Some(true) { layout(this) } else { None };
    let Some(l) = l else {
        f(this, stack, result);
        return;
    };
    let before = snap(this, l);
    f(this, stack, result);
    let after = snap(this, l);
    let drop = dropped(kind, before, after);
    let mut corrected = None;
    if drop {
        corrected = Some(players::call_on(this, &format!("ClientSetClipAmmo {} false", after.clip)));
    }
    record(this, l, kind, drop, corrected, before, after);
}

fn record(weapon: usize, l: Layout, kind: Kind, drop: bool, corrected: Option<bool>, before: Snap, after: Snap) {
    let Ok(mut g) = LOG.lock() else { return };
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
    let _ = std::fs::write(dir.join("weapon-sync.json"), summary);
    if drop {
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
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
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("weapon-sync.jsonl")) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

fn to_wide(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).chain([0]).collect()
}

fn root_uobject_class() -> usize {
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let mut cur = unsafe { *((engine + OBJ_CLASS) as *const usize) };
    for _ in 0..32 {
        let up = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        if up == 0 {
            return cur;
        }
        cur = up;
    }
    cur
}

fn find_class(name: &str) -> usize {
    let base = root_uobject_class();
    if base == 0 {
        return 0;
    }
    let find: extern "C" fn(usize, usize, *const u32, bool) -> usize = unsafe { std::mem::transmute(STATIC_FIND_OBJECT) };
    let path = to_wide(&format!("/Script/ShooterGame.{name}"));
    find(base, 0, path.as_ptr(), false)
}

fn find_function(class: usize, name: &str) -> usize {
    let mut f = unsafe { *((class + STRUCT_CHILDREN) as *const usize) };
    for _ in 0..4096 {
        if f == 0 {
            return 0;
        }
        if reflect::name(unsafe { *((f + OBJ_NAME) as *const i32) }).as_deref() == Some(name) && reflect::class_name(f) == "Function" {
            return f;
        }
        f = unsafe { *((f + FIELD_NEXT) as *const usize) };
    }
    0
}

/// The native exec thunk a hook wraps. Each hot-reloaded copy of this library hooks again,
/// so the first copy records the engine's own thunk in the process environment and later
/// copies chain to it instead of to an older copy's wrapper.
fn native_orig(hook: &Hook, current: usize) -> Option<usize> {
    let key = format!("LIVEMODS_WEAPONSYNC_{}", hook.func);
    if let Ok(v) = std::env::var(&key) {
        return usize::from_str_radix(v.trim_start_matches("0x"), 16).ok();
    }
    if current == 0 || current >= EXE_END || current & 1 != 0 {
        return None;
    }
    // SAFETY: game thread, before the first hook is written; nothing else sets this key.
    unsafe { std::env::set_var(&key, format!("{current:#x}")) };
    Some(current)
}

/// Ticks seen while not installed; a missing class is retried every 1024 ticks, 8 times.
static INSTALL_TRIES: Mutex<(bool, u32)> = Mutex::new((false, 0));

/// Called every game-mode tick on the game thread; installs once.
pub fn tick(dir: &Path) {
    install(dir);
    if INSTALL_TRIES.lock().is_ok_and(|g| g.0) {
        self_test(dir);
    }
}

fn install(dir: &Path) {
    let Ok(mut st) = INSTALL_TRIES.lock() else { return };
    let (done, n) = &mut *st;
    if *done || *n >= 8 * 1024 {
        return;
    }
    *n += 1;
    if *n % 1024 != 1 {
        return;
    }
    if let Ok(mut g) = LOG.lock() {
        g.dir = Some(dir.to_path_buf());
    }
    let mut hooked = Vec::new();
    for h in HOOKS {
        let class = find_class(h.class);
        if class == 0 {
            eprintln!("livemods: weapon sync: class {} not found yet", h.class);
            return;
        }
        let func = find_function(class, h.func);
        if func == 0 {
            eprintln!("livemods: weapon sync: {}::{} not found; not hooking", h.class, h.func);
            continue;
        }
        let slot = (func + FUNCTION_FUNC) as *mut usize;
        let adj = unsafe { *((func + FUNCTION_FUNC + 8) as *const usize) };
        let current = unsafe { *slot };
        let Some(orig) = native_orig(h, current).filter(|_| adj == 0) else {
            eprintln!("livemods: weapon sync: {}::{} exec {current:#x}/{adj:#x} unexpected; not hooking", h.class, h.func);
            continue;
        };
        h.orig.store(orig, Ordering::Relaxed);
        unsafe { *slot = h.wrapper as usize };
        hooked.push(format!("{}({:?})", h.func, h.kind));
    }
    eprintln!("livemods: weapon sync on: {}", hooked.join(", "));
    *done = true;
}

#[repr(C)]
struct SpawnParams {
    name: [i32; 2],
    template: usize,
    owner: usize,
    instigator: usize,
    override_level: usize,
    flags: u32,
    extra_spawn_data: i32,
    object_flags: u32,
    _pad34: u32,
    attach_comp: usize,
    attach_bone: [i32; 2],
}

fn counts_line() -> String {
    let Ok(g) = LOG.lock() else { return String::new() };
    let c = &g.counts;
    format!("fire_ok={} fire_dropped={} reload_ok={} reload_dropped={} corrections={} correction_failed={}", c.fire_ok, c.fire_dropped, c.reload_ok, c.reload_dropped, c.corrections, c.correction_failed)
}

/// Proof on a testmap without a player: `<map>/weapon-sync.selftest` spawns a crossbow,
/// sends it a reload and a shot the server must refuse (no owner, no ammo), and writes what
/// the hooks counted to `weapon-sync.selftest.res`.
fn self_test(dir: &Path) {
    let req = dir.join("weapon-sync.selftest");
    if !req.exists() {
        return;
    }
    let _ = std::fs::remove_file(&req);
    // Each step reaches the disk before the next runs, so a crash names its step.
    let res = dir.join("weapon-sync.selftest.res");
    let _ = std::fs::write(&res, "");
    let step = |line: String| {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&res) {
            let _ = writeln!(f, "{line}");
            let _ = f.sync_all();
        }
    };
    step(format!("before: {}", counts_line()));
    let world = reflect::game_world();
    let base = root_uobject_class();
    let load: extern "C" fn(usize, usize, *const u32, *const u32, u32, usize) -> usize = unsafe { std::mem::transmute(STATIC_LOAD_CLASS) };
    let path = to_wide("/Game/PrimalEarth/CoreBlueprints/Weapons/WeapCrossbow.WeapCrossbow_C");
    step(format!("loading class (world {world:#x})"));
    let cls = if base != 0 { load(base, 0, path.as_ptr(), std::ptr::null(), 0, 0) } else { 0 };
    if world == 0 || cls == 0 {
        step(format!("no world ({world:#x}) or class ({cls:#x})"));
    } else {
        let loc = [0f32, 0.0, 25000.0];
        let rot = [0f32; 3];
        let params = SpawnParams { name: [0, 0], template: 0, owner: 0, instigator: 0, override_level: 0, flags: 0x05, extra_spawn_data: 0, object_flags: 0x40, _pad34: 0, attach_comp: 0, attach_bone: [0, 0] };
        let spawn: extern "C" fn(usize, usize, *const [f32; 3], *const [f32; 3], *const SpawnParams) -> usize = unsafe { std::mem::transmute(SPAWN_ACTOR) };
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
            // No pawn owns this crossbow, so the server refuses the reload: the wrapper must
            // count a dropped reload and send the correction. (Firing an unowned weapon
            // crashes inside the engine, so the self-test doesn't.)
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
        // infinite-ammo weapons fire without spending: the fire time still moves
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
        // instant reload (bIgnoreReloadState) fills the clip with no reloading state
        assert!(!dropped(Kind::Reload, s(0, 0.0, 0, false), s(1, 0.0, 0, false)));
    }
}
