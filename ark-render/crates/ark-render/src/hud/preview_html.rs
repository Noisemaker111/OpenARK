//! Pure-Rust offline HTML5 Canvas UI preview exporter (`#[cfg(test)]` ONLY) that feeds the exact
//! same Rust `pings`, `hud::beacons`, `hud::esp`, `map::ui`, `hud::modals`, and `hud::inspect`
//! `DrawList` renderers with realistic mock ARK world state across all 6 core scenarios,
//! embedding real decoded cooked ARK UI PNGs (`ARK_PREVIEW_ASSETS_DIR`) as base64 data URIs.

use crate::hud::ark_ui::ArkUiTex;
use crate::hud::beacons::{
    DEATH_WAYPOINT_ID, DeathWaypointState, WaypointDisplay, draw_world_waypoints,
};
use crate::hud::canvas::{Color, FontKind};
use crate::hud::draw_cmd::{DrawCmd, DrawList, TextureRef};
use crate::hud::esp::{
    ClientPlayerMode, LivePlayerEntry, ServerPlayerVisibility, draw_friendly_esp,
};
use crate::hud::inspect::{
    CharacterStats, InspectDino, InspectItem, InspectViewMode, PlayerLoadout,
};
use crate::hud::modals::MapBedPin;
use crate::hud::widgets::WorldHudSnapshot;
use crate::map::atlas::builtin_fallback_atlas;
use crate::map::coords::GpsConfig;
use crate::map::protocol::{DrawStroke, ShareScope, Waypoint, WaypointIcon};
use crate::map::settings::{MapImageryMode, MapSettings};
use crate::map::ui::{MapDrawExtras, MapUiState};
use crate::pings::{ActivePing, Ping, draw_pings_to_list};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

const VIEW_W: f32 = 1280.0;
const VIEW_H: f32 = 720.0;

struct MockWorld {
    snap: WorldHudSnapshot,
    cfg: MapSettings,
    pings: Vec<ActivePing>,
    waypoints: Vec<Waypoint>,
    strokes: Vec<DrawStroke>,
    beds: Vec<MapBedPin>,
    players: Vec<LivePlayerEntry>,
    loadout: PlayerLoadout,
    vp: [[f32; 4]; 4],
}

fn mock_vp_matrix(cam: [f32; 3], fov_x_deg: f32, aspect: f32) -> [[f32; 4]; 4] {
    let f = 1.0 / (fov_x_deg.to_radians() * 0.5).tan();
    let fy = f * aspect;
    [
        [0.0, 0.0, 0.0, 1.0],
        [f, 0.0, 0.0, 0.0],
        [0.0, fy, 0.0, 0.0],
        [-cam[1] * f, -cam[2] * fy, 1.0, -cam[0]],
    ]
}

fn mk_item(
    slot: u8,
    name: &str,
    class_name: &str,
    bp_path: &str,
    quality: u8,
    dur: f32,
    max_dur: f32,
    stat_val: f32,
    qty: i32,
    is_active: bool,
) -> InspectItem {
    InspectItem {
        slot,
        name: name.into(),
        class_name: class_name.into(),
        bp_path: bp_path.into(),
        quality,
        rating: quality as f32 * 1.8,
        durability: dur,
        max_durability: max_dur,
        stat_val,
        quantity: qty,
        is_active,
        is_bp: false,
        is_tek: class_name.contains("Tek") || name.contains("Tek"),
    }
}

