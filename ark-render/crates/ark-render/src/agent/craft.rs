//! Inventory helpers and the agent `Craft`/`equip:`/`attach-ammo:` drives: like a player at a
//! station, on the real paths. Finds the nearest item container whose name holds the station
//! pattern, opens it the way the game does (`ServerActorViewRemoteInventory`), waits for the
//! station's craftables to replicate, reads `GetMaximumAdditionalCrafting` (the count the
//! craft-X buttons use) with this payload's station-counts-player-resources hooks on and off,
//! then sends `ServerCraftItem`. On our servers the station alone reads 0 while the player's
//! own stacks cover the recipe, and the server's crafting half moves what the station lacks.
//! Proven shape: the Stage 51 bench `craft` step (same symbols, same order).
use core::ffi::c_void;
use std::time::Instant;

use crate::game::field::*;
use crate::ue::{FString, TArray, actor_location, pawn_of, read_fstring, sym};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

type GetWorld = unsafe extern "system" fn(usize) -> usize;
type StaticClass = unsafe extern "system" fn() -> usize;
type GetAllActors = unsafe extern "system" fn(usize, usize, *mut TArray<*mut c_void>);
type NameToString = unsafe extern "system" fn(usize, *mut FString);
type Free = unsafe extern "system" fn(usize);
type ViewRemote = unsafe extern "system" fn(*mut c_void, usize);
type CraftRpc = unsafe extern "system" fn(*mut c_void, usize, u64);
type MaxCraft = unsafe extern "system" fn(usize, usize, usize) -> i32;
type UseItem = unsafe extern "system" fn(*mut c_void, usize, u64);
type UseWith = unsafe extern "system" fn(*mut c_void, usize, u64, u64, i32);

const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_CONTAINER_CLASS: &str = "?StaticClass@APrimalStructureItemContainer@@SAPEAVUClass@@XZ";
const SYM_GET_ALL: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
const SYM_VIEW: &str = "?ServerActorViewRemoteInventory@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@@Z";
const SYM_CRAFT: &str = "?ServerCraftItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z";
const SYM_MAX_CRAFT: &str = "?GetMaximumAdditionalCrafting@UPrimalItem@@QEAAHPEAVUPrimalInventoryComponent@@PEAVAShooterPlayerController@@@Z";
const SYM_USE_WITH: &str = "?ServerRequestInventoryUseItemWithItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@1H@Z";
const SYM_FNAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_USE_ITEM: &str = "?ServerRequestInventoryUseItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z";

struct Fns {
    get_world: GetWorld,
    container_class: StaticClass,
    get_all: GetAllActors,
    name: NameToString,
    free: Free,
    view: ViewRemote,
    craft: CraftRpc,
    max_craft: MaxCraft,
    use_with: Option<UseWith>,
    use_item: Option<UseItem>,
}

fn fns() -> Option<Fns> {
    fn f<F: Copy>(name: &str) -> Option<F> {
        sym(name).and_then(GameFn::<F>::from_addr).map(GameFn::as_fn)
    }
    Some(Fns {
        get_world: f(SYM_GET_WORLD)?,
        container_class: f(SYM_CONTAINER_CLASS)?,
        get_all: f(SYM_GET_ALL)?,
        name: f(SYM_FNAME_TO_STRING)?,
        free: f(SYM_FREE)?,
        view: f(SYM_VIEW)?,
        craft: f(SYM_CRAFT)?,
        max_craft: f(SYM_MAX_CRAFT)?,
        use_with: f(SYM_USE_WITH),
        use_item: f(SYM_USE_ITEM),
    })
}

fn read<T: Copy>(addr: usize, off: usize) -> Option<T> {
    GamePtr::<()>::new(addr)?.read_at::<T>(off)
}

fn object_name(f: &Fns, obj: usize) -> String {
    let mut out = FString::empty();
    unsafe { (f.name)(obj + UObjectBase_Name, &mut out) };
    let s = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { (f.free)(out.data as usize) };
    }
    s
}

fn items(f: &Fns, inv: usize) -> Vec<usize> {
    let _ = f;
    let (Some(data), Some(num)) = (
        read::<usize>(inv, UPrimalInventoryComponent_InventoryItems),
        read::<i32>(inv, UPrimalInventoryComponent_InventoryItems + 8),
    ) else {
        return Vec::new();
    };
    (0..num.clamp(0, 4096) as usize)
        .filter_map(|i| read::<usize>(data, i * 8))
        .filter(|&it| GamePtr::<()>::new(it).is_some())
        .collect()
}

fn is_engram(item: usize) -> bool {
    read::<u32>(item, UPrimalItem_bIsEngram).is_some_and(|w| w & UPrimalItem_bIsEngram_MASK != 0)
}

fn my_inventory(pc: *mut c_void) -> usize {
    let pawn = pawn_of(pc) as usize;
    if pawn == 0 {
        return 0;
    }
    read::<usize>(pawn, APrimalCharacter_MyInventoryComponent).unwrap_or(0)
}

