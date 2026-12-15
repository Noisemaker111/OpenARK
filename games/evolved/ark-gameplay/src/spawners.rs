//! World rules, wild dino spawners, harvest resource repopulation, and supply crates
//! (`ANPCZoneManager`, `FNPCSpawnEntry`, `ASupplyCrateSpawningVolume`,
//! `APrimalStructureItemContainer_SupplyCrate`, `FSupplyCrateItemSet`, `FSupplyCrateItemEntry`).
//!
//! Audited 1:1 against decompiled `ShooterGameServer.exe` C++ source:
//! - `ANPCZoneManager::CheckIncreaseNPC` (`0x1403b0290`: randomized respawn interval `[min, max]`)
//! - `ANPCZoneManager::IsValidNPCEntry` (`0x1403b0970`: `round(cap * pct).max(1)` per-class cap)
//! - `ANPCZoneManager::SpawnFromEntries` (`0x1403b2250`) & `SpawnNPC` (`0x1403b94f0`)
//! - `ASupplyCrateSpawningVolume::ASupplyCrateSpawningVolume` (`0x140ff0920`)
//! - `APrimalStructureItemContainer_SupplyCrate::APrimalStructureItemContainer_SupplyCrate` (`0x1409dbaf0`:
//!   `InitialTimeToLoseHealth = 120s`, `IntervalTimeToLoseHealth = 20s`, `IntervalPercentHealthToLose = 0.1`,
//!   `AboveOneExtraQualityMultiplier = 1.2`)
//! - `APrimalStructureItemContainer_SupplyCrate::GenerateCrateItems` (`0x1409dc9c0`)
//! - `APrimalStructureItemContainer_SupplyCrate::LoseHealth` (`0x1409dc2f0`) & `StartLosingHealth` (`0x1409dc460`)
//! - `UPrimalInventoryComponent::GenerateCrateItems` (`0x140789ea0`)

use std::collections::HashMap;

use crate::{DeterministicRng, Vec3};

/// Difficulty & wild dino level distribution (`AShooterGameMode::DifficultyValue` / `OverrideOfficialDifficulty`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DifficultyConfig {
    /// `DifficultyOffset` in `[0.0, 1.0]` (maps to `0.5..=4.0` on TheIsland without override).
    pub difficulty_offset: f32,
    /// `OverrideOfficialDifficulty` (`> 0.0` replaces the computed difficulty value; `5.0` -> max wild level 150).
    pub override_official_difficulty: f32,
    /// `ANPCZoneManager::NPCLerpToMaxRandomBaseLevel` (+0x0538) in `[0.0, 1.0]`.
    pub lerp_to_max_random_level: f32,
}

impl Default for DifficultyConfig {
    fn default() -> Self {
        Self {
            difficulty_offset: 1.0,
            override_official_difficulty: 5.0,
            lerp_to_max_random_level: 0.0,
        }
    }
}

impl DifficultyConfig {
    /// Effective difficulty value (ASE formula: `OverrideOfficialDifficulty` if `> 0`, else `0.5 + 3.5 * offset`).
    #[inline]
    pub fn effective_difficulty(&self) -> f32 {
        if self.override_official_difficulty > 0.0 {
            self.override_official_difficulty
        } else {
            0.5 + 3.5 * self.difficulty_offset.clamp(0.0, 1.0)
        }
    }

    /// Maximum wild dino base level (`round(30 * effective_difficulty)`).
    #[inline]
    pub fn max_wild_level(&self) -> i32 {
        (30.0 * self.effective_difficulty()).round().max(1.0) as i32
    }

    /// Rolls a wild dino base level from the 30 official ASE difficulty buckets (`1..=30`),
    /// honoring `NPCLerpToMaxRandomBaseLevel` and entry min/max offsets & multipliers.
    pub fn roll_wild_level(
        &self,
        rng: &mut DeterministicRng,
        min_level_offset: f32,
        max_level_offset: f32,
        min_level_mult: f32,
        max_level_mult: f32,
    ) -> i32 {
        let diff = self.effective_difficulty();
        let raw_bucket = rng.range_i32(1, 30) as f32;
        let lerped_bucket =
            raw_bucket + (30.0 - raw_bucket) * self.lerp_to_max_random_level.clamp(0.0, 1.0);
        let mut lvl = (lerped_bucket * diff).round().max(1.0);

        let mult_lo = if min_level_mult > 0.0 { min_level_mult } else { 1.0 };
        let mult_hi = if max_level_mult > 0.0 { max_level_mult } else { mult_lo };
        let mult = mult_lo + (mult_hi - mult_lo) * rng.next_f32();
        let off = min_level_offset + (max_level_offset - min_level_offset) * rng.next_f32();
        lvl = (lvl * mult + off).round().max(1.0);
        lvl as i32
    }
}

