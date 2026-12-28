//! Draws the map screen to PNGs without the game, to look at it at full size:
//! `OPENARK_MAP_PREVIEW_OUT=<dir> cargo test -p ark-render render_map_screens`, with
//! `OPENARK_UI_TEXTURES` (ARK's UI art, `openark mod ui` exports it) and `OPENARK_PREVIEW_MAP`
//! (a `<Map>_relief.png` from `gen-map-art-terrain`) and `OPENARK_PREVIEW_MAP_DETAIL` (its
//! `_relief_detail.png`, used for the zoomed screens). The dino counts here are test data.

use super::super::{MapDrawExtras, WorldHudSnapshot};
use super::*;
use crate::map::atlas::builtin_fallback_atlas;
use ::ark_ui::preview::{Fonts, Image, Textures, render};
use ark_contracts::map_heat::{CELL_CM, HeatCell, HeatData, SpeciesCount, encode};
use std::collections::BTreeMap;
use std::path::PathBuf;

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

#[test]
fn render_map_screens() {
    let Some(out) = std::env::var_os("OPENARK_MAP_PREVIEW_OUT").map(PathBuf::from) else { return };
    let env = |key: &str| std::env::var_os(key).map(PathBuf::from);
    let mut textures = Textures::load(env("OPENARK_UI_TEXTURES").as_deref());
    let fonts = Fonts::system();
    let snap = WorldHudSnapshot { map_name: "TheIsland".into(), steam_id: 1, tribe_id: 50001, ..Default::default() };
    let atlas = builtin_fallback_atlas("TheIsland");
    let extras = MapDrawExtras { force_map_tile_tex: Some(TextureRef::MapTile { native_res: 1 }), ..Default::default() };

    // name, selection, zoom, drawer open, settings open, counts arrived
    let screens = [
        ("map-all-dinos", Some("*"), 1.0, true, false, true),
        ("map-ankylosaurus", Some("Ankylosaurus"), 1.0, true, false, true),
        ("map-ankylosaurus-zoomed", Some("Ankylosaurus"), 4.0, false, false, true),
        ("map-settings", None, 1.0, false, true, true),
        ("map-no-counts", Some("*"), 1.0, true, false, false),
        ("minimap-heat", Some("*"), 1.0, false, false, true),
    ];
    for (name, selection, zoom, drawer, settings_open, counted) in screens {
        let mut cfg = MapSettings::default();
        cfg.minimap.enabled = true;
        cfg.minimap_layers.spawns = true;
        let mut ui = MapUiState::default();
        ui.full_open = !name.starts_with("minimap");
        ui.interactive = true;
        ui.spawns_open = drawer;
        ui.settings_open = settings_open;
        ui.zoom = zoom;
        ui.heat.selection = selection.map(str::to_string);
        let now = Instant::now();
        if counted {
            let data = herds(selection.unwrap_or("*"));
            // Zoomed in, look at the fullest square.
            if let Some(c) = data.cells.iter().max_by_key(|c| c.count).filter(|_| zoom > 1.0) {
                let [u, v] = snap.gps.world_to_uv((f32::from(c.ix) + 0.5) * CELL_CM, (f32::from(c.iy) + 0.5) * CELL_CM);
                (ui.pan_u, ui.pan_v) = (u, v);
                ui.cursor = [960.0, 540.0];
            }
            for message in encode(1, &data) {
                ui.heat.on_message(message.strip_prefix("mapheat ").unwrap(), now);
            }
        } else {
            ui.heat.poll(now - std::time::Duration::from_secs(20), true);
        }
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        let sharp = env("OPENARK_PREVIEW_MAP_DETAIL").filter(|_| zoom >= 2.0);
        if let Some(map) = sharp.or_else(|| env("OPENARK_PREVIEW_MAP")) {
            textures = textures.with_map(Image::read_png(&map).expect("map png"));
        }
        let path = out.join(format!("{name}.png"));
        render(&list, &textures, &fonts, None).write_png(&path).expect("write preview");
        println!("PREVIEW {}", path.display());
    }
}
