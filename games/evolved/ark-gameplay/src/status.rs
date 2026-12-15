//! Character & dino status and stat scaling (`UPrimalCharacterStatusComponent`).
//!
//! Verified against `ShooterGameServer.pdb`:
//! - `UPrimalCharacterStatusComponent::RescaleMaxStat` (`0x0056d010`)
//! - `UPrimalCharacterStatusComponent::RefreshInsulation` (`0x0056cf50`)
//! - `UPrimalCharacterStatusComponent::RefreshTemperature` (`0x0056e190`)
//! - `CharStatusScaleInsulation` (`0x0056e130`)
//! - `UPrimalCharacterStatusComponent::GetMovementSpeedModifier` (`0x0057ac90`)
//! - `UPrimalGameData::StatusValueDefinitions` (`+0x0078`, `FPrimalCharacterStatusValueDefinition` size 32)

/// Number of ARK character/dino status values (`EPrimalCharacterStatusValue::MAX`).
pub const STAT_COUNT: usize = 12;

/// All 12 `EPrimalCharacterStatusValue::Type` indices in UE 4.5 / ASE.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum Stat {
    Health = 0,
    Stamina = 1,
    Torpidity = 2,
    Oxygen = 3,
    Food = 4,
    Water = 5,
    Temperature = 6,
    Weight = 7,
    MeleeDamageMultiplier = 8,
    SpeedMultiplier = 9,
    TemperatureFortitude = 10,
    CraftingSpeedMultiplier = 11,
}

impl Stat {
    pub const ALL: [Stat; STAT_COUNT] = [
        Stat::Health,
        Stat::Stamina,
        Stat::Torpidity,
        Stat::Oxygen,
        Stat::Food,
        Stat::Water,
        Stat::Temperature,
        Stat::Weight,
        Stat::MeleeDamageMultiplier,
        Stat::SpeedMultiplier,
        Stat::TemperatureFortitude,
        Stat::CraftingSpeedMultiplier,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::Health),
            1 => Some(Self::Stamina),
            2 => Some(Self::Torpidity),
            3 => Some(Self::Oxygen),
            4 => Some(Self::Food),
            5 => Some(Self::Water),
            6 => Some(Self::Temperature),
            7 => Some(Self::Weight),
            8 => Some(Self::MeleeDamageMultiplier),
            9 => Some(Self::SpeedMultiplier),
            10 => Some(Self::TemperatureFortitude),
            11 => Some(Self::CraftingSpeedMultiplier),
            _ => None,
        }
    }

    /// Matches `UPrimalGameData::StatusValueDefinitions[i].bDisplayAsPercent` (`+0x1a` inside
    /// 32-byte `FPrimalCharacterStatusValueDefinition`, offset `+0x92` from `UPrimalGameData`).
    ///
    /// In ASE, Melee (8), Speed (9), and CraftingSpeed (11) store values offset by `-1.0`
    /// internally (0.0 = 100%, 0.5 = 150%) and use the `bDisplayAsPercent` branches in
    /// `RescaleMaxStat`.
    #[inline]
    pub const fn is_display_as_percent(self) -> bool {
        matches!(
            self,
            Stat::MeleeDamageMultiplier | Stat::SpeedMultiplier | Stat::CraftingSpeedMultiplier
        )
    }
}

/// Bitflag status states matching `EPrimalCharacterStatusState::Type` /
/// `UPrimalCharacterStatusComponent::CurrentStatusStates`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusFlags {
    pub starving: bool,
    pub dehydrated: bool,
    pub suffocating: bool,
    pub injured: bool,
    pub winded: bool,
    pub encumbered: bool,
    pub immobile: bool,
    pub unconscious: bool,
    pub hypothermic: bool,
    pub hyperthermic: bool,
}

/// Per-level stat multipliers from `AShooterGameMode` (`+0x0eb8`..`+0x0f78`).
///
/// A value of `0.0` is treated as `1.0` by `UPrimalCharacterStatusComponent::RescaleMaxStat`
/// (verified at `0x0056d25a..0x0056d26b` and `0x0056d6ea..0x0056d6fb`).
#[derive(Clone, Debug, PartialEq)]
pub struct StatMultipliers {
    /// `AShooterGameMode::PerLevelStatsMultiplier_Player` (+0x0eb8)
    pub player: [f32; STAT_COUNT],
    /// `AShooterGameMode::PerLevelStatsMultiplier_DinoWild` (+0x0f78)
    pub dino_wild: [f32; STAT_COUNT],
    /// `AShooterGameMode::PerLevelStatsMultiplier_DinoTamed` (+0x0ee8)
    pub dino_tamed: [f32; STAT_COUNT],
    /// `AShooterGameMode::PerLevelStatsMultiplier_DinoTamed_Add` (+0x0f18)
    pub dino_tamed_add: [f32; STAT_COUNT],
    /// `AShooterGameMode::PerLevelStatsMultiplier_DinoTamed_Affinity` (+0x0f48)
    pub dino_tamed_affinity: [f32; STAT_COUNT],
    /// `AShooterGameMode::BabyImprintingStatScaleMultiplier` (+0x2310)
    pub baby_imprinting_stat_scale: f32,
}

impl StatMultipliers {
    /// All multipliers set to `1.0` (raw unscaled baseline).
    pub const fn unity() -> Self {
        Self {
            player: [1.0; STAT_COUNT],
            dino_wild: [1.0; STAT_COUNT],
            dino_tamed: [1.0; STAT_COUNT],
            dino_tamed_add: [1.0; STAT_COUNT],
            dino_tamed_affinity: [1.0; STAT_COUNT],
            baby_imprinting_stat_scale: 1.0,
        }
    }

    /// ASE official server defaults (v231+ dino balance).
    pub const fn official_defaults() -> Self {
        let mut dino_tamed = [1.0; STAT_COUNT];
        dino_tamed[Stat::Health.index()] = 0.2;
        dino_tamed[Stat::MeleeDamageMultiplier.index()] = 0.17;

        let mut dino_tamed_add = [1.0; STAT_COUNT];
        dino_tamed_add[Stat::Health.index()] = 0.14;
        dino_tamed_add[Stat::MeleeDamageMultiplier.index()] = 0.14;

        let mut dino_tamed_affinity = [1.0; STAT_COUNT];
        dino_tamed_affinity[Stat::Health.index()] = 0.44;
        dino_tamed_affinity[Stat::MeleeDamageMultiplier.index()] = 0.44;

        Self {
            player: [1.0; STAT_COUNT],
            dino_wild: [1.0; STAT_COUNT],
            dino_tamed,
            dino_tamed_add,
            dino_tamed_affinity,
            baby_imprinting_stat_scale: 1.0,
        }
    }

    #[inline]
    fn non_zero_or_one(v: f32) -> f32 {
        if v == 0.0 { 1.0 } else { v }
    }
}

impl Default for StatMultipliers {
    fn default() -> Self {
        Self::official_defaults()
    }
}

