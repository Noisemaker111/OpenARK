// wave11_ram.rs — Wave 11 (default ON; `ASA_WAVE11=0` opts out): hibernate the ~2,000 always-live
//   `bDirectlyLinkDinoCount` cave/water dinos through native `AHibernationManager` to keep empty
//   servers below 1.00 GiB private RAM on both cold and warm boot, keeping `DirectLinkDinoCount`
//   exact across spawn (`0x05A27537` gate + `0x05A15A50`), wake (`0x05A11FA0`), stasis
//   (`0x05AB63A0`, opt-in `ASA_WAVE11_STASIS=1`), and warm resync (`0x05539620`).
//   Preserves stock direct-link dino class loads during cold population for `IsNPCSpawnEntryAllowed`,
//   then clears their `RootSet` pin (`0x01562C70`) as startup settles so UE5's post-spawn GC reclaims
//   the temporary cold-boot class closure (~15.4k UObjects / ~50 MiB Private RAM).
//   See `docs/SERVER_WAVE11_RAM_PROOF.md` for the parity and memory measurements.
//   `ASA_WAVE11=0` closes the spawn gate while preserving save-compat wake/resync accounting.
//   `ASA_WAVE11_CENSUS=<file>` dumps a per-spawner/per-species census.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use asa_abi::{funcs, globals, hooks, json_escape, layout, HostApi};
use asa_sdk::classes::{NPCZoneManager, PrimalDinoCharacter, ShooterGameMode};

use crate::mem_fixes::is_range_readable;
use crate::uobject_census::resolve_fname;
use crate::{host, log};

// Compile-time parity checks against verified UE 5.8.3 disassembly.
const _: () = assert!(NPCZoneManager::B_NPC_PREVENT_SAVING == 0x0587);
const _: () = assert!(NPCZoneManager::B_FORCE_PREVENT_HIBERNATION == 0x0589);
const _: () = assert!(NPCZoneManager::B_DIRECTLY_LINK_DINO_COUNT == 0x05EC);
const _: () = assert!(NPCZoneManager::DIRECT_LINK_DINO_COUNT == 0x0638);
const _: () = assert!(NPCZoneManager::B_IS_CAVE_MANAGER == 0x063C);
const _: () = assert!(NPCZoneManager::DIRECT_LINKED_DINOS == 0x0668);
const _: () = assert!(NPCZoneManager::B_IS_PATROL_MANAGER == 0x06C8);
const _: () = assert!(NPCZoneManager::B_IS_PATROL_MANAGER_MASK == 0x01);
const _: () = assert!(PrimalDinoCharacter::TARGETING_TEAM == 0x01A8);
const _: () = assert!(PrimalDinoCharacter::B_IS_MAP_ACTOR == 0x01E3);
const _: () = assert!(PrimalDinoCharacter::B_HIBERNATE_CHANGE == 0x01E5);
const _: () = assert!(PrimalDinoCharacter::MY_INVENTORY_COMPONENT == 0x1380);
const _: () = assert!(PrimalDinoCharacter::DIRECT_LINK_NPC_ZONE_MANAGER == 0x2520);
const _: () = assert!(PrimalDinoCharacter::B_INCREMENTED_ZONE_MANAGER_DIRECT_LINK == 0x2AC0);
const _: () = assert!(PrimalDinoCharacter::B_INCREMENTED_ZONE_MANAGER_DIRECT_LINK_MASK == 0x80);
const _: () = assert!(PrimalDinoCharacter::B_PREVENT_HIBERNATION == 0x2AC5);
const _: () = assert!(PrimalDinoCharacter::B_IS_OCEAN_MANAGER_DINO == 0x2ACB);
const _: () = assert!(ShooterGameMode::HIBERNATION_MANAGER == 0x1268);

// Verified UE 5.8.3 non-UPROPERTY engine layout offsets.
const ITEMS_PER_CHUNK: usize = 65_536;
const UOBJECT_ITEM_SIZE: usize = 0x18;
const UOBJECT_FLAGS_OFF: usize = 0x08;
const UOBJECT_INTERNAL_INDEX_OFF: usize = 0x0C;
const UOBJECT_CLASS_OFF: usize = 0x10;
const E_INTERNAL_OBJECT_FLAGS_ROOT_SET: i32 = 0x4000_0000;
const UOBJECT_NAME_COMP_OFF: usize = 0x18;
const UOBJECT_NAME_NUM_OFF: usize = 0x1C;
const UOBJECT_OUTER_OFF: usize = 0x20;
const USTRUCT_SUPER_OFF: usize = 0x40;
/// `UClass::ClassDefaultObject` (`0x05A1DA0D`).
const UCLASS_CDO_OFF: usize = 0x118;
/// Native `NPCCountWeight` float on dino CDO (`0x05A25E52`, `0x05A1D9F2`).
const CDO_NPC_COUNT_WEIGHT_OFF: usize = 0x69C;
/// `AHibernationManager::Entities` `TArray<FHibernationEntity*>` (`0x05A12143`, `perf_fixes.rs`).
const HIBER_ENTITIES_DATA_OFF: usize = 0x538;
const HIBER_ENTITIES_NUM_OFF: usize = 0x540;
/// `Entities` is a `TSet<FHibernationEntity*>`: its `TSparseArray` slots are 16 bytes
/// (`entity*` + `HashNextId`/`HashIndex`, same layout `save_fixes.rs` hashes). Free slots hold
/// free-list ints in the pointer word, which `valid_ptr` + header parsing reject.
const HIBER_ENTITY_SLOT_STRIDE: usize = 16;

/// Byte offset of sparse slot `i` in `AHibernationManager::Entities`.
#[inline]
pub fn hiber_entity_slot_offset(i: usize) -> usize {
    i * HIBER_ENTITY_SLOT_STRIDE
}
/// `AHibernationManager::NameTable` `TArray<FName>` (`0x05A1204C`, `0x05A1ACF5`).
const HIBER_NAME_TABLE_DATA_OFF: usize = 0x7A0;
const HIBER_NAME_TABLE_NUM_OFF: usize = 0x7A8;
/// `FHibernationEntity::SpawnDataBytes` & `ActorBytes` (`0x05A0E4EF..0x05A0E4F7`).
const ENTITY_SPAWN_BYTES_DATA_OFF: usize = 0x28;
const ENTITY_SPAWN_BYTES_NUM_OFF: usize = 0x30;
const ENTITY_ACTOR_BYTES_NUM_OFF: usize = 0x40;
/// `GEngine -> PrimalGlobals` at `0x05A2589E`.
const ENGINE_PRIMAL_GLOBALS_OFF: usize = 0x378;
/// Live spawn path `0x05A25897..0x05A258A5` reads this asset manager from PrimalGlobals.
const PRIMAL_GLOBALS_SPAWN_ASSET_MANAGER_OFF: usize = 0x80;
/// `FNPCZoneSpawnData::DinoClass` passed to the live resolver at `0x05A258AC`.
const SPAWN_DATA_SOFT_CLASS_OFF: usize = 8;

const RF_CLASS_DEFAULT_OBJECT: u32 = 0x0000_0010;
const RF_ARCHETYPE_OBJECT: u32 = 0x0000_0020;
const WILD_TEAM_THRESHOLD: i32 = 50_000;

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
/// Spawn-into-hibernation gate + stasis re-hibernation policy (`ASA_WAVE11`).
static WAVE11_ENABLED: AtomicBool = AtomicBool::new(false);
/// Wake/resync count accounting. Stays on with `ASA_WAVE11=0` so a save written by Wave 11
/// (hibernated direct-link spawn data) never double-counts or overspawns after opting out.
static ACCOUNTING_ACTIVE: AtomicBool = AtomicBool::new(false);
/// This generation patched `SpawnEntry_DirectLinkGate`; `shutdown()` restores the stock bytes so a
/// hot reload into `ASA_WAVE11=0` (or a failed install) never leaves the gate open without accounting.
static GATE_PATCHED: AtomicBool = AtomicBool::new(false);
static ZM_INDEX: Mutex<Option<ZmNameIndex>> = Mutex::new(None);
static STAT_ZM_INDEX_BUILDS: AtomicU64 = AtomicU64::new(0);
/// Opt-in `Stasis()` re-hibernation of woken cave dinos (`ASA_WAVE11_STASIS=1`).
static STASIS_ENABLED: AtomicBool = AtomicBool::new(false);
/// Last `AHibernationManager*` seen by a hook (opt-in census only).
static LAST_HIBER_MGR: AtomicUsize = AtomicUsize::new(0);
/// Zone-volume density charges kept off the shared surface budget (spawn + wake).
static STAT_VOLUME_CHARGES_SKIPPED: AtomicU64 = AtomicU64::new(0);
/// Hibernated direct-link records inserted with zero octree density weight.
static STAT_DENSITY_ZEROED: AtomicU64 = AtomicU64::new(0);
static ORIG_ADD_SPAWNED_DINO: AtomicUsize = AtomicUsize::new(0);
static ORIG_AWAKEN_SPAWN_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRIMAL_DINO_STASIS: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESYNC_ZONE_VOLUMES: AtomicUsize = AtomicUsize::new(0);
static STAT_DIRECT_CLASSES_LOADED: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_CLASSES_MISSING: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_CLASSES_UNROOTED: AtomicU64 = AtomicU64::new(0);
static STAT_COLD_PURGE_GCS: AtomicU64 = AtomicU64::new(0);
static COLD_PURGE_ENABLED: AtomicBool = AtomicBool::new(true);
static COLD_LOADED_PENDING: AtomicBool = AtomicBool::new(false);
static COLD_LOADED_CLASSES: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
static COLD_PURGE_GATE: Mutex<ColdClassPurgeGate> = Mutex::new(ColdClassPurgeGate::new());

static STAT_DIRECT_HIBER_SPAWNED: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_HIBER_AWAKENED: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_HIBER_STASIS: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_HIBER_STASIS_SKIP: AtomicU64 = AtomicU64::new(0);
static STAT_RESYNC_RUNS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

// ---------------------------------------------------------------------------
// Pure, offline-testable Wave 11 policies, parsers & conservation invariants
// ---------------------------------------------------------------------------

/// Pure policy deciding whether Wave 11 direct-link hibernation should activate.
/// Default ON; `ASA_WAVE11=0`, `ASA_NO_HIBERNATION=1`, or `-PreventHibernation` opt out.
pub fn should_enable_wave11(env_wave11: Option<&str>, env_no_hibernation: Option<&str>, cmdline: &str) -> bool {
    if env_wave11 == Some("0") {
        return false;
    }
    if env_no_hibernation == Some("1") {
        return false;
    }
    !cmdline.to_ascii_lowercase().contains("preventhibernation")
}

/// Accounting hooks + native hibernation serialization stay active whenever hibernation itself is
/// enabled, including explicit `ASA_WAVE11=0` opt-out so saves written by Wave 11 keep exact
/// `DirectLinkDinoCount` and FName resolution. Disabled only when hibernation itself is disabled.
pub fn should_install_wave11_hooks(env_no_hibernation: Option<&str>, cmdline: &str) -> bool {
    if env_no_hibernation == Some("1") {
        return false;
    }
    !cmdline.to_ascii_lowercase().contains("preventhibernation")
}

pub(crate) fn install_save_fixes(h: &HostApi) {
    let env_no_hib = std::env::var("ASA_NO_HIBERNATION").ok();
    let cmdline: String = std::env::args().collect::<Vec<_>>().join(" ");
    if !should_install_wave11_hooks(env_no_hib.as_deref(), &cmdline) {
        crate::save_fixes::install(h);
        return;
    }

    // The cached body replays bytes without registering the referenced FNames
    // in the new SaveHeader. Use native serialization for Wave 11 saves,
    // including an explicit opt-out that can still load and save their dinos.
    // save_fixes reads this option once during installation.
    let previous = std::env::var_os("ASA_NO_HIBER_CACHE");
    std::env::set_var("ASA_NO_HIBER_CACHE", "1");
    crate::save_fixes::install(h);
    match previous {
        Some(value) => std::env::set_var("ASA_NO_HIBER_CACHE", value),
        None => std::env::remove_var("ASA_NO_HIBER_CACHE"),
    }
}

/// Build the 9-byte replacement for `ANPCZoneManager::SpawnEntry_DirectLinkGate` (`0x05A27537`).
/// Keeps `cmp byte ptr [rdi+5ECh], 0` intact and NOPs the 2-byte `jne +0x34` (`75 34 -> 90 90`).
pub fn direct_link_gate_patch_bytes() -> [u8; 9] {
    [0x80, 0xBF, 0xEC, 0x05, 0x00, 0x00, 0x00, 0x90, 0x90]
}

/// Pure eligibility predicate for direct-link cave/water `ANPCZoneManager` hibernation.
#[inline]
pub fn is_direct_link_zm_eligible(
    b_directly_link: bool,
    b_is_patrol_mgr: bool,
    b_force_prevent_hiber: bool,
    b_npc_prevent_saving: bool,
) -> bool {
    b_directly_link && !b_is_patrol_mgr && !b_force_prevent_hiber && !b_npc_prevent_saving
}

/// Pure eligibility predicate for re-hibernating a live direct-linked wild dino in `Stasis()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StasisDinoEligibility {
    pub wave11_enabled: bool,
    pub g_hibernation_enabled: bool,
    pub b_prevent_hibernation: bool,
    pub b_incremented_direct_link: bool,
    pub cdo_prevent_hibernation: bool,
    pub targeting_team: i32,
    pub b_is_map_actor: bool,
    pub has_inventory: bool,
    pub b_is_ocean_mgr_dino: bool,
    pub b_is_baby: bool,
    pub b_is_parent_wild_dino: bool,
    pub zm_eligible: bool,
}

