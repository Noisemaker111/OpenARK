//! Live wild dino census inside the Linux ARK server process (game thread, zero per-tick scan).
//!
//! Runs a single pass over `UWorld->Levels[*]->Actors[*]` only on demand (when the panel or
//! `ark dinos` writes `dino-census.req` in the map's state folder) plus once after load.
//! The pass after load waits `STARTUP_DEFER` and, when `dino-census.json` is already on
//! disk (a hot-reload, or a restart), only finds the spawn zones: on a 55k-dino map paged
//! out to swap the full census held the game thread 7.7 s, long enough for `ark promote`'s
//! RCON check to roll back a healthy build (Gen2, 2026-12-07). The panel asks for a fresh
//! census whenever it shows one, so nothing reads the old file as current.
//! Tracks per-spawn-zone (`ANPCZoneManager`) spawns and deaths over a sliding 10-minute window
//! by checking only the cached zone managers' `OverlappedDinos` lists when a zone's spawn-pass
//! timestamp advances or at most every 5 seconds.
use crate::census_plan::{Startup, plan_startup};
use crate::reflect::{self, WeakPtr};
#[path = "probe.rs"]
mod probe;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const WORLD_GAME_STATE_OFF: usize = 0x128;
const WORLD_LEVELS_OFF: usize = 0x270;
const LEVEL_ACTORS_OFF: usize = 0x88;
const CLASS_CDO_OFF: usize = 0xf8;
const WORLD_GAME_MODE_OFF: usize = 0x250;

// Verified from ANPCZoneManager::Report (0x972ef2..0x973110) on Linux ShooterGameServer;
// these three fields are native C++ members on ANPCZoneVolume (not reflected UPROPERTYs).
const VOL_HIBERNATED_WEIGHTS_OFF: usize = 0x4e0;
const VOL_OVERLAPPED_DINOS_OFF: usize = 0x4e8;
const VOL_COUNT_WEIGHTS_OFF: usize = 0x4f8;

/// Wild creatures in ARK belong to teams `< 50_000`; tribes & players start at `50_000+`.
const WILD_TEAM_MAX: i32 = 50_000;
const WINDOW_SECS: u64 = 600;
const SHORT_WINDOW_SECS: u64 = 300;
const ZONE_DELTA_MS: u128 = 5_000;

#[derive(Clone, Copy)]
struct BoolSpec {
    off: usize,
    mask: u8,
}

impl BoolSpec {
    #[inline]
    unsafe fn read(self, obj: usize) -> bool {
        (unsafe { *((obj + self.off) as *const u8) } & self.mask) != 0
    }
}

struct DinoClassMeta {
    species: String,
    class_name: String,
    carnivore: bool,
    attack_on_sight: bool,
    /// False when the species decides in Blueprint and no test map has measured it.
    verified: bool,
    pending_kill: Option<BoolSpec>,
    is_dead: Option<BoolSpec>,
    team_off: Option<usize>,
    tamer_off: Option<usize>,
    tribe_off: Option<usize>,
    status_off: Option<usize>,
}

enum ActorKind {
    Other,
    Zone { pending_kill: Option<BoolSpec> },
    Dino(DinoClassMeta),
}

struct StatusClassMeta {
    base_off: Option<usize>,
    extra_off: Option<usize>,
}

struct ZoneTrack {
    ptr: usize,
    /// `LastIncreaseNPCTime` / `LastDecreaseNPCTime`, found once: a pass reads 800+ zones.
    inc_off: Option<usize>,
    dec_off: Option<usize>,
    last_inc: f64,
    last_dec: f64,
    prev_dinos: HashSet<u64>,
    spawns: VecDeque<u64>,
    deaths: VecDeque<u64>,
}

impl ZoneTrack {
    fn new(z: usize, last_inc: f64, last_dec: f64, prev_dinos: HashSet<u64>) -> Self {
        ZoneTrack {
            ptr: z,
            inc_off: reflect::offset(z, "LastIncreaseNPCTime"),
            dec_off: reflect::offset(z, "LastDecreaseNPCTime"),
            last_inc,
            last_dec,
            prev_dinos,
            spawns: VecDeque::new(),
            deaths: VecDeque::new(),
        }
    }

    /// When the game last ran this zone's spawn and despawn passes.
    fn spawn_pass_times(&self) -> (f64, f64) {
        let read = |off: Option<usize>| off.map_or(0.0, |o| unsafe { *((self.ptr + o) as *const f64) });
        (read(self.inc_off), read(self.dec_off))
    }
}

struct CensusState {
    started_unix_s: u64,
    last_zone_check: Option<Instant>,
    last_poll: Option<Instant>,
    levels_sig: (usize, i32),
    zones: HashMap<usize, ZoneTrack>,
    zone_order: Vec<usize>,
    seen_wild: HashSet<u64>,
    class_cache: HashMap<usize, ActorKind>,
    status_cache: HashMap<usize, StatusClassMeta>,
    initial_done: bool,
    loaded_at: Instant,
}