/// Species CDO defaults matching `UPrimalCharacterStatusComponent`.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusSpeciesDefaults {
    pub is_dino: bool,
    /// `MaxStatusValues` (+0x00d8) on CDO (base level-1 values).
    /// Note: percentage stats (`Melee`, `Speed`, `Crafting`) are stored offset by `-1.0`
    /// (so `0.0` means 100% display value).
    pub base_max_values: [f32; STAT_COUNT],
    /// `AmountMaxGainedPerLevelUpValue` (+0x01e8) — wild dino or player gain per point.
    pub amount_gained_per_level: [f32; STAT_COUNT],
    /// `AmountMaxGainedPerLevelUpValueTamed` (+0x0218) — tamed dino gain per point.
    pub amount_gained_per_level_tamed: [f32; STAT_COUNT],
    /// `MaxGainedPerLevelUpValueIsPercent` (+0x0248) — whether gain multiplies base.
    pub max_gained_is_percent: [bool; STAT_COUNT],
    /// `TamingMaxStatAdditions` (+0x0290) — flat addition applied upon taming.
    pub taming_max_stat_additions: [f32; STAT_COUNT],
    /// `TamingMaxStatMultipliers` (+0x0260) — multiplicative bonus scaled by taming effectiveness.
    pub taming_max_stat_multipliers: [f32; STAT_COUNT],
    /// `DinoMaxStatAddMultiplierImprinting` (+0x0b3c) — imprinting stat boost (typically 0.2 on eligible stats).
    pub imprint_stat_multipliers: [f32; STAT_COUNT],
    /// `CanLevelUpValue` (+0x02fc) — whether players can spend level points in this stat.
    pub can_level_up: [bool; STAT_COUNT],
    /// `DontUseValue` (+0x0308) — unused stats (e.g., Water/Fortitude/Crafting on dinos).
    pub dont_use_value: [bool; STAT_COUNT],
    /// `TheMaxTorporIncreasePerBaseLevel` (+0x077c) — typically `0.06` (6% per wild level).
    pub max_torpor_increase_per_base_level: f32,
    /// `TamedBaseHealthMultiplier` (+0x0b74) — default `1.0`.
    pub tamed_base_health_multiplier: f32,
    /// `APrimalDinoCharacter::ExtraTamedBaseHealthMultiplier` (+0x21dc) — default `1.0`.
    pub extra_tamed_base_health_multiplier: f32,
    /// `UPrimalCharacterStatusComponent::ExtraTamedHealthMultiplier` (+0x0afc) — default `1.0`.
    pub extra_tamed_health_multiplier: f32,
    /// `TamingIneffectivenessMultiplier` (+0x02f4) — default `1.0`.
    pub taming_ineffectiveness_multiplier: f32,
    /// `RecoveryRateStatusValue` (+0x0158) — units/sec (negative = drain).
    pub recovery_rate: [f32; STAT_COUNT],
    /// `RecoveryRateIsPercent` (+0x0254).
    pub recovery_rate_is_percent: [bool; STAT_COUNT],
    /// `TimeToRecoverAfterDepletionStatusValue` (+0x0188) (seconds).
    pub time_to_recover_after_depletion: [f32; STAT_COUNT],
    /// `TimeToRecoverAfterDecreaseStatusValue` (+0x01b8) (seconds).
    pub time_to_recover_after_decrease: [f32; STAT_COUNT],
    /// `MovingStaminaRecoveryRateMultiplier` (+0x0154).
    pub moving_stamina_recovery_mult: f32,
    /// `RunningStaminaConsumptionRate` (+0x0690) (positive = drain/s).
    pub running_stamina_drain: f32,
    /// `WalkingStaminaConsumptionRate` (+0x0694).
    pub walking_stamina_drain: f32,
    /// `SwimmingOrFlyingStaminaConsumptionRate` (+0x0698).
    pub swimming_stamina_drain: f32,
    /// `JumpStaminaConsumption` (+0x069c).
    pub jump_stamina_cost: f32,
    /// `UnsubmergedOxygenIncreaseSpeed` (+0x0688).
    pub oxygen_gain_rate: f32,
    /// `SubmergedOxygenDecreaseSpeed` (+0x068c).
    pub oxygen_drain_rate: f32,
    /// `SuffocationHealthPercentDecreaseSpeed` (+0x0684).
    pub suffocation_hp_pct_drain: f32,
    /// `DefaultMaxOxygen` (+0x0b10), default 100.0.
    pub default_max_oxygen: f32,
    /// `ExtraOxygenSpeedStatMultiplier` (+0x0af8), default 1.2 for players.
    pub extra_oxygen_speed_stat_mult: f32,
    /// `TamedLandDinoSwimSpeedLevelUpEffectiveness` (+0x02f0).
    pub tamed_land_dino_swim_effectiveness: f32,
    /// `bCanSuffocate` (+0x06c4 bit 0).
    pub can_suffocate: bool,
    /// `HypothermiaTemperatureThreshold` (+0x074c), default `0.0` C effective.
    pub hypothermia_threshold: f32,
    /// `HyperthermiaTemperatureThreshold` (+0x0748), default `35.0` C effective.
    pub hyperthermia_threshold: f32,
    /// `HypothermicHealthDecreaseRateBase` (+0x06ac) & `PerDegree` (+0x06b0).
    pub hypo_hp_drain_base: f32,
    pub hypo_hp_drain_per_degree: f32,
    /// `HyperthermicHealthDecreaseRateBase` (+0x06b4) & `PerDegree` (+0x06b8).
    pub hyper_hp_drain_base: f32,
    pub hyper_hp_drain_per_degree: f32,
    /// `DefaultHypothermicInsulation` (+0x07cc) & `DefaultHyperthermicInsulation` (+0x07c8).
    pub default_hypo_insulation: f32,
    pub default_hyper_insulation: f32,
    /// `TorporExitPercentThreshold` (+0x0750) — fraction of max torpor to wake up.
    pub torpor_exit_percent_threshold: f32,
    /// `KnockedOutTorpidityRecoveryRateMultiplier` (+0x0754).
    pub knocked_out_torpor_recovery_mult: f32,
    /// `FortitudeTorpidityDecreaseMultiplier` (+0x06ec).
    pub fortitude_torpor_decrease_mult: f32,
    /// `FortitudeTorpidityIncreaseResistance` (+0x06f0).
    pub fortitude_torpor_increase_resistance: f32,
    /// `WindedSpeedModifier` (+0x06a0), `InjuredSpeedModifier` (+0x06a8).
    pub winded_speed_modifier: f32,
    pub injured_speed_modifier: f32,
    /// `WeightSpeedDecreasePower` (+0x076c), `WeightJumpDecreasePower` (+0x0770).
    pub weight_speed_decrease_power: f32,
    pub weight_jump_decrease_power: f32,
    /// Starvation / dehydration health & torpor drain rates.
    pub starvation_hp_drain: f32,
    pub dehydration_hp_drain: f32,
    pub starvation_torpor_rate: f32,
    pub dehydration_torpor_rate: f32,
}

