//! Full dino lifecycle, taming, whistles, breeding, cryopods, boss tributes and
//! obelisk cluster-transfer parity (Stage 88.45, Track 5).
//!
//! Verified against decompiled `ShooterGameServer.exe` C++ in
//! `openark-engine/decompile/server/src/`:
//! - `APrimalDinoCharacter::GetAffinityIncreaseForFoodItem` (`0x140632850`):
//!   affinity `* TamingSpeedMultiplier * 4.0`; delegated to [`crate::combat`].
//! - `APrimalDinoCharacter::IncrementImprintingQuality` (`0x1406d2740`):
//!   increment scaled by `BabyImprintAmountMultiplier`, buff speed product,
//!   `BabyMatureSpeedMultiplier` and `BabyCuddleIntervalMultiplier` (each floored
//!   at `0.0001`), clamped to `1.0`.
//! - `APrimalDinoCharacter::UpdateMating` (`0x1406c9500`): only females drive
//!   mating; opposite sex, same species, not baby/neutered/has-rider, wandering
//!   or mating enabled; `MatingProgress` in `[0,1]`; on completion a female
//!   cooldown `NextAllowedMatingTime` is set between min/max time between matings.
//! - `APrimalDinoCharacter::SetBabyAge` (`0x1406c52c0`) / tooltip (`0x14064..`):
//!   `BabyAge < 0.10` baby, `>= 0.10` juvenile (trough-feedable, line 49440/47486:
//!   `0.1 < BabyAge || BabyAge == 0.1`), `>= 0.50` adolescent, `1.0` adult.
//! - `APrimalDinoCharacter::CanWhistle` (`0x140691080`) requires
//!   `bAllowWhistleThroughRemoteDino` and a valid remote target; group/ignore
//!   gates use `bIgnoreAllWhistles` (replicated) — mirrored here as
//!   `ignore_all_whistles` + `ignore_group_whistles`.
//! - `AShooterPlayerController::ServerUploadDino_Implementation` (`0x140e71640`),
//!   `ServerDownloadDino` (`0x140e6ead0`), `CanDownloadDino` (`0x140eb5af0`),
//!   `AShooterGameState::AllowDownloadDino_Implementation` (`0x140d95750`),
//!   `ClientSetArkTributeLimits` (`0x140e98ba0`): cluster tribute upload/download
//!   with per-species allowlist and tribute limits.
//!
//! The follow/targeting preset tables mirror `ark-ai`'s dumped stock tables
//! (`FollowDistanceMultipliers` at `0x1448D7248`, `NewFollowDistanceOffsets` at
//! `0x1448D7260`, `TamedAITargetingRangeMultipliers` from the AI controller
//! constructor `0x14058e310`) — duplicated because `ark-gameplay` must not depend
//! on `ark-ai`; values are identical.

use std::collections::{HashMap, HashSet};

use crate::DeterministicRng;
use crate::combat::{TamingConfig, TamingFoodPreference, TamingState};
use crate::status::{CharacterStatus, Stat, STAT_COUNT};

// ---------------------------------------------------------------- constants

pub const MAX_TAME_ORDERING_GROUPS: u8 = 10;
pub const BABY_JUVENILE_AGE: f32 = 0.10;
pub const JUVENILE_ADOLESCENT_AGE: f32 = 0.50;
pub const ADULT_AGE: f32 = 1.0;
pub const IMPRINT_MAX_STAT_BONUS: f32 = 0.20;
pub const IMPRINT_MAX_RIDER_BONUS: f32 = 0.30;
pub const INHERIT_HIGHER_PARENT_CHANCE: f32 = 0.55;
pub const MUTATION_CHANCE_PER_STAT: f32 = 0.025;
pub const MUTATION_WILD_POINTS: u32 = 2;
pub const CRYOPOD_MAX_CHARGE_SECS: f64 = 30.0 * 24.0 * 3600.0;
pub const CRYO_SICKNESS_SECS: f64 = 300.0;
pub const CRYO_SICKNESS_DAMAGE_MULT: f32 = 10.0;
pub const BOSS_TELEPORT_COUNTDOWN_SECS: f64 = 30.0;
pub const BOSS_ARENA_TIMER_SECS: f64 = 25.0 * 60.0;
pub const BOSS_MAX_PLAYERS: usize = 10;
pub const BOSS_MAX_DINOS: usize = 20;
pub const BOSS_MAX_DRAG_WEIGHT_PER_DINO: f32 = 560.0;
pub const CLUSTER_UPLOAD_EXPIRY_SECS: f64 = 24.0 * 3600.0;
pub const CLUSTER_MAX_ITEM_SLOTS_PER_PLAYER: usize = 50;
pub const DEFAULT_MALE_MATING_INTERVAL_SECS: f64 = 0.0;

pub const FOLLOW_DISTANCE_MULTIPLIERS: [f32; 5] = [1.0, 2.0, 3.5, 0.6, 0.25];
pub const FOLLOW_DISTANCE_OFFSETS_CM: [f32; 5] = [0.0, 350.0, 900.0, -25.0, -100.0];
pub const TAMED_TARGETING_RANGE_MULTIPLIERS: [f32; 4] = [1.0, 0.67, 0.25, 1.67];
pub const DEFAULT_FOLLOW_STOPPING_DISTANCE_CM: f32 = 250.0;
pub const DEFAULT_TAMED_TARGETING_RANGE_CM: f32 = 3000.0;

