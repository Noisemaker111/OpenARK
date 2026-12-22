//! The open Spell Book with real dinos: each scene reads the shown dino's model, paint and saddle
//! from the local install and draws it where the game will put its preview render target.
//! `OPENARK_SPELL_DINO=<n>` opens the book on the n-th sample dino instead of the first.

use crate::color::Color;
use crate::draw_cmd::{DrawList, TextAlign, TextStyle, TextureRef};
use crate::geom::FontKind;
use crate::preview::{Fonts, Textures, ark, render};
use crate::spell_book::glyph_draw::GroundPreviewProjector;
use crate::spell_book::rune::{DEFAULT_STAGE_LEVELS, Rune, draw_rune};
use crate::spell_book::{BookModel, PageLayout, SpellEntry, glyph_spec_for, pages, sample_book};
use std::path::Path;
use ark_mesh_preview::content::Content;
use ark_mesh_preview::material::COLORS;
use ark_mesh_preview::{Dino, DinoSpec, View};
use ui_raster::Image;

const SADDLES: &str = "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Saddles";

/// Where each sample species lives, and the saddle its sample wears.
fn assets(class: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match class {
        "Rex_Character_BP_C" => ("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP", Some("RexSaddle")),
        "Dodo_Character_BP_C" => ("/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP", None),
        "Sauropod_Character_BP_C" => ("/Game/PrimalEarth/Dinos/Sauropod/Sauropod_Character_BP", None),
        "Argent_Character_BP_C" => ("/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP", Some("ArgentavisSaddle")),
        "Megalodon_Character_BP_C" => ("/Game/PrimalEarth/Dinos/Megalodon/Megalodon_Character_BP", None),
        "RockDrake_Character_BP_C" => ("/Game/Aberration/Dinos/RockDrake/RockDrake_Character_BP", None),
        "Tusoteuthis_Character_BP_C" => ("/Game/PrimalEarth/Dinos/Tusoteuthis/Tusoteuthis_Character_BP", None),
        "Ankylo_Character_BP_C" => ("/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP", Some("AnkyloSaddle")),
        _ => return None,
    })
}

/// ARK's colour table is linear; a swatch shows it gamma-encoded, as the game's UI does.
fn swatch_color(id: u8) -> Option<Color> {
    let c = COLORS.get(id as usize)?;
    let srgb = |v: f32| if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    Some(Color::rgba(srgb(c[0]), srgb(c[1]), srgb(c[2]), 1.0))
}

fn load(content: &Content, e: &SpellEntry) -> Result<Dino, String> {
    let (bp, saddle) = assets(&e.species_class).ok_or_else(|| format!("no preview assets for {}", e.species_class))?;
    let name = bp.rsplit('/').next().unwrap_or(bp);
    let mut spec = DinoSpec::new(&format!("{bp}.{name}_C"));
    spec.colors = e.color_regions.map(|s| s.map_or(0, |s| s.id));
    spec.saddle = saddle.map(|s| format!("{SADDLES}/PrimalItemArmor_{s}.PrimalItemArmor_{s}_C"));
    spec.growth = e.baby_age;
    Dino::load(content, &spec)
}

/// The dino as its page shows it, `w` x `h` output pixels rendered at 2x, the canvas's own
/// supersampling, so it stays sharp.
fn picture(dino: &Dino, w: f32, h: f32, time_s: f32) -> Image {
    let (tall, long) = dino.size_m();
    dino.render(time_s, &View { width: (w * 2.0) as u32, height: (h * 2.0) as u32, yaw_deg: pages::portrait_yaw(tall, long), pitch_deg: 12.0, ..View::default() })
}

fn book_model(layout: PageLayout) -> BookModel {
    let mut m = sample_book();
    m.layout = layout;
    for e in &mut m.entries {
        for s in e.color_regions.iter_mut().flatten() {
            s.color = swatch_color(s.id);
        }
    }
    m
}