impl StatusSpeciesDefaults {
    /// Standard ASE human survivor defaults (`PlayerPawnTest` / `PrimalCharacterStatusComponent`).
    pub fn human_player() -> Self {
        let mut base = [0.0; STAT_COUNT];
        base[Stat::Health.index()] = 100.0;
        base[Stat::Stamina.index()] = 100.0;
        base[Stat::Torpidity.index()] = 200.0;
        base[Stat::Oxygen.index()] = 100.0;
        base[Stat::Food.index()] = 100.0;
        base[Stat::Water.index()] = 100.0;
        base[Stat::Temperature.index()] = 37.0;
        base[Stat::Weight.index()] = 100.0;
        base[Stat::MeleeDamageMultiplier.index()] = 0.0; // 100% display
        base[Stat::SpeedMultiplier.index()] = 0.0; // 100% display
        base[Stat::TemperatureFortitude.index()] = 0.0;
        base[Stat::CraftingSpeedMultiplier.index()] = 0.0; // 100% display

        let mut gain = [0.0; STAT_COUNT];
        gain[Stat::Health.index()] = 10.0;
        gain[Stat::Stamina.index()] = 10.0;
        gain[Stat::Oxygen.index()] = 20.0;
        gain[Stat::Food.index()] = 10.0;
        gain[Stat::Water.index()] = 10.0;
        gain[Stat::Weight.index()] = 10.0;
        gain[Stat::MeleeDamageMultiplier.index()] = 0.05;
        gain[Stat::SpeedMultiplier.index()] = 0.015;
        gain[Stat::TemperatureFortitude.index()] = 2.0;
        gain[Stat::CraftingSpeedMultiplier.index()] = 0.1;

        let mut can_level = [true; STAT_COUNT];
        can_level[Stat::Torpidity.index()] = false;
        can_level[Stat::Temperature.index()] = false;

        let mut recovery = [0.0; STAT_COUNT];
        recovery[Stat::Health.index()] = 0.1;
        recovery[Stat::Stamina.index()] = 12.0;
        recovery[Stat::Torpidity.index()] = -0.3;
        recovery[Stat::Food.index()] = -0.014;
        recovery[Stat::Water.index()] = -0.025;

        Self {
            is_dino: false,
            base_max_values: base,
            amount_gained_per_level: gain,
            amount_gained_per_level_tamed: [0.0; STAT_COUNT],
            max_gained_is_percent: [false; STAT_COUNT],
            taming_max_stat_additions: [0.0; STAT_COUNT],
            taming_max_stat_multipliers: [0.0; STAT_COUNT],
            imprint_stat_multipliers: [0.0; STAT_COUNT],
            can_level_up: can_level,
            dont_use_value: [false; STAT_COUNT],
            max_torpor_increase_per_base_level: 0.0,
            tamed_base_health_multiplier: 1.0,
            extra_tamed_base_health_multiplier: 1.0,
            extra_tamed_health_multiplier: 1.0,
            taming_ineffectiveness_multiplier: 1.0,
            recovery_rate: recovery,
            recovery_rate_is_percent: [false; STAT_COUNT],
            time_to_recover_after_depletion: [0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            time_to_recover_after_decrease: [0.0, 0.75, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            moving_stamina_recovery_mult: 0.5,
            running_stamina_drain: 6.0,
            walking_stamina_drain: 0.0,
            swimming_stamina_drain: 3.5,
            jump_stamina_cost: 8.0,
            oxygen_gain_rate: 15.0,
            oxygen_drain_rate: 4.0,
            suffocation_hp_pct_drain: 0.05,
            default_max_oxygen: 100.0,
            extra_oxygen_speed_stat_mult: 1.2,
            tamed_land_dino_swim_effectiveness: 1.0,
            can_suffocate: true,
            hypothermia_threshold: 0.0,
            hyperthermia_threshold: 35.0,
            hypo_hp_drain_base: 0.25,
            hypo_hp_drain_per_degree: 0.05,
            hyper_hp_drain_base: 0.25,
            hyper_hp_drain_per_degree: 0.05,
            default_hypo_insulation: 0.0,
            default_hyper_insulation: 0.0,
            torpor_exit_percent_threshold: 0.25,
            knocked_out_torpor_recovery_mult: 1.0,
            fortitude_torpor_decrease_mult: 0.01,
            fortitude_torpor_increase_resistance: 0.015,
            winded_speed_modifier: 0.5,
            injured_speed_modifier: 0.65,
            weight_speed_decrease_power: 1.0,
            weight_jump_decrease_power: 1.0,
            starvation_hp_drain: 0.35,
            dehydration_hp_drain: 0.35,
            starvation_torpor_rate: 0.5,
            dehydration_torpor_rate: 0.5,
        }
    }

    /// Standard ASE Rex (`Rex_Character_BP_C`) status component defaults for reference & tests.
    pub fn rex() -> Self {
        let mut base = [0.0; STAT_COUNT];
        base[Stat::Health.index()] = 1100.0;
        base[Stat::Stamina.index()] = 420.0;
        base[Stat::Torpidity.index()] = 1550.0;
        base[Stat::Oxygen.index()] = 150.0;
        base[Stat::Food.index()] = 3000.0;
        base[Stat::Water.index()] = 100.0;
        base[Stat::Weight.index()] = 500.0;
        base[Stat::MeleeDamageMultiplier.index()] = 0.0; // 100% display
        base[Stat::SpeedMultiplier.index()] = 0.0; // 100% display

        let mut wild_gain = [0.0; STAT_COUNT];
        wild_gain[Stat::Health.index()] = 0.2;
        wild_gain[Stat::Stamina.index()] = 0.1;
        wild_gain[Stat::Oxygen.index()] = 0.1;
        wild_gain[Stat::Food.index()] = 0.1;
        wild_gain[Stat::Weight.index()] = 0.02;
        wild_gain[Stat::MeleeDamageMultiplier.index()] = 0.05;

        let mut tamed_gain = [0.0; STAT_COUNT];
        tamed_gain[Stat::Health.index()] = 0.27;
        tamed_gain[Stat::Stamina.index()] = 0.1;
        tamed_gain[Stat::Oxygen.index()] = 0.1;
        tamed_gain[Stat::Food.index()] = 0.1;
        tamed_gain[Stat::Weight.index()] = 0.04;
        tamed_gain[Stat::MeleeDamageMultiplier.index()] = 0.1;
        tamed_gain[Stat::SpeedMultiplier.index()] = 0.01;

        let mut is_pct = [false; STAT_COUNT];
        is_pct[Stat::Health.index()] = true;
        is_pct[Stat::Stamina.index()] = true;
        is_pct[Stat::Oxygen.index()] = true;
        is_pct[Stat::Food.index()] = true;
        is_pct[Stat::Weight.index()] = true;
        is_pct[Stat::MeleeDamageMultiplier.index()] = true;
        is_pct[Stat::SpeedMultiplier.index()] = true;

        let mut tame_add = [0.0; STAT_COUNT];
        tame_add[Stat::Health.index()] = 0.5;
        tame_add[Stat::MeleeDamageMultiplier.index()] = 0.5;

        let mut tame_mult = [0.0; STAT_COUNT];
        tame_mult[Stat::MeleeDamageMultiplier.index()] = 0.4;

        let mut imprint = [0.0; STAT_COUNT];
        imprint[Stat::Health.index()] = 0.2;
        imprint[Stat::Food.index()] = 0.2;
        imprint[Stat::Weight.index()] = 0.2;
        imprint[Stat::MeleeDamageMultiplier.index()] = 0.2;
        imprint[Stat::SpeedMultiplier.index()] = 0.2;

        let mut can_level = [false; STAT_COUNT];
        for s in [
            Stat::Health,
            Stat::Stamina,
            Stat::Oxygen,
            Stat::Food,
            Stat::Weight,
            Stat::MeleeDamageMultiplier,
            Stat::SpeedMultiplier,
        ] {
            can_level[s.index()] = true;
        }

        let mut dont_use = [false; STAT_COUNT];
        dont_use[Stat::Water.index()] = true;
        dont_use[Stat::Temperature.index()] = true;
        dont_use[Stat::TemperatureFortitude.index()] = true;
        dont_use[Stat::CraftingSpeedMultiplier.index()] = true;

        let mut recovery = [0.0; STAT_COUNT];
        recovery[Stat::Health.index()] = 0.5;
        recovery[Stat::Stamina.index()] = 18.0;
        recovery[Stat::Torpidity.index()] = -3.0;
        recovery[Stat::Food.index()] = -0.05;

        Self {
            is_dino: true,
            base_max_values: base,
            amount_gained_per_level: wild_gain,
            amount_gained_per_level_tamed: tamed_gain,
            max_gained_is_percent: is_pct,
            taming_max_stat_additions: tame_add,
            taming_max_stat_multipliers: tame_mult,
            imprint_stat_multipliers: imprint,
            can_level_up: can_level,
            dont_use_value: dont_use,
            max_torpor_increase_per_base_level: 0.06,
            tamed_base_health_multiplier: 1.0,
            extra_tamed_base_health_multiplier: 1.0,
            extra_tamed_health_multiplier: 1.0,
            taming_ineffectiveness_multiplier: 1.0,
            recovery_rate: recovery,
            recovery_rate_is_percent: [false; STAT_COUNT],
            time_to_recover_after_depletion: [0.0; STAT_COUNT],
            time_to_recover_after_decrease: [0.0; STAT_COUNT],
            moving_stamina_recovery_mult: 0.5,
            running_stamina_drain: 15.0,
            walking_stamina_drain: 0.0,
            swimming_stamina_drain: 10.0,
            jump_stamina_cost: 0.0,
            oxygen_gain_rate: 15.0,
            oxygen_drain_rate: 3.0,
            suffocation_hp_pct_drain: 0.05,
            default_max_oxygen: 150.0,
            extra_oxygen_speed_stat_mult: 0.5,
            tamed_land_dino_swim_effectiveness: 0.5,
            can_suffocate: true,
            hypothermia_threshold: -1000.0,
            hyperthermia_threshold: 1000.0,
            hypo_hp_drain_base: 0.0,
            hypo_hp_drain_per_degree: 0.0,
            hyper_hp_drain_base: 0.0,
            hyper_hp_drain_per_degree: 0.0,
            default_hypo_insulation: 0.0,
            default_hyper_insulation: 0.0,
            torpor_exit_percent_threshold: 0.0,
            knocked_out_torpor_recovery_mult: 1.0,
            fortitude_torpor_decrease_mult: 0.0,
            fortitude_torpor_increase_resistance: 0.0,
            winded_speed_modifier: 0.5,
            injured_speed_modifier: 0.65,
            weight_speed_decrease_power: 1.0,
            weight_jump_decrease_power: 1.0,
            starvation_hp_drain: 1.0,
            dehydration_hp_drain: 0.0,
            starvation_torpor_rate: 0.0,
            dehydration_torpor_rate: 0.0,
        }
    }
}

/// Environment & movement inputs for one `tick_status` step (zero allocation, Copy).
#[derive(Clone, Copy, Debug)]
pub struct StatusTickInput {
    pub world_time: f64,
    pub ambient_temperature_c: f32,
    pub armor_hypo_insulation: f32,
    pub armor_hyper_insulation: f32,
    pub buff_hypo_insulation: f32,
    pub buff_hyper_insulation: f32,
    pub is_moving: bool,
    pub is_running: bool,
    pub is_swimming: bool,
    pub is_submerged: bool,
    pub inventory_weight: f32,
    pub buff_status_deltas_per_sec: [f32; STAT_COUNT],
    pub buff_food_consumption_mult: f32,
    pub buff_water_consumption_mult: f32,
    pub buff_stamina_drain_mult: f32,
    pub buff_oxygen_drain_mult: f32,
    pub world_hypo_pos_scale: f32,
    pub world_hypo_neg_scale: f32,
    pub world_hyper_pos_scale: f32,
    pub world_hyper_neg_scale: f32,
}

impl Default for StatusTickInput {
    fn default() -> Self {
        Self {
            world_time: 0.0,
            ambient_temperature_c: 22.0,
            armor_hypo_insulation: 0.0,
            armor_hyper_insulation: 0.0,
            buff_hypo_insulation: 0.0,
            buff_hyper_insulation: 0.0,
            is_moving: false,
            is_running: false,
            is_swimming: false,
            is_submerged: false,
            inventory_weight: 0.0,
            buff_status_deltas_per_sec: [0.0; STAT_COUNT],
            buff_food_consumption_mult: 1.0,
            buff_water_consumption_mult: 1.0,
            buff_stamina_drain_mult: 1.0,
            buff_oxygen_drain_mult: 1.0,
            world_hypo_pos_scale: 1.0,
            world_hypo_neg_scale: 1.0,
            world_hyper_pos_scale: 1.0,
            world_hyper_neg_scale: 1.0,
        }
    }
}

/// Output summary of a single `tick_status` step.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StatusTickResult {
    pub died: bool,
    pub fell_unconscious: bool,
    pub woke_up: bool,
    pub effective_temperature_c: f32,
    pub movement_speed_modifier: f32,
    pub jump_z_modifier: f32,
}

/// Exact `CharStatusScaleInsulation` from `ShooterGameServer.exe` (`0x0056e130`).
#[inline]
pub fn scale_insulation(value: f32, positive_scale: f32, negative_scale: f32) -> f32 {
    if value >= 0.0 {
        value * positive_scale
    } else {
        value * negative_scale
    }
}

/// Experience point ramp (`FLevelExperienceRamp` in `UPrimalGameData::LevelExperienceRamps`).
#[derive(Clone, Debug, PartialEq)]
pub struct XpRamp {
    /// Cumulative XP needed to reach each extra level (`thresholds[0]` = XP for +1 level).
    pub thresholds: Vec<f32>,
}

impl XpRamp {
    /// Stock ASE player XP curve (first 105 levels, exact cumulative thresholds for early levels
    /// and smooth official polynomial ramp beyond).
    pub fn stock_player(max_levels: usize) -> Self {
        const STOCK_EARLY: &[f32] = &[
            5.0, 20.0, 40.0, 70.0, 120.0, 190.0, 270.0, 360.0, 450.0, 550.0,
            660.0, 780.0, 910.0, 1050.0, 1200.0, 1360.0, 1530.0, 1710.0, 1900.0, 2100.0,
        ];
        let mut thresholds = Vec::with_capacity(max_levels);
        for lvl in 0..max_levels {
            if let Some(&v) = STOCK_EARLY.get(lvl) {
                thresholds.push(v);
            } else {
                let n = (lvl + 1) as f32;
                let prev = *thresholds.last().unwrap_or(&2100.0);
                thresholds.push((prev + n * n * 5.0).round());
            }
        }
        Self { thresholds }
    }

