//! `-arkbench`: plays `ark-bench.txt` (next to the exe) on the game thread, the same
//! way every time, and appends each recorded stretch to `ark-bench-results.txt`.
//! Works in both exes: ShooterGame.exe (client, single-player) and
//! ShooterGameServer.exe (dedicated server).
//!
//! The game thread is reached by replacing `UGameEngine::Tick` in the engine's vtable;
//! each tick runs due script steps, then the game's own Tick, timed. Console commands
//! go through the local player controller on the client, exactly as if typed, and
//! through the server's own RCON on the dedicated server, exactly as an admin tool.
//!
//! Each recording holds: engine ticks per second and the work per tick, CPU cores and
//! memory the whole process used, the renderer's numbers when there is a renderer, and
//! the hottest functions on the game (and render) thread from the sampler.
use crate::bench_script::{self, Step};
use crate::game::slot;
use crate::sampler::{Counts, Sampler};
use crate::Exe;
use arkrcon as rcon;
use core::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

type Tick = unsafe extern "system" fn(*mut c_void, f32, bool);
type GetPlayerController = unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void;
type ConsoleCommand = unsafe extern "system" fn(*mut c_void, *mut FString, *const FString, bool) -> *mut FString;
type SetControlRotation = unsafe extern "system" fn(*mut c_void, *const [f32; 3]);
type Free = unsafe extern "system" fn(*mut c_void);
type RequestExit = unsafe extern "system" fn(bool);
/// `AShooterPlayerController::TickStasisForCharacter(UWorld*, APrimalCharacter*, FVector)`:
/// what each player's character runs every tick to wake the world around it. With no
/// character it wakes the world around the location. The FVector arrives by pointer.
type TickStasis = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut [f32; 3]);
type StaticClass = unsafe extern "system" fn() -> *mut c_void;
/// `AShooterPlayerController::ServerRequestRespawnAtPoint(bed id, spawn region)`: the
/// character creation screen's Spawn button. The RPC stub, so it runs on the server
/// whether that is this process (listen) or a server the client joined. Bed -1 is none.
type RespawnAtPoint = unsafe extern "system" fn(*mut c_void, i32, i32);
/// `AShooterPlayerState::ServerRequestCreateNewPlayer(config)`: character creation's
/// confirm (the RPC stub, as above); on the server it makes the player data that
/// `PlayerCanRestart` requires. The by-value struct arrives by pointer and the callee
/// destroys it, so its name is allocated with the engine's own `FMemory::Malloc`.
type CreateNewPlayer = unsafe extern "system" fn(*mut c_void, *mut CharacterConfig);
type Malloc = unsafe extern "system" fn(usize, u32) -> *mut c_void;
/// `AActor::GetNetMode`, and its value for a client joined to a server.
type GetNetMode = unsafe extern "system" fn(*mut c_void) -> i32;
/// `UWorld::GetMapName`, returning the FString through a hidden pointer.
type GetMapName = unsafe extern "system" fn(*mut c_void, *mut FString) -> *mut FString;
const NM_CLIENT: i32 = 3;
pub const SYM_RESPAWN: &str = "?ServerRequestRespawnAtPoint@AShooterPlayerController@@QEAAXHH@Z";
pub const SYM_CREATE_PLAYER: &str = "?ServerRequestCreateNewPlayer@AShooterPlayerState@@QEAAXUFPrimalPlayerCharacterConfigStructReplicated@@@Z";

/// Room for `FPrimalPlayerCharacterConfigStructReplicated` (184 bytes in the client
/// PDB): the name set at the offset the PDB gives, the rest (colors, bone sliders,
/// region 0) zero, as a default character.
#[repr(C, align(16))]
pub struct CharacterConfig {
    bytes: [u8; 512],
}
type GetAllActorsOfClass = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray);

#[repr(C)]
pub struct TArray {
    data: *mut *mut c_void,
    num: i32,
    max: i32,
}

/// Locations of fake players; each engine tick wakes the world around every one.
static VIEWERS: Mutex<Vec<[f32; 3]>> = Mutex::new(Vec::new());

/// `FString`: a `TArray<TCHAR>` whose count includes the terminating zero.
#[repr(C)]
pub struct FString {
    data: *mut u16,
    num: i32,
    max: i32,
}

struct Engine {
    exe: Exe,
    tick: Tick,
    world: usize,
    async_loading: usize,
    get_pc: GetPlayerController,
    free: Free,
    exit: RequestExit,
    rcon: Option<(u16, String)>,
    tick_stasis: Option<TickStasis>,
    dino_class: Option<StaticClass>,
    get_all: Option<GetAllActorsOfClass>,
    respawn: Option<RespawnAtPoint>,
    create_player: Option<CreateNewPlayer>,
    net_mode: Option<GetNetMode>,
    map_name: Option<GetMapName>,
    malloc: Option<Malloc>,
}

/// Field offsets, read from the PDB of the exe we are in: the client, the server in the
/// game install and the SteamCMD server are three builds.
struct Fields {
    pawn: usize,
    control_rotation: usize,
    root_component: usize,
    relative_location: usize,
    player_state: usize,
    my_player_data: usize,
}