/// `name xquantity` of every non-engram stack, sorted; "empty" when none.
fn stock(f: &Fns, inv: usize) -> String {
    let mut parts: Vec<String> = items(f, inv)
        .into_iter()
        .filter(|&it| !is_engram(it))
        .map(|it| {
            format!(
                "{}x{}",
                object_name(f, it).trim_start_matches("PrimalItem").trim_start_matches('_'),
                read::<i32>(it, UPrimalItem_ItemQuantity).unwrap_or(0)
            )
        })
        .collect();
    parts.sort();
    if parts.is_empty() { "empty".into() } else { parts.join(" ") }
}

fn find_newest(f: &Fns, inv: usize, substr: &str) -> Option<(usize, String, u64)> {
    let want = substr.to_ascii_lowercase();
    items(f, inv)
        .into_iter()
        .rev()
        .find_map(|it| {
            let name = object_name(f, it);
            name.to_ascii_lowercase()
                .contains(&want)
                .then(|| (it, name, read::<u64>(it, UPrimalItem_ItemID).unwrap_or(0)))
        })
        .filter(|(_, _, id)| *id != 0)
}

/// `equip:<substr>`: use the newest matching inventory item (equips a weapon/tool).
pub fn equip_by_name(pc: *mut c_void, substr: &str) -> Result<String, String> {
    let Some(f) = fns() else { return Err("craft symbols missing from this build".into()) };
    let Some(use_item) = f.use_item else { return Err("ServerRequestInventoryUseItem not in this build's symbols".into()) };
    let inv = my_inventory(pc);
    if inv == 0 {
        return Err("player inventory not ready yet; try again in the world".into());
    }
    let Some((_, name, id)) = find_newest(&f, inv, substr) else {
        return Err(format!("no item matching {substr:?} in your inventory (give it first, e.g. `game console \"cheat GiveItem ...\"`)"));
    };
    unsafe { use_item(pc, inv, id) };
    crate::log(&format!("agent: equip {name}"));
    Ok(format!("equipped {name}"))
}

/// `attach-ammo:<ammo>:<weapon>`: drag the newest matching ammo stack onto the newest matching
/// weapon, the way the inventory's drop does (loads the weapon).
pub fn attach_ammo_by_name(pc: *mut c_void, ammo_sub: &str, weapon_sub: &str) -> Result<String, String> {
    let Some(f) = fns() else { return Err("craft symbols missing from this build".into()) };
    let Some(use_with) = f.use_with else { return Err("ServerRequestInventoryUseItemWithItem not in this build's symbols".into()) };
    let inv = my_inventory(pc);
    if inv == 0 {
        return Err("player inventory not ready yet; try again in the world".into());
    }
    let (Some((_, aname, aid)), Some((_, wname, wid))) = (find_newest(&f, inv, ammo_sub), find_newest(&f, inv, weapon_sub)) else {
        return Err(format!("could not find {ammo_sub:?} and {weapon_sub:?} in your inventory"));
    };
    unsafe { use_with(pc, inv, aid, wid, 0) };
    crate::log(&format!("agent: attach-ammo {aname} -> {wname}"));
    Ok(format!("attached {aname} onto {wname}"))
}

fn nearest_station(f: &Fns, pc: *mut c_void, pattern: &str) -> Option<(usize, String, usize, f32)> {
    let pawn_ptr = pawn_of(pc);
    let pawn = pawn_ptr as usize;
    let me = actor_location(pawn_ptr.cast_const())?;
    let world = unsafe { (f.get_world)(pawn) };
    GamePtr::<()>::new(world)?;
    let mut arr: TArray<*mut c_void> = TArray::empty();
    unsafe { (f.get_all)(world, (f.container_class)(), &mut arr) };
    let actors: Vec<usize> = if arr.data.is_null() || arr.num <= 0 {
        Vec::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts(arr.data, (arr.num as usize).min(1 << 20)) };
        slice.iter().map(|&a| a as usize).collect()
    };
    if !arr.data.is_null() {
        unsafe { (f.free)(arr.data.cast::<()>().addr()) };
    }
    let want = pattern.to_ascii_lowercase();
    actors
        .into_iter()
        .filter_map(|a| {
            let name = object_name(f, a);
            if !name.to_ascii_lowercase().contains(&want) {
                return None;
            }
            let at = actor_location(std::ptr::without_provenance::<c_void>(a))?;
            let d = ((at[0] - me[0]).powi(2) + (at[1] - me[1]).powi(2) + (at[2] - me[2]).powi(2)).sqrt();
            let inv = read::<usize>(a, APrimalStructureItemContainer_MyInventoryComponent).filter(|&i| GamePtr::<()>::new(i).is_some())?;
            Some((a, name, inv, d))
        })
        .filter(|(_, _, _, d)| *d <= 800.0)
        .min_by(|a, b| a.3.total_cmp(&b.3))
}

/// A craft in flight (agent pending): station opened, craftable not sent yet or sent and
/// waiting for the finished item to appear in the station.
pub struct CraftBegin {
    station_name: String,
    station_inv: usize,
    item_pat: String,
    opened_at: Instant,
    sent_at: Option<Instant>,
    combined: i32,
    station_alone: i32,
    item_name: String,
    player_before: String,
    station_before: String,
}