    /// Stock ASE tamed dino XP curve (88 default tamed levels).
    pub fn stock_dino(max_levels: usize) -> Self {
        const STOCK_EARLY: &[f32] = &[
            10.0, 30.0, 60.0, 100.0, 150.0, 210.0, 280.0, 360.0, 450.0, 550.0,
        ];
        let mut thresholds = Vec::with_capacity(max_levels);
        for lvl in 0..max_levels {
            if let Some(&v) = STOCK_EARLY.get(lvl) {
                thresholds.push(v);
            } else {
                let n = (lvl + 1) as f32;
                let prev = *thresholds.last().unwrap_or(&550.0);
                thresholds.push((prev + n * n * 10.0).round());
            }
        }
        Self { thresholds }
    }

    #[inline]
    pub fn max_extra_levels(&self) -> u16 {
        self.thresholds.len() as u16
    }

    #[inline]
    pub fn max_xp(&self) -> f32 {
        self.thresholds.last().copied().unwrap_or(0.0)
    }

    /// Number of extra levels unlocked by `xp`.
    pub fn extra_levels_for_xp(&self, xp: f32) -> u16 {
        self.thresholds.partition_point(|&req| req <= xp) as u16
    }

    /// XP required for the next level above `extra_level` (or `None` at cap).
    pub fn xp_for_next_level(&self, extra_level: u16) -> Option<f32> {
        self.thresholds.get(extra_level as usize).copied()
    }
}

/// Live `UPrimalCharacterStatusComponent` runtime state.
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterStatus {
    pub defaults: StatusSpeciesDefaults,
    pub is_tamed: bool,
    pub allow_level_ups: bool,
    pub base_character_level: i32,
    pub extra_character_level: u16,
    pub experience_points: f32,
    pub wild_points: [u8; STAT_COUNT],
    pub tamed_points: [u8; STAT_COUNT],
    pub max_values: [f32; STAT_COUNT],
    pub base_level_max_values: [f32; STAT_COUNT],
    pub current_values: [f32; STAT_COUNT],
    /// `TamedIneffectivenessModifier` (+0x0150) — 0.0 = 100% taming effectiveness.
    pub tamed_ineffectiveness_modifier: f32,
    /// `DinoImprintingQuality` (+0x0b6c) in `[0.0, 1.0]`.
    pub imprinting_quality: f32,
    pub hypo_insulation: f32,
    pub hyper_insulation: f32,
    pub last_decreased_times: [f64; STAT_COUNT],
    pub last_depleted_times: [f64; STAT_COUNT],
    pub flags: StatusFlags,
    pub infinite_stats: bool,
    pub infinite_weight: bool,
}

impl CharacterStatus {
    pub fn new(
        defaults: StatusSpeciesDefaults,
        wild_points: [u8; STAT_COUNT],
        is_tamed: bool,
        multipliers: &StatMultipliers,
    ) -> Self {
        let base_level = if defaults.is_dino {
            1 + wild_points.iter().map(|&p| p as i32).sum::<i32>()
        } else {
            1
        };
        let mut s = Self {
            base_level_max_values: defaults.base_max_values,
            max_values: defaults.base_max_values,
            current_values: defaults.base_max_values,
            defaults,
            is_tamed,
            allow_level_ups: true,
            base_character_level: base_level,
            extra_character_level: 0,
            experience_points: 0.0,
            wild_points,
            tamed_points: [0; STAT_COUNT],
            tamed_ineffectiveness_modifier: 0.0,
            imprinting_quality: 0.0,
            hypo_insulation: 0.0,
            hyper_insulation: 0.0,
            last_decreased_times: [-1e9; STAT_COUNT],
            last_depleted_times: [-1e9; STAT_COUNT],
            flags: StatusFlags::default(),
            infinite_stats: false,
            infinite_weight: false,
        };
        s.rescale_all_max_stats(multipliers);
        s.set_all_stats_to_max();
        s
    }

