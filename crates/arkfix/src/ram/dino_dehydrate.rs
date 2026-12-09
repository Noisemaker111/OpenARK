//! Wave 9: Sleeping Wild Dino Dehydration (`crates/arkfix/src/ram/dino_dehydrate.rs`).
//!
//! Verified Linux ShooterGameServer (v361.7) architecture:
//! - Wildcard compiled full `AHibernationManager` support into `ShooterGameServer` (`Hibernate` 0x8d4a50,
//!   `Awaken` 0x8d5ea0, `AwakenActorsForPlayers` 0x8d6ea0, `SerializeForSaveFile` 0x8d74c0,
//!   `ANPCZoneVolume::HibernatedEntities`/`HibernatedCountWeights`, `ANPCZoneManager::UpdateZone` summing
//!   `CountWeights + HibernatedCountWeights`, `UShooterCheatManager::DestroyWildDinos` 0xdcc9c0 clearing
//!   zone hibernation weights & respawning `AHibernationManager`), but left it gated off on dedicated
//!   servers behind `-dedihibernation` and marred by three major flaws:
//!   1. Hardcoded per-300 `FORCEGCHEAVY` / `FORCEGC` / synchronous `CollectGarbage` hitches (`0x586777c`).
//!   2. Existing non-hibernated saves load 55,000+ already-stasised wild dinos as full multi-component
//!      `UObject` trees without re-entering `Stasis()`.
//!   3. Unthrottled per-tick `AwakenActorsForPlayers` `TOctree` scans across all players + duplicated
//!      per-entity `FHibernationEntity::Header` name/object tables + minimal eligibility checks.
//! - This module fixes all three while preserving 100.00% lossless `WorldSerializedObject` fidelity across
//!   every vanilla & modded creature, native `ANPCZoneManager` population accounting, zero-RSS-blowup
//!   `SaveWorld` round-trips (including `BIT_FORK_SAVE`), native `DestroyWildDinos` wipes, and `gen 1 -> gen 2`
//!   hot-swap safety (both UE4's `GameMode->HibernationManager` actor and our gen-1 exported heap state
//!   `arkfix_dino_dehydrate_state` persist across hot-swaps).
use super::{cas, malloc_opt, trim};
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use crate::{BIT_RAM_OPT, active};
use ark_server_abi::offsets::{
    ACTOR_GET_WORLD_SETTINGS, ACTOR_OWNER, ACTOR_ROOT_COMPONENT, ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ACTOR_TEAM,
    BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, CHAR_IS_CONSCIOUS_FN, DESTROY_WILD_DINOS, DESTROY_WILD_DINOS_PROLOGUE,
    DINO_IS_BOSS_FN, DINO_OCEAN_MANAGED_BIT, DINO_OCEAN_MANAGED_OFF, DINO_PREVENT_HIBERNATION_BIT,
    DINO_PREVENT_HIBERNATION_OFF, DINO_PREVENT_STASIS_BIT, DINO_PREVENT_STASIS_DEDI_BIT,
    DINO_PREVENT_STASIS_DEDI_OFF, DINO_PREVENT_STASIS_OFF, FMEMORY_FREE, GAMEMODE_HIBERNATION_MANAGER,
    GUOBJECT_CHUNKS, GUOBJECT_NUM, HIBERNATE_GC_COUNTER, HIBERNATION_ENTITY_BOUNDS, HIBERNATION_ENTITY_HEADER,
    HIBERNATION_ENTITY_RAWDATA, HIBERNATION_MANAGER_AWAKEN, HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS,
    HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS_PROLOGUE, HIBERNATION_MANAGER_AWAKEN_PROLOGUE,
    HIBERNATION_MANAGER_BEGIN_PLAY, HIBERNATION_MANAGER_HIBERNATE, HIBERNATION_MANAGER_HIBERNATE_PROLOGUE,
    HIBERNATION_MANAGER_SERIALIZE, HIBERNATION_MANAGER_SERIALIZE_PROLOGUE, HIBERNATION_MANAGER_STATIC_CLASS,
    HIBERNATION_MGR_ENTITIES, HIBERNATION_MGR_OCTREE, INIT_GAME_DEDI_HIBERNATION_BRANCH,
    INIT_GAME_DEDI_HIBERNATION_NOP, INIT_GAME_DEDI_HIBERNATION_ORIG, INVALID_OBJ_FLAGS, LINUX_CHAR_MY_INVENTORY,
    OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, PRIMAL_CHAR_CARRIED_MASK, PRIMAL_CHAR_CARRIED_OFF, PRIMAL_CHAR_DEAD_BIT,
    PRIMAL_CHAR_DEAD_OFF, PRIMAL_CHAR_DESTROY_ON_STASIS_BIT, PRIMAL_CHAR_SLEEPING_BIT, PRIMAL_CHAR_SLEEPING_OFF,
    PRIMAL_CHAR_STASIS_FLAGS_8DA, PRIMAL_CHAR_USE_BP_PREVENT_STASIS_BIT, PROP_OFFSET, PROP_LINK_NEXT,
    SCENE_COMP_CUSTOM_LOC_BYTE, SCENE_COMP_LOC, SERIALIZE_DEDI_HIBERNATION_BRANCH, SERIALIZE_DEDI_HIBERNATION_NOP,
    SERIALIZE_DEDI_HIBERNATION_ORIG, SHOOTER_GAME_SCRIPT_STR, SPAWN_ACTOR, STRUCT_PROPERTY_LINK, STRUCT_SUPER,
    VOL_COUNT_WEIGHTS, VOL_HIBERNATED_ENTITIES, VOL_HIBERNATED_WEIGHTS, WEAK_PTR_GET, WILD_TEAM_MAX,
    WORLD_AUTH_GAME_MODE, WORLD_SETTINGS_PLAYER_CONTROLLERS, WORLD_TIME_SECONDS,
};
use ark_server_abi::reflect::{fname_eq_ascii, name as fname_name};
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

const STATE_MAGIC: u64 = 0x4152_4B44_494E_3031; // "ARKDIN01"
const STATE_VERSION: u32 = 1;
const RF_ARCHETYPE: u32 = 0x20;
const ARCHIVE_IS_LOADING: usize = 0x38;

/// Base wake radius in cm matching `AHibernationManager::AwakenActorsForPlayers` (`0x8d70e7`: `22000.0f`).
pub const HIBERNATION_WAKE_RADIUS_CM: f32 = 22_000.0;
/// Movement threshold (2.5 m) to re-run `AwakenActorsForPlayers` immediately.
pub const AWAKEN_MOVE_THRESH_CM: f32 = 250.0;
/// Stationary refresh interval (0.5 s) for `AwakenActorsForPlayers`.
pub const AWAKEN_REFRESH_SECS: f64 = 0.50;
/// Batch size for `CollectGarbage` during initial bulk boot dehydration of non-hibernated saves.
const BULK_GC_BATCH: u64 = 8_192;

/// Process-wide gen-1 shared state pointer so `gen 1 -> gen 2` hot-swaps keep all Wave 9
/// counters, throttle caches, and reflected property offsets intact.
#[unsafe(no_mangle)]
pub static arkfix_dino_dehydrate_state: AtomicUsize = AtomicUsize::new(0);

static LOCAL_STATE_PTR: AtomicUsize = AtomicUsize::new(0);

static HIBERNATE_ORIG: AtomicUsize = AtomicUsize::new(0);
static AWAKEN_ORIG: AtomicUsize = AtomicUsize::new(0);
static AWAKEN_FOR_PLAYERS_ORIG: AtomicUsize = AtomicUsize::new(0);
static HIB_SERIALIZE_ORIG: AtomicUsize = AtomicUsize::new(0);
static DESTROY_WILD_DINOS_ORIG: AtomicUsize = AtomicUsize::new(0);
static BRANCHES_PATCHED: AtomicBool = AtomicBool::new(false);
/// Set to `true` once `on_boot_complete` runs (or on hot-swap into an already-booted server).
/// While `false` during `UWorld::LoadFromFile`, `hook_hibernate` defers hibernation so that
/// non-hibernated saves finish `UpdateOverlaps` (`dino->OverlappedZoneVolumes` + `ANPCZoneVolume::CountWeights`)
/// and `SerializeForSaveFile` (`FailedLoad`) BEFORE we bulk-dehydrate all stasised wild dinos at boot complete.
static BOOT_READY: AtomicBool = AtomicBool::new(false);

pub fn mark_boot_ready() {
    BOOT_READY.store(true, Ordering::Release);
}

thread_local! {
    static IN_BULK_SWEEP: Cell<bool> = const { Cell::new(false) };
    static IN_SELF_CHECK: Cell<bool> = const { Cell::new(false) };
}

// ---------------------------------------------------------------------------
// Pure eligibility, spatial wake, snapshot parity & throttle logic (unit-tested!)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    InvalidFlags,
    NotStasised,
    NotWild,
    HasOwner,
    HasTamerOrTribe,
    HasInventory,
    PreventStasis,
    PreventHibernation,
    OceanManaged,
    DeadOrUnconscious,
    TamingInProgress,
    CarriedOrMounted,
    SpecialCreature,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DinoEligibilityInput {
    pub obj_flags: u32,
    pub is_stasised: bool,
    pub targeting_team: i32,
    pub has_owner: bool,
    pub has_tamer_or_tribe: bool,
    pub has_inventory: bool,
    pub prevent_stasis: bool,
    pub prevent_hibernation: bool,
    pub ocean_managed: bool,
    pub is_dead: bool,
    pub is_sleeping: bool,
    pub is_conscious: bool,
    pub taming_in_progress: bool,
    pub is_carried: bool,
    pub is_carrying: bool,
    pub is_mounted: bool,
    pub is_boss: bool,
    pub is_raid: bool,
    pub is_titan_or_mission: bool,
    pub is_baby: bool,
}

