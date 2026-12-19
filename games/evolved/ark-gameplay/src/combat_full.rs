//! Full combat, weapons, projectiles, torpor/KO, status drain, buffs, and
//! death/corpse/death-bag lifecycle (Stage 88.44 Track 4).
//!
//! Builds on the Stage 88.22-audited [`crate::combat`] damage pipeline
//! (armor mitigation *before* bone/headshot multipliers, mate boost
//! `1.33x`/`0.67x`, rider imprint `1.30x`/`0.70x`, Fortitude `*1.33` torpor
//! resistance) and the [`crate::status`] survivor tick (insulation
//! `*2.0*` Fortitude, encumbrance, oxygen, hypo/hyperthermia), adding the
//! weapon/projectile/explosive layer and the death lifecycle that those
//! modules did not cover.
//!
//! Decompiled C++ anchors verified in `openark-engine/decompile/server`:
//! - `AShooterWeapon` (`src/a/AShooterWeapon.c`, 429 fns): `AllowedToFire`,
//!   `AddToMeleeSwingHurtList` (one hit per swing per actor), ammo/durability
//!   consumption in the fire path.
//! - `AShooterProjectile::ApplyExplosionDamageAndVFX` (`0x140f22ff0`):
//!   radial damage only when `ExplosionDamage > 0 && ExplosionRadius > 0`,
//!   applied via `ApplyRadialDamageIgnoreDamageActors(..., bDoFullRadialDamage, ...)`.
//! - `APrimalCharacter::Die` (`0x1404c35c0`): gated on `CanDie`, notifies
//!   buffs via `BPInstigatorReceivedKillingDamage`, grants kill XP.
//! - `APrimalBuff::AddBuff` (`0x14043a5c0`): see [`crate::buffs`].

use crate::Vec3;
use crate::buffs::{BuffContainer, BuffDef, BuffStackPolicy, BuffTargetKind};
use crate::combat::{
    ArmorConfig, DamageInput, DamageResult, DamageTypeConfig, apply_damage_to_status,
    resolve_damage,
};
use crate::status::{
    CharacterStatus, STAT_COUNT, Stat, StatusTickInput, StatusTickResult, StatMultipliers,
};

// ---------------------------------------------------------------------------
// Constants (stock ASE values cited in the brief / Stage 88.22 audit)
// ---------------------------------------------------------------------------

/// UE4 gravity in cm/s^2 (`UWorld` default `980.0`).
pub const GRAVITY_CM_S2: f32 = 980.0;
/// Bola snare duration (`Buff_Bola`) in seconds.
pub const BOLA_DURATION_SECS: f32 = 30.0;
/// Bola re-application immunity after a snare ends, seconds.
pub const BOLA_IMMUNITY_SECS: f32 = 10.0;
/// Max drag weight a bola can snare.
pub const BOLA_MAX_DRAG_WEIGHT: f32 = 150.0;
/// Death bag (`ADeathItemCache`) lifetime: 30 minutes.
pub const DEATH_BAG_LIFETIME_SECS: f64 = 1_800.0;
/// Narcotic: `+40` torpor over 8 s.
pub const NARCOTIC_TORPOR: f32 = 40.0;
pub const NARCOTIC_SECS: f32 = 8.0;
/// Narcoberry: `+7.5` torpor over 3 s.
pub const NARCOBERRY_TORPOR: f32 = 7.5;
pub const NARCOBERRY_SECS: f32 = 3.0;
/// Stimberry: `-10` torpor instantly, dehydrates.
pub const STIMBERRY_TORPOR: f32 = -10.0;
pub const STIMBERRY_WATER_DRAIN: f32 = 5.0;
/// Torpor gained per second while stamina is exhausted and the survivor
/// keeps sprinting/swimming/meleeing (`TickStatus` exhaustion branch).
pub const EXHAUSTED_TORPOR_PER_SEC: f32 = 4.0;
/// Grapple reel-in speed, cm/s.
pub const GRAPPLE_REEL_SPEED_CM_S: f32 = 1_000.0;
/// Player capsule radius used for projectile sphere tests, cm.
pub const PLAYER_RADIUS_CM: f32 = 100.0;

// ---------------------------------------------------------------------------
// Structure tiers & explosives (`AShooterProjectile::ApplyExplosionDamageAndVFX`)
// ---------------------------------------------------------------------------

/// Structure material tier an explosive hits (`APrimalStructure` health tiers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureTier {
    Thatch,
    Wood,
    Stone,
    Metal,
    Tek,
}

/// Explosive profile matching `WeaponConfig` explosion fields consumed by
/// `AShooterProjectile::ApplyExplosionDamageAndVFX` (`0x140f22ff0`):
/// radial damage is applied only when `explosion_damage > 0`
/// and `explosion_radius > 0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExplosiveDef {
    pub name: &'static str,
    pub explosion_damage: f32,
    pub explosion_radius_cm: f32,
    pub inner_radius_cm: f32,
    /// Damage multiplier vs each structure tier.
    pub thatch_mult: f32,
    pub wood_mult: f32,
    pub stone_mult: f32,
    pub metal_mult: f32,
    pub tek_mult: f32,
    /// `bDoFullRadialDamage`: full damage anywhere inside the radius.
    pub full_radial: bool,
}

impl ExplosiveDef {
    /// Frag grenade: small radius, poor vs upgraded tiers.
    pub const fn grenade() -> Self {
        Self {
            name: "FragGrenade",
            explosion_damage: 700.0,
            explosion_radius_cm: 300.0,
            inner_radius_cm: 100.0,
            thatch_mult: 2.0,
            wood_mult: 1.0,
            stone_mult: 0.2,
            metal_mult: 0.05,
            tek_mult: 0.02,
            full_radial: false,
        }
    }

    /// C4 charge: the anti-structure explosive; strong vs metal, weak vs tek.
    pub const fn c4() -> Self {
        Self {
            name: "C4Charge",
            explosion_damage: 1_500.0,
            explosion_radius_cm: 400.0,
            inner_radius_cm: 150.0,
            thatch_mult: 4.0,
            wood_mult: 3.0,
            stone_mult: 2.0,
            metal_mult: 1.0,
            tek_mult: 0.25,
            full_radial: false,
        }
    }

    /// Rocket projectile: long-range anti-structure.
    pub const fn rocket() -> Self {
        Self {
            name: "Rocket",
            explosion_damage: 1_000.0,
            explosion_radius_cm: 350.0,
            inner_radius_cm: 120.0,
            thatch_mult: 3.0,
            wood_mult: 2.0,
            stone_mult: 1.0,
            metal_mult: 0.5,
            tek_mult: 0.1,
            full_radial: false,
        }
    }

    /// Structure-tier damage multiplier for this explosive.
    #[inline]
    pub fn tier_multiplier(self, tier: StructureTier) -> f32 {
        match tier {
            StructureTier::Thatch => self.thatch_mult,
            StructureTier::Wood => self.wood_mult,
            StructureTier::Stone => self.stone_mult,
            StructureTier::Metal => self.metal_mult,
            StructureTier::Tek => self.tek_mult,
        }
    }

    /// Whether this explosive applies any radial damage at all
    /// (the decompiled `ExplosionDamage > 0 && ExplosionRadius > 0` gate).
    #[inline]
    pub fn is_armed(self) -> bool {
        self.explosion_damage > 0.0 && self.explosion_radius_cm > 0.0
    }
}

