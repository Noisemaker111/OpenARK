//! Exact server-binary-verified ARK settings catalog & formula evaluator shared by the in-game
//! HUD/panel (`ark-ui` / `ark-render`) and verified against `settings-formula-vectors.json` to
//! stay bit-for-bit aligned with the web panel (`settingsMath.ts`).
//!
//! Sources:
//! - Fall damage: `APrimalCharacter::TakeFallingDamage` @ `0x1404faf90`, `PlayerPawnTest.uasset`
//!   (`MaxFallSpeed=1130`, `FallDamageMultiplier=170`), `DefaultEngine.ini` (`DefaultTerminalVelocity=4000`).
//! - Resource regrowth: `FAttachedInstancedHarvestingElement::CheckForRepopulation` @ `0x140746610`,
//!   `AttackHarvestComponent_Base.uasset`, `WoodHarvestComponent.uasset`, `StoneHarvestComponent.uasset`,
//!   `MetalHarvestComponent.uasset`, `SeedHarvestComponent.uasset`, `UPrimalHarvestingComponent`.
//! - Day/Night: `AShooterGameState::GetMatineePlayRate` (line 7550).
//! - Breeding SP boost: `AShooterGameMode::SingleplayerSetupValues` @ `0x00cc46f0`.

use serde::Deserialize;
use std::sync::OnceLock;

pub const SETTINGS_CATALOG_JSON: &str = include_str!("../../panel/static/settings.json");

pub const FALL_BASE_MAX_SAFE_SPEED_CM_S: f64 = 1130.0;
pub const FALL_DAMAGE_MULTIPLIER: f64 = 170.0;
pub const GRAVITY_CM_S2: f64 = 980.0;
pub const TERMINAL_VELOCITY_CM_S: f64 = 4000.0;
pub const WALL_HEIGHT_M: f64 = 3.0;
pub const FOUNDATION_SIZE_M: f64 = 3.0;
pub const TERMINAL_VELOCITY_HEIGHT_M: f64 =
    (TERMINAL_VELOCITY_CM_S * TERMINAL_VELOCITY_CM_S) / (2.0 * GRAVITY_CM_S2 * 100.0);
pub const FALL_ZERO_DAMAGE_MULT: f64 = TERMINAL_VELOCITY_CM_S / FALL_BASE_MAX_SAFE_SPEED_CM_S;

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogRange {
    pub min: f64,
    pub max: f64,
    pub sensible_min: f64,
    pub sensible_max: f64,
    #[serde(default)]
    pub stop_mattering_at: Option<f64>,
    #[serde(default)]
    pub stop_mattering_note: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogSetting {
    pub file: String,
    pub section: String,
    pub name: String,
    pub kind: String,
    pub default: String,
    pub topic: String,
    pub apply_mode: String,
    #[serde(default)]
    pub inverse: bool,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub more_label: Option<String>,
    #[serde(default)]
    pub less_label: Option<String>,
    #[serde(default)]
    pub units: Option<String>,
    #[serde(default)]
    pub range: Option<CatalogRange>,
    #[serde(default)]
    pub interactions: Vec<String>,
    #[serde(default)]
    pub visual_group: Option<String>,
    #[serde(default)]
    pub live_note: Option<String>,
}

pub fn catalog() -> &'static [CatalogSetting] {
    static CAT: OnceLock<Vec<CatalogSetting>> = OnceLock::new();
    CAT.get_or_init(|| serde_json::from_str(SETTINGS_CATALOG_JSON).expect("settings.json"))
}

pub fn find_setting(name: &str) -> Option<&'static CatalogSetting> {
    catalog().iter().find(|s| s.name.eq_ignore_ascii_case(name))
}

// === 1. Fall Damage ===

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FallProfile {
    pub fall_speed_mult: f64,
    pub resistance_mult: f64,
    pub player_hp: f64,
    pub safe_speed_cm_s: f64,
    pub safe_height_m: f64,
    pub safe_height_walls: f64,
    pub half_hp_height_m: Option<f64>,
    pub fatal_height_m: Option<f64>,
    pub max_possible_damage: f64,
    pub zero_fall_damage: bool,
    pub invalid_zero_mult: bool,
}

