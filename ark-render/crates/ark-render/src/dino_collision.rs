//! Client-side dino appendage collision agreement with `crates/livemods/src/dino_collision.rs`
//! (tails, wings, feathers, flukes and tentacles stop snagging players; capsules and core bodies of
//! wild and tamed dinos block like stock), plus
//! `UCharacterMovementComponent::ClientAdjustPosition_Implementation` rubberband telemetry.
//!
//! DEAD-END (Stage 76, Jon Dec 14 2026): tamed dinos' whole `Mesh` + `CapsuleComponent` ignoring
//! `PlayerPawn` let players walk through every tame. Removed on both sides; the first scan after a
//! payload swap puts any tame it left behind back to its class default.
//!
//! Runs ONLY in standalone single-player (`ENetMode::NM_Standalone == 0`) or while connected to an
//! `arkmods`-speaking server (`speaks == true`), so client and server PhysX collision filters always
//! agree 100% and third-party servers are never mismatched.
use crate::game::field::{
    AActor_TargetingTeam, ACharacter_CapsuleComponent, ACharacter_Mesh, UClass_ClassDefaultObject,
    UObjectBase_Class, UObjectBase_ObjectFlags,
};
use crate::ue::{FString, TArray, actor_location, read, read_fstring, sym};
use core::ffi::c_void;
use game_toolkit::ptr::GamePtr;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering::Acquire};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// `ECC_GameTraceChannel7` (`PlayerPawn` in `DefaultEngine.ini`).
pub const ECC_PLAYER_PAWN: u8 = 11;
/// `ECollisionResponse::ECR_Ignore`.
pub const ECR_IGNORE: u8 = 0;
/// `ECollisionResponse::ECR_Block`.
pub const ECR_BLOCK: u8 = 2;
/// Wild creatures belong to teams `< 50_000`; players and tribes start at `50_000`.
pub const WILD_TEAM_MAX: i32 = 50_000;

/// Verified `ShooterGame.pdb` / `ShooterGame.exe` offsets.
const OFF_ENGINE_GAME_SINGLETON: usize = 0x01d0;
const OFF_PRIMAL_GLOBALS_GAME_DATA: usize = 0x0028;
const OFF_PRIMAL_GLOBALS_GAME_DATA_OVERRIDE: usize = 0x0030;
const OFF_PGD_SKEL_CUSTOM_IGNORES: usize = 0x1f10;
const OFF_PRIM_BODY_INSTANCE: usize = 0x0380;
const OFF_BODY_COLLISION_RESPONSES: usize = 0x0068;
const OFF_BODY_SETUP_WEAK: usize = 0x0140;
const OFF_SKEL_MESH_BODIES: usize = 0x0a98;
const OFF_BODY_SETUP_BONE_NAME: usize = 0x0070;
const OFF_BODY_SETUP_FLAGS: usize = 0x01f8;
const BIT_USES_SKEL_CUSTOM_IGNORE: u32 = 1 << 3;
const OFF_PRIMAL_CHAR_IS_DEAD: usize = 0x08b8;
const BIT_PRIMAL_CHAR_IS_DEAD: u8 = 1 << 5;
const OFF_MOVE_CHARACTER_OWNER: usize = 0x0148;
/// `UPrimitiveComponent::OnComponentCollisionSettingsChanged` Win64 vtable byte offset (`0x02c295d0`).
const VOFF_ON_COMP_COLLISION_SETTINGS_CHANGED: usize = 0x0740;
const INVALID_OBJ_FLAGS: u32 = 0x1c110;

pub const SYM_CLIENT_ADJUST_POS: &str =
    "?ClientAdjustPosition_Implementation@UCharacterMovementComponent@@UEAAXMVFVector@@0PEAVUPrimitiveComponent@@VFName@@_N3E@Z";
pub const CLIENT_ADJUST_POS_PROLOGUE: [u8; 18] = [
    0x40, 0x55, 0x53, 0x57, 0x41, 0x55, 0x48, 0x8d, 0x6c, 0x24, 0xe9, 0x48, 0x81, 0xec, 0xf8, 0x00,
    0x00, 0x00,
];

const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
const SYM_REALLOC: &str = "?Realloc@FMemory@@SAPEAXPEAX_KI@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_GET_NET_MODE: &str = "?GetNetMode@UWorld@@QEBA?AW4ENetMode@@XZ";
const SYM_GET_ALL_ACTORS: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
const SYM_DINO_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_RAFT_CLASS: &str = "?StaticClass@APrimalRaft@@SAPEAVUClass@@XZ";
const SYM_VEHICLE_CLASS: &str = "?StaticClass@APrimalWheeledVehicleCharacter@@SAPEAVUClass@@XZ";
const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
const SYM_WEAK_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
const SYM_NAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_SET_RESP: &str =
    "?SetCollisionResponseToChannel@UPrimitiveComponent@@QEAAXW4ECollisionChannel@@W4ECollisionResponse@@@Z";
const SYM_MOVE_FORWARD: &str = "?MoveForward@APrimalCharacter@@UEAAXM@Z";
const SYM_ADD_MOVEMENT_INPUT: &str = "?AddMovementInput@APawn@@UEAAXVFVector@@M_N@Z";
const SYM_SET_RUNNING: &str = "?SetRunning@APrimalCharacter@@UEAAX_N@Z";

