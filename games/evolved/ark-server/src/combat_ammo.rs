//! Weapon ammo state machine ported branch-for-branch from the decompiled stock
//! server (`openark pdb server src ...`, ShooterGameServer):
//!
//! * `AShooterWeapon::UseAmmo(int)` — clip decrement + optional `ConsumeAmmoItem`.
//! * `AShooterWeapon::ReloadWeapon()` — clip/reserve move + optional consume-on-reload.
//! * `AShooterWeapon::ConsumeAmmoItem(int)` — `IncrementItemTemplateQuantity(inv,
//!   WeaponAmmoItemTemplate, -n)` over stacks of the ONE loaded template class.
//! * `AShooterWeapon::RefreshAmmoItemQuantity()` — `CurrentAmmo` (reserve) is always
//!   re-derived from the inventory quantity of the loaded template class.
//! * `AShooterWeapon::CanReload()` — reload gate.
//! * `APlayerController::ServerUpdateCamera_Implementation` — camera cache decode
//!   (Yaw = packed>>16, Pitch = packed&0xFFFF, ×360/65536) feeding
//!   `GetAdjustedAim` (view-point direction) and the `ServerFireProjectile`
//!   origin/angle clamps (`ServerMaxProjectileOriginError ×1.5` from the muzzle,
//!   `ServerMaxProjectileAngleError ×1.25` per axis from the adjusted aim).
//!
//! The loaded ammo type is the weapon's `WeaponAmmoItemTemplate`: set from the
//! weapon Blueprint CDO at equip, changed by `ServerUseItemWithItem` (ammo item
//! used onto the weapon item — stock `LocalUseItemOntoItem`). Damage/torpor type
//! follows the loaded template ONLY, never "any tranq ammo somewhere in the bag".

use ark_gameplay::combat::DamageTypeConfig;
use ark_gameplay::inventory::PrimalItem;
use ark_gameplay::Vec3;

use crate::cdo_compiler::{WeaponAmmoCdoFacts, name_has_exact_token};

/// Which ammo item classes a weapon family can load (stock `WeaponAmmoItemTemplate`
/// candidates per weapon Blueprint). Consume/reserve counts ONLY ever sum the
/// loaded class; this list exists to validate a load/switch target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AmmoFamily {
    Bow,
    Rifle,
    PistolShotgun,
    Rocket,
    None,
}

pub fn ammo_family_for_weapon(weapon_class: &str) -> AmmoFamily {
    let lower = weapon_class.to_ascii_lowercase();
    if crate::cdo_compiler::name_has_any_token(
        &lower,
        &["weaponbow", "weaponcrossbow", "weaponcompoundbow"],
    ) {
        AmmoFamily::Bow
    } else if crate::cdo_compiler::name_has_any_token(
        &lower,
        &["weapononeshotrifle", "weaponrifle", "weaponsniper", "weaponmachinedsniper", "weaponlongneck"],
    ) {
        AmmoFamily::Rifle
    } else if crate::cdo_compiler::name_has_any_token(
        &lower,
        &["weapongun", "weaponmachinedpistol", "weaponshotgun", "weaponmachinedshotgun", "weaponpistol"],
    ) {
        AmmoFamily::PistolShotgun
    } else if crate::cdo_compiler::name_has_token(&lower, "weaponrocketlauncher") {
        AmmoFamily::Rocket
    } else {
        AmmoFamily::None
    }
}

/// Eligible ammo item class tokens per family (same stacks stock counts in
/// `GetItemTemplateQuantity` for each weapon's template candidates).
pub fn ammo_class_matches_family(family: AmmoFamily, item_class: &str) -> bool {
    match family {
        AmmoFamily::Bow => crate::cdo_compiler::name_has_any_token(
            item_class,
            &["arrowstone", "arrowtranq", "arrowflame", "compoundbowarrow", "grapplinghook"],
        ),
        AmmoFamily::Rifle => crate::cdo_compiler::name_has_any_token(
            item_class,
            &["simpleriflebullet", "tranqdart", "refinedtranqdart", "advancedriflebullet", "advancedsniperbullet"],
        ),
        AmmoFamily::PistolShotgun => crate::cdo_compiler::name_has_any_token(
            item_class,
            &["simplebullet", "advancedbullet", "simpleshotgunbullet"],
        ),
        AmmoFamily::Rocket => crate::cdo_compiler::name_has_any_token(item_class, &["rocketammo", "rocket"]),
        AmmoFamily::None => false,
    }
}