fn fields() -> Option<&'static Fields> {
    static F: OnceLock<Option<Fields>> = OnceLock::new();
    F.get_or_init(|| {
        let t = Instant::now();
        let want = [
            ("AController", "Pawn"),
            ("AController", "ControlRotation"),
            ("AActor", "RootComponent"),
            ("USceneComponent", "RelativeLocation"),
            ("AController", "PlayerState"),
            ("AShooterPlayerState", "MyPlayerData"),
        ];
        match crate::symbols::field_offsets(&crate::pdb_path()?, &want) {
            Ok(v) => {
                crate::log(&format!("bench: field offsets read in {:?}: {v:x?}", t.elapsed()));
                Some(Fields {
                    pawn: v[0],
                    control_rotation: v[1],
                    root_component: v[2],
                    relative_location: v[3],
                    player_state: v[4],
                    my_player_data: v[5],
                })
            }
            Err(e) => {
                crate::log(&format!("bench: field offsets: {e}"));
                None
            }
        }
    })
    .as_ref()
}

/// Where every wild or tamed creature is right now.
fn creature_locations(e: &Engine) -> Vec<[f32; 3]> {
    let (Some(get_all), Some(class), Some(f)) = (e.get_all, e.dino_class, fields()) else { return vec![] };
    let world = unsafe { *(e.world as *const *mut c_void) };
    if world.is_null() {
        return vec![];
    }
    let mut arr = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { get_all(world, class(), &mut arr) };
    let (root, rel) = (f.root_component, f.relative_location);
    let mut out = Vec::with_capacity(arr.num.max(0) as usize);
    for i in 0..arr.num.max(0) as usize {
        let actor = unsafe { *arr.data.add(i) } as *const u8;
        if actor.is_null() {
            continue;
        }
        let rc = unsafe { *(actor.add(root) as *const *const u8) };
        if !rc.is_null() {
            out.push(unsafe { *(rc.add(rel) as *const [f32; 3]) });
        }
    }
    if !arr.data.is_null() {
        unsafe { (e.free)(arr.data as *mut c_void) };
    }
    out
}

/// `n` spots spread over the places creatures are: each next spot is the creature
/// farthest from every spot picked so far, so the fake players cover the map the way
/// a server full of players spread across it would.
fn spread(points: &[[f32; 3]], n: usize) -> Vec<[f32; 3]> {
    if points.is_empty() || n == 0 {
        return vec![];
    }
    let d2 = |a: &[f32; 3], b: &[f32; 3]| (0..3).map(|i| (a[i] - b[i]) as f64 * (a[i] - b[i]) as f64).sum::<f64>();
    let mut picked = vec![points[0]];
    let mut nearest: Vec<f64> = points.iter().map(|p| d2(p, &points[0])).collect();
    while picked.len() < n.min(points.len()) {
        let (i, _) = nearest.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
        let p = points[i];
        picked.push(p);
        for (j, q) in points.iter().enumerate() {
            nearest[j] = nearest[j].min(d2(q, &p));
        }
    }
    picked
}

/// Process-wide numbers at the start of a recording.
struct Recording {
    name: String,
    renderer: crate::hooks::Snapshot,
    samples: Vec<Counts>,
    started: Instant,
    cpu_100ns: u64,
    /// CPU time of the game thread and the render thread at the start, in 100 ns units.
    thread_cpu: [u64; 2],
}

struct Run {
    steps: Vec<Step>,
    next: usize,
    since: Instant,
    recording: Option<Recording>,
    waiting_logged: bool,
    /// An RCON command in flight on a helper thread; its reply lands here.
    pending: Option<Arc<Mutex<Option<Result<String, String>>>>>,
    /// Samples the game thread (and the render thread when there is one), started on
    /// the first tick so it knows which thread is the game thread.
    sampler: Option<(Sampler, Vec<&'static str>)>,
    /// When `spawn` last pressed Spawn; pressed again if no pawn appears within 10 s.
    spawn_pressed: Option<Instant>,
    join_sent: Option<Instant>,
    /// What the game is showing, as last logged; a change is progress.
    shown: Option<Shown>,
    /// The last progress (a step done or a change in `shown`) and the engine tick then.
    progress: (Instant, u64),
    ticks: u64,
}

/// What the game is showing, in the terms a step waits on.
#[derive(Clone, PartialEq)]
struct Shown {
    world: usize,
    map: String,
    mode: Option<i32>,
    loading: bool,
    controller: bool,
    pawn: bool,
}

impl std::fmt::Display for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let mode = match self.mode {
            Some(0) => "standalone (main menu or single player)",
            Some(1) => "dedicated server",
            Some(2) => "hosting (listen server)",
            Some(3) => "joined to a server",
            _ => "no player",
        };
        let map = if self.map.is_empty() { "no map" } else { &self.map };
        write!(f, "{map}, {mode}{}{}", if self.loading { ", loading" } else { "" }, if self.pawn { ", in a body" } else if self.controller { ", no body" } else { "" })
    }
}

/// A step that has waited this long, through this many engine ticks, with nothing
/// changing in what the game shows has stopped making progress. Ticks as well as time:
/// a map load blocks the game thread, and that time is not a stall.
const STALL_SECS: u64 = 120;
const STALL_TICKS: u64 = 600;

static ENGINE: OnceLock<Engine> = OnceLock::new();
static RUN: Mutex<Option<Run>> = Mutex::new(None);
/// Microseconds of work in each engine tick while recording (the time inside
/// UGameEngine::Tick; the engine's frame-rate sleep happens outside it).
static TICK_US: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static RECORDING: AtomicU64 = AtomicU64::new(0);

pub fn requested() -> bool {
    crate::has_switch("-arkbench")
}