/// UE4 radial falloff: full damage inside `inner_radius`, linear to zero at
/// `explosion_radius_cm`, unless `full_radial` (`bDoFullRadialDamage`) is set.
/// Returns a multiplier in `[0, 1]`.
pub fn radial_falloff(def: &ExplosiveDef, distance_cm: f32) -> f32 {
    if !def.is_armed() || distance_cm > def.explosion_radius_cm {
        return 0.0;
    }
    if def.full_radial || distance_cm <= def.inner_radius_cm {
        return 1.0;
    }
    let span = (def.explosion_radius_cm - def.inner_radius_cm).max(1.0);
    (1.0 - (distance_cm - def.inner_radius_cm) / span).clamp(0.0, 1.0)
}

/// Damage an explosive deals to a character/structure at `distance_cm`.
pub fn explosive_damage_at(def: &ExplosiveDef, distance_cm: f32) -> f32 {
    def.explosion_damage * radial_falloff(def, distance_cm)
}

/// Damage an explosive deals to a structure of `tier` at `distance_cm`.
pub fn explosive_structure_damage(
    def: &ExplosiveDef,
    tier: StructureTier,
    distance_cm: f32,
) -> f32 {
    explosive_damage_at(def, distance_cm) * def.tier_multiplier(tier)
}

// ---------------------------------------------------------------------------
// Hitboxes (`BoneDamageAdjusters`, applied AFTER armor in `AdjustDamage`)
// ---------------------------------------------------------------------------

/// Bone/body region a hit landed on (`FHitResult.BoneName`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitBone {
    Body,
    Head,
    Shell,
    Wing,
    Tail,
    Leg,
}

/// Per-species bone multipliers (`FBoneDamageAdjuster` table entries).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeciesHitProfile {
    pub head: f32,
    pub body: f32,
    pub shell: f32,
    pub wing: f32,
    pub tail: f32,
    pub leg: f32,
}

impl SpeciesHitProfile {
    /// Default dino profile: headshots hurt, no shell special-case.
    pub const fn dino_default() -> Self {
        Self { head: 2.0, body: 1.0, shell: 1.0, wing: 1.0, tail: 1.0, leg: 1.0 }
    }

    /// Carbonemys (turtle): shell hits are mostly absorbed (`0.2x`).
    pub const fn carbonemys() -> Self {
        Self { head: 1.0, body: 1.0, shell: 0.2, wing: 1.0, tail: 1.0, leg: 1.0 }
    }

    /// Player profile: headshots deal `3.0x`.
    pub const fn player() -> Self {
        Self { head: 3.0, body: 1.0, shell: 1.0, wing: 1.0, tail: 1.0, leg: 1.0 }
    }

    #[inline]
    pub fn bone_multiplier(self, bone: HitBone) -> f32 {
        match bone {
            HitBone::Body => self.body,
            HitBone::Head => self.head,
            HitBone::Shell => self.shell,
            HitBone::Wing => self.wing,
            HitBone::Tail => self.tail,
            HitBone::Leg => self.leg,
        }
    }
}

/// Bone multiplier for a victim: players use the `3.0x` headshot profile,
/// turtles (`Carbonemys`/`Turtle`) the `0.2x` shell profile, other dinos the
/// species default (`2.0x` head).
pub fn victim_bone_multiplier(is_player: bool, species: &str, bone: HitBone) -> f32 {
    if is_player {
        return SpeciesHitProfile::player().bone_multiplier(bone);
    }
    if species.contains("Carbonemys") || species.contains("Turtle") {
        return SpeciesHitProfile::carbonemys().bone_multiplier(bone);
    }
    SpeciesHitProfile::dino_default().bone_multiplier(bone)
}

// ---------------------------------------------------------------------------
// Weapons (`AShooterWeapon`)
// ---------------------------------------------------------------------------

/// How a weapon delivers damage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeaponMode {
    Melee,
    /// Instant trace (`WeaponConfig` hitscan: pistols/rifles/shotguns).
    Hitscan,
    /// Gravity-affected projectile (bows).
    Projectile,
    /// Projectile that explodes on impact (rocket launcher).
    ExplosiveProjectile,
    /// Thrown explosive (grenade).
    Thrown,
    /// Placeable charge detonated remotely (C4).
    PlaceableExplosive,
    /// Grappling hook gun.
    Grapple,
}

/// Melee harvesting damage classes (`UPrimalHarvestingComponent` types).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarvestType {
    Pick,
    Hatchet,
    Sword,
    Pike,
    Club,
}

/// Static weapon definition matching `AShooterWeapon` CDO `WeaponConfig`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeaponDef {
    pub name: &'static str,
    pub mode: WeaponMode,
    /// Damage per pellet/projectile before armor/bone scaling.
    pub base_damage: f32,
    /// Pellets per shot (pump shotgun `9`, everything else `1`).
    pub pellets: u32,
    pub ammo_per_shot: u32,
    pub magazine_size: u32,
    pub reload_time_secs: f32,
    pub time_between_shots_secs: f32,
    pub durability_loss_per_shot: f32,
    /// Projectile muzzle velocity, cm/s (`0` for hitscan/melee).
    pub projectile_speed_cm_s: f32,
    /// Gravity scale for projectiles (`1.0` stock arrows).
    pub gravity_scale: f32,
    pub melee_range_cm: f32,
    pub melee_arc_deg: f32,
    pub harvest_type: Option<HarvestType>,
    pub damage_type: DamageTypeConfig,
    pub explosive: Option<ExplosiveDef>,
}

impl WeaponDef {
    fn base(name: &'static str, mode: WeaponMode, damage: f32) -> Self {
        Self {
            name,
            mode,
            base_damage: damage,
            pellets: 1,
            ammo_per_shot: 1,
            magazine_size: 0,
            reload_time_secs: 0.0,
            time_between_shots_secs: 0.0,
            durability_loss_per_shot: 0.0,
            projectile_speed_cm_s: 0.0,
            gravity_scale: 1.0,
            melee_range_cm: 0.0,
            melee_arc_deg: 0.0,
            harvest_type: None,
            damage_type: DamageTypeConfig::default(),
            explosive: None,
        }
    }

    /// Simple pistol: `50` hitscan damage, 6-round magazine.
    pub fn simple_pistol() -> Self {
        let mut w = Self::base("SimplePistol", WeaponMode::Hitscan, 50.0);
        w.magazine_size = 6;
        w.reload_time_secs = 2.0;
        w.time_between_shots_secs = 0.4;
        w.durability_loss_per_shot = 1.0;
        w.damage_type.is_melee = false;
        w
    }

    /// Longneck rifle (tranq darts): `26` damage, bolt-action cadence.
    pub fn longneck_rifle() -> Self {
        let mut w = Self::base("LongneckRifle", WeaponMode::Hitscan, 26.0);
        w.magazine_size = 1;
        w.reload_time_secs = 1.5;
        w.time_between_shots_secs = 1.8;
        w.durability_loss_per_shot = 1.0;
        w.damage_type = DamageTypeConfig::tranq_dart();
        w
    }