    /// Total displayed character level (`BaseCharacterLevel + ExtraCharacterLevel`).
    #[inline]
    pub fn character_level(&self) -> i32 {
        self.base_character_level + self.extra_character_level as i32
    }

    /// Current taming effectiveness `1 / (1 + TamingIneffectivenessMultiplier * TamedIneffectivenessModifier)`,
    /// matching `UPrimalCharacterStatusComponent::RescaleMaxStat` (`0x0056d965..0x0056d990`).
    #[inline]
    pub fn taming_effectiveness(&self) -> f32 {
        let denom = 1.0
            + self.defaults.taming_ineffectiveness_multiplier
                * self.tamed_ineffectiveness_modifier.max(0.0);
        (1.0 / denom).clamp(0.0, 1.0)
    }

    /// Display value of a stat (for `bDisplayAsPercent` stats, adds `1.0` so `0.0 -> 1.0` = 100%).
    #[inline]
    pub fn display_max(&self, stat: Stat) -> f32 {
        let raw = self.max_values[stat.index()];
        if stat.is_display_as_percent() {
            raw + 1.0
        } else {
            raw
        }
    }

    /// Rescales one stat's max value using the exact formula from
    /// `UPrimalCharacterStatusComponent::RescaleMaxStat` (`0x0056d010`).
    pub fn rescale_max_stat(&mut self, stat: Stat, extra_scale: f32, multipliers: &StatMultipliers) {
        let i = stat.index();
        let pct_bias = if stat.is_display_as_percent() { 1.0 } else { 0.0 };

        let mut val;
        if self.defaults.is_dino {
            // 1. Default CDO max + wild points (0x0056d1eb..0x0056d3d2)
            let cdo_base = self.defaults.base_max_values[i];
            val = cdo_base;
            let wild_server_mult = StatMultipliers::non_zero_or_one(multipliers.dino_wild[i]);
            let wild_gain = if self.defaults.max_gained_is_percent[i] {
                (cdo_base + pct_bias) * self.defaults.amount_gained_per_level[i]
            } else {
                self.defaults.amount_gained_per_level[i]
            };
            val += (self.wild_points[i] as f32) * wild_gain * wild_server_mult;

            // 2. Imprinting (0x0056d472..0x0056d5ee)
            let q = self.imprinting_quality.clamp(0.0, 1.0);
            let imprint_bonus =
                self.defaults.imprint_stat_multipliers[i] * multipliers.baby_imprinting_stat_scale;
            if stat.is_display_as_percent() {
                val = (val + 1.0) * (1.0 + q * imprint_bonus) - 1.0;
            } else {
                val *= (1.0 - q) + q * (1.0 + imprint_bonus);
            }

            // 3. Torpidity per wild level (0x0056d5ee..0x0056d675)
            if stat == Stat::Torpidity {
                let extra_base = (self.base_character_level - 1).max(0) as f32;
                val += val * self.defaults.max_torpor_increase_per_base_level * extra_base;
            }

            // 4. Tamed bonuses + tamed level-up points (0x0056d675..0x0056dd20)
            if self.is_tamed && self.allow_level_ups {
                let add_server_mult =
                    StatMultipliers::non_zero_or_one(multipliers.dino_tamed_add[i]);
                let aff_server_mult =
                    StatMultipliers::non_zero_or_one(multipliers.dino_tamed_affinity[i]);

                if stat == Stat::Health {
                    val *= self.defaults.tamed_base_health_multiplier
                        * self.defaults.extra_tamed_base_health_multiplier;
                }

                // Taming additive bonus (only scaled by PerLevelStatsMultiplier_DinoTamed_Add when > 0)
                let ta = self.defaults.taming_max_stat_additions[i];
                let effective_add_mult = if ta > 0.0 { add_server_mult } else { 1.0 };
                val += ta * effective_add_mult;

                // Taming multiplicative affinity bonus (only when TamingMaxStatMultipliers[i] > 0)
                let tm = self.defaults.taming_max_stat_multipliers[i];
                if tm > 0.0 {
                    let te = self.taming_effectiveness();
                    if stat.is_display_as_percent() {
                        val += (1.0 + val) * aff_server_mult * tm * te;
                    } else {
                        val *= 1.0 + tm * te * aff_server_mult;
                    }
                }

                // Snapshot BaseLevelMaxStatusValues before tamed level-ups (0x0056dadf..0x0056dae8)
                self.base_level_max_values[i] = val;

                let tamed_server_mult =
                    StatMultipliers::non_zero_or_one(multipliers.dino_tamed[i]);
                let extra_hp = if stat == Stat::Health {
                    self.defaults.extra_tamed_health_multiplier
                } else {
                    1.0
                };
                let tamed_gain = if self.defaults.max_gained_is_percent[i] {
                    (self.defaults.amount_gained_per_level_tamed[i] * extra_hp)
                        * (self.base_level_max_values[i] + pct_bias)
                } else {
                    self.defaults.amount_gained_per_level_tamed[i] * extra_hp
                };
                val += (self.tamed_points[i] as f32) * tamed_gain * tamed_server_mult;
            } else {
                self.base_level_max_values[i] = val;
            }
        } else {
            // Player branch (0x0056dd25..0x0056df1d)
            val = self.base_level_max_values[i];
            let player_mult = StatMultipliers::non_zero_or_one(multipliers.player[i]);
            let gain = if self.defaults.max_gained_is_percent[i] {
                (self.base_level_max_values[i] + pct_bias)
                    * self.defaults.amount_gained_per_level[i]
            } else {
                self.defaults.amount_gained_per_level[i]
            };
            val += (self.wild_points[i] as f32) * gain * player_mult;
        }

        // Extra rescale factor (0x0056df88..0x0056e014)
        if extra_scale != 1.0 {
            if stat.is_display_as_percent() {
                val += (extra_scale - 1.0) * (1.0 + val);
            } else {
                val *= extra_scale;
            }
        }

        self.max_values[i] = val;

        // Clamp current value (0x0056e056..0x0056e107): never clamp Weight (index 7),
        // always sync percent stats to max.
        if stat != Stat::Weight
            && (self.current_values[i] > val || stat.is_display_as_percent())
        {
            self.current_values[i] = val;
        }
    }