/// Case-insensitive exact leaf-class identity (stock compares `UClass*` identity
/// between the template and each stack's class — one ammo TYPE, any stack of it).
pub fn same_item_class(a: &str, b: &str) -> bool {
    fn leaf(s: &str) -> &str {
        s.rsplit(['.', '/']).next().unwrap_or(s).trim()
    }
    leaf(a).eq_ignore_ascii_case(leaf(b))
}

/// Total inventory quantity of one ammo class (`GetItemTemplateQuantity`).
pub fn quantity_of_ammo_class(items: &[PrimalItem], class: &str) -> u32 {
    items
        .iter()
        .filter(|it| !it.is_engram && !it.is_blueprint && same_item_class(&it.class_name, class))
        .map(|it| it.quantity)
        .sum()
}

/// `ConsumeAmmoItem(n)` against the real inventory: `IncrementItemTemplateQuantity`
/// with a negative delta walks stacks of the template class in inventory order,
/// decrementing each by `min(remaining, stack)` and removing emptied stacks.
/// Returns `(item_id, remaining_quantity)` per touched stack for wire deltas.
pub fn consume_ammo_class(items: &mut Vec<PrimalItem>, class: &str, n: u32) -> Vec<(u64, u32)> {
    let mut remaining = n;
    let mut touched: Vec<(u64, u32)> = Vec::new();
    let mut i = 0;
    while i < items.len() && remaining > 0 {
        if !items[i].is_engram
            && !items[i].is_blueprint
            && same_item_class(&items[i].class_name, class)
            && items[i].quantity > 0
        {
            let take = remaining.min(items[i].quantity);
            items[i].quantity -= take;
            remaining -= take;
            let id = items[i].id;
            let left = items[i].quantity;
            touched.push((id, left));
            if left == 0 {
                items.remove(i);
                continue;
            }
        }
        i += 1;
    }
    touched
}

/// Distinct eligible ammo classes present in the bag, in first-seen order
/// (wheel/switch candidates; the loaded class is compared against these).
pub fn eligible_ammo_classes_present(items: &[PrimalItem], weapon_class: &str) -> Vec<String> {
    let family = ammo_family_for_weapon(weapon_class);
    let mut out: Vec<String> = Vec::new();
    for it in items {
        if it.is_engram || it.is_blueprint || it.quantity == 0 {
            continue;
        }
        if ammo_class_matches_family(family, &it.class_name)
            && !out.iter().any(|c| same_item_class(c, &it.class_name))
        {
            out.push(it.class_name.clone());
        }
    }
    out
}

/// Tranq iff the LOADED template is a tranq ammo class. Stock picks the projectile
/// (`BPSelectProjectileToFire`) from `WeaponAmmoItemTemplate` alone.
pub fn is_tranq_ammo_class(class: &str) -> bool {
    crate::cdo_compiler::name_has_any_token(class, &["arrowtranq", "tranqdart", "shockingtranq"])
        || name_has_exact_token(class, "tranq")
}

/// Damage type for a shot: the loaded template's torpor config, else the weapon's
/// base damage type (stone/metal/flame arrows and plain bullets keep stock damage;
/// flame/metal projectile *damage numbers* live in their projectile BPs, not ammo).
pub fn damage_type_for_loaded_ammo(base: DamageTypeConfig, loaded_class: Option<&str>) -> DamageTypeConfig {
    match loaded_class {
        Some(c) if is_tranq_ammo_class(c) => {
            if crate::cdo_compiler::name_has_token(c, "dart") {
                DamageTypeConfig::tranq_dart()
            } else {
                DamageTypeConfig::tranq_arrow()
            }
        }
        _ => base,
    }
}

/// AShooterWeapon constructor enables inventory debit on reload. The two
/// bUseAmmoOn* flags select when the clip changes. Inventory debit from
/// UseAmmo is separately gated by bConsumeAmmoOnUseAmmo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AmmoConsumeMode {
    pub consume_on_reload: bool,
    pub consume_on_fire: bool,
    pub dont_actually_consume: bool,
    pub b_uses_ammo: bool,
    pub b_never_reload: bool,
    pub b_dont_take_ammo_on_reload: bool,
    pub b_full_reload_from_single_item: bool,
}

