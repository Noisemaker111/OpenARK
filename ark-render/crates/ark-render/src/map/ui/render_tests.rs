//! Draws the map screens to PNGs without the game, to look at them at full size:
//! `OPENARK_MAP_PREVIEW_OUT=<dir> cargo test -p ark-render render_map_screens`, with
//! `OPENARK_UI_TEXTURES` (ARK's UI art as PNGs named by object), `OPENARK_PREVIEW_MAP` (the map
//! picture a player's client downloads) and `OPENARK_PREVIEW_ATLAS` (the `atlas.json` it reads:
//! every resource where the server really has it). With `ARK_DIR` the survivor's arms hold the map.
//! The dinos, tames, beds and people are test data.

use super::super::{MapDrawExtras, WorldHudSnapshot};
use super::*;
use crate::hud::esp::LivePlayerEntry;
use crate::hud::modals::MapBedPin;
use crate::map::atlas::{builtin_fallback_atlas, parse_atlas_json};
use ::ark_ui::preview::{Fonts, Image, Textures, render};
use ark_contracts::map_heat::{CELL_CM, HeatCell, HeatData, SpeciesCount, encode};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Herds at fixed spots, the same every run.
fn herds(selected: &str) -> HeatData {
    let species = [("Dodo", 260u32), ("Parasaur", 140), ("Ankylosaurus", 34), ("Rex", 9), ("Giganotosaurus", 1)];
    let mut cells: BTreeMap<(i16, i16), u32> = BTreeMap::new();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % 10_000) as f32 / 10_000.0
    };
    for (name, count) in species {
        let spots: Vec<[f32; 2]> = (0..6).map(|_| [(rand() - 0.5) * 420_000.0, (rand() - 0.5) * 420_000.0]).collect();
        for i in 0..count {
            // Denser toward the first spots, loose around each.
            let spot = spots[((rand() * rand()) * spots.len() as f32) as usize];
            let (dx, dy) = ((rand() - 0.5) * 50_000.0, (rand() - 0.5) * 50_000.0);
            let at = (((spot[1] + dy + i as f32) / CELL_CM).floor() as i16, ((spot[0] + dx) / CELL_CM).floor() as i16);
            if selected == "*" || selected == name {
                *cells.entry(at).or_default() += 1;
            }
        }
    }
    HeatData {
        selected: selected.into(),
        species: species.iter().map(|&(name, count)| SpeciesCount { name: name.into(), count, path: String::new() }).collect(),
        cells: cells.into_iter().map(|((iy, ix), count)| HeatCell { ix, iy, count }).collect(),
    }
}

/// One screen to draw.
#[derive(Clone, Copy, Default)]
struct Screen {
    name: &'static str,
    /// Species on the heatmap.
    heat: Option<&'static str>,
    resources: &'static [&'static str],
    zoom: f32,
    /// GPS latitude and longitude the zoomed map looks at.
    at: Option<[f32; 2]>,
    drawer: bool,
    settings: bool,
    drawing: bool,
    editing: bool,
    minimap: bool,
    round: bool,
    glance: bool,
    respawn: bool,
    /// A screen of 800 by 600.
    small: bool,
    counted: bool,
    /// How long ago the map was opened, when it is still coming up.
    raising: Option<f32>,
}

const MANY: &[&str] = &["rich_metal", "crystal", "obsidian", "oil", "silica_pearls", "organic_polymer", "beaver_dam", "artifact", "loot_crate", "explorer_note"];

