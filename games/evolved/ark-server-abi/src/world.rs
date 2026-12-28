//! Shared UWorld/ULevel traversal, actor transforms, socket bone lookup, CallFunctionByNameWithArguments, and live mod mounting.
//! Structure use indices (201 demolish, 202 repair, 203 pickup) and "StructureID changes on every
//! load" live in `crate::structures` (not Linux-only, so their tests run on every PC).
use crate::offsets::{
    ACTIVE_MODS, ACTOR_ROOT_COMPONENT, CALL_BY_NAME, CALL_BY_NAME_PROLOGUE, CLASS_CDO, DESTROY_ACTOR, EXE_END,
    FCLASS_REMAPPING_SIZE, FIELD_NEXT, FMEMORY_FREE, FMEMORY_FREE_PROLOGUE, FMODINFO_SIZE, FNAME_INIT_ANSI,
    FNAME_INIT_ANSI_PROLOGUE, FORCE_GC_ADDR, FORCE_GC_PROLOGUE, GENGINE, GET_GAME_WORLD, GET_GAME_WORLD_PROLOGUE,
    GWARN, LEVEL_ACTORS, LOAD_GAME_MODS,
    LOAD_GAME_MODS_PROLOGUE, LOAD_INSTALLED_MODS, LOAD_INSTALLED_MODS_PROLOGUE, OBJ_CLASS, OBJ_NAME, OBJ_OUTER,
    PGD_REMAP_ITEMS, PRIMAL_INV_REMOVE_ITEM, PRIMAL_INV_REMOVE_ITEM_PROLOGUE, PRIMAL_ITEM_ADD_NEW_ITEM,
    PRIMAL_ITEM_ADD_NEW_ITEM_PROLOGUE, PRIMAL_ITEM_ID, PROP_OFFSET, SCENE_COMP_CUSTOM_LOC_BYTE, SCENE_COMP_LOC,
    SET_MODS, SET_MODS_PROLOGUE, SLOT_CONVERT_IDS, SLOT_LOAD_GAME_MODS, SLOT_POST_LOADED_MODS,
    SLOT_PRIMAL_BUFF_DEACTIVATE, SLOT_PROCESS_EVENT, SPAWN_ACTOR, STATIC_FIND_OBJECT, STATIC_LOAD_CLASS,
    STEAM_CONVERT_IDS, STRUCT_CHILDREN, STRUCT_SUPER, SUBSYSTEM_GET, SUBSYSTEM_GET_PROLOGUE, SUBSYSTEM_WORKSHOP,
    TELEPORT_TO, UPDATE_PUBLISHED_SESSION, UPDATE_PUBLISHED_SESSION_PROLOGUE, WORLD_GC_FULL_PURGE_OFF,
    WORLD_GC_TIMER_OFF, WORLD_LEVELS, WORLD_PERSISTENT_LEVEL, WORLD_TIME_SECONDS, prologue_ok,
};
use crate::reflect;
use crate::ue::{
    FActorSpawnParameters, FRotator, FVector, SharedPtr, TArray, is_canonical_ptr, is_valid_uobj, read_tarray, to_wide,
};
use std::ffi::{CString, c_char};
use std::time::Instant;

/// Active `UWorld*` (`EWorldType::Game`) via `UGameEngine::GetGameWorld`.
pub fn game_world() -> usize {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe { prologue_ok(GET_GAME_WORLD, GET_GAME_WORLD_PROLOGUE) });
    if !ok {
        return 0;
    }
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let get_world: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(GET_GAME_WORLD) };
    get_world(engine)
}

/// Players connected to the game world (`UNetDriver::ClientConnections.Num`); 0 without a world or
/// net driver.
pub fn connected_clients() -> usize {
    use crate::offsets::{NET_DRIVER_CLIENTS_NUM, WORLD_NET_DRIVER};
    let world = game_world();
    if world < 0x10000 {
        return 0;
    }
    let nd = unsafe { *((world + WORLD_NET_DRIVER) as *const usize) };
    if nd < 0x10000 {
        return 0;
    }
    usize::try_from(unsafe { *((nd + NET_DRIVER_CLIENTS_NUM) as *const i32) }).unwrap_or(0)
}

/// Live `UNetDriver` timeout fields reflected by property name from the running server's `UWorld::NetDriver`.
#[derive(Clone, Debug, PartialEq)]
pub struct NetDriverTimeouts {
    pub driver: usize,
    pub driver_class: String,
    pub initial_offset: usize,
    pub connection_offset: usize,
    pub initial_connect_timeout: f32,
    pub connection_timeout: f32,
}

/// Active `UWorld::NetDriver` pointer for the game world, or 0 when unavailable.
pub fn active_net_driver() -> usize {
    use crate::offsets::{PROP_NET_DRIVER, WORLD_NET_DRIVER};
    let world = game_world();
    if world < 0x10000 {
        return 0;
    }
    let driver = reflect::get::<usize>(world, PROP_NET_DRIVER)
        .filter(|&d| d >= 0x10000)
        .unwrap_or_else(|| unsafe { *((world + WORLD_NET_DRIVER) as *const usize) });
    if driver >= 0x10000 && unsafe { is_valid_uobj(driver) } { driver } else { 0 }
}

/// Reads `UNetDriver::InitialConnectTimeout` and `UNetDriver::ConnectionTimeout` via UE4 UProperty reflection.
pub fn read_net_driver_timeouts(driver: usize) -> Option<NetDriverTimeouts> {
    use crate::offsets::{PROP_CONNECTION_TIMEOUT, PROP_INITIAL_CONNECT_TIMEOUT};
    if driver < 0x10000 || !unsafe { is_valid_uobj(driver) } {
        return None;
    }
    let initial_offset = reflect::offset(driver, PROP_INITIAL_CONNECT_TIMEOUT)?;
    let connection_offset = reflect::offset(driver, PROP_CONNECTION_TIMEOUT)?;
    let initial_connect_timeout = reflect::get::<f32>(driver, PROP_INITIAL_CONNECT_TIMEOUT)?;
    let connection_timeout = reflect::get::<f32>(driver, PROP_CONNECTION_TIMEOUT)?;
    Some(NetDriverTimeouts {
        driver,
        driver_class: reflect::class_name(driver),
        initial_offset,
        connection_offset,
        initial_connect_timeout,
        connection_timeout,
    })
}