/// One weighted wild dino entry (`FNPCSpawnEntry`, 280 bytes in `ShooterGameServer.pdb`).
#[derive(Clone, Debug, PartialEq)]
pub struct NpcSpawnEntry {
    pub entry_name: String,
    pub dino_class: String,
    pub entry_weight: f32,
    pub group_count: u32,
    pub min_level_offset: f32,
    pub max_level_offset: f32,
    pub min_level_mult: f32,
    pub max_level_mult: f32,
}

impl NpcSpawnEntry {
    pub fn simple(dino_class: impl Into<String>, weight: f32) -> Self {
        let cls = dino_class.into();
        Self {
            entry_name: cls.clone(),
            dino_class: cls,
            entry_weight: weight,
            group_count: 1,
            min_level_offset: 0.0,
            max_level_offset: 0.0,
            min_level_mult: 1.0,
            max_level_mult: 1.0,
        }
    }
}

/// Per-class population cap (`FNPCSpawnLimit` in `ANPCZoneManager::NPCSpawnLimits` +0x0580).
#[derive(Clone, Debug, PartialEq)]
pub struct NpcSpawnLimit {
    pub dino_class: String,
    /// Max fraction of zone cap (`MaxPercentageOfDesiredNumToAllow`, e.g., `0.05` = 5% of zone).
    pub max_percentage_of_desired_num: f32,
}

/// One spawned wild dino event emitted by `NpcZoneManager`.
#[derive(Clone, Debug, PartialEq)]
pub struct WildSpawnEvent {
    pub dino_class: String,
    pub base_level: i32,
    pub location: Vec3,
}

/// Wild dino zone spawner (`ANPCZoneManager`).
#[derive(Clone, Debug)]
pub struct NpcZoneManager {
    pub enabled: bool,
    pub min_desired_npcs: u32,
    pub max_npcs: u32,
    pub desired_npc_multiplier: f32,
    pub increase_interval_secs: f32,
    /// `TheIncreaseNPCIntervalMax` (`ANPCZoneManager::CheckIncreaseNPC` `0x1403b0290`):
    /// when `> 0.0`, next interval is uniform in `[increase_interval_secs, increase_interval_max_secs]`.
    pub increase_interval_max_secs: f32,
    pub next_increase_interval_secs: f32,
    pub min_player_distance: f32,
    pub min_structure_distance: f32,
    pub min_tamed_dino_distance: f32,
    pub entries: Vec<NpcSpawnEntry>,
    pub limits: Vec<NpcSpawnLimit>,
    pub active_counts: HashMap<String, u32>,
    pub last_increase_time: f64,
}

impl NpcZoneManager {
    pub fn new(min_desired_npcs: u32, max_npcs: u32) -> Self {
        Self {
            enabled: true,
            min_desired_npcs,
            max_npcs,
            desired_npc_multiplier: 1.0,
            increase_interval_secs: 60.0,
            increase_interval_max_secs: 0.0,
            next_increase_interval_secs: -1.0,
            min_player_distance: 4500.0,
            min_structure_distance: 3500.0,
            min_tamed_dino_distance: 2500.0,
            entries: Vec::new(),
            limits: Vec::new(),
            active_counts: HashMap::new(),
            last_increase_time: -1e9,
        }
    }

    #[inline]
    pub fn total_active(&self) -> u32 {
        self.active_counts.values().copied().sum()
    }

    #[inline]
    pub fn effective_desired_cap(&self) -> u32 {
        let scaled = ((self.min_desired_npcs as f32) * self.desired_npc_multiplier).round() as u32;
        scaled.min(self.max_npcs)
    }