/// Points every entry equal to `original` in the engine's tables at `replacement`.
/// Slots are found by address, not taken from the build: the client's and the server's
/// tables are laid out apart.
fn patch_engine_vtables(at: &dyn Fn(&str) -> Option<usize>, original: usize, replacement: usize) -> usize {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let mut patched = 0;
    for vt in ["??_7UShooterEngine@@6BUObject@@@", "??_7UGameEngine@@6BUObject@@@"].into_iter().filter_map(at) {
        let Some(i) = (0..512).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == original) else { continue };
        let entry = (vt + i * 8) as *mut usize;
        let mut old = 0;
        if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } != 0 {
            unsafe { *entry = replacement };
            patched += 1;
        }
    }
    patched
}

/// The engine's own reports that a connection or a map change failed (what the game
/// shows as "Connection lost", "Failed to join", ...). The bench stops on the first one
/// with the game's reason, instead of waiting on a step that can no longer happen.
type NetworkFailure = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, i32, *const FString);
type TravelFailure = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *const FString);
static NETWORK_FAILURE: OnceLock<NetworkFailure> = OnceLock::new();
static TRAVEL_FAILURE: OnceLock<TravelFailure> = OnceLock::new();
static FAILURE: Mutex<Option<String>> = Mutex::new(None);
const NETWORK_FAILURES: [&str; 14] = [
    "NetDriverAlreadyExists", "NetDriverCreateFailure", "NetDriverListenFailure", "ConnectionLost", "ConnectionTimeout", "FailureReceived",
    "BuildIdMismatch", "OutdatedClient", "OutdatedServer", "PendingConnectionFailure", "TotalConversionIDMismatch", "ModMisMatch",
    "ModDLCNotInstalled", "PGTerrainMismatch",
];
const TRAVEL_FAILURES: [&str; 12] = [
    "NoLevel", "LoadMapFailure", "InvalidURL", "PackageMissing", "PackageVersion", "NoDownload", "TravelFailure", "CheatCommands",
    "PendingNetGameCreateFailure", "CloudSaveFailure", "ServerTravelFailure", "ClientTravelFailure",
];

fn fstring(s: *const FString) -> String {
    if s.is_null() || unsafe { (*s).data.is_null() } {
        return String::new();
    }
    let n = unsafe { ((*s).num - 1).max(0) } as usize;
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts((*s).data, n) })
}

fn report_failure(what: String) {
    crate::log(&format!("bench: the game reports {what}"));
    FAILURE.lock().unwrap().get_or_insert(what);
}

unsafe extern "system" fn on_network_failure(this: *mut c_void, world: *mut c_void, driver: *mut c_void, kind: i32, error: *const FString) {
    let name = NETWORK_FAILURES.get(kind as usize).copied().unwrap_or("network failure");
    report_failure(format!("{name}: {}", fstring(error)));
    unsafe { NETWORK_FAILURE.get().expect("set before patching")(this, world, driver, kind, error) };
}

unsafe extern "system" fn on_travel_failure(this: *mut c_void, world: *mut c_void, kind: i32, error: *const FString) {
    let name = TRAVEL_FAILURES.get(kind as usize).copied().unwrap_or("travel failure");
    report_failure(format!("{name}: {}", fstring(error)));
    unsafe { TRAVEL_FAILURE.get().expect("set before patching")(this, world, kind, error) };
}

pub fn install() {
    let Some(exe) = crate::exe() else {
        crate::log("bench: not inside ShooterGame.exe or ShooterGameServer.exe");
        return;
    };
    let path = crate::exe_dir().join("ark-bench.txt");
    let steps = match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| bench_script::parse(&t)) {
        Ok(s) => s,
        Err(e) => {
            crate::log(&format!("bench: {}: {e}", path.display()));
            return;
        }
    };
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);
    let (Some(tick), Some(world), Some(async_loading), Some(get_pc), Some(free), Some(exit)) = (
        at("?Tick@UGameEngine@@UEAAXM_N@Z"),
        at("?GWorld@@3VUWorldProxy@@A"),
        at("?GIsAsyncLoading@@3_NA"),
        at("?GetPlayerController@UGameplayStatics@@SAPEAVAPlayerController@@PEAVUObject@@H@Z"),
        at("?Free@FMemory@@SAXPEAX@Z"),
        at("?RequestExit@FWindowsPlatformMisc@@SAX_N@Z"),
    ) else {
        crate::log("bench: symbols missing");
        return;
    };
    // The engine object is a UShooterEngine or a plain UGameEngine, and both inherit
    // this Tick.
    if patch_engine_vtables(&at, tick, engine_tick as Tick as usize) == 0 {
        crate::log("bench: no engine vtable holds UGameEngine::Tick");
        return;
    }
    let net = at("?HandleNetworkFailure@UShooterEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z")
        .or_else(|| at("?HandleNetworkFailure@UEngine@@UEAAXPEAVUWorld@@PEAVUNetDriver@@W4Type@ENetworkFailure@@AEBVFString@@@Z"));
    let travel = at("?HandleTravelFailure@UEngine@@UEAAXPEAVUWorld@@W4Type@ETravelFailure@@AEBVFString@@@Z");
    let hooked = net.is_some_and(|f| {
        NETWORK_FAILURE.get_or_init(|| unsafe { std::mem::transmute::<usize, NetworkFailure>(f) });
        patch_engine_vtables(&at, f, on_network_failure as NetworkFailure as usize) > 0
    }) && travel.is_some_and(|f| {
        TRAVEL_FAILURE.get_or_init(|| unsafe { std::mem::transmute::<usize, TravelFailure>(f) });
        patch_engine_vtables(&at, f, on_travel_failure as TravelFailure as usize) > 0
    });
    if !hooked {
        crate::log("bench: the engine's connection and travel failure handlers weren't found; failures will show only as a stuck step");
    }
    let rcon = rcon::from_command_line(&crate::command_line());
    if exe == Exe::Server && rcon.is_none() {
        crate::log("bench: no ?RCONPort=...?ServerAdminPassword=... in the map URL; `cmd` steps will be skipped");
    }
    unsafe {
        ENGINE
            .set(Engine {
                exe,
                tick: std::mem::transmute::<usize, Tick>(tick),
                world,
                async_loading,
                get_pc: std::mem::transmute::<usize, GetPlayerController>(get_pc),
                free: std::mem::transmute::<usize, Free>(free),
                exit: std::mem::transmute::<usize, RequestExit>(exit),
                rcon,
                tick_stasis: at("?TickStasisForCharacter@AShooterPlayerController@@SAXPEAVUWorld@@PEAVAPrimalCharacter@@VFVector@@@Z")
                    .map(|a| std::mem::transmute::<usize, TickStasis>(a)),
                dino_class: at("?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ").map(|a| std::mem::transmute::<usize, StaticClass>(a)),
                get_all: at("?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z")
                    .map(|a| std::mem::transmute::<usize, GetAllActorsOfClass>(a)),
                respawn: at(SYM_RESPAWN)
                    .map(|a| std::mem::transmute::<usize, RespawnAtPoint>(a)),
                create_player: at(SYM_CREATE_PLAYER)
                    .map(|a| std::mem::transmute::<usize, CreateNewPlayer>(a)),
                malloc: at("?Malloc@FMemory@@SAPEAX_KI@Z").map(|a| std::mem::transmute::<usize, Malloc>(a)),
                net_mode: at("?GetNetMode@AActor@@QEBA?AW4ENetMode@@XZ").map(|a| std::mem::transmute::<usize, GetNetMode>(a)),
                map_name: at("?GetMapName@UWorld@@QEBA?BVFString@@XZ").map(|a| std::mem::transmute::<usize, GetMapName>(a)),
            })
            .ok();
    }
    crate::log(&format!("bench: {:?}, {} steps from {}, engine tick hooked", exe, steps.len(), path.display()));
    *RUN.lock().unwrap() = Some(Run {
        steps,
        next: 0,
        since: Instant::now(),
        recording: None,
        waiting_logged: false,
        pending: None,
        sampler: None,
        spawn_pressed: None,
        join_sent: None,
        shown: None,
        progress: (Instant::now(), 0),
        ticks: 0,
    });
}

