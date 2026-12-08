//! Pure-Rust offline HTML5 Canvas UI preview exporter that feeds the exact same Rust
//! `pings`, `hud::beacons`, `hud::esp`, `map::ui`, `hud::modals`, and `hud::inspect`
//! `DrawList` renderers with realistic mock ARK world state across all 6 core scenarios.

use crate::hud::beacons::{
    DEATH_WAYPOINT_ID, DeathWaypointState, WaypointDisplay, draw_world_waypoints,
};
use crate::hud::canvas::{Color, FontKind};
use crate::hud::draw_cmd::{DrawCmd, DrawList, TextureRef};
use crate::hud::esp::{
    ClientPlayerMode, LivePlayerEntry, ServerPlayerVisibility, draw_friendly_esp,
};
use crate::hud::inspect::{InspectDino, InspectItem, InspectViewMode, PlayerLoadout};
use crate::hud::modals::MapBedPin;
use crate::hud::widgets::WorldHudSnapshot;
use crate::map::atlas::builtin_fallback_atlas;
use crate::map::coords::GpsConfig;
use crate::map::protocol::{DrawStroke, ShareScope, Waypoint, WaypointIcon};
use crate::map::settings::{MapImageryMode, MapSettings};
use crate::map::ui::{MapDrawExtras, MapUiState};
use crate::pings::{ActivePing, Ping, draw_pings_to_list};
use std::fmt::Write as _;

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

