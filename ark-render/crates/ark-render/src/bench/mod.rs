//! Central UGameEngine::Tick owner, Engine/Fields setup, install(), and -arkbench step runner.
mod access;
mod autojoin;
pub(crate) mod agent_hooks;
mod combat;
pub(crate) mod probe;
mod record;
mod ui;

pub(crate) use autojoin::{has_pending_ipc_join, on_deactivate, queue_reconnect};
pub use combat::note_impact;
pub(crate) use crate::ue::switch_value;
use access::*;
use autojoin::*;
use combat::*;
use probe::*;
use record::*;
pub(crate) use record::process_cpu;

use crate::bench_script::{self, Step};
use crate::game::slot;
use crate::sampler::{Counts, Sampler};
use crate::ue::{FString, function_name, read_fstring, redact_secrets};
use crate::Exe;
use arkrcon as rcon;
use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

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
/// `UObject::FindFunction(FName)`: what an RPC stub calls before `ProcessEvent`, which
/// crashes on the null it returns when the object's class lacks the function (a joined
/// client's first controller, before the server's ShooterPlayerController arrives).
type FindFunction = unsafe extern "system" fn(*const c_void, u64) -> *mut c_void;
const NM_CLIENT: i32 = 3;
/// `ENetMode::NM_ListenServer`: a listen host's world (`NM_Standalone` = 0 is the main menu).
const NM_LISTEN_SERVER: i32 = 2;
pub const SYM_RESPAWN: &str = "?ServerRequestRespawnAtPoint@AShooterPlayerController@@QEAAXHH@Z";
pub const SYM_CREATE_PLAYER: &str = "?ServerRequestCreateNewPlayer@AShooterPlayerState@@QEAAXUFPrimalPlayerCharacterConfigStructReplicated@@@Z";
/// The FName globals those two stubs look their UFunction up by.
pub const SYM_RESPAWN_NAME: &str = "?SHOOTERGAME_ServerRequestRespawnAtPoint@@3VFName@@A";
pub const SYM_CREATE_PLAYER_NAME: &str = "?SHOOTERGAME_ServerRequestCreateNewPlayer@@3VFName@@A";
pub const SYM_FIND_FUNCTION: &str = "?FindFunction@UObject@@QEBAPEAVUFunction@@VFName@@@Z";
pub const SYM_GET_VIEWPORT_CLIENT: &str = "?GetViewportClient@UShooterGameViewportClient@@SAPEAV1@PEAVUWorld@@@Z";
pub const SYM_GET_UI_SCENE: &str = "?GetUISceneFromClass@UShooterGameViewportClient@@QEAAPEAVUPrimalUI@@V?$TSubclassOf@VUPrimalUI@@@@PEAVAShooterPlayerController@@@Z";
pub const SYM_UI_SPAWN_CLASS: &str = "?StaticClass@UUI_Spawn@@SAPEAVUClass@@XZ";
pub const SYM_UI_SPAWN_REMOVE: &str = "?RemoveFromViewport@UUI_Spawn@@UEAAXXZ";
pub const SYM_UI_MAIN_MENU_CLASS: &str = "?StaticClass@UUI_MainMenu@@SAPEAVUClass@@XZ";
pub const SYM_UI_MAIN_MENU_CLICKED: &str = "?ClickedButton@UUI_MainMenu@@UEAAXPEAVUWidget@@@Z";
pub const SYM_UI_LIST_SESSIONS_CLASS: &str = "?StaticClass@UUI_ListSessions@@SAPEAVUClass@@XZ";

type GetViewportClient = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type GetUISceneFromClass = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
type RemoveFromViewport = unsafe extern "system" fn(*mut c_void);
type ClickedButtonFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type UseInventoryItem = unsafe extern "system" fn(*mut c_void, *mut c_void, u64);
type UseInventoryItemWithItem = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u64, i32);
type FNameToString = unsafe extern "system" fn(*const c_void, *mut FString);
/// A player controller's input handler that takes no arguments.
type PlayerInput = unsafe extern "system" fn(*mut c_void);
type SetRunningFn = unsafe extern "system" fn(*mut c_void, bool);
type MoveForwardFn = unsafe extern "system" fn(*mut c_void, f32);
type AddMovementInputFn = unsafe extern "system" fn(*mut c_void, *const [f32; 3], f32, bool);
type DropAllItemsFn = unsafe extern "system" fn(*mut c_void, *const FString, *const FString);
pub const SYM_MELEE_FX: &str = "?ClientSpawnMeleeEffects_Implementation@AShooterWeapon@@UEAAXVFVector@@0@Z";
pub const SYM_START_FIRE: &str = "?OnStartFire@AShooterPlayerController@@QEAAXXZ";
pub const SYM_STOP_FIRE: &str = "?OnStopFire@AShooterPlayerController@@QEAAXXZ";
pub const SYM_ON_RELOAD: &str = "?OnReload@AShooterCharacter@@QEAAXXZ";
pub const SYM_SET_RUNNING: &str = "?SetRunning@APrimalCharacter@@UEAAX_N@Z";
pub const SYM_MOVE_FORWARD: &str = "?MoveForward@APrimalCharacter@@UEAAXM@Z";
pub const SYM_ADD_MOVEMENT: &str = "?AddMovementInput@APawn@@UEAAXVFVector@@M_N@Z";
pub const SYM_DROP_ALL_ITEMS: &str = "?ServerRequestDropAllItems@AShooterPlayerController@@QEAAXAEBVFString@@0@Z";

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
    find_function: Option<FindFunction>,
    respawn_name: Option<usize>,
    create_player_name: Option<usize>,
    net_mode: Option<GetNetMode>,
    map_name: Option<GetMapName>,
    malloc: Option<Malloc>,
    get_viewport_client: Option<GetViewportClient>,
    get_ui_scene: Option<GetUISceneFromClass>,
    ui_spawn_class: Option<StaticClass>,
    ui_spawn_remove: Option<RemoveFromViewport>,
    ui_main_menu_class: Option<StaticClass>,
    ui_main_menu_clicked: Option<ClickedButtonFn>,
    ui_list_sessions_class: Option<StaticClass>,
    /// `AShooterPlayerController::OnStartFire` / `OnStopFire`: the fire button's press
    /// and release, as the input binding calls them (client).
    start_fire: Option<PlayerInput>,
    stop_fire: Option<PlayerInput>,
    /// `AShooterCharacter::OnReload`: the R key handler on the pawn (client).
    on_reload: Option<PlayerInput>,
    /// `APrimalCharacter::SetRunning(bool)`, `MoveForward(f32)` and `APawn::AddMovementInput`: kiting movement (client).
    set_running: Option<SetRunningFn>,
    move_forward: Option<MoveForwardFn>,
    add_movement: Option<AddMovementInputFn>,
    drop_all_items: Option<DropAllItemsFn>,
    /// `AShooterPlayerController::OnUseItemSlot<0..9>`: hotbar keys 1..0 (client).
    use_slot: [Option<PlayerInput>; 10],
    /// `FName::ToString(FString&)`, for naming what the `attack` step hits and holds.
    fname_to_string: Option<FNameToString>,
    /// `AShooterPlayerController::ServerRequestInventoryUseItem(inventory, FItemNetID)`:
    /// the RPC stub double-clicking an inventory item sends (the 8-byte id goes by value).
    use_item: Option<UseInventoryItem>,
    /// `AShooterPlayerController::ServerRequestInventoryUseItemWithItem(inv, item1, item2, extra)`:
    /// dragging an ammo item onto a weapon item in the player's inventory.
    use_item_with_item: Option<UseInventoryItemWithItem>,
    /// The client's hit effects the `fight` step counts, and `FHitResult::GetActor`.
    bone_name: Option<GetBoneName>,
    item_broken: Option<unsafe extern "system" fn(*const u8) -> bool>,
    start_reload: Option<unsafe extern "system" fn(*mut c_void, bool)>,
    bone_location: Option<GetBoneLocation>,
    melee_fx: Option<usize>,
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
    player: Option<usize>,
    password_to_enter: Option<usize>,
    /// `USceneComponent::ComponentToWorld` and `APlayerState::PlayerName`, client only:
    /// where the player stands and who they are, for the play-session timeline.
    component_to_world: Option<usize>,
    player_name: Option<usize>,
}