    /// Fabricated sniper rifle: `380` hitscan damage.
    pub fn fabricated_sniper() -> Self {
        let mut w = Self::base("FabricatedSniper", WeaponMode::Hitscan, 380.0);
        w.magazine_size = 5;
        w.reload_time_secs = 3.0;
        w.time_between_shots_secs = 1.5;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Pump shotgun: `9` pellets of `15` damage.
    pub fn pump_shotgun() -> Self {
        let mut w = Self::base("PumpShotgun", WeaponMode::Hitscan, 15.0);
        w.pellets = 9;
        w.magazine_size = 6;
        w.reload_time_secs = 3.5;
        w.time_between_shots_secs = 1.0;
        w.durability_loss_per_shot = 2.0;
        w
    }

    /// Primitive bow firing a normal arrow (`35` projectile damage).
    pub fn bow() -> Self {
        let mut w = Self::base("Bow", WeaponMode::Projectile, 35.0);
        w.magazine_size = 1;
        w.projectile_speed_cm_s = 3_000.0;
        w.time_between_shots_secs = 0.8;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Crossbow: faster, flatter arrow (`45` damage).
    pub fn crossbow() -> Self {
        let mut w = Self::base("Crossbow", WeaponMode::Projectile, 45.0);
        w.magazine_size = 1;
        w.reload_time_secs = 1.0;
        w.projectile_speed_cm_s = 4_500.0;
        w.time_between_shots_secs = 1.2;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Compound bow: fastest arrow (`55` damage).
    pub fn compound_bow() -> Self {
        let mut w = Self::base("CompoundBow", WeaponMode::Projectile, 55.0);
        w.magazine_size = 1;
        w.projectile_speed_cm_s = 6_000.0;
        w.time_between_shots_secs = 0.8;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Tranq arrow: `35` damage, instant `2.0x` torpor + `2.5x` over 4 s
    /// (the audited `DamageTypeConfig::tranq_arrow`).
    pub fn tranq_bow() -> Self {
        let mut w = Self::bow();
        w.name = "Bow_TranqArrow";
        w.damage_type = DamageTypeConfig::tranq_arrow();
        w
    }

    /// Stone pick: short melee, harvest type `Pick`.
    pub fn stone_pick() -> Self {
        let mut w = Self::base("StonePick", WeaponMode::Melee, 14.0);
        w.melee_range_cm = 250.0;
        w.melee_arc_deg = 90.0;
        w.harvest_type = Some(HarvestType::Pick);
        w.damage_type.is_melee = true;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Metal hatchet: melee, harvest type `Hatchet`.
    pub fn metal_hatchet() -> Self {
        let mut w = Self::base("MetalHatchet", WeaponMode::Melee, 22.0);
        w.melee_range_cm = 250.0;
        w.melee_arc_deg = 90.0;
        w.harvest_type = Some(HarvestType::Hatchet);
        w.damage_type.is_melee = true;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Metal sword: wider arc, harvest type `Sword`.
    pub fn metal_sword() -> Self {
        let mut w = Self::base("MetalSword", WeaponMode::Melee, 28.0);
        w.melee_range_cm = 300.0;
        w.melee_arc_deg = 130.0;
        w.harvest_type = Some(HarvestType::Sword);
        w.damage_type.is_melee = true;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Pike: longest melee reach, harvest type `Pike`.
    pub fn pike() -> Self {
        let mut w = Self::base("Pike", WeaponMode::Melee, 30.0);
        w.melee_range_cm = 400.0;
        w.melee_arc_deg = 60.0;
        w.harvest_type = Some(HarvestType::Pike);
        w.damage_type.is_melee = true;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Club: low lethal damage, high torpor (knockout weapon).
    pub fn club() -> Self {
        let mut w = Self::base("Club", WeaponMode::Melee, 6.0);
        w.melee_range_cm = 250.0;
        w.melee_arc_deg = 90.0;
        w.harvest_type = Some(HarvestType::Club);
        w.damage_type.is_melee = true;
        w.damage_type.damage_torpidity_mult = 3.0;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Bola: projectile that snares instead of damaging (`0` damage).
    pub fn bola() -> Self {
        let mut w = Self::base("Bola", WeaponMode::Projectile, 0.0);
        w.projectile_speed_cm_s = 4_000.0;
        w.durability_loss_per_shot = 0.0;
        w
    }

    /// Grappling hook gun (projectile anchor + tether).
    pub fn grappling_hook() -> Self {
        let mut w = Self::base("GrapplingHookGun", WeaponMode::Grapple, 0.0);
        w.magazine_size = 1;
        w.projectile_speed_cm_s = 5_000.0;
        w.time_between_shots_secs = 0.5;
        w.durability_loss_per_shot = 1.0;
        w
    }

    /// Frag grenade (thrown explosive projectile).
    pub fn frag_grenade() -> Self {
        let mut w = Self::base("FragGrenade", WeaponMode::Thrown, 0.0);
        w.projectile_speed_cm_s = 2_000.0;
        w.explosive = Some(ExplosiveDef::grenade());
        w
    }

    /// Rocket launcher projectile.
    pub fn rocket_launcher() -> Self {
        let mut w = Self::base("RocketLauncher", WeaponMode::ExplosiveProjectile, 0.0);
        w.magazine_size = 1;
        w.reload_time_secs = 2.0;
        w.projectile_speed_cm_s = 3_500.0;
        w.durability_loss_per_shot = 1.0;
        w.explosive = Some(ExplosiveDef::rocket());
        w
    }

    /// C4 charge (placed, remotely detonated).
    pub fn c4_charge() -> Self {
        let mut w = Self::base("C4Charge", WeaponMode::PlaceableExplosive, 0.0);
        w.explosive = Some(ExplosiveDef::c4());
        w
    }
}

/// Why a shot was refused (`AShooterWeapon::AllowedToFire` gates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FireReject {
    Cooldown,
    Reloading,
    EmptyMagazine,
    NoReserveAmmo,
    MagazineFull,
    MeleeWeapon,
    Broken,
}

/// One successful shot's resource consumption.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShotOutcome {
    pub pellets: u32,
    pub damage_per_pellet: f32,
    pub ammo_consumed: u32,
    pub durability_loss: f32,
    pub weapon_broke: bool,
}

/// Live weapon instance (`AShooterWeapon` + its `UPrimalItem` ammo/durability).
#[derive(Clone, Debug, PartialEq)]
pub struct WeaponInstance {
    pub def: WeaponDef,
    pub loaded_ammo: u32,
    pub durability: f32,
    pub max_durability: f32,
    pub cooldown_until: f64,
    pub reload_ready_at: Option<f64>,
    pending_reload_ammo: u32,
}

impl WeaponInstance {
    pub fn new(def: WeaponDef, max_durability: f32) -> Self {
        Self {
            def,
            loaded_ammo: def.magazine_size,
            durability: max_durability,
            max_durability,
            cooldown_until: 0.0,
            reload_ready_at: None,
            pending_reload_ammo: 0,
        }
    }

    /// Claim a due timer once. An inventory-backed weapon determines the
    /// actual take from the current stacks instead of the initial estimate.
    pub fn take_due_reload(&mut self, now: f64) -> Option<u32> {
        let ready_at = self.reload_ready_at?;
        if now < ready_at {
            return None;
        }
        self.reload_ready_at = None;
        Some(std::mem::take(&mut self.pending_reload_ammo))
    }

    /// Completes a reload whose time has come, moving ammo from `reserve`.
    pub fn tick_reload(&mut self, now: f64, reserve: &mut u32) -> bool {
        let Some(want) = self.take_due_reload(now) else { return false };
        let move_n = want.min(*reserve);
        self.loaded_ammo += move_n;
        *reserve -= move_n;
        true
    }

    /// `StartReload`: refuses when full or out of reserve; ammo lands at
    /// `now + reload_time_secs`.
    pub fn start_reload(&mut self, now: f64, reserve: u32) -> Result<f64, FireReject> {
        if self.loaded_ammo >= self.def.magazine_size && self.def.magazine_size > 0 {
            return Err(FireReject::MagazineFull);
        }
        if reserve == 0 {
            return Err(FireReject::NoReserveAmmo);
        }
        if self.reload_ready_at.is_some() {
            return Err(FireReject::Reloading);
        }
        let want = self.def.magazine_size.saturating_sub(self.loaded_ammo);
        self.pending_reload_ammo = want.min(reserve);
        let ready_at = now + self.def.reload_time_secs as f64;
        self.reload_ready_at = Some(ready_at);
        Ok(ready_at)
    }

    /// Fires one shot (hitscan/projectile/explosive/grapple), consuming
    /// ammo and durability. Melee goes through [`WeaponInstance::swing`].
    pub fn try_fire(&mut self, now: f64) -> Result<ShotOutcome, FireReject> {
        if self.def.mode == WeaponMode::Melee {
            return Err(FireReject::MeleeWeapon);
        }
        if self.durability <= 0.0 && self.max_durability > 0.0 {
            return Err(FireReject::Broken);
        }
        if now < self.cooldown_until {
            return Err(FireReject::Cooldown);
        }
        if self.reload_ready_at.is_some() {
            return Err(FireReject::Reloading);
        }
        let per_shot = self.def.ammo_per_shot.max(1);
        if self.loaded_ammo < per_shot {
            return Err(FireReject::EmptyMagazine);
        }
        self.loaded_ammo -= per_shot;
        self.durability = (self.durability - self.def.durability_loss_per_shot).max(0.0);
        self.cooldown_until = now + self.def.time_between_shots_secs as f64;
        Ok(ShotOutcome {
            pellets: self.def.pellets.max(1),
            damage_per_pellet: self.def.base_damage,
            ammo_consumed: per_shot,
            durability_loss: self.def.durability_loss_per_shot,
            weapon_broke: self.durability <= 0.0 && self.max_durability > 0.0,
        })
    }

    /// Melee swing gate (cooldown only; ammo/durability handled by caller
    /// via the returned loss). Returns durability loss for a swing.
    pub fn swing(&mut self, now: f64) -> Result<f32, FireReject> {
        if self.def.mode != WeaponMode::Melee {
            return Err(FireReject::MeleeWeapon);
        }
        if now < self.cooldown_until {
            return Err(FireReject::Cooldown);
        }
        self.durability = (self.durability - self.def.durability_loss_per_shot).max(0.0);
        self.cooldown_until = now + 0.5;
        Ok(self.def.durability_loss_per_shot)
    }
}

/// Melee swing arc test (`AddToMeleeSwingHurtList` reach/arc): target within
/// `melee_range_cm + target_radius` and within half the swing arc of facing.
pub fn melee_in_arc(
    def: &WeaponDef,
    attacker_pos: Vec3,
    attacker_yaw_deg: f32,
    target_pos: Vec3,
    target_radius_cm: f32,
) -> bool {
    let to_target = Vec3::new(target_pos.x - attacker_pos.x, target_pos.y - attacker_pos.y, 0.0);
    let dist = to_target.dist_2d(Vec3::ZERO);
    if dist > def.melee_range_cm + target_radius_cm {
        return false;
    }
    if dist <= 1.0 {
        return true;
    }
    let yaw_to_target = to_target.y.atan2(to_target.x).to_degrees();
    let mut diff = (yaw_to_target - attacker_yaw_deg) % 360.0;
    if diff > 180.0 {
        diff -= 360.0;
    } else if diff < -180.0 {
        diff += 360.0;
    }
    diff.abs() <= def.melee_arc_deg * 0.5
}

// ---------------------------------------------------------------------------
// Projectiles (`AShooterProjectile` movement: gravity-stepped, no drag)
// ---------------------------------------------------------------------------

/// Live projectile with semi-implicit Euler gravity integration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileState {
    pub id: u64,
    pub owner: u64,
    pub pos: Vec3,
    pub vel_cm_s: Vec3,
    pub gravity_scale: f32,
    pub damage: f32,
    pub damage_type: DamageTypeConfig,
    pub explosive: Option<ExplosiveDef>,
    pub age_secs: f32,
    pub max_lifetime_secs: f32,
    pub alive: bool,
}

impl ProjectileState {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        id: u64,
        origin: Vec3,
        direction: Vec3,
        speed_cm_s: f32,
        gravity_scale: f32,
        damage: f32,
        damage_type: DamageTypeConfig,
        explosive: Option<ExplosiveDef>,
    ) -> Self {
        let len = direction.dist(Vec3::ZERO).max(1e-5);
        let unit = Vec3::new(direction.x / len, direction.y / len, direction.z / len);
        Self {
            id,
            owner: 0,
            pos: origin,
            vel_cm_s: Vec3::new(
                unit.x * speed_cm_s,
                unit.y * speed_cm_s,
                unit.z * speed_cm_s,
            ),
            gravity_scale,
            damage,
            damage_type,
            explosive,
            age_secs: 0.0,
            max_lifetime_secs: 10.0,
            alive: true,
        }
    }

    pub fn with_owner(mut self, owner: u64) -> Self {
        self.owner = owner;
        self
    }

    /// Advances one step; returns the previous position for segment tests.
    pub fn step(&mut self, dt: f32) -> Vec3 {
        let prev = self.pos;
        if !self.alive || dt <= 0.0 {
            return prev;
        }
        self.vel_cm_s.z -= GRAVITY_CM_S2 * self.gravity_scale * dt;
        self.pos = Vec3::new(
            self.pos.x + self.vel_cm_s.x * dt,
            self.pos.y + self.vel_cm_s.y * dt,
            self.pos.z + self.vel_cm_s.z * dt,
        );
        self.age_secs += dt;
        if self.age_secs >= self.max_lifetime_secs {
            self.alive = false;
        }
        prev
    }
}

/// Segment-vs-sphere test for a projectile step (`prev -> next` against a
/// target sphere). Returns the segment parameter `t in [0, 1]` of first
/// contact, or `None`.
pub fn segment_hits_sphere(prev: Vec3, next: Vec3, center: Vec3, radius_cm: f32) -> Option<f32> {
    let d = Vec3::new(next.x - prev.x, next.y - prev.y, next.z - prev.z);
    let f = Vec3::new(prev.x - center.x, prev.y - center.y, prev.z - center.z);
    let a = d.x * d.x + d.y * d.y + d.z * d.z;
    if a <= 1e-9 {
        return if f.dist(Vec3::ZERO) <= radius_cm { Some(0.0) } else { None };
    }
    let b = 2.0 * (f.x * d.x + f.y * d.y + f.z * d.z);
    let c = f.x * f.x + f.y * f.y + f.z * f.z - radius_cm * radius_cm;
    if c <= 0.0 {
        return Some(0.0);
    }
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / (2.0 * a);
    if (0.0..=1.0).contains(&t) { Some(t) } else { None }
}

// ---------------------------------------------------------------------------
// Torpor over time, KO/wake, consumables
// ---------------------------------------------------------------------------

/// Player KO threshold: `50 + clamp(0.5 * Fortitude, 0, 199)`, capped by the
/// `min(max_torpor * 0.25, 50)` term from `UpdatedCurrentStatusValue`
/// (`0x14056ec70`); dinos knock out at their full `max_torpor`.
pub fn ko_threshold(status: &CharacterStatus) -> f32 {
    let max_torp = status.max_values[Stat::Torpidity.index()];
    if status.defaults.is_dino {
        max_torp
    } else {
        let fort = status.current_values[Stat::TemperatureFortitude.index()].max(0.0);
        (max_torp * 0.25).min(50.0) + (fort * 0.5).clamp(0.0, 199.0)
    }
}

/// Whether the survivor should wake: players below `50` torpor, dinos at `0`.
pub fn should_wake(status: &CharacterStatus) -> bool {
    let torp = status.current_values[Stat::Torpidity.index()];
    if status.defaults.is_dino {
        torp <= 0.0
    } else {
        torp < 50.0
    }
}

/// Ongoing torpor-over-time effect (tranq DoT, narcotic, narcoberry).
/// Applied through `CharacterStatus::adjust_torpor_delta`, so Fortitude
/// resistance and starvation/dehydration multipliers apply per tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TorporDot {
    pub remaining_torpor: f32,
    pub remaining_secs: f32,
}

impl TorporDot {
    /// Adds `total_torpor` delivered evenly over `duration_secs`
    /// (stacking with any active DoT by extending both pools).
    pub fn add(&mut self, total_torpor: f32, duration_secs: f32) {
        if total_torpor <= 0.0 || duration_secs <= 0.0 {
            return;
        }
        // Blend: keep a single pool flattened over the longer horizon.
        let horizon = (self.remaining_secs + duration_secs).max(duration_secs);
        self.remaining_torpor += total_torpor;
        self.remaining_secs = horizon;
    }

    pub fn rate_per_sec(&self) -> f32 {
        if self.remaining_secs > 0.0 {
            self.remaining_torpor / self.remaining_secs
        } else {
            0.0
        }
    }

    pub fn is_active(&self) -> bool {
        self.remaining_torpor > 0.0 && self.remaining_secs > 0.0
    }

    /// Applies this tick's torpor to `status`; returns torpor applied.
    pub fn tick(&mut self, status: &mut CharacterStatus, dt: f32, now: f64) -> f32 {
        if !self.is_active() || dt <= 0.0 {
            return 0.0;
        }
        let step_secs = dt.min(self.remaining_secs);
        let amount = self.rate_per_sec() * step_secs;
        let adjusted = status.adjust_torpor_delta(amount);
        status.modify_stat(Stat::Torpidity, adjusted, now);
        self.remaining_torpor = (self.remaining_torpor - amount).max(0.0);
        self.remaining_secs = (self.remaining_secs - step_secs).max(0.0);
        if self.remaining_torpor <= 0.0 {
            self.remaining_secs = 0.0;
        }
        amount
    }
}

/// Consumable items with torpor/status effects (`UPrimalItem` use effects).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Consumable {
    Narcotic,
    Narcoberry,
    Stimberry,
}

/// Applies a consumable: narcotic/narcoberry feed the torpor DoT pool,
/// stimberry instantly removes torpor (through the Fortitude decrease
/// multiplier) and drains water.
pub fn apply_consumable(
    status: &mut CharacterStatus,
    dot: &mut TorporDot,
    kind: Consumable,
    now: f64,
) {
    match kind {
        Consumable::Narcotic => dot.add(NARCOTIC_TORPOR, NARCOTIC_SECS),
        Consumable::Narcoberry => dot.add(NARCOBERRY_TORPOR, NARCOBERRY_SECS),
        Consumable::Stimberry => {
            let adjusted = status.adjust_torpor_delta(STIMBERRY_TORPOR);
            status.modify_stat(Stat::Torpidity, adjusted, now);
            status.modify_stat(Stat::Water, -STIMBERRY_WATER_DRAIN, now);
        }
    }
}

// ---------------------------------------------------------------------------
// Buff factories (`APrimalBuff` CDO defaults for the named stock buffs)
// ---------------------------------------------------------------------------

/// Named buff kinds implemented by the full combat layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuffKind {
    Bola,
    MegaRabies,
    Poison,
    Frozen,
    OnFire,
    Bleeding,
    CryoSickness,
    ShadowSteak,
    CalienSoup,
    LazarusChowder,
}

impl BuffKind {
    pub fn class_name(self) -> &'static str {
        match self {
            Self::Bola => "PrimalBuff_Bola_C",
            Self::MegaRabies => "PrimalBuff_MegaRabies_C",
            Self::Poison => "PrimalBuff_Poison_C",
            Self::Frozen => "PrimalBuff_Frozen_C",
            Self::OnFire => "PrimalBuff_OnFire_C",
            Self::Bleeding => "PrimalBuff_Bleed_C",
            Self::CryoSickness => "PrimalBuff_CryoSickness_C",
            Self::ShadowSteak => "PrimalBuff_ShadowSteakSauted_C",
            Self::CalienSoup => "PrimalBuff_CalienSoup_C",
            Self::LazarusChowder => "PrimalBuff_LazarusChowder_C",
        }
    }

    pub fn is_debuff(self) -> bool {
        matches!(
            self,
            Self::Bola
                | Self::MegaRabies
                | Self::Poison
                | Self::Frozen
                | Self::OnFire
                | Self::Bleeding
                | Self::CryoSickness
        )
    }
}

/// Stock-flavoured `BuffDef` for a [`BuffKind`]: durations/effects are the
/// ASE CDO values the brief calls out (bola `30 s`, food buffs, DoTs).
pub fn buff_def(kind: BuffKind) -> BuffDef {
    let health = Stat::Health.index();
    let oxygen = Stat::Oxygen.index();
    match kind {
        BuffKind::Bola => {
            let mut d = BuffDef::new(BuffKind::Bola.class_name(), BOLA_DURATION_SECS);
            d.stack_policy = BuffStackPolicy::RejectIfActive;
            d.prevent_attack = true;
            d.prevent_jump = true;
            d.unsubmerged_speed_mult = 0.0;
            d
        }
        BuffKind::MegaRabies => {
            let mut d = BuffDef::new(BuffKind::MegaRabies.class_name(), 60.0);
            d.melee_damage_mult = 1.5;
            d.receive_damage_mult = 1.5;
            d.unsubmerged_speed_mult = 1.25;
            d
        }
        BuffKind::Poison => {
            let mut d = BuffDef::new(BuffKind::Poison.class_name(), 10.0);
            d.values_to_add_per_sec[health] = -5.0;
            d
        }
        BuffKind::Frozen => {
            let mut d = BuffDef::new(BuffKind::Frozen.class_name(), 5.0);
            d.prevent_attack = true;
            d.prevent_jump = true;
            d.unsubmerged_speed_mult = 0.0;
            d.submerged_speed_mult = 0.0;
            d
        }
        BuffKind::OnFire => {
            let mut d = BuffDef::new(BuffKind::OnFire.class_name(), 5.0);
            d.values_to_add_per_sec[health] = -10.0;
            d
        }
        BuffKind::Bleeding => {
            let mut d = BuffDef::new(BuffKind::Bleeding.class_name(), 30.0);
            d.stack_policy = BuffStackPolicy::StackUpTo(5);
            d.values_to_add_per_sec[health] = -2.0;
            d.unsubmerged_speed_mult = 0.9;
            d
        }
        BuffKind::CryoSickness => {
            let mut d = BuffDef::new(BuffKind::CryoSickness.class_name(), 120.0);
            d.stamina_drain_mult = 2.0;
            d.unsubmerged_speed_mult = 0.8;
            d.submerged_speed_mult = 0.8;
            d
        }
        BuffKind::ShadowSteak => {
            // Cold-resistant cooked food: big hypo insulation for 15 min.
            let mut d = BuffDef::new(BuffKind::ShadowSteak.class_name(), 900.0);
            d.add_hypo_insulation = 80.0;
            d
        }
        BuffKind::CalienSoup => {
            // Heat-resistant cooked food: big hyper insulation for 15 min.
            let mut d = BuffDef::new(BuffKind::CalienSoup.class_name(), 900.0);
            d.add_hyper_insulation = 80.0;
            d
        }
        BuffKind::LazarusChowder => {
            // Oxygen saver: halved oxygen drain, oxygen regen, 15 min.
            let mut d = BuffDef::new(BuffKind::LazarusChowder.class_name(), 900.0);
            d.oxygen_drain_mult = 0.5;
            d.values_to_add_per_sec[oxygen] = 2.0;
            d
        }
    }
}

/// All debuff class names (for cleansing).
pub const DEBUFF_CLASSES: [BuffKind; 7] = [
    BuffKind::Bola,
    BuffKind::MegaRabies,
    BuffKind::Poison,
    BuffKind::Frozen,
    BuffKind::OnFire,
    BuffKind::Bleeding,
    BuffKind::CryoSickness,
];

/// Cleansing (`Lazarus`/antidote-style): removes every active debuff,
/// returns how many were removed.
pub fn cleanse_debuffs(buffs: &mut BuffContainer) -> usize {
    let mut removed = 0;
    for kind in DEBUFF_CLASSES {
        if buffs.remove_buff(kind.class_name()) {
            removed += 1;
        }
    }
    removed
}

// ---------------------------------------------------------------------------
// Grapple (`AShooterWeapon` grapple state: anchor, tether length, reel)
// ---------------------------------------------------------------------------

/// Active grappling-hook tether between owner and anchor point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrappleState {
    pub anchor: Vec3,
    pub owner_pos: Vec3,
    /// Current tether length in cm (shrinks while reeling).
    pub rope_length_cm: f32,
}

