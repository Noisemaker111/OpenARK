//! The UI scenes `openark mod ui [name]` renders to PNG. Each scene builds its `DrawList` with the
//! same draw functions and view types the game uses, from plain sample data. A new mod UI adds
//! one `Scene` here, next to its pure `draw` function in this crate, and gets a screenshot on
//! every edit without launching ARK.

use crate::color::{Color, palette};
use crate::draw_cmd::DrawList;
use crate::tex::{ArkUiTex, tex_ref};
use crate::wheel::draw::{SliceView, Sides, WheelLayout, WheelView, draw_wheel};
use crate::wheel::hold::Ring;
use crate::wheel::icons::{command_icon, order_icon};
use crate::wheel::order::Order;
use crate::wheel::tame;
use crate::widgets::{ArkBtnState, draw_ark_button, draw_ark_divider, draw_ark_header_centered, draw_ark_panel, draw_ark_stat_row, draw_ark_tooltip_frame};

pub struct Scene {
    pub name: &'static str,
    /// What it shows, for the command's listing.
    pub about: &'static str,
    pub w: f32,
    pub h: f32,
    pub build: fn(&mut DrawList),
}

pub const SCENES: &[Scene] = &[
    Scene { name: "wheel-commands", about: "middle-mouse COMMANDS wheel (dino orders right, player left), Follow Me hovered", w: 1920.0, h: 1080.0, build: wheel_commands },
    Scene { name: "wheel-tame", about: "a tame's stock commands wheel (E on a Rex), Ride hovered", w: 1920.0, h: 1080.0, build: wheel_tame },
    Scene { name: "widgets", about: "ARK-native building blocks for mod menus: panel, header, buttons, stat rows, tooltip", w: 1280.0, h: 720.0, build: widgets },
    Scene { name: "tame-card", about: "card beside a pinged wild dino: fresh, half knocked out and hurt, Ascendant crossbow on the hotbar (2x size)", w: 1100.0, h: 420.0, build: tame_card },
    Scene { name: "reload-card", about: "the what-changed card after a reload, top-right on a 1920x1080 HUD: Dec 21's six lines (the maps still on their way), +16 more", w: 1920.0, h: 1080.0, build: reload_card },
    Scene { name: "coords-card", about: "Coords Card preview", w: 1280.0, h: 720.0, build: coords_card },
    Scene { name: "day-badge", about: "Day Badge preview", w: 1280.0, h: 720.0, build: day_badge },
    Scene { name: "settings-fall-hud", about: "In-world cliff ledge fall-damage HUD + MaxFallSpeedMultiplier preview panel (1.4x vs 0.5x)", w: 1920.0, h: 1080.0, build: settings_fall_hud },
    Scene { name: "settings-regrow-world", about: "In-world base no-regrow ground boundary (50 m -> 12.5 m) + resource regrowth proposal panel", w: 1920.0, h: 1080.0, build: settings_regrow_world },
    Scene { name: "spellbook-dir-a", about: "Spell Book Direction A (Runic Grimoire — our pick): 5 dinos + open grimoire", w: 1600.0, h: 1120.0, build: spellbook_dir_a },
    Scene { name: "spellbook-dir-b", about: "Spell Book Direction B (Astral Star-Map): 5 dinos + celestial codex", w: 1600.0, h: 1120.0, build: spellbook_dir_b },
    Scene { name: "spellbook-dir-c", about: "Spell Book Direction C (Primal Tek-Relic): 5 dinos + ARK glass command slate", w: 1600.0, h: 1120.0, build: spellbook_dir_c },
    Scene { name: "spellbook-all-dinos", about: "All 160+ ARK dinos & variants with their Spell Book glyphs on one contact sheet", w: 1960.0, h: 1760.0, build: spellbook_all_dinos },
    Scene { name: "spellbook-ui-1", about: "Spell Book page design 1: the living creature on its glyph", w: 1600.0, h: 1000.0, build: |l| crate::spell_book::page_designs::draw_design(l, 1) },
    Scene { name: "spellbook-ui-2", about: "Spell Book page design 2: naturalist's ink and watercolour plate", w: 1600.0, h: 1000.0, build: |l| crate::spell_book::page_designs::draw_design(l, 2) },
    Scene { name: "spellbook-ui-3", about: "Spell Book page design 3: the carved glyph that wakes on touch", w: 1600.0, h: 1000.0, build: |l| crate::spell_book::page_designs::draw_design(l, 3) },
    Scene { name: "spellbook-ui-4", about: "Spell Book page design 4: pop-up folio, two dinos side by side", w: 1600.0, h: 1000.0, build: |l| crate::spell_book::page_designs::draw_design(l, 4) },
];

