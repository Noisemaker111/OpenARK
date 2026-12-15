//! Combat, armor mitigation, torpor, taming, and breeding (`APrimalCharacter::AdjustDamage`,
//! `APrimalCharacter::TakeDamage`, `APrimalDinoCharacter::AdjustDamage`,
//! `APrimalDinoCharacter::TakeDamage`, taming & breeding).
//!
//! Audited 1:1 against decompiled `ShooterGameServer.exe` C++ source:
//! - `APrimalCharacter::AdjustDamage` (`0x1404b9f40`: point/general armor mitigation before
//!   `BoneDamageAdjusters`, `ConsumeArmorDurability` on pre-bone blocked damage)
//! - `APrimalCharacter::TakeDamage` (`0x1404bc940`)
//! - `APrimalDinoCharacter::AdjustDamage` (`0x1406962f0`: mate boost, dino resistance, rider imprint)
//! - `APrimalDinoCharacter::TakeDamage` (`0x14060b830`: KO damage taming ineffectiveness, waking tame reset)
//! - `UPrimalCharacterStatusComponent::GetMeleeDamageModifier` (`0x14057a740`)
//! - `UPrimalCharacterStatusComponent::AdjustStatusValueModification` (`0x14056a6b0`: `1.33` fortitude factor)
//! - `APrimalDinoCharacter::GetAffinityIncreaseForFoodItem` (`0x140632850`: `* 4.0` stock base rate)
//! - `APrimalDinoCharacter::ServerTamedTick` / feeding (`TameIneffectivenessByAffinity / affinity_gain`)
//! - `UPrimalCharacterStatusComponent::GetDinoFoodConsumptionRateMultiplier` (`0x14056b8b0`)
//! - `APrimalDinoCharacter::ServerUpdateBabyAge` (`0x1406c7c70`)
//! - `APrimalDinoCharacter::ServerUpdateGestation` (`0x1406c8ef0`)
//! - `APrimalDinoCharacter::IncrementImprintingQuality` (`0x1406d2740`)
//! - `APrimalDinoCharacter::GetBabyCuddleInterval` (`0x1406d2380`)

use crate::status::{CharacterStatus, Stat, StatMultipliers};

/// Global armor constants matching `UPrimalGameData` (`+0x0c28`..`+0x0c34`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmorConfig {
    /// `GlobalGeneralArmorRatingMultiplier` (+0x0c34). Standard ASE: `1.0` for player armor, `4.0` for dino saddles.
    pub player_armor_rating_mult: f32,
    /// Saddle armor coefficient (`100 / (100 + 4 * saddle_armor)` on standard ASE).
    pub saddle_armor_rating_mult: f32,
    /// `GlobalGeneralArmorDegradationMultiplier` (+0x0c28). Standard ASE: `0.25`.
    pub global_armor_degradation_mult: f32,
}

impl Default for ArmorConfig {
    fn default() -> Self {
        Self {
            player_armor_rating_mult: 1.0,
            saddle_armor_rating_mult: 4.0,
            global_armor_degradation_mult: 0.25,
        }
    }
}

/// Damage type parameters matching `UDamageType` and `UShooterDamageType`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DamageTypeConfig {
    /// `UDamageType::GeneralDamageArmorEffectiveness` (+0x0040), default `1.0`.
    pub general_armor_effectiveness: f32,
    /// `UDamageType::PointDamageArmorEffectiveness` (+0x003c), default `1.0`.
    pub point_armor_effectiveness: f32,
    /// `UDamageType::ArmorDurabilityDegradationMultiplier` (+0x0044), default `1.0`.
    pub armor_durability_degradation_mult: f32,
    /// `UShooterDamageType::DamageTorpidityIncreaseMultiplier` (+0x0058).
    /// E.g., `2.0` for tranq arrow instant torpor, `0.0` for pure lethal damage.
    pub damage_torpidity_mult: f32,
    /// Extra torpor applied over time as a multiple of damage dealt (e.g., `2.5` over 4s for tranq arrow).
    pub torpor_over_time_mult: f32,
    /// Duration of over-time torpor in seconds (e.g., `4.0` for tranq arrow, `5.0` for tranq dart).
    pub torpor_over_time_secs: f32,
    /// `UShooterDamageType::bIsMeleeDamage` (+0x0098 bit 0).
    pub is_melee: bool,
    /// `UDamageType::bAllowPerBoneDamageAdjustment` (+0x0028 bit 1).
    pub allow_bone_multiplier: bool,
}