#[inline]
pub fn should_allow_direct_link_stasis_hibernation(s: &StasisDinoEligibility) -> bool {
    s.wave11_enabled
        && s.g_hibernation_enabled
        && s.b_prevent_hibernation
        && s.b_incremented_direct_link
        && !s.cdo_prevent_hibernation
        && s.targeting_team < WILD_TEAM_THRESHOLD
        && !s.b_is_map_actor
        && !s.has_inventory
        && !s.b_is_ocean_mgr_dino
        && !s.b_is_baby
        && !s.b_is_parent_wild_dino
        && s.zm_eligible
}

/// Sanitize a dino's `NPCCountWeight` (`[cdo + 0x69C]` or DinoDB `[entry + 0x58]`).
#[inline]
pub fn sanitize_dino_weight(raw: f32) -> f32 {
    if raw.is_finite() && raw > 0.0 && raw <= 100.0 {
        raw
    } else {
        1.0
    }
}

/// Pure UE5 `FName::ToString()` number suffix formatting (`number > 0 => "{base}_{number - 1}"`).
pub fn format_ue_fname(base: &str, number: u32) -> String {
    if number > 0 {
        format!("{base}_{}", number - 1)
    } else {
        base.to_string()
    }
}

/// Pure UE5 `UObjectBaseUtility::GetPathName()` formatting from outer chain ordered outermost -> innermost.
/// Example: `["/Game/Maps/TheIsland_WP", "TheIsland_WP", "PersistentLevel", "NPCZoneManagerBlueprint_Cave_C_0"]`
/// -> `"/Game/Maps/TheIsland_WP.TheIsland_WP:PersistentLevel.NPCZoneManagerBlueprint_Cave_C_0"`.
pub fn format_ue_path_from_chain(chain: &[String]) -> String {
    match chain.len() {
        0 => String::new(),
        1 => chain[0].clone(),
        2 => format!("{}.{}", chain[0], chain[1]),
        _ => {
            let mut out = format!("{}.{}", chain[0], chain[1]);
            out.push(':');
            out.push_str(&chain[2]);
            for seg in &chain[3..] {
                out.push('.');
                out.push_str(seg);
            }
            out
        }
    }
}

/// Decoded header of `FHibernationEntity::SpawnDataBytes` (`0x05A24090` / `0x05A1AC30`):
/// - `[0]`: flags (`0x01` or `0x81`)
/// - `[1..3]`: `zm_table_idx` (`i16` LE into `hiber_mgr + 0x7A0`)
/// - `[3..7]`: `zm_number` (`u32` LE `FName::Number`)
/// - `[7..9]`: `cls_table_idx` (`i16` LE into `hiber_mgr + 0x7A0`)
/// - `[9..13]`: `cls_number` (`u32` LE `FName::Number`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnDataHeader {
    pub flags: u8,
    pub zm_table_idx: i16,
    pub zm_number: u32,
    pub cls_table_idx: i16,
    pub cls_number: u32,
}

pub fn parse_spawn_data_header(bytes: &[u8]) -> Option<SpawnDataHeader> {
    if bytes.len() < 13 {
        return None;
    }
    let flags = bytes[0];
    if (flags & 0x7F) != 0x01 {
        return None;
    }
    let zm_table_idx = i16::from_le_bytes([bytes[1], bytes[2]]);
    let zm_number = u32::from_le_bytes([bytes[3], bytes[4], bytes[5], bytes[6]]);
    let cls_table_idx = i16::from_le_bytes([bytes[7], bytes[8]]);
    let cls_number = u32::from_le_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]);
    Some(SpawnDataHeader {
        flags,
        zm_table_idx,
        zm_number,
        cls_table_idx,
        cls_number,
    })
}

/// Pure name -> `ANPCZoneManager*` index for eligible direct-link managers. Hibernated spawn-data
/// entities name their manager by FName (full path or leaf); a leaf shared by two managers is
/// ambiguous and never matches. Built once per world (resync / first wake) and extended by every
/// `AddSpawnedDinoToHibernation` call, so a wake never walks `GUObjectArray`.
#[derive(Debug, Default, Clone)]
pub struct ZmNameIndex {
    by_path: HashMap<String, usize>,
    by_leaf: HashMap<String, usize>,
    dup_leaf: HashSet<String>,
    known: HashSet<usize>,
}

impl ZmNameIndex {
    pub fn insert(&mut self, path: Option<&str>, leaf: Option<&str>, ptr: usize) {
        self.known.insert(ptr);
        if let Some(p) = path {
            self.by_path.insert(p.to_ascii_lowercase(), ptr);
        }
        if let Some(l) = leaf {
            let key = l.to_ascii_lowercase();
            if self.dup_leaf.contains(&key) {
                return;
            }
            match self.by_leaf.get(&key) {
                Some(&prev) if prev != ptr => {
                    self.by_leaf.remove(&key);
                    self.dup_leaf.insert(key);
                }
                Some(_) => {}
                None => {
                    self.by_leaf.insert(key, ptr);
                }
            }
        }
    }

    pub fn contains_ptr(&self, ptr: usize) -> bool {
        self.known.contains(&ptr)
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    pub fn ptrs(&self) -> impl Iterator<Item = usize> + '_ {
        self.known.iter().copied()
    }

    pub fn lookup(&self, raw_name: &str) -> Option<usize> {
        let lower = raw_name.to_ascii_lowercase();
        if let Some(&ptr) = self.by_path.get(&lower) {
            return Some(ptr);
        }
        let leaf = lower.rsplit(['.', ':', '/']).next()?;
        self.by_leaf.get(leaf).copied()
    }
}

/// Lowercased leaf of a UE object path (`/Game/X.X:PersistentLevel.Foo_C_3` -> `foo_c_3`).
pub fn ue_path_leaf(name: &str) -> String {
    name.rsplit(['.', ':', '/']).next().unwrap_or(name).to_ascii_lowercase()
}

/// Pure conservation model for `ANPCZoneManager::DirectLinkDinoCount` across spawn/wake/stasis/kill/resync.
#[derive(Debug, Default, Clone, Copy)]
pub struct DirectLinkCountModel {
    pub direct_link_count: f32,
    pub live_count: usize,
    pub hibernated_spawn_data: usize,
    pub hibernated_actor: usize,
}

impl DirectLinkCountModel {
    pub fn on_spawn_to_hibernation(&mut self, weight: f32) {
        self.hibernated_spawn_data += 1;
        self.direct_link_count += weight;
    }

    /// Mirrors `hook_awaken_spawn_data`: pre-subtracts `weight`, then engine `0x05A25850` adds `+weight` on success.
    pub fn on_awaken_spawn_data(&mut self, weight: f32, spawn_succeeded: bool) {
        self.hibernated_spawn_data = self.hibernated_spawn_data.saturating_sub(1);
        self.direct_link_count = (self.direct_link_count - weight).max(0.0);
        if spawn_succeeded {
            self.live_count += 1;
            self.direct_link_count += weight;
        }
    }

    /// Mirrors `hook_primal_dino_stasis`: engine `Destroy` subtracts `weight`, our hook restores `saved_count`.
    pub fn on_stasis_hibernate(&mut self, weight: f32) {
        let saved = self.direct_link_count;
        self.live_count = self.live_count.saturating_sub(1);
        self.direct_link_count = (self.direct_link_count - weight).max(0.0);
        self.hibernated_actor += 1;
        self.direct_link_count = saved;
    }

    /// Mirrors `AwakenEntity` for actor-hibernated entity (`0x05A0E4A0` restores saved actor without re-adding).
    pub fn on_awaken_actor(&mut self) {
        self.hibernated_actor = self.hibernated_actor.saturating_sub(1);
        self.live_count += 1;
    }

    /// Mirrors real player/world kill (`bHibernateChange == false`): engine decrements `DirectLinkDinoCount`.
    pub fn on_real_kill(&mut self, weight: f32) {
        self.live_count = self.live_count.saturating_sub(1);
        self.direct_link_count = (self.direct_link_count - weight).max(0.0);
    }
}

// ---------------------------------------------------------------------------
// Live UE 5.8.3 helpers & engine hooks
// ---------------------------------------------------------------------------

unsafe fn is_subclass(cls_ptr: usize, target: usize) -> bool {
    let mut cur = cls_ptr;
    for _ in 0..24 {
        if cur == target {
            return true;
        }
        if !valid_ptr(cur) || !is_range_readable(cur + USTRUCT_SUPER_OFF, 8) {
            return false;
        }
        cur = unsafe { *((cur + USTRUCT_SUPER_OFF) as *const usize) };
    }
    false
}

unsafe fn read_obj_fname(exe_base: usize, obj: usize) -> Option<String> {
    if !valid_ptr(obj) || !is_range_readable(obj + UOBJECT_NAME_COMP_OFF, 8) {
        return None;
    }
    let comp_idx = unsafe { *((obj + UOBJECT_NAME_COMP_OFF) as *const u32) };
    let number = unsafe { *((obj + UOBJECT_NAME_NUM_OFF) as *const u32) };
    let base = resolve_fname(exe_base, comp_idx)?;
    Some(format_ue_fname(&base, number))
}

unsafe fn read_obj_path(exe_base: usize, obj: usize) -> Option<String> {
    let mut rev: Vec<String> = Vec::with_capacity(6);
    let mut cur = obj;
    for _ in 0..16 {
        if !valid_ptr(cur) || !is_range_readable(cur + UOBJECT_OUTER_OFF, 8) {
            break;
        }
        let nm = unsafe { read_obj_fname(exe_base, cur) }?;
        rev.push(nm);
        cur = unsafe { *((cur + UOBJECT_OUTER_OFF) as *const usize) };
    }
    if rev.is_empty() {
        return None;
    }
    rev.reverse();
    Some(format_ue_path_from_chain(&rev))
}

unsafe fn read_table_fname(exe_base: usize, hiber_mgr: usize, table_idx: i16, number: u32) -> Option<String> {
    if table_idx < 0 || !valid_ptr(hiber_mgr) || !is_range_readable(hiber_mgr + HIBER_NAME_TABLE_DATA_OFF, 12) {
        return None;
    }
    let data = unsafe { *((hiber_mgr + HIBER_NAME_TABLE_DATA_OFF) as *const usize) };
    let num = unsafe { *((hiber_mgr + HIBER_NAME_TABLE_NUM_OFF) as *const i32) };
    let idx = table_idx as usize;
    if num <= 0 || idx >= (num as usize) || !valid_ptr(data) {
        return None;
    }
    let slot = data + idx * 8;
    if !is_range_readable(slot, 4) {
        return None;
    }
    let comp_idx = unsafe { *(slot as *const u32) };
    let base = resolve_fname(exe_base, comp_idx)?;
    Some(format_ue_fname(&base, number))
}

#[repr(C)]
struct FStringViewW {
    data: *const u16,
    len: i32,
    _pad: i32,
}

#[repr(C)]
struct FSoftObjectPathRaw {
    pkg_name: u64,
    asset_name: u64,
    sub_path_data: usize,
    sub_path_num: i32,
    sub_path_max: i32,
}

#[repr(C)]
struct TSoftClassPtrRaw {
    weak_ptr: u64,
    soft_path: FSoftObjectPathRaw,
}

type FnSoftObjectPathSetPath = unsafe extern "C" fn(out_path: *mut FSoftObjectPathRaw, view: *const FStringViewW);
type FnFMemoryFree = unsafe extern "C" fn(ptr: usize);

/// Use the same CDO weight as the live spawn. DinoDB's separate zone-volume
/// weight is different for some classes and cannot balance the live addition.
unsafe fn direct_spawn_weight_by_path(exe_base: usize, class_path: &str) -> Option<f32> {
    if class_path.is_empty() {
        return None;
    }

    let utf16: Vec<u16> = class_path.encode_utf16().collect();
    if utf16.is_empty() {
        return None;
    }
    let view = FStringViewW {
        data: utf16.as_ptr(),
        len: utf16.len() as i32,
        _pad: 0,
    };
    let mut soft_cls = TSoftClassPtrRaw {
        weak_ptr: 0,
        soft_path: FSoftObjectPathRaw {
            pkg_name: 0,
            asset_name: 0,
            sub_path_data: 0,
            sub_path_num: 0,
            sub_path_max: 0,
        },
    };
    let set_path: FnSoftObjectPathSetPath =
        unsafe { std::mem::transmute(exe_base + funcs::SOFT_OBJECT_PATH_SET_PATH as usize) };
    let fmem_free: FnFMemoryFree = unsafe { std::mem::transmute(exe_base + funcs::FMEMORY_FREE as usize) };

    unsafe { set_path(&mut soft_cls.soft_path, &view) };
    let class = unsafe { prepare_direct_spawn_class(exe_base, &soft_cls, false) };
    if soft_cls.soft_path.sub_path_data != 0 {
        unsafe { fmem_free(soft_cls.soft_path.sub_path_data) };
    }
    unsafe { read_cdo_weight_from_uclass(class) }
}

unsafe fn read_cdo_weight_from_uclass(uclass: usize) -> Option<f32> {
    if !valid_ptr(uclass) || !is_range_readable(uclass + UCLASS_CDO_OFF, 8) {
        return None;
    }
    let cdo = unsafe { *((uclass + UCLASS_CDO_OFF) as *const usize) };
    if !valid_ptr(cdo) || !is_range_readable(cdo + CDO_NPC_COUNT_WEIGHT_OFF, 4) {
        return None;
    }
    let w = unsafe { *((cdo + CDO_NPC_COUNT_WEIGHT_OFF) as *const f32) };
    Some(sanitize_dino_weight(w))
}

unsafe fn check_zm_eligible(zm: usize) -> bool {
    if !valid_ptr(zm) || !is_range_readable(zm, NPCZoneManager::B_IS_PATROL_MANAGER + 1) {
        return false;
    }
    let zp = zm as *const u8;
    let dl = unsafe { NPCZoneManager::b_directly_link_dino_count(zp) }.unwrap_or(false);
    let pat = unsafe { NPCZoneManager::b_is_patrol_manager(zp) }.unwrap_or(false);
    let fph = unsafe { NPCZoneManager::b_force_prevent_hibernation(zp) }.unwrap_or(false);
    let psav = unsafe { NPCZoneManager::b_npc_prevent_saving(zp) }.unwrap_or(false);
    is_direct_link_zm_eligible(dl, pat, fph, psav)
}

