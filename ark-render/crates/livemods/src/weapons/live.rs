//! The server's weapon RPCs, wrapped: each step tried at once, held and retried every frame when
//! the server's rules refuse it (`hold.rs`), and only then refused for good with the player told.
use super::ammo_switch::{PostAction, PostSwitch, PreSwitch, decide_post_switch, item_is_usable, should_guard_equip};
use super::hold::{Fate, Lines, MAX_HOLD_MS, Try};
use super::{Kind, Snap, dropped, refusal};
use crate::players::{self, Player};
use crate::rpc::{self, RetryInstall, Wrapped};
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{is_prod_map, WEAPON_SYNC_JSON, WEAPON_SYNC_JSONL, WEAPON_SYNC_SELFTEST, WEAPON_SYNC_SELFTEST_RES};
use ark_server_abi::inventory as inv;
use ark_server_abi::offsets::{DESTROY_ACTOR, SPAWN_ACTOR};
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{self, ReflectValue};
use ark_server_abi::ue::{FActorSpawnParameters, WeakPtr, weak_get, weak_of};
use ark_server_abi::watch::Changed;
use ark_server_abi::world::{CapturedCall, capture_call, find_function, find_shooter_class, game_world, load_class, replay};
use game_toolkit::ptr::GamePtr;
use std::cell::Cell;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// `bPendingReload` is bit 6 of the bitfield byte starting at `bDontActuallyConsumeItemAmmo`.
const PENDING_RELOAD_MASK: u8 = 1 << 6;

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
static ORIG_USE_WITH_ITEM: AtomicUsize = AtomicUsize::new(0);
/// `(UFunction*, inventoryComp off, itemID1 off, itemID2 off)` for `ServerRequestInventoryUseItemWithItem`.
static USE_WITH_ITEM_LAYOUT: Mutex<Option<(usize, usize, usize, usize)>> = Mutex::new(None);
static INSTALL_AMMO_SWITCH: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());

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

#[derive(Default)]
struct Counts {
    fire_ok: u64,
    fire_late: u64,
    fire_dropped: u64,
    reload_ok: u64,
    reload_late: u64,
    reload_dropped: u64,
    /// Held steps that could not be copied (an instant weapon's hit arrays): refused at once.
    not_holdable: u64,
    held_ms_max: u64,
    corrections: u64,
    correction_failed: u64,
    refusals_sent: u64,
}

struct Log {
    dir: Option<PathBuf>,
    counts: Counts,
}

static LOG: Mutex<Log> = Mutex::new(Log {
    dir: None,
    counts: Counts {
        fire_ok: 0,
        fire_late: 0,
        fire_dropped: 0,
        reload_ok: 0,
        reload_late: 0,
        reload_dropped: 0,
        not_holdable: 0,
        held_ms_max: 0,
        corrections: 0,
        correction_failed: 0,
        refusals_sent: 0,
    },
});

struct Held {
    weak: WeakPtr,
    kind: Kind,
    call: CapturedCall,
}

static HELD: Mutex<Option<Lines<Held>>> = Mutex::new(None);
/// Players running our client, as of the last pass (for `reload_refused`).
static CAPABLE: Mutex<Vec<Player>> = Mutex::new(Vec::new());
/// Players already told `weapons v1`.
static TOLD: Mutex<Option<HashSet<Player>>> = Mutex::new(None);

thread_local! {
    /// Set while `frame` replays a held step: the wrapper runs the game's code and nothing else.
    static REPLAYING: Cell<bool> = const { Cell::new(false) };
}

fn now_ms() -> u64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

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

/// The weapon's layout when the player's game fires it first (the only weapons that desync).
fn client_triggered(weapon: usize) -> Option<Layout> {
    if weapon == 0 || reflect::get_bool(weapon, "bClientTriggersHandleFiring") != Some(true) {
        return None;
    }
    layout(weapon)
}

fn snap(weapon: usize, l: Layout) -> Snap {
    let at = |off: usize| weapon + off;
    Snap {
        clip: unsafe { *(at(l.clip) as *const i32) },
        ammo: reflect::get::<i32>(weapon, "CurrentAmmo").unwrap_or(0),
        last_fire_time: unsafe { *(at(l.last_fire_time) as *const f64) },
        state: unsafe { *(at(l.state) as *const u32) },
        pending_reload: unsafe { *(at(l.flags) as *const u8) } & PENDING_RELOAD_MASK != 0,
    }
}

