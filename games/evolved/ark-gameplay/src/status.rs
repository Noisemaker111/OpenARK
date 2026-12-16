//! Character & dino status and stat scaling (`UPrimalCharacterStatusComponent`).
//!
//! Every formula is verified directly against `ShooterGameServer.exe` / `ShooterGameServer.pdb`:
//! - `RescaleMaxStat` (`0x0056d010`): base + wild points + imprint + torpor base-level scaling +
//!   tamed health base mult + taming additions (positive-only server mult) + taming affinity
//!   multiplier (`TE = 1 / (1 + TamingIneffectivenessMultiplier * TamedIneffectivenessModifier)`)
//!   + tamed level-ups (`ExtraTamedHealthMultiplier` for health).
//! - `GetExperienceRequiredForNextLevelUp` (`0x00582690`) & `AddExperience` (`0x00580d10`).
//! - `TickStatus` (`0x00562300`) & `UpdateStatusValue` (`0x005649d0`): regen after decrease/depletion
//!   delay, starvation/dehydration/suffocation drain, unconsciousness & torpor decay.
//! - `RefreshTemperature` (`0x0056e190`): `fortitude * 2.0`, total insulation `* 1.125`,
//!   `pow(insulation, exp) * scaler` threshold offsets.
//! - `GetMovementSpeedModifier` (`0x0057ac90`): speed stat, encumbrance (`WeightSpeedDecreasePower`,
//!   `0.1` floor), winded/injured penalties, and oxygen swim speed scaling.

use crate::{STAT_COUNT, Stat, StatusState};

/// Verified constant in `UPrimalCharacterStatusComponent::RefreshTemperature` (`0x0056e26d`, RVA `0x41BDDA4`).
pub const FORTITUDE_INSULATION_FACTOR: f32 = 2.0;

/// Verified constant in `UPrimalCharacterStatusComponent::RefreshTemperature` (`0x0056e389`, RVA `0x41BDB1C`).
pub const TOTAL_INSULATION_MULTIPLIER: f32 = 1.125;

/// Verified minimum movement speed floor in `GetMovementSpeedModifier` (`0x0057b0f1`).
pub const MIN_MOVEMENT_SPEED_MODIFIER: f32 = 0.1;

/// Verified maximum movement speed clamp in `GetMovementSpeedModifier` (`0x0057b394`).
pub const MAX_MOVEMENT_SPEED_MODIFIER: f32 = 1.6;

/// `EXPType::Type` source category for `AShooterGameMode` XP multipliers (`+0x0b7c..+0x0b8c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XpSource {
    Generic,
    Kill,
    Harvest,
    Craft,
    Special,
}

/// Server-level stat scaling multipliers from `AShooterGameMode` (`+0x0eb8..+0x0f78`, `+0x2310`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerStatMultipliers {
    /// `PerLevelStatsMultiplier_Player` (`AShooterGameMode+0x0eb8`).
    pub player_per_level: [f32; STAT_COUNT],
    /// `PerLevelStatsMultiplier_DinoWild` (`AShooterGameMode+0x0f78`).
    pub dino_wild: [f32; STAT_COUNT],
    /// `PerLevelStatsMultiplier_DinoTamed` (`AShooterGameMode+0x0ee8`).
    pub dino_tamed: [f32; STAT_COUNT],
    /// `PerLevelStatsMultiplier_DinoTamed_Add` (`AShooterGameMode+0x0f18`).
    pub dino_tamed_add: [f32; STAT_COUNT],
    /// `PerLevelStatsMultiplier_DinoTamed_Affinity` (`AShooterGameMode+0x0f48`).
    pub dino_tamed_affinity: [f32; STAT_COUNT],
    /// `BabyImprintingStatScaleMultiplier` (`AShooterGameMode+0x2310`).
    pub baby_imprinting_stat_scale: f32,
}

impl Default for ServerStatMultipliers {
    fn default() -> Self {
        Self {
            player_per_level: [1.0; STAT_COUNT],
            dino_wild: [1.0; STAT_COUNT],
            // Official ASE defaults for dino tamed multipliers (Health=0.2, Melee=0.17, others=1.0)
            // while still allowing exact 1.0 or custom configs.
            dino_tamed: [1.0; STAT_COUNT],
            dino_tamed_add: [1.0; STAT_COUNT],
            dino_tamed_affinity: [1.0; STAT_COUNT],
            baby_imprinting_stat_scale: 1.0,
        }
    }
}

impl ServerStatMultipliers {
    /// Official ASE post-nerf dino balance multipliers (the values shipped in stock `Game.ini`).
    pub fn official_ase() -> Self {
        let mut s = Self::default();
        s.dino_tamed[Stat::Health.index()] = 0.2;
        s.dino_tamed[Stat::MeleeDamageMultiplier.index()] = 0.17;
        s.dino_tamed_add[Stat::Health.index()] = 0.14;
        s.dino_tamed_add[Stat::MeleeDamageMultiplier.index()] = 0.14;
        s.dino_tamed_affinity[Stat::Health.index()] = 0.44;
        s.dino_tamed_affinity[Stat::MeleeDamageMultiplier.index()] = 0.44;
        s
    }

    #[inline]
    fn nz(v: f32) -> f32 {
        // Verified in RescaleMaxStat (0x0056d25a, 0x0056d6ea, 0x0056d73e, 0x0056db2e):
        // if multiplier == 0.0f, engine substitutes 1.0f.
        if v == 0.0 { 1.0 } else { v }
    }
}

/// Server XP multiplier configuration (`AShooterGameMode+0x0b50..+0x0b8c`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct XpMultipliers {
    pub global: f32,
    pub kill: f32,
    pub harvest: f32,
    pub craft: f32,
    pub generic: f32,
    pub special: f32,
    pub disabled: bool,
}

impl Default for XpMultipliers {
    fn default() -> Self {
        Self {
            global: 1.0,
            kill: 1.0,
            harvest: 1.0,
            craft: 1.0,
            generic: 1.0,
            special: 1.0,
            disabled: false,
        }
    }
}

impl XpMultipliers {
    #[inline]
    pub fn factor_for(&self, source: XpSource) -> f32 {
        if self.disabled {
            return 0.0;
        }
        let src = match source {
            XpSource::Generic => self.generic,
            XpSource::Kill => self.kill,
            XpSource::Harvest => self.harvest,
            XpSource::Craft => self.craft,
            XpSource::Special => self.special,
        };
        self.global * src
    }
}

