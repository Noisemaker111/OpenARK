//! The open Spell Book with real dinos: each scene reads the shown dino's model, paint and saddle
//! from the local install and draws it where the game will put its preview render target.
//! `OPENARK_SPELL_DINO=<n>` opens the book on the n-th sample dino instead of the first.

use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
use crate::geom::FontKind;
use crate::preview::{Fonts, Textures, ark, render};
use crate::spell_book::glyph_draw::{GroundPreviewProjector, draw_glyph_projected};
use crate::spell_book::rune::{DEFAULT_STAGE_LEVELS, Rune, draw_rune};
use crate::spell_book::{BookModel, CastAnimation, CastSurface, PageLayout, SpellEntry, glyph_spec_for, pages, sample_book};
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
        let radius = w * 0.152;
        let proj = GroundPreviewProjector { cx: x + w * 0.5, cy: y + h * 0.60, radius, cam_pitch_deg: 52.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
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

/// Open the book, turn a page, cast: writes `dir/f####.png`. The cast is a preview of the
/// in-world effect laid over the backdrop screenshot, not the game drawing it.
pub fn export_clip(dir: &Path, textures: &Textures, fonts: &Fonts, backdrop: Option<&Image>) -> Result<usize, String> {
    const W: f32 = 1280.0;
    const H: f32 = 720.0;
    let content = Content::find()?;
    let mut m = book_model(PageLayout::Spread);
    // The first page, then the flyer: two very different dinos either side of the turn.
    m.entries.swap(1, 3);
    let dinos = [load(&content, &m.entries[0])?, load(&content, &m.entries[1])?];
    let [_, _, pw, ph] = pages::portrait_rect(PageLayout::Spread, W, H);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    let (turn_at, turn_for, press_at, close_at, cast_at, end) = (2.0, 0.7, 4.3, 4.6, 5.0, 8.6);
    let frames = (end * CLIP_FPS) as usize;
    for frame in 0..frames {
        let t = frame as f32 / CLIP_FPS;
        let mut list = DrawList::new(W, H);
        m.anim_time_s = t;
        if t < cast_at {
            m.selected = usize::from(t >= turn_at);
            let turning = (t - turn_at) / turn_for;
            m.page_turn_t = if (0.0..1.0).contains(&turning) { ease(turning).max(0.001) } else { 0.0 };
            ark::set_portrait(1, picture(&dinos[m.selected], pw, ph, t));
            m.portrait = Some(TextureRef::InspectRenderTarget { native_res: 1 });
            if m.page_turn_t != 0.0 {
                ark::set_portrait(2, picture(&dinos[0], pw, ph, t));
                m.turn_portrait = Some(TextureRef::InspectRenderTarget { native_res: 2 });
            }
            pages::draw_book(&mut list, &m);
            if (press_at..close_at).contains(&t) {
                // The Summon button answering the press.
                let k = W / pages::SCREEN_W;
                list.fill_rect_blend(1034.0 * k, 800.0 * k, 642.0 * k, 84.0 * k, Color::rgba(0.5, 0.9, 1.0, 0.45), BlendMode::Additive);
            }
            if t < 0.45 {
                let p = ease(t / 0.45);
                zoom(&mut list, 0.87 + 0.13 * p, p);
            } else if t >= close_at {
                let p = ease((t - close_at) / (cast_at - close_at));
                zoom(&mut list, 1.0 - 0.13 * p, 1.0 - p);
            }
        } else {
            cast(&mut list, &m, &dinos[1], t - cast_at, end - cast_at);
        }
        render(&list, textures, fonts, backdrop).write_png(&dir.join(format!("f{frame:04}.png")))?;
    }
    Ok(frames)
}

/// The glyph breaking out of the ground `t` seconds after the cast, and the dino rising from it.
fn cast(list: &mut DrawList, m: &BookModel, dino: &Dino, t: f32, length: f32) {
    let e = &m.entries[m.selected];
    let k = list.clip_x / pages::SCREEN_W;
    let (cx, ground) = (980.0 * k, 835.0 * k);
    let radius = 430.0 * k * (0.35 + 0.65 * ease(t / 0.9));
    let proj = GroundPreviewProjector { cx, cy: ground, radius, cam_pitch_deg: 24.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
    let progress = (0.04 + 0.9 * (t / length)).min(0.94);
    let anim = CastAnimation { progress, time_s: m.anim_time_s, slope_pitch_deg: 0.0, slope_roll_deg: 0.0, surface: CastSurface::Ground };
    draw_glyph_projected(list, &e.glyph_spec(), m.direction, &proj, radius, anim, true);

    let risen = ease((t - 0.8) / 1.3);
    if risen > 0.0 {
        let (w, h) = (900.0 * k, 700.0 * k);
        let (tall, long) = dino.size_m();
        let image = dino.render(m.anim_time_s, &View { width: (w * 2.0) as u32, height: (h * 2.0) as u32, yaw_deg: pages::portrait_yaw(tall, long), pitch_deg: 14.0, ..View::default() });
        ark::set_portrait(3, image);
        // The feet sit just above the picture's bottom; only what has cleared the ground shows.
        let top = ground + h * 0.05 - h * risen;
        list.draw_textured_rect(cx - w * 0.5, top, w, h * risen, 0.5, risen * 0.5, 0.5, risen * 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), TextureRef::InspectRenderTarget { native_res: 3 });
    }
    let name = e.display_title();
    let shown = ease((t - 1.8) / 0.4);
    if shown > 0.0 {
        let start = list.cmds.len();
        list.draw_styled_text(cx, 190.0 * k, &format!("{name} - Lvl {}", e.level), TextStyle::HudShadowed, FontKind::Big, 1.2 * k * 1.5, Color::rgba(1.0, 1.0, 1.0, 1.0), TextAlign::Center, true);
        list.fade_from(start, shown);
    }
}