pub fn scene(list: &mut DrawList, layout: PageLayout) {
    let mut m = book_model(layout);
    m.selected = std::env::var("OPENARK_SPELL_DINO").ok().and_then(|v| v.parse().ok()).unwrap_or(0).min(m.entries.len() - 1);
    let [_, _, w, h] = pages::portrait_rect(layout, list.clip_x, list.clip_y);
    match Content::find().and_then(|c| load(&c, &m.entries[m.selected])) {
        Ok(dino) => {
            ark::set_portrait(1, picture(&dino, w, h, m.anim_time_s));
            m.portrait = Some(TextureRef::InspectRenderTarget { native_res: 1 });
        }
        Err(e) => eprintln!("preview: {e}"),
    }
    pages::draw_book(list, &m);
}

pub fn slots_scene(list: &mut DrawList) {
    let mut m = book_model(PageLayout::Index);
    m.tab = crate::spell_book::BookTab::Slots;
    let [_, _, w, h] = pages::portrait_rect(PageLayout::Index, list.clip_x, list.clip_y);
    match Content::find().and_then(|c| load(&c, &m.entries[0])) {
        Ok(dino) => {
            ark::set_portrait(1, picture(&dino, w, h, m.anim_time_s));
            m.portrait = Some(TextureRef::InspectRenderTarget { native_res: 1 });
        }
        Err(e) => eprintln!("preview: {e}"),
    }
    pages::draw_book(list, &m);
}

pub fn slot_wheel_scene(list: &mut DrawList) {
    let entries = crate::spell_book::sample_entries();
    let carried: Vec<&SpellEntry> = entries.iter().filter(|e| e.in_book).collect();
    crate::spell_book::wheel::draw_slot_wheel(list, &carried, carried[0].spell_id, Some(1), 2, 5, 1.4);
}

