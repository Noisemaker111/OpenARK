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
/// `OnUseItemSlot<N>`: MSVC spells template value 0 as `$0A@` and N>0 as `$0<N-1>@`.
fn sym_use_slot(i: u8) -> String {
    let n = if i == 0 { "A".to_string() } else { (i - 1).to_string() };
    format!("??$OnUseItemSlot@$0{n}@@AShooterPlayerController@@QEAAXXZ")
}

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
    auto_join: bool,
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
}

/// One `fight` step: a fight as a player has it, measured from both ends.
struct Fight {
    target: usize,
    started: Instant,
    last_health: f32,
    /// Server-applied hits (the target's replicated health dropped) and their damage.
    applied: u32,
    damage: f32,
    shots: u32,
    holding: Option<Instant>,
    last_fire: Option<Instant>,
    teleports: u32,
    /// Hit-effect counters when the step began (the hooks count for the whole run).
    base: [u32; 3],
    /// Own arrows that struck the target and wait for the server's health drop: when, the
    /// body part's name, and how far from the player.
    pending: std::collections::VecDeque<(Instant, String, f32)>,
    /// Each struck arrow's body part, distance in cm, and whether the server applied it.
    arrows: Vec<(String, f32, bool)>,
    /// The target's head bone (`FName`), for `head`.
    head_bone: Option<u64>,
    /// Recent releases (when, from where, pitch in radians), to time each arrow's flight.
    launches: std::collections::VecDeque<(Instant, [f32; 3], f32)>,
    /// The arrows' launch speed and fall (cm/s, cm/s^2) as measured from their own flights,
    /// summed with a count, so far shots are aimed above the target as a player does.
    flight: [f32; 3],
    /// The pitch set this tick, for the next release.
    pitch: f32,
    /// When an empty weapon was last told to reload.
    reloaded: Option<Instant>,
    /// What the player's own arrows struck, by name, with counts.
    struck: std::collections::BTreeMap<String, u32>,
    /// The target's last seen position and its smoothed velocity (cm/s), to lead it as a
    /// player does: a Raptor runs several metres while an arrow flies 30 m.
    seen: Option<(Instant, [f32; 3])>,
    vel: [f32; 3],
    /// The weapon held at the start ("Bow" of `WeapBow_C_0`), taken out again when it
    /// breaks mid-fight.
    kind: String,
}

/// An own arrow striking the fight's target, as the hook saw it: the hit's bone `FName`
/// and impact point (names are read on the bench tick, which has the engine).
struct OwnImpact {
    at: Instant,
    bone: [u8; 8],
    point: [f32; 3],
    on_target: bool,
    actor: usize,
}
static OWN_IMPACT_LOG: Mutex<Vec<OwnImpact>> = Mutex::new(Vec::new());

/// The creature the `fight` step is hitting, for the hit-effect hooks to match against.
static FIGHT_TARGET: AtomicUsize = AtomicUsize::new(0);
/// Client-side counts: our own arrows striking the target (the blood and stuck arrow the
/// player sees, simulated on this machine), the server's projectiles striking it as
/// replicated here, and melee hit effects the server sent (`ClientSpawnMeleeEffects`).
static OWN_IMPACTS: AtomicU32 = AtomicU32::new(0);
static SERVER_IMPACTS: AtomicU32 = AtomicU32::new(0);
static MELEE_FX: AtomicU32 = AtomicU32::new(0);
/// Every projectile impact this game simulated: the server's copies, then the player's own.
static SEEN_IMPACTS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
static MELEE_FX_ORIG: AtomicUsize = AtomicUsize::new(0);
static HIT_HOOKS: OnceLock<bool> = OnceLock::new();

/// `USkinnedMeshComponent::GetBoneName(int32)` and `GetBoneLocation(FName, EBoneSpaces)`;
/// both return through a hidden pointer, and an `FName` goes by value in a register.
type GetBoneName = unsafe extern "system" fn(*const u8, *mut [u8; 8], i32) -> *mut [u8; 8];
type GetBoneLocation = unsafe extern "system" fn(*const u8, *mut [f32; 3], u64, i32) -> *mut [f32; 3];
type MeleeFx = unsafe extern "system" fn(*mut u8, *const c_void, *const c_void);

/// Every projectile impact the game simulates, from `hitreg`'s hook: `own` for the
/// player's own arrows, otherwise the server's copies.
pub fn note_impact(hit: *const u8, actor: usize, own: bool) {
    SEEN_IMPACTS[own as usize].fetch_add(1, Relaxed);
    let target = FIGHT_TARGET.load(Relaxed);
    if target == 0 {
        return;
    }
    if actor == target {
        if own { &OWN_IMPACTS } else { &SERVER_IMPACTS }.fetch_add(1, Relaxed);
    }
    if own {
        // FHitResult: ImpactPoint at +0x20, BoneName at +0x78 (ShooterGame.pdb).
        let point = unsafe { *(hit.add(0x20) as *const [f32; 3]) };
        let bone = unsafe { *(hit.add(0x78) as *const [u8; 8]) };
        if let Ok(mut log) = OWN_IMPACT_LOG.lock() {
            log.push(OwnImpact { at: Instant::now(), bone, point, on_target: actor == target, actor });
        }
    }
}

unsafe extern "system" fn melee_fx_hook(this: *mut u8, a: *const c_void, b: *const c_void) {
    MELEE_FX.fetch_add(1, Relaxed);
    unsafe { std::mem::transmute::<usize, MeleeFx>(MELEE_FX_ORIG.load(Acquire))(this, a, b) }
}

/// Hooks the client's melee hit effect once
/// (`AShooterWeapon::ClientSpawnMeleeEffects_Implementation`); projectile impacts come
/// from `hitreg`'s hook. The prologue is this build's.
fn install_hit_hooks(e: &Engine) -> bool {
    *HIT_HOOKS.get_or_init(|| {
        const MELEE_FX_PROLOGUE: [u8; 16] = [0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56];
        let Some(fx) = e.melee_fx else {
            say("fight: ClientSpawnMeleeEffects not in the PDB");
            return false;
        };
        match unsafe { crate::cpufix::install_detour(fx, &MELEE_FX_PROLOGUE, melee_fx_hook as *const () as usize, &MELEE_FX_ORIG) } {
            Ok(_) => true,
            Err(err) => {
                say(&format!("fight: hook at {fx:#x} not installed ({err})"));
                false
            }
        }
    })
}

fn fight_counts() -> [u32; 3] {
    [OWN_IMPACTS.load(Relaxed), SERVER_IMPACTS.load(Relaxed), MELEE_FX.load(Relaxed)]
}

#[allow(clippy::too_many_arguments)]
fn fight_tick(e: &Engine, r: &mut Run, pc: *mut c_void, secs: f64, reach_cm: f32, hold_s: f32, only: &str, head: bool, from_cm: f32) -> bool {
    let (Some(start), Some(stop)) = (e.start_fire, e.stop_fire) else {
        say("fight: OnStartFire/OnStopFire not in the PDB");
        return true;
    };
    if !install_hit_hooks(e) {
        return true;
    }
    let Some(me) = player_location(pc) else { return false };
    let f = r.fight.get_or_insert_with(|| Fight {
        target: 0,
        started: Instant::now(),
        last_health: 0.0,
        applied: 0,
        damage: 0.0,
        shots: 0,
        holding: None,
        last_fire: None,
        teleports: 0,
        base: fight_counts(),
        pending: Default::default(),
        arrows: Vec::new(),
        head_bone: None,
        launches: Default::default(),
        flight: [0.0; 3],
        pitch: 0.0,
        reloaded: None,
        struck: Default::default(),
        seen: None,
        vel: [0.0; 3],
        kind: weapon_kind(&held_weapon(e, pc).0),
    });
    let all = creatures(e);
    let alive = |t: usize| all.contains(&t) && creature(t as *const u8).is_some_and(|c| c.health > 0.0);
    if f.target == 0 || !alive(f.target) {
        let d2 = |p: [f32; 3]| (0..3).map(|i| (p[i] - me[i]) * (p[i] - me[i])).sum::<f32>();
        let next = all
            .iter()
            .filter(|&&t| only.is_empty() || object_name(e, t as *const u8).to_ascii_lowercase().contains(&only.to_ascii_lowercase()))
            .filter_map(|&t| creature(t as *const u8).filter(|c| c.team < WILD_TEAM_MAX && c.health > 0.0).map(|c| (t, d2(c.at), c.health)))
            .min_by(|x, y| x.1.total_cmp(&y.1));
        // The arrow that killed the old target shows as its last health drop; the others
        // still in flight can't be judged either way and are left out.
        let killed = f.target != 0 && creature(f.target as *const u8).is_some_and(|c| c.health < f.last_health);
        if let Some((_, bone, dist)) = f.pending.pop_front().filter(|_| killed) {
            f.arrows.push((bone, dist, true));
        }
        f.pending.clear();
        f.seen = None;
        f.vel = [0.0; 3];
        if let Some((t, _, health)) = next {
            if f.target != 0 {
                say(&format!("fight: target gone after {} shots; next is {}", f.shots, object_name(e, t as *const u8)));
            }
            f.target = t;
            f.last_health = health;
            f.head_bone = if head { head_bone(e, t as *const u8) } else { None };
        } else if f.target != 0 {
            // Every target is dead (arrows that count kill them fast): the step ends on time.
            say(&format!("fight: no target left after {} shots", f.shots));
            f.target = 0;
        }
        FIGHT_TARGET.store(f.target, Relaxed);
        if let Ok(mut log) = OWN_IMPACT_LOG.lock() {
            log.clear();
        }
    }
    'combat: {
        let Some(c) = (f.target != 0).then(|| creature(f.target as *const u8)).flatten() else {
            if f.holding.take().is_some() {
                unsafe { stop(pc) };
            }
            break 'combat;
        };
        let impacts = OWN_IMPACT_LOG.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
        for i in impacts {
            if let Some(&(at, from, pitch)) = f.launches.iter().rev().find(|l| l.0 < i.at) {
                let t = (i.at - at).as_secs_f32();
                let x = ((i.point[0] - from[0]).powi(2) + (i.point[1] - from[1]).powi(2)).sqrt();
                let v = x / t / pitch.cos();
                let g = 2.0 * (from[2] + v * pitch.sin() * t - i.point[2]) / (t * t);
                if x > 500.0 && (0.1..5.0).contains(&t) && (500.0..20000.0).contains(&v) && (50.0..5000.0).contains(&g) {
                    f.flight = [f.flight[0] + v, f.flight[1] + g, f.flight[2] + 1.0];
                }
            }
            let what = if i.actor == 0 { "nothing".to_string() } else { object_name(e, i.actor as *const u8).trim_end_matches(|c: char| c.is_ascii_digit()).to_string() };
            *f.struck.entry(what).or_default() += 1;
            if !i.on_target {
                continue;
            }
            let bone = fname_string(e, &i.bone);
            let dist = (0..3).map(|k| (i.point[k] - me[k]).powi(2)).sum::<f32>().sqrt();
            f.pending.push_back((i.at, bone, dist));
        }
        if c.health < f.last_health - 0.01 {
            f.applied += 1;
            f.damage += f.last_health - c.health;
            // The server's verdict reaches this client about one round trip after the client's
            // own arrow struck; the oldest struck arrow is the one it answers.
            if let Some((_, bone, dist)) = f.pending.pop_front() {
                f.arrows.push((bone, dist, true));
            }
        }
        f.last_health = c.health;
        while f.pending.front().is_some_and(|p| p.0.elapsed().as_secs_f32() > 2.0) {
            let (_, bone, dist) = f.pending.pop_front().unwrap();
            f.arrows.push((bone, dist, false));
        }
        let gap = ((me[0] - c.at[0]).powi(2) + (me[1] - c.at[1]).powi(2)).sqrt() - c.radius;
        // A target that ran off is followed by one teleport, as a player would run after it; a
        // far-shot fight steps back out once the creature has closed in.
        let ran_off = gap > reach_cm.max(1500.0) && f.last_fire.is_none_or(|t| t.elapsed().as_secs_f64() > 3.0);
        let too_close = from_cm > 0.0 && gap < from_cm * 0.5 && f.last_fire.is_none_or(|t| t.elapsed().as_secs_f64() > 1.0);
        if (ran_off || too_close) && f.holding.is_none() {
            let (dx, dy) = (me[0] - c.at[0], me[1] - c.at[1]);
            let flat = (dx * dx + dy * dy).sqrt().max(1.0);
            let dist = c.radius + 45.0 + if from_cm > 0.0 { (from_cm + reach_cm) * 0.5 } else { reach_cm * 0.5 };
            let _ = console(e, pc, &format!("cheat SetPlayerPos {:.0} {:.0} {:.0}", c.at[0] + dx / flat * dist, c.at[1] + dy / flat * dist, c.at[2] - c.half_height + 100.0));
            f.teleports += 1;
            f.last_fire = Some(Instant::now());
        }
        let now = Instant::now();
        if let Some((t, p)) = f.seen {
            let dt = (now - t).as_secs_f32();
            if dt >= 0.05 {
                for ((v, now_at), was_at) in f.vel.iter_mut().zip(c.at).zip(p) {
                    *v = 0.7 * *v + 0.3 * (now_at - was_at) / dt;
                }
                f.seen = Some((now, c.at));
            }
        } else {
            f.seen = Some((now, c.at));
        }
        let mut aim = f.head_bone.and_then(|b| bone_location(e, f.target as *const u8, b)).unwrap_or(c.at);
        let eye = [me[0], me[1], me[2] + 60.0];
        let speed = if f.flight[2] >= 1.0 { f.flight[0] / f.flight[2] } else { 3000.0 };
        let flight_s = ((aim[0] - eye[0]).powi(2) + (aim[1] - eye[1]).powi(2)).sqrt() / speed;
        for (a, v) in aim.iter_mut().zip(f.vel).take(2) {
            *a += v * flight_s;
        }
        let mut rot = look_at(eye, aim);
        if f.flight[2] >= 1.0 {
            let (v, g) = (f.flight[0] / f.flight[2], f.flight[1] / f.flight[2]);
            let x = ((aim[0] - eye[0]).powi(2) + (aim[1] - eye[1]).powi(2)).sqrt().max(1.0);
            let y = aim[2] - eye[2];
            let d = v.powi(4) - g * (g * x * x + 2.0 * y * v * v);
            // The low arc through the aim point; out of reach, the farthest one (45 degrees).
            rot[0] = if d >= 0.0 { ((v * v - d.sqrt()) / (g * x)).atan().to_degrees() } else { 45.0 };
        }
        f.pitch = rot[0].to_radians();
        let set_rot: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
        unsafe { set_rot(pc, &rot) };
        match f.holding {
            Some(t) if t.elapsed().as_secs_f64() >= hold_s as f64 => {
                unsafe { stop(pc) };
                f.holding = None;
                f.last_fire = Some(Instant::now());
                f.launches.push_back((Instant::now(), [me[0], me[1], me[2] + 60.0], f.pitch));
                if f.launches.len() > 4 {
                    f.launches.pop_front();
                }
            }
            Some(_) => {}
            None if !f.kind.is_empty() && weapon_kind(&held_weapon(e, pc).0) != f.kind => {
                if f.reloaded.is_none_or(|t| t.elapsed().as_secs_f64() >= 3.0) {
                    use_inventory_item(e, pc, &f.kind);
                    f.reloaded = Some(Instant::now());
                }
            }
            // An empty bow fires nothing and the game doesn't always reload it on its own (a
            // weapon equipped before its arrows reached this client), so reload as R does.
            None if held_weapon(e, pc).1 == 0 && current_weapon(pc).is_some_and(|w| unsafe { *((w as *const u8).add(crate::game::field::AShooterWeapon_CurrentAmmo) as *const i32) } > 0) => {
                if let (Some(reload), Some(w)) = (e.start_reload, current_weapon(pc))
                    && f.reloaded.is_none_or(|t| t.elapsed().as_secs_f64() >= 3.0)
                {
                    unsafe { reload(w, false) };
                    f.reloaded = Some(Instant::now());
                }
            }
            None if gap <= reach_cm && gap >= from_cm && f.last_fire.is_none_or(|t| t.elapsed().as_secs_f64() >= 0.9) => {
                unsafe { start(pc) };
                f.holding = Some(Instant::now());
                f.shots += 1;
            }
            None => {}
        }
    }
    r.progress = (Instant::now(), r.ticks);
    if f.started.elapsed().as_secs_f64() < secs || f.holding.is_some() || !f.pending.is_empty() {
        return false;
    }
    let kept = |part: &dyn Fn(&(String, f32, bool)) -> bool| {
        let all: Vec<_> = f.arrows.iter().filter(|a| part(a)).collect();
        format!("{}/{}", all.iter().filter(|a| a.2).count(), all.len())
    };
    let is_head = |a: &(String, f32, bool)| a.0.to_ascii_lowercase().contains("head") || a.0.to_ascii_lowercase().contains("neck") || a.0.to_ascii_lowercase().contains("jaw");
    let mut parts: Vec<String> = f.arrows.iter().map(|a| a.0.clone()).collect();
    parts.sort();
    parts.dedup();
    let by_part: Vec<String> = parts.iter().map(|p| format!("{p} {}", kept(&|a| &a.0 == p))).collect();
    if !f.arrows.is_empty() {
        say(&format!(
            "fight: struck arrows the server applied: all {}, head/neck {}, body {}; under 15 m {}, 15-30 m {}, over 30 m {}; by part: {}; arrows flew at {:.0} cm/s and fell {:.0} cm/s^2 ({} measured)",
            kept(&|_| true),
            kept(&is_head),
            kept(&|a| !is_head(a)),
            kept(&|a| a.1 < 1500.0),
            kept(&|a| (1500.0..3000.0).contains(&a.1)),
            kept(&|a| a.1 >= 3000.0),
            by_part.join(", "),
            f.flight[0] / f.flight[2].max(1.0),
            f.flight[1] / f.flight[2].max(1.0),
            f.flight[2]
        ));
    }
    let (held, clip) = held_weapon(e, pc);
    let ammo = current_weapon(pc).map_or(0, |w| unsafe { *((w as *const u8).add(crate::game::field::AShooterWeapon_CurrentAmmo) as *const i32) });
    let (state, equipped) = current_weapon(pc).map_or((-1, false), |w| {
        use crate::game::field::*;
        let w = w as *const u8;
        let flags = unsafe { *(w.add(AShooterWeapon_bIsEquipped) as *const u32) };
        (unsafe { *(w.add(AShooterWeapon_CurrentState) as *const i32) }, flags & AShooterWeapon_bIsEquipped_MASK != 0)
    });
    let cursor = unsafe { *((pc as *const u8).add(crate::game::field::APlayerController_bShowMouseCursor) as *const u32) } & crate::game::field::APlayerController_bShowMouseCursor_MASK != 0;
    let mode = movement_mode(pc);
    let gates = current_weapon(pc).map_or(String::new(), |w| {
        use crate::game::field::*;
        let w = w as *const u8;
        let bit = |o: usize, m: u32| unsafe { *(w.add(o) as *const u32) } & m != 0;
        format!(
            "in melee swing {}, blueprint check {}, can fire {}",
            bit(AShooterWeapon_bIsInMeleeSwing, AShooterWeapon_bIsInMeleeSwing_MASK),
            unsafe { *w.add(AShooterWeapon_bBPDoClientCheckCanFire) } != 0,
            bit(AShooterWeapon_bCanFire, AShooterWeapon_bCanFire_MASK)
        )
    });
    say(&format!(
        "fight: holding {held} (state {state}, equipped {equipped}, cursor {cursor}, {gates}, movement mode {mode} at {me:?}) with {clip} loaded and {ammo} more; own arrows struck {:?}; impacts this game simulated in the whole run: {} of the player's own arrows, {} of the server's",
        f.struck,
        SEEN_IMPACTS[1].load(Relaxed),
        SEEN_IMPACTS[0].load(Relaxed)
    ));
    let now = fight_counts();
    let [own, server, melee] = [now[0] - f.base[0], now[1] - f.base[1], now[2] - f.base[2]];
    let (shots, applied, damage, teleports) = (f.shots, f.applied, f.damage, f.teleports);
    let target = object_name(e, f.target as *const u8);
    say(&format!(
        "fight: {shots} shots at {target}; the client showed {own} own-arrow hits, {server} server-arrow hits, {melee} melee hit effects; the server applied {applied} hits, {damage:.1} damage ({teleports} teleports)"
    ));
    crate::diag::event(
        "fight_result",
        &format!("{applied} applied of {shots} shots; client blood {own} arrows / {melee} melee"),
        &format!("\"shots\":{shots},\"own_arrow_hits\":{own},\"server_arrow_hits\":{server},\"melee_fx\":{melee},\"applied\":{applied},\"damage\":{damage:.2},\"teleports\":{teleports}"),
    );
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let struck = f.arrows.len();
        let kept = f.arrows.iter().filter(|a| a.2).count();
        let head_struck = f.arrows.iter().filter(|a| is_head(a)).count();
        let head_kept = f.arrows.iter().filter(|a| is_head(a) && a.2).count();
        let _ = writeln!(
            file,
            "result name=fight shots={shots} own_arrow_hits={own} server_arrow_hits={server} melee_fx={melee} applied={applied} damage={damage:.2} struck={struck} struck_applied={kept} head_struck={head_struck} head_applied={head_kept}\n"
        );
    }
    FIGHT_TARGET.store(0, Relaxed);
    r.fight = None;
    true
}

