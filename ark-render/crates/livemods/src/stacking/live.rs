//! The game-thread half of stacking: wraps ARK's place and multi-use RPCs, finds stacks in the
//! world by their saved names, keeps `structure-stacks.kv`, and puts each stack's rates and label
//! on its actor.
use super::{
    Candidate, MAX_REACH, Rates, STACKS_KV, Saved, Stack, USE_DEMOLISH, USE_PICKUP, format_saved, give_back, label, label_count,
    kept, merge_target, parse_saved, scale, stackable, vouching,
};
use crate::rpc::{self, RetryInstall, Wrapped};
use ark_contracts::kv::atomic_write_logged;
use ark_server_abi::inventory as inv;
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{ReflectValue, call_ufunc, set_prop_by_path};
use ark_server_abi::ue::{FVector, is_pending_kill};
use ark_server_abi::world::{actor_root_location, add_new_item, class_cdo, find_shooter_class, for_each_actor, game_world};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

static ORIG_PLACE: AtomicUsize = AtomicUsize::new(0);
static ORIG_USE: AtomicUsize = AtomicUsize::new(0);
/// `(UFunction*, first param offset, second param offset)` of each wrapped RPC.
static PLACE: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
static USE: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
static INSTALL: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());

/// Rates and labels are put back this often (ARK may reset a field; a player may rename).
const APPLY_EVERY: Duration = Duration::from_secs(1);
/// Stacks in the world (loaded from the save, or kept over a hot reload) are looked for this often
/// for the first two minutes, then this often; file entries nothing matched by then are dropped.
const SCAN_EVERY: Duration = Duration::from_secs(10);
const SCAN_SLOW: Duration = Duration::from_secs(300);
const SCAN_FAST_FOR: Duration = Duration::from_secs(120);
/// A bound stack that moved this far (a platform saddle, a raft) is saved at its new spot.
const MOVED: f32 = 50.0;
/// A stack whose actor died outside a pickup or demolish (destroyed, decayed) leaves the file once
/// a scan this long after its death has not found it again.
const FORGET_AFTER: Duration = Duration::from_secs(120);
/// ARK finishes a demolish a few ticks after the request; a stack asked to go is watched this long.
const ASKED_FOR: Duration = Duration::from_secs(5);

/// A pickup or demolish request on a stack, waiting for ARK to remove the structure.
struct Asked {
    pc: usize,
    obj: usize,
    id: u32,
    idx: i32,
    count: u32,
    until: Instant,
}

#[derive(Default)]
struct State {
    dir: PathBuf,
    loaded_at: Option<Instant>,
    stacks: BTreeMap<u32, Stack>,
    bound: HashMap<u32, usize>,
    /// Where each stack was last saved, and its class.
    at: HashMap<u32, ([f32; 3], String)>,
    /// File entries from before this load that no structure matched yet.
    pending: Vec<Saved>,
    died: HashMap<u32, Instant>,
    last_scan: Option<Instant>,
    last_apply: Option<Instant>,
    asked: Vec<Asked>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn tick(dir: &std::path::Path) {
    lock(&INSTALL).try_step(install);
    let now = Instant::now();
    let gone: Vec<Asked> = STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let (gone, wait): (Vec<Asked>, Vec<Asked>) = std::mem::take(&mut st.asked).into_iter().partition(|a| !alive(a.obj));
        st.asked = wait.into_iter().filter(|a| now < a.until).collect();
        gone
    });
    for a in gone {
        unstack(a.pc, a.obj, a.id, a.idx, a.count);
    }
    STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.loaded_at.is_none() {
            st.dir = dir.to_path_buf();
            st.pending = std::fs::read_to_string(dir.join(STACKS_KV)).map(|r| parse_saved(&r)).unwrap_or_default();
            st.loaded_at = Some(now);
            eprintln!("livemods: stacking: {} stack(s) in {STACKS_KV}", st.pending.len());
        }
        let early = st.loaded_at.is_some_and(|t| now.duration_since(t) < SCAN_FAST_FOR);
        if !early && !st.pending.is_empty() {
            eprintln!("livemods: stacking: {} file stack(s) not in this world; dropped", st.pending.len());
            st.pending.clear();
            save(&st);
        }
        let every = if early { SCAN_EVERY } else { SCAN_SLOW };
        if st.last_scan.is_none_or(|t| now.duration_since(t) >= every) {
            st.last_scan = Some(now);
            scan(&mut st, now);
        }
        if st.last_apply.is_none_or(|t| now.duration_since(t) >= APPLY_EVERY) {
            st.last_apply = Some(now);
            check_bound(&mut st, now);
        }
    });
}