/// One dino's rune at all five stages, and the shiny one, laid on the ground.
pub fn rune_sheet(list: &mut DrawList) {
    let spec = glyph_spec_for("Rex_Character_BP_C", None);
    let (w, h) = (list.clip_x / 3.0, list.clip_y / 2.0);
    let [a, b, c, d] = DEFAULT_STAGE_LEVELS;
    let labels = [
        format!("Stage 1  -  level 1 to {a}"),
        format!("Stage 2  -  level {} to {b}", a + 1),
        format!("Stage 3  -  level {} to {c}", b + 1),
        format!("Stage 4  -  level {} to {d}", c + 1),
        format!("Stage 5  -  level {} and up", d + 1),
        "Shiny".to_string(),
    ];
    for (i, label) in labels.iter().enumerate() {
        let (x, y) = ((i % 3) as f32 * w, (i / 3) as f32 * h);
        let radius = w * 0.19;
        let proj = GroundPreviewProjector { cx: x + w * 0.5, cy: y + h * 0.57, radius, cam_pitch_deg: 52.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
        let shiny = i == 5;
        let stage = if shiny { 4 } else { i as u8 + 1 };
        draw_rune(list, Rune::Dino { spec: &spec, stage, shiny }, &proj, radius, 1.3, 1.0);
        list.draw_styled_text(x + w * 0.5, y + h * 0.055, label, TextStyle::HeaderGoBold, FontKind::Big, 1.5, Color::rgba(1.0, 1.0, 1.0, 1.0), TextAlign::Center, true);
    }
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Zooms a whole drawn book about the screen's middle and fades it, for opening and closing.
fn zoom(list: &mut DrawList, scale: f32, alpha: f32) {
    let (cx, cy) = (list.clip_x * 0.5, list.clip_y * 0.5);
    pages::transform(list, |x, y| (cx + (x - cx) * scale, cy + (y - cy) * scale));
    list.fade_from(0, alpha);
}

/// Frames per second of the exported clip.
pub const CLIP_FPS: f32 = 24.0;

/// Dino Book flow with one real ARK dino (Cinderjaw the Rex):
///   1. Discover (black "?" ground rune sweeping 0 -> 100%, reveal to Stage 4 rune)
///   2. Reclaim (pull Rex down into the Stage 4 ground rune into slot 1)
///   3. Open Layout B book (`Slots` tab -> `Discovered` tab) + hold-RMB radial slot wheel
///   4. Deploy (aim Stage 4 rune on the ground, summon Rex back out of the rune)
/// Writes `dir/f####.png`. Note: offline preview over real backdrop + real ARK model/textures,
/// not captured from a running client.
pub fn export_clip(dir: &Path, textures: &Textures, fonts: &Fonts, backdrop: Option<&Image>) -> Result<usize, String> {
    const W: f32 = 1280.0;
    const H: f32 = 720.0;
    let content = Content::find()?;
    let mut m = book_model(PageLayout::Index);
    let rex = load(&content, &m.entries[0])?;
    let rex_entry = m.entries[0].clone();
    let rex_spec = rex_entry.glyph_spec();
    let rex_stage = crate::spell_book::rune::stage_for_level(rex_entry.level, DEFAULT_STAGE_LEVELS);
    let [_, _, pw, ph] = pages::portrait_rect(PageLayout::Index, W, H);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    let (t_disc_end, t_reclaim_end, t_book_end, t_wheel_end, t_end) = (3.0, 4.9, 7.6, 9.2, 12.2);
    let frames = (t_end * CLIP_FPS) as usize;
    let k = W / pages::SCREEN_W;
    let (cx, ground) = (960.0 * k, 855.0 * k);
    let (dw, dh) = (860.0 * k, 660.0 * k);
    let (tall, long) = rex.size_m();

    for frame in 0..frames {
        let t = frame as f32 / CLIP_FPS;
        let mut list = DrawList::new(W, H);
        m.anim_time_s = t;

        if t < t_disc_end {
            // 1. Discover: black "?" ground rune sweeping 0 -> 100%, then flashing into Stage 4.
            let p = (t / 2.2).clamp(0.0, 1.0);
            let proj = GroundPreviewProjector { cx, cy: ground, radius: 390.0 * k, cam_pitch_deg: 24.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
            if t < 2.25 {
                draw_rune(&mut list, Rune::Unknown { progress: ease(p) }, &proj, 390.0 * k, t, 0.96);
            } else {
                let reveal = ease((t - 2.25) / 0.55);
                draw_rune(&mut list, Rune::Dino { spec: &rex_spec, stage: rex_stage, shiny: false }, &proj, 390.0 * k, t, reveal);
            }
            let img = rex.render(t, &View { width: (dw * 2.0) as u32, height: (dh * 2.0) as u32, yaw_deg: pages::portrait_yaw(tall, long), pitch_deg: 12.0, ..View::default() });
            ark::set_portrait(3, img);
            list.draw_textured_rect(cx - dw * 0.5, ground + dh * 0.04 - dh, dw, dh, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), TextureRef::InspectRenderTarget { native_res: 3 });
            let notice = if t < 2.25 {
                format!("Discovering Cinderjaw  {:.0}%", ease(p) * 100.0)
            } else {
                "Discovered! Reclaiming into slot 1...".into()
            };
            crate::spell_book::wheel::draw_hud_notice(&mut list, &notice, 0.14, Color::hex(0xE8FAFF, 1.0));
        } else if t < t_reclaim_end {
            // 2. Reclaim: pull Rex down into the glowing Stage 4 ground rune.
            let local = (t - t_disc_end) / (t_reclaim_end - t_disc_end);
            let sink = ease((local - 0.15) / 0.65);
            let left = (1.0 - sink).clamp(0.0, 1.0);
            let r_fade = (1.0 - ease((local - 0.72) / 0.28)).clamp(0.0, 1.0);
            let proj = GroundPreviewProjector { cx, cy: ground, radius: 390.0 * k * (1.0 - 0.28 * sink), cam_pitch_deg: 24.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
            draw_rune(&mut list, Rune::Dino { spec: &rex_spec, stage: rex_stage, shiny: false }, &proj, 390.0 * k, t, r_fade);
            if left > 0.01 {
                let img = rex.render(t, &View { width: (dw * 2.0) as u32, height: (dh * 2.0) as u32, yaw_deg: pages::portrait_yaw(tall, long), pitch_deg: 12.0, ..View::default() });
                ark::set_portrait(3, img);
                let top = ground + dh * 0.04 - dh * left;
                list.draw_textured_rect(cx - dw * 0.5, top, dw, dh * left, 0.5, left * 0.5, 0.5, left * 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, left.min(1.0)), TextureRef::InspectRenderTarget { native_res: 3 });
            }
            crate::spell_book::wheel::draw_hud_notice(&mut list, "Reclaimed Cinderjaw (3/5 slots)", 0.14, Color::hex(0xFFE08A, 1.0));
        } else if t < t_book_end {
            // 3a. Open Layout B book (`Slots` tab -> `Discovered` tab).
            let local = t - t_reclaim_end;
            m.tab = if local < 1.35 { crate::spell_book::BookTab::Slots } else { crate::spell_book::BookTab::Discovered };
            ark::set_portrait(1, picture(&rex, pw, ph, t));
            m.portrait = Some(TextureRef::InspectRenderTarget { native_res: 1 });
            pages::draw_book(&mut list, &m);
            if local < 0.35 {
                let p = ease(local / 0.35);
                zoom(&mut list, 0.88 + 0.12 * p, p);
            } else if local > 2.35 {
                let p = ease((local - 2.35) / 0.35);
                zoom(&mut list, 1.0 - 0.12 * p, 1.0 - p);
            }
        } else if t < t_wheel_end {
            // 3b. Hold RMB radial slot picker highlighting Cinderjaw.
            let carried: Vec<&SpellEntry> = m.entries.iter().filter(|e| e.in_book).collect();
            let hover = if t < t_book_end + 0.75 { Some(1) } else { Some(0) };
            crate::spell_book::wheel::draw_slot_wheel(&mut list, &carried, rex_entry.spell_id, hover, 2, 5, t);
        } else {
            // 4. Deploy: aim Stage 4 rune on ground, summon Rex back out of it.
            let local = t - t_wheel_end;
            let grow = ease(local / 0.75);
            let proj = GroundPreviewProjector { cx, cy: ground, radius: 410.0 * k * (0.45 + 0.55 * grow), cam_pitch_deg: 24.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
            draw_rune(&mut list, Rune::Dino { spec: &rex_spec, stage: rex_stage, shiny: false }, &proj, 410.0 * k, t, grow.max(0.25));
            let risen = ease((local - 0.82) / 1.15);
            if risen > 0.01 {
                let img = rex.render(t, &View { width: (dw * 2.0) as u32, height: (dh * 2.0) as u32, yaw_deg: pages::portrait_yaw(tall, long), pitch_deg: 12.0, ..View::default() });
                ark::set_portrait(3, img);
                let top = ground + dh * 0.04 - dh * risen;
                list.draw_textured_rect(cx - dw * 0.5, top, dw, dh * risen, 0.5, risen * 0.5, 0.5, risen * 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), TextureRef::InspectRenderTarget { native_res: 3 });
            }
            let notice = if local < 0.82 {
                "Deploying Cinderjaw..."
            } else {
                "Cinderjaw - Lvl 284  (slot freed: 2/5)"
            };
            crate::spell_book::wheel::draw_hud_notice(&mut list, notice, 0.14, Color::hex(0xBCF4FF, 1.0));
        }
        render(&list, textures, fonts, backdrop).write_png(&dir.join(format!("f{frame:04}.png")))?;
    }
    Ok(frames)
}