/// One `attack` step: each round stands next to the target, faces it, presses and
/// releases fire, then reads the target's health as the server replicated it.
struct Attack {
    target: usize,
    round: u32,
    phase: AttackPhase,
    at: Instant,
    before: f32,
    applied: u32,
    damage: f32,
    rounds_on_dead: u32,
    misplaced: u32,
    /// Distance to the target's capsule and where the target stood when fire was pressed:
    /// a miss with the target close and still is the server's, one after it moved is aim.
    press_gap: f32,
    press_at: [f32; 3],
}

#[derive(Clone, Copy, PartialEq)]
enum AttackPhase {
    Place,
    Press,
    Release,
    Read,
}

/// Teams below this are wild creatures (ARK's own split: tribes and players are above).
const WILD_TEAM_MAX: i32 = 50_000;

/// A creature's location, capsule radius and half height (scaled), team, and health as
/// replicated to this client.
struct Creature {
    at: [f32; 3],
    radius: f32,
    half_height: f32,
    team: i32,
    health: f32,
}

fn creature(actor: *const u8) -> Option<Creature> {
    use crate::game::field::*;
    if actor.is_null() {
        return None;
    }
    let rd = |p: *const u8, off: usize| unsafe { *(p.add(off) as *const *const u8) };
    let root = rd(actor, AActor_RootComponent);
    let capsule = rd(actor, ACharacter_CapsuleComponent);
    let status = rd(actor, APrimalCharacter_MyCharacterStatusComponent);
    if root.is_null() || capsule.is_null() {
        return None;
    }
    let scale = unsafe { *(capsule.add(USceneComponent_RelativeScale3D) as *const [f32; 3]) };
    // The status component's copy reaches every client; the character's own field is the
    // fallback for a creature whose component hasn't replicated yet.
    let replicated = if status.is_null() { 0.0 } else { unsafe { *(status.add(UPrimalCharacterStatusComponent_ReplicatedCurrentStatusValues) as *const f32) } };
    let health = if replicated > 0.0 { replicated } else { unsafe { *(actor.add(APrimalCharacter_ReplicatedCurrentHealth) as *const f32) } };
    Some(Creature {
        at: unsafe { *(root.add(USceneComponent_RelativeLocation) as *const [f32; 3]) },
        radius: unsafe { *(capsule.add(UCapsuleComponent_CapsuleRadius) as *const f32) } * scale[0].abs().max(0.01),
        half_height: unsafe { *(capsule.add(UCapsuleComponent_CapsuleHalfHeight) as *const f32) } * scale[2].abs().max(0.01),
        team: unsafe { *(actor.add(AActor_TargetingTeam) as *const i32) },
        health,
    })
}

/// Every creature in the world, as actor addresses (freed copy of the engine's list).
fn creatures(e: &Engine) -> Vec<usize> {
    let (Some(get_all), Some(class)) = (e.get_all, e.dino_class) else { return vec![] };
    let world = unsafe { *(e.world as *const *mut c_void) };
    if world.is_null() {
        return vec![];
    }
    let mut arr = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { get_all(world, class(), &mut arr) };
    let out = (0..arr.num.max(0) as usize).map(|i| unsafe { *arr.data.add(i) } as usize).filter(|&a| a != 0).collect();
    if !arr.data.is_null() {
        unsafe { (e.free)(arr.data as *mut c_void) };
    }
    out
}

fn creature_mesh(actor: *const u8) -> *const u8 {
    unsafe { *(actor.add(crate::game::field::ACharacter_Mesh) as *const *const u8) }
}

/// The first bone of a creature's skeleton whose name holds "head", as an `FName`.
fn head_bone(e: &Engine, actor: *const u8) -> Option<u64> {
    let get_name = e.bone_name?;
    let mesh = creature_mesh(actor);
    if mesh.is_null() {
        return None;
    }
    let bones = unsafe { &*(mesh.add(crate::game::field::USkinnedMeshComponent_SpaceBases) as *const TArray) };
    for i in 0..bones.num.max(0) {
        let mut name = [0u8; 8];
        unsafe { get_name(mesh, &mut name, i) };
        let text = fname_string(e, &name);
        if text.to_ascii_lowercase().contains("head") {
            say(&format!("fight: aiming at bone {text} ({} bones)", bones.num));
            return Some(u64::from_le_bytes(name));
        }
    }
    say("fight: no head bone; aiming at the body");
    None
}

fn bone_location(e: &Engine, actor: *const u8, bone: u64) -> Option<[f32; 3]> {
    let get = e.bone_location?;
    let mesh = creature_mesh(actor);
    if mesh.is_null() {
        return None;
    }
    let mut at = [0f32; 3];
    // EBoneSpaces::WorldSpace
    unsafe { get(mesh, &mut at, bone, 0) };
    Some(at)
}

/// An `FName`'s text.
fn fname_string(e: &Engine, name: &[u8; 8]) -> String {
    let Some(f) = e.fname_to_string else { return String::new() };
    let mut out = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { f(name.as_ptr() as *const c_void, &mut out) };
    let text = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { (e.free)(out.data as *mut c_void) };
    }
    text
}

/// An object's name (`UObjectBase::Name` at +0x18, the same in every UE4 build).
fn object_name(e: &Engine, obj: *const u8) -> String {
    let Some(f) = e.fname_to_string else { return String::new() };
    if obj.is_null() {
        return "none".into();
    }
    let mut out = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { f(obj.add(0x18) as *const c_void, &mut out) };
    let name = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { (e.free)(out.data as *mut c_void) };
    }
    name
}

/// Full client-side weapon state snapshot for diagnosing reload/clip desync.
#[derive(Clone, Debug)]
struct WeaponSnap {
    name: String,
    clip: i32,
    ammo: i32,
    state: u32,
    pending_reload: bool,
    client_already_reloaded: bool,
    client_triggers: bool,
    wants_auto_reload: bool,
    auto_reload_timer: f32,
    last_fire_time: f64,
}

fn read_weapon(e: &Engine, pc: *mut c_void) -> Option<WeaponSnap> {
    use crate::game::field::*;
    let f = fields()?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let w = unsafe { *(pawn.add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
    if w.is_null() {
        return None;
    }
    Some(WeaponSnap {
        name: object_name(e, w),
        clip: unsafe { *(w.add(AShooterWeapon_CurrentAmmoInClip) as *const i32) },
        ammo: unsafe { *(w.add(AShooterWeapon_CurrentAmmo) as *const i32) },
        state: unsafe { *(w.add(AShooterWeapon_CurrentState) as *const u32) },
        pending_reload: (unsafe { *(w.add(AShooterWeapon_bPendingReload) as *const u32) } & AShooterWeapon_bPendingReload_MASK) != 0,
        client_already_reloaded: unsafe { *(w.add(AShooterWeapon_bClientAlreadyReloaded) as *const u8) } != 0,
        client_triggers: (unsafe { *(w.add(AShooterWeapon_bClientTriggersHandleFiring) as *const u32) } & AShooterWeapon_bClientTriggersHandleFiring_MASK) != 0,
        wants_auto_reload: (unsafe { *(w.add(AShooterWeapon_bWantsToAutoReload) as *const u8) } & (AShooterWeapon_bWantsToAutoReload_MASK as u8)) != 0,
        auto_reload_timer: unsafe { *(w.add(AShooterWeapon_AutoReloadTimer) as *const f32) },
        last_fire_time: unsafe { *(w.add(AShooterWeapon_LastFireTime) as *const f64) },
    })
}

fn press_reload(e: &Engine, pc: *mut c_void) -> bool {
    let (Some(f), Some(on_reload)) = (fields(), e.on_reload) else { return false };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *mut c_void) };
    if pawn.is_null() {
        return false;
    }
    unsafe { on_reload(pawn) };
    true
}

#[derive(Clone, Copy, PartialEq)]
enum SrPhase {
    Place,
    WaitReady,
    KiteSprint,
    KiteStop,
    Fire,
    HoldFire,
    DelayReload,
    WaitReload,
    RecoverUnequip,
    RecoverEquip,
}