impl GrappleState {
    pub fn attach(anchor: Vec3, owner_pos: Vec3) -> Self {
        Self {
            anchor,
            owner_pos,
            rope_length_cm: anchor.dist(owner_pos),
        }
    }

    /// Reels the owner toward the anchor; returns the new owner position.
    /// Movement is capped at `GRAPPLE_REEL_SPEED_CM_S * dt` and by the
    /// straight-line distance to the anchor.
    pub fn reel_in(&mut self, dt: f32) -> Vec3 {
        if dt <= 0.0 {
            return self.owner_pos;
        }
        let to_anchor = Vec3::new(
            self.anchor.x - self.owner_pos.x,
            self.anchor.y - self.owner_pos.y,
            self.anchor.z - self.owner_pos.z,
        );
        let dist = to_anchor.dist(Vec3::ZERO);
        if dist <= 1.0 {
            self.rope_length_cm = dist;
            return self.owner_pos;
        }
        let step = (GRAPPLE_REEL_SPEED_CM_S * dt).min(dist);
        let unit = Vec3::new(to_anchor.x / dist, to_anchor.y / dist, to_anchor.z / dist);
        self.owner_pos = Vec3::new(
            self.owner_pos.x + unit.x * step,
            self.owner_pos.y + unit.y * step,
            self.owner_pos.z + unit.z * step,
        );
        self.rope_length_cm = self.anchor.dist(self.owner_pos);
        self.owner_pos
    }
}

