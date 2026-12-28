//! Renders a `DrawList` to a PNG without ARK: `lower` gives the exact triangle runs the game
//! submits to `FCanvas`, and `ui-raster` fills them on the CPU with ARK's own cooked UI textures
//! (decoded from the local game files by `openark mod ui`), ARK's cooked fonts and dino portraits
//! read from the same files (`ark`), or a system TTF where ARK is not installed.
//!
//! What matches the game: every shape, position, colour, texture, UV, 9-slice and blend mode, since
//! they come from the same lowering. What does not: item icons and map tiles (not decoded here),
//! and the world behind the UI (a flat backdrop or `--backdrop <png>`).
//!
//! `render_dump` does the same for a frame a running game wrote (`ui-dump`, `crate::dump`).

mod ark;
mod book;
pub mod scenes;

use crate::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
use crate::dump::UiDump;
use crate::lower::{Lowered, lower};
use crate::tex::ArkUiTex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
pub use ui_raster::Image;
use ui_raster::{Blend, Canvas, FontVec, Tri, load_font, text_width};

/// ARK's cooked UI textures as PNGs named by object (`Big_Background.png` for
/// `/Game/.../Big_Background.Big_Background`), exported by `openark mod ui`.
#[derive(Default)]
pub struct Textures {
    loaded: HashMap<ArkUiTex, Image>,
    /// What `TextureRef::MapTile` draws; without one the map is left blank.
    map: Option<Image>,
}

impl Textures {
    pub fn object_name(tex: ArkUiTex) -> &'static str {
        let path = tex.unreal_path();
        path.rsplit('.').next().unwrap_or(path)
    }

    /// Loads every catalog texture found in `dir`; the rest draw as the game draws a texture that
    /// is not loaded (panel frames fall back to flat ARK colours, icons are skipped).
    pub fn load(dir: Option<&Path>) -> Self {
        let mut loaded = HashMap::new();
        if let Some(dir) = dir {
            for tex in ArkUiTex::ALL {
                if let Ok(img) = Image::read_png(&dir.join(format!("{}.png", Self::object_name(tex)))) {
                    loaded.insert(tex, img);
                }
            }
        }
        Self { loaded, map: None }
    }

    /// Stands `map` in for the game's map texture.
    pub fn with_map(mut self, map: Image) -> Self {
        self.map = Some(map);
        self
    }

    pub fn count(&self) -> usize {
        self.loaded.len()
    }

    fn get(&self, tex: TextureRef) -> Option<&Image> {
        if matches!(tex, TextureRef::MapTile { .. }) {
            return self.map.as_ref();
        }
        self.loaded.get(&tex.ark_tex()?)
    }
}

/// System fonts standing in for ARK's cooked `GoBold` (headers) and `OpenSans` (everything else).
pub struct Fonts {
    header: Option<FontVec>,
    semibold: Option<FontVec>,
    regular: Option<FontVec>,
    /// ARK's own, when the game is installed.
    cooked: Option<ark::CookedFonts>,
}

impl Fonts {
    /// Bahnschrift (condensed, like GoBold) and Segoe UI on Windows, DejaVu on Linux, else no text.
    pub fn system() -> Self {
        let env_dir = std::env::var("OPENARK_PREVIEW_FONT_DIR").ok().map(PathBuf::from);
        let mut dirs: Vec<&Path> = env_dir.iter().map(PathBuf::as_path).collect();
        dirs.extend([Path::new("C:/Windows/Fonts"), Path::new("/usr/share/fonts/truetype/dejavu")]);
        Self {
            header: load_font(&dirs, &["bahnschrift.ttf", "segoeuib.ttf", "DejaVuSans-Bold.ttf"]),
            semibold: load_font(&dirs, &["seguisb.ttf", "segoeuib.ttf", "DejaVuSans-Bold.ttf"]),
            regular: load_font(&dirs, &["segoeui.ttf", "DejaVuSans.ttf"]),
            cooked: ark::CookedFonts::load(),
        }
    }

    pub fn available(&self) -> bool {
        self.regular.is_some()
    }

    pub fn kind(&self) -> &'static str {
        if self.cooked.is_some() {
            "ark-cooked"
        } else if self.available() {
            "system-ttf"
        } else {
            "none"
        }
    }

    fn for_style(&self, style: TextStyle) -> Option<&FontVec> {
        match style {
            TextStyle::HeaderGoBold => self.header.as_ref(),
            TextStyle::UiSemiBold | TextStyle::StatValue => self.semibold.as_ref(),
            TextStyle::HudShadowed => self.regular.as_ref(),
        }
        .or(self.regular.as_ref())
    }
}