unsafe extern "system" fn engine_tick(this: *mut c_void, dt: f32, idle: bool) {
    let e = ENGINE.get().expect("hooked only after ENGINE is set");
    if let Ok(mut run) = RUN.try_lock() {
        if let Some(r) = run.as_mut() {
            step(e, r);
        }
    }
    let t = Instant::now();
    if let Some(tick_stasis) = e.tick_stasis {
        let world = unsafe { *(e.world as *const *mut c_void) };
        if !world.is_null() {
            for v in VIEWERS.lock().unwrap().iter() {
                let mut at = *v;
                unsafe { tick_stasis(world, std::ptr::null_mut(), &mut at) };
            }
        }
    }
    unsafe { (e.tick)(this, dt, idle) };
    if RECORDING.load(Relaxed) != 0 {
        TICK_US.lock().unwrap().push(t.elapsed().as_micros().min(u32::MAX as u128) as u32);
    }
}

fn start_sampler() -> Option<(Sampler, Vec<&'static str>)> {
    let s = crate::symbols()?;
    let base = crate::exe_base();
    let size = unsafe {
        let pe = base + *((base + 0x3c) as *const u32) as usize;
        *((pe + 24 + 56) as *const u32) as u64
    };
    let mut ids = vec![unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }];
    let mut names = vec!["game thread"];
    if let Some(r) = s.rva("?GRenderThreadId@@3IA") {
        let id = unsafe { *((base + r as usize) as *const u32) };
        if id != 0 && id != ids[0] {
            ids.push(id);
            names.push("render thread");
        }
    }
    let sampler = Sampler::start(&ids, base as u64, base as u64 + size, 1)?;
    crate::log(&format!("bench: sampling {}", names.join(" and ")));
    Some((sampler, names))
}

/// Function name for an RVA in the exe, from the PDB's public symbols.
fn function_name(rva: u32) -> String {
    static BY_RVA: OnceLock<Vec<(u32, &'static str)>> = OnceLock::new();
    let table = BY_RVA.get_or_init(|| {
        let mut v: Vec<(u32, &'static str)> = crate::symbols().map(|s| s.iter().map(|(n, r)| (r, n)).collect()).unwrap_or_default();
        v.sort_unstable();
        v
    });
    let i = table.partition_point(|(r, _)| *r <= rva);
    let Some((start, name)) = i.checked_sub(1).map(|i| table[i]) else { return format!("{rva:#x}") };
    let pretty = msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::NAME_ONLY).unwrap_or_else(|_| name.to_string());
    if start == rva { pretty } else { format!("{pretty}+{:#x}", rva - start) }
}

fn hot_functions(names: &[&str], counts: &[Counts]) -> String {
    let mut out = String::new();
    for (name, c) in names.iter().zip(counts) {
        let share = |n: u64| n as f64 * 100.0 / c.samples.max(1) as f64;
        for (kind, map) in [("time inside, including what it calls", &c.inclusive), ("time in the function itself (or in OS/driver calls it makes)", &c.exclusive)] {
            let mut rows: Vec<(u32, u64)> = map.iter().map(|(k, v)| (*k, *v)).collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1));
            out += &format!("\n{name}, {} samples, {kind}:\n", c.samples);
            for (rva, n) in rows.into_iter().take(30) {
                out += &format!("{:5.1}%  {}\n", share(n), function_name(rva));
            }
        }
        out += &format!("\n{name}, where the time goes (each function's share, then what it calls directly):\n");
        call_tree(&mut out, c, &share);
    }
    out
}