/// Dec 21's reload as `tools/reload.ts` picks it (`reload --plan --since ddde4138`), read into the card the way
/// `hud/reload_card.rs` (payload) reads `reload-notice.json`: the game live, the maps still reloading.
fn reload_card(list: &mut DrawList) {
    use crate::reload_card::{Card, Line, LineState, draw, place, size};
    let line = |what: &str, state| Line { what: what.into(), state };
    let card = Card {
        lines: vec![
            line("Up arrow opens a phone listing their tames; pick one and it lands beside them", LineState::Live),
            line("One middle click drops the quick waypoint; only a 350 ms hold opens the wheel", LineState::Live),
            line("The card beside a pinged wild dino shows the bow, crossbow and longneck icons with shots left from its current torpor, icons for the bola / net / b...", LineState::Live),
            line("A \"Shrink Gate\" engram at level 75 (35 points); placed on a dinosaur gateway, anyone who walks through it, survivor or tame, comes out 10x smaller,...", LineState::Waiting),
            line("Calling a tame (phone or map) needs a powered Generator or Tek Transmitter at their base, a Generator only reaches tames within 100 m of it, and on...", LineState::Waiting),
            line("\"craft X\" or \"craft all\" with the resources in an open box or in their own inventory at a station makes every craft they asked for, not just two", LineState::Waiting),
        ],
        more: 16,
    };
    let (w, _) = size(list, &card, 1.0);
    let (x, y) = place(list, w, 1.0);
    draw(list, &card, x, y, 1.0, 1.0);
}

/// As `pings::draw_creature_taming_card` (payload) builds it: a Tapejara with 3850 torpor to fill,
/// mass 175 / drag weight 160 (net, both bear traps; too heavy for a bola).
fn tame_card(list: &mut DrawList) {
    use crate::tame_card::{Capture, Card, HotbarWeapon, Row, TranqWeapon, draw, size, tranq_shots};
    let asc_xbow = HotbarWeapon { weapon: TranqWeapon::Crossbow, damage_mult: 2.985, quality: 5 };
    let states: [(f32, f32, &[HotbarWeapon]); 3] = [(0.0, 1.0, &[]), (2100.0, 0.45, &[]), (2100.0, 0.45, &[asc_xbow])];
    for (i, (torpor, health, hotbar)) in states.into_iter().enumerate() {
        let card = Card {
            title: "Tapejara  Lv 125".into(),
            sex: Some(("F", Color::hex(0xFF8FC7, 0.98))),
            chip: "PASSIVE",
            accent: Color::hex(0xF2B84B, 1.0),
            dist: "23 m".into(),
            row: Some(Row::Tranq { shots: tranq_shots(torpor, 3850.0, hotbar), captures: vec![Capture::Net, Capture::BearTrap, Capture::LargeBearTrap] }),
            health: Some(health),
            torpor: Some(torpor / 3850.0),
        };
        let (w, h) = size(list, &card, 2.0);
        draw(list, &card, 40.0, 30.0 + i as f32 * 130.0, w, h, 1.0, 2.0);
    }
}

fn wheel_slice(label: &str, icon: ArkUiTex) -> SliceView {
    SliceView { label: label.into(), sub: String::new(), icon: tex_ref(icon), marked: false, disabled: false }
}

/// As `wheel::build_view` (payload) builds `Kind::Orders`.
fn wheel_commands(list: &mut DrawList) {
    let l = WheelLayout::for_screen(list.clip_x, list.clip_y);
    let (angle, _) = Order::RING.slice(0);
    let view = WheelView {
        title: "COMMANDS".into(),
        ring: Order::RING,
        sides: Some(Sides { right: "DINOS", left: "YOU" }),
        centre_icon: crate::draw_cmd::TextureRef::White,
        slices: Order::WHEEL.iter().map(|o| wheel_slice(o.label(), order_icon(*o))).collect(),
        hovered: Some(0),
        cursor: [angle.sin() * l.r_outer * 0.6, -angle.cos() * l.r_outer * 0.6],
        alpha: 1.0,
    };
    draw_wheel(list, &view, &l);
}