const SCAN_INTERVAL: Duration = Duration::from_millis(100);

/// Exact parity with `crates/livemods/src/dino_collision.rs::is_non_blocking_appendage_bone`.
pub fn is_non_blocking_appendage_bone(bone_name: &str) -> bool {
    let trimmed = bone_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("tail") && !lower.contains("detail") {
        return true;
    }
    lower.contains("wing")
        || lower.contains("feather")
        || lower.contains("fluke")
        || lower.contains("tentacle")
}

/// Exact parity with `crates/livemods/src/dino_collision.rs::needs_custom_ignore_channel`.
pub fn needs_custom_ignore_channel(channels: &[u8]) -> bool {
    !channels.contains(&ECC_PLAYER_PAWN)
}

/// Exact parity with `crates/livemods/src/dino_collision.rs::was_tamed_passthrough_target`.
pub fn was_tamed_passthrough_target(targeting_team: i32, is_vehicle_or_raft: bool, is_dead: bool) -> bool {
    targeting_team >= WILD_TEAM_MAX && !is_vehicle_or_raft && !is_dead
}

/// Exact parity with `crates/livemods/src/dino_collision.rs::restored_player_response`.
#[inline]
pub fn restored_player_response(live: u8, class_default: u8) -> Option<u8> {
    (live == ECR_IGNORE && class_default != ECR_IGNORE && class_default <= ECR_BLOCK).then_some(class_default)
}

/// Client applies collision smoothing only when the server agrees (`speaks`) or in single-player
/// (`net_mode == 0`, `NM_Standalone`), and never when `-noarkdinocol` is passed.
pub fn should_apply_on_client(speaks: bool, net_mode: i32, disabled_by_switch: bool) -> bool {
    !disabled_by_switch && (speaks || net_mode == 0)
}

/// Computes Euclidean 3D correction distance (cm) between pre- and post-`ClientAdjustPosition` pawn positions.
pub fn adjust_displacement_cm(before: Option<[f32; 3]>, after: Option<[f32; 3]>) -> f32 {
    let (Some(a), Some(b)) = (before, after) else { return 0.0 };
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    let d2 = dx * dx + dy * dy + dz * dz;
    if d2.is_finite() { d2.sqrt() } else { 0.0 }
}

type ReallocFn = unsafe extern "system" fn(*mut c_void, usize, u32) -> *mut c_void;
type FreeFn = unsafe extern "system" fn(*mut c_void);
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type GetNetModeFn = unsafe extern "system" fn(*const c_void) -> i32;
type GetAllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type IsAFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
type WeakGetFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type NameToStringFn = unsafe extern "system" fn(*const c_void, *mut FString);
type SetRespFn = unsafe extern "system" fn(*mut c_void, u32, u32);
type MoveForwardFn = unsafe extern "system" fn(*mut c_void, f32);
type AddMovementInputFn = unsafe extern "system" fn(*mut c_void, *const [f32; 3], f32, u8);
type SetRunningFn = unsafe extern "system" fn(*mut c_void, bool);
type SetControlRotFn = unsafe extern "system" fn(*mut c_void, *const [f32; 3]);
type ClientAdjustPosFn = unsafe extern "system" fn(
    *mut c_void,
    f32,
    *const [f32; 3],
    *const [f32; 3],
    *mut c_void,
    u64,
    u8,
    u8,
    u8,
);

struct Fns {
    gengine: usize,
    realloc: ReallocFn,
    free: FreeFn,
    get_world: GetWorldFn,
    get_net_mode: GetNetModeFn,
    get_all_actors: GetAllActorsFn,
    dino_class: StaticClassFn,
    raft_class: Option<StaticClassFn>,
    vehicle_class: Option<StaticClassFn>,
    is_a: IsAFn,
    weak_get: WeakGetFn,
    name_to_string: NameToStringFn,
    set_resp: SetRespFn,
    move_forward: Option<MoveForwardFn>,
    add_movement_input: Option<AddMovementInputFn>,
    set_running: Option<SetRunningFn>,
}

#[derive(Default)]
struct AdjustTelemetry {
    count: u64,
    big_count: u64,
    total_disp_cm: f64,
    max_disp_cm: f32,
    last_log_count: u64,
    last_log_at: Option<Instant>,
}

#[derive(Default)]
struct WalkTest {
    ready_since: Option<Instant>,
    started_at: Option<Instant>,
    finished: bool,
    centroid: [f32; 3],
    target_sign: f32,
    leg_started_at: Option<Instant>,
    prev_loc: Option<[f32; 3]>,
    prev_side: f32,
    crossings: u64,
    walked_cm: f64,
    backward_snaps: u64,
    start_adjust_count: u64,
    start_big_count: u64,
    start_disp_cm: f64,
    /// Near tamed dinos at START and the closest the player's centre came to each one's centre (cm):
    /// a body that blocks keeps this near its capsule radius, a pass-through lets it reach ~0.
    tamed: Vec<(usize, f32)>,
}