fn layout(cls: usize, func: &str, names: [&str; 2]) -> Option<(usize, usize, usize)> {
    let f = ark_server_abi::world::find_function(cls, func);
    let params = inv::ufunction_params(f);
    let at = |name: &str| params.iter().find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1);
    (f != 0).then_some((f, at(names[0])?, at(names[1])?))
}

fn install() -> bool {
    let cls = find_shooter_class("ShooterPlayerController");
    if cls == 0 {
        return false;
    }
    let (Some(place), Some(multi)) = (
        layout(cls, "ServerRequestPlaceStructure", ["BuildLocation", "PlaceUsingItemID"]),
        layout(cls, "ServerMultiUse", ["ForObject", "UseIndex"]),
    ) else {
        eprintln!("livemods: stacking: place/multi-use RPC params differ from this server build; off");
        return true;
    };
    // Pickup and demolish first: a stack must never exist without its give-back watching.
    *lock(&USE) = Some(multi);
    match rpc::wrap("ShooterPlayerController", "ServerMultiUse", "STACKING_ServerMultiUse", w_use, &ORIG_USE) {
        Wrapped::Ok => {}
        Wrapped::NoClass => return false,
        Wrapped::Failed(why) => {
            eprintln!("livemods: stacking: pickup not watched ({why}); off");
            return true;
        }
    }
    *lock(&PLACE) = Some(place);
    match rpc::wrap("ShooterPlayerController", "ServerRequestPlaceStructure", "STACKING_ServerRequestPlaceStructure", w_place, &ORIG_PLACE) {
        Wrapped::Ok => eprintln!("livemods: stacking: identical work structures placed onto each other stack (up to {})", super::MAX_STACK),
        Wrapped::NoClass => return false,
        Wrapped::Failed(why) => eprintln!("livemods: stacking: placement not wrapped ({why}); off"),
    }
    true
}

fn save(st: &State) {
    let mut lines: Vec<Saved> = st
        .stacks
        .iter()
        .filter_map(|(&id, &stack)| st.at.get(&id).map(|(at, class)| Saved { id, stack, at: *at, class: class.clone() }))
        .collect();
    lines.extend(st.pending.iter().cloned());
    atomic_write_logged("stacking", &st.dir.join(STACKS_KV), &format_saved(&lines));
}

/// Whether a player can type this structure's name (beds, renamable boxes): then only the file
/// can say it is a stack.
fn renamable(actor: usize) -> bool {
    is_bed(actor) || reflect::get_bool(actor, "bAllowCustomName").unwrap_or(false)
}

fn name_field(actor: usize) -> &'static str {
    if is_bed(actor) { "BedName" } else { "BoxName" }
}

fn bind(st: &mut State, id: u32, actor: usize, stack: Stack) {
    st.stacks.insert(id, stack);
    st.bound.insert(id, actor);
    st.died.remove(&id);
    if let Some(at) = location(actor) {
        st.at.insert(id, (at, reflect::class_name(actor)));
    }
}

fn alive(actor: usize) -> bool {
    inv::valid(actor) && !unsafe { is_pending_kill(actor) } && !reflect::get_bool(actor, "bDemolished").unwrap_or(false)
}

fn structure_id(actor: usize) -> u32 {
    reflect::get::<u32>(actor, "StructureID").unwrap_or(0)
}