// ---------------------------------------------------------------------------
// Death, corpses, death bags, respawn (`APrimalCharacter::Die`)
// ---------------------------------------------------------------------------

/// One dropped inventory stack carried into a death bag.
#[derive(Clone, Debug, PartialEq)]
pub struct DroppedItem {
    pub class_name: String,
    pub quantity: u32,
    pub durability: f32,
}

/// Lootable corpse left by `Die()` (harvestable for meat/hide etc.).
#[derive(Clone, Debug, PartialEq)]
pub struct Corpse {
    pub owner_id: u64,
    pub species: String,
    pub location: Vec3,
    pub created_at: f64,
    /// `(item class, quantity)` harvest yields.
    pub harvest_yields: Vec<(String, u32)>,
}

/// Player death bag (`ADeathItemCache`): holds the full dropped inventory
/// for [`DEATH_BAG_LIFETIME_SECS`] (30 min).
#[derive(Clone, Debug, PartialEq)]
pub struct DeathBag {
    pub owner_id: u64,
    pub location: Vec3,
    pub created_at: f64,
    pub expires_at: f64,
    pub items: Vec<DroppedItem>,
}

impl DeathBag {
    pub fn is_expired(&self, now: f64) -> bool {
        now >= self.expires_at
    }
}

/// Everything `Die()` produced.
#[derive(Clone, Debug, PartialEq)]
pub struct DeathOutcome {
    pub corpse: Corpse,
    pub death_bag: Option<DeathBag>,
    /// Tribe-log / kill-feed line (`"<victim> was killed by <killer>"`).
    pub tribe_log_entry: String,
}