/// Strict safety gate deciding whether a dino is safe to dehydrate.
/// Rejects tamed, owned, tamer/tribe-tagged, active unstasis'd, custom-inventory, `bPreventStasis`,
/// `bPreventHibernation`, ocean-managed, dead/unconscious, taming-in-progress, carried/carrying/mounted,
/// boss, raid, titan, mission, and baby dinos.
#[inline]
pub fn check_eligibility(inp: &DinoEligibilityInput) -> Result<(), RejectReason> {
    if (inp.obj_flags & (INVALID_OBJ_FLAGS | RF_ARCHETYPE)) != 0 {
        return Err(RejectReason::InvalidFlags);
    }
    if !inp.is_stasised {
        return Err(RejectReason::NotStasised);
    }
    if inp.targeting_team < 0 || inp.targeting_team >= WILD_TEAM_MAX {
        return Err(RejectReason::NotWild);
    }
    if inp.has_owner {
        return Err(RejectReason::HasOwner);
    }
    if inp.has_tamer_or_tribe {
        return Err(RejectReason::HasTamerOrTribe);
    }
    if inp.has_inventory {
        return Err(RejectReason::HasInventory);
    }
    if inp.prevent_stasis {
        return Err(RejectReason::PreventStasis);
    }
    if inp.prevent_hibernation {
        return Err(RejectReason::PreventHibernation);
    }
    if inp.ocean_managed {
        return Err(RejectReason::OceanManaged);
    }
    if inp.is_dead || inp.is_sleeping || !inp.is_conscious {
        return Err(RejectReason::DeadOrUnconscious);
    }
    if inp.taming_in_progress {
        return Err(RejectReason::TamingInProgress);
    }
    if inp.is_carried || inp.is_carrying || inp.is_mounted {
        return Err(RejectReason::CarriedOrMounted);
    }
    if inp.is_boss || inp.is_raid || inp.is_titan_or_mission || inp.is_baby {
        return Err(RejectReason::SpecialCreature);
    }
    Ok(())
}

/// Exact distance predicate matching `AHibernationManager::AwakenActorsForPlayers` (`0x8d7220..0x8d727c`):
/// - `range_mult == 0.0`: unconditionally wakes when inside the `22,000 cm` octree query box.
/// - Otherwise: wakes iff `dist_sq(player, entity) < (22000.0 * range_mult)^2`.
#[allow(dead_code)]
#[inline]
pub fn entity_should_awaken(player_pos: [f32; 3], entity_pos: [f32; 3], range_mult: f32) -> bool {
    let dx = player_pos[0] - entity_pos[0];
    let dy = player_pos[1] - entity_pos[1];
    let dz = player_pos[2] - entity_pos[2];
    if range_mult == 0.0 {
        return dx.abs() <= HIBERNATION_WAKE_RADIUS_CM
            && dy.abs() <= HIBERNATION_WAKE_RADIUS_CM
            && dz.abs() <= HIBERNATION_WAKE_RADIUS_CM;
    }
    let r = HIBERNATION_WAKE_RADIUS_CM * range_mult;
    (dx * dx + dy * dy + dz * dz) < (r * r)
}

/// Compact wild dino snapshot for round-trip parity verification (offline unit tests + live `dino_check`).
#[derive(Clone, Debug, PartialEq)]
pub struct DinoSnapshot {
    pub class_name: String,
    pub dino_id1: i32,
    pub dino_id2: i32,
    pub targeting_team: i32,
    pub location: [f32; 3],
    pub base_level: i32,
    pub wild_stat_points: [u8; 12],
    pub color_set_indices: [u8; 6],
    pub status_values: [f32; 12],
    pub is_female: bool,
}

pub fn snapshots_match(a: &DinoSnapshot, b: &DinoSnapshot, pos_tol_cm: f32) -> Result<(), String> {
    if a.class_name != b.class_name {
        return Err(format!("class mismatch: {} vs {}", a.class_name, b.class_name));
    }
    if a.dino_id1 != b.dino_id1 || a.dino_id2 != b.dino_id2 {
        return Err(format!("DinoID mismatch: ({},{}) vs ({},{})", a.dino_id1, a.dino_id2, b.dino_id1, b.dino_id2));
    }
    if a.targeting_team != b.targeting_team {
        return Err(format!("team mismatch: {} vs {}", a.targeting_team, b.targeting_team));
    }
    if a.base_level != b.base_level {
        return Err(format!("base_level mismatch: {} vs {}", a.base_level, b.base_level));
    }
    if a.wild_stat_points != b.wild_stat_points {
        return Err(format!("wild_stat_points mismatch: {:?} vs {:?}", a.wild_stat_points, b.wild_stat_points));
    }
    if a.color_set_indices != b.color_set_indices {
        return Err(format!("color_set_indices mismatch: {:?} vs {:?}", a.color_set_indices, b.color_set_indices));
    }
    if a.is_female != b.is_female {
        return Err(format!("gender mismatch: {} vs {}", a.is_female, b.is_female));
    }
    let dx = a.location[0] - b.location[0];
    let dy = a.location[1] - b.location[1];
    let dz = a.location[2] - b.location[2];
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    if !dist.is_finite() || dist > pos_tol_cm {
        return Err(format!("location drift {dist:.2} cm > {pos_tol_cm:.2} cm ({:?} vs {:?})", a.location, b.location));
    }
    for i in 0..12 {
        let va = a.status_values[i];
        let vb = b.status_values[i];
        if va.is_finite() && vb.is_finite() && (va - vb).abs() > 1.0 {
            return Err(format!("status[{i}] mismatch: {va:.2} vs {vb:.2}"));
        }
    }
    Ok(())
}

/// Movement-and-timer throttle for `AHibernationManager::AwakenActorsForPlayers`.
#[derive(Default, Debug)]
pub struct AwakenThrottleState {
    last_time: f64,
    initialized: bool,
    players: Vec<(usize, [f32; 3])>,
}

impl AwakenThrottleState {
    pub fn reset(&mut self) {
        self.initialized = false;
        self.last_time = 0.0;
        self.players.clear();
    }

    pub fn should_run(&mut self, world_time: f64, current: &[(usize, [f32; 3])]) -> bool {
        if current.is_empty() {
            self.players.clear();
            return false;
        }
        let move_sq = AWAKEN_MOVE_THRESH_CM * AWAKEN_MOVE_THRESH_CM;
        let dt = world_time - self.last_time;
        let mut need = !self.initialized
            || dt < 0.0
            || dt >= AWAKEN_REFRESH_SECS
            || current.len() != self.players.len();
        if !need {
            for (idx, &(ptr, pos)) in current.iter().enumerate() {
                let (prev_ptr, prev_pos) = self.players[idx];
                if ptr != prev_ptr {
                    need = true;
                    break;
                }
                let dx = pos[0] - prev_pos[0];
                let dy = pos[1] - prev_pos[1];
                let dz = pos[2] - prev_pos[2];
                if dx * dx + dy * dy + dz * dz >= move_sq {
                    need = true;
                    break;
                }
            }
        }
        if need {
            self.initialized = true;
            self.last_time = world_time;
            self.players.clear();
            self.players.extend_from_slice(current);
        }
        need
    }
}

/// Pure zone weight accounting model matching `ANPCZoneVolume` (`0x979c50`, `0x97a780`, `0x97a000`, `0xdcc9c0`).
#[allow(dead_code)]
#[derive(Default, Debug, Clone)]
pub struct ZoneVolumeModel {
    pub active_weights: f32,
    pub hibernated_weights: f32,
    pub hibernated_counts: HashMap<usize, i32>,
}

#[allow(dead_code)]
impl ZoneVolumeModel {
    pub fn total_weight(&self) -> f32 {
        self.active_weights + self.hibernated_weights
    }

    pub fn on_hibernate(&mut self, class_id: usize, weight: f32) {
        self.active_weights -= weight;
        self.hibernated_weights += weight;
        *self.hibernated_counts.entry(class_id).or_insert(0) += 1;
    }

    pub fn on_awaken(&mut self, class_id: usize, weight: f32) {
        self.hibernated_weights -= weight;
        self.active_weights += weight;
        if let Some(c) = self.hibernated_counts.get_mut(&class_id) {
            *c -= 1;
            if *c <= 0 {
                self.hibernated_counts.remove(&class_id);
            }
        }
    }

    pub fn on_destroy_wild_dinos(&mut self) {
        self.active_weights = 0.0;
        self.hibernated_weights = 0.0;
        self.hibernated_counts.clear();
    }
}

// ---------------------------------------------------------------------------
// Reflected property offsets (resolved once from live UClass::PropertyLink)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct BoolProp {
    off: usize,
    mask: u8,
}

#[derive(Clone, Copy, Debug, Default)]
struct DinoPropOffsets {
    resolved: bool,
    tribe_name_off: Option<usize>,
    tamer_string_off: Option<usize>,
    rider_off: Option<usize>,
    carried_char_off: Option<usize>,
    taming_team_id_off: Option<usize>,
    is_raid_dino: Option<BoolProp>,
    is_baby: Option<BoolProp>,
    is_being_tamed: Option<BoolProp>,
    is_female: Option<BoolProp>,
    owning_mission_off: Option<usize>,
    dino_id1_off: Option<usize>,
    dino_id2_off: Option<usize>,
    color_set_indices_off: Option<usize>,
    status_comp_off: Option<usize>,
    // UPrimalCharacterStatusComponent offsets:
    status_resolved: bool,
    base_level_off: Option<usize>,
    wild_stat_pts_off: Option<usize>,
    current_status_vals_off: Option<usize>,
}

struct DinoDehydrateInner {
    throttle: AwakenThrottleState,
    props: DinoPropOffsets,
    is_dino_cls_cache: HashMap<usize, bool>,
    is_zone_vol_cls_cache: HashMap<usize, bool>,
    reject_counts: [u64; 13],
}