    /// Checks whether `dino_class` is below its `FNPCSpawnLimit` cap, matching
    /// `ANPCZoneManager::IsValidNPCEntry` (`0x1403b0970`, lines 4617-4622):
    /// `max_for_class = round(UseDesiredNumberOfNPC * pct).max(1)`.
    pub fn is_class_under_limit(&self, dino_class: &str) -> bool {
        let cap = self.effective_desired_cap();
        if self.total_active() >= cap {
            return false;
        }
        if let Some(lim) = self.limits.iter().find(|l| l.dino_class == dino_class) {
            let max_for_class = ((cap as f32) * lim.max_percentage_of_desired_num)
                .round()
                .max(1.0) as u32;
            let current = self.active_counts.get(dino_class).copied().unwrap_or(0);
            return current < max_for_class;
        }
        true
    }

    /// Checks whether a candidate spawn point respects player, structure, and tamed-dino exclusion radii.
    pub fn is_spawn_point_clear(
        &self,
        candidate: Vec3,
        players: &[Vec3],
        structures: &[Vec3],
        tamed_dinos: &[Vec3],
    ) -> bool {
        let p_sq = self.min_player_distance * self.min_player_distance;
        let s_sq = self.min_structure_distance * self.min_structure_distance;
        let d_sq = self.min_tamed_dino_distance * self.min_tamed_dino_distance;
        !players.iter().any(|&p| p.dist_sq_2d(candidate) < p_sq)
            && !structures.iter().any(|&s| s.dist_sq_2d(candidate) < s_sq)
            && !tamed_dinos.iter().any(|&d| d.dist_sq_2d(candidate) < d_sq)
    }

    /// Picks a weighted eligible `NpcSpawnEntry` respecting `NPCSpawnLimits`.
    pub fn select_weighted_entry(&self, rng: &mut DeterministicRng) -> Option<&NpcSpawnEntry> {
        let mut total_weight = 0.0f32;
        for e in &self.entries {
            if e.entry_weight > 0.0 && self.is_class_under_limit(&e.dino_class) {
                total_weight += e.entry_weight;
            }
        }
        if total_weight <= 0.0 {
            return None;
        }
        let mut roll = rng.next_f32() * total_weight;
        for e in &self.entries {
            if e.entry_weight <= 0.0 || !self.is_class_under_limit(&e.dino_class) {
                continue;
            }
            if roll < e.entry_weight {
                return Some(e);
            }
            roll -= e.entry_weight;
        }
        self.entries
            .iter()
            .rev()
            .find(|e| e.entry_weight > 0.0 && self.is_class_under_limit(&e.dino_class))
    }

    /// Runs one spawn tick (`ANPCZoneManager::SpawnNPCs`).
    #[allow(clippy::too_many_arguments)]
    pub fn tick_spawn(
        &mut self,
        world_time: f64,
        difficulty: &DifficultyConfig,
        candidate_points: &[Vec3],
        players: &[Vec3],
        structures: &[Vec3],
        tamed_dinos: &[Vec3],
        rng: &mut DeterministicRng,
    ) -> Vec<WildSpawnEvent> {
        let mut spawned = Vec::new();
        if !self.enabled || candidate_points.is_empty() {
            return spawned;
        }
        if self.next_increase_interval_secs < 0.0 {
            self.next_increase_interval_secs = if self.increase_interval_max_secs > 0.0 {
                self.increase_interval_secs
                    + (self.increase_interval_max_secs - self.increase_interval_secs)
                        * rng.next_f32()
            } else {
                self.increase_interval_secs
            };
        }
        if (world_time - self.last_increase_time) < self.next_increase_interval_secs as f64 {
            return spawned;
        }
        self.last_increase_time = world_time;
        self.next_increase_interval_secs = -1.0;

        let cap = self.effective_desired_cap();
        while self.total_active() < cap {
            let Some(entry) = self.select_weighted_entry(rng).cloned() else {
                break;
            };
            // Find a clear spawn point.
            let start = rng.range_usize(candidate_points.len());
            let mut chosen = None;
            for offset in 0..candidate_points.len() {
                let pt = candidate_points[(start + offset) % candidate_points.len()];
                if self.is_spawn_point_clear(pt, players, structures, tamed_dinos) {
                    chosen = Some(pt);
                    break;
                }
            }
            let Some(loc) = chosen else {
                break;
            };
            for _ in 0..entry.group_count.max(1) {
                if self.total_active() >= cap || !self.is_class_under_limit(&entry.dino_class) {
                    break;
                }
                let lvl = difficulty.roll_wild_level(
                    rng,
                    entry.min_level_offset,
                    entry.max_level_offset,
                    entry.min_level_mult,
                    entry.max_level_mult,
                );
                *self.active_counts.entry(entry.dino_class.clone()).or_insert(0) += 1;
                spawned.push(WildSpawnEvent {
                    dino_class: entry.dino_class.clone(),
                    base_level: lvl,
                    location: loc,
                });
            }
        }
        spawned
    }