fn fields() -> Option<&'static Fields> {
    static F: OnceLock<Option<Fields>> = OnceLock::new();
    F.get_or_init(|| {
        if crate::exe() != Some(crate::Exe::Server) {
            // The client is the build this DLL was generated from: offsets are constants.
            use crate::game::field::*;
            return Some(Fields {
                pawn: AController_Pawn,
                control_rotation: AController_ControlRotation,
                root_component: AActor_RootComponent,
                relative_location: USceneComponent_RelativeLocation,
                player_state: AController_PlayerState,
                my_player_data: AShooterPlayerState_MyPlayerData,
                player: Some(APlayerController_Player),
                password_to_enter: Some(ULocalPlayer_PasswordToEnter),
                component_to_world: Some(USceneComponent_ComponentToWorld),
                player_name: Some(APlayerState_PlayerName),
            });
        }
        // The server is another build; read its PDB once (bench runs only).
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
                crate::log(&format!("bench: server field offsets read in {:?}: {v:x?}", t.elapsed()));
                Some(Fields {
                    pawn: v[0],
                    control_rotation: v[1],
                    root_component: v[2],
                    relative_location: v[3],
                    player_state: v[4],
                    my_player_data: v[5],
                    player: None,
                    password_to_enter: None,
                    component_to_world: None,
                    player_name: None,
                })
            }
            Err(e) => {
                say(&format!("field offsets: {e}"));
                None
            }
        }
    })
    .as_ref()
}

/// Writes `pw` into `ULocalPlayer::PasswordToEnter` (`FString`), which
/// `ULocalPlayer::GetSessionConnectionToken()` appends as `|||<pw>` to the Steam login token
/// checked by `AShooterGameSession::ApproveLogin`.
fn set_local_player_password(e: &Engine, pc: *mut c_void, pw: &str) -> bool {
    let (Some(f), Some(malloc)) = (fields(), e.malloc) else {
        return false;
    };
    let (Some(player_off), Some(pw_off)) = (f.player, f.password_to_enter) else {
        return false;
    };
    let lp = unsafe { *((pc as *const u8).add(player_off) as *const *mut u8) };
    if lp.is_null() {
        return false;
    }
    let fs = unsafe { &mut *(lp.add(pw_off) as *mut FString) };
    if !fs.data.is_null() {
        unsafe { (e.free)(fs.data as *mut c_void) };
        fs.data = std::ptr::null_mut();
        fs.num = 0;
        fs.max = 0;
    }
    if pw.is_empty() {
        return true;
    }
    let utf16: Vec<u16> = pw.encode_utf16().chain(std::iter::once(0)).collect();
    let buf = unsafe { malloc(utf16.len() * 2, 0) } as *mut u16;
    if buf.is_null() {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(utf16.as_ptr(), buf, utf16.len()) };
    fs.data = buf;
    fs.num = utf16.len() as i32;
    fs.max = utf16.len() as i32;
    true
}

/// Extracts optional `?Password=...` or `?ServerPassword=...` from a join target, returning
/// `(clean_address, password)`.
fn split_join_password(raw: &str) -> (String, Option<String>) {
    let mut parts = raw.split('?');
    let base = parts.next().unwrap_or("").to_string();
    let mut keep = Vec::new();
    let mut pw = None;
    for opt in parts {
        if let Some((k, v)) = opt.split_once('=') {
            if k.eq_ignore_ascii_case("Password") || k.eq_ignore_ascii_case("ServerPassword") {
                if !v.is_empty() {
                    pw = Some(v.to_string());
                }
                continue;
            }
        }
        if !opt.is_empty() {
            keep.push(opt);
        }
    }
    let clean = if keep.is_empty() {
        base
    } else {
        format!("{base}?{}", keep.join("?"))
    };
    (clean, pw)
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
    /// Exact CPU clock cycles executed by game thread and render thread (QueryThreadCycleTime;
    /// pauses during OS preemption and is completely invariant to GPU load).
    thread_cycles: [u64; 2],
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
    /// Character creation was confirmed (once per connection on a joined client).
    player_created: bool,
    /// A load in progress: when it began (seconds after launch) and when loading last
    /// went quiet. It flickers within one load, so a load ends after a second of quiet.
    load: Option<(f64, Option<Instant>)>,
    /// When the last engine tick ran, and the game thread's samples as of about a
    /// second before it: a long gap between ticks is the game frozen, and the samples
    /// since then say where.
    tick_at: Option<Instant>,
    baseline: Option<(Instant, Counts)>,
    join_sent: Option<Instant>,
    join_retry_after: Option<Instant>,
    join_failures: u32,
    /// When `find-server` first saw a matching row (gives other maps a moment to stream in).
    browser_first_match: Option<Instant>,
    /// Rows `scroll-list` has seen built so far.
    browser_rows: usize,
    /// Seconds from launch until the main menu, the game world, and the player's body
    /// first appeared: how long ARK takes to become playable.
    reached: [Option<f64>; 3],
    /// What the game is showing, as last logged; a change is progress.
    shown: Option<Shown>,
    /// The last progress (a step done or a change in `shown`) and the engine tick then.
    progress: (Instant, u64),
    ticks: u64,
    /// The `attack` step in progress.
    attack: Option<Attack>,
    /// The `shoot-reload` step in progress.
    shoot_reload: Option<ShootReloadState>,
    /// Warm-client `serve` state: last status publish, last req poll, announced flag, and active request.
    serve_status_at: Option<Instant>,
    serve_poll_at: Option<Instant>,
    serve_announced: bool,
    serve_req: Option<(String, Instant, u64)>,
    /// The `fight` step in progress.
    fight: Option<Fight>,
    /// The UI proof step in progress (`phone`, `wheel-open`, `ui-dump`, ...).
    ui: ui::UiStep,
}

/// One `fight` step: a fight as a player has it, measured from both ends.