/// Call `f` for every live (non-CDO, non-archetype) `ANPCZoneManager` subclass instance in `GUObjectArray`.
unsafe fn for_each_zone_manager(exe_base: usize, mut f: impl FnMut(usize)) {
    let zm_cls_addr = exe_base + globals::CLASS_NPC_ZONE_MANAGER as usize;
    if !is_range_readable(zm_cls_addr, 8) {
        return;
    }
    let zm_cls = unsafe { *(zm_cls_addr as *const usize) };
    if !valid_ptr(zm_cls) {
        return;
    }
    let arr = exe_base + globals::GUOBJECT_ARRAY as usize;
    if !is_range_readable(arr, 0x20) {
        return;
    }
    let chunks_ptr = unsafe { *(arr as *const usize) };
    let num_elements = unsafe { *((arr + 0x08) as *const i32) };
    let num_chunks = unsafe { *((arr + 0x10) as *const i32) };
    if !valid_ptr(chunks_ptr) || num_elements <= 0 || num_chunks <= 0 || num_chunks > 1024 {
        return;
    }
    let num_chunks = num_chunks as usize;
    let total_elems = (num_elements as usize).min(num_chunks * ITEMS_PER_CHUNK);
    if !is_range_readable(chunks_ptr, num_chunks * 8) {
        return;
    }
    let mut cls_cache: HashMap<usize, bool> = HashMap::with_capacity(512);
    for c in 0..num_chunks {
        let base_idx = c * ITEMS_PER_CHUNK;
        if base_idx >= total_elems {
            break;
        }
        let chunk = unsafe { *((chunks_ptr + c * 8) as *const usize) };
        if !valid_ptr(chunk) || !is_range_readable(chunk, ITEMS_PER_CHUNK * UOBJECT_ITEM_SIZE) {
            continue;
        }
        let limit = (total_elems - base_idx).min(ITEMS_PER_CHUNK);
        for i in 0..limit {
            let obj = unsafe { *((chunk + i * UOBJECT_ITEM_SIZE + 0x08) as *const usize) };
            if !valid_ptr(obj) || !is_range_readable(obj, 0x28) {
                continue;
            }
            let flags = unsafe { *((obj + UOBJECT_FLAGS_OFF) as *const u32) };
            if (flags & (RF_CLASS_DEFAULT_OBJECT | RF_ARCHETYPE_OBJECT)) != 0 {
                continue;
            }
            let cls = unsafe { *((obj + UOBJECT_CLASS_OFF) as *const usize) };
            if !valid_ptr(cls) {
                continue;
            }
            if *cls_cache
                .entry(cls)
                .or_insert_with(|| unsafe { is_subclass(cls, zm_cls) })
            {
                f(obj);
            }
        }
    }
}

/// Walk `GUObjectArray` once and index every eligible `bDirectlyLinkDinoCount` `ANPCZoneManager`
/// by full UE path and unique leaf name.
unsafe fn scan_direct_link_zone_managers(exe_base: usize) -> ZmNameIndex {
    let mut index = ZmNameIndex::default();
    unsafe {
        for_each_zone_manager(exe_base, |obj| {
            if check_zm_eligible(obj) {
                index_zm(exe_base, &mut index, obj);
            }
        })
    };
    STAT_ZM_INDEX_BUILDS.fetch_add(1, Ordering::Relaxed);
    index
}

unsafe fn index_zm(exe_base: usize, index: &mut ZmNameIndex, zm: usize) {
    let path = unsafe { read_obj_path(exe_base, zm) };
    let leaf = unsafe { read_obj_fname(exe_base, zm) };
    index.insert(path.as_deref(), leaf.as_deref(), zm);
}

/// A cached manager pointer is trusted only while it is still an eligible direct-link manager whose
/// own FName leaf matches the name we looked up (guards against a destroyed/reused manager slot).
unsafe fn zm_still_matches(exe_base: usize, zm: usize, wanted_leaf: &str) -> bool {
    let eligible = unsafe { check_zm_eligible(zm) };
    eligible && unsafe { read_obj_fname(exe_base, zm) }.is_some_and(|l| l.eq_ignore_ascii_case(wanted_leaf))
}

/// Resolve a hibernated entity's manager name through the cached index (one `GUObjectArray` walk per
/// world, not per wake). A stale hit triggers one rebuild; a plain miss is a non-direct-link manager.
unsafe fn resolve_zm_cached(exe_base: usize, zm_name: &str) -> Option<usize> {
    let wanted_leaf = ue_path_leaf(zm_name);
    let mut guard = ZM_INDEX.lock().ok()?;
    if guard.is_none() {
        *guard = Some(unsafe { scan_direct_link_zone_managers(exe_base) });
    }
    let hit = guard.as_ref()?.lookup(zm_name)?;
    if unsafe { zm_still_matches(exe_base, hit, &wanted_leaf) } {
        return Some(hit);
    }
    *guard = Some(unsafe { scan_direct_link_zone_managers(exe_base) });
    let hit = guard.as_ref()?.lookup(zm_name)?;
    unsafe { zm_still_matches(exe_base, hit, &wanted_leaf) }.then_some(hit)
}

/// Decode `(zm_name, cls_name)` from a spawn-data `FHibernationEntity*` (`[entity+0x30] >= 13 && [entity+0x40] == 0`).
unsafe fn decode_spawn_data_entity_names(exe_base: usize, hiber_mgr: usize, entity: usize) -> Option<(String, String)> {
    if !valid_ptr(entity) || !is_range_readable(entity + ENTITY_SPAWN_BYTES_DATA_OFF, 0x20) {
        return None;
    }
    let spawn_num = unsafe { *((entity + ENTITY_SPAWN_BYTES_NUM_OFF) as *const i32) };
    let actor_num = unsafe { *((entity + ENTITY_ACTOR_BYTES_NUM_OFF) as *const i32) };
    if spawn_num < 13 || actor_num != 0 {
        return None;
    }
    let spawn_data = unsafe { *((entity + ENTITY_SPAWN_BYTES_DATA_OFF) as *const usize) };
    if !valid_ptr(spawn_data) || !is_range_readable(spawn_data, 13) {
        return None;
    }
    let header_bytes = unsafe { std::slice::from_raw_parts(spawn_data as *const u8, 13) };
    let hdr = parse_spawn_data_header(header_bytes)?;
    let zm_name = unsafe { read_table_fname(exe_base, hiber_mgr, hdr.zm_table_idx, hdr.zm_number) }?;
    let cls_name = unsafe { read_table_fname(exe_base, hiber_mgr, hdr.cls_table_idx, hdr.cls_number) }?;
    Some((zm_name, cls_name))
}

type FnAddSpawnedDino = unsafe extern "C" fn(hiber_mgr: usize, spawn_data: usize, zm: usize, zone_info: usize);
type FnAwakenSpawnData = unsafe extern "C" fn(hiber_mgr: usize, entity: usize) -> u8;
type FnPrimalDinoStasis = unsafe extern "C" fn(dino: usize);
type FnResyncZoneVolumes = unsafe extern "C" fn(game_mode: usize, world: usize);

/// Hook 1: `AHibernationManager::AddSpawnedDinoToHibernation` (`0x05A15A50`).
/// Keeps `zm->DirectLinkDinoCount` exact when a `bDirectlyLinkDinoCount` cave/water manager spawns
/// directly into `AHibernationManager`.
unsafe extern "C" fn hook_add_spawned_dino_to_hibernation(
    hiber_mgr: usize,
    spawn_data: usize,
    zm: usize,
    zone_info: usize,
) {
    let orig: FnAddSpawnedDino = unsafe { std::mem::transmute(ORIG_ADD_SPAWNED_DINO.load(Ordering::Acquire)) };
    LAST_HIBER_MGR.store(hiber_mgr, Ordering::Release);

    // Vanilla never routes a direct-link manager here (the gate skips it), so any eligible manager
    // seen here was opened by Wave 11 and must be counted, whatever this generation's policy is.
    if !ACCOUNTING_ACTIVE.load(Ordering::Relaxed) || !unsafe { check_zm_eligible(zm) } {
        unsafe { orig(hiber_mgr, spawn_data, zm, zone_info) };
        return;
    }
    let exe_base = EXE_BASE.load(Ordering::Acquire);
    let class = unsafe {
        prepare_direct_spawn_class(
            exe_base,
            (spawn_data + SPAWN_DATA_SOFT_CLASS_OFF) as *const TSoftClassPtrRaw,
            true,
        )
    };
    // A live direct-linked dino is never charged to the shared `NPCZoneVolume` density counts; the
    // engine's hibernation path charges every `LinkedZoneVolumes` entry (`0x05A15A7C` loop ->
    // `0x05A28E90`). Hide the list for this call so a hibernated cave dino stays off the surface budget.
    // Second, spatial charge: the engine also inserts a location record into the hibernation
    // octree (`hiber+0x588`, `0x05A0DAC0`) whose density weight `[rec+0x20]` is
    // `World[+0x1AF8] * zone_info[+0x68]` (`0x05A15BB9..0x05A15BCD`, the only read of `+0x68`).
    // Zeroing it keeps the record density-neutral, like a live direct-linked dino.
    unsafe {
        with_linked_volumes_hidden(zm, || {
            with_density_weight_zeroed(zone_info, || orig(hiber_mgr, spawn_data, zm, zone_info))
        })
    };
    if exe_base != 0 {
        if let Ok(mut guard) = ZM_INDEX.lock() {
            // First use in this generation (cold boot or right after a hot reload): one full scan so
            // managers whose entities were hibernated by an earlier generation stay resolvable.
            let index = guard.get_or_insert_with(|| unsafe { scan_direct_link_zone_managers(exe_base) });
            if !index.contains_ptr(zm) {
                unsafe { index_zm(exe_base, index, zm) };
            }
        }
    }
    let weight = unsafe { read_cdo_weight_from_uclass(class) }.unwrap_or(1.0);
    let cur = unsafe { NPCZoneManager::direct_link_dino_count(zm as *const u8) }.unwrap_or(0.0);
    unsafe { NPCZoneManager::set_direct_link_dino_count(zm as *mut u8, cur + weight) };
    STAT_DIRECT_HIBER_SPAWNED.fetch_add(1, Ordering::Relaxed);
}

/// Hook 2: `AHibernationManager::AwakenSpawnData` (`0x05A11FA0`).
/// Pre-subtracts `weight` from `zm->DirectLinkDinoCount` before `orig` calls `0x05A25850` (which
/// spawns the live cave dino and re-adds `+weight`, keeping net delta 0 on success and `-weight` on failure).
unsafe extern "C" fn hook_awaken_spawn_data(hiber_mgr: usize, entity: usize) -> u8 {
    let orig: FnAwakenSpawnData = unsafe { std::mem::transmute(ORIG_AWAKEN_SPAWN_DATA.load(Ordering::Acquire)) };
    let exe_base = EXE_BASE.load(Ordering::Acquire);
    if ACCOUNTING_ACTIVE.load(Ordering::Relaxed) && exe_base != 0 {
        if let Some((zm_name, cls_name)) = unsafe { decode_spawn_data_entity_names(exe_base, hiber_mgr, entity) } {
            if let Some(zm) = unsafe { resolve_zm_cached(exe_base, &zm_name) } {
                let weight = unsafe { direct_spawn_weight_by_path(exe_base, &cls_name) }.unwrap_or(1.0);
                let cur = unsafe { NPCZoneManager::direct_link_dino_count(zm as *const u8) }.unwrap_or(0.0);
                let next = (cur - weight).max(0.0);
                unsafe { NPCZoneManager::set_direct_link_dino_count(zm as *mut u8, next) };
                STAT_DIRECT_HIBER_AWAKENED.fetch_add(1, Ordering::Relaxed);
                // Mirror of the spawn hook: the wake path un-charges every linked volume
                // (`0x05A12071` loop -> `0x05A28E90(.., false)`) before the live respawn
                // (`0x05A25850`, which never reads `LinkedZoneVolumes`). Nothing was charged, so
                // hide the list here too.
                return unsafe { with_linked_volumes_hidden(zm, || orig(hiber_mgr, entity)) };
            }
        }
    }
    unsafe { orig(hiber_mgr, entity) }
}

/// `zone_info + 0x68`: per-entry density factor multiplied into the hibernation record weight.
const ZONE_INFO_DENSITY_WEIGHT_OFF: usize = 0x68;

/// Run `f` with `[zone_info + 0x68]` temporarily `0.0` (GameThread only).
unsafe fn with_density_weight_zeroed<R>(zone_info: usize, f: impl FnOnce() -> R) -> R {
    let addr = zone_info + ZONE_INFO_DENSITY_WEIGHT_OFF;
    if !valid_ptr(zone_info) || !is_range_readable(addr, 4) {
        return f();
    }
    let p = addr as *mut f32;
    let saved = unsafe { p.read() };
    unsafe { p.write(0.0) };
    let r = f();
    unsafe { p.write(saved) };
    STAT_DENSITY_ZEROED.fetch_add(1, Ordering::Relaxed);
    r
}

/// Run `f` with `zm->LinkedZoneVolumes.Num` temporarily 0 (GameThread only; data/max untouched).
unsafe fn with_linked_volumes_hidden<R>(zm: usize, f: impl FnOnce() -> R) -> R {
    let num_addr = zm + NPCZoneManager::LINKED_ZONE_VOLUMES + 8;
    if !valid_ptr(zm) || !is_range_readable(num_addr, 4) {
        return f();
    }
    let num = num_addr as *mut i32;
    let saved = unsafe { num.read() };
    unsafe { num.write(0) };
    let r = f();
    unsafe { num.write(saved) };
    STAT_VOLUME_CHARGES_SKIPPED.fetch_add(saved.max(0) as u64, Ordering::Relaxed);
    r
}

