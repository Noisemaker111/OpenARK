//! Client half of the Shrink Gate (server half and why: `crates/livemods/src/shrink_gate.rs`,
//! wire contract: `ark_contracts::shrink_gate`).
//!
//! - `shrink gate <level>|<points>`: names the Metal Dinosaur Gate item and structure "Shrink Gate"
//!   in this game's class defaults and shows its engram at that level and cost in this game's copy of
//!   `AShooterGameState::OverrideEngramEntries` (it replicates only at join, so a player already on
//!   the map when the server turned the gate on would otherwise see it hidden until they rejoin).
//! - `shrink reset` / `shrink set`: the survivors and tames the server shrank. Actor scale isn't
//!   replicated, so every 200 ms this sets the same world scale on our copies (they come back at
//!   their class scale whenever they leave and re-enter relevancy). A pawn dropped from the list
//!   gets the scale it had before we touched it, after 1 s (a `reset` and its `set` chunks can land
//!   in different frames). Riders and carried pawns are left to their attachment, as on the server.
//!
//! Runs only while the joined server speaks our channel.
use crate::game::field::{
    AActor_RootComponent, AShooterCharacter_LinkedPlayerDataID, AShooterGameState_OverrideEngramEntries,
    APrimalDinoCharacter_DinoID1, APrimalDinoCharacter_DinoID2, APrimalTargetableActor_DescriptiveName,
    FEngramEntryOverride_EngramHidden, FEngramEntryOverride_EngramIndex, FEngramEntryOverride_EngramLevelRequirement,
    FEngramEntryOverride_EngramPointsCost, UClass_ClassDefaultObject, UEngine_GameSingleton,
    UPrimalEngramEntry_BluePrintEntry, UPrimalGameData_EngramBlueprintEntries, UPrimalGlobals_PrimalGameData,
    UPrimalGlobals_PrimalGameDataOverride, UPrimalItem_DescriptiveNameBase, UPrimalItem_ItemDescription,
    UPrimalItem_StructureToBuild, USceneComponent_AttachParent, USceneComponent_RelativeScale3D, UWorld_GameState,
};
use crate::game::size::FEngramEntryOverride as OVERRIDE_SIZE;
use crate::ue::{OwnedFString, TArray, sym, wide};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;
use ark_contracts::shrink_gate::{DESCRIPTION, DISPLAY_NAME, PawnKey, ShrinkMsg, decode};
use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_GET_ALL_ACTORS: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
const SYM_SHOOTER_CHAR_CLASS: &str = "?StaticClass@AShooterCharacter@@SAPEAVUClass@@XZ";
const SYM_DINO_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_UCLASS_CLASS: &str = "?StaticClass@UClass@@SAPEAV1@XZ";
const SYM_FIND_OBJECT: &str = "?StaticFindObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W_N@Z";
const SYM_SET_SCALE: &str = "?SetActorScale3D@AActor@@QEAAXAEBVFVector@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
/// `StaticFindObject`'s `ANY_PACKAGE` (`(UObject*)-1`).
const ANY_PACKAGE: usize = usize::MAX;
const ITEM_CLASS_PATH: &str =
    "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Metal/PrimalItemStructure_MetalGate.PrimalItemStructure_MetalGate_C";

const APPLY_INTERVAL: Duration = Duration::from_millis(200);
const RESTORE_AFTER: Duration = Duration::from_secs(1);
const MAX_ARRAY: i32 = 100_000;

type Obj = GamePtr<c_void>;
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type GetAllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type FindObjectFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, bool) -> *mut c_void;
type SetScaleFn = unsafe extern "system" fn(*mut c_void, *const [f32; 3]);
type FreeFn = unsafe extern "system" fn(*mut c_void);

fn game_fn<F: Copy>(name: &str) -> Option<F> {
    GameFn::<F>::from_addr(sym(name)?).map(GameFn::as_fn)
}

/// A `TArray` header read by value.
#[repr(C)]
#[derive(Clone, Copy)]
struct RawArr {
    data: usize,
    num: i32,
    max: i32,
}

impl RawArr {
    /// Element `i` of `size` bytes, when the header is sane and `i` is in range.
    fn at(self, i: usize, size: usize) -> Option<GamePtr<u8>> {
        (self.num >= 0 && self.num <= MAX_ARRAY && self.max >= self.num && i < self.num as usize)
            .then(|| GamePtr::<u8>::new(self.data.checked_add(i.checked_mul(size)?)?))
            .flatten()
    }

    fn len(self) -> usize {
        usize::try_from(self.num.clamp(0, MAX_ARRAY)).unwrap_or(0)
    }
}

/// An `FString` header as the game lays it out (the buffer stays the game heap's).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawFString {
    data: usize,
    num: i32,
    max: i32,
}

