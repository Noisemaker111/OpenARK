//! A server handover's reconnect reloads the map the client already has; this keeps every
//! loaded asset alive across that `LoadMap` so it is not freed and read back a second later.
//!
//! When the server hands over, the client is told to reconnect to the same address, gets
//! `NMT_Welcome` for the same map and runs a full `UEngine::LoadMap`: tear the world down,
//! `CollectGarbage`, then `LoadPackage` the map, whose imports (meshes, textures, materials,
//! blueprints, sounds of TheIsland and its mods) were all in memory a moment before. rig-2 on a
//! TheIsland testmap, Dec 14 2026: LoadMap 2.6-2.9 s (leaves in package loading and material
//! setup), then a 1.2-1.5 s GPU-bound first frame re-uploading textures.
//!
//! When the handover message arrives (1.7-3 s before that LoadMap, while the client waits for the
//! new server), every live object outside the world's own packages (the persistent and streaming
//! level packages) and the transient package gets `RF_RootSet` (~1.2M objects, ~360 ms), so the
//! GC between the maps keeps it; right after LoadMap the flag comes off again, and the next GC
//! frees whatever the new world no longer uses. A LoadMap of another map, or one later than
//! [`ARMED_FOR`], releases them without keeping anything. LoadMap itself runs stock: the new
//! world and every actor in it are built fresh from the map package and the new server's
//! replication; only imports it finds already loaded are not read again. UE 4.5's LoadMap has no "old world not cleaned up" check
//! after its GC (ShooterGame.exe 0x2d7f210 goes straight to `LoadPackage`), and the world's
//! packages are never kept, so the old world is collected as before.
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

use crate::ue::sym;

const SYM_GUOBJECT_ARRAY: &str = "?GUObjectArray@@3VFUObjectArray@@A";
const SYM_GWORLD: &str = "?GWorld@@3VUWorldProxy@@A";
const SYM_LEVEL_STATIC_CLASS: &str = "?StaticClass@ULevel@@SAPEAVUClass@@XZ";
const SYM_TRANSIENT_PACKAGE: &str = "?GetTransientPackage@@YAPEAVUPackage@@XZ";

/// `FUObjectArray` (client): chunk table `+0x10`, element count `+0x24`, chunk count `+0x2c`;
/// items are 16 bytes (`UObject*`, serial), 65,536 per chunk.
const ARRAY_CHUNKS: usize = 0x10;
const ARRAY_NUM: usize = 0x24;
const ARRAY_NUM_CHUNKS: usize = 0x2c;
const ITEM_BYTES: usize = 16;
const PER_CHUNK: usize = 65_536;
/// `UObjectBase`: flags `+0x08`, class `+0x10`, outer `+0x20`.
const OBJ_FLAGS: usize = 0x08;
const OBJ_CLASS: usize = 0x10;
const OBJ_OUTER: usize = 0x20;
const RF_ROOT_SET: u32 = 0x80;
/// `RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed`.
const RF_DEAD: u32 = 0x0001_C100;
/// A reconnect's LoadMap comes seconds after the handover message; a later one is a new join.
const ARMED_FOR: Duration = Duration::from_secs(120);

type StaticClassFn = unsafe extern "system" fn() -> usize;

/// The map the current world was loaded from, and what a handover message rooted (and when).
struct State {
    map: String,
    armed: Option<(Instant, Kept)>,
}

static STATE: Mutex<State> = Mutex::new(State { map: String::new(), armed: None });

/// Objects rooted for one LoadMap: (`FUObjectItem` address, object).
pub struct Kept(Vec<(usize, usize)>);

/// The server said it is handing over (game thread): root the loaded assets now, while the
/// client waits for the new server, so the reconnect's LoadMap of the same map keeps them.
pub fn arm_for_handover() {
    let stale = STATE.lock().unwrap_or_else(|e| e.into_inner()).armed.take();
    if let Some((_, k)) = stale {
        release(k);
    }
    let map = STATE.lock().unwrap_or_else(|e| e.into_inner()).map.clone();
    if map.is_empty() {
        return;
    }
    if let Some(k) = root_assets(&map) {
        STATE.lock().unwrap_or_else(|e| e.into_inner()).armed = Some((Instant::now(), k));
    }
}

