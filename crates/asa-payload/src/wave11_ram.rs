// wave11_ram.rs — Wave 11 Tier-0 equivalence-preserving server RAM cuts:
//   Enables native `AHibernationManager` hibernation for `bDirectlyLinkDinoCount` cave & water
//   `ANPCZoneManager`s (all 78 cave/water direct-link spawners on `TheIsland_WP`, ~2,207 wild dinos
//   = ~400 MB RAM) while maintaining exact `DirectLinkDinoCount` conservation across:
//     1. Cold spawn-into-hibernation (`ANPCZoneManager::SpawnEntry` `0x05A27537` + `0x05A15A50`)
//     2. Instant player-proximity wake (`AHibernationManager::AwakenSpawnData` `0x05A11FA0`)
//     3. Post-visit / legacy-save stasis re-hibernation (`APrimalDinoCharacter::Stasis` `0x05AB63A0`)
//     4. Warm-reboot resync (`AShooterGameMode::ResyncZoneVolumesWithHibernationManager` `0x05539620`)
//   Default ON (`ASA_WAVE11=1`); opt-out via `ASA_WAVE11=0`, `-preventhibernation`, or `ASA_NO_HIBERNATION=1`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use asa_abi::{funcs, globals, hooks, json_escape, HostApi};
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
const UOBJECT_CLASS_OFF: usize = 0x10;
const UOBJECT_NAME_COMP_OFF: usize = 0x18;
const UOBJECT_NAME_NUM_OFF: usize = 0x1C;
const UOBJECT_OUTER_OFF: usize = 0x20;
const USTRUCT_SUPER_OFF: usize = 0x40;
/// `UClass::ClassDefaultObject` (`0x05A1DA0D`).
const UCLASS_CDO_OFF: usize = 0x118;
/// Native `NPCCountWeight` float on dino CDO (`0x05A25E52`, `0x05A1D9F2`).
const CDO_NPC_COUNT_WEIGHT_OFF: usize = 0x69C;
/// Loaded `UClass*` inside `FNPCZoneSpawnData` (`0x05A2750E`: `[rbp+3C0h]` where `spawn_data = [rbp+320h]`).
const SPAWN_DATA_CLASS_OFF: usize = 0xA0;
/// `AHibernationManager::Entities` `TArray<FHibernationEntity*>` (`0x05A12143`, `perf_fixes.rs`).
const HIBER_ENTITIES_DATA_OFF: usize = 0x538;
const HIBER_ENTITIES_NUM_OFF: usize = 0x540;
/// `AHibernationManager::NameTable` `TArray<FName>` (`0x05A1204C`, `0x05A1ACF5`).
const HIBER_NAME_TABLE_DATA_OFF: usize = 0x7A0;
const HIBER_NAME_TABLE_NUM_OFF: usize = 0x7A8;
/// `FHibernationEntity::SpawnDataBytes` & `ActorBytes` (`0x05A0E4EF..0x05A0E4F7`).
const ENTITY_SPAWN_BYTES_DATA_OFF: usize = 0x28;
const ENTITY_SPAWN_BYTES_NUM_OFF: usize = 0x30;
const ENTITY_ACTOR_BYTES_NUM_OFF: usize = 0x40;
/// `GEngine -> PrimalGlobals (+0x378) -> DinoDB (+0x428)` & `FDinoDBEntry::Weight (+0x58)` (`0x05A2A39D..0x05A2A3B0`).
const ENGINE_PRIMAL_GLOBALS_OFF: usize = 0x378;
const PRIMAL_GLOBALS_DINO_DB_OFF: usize = 0x428;
const DINO_DB_ENTRY_WEIGHT_OFF: usize = 0x58;

const RF_CLASS_DEFAULT_OBJECT: u32 = 0x0000_0010;
const RF_ARCHETYPE_OBJECT: u32 = 0x0000_0020;
const WILD_TEAM_THRESHOLD: i32 = 50_000;

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static WAVE11_ENABLED: AtomicBool = AtomicBool::new(false);
static ORIG_ADD_SPAWNED_DINO: AtomicUsize = AtomicUsize::new(0);
static ORIG_AWAKEN_SPAWN_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRIMAL_DINO_STASIS: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESYNC_ZONE_VOLUMES: AtomicUsize = AtomicUsize::new(0);