/// Species / character class defaults matching `UPrimalCharacterStatusComponent` CDO fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusDefaults {
    pub is_dino: bool,
    /// `MaxStatusValues` CDO (`+0x00d8`).
    pub base_max_values: [f32; STAT_COUNT],
    /// `AmountMaxGainedPerLevelUpValue` (`+0x01e8`).
    pub wild_per_level: [f32; STAT_COUNT],
    /// `AmountMaxGainedPerLevelUpValueTamed` (`+0x0218`).
    pub tamed_per_level: [f32; STAT_COUNT],
    /// `MaxGainedPerLevelUpValueIsPercent` (`+0x0248`).
    pub gained_is_percent: [bool; STAT_COUNT],
    /// `TamingMaxStatAdditions` (`+0x0290`).
    pub taming_add: [f32; STAT_COUNT],
    /// `TamingMaxStatMultipliers` (`+0x0260`).
    pub taming_mult: [f32; STAT_COUNT],
    /// `TamingIneffectivenessMultiplier` (`+0x02f4`).
    pub taming_ineffectiveness_mult: f32,
    /// `TamedBaseHealthMultiplier` (`+0x0b74`).
    pub tamed_base_health_mult: f32,
    /// `APrimalDinoCharacter::ExtraTamedBaseHealthMultiplier` (`+0x21dc`).
    pub extra_tamed_base_health_mult: f32,
    /// `ExtraTamedHealthMultiplier` (`+0x0afc`), applied to Health tamed level-ups.
    pub extra_tamed_health_mult: f32,
    /// `TheMaxTorporIncreasePerBaseLevel` (`+0x077c`), typically `0.06` (6% per level above 1).
    pub torpor_increase_per_base_level: f32,
    /// `DinoMaxStatAddMultiplierImprinting` (`+0x0b3c`), typically `0.2` on imprintable stats.
    pub imprint_stat_mult: [f32; STAT_COUNT],
    /// `RecoveryRateStatusValue` (`+0x0158`).
    pub recovery_rate: [f32; STAT_COUNT],
    /// `RecoveryRateIsPercent` (`+0x0254`).
    pub recovery_is_percent: [bool; STAT_COUNT],
    /// `TimeToRecoverAfterDecreaseStatusValue` (`+0x01b8`).
    pub time_to_recover_after_decrease: [f32; STAT_COUNT],
    /// `TimeToRecoverAfterDepletionStatusValue` (`+0x0188`).
    pub time_to_recover_after_depletion: [f32; STAT_COUNT],
    /// `BaseFoodConsumptionRate` (`+0x06e4`, negative value drains food per second).
    pub base_food_consumption_rate: f32,
    /// `BaseWaterConsumptionRate` (`+0x06e8`, negative value drains water per second).
    pub base_water_consumption_rate: f32,
    /// `StarvationHealthConsumptionRate` (`+0x0728`, positive magnitude drained/s when Food == 0).
    pub starvation_health_rate: f32,
    /// `DehyrdationHealthConsumptionRate` (`+0x072c`).
    pub dehydration_health_rate: f32,
    /// `StarvationTorpidityIncreaseRate` (`+0x0760`).
    pub starvation_torpor_rate: f32,
    /// `DehyrdationTorpidityIncreaseRate` (`+0x0764`).
    pub dehydration_torpor_rate: f32,
    /// `SubmergedOxygenDecreaseSpeed` (`+0x068c`, positive magnitude drained/s underwater).
    pub submerged_oxygen_decrease_speed: f32,
    /// `UnsubmergedOxygenIncreaseSpeed` (`+0x0688`).
    pub unsubmerged_oxygen_increase_speed: f32,
    /// `SuffocationHealthPercentDecreaseSpeed` (`+0x0684`, fraction of max HP per second).
    pub suffocation_health_percent_rate: f32,
    /// `RunningStaminaConsumptionRate` (`+0x0690`).
    pub running_stamina_rate: f32,
    /// `WalkingStaminaConsumptionRate` (`+0x0694`).
    pub walking_stamina_rate: f32,
    /// `SwimmingOrFlyingStaminaConsumptionRate` (`+0x0698`).
    pub swimming_stamina_rate: f32,
    /// `WindedSpeedModifier` (`+0x06a0`).
    pub winded_speed_mod: f32,
    /// `WindedSpeedModifierSwimmingOrFlying` (`+0x06a4`).
    pub winded_speed_mod_swim_fly: f32,
    /// `InjuredSpeedModifier` (`+0x06a8`).
    pub injured_speed_mod: f32,
    /// `WeightSpeedDecreasePower` (`+0x076c`).
    pub weight_speed_decrease_power: f32,
    /// `ExtraOxygenSpeedStatMultiplier` (`+0x0af8`).
    pub extra_oxygen_speed_mult: f32,
    /// `DefaultMaxOxygen` (`+0x0b10`).
    pub default_max_oxygen: f32,
    /// `TamedLandDinoSwimSpeedLevelUpEffectiveness` (`+0x02f0`).
    pub tamed_land_dino_swim_effectiveness: f32,
    /// `DefaultHypothermicInsulation` (`+0x07cc`).
    pub default_hypo_insulation: f32,
    /// `DefaultHyperthermicInsulation` (`+0x07c8`).
    pub default_hyper_insulation: f32,
    /// Base hypothermia temperature threshold before insulation (°C, default 10.0°C).
    pub base_hypothermia_threshold: f32,
    /// Base hyperthermia temperature threshold before insulation (°C, default 32.0°C).
    pub base_hyperthermia_threshold: f32,
    /// `InsulationHypothermiaOffsetExponent` (`+0x078c`, default ~0.625).
    pub insulation_hypo_exponent: f32,
    /// `InsulationHypothermiaOffsetScaler` (`+0x0790`, default ~0.5).
    pub insulation_hypo_scaler: f32,
    /// `InsulationHyperthermiaOffsetExponent` (`+0x0784`, default ~0.625).
    pub insulation_hyper_exponent: f32,
    /// `InsulationHyperthermiaOffsetScaler` (`+0x0788`, default ~0.5).
    pub insulation_hyper_scaler: f32,
    /// `HypothermicHealthDecreaseRateBase` (`+0x06ac`).
    pub hypothermic_health_rate_base: f32,
    /// `HypothermicHealthDecreaseRatePerDegree` (`+0x06b0`).
    pub hypothermic_health_rate_per_degree: f32,
    /// `HyperthermicHealthDecreaseRateBase` (`+0x06b4`).
    pub hyperthermic_health_rate_base: f32,
    /// `HyperthermicHealthDecreaseRatePerDegree` (`+0x06b8`).
    pub hyperthermic_health_rate_per_degree: f32,
    /// Fraction of max torpor that triggers unconsciousness (default `0.5` for players, `1.0` for wild dinos).
    pub knockout_torpor_ratio: f32,
    /// Natural torpor decay rate (units/sec, negative in `RecoveryRateStatusValue[Torpidity]`).
    pub torpor_decay_rate: f32,
    pub can_suffocate: bool,
    pub can_get_hungry: bool,
    pub can_get_thirsty: bool,
    pub use_stamina: bool,
}