/// Updates `UNetDriver::InitialConnectTimeout` and `UNetDriver::ConnectionTimeout` in place via
/// reflection and returns the freshly read-back values from memory.
pub fn write_net_driver_timeouts(driver: usize, initial: f32, connection: f32) -> Option<NetDriverTimeouts> {
    use crate::offsets::{PROP_CONNECTION_TIMEOUT, PROP_INITIAL_CONNECT_TIMEOUT};
    if driver < 0x10000 || !unsafe { is_valid_uobj(driver) } {
        return None;
    }
    if !reflect::set::<f32>(driver, PROP_INITIAL_CONNECT_TIMEOUT, initial) {
        return None;
    }
    if !reflect::set::<f32>(driver, PROP_CONNECTION_TIMEOUT, connection) {
        return None;
    }
    read_net_driver_timeouts(driver)
}

pub fn root_uobject_class() -> usize {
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

pub fn active_primal_game_data() -> usize {
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let Some(singleton) = reflect::get::<usize>(engine, "GameSingleton").filter(|&s| s != 0) else {
        return 0;
    };
    reflect::get::<usize>(singleton, "PrimalGameDataOverride")
        .filter(|&p| p != 0)
        .or_else(|| reflect::get::<usize>(singleton, "PrimalGameData").filter(|&p| p != 0))
        .unwrap_or(0)
}

pub fn world_levels(world: usize) -> Option<(*const usize, usize)> {
    if world < 0x10000 {
        return None;
    }
    let (data, num) = unsafe { read_tarray(world + WORLD_LEVELS) };
    if data.is_null() || num == 0 {
        return None;
    }
    Some((data as *const usize, num))
}

pub fn for_each_actor_while(world: usize, mut f: impl FnMut(usize) -> bool) {
    let Some((levels, lnum)) = world_levels(world) else { return };
    for li in 0..lnum {
        let level = unsafe { *levels.add(li) };
        if level < 0x10000 {
            continue;
        }
        let (adata, anum) = unsafe { read_tarray(level + LEVEL_ACTORS) };
        if adata.is_null() {
            continue;
        }
        let actors = adata as *const usize;
        for ai in 0..anum {
            let a = unsafe { *actors.add(ai) };
            if a >= 0x10000 && !f(a) {
                return;
            }
        }
    }
}

pub fn for_each_actor(world: usize, mut f: impl FnMut(usize)) {
    for_each_actor_while(world, |a| {
        f(a);
        true
    });
}

/// Visits at most `budget` actors starting at `cursor` (`(level index, actor index)`) and returns
/// where to resume, or `None` once every level has been walked. Lets a periodic scan spread one
/// full pass over several ticks instead of costing a single frame the whole walk.
pub fn for_each_actor_slice(
    world: usize,
    cursor: (usize, usize),
    budget: usize,
    mut f: impl FnMut(usize),
) -> Option<(usize, usize)> {
    let (levels, lnum) = world_levels(world)?;
    let (mut li, mut ai) = cursor;
    let mut left = budget.max(1);
    while li < lnum {
        let level = unsafe { *levels.add(li) };
        let (adata, anum) = if level >= 0x10000 { unsafe { read_tarray(level + LEVEL_ACTORS) } } else { (std::ptr::null(), 0) };
        if !adata.is_null() {
            let actors = adata as *const usize;
            while ai < anum {
                if left == 0 {
                    return Some((li, ai));
                }
                let a = unsafe { *actors.add(ai) };
                ai += 1;
                left -= 1;
                if a >= 0x10000 {
                    f(a);
                }
            }
        }
        li += 1;
        ai = 0;
    }
    None
}

pub fn collect_valid_actors(world: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(4096);
    for_each_actor(world, |a| {
        if unsafe { is_valid_uobj(a) } {
            out.push(a);
        }
    });
    out
}

/// Returns `(persistent_world_settings, world_settings_class)` from `PersistentLevel->Actors[0]`.
///
/// # Safety
/// `world` is a live `UWorld*` (or below 0x10000, which returns `(0, 0)`); runs on the game thread.
#[inline]
pub unsafe fn persistent_world_settings(world: usize) -> (usize, usize) {
    if world < 0x10000 {
        return (0, 0);
    }
    let plevel = unsafe { *((world + WORLD_PERSISTENT_LEVEL) as *const usize) };
    if plevel < 0x10000 {
        return (0, 0);
    }
    let (adata, anum) = unsafe { read_tarray(plevel + LEVEL_ACTORS) };
    if adata.is_null() || anum == 0 {
        return (0, 0);
    }
    let pws = unsafe { *(adata as *const usize) };
    if pws < 0x10000 {
        return (0, 0);
    }
    let cls = unsafe { *((pws + OBJ_CLASS) as *const usize) };
    (pws, cls)
}

/// Virtual `AActor::GetWorld()` (Linux vtable +0x110).
///
/// # Safety
/// `actor` is a live `AActor*` or an address `is_valid_uobj` rejects; runs on the game thread.
pub unsafe fn get_world_from_actor(actor: usize) -> usize {
    if !unsafe { is_valid_uobj(actor) } {
        return 0;
    }
    let vt = unsafe { *(actor as *const *const usize) };
    if vt.is_null() {
        return 0;
    }
    let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*vt.byte_add(0x110)) };
    f(actor)
}