    pub fn on_dino_removed(&mut self, dino_class: &str) {
        if let Some(c) = self.active_counts.get_mut(dino_class) {
            *c = c.saturating_sub(1);
        }
    }
}

/// Harvestable resource node (tree, rock, metal node, bush) with depletion & repopulation timers.
#[derive(Clone, Debug, PartialEq)]
pub struct HarvestNode {
    pub id: u32,
    pub resource_class: String,
    pub location: Vec3,
    pub max_health: f32,
    pub current_health: f32,
    pub base_yield_per_hit: f32,
    pub respawn_period_secs: f32,
    pub depleted_at_time: Option<f64>,
    pub no_respawn_radius: f32,
}

impl HarvestNode {
    pub fn new(
        id: u32,
        resource_class: impl Into<String>,
        location: Vec3,
        max_health: f32,
        base_yield_per_hit: f32,
        respawn_period_secs: f32,
    ) -> Self {
        Self {
            id,
            resource_class: resource_class.into(),
            location,
            max_health,
            current_health: max_health,
            base_yield_per_hit,
            respawn_period_secs,
            depleted_at_time: None,
            no_respawn_radius: 7500.0,
        }
    }

    /// Applies one harvest hit. Returns `(items_harvested, depleted_now)`.
    pub fn harvest(
        &mut self,
        damage: f32,
        harvest_amount_mult: f32,
        harvest_health_mult: f32,
        clamp_damage: bool,
        world_time: f64,
    ) -> (u32, bool) {
        if self.depleted_at_time.is_some() || damage <= 0.0 {
            return (0, false);
        }
        let eff_max = (self.max_health * harvest_health_mult).max(1.0);
        if self.current_health > eff_max {
            self.current_health = eff_max;
        }
        let applied = if clamp_damage {
            damage.min(self.current_health)
        } else {
            damage
        };
        let yield_f = (applied / eff_max.max(1.0))
            * self.base_yield_per_hit
            * harvest_amount_mult.max(0.0);
        let qty = yield_f.round().max(1.0) as u32;
        self.current_health = (self.current_health - damage).max(0.0);
        let depleted = self.current_health <= 0.0;
        if depleted {
            self.depleted_at_time = Some(world_time);
        }
        (qty, depleted)
    }

    /// Attempts to repopulate the node if its respawn timer elapsed and no player/structure blocks it.
    pub fn try_repopulate(
        &mut self,
        world_time: f64,
        respawn_period_mult: f32,
        harvest_health_mult: f32,
        players: &[Vec3],
        structures: &[Vec3],
    ) -> bool {
        let Some(depleted_at) = self.depleted_at_time else {
            return false;
        };
        let period = (self.respawn_period_secs * respawn_period_mult.max(0.01)) as f64;
        if (world_time - depleted_at) < period {
            return false;
        }
        let r_sq = self.no_respawn_radius * self.no_respawn_radius;
        let blocked = players.iter().any(|&p| p.dist_sq_2d(self.location) < r_sq)
            || structures.iter().any(|&s| s.dist_sq_2d(self.location) < r_sq);
        if blocked {
            return false;
        }
        self.current_health = (self.max_health * harvest_health_mult).max(1.0);
        self.depleted_at_time = None;
        true
    }
}

/// One loot entry inside a supply crate set (`FSupplyCrateItemEntry`, 144 bytes in PDB).
#[derive(Clone, Debug, PartialEq)]
pub struct SupplyCrateItemEntry {
    pub item_class: String,
    pub entry_weight: f32,
    pub min_quantity: f32,
    pub max_quantity: f32,
    pub quantity_power: f32,
    pub min_quality: f32,
    pub max_quality: f32,
    pub quality_power: f32,
    pub force_blueprint: bool,
    pub chance_to_be_blueprint: f32,
}