/// As `wheel::build_view` (payload) builds `Kind::Tame` from `AActor::GetMultiUseEntries`.
fn wheel_tame(list: &mut DrawList) {
    let labels = ["Ride", "Access Inventory", "Follow Me", "Set Aggressive", "Passive", "Enable Wandering", "Attack My Target", "Rename", "Pet", "Behaviours"];
    let cmds: Vec<tame::Command> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| tame::Command {
            use_index: i as i32,
            label: (*label).into(),
            priority: 100 - i as i32,
            category: 0,
            hidden: false,
            disabled: false,
            client_only: false,
            hold_to_confirm: false,
            component: 0,
        })
        .collect();
    let shown = tame::visible(&cmds, 0);
    let l = WheelLayout::for_screen(list.clip_x, list.clip_y);
    let ring = Ring::Full(shown.len());
    let (angle, _) = ring.slice(0);
    let view = WheelView {
        title: tame::title("", "Rex"),
        ring,
        sides: None,
        centre_icon: crate::draw_cmd::TextureRef::White,
        slices: shown.iter().map(|c| wheel_slice(c.label.trim(), command_icon(&c.label))).collect(),
        hovered: Some(0),
        cursor: [angle.sin() * l.r_outer * 0.6, -angle.cos() * l.r_outer * 0.6],
        alpha: 1.0,
    };
    draw_wheel(list, &view, &l);
}

fn widgets(list: &mut DrawList) {
    let (x, y, w, h) = (390.0, 110.0, 500.0, 500.0);
    draw_ark_panel(list, x, y, w, h, 0.95, true);
    draw_ark_header_centered(list, x + w * 0.5, y + 34.0, "MOD MENU", 1.0);
    draw_ark_divider(list, x + 24.0, y + 62.0, w - 48.0);
    let stats = [(ArkUiTex::StatHealth, "Health", "1,840 / 1,840", 1.0), (ArkUiTex::StatStamina, "Stamina", "412 / 600", 0.69), (ArkUiTex::StatWeight, "Weight", "88 / 320", 0.27)];
    for (i, (icon, label, value, frac)) in stats.iter().enumerate() {
        draw_ark_stat_row(list, x + 24.0, y + 84.0 + i as f32 * 40.0, w - 48.0, 32.0, *icon, label, value, *frac, None);
    }
    let by = y + 230.0;
    draw_ark_button(list, x + 24.0, by, 140.0, 40.0, "NORMAL", ArkBtnState::Normal, false, 0.9);
    draw_ark_button(list, x + 180.0, by, 140.0, 40.0, "HOVER", ArkBtnState::Hover, false, 0.9);
    draw_ark_button(list, x + 336.0, by, 140.0, 40.0, "DANGER", ArkBtnState::Normal, true, 0.9);
    draw_ark_button(list, x + 24.0, by + 54.0, 452.0, 40.0, "DISABLED", ArkBtnState::Disabled, false, 0.9);
    let (tx, ty) = (x + 24.0, by + 120.0);
    draw_ark_tooltip_frame(list, tx, ty, 452.0, 110.0);
    list.draw_styled_text(tx + 14.0, ty + 22.0, "Tooltip / popup frame", crate::draw_cmd::TextStyle::UiSemiBold, crate::geom::FontKind::Small, 0.9, palette::ARK_HEADER_TEXT, crate::draw_cmd::TextAlign::Left, true);
    list.draw_styled_text(tx + 14.0, ty + 52.0, "Body text uses the HUD style with a drop shadow.", crate::draw_cmd::TextStyle::HudShadowed, crate::geom::FontKind::Small, 0.9, palette::ARK_UI_TEXT, crate::draw_cmd::TextAlign::Left, true);
    list.draw_styled_text(tx + 14.0, ty + 80.0, "Muted hint text", crate::draw_cmd::TextStyle::HudShadowed, crate::geom::FontKind::Small, 0.8, palette::ARK_MUTED_TEXT, crate::draw_cmd::TextAlign::Left, true);
    list.draw_ui_icon(x + w - 60.0, ty + 30.0, 36.0, 36.0, Color::rgba(1.0, 1.0, 1.0, 1.0), ArkUiTex::IconBedSelected);
}