impl AmmoConsumeMode {
    pub fn from_cdo(facts: Option<&WeaponAmmoCdoFacts>) -> Self {
        match facts {
            Some(f) => Self {
                consume_on_reload: f.b_consume_ammo_item_on_reload.unwrap_or(true),
                consume_on_fire: f.b_consume_ammo_on_use_ammo.unwrap_or(false),
                dont_actually_consume: f.b_dont_actually_consume_item_ammo.unwrap_or(false),
                b_uses_ammo: f.b_uses_ammo,
                b_never_reload: f.b_never_reload,
                b_dont_take_ammo_on_reload: f.b_dont_take_ammo_on_reload,
                b_full_reload_from_single_item: f.b_full_reload_from_single_item,
            },
            None => Self::default(),
        }
    }

    /// Whether firing must shrink the real inventory stack right now.
    pub fn consume_item_on_shot(&self) -> bool {
        self.consume_on_fire && !self.dont_actually_consume
    }

    /// Whether reload completion must shrink the real inventory stack.
    pub fn consume_item_on_reload(&self) -> bool {
        self.consume_on_reload && !self.dont_actually_consume
    }
}

/// Result of the stock `ReloadWeapon` port: new clip, new reserve
/// (`CurrentAmmo`), and how many rounds the inventory consume must remove.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReloadOutcome {
    pub clip: i32,
    pub reserve: i32,
    pub consume_n: i32,
}

/// `AShooterWeapon::ReloadWeapon` (server branch, our weapon is ROLE_Authority):
/// * `bDontTakeAmmoOnReload` (or infinite/mission): clip := AmmoPerClip, take 0.
/// * `bFullReloadFromSingleItem`: if reserve>0 and (full-clip-reload allowed or
///   clip<mag): clip := mag, reserve -= 1, consume 1.
/// * else: take = min(reserve, mag-clip); clip += take; reserve -= take.
pub fn reload_weapon_port(clip: i32, reserve: i32, ammo_per_clip: i32, mode: AmmoConsumeMode) -> ReloadOutcome {
    if mode.b_dont_take_ammo_on_reload {
        return ReloadOutcome { clip: ammo_per_clip, reserve, consume_n: 0 };
    }
    if mode.b_full_reload_from_single_item {
        if reserve > 0 {
            return ReloadOutcome { clip: ammo_per_clip, reserve: reserve - 1, consume_n: 1 };
        }
        return ReloadOutcome { clip, reserve, consume_n: 0 };
    }
    let take = (ammo_per_clip - clip).min(reserve).max(0);
    ReloadOutcome { clip: clip + take, reserve: reserve - take, consume_n: take }
}

/// Result of the stock `UseAmmo` port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UseAmmoOutcome {
    pub clip: i32,
    pub consume_n: i32,
}

/// `AShooterWeapon::UseAmmo(param)` non-BP-adjusted branch:
/// `used = min(max(param,1), clip)` when `clip>0` else 0 for the item consume;
/// clip -= used; `ConsumeAmmoItem(used)` only when `bConsumeAmmoOnUseAmmo`.
/// (`bUseAmmoSupportsAdjustedAmmoPerShot` weapons pass param and consume 1 from
/// the clip while consuming `param` from the item — not used by any stock
/// bow/rifle/pistol, kept for completeness via `supports_adjusted`.)
pub fn use_ammo_port(clip: i32, per_shot_param: i32, supports_adjusted: bool, mode: AmmoConsumeMode) -> UseAmmoOutcome {
    let (clip_used, item_used) = if supports_adjusted {
        (1, per_shot_param)
    } else {
        let want = per_shot_param.max(1);
        let used = want.min(clip.max(0));
        (used, used)
    };
    UseAmmoOutcome {
        clip: clip - clip_used,
        consume_n: if mode.consume_item_on_shot() { item_used } else { 0 },
    }
}

/// `AShooterWeapon::CanReload` gate (state/clip/reserve part): never-reload CDO,
/// clip below magazine (or full-clip reload allowed), and reserve>0 unless the
/// weapon doesn't take ammo on reload. Caller checks the Reloading state.
pub fn can_reload_port(clip: i32, ammo_per_clip: i32, reserve: i32, mode: AmmoConsumeMode) -> bool {
    !mode.b_never_reload
        && (clip < ammo_per_clip || mode.b_full_reload_from_single_item)
        && (reserve > 0 || mode.b_dont_take_ammo_on_reload)
}

