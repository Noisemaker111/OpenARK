//! Cooked `UTexture2D` pixels: the block formats ARK ships, a mip chain, and bilinear sampling.

use crate::package::{Package, Reader};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Dxt1,
    Dxt5,
    Bc5,
    Bgra8,
    G8,
}

pub struct Level {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<[u8; 4]>,
}

pub struct Texture {
    pub format: Format,
    /// Largest first.
    pub levels: Vec<Level>,
}

impl Texture {
    /// The mip chain, starting at the first level no wider or taller than `max`.
    pub fn read(pkg: &Package, max: usize) -> Result<Self, String> {
        // `FTexturePlatformData` names its format as a string just before the mips; that string,
        // past the property streams, is the dependable anchor.
        let from = pkg.exports.iter().map(|e| e.offset).min().unwrap_or(0).max(4);
        let mut error = "not a Texture2D".to_owned();
        for (i, w) in pkg.data.get(from..).unwrap_or_default().windows(3).enumerate() {
            if w == b"PF_" {
                match Self::read_at(pkg, from + i - 4, max) {
                    Ok(t) => return Ok(t),
                    Err(e) => error = e,
                }
            }
        }
        Err(error)
    }

    fn read_at(pkg: &Package, at: usize, max: usize) -> Result<Self, String> {
        let mut r = Reader::new(&pkg.data, at);
        let format = match r.fstring()?.as_str() {
            "PF_DXT1" => Format::Dxt1,
            "PF_DXT5" => Format::Dxt5,
            "PF_BC5" => Format::Bc5,
            "PF_B8G8R8A8" => Format::Bgra8,
            "PF_G8" => Format::G8,
            f => return Err(format!("pixel format {f} is not decoded")),
        };
        r.skip(4)?; // first mip
        let mips = r.count(24)?;
        if mips == 0 || mips > 20 {
            return Err(format!("{mips} mips"));
        }
        let mut levels = Vec::new();
        for _ in 0..mips {
            r.skip(4)?; // cooked
            let flags = r.u32()?;
            r.skip(4)?; // element count
            let size = r.i32()? as usize;
            let offset = r.i64()?;
            let data = if flags & 0x40 != 0 {
                r.bytes(size)?
            } else {
                let start = pkg.bulk_start.checked_add_signed(offset as isize).ok_or("mip before the file")?;
                Reader::new(&pkg.data, start).bytes(size)?
            };
            let (w, h) = (r.i32()? as usize, r.i32()? as usize);
            if w == 0 || h == 0 || w > 16384 || h > 16384 {
                return Err(format!("mip {w}x{h}"));
            }
            if w <= max && h <= max {
                levels.push(Level { w, h, rgba: decode(format, data, w, h) });
            }
        }
        if levels.is_empty() {
            return Err("no mip small enough".into());
        }
        Ok(Self { format, levels })
    }

    /// Bilinear sample with wrapping UVs at mip `level`, as stored values 0..1.
    pub fn sample(&self, u: f32, v: f32, level: usize) -> [f32; 4] {
        let l = &self.levels[level.min(self.levels.len() - 1)];
        let (x, y) = ((u - u.floor()) * l.w as f32 - 0.5, (v - v.floor()) * l.h as f32 - 0.5);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let wrap = |i: f32, n: usize| (i.floor() as isize).rem_euclid(n as isize) as usize;
        let (x0, y0) = (wrap(x, l.w), wrap(y, l.h));
        let (x1, y1) = ((x0 + 1) % l.w, (y0 + 1) % l.h);
        let (a, b, c, d) = (l.rgba[y0 * l.w + x0], l.rgba[y0 * l.w + x1], l.rgba[y1 * l.w + x0], l.rgba[y1 * l.w + x1]);
        std::array::from_fn(|k| {
            let top = f32::from(a[k]) + (f32::from(b[k]) - f32::from(a[k])) * fx;
            let bottom = f32::from(c[k]) + (f32::from(d[k]) - f32::from(c[k])) * fx;
            (top + (bottom - top) * fy) / 255.0
        })
    }
}