/// Fast direct read of `AActor::RootComponent`'s world location, returning `None` when the
/// component computes a custom location (`+0x100` bit 0).
#[inline]
pub fn actor_root_location(actor: usize) -> Option<FVector> {
    if actor < 0x10000 {
        return None;
    }
    let root = unsafe { *((actor + ACTOR_ROOT_COMPONENT) as *const usize) };
    if root < 0x10000 || (unsafe { *((root + SCENE_COMP_CUSTOM_LOC_BYTE) as *const u8) } & 1) != 0 {
        return None;
    }
    Some(unsafe { *((root + SCENE_COMP_LOC) as *const FVector) })
}

/// Reflected root component `RelativeLocation` and `RelativeRotation.Yaw`.
pub fn actor_location_yaw(actor: usize) -> Option<([f32; 3], f32)> {
    let root = reflect::get::<usize>(actor, "RootComponent").filter(|&r| r != 0)?;
    let at = reflect::get::<[f32; 3]>(root, "RelativeLocation")?;
    let rot = reflect::get::<[f32; 3]>(root, "RelativeRotation")?;
    Some((at, rot[1]))
}

pub fn actor_location_arr(actor: usize) -> Option<[f32; 3]> {
    let root = reflect::get::<usize>(actor, "RootComponent").filter(|&r| r != 0)?;
    reflect::get::<[f32; 3]>(root, "RelativeLocation")
}

/// Invokes `UObject::CallFunctionByNameWithArguments` on `obj` (game thread).
pub fn call_by_name(obj: usize, cmd: &str) -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe { prologue_ok(CALL_BY_NAME, CALL_BY_NAME_PROLOGUE) });
    if !ok || obj < 0x10000 {
        return false;
    }
    let call: extern "C" fn(usize, *const u32, usize, usize, bool) -> bool = unsafe { std::mem::transmute(CALL_BY_NAME) };
    let wide = to_wide(cmd);
    let gwarn = unsafe { *(GWARN as *const usize) };
    call(obj, wide.as_ptr(), gwarn, 0, true)
}

pub fn find_object(path: &str) -> usize {
    find_object_in(0, path)
}

/// `StaticFindObject`: `name` inside `outer`, or in any package when `outer` is `usize::MAX`.
pub fn find_object_in(outer: usize, name: &str) -> usize {
    let base = root_uobject_class();
    if base == 0 {
        return 0;
    }
    let find: extern "C" fn(usize, usize, *const u32, bool) -> usize = unsafe { std::mem::transmute(STATIC_FIND_OBJECT) };
    let wide = to_wide(name);
    find(base, outer, wide.as_ptr(), false)
}

pub fn find_shooter_class(name: &str) -> usize {
    find_object(&format!("/Script/ShooterGame.{name}"))
}

pub fn load_class(path: &str) -> Result<usize, String> {
    let base = root_uobject_class();
    if base == 0 {
        return Err("UObject::StaticClass not available".into());
    }
    let wide = to_wide(path);
    let f: extern "C" fn(usize, usize, *const u32, *const u32, u32, usize) -> usize =
        unsafe { std::mem::transmute(STATIC_LOAD_CLASS) };
    let cls = f(base, 0, wide.as_ptr(), std::ptr::null(), 0, 0);
    if cls == 0 { Err(format!("StaticLoadClass returned null for '{path}'")) } else { Ok(cls) }
}

pub fn find_function(class: usize, name: &str) -> usize {
    let mut f = unsafe { *((class + STRUCT_CHILDREN) as *const usize) };
    for _ in 0..4096 {
        if f < 0x10000 {
            return 0;
        }
        if reflect::fname_eq_ascii(unsafe { *((f + OBJ_NAME) as *const i32) }, name.as_bytes())
            && reflect::class_name(f) == "Function"
        {
            return f;
        }
        f = unsafe { *((f + FIELD_NEXT) as *const usize) };
    }
    0
}

/// A native call's arguments, copied out of its `FFrame` so it can run again later through
/// `replay`. `params` is u64-aligned like the engine's own parameter buffers.
pub struct CapturedCall {
    pub func: usize,
    pub params: Vec<u64>,
}

/// Property classes that copy byte-for-byte (no heap memory, nothing to construct).
const PLAIN_PROPS: &[&str] = &["FloatProperty", "DoubleProperty", "IntProperty", "UInt32Property", "ByteProperty", "BoolProperty"];
/// Plain-data structs an RPC passes (vectors and rotators, quantized or not).
const PLAIN_STRUCTS: &[&str] = &["Vector", "Vector_NetQuantize", "Vector_NetQuantize10", "Vector_NetQuantize100", "Vector_NetQuantizeNormal", "Rotator"];

/// Copies the arguments of the native `UFunction` running in `stack` (an exec thunk's `FFrame`,
/// called through `ProcessEvent`, so `Code` is null and `Locals` is the parameter buffer). `None`
/// for a call with a `TArray`, `FString` or object argument: those need the engine to copy.
pub fn capture_call(stack: usize) -> Option<CapturedCall> {
    use crate::offsets::{FRAME_CODE, FRAME_LOCALS, FRAME_NODE, PROP_ARRAY_DIM, PROP_ELEM_SIZE, PROP_LINK_NEXT, STRUCT_PROPERTY_LINK, STRUCT_PROP_STRUCT};
    if stack < 0x10000 || unsafe { *((stack + FRAME_CODE) as *const usize) } != 0 {
        return None;
    }
    let func = unsafe { *((stack + FRAME_NODE) as *const usize) };
    let locals = unsafe { *((stack + FRAME_LOCALS) as *const usize) };
    if func < 0x10000 {
        return None;
    }
    let mut size = 0usize;
    let mut p = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..64 {
        if p < 0x10000 {
            break;
        }
        let class = reflect::class_name(p);
        let plain = PLAIN_PROPS.contains(&class.as_str())
            || (class == "StructProperty" && PLAIN_STRUCTS.contains(&reflect::obj_name(unsafe { *((p + STRUCT_PROP_STRUCT) as *const usize) }).as_str()));
        if !plain {
            return None;
        }
        let off = unsafe { *((p + PROP_OFFSET) as *const i32) } as usize;
        let elem = unsafe { *((p + PROP_ELEM_SIZE) as *const i32) } as usize;
        let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) }.max(1) as usize;
        size = size.max(off + elem * dim);
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    if size > 0 && locals < 0x10000 {
        return None;
    }
    let mut params = vec![0u64; size.div_ceil(8).max(1)];
    unsafe { std::ptr::copy_nonoverlapping(locals as *const u8, params.as_mut_ptr() as *mut u8, size) };
    Some(CapturedCall { func, params })
}

