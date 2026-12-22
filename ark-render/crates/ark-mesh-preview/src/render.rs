//! A CPU rasterizer for posed creatures: perspective camera fitted to the body, textured and
//! normal-mapped surfaces under a sun, sky and rim light, a cast ground shadow, straight alpha out.

use crate::material::{Material, colorize};
use crate::math::{V3, add, cross, dot, mul, norm, sub};
use std::sync::Mutex;
use ui_raster::Image;

pub struct Surface<'a> {
    pub material: &'a Material,
    pub colors: [V3; 6],
}

#[derive(Clone, Copy)]
pub struct Point {
    pub pos: V3,
    pub normal: V3,
    pub tangent: V3,
    pub sign: f32,
    pub uv: [f32; 2],
}

/// Posed geometry in actor space (+X forward, +Z up).
pub struct Geometry<'a> {
    pub points: Vec<Point>,
    /// `(three point indices, surface)`.
    pub triangles: Vec<([u32; 3], usize)>,
    pub surfaces: Vec<Surface<'a>>,
}

#[derive(Clone, Copy, Debug)]
pub struct View {
    pub width: u32,
    pub height: u32,
    /// Camera direction around the dino: 0 is head-on, 90 its side.
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub fov_deg: f32,
    /// Fraction of each side left empty.
    pub margin: f32,
    /// World units across the frame's height, for drawing dinos to one scale. `None` fits.
    pub world_height: Option<f32>,
}

impl Default for View {
    fn default() -> Self {
        Self { width: 800, height: 600, yaw_deg: 55.0, pitch_deg: 6.0, fov_deg: 26.0, margin: 0.04, world_height: None }
    }
}

struct Camera {
    eye: V3,
    right: V3,
    up: V3,
    forward: V3,
    focal: f32,
    center: [f32; 2],
}

impl Camera {
    fn view_space(&self, p: V3) -> V3 {
        let d = sub(p, self.eye);
        [dot(d, self.right), dot(d, self.up), dot(d, self.forward)]
    }

    /// Screen x, y and view depth.
    fn project(&self, p: V3) -> [f32; 3] {
        let v = self.view_space(p);
        let z = v[2].max(1.0);
        [self.center[0] + v[0] / z * self.focal, self.center[1] - v[1] / z * self.focal, z]
    }

