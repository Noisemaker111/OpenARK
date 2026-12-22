//! Draws every screen from captured real data to PNG.
//!
//! `cargo run --example render -- <fixtures dir> <out dir> [width height]`
//! where the fixtures dir holds `data.json` and `art/*.img` (not committed).

use std::path::Path;

use openark_ui::model::{clean_summary, Directory, ModItem, Page, Server, Toggle, UiModel};
use openark_ui::rune::tooling::HeadlessStepperConfig;
use openark_ui::{decode, maps, new_model, scenes, spec};
use serde_json::Value;

const NOW: u64 = 1_798_000_000;

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn server(v: &Value) -> Server {
    Server {
        key: text(&v["key"]),
        name: text(&v["name"]),
        map: text(&v["map"]),
        players: Some((v["players"].as_u64().unwrap_or(0) as u32, v["max"].as_u64().unwrap_or(0) as u32)),
        ping_ms: v["ping"].as_u64().map(|p| p as u32),
        online: Some(true),
        pve: v["pve"].as_bool(),
        day: v["day"].as_u64().map(|d| d as u32),
        password: v["password"].as_bool(),
        battleye: v["battleye"].as_bool(),
        openark: v["openark"].as_bool().unwrap_or(false),
        official: v["official"].as_bool().unwrap_or(false),
        mods: v["mods"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default(),
        featured: v["featured"].as_bool().unwrap_or(false),
        ..Server::default()
    }
}

/// A returning player: last on the first featured map two hours ago.
fn load(dir: &Path) -> UiModel {
    let data: Value = serde_json::from_slice(&std::fs::read(dir.join("data.json")).expect("data.json")).expect("json");
    let mut m = new_model();
    scenes::base_ready(&mut m);
    m.now = NOW;
    m.directory = Directory::Partial;
    m.servers = data["servers"].as_array().expect("servers").iter().map(server).collect();
    if let Some(first) = m.servers.iter_mut().find(|s| s.featured) {
        first.last_played = NOW - 7_200;
    }
    if let Some(other) = m.servers.iter_mut().find(|s| !s.featured && s.players.is_some_and(|p| p.0 > 2)) {
        other.last_played = NOW - 260_000;
    }
    let installed: Vec<u64> = m.servers.first().map(|s| s.mods.iter().copied().take(6).collect()).unwrap_or_default();
    m.mods = data["mods"]
        .as_array()
        .expect("mods")
        .iter()
        .map(|v| {
            let id = v["id"].as_u64().unwrap_or(0);
            let item = ModItem {
                id,
                name: text(&v["name"]),
                bytes: v["bytes"].as_u64().unwrap_or(0),
                subscribers: v["subscribers"].as_u64().unwrap_or(0),
                summary: clean_summary(&text(&v["summary"])),
                installed: installed.contains(&id),
                needs_update: false,
            };
            (id, item)
        })
        .collect();
    m.popular_mods = data["popular"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    m.settings = [
        ("Better FPS", "Fixes stutter and frame drops."),
        ("Graphics fixes", "Repairs broken lighting and shadows."),
        ("Faster loading", "Shorter waits when joining."),
        ("Server browser fixes", "The in-game list loads and sorts properly."),
        ("Dino collision", "Tames stop snagging on each other."),
        ("Arrow registration", "Hits count where you aimed."),
        ("Building fixes", "Snapping and placement behave."),
        ("Skip intro videos", "Straight to the menu."),
        ("Mod download progress", "Shows what is downloading while joining."),
    ]
    .into_iter()
    .map(|(label, hint)| Toggle { label: label.into(), hint: hint.into(), on: true })
    .collect();
    for entry in std::fs::read_dir(dir.join("art")).expect("art").flatten() {
        let path = entry.path();
        let Some(key) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        if let Some(image) = std::fs::read(&path).ok().and_then(decode) {
            m.art.0.insert(key.to_string(), image);
        }
    }
    assert!(m.art.map_wide(maps::MAPS[0].id).is_some(), "map art missing from fixtures");
    m
}

fn save(path: &Path, model: UiModel, size: (f32, f32)) {
    let config = HeadlessStepperConfig::default().size(size.0, size.1);
    let mut stepper = spec().with_state(model).headless_stepper(config).expect("headless renderer");
    stepper.step_frames(4).expect("frames");
    for warning in stepper.runtime().overflow_warnings() {
        println!("  {}", warning.message);
    }
    let frame = stepper.read_rgba_buffer().expect("pixels");
    let file = std::io::BufWriter::new(std::fs::File::create(path).expect("create png"));
    let mut encoder = png::Encoder::new(file, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().expect("header").write_image_data(&frame.bytes).expect("data");
    println!("{}", path.display());
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert!(args.len() >= 3, "usage: render <fixtures dir> <out dir> [width height]");
    let (dir, out) = (Path::new(&args[1]), Path::new(&args[2]));
    let num = |i: usize, d: f32| args.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
    let size = (num(3, 1280.0), num(4, 760.0));
    std::fs::create_dir_all(out).expect("out dir");
    for (page, name) in [
        (Page::Play, "1-home"),
        (Page::Servers, "2-servers"),
        (Page::Mods, "3-mods"),
        (Page::Host, "4-hosting"),
        (Page::Settings, "5-settings"),
    ] {
        let mut m = load(dir);
        m.page = page;
        save(&out.join(format!("{name}.png")), m, size);
    }
    let mut m = load(dir);
    m.feature_open = Some(1);
    save(&out.join("1-home-card.png"), m, size);
    for (scene, apply) in scenes::SCENES.iter().filter(|s| s.0.starts_with("first-run") || s.0 == "offline") {
        let mut m = load(dir);
        let art = std::mem::take(&mut m.art);
        apply(&mut m);
        m.art = art;
        if *scene == "offline" {
            m.art.0.retain(|key, _| key.starts_with("card-"));
        }
        save(&out.join(format!("6-{scene}.png")), m, size);
    }
}