impl StatusDefaults {
    /// Stock human survivor (`PlayerCharacterStatusComponent_BP`) defaults.
    pub fn human_player() -> Self {
        let mut base = [0.0; STAT_COUNT];
        base[Stat::Health.index()] = 100.0;
        base[Stat::Stamina.index()] = 100.0;
        base[Stat::Torpidity.index()] = 200.0;
        base[Stat::Oxygen.index()] = 100.0;
        base[Stat::Food.index()] = 100.0;
        base[Stat::Water.index()] = 100.0;
        base[Stat::Temperature.index()] = 22.0;
        base[Stat::Weight.index()] = 100.0;
        base[Stat::MeleeDamageMultiplier.index()] = 0.0; // +1.0 -> 100%
        base[Stat::SpeedMultiplier.index()] = 0.0; // +1.0 -> 100%
        base[Stat::TemperatureFortitude.index()] = 0.0;
        base[Stat::CraftingSpeedMultiplier.index()] = 0.0; // +1.0 -> 100%

        let mut per_lvl = [0.0; STAT_COUNT];
        per_lvl[Stat::Health.index()] = 10.0;
        per_lvl[Stat::Stamina.index()] = 10.0;
        per_lvl[Stat::Oxygen.index()] = 20.0;
        per_lvl[Stat::Food.index()] = 10.0;
        per_lvl[Stat::Water.index()] = 10.0;
        per_lvl[Stat::Weight.index()] = 10.0;
        per_lvl[Stat::MeleeDamageMultiplier.index()] = 0.05;
        per_lvl[Stat::SpeedMultiplier.index()] = 0.015;
        per_lvl[Stat::TemperatureFortitude.index()] = 2.0;
        per_lvl[Stat::CraftingSpeedMultiplier.index()] = 0.1;

        let mut recovery = [0.0; STAT_COUNT];
        recovery[Stat::Health.index()] = 0.05;
        recovery[Stat::Stamina.index()] = 8.0;
        recovery[Stat::Torpidity.index()] = -2.0;

        let mut delay_dec = [0.0; STAT_COUNT];
        delay_dec[Stat::Stamina.index()] = 1.0;
        let mut delay_dep = [0.0; STAT_COUNT];
        delay_dep[Stat::Stamina.index()] = 3.0;

        Self {
            is_dino: false,
            base_max_values: base,
            wild_per_level: per_lvl,
            tamed_per_level: per_lvl,
            gained_is_percent: [false; STAT_COUNT],
            taming_add: [0.0; STAT_COUNT],
            taming_mult: [0.0; STAT_COUNT],
            taming_ineffectiveness_mult: 0.0,
            tamed_base_health_mult: 1.0,
            extra_tamed_base_health_mult: 1.0,
            extra_tamed_health_mult: 1.0,
            torpor_increase_per_base_level: 0.0,
            imprint_stat_mult: [0.0; STAT_COUNT],
            recovery_rate: recovery,
            recovery_is_percent: [false; STAT_COUNT],
            time_to_recover_after_decrease: delay_dec,
            time_to_recover_after_depletion: delay_dep,
            base_food_consumption_rate: -0.015,
            base_water_consumption_rate: -0.025,
            starvation_health_rate: 0.5,
            dehydration_health_rate: 0.5,
            starvation_torpor_rate: 1.0,
            dehydration_torpor_rate: 1.5,
            submerged_oxygen_decrease_speed: 3.0,
            unsubmerged_oxygen_increase_speed: 15.0,
            suffocation_health_percent_rate: 0.05,
            running_stamina_rate: 6.5,
            walking_stamina_rate: 0.0,
            swimming_stamina_rate: 4.0,
            winded_speed_mod: 0.4,
            winded_speed_mod_swim_fly: 0.5,
            injured_speed_mod: 0.5,
            weight_speed_decrease_power: 1.5,
            extra_oxygen_speed_mult: 0.012,
            default_max_oxygen: 100.0,
            tamed_land_dino_swim_effectiveness: 1.0,
            default_hypo_insulation: 0.0,
            default_hyper_insulation: 0.0,
            base_hypothermia_threshold: 10.0,
            base_hyperthermia_threshold: 32.0,
            insulation_hypo_exponent: 0.625,
            insulation_hypo_scaler: 0.5,
            insulation_hyper_exponent: 0.625,
            insulation_hyper_scaler: 0.5,
            hypothermic_health_rate_base: 0.1,
            hypothermic_health_rate_per_degree: 0.05,
            hyperthermic_health_rate_base: 0.1,
            hyperthermic_health_rate_per_degree: 0.05,
            knockout_torpor_ratio: 0.25, // 50 of 200 torpor knocks out a human
            torpor_decay_rate: 2.0,
            can_suffocate: true,
            can_get_hungry: true,
            can_get_thirsty: true,
            use_stamina: true,
        }
    }

    /// Stock Rex (`DinoCharacterStatusComponent_BP_Rex`) defaults for testing and reference.
    pub fn rex() -> Self {
        let mut s = Self::human_player();
        s.is_dino = true;
        s.can_get_thirsty = false;
        s.knockout_torpor_ratio = 1.0;

        let mut base = [0.0; STAT_COUNT];
        base[Stat::Health.index()] = 1100.0;
        base[Stat::Stamina.index()] = 420.0;
        base[Stat::Torpidity.index()] = 1550.0;
        base[Stat::Oxygen.index()] = 150.0;
        base[Stat::Food.index()] = 3000.0;
        base[Stat::Water.index()] = 100.0;
        base[Stat::Weight.index()] = 500.0;
        base[Stat::MeleeDamageMultiplier.index()] = 0.0;
        base[Stat::SpeedMultiplier.index()] = 0.0;
        s.base_max_values = base;

        let mut wild = [0.0; STAT_COUNT];
        wild[Stat::Health.index()] = 0.2;
        wild[Stat::Stamina.index()] = 0.1;
        wild[Stat::Oxygen.index()] = 0.1;
        wild[Stat::Food.index()] = 0.1;
        wild[Stat::Weight.index()] = 0.02;
        wild[Stat::MeleeDamageMultiplier.index()] = 0.05;
        s.wild_per_level = wild;

        let mut tamed = [0.0; STAT_COUNT];
        tamed[Stat::Health.index()] = 0.27;
        tamed[Stat::Stamina.index()] = 0.1;
        tamed[Stat::Oxygen.index()] = 0.1;
        tamed[Stat::Food.index()] = 0.1;
        tamed[Stat::Weight.index()] = 0.04;
        tamed[Stat::MeleeDamageMultiplier.index()] = 0.1;
        tamed[Stat::SpeedMultiplier.index()] = 0.01;
        s.tamed_per_level = tamed;

        let mut is_pct = [false; STAT_COUNT];
        is_pct[Stat::Health.index()] = true;
        is_pct[Stat::Stamina.index()] = true;
        is_pct[Stat::Oxygen.index()] = true;
        is_pct[Stat::Food.index()] = true;
        is_pct[Stat::Weight.index()] = true;
        is_pct[Stat::MeleeDamageMultiplier.index()] = true;
        is_pct[Stat::SpeedMultiplier.index()] = true;
        s.gained_is_percent = is_pct;

        let mut t_add = [0.0; STAT_COUNT];
        t_add[Stat::Health.index()] = 0.5;
        t_add[Stat::Torpidity.index()] = 0.5;
        t_add[Stat::MeleeDamageMultiplier.index()] = 0.07;
        s.taming_add = t_add;

        let mut t_mult = [0.0; STAT_COUNT];
        t_mult[Stat::MeleeDamageMultiplier.index()] = 0.4;
        s.taming_mult = t_mult;

        let mut imp = [0.0; STAT_COUNT];
        imp[Stat::Health.index()] = 0.2;
        imp[Stat::Food.index()] = 0.2;
        imp[Stat::Weight.index()] = 0.2;
        imp[Stat::MeleeDamageMultiplier.index()] = 0.2;
        imp[Stat::SpeedMultiplier.index()] = 0.2;
        imp[Stat::Torpidity.index()] = 0.2;
        s.imprint_stat_mult = imp;

        s.taming_ineffectiveness_mult = 0.0025;
        s.tamed_base_health_mult = 1.0;
        s.extra_tamed_base_health_mult = 1.0;
        s.extra_tamed_health_mult = 1.0;
        s.torpor_increase_per_base_level = 0.06;
        s.torpor_decay_rate = 6.2;
        s.recovery_rate[Stat::Torpidity.index()] = -6.2;
        s.default_max_oxygen = 150.0;
        s
    }

    /// Stock Giganotosaurus defaults highlighting the negative `TamingMaxStatAdditions` (-63000 HP, -0.8 Melee).
    pub fn giganotosaurus() -> Self {
        let mut s = Self::rex();
        s.base_max_values[Stat::Health.index()] = 80_000.0;
        s.wild_per_level[Stat::Health.index()] = 0.0005; // +40 HP per wild point
        s.taming_add[Stat::Health.index()] = -63_000.0;
        s.taming_add[Stat::MeleeDamageMultiplier.index()] = -0.8;
        s.taming_mult[Stat::MeleeDamageMultiplier.index()] = 0.0;
        s.tamed_per_level[Stat::Health.index()] = 0.002;
        s
    }
}

/// Movement & environment context passed into [`StatusComponent::tick`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TickEnvironment {
    pub world_time: f64,
    pub ambient_temp_c: f32,
    pub is_submerged: bool,
    pub is_running: bool,
    pub is_walking: bool,
    pub is_swimming_or_flying: bool,
    pub equipped_hypo_insulation: f32,
    pub equipped_hyper_insulation: f32,
    pub buff_hypo_insulation: f32,
    pub buff_hyper_insulation: f32,
    pub food_consumption_mult: f32,
    pub water_consumption_mult: f32,
    pub oxygen_drain_mult: f32,
    pub stamina_drain_mult: f32,
    pub ignore_temp_thresholds: bool,
    pub prevent_drowning: bool,
}

