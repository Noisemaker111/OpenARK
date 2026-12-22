//! ARK's own UI art and lettering: any `Texture2D` as an image, and the cooked offline fonts
//! (a glyph atlas plus one rectangle per code point) the game draws all its text with.

use crate::content::Content;
use crate::package::{Reader, Value};
use crate::texture::{Format, Texture};
use ui_raster::Image;

/// The largest mip of a `/Game/...` texture as straight RGBA.
pub fn image(content: &Content, game_path: &str) -> Result<Image, String> {
    let texture = Texture::read(&*content.package(game_path)?, 8192)?;
    let level = &texture.levels[0];
    let mut rgba: Vec<u8> = level.rgba.iter().flatten().copied().collect();
    // A single-channel texture is coverage: white, with the channel as alpha.
    if texture.format == Format::G8 {
        for p in rgba.chunks_exact_mut(4) {
            (p[3], p[0], p[1], p[2]) = (p[0], 255, 255, 255);
        }
    }
    Ok(Image { w: level.w as u32, h: level.h as u32, rgba })
}

/// How much finer than the cooked page the coverage page is cut.
const SHARPEN: u32 = 4;

/// ARK's fonts are signed distance fields: alpha 128 is the letter's edge, and the value ramps away
/// from it, which the game's font shader thresholds per screen pixel. Threshold it once here, on a
/// finer grid, so plain bilinear sampling draws the same edges.
fn coverage(field: &Image) -> Image {
    let (w, h) = (field.w * SHARPEN, field.h * SHARPEN);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let v = field.sample((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32)[3];
            let a = ((v - 0.5) / 0.05 + 0.5).clamp(0.0, 1.0);
            rgba.extend_from_slice(&[255, 255, 255, (a * 255.0 + 0.5) as u8]);
        }
    }
    Image { w, h, rgba }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Glyph {
    /// Rectangle on the atlas, in pixels.
    pub u: u32,
    pub v: u32,
    pub w: u32,
    pub h: u32,
    /// Distance from the top of the line to the top of the glyph.
    pub top: i32,
}

pub struct Font {
    /// Coverage (white, alpha = how much of the pixel the letter covers). Its pixels may be finer
    /// than the glyph rectangles' units: divide those by `size`, never by the page's own.
    pub page: Image,
    pub size: (f32, f32),
    pub glyphs: Vec<Glyph>,
    /// The tallest glyph's bottom edge: what the game centres a line of text by.
    pub height: f32,
    pub kerning: f32,
}

impl Font {
    pub fn read(content: &Content, game_path: &str) -> Result<Self, String> {
        let pkg = content.package(game_path)?;
        let export = pkg.export_of_class("Font").ok_or_else(|| format!("{game_path}: not a Font"))?;
        let (props, _) = pkg.properties(export)?;
        let Some(Value::Raw(count, raw)) = props.get("Characters") else {
            return Err(format!("{game_path}: no character table"));
        };
        let mut r = Reader::new(raw, 0);
        let mut glyphs = Vec::with_capacity(*count);
        for _ in 0..*count {
            let (u, v, w, h) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
            r.skip(1)?; // atlas page
            glyphs.push(Glyph { u, v, w, h, top: r.i32()? });
        }
        let height = glyphs.iter().map(|g| g.top + g.h as i32).max().unwrap_or(0) as f32;
        let kerning = props.float("Kerning").unwrap_or(0.0);
        let cooked = image(content, game_path)?;
        let size = (cooked.w as f32, cooked.h as f32);
        let distance_field = matches!(props.get("ImportOptions"), Some(Value::Struct(o)) if matches!(o.get("bUseDistanceFieldAlpha"), Some(Value::Bool(true))));
        let page = if distance_field { coverage(&cooked) } else { cooked };
        Ok(Self { page, size, glyphs, height, kerning })
    }

    /// The glyph for `c`, or `?` for a character the atlas lacks.
    pub fn glyph(&self, c: char) -> Glyph {
        let find = |c: char| self.glyphs.get(c as usize).copied().filter(|g| g.w > 0);
        find(c).or_else(|| find(if c == '—' || c == '–' { '-' } else { '?' })).unwrap_or_default()
    }

    /// Width of `text` in atlas pixels.
    pub fn width(&self, text: &str) -> f32 {
        text.chars().map(|c| self.glyph(c).w as f32 + self.kerning).sum()
    }
}