/// Runs a captured call on `obj` again through `UObject::ProcessEvent` (game thread). Parameters
/// are copied, so the capture can be replayed more than once.
pub fn replay(obj: usize, call: &CapturedCall) {
    if obj < 0x10000 {
        return;
    }
    let mut params = call.params.clone();
    let vt = unsafe { *(obj as *const *const usize) };
    let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
    process(obj, call.func, params.as_mut_ptr() as usize);
}

/// A bone's world position in the server's pose of `creature` via `USceneComponent::GetSocketLocation`.
pub fn bone_world(creature: usize, bone: &str) -> Option<[f32; 3]> {
    let mesh = reflect::get::<usize>(creature, "Mesh").filter(|&m| m != 0)?;
    let name = CString::new(bone).ok().filter(|_| bone != "None")?;
    let mut func = 0;
    let mut cls = unsafe { *((mesh + OBJ_CLASS) as *const usize) };
    for _ in 0..32 {
        if cls == 0 || func != 0 {
            break;
        }
        func = find_function(cls, "GetSocketLocation");
        cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
    }
    if func == 0 {
        return None;
    }
    let (arg, ret) = (reflect::property(func, "InSocketName"), reflect::property(func, "ReturnValue"));
    if arg == 0 || ret == 0 {
        return None;
    }
    // u64-aligned buffer so the returned FVector is properly aligned.
    let mut params = [0u64; 8];
    let base = params.as_mut_ptr() as usize;
    let off = |p: usize| unsafe { *((p + PROP_OFFSET) as *const i32) } as usize;
    let init: extern "C" fn(*mut [i32; 2], *const c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
    init((base + off(arg)) as *mut [i32; 2], name.as_ptr(), 0, 1);
    let vt = unsafe { *(mesh as *const *const usize) };
    let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
    process(mesh, func, base);
    Some(unsafe { *((base + off(ret)) as *const [f32; 3]) })
}

pub fn clean_container_name(zone: usize) -> String {
    let Some(cls) = reflect::get::<usize>(zone, "NPCSpawnEntriesContainerObject").filter(|&c| c != 0) else {
        return String::new();
    };
    let raw = reflect::obj_name(cls);
    let trimmed = raw
        .strip_prefix("DinoSpawnEntries_")
        .or_else(|| raw.strip_prefix("DinoSpawnEntries"))
        .unwrap_or(&raw);
    trimmed.strip_suffix("_C").unwrap_or(trimmed).to_string()
}

/// Active Workshop mod IDs in load order (`FPackageName::ActiveMods`).
pub fn active_mod_ids() -> Vec<u64> {
    let a = unsafe { &*(ACTIVE_MODS as *const TArray<u8>) };
    if a.data.is_null() || a.num <= 0 {
        return Vec::new();
    }
    (0..a.num as usize)
        .map(|i| unsafe { *(a.data.add(i * FMODINFO_SIZE) as *const u64) })
        .collect()
}

/// `FModInfo::GUID` (`FGuid` A, B, C, D) offset; same layout as the client PDB's `FModInfo`
/// (Id +0x0, Title FString +0x8, Version u8 +0x18, GUID +0x1c, ModType +0x2c; 0x30 bytes).
const FMODINFO_GUID: usize = 0x1c;

/// Active Workshop mods in load order with their `FModInfo::GUID`, the value ARK prints after
/// the id in `MOD<n>_s` (`<id>:<A><B><C><D>` as `%08X`, the `.mod` file's `GUID` string).
pub fn active_mod_guids() -> Vec<(u64, [u32; 4])> {
    let a = unsafe { &*(ACTIVE_MODS as *const TArray<u8>) };
    if a.data.is_null() || a.num <= 0 {
        return Vec::new();
    }
    (0..a.num as usize)
        .map(|i| {
            let at = unsafe { a.data.add(i * FMODINFO_SIZE) };
            let id = unsafe { *(at as *const u64) };
            let guid = std::array::from_fn(|k| unsafe { *(at.add(FMODINFO_GUID + k * 4) as *const u32) });
            (id, guid)
        })
        .collect()
}

fn mount_prologues_match() -> bool {
    const CHECKS: [(usize, &[u8]); 6] = [
        (LOAD_INSTALLED_MODS, LOAD_INSTALLED_MODS_PROLOGUE),
        (SUBSYSTEM_GET, SUBSYSTEM_GET_PROLOGUE),
        (SET_MODS, SET_MODS_PROLOGUE),
        (FMEMORY_FREE, FMEMORY_FREE_PROLOGUE),
        (LOAD_GAME_MODS, LOAD_GAME_MODS_PROLOGUE),
        (FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE),
    ];
    CHECKS.iter().all(|&(at, bytes)| unsafe { prologue_ok(at, bytes) })
}

fn free_mod_infos(mods: &mut TArray<u8>, free: extern "C" fn(usize)) {
    for i in 0..mods.num.max(0) as usize {
        let title = unsafe { *(mods.data.add(i * FMODINFO_SIZE + 8) as *const usize) };
        if title != 0 {
            free(title);
        }
    }
    if !mods.data.is_null() {
        free(mods.data as usize);
    }
    *mods = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
}

/// Live-mounts `wanted` (every mod in load order) via `ConvertIdsToModInfos` + `SetMods` +
/// `UShooterEngine::LoadGameMods` + `PostLoadedMods`. Game thread only; returns elapsed ms.
pub fn mount_mods(wanted: &[u64], always_rescan: bool) -> Result<f64, String> {
    if !mount_prologues_match() {
        return Err("another server build: the mod functions' first bytes don't match".into());
    }
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return Err("no engine yet".into());
    }
    let evt = unsafe { *(engine as *const usize) };
    if unsafe { *((evt + SLOT_LOAD_GAME_MODS) as *const usize) } != LOAD_GAME_MODS {
        return Err("the engine's vtable doesn't hold UShooterEngine::LoadGameMods where expected".into());
    }
    let started = Instant::now();
    let get: extern "C" fn(*mut SharedPtr, *const u64) = unsafe { std::mem::transmute(SUBSYSTEM_GET) };
    let fname_init: extern "C" fn(*mut u64, *const c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
    let set_mods: extern "C" fn(*const TArray<u8>) = unsafe { std::mem::transmute(SET_MODS) };
    let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };

    // Ask for "Steam" directly: DefaultPlatformService is SteamEOSComposite, whose wrapper
    // vtable hides FOnlineSubsystemSteam::ConvertIdsToModInfos and FSteamWorkshop.
    let mut steam_name = 0u64;
    fname_init(&mut steam_name, c"Steam".as_ptr(), 1, 1);
    let mut sub = SharedPtr { obj: 0, rc: std::ptr::null_mut() };
    get(&mut sub, &steam_name);
    if sub.obj == 0 {
        let none = 0u64;
        get(&mut sub, &none);
    }
    if sub.obj == 0 {
        return Err("no online subsystem".into());
    }
    let ids = TArray { data: wanted.as_ptr() as *mut u64, num: wanted.len() as i32, max: wanted.len() as i32 };
    let mut mods: TArray<u8> = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
    let convert: extern "C" fn(usize, *const TArray<u64>, *mut TArray<u8>) =
        unsafe { std::mem::transmute(*((*(sub.obj as *const usize)) as *const usize).byte_add(SLOT_CONVERT_IDS)) };

    let mut rescan_ms = 0.0f64;
    let rescan_workshop = |rescan_ms: &mut f64| {
        if convert as usize != STEAM_CONVERT_IDS {
            return false;
        }
        let workshop = unsafe { *((sub.obj + SUBSYSTEM_WORKSHOP) as *const usize) };
        if workshop == 0 {
            return false;
        }
        let t = Instant::now();
        let rescan: extern "C" fn(usize) = unsafe { std::mem::transmute(LOAD_INSTALLED_MODS) };
        rescan(workshop);
        *rescan_ms += t.elapsed().as_secs_f64() * 1000.0;
        true
    };

    if always_rescan {
        rescan_workshop(&mut rescan_ms);
    }
    let t_convert = Instant::now();
    convert(sub.obj, &ids, &mut mods);
    let mut convert_ms = t_convert.elapsed().as_secs_f64() * 1000.0;
    if mods.num as usize != wanted.len() {
        if rescan_workshop(&mut rescan_ms) {
            free_mod_infos(&mut mods, free);
            let t_c2 = Instant::now();
            convert(sub.obj, &ids, &mut mods);
            convert_ms += t_c2.elapsed().as_secs_f64() * 1000.0;
        } else {
            eprintln!(
                "ark-server-abi: ConvertIdsToModInfos is {:#x} (expected Steam {STEAM_CONVERT_IDS:#x}); cannot rescan workshop",
                convert as usize
            );
        }
    }
    sub.release();

    let loaded: Vec<u64> = if !mods.data.is_null() && mods.num > 0 {
        (0..mods.num as usize)
            .map(|i| unsafe { *(mods.data.add(i * FMODINFO_SIZE) as *const u64) })
            .collect()
    } else {
        Vec::new()
    };
    let result = if loaded != wanted {
        let missing: Vec<String> = wanted.iter().filter(|id| !loaded.contains(id)).map(u64::to_string).collect();
        Err(format!("not installed on the server: {}", missing.join(",")))
    } else {
        let t_set = Instant::now();
        set_mods(&mods);
        let set_ms = t_set.elapsed().as_secs_f64() * 1000.0;
        let load: extern "C" fn(usize, *const TArray<u8>, bool) -> bool = unsafe { std::mem::transmute(LOAD_GAME_MODS) };
        let post: extern "C" fn(usize) = unsafe { std::mem::transmute(*((evt + SLOT_POST_LOADED_MODS) as *const usize)) };
        // Live mod adds do not unload packages; skip the stop-the-world ForceGarbageCollection(true)
        // trigger that UShooterEngine::LoadGameMods schedules for the next UWorld::Tick (~216 ms).
        let gc_saved = if unsafe { prologue_ok(FORCE_GC_ADDR, FORCE_GC_PROLOGUE) } {
            let world = game_world();
            if is_canonical_ptr(world) {
                unsafe {
                    let timer = *((world + WORLD_GC_TIMER_OFF) as *const f32);
                    let full = *((world + WORLD_GC_FULL_PURGE_OFF) as *const u8);
                    Some((world, timer, full))
                }
            } else {
                None
            }
        } else {
            None
        };
        let t_load = Instant::now();
        let ok = load(engine, &mods, false);
        let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        if let Some((world, timer, full)) = gc_saved {
            unsafe {
                *((world + WORLD_GC_TIMER_OFF) as *mut f32) = timer;
                *((world + WORLD_GC_FULL_PURGE_OFF) as *mut u8) = full;
            }
        }
        let t_post = Instant::now();
        post(engine);
        let post_ms = t_post.elapsed().as_secs_f64() * 1000.0;
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "ark-server-abi: mount_mods breakdown [{}]: rescan={rescan_ms:.1}ms convert={convert_ms:.1}ms set_mods={set_ms:.1}ms load={load_ms:.1}ms post={post_ms:.1}ms gc_skipped={} total={total_ms:.1}ms",
            wanted.iter().map(u64::to_string).collect::<Vec<_>>().join(","),
            gc_saved.is_some()
        );
        if ok {
            let remap_count = active_item_remaps().len();
            if remap_count > 0 {
                eprintln!("ark-server-abi: LoadGameMods active PrimalGameData has {remap_count} Remap_Items entries");
            }
            Ok(total_ms)
        } else {
            Err("LoadGameMods found no PrimalGameData for a mod".into())
        }
    };
    free_mod_infos(&mut mods, free);
    result
}