impl CensusState {
    fn new() -> Self {
        Self {
            started_unix_s: now_unix_s(),
            last_zone_check: None,
            last_poll: None,
            levels_sig: (0, -1),
            zones: HashMap::new(),
            zone_order: Vec::new(),
            seen_wild: HashSet::new(),
            class_cache: HashMap::with_capacity(512),
            status_cache: HashMap::with_capacity(128),
            initial_done: false,
            loaded_at: Instant::now(),
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<CensusState>> = const { RefCell::new(None) };
}

fn now_unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[inline]
unsafe fn read_tarray(base: usize) -> (*const u8, usize) {
    let data = unsafe { *(base as *const *const u8) };
    let num = unsafe { *((base + 8) as *const i32) };
    if data.is_null() || num <= 0 || num > 2_000_000 {
        (std::ptr::null(), 0)
    } else {
        (data, num as usize)
    }
}

#[inline]
unsafe fn fstring_non_empty(addr: usize) -> bool {
    let data = unsafe { *(addr as *const *const u32) };
    let num = unsafe { *((addr + 8) as *const i32) };
    !data.is_null() && num > 1
}

fn world_levels(world: usize) -> Option<(*const usize, usize)> {
    if world == 0 {
        return None;
    }
    let (data, num) = unsafe { read_tarray(world + WORLD_LEVELS_OFF) };
    if data.is_null() || num == 0 {
        return None;
    }
    Some((data as *const usize, num))
}

fn bool_spec(obj: usize, field: &'static str) -> Option<BoolSpec> {
    reflect::bool_spec(obj, field).map(|(off, mask)| BoolSpec { off, mask })
}

fn classify_actor(cache: &mut HashMap<usize, ActorKind>, actor: usize) -> &ActorKind {
    let cls = unsafe { *((actor + 0x10) as *const usize) };
    cache.entry(cls).or_insert_with(|| {
        if reflect::is_a(actor, "PrimalDinoCharacter") {
            let class_name = reflect::class_name(actor);
            let desc = reflect::get_fstring(actor, "DescriptiveName").unwrap_or_default();
            let species = if !desc.trim().is_empty() {
                desc.trim().to_string()
            } else {
                reflect::get_fname(actor, "DinoNameTag")
                    .filter(|s| !s.is_empty() && s != "None")
                    .unwrap_or_else(|| class_name.clone())
            };
            let carnivore = reflect::get_bool(actor, "bIsCarnivore").unwrap_or(false);
            let ai = inspect_ai(actor);
            let atk = inspect_wild_attacks(actor);
            let stops_outside_reach = atk.max_range > 0.0
                && ai.attack_dest_offset > atk.max_range
                && ai.flying_stop_offset > atk.max_range;
            let measured = measured_player_desire(&class_name);
            // Without a measurement, a natively-decided desire is positive for players on
            // every measured species with an attack tree; a Blueprint one can go either way.
            let wants_players = measured.or((!ai.bp_desire).then_some(true));
            let attack_on_sight = ai.sight_targets
                && ai.attack_tree
                && atk.wild_real_dmg_attacks > 0
                && !stops_outside_reach
                && wants_players.unwrap_or(true);
            ActorKind::Dino(DinoClassMeta {
                species,
                class_name,
                carnivore,
                attack_on_sight,
                verified: wants_players.is_some(),
                pending_kill: bool_spec(actor, "bPendingKillPending"),
                is_dead: bool_spec(actor, "bIsDead"),
                team_off: reflect::offset(actor, "TargetingTeam"),
                tamer_off: reflect::offset(actor, "TamerString"),
                tribe_off: reflect::offset(actor, "TribeName"),
                status_off: reflect::offset(actor, "MyCharacterStatusComponent"),
            })
        } else if reflect::is_a(actor, "NPCZoneManager") {
            ActorKind::Zone {
                pending_kill: bool_spec(actor, "bPendingKillPending"),
            }
        } else {
            ActorKind::Other
        }
    })
}

/// Whether each species' AI wants a nearby player as a target: the game's own
/// `GetTargetingDesire` (team rules and Blueprint overrides included), which a live map
/// can't be asked without a player standing there. Measured on a test map by the probe
/// (probe.rs) standing a player beside each species; regenerate with
/// `bun tools/livemod/dino-behaviour.ts`.
const PLAYER_DESIRE: &str = include_str!("dino_player_desire.tsv");

fn measured_player_desire(class_name: &str) -> Option<bool> {
    PLAYER_DESIRE.lines().find_map(|l| {
        let mut f = l.split('\t');
        (f.next()? == class_name).then(|| f.next() == Some("wants_players"))
    })
}

struct AiInfo {
    sight_targets: bool,
    bp_desire: bool,
    attack_tree: bool,
    attack_dest_offset: f32,
    flying_stop_offset: f32,
}

/// What the dino's AI does with a player nearby who hasn't touched it, from the same
/// data the game's AI reads (live `Controller`, else `AIControllerClass`'s defaults):
/// - its behaviour tree's FindTarget service (`APrimalDinoAIController::FindTarget`) only
///   picks a target it wasn't hit by when `bUseOverlapTargetCheck` (or the game mode's
///   `AIForceOverlapCheck`) is on, `bNotAllowedToFindTargets` is off and
///   `bOnlyOverlapTargetCorpsesUnlessHasTarget` (corpse eaters) is off;
/// - with a target it runs `HasEnemyTree`; only a tree with an attack task attacks
///   (flee trees, like most fish and herbivores, run away from it instead).
fn inspect_ai(actor: usize) -> AiInfo {
    let ctrl = reflect::get::<usize>(actor, "Controller")
        .filter(|&c| c != 0)
        .or_else(|| {
            let ai_cls = reflect::get::<usize>(actor, "AIControllerClass")?;
            if ai_cls == 0 {
                return None;
            }
            let cdo = unsafe { *((ai_cls + CLASS_CDO_OFF) as *const usize) };
            (cdo != 0).then_some(cdo)
        });
    let Some(ai) = ctrl else {
        return AiInfo {
            sight_targets: false,
            bp_desire: false,
            attack_tree: false,
            attack_dest_offset: 0.0,
            flying_stop_offset: 0.0,
        };
    };
    let flag = |f: &'static str| reflect::get_bool(ai, f).unwrap_or(false);
    let range = reflect::get::<f32>(ai, "NaturalTargetingRange").unwrap_or(0.0);
    let sight_targets = (flag("bUseOverlapTargetCheck") || game_mode_forces_overlap())
        && range > 0.0
        && !flag("bNotAllowedToFindTargets")
        && !flag("bOnlyOverlapTargetCorpsesUnlessHasTarget");
    let tree = reflect::get::<usize>(ai, "HasEnemyTree").unwrap_or(0);
    AiInfo {
        sight_targets,
        bp_desire: flag("bUseBPTargetingDesire"),
        attack_tree: tree_attacks(tree, 0),
        attack_dest_offset: reflect::get::<f32>(ai, "AttackDestinationOffset").unwrap_or(0.0),
        flying_stop_offset: reflect::get::<f32>(ai, "FlyingReachedDestinationThresholdOffset").unwrap_or(0.0),
    }
}

fn game_mode_forces_overlap() -> bool {
    let world = reflect::game_world();
    if world == 0 {
        return false;
    }
    let gm = unsafe { *((world + WORLD_GAME_MODE_OFF) as *const usize) };
    gm != 0 && reflect::get_bool(gm, "AIForceOverlapCheck").unwrap_or(false)
}

// UBehaviorTree::RootNode, UBTCompositeNode::Children, sizeof(FBTCompositeChild) from the
// PDB; the probe's tree dump (`dino-bt.req`) reads the Linux server with them.
const BT_ROOT: usize = 0x28;
const BTCOMP_CHILDREN: usize = 0x50;
const BTCHILD_SIZE: usize = 0x30;

/// True when the tree (or a tree it runs) has the attack task.
fn tree_attacks(tree: usize, depth: u32) -> bool {
    fn node_attacks(node: usize, depth: u32) -> bool {
        if node == 0 || depth > 32 {
            return false;
        }
        let (data, num) = unsafe { read_tarray(node + BTCOMP_CHILDREN) };
        (0..num.min(64)).any(|i| {
            let child = data as usize + i * BTCHILD_SIZE;
            let comp = unsafe { *(child as *const usize) };
            let task = unsafe { *((child + 8) as *const usize) };
            if comp != 0 {
                return node_attacks(comp, depth + 1);
            }
            if task == 0 {
                return false;
            }
            if reflect::is_a(task, "BTTask_AttackTarget") {
                return true;
            }
            reflect::is_a(task, "BTTask_RunBehavior")
                && tree_attacks(reflect::get::<usize>(task, "BehaviorAsset").unwrap_or(0), depth + 1)
        })
    }
    if tree == 0 || depth > 8 {
        return false;
    }
    node_attacks(unsafe { *((tree + BT_ROOT) as *const usize) }, depth)
}

struct AttackSummary {
    wild_real_dmg_attacks: u32,
    max_range: f32,
}

/// Reflects `APrimalDinoCharacter::AttackInfos` (`TArray<FDinoAttackInfo>`) and each
/// attack's `MeleeDamageType` CDO to check whether wild instances have any AI-usable attack
/// that actually deals damage (excludes impulse-only nudges like Diplodocus and attacks
/// disabled for wild/AI use via `bSkipUntamed`/`bSkipAI`).
fn inspect_wild_attacks(actor: usize) -> AttackSummary {
    let Some((arr_off, elem_size, ustruct)) = reflect::struct_array_info(actor, "AttackInfos") else {
        return AttackSummary { wild_real_dmg_attacks: 0, max_range: 0.0 };
    };
    let (data, num) = unsafe { read_tarray(actor + arr_off) };
    if data.is_null() || num == 0 {
        return AttackSummary { wild_real_dmg_attacks: 0, max_range: 0.0 };
    }
    let skip_untamed = reflect::struct_bool_spec(ustruct, "bSkipUntamed");
    let skip_ai = reflect::struct_bool_spec(ustruct, "bSkipAI");
    let range_off = reflect::struct_field_offset(ustruct, "AttackRange");
    let dmg_off = reflect::struct_field_offset(ustruct, "MeleeDamageAmount");
    let proj_off = reflect::struct_field_offset(ustruct, "ProjectileClass");
    let state_off = reflect::struct_field_offset(ustruct, "AttackStateTypeClass");
    let dt_off = reflect::struct_field_offset(ustruct, "MeleeDamageType");

    let mut wild_real_dmg_attacks = 0u32;
    let mut max_range = 0.0f32;

    for i in 0..num.min(64) {
        let base = unsafe { data.add(i * elem_size) as usize };
        if skip_untamed.is_some_and(|(o, m)| (unsafe { *((base + o) as *const u8) } & m) != 0)
            || skip_ai.is_some_and(|(o, m)| (unsafe { *((base + o) as *const u8) } & m) != 0)
        {
            continue;
        }
        let r = range_off.map(|o| unsafe { *((base + o) as *const f32) }).unwrap_or(0.0);
        if r.is_finite() && r > max_range {
            max_range = r;
        }
        let dmg = dmg_off.map(|o| unsafe { *((base + o) as *const i32) }).unwrap_or(0);
        let proj = proj_off.map(|o| unsafe { *((base + o) as *const usize) }).unwrap_or(0);
        let state = state_off.map(|o| unsafe { *((base + o) as *const usize) }).unwrap_or(0);
        let dt_non_damaging = dt_off
            .map(|o| unsafe { *((base + o) as *const usize) })
            .filter(|&p| p != 0)
            .map(|cls| unsafe { *((cls + CLASS_CDO_OFF) as *const usize) })
            .filter(|&cdo| cdo != 0)
            .is_some_and(|cdo| {
                reflect::get_bool(cdo, "bDontActuallyDealDamage").unwrap_or(false)
                    || reflect::get_bool(cdo, "bDamageImpulseOnly").unwrap_or(false)
            });
        if !dt_non_damaging && (dmg > 0 || proj != 0 || state != 0) {
            wild_real_dmg_attacks += 1;
        }
    }
    AttackSummary { wild_real_dmg_attacks, max_range }
}

#[derive(Clone, Copy)]
struct TeamDef {
    flags: u8,
}

impl TeamDef {
    /// `FNamedTeamDefinition::bIsCarnivore` (bit 3 of the flags at +0x08, from the PDB).
    fn is_carnivore(self) -> bool { (self.flags & 0x08) != 0 }
}

fn read_team_defs() -> Vec<TeamDef> {
    const GENGINE: usize = 0x59958f8;
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return vec![];
    }
    let Some(singleton) = reflect::get::<usize>(engine, "GameSingleton").filter(|&s| s != 0) else {
        return vec![];
    };
    let gd = reflect::get::<usize>(singleton, "PrimalGameDataOverride")
        .filter(|&p| p != 0)
        .or_else(|| reflect::get::<usize>(singleton, "PrimalGameData").filter(|&p| p != 0))
        .unwrap_or(0);
    if gd == 0 {
        return vec![];
    }
    let Some(off) = reflect::offset(gd, "NamedTeamDefinitions") else { return vec![] };
    let (data, num) = unsafe { read_tarray(gd + off) };
    if data.is_null() {
        return vec![];
    }
    // FNamedTeamDefinition size = 128 bytes (0x80), flags bitfield at +0x08.
    let mut out = Vec::with_capacity(num);
    for i in 0..num.min(256) {
        let base = unsafe { data.add(i * 0x80) as usize };
        let flags = unsafe { *((base + 0x08) as *const u8) };
        out.push(TeamDef { flags });
    }
    out
}

fn dino_level(status_cache: &mut HashMap<usize, StatusClassMeta>, actor: usize, status_off: Option<usize>) -> i32 {
    let Some(off) = status_off else { return 1 };
    let sc = unsafe { *((actor + off) as *const usize) };
    if sc == 0 {
        return 1;
    }
    let cls = unsafe { *((sc + 0x10) as *const usize) };
    let meta = status_cache.entry(cls).or_insert_with(|| StatusClassMeta {
        base_off: reflect::offset(sc, "BaseCharacterLevel"),
        extra_off: reflect::offset(sc, "ExtraCharacterLevel"),
    });
    let base = meta.base_off.map(|o| unsafe { *((sc + o) as *const i32) }).unwrap_or(1);
    let extra = meta.extra_off.map(|o| unsafe { *((sc + o) as *const u16) }).unwrap_or(0) as i32;
    (base + extra).max(1)
}

/// Reads every non-null, non-pending-kill `ANPCZoneManager` in `UWorld->Levels` into `st`.
fn refresh_zone_cache(st: &mut CensusState, world: usize, record_events: bool) {
    let Some((levels, lnum)) = world_levels(world) else { return };
    st.levels_sig = (levels as usize, lnum as i32);
    let mut found = Vec::with_capacity(256);
    let mut active_set = HashSet::with_capacity(256);
    for li in 0..lnum {
        let level = unsafe { *levels.add(li) };
        if level == 0 {
            continue;
        }
        let (actors_raw, anum) = unsafe { read_tarray(level + LEVEL_ACTORS_OFF) };
        if actors_raw.is_null() {
            continue;
        }
        let actors = actors_raw as *const usize;
        for ai in 0..anum {
            let actor = unsafe { *actors.add(ai) };
            if actor == 0 {
                continue;
            }
            if let ActorKind::Zone { pending_kill } = classify_actor(&mut st.class_cache, actor) {
                if pending_kill.is_some_and(|pk| unsafe { pk.read(actor) }) {
                    continue;
                }
                found.push(actor);
                active_set.insert(actor);
            }
        }
    }
    st.zones.retain(|k, _| active_set.contains(k));
    st.zone_order = found;
    let now = now_unix_s();
    for &z in &st.zone_order {
        let inc = reflect::get::<f64>(z, "LastIncreaseNPCTime").unwrap_or(0.0);
        let dec = reflect::get::<f64>(z, "LastDecreaseNPCTime").unwrap_or(0.0);
        let dinos = zone_overlapped_keys(z);
        if let Some(tr) = st.zones.get_mut(&z) {
            if record_events {
                apply_zone_diff(tr, &mut st.seen_wild, dinos, now);
            } else {
                for &k in &dinos {
                    st.seen_wild.insert(k);
                }
                tr.prev_dinos = dinos;
            }
            tr.last_inc = inc;
            tr.last_dec = dec;
        } else {
            for &k in &dinos {
                st.seen_wild.insert(k);
            }
            st.zones.insert(z, ZoneTrack::new(z, inc, dec, dinos));
        }
    }
}

/// Reads the set of weak-pointer keys currently in `zone`'s `LinkedZoneVolumes[*]->OverlappedDinos`.
fn zone_overlapped_keys(zone: usize) -> HashSet<u64> {
    let mut set = HashSet::new();
    let Some(vol_off) = reflect::offset(zone, "LinkedZoneVolumes") else { return set };
    let (vdata_raw, vnum) = unsafe { read_tarray(zone + vol_off) };
    if vdata_raw.is_null() {
        return set;
    }
    let vdata = vdata_raw as *const usize;
    for vi in 0..vnum {
        let vol = unsafe { *vdata.add(vi) };
        if vol == 0 {
            continue;
        }
        let (odata_raw, onum) = unsafe { read_tarray(vol + VOL_OVERLAPPED_DINOS_OFF) };
        if odata_raw.is_null() {
            continue;
        }
        let odata = odata_raw as *const WeakPtr;
        for oi in 0..onum {
            let wp = unsafe { *odata.add(oi) };
            if wp.serial_number != 0 && wp.object_index >= 0 {
                set.insert(wp.key());
            }
        }
    }
    set
}

fn is_dead_or_gone(key: u64) -> bool {
    let wp = WeakPtr {
        object_index: (key & 0xffff_ffff) as u32 as i32,
        serial_number: (key >> 32) as u32 as i32,
    };
    let ptr = reflect::weak_get(&wp);
    if ptr == 0 {
        return true;
    }
    reflect::get_bool(ptr, "bPendingKillPending").unwrap_or(false)
        || reflect::get_bool(ptr, "bIsDead").unwrap_or(false)
}

fn apply_zone_diff(tr: &mut ZoneTrack, seen_wild: &mut HashSet<u64>, cur: HashSet<u64>, now: u64) {
    let cutoff = now.saturating_sub(WINDOW_SECS);
    while tr.spawns.front().is_some_and(|&t| t < cutoff) {
        tr.spawns.pop_front();
    }
    while tr.deaths.front().is_some_and(|&t| t < cutoff) {
        tr.deaths.pop_front();
    }
    for &k in &cur {
        if !tr.prev_dinos.contains(&k) && seen_wild.insert(k) {
            tr.spawns.push_back(now);
        }
    }
    for &k in &tr.prev_dinos {
        if !cur.contains(&k) && is_dead_or_gone(k) {
            tr.deaths.push_back(now);
            seen_wild.remove(&k);
        }
    }
    tr.prev_dinos = cur;
}

/// Checks only the cached `ANPCZoneManager` actors to record zone spawns & deaths.
fn poll_zones(st: &mut CensusState, world: usize, force_all: bool) {
    let Some((levels, lnum)) = world_levels(world) else { return };
    if st.levels_sig != (levels as usize, lnum as i32) || st.zone_order.is_empty() {
        refresh_zone_cache(st, world, st.initial_done);
        return;
    }
    let now = now_unix_s();
    for &z in &st.zone_order {
        let Some(tr) = st.zones.get_mut(&z) else { continue };
        let (inc, dec) = tr.spawn_pass_times();
        let spawn_pass_changed = inc != tr.last_inc || dec != tr.last_dec;
        if force_all || spawn_pass_changed {
            tr.last_inc = inc;
            tr.last_dec = dec;
            let cur = zone_overlapped_keys(tr.ptr);
            apply_zone_diff(tr, &mut st.seen_wild, cur, now);
        }
    }
}

/// Every game-mode tick: advances a running dino probe (test maps only).
pub fn probe_step(dir: &Path) {
    probe::step(dir);
}

/// Each livemods pass: the probe's and the census's request files when they changed; once a
/// second the zones' spawns and deaths, and every `ZONE_DELTA_MS` a full look at each zone.
pub fn tick(dir: &Path, ch: &crate::watch::Changed) {
    probe::requests(dir, ch);
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = guard.get_or_insert_with(CensusState::new);
        let now = Instant::now();

        let world = reflect::game_world();
        if world == 0 {
            return;
        }

        if !st.initial_done {
            let req_pending = dir.join("dino-census.req").exists();
            let on_disk = || dir.join("dino-census.json").exists();
            let plan = plan_startup(req_pending, now.duration_since(st.loaded_at), on_disk);
            if plan == Startup::Wait {
                return;
            }
            refresh_zone_cache(st, world, false);
            if !st.zone_order.is_empty() {
                st.initial_done = true;
                st.last_zone_check = Some(now);
                if plan == Startup::Full {
                    write_census(st, world, dir);
                    // A request from before the first census is answered by it.
                    let _ = std::fs::remove_file(dir.join("dino-census.req"));
                }
            }
            return;
        }

        let req_path = dir.join("dino-census.req");
        if ch.has("dino-census.req") && std::fs::remove_file(&req_path).is_ok() {
            st.last_zone_check = Some(now);
            write_census(st, world, dir);
            return;
        }

        // Spawns and deaths are stamped in whole seconds: looking more often finds nothing new.
        if st.last_poll.is_some_and(|t| now.duration_since(t).as_millis() < 1000) {
            return;
        }
        st.last_poll = Some(now);
        let periodic = st.last_zone_check.is_none_or(|t| now.duration_since(t).as_millis() >= ZONE_DELTA_MS);
        if periodic {
            st.last_zone_check = Some(now);
        }
        poll_zones(st, world, periodic);
    });
}