#[test]
fn render_map_screens() {
    let Some(out) = std::env::var_os("OPENARK_MAP_PREVIEW_OUT").map(PathBuf::from) else { return };
    let env = |key: &str| std::env::var_os(key).map(PathBuf::from);
    let mut textures = Textures::load(env("OPENARK_UI_TEXTURES").as_deref());
    if let Some(map) = env("OPENARK_PREVIEW_MAP") {
        textures = textures.with_map(Image::read_png(&map).expect("map png"));
    }
    let fonts = Fonts::system();
    let atlas = env("OPENARK_PREVIEW_ATLAS")
        .map(|p| parse_atlas_json("TheIsland", &std::fs::read_to_string(p).expect("atlas"), true).expect("atlas json"))
        .unwrap_or_else(|| builtin_fallback_atlas("TheIsland"));
    let mut snap = WorldHudSnapshot { map_name: "TheIsland".into(), steam_id: 1, tribe_id: 50001, player_yaw_deg: -40.0, camera_yaw_deg: -40.0, ..Default::default() };
    let gps = snap.gps;
    let world = |lat: f32, lon: f32, z: f32| {
        let (x, y) = gps.lat_lon_to_world(lat, lon);
        [x, y, z]
    };
    snap.player_pos = world(58.0, 62.0, 0.0);
    (snap.lat, snap.lon) = (58.0, 62.0);
    let bed = |bed_id: i32, name: &str, at: [f32; 3], cooldown_s: f32| MapBedPin { bed_id, name: name.into(), world: at, cooldown_s, is_sleeping_bag: false, allowed: true };
    let beds = [bed(1, "River base", world(62.0, 55.0, 0.0), 0.0), bed(2, "Snow outpost", world(28.0, 30.0, 0.0), 140.0)];
    let players = [LivePlayerEntry {
        steam_id: 2,
        pid: 2,
        name: "Sam".into(),
        tribe: "Apex".into(),
        tribe_id: 50001,
        world: world(45.0, 71.0, 0.0),
        yaw_deg: 120.0,
        hp_pct: 90.0,
        alive: true,
        riding: false,
        has_shoulder_pet: false,
        is_tribe: true,
        is_ally: false,
        from_local_pawn: false,
    }];
    let pin = |id: &str, name: &str, icon: WaypointIcon, at: [f32; 3], is_death: bool| Waypoint {
        id: id.into(),
        owner_steam_id: 1,
        owner_name: "You".into(),
        tribe_id: 50001,
        scope: ShareScope::Private,
        name: name.into(),
        icon,
        color_hex: "FFB020".into(),
        world: at,
        show_3d: false,
        show_minimap: true,
        display: WaypointDisplay::CUSTOM_DEFAULT,
        is_death,
    };
    let waypoints = [
        pin("wp_1", "Metal run", WaypointIcon::Metal, world(33.0, 52.0, 0.0), false),
        pin("death_1", "Death bag", WaypointIcon::Skull, world(66.0, 39.0, 0.0), true),
    ];
    let tame = |id: u64, name: &str, species: &str, at: [f32; 3]| MapTame {
        id,
        species_path: Arc::from(""),
        species_name: Arc::from(species),
        level: 180,
        flags: (id % 2) as u8,
        world: at,
        name: name.into(),
    };
    let tames = [
        tame(1, "Perry", "Pteranodon", world(59.5, 64.5, 0.0)),
        tame(2, "Tank", "Ankylosaurus", world(61.5, 57.5, 0.0)),
        tame(3, "", "Rex", world(63.0, 53.0, 0.0)),
    ];
    let strokes = [DrawStroke {
        id: "drw_00001_1".into(),
        owner_steam_id: 1,
        owner_name: "You".into(),
        tribe_id: 50001,
        scope: ShareScope::Tribe,
        color_hex: "D95848".into(),
        width_px: 2.5,
        points: [[5800, 6200], [6000, 5700], [5900, 5200], [5500, 4600], [5250, 3900], [5200, 3400]].into(),
    }];
    let known: HashSet<i32> = (0..400).filter(|n| n % 3 == 0).collect();
    let extras = MapDrawExtras { known_notes: &known, beds: &beds, live_players: &players, force_map_tile_tex: Some(TextureRef::MapTile { native_res: 1 }), ..Default::default() };

    let base = Screen { zoom: 1.0, counted: true, ..Default::default() };
    let screens = [
        Screen { name: "map", ..base },
        Screen { name: "map-raise-1", raising: Some(0.09), resources: MANY, ..base },
        Screen { name: "map-raise-2", raising: Some(0.13), resources: MANY, ..base },
        Screen { name: "map-raise-3", raising: Some(0.18), resources: MANY, ..base },
        Screen { name: "map-resources", resources: MANY, drawer: true, ..base },
        Screen { name: "map-resources-zoomed", resources: MANY, zoom: 4.0, at: Some([29.0, 44.0]), ..base },
        Screen { name: "map-all-dinos", heat: Some("*"), drawer: true, ..base },
        Screen { name: "map-ankylosaurus-zoomed", heat: Some("Ankylosaurus"), zoom: 4.0, ..base },
        Screen { name: "map-settings", settings: true, ..base },
        Screen { name: "map-drawing", drawing: true, ..base },
        Screen { name: "map-waypoint", editing: true, ..base },
        Screen { name: "map-no-counts", heat: Some("*"), drawer: true, counted: false, ..base },
        Screen { name: "minimap", minimap: true, resources: MANY, ..base },
        Screen { name: "minimap-round", minimap: true, round: true, resources: MANY, ..base },
        Screen { name: "map-glance", glance: true, ..base },
        Screen { name: "map-respawn", respawn: true, ..base },
        Screen { name: "map-small", small: true, drawer: true, drawing: true, resources: MANY, ..base },
        Screen { name: "minimap-heat", minimap: true, heat: Some("*"), ..base },
    ];
    let arms = ark_mesh_preview::Content::find().and_then(|c| super::hands_preview::Arms::load(&c)).inspect_err(|e| println!("PREVIEW without hands: {e}")).ok();
    let only = std::env::var("OPENARK_PREVIEW_ONLY").ok();
    for s in screens {
        if only.as_deref().is_some_and(|names| !names.split(',').any(|n| n == s.name)) {
            continue;
        }
        let mut cfg = MapSettings::default();
        cfg.minimap.enabled = true;
        cfg.minimap_layers.spawns = true;
        let mut ui = MapUiState::default();
        ui.full_open = !s.minimap;
        ui.interactive = true;
        ui.glance_mode = s.glance;
        if s.respawn {
            ui.suicide_modal.open_fresh();
        }
        if s.round {
            cfg.minimap.shape = MinimapShape::Circle;
        }
        ui.spawns_open = s.drawer;
        ui.spawn_tab = if s.resources.is_empty() { SpawnTab::Dinos } else { SpawnTab::Resources };
        ui.settings_open = s.settings;
        ui.draw_mode = s.drawing;
        ui.selected_wp_id = s.editing.then(|| "wp_1".to_string());
        ui.active_resources = s.resources.iter().map(|r| r.to_string()).collect();
        ui.zoom = s.zoom;
        ui.heat.selection = s.heat.map(str::to_string);
        ui.cursor = [960.0, 540.0];
        if let Some([lat, lon]) = s.at {
            [ui.pan_u, ui.pan_v] = gps.lat_lon_to_uv(lat, lon);
        }
        let now = Instant::now();
        if s.counted {
            let data = herds(s.heat.unwrap_or("*"));
            // Zoomed in, look at the fullest square.
            if let Some(c) = data.cells.iter().max_by_key(|c| c.count).filter(|_| s.zoom > 1.0 && s.at.is_none()) {
                [ui.pan_u, ui.pan_v] = gps.world_to_uv((f32::from(c.ix) + 0.5) * CELL_CM, (f32::from(c.iy) + 0.5) * CELL_CM);
            }
            for message in encode(1, &data) {
                ui.heat.on_message(message.strip_prefix("mapheat ").unwrap(), now);
            }
        } else {
            ui.heat.poll(now - std::time::Duration::from_secs(20), true);
        }
        let mut list = if s.small { DrawList::new(800.0, 600.0) } else { DrawList::new(1920.0, 1080.0) };
        let size = [list.clip_x as usize, list.clip_y as usize];
        let view = arms.as_ref().filter(|_| ui.full_open).map(|a| a.hold(&ui, &cfg, size, s.raising.unwrap_or(2.0)));
        let extras = MapDrawExtras { held: view.as_ref().map(|v| &v.1), ..extras };
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &waypoints, &strokes, &tames, &extras, &|_| false);
        let path = out.join(format!("{}.png", s.name));
        render(&list, &textures, &fonts, view.as_ref().map(|v| &v.0)).write_png(&path).expect("write preview");
        println!("PREVIEW {}", path.display());
    }
}