/// Hook 3: `APrimalDinoCharacter::Stasis` (`0x05AB63A0`).
/// Allows wild direct-linked cave/water dinos (e.g. after a player leaves a cave, or when migrating
/// a pre-Wave-11 save) to hibernate cleanly into `AHibernationManager` while conserving `DirectLinkDinoCount`.
unsafe extern "C" fn hook_primal_dino_stasis(dino: usize) {
    let orig: FnPrimalDinoStasis = unsafe { std::mem::transmute(ORIG_PRIMAL_DINO_STASIS.load(Ordering::Acquire)) };
    let exe_base = EXE_BASE.load(Ordering::Acquire);
    if !STASIS_ENABLED.load(Ordering::Relaxed)
        || !WAVE11_ENABLED.load(Ordering::Relaxed)
        || exe_base == 0
        || !valid_ptr(dino)
        || !is_range_readable(dino, PrimalDinoCharacter::B_IS_OCEAN_MANAGER_DINO + 1)
    {
        unsafe { orig(dino) };
        return;
    }

    let dp = dino as *const u8;
    let g_hiber_addr = exe_base + globals::G_HIBERNATION_ENABLED as usize;
    let g_hiber = is_range_readable(g_hiber_addr, 4) && unsafe { *(g_hiber_addr as *const i32) } != 0;
    let zm = unsafe { PrimalDinoCharacter::direct_link_npc_zone_manager(dp) }.map_or(0, |q| q as usize);
    let uclass = unsafe { *((dino + UOBJECT_CLASS_OFF) as *const usize) };
    let cdo_prev_hiber = if valid_ptr(uclass) && is_range_readable(uclass + UCLASS_CDO_OFF, 8) {
        let cdo = unsafe { *((uclass + UCLASS_CDO_OFF) as *const usize) };
        if valid_ptr(cdo) && is_range_readable(cdo, PrimalDinoCharacter::B_PREVENT_HIBERNATION + 1) {
            unsafe { PrimalDinoCharacter::b_prevent_hibernation(cdo as *const u8) }.unwrap_or(true)
        } else {
            true
        }
    } else {
        true
    };

    let elig = StasisDinoEligibility {
        wave11_enabled: true,
        g_hibernation_enabled: g_hiber,
        b_prevent_hibernation: unsafe { PrimalDinoCharacter::b_prevent_hibernation(dp) }.unwrap_or(false),
        b_incremented_direct_link: unsafe { PrimalDinoCharacter::b_incremented_zone_manager_direct_link(dp) }
            .unwrap_or(false),
        cdo_prevent_hibernation: cdo_prev_hiber,
        targeting_team: unsafe { PrimalDinoCharacter::targeting_team(dp) }.unwrap_or(WILD_TEAM_THRESHOLD),
        b_is_map_actor: unsafe { PrimalDinoCharacter::b_is_map_actor(dp) }.unwrap_or(true),
        has_inventory: unsafe { PrimalDinoCharacter::my_inventory_component(dp) }.map_or(true, |q| !q.is_null()),
        b_is_ocean_mgr_dino: unsafe { PrimalDinoCharacter::b_is_ocean_manager_dino(dp) }.unwrap_or(true),
        b_is_baby: unsafe { PrimalDinoCharacter::b_is_baby(dp) }.unwrap_or(true),
        b_is_parent_wild_dino: unsafe { PrimalDinoCharacter::b_is_parent_wild_dino(dp) }.unwrap_or(true),
        zm_eligible: unsafe { check_zm_eligible(zm) },
    };

    if !should_allow_direct_link_stasis_hibernation(&elig) {
        unsafe { orig(dino) };
        return;
    }

    let saved_count = unsafe { NPCZoneManager::direct_link_dino_count(zm as *const u8) }.unwrap_or(0.0);
    unsafe { PrimalDinoCharacter::set_b_prevent_hibernation(dino as *mut u8, false) };
    unsafe { orig(dino) };

    let hibernated = is_range_readable(dino, PrimalDinoCharacter::B_HIBERNATE_CHANGE + 1)
        && unsafe { PrimalDinoCharacter::b_hibernate_change(dp) }.unwrap_or(false);
    if hibernated {
        if is_range_readable(zm, NPCZoneManager::DIRECT_LINK_DINO_COUNT + 4) {
            unsafe { NPCZoneManager::set_direct_link_dino_count(zm as *mut u8, saved_count) };
        }
        STAT_DIRECT_HIBER_STASIS.fetch_add(1, Ordering::Relaxed);
    } else {
        if is_range_readable(dino, PrimalDinoCharacter::B_PREVENT_HIBERNATION + 1) {
            unsafe { PrimalDinoCharacter::set_b_prevent_hibernation(dino as *mut u8, true) };
        }
        STAT_DIRECT_HIBER_STASIS_SKIP.fetch_add(1, Ordering::Relaxed);
    }
}

/// Hook 4: `AShooterGameMode::ResyncZoneVolumesWithHibernationManager` (`0x05539620`).
/// Refresh manager identities after load. `DirectLinkDinoCount` is in the saved
/// zone manager, so adding hibernated records here charges them a second time.
unsafe extern "C" fn hook_resync_zone_volumes_hiber(game_mode: usize, world: usize) {
    let orig: FnResyncZoneVolumes = unsafe { std::mem::transmute(ORIG_RESYNC_ZONE_VOLUMES.load(Ordering::Acquire)) };
    unsafe { orig(game_mode, world) };

    let exe_base = EXE_BASE.load(Ordering::Acquire);
    if !ACCOUNTING_ACTIVE.load(Ordering::Relaxed)
        || exe_base == 0
        || !valid_ptr(game_mode)
        || !is_range_readable(game_mode + ShooterGameMode::HIBERNATION_MANAGER, 8)
    {
        return;
    }
    let hiber_mgr = unsafe { ShooterGameMode::hibernation_manager(game_mode as *const u8) }.map_or(0, |p| p as usize);
    LAST_HIBER_MGR.store(hiber_mgr, Ordering::Release);
    let index = unsafe { scan_direct_link_zone_managers(exe_base) };
    if let Ok(mut guard) = ZM_INDEX.lock() {
        *guard = Some(index);
    }
    STAT_RESYNC_RUNS.fetch_add(1, Ordering::Relaxed);
    let (direct_zms, direct_count) = direct_link_count_total();
    log(&format!(
        "WAVE11_RESYNC direct_zms={direct_zms} saved_direct_link_count={direct_count:.1}"
    ));
}

/// Pure install decision. Accounting (spawn/wake/resync) needs all three of its detours; the spawn
/// gate opens only when the policy is on AND accounting is live, so the gate can never be open while
/// a spawn into hibernation goes uncounted. The stasis re-hibernation path is independent and opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallPlan {
    pub accounting: bool,
    pub open_gate: bool,
}

pub fn plan_install(policy_enabled: bool, add_ok: bool, wake_ok: bool, resync_ok: bool) -> InstallPlan {
    let accounting = add_ok && wake_ok && resync_ok;
    InstallPlan {
        accounting,
        open_gate: policy_enabled && accounting,
    }
}

/// Re-hibernating a woken cave dino on `Stasis()` goes through the actor-hibernation path, whose
/// zone-volume charging is not yet proven (needs a connected client to exercise). Off unless
/// `ASA_WAVE11_STASIS=1`; without it a woken cave dino simply stays live/stasised, exactly as stock.
pub fn should_enable_stasis_rehibernation(policy_enabled: bool, env_stasis: Option<&str>) -> bool {
    policy_enabled && env_stasis == Some("1")
}

/// Compute `(chunk_idx, elem_idx)` inside `GUObjectArray` for a `UObject::InternalIndex`.
#[inline]
pub fn uobject_item_coords(internal_index: i32, num_elements: i32) -> Option<(usize, usize)> {
    if internal_index < 0 || num_elements <= 0 || internal_index >= num_elements {
        return None;
    }
    let idx = internal_index as usize;
    Some((idx >> 16, idx & 0xFFFF))
}