    fn fit(points: &[Point], view: &View, w: f32, h: f32) -> Self {
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for p in points {
            for k in 0..3 {
                lo[k] = lo[k].min(p.pos[k]);
                hi[k] = hi[k].max(p.pos[k]);
            }
        }
        let target = mul(add(lo, hi), 0.5);
        let radius = (dot(sub(hi, lo), sub(hi, lo)).sqrt() * 0.5).max(1.0);
        let (yaw, pitch) = (view.yaw_deg.to_radians(), view.pitch_deg.to_radians());
        let out = [pitch.cos() * yaw.cos(), pitch.cos() * yaw.sin(), pitch.sin()];
        let distance = radius / (view.fov_deg.to_radians() * 0.5).tan() * 1.1;
        let forward = mul(out, -1.0);
        // Left-handed: right = up x forward, up = forward x right.
        let right = norm(cross([0.0, 0.0, 1.0], forward));
        let up = cross(forward, right);
        let mut cam = Self { eye: add(target, mul(out, distance)), right, up, forward, focal: 1.0, center: [0.0; 2] };
        let (mut min, mut max) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in points {
            let v = cam.view_space(p.pos);
            let q = [v[0] / v[2], -v[1] / v[2]];
            for k in 0..2 {
                min[k] = min[k].min(q[k]);
                max[k] = max[k].max(q[k]);
            }
        }
        let room = 1.0 - 2.0 * view.margin;
        cam.focal = match view.world_height {
            Some(units) => h * distance / units,
            None => (w * room / (max[0] - min[0]).max(1e-6)).min(h * room / (max[1] - min[1]).max(1e-6)),
        };
        // Centred across; feet near the bottom so dinos of every shape stand on one line.
        cam.center = [w * 0.5 - (min[0] + max[0]) * 0.5 * cam.focal, h * (1.0 - view.margin) - max[1] * cam.focal];
        cam
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// A filmic curve close to UE4's default tonemapper.
fn tonemap(x: f32) -> f32 {
    ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
}

struct Lights {
    sun: V3,
    rim: V3,
}

fn shade(s: &Surface<'_>, uv: [f32; 2], mip: f32, n: V3, t: V3, sign: f32, to_eye: V3, lights: &Lights) -> Option<V3> {
    let m = s.material;
    let level = |tex: &crate::texture::Texture| {
        let base = tex.levels[0].w.max(tex.levels[0].h) as f32;
        (mip + base.log2()).max(0.0).round() as usize
    };
    let diffuse = match &m.diffuse {
        Some(d) => {
            let c = d.sample(uv[0], uv[1], level(d));
            if d.format == crate::texture::Format::Dxt5 && c[3] < 0.333 {
                return None;
            }
            [srgb_to_linear(c[0]), srgb_to_linear(c[1]), srgb_to_linear(c[2])]
        }
        None => [0.18; 3],
    };
    let albedo = match &m.mask {
        Some(mask) => {
            let k = mask.sample(uv[0], uv[1], level(mask));
            colorize(diffuse, [k[0], k[1], k[2]], &s.colors)
        }
        None => diffuse,
    };

    let mut normal = norm(n);
    if dot(normal, to_eye) < -0.2 {
        normal = mul(normal, -1.0);
    }
    if let Some(map) = &m.normal {
        let k = map.sample(uv[0], uv[1], level(map));
        let (x, y) = (k[0] * 2.0 - 1.0, k[1] * 2.0 - 1.0);
        let z = (1.0 - x * x - y * y).max(0.0).sqrt();
        let tan = norm(sub(t, mul(normal, dot(t, normal))));
        let bit = mul(cross(normal, tan), sign);
        normal = norm(add(add(mul(tan, x), mul(bit, y)), mul(normal, z)));
    }
    let (spec, rough) = match &m.surface {
        Some(l) => {
            let k = l.sample(uv[0], uv[1], level(l));
            (k[0] * 0.6, k[2].clamp(0.35, 0.95))
        }
        None => (0.25, 0.65),
    };

    let ndl = dot(normal, lights.sun).max(0.0);
    let sky = normal[2] * 0.5 + 0.5;
    let ambient: V3 = std::array::from_fn(|k| [0.20, 0.17, 0.13][k] * (1.0 - sky) + [0.55, 0.66, 0.86][k] * sky);
    let sun_color = [2.9, 2.7, 2.35];
    let half = norm(add(lights.sun, to_eye));
    let a2 = (rough * rough).powi(2);
    let ndh = dot(normal, half).max(0.0);
    let d = a2 / (std::f32::consts::PI * (ndh * ndh * (a2 - 1.0) + 1.0).powi(2)).max(1e-6);
    let fresnel = 0.04 + 0.96 * (1.0 - dot(to_eye, half).max(0.0)).powi(5);
    let highlight = d * fresnel * ndl * spec * 0.8;
    let edge = (1.0 - dot(normal, to_eye).max(0.0)).powi(3) * dot(normal, lights.rim).max(0.0);
    Some(std::array::from_fn(|k| albedo[k] * (ambient[k] * 0.85 + sun_color[k] * ndl) + sun_color[k] * highlight + [0.5, 0.62, 0.85][k] * edge * 0.9))
}

#[derive(Clone, Copy)]
struct Screen {
    xy: [f32; 2],
    inv_z: f32,
}

fn edge(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Runs `pixel(x, y, barycentric)` for every pixel centre of the triangle within rows `y0..y1`.
fn cover(p: [[f32; 2]; 3], width: usize, y0: usize, y1: usize, mut pixel: impl FnMut(usize, usize, [f32; 3])) {
    let area = edge(p[0], p[1], p[2]);
    if !area.is_finite() || area.abs() < 1e-8 {
        return;
    }
    let min = |k: usize| p.iter().map(|q| q[k]).fold(f32::MAX, f32::min);
    let max = |k: usize| p.iter().map(|q| q[k]).fold(f32::MIN, f32::max);
    let xs = (min(0).floor().max(0.0) as usize, (max(0).ceil().max(0.0) as usize).min(width));
    let ys = ((min(1).floor().max(0.0) as usize).max(y0), (max(1).ceil().max(0.0) as usize).min(y1));
    for y in ys.0..ys.1 {
        for x in xs.0..xs.1 {
            let q = [x as f32 + 0.5, y as f32 + 0.5];
            let w = [edge(p[1], p[2], q) / area, edge(p[2], p[0], q) / area, edge(p[0], p[1], q) / area];
            if w.iter().all(|&v| v >= 0.0) {
                pixel(x, y, w);
            }
        }
    }
}

const SUPERSAMPLE: usize = 2;
const BAND: usize = 24;

/// The dino on a transparent background, with its shadow on the ground.
pub fn render(geo: &Geometry<'_>, view: &View) -> Image {
    let (out_w, out_h) = (view.width.max(1) as usize, view.height.max(1) as usize);
    let (w, h) = (out_w * SUPERSAMPLE, out_h * SUPERSAMPLE);
    let cam = Camera::fit(&geo.points, view, w as f32, h as f32);
    let screen: Vec<Screen> = geo
        .points
        .iter()
        .map(|p| {
            let s = cam.project(p.pos);
            Screen { xy: [s[0], s[1]], inv_z: 1.0 / s[2] }
        })
        .collect();
    // Lights ride with the camera so every dino is lit from the same side of the page.
    let along = |r: f32, u: f32, f: f32| norm(add(add(mul(cam.right, r), mul([0.0, 0.0, 1.0], u)), mul(cam.forward, f)));
    let lights = Lights { sun: along(-0.55, 0.75, -0.5), rim: along(0.75, 0.4, 0.55) };

    let shadow = shadow_mask(geo, &cam, lights.sun, out_w, out_h);

    let mut bins: Vec<Vec<usize>> = vec![Vec::new(); h.div_ceil(BAND)];
    for (i, (t, _)) in geo.triangles.iter().enumerate() {
        let ys = t.map(|v| screen[v as usize].xy[1]);
        let lo = ys.iter().copied().fold(f32::MAX, f32::min).floor().max(0.0) as usize / BAND;
        let hi = (ys.iter().copied().fold(f32::MIN, f32::max).ceil().max(0.0) as usize / BAND).min(bins.len() - 1);
        for bin in bins.iter_mut().take(hi + 1).skip(lo) {
            bin.push(i);
        }
    }

    // Linear HDR colour and depth per subsample; alpha 0 where nothing was drawn.
    let mut frame: Vec<[f32; 4]> = vec![[0.0; 4]; w * h];
    let work = Mutex::new(frame.chunks_mut(w * BAND).enumerate());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut depth = vec![0.0f32; w * BAND];
                loop {
                    let Some((band, pixels)) = work.lock().ok().and_then(|mut it| it.next()) else { break };
                    depth.fill(0.0);
                    let y0 = band * BAND;
                    for &i in &bins[band] {
                        let (t, surface) = geo.triangles[i];
                        let [a, b, c] = t.map(|v| v as usize);
                        let (pa, pb, pc) = (&geo.points[a], &geo.points[b], &geo.points[c]);
                        let s = [screen[a], screen[b], screen[c]];
                        let area = edge(s[0].xy, s[1].xy, s[2].xy).abs().max(1e-6);
                        let uv_area = ((pb.uv[0] - pa.uv[0]) * (pc.uv[1] - pa.uv[1]) - (pb.uv[1] - pa.uv[1]) * (pc.uv[0] - pa.uv[0])).abs();
                        // log2 of texture widths per screen pixel; each texture adds its own size.
                        let mip = 0.5 * (uv_area / area).max(1e-12).log2();
                        cover([s[0].xy, s[1].xy, s[2].xy], w, y0, y0 + pixels.len() / w, |x, y, bary| {
                            let inv_z = bary[0] * s[0].inv_z + bary[1] * s[1].inv_z + bary[2] * s[2].inv_z;
                            let at = (y - y0) * w + x;
                            if inv_z <= depth[at] {
                                return;
                            }
                            let k = [bary[0] * s[0].inv_z / inv_z, bary[1] * s[1].inv_z / inv_z, bary[2] * s[2].inv_z / inv_z];
                            let mix3 = |f: fn(&Point) -> V3| add(add(mul(f(pa), k[0]), mul(f(pb), k[1])), mul(f(pc), k[2]));
                            let pos = mix3(|p| p.pos);
                            let uv = [
                                k[0] * pa.uv[0] + k[1] * pb.uv[0] + k[2] * pc.uv[0],
                                k[0] * pa.uv[1] + k[1] * pb.uv[1] + k[2] * pc.uv[1],
                            ];
                            let to_eye = norm(sub(cam.eye, pos));
                            let color = shade(&geo.surfaces[surface], uv, mip, mix3(|p| p.normal), mix3(|p| p.tangent), pa.sign, to_eye, &lights);
                            if let Some(c) = color {
                                depth[at] = inv_z;
                                pixels[at] = [c[0], c[1], c[2], 1.0];
                            }
                        });
                    }
                }
            });
        }
    });

    let mut rgba = Vec::with_capacity(out_w * out_h * 4);
    for y in 0..out_h {
        for x in 0..out_w {
            let mut color = [0.0f32; 3];
            let mut covered = 0.0f32;
            for sy in 0..SUPERSAMPLE {
                for sx in 0..SUPERSAMPLE {
                    let p = frame[(y * SUPERSAMPLE + sy) * w + x * SUPERSAMPLE + sx];
                    if p[3] > 0.0 {
                        // Averaged after tonemapping, so bright edges do not alias.
                        for k in 0..3 {
                            color[k] += linear_to_srgb(tonemap(p[k]));
                        }
                        covered += 1.0;
                    }
                }
            }
            let body = covered / (SUPERSAMPLE * SUPERSAMPLE) as f32;
            let cast = shadow[y * out_w + x] * 0.55;
            let alpha = body + cast * (1.0 - body);
            for k in 0..3 {
                let straight = if alpha > 0.0 { color[k] / covered.max(1.0) * body / alpha } else { 0.0 };
                rgba.push((straight.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
            rgba.push((alpha * 255.0 + 0.5) as u8);
        }
    }
    Image { w: out_w as u32, h: out_h as u32, rgba }
}

/// The body flattened onto the ground along the sun, softened.
fn shadow_mask(geo: &Geometry<'_>, cam: &Camera, sun: V3, w: usize, h: usize) -> Vec<f32> {
    let ground = geo.points.iter().map(|p| p.pos[2]).fold(f32::MAX, f32::min);
    // Steeper than the key light, so the shadow stays under the body.
    let dir = norm([sun[0] * 0.5, sun[1] * 0.5, 1.0]);
    let flat: Vec<[f32; 2]> = geo
        .points
        .iter()
        .map(|p| {
            let drop = (p.pos[2] - ground) / dir[2];
            let s = cam.project(sub(p.pos, mul(dir, drop)));
            [s[0] / SUPERSAMPLE as f32, s[1] / SUPERSAMPLE as f32]
        })
        .collect();
    let mut mask = vec![0.0f32; w * h];
    for (t, _) in &geo.triangles {
        cover(t.map(|v| flat[v as usize]), w, 0, h, |x, y, _| mask[y * w + x] = 1.0);
    }
    let radius = (h / 60).max(2);
    for _ in 0..3 {
        blur(&mut mask, w, h, radius);
    }
    mask
}

/// A separable box blur.
fn blur(img: &mut [f32], w: usize, h: usize, r: usize) {
    let mut line = vec![0.0f32; w.max(h)];
    let mut pass = |img: &mut [f32], start: usize, step: usize, len: usize| {
        for (i, v) in line.iter_mut().take(len).enumerate() {
            *v = img[start + i * step];
        }
        let mut sum: f32 = line.iter().take(len.min(r + 1)).sum();
        for i in 0..len {
            img[start + i * step] = sum / (2 * r + 1) as f32;
            if i + r + 1 < len {
                sum += line[i + r + 1];
            }
            if i >= r {
                sum -= line[i - r];
            }
        }
    };
    for y in 0..h {
        pass(img, y * w, 1, w);
    }
    for x in 0..w {
        pass(img, x, w, h);
    }
}