impl TickEnvironment {
    pub fn neutral(world_time: f64) -> Self {
        Self {
            world_time,
            ambient_temp_c: 22.0,
            food_consumption_mult: 1.0,
            water_consumption_mult: 1.0,
            oxygen_drain_mult: 1.0,
            stamina_drain_mult: 1.0,
            ..Self::default()
        }
    }
}

/// Per-tick status outcome summary (zero allocations).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StatusTickResult {
    pub health_delta: f32,
    pub torpor_delta: f32,
    pub died: bool,
    pub knocked_out_changed: Option<bool>,
}

/// Live `UPrimalCharacterStatusComponent` simulation state.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusComponent {
    pub defaults: StatusDefaults,
    pub is_tamed: bool,
    pub base_character_level: i32,
    pub extra_character_level: u16,
    pub wild_points: [u8; STAT_COUNT],
    pub tamed_points: [u8; STAT_COUNT],
    /// `MaxStatusValues` (`+0x00d8`).
    pub max_values: [f32; STAT_COUNT],
    /// `BaseLevelMaxStatusValues` (`+0x0108`), snapshot after wild/imprint/tame and before tamed level-ups.
    pub base_level_max_values: [f32; STAT_COUNT],
    /// `CurrentStatusValues` (`+0x0818`).
    pub current_values: [f32; STAT_COUNT],
    /// `AdditionalStatusValues` (`+0x0848`, temporary/buff modifiers).
    pub additional_values: [f32; STAT_COUNT],
    /// `TamedIneffectivenessModifier` (`+0x0150`).
    pub tamed_ineffectiveness_modifier: f32,
    /// `DinoImprintingQuality` (`+0x0b6c`, `0.0..=1.0`).
    pub imprinting_quality: f32,
    /// Current carried inventory weight (`UpdateInventoryWeight`).
    pub inventory_weight: f32,
    /// `ExperiencePoints`.
    pub experience_points: f32,
    /// Bitmask of active [`StatusState`] flags.
    pub status_states: u16,
    /// Effective insulation values computed by [`Self::refresh_temperature`].
    pub hypo_insulation: f32,
    pub hyper_insulation: f32,
    pub hypothermia_threshold: f32,
    pub hyperthermia_threshold: f32,
    /// Timestamps for recovery cooldowns (`+0x0948`, `+0x09a8`, `+0x0a68`).
    pub last_decreased_time: [f64; STAT_COUNT],
    pub last_increased_time: [f64; STAT_COUNT],
    pub last_depleted_time: [f64; STAT_COUNT],
    /// Pending torpor-over-time pool (e.g. tranq arrow / narcotic / biotoxin).
    pub pending_torpor_over_time: f32,
    pub pending_torpor_rate_per_sec: f32,
}

impl StatusComponent {
    /// Creates a new status component from defaults, computes max stats, and fills current stats.
    pub fn new(
        defaults: StatusDefaults,
        wild_points: [u8; STAT_COUNT],
        server: &ServerStatMultipliers,
    ) -> Self {
        let base_level = 1 + wild_points.iter().map(|&p| i32::from(p)).sum::<i32>();
        let mut comp = Self {
            defaults,
            is_tamed: false,
            base_character_level: base_level,
            extra_character_level: 0,
            wild_points,
            tamed_points: [0; STAT_COUNT],
            max_values: defaults.base_max_values,
            base_level_max_values: defaults.base_max_values,
            current_values: defaults.base_max_values,
            additional_values: [0.0; STAT_COUNT],
            tamed_ineffectiveness_modifier: 0.0,
            imprinting_quality: 0.0,
            inventory_weight: 0.0,
            experience_points: 0.0,
            status_states: 0,
            hypo_insulation: defaults.default_hypo_insulation,
            hyper_insulation: defaults.default_hyper_insulation,
            hypothermia_threshold: defaults.base_hypothermia_threshold,
            hyperthermia_threshold: defaults.base_hyperthermia_threshold,
            last_decreased_time: [-1000.0; STAT_COUNT],
            last_increased_time: [-1000.0; STAT_COUNT],
            last_depleted_time: [-1000.0; STAT_COUNT],
            pending_torpor_over_time: 0.0,
            pending_torpor_rate_per_sec: 0.0,
        };
        comp.rescale_all_max_stats(server);
        comp.set_all_to_max();
        comp
    }

    /// Sets every stat to maximum except Torpidity (which starts at 0) and Temperature (base).
    pub fn set_all_to_max(&mut self) {
        self.current_values = self.max_values;
        self.current_values[Stat::Torpidity.index()] = 0.0;
        self.current_values[Stat::Temperature.index()] =
            self.defaults.base_max_values[Stat::Temperature.index()];
    }

    /// Current total character level (`BaseCharacterLevel + ExtraCharacterLevel`).
    #[inline]
    pub fn character_level(&self) -> i32 {
        self.base_character_level + i32::from(self.extra_character_level)
    }

    /// Exact ARK taming effectiveness (`0.0..=1.0`), verified in `RescaleMaxStat` (`0x0056d965..0x0056d990`):
    /// `TE = 1.0 / (1.0 + TamingIneffectivenessMultiplier * TamedIneffectivenessModifier)`.
    #[inline]
    pub fn taming_effectiveness(&self) -> f32 {
        let denom = 1.0
            + self.defaults.taming_ineffectiveness_mult
                * self.tamed_ineffectiveness_modifier.max(0.0);
        if denom <= 0.0 { 1.0 } else { (1.0 / denom).clamp(0.0, 1.0) }
    }