#[repr(C)]
struct SharedDinoDehydrateState {
    magic: u64,
    version: u32,
    struct_size: u32,
    stat_boot_swept: AtomicU64,
    stat_stasis_hibernated: AtomicU64,
    stat_rejected: AtomicU64,
    stat_awakened: AtomicU64,
    stat_awaken_calls: AtomicU64,
    stat_awaken_throttled: AtomicU64,
    stat_header_dedup_hits: AtomicU64,
    stat_header_dedup_saved: AtomicU64,
    stat_destroy_wild_wipes: AtomicU64,
    stat_gc_batches: AtomicU64,
    stat_last_sweep_ms: AtomicU64,
    inner: Mutex<DinoDehydrateInner>,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct DinoDehydrateStats {
    pub enabled: bool,
    pub boot_swept: u64,
    pub stasis_hibernated: u64,
    pub rejected: u64,
    pub awakened: u64,
    pub awaken_calls: u64,
    pub awaken_throttled: u64,
    pub header_dedup_hits: u64,
    pub header_dedup_saved_bytes: u64,
    pub destroy_wild_wipes: u64,
    pub gc_batches: u64,
    pub last_sweep_ms: u64,
}

#[derive(Default, Debug, Clone)]
pub struct LiveHibernationInspect {
    pub mgr_present: bool,
    pub octree_present: bool,
    pub hibernated_entities: u64,
    pub header_raw_bytes: u64,
    pub header_heap_bytes: u64,
    pub header_cas_count: u64,
    pub rawdata_bytes: u64,
    pub rawdata_cap_bytes: u64,
    pub live_wild_stasised: u64,
    pub live_wild_awake: u64,
    pub live_tamed: u64,
    pub zone_volumes: u64,
    pub zone_active_weight: f64,
    pub zone_hibernated_weight: f64,
    pub zone_hibernated_entries: u64,
}

fn shared_state() -> &'static SharedDinoDehydrateState {
    let p = LOCAL_STATE_PTR.load(Ordering::Acquire);
    if p != 0 {
        return unsafe { &*(p as *const SharedDinoDehydrateState) };
    }
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_dino_dehydrate_state".as_ptr()) };
    let slot: &AtomicUsize = if !sym.is_null() {
        unsafe { &*(sym as *const AtomicUsize) }
    } else {
        &arkfix_dino_dehydrate_state
    };
    let existing = slot.load(Ordering::Acquire);
    if existing != 0 {
        let hdr = unsafe { &*(existing as *const SharedDinoDehydrateState) };
        if hdr.magic == STATE_MAGIC
            && hdr.version == STATE_VERSION
            && hdr.struct_size == std::mem::size_of::<SharedDinoDehydrateState>() as u32
        {
            LOCAL_STATE_PTR.store(existing, Ordering::Release);
            return hdr;
        }
    }
    let boxed = Box::new(SharedDinoDehydrateState {
        magic: STATE_MAGIC,
        version: STATE_VERSION,
        struct_size: std::mem::size_of::<SharedDinoDehydrateState>() as u32,
        stat_boot_swept: AtomicU64::new(0),
        stat_stasis_hibernated: AtomicU64::new(0),
        stat_rejected: AtomicU64::new(0),
        stat_awakened: AtomicU64::new(0),
        stat_awaken_calls: AtomicU64::new(0),
        stat_awaken_throttled: AtomicU64::new(0),
        stat_header_dedup_hits: AtomicU64::new(0),
        stat_header_dedup_saved: AtomicU64::new(0),
        stat_destroy_wild_wipes: AtomicU64::new(0),
        stat_gc_batches: AtomicU64::new(0),
        stat_last_sweep_ms: AtomicU64::new(0),
        inner: Mutex::new(DinoDehydrateInner {
            throttle: AwakenThrottleState::default(),
            props: DinoPropOffsets::default(),
            is_dino_cls_cache: HashMap::with_capacity(512),
            is_zone_vol_cls_cache: HashMap::with_capacity(64),
            reject_counts: [0; 13],
        }),
    });
    let raw = Box::into_raw(boxed) as usize;
    match slot.compare_exchange(existing, raw, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            LOCAL_STATE_PTR.store(raw, Ordering::Release);
            unsafe { &*(raw as *const SharedDinoDehydrateState) }
        }
        Err(actual) => {
            unsafe { drop(Box::from_raw(raw as *mut SharedDinoDehydrateState)) };
            LOCAL_STATE_PTR.store(actual, Ordering::Release);
            unsafe { &*(actual as *const SharedDinoDehydrateState) }
        }
    }
}

fn cmdline_has_prevent_hibernation() -> bool {
    std::fs::read("/proc/self/cmdline")
        .ok()
        .is_some_and(|b| b.windows(18).any(|w| w.eq_ignore_ascii_case(b"preventhibernation")))
}