/// The map the current world was loaded from (empty before the first).
pub fn current_map() -> String {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).map.clone()
}

/// LoadMap of `map` succeeded: it is the world the next handover reconnect may keep.
fn loaded(map: &str) {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).map = map.to_string();
}

/// Whether a LoadMap of `map` is a handover reconnect to the loaded map.
pub fn should_keep(current: &str, armed: Option<Instant>, map: &str, now: Instant) -> bool {
    !map.is_empty() && current.eq_ignore_ascii_case(map) && armed.is_some_and(|t| now.duration_since(t) < ARMED_FOR)
}

/// Runs one LoadMap of `map` (`real_map`: not the menu), keeping what a handover rooted across
/// it when it is that handover's reconnect, and records the map it loaded.
pub fn around_load_map(real_map: bool, map: &str, load: impl FnOnce() -> bool) -> bool {
    let kept = if real_map { before_load_map(map) } else { None };
    let ok = load();
    if let Some(k) = kept {
        release(k);
    }
    loaded(if ok && real_map { map } else { "" });
    ok
}

/// Before a LoadMap of `map`: the assets a handover rooted, to release after it, when this is
/// that handover's reconnect; otherwise they are released now and nothing is kept.
fn before_load_map(map: &str) -> Option<Kept> {
    let (keep, armed) = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let armed = st.armed.take();
        (should_keep(&st.map, armed.as_ref().map(|a| a.0), map, Instant::now()), armed)
    };
    let (_, kept) = armed?;
    if keep {
        return Some(kept);
    }
    release(kept);
    None
}

/// Roots every live object outside the world's packages and the transient package.
fn root_assets(map: &str) -> Option<Kept> {
    let t0 = Instant::now();
    let items = object_items()?;
    let world = GamePtr::<u8>::new(sym(SYM_GWORLD)?)?.read_at::<usize>(0)?;
    let world_cls = GamePtr::<u8>::new(world)?.read_at::<usize>(OBJ_CLASS)?;
    // SAFETY: both are the engine's own no-argument accessors, called on the game thread.
    let level_cls = unsafe { GameFn::<StaticClassFn>::from_addr(sym(SYM_LEVEL_STATIC_CLASS)?)?.as_fn()() };
    let transient = unsafe { GameFn::<StaticClassFn>::from_addr(sym(SYM_TRANSIENT_PACKAGE)?)?.as_fn()() };

    let mut memo: HashMap<usize, usize> = HashMap::new();
    let mut world_pkgs: HashSet<usize> = HashSet::from([transient]);
    for &(_, obj) in &items {
        let cls = GamePtr::<u8>::new(obj).and_then(|o| o.read_at::<usize>(OBJ_CLASS));
        if cls == Some(world_cls) || cls == Some(level_cls) {
            world_pkgs.insert(outermost(obj, &mut memo));
        }
    }
    let mut kept = Vec::new();
    let mut pkgs: HashSet<usize> = HashSet::new();
    for &(item, obj) in &items {
        let Some(o) = GamePtr::<u8>::new(obj) else { continue };
        let Some(flags) = o.read_at::<u32>(OBJ_FLAGS) else { continue };
        if flags & (RF_DEAD | RF_ROOT_SET) != 0 {
            continue;
        }
        let pkg = outermost(obj, &mut memo);
        if world_pkgs.contains(&pkg) {
            continue;
        }
        if o.write_at::<u32>(OBJ_FLAGS, flags | RF_ROOT_SET) {
            kept.push((item, obj));
            pkgs.insert(pkg);
        }
    }
    crate::log(&format!(
        "keep_assets: handover from {map}: rooted {} objects in {} packages for the reconnect's LoadMap ({} world packages left to the GC; {:.0} ms)",
        kept.len(),
        pkgs.len(),
        world_pkgs.len() - 1,
        t0.elapsed().as_secs_f64() * 1000.0
    ));
    Some(Kept(kept))
}