/// ARK's cooked UI fonts are 30 px tall; `CanvasCtx::resolve_styled_font` scales them by
/// `TextStyle::ue4_font_scalar` on top of the draw's own scale.
const COOKED_FONT_PX: f32 = 30.0;

fn blend(b: BlendMode) -> Blend {
    match b {
        BlendMode::Opaque => Blend::Opaque,
        BlendMode::Translucent => Blend::Translucent,
        BlendMode::Additive => Blend::Additive,
        BlendMode::Multiply => Blend::Multiply,
    }
}

/// An RGBA image composited onto the backdrop before `DrawList` elements (e.g. a 3D dino render
/// from `ark-mesh-preview` drawn inside an ARK HUD panel).
#[derive(Clone, Debug)]
pub struct ImageLayer {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub image: Image,
}

fn preview_ss() -> u32 {
    std::env::var("OPENARK_PREVIEW_SS").ok().and_then(|v| v.parse::<u32>().ok()).filter(|&n| n == 1 || n == 2).unwrap_or(2)
}

fn paint_list(c: &mut Canvas, list: &DrawList, tex: &Textures, fonts: &Fonts) {
    let portraits = ark::portraits();
    let image = |t: TextureRef| match t {
        TextureRef::InspectRenderTarget { native_res } => portraits.get(&native_res).map(|i| &**i),
        _ => tex.get(t),
    };
    for item in lower(list, |t| matches!(t, TextureRef::White) || image(t).is_some()) {
        match item {
            Lowered::Tris { tex: t, blend: b, tris } => {
                let img = image(t);
                for u in &tris {
                    let tri = Tri { pos: [u.v0_pos, u.v1_pos, u.v2_pos], uv: [u.v0_uv, u.v1_uv, u.v2_uv], col: [u.v0_color, u.v1_color, u.v2_color] };
                    c.tri(&tri, img, blend(b));
                }
            }
            Lowered::Text { x, y, text, font: _, style, scale, color, align, center_y, shadow } => {
                if let Some(cooked) = &fonts.cooked {
                    let align_x = match align {
                        TextAlign::Left => 0.0,
                        TextAlign::Center => 0.5,
                        TextAlign::Right => 1.0,
                    };
                    cooked.draw(c, style, text, scale * style.ue4_font_scalar(), x, y, color.to_linear(), align_x, center_y, shadow);
                    continue;
                }
                let Some(f) = fonts.for_style(style) else { continue };
                let px = COOKED_FONT_PX * scale * style.ue4_font_scalar();
                let rgba = color.to_linear();
                match align {
                    TextAlign::Left => c.text(f, px, x, y, text, rgba, false, center_y, shadow),
                    TextAlign::Center => c.text(f, px, x, y, text, rgba, true, center_y, shadow),
                    TextAlign::Right => c.text(f, px, x - text_width(f, px, text), y, text, rgba, false, center_y, shadow),
                }
            }
        }
    }
}

/// Renders `list` at its clip size over `backdrop` (scaled to fit) or a dark ARK-teal gradient,
/// compositing any external RGBA `layers` (such as offline 3D dino renders) underneath the HUD.
pub fn render_with_layers(list: &DrawList, tex: &Textures, fonts: &Fonts, backdrop: Option<&Image>, layers: &[ImageLayer]) -> Image {
    let mut c = Canvas::new(list.clip_x as u32, list.clip_y as u32, preview_ss(), backdrop, [0.02, 0.07, 0.09], [0.05, 0.12, 0.14]);
    for layer in layers {
        c.blit_image(&layer.image, layer.x, layer.y, layer.w, layer.h);
    }
    paint_list(&mut c, list, tex, fonts);
    c.finish()
}

/// Renders `list` onto a transparent RGBA canvas for compositing runes or UI over 3D GPU scenes.
pub fn render_transparent(list: &DrawList, tex: &Textures, fonts: &Fonts) -> Image {
    render_transparent_ss(list, tex, fonts, preview_ss())
}

/// Same as `render_transparent`, with explicit supersampling (`1` for fast real-time overlays).
pub fn render_transparent_ss(list: &DrawList, tex: &Textures, fonts: &Fonts, ss: u32) -> Image {
    let mut c = Canvas::new_transparent(list.clip_x as u32, list.clip_y as u32, ss);
    paint_list(&mut c, list, tex, fonts);
    c.finish()
}