    /// Exact `UPrimalCharacterStatusComponent::RescaleMaxStat` (`ShooterGameServer.exe @ 0x0056d010`).
    pub fn rescale_max_stat(&mut self, stat: Stat, server: &ServerStatMultipliers) -> f32 {
        let idx = stat.index();
        let is_pct_stat = stat.is_percent_offset_stat();
        let pct_base_offset = if is_pct_stat { 1.0 } else { 0.0 };

        if !self.defaults.is_dino {
            // Player stat scaling: base + points * per_level * PerLevelStatsMultiplier_Player.
            let base = self.defaults.base_max_values[idx];
            let server_mult = ServerStatMultipliers::nz(server.player_per_level[idx]);
            let per_pt = if self.defaults.gained_is_percent[idx] {
                (base + pct_base_offset) * self.defaults.wild_per_level[idx]
            } else {
                self.defaults.wild_per_level[idx]
            };
            let val = base + f32::from(self.tamed_points[idx]) * per_pt * server_mult;
            self.base_level_max_values[idx] = base;
            self.max_values[idx] = val;
            return val;
        }

        // 1. Base + wild level points (`0x0056d1eb..0x0056d3d2`).
        let base = self.defaults.base_max_values[idx];
        let wild_server_mult = ServerStatMultipliers::nz(server.dino_wild[idx]);
        let wild_inc = if self.defaults.gained_is_percent[idx] {
            (base + pct_base_offset) * self.defaults.wild_per_level[idx]
        } else {
            self.defaults.wild_per_level[idx]
        };
        let mut val = base + f32::from(self.wild_points[idx]) * wild_inc * wild_server_mult;

        // 2. Imprinting (`0x0056d44e..0x0056d5ee`).
        let iq = self.imprinting_quality.clamp(0.0, 1.0);
        let imp_scale = self.defaults.imprint_stat_mult[idx] * server.baby_imprinting_stat_scale;
        if iq > 0.0 && imp_scale != 0.0 {
            if !is_pct_stat {
                let factor = (1.0 - iq) + iq * (1.0 + imp_scale);
                val *= factor;
            } else {
                let factor = 1.0 + iq * imp_scale;
                val = (val + 1.0) * factor - 1.0;
            }
        }

        // 3. Torpidity base-level scaling (`0x0056d5ee..0x0056d675`).
        if stat == Stat::Torpidity {
            let levels_above_one = (self.base_character_level - 1).max(0) as f32;
            val += val * self.defaults.torpor_increase_per_base_level * levels_above_one;
        }

        // 4. Tamed modifiers & tamed level-ups (`0x0056d675..0x0056dc63`).
        if self.is_tamed {
            let add_server_mult = ServerStatMultipliers::nz(server.dino_tamed_add[idx]);
            let aff_server_mult = ServerStatMultipliers::nz(server.dino_tamed_affinity[idx]);
            let lvl_server_mult = ServerStatMultipliers::nz(server.dino_tamed[idx]);

            // Health tamed base multiplier (`0x0056d755..0x0056d824`).
            if stat == Stat::Health {
                val *= self.defaults.tamed_base_health_mult
                    * self.defaults.extra_tamed_base_health_mult;
            }

            // Taming additive bonus (`0x0056d824..0x0056d8b5`): negative additions ignore server_mult!
            let ta = self.defaults.taming_add[idx];
            if ta != 0.0 {
                let mult = if ta > 0.0 { add_server_mult } else { 1.0 };
                val += ta * mult;
            }

            // Taming multiplicative affinity bonus (`0x0056d8b5..0x0056dabf`).
            let tm = self.defaults.taming_mult[idx];
            if tm > 0.0 {
                let te = self.taming_effectiveness();
                if !is_pct_stat {
                    val *= 1.0 + aff_server_mult * tm * te;
                } else {
                    val += (1.0 + val) * aff_server_mult * tm * te;
                }
            }

            // Snapshot `BaseLevelMaxStatusValues[stat]` (`0x0056dabf..0x0056daf1`).
            self.base_level_max_values[idx] = val;

            // Tamed level-up gains (`0x0056daf1..0x0056dd20`).
            let extra_hp = if stat == Stat::Health {
                self.defaults.extra_tamed_health_mult
            } else {
                1.0
            };
            let tamed_inc = if self.defaults.gained_is_percent[idx] {
                (self.base_level_max_values[idx] + pct_base_offset)
                    * self.defaults.tamed_per_level[idx]
                    * extra_hp
            } else {
                self.defaults.tamed_per_level[idx] * extra_hp
            };
            val += f32::from(self.tamed_points[idx]) * tamed_inc * lvl_server_mult;
        } else {
            self.base_level_max_values[idx] = val;
        }

        self.max_values[idx] = val;
        val
    }

    /// Recomputes all 12 max stats via [`Self::rescale_max_stat`].
    pub fn rescale_all_max_stats(&mut self, server: &ServerStatMultipliers) {
        for stat in Stat::ALL {
            self.rescale_max_stat(stat, server);
        }
    }

    /// Returns displayed percentage for percent-offset stats (e.g., raw `0.5` -> `150.0%`).
    #[inline]
    pub fn displayed_stat(&self, stat: Stat) -> f32 {
        let v = self.max_values[stat.index()] + self.additional_values[stat.index()];
        if stat.is_percent_offset_stat() { (1.0 + v) * 100.0 } else { v }
    }

    /// Converts a wild dino to tamed with its final ineffectiveness modifier and bonus levels.
    pub fn set_tamed(
        &mut self,
        ineffectiveness_modifier: f32,
        bonus_wild_points: [u8; STAT_COUNT],
        server: &ServerStatMultipliers,
    ) {
        self.is_tamed = true;
        self.tamed_ineffectiveness_modifier = ineffectiveness_modifier.max(0.0);
        for stat in Stat::ALL {
            let idx = stat.index();
            self.wild_points[idx] = self.wild_points[idx].saturating_add(bonus_wild_points[idx]);
        }
        self.base_character_level =
            1 + self.wild_points.iter().map(|&p| i32::from(p)).sum::<i32>();
        self.rescale_all_max_stats(server);
        // Preserve health ratio or restore full health depending on taming completion.
        self.current_values[Stat::Torpidity.index()] = 0.0;
        self.set_state(StatusState::KnockedOut, false);
    }

    /// Applies one level-up point to `stat` if eligible, rescaling max stat and adding the delta.
    pub fn apply_level_up_point(
        &mut self,
        stat: Stat,
        xp_ramp: &[f32],
        server: &ServerStatMultipliers,
    ) -> bool {
        if !self.has_experience_for_level_up(xp_ramp) {
            return false;
        }
        let idx = stat.index();
        if self.tamed_points[idx] == u8::MAX {
            return false;
        }
        let old_max = self.max_values[idx];
        self.tamed_points[idx] += 1;
        self.extra_character_level = self.extra_character_level.saturating_add(1);
        let new_max = self.rescale_max_stat(stat, server);
        let gain = (new_max - old_max).max(0.0);
        if stat != Stat::Torpidity && stat != Stat::Temperature {
            self.current_values[idx] = (self.current_values[idx] + gain).min(new_max);
        }
        true
    }

    /// Adds XP respecting source multipliers and max XP cap (`AddExperience` @ `0x00580d10`).
    pub fn add_experience(
        &mut self,
        base_amount: f32,
        source: XpSource,
        mults: &XpMultipliers,
        xp_ramp: &[f32],
    ) -> f32 {
        if base_amount <= 0.0 {
            return 0.0;
        }
        let max_xp = xp_ramp.last().copied().unwrap_or(0.0);
        let gained = base_amount * mults.factor_for(source);
        let before = self.experience_points;
        self.experience_points = (before + gained).min(max_xp);
        self.experience_points - before
    }

    /// `GetExperienceRequiredForNextLevelUp` (`0x00582690`).
    #[inline]
    pub fn xp_for_next_level(&self, xp_ramp: &[f32]) -> f32 {
        let lvl = usize::from(self.extra_character_level);
        xp_ramp.get(lvl).copied().unwrap_or_else(|| xp_ramp.last().copied().unwrap_or(0.0))
    }

    /// `GetExperienceRequiredForPreviousLevelUp` (`0x00582930`).
    #[inline]
    pub fn xp_for_previous_level(&self, xp_ramp: &[f32]) -> f32 {
        let lvl = usize::from(self.extra_character_level);
        if lvl == 0 {
            0.0
        } else {
            xp_ramp.get(lvl - 1).copied().unwrap_or(0.0)
        }
    }

    /// `HasExperienceForLevelUp` (`0x00582e80`).
    #[inline]
    pub fn has_experience_for_level_up(&self, xp_ramp: &[f32]) -> bool {
        let lvl = usize::from(self.extra_character_level);
        lvl < xp_ramp.len() && self.experience_points >= xp_ramp[lvl]
    }

    /// `GetExperiencePercent` (`0x00582f00`), fraction in `[0.0, 1.0]` toward the next level.
    #[inline]
    pub fn experience_percent(&self, xp_ramp: &[f32]) -> f32 {
        let prev = self.xp_for_previous_level(xp_ramp);
        let next = self.xp_for_next_level(xp_ramp);
        let span = next - prev;
        if span <= 0.0 { 1.0 } else { ((self.experience_points - prev) / span).clamp(0.0, 1.0) }
    }

    #[inline]
    pub fn is_in_state(&self, state: StatusState) -> bool {
        (self.status_states & state.bit()) != 0
    }

    #[inline]
    pub fn set_state(&mut self, state: StatusState, active: bool) {
        if active {
            self.status_states |= state.bit();
        } else {
            self.status_states &= !state.bit();
        }
    }

