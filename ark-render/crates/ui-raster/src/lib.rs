//! A small CPU rasterizer for UI previews: straight-alpha RGBA images with PNG I/O, triangles with
//! per-vertex colour and an optional bilinear-sampled texture, translucent/additive/opaque blending,
//! TTF text with a one-pixel drop shadow, and 2x supersampling. Generic on purpose: `ark-ui`
//! maps its lowered `DrawList` onto this, so this crate never rebuilds when UI code changes.

pub use ab_glyph::FontVec;
use ab_glyph::{Font, PxScale, ScaleFont, point};
use std::path::Path;

/// Straight-alpha RGBA8 image.
#[derive(Clone, Debug)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn read_png(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut dec = png::Decoder::new(std::io::BufReader::new(file));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = dec.read_info().map_err(|e| format!("{}: {e}", path.display()))?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or("png too large")?];
        let info = reader.next_frame(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
        let px = (info.width * info.height) as usize;
        let rgba = match info.color_type {
            png::ColorType::Rgba => buf[..px * 4].to_vec(),
            png::ColorType::Rgb => buf[..px * 3].chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
            png::ColorType::GrayscaleAlpha => buf[..px * 2].chunks(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
            png::ColorType::Grayscale => buf[..px].iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return Err(format!("{}: indexed PNG not expanded", path.display())),
        };
        Ok(Self { w: info.width, h: info.height, rgba })
    }

    pub fn write_png(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), self.w, self.h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        w.write_image_data(&self.rgba).map_err(|e| e.to_string())
    }

    /// Bilinear sample at normalized `(u, v)` (clamped), as straight RGBA 0..1.
    pub fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let x = (u.clamp(0.0, 1.0) * self.w as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
        let y = (v.clamp(0.0, 1.0) * self.h as f32 - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x as u32, y as u32);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let px = |xx: u32, yy: u32| {
            let i = ((yy * self.w + xx) * 4) as usize;
            [self.rgba[i] as f32, self.rgba[i + 1] as f32, self.rgba[i + 2] as f32, self.rgba[i + 3] as f32]
        };
        let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        let mut out = [0.0; 4];
        for k in 0..4 {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bot = c[k] + (d[k] - c[k]) * fx;
            out[k] = (top + (bot - top) * fy) / 255.0;
        }
        out
    }
}