#[derive(Default)]
struct State {
    last_scan: Option<Instant>,
    restore_done: bool,
    patched_pgd: usize,
    checked_setups: HashSet<usize>,
    refreshed_meshes: HashSet<usize>,
    total_setups_flagged: usize,
    total_meshes_refreshed: usize,
    walk: WalkTest,
}

static FNS: OnceLock<Fns> = OnceLock::new();
static ORIG_ADJUST: AtomicUsize = AtomicUsize::new(0);
static TELEMETRY: Mutex<AdjustTelemetry> = Mutex::new(AdjustTelemetry {
    count: 0,
    big_count: 0,
    total_disp_cm: 0.0,
    max_disp_cm: 0.0,
    last_log_count: 0,
    last_log_at: None,
});
static STATE: Mutex<Option<State>> = Mutex::new(None);

pub fn install() {
    let need = [
        SYM_GENGINE,
        SYM_REALLOC,
        SYM_FREE,
        SYM_GET_WORLD,
        SYM_GET_NET_MODE,
        SYM_GET_ALL_ACTORS,
        SYM_DINO_CLASS,
        SYM_IS_A,
        SYM_WEAK_GET,
        SYM_NAME_TO_STRING,
        SYM_SET_RESP,
    ];
    let got: Vec<Option<usize>> = need.iter().map(|s| sym(s)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("dino_collision: missing symbol {}", need[i]));
        return;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let _ = FNS.set(unsafe {
        Fns {
            gengine: a[0],
            realloc: std::mem::transmute::<usize, ReallocFn>(a[1]),
            free: std::mem::transmute::<usize, FreeFn>(a[2]),
            get_world: std::mem::transmute::<usize, GetWorldFn>(a[3]),
            get_net_mode: std::mem::transmute::<usize, GetNetModeFn>(a[4]),
            get_all_actors: std::mem::transmute::<usize, GetAllActorsFn>(a[5]),
            dino_class: std::mem::transmute::<usize, StaticClassFn>(a[6]),
            raft_class: sym(SYM_RAFT_CLASS).map(|p| std::mem::transmute::<usize, StaticClassFn>(p)),
            vehicle_class: sym(SYM_VEHICLE_CLASS).map(|p| std::mem::transmute::<usize, StaticClassFn>(p)),
            is_a: std::mem::transmute::<usize, IsAFn>(a[7]),
            weak_get: std::mem::transmute::<usize, WeakGetFn>(a[8]),
            name_to_string: std::mem::transmute::<usize, NameToStringFn>(a[9]),
            set_resp: std::mem::transmute::<usize, SetRespFn>(a[10]),
            move_forward: sym(SYM_MOVE_FORWARD).map(|p| std::mem::transmute::<usize, MoveForwardFn>(p)),
            add_movement_input: sym(SYM_ADD_MOVEMENT_INPUT).map(|p| std::mem::transmute::<usize, AddMovementInputFn>(p)),
            set_running: sym(SYM_SET_RUNNING).map(|p| std::mem::transmute::<usize, SetRunningFn>(p)),
        }
    });

    if let Some(adjust_addr) = sym(SYM_CLIENT_ADJUST_POS) {
        match unsafe {
            crate::host::hook_detour(
                adjust_addr,
                &CLIENT_ADJUST_POS_PROLOGUE,
                client_adjust_pos_hook as *const () as usize,
                &ORIG_ADJUST,
            )
        } {
            Ok(_) => crate::log("dino_collision: hooked ClientAdjustPosition_Implementation for rubberband telemetry"),
            Err(e) => crate::log(&format!("dino_collision: ClientAdjustPosition hook skipped ({e})")),
        }
    }
}

unsafe extern "system" fn client_adjust_pos_hook(
    this: *mut c_void,
    time_stamp: f32,
    new_loc: *const [f32; 3],
    new_vel: *const [f32; 3],
    new_base: *mut c_void,
    new_base_bone_name: u64,
    has_base: u8,
    base_relative: u8,
    server_move_mode: u8,
) {
    let orig_addr = ORIG_ADJUST.load(Acquire);
    if orig_addr == 0 {
        return;
    }
    let owner = if (this as usize) >= 0x10000 {
        unsafe { read::<*const c_void>(this, OFF_MOVE_CHARACTER_OWNER) }
    } else {
        std::ptr::null()
    };
    let before = actor_location(owner);

    let orig: ClientAdjustPosFn = unsafe { std::mem::transmute(orig_addr) };
    unsafe {
        orig(
            this,
            time_stamp,
            new_loc,
            new_vel,
            new_base,
            new_base_bone_name,
            has_base,
            base_relative,
            server_move_mode,
        );
    }

    let after = actor_location(owner);
    let disp_cm = adjust_displacement_cm(before, after);
    let verbose = crate::bench::is_bench_mode() || crate::has_switch("-arkdinocollog");
    if let Ok(mut t) = TELEMETRY.lock() {
        t.count += 1;
        if disp_cm >= 3.0 {
            t.big_count += 1;
        }
        t.total_disp_cm += disp_cm as f64;
        if disp_cm > t.max_disp_cm {
            t.max_disp_cm = disp_cm;
        }
        let now = Instant::now();
        let due = verbose
            || t.last_log_at.is_none_or(|prev| now.duration_since(prev) >= Duration::from_secs(5));
        if due && disp_cm >= 3.0 {
            t.last_log_at = Some(now);
            t.last_log_count = t.count;
            crate::log(&format!(
                "dino_collision: client_adjust #{count} big={big} disp={disp_cm:.1}cm total={total:.1}cm max={max:.1}cm",
                count = t.count,
                big = t.big_count,
                total = t.total_disp_cm,
                max = t.max_disp_cm,
            ));
        }
    }
}