impl Default for DamageTypeConfig {
    fn default() -> Self {
        Self {
            general_armor_effectiveness: 1.0,
            point_armor_effectiveness: 1.0,
            armor_durability_degradation_mult: 1.0,
            damage_torpidity_mult: 0.0,
            torpor_over_time_mult: 0.0,
            torpor_over_time_secs: 0.0,
            is_melee: false,
            allow_bone_multiplier: true,
        }
    }
}

impl DamageTypeConfig {
    /// Standard ASE tranquilizer arrow (`DmgType_Projectile_WithImpactFX_Tranq`).
    pub const fn tranq_arrow() -> Self {
        Self {
            general_armor_effectiveness: 1.0,
            point_armor_effectiveness: 1.0,
            armor_durability_degradation_mult: 0.5,
            damage_torpidity_mult: 2.0,
            torpor_over_time_mult: 2.5,
            torpor_over_time_secs: 4.0,
            is_melee: false,
            allow_bone_multiplier: true,
        }
    }

    /// Standard ASE tranquilizer dart (longneck rifle).
    pub const fn tranq_dart() -> Self {
        Self {
            general_armor_effectiveness: 1.0,
            point_armor_effectiveness: 1.0,
            armor_durability_degradation_mult: 0.5,
            damage_torpidity_mult: 6.0,
            torpor_over_time_mult: 2.5,
            torpor_over_time_secs: 5.0,
            is_melee: false,
            allow_bone_multiplier: true,
        }
    }
}

/// Exact ASE armor mitigation multiplier from `APrimalCharacter::AdjustDamage` (`0x004bc214..0x004bc260`):
/// `1.0 / (1.0 + (armor * rating_mult / 100.0) * effectiveness) == 100.0 / (100.0 + armor * coeff)`.
#[inline]
pub fn armor_damage_multiplier(armor: f32, armor_rating_mult: f32, armor_effectiveness: f32) -> f32 {
    if armor <= 0.0 || armor_rating_mult <= 0.0 || armor_effectiveness <= 0.0 {
        return 1.0;
    }
    let denom = 1.0 + ((armor * armor_rating_mult) / 100.0) * armor_effectiveness;
    1.0 / denom
}

/// Parameters for one combat hit resolution.
#[derive(Clone, Copy, Debug)]
pub struct DamageInput {
    pub base_damage: f32,
    pub attacker_melee_display: f32,
    pub attacker_buff_damage_mult: f32,
    pub attacker_rider_imprint_quality: f32,
    /// `APrimalDinoCharacter::bHasMateBoost` (`APrimalDinoCharacter::DealDamage` `0x140613700`: outgoing `MateBoostDamageGiveMultiplier = 1.33`).
    pub attacker_mate_boosted: bool,
    pub victim_is_dino: bool,
    pub victim_armor: f32,
    pub victim_buff_receive_mult: f32,
    pub victim_rider_imprint_quality: f32,
    /// `APrimalDinoCharacter::bHasMateBoost` (`0x1406962f0`: incoming `MateBoostDamageReceiveMultiplier = 0.67`).
    pub victim_mate_boosted: bool,
    pub victim_resistance_mult: f32,
    /// Bone hit multiplier (`FBoneDamageAdjuster`, e.g., `3.0` headshot, `1.0` body, `0.25` shell).
    pub bone_multiplier: f32,
    /// `APrimalCharacter::GetDamageTorpidityIncreaseMultiplierScale` (default `1.0`).
    pub victim_torpor_scale: f32,
    /// When `true`, uses `PointDamageArmorEffectiveness` (`0x1404bb900`); when `false`, `GeneralDamageArmorEffectiveness`.
    pub is_point_damage: bool,
    pub damage_type: DamageTypeConfig,
}