fn build_mock_world() -> MockWorld {
    let gps = GpsConfig::default();
    // Player standing near Redwoods / Coastline (Lat 54.2, Lon 48.7), facing East (+X, yaw = 0).
    let (px, py) = gps.lat_lon_to_world(54.2, 48.7);
    let player_pos = [px, py, 240.0];
    let snap = WorldHudSnapshot {
        map_name: "TheIsland".into(),
        player_pos,
        player_yaw_deg: 0.0,
        camera_pitch_deg: 0.0,
        camera_yaw_deg: 0.0,
        lat: 54.2,
        lon: 48.7,
        gps,
        time_hours: 14.5,
        day_start: 5.5,
        day_end: 21.5,
        day_number: 42,
        network_time: 1000.0,
        is_raining: false,
        biome_name: "Redwoods".into(),
        temp_c: Some(22.0),
        native_map_tex_res: 0,
        steam_id: 76561198000000001,
        tribe_id: 50001,
        is_admin: true,
    };

    let mut cfg = MapSettings::default();
    cfg.minimap.size_px = 204.0;
    cfg.minimap.imagery = MapImageryMode::Terrain;
    cfg.fullmap.imagery = MapImageryMode::Terrain;
    cfg.fullmap.screen_fraction = 0.80;
    cfg.player_overlay_mode = ClientPlayerMode::MapAndEsp;
    cfg.minimap_layers.beds = true;
    cfg.widgets.show_quick_buttons = false;

    let mut death = DeathWaypointState::default();
    // Death bag 165 m ahead-left in world view (visible with glowing sky light beam + SkullIcon!)
    death.on_death(
        DEATH_WAYPOINT_ID.into(),
        [px + 16_500.0, py - 5_800.0, 120.0],
        980.0,
        777,
        1_800_000_000,
    );
    let death_wp = death.as_waypoint(snap.steam_id, snap.tribe_id).unwrap();

    // Behind-right tracked waypoint so the off-screen ARK POI PointerArrow is showcased cleanly!
    let tracked_wp = Waypoint {
        id: "wp_metal".into(),
        owner_steam_id: snap.steam_id,
        owner_name: "Jon".into(),
        tribe_id: 50001,
        scope: ShareScope::Tribe,
        name: "Metal Peak".into(),
        icon: WaypointIcon::Metal,
        color_hex: "80E7FF".into(),
        world: [px - 18_000.0, py + 11_000.0, 1200.0],
        show_3d: true,
        show_minimap: true,
        display: WaypointDisplay::TRACKED_DEFAULT,
        is_death: false,
    };

    let (cave_x, cave_y) = gps.lat_lon_to_world(41.5, 46.9);
    let cave_wp = Waypoint {
        id: "wp_cave".into(),
        owner_steam_id: snap.steam_id,
        owner_name: "Sam".into(),
        tribe_id: 50001,
        scope: ShareScope::Tribe,
        name: "Central Cave".into(),
        icon: WaypointIcon::Cave,
        color_hex: "5CE1FF".into(),
        world: [cave_x, cave_y, 200.0],
        show_3d: false,
        show_minimap: true,
        display: WaypointDisplay::CUSTOM_DEFAULT,
        is_death: false,
    };

    let waypoints = vec![death_wp, tracked_wp, cave_wp];

    let strokes = vec![DrawStroke {
        id: "drw_route1".into(),
        owner_steam_id: snap.steam_id,
        owner_name: "Jon".into(),
        tribe_id: 50001,
        scope: ShareScope::Tribe,
        color_hex: "80E7FF".into(),
        width_px: 2.5,
        points: vec![[4870, 5420], [4520, 4810], [4310, 4290], [4690, 4150]],
    }];

    // Active downward-arrow ping 142 m ahead-right
    let pings = vec![ActivePing {
        ping: Ping {
            id: 7,
            pos: [px + 14_200.0, py + 4_100.0, 220.0],
            by: "Sam".into(),
            color_hex: "80E7FF".into(),
            duration_s: 20.0,
        },
        age_s: 2.2,
    }];

    // Clickable beds (ready, cooldown bag, outpost)
    let (b1x, b1y) = gps.lat_lon_to_world(56.8, 43.2);
    let (b2x, b2y) = gps.lat_lon_to_world(37.4, 41.8);
    let (b3x, b3y) = gps.lat_lon_to_world(68.0, 62.5);
    let beds = vec![
        MapBedPin {
            bed_id: 101,
            name: "Main Base".into(),
            world: [b1x, b1y, 260.0],
            cooldown_s: 0.0,
            is_sleeping_bag: false,
            allowed: true,
        },
        MapBedPin {
            bed_id: 102,
            name: "Volcano Bag".into(),
            world: [b2x, b2y, 1400.0],
            cooldown_s: 135.0,
            is_sleeping_bag: true,
            allowed: true,
        },
        MapBedPin {
            bed_id: 103,
            name: "South Outpost".into(),
            world: [b3x, b3y, 180.0],
            cooldown_s: 0.0,
            is_sleeping_bag: false,
            allowed: true,
        },
    ];

    // Three live friendly players at 12 m, 85 m, and 310 m ahead (distance-scaled ESP with zero dark pill boxes!)
    let players = vec![
        LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 42,
            name: "Sam".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [px + 1_176.0, py - 240.0, 240.0],
            yaw_deg: -25.0,
            hp_pct: 84.0,
            alive: true,
            riding: true,
            has_shoulder_pet: true,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: true,
        },
        LivePlayerEntry {
            steam_id: 76561198000000003,
            pid: 43,
            name: "Kira".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [px + 8_428.0, py + 1_100.0, 240.0],
            yaw_deg: 40.0,
            hp_pct: 96.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: true,
        },
        LivePlayerEntry {
            steam_id: 76561198000000004,
            pid: 44,
            name: "Drake".into(),
            tribe: "Ironwing".into(),
            tribe_id: 50009,
            world: [px + 30_890.0, py - 2_600.0, 260.0],
            yaw_deg: 115.0,
            hp_pct: 78.0,
            alive: true,
            riding: true,
            has_shoulder_pet: false,
            is_tribe: false,
            is_ally: true,
            from_local_pawn: false,
        },
    ];

    let survivor_stats = CharacterStats {
        current: [420.0, 160.0, 0.0, 100.0, 100.0, 100.0, 0.0, 184.2, 0.0, 0.24, 20.0, 0.0],
        max: [500.0, 160.0, 200.0, 100.0, 100.0, 100.0, 0.0, 450.0, 0.0, 0.24, 20.0, 0.0],
        wild_pts: [0; 12],
        tamed_pts: [40, 6, 0, 0, 0, 0, 0, 35, 0, 16, 10, 0],
        has_points: false,
        hypo_insulation: 245.0,
        hyper_insulation: 180.0,
    };

    // Authentic Pteranodon stats (HP 1,840, Stam 620, Weight 345.0, Melee 412.5%, Speed 135.0%)
    let ptero_stats = CharacterStats {
        current: [1840.0, 620.0, 0.0, 390.0, 3420.0, 100.0, 0.0, 184.2, 3.125, 0.35, 0.0, 0.0],
        max: [1840.0, 620.0, 1480.0, 390.0, 4200.0, 100.0, 0.0, 345.0, 3.125, 0.35, 0.0, 0.0],
        wild_pts: [42, 38, 0, 22, 28, 0, 0, 36, 44, 0, 0, 0],
        tamed_pts: [18, 12, 0, 0, 0, 0, 0, 8, 16, 0, 0, 0],
        has_points: true,
        hypo_insulation: 0.0,
        hyper_insulation: 0.0,
    };

    let otter_stats = CharacterStats {
        current: [1420.0, 320.0, 0.0, 999.0, 1840.0, 100.0, 0.0, 142.0, 4.85, 0.0, 0.0, 0.0],
        max: [1600.0, 320.0, 680.0, 999.0, 2200.0, 100.0, 0.0, 210.0, 4.85, 0.0, 0.0, 0.0],
        wild_pts: [34, 24, 0, 26, 20, 0, 0, 32, 46, 0, 0, 0],
        tamed_pts: [14, 0, 0, 0, 0, 0, 0, 10, 28, 0, 0, 0],
        has_points: true,
        hypo_insulation: 0.0,
        hyper_insulation: 0.0,
    };

    let ptero_saddle = mk_item(
        5,
        "Pteranodon Saddle",
        "PrimalItemArmor_PteroSaddle_C",
        "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Saddles/PrimalItemArmor_PteroSaddle.PrimalItemArmor_PteroSaddle_C",
        5,
        94.0,
        100.0,
        124.0,
        1,
        false,
    );

    let loadout = PlayerLoadout {
        steam_id: 76561198000000002,
        pid: 42,
        name: "Sam".into(),
        tribe: "Apex".into(),
        level: 105,
        hp: 420.0,
        max_hp: 500.0,
        is_live_rig: true,
        is_female: Some(false),
        stats: Some(survivor_stats),
        equipped: vec![
            mk_item(0, "Tek Helmet", "PrimalItemArmor_TekHelmet_C", "/Game/PrimalEarth/CoreBlueprints/Items/Armor/TEK/PrimalItemArmor_TekHelmet.PrimalItemArmor_TekHelmet_C", 5, 820.0, 1000.0, 496.0, 1, false),
            mk_item(1, "Flak Chestpiece", "PrimalItemArmor_MetalShirt_C", "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalShirt.PrimalItemArmor_MetalShirt_C", 4, 410.0, 540.0, 385.0, 1, false),
            mk_item(2, "Flak Leggings", "PrimalItemArmor_MetalPants_C", "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalPants.PrimalItemArmor_MetalPants_C", 3, 260.0, 420.0, 312.0, 1, false),
            mk_item(3, "Flak Boots", "PrimalItemArmor_MetalBoots_C", "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalBoots.PrimalItemArmor_MetalBoots_C", 4, 480.0, 510.0, 356.0, 1, false),
            mk_item(4, "Flak Gauntlets", "PrimalItemArmor_MetalGloves_C", "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalGloves.PrimalItemArmor_MetalGloves_C", 2, 110.0, 380.0, 244.0, 1, false),
            mk_item(8, "Riot Shield", "PrimalItemArmor_TransparentRiotShield_C", "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Riot/PrimalItemArmor_TransparentRiotShield.PrimalItemArmor_TransparentRiotShield_C", 3, 2800.0, 3200.0, 180.0, 1, false),
        ],
        hotbar: vec![
            Some(mk_item(0, "Fab Sniper", "PrimalItem_WeaponMachinedSniper_C", "", 5, 180.0, 220.0, 298.0, 1, true)),
            Some(mk_item(1, "Pump Shotgun", "PrimalItem_WeaponMachinedShotgun_C", "", 4, 210.0, 260.0, 254.0, 1, false)),
            Some(mk_item(2, "Tek Rifle", "PrimalItem_TekRifle_C", "", 4, 420.0, 500.0, 218.0, 1, false)),
            Some(mk_item(3, "Med Brew", "PrimalItemConsumable_HealSoup_C", "", 0, 0.0, 0.0, 0.0, 45, false)),
            Some(mk_item(4, "Bola", "PrimalItem_WeaponBola_C", "", 0, 0.0, 0.0, 0.0, 12, false)),
            Some(mk_item(5, "Cryo Rex", "PrimalItem_WeaponEmptyCryopod_C", "", 2, 0.0, 0.0, 0.0, 1, false)),
            Some(mk_item(6, "Spyglass", "PrimalItem_WeaponSpyglass_C", "", 0, 0.0, 0.0, 0.0, 1, false)),
            Some(mk_item(7, "Grapple", "PrimalItemAmmo_GrapplingHook_C", "", 0, 0.0, 0.0, 0.0, 20, false)),
            Some(mk_item(8, "Parachute", "PrimalItemConsumable_Parachute_C", "", 0, 0.0, 0.0, 0.0, 5, false)),
            Some(mk_item(9, "Canteen", "PrimalItemConsumable_CanteenRefillable_C", "", 1, 85.0, 100.0, 0.0, 1, false)),
        ],
        shoulder_pet: Some(InspectDino {
            species: "Otter".into(),
            class_name: "Otter_Character_BP_C".into(),
            custom_name: "Pebble".into(),
            level: 248,
            hp: 1420.0,
            max_hp: 1600.0,
            saddle_armor: None,
            saddle_quality: 0,
            saddle_item: None,
            stats: Some(otter_stats),
            is_female: Some(false),
            imprint_pct: Some(100.0),
            imprinter: "Sam".into(),
            color_regions: [14, 18, 42, 0, 18, 5],
        }),
        mount: Some(InspectDino {
            species: "Pteranodon".into(),
            class_name: "Ptero_Character_BP_C".into(),
            custom_name: "Skystrike".into(),
            level: 291,
            hp: 1840.0,
            max_hp: 1840.0,
            saddle_armor: Some(124.0),
            saddle_quality: 5,
            saddle_item: Some(ptero_saddle),
            stats: Some(ptero_stats),
            is_female: Some(true),
            imprint_pct: Some(100.0),
            imprinter: "Sam".into(),
            color_regions: [54, 14, 5, 18, 79, 42],
        }),
    };

    let vp = mock_vp_matrix(player_pos, 90.0, VIEW_W / VIEW_H);

    MockWorld { snap, cfg, pings, waypoints, strokes, beds, players, loadout, vp }
}

/// Captures one named scenario frame directly from the real Rust HUD & Map draw functions.
pub struct PreviewScenario {
    pub id: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub scene_bg: &'static str,
    pub list: DrawList,
}

