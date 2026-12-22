//! What the preview reads from the local ARK install: the cooked fonts the game draws its text
//! with, and dino portraits standing in for the game's preview render target. Without the game
//! files (CI), text falls back to system fonts and portraits are simply absent.

use crate::draw_cmd::TextStyle;
use ark_mesh_preview::content::Content;
use ark_mesh_preview::ui::Font;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use ui_raster::{Blend, Canvas, Image, Tri};

thread_local! {
    static PORTRAITS: RefCell<HashMap<usize, Rc<Image>>> = RefCell::new(HashMap::new());
}

/// Binds `image` to `TextureRef::InspectRenderTarget { native_res: key }` for renders on this thread.
pub fn set_portrait(key: usize, image: Image) {
    PORTRAITS.with_borrow_mut(|p| p.insert(key, Rc::new(image)));
}

pub fn portraits() -> HashMap<usize, Rc<Image>> {
    PORTRAITS.with_borrow(Clone::clone)
}

/// ARK's three UI fonts.
pub struct CookedFonts {
    header: Font,
    semibold: Font,
    regular: Font,
}

impl CookedFonts {
    pub fn load() -> Option<Self> {
        let content = Content::find().ok()?;
        let font = |name: &str| Font::read(&content, &format!("/Game/PrimalEarth/UI/fonts/{name}")).map_err(|e| eprintln!("preview: {e}")).ok();
        Some(Self { header: font("GoBoldRegular30")?, semibold: font("OpenSansSemiBold30-em34")?, regular: font("OpenSansRegular30-em34")? })
    }

    fn for_style(&self, style: TextStyle) -> &Font {
        match style {
            TextStyle::HeaderGoBold => &self.header,
            TextStyle::UiSemiBold | TextStyle::StatValue => &self.semibold,
            TextStyle::HudShadowed => &self.regular,
        }
    }

    /// Draws one line the way `UCanvas::DrawText` does: one atlas rectangle per character, at
    /// `scale` times its cooked size, with ARK's one-pixel black drop shadow.
    pub fn draw(&self, c: &mut Canvas, style: TextStyle, text: &str, scale: f32, x: f32, y: f32, rgba: [f32; 4], align_x: f32, center_y: bool, shadow: bool) {
        let font = self.for_style(style);
        let x = x - font.width(text) * scale * align_x;
        let y = y - if center_y { font.height * scale * 0.5 } else { 0.0 };
        let (tw, th) = font.size;
        let passes: &[(f32, [f32; 4])] = if shadow { &[(1.0, [0.0, 0.0, 0.0, rgba[3] * 0.85]), (0.0, rgba)] } else { &[(0.0, rgba)] };
        for &(d, color) in passes {
            let mut caret = x + d;
            for ch in text.chars() {
                let g = font.glyph(ch);
                let (x0, y0) = (caret, y + d + g.top as f32 * scale);
                let (x1, y1) = (x0 + g.w as f32 * scale, y0 + g.h as f32 * scale);
                let (u0, v0) = (g.u as f32 / tw, g.v as f32 / th);
                let (u1, v1) = ((g.u + g.w) as f32 / tw, (g.v + g.h) as f32 / th);
                for (pos, uv) in [([[x0, y0], [x1, y0], [x1, y1]], [[u0, v0], [u1, v0], [u1, v1]]), ([[x0, y0], [x1, y1], [x0, y1]], [[u0, v0], [u1, v1], [u0, v1]])] {
                    c.tri(&Tri { pos, uv, col: [color; 3] }, Some(&font.page), Blend::Translucent);
                }
                caret += (g.w as f32 + font.kerning) * scale;
            }
        }
    }
}