struct ShootReloadState {
    target: usize,
    round: u32,
    phase: SrPhase,
    at: Instant,
    round_started: Instant,
    misplaced: u32,
    clip_before: i32,
    ammo_before: i32,
    last_fire_before: f64,
    last_run_before: f64,
    kite_start_pos: [f32; 3],
    health_before: f32,
    saw_fired: bool,
    saw_reloading: bool,
    ever_already_reloaded: bool,
    stuck_since: Option<Instant>,
    stuck_logged: bool,
    last_retry_r: Option<Instant>,
    retry_r_count: u32,
    recover_item_id: u64,
    // Aggregate totals across all rounds.
    fired_rounds: u32,
    not_fired_rounds: u32,
    hits: u32,
    server_consumed: u32,
    restored_no_reload: u32,
    stuck_rounds: u32,
    hard_stuck_rounds: u32,
    stuck_durations_ms: Vec<u64>,
    wait_after_anim_ms: Vec<u64>,
    weapon_name: String,
}

/// Minimum time (ms) with clip=0, Idle, reload refused to count as a real stuck episode
/// (filters out normal ~150-350 ms RTT while a legitimate server ReloadWeapon RPC is in flight).
const REAL_STUCK_THRESHOLD_MS: u64 = 1000;

/// One tick of `shoot-reload`: fires and reloads rapidly against a wild creature, recording
/// every stuck episode (>=1 s clip=0, Idle, reload refused) and how long the client stays stuck.
fn shoot_reload_tick(e: &Engine, r: &mut Run, pc: *mut c_void, count: u32, range_cm: f32, hold_s: f32, reload_delay_s: f32, only: &str, kite: bool) -> bool {
    let (Some(start), Some(stop)) = (e.start_fire, e.stop_fire) else {
        fail(e, r, "shoot-reload: OnStartFire/OnStopFire not in the PDB");
        return false;
    };
    if e.on_reload.is_none() {
        fail(e, r, "shoot-reload: AShooterCharacter::OnReload not in the PDB");
        return false;
    }
    let Some(me) = player_location(pc) else { return false };
    let pawn_ptr = fields().map(|f| unsafe { *((pc as *const u8).add(f.pawn) as *const *mut c_void) }).unwrap_or(std::ptr::null_mut());
    if pawn_ptr.is_null() {
        return false;
    }
    let w_opt = read_weapon(e, pc);
    // While recovering from a hard-stuck weapon by unequipping and re-equipping, weapon may temporarily be Fists/none.
    let recovering = r.shoot_reload.as_ref().is_some_and(|s| matches!(s.phase, SrPhase::RecoverUnequip | SrPhase::RecoverEquip));
    if !recovering && w_opt.is_none() {
        if r.since.elapsed().as_secs() >= 5 {
            fail(e, r, "shoot-reload: no weapon equipped");
        }
        return false;
    }
    let a = r.shoot_reload.get_or_insert_with(|| {
        let w = w_opt.as_ref().unwrap();
        ShootReloadState {
            target: 0,
            round: 0,
            phase: SrPhase::Place,
            at: Instant::now(),
            round_started: Instant::now(),
            misplaced: 0,
            clip_before: w.clip,
            ammo_before: w.ammo,
            last_fire_before: w.last_fire_time,
            last_run_before: 0.0,
            kite_start_pos: [0.0; 3],
            health_before: 0.0,
            saw_fired: false,
            saw_reloading: false,
            ever_already_reloaded: false,
            stuck_since: None,
            stuck_logged: false,
            last_retry_r: None,
            retry_r_count: 0,
            recover_item_id: 0,
            fired_rounds: 0,
            not_fired_rounds: 0,
            hits: 0,
            server_consumed: 0,
            restored_no_reload: 0,
            stuck_rounds: 0,
            hard_stuck_rounds: 0,
            stuck_durations_ms: Vec::new(),
            wait_after_anim_ms: Vec::new(),
            weapon_name: w.name.clone(),
        }
    });
    if !recovering {
        if let Some(ref w) = w_opt {
            a.weapon_name = w.name.clone();
            // Remember the current weapon's AssociatedPrimalItem ID so we can unequip+re-equip after a hard stuck.
            use crate::game::field::*;
            let wp = unsafe { *((pawn_ptr as *const u8).add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
            if !wp.is_null() {
                let item = unsafe { *(wp.add(AShooterWeapon_AssociatedPrimalItem) as *const *const u8) };
                if !item.is_null() {
                    a.recover_item_id = unsafe { *(item.add(UPrimalItem_ItemID) as *const u64) };
                }
            }
        }
    }

    if recovering {
        let since = a.at.elapsed().as_secs_f64();
        let held_name = w_opt.as_ref().map(|w| w.name.as_str()).unwrap_or("none");
        match a.phase {
            SrPhase::RecoverUnequip => {
                if !held_name.eq_ignore_ascii_case(&a.weapon_name) || since >= 2.0 {
                    // Now re-equip the weapon item!
                    if let (Some(f), Some(use_item)) = (fields(), e.use_item) {
                        let inv = unsafe { *((pawn_ptr as *const u8).add(crate::game::field::APrimalCharacter_MyInventoryComponent) as *const *mut c_void) };
                        let _ = f;
                        if !inv.is_null() && a.recover_item_id != 0 {
                            unsafe { use_item(pc, inv, a.recover_item_id) };
                        }
                    }
                    a.phase = SrPhase::RecoverEquip;
                    a.at = Instant::now();
                }
            }
            SrPhase::RecoverEquip => {
                let back = w_opt.as_ref().is_some_and(|w| !w.name.to_ascii_lowercase().contains("fists") && w.name != "none" && w.state == 0);
                if back || since >= 3.0 {
                    a.phase = SrPhase::WaitReady;
                    a.at = Instant::now();
                    a.last_retry_r = None;
                }
            }
            _ => {}
        }
        r.progress = (Instant::now(), r.ticks);
        return false;
    }

    let w = w_opt.unwrap();

    let all = creatures(e);
    let alive = |t: usize| all.contains(&t) && creature(t as *const u8).is_some_and(|c| c.health > 0.0);
    if a.target == 0 || !alive(a.target) {
        let d2 = |p: [f32; 3]| (0..3).map(|i| (p[i] - me[i]) * (p[i] - me[i])).sum::<f32>();
        let next = all
            .iter()
            .filter(|&&t| only.is_empty() || object_name(e, t as *const u8).to_ascii_lowercase().contains(&only.to_ascii_lowercase()))
            .filter_map(|&t| creature(t as *const u8).filter(|c| c.team < WILD_TEAM_MAX && c.health > 0.0).map(|c| (t, d2(c.at))))
            .min_by(|x, y| x.1.total_cmp(&y.1));
        let Some((t, d)) = next else {
            if r.since.elapsed().as_secs() >= 10 {
                fail(e, r, &format!("shoot-reload: no living wild creature matching '{only}'"));
            }
            return false;
        };
        if a.target != 0 {
            say(&format!("shoot-reload: target gone after round {}; switching ({:.0} m away)", a.round, d.sqrt() / 100.0));
        }
        a.target = t;
        a.phase = SrPhase::Place;
        a.at = Instant::now();
    }
    let Some(c) = creature(a.target as *const u8) else { return false };
    let face = |pc: *mut c_void, me: [f32; 3]| {
        let rot = look_at([me[0], me[1], me[2] + 60.0], c.at);
        let f: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
        unsafe { f(pc, &rot) };
    };
    let gap = ((me[0] - c.at[0]).powi(2) + (me[1] - c.at[1]).powi(2)).sqrt() - c.radius;
    let since = a.at.elapsed().as_secs_f64();

    let finish_round = |a: &mut ShootReloadState, w_now: &WeaponSnap, c_now: &Creature, raw_wait_ms: Option<u64>, hard_stuck: bool| -> bool {
        let hit = c_now.health < a.health_before - 0.01;
        let consumed = w_now.ammo < a.ammo_before;
        a.round += 1;
        if a.saw_fired {
            a.fired_rounds += 1;
        } else {
            a.not_fired_rounds += 1;
        }
        if hit {
            a.hits += 1;
        }
        if consumed {
            a.server_consumed += 1;
        }
        if let Some(ms) = raw_wait_ms {
            a.wait_after_anim_ms.push(ms);
        }
        let real_stuck = hard_stuck || raw_wait_ms.is_some_and(|ms| ms >= REAL_STUCK_THRESHOLD_MS);
        let restored = a.saw_fired && !consumed && w_now.clip > 0 && !real_stuck;
        if restored {
            a.restored_no_reload += 1;
        }
        if real_stuck {
            a.stuck_rounds += 1;
            a.stuck_durations_ms.push(raw_wait_ms.unwrap_or(0));
        }
        if hard_stuck {
            a.hard_stuck_rounds += 1;
        }
        let cycle_ms = a.round_started.elapsed().as_millis() as u64;
        crate::diag::event(
            "shoot_reload_round",
            &format!(
                "round {}/{count}: {} fired={} consumed={} hit={} real_stuck={} wait={}ms hard={} restored={} clip={}->{} ammo={}->{} state={} already_reloaded={} retries={} ({cycle_ms}ms)",
                a.round, w_now.name, a.saw_fired, consumed, hit, real_stuck, raw_wait_ms.unwrap_or(0), hard_stuck, restored,
                a.clip_before, w_now.clip, a.ammo_before, w_now.ammo, w_now.state, a.ever_already_reloaded, a.retry_r_count
            ),
            &format!(
                "\"round\":{},\"weapon\":\"{}\",\"kite\":{kite},\"fired\":{},\"consumed\":{},\"hit\":{},\"stuck\":{},\"wait_ms\":{},\"stuck_ms\":{},\"hard_stuck\":{},\"restored\":{},\"clip_before\":{},\"clip_after\":{},\"ammo_before\":{},\"ammo\":{},\"already_reloaded\":{},\"retries\":{},\"cycle_ms\":{}",
                a.round, w_now.name, a.saw_fired, consumed, hit, real_stuck, raw_wait_ms.unwrap_or(0), if real_stuck { raw_wait_ms.unwrap_or(0) } else { 0 }, hard_stuck, restored,
                a.clip_before, w_now.clip, a.ammo_before, w_now.ammo, a.ever_already_reloaded, a.retry_r_count, cycle_ms
            ),
        );
        if a.round >= count {
            let mut durs = a.stuck_durations_ms.clone();
            durs.sort_unstable();
            let mean_ms = if durs.is_empty() { 0.0 } else { durs.iter().sum::<u64>() as f64 / durs.len() as f64 };
            let p50_ms = durs.get(durs.len() / 2).copied().unwrap_or(0);
            let max_ms = durs.last().copied().unwrap_or(0);
            let mut waits = a.wait_after_anim_ms.clone();
            waits.sort_unstable();
            let wait_p50 = waits.get(waits.len() / 2).copied().unwrap_or(0);
            let wait_max = waits.last().copied().unwrap_or(0);
            let pct = if a.round > 0 { a.stuck_rounds as f64 * 100.0 / a.round as f64 } else { 0.0 };
            say(&format!(
                "shoot-reload: {} kite={kite} rounds={} fired={} consumed={} hits={} stuck={}/{} ({pct:.1}%) hard_stuck={} restored={} stuck_ms(mean={mean_ms:.0},p50={p50_ms},max={max_ms}) wait_ms(p50={wait_p50},max={wait_max})",
                a.weapon_name, a.round, a.fired_rounds, a.server_consumed, a.hits, a.stuck_rounds, a.round, a.hard_stuck_rounds, a.restored_no_reload
            ));
            crate::diag::event(
                "shoot_reload_result",
                &format!("{} kite={kite} stuck {}/{} ({pct:.1}%) hard={} restored={} mean={mean_ms:.0}ms max={max_ms}ms", a.weapon_name, a.stuck_rounds, a.round, a.hard_stuck_rounds, a.restored_no_reload),
                &format!(
                    "\"weapon\":\"{}\",\"kite\":{kite},\"rounds\":{},\"fired\":{},\"consumed\":{},\"not_fired\":{},\"hits\":{},\"stuck\":{},\"stuck_pct\":{:.2},\"hard_stuck\":{},\"restored\":{},\"stuck_mean_ms\":{:.0},\"stuck_p50_ms\":{},\"stuck_max_ms\":{},\"wait_p50_ms\":{},\"wait_max_ms\":{}",
                    a.weapon_name, a.round, a.fired_rounds, a.server_consumed, a.not_fired_rounds, a.hits, a.stuck_rounds, pct, a.hard_stuck_rounds, a.restored_no_reload, mean_ms, p50_ms, max_ms, wait_p50, wait_max
                ),
            );
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
                let _ = writeln!(
                    f,
                    "result name=shoot_reload weapon={} kite={kite} rounds={} fired={} consumed={} hits={} stuck={} stuck_pct={:.2} hard_stuck={} restored={} stuck_mean_ms={:.0} stuck_p50_ms={} stuck_max_ms={} wait_p50_ms={} wait_max_ms={}\n",
                    a.weapon_name, a.round, a.fired_rounds, a.server_consumed, a.hits, a.stuck_rounds, pct, a.hard_stuck_rounds, a.restored_no_reload, mean_ms, p50_ms, max_ms, wait_p50, wait_max
                );
            }
            return true;
        }
        false
    };

    match a.phase {
        SrPhase::Place => {
            if gap > 45.0 + range_cm + 200.0 || a.round == 0 {
                let (dx, dy) = (me[0] - c.at[0], me[1] - c.at[1]);
                let flat = (dx * dx + dy * dy).sqrt().max(1.0);
                let dist = c.radius + 45.0 + range_cm;
                let spot = [c.at[0] + dx / flat * dist, c.at[1] + dy / flat * dist, c.at[2] - c.half_height + 100.0];
                let _ = console(e, pc, &format!("cheat SetPlayerPos {:.0} {:.0} {:.0}", spot[0], spot[1], spot[2]));
            }
            a.phase = SrPhase::WaitReady;
            a.at = Instant::now();
            a.last_retry_r = None;
        }
        SrPhase::WaitReady => {
            face(pc, me);
            if gap > 45.0 + range_cm + 250.0 {
                if since >= 1.5 {
                    a.misplaced += 1;
                    if a.misplaced >= 10 {
                        r.shoot_reload = None;
                        fail(e, r, &format!("shoot-reload: still {gap:.0} cm from target after 10 teleports"));
                        return false;
                    }
                    a.phase = SrPhase::Place;
                    a.at = Instant::now();
                }
                r.progress = (Instant::now(), r.ticks);
                return false;
            }
            a.misplaced = 0;
            if w.clip > 0 && w.state == 0 && !w.pending_reload {
                a.phase = if kite { SrPhase::KiteSprint } else { SrPhase::Fire };
                a.at = Instant::now();
            } else if w.clip == 0 && w.state == 0 && !w.pending_reload {
                if w.ammo <= 0 {
                    let round_num = a.round + 1;
                    r.shoot_reload = None;
                    fail(e, r, &format!("shoot-reload: out of ammo before round {round_num}"));
                    return false;
                }
                if a.last_retry_r.is_none_or(|t| t.elapsed().as_millis() >= 400) {
                    press_reload(e, pc);
                    a.last_retry_r = Some(Instant::now());
                }
                if since >= 8.0 {
                    let round_num = a.round + 1;
                    r.shoot_reload = None;
                    fail(e, r, &format!("shoot-reload: weapon stayed empty before round {round_num} (state={} already_reloaded={})", w.state, w.client_already_reloaded));
                    return false;
                }
            } else if since >= 8.0 {
                let round_num = a.round + 1;
                r.shoot_reload = None;
                fail(e, r, &format!("shoot-reload: weapon never returned to Idle before round {round_num} (state={} pending={})", w.state, w.pending_reload));
                return false;
            }
        }
        SrPhase::KiteSprint => {
            // Turn toward the strafe direction and sprint forward for 0.45 s: ARK's
            // APrimalCharacter::IsRunning requires dot(velocity, look_forward) >= RunMinVelocityRotDot,
            // so turning and sprinting forward via MoveForward(1.0) (then snapping back to shoot) is real player kiting.
            if let (Some(set_run), Some(move_fwd)) = (e.set_running, e.move_forward) {
                if since < 0.02 {
                    a.kite_start_pos = me;
                }
                let (dx, dy) = (c.at[0] - me[0], c.at[1] - me[1]);
                let flat = (dx * dx + dy * dy).sqrt().max(1.0);
                let sign = if a.round % 2 == 0 { 1.0f32 } else { -1.0f32 };
                let dir = [-dy / flat * sign, dx / flat * sign, 0.0];
                let yaw = dir[1].atan2(dir[0]).to_degrees();
                let rot = [0.0f32, yaw, 0.0];
                let set_rot: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
                unsafe {
                    set_rot(pc, &rot);
                    set_run(pawn_ptr, true);
                    move_fwd(pawn_ptr, 1.0);
                    if let Some(add_move) = e.add_movement {
                        add_move(pawn_ptr, &dir, 1.0, false);
                    }
                }
                if since >= 0.45 {
                    unsafe { set_run(pawn_ptr, false) };
                    a.last_run_before = unsafe { *((pawn_ptr as *const u8).add(crate::game::field::APrimalCharacter_LastRunningTime) as *const f64) };
                    let moved = ((me[0] - a.kite_start_pos[0]).powi(2) + (me[1] - a.kite_start_pos[1]).powi(2)).sqrt();
                    if a.round < 3 {
                        say(&format!("shoot-reload: kite sprint r{} moved={moved:.0}cm last_run={:.2}", a.round + 1, a.last_run_before));
                    }
                    face(pc, me);
                    a.phase = SrPhase::KiteStop;
                    a.at = Instant::now();
                }
            } else {
                a.phase = SrPhase::Fire;
                a.at = Instant::now();
            }
        }
        SrPhase::KiteStop => {
            // Human stop-to-shoot timings right past the client's 0.25 s sprint cooldown:
            // client CanFire passes locally, while server may still see LastRunningTime < 0.25 s.
            face(pc, me);
            const POST_SPRINT: [f64; 5] = [0.255, 0.27, 0.29, 0.34, 0.42];
            let wait_s = POST_SPRINT[(a.round as usize) % POST_SPRINT.len()];
            if since >= wait_s {
                a.phase = SrPhase::Fire;
                a.at = Instant::now();
            }
        }
        SrPhase::Fire => {
            face(pc, me);
            a.round_started = Instant::now();
            a.clip_before = w.clip;
            a.ammo_before = w.ammo;
            a.last_fire_before = w.last_fire_time;
            a.health_before = c.health;
            a.saw_fired = false;
            a.saw_reloading = false;
            a.ever_already_reloaded = w.client_already_reloaded;
            a.stuck_since = None;
            a.stuck_logged = false;
            a.last_retry_r = None;
            a.retry_r_count = 0;
            unsafe { start(pc) };
            a.phase = SrPhase::HoldFire;
            a.at = Instant::now();
        }
        SrPhase::HoldFire => {
            face(pc, me);
            if w.clip < a.clip_before || (w.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                a.saw_fired = true;
            }
            if since >= hold_s as f64 {
                unsafe { stop(pc) };
                if let Some(w2) = read_weapon(e, pc) {
                    if w2.clip < a.clip_before || (w2.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                        a.saw_fired = true;
                    }
                }
                if reload_delay_s < 0.0 {
                    a.phase = SrPhase::WaitReload;
                    a.at = Instant::now();
                } else if reload_delay_s <= 0.001 {
                    press_reload(e, pc);
                    a.phase = SrPhase::WaitReload;
                    a.at = Instant::now();
                } else {
                    a.phase = SrPhase::DelayReload;
                    a.at = Instant::now();
                }
            }
        }
        SrPhase::DelayReload => {
            face(pc, me);
            if w.clip < a.clip_before || (w.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                a.saw_fired = true;
            }
            if since >= reload_delay_s as f64 {
                press_reload(e, pc);
                a.phase = SrPhase::WaitReload;
                a.at = Instant::now();
            }
        }
        SrPhase::WaitReload => {
            face(pc, me);
            if w.clip < a.clip_before || (w.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                a.saw_fired = true;
            }
            if w.state == 2 || w.pending_reload {
                a.saw_reloading = true;
            }
            if w.client_already_reloaded {
                a.ever_already_reloaded = true;
            }

            // Round done once clip is loaded and weapon is back to Idle.
            if w.clip > 0 && w.state == 0 && !w.pending_reload && (a.saw_fired || since >= 0.45) {
                let raw_wait_ms = a.stuck_since.map(|t| t.elapsed().as_millis() as u64);
                if let Some(ms) = raw_wait_ms {
                    if ms >= REAL_STUCK_THRESHOLD_MS {
                        crate::diag::event(
                            "weapon_stuck_recovered",
                            &format!("round {}: {} unstuck after {ms} ms (clip={} state={} retries={})", a.round + 1, w.name, w.clip, w.state, a.retry_r_count),
                            &format!("\"round\":{},\"weapon\":\"{}\",\"stuck_ms\":{ms},\"clip\":{},\"retries\":{}", a.round + 1, w.name, w.clip, a.retry_r_count),
                        );
                    }
                }
                if finish_round(a, &w, &c, raw_wait_ms, false) {
                    r.shoot_reload = None;
                    return true;
                }
                a.phase = if gap > 45.0 + range_cm + 200.0 {
                    SrPhase::Place
                } else if kite {
                    SrPhase::KiteSprint
                } else {
                    SrPhase::Fire
                };
                a.at = Instant::now();
                r.progress = (Instant::now(), r.ticks);
                return false;
            }

            // Detect stuck: empty clip, Idle (not reloading), and pressing Reload does not start a reload.
            let reload_ended_empty = a.saw_reloading && w.clip == 0 && w.state == 0 && !w.pending_reload;
            let never_started_empty = !a.saw_reloading
                && w.clip == 0
                && w.state == 0
                && !w.pending_reload
                && since >= 0.35
                && (reload_delay_s >= 0.0 || !w.wants_auto_reload || w.auto_reload_timer <= 0.0);

            if reload_ended_empty || never_started_empty {
                if w.ammo <= 0 {
                    let round_num = a.round + 1;
                    r.shoot_reload = None;
                    fail(e, r, &format!("shoot-reload: out of ammo during round {round_num}"));
                    return false;
                }
                if a.last_retry_r.is_none_or(|t| t.elapsed().as_millis() >= 200) {
                    press_reload(e, pc);
                    a.retry_r_count += 1;
                    a.last_retry_r = Some(Instant::now());
                    if let Some(w2) = read_weapon(e, pc) {
                        if w2.clip == 0 && w2.state == 0 && !w2.pending_reload && a.stuck_since.is_none() {
                            a.stuck_since = Some(Instant::now());
                        }
                    }
                }
                if let Some(st) = a.stuck_since {
                    let ms = st.elapsed().as_millis() as u64;
                    // Log once when the wait crosses 1.0 s (real stuck episode, not normal RTT).
                    if ms >= REAL_STUCK_THRESHOLD_MS && !a.stuck_logged {
                        a.stuck_logged = true;
                        crate::diag::event(
                            "weapon_stuck",
                            &format!(
                                "round {}: {} STUCK >=1s (clip=0, state=0, reload refused; already_reloaded={} saw_reloading={} ammo={})",
                                a.round + 1, w.name, w.client_already_reloaded, a.saw_reloading, w.ammo
                            ),
                            &format!(
                                "\"round\":{},\"weapon\":\"{}\",\"already_reloaded\":{},\"saw_reloading\":{},\"ammo\":{}",
                                a.round + 1, w.name, w.client_already_reloaded, a.saw_reloading, w.ammo
                            ),
                        );
                    }
                    if ms >= 6000 {
                        crate::diag::event(
                            "weapon_stuck_timeout",
                            &format!("round {}: {} still stuck after {ms} ms (clip={} state={} already_reloaded={}); unequipping to recover", a.round + 1, w.name, w.clip, w.state, w.client_already_reloaded),
                            &format!("\"round\":{},\"weapon\":\"{}\",\"stuck_ms\":{ms},\"already_reloaded\":{}", a.round + 1, w.name, w.client_already_reloaded),
                        );
                        if finish_round(a, &w, &c, Some(ms), true) {
                            r.shoot_reload = None;
                            return true;
                        }
                        // Unequip & re-equip the weapon to unstick before the next round (as a player must).
                        put_away_weapon(e, pc);
                        a.phase = SrPhase::RecoverUnequip;
                        a.at = Instant::now();
                        r.progress = (Instant::now(), r.ticks);
                        return false;
                    }
                }
            } else if since >= 8.0 {
                let ms = a.stuck_since.map_or((since * 1000.0) as u64, |t| t.elapsed().as_millis() as u64);
                crate::diag::event(
                    "weapon_stuck_timeout",
                    &format!("round {}: {} state={} hung for {ms} ms (clip={} pending={} already_reloaded={})", a.round + 1, w.name, w.state, w.clip, w.pending_reload, w.client_already_reloaded),
                    &format!("\"round\":{},\"weapon\":\"{}\",\"stuck_ms\":{ms},\"state\":{},\"pending\":{},\"already_reloaded\":{}", a.round + 1, w.name, w.state, w.pending_reload, w.client_already_reloaded),
                );
                if finish_round(a, &w, &c, Some(ms), true) {
                    r.shoot_reload = None;
                    return true;
                }
                put_away_weapon(e, pc);
                a.phase = SrPhase::RecoverUnequip;
                a.at = Instant::now();
                r.progress = (Instant::now(), r.ticks);
                return false;
            }
        }
        SrPhase::RecoverUnequip | SrPhase::RecoverEquip => {}
    }
    r.progress = (Instant::now(), r.ticks);
    false
}

/// The player's `EMovementMode` (3 is swimming, where a bow doesn't fire); -1 without a body.
fn movement_mode(pc: *mut c_void) -> i32 {
    use crate::game::field::*;
    let Some(f) = fields() else { return -1 };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return -1;
    }
    let cm = unsafe { *(pawn.add(ACharacter_CharacterMovement) as *const *const u8) };
    if cm.is_null() { -1 } else { unsafe { *cm.add(UCharacterMovementComponent_MovementMode) as i32 } }
}