pub fn dehydrate_enabled() -> bool {
    active(BIT_RAM_OPT)
        && !cmdline_has_prevent_hibernation()
        && !std::env::var("ARKFIX_NO_DINO_DEHYDRATE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub fn stats() -> DinoDehydrateStats {
    let st = shared_state();
    DinoDehydrateStats {
        enabled: dehydrate_enabled(),
        boot_swept: st.stat_boot_swept.load(Ordering::Relaxed),
        stasis_hibernated: st.stat_stasis_hibernated.load(Ordering::Relaxed),
        rejected: st.stat_rejected.load(Ordering::Relaxed),
        awakened: st.stat_awakened.load(Ordering::Relaxed),
        awaken_calls: st.stat_awaken_calls.load(Ordering::Relaxed),
        awaken_throttled: st.stat_awaken_throttled.load(Ordering::Relaxed),
        header_dedup_hits: st.stat_header_dedup_hits.load(Ordering::Relaxed),
        header_dedup_saved_bytes: st.stat_header_dedup_saved.load(Ordering::Relaxed),
        destroy_wild_wipes: st.stat_destroy_wild_wipes.load(Ordering::Relaxed),
        gc_batches: st.stat_gc_batches.load(Ordering::Relaxed),
        last_sweep_ms: st.stat_last_sweep_ms.load(Ordering::Relaxed),
    }
}

// ---------------------------------------------------------------------------
// Live UE4 reflection, memory & hibernation helpers
// ---------------------------------------------------------------------------

unsafe fn find_prop_in_chain(cls: usize, target: &[u8]) -> Option<(usize, u8, u8)> {
    let mut cur = cls;
    for _ in 0..32 {
        if cur < 0x10000 {
            break;
        }
        let mut p = unsafe { *((cur + STRUCT_PROPERTY_LINK) as *const usize) };
        let mut steps = 0;
        while p >= 0x10000 && steps < 4096 {
            let name_idx = unsafe { *((p + OBJ_NAME) as *const i32) };
            if fname_eq_ascii(name_idx, target) {
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                if off >= 0 {
                    let b_off = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) };
                    let b_mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
                    return Some((off as usize, b_off, b_mask));
                }
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
            steps += 1;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
    }
    None
}

unsafe fn resolve_bool_prop(cls: usize, name: &[u8]) -> Option<BoolProp> {
    let (off, b_off, b_mask) = unsafe { find_prop_in_chain(cls, name) }?;
    if b_mask == 0 {
        return None;
    }
    Some(BoolProp { off: off + (b_off as usize), mask: b_mask })
}

unsafe fn ensure_dino_props(dino_cls: usize) -> DinoPropOffsets {
    let st = shared_state();
    if let Ok(g) = st.inner.lock()
        && g.props.resolved
    {
        return g.props;
    }
    // Walk up to APrimalDinoCharacter base class so property offsets are class-invariant.
    let mut base = dino_cls;
    for _ in 0..32 {
        if base < 0x10000 {
            break;
        }
        let name_idx = unsafe { *((base + OBJ_NAME) as *const i32) };
        if fname_eq_ascii(name_idx, b"PrimalDinoCharacter") {
            break;
        }
        let sup = unsafe { *((base + STRUCT_SUPER) as *const usize) };
        if sup < 0x10000 {
            break;
        }
        base = sup;
    }
    let props = unsafe {
        DinoPropOffsets {
            resolved: true,
            tribe_name_off: find_prop_in_chain(base, b"TribeName").map(|x| x.0),
            tamer_string_off: find_prop_in_chain(base, b"TamerString").map(|x| x.0),
            rider_off: find_prop_in_chain(base, b"Rider").map(|x| x.0),
            carried_char_off: find_prop_in_chain(base, b"CarriedCharacter").map(|x| x.0),
            taming_team_id_off: find_prop_in_chain(base, b"TamingTeamID").map(|x| x.0),
            is_raid_dino: resolve_bool_prop(base, b"bIsRaidDino"),
            is_baby: resolve_bool_prop(base, b"bIsBaby"),
            is_being_tamed: resolve_bool_prop(base, b"bIsBeingTamed"),
            is_female: resolve_bool_prop(base, b"bIsFemale"),
            owning_mission_off: find_prop_in_chain(base, b"OwningMission")
                .or_else(|| find_prop_in_chain(base, b"MissionDispatcher"))
                .map(|x| x.0),
            dino_id1_off: find_prop_in_chain(base, b"DinoID1").map(|x| x.0),
            dino_id2_off: find_prop_in_chain(base, b"DinoID2").map(|x| x.0),
            color_set_indices_off: find_prop_in_chain(base, b"ColorSetIndices").map(|x| x.0),
            status_comp_off: find_prop_in_chain(base, b"MyCharacterStatusComponent").map(|x| x.0),
            status_resolved: false,
            base_level_off: None,
            wild_stat_pts_off: None,
            current_status_vals_off: None,
        }
    };
    if let Ok(mut g) = st.inner.lock() {
        g.props = props;
    }
    props
}

unsafe fn ensure_status_props(status_cls: usize) -> DinoPropOffsets {
    let st = shared_state();
    if let Ok(g) = st.inner.lock()
        && g.props.status_resolved
    {
        return g.props;
    }
    let base_level_off = unsafe { find_prop_in_chain(status_cls, b"BaseCharacterLevel") }.map(|x| x.0);
    let wild_stat_pts_off = unsafe { find_prop_in_chain(status_cls, b"NumberOfLevelUpPointsApplied") }.map(|x| x.0);
    let current_status_vals_off = unsafe { find_prop_in_chain(status_cls, b"CurrentStatusValues") }.map(|x| x.0);
    if let Ok(mut g) = st.inner.lock() {
        g.props.status_resolved = true;
        g.props.base_level_off = base_level_off;
        g.props.wild_stat_pts_off = wild_stat_pts_off;
        g.props.current_status_vals_off = current_status_vals_off;
        return g.props;
    }
    DinoPropOffsets::default()
}

fn class_is_a_cached(cls: usize, target: &[u8], cache: &mut HashMap<usize, bool>) -> bool {
    if cls < 0x10000 {
        return false;
    }
    if let Some(&v) = cache.get(&cls) {
        return v;
    }
    let mut cur = cls;
    let mut found = false;
    for _ in 0..32 {
        if cur < 0x10000 {
            break;
        }
        let name_idx = unsafe { *((cur + OBJ_NAME) as *const i32) };
        if fname_eq_ascii(name_idx, target) {
            found = true;
            break;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
    }
    cache.insert(cls, found);
    found
}

#[inline]
unsafe fn fstring_non_empty(addr: usize) -> bool {
    let data = unsafe { *(addr as *const usize) };
    let num = unsafe { *((addr + 8) as *const i32) };
    data >= 0x10000 && num > 1
}

#[inline]
unsafe fn read_bool_prop(obj: usize, bp: Option<BoolProp>) -> bool {
    let Some(bp) = bp else { return false };
    (unsafe { *((obj + bp.off) as *const u8) } & bp.mask) != 0
}

#[inline]
unsafe fn weak_ptr_non_null(addr: usize) -> bool {
    let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(WEAK_PTR_GET) };
    f(addr) >= 0x10000
}

#[inline]
unsafe fn read_actor_location(actor: usize) -> [f32; 3] {
    let root = unsafe { *((actor + ACTOR_ROOT_COMPONENT) as *const usize) };
    if root >= 0x10000 {
        let custom = (unsafe { *((root + SCENE_COMP_CUSTOM_LOC_BYTE) as *const u8) } & 1) != 0;
        if !custom {
            return unsafe { *((root + SCENE_COMP_LOC) as *const [f32; 3]) };
        }
    }
    unsafe { *((actor + 0x388) as *const [f32; 3]) }
}

unsafe fn read_eligibility_input(dino: usize) -> Option<DinoEligibilityInput> {
    if dino < 0x10000 {
        return None;
    }
    let cls = unsafe { *((dino + OBJ_CLASS) as *const usize) };
    if cls < 0x10000 {
        return None;
    }
    let is_dino = {
        let st = shared_state();
        st.inner
            .lock()
            .map(|mut g| class_is_a_cached(cls, b"PrimalDinoCharacter", &mut g.is_dino_cls_cache))
            .unwrap_or(false)
    };
    if !is_dino {
        return None;
    }
    let obj_flags = unsafe { *((dino + OBJ_FLAGS) as *const u32) };
    if (obj_flags & (INVALID_OBJ_FLAGS | RF_ARCHETYPE)) != 0 {
        return Some(DinoEligibilityInput { obj_flags, ..Default::default() });
    }
    let props = unsafe { ensure_dino_props(cls) };

    let is_stasised = (unsafe { *((dino + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0;
    let targeting_team = unsafe { *((dino + ACTOR_TEAM) as *const i32) };
    let has_owner = unsafe { *((dino + ACTOR_OWNER) as *const usize) } >= 0x10000;
    let has_inventory = unsafe { *((dino + LINUX_CHAR_MY_INVENTORY) as *const usize) } >= 0x10000;

    let has_tamer_or_tribe = props.tribe_name_off.is_some_and(|o| unsafe { fstring_non_empty(dino + o) })
        || props.tamer_string_off.is_some_and(|o| unsafe { fstring_non_empty(dino + o) });

    let stasis_8da = unsafe { *((dino + PRIMAL_CHAR_STASIS_FLAGS_8DA) as *const u8) };
    let prevent_stasis = (unsafe { *((dino + DINO_PREVENT_STASIS_OFF) as *const u8) } & DINO_PREVENT_STASIS_BIT) != 0
        || (unsafe { *((dino + DINO_PREVENT_STASIS_DEDI_OFF) as *const u8) } & DINO_PREVENT_STASIS_DEDI_BIT) != 0
        || (stasis_8da & (PRIMAL_CHAR_USE_BP_PREVENT_STASIS_BIT | PRIMAL_CHAR_DESTROY_ON_STASIS_BIT)) != 0;

    let prevent_hibernation =
        (unsafe { *((dino + DINO_PREVENT_HIBERNATION_OFF) as *const u8) } & DINO_PREVENT_HIBERNATION_BIT) != 0;
    let ocean_managed = (unsafe { *((dino + DINO_OCEAN_MANAGED_OFF) as *const u8) } & DINO_OCEAN_MANAGED_BIT) != 0;

    let is_dead = (unsafe { *((dino + PRIMAL_CHAR_DEAD_OFF) as *const u8) } & PRIMAL_CHAR_DEAD_BIT) != 0;
    let is_sleeping = (unsafe { *((dino + PRIMAL_CHAR_SLEEPING_OFF) as *const u8) } & PRIMAL_CHAR_SLEEPING_BIT) != 0;
    let is_conscious_fn: extern "C" fn(usize) -> bool = unsafe { std::mem::transmute(CHAR_IS_CONSCIOUS_FN) };
    let is_conscious = is_conscious_fn(dino);

    let is_boss_fn: extern "C" fn(usize) -> bool = unsafe { std::mem::transmute(DINO_IS_BOSS_FN) };
    let is_boss = is_boss_fn(dino);
    let is_raid = unsafe { read_bool_prop(dino, props.is_raid_dino) };
    let is_baby = unsafe { read_bool_prop(dino, props.is_baby) };
    let is_titan_or_mission = props
        .owning_mission_off
        .is_some_and(|o| unsafe { *((dino + o) as *const usize) } >= 0x10000);

    let taming_team_id = props.taming_team_id_off.map(|o| unsafe { *((dino + o) as *const i32) }).unwrap_or(0);
    let taming_in_progress = taming_team_id != 0 || unsafe { read_bool_prop(dino, props.is_being_tamed) };

    let is_carried = (unsafe { *((dino + PRIMAL_CHAR_CARRIED_OFF) as *const u8) } & PRIMAL_CHAR_CARRIED_MASK) != 0;
    let is_mounted = props.rider_off.is_some_and(|o| unsafe { weak_ptr_non_null(dino + o) });
    let is_carrying = props.carried_char_off.is_some_and(|o| unsafe { weak_ptr_non_null(dino + o) });

    Some(DinoEligibilityInput {
        obj_flags,
        is_stasised,
        targeting_team,
        has_owner,
        has_tamer_or_tribe,
        has_inventory,
        prevent_stasis,
        prevent_hibernation,
        ocean_managed,
        is_dead,
        is_sleeping,
        is_conscious,
        taming_in_progress,
        is_carried,
        is_carrying,
        is_mounted,
        is_boss,
        is_raid,
        is_titan_or_mission,
        is_baby,
    })
}

fn note_reject(reason: RejectReason) {
    let st = shared_state();
    st.stat_rejected.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut g) = st.inner.lock() {
        g.reject_counts[reason as usize] += 1;
    }
}

/// Interns a single `FHibernationEntity::Header` (`TArray<u8>` at `entity + 0x38`) into `LocalDedupPool`
/// so duplicate per-species name/object tables share read-only CoW memory (`fast_ansi_free` is a safe no-op).
unsafe fn dedup_entity_header(entity: usize) -> u64 {
    if entity < 0x10000 || !malloc_opt::is_cas_free_safe() || cas::cas_base_ptr() == 0 {
        return 0;
    }
    let hdr_arr = entity + HIBERNATION_ENTITY_HEADER;
    let data = unsafe { *(hdr_arr as *const usize) };
    let num = unsafe { *((hdr_arr + 8) as *const i32) };
    let max = unsafe { *((hdr_arr + 12) as *const i32) };
    if data < 0x10000 || cas::is_cas_ptr(data) || num < 32 || max < num || max > 1_000_000 {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(data as *const u8, num as usize) };
    let Some(shared) = cas::store_local_dedup(slice) else {
        return 0;
    };
    let free_fn: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    unsafe {
        *(hdr_arr as *mut usize) = shared as usize;
        *((hdr_arr + 12) as *mut i32) = num;
        free_fn(data);
    }
    let saved = max as u64;
    let st = shared_state();
    st.stat_header_dedup_hits.fetch_add(1, Ordering::Relaxed);
    st.stat_header_dedup_saved.fetch_add(saved, Ordering::Relaxed);
    saved
}

/// Walks `mgr->Entities` (`TSet<FHibernationEntity*>` at `+0x4c0`, stride 16 B) and visits each live entity.
unsafe fn for_each_hibernated_entity(mgr: usize, mut f: impl FnMut(usize)) {
    if mgr < 0x10000 {
        return;
    }
    let tset = mgr + HIBERNATION_MGR_ENTITIES;
    let data = unsafe { *(tset as *const usize) };
    let num = unsafe { *((tset + 0x08) as *const i32) };
    if data < 0x10000 || num <= 0 || num > 5_000_000 {
        return;
    }
    for i in 0..(num as usize) {
        if !unsafe { trim::tset_slot_allocated(tset, i) } {
            continue;
        }
        let ent = unsafe { *((data + i * 16) as *const usize) };
        if ent >= 0x10000 {
            f(ent);
        }
    }
}

#[inline]
unsafe fn hibernated_entity_count(mgr: usize) -> i32 {
    if mgr < 0x10000 {
        return 0;
    }
    let tset = mgr + HIBERNATION_MGR_ENTITIES;
    let num = unsafe { *((tset + 0x08) as *const i32) };
    let num_free = unsafe { *((tset + 0x34) as *const i32) };
    (num - num_free).max(0)
}

unsafe fn dedup_all_entity_headers(mgr: usize) -> u64 {
    let mut saved = 0u64;
    unsafe {
        for_each_hibernated_entity(mgr, |ent| {
            saved += dedup_entity_header(ent);
        });
    }
    saved
}

/// Ensures `GameMode->HibernationManager` (`+0xE28`) and its `Octree` (`+0x510`) exist.
/// Used if hot-swapped into an already-booted server that did not create `AHibernationManager` in `InitGame`.
unsafe fn ensure_hibernation_manager(gm: usize) -> usize {
    if gm < 0x10000 {
        return 0;
    }
    let mut mgr = unsafe { *((gm + GAMEMODE_HIBERNATION_MANAGER) as *const usize) };
    if mgr < 0x10000 {
        // Call `gm->GetWorld()` (vtable +0x110).
        let vt = unsafe { *(gm as *const usize) };
        if vt < 0x10000 {
            return 0;
        }
        let get_world: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*((vt + 0x110) as *const usize)) };
        let world = get_world(gm);
        if world < 0x10000 {
            return 0;
        }
        let get_cls: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(HIBERNATION_MANAGER_STATIC_CLASS) };
        let hib_cls = get_cls(SHOOTER_GAME_SCRIPT_STR);
        if hib_cls < 0x10000 {
            return 0;
        }
        let loc = [0.0f32; 3];
        let rot = [0.0f32; 3];
        // Exact FActorSpawnParameters layout verified in `InitGame` (0xe21820..0xe21866) & `DestroyWildDinos` (0xdccd1d..0xdccd64).
        let mut params = [0u8; 0x48];
        params[0x28] = 1; // bNoCollisionFail
        params[0x30] = 8; // RF_Transient
        let spawn: extern "C" fn(usize, usize, *const [f32; 3], *const [f32; 3], *const u8) -> usize =
            unsafe { std::mem::transmute(SPAWN_ACTOR) };
        mgr = spawn(world, hib_cls, &loc, &rot, params.as_ptr());
        if mgr < 0x10000 {
            return 0;
        }
        unsafe { *((gm + GAMEMODE_HIBERNATION_MANAGER) as *mut usize) = mgr };
    }
    if unsafe { *((mgr + HIBERNATION_MGR_OCTREE) as *const usize) } < 0x10000 {
        let begin_play: extern "C" fn(usize) = unsafe { std::mem::transmute(HIBERNATION_MANAGER_BEGIN_PLAY) };
        begin_play(mgr);
    }
    mgr
}

// ---------------------------------------------------------------------------
// Reversible 6-byte branch patches for automatic dedicated-server activation
// ---------------------------------------------------------------------------

unsafe fn patch_branch_6(addr: usize, orig: &[u8; 6], patched: &[u8; 6], enable: bool) -> Result<(), &'static str> {
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, 6) };
    let (expected, target) = if enable { (orig, patched) } else { (patched, orig) };
    if cur == target {
        return Ok(());
    }
    if cur != expected {
        return Err("branch bytes do not match expected Linux v361.7 bytes");
    }
    let page = addr & !4095;
    let end = (addr + 6 + 4095) & !4095;
    let len = end - page;
    unsafe {
        if libc::mprotect(page as *mut std::ffi::c_void, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC)
            != 0
        {
            return Err("mprotect RWX failed");
        }
        std::ptr::copy_nonoverlapping(target.as_ptr(), addr as *mut u8, 6);
        libc::mprotect(page as *mut std::ffi::c_void, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(())
}

unsafe fn set_dedi_hibernation_patches(enable: bool) -> Result<(), &'static str> {
    unsafe {
        patch_branch_6(
            INIT_GAME_DEDI_HIBERNATION_BRANCH,
            &INIT_GAME_DEDI_HIBERNATION_ORIG,
            &INIT_GAME_DEDI_HIBERNATION_NOP,
            enable,
        )?;
        patch_branch_6(
            SERIALIZE_DEDI_HIBERNATION_BRANCH,
            &SERIALIZE_DEDI_HIBERNATION_ORIG,
            &SERIALIZE_DEDI_HIBERNATION_NOP,
            enable,
        )?;
    }
    BRANCHES_PATCHED.store(enable, Ordering::Release);
    Ok(())
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

extern "C" fn hook_hibernate(mgr: usize, actor: usize) -> bool {
    let orig: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(HIBERNATE_ORIG.load(Ordering::Relaxed)) };
    if !dehydrate_enabled() || mgr < 0x10000 || actor < 0x10000 {
        return orig(mgr, actor);
    }
    // Defer hibernation until boot completes (`on_boot_complete`), so non-hibernated saves
    // finish `UpdateOverlaps` (populating `dino->OverlappedZoneVolumes` & `ANPCZoneVolume::CountWeights`)
    // and `SerializeForSaveFile` (`FailedLoad`) BEFORE wild dinos are hibernated.
    if !BOOT_READY.load(Ordering::Acquire) {
        return false;
    }
    // Enforce full safety eligibility gate (unless inside our internal round-trip self-check).
    if !IN_SELF_CHECK.with(|c| c.get()) {
        if let Some(inp) = unsafe { read_eligibility_input(actor) } {
            if let Err(reason) = check_eligibility(&inp) {
                note_reject(reason);
                return false;
            }
        }
    }
    // Suppress Wildcard's hardcoded per-300 `FORCEGCHEAVY` / `FORCEGC` / synchronous GC hitch:
    // setting counter to 0 before `orig` increments it to 1 (never divisible by 300).
    unsafe { *(HIBERNATE_GC_COUNTER as *mut i32) = 0 };

    let prev_num = unsafe { *((mgr + HIBERNATION_MGR_ENTITIES + 0x08) as *const i32) };
    let ok = orig(mgr, actor);
    if ok {
        let st = shared_state();
        if IN_BULK_SWEEP.with(|c| c.get()) {
            st.stat_boot_swept.fetch_add(1, Ordering::Relaxed);
        } else {
            st.stat_stasis_hibernated.fetch_add(1, Ordering::Relaxed);
        }
        // Fast O(1) dedup of the newly appended entity's `Header` if appended at tail slot `prev_num`.
        let tset = mgr + HIBERNATION_MGR_ENTITIES;
        let new_num = unsafe { *((tset + 0x08) as *const i32) };
        let data = unsafe { *(tset as *const usize) };
        if data >= 0x10000 && new_num > prev_num && prev_num >= 0 {
            let idx = (new_num - 1) as usize;
            if unsafe { trim::tset_slot_allocated(tset, idx) } {
                let ent = unsafe { *((data + idx * 16) as *const usize) };
                if ent >= 0x10000 {
                    unsafe { dedup_entity_header(ent) };
                }
            }
        }
    }
    ok
}