/// Sample data for `coords-card`: mild daytime Redwood Forests and freezing night snow peak.
fn coords_card(list: &mut DrawList) {
    use crate::coords_card::{Model, draw, place, size};
    let cards = [
        Model {
            lat: 42.5,
            lon: 68.2,
            heading_deg: Some(47.0),
            biome: "Redwood Forests".into(),
            temp_c: Some(21.0),
            day_label: "Day 14  13:40".into(),
        },
        Model {
            lat: 18.9,
            lon: 29.4,
            heading_deg: Some(312.0),
            biome: "Whitesky Peak".into(),
            temp_c: Some(-11.0),
            day_label: "Day 14  02:15".into(),
        },
    ];
    for (i, m) in cards.iter().enumerate() {
        let (w, h) = size(list, m, 1.5);
        let (x, y) = place(list, w, 1.5);
        draw(list, m, x, y + i as f32 * (h + 18.0), 1.0, 1.5);
    }
}

/// Sample data for `day-badge`: clear day, raining afternoon, and cold night.
fn day_badge(list: &mut DrawList) {
    use crate::day_badge::{Model, draw, place, size};
    let samples = [
        Model { day_number: 14, time_hours: 9.25, day_start: 5.5, day_end: 21.0, is_raining: false },
        Model { day_number: 14, time_hours: 16.5, day_start: 5.5, day_end: 21.0, is_raining: true },
        Model { day_number: 15, time_hours: 2.25, day_start: 5.5, day_end: 21.0, is_raining: false },
    ];
    for (i, m) in samples.iter().enumerate() {
        let (w, h) = size(list, m, 1.5);
        let (x, y) = place(list, w, 1.5);
        draw(list, m, x, y + i as f32 * (h + 14.0), 1.0, 1.5);
    }
}

fn settings_fall_hud(list: &mut DrawList) {
    use crate::settings_viz::{FallOverlayModel, draw_fall_overlay};
    let m = FallOverlayModel {
        ledge_drop_m: 18.5,
        ledge_screen: [520.0, 640.0],
        player_hp: 100.0,
        now_fall_mult: 1.4,
        after_fall_mult: 0.5,
        resistance_mult: 1.0,
        is_admin: true,
        ask_text: "what happens if I lower fall speed to 0.5?".into(),
    };
    draw_fall_overlay(list, &m);
}

fn settings_regrow_world(list: &mut DrawList) {
    use crate::settings_viz::{RegrowOverlayModel, draw_day_dial_card, draw_regrow_overlay};
    let m = RegrowOverlayModel {
        now_struct_mult: 1.0,
        after_struct_mult: 0.25,
        now_player_mult: 1.0,
        after_player_mult: 0.30,
        now_respawn_mult: 1.0,
        after_respawn_mult: 0.25,
        is_admin: true,
        ask_text: "more rocks and trees, growing faster & closer to my base".into(),
        now_world_poly: vec![[120.0, 620.0], [560.0, 420.0], [1160.0, 560.0], [720.0, 880.0]],
        after_world_poly: vec![[360.0, 610.0], [600.0, 510.0], [880.0, 585.0], [640.0, 720.0]],
        regrow_pins: vec![
            ([250.0, 685.0], "Tree regrows (17-29m)".into()),
            ([840.0, 480.0], "Boulder regrows (19-38m)".into()),
            ([965.0, 640.0], "Tree regrows (17-29m)".into()),
            ([475.0, 775.0], "Metal regrows (38-75m)".into()),
        ],
    };
    draw_regrow_overlay(list, &m);
    draw_day_dial_card(list, 36.0, 36.0, 0.7, 2.0, 0.5, 3.0);
}

fn spellbook_dir_a(list: &mut DrawList) {
    crate::spell_book::book_draw::draw_direction_showcase(list, crate::spell_book::GlyphDirection::RunicGrimoire, 0.58, 1.4);
}

fn spellbook_dir_b(list: &mut DrawList) {
    crate::spell_book::book_draw::draw_direction_showcase(list, crate::spell_book::GlyphDirection::AstralStarMap, 0.58, 1.4);
}

fn spellbook_dir_c(list: &mut DrawList) {
    crate::spell_book::book_draw::draw_direction_showcase(list, crate::spell_book::GlyphDirection::PrimalTekRelic, 0.58, 1.4);
}