/// The call tree from the thread's root down, each function's children sorted by time,
/// cut where a branch falls under 1% of the thread. A function seen higher up is not
/// expanded again.
fn call_tree(out: &mut String, c: &Counts, share: &dyn Fn(u64) -> f64) {
    let min = c.samples / 100;
    let mut children: std::collections::HashMap<u32, Vec<(u32, u64)>> = Default::default();
    let mut called = std::collections::HashSet::new();
    for (&(caller, callee), &n) in &c.calls {
        if n > min {
            children.entry(caller).or_default().push((callee, n));
        }
        called.insert(callee);
    }
    for v in children.values_mut() {
        v.sort_by(|a, b| b.1.cmp(&a.1));
    }
    let mut roots: Vec<(u32, u64)> = c.inclusive.iter().filter(|(f, n)| !called.contains(f) && **n > min).map(|(f, n)| (*f, *n)).collect();
    roots.sort_by(|a, b| b.1.cmp(&a.1));
    let mut expanded = std::collections::HashSet::new();
    let mut stack: Vec<(u32, u64, usize)> = roots.into_iter().rev().map(|(f, n)| (f, n, 0)).collect();
    while let Some((f, n, depth)) = stack.pop() {
        // Pass-through frames (one child holding nearly all the time) add depth but no
        // information; show them on one line.
        let mut line = function_name(f);
        let mut f = f;
        while let Some(&[(only, _)]) = children.get(&f).map(|v| v.as_slice()).filter(|v| v.len() == 1 && v[0].1 * 100 >= n * 98) {
            if expanded.contains(&only) || !expanded.insert(f) {
                break;
            }
            line += &format!(" > {}", function_name(only));
            f = only;
        }
        *out += &format!("{:5.1}%  {}{line}\n", share(n), "  ".repeat(depth));
        if !expanded.insert(f) {
            continue;
        }
        if depth >= 40 {
            continue;
        }
        if let Some(kids) = children.get(&f) {
            for &(k, m) in kids.iter().rev() {
                stack.push((k, m, depth + 1));
            }
        }
    }
}

/// User + kernel CPU time of the whole process, in 100 ns units.
fn process_cpu() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z, z, z, z);
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    v(k) + v(u)
}

/// CPU time one thread has used, in 100 ns units (0 if it can't be opened).
fn thread_cpu(id: u32) -> u64 {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    if id == 0 {
        return 0;
    }
    let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
    if h.is_null() {
        return 0;
    }
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut a, mut b, mut k, mut u) = (z, z, z, z);
    unsafe {
        GetThreadTimes(h, &mut a, &mut b, &mut k, &mut u);
        CloseHandle(h);
    }
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    v(k) + v(u)
}

/// The game thread (the one running the script) and the render thread.
fn thread_ids() -> [u32; 2] {
    let render = crate::symbols()
        .and_then(|s| s.rva("?GRenderThreadId@@3IA"))
        .map_or(0, |r| unsafe { *((crate::exe_base() + r as usize) as *const u32) });
    [unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, render]
}

/// Working set and private (committed) memory of the process, in MB.
fn process_memory() -> (f64, f64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut m: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    m.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) };
    (m.WorkingSetSize as f64 / 1048576.0, m.PagefileUsage as f64 / 1048576.0)
}

fn begin(r: &Run, name: &str) -> Recording {
    TICK_US.lock().unwrap().clear();
    let _ = crate::cpufix::report();
    RECORDING.store(1, Relaxed);
    Recording {
        name: name.to_string(),
        renderer: crate::hooks::snapshot(),
        samples: r.sampler.as_ref().map(|(s, _)| s.counts()).unwrap_or_default(),
        started: Instant::now(),
        cpu_100ns: process_cpu(),
        thread_cpu: thread_ids().map(thread_cpu),
    }
}