fn current_weapon(pc: *mut c_void) -> Option<*mut c_void> {
    let f = fields()?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let w = unsafe { *(pawn.add(crate::game::field::AShooterCharacter_CurrentWeapon) as *const *mut c_void) };
    (!w.is_null()).then_some(w)
}

/// The player's weapon in hand and the ammo loaded in it.
fn held_weapon(e: &Engine, pc: *mut c_void) -> (String, i32) {
    use crate::game::field::*;
    let Some(f) = fields() else { return (String::new(), 0) };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return ("none".into(), 0);
    }
    let w = unsafe { *(pawn.add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
    let clip = if w.is_null() { 0 } else { unsafe { *(w.add(AShooterWeapon_CurrentAmmoInClip) as *const i32) } };
    let item = if w.is_null() { std::ptr::null() } else { unsafe { *(w.add(AShooterWeapon_AssociatedPrimalItem) as *const *const u8) } };
    // A broken weapon in hand fires nothing; name it so `equip` takes another.
    if !item.is_null() && e.item_broken.is_some_and(|broken| unsafe { broken(item) }) {
        return (format!("broken {}", object_name(e, w)), clip);
    }
    (object_name(e, w), clip)
}

/// "Bow" for `WeapBow_C_0`; empty for a broken weapon or none.
fn weapon_kind(held: &str) -> String {
    held.strip_prefix("Weap").and_then(|s| s.split("_C_").next()).unwrap_or("").to_string()
}

/// Uses an item in the player's inventory whose name holds `name` and that isn't broken
/// (a saved character keeps the worn-out ones of earlier runs); false when there is none yet.
fn use_inventory_item(e: &Engine, pc: *mut c_void, name: &str) -> bool {
    use crate::game::field::*;
    let (Some(f), Some(use_item)) = (fields(), e.use_item) else { return false };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return false;
    }
    let inv = unsafe { *(pawn.add(APrimalCharacter_MyInventoryComponent) as *const *mut u8) };
    if inv.is_null() {
        return false;
    }
    let items = unsafe { &*(inv.add(UPrimalInventoryComponent_InventoryItems) as *const TArray) };
    let want = name.to_ascii_lowercase();
    for i in (0..items.num.max(0) as usize).rev() {
        let item = unsafe { *items.data.add(i) } as *const u8;
        let item_name = object_name(e, item);
        if item_name.to_ascii_lowercase().contains(&want) && !e.item_broken.is_some_and(|broken| unsafe { broken(item) }) {
            // Order is the array's; the newest is not always last, so log which one.
            let id = unsafe { *(item.add(UPrimalItem_ItemID) as *const u64) };
            say(&format!("equip: using {item_name}"));
            unsafe { use_item(pc, inv as *mut c_void, id) };
            return true;
        }
    }
    false
}