    pub fn rescale_all_max_stats(&mut self, multipliers: &StatMultipliers) {
        for stat in Stat::ALL {
            self.rescale_max_stat(stat, 1.0, multipliers);
        }
    }

    /// Sets every stat except Weight and Torpidity to its max (Torpidity starts at 0, Weight at 0).
    pub fn set_all_stats_to_max(&mut self) {
        for stat in Stat::ALL {
            let i = stat.index();
            self.current_values[i] = match stat {
                Stat::Torpidity | Stat::Weight => 0.0,
                _ => self.max_values[i],
            };
        }
    }

    /// Adds XP (clamped to ramp max) and returns `(actual_added, newly_unlocked_levels)`.
    pub fn add_experience(&mut self, amount: f32, ramp: &XpRamp) -> (f32, u16) {
        if amount <= 0.0 || !self.allow_level_ups {
            return (0.0, 0);
        }
        let before_levels = ramp.extra_levels_for_xp(self.experience_points);
        let cap = ramp.max_xp();
        let next_xp = (self.experience_points + amount).min(cap);
        let added = next_xp - self.experience_points;
        self.experience_points = next_xp;
        let after_levels = ramp.extra_levels_for_xp(self.experience_points);
        (added, after_levels.saturating_sub(before_levels))
    }

    /// Unspent level-up points available given current XP and spent `extra_character_level`.
    pub fn available_level_ups(&self, ramp: &XpRamp) -> u16 {
        ramp.extra_levels_for_xp(self.experience_points)
            .saturating_sub(self.extra_character_level)
    }

    /// Spends one earned level-up point on `stat`, rescaling its max and updating current value.
    pub fn apply_level_up(
        &mut self,
        stat: Stat,
        ramp: &XpRamp,
        multipliers: &StatMultipliers,
    ) -> bool {
        let i = stat.index();
        if !self.allow_level_ups
            || !self.defaults.can_level_up[i]
            || self.available_level_ups(ramp) == 0
        {
            return false;
        }
        let old_max = self.max_values[i];
        if self.defaults.is_dino {
            if self.tamed_points[i] == u8::MAX {
                return false;
            }
            self.tamed_points[i] += 1;
        } else {
            if self.wild_points[i] == u8::MAX {
                return false;
            }
            self.wild_points[i] += 1;
        }
        self.extra_character_level += 1;
        self.rescale_max_stat(stat, 1.0, multipliers);
        let delta = (self.max_values[i] - old_max).max(0.0);
        if stat != Stat::Weight && stat != Stat::Torpidity && !stat.is_display_as_percent() {
            self.current_values[i] = (self.current_values[i] + delta).min(self.max_values[i]);
        }
        true
    }

    /// Modifies a current status value (clamped to `[0, max]` except Temperature & Weight).
    /// Returns the actual applied delta.
    pub fn modify_stat(&mut self, stat: Stat, delta: f32, world_time: f64) -> f32 {
        let i = stat.index();
        if self.infinite_stats && delta < 0.0 && stat != Stat::Torpidity {
            return 0.0;
        }
        let prev = self.current_values[i];
        let next = if stat == Stat::Temperature {
            prev + delta
        } else if stat == Stat::Weight {
            (prev + delta).max(0.0)
        } else {
            (prev + delta).clamp(0.0, self.max_values[i].max(0.0))
        };
        self.current_values[i] = next;
        let actual = next - prev;
        if actual < 0.0 {
            self.last_decreased_times[i] = world_time;
            if next <= 0.0 {
                self.last_depleted_times[i] = world_time;
            }
        }
        actual
    }