/// Walks `UObject::Outer` (`+0x20`) to the outermost `UPackage` and returns its `FName` text
/// (e.g. `"/Game/Mods/ReworkedMinimap/Buff_RM"` or `"/Script/ShooterGame"`).
pub fn outermost_package_name(obj: usize) -> Option<String> {
    if !is_canonical_ptr(obj) {
        return None;
    }
    let mut cur = obj;
    for _ in 0..32 {
        let next = unsafe { *((cur + OBJ_OUTER) as *const usize) };
        if next == 0 {
            let idx = unsafe { *((cur + OBJ_NAME) as *const i32) };
            return reflect::name(idx);
        }
        if !is_canonical_ptr(next) {
            return None;
        }
        cur = next;
    }
    None
}

/// Calls `UWorld::DestroyActor(world, actor, bNetForce=false, bShouldModifyLevel=true)`
/// (`0x26f5310`) on the game thread with defensive pointer validation.
pub fn destroy_actor(world: usize, actor: usize) -> bool {
    if !is_canonical_ptr(world) || !unsafe { is_valid_uobj(actor) } {
        return false;
    }
    let destroy: extern "C" fn(usize, usize, bool, bool) -> bool = unsafe { std::mem::transmute(DESTROY_ACTOR) };
    destroy(world, actor, false, true)
}