#[derive(Clone, PartialEq)]
struct Shown {
    world: usize,
    /// The local controller's address; with `world` it says when to read the map name
    /// again (a new world can land at the old one's address).
    pc: usize,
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

pub fn is_bench_mode() -> bool {
    crate::has_switch("-arkbench") || crate::has_switch("-arkbenchwatch")
}

/// A headless or bench client with this switch (the Wine client on the test host, which in-game
/// probes drive: `vps client <script> --extra "-arkplayerhooks"`) installs every player-facing
/// hook a player's client installs: chat, the mod panel's download text, the join mod check and
/// mod-ready hooks, the wheel. Without it a perf bench keeps skipping them.
pub const PLAYER_HOOKS_SWITCH: &str = "-arkplayerhooks";

/// Pure gate: a run that measures the client (headless or bench) skips the player hooks unless
/// it asked for them.
pub fn skips_player_hooks_in(headless: bool, bench: bool, player_hooks: bool) -> bool {
    (headless || bench) && !player_hooks
}

/// Whether this process skips the player-facing hooks (`PLAYER_HOOKS_SWITCH`).
pub fn skips_player_hooks() -> bool {
    skips_player_hooks_in(crate::headless::requested(), is_bench_mode(), crate::has_switch(PLAYER_HOOKS_SWITCH))
}

pub fn requested() -> bool {
    is_bench_mode() || has_startup_join_request()
}

/// Optional query port override from live `ark-join-now.txt` IPC.
static IPC_QPORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
static IPC_JOIN_PENDING: AtomicBool = AtomicBool::new(false);
static IPC_WATCHER_STARTED: AtomicBool = AtomicBool::new(false);

type GetSessionTokenFn = unsafe extern "system" fn(*mut c_void, *mut FString, *const c_void) -> *mut FString;
type BytesToHexFn = unsafe extern "system" fn(*mut FString, *const u8, i32) -> *mut FString;
type SteamUserFn = unsafe extern "C" fn() -> *mut c_void;
type InitiateGameConnFn = unsafe extern "system" fn(*mut c_void, *mut u8, i32, u64, u32, u16, bool) -> i32;

static ORIG_GET_SESSION_TOKEN: OnceLock<GetSessionTokenFn> = OnceLock::new();
static BYTES_TO_HEX: OnceLock<BytesToHexFn> = OnceLock::new();
/// `(server_steam_id, ipv4_host_order, game_port)` fetched via A2S_INFO for `-arkjoin`.
static STEAM_JOIN_TARGET: Mutex<Option<(u64, u32, u16)>> = Mutex::new(None);

unsafe extern "system" fn get_session_token_hook(
    this: *mut c_void,
    out: *mut FString,
    uid: *const c_void,
) -> *mut FString {
    crate::join::on_connect_substate(ark_contracts::join::StageSubstate::ConnectTicketSigned);
    let orig = ORIG_GET_SESSION_TOKEN.get().expect("set before patching");
    let ret = unsafe { orig(this, out, uid) };
    // Normal server-browser joins already return a populated Steam ticket; leave untouched.
    if !ret.is_null() && unsafe { (*ret).num } > 1 {
        return ret;
    }
    // Used once: a later join to another server must not get this server's ticket.
    let target = STEAM_JOIN_TARGET.lock().ok().and_then(|mut g| g.take());
    let Some((known_id, ipv4_host, game_port)) = target else {
        return ret;
    };
    // The join may have started on an earlier answer; a lookup that finished since knows
    // the server's current ID.
    let game = std::net::SocketAddrV4::new(ipv4_host.into(), game_port);
    let server_steam_id = crate::modsync::owner_of(game).unwrap_or(known_id);
    let Some(bytes_to_hex) = BYTES_TO_HEX.get() else {
        return ret;
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    let steam_mod = unsafe { GetModuleHandleA(b"steam_api64.dll\0".as_ptr()) };
    if steam_mod.is_null() {
        crate::log("autojoin: steam_api64.dll not loaded; cannot sign Steam ticket");
        return ret;
    }
    let Some(steam_user_ptr) = (unsafe { GetProcAddress(steam_mod, b"SteamUser\0".as_ptr()) }) else {
        crate::log("autojoin: SteamUser export missing");
        return ret;
    };
    let steam_user_fn: SteamUserFn = unsafe { std::mem::transmute(steam_user_ptr) };
    let user = unsafe { steam_user_fn() };
    if user.is_null() {
        crate::log("autojoin: SteamUser() returned null (is Steam running?)");
        return ret;
    }
    // ISteamUser::InitiateGameConnection is vtable slot 3 (+0x18), verified at ShooterGame+0x03a87cf7.
    let vtbl = unsafe { *(user as *const *const usize) };
    let init_conn: InitiateGameConnFn = unsafe { std::mem::transmute(*vtbl.add(3)) };
    let mut blob = [0u8; 2048];
    let len = unsafe {
        init_conn(
            user,
            blob.as_mut_ptr(),
            blob.len() as i32,
            server_steam_id,
            ipv4_host,
            game_port,
            false,
        )
    };
    if len <= 0 || len as usize > blob.len() {
        crate::log(&format!("autojoin: InitiateGameConnection returned {len} bytes"));
        crate::diag::event("steam_ticket_failed", &format!("InitiateGameConnection={len}"), "");
        return ret;
    }
    crate::log(&format!(
        "autojoin: signed Steam auth ticket ({len} bytes) for server {server_steam_id}"
    ));
    crate::diag::event(
        "steam_ticket",
        "signed Steam auth ticket via InitiateGameConnection",
        &format!("\"bytes\":{len},\"server_steam_id\":\"{server_steam_id}\""),
    );
    unsafe { bytes_to_hex(out, blob.as_ptr(), len) }
}

pub fn install(install_steam_join_hooks: bool) {
    let Some(exe) = crate::exe() else {
        say("not inside ShooterGame.exe or ShooterGameServer.exe");
        return;
    };
    let bench_mode = is_bench_mode();
    let path = crate::exe_dir().join("ark-bench.txt");
    let mut startup_req = None;
    let steps = if !bench_mode {
        // On a mid-game hot-swap, do not re-arm startup requests from disk or argv
        // (any unfinished join is restored via `take_carryover_join`).
        if !crate::host::is_hotswap() {
            startup_req = take_startup_join_request();
        }
        Ok(Vec::new())
    } else if crate::has_switch("-arkbenchwatch") {
        Ok(Vec::new())
    } else {
        std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| bench_script::parse(&t))
    };
    let steps = match steps {
        Ok(s) => s,
        Err(e) => {
            let why = format!("no script: {}: {e}", path.display());
            say(&why);
            // run.ts closes the game on this; otherwise it sits in the menu until killed.
            crate::diag::event("failed", &why, "");
            return;
        }
    };
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.addr_of(base, name);
    let (Some(tick), Some(world), Some(async_loading), Some(get_pc), Some(free), Some(exit)) = (
        at("?Tick@UGameEngine@@UEAAXM_N@Z"),
        at("?GWorld@@3VUWorldProxy@@A"),
        at("?GIsAsyncLoading@@3_NA"),
        at("?GetPlayerController@UGameplayStatics@@SAPEAVAPlayerController@@PEAVUObject@@H@Z"),
        at("?Free@FMemory@@SAXPEAX@Z"),
        at("?RequestExit@FWindowsPlatformMisc@@SAX_N@Z"),
    ) else {
        say("symbols missing");
        return;
    };
    let vts: Vec<usize> = ["??_7UShooterEngine@@6BUObject@@@", "??_7UGameEngine@@6BUObject@@@"]
        .into_iter()
        .filter_map(at)
        .collect();
    let tick_orig_slot = std::sync::atomic::AtomicUsize::new(0);
    if unsafe { crate::host::register_engine_tick(&vts, tick, engine_tick, &tick_orig_slot) }.is_err() {
        say("no engine vtable holds UGameEngine::Tick");
        return;
    }
    if exe == Exe::Client && install_steam_join_hooks {
        if let (Some(vt), Some(orig_tok), Some(b2h)) = (
            at("??_7FOnlineSessionSteam@@6B@"),
            at("?GetSessionConnectionToken@FOnlineSessionSteam@@UEAA?AVFString@@AEBVFUniqueNetId@@@Z"),
            at("?BytesToHex@@YA?AVFString@@PEBEH@Z"),
        ) {
            ORIG_GET_SESSION_TOKEN.get_or_init(|| unsafe { std::mem::transmute::<usize, GetSessionTokenFn>(orig_tok) });
            BYTES_TO_HEX.get_or_init(|| unsafe { std::mem::transmute::<usize, BytesToHexFn>(b2h) });
            let slot = std::sync::atomic::AtomicUsize::new(0);
            if unsafe { crate::host::hook_vtable(vt, 256, orig_tok, get_session_token_hook as GetSessionTokenFn as usize, &slot) }.is_ok() {
                crate::log("autojoin: hooked FOnlineSessionSteam::GetSessionConnectionToken");
            }
        }
        if let (Some(vt), Some(get_size)) = (
            at("??_7?$CCallback@VFOnlineAsyncTaskManagerSteam@@UGameServerChangeRequested_t@@$0A@@@6B@"),
            at("?GetCallbackSizeBytes@?$CCallback@VFOnlineAsyncTaskManagerSteam@@UGameServerChangeRequested_t@@$0A@@@MEAAHXZ"),
        ) {
            if unsafe { *((vt + 2 * 8) as *const usize) } == get_size {
                let hook = on_game_server_change_requested as SteamCallbackRunFn as usize;
                let s0 = std::sync::atomic::AtomicUsize::new(0);
                let s1 = std::sync::atomic::AtomicUsize::new(0);
                if unsafe {
                    crate::host::hook_vtable_slot(vt, 0, hook, &s0).is_ok()
                        && crate::host::hook_vtable_slot(vt, 1, hook, &s1).is_ok()
                } {
                    crate::log("steamjoin: hooked CCallback<GameServerChangeRequested_t>::Run (slots 0, 1)");
                }
            }
        }
        if SUPPRESS_STARTUP_STEAM_CONNECT.load(Relaxed) {
            if let (Some(vt), Some(orig_fin)) = (
                at("??_7FOnlineAsyncEventSteamInviteAccepted@@6B@"),
                at("?Finalize@FOnlineAsyncEventSteamInviteAccepted@@UEAAXXZ"),
            ) {
                ORIG_INVITE_FINALIZE.get_or_init(|| unsafe { std::mem::transmute::<usize, InviteFinalizeFn>(orig_fin) });
                let slot = std::sync::atomic::AtomicUsize::new(0);
                if unsafe { crate::host::hook_vtable(vt, 16, orig_fin, invite_finalize_hook as InviteFinalizeFn as usize, &slot) }.is_ok() {
                    crate::log("steamjoin: hooked FOnlineAsyncEventSteamInviteAccepted::Finalize for +connect");
                }
            }
        }
    }
    let rcon = rcon::from_command_line(&crate::command_line());
    if exe == Exe::Server && rcon.is_none() {
        say("no ?RCONPort=...?ServerAdminPassword=... in the map URL; `cmd` steps will be skipped");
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
                find_function: at(SYM_FIND_FUNCTION).map(|a| std::mem::transmute::<usize, FindFunction>(a)),
                respawn_name: at(SYM_RESPAWN_NAME),
                create_player_name: at(SYM_CREATE_PLAYER_NAME),
                malloc: at("?Malloc@FMemory@@SAPEAX_KI@Z").map(|a| std::mem::transmute::<usize, Malloc>(a)),
                net_mode: at("?GetNetMode@AActor@@QEBA?AW4ENetMode@@XZ").map(|a| std::mem::transmute::<usize, GetNetMode>(a)),
                map_name: at("?GetMapName@UWorld@@QEBA?BVFString@@XZ").map(|a| std::mem::transmute::<usize, GetMapName>(a)),
                get_viewport_client: at(SYM_GET_VIEWPORT_CLIENT).map(|a| std::mem::transmute::<usize, GetViewportClient>(a)),
                get_ui_scene: at(SYM_GET_UI_SCENE).map(|a| std::mem::transmute::<usize, GetUISceneFromClass>(a)),
                ui_spawn_class: at(SYM_UI_SPAWN_CLASS).map(|a| std::mem::transmute::<usize, StaticClass>(a)),
                ui_spawn_remove: at(SYM_UI_SPAWN_REMOVE).map(|a| std::mem::transmute::<usize, RemoveFromViewport>(a)),
                ui_main_menu_class: at(SYM_UI_MAIN_MENU_CLASS).map(|a| std::mem::transmute::<usize, StaticClass>(a)),
                ui_main_menu_clicked: at(SYM_UI_MAIN_MENU_CLICKED).map(|a| std::mem::transmute::<usize, ClickedButtonFn>(a)),
                ui_list_sessions_class: at(SYM_UI_LIST_SESSIONS_CLASS).map(|a| std::mem::transmute::<usize, StaticClass>(a)),
                start_fire: at(SYM_START_FIRE).map(|a| std::mem::transmute::<usize, PlayerInput>(a)),
                stop_fire: at(SYM_STOP_FIRE).map(|a| std::mem::transmute::<usize, PlayerInput>(a)),
                on_reload: at(SYM_ON_RELOAD).map(|a| std::mem::transmute::<usize, PlayerInput>(a)),
                set_running: at(SYM_SET_RUNNING).map(|a| std::mem::transmute::<usize, SetRunningFn>(a)),
                move_forward: at(SYM_MOVE_FORWARD).map(|a| std::mem::transmute::<usize, MoveForwardFn>(a)),
                add_movement: at(SYM_ADD_MOVEMENT).map(|a| std::mem::transmute::<usize, AddMovementInputFn>(a)),
                drop_all_items: at(SYM_DROP_ALL_ITEMS).map(|a| std::mem::transmute::<usize, DropAllItemsFn>(a)),
                use_item: at("?ServerRequestInventoryUseItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z")
                    .map(|a| std::mem::transmute::<usize, UseInventoryItem>(a)),
                use_item_with_item: at("?ServerRequestInventoryUseItemWithItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@1H@Z")
                    .map(|a| std::mem::transmute::<usize, UseInventoryItemWithItem>(a)),
                fname_to_string: at("?ToString@FName@@QEBAXAEAVFString@@@Z").map(|a| std::mem::transmute::<usize, FNameToString>(a)),
                use_slot: crate::agent::play::SYMS_USE_SLOT.map(|name| at(name).map(|a| std::mem::transmute::<usize, PlayerInput>(a))),
                start_reload: at("?StartReload@AShooterWeapon@@UEAAX_N@Z").map(|a| std::mem::transmute::<usize, unsafe extern "system" fn(*mut c_void, bool)>(a)),
                item_broken: at("?IsBroken@UPrimalItem@@QEBA_NXZ").map(|a| std::mem::transmute::<usize, unsafe extern "system" fn(*const u8) -> bool>(a)),
                bone_name: at("?GetBoneName@USkinnedMeshComponent@@QEBA?AVFName@@H@Z").map(|a| std::mem::transmute::<usize, GetBoneName>(a)),
                bone_location: at("?GetBoneLocation@USkinnedMeshComponent@@QEBA?AVFVector@@VFName@@H@Z").map(|a| std::mem::transmute::<usize, GetBoneLocation>(a)),
                melee_fx: at(SYM_MELEE_FX),
            })
            .ok();
    }
    // Restore any in-flight join carried over across a mid-game payload hot-swap,
    // or queue the startup join request through the single JoinCoordinator intake.
    if crate::host::is_hotswap() {
        if let Some(raw) = crate::host::take_carryover_join() {
            crate::log("arkjoin: restored in-flight join after payload hot-swap");
            restore_carryover_join(&raw);
        }
    } else if let Some((req, label)) = startup_req {
        crate::log(&format!("autojoin: armed ({label}), engine tick hooked"));
        accept_join_request(req, label);
    } else if !bench_mode {
        crate::log("diag: client engine tick hooked (live profiler, F1 console, join IPC ready)");
    } else {
        say(&format!("{:?}, {} steps from {}, engine tick hooked", exe, steps.len(), path.display()));
    }
    if bench_mode {
        // On a mid-game hot-swap in serve mode, resume straight at `Step::Serve` so we
        // don't replay initial menu/browser steps while completing a carried-over join.
        let initial_next = if crate::host::is_hotswap() {
            steps.iter().position(|s| matches!(s, Step::Serve)).unwrap_or(0)
        } else {
            0
        };
        // DllMain runs on the main thread (we are a static import), which becomes the
        // game thread. The watch thread starts now so a start-up that never reaches the
        // first tick still reports where it is; it only runs once the loader lock is free.
        STARTUP_THREAD.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
        std::thread::spawn(watch);
        *RUN.lock().unwrap() = Some(Run {
            steps,
            next: initial_next,
            since: Instant::now(),
            recording: None,
            waiting_logged: false,
            pending: None,
            sampler: None,
            spawn_pressed: None,
            player_created: false,
            load: None,
            tick_at: None,
            baseline: None,
            join_sent: None,
            join_retry_after: None,
            join_failures: 0,
            browser_first_match: None,
            browser_rows: 0,
            reached: [None; 3],
            shown: None,
            progress: (Instant::now(), 0),
            ticks: 0,
            attack: None,
            shoot_reload: None,
            serve_status_at: None,
            serve_poll_at: None,
            serve_announced: false,
            serve_req: None,
            fight: None,
            ui: Default::default(),
        });
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstChangeNotificationW(path_name: *const u16, watch_subtree: i32, notify_filter: u32) -> *mut c_void;
    fn FindNextChangeNotification(change_handle: *mut c_void) -> i32;
    fn FindCloseChangeNotification(change_handle: *mut c_void) -> i32;
}