/// Decodes `ServerUpdateCamera`'s packed pitch/yaw int exactly as stock:
/// Yaw = (packed >> 16 & 0xFFFF) * 360/65536, Pitch = (packed & 0xFFFF) * 360/65536
/// (`ServerUpdateCamera_Implementation`: `local_40c.Yaw` from the high half,
/// `Pitch` from the low half; both normalized to [0,360)).
pub fn decode_camera_pitch_yaw(packed: i32) -> (f32, f32) {
    let yaw = ((packed >> 16) & 0xFFFF) as f32 * 360.0 / 65536.0;
    let pitch = (packed & 0xFFFF) as f32 * 360.0 / 65536.0;
    (pitch, yaw)
}

/// `FRotator::Vector` for a pitch/yaw in degrees (UE: X forward, Y right, Z up).
pub fn rotator_vector(pitch_deg: f32, yaw_deg: f32) -> Vec3 {
    let pitch = pitch_deg.to_radians();
    let yaw = yaw_deg.to_radians();
    Vec3::new(pitch.cos() * yaw.cos(), pitch.cos() * yaw.sin(), pitch.sin())
}

/// Normalizes a pitch in [0,360) camera space to UE's [-180,180] for angle math.
pub fn normalize_pitch_deg(pitch_360: f32) -> f32 {
    let mut p = pitch_360 % 360.0;
    if p > 180.0 {
        p -= 360.0;
    }
    p
}

/// `UVictoryCore::ClampRotAxis(aim, value, max_error)`: pull `value` toward `aim`
/// so the per-axis delta never exceeds `max_error` degrees (wrap-aware).
pub fn clamp_rot_axis(aim_deg: f32, value_deg: f32, max_error_deg: f32) -> f32 {
    let mut delta = (value_deg - aim_deg) % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    } else if delta < -180.0 {
        delta += 360.0;
    }
    aim_deg + delta.clamp(-max_error_deg, max_error_deg)
}

/// Stock `ServerFireProjectile` origin clamp (non-carried branch):
/// `ClampLocation(muzzle, origin, ServerMaxProjectileOriginError * 1.5, ...)`
/// — the client origin is pulled to within that radius of the muzzle when it
/// strayed further (collision-aware in stock; distance clamp here keeps the
/// same bound without a physics query).
pub fn clamp_projectile_origin(origin: Vec3, muzzle: Vec3, max_error_cm: f32) -> Vec3 {
    if max_error_cm <= 0.0 || !origin.x.is_finite() || !origin.y.is_finite() || !origin.z.is_finite() {
        return origin;
    }
    let d = origin.dist(muzzle);
    if d <= max_error_cm || d == 0.0 {
        return origin;
    }
    let s = max_error_cm / d;
    Vec3::new(
        muzzle.x + (origin.x - muzzle.x) * s,
        muzzle.y + (origin.y - muzzle.y) * s,
        muzzle.z + (origin.z - muzzle.z) * s,
    )
}