struct SpeciesAgg {
    species: String,
    class_name: String,
    count: u32,
    aggressive: u32,
    carnivore: u32,
    attack_on_sight: u32,
    level_sum: u64,
    min_level: i32,
    max_level: i32,
    level_120_plus: u32,
    verified: bool,
}

impl SpeciesAgg {
    fn new(species: String, class_name: String, verified: bool) -> Self {
        Self {
            verified,
            species,
            class_name,
            count: 0,
            aggressive: 0,
            carnivore: 0,
            attack_on_sight: 0,
            level_sum: 0,
            min_level: i32::MAX,
            max_level: i32::MIN,
            level_120_plus: 0,
        }
    }

    fn record(&mut self, level: i32, carnivore: bool, attack_on_sight: bool) {
        self.count += 1;
        if carnivore {
            self.carnivore += 1;
        }
        if attack_on_sight {
            self.attack_on_sight += 1;
            self.aggressive += 1;
        }
        self.level_sum += level.max(0) as u64;
        if level < self.min_level {
            self.min_level = level;
        }
        if level > self.max_level {
            self.max_level = level;
        }
        if level >= 120 {
            self.level_120_plus += 1;
        }
    }
}

struct ZoneRow {
    name: String,
    container: String,
    enabled: bool,
    current: i32,
    current_weight: f32,
    live_dinos: u32,
    desired: i32,
    min_desired: i32,
    max_npc: i32,
    below_normal: bool,
    fill_pct: f32,
    spawns_5m: u32,
    deaths_5m: u32,
    spawns_10m: u32,
    deaths_10m: u32,
    num_spawned_total: i32,
    num_spawn_failures: i32,
    last_increase_ago_s: Option<f64>,
    last_decrease_ago_s: Option<f64>,
}

