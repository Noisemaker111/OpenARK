//! Combat damage, armor mitigation, torpor application, taming & breeding (`APrimalCharacter`,
//! `APrimalDinoCharacter`, `UShooterDamageType`).
//!
//! Verified directly against `ShooterGameServer.exe` / `ShooterGameServer.pdb`:
//! - Armor mitigation (`APrimalCharacter::AdjustDamage` @ `0x004bb7cb`, `0x004bbac9`, `0x004bc200`):
//!   `damage *= 100.0 / (100.0 + armor * effectiveness)` (constants `100.0f` at RVA `0x41BE320`,
//!   `1.0f` at RVA `0x3FCCE14`, `UDamageType::PointDamageArmorEffectiveness` `+0x3c`,
//!   `UDamageType::GeneralDamageArmorEffectiveness` `+0x40`,
//!   `UPrimalGameData::GlobalGeneralArmorRatingMultiplier` `+0xc34`).
//! - Food taming affinity (`APrimalDinoCharacter::GetAffinityIncreaseForFoodItem` @ `0x00632850`):
//!   `affinity = (override != 0 ? override : food_value * food_affinity_mult) * extra_item_mult
//!               * TamingSpeedMultiplier * 4.0` (constant `4.0f` at RVA `0x41BDFE0`!).
//! - Taming effectiveness (`UPrimalCharacterStatusComponent::RescaleMaxStat` @ `0x0056d965`):
//!   `TE = 1.0 / (1.0 + TamingIneffectivenessMultiplier * TamedIneffectivenessModifier)`.
//! - Effectiveness decay on damage (`APrimalDinoCharacter::TamingIneffectivenessModifierIncreaseByDamagePercent` `+0x1850`).

use crate::status::{ServerStatMultipliers, StatusComponent};
use crate::{DeterministicRng, STAT_COUNT, Stat};

/// Verified constant in `APrimalCharacter::AdjustDamage` (`0x004bb7d4`, RVA `0x41BE320`).
pub const ARMOR_DIVISOR: f32 = 100.0;

/// Verified constant in `APrimalDinoCharacter::GetAffinityIncreaseForFoodItem` (`0x00632aab`, RVA `0x41BDFE0`).
/// Official ASE applies a built-in 4x base taming speed multiplier in native C++.
pub const NATIVE_TAMING_SPEED_BASE: f32 = 4.0;

/// Standard ARK mate-boost outgoing damage bonus (+33%).
pub const MATE_BOOST_DAMAGE_MULT: f32 = 1.33;

/// Standard ARK mate-boost incoming damage reduction (-33% damage taken -> 0.67x).
pub const MATE_BOOST_RESISTANCE_MULT: f32 = 0.67;

/// Damage category and armor/torpor scaling (`UDamageType` + `UShooterDamageType`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DamageTypeConfig {
    /// `UDamageType::PointDamageArmorEffectiveness` (`+0x3c`), e.g. `1.0` for bullets/melee on player armor.
    pub point_armor_effectiveness: f32,
    /// `UDamageType::GeneralDamageArmorEffectiveness` (`+0x40`), e.g. `4.0` for dino saddles, `1.0` for explosives.
    pub general_armor_effectiveness: f32,
    /// `UDamageType::ArmorDurabilityDegradationMultiplier` (`+0x44`).
    pub armor_durability_degradation_mult: f32,
    /// `UShooterDamageType::DamageTorpidityIncreaseMultiplier` (`+0x58`).
    pub torpor_multiplier: f32,
    /// Optional additional torpor-over-time multiplier (e.g. tranq arrow adds 2.5x over 4 s).
    pub torpor_over_time_multiplier: f32,
    pub torpor_over_time_duration: f32,
    pub allow_headshot: bool,
    pub ignores_armor: bool,
}

impl DamageTypeConfig {
    pub const MELEE: Self = Self {
        point_armor_effectiveness: 1.0,
        general_armor_effectiveness: 4.0,
        armor_durability_degradation_mult: 0.25,
        torpor_multiplier: 0.0,
        torpor_over_time_multiplier: 0.0,
        torpor_over_time_duration: 0.0,
        allow_headshot: true,
        ignores_armor: false,
    };