fn location(actor: usize) -> Option<[f32; 3]> {
    actor_root_location(actor).map(|FVector { x, y, z }| [x, y, z]).or_else(|| ark_server_abi::world::actor_location_arr(actor))
}

/// Finds stacks in the world (after a load: by the name ARK saved; after a hot reload: by the
/// file's `StructureID`) and forgets stacks gone for good.
fn scan(st: &mut State, now: Instant) {
    let world = game_world();
    if world == 0 {
        return;
    }
    let mut found = 0usize;
    for_each_actor(world, |a| {
        if !alive(a) || !reflect::is_a(a, "PrimalStructureItemContainer") {
            return;
        }
        let id = structure_id(a);
        if id == 0 || st.bound.get(&id) == Some(&a) {
            return;
        }
        if let Some(&stack) = st.stacks.get(&id) {
            bind(st, id, a, stack);
            found += 1;
            return;
        }
        let (Some(at), class) = (location(a), reflect::class_name(a)) else { return };
        // Hot reload: same process, same id, rates already on the actor.
        if let Some(i) = kept(&st.pending, id, &class, at) {
            let saved = st.pending.remove(i);
            bind(st, id, a, saved.stack);
            found += 1;
            return;
        }
        // A load: the stack size is the name ARK saved; the rates loaded as stock.
        let Some(n) = label_count(&reflect::get_fstring(a, name_field(a)).unwrap_or_default()) else { return };
        let file = vouching(&st.pending, &class, at, n);
        if !stackable(is_bed(a), crafts(a)) || (renamable(a) && file.is_none()) {
            return;
        }
        if let Some(i) = file {
            st.pending.remove(i);
        }
        bind(st, id, a, Stack { count: n, base: current_rates(a) });
        found += 1;
    });
    let gone: Vec<u32> = st.died.iter().filter(|(_, t)| now.duration_since(**t) >= FORGET_AFTER).map(|(id, _)| *id).collect();
    for id in &gone {
        st.died.remove(id);
        if !st.bound.contains_key(id) && st.stacks.remove(id).is_some() {
            st.at.remove(id);
            eprintln!("livemods: stacking: stack {id} was destroyed; forgotten");
        }
    }
    if found > 0 {
        eprintln!("livemods: stacking: found {found} stack(s) in the world ({} known)", st.stacks.len());
    }
    if found > 0 || !gone.is_empty() {
        save(st);
    }
}

fn check_bound(st: &mut State, now: Instant) {
    let bound: Vec<(u32, usize)> = st.bound.iter().map(|(&id, &a)| (id, a)).collect();
    let mut moved = false;
    for (id, a) in bound {
        let Some(&s) = st.stacks.get(&id) else {
            st.bound.remove(&id);
            continue;
        };
        if !alive(a) || structure_id(a) != id {
            st.bound.remove(&id);
            st.died.insert(id, now);
            continue;
        }
        apply(a, s);
        if let (Some(now_at), Some((was, _))) = (location(a), st.at.get(&id))
            && (0..3).map(|i| (now_at[i] - was[i]).powi(2)).sum::<f32>() > MOVED * MOVED
        {
            st.at.insert(id, (now_at, reflect::class_name(a)));
            moved = true;
        }
    }
    if moved {
        save(st);
    }
}

fn inventory_of(actor: usize) -> usize {
    reflect::get::<usize>(actor, "MyInventoryComponent").filter(|&i| inv::valid(i)).unwrap_or(0)
}

/// The rates `actor` works at right now (a single structure: its own defaults).
fn current_rates(actor: usize) -> Rates {
    let i = inventory_of(actor);
    Rates {
        crafting_speed: if i != 0 { reflect::get::<f32>(i, "CraftingItemSpeed").unwrap_or(1.0) } else { 1.0 },
        fuel_interval: reflect::get::<f32>(actor, "FuelConsumptionIntervalsMultiplier").unwrap_or(1.0),
        bed_cooldown: reflect::get::<f32>(actor, "UseCooldownTime").unwrap_or(0.0),
    }
}

fn is_bed(actor: usize) -> bool {
    reflect::is_a(actor, "PrimalStructureBed")
}