fn clean_container_name(zone: usize) -> String {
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

fn world_network_time(world: usize) -> Option<f64> {
    let gs = unsafe { *((world + WORLD_GAME_STATE_OFF) as *const usize) };
    if gs == 0 {
        return None;
    }
    reflect::get::<f64>(gs, "NetworkTime").filter(|&t| t > 0.0)
}

fn write_census(st: &mut CensusState, world: usize, dir: &Path) {
    let t0 = Instant::now();
    let now = now_unix_s();
    let net_time = world_network_time(world);

    let Some((levels, lnum)) = world_levels(world) else { return };
    st.levels_sig = (levels as usize, lnum as i32);
    let team_defs = read_team_defs();

    let mut total_actors: u32 = 0;
    let mut total_wild: u32 = 0;
    let mut total_tamed: u32 = 0;
    let mut total_aggressive: u32 = 0;
    let mut total_carnivore: u32 = 0;
    let mut total_aos: u32 = 0;
    let mut total_level_sum: u64 = 0;
    let mut total_min_level: i32 = i32::MAX;
    let mut total_max_level: i32 = i32::MIN;
    let mut total_120_plus: u32 = 0;

    // Accumulate by UClass* first (zero String clones in the 52k-actor loop), then merge by species name.
    let mut by_class: HashMap<usize, SpeciesAgg> = HashMap::with_capacity(160);
    let mut zone_ptrs: Vec<usize> = Vec::with_capacity(256);
    let mut active_zone_set: HashSet<usize> = HashSet::with_capacity(256);

    for li in 0..lnum {
        let level = unsafe { *levels.add(li) };
        if level == 0 {
            continue;
        }
        let (actors_raw, anum) = unsafe { read_tarray(level + LEVEL_ACTORS_OFF) };
        if actors_raw.is_null() {
            continue;
        }
        let actors = actors_raw as *const usize;
        for ai in 0..anum {
            let actor = unsafe { *actors.add(ai) };
            if actor == 0 {
                continue;
            }
            total_actors += 1;
            let cls = unsafe { *((actor + 0x10) as *const usize) };
            match classify_actor(&mut st.class_cache, actor) {
                ActorKind::Other => {}
                ActorKind::Zone { pending_kill } => {
                    if !pending_kill.is_some_and(|pk| unsafe { pk.read(actor) }) {
                        zone_ptrs.push(actor);
                        active_zone_set.insert(actor);
                    }
                }
                ActorKind::Dino(meta) => {
                    if meta.pending_kill.is_some_and(|pk| unsafe { pk.read(actor) }) {
                        continue;
                    }
                    if meta.is_dead.is_some_and(|d| unsafe { d.read(actor) }) {
                        continue;
                    }
                    let team = meta.team_off.map(|o| unsafe { *((actor + o) as *const i32) }).unwrap_or(0);
                    let tamed = team >= WILD_TEAM_MAX
                        || meta.tamer_off.is_some_and(|o| unsafe { fstring_non_empty(actor + o) })
                        || meta.tribe_off.is_some_and(|o| unsafe { fstring_non_empty(actor + o) });
                    if tamed {
                        total_tamed += 1;
                        continue;
                    }
                    let level_val = dino_level(&mut st.status_cache, actor, meta.status_off);
                    let td = (team >= 0).then(|| team_defs.get(team as usize).copied()).flatten();
                    let carn = meta.carnivore || td.is_some_and(TeamDef::is_carnivore);
                    let aos = meta.attack_on_sight;
                    total_wild += 1;
                    if carn {
                        total_carnivore += 1;
                    }
                    if aos {
                        total_aos += 1;
                        total_aggressive += 1;
                    }
                    total_level_sum += level_val.max(0) as u64;
                    if level_val < total_min_level {
                        total_min_level = level_val;
                    }
                    if level_val > total_max_level {
                        total_max_level = level_val;
                    }
                    if level_val >= 120 {
                        total_120_plus += 1;
                    }
                    by_class
                        .entry(cls)
                        .or_insert_with(|| SpeciesAgg::new(meta.species.clone(), meta.class_name.clone(), meta.verified))
                        .record(level_val, carn, aos);
                }
            }
        }
    }

    // Merge classes that share the same human-readable species name (e.g. cave/surface variants).
    let mut by_species: HashMap<String, SpeciesAgg> = HashMap::with_capacity(by_class.len());
    for agg in by_class.into_values() {
        let entry = by_species
            .entry(agg.species.clone())
            .or_insert_with(|| SpeciesAgg::new(agg.species.clone(), agg.class_name.clone(), true));
        entry.verified &= agg.verified;
        entry.count += agg.count;
        entry.aggressive += agg.aggressive;
        entry.carnivore += agg.carnivore;
        entry.attack_on_sight += agg.attack_on_sight;
        entry.level_sum += agg.level_sum;
        entry.min_level = entry.min_level.min(agg.min_level);
        entry.max_level = entry.max_level.max(agg.max_level);
        entry.level_120_plus += agg.level_120_plus;
    }

    st.zones.retain(|k, _| active_zone_set.contains(k));
    st.zone_order = zone_ptrs.clone();

    let mut zone_rows: Vec<ZoneRow> = Vec::with_capacity(zone_ptrs.len());
    let mut zones_below_normal: u32 = 0;
    let mut zones_enabled: u32 = 0;
    let mut total_spawns_5m: u32 = 0;
    let mut total_deaths_5m: u32 = 0;
    let mut total_spawns_10m: u32 = 0;
    let mut total_deaths_10m: u32 = 0;

    let cutoff_5m = now.saturating_sub(SHORT_WINDOW_SECS);
    let cutoff_10m = now.saturating_sub(WINDOW_SECS);

    for z in zone_ptrs {
        let enabled = reflect::get_bool(z, "bEnabled").unwrap_or(true);
        let min_desired = reflect::get::<i32>(z, "MinDesiredNumberOfNPC").unwrap_or(0);
        let use_desired = reflect::get::<i32>(z, "UseDesiredNumberOfNPC").unwrap_or(0);
        let max_npc = reflect::get::<i32>(z, "MaxNumberOfNPC").unwrap_or(0);
        let desired = if use_desired > 0 { use_desired } else { min_desired };
        let num_spawned_total = reflect::get::<i32>(z, "NumNPCSpawned").unwrap_or(0);
        let num_spawn_failures = reflect::get::<i32>(z, "NumSpawnFailures").unwrap_or(0);
        let last_inc = reflect::get::<f64>(z, "LastIncreaseNPCTime").unwrap_or(0.0);
        let last_dec = reflect::get::<f64>(z, "LastDecreaseNPCTime").unwrap_or(0.0);

        let mut weight_sum: f32 = 0.0;
        let mut cur_keys = HashSet::new();
        let mut live_dinos: u32 = 0;
        if let Some(vol_off) = reflect::offset(z, "LinkedZoneVolumes") {
            let (vdata_raw, vnum) = unsafe { read_tarray(z + vol_off) };
            if !vdata_raw.is_null() {
                let vdata = vdata_raw as *const usize;
                for vi in 0..vnum {
                    let vol = unsafe { *vdata.add(vi) };
                    if vol == 0 {
                        continue;
                    }
                    let cw = unsafe { *((vol + VOL_COUNT_WEIGHTS_OFF) as *const f32) };
                    let hw = unsafe { *((vol + VOL_HIBERNATED_WEIGHTS_OFF) as *const f32) };
                    if cw.is_finite() && cw >= 0.0 && cw < 100_000.0 {
                        weight_sum += cw;
                    }
                    if hw.is_finite() && hw >= 0.0 && hw < 100_000.0 {
                        weight_sum += hw;
                    }
                    let (odata_raw, onum) = unsafe { read_tarray(vol + VOL_OVERLAPPED_DINOS_OFF) };
                    if !odata_raw.is_null() {
                        let odata = odata_raw as *const WeakPtr;
                        for oi in 0..onum {
                            let wp = unsafe { *odata.add(oi) };
                            if wp.serial_number != 0 && wp.object_index >= 0 {
                                if cur_keys.insert(wp.key()) && !is_dead_or_gone(wp.key()) {
                                    live_dinos += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        let (spawns_5m, deaths_5m, spawns_10m, deaths_10m) = if let Some(tr) = st.zones.get_mut(&z) {
            apply_zone_diff(tr, &mut st.seen_wild, cur_keys, now);
            tr.last_inc = last_inc;
            tr.last_dec = last_dec;
            let s5 = tr.spawns.iter().filter(|&&t| t >= cutoff_5m).count() as u32;
            let d5 = tr.deaths.iter().filter(|&&t| t >= cutoff_5m).count() as u32;
            let s10 = tr.spawns.iter().filter(|&&t| t >= cutoff_10m).count() as u32;
            let d10 = tr.deaths.iter().filter(|&&t| t >= cutoff_10m).count() as u32;
            (s5, d5, s10, d10)
        } else {
            for &k in &cur_keys {
                st.seen_wild.insert(k);
            }
            st.zones.insert(z, ZoneTrack::new(z, last_inc, last_dec, cur_keys));
            (0, 0, 0, 0)
        };

        let current = (weight_sum + 0.5).floor() as i32;
        let fill_pct = if desired > 0 { (weight_sum / desired as f32) * 100.0 } else { 100.0 };
        let below_normal = enabled && desired > 0 && (weight_sum < desired as f32 * 0.8 || current == 0);
        if enabled {
            zones_enabled += 1;
            if below_normal {
                zones_below_normal += 1;
            }
        }
        total_spawns_5m += spawns_5m;
        total_deaths_5m += deaths_5m;
        total_spawns_10m += spawns_10m;
        total_deaths_10m += deaths_10m;

        let last_increase_ago_s = net_time.and_then(|nt| (last_inc > 0.0 && nt >= last_inc).then_some(nt - last_inc));
        let last_decrease_ago_s = net_time.and_then(|nt| (last_dec > 0.0 && nt >= last_dec).then_some(nt - last_dec));

        zone_rows.push(ZoneRow {
            name: reflect::obj_name(z),
            container: clean_container_name(z),
            enabled,
            current,
            current_weight: weight_sum,
            live_dinos,
            desired,
            min_desired,
            max_npc,
            below_normal,
            fill_pct,
            spawns_5m,
            deaths_5m,
            spawns_10m,
            deaths_10m,
            num_spawned_total,
            num_spawn_failures,
            last_increase_ago_s,
            last_decrease_ago_s,
        });
    }

    let mut species_list: Vec<SpeciesAgg> = by_species.into_values().collect();
    species_list.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.species.cmp(&b.species)));

    zone_rows.sort_by(|a, b| {
        b.below_normal
            .cmp(&a.below_normal)
            .then_with(|| b.enabled.cmp(&a.enabled))
            .then_with(|| a.fill_pct.total_cmp(&b.fill_pct))
            .then_with(|| a.name.cmp(&b.name))
    });

    let scan_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let avg_level = if total_wild > 0 { total_level_sum as f64 / total_wild as f64 } else { 0.0 };
    let agg_pct = if total_wild > 0 { (total_aggressive as f64 / total_wild as f64) * 100.0 } else { 0.0 };
    let carn_pct = if total_wild > 0 { (total_carnivore as f64 / total_wild as f64) * 100.0 } else { 0.0 };
    let tracking_s = now.saturating_sub(st.started_unix_s);

    let mut out = String::with_capacity(64 * 1024);
    out.push_str("{\n");
    out.push_str(&format!("  \"generated_at\": {now},\n"));
    out.push_str(&format!("  \"tracking_since\": {},\n", st.started_unix_s));
    out.push_str(&format!("  \"tracking_s\": {tracking_s},\n"));
    out.push_str(&format!("  \"scan_ms\": {scan_ms:.2},\n"));
    out.push_str(&format!("  \"total_actors\": {total_actors},\n"));
    out.push_str(&format!("  \"total_wild\": {total_wild},\n"));
    out.push_str(&format!("  \"total_tamed\": {total_tamed},\n"));
    out.push_str(&format!("  \"species_count\": {},\n", species_list.len()));
    out.push_str(&format!("  \"avg_level\": {avg_level:.1},\n"));
    out.push_str(&format!("  \"min_level\": {},\n", if total_wild > 0 { total_min_level } else { 0 }));
    out.push_str(&format!("  \"max_level\": {},\n", if total_wild > 0 { total_max_level } else { 0 }));
    out.push_str(&format!("  \"level_120_plus\": {total_120_plus},\n"));
    out.push_str(&format!("  \"aggressive_count\": {total_aggressive},\n"));
    out.push_str(&format!("  \"aggressive_pct\": {agg_pct:.1},\n"));
    out.push_str(&format!("  \"carnivore_count\": {total_carnivore},\n"));
    out.push_str(&format!("  \"carnivore_pct\": {carn_pct:.1},\n"));
    out.push_str(&format!("  \"attack_on_sight_count\": {total_aos},\n"));
    out.push_str(&format!("  \"zones_total\": {},\n", zone_rows.len()));
    out.push_str(&format!("  \"zones_enabled\": {zones_enabled},\n"));
    out.push_str(&format!("  \"zones_below_normal\": {zones_below_normal},\n"));
    out.push_str(&format!("  \"spawns_5m\": {total_spawns_5m},\n"));
    out.push_str(&format!("  \"deaths_5m\": {total_deaths_5m},\n"));
    out.push_str(&format!("  \"spawns_10m\": {total_spawns_10m},\n"));
    out.push_str(&format!("  \"deaths_10m\": {total_deaths_10m},\n"));

    out.push_str("  \"species\": [\n");
    for (i, s) in species_list.iter().enumerate() {
        let avg = if s.count > 0 { s.level_sum as f64 / s.count as f64 } else { 0.0 };
        let pct = if s.count > 0 { (s.aggressive as f64 / s.count as f64) * 100.0 } else { 0.0 };
        let comma = if i + 1 < species_list.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"species\":{},\"class_name\":{},\"count\":{},\"avg_level\":{avg:.1},\"min_level\":{},\"max_level\":{},\"level_120_plus\":{},\"aggressive\":{},\"aggressive_pct\":{pct:.1},\"carnivore\":{},\"attack_on_sight\":{},\"aggression_verified\":{}}}{comma}\n",
            jstr(&s.species),
            jstr(&s.class_name),
            s.count,
            s.min_level,
            s.max_level,
            s.level_120_plus,
            s.aggressive,
            s.carnivore,
            s.attack_on_sight,
            s.verified,
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"zones\": [\n");
    for (i, z) in zone_rows.iter().enumerate() {
        let comma = if i + 1 < zone_rows.len() { "," } else { "" };
        let inc_s = z.last_increase_ago_s.map(|v| format!("{v:.1}")).unwrap_or_else(|| "null".into());
        let dec_s = z.last_decrease_ago_s.map(|v| format!("{v:.1}")).unwrap_or_else(|| "null".into());
        out.push_str(&format!(
            "    {{\"name\":{},\"container\":{},\"enabled\":{},\"current\":{},\"current_weight\":{:.1},\"live_dinos\":{},\"desired\":{},\"min_desired\":{},\"max_npc\":{},\"fill_pct\":{:.1},\"below_normal\":{},\"spawns_5m\":{},\"deaths_5m\":{},\"spawns_10m\":{},\"deaths_10m\":{},\"num_spawned_total\":{},\"num_spawn_failures\":{},\"last_increase_ago_s\":{inc_s},\"last_decrease_ago_s\":{dec_s}}}{comma}\n",
            jstr(&z.name),
            jstr(&z.container),
            z.enabled,
            z.current,
            z.current_weight,
            z.live_dinos,
            z.desired,
            z.min_desired,
            z.max_npc,
            z.fill_pct,
            z.below_normal,
            z.spawns_5m,
            z.deaths_5m,
            z.spawns_10m,
            z.deaths_10m,
            z.num_spawned_total,
            z.num_spawn_failures,
        ));
    }
    out.push_str("  ]\n");
    out.push_str("}\n");

    let tmp = dir.join("dino-census.json.tmp");
    let dst = dir.join("dino-census.json");
    if std::fs::write(&tmp, &out).is_ok() {
        let _ = std::fs::rename(&tmp, &dst);
    }
    eprintln!(
        "livemods: dino census: {} wild ({} species, avg {:.1}, {:.1}% aggressive), {} zones ({} below normal) in {:.2} ms",
        total_wild,
        species_list.len(),
        avg_level,
        agg_pct,
        zones_enabled,
        zones_below_normal,
        scan_ms
    );
}

fn jstr(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

