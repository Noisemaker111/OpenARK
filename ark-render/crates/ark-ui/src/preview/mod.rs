//! Renders a `DrawList` to a PNG without ARK: `lower` gives the exact triangle runs the game
//! submits to `FCanvas`, and `ui-raster` fills them on the CPU with ARK's own cooked UI textures
//! (decoded from the local game files by `openark mod ui`) and a system TTF for text.
//!
//! What matches the game: every shape, position, colour, texture, UV, 9-slice and blend mode, since
//! they come from the same lowering. What does not: glyphs (ARK draws cooked bitmap fonts; this
//! uses Bahnschrift/Segoe UI, so text width differs a little), item icons and map tiles (not
//! decoded here), and the world behind the UI (a flat backdrop or `--backdrop <png>`).

pub mod scenes;

use crate::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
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
        Self { loaded }
    }

    pub fn count(&self) -> usize {
        self.loaded.len()
    }

    fn get(&self, tex: TextureRef) -> Option<&Image> {
        self.loaded.get(&tex.ark_tex()?)
    }
}

/// System fonts standing in for ARK's cooked `GoBold` (headers) and `OpenSans` (everything else).
pub struct Fonts {
    header: Option<FontVec>,
    semibold: Option<FontVec>,
    regular: Option<FontVec>,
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
        }
    }

    pub fn available(&self) -> bool {
        self.regular.is_some()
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
    }
}

/// Renders `list` at its clip size, 2x supersampled, over `backdrop` (scaled to fit) or a dark
/// ARK-teal gradient.
pub fn render(list: &DrawList, tex: &Textures, fonts: &Fonts, backdrop: Option<&Image>) -> Image {
    let mut c = Canvas::new(list.clip_x as u32, list.clip_y as u32, 2, backdrop, [0.02, 0.07, 0.09], [0.05, 0.12, 0.14]);
    for item in lower(list, |t| matches!(t, TextureRef::White) || tex.get(t).is_some()) {
        match item {
            Lowered::Tris { tex: t, blend: b, tris } => {
                let img = tex.get(t);
                for u in &tris {
                    let tri = Tri { pos: [u.v0_pos, u.v1_pos, u.v2_pos], uv: [u.v0_uv, u.v1_uv, u.v2_uv], col: [u.v0_color, u.v1_color, u.v2_color] };
                    c.tri(&tri, img, blend(b));
                }
            }
            Lowered::Text { x, y, text, font: _, style, scale, color, align, center_y } => {
                let Some(f) = fonts.for_style(style) else { continue };
                let px = COOKED_FONT_PX * scale * style.ue4_font_scalar();
                let rgba = color.to_linear();
                match align {
                    TextAlign::Left => c.text(f, px, x, y, text, rgba, false, center_y),
                    TextAlign::Center => c.text(f, px, x, y, text, rgba, true, center_y),
                    TextAlign::Right => c.text(f, px, x - text_width(f, px, text), y, text, rgba, false, center_y),
                }
            }
        }
    }
    c.finish()
}