impl Default for DamageInput {
    fn default() -> Self {
        Self {
            base_damage: 0.0,
            attacker_melee_display: 1.0,
            attacker_buff_damage_mult: 1.0,
            attacker_rider_imprint_quality: 0.0,
            attacker_mate_boosted: false,
            victim_is_dino: false,
            victim_armor: 0.0,
            victim_buff_receive_mult: 1.0,
            victim_rider_imprint_quality: 0.0,
            victim_mate_boosted: false,
            victim_resistance_mult: 1.0,
            bone_multiplier: 1.0,
            victim_torpor_scale: 1.0,
            is_point_damage: false,
            damage_type: DamageTypeConfig::default(),
        }
    }
}

/// Result of resolving one combat hit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DamageResult {
    /// Damage before armor mitigation (after melee, bone, imprint, and buff scaling).
    pub pre_armor_damage: f32,
    /// Final HP damage applied to the victim.
    pub final_damage: f32,
    /// Armor durability lost across equipped armor / saddle (`ConsumeArmorDurability`).
    pub armor_durability_loss: f32,
    /// Immediate torpor applied to the victim.
    pub instant_torpor: f32,
    /// Over-time torpor total to apply over `damage_type.torpor_over_time_secs`.
    pub over_time_torpor: f32,
}

/// Resolves combat damage, armor mitigation, armor durability loss, and torpor matching
/// `APrimalCharacter::AdjustDamage` (`0x1404b9f40`), `APrimalDinoCharacter::AdjustDamage` (`0x1406962f0`),
/// and `UPrimalCharacterStatusComponent::AdjustStatusValueModification` (`0x14056a6b0`).
pub fn resolve_damage(
    input: &DamageInput,
    victim_fortitude: f32,
    victim_fortitude_torpor_resistance: f32,
    armor_cfg: &ArmorConfig,
) -> DamageResult {
    if input.base_damage <= 0.0 {
        return DamageResult::default();
    }

    let mut dmg = input.base_damage;
    if input.damage_type.is_melee {
        dmg *= input.attacker_melee_display.max(0.0);
    }
    // Mate boost outgoing (`MateBoostDamageGiveMultiplier = 1.33`, `APrimalDinoCharacter::DealDamage` `0x140613700`).
    if input.attacker_mate_boosted {
        dmg *= 1.33;
    }
    // Rider imprint outgoing damage bonus (`RiderMaxImprintingQualityDamageMultiplier = 1.3`, `0x14057a740`).
    let atk_imprint = input.attacker_rider_imprint_quality.clamp(0.0, 1.0);
    dmg *= (1.0 - atk_imprint) + atk_imprint * 1.3;
    dmg *= input.attacker_buff_damage_mult.max(0.0);

    // Victim mate boost incoming (`MateBoostDamageReceiveMultiplier = 0.67`, `0x1406962f0`).
    if input.victim_mate_boosted {
        dmg *= 0.67;
    }
    // Victim rider imprint damage reduction (`RiderMaxImprintingQualityDamageReduction = 0.7`, `0x1406962f0`).
    let vic_imprint = input.victim_rider_imprint_quality.clamp(0.0, 1.0);
    dmg *= (1.0 - vic_imprint) + vic_imprint * 0.7;
    dmg *= input.victim_buff_receive_mult.max(0.0);
    if input.victim_resistance_mult > 0.0 {
        dmg /= input.victim_resistance_mult;
    }

    // Exact C++ order (`APrimalCharacter::AdjustDamage` 0x1404b9f40, lines 1346-1495):
    // 1. Armor mitigation & `ConsumeArmorDurability` run BEFORE `BoneDamageAdjusters`!
    let pre_armor_before_bone = dmg;
    let rating_mult = if input.victim_is_dino {
        armor_cfg.saddle_armor_rating_mult
    } else {
        armor_cfg.player_armor_rating_mult
    };
    let armor_eff = if input.is_point_damage {
        input.damage_type.point_armor_effectiveness
    } else {
        input.damage_type.general_armor_effectiveness
    };
    let mit = armor_damage_multiplier(input.victim_armor, rating_mult, armor_eff);
    let post_armor_before_bone = pre_armor_before_bone * mit;
    let blocked = (pre_armor_before_bone - post_armor_before_bone).max(0.0);
    let armor_durability_loss = blocked
        * input.damage_type.armor_durability_degradation_mult
        * armor_cfg.global_armor_degradation_mult;

    // 2. `BoneDamageAdjusters` multiply damage AFTER armor mitigation & durability loss.
    let bone_mult = if input.damage_type.allow_bone_multiplier {
        input.bone_multiplier.max(0.0)
    } else {
        1.0
    };
    let pre_armor = pre_armor_before_bone * bone_mult;
    let final_damage = post_armor_before_bone * bone_mult;

    // Exact Fortitude torpor resistance (`AdjustStatusValueModification` 0x14056a6b0):
    // 1.0 / (FortitudeTorpidityIncreaseResistance * 1.33 * max(Fortitude, 0.0) + 1.0)
    let fort_div =
        1.0 + victim_fortitude_torpor_resistance.max(0.0) * 1.33 * victim_fortitude.max(0.0);
    let torp_base = final_damage * input.victim_torpor_scale / fort_div;
    let instant_torpor = torp_base * input.damage_type.damage_torpidity_mult.max(0.0);
    let over_time_torpor = torp_base * input.damage_type.torpor_over_time_mult.max(0.0);

    DamageResult {
        pre_armor_damage: pre_armor,
        final_damage,
        armor_durability_loss,
        instant_torpor,
        over_time_torpor,
    }
}