// ---------------------------------------------------------------------------
// Combatant: status + buffs + torpor DoT + armor + death state
// ---------------------------------------------------------------------------

/// One equipped armor piece (player armor) or the saddle (dino).
/// `armor` is the piece's armor rating; durability is consumed from the
/// blocked-damage pool computed by [`resolve_damage`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmorPiece {
    pub slot: &'static str,
    pub armor: f32,
    pub durability: f32,
    pub max_durability: f32,
}

/// Environment for one full combatant tick (extends `StatusTickInput` with
/// heat sources and melee/exhaustion inputs).
#[derive(Clone, Copy, Debug)]
pub struct CombatTickEnv {
    pub now: f64,
    pub dt: f32,
    pub ambient_temperature_c: f32,
    /// Heat from nearby campfires/forges, added to ambient temperature.
    pub heat_source_c: f32,
    /// Cooling from air conditioners / tek forcefields, subtracted.
    pub cooling_c: f32,
    pub is_moving: bool,
    pub is_running: bool,
    pub is_swimming: bool,
    pub is_submerged: bool,
    pub is_melee_attacking: bool,
    pub inventory_weight: f32,
}

impl Default for CombatTickEnv {
    fn default() -> Self {
        Self {
            now: 0.0,
            dt: 0.0,
            ambient_temperature_c: 22.0,
            heat_source_c: 0.0,
            cooling_c: 0.0,
            is_moving: false,
            is_running: false,
            is_swimming: false,
            is_submerged: false,
            is_melee_attacking: false,
            inventory_weight: 0.0,
        }
    }
}