static STAT_DIRECT_HIBER_SPAWNED: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_HIBER_AWAKENED: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_HIBER_STASIS: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_HIBER_STASIS_SKIP: AtomicU64 = AtomicU64::new(0);
static STAT_RESYNC_RUNS: AtomicU64 = AtomicU64::new(0);
static STAT_RESYNC_MATCHED: AtomicU64 = AtomicU64::new(0);
static STAT_RESYNC_UNMATCHED: AtomicU64 = AtomicU64::new(0);
static STAT_RESYNC_ZMS_RESTORED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

// ---------------------------------------------------------------------------
// Pure, offline-testable Wave 11 policies, parsers & conservation invariants
// ---------------------------------------------------------------------------

/// Pure policy deciding whether Wave 11 direct-link hibernation should activate.
pub fn should_enable_wave11(
    env_wave11: Option<&str>,
    env_no_hibernation: Option<&str>,
    cmdline: &str,
) -> bool {
    if env_wave11 == Some("0") {
        return false;
    }
    if env_no_hibernation == Some("1") {
        return false;
    }
    !cmdline.to_ascii_lowercase().contains("preventhibernation")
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
type FnDinoDbFindEntry = unsafe extern "C" fn(dinodb: usize, soft_cls: *const TSoftClassPtrRaw) -> usize;
type FnFMemoryFree = unsafe extern "C" fn(ptr: usize);

/// Lookup exact `NPCCountWeight` (`[entry + 0x58]`) from in-memory `FDinoDB` without loading the blueprint.
unsafe fn lookup_dinodb_weight(exe_base: usize, class_path: &str) -> Option<f32> {
    if exe_base == 0 || class_path.is_empty() {
        return None;
    }
    let gengine_slot = exe_base + globals::GENGINE as usize;
    if !is_range_readable(gengine_slot, 8) {
        return None;
    }
    let engine = unsafe { *(gengine_slot as *const usize) };
    if !valid_ptr(engine) || !is_range_readable(engine + ENGINE_PRIMAL_GLOBALS_OFF, 8) {
        return None;
    }
    let globals_obj = unsafe { *((engine + ENGINE_PRIMAL_GLOBALS_OFF) as *const usize) };
    if !valid_ptr(globals_obj) {
        return None;
    }
    let dinodb = globals_obj + PRIMAL_GLOBALS_DINO_DB_OFF;
    if !is_range_readable(dinodb, 0x40) {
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
    let find_entry: FnDinoDbFindEntry =
        unsafe { std::mem::transmute(exe_base + funcs::DINO_DB_FIND_ENTRY as usize) };
    let fmem_free: FnFMemoryFree =
        unsafe { std::mem::transmute(exe_base + funcs::FMEMORY_FREE as usize) };

    unsafe { set_path(&mut soft_cls.soft_path, &view) };
    let entry = unsafe { find_entry(dinodb, &soft_cls) };
    if soft_cls.soft_path.sub_path_data != 0 {
        unsafe { fmem_free(soft_cls.soft_path.sub_path_data) };
    }
    if !valid_ptr(entry) || !is_range_readable(entry + DINO_DB_ENTRY_WEIGHT_OFF, 4) {
        return None;
    }
    let w = unsafe { *((entry + DINO_DB_ENTRY_WEIGHT_OFF) as *const f32) };
    Some(sanitize_dino_weight(w))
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

/// Collect all eligible `bDirectlyLinkDinoCount` `ANPCZoneManager`s mapped by full UE path (and unique leaf).
unsafe fn collect_direct_link_zone_managers(
    exe_base: usize,
) -> (HashMap<String, usize>, HashMap<String, usize>, Vec<usize>) {
    let mut by_path: HashMap<String, usize> = HashMap::new();
    let mut by_leaf: HashMap<String, usize> = HashMap::new();
    let mut dup_leaf: HashMap<String, bool> = HashMap::new();
    let mut all_zms: Vec<usize> = Vec::new();

    let zm_cls_addr = exe_base + globals::CLASS_NPC_ZONE_MANAGER as usize;
    if !is_range_readable(zm_cls_addr, 8) {
        return (by_path, by_leaf, all_zms);
    }
    let zm_cls = unsafe { *(zm_cls_addr as *const usize) };
    if !valid_ptr(zm_cls) {
        return (by_path, by_leaf, all_zms);
    }

    let arr = exe_base + globals::GUOBJECT_ARRAY as usize;
    if !is_range_readable(arr, 0x20) {
        return (by_path, by_leaf, all_zms);
    }
    let chunks_ptr = unsafe { *(arr as *const usize) };
    let num_elements = unsafe { *((arr + 0x08) as *const i32) };
    let num_chunks = unsafe { *((arr + 0x10) as *const i32) };
    if !valid_ptr(chunks_ptr) || num_elements <= 0 || num_chunks <= 0 || num_chunks > 1024 {
        return (by_path, by_leaf, all_zms);
    }
    let num_chunks = num_chunks as usize;
    let total_elems = (num_elements as usize).min(num_chunks * ITEMS_PER_CHUNK);
    if !is_range_readable(chunks_ptr, num_chunks * 8) {
        return (by_path, by_leaf, all_zms);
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
            let is_zm = *cls_cache
                .entry(cls)
                .or_insert_with(|| unsafe { is_subclass(cls, zm_cls) });
            if !is_zm || !unsafe { check_zm_eligible(obj) } {
                continue;
            }
            all_zms.push(obj);
            if let Some(full) = unsafe { read_obj_path(exe_base, obj) } {
                by_path.insert(full.to_ascii_lowercase(), obj);
            }
            if let Some(leaf) = unsafe { read_obj_fname(exe_base, obj) } {
                let key = leaf.to_ascii_lowercase();
                if by_leaf.contains_key(&key) {
                    dup_leaf.insert(key, true);
                } else {
                    by_leaf.insert(key, obj);
                }
            }
        }
    }
    for (k, _) in dup_leaf {
        by_leaf.remove(&k);
    }
    (by_path, by_leaf, all_zms)
}

fn match_zm_by_name(
    raw_name: &str,
    by_path: &HashMap<String, usize>,
    by_leaf: &HashMap<String, usize>,
) -> Option<usize> {
    let lower = raw_name.to_ascii_lowercase();
    if let Some(&ptr) = by_path.get(&lower) {
        return Some(ptr);
    }
    if let Some(leaf) = lower.rsplit(['.', ':', '/']).next() {
        if let Some(&ptr) = by_leaf.get(leaf) {
            return Some(ptr);
        }
    }
    None
}

/// Decode `(zm_name, cls_name)` from a spawn-data `FHibernationEntity*` (`[entity+0x30] >= 13 && [entity+0x40] == 0`).
unsafe fn decode_spawn_data_entity_names(
    exe_base: usize,
    hiber_mgr: usize,
    entity: usize,
) -> Option<(String, String)> {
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

type FnAddSpawnedDino =
    unsafe extern "C" fn(hiber_mgr: usize, spawn_data: usize, zm: usize, zone_info: usize);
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
    let orig: FnAddSpawnedDino =
        unsafe { std::mem::transmute(ORIG_ADD_SPAWNED_DINO.load(Ordering::Acquire)) };
    unsafe { orig(hiber_mgr, spawn_data, zm, zone_info) };

    if !WAVE11_ENABLED.load(Ordering::Relaxed) || !unsafe { check_zm_eligible(zm) } {
        return;
    }
    let weight = if valid_ptr(spawn_data) && is_range_readable(spawn_data + SPAWN_DATA_CLASS_OFF, 8) {
        let uclass = unsafe { *((spawn_data + SPAWN_DATA_CLASS_OFF) as *const usize) };
        unsafe { read_cdo_weight_from_uclass(uclass) }.unwrap_or(1.0)
    } else {
        1.0
    };
    let cur = unsafe { NPCZoneManager::direct_link_dino_count(zm as *const u8) }.unwrap_or(0.0);
    unsafe { NPCZoneManager::set_direct_link_dino_count(zm as *mut u8, cur + weight) };
    STAT_DIRECT_HIBER_SPAWNED.fetch_add(1, Ordering::Relaxed);
}

/// Hook 2: `AHibernationManager::AwakenSpawnData` (`0x05A11FA0`).
/// Pre-subtracts `weight` from `zm->DirectLinkDinoCount` before `orig` calls `0x05A25850` (which
/// spawns the live cave dino and re-adds `+weight`, keeping net delta 0 on success and `-weight` on failure).
unsafe extern "C" fn hook_awaken_spawn_data(hiber_mgr: usize, entity: usize) -> u8 {
    let exe_base = EXE_BASE.load(Ordering::Acquire);
    if WAVE11_ENABLED.load(Ordering::Relaxed) && exe_base != 0 {
        if let Some((zm_name, cls_name)) =
            unsafe { decode_spawn_data_entity_names(exe_base, hiber_mgr, entity) }
        {
            let (by_path, by_leaf, _) = unsafe { collect_direct_link_zone_managers(exe_base) };
            if let Some(zm) = match_zm_by_name(&zm_name, &by_path, &by_leaf) {
                let weight = unsafe { lookup_dinodb_weight(exe_base, &cls_name) }.unwrap_or(1.0);
                let cur = unsafe { NPCZoneManager::direct_link_dino_count(zm as *const u8) }
                    .unwrap_or(0.0);
                let next = (cur - weight).max(0.0);
                unsafe { NPCZoneManager::set_direct_link_dino_count(zm as *mut u8, next) };
                STAT_DIRECT_HIBER_AWAKENED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let orig: FnAwakenSpawnData =
        unsafe { std::mem::transmute(ORIG_AWAKEN_SPAWN_DATA.load(Ordering::Acquire)) };
    unsafe { orig(hiber_mgr, entity) }
}

/// Hook 3: `APrimalDinoCharacter::Stasis` (`0x05AB63A0`).
/// Allows wild direct-linked cave/water dinos (e.g. after a player leaves a cave, or when migrating
/// a pre-Wave-11 save) to hibernate cleanly into `AHibernationManager` while conserving `DirectLinkDinoCount`.
unsafe extern "C" fn hook_primal_dino_stasis(dino: usize) {
    let orig: FnPrimalDinoStasis =
        unsafe { std::mem::transmute(ORIG_PRIMAL_DINO_STASIS.load(Ordering::Acquire)) };
    let exe_base = EXE_BASE.load(Ordering::Acquire);
    if !WAVE11_ENABLED.load(Ordering::Relaxed)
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
    let zm = unsafe { PrimalDinoCharacter::direct_link_npc_zone_manager(dp) }
        .map_or(0, |q| q as usize);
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
        b_prevent_hibernation: unsafe { PrimalDinoCharacter::b_prevent_hibernation(dp) }
            .unwrap_or(false),
        b_incremented_direct_link: unsafe {
            PrimalDinoCharacter::b_incremented_zone_manager_direct_link(dp)
        }
        .unwrap_or(false),
        cdo_prevent_hibernation: cdo_prev_hiber,
        targeting_team: unsafe { PrimalDinoCharacter::targeting_team(dp) }.unwrap_or(WILD_TEAM_THRESHOLD),
        b_is_map_actor: unsafe { PrimalDinoCharacter::b_is_map_actor(dp) }.unwrap_or(true),
        has_inventory: unsafe { PrimalDinoCharacter::my_inventory_component(dp) }
            .map_or(true, |q| !q.is_null()),
        b_is_ocean_mgr_dino: unsafe { PrimalDinoCharacter::b_is_ocean_manager_dino(dp) }
            .unwrap_or(true),
        b_is_baby: unsafe { PrimalDinoCharacter::b_is_baby(dp) }.unwrap_or(true),
        b_is_parent_wild_dino: unsafe { PrimalDinoCharacter::b_is_parent_wild_dino(dp) }
            .unwrap_or(true),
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
/// On warm reboot after `LoadFromFile` populates `AHibernationManager`, reconstructs exact
/// `zm->DirectLinkDinoCount` for all `bDirectlyLinkDinoCount` cave/water zone managers from the
/// hibernated spawn-data entities so spawners never duplicate or starve across warm reboots.
unsafe extern "C" fn hook_resync_zone_volumes_hiber(game_mode: usize, world: usize) {
    let orig: FnResyncZoneVolumes =
        unsafe { std::mem::transmute(ORIG_RESYNC_ZONE_VOLUMES.load(Ordering::Acquire)) };
    unsafe { orig(game_mode, world) };

    let exe_base = EXE_BASE.load(Ordering::Acquire);
    if !WAVE11_ENABLED.load(Ordering::Relaxed)
        || exe_base == 0
        || !valid_ptr(game_mode)
        || !is_range_readable(game_mode + ShooterGameMode::HIBERNATION_MANAGER, 8)
    {
        return;
    }
    let hiber_mgr = unsafe { ShooterGameMode::hibernation_manager(game_mode as *const u8) }
        .map_or(0, |p| p as usize);
    if !valid_ptr(hiber_mgr)
        || !is_range_readable(hiber_mgr + HIBER_ENTITIES_DATA_OFF, 16)
        || !is_range_readable(hiber_mgr + HIBER_NAME_TABLE_DATA_OFF, 16)
    {
        return;
    }

    let ent_data = unsafe { *((hiber_mgr + HIBER_ENTITIES_DATA_OFF) as *const usize) };
    let ent_num = unsafe { *((hiber_mgr + HIBER_ENTITIES_NUM_OFF) as *const i32) };
    if !valid_ptr(ent_data) || ent_num <= 0 || ent_num > 2_000_000 {
        return;
    }
    let ent_num_u = ent_num as usize;
    if !is_range_readable(ent_data, ent_num_u * 8) {
        return;
    }

    let (by_path, by_leaf, all_zms) = unsafe { collect_direct_link_zone_managers(exe_base) };
    if all_zms.is_empty() {
        return;
    }

    let mut weight_cache: HashMap<String, f32> = HashMap::with_capacity(128);
    let mut zm_hiber_weights: HashMap<usize, f32> = HashMap::with_capacity(all_zms.len());
    let mut matched = 0u64;
    let mut unmatched_samples: Vec<String> = Vec::new();
    let mut unmatched_direct_like = 0u64;

    for i in 0..ent_num_u {
        let ent = unsafe { *((ent_data + i * 8) as *const usize) };
        if !valid_ptr(ent) {
            continue;
        }
        let Some((zm_name, cls_name)) =
            (unsafe { decode_spawn_data_entity_names(exe_base, hiber_mgr, ent) })
        else {
            continue;
        };
        if let Some(zm_ptr) = match_zm_by_name(&zm_name, &by_path, &by_leaf) {
            let w = *weight_cache.entry(cls_name.clone()).or_insert_with(|| {
                unsafe { lookup_dinodb_weight(exe_base, &cls_name) }.unwrap_or(1.0)
            });
            *zm_hiber_weights.entry(zm_ptr).or_insert(0.0) += w;
            matched += 1;
        } else if zm_name.to_ascii_lowercase().contains("cave") {
            unmatched_direct_like += 1;
            if unmatched_samples.len() < 4 {
                unmatched_samples.push(zm_name);
            }
        }
    }

    let mut restored_zms = 0u64;
    for (zm_ptr, add_w) in &zm_hiber_weights {
        if is_range_readable(*zm_ptr, NPCZoneManager::DIRECT_LINK_DINO_COUNT + 4) {
            let cur = unsafe { NPCZoneManager::direct_link_dino_count(*zm_ptr as *const u8) }
                .unwrap_or(0.0);
            unsafe {
                NPCZoneManager::set_direct_link_dino_count(*zm_ptr as *mut u8, cur + *add_w);
            }
            restored_zms += 1;
        }
    }

    STAT_RESYNC_RUNS.fetch_add(1, Ordering::Relaxed);
    STAT_RESYNC_MATCHED.fetch_add(matched, Ordering::Relaxed);
    STAT_RESYNC_UNMATCHED.fetch_add(unmatched_direct_like, Ordering::Relaxed);
    STAT_RESYNC_ZMS_RESTORED.store(restored_zms, Ordering::Relaxed);
    log(&format!(
        "WAVE11_RESYNC entities={ent_num} direct_zms={} restored_zms={restored_zms} matched_dinos={matched} unmatched_cave={unmatched_direct_like} samples=[{}]",
        all_zms.len(),
        unmatched_samples.join(", ")
    ));
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    let env_w11 = std::env::var("ASA_WAVE11").ok();
    let env_no_hib = std::env::var("ASA_NO_HIBERNATION").ok();
    let cmdline: String = std::env::args().collect::<Vec<_>>().join(" ");
    let enabled = should_enable_wave11(env_w11.as_deref(), env_no_hib.as_deref(), &cmdline);
    WAVE11_ENABLED.store(enabled, Ordering::Release);

    if !enabled {
        log(&format!(
            "wave11_ram disabled (ASA_WAVE11={:?}, ASA_NO_HIBERNATION={:?})",
            env_w11, env_no_hib
        ));
        return;
    }

    let gate = hooks::SPAWN_ENTRY_DIRECT_LINK_GATE;
    let repl = direct_link_gate_patch_bytes();
    let rc_gate = unsafe {
        (h.patch_bytes_once)(
            h.exe_base + gate.rva as usize,
            gate.expected_bytes.as_ptr(),
            gate.expected_bytes.len(),
            repl.as_ptr(),
            repl.len(),
        )
    };

    let s_add = hooks::HIBER_ADD_SPAWNED_DINO;
    let rc_add = unsafe {
        (h.hook_detour)(
            h.exe_base + s_add.rva as usize,
            s_add.expected_bytes.as_ptr(),
            s_add.expected_bytes.len(),
            hook_add_spawned_dino_to_hibernation as *const () as usize,
            &ORIG_ADD_SPAWNED_DINO,
        )
    };

    let s_wake = hooks::HIBER_AWAKEN_SPAWN_DATA;
    let rc_wake = unsafe {
        (h.hook_detour)(
            h.exe_base + s_wake.rva as usize,
            s_wake.expected_bytes.as_ptr(),
            s_wake.expected_bytes.len(),
            hook_awaken_spawn_data as *const () as usize,
            &ORIG_AWAKEN_SPAWN_DATA,
        )
    };

    let s_stasis = hooks::PRIMAL_DINO_STASIS;
    let rc_stasis = unsafe {
        (h.hook_detour)(
            h.exe_base + s_stasis.rva as usize,
            s_stasis.expected_bytes.as_ptr(),
            s_stasis.expected_bytes.len(),
            hook_primal_dino_stasis as *const () as usize,
            &ORIG_PRIMAL_DINO_STASIS,
        )
    };

    let s_resync = hooks::RESYNC_ZONE_VOLUMES_HIBER;
    let rc_resync = unsafe {
        (h.hook_detour)(
            h.exe_base + s_resync.rva as usize,
            s_resync.expected_bytes.as_ptr(),
            s_resync.expected_bytes.len(),
            hook_resync_zone_volumes_hiber as *const () as usize,
            &ORIG_RESYNC_ZONE_VOLUMES,
        )
    };

    if rc_gate != 0 || rc_add != 0 || rc_wake != 0 || rc_stasis != 0 || rc_resync != 0 {
        WAVE11_ENABLED.store(false, Ordering::Release);
    }

    log(&format!(
        "wave11_ram installed: enabled={} DirectLinkGate={rc_gate} AddSpawned={rc_add} AwakenSpawn={rc_wake} StasisHiber={rc_stasis} Resync={rc_resync}",
        WAVE11_ENABLED.load(Ordering::Acquire),
    ));
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    log(&format!(
        "WAVE11_STATS enabled={} direct_spawned={} direct_awakened={} stasis_hiber={} stasis_skip={} resync_runs={} resync_zms={} resync_matched={} resync_unmatched={}",
        WAVE11_ENABLED.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_SPAWNED.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_AWAKENED.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_STASIS.load(Ordering::Relaxed),
        STAT_DIRECT_HIBER_STASIS_SKIP.load(Ordering::Relaxed),
        STAT_RESYNC_RUNS.load(Ordering::Relaxed),
        STAT_RESYNC_ZMS_RESTORED.load(Ordering::Relaxed),
        STAT_RESYNC_MATCHED.load(Ordering::Relaxed),
        STAT_RESYNC_UNMATCHED.load(Ordering::Relaxed),
    ));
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

                if stasised { d.stasised += 1; }
                if prev_h { d.prevent_hibernation += 1; }
                if map_act { d.is_map_actor += 1; }
                if team >= WILD_TEAM_THRESHOLD { d.tamed_team += 1; }
                if inv != 0 { d.has_inventory += 1; }
                if ocean { d.is_ocean_mgr_dino += 1; }
                if baby { d.is_baby += 1; }
                if parent { d.is_parent_wild += 1; }

                let mut mask: u16 = 0;
                if prev_h { mask |= 1 << 0; }
                if map_act { mask |= 1 << 1; }
                if team >= WILD_TEAM_THRESHOLD { mask |= 1 << 2; }
                if inv != 0 { mask |= 1 << 3; }
                if ocean { mask |= 1 << 4; }
                if !stasised { mask |= 1 << 5; }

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
                let linked_dinos = unsafe {
                    asa_sdk::read_field::<asa_sdk::TArrayRaw>(zp, NPCZoneManager::DIRECT_LINKED_DINOS)
                }.map_or(0, |a| a.count.max(0));
                let linked_vols = unsafe {
                    asa_sdk::read_field::<asa_sdk::TArrayRaw>(zp, NPCZoneManager::LINKED_ZONE_VOLUMES)
                }.map_or(0, |a| a.count.max(0));
                let desired = unsafe { NPCZoneManager::use_desired_number_of_npc(zp) }.unwrap_or(0);

                if en { z.enabled += 1; }
                if fph { z.force_prevent_hiber += 1; }
                if dl {
                    z.directly_link += 1;
                    if linked_vols > 0 { z.directly_link_with_volumes += 1; } else { z.directly_link_no_volumes += 1; }
                }
                if cave { z.is_cave_mgr += 1; }
                if psav { z.prevent_saving += 1; }
                if pat { z.is_patrol_mgr += 1; }
                z.total_direct_linked_dinos += linked_dinos as u64;
                z.total_linked_zone_volumes += linked_vols as u64;

                if linked_dinos > 0 || dl_cnt > 0.0 || fph || cave || dl {
                    let nm = unsafe { read_obj_fname(exe_base, obj) }.unwrap_or_else(|| "?".to_string());
                    top_zms.push((nm, linked_dinos, dl_cnt, desired, linked_vols, fph, dl, cave, psav));
                }
            }
        }
    }

    let mut sp_vec: Vec<(String, u16, u64)> = by_species_mask
        .into_iter()
        .map(|((s, m), c)| (s, m, c))
        .collect();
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
    fn wave11_policy_defaults_on_and_honors_all_opt_outs() {
        assert!(should_enable_wave11(None, None, "ArkAscendedServer.exe TheIsland_WP"));
        assert!(should_enable_wave11(Some("1"), None, "ArkAscendedServer.exe TheIsland_WP"));
        assert!(!should_enable_wave11(Some("0"), None, "ArkAscendedServer.exe TheIsland_WP"));
        assert!(!should_enable_wave11(None, Some("1"), "ArkAscendedServer.exe TheIsland_WP"));
        assert!(!should_enable_wave11(
            Some("1"),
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
        assert_eq!(format_ue_fname("NPCZoneManagerBlueprint_Cave", 0), "NPCZoneManagerBlueprint_Cave");
        assert_eq!(format_ue_fname("NPCZoneManagerBlueprint_Cave", 1), "NPCZoneManagerBlueprint_Cave_0");
        assert_eq!(format_ue_fname("NPCZoneManagerBlueprint_Cave", 42), "NPCZoneManagerBlueprint_Cave_41");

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
    fn sanitize_dino_weight_rejects_nan_zero_and_negative() {
        assert_eq!(sanitize_dino_weight(0.4), 0.4);
        assert_eq!(sanitize_dino_weight(1.0), 1.0);
        assert_eq!(sanitize_dino_weight(0.0), 1.0);
        assert_eq!(sanitize_dino_weight(-2.0), 1.0);
        assert_eq!(sanitize_dino_weight(f32::NAN), 1.0);
        assert_eq!(sanitize_dino_weight(f32::INFINITY), 1.0);
    }
}