/// Applies resolved damage + instant torpor directly to a `CharacterStatus`.
pub fn apply_damage_to_status(
    status: &mut CharacterStatus,
    input: &DamageInput,
    armor_cfg: &ArmorConfig,
    world_time: f64,
) -> DamageResult {
    let fort = status.current_values[Stat::TemperatureFortitude.index()].max(0.0);
    let fort_res = status.defaults.fortitude_torpor_increase_resistance;
    let result = resolve_damage(input, fort, fort_res, armor_cfg);
    if result.final_damage > 0.0 {
        status.modify_stat(Stat::Health, -result.final_damage, world_time);
    }
    if result.instant_torpor > 0.0 {
        let mut torp = result.instant_torpor;
        if status.flags.starving {
            torp *= status.defaults.starvation_torpor_mult;
        }
        if status.flags.dehydrated {
            torp *= status.defaults.dehydration_torpor_mult;
        }
        if status.flags.injured {
            torp *= status.defaults.injured_torpor_mult;
        }
        status.modify_stat(Stat::Torpidity, torp, world_time);
        let max_torp = status.max_values[Stat::Torpidity.index()];
        let ko = if status.defaults.is_dino {
            max_torp
        } else {
            (max_torp * 0.25).min(50.0) + (fort * 0.5).clamp(0.0, 199.0)
        };
        if ko > 0.0 && status.current_values[Stat::Torpidity.index()] >= ko {
            status.flags.unconscious = true;
        }
    }
    result
}

/// One food preference entry from `UDinoSettingsComponent::FoodEffectivenessMultipliers`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TamingFoodPreference {
    /// Food restored to the dino per item eaten (`UPrimalItem::GetUseItemAddCharacterStatusValue(Food)`).
    pub food_value: f32,
    /// `FoodEffectivenessMultiplier` (e.g., `1.0` raw meat, `3.0` prime meat, `5.0` exceptional kibble).
    pub food_effectiveness_mult: f32,
    /// `AffinityOverride` (if non-zero, replaces `food_value * food_effectiveness_mult`; verified at `0x006328da`).
    pub affinity_override: f32,
    /// `UPrimalItem` taming affinity multiplier (`+0x944` in `GetAffinityIncreaseForFoodItem`).
    pub item_affinity_mult: f32,
    /// Optional extra food multiplier (if `> 0`, multiplies affinity).
    pub extra_food_mult: f32,
}

impl TamingFoodPreference {
    pub const fn standard(food_value: f32, food_effectiveness_mult: f32, affinity_override: f32) -> Self {
        Self {
            food_value,
            food_effectiveness_mult,
            affinity_override,
            item_affinity_mult: 1.0,
            extra_food_mult: 1.0,
        }
    }
}