    pub const BULLET: Self = Self {
        point_armor_effectiveness: 1.0,
        general_armor_effectiveness: 4.0,
        armor_durability_degradation_mult: 0.25,
        torpor_multiplier: 0.0,
        torpor_over_time_multiplier: 0.0,
        torpor_over_time_duration: 0.0,
        allow_headshot: true,
        ignores_armor: false,
    };

    /// Crossbow/bow tranq arrow: 2x instant torpor + 2.5x over 4 seconds.
    pub const TRANQ_ARROW: Self = Self {
        point_armor_effectiveness: 1.0,
        general_armor_effectiveness: 4.0,
        armor_durability_degradation_mult: 0.25,
        torpor_multiplier: 2.0,
        torpor_over_time_multiplier: 2.5,
        torpor_over_time_duration: 4.0,
        allow_headshot: true,
        ignores_armor: false,
    };

    /// Longneck tranquilizer dart: 6x instant torpor + 2.5x over 5 seconds.
    pub const TRANQ_DART: Self = Self {
        point_armor_effectiveness: 1.0,
        general_armor_effectiveness: 4.0,
        armor_durability_degradation_mult: 0.25,
        torpor_multiplier: 6.0,
        torpor_over_time_multiplier: 2.5,
        torpor_over_time_duration: 5.0,
        allow_headshot: true,
        ignores_armor: false,
    };
}

/// Exact ARK armor mitigation formula (`APrimalCharacter::AdjustDamage` @ `0x004bb7cb..0x004bb829`):
/// `100.0 / (100.0 + armor * coeff)`.
#[inline]
pub fn armor_damage_multiplier(armor: f32, coeff: f32) -> f32 {
    if armor <= 0.0 || coeff <= 0.0 {
        return 1.0;
    }
    let denom = 1.0 + (armor / ARMOR_DIVISOR) * coeff;
    1.0 / denom
}

/// Full combat hit parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitInput {
    pub base_damage: f32,
    pub damage_type: DamageTypeConfig,
    /// Attacker melee/weapon multiplier (e.g., `1.0` for 100%, `2.5` for 250% weapon/melee).
    pub attacker_damage_mult: f32,
    /// Per-bone multiplier (e.g., `3.0` for player headshot, `2.5` for Trike/Raptor headshot, `1.0` body).
    pub bone_multiplier: f32,
    /// Hit armor rating (equipped armor piece for point damage, or saddle armor for general/dino damage).
    pub armor_rating: f32,
    /// True for general/saddle armor path (`GeneralDamageArmorEffectiveness * GlobalGeneralArmorRatingMultiplier`).
    pub is_general_or_saddle_armor: bool,
    /// `UPrimalGameData::GlobalGeneralArmorRatingMultiplier` (`+0xc34`, stock `1.0`).
    pub global_armor_rating_mult: f32,
    /// Attacker has mate boost.
    pub attacker_mate_boosted: bool,
    /// Victim has mate boost.
    pub victim_mate_boosted: bool,
    /// Attacker rider imprint quality (`0.0..=1.0`, grants up to `+30%` damage).
    pub attacker_rider_imprint: f32,
    /// Victim rider imprint quality (`0.0..=1.0`, grants up to `-30%` incoming damage).
    pub victim_rider_imprint: f32,
    /// Combined buff outgoing damage multiplier.
    pub attacker_buff_mult: f32,
    /// Combined buff incoming damage multiplier (e.g. Yuty courage `0.8`).
    pub victim_buff_receive_mult: f32,
    /// Victim's `GetDamageTorpidityIncreaseMultiplierScale` (e.g. `1.0`, reduced on bosses/armored dinos).
    pub victim_torpor_scale: f32,
}