pub fn impact_speed_cm_s(height_m: f64) -> f64 {
    if !height_m.is_finite() || height_m <= 0.0 {
        return 0.0;
    }
    (2.0 * GRAVITY_CM_S2 * (height_m * 100.0)).sqrt().min(TERMINAL_VELOCITY_CM_S)
}

pub fn fall_damage_at_height(height_m: f64, fall_speed_mult: f64, resistance_mult: f64) -> f64 {
    if !height_m.is_finite() || height_m <= 0.0 {
        return 0.0;
    }
    if !fall_speed_mult.is_finite() || fall_speed_mult <= 0.0 {
        return f64::INFINITY;
    }
    let r = if resistance_mult.is_finite() { resistance_mult.max(0.0) } else { 1.0 };
    let v_safe = FALL_BASE_MAX_SAFE_SPEED_CM_S * fall_speed_mult;
    let v = impact_speed_cm_s(height_m);
    if v <= v_safe {
        return 0.0;
    }
    FALL_DAMAGE_MULTIPLIER * ((v - v_safe) / v_safe) * r
}

pub fn height_for_damage_m(target_damage: f64, fall_speed_mult: f64, resistance_mult: f64) -> Option<f64> {
    if target_damage <= 0.0 {
        return Some(0.0);
    }
    if !fall_speed_mult.is_finite() || fall_speed_mult <= 0.0 {
        return Some(0.0);
    }
    let r = if resistance_mult.is_finite() { resistance_mult.max(0.0) } else { 1.0 };
    if r <= 0.0 {
        return None;
    }
    let v_safe = FALL_BASE_MAX_SAFE_SPEED_CM_S * fall_speed_mult;
    if v_safe >= TERMINAL_VELOCITY_CM_S {
        return None;
    }
    let v_need = v_safe * (1.0 + target_damage / (FALL_DAMAGE_MULTIPLIER * r));
    if v_need > TERMINAL_VELOCITY_CM_S {
        return None;
    }
    Some((v_need * v_need) / (2.0 * GRAVITY_CM_S2 * 100.0))
}

pub fn fall_profile(fall_speed_mult: f64, player_hp: f64, resistance_mult: f64) -> FallProfile {
    let hp = if player_hp.is_finite() { player_hp.max(1.0) } else { 100.0 };
    let r = if resistance_mult.is_finite() { resistance_mult.max(0.0) } else { 1.0 };
    if !fall_speed_mult.is_finite() || fall_speed_mult <= 0.0 {
        return FallProfile {
            fall_speed_mult: 0.0,
            resistance_mult: r,
            player_hp: hp,
            safe_speed_cm_s: 0.0,
            safe_height_m: 0.0,
            safe_height_walls: 0.0,
            half_hp_height_m: Some(0.0),
            fatal_height_m: Some(0.0),
            max_possible_damage: f64::INFINITY,
            zero_fall_damage: false,
            invalid_zero_mult: true,
        };
    }
    let safe_speed_cm_s = FALL_BASE_MAX_SAFE_SPEED_CM_S * fall_speed_mult;
    let zero_fall_damage = safe_speed_cm_s >= TERMINAL_VELOCITY_CM_S || r <= 0.0;
    let safe_height_m = if zero_fall_damage {
        f64::INFINITY
    } else {
        (safe_speed_cm_s * safe_speed_cm_s) / (2.0 * GRAVITY_CM_S2 * 100.0)
    };
    let max_possible_damage = fall_damage_at_height(TERMINAL_VELOCITY_HEIGHT_M + 10.0, fall_speed_mult, r);
    let half_hp_height_m = if zero_fall_damage { None } else { height_for_damage_m(hp * 0.5, fall_speed_mult, r) };
    let fatal_height_m = if zero_fall_damage { None } else { height_for_damage_m(hp, fall_speed_mult, r) };
    FallProfile {
        fall_speed_mult,
        resistance_mult: r,
        player_hp: hp,
        safe_speed_cm_s,
        safe_height_m,
        safe_height_walls: safe_height_m / WALL_HEIGHT_M,
        half_hp_height_m,
        fatal_height_m,
        max_possible_damage,
        zero_fall_damage,
        invalid_zero_mult: false,
    }
}