fn per_clip(weapon: usize, l: Layout) -> i32 {
    unsafe { *((weapon + l.per_clip) as *const i32) }
}

fn held() -> std::sync::MutexGuard<'static, Option<Lines<Held>>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

fn wrapped(kind: Kind, orig: &'static AtomicUsize, this: usize, stack: usize, result: usize) {
    if REPLAYING.with(Cell::get) {
        rpc::call_orig(orig, this, stack, result);
        return;
    }
    let Some(l) = client_triggered(this) else {
        rpc::call_orig(orig, this, stack, result);
        return;
    };
    // Steps already waiting for this weapon go first: this one queues behind them.
    let weak = weak_of(this);
    let busy = held().as_ref().is_some_and(|h| h.busy(key(weak)));
    if busy && let Some(call) = capture_call(stack) {
        hold(weak, kind, call);
        return;
    }
    let before = snap(this, l);
    rpc::call_orig(orig, this, stack, result);
    let after = snap(this, l);
    if !dropped(kind, before, after) {
        count(|c| if kind == Kind::Fire { c.fire_ok += 1 } else { c.reload_ok += 1 });
        summary();
        return;
    }
    // A reload on a full clip or with no ammo is no timing difference (a shot ahead of it would
    // already be in this weapon's line): holding it would only delay the shots queued behind it.
    let settled = kind == Kind::Reload && matches!(refusal(after, per_clip(this, l)), "clip_full" | "no_ammo");
    match capture_call(stack).filter(|_| !settled) {
        Some(call) => hold(weak, kind, call),
        None if settled => refuse(this, l, kind, after, 0),
        None => {
            count(|c| c.not_holdable += 1);
            refuse(this, l, kind, after, 0);
        }
    }
}

/// A weapon's line: its weak pointer (index and serial), never reused by another object.
fn key(w: WeakPtr) -> usize {
    ((w.object_index as u32 as usize) << 32) | w.serial_number as u32 as usize
}

fn hold(weak: WeakPtr, kind: Kind, call: CapturedCall) {
    let mut g = held();
    g.get_or_insert_with(Lines::default).push(key(weak), Held { weak, kind, call }, now_ms());
}

fn count(f: impl FnOnce(&mut Counts)) {
    let mut g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g.counts);
}

/// Game thread, every server frame: runs each held step again, in order, through the game's code.
pub fn frame() {
    self_test_finish();
    let fates = {
        let mut g = held();
        let Some(lines) = g.as_mut().filter(|l| l.len() > 0) else { return };
        lines.pump(now_ms(), |_, h| {
            let w = weak_get(&h.weak);
            let Some(l) = (w != 0).then(|| layout(w)).flatten() else { return Try::Gone };
            let before = snap(w, l);
            REPLAYING.with(|r| r.set(true));
            replay(w, &h.call);
            REPLAYING.with(|r| r.set(false));
            let after = snap(w, l);
            if dropped(h.kind, before, after) { Try::Refused } else { Try::Taken }
        })
    };
    if fates.is_empty() {
        return;
    }
    for f in fates {
        match f {
            Fate::Taken { item, waited_ms } => {
                count(|c| {
                    if item.kind == Kind::Fire { c.fire_late += 1 } else { c.reload_late += 1 }
                    c.held_ms_max = c.held_ms_max.max(waited_ms);
                });
                let w = weak_get(&item.weak);
                line(w, item.kind, "late", waited_ms, None, false);
            }
            Fate::Expired { item, waited_ms } => {
                let w = weak_get(&item.weak);
                if let Some(l) = (w != 0).then(|| layout(w)).flatten() {
                    let s = snap(w, l);
                    refuse(w, l, item.kind, s, waited_ms);
                }
            }
            Fate::Gone { .. } => {}
        }
    }
    summary();
}

/// Refused for good: the player's game gets the server's clip, and a reload is stopped there.
fn refuse(weapon: usize, l: Layout, kind: Kind, s: Snap, waited_ms: u64) {
    let corrected = players::call_on(weapon, &format!("ClientSetClipAmmo {} false", s.clip));
    let why = refusal(s, per_clip(weapon, l));
    let mut told = false;
    // Not for a full clip: the clip sent back already fixes the player's game, and a late refusal of a
    // stray press must never stop the real reload they started after it.
    if kind == Kind::Reload
        && why != "clip_full"
        && let Some(p) = owner(weapon)
    {
        told = players::send(p, &format!("reload_refused {why} clip={} ammo={}", s.clip, s.ammo));
    }
    count(|c| {
        if kind == Kind::Fire { c.fire_dropped += 1 } else { c.reload_dropped += 1 }
        if corrected { c.corrections += 1 } else { c.correction_failed += 1 }
        if told {
            c.refusals_sent += 1;
        }
    });
    line(weapon, kind, why, waited_ms, Some(corrected), told);
}