fn rgb565(c: u16) -> [u32; 3] {
    let (r, g, b) = (u32::from(c >> 11), u32::from((c >> 5) & 63), u32::from(c & 31));
    [(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]
}

/// The 16 colours of a BC1 block; `opaque` forces four-colour mode (DXT5's colour half).
fn color_block(block: &[u8], opaque: bool) -> [[u8; 4]; 16] {
    let (c0, c1) = (u16::from_le_bytes([block[0], block[1]]), u16::from_le_bytes([block[2], block[3]]));
    let (a, b) = (rgb565(c0), rgb565(c1));
    let mix = |wa: u32, wb: u32| -> [u8; 4] {
        let d = wa + wb;
        [((a[0] * wa + b[0] * wb) / d) as u8, ((a[1] * wa + b[1] * wb) / d) as u8, ((a[2] * wa + b[2] * wb) / d) as u8, 255]
    };
    let palette = if c0 > c1 || opaque {
        [mix(1, 0), mix(0, 1), mix(2, 1), mix(1, 2)]
    } else {
        [mix(1, 0), mix(0, 1), mix(1, 1), [0, 0, 0, 0]]
    };
    let bits = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    std::array::from_fn(|i| palette[(bits >> (2 * i) & 3) as usize])
}

/// The 16 values of a BC4 block (DXT5 alpha, BC5 channels).
fn value_block(block: &[u8]) -> [u8; 16] {
    let (a, b) = (u32::from(block[0]), u32::from(block[1]));
    let mut p = [a as u8, b as u8, 0, 0, 0, 0, 0, 255];
    if a > b {
        for i in 1..=6 {
            p[i as usize + 1] = (((7 - i) * a + i * b) / 7) as u8;
        }
    } else {
        for i in 1..=4 {
            p[i as usize + 1] = (((5 - i) * a + i * b) / 5) as u8;
        }
    }
    let bits = block[2..8].iter().rev().fold(0u64, |acc, &v| acc << 8 | u64::from(v));
    std::array::from_fn(|i| p[(bits >> (3 * i) & 7) as usize])
}

pub fn decode(format: Format, data: &[u8], w: usize, h: usize) -> Vec<[u8; 4]> {
    let mut out = vec![[0, 0, 0, 255]; w * h];
    match format {
        Format::Bgra8 => {
            for (o, p) in out.iter_mut().zip(data.chunks_exact(4)) {
                *o = [p[2], p[1], p[0], p[3]];
            }
        }
        Format::G8 => {
            for (o, &p) in out.iter_mut().zip(data) {
                *o = [p, p, p, 255];
            }
        }
        Format::Dxt1 | Format::Dxt5 | Format::Bc5 => {
            let size = if format == Format::Dxt1 { 8 } else { 16 };
            let across = w.div_ceil(4);
            for (i, block) in data.chunks_exact(size).take(across * h.div_ceil(4)).enumerate() {
                let texels = match format {
                    Format::Dxt1 => color_block(block, false),
                    Format::Dxt5 => {
                        let mut c = color_block(&block[8..], true);
                        for (t, a) in c.iter_mut().zip(value_block(block)) {
                            t[3] = a;
                        }
                        c
                    }
                    _ => {
                        let (x, y) = (value_block(block), value_block(&block[8..]));
                        std::array::from_fn(|k| [x[k], y[k], 255, 255])
                    }
                };
                for (k, t) in texels.iter().enumerate() {
                    let (x, y) = (i % across * 4 + k % 4, i / across * 4 + k / 4);
                    if x < w && y < h {
                        out[y * w + x] = *t;
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_solid_dxt1_block_and_a_bc5_block_decode() {
        // c0 = pure red, c1 = 0, every index 0.
        let px = decode(Format::Dxt1, &[0x00, 0xf8, 0, 0, 0, 0, 0, 0], 4, 4);
        assert!(px.iter().all(|&p| p == [255, 0, 0, 255]));
        let px = decode(Format::Bc5, &[10, 10, 0, 0, 0, 0, 0, 0, 200, 200, 0, 0, 0, 0, 0, 0], 4, 4);
        assert!(px.iter().all(|&p| p == [10, 200, 255, 255]));
    }
}