fn crafts(actor: usize) -> bool {
    let i = inventory_of(actor);
    i != 0 && ["bCraftingEnabled", "bUseCraftQueue", "bCheckForAutoCraftBlueprints"].iter().any(|&f| reflect::get_bool(i, f).unwrap_or(false))
}

/// Puts a stack's rates and label on its actor (idempotent).
fn apply(actor: usize, s: Stack) {
    let want = scale(s.base, s.count);
    let i = inventory_of(actor);
    if i != 0 && reflect::get::<f32>(i, "CraftingItemSpeed") != Some(want.crafting_speed) {
        reflect::set::<f32>(i, "CraftingItemSpeed", want.crafting_speed);
    }
    if reflect::get::<f32>(actor, "FuelConsumptionIntervalsMultiplier").is_some_and(|v| v != want.fuel_interval) {
        reflect::set::<f32>(actor, "FuelConsumptionIntervalsMultiplier", want.fuel_interval);
    }
    let bed = is_bed(actor);
    if bed && reflect::get::<f32>(actor, "UseCooldownTime").is_some_and(|v| v != want.bed_cooldown) {
        reflect::set::<f32>(actor, "UseCooldownTime", want.bed_cooldown);
    }
    // Beds show `BedName` (spawn list too); every other container shows `BoxName`.
    let field = name_field(actor);
    let cur = reflect::get_fstring(actor, field).unwrap_or_default();
    let name = label(&cur, s.count);
    if name == cur {
        return;
    }
    if let Err(e) = set_prop_by_path(actor, field, &ReflectValue::Str(name.clone())) {
        eprintln!("livemods: stacking: could not name {} {name:?}: {e}", reflect::class_name(actor));
        return;
    }
    if !bed {
        // ARK's own multicast that tells clients a box was renamed.
        let _ = call_ufunc(actor, "NetUpdateBoxName", &[], &[ReflectValue::Str(name)]);
    }
    let _ = call_ufunc(actor, "ForceNetUpdate", &[], &[]);
}

fn survivor_inventory(pc: usize) -> (usize, Option<[f32; 3]>) {
    let survivor = ark_server_abi::survivor::survivor(pc).map_or(0, ark_modkit::Survivor::ptr);
    (inventory_of(survivor), location(survivor))
}

extern "C" fn w_place(this: usize, stack: usize, result: usize) {
    let args = lock(&PLACE)
        .and_then(|(f, at, id)| inv::rpc_locals(stack, f).map(|l| (inv::param::<[f32; 3]>(l, at), inv::param::<u64>(l, id))));
    if args.is_some_and(|(at, id)| STATE.with(|cell| merge(&mut cell.borrow_mut(), this, at, id))) {
        return;
    }
    rpc::call_orig(&ORIG_PLACE, this, stack, result);
}