impl Default for HitInput {
    fn default() -> Self {
        Self {
            base_damage: 0.0,
            damage_type: DamageTypeConfig::MELEE,
            attacker_damage_mult: 1.0,
            bone_multiplier: 1.0,
            armor_rating: 0.0,
            is_general_or_saddle_armor: false,
            global_armor_rating_mult: 1.0,
            attacker_mate_boosted: false,
            victim_mate_boosted: false,
            attacker_rider_imprint: 0.0,
            victim_rider_imprint: 0.0,
            attacker_buff_mult: 1.0,
            victim_buff_receive_mult: 1.0,
            victim_torpor_scale: 1.0,
        }
    }
}

/// Output of resolving one combat hit (zero allocation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HitResult {
    pub pre_armor_damage: f32,
    pub final_damage: f32,
    pub armor_multiplier: f32,
    pub armor_durability_loss: f32,
    pub instant_torpor: f32,
    pub over_time_torpor: f32,
    pub over_time_duration: f32,
}

/// Resolves exact ARK damage, armor mitigation, durability wear, and torpor application.
pub fn resolve_hit(input: &HitInput) -> HitResult {
    let mut dmg = input.base_damage.max(0.0)
        * input.attacker_damage_mult.max(0.0)
        * input.attacker_buff_mult.max(0.0);

    if input.damage_type.allow_headshot {
        dmg *= input.bone_multiplier.max(0.0);
    }
    if input.attacker_mate_boosted {
        dmg *= MATE_BOOST_DAMAGE_MULT;
    }
    if input.attacker_rider_imprint > 0.0 {
        dmg *= 1.0 + 0.3 * input.attacker_rider_imprint.clamp(0.0, 1.0);
    }

    let pre_armor_damage = dmg;

    let armor_multiplier = if input.damage_type.ignores_armor || input.armor_rating <= 0.0 {
        1.0
    } else if input.is_general_or_saddle_armor {
        let effective_armor = input.armor_rating * input.global_armor_rating_mult.max(0.0);
        armor_damage_multiplier(effective_armor, input.damage_type.general_armor_effectiveness)
    } else {
        armor_damage_multiplier(input.armor_rating, input.damage_type.point_armor_effectiveness)
    };

    dmg *= armor_multiplier;

    if input.victim_mate_boosted {
        dmg *= MATE_BOOST_RESISTANCE_MULT;
    }
    if input.victim_rider_imprint > 0.0 {
        dmg *= 1.0 - 0.3 * input.victim_rider_imprint.clamp(0.0, 1.0);
    }
    dmg *= input.victim_buff_receive_mult.max(0.0);

    let mitigated = (pre_armor_damage - pre_armor_damage * armor_multiplier).max(0.0);
    let armor_durability_loss =
        mitigated * input.damage_type.armor_durability_degradation_mult.max(0.0);

    let torpor_scale = input.victim_torpor_scale.max(0.0);
    let instant_torpor = dmg * input.damage_type.torpor_multiplier.max(0.0) * torpor_scale;
    let over_time_torpor =
        dmg * input.damage_type.torpor_over_time_multiplier.max(0.0) * torpor_scale;

    HitResult {
        pre_armor_damage,
        final_damage: dmg,
        armor_multiplier,
        armor_durability_loss,
        instant_torpor,
        over_time_torpor,
        over_time_duration: input.damage_type.torpor_over_time_duration,
    }
}

/// Applies a resolved hit to a target's [`StatusComponent`] (and optional taming tracker).
pub fn apply_hit(
    target: &mut StatusComponent,
    taming: Option<&mut TamingState>,
    hit: &HitResult,
    world_time: f64,
) -> f32 {
    let applied_hp = -target.modify_current(Stat::Health, -hit.final_damage, world_time);
    target.apply_torpor(
        hit.instant_torpor,
        hit.over_time_torpor,
        hit.over_time_duration,
        world_time,
    );
    if let Some(tame) = taming {
        let max_hp = target.max_values[Stat::Health.index()].max(1.0);
        tame.on_damage_taken(applied_hp, max_hp);
    }
    applied_hp
}

