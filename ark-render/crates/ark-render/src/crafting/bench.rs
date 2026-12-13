//! `craft <station> <item>` bench step: crafts like a player at a station, on the real paths.
//!
//! Finds the nearest item container whose name holds `<station>`, opens it the way the game
//! does (`AShooterPlayerController::ServerActorViewRemoteInventory`), waits for the station's
//! craftables to arrive, and reads `UPrimalItem::GetMaximumAdditionalCrafting` (the count the
//! craft X / craft all buttons use) once with this module's hooks counting the player's
//! resources and once without. With at least one craftable it sends
//! `AShooterPlayerController::ServerCraftItem`, then logs both inventories again so the run
//! shows what moved and what the craft took.
use super::{LOCAL_PC, set_local_pc};
use crate::game::field::{
    AController_Pawn, APrimalCharacter_MyInventoryComponent, APrimalStructureItemContainer_MyInventoryComponent,
    UPrimalInventoryComponent_InventoryItems, UPrimalItem_ItemID, UPrimalItem_ItemQuantity, UPrimalItem_bIsEngram,
    UPrimalItem_bIsEngram_MASK,
};
use crate::ue::{FString, TArray, actor_location, read_fstring, sym};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Acquire;
use std::time::Instant;

type GetWorld = unsafe extern "system" fn(usize) -> usize;
type StaticClass = unsafe extern "system" fn() -> usize;
type GetAllActors = unsafe extern "system" fn(usize, usize, *mut TArray<usize>);
type NameToString = unsafe extern "system" fn(usize, *mut FString);
type Free = unsafe extern "system" fn(usize);
type ViewRemote = unsafe extern "system" fn(usize, usize);
type CraftRpc = unsafe extern "system" fn(usize, usize, u64);
type MaxCraft = unsafe extern "system" fn(usize, usize, usize) -> i32;

const SYMS: [&str; 8] = [
    "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ",
    "?StaticClass@APrimalStructureItemContainer@@SAPEAVUClass@@XZ",
    "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z",
    "?ToString@FName@@QEBAXAEAVFString@@@Z",
    "?Free@FMemory@@SAXPEAX@Z",
    "?ServerActorViewRemoteInventory@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@@Z",
    "?ServerCraftItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z",
    "?GetMaximumAdditionalCrafting@UPrimalItem@@QEAAHPEAVUPrimalInventoryComponent@@PEAVAShooterPlayerController@@@Z",
];

struct Fns {
    get_world: GetWorld,
    container_class: StaticClass,
    get_all: GetAllActors,
    name: NameToString,
    free: Free,
    view: ViewRemote,
    craft: CraftRpc,
    max_craft: MaxCraft,
}

fn fns() -> Option<Fns> {
    fn f<F: Copy>(name: &str) -> Option<F> {
        sym(name).and_then(GameFn::<F>::from_addr).map(GameFn::as_fn)
    }
    Some(Fns {
        get_world: f(SYMS[0])?,
        container_class: f(SYMS[1])?,
        get_all: f(SYMS[2])?,
        name: f(SYMS[3])?,
        free: f(SYMS[4])?,
        view: f(SYMS[5])?,
        craft: f(SYMS[6])?,
        max_craft: f(SYMS[7])?,
    })
}

pub enum Tick {
    Pending,
    Done,
    Failed(String),
}

enum Phase {
    Opened { station: usize, at: Instant },
    Crafted { station: usize, at: Instant },
}

/// The step's phase and the `elapsed` it last saw (a smaller one means a new step started).
static PHASE: Mutex<(Option<Phase>, f64)> = Mutex::new((None, 0.0));

fn say(msg: &str) {
    crate::log(&format!("bench: craft: {msg}"));
    crate::diag::event("bench", &format!("craft: {msg}"), "");
}

fn read<T: Copy>(addr: usize, off: usize) -> Option<T> {
    GamePtr::<()>::new(addr)?.read_at::<T>(off)
}

fn object_name(f: &Fns, obj: usize) -> String {
    let mut out = FString::empty();
    unsafe { (f.name)(obj + 0x18, &mut out) };
    let s = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { (f.free)(out.data as usize) };
    }
    s
}

fn items(inv: usize) -> Vec<usize> {
    let (Some(data), Some(num)) = (read::<usize>(inv, UPrimalInventoryComponent_InventoryItems), read::<i32>(inv, UPrimalInventoryComponent_InventoryItems + 8))
    else {
        return Vec::new();
    };
    (0..num.clamp(0, 4096) as usize).filter_map(|i| read::<usize>(data, i * 8)).filter(|&it| GamePtr::<()>::new(it).is_some()).collect()
}

fn is_engram(item: usize) -> bool {
    read::<u32>(item, UPrimalItem_bIsEngram).is_some_and(|w| w & UPrimalItem_bIsEngram_MASK != 0)
}

