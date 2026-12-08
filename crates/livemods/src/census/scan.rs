//! Single-pass wild dino and spawn-zone census scanner writing `dino-census.json`.
use super::aggression::{TeamDef, inspect_ai, inspect_wild_attacks, measured_player_desire, read_team_defs};
use super::zones::{SHORT_WINDOW_SECS, WINDOW_SECS, ZoneTrack, apply_zone_diff, is_dead_or_gone};
use ark_contracts::kv::{atomic_write_logged, json_quote, now_unix_s};
use ark_contracts::paths::DINO_CENSUS_JSON;
use ark_server_abi::offsets::{
    LEVEL_ACTORS, OBJ_CLASS, VOL_COUNT_WEIGHTS, VOL_HIBERNATED_WEIGHTS, VOL_OVERLAPPED_DINOS, WILD_TEAM_MAX,
    WORLD_GAME_STATE,
};
use ark_server_abi::reflect;
use ark_server_abi::ue::{WeakPtr, fstring_non_empty, read_tarray};
use ark_server_abi::world::{clean_container_name, world_levels};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

#[derive(Clone, Copy)]
pub struct BoolSpec {
    off: usize,
    mask: u8,
}

impl BoolSpec {
    #[inline]
    pub unsafe fn read(self, obj: usize) -> bool {
        (unsafe { *((obj + self.off) as *const u8) } & self.mask) != 0
    }
}

pub struct DinoClassMeta {
    pub species: String,
    pub class_name: String,
    pub carnivore: bool,
    pub attack_on_sight: bool,
    pub verified: bool,
    pub pending_kill: Option<BoolSpec>,
    pub is_dead: Option<BoolSpec>,
    pub team_off: Option<usize>,
    pub tamer_off: Option<usize>,
    pub tribe_off: Option<usize>,
    pub status_off: Option<usize>,
}

pub enum ActorKind {
    Other,
    Zone { pending_kill: Option<BoolSpec> },
    Dino(DinoClassMeta),
}

pub struct StatusClassMeta {
    base_off: Option<usize>,
    extra_off: Option<usize>,
}

pub struct CensusState {
    pub started_unix_s: u64,
    pub last_zone_check: Option<Instant>,
    pub last_poll: Option<Instant>,
    pub levels_sig: (usize, i32),
    pub zones: HashMap<usize, ZoneTrack>,
    pub zone_order: Vec<usize>,
    pub seen_wild: HashSet<u64>,
    pub class_cache: HashMap<usize, ActorKind>,
    pub status_cache: HashMap<usize, StatusClassMeta>,
    pub initial_done: bool,
    pub loaded_at: Instant,
    pub req_seen_during_defer: bool,
    pub last_total_actors: Option<u32>,
    pub last_total_wild: Option<u32>,
    pub last_total_tamed: Option<u32>,
}

impl CensusState {
    pub fn new() -> Self {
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
            req_seen_during_defer: false,
            last_total_actors: None,
            last_total_wild: None,
            last_total_tamed: None,
        }
    }
}

fn bool_spec(obj: usize, field: &'static str) -> Option<BoolSpec> {
    reflect::bool_spec(obj, field).map(|(off, mask)| BoolSpec { off, mask })
}

pub fn classify_actor(cache: &mut HashMap<usize, ActorKind>, actor: usize) -> &ActorKind {
    let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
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
            let stops_outside_reach =
                atk.max_range > 0.0 && ai.attack_dest_offset > atk.max_range && ai.flying_stop_offset > atk.max_range;
            let measured = measured_player_desire(&class_name);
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
            ActorKind::Zone { pending_kill: bool_spec(actor, "bPendingKillPending") }
        } else {
            ActorKind::Other
        }
    })
}