#[derive(Default)]
struct State {
    gate: Option<(i32, i32)>,
    patched: bool,
    /// Pawns the server says are shrunk, and the world scale to show.
    list: HashMap<PawnKey, f32>,
    /// Pawns we scaled: their scale before we did, and when they left the list.
    touched: HashMap<PawnKey, (f32, Option<Instant>)>,
    last_apply: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// Forget everything on disconnect (the world, and every pawn in it, goes with it).
pub fn forget() {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// `arkmods shrink <arg>` from the server.
pub fn on_message(arg: &str) {
    let Some(msg) = decode(arg) else {
        crate::log(&format!("shrinkgate: bad message '{arg}'"));
        return;
    };
    with(|st| match msg {
        ShrinkMsg::Gate { level, points } => {
            if st.gate != Some((level, points)) {
                st.gate = Some((level, points));
                st.patched = false;
            }
        }
        ShrinkMsg::Reset => st.list.clear(),
        ShrinkMsg::Set(v) => st.list.extend(v),
    });
}

/// Game thread, every frame.
pub fn tick(pc: usize, speaks: bool) {
    let Some(pc) = Obj::new(pc).filter(|_| speaks) else { return };
    let now = Instant::now();
    with(|st| {
        if st.last_apply.is_some_and(|t| now.duration_since(t) < APPLY_INTERVAL) {
            return;
        }
        st.last_apply = Some(now);
        if let (Some((level, points)), false) = (st.gate, st.patched) {
            st.patched = patch_gate(pc, level, points);
        }
        if !st.list.is_empty() || !st.touched.is_empty() {
            apply_scales(pc, st, now);
        }
    });
}

/// The object a pointer field holds.
fn obj_at(base: Obj, off: usize) -> Option<Obj> {
    Obj::new(base.read_at::<usize>(off)?)
}

/// Replaces an `FString` field with game-heap text. The old buffer is left alone: it may be shared
/// with a copy the game already took, and it is a few bytes once per session.
fn set_fstring(obj: Obj, off: usize, text: &str) -> bool {
    let fs = OwnedFString::new(text).into_by_value();
    obj.write_at(off, RawFString { data: fs.data as usize, num: fs.num, max: fs.max })
}

fn world_of(pc: Obj) -> Option<Obj> {
    let get_world = game_fn::<GetWorldFn>(SYM_GET_WORLD)?;
    Obj::from_ptr(unsafe { get_world(pc.as_ptr()) })
}

pub(crate) fn primal_game_data() -> Option<Obj> {
    let engine = Obj::new(GamePtr::<usize>::new(sym(SYM_GENGINE)?)?.read_at::<usize>(0)?)?;
    let globals = obj_at(engine, UEngine_GameSingleton)?;
    obj_at(globals, UPrimalGlobals_PrimalGameDataOverride).or_else(|| obj_at(globals, UPrimalGlobals_PrimalGameData))
}

/// Renames the item and structure and shows the engram; true once done.
fn patch_gate(pc: Obj, level: i32, points: i32) -> bool {
    let (Some(find), Some(uclass)) = (game_fn::<FindObjectFn>(SYM_FIND_OBJECT), game_fn::<StaticClassFn>(SYM_UCLASS_CLASS)) else {
        return false;
    };
    let path = wide(ITEM_CLASS_PATH);
    let Some(item_cls) = Obj::from_ptr(unsafe { find(uclass(), usize_ptr(ANY_PACKAGE), path.as_ptr(), false) }) else {
        return false;
    };
    let Some(item_cdo) = obj_at(item_cls, UClass_ClassDefaultObject) else { return false };
    set_fstring(item_cdo, UPrimalItem_DescriptiveNameBase, DISPLAY_NAME);
    set_fstring(item_cdo, UPrimalItem_ItemDescription, DESCRIPTION);
    if let Some(structure_cdo) = obj_at(item_cdo, UPrimalItem_StructureToBuild).and_then(|c| obj_at(c, UClass_ClassDefaultObject)) {
        set_fstring(structure_cdo, APrimalTargetableActor_DescriptiveName, DISPLAY_NAME);
    }

    // The engram: its index in PrimalGameData's list, then this game's override entry for it.
    let Some(pgd) = primal_game_data() else { return false };
    let Some(entries) = pgd.read_at::<RawArr>(UPrimalGameData_EngramBlueprintEntries) else { return false };
    let word = std::mem::size_of::<usize>();
    let idx = (0..entries.len()).find(|&i| {
        entries
            .at(i, word)
            .and_then(|e| e.read_at::<usize>(0))
            .and_then(Obj::new)
            .and_then(|e| obj_at(e, UPrimalEngramEntry_BluePrintEntry))
            == Some(item_cls)
    });
    let Some(idx) = idx else {
        crate::log("shrinkgate: no engram crafts the Metal Dinosaur Gate here");
        return true;
    };
    let Some(gs) = world_of(pc).and_then(|w| obj_at(w, UWorld_GameState)) else { return false };
    let Some(arr) = gs.read_at::<RawArr>(AShooterGameState_OverrideEngramEntries) else { return false };
    let mut shown = false;
    for i in 0..arr.len() {
        let Some(e) = arr.at(i, OVERRIDE_SIZE) else { continue };
        if e.read_at::<i32>(FEngramEntryOverride_EngramIndex) != Some(idx as i32) {
            continue;
        }
        e.write_at(FEngramEntryOverride_EngramPointsCost, points);
        e.write_at(FEngramEntryOverride_EngramLevelRequirement, level);
        e.write_at(FEngramEntryOverride_EngramHidden, 0u8);
        shown = true;
    }
    crate::log(&format!(
        "shrinkgate: Shrink Gate named; engram {idx} {} (level {level}, {points} points)",
        if shown { "shown" } else { "had no override here (server decides)" }
    ));
    true
}

/// `usize` to the `UObject*` sentinel `StaticFindObject` expects, without a raw cast.
fn usize_ptr(v: usize) -> *mut c_void {
    std::ptr::without_provenance_mut(v)
}

fn key_of(actor: Obj, is_dino: bool) -> Option<PawnKey> {
    if is_dino {
        let id1 = actor.read_at::<u32>(APrimalDinoCharacter_DinoID1)?;
        let id2 = actor.read_at::<u32>(APrimalDinoCharacter_DinoID2)?;
        (id1 != 0 || id2 != 0).then(|| PawnKey::dino(id1, id2))
    } else {
        let id = actor.read_at::<u64>(AShooterCharacter_LinkedPlayerDataID)?;
        (id != 0).then_some(PawnKey::Player(id))
    }
}

struct ScaleFns {
    all: GetAllActorsFn,
    shooter: StaticClassFn,
    dino: StaticClassFn,
    set: SetScaleFn,
    free: FreeFn,
}

fn scale_fns() -> Option<ScaleFns> {
    Some(ScaleFns {
        all: game_fn(SYM_GET_ALL_ACTORS)?,
        shooter: game_fn(SYM_SHOOTER_CHAR_CLASS)?,
        dino: game_fn(SYM_DINO_CLASS)?,
        set: game_fn(SYM_SET_SCALE)?,
        free: game_fn(SYM_FREE)?,
    })
}

fn apply_scales(pc: Obj, st: &mut State, now: Instant) {
    let (Some(f), Some(world)) = (scale_fns(), world_of(pc)) else { return };
    // Pawns that just left the list start their restore clock.
    for (k, (_, gone)) in st.touched.iter_mut() {
        if st.list.contains_key(k) {
            *gone = None;
        } else if gone.is_none() {
            *gone = Some(now);
        }
    }
    for (cls, is_dino) in [(unsafe { (f.shooter)() }, false), (unsafe { (f.dino)() }, true)] {
        let Some(cls) = Obj::from_ptr(cls) else { continue };
        let mut arr = TArray::<*mut c_void>::empty();
        unsafe { (f.all)(world.as_mut_ptr(), cls.as_mut_ptr(), &mut arr) };
        let raw = RawArr { data: arr.data as usize, num: arr.num, max: arr.max };
        for i in 0..raw.len() {
            let Some(a) = raw.at(i, std::mem::size_of::<usize>()).and_then(|e| e.read_at::<usize>(0)).and_then(Obj::new) else {
                continue;
            };
            let Some(k) = key_of(a, is_dino) else { continue };
            let target = match (st.list.get(&k), st.touched.get(&k)) {
                (Some(&t), _) => t,
                (None, Some(&(own, Some(gone)))) if now.duration_since(gone) >= RESTORE_AFTER => own,
                _ => continue,
            };
            let Some(root) = obj_at(a, AActor_RootComponent) else { continue };
            if obj_at(root, USceneComponent_AttachParent).is_some() {
                continue;
            }
            let Some(cur) = root.read_at::<[f32; 3]>(USceneComponent_RelativeScale3D) else { continue };
            if (cur[2] - target).abs() <= target.abs() * 0.01 + 1e-4 {
                continue;
            }
            st.touched.entry(k).or_insert((if cur[2].is_finite() && cur[2] > 0.0 { cur[2] } else { 1.0 }, None));
            unsafe { (f.set)(a.as_mut_ptr(), &[target; 3]) };
            crate::log(&format!("shrinkgate: {} scale {:.4} -> {target:.4}", k.wire(), cur[2]));
        }
        if !arr.data.is_null() {
            unsafe { (f.free)(arr.data.cast()) };
        }
    }
    st.touched.retain(|k, (_, gone)| st.list.contains_key(k) || gone.is_some_and(|g| now.duration_since(g) < RESTORE_AFTER * 2));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_build_the_list_and_reset_clears_it() {
        forget();
        on_message("gate 75|35");
        on_message("reset");
        on_message("set p5=0.1000;d9=0.0500");
        on_message("set d10=0.1000");
        with(|st| {
            assert_eq!(st.gate, Some((75, 35)));
            assert!(!st.patched);
            assert_eq!(st.list.len(), 3);
            assert_eq!(st.list.get(&PawnKey::Dino(9)), Some(&0.05));
        });
        on_message("reset");
        with(|st| assert!(st.list.is_empty()));
        on_message("garbage here");
        forget();
        with(|st| assert!(st.gate.is_none() && st.list.is_empty()));
    }
}