/// Generates all 6 required ARK-native UI preview scenarios (plus Inspect Survivor/Pet tabs,
/// 4-click suicide sequence frames, and cooldown bed frame) from the exact same Rust `DrawList` paths!
pub fn build_all_preview_scenarios() -> (Vec<PreviewScenario>, Vec<DrawList>, DrawList, Vec<DrawList>) {
    let w = build_mock_world();
    let atlas = builtin_fallback_atlas("TheIsland");
    let no_friend = |_: u64| false;
    let map_tex = Some(TextureRef::MapTile { native_res: 0 });

    let extras1 = MapDrawExtras {
        beds: &w.beds,
        live_players: &w.players,
        server_policy: ServerPlayerVisibility::All,
        is_admin: true,
        inspect_rt_res: 0,
        force_map_tile_tex: map_tex,
    };

    let mut cfg_full = w.cfg.clone();
    cfg_full.minimap.enabled = false;

    // --- Tab 1: In-Game HUD + Minimap + ESP + Sky Beam (NO 5-button webpage strip, NO dark pills!) ---
    let mut s1 = DrawList::new(VIEW_W, VIEW_H);
    draw_world_waypoints(&mut s1, &w.waypoints, w.snap.player_pos, 0.0, 0.0, &w.vp, 0.4);
    draw_friendly_esp(
        &mut s1,
        &w.players,
        w.snap.steam_id,
        w.snap.tribe_id,
        w.snap.player_pos,
        &w.vp,
        ServerPlayerVisibility::All,
        ClientPlayerMode::MapAndEsp,
    );
    draw_pings_to_list(&mut s1, &w.pings, &w.vp, Some(w.snap.player_pos), &w.cfg.ping);
    let mut ui1 = MapUiState::default();
    ui1.draw_to_list(&mut s1, &w.snap, &w.cfg, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    // --- Tab 2: Inspecting a Player Riding a Pteranodon (Mount / Survivor / Pet variants!) ---
    let extras_inspect = MapDrawExtras { inspect_rt_res: 0x20000, ..extras1 };
    let mut inspect_variants = Vec::with_capacity(3);
    for mode in [InspectViewMode::Mount, InspectViewMode::Character, InspectViewMode::Pet] {
        let mut lst = DrawList::new(VIEW_W, VIEW_H);
        let mut ui = MapUiState::default();
        ui.full_open = false;
        ui.interactive = true;
        ui.inspect.open_for("76561198000000002".into(), "Sam".into());
        ui.inspect.loadout = Some(w.loadout.clone());
        ui.inspect.view_mode = mode;
        ui.cursor = [640.0, 320.0];
        ui.draw_to_list(&mut lst, &w.snap, &cfg_full, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras_inspect, &no_friend);
        inspect_variants.push(lst);
    }
    let s2_inspect = inspect_variants[0].clone();

    // --- Tab 3: Full ARK Map & Spawn Explorer ---
    let mut s3_map = DrawList::new(VIEW_W, VIEW_H);
    let mut ui3 = MapUiState::default();
    ui3.full_open = true;
    ui3.interactive = true;
    ui3.spawns_open = true;
    ui3.selected_dino = Some(1); // Rex
    ui3.active_resources.insert("metal".into());
    ui3.selected_wp_id = Some(DEATH_WAYPOINT_ID.into());
    ui3.cursor = [700.0, 360.0];
    ui3.draw_to_list(&mut s3_map, &w.snap, &cfg_full, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    // --- Tab 4: 4-Click Skull Suicide ARK Dialog (`YEAH (4)` -> `(3)` -> `(2)` -> `(1)`) ---
    let mut suicide_frames = Vec::with_capacity(4);
    for clicks in [4u8, 3, 2, 1] {
        let mut lst = DrawList::new(VIEW_W, VIEW_H);
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.suicide_modal.open = true;
        ui.suicide_modal.clicks_left = clicks;
        ui.cursor = [712.0, 424.0];
        ui.draw_to_list(&mut lst, &w.snap, &cfg_full, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);
        suicide_frames.push(lst);
    }
    let s4_suicide = suicide_frames[0].clone();

    // --- Tab 5: Clickable Bed Wake-Up ARK Dialog (Ready & Cooldown variants) ---
    let mut s5_bed = DrawList::new(VIEW_W, VIEW_H);
    let mut ui5 = MapUiState::default();
    ui5.full_open = true;
    ui5.interactive = true;
    ui5.bed_modal.open_for(w.beds[0].clone()); // Main Base (Ready)
    ui5.cursor = [712.0, 424.0];
    ui5.draw_to_list(&mut s5_bed, &w.snap, &cfg_full, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    let mut s5_bed_cd = DrawList::new(VIEW_W, VIEW_H);
    let mut ui5_cd = MapUiState::default();
    ui5_cd.full_open = true;
    ui5_cd.interactive = true;
    ui5_cd.bed_modal.open_for(w.beds[1].clone()); // Volcano Bag (Cooldown 2m 15s)
    ui5_cd.cursor = [712.0, 424.0];
    ui5_cd.draw_to_list(&mut s5_bed_cd, &w.snap, &cfg_full, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    // --- Tab 6: Right-Click Player Context Menu ---
    let mut s6_menu = DrawList::new(VIEW_W, VIEW_H);
    let mut ui6 = MapUiState::default();
    ui6.full_open = true;
    ui6.interactive = true;
    ui6.player_menu.open_at(648.0, 340.0, w.players[0].clone());
    ui6.cursor = [700.0, 386.0];
    ui6.draw_to_list(&mut s6_menu, &w.snap, &cfg_full, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    let scenarios = vec![
        PreviewScenario {
            id: "hud-minimap",
            title: "1. HUD, Minimap, ESP & Sky Beam",
            subtitle: "Official ARK Island map in BorderBg/BaseBorderNormal bevel + single borderless HUD line + zero-box tribe ESP & pings + additive Death Bag sky beam",
            scene_bg: "world",
            list: s1,
        },
        PreviewScenario {
            id: "inspect-panel",
            title: "2. Inspect: Riding Pteranodon",
            subtitle: "ARK UUI_Inventory / UUI_DinoInventory glass panel: Survivor Tek/Flak gear + 10-slot Hotbar + Live 3D + Pteranodon 8 real StatsIcons bars & Ascendant Saddle",
            scene_bg: "world",
            list: s2_inspect,
        },
        PreviewScenario {
            id: "full-map",
            title: "3. Full ARK Map & Spawn Explorer",
            subtitle: "Big_Background + BorderBg + PanelBorderHighlight frame over official ARK Island map, GoBoldRegular30 header, StatsButton controls, real ARK Bed/Corpse icons",
            scene_bg: "world",
            list: s3_map,
        },
        PreviewScenario {
            id: "suicide-modal",
            title: "4. 4-Click Skull Suicide Dialog",
            subtitle: "ARK ConfirmationDialogGeneric glass modal + SkullIcon + StatsButtonNormal_Danger YEAH (4) -> (3) -> (2) -> (1)",
            scene_bg: "world",
            list: s4_suicide,
        },
        PreviewScenario {
            id: "bed-modal",
            title: "5. Clickable Bed Wake-Up Dialog",
            subtitle: "ARK ConfirmationDialogGeneric Fast Travel dialog + IconBedSelected / IconBedUnavailable + StatusColorGood (#00AE00) Ready state",
            scene_bg: "world",
            list: s5_bed,
        },
        PreviewScenario {
            id: "player-menu",
            title: "6. Right-Click Player Context Menu",
            subtitle: "ARK ToolTipBg + BaseBorderNormal + SplittingLine + StatsButtonHover row highlight for Inspect Loadout, Waypoint, Track, Follow & Admin TP",
            scene_bg: "world",
            list: s6_menu,
        },
    ];

    (scenarios, suicide_frames, s5_bed_cd, inspect_variants)
}

fn color_to_json(c: Color) -> String {
    format!(
        "[{},{},{},{}]",
        (c.r * 255.0).round() as u8,
        (c.g * 255.0).round() as u8,
        (c.b * 255.0).round() as u8,
        (c.a * 1000.0).round() / 1000.0
    )
}

fn f1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn f3(v: f32) -> f32 {
    (v * 1000.0).round() / 1000.0
}

fn draw_list_to_json(list: &DrawList) -> String {
    let mut out = String::with_capacity(list.cmds.len() * 110 + 64);
    let _ = write!(out, "{{\"w\":{},\"h\":{},\"cmds\":[", list.clip_x, list.clip_y);
    for (i, cmd) in list.cmds.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match cmd {
            DrawCmd::Rect { x, y, w, h, color, blend } => {
                let _ = write!(
                    out,
                    "{{\"t\":\"rect\",\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"c\":{},\"b\":\"{}\"}}",
                    f1(*x), f1(*y), f1(*w), f1(*h), color_to_json(*color), blend.as_str()
                );
            }
            DrawCmd::Line { x0, y0, x1, y1, thickness, color, blend } => {
                let _ = write!(
                    out,
                    "{{\"t\":\"line\",\"x0\":{},\"y0\":{},\"x1\":{},\"y1\":{},\"w\":{},\"c\":{},\"b\":\"{}\"}}",
                    f1(*x0), f1(*y0), f1(*x1), f1(*y1), f1(*thickness), color_to_json(*color), blend.as_str()
                );
            }
            DrawCmd::Triangle { tex, blend, tris } => {
                let _ = write!(
                    out,
                    "{{\"t\":\"tri\",\"tex\":\"{}\",\"b\":\"{}\",\"tris\":[",
                    tex.tag_str(), blend.as_str()
                );
                for (ti, tri) in tris.iter().enumerate() {
                    if ti > 0 {
                        out.push(',');
                    }
                    let _ = write!(
                        out,
                        "[{},{},{},{},{},{},{}]",
                        f1(tri[0].x),
                        f1(tri[0].y),
                        f1(tri[1].x),
                        f1(tri[1].y),
                        f1(tri[2].x),
                        f1(tri[2].y),
                        color_to_json(tri[0].color)
                    );
                }
                out.push_str("]}");
            }
            DrawCmd::NineSlice { x, y, w, h, border_px, tint, tex, blend } => {
                let uvb = tex.ark_tex().map_or(0.25, ArkUiTex::uv_border);
                let _ = write!(
                    out,
                    "{{\"t\":\"nineslice\",\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"bp\":{},\"uvb\":{},\"c\":{},\"tex\":\"{}\",\"b\":\"{}\"}}",
                    f1(*x), f1(*y), f1(*w), f1(*h), f1(*border_px), f3(uvb),
                    color_to_json(*tint), tex.tag_str(), blend.as_str()
                );
            }
            DrawCmd::Text { x, y, text, font, style, scale, color, align, center_y, shadow } => {
                let fsz = match font {
                    FontKind::Small => 13.5,
                    FontKind::Normal => 16.0,
                    FontKind::Big => 21.0,
                } * scale;
                let _ = write!(
                    out,
                    "{{\"t\":\"text\",\"x\":{},\"y\":{},\"s\":\"{}\",\"px\":{},\"st\":\"{}\",\"c\":{},\"a\":\"{}\",\"cy\":{},\"sh\":{}}}",
                    f1(*x),
                    f1(*y),
                    ark_loader_abi::shared::json_escape(text),
                    f1(fsz),
                    style.as_str(),
                    color_to_json(*color),
                    align.as_str(),
                    center_y,
                    shadow
                );
            }
            DrawCmd::TexturedQuad {
                x,
                y,
                w,
                h,
                u_center,
                v_center,
                uv_half_w,
                uv_half_h,
                rot_rad,
                circular,
                tint,
                tex,
                blend,
            } => {
                let _ = write!(
                    out,
                    "{{\"t\":\"quad\",\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"uc\":{},\"vc\":{},\"uhw\":{},\"uhh\":{},\"rot\":{},\"circ\":{},\"c\":{},\"tex\":\"{}\",\"b\":\"{}\"}}",
                    f1(*x), f1(*y), f1(*w), f1(*h),
                    f3(*u_center), f3(*v_center), f3(*uv_half_w), f3(*uv_half_h), f3(*rot_rad),
                    circular, color_to_json(*tint), tex.tag_str(), blend.as_str()
                );
            }
            DrawCmd::Beam {
                base_x,
                base_y,
                top_x,
                top_y,
                base_half_w,
                top_half_w,
                color,
                core_alpha,
                glow_alpha,
                blend,
            } => {
                let _ = write!(
                    out,
                    "{{\"t\":\"beam\",\"bx\":{},\"by\":{},\"tx\":{},\"ty\":{},\"bw\":{},\"tw\":{},\"c\":{},\"ca\":{},\"ga\":{},\"b\":\"{}\"}}",
                    f1(*base_x), f1(*base_y), f1(*top_x), f1(*top_y),
                    f1(*base_half_w), f1(*top_half_w),
                    color_to_json(*color), f3(*core_alpha), f3(*glow_alpha), blend.as_str()
                );
            }
        }
    }
    out.push_str("]}");
    out
}

/// Zero-dependency pure-Rust Base64 encoder for embedding decoded ARK `.png` textures in offline HTML5 previews.
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Loads all `.png` files from `dir` as `{ "<stem>": "data:image/png;base64,..." }` JSON.
fn load_assets_dir_json(dir: Option<&Path>) -> String {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    if let Some(d) = dir {
        if let Ok(entries) = std::fs::read_dir(d) {
            for ent in entries.flatten() {
                let path = ent.path();
                if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("png")) {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        // Skip large contact sheet PNG if present in ui-kit output dir.
                        if stem.eq_ignore_ascii_case("ui-kit-sheet") {
                            continue;
                        }
                        if let Ok(bytes) = std::fs::read(&path) {
                            let uri = format!("data:image/png;base64,{}", base64_encode(&bytes));
                            map.insert(stem.to_string(), uri);
                        }
                    }
                }
            }
        }
    }
    let mut out = String::from("{");
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\":\"{}\"", ark_loader_abi::shared::json_escape(k), v);
    }
    out.push('}');
    out
}