/// The capable player holding `weapon`.
fn owner(weapon: usize) -> Option<Player> {
    let pawn = reflect::get::<usize>(weapon, "MyPawn").filter(|&p| p != 0)?;
    let pc = reflect::get::<usize>(pawn, "Controller").filter(|&c| c != 0)?;
    CAPABLE.lock().ok()?.iter().copied().find(|p| p.pc == pc)
}

fn line(weapon: usize, kind: Kind, outcome: &str, held_ms: u64, corrected: Option<bool>, told: bool) {
    let Some(dir) = LOG.lock().unwrap_or_else(|e| e.into_inner()).dir.clone() else { return };
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let (name, s, pc) = match (weapon != 0).then(|| layout(weapon)).flatten() {
        Some(l) => (reflect::class_name(weapon), snap(weapon, l), per_clip(weapon, l)),
        None => (String::new(), Snap::default(), 0),
    };
    let text = format!(
        "{{\"t\":{unix:.3},\"kind\":\"{}\",\"outcome\":\"{outcome}\",\"held_ms\":{held_ms},\"weapon\":\"{name}\",\"clip\":{},\"per_clip\":{pc},\"ammo\":{},\"state\":{},\"pending_reload\":{},\"corrected\":{},\"told\":{told}}}\n",
        if kind == Kind::Fire { "fire" } else { "reload" },
        s.clip,
        s.ammo,
        s.state,
        s.pending_reload,
        corrected.map_or("null".to_string(), |c| c.to_string()),
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(WEAPON_SYNC_JSONL)) {
        let _ = f.write_all(text.as_bytes());
    }
}

fn summary() {
    let g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(dir) = g.dir.clone() else { return };
    let c = &g.counts;
    let text = format!(
        "{{\"fire_ok\":{},\"fire_late\":{},\"fire_dropped\":{},\"reload_ok\":{},\"reload_late\":{},\"reload_dropped\":{},\"not_holdable\":{},\"held_ms_max\":{},\"max_hold_ms\":{MAX_HOLD_MS},\"corrections\":{},\"correction_failed\":{},\"refusals_sent\":{}}}\n",
        c.fire_ok, c.fire_late, c.fire_dropped, c.reload_ok, c.reload_late, c.reload_dropped, c.not_holdable, c.held_ms_max, c.corrections, c.correction_failed, c.refusals_sent
    );
    drop(g);
    atomic_write_logged("livemods", &dir.join(WEAPON_SYNC_JSON), &text);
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
    WeaponSyncTelemetry { fire_dropped: g.counts.fire_dropped, reload_dropped: g.counts.reload_dropped, corrections: g.counts.corrections }
}

static INSTALL: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());

/// Every pass: hooks once the weapon classes load, tells new players `weapons v1`.
pub fn tick(dir: &Path, ch: &Changed, capable: &HashSet<Player>) {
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
        eprintln!("livemods: weapon sync on (held up to {MAX_HOLD_MS} ms): {}", hooked.join(", "));
        true
    });
    let ready = inst.done;
    drop(inst);
    if !ready {
        return;
    }
    install_ammo_switch();
    *CAPABLE.lock().unwrap_or_else(|e| e.into_inner()) = capable.iter().copied().collect();
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let told = told.get_or_insert_with(HashSet::new);
    told.retain(|p| capable.contains(p));
    for &p in capable {
        if !told.contains(&p) && players::send(p, "weapons v1") {
            told.insert(p);
        }
    }
    if just_installed || ch.has(WEAPON_SYNC_SELFTEST) {
        self_test(dir);
    }
}

fn counts_line() -> String {
    let g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let c = &g.counts;
    format!(
        "fire_ok={} fire_late={} fire_dropped={} reload_ok={} reload_late={} reload_dropped={} corrections={} held={}",
        c.fire_ok,
        c.fire_late,
        c.fire_dropped,
        c.reload_ok,
        c.reload_late,
        c.reload_dropped,
        c.corrections,
        held().as_ref().map_or(0, Lines::len)
    )
}