fn end(e: &Engine, r: &Run, rec: Recording) {
    RECORDING.store(0, Relaxed);
    let secs = rec.started.elapsed().as_secs_f64();
    let cores = (process_cpu() - rec.cpu_100ns) as f64 / 1e7 / secs.max(1e-3);
    let (ws, private) = process_memory();
    let mut ticks = std::mem::take(&mut *TICK_US.lock().unwrap());
    ticks.sort_unstable();
    let pct = |p: f64| ticks.get(((ticks.len() as f64 * p) as usize).min(ticks.len().saturating_sub(1))).copied().unwrap_or(0) as f64 / 1000.0;
    let mean = ticks.iter().map(|&t| t as f64).sum::<f64>() / ticks.len().max(1) as f64 / 1000.0;
    let exe = if e.exe == Exe::Server { "server" } else { "client" };
    let now_cpu = thread_ids().map(thread_cpu);
    let per_tick_ms: [f64; 2] =
        std::array::from_fn(|i| now_cpu[i].saturating_sub(rec.thread_cpu[i]) as f64 / 1e4 / ticks.len().max(1) as f64);
    let mut text = format!(
        "== {} ({exe})\n{} engine ticks over {secs:.0} s: {:.1} ticks per second\n\
         work per tick: mean {mean:.2} ms, median {:.2} ms, 95th {:.2} ms, 99th {:.2} ms, max {:.1} ms\n\
         process: {cores:.2} CPU cores on average, working set {ws:.0} MB, private {private:.0} MB\n",
        rec.name,
        ticks.len(),
        ticks.len() as f64 / secs.max(1e-3),
        pct(0.5),
        pct(0.95),
        pct(0.99),
        pct(1.0),
    );
    let mut fields: Vec<(&str, String)> = vec![
        ("exe", exe.into()),
        ("tick_hz", format!("{:.1}", ticks.len() as f64 / secs.max(1e-3))),
        ("tick_ms_mean", format!("{mean:.2}")),
        ("tick_ms_p50", format!("{:.2}", pct(0.5))),
        ("tick_ms_p99", format!("{:.2}", pct(0.99))),
        ("tick_ms_max", format!("{:.1}", pct(1.0))),
        ("cpu_cores", format!("{cores:.2}")),
        ("ram_mb", format!("{ws:.0}")),
        ("private_mb", format!("{private:.0}")),
        // CPU each thread spent per engine tick: what sets the frame rate when the GPU
        // keeps up, and the only frame cost a `-arkheadless` run can measure.
        ("gt_cpu_ms", format!("{:.2}", per_tick_ms[0])),
        ("rt_cpu_ms", format!("{:.2}", per_tick_ms[1])),
        ("cpu_fps", format!("{:.0}", 1000.0 / per_tick_ms[0].max(per_tick_ms[1]).max(1e-3))),
        ("headless", crate::headless::requested().to_string()),
        // `false` on a client that joined a server: it ran none of the server's game.
        ("hosting", (e.exe == Exe::Server || hosting()).to_string()),
        ("viewers", VIEWERS.lock().unwrap().len().to_string()),
        ("creatures", creature_locations(e).len().to_string()),
    ];
    let now = crate::hooks::snapshot();
    if crate::hooks::frames_between(&rec.renderer, &now) > 0 {
        let (t, f) = crate::hooks::report(&rec.renderer, &now);
        text += "\n";
        text += &t;
        fields.extend(f);
    }
    let fixes = crate::cpufix::report();
    if !fixes.is_empty() {
        text += "\nour game-thread replacements during the recording:\n";
        text += &fixes;
    }
    if let Some((s, names)) = &r.sampler {
        let none = Counts::default();
        let diff: Vec<Counts> = s.counts().iter().zip(rec.samples.iter().chain(std::iter::repeat(&none))).map(|(n, s)| n.since(s)).collect();
        text += &hot_functions(names, &diff);
    }
    let kv: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
    text += &format!("\nresult name={} {}\n\n", rec.name.replace(' ', "_"), kv.join(" "));
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let _ = f.write_all(text.as_bytes());
    }
    crate::log(&format!("bench: recorded {}", rec.name));
}

fn controller(e: &Engine) -> Option<*mut c_void> {
    let pc = any_controller(e)?;
    // A client joining a server first stands in the main menu's world with a controller
    // of its own; the script's player is the one in the joined game.
    if !hosting() && e.net_mode.is_some_and(|f| unsafe { f(pc) } != NM_CLIENT) {
        return None;
    }
    Some(pc)
}

/// The local player's controller in whatever world is loaded, the main menu's included.
fn any_controller(e: &Engine) -> Option<*mut c_void> {
    let world = unsafe { *(e.world as *const *mut c_void) };
    if world.is_null() {
        return None;
    }
    let pc = unsafe { (e.get_pc)(world, 0) };
    (!pc.is_null()).then_some(pc)
}

fn pawn(pc: *mut c_void) -> bool {
    fields().is_some_and(|f| !unsafe { *((pc as *const u8).add(f.pawn) as *const *const c_void) }.is_null())
}

fn virtual_fn(object: *mut c_void, slot: usize) -> usize {
    unsafe { *(*(object as *const *const usize)).add(slot) }
}

fn console(e: &Engine, pc: *mut c_void, cmd: &str) -> String {
    let mut wide: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
    let arg = FString { data: wide.as_mut_ptr(), num: wide.len() as i32, max: wide.len() as i32 };
    let mut ret = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
    let f: ConsoleCommand = unsafe { std::mem::transmute(virtual_fn(pc, slot::APlayerController_ConsoleCommand)) };
    unsafe { f(pc, &mut ret, &arg, true) };
    if ret.data.is_null() {
        return String::new();
    }
    let n = (ret.num - 1).max(0) as usize;
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ret.data, n) });
    unsafe { (e.free)(ret.data as *mut c_void) };
    out
}

/// A step as logged: passwords (`Password=...`, `EnableCheats ...`) hidden; the logs
/// are copied into the results.
fn redact(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = ["Password=", "EnableCheats "].iter().filter_map(|k| rest.find(k).map(|i| i + k.len())).min() {
        out += &rest[..i];
        out += "***";
        rest = &rest[i..];
        rest = &rest[rest.find(|c: char| c == '?' || c == '"' || c.is_whitespace()).unwrap_or(rest.len())..];
    }
    out + rest
}

/// Whether this client hosts the game (`<map>?listen`) rather than joining a server.
fn hosting() -> bool {
    crate::command_line().to_ascii_lowercase().contains("?listen")
}