/// Takes the root flag off again after LoadMap; the next GC frees what the new world left unused.
fn release(kept: Kept) {
    let t0 = Instant::now();
    let mut n = 0usize;
    for (item, obj) in kept.0 {
        // Rooted objects are never collected, so the slot still holds the same object.
        let still = GamePtr::<u8>::new(item).and_then(|i| i.read_at::<usize>(0)) == Some(obj);
        let Some(o) = GamePtr::<u8>::new(obj).filter(|_| still) else { continue };
        if let Some(flags) = o.read_at::<u32>(OBJ_FLAGS)
            && o.write_at::<u32>(OBJ_FLAGS, flags & !RF_ROOT_SET)
        {
            n += 1;
        }
    }
    crate::log(&format!("keep_assets: released {n} objects ({:.0} ms)", t0.elapsed().as_secs_f64() * 1000.0));
}

/// Every live (`FUObjectItem` address, object) in `GUObjectArray`.
fn object_items() -> Option<Vec<(usize, usize)>> {
    let arr = GamePtr::<u8>::new(sym(SYM_GUOBJECT_ARRAY)?)?;
    let chunks = GamePtr::<u8>::new(arr.read_at::<usize>(ARRAY_CHUNKS)?)?;
    let num = usize::try_from(arr.read_at::<i32>(ARRAY_NUM)?).ok()?;
    let num_chunks = usize::try_from(arr.read_at::<i32>(ARRAY_NUM_CHUNKS)?).ok()?.min(1024);
    let mut out = Vec::with_capacity(num);
    for ci in 0..num_chunks {
        let Some(chunk) = chunks.read_at::<usize>(ci * 8).and_then(GamePtr::<u8>::new) else { continue };
        for ei in 0..PER_CHUNK.min(num.saturating_sub(ci * PER_CHUNK)) {
            let item = chunk.addr() + ei * ITEM_BYTES;
            if let Some(obj) = chunk.read_at::<usize>(ei * ITEM_BYTES).filter(|&o| GamePtr::<u8>::new(o).is_some()) {
                out.push((item, obj));
            }
        }
    }
    Some(out)
}

/// The package at the end of `obj`'s outer chain (the object itself when it has no outer).
fn outermost(obj: usize, memo: &mut HashMap<usize, usize>) -> usize {
    let mut chain = Vec::new();
    let mut cur = obj;
    let found = loop {
        if let Some(&p) = memo.get(&cur) {
            break p;
        }
        chain.push(cur);
        match GamePtr::<u8>::new(cur).and_then(|o| o.read_at::<usize>(OBJ_OUTER)) {
            Some(next) if next != 0 && chain.len() < 64 => cur = next,
            _ => break cur,
        }
    };
    for c in chain {
        memo.insert(c, found);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_handover_reconnect_to_the_loaded_map_keeps_assets() {
        let now = Instant::now();
        let armed = Some(now - Duration::from_secs(5));
        let map = "/Game/Maps/TheIslandSubMaps/TheIsland";
        assert!(should_keep(map, armed, map, now));
        assert!(should_keep(map, armed, "/game/maps/theislandsubmaps/theisland", now));
        assert!(!should_keep(map, None, map, now), "a join without a handover message");
        assert!(!should_keep(map, armed, "/Game/Maps/Ragnarok", now), "another map");
        assert!(!should_keep("", armed, map, now), "nothing loaded yet");
        assert!(!should_keep(map, Some(now - ARMED_FOR - Duration::from_secs(1)), map, now), "a stale handover");
    }

    #[test]
    fn outermost_follows_outers_and_remembers_the_chain() {
        // pkg <- a <- b, as three fake objects with only the outer field set.
        let mut pkg = vec![0u64; 8];
        let mut a = vec![0u64; 8];
        let mut b = vec![0u64; 8];
        let (pa, aa, ba) = (pkg.as_mut_ptr() as usize, a.as_mut_ptr() as usize, b.as_mut_ptr() as usize);
        a[OBJ_OUTER / 8] = pa as u64;
        b[OBJ_OUTER / 8] = aa as u64;
        pkg[OBJ_OUTER / 8] = 0;
        let mut memo = HashMap::new();
        assert_eq!(outermost(ba, &mut memo), pa);
        assert_eq!(memo.get(&aa), Some(&pa));
        assert_eq!(outermost(pa, &mut memo), pa);
    }
}