/// Calls virtual `APrimalBuff::Deactivate()` (Linux vtable slot 331 / `0x9b0cf0`) on the game
/// thread so ARK's own `NetDeactivate` + `Instigator->Buffs` + delegate unbind runs cleanly.
pub fn deactivate_primal_buff(buff: usize) -> bool {
    if !unsafe { is_valid_uobj(buff) } || !reflect::is_a(buff, "PrimalBuff") {
        return false;
    }
    let vt = unsafe { *(buff as *const *const usize) };
    if !is_canonical_ptr(vt as usize) {
        return false;
    }
    let fn_ptr = unsafe { *vt.add(SLOT_PRIMAL_BUFF_DEACTIVATE) };
    if !(0x40_0000..EXE_END).contains(&fn_ptr) {
        return false;
    }
    let deactivate: extern "C" fn(usize) = unsafe { std::mem::transmute(fn_ptr) };
    deactivate(buff);
    true
}

fn set_mods_prologues_match(non_empty: bool) -> bool {
    if !unsafe { prologue_ok(SET_MODS, SET_MODS_PROLOGUE) } {
        return false;
    }
    if !non_empty {
        return true;
    }
    const CHECKS: [(usize, &[u8]); 4] = [
        (LOAD_INSTALLED_MODS, LOAD_INSTALLED_MODS_PROLOGUE),
        (SUBSYSTEM_GET, SUBSYSTEM_GET_PROLOGUE),
        (FMEMORY_FREE, FMEMORY_FREE_PROLOGUE),
        (FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE),
    ];
    CHECKS.iter().all(|&(at, bytes)| unsafe { prologue_ok(at, bytes) })
}

/// Replaces `FPackageName::ActiveMods` via `FPackageName::SetMods` (`0x1caeeb0`) WITHOUT calling
/// `LoadGameMods` / `PostLoadedMods`. Used for zero-restart live mod removal so `WelcomePlayer`
/// and `UpdatePublishedSettings` stop advertising the removed mod immediately.
pub fn set_active_mods(wanted: &[u64]) -> Result<Vec<u64>, String> {
    if !set_mods_prologues_match(!wanted.is_empty()) {
        return Err("another server build: SetMods / mod helper prologues don't match".into());
    }
    let set_mods: extern "C" fn(*const TArray<u8>) = unsafe { std::mem::transmute(SET_MODS) };
    if wanted.is_empty() {
        let empty: TArray<u8> = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
        set_mods(&empty);
        return Ok(Vec::new());
    }

    let get: extern "C" fn(*mut SharedPtr, *const u64) = unsafe { std::mem::transmute(SUBSYSTEM_GET) };
    let fname_init: extern "C" fn(*mut u64, *const c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
    let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };

    let mut steam_name = 0u64;
    fname_init(&mut steam_name, c"Steam".as_ptr(), 1, 1);
    let mut sub = SharedPtr { obj: 0, rc: std::ptr::null_mut() };
    get(&mut sub, &steam_name);
    if sub.obj == 0 {
        let none = 0u64;
        get(&mut sub, &none);
    }
    if !is_canonical_ptr(sub.obj) {
        return Err("no online subsystem".into());
    }

    let ids = TArray { data: wanted.as_ptr() as *mut u64, num: wanted.len() as i32, max: wanted.len() as i32 };
    let mut mods: TArray<u8> = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
    let vt = unsafe { *(sub.obj as *const *const usize) };
    if !is_canonical_ptr(vt as usize) {
        sub.release();
        return Err("invalid online subsystem vtable".into());
    }
    let convert: extern "C" fn(usize, *const TArray<u64>, *mut TArray<u8>) =
        unsafe { std::mem::transmute(*vt.byte_add(SLOT_CONVERT_IDS)) };
    convert(sub.obj, &ids, &mut mods);
    if mods.num as usize != wanted.len() && convert as usize == STEAM_CONVERT_IDS {
        let workshop = unsafe { *((sub.obj + SUBSYSTEM_WORKSHOP) as *const usize) };
        if is_canonical_ptr(workshop) {
            let rescan: extern "C" fn(usize) = unsafe { std::mem::transmute(LOAD_INSTALLED_MODS) };
            rescan(workshop);
            free_mod_infos(&mut mods, free);
            convert(sub.obj, &ids, &mut mods);
        }
    }
    sub.release();

    let loaded: Vec<u64> = if !mods.data.is_null() && mods.num > 0 {
        (0..mods.num as usize)
            .map(|i| unsafe { *(mods.data.add(i * FMODINFO_SIZE) as *const u64) })
            .collect()
    } else {
        Vec::new()
    };
    let result = if loaded != wanted {
        let missing: Vec<String> = wanted.iter().filter(|id| !loaded.contains(id)).map(u64::to_string).collect();
        Err(format!("remaining mods not resolved by Steam subsystem: {}", missing.join(",")))
    } else {
        set_mods(&mods);
        Ok(loaded)
    };
    free_mod_infos(&mut mods, free);
    result
}