/// A fresh save has no player data, and without it `PlayerCanRestart` refuses every
/// spawn: confirm character creation first, as the creation screen does. A client that
/// joined a server never sees the server's player data, so it confirms on the first
/// press only.
fn create_player_if_missing(e: &Engine, pc: *mut c_void, first: bool) {
    let (Some(f), Some(create), Some(malloc)) = (fields(), e.create_player, e.malloc) else { return };
    let ps = unsafe { *((pc as *const u8).add(f.player_state) as *const *mut u8) };
    if ps.is_null() || !unsafe { *(ps.add(f.my_player_data) as *const *const c_void) }.is_null() || (!first && !hosting()) {
        return;
    }
    static NAME_AT: OnceLock<Option<usize>> = OnceLock::new();
    let Some(at) = *NAME_AT.get_or_init(|| {
        crate::symbols::field_offsets(&crate::pdb_path()?, &[("FPrimalPlayerCharacterConfigStructReplicated", "PlayerCharacterName")]).ok()?.first().copied()
    }) else {
        crate::log("bench: PlayerCharacterName not in the PDB");
        return;
    };
    let name: Vec<u16> = "Bench\0".encode_utf16().collect();
    let data = unsafe { malloc(name.len() * 2, 0) } as *mut u16;
    if data.is_null() {
        return;
    }
    unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), data, name.len()) };
    let mut cfg = CharacterConfig { bytes: [0; 512] };
    // FString: data, num, max.
    cfg.bytes[at..at + 8].copy_from_slice(&(data as usize).to_le_bytes());
    cfg.bytes[at + 8..at + 12].copy_from_slice(&(name.len() as i32).to_le_bytes());
    cfg.bytes[at + 12..at + 16].copy_from_slice(&(name.len() as i32).to_le_bytes());
    crate::log("bench: no player data; confirming character creation as \"Bench\"");
    unsafe { create(ps as *mut c_void, &mut cfg) };
}

/// Runs every step that is due this tick; stops at the first that has to wait.
/// What the game shows now. The map name is only read when the world changes.
fn observe(e: &Engine, before: Option<&Shown>) -> Shown {
    let world = unsafe { *(e.world as *const *mut c_void) } as usize;
    let map = match (before, e.map_name) {
        (Some(b), _) if b.world == world => b.map.clone(),
        (_, Some(f)) if world != 0 => {
            let mut ret = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
            unsafe { f(world as *mut c_void, &mut ret) };
            let name = fstring(&ret);
            if !ret.data.is_null() {
                unsafe { (e.free)(ret.data as *mut c_void) };
            }
            name
        }
        _ => String::new(),
    };
    let pc = if e.exe == Exe::Client { any_controller(e) } else { None };
    Shown {
        world,
        map,
        mode: pc.and_then(|pc| e.net_mode.map(|f| unsafe { f(pc) })),
        loading: unsafe { *(e.async_loading as *const bool) },
        controller: pc.is_some(),
        pawn: pc.is_some_and(pawn),
    }
}

/// Ends the run: the reason goes to the log and the results (run.ps1 prints it and
/// fails), and the game closes.
fn fail(e: &Engine, r: &mut Run, why: &str) {
    use std::io::Write;
    crate::log(&format!("bench: FAILED: {why}"));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let _ = writeln!(f, "failed {}", redact(why));
    }
    r.next = r.steps.len();
    unsafe { (e.exit)(false) };
}

/// A step that only passes time; it can't stall.
fn timed(s: &Step) -> bool {
    matches!(s, Step::Wait(_) | Step::Begin(_) | Step::End | Step::Quit)
}