impl CraftBegin {
    pub fn summary(&self) -> String {
        format!("craft {} at {} (sent: {}, combined {}, station alone {})", self.item_name, self.station_name, self.sent_at.is_some(), self.combined, self.station_alone)
    }
}

/// Opens the nearest matching station like a player. Errors are plain words for the agent.
pub fn begin_craft(pc: *mut c_void, station_pat: &str, item_pat: &str) -> Result<CraftBegin, String> {
    let Some(f) = fns() else { return Err("craft symbols missing from this build".into()) };
    let Some((actor, name, station_inv, dist)) = nearest_station(&f, pc, station_pat) else {
        return Err(format!(
            "no '{station_pat}' station within 8 m of you (spawn one first, e.g. `game console \"cheat SpawnActor \\\"Blueprint'/Game/PrimalEarth/Structures/AnvilBench.AnvilBench'\\\" 300 0 0\"`)"
        ));
    };
    let _ = actor;
    crate::log(&format!("agent: craft opening {name} ({dist:.0} cm away) for {item_pat:?}"));
    unsafe { (f.view)(pc, station_inv) };
    Ok(CraftBegin {
        station_name: name,
        station_inv,
        item_pat: item_pat.to_string(),
        opened_at: Instant::now(),
        sent_at: None,
        combined: -1,
        station_alone: -1,
        item_name: String::new(),
        player_before: stock(&f, my_inventory(pc)),
        station_before: String::new(),
    })
}

pub enum CraftPoll {
    Pending,
    Done(String),
    Failed(String),
}

/// One poll of an in-flight craft (game thread, agent pending).
pub fn craft_poll(pc: *mut c_void, b: &mut CraftBegin) -> CraftPoll {
    let Some(f) = fns() else { return CraftPoll::Failed("craft symbols missing from this build".into()) };
    if b.sent_at.is_none() {
        let want = b.item_pat.to_ascii_lowercase();
        let Some(item) = items(&f, b.station_inv)
            .into_iter()
            .find(|&it| is_engram(it) && object_name(&f, it).to_ascii_lowercase().contains(&want))
        else {
            return if b.opened_at.elapsed().as_secs() >= 15 {
                CraftPoll::Failed(format!("no '{}' craftable in the {} (open it once yourself, or learn the engram: `game learn`, or `cheat GiveEngrams`)", b.item_pat, b.station_name))
            } else {
                CraftPoll::Pending
            };
        };
        b.item_name = object_name(&f, item);
        b.combined = unsafe { (f.max_craft)(item, b.station_inv, pc as usize) };
        let saved = crate::crafting::local_pc();
        crate::crafting::set_local_pc(None);
        b.station_alone = unsafe { (f.max_craft)(item, b.station_inv, pc as usize) };
        crate::crafting::set_local_pc(saved.filter(|&p| p != 0));
        b.player_before = stock(&f, my_inventory(pc));
        b.station_before = stock(&f, b.station_inv);
        crate::log(&format!(
            "agent: craft {}: can craft {} (station alone {}); station [{}] player [{}]",
            b.item_name, b.combined, b.station_alone, b.station_before, b.player_before
        ));
        if b.combined < 1 {
            return CraftPoll::Failed(format!(
                "can't craft {} yet (count {}: station alone {} with {} in the station, {} in your inventory); give yourself the recipe resources",
                b.item_pat, b.combined, b.station_alone, b.station_before, b.player_before
            ));
        }
        let id = read::<u64>(item, UPrimalItem_ItemID).unwrap_or(0);
        unsafe { (f.craft)(pc, b.station_inv, id) };
        b.sent_at = Some(Instant::now());
        crate::log("agent: craft sent ServerCraftItem");
        return CraftPoll::Pending;
    }
    let sent = b.sent_at.expect("checked above");
    let station_after = stock(&f, b.station_inv);
    let player_after = stock(&f, my_inventory(pc));
    let want = b.item_pat.to_ascii_lowercase();
    let crafted = items(&f, b.station_inv).into_iter().any(|it| {
        !is_engram(it)
            && object_name(&f, it).to_ascii_lowercase().contains(&want)
            && read::<i32>(it, UPrimalItem_ItemQuantity).unwrap_or(0) > 0
    });
    if crafted {
        return CraftPoll::Done(format!(
            "crafted {} at {}: can craft {} (station alone {}); station [{}] -> [{}]; player [{}] -> [{}]",
            b.item_name, b.station_name, b.combined, b.station_alone, b.station_before, station_after, b.player_before, player_after
        ));
    }
    if sent.elapsed().as_secs() >= 30 {
        return CraftPoll::Failed(format!(
            "craft of {} was sent (can craft {}, station alone {}) but no finished item appeared in the {} after 30 s; station [{}], player [{}]",
            b.item_name, b.combined, b.station_alone, b.station_name, station_after, player_after
        ));
    }
    CraftPoll::Pending
}
