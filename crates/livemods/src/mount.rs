//! Adds Workshop mods to a running map without restarting it: the same three calls
//! `UEngine::LoadMap` makes on every map load, made on the game thread between ticks.
//!
//! LoadMap turns the `?GameModIds=` list into `FModInfo`s through the online subsystem
//! (`ConvertIdsToModInfos`, which reads the installed `Content/Mods/<id>.mod` files),
//! stores them as `FPackageName::ActiveMods` (`SetMods`), then calls the engine's
//! virtual `LoadGameMods(mods, false)`: it builds a fresh merged `UPrimalGameData` from
//! the base one plus each mod's own PrimalGameData Blueprint (`MergeModData`, in load
//! order) and `PostLoadedMods`. The old world stays up through all of that; only the map
//! swap after it is what a restart costs, so here the swap is left out.
//!
//! The wanted list comes from `live-mods.txt` next to the map's `live-settings.kv`
//! (written by the panel, one Workshop id per line, highest priority first). Adding is
//! live; a list that drops a mod or reorders loaded ones needs a restart (their classes
//! and the items made from them stay in memory), which the receipt says.
//! Every address below is from symxfer's map of this server build, cross-checked against
//! the Windows server's PDB (offsets in docs/findings.md, "Mods load per map load").
use std::time::Instant;

const GENGINE: usize = 0x59958f8;
/// `FPackageName::ActiveMods`, a `TArray<FModInfo>` (48-byte elements, `Id` first).
const ACTIVE_MODS: usize = 0x5957488;
const FMODINFO_SIZE: usize = 0x30;
/// `IOnlineSubsystem::Get(const FName&)`, returning a `TSharedPtr` through a hidden pointer.
const SUBSYSTEM_GET: usize = 0x827230;
/// `FPackageName::SetMods(const TArray<FModInfo>&)`.
const SET_MODS: usize = 0x1caeeb0;
const FMEMORY_FREE: usize = 0x1af8e30;
const LOAD_GAME_MODS: usize = 0xe015a0;
/// Slots in the Itanium vtables: the Windows slot plus one for the second destructor.
const SLOT_LOAD_GAME_MODS: usize = 0x238;
const SLOT_POST_LOADED_MODS: usize = 0x240;
const SLOT_CONVERT_IDS: usize = 0x18;
/// `FOnlineSubsystemSteam::ConvertIdsToModInfos`, which asks the subsystem's
/// `TSharedPtr<FSteamWorkshop>` at +0x108; `FSteamWorkshop::LoadInstalledMods` rescans
/// `Content/Mods/*.mod` (what the server does once at start).
const STEAM_CONVERT_IDS: usize = 0x351b6b0;
const SUBSYSTEM_WORKSHOP: usize = 0x108;
const LOAD_INSTALLED_MODS: usize = 0x3527b30;
/// `FName::FName(FName* out, const char* str, EFindName, bool bSplitName)`: used to look up
/// the `"Steam"` online subsystem directly when `DefaultPlatformService=SteamEOSComposite`.
const FNAME_INIT_ANSI: usize = 0x1c89460;

const PROLOGUES: [(usize, &[u8]); 6] = [
    (LOAD_INSTALLED_MODS, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53]),
    (SUBSYSTEM_GET, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x49, 0x89, 0xf6]),
    (SET_MODS, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53]),
    (FMEMORY_FREE, &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb]),
    (LOAD_GAME_MODS, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55]),
    (FNAME_INIT_ANSI, &[0x89, 0xd0, 0x31, 0xd2, 0x41, 0xb8, 0x01, 0x00, 0x00, 0x00]),
];

#[repr(C)]
struct TArray<T> {
    data: *mut T,
    num: i32,
    max: i32,
}

/// A `TSharedPtr<IOnlineSubsystem>`: the object, then the reference controller.
#[repr(C)]
struct SharedPtr {
    obj: usize,
    rc: *mut i32,
}

fn code_matches() -> bool {
    PROLOGUES.iter().all(|&(at, bytes)| unsafe { std::slice::from_raw_parts(at as *const u8, bytes.len()) } == bytes)
}

