//! Lightweight standalone preview binary for `openark mod ui`.
//! Avoids compiling all `#[cfg(test)]` modules in `ark-ui` on every UI tweak, cutting edit-to-PNG time.

use ark_ui::draw_cmd::DrawList;
use ark_ui::lower::{Lowered, lower};
use ark_ui::preview::scenes::SCENES;
use ark_ui::preview::showcase::CARDS;
use ark_ui::preview::{CLIP_FPS, Fonts, Image, Textures, export_clip, render, render_dump_file};
use ark_ui::tex::ArkUiTex;
use std::path::PathBuf;
use std::time::Instant;

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn main() {
    let textures = Textures::load(env_path("OPENARK_UI_TEXTURES").as_deref());
    let fonts = Fonts::system();
    let backdrop = env_path("OPENARK_PREVIEW_BACKDROP").map(|p| {
        Image::read_png(&p).unwrap_or_else(|e| {
            eprintln!("error: backdrop {}: {e}", p.display());
            std::process::exit(1);
        })
    });
    let text_kind = fonts.kind();

    if let (Some(json), Some(png)) = (env_path("OPENARK_PREVIEW_DUMP"), env_path("OPENARK_PREVIEW_DUMP_PNG")) {
        let t0 = Instant::now();
        let dump = render_dump_file(&json, &png, &textures, &fonts, backdrop.as_ref()).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            std::process::exit(1);
        });
        println!(
            "PREVIEW {} {} ms={} textures={}/{} text={}",
            dump.name,
            std::path::absolute(&png).unwrap_or(png).display(),
            t0.elapsed().as_millis(),
            textures.count(),
            ArkUiTex::ALL.len(),
            text_kind,
        );
        return;
    }

    // The Spell Book's flow (open, turn a page, cast) as frames, for ffmpeg.
    if let Some(dir) = env_path("OPENARK_SPELL_CLIP") {
        let t0 = Instant::now();
        let frames = export_clip(&dir, &textures, &fonts, backdrop.as_ref()).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            std::process::exit(1);
        });
        println!("PREVIEW spell-clip-{frames}f-{CLIP_FPS}fps {} ms={} textures={}/{} text={text_kind}", dir.display(), t0.elapsed().as_millis(), textures.count(), ArkUiTex::ALL.len());
        return;
    }

    let filter = std::env::var("OPENARK_PREVIEW_SCENE").unwrap_or_default();
    let out = env_path("OPENARK_PREVIEW_OUT").unwrap_or_else(|| PathBuf::from("target/ui-preview"));
    let mut rendered = 0usize;
    for scene in SCENES.iter().chain(CARDS).filter(|s| s.name.contains(filter.as_str())) {
        let t0 = Instant::now();
        let mut list = DrawList::new(scene.w, scene.h);
        (scene.build)(&mut list);
        let tris: usize = lower(&list, |_| true).iter().map(|l| if let Lowered::Tris { tris, .. } = l { tris.len() } else { 0 }).sum();
        if tris == 0 {
            eprintln!("error: scene {} draws nothing", scene.name);
            std::process::exit(1);
        }
        let img = render(&list, &textures, &fonts, backdrop.as_ref());
        let path = out.join(format!("{}.png", scene.name));
        img.write_png(&path).unwrap_or_else(|e| {
            eprintln!("error: write {}: {e}", path.display());
            std::process::exit(1);
        });
        println!(
            "PREVIEW {} {} ms={} textures={}/{} text={}",
            scene.name,
            std::path::absolute(&path).unwrap_or(path).display(),
            t0.elapsed().as_millis(),
            textures.count(),
            ArkUiTex::ALL.len(),
            text_kind,
        );
        rendered += 1;
    }
    if rendered == 0 {
        eprintln!(
            "error: no scene matches OPENARK_PREVIEW_SCENE={filter:?}; scenes: {}",
            SCENES.iter().chain(CARDS).map(|s| s.name).collect::<Vec<_>>().join(", ")
        );
        std::process::exit(1);
    }
}