/// Exact `APrimalDinoCharacter::GetAffinityIncreaseForFoodItem` (`0x140632850`).
///
/// Stock v361.7 multiplies by `TamingSpeedMultiplier * 4.0` (callers pass `base_tame_rate = 4.0`
/// for stock official rate, or `1.0` for raw unscaled affinity).
#[inline]
pub fn affinity_increase_for_food(
    pref: &TamingFoodPreference,
    taming_speed_mult: f32,
    base_tame_rate: f32,
) -> f32 {
    let mut aff = if pref.affinity_override != 0.0 {
        pref.affinity_override * pref.item_affinity_mult
    } else {
        pref.food_value * pref.food_effectiveness_mult * pref.item_affinity_mult
    };
    if pref.extra_food_mult > 0.0 && pref.extra_food_mult != 1.0 {
        aff = aff * pref.extra_food_mult * pref.item_affinity_mult;
    }
    aff * taming_speed_mult * base_tame_rate
}

/// Species taming configuration matching `APrimalDinoCharacter` taming fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TamingConfig {
    /// `RequiredTameAffinity`
    pub required_tame_affinity: f32,
    /// `RequiredTameAffinityPerBaseLevel`
    pub required_tame_affinity_per_base_level: f32,
    /// `TameIneffectivenessByAffinity` (`APrimalDinoCharacter::APrimalDinoCharacter` `0x1405ce5a0` CDO default `20.0`) — divided by affinity gained per bite.
    pub tame_ineffectiveness_by_affinity: f32,
    /// `TamingIneffectivenessModifierIncreaseByDamagePercent` — multiplier for `(raw_damage / max_health)`.
    pub damage_ineffectiveness_mult: f32,
    /// `MaxTamingEffectivenessBaseLevelMultiplier` (+0x07d0), standard ASE `0.5`.
    pub max_te_base_level_mult: f32,
    /// Whether this dino uses passive (waking) taming instead of knockout taming.
    pub is_waking_tame: bool,
}

impl TamingConfig {
    /// Standard ASE Rex taming parameters (`TameIneffectivenessByAffinity = 20.0` per C++ CDO).
    pub const fn rex() -> Self {
        Self {
            required_tame_affinity: 1500.0,
            required_tame_affinity_per_base_level: 75.0,
            tame_ineffectiveness_by_affinity: 20.0,
            damage_ineffectiveness_mult: 8.0,
            max_te_base_level_mult: 0.5,
            is_waking_tame: false,
        }
    }

    #[inline]
    pub fn total_required_affinity(&self, base_level: i32) -> f32 {
        self.required_tame_affinity
            + self.required_tame_affinity_per_base_level * (base_level.max(1) as f32)
    }
}

/// Active taming state for one wild dino.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TamingState {
    pub config: TamingConfig,
    pub base_level: i32,
    pub current_affinity: f32,
    /// `TamedIneffectivenessModifier` (+0x0150) — grows on each bite and on damage.
    pub ineffectiveness_modifier: f32,
    pub ineffectiveness_multiplier: f32,
    pub tamed: bool,
}

impl TamingState {
    pub const fn new(config: TamingConfig, base_level: i32, ineffectiveness_multiplier: f32) -> Self {
        Self {
            config,
            base_level,
            current_affinity: 0.0,
            ineffectiveness_modifier: 0.0,
            ineffectiveness_multiplier,
            tamed: false,
        }
    }

    #[inline]
    pub fn required_affinity(&self) -> f32 {
        self.config.total_required_affinity(self.base_level)
    }

    #[inline]
    pub fn progress(&self) -> f32 {
        let req = self.required_affinity();
        if req <= 0.0 {
            1.0
        } else {
            (self.current_affinity / req).clamp(0.0, 1.0)
        }
    }

    /// Taming effectiveness in `[0.0, 1.0]`: `1 / (1 + mult * mod)`.
    #[inline]
    pub fn effectiveness(&self) -> f32 {
        let denom = 1.0 + self.ineffectiveness_multiplier * self.ineffectiveness_modifier.max(0.0);
        (1.0 / denom).clamp(0.0, 1.0)
    }

    /// Bonus wild levels granted upon tame completion (`floor(base_level * 0.5 * effectiveness)`).
    #[inline]
    pub fn bonus_levels(&self) -> u32 {
        ((self.base_level.max(1) as f32)
            * self.config.max_te_base_level_mult
            * self.effectiveness())
        .floor()
        .max(0.0) as u32
    }