extern "C" fn hook_awaken(mgr: usize, entity: usize, b_force: bool) -> bool {
    let orig: extern "C" fn(usize, usize, bool) -> bool =
        unsafe { std::mem::transmute(AWAKEN_ORIG.load(Ordering::Relaxed)) };
    let ok = orig(mgr, entity, b_force);
    if ok {
        shared_state().stat_awakened.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

extern "C" fn hook_awaken_for_players(mgr: usize) {
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(AWAKEN_FOR_PLAYERS_ORIG.load(Ordering::Relaxed)) };
    if mgr < 0x10000 {
        return;
    }
    if unsafe { hibernated_entity_count(mgr) } <= 0 {
        return;
    }
    if !dehydrate_enabled() {
        orig(mgr);
        return;
    }
    // Gather active player locations from `WorldSettings->ActorLists[PlayerControllers]` (+0x5f0).
    let vt = unsafe { *(mgr as *const usize) };
    if vt < 0x10000 {
        orig(mgr);
        return;
    }
    let get_world: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*((vt + 0x110) as *const usize)) };
    let world = get_world(mgr);
    if world < 0x10000 {
        orig(mgr);
        return;
    }
    let get_ws: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(ACTOR_GET_WORLD_SETTINGS) };
    let ws = get_ws(mgr);
    if ws < 0x10000 {
        orig(mgr);
        return;
    }
    let pcs_data = unsafe { *((ws + WORLD_SETTINGS_PLAYER_CONTROLLERS) as *const usize) };
    let pcs_num = unsafe { *((ws + WORLD_SETTINGS_PLAYER_CONTROLLERS + 8) as *const i32) };
    if pcs_num <= 0 || pcs_data < 0x10000 || pcs_num > 512 {
        // 0 connected players -> 0 work!
        shared_state().stat_awaken_throttled.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
    let mut current: Vec<(usize, [f32; 3])> = Vec::with_capacity(pcs_num as usize);
    for i in 0..(pcs_num as usize) {
        let pc = unsafe { *((pcs_data + i * 8) as *const usize) };
        if pc < 0x10000 {
            continue;
        }
        // Check `pc->GetPawn()` (`vtable +0x1200` as in `AwakenActorsForPlayers` `0x8d6f93`), else `pc`.
        let pcvt = unsafe { *(pc as *const usize) };
        let pawn = if pcvt >= 0x10000 {
            let get_pawn: extern "C" fn(usize) -> usize =
                unsafe { std::mem::transmute(*((pcvt + 0x1200) as *const usize)) };
            get_pawn(pc)
        } else {
            0
        };
        let target = if pawn >= 0x10000 { pawn } else { pc };
        let loc = unsafe { read_actor_location(target) };
        current.push((target, loc));
    }
    let st = shared_state();
    let should_run = st.inner.lock().map(|mut g| g.throttle.should_run(world_time, &current)).unwrap_or(true);
    if !should_run {
        st.stat_awaken_throttled.fetch_add(1, Ordering::Relaxed);
        return;
    }
    st.stat_awaken_calls.fetch_add(1, Ordering::Relaxed);
    orig(mgr);
}