/// First font that loads from `dirs` x `names`.
pub fn load_font(dirs: &[&Path], names: &[&str]) -> Option<FontVec> {
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find_map(|p| std::fs::read(p).ok().and_then(|b| FontVec::try_from_vec(b).ok()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    /// `dst = src`
    Opaque,
    /// `dst = src * a + dst * (1 - a)`
    Translucent,
    /// `dst = dst + src * a`
    Additive,
    /// `dst = dst * src`, alpha ignored
    Multiply,
}

/// One triangle: screen positions, UVs and straight RGBA vertex colours (0..1).
#[derive(Clone, Copy, Debug)]
pub struct Tri {
    pub pos: [[f32; 2]; 3],
    pub uv: [[f32; 2]; 3],
    pub col: [[f32; 4]; 3],
}

/// An RGB (or RGBA when created via `new_transparent`) float canvas of `w` x `h` output pixels,
/// drawn at `ss`x and box-filtered down.
pub struct Canvas {
    out_w: u32,
    out_h: u32,
    w: u32,
    h: u32,
    ss: u32,
    px: Vec<[f32; 3]>,
    alpha: Vec<f32>,
}

impl Canvas {
    /// Filled with `backdrop` scaled to fit, or a dark vertical gradient from `top` to `bottom`.
    pub fn new(out_w: u32, out_h: u32, ss: u32, backdrop: Option<&Image>, top: [f32; 3], bottom: [f32; 3]) -> Self {
        let ss = ss.max(1);
        let (w, h) = (out_w.max(1) * ss, out_h.max(1) * ss);
        let mut px = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let t = y as f32 / h as f32;
            let grad = [top[0] + (bottom[0] - top[0]) * t, top[1] + (bottom[1] - top[1]) * t, top[2] + (bottom[2] - top[2]) * t];
            for x in 0..w {
                px.push(match backdrop {
                    Some(b) => {
                        let s = b.sample((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                        [s[0], s[1], s[2]]
                    }
                    None => grad,
                });
            }
        }
        Self { out_w: out_w.max(1), out_h: out_h.max(1), w, h, ss, px, alpha: Vec::new() }
    }

    /// Empty transparent canvas (`rgba = [0, 0, 0, 0]`) for compositing runes or UI over 3D scenes.
    pub fn new_transparent(out_w: u32, out_h: u32, ss: u32) -> Self {
        let ss = ss.max(1);
        let (w, h) = (out_w.max(1) * ss, out_h.max(1) * ss);
        let n = (w * h) as usize;
        Self { out_w: out_w.max(1), out_h: out_h.max(1), w, h, ss, px: vec![[0.0; 3]; n], alpha: vec![0.0; n] }
    }

    fn blend(&mut self, x: u32, y: u32, src: [f32; 4], blend: Blend) {
        let idx = (y * self.w + x) as usize;
        let a = src[3].clamp(0.0, 1.0);
        if self.alpha.is_empty() {
            let d = &mut self.px[idx];
            for k in 0..3 {
                d[k] = match blend {
                    Blend::Opaque => src[k],
                    Blend::Translucent => src[k] * a + d[k] * (1.0 - a),
                    Blend::Additive => (d[k] + src[k] * a).min(1.0),
                    Blend::Multiply => d[k] * src[k],
                };
            }
            return;
        }
        let d = &mut self.px[idx];
        let da = self.alpha[idx];
        match blend {
            Blend::Opaque => {
                for k in 0..3 { d[k] = src[k]; }
                self.alpha[idx] = a;
            }
            Blend::Multiply => {
                for k in 0..3 { d[k] *= src[k]; }
            }
            Blend::Translucent => {
                let out_a = a + da * (1.0 - a);
                if out_a > 1e-6 {
                    for k in 0..3 {
                        d[k] = (src[k] * a + d[k] * da * (1.0 - a)) / out_a;
                    }
                }
                self.alpha[idx] = out_a;
            }
            Blend::Additive => {
                // Keep additive contribution in straight alpha so `finish()` averages cleanly.
                let add_a = (a * src[0].max(src[1]).max(src[2])).clamp(0.0, 1.0);
                let out_a = (da + add_a).clamp(0.0, 1.0);
                if out_a > 1e-6 {
                    for k in 0..3 {
                        d[k] = ((d[k] * da + src[k] * a) / out_a).clamp(0.0, 1.0);
                    }
                }
                self.alpha[idx] = out_a;
            }
        }
    }

    /// Composites an RGBA `img` onto the canvas at logical rectangle `(x, y, w, h)` using translucent alpha blending.
    /// Used by `ark-ui::preview` to composite offline 3D dino/model renders (`ark-mesh-preview`) directly into HUD scenes.
    pub fn blit_image(&mut self, img: &Image, x: f32, y: f32, w: f32, h: f32) {
        if img.w == 0 || img.h == 0 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let s = self.ss as f32;
        let x0 = (x * s).floor().max(0.0) as u32;
        let y0 = (y * s).floor().max(0.0) as u32;
        let x1 = ((x + w) * s).ceil().min(self.w as f32).max(0.0) as u32;
        let y1 = ((y + h) * s).ceil().min(self.h as f32).max(0.0) as u32;
        let inv_w = 1.0 / (w * s);
        let inv_h = 1.0 / (h * s);
        let ox = x * s;
        let oy = y * s;
        for py in y0..y1 {
            let v = ((py as f32 + 0.5) - oy) * inv_h;
            for px in x0..x1 {
                let u = ((px as f32 + 0.5) - ox) * inv_w;
                let sample = img.sample(u, v);
                if sample[3] > 0.0 {
                    self.blend(px, py, sample, Blend::Translucent);
                }
            }
        }
    }

    /// Fills `t` (either winding), modulating vertex colour by `tex` when given.
    pub fn tri(&mut self, t: &Tri, tex: Option<&Image>, blend: Blend) {
        let s = self.ss as f32;
        let p = t.pos.map(|q| [q[0] * s, q[1] * s]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if !area.is_finite() || area.abs() < 1e-6 {
            return;
        }
        let min_x = p.iter().map(|q| q[0]).fold(f32::INFINITY, f32::min).floor().max(0.0) as u32;
        let min_y = p.iter().map(|q| q[1]).fold(f32::INFINITY, f32::min).floor().max(0.0) as u32;
        let max_x = (p.iter().map(|q| q[0]).fold(f32::NEG_INFINITY, f32::max).ceil() as i64).min(self.w as i64 - 1);
        let max_y = (p.iter().map(|q| q[1]).fold(f32::NEG_INFINITY, f32::max).ceil() as i64).min(self.h as i64 - 1);
        if max_x < min_x as i64 || max_y < min_y as i64 {
            return;
        }
        for y in min_y..=max_y as u32 {
            for x in min_x..=max_x as u32 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((p[1][0] - fx) * (p[2][1] - fy) - (p[2][0] - fx) * (p[1][1] - fy)) / area;
                let w1 = ((p[2][0] - fx) * (p[0][1] - fy) - (p[0][0] - fx) * (p[2][1] - fy)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let mut c: [f32; 4] = std::array::from_fn(|k| t.col[0][k] * w0 + t.col[1][k] * w1 + t.col[2][k] * w2);
                if let Some(img) = tex {
                    let u = t.uv[0][0] * w0 + t.uv[1][0] * w1 + t.uv[2][0] * w2;
                    let v = t.uv[0][1] * w0 + t.uv[1][1] * w1 + t.uv[2][1] * w2;
                    for (ck, sk) in c.iter_mut().zip(img.sample(u, v)) {
                        *ck *= sk;
                    }
                }
                self.blend(x, y, c, blend);
            }
        }
    }

    /// Draws `text` at `px` pixels tall with its top-left at `(x, y)`, or centred on it per axis,
    /// with a dark copy one pixel down-right first when `shadow` (UE's `FFontRenderInfo` shadow).
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, font: &FontVec, px: f32, x: f32, y: f32, text: &str, rgba: [f32; 4], center_x: bool, center_y: bool, shadow: bool) {
        let s = self.ss as f32;
        let scaled = font.as_scaled(PxScale::from(px * s));
        let width = text_width(font, px * s, text);
        let height = scaled.ascent() - scaled.descent();
        let x0 = x * s - if center_x { width * 0.5 } else { 0.0 };
        let top = y * s - if center_y { height * 0.5 } else { 0.0 };
        let under = if shadow { rgba[3] * 0.85 } else { 0.0 };
        for (d, col) in [(s, [0.0, 0.0, 0.0, under]), (0.0, rgba)] {
            let mut caret = x0 + d;
            let mut prev = None;
            for ch in text.chars() {
                let id = scaled.glyph_id(ch);
                if let Some(p) = prev {
                    caret += scaled.kern(p, id);
                }
                prev = Some(id);
                let glyph = id.with_scale_and_position(scaled.scale, point(caret, top + d + scaled.ascent()));
                caret += scaled.h_advance(id);
                let Some(outline) = font.outline_glyph(glyph) else { continue };
                let b = outline.px_bounds();
                outline.draw(|gx, gy, cov| {
                    let (px_x, px_y) = (b.min.x as i64 + gx as i64, b.min.y as i64 + gy as i64);
                    if px_x >= 0 && px_y >= 0 && (px_x as u32) < self.w && (px_y as u32) < self.h {
                        self.blend(px_x as u32, px_y as u32, [col[0], col[1], col[2], col[3] * cov], Blend::Translucent);
                    }
                });
            }
        }
    }

    /// Box-filters the supersampled canvas down to the output size.
    pub fn finish(self) -> Image {
        let ss = self.ss;
        let n = (ss * ss) as f32;
        let transparent = !self.alpha.is_empty();
        let mut rgba = Vec::with_capacity((self.out_w * self.out_h * 4) as usize);
        for y in 0..self.out_h {
            for x in 0..self.out_w {
                if !transparent {
                    let mut acc = [0.0f32; 3];
                    for sy in 0..ss {
                        for sx in 0..ss {
                            let p = self.px[((y * ss + sy) * self.w + x * ss + sx) as usize];
                            for k in 0..3 {
                                acc[k] += p[k];
                            }
                        }
                    }
                    rgba.extend(acc.iter().map(|v| ((v / n).clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
                    rgba.push(255);
                } else {
                    let mut acc = [0.0f32; 3];
                    let mut acc_a = 0.0f32;
                    for sy in 0..ss {
                        for sx in 0..ss {
                            let idx = ((y * ss + sy) * self.w + x * ss + sx) as usize;
                            let a = self.alpha[idx];
                            let p = self.px[idx];
                            for k in 0..3 {
                                acc[k] += p[k] * a;
                            }
                            acc_a += a;
                        }
                    }
                    let out_a = (acc_a / n).clamp(0.0, 1.0);
                    if acc_a > 1e-6 {
                        for k in 0..3 {
                            rgba.push(((acc[k] / acc_a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                        }
                    } else {
                        rgba.extend_from_slice(&[0, 0, 0]);
                    }
                    rgba.push((out_a * 255.0 + 0.5) as u8);
                }
            }
        }
        Image { w: self.out_w, h: self.out_h, rgba }
    }
}

/// Advance width of `text` at `px` pixels tall, with kerning.
pub fn text_width(font: &FontVec, px: f32, text: &str) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    let mut w = 0.0;
    let mut prev = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            w += scaled.kern(p, id);
        }
        w += scaled.h_advance(id);
        prev = Some(id);
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 1.0]; 3];

    #[test]
    fn a_half_covering_triangle_fills_its_half_either_winding() {
        for pos in [[[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]], [[0.0, 0.0], [0.0, 10.0], [10.0, 0.0]]] {
            let mut c = Canvas::new(10, 10, 1, None, [0.0; 3], [0.0; 3]);
            c.tri(&Tri { pos, uv: [[0.0; 2]; 3], col: RED }, None, Blend::Translucent);
            let img = c.finish();
            let red = img.rgba.chunks(4).filter(|p| p[0] == 255).count();
            assert!((40..=60).contains(&red), "{red} red pixels");
            assert_eq!(&img.rgba[..4], &[255, 0, 0, 255]);
            assert_eq!(&img.rgba[(99 * 4)..(99 * 4 + 4)], &[0, 0, 0, 255]);
        }
    }

    #[test]
    fn blends_translucent_and_additive_and_modulates_textures() {
        let half = [[0.5, 0.5, 0.5, 0.5]; 3];
        let full = [[[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]], [[4.0, 0.0], [4.0, 4.0], [0.0, 4.0]]];
        let px = |blend, tex: Option<&Image>| {
            let mut c = Canvas::new(4, 4, 1, None, [0.2; 3], [0.2; 3]);
            for pos in full {
                c.tri(&Tri { pos, uv: [[0.0; 2]; 3], col: half }, tex, blend);
            }
            c.finish().rgba[0]
        };
        assert_eq!(px(Blend::Translucent, None), 89); // 0.5 * 0.5 + 0.2 * 0.5 = 0.35
        assert_eq!(px(Blend::Additive, None), 115); // 0.2 + 0.5 * 0.5 = 0.45
        assert_eq!(px(Blend::Multiply, None), 26); // 0.2 * 0.5 = 0.1, alpha ignored
        let black = Image { w: 1, h: 1, rgba: vec![0, 0, 0, 255] };
        assert_eq!(px(Blend::Translucent, Some(&black)), 26); // black at 0.5 alpha over 0.2
    }

    #[test]
    fn blit_image_composites_alpha_layer_at_logical_rect() {
        let mut c = Canvas::new(8, 8, 1, None, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]);
        let sprite = Image { w: 1, h: 1, rgba: vec![200, 100, 50, 255] };
        c.blit_image(&sprite, 2.0, 2.0, 4.0, 4.0);
        let out = c.finish();
        let px = |x: u32, y: u32| {
            let i = ((y * 8 + x) * 4) as usize;
            &out.rgba[i..i + 4]
        };
        assert_eq!(px(0, 0), &[0, 0, 0, 255]);
        assert_eq!(px(3, 3), &[200, 100, 50, 255]);
        assert_eq!(px(7, 7), &[0, 0, 0, 255]);
    }

    #[test]
    fn transparent_canvas_preserves_alpha_and_blends() {
        let mut c = Canvas::new_transparent(4, 4, 1);
        c.tri(&Tri { pos: [[0.0, 0.0], [2.0, 0.0], [0.0, 2.0]], uv: [[0.0; 2]; 3], col: [[1.0, 0.5, 0.0, 0.5]; 3] }, None, Blend::Translucent);
        let img = c.finish();
        assert_eq!(img.rgba[3], 128); // top-left pixel covered at 0.5 alpha
        assert_eq!(img.rgba[0], 255); // straight-alpha red stays full brightness
        assert_eq!(img.rgba[(3 * 4 + 3) * 4 + 3], 0); // uncovered corner stays fully transparent
    }

    #[test]
    fn png_round_trips() {
        let img = Image { w: 2, h: 1, rgba: vec![1, 2, 3, 4, 250, 251, 252, 253] };
        let p = std::env::temp_dir().join(format!("ui-raster-{}.png", std::process::id()));
        img.write_png(&p).unwrap();
        let back = Image::read_png(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!((back.w, back.h, back.rgba), (2, 1, img.rgba));
    }
}