/// Merges a placement into a stack it lands onto: takes the one item ARK would have used and adds
/// one to the stack. `false` leaves the placement to ARK.
fn merge(st: &mut State, pc: usize, at: [f32; 3], item_id: u64) -> bool {
    let (mine, me) = survivor_inventory(pc);
    let item = if mine != 0 && item_id != 0 { inv::find_item(mine, item_id) } else { 0 };
    let cls = reflect::get::<usize>(item, "StructureToBuild").unwrap_or(0);
    let world = game_world();
    if item == 0 || cls == 0 || world == 0 || reflect::get_bool(item, "bIsBlueprint").unwrap_or(true) {
        return false;
    }
    if me.is_none_or(|p| (0..3).map(|i| (p[i] - at[i]).powi(2)).sum::<f32>() > MAX_REACH * MAX_REACH) {
        return false;
    }
    let team = reflect::get::<i32>(pc, "TargetingTeam").unwrap_or(0);
    let mut cands = Vec::new();
    for_each_actor(world, |a| {
        if reflect::obj_class(a) != cls || !alive(a) || reflect::get::<i32>(a, "TargetingTeam") != Some(team) {
            return;
        }
        let id = structure_id(a);
        if let (true, Some(loc)) = (id != 0, location(a)) {
            cands.push(Candidate { actor: a, at: loc, count: st.stacks.get(&id).map_or(1, |s| s.count) });
        }
    });
    let Some(target) = merge_target(&cands, at) else { return false };
    if !stackable(is_bed(target), crafts(target)) {
        return false;
    }
    let before = inv::quantity(item);
    let _ = call_ufunc(
        mine,
        "BPIncrementItemTemplateQuantity",
        &[
            ("ItemTemplate".into(), ReflectValue::UInt(reflect::obj_class(item) as u64)),
            ("amount".into(), ReflectValue::Int(-1)),
            ("bReplicateToClient".into(), ReflectValue::Bool(true)),
            ("bRequireExactClassMatch".into(), ReflectValue::Bool(true)),
            ("bIsFromUseConsumption".into(), ReflectValue::Bool(true)),
            ("UseSpecificItem".into(), ReflectValue::UInt(item as u64)),
        ],
        &[],
    );
    let left = inv::find_item(mine, item_id);
    if !(left == 0 && before == 1 || left != 0 && inv::quantity(left) == before - 1) {
        eprintln!("livemods: stacking: could not take the item for a stack; ARK places it");
        return false;
    }
    let id = structure_id(target);
    let s = match st.stacks.get(&id) {
        Some(s) => Stack { count: s.count + 1, base: s.base },
        None => Stack { count: 2, base: current_rates(target) },
    };
    bind(st, id, target, s);
    save(st);
    apply(target, s);
    eprintln!("livemods: stacking: {} {id} is now x{} (team {team})", reflect::class_name(target), s.count);
    true
}

extern "C" fn w_use(this: usize, stack: usize, result: usize) {
    let args = lock(&USE).and_then(|(f, obj, idx)| inv::rpc_locals(stack, f).map(|l| (inv::param::<usize>(l, obj), inv::param::<i32>(l, idx))));
    let pending = args.filter(|&(_, idx)| idx == USE_PICKUP || idx == USE_DEMOLISH).and_then(|(obj, idx)| {
        let id = if alive(obj) { structure_id(obj) } else { 0 };
        STATE.with(|cell| cell.borrow().stacks.get(&id).map(|s| (obj, id, idx, s.count)))
    });
    rpc::call_orig(&ORIG_USE, this, stack, result);
    let Some((obj, id, idx, count)) = pending else { return };
    if !alive(obj) {
        unstack(this, obj, id, idx, count);
        return;
    }
    // Demolish completes a few ticks later: `tick` gives back once the structure is gone.
    STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.asked.retain(|a| a.obj != obj);
        st.asked.push(Asked { pc: this, obj, id, idx, count, until: Instant::now() + ASKED_FOR });
    });
}

/// A stack was picked up or demolished: the player gets the other `count - 1` structure items.
fn unstack(pc: usize, obj: usize, id: u32, idx: i32, count: u32) {
    let give = give_back(count);
    let cdo = class_cdo(reflect::obj_class(obj));
    let item_cls = [obj, cdo]
        .into_iter()
        .flat_map(|o| [reflect::get::<usize>(o, "PickupGivesItem"), reflect::get::<usize>(o, "ConsumesPrimalItem")])
        .flatten()
        .find(|&c| c != 0)
        .unwrap_or(0);
    let (mine, _) = survivor_inventory(pc);
    let given = if item_cls != 0 && mine != 0 && give > 0 { add_new_item(item_cls, mine, give, true, false) != 0 } else { false };
    STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.stacks.remove(&id);
        st.bound.remove(&id);
        st.died.remove(&id);
        st.at.remove(&id);
        save(&st);
    });
    let how = if idx == USE_PICKUP { "picked up" } else { "demolished" };
    eprintln!(
        "livemods: stacking: stack {id} x{count} {how}; gave back {give} {} ({})",
        reflect::obj_name(item_cls),
        if given { "ok" } else { "FAILED" }
    );
}
