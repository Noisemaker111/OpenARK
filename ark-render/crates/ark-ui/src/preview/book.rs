//! The open Spell Book with real dinos: each scene reads the shown dino's model, paint and saddle
//! from the local install and draws it where the game will put its preview render target.
//! `OPENARK_SPELL_DINO=<n>` opens the book on the n-th sample dino instead of the first.

use crate::color::Color;
use crate::draw_cmd::{DrawList, TextureRef};
use crate::preview::ark;
use crate::spell_book::{PageLayout, SpellEntry, pages, sample_book};
use ark_mesh_preview::content::Content;
use ark_mesh_preview::material::COLORS;
use ark_mesh_preview::{Dino, DinoSpec, View};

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

fn portrait(content: &Content, e: &SpellEntry, width: u32, height: u32, time_s: f32) -> Result<ui_raster::Image, String> {
    let (bp, saddle) = assets(&e.species_class).ok_or_else(|| format!("no preview assets for {}", e.species_class))?;
    let name = bp.rsplit('/').next().unwrap_or(bp);
    let mut spec = DinoSpec::new(&format!("{bp}.{name}_C"));
    spec.colors = e.color_regions.map(|s| s.map_or(0, |s| s.id));
    spec.saddle = saddle.map(|s| format!("{SADDLES}/PrimalItemArmor_{s}.PrimalItemArmor_{s}_C"));
    spec.growth = e.baby_age;
    let dino = Dino::load(content, &spec)?;
    let (tall, long) = dino.size_m();
    Ok(dino.render(time_s, &View { width, height, yaw_deg: pages::portrait_yaw(tall, long), pitch_deg: 12.0, ..View::default() }))
}

pub fn scene(list: &mut DrawList, layout: PageLayout) {
    let mut m = sample_book();
    m.layout = layout;
    m.selected = std::env::var("OPENARK_SPELL_DINO").ok().and_then(|v| v.parse().ok()).unwrap_or(0).min(m.entries.len() - 1);
    for e in &mut m.entries {
        for s in e.color_regions.iter_mut().flatten() {
            s.color = swatch_color(s.id);
        }
    }
    match Content::find() {
        Ok(content) => {
            let [_, _, w, h] = pages::portrait_rect(layout, list.clip_x, list.clip_y);
            // 2x, the canvas's own supersampling, so the portrait stays sharp.
            match portrait(&content, &m.entries[m.selected], (w * 2.0) as u32, (h * 2.0) as u32, m.anim_time_s) {
                Ok(image) => {
                    ark::set_portrait(1, image);
                    m.portrait = Some(TextureRef::InspectRenderTarget { native_res: 1 });
                }
                Err(e) => eprintln!("preview: {e}"),
            }
        }
        Err(e) => eprintln!("preview: {e}"),
    }
    pages::draw_book(list, &m);
}