#[inline]
unsafe fn is_valid_uobj(ptr: usize) -> bool {
    if ptr < 0x10000 || (ptr & 0x7) != 0 {
        return false;
    }
    let flags = unsafe { read::<u32>(ptr as *const c_void, UObjectBase_ObjectFlags) };
    (flags & INVALID_OBJ_FLAGS) == 0
}

unsafe fn active_primal_game_data(f: &Fns) -> usize {
    let engine = unsafe { *(f.gengine as *const usize) };
    if engine < 0x10000 {
        return 0;
    }
    let singleton = unsafe { *((engine + OFF_ENGINE_GAME_SINGLETON) as *const usize) };
    if singleton < 0x10000 {
        return 0;
    }
    let over = unsafe { *((singleton + OFF_PRIMAL_GLOBALS_GAME_DATA_OVERRIDE) as *const usize) };
    if over >= 0x10000 {
        return over;
    }
    let base = unsafe { *((singleton + OFF_PRIMAL_GLOBALS_GAME_DATA) as *const usize) };
    if base >= 0x10000 { base } else { 0 }
}

unsafe fn ensure_pgd_ignores_player_pawn(f: &Fns, pgd: usize) -> bool {
    if pgd < 0x10000 {
        return false;
    }
    let arr = (pgd + OFF_PGD_SKEL_CUSTOM_IGNORES) as *mut TArray<u8>;
    let (data, num, max) = unsafe { ((*arr).data, (*arr).num, (*arr).max) };
    if num < 0 || max < num || max > 256 {
        return false;
    }
    let n = num as usize;
    let existing = if n > 0 && !data.is_null() {
        unsafe { std::slice::from_raw_parts(data, n) }
    } else {
        &[]
    };
    if !needs_custom_ignore_channel(existing) {
        return false;
    }
    let dst = if num < max && !data.is_null() {
        data
    } else {
        let new_max = (num + 4).max(16);
        let new_ptr = unsafe { (f.realloc)(data.cast(), new_max as usize, 0) } as *mut u8;
        if new_ptr.is_null() {
            return false;
        }
        unsafe {
            (*arr).data = new_ptr;
            (*arr).max = new_max;
        }
        new_ptr
    };
    unsafe {
        *dst.add(n) = ECC_PLAYER_PAWN;
        (*arr).num = num + 1;
    }
    crate::log(&format!(
        "dino_collision: appended ECC_PlayerPawn ({ECC_PLAYER_PAWN}) to PrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores (len={})",
        n + 1
    ));
    true
}

#[inline]
unsafe fn call_on_collision_settings_changed(comp: usize) {
    let vt = unsafe { *(comp as *const usize) };
    if vt < 0x10000 {
        return;
    }
    let f_addr = unsafe { *((vt + VOFF_ON_COMP_COLLISION_SETTINGS_CHANGED) as *const usize) };
    if f_addr < 0x10000 {
        return;
    }
    let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(f_addr) };
    unsafe { f(comp as *mut c_void) };
}

#[inline]
unsafe fn current_player_response(comp: usize) -> u8 {
    unsafe {
        *((comp + OFF_PRIM_BODY_INSTANCE + OFF_BODY_COLLISION_RESPONSES + ECC_PLAYER_PAWN as usize)
            as *const u8)
    }
}

unsafe fn fname_to_string(f: &Fns, fname_ptr: *const c_void) -> String {
    let mut fs = FString::empty();
    unsafe { (f.name_to_string)(fname_ptr, &mut fs) };
    let out = read_fstring(&fs);
    if !fs.data.is_null() {
        unsafe { (f.free)(fs.data.cast()) };
    }
    out
}

unsafe fn patch_dino_tail_bones(f: &Fns, st: &mut State, mesh: usize) -> (usize, bool) {
    let data = unsafe { *((mesh + OFF_SKEL_MESH_BODIES) as *const usize) };
    let num = unsafe { *((mesh + OFF_SKEL_MESH_BODIES + 8) as *const i32) };
    if data < 0x10000 || num <= 0 || num > 512 {
        return (0, false);
    }
    let mut newly_flagged = 0usize;
    let mut has_custom_ignore_body = false;
    let ptrs = data as *const usize;
    for i in 0..(num as usize) {
        let body = unsafe { *ptrs.add(i) };
        if body < 0x10000 {
            continue;
        }
        let setup = unsafe { (f.weak_get)((body + OFF_BODY_SETUP_WEAK) as *const c_void) } as usize;
        if !unsafe { is_valid_uobj(setup) } {
            continue;
        }
        let flags_ptr = (setup + OFF_BODY_SETUP_FLAGS) as *mut u32;
        let flags = unsafe { *flags_ptr };
        if (flags & BIT_USES_SKEL_CUSTOM_IGNORE) != 0 {
            has_custom_ignore_body = true;
            st.checked_setups.insert(setup);
            continue;
        }
        if st.checked_setups.contains(&setup) {
            continue;
        }
        st.checked_setups.insert(setup);
        let bone_name = unsafe { fname_to_string(f, (setup + OFF_BODY_SETUP_BONE_NAME) as *const c_void) };
        if is_non_blocking_appendage_bone(&bone_name) {
            unsafe { *flags_ptr = flags | BIT_USES_SKEL_CUSTOM_IGNORE };
            newly_flagged += 1;
            has_custom_ignore_body = true;
        }
    }
    let needs_refresh =
        newly_flagged > 0 || (has_custom_ignore_body && !st.refreshed_meshes.contains(&mesh));
    if needs_refresh {
        unsafe { call_on_collision_settings_changed(mesh) };
        st.refreshed_meshes.insert(mesh);
    }
    (newly_flagged, needs_refresh)
}