/// `name x quantity` of every non-engram stack, for the log.
fn stock(f: &Fns, inv: usize) -> String {
    let mut parts: Vec<String> = items(inv)
        .into_iter()
        .filter(|&it| !is_engram(it))
        .map(|it| format!("{}x{}", object_name(f, it).trim_start_matches("PrimalItem").trim_start_matches('_'), read::<i32>(it, UPrimalItem_ItemQuantity).unwrap_or(0)))
        .collect();
    parts.sort();
    if parts.is_empty() { "empty".into() } else { parts.join(" ") }
}

fn my_inventory(pc: usize) -> usize {
    read::<usize>(pc, AController_Pawn).and_then(|p| read::<usize>(p, APrimalCharacter_MyInventoryComponent)).unwrap_or(0)
}

fn nearest_station(f: &Fns, pc: usize, pattern: &str) -> Option<(usize, String, f32)> {
    let pawn = read::<usize>(pc, AController_Pawn)?;
    let me = actor_location(pawn as *const core::ffi::c_void)?;
    let world = unsafe { (f.get_world)(pawn) };
    GamePtr::<()>::new(world)?;
    let mut arr = TArray::<usize>::empty();
    unsafe { (f.get_all)(world, (f.container_class)(), &mut arr) };
    let actors: Vec<usize> = (0..arr.num.clamp(0, 1 << 20) as usize).filter_map(|i| read::<usize>(arr.data as usize, i * 8)).collect();
    if !arr.data.is_null() {
        unsafe { (f.free)(arr.data as usize) };
    }
    let want = pattern.to_ascii_lowercase();
    actors
        .into_iter()
        .filter_map(|a| {
            let name = object_name(f, a);
            if !name.to_ascii_lowercase().contains(&want) {
                return None;
            }
            let at = actor_location(a as *const core::ffi::c_void)?;
            let d = ((at[0] - me[0]).powi(2) + (at[1] - me[1]).powi(2) + (at[2] - me[2]).powi(2)).sqrt();
            Some((a, name, d))
        })
        .min_by(|a, b| a.2.total_cmp(&b.2))
}

/// One game tick of the step; `elapsed` is seconds since the step started.
pub fn tick(pc: usize, station_pat: &str, item_pat: &str, elapsed: f64) -> Tick {
    let Some(f) = fns() else { return Tick::Failed("craft: a symbol is missing from the PDB".into()) };
    let mut g = PHASE.lock().unwrap_or_else(|e| e.into_inner());
    if elapsed < g.1 {
        g.0 = None;
    }
    g.1 = elapsed;
    let phase = &mut g.0;
    match *phase {
        None => {
            let Some((actor, name, d)) = nearest_station(&f, pc, station_pat) else {
                return if elapsed > 10.0 { Tick::Failed(format!("craft: no '{station_pat}' container near the player")) } else { Tick::Pending };
            };
            let Some(station) = read::<usize>(actor, APrimalStructureItemContainer_MyInventoryComponent).filter(|&i| GamePtr::<()>::new(i).is_some()) else {
                return Tick::Failed(format!("craft: {name} has no inventory"));
            };
            say(&format!("opening {name} ({:.0} cm away)", d));
            unsafe { (f.view)(pc, station) };
            *phase = Some(Phase::Opened { station, at: Instant::now() });
            Tick::Pending
        }
        Some(Phase::Opened { station, at }) => {
            let want = item_pat.to_ascii_lowercase();
            let Some(item) = items(station).into_iter().find(|&it| is_engram(it) && object_name(&f, it).to_ascii_lowercase().contains(&want)) else {
                return if at.elapsed().as_secs() >= 15 { Tick::Failed(format!("craft: no '{item_pat}' craftable in the station")) } else { Tick::Pending };
            };
            let combined = unsafe { (f.max_craft)(item, station, pc) };
            let saved = LOCAL_PC.load(Acquire);
            set_local_pc(None);
            let station_only = unsafe { (f.max_craft)(item, station, pc) };
            set_local_pc(Some(saved).filter(|&p| p != 0));
            say(&format!(
                "{}: can craft {combined} (station alone {station_only}); station [{}] player [{}]",
                object_name(&f, item),
                stock(&f, station),
                stock(&f, my_inventory(pc))
            ));
            if combined < 1 {
                return Tick::Failed(format!("craft: can't craft {item_pat} (count {combined})"));
            }
            let id = read::<u64>(item, UPrimalItem_ItemID).unwrap_or(0);
            unsafe { (f.craft)(pc, station, id) };
            say("sent ServerCraftItem");
            *phase = Some(Phase::Crafted { station, at: Instant::now() });
            Tick::Pending
        }
        Some(Phase::Crafted { station, at }) => {
            if at.elapsed().as_secs() < 4 {
                return Tick::Pending;
            }
            say(&format!("after: station [{}] player [{}]", stock(&f, station), stock(&f, my_inventory(pc))));
            *phase = None;
            Tick::Done
        }
    }
}