/// One food preference entry (`FDinoFoodEffectivenessMultiplier` in `UPrimalDinoSettings`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoodPreference {
    pub food_item_id: u32,
    /// Food stat value restored per unit (`GetUseItemAddCharacterStatusValue(Food)`).
    pub food_value: f32,
    /// `FoodEffectivenessMultiplier` (multiplies `food_value` for food restoration).
    pub food_effectiveness_mult: f32,
    /// `AffinityEffectivenessMultiplier` (`+0x0c` in `GetAffinityIncreaseForFoodItem`).
    pub affinity_effectiveness_mult: f32,
    /// `AffinityOverride` (`+0x10`, if non-zero replaces `food_value * affinity_effectiveness_mult`).
    pub affinity_override: f32,
    /// `UPrimalItem::ExtraTamingAffinityMultiplier` (`+0x944`, default `1.0`).
    pub extra_item_affinity_mult: f32,
    /// `TamingIneffectivenessModifier` added per bite of this food.
    pub ineffectiveness_per_bite: f32,
}

impl FoodPreference {
    /// Exact affinity per bite verified at `APrimalDinoCharacter::GetAffinityIncreaseForFoodItem` (`0x00632850`).
    #[inline]
    pub fn affinity_per_bite(&self, server_taming_speed_mult: f32) -> f32 {
        let base = if self.affinity_override != 0.0 {
            self.affinity_override * self.extra_item_affinity_mult
        } else {
            self.food_value * self.affinity_effectiveness_mult * self.extra_item_affinity_mult
        };
        base * server_taming_speed_mult.max(0.0) * NATIVE_TAMING_SPEED_BASE
    }

    #[inline]
    pub fn food_restored(&self) -> f32 {
        self.food_value * self.food_effectiveness_mult
    }
}

/// Taming state for an unconscious or passive-taming wild dino.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TamingState {
    pub required_affinity: f32,
    pub current_affinity: f32,
    pub base_wild_level: i32,
    /// `TamingIneffectivenessMultiplier` (`UPrimalCharacterStatusComponent+0x02f4`).
    pub ineffectiveness_mult: f32,
    /// `TamedIneffectivenessModifier` (`UPrimalCharacterStatusComponent+0x0150`).
    pub ineffectiveness_modifier: f32,
    /// `APrimalDinoCharacter::TamingIneffectivenessModifierIncreaseByDamagePercent` (`+0x1850`).
    pub ineffectiveness_per_damage_percent: f32,
    /// `WakingTameFoodConsumptionRateMultiplier` / unconscious food drain rate multiplier.
    pub food_drain_mult: f32,
}

impl TamingState {
    pub fn new(
        base_wild_level: i32,
        required_affinity_base: f32,
        required_affinity_per_level: f32,
        ineffectiveness_mult: f32,
        ineffectiveness_per_damage_percent: f32,
    ) -> Self {
        Self {
            required_affinity: required_affinity_base
                + required_affinity_per_level * base_wild_level.max(1) as f32,
            current_affinity: 0.0,
            base_wild_level: base_wild_level.max(1),
            ineffectiveness_mult,
            ineffectiveness_modifier: 0.0,
            ineffectiveness_per_damage_percent,
            food_drain_mult: 1.0,
        }
    }

    /// Exact ARK taming effectiveness (`0.0..=1.0`).
    #[inline]
    pub fn effectiveness(&self) -> f32 {
        let denom = 1.0 + self.ineffectiveness_mult * self.ineffectiveness_modifier.max(0.0);
        if denom <= 0.0 { 1.0 } else { (1.0 / denom).clamp(0.0, 1.0) }
    }

    /// Exact ARK bonus taming levels: `floor(base_wild_level * 0.5 * TE)`.
    #[inline]
    pub fn bonus_levels(&self) -> i32 {
        ((self.base_wild_level as f32) * 0.5 * self.effectiveness()).floor() as i32
    }

    /// Taming progress fraction in `[0.0, 1.0]`.
    #[inline]
    pub fn progress(&self) -> f32 {
        if self.required_affinity <= 0.0 {
            1.0
        } else {
            (self.current_affinity / self.required_affinity).clamp(0.0, 1.0)
        }
    }

    #[inline]
    pub fn is_complete(&self) -> bool {
        self.current_affinity >= self.required_affinity
    }