/// Summary of one [`Combatant::tick_combat`] step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CombatTickOutput {
    pub status: StatusTickResult,
    pub torpor_dot_applied: f32,
    pub exhausted_torpor_applied: f32,
    pub xp_granted: f32,
    pub expired_buffs: Vec<String>,
    pub fell_unconscious: bool,
    pub woke_up: bool,
    pub died: bool,
}

/// Result of applying one weapon hit to a [`Combatant`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HitOutcome {
    pub damage: DamageResult,
    pub knocked_out: bool,
    pub died: bool,
}

/// A survivor/dino with everything combat needs: status, buffs, torpor DoT,
/// armor pieces, bola immunity, position, and death state.
#[derive(Clone, Debug)]
pub struct Combatant {
    pub id: u64,
    pub name: String,
    pub species: String,
    pub status: CharacterStatus,
    pub buffs: BuffContainer,
    pub torpor_dot: TorporDot,
    pub armor_pieces: Vec<ArmorPiece>,
    pub saddle_armor: f32,
    pub drag_weight: f32,
    pub is_boss: bool,
    pub mate_boosted: bool,
    pub rider_imprint_quality: f32,
    pub resistance_mult: f32,
    pub position: Vec3,
    pub radius_cm: f32,
    pub armor_hypo_insulation: f32,
    pub armor_hyper_insulation: f32,
    pub bola_immune_until: f64,
    pub dead: bool,
    /// Inventory stacks that will drop into the death bag on death.
    pub dropped_items: Vec<DroppedItem>,
    /// Corpse harvest yields used when this combatant dies.
    pub harvest_yields: Vec<(String, u32)>,
}

impl Combatant {
    pub fn new(
        id: u64,
        name: impl Into<String>,
        species: impl Into<String>,
        status: CharacterStatus,
    ) -> Self {
        let is_dino = status.defaults.is_dino;
        Self {
            id,
            name: name.into(),
            species: species.into(),
            status,
            buffs: BuffContainer::new(),
            torpor_dot: TorporDot::default(),
            armor_pieces: Vec::new(),
            saddle_armor: 0.0,
            drag_weight: 0.0,
            is_boss: false,
            mate_boosted: false,
            rider_imprint_quality: 0.0,
            resistance_mult: 1.0,
            position: Vec3::ZERO,
            radius_cm: if is_dino { 200.0 } else { PLAYER_RADIUS_CM },
            armor_hypo_insulation: 0.0,
            armor_hyper_insulation: 0.0,
            bola_immune_until: f64::NEG_INFINITY,
            dead: false,
            dropped_items: Vec::new(),
            harvest_yields: Vec::new(),
        }
    }

    pub fn target_kind(&self) -> BuffTargetKind {
        let is_dino = self.status.defaults.is_dino;
        BuffTargetKind {
            is_player: !is_dino,
            is_dino,
            is_wild_dino: is_dino && !self.status.is_tamed,
            is_boss_dino: self.is_boss,
        }
    }

    /// Total equipped armor rating (player pieces summed, or saddle armor).
    pub fn total_armor(&self) -> f32 {
        if self.status.defaults.is_dino {
            self.saddle_armor
        } else {
            self.armor_pieces.iter().map(|p| p.armor).sum()
        }
    }

    /// Consumes `loss` durability across armor pieces proportionally to
    /// each piece's armor share (`ConsumeArmorDurability` pool).
    fn consume_armor_durability(&mut self, loss: f32) {
        if loss <= 0.0 || self.status.defaults.is_dino {
            return;
        }
        let total: f32 = self.armor_pieces.iter().map(|p| p.armor).sum();
        if total <= 0.0 {
            return;
        }
        for piece in &mut self.armor_pieces {
            let share = loss * (piece.armor / total);
            piece.durability = (piece.durability - share).max(0.0);
        }
    }