/// Testmap check: spawn an unowned crossbow and ask it to reload; the refused reload is held, then
/// refused for good after `MAX_HOLD_MS` (see `weapon-sync.json`).
fn self_test(dir: &Path) {
    let req = dir.join(WEAPON_SYNC_SELFTEST);
    if !req.exists() {
        return;
    }
    let _ = std::fs::remove_file(&req);
    if is_prod_map(Some(dir)) {
        eprintln!("livemods: refused {WEAPON_SYNC_SELFTEST} on a live map; run it on a testmap");
        return;
    }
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
    let cls = load_class("/Game/PrimalEarth/CoreBlueprints/Weapons/WeapCrossbow.WeapCrossbow_C").unwrap_or(0);
    if world == 0 || cls == 0 {
        step(format!("no world ({world:#x}) or class ({cls:#x})"));
    } else {
        let loc = [0f32, 0.0, 25000.0];
        let rot = [0f32; 3];
        let params = FActorSpawnParameters::no_fail(0x40);
        let spawn: extern "C" fn(usize, usize, *const [f32; 3], *const [f32; 3], *const FActorSpawnParameters) -> usize = unsafe { std::mem::transmute(SPAWN_ACTOR) };
        let w = spawn(world, cls, &loc, &rot, &params);
        if w == 0 {
            step("spawn failed".into());
        } else {
            let l = layout(w);
            step(format!("spawned {} layout={l:?} client_triggers={:?}", reflect::class_name(w), reflect::get_bool(w, "bClientTriggersHandleFiring")));
            if let Some(l) = l {
                step(format!("snap {:?}", snap(w, l)));
            }
            step(format!("ServerStartReload called={}", players::call_on(w, "ServerStartReload")));
            step(format!("after reload: {}", counts_line()));
            *SELF_TEST.lock().unwrap_or_else(|e| e.into_inner()) = Some((w, now_ms(), res.clone()));
            return;
        }
    }
    step("done".into());
}

/// The self-test's crossbow, kept until its held reload has been refused for good.
static SELF_TEST: Mutex<Option<(usize, u64, PathBuf)>> = Mutex::new(None);

fn self_test_finish() {
    let mut g = SELF_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let Some((w, since, res)) = g.as_ref().cloned() else { return };
    if now_ms().saturating_sub(since) < MAX_HOLD_MS + 200 {
        return;
    }
    *g = None;
    drop(g);
    let world = game_world();
    let destroy: extern "C" fn(usize, usize, bool, bool) -> bool = unsafe { std::mem::transmute(DESTROY_ACTOR) };
    let destroyed = world != 0 && destroy(world, w, true, false);
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&res) {
        let _ = writeln!(f, "after hold: {}", counts_line());
        let _ = writeln!(f, "destroyed={destroyed}");
        let _ = writeln!(f, "done");
    }
}

/// Wraps `AShooterPlayerController::ServerRequestInventoryUseItemWithItem` so switching ammo on an
/// equipped weapon swaps directly to the new weapon template without unequipping to Fists.
fn install_ammo_switch() {
    let mut inst = INSTALL_AMMO_SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    inst.try_step(|| {
        let cls = find_shooter_class("ShooterPlayerController");
        if cls == 0 {
            return false;
        }
        let f = find_function(cls, "ServerRequestInventoryUseItemWithItem");
        if f == 0 {
            return false;
        }
        let params = inv::ufunction_params(f);
        let at = |name: &str| params.iter().find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1);
        let (Some(inv_off), Some(id1_off), Some(id2_off)) = (at("inventoryComp"), at("itemID1"), at("itemID2")) else {
            eprintln!("livemods: ammo switch: unexpected params {params:?}; off");
            return true;
        };
        *USE_WITH_ITEM_LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) = Some((f, inv_off, id1_off, id2_off));
        match rpc::wrap(
            "ShooterPlayerController",
            "ServerRequestInventoryUseItemWithItem",
            "AMMO_SWITCH_ServerRequestInventoryUseItemWithItem",
            w_use_item_with_item,
            &ORIG_USE_WITH_ITEM,
        ) {
            Wrapped::Ok => {
                eprintln!("livemods: ammo switch: seamless in-hand swap enabled");
                true
            }
            Wrapped::NoClass => false,
            Wrapped::Failed(why) => {
                eprintln!("livemods: ammo switch: {why}; off");
                true
            }
        }
    });
}