    /// Feeds one item to the taming dino. Returns `true` if this bite completed the tame.
    pub fn feed(
        &mut self,
        status: &mut CharacterStatus,
        pref: &TamingFoodPreference,
        taming_speed_mult: f32,
        base_tame_rate: f32,
        world_time: f64,
    ) -> bool {
        if self.tamed {
            return false;
        }
        // Only eat if unconscious (or waking tame) and missing enough food.
        if !self.config.is_waking_tame && !status.flags.unconscious {
            return false;
        }
        let max_food = status.max_values[Stat::Food.index()];
        let cur_food = status.current_values[Stat::Food.index()];
        let missing_food = max_food - cur_food;
        if missing_food < pref.food_value {
            return false;
        }

        status.modify_stat(Stat::Food, pref.food_value, world_time);
        let gain = affinity_increase_for_food(pref, taming_speed_mult, base_tame_rate);
        self.current_affinity += gain;

        // Exact C++ formula (`APrimalDinoCharacter::ServerSleepingTick` `0x140631e00` / `TryMultiUse` `0x140672d20`):
        // TameIneffectivenessModifier += TameIneffectivenessByAffinity / affinity_gain
        if gain > 0.0 {
            self.ineffectiveness_modifier += self.config.tame_ineffectiveness_by_affinity / gain;
        }

        if self.current_affinity >= self.required_affinity() {
            self.tamed = true;
            return true;
        }
        false
    }

    /// Applies taming effectiveness penalty when a knocked-out dino takes damage
    /// (`APrimalDinoCharacter::TakeDamage` `0x14060b830`):
    /// `TameIneffectivenessModifier += (raw_damage / MaxHealth) * TamingIneffectivenessModifierIncreaseByDamagePercent`.
    /// For waking tames, taking damage resets `current_affinity` to `0.0`.
    pub fn on_damage_received(&mut self, damage: f32, max_health: f32) {
        if self.tamed || damage <= 0.0 || max_health <= 0.0 {
            return;
        }
        if self.config.is_waking_tame {
            self.current_affinity = 0.0;
            return;
        }
        let hp_frac = damage / max_health;
        self.ineffectiveness_modifier += hp_frac * self.config.damage_ineffectiveness_mult;
    }

    /// Finalizes the tame on `CharacterStatus`: distributes bonus levels across wild stats,
    /// sets `is_tamed = true`, records `tamed_ineffectiveness_modifier`, and rescales all stats.
    pub fn finalize_tame(
        &self,
        status: &mut CharacterStatus,
        bonus_stat_rolls: &[Stat],
        multipliers: &StatMultipliers,
    ) {
        let bonus = self.bonus_levels();
        for i in 0..bonus as usize {
            let stat = bonus_stat_rolls[i % bonus_stat_rolls.len()];
            status.wild_points[stat.index()] = status.wild_points[stat.index()].saturating_add(1);
        }
        status.base_character_level += bonus as i32;
        status.tamed_ineffectiveness_modifier = self.ineffectiveness_modifier;
        status.is_tamed = true;
        status.flags.unconscious = false;
        status.current_values[Stat::Torpidity.index()] = 0.0;
        status.rescale_all_max_stats(multipliers);
    }
}

/// Breeding & baby maturation state (`APrimalDinoCharacter` baby fields).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BreedingState {
    /// Gestation / incubation progress in `[0.0, 1.0]`.
    pub gestation_progress: f32,
    /// Base gestation / incubation speed (`1.0 / total_seconds`).
    pub gestation_speed: f32,
    /// `BabyAge` in `[0.0, 1.0]` (`1.0` = adult).
    pub baby_age: f32,
    /// Base maturation speed (`1.0 / total_mature_seconds`).
    pub mature_speed: f32,
    /// `DinoImprintingQuality` in `[0.0, 1.0]`.
    pub imprinting_quality: f32,
    /// Seconds until next cuddle/care interaction.
    pub time_until_next_cuddle: f32,
    /// Base interval between cuddles (standard ASE: `28_800.0` s = 8 hours).
    pub cuddle_interval_secs: f32,
    /// `ExtraBabyDinoConsumingFoodRateMultiplier` (+0x0b78), standard ASE `25.5`.
    pub baby_extra_food_rate_mult: f32,
}