// ------------------------------------------------------------------ presets

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FollowDistancePreset {
    #[default]
    Medium = 0,
    High = 1,
    Highest = 2,
    Low = 3,
    Lowest = 4,
}
impl FollowDistancePreset {
    pub const fn multiplier(self) -> f32 { FOLLOW_DISTANCE_MULTIPLIERS[self as usize] }
    pub const fn offset_cm(self) -> f32 { FOLLOW_DISTANCE_OFFSETS_CM[self as usize] }
    pub const fn cycle_next(self) -> Self {
        match self { Self::Medium => Self::High, Self::High => Self::Highest, Self::Highest => Self::Low, Self::Low => Self::Lowest, Self::Lowest => Self::Medium }
    }
    pub fn effective_stopping_distance(self, base_cm: f32) -> f32 {
        (base_cm * self.multiplier() + self.offset_cm()).max(50.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TamedTargetingRangePreset {
    #[default]
    High = 0,
    Medium = 1,
    Low = 2,
    Highest = 3,
}
impl TamedTargetingRangePreset {
    pub const fn multiplier(self) -> f32 { TAMED_TARGETING_RANGE_MULTIPLIERS[self as usize] }
    pub fn effective_range_cm(self, base_cm: f32) -> f32 { base_cm * self.multiplier() }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Sex { #[default] Female, Male, None }
impl Sex { pub const fn opposite(self) -> Self { match self { Self::Female => Self::Male, Self::Male => Self::Female, Self::None => Self::None } } }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AggressionLevel { Passive, PassiveFlee, #[default] Neutral, Aggressive }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Whistle {
    FollowAll, FollowOne, StopAll, StopOne,
    Neutral, Passive, PassiveFlee, AttackMyTarget { target_id: u64 },
    Aggressive, MoveTo { x: f32, y: f32, z: f32 }, LandFlyer,
    CycleFollowDistance,
    SetFollowDistancePreset(FollowDistancePreset),
    SetTargetingRangePreset(TamedTargetingRangePreset),
    EnableWandering(bool), EnableMating(bool), EnableTurretMode(bool), EnableHarvesting(bool),
}
impl Whistle { pub const fn kind_name(&self) -> &'static str {
    match self { Self::FollowAll => "FollowAll", Self::FollowOne => "FollowOne", Self::StopAll => "StopAll", Self::StopOne => "StopOne", Self::Neutral => "Neutral", Self::Passive => "Passive", Self::PassiveFlee => "PassiveFlee", Self::AttackMyTarget { .. } => "AttackMyTarget", Self::Aggressive => "Aggressive", Self::MoveTo { .. } => "MoveTo", Self::LandFlyer => "LandFlyer", Self::CycleFollowDistance => "CycleFollowDistance", Self::SetFollowDistancePreset(_) => "SetFollowDistancePreset", Self::SetTargetingRangePreset(_) => "SetTargetingRangePreset", Self::EnableWandering(_) => "EnableWandering", Self::EnableMating(_) => "EnableMating", Self::EnableTurretMode(_) => "EnableTurretMode", Self::EnableHarvesting(_) => "EnableHarvesting" }
} }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrowthStage { Baby, Juvenile, Adolescent, Adult }
pub fn growth_stage(baby_age: f32, is_baby: bool) -> GrowthStage {
    if !is_baby || baby_age >= ADULT_AGE { GrowthStage::Adult }
    else if baby_age >= JUVENILE_ADOLESCENT_AGE { GrowthStage::Adolescent }
    else if baby_age >= BABY_JUVENILE_AGE { GrowthStage::Juvenile }
    else { GrowthStage::Baby }
}

// ------------------------------------------------------------------- dino

#[derive(Clone, Debug, PartialEq)]
pub struct DinoRecord {
    pub id: u64,
    pub species: String,
    pub sex: Sex,
    pub name: String,
    pub owner_player_id: u64,
    pub tribe_id: u64,
    pub tamed: bool,
    pub is_baby: bool,
    pub baby_age: f32,
    pub wild_points: [u32; STAT_COUNT],
    pub tamed_points: [u32; STAT_COUNT],
    pub colors: [u8; 6],
    pub xp: f32,
    pub level: u32,
    pub imprint_quality: f32,
    pub imprint_player_id: u64,
    pub next_cuddle_time: f64,
    pub neutered: bool,
    pub has_rider: bool,
    pub saddle_item: Option<String>,
    pub unconscious: bool,
    pub aggression: AggressionLevel,
    pub following: bool,
    pub follow_target_id: Option<u64>,
    pub attack_target_id: Option<u64>,
    pub move_to: Option<(f32, f32, f32)>,
    pub landed: bool,
    pub ordering_group: u8,
    pub ignore_group_whistles: bool,
    pub ignore_all_whistles: bool,
    pub follow_preset: FollowDistancePreset,
    pub targeting_preset: TamedTargetingRangePreset,
    pub enable_wandering: bool,
    pub enable_mating: bool,
    pub turret_mode: bool,
    pub harvesting: bool,
    pub prevent_upload: bool,
    pub drag_weight: f32,
    /// World location `[x, y, z]` in cm (Stage 88.48: `[0; 3]` = unknown/hydrated-nowhere).
    pub location: [f32; 3],
    /// World rotation `[pitch, yaw, roll]` in degrees (matches `.ark` `loc[3..6]` order).
    pub rotation: [f32; 3],
    pub mating_progress: f32,
    pub next_allowed_mating_time: f64,
    pub cryo_unconscious_vulnerable: bool,
}

impl DinoRecord {
    pub fn new(id: u64, species: impl Into<String>, sex: Sex) -> Self {
        Self { id, species: species.into(), sex, name: String::new(), owner_player_id: 0, tribe_id: 0, tamed: false, is_baby: false, baby_age: 1.0, wild_points: [0; STAT_COUNT], tamed_points: [0; STAT_COUNT], colors: [0; 6], xp: 0.0, level: 1, imprint_quality: 0.0, imprint_player_id: 0, next_cuddle_time: 0.0, neutered: false, has_rider: false, saddle_item: None, unconscious: false, aggression: AggressionLevel::Neutral, following: false, follow_target_id: None, attack_target_id: None, move_to: None, landed: false, ordering_group: 0, ignore_group_whistles: false, ignore_all_whistles: false, follow_preset: FollowDistancePreset::Medium, targeting_preset: TamedTargetingRangePreset::High, enable_wandering: false, enable_mating: false, turret_mode: false, harvesting: false, prevent_upload: false, drag_weight: 0.0, location: [0.0; 3], rotation: [0.0; 3], mating_progress: 0.0, next_allowed_mating_time: 0.0, cryo_unconscious_vulnerable: false }
    }
    pub fn baby(id: u64, species: impl Into<String>, sex: Sex, mother: &Self, father: &Self, rng: &mut DeterministicRng) -> Self {
        let mut d = Self::new(id, species, sex);
        d.tamed = true; d.is_baby = true; d.baby_age = 0.0;
        d.wild_points = inherit_wild_points(&mother.wild_points, &father.wild_points, rng);
        d.colors = inherit_colors(&mother.colors, &father.colors, rng);
        d.owner_player_id = mother.owner_player_id; d.tribe_id = mother.tribe_id;
        d.level = d.wild_points.iter().sum::<u32>() + 1;
        d
    }
    pub fn growth_stage(&self) -> GrowthStage { growth_stage(self.baby_age, self.is_baby) }
    pub const fn can_eat_from_trough(&self) -> bool { !self.is_baby || self.baby_age >= BABY_JUVENILE_AGE }
    pub fn set_ordering_group(&mut self, group: u8) -> Result<(), DinoClusterError> {
        if group > MAX_TAME_ORDERING_GROUPS { return Err(DinoClusterError::InvalidGroup(group)); }
        self.ordering_group = group; Ok(())
    }
    pub fn rename(&mut self, new_name: impl Into<String>) -> Result<(), DinoClusterError> {
        if !self.tamed { return Err(DinoClusterError::NotTamed); }
        self.name = new_name.into(); Ok(())
    }
    pub fn claim(&mut self, player_id: u64, tribe_id: u64) {
        self.owner_player_id = player_id; self.tribe_id = tribe_id;
        if self.imprint_player_id == 0 && self.is_baby { self.imprint_player_id = player_id; }
    }
    pub fn unclaim(&mut self) { self.owner_player_id = 0; self.tribe_id = 0; self.tamed = false; self.following = false; }
    pub fn set_neutered(&mut self, v: bool) { self.neutered = v; if v { self.enable_mating = false; self.mating_progress = 0.0; } }

    /// Stock whistle gate: tamed, owned by commander (player or same tribe),
    /// not ignoring all whistles, and group filter respected.
    pub fn can_receive_whistle(&self, commander: u64, tribe_id: u64, group: Option<u8>) -> bool {
        if !self.tamed || self.ignore_all_whistles { return false; }
        if !(self.owner_player_id == commander || (tribe_id != 0 && self.tribe_id == tribe_id)) { return false; }
        if let Some(g) = group && (self.ignore_group_whistles || self.ordering_group != g) { return false; }
        true
    }
    pub fn apply_whistle(&mut self, whistle: Whistle, commander: u64) -> bool {
        if self.ignore_all_whistles { return false; }
        match whistle {
            Whistle::FollowAll => { self.following = true; self.follow_target_id = Some(commander); }
            Whistle::FollowOne => { self.following = true; self.follow_target_id = Some(commander); }
            Whistle::StopAll | Whistle::StopOne => { self.following = false; self.follow_target_id = None; }
            Whistle::Neutral => self.aggression = AggressionLevel::Neutral,
            Whistle::Passive => self.aggression = AggressionLevel::Passive,
            Whistle::PassiveFlee => self.aggression = AggressionLevel::PassiveFlee,
            Whistle::Aggressive => self.aggression = AggressionLevel::Aggressive,
            Whistle::AttackMyTarget { target_id } => { self.aggression = AggressionLevel::Aggressive; self.attack_target_id = Some(target_id); }
            Whistle::MoveTo { x, y, z } => { self.move_to = Some((x, y, z)); self.following = false; }
            Whistle::LandFlyer => self.landed = true,
            Whistle::CycleFollowDistance => self.follow_preset = self.follow_preset.cycle_next(),
            Whistle::SetFollowDistancePreset(p) => self.follow_preset = p,
            Whistle::SetTargetingRangePreset(p) => self.targeting_preset = p,
            Whistle::EnableWandering(v) => self.enable_wandering = v,
            Whistle::EnableMating(v) => { if !self.neutered { self.enable_mating = v; } }
            Whistle::EnableTurretMode(v) => self.turret_mode = v,
            Whistle::EnableHarvesting(v) => self.harvesting = v,
        }
        true
    }
    pub fn imprint_stat_multiplier(&self, scale_mult: f32) -> f32 { 1.0 + IMPRINT_MAX_STAT_BONUS * self.imprint_quality.clamp(0.0, 1.0) * scale_mult.max(0.0) }
    pub fn rider_damage_resistance_multiplier(&self) -> f32 { 1.0 + IMPRINT_MAX_RIDER_BONUS * self.imprint_quality.clamp(0.0, 1.0) }
    pub fn incoming_damage_multiplier(&self) -> f32 { if self.cryo_unconscious_vulnerable && self.unconscious { CRYO_SICKNESS_DAMAGE_MULT } else { 1.0 } }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DinoClusterError {
    InvalidGroup(u8), NotTamed, NotOwned, MountedWithRider, PreventsUpload,
    InvalidSexPair, SameSpeciesRequired, Neutered, StillBaby, OnMatingCooldown,
    MatingNotEnabled, NotFemale, ImprintTooSoon, NotImprintPlayer, NotBaby,
    PodExpired, UploadExpired, NoTributeDownloads, SpeciesNotAllowed(String),
    ItemSlotsFull, ElementTransferBlocked, TributeMissing(String),
    BossPlayerLimit, BossDinoLimit, DragWeightExceeded(u64), BossNotStarted,
    PassiveFeedTooSoon, PassiveTooFar, WakeRisk,
    /// Release location/rotation had a non-finite component (NaN/inf) — Stage 88.48.
    NonFiniteTransform,
}
impl std::fmt::Display for DinoClusterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{self:?}") }
}
impl std::error::Error for DinoClusterError {}

/// Apply a whistle to every eligible dino in `dinos`; returns ids affected.
/// `FollowOne`/`StopOne`/`AttackMyTarget`/`MoveTo`/`LandFlyer` with
/// `single_target` set apply only to that dino (stock single-dino whistles).
pub fn apply_whistle_to_group(dinos: &mut [DinoRecord], commander: u64, tribe_id: u64, group: Option<u8>, whistle: Whistle, single_target: Option<u64>) -> Vec<u64> {
    let single_only = matches!(whistle, Whistle::FollowOne | Whistle::StopOne | Whistle::AttackMyTarget { .. } | Whistle::MoveTo { .. } | Whistle::LandFlyer)
        && single_target.is_some();
    let mut out = Vec::new();
    for d in dinos.iter_mut() {
        if single_only && single_target != Some(d.id) { continue; }
        if !d.can_receive_whistle(commander, tribe_id, group) { continue; }
        if d.apply_whistle(whistle, commander) { out.push(d.id); }
    }
    out
}

// ------------------------------------------------------------------- taming

#[derive(Clone, Debug, PartialEq)]
pub struct TamingSession {
    pub state: TamingState,
    pub passive_feed_cooldown_secs: f64,
    pub next_passive_feed_time: f64,
    pub tamer_player_id: u64,
    pub tribe_id: u64,
}
impl TamingSession {
    pub fn new(config: TamingConfig, base_level: i32, ineffectiveness_multiplier: f32, tamer: u64, tribe: u64) -> Self {
        Self { state: TamingState::new(config, base_level, ineffectiveness_multiplier), passive_feed_cooldown_secs: 0.0, next_passive_feed_time: 0.0, tamer_player_id: tamer, tribe_id: tribe }
    }
    pub fn feed_ko(&mut self, status: &mut CharacterStatus, pref: &TamingFoodPreference, taming_speed_mult: f32, base_tame_rate: f32, now: f64) -> bool {
        self.state.feed(status, pref, taming_speed_mult, base_tame_rate, now)
    }
    /// Passive (waking) tame: requires proximity and respects the per-dino
    /// feeding cooldown; damage resets affinity (see `on_damage_received`).
    #[allow(clippy::too_many_arguments)]
    pub fn feed_passive(&mut self, status: &mut CharacterStatus, pref: &TamingFoodPreference, taming_speed_mult: f32, base_tame_rate: f32, now: f64, feeder_dist_cm: f32, max_dist_cm: f32) -> Result<bool, DinoClusterError> {
        if feeder_dist_cm > max_dist_cm { return Err(DinoClusterError::PassiveTooFar); }
        if now < self.next_passive_feed_time { return Err(DinoClusterError::PassiveFeedTooSoon); }
        let done = self.state.feed(status, pref, taming_speed_mult, base_tame_rate, now);
        self.next_passive_feed_time = now + self.passive_feed_cooldown_secs;
        Ok(done)
    }
    pub fn on_damage_received(&mut self, damage: f32, max_health: f32) { self.state.on_damage_received(damage, max_health); }
    pub fn complete(&mut self, dino: &mut DinoRecord, status: &mut CharacterStatus, multipliers: &crate::status::StatMultipliers, rng: &mut DeterministicRng) {
        let bonus = self.state.bonus_levels();
        let choices: Vec<Stat> = (0..bonus).map(|_| Stat::from_index(rng.range_usize(STAT_COUNT)).unwrap_or(Stat::Health)).collect();
        self.state.finalize_tame(status, if choices.is_empty() { &[Stat::Health] } else { &choices }, multipliers);
        dino.tamed = true;
        dino.owner_player_id = self.tamer_player_id; dino.tribe_id = self.tribe_id;
        dino.level = dino.level.saturating_add(bonus);
        for s in choices { dino.wild_points[s.index()] = dino.wild_points[s.index()].saturating_add(1); }
        dino.unconscious = false;
    }
    pub fn bonus_levels(&self) -> u32 { self.state.bonus_levels() }
    pub fn effectiveness(&self) -> f32 { self.state.effectiveness() }
}

// ----------------------------------------------------------------- breeding

pub fn inherit_wild_points(mother: &[u32; STAT_COUNT], father: &[u32; STAT_COUNT], rng: &mut DeterministicRng) -> [u32; STAT_COUNT] {
    let mut out = [0u32; STAT_COUNT];
    for i in 0..STAT_COUNT {
        let (hi, lo) = if mother[i] >= father[i] { (mother[i], father[i]) } else { (father[i], mother[i]) };
        let mut v = if rng.next_f32() < INHERIT_HIGHER_PARENT_CHANCE { hi } else { lo };
        if rng.next_f32() < MUTATION_CHANCE_PER_STAT { v += MUTATION_WILD_POINTS; }
        out[i] = v;
    }
    out
}
pub fn inherit_colors(mother: &[u8; 6], father: &[u8; 6], rng: &mut DeterministicRng) -> [u8; 6] {
    let mut out = [0u8; 6];
    for i in 0..6 {
        out[i] = if rng.next_f32() < 0.5 { mother[i] } else { father[i] };
        if rng.next_f32() < MUTATION_CHANCE_PER_STAT { out[i] = (rng.next_u32() % 256) as u8; }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatingConfig {
    pub female_mating_time_secs: f32,
    pub mate_interval_multiplier: f32,
    pub min_time_between_matings: f64,
    pub max_time_between_matings: f64,
}
impl Default for MatingConfig {
    fn default() -> Self { Self { female_mating_time_secs: 60.0, mate_interval_multiplier: 1.0, min_time_between_matings: 5.0 * 3600.0, max_time_between_matings: 8.0 * 3600.0 } }
}

pub fn can_mate(female: &DinoRecord, male: &DinoRecord, now: f64) -> Result<(), DinoClusterError> {
    if female.sex != Sex::Female { return Err(DinoClusterError::NotFemale); }
    if male.sex != Sex::Male { return Err(DinoClusterError::InvalidSexPair); }
    if female.species != male.species { return Err(DinoClusterError::SameSpeciesRequired); }
    if female.neutered || male.neutered { return Err(DinoClusterError::Neutered); }
    if female.is_baby || male.is_baby { return Err(DinoClusterError::StillBaby); }
    if female.has_rider || male.has_rider { return Err(DinoClusterError::MountedWithRider); }
    if !(female.enable_mating || female.enable_wandering) && !(male.enable_mating || male.enable_wandering) { return Err(DinoClusterError::MatingNotEnabled); }
    if now < female.next_allowed_mating_time { return Err(DinoClusterError::OnMatingCooldown); }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub enum MatingOutcome {
    InProgress { progress: f32 },
    EggReady(FertilizedEgg),
    GestationStarted { duration_secs: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FertilizedEgg {
    pub species: String,
    pub sex: Sex,
    pub incubation_progress: f32,
    pub health: f32,
    pub temp_min: f32,
    pub temp_max: f32,
    pub mother_wild_points: [u32; STAT_COUNT],
    pub father_wild_points: [u32; STAT_COUNT],
    pub mother_colors: [u8; 6],
    pub father_colors: [u8; 6],
    pub owner_player_id: u64,
    pub tribe_id: u64,
    pub spoiled: bool,
}
impl FertilizedEgg {
    pub const fn in_temp_range(&self, temp: f32) -> bool { temp >= self.temp_min && temp <= self.temp_max }
    /// Returns `true` when hatched this tick.
    pub fn tick_incubation(&mut self, dt: f32, temp: f32, incubation_secs: f32, hatch_speed_mult: f32, health_decay_per_sec: f32) -> bool {
        if self.spoiled || self.incubation_progress >= 1.0 { return false; }
        if self.in_temp_range(temp) {
            let rate = hatch_speed_mult.max(0.0001) / incubation_secs.max(1.0);
            self.incubation_progress = (self.incubation_progress + dt * rate).min(1.0);
            self.incubation_progress >= 1.0
        } else {
            self.health = (self.health - dt * health_decay_per_sec).max(0.0);
            if self.health <= 0.0 { self.spoiled = true; }
            false
        }
    }
    pub fn hatch(&self, baby_id: u64, rng: &mut DeterministicRng) -> DinoRecord {
        let mut mother = DinoRecord::new(0, self.species.clone(), Sex::Female);
        mother.wild_points = self.mother_wild_points; mother.colors = self.mother_colors;
        mother.owner_player_id = self.owner_player_id; mother.tribe_id = self.tribe_id;
        let mut father = DinoRecord::new(0, self.species.clone(), Sex::Male);
        father.wild_points = self.father_wild_points; father.colors = self.father_colors;
        DinoRecord::baby(baby_id, self.species.clone(), self.sex, &mother, &father, rng)
    }
}

/// Tick one mating step on the female (`UpdateMating`): progress advances by
/// `dt / (FemaleMatingTime / MateIntervalMultiplier)`; at `>= 1.0` completion
/// either lays an egg or starts gestation and sets the female cooldown.
#[allow(clippy::too_many_arguments)]
pub fn tick_mating(female: &mut DinoRecord, male: &DinoRecord, dt: f32, now: f64, cfg: &MatingConfig, is_oviparous: bool, gestation_secs: f32, rng: &mut DeterministicRng) -> Result<MatingOutcome, DinoClusterError> {
    can_mate(female, male, now)?;
    let eff_time = (cfg.female_mating_time_secs / cfg.mate_interval_multiplier.max(0.0001)).max(1.0);
    female.mating_progress = (female.mating_progress + dt / eff_time).min(1.0);
    if female.mating_progress < 1.0 { return Ok(MatingOutcome::InProgress { progress: female.mating_progress }); }
    female.mating_progress = 0.0;
    let span = (cfg.max_time_between_matings - cfg.min_time_between_matings).max(0.0);
    let added = cfg.min_time_between_matings + (rng.next_f32() as f64) * span;
    female.next_allowed_mating_time = now + added;
    if is_oviparous {
        Ok(MatingOutcome::EggReady(FertilizedEgg {
            species: female.species.clone(), sex: if rng.next_f32() < 0.5 { Sex::Female } else { Sex::Male },
            incubation_progress: 0.0, health: 1.0, temp_min: 20.0, temp_max: 30.0,
            mother_wild_points: female.wild_points, father_wild_points: male.wild_points,
            mother_colors: female.colors, father_colors: male.colors,
            owner_player_id: female.owner_player_id, tribe_id: female.tribe_id, spoiled: false,
        }))
    } else {
        Ok(MatingOutcome::GestationStarted { duration_secs: gestation_secs })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gestation { pub progress: f32, pub duration_secs: f32, pub health: f32 }
impl Gestation {
    pub const fn new(duration_secs: f32) -> Self { Self { progress: 0.0, duration_secs, health: 1.0 } }
    pub fn tick(&mut self, dt: f32, gestation_speed_mult: f32) -> bool {
        let rate = gestation_speed_mult.max(0.0001) / self.duration_secs.max(1.0);
        self.progress = (self.progress + dt * rate).min(1.0);
        self.progress >= 1.0
    }
}

/// Advance `BabyAge` linearly (`ServerUpdateBabyAge`); returns `true` on adulthood.
pub fn tick_baby_age(dino: &mut DinoRecord, dt: f32, total_mature_secs: f32, mature_speed_mult: f32) -> bool {
    if !dino.is_baby { return false; }
    let rate = mature_speed_mult.max(0.0001) / total_mature_secs.max(1.0);
    dino.baby_age = (dino.baby_age + dt * rate).min(1.0);
    if dino.baby_age >= ADULT_AGE { dino.is_baby = false; return true; }
    false
}

// ---------------------------------------------------------------- imprinting

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImprintCare { Cuddle, Walk, Kibble }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImprintParams {
    pub total_maturation_time: f32,
    pub max_cuddle_interval: f32,
    pub baby_imprint_amount_multiplier: f32,
    pub baby_mature_speed_multiplier: f32,
    pub baby_cuddle_interval_multiplier: f32,
    pub buff_speed_multiplier: f32,
    pub baby_imprinting_stat_scale_multiplier: f32,
}
impl Default for ImprintParams {
    fn default() -> Self { Self { total_maturation_time: 100_000.0, max_cuddle_interval: 28_800.0, baby_imprint_amount_multiplier: 1.0, baby_mature_speed_multiplier: 1.0, baby_cuddle_interval_multiplier: 1.0, buff_speed_multiplier: 1.0, baby_imprinting_stat_scale_multiplier: 1.0 } }
}
impl ImprintParams {
    /// Mirrors `IncrementImprintingQuality`: number of care intervals is
    /// `(total_mature / mature_mult) / (max_cuddle * cuddle_mult)`; the stock
    /// code adds `amount * buff_speed / round(2*intervals - 0.5)` (min 1).
    pub fn increment_per_care(&self) -> f32 {
        let mature_mult = self.baby_mature_speed_multiplier.max(0.0001);
        let cuddle_mult = self.baby_cuddle_interval_multiplier.max(0.0001);
        let amount = self.baby_imprint_amount_multiplier.max(0.0001);
        let intervals = (self.total_maturation_time / mature_mult) / (self.max_cuddle_interval * cuddle_mult);
        let denom = (2.0 * intervals - 0.5).round().max(1.0);
        amount * self.buff_speed_multiplier.max(0.0001) / denom
    }
    pub fn cuddle_interval_secs(&self) -> f32 { self.max_cuddle_interval * self.baby_cuddle_interval_multiplier.max(0.0001) }
}

pub fn apply_imprint_care(dino: &mut DinoRecord, player_id: u64, _care: ImprintCare, now: f64, params: &ImprintParams) -> Result<f32, DinoClusterError> {
    if !dino.is_baby { return Err(DinoClusterError::NotBaby); }
    if dino.imprint_player_id != 0 && dino.imprint_player_id != player_id { return Err(DinoClusterError::NotImprintPlayer); }
    if now < dino.next_cuddle_time { return Err(DinoClusterError::ImprintTooSoon); }
    dino.imprint_player_id = player_id;
    dino.imprint_quality = (dino.imprint_quality + params.increment_per_care()).clamp(0.0, 1.0);
    dino.next_cuddle_time = now + params.cuddle_interval_secs() as f64;
    Ok(dino.imprint_quality)
}

// ----------------------------------------------------------------- cryopods

#[derive(Clone, Debug, PartialEq)]
pub struct CryoDinoSnapshot {
    pub dino: DinoRecord,
    pub captured_at: f64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Cryopod {
    pub id: u64,
    pub snapshot: Option<CryoDinoSnapshot>,
    pub charge_remaining_secs: f64,
    pub dropped_saddle: Option<String>,
    pub owner_player_id: u64,
}
impl Cryopod {
    pub const fn new(id: u64, owner: u64) -> Self { Self { id, snapshot: None, charge_remaining_secs: CRYOPOD_MAX_CHARGE_SECS, dropped_saddle: None, owner_player_id: owner } }
    pub const fn is_expired(&self) -> bool { self.snapshot.is_some() && self.charge_remaining_secs <= 0.0 }
    pub fn tick_charge(&mut self, dt: f64, in_cryofridge: bool) {
        if in_cryofridge { self.charge_remaining_secs = CRYOPOD_MAX_CHARGE_SECS; }
        else { self.charge_remaining_secs = (self.charge_remaining_secs - dt).max(0.0); }
    }
}

pub fn capture_dino(dino: &mut DinoRecord, pod: &mut Cryopod, now: f64) -> Result<String, DinoClusterError> {
    if !dino.tamed { return Err(DinoClusterError::NotTamed); }
    if dino.has_rider { return Err(DinoClusterError::MountedWithRider); }
    let saddle = dino.saddle_item.take();
    let mut snap_dino = dino.clone();
    snap_dino.saddle_item = None; snap_dino.has_rider = false; snap_dino.following = false;
    pod.snapshot = Some(CryoDinoSnapshot { dino: snap_dino, captured_at: now });
    pod.dropped_saddle = saddle.clone();
    pod.owner_player_id = dino.owner_player_id;
    // Captured dino leaves the world.
    dino.tamed = false; dino.has_rider = false;
    Ok(saddle.unwrap_or_default())
}

#[derive(Clone, Debug, PartialEq)]
pub struct CryoRelease {
    pub dino: DinoRecord,
    pub spawned_unconscious: bool,
    pub player_cryo_sickness_until: f64,
}

/// Release `pod` at the exact thrown impact point (`release_location` /
/// `release_rotation`, Stage 88.48). The released dino's `DinoRecord`
/// transform is overwritten with these values (never `[0; 3]` fallback —
/// callers with no wire coords must compute a grounded point first, e.g.
/// the 250 cm player-forward fallback in `live_world_sync`). A non-finite
/// component is rejected before the pod is consumed. If the player already
/// has cryo sickness active (`now < sickness_until`), the dino spawns
/// unconscious with 10x incoming damage vulnerability; otherwise the
/// player gains 300 s of cryo sickness.
pub fn release_cryopod(pod: &mut Cryopod, player_sickness_until: f64, now: f64) -> Result<CryoRelease, DinoClusterError> {
    release_cryopod_at(pod, player_sickness_until, now, pod.snapshot.as_ref().map(|s| s.dino.location).unwrap_or([0.0; 3]), pod.snapshot.as_ref().map(|s| s.dino.rotation).unwrap_or([0.0; 3]))
}

pub fn release_cryopod_at(pod: &mut Cryopod, player_sickness_until: f64, now: f64, release_location: [f32; 3], release_rotation: [f32; 3]) -> Result<CryoRelease, DinoClusterError> {
    if !release_location.iter().all(|v| v.is_finite()) || !release_rotation.iter().all(|v| v.is_finite()) {
        return Err(DinoClusterError::NonFiniteTransform);
    }
    if pod.is_expired() { return Err(DinoClusterError::PodExpired); }
    let snap = pod.snapshot.take().ok_or(DinoClusterError::PodExpired)?;
    let mut dino = snap.dino;
    dino.location = release_location;
    dino.rotation = release_rotation;
    let sick_already = now < player_sickness_until;
    if sick_already { dino.unconscious = true; dino.cryo_unconscious_vulnerable = true; }
    let until = if sick_already { player_sickness_until } else { now + CRYO_SICKNESS_SECS };
    Ok(CryoRelease { dino, spawned_unconscious: sick_already, player_cryo_sickness_until: until })
}

// ------------------------------------------------------------- boss tributes

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TributeRequirement {
    pub artifacts: Vec<String>,
    pub apex_drops: Vec<(String, u32)>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TributeInventory { pub artifacts: Vec<String>, pub apex_drops: HashMap<String, u32> }

pub fn validate_tribute(req: &TributeRequirement, inv: &TributeInventory) -> Result<(), DinoClusterError> {
    for a in &req.artifacts { if !inv.artifacts.iter().any(|x| x == a) { return Err(DinoClusterError::TributeMissing(a.clone())); } }
    for (item, count) in &req.apex_drops {
        if inv.apex_drops.get(item).copied().unwrap_or(0) < *count { return Err(DinoClusterError::TributeMissing(item.clone())); }
    }
    Ok(())
}
pub fn consume_tribute(req: &TributeRequirement, inv: &mut TributeInventory) -> Result<(), DinoClusterError> {
    validate_tribute(req, inv)?;
    for a in &req.artifacts { if let Some(pos) = inv.artifacts.iter().position(|x| x == a) { inv.artifacts.remove(pos); } }
    for (item, count) in &req.apex_drops { if let Some(v) = inv.apex_drops.get_mut(item) { *v -= *count; } }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BossEntryCandidate { pub player_ids: Vec<u64>, pub dinos: Vec<(u64, f32)> }

pub fn validate_boss_entry(c: &BossEntryCandidate) -> Result<(), DinoClusterError> {
    if c.player_ids.len() > BOSS_MAX_PLAYERS { return Err(DinoClusterError::BossPlayerLimit); }
    if c.dinos.len() > BOSS_MAX_DINOS { return Err(DinoClusterError::BossDinoLimit); }
    for (id, drag) in &c.dinos { if *drag > BOSS_MAX_DRAG_WEIGHT_PER_DINO { return Err(DinoClusterError::DragWeightExceeded(*id)); } }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BossArena {
    pub started_at: Option<f64>,
    pub teleport_at: Option<f64>,
    pub deadline: Option<f64>,
    pub victorious: bool,
}
impl BossArena {
    pub fn start_teleport_countdown(&mut self, now: f64) { self.teleport_at = Some(now + BOSS_TELEPORT_COUNTDOWN_SECS); }
    /// Returns `true` on the tick the countdown completes (party teleports in
    /// and the 25 min arena timer starts).
    pub fn tick(&mut self, now: f64) -> bool {
        if let Some(t) = self.teleport_at
            && now >= t && self.started_at.is_none() {
                self.started_at = Some(now); self.deadline = Some(now + BOSS_ARENA_TIMER_SECS); self.teleport_at = None;
                return true;
            }
        false
    }
    pub fn complete_victory(&mut self) { self.victorious = true; }
    pub fn is_timed_out(&self, now: f64) -> bool { matches!(self.deadline, Some(d) if now > d && !self.victorious) }
    pub fn time_remaining(&self, now: f64) -> f64 { self.deadline.map(|d| (d - now).max(0.0)).unwrap_or(BOSS_ARENA_TIMER_SECS) }
}

pub fn boss_victory_rewards(difficulty_tier: u32) -> (u32, Vec<String>) {
    let element = 20 + difficulty_tier * 10;
    let tekgrams = match difficulty_tier {
        0 => vec!["TekGram_TekArmor".to_string()],
        1 => vec!["TekGram_TekArmor".to_string(), "TekGram_TekWeapons".to_string()],
        _ => vec!["TekGram_TekArmor".to_string(), "TekGram_TekWeapons".to_string(), "TekGram_TekDinos".to_string()],
    };
    (element, tekgrams)
}

// ------------------------------------------------------------------- cluster

#[derive(Clone, Debug, PartialEq)]
pub struct SurvivorUpload { pub player_id: u64, pub profile_bytes: Vec<u8>, pub uploaded_at: f64 }
#[derive(Clone, Debug, PartialEq)]
pub struct DinoUpload { pub snapshot: CryoDinoSnapshot, pub uploaded_at: f64 }
#[derive(Clone, Debug, PartialEq)]
pub struct ItemUpload { pub item_class: String, pub quantity: u32, pub is_element_or_tek: bool, pub uploaded_at: f64 }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClusterStore {
    pub survivors: HashMap<u64, SurvivorUpload>,
    pub dinos: HashMap<String, DinoUpload>,
    pub items: HashMap<u64, Vec<ItemUpload>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClusterConfig {
    pub no_tribute_downloads: bool,
    pub allow_element_transfer: bool,
    pub allowed_download_species: HashSet<String>,
    pub upload_expiry_secs: f64,
}
impl Default for ClusterConfig {
    fn default() -> Self { Self { no_tribute_downloads: false, allow_element_transfer: true, allowed_download_species: HashSet::new(), upload_expiry_secs: CLUSTER_UPLOAD_EXPIRY_SECS } }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClusterTransferService {
    pub store: ClusterStore,
    pub config: ClusterConfig,
}

fn expired(uploaded_at: f64, now: f64, expiry: f64) -> bool { now - uploaded_at > expiry }

impl ClusterTransferService {
    pub fn new(config: ClusterConfig) -> Self { Self { store: ClusterStore { survivors: HashMap::new(), dinos: HashMap::new(), items: HashMap::new() }, config } }

    pub fn upload_survivor(&mut self, player_id: u64, profile_bytes: Vec<u8>, now: f64) {
        self.store.survivors.insert(player_id, SurvivorUpload { player_id, profile_bytes, uploaded_at: now });
    }
    pub fn download_survivor(&mut self, player_id: u64, now: f64) -> Result<SurvivorUpload, DinoClusterError> {
        if self.config.no_tribute_downloads { return Err(DinoClusterError::NoTributeDownloads); }
        let up = self.store.survivors.get(&player_id).cloned().ok_or(DinoClusterError::UploadExpired)?;
        if expired(up.uploaded_at, now, self.config.upload_expiry_secs) { self.store.survivors.remove(&player_id); return Err(DinoClusterError::UploadExpired); }
        Ok(self.store.survivors.remove(&player_id).unwrap())
    }

    pub fn upload_dino(&mut self, key: &str, dino: DinoRecord, now: f64) -> Result<(), DinoClusterError> {
        if dino.prevent_upload { return Err(DinoClusterError::PreventsUpload); }
        self.store.dinos.insert(key.to_string(), DinoUpload { snapshot: CryoDinoSnapshot { dino, captured_at: now }, uploaded_at: now });
        Ok(())
    }
    pub fn can_download_species(&self, species: &str) -> bool { self.config.allowed_download_species.is_empty() || self.config.allowed_download_species.contains(species) }
    pub fn download_dino(&mut self, key: &str, now: f64) -> Result<DinoRecord, DinoClusterError> {
        if self.config.no_tribute_downloads { return Err(DinoClusterError::NoTributeDownloads); }
        let up = self.store.dinos.get(key).cloned().ok_or(DinoClusterError::UploadExpired)?;
        if expired(up.uploaded_at, now, self.config.upload_expiry_secs) { self.store.dinos.remove(key); return Err(DinoClusterError::UploadExpired); }
        if !self.can_download_species(&up.snapshot.dino.species) { return Err(DinoClusterError::SpeciesNotAllowed(up.snapshot.dino.species.clone())); }
        Ok(self.store.dinos.remove(key).unwrap().snapshot.dino)
    }

    pub fn upload_item(&mut self, player_id: u64, item: ItemUpload) -> Result<(), DinoClusterError> {
        if item.is_element_or_tek && !self.config.allow_element_transfer { return Err(DinoClusterError::ElementTransferBlocked); }
        let slot = self.store.items.entry(player_id).or_default();
        if slot.len() >= CLUSTER_MAX_ITEM_SLOTS_PER_PLAYER { return Err(DinoClusterError::ItemSlotsFull); }
        slot.push(item); Ok(())
    }
    pub fn download_items(&mut self, player_id: u64, now: f64) -> Result<Vec<ItemUpload>, DinoClusterError> {
        if self.config.no_tribute_downloads { return Err(DinoClusterError::NoTributeDownloads); }
        let all = self.store.items.remove(&player_id).unwrap_or_default();
        let mut live = Vec::new();
        for it in all { if !expired(it.uploaded_at, now, self.config.upload_expiry_secs) { live.push(it); } }
        Ok(live)
    }
}

/// Convenience: capture directly into a cluster upload (obelisk terminal).
pub fn upload_dino_via_cryopod(svc: &mut ClusterTransferService, key: &str, dino: &mut DinoRecord, now: f64) -> Result<String, DinoClusterError> {
    if dino.prevent_upload { return Err(DinoClusterError::PreventsUpload); }
    let mut pod = Cryopod::new(0, dino.owner_player_id);
    let saddle = capture_dino(dino, &mut pod, now)?;
    let snap = pod.snapshot.take().ok_or(DinoClusterError::PodExpired)?;
    svc.upload_dino(key, snap.dino, now).map(|_| saddle)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dino(id: u64, sex: Sex) -> DinoRecord { let mut d = DinoRecord::new(id, "Rex", sex); d.tamed = true; d.owner_player_id = 7; d.wild_points = [10; STAT_COUNT]; d }
    #[test]
    fn imprint_increment_reaches_full() {
        let p = ImprintParams { total_maturation_time: 28_800.0, ..Default::default() };
        assert!((p.increment_per_care() - 1.0 / 2.0).abs() < 1e-6, "{}", p.increment_per_care());
    }
    #[test]
    fn mate_cooldown_blocks() {
        let mut f = dino(1, Sex::Female); let mut m = dino(2, Sex::Male);
        f.enable_mating = true; m.enable_mating = true; f.next_allowed_mating_time = 1000.0;
        assert_eq!(can_mate(&f, &m, 999.0), Err(DinoClusterError::OnMatingCooldown));
        assert!(can_mate(&f, &m, 1000.0).is_ok());
    }
}