fn source_names_ammo_weapon(item: usize) -> bool {
    if reflect::get::<usize>(item, "AmmoSupportDragOntoWeaponItemWeaponTemplate").is_some_and(|c| c != 0) {
        return true;
    }
    let Some(off) = reflect::offset(item, "AmmoSupportDragOntoWeaponItemWeaponTemplates") else {
        return false;
    };
    let num = GamePtr::<u8>::new(item).and_then(|p| p.read_at::<i32>(off + 8)).unwrap_or(0);
    num > 0 && num <= 64
}

/// Locates `UPrimalItem::AssociatedWeapon` and verifies that its live 8-byte `WeakPtr` matches
/// `expected`. Checks reflected `AssociatedWeapon` first, then the verified neighbor slot directly
/// preceding `MyItemSkin` (never writes without an exact `(object_index, serial_number)` match).
fn find_verified_assoc_weapon_offset(weapon_item: usize, expected: WeakPtr) -> Option<usize> {
    if expected.object_index <= 0 {
        return None;
    }
    let item_ptr = GamePtr::<u8>::new(weapon_item)?;
    let matches_at = |off: usize| -> bool {
        item_ptr
            .read_at::<WeakPtr>(off)
            .is_some_and(|cur| cur.object_index == expected.object_index && cur.serial_number == expected.serial_number)
    };
    if let Some(off) = reflect::offset(weapon_item, "AssociatedWeapon")
        && matches_at(off)
    {
        return Some(off);
    }
    // `AssociatedWeapon` sits immediately before `MyItemSkin` (on Windows +0x744 vs +0x750).
    if let Some(skin_off) = reflect::offset(weapon_item, "MyItemSkin") {
        for delta in [8usize, 12, 16, 20, 24] {
            if let Some(off) = skin_off.checked_sub(delta)
                && matches_at(off)
            {
                return Some(off);
            }
        }
    }
    None
}

struct GuardedAmmoSwap {
    survivor: usize,
    my_inv: usize,
    weapon_item: usize,
    weapon_id: u64,
    old_weapon: usize,
    old_template: usize,
    assoc_off: usize,
    saved_assoc: WeakPtr,
}

fn prepare_ammo_swap(pc: usize, stack: usize) -> Option<GuardedAmmoSwap> {
    let (f, inv_off, id1_off, id2_off) = (*USE_WITH_ITEM_LAYOUT.lock().unwrap_or_else(|e| e.into_inner()))?;
    let locals = inv::rpc_locals(stack, f)?;
    let target_inv = inv::param::<usize>(locals, inv_off);
    let ammo_id = inv::param::<u64>(locals, id1_off);
    let weapon_id = inv::param::<u64>(locals, id2_off);
    if !inv::valid(target_inv) || ammo_id == 0 || weapon_id == 0 || ammo_id == weapon_id {
        return None;
    }
    let survivor = ark_server_abi::survivor::survivor(pc).map_or(0, ark_modkit::Survivor::ptr);
    if !inv::valid(survivor) {
        return None;
    }
    let my_inv = reflect::get::<usize>(survivor, "MyInventoryComponent").filter(|&i| inv::valid(i)).unwrap_or(0);
    let ammo_item = inv::find_item(target_inv, ammo_id);
    let weapon_item = inv::find_item(target_inv, weapon_id);
    if ammo_item == 0 || weapon_item == 0 {
        return None;
    }
    let old_weapon = reflect::get::<usize>(survivor, "CurrentWeapon").filter(|&w| inv::valid(w)).unwrap_or(0);
    let old_weapon_item = if old_weapon != 0 {
        reflect::get::<usize>(old_weapon, "AssociatedPrimalItem").unwrap_or(0)
    } else {
        0
    };
    let old_template = reflect::get::<usize>(weapon_item, "WeaponTemplate").unwrap_or(0);
    let saved_assoc = if old_weapon != 0 { weak_of(old_weapon) } else { WeakPtr::default() };
    let assoc_off = if old_weapon != 0 {
        find_verified_assoc_weapon_offset(weapon_item, saved_assoc)
    } else {
        None
    };
    let pre = PreSwitch {
        own_inventory: target_inv == my_inv && my_inv != 0,
        weapon_is_equipped: old_weapon != 0 && old_weapon_item == weapon_item,
        source_is_ammo: source_names_ammo_weapon(ammo_item),
        old_template,
        assoc_slot_verified: assoc_off.is_some(),
    };
    if !should_guard_equip(pre) {
        return None;
    }
    let assoc_off = assoc_off?;
    // Temporarily clear `AssociatedWeapon` so stock `RemoveClipAmmo` / `InitializeItem` still
    // refunds the clip and updates `WeaponTemplate`, without spawning or replicating `WeapFists_C`.
    GamePtr::<u8>::new(weapon_item)?.write_at(assoc_off, WeakPtr::default());
    Some(GuardedAmmoSwap { survivor, my_inv, weapon_item, weapon_id, old_weapon, old_template, assoc_off, saved_assoc })
}