/// Drags the newest inventory item matching `ammo_name` onto the newest item matching `weapon_name`.
fn attach_inventory_ammo(e: &Engine, pc: *mut c_void, ammo_name: &str, weapon_name: &str) -> bool {
    use crate::game::field::*;
    let (Some(f), Some(use_with)) = (fields(), e.use_item_with_item) else { return false };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return false;
    }
    let inv = unsafe { *(pawn.add(APrimalCharacter_MyInventoryComponent) as *const *mut u8) };
    if inv.is_null() {
        return false;
    }
    let items = unsafe { &*(inv.add(UPrimalInventoryComponent_InventoryItems) as *const TArray) };
    let want_ammo = ammo_name.to_ascii_lowercase();
    let want_weapon = weapon_name.to_ascii_lowercase();
    let mut ammo_found: Option<(u64, String)> = None;
    let mut weapon_found: Option<(u64, String)> = None;
    for i in (0..items.num.max(0) as usize).rev() {
        let item = unsafe { *items.data.add(i) } as *const u8;
        let item_name = object_name(e, item);
        let lower = item_name.to_ascii_lowercase();
        let id = unsafe { *(item.add(UPrimalItem_ItemID) as *const u64) };
        if ammo_found.is_none() && lower.contains(&want_ammo) {
            ammo_found = Some((id, item_name));
        } else if weapon_found.is_none() && lower.contains(&want_weapon) {
            weapon_found = Some((id, item_name));
        }
        if ammo_found.is_some() && weapon_found.is_some() {
            break;
        }
    }
    let (Some((aid, aname)), Some((wid, wname))) = (ammo_found, weapon_found) else { return false };
    say(&format!("attach-ammo: applying {aname} -> {wname}"));
    unsafe { use_with(pc, inv as *mut c_void, aid, wid, 0) };
    true
}

/// Uses the item behind the weapon in hand again, which puts it away (fists come out).
fn put_away_weapon(e: &Engine, pc: *mut c_void) {
    use crate::game::field::*;
    let (Some(f), Some(use_item)) = (fields(), e.use_item) else { return };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return;
    }
    let w = unsafe { *(pawn.add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
    let inv = unsafe { *(pawn.add(APrimalCharacter_MyInventoryComponent) as *const *mut c_void) };
    let item = if w.is_null() { std::ptr::null() } else { unsafe { *(w.add(AShooterWeapon_AssociatedPrimalItem) as *const *const u8) } };
    if item.is_null() || inv.is_null() {
        return;
    }
    say(&format!("equip: putting away {}", object_name(e, w)));
    unsafe { use_item(pc, inv, *(item.add(UPrimalItem_ItemID) as *const u64)) };
}

fn player_location(pc: *mut c_void) -> Option<[f32; 3]> {
    let f = fields()?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let root = unsafe { *(pawn.add(f.root_component) as *const *const u8) };
    (!root.is_null()).then(|| unsafe { *(root.add(f.relative_location) as *const [f32; 3]) })
}

/// Pitch and yaw (degrees) from `from` to `to`.
fn look_at(from: [f32; 3], to: [f32; 3]) -> [f32; 3] {
    let (dx, dy, dz) = (to[0] - from[0], to[1] - from[1], to[2] - from[2]);
    let flat = (dx * dx + dy * dy).sqrt();
    [dz.atan2(flat).to_degrees(), dy.atan2(dx).to_degrees(), 0.0]
}

/// One tick of an `attack` step; true when every round is done.
fn attack_tick(e: &Engine, r: &mut Run, pc: *mut c_void, count: u32, range_cm: f32, hold_s: f32, only: &str) -> bool {
    let (Some(start), Some(stop)) = (e.start_fire, e.stop_fire) else {
        say("attack: OnStartFire/OnStopFire not in the PDB");
        return true;
    };
    let Some(me) = player_location(pc) else { return false };
    let a = r.attack.get_or_insert_with(|| Attack {
        target: 0,
        round: 0,
        phase: AttackPhase::Place,
        at: Instant::now(),
        before: 0.0,
        applied: 0,
        damage: 0.0,
        rounds_on_dead: 0,
        misplaced: 0,
        press_gap: 0.0,
        press_at: [0.0; 3],
    });
    let all = creatures(e);
    // A target that died or left relevancy is replaced by the nearest living wild creature.
    let alive = |t: usize| all.contains(&t) && creature(t as *const u8).is_some_and(|c| c.health > 0.0);
    if a.target == 0 || !alive(a.target) {
        let d2 = |p: [f32; 3]| (0..3).map(|i| (p[i] - me[i]) * (p[i] - me[i])).sum::<f32>();
        let next = all
            .iter()
            .filter(|&&t| only.is_empty() || object_name(e, t as *const u8).to_ascii_lowercase().contains(&only.to_ascii_lowercase()))
            .filter_map(|&t| creature(t as *const u8).filter(|c| c.team < WILD_TEAM_MAX && c.health > 0.0).map(|c| (t, d2(c.at))))
            .min_by(|x, y| x.1.total_cmp(&y.1));
        let Some((t, d)) = next else { return false };
        if a.target != 0 {
            say(&format!("attack: target gone after round {}; next nearest wild creature {:.0} m away", a.round, d.sqrt() / 100.0));
        }
        a.target = t;
        a.phase = AttackPhase::Place;
    }
    let Some(c) = creature(a.target as *const u8) else { return false };
    let face = |pc: *mut c_void, me: [f32; 3]| {
        let rot = look_at([me[0], me[1], me[2] + 60.0], c.at);
        let f: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
        unsafe { f(pc, &rot) };
    };
    let since = a.at.elapsed().as_secs_f64();
    match a.phase {
        AttackPhase::Place => {
            let (dx, dy) = (me[0] - c.at[0], me[1] - c.at[1]);
            let flat = (dx * dx + dy * dy).sqrt().max(1.0);
            let dist = c.radius + 45.0 + range_cm;
            let spot = [c.at[0] + dx / flat * dist, c.at[1] + dy / flat * dist, c.at[2] - c.half_height + 100.0];
            let _ = console(e, pc, &format!("cheat SetPlayerPos {:.0} {:.0} {:.0}", spot[0], spot[1], spot[2]));
            a.phase = AttackPhase::Press;
            a.at = Instant::now();
        }
        AttackPhase::Press => {
            // Swing only once the teleport has landed next to the target; a target that
            // moved off meanwhile gets the player placed again. The gap is from the player's
            // centre (45 cm of it the player's own body); a punch reaches about 1.1 m of it.
            let gap = ((me[0] - c.at[0]).powi(2) + (me[1] - c.at[1]).powi(2)).sqrt() - c.radius;
            if gap > 45.0 + range_cm + 30.0 {
                if since >= 1.5 {
                    a.misplaced += 1;
                    if a.misplaced >= 10 {
                        r.attack = None;
                        fail(e, r, &format!("attack: still {gap:.0} cm from the target after 10 teleports (are cheats on?)"));
                        return false;
                    }
                    a.phase = AttackPhase::Place;
                }
                r.progress = (Instant::now(), r.ticks);
                return false;
            }
            a.misplaced = 0;
            face(pc, me);
            a.before = c.health;
            a.press_gap = gap;
            a.press_at = c.at;
            unsafe { start(pc) };
            a.phase = AttackPhase::Release;
            a.at = Instant::now();
        }
        AttackPhase::Release if since >= hold_s as f64 => {
            face(pc, me);
            unsafe { stop(pc) };
            a.phase = AttackPhase::Read;
            a.at = Instant::now();
        }
        AttackPhase::Read if since >= 1.6 => {
            let after = c.health;
            let hit = after < a.before - 0.01;
            a.round += 1;
            if hit {
                a.applied += 1;
                a.damage += a.before - after;
            }
            if after <= 0.0 {
                a.rounds_on_dead += 1;
            }
            let moved = ((c.at[0] - a.press_at[0]).powi(2) + (c.at[1] - a.press_at[1]).powi(2)).sqrt();
            let (weapon, clip) = held_weapon(e, pc);
            let target = object_name(e, a.target as *const u8);
            crate::diag::event(
                "attack_round",
                &format!(
                    "round {}: {target} health {:.1} -> {:.1}{} ({weapon}, {clip} loaded; {:.0} cm away at the press, moved {moved:.0} cm by the read)",
                    a.round,
                    a.before,
                    after,
                    if hit { "" } else { " (not applied)" },
                    a.press_gap
                ),
                &format!(
                    "\"round\":{},\"before\":{:.2},\"after\":{:.2},\"applied\":{hit},\"press_gap_cm\":{:.0},\"moved_cm\":{moved:.0},\"team\":{}",
                    a.round, a.before, after, a.press_gap, c.team
                ),
            );
            if a.round >= count {
                let (applied, damage) = (a.applied, a.damage);
                say(&format!("attack: {applied} of {count} attacks applied by the server, {damage:.1} damage in all"));
                crate::diag::event(
                    "attack_result",
                    &format!("{applied}/{count} applied"),
                    &format!("\"attempts\":{count},\"applied\":{applied},\"damage\":{damage:.2}"),
                );
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
                    let _ = writeln!(f, "result name=attack attempts={count} applied={applied} damage={damage:.2}\n");
                }
                r.attack = None;
                return true;
            }
            a.phase = AttackPhase::Place;
            a.at = Instant::now();
        }
        _ => {}
    }
    // Every round is progress; a stall here is a broken step, not a slow fight.
    r.progress = (Instant::now(), r.ticks);
    false
}

/// What the game is showing, in the terms a step waits on.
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
static AUTOJOIN_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn switch_value(prefix: &str) -> Option<String> {
    let cmd = crate::command_line();
    let lower_prefix = prefix.to_ascii_lowercase();
    for tok in cmd.split_whitespace() {
        let clean = tok.trim_matches('"');
        if clean.len() > lower_prefix.len() && clean[..lower_prefix.len()].eq_ignore_ascii_case(&lower_prefix) {
            let v = clean[lower_prefix.len()..].trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn parse_plus_switch(cmd: &str, flag: &str) -> Option<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in cmd.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    for pair in tokens.windows(2) {
        if pair[0].eq_ignore_ascii_case(flag) && !pair[1].is_empty() {
            return Some(pair[1].clone());
        }
    }
    None
}

fn parse_host_qport(raw: &str) -> Option<(String, u16)> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    if let Some((host, port_str)) = s.rsplit_once(':') {
        let host = host.trim();
        let port = port_str.trim().parse::<u16>().ok().filter(|&p| p > 0)?;
        if host.is_empty() {
            return None;
        }
        Some((host.to_string(), port))
    } else {
        Some((s.to_string(), 27015))
    }
}

fn auto_join_url() -> Option<String> {
    if let Some(addr) = switch_value("-arkjoin=") {
        return if let Some(pw) = switch_value("-arkpw=") {
            Some(format!("{addr}?Password={pw}"))
        } else {
            Some(addr)
        };
    }
    let cmd = crate::command_line();
    let connect = parse_plus_switch(&cmd, "+connect")?;
    let (host, qport) = parse_host_qport(&connect)?;
    IPC_QPORT.store(qport, Relaxed);
    SUPPRESS_STARTUP_STEAM_CONNECT.store(true, Relaxed);
    if let Some(pw) = parse_plus_switch(&cmd, "+password") {
        Some(format!("{host}:0?Password={pw}"))
    } else {
        Some(format!("{host}:0"))
    }
}

/// True when the DLL intercepted a `+connect` launch from `steam://connect/` so the
/// game's own broken `CheckPendingSessionInvite` -> `Finalize` must be skipped once.
static SUPPRESS_STARTUP_STEAM_CONNECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

type InviteFinalizeFn = unsafe extern "system" fn(*mut c_void);
type SteamCallbackRunFn = unsafe extern "system" fn(*mut c_void, *const u8);

static ORIG_INVITE_FINALIZE: OnceLock<InviteFinalizeFn> = OnceLock::new();

fn c_str_field(buf: &[u8]) -> String {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).trim().to_string()
}

/// Replaces `CCallback<FOnlineAsyncTaskManagerSteam, GameServerChangeRequested_t, false>::Run`
/// (slots 0 & 1) so clicking `steam://connect/<ip>:<qport>/<pw>` while ARK is open bypasses
/// ARK's broken `FOnlineAsyncTaskSteamFindServer` (512-byte heap overflow, DNS lockup,
/// "Unable to query server info for invite.") and uses our direct A2S + modsync + Steam ticket join.
unsafe extern "system" fn on_game_server_change_requested(_this: *mut c_void, pv_param: *const u8) {
    if pv_param.is_null() {
        return;
    }
    let raw = unsafe { std::slice::from_raw_parts(pv_param, 128) };
    let server = c_str_field(&raw[0..64]);
    let pw = c_str_field(&raw[64..128]);
    let Some((host, qport)) = parse_host_qport(&server) else {
        crate::log(&format!("steamjoin: ignoring empty/invalid GameServerChangeRequested '{server}'"));
        return;
    };
    crate::log(&format!(
        "steamjoin: GameServerChangeRequested -> {host}:{qport} (pw={} chars)",
        pw.len()
    ));
    crate::diag::event(
        "steamjoin",
        &format!("GameServerChangeRequested {host}:{qport}"),
        &format!("\"qport\":{qport},\"pw_len\":{}", pw.len()),
    );
    accept_ipc_join_line(&format!("{host}:0|{qport}|{pw}"), "steam_change");
}

/// Suppresses the one stock `FOnlineAsyncEventSteamInviteAccepted::Finalize` produced by
/// `CheckPendingSessionInvite` when our DLL already took over `+connect` on startup.
unsafe extern "system" fn invite_finalize_hook(this: *mut c_void) {
    if SUPPRESS_STARTUP_STEAM_CONNECT.swap(false, Relaxed) {
        crate::log("steamjoin: suppressed stock CheckPendingSessionInvite Finalize (handled by JonsPatch)");
        return;
    }
    if let Some(orig) = ORIG_INVITE_FINALIZE.get() {
        unsafe { orig(this) };
    }
}

pub fn is_bench_mode() -> bool {
    crate::has_switch("-arkbench") || crate::has_switch("-arkbenchwatch")
}