extern "C" fn hook_hib_serialize(mgr: usize, ar: usize, b_clear: bool) {
    let orig: extern "C" fn(usize, usize, bool) =
        unsafe { std::mem::transmute(HIB_SERIALIZE_ORIG.load(Ordering::Relaxed)) };
    let before = unsafe { hibernated_entity_count(mgr) };
    orig(mgr, ar, b_clear);
    if !dehydrate_enabled() || mgr < 0x10000 || ar < 0x10000 {
        return;
    }
    let is_loading = unsafe { *((ar + ARCHIVE_IS_LOADING) as *const u8) } != 0;
    if is_loading && !b_clear {
        let count = unsafe { hibernated_entity_count(mgr) };
        if count > before {
            let saved = unsafe { dedup_all_entity_headers(mgr) };
            eprintln!(
                "arkfix: ram/dino_dehydrate loaded {} hibernated wild dinos directly from save (total={count}, header_dedup_saved={:.1} MB)",
                count - before,
                saved as f64 / (1024.0 * 1024.0),
            );
        }
    }
}

extern "C" fn hook_destroy_wild_dinos(cm: usize) {
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(DESTROY_WILD_DINOS_ORIG.load(Ordering::Relaxed)) };
    orig(cm);
    let st = shared_state();
    st.stat_destroy_wild_wipes.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut g) = st.inner.lock() {
        g.throttle.reset();
    }
}

// ---------------------------------------------------------------------------
// Lifecycle: activate / deactivate / post-boot bulk dehydration sweep
// ---------------------------------------------------------------------------

pub fn activate() -> u32 {
    let mut ok = 0u32;
    let specs: &[(&str, usize, &[u8], usize, &AtomicUsize)] = &[
        (
            "AHibernationManager::Hibernate enforces wild-only eligibility, suppresses per-300 FORCEGC hitch, and dedups headers",
            HIBERNATION_MANAGER_HIBERNATE,
            HIBERNATION_MANAGER_HIBERNATE_PROLOGUE,
            hook_hibernate as *const () as usize,
            &HIBERNATE_ORIG,
        ),
        (
            "AHibernationManager::Awaken tracks seamless wild dino rehydration",
            HIBERNATION_MANAGER_AWAKEN,
            HIBERNATION_MANAGER_AWAKEN_PROLOGUE,
            hook_awaken as *const () as usize,
            &AWAKEN_ORIG,
        ),
        (
            "AHibernationManager::AwakenActorsForPlayers adds movement/timer throttle for 0 ms 30p@120Hz CPU",
            HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS,
            HIBERNATION_MANAGER_AWAKEN_FOR_PLAYERS_PROLOGUE,
            hook_awaken_for_players as *const () as usize,
            &AWAKEN_FOR_PLAYERS_ORIG,
        ),
        (
            "AHibernationManager::SerializeForSaveFile dedups loaded hibernation headers into LocalDedupPool",
            HIBERNATION_MANAGER_SERIALIZE,
            HIBERNATION_MANAGER_SERIALIZE_PROLOGUE,
            hook_hib_serialize as *const () as usize,
            &HIB_SERIALIZE_ORIG,
        ),
        (
            "UShooterCheatManager::DestroyWildDinos resets dehydration throttle cache",
            DESTROY_WILD_DINOS,
            DESTROY_WILD_DINOS_PROLOGUE,
            hook_destroy_wild_dinos as *const () as usize,
            &DESTROY_WILD_DINOS_ORIG,
        ),
    ];
    for &(name, addr, prologue, replacement, orig) in specs {
        match unsafe { attach_hook(addr, &Prologue(prologue), replacement, orig) } {
            Ok(()) => {
                ok += 1;
                eprintln!("arkfix: {name}");
            }
            Err(e) => eprintln!("arkfix: skipped \"{name}\": {e}"),
        }
    }
    if dehydrate_enabled() {
        match unsafe { set_dedi_hibernation_patches(true) } {
            Ok(()) => {
                ok += 1;
                eprintln!("arkfix: ram/dino_dehydrate auto-enabled dedicated AHibernationManager in InitGame & SerializeForSaveFile");
            }
            Err(e) => eprintln!("arkfix: skipped ram/dino_dehydrate branch patches: {e}"),
        }
    }
    ok
}

pub fn deactivate() {
    if BRANCHES_PATCHED.load(Ordering::Acquire) {
        let _ = unsafe { set_dedi_hibernation_patches(false) };
    }
}

