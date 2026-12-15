//! Core ASE C++ gameplay systems (Stage 88.10, Module 8 of the native Rust server).
//!
//! Every formula and field convention in this crate is cross-checked against
//! `ShooterGameServer.pdb` (UE 4.5 / ASE Windows & Linux server symbols) and
//! `ark-save`'s `.ark` v9 object property layouts:
//!
//! - [`status`]: `UPrimalCharacterStatusComponent` — all 12 ARK stats, wild/imprint/tamed
//!   scaling (`RescaleMaxStat` at `0x0056d010`), XP curves, regeneration/drain,
//!   temperature & insulation (`CharStatusScaleInsulation` at `0x0056e130`), encumbrance,
//!   and unconsciousness / torpor decay.
//! - [`combat`]: `APrimalCharacter::AdjustDamage` (`0x004b9f40`), `APrimalDinoCharacter`
//!   taming (`GetAffinityIncreaseForFoodItem` at `0x00632850`), armor mitigation &
//!   durability loss, headshots, saddles, torpor application, taming effectiveness,
//!   imprinting, and breeding basics.
//! - [`inventory`]: `UPrimalInventoryComponent`, `UPrimalItem` (`GetItemStatModifier` at
//!   `0x007feb10` / `FItemStatInfo::GetItemStatModifier` at `0x00837db0`, `GetSpoilingTime`
//!   at `0x007b2230`), `UPrimalEngramEntry` (`OverrideEngramEntries`), weight, stack
//!   merging/splitting, crafting queues, two-way crafting, fuel burn, and engrams.
//! - [`structures`]: `APrimalStructure` (`GetStructureDemolishTime` at `0x00969100`),
//!   tribe ownership & alliances, snap points (`FPrimalStructureSnapPoint`), foundation
//!   support, repair/demolish/pickup, and decay timers.
//! - [`buffs`]: `APrimalBuff` — stack/refresh/extend/prevent rules, durations, stat &
//!   damage & speed modifiers, chained deactivation buffs, and tick hooks.
//! - [`spawners`]: `ANPCZoneManager`, harvest resource repopulation, and supply crates
//!   (`FSupplyCrateItemSet` / `FSupplyCrateItemEntry`).
//! - [`save_bridge`]: Hydration and verification bridges against `ark_save::Save`.

pub mod buffs;
pub mod combat;
pub mod combat_full;
pub mod dinos_breeding_cluster;
pub mod inventory;
pub mod inventory_ops;
pub mod save_bridge;
pub mod spawners;
pub mod status;
pub mod structures;
pub mod structures_full;

/// Deterministic PRNG (SplitMix64) used by spawners, loot tables, and property tests.
/// Zero allocation, reproducible across platforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        let bits = self.next_u32() >> 8; // 24 mantissa bits
        (bits as f32) * (1.0 / 16_777_216.0)
    }

    /// Uniform integer in `[0, upper)` (returns `0` if `upper == 0`).
    #[inline]
    pub fn range_usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() % (upper as u64)) as usize
    }

    /// Uniform integer in `[min, max]` inclusive.
    #[inline]
    pub fn range_i32(&mut self, min: i32, max: i32) -> i32 {
        if max <= min {
            return min;
        }
        let span = (max as i64 - min as i64 + 1) as u64;
        (min as i64 + (self.next_u64() % span) as i64) as i32
    }
}

/// 3D world vector matching UE4 `FVector` (centimeters).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn dist_sq_2d(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        dx * dx + dy * dy
    }

    #[inline]
    pub fn dist_2d(self, other: Self) -> f32 {
        self.dist_sq_2d(other).sqrt()
    }

    #[inline]
    pub fn dist_sq(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }

    #[inline]
    pub fn dist(self, other: Self) -> f32 {
        self.dist_sq(other).sqrt()
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, other: Self) -> Self {
        Self { x: self.x + other.x, y: self.y + other.y, z: self.z + other.z }
    }
}

/// Euler rotation matching UE4 `FRotator` (degrees).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    pub const ZERO: Self = Self { pitch: 0.0, yaw: 0.0, roll: 0.0 };

    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }

    /// Shortest angular distance on yaw in `[0.0, 180.0]` degrees.
    #[inline]
    pub fn yaw_delta_deg(self, other: Self) -> f32 {
        let mut d = (self.yaw - other.yaw) % 360.0;
        if d > 180.0 {
            d -= 360.0;
        } else if d < -180.0 {
            d += 360.0;
        }
        d.abs()
    }
}

