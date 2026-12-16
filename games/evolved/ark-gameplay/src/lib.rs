//! Core native ASE (ARK: Survival Evolved, UE 4.5) C++ gameplay systems — Module 8 of the native
//! Rust server (`ark-gameplay`).
//!
//! Every enum discriminant, struct layout field, and gameplay formula is verified directly against
//! `ShooterGameServer.pdb` / `ShooterGameServer.exe` via `openark pdb server` and cross-checked
//! against serialized `.ark` v9 objects from [`ark_save`].
//!
//! Subsystems:
//! - [`status`]: `UPrimalCharacterStatusComponent` — all 12 stats, wild/tamed/imprint scaling,
//!   XP curves, regen/drain ticks, temperature insulation, encumbrance, and torpor/unconsciousness.
//! - [`combat`]: `APrimalCharacter::AdjustDamage` armor mitigation, headshots, saddle armor,
//!   torpor application, taming affinity & effectiveness decay, kibble/food preferences, and breeding.
//! - [`inventory`]: `UPrimalInventoryComponent`, `UPrimalItem`, and `UPrimalEngramEntry` — slots,
//!   weight multipliers, stack merge/split, spoilage & preserving containers, `FItemStatInfo` quality
//!   scaling, crafting queues, fuel burn, two-way inventory crafting, and O(1) `OverrideEngramEntries`.
//! - [`structure`]: `APrimalStructure` & `FTribeData` — tribe ownership/ranks/alliances, health,
//!   repair, demolish/pickup returns, snap-point validation, foundation support, and decay timers.
//! - [`buff`]: `APrimalBuff` — stack/replace policies, duration lifecycle, stat/speed/damage/armor
//!   modifiers, and deterministic tick hooks.
//! - [`spawner`]: `ANPCZoneManager`, `UPrimalHarvestingComponent`, and `FSupplyCrateItemSet` —
//!   weighted wild dino spawns, zone caps, difficulty-offset wild level distribution, harvest node
//!   repopulation, and supply crate drop tables.
//! - [`save_bridge`]: Typed extraction from real [`ark_save::Save`] / [`ark_save::Object`] records
//!   into live gameplay state.

pub mod buff;
pub mod combat;
pub mod inventory;
pub mod save_bridge;
pub mod spawner;
pub mod status;
pub mod structure;

/// Total number of character/dino status values (`EPrimalCharacterStatusValue::MAX`).
pub const STAT_COUNT: usize = 12;

/// Total number of item stats (`EPrimalItemStat::MAX`).
pub const ITEM_STAT_COUNT: usize = 8;

/// Total number of character status states (`EPrimalCharacterStatusState::MAX`).
pub const STATUS_STATE_COUNT: usize = 14;

/// Total number of equipment slots (`EPrimalEquipmentType::MAX`).
pub const EQUIPMENT_SLOT_COUNT: usize = 12;

/// `EPrimalCharacterStatusValue::Type` (verified in `ShooterGameServer.pdb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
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
    pub const ALL: [Self; STAT_COUNT] = [
        Self::Health,
        Self::Stamina,
        Self::Torpidity,
        Self::Oxygen,
        Self::Food,
        Self::Water,
        Self::Temperature,
        Self::Weight,
        Self::MeleeDamageMultiplier,
        Self::SpeedMultiplier,
        Self::TemperatureFortitude,
        Self::CraftingSpeedMultiplier,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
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

    /// True for ARK stats stored as an offset from 100% (display = `(1.0 + raw) * 100%`),
    /// matching `UPrimalGameData`'s `StatusValueMeta[stat].bDisplayAsPercent` (`+0x92` in
    /// `UPrimalCharacterStatusComponent::RescaleMaxStat`).
    #[inline]
    pub const fn is_percent_offset_stat(self) -> bool {
        matches!(
            self,
            Self::MeleeDamageMultiplier | Self::SpeedMultiplier | Self::CraftingSpeedMultiplier
        )
    }
}

/// `EPrimalCharacterStatusState::Type` (verified in `ShooterGameServer.pdb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum StatusState {
    Dead = 0,
    Winded = 1,
    Starvation = 2,
    Dehydration = 3,
    Suffocation = 4,
    Encumbered = 5,
    Hypothermia = 6,
    Hyperthermia = 7,
    Injured = 8,
    KnockedOut = 9,
    Sleeping = 10,
    Cold = 11,
    Hot = 12,
    Crafting = 13,
}

impl StatusState {
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }
}

/// `EPrimalItemStat::Type` (verified in `ShooterGameServer.pdb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ItemStat {
    GenericQuality = 0,
    Armor = 1,
    MaxDurability = 2,
    WeaponDamagePercent = 3,
    WeaponClipAmmo = 4,
    HypothermalInsulation = 5,
    Weight = 6,
    HyperthermalInsulation = 7,
}

impl ItemStat {
    pub const ALL: [Self; ITEM_STAT_COUNT] = [
        Self::GenericQuality,
        Self::Armor,
        Self::MaxDurability,
        Self::WeaponDamagePercent,
        Self::WeaponClipAmmo,
        Self::HypothermalInsulation,
        Self::Weight,
        Self::HyperthermalInsulation,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// `EPrimalEquipmentType::Type` (verified in `ShooterGameServer.pdb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EquipmentSlot {
    Hat = 0,
    Shirt = 1,
    Pants = 2,
    Boots = 3,
    Gloves = 4,
    DinoSaddle = 5,
    Trophy = 6,
    Costume = 7,
    Shield = 8,
    Weapon = 9,
    Snapshot = 10,
    Augment = 11,
}

impl EquipmentSlot {
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Minimal 3D vector (`FVector`, centimeters in UE4).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }

    #[inline]
    pub fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }

    #[inline]
    pub fn distance_sq(self, other: Self) -> f32 {
        let d = self.sub(other);
        d.x * d.x + d.y * d.y + d.z * d.z
    }

    #[inline]
    pub fn distance(self, other: Self) -> f32 {
        self.distance_sq(other).sqrt()
    }

    #[inline]
    pub fn distance_2d_sq(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        dx * dx + dy * dy
    }

    #[inline]
    pub fn distance_2d(self, other: Self) -> f32 {
        self.distance_2d_sq(other).sqrt()
    }
}

/// Minimal UE4 Euler rotator (`FRotator`, degrees: pitch, yaw, roll).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    pub const ZERO: Self = Self { pitch: 0.0, yaw: 0.0, roll: 0.0 };

    #[inline]
    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }

    /// Rotates a local offset vector by yaw (around Z) for horizontal structure snap composition.
    #[inline]
    pub fn rotate_yaw_vec(self, v: Vec3) -> Vec3 {
        let rad = self.yaw.to_radians();
        let (s, c) = rad.sin_cos();
        Vec3::new(v.x * c - v.y * s, v.x * s + v.y * c, v.z)
    }

    #[inline]
    pub fn normalize_deg(deg: f32) -> f32 {
        let mut d = deg % 360.0;
        if d > 180.0 {
            d -= 360.0;
        } else if d <= -180.0 {
            d += 360.0;
        }
        d
    }
}

/// Deterministic zero-allocation SplitMix64 PRNG for spawners, loot rolls, breeding, and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    /// Uniform integer in `0..bound` (returns 0 if `bound == 0`).
    #[inline]
    pub fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }

    /// Uniform integer in `min..=max` (clamps if `max < min`).
    #[inline]
    pub fn range_i32(&mut self, min: i32, max: i32) -> i32 {
        if max <= min {
            return min;
        }
        let span = (max as i64 - min as i64 + 1) as u64;
        min + ((self.next_u64() % span) as i32)
    }
}