fn finish_ammo_swap(g: GuardedAmmoSwap) {
    if !inv::valid(g.survivor) || !inv::valid(g.weapon_item) {
        return;
    }
    let Some(item_ptr) = GamePtr::<u8>::new(g.weapon_item) else {
        return;
    };
    let cur_weapon = reflect::get::<usize>(g.survivor, "CurrentWeapon").unwrap_or(0);
    let new_template = reflect::get::<usize>(g.weapon_item, "WeaponTemplate").unwrap_or(0);
    let in_inv = inv::valid(g.my_inv) && inv::find_item(g.my_inv, g.weapon_id) == g.weapon_item;
    let uses_durability = reflect::get_bool(g.weapon_item, "bUseItemDurability").unwrap_or(false);
    let durability = reflect::get::<f32>(g.weapon_item, "ItemDurability").unwrap_or(1.0);
    let post = PostSwitch {
        old_template: g.old_template,
        new_template,
        current_weapon_unchanged: cur_weapon == g.old_weapon && inv::valid(g.old_weapon),
        weapon_still_in_inventory: in_inv,
        weapon_usable: item_is_usable(uses_durability, durability),
    };
    match decide_post_switch(post) {
        PostAction::SwapDirect => {
            // Detach old weapon's `AssociatedPrimalItem` so `GivePrimalItemWeapon` does not
            // early-return and `old_weapon::Destroyed` cannot clear `weapon_item->AssociatedWeapon`.
            let assoc_item_off = reflect::offset(g.old_weapon, "AssociatedPrimalItem");
            if let (Some(off), Some(old_ptr)) = (assoc_item_off, GamePtr::<u8>::new(g.old_weapon)) {
                old_ptr.write_at(off, 0usize);
            }
            let swap_res = reflect_call::call_ufunc(
                g.survivor,
                "GivePrimalItemWeapon",
                &[],
                &[ReflectValue::UInt(g.weapon_item as u64)],
            );
            let after_weapon = reflect::get::<usize>(g.survivor, "CurrentWeapon").unwrap_or(0);
            if swap_res.is_ok() && after_weapon != 0 && after_weapon != g.old_weapon {
                eprintln!("livemods: ammo switch: swapped directly without Fists");
                if reflect::get_bool(g.survivor, "bIsRiding") == Some(true)
                    && let Some(wp) = reflect::get::<WeakPtr>(g.survivor, "RidingDino")
                {
                    let dino = weak_get(&wp);
                    if inv::valid(dino) {
                        let _ = reflect_call::call_ufunc(
                            dino,
                            "BP_OnRiderChangeWeapons",
                            &[],
                            &[ReflectValue::UInt(g.survivor as u64), ReflectValue::UInt(g.weapon_item as u64)],
                        );
                    }
                }
            } else {
                // `GivePrimalItemWeapon` refused (e.g. `BPCanEquip` returned false): restore and
                // let stock unequip so the old weapon class never disagrees with `WeaponTemplate`.
                if let (Some(off), Some(old_ptr)) = (assoc_item_off, GamePtr::<u8>::new(g.old_weapon)) {
                    old_ptr.write_at(off, g.weapon_item);
                }
                item_ptr.write_at(g.assoc_off, g.saved_assoc);
                let _ = reflect_call::call_ufunc(g.weapon_item, "UnequipWeapon", &[], &[ReflectValue::Bool(false)]);
            }
        }
        PostAction::RestoreAssoc => {
            item_ptr.write_at(g.assoc_off, g.saved_assoc);
        }
    }
}

extern "C" fn w_use_item_with_item(this: usize, stack: usize, result: usize) {
    let guarded = prepare_ammo_swap(this, stack);
    rpc::call_orig(&ORIG_USE_WITH_ITEM, this, stack, result);
    if let Some(g) = guarded {
        finish_ammo_swap(g);
    }
}