    /// Applies one weapon hit: builds a [`DamageInput`] from victim context
    /// (armor, mate boost, imprint, buff multipliers, bone multiplier),
    /// resolves it through the audited pipeline, consumes armor durability,
    /// registers torpor-over-time, and reports KO/death transitions.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_hit(
        &mut self,
        base_damage: f32,
        damage_type: DamageTypeConfig,
        bone: HitBone,
        attacker_melee_display: f32,
        attacker_mate_boosted: bool,
        attacker_rider_imprint_quality: f32,
        armor_cfg: &ArmorConfig,
        now: f64,
    ) -> HitOutcome {
        if self.dead || base_damage <= 0.0 {
            return HitOutcome::default();
        }
        let was_unconscious = self.status.flags.unconscious;
        let input = DamageInput {
            base_damage,
            attacker_melee_display,
            attacker_buff_damage_mult: 1.0,
            attacker_rider_imprint_quality,
            attacker_mate_boosted,
            victim_is_dino: self.status.defaults.is_dino,
            victim_armor: self.total_armor(),
            victim_buff_receive_mult: self.buffs.combined_receive_damage_mult(),
            victim_rider_imprint_quality: self.rider_imprint_quality,
            victim_mate_boosted: self.mate_boosted,
            victim_resistance_mult: self.resistance_mult,
            bone_multiplier: victim_bone_multiplier(
                !self.status.defaults.is_dino,
                &self.species,
                bone,
            ),
            victim_torpor_scale: 1.0,
            is_point_damage: !damage_type.is_melee,
            damage_type,
        };
        let result = apply_damage_to_status(&mut self.status, &input, armor_cfg, now);
        self.consume_armor_durability(result.armor_durability_loss);
        if result.over_time_torpor > 0.0 && damage_type.torpor_over_time_secs > 0.0 {
            self.torpor_dot.add(result.over_time_torpor, damage_type.torpor_over_time_secs);
        }
        let knocked_out = !was_unconscious && self.status.flags.unconscious;
        let died = self.status.current_values[Stat::Health.index()] <= 0.0;
        HitOutcome { damage: result, knocked_out, died }
    }

    /// Attempts a bola snare: succeeds only when `drag_weight <= 150`,
    /// the victim is not a boss, and the `10 s` post-snare immunity has
    /// lapsed. On success applies the 30 s `PrimalBuff_Bola_C` and sets
    /// immunity until `now + 30 + 10`.
    pub fn try_bola(&mut self, now: f64, causer_id: u64) -> bool {
        if self.dead || self.is_boss {
            return false;
        }
        if self.drag_weight > BOLA_MAX_DRAG_WEIGHT {
            return false;
        }
        if now < self.bola_immune_until {
            return false;
        }
        if !self.buffs.add_buff(buff_def(BuffKind::Bola), self.target_kind(), causer_id) {
            return false;
        }
        self.bola_immune_until = now + (BOLA_DURATION_SECS + BOLA_IMMUNITY_SECS) as f64;
        true
    }

    pub fn bola_immune(&self, now: f64) -> bool {
        now < self.bola_immune_until
    }

    /// Full survivor tick: buffs -> status (temperature/oxygen/food/water/
    /// stamina/encumbrance/regeneration) -> torpor DoT -> exhaustion torpor
    /// -> KO/wake/death transitions.
    pub fn tick_combat(&mut self, env: &CombatTickEnv) -> CombatTickOutput {
        let mut out = CombatTickOutput::default();
        if self.dead || env.dt <= 0.0 {
            return out;
        }
        // 1. Buffs tick (durations, XP, chained deactivation, expiry).
        let buff_out = self.buffs.tick(env.dt);
        out.xp_granted = buff_out.xp_granted;
        out.expired_buffs = buff_out.expired_classes.clone();
        let buff_deltas_per_sec: [f32; STAT_COUNT] = if env.dt > 0.0 {
            let mut arr = [0.0f32; STAT_COUNT];
            for (slot, total) in arr.iter_mut().zip(buff_out.status_deltas) {
                *slot = total / env.dt;
            }
            arr
        } else {
            [0.0; STAT_COUNT]
        };

        // 2. Status tick with buff-derived multipliers/insulation and the
        //    heat-source-adjusted ambient temperature.
        let (hypo_buff, hyper_buff) = self.buffs.combined_insulation();
        let input = StatusTickInput {
            world_time: env.now,
            ambient_temperature_c: env.ambient_temperature_c + env.heat_source_c
                - env.cooling_c,
            armor_hypo_insulation: self.armor_hypo_insulation,
            armor_hyper_insulation: self.armor_hyper_insulation,
            buff_hypo_insulation: hypo_buff,
            buff_hyper_insulation: hyper_buff,
            is_moving: env.is_moving,
            is_running: env.is_running,
            is_swimming: env.is_swimming,
            is_submerged: env.is_submerged,
            inventory_weight: env.inventory_weight,
            buff_status_deltas_per_sec: buff_deltas_per_sec,
            buff_food_consumption_mult: self
                .buffs
                .active
                .iter()
                .fold(1.0f32, |acc, b| acc * b.def.food_consumption_mult.powi(b.stacks as i32)),
            buff_water_consumption_mult: self
                .buffs
                .active
                .iter()
                .fold(1.0f32, |acc, b| acc * b.def.water_consumption_mult.powi(b.stacks as i32)),
            buff_stamina_drain_mult: self
                .buffs
                .active
                .iter()
                .fold(1.0f32, |acc, b| acc * b.def.stamina_drain_mult.powi(b.stacks as i32)),
            buff_oxygen_drain_mult: self
                .buffs
                .active
                .iter()
                .fold(1.0f32, |acc, b| acc * b.def.oxygen_drain_mult.powi(b.stacks as i32)),
            ..Default::default()
        };
        out.status = self.status.tick_status(env.dt, &input);

        // 3. Torpor over time (tranq/narcotics), then KO transition.
        out.torpor_dot_applied = self.torpor_dot.tick(&mut self.status, env.dt, env.now);
        let was_unconscious = self.status.flags.unconscious;
        if !was_unconscious
            && self.status.current_values[Stat::Torpidity.index()] >= ko_threshold(&self.status)
            && ko_threshold(&self.status) > 0.0
        {
            self.status.flags.unconscious = true;
            out.status.fell_unconscious = true;
        }

        // 4. Exhaustion: stamina empty while sprinting/swimming/meleeing
        //    builds torpor.
        let stamina = self.status.current_values[Stat::Stamina.index()];
        let exhausting = stamina <= 0.0
            && (env.is_running || env.is_swimming || env.is_melee_attacking)
            && !self.status.flags.unconscious;
        if exhausting {
            let amount = EXHAUSTED_TORPOR_PER_SEC * env.dt;
            let adjusted = self.status.adjust_torpor_delta(amount);
            let before = self.status.current_values[Stat::Torpidity.index()];
            self.status.modify_stat(Stat::Torpidity, adjusted, env.now);
            out.exhausted_torpor_applied =
                self.status.current_values[Stat::Torpidity.index()] - before;
            if !self.status.flags.unconscious
                && self.status.current_values[Stat::Torpidity.index()]
                    >= ko_threshold(&self.status)
                && ko_threshold(&self.status) > 0.0
            {
                self.status.flags.unconscious = true;
                out.status.fell_unconscious = true;
            }
        }

        // 5. Wake transition (player `< 50` torpor, dino `0`).
        if self.status.flags.unconscious && should_wake(&self.status) {
            self.status.flags.unconscious = false;
            out.status.woke_up = true;
        }
        out.fell_unconscious = out.status.fell_unconscious;
        out.woke_up = out.status.woke_up;

        // 6. Death.
        out.died = self.status.current_values[Stat::Health.index()] <= 0.0;
        out
    }

    /// `APrimalCharacter::Die` (`0x1404c35c0`): gated on being alive with
    /// `health <= 0` (or explicit suicide via `force`). Produces the
    /// harvestable corpse and, for players, the 30-minute death bag holding
    /// the full dropped inventory; clears buffs and marks the combatant dead.
    pub fn die(&mut self, killer_name: &str, now: f64, force: bool) -> Option<DeathOutcome> {
        if self.dead {
            return None;
        }
        let lethal = self.status.current_values[Stat::Health.index()] <= 0.0;
        if !lethal && !force {
            return None;
        }
        self.dead = true;
        self.status.flags.unconscious = false;
        self.buffs.active.clear();
        self.torpor_dot = TorporDot::default();

        let corpse = Corpse {
            owner_id: self.id,
            species: self.species.clone(),
            location: self.position,
            created_at: now,
            harvest_yields: self.harvest_yields.clone(),
        };
        let is_player = !self.status.defaults.is_dino;
        let death_bag = if is_player {
            let items = std::mem::take(&mut self.dropped_items);
            Some(DeathBag {
                owner_id: self.id,
                location: self.position,
                created_at: now,
                expires_at: now + DEATH_BAG_LIFETIME_SECS,
                items,
            })
        } else {
            None
        };
        let tribe_log_entry = if killer_name.is_empty() {
            format!("{} died", self.name)
        } else {
            format!("{} was killed by {}", self.name, killer_name)
        };
        Some(DeathOutcome { corpse, death_bag, tribe_log_entry })
    }

    /// Respawn state reset: full stats, zero torpor, no buffs/DoT/death.
    pub fn respawn(&mut self) {
        self.dead = false;
        self.buffs.active.clear();
        self.torpor_dot = TorporDot::default();
        self.bola_immune_until = f64::NEG_INFINITY;
        self.status.set_all_stats_to_max();
        self.status.current_values[Stat::Torpidity.index()] = 0.0;
        self.status.flags = Default::default();
    }
}

/// Convenience: resolve a single weapon pellet without a full combatant
/// (mirrors the `resolve_damage` call in [`Combatant::apply_hit`]).
#[allow(clippy::too_many_arguments)]
pub fn resolve_weapon_hit(
    def: &WeaponDef,
    base_damage: f32,
    victim_armor: f32,
    victim_is_dino: bool,
    bone_multiplier: f32,
    victim_fortitude: f32,
    victim_fortitude_torpor_resistance: f32,
    armor_cfg: &ArmorConfig,
) -> DamageResult {
    let input = DamageInput {
        base_damage,
        victim_is_dino,
        victim_armor,
        bone_multiplier,
        is_point_damage: !def.damage_type.is_melee,
        damage_type: def.damage_type,
        ..Default::default()
    };
    resolve_damage(&input, victim_fortitude, victim_fortitude_torpor_resistance, armor_cfg)
}

/// Default stat multipliers for a freshly registered survivor (used by RPC
/// level-up handling).
pub fn default_stat_multipliers() -> StatMultipliers {
    StatMultipliers::official_defaults()
}