/// One loot set inside a supply crate (`FSupplyCrateItemSet`, 64 bytes in PDB).
#[derive(Clone, Debug, PartialEq)]
pub struct SupplyCrateItemSet {
    pub set_name: String,
    pub set_weight: f32,
    pub min_num_items: f32,
    pub max_num_items: f32,
    pub num_items_power: f32,
    pub random_without_replacement: bool,
    pub entries: Vec<SupplyCrateItemEntry>,
}

/// One rolled loot drop from a supply crate.
#[derive(Clone, Debug, PartialEq)]
pub struct SupplyCrateDrop {
    pub item_class: String,
    pub quantity: u32,
    pub quality_rating: f32,
    pub is_blueprint: bool,
}

/// Exact `APrimalStructureItemContainer_SupplyCrate::GenerateCrateItems` (`0x1409dc9c0`, lines 738-751):
/// scales a crate's quality multiplier above `1.0` by `AboveOneExtraQualityMultiplier` (default `1.2`).
#[inline]
pub fn scale_crate_quality_mult(raw_mult: f32, above_one_extra_mult: f32) -> f32 {
    if raw_mult > 1.0 {
        (raw_mult - 1.0) * above_one_extra_mult + 1.0
    } else {
        raw_mult
    }
}

/// Computes remaining supply crate health fraction (`[0.0, 1.0]`) after `elapsed_since_landed_secs`,
/// matching `APrimalStructureItemContainer_SupplyCrate::BeginPlay` (`0x1409dbf00`),
/// `StartLosingHealth` (`0x1409dc460`), and `LoseHealth` (`0x1409dc2f0`):
/// defaults `initial_delay = 120.0`, `interval = 20.0`, `pct_per_interval = 0.1`
/// (first tick at `120s`, empty/destroyed at `300s`).
#[inline]
pub fn crate_health_fraction_at(
    elapsed_since_landed_secs: f32,
    initial_time_to_lose_health: f32,
    interval_time_to_lose_health: f32,
    interval_percent_health_to_lose: f32,
) -> f32 {
    if elapsed_since_landed_secs < initial_time_to_lose_health
        || interval_time_to_lose_health <= 0.0
        || interval_percent_health_to_lose <= 0.0
    {
        return 1.0;
    }
    let after_initial = elapsed_since_landed_secs - initial_time_to_lose_health;
    let ticks = 1.0 + (after_initial / interval_time_to_lose_health).floor();
    (1.0 - ticks * interval_percent_health_to_lose).max(0.0)
}

/// Power-curved interpolation matching UE4/ASE loot roll formula:
/// `min + (max - min) * rng.powf(power)`.
#[inline]
fn power_roll(min: f32, max: f32, power: f32, u: f32) -> f32 {
    if max <= min {
        return min;
    }
    let p = if power > 0.0 { power } else { 1.0 };
    min + (max - min) * u.clamp(0.0, 1.0).powf(p)
}

/// Exact `UPrimalInventoryComponent::GenerateCrateItems` (`0x140789ea0`) integer roll:
/// `min + round((max - min) * rng.powf(power))` (MSVC half-up round).
#[inline]
fn power_roll_int(min: f32, max: f32, power: f32, u: f32) -> i32 {
    if max <= min {
        return min as i32;
    }
    let p = if power > 0.0 { power } else { 1.0 };
    let delta = (max - min) * u.clamp(0.0, 1.0).powf(p);
    (min + delta.round()) as i32
}

/// Supply crate loot generator & spawn timer (`APrimalStructureItemContainer_SupplyCrate`).
#[derive(Clone, Debug)]
pub struct SupplyCrateSpawner {
    pub sets: Vec<SupplyCrateItemSet>,
    pub spawn_interval_secs: f32,
    pub crate_lifetime_secs: f32,
    /// `MinQualityMultiplier` / `MaxQualityMultiplier` / `AboveOneExtraQualityMultiplier` (`0x1409dbaf0`: 1.0, 1.0, 1.2).
    pub min_quality_mult: f32,
    pub max_quality_mult: f32,
    pub above_one_extra_quality_mult: f32,
    pub last_spawn_time: f64,
    pub active_crate_despawn_time: Option<f64>,
}