fn spellbook_all_dinos(list: &mut DrawList) {
    crate::spell_book::catalog::draw_all_dinos_sheet(list, crate::spell_book::GlyphDirection::RunicGrimoire);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lower::{Lowered, lower};
    use crate::preview::{Fonts, Image, Textures, render};
    use std::path::PathBuf;
    use std::time::Instant;

    fn env_path(key: &str) -> Option<PathBuf> {
        std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
    }

    /// `openark mod ui` runs this with OPENARK_PREVIEW_OUT (where the PNGs go), OPENARK_UI_TEXTURES
    /// (ARK's decoded textures), OPENARK_PREVIEW_SCENE (name filter) and OPENARK_PREVIEW_BACKDROP.
    /// Without them it still renders every scene, so a scene that panics or draws nothing fails the gate.
    #[test]
    fn render_scenes() {
        let filter = std::env::var("OPENARK_PREVIEW_SCENE").unwrap_or_default();
        let out = env_path("OPENARK_PREVIEW_OUT");
        let textures = Textures::load(env_path("OPENARK_UI_TEXTURES").as_deref());
        let fonts = Fonts::system();
        let backdrop = env_path("OPENARK_PREVIEW_BACKDROP").map(|p| Image::read_png(&p).expect("backdrop png"));
        let mut rendered = 0;
        for scene in SCENES.iter().filter(|s| s.name.contains(filter.as_str())) {
            let t0 = Instant::now();
            let mut list = DrawList::new(scene.w, scene.h);
            (scene.build)(&mut list);
            let tris: usize = lower(&list, |_| true).iter().map(|l| if let Lowered::Tris { tris, .. } = l { tris.len() } else { 0 }).sum();
            assert!(tris > 0, "scene {} draws nothing", scene.name);
            let img = render(&list, &textures, &fonts, backdrop.as_ref());
            assert_eq!((img.w, img.h), (scene.w as u32, scene.h as u32));
            if let Some(dir) = &out {
                let path = dir.join(format!("{}.png", scene.name));
                img.write_png(&path).expect("write preview png");
                println!(
                    "PREVIEW {} {} ms={} textures={}/{} text={}",
                    scene.name,
                    std::path::absolute(&path).unwrap_or(path).display(),
                    t0.elapsed().as_millis(),
                    textures.count(),
                    ArkUiTex::ALL.len(),
                    if fonts.available() { "system-ttf" } else { "none" },
                );
            }
            rendered += 1;
        }
        assert!(rendered > 0, "no scene matches OPENARK_PREVIEW_SCENE={filter:?}; scenes: {}", SCENES.iter().map(|s| s.name).collect::<Vec<_>>().join(", "));
    }

    #[test]
    fn scene_names_are_unique_and_file_safe() {
        let mut seen = std::collections::HashSet::new();
        for s in SCENES {
            assert!(seen.insert(s.name), "duplicate scene {}", s.name);
            assert!(s.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "{}", s.name);
        }
    }

    /// Enforces Jon's rule (Dec 21): each Spell Book visual direction must have its own separate
    /// full-size scene (same dimensions, same dinos, same angle), never a stacked combined sheet.
    #[test]
    fn spellbook_directions_are_separate_full_size_scenes_never_combined() {
        assert!(!SCENES.iter().any(|s| s.name.contains("compare") || s.name.contains("combined")), "never stack multiple directions onto one combined sheet");
        let dirs: Vec<&Scene> = SCENES.iter().filter(|s| s.name.starts_with("spellbook-dir-")).collect();
        assert_eq!(dirs.len(), 3, "must have 3 separate full-size direction scenes");
        for d in &dirs {
            assert_eq!((d.w, d.h), (dirs[0].w, dirs[0].h), "all 3 directions must match canvas size");
        }
    }

    /// When `OPENARK_SPELLBOOK_DINO` is set, renders a live offline preview PNG of ANY dino
    /// (vanilla, variant, or modded!) with optional `OPENARK_SPELLBOOK_SETTINGS` (`spell-book.json`)
    /// tweaks so Jon can tweak & preview glyphs in seconds without starting ARK!
    #[test]
    fn render_single_dino_preview() {
        let Ok(dino_query) = std::env::var("OPENARK_SPELLBOOK_DINO") else { return };
        if dino_query.trim().is_empty() {
            return;
        }
        let out_path = env_path("OPENARK_SPELLBOOK_OUT").unwrap_or_else(|| PathBuf::from("target/ui-preview/spellbook-single.png"));
        let mut dir = crate::spell_book::GlyphDirection::RunicGrimoire;
        let mut spec = crate::spell_book::glyph_spec_for(&dino_query, None);
        if let Some(cfg_path) = env_path("OPENARK_SPELLBOOK_SETTINGS") {
            if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(d) = v.pointer("/glyph/direction").and_then(|x| x.as_str()) {
                        dir = match d {
                            "astral_star_map" => crate::spell_book::GlyphDirection::AstralStarMap,
                            "primal_tek_relic" => crate::spell_book::GlyphDirection::PrimalTekRelic,
                            _ => crate::spell_book::GlyphDirection::RunicGrimoire,
                        };
                    }
                    if let Some(ov) = v.pointer("/species_overrides").and_then(|x| x.as_object()) {
                        let low = dino_query.to_ascii_lowercase();
                        for (k, val) in ov {
                            if low.contains(&k.to_ascii_lowercase()) || k.eq_ignore_ascii_case(&spec.species_key) {
                                if let Ok(tw) = serde_json::from_value::<crate::spell_book::GlyphTweaks>(val.clone()) {
                                    spec = crate::spell_book::catalog::apply_tweaks(spec, &tw);
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut list = DrawList::new(820.0, 440.0);
        list.fill_rect(0.0, 0.0, 820.0, 440.0, Color::hex(0x130E0B, 1.0));
        list.draw_styled_text(24.0, 26.0, &format!("{} ({})", spec.display_name, dino_query), crate::draw_cmd::TextStyle::HeaderGoBold, crate::geom::FontKind::Big, 0.85, Color::hex(0xFFF0D0, 1.0), crate::draw_cmd::TextAlign::Left, true);
        crate::spell_book::glyph_draw::draw_glyph_2d(&mut list, &spec, dir, 210.0, 235.0, 145.0, 1.2, true);
        crate::spell_book::glyph_draw::draw_glyph_ground_preview(&mut list, &spec, dir, 600.0, 260.0, 155.0, crate::spell_book::CastAnimation { progress: 0.58, time_s: 1.2, slope_pitch_deg: 12.0, slope_roll_deg: -7.0, surface: crate::spell_book::CastSurface::Ground });
        let textures = Textures::load(env_path("OPENARK_UI_TEXTURES").as_deref());
        let fonts = Fonts::system();
        let img = render(&list, &textures, &fonts, None);
        img.write_png(&out_path).expect("write single dino preview png");
    }

    /// When `OPENARK_SPELLBOOK_FLOW_DIR` is set, writes the frames of the best page design's flow
    /// (open, turn, quick cast) at 24 per second, for `ffmpeg`.
    #[test]
    fn page_designs_export_flow_frames() {
        use crate::spell_book::page_designs::{FLOW_SECS, PAGE_H, PAGE_W, draw_flow_frame};
        let Some(dir) = env_path("OPENARK_SPELLBOOK_FLOW_DIR") else { return };
        std::fs::create_dir_all(&dir).expect("create flow frame dir");
        let textures = Textures::load(env_path("OPENARK_UI_TEXTURES").as_deref());
        let fonts = Fonts::system();
        for f in 0..(FLOW_SECS * 24.0) as usize {
            let mut list = DrawList::new(PAGE_W, PAGE_H);
            draw_flow_frame(&mut list, f as f32 / 24.0);
            render(&list, &textures, &fonts, None).write_png(&dir.join(format!("frame_{f:04}.png"))).expect("write flow frame");
        }
    }

    /// When `OPENARK_SPELLBOOK_CLIP_DIR` is set, exports 3 SEPARATE animated 40-frame sequences
    /// (`dir-a/`, `dir-b/`, `dir-c/`), one per direction, so each direction gets its own MP4 clip.
    #[test]
    fn export_spellbook_clip_frames() {
        let Some(root) = env_path("OPENARK_SPELLBOOK_CLIP_DIR") else { return };
        let textures = Textures::load(env_path("OPENARK_UI_TEXTURES").as_deref());
        let fonts = Fonts::system();
        let total = 40usize;
        let dirs = [
            ("dir-a", crate::spell_book::GlyphDirection::RunicGrimoire),
            ("dir-b", crate::spell_book::GlyphDirection::AstralStarMap),
            ("dir-c", crate::spell_book::GlyphDirection::PrimalTekRelic),
        ];
        for (tag, dir) in dirs {
            let sub = root.join(tag);
            std::fs::create_dir_all(&sub).expect("create clip frame dir");
            for f in 0..total {
                let p = f as f32 / (total - 1) as f32;
                let time_s = f as f32 / 16.0;
                let mut list = DrawList::new(1280.0, 440.0);
                crate::spell_book::book_draw::draw_direction_clip_frame(&mut list, dir, p, time_s);
                let img = render(&list, &textures, &fonts, None);
                img.write_png(&sub.join(format!("frame_{f:03}.png"))).expect("write clip frame");
            }
        }
    }
}