    /// Increases ineffectiveness when the unconscious dino takes damage.
    pub fn on_damage_taken(&mut self, damage: f32, max_health: f32) {
        if damage <= 0.0 || max_health <= 0.0 {
            return;
        }
        let dmg_pct = (damage / max_health).clamp(0.0, 1.0);
        self.ineffectiveness_modifier += dmg_pct * self.ineffectiveness_per_damage_percent;
    }

    /// Attempts to consume one food item if the dino has lost enough food. Returns `true` if eaten.
    pub fn try_consume_food(
        &mut self,
        status: &mut StatusComponent,
        pref: &FoodPreference,
        server_taming_speed_mult: f32,
        world_time: f64,
    ) -> bool {
        let max_food = status.max_values[Stat::Food.index()];
        let cur_food = status.current_values[Stat::Food.index()];
        let restored = pref.food_restored();
        if max_food - cur_food < restored {
            return false;
        }
        status.modify_current(Stat::Food, restored, world_time);
        self.current_affinity += pref.affinity_per_bite(server_taming_speed_mult);
        self.ineffectiveness_modifier += pref.ineffectiveness_per_bite.max(0.0);
        true
    }

    /// Completes taming on `status`, distributing `bonus_levels()` randomly across levelable stats.
    pub fn finish_tame(
        &self,
        status: &mut StatusComponent,
        server: &ServerStatMultipliers,
        rng: &mut DeterministicRng,
    ) {
        const DINO_WILD_STATS: [Stat; 7] = [
            Stat::Health,
            Stat::Stamina,
            Stat::Oxygen,
            Stat::Food,
            Stat::Weight,
            Stat::MeleeDamageMultiplier,
            Stat::SpeedMultiplier,
        ];
        let mut bonus = [0u8; STAT_COUNT];
        let total = self.bonus_levels().max(0) as usize;
        for _ in 0..total {
            let pick = DINO_WILD_STATS[rng.next_usize(DINO_WILD_STATS.len())];
            bonus[pick.index()] = bonus[pick.index()].saturating_add(1);
        }
        status.set_tamed(self.ineffectiveness_modifier, bonus, server);
    }
}

/// Breeding & baby maturation/imprinting tracker (`APrimalDinoCharacter` imprinting fields).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BreedingState {
    /// `0.0..=1.0` maturation progress (0.0 = newborn, 0.1 = juvenile, 0.5 = adolescent, 1.0 = adult).
    pub maturation: f32,
    pub total_maturation_seconds: f32,
    pub cuddle_interval_seconds: f32,
    pub time_until_next_cuddle: f32,
    pub imprinting_quality: f32,
    /// `AShooterGameMode::ImprintLimit` (`+0x30f4`, default `1.0`).
    pub imprint_limit: f32,
    /// `AShooterGameMode::BabyImprintAmountMultiplier` (`+0x2318`, default `1.0`).
    pub imprint_amount_mult: f32,
    /// `UPrimalCharacterStatusComponent::ExtraBabyDinoConsumingFoodRateMultiplier` (`+0x0b78`).
    pub extra_baby_food_rate: f32,
}

impl BreedingState {
    pub fn new_baby(
        total_maturation_seconds: f32,
        cuddle_interval_seconds: f32,
        imprint_amount_mult: f32,
    ) -> Self {
        Self {
            maturation: 0.0,
            total_maturation_seconds: total_maturation_seconds.max(1.0),
            cuddle_interval_seconds: cuddle_interval_seconds.max(1.0),
            time_until_next_cuddle: cuddle_interval_seconds.max(1.0),
            imprinting_quality: 0.0,
            imprint_limit: 1.0,
            imprint_amount_mult: imprint_amount_mult.max(0.0),
            extra_baby_food_rate: 2.5,
        }
    }

    /// Number of cuddles that fit into maturation, determining per-cuddle imprint gain.
    #[inline]
    pub fn imprint_gain_per_cuddle(&self) -> f32 {
        let total_cuddles = (self.total_maturation_seconds / self.cuddle_interval_seconds)
            .floor()
            .max(1.0);
        (1.0 / total_cuddles) * self.imprint_amount_mult
    }