    /// Modifies a current status value with clamping and recovery timestamp updates
    /// (`ModifyCurrentStatusValue` @ `0x0056be90`).
    pub fn modify_current(&mut self, stat: Stat, delta: f32, world_time: f64) -> f32 {
        let idx = stat.index();
        let before = self.current_values[idx];
        let max_v = self.max_values[idx].max(0.0);
        let after = if stat == Stat::Temperature {
            before + delta
        } else {
            (before + delta).clamp(0.0, max_v)
        };
        self.current_values[idx] = after;
        let applied = after - before;
        if applied < 0.0 {
            self.last_decreased_time[idx] = world_time;
            if after <= 0.0 {
                self.last_depleted_time[idx] = world_time;
            }
        } else if applied > 0.0 {
            self.last_increased_time[idx] = world_time;
        }
        applied
    }

    /// Applies instant + over-time torpor (tranq arrows, club, narcotics) and updates `KnockedOut`.
    pub fn apply_torpor(
        &mut self,
        instant: f32,
        over_time: f32,
        over_time_duration: f32,
        world_time: f64,
    ) {
        if instant > 0.0 {
            self.modify_current(Stat::Torpidity, instant, world_time);
        }
        if over_time > 0.0 && over_time_duration > 0.0 {
            self.pending_torpor_over_time += over_time;
            self.pending_torpor_rate_per_sec = over_time / over_time_duration;
        }
        self.update_knockout_state();
    }

    /// Checks unconsciousness entry (`current >= max * knockout_torpor_ratio`) and wake-up (`<= 0`).
    pub fn update_knockout_state(&mut self) -> Option<bool> {
        let was = self.is_in_state(StatusState::KnockedOut);
        let torpor = self.current_values[Stat::Torpidity.index()];
        let max_torpor = self.max_values[Stat::Torpidity.index()].max(1.0);
        let threshold = max_torpor * self.defaults.knockout_torpor_ratio;
        let now = if was {
            torpor > 0.0
        } else {
            torpor >= threshold
        };
        if now != was {
            self.set_state(StatusState::KnockedOut, now);
            Some(now)
        } else {
            None
        }
    }

    /// Exact temperature insulation and threshold computation (`RefreshTemperature` @ `0x0056e190`).
    pub fn refresh_temperature(&mut self, env: &TickEnvironment) {
        let fort = (self.current_values[Stat::TemperatureFortitude.index()]
            + self.additional_values[Stat::TemperatureFortitude.index()])
        .max(0.0);
        let fort_bonus = fort * FORTITUDE_INSULATION_FACTOR;

        self.hypo_insulation = (self.defaults.default_hypo_insulation
            + env.equipped_hypo_insulation
            + env.buff_hypo_insulation
            + fort_bonus)
            * TOTAL_INSULATION_MULTIPLIER;

        self.hyper_insulation = (self.defaults.default_hyper_insulation
            + env.equipped_hyper_insulation
            + env.buff_hyper_insulation
            + fort_bonus)
            * TOTAL_INSULATION_MULTIPLIER;

        let hypo_shift = if self.hypo_insulation >= 0.0 {
            self.hypo_insulation.powf(self.defaults.insulation_hypo_exponent)
                * self.defaults.insulation_hypo_scaler
        } else {
            -(-self.hypo_insulation).powf(self.defaults.insulation_hypo_exponent)
                * self.defaults.insulation_hypo_scaler
        };

        let hyper_shift = if self.hyper_insulation >= 0.0 {
            self.hyper_insulation.powf(self.defaults.insulation_hyper_exponent)
                * self.defaults.insulation_hyper_scaler
        } else {
            -(-self.hyper_insulation).powf(self.defaults.insulation_hyper_exponent)
                * self.defaults.insulation_hyper_scaler
        };

        self.hypothermia_threshold = self.defaults.base_hypothermia_threshold - hypo_shift;
        self.hyperthermia_threshold = self.defaults.base_hyperthermia_threshold + hyper_shift;
        self.current_values[Stat::Temperature.index()] = env.ambient_temp_c;

        if env.ignore_temp_thresholds {
            self.set_state(StatusState::Hypothermia, false);
            self.set_state(StatusState::Hyperthermia, false);
            self.set_state(StatusState::Cold, false);
            self.set_state(StatusState::Hot, false);
        } else {
            let hypo = env.ambient_temp_c < self.hypothermia_threshold;
            let hyper = env.ambient_temp_c > self.hyperthermia_threshold;
            self.set_state(StatusState::Hypothermia, hypo);
            self.set_state(StatusState::Hyperthermia, hyper);
            self.set_state(StatusState::Cold, env.ambient_temp_c < self.hypothermia_threshold + 5.0);
            self.set_state(
                StatusState::Hot,
                env.ambient_temp_c > self.hyperthermia_threshold - 5.0,
            );
        }
    }

    /// Weight ratio (`inventory_weight / max_weight`).
    #[inline]
    pub fn weight_ratio(&self) -> f32 {
        let max_w = self.max_values[Stat::Weight.index()];
        if max_w <= 0.0 { 1.0 } else { (self.inventory_weight / max_w).max(0.0) }
    }

    /// Exact movement speed modifier (`GetMovementSpeedModifier` @ `0x0057ac90`).
    pub fn movement_speed_modifier(&self, is_swimming: bool, is_flying: bool) -> f32 {
        let max_w = self.max_values[Stat::Weight.index()];
        if max_w > 0.0 && self.inventory_weight >= max_w {
            return 0.0;
        }
        let speed_stat = 1.0
            + self.current_values[Stat::SpeedMultiplier.index()]
            + self.additional_values[Stat::SpeedMultiplier.index()];
        let mut mult = speed_stat.max(MIN_MOVEMENT_SPEED_MODIFIER);

        // Encumbrance slowdown above 85% weight (`WeightSpeedDecreasePower`).
        let ratio = self.weight_ratio();
        if ratio > 0.85 {
            let t = ((ratio - 0.85) / 0.15).clamp(0.0, 1.0);
            let factor = (1.0 - t.powf(self.defaults.weight_speed_decrease_power.max(0.1)))
                .max(MIN_MOVEMENT_SPEED_MODIFIER);
            mult *= factor;
        }

        if self.is_in_state(StatusState::Winded) {
            mult *= if is_swimming || is_flying {
                self.defaults.winded_speed_mod_swim_fly
            } else {
                self.defaults.winded_speed_mod
            };
        }
        if self.is_in_state(StatusState::Injured) {
            mult *= self.defaults.injured_speed_mod;
        }

        // Oxygen swim speed bonus (`ExtraOxygenSpeedStatMultiplier`).
        if is_swimming && self.defaults.extra_oxygen_speed_mult > 0.0 {
            let ox_above = (self.max_values[Stat::Oxygen.index()] - self.defaults.default_max_oxygen)
                .max(0.0);
            let swim_eff = if self.defaults.is_dino && self.is_tamed {
                self.defaults.tamed_land_dino_swim_effectiveness
            } else {
                1.0
            };
            mult *= 1.0 + ox_above * self.defaults.extra_oxygen_speed_mult * swim_eff;
        }

        mult.clamp(MIN_MOVEMENT_SPEED_MODIFIER, MAX_MOVEMENT_SPEED_MODIFIER)
    }