/// Pending typed join/reconnect request, kept in memory (passwords scrubbed on consume/drop).
/// Fed by `openark-join-request.json`, agent pipe, Steam `+connect`, handover reconnect,
/// mod retry, or legacy shims.
static PENDING_JOIN: Mutex<Option<ark_contracts::join::JoinRequest>> = Mutex::new(None);


unsafe extern "system" fn engine_tick(this: *mut c_void, dt: f32, idle: bool) {
    let wall_now = Instant::now();
    let e = ENGINE.get().expect("hooked only after ENGINE is set");
    let perf_on = crate::stream_config::perf_hooks_active();
    LAST_TICK_MS.store(crate::diag::elapsed_ms(), Relaxed);
    if perf_on {
        crate::focusfix::record_game_thread();
    }
    crate::diag::on_game_tick(this);
    crate::agent::on_game_tick(dt);
    // Tiny: mods load from Content/Mods, not Steam subscriptions (joins and live adds mount).
    crate::modsync::local_mods::on_game_tick();
    poll_diag_context(e);
    if e.exe == Exe::Client {
        poll_ipc_join(e);
    }
    if perf_on {
        if e.exe == Exe::Client {
            crate::browserfix::on_game_tick();
            crate::cpufix::search_lists::on_game_tick();
            crate::cpufix::game_first::on_game_tick();
            let pc = controller(e);
            crate::livemods::tick(pc);
            crate::map::tick_local(pc);
        }
    }
    if is_bench_mode() {
        if let Ok(mut run) = RUN.try_lock() {
            if let Some(r) = run.as_mut() {
                step(e, r);
            }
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
    if e.exe == Exe::Client {
        crate::hooks::on_engine_tick();
        if !crate::has_switch("-benchmark") {
            let world = unsafe { *(e.world as *const usize) };
            if world >= 0x10000 {
                let game_s = unsafe { *((world + crate::game::field::UWorld_TimeSeconds) as *const f64) };
                let real_s = unsafe { *((world + crate::game::field::UWorld_RealTimeSeconds) as *const f64) };
                crate::diag::record_world_clock(world, game_s, real_s, wall_now, idle);
            }
        }
    }
    if RECORDING.load(Relaxed) != 0 {
        TICK_US.lock().unwrap().push(t.elapsed().as_micros().min(u32::MAX as u128) as u32);
    }
}


fn step(e: &Engine, r: &mut Run) {
    if r.sampler.is_none() {
        r.sampler = start_sampler();
    }
    r.ticks += 1;
    // A frozen game thread is busy (a blocking load, a handshake), not stuck: that time
    // doesn't count toward a step's stall, and neither does any time spent loading.
    if let Some(gap) = r.tick_at.map(|t| t.elapsed()).filter(|g| g.as_secs_f64() >= 1.0) {
        r.progress.0 += gap;
        // Nor toward the 30 s before a join is sent again: a second `open` during the
        // load that follows the first would restart it.
        if let Some(sent) = r.join_sent.as_mut() {
            *sent += gap;
        }
    }
    frozen_check(r);
    let now = observe(e, r.shown.as_ref());
    if now.loading {
        r.progress = (Instant::now(), r.ticks);
    }
    match (&mut r.load, now.loading) {
        (None, true) => {
            let t = since_launch();
            say(&format!("loading starts ({t:.1} s after launch)"));
            r.load = Some((t, None));
        }
        (Some((_, quiet)), true) => *quiet = None,
        (Some((_, quiet @ None)), false) => *quiet = Some(Instant::now()),
        (Some((began, Some(q))), false) if q.elapsed().as_secs_f64() >= 1.0 => {
            let t = since_launch() - q.elapsed().as_secs_f64();
            say(&format!("loading done after {:.1} s ({t:.1} s after launch)", t - *began));
            r.load = None;
        }
        _ => {}
    }
    if r.shown.as_ref() != Some(&now) {
        // Loading flickers within a load; the rest is what a step waits on.
        let t = since_launch();
        if r.shown.as_ref().is_none_or(|b| Shown { loading: now.loading, ..b.clone() } != now) {
            say(&format!("the game shows {now} ({t:.1} s after launch)"));
        }
        let in_game = matches!(now.mode, Some(2) | Some(3));
        for (i, hit) in [now.controller && !now.loading, in_game && !now.loading, now.pawn].into_iter().enumerate() {
            if hit && r.reached[i].is_none() {
                r.reached[i] = Some(t);
            }
        }
        r.shown = Some(now);
        r.progress = (Instant::now(), r.ticks);
    }
    // Keep `ark-bench-status.json` live while a `warm-exec` request is running (so callers
    // read exact step + remaining seconds instead of guessing), and honor `ark-bench-cancel`
    // within 100 ms without closing the shared warm client.
    if r.serve_req.is_some() {
        if r.serve_status_at.is_none_or(|t| t.elapsed().as_millis() >= 500) {
            write_serve_status(e, r);
            r.serve_status_at = Some(Instant::now());
        }
        if r.serve_poll_at.is_none_or(|t| t.elapsed().as_millis() >= 100) {
            r.serve_poll_at = Some(Instant::now());
            let cancel_path = crate::exe_dir().join("ark-bench-cancel");
            if cancel_path.exists() {
                let _ = std::fs::remove_file(&cancel_path);
                say("serve: request cancelled via ark-bench-cancel");
                if return_to_serve(e, r, "cancelled") {
                    return;
                }
            }
        }
    }
    if r.next < r.steps.len() {
        if let Some((why, failure_kind)) = crate::diag::take_last_failure() {
            // Scripted bench runs may retry only non-terminal transient pre-ticket errors;
            // player joins run through `poll_ipc_join` / `JoinCoordinator` with zero blind retries.
            if matches!(r.steps[r.next], Step::Join(_))
                && !crate::join::is_terminal_failure(failure_kind)
                && r.join_failures < 2
            {
                r.join_failures += 1;
                r.join_sent = None;
                r.join_retry_after = Some(Instant::now() + Duration::from_secs(4));
                say(&format!("join attempt {} failed ({}); retrying in 4 s", r.join_failures, failure_kind.as_str()));
            } else {
                let at = redact_secrets(&format!("{:?}", r.steps[r.next]));
                fail(e, r, &format!("the game reports {why} (at step {}: {at})", r.next + 1));
                return;
            }
        }
    }
    while let Some(s) = r.steps.get(r.next).cloned() {
        let elapsed = r.since.elapsed().as_secs_f64();
        let done = if e.exe == Exe::Server && s.needs_local_player() {
            say(&format!("{s:?} needs a local player; skipped on the dedicated server"));
            true
        } else {
            let pc = if e.exe == Exe::Client { controller(e) } else { None };
            match &s {
                Step::WaitWorld => {
                    !unsafe { *(e.world as *const *const c_void) }.is_null() && unsafe { *(e.async_loading as *const bool) } == false
                }
                Step::WaitMenu => {
                    let loading = unsafe { *(e.async_loading as *const bool) };
                    let at_menu = pc.is_none()
                        && any_controller(e).is_some()
                        && !loading
                        && r.shown.as_ref().is_some_and(|s| s.map.eq_ignore_ascii_case("MainMenu"));
                    if at_menu {
                        say("at MainMenu");
                        crate::diag::event("bench_at_menu", "at MainMenu", "");
                    }
                    at_menu
                }
                Step::OpenBrowser => {
                    const OFF_LIST_SESSIONS_BTN: usize = 0x630;
                    if let (Some(get_vc), Some(get_ui), Some(cls_fn), Some(clicked)) = (
                        e.get_viewport_client,
                        e.get_ui_scene,
                        e.ui_main_menu_class,
                        e.ui_main_menu_clicked,
                    ) {
                        unsafe {
                            let world = *(e.world as *const *mut c_void);
                            let vc = if world.is_null() { std::ptr::null_mut() } else { get_vc(world) };
                            let cls = cls_fn();
                            let menu = if !vc.is_null() && !cls.is_null() {
                                let mut ui = get_ui(vc, cls, std::ptr::null_mut());
                                if ui.is_null() {
                                    if let Some(apc) = any_controller(e) {
                                        ui = get_ui(vc, cls, apc);
                                    }
                                }
                                ui
                            } else {
                                std::ptr::null_mut()
                            };
                            if !menu.is_null() {
                                let btn = *((menu as *const u8).add(OFF_LIST_SESSIONS_BTN) as *const *mut c_void);
                                if !btn.is_null() {
                                    say("opening server browser via UUI_MainMenu::ClickedButton");
                                    clicked(menu, btn);
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        }
                    } else {
                        fail(e, r, "open-browser: missing UUI_MainMenu symbols");
                        return;
                    }
                }
                // The agent's click and close (agent::ui) on the game thread: a menu builds its buttons a
                // few frames after it shows, so a miss retries for 30 s before it fails the script.
                Step::Click(_) | Step::Close => {
                    let done = if let Step::Click(name) = &s { crate::agent::ui::click(name) } else { crate::agent::ui::close() };
                    match done {
                        Ok(msg) => {
                            say(&msg);
                            true
                        }
                        Err(why) if elapsed > 30.0 => {
                            fail(e, r, &format!("{}: {why}", s.short_label()));
                            return;
                        }
                        Err(_) => false,
                    }
                }
                Step::FindServer(needle) => {
                    const OFF_B_FIND_SESSIONS: usize = 0x71a;
                    const OFF_ENTRY_WIDGETS: usize = 0x928;
                    const OFF_GAME_NAME: usize = 0x5b8;
                    const OFF_MAP_NAME: usize = 0x5e8;
                    const OFF_NUM_PLAYERS: usize = 0x608;
                    const OFF_MAX_PLAYERS: usize = 0x60c;
                    const OFF_PING: usize = 0x620;
                    const OFF_HAS_PW: usize = 0x628;
                    if let Some(ui) = list_sessions_ui(e) {
                        unsafe {
                            if ui.is_null() {
                                false
                            } else {
                                let searching = *((ui as *const u8).add(OFF_B_FIND_SESSIONS)) != 0;
                                let arr = &*((ui as *const u8).add(OFF_ENTRY_WIDGETS) as *const TArray);
                                let total = if arr.data.is_null() || arr.num <= 0 { 0usize } else { arr.num as usize };
                                let needle_lc = needle.to_ascii_lowercase();
                                let mut matches: Vec<String> = Vec::new();
                                for i in 0..total {
                                    let row = *arr.data.add(i) as *const u8;
                                    if row.is_null() {
                                        continue;
                                    }
                                    let name = read_fstring(&*(row.add(OFF_GAME_NAME) as *const FString));
                                    if name.to_ascii_lowercase().contains(&needle_lc) {
                                        let map = read_fstring(&*(row.add(OFF_MAP_NAME) as *const FString));
                                        let np = *(row.add(OFF_NUM_PLAYERS) as *const u32);
                                        let mp = *(row.add(OFF_MAX_PLAYERS) as *const u32);
                                        let ping = *(row.add(OFF_PING) as *const u64);
                                        let pw = *(row.add(OFF_HAS_PW)) != 0;
                                        matches.push(format!("{name} [{map}] {np}/{mp} {ping}ms pw={pw}"));
                                    }
                                }
                                if !matches.is_empty() {
                                    let first = *r.browser_first_match.get_or_insert_with(Instant::now);
                                    if !searching || first.elapsed().as_secs() >= 8 {
                                        let joined = matches.join(" ; ");
                                        say(&format!("browser found {} match(es) for '{needle}' out of {total} rows: {joined}", matches.len()));
                                        crate::diag::event(
                                            "browser_found",
                                            &format!("{} matches in {} rows: {}", matches.len(), total, joined),
                                            &format!("\"matches\":{},\"total_rows\":{},\"searching\":{searching}", matches.len(), total),
                                        );
                                        r.browser_first_match = None;
                                        true
                                    } else {
                                        r.progress = (Instant::now(), r.ticks);
                                        false
                                    }
                                } else {
                                    false
                                }
                            }
                        }
                    } else {
                        fail(e, r, "find-server: missing UUI_ListSessions symbols");
                        return;
                    }
                }
                Step::ScrollList(rows) => match list_sessions_ui(e) {
                    Some(ui) if !ui.is_null() => {
                        let (built, listed) = unsafe { crate::browserfix::scroll_list_to_end(ui) };
                        if built > r.browser_rows {
                            r.browser_rows = built;
                            r.progress = (Instant::now(), r.ticks);
                        }
                        let done = built >= *rows;
                        if done {
                            say(&format!("scrolled the server list to {built} rows ({listed} servers listed)"));
                            crate::diag::event(
                                "browser_scrolled",
                                &format!("{built} rows built, {listed} servers listed"),
                                &format!("\"rows\":{built},\"listed\":{listed}"),
                            );
                            r.browser_rows = 0;
                        }
                        done
                    }
                    Some(_) => false,
                    None => {
                        fail(e, r, "scroll-list: missing UUI_ListSessions symbols");
                        return;
                    }
                },
                Step::WaitController => pc.is_some(),
                Step::WaitPawn => pc.is_some_and(pawn),
                Step::Spawn => match (pc, e.respawn) {
                    (Some(pc), _) if pawn(pc) => {
                        close_lingering_spawn_ui(e, pc);
                        true
                    }
                    (Some(pc), Some(respawn)) => {
                        if !has_function(e, pc, e.respawn_name) {
                            // Not the game's player controller yet; the next tick looks again.
                        } else if r.spawn_pressed.is_none_or(|t| t.elapsed().as_secs() >= 10) {
                            r.player_created |= create_player_if_missing(e, pc, r.player_created);
                            say("no character; pressing Spawn (default character, region 0)");
                            unsafe { respawn(pc, -1, 0) };
                            r.spawn_pressed = Some(Instant::now());
                        }
                        false
                    }
                    (Some(_), None) => {
                        say("spawn: ServerRequestRespawnAtPoint not in the PDB; waiting for a pawn");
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
                        let backoff_ready = r.join_retry_after.is_none_or(|t| Instant::now() >= t);
                        let ready_to_open = backoff_ready
                            && r.join_sent.is_none_or(|t| t.elapsed().as_secs() >= 30 && mode == Some(0) && !loading);
                        let (clean_addr, pw) = split_join_password(address);
                        let qport = match IPC_QPORT.load(Relaxed) {
                            0 => switch_value("-arkqport=").and_then(|s| s.parse::<u16>().ok()).unwrap_or(27015),
                            q => q,
                        };
                        let mut req = ark_contracts::join::JoinRequest {
                            schema: ark_contracts::join::JOIN_STATE_SCHEMA,
                            join_id: crate::join::snapshot().join_id,
                            source: ark_contracts::join::JoinSource::CliJoin,
                            server_label: clean_addr.clone(),
                            address: clean_addr.clone(),
                            query_port: qport,
                            expected_map: None,
                            password: pw.filter(|p| !p.is_empty()),
                            started_unix_ms: crate::join::now_unix_ms(),
                        };
                        let outcome = drive_join_request(e, menu, &req, ready_to_open);
                        req.scrub_password();
                        match outcome {
                            DriveOutcome::Pending => false,
                            DriveOutcome::Opened { resolved } => {
                                let shown = resolved.split('?').next().unwrap_or("");
                                say(&format!("joining {shown} (net mode {mode:?})"));
                                crate::diag::event("join", &format!("open {shown}"), "");
                                r.join_sent = Some(Instant::now());
                                r.join_retry_after = None;
                                r.player_created = false;
                                false
                            }
                            DriveOutcome::Unreachable => {
                                fail(e, r, &format!("A2S lookup failed for {clean_addr} (qport {qport})"));
                                return;
                            }
                        }
                    }
                    (None, None) => false,
                },
                Step::Wait(secs) => elapsed >= *secs,
                Step::WaitEvent { ok, fail: bad_kinds } => {
                    if let Some(bad) = bad_kinds.iter().find(|k| crate::diag::seen(k)) {
                        fail(e, r, &format!("the game reported {bad} while waiting for {ok}"));
                        return;
                    }
                    if crate::livemods::downloading() {
                        r.progress = (Instant::now(), r.ticks);
                    }
                    crate::diag::seen(ok)
                }
                Step::Cmd(c) if e.exe == Exe::Client => match pc {
                    Some(pc) => {
                        let out = console(e, pc, c);
                        say(&format!("`{}` -> {}", redact_secrets(c), if out.is_empty() { "(no output)" } else { &out }));
                        true
                    }
                    None => false,
                },
                Step::Cmd(c) => match (&e.rcon, &r.pending) {
                    (None, _) => {
                        say(&format!("`{c}` skipped, no RCON on the command line"));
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
                            say(&format!("RCON `{c}` -> {reply:?}"));
                            true
                        }
                        None => false,
                    },
                },
                Step::Look { pitch, yaw } => pc.map(|pc| set_view(pc, [*pitch, *yaw, 0.0])).is_some(),
                Step::Where => match (pc, fields()) {
                    (Some(pc), Some(f)) => {
                        let read = |p: *const u8, off: usize| unsafe { *(p.add(off) as *const usize) } as *const u8;
                        let view = unsafe { *((pc as *const u8).add(f.control_rotation) as *const [f32; 3]) };
                        let pawn = read(pc as *const u8, f.pawn);
                        let root = if pawn.is_null() { std::ptr::null() } else { read(pawn, f.root_component) };
                        if root.is_null() {
                            say("where: no pawn yet");
                        } else {
                            let [x, y, z] = unsafe { *(root.add(f.relative_location) as *const [f32; 3]) };
                            say(&format!("where: cmd cheat SetPlayerPos {x:.0} {y:.0} {z:.0} / look {:.1} {:.1}", view[0], view[1]));
                        }
                        true
                    }
                    (Some(_), None) => true,
                    (None, _) => false,
                },
                Step::Ping => match pc {
                    Some(pc) if pawn(pc) && crate::livemods::speaks() => {
                        say("triggering middle-mouse ping");
                        crate::pings::request_bench_ping();
                        true
                    }
                    _ => false,
                },
                Step::UseSlot(i) => match (pc, e.use_slot[*i as usize]) {
                    (Some(pc), Some(f)) => {
                        unsafe { f(pc) };
                        say(&format!("used hotbar slot {i}"));
                        true
                    }
                    (Some(_), None) => {
                        fail(e, r, &format!("use-slot: OnUseItemSlot<{i}> not in the PDB"));
                        return;
                    }
                    (None, _) => false,
                },
                Step::Equip(name) => match pc {
                    Some(pc) if pawn(pc) => {
                        let (item_pat, weap_pat) = name.split_once(':').unwrap_or((name.as_str(), name.as_str()));
                        let (held, _) = held_weapon(e, pc);
                        let want = weap_pat.to_ascii_lowercase();
                        if !held.starts_with("broken ") && held.to_ascii_lowercase().contains(&want) {
                            say(&format!("equip: holding {held}"));
                            r.spawn_pressed = None;
                            true
                        } else {
                            // Again every 6 s: the item may not have reached this client yet,
                            // and equipping plays an animation first.
                            if r.spawn_pressed.is_none_or(|t| t.elapsed().as_secs() >= 6) {
                                if want == "fists" || want == "none" {
                                    put_away_weapon(e, pc);
                                } else {
                                    use_inventory_item(e, pc, item_pat);
                                }
                                r.spawn_pressed = Some(Instant::now());
                            }
                            false
                        }
                    }
                    _ => false,
                },
                Step::AttachAmmo { ammo, weapon } => match pc {
                    Some(pc) if pawn(pc) => {
                        if attach_inventory_ammo(e, pc, ammo, weapon) {
                            true
                        } else {
                            if elapsed >= 15.0 {
                                fail(e, r, &format!("attach-ammo: could not find '{ammo}' and '{weapon}' in inventory"));
                                return;
                            }
                            false
                        }
                    }
                    _ => false,
                },
                Step::DropAll => match (pc, e.drop_all_items) {
                    (Some(pc), Some(f)) if pawn(pc) => {
                        let empty = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
                        unsafe { f(pc, &empty, &empty) };
                        say("drop-all: dropped inventory items");
                        true
                    }
                    (Some(_), None) => {
                        fail(e, r, "drop-all: ServerRequestDropAllItems not in the PDB");
                        return;
                    }
                    _ => false,
                },
                Step::Open { name, secs } => pc.filter(|&pc| pawn(pc)).is_some_and(|pc| open_tick(e, r, pc, name, *secs, elapsed)),
                Step::Attack { count, range_cm, hold_s, target } => match pc {
                    Some(pc) if pawn(pc) => attack_tick(e, r, pc, *count, *range_cm, *hold_s, target),
                    _ => false,
                },
                Step::Reload => match pc {
                    Some(pc) if pawn(pc) => {
                        if !press_reload(e, pc) {
                            fail(e, r, "reload: OnReload not in the PDB");
                            return;
                        }
                        say("pressed reload");
                        true
                    }
                    _ => false,
                },
                Step::WeaponState => match pc {
                    Some(pc) if pawn(pc) => {
                        match read_weapon(e, pc) {
                            Some(w) => {
                                let msg = format!(
                                    "{} clip={} ammo={} state={} pending={} already_reloaded={} client_triggers={} wants_auto={} auto_t={:.2} last_fire={:.2}",
                                    w.name, w.clip, w.ammo, w.state, w.pending_reload, w.client_already_reloaded, w.client_triggers, w.wants_auto_reload, w.auto_reload_timer, w.last_fire_time
                                );
                                say(&format!("weapon-state: {msg}"));
                                crate::diag::event(
                                    "weapon_state",
                                    &msg,
                                    &format!(
                                        "\"weapon\":\"{}\",\"clip\":{},\"ammo\":{},\"state\":{},\"pending_reload\":{},\"already_reloaded\":{},\"client_triggers\":{},\"wants_auto_reload\":{},\"auto_reload_timer\":{:.3}",
                                        w.name, w.clip, w.ammo, w.state, w.pending_reload, w.client_already_reloaded, w.client_triggers, w.wants_auto_reload, w.auto_reload_timer
                                    ),
                                );
                            }
                            None => say("weapon-state: none"),
                        }
                        true
                    }
                    _ => false,
                },
                Step::ShootReload { count, range_cm, hold_s, reload_delay_s, target, kite } => match pc {
                    Some(pc) if pawn(pc) => shoot_reload_tick(e, r, pc, *count, *range_cm, *hold_s, *reload_delay_s, target, *kite),
                    _ => false,
                },
                Step::Fight { secs, reach_cm, hold_s, target, head, from_cm } => match pc {
                    Some(pc) if pawn(pc) => fight_tick(e, r, pc, *secs, *reach_cm, *hold_s, target, *head, *from_cm),
                    _ => false,
                },
                Step::Phone | Step::PhoneClose | Step::WheelOpen(_) | Step::WheelClose | Step::UiDump(_) => match pc {
                    Some(pc) if pawn(pc) => match ui::tick(&mut r.ui, &s, pc, elapsed) {
                        ui::Tick::Wait => false,
                        ui::Tick::Done(msg) => {
                            say(&msg);
                            true
                        }
                        ui::Tick::Fail(why) => {
                            fail(e, r, &why);
                            return;
                        }
                    },
                    _ => false,
                },
                Step::Viewers(n) => {
                    if e.tick_stasis.is_none() {
                        say("viewers: TickStasisForCharacter not in this exe's PDB");
                    } else {
                        let creatures = creature_locations(e);
                        let spots = spread(&creatures, *n as usize);
                        say(&format!("{} fake players spread over {} creatures", spots.len(), creatures.len()));
                        *VIEWERS.lock().unwrap() = spots;
                    }
                    true
                }
                Step::Begin(name) => {
                    if let Some(p) = pc {
                        if pawn(p) {
                            close_lingering_spawn_ui(e, p);
                        }
                    }
                    r.recording = Some(begin(r, name));
                    true
                }
                Step::End => {
                    if let Some(rec) = r.recording.take() {
                        end(e, r, rec);
                    }
                    true
                }
                Step::Serve => {
                    if let Some((id, started, ticks0)) = r.serve_req.take() {
                        write_serve_result(r, &id, true, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), None);
                        write_serve_status(e, r);
                        r.serve_status_at = Some(Instant::now());
                    }
                    if !r.serve_announced {
                        r.serve_announced = true;
                        write_serve_status(e, r);
                        r.serve_status_at = Some(Instant::now());
                        let shows = r.shown.as_ref().map(|s| s.to_string()).unwrap_or_default();
                        say(&format!("warm client ready ({shows}); serving ark-bench-req.txt"));
                        crate::diag::event("serve_ready", &shows, "");
                    } else if r.serve_status_at.is_none_or(|t| t.elapsed().as_millis() >= 500) {
                        write_serve_status(e, r);
                        r.serve_status_at = Some(Instant::now());
                    }
                    if r.serve_poll_at.is_none_or(|t| t.elapsed().as_millis() >= 50) {
                        r.serve_poll_at = Some(Instant::now());
                        let req_path = crate::exe_dir().join("ark-bench-req.txt");
                        if let Ok(raw) = std::fs::read_to_string(&req_path) {
                            let _ = std::fs::remove_file(&req_path);
                            let mut id = "req".to_string();
                            let mut script_lines = Vec::new();
                            for line in raw.lines() {
                                let t = line.trim();
                                if let Some(rest) = t.strip_prefix("#id=") {
                                    if !rest.trim().is_empty() {
                                        id = rest.trim().to_string();
                                    }
                                    continue;
                                }
                                script_lines.push(line);
                            }
                            let body = script_lines.join("\n");
                            if body.trim().is_empty() {
                                // Empty request = instant health ping.
                                write_serve_result(r, &id, true, 0, 0, None);
                                write_serve_status(e, r);
                                r.serve_status_at = Some(Instant::now());
                            } else {
                                match bench_script::parse(&body) {
                                    Ok(new_steps) => {
                                        let n = new_steps.len();
                                        r.serve_req = Some((id.clone(), Instant::now(), r.ticks));
                                        r.steps.splice(r.next..r.next, new_steps);
                                        r.since = Instant::now();
                                        r.waiting_logged = false;
                                        r.progress = (Instant::now(), r.ticks);
                                        say(&format!("serve: running request '{id}' ({n} step(s))"));
                                        continue;
                                    }
                                    Err(err) => {
                                        write_serve_result(r, &id, false, 0, 0, Some(&err));
                                    }
                                }
                            }
                        }
                    }
                    false
                }
                Step::Quit => {
                    crate::log("bench: done, closing");
                    crate::diag::event("done", "script finished, closing", "");
                    // Leave a joined server properly first: a client that just exits stays
                    // "connected" there until it times out, and the next join is refused
                    // ("There is already a player with this account connected").
                    if let (Exe::Client, Some(pc)) = (e.exe, any_controller(e)) {
                        let _ = console(e, pc, "disconnect");
                    }
                    unsafe { (e.exit)(false) };
                    if let Some((id, started, ticks0)) = r.serve_req.take() {
                        write_serve_result(r, &id, true, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), None);
                    }
                    r.next = r.steps.len();
                    return;
                }
            }
        };
        if !done {
            if !r.waiting_logged {
                say(&format!("waiting on step {}: {}", r.next + 1, redact_secrets(&format!("{s:?}"))));
                r.waiting_logged = true;
            }
            let (since, at_tick) = r.progress;
            if !timed(&s) && since.elapsed().as_secs() >= STALL_SECS && r.ticks - at_tick >= STALL_TICKS {
                let shows = r.shown.as_ref().map(|s| s.to_string()).unwrap_or_default();
                let why = format!("step {} ({}) made no progress for {} s; the game shows {shows}", r.next + 1, redact_secrets(&format!("{s:?}")), since.elapsed().as_secs());
                fail(e, r, &why);
            }
            return;
        }
        r.progress = (Instant::now(), r.ticks);
        r.next += 1;
        r.since = Instant::now();
        r.waiting_logged = false;
        r.pending = None;
        r.ui = ui::UiStep::default();
    }
}

#[cfg(test)]
mod tests {
    /// Perf benches keep skipping the player hooks; `-arkplayerhooks` puts them back in a
    /// headless or bench client, and a player's own client always has them.
    #[test]
    fn player_hooks_skip_only_in_a_measuring_run_without_the_switch() {
        use super::skips_player_hooks_in as skips;
        assert!(!skips(false, false, false), "a player's client installs them");
        assert!(skips(true, false, false) && skips(false, true, false) && skips(true, true, false), "headless or bench skips by default");
        assert!(!skips(true, true, true) && !skips(true, false, true) && !skips(false, true, true), "-arkplayerhooks installs them");
        assert!(!skips(false, false, true));
    }

    /// The five player-facing hook sites go through the one gate, not their own headless/bench test.
    #[test]
    fn every_player_hook_site_uses_the_gate() {
        let sites = [
            ("chat/hooks.rs", include_str!("../chat/hooks.rs")),
            ("join/native_hide.rs", include_str!("../join/native_hide.rs")),
            ("modsync/modinfo.rs", include_str!("../modsync/modinfo.rs")),
            ("modsync/ready.rs", include_str!("../modsync/ready.rs")),
            ("wheel/mod.rs", include_str!("../wheel/mod.rs")),
        ];
        for (name, src) in sites {
            let src = src.replace("\r\n", "\n"); // a Windows checkout may hold CRLF
            let install = &src[src.find("pub fn install()").unwrap_or_else(|| panic!("{name}: no install()"))..];
            let head = &install[..install.find("\n}\n").unwrap_or(install.len())];
            assert!(head.contains("crate::bench::skips_player_hooks()"), "{name}: install() must skip through crate::bench::skips_player_hooks()");
            assert!(!head.contains("is_bench_mode()") && !head.contains("headless::requested()"), "{name}: install() has its own headless/bench skip");
        }
    }

    #[test]
    fn split_join_password_extracts_pw_and_preserves_other_options() {
        assert_eq!(
            super::split_join_password("play.ark.noisemakerjon.com:7777?Password=secret"),
            ("play.ark.noisemakerjon.com:7777".into(), Some("secret".into()))
        );
        assert_eq!(
            super::split_join_password("1.2.3.4:7777?listen?ServerPassword=pw123?foo=bar"),
            ("1.2.3.4:7777?listen?foo=bar".into(), Some("pw123".into()))
        );
        assert_eq!(
            super::split_join_password("1.2.3.4:7777"),
            ("1.2.3.4:7777".into(), None)
        );
    }

    #[test]
    fn parses_steam_plus_connect_and_password_args() {
        let cmd = r#""C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\Binaries\Win64\ShooterGame.exe" +connect 198.51.100.253:27015 +password joinpw12"#;
        assert_eq!(ark_loader_abi::shared::parse_plus_switch_in(cmd, "+connect").as_deref(), Some("198.51.100.253:27015"));
        assert_eq!(ark_loader_abi::shared::parse_plus_switch_in(cmd, "+password").as_deref(), Some("joinpw12"));
        assert_eq!(super::parse_host_qport("198.51.100.253:27015"), Some(("198.51.100.253".into(), 27015)));
        assert_eq!(super::parse_host_qport("play.ark.noisemakerjon.com"), Some(("play.ark.noisemakerjon.com".into(), 27015)));
        let quoted = r#"ShooterGame.exe +connect "198.51.100.253:27018" +password "my pass""#;
        assert_eq!(ark_loader_abi::shared::parse_plus_switch_in(quoted, "+connect").as_deref(), Some("198.51.100.253:27018"));
        assert_eq!(ark_loader_abi::shared::parse_plus_switch_in(quoted, "+password").as_deref(), Some("my pass"));
    }
}