/// The pointer stored at `base + off` when both are plausible game addresses.
fn ptr_at(base: usize, off: usize) -> Option<usize> {
    GamePtr::<u8>::new(base)?.read_at::<usize>(off).filter(|p| GamePtr::<u8>::new(*p).is_some())
}

/// The same component (at `comp_off` on the actor) on the actor's class default object.
fn class_default_component(dino: usize, comp_off: usize) -> usize {
    ptr_at(dino, UObjectBase_Class)
        .and_then(|cls| ptr_at(cls, UClass_ClassDefaultObject))
        .and_then(|cdo| ptr_at(cdo, comp_off))
        .unwrap_or(0)
}

/// Puts a tamed dino's `Mesh`/`CapsuleComponent` `PlayerPawn` response back to its class default
/// when the removed pass-through left it at `ECR_IGNORE`; returns how many components changed.
unsafe fn restore_tamed_dino(f: &Fns, dino: usize) -> usize {
    let mut n = 0;
    for comp_off in [ACharacter_Mesh, ACharacter_CapsuleComponent] {
        let comp = ptr_at(dino, comp_off).unwrap_or(0);
        let def = class_default_component(dino, comp_off);
        if !unsafe { is_valid_uobj(comp) } || def == 0 {
            continue;
        }
        let (live, stock) = unsafe { (current_player_response(comp), current_player_response(def)) };
        if let Some(resp) = restored_player_response(live, stock) {
            unsafe { (f.set_resp)(comp as *mut c_void, ECC_PLAYER_PAWN as u32, resp as u32) };
            n += 1;
        }
    }
    n
}

pub fn tick(pc: *mut c_void, speaks: bool) {
    let Some(f) = FNS.get() else { return };
    if (pc as usize) < 0x10000 {
        return;
    }
    let world = unsafe { (f.get_world)(pc) };
    if (world as usize) < 0x10000 {
        return;
    }
    let net_mode = unsafe { (f.get_net_mode)(world) };
    let apply = should_apply_on_client(speaks, net_mode, crate::has_switch("-noarkdinocol"));
    let run_walk_test = crate::has_switch("-arkdinocoltest");
    if !apply && !run_walk_test {
        return;
    }

    let Ok(mut guard) = STATE.lock() else { return };
    let st = guard.get_or_insert_with(State::default);

    if run_walk_test {
        unsafe { step_walk_test(f, st, pc, world) };
    }

    if !apply {
        return;
    }

    let now = Instant::now();
    if st.last_scan.is_some_and(|t| now.duration_since(t) < SCAN_INTERVAL) {
        return;
    }
    st.last_scan = Some(now);

    let pgd = unsafe { active_primal_game_data(f) };
    if pgd != 0 && pgd != st.patched_pgd {
        unsafe { ensure_pgd_ignores_player_pawn(f, pgd) };
        st.patched_pgd = pgd;
        st.refreshed_meshes.clear();
    }

    let dino_cls = unsafe { (f.dino_class)() };
    if dino_cls.is_null() {
        return;
    }
    let raft_cls = f.raft_class.map(|c| unsafe { c() }).unwrap_or(std::ptr::null_mut());
    let vehicle_cls = f.vehicle_class.map(|c| unsafe { c() }).unwrap_or(std::ptr::null_mut());

    if st.refreshed_meshes.len() > 4096 {
        st.refreshed_meshes.clear();
    }

    let mut arr: TArray<*mut c_void> = TArray::empty();
    unsafe { (f.get_all_actors)(world, dino_cls, &mut arr) };

    let mut setups_n = 0usize;
    let mut refresh_n = 0usize;
    let mut restored_n = 0usize;
    let restore = !st.restore_done;
    st.restore_done = true;

    if !arr.data.is_null() && arr.num > 0 {
        let count = (arr.num as usize).min(16_384);
        for i in 0..count {
            let dino = unsafe { *arr.data.add(i) } as usize;
            if !unsafe { is_valid_uobj(dino) } {
                continue;
            }
            let is_raft = !raft_cls.is_null() && unsafe { (f.is_a)(dino as *const c_void, raft_cls) };
            let is_veh = !vehicle_cls.is_null() && unsafe { (f.is_a)(dino as *const c_void, vehicle_cls) };
            let is_vehicle_or_raft = is_raft || is_veh;
            let mesh = unsafe { read::<usize>(dino as *const c_void, ACharacter_Mesh) };

            if restore {
                let is_dead = (unsafe { read::<u8>(dino as *const c_void, OFF_PRIMAL_CHAR_IS_DEAD) }
                    & BIT_PRIMAL_CHAR_IS_DEAD)
                    != 0;
                let team = unsafe { read::<i32>(dino as *const c_void, AActor_TargetingTeam) };
                if was_tamed_passthrough_target(team, is_vehicle_or_raft, is_dead) {
                    restored_n += unsafe { restore_tamed_dino(f, dino) };
                }
            }

            if unsafe { is_valid_uobj(mesh) } && !is_vehicle_or_raft {
                let (fl, rf) = unsafe { patch_dino_tail_bones(f, st, mesh) };
                setups_n += fl;
                if rf {
                    refresh_n += 1;
                }
            }
        }
    }

    if !arr.data.is_null() {
        unsafe { (f.free)(arr.data.cast()) };
    }

    if restore {
        crate::log(&format!("dino_collision: restore components_restored={restored_n}"));
    }
    if setups_n > 0 || refresh_n > 0 {
        st.total_setups_flagged += setups_n;
        st.total_meshes_refreshed += refresh_n;
        crate::log(&format!(
            "dino_collision: +{setups_n} appendage setups (total {}), +{refresh_n} mesh filter refreshes (total {})",
            st.total_setups_flagged, st.total_meshes_refreshed
        ));
    }
}