    /// Computes movement speed modifier matching `UPrimalCharacterStatusComponent::GetMovementSpeedModifier`
    /// (`0x0057ac90`): base speed stat, encumbrance curve, injured/winded penalties, and swim oxygen bonus.
    pub fn movement_speed_modifier(&self, is_swimming: bool) -> f32 {
        let mut speed = self.display_max(Stat::SpeedMultiplier).max(0.0);

        // Encumbrance (weight >= 85% slows down linearly/power to 0 at >= 100%)
        if !self.infinite_weight {
            let max_w = self.max_values[Stat::Weight.index()];
            if max_w > 0.0 {
                let frac = self.current_values[Stat::Weight.index()] / max_w;
                if frac >= 1.0 {
                    return 0.0;
                } else if frac > 0.85 {
                    let t = ((1.0 - frac) / 0.15).clamp(0.0, 1.0);
                    speed *= t.powf(self.defaults.weight_speed_decrease_power.max(0.01));
                }
            }
        }

        if self.flags.winded {
            speed *= self.defaults.winded_speed_modifier;
        }
        if self.flags.injured {
            speed *= self.defaults.injured_speed_modifier;
        }

        // Swim oxygen speed bonus (0x0057b1c4..0x0057b2b5)
        if is_swimming && self.defaults.can_suffocate && self.defaults.default_max_oxygen > 0.0 {
            let extra_o2 =
                (self.max_values[Stat::Oxygen.index()] / self.defaults.default_max_oxygen - 1.0)
                    .max(0.0);
            let swim_mult = 1.0 + self.defaults.extra_oxygen_speed_stat_mult * extra_o2;
            let eff = if self.defaults.is_dino {
                1.0 + (swim_mult - 1.0) * self.defaults.tamed_land_dino_swim_effectiveness
            } else {
                swim_mult
            };
            speed *= eff;
        }

        speed
    }

    /// Computes jump Z velocity modifier under encumbrance (`WeightJumpDecreasePower` +0x0770).
    pub fn jump_z_modifier(&self) -> f32 {
        if self.infinite_weight {
            return 1.0;
        }
        let max_w = self.max_values[Stat::Weight.index()];
        if max_w <= 0.0 {
            return 1.0;
        }
        let frac = self.current_values[Stat::Weight.index()] / max_w;
        if frac >= 1.0 {
            0.0
        } else if frac > 0.85 {
            let t = ((1.0 - frac) / 0.15).clamp(0.0, 1.0);
            t.powf(self.defaults.weight_jump_decrease_power.max(0.01))
        } else {
            1.0
        }
    }

    /// Consumes jump stamina (`OnJumped`). Returns `false` if not enough stamina.
    pub fn consume_jump_stamina(&mut self, world_time: f64) -> bool {
        let cost = self.defaults.jump_stamina_cost;
        if cost <= 0.0 || self.infinite_stats {
            return true;
        }
        if self.current_values[Stat::Stamina.index()] < cost {
            return false;
        }
        self.modify_stat(Stat::Stamina, -cost, world_time);
        true
    }