/// Generates a single self-contained interactive HTML5 Canvas preview embedding all 6 Rust-rendered
/// ARK-native `DrawCmd` views + real decoded official ARK PNG textures (when `ARK_PREVIEW_ASSETS_DIR` is set).
pub fn generate_preview_html() -> String {
    let assets_dir = std::env::var("ARK_PREVIEW_ASSETS_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from);
    generate_preview_html_with_assets(assets_dir.as_deref())
}

pub fn generate_preview_html_with_assets(assets_dir: Option<&Path>) -> String {
    let (scenarios, suicide_frames, bed_cd_frame, inspect_variants) = build_all_preview_scenarios();

    let mut scenes_json = String::from("[");
    for (i, sc) in scenarios.iter().enumerate() {
        if i > 0 {
            scenes_json.push(',');
        }
        let _ = write!(
            scenes_json,
            "{{\"id\":\"{}\",\"title\":\"{}\",\"subtitle\":\"{}\",\"bg\":\"{}\",\"frame\":{}}}",
            sc.id,
            ark_loader_abi::shared::json_escape(sc.title),
            ark_loader_abi::shared::json_escape(sc.subtitle),
            sc.scene_bg,
            draw_list_to_json(&sc.list),
        );
    }
    scenes_json.push(']');

    let mut suicide_json = String::from("[");
    for (i, f) in suicide_frames.iter().enumerate() {
        if i > 0 {
            suicide_json.push(',');
        }
        suicide_json.push_str(&draw_list_to_json(f));
    }
    suicide_json.push(']');

    let mut inspect_json = String::from("[");
    for (i, f) in inspect_variants.iter().enumerate() {
        if i > 0 {
            inspect_json.push(',');
        }
        inspect_json.push_str(&draw_list_to_json(f));
    }
    inspect_json.push(']');

    let bed_cd_json = draw_list_to_json(&bed_cd_frame);
    let assets_json = load_assets_dir_json(assets_dir);

    let mut html = String::with_capacity(
        scenes_json.len() + suicide_json.len() + inspect_json.len() + bed_cd_json.len() + assets_json.len() + 24_000,
    );
    html.push_str(HTML_HEAD);
    html.push_str("const ARK_ASSETS_DATA = ");
    html.push_str(&assets_json);
    html.push_str(";\nconst SCENES = ");
    html.push_str(&scenes_json);
    html.push_str(";\nconst SUICIDE_STEPS = ");
    html.push_str(&suicide_json);
    html.push_str(";\nconst INSPECT_VIEWS = ");
    html.push_str(&inspect_json);
    html.push_str(";\nconst BED_COOLDOWN_FRAME = ");
    html.push_str(&bed_cd_json);
    html.push_str(";\n");
    html.push_str(HTML_TAIL);
    html
}

const HTML_HEAD: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>ARK-Native UI — Offline Rust DrawCmd + Real Cooked Texture Preview</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    background: #02141c;
    color: #bcf4ff;
    font-family: "Open Sans", "Segoe UI", Roboto, sans-serif;
    padding: 12px 16px 22px;
  }
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    border-bottom: 1px solid #117f9a;
    padding-bottom: 8px;
    margin-bottom: 10px;
  }
  h1 {
    font-family: Impact, "Arial Narrow", "Segoe UI Semibold", sans-serif;
    font-size: 17px;
    letter-spacing: 0.9px;
    color: #88e9ff;
    text-transform: uppercase;
  }
  .meta { font-size: 12px; color: #71c8d6; }
  .tabs { display: flex; flex-wrap: wrap; gap: 6px; margin-bottom: 10px; }
  .tab {
    background: rgba(8, 97, 123, 0.72);
    color: #bcf4ff;
    border: 1px solid #117f9a;
    padding: 6px 11px;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    text-transform: uppercase;
    letter-spacing: 0.4px;
  }
  .tab:hover { border-color: #7be7ff; color: #ffffff; }
  .tab.active { background: #21829c; border-color: #80e7ff; color: #ffffff; box-shadow: 0 0 8px rgba(128,231,255,0.35); }
  .toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    background: rgba(0, 42, 58, 0.85);
    border: 1px solid #117f9a;
    padding: 7px 12px;
    margin-bottom: 10px;
    font-size: 12px;
    color: #bcf4ff;
  }
  .controls { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .btn {
    background: #08617b;
    color: #bcf4ff;
    border: 1px solid #117f9a;
    padding: 4px 10px;
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    cursor: pointer;
  }
  .btn:hover { border-color: #7be7ff; color: #fff; }
  .btn.active { background: #21829c; border-color: #80e7ff; color: #fff; }
  .btn.danger { background: #7b2d0b; border-color: #ff7984; color: #ffe5e5; }
  .btn.danger:hover { background: #9c2821; }
  .stage-wrap {
    width: 100%;
    max-width: 1280px;
    border: 1px solid #368596;
    background: #02141c;
    position: relative;
  }
  canvas.main { width: 100%; height: auto; display: block; }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(460px, 1fr));
    gap: 12px;
  }
  .grid-card {
    border: 1px solid #117f9a;
    background: rgba(0, 42, 58, 0.85);
    cursor: pointer;
  }
  .grid-card:hover { border-color: #80e7ff; }
  .grid-card-hdr {
    padding: 6px 10px;
    font-size: 12px;
    font-weight: 600;
    color: #88e9ff;
    text-transform: uppercase;
    border-bottom: 1px solid #117f9a;
    background: rgba(0, 13, 20, 0.72);
  }
  .grid-card canvas { width: 100%; height: auto; display: block; }
  .hidden { display: none; }
</style>
</head>
<body>
<header>
  <div>
    <h1>ARK-Native UI — Real Cooked Textures &amp; Rust DrawCmd Preview</h1>
    <div class="meta">100% authentic ARK cyan-teal glass panels, 9-slice buttons, 11 white StatsIcons, real item icons &amp; official Island map art</div>
  </div>
  <div class="meta" id="cmdCount"></div>
</header>

<div class="tabs" id="tabs"></div>
<div class="toolbar">
  <div id="subtitle"></div>
  <div class="controls" id="controls"></div>
</div>

<div id="singleView" class="stage-wrap">
  <canvas id="stage" class="main" width="1280" height="720"></canvas>
</div>
<div id="gridView" class="grid hidden"></div>

<script>
"##;

const HTML_TAIL: &str = r##"
// Preload all real decoded ARK PNG textures embedded in `ARK_ASSETS_DATA`
const LOADED_IMGS = {};
let assetsReadyCount = 0;
const totalAssets = Object.keys(ARK_ASSETS_DATA).length;

function onAssetReady() {
  assetsReadyCount++;
  if (assetsReadyCount >= totalAssets) render();
}

for (const [key, uri] of Object.entries(ARK_ASSETS_DATA)) {
  const img = new Image();
  img.onload = () => { LOADED_IMGS[key] = img; onAssetReady(); };
  img.onerror = onAssetReady;
  img.src = uri;
}

// Reusable offscreen scratch canvas for fast RGBA tinting (StatsIcons, Slot_Item_Quality_Overlay_BG, etc.)
const tintCanvas = document.createElement("canvas");
const tintCtx = tintCanvas.getContext("2d");

function drawTintedImage(ctx, img, sx, sy, sw, sh, dx, dy, dw, dh, tint) {
  const [r, g, b, a] = tint;
  if (a <= 0.004 || dw <= 0.5 || dh <= 0.5) return;
  ctx.save();
  ctx.globalAlpha *= a;
  if (r >= 252 && g >= 252 && b >= 252) {
    ctx.drawImage(img, sx, sy, sw, sh, dx, dy, dw, dh);
  } else {
    const tw = Math.max(1, Math.min(512, Math.round(dw)));
    const th = Math.max(1, Math.min(512, Math.round(dh)));
    if (tintCanvas.width !== tw || tintCanvas.height !== th) {
      tintCanvas.width = tw;
      tintCanvas.height = th;
    }
    tintCtx.clearRect(0, 0, tw, th);
    tintCtx.globalCompositeOperation = "source-over";
    tintCtx.drawImage(img, sx, sy, sw, sh, 0, 0, tw, th);
    tintCtx.globalCompositeOperation = "multiply";
    tintCtx.fillStyle = `rgb(${r},${g},${b})`;
    tintCtx.fillRect(0, 0, tw, th);
    tintCtx.globalCompositeOperation = "destination-in";
    tintCtx.drawImage(img, sx, sy, sw, sh, 0, 0, tw, th);
    tintCtx.globalCompositeOperation = "source-over";
    ctx.drawImage(tintCanvas, 0, 0, tw, th, dx, dy, dw, dh);
  }
  ctx.restore();
}

// True 9-slice renderer matching UE4 `nine_slice_tris` corner/edge/center geometry 1:1
function drawNineSliceImg(ctx, img, x, y, w, h, borderPx, uvb, tint) {
  const iw = img.naturalWidth || img.width;
  const ih = img.naturalHeight || img.height;
  if (!iw || !ih) return;
  const sb = Math.max(1, Math.round(Math.min(iw, ih) * uvb));
  const db = Math.min(borderPx, w * 0.45, h * 0.45);
  const sxs = [0, sb, iw - sb, iw];
  const sys = [0, sb, ih - sb, ih];
  const dxs = [x, x + db, x + w - db, x + w];
  const dys = [y, y + db, y + h - db, y + h];
  for (let row = 0; row < 3; row++) {
    const sh = sys[row + 1] - sys[row];
    const dh = dys[row + 1] - dys[row];
    if (sh <= 0 || dh <= 0.1) continue;
    for (let col = 0; col < 3; col++) {
      const sw = sxs[col + 1] - sxs[col];
      const dw = dxs[col + 1] - dxs[col];
      if (sw <= 0 || dw <= 0.1) continue;
      drawTintedImage(ctx, img, sxs[col], sys[row], sw, sh, dxs[col], dys[row], dw, dh, tint);
    }
  }
}

// Fallback procedural Island map when real `map_island` PNG isn't embedded (offline unit test)
const fallbackMapTex = (() => {
  const c = document.createElement("canvas");
  c.width = 512; c.height = 512;
  const g = c.getContext("2d");
  g.fillStyle = "#004657";
  g.fillRect(0, 0, 512, 512);
  g.beginPath();
  g.moveTo(82, 92); g.lineTo(220, 62); g.lineTo(395, 76); g.lineTo(448, 162);
  g.lineTo(436, 332); g.lineTo(392, 434); g.lineTo(240, 444); g.lineTo(96, 422);
  g.lineTo(64, 290); g.closePath();
  g.fillStyle = "#8a9971"; g.fill();
  g.strokeStyle = "#d9cfa1"; g.lineWidth = 5; g.stroke();
  g.beginPath(); g.ellipse(155, 138, 72, 52, -0.25, 0, Math.PI * 2);
  g.fillStyle = "#dbe6ed"; g.fill();
  g.beginPath(); g.ellipse(248, 286, 68, 50, 0.1, 0, Math.PI * 2);
  g.fillStyle = "#5c6f46"; g.fill();
  g.beginPath(); g.arc(212, 198, 28, 0, Math.PI * 2);
  g.fillStyle = "#625b58"; g.fill();
  g.strokeStyle = "#2b758a"; g.lineWidth = 5;
  g.beginPath(); g.moveTo(118, 240); g.quadraticCurveTo(250, 232, 398, 252); g.stroke();
  g.beginPath(); g.moveTo(260, 238); g.quadraticCurveTo(286, 340, 230, 428); g.stroke();
  return c;
})();

function rgba(c) { return `rgba(${c[0]},${c[1]},${c[2]},${c[3]})`; }

// Bright, realistic sunlit ARK: Survival Evolved Island coastline/Redwoods sky backdrop!
const backdropCanvas = (() => {
  const c = document.createElement("canvas");
  c.width = 1280; c.height = 720;
  const ctx = c.getContext("2d");
  const w = 1280, h = 720;

  // 1. Bright tropical afternoon ARK sky gradient
  const sky = ctx.createLinearGradient(0, 0, 0, h * 0.58);
  sky.addColorStop(0.0, "#1c67b8");
  sky.addColorStop(0.35, "#4296dc");
  sky.addColorStop(0.72, "#87c9ee");
  sky.addColorStop(1.0, "#d8f0f7");
  ctx.fillStyle = sky;
  ctx.fillRect(0, 0, w, h * 0.58);

  // 2. Warm afternoon sun + atmospheric glow
  const sunGrad = ctx.createRadialGradient(230, 118, 8, 230, 118, 260);
  sunGrad.addColorStop(0.0, "rgba(255, 252, 230, 0.95)");
  sunGrad.addColorStop(0.18, "rgba(255, 244, 200, 0.55)");
  sunGrad.addColorStop(0.55, "rgba(180, 230, 255, 0.16)");
  sunGrad.addColorStop(1.0, "rgba(180, 230, 255, 0)");
  ctx.fillStyle = sunGrad;
  ctx.fillRect(0, 0, 560, 420);

  // 3. Soft sunlit tropical cumulus clouds
  function cloud(cx, cy, sx, sy, alpha) {
    ctx.save();
    ctx.fillStyle = `rgba(248, 253, 255, ${alpha})`;
    for (const [ox, oy, rx, ry] of [[-0.45, 0.12, 0.42, 0.36], [0, -0.06, 0.52, 0.46], [0.46, 0.10, 0.38, 0.34]]) {
      ctx.beginPath();
      ctx.ellipse(cx + ox * sx, cy + oy * sy, rx * sx, ry * sy, 0, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
  }
  cloud(470, 115, 130, 44, 0.68);
  cloud(790, 92, 165, 50, 0.58);
  cloud(1040, 145, 110, 36, 0.52);
  cloud(120, 185, 95, 30, 0.45);

  // 4. Iconic distant ARK Green Obelisk rising above the mountain ridge!
  ctx.save();
  const obX = 765, obTop = 104, obBot = 335;
  const obGlow = ctx.createRadialGradient(obX, obTop + 55, 4, obX, obTop + 55, 90);
  obGlow.addColorStop(0, "rgba(120, 255, 168, 0.45)");
  obGlow.addColorStop(1, "rgba(120, 255, 168, 0)");
  ctx.fillStyle = obGlow;
  ctx.fillRect(obX - 95, obTop - 30, 190, 220);
  ctx.fillStyle = "rgba(62, 102, 118, 0.78)";
  ctx.beginPath();
  ctx.moveTo(obX, obTop);
  ctx.lineTo(obX + 14, obBot);
  ctx.lineTo(obX - 14, obBot);
  ctx.closePath();
  ctx.fill();
  ctx.strokeStyle = "rgba(122, 255, 178, 0.85)";
  ctx.lineWidth = 2;
  ctx.beginPath(); ctx.moveTo(obX, obTop + 14); ctx.lineTo(obX, obBot - 16); ctx.stroke();
  ctx.restore();

  // 5. Distant atmospheric Island mountain & Volcano ridge
  const mtn1 = ctx.createLinearGradient(0, 260, 0, 420);
  mtn1.addColorStop(0, "#6899a8");
  mtn1.addColorStop(1, "#4c7d7c");
  ctx.fillStyle = mtn1;
  ctx.beginPath();
  ctx.moveTo(0, 395);
  ctx.lineTo(130, 326); ctx.lineTo(255, 352); ctx.lineTo(385, 272); // Volcano peak
  ctx.lineTo(445, 276); ctx.lineTo(548, 344); ctx.lineTo(680, 312);
  ctx.lineTo(845, 348); ctx.lineTo(1010, 294); ctx.lineTo(1165, 336);
  ctx.lineTo(w, 365); ctx.lineTo(w, 460); ctx.lineTo(0, 460); ctx.closePath();
  ctx.fill();

  // 6. Sunlit turquoise Island ocean bay + shimmering sun reflections
  const sea = ctx.createLinearGradient(0, 398, 0, 560);
  sea.addColorStop(0, "#248ba8");
  sea.addColorStop(0.5, "#197290");
  sea.addColorStop(1, "#125b76");
  ctx.fillStyle = sea;
  ctx.fillRect(0, 398, w, 160);
  ctx.fillStyle = "rgba(210, 248, 255, 0.25)";
  for (let i = 0; i < 42; i++) {
    const rx = (i * 97 + 45) % w;
    const ry = 408 + ((i * 31) % 115);
    ctx.fillRect(rx, ry, 24 + (i % 5) * 14, 2);
  }

  // 7. Sunlit emerald Island jungle & Redwood coastline hills (left & right coves)
  const hillL = ctx.createLinearGradient(0, 360, 0, 620);
  hillL.addColorStop(0, "#3b7c46");
  hillL.addColorStop(0.6, "#2c6134");
  hillL.addColorStop(1, "#1e4526");
  ctx.fillStyle = hillL;
  ctx.beginPath();
  ctx.moveTo(0, 372);
  ctx.quadraticCurveTo(185, 345, 370, 422);
  ctx.quadraticCurveTo(510, 468, 610, 515);
  ctx.lineTo(0, 590); ctx.closePath();
  ctx.fill();

  const hillR = ctx.createLinearGradient(0, 390, 0, 660);
  hillR.addColorStop(0, "#357342");
  hillR.addColorStop(1, "#1c4023");
  ctx.fillStyle = hillR;
  ctx.beginPath();
  ctx.moveTo(w, 385);
  ctx.quadraticCurveTo(1060, 372, 860, 456);
  ctx.quadraticCurveTo(720, 512, 560, 550);
  ctx.lineTo(w, 640); ctx.closePath();
  ctx.fill();

  // Tall Redwood tree silhouettes along the sunny left ridge
  ctx.fillStyle = "#234e2a";
  for (let i = 0; i < 16; i++) {
    const tx = 18 + i * 28;
    const ty = 370 + Math.sin(i * 0.7) * 18 + i * 3.5;
    const th = 58 + (i % 3) * 22;
    ctx.fillRect(tx, ty - th, 6, th);
    ctx.beginPath();
    ctx.moveTo(tx + 3, ty - th - 26);
    ctx.lineTo(tx + 18, ty - th + 16);
    ctx.lineTo(tx - 12, ty - th + 16);
    ctx.closePath();
    ctx.fill();
  }

  // 8. Warm golden sandy Island beach & grassy foreground bank
  const beach = ctx.createLinearGradient(0, 515, 0, h);
  beach.addColorStop(0.0, "#d4c28d");
  beach.addColorStop(0.32, "#bfa972");
  beach.addColorStop(0.55, "#597e3f");
  beach.addColorStop(1.0, "#2f4f26");
  ctx.fillStyle = beach;
  ctx.beginPath();
  ctx.moveTo(0, 530);
  ctx.quadraticCurveTo(320, 495, 650, 538);
  ctx.quadraticCurveTo(980, 578, w, 515);
  ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath();
  ctx.fill();

  // Soft golden sunlight rim across foreground
  const rim = ctx.createLinearGradient(0, 520, w, h);
  rim.addColorStop(0, "rgba(255, 240, 185, 0.14)");
  rim.addColorStop(1, "rgba(0, 28, 38, 0.18)");
  ctx.fillStyle = rim;
  ctx.fillRect(0, 510, w, h - 510);
  return c;
})();

function draw3DTurntable(ctx, q, yawDeg, inspectTab) {
  ctx.save();
  ctx.beginPath(); ctx.rect(q.x, q.y, q.w, q.h); ctx.clip();

  // Deep ARK translucent viewport backdrop gradient
  const bg = ctx.createLinearGradient(q.x, q.y, q.x, q.y + q.h);
  bg.addColorStop(0, "rgba(0, 26, 38, 0.88)");
  bg.addColorStop(0.65, "rgba(0, 15, 24, 0.94)");
  bg.addColorStop(1, "rgba(2, 34, 46, 0.92)");
  ctx.fillStyle = bg;
  ctx.fillRect(q.x, q.y, q.w, q.h);

  const cx = q.x + q.w * 0.5;
  const baseY = q.y + q.h - 26;
  const rad = yawDeg * Math.PI / 180;
  const sw = Math.cos(rad);
  const side = Math.sin(rad);

  // Cyan holographic ARK turntable floor rings
  ctx.strokeStyle = "rgba(128, 231, 255, 0.35)";
  ctx.lineWidth = 1.1;
  ctx.beginPath(); ctx.ellipse(cx, baseY, 68, 15, 0, 0, Math.PI * 2); ctx.stroke();
  ctx.strokeStyle = "rgba(17, 127, 154, 0.55)";
  ctx.beginPath(); ctx.ellipse(cx, baseY, 38, 8.5, 0, 0, Math.PI * 2); ctx.stroke();

  if (inspectTab === 0) {
    // Stylized Pteranodon + Tek-armored Rider silhouette in live 3D orbit!
    const wingSpan = 74 + Math.abs(sw) * 28;
    // Pteranodon wings (cyan/slate ARK mutation colors #38BDF8 + #1B2028)
    ctx.fillStyle = "rgba(26, 118, 154, 0.82)";
    ctx.strokeStyle = "#80e7ff";
    ctx.lineWidth = 1.3;
    ctx.beginPath();
    ctx.moveTo(cx, baseY - 102);
    ctx.quadraticCurveTo(cx - wingSpan * 0.6, baseY - 154, cx - wingSpan, baseY - 94);
    ctx.quadraticCurveTo(cx - wingSpan * 0.45, baseY - 82, cx, baseY - 84);
    ctx.quadraticCurveTo(cx + wingSpan * 0.45, baseY - 82, cx + wingSpan, baseY - 94);
    ctx.quadraticCurveTo(cx + wingSpan * 0.6, baseY - 154, cx, baseY - 102);
    ctx.closePath();
    ctx.fill();
    ctx.stroke();

    // Pteranodon body & Ascendant cyan saddle
    ctx.fillStyle = "#1c3847";
    ctx.beginPath(); ctx.ellipse(cx, baseY - 88, 16 + Math.abs(side) * 8, 26, 0, 0, Math.PI * 2); ctx.fill();
    ctx.fillStyle = "#00a3ce";
    ctx.fillRect(cx - 12, baseY - 100, 24, 14);
    ctx.strokeStyle = "#00ffff";
    ctx.strokeRect(cx - 12, baseY - 100, 24, 14);

    // Pteranodon crest & beak pointing along yaw
    const beakDir = sw >= 0 ? 1 : -1;
    ctx.fillStyle = "#38bdf8";
    ctx.beginPath();
    ctx.moveTo(cx - beakDir * 24, baseY - 126);
    ctx.lineTo(cx + beakDir * 6, baseY - 116);
    ctx.lineTo(cx + beakDir * 34, baseY - 104);
    ctx.lineTo(cx + beakDir * 2, baseY - 104);
    ctx.closePath();
    ctx.fill();

    // Survivor seated in Tek Helmet + Flak Armor on the Pteranodon saddle!
    ctx.fillStyle = "#2b4252";
    ctx.fillRect(cx - 10, baseY - 134, 20, 34);
    ctx.strokeStyle = "#ffff00";
    ctx.strokeRect(cx - 10, baseY - 134, 20, 34);
    ctx.fillStyle = "#355568";
    ctx.beginPath(); ctx.arc(cx, baseY - 144, 10, 0, Math.PI * 2); ctx.fill();
    ctx.strokeStyle = "#00ffff"; ctx.stroke();
    ctx.fillStyle = "#00ffff";
    ctx.fillRect(cx - 5 + side * 4, baseY - 146, 10, 3);
  } else if (inspectTab === 2 && LOADED_IMGS["dino_otter_head"]) {
    drawTintedImage(ctx, LOADED_IMGS["dino_otter_head"], 0, 0, LOADED_IMGS["dino_otter_head"].width, LOADED_IMGS["dino_otter_head"].height, cx - 56, q.y + 38, 112, 112, [128, 231, 255, 0.95]);
  } else {
    // Full Survivor + Otter Shoulder Pet turntable
    const torsoW = 22 + Math.abs(sw) * 14;
    const legOff = 8 * Math.abs(sw) + 2;
    ctx.fillStyle = "#223b4a";
    ctx.fillRect(cx - legOff - 6, baseY - 68, 12, 62);
    ctx.fillRect(cx + legOff - 6, baseY - 68, 12, 62);
    ctx.fillStyle = "#2c4c5e";
    ctx.fillRect(cx - torsoW * 0.5, baseY - 130, torsoW, 64);
    ctx.strokeStyle = "#ffff00"; ctx.lineWidth = 1.3;
    ctx.strokeRect(cx - torsoW * 0.5, baseY - 130, torsoW, 64);
    const armSpan = torsoW * 0.5 + 4;
    ctx.fillStyle = "#223b4a";
    ctx.fillRect(cx - armSpan - 8, baseY - 126, 9, 52);
    ctx.fillRect(cx + armSpan - 1, baseY - 126, 9, 52);
    ctx.fillStyle = "#35596e";
    ctx.beginPath(); ctx.arc(cx, baseY - 148, 14, 0, Math.PI * 2); ctx.fill();
    ctx.strokeStyle = "#00ffff"; ctx.stroke();
    ctx.fillStyle = "#00ffff";
    ctx.fillRect(cx - 7 + side * 5, baseY - 151, 14, 4);
    const petX = cx + (torsoW * 0.5 + 4) * (sw >= 0 ? 1 : -1);
    ctx.fillStyle = "#79e4ff";
    ctx.beginPath(); ctx.ellipse(petX, baseY - 136, 9, 7, 0, 0, Math.PI * 2); ctx.fill();
  }
  ctx.restore();
}

function fallbackNineSlice(ctx, cmd) {
  const fills = {
    big_background: "rgba(0, 42, 58, 0.84)",
    border_panel_bg: "rgba(0, 13, 20, 0.45)",
    border_panel_highlight: "rgba(0, 0, 0, 0)",
    border_normal: "rgba(0, 13, 20, 0.52)",
    border_highlight: "rgba(0, 13, 20, 0.52)",
    border_progressbar: "rgba(0, 13, 20, 0.55)",
    panel_bg_tooltip: "rgba(6, 72, 92, 0.94)",
    button_normal: "rgba(8, 97, 123, 0.96)",
    button_hover: "rgba(8, 97, 123, 0.97)",
    button_pressed: "rgba(33, 130, 156, 0.98)",
    button_danger_normal: "rgba(123, 45, 11, 0.97)",
    button_danger_hover: "rgba(123, 45, 11, 0.97)",
    button_danger_pressed: "rgba(156, 40, 33, 0.98)",
    slot_selected: "rgba(0, 140, 171, 0.42)",
  };
  const borders = {
    big_background: "rgba(54, 133, 150, 0.65)",
    border_panel_bg: "rgba(54, 133, 150, 0.68)",
    border_panel_highlight: "rgba(128, 231, 255, 0.85)",
    border_normal: "rgba(17, 127, 154, 1.0)",
    border_highlight: "rgba(128, 231, 255, 1.0)",
    border_progressbar: "rgba(17, 127, 154, 1.0)",
    panel_bg_tooltip: "rgba(17, 127, 154, 1.0)",
    button_normal: "rgba(0, 57, 74, 0.80)",
    button_hover: "rgba(123, 231, 255, 1.0)",
    button_pressed: "rgba(123, 235, 255, 1.0)",
    button_danger_normal: "rgba(74, 36, 0, 0.78)",
    button_danger_hover: "rgba(255, 121, 132, 1.0)",
    button_danger_pressed: "rgba(255, 121, 132, 1.0)",
    slot_selected: "rgba(196, 243, 255, 1.0)",
  };
  ctx.save();
  ctx.globalAlpha *= cmd.c[3];
  ctx.fillStyle = fills[cmd.tex] || "rgba(0, 13, 20, 0.52)";
  ctx.fillRect(cmd.x, cmd.y, cmd.w, cmd.h);
  ctx.strokeStyle = borders[cmd.tex] || "rgba(17, 127, 154, 1.0)";
  ctx.lineWidth = 1.4;
  ctx.strokeRect(cmd.x + 0.5, cmd.y + 0.5, cmd.w - 1, cmd.h - 1);
  ctx.restore();
}

function replayDrawList(ctx, frame, opts = {}) {
  ctx.drawImage(backdropCanvas, 0, 0, frame.w, frame.h);
  const mapImg = LOADED_IMGS["map_island"] || LOADED_IMGS["map_spawn_filled"] || fallbackMapTex;

  for (const cmd of frame.cmds) {
    ctx.save();
    if (cmd.b === "additive") ctx.globalCompositeOperation = "lighter";
    else ctx.globalCompositeOperation = "source-over";

    if (cmd.t === "rect") {
      ctx.fillStyle = rgba(cmd.c);
      ctx.fillRect(cmd.x, cmd.y, cmd.w, cmd.h);
    } else if (cmd.t === "line") {
      ctx.strokeStyle = rgba(cmd.c);
      ctx.lineWidth = cmd.w;
      ctx.beginPath();
      ctx.moveTo(cmd.x0, cmd.y0);
      ctx.lineTo(cmd.x1, cmd.y1);
      ctx.stroke();
    } else if (cmd.t === "tri") {
      for (const tr of cmd.tris) {
        ctx.fillStyle = rgba(tr[6]);
        ctx.beginPath();
        ctx.moveTo(tr[0], tr[1]);
        ctx.lineTo(tr[2], tr[3]);
        ctx.lineTo(tr[4], tr[5]);
        ctx.closePath();
        ctx.fill();
      }
    } else if (cmd.t === "nineslice") {
      const img = LOADED_IMGS[cmd.tex];
      if (img) {
        if (cmd.tex === "big_background") {
          drawTintedImage(ctx, img, 0, 0, img.naturalWidth, img.naturalHeight, cmd.x, cmd.y, cmd.w, cmd.h, cmd.c);
        } else {
          drawNineSliceImg(ctx, img, cmd.x, cmd.y, cmd.w, cmd.h, cmd.bp, cmd.uvb, cmd.c);
        }
      } else {
        fallbackNineSlice(ctx, cmd);
      }
    } else if (cmd.t === "beam") {
      const drawRibbon = (mult, peak, rgb) => {
        const gradV = ctx.createLinearGradient(cmd.bx, cmd.by, cmd.tx, cmd.ty);
        gradV.addColorStop(0, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},${peak})`);
        gradV.addColorStop(0.45, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},${(peak * 0.45).toFixed(3)})`);
        gradV.addColorStop(1, `rgba(${rgb[0]},${rgb[1]},${rgb[2]},0)`);
        ctx.fillStyle = gradV;
        ctx.beginPath();
        ctx.moveTo(cmd.bx - cmd.bw * mult, cmd.by);
        ctx.lineTo(cmd.bx + cmd.bw * mult, cmd.by);
        ctx.lineTo(cmd.tx + cmd.tw * mult, cmd.ty);
        ctx.lineTo(cmd.tx - cmd.tw * mult, cmd.ty);
        ctx.closePath();
        ctx.fill();
      };
      drawRibbon(2.4, cmd.ga, cmd.c);
      const coreRgb = [
        Math.min(255, Math.round(cmd.c[0] * 0.45 + 140)),
        Math.min(255, Math.round(cmd.c[1] * 0.45 + 140)),
        Math.min(255, Math.round(cmd.c[2] * 0.45 + 140)),
      ];
      drawRibbon(0.45, cmd.ca, coreRgb);
    } else if (cmd.t === "quad") {
      if (cmd.tex === "map_tile") {
        ctx.save();
        if (cmd.circ) {
          ctx.beginPath();
          ctx.arc(cmd.x + cmd.w * 0.5, cmd.y + cmd.h * 0.5, Math.min(cmd.w, cmd.h) * 0.5, 0, Math.PI * 2);
          ctx.clip();
        } else {
          ctx.beginPath(); ctx.rect(cmd.x, cmd.y, cmd.w, cmd.h); ctx.clip();
        }
        ctx.globalAlpha = cmd.c[3];
        const mw = mapImg.naturalWidth || mapImg.width;
        const mh = mapImg.naturalHeight || mapImg.height;
        const sx = (cmd.uc - cmd.uhw) * mw;
        const sy = (cmd.vc - cmd.uhh) * mh;
        const sw = cmd.uhw * 2 * mw;
        const sh = cmd.uhh * 2 * mh;
        ctx.drawImage(mapImg, sx, sy, sw, sh, cmd.x, cmd.y, cmd.w, cmd.h);
        ctx.restore();
      } else if (cmd.tex === "inspect_rt") {
        draw3DTurntable(ctx, cmd, opts.orbitYaw ?? 28, opts.inspectTab ?? 0);
      } else {
        const img = LOADED_IMGS[cmd.tex];
        if (img) {
          if (Math.abs(cmd.rot) > 0.001) {
            ctx.save();
            ctx.translate(cmd.x + cmd.w * 0.5, cmd.y + cmd.h * 0.5);
            ctx.rotate(cmd.rot);
            drawTintedImage(ctx, img, 0, 0, img.naturalWidth, img.naturalHeight, -cmd.w * 0.5, -cmd.h * 0.5, cmd.w, cmd.h, cmd.c);
            ctx.restore();
          } else {
            drawTintedImage(ctx, img, 0, 0, img.naturalWidth, img.naturalHeight, cmd.x, cmd.y, cmd.w, cmd.h, cmd.c);
          }
        } else if (cmd.tex === "panel_divider") {
          const g = ctx.createLinearGradient(cmd.x, cmd.y, cmd.x + cmd.w, cmd.y);
          g.addColorStop(0, "rgba(128,231,255,0)");
          g.addColorStop(0.5, "rgba(128,231,255,0.55)");
          g.addColorStop(1, "rgba(128,231,255,0)");
          ctx.fillStyle = g;
          ctx.fillRect(cmd.x, cmd.y, cmd.w, Math.max(1.5, cmd.h));
        } else if (cmd.tex === "slot_normal") {
          ctx.fillStyle = "rgba(8, 46, 58, 0.64)";
          ctx.fillRect(cmd.x, cmd.y, cmd.w, cmd.h);
        } else if (cmd.tex === "slot_quality_overlay") {
          const cx = cmd.x + cmd.w * 0.5, cy = cmd.y + cmd.h * 0.5;
          const rg = ctx.createRadialGradient(cx, cy, 2, cx, cy, cmd.w * 0.65);
          rg.addColorStop(0, `rgba(${cmd.c[0]},${cmd.c[1]},${cmd.c[2]},0.38)`);
          rg.addColorStop(1, `rgba(${cmd.c[0]},${cmd.c[1]},${cmd.c[2]},0)`);
          ctx.fillStyle = rg;
          ctx.fillRect(cmd.x, cmd.y, cmd.w, cmd.h);
        }
      }
    } else if (cmd.t === "text") {
      const px = Math.max(9.5, cmd.px);
      if (cmd.st === "header") {
        ctx.font = `700 ${px.toFixed(1)}px Impact, "Arial Narrow", "Segoe UI Semibold", sans-serif`;
      } else if (cmd.st === "semibold" || cmd.st === "stat") {
        ctx.font = `600 ${px.toFixed(1)}px "Open Sans", "Segoe UI", sans-serif`;
      } else {
        ctx.font = `500 ${px.toFixed(1)}px "Open Sans", "Segoe UI", sans-serif`;
      }
      ctx.textAlign = cmd.a === "center" ? "center" : cmd.a === "right" ? "right" : "left";
      ctx.textBaseline = cmd.cy ? "middle" : "top";
      if (cmd.sh) {
        ctx.shadowColor = "rgba(0, 0, 0, 0.85)";
        ctx.shadowBlur = 2.5;
        ctx.shadowOffsetX = 1.2;
        ctx.shadowOffsetY = 1.2;
      }
      ctx.fillStyle = rgba(cmd.c);
      ctx.fillText(cmd.s, cmd.x, cmd.y);
    }
    ctx.restore();
  }
}

// Interactive state
let activeIdx = 0;
let gridMode = false;
let suicideStep = 0;
let bedCooldown = false;
let inspectTab = 0; // 0 = Mount (Pteranodon), 1 = Survivor, 2 = Shoulder Pet
let orbitYaw = 28;
let draggingOrbit = false;
let lastOrbitX = 0;

const tabsEl = document.getElementById("tabs");
const subtitleEl = document.getElementById("subtitle");
const controlsEl = document.getElementById("controls");
const cmdCountEl = document.getElementById("cmdCount");
const singleView = document.getElementById("singleView");
const gridView = document.getElementById("gridView");
const stage = document.getElementById("stage");
const stageCtx = stage.getContext("2d");

function renderTabs() {
  tabsEl.innerHTML = "";
  SCENES.forEach((sc, i) => {
    const b = document.createElement("button");
    b.className = "tab" + (!gridMode && activeIdx === i ? " active" : "");
    b.textContent = sc.title;
    b.onclick = () => { gridMode = false; activeIdx = i; render(); };
    tabsEl.appendChild(b);
  });
  const gb = document.createElement("button");
  gb.className = "tab" + (gridMode ? " active" : "");
  gb.textContent = "All 6 Overview";
  gb.onclick = () => { gridMode = true; render(); };
  tabsEl.appendChild(gb);
}

function renderActiveScene() {
  const sc = SCENES[activeIdx];
  subtitleEl.textContent = sc.subtitle;
  controlsEl.innerHTML = "";

  let frame = sc.frame;
  if (sc.id === "inspect-panel") {
    frame = INSPECT_VIEWS[inspectTab] || sc.frame;
    for (const [idx, lbl] of [[0, "Mount: Pteranodon"], [1, "Survivor Stats"], [2, "Shoulder Pet: Otter"]]) {
      const b = document.createElement("button");
      b.className = "btn" + (inspectTab === idx ? " active" : "");
      b.textContent = lbl;
      b.onclick = () => { inspectTab = idx; renderActiveScene(); };
      controlsEl.appendChild(b);
    }
  } else if (sc.id === "suicide-modal") {
    frame = SUICIDE_STEPS[Math.min(suicideStep, 3)];
    const btn = document.createElement("button");
    btn.className = "btn danger";
    btn.textContent = suicideStep < 4 ? `Click YEAH (${4 - suicideStep})` : "Triggered: arkmods suicide (Reset)";
    btn.onclick = () => { suicideStep = (suicideStep + 1) % 5; renderActiveScene(); };
    controlsEl.appendChild(btn);
  } else if (sc.id === "bed-modal") {
    frame = bedCooldown ? BED_COOLDOWN_FRAME : sc.frame;
    const btn = document.createElement("button");
    btn.className = "btn";
    btn.textContent = bedCooldown ? "Showing: Cooldown Bag (Switch to Ready)" : "Showing: Ready Bed (Switch to Cooldown)";
    btn.onclick = () => { bedCooldown = !bedCooldown; renderActiveScene(); };
    controlsEl.appendChild(btn);
  }

  cmdCountEl.textContent = `${frame.cmds.length} DrawCmds • ${Object.keys(LOADED_IMGS).length} real ARK PNGs`;
  replayDrawList(stageCtx, frame, { orbitYaw, inspectTab });

  if (sc.id === "suicide-modal" && suicideStep === 4) {
    stageCtx.fillStyle = "rgba(0, 42, 58, 0.95)";
    stageCtx.fillRect(430, 316, 420, 88);
    stageCtx.strokeStyle = "#ff7984";
    stageCtx.lineWidth = 1.5;
    stageCtx.strokeRect(430, 316, 420, 88);
    stageCtx.fillStyle = "#88e9ff";
    stageCtx.font = "600 15px 'Open Sans', sans-serif";
    stageCtx.textAlign = "center";
    stageCtx.fillText("Sent to livemods: arkmods suicide", 640, 354);
    stageCtx.fillStyle = "#bcf4ff";
    stageCtx.font = "12px 'Open Sans', sans-serif";
    stageCtx.fillText("Dialog & map closed cleanly after 4th click", 640, 378);
  }
}

function renderGrid() {
  subtitleEl.textContent = "All 6 ARK-native views rendered from compiled Rust DrawCmd lists + real cooked ARK textures";
  controlsEl.innerHTML = "";
  cmdCountEl.textContent = `${SCENES.reduce((a, s) => a + s.frame.cmds.length, 0)} DrawCmds • ${Object.keys(LOADED_IMGS).length} real ARK PNGs`;
  gridView.innerHTML = "";
  SCENES.forEach((sc, i) => {
    const card = document.createElement("div");
    card.className = "grid-card";
    card.onclick = () => { gridMode = false; activeIdx = i; render(); };
    const hdr = document.createElement("div");
    hdr.className = "grid-card-hdr";
    hdr.textContent = sc.title;
    const cv = document.createElement("canvas");
    cv.width = 1280; cv.height = 720;
    replayDrawList(cv.getContext("2d"), sc.frame, { orbitYaw: 28, inspectTab: 0 });
    card.appendChild(hdr);
    card.appendChild(cv);
    gridView.appendChild(card);
  });
}

function render() {
  renderTabs();
  singleView.classList.toggle("hidden", gridMode);
  gridView.classList.toggle("hidden", !gridMode);
  if (gridMode) renderGrid();
  else renderActiveScene();
}

stage.addEventListener("mousedown", (e) => {
  if (SCENES[activeIdx].id === "inspect-panel") {
    draggingOrbit = true; lastOrbitX = e.clientX;
  } else if (SCENES[activeIdx].id === "suicide-modal") {
    suicideStep = (suicideStep + 1) % 5; renderActiveScene();
  }
});
window.addEventListener("mouseup", () => { draggingOrbit = false; });
window.addEventListener("mousemove", (e) => {
  if (!draggingOrbit) return;
  orbitYaw = (orbitYaw + (e.clientX - lastOrbitX) * 0.8) % 360;
  lastOrbitX = e.clientX;
  renderActiveScene();
});

render();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_interactive_html5_preview_for_all_six_ark_native_views() {
        let (scenarios, suicide_steps, bed_cd, inspect_views) = build_all_preview_scenarios();
        assert_eq!(scenarios.len(), 6);
        assert_eq!(suicide_steps.len(), 4);
        assert_eq!(inspect_views.len(), 3);
        assert!(!bed_cd.cmds.is_empty());

        for sc in &scenarios {
            assert!(sc.list.cmds.len() > 25, "scenario {} too sparse: {}", sc.id, sc.list.cmds.len());
        }

        // Tab 1: HUD + Minimap + ESP + Sky Beam has NO 5-button webpage strip ("Map"|"Ter"|"Spn"|"Drw"|"Set")
        // and includes single borderless HUD line, additive sky beam, and 310 m friendly ESP.
        assert!(scenarios[0].list.cmds.iter().any(|c| matches!(c, DrawCmd::Beam { .. })));
        assert!(scenarios[0].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("310 m"))));
        assert!(scenarios[0].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("54.2, 48.7") && text.contains("Redwoods"))));
        assert!(!scenarios[0].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Spn" || text == "Drw")));

        // Tab 2: Inspecting a player riding a Pteranodon includes NineSlice ARK glass, live 3D RT,
        // Pteranodon dino stats (1,840 / 1,840, 412.5%, 135.0%), and Saddle!
        assert!(scenarios[1].list.cmds.iter().any(|c| matches!(c, DrawCmd::NineSlice { .. })));
        assert!(scenarios[1].list.cmds.iter().any(|c| matches!(c, DrawCmd::TexturedQuad { tex: TextureRef::InspectRenderTarget { .. }, .. })));
        assert!(scenarios[1].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("SKYSTRIKE"))));
        assert!(scenarios[1].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("1,840 / 1,840"))));
        assert!(scenarios[1].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("412.5%"))));

        // Tab 4: 4-click Skull Suicide ARK Dialog has exact headline & YEAH (4)..(1)
        assert!(suicide_steps[0].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Are you sure you want to fucking die?")));
        assert!(suicide_steps[0].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "YEAH (4)")));
        assert!(suicide_steps[1].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "YEAH (3)")));
        assert!(suicide_steps[2].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "YEAH (2)")));
        assert!(suicide_steps[3].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "YEAH (1)")));

        // Tab 5: Clickable Bed Teleport / Wake-Up ARK Dialog
        assert!(scenarios[4].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Teleport to Main Base?" || text == "Wake up at Main Base?")));
        assert!(bed_cd.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("Cooldown 2m 15s"))));

        // Tab 6: Right-Click Player Context Menu
        assert!(scenarios[5].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Inspect Loadout")));
        assert!(scenarios[5].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.starts_with("Teleport"))));

        let html = generate_preview_html();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("const ARK_ASSETS_DATA = {"));
        assert!(html.contains("const SCENES = ["));
        assert!(html.contains("const INSPECT_VIEWS = ["));
        assert!(html.contains("const SUICIDE_STEPS = ["));
        assert!(html.contains("Are you sure you want to fucking die?"));
        assert!(html.ends_with("</html>\n"));

        if let Ok(path) = std::env::var("ARK_WRITE_PREVIEW_HTML") {
            if !path.trim().is_empty() {
                if let Some(parent) = std::path::Path::new(&path).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(&path, &html).expect("write preview html");
            }
        }
    }
}