/// Proof-only automated walk-through harness (active ONLY with `-arkdinocoltest`).
/// Waits until >= 4 dinos are within 2000 cm of the player, then walks back and forth across their
/// centroid for 12 s via `AddMovementInput` while measuring net progress and `ClientAdjustPosition`
/// rubberband count/displacement.
unsafe fn step_walk_test(f: &Fns, st: &mut State, pc: *mut c_void, world: *mut c_void) {
    if st.walk.finished {
        return;
    }
    let pawn = crate::ue::pawn_of(pc);
    let Some(ploc) = actor_location(pawn) else { return };

    if st.walk.started_at.is_none() {
        let dino_cls = unsafe { (f.dino_class)() };
        if dino_cls.is_null() {
            return;
        }
        let mut arr: TArray<*mut c_void> = TArray::empty();
        unsafe { (f.get_all_actors)(world, dino_cls, &mut arr) };
        let mut near_sum = [0.0f64; 3];
        let mut near_n = 0usize;
        let mut near_tamed = 0usize;
        let mut near_wild = 0usize;
        let mut tamed_list: Vec<(usize, f32)> = Vec::new();
        let mut weapon_block_ok = 0usize;
        let mut core_block_ok = 0usize;
        let mut tail_custom_ok = 0usize;
        if !arr.data.is_null() && arr.num > 0 {
            let count = (arr.num as usize).min(16_384);
            for i in 0..count {
                let d = unsafe { *arr.data.add(i) } as usize;
                if !unsafe { is_valid_uobj(d) } {
                    continue;
                }
                if let Some(dloc) = actor_location(d as *const c_void) {
                    let dx = dloc[0] - ploc[0];
                    let dy = dloc[1] - ploc[1];
                    let dz = dloc[2] - ploc[2];
                    if dx * dx + dy * dy + dz * dz <= 2000.0 * 2000.0 {
                        near_n += 1;
                        let team = unsafe { read::<i32>(d as *const c_void, AActor_TargetingTeam) };
                        let is_tamed = team >= WILD_TEAM_MAX;
                        if is_tamed {
                            near_sum[0] += dloc[0] as f64;
                            near_sum[1] += dloc[1] as f64;
                            near_sum[2] += dloc[2] as f64;
                            near_tamed += 1;
                            if tamed_list.len() < 16 {
                                tamed_list.push((d, f32::MAX));
                            }
                        } else {
                            near_wild += 1;
                        }
                        let mesh = unsafe { read::<usize>(d as *const c_void, ACharacter_Mesh) };
                        if unsafe { is_valid_uobj(mesh) } {
                            let w_resp = unsafe {
                                *((mesh + OFF_PRIM_BODY_INSTANCE + OFF_BODY_COLLISION_RESPONSES + 5) as *const u8)
                            };
                            let p_resp = unsafe {
                                *((mesh + OFF_PRIM_BODY_INSTANCE + OFF_BODY_COLLISION_RESPONSES + 6) as *const u8)
                            };
                            if w_resp == 2 && p_resp == 2 {
                                weapon_block_ok += 1;
                            }
                            if unsafe { current_player_response(mesh) } == ECR_BLOCK {
                                core_block_ok += 1;
                            }
                            let bdata = unsafe { *((mesh + OFF_SKEL_MESH_BODIES) as *const usize) };
                            let bnum = unsafe { *((mesh + OFF_SKEL_MESH_BODIES + 8) as *const i32) };
                            if bdata >= 0x10000 && bnum > 0 && bnum <= 512 {
                                let mut has_custom = false;
                                for bi in 0..(bnum as usize) {
                                    let body = unsafe { *(bdata as *const usize).add(bi) };
                                    if body < 0x10000 {
                                        continue;
                                    }
                                    let setup = unsafe {
                                        (f.weak_get)((body + OFF_BODY_SETUP_WEAK) as *const c_void)
                                    } as usize;
                                    if unsafe { is_valid_uobj(setup) }
                                        && (unsafe { *((setup + OFF_BODY_SETUP_FLAGS) as *const u32) }
                                            & BIT_USES_SKEL_CUSTOM_IGNORE)
                                            != 0
                                    {
                                        has_custom = true;
                                        break;
                                    }
                                }
                                if has_custom {
                                    tail_custom_ok += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        if !arr.data.is_null() {
            unsafe { (f.free)(arr.data.cast()) };
        }
        if near_tamed < 8 {
            return;
        }
        let now = Instant::now();
        let ready_since = *st.walk.ready_since.get_or_insert(now);
        if now.duration_since(ready_since) < Duration::from_secs(2) {
            return;
        }
        let cx = (near_sum[0] / near_tamed as f64) as f32;
        let cy = (near_sum[1] / near_tamed as f64) as f32;
        let cz = (near_sum[2] / near_tamed as f64) as f32;
        let (sc, sb, sd) = TELEMETRY
            .lock()
            .map(|mut t| {
                t.max_disp_cm = 0.0;
                (t.count, t.big_count, t.total_disp_cm)
            })
            .unwrap_or((0, 0, 0.0));
        st.walk = WalkTest {
            ready_since: Some(ready_since),
            started_at: Some(Instant::now()),
            finished: false,
            centroid: [cx, cy, cz],
            target_sign: 1.0,
            leg_started_at: Some(Instant::now()),
            prev_loc: Some(ploc),
            prev_side: ploc[0] - cx,
            crossings: 0,
            walked_cm: 0.0,
            backward_snaps: 0,
            start_adjust_count: sc,
            start_big_count: sb,
            start_disp_cm: sd,
            tamed: tamed_list,
        };
        crate::log(&format!(
            "dino_collision: walk_test START near_dinos={near_n} (tamed={near_tamed} wild={near_wild} weapon_proj_block_ok={weapon_block_ok}/{near_n} core_block={core_block_ok}/{near_n} tail_ignore={tail_custom_ok}/{near_n}) centroid=({cx:.0},{cy:.0},{cz:.0}) player=({:.0},{:.0},{:.0})",
            ploc[0], ploc[1], ploc[2]
        ));
    }

    let elapsed = st.walk.started_at.unwrap().elapsed().as_secs_f64();
    if elapsed >= 12.0 {
        st.walk.finished = true;
        if let Some(sr) = f.set_running {
            unsafe { sr(pawn, false) };
        }
        let (ec, eb, ed, emax) = TELEMETRY
            .lock()
            .map(|t| (t.count, t.big_count, t.total_disp_cm, t.max_disp_cm))
            .unwrap_or((0, 0, 0.0, 0.0));
        let adj_n = ec.saturating_sub(st.walk.start_adjust_count);
        let big_n = eb.saturating_sub(st.walk.start_big_count);
        let disp_cm = (ed - st.walk.start_disp_cm).max(0.0);
        let per_dino: Vec<String> = st
            .walk
            .tamed
            .iter()
            .map(|&(d, min)| format!("{}:{min:.0}", crate::agent::ui::class_name(d)))
            .collect();
        crate::log(&format!("dino_collision: walk_test tamed_min_center_cm {}", per_dino.join(" ")));
        crate::log(&format!(
            "dino_collision: walk_test DONE secs={elapsed:.1} walked_cm={:.0} crossings={} backward_snaps={} client_adjust_count={adj_n} big_ge3cm={big_n} total_disp_cm={disp_cm:.1} max_disp_cm={emax:.1}",
            st.walk.walked_cm, st.walk.crossings, st.walk.backward_snaps
        ));
        return;
    }

    // Alternate walking from -650 cm to +650 cm across the dino cluster centroid every 3 s.
    if st.walk.leg_started_at.is_some_and(|t| t.elapsed().as_secs_f64() >= 3.0) {
        st.walk.target_sign = -st.walk.target_sign;
        st.walk.leg_started_at = Some(Instant::now());
    }
    let goal = [
        st.walk.centroid[0] + st.walk.target_sign * 650.0,
        st.walk.centroid[1],
        st.walk.centroid[2],
    ];
    let dx = goal[0] - ploc[0];
    let dy = goal[1] - ploc[1];
    let dist = (dx * dx + dy * dy).sqrt().max(1.0);
    let dir = [dx / dist, dy / dist, 0.0f32];
    let yaw = dy.atan2(dx).to_degrees();

    let side = ploc[0] - st.walk.centroid[0];
    if (st.walk.prev_side < -30.0 && side > 30.0) || (st.walk.prev_side > 30.0 && side < -30.0) {
        st.walk.crossings += 1;
        st.walk.prev_side = side;
    } else if side.abs() > 30.0 && st.walk.prev_side.abs() <= 30.0 {
        st.walk.prev_side = side;
    }

    if let Some(prev) = st.walk.prev_loc {
        let step_x = ploc[0] - prev[0];
        let step_y = ploc[1] - prev[1];
        let step_d = (step_x * step_x + step_y * step_y).sqrt();
        if step_d > 0.1 && step_d < 500.0 {
            let dot = step_x * dir[0] + step_y * dir[1];
            if dot < -15.0 {
                st.walk.backward_snaps += 1;
            }
            st.walk.walked_cm += step_d as f64;
        }
    }
    st.walk.prev_loc = Some(ploc);
    for (d, min) in st.walk.tamed.iter_mut() {
        if !unsafe { is_valid_uobj(*d) } {
            continue;
        }
        if let Some(dl) = actor_location(std::ptr::without_provenance(*d)) {
            let (dx, dy) = (dl[0] - ploc[0], dl[1] - ploc[1]);
            *min = min.min((dx * dx + dy * dy).sqrt());
        }
    }

    // Aim controller toward goal and sprint + move forward (exact match with bench/combat.rs).
    let pc_vt = unsafe { *(pc as *const *const usize) };
    if !pc_vt.is_null() {
        let set_rot: SetControlRotFn =
            unsafe { std::mem::transmute(*pc_vt.add(crate::game::slot::AController_SetControlRotation)) };
        let rot = [0.0f32, yaw, 0.0f32];
        unsafe { set_rot(pc, &rot) };
    }
    if let Some(sr) = f.set_running {
        unsafe { sr(pawn, true) };
    }
    if let Some(mf) = f.move_forward {
        unsafe { mf(pawn, 1.0) };
    }
    if let Some(add_input) = f.add_movement_input {
        unsafe { add_input(pawn, &dir, 1.0, 0) };
    }
}

fn log_telemetry_summary(tag: &str) {
    if let Ok(mut t) = TELEMETRY.lock() {
        if t.count > 0 {
            crate::log(&format!(
                "dino_collision: {tag} client_adjust_summary count={} big_ge3cm={} total_disp={:.1}cm max_disp={:.1}cm",
                t.count, t.big_count, t.total_disp_cm, t.max_disp_cm
            ));
        }
        *t = AdjustTelemetry::default();
    }
}

pub fn forget() {
    log_telemetry_summary("disconnect");
    if let Ok(mut g) = STATE.lock() {
        *g = None;
    }
}

pub fn on_deactivate() {
    log_telemetry_summary("deactivate");
    if let Ok(mut g) = STATE.lock() {
        *g = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_gating_matches_server_and_standalone_only() {
        // Connected to our server (speaks=true, NM_Client=3): enabled
        assert!(should_apply_on_client(true, 3, false));
        // Single-player standalone (speaks=false, NM_Standalone=0): enabled
        assert!(should_apply_on_client(false, 0, false));
        // Third-party server (speaks=false, NM_Client=3): MUST stay disabled to avoid mismatch
        assert!(!should_apply_on_client(false, 3, false));
        // Explicit -noarkdinocol override disables everywhere (for clean A/B proof)
        assert!(!should_apply_on_client(true, 3, true));
        assert!(!should_apply_on_client(false, 0, true));
    }

    #[test]
    fn appendage_and_restore_policy_matches_server_parity() {
        assert!(is_non_blocking_appendage_bone("Cnt_Tail_007_JNT_SKL"));
        assert!(is_non_blocking_appendage_bone("c_tail3"));
        assert!(is_non_blocking_appendage_bone("l_Wing_Elbow1"));
        assert!(!is_non_blocking_appendage_bone("c_back1"));
        assert!(!is_non_blocking_appendage_bone("c_head"));
        assert!(!is_non_blocking_appendage_bone("detail_plate"));

        assert!(needs_custom_ignore_channel(&[12, 29, 1, 2, 20, 13, 28, 25]));
        assert!(!needs_custom_ignore_channel(&[12, 29, 1, 2, 20, 13, 28, 25, 11]));

        assert!(!was_tamed_passthrough_target(0, false, false));
        assert!(was_tamed_passthrough_target(50_000, false, false));
        assert!(!was_tamed_passthrough_target(50_000, true, false));
        assert!(!was_tamed_passthrough_target(50_000, false, true));

        assert_eq!(restored_player_response(ECR_IGNORE, ECR_BLOCK), Some(ECR_BLOCK));
        assert_eq!(restored_player_response(ECR_IGNORE, ECR_IGNORE), None);
        assert_eq!(restored_player_response(ECR_BLOCK, ECR_BLOCK), None);
        assert_eq!(restored_player_response(ECR_IGNORE, 7), None);
    }

    #[test]
    fn adjust_displacement_computes_3d_cm_and_handles_missing() {
        assert_eq!(adjust_displacement_cm(None, Some([0.0, 0.0, 0.0])), 0.0);
        assert_eq!(adjust_displacement_cm(Some([0.0, 0.0, 0.0]), None), 0.0);
        assert!((adjust_displacement_cm(Some([0.0, 0.0, 0.0]), Some([30.0, 40.0, 0.0])) - 50.0).abs() < 1e-4);
        assert_eq!(adjust_displacement_cm(Some([1.0, 2.0, 3.0]), Some([1.0, 2.0, 3.0])), 0.0);
    }
}