    /// Advances all 12 status values, temperature insulation, encumbrance, unconsciousness,
    /// oxygen, starvation/dehydration, and regeneration for `dt` seconds.
    pub fn tick_status(&mut self, dt: f32, input: &StatusTickInput) -> StatusTickResult {
        let mut res = StatusTickResult::default();
        if dt <= 0.0 {
            res.effective_temperature_c = self.current_values[Stat::Temperature.index()];
            res.movement_speed_modifier = self.movement_speed_modifier(input.is_swimming);
            res.jump_z_modifier = self.jump_z_modifier();
            return res;
        }

        // 1. Update carried weight and encumbrance flags
        self.current_values[Stat::Weight.index()] = input.inventory_weight.max(0.0);
        let max_w = self.max_values[Stat::Weight.index()];
        let weight_frac = if !self.infinite_weight && max_w > 0.0 {
            self.current_values[Stat::Weight.index()] / max_w
        } else {
            0.0
        };
        self.flags.encumbered = weight_frac > 0.85;
        self.flags.immobile = weight_frac >= 1.0;

        // 2. Refresh insulation & effective temperature (0x0056e190)
        // Fortitude adds +4.5 hypo and +4.5 hyper insulation per point in ASE.
        let fort = self.current_values[Stat::TemperatureFortitude.index()].max(0.0);
        let fort_insul = fort * 4.5;
        self.hypo_insulation = scale_insulation(
            self.defaults.default_hypo_insulation,
            input.world_hypo_pos_scale,
            input.world_hypo_neg_scale,
        ) + input.armor_hypo_insulation
            + input.buff_hypo_insulation
            + fort_insul;
        self.hyper_insulation = scale_insulation(
            self.defaults.default_hyper_insulation,
            input.world_hyper_pos_scale,
            input.world_hyper_neg_scale,
        ) + input.armor_hyper_insulation
            + input.buff_hyper_insulation
            + fort_insul;

        // Effective temperature pulls ambient toward comfort range [hypo_thresh, hyper_thresh]
        // by insulation * 0.06 degrees C per insulation point (ASE insulation scaling).
        let eff_temp = if input.ambient_temperature_c < self.defaults.hypothermia_threshold {
            (input.ambient_temperature_c + self.hypo_insulation * 0.06)
                .min(self.defaults.hypothermia_threshold)
        } else if input.ambient_temperature_c > self.defaults.hyperthermia_threshold {
            (input.ambient_temperature_c - self.hyper_insulation * 0.06)
                .max(self.defaults.hyperthermia_threshold)
        } else {
            input.ambient_temperature_c
        };
        self.current_values[Stat::Temperature.index()] = eff_temp;
        res.effective_temperature_c = eff_temp;

        self.flags.hypothermic = !self.defaults.dont_use_value[Stat::Temperature.index()]
            && eff_temp < self.defaults.hypothermia_threshold;
        self.flags.hyperthermic = !self.defaults.dont_use_value[Stat::Temperature.index()]
            && eff_temp > self.defaults.hyperthermia_threshold;

        // 3. Stamina drain vs recovery
        let stam_idx = Stat::Stamina.index();
        let stam_drain = if input.is_swimming && input.is_moving {
            self.defaults.swimming_stamina_drain
        } else if input.is_running && input.is_moving {
            self.defaults.running_stamina_drain
        } else if input.is_moving {
            self.defaults.walking_stamina_drain
        } else {
            0.0
        } * input.buff_stamina_drain_mult;

        if stam_drain > 0.0 {
            self.modify_stat(Stat::Stamina, -stam_drain * dt, input.world_time);
        } else if self.can_recover(Stat::Stamina, input.world_time) {
            let mut rate = self.recovery_rate_for(Stat::Stamina);
            if input.is_moving {
                rate *= self.defaults.moving_stamina_recovery_mult;
            }
            if rate > 0.0 {
                self.modify_stat(Stat::Stamina, rate * dt, input.world_time);
            }
        }
        self.flags.winded = self.current_values[stam_idx] <= 0.0
            || (self.flags.winded
                && self.current_values[stam_idx] < self.max_values[stam_idx] * 0.25);

        // 4. Oxygen drain / recovery & suffocation
        if self.defaults.can_suffocate {
            if input.is_submerged {
                self.modify_stat(
                    Stat::Oxygen,
                    -self.defaults.oxygen_drain_rate * input.buff_oxygen_drain_mult * dt,
                    input.world_time,
                );
            } else {
                self.modify_stat(Stat::Oxygen, self.defaults.oxygen_gain_rate * dt, input.world_time);
            }
            self.flags.suffocating =
                input.is_submerged && self.current_values[Stat::Oxygen.index()] <= 0.0;
            if self.flags.suffocating {
                let hp_loss =
                    self.max_values[Stat::Health.index()] * self.defaults.suffocation_hp_pct_drain * dt;
                self.modify_stat(Stat::Health, -hp_loss, input.world_time);
            }
        }

        // 5. Food & Water passive drain + starvation / dehydration penalties
        if !self.defaults.dont_use_value[Stat::Food.index()] {
            let food_delta = self.recovery_rate_for(Stat::Food) * input.buff_food_consumption_mult * dt;
            if food_delta != 0.0 {
                self.modify_stat(Stat::Food, food_delta, input.world_time);
            }
            self.flags.starving = self.current_values[Stat::Food.index()] <= 0.0;
            if self.flags.starving {
                self.modify_stat(Stat::Health, -self.defaults.starvation_hp_drain * dt, input.world_time);
                if self.defaults.starvation_torpor_rate > 0.0 {
                    self.modify_stat(
                        Stat::Torpidity,
                        self.defaults.starvation_torpor_rate * dt,
                        input.world_time,
                    );
                }
            }
        }

        if !self.defaults.dont_use_value[Stat::Water.index()] {
            let water_delta =
                self.recovery_rate_for(Stat::Water) * input.buff_water_consumption_mult * dt;
            if water_delta != 0.0 {
                self.modify_stat(Stat::Water, water_delta, input.world_time);
            }
            self.flags.dehydrated = self.current_values[Stat::Water.index()] <= 0.0;
            if self.flags.dehydrated {
                self.modify_stat(
                    Stat::Health,
                    -self.defaults.dehydration_hp_drain * dt,
                    input.world_time,
                );
                if self.defaults.dehydration_torpor_rate > 0.0 {
                    self.modify_stat(
                        Stat::Torpidity,
                        self.defaults.dehydration_torpor_rate * dt,
                        input.world_time,
                    );
                }
            }
        }

        // 6. Temperature HP drain (hypo / hyperthermia)
        if self.flags.hypothermic {
            let deg = (self.defaults.hypothermia_threshold - eff_temp).max(0.0);
            let drain = self.defaults.hypo_hp_drain_base + self.defaults.hypo_hp_drain_per_degree * deg;
            self.modify_stat(Stat::Health, -drain * dt, input.world_time);
        } else if self.flags.hyperthermic {
            let deg = (eff_temp - self.defaults.hyperthermia_threshold).max(0.0);
            let drain =
                self.defaults.hyper_hp_drain_base + self.defaults.hyper_hp_drain_per_degree * deg;
            self.modify_stat(Stat::Health, -drain * dt, input.world_time);
        }

        // 7. Natural Health regeneration (only when not starving/dehydrated/suffocating)
        if !self.flags.starving
            && !self.flags.dehydrated
            && !self.flags.suffocating
            && self.can_recover(Stat::Health, input.world_time)
        {
            let hp_rate = self.recovery_rate_for(Stat::Health);
            if hp_rate > 0.0 {
                self.modify_stat(Stat::Health, hp_rate * dt, input.world_time);
            }
        }

        // 8. Buff per-second status deltas
        for stat in Stat::ALL {
            let d = input.buff_status_deltas_per_sec[stat.index()];
            if d != 0.0 {
                self.modify_stat(stat, d * dt, input.world_time);
            }
        }

        // 9. Torpor decay & unconsciousness transitions
        let was_unconscious = self.flags.unconscious;
        let max_torp = self.max_values[Stat::Torpidity.index()];
        let ko_threshold = if self.defaults.is_dino {
            max_torp
        } else {
            // Players fall unconscious at 50 torpor (25% of 200 max) in ASE.
            (max_torp * 0.25).min(50.0)
        };
        if !was_unconscious && self.current_values[Stat::Torpidity.index()] >= ko_threshold && ko_threshold > 0.0 {
            self.flags.unconscious = true;
            res.fell_unconscious = true;
        }
        let mut torp_rate = self.recovery_rate_for(Stat::Torpidity);
        if self.flags.unconscious {
            torp_rate *= self.defaults.knocked_out_torpor_recovery_mult;
        }
        if torp_rate < 0.0 && fort > 0.0 {
            torp_rate *= 1.0 + fort * self.defaults.fortitude_torpor_decrease_mult;
        }
        if torp_rate != 0.0 {
            self.modify_stat(Stat::Torpidity, torp_rate * dt, input.world_time);
        }
        let wake_threshold = max_torp * self.defaults.torpor_exit_percent_threshold;
        if self.flags.unconscious && self.current_values[Stat::Torpidity.index()] <= wake_threshold {
            self.flags.unconscious = false;
            res.woke_up = true;
        }

        // 10. Injured & death check
        let max_hp = self.max_values[Stat::Health.index()];
        let cur_hp = self.current_values[Stat::Health.index()];
        self.flags.injured = max_hp > 0.0 && cur_hp < max_hp * 0.25;
        res.died = cur_hp <= 0.0;
        res.movement_speed_modifier = self.movement_speed_modifier(input.is_swimming);
        res.jump_z_modifier = self.jump_z_modifier();
        res
    }

    #[inline]
    fn can_recover(&self, stat: Stat, world_time: f64) -> bool {
        let i = stat.index();
        let dec_delay = self.defaults.time_to_recover_after_decrease[i] as f64;
        let dep_delay = self.defaults.time_to_recover_after_depletion[i] as f64;
        (world_time - self.last_decreased_times[i]) >= dec_delay
            && (world_time - self.last_depleted_times[i]) >= dep_delay
    }

    #[inline]
    fn recovery_rate_for(&self, stat: Stat) -> f32 {
        let i = stat.index();
        let r = self.defaults.recovery_rate[i];
        if self.defaults.recovery_rate_is_percent[i] {
            r * self.max_values[i]
        } else {
            r
        }
    }
}

/// Computes tribe-shared XP (`UPrimalGameData::TribeXPSharePercent`, default `0.5`).
#[inline]
pub fn tribe_shared_xp(earned_xp: f32, tribe_xp_share_percent: f32) -> f32 {
    (earned_xp * tribe_xp_share_percent.clamp(0.0, 1.0)).max(0.0)
}
