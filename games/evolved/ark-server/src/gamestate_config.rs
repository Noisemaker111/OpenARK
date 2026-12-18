//! Port of stock `AShooterGameMode::InitGameState` (`AShooterGameMode.c:15367` in the
//! server decompile) for the config-sourced `AShooterGameState` mirrors: every
//! `GameState->Field = GameMode->Field` copy whose GameMode value our ini pipeline
//! carries, with stock's own branch logic for the sourced subset:
//! - `bAllowThirdPersonPlayer = bServerAllowThirdPersonPlayer || bIsOfficialServer`
//!   (our server is never official, so the ini value passes through),
//! - `MaxStructuresInRange = (int)(TheMaxStructuresInRange * 1.5)`,
//! - `ServerSaveInterval = AutoSavePeriodMinutes * 60` (non-official: no random spread;
//!   the official-dedicated `= 0` branch does not apply),
//! - `ListenServerTetherDistanceMultiplier = OxygenSwimSpeedStatMultiplier + 100000`
//!   on the dedicated-server branch,
//! - `MaxTamedDinos = (int)GameMode.MaxTamedDinos` (non-official: no 9000 override).
//!
//! Gating mirrors UE archetype diffing: a field is emitted only when the copied value
//! differs from the `AShooterGameState` CDO default (ctor literals in the decompile;
//! unlisted = zero/false), so a default-config server sends exactly the fields stock
//! sends. The three fields `spawn_world_singletons` pre-writes with hardcoded values
//! (`bAllowThirdPersonPlayer`, `bServerCrosshair`, `bMapPlayerLocation`) are always
//! emitted so the ini value wins over the placeholder.

use ark_gameplay::ServerRules;
use ark_server_net::replayout::PropValue;