impl BreedingState {
    pub const fn new(incubation_secs: f32, maturation_secs: f32, cuddle_interval_secs: f32) -> Self {
        Self {
            gestation_progress: 0.0,
            gestation_speed: if incubation_secs > 0.0 { 1.0 / incubation_secs } else { 1.0 },
            baby_age: 0.0,
            mature_speed: if maturation_secs > 0.0 { 1.0 / maturation_secs } else { 1.0 },
            imprinting_quality: 0.0,
            time_until_next_cuddle: cuddle_interval_secs,
            cuddle_interval_secs,
            baby_extra_food_rate_mult: 25.5,
        }
    }

    /// Advances gestation / incubation by `dt` seconds. Returns `true` when hatched/born.
    pub fn tick_gestation(&mut self, dt: f32, egg_hatch_speed_mult: f32) -> bool {
        if dt <= 0.0 || self.gestation_progress >= 1.0 {
            return self.gestation_progress >= 1.0;
        }
        self.gestation_progress =
            (self.gestation_progress + dt * self.gestation_speed * egg_hatch_speed_mult.max(0.0))
                .min(1.0);
        self.gestation_progress >= 1.0
    }

    /// Advances baby maturation and cuddle timer. Returns `true` when adult (`baby_age >= 1.0`).
    pub fn tick_maturation(&mut self, dt: f32, baby_mature_speed_mult: f32) -> bool {
        if dt <= 0.0 || self.baby_age >= 1.0 {
            return self.baby_age >= 1.0;
        }
        self.baby_age =
            (self.baby_age + dt * self.mature_speed * baby_mature_speed_mult.max(0.0)).min(1.0);
        self.time_until_next_cuddle = (self.time_until_next_cuddle - dt).max(0.0);
        self.baby_age >= 1.0
    }

    /// Baby food drain multiplier matching `UPrimalCharacterStatusComponent::GetDinoFoodConsumptionRateMultiplier`
    /// (`0x14056b8b0`): linear interpolation `(1.0 - baby_age) * baby_extra_food_rate_mult + baby_age * 1.0`.
    #[inline]
    pub fn baby_food_consumption_multiplier(&self) -> f32 {
        let age = self.baby_age.clamp(0.0, 1.0);
        (1.0 - age) * self.baby_extra_food_rate_mult + age
    }

    /// Baby max health/food cap fraction matching `APrimalDinoCharacter::ServerUpdateBabyAge`
    /// (`0x1406c7c70`): `(1.0 - baby_age) * baby_max_health_percent + baby_age * 1.0` (default `0.1` at birth).
    #[inline]
    pub fn baby_stat_cap_fraction(&self, baby_max_health_percent: f32) -> f32 {
        let age = self.baby_age.clamp(0.0, 1.0);
        (1.0 - age) * baby_max_health_percent + age
    }

    /// Performs one cuddle/imprint interaction when `time_until_next_cuddle == 0.0`,
    /// matching `APrimalDinoCharacter::IncrementImprintingQuality` (`0x1406d2740`).
    /// Returns the imprint quality gained.
    pub fn perform_cuddle(
        &mut self,
        baby_mature_speed_mult: f32,
        baby_imprint_amount_mult: f32,
        imprint_limit: f32,
    ) -> f32 {
        if self.baby_age >= 1.0 || self.time_until_next_cuddle > 0.0 {
            return 0.0;
        }
        let mature_mult = baby_mature_speed_mult.max(0.0001);
        let imprint_mult = baby_imprint_amount_mult.max(0.0001);
        let total_mature_secs = 1.0 / (self.mature_speed * mature_mult);
        let expected_cuddles = (total_mature_secs / self.cuddle_interval_secs.max(1.0))
            .floor()
            .max(1.0);
        let gain = (1.0 / expected_cuddles) * imprint_mult;
        let prev = self.imprinting_quality;
        self.imprinting_quality = (prev + gain).min(imprint_limit.clamp(0.0, 1.0));
        self.time_until_next_cuddle = self.cuddle_interval_secs;
        self.imprinting_quality - prev
    }
}