fn step(e: &Engine, r: &mut Run) {
    if r.sampler.is_none() {
        r.sampler = start_sampler();
    }
    r.ticks += 1;
    let now = observe(e, r.shown.as_ref());
    if r.shown.as_ref() != Some(&now) {
        // Loading flickers within a load; the rest is what a step waits on.
        if r.shown.as_ref().is_none_or(|b| Shown { loading: now.loading, ..b.clone() } != now) {
            crate::log(&format!("bench: the game shows {now}"));
        }
        r.shown = Some(now);
        r.progress = (Instant::now(), r.ticks);
    }
    if r.next < r.steps.len() {
        if let Some(why) = FAILURE.lock().unwrap().take() {
            let at = redact(&format!("{:?}", r.steps[r.next]));
            fail(e, r, &format!("the game reports {why} (at step {}: {at})", r.next + 1));
            return;
        }
    }
    while let Some(s) = r.steps.get(r.next).cloned() {
        let elapsed = r.since.elapsed().as_secs_f64();
        let done = if e.exe == Exe::Server && s.needs_local_player() {
            crate::log(&format!("bench: {s:?} needs a local player; skipped on the dedicated server"));
            true
        } else {
            let pc = if e.exe == Exe::Client { controller(e) } else { None };
            match &s {
                Step::WaitWorld => {
                    !unsafe { *(e.world as *const *const c_void) }.is_null() && unsafe { *(e.async_loading as *const bool) } == false
                }
                Step::WaitController => pc.is_some(),
                Step::WaitPawn => pc.is_some_and(pawn),
                Step::Spawn => match (pc, e.respawn) {
                    (Some(pc), _) if pawn(pc) => true,
                    (Some(pc), Some(respawn)) => {
                        if r.spawn_pressed.is_none_or(|t| t.elapsed().as_secs() >= 10) {
                            create_player_if_missing(e, pc, r.spawn_pressed.is_none());
                            crate::log("bench: no character; pressing Spawn (default character, region 0)");
                            unsafe { respawn(pc, -1, 0) };
                            r.spawn_pressed = Some(Instant::now());
                        }
                        false
                    }
                    (Some(_), None) => {
                        crate::log("bench: spawn: ServerRequestRespawnAtPoint not in the PDB; waiting for a pawn");
                        pawn(pc.unwrap())
                    }
                    (None, _) => false,
                },
                Step::Join(address) => match (pc, any_controller(e)) {
                    (Some(_), _) => true,
                    (None, Some(menu)) => {
                        // Again only from a world that is not connecting or loading: a
                        // second `open` would cancel a join in progress.
                        let mode = e.net_mode.map(|f| unsafe { f(menu) });
                        let loading = unsafe { *(e.async_loading as *const bool) };
                        if r.join_sent.is_none_or(|t| t.elapsed().as_secs() >= 30 && mode == Some(0) && !loading) {
                            let shown = address.split('?').next().unwrap_or("");
                            crate::log(&format!("bench: joining {shown} (net mode {mode:?})"));
                            let out = console(e, menu, &format!("open {address}"));
                            crate::log(&format!("bench: open -> {}", if out.is_empty() { "(no output)" } else { &out }));
                            r.join_sent = Some(Instant::now());
                        }
                        false
                    }
                    (None, None) => false,
                },
                Step::Wait(secs) => elapsed >= *secs,
                Step::Cmd(c) if e.exe == Exe::Client => match pc {
                    Some(pc) => {
                        let out = console(e, pc, c);
                        crate::log(&format!("bench: `{}` -> {}", redact(c), if out.is_empty() { "(no output)" } else { &out }));
                        true
                    }
                    None => false,
                },
                Step::Cmd(c) => match (&e.rcon, &r.pending) {
                    (None, _) => {
                        crate::log(&format!("bench: `{c}` skipped, no RCON on the command line"));
                        true
                    }
                    (Some((port, pw)), None) => {
                        let slot = Arc::new(Mutex::new(None));
                        let (port, pw, c, out) = (*port, pw.clone(), c.clone(), slot.clone());
                        std::thread::spawn(move || *out.lock().unwrap() = Some(rcon::command(port, &pw, &c)));
                        r.pending = Some(slot);
                        false
                    }
                    (Some(_), Some(slot)) => match slot.lock().unwrap().take() {
                        Some(reply) => {
                            crate::log(&format!("bench: RCON `{c}` -> {reply:?}"));
                            true
                        }
                        None => false,
                    },
                },
                Step::Look { pitch, yaw } => match pc {
                    Some(pc) => {
                        let f: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
                        unsafe { f(pc, &[*pitch, *yaw, 0.0]) };
                        true
                    }
                    None => false,
                },
                Step::Where => match (pc, fields()) {
                    (Some(pc), Some(f)) => {
                        let read = |p: *const u8, off: usize| unsafe { *(p.add(off) as *const usize) } as *const u8;
                        let view = unsafe { *((pc as *const u8).add(f.control_rotation) as *const [f32; 3]) };
                        let pawn = read(pc as *const u8, f.pawn);
                        let root = if pawn.is_null() { std::ptr::null() } else { read(pawn, f.root_component) };
                        if root.is_null() {
                            crate::log("bench: where: no pawn yet");
                        } else {
                            let [x, y, z] = unsafe { *(root.add(f.relative_location) as *const [f32; 3]) };
                            crate::log(&format!("bench: where: cmd cheat SetPlayerPos {x:.0} {y:.0} {z:.0} / look {:.1} {:.1}", view[0], view[1]));
                        }
                        true
                    }
                    (Some(_), None) => true,
                    (None, _) => false,
                },
                Step::Viewers(n) => {
                    if e.tick_stasis.is_none() {
                        crate::log("bench: viewers: TickStasisForCharacter not in this exe's PDB");
                    } else {
                        let creatures = creature_locations(e);
                        let spots = spread(&creatures, *n as usize);
                        crate::log(&format!("bench: {} fake players spread over {} creatures", spots.len(), creatures.len()));
                        *VIEWERS.lock().unwrap() = spots;
                    }
                    true
                }
                Step::Begin(name) => {
                    r.recording = Some(begin(r, name));
                    true
                }
                Step::End => {
                    if let Some(rec) = r.recording.take() {
                        end(e, r, rec);
                    }
                    true
                }
                Step::Quit => {
                    crate::log("bench: done, closing");
                    unsafe { (e.exit)(false) };
                    r.next = r.steps.len();
                    return;
                }
            }
        };
        if !done {
            if !r.waiting_logged {
                crate::log(&format!("bench: waiting on step {}: {}", r.next + 1, redact(&format!("{s:?}"))));
                r.waiting_logged = true;
            }
            let (since, at_tick) = r.progress;
            if !timed(&s) && since.elapsed().as_secs() >= STALL_SECS && r.ticks - at_tick >= STALL_TICKS {
                let shows = r.shown.as_ref().map(|s| s.to_string()).unwrap_or_default();
                let why = format!("step {} ({}) made no progress for {} s; the game shows {shows}", r.next + 1, redact(&format!("{s:?}")), since.elapsed().as_secs());
                fail(e, r, &why);
            }
            return;
        }
        r.progress = (Instant::now(), r.ticks);
        r.next += 1;
        r.since = Instant::now();
        r.waiting_logged = false;
        r.pending = None;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn redact_hides_passwords() {
        assert_eq!(super::redact(r#"Join("127.0.0.1:7777?Password=abc1")"#), r#"Join("127.0.0.1:7777?Password=***")"#);
        assert_eq!(super::redact("EnableCheats xyz"), "EnableCheats ***");
        assert_eq!(super::redact("a?ServerPassword=p?ServerAdminPassword=q?RCON=1"), "a?ServerPassword=***?ServerAdminPassword=***?RCON=1");
        assert_eq!(super::redact("cheat God"), "cheat God");
    }
}