pub fn requested() -> bool {
    is_bench_mode() || auto_join_url().is_some()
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

pub fn install() {
    let Some(exe) = crate::exe() else {
        say("not inside ShooterGame.exe or ShooterGameServer.exe");
        return;
    };
    let auto_join = !is_bench_mode();
    let path = crate::exe_dir().join("ark-bench.txt");
    let steps = if auto_join {
        // On a mid-game hot-swap, do not re-arm startup `-arkjoin`/`+connect` from the
        // process command line (any unfinished join is restored via `take_carryover_join`).
        if crate::host::is_hotswap() {
            Ok(Vec::new())
        } else {
            match auto_join_url() {
                Some(url) => Ok(vec![Step::Join(url)]),
                None => Ok(Vec::new()),
            }
        }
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
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);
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
    if exe == Exe::Client {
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
                use_slot: std::array::from_fn(|i| at(&sym_use_slot(i as u8)).map(|a| std::mem::transmute::<usize, PlayerInput>(a))),
                start_reload: at("?StartReload@AShooterWeapon@@UEAAX_N@Z").map(|a| std::mem::transmute::<usize, unsafe extern "system" fn(*mut c_void, bool)>(a)),
                item_broken: at("?IsBroken@UPrimalItem@@QEBA_NXZ").map(|a| std::mem::transmute::<usize, unsafe extern "system" fn(*const u8) -> bool>(a)),
                bone_name: at("?GetBoneName@USkinnedMeshComponent@@QEBA?AVFName@@H@Z").map(|a| std::mem::transmute::<usize, GetBoneName>(a)),
                bone_location: at("?GetBoneLocation@USkinnedMeshComponent@@QEBA?AVFVector@@VFName@@H@Z").map(|a| std::mem::transmute::<usize, GetBoneLocation>(a)),
                melee_fx: at(SYM_MELEE_FX),
            })
            .ok();
    }
    if auto_join && !steps.is_empty() {
        let how = if SUPPRESS_STARTUP_STEAM_CONNECT.load(Relaxed) { "+connect" } else { "-arkjoin" };
        crate::log(&format!("autojoin: armed ({how}), engine tick hooked"));
    } else if auto_join {
        crate::log("diag: client engine tick hooked (live profiler, F1 console, arkjoin:// IPC ready)");
        AUTOJOIN_DONE.store(true, Relaxed);
    } else {
        say(&format!("{:?}, {} steps from {}, engine tick hooked", exe, steps.len(), path.display()));
    }
    // Restore any in-flight join carried over across a mid-game payload hot-swap.
    if crate::host::is_hotswap() {
        if let Some(line) = crate::host::take_carryover_join() {
            crate::log("arkjoin: restored in-flight join after payload hot-swap");
            *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(line);
            IPC_JOIN_PENDING.store(true, Release);
        }
    }
    if !steps.is_empty() || is_bench_mode() {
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
            auto_join,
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
        });
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstChangeNotificationW(path_name: *const u16, watch_subtree: i32, notify_filter: u32) -> *mut c_void;
    fn FindNextChangeNotification(change_handle: *mut c_void) -> i32;
    fn FindCloseChangeNotification(change_handle: *mut c_void) -> i32;
}

/// Checks `Win64\ark-join-now.txt` (written by `arkjoin://` when ARK is already open)
/// from a dedicated off-frame background thread so a website Join click is picked up and
/// its A2S/OWNINGID lookup starts immediately even if the game thread is busy in a menu.
/// Pending join/reconnect request (`host:port|qport|password`), kept in memory so passwords
/// never touch disk. Set either from `ark-join-now.txt` (website Join button) or from
/// `livemods` (`arkmods reconnect` during a server handover).
static PENDING_JOIN: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn has_pending_ipc_join() -> bool {
    IPC_JOIN_PENDING.load(Acquire)
}

fn accept_ipc_join_line(trimmed: &str, source: &str) {
    if trimmed.is_empty() {
        return;
    }
    let mut p = trimmed.splitn(3, '|');
    let addr = p.next().unwrap_or("").trim();
    let qport = p.next().and_then(|s| s.trim().parse::<u16>().ok()).unwrap_or(27015);
    let pw_len = p.next().unwrap_or("").trim().len();
    if addr.is_empty() {
        return;
    }
    JOIN_PAYLOAD_EPOCH.fetch_add(1, Release);
    crate::log(&format!(
        "arkjoin: received {source} join -> {addr} (qport {qport}, pw={pw_len} chars)"
    ));
    crate::diag::event(
        "arkjoin_ipc_received",
        &format!("{addr} ({source})"),
        &format!("\"qport\":{qport}"),
    );
    IPC_QPORT.store(qport, Relaxed);
    // A fresh A2S/OWNINGID lookup, off-frame; a handover reconnect must never reuse the
    // old server process's Steam ID, whereas a website click starts on the last answer.
    if source == "reconnect" {
        *STEAM_JOIN_TARGET.lock().unwrap_or_else(|e| e.into_inner()) = None;
        crate::modsync::forget(addr, qport);
    }
    crate::modsync::refresh(addr, qport);
    // A website join replaces a pending launch auto-join; a bench script keeps running so
    // its later steps (wait-pawn) see the join land.
    if !is_bench_mode() {
        AUTOJOIN_DONE.store(true, Relaxed);
    }
    if let Ok(mut run) = RUN.try_lock() {
        if run.as_ref().is_some_and(|r| r.auto_join) {
            *run = None;
        }
    }
    *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(trimmed.to_string());
    IPC_JOIN_PENDING.store(true, Release);
}

/// Saves any in-flight join target into loader RAM and stops any active sampler threads
/// before a between-frames hot-swap so the newly activated payload resumes cleanly.
pub(crate) fn on_deactivate() {
    let mut carried = false;
    if let Ok(mut g) = PENDING_JOIN.lock() {
        if let Some(line) = g.take() {
            crate::host::set_carryover_join(&line);
            carried = true;
        }
    }
    IPC_JOIN_PENDING.store(false, Release);
    if let Ok(mut run) = RUN.lock() {
        if let Some(mut r) = run.take() {
            if !carried && r.auto_join {
                if let Some(Step::Join(url)) = r.steps.get(r.next) {
                    let (clean, pw) = split_join_password(url);
                    let qport = match IPC_QPORT.load(Relaxed) {
                        0 => switch_value("-arkqport=").and_then(|s| s.parse::<u16>().ok()).unwrap_or(27015),
                        q => q,
                    };
                    let line = format!("{clean}|{qport}|{}", pw.as_deref().unwrap_or(""));
                    crate::host::set_carryover_join(&line);
                }
            }
            // Drop any active 1 kHz bench sampler so old payload threads terminate immediately.
            r.sampler = None;
        }
    }
}

static JOIN_PAYLOAD_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Checks if the server we are about to join wants a newer signed payload (either via
/// A2S_RULES `ARKPAYLOAD_i` or because it is our cluster host `77.216.152.253`).
/// Returns `false` while an update check/download/hot-swap is still in flight (bounded
/// at 10 s so offline/failure never blocks joining).
fn ensure_payload_for_join(s: &crate::modsync::Server) -> bool {
    static CHECK: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    let our_host = s.game.ip().octets() == [77, 216, 152, 253];
    let wanted = s.wanted_payload.unwrap_or(0);
    let cur = crate::host::payload_version();
    if wanted == 0 && !our_host {
        return true;
    }
    if !our_host && wanted > 0 && cur >= wanted {
        return true;
    }
    // For our own cluster, always check latest (wanted=0) even if A2S_RULES was cached at `cur`,
    // so a payload published while ARK stayed open hot-swaps right before `open`.
    let req_ver = if wanted > cur { wanted } else { 0 };
    let epoch = JOIN_PAYLOAD_EPOCH.load(Acquire);
    let key = format!("{}|v{req_ver}|cur{cur}|e{epoch}", s.game);
    let mut g = CHECK.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some((k, t0)) if *k == key => {
            let st = crate::host::poll_update();
            if (st == crate::host::UPDATE_CHECKING || st == crate::host::UPDATE_SWAPPING) && t0.elapsed() < Duration::from_secs(10) {
                return false;
            }
            true
        }
        _ => {
            crate::log(&format!(
                "loader: checking signed payload before joining {} (running v{cur}, server wants v{req_ver})",
                s.game
            ));
            let st = crate::host::request_update(req_ver);
            *g = Some((key, Instant::now()));
            !(st == crate::host::UPDATE_CHECKING || st == crate::host::UPDATE_SWAPPING)
        }
    }
}

pub(crate) fn queue_reconnect(line: &str) {
    accept_ipc_join_line(line.trim(), "reconnect");
}

fn ipc_join_disabled() -> bool {
    is_bench_mode() && !crate::has_switch("-arkipc")
}

fn check_ipc_join_file() {
    if ipc_join_disabled() {
        return;
    }
    let ipc = crate::exe_dir().join("ark-join-now.txt");
    let Ok(mut raw) = std::fs::read_to_string(&ipc) else {
        return;
    };
    if raw.trim().is_empty() {
        std::thread::sleep(Duration::from_millis(25));
        if let Ok(r2) = std::fs::read_to_string(&ipc) {
            raw = r2;
        }
    }
    let _ = std::fs::remove_file(&ipc);
    accept_ipc_join_line(raw.trim(), "ipc_bg");
}

/// Off-frame watcher thread for `Win64\ark-join-now.txt`. Wakes immediately via
/// `FindFirstChangeNotificationW` when a file is created/modified in `Win64`, with a
/// 150 ms fallback wait, so website Join clicks never wait for the game thread's tick.
fn ipc_join_watcher() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 0x0000_0001;
    const FILE_NOTIFY_CHANGE_LAST_WRITE: u32 = 0x0000_0010;

    let dir = crate::exe_dir();
    let dir_w: Vec<u16> = dir.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        FindFirstChangeNotificationW(
            dir_w.as_ptr(),
            0,
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
        )
    };
    check_ipc_join_file();
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        loop {
            if crate::host::is_deactivated() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
            check_ipc_join_file();
        }
    }
    loop {
        if crate::host::is_deactivated() {
            unsafe { FindCloseChangeNotification(handle) };
            return;
        }
        let wait = unsafe { WaitForSingleObject(handle, 150) };
        if crate::host::is_deactivated() {
            unsafe { FindCloseChangeNotification(handle) };
            return;
        }
        check_ipc_join_file();
        if wait == 0 && unsafe { FindNextChangeNotification(handle) } == 0 {
            unsafe { FindCloseChangeNotification(handle) };
            loop {
                if crate::host::is_deactivated() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
                check_ipc_join_file();
            }
        }
    }
}

fn ensure_ipc_watcher_started() {
    if ipc_join_disabled() || IPC_WATCHER_STARTED.swap(true, AcqRel) {
        return;
    }
    if std::thread::Builder::new()
        .name("ark-ipc-join".into())
        .spawn(ipc_join_watcher)
        .is_err()
    {
        IPC_WATCHER_STARTED.store(false, Release);
    }
}

fn poll_ipc_join(e: &Engine) {
    if e.exe != Exe::Client {
        return;
    }
    ensure_ipc_watcher_started();
    if !IPC_JOIN_PENDING.load(Acquire) {
        return;
    }
    let Some(line) = PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        IPC_JOIN_PENDING.store(false, Release);
        return;
    };
    let line = line.as_str();
    let mut parts = line.splitn(3, '|');
    let addr = parts.next().unwrap_or("").trim();
    let qport = parts.next().and_then(|s| s.trim().parse::<u16>().ok()).unwrap_or(27015);
    let pw = parts.next().unwrap_or("").trim();
    if addr.is_empty() {
        *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        IPC_JOIN_PENDING.store(false, Release);
        return;
    }
    IPC_QPORT.store(qport, Relaxed);
    let loading = unsafe { *(e.async_loading as *const bool) };
    let Some(pc) = any_controller(e).filter(|_| !loading) else {
        // Still booting or loading a map; keep PENDING_JOIN until a controller is ready.
        return;
    };
    crate::browserfix::stop_search_for_join();
    let found = match crate::modsync::lookup(addr, qport) {
        // A server that answered before joins on that answer at once; the ticket reads the
        // fresh Steam ID when the engine asks for it.
        crate::modsync::Lookup::Pending => match crate::modsync::last_good(addr, qport) {
            Some(s) => crate::modsync::Lookup::Ready(s),
            None => return,
        },
        other => other,
    };
    let resolved = match found {
        crate::modsync::Lookup::Pending => return,
        crate::modsync::Lookup::Unreachable => {
            if addr.ends_with(":0") || addr.contains(":0?") {
                crate::log(&format!("steamjoin: {addr} (qport {qport}) unreachable via A2S; cannot resolve game port"));
                *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
                IPC_JOIN_PENDING.store(false, Release);
                return;
            }
            // No Steam ID means no login ticket, and the server refuses that join outright;
            // the next tick asks again.
            return;
        }
        crate::modsync::Lookup::Ready(s) => {
            if !ensure_payload_for_join(&s) {
                return;
            }
            if !crate::modsync::ready(&s) {
                return;
            }
            if let Some(oid) = s.owning_id {
                *STEAM_JOIN_TARGET.lock().unwrap() = Some((oid, u32::from_be_bytes(s.game.ip().octets()), s.game.port()));
                crate::log(&format!("arkjoin: {} -> OWNINGID={oid}", s.game));
            }
            s.resolved
        }
    };
    *PENDING_JOIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    IPC_JOIN_PENDING.store(false, Release);
    if !pw.is_empty() {
        let ok = set_local_player_password(e, pc, pw);
        crate::log(&format!("arkjoin: set PasswordToEnter ({} chars, ok={ok})", pw.len()));
    }
    crate::log(&format!("arkjoin: switching to {resolved} (qport {qport})"));
    crate::diag::event("arkjoin_ipc", &format!("open {resolved}"), &format!("\"qport\":{qport}"));
    let _ = console(e, pc, &format!("open {resolved}"));
}

static LAST_CTX_POLL_MS: AtomicU64 = AtomicU64::new(0);
static LAST_CTX_SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

fn poll_diag_context(e: &Engine) {
    if e.exe != Exe::Client {
        return;
    }
    let now = crate::diag::elapsed_ms();
    let prev = LAST_CTX_POLL_MS.load(Relaxed);
    if now.saturating_sub(prev) < 500 || LAST_CTX_POLL_MS.compare_exchange(prev, now, Relaxed, Relaxed).is_err() {
        return;
    }
    if let Ok(mut guard) = LAST_CTX_SHOWN.try_lock() {
        let cur = observe(e, guard.as_ref());
        if guard.as_ref() != Some(&cur) {
            let mode = match cur.mode {
                Some(0) => "menu_or_sp",
                Some(1) => "server",
                Some(2) => "host",
                Some(3) => "joined",
                _ => "boot",
            };
            crate::diag::update_context(&cur.map, mode, cur.loading, cur.pawn);
            *guard = Some(cur);
        }
    }
    if let (Some(f), Some(pc)) = (fields(), any_controller(e)) {
        crate::timeline::set_place(place(f, pc), player_name(f, pc).as_deref());
    }
}

/// Where the local player's body is in the world (its root component's transform).
fn place(f: &Fields, pc: *mut c_void) -> Option<[f32; 3]> {
    let ctw = f.component_to_world?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let root = unsafe { *(pawn.add(f.root_component) as *const *const u8) };
    if root.is_null() {
        return None;
    }
    // FTransform: Rotation, then Translation (each 16 bytes, vectorised).
    Some(unsafe { *(root.add(ctw + 16) as *const [f32; 3]) })
}

fn player_name(f: &Fields, pc: *mut c_void) -> Option<String> {
    let off = f.player_name?;
    let ps = unsafe { *((pc as *const u8).add(f.player_state) as *const *const u8) };
    if ps.is_null() {
        return None;
    }
    Some(read_fstring(unsafe { &*(ps.add(off) as *const FString) }))
}