/// The mod ids the map has loaded, in order.
pub fn active_ids() -> Vec<u64> {
    let a = unsafe { &*(ACTIVE_MODS as *const TArray<u8>) };
    (0..a.num.max(0) as usize).map(|i| unsafe { *(a.data.add(i * FMODINFO_SIZE) as *const u64) }).collect()
}

pub struct Mounted {
    pub ms: f64,
}

/// Loads `wanted` (every mod, in order) into the running map. Game thread only.
pub fn mount(wanted: &[u64]) -> Result<Mounted, String> {
    if !code_matches() {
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
    let fname_init: extern "C" fn(*mut u64, *const std::ffi::c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
    let set_mods: extern "C" fn(*const TArray<u8>) = unsafe { std::mem::transmute(SET_MODS) };
    let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    // Ask for the "Steam" subsystem directly: DefaultPlatformService is SteamEOSComposite,
    // whose wrapper vtable hides FOnlineSubsystemSteam::ConvertIdsToModInfos + FSteamWorkshop.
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
    // Always rescan installed `.mod` files on testmaps (or when a new mod isn't cached yet)
    // so an edited local dev mod's updated metadata is picked up immediately.
    let on_testmap = std::env::var("ARKFIX_TESTMAP").ok().is_some_and(|v| !v.trim().is_empty());
    if on_testmap && convert as usize == STEAM_CONVERT_IDS {
        let workshop = unsafe { *((sub.obj + SUBSYSTEM_WORKSHOP) as *const usize) };
        if workshop != 0 {
            let rescan: extern "C" fn(usize) = unsafe { std::mem::transmute(LOAD_INSTALLED_MODS) };
            rescan(workshop);
        }
    }
    convert(sub.obj, &ids, &mut mods);
    if mods.num as usize != wanted.len() {
        if convert as usize == STEAM_CONVERT_IDS {
            // A mod installed after the map started: rescan, as the server does at start.
            let workshop = unsafe { *((sub.obj + SUBSYSTEM_WORKSHOP) as *const usize) };
            if workshop != 0 {
                let rescan: extern "C" fn(usize) = unsafe { std::mem::transmute(LOAD_INSTALLED_MODS) };
                rescan(workshop);
                free_mods(&mut mods, free);
                convert(sub.obj, &ids, &mut mods);
            }
        } else {
            eprintln!("livemods: ConvertIdsToModInfos is {:#x} (expected Steam {:#x}); cannot rescan workshop", convert as usize, STEAM_CONVERT_IDS);
        }
    }
    release(&sub);
    let loaded: Vec<u64> = (0..mods.num.max(0) as usize).map(|i| unsafe { *(mods.data.add(i * FMODINFO_SIZE) as *const u64) }).collect();
    let result = if loaded != wanted {
        let missing: Vec<String> = wanted.iter().filter(|id| !loaded.contains(id)).map(u64::to_string).collect();
        Err(format!("not installed on the server: {}", missing.join(",")))
    } else {
        set_mods(&mods);
        let load: extern "C" fn(usize, *const TArray<u8>, bool) -> bool = unsafe { std::mem::transmute(LOAD_GAME_MODS) };
        let post: extern "C" fn(usize) = unsafe { std::mem::transmute(*((evt + SLOT_POST_LOADED_MODS) as *const usize)) };
        let ok = load(engine, &mods, false);
        post(engine);
        if ok { Ok(Mounted { ms: started.elapsed().as_secs_f64() * 1000.0 }) } else { Err("LoadGameMods found no PrimalGameData for a mod".into()) }
    };
    free_mods(&mut mods, free);
    result
}

fn free_mods(mods: &mut TArray<u8>, free: extern "C" fn(usize)) {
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

/// Drops the reference `IOnlineSubsystem::Get` handed out; the module keeps its own, so
/// the count never reaches zero here.
fn release(p: &SharedPtr) {
    if !p.rc.is_null() {
        unsafe { (*(p.rc as *const std::sync::atomic::AtomicI32)).fetch_sub(1, std::sync::atomic::Ordering::AcqRel) };
    }
}