/// Whether `prepare_direct_spawn_class` should insert a resident class into
/// `UPrimalAssets::RetainedObjects`. Classes loaded temporarily by Wave 11 for cold initial
/// population are already protected by `RootSet` until settle, so skipping `RetainClass` keeps
/// `RetainedObjects` (`+0x170`) from pinning them across the post-spawn GC.
#[inline]
pub fn should_retain_direct_class(already_tracked_cold: bool) -> bool {
    !already_tracked_cold
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ColdPurgeAction {
    #[default]
    None,
    /// Clear `RootSet` on cold-loaded direct-link classes right before the engine's own
    /// post-spawn `Attempted GC & Defrag` (`0x054DEEF0` -> `0x0329DAD0`).
    UnrootOnly,
    /// Clear `RootSet` on any straggler cold-loaded classes that appeared after initial advertise
    /// and run one `UEngine::CollectGarbageAndTrim` (`0x0329DAD0`) pass while empty.
    UnrootAndGc,
}

/// Pure state machine governing post-cold-spawn unrooting and optional straggler GC for
/// temporary direct-link dino classes loaded by Wave 11.
#[derive(Debug, Default, Clone, Copy)]
pub struct ColdClassPurgeGate {
    did_pre_advertise_unroot: bool,
    did_post_settle_gc: bool,
    last_spawn_count: u64,
    quiet_ticks: u32,
    post_settle_ticks: u32,
}

impl ColdClassPurgeGate {
    pub const STRAGGLER_QUIET_TICKS: u32 = 10;
    pub const POST_SETTLE_GC_MIN_TICKS: u32 = 15;

    pub const fn new() -> Self {
        Self {
            did_pre_advertise_unroot: false,
            did_post_settle_gc: false,
            last_spawn_count: 0,
            quiet_ticks: 0,
            post_settle_ticks: 0,
        }
    }

    pub fn on_tick(
        &mut self,
        startup_settled: bool,
        pending_classes: usize,
        spawn_count: u64,
        awakened_count: u64,
        client_connections: i32,
    ) -> ColdPurgeAction {
        if !startup_settled {
            self.last_spawn_count = spawn_count;
            self.quiet_ticks = 0;
            return ColdPurgeAction::None;
        }
        self.post_settle_ticks = self.post_settle_ticks.saturating_add(1);

        if pending_classes == 0 || awakened_count > 0 || client_connections != 0 {
            self.last_spawn_count = spawn_count;
            self.quiet_ticks = 0;
            return ColdPurgeAction::None;
        }

        if !self.did_pre_advertise_unroot {
            self.did_pre_advertise_unroot = true;
            self.last_spawn_count = spawn_count;
            self.quiet_ticks = 0;
            return ColdPurgeAction::UnrootOnly;
        }

        if spawn_count != self.last_spawn_count {
            self.last_spawn_count = spawn_count;
            self.quiet_ticks = 0;
            return ColdPurgeAction::None;
        }
        self.quiet_ticks = self.quiet_ticks.saturating_add(1);

        if !self.did_post_settle_gc
            && self.quiet_ticks >= Self::STRAGGLER_QUIET_TICKS
            && self.post_settle_ticks >= Self::POST_SETTLE_GC_MIN_TICKS
        {
            self.did_post_settle_gc = true;
            return ColdPurgeAction::UnrootAndGc;
        }
        ColdPurgeAction::None
    }
}

/// Mirror the class-residency side effect of the actor spawn at `0x05A258B0`,
/// `0x05A25945` and `0x05A2595F` for the selected direct-link dino. The later
/// `IsNPCSpawnEntryAllowed` checks only already-loaded classes (`0x05A22E5F`).
/// When `track_cold_release` is true (cold hibernation spawn), newly loaded classes are tracked
/// so their `RootSet` pin from `UPrimalAssets::LoadSynchronous` (`0x052593BC`) can be cleared
/// once cold world population settles, allowing UE5's own post-spawn GC to reclaim ~90 MiB.
unsafe fn prepare_direct_spawn_class(
    base: usize,
    soft_class: *const TSoftClassPtrRaw,
    track_cold_release: bool,
) -> usize {
    type Get = unsafe extern "win64" fn(*const TSoftClassPtrRaw) -> usize;
    type Retain = unsafe extern "win64" fn(usize, usize);
    type Load = unsafe extern "win64" fn(usize, *const FSoftObjectPathRaw) -> usize;

    let path = unsafe { &(*soft_class).soft_path };
    if path.pkg_name == 0 {
        return 0;
    }
    let engine = unsafe { *((base + globals::GENGINE as usize) as *const usize) };
    let primal_globals = unsafe { *((engine + ENGINE_PRIMAL_GLOBALS_OFF) as *const usize) };
    let manager = unsafe { *((primal_globals + PRIMAL_GLOBALS_SPAWN_ASSET_MANAGER_OFF) as *const usize) };
    let get: Get = unsafe { std::mem::transmute(base + hooks::SPAWN_GET_CLASS_FN.rva as usize) };
    let retain: Retain = unsafe { std::mem::transmute(base + hooks::SPAWN_RETAIN_CLASS_FN.rva as usize) };
    let load: Load = unsafe { std::mem::transmute(base + hooks::SPAWN_LOAD_CLASS_FN.rva as usize) };
    prepare_spawn_class(
        unsafe { get(soft_class) },
        |class| {
            let tracked_cold = if let Ok(mut guard) = COLD_LOADED_CLASSES.lock() {
                if !track_cold_release {
                    if let Some(set) = guard.as_mut() {
                        set.remove(&class);
                        if set.is_empty() {
                            COLD_LOADED_PENDING.store(false, Ordering::Release);
                        }
                    }
                    false
                } else {
                    guard.as_ref().is_some_and(|set| set.contains(&class))
                }
            } else {
                false
            };
            if should_retain_direct_class(tracked_cold) {
                unsafe { retain(manager, class) };
            }
        },
        || {
            let class = unsafe { load(manager, path) };
            let counter = if class == 0 {
                &STAT_DIRECT_CLASSES_MISSING
            } else {
                &STAT_DIRECT_CLASSES_LOADED
            };
            counter.fetch_add(1, Ordering::Relaxed);
            if class != 0 && track_cold_release && COLD_PURGE_ENABLED.load(Ordering::Relaxed) {
                if let Ok(mut guard) = COLD_LOADED_CLASSES.lock() {
                    guard.get_or_insert_with(HashSet::new).insert(class);
                    COLD_LOADED_PENDING.store(true, Ordering::Release);
                }
            }
            class
        },
    )
}

unsafe fn unroot_uobject(exe_base: usize, obj: usize) -> bool {
    type FnClearFlags = unsafe extern "win64" fn(item: usize, flags: i32) -> u8;

    if exe_base == 0 || !valid_ptr(obj) || !is_range_readable(obj, UOBJECT_INTERNAL_INDEX_OFF + 4) {
        return false;
    }
    let internal_idx = unsafe { *((obj + UOBJECT_INTERNAL_INDEX_OFF) as *const i32) };
    let arr = exe_base + globals::GUOBJECT_ARRAY as usize;
    if !is_range_readable(arr, 0x18) {
        return false;
    }
    let chunks_ptr = unsafe { *(arr as *const usize) };
    let num_elements = unsafe { *((arr + 0x08) as *const i32) };
    let num_chunks = unsafe { *((arr + 0x10) as *const i32) };
    let Some((chunk_idx, elem_idx)) = uobject_item_coords(internal_idx, num_elements) else {
        return false;
    };
    if !valid_ptr(chunks_ptr)
        || num_chunks <= 0
        || chunk_idx >= (num_chunks as usize)
        || !is_range_readable(chunks_ptr + chunk_idx * 8, 8)
    {
        return false;
    }
    let chunk = unsafe { *((chunks_ptr + chunk_idx * 8) as *const usize) };
    if !valid_ptr(chunk) {
        return false;
    }
    let item = chunk + elem_idx * UOBJECT_ITEM_SIZE;
    if !is_range_readable(item, UOBJECT_ITEM_SIZE) {
        return false;
    }
    let item_obj = unsafe { *((item + 0x08) as *const usize) };
    if item_obj != obj {
        return false;
    }
    let clear_flags: FnClearFlags = unsafe { std::mem::transmute(exe_base + funcs::UOBJECT_ITEM_CLEAR_FLAGS as usize) };
    unsafe { clear_flags(item, E_INTERNAL_OBJECT_FLAGS_ROOT_SET) != 0 }
}

unsafe fn read_game_client_connections(exe_base: usize) -> i32 {
    if exe_base == 0 {
        return -1;
    }
    let gengine_slot = exe_base + globals::GENGINE as usize;
    if !is_range_readable(gengine_slot, 8) {
        return -1;
    }
    let engine = unsafe { *(gengine_slot as *const usize) };
    if !valid_ptr(engine) || !is_range_readable(engine + layout::ENGINE_WORLD_LIST_DATA, 12) {
        return -1;
    }
    let list_data = unsafe { *((engine + layout::ENGINE_WORLD_LIST_DATA) as *const usize) };
    let list_num = unsafe { *((engine + layout::ENGINE_WORLD_LIST_NUM) as *const i32) };
    if !valid_ptr(list_data) || list_num <= 0 || list_num > 64 {
        return -1;
    }
    for i in 0..(list_num as usize) {
        let ctx_slot = list_data + i * 8;
        if !is_range_readable(ctx_slot, 8) {
            continue;
        }
        let ctx = unsafe { *(ctx_slot as *const usize) };
        if !valid_ptr(ctx) || !is_range_readable(ctx, layout::WORLD_CONTEXT_CURRENT_WORLD + 8) {
            continue;
        }
        let wtype = unsafe { *((ctx + layout::WORLD_CONTEXT_WORLD_TYPE) as *const u8) };
        if wtype != layout::WORLD_TYPE_GAME {
            continue;
        }
        let world = unsafe { *((ctx + layout::WORLD_CONTEXT_CURRENT_WORLD) as *const usize) };
        if !valid_ptr(world) || !is_range_readable(world + layout::WORLD_NET_DRIVER, 8) {
            return 0;
        }
        let net_driver = unsafe { *((world + layout::WORLD_NET_DRIVER) as *const usize) };
        if !valid_ptr(net_driver) || !is_range_readable(net_driver + layout::NET_DRIVER_CLIENT_CONNECTIONS + 8, 4) {
            return 0;
        }
        return unsafe { *((net_driver + layout::NET_DRIVER_CLIENT_CONNECTIONS + 8) as *const i32) };
    }
    0
}

fn drain_cold_loaded_classes() -> Vec<usize> {
    let mut classes = Vec::new();
    if let Ok(mut guard) = COLD_LOADED_CLASSES.lock() {
        if let Some(set) = guard.as_mut() {
            classes.extend(set.drain());
        }
    }
    COLD_LOADED_PENDING.store(false, Ordering::Release);
    classes
}

/// Called from `boot_fixes::hook_gamemode_tick` on the GameThread once `STARTUP_SETTLED` is true.
/// Fast-exits on a single atomic load when no temporary cold-loaded direct-link classes are pending.
pub fn on_gamemode_tick(_game_mode: usize) {
    if !COLD_LOADED_PENDING.load(Ordering::Acquire)
        || !WAVE11_ENABLED.load(Ordering::Relaxed)
        || !COLD_PURGE_ENABLED.load(Ordering::Relaxed)
    {
        return;
    }
    let exe_base = EXE_BASE.load(Ordering::Acquire);
    if exe_base == 0 {
        return;
    }
    let pending = COLD_LOADED_CLASSES
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(HashSet::len))
        .unwrap_or(0);
    if pending == 0 {
        COLD_LOADED_PENDING.store(false, Ordering::Release);
        return;
    }
    let spawn_count = STAT_DIRECT_HIBER_SPAWNED.load(Ordering::Relaxed);
    let awakened_count = STAT_DIRECT_HIBER_AWAKENED.load(Ordering::Relaxed);
    let conns = unsafe { read_game_client_connections(exe_base) };
    let action = match COLD_PURGE_GATE.lock() {
        Ok(mut gate) => gate.on_tick(true, pending, spawn_count, awakened_count, conns),
        Err(_) => ColdPurgeAction::None,
    };

    match action {
        ColdPurgeAction::None => {}
        ColdPurgeAction::UnrootOnly => {
            let classes = drain_cold_loaded_classes();
            let mut cleared = 0u64;
            for cls in &classes {
                if unsafe { unroot_uobject(exe_base, *cls) } {
                    cleared += 1;
                }
            }
            STAT_DIRECT_CLASSES_UNROOTED.fetch_add(cleared, Ordering::Relaxed);
            log(&format!(
                "WAVE11_COLD_UNROOT phase=pre_advertise tracked={} cleared={} direct_spawned={spawn_count}",
                classes.len(),
                cleared,
            ));
        }
        ColdPurgeAction::UnrootAndGc => {
            let classes = drain_cold_loaded_classes();
            let mut cleared = 0u64;
            for cls in &classes {
                if unsafe { unroot_uobject(exe_base, *cls) } {
                    cleared += 1;
                }
            }
            STAT_DIRECT_CLASSES_UNROOTED.fetch_add(cleared, Ordering::Relaxed);
            if cleared > 0 {
                type FnCollectGcTrim = unsafe extern "win64" fn();
                let gc_trim: FnCollectGcTrim =
                    unsafe { std::mem::transmute(exe_base + funcs::ENGINE_COLLECT_GARBAGE_AND_TRIM as usize) };
                unsafe { gc_trim() };
                STAT_COLD_PURGE_GCS.fetch_add(1, Ordering::Relaxed);
            }
            log(&format!(
                "WAVE11_COLD_PURGE_GC phase=post_settle tracked={} cleared={} direct_spawned={spawn_count}",
                classes.len(),
                cleared,
            ));
        }
    }
}

fn prepare_spawn_class(resident_class: usize, retain: impl FnOnce(usize), load: impl FnOnce() -> usize) -> usize {
    if resident_class != 0 {
        retain(resident_class);
        resident_class
    } else {
        load()
    }
}

#[test]
fn direct_hibernation_preserves_the_live_spawn_class_residency() {
    let mut retained = 0;
    assert_eq!(
        prepare_spawn_class(42, |class| retained = class, || panic!("already resident")),
        42
    );
    assert_eq!(retained, 42);
    assert_eq!(prepare_spawn_class(0, |_| panic!("unloaded"), || 42), 42);
    assert_eq!(prepare_spawn_class(0, |_| panic!("missing"), || 0), 0);
}

unsafe fn set_gate(h: &HostApi, open: bool) -> i32 {
    let gate = hooks::SPAWN_ENTRY_DIRECT_LINK_GATE;
    let open_bytes = direct_link_gate_patch_bytes();
    let repl: &[u8] = if open { &open_bytes } else { gate.expected_bytes };
    unsafe {
        (h.patch_bytes_once)(
            h.exe_base + gate.rva as usize,
            gate.expected_bytes.as_ptr(),
            gate.expected_bytes.len(),
            repl.as_ptr(),
            repl.len(),
        )
    }
}

unsafe fn detour(h: &HostApi, spec: asa_abi::TargetSpec, replacement: usize, orig: &AtomicUsize) -> i32 {
    unsafe {
        (h.hook_detour)(
            h.exe_base + spec.rva as usize,
            spec.expected_bytes.as_ptr(),
            spec.expected_bytes.len(),
            replacement,
            orig,
        )
    }
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    // A new generation (cold boot or hot reload) rebuilds its manager index on first use.
    if let Ok(mut guard) = ZM_INDEX.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = COLD_LOADED_CLASSES.lock() {
        *guard = None;
    }
    COLD_LOADED_PENDING.store(false, Ordering::Release);
    if let Ok(mut gate) = COLD_PURGE_GATE.lock() {
        *gate = ColdClassPurgeGate::new();
    }
    COLD_PURGE_ENABLED.store(
        std::env::var("ASA_WAVE11_NO_PURGE").ok().as_deref() != Some("1"),
        Ordering::Release,
    );
    let env_w11 = std::env::var("ASA_WAVE11").ok();
    let env_no_hib = std::env::var("ASA_NO_HIBERNATION").ok();
    let cmdline: String = std::env::args().collect::<Vec<_>>().join(" ");
    let policy = should_enable_wave11(env_w11.as_deref(), env_no_hib.as_deref(), &cmdline);

    if !should_install_wave11_hooks(env_no_hib.as_deref(), &cmdline) {
        // Hibernation disabled: zero hooks, zero patches. Re-close gate if still open.
        let gate = hooks::SPAWN_ENTRY_DIRECT_LINK_GATE;
        let open = direct_link_gate_patch_bytes();
        let addr = h.exe_base + gate.rva as usize;
        let reopened = is_range_readable(addr, open.len())
            && unsafe { std::slice::from_raw_parts(addr as *const u8, open.len()) } == open;
        let rc = if reopened { unsafe { set_gate(h, false) } } else { 0 };
        log(&format!(
            "wave11_ram off (hibernation disabled; ASA_NO_HIBERNATION={env_no_hib:?}) gate_was_open={reopened} rc={rc}"
        ));
        return;
    }

    // Accounting detours first; they are no-ops until a direct-link entity exists.
    let rc_add = unsafe {
        detour(
            h,
            hooks::HIBER_ADD_SPAWNED_DINO,
            hook_add_spawned_dino_to_hibernation as *const () as usize,
            &ORIG_ADD_SPAWNED_DINO,
        )
    };
    let rc_wake = unsafe {
        detour(
            h,
            hooks::HIBER_AWAKEN_SPAWN_DATA,
            hook_awaken_spawn_data as *const () as usize,
            &ORIG_AWAKEN_SPAWN_DATA,
        )
    };
    let rc_resync = unsafe {
        detour(
            h,
            hooks::RESYNC_ZONE_VOLUMES_HIBER,
            hook_resync_zone_volumes_hiber as *const () as usize,
            &ORIG_RESYNC_ZONE_VOLUMES,
        )
    };
    let env_stasis = std::env::var("ASA_WAVE11_STASIS").ok();
    let plan = plan_install(policy, rc_add == 0, rc_wake == 0, rc_resync == 0);
    ACCOUNTING_ACTIVE.store(plan.accounting, Ordering::Release);
    WAVE11_ENABLED.store(plan.open_gate, Ordering::Release);

    let rc_stasis = if plan.open_gate && should_enable_stasis_rehibernation(policy, env_stasis.as_deref()) {
        unsafe {
            detour(
                h,
                hooks::PRIMAL_DINO_STASIS,
                hook_primal_dino_stasis as *const () as usize,
                &ORIG_PRIMAL_DINO_STASIS,
            )
        }
    } else {
        -1
    };
    STASIS_ENABLED.store(rc_stasis == 0, Ordering::Release);

    // Experiment switch: `ASA_WAVE11_GATE=0` keeps cold-boot cave spawns live (stock initial fill)
    // and relies on the stasis route alone.
    let want_gate = plan.open_gate && std::env::var("ASA_WAVE11_GATE").ok().as_deref() != Some("0");
    // Gate last: open only once every hook it depends on is live; otherwise force stock bytes back
    // (covers a hot reload into `ASA_WAVE11=0` after a generation that had opened it).
    let rc_gate = unsafe { set_gate(h, want_gate) };
    let gate_open = want_gate && rc_gate == 0;
    GATE_PATCHED.store(gate_open, Ordering::Release);
    if want_gate && !gate_open {
        WAVE11_ENABLED.store(false, Ordering::Release);
    }

    log(&format!(
        "wave11_ram installed: enabled={} accounting={} gate_open={gate_open} policy={policy} (ASA_WAVE11={env_w11:?} ASA_NO_HIBERNATION={env_no_hib:?}) DirectLinkGate={rc_gate} AddSpawned={rc_add} AwakenSpawn={rc_wake} StasisHiber={rc_stasis} Resync={rc_resync}",
        WAVE11_ENABLED.load(Ordering::Acquire),
        plan.accounting,
    ));
}