fn dino_level(status_cache: &mut HashMap<usize, StatusClassMeta>, actor: usize, status_off: Option<usize>) -> i32 {
    let Some(off) = status_off else { return 1 };
    let sc = unsafe { *((actor + off) as *const usize) };
    if sc == 0 {
        return 1;
    }
    let cls = unsafe { *((sc + OBJ_CLASS) as *const usize) };
    let meta = status_cache.entry(cls).or_insert_with(|| StatusClassMeta {
        base_off: reflect::offset(sc, "BaseCharacterLevel"),
        extra_off: reflect::offset(sc, "ExtraCharacterLevel"),
    });
    let base = meta.base_off.map(|o| unsafe { *((sc + o) as *const i32) }).unwrap_or(1);
    let extra = meta.extra_off.map(|o| unsafe { *((sc + o) as *const u16) }).unwrap_or(0) as i32;
    (base + extra).max(1)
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
        self.min_level = self.min_level.min(level);
        self.max_level = self.max_level.max(level);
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

fn world_network_time(world: usize) -> Option<f64> {
    let gs = unsafe { *((world + WORLD_GAME_STATE) as *const usize) };
    if gs == 0 {
        return None;
    }
    reflect::get::<f64>(gs, "NetworkTime").filter(|&t| t > 0.0)
}

pub fn write_census(st: &mut CensusState, world: usize, dir: &Path) {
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

    let mut by_class: HashMap<usize, SpeciesAgg> = HashMap::with_capacity(160);
    let mut zone_ptrs: Vec<usize> = Vec::with_capacity(256);
    let mut active_zone_set: HashSet<usize> = HashSet::with_capacity(256);

    for li in 0..lnum {
        let level = unsafe { *levels.add(li) };
        if level == 0 {
            continue;
        }
        let (actors_raw, anum) = unsafe { read_tarray(level + LEVEL_ACTORS) };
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
            let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
            match classify_actor(&mut st.class_cache, actor) {
                ActorKind::Other => {}
                ActorKind::Zone { pending_kill } => {
                    if !pending_kill.is_some_and(|pk| unsafe { pk.read(actor) }) {
                        zone_ptrs.push(actor);
                        active_zone_set.insert(actor);
                    }
                }
                ActorKind::Dino(meta) => {
                    if meta.pending_kill.is_some_and(|pk| unsafe { pk.read(actor) })
                        || meta.is_dead.is_some_and(|d| unsafe { d.read(actor) })
                    {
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
                    total_min_level = total_min_level.min(level_val);
                    total_max_level = total_max_level.max(level_val);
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
                    let cw = unsafe { *((vol + VOL_COUNT_WEIGHTS) as *const f32) };
                    let hw = unsafe { *((vol + VOL_HIBERNATED_WEIGHTS) as *const f32) };
                    if cw.is_finite() && (0.0..100_000.0).contains(&cw) {
                        weight_sum += cw;
                    }
                    if hw.is_finite() && (0.0..100_000.0).contains(&hw) {
                        weight_sum += hw;
                    }
                    let (odata_raw, onum) = unsafe { read_tarray(vol + VOL_OVERLAPPED_DINOS) };
                    if !odata_raw.is_null() {
                        let odata = odata_raw as *const WeakPtr;
                        for oi in 0..onum {
                            let wp = unsafe { *odata.add(oi) };
                            if wp.serial_number != 0
                                && wp.object_index >= 0
                                && cur_keys.insert(wp.key())
                                && !is_dead_or_gone(wp.key())
                            {
                                live_dinos += 1;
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
            last_increase_ago_s: net_time.and_then(|nt| (last_inc > 0.0 && nt >= last_inc).then_some(nt - last_inc)),
            last_decrease_ago_s: net_time.and_then(|nt| (last_dec > 0.0 && nt >= last_dec).then_some(nt - last_dec)),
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
            json_quote(&s.species),
            json_quote(&s.class_name),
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
            json_quote(&z.name),
            json_quote(&z.container),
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
    out.push_str("  ]\n}\n");

    st.last_total_actors = Some(total_actors);
    st.last_total_wild = Some(total_wild);
    st.last_total_tamed = Some(total_tamed);

    atomic_write_logged("livemods", &dir.join(DINO_CENSUS_JSON), &out);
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