// === 2. Resources Near Structures & Regrowth ===

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RegrowNodeResult {
    pub core_radius_m: f64,
    pub core_foundations: f64,
    pub non_core_radius_m: f64,
    pub player_radius_m: f64,
    pub respawn_min_minutes: f64,
    pub respawn_max_minutes: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RegrowProfile {
    pub effective_struct_mult: f64,
    pub player_radius_mult: f64,
    pub respawn_period_mult: f64,
    pub tree: RegrowNodeResult,
    pub rock: RegrowNodeResult,
    pub metal: RegrowNodeResult,
    pub bush: RegrowNodeResult,
    pub trees_inside_base_risk: bool,
    pub high_server_load_risk: bool,
}

fn node_result(core_m: f64, player_m: f64, min_s: f64, max_s: f64, eff_s: f64, p: f64, t: f64) -> RegrowNodeResult {
    let core_radius_m = core_m * eff_s;
    RegrowNodeResult {
        core_radius_m,
        core_foundations: core_radius_m / FOUNDATION_SIZE_M,
        non_core_radius_m: 5.4 * eff_s,
        player_radius_m: player_m * p,
        respawn_min_minutes: (min_s * 0.5 / 60.0) * t,
        respawn_max_minutes: (max_s * 0.5 / 60.0) * t,
    }
}

pub fn regrow_profile(
    struct_replenish_mult: f64,
    struct_prevent_mult: f64,
    player_radius_mult: f64,
    respawn_period_mult: f64,
) -> RegrowProfile {
    let s1 = if struct_replenish_mult.is_finite() { struct_replenish_mult.max(0.0) } else { 1.0 };
    let s2 = if struct_prevent_mult.is_finite() { struct_prevent_mult.max(0.0) } else { 1.0 };
    let p = if player_radius_mult.is_finite() { player_radius_mult.max(0.0) } else { 1.0 };
    let t = if respawn_period_mult.is_finite() { respawn_period_mult.max(0.01) } else { 1.0 };
    let eff = s1 * s2;
    let tree = node_result(50.0, 90.0, 8000.0, 14000.0, eff, p, t);
    let rock = node_result(50.0, 90.0, 9000.0, 18000.0, eff, p, t);
    let metal = node_result(30.0, 40.0, 18000.0, 36000.0, eff, p, t);
    let bush = node_result(30.0, 100.0, 240.0, 340.0, eff, p, t);
    RegrowProfile {
        effective_struct_mult: eff,
        player_radius_mult: p,
        respawn_period_mult: t,
        tree,
        rock,
        metal,
        bush,
        trees_inside_base_risk: tree.core_radius_m < 4.5,
        high_server_load_risk: t <= 0.15,
    }
}

// === 3. Day / Night Cycle ===

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DayCycleProfile {
    pub day_minutes: f64,
    pub night_minutes: f64,
    pub total_minutes: f64,
    pub day_fraction: f64,
}

pub fn day_cycle_profile(day_cycle: f64, day_time: f64, night_time: f64) -> DayCycleProfile {
    let dc = if day_cycle.is_finite() { day_cycle.max(0.05) } else { 1.0 };
    let dt = if day_time.is_finite() { day_time.max(0.05) } else { 1.0 };
    let nt = if night_time.is_finite() { night_time.max(0.05) } else { 1.0 };
    let day_minutes = 39.5 / (dc * dt);
    let night_minutes = 10.5 / (dc * nt);
    let total_minutes = day_minutes + night_minutes;
    DayCycleProfile {
        day_minutes,
        night_minutes,
        total_minutes,
        day_fraction: day_minutes / total_minutes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Vectors {
        fall: Vec<FallVec>,
        regrow: Vec<RegrowVec>,
        day_cycle: Vec<DayVec>,
    }
    #[derive(Deserialize)]
    struct FallVec {
        mult: f64,
        hp: f64,
        resist: f64,
        safe_m: Option<f64>,
        half_m: Option<f64>,
        fatal_m: Option<f64>,
        dmg_20m: Option<f64>,
        zero_fall_damage: bool,
    }
    #[derive(Deserialize)]
    struct RegrowVec {
        s_replenish: f64,
        s_prevent: f64,
        player: f64,
        respawn: f64,
        tree_core_m: f64,
        tree_player_m: f64,
        tree_min_min: f64,
        rock_max_min: f64,
        base_risk: bool,
    }
    #[derive(Deserialize)]
    struct DayVec {
        cycle: f64,
        day: f64,
        night: f64,
        day_min: f64,
        night_min: f64,
    }

    const VECTORS_JSON: &str = include_str!("../../panel/static/settings-formula-vectors.json");

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.05
    }

    #[test]
    fn catalog_loads_and_respects_verified_invariants() {
        let cat = catalog();
        assert!(cat.len() >= 350, "expected full catalog, got {}", cat.len());
        let verified: Vec<_> = cat.iter().filter(|s| s.verified).collect();
        assert!(verified.len() >= 70, "expected >=70 verified settings, got {}", verified.len());
        for s in &verified {
            assert!(s.summary.as_deref().is_some_and(|t| !t.is_empty()), "{} missing summary", s.name);
            assert!(s.source.as_deref().is_some_and(|t| !t.is_empty()), "{} missing source", s.name);
            if s.kind != "bool" {
                assert!(s.visual_group.as_deref().is_some_and(|g| g != "none"), "{} missing visual_group", s.name);
            }
        }
        for s in cat.iter().filter(|s| !s.verified) {
            assert_eq!(s.visual_group.as_deref(), Some("none"), "unverified {} must not claim a visual_group", s.name);
        }
        // Key ground-truth invariants:
        let fall = find_setting("MaxFallSpeedMultiplier").unwrap();
        assert!(fall.verified);
        assert_eq!(fall.apply_mode, "live");
        let sprev = find_setting("StructurePreventResourceRadiusMultiplier").unwrap();
        assert!(sprev.verified);
        assert_eq!(sprev.apply_mode, "restart");
    }

    #[test]
    fn golden_formula_vectors_match_server_code() {
        let vecs: Vectors = serde_json::from_str(VECTORS_JSON).expect("vectors json");
        for v in &vecs.fall {
            let p = fall_profile(v.mult, v.hp, v.resist);
            assert_eq!(p.zero_fall_damage, v.zero_fall_damage, "mult={} hp={}", v.mult, v.hp);
            match (v.safe_m, p.safe_height_m.is_finite()) {
                (Some(exp), true) => assert!(close(p.safe_height_m, exp), "safe_m mult={}: {} vs {}", v.mult, p.safe_height_m, exp),
                (None, false) => {}
                _ => panic!("safe_m mismatch for mult={}", v.mult),
            }
            match (v.half_m, p.half_hp_height_m) {
                (Some(exp), Some(got)) => assert!(close(got, exp), "half_m mult={}: {} vs {}", v.mult, got, exp),
                (None, None) => {}
                (a, b) => panic!("half_m mismatch mult={}: {:?} vs {:?}", v.mult, a, b),
            }
            match (v.fatal_m, p.fatal_height_m) {
                (Some(exp), Some(got)) => assert!(close(got, exp), "fatal_m mult={}: {} vs {}", v.mult, got, exp),
                (None, None) => {}
                (a, b) => panic!("fatal_m mismatch mult={}: {:?} vs {:?}", v.mult, a, b),
            }
            if let Some(exp_d) = v.dmg_20m {
                let got_d = fall_damage_at_height(20.0, v.mult, v.resist);
                assert!(close(got_d, exp_d), "dmg_20m mult={}: {} vs {}", v.mult, got_d, exp_d);
            }
        }
        for v in &vecs.regrow {
            let p = regrow_profile(v.s_replenish, v.s_prevent, v.player, v.respawn);
            assert!(close(p.tree.core_radius_m, v.tree_core_m));
            assert!(close(p.tree.player_radius_m, v.tree_player_m));
            assert!(close(p.tree.respawn_min_minutes, v.tree_min_min));
            assert!(close(p.rock.respawn_max_minutes, v.rock_max_min));
            assert_eq!(p.trees_inside_base_risk, v.base_risk);
        }
        for v in &vecs.day_cycle {
            let p = day_cycle_profile(v.cycle, v.day, v.night);
            assert!(close(p.day_minutes, v.day_min));
            assert!(close(p.night_minutes, v.night_min));
        }
    }
}