/// Hot-reload / unload: close the spawn gate so no direct-link spawn can enter hibernation while
/// this generation's accounting detours are detached. The next generation re-opens it if enabled.
pub fn shutdown() {
    WAVE11_ENABLED.store(false, Ordering::Release);
    STASIS_ENABLED.store(false, Ordering::Release);
    if !GATE_PATCHED.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Some(h) = host() {
        let rc = unsafe { set_gate(h, false) };
        log(&format!(
            "wave11_ram shutdown: SpawnEntry_DirectLinkGate restored rc={rc}"
        ));
    }
}

/// Sum of `DirectLinkDinoCount` over indexed direct-link managers (live + hibernated weight).
fn direct_link_count_total() -> (usize, f64) {
    let Ok(guard) = ZM_INDEX.lock() else {
        return (0, 0.0);
    };
    let Some(index) = guard.as_ref() else {
        return (0, 0.0);
    };
    let mut total = 0.0f64;
    for zm in index.ptrs() {
        if is_range_readable(zm, NPCZoneManager::DIRECT_LINK_DINO_COUNT + 4) {
            total += unsafe { NPCZoneManager::direct_link_dino_count(zm as *const u8) }.unwrap_or(0.0) as f64;
        }
    }
    (index.len(), total)
}

/// Census-only: why an entity did not decode (`spawn_num`/`actor_num` shape, header bytes, name slots).
unsafe fn undecoded_reason(hiber_mgr: usize, entity: usize) -> (String, Option<String>) {
    if !valid_ptr(entity) || !is_range_readable(entity, 0x48) {
        return ("bad_ptr".into(), None);
    }
    let spawn_num = unsafe { *((entity + ENTITY_SPAWN_BYTES_NUM_OFF) as *const i32) };
    let actor_num = unsafe { *((entity + ENTITY_ACTOR_BYTES_NUM_OFF) as *const i32) };
    let shape = format!(
        "sn{}_an{}",
        spawn_num.clamp(-1, 13),
        if actor_num > 0 { "+" } else { "0" }
    );
    let data = unsafe { *((entity + ENTITY_SPAWN_BYTES_DATA_OFF) as *const usize) };
    if spawn_num < 13 || !valid_ptr(data) || !is_range_readable(data, 13) {
        return (shape, None);
    }
    let b = unsafe { std::slice::from_raw_parts(data as *const u8, 13) };
    let Some(h) = parse_spawn_data_header(b) else {
        return (format!("{shape}_flags{:02X}", b[0]), None);
    };
    let num = if is_range_readable(hiber_mgr + HIBER_NAME_TABLE_NUM_OFF, 4) {
        unsafe { *((hiber_mgr + HIBER_NAME_TABLE_NUM_OFF) as *const i32) }
    } else {
        -1
    };
    let slot = |idx: i16| {
        if idx < 0 {
            "neg"
        } else if (idx as i32) < num {
            "in"
        } else {
            "out"
        }
    };
    (
        format!(
            "{shape}_hdr{:02X}_zm_{}_cls_{}_tbl{num}",
            h.flags,
            slot(h.zm_table_idx),
            slot(h.cls_table_idx)
        ),
        Some(b.iter().map(|x| format!("{x:02X}")).collect::<String>()),
    )
}

/// Opt-in (`ASA_WAVE11_CENSUS=<file>`): hibernated spawn-data entities per zone manager, so an A/B
/// can show exactly which spawners gained or lost dinos.
fn dump_zm_census(out: &str) {
    let exe_base = EXE_BASE.load(Ordering::Acquire);
    let hiber_mgr = LAST_HIBER_MGR.load(Ordering::Acquire);
    if exe_base == 0 || !valid_ptr(hiber_mgr) || !is_range_readable(hiber_mgr + HIBER_ENTITIES_DATA_OFF, 16) {
        return;
    }
    let ent_data = unsafe { *((hiber_mgr + HIBER_ENTITIES_DATA_OFF) as *const usize) };
    let ent_num = unsafe { *((hiber_mgr + HIBER_ENTITIES_NUM_OFF) as *const i32) };
    if !valid_ptr(ent_data)
        || ent_num <= 0
        || ent_num > 2_000_000
        || !is_range_readable(ent_data, hiber_entity_slot_offset(ent_num as usize))
    {
        return;
    }
    let mut by_zm: HashMap<String, u32> = HashMap::new();
    let mut undecoded = 0u32;
    let mut reasons: HashMap<String, u32> = HashMap::new();
    let mut samples: Vec<String> = Vec::new();
    let mut by_cls: HashMap<String, u32> = HashMap::new();
    for i in 0..ent_num as usize {
        let ent = unsafe { *((ent_data + hiber_entity_slot_offset(i)) as *const usize) };
        match unsafe { decode_spawn_data_entity_names(exe_base, hiber_mgr, ent) } {
            Some((zm, cls)) => {
                *by_zm.entry(zm).or_insert(0) += 1;
                *by_cls.entry(cls).or_insert(0) += 1;
            }
            None => {
                undecoded += 1;
                let (why, sample) = unsafe { undecoded_reason(hiber_mgr, ent) };
                if let Some(smp) = sample {
                    if samples.len() < 8 {
                        samples.push(format!("{why}:{smp}"));
                    }
                }
                *reasons.entry(why).or_insert(0) += 1;
            }
        }
    }
    let mut rs: Vec<(String, u32)> = reasons.into_iter().collect();
    rs.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    rs.truncate(40);
    let reasons_json = rs
        .iter()
        .map(|(k, v)| format!("\"{}\": {v}", json_escape(k)))
        .collect::<Vec<_>>()
        .join(", ");
    let mut rows: Vec<(String, u32)> = by_zm.into_iter().collect();
    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let samples_json = samples
        .iter()
        .map(|x| format!("\"{}\"", json_escape(x)))
        .collect::<Vec<_>>()
        .join(", ");
    let mut j = format!("{{\"entities\": {ent_num}, \"undecoded\": {undecoded}, \"reasons\": {{{reasons_json}}}, \"samples\": [{samples_json}], \"by_zm\": {{");
    for (i, (k, v)) in rows.iter().enumerate() {
        if i > 0 {
            j.push_str(", ");
        }
        j.push_str(&format!("\"{}\": {v}", json_escape(k)));
    }
    // Per-spawner state: [name, enabled, cur(GetCurrentNumNPC), desired, spawned, consecutive fails].
    j.push_str("}, \"spawners\": [");
    let get_cur: unsafe extern "C" fn(usize) -> i32 =
        unsafe { std::mem::transmute(exe_base + funcs::GET_CURRENT_NUM_NPC as usize) };
    let mut first = true;
    unsafe {
        for_each_zone_manager(exe_base, |zm| {
            if !is_range_readable(zm, NPCZoneManager::B_IS_PATROL_MANAGER + 1) {
                return;
            }
            let zp = zm as *const u8;
            let name = read_obj_fname(exe_base, zm).unwrap_or_else(|| "?".into());
            let en = NPCZoneManager::b_enabled(zp).unwrap_or(false);
            let cur = if en { get_cur(zm) } else { -1 };
            let desired = NPCZoneManager::use_desired_number_of_npc(zp).unwrap_or(-1);
            let spawned = asa_sdk::read_field::<i32>(zp, NPCZoneManager::NUM_NPC_SPAWNED).unwrap_or(-1);
            let fails = asa_sdk::read_field::<i32>(zp, NPCZoneManager::NUM_SPAWN_FAILURES).unwrap_or(-1);
            if !first {
                j.push_str(", ");
            }
            first = false;
            j.push_str(&format!(
                "[\"{}\", {}, {cur}, {desired}, {spawned}, {fails}]",
                json_escape(&name),
                en as u8
            ));
        })
    };
    j.push_str("], \"by_cls\": {");
    let mut crow: Vec<(String, u32)> = by_cls.into_iter().collect();
    crow.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (i, (k, v)) in crow.iter().enumerate() {
        if i > 0 {
            j.push_str(", ");
        }
        j.push_str(&format!("\"{}\": {v}", json_escape(k)));
    }
    j.push_str("}}\n");
    let _ = std::fs::write(out, j);
}

pub fn flush_stats() {
    // This is called by CheckIncreaseNPC on the game thread, while engine
    // objects and hibernation storage are still live.
    #[cfg(windows)]
    if host().is_some_and(|h| unsafe { GetCurrentThreadId() } == h.main_tid) {
        if let Ok(out) = std::env::var("ASA_WAVE11_CENSUS") {
            if !out.is_empty() {
                dump_zm_census(&out);
            }
        }
    }
    if host().is_none() {
        return;
    }
    let (zms, dl_total) = direct_link_count_total();
    log(&format!(
        "WAVE11_STATS enabled={} accounting={} gate_open={} direct_spawned={} direct_awakened={} stasis_hiber={} stasis_skip={} resync_runs={} zm_index_builds={} indexed_zms={zms} direct_link_count_total={dl_total:.1} volume_charges_skipped={} density_zeroed={} stasis_rehiber={} direct_classes_loaded={} direct_classes_missing={} direct_classes_unrooted={} cold_purge_gcs={}",
        WAVE11_ENABLED.load(Ordering::Relaxed),
        ACCOUNTING_ACTIVE.load(Ordering::Relaxed),
        GATE_PATCHED.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_SPAWNED.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_AWAKENED.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_STASIS.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_STASIS_SKIP.load(Ordering::Relaxed),
        STAT_RESYNC_RUNS.load(Ordering::Relaxed),
        STAT_ZM_INDEX_BUILDS.load(Ordering::Relaxed),
        STAT_VOLUME_CHARGES_SKIPPED.load(Ordering::Relaxed),
        STAT_DENSITY_ZEROED.load(Ordering::Relaxed),
        STASIS_ENABLED.load(Ordering::Relaxed),
        STAT_DIRECT_CLASSES_LOADED.load(Ordering::Relaxed),
        STAT_DIRECT_CLASSES_MISSING.load(Ordering::Relaxed),
        STAT_DIRECT_CLASSES_UNROOTED.load(Ordering::Relaxed),
        STAT_COLD_PURGE_GCS.load(Ordering::Relaxed),
    ));
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
}

// ---------------------------------------------------------------------------
// Opt-in Forensic Dino/Spawner Audit (`ASA_DINO_AUDIT=1` or `ASA_MEM_AUDIT=1`)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DinoHiberBlockers {
    pub total_live_dinos: u64,
    pub stasised: u64,
    pub prevent_hibernation: u64,
    pub is_map_actor: u64,
    pub tamed_team: u64,
    pub has_inventory: u64,
    pub is_ocean_mgr_dino: u64,
    pub has_direct_link_zm: u64,
    pub zm_force_prevent_hiber: u64,
    pub zm_directly_link: u64,
    pub zm_is_cave_mgr: u64,
    pub zm_prevent_saving: u64,
    pub is_baby: u64,
    pub is_parent_wild: u64,
    pub no_flag_blocker: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ZoneMgrSummary {
    pub total: u64,
    pub enabled: u64,
    pub force_prevent_hiber: u64,
    pub directly_link: u64,
    pub is_cave_mgr: u64,
    pub prevent_saving: u64,
    pub is_patrol_mgr: u64,
    pub total_direct_linked_dinos: u64,
    pub total_linked_zone_volumes: u64,
    pub directly_link_with_volumes: u64,
    pub directly_link_no_volumes: u64,
}