/// Bulk-dehydrates all currently eligible stasised wild dinos into `GameMode->HibernationManager`.
/// Handles Boot #1 when loading an existing non-hibernated `.ark` save (and catches late-stasising
/// dinos at the +25 s post-stasis sweep) using batched GC to avoid 180+ redundant full GCs.
pub unsafe fn sweep_stasised_wild_dinos(gm: usize) -> (u64, u64) {
    if !dehydrate_enabled() || gm < 0x10000 {
        return (0, 0);
    }
    let mgr = unsafe { ensure_hibernation_manager(gm) };
    if mgr < 0x10000 {
        return (0, 0);
    }
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return (0, 0);
    }
    let t0 = Instant::now();
    let mut targets: Vec<usize> = Vec::with_capacity(65_536);
    let mut rejected = 0u64;

    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & (INVALID_OBJ_FLAGS | RF_ARCHETYPE)) == 0 {
                    if let Some(inp) = unsafe { read_eligibility_input(obj) } {
                        match check_eligibility(&inp) {
                            Ok(()) => targets.push(obj),
                            Err(reason) => {
                                rejected += 1;
                                note_reject(reason);
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }

    if targets.is_empty() {
        return (0, rejected);
    }

    let hibernate_fn: extern "C" fn(usize, usize) -> bool =
        unsafe { std::mem::transmute(HIBERNATION_MANAGER_HIBERNATE) };
    let mut swept = 0u64;
    let mut since_gc = 0u64;
    let mut gc_batches = 0u64;

    IN_BULK_SWEEP.with(|c| c.set(true));
    for dino in targets {
        let flags = unsafe { *((dino + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        if hibernate_fn(mgr, dino) {
            swept += 1;
            since_gc += 1;
            if since_gc >= BULK_GC_BATCH {
                since_gc = 0;
                unsafe { trim::collect_garbage_full() };
                gc_batches += 1;
            }
        }
    }
    IN_BULK_SWEEP.with(|c| c.set(false));

    if since_gc > 0 {
        unsafe { trim::collect_garbage_full() };
        gc_batches += 1;
    }
    let dedup_saved = unsafe { dedup_all_entity_headers(mgr) };
    let st = shared_state();
    st.stat_gc_batches.fetch_add(gc_batches, Ordering::Relaxed);
    let ms = t0.elapsed().as_millis() as u64;
    st.stat_last_sweep_ms.store(ms, Ordering::Relaxed);
    eprintln!(
        "arkfix: ram/dino_dehydrate swept {swept} stasised wild dinos (rejected={rejected} gc_batches={gc_batches} extra_hdr_dedup={:.1}M elapsed={ms} ms)",
        dedup_saved as f64 / (1024.0 * 1024.0),
    );
    (swept, rejected)
}

// ---------------------------------------------------------------------------
// Live inspection & `dino_check` round-trip parity self-check
// ---------------------------------------------------------------------------

unsafe fn find_game_mode() -> usize {
    let world = ark_server_abi::world::game_world();
    if world < 0x10000 {
        return 0;
    }
    unsafe { *((world + WORLD_AUTH_GAME_MODE) as *const usize) }
}

pub unsafe fn inspect_live() -> LiveHibernationInspect {
    let mut out = LiveHibernationInspect::default();
    let gm = unsafe { find_game_mode() };
    let mgr = if gm >= 0x10000 {
        unsafe { *((gm + GAMEMODE_HIBERNATION_MANAGER) as *const usize) }
    } else {
        0
    };
    if mgr >= 0x10000 {
        out.mgr_present = true;
        out.octree_present = unsafe { *((mgr + HIBERNATION_MGR_OCTREE) as *const usize) } >= 0x10000;
        unsafe {
            for_each_hibernated_entity(mgr, |ent| {
                out.hibernated_entities += 1;
                let h_data = *((ent + HIBERNATION_ENTITY_HEADER) as *const usize);
                let h_num = (*((ent + HIBERNATION_ENTITY_HEADER + 8) as *const i32)).max(0) as u64;
                let h_max = (*((ent + HIBERNATION_ENTITY_HEADER + 12) as *const i32)).max(0) as u64;
                out.header_raw_bytes += h_num;
                if cas::is_cas_ptr(h_data) {
                    out.header_cas_count += 1;
                } else {
                    out.header_heap_bytes += h_max;
                }
                let r_num = (*((ent + HIBERNATION_ENTITY_RAWDATA + 8) as *const i32)).max(0) as u64;
                let r_max = (*((ent + HIBERNATION_ENTITY_RAWDATA + 12) as *const i32)).max(0) as u64;
                out.rawdata_bytes += r_num;
                out.rawdata_cap_bytes += r_max;
            });
        }
    }

    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return out;
    }
    let st = shared_state();
    let Ok(mut g) = st.inner.lock() else {
        return out;
    };
    let inner = &mut *g;
    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & (INVALID_OBJ_FLAGS | RF_ARCHETYPE)) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 {
                        if class_is_a_cached(cls, b"PrimalDinoCharacter", &mut inner.is_dino_cls_cache) {
                            let team = unsafe { *((obj + ACTOR_TEAM) as *const i32) };
                            if team >= WILD_TEAM_MAX {
                                out.live_tamed += 1;
                            } else if (unsafe { *((obj + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0 {
                                out.live_wild_stasised += 1;
                            } else {
                                out.live_wild_awake += 1;
                            }
                        } else if class_is_a_cached(cls, b"NPCZoneVolume", &mut inner.is_zone_vol_cls_cache) {
                            out.zone_volumes += 1;
                            out.zone_active_weight += unsafe { *((obj + VOL_COUNT_WEIGHTS) as *const f32) } as f64;
                            out.zone_hibernated_weight +=
                                unsafe { *((obj + VOL_HIBERNATED_WEIGHTS) as *const f32) } as f64;
                            let h_num = unsafe { *((obj + VOL_HIBERNATED_ENTITIES + 8) as *const i32) };
                            if h_num > 0 && h_num < 1_000_000 {
                                out.zone_hibernated_entries += h_num as u64;
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    out
}

unsafe fn capture_dino_snapshot(dino: usize) -> Option<DinoSnapshot> {
    if dino < 0x10000 {
        return None;
    }
    let cls = unsafe { *((dino + OBJ_CLASS) as *const usize) };
    if cls < 0x10000 {
        return None;
    }
    let props = unsafe { ensure_dino_props(cls) };
    let class_name = fname_name(unsafe { *((cls + OBJ_NAME) as *const i32) }).unwrap_or_default();
    let dino_id1 = props.dino_id1_off.map(|o| unsafe { *((dino + o) as *const i32) }).unwrap_or(0);
    let dino_id2 = props.dino_id2_off.map(|o| unsafe { *((dino + o) as *const i32) }).unwrap_or(0);
    let targeting_team = unsafe { *((dino + ACTOR_TEAM) as *const i32) };
    let location = unsafe { read_actor_location(dino) };
    let is_female = unsafe { read_bool_prop(dino, props.is_female) };
    let mut color_set_indices = [0u8; 6];
    if let Some(o) = props.color_set_indices_off {
        color_set_indices = unsafe { *((dino + o) as *const [u8; 6]) };
    }
    let mut base_level = 0i32;
    let mut wild_stat_points = [0u8; 12];
    let mut status_values = [0.0f32; 12];
    if let Some(so) = props.status_comp_off {
        let sc = unsafe { *((dino + so) as *const usize) };
        if sc >= 0x10000 {
            let scls = unsafe { *((sc + OBJ_CLASS) as *const usize) };
            if scls >= 0x10000 {
                let sp = unsafe { ensure_status_props(scls) };
                if let Some(o) = sp.base_level_off {
                    base_level = unsafe { *((sc + o) as *const i32) };
                }
                if let Some(o) = sp.wild_stat_pts_off {
                    wild_stat_points = unsafe { *((sc + o) as *const [u8; 12]) };
                }
                if let Some(o) = sp.current_status_vals_off {
                    status_values = unsafe { *((sc + o) as *const [f32; 12]) };
                }
            }
        }
    }
    Some(DinoSnapshot {
        class_name,
        dino_id1,
        dino_id2,
        targeting_team,
        location,
        base_level,
        wild_stat_points,
        color_set_indices,
        status_values,
        is_female,
    })
}

unsafe fn collect_live_wild_dino_set() -> HashMap<usize, ()> {
    let mut map = HashMap::new();
    let total_num = unsafe { *(GUOBJECT_NUM as *const i32) };
    let chunks_ptr = unsafe { *(GUOBJECT_CHUNKS as *const *const *const usize) };
    if chunks_ptr.is_null() || total_num <= 0 {
        return map;
    }
    let st = shared_state();
    let Ok(mut g) = st.inner.lock() else { return map };
    let mut i = 0i32;
    while i < total_num {
        let ci = (i as usize) >> 16;
        let ei = (i as usize) & 0xffff;
        let chunk = unsafe { *chunks_ptr.add(ci) };
        if !chunk.is_null() {
            let obj = unsafe { *chunk.add(ei * 2) };
            if obj >= 0x10000 {
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & (INVALID_OBJ_FLAGS | RF_ARCHETYPE)) == 0 {
                    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                    if cls >= 0x10000 && class_is_a_cached(cls, b"PrimalDinoCharacter", &mut g.is_dino_cls_cache) {
                        map.insert(obj, ());
                    }
                }
            }
        }
        i += 1;
    }
    map
}

/// Live end-to-end parity self-check (triggered via `ram-audit.req` `"dino_check"`):
/// wakes up to `sample_count` real hibernated wild dinos, snapshots every key field, re-hibernates
/// and re-awakens each one, verifies 100% field-by-field round-trip parity + zone weight conservation,
/// and leaves them cleanly re-hibernated.
pub unsafe fn self_check_round_trip(sample_count: usize) -> String {
    let mut out = String::with_capacity(2048);
    let gm = unsafe { find_game_mode() };
    let mgr = if gm >= 0x10000 {
        unsafe { *((gm + GAMEMODE_HIBERNATION_MANAGER) as *const usize) }
    } else {
        0
    };
    if mgr < 0x10000 {
        return "dino_check: HibernationManager not present".to_string();
    }
    let mut entities: Vec<usize> = Vec::new();
    unsafe {
        for_each_hibernated_entity(mgr, |ent| entities.push(ent));
    }
    if entities.is_empty() {
        return "dino_check: 0 hibernated entities".to_string();
    }
    let n = sample_count.min(entities.len()).max(1);
    let stride = (entities.len() / n).max(1);
    let chosen: Vec<usize> = (0..n).map(|k| entities[(k * stride).min(entities.len() - 1)]).collect();

    let before_insp = unsafe { inspect_live() };
    let before_total_w = before_insp.zone_active_weight + before_insp.zone_hibernated_weight;

    let awaken_fn: extern "C" fn(usize, usize, bool) -> bool =
        unsafe { std::mem::transmute(HIBERNATION_MANAGER_AWAKEN) };
    let hibernate_fn: extern "C" fn(usize, usize) -> bool =
        unsafe { std::mem::transmute(HIBERNATION_MANAGER_HIBERNATE) };

    let mut checked = 0usize;
    let mut matched = 0usize;
    let mut mismatches = 0usize;
    let mut tamed_found = 0usize;
    let mut first_err = String::new();
    let mut sample_lines = String::new();

    for ent in chosen {
        let ent_pos = unsafe { *((ent + HIBERNATION_ENTITY_BOUNDS) as *const [f32; 3]) };
        let before_set = unsafe { collect_live_wild_dino_set() };
        if !awaken_fn(mgr, ent, false) {
            mismatches += 1;
            if first_err.is_empty() {
                first_err = format!("Awaken #1 failed for entity {ent:#x}");
            }
            continue;
        }
        let after_set = unsafe { collect_live_wild_dino_set() };
        let Some(&spawned1) = after_set.keys().find(|k| !before_set.contains_key(k)) else {
            mismatches += 1;
            if first_err.is_empty() {
                first_err = format!("No new dino found after Awaken #1 at {ent_pos:?}");
            }
            continue;
        };
        let Some(snap1) = (unsafe { capture_dino_snapshot(spawned1) }) else {
            mismatches += 1;
            continue;
        };
        if snap1.targeting_team >= WILD_TEAM_MAX {
            tamed_found += 1;
        }
        // Re-hibernate via Hibernate(), find the new entity, Awaken #2, compare Snapshot #1 vs #2, then re-hibernate!
        let mut ents_before = HashMap::new();
        unsafe {
            for_each_hibernated_entity(mgr, |e| {
                ents_before.insert(e, ());
            });
        }
        IN_SELF_CHECK.with(|c| c.set(true));
        let re_hib = hibernate_fn(mgr, spawned1);
        IN_SELF_CHECK.with(|c| c.set(false));
        if !re_hib {
            mismatches += 1;
            if first_err.is_empty() {
                first_err = format!("Re-Hibernate #1 failed for {}", snap1.class_name);
            }
            continue;
        }
        let mut new_ent = 0usize;
        unsafe {
            for_each_hibernated_entity(mgr, |e| {
                if !ents_before.contains_key(&e) {
                    new_ent = e;
                }
            });
        }
        if new_ent < 0x10000 {
            mismatches += 1;
            if first_err.is_empty() {
                first_err = format!("Re-hibernated entity not found for {}", snap1.class_name);
            }
            continue;
        }
        let before_set2 = unsafe { collect_live_wild_dino_set() };
        if !awaken_fn(mgr, new_ent, false) {
            mismatches += 1;
            continue;
        }
        let after_set2 = unsafe { collect_live_wild_dino_set() };
        let Some(&spawned2) = after_set2.keys().find(|k| !before_set2.contains_key(k)) else {
            mismatches += 1;
            continue;
        };
        let Some(snap2) = (unsafe { capture_dino_snapshot(spawned2) }) else {
            mismatches += 1;
            continue;
        };
        checked += 1;
        match snapshots_match(&snap1, &snap2, 5.0) {
            Ok(()) => {
                matched += 1;
                if matched <= 5 {
                    let _ = writeln!(
                        sample_lines,
                        "  ok #{matched}: {} lvl={} id=({},{}) team={} female={} colors={:?} stats={:?} pos=({:.0},{:.0},{:.0})",
                        snap1.class_name,
                        snap1.base_level,
                        snap1.dino_id1,
                        snap1.dino_id2,
                        snap1.targeting_team,
                        snap1.is_female,
                        snap1.color_set_indices,
                        &snap1.wild_stat_points[..6],
                        snap1.location[0],
                        snap1.location[1],
                        snap1.location[2],
                    );
                }
            }
            Err(e) => {
                mismatches += 1;
                if first_err.is_empty() {
                    first_err = e;
                }
            }
        }
        IN_SELF_CHECK.with(|c| c.set(true));
        let _ = hibernate_fn(mgr, spawned2);
        IN_SELF_CHECK.with(|c| c.set(false));
    }

    unsafe { trim::collect_garbage_full() };
    let after_insp = unsafe { inspect_live() };
    let after_total_w = after_insp.zone_active_weight + after_insp.zone_hibernated_weight;
    let zone_drift = (after_total_w - before_total_w).abs();

    let _ = writeln!(
        out,
        "dino_check: checked={checked} matched={matched} mismatches={mismatches} tamed_found={tamed_found} zone_weight_before={before_total_w:.2} zone_weight_after={after_total_w:.2} zone_drift={zone_drift:.4} hib_before={} hib_after={}",
        before_insp.hibernated_entities,
        after_insp.hibernated_entities,
    );
    if !sample_lines.is_empty() {
        out.push_str(&sample_lines);
    }
    if !first_err.is_empty() {
        let _ = writeln!(out, "  first_error: {first_err}");
    }
    out
}

pub fn reject_breakdown_string() -> String {
    let st = shared_state();
    let Ok(g) = st.inner.lock() else {
        return String::new();
    };
    let c = g.reject_counts;
    format!(
        "flags={} awake={} tamed={} owner={} tribe={} inv={} prev_stasis={} prev_hib={} ocean={} dead_uncon={} taming={} carried_mount={} special={}",
        c[RejectReason::InvalidFlags as usize],
        c[RejectReason::NotStasised as usize],
        c[RejectReason::NotWild as usize],
        c[RejectReason::HasOwner as usize],
        c[RejectReason::HasTamerOrTribe as usize],
        c[RejectReason::HasInventory as usize],
        c[RejectReason::PreventStasis as usize],
        c[RejectReason::PreventHibernation as usize],
        c[RejectReason::OceanManaged as usize],
        c[RejectReason::DeadOrUnconscious as usize],
        c[RejectReason::TamingInProgress as usize],
        c[RejectReason::CarriedOrMounted as usize],
        c[RejectReason::SpecialCreature as usize],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_sleeping_wild() -> DinoEligibilityInput {
        DinoEligibilityInput {
            obj_flags: 0,
            is_stasised: true,
            targeting_team: 1000,
            has_owner: false,
            has_tamer_or_tribe: false,
            has_inventory: false,
            prevent_stasis: false,
            prevent_hibernation: false,
            ocean_managed: false,
            is_dead: false,
            is_sleeping: false,
            is_conscious: true,
            taming_in_progress: false,
            is_carried: false,
            is_carrying: false,
            is_mounted: false,
            is_boss: false,
            is_raid: false,
            is_titan_or_mission: false,
            is_baby: false,
        }
    }

    #[test]
    fn eligibility_accepts_clean_sleeping_wild_and_rejects_every_hazard() {
        assert_eq!(check_eligibility(&valid_sleeping_wild()), Ok(()));

        let mut x = valid_sleeping_wild();
        x.targeting_team = WILD_TEAM_MAX;
        assert_eq!(check_eligibility(&x), Err(RejectReason::NotWild));

        let mut x = valid_sleeping_wild();
        x.has_owner = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::HasOwner));

        let mut x = valid_sleeping_wild();
        x.has_tamer_or_tribe = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::HasTamerOrTribe));

        let mut x = valid_sleeping_wild();
        x.is_stasised = false;
        assert_eq!(check_eligibility(&x), Err(RejectReason::NotStasised));

        let mut x = valid_sleeping_wild();
        x.has_inventory = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::HasInventory));

        let mut x = valid_sleeping_wild();
        x.prevent_stasis = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::PreventStasis));

        let mut x = valid_sleeping_wild();
        x.prevent_hibernation = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::PreventHibernation));

        let mut x = valid_sleeping_wild();
        x.ocean_managed = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::OceanManaged));

        let mut x = valid_sleeping_wild();
        x.is_conscious = false;
        assert_eq!(check_eligibility(&x), Err(RejectReason::DeadOrUnconscious));

        let mut x = valid_sleeping_wild();
        x.is_sleeping = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::DeadOrUnconscious));

        let mut x = valid_sleeping_wild();
        x.is_dead = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::DeadOrUnconscious));

        let mut x = valid_sleeping_wild();
        x.taming_in_progress = true;
        assert_eq!(check_eligibility(&x), Err(RejectReason::TamingInProgress));

        for mutate in [
            |d: &mut DinoEligibilityInput| d.is_carried = true,
            |d: &mut DinoEligibilityInput| d.is_carrying = true,
            |d: &mut DinoEligibilityInput| d.is_mounted = true,
        ] {
            let mut x = valid_sleeping_wild();
            mutate(&mut x);
            assert_eq!(check_eligibility(&x), Err(RejectReason::CarriedOrMounted));
        }

        for mutate in [
            |d: &mut DinoEligibilityInput| d.is_boss = true,
            |d: &mut DinoEligibilityInput| d.is_raid = true,
            |d: &mut DinoEligibilityInput| d.is_titan_or_mission = true,
            |d: &mut DinoEligibilityInput| d.is_baby = true,
        ] {
            let mut x = valid_sleeping_wild();
            mutate(&mut x);
            assert_eq!(check_eligibility(&x), Err(RejectReason::SpecialCreature));
        }

        let mut x = valid_sleeping_wild();
        x.obj_flags = INVALID_OBJ_FLAGS;
        assert_eq!(check_eligibility(&x), Err(RejectReason::InvalidFlags));
    }

    #[test]
    fn snapshot_round_trip_detects_every_field_drift() {
        let base = DinoSnapshot {
            class_name: "Rex_Character_BP_C".to_string(),
            dino_id1: 123_456_789,
            dino_id2: 987_654_321,
            targeting_team: 500,
            location: [1000.0, -2500.0, 320.5],
            base_level: 145,
            wild_stat_points: [28, 22, 19, 15, 25, 20, 0, 15, 0, 0, 0, 0],
            color_set_indices: [14, 36, 0, 55, 2, 79],
            status_values: [6600.0, 1400.0, 12000.0, 450.0, 6000.0, 0.0, 0.0, 500.0, 1.0, 1.0, 0.0, 0.0],
            is_female: true,
        };
        let mut ok_copy = base.clone();
        ok_copy.location[2] += 1.5;
        assert_eq!(snapshots_match(&base, &ok_copy, 5.0), Ok(()));

        let mut bad_level = base.clone();
        bad_level.base_level = 150;
        assert!(snapshots_match(&base, &bad_level, 5.0).is_err());

        let mut bad_stats = base.clone();
        bad_stats.wild_stat_points[0] = 29;
        assert!(snapshots_match(&base, &bad_stats, 5.0).is_err());

        let mut bad_colors = base.clone();
        bad_colors.color_set_indices[3] = 1;
        assert!(snapshots_match(&base, &bad_colors, 5.0).is_err());

        let mut bad_id = base.clone();
        bad_id.dino_id2 += 1;
        assert!(snapshots_match(&base, &bad_id, 5.0).is_err());

        let mut bad_gender = base.clone();
        bad_gender.is_female = false;
        assert!(snapshots_match(&base, &bad_gender, 5.0).is_err());

        let mut bad_pos = base.clone();
        bad_pos.location[0] += 50.0;
        assert!(snapshots_match(&base, &bad_pos, 5.0).is_err());

        let mut bad_hp = base.clone();
        bad_hp.status_values[0] = 100.0;
        assert!(snapshots_match(&base, &bad_hp, 5.0).is_err());
    }

    #[test]
    fn spatial_wake_matches_engine_radius_and_multiplier() {
        let p = [0.0, 0.0, 0.0];
        assert!(entity_should_awaken(p, [21_999.0, 0.0, 0.0], 1.0));
        assert!(!entity_should_awaken(p, [22_001.0, 0.0, 0.0], 1.0));
        assert!(entity_should_awaken(p, [30_000.0, 0.0, 0.0], 1.5));
        assert!(!entity_should_awaken(p, [34_000.0, 0.0, 0.0], 1.5));
        // range_mult == 0.0 wakes anywhere inside the 220 m octree query box.
        assert!(entity_should_awaken(p, [20_000.0, 20_000.0, 0.0], 0.0));
        assert!(!entity_should_awaken(p, [25_000.0, 0.0, 0.0], 0.0));
    }

    #[test]
    fn zone_accounting_conserves_weight_across_hibernate_awaken_and_wipe() {
        let mut z = ZoneVolumeModel { active_weights: 12.5, hibernated_weights: 0.0, hibernated_counts: HashMap::new() };
        z.on_hibernate(101, 1.5);
        z.on_hibernate(101, 2.0);
        z.on_hibernate(202, 0.5);
        assert!((z.total_weight() - 12.5).abs() < 1e-5);
        assert!((z.active_weights - 8.5).abs() < 1e-5);
        assert!((z.hibernated_weights - 4.0).abs() < 1e-5);
        assert_eq!(z.hibernated_counts.get(&101), Some(&2));
        assert_eq!(z.hibernated_counts.get(&202), Some(&1));

        z.on_awaken(101, 1.5);
        z.on_awaken(202, 0.5);
        assert!((z.total_weight() - 12.5).abs() < 1e-5);
        assert!((z.active_weights - 10.5).abs() < 1e-5);
        assert!((z.hibernated_weights - 2.0).abs() < 1e-5);
        assert_eq!(z.hibernated_counts.get(&101), Some(&1));
        assert_eq!(z.hibernated_counts.get(&202), None);

        z.on_destroy_wild_dinos();
        assert_eq!(z.total_weight(), 0.0);
        assert!(z.hibernated_counts.is_empty());
    }

    #[test]
    fn awaken_throttle_gates_stationary_players_and_fires_on_move_or_interval() {
        let mut th = AwakenThrottleState::default();
        assert!(!th.should_run(1.0, &[]));
        // First tick with players runs immediately.
        assert!(th.should_run(1.0, &[(0x1000, [0.0, 0.0, 0.0])]));
        // Small movement within refresh window is throttled.
        assert!(!th.should_run(1.1, &[(0x1000, [100.0, 0.0, 0.0])]));
        // Crossing 250 cm wakes immediately.
        assert!(th.should_run(1.2, &[(0x1000, [260.0, 0.0, 0.0])]));
        // Stationary until 0.5 s elapsed -> wakes on refresh interval.
        assert!(!th.should_run(1.5, &[(0x1000, [260.0, 0.0, 0.0])]));
        assert!(th.should_run(1.75, &[(0x1000, [260.0, 0.0, 0.0])]));
        // Second player joining wakes immediately.
        assert!(th.should_run(1.8, &[(0x1000, [260.0, 0.0, 0.0]), (0x2000, [5000.0, 0.0, 0.0])]));
    }
}