/// Calls `AShooterGameSession::UpdatePublishedSession` (`0xec2600`) on `game_mode->GameSession`
/// so Steam's `A2S_RULES` (`MOD0_s..MOD3_s`, `HASACTIVEMODS_i`) refresh from `ActiveMods`.
pub fn update_published_session(game_mode: usize) -> Result<(), String> {
    if !is_canonical_ptr(game_mode) {
        return Err("invalid GameMode pointer".into());
    }
    let Some(gs) = reflect::get::<usize>(game_mode, "GameSession").filter(|&p| unsafe { is_valid_uobj(p) }) else {
        return Err("GameMode->GameSession is null or invalid".into());
    };
    if !unsafe { prologue_ok(UPDATE_PUBLISHED_SESSION, UPDATE_PUBLISHED_SESSION_PROLOGUE) } {
        return Err("AShooterGameSession::UpdatePublishedSession prologue mismatch".into());
    }
    let update: extern "C" fn(usize) = unsafe { std::mem::transmute(UPDATE_PUBLISHED_SESSION) };
    update(gs);
    Ok(())
}

/// Returns the full UE4 asset path (`"/Game/.../Asset.ObjectName"`) for `obj` by joining
/// its outermost `UPackage` FName and its own object FName.
pub fn object_asset_path(obj: usize) -> Option<String> {
    if !is_canonical_ptr(obj) {
        return None;
    }
    let pkg = outermost_package_name(obj)?;
    let name = reflect::obj_name(obj);
    if pkg.is_empty() || name.is_empty() {
        return None;
    }
    Some(format!("{pkg}.{name}"))
}

/// Reads active `(FromClass, ToClass)` entries from `UPrimalGameData::Remap_Items` (`+0x19f0`).
/// `UShooterEngine::LoadGameMods` populates this array automatically via `UPrimalGameData::MergeModData`
/// whenever a stacking or item-remapping mod is mounted live.
pub fn active_item_remaps() -> Vec<(usize, usize)> {
    let pgd = active_primal_game_data();
    if !is_canonical_ptr(pgd) {
        return Vec::new();
    }
    let off = reflect::offset(pgd, "Remap_Items").unwrap_or(PGD_REMAP_ITEMS);
    let (data, num) = unsafe { read_tarray(pgd + off) };
    if data.is_null() || num == 0 || num > 65_536 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(num);
    for i in 0..num {
        let base = (data as usize) + i * FCLASS_REMAPPING_SIZE;
        let from_cls = unsafe { *(base as *const usize) };
        let to_cls = unsafe { *((base + 8) as *const usize) };
        if is_canonical_ptr(from_cls) && is_canonical_ptr(to_cls) && from_cls != to_cls {
            out.push((from_cls, to_cls));
        }
    }
    out
}

/// Calls Linux `UPrimalItem::AddNewItem` (`0x00b790d0`) with exact System V AMD64 ABI registers/stack.
/// Game thread only. Returns the created or auto-merged `UPrimalItem*` (0 on failure or prologue mismatch).
pub fn add_new_item(
    item_class: usize,
    inv: usize,
    quantity: i32,
    force_no_blueprint: bool,
    dont_play_sound: bool,
) -> usize {
    add_new_item_ex(item_class, inv, quantity, false, 0.0, force_no_blueprint, false, dont_play_sound)
}