pub fn dump_dino_audit(exe_base: usize, out_path: &Path) {
    if exe_base == 0 {
        return;
    }
    let dino_cls_addr = exe_base + globals::CLASS_PRIMAL_DINO_CHAR as usize;
    let zm_cls_addr = exe_base + globals::CLASS_NPC_ZONE_MANAGER as usize;
    if !is_range_readable(dino_cls_addr, 8) || !is_range_readable(zm_cls_addr, 8) {
        return;
    }
    let dino_cls = unsafe { *(dino_cls_addr as *const usize) };
    let zm_cls = unsafe { *(zm_cls_addr as *const usize) };
    if !valid_ptr(dino_cls) || !valid_ptr(zm_cls) {
        return;
    }

    let arr = exe_base + globals::GUOBJECT_ARRAY as usize;
    if !is_range_readable(arr, 0x20) {
        return;
    }
    let chunks_ptr = unsafe { *(arr as *const usize) };
    let num_elements = unsafe { *((arr + 0x08) as *const i32) };
    let num_chunks = unsafe { *((arr + 0x10) as *const i32) };
    if !valid_ptr(chunks_ptr) || num_elements <= 0 || num_chunks <= 0 || num_chunks > 1024 {
        return;
    }
    let num_chunks = num_chunks as usize;
    let total_elems = (num_elements as usize).min(num_chunks * ITEMS_PER_CHUNK);
    if !is_range_readable(chunks_ptr, num_chunks * 8) {
        return;
    }

    let mut cls_cache: HashMap<usize, u8> = HashMap::with_capacity(2048);
    let mut d = DinoHiberBlockers::default();
    let mut z = ZoneMgrSummary::default();
    let mut by_species_mask: HashMap<(String, u16), u64> = HashMap::new();
    let mut top_zms: Vec<(String, i32, f32, i32, i32, bool, bool, bool, bool)> = Vec::new();

    for c in 0..num_chunks {
        let base_idx = c * ITEMS_PER_CHUNK;
        if base_idx >= total_elems {
            break;
        }
        let chunk = unsafe { *((chunks_ptr + c * 8) as *const usize) };
        if !valid_ptr(chunk) || !is_range_readable(chunk, ITEMS_PER_CHUNK * UOBJECT_ITEM_SIZE) {
            continue;
        }
        let limit = (total_elems - base_idx).min(ITEMS_PER_CHUNK);
        for i in 0..limit {
            let obj = unsafe { *((chunk + i * UOBJECT_ITEM_SIZE + 0x08) as *const usize) };
            if !valid_ptr(obj) || !is_range_readable(obj, 0x28) {
                continue;
            }
            let obj_flags = unsafe { *((obj + UOBJECT_FLAGS_OFF) as *const u32) };
            if (obj_flags & (RF_CLASS_DEFAULT_OBJECT | RF_ARCHETYPE_OBJECT)) != 0 {
                continue;
            }
            let cls = unsafe { *((obj + UOBJECT_CLASS_OFF) as *const usize) };
            if !valid_ptr(cls) {
                continue;
            }
            let kind = *cls_cache.entry(cls).or_insert_with(|| unsafe {
                if is_subclass(cls, dino_cls) {
                    1
                } else if is_subclass(cls, zm_cls) {
                    2
                } else {
                    0
                }
            });

            if kind == 1 && is_range_readable(obj, PrimalDinoCharacter::B_IS_OCEAN_MANAGER_DINO + 1) {
                let p = obj as *const u8;
                d.total_live_dinos += 1;
                let stasised = unsafe { PrimalDinoCharacter::b_stasised(p) }.unwrap_or(false);
                let prev_h = unsafe { PrimalDinoCharacter::b_prevent_hibernation(p) }.unwrap_or(false);
                let map_act = unsafe { PrimalDinoCharacter::b_is_map_actor(p) }.unwrap_or(false);
                let team = unsafe { PrimalDinoCharacter::targeting_team(p) }.unwrap_or(0);
                let inv = unsafe { PrimalDinoCharacter::my_inventory_component(p) }.map_or(0, |q| q as usize);
                let ocean = unsafe { PrimalDinoCharacter::b_is_ocean_manager_dino(p) }.unwrap_or(false);
                let baby = unsafe { PrimalDinoCharacter::b_is_baby(p) }.unwrap_or(false);
                let parent = unsafe { PrimalDinoCharacter::b_is_parent_wild_dino(p) }.unwrap_or(false);
                let zm = unsafe { PrimalDinoCharacter::direct_link_npc_zone_manager(p) }.map_or(0, |q| q as usize);

                if stasised {
                    d.stasised += 1;
                }
                if prev_h {
                    d.prevent_hibernation += 1;
                }
                if map_act {
                    d.is_map_actor += 1;
                }
                if team >= WILD_TEAM_THRESHOLD {
                    d.tamed_team += 1;
                }
                if inv != 0 {
                    d.has_inventory += 1;
                }
                if ocean {
                    d.is_ocean_mgr_dino += 1;
                }
                if baby {
                    d.is_baby += 1;
                }
                if parent {
                    d.is_parent_wild += 1;
                }

                let mut mask: u16 = 0;
                if prev_h {
                    mask |= 1 << 0;
                }
                if map_act {
                    mask |= 1 << 1;
                }
                if team >= WILD_TEAM_THRESHOLD {
                    mask |= 1 << 2;
                }
                if inv != 0 {
                    mask |= 1 << 3;
                }
                if ocean {
                    mask |= 1 << 4;
                }
                if !stasised {
                    mask |= 1 << 5;
                }

                if valid_ptr(zm) && is_range_readable(zm, NPCZoneManager::B_IS_CAVE_MANAGER + 1) {
                    let zp = zm as *const u8;
                    d.has_direct_link_zm += 1;
                    mask |= 1 << 6;
                    if unsafe { NPCZoneManager::b_force_prevent_hibernation(zp) }.unwrap_or(false) {
                        d.zm_force_prevent_hiber += 1;
                        mask |= 1 << 7;
                    }
                    if unsafe { NPCZoneManager::b_directly_link_dino_count(zp) }.unwrap_or(false) {
                        d.zm_directly_link += 1;
                        mask |= 1 << 8;
                    }
                    if unsafe { NPCZoneManager::b_is_cave_manager(zp) }.unwrap_or(false) {
                        d.zm_is_cave_mgr += 1;
                        mask |= 1 << 9;
                    }
                    if unsafe { NPCZoneManager::b_npc_prevent_saving(zp) }.unwrap_or(false) {
                        d.zm_prevent_saving += 1;
                        mask |= 1 << 10;
                    }
                }
                if (mask & 0x1F) == 0 {
                    d.no_flag_blocker += 1;
                }

                let sp = if is_range_readable(cls, 0x20) {
                    resolve_fname(exe_base, unsafe { *((cls + UOBJECT_NAME_COMP_OFF) as *const u32) })
                        .unwrap_or_else(|| "?".to_string())
                } else {
                    "?".to_string()
                };
                *by_species_mask.entry((sp, mask)).or_insert(0) += 1;
            } else if kind == 2 && is_range_readable(obj, NPCZoneManager::B_IS_PATROL_MANAGER + 1) {
                let zp = obj as *const u8;
                z.total += 1;
                let en = unsafe { NPCZoneManager::b_enabled(zp) }.unwrap_or(false);
                let fph = unsafe { NPCZoneManager::b_force_prevent_hibernation(zp) }.unwrap_or(false);
                let dl = unsafe { NPCZoneManager::b_directly_link_dino_count(zp) }.unwrap_or(false);
                let cave = unsafe { NPCZoneManager::b_is_cave_manager(zp) }.unwrap_or(false);
                let psav = unsafe { NPCZoneManager::b_npc_prevent_saving(zp) }.unwrap_or(false);
                let pat = unsafe { NPCZoneManager::b_is_patrol_manager(zp) }.unwrap_or(false);
                let dl_cnt = unsafe { NPCZoneManager::direct_link_dino_count(zp) }.unwrap_or(0.0);
                let linked_dinos =
                    unsafe { asa_sdk::read_field::<asa_sdk::TArrayRaw>(zp, NPCZoneManager::DIRECT_LINKED_DINOS) }
                        .map_or(0, |a| a.count.max(0));
                let linked_vols =
                    unsafe { asa_sdk::read_field::<asa_sdk::TArrayRaw>(zp, NPCZoneManager::LINKED_ZONE_VOLUMES) }
                        .map_or(0, |a| a.count.max(0));
                let desired = unsafe { NPCZoneManager::use_desired_number_of_npc(zp) }.unwrap_or(0);

                if en {
                    z.enabled += 1;
                }
                if fph {
                    z.force_prevent_hiber += 1;
                }
                if dl {
                    z.directly_link += 1;
                    if linked_vols > 0 {
                        z.directly_link_with_volumes += 1;
                    } else {
                        z.directly_link_no_volumes += 1;
                    }
                }
                if cave {
                    z.is_cave_mgr += 1;
                }
                if psav {
                    z.prevent_saving += 1;
                }
                if pat {
                    z.is_patrol_mgr += 1;
                }
                z.total_direct_linked_dinos += linked_dinos as u64;
                z.total_linked_zone_volumes += linked_vols as u64;

                if linked_dinos > 0 || dl_cnt > 0.0 || fph || cave || dl {
                    let nm = unsafe { read_obj_fname(exe_base, obj) }.unwrap_or_else(|| "?".to_string());
                    top_zms.push((nm, linked_dinos, dl_cnt, desired, linked_vols, fph, dl, cave, psav));
                }
            }
        }
    }

    let mut sp_vec: Vec<(String, u16, u64)> = by_species_mask.into_iter().map(|((s, m), c)| (s, m, c)).collect();
    sp_vec.sort_unstable_by(|a, b| b.2.cmp(&a.2));
    sp_vec.truncate(60);

    top_zms.sort_unstable_by(|a, b| {
        b.2.total_cmp(&a.2)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.3.cmp(&a.3))
    });
    top_zms.truncate(60);

    log(&format!(
        "DINO_AUDIT live={} stasised={} prev_hiber={} map_act={} tamed={} has_inv={} ocean={} direct_zm={} (zm_fph={} zm_dl={} zm_cave={} zm_psav={}) no_flag_blocker={} | ZM total={} en={} fph={} dl={} (vols={}/novols={}) cave={} psav={} patrol={} direct_linked_dinos={}",
        d.total_live_dinos, d.stasised, d.prevent_hibernation, d.is_map_actor, d.tamed_team,
        d.has_inventory, d.is_ocean_mgr_dino, d.has_direct_link_zm,
        d.zm_force_prevent_hiber, d.zm_directly_link, d.zm_is_cave_mgr, d.zm_prevent_saving,
        d.no_flag_blocker,
        z.total, z.enabled, z.force_prevent_hiber, z.directly_link,
        z.directly_link_with_volumes, z.directly_link_no_volumes,
        z.is_cave_mgr, z.prevent_saving, z.is_patrol_mgr, z.total_direct_linked_dinos
    ));

    let mut j = String::with_capacity(8192);
    j.push_str("{\n");
    j.push_str(&format!(
        "  \"dinos\": {{\"total\": {}, \"stasised\": {}, \"prevent_hibernation\": {}, \"is_map_actor\": {}, \"tamed_team\": {}, \"has_inventory\": {}, \"is_ocean_mgr_dino\": {}, \"has_direct_link_zm\": {}, \"zm_force_prevent_hiber\": {}, \"zm_directly_link\": {}, \"zm_is_cave_mgr\": {}, \"zm_prevent_saving\": {}, \"is_baby\": {}, \"is_parent_wild\": {}, \"no_flag_blocker\": {}}},\n",
        d.total_live_dinos, d.stasised, d.prevent_hibernation, d.is_map_actor, d.tamed_team,
        d.has_inventory, d.is_ocean_mgr_dino, d.has_direct_link_zm,
        d.zm_force_prevent_hiber, d.zm_directly_link, d.zm_is_cave_mgr, d.zm_prevent_saving,
        d.is_baby, d.is_parent_wild, d.no_flag_blocker
    ));
    j.push_str(&format!(
        "  \"zone_managers\": {{\"total\": {}, \"enabled\": {}, \"force_prevent_hiber\": {}, \"directly_link\": {}, \"directly_link_with_volumes\": {}, \"directly_link_no_volumes\": {}, \"is_cave_mgr\": {}, \"prevent_saving\": {}, \"is_patrol_mgr\": {}, \"total_direct_linked_dinos\": {}, \"total_linked_zone_volumes\": {}}},\n",
        z.total, z.enabled, z.force_prevent_hiber, z.directly_link,
        z.directly_link_with_volumes, z.directly_link_no_volumes,
        z.is_cave_mgr, z.prevent_saving, z.is_patrol_mgr,
        z.total_direct_linked_dinos, z.total_linked_zone_volumes
    ));
    j.push_str("  \"top_species_masks\": [\n");
    for (i, (sp, m, c)) in sp_vec.iter().enumerate() {
        let comma = if i + 1 < sp_vec.len() { "," } else { "" };
        j.push_str(&format!(
            "    {{\"species\": \"{}\", \"mask\": \"0x{:04X}\", \"count\": {c}}}{comma}\n",
            json_escape(sp),
            m
        ));
    }
    j.push_str("  ],\n  \"top_zone_managers\": [\n");
    for (i, (nm, ld, dl_cnt, des, vols, fph, dl, cave, psav)) in top_zms.iter().enumerate() {
        let comma = if i + 1 < top_zms.len() { "," } else { "" };
        j.push_str(&format!(
            "    {{\"name\": \"{}\", \"linked_dinos\": {ld}, \"direct_link_count\": {:.2}, \"desired\": {des}, \"vols\": {vols}, \"fph\": {fph}, \"dl\": {dl}, \"cave\": {cave}, \"psav\": {psav}}}{comma}\n",
            json_escape(nm),
            dl_cnt
        ));
    }
    j.push_str("  ]\n}\n");
    let _ = std::fs::write(out_path, j);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave11_policy_is_default_on_and_honors_all_opt_outs() {
        // Default ON when ASA_WAVE11 is unset or =1.
        assert!(should_enable_wave11(None, None, "ArkAscendedServer.exe TheIsland_WP"));
        assert!(should_enable_wave11(
            Some("1"),
            None,
            "ArkAscendedServer.exe TheIsland_WP"
        ));
        // Explicit ASA_WAVE11=0 closes the spawn gate while keeping save-compat accounting hooks.
        assert!(!should_enable_wave11(
            Some("0"),
            None,
            "ArkAscendedServer.exe TheIsland_WP"
        ));
        assert!(should_install_wave11_hooks(None, "ArkAscendedServer.exe TheIsland_WP"));
        // Disabling hibernation disables both policy and hooks.
        assert!(!should_enable_wave11(
            None,
            Some("1"),
            "ArkAscendedServer.exe TheIsland_WP"
        ));
        assert!(!should_install_wave11_hooks(
            Some("1"),
            "ArkAscendedServer.exe TheIsland_WP"
        ));
        assert!(!should_enable_wave11(
            None,
            None,
            "ArkAscendedServer.exe TheIsland_WP -PreventHibernation"
        ));
        assert!(!should_enable_wave11(
            Some("1"),
            None,
            "ArkAscendedServer.exe TheIsland_WP -PreventHibernation"
        ));
        assert!(!should_install_wave11_hooks(
            None,
            "ArkAscendedServer.exe TheIsland_WP -PreventHibernation"
        ));
    }

    #[test]
    fn verified_wave11_patch_and_detour_byte_lengths() {
        let repl = direct_link_gate_patch_bytes();
        assert_eq!(repl.len(), hooks::SPAWN_ENTRY_DIRECT_LINK_GATE.expected_bytes.len());
        assert_eq!(&repl[..7], &hooks::SPAWN_ENTRY_DIRECT_LINK_GATE.expected_bytes[..7]);
        assert_eq!(&repl[7..], &[0x90, 0x90]);
        assert!(hooks::HIBER_ADD_SPAWNED_DINO.expected_bytes.len() >= 14);
        assert!(hooks::HIBER_AWAKEN_SPAWN_DATA.expected_bytes.len() >= 14);
        assert!(hooks::PRIMAL_DINO_STASIS.expected_bytes.len() >= 14);
        assert!(hooks::RESYNC_ZONE_VOLUMES_HIBER.expected_bytes.len() >= 14);
    }

    #[test]
    fn direct_link_zm_and_stasis_eligibility_protect_tamed_boss_patrol_and_baby_dinos() {
        assert!(is_direct_link_zm_eligible(true, false, false, false));
        assert!(!is_direct_link_zm_eligible(false, false, false, false));
        assert!(!is_direct_link_zm_eligible(true, true, false, false)); // patrol
        assert!(!is_direct_link_zm_eligible(true, false, true, false)); // force prevent hiber
        assert!(!is_direct_link_zm_eligible(true, false, false, true)); // boss/no-save

        let base = StasisDinoEligibility {
            wave11_enabled: true,
            g_hibernation_enabled: true,
            b_prevent_hibernation: true,
            b_incremented_direct_link: true,
            cdo_prevent_hibernation: false,
            targeting_team: 3,
            b_is_map_actor: false,
            has_inventory: false,
            b_is_ocean_mgr_dino: false,
            b_is_baby: false,
            b_is_parent_wild_dino: false,
            zm_eligible: true,
        };
        assert!(should_allow_direct_link_stasis_hibernation(&base));
        // Tamed dino must NEVER hibernate
        assert!(!should_allow_direct_link_stasis_hibernation(&StasisDinoEligibility {
            targeting_team: 50_000,
            ..base
        }));
        // Species with CDO bPreventHibernation=true (e.g. boss/special) must NEVER hibernate
        assert!(!should_allow_direct_link_stasis_hibernation(&StasisDinoEligibility {
            cdo_prevent_hibernation: true,
            ..base
        }));
        // Wild baby / parent pair stays untouched
        assert!(!should_allow_direct_link_stasis_hibernation(&StasisDinoEligibility {
            b_is_baby: true,
            ..base
        }));
        assert!(!should_allow_direct_link_stasis_hibernation(&StasisDinoEligibility {
            b_is_parent_wild_dino: true,
            ..base
        }));
        // Inventory / map actor / ocean manager / Wave11 disabled all stay untouched
        assert!(!should_allow_direct_link_stasis_hibernation(&StasisDinoEligibility {
            has_inventory: true,
            ..base
        }));
        assert!(!should_allow_direct_link_stasis_hibernation(&StasisDinoEligibility {
            wave11_enabled: false,
            ..base
        }));
    }

    #[test]
    fn ue_fname_path_and_spawn_data_header_parsing_match_engine_format() {
        assert_eq!(
            format_ue_fname("NPCZoneManagerBlueprint_Cave", 0),
            "NPCZoneManagerBlueprint_Cave"
        );
        assert_eq!(
            format_ue_fname("NPCZoneManagerBlueprint_Cave", 1),
            "NPCZoneManagerBlueprint_Cave_0"
        );
        assert_eq!(
            format_ue_fname("NPCZoneManagerBlueprint_Cave", 42),
            "NPCZoneManagerBlueprint_Cave_41"
        );

        let chain = vec![
            "/Game/Maps/TheIslandSubMaps/TheIsland_WP".to_string(),
            "TheIsland_WP".to_string(),
            "PersistentLevel".to_string(),
            "NPCZoneManagerBlueprint_Cave_C_12".to_string(),
        ];
        assert_eq!(
            format_ue_path_from_chain(&chain),
            "/Game/Maps/TheIslandSubMaps/TheIsland_WP.TheIsland_WP:PersistentLevel.NPCZoneManagerBlueprint_Cave_C_12"
        );

        let mut buf = [0u8; 16];
        buf[0] = 0x81; // compact flag
        buf[1..3].copy_from_slice(&7i16.to_le_bytes());
        buf[3..7].copy_from_slice(&13u32.to_le_bytes());
        buf[7..9].copy_from_slice(&42i16.to_le_bytes());
        buf[9..13].copy_from_slice(&0u32.to_le_bytes());
        let hdr = parse_spawn_data_header(&buf).expect("valid header");
        assert_eq!(hdr.flags, 0x81);
        assert_eq!(hdr.zm_table_idx, 7);
        assert_eq!(hdr.zm_number, 13);
        assert_eq!(hdr.cls_table_idx, 42);
        assert_eq!(hdr.cls_number, 0);

        // Reject invalid flag or truncated buffer
        assert_eq!(parse_spawn_data_header(&buf[..12]), None);
        buf[0] = 0x00;
        assert_eq!(parse_spawn_data_header(&buf), None);
    }

    #[test]
    fn direct_link_count_conserves_exact_weight_across_full_lifecycle() {
        let mut m = DirectLinkCountModel::default();
        let w = 0.4f32;
        // Cold boot spawns 70 cave spiders straight into hibernation -> DirectLinkDinoCount = 28.0
        for _ in 0..70 {
            m.on_spawn_to_hibernation(w);
        }
        assert_eq!(m.hibernated_spawn_data, 70);
        assert!((m.direct_link_count - 28.0).abs() < 1e-4);

        // Player enters cave: 10 spiders wake cleanly (net count unchanged = 28.0)
        for _ in 0..10 {
            m.on_awaken_spawn_data(w, true);
        }
        assert_eq!(m.hibernated_spawn_data, 60);
        assert_eq!(m.live_count, 10);
        assert!((m.direct_link_count - 28.0).abs() < 1e-4);

        // 1 awaken fails to spawn (e.g. blocked): count drops by 0.4 so spawner can replace it
        m.on_awaken_spawn_data(w, false);
        assert_eq!(m.hibernated_spawn_data, 59);
        assert!((m.direct_link_count - 27.6).abs() < 1e-4);

        // Player kills 3 live spiders -> count drops by 1.2 to 26.4
        for _ in 0..3 {
            m.on_real_kill(w);
        }
        assert_eq!(m.live_count, 7);
        assert!((m.direct_link_count - 26.4).abs() < 1e-4);

        // Player leaves cave: remaining 7 live spiders stasis -> hibernate into actor entities (count stays 26.4!)
        for _ in 0..7 {
            m.on_stasis_hibernate(w);
        }
        assert_eq!(m.live_count, 0);
        assert_eq!(m.hibernated_actor, 7);
        assert!((m.direct_link_count - 26.4).abs() < 1e-4);

        // Player returns to cave: 7 actor-hibernated spiders wake (count stays 26.4!)
        for _ in 0..7 {
            m.on_awaken_actor();
        }
        assert_eq!(m.live_count, 7);
        assert_eq!(m.hibernated_actor, 0);
        assert!((m.direct_link_count - 26.4).abs() < 1e-4);
    }

    #[test]
    fn install_plan_never_opens_gate_without_accounting() {
        // Default-on, all hooks live -> gate open with accounting.
        assert_eq!(
            plan_install(true, true, true, true),
            InstallPlan {
                accounting: true,
                open_gate: true
            }
        );
        // ASA_WAVE11=0 keeps save-compat accounting but closes the gate.
        assert_eq!(
            plan_install(false, true, true, true),
            InstallPlan {
                accounting: true,
                open_gate: false
            }
        );
        // Any accounting detour failing keeps the gate shut, whatever the policy.
        for (a, w, r) in [(false, true, true), (true, false, true), (true, true, false)] {
            let p = plan_install(true, a, w, r);
            assert!(!p.accounting && !p.open_gate, "{a} {w} {r}");
        }
        // Stasis re-hibernation is opt-in and never without the policy.
        assert!(!should_enable_stasis_rehibernation(true, None));
        assert!(!should_enable_stasis_rehibernation(true, Some("0")));
        assert!(should_enable_stasis_rehibernation(true, Some("1")));
        assert!(!should_enable_stasis_rehibernation(false, Some("1")));
    }

    #[test]
    fn zm_index_resolves_path_and_unique_leaf_and_rejects_ambiguous_leaf() {
        let mut ix = ZmNameIndex::default();
        let p1 = "/Game/Maps/TheIsland_WP.TheIsland_WP:PersistentLevel.NPCZoneManagerBlueprint_Cave_C_12";
        ix.insert(Some(p1), Some("NPCZoneManagerBlueprint_Cave_C_12"), 0x1000);
        ix.insert(None, Some("Water_ZM_C_3"), 0x2000);
        // Same leaf in two different levels -> leaf ambiguous, path still exact.
        let pa = "/Game/A.A:PersistentLevel.Dup_ZM_C_1";
        let pb = "/Game/B.B:PersistentLevel.Dup_ZM_C_1";
        ix.insert(Some(pa), Some("Dup_ZM_C_1"), 0x3000);
        ix.insert(Some(pb), Some("Dup_ZM_C_1"), 0x4000);
        // Re-inserting the same ptr is idempotent and does not mark its leaf ambiguous.
        ix.insert(Some(p1), Some("NPCZoneManagerBlueprint_Cave_C_12"), 0x1000);

        assert_eq!(ix.len(), 4);
        assert!(ix.contains_ptr(0x2000) && !ix.contains_ptr(0x5000));
        assert_eq!(ix.lookup(&p1.to_ascii_uppercase()), Some(0x1000));
        assert_eq!(ix.lookup("NPCZoneManagerBlueprint_Cave_C_12"), Some(0x1000));
        assert_eq!(ix.lookup("/Other/Level.L:PersistentLevel.water_zm_c_3"), Some(0x2000));
        assert_eq!(ix.lookup(pa), Some(0x3000));
        assert_eq!(ix.lookup(pb), Some(0x4000));
        assert_eq!(ix.lookup("Dup_ZM_C_1"), None);
        assert_eq!(ix.lookup("NPCZoneManagerBlueprint_Grassland_C_0"), None);
        assert_eq!(ue_path_leaf(p1), "npczonemanagerblueprint_cave_c_12");
        assert_eq!(ue_path_leaf("Leaf_C_0"), "leaf_c_0");
    }

    #[test]
    fn opt_out_on_wave11_save_keeps_counts_exact_via_resync_and_wake_accounting() {
        // Wave 11 save: 50 spiders (w=0.4) hibernated as spawn data. Reboot with ASA_WAVE11=0:
        // The engine has already restored the saved count. Each wake trades
        // one hibernated dino for a live dino with the same CDO weight.
        let mut m = DirectLinkCountModel {
            hibernated_spawn_data: 50,
            direct_link_count: 20.0,
            ..Default::default()
        };
        for _ in 0..50 {
            m.on_awaken_spawn_data(0.4, true);
        }
        assert_eq!((m.hibernated_spawn_data, m.live_count), (0, 50));
        assert!((m.direct_link_count - 20.0).abs() < 1e-4);
    }

    #[test]
    fn hibernation_entities_use_16_byte_tset_slots() {
        // Live census before the fix: exactly half of 13,111 slots read as "bad_ptr" because an
        // 8-byte stride lands on every slot's HashNextId/HashIndex word and stops at the midpoint.
        assert_eq!(hiber_entity_slot_offset(0), 0);
        assert_eq!(hiber_entity_slot_offset(1), 16);
        assert_eq!(hiber_entity_slot_offset(13_111), 13_111 * 16);
    }

    #[test]
    fn sanitize_dino_weight_rejects_nan_zero_and_negative() {
        assert_eq!(sanitize_dino_weight(0.4), 0.4);
        assert_eq!(sanitize_dino_weight(1.0), 1.0);
        assert_eq!(sanitize_dino_weight(0.0), 1.0);
        assert_eq!(sanitize_dino_weight(-2.0), 1.0);
        assert_eq!(sanitize_dino_weight(f32::NAN), 1.0);
        assert_eq!(sanitize_dino_weight(f32::INFINITY), 1.0);
    }

    #[test]
    fn uobject_item_coords_decodes_chunk_and_slot_and_rejects_out_of_bounds() {
        assert_eq!(uobject_item_coords(0, 200_000), Some((0, 0)));
        assert_eq!(uobject_item_coords(65_535, 200_000), Some((0, 65_535)));
        assert_eq!(uobject_item_coords(65_536, 200_000), Some((1, 0)));
        assert_eq!(uobject_item_coords(199_999, 200_000), Some((3, 3391)));
        assert_eq!(uobject_item_coords(-1, 200_000), None);
        assert_eq!(uobject_item_coords(200_000, 200_000), None);
        assert_eq!(uobject_item_coords(0, 0), None);
        assert_eq!(uobject_item_coords(5, -10), None);
    }

    #[test]
    fn cold_class_purge_gate_unroots_before_advertise_and_gcs_only_idle_stragglers() {
        assert!(should_retain_direct_class(false));
        assert!(!should_retain_direct_class(true));

        let mut gate = ColdClassPurgeGate::new();
        // Before startup settles: never unroot.
        assert_eq!(gate.on_tick(false, 28, 1800, 0, 0), ColdPurgeAction::None);
        // Right when startup settles with 0 players / 0 awakened: unroot before Frame 35 GC.
        assert_eq!(gate.on_tick(true, 28, 2000, 0, 0), ColdPurgeAction::UnrootOnly);
        // Warm or settled with 0 pending classes: no-op forever.
        assert_eq!(gate.on_tick(true, 0, 2000, 0, 0), ColdPurgeAction::None);

        // If 4 straggler classes load after advertise, wait until spawns stop AND min ticks pass.
        assert_eq!(gate.on_tick(true, 4, 2050, 0, 0), ColdPurgeAction::None);
        // If a player connects or a dino wakes, never run GC!
        assert_eq!(gate.on_tick(true, 4, 2050, 0, 1), ColdPurgeAction::None);
        assert_eq!(gate.on_tick(true, 4, 2050, 1, 0), ColdPurgeAction::None);
        // Quiet idle ticks until threshold reached -> exactly one UnrootAndGc.
        let mut fired = 0;
        for _ in 0..30 {
            if gate.on_tick(true, 4, 2050, 0, 0) == ColdPurgeAction::UnrootAndGc {
                fired += 1;
            }
        }
        assert_eq!(fired, 1);
        // Never runs a second post-settle GC.
        for _ in 0..30 {
            assert_eq!(gate.on_tick(true, 2, 2050, 0, 0), ColdPurgeAction::None);
        }
    }
}