unsafe extern "system" fn engine_tick(this: *mut c_void, dt: f32, idle: bool) {
    let e = ENGINE.get().expect("hooked only after ENGINE is set");
    LAST_TICK_MS.store(crate::diag::elapsed_ms(), Relaxed);
    crate::diag::on_game_tick(this);
    poll_diag_context(e);
    poll_ipc_join(e);
    if e.exe == Exe::Client {
        crate::browserfix::on_game_tick();
        crate::livemods::tick(controller(e));
    }
    if !AUTOJOIN_DONE.load(Relaxed) {
        if let Ok(mut run) = RUN.try_lock() {
            let mut finish_autojoin = false;
            if let Some(r) = run.as_mut() {
                step(e, r);
                if r.auto_join && r.next >= r.steps.len() {
                    finish_autojoin = true;
                }
            }
            if finish_autojoin {
                *run = None;
                AUTOJOIN_DONE.store(true, Relaxed);
                crate::log("autojoin: finished");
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
    }
    if RECORDING.load(Relaxed) != 0 {
        TICK_US.lock().unwrap().push(t.elapsed().as_micros().min(u32::MAX as u128) as u32);
    }
}

fn start_sampler() -> Option<(Sampler, Vec<&'static str>)> {
    if crate::has_switch("-arknosample") {
        return None;
    }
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
    say(&format!("sampling {}", names.join(" and ")));
    Some((sampler, names))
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

/// Exact CPU clock cycles executed by one thread (QueryThreadCycleTime).
/// Pauses whenever Windows preempts the thread and is unaffected by GPU load or CPU sharing.
fn thread_cycles(id: u32) -> u64 {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryThreadCycleTime(thread_handle: HANDLE, cycle_time: *mut u64) -> i32;
    }
    if id == 0 {
        return 0;
    }
    let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
    if h.is_null() {
        return 0;
    }
    let mut cycles = 0u64;
    unsafe {
        QueryThreadCycleTime(h, &mut cycles);
        CloseHandle(h);
    }
    cycles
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
        thread_cycles: thread_ids().map(thread_cycles),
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
    let now_cycles = thread_ids().map(thread_cycles);
    let n_ticks = ticks.len().max(1) as f64;
    let per_tick_ms: [f64; 2] =
        std::array::from_fn(|i| now_cpu[i].saturating_sub(rec.thread_cpu[i]) as f64 / 1e4 / n_ticks);
    let per_tick_mcycles: [f64; 2] =
        std::array::from_fn(|i| now_cycles[i].saturating_sub(rec.thread_cycles[i]) as f64 / 1e6 / n_ticks);
    let mut text = format!(
        "== {} ({exe})\n{} engine ticks over {secs:.0} s: {:.1} ticks per second\n\
         work per tick: mean {mean:.2} ms, median {:.2} ms, 95th {:.2} ms, 99th {:.2} ms, max {:.1} ms\n\
         thread cycles/tick (GPU & preemption immune): game {:.2} Mcyc, render {:.2} Mcyc\n\
         process: {cores:.2} CPU cores on average, working set {ws:.0} MB, private {private:.0} MB\n",
        rec.name,
        ticks.len(),
        ticks.len() as f64 / secs.max(1e-3),
        pct(0.5),
        pct(0.95),
        pct(0.99),
        pct(1.0),
        per_tick_mcycles[0],
        per_tick_mcycles[1],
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
        ("gt_mcycles", format!("{:.2}", per_tick_mcycles[0])),
        ("rt_mcycles", format!("{:.2}", per_tick_mcycles[1])),
        ("cpu_fps", format!("{:.0}", 1000.0 / per_tick_ms[0].max(per_tick_ms[1]).max(1e-3))),
        ("headless", crate::headless::requested().to_string()),
        // `false` on a client that joined a server: it ran none of the server's game.
        ("hosting", (e.exe == Exe::Server || hosting()).to_string()),
        // Seconds from launch to the main menu, into the game world, and into a body.
        ("to_menu_s", r.reached[0].map_or("-".into(), |t| format!("{t:.1}"))),
        ("to_world_s", r.reached[1].map_or("-".into(), |t| format!("{t:.1}"))),
        ("to_body_s", r.reached[2].map_or("-".into(), |t| format!("{t:.1}"))),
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
    let chunks = crate::chunkmerge::stats_summary();
    let vis = crate::visfix::stats_summary();
    if !fixes.is_empty() || !chunks.is_empty() || !vis.is_empty() {
        text += "\nour game-thread replacements during the recording:\n";
        text += &fixes;
        text += &chunks;
        if !vis.is_empty() {
            text += &vis;
            text += "\n";
        }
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
    say(&format!("recorded {}", rec.name));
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
/// The open Join ARK list (null while it isn't open); None without its symbols.
fn list_sessions_ui(e: &Engine) -> Option<*mut c_void> {
    let (get_vc, get_ui, cls_fn) = (e.get_viewport_client?, e.get_ui_scene?, e.ui_list_sessions_class?);
    unsafe {
        let world = *(e.world as *const *mut c_void);
        let vc = if world.is_null() { std::ptr::null_mut() } else { get_vc(world) };
        let cls = cls_fn();
        if vc.is_null() || cls.is_null() {
            return Some(std::ptr::null_mut());
        }
        let mut u = get_ui(vc, cls, std::ptr::null_mut());
        if u.is_null() {
            if let Some(apc) = any_controller(e) {
                u = get_ui(vc, cls, apc);
            }
        }
        Some(u)
    }
}

fn any_controller(e: &Engine) -> Option<*mut c_void> {
    let world = unsafe { *(e.world as *const *mut c_void) };
    if world.is_null() {
        return None;
    }
    let pc = unsafe { (e.get_pc)(world, 0) };
    (!pc.is_null()).then_some(pc)
}

fn close_lingering_spawn_ui(e: &Engine, pc: *mut c_void) {
    // Calling ServerRequestRespawnAtPoint directly bypasses UUI_Spawn's button handler,
    // leaving UUI_Spawn and its 3D PreviewCharacter USceneCaptureComponent2D open in the
    // background (~5.9% GT + ~26% active RT). Close it cleanly once the player has a body.
    if let (Some(get_vc), Some(get_ui), Some(cls_fn), Some(rem)) =
        (e.get_viewport_client, e.get_ui_scene, e.ui_spawn_class, e.ui_spawn_remove)
    {
        unsafe {
            let world = *(e.world as *const *mut c_void);
            let vc = get_vc(world);
            let cls = cls_fn();
            if !vc.is_null() && !cls.is_null() {
                let mut ui = get_ui(vc, cls, std::ptr::null_mut());
                if ui.is_null() && !pc.is_null() {
                    ui = get_ui(vc, cls, pc);
                }
                if !ui.is_null() {
                    rem(ui);
                    say("closed lingering UUI_Spawn");
                }
            }
        }
    }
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

/// Whether this client hosts the game (`<map>?listen`) rather than joining a server.
fn hosting() -> bool {
    crate::command_line().to_ascii_lowercase().contains("?listen")
}

/// A fresh save has no player data, and without it `PlayerCanRestart` refuses every
/// spawn: confirm character creation first, as the creation screen does. A client that
/// joined a server never sees the server's player data, so it confirms once per
/// connection (`done`). Returns whether it confirmed.
fn create_player_if_missing(e: &Engine, pc: *mut c_void, done: bool) -> bool {
    let (Some(f), Some(create), Some(malloc)) = (fields(), e.create_player, e.malloc) else { return false };
    let ps = unsafe { *((pc as *const u8).add(f.player_state) as *const *mut u8) };
    if ps.is_null() || !has_function(e, ps as *const c_void, e.create_player_name) || !unsafe { *(ps.add(f.my_player_data) as *const *const c_void) }.is_null() || (done && !hosting()) {
        return false;
    }
    static NAME_AT: OnceLock<Option<usize>> = OnceLock::new();
    let Some(at) = *NAME_AT.get_or_init(|| {
        if crate::exe() != Some(crate::Exe::Server) {
            return Some(crate::game::field::FPrimalPlayerCharacterConfigStructReplicated_PlayerCharacterName);
        }
        crate::symbols::field_offsets(&crate::pdb_path()?, &[("FPrimalPlayerCharacterConfigStructReplicated", "PlayerCharacterName")]).ok()?.first().copied()
    }) else {
        say("PlayerCharacterName not in the PDB");
        return false;
    };
    let name: Vec<u16> = "Bench\0".encode_utf16().collect();
    let data = unsafe { malloc(name.len() * 2, 0) } as *mut u16;
    if data.is_null() {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), data, name.len()) };
    let mut cfg = CharacterConfig { bytes: [0; 512] };
    // FString: data, num, max.
    cfg.bytes[at..at + 8].copy_from_slice(&(data as usize).to_le_bytes());
    cfg.bytes[at + 8..at + 12].copy_from_slice(&(name.len() as i32).to_le_bytes());
    cfg.bytes[at + 12..at + 16].copy_from_slice(&(name.len() as i32).to_le_bytes());
    say("no player data; confirming character creation as \"Bench\"");
    unsafe { create(ps as *mut c_void, &mut cfg) };
    true
}

/// Whether `obj`'s class has the RPC whose FName global is at `name`, so its stub
/// won't hand `ProcessEvent` a null function.
fn has_function(e: &Engine, obj: *const c_void, name: Option<usize>) -> bool {
    let (Some(find), Some(name)) = (e.find_function, name) else { return false };
    !unsafe { find(obj, *(name as *const u64)) }.is_null()
}

/// Seconds since the process started (its creation time, so DLL load and engine start
/// count too).
/// A bench line: to `ark-render.log`, and as a `bench` event to the diag stream the
/// runner (tools/bench/run.ts) follows live.
fn say(msg: &str) {
    crate::log(&format!("bench: {msg}"));
    crate::diag::event("bench", msg, "");
}

/// When the engine last ticked (ms on the diag clock), for the watch thread.
static LAST_TICK_MS: AtomicU64 = AtomicU64::new(0);
/// The main thread, sampled by `watch` until the engine's first tick.
static STARTUP_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Every 5 s, from its own thread: an `alive` event while the game ticks, or a `busy`
/// event saying where the game thread is and how much the process has read from disk
/// while it doesn't (a load, a join handshake). The runner's only liveness signal: no
/// event at all for long means the game or this DLL is hung.
fn watch() {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS};
    let mut last_alive = 0u64;
    // Before the first tick: the main thread's own samples since the last report.
    let mut startup: Option<(Sampler, Vec<Counts>)> = None;
    loop {
        std::thread::sleep(Duration::from_secs(5));
        if crate::host::is_deactivated() {
            return;
        }
        let now = crate::diag::elapsed_ms();
        let started = LAST_TICK_MS.load(Relaxed) != 0;
        let quiet_ms = now.saturating_sub(LAST_TICK_MS.load(Relaxed));
        let mut io: IO_COUNTERS = unsafe { core::mem::zeroed() };
        unsafe { GetProcessIoCounters(GetCurrentProcess(), &mut io) };
        let read_mb = io.ReadTransferCount / 1_048_576;
        let mut mem: PROCESS_MEMORY_COUNTERS = unsafe { core::mem::zeroed() };
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut mem, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) };
        let mem_mb = mem.PagefileUsage / 1_048_576;
        if !started {
            // The main thread, and the render thread once the engine has started it.
            let render = crate::symbols()
                .and_then(|s| s.rva("?GRenderThreadId@@3IA"))
                .map(|r| unsafe { *((crate::exe_base() + r as usize) as *const u32) })
                .unwrap_or(0);
            let ids: Vec<u32> = [STARTUP_THREAD.load(Relaxed), render].into_iter().filter(|&id| id != 0).collect();
            if !crate::has_switch("-arknosample") && startup.as_ref().is_none_or(|(_, then)| then.len() != ids.len()) {
                let base = crate::exe_base() as u64;
                let size = unsafe { *((base as usize + *((base as usize + 0x3c) as *const u32) as usize + 24 + 56) as *const u32) } as u64;
                startup = Sampler::start(&ids, base, base + size, 10).map(|s| (s, vec![Counts::default(); ids.len()]));
            }
            let place = startup.as_mut().map(|(s, then)| {
                let now = s.counts();
                let shown: Vec<String> = now
                    .iter()
                    .zip(then.iter())
                    .map(|(n, t)| stuck_in(&n.since(t)))
                    .enumerate()
                    .filter(|(_, x)| !x.is_empty())
                    .map(|(i, x)| if i == 0 { x } else { format!("; render thread{}", x) })
                    .collect();
                *then = now;
                shown.concat()
            });
            crate::diag::event(
                "busy",
                &format!("starting up for {:.0} s, {mem_mb} MB committed{}", now as f64 / 1000.0, place.unwrap_or_default()),
                &format!("\"busy_s\":{},\"read_mb\":{read_mb},\"mem_mb\":{mem_mb}", now / 1000),
            );
            continue;
        }
        startup = None;
        if quiet_ms >= 5000 {
            let place = RUN.try_lock().ok().and_then(|g| {
                let r = g.as_ref()?;
                let (s, _) = r.sampler.as_ref()?;
                let (_, then) = r.baseline.as_ref()?;
                s.counts().first().map(|c| stuck_in(&c.since(then)))
            });
            crate::diag::event(
                "busy",
                &format!("game thread busy for {:.0} s{}", quiet_ms as f64 / 1000.0, place.unwrap_or_default()),
                &format!("\"busy_s\":{},\"read_mb\":{read_mb},\"mem_mb\":{mem_mb}", quiet_ms / 1000),
            );
        } else if now - last_alive >= 10_000 {
            last_alive = now;
            let shows = RUN.try_lock().ok().and_then(|g| g.as_ref().and_then(|r| r.shown.as_ref().map(|s| s.to_string()))).unwrap_or_default();
            crate::diag::event("alive", &shows, &format!("\"read_mb\":{read_mb}"));
        }
    }
}

fn since_launch() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut a, mut b, mut c, mut now) = (z, z, z, z, z);
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut a, &mut b, &mut c);
        GetSystemTimeAsFileTime(&mut now);
    }
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    v(now).saturating_sub(v(created)) as f64 / 1e7
}

/// What the game shows now. The map name is only read when the world changes.
fn observe(e: &Engine, before: Option<&Shown>) -> Shown {
    let world = unsafe { *(e.world as *const *mut c_void) } as usize;
    let pc = if e.exe == Exe::Client { any_controller(e) } else { None };
    let map = match (before, e.map_name) {
        (Some(b), _) if b.world == world && b.pc == pc.map_or(0, |p| p as usize) => b.map.clone(),
        (_, Some(f)) if world != 0 => {
            let mut ret = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
            unsafe { f(world as *mut c_void, &mut ret) };
            let name = read_fstring(&ret);
            if !ret.data.is_null() {
                unsafe { (e.free)(ret.data as *mut c_void) };
            }
            name
        }
        _ => String::new(),
    };
    Shown {
        world,
        pc: pc.map_or(0, |p| p as usize),
        map,
        mode: pc.and_then(|pc| e.net_mode.map(|f| unsafe { f(pc) })),
        loading: unsafe { *(e.async_loading as *const bool) },
        controller: pc.is_some(),
        pawn: pc.is_some_and(pawn),
    }
}