/// Stock shoot-dir clamp: yaw/pitch of the client direction are each clamped to
/// `ServerMaxProjectileAngleError * 1.25` degrees of the adjusted aim
/// (`GetAdjustedAim` = camera view direction), then rebuilt as a unit vector.
pub fn clamp_shoot_dir(dir: Vec3, aim_pitch_deg: f32, aim_yaw_deg: f32, max_error_deg: f32) -> Vec3 {
    if max_error_deg <= 0.0 || (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z) == 0.0 {
        return dir;
    }
    let yaw = dir.y.atan2(dir.x).to_degrees();
    let pitch = dir.z.atan2((dir.x * dir.x + dir.y * dir.y).sqrt()).to_degrees();
    let aim_pitch = normalize_pitch_deg(aim_pitch_deg);
    let cyaw = clamp_rot_axis(aim_yaw_deg, yaw, max_error_deg);
    let cpitch = clamp_rot_axis(aim_pitch, pitch, max_error_deg);
    rotator_vector(cpitch, cyaw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_gameplay::inventory::{ItemStat, PrimalItem};

    fn item(id: u64, class: &str, qty: u32) -> PrimalItem {
        PrimalItem::resource(id, class, qty, 100, 0.1)
    }

    #[test]
    fn consume_walks_stacks_of_loaded_class_only() {
        let mut items = vec![
            item(1, "PrimalItemAmmo_ArrowStone_C", 5),
            item(2, "PrimalItemAmmo_ArrowTranq_C", 3),
            item(3, "PrimalItemAmmo_ArrowTranq_C", 4),
            item(4, "PrimalItemResource_Thatch_C", 9),
        ];
        let touched = consume_ammo_class(&mut items, "PrimalItemAmmo_ArrowTranq_C", 5);
        assert_eq!(touched, vec![(2, 0), (3, 2)]);
        assert_eq!(quantity_of_ammo_class(&items, "PrimalItemAmmo_ArrowTranq_C"), 2);
        assert_eq!(quantity_of_ammo_class(&items, "primalitemammo_arrowstone_c"), 5);
        assert!(items.iter().all(|i| i.id != 2));
        // Consuming more than held stops at zero, never negative.
        let touched = consume_ammo_class(&mut items, "PrimalItemAmmo_ArrowTranq_C", 99);
        assert_eq!(touched, vec![(3, 0)]);
        assert_eq!(quantity_of_ammo_class(&items, "PrimalItemAmmo_ArrowTranq_C"), 0);
    }

    #[test]
    fn tranq_only_when_loaded_class_is_tranq() {
        let base = DamageTypeConfig::default();
        let tranq = damage_type_for_loaded_ammo(base, Some("PrimalItemAmmo_ArrowTranq_C"));
        assert!(tranq.damage_torpidity_mult > 1.0, "{tranq:?}");
        let stone = damage_type_for_loaded_ammo(base, Some("PrimalItemAmmo_ArrowStone_C"));
        assert_eq!(stone, base, "stone arrows loaded => no torpor even with tranqs in bag");
        let none = damage_type_for_loaded_ammo(base, None);
        assert_eq!(none, base);
        let dart = damage_type_for_loaded_ammo(base, Some("PrimalItemAmmo_TranqDart_C"));
        assert_ne!(dart, base);
        assert!(is_tranq_ammo_class("PrimalItemAmmo_ArrowTranq_C"));
        assert!(is_tranq_ammo_class("PrimalItemAmmo_RefinedTranqDart_C"));
        assert!(!is_tranq_ammo_class("PrimalItemAmmo_ArrowStone_C"));
    }

    #[test]
    fn reload_port_matches_stock_branches() {
        let normal = AmmoConsumeMode { b_uses_ammo: true, ..Default::default() };
        // take = min(reserve, mag-clip)
        let out = reload_weapon_port(0, 10, 6, normal);
        assert_eq!((out.clip, out.reserve, out.consume_n), (6, 4, 6));
        let out = reload_weapon_port(4, 1, 6, normal);
        assert_eq!((out.clip, out.reserve, out.consume_n), (5, 0, 1));
        // dont-take branch: clip refills free
        let free = AmmoConsumeMode { b_dont_take_ammo_on_reload: true, ..Default::default() };
        let out = reload_weapon_port(0, 0, 6, free);
        assert_eq!((out.clip, out.reserve, out.consume_n), (6, 0, 0));
        // full-reload-from-single-item: one reserve round fills the clip, consume 1
        let single = AmmoConsumeMode { b_full_reload_from_single_item: true, ..Default::default() };
        let out = reload_weapon_port(0, 3, 1, single);
        assert_eq!((out.clip, out.reserve, out.consume_n), (1, 2, 1));
    }

    #[test]
    fn use_ammo_and_inventory_debit_have_separate_native_flags() {
        let mut facts = WeaponAmmoCdoFacts {
            b_use_ammo_on_fire_projectile: true,
            b_use_ammo_on_firing: true,
            ..Default::default()
        };
        let mode = AmmoConsumeMode::from_cdo(Some(&facts));
        assert!(!mode.consume_item_on_shot());
        assert!(mode.consume_item_on_reload());
        facts.b_consume_ammo_item_on_reload = Some(false);
        facts.b_consume_ammo_on_use_ammo = Some(true);
        let mode = AmmoConsumeMode::from_cdo(Some(&facts));
        assert!(mode.consume_item_on_shot());
        assert!(!mode.consume_item_on_reload());
        facts.b_dont_actually_consume_item_ammo = Some(true);
        assert!(!AmmoConsumeMode::from_cdo(Some(&facts)).consume_item_on_shot());
    }

    #[test]
    fn use_ammo_port_matches_stock() {
        let consume = AmmoConsumeMode { consume_on_fire: true, b_uses_ammo: true, ..Default::default() };
        let out = use_ammo_port(1, 1, false, consume);
        assert_eq!((out.clip, out.consume_n), (0, 1));
        let out = use_ammo_port(0, 1, false, consume);
        assert_eq!((out.clip, out.consume_n), (0, 0), "empty clip consumes no item");
        let no_consume = AmmoConsumeMode::default();
        let out = use_ammo_port(6, 1, false, no_consume);
        assert_eq!((out.clip, out.consume_n), (5, 0), "clip-only weapons reload-consume instead");
        let _ = ItemStat::WeaponDamagePercent;
    }

    #[test]
    fn can_reload_gate() {
        let normal = AmmoConsumeMode { b_uses_ammo: true, ..Default::default() };
        assert!(can_reload_port(0, 6, 3, normal));
        assert!(!can_reload_port(6, 6, 3, normal));
        assert!(!can_reload_port(0, 6, 0, normal));
        let never = AmmoConsumeMode { b_never_reload: true, ..Default::default() };
        assert!(!can_reload_port(0, 6, 3, never));
    }

    #[test]
    fn camera_pack_decode_matches_stock() {
        // yaw=90deg -> 16384, pitch=-10deg (=350deg) -> round(350*65536/360)=63716
        let packed = (16384 << 16) | 63716;
        let (pitch, yaw) = decode_camera_pitch_yaw(packed);
        assert!((yaw - 90.0).abs() < 0.01, "{yaw}");
        assert!((pitch - 350.0).abs() < 0.01, "{pitch}");
        let dir = rotator_vector(normalize_pitch_deg(pitch), yaw);
        assert!(dir.y > 0.98 && dir.x.abs() < 0.2, "{dir:?}");
        assert!(dir.z < -0.1, "pitched down: {:?}", dir.z);
    }

    #[test]
    fn origin_and_dir_clamps_bound_cheat_shots() {
        let clamped = clamp_projectile_origin(
            Vec3::new(10_000.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 0.0),
            300.0,
        );
        assert!((clamped.dist(Vec3::ZERO) - 300.0).abs() < 0.01);
        let inside = clamp_projectile_origin(Vec3::new(10.0, 0.0, 0.0), Vec3::ZERO, 300.0);
        assert_eq!(inside, Vec3::new(10.0, 0.0, 0.0));
        // Aim yaw 0/pitch 0, client dir yaw 90: clamped to +25deg error on yaw.
        let dir = clamp_shoot_dir(Vec3::new(0.0, 1.0, 0.0), 0.0, 0.0, 25.0);
        let yaw = dir.y.atan2(dir.x).to_degrees();
        assert!((yaw - 25.0).abs() < 0.01, "{yaw}");
    }

    #[test]
    fn families_match_stock_ammo_lists() {
        assert_eq!(ammo_family_for_weapon("PrimalItem_WeaponCrossbow_C"), AmmoFamily::Bow);
        assert_eq!(ammo_family_for_weapon("PrimalItem_WeaponBow_C"), AmmoFamily::Bow);
        assert_eq!(ammo_family_for_weapon("PrimalItem_WeaponLongneck_C"), AmmoFamily::Rifle);
        assert_eq!(ammo_family_for_weapon("PrimalItem_WeaponGun_C"), AmmoFamily::PistolShotgun);
        assert!(ammo_class_matches_family(AmmoFamily::Bow, "PrimalItemAmmo_ArrowTranq_C"));
        assert!(!ammo_class_matches_family(AmmoFamily::Bow, "PrimalItemAmmo_SimpleBullet_C"));
        let items = vec![
            item(1, "PrimalItemAmmo_ArrowTranq_C", 7),
            item(2, "PrimalItemAmmo_ArrowStone_C", 9),
            item(3, "PrimalItemAmmo_ArrowTranq_C", 1),
        ];
        let present = eligible_ammo_classes_present(&items, "PrimalItem_WeaponCrossbow_C");
        assert_eq!(present.len(), 2);
        assert!(same_item_class(&present[0], "primalitemammo_arrowtranq_c"));
    }
}