/// Server-wide gameplay configuration matching `AShooterGameMode` + `UPrimalGameData` fields
/// verified in `ShooterGameServer.pdb`.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerRules {
    /// `AShooterGameMode::XPMultiplier` (+0x0b50)
    pub xp_multiplier: f32,
    /// `AShooterGameMode::KillXPMultiplier` (+0x0b7c)
    pub kill_xp_multiplier: f32,
    /// `AShooterGameMode::HarvestXPMultiplier` (+0x0b80)
    pub harvest_xp_multiplier: f32,
    /// `AShooterGameMode::CraftXPMultiplier` (+0x0b84)
    pub craft_xp_multiplier: f32,
    /// `AShooterGameMode::GenericXPMultiplier` (+0x0b88)
    pub generic_xp_multiplier: f32,
    /// `AShooterGameMode::SpecialXPMultiplier` (+0x0b8c)
    pub special_xp_multiplier: f32,
    /// `UPrimalGameData::TribeXPSharePercent` (+0x1ad0), default 0.5 in ASE.
    pub tribe_xp_share_percent: f32,
    /// `AShooterGameMode::TamingSpeedMultiplier` (+0x0cc4)
    pub taming_speed_multiplier: f32,
    /// `AShooterGameMode::HarvestAmountMultiplier` (+0x0cc8)
    pub harvest_amount_multiplier: f32,
    /// `AShooterGameMode::HarvestHealthMultiplier` (+0x0ccc)
    pub harvest_health_multiplier: f32,
    /// `AShooterGameMode::GlobalSpoilingTimeMultiplier` (+0x0e10)
    pub global_spoiling_time_multiplier: f32,
    /// `AShooterGameMode::CraftingSkillBonusMultiplier` (+0x2c4c)
    pub crafting_skill_bonus_multiplier: f32,
    /// `AShooterGameMode::BabyImprintingStatScaleMultiplier` (+0x2310)
    pub baby_imprinting_stat_scale_multiplier: f32,
    /// `AShooterGameMode::BabyImprintAmountMultiplier` (+0x2318)
    pub baby_imprint_amount_multiplier: f32,
    /// `AShooterGameMode::ImprintLimit` (+0x30f4)
    pub imprint_limit: f32,
    /// `AShooterGameMode::PvEStructureDecayPeriodMultiplier` (+0x0b10)
    pub pve_structure_decay_period_multiplier: f32,
    /// `AShooterGameMode::bDisableStructureDecayPvE` (+0x0abd)
    pub disable_structure_decay_pve: bool,
    /// `AShooterGameMode::bPvPStructureDecay` (+0x0ac6)
    pub pvp_structure_decay: bool,
    /// `AShooterGameMode::bFastDecayUnsnappedCoreStructures` (+0x21f8)
    pub fast_decay_unsnapped_core_structures: bool,
    /// `AShooterGameMode::FastDecayInterval` (+0x2c34), default 43200.0 s (12 hours)
    pub fast_decay_interval_secs: f32,
    /// `AShooterGameMode::DifficultyValue` (+0x0a80) / `OverrideOfficialDifficulty` (+0x23c4)
    pub difficulty_offset: f32,
    pub override_official_difficulty: f32,
    /// Official-equivalent per-level stat multipliers (`AShooterGameMode` +0x0eb8..+0x0f78).
    pub stat_multipliers: status::StatMultipliers,
    /// Global armor rating and degradation multipliers (`UPrimalGameData` +0x0c28..+0x0c34).
    pub armor_config: combat::ArmorConfig,
    /// `SupplyCrateLootQualityMultiplier`
    pub supply_crate_loot_quality_multiplier: f32,
    /// `ResourcesRespawnPeriodMultiplier`
    pub resources_respawn_period_multiplier: f32,
    /// `EggHatchSpeedMultiplier`
    pub egg_hatch_speed_multiplier: f32,
    /// `BabyMatureSpeedMultiplier`
    pub baby_mature_speed_multiplier: f32,
}

impl Default for ServerRules {
    fn default() -> Self {
        Self {
            xp_multiplier: 1.0,
            kill_xp_multiplier: 1.0,
            harvest_xp_multiplier: 1.0,
            craft_xp_multiplier: 1.0,
            generic_xp_multiplier: 1.0,
            special_xp_multiplier: 1.0,
            tribe_xp_share_percent: 0.5,
            taming_speed_multiplier: 1.0,
            harvest_amount_multiplier: 1.0,
            harvest_health_multiplier: 1.0,
            global_spoiling_time_multiplier: 1.0,
            crafting_skill_bonus_multiplier: 1.0,
            baby_imprinting_stat_scale_multiplier: 1.0,
            baby_imprint_amount_multiplier: 1.0,
            imprint_limit: 1.0,
            pve_structure_decay_period_multiplier: 1.0,
            disable_structure_decay_pve: false,
            pvp_structure_decay: false,
            fast_decay_unsnapped_core_structures: true,
            fast_decay_interval_secs: 43_200.0,
            difficulty_offset: 1.0,
            override_official_difficulty: 5.0,
            stat_multipliers: status::StatMultipliers::official_defaults(),
            armor_config: combat::ArmorConfig::default(),
            supply_crate_loot_quality_multiplier: 1.0,
            resources_respawn_period_multiplier: 1.0,
            egg_hatch_speed_multiplier: 1.0,
            baby_mature_speed_multiplier: 1.0,
        }
    }
}