/// Clears any in-progress sub-step state and releases held combat inputs so the shared
/// warm client returns cleanly to `Step::Serve` after a failure or cancel.
fn reset_active_serve_step(e: &Engine, r: &mut Run) {
    if let (Exe::Client, Some(pc), Some(stop)) = (e.exe, controller(e), e.stop_fire) {
        unsafe { stop(pc) };
    }
    r.recording = None;
    r.pending = None;
    r.attack = None;
    r.shoot_reload = None;
    r.fight = None;
    r.join_sent = None;
    r.join_retry_after = None;
    r.waiting_logged = false;
}

/// Aborts the active `warm-exec` request, writes its failure/cancel result, drops remaining
/// spliced request steps, and parks the shared warm client back on `Step::Serve` without exiting.
fn return_to_serve(e: &Engine, r: &mut Run, why: &str) -> bool {
    let Some(serve_idx) = r.steps.iter().position(|s| matches!(s, Step::Serve)) else {
        return false;
    };
    let Some((id, started, ticks0)) = r.serve_req.take() else {
        return false;
    };
    write_serve_result(e, r, &id, false, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), Some(why));
    reset_active_serve_step(e, r);
    if r.next < serve_idx {
        r.steps.drain(r.next..serve_idx);
    } else {
        r.next = serve_idx;
    }
    r.since = Instant::now();
    r.progress = (Instant::now(), r.ticks);
    write_serve_status(e, r);
    r.serve_status_at = Some(Instant::now());
    true
}

/// Ends the run: the reason goes to the log and the results (run.ts prints it and
/// fails), and the game closes — except in warm `serve` mode, where only the active
/// request fails so the shared warm client stays alive for the next request.
fn fail(e: &Engine, r: &mut Run, why: &str) {
    use std::io::Write;
    let safe = redact_secrets(why);
    crate::log(&format!("bench: FAILED: {safe}"));
    crate::diag::event("failed", &safe, "");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let _ = writeln!(f, "failed {safe}");
    }
    if return_to_serve(e, r, &safe) {
        return;
    }
    if let Some((id, started, ticks0)) = r.serve_req.take() {
        write_serve_result(e, r, &id, false, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), Some(&safe));
    }
    r.next = r.steps.len();
    // Leave a joined server first, as `quit` does, or the next run's join is refused
    // until the server times this one out.
    if let (Exe::Client, Some(pc)) = (e.exe, controller(e)) {
        let _ = console(e, pc, "disconnect");
    }
    unsafe { (e.exit)(false) };
}

/// Logs a freeze of the game thread (no engine tick for 2 s or more: a blocking load,
/// a join handshake, a hitch) with where it spent that time. Outside recordings only,
/// where copying the samples once a second costs nothing that is measured.
fn frozen_check(r: &mut Run) {
    let now = Instant::now();
    let gap = r.tick_at.map(|t| now - t);
    r.tick_at = Some(now);
    let Some((s, _)) = &r.sampler else { return };
    if let Some(gap) = gap.filter(|g| g.as_secs_f64() >= 2.0) {
        let t = since_launch();
        let place = match (&r.baseline, &r.recording) {
            (Some((_, then)), None) => s.counts().first().map(|c| stuck_in(&c.since(then))).unwrap_or_default(),
            _ => String::new(),
        };
        say(&format!("the game froze for {:.1} s (until {t:.1} s after launch){place}", gap.as_secs_f64()));
    }
    if r.recording.is_none() && r.baseline.as_ref().is_none_or(|(at, _)| at.elapsed().as_secs() >= 1) {
        r.baseline = s.counts().into_iter().next().map(|c| (now, c));
    } else if r.recording.is_some() {
        r.baseline = None;
    }
}

/// Where a stretch of game-thread samples went: the path the time took from the root
/// while one callee held most of it, then the functions that held the most samples
/// themselves.
fn stuck_in(c: &Counts) -> String {
    if c.samples == 0 {
        return String::new();
    }
    let called: std::collections::HashSet<u32> = c.calls.keys().map(|k| k.1).collect();
    let Some((mut f, _)) = c.inclusive.iter().filter(|(f, _)| !called.contains(f)).max_by_key(|(_, n)| **n).map(|(f, n)| (*f, *n)) else {
        return String::new();
    };
    let mut path = vec![f];
    while let Some((&(_, next), &n)) = c.calls.iter().filter(|((a, b), _)| *a == f && !path.contains(b)).max_by_key(|(_, n)| **n) {
        if n * 2 < c.samples {
            break;
        }
        path.push(next);
        f = next;
    }
    let shown: Vec<String> = path.iter().rev().take(4).rev().map(|f| function_name(*f)).collect();
    let mut own: Vec<(u32, u64)> = c.exclusive.iter().map(|(k, v)| (*k, *v)).collect();
    own.sort_by(|a, b| b.1.cmp(&a.1));
    let own: Vec<String> = own.iter().take(3).map(|(f, n)| format!("{} {:.0}%", function_name(*f), *n as f64 * 100.0 / c.samples as f64)).collect();
    format!(", in {}; busiest: {}", shown.join(" > "), own.join(", "))
}

/// A step that only passes time; it can't stall.
/// `WaitEvent` is intentionally NOT here: if the game sits idle without the event ever
/// arriving, the stall guard fails the run instead of holding the test slot forever.
fn timed(s: &Step) -> bool {
    matches!(s, Step::Wait(_) | Step::Begin(_) | Step::End | Step::Serve | Step::Quit)
}

fn write_serve_status(e: &Engine, r: &Run) {
    let shown = r.shown.as_ref();
    let map = shown.map_or("", |s| s.map.as_str()).replace('\\', "\\\\").replace('"', "'");
    let mode = shown.and_then(|s| s.mode).unwrap_or(-1);
    let connected = mode == NM_CLIENT;
    let in_body = shown.is_some_and(|s| s.pawn);
    let loading = shown.is_some_and(|s| s.loading);
    let pos = fields()
        .and_then(|f| controller(e).and_then(|pc| place(f, pc)))
        .map(|[x, y, z]| format!("[{x:.1},{y:.1},{z:.1}]"))
        .unwrap_or_else(|| "null".into());
    let unix_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let busy_fields = if let Some((ref id, started, _)) = r.serve_req {
        let clean_id = id.replace('\\', "\\\\").replace('"', "'");
        let serve_idx = r.steps[r.next..].iter().position(|s| matches!(s, Step::Serve)).map_or(r.steps.len(), |i| r.next + i);
        let steps_left = serve_idx.saturating_sub(r.next);
        let step_label = r.steps.get(r.next).map_or("done", Step::short_label);
        let cur_elapsed = r.fight.as_ref().map_or_else(|| r.since.elapsed().as_secs_f64(), |f| f.started.elapsed().as_secs_f64());
        let rem_s = bench_script::remaining_est_secs(&r.steps, r.next, cur_elapsed);
        let elapsed_s = started.elapsed().as_secs_f64();
        format!(
            ",\"busy\":true,\"req_id\":\"{clean_id}\",\"step_label\":\"{step_label}\",\"steps_left\":{steps_left},\"elapsed_s\":{elapsed_s:.1},\"est_remaining_s\":{rem_s:.1}"
        )
    } else {
        ",\"busy\":false".to_string()
    };
    let body = format!(
        "{{\"serving\":true,\"pid\":{},\"payload_version\":{},\"payload_tag\":\"{}\",\"map\":\"{map}\",\"mode\":{mode},\"connected\":{connected},\"in_body\":{in_body},\"loading\":{loading},\"ticks\":{},\"ts_ms\":{},\"unix_s\":{unix_s},\"pos\":{pos}{busy_fields}}}\n",
        unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() },
        crate::host::payload_version(),
        crate::PAYLOAD_TAG,
        r.ticks,
        crate::diag::elapsed_ms(),
    );
    let dir = crate::exe_dir();
    let tmp = dir.join("ark-bench-status.json.tmp");
    if std::fs::write(&tmp, &body).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("ark-bench-status.json"));
    }
}

fn write_serve_result(e: &Engine, r: &Run, id: &str, ok: bool, ms: u64, ticks_delta: u64, err: Option<&str>) {
    let shown = r.shown.as_ref();
    let map = shown.map_or("", |s| s.map.as_str()).replace('\\', "\\\\").replace('"', "'");
    let mode = shown.and_then(|s| s.mode).unwrap_or(-1);
    let connected = mode == NM_CLIENT;
    let in_body = shown.is_some_and(|s| s.pawn);
    let clean_id = id.replace('\\', "\\\\").replace('"', "'");
    let err_field = match err {
        Some(m) => format!(",\"error\":\"{}\"", m.replace('\\', "\\\\").replace('"', "'").replace(['\r', '\n'], " ")),
        None => String::new(),
    };
    let body = format!(
        "{{\"id\":\"{clean_id}\",\"ok\":{ok},\"payload_version\":{},\"payload_tag\":\"{}\",\"ms\":{ms},\"ticks_delta\":{ticks_delta},\"ticks\":{},\"map\":\"{map}\",\"connected\":{connected},\"in_body\":{in_body},\"ts_ms\":{}{err_field}}}\n",
        crate::host::payload_version(),
        crate::PAYLOAD_TAG,
        r.ticks,
        crate::diag::elapsed_ms(),
    );
    let dir = crate::exe_dir();
    let tmp = dir.join("ark-bench-res.json.tmp");
    if std::fs::write(&tmp, &body).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("ark-bench-res.json"));
    }
    let _ = e;
}

/// Runs every step that is due this tick; stops at the first that has to wait.
fn step(e: &Engine, r: &mut Run) {
    if !r.auto_join && r.sampler.is_none() {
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
    if r.auto_join {
        r.tick_at = Some(Instant::now());
    } else {
        frozen_check(r);
    }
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
        if let Some(why) = crate::diag::take_last_failure() {
            // A join may fail before Steam has handed the client its login ticket
            // (fetched in the background at startup); `join` tries again after each
            // reported failure, three times in all.
            if matches!(r.steps[r.next], Step::Join(_)) && r.join_failures < 2 {
                r.join_failures += 1;
                r.join_sent = None;
                r.join_retry_after = Some(Instant::now() + Duration::from_secs(4));
                say(&format!("join attempt {} failed; retrying in 4 s", r.join_failures));
            } else if r.auto_join {
                crate::log(&format!("autojoin: stopped after server reported {why}; staying in menu"));
                r.next = r.steps.len();
                return;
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
                        let ready_to_open = backoff_ready && r.join_sent.is_none_or(|t| t.elapsed().as_secs() >= 30 && mode == Some(0) && !loading);
                        let (clean_addr, pw) = split_join_password(address);
                        let qport = match IPC_QPORT.load(Relaxed) {
                            0 => switch_value("-arkqport=").and_then(|s| s.parse::<u16>().ok()).unwrap_or(27015),
                            q => q,
                        };
                        crate::browserfix::stop_search_for_join();
                        // The server's mods first: an `open` without them only fails.
                        let (resolved, mods_ready, owner) = match crate::modsync::lookup(&clean_addr, qport) {
                            crate::modsync::Lookup::Pending => (clean_addr.clone(), false, None),
                            crate::modsync::Lookup::Unreachable => {
                                if clean_addr.ends_with(":0") || clean_addr.contains(":0?") {
                                    crate::log(&format!("steamjoin: {clean_addr} (qport {qport}) unreachable via A2S; stopping autojoin"));
                                    if r.auto_join {
                                        r.next = r.steps.len();
                                    } else {
                                        fail(e, r, &format!("A2S lookup failed for {clean_addr} (qport {qport})"));
                                    }
                                    return;
                                }
                                // No Steam ID, no login ticket: the server refuses the join
                                // ("Invalid authentication token"). Ask again next tick.
                                (clean_addr.clone(), false, None)
                            }
                            crate::modsync::Lookup::Ready(s) => {
                                let payload_ok = ensure_payload_for_join(&s);
                                let ok = payload_ok && crate::modsync::ready(&s);
                                (s.resolved.clone(), ok, s.owning_id.map(|o| (o, s.game)))
                            }
                        };
                        if ready_to_open && mods_ready {
                            if let Some((oid, game)) = owner {
                                *STEAM_JOIN_TARGET.lock().unwrap() = Some((oid, u32::from_be_bytes(game.ip().octets()), game.port()));
                                crate::log(&format!("autojoin: {game} -> OWNINGID={oid}"));
                            }
                            if let Some(ref p) = pw {
                                let ok = set_local_player_password(e, menu, p);
                                crate::log(&format!("autojoin: set ULocalPlayer::PasswordToEnter ({} chars, ok={ok})", p.len()));
                                crate::diag::event("autojoin_password", "set PasswordToEnter on ULocalPlayer", &format!("\"ok\":{ok},\"len\":{}", p.len()));
                            }
                            let shown = resolved.split('?').next().unwrap_or("");
                            say(&format!("joining {shown} (net mode {mode:?})"));
                            crate::diag::event("join", &format!("open {shown}"), "");
                            let out = console(e, menu, &format!("open {resolved}"));
                            say(&format!("open -> {}", if out.is_empty() { "(no output)" } else { &out }));
                            r.join_sent = Some(Instant::now());
                            r.join_retry_after = None;
                            r.player_created = false;
                        }
                        false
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
                        write_serve_result(e, r, &id, true, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), None);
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
                                write_serve_result(e, r, &id, true, 0, 0, None);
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
                                        write_serve_result(e, r, &id, false, 0, 0, Some(&err));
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
                        write_serve_result(e, r, &id, true, started.elapsed().as_millis() as u64, r.ticks.saturating_sub(ticks0), None);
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
    }
}

#[cfg(test)]
mod tests {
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
        let cmd = r#""C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\Binaries\Win64\ShooterGame.exe" +connect 77.216.152.253:27015 +password 2y8sarc9"#;
        assert_eq!(super::parse_plus_switch(cmd, "+connect").as_deref(), Some("77.216.152.253:27015"));
        assert_eq!(super::parse_plus_switch(cmd, "+password").as_deref(), Some("2y8sarc9"));
        assert_eq!(super::parse_host_qport("77.216.152.253:27015"), Some(("77.216.152.253".into(), 27015)));
        assert_eq!(super::parse_host_qport("play.ark.noisemakerjon.com"), Some(("play.ark.noisemakerjon.com".into(), 27015)));
        let quoted = r#"ShooterGame.exe +connect "77.216.152.253:27018" +password "my pass""#;
        assert_eq!(super::parse_plus_switch(quoted, "+connect").as_deref(), Some("77.216.152.253:27018"));
        assert_eq!(super::parse_plus_switch(quoted, "+password").as_deref(), Some("my pass"));
    }
}