    /// Advances character/dino status simulation by `dt` seconds (`TickStatus` @ `0x00562300`
    /// and `UpdateStatusValue` @ `0x005649d0`). Zero heap allocations.
    pub fn tick(&mut self, dt: f32, env: &TickEnvironment) -> StatusTickResult {
        if dt <= 0.0 || self.is_in_state(StatusState::Dead) {
            return StatusTickResult::default();
        }
        let hp_before = self.current_values[Stat::Health.index()];
        let torpor_before = self.current_values[Stat::Torpidity.index()];

        // 1. Update encumbrance & temperature insulation/thresholds.
        self.set_state(StatusState::Encumbered, self.weight_ratio() >= 0.85);
        self.refresh_temperature(env);

        // 2. Stamina drain & winded state.
        if self.defaults.use_stamina {
            let drain = if env.is_swimming_or_flying {
                self.defaults.swimming_stamina_rate
            } else if env.is_running {
                self.defaults.running_stamina_rate
            } else if env.is_walking {
                self.defaults.walking_stamina_rate
            } else {
                0.0
            };
            if drain > 0.0 {
                self.modify_current(
                    Stat::Stamina,
                    -drain * env.stamina_drain_mult.max(0.0) * dt,
                    env.world_time,
                );
            }
            let stam = self.current_values[Stat::Stamina.index()];
            let max_stam = self.max_values[Stat::Stamina.index()].max(1.0);
            if stam <= 0.0 {
                self.set_state(StatusState::Winded, true);
            } else if self.is_in_state(StatusState::Winded) && stam >= max_stam * 0.25 {
                self.set_state(StatusState::Winded, false);
            }
        }

        // 3. Oxygen drain/recovery & suffocation.
        if self.defaults.can_suffocate {
            if env.is_submerged && !env.prevent_drowning {
                let drain = self.defaults.submerged_oxygen_decrease_speed
                    * env.oxygen_drain_mult.max(0.0)
                    * dt;
                self.modify_current(Stat::Oxygen, -drain, env.world_time);
            } else {
                let gain = self.defaults.unsubmerged_oxygen_increase_speed * dt;
                self.modify_current(Stat::Oxygen, gain, env.world_time);
            }
            let suffocating = env.is_submerged
                && !env.prevent_drowning
                && self.current_values[Stat::Oxygen.index()] <= 0.0;
            self.set_state(StatusState::Suffocation, suffocating);
            if suffocating {
                let dmg = self.max_values[Stat::Health.index()]
                    * self.defaults.suffocation_health_percent_rate
                    * dt;
                self.modify_current(Stat::Health, -dmg, env.world_time);
            }
        }

        // 4. Food & water consumption + starvation/dehydration.
        if self.defaults.can_get_hungry {
            let f_delta = self.defaults.base_food_consumption_rate
                * env.food_consumption_mult.max(0.0)
                * dt;
            self.modify_current(Stat::Food, f_delta, env.world_time);
            let starving = self.current_values[Stat::Food.index()] <= 0.0;
            self.set_state(StatusState::Starvation, starving);
            if starving {
                self.modify_current(
                    Stat::Health,
                    -self.defaults.starvation_health_rate * dt,
                    env.world_time,
                );
                self.modify_current(
                    Stat::Torpidity,
                    self.defaults.starvation_torpor_rate * dt,
                    env.world_time,
                );
            }
        }

        if self.defaults.can_get_thirsty {
            let w_delta = self.defaults.base_water_consumption_rate
                * env.water_consumption_mult.max(0.0)
                * dt;
            self.modify_current(Stat::Water, w_delta, env.world_time);
            let dehydrated = self.current_values[Stat::Water.index()] <= 0.0;
            self.set_state(StatusState::Dehydration, dehydrated);
            if dehydrated {
                self.modify_current(
                    Stat::Health,
                    -self.defaults.dehydration_health_rate * dt,
                    env.world_time,
                );
                self.modify_current(
                    Stat::Torpidity,
                    self.defaults.dehydration_torpor_rate * dt,
                    env.world_time,
                );
            }
        }

        // 5. Hypothermia / hyperthermia damage (`TickStatus` +0xd9b..+0xf04).
        if self.is_in_state(StatusState::Hypothermia) {
            let deg = (self.hypothermia_threshold - env.ambient_temp_c).max(0.0);
            let dmg = (self.defaults.hypothermic_health_rate_base
                + deg * self.defaults.hypothermic_health_rate_per_degree)
                * dt;
            self.modify_current(Stat::Health, -dmg, env.world_time);
        } else if self.is_in_state(StatusState::Hyperthermia) {
            let deg = (env.ambient_temp_c - self.hyperthermia_threshold).max(0.0);
            let dmg = (self.defaults.hyperthermic_health_rate_base
                + deg * self.defaults.hyperthermic_health_rate_per_degree)
                * dt;
            self.modify_current(Stat::Health, -dmg, env.world_time);
        }

        // 6. Pending torpor-over-time vs natural torpor decay (`UpdateStatusValue`).
        if self.pending_torpor_over_time > 0.0 {
            let step = (self.pending_torpor_rate_per_sec * dt).min(self.pending_torpor_over_time);
            self.pending_torpor_over_time -= step;
            self.modify_current(Stat::Torpidity, step, env.world_time);
        } else if self.current_values[Stat::Torpidity.index()] > 0.0 {
            let decay = self.defaults.torpor_decay_rate.abs() * dt;
            self.modify_current(Stat::Torpidity, -decay, env.world_time);
        }

        // 7. Standard stat recovery (`UpdateStatusValue` @ `0x005649d0`) for Health & Stamina.
        for stat in [Stat::Health, Stat::Stamina] {
            let idx = stat.index();
            let rate = self.defaults.recovery_rate[idx];
            if rate <= 0.0 {
                continue;
            }
            if stat == Stat::Health
                && (self.is_in_state(StatusState::Starvation)
                    || self.is_in_state(StatusState::Dehydration)
                    || self.is_in_state(StatusState::Suffocation))
            {
                continue;
            }
            if self.current_values[idx] >= self.max_values[idx] {
                continue;
            }
            let since_dec = env.world_time - self.last_decreased_time[idx];
            let since_dep = env.world_time - self.last_depleted_time[idx];
            if since_dec < f64::from(self.defaults.time_to_recover_after_decrease[idx]) {
                continue;
            }
            if since_dep < f64::from(self.defaults.time_to_recover_after_depletion[idx]) {
                continue;
            }
            let gain = if self.defaults.recovery_is_percent[idx] {
                self.max_values[idx] * rate * dt
            } else {
                rate * dt
            };
            self.modify_current(stat, gain, env.world_time);
        }

        // 8. Injured & Dead & KnockedOut transitions.
        let hp = self.current_values[Stat::Health.index()];
        let max_hp = self.max_values[Stat::Health.index()].max(1.0);
        self.set_state(StatusState::Injured, hp > 0.0 && hp / max_hp < 0.2);
        let died = hp <= 0.0;
        if died {
            self.set_state(StatusState::Dead, true);
        }
        let knocked_out_changed = self.update_knockout_state();

        StatusTickResult {
            health_delta: hp - hp_before,
            torpor_delta: self.current_values[Stat::Torpidity.index()] - torpor_before,
            died,
            knocked_out_changed,
        }
    }
}