/// `(prop name, value)` pairs `InitGameState` would set on `AShooterGameState` for
/// this server's config, gated to values differing from the stock CDO defaults
/// (plus the always-write corrections noted above).
pub fn init_game_state_props(rules: &ServerRules) -> Vec<(&'static str, PropValue)> {
    let cfg = &rules.game_state_config;
    let mut out: Vec<(&'static str, PropValue)> = Vec::new();
    let b = |v: bool| PropValue::Bool(v);
    let f = |v: f32| PropValue::Float(v);

    // Always-write corrections for spawn placeholders (see module docs).
    out.push(("bAllowThirdPersonPlayer", b(cfg.b_allow_third_person_player)));
    out.push(("bServerCrosshair", b(cfg.b_server_crosshair)));
    out.push(("bMapPlayerLocation", b(cfg.b_map_player_location)));

    let mut put = |name: &'static str, value: PropValue, differs: bool| {
        if differs {
            out.push((name, value));
        }
    };

    put("bIsArkDownloadsAllowed", b(cfg.b_is_ark_downloads_allowed), cfg.b_is_ark_downloads_allowed);
    put("bServerHardcore", b(cfg.b_server_hardcore), cfg.b_server_hardcore);
    put("bAllowCaveBuildingPvE", b(cfg.b_allow_cave_building_pve), cfg.b_allow_cave_building_pve);
    put("bAdminLogging", b(cfg.b_admin_logging), cfg.b_admin_logging);
    put("bAutoPvE", b(cfg.b_auto_pve), cfg.b_auto_pve);
    put("bAllowAnyoneBabyImprintCuddle", b(cfg.b_allow_anyone_baby_imprint_cuddle), cfg.b_allow_anyone_baby_imprint_cuddle);
    put("bAllowIntegratedSPlusStructures", b(cfg.b_allow_integrated_splus_structures), cfg.b_allow_integrated_splus_structures);
    put("bUseSingleplayerSettings", b(cfg.b_use_singleplayer_settings), cfg.b_use_singleplayer_settings);
    put("bAllowRaidDinoFeeding", b(cfg.b_allow_raid_dino_feeding), cfg.b_allow_raid_dino_feeding);
    put("bPreventDownloadSurvivors", b(cfg.b_prevent_download_survivors), cfg.b_prevent_download_survivors);
    put("bPreventDownloadItems", b(cfg.b_prevent_download_items), cfg.b_prevent_download_items);
    put("bPreventDownloadDinos", b(cfg.b_prevent_download_dinos), cfg.b_prevent_download_dinos);

    put("DayCycleSpeedScale", f(cfg.day_cycle_speed_scale), cfg.day_cycle_speed_scale != 1.0);
    put("DayTimeSpeedScale", f(cfg.day_time_speed_scale), cfg.day_time_speed_scale != 1.0);
    put("NightTimeSpeedScale", f(cfg.night_time_speed_scale), cfg.night_time_speed_scale != 1.0);
    put("EggHatchSpeedMultiplier", f(cfg.egg_hatch_speed_multiplier), cfg.egg_hatch_speed_multiplier != 1.0);
    put("GlobalSpoilingTimeMultiplier", f(cfg.global_spoiling_time_multiplier), cfg.global_spoiling_time_multiplier != 1.0);
    put("GlobalItemDecompositionTimeMultiplier", f(cfg.global_item_decomposition_time_multiplier), cfg.global_item_decomposition_time_multiplier != 1.0);
    put("GlobalCorpseDecompositionTimeMultiplier", f(cfg.global_corpse_decomposition_time_multiplier), cfg.global_corpse_decomposition_time_multiplier != 1.0);
    put("PvEStructureDecayPeriodMultiplier", f(cfg.pve_structure_decay_period_multiplier), cfg.pve_structure_decay_period_multiplier != 1.0);
    put("PvEDinoDecayPeriodMultiplier", f(cfg.pve_dino_decay_period_multiplier), cfg.pve_dino_decay_period_multiplier != 1.0);
    put("bDisableStructureDecayPvE", b(cfg.b_disable_structure_decay_pve), cfg.b_disable_structure_decay_pve);
    put("bDisableDinoDecayPvE", b(cfg.b_disable_dino_decay_pve), cfg.b_disable_dino_decay_pve);
    put("bPvPStructureDecay", b(cfg.b_pvp_structure_decay), cfg.b_pvp_structure_decay);
    put("FastDecayInterval", f(cfg.fast_decay_interval_secs), cfg.fast_decay_interval_secs != 43_200.0);
    put("HairGrowthSpeedMultiplier", f(cfg.hair_growth_speed_multiplier), cfg.hair_growth_speed_multiplier != 1.0);
    put("ItemStackSizeMultiplier", f(cfg.item_stack_size_multiplier), cfg.item_stack_size_multiplier != 1.0);
    put("TribeNameChangeCooldown", f(cfg.tribe_name_change_cooldown), cfg.tribe_name_change_cooldown != 15.0);

    // Stock: `MaxStructuresInRange = (int)((float)TheMaxStructuresInRange * 1.5)`;
    // GameState CDO default is 1300 (0x514), so even the stock default (15750) is sent.
    let max_range = (cfg.max_structures_in_range_raw as f32 * 1.5) as i32;
    put("MaxStructuresInRange", PropValue::Int32(max_range), max_range != 1300);
    put("MaxStructuresInSmallRadius", PropValue::Int32(cfg.max_structures_in_small_radius), cfg.max_structures_in_small_radius != 0);
    put("RadiusStructuresInSmallRadius", f(cfg.radius_structures_in_small_radius), cfg.radius_structures_in_small_radius != 0.0);
    put("MaxTamedDinos", PropValue::Int32(cfg.max_tamed_dinos as i32), cfg.max_tamed_dinos as i32 != 5000);

    // Stock non-official: `ServerSaveInterval = AutoSavePeriodMinutes * 60` (CDO 0).
    let save_interval = cfg.auto_save_period_minutes * 60.0;
    put("ServerSaveInterval", f(save_interval), save_interval != 0.0);

    // Stock dedicated branch: `ListenServerTetherDistanceMultiplier = OxygenSwim + 100000`.
    let tether = cfg.oxygen_swim_speed_stat_multiplier + 100_000.0;
    put("ListenServerTetherDistanceMultiplier", f(tether), tether != 1.0);

    if !cfg.cluster_id.is_empty() {
        out.push(("ClusterId", PropValue::Str(cfg.cluster_id.clone())));
    }
    let names = |v: &Vec<String>| PropValue::Array(v.iter().cloned().map(PropValue::Str).collect());
    if !cfg.prevent_dino_tame_class_names.is_empty() {
        out.push(("PreventDinoTameClassNames", names(&cfg.prevent_dino_tame_class_names)));
    }
    if !cfg.prevent_breeding_for_class_names.is_empty() {
        out.push(("PreventBreedingForClassNames", names(&cfg.prevent_breeding_for_class_names)));
    }
    if !cfg.prevent_transfer_for_class_names.is_empty() {
        out.push(("PreventTransferForClassNames", names(&cfg.prevent_transfer_for_class_names)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(props: &'a [(&'static str, PropValue)], name: &str) -> Option<&'a PropValue> {
        props.iter().find(|(n, _)| *n == name).map(|(_, v)| v)
    }

    #[test]
    fn default_config_sends_only_stock_non_cdo_fields() {
        let rules = ServerRules::default();
        let props = init_game_state_props(&rules);
        // Corrections for spawn placeholders are always sent (ini values win).
        assert_eq!(get(&props, "bAllowThirdPersonPlayer"), Some(&PropValue::Bool(false)));
        assert_eq!(get(&props, "bServerCrosshair"), Some(&PropValue::Bool(true)));
        assert_eq!(get(&props, "bMapPlayerLocation"), Some(&PropValue::Bool(false)));
        // Stock always sends these dedicated-server values (differ from CDO).
        assert_eq!(get(&props, "MaxStructuresInRange"), Some(&PropValue::Int32(15750)));
        assert_eq!(get(&props, "ServerSaveInterval"), Some(&PropValue::Float(900.0)));
        assert_eq!(get(&props, "ListenServerTetherDistanceMultiplier"), Some(&PropValue::Float(100_001.0)));
        assert_eq!(get(&props, "bIsArkDownloadsAllowed"), Some(&PropValue::Bool(true)));
        // Everything at its CDO default stays unsent, exactly like stock.
        for name in ["DayCycleSpeedScale", "EggHatchSpeedMultiplier", "MaxTamedDinos", "bServerHardcore", "ClusterId"] {
            assert_eq!(get(&props, name), None, "{name} must be gated out at CDO default");
        }
    }

    #[test]
    fn non_default_ini_values_pass_through() {
        let mut rules = ServerRules::default();
        rules.game_state_config.egg_hatch_speed_multiplier = 10.0;
        rules.game_state_config.day_cycle_speed_scale = 0.5;
        rules.game_state_config.b_server_hardcore = true;
        rules.game_state_config.max_tamed_dinos = 250.0;
        rules.game_state_config.cluster_id = "cluster-1".into();
        rules.game_state_config.prevent_dino_tame_class_names = vec!["A".into()];
        let props = init_game_state_props(&rules);
        assert_eq!(get(&props, "EggHatchSpeedMultiplier"), Some(&PropValue::Float(10.0)));
        assert_eq!(get(&props, "DayCycleSpeedScale"), Some(&PropValue::Float(0.5)));
        assert_eq!(get(&props, "bServerHardcore"), Some(&PropValue::Bool(true)));
        assert_eq!(get(&props, "MaxTamedDinos"), Some(&PropValue::Int32(250)));
        assert_eq!(get(&props, "ClusterId"), Some(&PropValue::Str("cluster-1".into())));
        assert_eq!(
            get(&props, "PreventDinoTameClassNames"),
            Some(&PropValue::Array(vec![PropValue::Str("A".into())]))
        );
    }
}