impl SupplyCrateSpawner {
    pub fn new(sets: Vec<SupplyCrateItemSet>, spawn_interval_secs: f32, crate_lifetime_secs: f32) -> Self {
        Self {
            sets,
            spawn_interval_secs,
            crate_lifetime_secs,
            min_quality_mult: 1.0,
            max_quality_mult: 1.0,
            above_one_extra_quality_mult: 1.2,
            last_spawn_time: -1e9,
            active_crate_despawn_time: None,
        }
    }

    /// Generates loot items for one crate drop according to `APrimalStructureItemContainer_SupplyCrate::GenerateCrateItems`
    /// (`0x1409dc9c0`) and `UPrimalInventoryComponent::GenerateCrateItems` (`0x140789ea0`).
    pub fn roll_loot(
        &self,
        loot_quality_mult: f32,
        rng: &mut DeterministicRng,
    ) -> Vec<SupplyCrateDrop> {
        let mut drops = Vec::new();
        let total_set_weight: f32 = self.sets.iter().map(|s| s.set_weight.max(0.0)).sum();
        if total_set_weight <= 0.0 {
            return drops;
        }
        let mut set_roll = rng.next_f32() * total_set_weight;
        let mut chosen_set = &self.sets[0];
        for s in &self.sets {
            let w = s.set_weight.max(0.0);
            if set_roll < w {
                chosen_set = s;
                break;
            }
            set_roll -= w;
        }

        if chosen_set.entries.is_empty() {
            return drops;
        }

        let num_items = power_roll_int(
            chosen_set.min_num_items,
            chosen_set.max_num_items,
            chosen_set.num_items_power,
            rng.next_f32(),
        )
        .max(1) as usize;

        let eff_min_q_mult = scale_crate_quality_mult(
            self.min_quality_mult,
            self.above_one_extra_quality_mult,
        ) * loot_quality_mult.max(0.0);
        let eff_max_q_mult = scale_crate_quality_mult(
            self.max_quality_mult,
            self.above_one_extra_quality_mult,
        ) * loot_quality_mult.max(0.0);

        let mut available: Vec<usize> = (0..chosen_set.entries.len()).collect();
        for _ in 0..num_items {
            if available.is_empty() {
                break;
            }
            let total_w: f32 = available
                .iter()
                .map(|&idx| chosen_set.entries[idx].entry_weight.max(0.0))
                .sum();
            if total_w <= 0.0 {
                break;
            }
            let mut r = rng.next_f32() * total_w;
            let mut picked_pos = available.len() - 1;
            for (pos, &idx) in available.iter().enumerate() {
                let w = chosen_set.entries[idx].entry_weight.max(0.0);
                if r < w {
                    picked_pos = pos;
                    break;
                }
                r -= w;
            }
            let entry_idx = if chosen_set.random_without_replacement {
                available.remove(picked_pos)
            } else {
                available[picked_pos]
            };
            let entry = &chosen_set.entries[entry_idx];
            let qty = power_roll_int(
                entry.min_quantity,
                entry.max_quantity,
                entry.quantity_power,
                rng.next_f32(),
            )
            .max(1) as u32;
            let q_lo = entry.min_quality * eff_min_q_mult;
            let q_hi = entry.max_quality * eff_max_q_mult;
            let quality = power_roll(q_lo, q_hi, entry.quality_power, rng.next_f32());
            let is_bp = entry.force_blueprint || rng.next_f32() < entry.chance_to_be_blueprint;
            drops.push(SupplyCrateDrop {
                item_class: entry.item_class.clone(),
                quantity: qty,
                quality_rating: quality,
                is_blueprint: is_bp,
            });
        }
        drops
    }

    /// Ticks supply crate spawn & lifetime timers. Returns `Some(loot)` when a new crate drops.
    pub fn tick(
        &mut self,
        world_time: f64,
        loot_quality_mult: f32,
        rng: &mut DeterministicRng,
    ) -> Option<Vec<SupplyCrateDrop>> {
        if let Some(despawn_at) = self.active_crate_despawn_time {
            if world_time >= despawn_at {
                self.active_crate_despawn_time = None;
            } else {
                return None;
            }
        }
        if (world_time - self.last_spawn_time) < self.spawn_interval_secs as f64 {
            return None;
        }
        self.last_spawn_time = world_time;
        self.active_crate_despawn_time = Some(world_time + self.crate_lifetime_secs as f64);
        Some(self.roll_loot(loot_quality_mult, rng))
    }
}