fn build_mock_world() -> MockWorld {
    let gps = GpsConfig::default();
    // Player standing near Redwoods / River (Lat 54.2, Lon 48.7), facing East (+X, yaw = 0).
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
    cfg.minimap.size_px = 200.0;
    cfg.minimap.imagery = MapImageryMode::Terrain;
    cfg.fullmap.imagery = MapImageryMode::Terrain;
    cfg.fullmap.screen_fraction = 0.80;
    cfg.player_overlay_mode = ClientPlayerMode::MapAndEsp;
    cfg.minimap_layers.beds = true;

    let mut death = DeathWaypointState::default();
    // Death bag 165 m ahead-left in world view (visible with glowing sky light beam!)
    death.on_death(
        DEATH_WAYPOINT_ID.into(),
        [px + 16_500.0, py - 5_800.0, 120.0],
        980.0,
        777,
        1_800_000_000,
    );
    let death_wp = death.as_waypoint(snap.steam_id, snap.tribe_id).unwrap();

    // Behind-right tracked waypoint so the off-screen HUD guiding arrow is showcased cleanly!
    let tracked_wp = Waypoint {
        id: "wp_metal".into(),
        owner_steam_id: snap.steam_id,
        owner_name: "Jon".into(),
        tribe_id: 50001,
        scope: ShareScope::Tribe,
        name: "Metal Peak".into(),
        icon: WaypointIcon::Metal,
        color_hex: "E8A328".into(),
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
        color_hex: "5DA9E9".into(),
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
        color_hex: "E8A328".into(),
        width_px: 2.5,
        points: vec![[4870, 5420], [4520, 4810], [4310, 4290], [4690, 4150]],
    }];

    // Active downward-arrow ping 142 m ahead-right
    let pings = vec![ActivePing {
        ping: Ping {
            id: 7,
            pos: [px + 14_200.0, py + 4_100.0, 220.0],
            by: "Sam".into(),
            color_hex: "E8A328".into(),
            duration_s: 20.0,
        },
        age_s: 2.2,
    }];

    // Clickable beds (one ready, one on cooldown, one sleeping bag)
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

    // Three live friendly players at exact 12 m, 85 m, and 310 m ahead to showcase distance-scaled ESP!
    let players = vec![
        LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 42,
            name: "Sam".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [px + 1_176.0, py - 240.0, 240.0], // exact 12 m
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
            world: [px + 8_428.0, py + 1_100.0, 240.0], // exact 85 m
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
            world: [px + 30_890.0, py - 2_600.0, 260.0], // exact 310 m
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

    let loadout = PlayerLoadout {
        steam_id: 76561198000000002,
        pid: 42,
        name: "Sam".into(),
        tribe: "Apex".into(),
        level: 105,
        hp: 420.0,
        max_hp: 500.0,
        is_live_rig: true,
        equipped: vec![
            InspectItem { slot: 0, name: "Tek Helmet".into(), class_name: "PrimalItemArmor_TekHelmet_C".into(), quality: 5, rating: 9.2, durability: 820.0, max_durability: 1000.0, stat_val: 496.0, quantity: 1, is_active: false },
            InspectItem { slot: 1, name: "Flak Chestpiece".into(), class_name: "PrimalItemArmor_MetalShirt_C".into(), quality: 4, rating: 7.4, durability: 410.0, max_durability: 540.0, stat_val: 385.0, quantity: 1, is_active: false },
            InspectItem { slot: 2, name: "Flak Leggings".into(), class_name: "PrimalItemArmor_MetalPants_C".into(), quality: 3, rating: 5.8, durability: 260.0, max_durability: 420.0, stat_val: 312.0, quantity: 1, is_active: false },
            InspectItem { slot: 3, name: "Flak Boots".into(), class_name: "PrimalItemArmor_MetalBoots_C".into(), quality: 4, rating: 7.1, durability: 480.0, max_durability: 510.0, stat_val: 356.0, quantity: 1, is_active: false },
            InspectItem { slot: 4, name: "Flak Gauntlets".into(), class_name: "PrimalItemArmor_MetalGloves_C".into(), quality: 2, rating: 3.9, durability: 110.0, max_durability: 380.0, stat_val: 244.0, quantity: 1, is_active: false },
            InspectItem { slot: 8, name: "Riot Shield".into(), class_name: "PrimalItemArmor_TransparentRiotShield_C".into(), quality: 3, rating: 5.2, durability: 2800.0, max_durability: 3200.0, stat_val: 180.0, quantity: 1, is_active: false },
        ],
        hotbar: vec![
            Some(InspectItem { slot: 0, name: "Fab Sniper".into(), class_name: "".into(), quality: 5, rating: 9.4, durability: 180.0, max_durability: 220.0, stat_val: 298.0, quantity: 1, is_active: true }),
            Some(InspectItem { slot: 1, name: "Pump Shot".into(), class_name: "".into(), quality: 4, rating: 7.6, durability: 210.0, max_durability: 260.0, stat_val: 254.0, quantity: 1, is_active: false }),
            Some(InspectItem { slot: 2, name: "Tek Rifle".into(), class_name: "".into(), quality: 4, rating: 7.2, durability: 420.0, max_durability: 500.0, stat_val: 218.0, quantity: 1, is_active: false }),
            Some(InspectItem { slot: 3, name: "Med Brew".into(), class_name: "".into(), quality: 0, rating: 0.0, durability: 0.0, max_durability: 0.0, stat_val: 0.0, quantity: 45, is_active: false }),
            Some(InspectItem { slot: 4, name: "Bola".into(), class_name: "".into(), quality: 0, rating: 0.0, durability: 0.0, max_durability: 0.0, stat_val: 0.0, quantity: 12, is_active: false }),
            Some(InspectItem { slot: 5, name: "Cryo Rex".into(), class_name: "".into(), quality: 2, rating: 0.0, durability: 0.0, max_durability: 0.0, stat_val: 0.0, quantity: 1, is_active: false }),
            Some(InspectItem { slot: 6, name: "Spyglass".into(), class_name: "".into(), quality: 0, rating: 0.0, durability: 0.0, max_durability: 0.0, stat_val: 0.0, quantity: 1, is_active: false }),
            Some(InspectItem { slot: 7, name: "Grapple".into(), class_name: "".into(), quality: 0, rating: 0.0, durability: 0.0, max_durability: 0.0, stat_val: 0.0, quantity: 20, is_active: false }),
            Some(InspectItem { slot: 8, name: "Chute".into(), class_name: "".into(), quality: 0, rating: 0.0, durability: 0.0, max_durability: 0.0, stat_val: 0.0, quantity: 5, is_active: false }),
            Some(InspectItem { slot: 9, name: "Canteen".into(), class_name: "".into(), quality: 1, rating: 0.0, durability: 85.0, max_durability: 100.0, stat_val: 0.0, quantity: 1, is_active: false }),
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
        }),
        mount: Some(InspectDino {
            species: "Argentavis".into(),
            class_name: "Argent_Character_BP_C".into(),
            custom_name: "Skystrike".into(),
            level: 291,
            hp: 9800.0,
            max_hp: 11200.0,
            saddle_armor: Some(124.0),
            saddle_quality: 5,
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

/// Generates all 6 required UI preview scenarios (plus the 4-click suicide sequence frames & cooldown bed frame)
/// using the exact same Rust `DrawList` draw paths used in-game!
pub fn build_all_preview_scenarios() -> (Vec<PreviewScenario>, Vec<DrawList>, DrawList) {
    let w = build_mock_world();
    let atlas = builtin_fallback_atlas("TheIsland");
    let no_friend = |_: u64| false;
    let map_tex = Some(TextureRef::MapTile { native_res: 0 });

    // --- 1. Compact Minimap + Docked HUD Widgets + Ping + Distance-Scaled ESP (12m/85m/310m) + Sky Beam & Guiding Arrow ---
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
    let extras1 = MapDrawExtras {
        beds: &w.beds,
        live_players: &w.players,
        server_policy: ServerPlayerVisibility::All,
        is_admin: true,
        inspect_rt_res: 0,
        force_map_tile_tex: map_tex,
    };
    ui1.draw_to_list(&mut s1, &w.snap, &w.cfg, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    // --- 2. Transparent Full Map with Death Skull, Custom Waypoints, Freehand Drawing, Beds, Live Players, & Spawn Zones ---
    let mut s2 = DrawList::new(VIEW_W, VIEW_H);
    let mut ui2 = MapUiState::default();
    ui2.full_open = true;
    ui2.interactive = true;
    ui2.spawns_open = true;
    ui2.selected_dino = Some(1); // Rex
    ui2.active_resources.insert("metal".into());
    ui2.selected_wp_id = Some(DEATH_WAYPOINT_ID.into());
    ui2.cursor = [700.0, 360.0];
    let mut cfg2 = w.cfg.clone();
    cfg2.minimap.enabled = false;
    ui2.draw_to_list(&mut s2, &w.snap, &cfg2, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    // --- 3. 4-Click Skull Suicide Modal (`Yeah (4)` -> `(3)` -> `(2)` -> `(1)`) ---
    let mut suicide_frames = Vec::with_capacity(4);
    for clicks in [4u8, 3, 2, 1] {
        let mut lst = DrawList::new(VIEW_W, VIEW_H);
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.suicide_modal.open = true;
        ui.suicide_modal.clicks_left = clicks;
        ui.cursor = [740.0, 412.0];
        ui.draw_to_list(&mut lst, &w.snap, &cfg2, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);
        suicide_frames.push(lst);
    }
    let s3 = suicide_frames[0].clone();

    // --- 4. Bed Click `"Wake up at <Bed Name>?"` Modal (Ready & Cooldown variants) ---
    let mut s4 = DrawList::new(VIEW_W, VIEW_H);
    let mut ui4 = MapUiState::default();
    ui4.full_open = true;
    ui4.interactive = true;
    ui4.bed_modal.open_for(w.beds[0].clone()); // Main Base (Ready)
    ui4.cursor = [730.0, 412.0];
    ui4.draw_to_list(&mut s4, &w.snap, &cfg2, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    let mut s4_cd = DrawList::new(VIEW_W, VIEW_H);
    let mut ui4_cd = MapUiState::default();
    ui4_cd.full_open = true;
    ui4_cd.interactive = true;
    ui4_cd.bed_modal.open_for(w.beds[1].clone()); // Volcano Bag (Cooldown 2m 15s)
    ui4_cd.cursor = [730.0, 412.0];
    ui4_cd.draw_to_list(&mut s4_cd, &w.snap, &cfg2, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    // --- 5. Right-Click Player Context Menu ---
    let mut s5 = DrawList::new(VIEW_W, VIEW_H);
    let mut ui5 = MapUiState::default();
    ui5.full_open = true;
    ui5.interactive = true;
    ui5.player_menu.open_at(648.0, 360.0, w.players[0].clone());
    ui5.cursor = [700.0, 398.0];
    ui5.draw_to_list(&mut s5, &w.snap, &cfg2, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras1, &no_friend);

    // --- 6. Player Character & Loadout Inspect Panel (Armor, Hotbar 1-10, Pet, Mount, Live 3D Frame) ---
    let mut s6 = DrawList::new(VIEW_W, VIEW_H);
    let mut ui6 = MapUiState::default();
    ui6.full_open = true;
    ui6.interactive = true;
    ui6.inspect.open_for("76561198000000002".into(), "Sam".into());
    ui6.inspect.loadout = Some(w.loadout.clone());
    ui6.inspect.view_mode = InspectViewMode::Character;
    ui6.cursor = [640.0, 320.0];
    let extras6 = MapDrawExtras {
        inspect_rt_res: 0x20000, // signals live 3D RT slot to HTML5 canvas turntable renderer
        ..extras1
    };
    ui6.draw_to_list(&mut s6, &w.snap, &cfg2, &atlas, &w.pings, &w.waypoints, &w.strokes, &[], &extras6, &no_friend);

    let scenarios = vec![
        PreviewScenario {
            id: "hud-minimap",
            title: "1. HUD, Minimap, ESP & Sky Beam",
            subtitle: "Top-right minimap + WoW widgets + downward ping + friendly ESP at 12 m / 85 m / 310 m + additive sky light beam + behind-camera guiding arrow",
            scene_bg: "world",
            list: s1,
        },
        PreviewScenario {
            id: "full-map",
            title: "2. Full Map & Spawn Explorer",
            subtitle: "Transparent full map + Death Skull with Map/World/Beam/Arrow toggles + custom waypoints + tribe drawing + beds + live players + Rex/Metal spawns",
            scene_bg: "world",
            list: s2,
        },
        PreviewScenario {
            id: "suicide-modal",
            title: "3. Skull Suicide (4-Click Modal)",
            subtitle: "Toolbar skull button -> \"Are you sure you want to fucking die?\" -> click Yeah (4) -> (3) -> (2) -> (1) -> sends arkmods suicide",
            scene_bg: "world",
            list: s3,
        },
        PreviewScenario {
            id: "bed-modal",
            title: "4. Clickable Bed Wake-Up Modal",
            subtitle: "Clicking a bed on the full map opens \"Wake up at <Bed Name>?\" with live cooldown validation -> sends arkmods bedwake <id>",
            scene_bg: "world",
            list: s4,
        },
        PreviewScenario {
            id: "player-menu",
            title: "5. Right-Click Player Context Menu",
            subtitle: "Right-clicking any player on the full map offers Inspect Loadout, Set Waypoint, Track / Guiding Arrow, Follow on Map, and Admin Teleport",
            scene_bg: "world",
            list: s5,
        },
        PreviewScenario {
            id: "inspect-panel",
            title: "6. Loadout & Live 3D Inspect Panel",
            subtitle: "Equipped armor + durability, Hotbar 1-10 + active weapon, Otter shoulder pet, Argentavis mount + saddle, and live animated UPreviewImage 3D rig",
            scene_bg: "world",
            list: s6,
        },
    ];

    (scenarios, suicide_frames, s4_cd)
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
    let mut out = String::with_capacity(list.cmds.len() * 96 + 64);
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
            DrawCmd::Text { x, y, text, font, scale, color, align, center_y, shadow } => {
                let fsz = match font {
                    FontKind::Small => 13.0,
                    FontKind::Normal => 15.5,
                    FontKind::Big => 20.0,
                } * scale;
                let _ = write!(
                    out,
                    "{{\"t\":\"text\",\"x\":{},\"y\":{},\"s\":\"{}\",\"px\":{},\"c\":{},\"a\":\"{}\",\"cy\":{},\"sh\":{}}}",
                    f1(*x),
                    f1(*y),
                    ark_loader_abi::shared::json_escape(text),
                    f1(fsz),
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

/// Generates a single self-contained interactive HTML5 Canvas preview embedding all 6 Rust-rendered
/// `DrawCmd` views plus interactive 4-click Suicide stepper, Bed Cooldown toggle, ESP Distance Curve
/// scrubber, and drag-to-orbit 3D Inspect viewport.
pub fn generate_preview_html() -> String {
    let (scenarios, suicide_frames, bed_cd_frame) = build_all_preview_scenarios();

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

    let bed_cd_json = draw_list_to_json(&bed_cd_frame);

    let mut html = String::with_capacity(scenes_json.len() + suicide_json.len() + bed_cd_json.len() + 14_000);
    html.push_str(HTML_HEAD);
    html.push_str("const SCENES = ");
    html.push_str(&scenes_json);
    html.push_str(";\nconst SUICIDE_STEPS = ");
    html.push_str(&suicide_json);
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
<title>ARK v2 Map / HUD / Social / Inspect — Offline Rust DrawCmd Preview</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    background: #090d13;
    color: #e8eef5;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    padding: 14px 18px 24px;
  }
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    border-bottom: 1px solid #222e3e;
    padding-bottom: 10px;
    margin-bottom: 12px;
  }
  h1 { font-size: 15px; font-weight: 600; letter-spacing: 0.2px; }
  .meta { font-size: 12px; color: #94a3b8; }
  .tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-bottom: 12px;
  }
  .tab {
    background: #0f151e;
    color: #cbd5e1;
    border: 1px solid #2a3647;
    padding: 6px 10px;
    font-size: 12px;
    cursor: pointer;
  }
  .tab:hover { background: #1c2736; }
  .tab.active { background: #263448; border-color: #e8a328; color: #f8fafc; }
  .toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    background: #0d1219;
    border: 1px solid #243041;
    padding: 8px 12px;
    margin-bottom: 10px;
    font-size: 12px;
    color: #94a3b8;
  }
  .controls { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
  .btn {
    background: #141c28;
    color: #e8eef5;
    border: 1px solid #2a3647;
    padding: 4px 9px;
    font-size: 12px;
    cursor: pointer;
  }
  .btn:hover { background: #1e2938; }
  .btn.danger { background: #3b181c; border-color: #c94a4a; }
  .btn.danger:hover { background: #5a2026; }
  .stage-wrap {
    width: 100%;
    max-width: 1280px;
    border: 1px solid #2a3647;
    background: #0c121a;
    position: relative;
  }
  canvas.main { width: 100%; height: auto; display: block; }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(460px, 1fr));
    gap: 12px;
  }
  .grid-card {
    border: 1px solid #2a3647;
    background: #0d1219;
    cursor: pointer;
  }
  .grid-card:hover { border-color: #e8a328; }
  .grid-card-hdr {
    padding: 6px 10px;
    font-size: 12px;
    font-weight: 600;
    border-bottom: 1px solid #222e3e;
    background: #0f151e;
  }
  .grid-card canvas { width: 100%; height: auto; display: block; }
  .hidden { display: none; }
</style>
</head>
<body>
<header>
  <div>
    <h1>ARK v2 Map / HUD / Social / 3D Inspect — Offline Rust DrawCmd Sandbox</h1>
    <div class="meta">Rendered directly from compiled Rust DrawCmd command lists (same pipeline as UE4 FCanvas::DrawItem)</div>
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
// Procedural The Island terrain offscreen canvas so TextureRef::MapTile looks like ARK's real map.
const mapTex = (() => {
  const c = document.createElement("canvas");
  c.width = 512; c.height = 512;
  const g = c.getContext("2d");
  g.fillStyle = "#122130";
  g.fillRect(0, 0, 512, 512);
  // Stylized Island landmass polygon + Redwoods + Volcano + Snow biome tints
  g.beginPath();
  g.moveTo(82, 92); g.lineTo(220, 62); g.lineTo(395, 76); g.lineTo(448, 162);
  g.lineTo(436, 332); g.lineTo(392, 434); g.lineTo(240, 444); g.lineTo(96, 422);
  g.lineTo(64, 290); g.closePath();
  g.fillStyle = "#26362d"; g.fill();
  g.strokeStyle = "#4d675b"; g.lineWidth = 3; g.stroke();
  // Northwest snow biome
  g.beginPath(); g.ellipse(155, 138, 72, 52, -0.25, 0, Math.PI * 2);
  g.fillStyle = "#5c6c78"; g.fill();
  // Central Redwoods forest
  g.beginPath(); g.ellipse(248, 286, 68, 50, 0.1, 0, Math.PI * 2);
  g.fillStyle = "#3a452d"; g.fill();
  // Volcano peak
  g.beginPath(); g.arc(212, 198, 28, 0, Math.PI * 2);
  g.fillStyle = "#39363c"; g.fill();
  // Rivers
  g.strokeStyle = "#1a354b"; g.lineWidth = 5;
  g.beginPath(); g.moveTo(118, 240); g.quadraticCurveTo(250, 232, 398, 252); g.stroke();
  g.beginPath(); g.moveTo(260, 238); g.quadraticCurveTo(286, 340, 230, 428); g.stroke();
  // Subtle topographic contour lines
  g.strokeStyle = "rgba(255,255,255,0.06)"; g.lineWidth = 1;
  for (let i = 1; i < 10; i++) {
    g.beginPath(); g.moveTo(i * 51.2, 0); g.lineTo(i * 51.2, 512); g.stroke();
    g.beginPath(); g.moveTo(0, i * 51.2); g.lineTo(512, i * 51.2); g.stroke();
  }
  return c;
})();

function rgba(c) { return `rgba(${c[0]},${c[1]},${c[2]},${c[3]})`; }

function drawWorldBackdrop(ctx, w, h) {
  // Subtle dusk ARK sky + distant island hills so HUD translucency & additive beams read cleanly
  const sky = ctx.createLinearGradient(0, 0, 0, h * 0.62);
  sky.addColorStop(0, "#101b2a");
  sky.addColorStop(0.55, "#1f3246");
  sky.addColorStop(1, "#2f4352");
  ctx.fillStyle = sky;
  ctx.fillRect(0, 0, w, h);

  // Far mountain ridge
  ctx.fillStyle = "#1a2835";
  ctx.beginPath();
  ctx.moveTo(0, h * 0.60);
  ctx.lineTo(w * 0.14, h * 0.48); ctx.lineTo(w * 0.28, h * 0.54);
  ctx.lineTo(w * 0.44, h * 0.43); ctx.lineTo(w * 0.62, h * 0.52);
  ctx.lineTo(w * 0.80, h * 0.45); ctx.lineTo(w, h * 0.55);
  ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath();
  ctx.fill();

  // Midground Redwoods terrain
  ctx.fillStyle = "#162127";
  ctx.beginPath();
  ctx.moveTo(0, h * 0.63);
  ctx.quadraticCurveTo(w * 0.35, h * 0.57, w * 0.68, h * 0.62);
  ctx.quadraticCurveTo(w * 0.85, h * 0.64, w, h * 0.60);
  ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath();
  ctx.fill();
}

function draw3DTurntable(ctx, q, yawDeg) {
  ctx.save();
  ctx.beginPath(); ctx.rect(q.x, q.y, q.w, q.h); ctx.clip();
  const cx = q.x + q.w * 0.5;
  const baseY = q.y + q.h - 26;
  const rad = yawDeg * Math.PI / 180;
  const sw = Math.cos(rad);
  const side = Math.sin(rad);

  // Studio floor ellipse + subtle grid rings
  ctx.strokeStyle = "rgba(74, 96, 122, 0.45)";
  ctx.lineWidth = 1;
  ctx.beginPath(); ctx.ellipse(cx, baseY, 64, 16, 0, 0, Math.PI * 2); ctx.stroke();
  ctx.beginPath(); ctx.ellipse(cx, baseY, 34, 8.5, 0, 0, Math.PI * 2); ctx.stroke();

  // Mounted Argentavis behind survivor (subtle shaded silhouette)
  ctx.fillStyle = "rgba(84, 108, 128, 0.28)";
  ctx.beginPath();
  ctx.ellipse(cx - side * 24, baseY - 104, 72, 18, side * 0.12, 0, Math.PI * 2);
  ctx.fill();

  // Animated Tek-armored survivor torso, head, limbs rotating cleanly with yaw
  const torsoW = 22 + Math.abs(sw) * 14;
  ctx.fillStyle = "#2b3b4e";
  ctx.strokeStyle = "#52b4d4";
  ctx.lineWidth = 1.4;
  // Legs
  const legOff = 8 * Math.abs(sw) + 2;
  ctx.fillRect(cx - legOff - 6, baseY - 68, 12, 62);
  ctx.fillRect(cx + legOff - 6, baseY - 68, 12, 62);
  // Torso (Flak Mastercraft tint)
  ctx.fillStyle = "#33465d";
  ctx.fillRect(cx - torsoW * 0.5, baseY - 130, torsoW, 64);
  ctx.strokeStyle = "#d9a243";
  ctx.strokeRect(cx - torsoW * 0.5, baseY - 130, torsoW, 64);
  // Arms
  const armSpan = torsoW * 0.5 + 4;
  ctx.fillStyle = "#2c3d52";
  ctx.fillRect(cx - armSpan - 8, baseY - 126, 9, 52);
  ctx.fillRect(cx + armSpan - 1, baseY - 126, 9, 52);
  // Tek Helmet (Ascendant cyan visor line)
  ctx.fillStyle = "#3d526b";
  ctx.beginPath(); ctx.arc(cx, baseY - 148, 15, 0, Math.PI * 2); ctx.fill();
  ctx.strokeStyle = "#52b4d4"; ctx.stroke();
  ctx.fillStyle = "#52b4d4";
  ctx.fillRect(cx - 8 + side * 6, baseY - 151, 14, 4);

  // Otter shoulder pet perched on right shoulder
  const petX = cx + (torsoW * 0.5 + 3) * (sw >= 0 ? 1 : -1);
  ctx.fillStyle = "#7c9db8";
  ctx.beginPath(); ctx.ellipse(petX, baseY - 136, 9, 7, 0, 0, Math.PI * 2); ctx.fill();
  ctx.fillStyle = "#080c12";
  ctx.beginPath(); ctx.arc(petX + 3, baseY - 138, 1.5, 0, Math.PI * 2); ctx.fill();

  ctx.fillStyle = "#94a3b8";
  ctx.font = "11px sans-serif";
  ctx.textAlign = "center";
  ctx.fillText(`UPreviewImage RT  |  Yaw ${Math.round((yawDeg % 360 + 360) % 360)}°`, cx, q.y + q.h - 7);
  ctx.restore();
}

function replayDrawList(ctx, frame, opts = {}) {
  drawWorldBackdrop(ctx, frame.w, frame.h);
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
    } else if (cmd.t === "beam") {
      // 2-pass additive sky pillar matching `beam_to_fcanvas_tris`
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
        const sx = (cmd.uc - cmd.uhw) * mapTex.width;
        const sy = (cmd.vc - cmd.uhh) * mapTex.height;
        const sw = cmd.uhw * 2 * mapTex.width;
        const sh = cmd.uhh * 2 * mapTex.height;
        ctx.drawImage(mapTex, sx, sy, sw, sh, cmd.x, cmd.y, cmd.w, cmd.h);
        ctx.restore();
      } else if (cmd.tex === "inspect_rt") {
        draw3DTurntable(ctx, cmd, opts.orbitYaw ?? 28);
      }
    } else if (cmd.t === "text") {
      ctx.font = `600 ${Math.max(9, cmd.px).toFixed(1)}px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif`;
      ctx.textAlign = cmd.a === "center" ? "center" : cmd.a === "right" ? "right" : "left";
      ctx.textBaseline = cmd.cy ? "middle" : "top";
      if (cmd.sh) {
        ctx.fillStyle = `rgba(5,8,13,${(cmd.c[3] * 0.85).toFixed(2)})`;
        ctx.fillText(cmd.s, cmd.x + 1, cmd.y + 1);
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
let suicideStep = 0; // 0..3 => Yeah (4)..(1), 4 => triggered
let bedCooldown = false;
let orbitYaw = 28;
let draggingOrbit = false;
let lastOrbitX = 0;
let espDemoDist = 180;

const tabsEl = document.getElementById("tabs");
const subtitleEl = document.getElementById("subtitle");
const controlsEl = document.getElementById("controls");
const cmdCountEl = document.getElementById("cmdCount");
const singleView = document.getElementById("singleView");
const gridView = document.getElementById("gridView");
const stage = document.getElementById("stage");
const stageCtx = stage.getContext("2d");

function espStyleJs(d) {
  const sm = (a, b, x) => { const t = Math.max(0, Math.min(1, (x - a) / (b - a))); return t * t * (3 - 2 * t); };
  const near = sm(2, 18, d), far = sm(40, 250, d), ultra = sm(600, 1800, d);
  return {
    r: 2.2 + 2.3 * near + 3.0 * far - 2.0 * ultra,
    fs: 0.58 + 0.24 * near + 0.26 * far - 0.18 * ultra,
    a: 0.42 + 0.54 * near - 0.18 * ultra,
    name: d >= 3.5, dist: d >= 15
  };
}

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
  if (sc.id === "suicide-modal") {
    frame = SUICIDE_STEPS[Math.min(suicideStep, 3)];
    const btn = document.createElement("button");
    btn.className = "btn danger";
    btn.textContent = suicideStep < 4 ? `Click Yeah (${4 - suicideStep})` : "Triggered: arkmods suicide (Reset)";
    btn.onclick = () => { suicideStep = (suicideStep + 1) % 5; renderActiveScene(); };
    controlsEl.appendChild(btn);
  } else if (sc.id === "bed-modal") {
    frame = bedCooldown ? BED_COOLDOWN_FRAME : sc.frame;
    const btn = document.createElement("button");
    btn.className = "btn";
    btn.textContent = bedCooldown ? "Showing: Cooldown Bed (Switch to Ready)" : "Showing: Ready Bed (Switch to Cooldown)";
    btn.onclick = () => { bedCooldown = !bedCooldown; renderActiveScene(); };
    controlsEl.appendChild(btn);
  } else if (sc.id === "hud-minimap") {
    const lbl = document.createElement("span");
    const st = espStyleJs(espDemoDist);
    lbl.textContent = `ESP Curve Probe: ${espDemoDist} m -> dot ${st.r.toFixed(1)}px, scale ${st.fs.toFixed(2)}x, alpha ${st.a.toFixed(2)}, name=${st.name}`;
    const rng = document.createElement("input");
    rng.type = "range"; rng.min = "2"; rng.max = "500"; rng.value = String(espDemoDist);
    rng.oninput = (e) => { espDemoDist = Number(e.target.value); renderActiveScene(); };
    controlsEl.appendChild(lbl);
    controlsEl.appendChild(rng);
  } else if (sc.id === "inspect-panel") {
    const lbl = document.createElement("span");
    lbl.textContent = "Drag inside 3D viewport to orbit";
    controlsEl.appendChild(lbl);
  }

  cmdCountEl.textContent = `${frame.cmds.length} DrawCmds`;
  replayDrawList(stageCtx, frame, { orbitYaw });

  if (sc.id === "suicide-modal" && suicideStep === 4) {
    stageCtx.fillStyle = "rgba(13,18,25,0.92)";
    stageCtx.fillRect(430, 316, 420, 88);
    stageCtx.strokeStyle = "#c94a4a";
    stageCtx.strokeRect(430, 316, 420, 88);
    stageCtx.fillStyle = "#e8eef5";
    stageCtx.font = "600 15px sans-serif";
    stageCtx.textAlign = "center";
    stageCtx.fillText("Sent to livemods: arkmods suicide", 640, 355);
    stageCtx.fillStyle = "#94a3b8";
    stageCtx.font = "12px sans-serif";
    stageCtx.fillText("Modal & map closed cleanly after 4th click", 640, 378);
  }
}

function renderGrid() {
  subtitleEl.textContent = "All 6 views rendered side-by-side from live Rust DrawCmd frames (click any card to inspect full-size)";
  controlsEl.innerHTML = "";
  cmdCountEl.textContent = `${SCENES.reduce((a, s) => a + s.frame.cmds.length, 0)} total DrawCmds`;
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
    replayDrawList(cv.getContext("2d"), sc.frame, { orbitYaw: 28 });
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
    fn generates_interactive_html5_preview_for_all_six_views() {
        let (scenarios, suicide_steps, bed_cd) = build_all_preview_scenarios();
        assert_eq!(scenarios.len(), 6);
        assert_eq!(suicide_steps.len(), 4);
        assert!(!bed_cd.cmds.is_empty());

        for sc in &scenarios {
            assert!(sc.list.cmds.len() > 25, "scenario {} too sparse: {}", sc.id, sc.list.cmds.len());
        }

        // Verify View 1 includes additive sky beam + ESP at 12 m / 85 m / 310 m + ping + minimap
        assert!(scenarios[0].list.cmds.iter().any(|c| matches!(c, DrawCmd::Beam { .. })));
        assert!(scenarios[0].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("310 m"))));

        // Verify View 3 contains exact Jon suicide headline and 4 -> 3 -> 2 -> 1 labels
        assert!(suicide_steps[0].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Are you sure you want to fucking die?")));
        assert!(suicide_steps[0].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Yeah (4)")));
        assert!(suicide_steps[1].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Yeah (3)")));
        assert!(suicide_steps[2].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Yeah (2)")));
        assert!(suicide_steps[3].cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Yeah (1)")));

        // Verify View 4 contains bed wakeup modal
        assert!(scenarios[3].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Wake up at Main Base?")));
        assert!(bed_cd.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("Cooldown 2m 15s"))));

        // Verify View 5 contains right-click player context menu
        assert!(scenarios[4].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Inspect Loadout")));
        assert!(scenarios[4].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Teleport (Admin)")));

        // Verify View 6 contains armor, hotbar, pet, mount, and live 3D InspectRenderTarget quad
        assert!(scenarios[5].list.cmds.iter().any(|c| matches!(c, DrawCmd::TexturedQuad { tex: TextureRef::InspectRenderTarget { .. }, .. })));
        assert!(scenarios[5].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Tek Helmet")));
        assert!(scenarios[5].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Pebble")));
        assert!(scenarios[5].list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Skystrike")));

        let html = generate_preview_html();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("const SCENES = ["));
        assert!(html.contains("const SUICIDE_STEPS = ["));
        assert!(html.contains("Are you sure you want to fucking die?"));
        assert!(html.ends_with("</html>\n"));

        // Optional output hook used by VPS Wine verification to write the real generated HTML artifact.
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