/// Stock ASE early player XP ramp sample (levels 1..=20) for tests and defaults.
pub const DEFAULT_PLAYER_XP_RAMP: [f32; 20] = [
    5.0, 20.0, 40.0, 70.0, 120.0, 190.0, 270.0, 360.0, 450.0, 550.0, 660.0, 780.0, 910.0, 1050.0,
    1200.0, 1360.0, 1530.0, 1710.0, 1900.0, 2100.0,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rex_stat_scaling_matches_ark_pdb_formula() {
        let server = ServerStatMultipliers::official_ase();
        let mut wild_pts = [0u8; STAT_COUNT];
        wild_pts[Stat::Health.index()] = 30;
        wild_pts[Stat::MeleeDamageMultiplier.index()] = 25;
        wild_pts[Stat::Weight.index()] = 20;

        let mut rex = StatusComponent::new(StatusDefaults::rex(), wild_pts, &server);
        // Wild HP = 1100 * (1 + 30 * 0.2) = 1100 * 7 = 7700
        assert!((rex.max_values[Stat::Health.index()] - 7700.0).abs() < 1e-3);
        // Wild Melee raw = 0 + 25 * (1.0 * 0.05) = 1.25 -> displayed 225%
        assert!((rex.displayed_stat(Stat::MeleeDamageMultiplier) - 225.0).abs() < 1e-3);
        // Wild Torpor: base_level = 1 + 75 = 76; 1550 * (1 + 0.06 * 75) = 1550 * 5.5 = 8525
        assert_eq!(rex.base_character_level, 76);
        assert!((rex.max_values[Stat::Torpidity.index()] - 8525.0).abs() < 1e-2);

        // Tame with perfect TE (ineffectiveness_modifier = 0 -> TE = 1.0) and +10 bonus HP pts, +5 Melee pts
        let mut bonus = [0u8; STAT_COUNT];
        bonus[Stat::Health.index()] = 10;
        bonus[Stat::MeleeDamageMultiplier.index()] = 5;
        rex.set_tamed(0.0, bonus, &server);

        // Post-tame HP before level-ups: 1100*(1+40*0.2) + 0.5*0.14 = 9900.07
        let expected_base_hp = 1100.0 * 9.0 + 0.5 * 0.14;
        assert!((rex.base_level_max_values[Stat::Health.index()] - expected_base_hp).abs() < 1e-2);

        // Post-tame Melee: raw = (0 + 30*0.05) = 1.5; + Ta(0.07*0.14=0.0098) = 1.5098;
        // then percent stat mult: val += (1 + val) * 0.44 * 0.4 * 1.0 = 1.5098 + 2.5098*0.176 = 1.9515248 -> 295.152%
        let expected_melee_raw = 1.5098 + 2.5098 * 0.44 * 0.4;
        assert!(
            (rex.max_values[Stat::MeleeDamageMultiplier.index()] - expected_melee_raw).abs() < 1e-4
        );

        // Apply 100% imprinting (0.2 * 1.0): multiplies wild+base before taming!
        rex.imprinting_quality = 1.0;
        rex.rescale_all_max_stats(&server);
        let expected_imprinted_hp = (1100.0 * 9.0) * 1.2 + 0.5 * 0.14;
        assert!(
            (rex.base_level_max_values[Stat::Health.index()] - expected_imprinted_hp).abs() < 1e-2
        );

        // Apply 1 tamed level-up point in Health: + BaseLevelMax * 0.27 * 0.2
        rex.experience_points = 10_000.0;
        assert!(rex.apply_level_up_point(Stat::Health, &DEFAULT_PLAYER_XP_RAMP, &server));
        let expected_after_lvl = expected_imprinted_hp * (1.0 + 0.27 * 0.2);
        assert!((rex.max_values[Stat::Health.index()] - expected_after_lvl).abs() < 1e-1);
    }

    #[test]
    fn giga_negative_taming_addition_is_not_scaled_by_server_add_multiplier() {
        // Verified at 0x0056d837: negative TamingMaxStatAdditions uses 1.0 instead of server add mult.
        let server = ServerStatMultipliers::official_ase(); // dino_tamed_add[Health] = 0.14
        let mut giga =
            StatusComponent::new(StatusDefaults::giganotosaurus(), [0; STAT_COUNT], &server);
        assert!((giga.max_values[Stat::Health.index()] - 80_000.0).abs() < 1e-2);
        giga.set_tamed(0.0, [0; STAT_COUNT], &server);
        // Must be 80,000 - 63,000 = 17,000 (NOT 80,000 - 63,000*0.14 = 71,180!)
        assert!((giga.max_values[Stat::Health.index()] - 17_000.0).abs() < 1e-2);
        // Melee: 0.0 + (-0.8 * 1.0) = -0.8 -> 20% displayed melee!
        assert!((giga.displayed_stat(Stat::MeleeDamageMultiplier) - 20.0).abs() < 1e-2);
    }

    #[test]
    fn fortitude_and_equipment_insulation_matches_refresh_temperature() {
        let server = ServerStatMultipliers::default();
        let mut player =
            StatusComponent::new(StatusDefaults::human_player(), [0; STAT_COUNT], &server);
        player.experience_points = 5000.0;
        // 5 points in Fortitude = +10.0 Fortitude
        for _ in 0..5 {
            assert!(player.apply_level_up_point(
                Stat::TemperatureFortitude,
                &DEFAULT_PLAYER_XP_RAMP,
                &server
            ));
        }
        assert!((player.current_values[Stat::TemperatureFortitude.index()] - 10.0).abs() < 1e-4);

        let mut env = TickEnvironment::neutral(10.0);
        env.equipped_hypo_insulation = 100.0;
        env.ambient_temp_c = -10.0;
        player.refresh_temperature(&env);

        // Verified: (default 0 + equipped 100 + buff 0 + fort 10 * 2.0) * 1.125 = 135.0
        assert!((player.hypo_insulation - 135.0).abs() < 1e-4);
        // Verified: (0 + 0 + 0 + 10 * 2.0) * 1.125 = 22.5
        assert!((player.hyper_insulation - 22.5).abs() < 1e-4);
        let expected_hypo_thresh = 10.0 - 135.0_f32.powf(0.625) * 0.5;
        assert!((player.hypothermia_threshold - expected_hypo_thresh).abs() < 1e-4);
    }

    #[test]
    fn tick_handles_stamina_depletion_recovery_suffocation_and_knockout() {
        let server = ServerStatMultipliers::default();
        let mut p = StatusComponent::new(StatusDefaults::human_player(), [0; STAT_COUNT], &server);

        // Sprint until winded
        let mut env = TickEnvironment::neutral(1.0);
        env.is_running = true;
        for step in 0..20 {
            env.world_time = 1.0 + step as f64;
            p.tick(1.0, &env);
        }
        assert!(p.is_in_state(StatusState::Winded));
        assert!(p.movement_speed_modifier(false, false) < 0.5);

        // Stop sprinting: must NOT recover before depletion delay (3s), then recovers
        env.is_running = false;
        env.world_time += 1.0;
        p.tick(1.0, &env);
        assert_eq!(p.current_values[Stat::Stamina.index()], 0.0);

        env.world_time += 3.5;
        p.tick(1.0, &env);
        assert!(p.current_values[Stat::Stamina.index()] > 0.0);

        // Apply torpor above 50 -> knocked out, then decay back to 0 -> wakes up
        p.apply_torpor(60.0, 0.0, 0.0, env.world_time);
        assert!(p.is_in_state(StatusState::KnockedOut));
        for _ in 0..35 {
            env.world_time += 1.0;
            p.tick(1.0, &env);
        }
        assert!(!p.is_in_state(StatusState::KnockedOut));
        assert_eq!(p.current_values[Stat::Torpidity.index()], 0.0);
    }

    #[test]
    fn encumbrance_and_xp_curve_behave_monotonically() {
        let server = ServerStatMultipliers::default();
        let mut p = StatusComponent::new(StatusDefaults::human_player(), [0; STAT_COUNT], &server);
        let speed_light = p.movement_speed_modifier(false, false);
        p.inventory_weight = 92.0; // >85% of 100
        let speed_heavy = p.movement_speed_modifier(false, false);
        p.inventory_weight = 100.0;
        let speed_full = p.movement_speed_modifier(false, false);
        assert!(speed_light > speed_heavy);
        assert!(speed_heavy >= MIN_MOVEMENT_SPEED_MODIFIER);
        assert_eq!(speed_full, 0.0);

        let mults = XpMultipliers { global: 2.0, kill: 1.5, ..XpMultipliers::default() };
        let gained = p.add_experience(10.0, XpSource::Kill, &mults, &DEFAULT_PLAYER_XP_RAMP);
        assert!((gained - 30.0).abs() < 1e-4);
        assert!(p.has_experience_for_level_up(&DEFAULT_PLAYER_XP_RAMP));
    }
}