    /// Baby food consumption scales linearly down from `extra_baby_food_rate` (newborn) to `1.0` (adult).
    #[inline]
    pub fn current_food_rate_multiplier(&self) -> f32 {
        let m = self.maturation.clamp(0.0, 1.0);
        self.extra_baby_food_rate + (1.0 - self.extra_baby_food_rate) * m
    }

    /// Advances baby growth by `dt` seconds.
    pub fn tick(&mut self, dt: f32) {
        if dt <= 0.0 || self.maturation >= 1.0 {
            return;
        }
        self.maturation = (self.maturation + dt / self.total_maturation_seconds).min(1.0);
        self.time_until_next_cuddle = (self.time_until_next_cuddle - dt).max(0.0);
    }

    /// Performs a cuddle if timer reached 0, increasing `imprinting_quality` up to `imprint_limit`.
    pub fn try_cuddle(&mut self) -> bool {
        if self.maturation >= 1.0 || self.time_until_next_cuddle > 0.0 {
            return false;
        }
        let gain = self.imprint_gain_per_cuddle();
        self.imprinting_quality = (self.imprinting_quality + gain).min(self.imprint_limit);
        self.time_until_next_cuddle = self.cuddle_interval_seconds;
        true
    }
}

/// Deterministic ARK stat inheritance (55% chance to pick the higher parent stat per stat,
/// plus optional mutation rolls adding +2 wild points).
pub fn inherit_offspring_stats(
    mother_wild_points: &[u8; STAT_COUNT],
    father_wild_points: &[u8; STAT_COUNT],
    mother_mutations: u32,
    father_mutations: u32,
    rng: &mut DeterministicRng,
) -> ([u8; STAT_COUNT], u32) {
    const INHERITABLE: [Stat; 7] = [
        Stat::Health,
        Stat::Stamina,
        Stat::Oxygen,
        Stat::Food,
        Stat::Weight,
        Stat::MeleeDamageMultiplier,
        Stat::SpeedMultiplier,
    ];
    let mut child = [0u8; STAT_COUNT];
    for stat in INHERITABLE {
        let idx = stat.index();
        let hi = mother_wild_points[idx].max(father_wild_points[idx]);
        let lo = mother_wild_points[idx].min(father_wild_points[idx]);
        child[idx] = if rng.next_f32() < 0.55 { hi } else { lo };
    }
    let mut new_mutations = 0u32;
    // ARK performs 3 independent mutation rolls (2.5% chance each if chosen parent has <20 mutations).
    for _ in 0..3 {
        let stat = INHERITABLE[rng.next_usize(INHERITABLE.len())];
        let parent_muts = if rng.next_f32() < 0.5 { mother_mutations } else { father_mutations };
        if parent_muts < 20 && rng.next_f32() < 0.025 {
            child[stat.index()] = child[stat.index()].saturating_add(2);
            new_mutations += 1;
        }
    }
    (child, new_mutations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::StatusDefaults;

    #[test]
    fn armor_mitigation_matches_pdb_formula_for_player_and_saddle() {
        // Player armor 100, point coeff 1.0 -> 100 / (100 + 100) = 0.5
        assert!((armor_damage_multiplier(100.0, 1.0) - 0.5).abs() < 1e-6);
        // Primitive dino saddle 25 armor, general coeff 4.0 -> 100 / (100 + 25*4) = 0.5
        assert!((armor_damage_multiplier(25.0, 4.0) - 0.5).abs() < 1e-6);
        // Ascendant saddle 124 armor, coeff 4.0 -> 100 / (100 + 496) = 100 / 596
        assert!((armor_damage_multiplier(124.0, 4.0) - 100.0 / 596.0).abs() < 1e-6);
    }

    #[test]
    fn tranq_arrow_headshot_vs_saddle_applies_exact_damage_and_torpor() {
        let hit = HitInput {
            base_damage: 35.0,
            damage_type: DamageTypeConfig::TRANQ_ARROW,
            attacker_damage_mult: 2.0, // 200% crossbow
            bone_multiplier: 2.5,      // headshot
            armor_rating: 25.0,        // primitive saddle (coeff 4.0 -> 0.5x)
            is_general_or_saddle_armor: true,
            ..HitInput::default()
        };
        let res = resolve_hit(&hit);
        assert!((res.pre_armor_damage - 175.0).abs() < 1e-4);
        assert!((res.final_damage - 87.5).abs() < 1e-4);
        assert!((res.instant_torpor - 175.0).abs() < 1e-4);
        assert!((res.over_time_torpor - 218.75).abs() < 1e-4);
    }

    #[test]
    fn taming_kibble_vs_raw_meat_and_damage_decay() {
        let server = ServerStatMultipliers::official_ase();
        let mut rex = StatusComponent::new(StatusDefaults::rex(), [0; STAT_COUNT], &server);
        let mut tame = TamingState::new(100, 1500.0, 75.0, 0.0025, 100.0);

        let kibble = FoodPreference {
            food_item_id: 1,
            food_value: 80.0,
            food_effectiveness_mult: 1.0,
            affinity_effectiveness_mult: 5.0,
            affinity_override: 400.0,
            extra_item_affinity_mult: 1.0,
            ineffectiveness_per_bite: 1.0,
        };
        let raw_meat = FoodPreference {
            food_item_id: 2,
            food_value: 50.0,
            food_effectiveness_mult: 1.0,
            affinity_effectiveness_mult: 1.0,
            affinity_override: 0.0,
            extra_item_affinity_mult: 1.0,
            ineffectiveness_per_bite: 5.0,
        };

        // Native 4.0x factor verified at RVA 0x41BDFE0
        assert!((kibble.affinity_per_bite(1.0) - 1600.0).abs() < 1e-3);
        assert!((raw_meat.affinity_per_bite(1.0) - 200.0).abs() < 1e-3);

        // Drain food and eat kibble
        rex.modify_current(Stat::Food, -100.0, 1.0);
        assert!(tame.try_consume_food(&mut rex, &kibble, 1.0, 2.0));
        let te_after_kibble = tame.effectiveness();
        assert!(te_after_kibble > 0.99);

        // Taking 50% HP damage significantly degrades taming effectiveness
        tame.on_damage_taken(550.0, 1100.0);
        assert!(tame.effectiveness() < te_after_kibble);
        assert!(tame.bonus_levels() < 50);

        // Finish tame deterministically
        let mut rng = DeterministicRng::new(42);
        let expected_bonus = tame.bonus_levels();
        tame.finish_tame(&mut rex, &server, &mut rng);
        assert!(rex.is_tamed);
        assert_eq!(rex.base_character_level, 1 + expected_bonus);
    }

    #[test]
    fn breeding_imprint_and_stat_inheritance_are_deterministic() {
        let mut baby = BreedingState::new_baby(1000.0, 250.0, 1.0);
        assert!((baby.imprint_gain_per_cuddle() - 0.25).abs() < 1e-5);
        assert!(!baby.try_cuddle());
        baby.tick(250.0);
        assert!(baby.try_cuddle());
        assert!((baby.imprinting_quality - 0.25).abs() < 1e-5);
        assert!(baby.current_food_rate_multiplier() < 2.5);

        let mut mom = [0u8; STAT_COUNT];
        let mut dad = [0u8; STAT_COUNT];
        mom[Stat::Health.index()] = 40;
        dad[Stat::Health.index()] = 20;
        mom[Stat::MeleeDamageMultiplier.index()] = 15;
        dad[Stat::MeleeDamageMultiplier.index()] = 45;

        let mut rng1 = DeterministicRng::new(12345);
        let mut rng2 = DeterministicRng::new(12345);
        let a = inherit_offspring_stats(&mom, &dad, 0, 0, &mut rng1);
        let b = inherit_offspring_stats(&mom, &dad, 0, 0, &mut rng2);
        assert_eq!(a, b);
        assert!(a.0[Stat::Health.index()] >= 20);
        assert!(a.0[Stat::MeleeDamageMultiplier.index()] >= 15);
    }
}