/// Renders `list` at its clip size, 2x supersampled (or 1x with `OPENARK_PREVIEW_SS=1`), over `backdrop`
/// (scaled to fit) or a dark ARK-teal gradient.
pub fn render(list: &DrawList, tex: &Textures, fonts: &Fonts, backdrop: Option<&Image>) -> Image {
    render_with_layers(list, tex, fonts, backdrop, &[])
}

/// A `ui-dump` as the game drew that frame: every panel's list in draw order at its viewport size.
pub fn render_dump(dump: &UiDump, tex: &Textures, fonts: &Fonts, backdrop: Option<&Image>) -> Image {
    render(&dump.composite(), tex, fonts, backdrop)
}

/// `openark mod ui --dump <json> --out <png>`.
pub fn render_dump_file(json: &Path, png: &Path, tex: &Textures, fonts: &Fonts, backdrop: Option<&Image>) -> Result<UiDump, String> {
    let text = std::fs::read_to_string(json).map_err(|e| format!("{}: {e}", json.display()))?;
    let dump = UiDump::from_json(&text).map_err(|e| format!("{}: {e}", json.display()))?;
    render_dump(&dump, tex, fonts, backdrop).write_png(png)?;
    Ok(dump)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::scenes::SCENES;
    use std::time::Instant;

    fn env_path(key: &str) -> Option<PathBuf> {
        std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
    }

    /// `openark mod ui --dump <json>` runs this with OPENARK_PREVIEW_DUMP (the dump),
    /// OPENARK_PREVIEW_DUMP_PNG (where the PNG goes), OPENARK_UI_TEXTURES and OPENARK_PREVIEW_BACKDROP.
    /// Without OPENARK_PREVIEW_DUMP there is nothing to render.
    #[test]
    fn render_dump_from_env() {
        let (Some(json), Some(png)) = (env_path("OPENARK_PREVIEW_DUMP"), env_path("OPENARK_PREVIEW_DUMP_PNG")) else { return };
        let t0 = Instant::now();
        let textures = Textures::load(env_path("OPENARK_UI_TEXTURES").as_deref());
        let fonts = Fonts::system();
        let backdrop = env_path("OPENARK_PREVIEW_BACKDROP").map(|p| Image::read_png(&p).expect("backdrop png"));
        let dump = render_dump_file(&json, &png, &textures, &fonts, backdrop.as_ref()).unwrap_or_else(|e| panic!("{e}"));
        println!(
            "PREVIEW {} {} ms={} textures={}/{} text={}",
            dump.name,
            std::path::absolute(&png).unwrap_or(png).display(),
            t0.elapsed().as_millis(),
            textures.count(),
            ArkUiTex::ALL.len(),
            fonts.kind(),
        );
    }

    /// The `reload-card` scene through a dump file and `render_dump_file` (what `mod ui --dump`
    /// runs) comes out pixel for pixel as the scene's own render.
    #[test]
    fn a_dump_of_the_reload_card_scene_renders_the_scenes_png() {
        let scene = SCENES.iter().find(|s| s.name == "reload-card").expect("reload-card scene");
        let mut list = DrawList::new(scene.w, scene.h);
        (scene.build)(&mut list);
        let textures = Textures::load(env_path("OPENARK_UI_TEXTURES").as_deref());
        let fonts = Fonts::system();
        let direct = render(&list, &textures, &fonts, None);

        // With OPENARK_PREVIEW_OUT the dump stays there, to try `mod ui --dump` on by hand.
        let keep = env_path("OPENARK_PREVIEW_OUT");
        let dir = keep.clone().unwrap_or_else(|| std::env::temp_dir().join(format!("ark-ui-dump-test-{}", std::process::id())));
        std::fs::create_dir_all(&dir).unwrap();
        let (json, png) = (dir.join("reload-card.dump.json"), dir.join("reload-card.dump.png"));
        let dump = UiDump::new("reload-card", 1, (scene.w, scene.h), vec![("reload-card".into(), list)], Default::default());
        std::fs::write(&json, dump.to_json()).unwrap();
        let read = render_dump_file(&json, &png, &textures, &fonts, None).unwrap();
        assert_eq!(read.open, ["reload-card"]);
        assert!(read.panels[0].text.iter().any(|t| t.contains("Up arrow opens a phone")), "{:?}", read.panels[0].text);
        let from_dump = Image::read_png(&png).unwrap();
        if keep.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        assert_eq!((from_dump.w, from_dump.h), (direct.w, direct.h));
        assert!(from_dump.rgba == direct.rgba, "the dump's PNG differs from the scene's render");
    }
}