/// Extended `UPrimalItem::AddNewItem` exposing `equip`, `quality`, and `force_blueprint`.
#[allow(clippy::too_many_arguments)]
pub fn add_new_item_ex(
    item_class: usize,
    inv: usize,
    quantity: i32,
    equip: bool,
    quality: f32,
    force_no_blueprint: bool,
    force_blueprint: bool,
    dont_play_sound: bool,
) -> usize {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe { prologue_ok(PRIMAL_ITEM_ADD_NEW_ITEM, PRIMAL_ITEM_ADD_NEW_ITEM_PROLOGUE) });
    if !ok || !is_canonical_ptr(item_class) || !unsafe { is_valid_uobj(inv) } || quantity <= 0 {
        return 0;
    }
    // Verified at Linux call site 0x00d692b0..0x00d692fb (`TryGiveGenesisSeasonPassItems`)
    // and PDB mangling `?AddNewItem@UPrimalItem@@SAPEAV1@V?$TSubclassOf@VUPrimalItem@@@@PEAVUPrimalInventoryComponent@@_N2M2H2M20M22@Z`.
    type AddNewItemFn = unsafe extern "C" fn(
        item_class: usize,           // rdi
        my_inventory: usize,         // rsi
        b_equip_item: u8,            // dl
        b_dont_register: u8,         // cl
        item_quality: f32,           // xmm0
        b_force_no_blueprint: u8,    // r8b
        quantity_override: i32,      // r9d
        b_force_blueprint: u32,      // [rsp+0x00]
        stat_randomizer: f32,        // xmm1
        b_ignore_add: u32,           // [rsp+0x08]
        item_custom_class: usize,    // [rsp+0x10]
        item_rating: f32,            // xmm2
        b_dont_play_sound: u32,      // [rsp+0x18]
        b_allow_no_gamemode: u32,    // [rsp+0x20]
    ) -> usize;
    let f: AddNewItemFn = unsafe { std::mem::transmute(PRIMAL_ITEM_ADD_NEW_ITEM) };
    unsafe {
        f(
            item_class,
            inv,
            u8::from(equip),
            0,
            quality,
            u8::from(force_no_blueprint),
            quantity,
            u32::from(force_blueprint),
            0.0,
            0,
            0,
            0.0,
            u32::from(dont_play_sound),
            0,
        )
    }
}

/// Reads `UWorld::TimeSeconds` (`+0xad0`, `f64`).
#[inline]
pub fn world_time_seconds(world: usize) -> f64 {
    if !is_canonical_ptr(world) {
        return 0.0;
    }
    unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) }
}

/// Reads a `UClass*`'s Class Default Object (`+0xf8`).
#[inline]
pub fn class_cdo(cls: usize) -> usize {
    if !is_canonical_ptr(cls) {
        return 0;
    }
    unsafe { *((cls + CLASS_CDO) as *const usize) }
}

/// Reads `UPrimalItem::ItemID` (`FItemNetID` `[ItemID1, ItemID2]` at `+0x254`).
#[inline]
pub fn item_id_of(item: usize) -> Option<[u32; 2]> {
    if !unsafe { is_valid_uobj(item) } {
        return None;
    }
    Some(unsafe { *((item + PRIMAL_ITEM_ID) as *const [u32; 2]) })
}

/// Spawns an actor of `cls` in `world` at `(loc, rot)` via `UWorld::SpawnActor` (game thread).
pub fn spawn_actor(
    world: usize,
    cls: usize,
    loc: FVector,
    rot: FRotator,
    owner: usize,
    instigator: usize,
    no_fail: bool,
) -> Result<usize, String> {
    if !is_canonical_ptr(world) {
        return Err("invalid UWorld pointer".into());
    }
    if !is_canonical_ptr(cls) {
        return Err("invalid UClass pointer".into());
    }
    let mut params = FActorSpawnParameters::no_fail(0x40);
    params.owner = owner;
    params.instigator = instigator;
    if !no_fail {
        params.flags = 0;
    }
    let spawn_fn: extern "C" fn(usize, usize, *const FVector, *const FRotator, *const FActorSpawnParameters) -> usize =
        unsafe { std::mem::transmute(SPAWN_ACTOR) };
    let actor = spawn_fn(world, cls, &loc, &rot, &params);
    if actor == 0 {
        Err(format!("SpawnActor returned null for class '{}'", reflect::obj_name(cls)))
    } else {
        Ok(actor)
    }
}

/// Teleports `actor` via `AActor::TeleportTo(loc, rot, bIsATest=false, bNoCheck)` (game thread).
pub fn teleport_actor(actor: usize, loc: FVector, rot: FRotator, no_check: bool) -> bool {
    if !unsafe { is_valid_uobj(actor) } {
        return false;
    }
    let f: extern "C" fn(usize, *const FVector, *const FRotator, bool, bool) -> bool =
        unsafe { std::mem::transmute(TELEPORT_TO) };
    f(actor, &loc, &rot, false, no_check)
}

/// Case-insensitive `UFunction*` lookup walking `cls` and its `SuperStruct` chain.
pub fn find_function_in_hierarchy(cls: usize, func_name: &str) -> usize {
    for c in reflect::class_chain(cls) {
        let mut f = unsafe { *((c + STRUCT_CHILDREN) as *const usize) };
        for _ in 0..4096 {
            if f < 0x10000 {
                break;
            }
            if reflect::name(unsafe { *((f + OBJ_NAME) as *const i32) })
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(func_name))
                && reflect::class_name(f) == "Function"
            {
                return f;
            }
            f = unsafe { *((f + FIELD_NEXT) as *const usize) };
        }
    }
    0
}

/// Calls Linux `UPrimalInventoryComponent::RemoveItem` (`0x00b43a50`) on the game thread.
pub fn remove_item(inv: usize, item_id: [u32; 2], force_remove: bool, force_remove_equipped: bool) -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *OK.get_or_init(|| unsafe { prologue_ok(PRIMAL_INV_REMOVE_ITEM, PRIMAL_INV_REMOVE_ITEM_PROLOGUE) });
    if !ok || !unsafe { is_valid_uobj(inv) } || (item_id[0] == 0 && item_id[1] == 0) {
        return false;
    }
    type RemoveItemFn = unsafe extern "C" fn(
        this_inv: usize,             // rdi
        item_id: *const [u32; 2],    // rsi
        b_do_drop: u8,               // dl
        b_second_pass: u8,           // cl
        b_force_remove: u8,          // r8b
        b_force_remove_equipped: u8, // r9b
    ) -> u8;
    let f: RemoveItemFn = unsafe { std::mem::transmute(PRIMAL_INV_REMOVE_ITEM) };
    unsafe { f(inv, &item_id, 0, 0, u8::from(force_remove), u8::from(force_remove_equipped)) != 0 }
}
