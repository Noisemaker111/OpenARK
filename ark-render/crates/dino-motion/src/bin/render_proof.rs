//! Offline real-model 3D skinned-mesh renderer & audio proof builder for Dino Books motion.
//! Uses the EXACT production `dino_motion` Rust FK/IK solver, hand grammar, discover scene
//! director, safe camera bounds, and 48 kHz stereo audio synthesizer — zero drift from in-game!
//!
//! Run on remote `compute` (never Jon's PC):
//!   cargo run --release -p dino-motion --features proof --bin render_proof -- \
//!     --assets <dir> --out <dir>

use dino_motion::audio::{SAMPLE_RATE, encode_wav_i16, synth_cast_stereo, synth_discover_underscore};
use dino_motion::discover::{
    SpeciesProfile, apply_discover_to_dino_skeleton, apply_survivor_discover_pose, sample_discover_frame,
};
use dino_motion::hand_grammar::{CastRecipe, apply_cast_to_skeleton, cast_duration_ms, sample_cast};
use dino_motion::math::{Quat, Transform, Vec3};
use dino_motion::skeleton::{RigKind, Skeleton, SurvivorRig};
use dino_motion::{CastAction, CastShowEvent, DinoVariant};
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// ---------------------------------------------------------------------------
// Real UE4.5 Extracted Skinned Mesh Loader (`OARKM1\0\0` + `.meta.json`)
// ---------------------------------------------------------------------------

struct SkinnedMesh {
    skel: Skeleton,
    ref_cs: Vec<Transform>,
    inv_bind_rot: Vec<Quat>,
    inv_bind_pos: Vec<Vec3>,
    positions: Vec<Vec3>,
    normals: Vec<Vec3>,
    bone_idx: Vec<[u16; 4]>,
    bone_wt: Vec<[f32; 4]>,
    indices: Vec<[u32; 3]>,
}

fn read_f32_le(b: &[u8], off: &mut usize) -> f32 {
    let v = f32::from_le_bytes(b[*off..*off + 4].try_into().unwrap());
    *off += 4;
    v
}

fn read_u32_le(b: &[u8], off: &mut usize) -> u32 {
    let v = u32::from_le_bytes(b[*off..*off + 4].try_into().unwrap());
    *off += 4;
    v
}

fn read_u16_le(b: &[u8], off: &mut usize) -> u16 {
    let v = u16::from_le_bytes(b[*off..*off + 2].try_into().unwrap());
    *off += 2;
    v
}

fn load_mesh(assets: &Path, stem: &str) -> SkinnedMesh {
    let meta_s = fs::read_to_string(assets.join(format!("{stem}.meta.json"))).expect("read meta.json");
    let meta: serde_json::Value = serde_json::from_str(&meta_s).expect("parse meta.json");
    let bones_json = meta["bones"].as_array().expect("bones array");
    let mut bones = Vec::with_capacity(bones_json.len());
    let mut ref_pose = Vec::with_capacity(bones_json.len());
    for bj in bones_json {
        let name = bj["name"].as_str().unwrap().to_string();
        let parent = bj["parent"].as_i64().unwrap() as i32;
        let rot = bj["rot"].as_array().unwrap();
        let tr = bj["trans"].as_array().unwrap();
        let sc = bj["scale"].as_array().unwrap();
        bones.push(dino_motion::skeleton::BoneInfo { name, parent });
        ref_pose.push(Transform::new(
            Quat::new(
                rot[0].as_f64().unwrap() as f32,
                rot[1].as_f64().unwrap() as f32,
                rot[2].as_f64().unwrap() as f32,
                rot[3].as_f64().unwrap() as f32,
            )
            .normalized(),
            Vec3::new(
                tr[0].as_f64().unwrap() as f32,
                tr[1].as_f64().unwrap() as f32,
                tr[2].as_f64().unwrap() as f32,
            ),
            Vec3::new(
                sc[0].as_f64().unwrap() as f32,
                sc[1].as_f64().unwrap() as f32,
                sc[2].as_f64().unwrap() as f32,
            ),
        ));
    }
    let skel = Skeleton { bones, ref_pose };
    let ref_cs = skel.ref_space_bases();
    let inv_bind_rot: Vec<Quat> = ref_cs.iter().map(|t| t.quat().conj()).collect();
    let inv_bind_pos: Vec<Vec3> = ref_cs.iter().map(|t| t.translation()).collect();

    let mut raw = Vec::new();
    File::open(assets.join(format!("{stem}.meshbin")))
        .expect("open meshbin")
        .read_to_end(&mut raw)
        .expect("read meshbin");
    assert_eq!(&raw[0..8], b"OARKM1\0\0", "bad meshbin magic");
    let mut off = 8;
    let nv = read_u32_le(&raw, &mut off) as usize;
    let nt = read_u32_le(&raw, &mut off) as usize;

    let mut positions = Vec::with_capacity(nv);
    for _ in 0..nv {
        positions.push(Vec3::new(read_f32_le(&raw, &mut off), read_f32_le(&raw, &mut off), read_f32_le(&raw, &mut off)));
    }
    let mut normals = Vec::with_capacity(nv);
    for _ in 0..nv {
        normals.push(Vec3::new(read_f32_le(&raw, &mut off), read_f32_le(&raw, &mut off), read_f32_le(&raw, &mut off)));
    }
    let mut bone_idx = Vec::with_capacity(nv);
    for _ in 0..nv {
        bone_idx.push([
            read_u16_le(&raw, &mut off),
            read_u16_le(&raw, &mut off),
            read_u16_le(&raw, &mut off),
            read_u16_le(&raw, &mut off),
        ]);
    }
    let mut bone_wt = Vec::with_capacity(nv);
    for _ in 0..nv {
        bone_wt.push([
            read_f32_le(&raw, &mut off),
            read_f32_le(&raw, &mut off),
            read_f32_le(&raw, &mut off),
            read_f32_le(&raw, &mut off),
        ]);
    }
    let mut indices = Vec::with_capacity(nt);
    for _ in 0..nt {
        indices.push([read_u32_le(&raw, &mut off), read_u32_le(&raw, &mut off), read_u32_le(&raw, &mut off)]);
    }

    // Recompute silky-smooth normals welded by quantized position (handles UV-split vertices on TPV survivor!).
    let mut pos_acc: std::collections::HashMap<(i32, i32, i32), Vec3> = std::collections::HashMap::new();
    for &[a, b, c] in &indices {
        let (pa, pb, pc) = (positions[a as usize], positions[b as usize], positions[c as usize]);
        let fn_un = (pb - pa).cross(pc - pa);
        for &vi in &[a, b, c] {
            let p = positions[vi as usize];
            let key = ((p.x * 20.0).round() as i32, (p.y * 20.0).round() as i32, (p.z * 20.0).round() as i32);
            let e = pos_acc.entry(key).or_insert(Vec3::ZERO);
            *e = *e + fn_un;
        }
    }
    for (i, p) in positions.iter().enumerate() {
        let key = ((p.x * 20.0).round() as i32, (p.y * 20.0).round() as i32, (p.z * 20.0).round() as i32);
        if let Some(sn) = pos_acc.get(&key) {
            if sn.len_sq() > 1e-8 {
                normals[i] = sn.normalized_or(Vec3::Z);
            }
        }
    }

    SkinnedMesh { skel, ref_cs, inv_bind_rot, inv_bind_pos, positions, normals, bone_idx, bone_wt, indices }
}

/// Linear-blend skins a mesh from `cs` into world space with `world_offset`, `yaw_rad`, and uniform `scale`.
fn skin_mesh_scaled(
    mesh: &SkinnedMesh,
    cs: &[Transform],
    world_offset: Vec3,
    yaw_rad: f32,
    scale: f32,
    out_pos: &mut Vec<Vec3>,
    out_nrm: &mut Vec<Vec3>,
) {
    let nb = mesh.skel.bones.len();
    let mut skin_q = vec![Quat::IDENTITY; nb];
    let mut skin_t = vec![Vec3::ZERO; nb];
    for i in 0..nb {
        let q = cs[i].quat().mul(mesh.inv_bind_rot[i]).normalized();
        skin_q[i] = q;
        skin_t[i] = cs[i].translation() - q.rotate(mesh.inv_bind_pos[i]);
    }
    let wy = Quat::from_axis_angle(Vec3::Z, yaw_rad);
    let nv = mesh.positions.len();
    out_pos.resize(nv, Vec3::ZERO);
    out_nrm.resize(nv, Vec3::Z);
    for v in 0..nv {
        let p = mesh.positions[v];
        let n = mesh.normals[v];
        let bi = mesh.bone_idx[v];
        let bw = mesh.bone_wt[v];
        let mut sp = Vec3::ZERO;
        let mut sn = Vec3::ZERO;
        for k in 0..4 {
            let w = bw[k];
            if w <= 1e-4 {
                continue;
            }
            let idx = (bi[k] as usize).min(nb - 1);
            sp = sp + (skin_q[idx].rotate(p) + skin_t[idx]) * w;
            sn = sn + skin_q[idx].rotate(n) * w;
        }
        out_pos[v] = wy.rotate(sp * scale) + world_offset;
        out_nrm[v] = wy.rotate(sn).normalized_or(Vec3::Z);
    }
}

fn skin_mesh(
    mesh: &SkinnedMesh,
    cs: &[Transform],
    world_offset: Vec3,
    yaw_rad: f32,
    out_pos: &mut Vec<Vec3>,
    out_nrm: &mut Vec<Vec3>,
) {
    skin_mesh_scaled(mesh, cs, world_offset, yaw_rad, 1.0, out_pos, out_nrm);
}

// ---------------------------------------------------------------------------
// Fast Software Z-Buffer Rasterizer (Blinn-Phong + Rim + Ground + Glow VFX)
// ---------------------------------------------------------------------------

struct Framebuf {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
    depth: Vec<f32>,
}

struct Camera {
    pos: Vec3,
    right: Vec3,
    up: Vec3,
    fwd: Vec3,
    focal: f32,
    cx: f32,
    cy: f32,
}

impl Camera {
    fn look_at(pos: Vec3, target: Vec3, fov_deg: f32, w: usize, h: usize) -> Self {
        // In extracted UE4 survivor coords (`+X`=left, `+Y`=forward, `+Z`=up), screen-right is `Z x fwd = -X`!
        let fwd = (target - pos).normalized_or(Vec3::Y);
        let right = Vec3::Z.cross(fwd).normalized_or(-Vec3::X);
        let up = fwd.cross(right).normalized_or(Vec3::Z);
        let focal = (w as f32 * 0.5) / (fov_deg.to_radians() * 0.5).tan();
        Self { pos, right, up, fwd, focal, cx: w as f32 * 0.5, cy: h as f32 * 0.5 }
    }

    #[inline]
    fn project(&self, p: Vec3) -> Option<(f32, f32, f32)> {
        let d = p - self.pos;
        let z = d.dot(self.fwd);
        if z < 4.0 {
            return None;
        }
        let inv = self.focal / z;
        Some((self.cx + d.dot(self.right) * inv, self.cy - d.dot(self.up) * inv, z))
    }
}

impl Framebuf {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, rgb: vec![0; w * h * 3], depth: vec![f32::INFINITY; w * h] }
    }

    fn clear_sky(&mut self, top: [f32; 3], horizon: [f32; 3], ground_far: [f32; 3], horizon_y: f32) {
        self.depth.fill(f32::INFINITY);
        for y in 0..self.h {
            let fy = y as f32 / self.h.max(1) as f32;
            let c = if fy < horizon_y {
                let t = (fy / horizon_y.max(0.01)).powf(0.85);
                [
                    top[0] + (horizon[0] - top[0]) * t,
                    top[1] + (horizon[1] - top[1]) * t,
                    top[2] + (horizon[2] - top[2]) * t,
                ]
            } else {
                let t = ((fy - horizon_y) / (1.0 - horizon_y).max(0.01)).min(1.0);
                [
                    horizon[0] + (ground_far[0] - horizon[0]) * t,
                    horizon[1] + (ground_far[1] - horizon[1]) * t,
                    horizon[2] + (ground_far[2] - horizon[2]) * t,
                ]
            };
            let r = (c[0].clamp(0.0, 1.0) * 255.0) as u8;
            let g = (c[1].clamp(0.0, 1.0) * 255.0) as u8;
            let b = (c[2].clamp(0.0, 1.0) * 255.0) as u8;
            let row = y * self.w * 3;
            for x in 0..self.w {
                self.rgb[row + x * 3] = r;
                self.rgb[row + x * 3 + 1] = g;
                self.rgb[row + x * 3 + 2] = b;
            }
        }
    }

    fn clear_region_bg(&mut self, x0: usize, y0: usize, x1: usize, y1: usize, top: [u8; 3], bot: [u8; 3]) {
        let h = (y1 - y0).max(1) as f32;
        for y in y0..y1.min(self.h) {
            let t = (y - y0) as f32 / h;
            let c = [
                (top[0] as f32 + (bot[0] as f32 - top[0] as f32) * t) as u8,
                (top[1] as f32 + (bot[1] as f32 - top[1] as f32) * t) as u8,
                (top[2] as f32 + (bot[2] as f32 - top[2] as f32) * t) as u8,
            ];
            for x in x0..x1.min(self.w) {
                let i = y * self.w + x;
                self.depth[i] = f32::INFINITY;
                self.rgb[i * 3] = c[0];
                self.rgb[i * 3 + 1] = c[1];
                self.rgb[i * 3 + 2] = c[2];
            }
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, col: [f32; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 3;
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        self.rgb[i] = (self.rgb[i] as f32 * inv + col[0].clamp(0.0, 1.0) * 255.0 * a).min(255.0) as u8;
        self.rgb[i + 1] = (self.rgb[i + 1] as f32 * inv + col[1].clamp(0.0, 1.0) * 255.0 * a).min(255.0) as u8;
        self.rgb[i + 2] = (self.rgb[i + 2] as f32 * inv + col[2].clamp(0.0, 1.0) * 255.0 * a).min(255.0) as u8;
    }

    #[inline]
    fn add_glow(&mut self, x: i32, y: i32, col: [f32; 3], strength: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 3;
        self.rgb[i] = (self.rgb[i] as f32 + col[0] * 255.0 * strength).clamp(0.0, 255.0) as u8;
        self.rgb[i + 1] = (self.rgb[i + 1] as f32 + col[1] * 255.0 * strength).clamp(0.0, 255.0) as u8;
        self.rgb[i + 2] = (self.rgb[i + 2] as f32 + col[2] * 255.0 * strength).clamp(0.0, 255.0) as u8;
    }

    fn draw_soft_disc(&mut self, cx: f32, cy: f32, r: f32, col: [f32; 3], strength: f32) {
        let ir = r.ceil() as i32;
        let icx = cx as i32;
        let icy = cy as i32;
        for dy in -ir..=ir {
            for dx in -ir..=ir {
                let d2 = (dx * dx + dy * dy) as f32;
                let r2 = r * r;
                if d2 <= r2 {
                    let f = (1.0 - d2 / r2.max(1e-3)).powi(2);
                    self.add_glow(icx + dx, icy + dy, col, strength * f);
                }
            }
        }
    }

    fn draw_line_3d(&mut self, cam: &Camera, a: Vec3, b: Vec3, col: [f32; 3], alpha: f32, _steps: usize, thick: i32) {
        let (Some((ax, ay, _)), Some((bx, by, _))) = (cam.project(a), cam.project(b)) else {
            return;
        };
        self.draw_line_2d_glow(ax, ay, bx, by, col, alpha, thick.max(1) as f32 + 0.6);
    }

    /// Continuous anti-aliased glowing SDF capsule line (zero dotted beads!).
    fn draw_line_2d_glow(&mut self, ax: f32, ay: f32, bx: f32, by: f32, col: [f32; 3], alpha: f32, half_w: f32) {
        let pad = (half_w + 1.5).ceil();
        let min_x = ax.min(bx).floor().max(0.0) as i32 - pad as i32;
        let max_x = (ax.max(bx).ceil() + pad).min(self.w as f32 - 1.0) as i32;
        let min_y = ay.min(by).floor().max(0.0) as i32 - pad as i32;
        let max_y = (ay.max(by).ceil() + pad).min(self.h as f32 - 1.0) as i32;
        let vx = bx - ax;
        let vy = by - ay;
        let l2 = (vx * vx + vy * vy).max(1e-4);
        let radius = half_w + 1.0;
        for y in min_y.max(0)..=max_y.min(self.h as i32 - 1) {
            let py = y as f32 + 0.5;
            for x in min_x.max(0)..=max_x.min(self.w as i32 - 1) {
                let px = x as f32 + 0.5;
                let t = (((px - ax) * vx + (py - ay) * vy) / l2).clamp(0.0, 1.0);
                let dx = px - (ax + vx * t);
                let dy = py - (ay + vy * t);
                let d = (dx * dx + dy * dy).sqrt();
                if d < radius {
                    let f = ((radius - d) / radius).powf(1.45);
                    self.add_glow(x, y, col, alpha * f);
                }
            }
        }
    }

    fn draw_ring_ground(&mut self, cam: &Camera, center: Vec3, radius: f32, z_off: f32, col: [f32; 3], alpha: f32, segs: usize) {
        for i in 0..segs {
            let a0 = i as f32 / segs as f32 * core::f32::consts::TAU;
            let a1 = (i + 1) as f32 / segs as f32 * core::f32::consts::TAU;
            let p0 = center + Vec3::new(a0.cos() * radius, a0.sin() * radius, z_off);
            let p1 = center + Vec3::new(a1.cos() * radius, a1.sin() * radius, z_off);
            self.draw_line_3d_depth(cam, p0, p1, col, alpha, 1.6);
        }
    }

    /// Soft elliptical contact shadow projected on ground `z = 1.0` (fades & shrinks with height!).
    fn draw_contact_shadow(&mut self, cam: &Camera, center: Vec3, radius_x: f32, radius_y: f32, height_cm: f32) {
        let h_atten = (1.0 / (1.0 + height_cm.max(0.0) / 85.0)).clamp(0.18, 1.0);
        let rx = radius_x * (0.72 + 0.28 * h_atten);
        let ry = radius_y * (0.72 + 0.28 * h_atten);
        let segs = 24usize;
        let rings = 3usize;
        for ri in 0..rings {
            let t0 = ri as f32 / rings as f32;
            let t1 = (ri + 1) as f32 / rings as f32;
            let dark = (1.0 - t1) * 0.52 * h_atten;
            for si in 0..segs {
                let a0 = si as f32 / segs as f32 * core::f32::consts::TAU;
                let a1 = (si + 1) as f32 / segs as f32 * core::f32::consts::TAU;
                let pt = |t: f32, a: f32| Vec3::new(center.x + a.cos() * rx * t, center.y + a.sin() * ry * t, 1.2);
                self.raster_shadow_tri(cam, pt(t0, a0), pt(t1, a0), pt(t1, a1), dark);
                self.raster_shadow_tri(cam, pt(t0, a0), pt(t1, a1), pt(t0, a1), dark);
            }
        }
    }

    fn raster_shadow_tri(&mut self, cam: &Camera, p0: Vec3, p1: Vec3, p2: Vec3, darkness: f32) {
        let (Some((x0, y0, _)), Some((x1, y1, _)), Some((x2, y2, _))) =
            (cam.project(p0), cam.project(p1), cam.project(p2))
        else {
            return;
        };
        let min_x = x0.min(x1).min(x2).floor().max(0.0) as i32;
        let max_x = x0.max(x1).max(x2).ceil().min(self.w as f32 - 1.0) as i32;
        let min_y = y0.min(y1).min(y2).floor().max(0.0) as i32;
        let max_y = y0.max(y1).max(y2).ceil().min(self.h as f32 - 1.0) as i32;
        let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
        if area.abs() < 0.05 {
            return;
        }
        let inv_area = 1.0 / area;
        let mul = (1.0 - darkness).clamp(0.25, 1.0);
        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let w0 = ((x1 - px) * (y2 - py) - (y1 - py) * (x2 - px)) * inv_area;
                let w1 = ((x2 - px) * (y0 - py) - (y2 - py) * (x0 - px)) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let i = (y as usize * self.w + x as usize) * 3;
                    self.rgb[i] = (self.rgb[i] as f32 * mul) as u8;
                    self.rgb[i + 1] = (self.rgb[i + 1] as f32 * mul) as u8;
                    self.rgb[i + 2] = (self.rgb[i + 2] as f32 * mul) as u8;
                }
            }
        }
    }

    /// Draws a subtle radial floor plane with biome-tuned palette (no fake center wedge when `shadow_r <= 0.0`).
    fn draw_ground_plane(
        &mut self,
        cam: &Camera,
        center: Vec3,
        radius: f32,
        shadow_r: f32,
        col_a: [f32; 3],
        col_b: [f32; 3],
    ) {
        let rings = 6;
        let segs = 28;
        for ri in 0..rings {
            let r0 = radius * (ri as f32 / rings as f32);
            let r1 = radius * ((ri + 1) as f32 / rings as f32);
            for si in 0..segs {
                let a0 = si as f32 / segs as f32 * core::f32::consts::TAU;
                let a1 = (si + 1) as f32 / segs as f32 * core::f32::consts::TAU;
                let p00 = center + Vec3::new(a0.cos() * r0, a0.sin() * r0, 0.0);
                let p01 = center + Vec3::new(a1.cos() * r0, a1.sin() * r0, 0.0);
                let p10 = center + Vec3::new(a0.cos() * r1, a0.sin() * r1, 0.0);
                let p11 = center + Vec3::new(a1.cos() * r1, a1.sin() * r1, 0.0);
                let rm = (r0 + r1) * 0.5;
                let sh = if shadow_r > 0.0 && rm < shadow_r { 0.42 + 0.58 * (rm / shadow_r) } else { 1.0 };
                let base = if (si + ri) % 2 == 0 { col_b } else { col_a };
                let rim_lift = if ri % 2 == 0 { 1.0 } else { 1.06 };
                let col = [base[0] * rim_lift * sh, base[1] * rim_lift * sh, base[2] * rim_lift * sh];
                self.raster_tri_flat(cam, p00, p10, p11, col);
                self.raster_tri_flat(cam, p00, p11, p01, col);
            }
        }
    }

    /// Depth-tested glowing line segment (occluded cleanly behind foreground arms/bodies!).
    fn draw_line_3d_depth(&mut self, cam: &Camera, a: Vec3, b: Vec3, col: [f32; 3], alpha: f32, half_w: f32) {
        let (Some((ax, ay, az)), Some((bx, by, bz))) = (cam.project(a), cam.project(b)) else {
            return;
        };
        let pad = (half_w + 1.5).ceil();
        let min_x = ax.min(bx).floor().max(0.0) as i32 - pad as i32;
        let max_x = (ax.max(bx).ceil() + pad).min(self.w as f32 - 1.0) as i32;
        let min_y = ay.min(by).floor().max(0.0) as i32 - pad as i32;
        let max_y = (ay.max(by).ceil() + pad).min(self.h as f32 - 1.0) as i32;
        let vx = bx - ax;
        let vy = by - ay;
        let l2 = (vx * vx + vy * vy).max(1e-4);
        let radius = half_w + 1.0;
        for y in min_y.max(0)..=max_y.min(self.h as i32 - 1) {
            let py = y as f32 + 0.5;
            for x in min_x.max(0)..=max_x.min(self.w as i32 - 1) {
                let px = x as f32 + 0.5;
                let t = (((px - ax) * vx + (py - ay) * vy) / l2).clamp(0.0, 1.0);
                let z = az + (bz - az) * t;
                let idx = y as usize * self.w + x as usize;
                if z > self.depth[idx] + 1.5 {
                    continue;
                }
                let dx = px - (ax + vx * t);
                let dy = py - (ay + vy * t);
                let d = (dx * dx + dy * dy).sqrt();
                if d < radius {
                    let f = ((radius - d) / radius).powf(1.45);
                    self.add_glow(x, y, col, alpha * f);
                }
            }
        }
    }

    /// Depth-tested soft glow disc (does not bleed across foreground limbs!).
    fn draw_soft_disc_depth(&mut self, cx: f32, cy: f32, z: f32, r: f32, col: [f32; 3], strength: f32) {
        let ir = r.ceil() as i32;
        let icx = cx as i32;
        let icy = cy as i32;
        let r2 = (r * r).max(1e-3);
        for dy in -ir..=ir {
            let y = icy + dy;
            if y < 0 || y >= self.h as i32 { continue; }
            for dx in -ir..=ir {
                let x = icx + dx;
                if x < 0 || x >= self.w as i32 { continue; }
                let d2 = (dx * dx + dy * dy) as f32;
                if d2 <= r2 {
                    let idx = y as usize * self.w + x as usize;
                    if z <= self.depth[idx] + 6.0 {
                        let f = (1.0 - d2 / r2).powi(2);
                        self.add_glow(x, y, col, strength * f);
                    }
                }
            }
        }
    }

    fn raster_tri_flat(&mut self, cam: &Camera, p0: Vec3, p1: Vec3, p2: Vec3, col: [f32; 3]) {
        let (Some((x0, y0, z0)), Some((x1, y1, z1)), Some((x2, y2, z2))) =
            (cam.project(p0), cam.project(p1), cam.project(p2))
        else {
            return;
        };
        let min_x = x0.min(x1).min(x2).floor().max(0.0) as i32;
        let max_x = x0.max(x1).max(x2).ceil().min(self.w as f32 - 1.0) as i32;
        let min_y = y0.min(y1).min(y2).floor().max(0.0) as i32;
        let max_y = y0.max(y1).max(y2).ceil().min(self.h as f32 - 1.0) as i32;
        let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
        if area.abs() < 0.05 {
            return;
        }
        let inv_area = 1.0 / area;
        let r = (col[0].clamp(0.0, 1.0) * 255.0) as u8;
        let g = (col[1].clamp(0.0, 1.0) * 255.0) as u8;
        let b = (col[2].clamp(0.0, 1.0) * 255.0) as u8;
        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let w0 = ((x1 - px) * (y2 - py) - (y1 - py) * (x2 - px)) * inv_area;
                let w1 = ((x2 - px) * (y0 - py) - (y2 - py) * (x0 - px)) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let z = w0 * z0 + w1 * z1 + w2 * z2;
                    let idx = y as usize * self.w + x as usize;
                    if z < self.depth[idx] {
                        self.depth[idx] = z;
                        self.rgb[idx * 3] = r;
                        self.rgb[idx * 3 + 1] = g;
                        self.rgb[idx * 3 + 2] = b;
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_mesh_clipped(
        &mut self,
        cam: &Camera,
        pos: &[Vec3],
        nrm: &[Vec3],
        indices: &[[u32; 3]],
        albedo: [f32; 3],
        accent_light: [f32; 3],
        accent_strength: f32,
        clip_rect: (i32, i32, i32, i32),
    ) {
        let key_dir = Vec3::new(-0.45, -0.58, 0.68).normalized_or(Vec3::Z);
        let fill_dir = Vec3::new(0.75, 0.20, 0.35).normalized_or(Vec3::X);
        let rim_color = [0.62, 0.80, 1.0];
        let (cx0, cy0, cx1, cy1) = clip_rect;
        for &[a, b, c] in indices {
            let (pa, pb, pc) = (pos[a as usize], pos[b as usize], pos[c as usize]);
            let (Some((x0, y0, z0)), Some((x1, y1, z1)), Some((x2, y2, z2))) =
                (cam.project(pa), cam.project(pb), cam.project(pc))
            else {
                continue;
            };
            let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
            if area.abs() < 0.05 {
                continue;
            }
            let min_x = x0.min(x1).min(x2).floor().max(cx0 as f32) as i32;
            let max_x = x0.max(x1).max(x2).ceil().min(cx1 as f32 - 1.0) as i32;
            let min_y = y0.min(y1).min(y2).floor().max(cy0 as f32) as i32;
            let max_y = y0.max(y1).max(y2).ceil().min(cy1 as f32 - 1.0) as i32;
            if min_x > max_x || min_y > max_y {
                continue;
            }
            // Smooth per-vertex Phong normal shading (interpolated cleanly inside raster loop!)
            let na = nrm[a as usize];
            let nb = nrm[b as usize];
            let nc = nrm[c as usize];
            let centroid = (pa + pb + pc) * (1.0 / 3.0);
            let view_dir = (cam.pos - centroid).normalized_or(Vec3::Y);
            let fnrm_raw = (pb - pa).cross(pc - pa).normalized_or(Vec3::Z);
            let flip = if fnrm_raw.dot(view_dir) < 0.0 { -1.0 } else { 1.0 };

            let shade = |n: Vec3| -> [f32; 3] {
                let nn = (n * flip).normalized_or(view_dir);
                let ndl_k = nn.dot(key_dir).max(0.0);
                let ndl_f = nn.dot(fill_dir).max(0.0);
                let half_k = (key_dir + view_dir).normalized_or(Vec3::Z);
                let spec = nn.dot(half_k).max(0.0).powf(28.0) * 0.24;
                let rim = (1.0 - nn.dot(view_dir).abs()).powf(2.4) * 0.44;
                let hemi = 0.24 + 0.16 * (nn.z * 0.5 + 0.5);
                [
                    (albedo[0] * (hemi + ndl_k * 0.90 + ndl_f * 0.30) + spec + rim_color[0] * rim + accent_light[0] * accent_strength * (0.24 + rim * 1.45)).clamp(0.0, 1.0),
                    (albedo[1] * (hemi + ndl_k * 0.85 + ndl_f * 0.34) + spec + rim_color[1] * rim + accent_light[1] * accent_strength * (0.24 + rim * 1.45)).clamp(0.0, 1.0),
                    (albedo[2] * (hemi + ndl_k * 0.78 + ndl_f * 0.46) + spec + rim_color[2] * rim + accent_light[2] * accent_strength * (0.24 + rim * 1.45)).clamp(0.0, 1.0),
                ]
            };
            let c0 = shade(na);
            let c1 = shade(nb);
            let c2 = shade(nc);

            let inv_area = 1.0 / area;
            for y in min_y..=max_y {
                let py = y as f32 + 0.5;
                for x in min_x..=max_x {
                    let px = x as f32 + 0.5;
                    let w0 = ((x1 - px) * (y2 - py) - (y1 - py) * (x2 - px)) * inv_area;
                    let w1 = ((x2 - px) * (y0 - py) - (y2 - py) * (x0 - px)) * inv_area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                        let z = w0 * z0 + w1 * z1 + w2 * z2;
                        let idx = y as usize * self.w + x as usize;
                        if z < self.depth[idx] {
                            self.depth[idx] = z;
                            self.rgb[idx * 3] = ((w0 * c0[0] + w1 * c1[0] + w2 * c2[0]) * 255.0) as u8;
                            self.rgb[idx * 3 + 1] = ((w0 * c0[1] + w1 * c1[1] + w2 * c2[1]) * 255.0) as u8;
                            self.rgb[idx * 3 + 2] = ((w0 * c0[2] + w1 * c1[2] + w2 * c2[2]) * 255.0) as u8;
                        }
                    }
                }
            }
        }
    }

    fn draw_bar(&mut self, x: i32, y: i32, w: i32, h: i32, col: [f32; 3], alpha: f32) {
        for dy in 0..h {
            for dx in 0..w {
                self.blend_px(x + dx, y + dy, col, alpha);
            }
        }
    }

    fn draw_text(&mut self, mut x: i32, y: i32, s: &str, scale: i32, col: [f32; 3]) {
        for ch in s.bytes() {
            let g = glyph_5x7(ch.to_ascii_uppercase());
            for row in 0..7 {
                let bits = g[row];
                for bit in 0..5 {
                    if (bits >> (4 - bit)) & 1 != 0 {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                self.blend_px(x + bit * scale + sx + 1, y + row as i32 * scale + sy + 1, [0.0, 0.0, 0.0], 0.65);
                                self.blend_px(x + bit * scale + sx, y + row as i32 * scale + sy, col, 1.0);
                            }
                        }
                    }
                }
            }
            x += 6 * scale;
        }
    }
}

/// Crisp compact 5x7 uppercase bitmap font (covers ASCII labels cleanly without external fonts).
fn glyph_5x7(c: u8) -> [u8; 7] {
    match c {
        b'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        b'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        b'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        b'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        b'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        b'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        b'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        b'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        b'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        b'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        b'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        b'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        b'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        b'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        b'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        b'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        b'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        b'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        b'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        b'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        b'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        b'0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        b'1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        b'3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        b'4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        b'5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        b'6' => [0x0E, 0x10, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        b'7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        b'8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        b'9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        b'-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        b':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04],
        b'/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        b'(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        b')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        b'!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        b'%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        b'+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        b'&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        b',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        b'\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        b'*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        b'|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        _ => [0, 0, 0, 0, 0, 0, 0],
    }
}

/// Spawns `ffmpeg` to encode raw RGB24 frames + WAV audio into crisp H.264/AAC MP4.
fn spawn_ffmpeg(w: usize, h: usize, fps: u32, wav_path: &Path, mp4_path: &Path) -> std::process::Child {
    Command::new("ffmpeg")
        .args([
            "-y",
            "-f", "rawvideo",
            "-vcodec", "rawvideo",
            "-pix_fmt", "rgb24",
            "-s", &format!("{w}x{h}"),
            "-r", &fps.to_string(),
            "-i", "-",
            "-i", wav_path.to_str().unwrap(),
            "-c:v", "libx264",
            "-preset", "veryfast",
            "-crf", "20",
            "-pix_fmt", "yuv420p",
            "-c:a", "aac",
            "-b:a", "192k",
            "-shortest",
            "-movflags", "+faststart",
            mp4_path.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ffmpeg")
}

/// Mixes a real decoded `.ogg` file (via `ffmpeg`) into stereo `f32` samples at `offset_s`.
fn mix_ogg_into(stereo: &mut [f32], ogg_path: &Path, offset_s: f32, gain: f32) {
    if !ogg_path.exists() {
        return;
    }
    let out = Command::new("ffmpeg")
        .args([
            "-v", "error",
            "-i", ogg_path.to_str().unwrap(),
            "-f", "f32le",
            "-ac", "2",
            "-ar", &SAMPLE_RATE.to_string(),
            "-",
        ])
        .output();
    let Ok(out) = out else { return };
    if !out.status.success() {
        return;
    }
    let start_f = (offset_s.max(0.0) * SAMPLE_RATE as f32) as usize;
    let total_f = stereo.len() / 2;
    let clip_samples = out.stdout.len() / 4;
    for i in 0..(clip_samples / 2) {
        let df = start_f + i;
        if df >= total_f {
            break;
        }
        let l = f32::from_le_bytes(out.stdout[i * 8..i * 8 + 4].try_into().unwrap());
        let r = f32::from_le_bytes(out.stdout[i * 8 + 4..i * 8 + 8].try_into().unwrap());
        stereo[df * 2] = (stereo[df * 2] + l * gain).clamp(-1.0, 1.0);
        stereo[df * 2 + 1] = (stereo[df * 2 + 1] + r * gain).clamp(-1.0, 1.0);
    }
}

/// Plants a skinned survivor mesh cleanly onto `z = 0.5` so boots never sink below the floor.
fn ground_mesh_verts(pos: &mut [Vec3]) {
    let min_z = pos.iter().map(|v| v.z).fold(f32::INFINITY, f32::min);
    if min_z.is_finite() {
        let shift = 0.5 - min_z;
        for v in pos {
            v.z += shift;
        }
    }
}

/// Builds a natural relaxed idle-ready pose (replacing stiff horizontal A-pose between offline casts!).
fn build_ready_pose(mesh: &SkinnedMesh, rig: &SurvivorRig, kind: RigKind) -> Vec<Transform> {
    let mut local = mesh.skel.ref_pose.clone();
    let mut cs = Vec::with_capacity(mesh.skel.bones.len());
    mesh.skel.fill_space_bases(&local, &mut cs);
    let (l_pos, r_pos, l_pole, r_pole) = match kind {
        RigKind::ThirdPerson => (
            Vec3::new(20.0, 22.0, 118.0),
            Vec3::new(-20.0, 16.0, 110.0),
            Vec3::new(44.0, -8.0, 108.0),
            Vec3::new(-44.0, -8.0, 108.0),
        ),
        RigKind::FirstPerson => (
            Vec3::new(14.5, 29.0, -14.5),
            Vec3::new(-14.5, 29.0, -14.5),
            Vec3::new(28.0, 12.0, -24.0),
            Vec3::new(-28.0, 12.0, -24.0),
        ),
    };
    let lt = dino_motion::hand_grammar::ArmIkTargetHelper::new(
        l_pos,
        l_pole,
        Vec3::new(-0.14, 0.92, 0.25),
        Vec3::new(-0.12, -0.15, 0.98),
        [0.42, 0.34, 0.38, 0.44, 0.48],
        0.08,
        1.0,
    );
    let rt = dino_motion::hand_grammar::ArmIkTargetHelper::new(
        r_pos,
        r_pole,
        Vec3::new(0.14, 0.92, 0.16),
        Vec3::new(0.22, -0.10, 0.96),
        [0.45, 0.38, 0.44, 0.50, 0.54],
        0.08,
        1.0,
    );
    dino_motion::skeleton::solve_arm_ik(&mesh.skel, &rig.left, &mut local, &mut cs, &lt, &mesh.ref_cs);
    dino_motion::skeleton::solve_arm_ik(&mesh.skel, &rig.right, &mut local, &mut cs, &rt, &mesh.ref_cs);
    local
}

/// Renders an open leather spell book (two angled covers + cream pages + depth-tested glowing spine)
/// seated cleanly above the cradling palm bone position (`scale = 1.0` TPV, `~0.42` FPV).
fn draw_spell_book_prop(fb: &mut Framebuf, cam: &Camera, hand_pos: Vec3, accent: [f32; 3], glow: f32, scale: f32) {
    let p = hand_pos + Vec3::new(0.0, 5.5 * scale, 7.2 * scale);
    let w = 12.0 * scale;
    let h = 9.0 * scale;
    let fold = 4.2 * scale;
    let leather = [0.24, 0.14, 0.08];
    let page_l = [0.92, 0.87, 0.74];
    let page_r = [0.88, 0.82, 0.68];
    let sp_top = p + Vec3::new(0.0, h * 0.55, 0.0);
    let sp_bot = p + Vec3::new(0.0, -h * 0.55, -1.8 * scale);
    let l_top = p + Vec3::new(w, h * 0.62, fold);
    let l_bot = p + Vec3::new(w, -h * 0.48, fold - 1.5 * scale);
    let r_top = p + Vec3::new(-w, h * 0.62, fold);
    let r_bot = p + Vec3::new(-w, -h * 0.48, fold - 1.5 * scale);
    let off_b = Vec3::new(0.0, 0.0, -2.2 * scale);
    fb.raster_tri_flat(cam, sp_top + off_b, l_top + off_b, l_bot + off_b, leather);
    fb.raster_tri_flat(cam, sp_top + off_b, l_bot + off_b, sp_bot + off_b, leather);
    fb.raster_tri_flat(cam, sp_top + off_b, r_bot + off_b, r_top + off_b, leather);
    fb.raster_tri_flat(cam, sp_top + off_b, sp_bot + off_b, r_bot + off_b, leather);
    fb.raster_tri_flat(cam, sp_top, l_top, l_bot, page_l);
    fb.raster_tri_flat(cam, sp_top, l_bot, sp_bot, page_l);
    fb.raster_tri_flat(cam, sp_top, r_bot, r_top, page_r);
    fb.raster_tri_flat(cam, sp_top, sp_bot, r_bot, page_r);
    fb.draw_line_3d_depth(cam, sp_top, sp_bot, accent, 0.55 + glow * 0.45, (1.8 * scale).max(1.0));
    if let Some((sx, sy, sz)) = cam.project(p + Vec3::new(0.0, 0.0, 5.0 * scale)) {
        fb.draw_soft_disc_depth(sx, sy, sz, (20.0 + glow * 18.0) * scale.max(0.5), accent, 0.14 + glow * 0.22);
    }
}

fn accent_for_event(ev: &CastShowEvent) -> [f32; 3] {
    if ev.is_shiny {
        return [1.0, 0.88, 0.42];
    }
    match ev.variant_enum() {
        DinoVariant::Tek => [0.22, 0.85, 1.0],
        DinoVariant::Aberrant => [0.68, 0.30, 1.0],
        DinoVariant::Alpha | DinoVariant::Corrupted => [1.0, 0.28, 0.25],
        DinoVariant::Skeletal => [0.92, 0.90, 0.82],
        _ => match ev.clamped_stage() {
            1 => [0.95, 0.74, 0.34],
            2 => [0.46, 0.88, 0.98],
            3 => [0.58, 0.64, 1.0],
            4 => [0.98, 0.52, 0.24],
            _ => [1.0, 0.42, 0.82],
        },
    }
}

/// Writes a simple uncompressed PPM image (then converted to PNG via `ffmpeg` for crisp sheets).
fn write_ppm(path: &Path, w: usize, h: usize, rgb: &[u8]) {
    let mut f = BufWriter::new(File::create(path).unwrap());
    writeln!(f, "P6\n{w} {h}\n255").unwrap();
    f.write_all(rgb).unwrap();
}

// ---------------------------------------------------------------------------
// Proof 1: 10 Distinct Casts (Side-by-Side 3rd-Person + 1st-Person, With Sound)
// ---------------------------------------------------------------------------

fn render_ten_casts(
    tpv: &SkinnedMesh,
    tpv_rig: &SurvivorRig,
    fpv: &SkinnedMesh,
    fpv_rig: &SurvivorRig,
    out_dir: &Path,
) {
    let w = 1280usize;
    let h = 720usize;
    let fps = 30u32;

    // Showcase all 10 distinct GestureForms across all 5 HandModes, Deploy + Reclaim, Stages 1..5, Shiny & tiers!
    let showcase: [(usize, CastAction, u8, bool, u8, &str); 10] = [
        (0, CastAction::Deploy, 1, false, 1, "1. SNAP DEPLOY ST1"),
        (1, CastAction::Deploy, 2, false, 1, "2. SKYWARD DEPLOY ST2"),
        (2, CastAction::Reclaim, 2, false, 2, "3. GROUND BIND RECLAIM"),
        (3, CastAction::Deploy, 3, false, 2, "4. SPIRAL SIGIL ST3"),
        (4, CastAction::Reclaim, 3, false, 2, "5. DIAMOND SEAL RECLAIM"),
        (5, CastAction::Deploy, 4, false, 3, "6. CLAW UNFURL TEK ST4"),
        (6, CastAction::Deploy, 4, true, 3, "7. PENDULUM SHINY ST4"),
        (7, CastAction::Reclaim, 5, false, 1, "8. DOUBLE PULSE RECLAIM ST5"),
        (8, CastAction::Deploy, 5, true, 3, "9. RISING BLOOM SHINY ST5"),
        (9, CastAction::Deploy, 5, false, 2, "10. CROSS SLASH ST5"),
    ];
    // Pick indices guaranteed to cover every single GestureForm (0..9)!
    let picks: Vec<CastRecipe> = (0..10)
        .map(|form_idx| {
            (0..144)
                .map(CastRecipe::from_catalog_index)
                .find(|r| r.form as usize == form_idx && r.hand_mode as usize == (form_idx % 5))
                .unwrap_or_else(|| CastRecipe::from_catalog_index(form_idx))
        })
        .collect();

    let mut full_audio: Vec<f32> = Vec::new();
    let wav_path = out_dir.join("_ten_casts.wav");
    let mp4_path = out_dir.join("01_ten_casts_with_sound.mp4");

    // Pre-generate full audio track so exact length aligns with frames!
    let mut events = Vec::new();
    for (idx, &(_, action, stage, shiny, tier, _)) in showcase.iter().enumerate() {
        let dur_ms = cast_duration_ms(stage, shiny, tier, action);
        let ev = CastShowEvent {
            show_id: idx as u64 + 1,
            seed: picks[idx].id as u64,
            action,
            caster_id: 1,
            caster_pos: [0.0; 3],
            caster_yaw_deg: 0.0,
            is_local_player: true,
            dino_class: "Rex_Character_BP_C".into(),
            dino_id: 0,
            dino_radius_uu: 0.0,
            variant: if tier == 3 { 1 } else { 0 },
            level: (stage as u16) * 55,
            rune_stage: stage,
            is_shiny: shiny,
            book_tier: tier,
            target_pos: [0.0, 260.0, 0.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 150.0 + stage as f32 * 25.0,
            duration_ms: dur_ms,
            appear_ms: 0,
        };
        let mut pcm = synth_cast_stereo(&picks[idx], &ev, 0.85);
        // Add tiny 0.20s breathing gap between casts
        pcm.extend(std::iter::repeat_n(0.0f32, (SAMPLE_RATE as usize / 5) * 2));
        full_audio.extend(pcm);
        events.push(ev);
    }
    fs::write(&wav_path, encode_wav_i16(&full_audio, SAMPLE_RATE)).unwrap();

    let mut child = spawn_ffmpeg(w, h, fps, &wav_path, &mp4_path);
    let mut stdin = BufWriter::new(child.stdin.take().unwrap());

    let mut fb = Framebuf::new(w, h);
    let mut tpv_local = Vec::new();
    let mut tpv_cs = Vec::new();
    let mut tpv_pos = Vec::new();
    let mut tpv_nrm = Vec::new();
    let mut fpv_local = Vec::new();
    let mut fpv_cs = Vec::new();
    let mut fpv_pos = Vec::new();
    let mut fpv_nrm = Vec::new();

    // High-res legible contact sheet (5x2 grid of 512x288 tiles = 2560x576!)
    let tile_w = 512usize;
    let tile_h = 288usize;
    let mut sheet = Framebuf::new(tile_w * 5, tile_h * 2);

    // 3rd-person camera (left 640px) showing full survivor head-to-boot + rune ring!
    let cam_tpv = Camera::look_at(Vec3::new(-215.0, 325.0, 148.0), Vec3::new(0.0, 16.0, 108.0), 48.0, 640, h);
    // 1st-person camera (right 640px) narrowed & pulled back so hands sit heroically (no ham forearms!)
    let cam_fpv = Camera::look_at(Vec3::new(0.0, -9.0, 2.0), Vec3::new(0.0, 36.0, -9.5), 62.0, 640, h);
    // Adjust projection center into left/right halves!
    let cam_tpv = Camera { cx: 320.0, cy: h as f32 * 0.5, ..cam_tpv };
    let cam_fpv = Camera { cx: 960.0, cy: h as f32 * 0.5, ..cam_fpv };

    let tpv_ready = build_ready_pose(tpv, tpv_rig, RigKind::ThirdPerson);
    let fpv_ready = build_ready_pose(fpv, fpv_rig, RigKind::FirstPerson);

    let mut trail_tpv: Vec<Vec3> = Vec::new();
    let mut trail_fpv: Vec<Vec3> = Vec::new();

    for (idx, (_, _action, stage, shiny, _tier, label)) in showcase.iter().enumerate() {
        let ev = &events[idx];
        let recipe = &picks[idx];
        let accent = accent_for_event(ev);
        let dur_s = ev.duration_ms as f32 * 0.001 + 0.20;
        let n_frames = (dur_s * fps as f32).round() as usize;
        let climax_frame = n_frames / 2;
        trail_tpv.clear();
        trail_fpv.clear();

        for fi in 0..n_frames {
            let t = (fi as f32 / (n_frames as f32 - 0.20 * fps as f32).max(1.0)).clamp(0.0, 1.0);
            let s3 = sample_cast(recipe, ev, t, RigKind::ThirdPerson);
            let s1 = sample_cast(recipe, ev, t, RigKind::FirstPerson);

            // Start from natural relaxed idle-ready pose (zero stiff T/A-pose snaps between casts!).
            tpv_local.clone_from(&tpv_ready);
            apply_cast_to_skeleton(&tpv.skel, tpv_rig, &tpv.ref_cs, &mut tpv_local, &s3);
            tpv.skel.fill_space_bases(&tpv_local, &mut tpv_cs);
            skin_mesh(tpv, &tpv_cs, Vec3::ZERO, 0.0, &mut tpv_pos, &mut tpv_nrm);
            ground_mesh_verts(&mut tpv_pos);

            // Evaluate FPV arms skeleton over relaxed ready stance.
            fpv_local.clone_from(&fpv_ready);
            apply_cast_to_skeleton(&fpv.skel, fpv_rig, &fpv.ref_cs, &mut fpv_local, &s1);
            fpv.skel.fill_space_bases(&fpv_local, &mut fpv_cs);
            skin_mesh(fpv, &fpv_cs, Vec3::ZERO, 0.0, &mut fpv_pos, &mut fpv_nrm);

            // Draw left half (3rd person) + right half (1st person)!
            fb.clear_region_bg(0, 0, 640, h, [18, 24, 38], [32, 34, 44]);
            fb.clear_region_bg(640, 0, w, h, [20, 28, 42], [28, 32, 36]);
            fb.draw_ground_plane(&cam_tpv, Vec3::ZERO, 240.0, 0.0, [0.16, 0.19, 0.21], [0.19, 0.22, 0.24]);
            fb.draw_contact_shadow(&cam_tpv, Vec3::ZERO, 44.0, 38.0, 0.0);
            // Subtle stand-in rune ring for spatial reference (real runes owned by ask 95!).
            fb.draw_ring_ground(
                &cam_tpv,
                Vec3::new(0.0, 120.0, 0.0),
                62.0 + *stage as f32 * 8.0,
                2.0,
                accent,
                0.28 + s3.climax_pulse * 0.45,
                28,
            );
            if s3.climax_pulse > 0.1 {
                fb.draw_ring_ground(
                    &cam_tpv,
                    Vec3::new(0.0, 120.0, 0.0),
                    (62.0 + *stage as f32 * 8.0) * (1.0 + s3.climax_pulse * 0.4),
                    12.0 + s3.climax_pulse * 50.0,
                    accent,
                    s3.climax_pulse * 0.5,
                    24,
                );
            }

            // Motion ribbons following casting hands!
            if s3.blend_weight > 0.15 {
                let lead3 = match recipe.hand_mode {
                    dino_motion::hand_grammar::HandMode::LeftLeadBookRight => s3.left_wrist,
                    _ => s3.right_wrist,
                };
                let lead1 = match recipe.hand_mode {
                    dino_motion::hand_grammar::HandMode::LeftLeadBookRight => s1.left_wrist,
                    _ => s1.right_wrist,
                };
                trail_tpv.push(lead3);
                trail_fpv.push(lead1);
                if trail_tpv.len() > 14 { trail_tpv.remove(0); }
                if trail_fpv.len() > 14 { trail_fpv.remove(0); }
            }

            // Draw TPV survivor + book prop ONLY on book-holding casts (seated on actual skinned bone!)
            fb.draw_mesh_clipped(&cam_tpv, &tpv_pos, &tpv_nrm, &tpv.indices, [0.76, 0.62, 0.50], accent, s3.climax_pulse * 0.42, (0, 0, 640, h as i32));
            match recipe.hand_mode {
                dino_motion::hand_grammar::HandMode::RightLeadBookLeft => {
                    if let Some(hi) = tpv_rig.left.hand {
                        draw_spell_book_prop(&mut fb, &cam_tpv, tpv_cs[hi].translation(), accent, s3.climax_pulse, 1.0);
                    }
                }
                dino_motion::hand_grammar::HandMode::LeftLeadBookRight => {
                    if let Some(hi) = tpv_rig.right.hand {
                        draw_spell_book_prop(&mut fb, &cam_tpv, tpv_cs[hi].translation(), accent, s3.climax_pulse, 1.0);
                    }
                }
                dino_motion::hand_grammar::HandMode::BookPalmThrust => {
                    if let (Some(lh), Some(rh)) = (tpv_rig.left.hand, tpv_rig.right.hand) {
                        let mid = (tpv_cs[lh].translation() + tpv_cs[rh].translation()) * 0.5;
                        draw_spell_book_prop(&mut fb, &cam_tpv, mid, accent, s3.climax_pulse, 1.0);
                    }
                }
                _ => {}
            }
            for k in 1..trail_tpv.len() {
                let a = k as f32 / trail_tpv.len() as f32;
                fb.draw_line_3d(&cam_tpv, trail_tpv[k - 1], trail_tpv[k], accent, a * 0.55, 3, 2);
            }
            // Offset glow slightly forward off the active lead palm (never over wrist/knuckles or wrong hand!).
            let (glow3_pos, glow1_pos) = match recipe.hand_mode {
                dino_motion::hand_grammar::HandMode::LeftLeadBookRight => (
                    s3.left_wrist + s3.left_target.palm_fwd * 8.0,
                    s1.left_wrist + s1.left_target.palm_fwd * 7.0,
                ),
                _ => (
                    s3.right_wrist + s3.right_target.palm_fwd * 8.0,
                    s1.right_wrist + s1.right_target.palm_fwd * 7.0,
                ),
            };
            if s3.blend_weight > 0.05 {
                if let Some((sx, sy, sz)) = cam_tpv.project(glow3_pos) {
                    fb.draw_soft_disc_depth(
                        sx,
                        sy,
                        sz,
                        14.0 + s3.climax_pulse * 22.0,
                        accent,
                        (0.24 + s3.climax_pulse * 0.36) * s3.blend_weight,
                    );
                }
            }

            // Draw FPV arms + open spell book prop on book-holding casts + hand trail!
            fb.draw_mesh_clipped(&cam_fpv, &fpv_pos, &fpv_nrm, &fpv.indices, [0.78, 0.64, 0.52], accent, s1.climax_pulse * 0.35, (640, 0, w as i32, h as i32));
            match recipe.hand_mode {
                dino_motion::hand_grammar::HandMode::RightLeadBookLeft => {
                    if let Some(hi) = fpv_rig.left.hand {
                        draw_spell_book_prop(&mut fb, &cam_fpv, fpv_cs[hi].translation(), accent, s1.climax_pulse, 0.38);
                    }
                }
                dino_motion::hand_grammar::HandMode::LeftLeadBookRight => {
                    if let Some(hi) = fpv_rig.right.hand {
                        draw_spell_book_prop(&mut fb, &cam_fpv, fpv_cs[hi].translation(), accent, s1.climax_pulse, 0.38);
                    }
                }
                dino_motion::hand_grammar::HandMode::BookPalmThrust => {
                    if let (Some(lh), Some(rh)) = (fpv_rig.left.hand, fpv_rig.right.hand) {
                        let mid = (fpv_cs[lh].translation() + fpv_cs[rh].translation()) * 0.5;
                        draw_spell_book_prop(&mut fb, &cam_fpv, mid, accent, s1.climax_pulse, 0.44);
                    }
                }
                _ => {}
            }
            for k in 1..trail_fpv.len() {
                let a = k as f32 / trail_fpv.len() as f32;
                fb.draw_line_3d(&cam_fpv, trail_fpv[k - 1], trail_fpv[k], accent, a * 0.45, 1, 1);
            }
            if s1.blend_weight > 0.05 {
                if let Some((sx, sy, sz)) = cam_fpv.project(glow1_pos) {
                    fb.draw_soft_disc_depth(
                        sx,
                        sy,
                        sz,
                        16.0 + s1.climax_pulse * 24.0,
                        accent,
                        (0.22 + s1.climax_pulse * 0.32) * s1.blend_weight,
                    );
                }
            }

            // Copy CLEAN unlabeled frame to contact sheet BEFORE painting HUD bars (zero ghost text!)
            fb.draw_bar(639, 0, 2, h as i32, [0.5, 0.55, 0.65], 0.45);
            if fi == climax_frame {
                let col_i = idx % 5;
                let row_i = idx / 5;
                let ox = col_i * tile_w;
                let oy = row_i * tile_h;
                for ty in 0..tile_h {
                    let sy = ty * h / tile_h;
                    for tx in 0..tile_w {
                        let sx = tx * w / tile_w;
                        let src = (sy * w + sx) * 3;
                        let dst = ((oy + ty) * sheet.w + ox + tx) * 3;
                        sheet.rgb[dst..dst + 3].copy_from_slice(&fb.rgb[src..src + 3]);
                    }
                }
                sheet.draw_bar(ox as i32, oy as i32, tile_w as i32, 36, [0.04, 0.05, 0.09], 0.92);
                sheet.draw_text(ox as i32 + 8, oy as i32 + 6, label, 2, [0.98, 0.97, 0.92]);
                let sub = format!("{} | {} | ST{}{}", recipe.hand_mode.label(), recipe.path.label(), stage, if *shiny { " SHINY" } else { "" });
                sheet.draw_text(ox as i32 + 8, oy as i32 + 22, &sub, 1, accent);
                sheet.draw_bar(ox as i32, (oy + tile_h - 18) as i32, tile_w as i32, 18, [0.04, 0.05, 0.09], 0.80);
                sheet.draw_text(ox as i32 + 8, (oy + tile_h - 13) as i32, "3P SURVIVOR", 1, [0.82, 0.87, 0.95]);
                sheet.draw_text(ox as i32 + (tile_w / 2) as i32 + 8, (oy + tile_h - 13) as i32, "1P ARMS", 1, [0.82, 0.87, 0.95]);
            }

            // Now draw crisp HUD bars onto video frame only!
            fb.draw_bar(0, 0, w as i32, 54, [0.04, 0.05, 0.09], 0.72);
            fb.draw_text(22, 16, label, 3, [0.97, 0.96, 0.92]);
            let meta_line = format!(
                "{} | {} | {} | ST{} {}",
                recipe.hand_mode.label(),
                recipe.path.label(),
                recipe.fingers.label(),
                stage,
                if *shiny { "SHINY" } else { "" }
            );
            fb.draw_text(670, 20, &meta_line, 2, accent);
            fb.draw_text(20, h as i32 - 32, "3RD PERSON (REAL SURVIVOR)", 2, [0.78, 0.84, 0.92]);
            fb.draw_text(662, h as i32 - 32, "1ST PERSON (REAL ARMS)", 2, [0.78, 0.84, 0.92]);
            fb.draw_bar(0, h as i32 - 6, (w as f32 * t) as i32, 6, accent, 0.92);

            stdin.write_all(&fb.rgb).unwrap();
        }
    }
    drop(stdin);
    let st = child.wait_with_output().unwrap();
    assert!(st.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&st.stderr));

    // Convert contact sheet PPM -> PNG cleanly via ffmpeg
    let ppm = out_dir.join("_sheet.ppm");
    write_ppm(&ppm, sheet.w, sheet.h, &sheet.rgb);
    let _ = Command::new("ffmpeg")
        .args(["-y", "-i", ppm.to_str().unwrap(), out_dir.join("00_cast_contact_sheet.png").to_str().unwrap()])
        .output();
    let _ = fs::remove_file(&ppm);
    let _ = fs::remove_file(&wav_path);
}

// ---------------------------------------------------------------------------
// Proofs 2, 3, 4: Discover Scenes (Real Survivor + Real Rex / Dodo / Argentavis!)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_discover_proof(
    tpv: &SkinnedMesh,
    tpv_rig: &SurvivorRig,
    dino: &SkinnedMesh,
    dino_class: &str,
    dino_albedo: [f32; 3],
    dino_pos_world: Vec3,
    dino_yaw_rad: f32,
    dino_scale: f32,
    base_cam_pos: Vec3,
    base_cam_tgt: Vec3,
    dur_s: f32,
    underscore_gain: f32,
    rune_stage: u8,
    is_shiny: bool,
    oggs: &[(&str, f32, f32)],
    assets: &Path,
    out_dir: &Path,
    out_name: &str,
) {
    let w = 1280usize;
    let h = 720usize;
    let fps = 30u32;
    let n_frames = (dur_s * fps as f32).round() as usize;

    let ev = CastShowEvent {
        show_id: 100,
        seed: 777,
        action: CastAction::DiscoverStart,
        caster_id: 1,
        caster_pos: [0.0; 3],
        caster_yaw_deg: 0.0,
        is_local_player: true,
        dino_class: dino_class.into(),
        dino_id: 55,
        dino_radius_uu: 0.0,
        variant: 0,
        level: (rune_stage as u16) * 50,
        rune_stage,
        is_shiny,
        book_tier: 2,
        target_pos: dino_pos_world.to_arr(),
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: 260.0,
        duration_ms: (dur_s * 1000.0) as u32,
        appear_ms: 0,
    };
    let prof = SpeciesProfile::infer(dino_class, 0.0, DinoVariant::Normal);
    let mut audio = synth_discover_underscore(&prof, &ev, dur_s, underscore_gain);
    for &(ogg_file, offset_frac, gain) in oggs {
        mix_ogg_into(&mut audio, &assets.join(ogg_file), dur_s * offset_frac, gain);
    }
    let wav_path = out_dir.join(format!("_{out_name}.wav"));
    let mp4_path = out_dir.join(format!("{out_name}.mp4"));
    fs::write(&wav_path, encode_wav_i16(&audio, SAMPLE_RATE)).unwrap();

    let mut child = spawn_ffmpeg(w, h, fps, &wav_path, &mp4_path);
    let mut stdin = BufWriter::new(child.stdin.take().unwrap());

    let mut fb = Framebuf::new(w, h);
    let mut s_local = Vec::new();
    let mut s_cs = Vec::new();
    let mut s_pos = Vec::new();
    let mut s_nrm = Vec::new();
    let mut d_local = Vec::new();
    let mut d_cs = Vec::new();
    let mut d_pos = Vec::new();
    let mut d_nrm = Vec::new();

    let tpv_ready = build_ready_pose(tpv, tpv_rig, RigKind::ThirdPerson);
    let mut best_climax_score = -f32::INFINITY;
    let mut best_climax_rgb: Vec<u8> = Vec::new();

    for fi in 0..n_frames {
        let p = fi as f32 / (n_frames - 1).max(1) as f32;
        let ts = fi as f32 / fps as f32;
        let df = sample_discover_frame(&prof, &ev, p);

        // Survivor performs species-distinct reaction pose over relaxed ready stance (no T-pose!).
        s_local.clone_from(&tpv_ready);
        apply_survivor_discover_pose(&tpv.skel, tpv_rig, &tpv.ref_cs, &mut s_local, &df, &prof, RigKind::ThirdPerson, ts);
        tpv.skel.fill_space_bases(&s_local, &mut s_cs);
        skin_mesh(tpv, &s_cs, Vec3::ZERO, 0.0, &mut s_pos, &mut s_nrm);
        ground_mesh_verts(&mut s_pos);

        // Dino performs its species-specific discover animation (scaled to wild ARK proportions!).
        d_local.clone_from(&dino.skel.ref_pose);
        apply_discover_to_dino_skeleton(&dino.skel, &dino.ref_cs, &mut d_local, &df);
        dino.skel.fill_space_bases(&d_local, &mut d_cs);
        skin_mesh_scaled(dino, &d_cs, dino_pos_world, dino_yaw_rad, dino_scale, &mut d_pos, &mut d_nrm);

        // Apply safe-in-world camera offset + brief impact tremor during climax roar!
        let shake = Vec3::new(
            (ts * 43.0).sin() * 6.0 * df.camera.shake_amp,
            (ts * 37.0).cos() * 4.0 * df.camera.shake_amp,
            (ts * 51.0).sin() * 6.0 * df.camera.shake_amp,
        );
        let cam_pos = base_cam_pos + df.camera.offset_local_uu * 0.75 + shake;
        let base_fov = match prof.species_key {
            "rex" => 54.0,
            "dodo" => 48.0,
            _ => 52.0,
        };
        let cam = Camera::look_at(cam_pos, base_cam_tgt, base_fov + df.camera.fov_delta_deg, w, h);

        // Distinct atmospheric skies & ground biomes per species!
        let (ga, gb) = match prof.species_key {
            "rex" => {
                fb.clear_sky([0.16, 0.07, 0.08], [0.42, 0.19, 0.12], [0.10, 0.07, 0.06], 0.54);
                ([0.16, 0.12, 0.10], [0.21, 0.15, 0.12])
            }
            "dodo" => {
                fb.clear_sky([0.36, 0.48, 0.28], [0.84, 0.72, 0.44], [0.24, 0.28, 0.15], 0.56); // warm sunny golden meadow!
                ([0.23, 0.29, 0.15], [0.29, 0.35, 0.19])
            }
            _ => {
                fb.clear_sky([0.10, 0.22, 0.44], [0.46, 0.62, 0.80], [0.18, 0.23, 0.30], 0.60); // crisp alpine sky!
                ([0.18, 0.23, 0.28], [0.23, 0.28, 0.34])
            }
        };
        fb.draw_ground_plane(&cam, dino_pos_world * 0.5, 1050.0, 0.0, ga, gb);

        // Real elliptical soft contact shadows under BOTH survivor and dino (shrinking as Dodo/Argy rise!)
        fb.draw_contact_shadow(&cam, Vec3::ZERO, 44.0, 38.0, 0.0);
        let (sh_rx, sh_ry) = match prof.size {
            dino_motion::discover::SizeClass::Tiny => (34.0, 30.0),
            dino_motion::discover::SizeClass::Medium => (145.0, 120.0),
            _ => (240.0, 185.0),
        };
        fb.draw_contact_shadow(&cam, dino_pos_world, sh_rx, sh_ry, df.dino_hop_cm);

        // Stand-in ground rune ring (real ground rune owned by ask 95!)
        let ring_r = match prof.size {
            dino_motion::discover::SizeClass::Tiny => 65.0,
            dino_motion::discover::SizeClass::Medium => 185.0,
            _ => 340.0,
        };
        fb.draw_ring_ground(&cam, dino_pos_world, ring_r, 4.0, prof.accent_rgb, 0.28 + df.resonance_glow * 0.45, 36);
        if df.shockwave_t > 0.0 && df.shockwave_t < 1.0 {
            let sr = ring_r * (0.4 + df.shockwave_t * 2.2);
            let sa = (1.0 - df.shockwave_t) * 0.68;
            fb.draw_ring_ground(&cam, dino_pos_world, sr, 8.0, prof.accent_rgb, sa, 40);
        }

        // Draw survivor (with open book in left hand!) and dino meshes!
        let clip = (0, 0, w as i32, h as i32);
        fb.draw_mesh_clipped(&cam, &s_pos, &s_nrm, &tpv.indices, [0.76, 0.62, 0.50], prof.accent_rgb, df.resonance_glow * 0.30, clip);
        if let Some(hi) = tpv_rig.left.hand {
            draw_spell_book_prop(&mut fb, &cam, s_cs[hi].translation(), prof.accent_rgb, df.resonance_glow * 0.7, 1.0);
        }
        fb.draw_mesh_clipped(&cam, &d_pos, &d_nrm, &dino.indices, dino_albedo, prof.accent_rgb, df.resonance_glow * 0.40 + df.climax_pulse * 0.38, clip);

        // Luminous floating tether soaring HIGH from the open spell book/hand into an aerial resonance halo
        // above the creature (depth-tested — NEVER plunging into dirt in front of the survivor!).
        if df.tether_strength > 0.05 {
            let book_origin = tpv_rig
                .left
                .hand
                .map(|i| s_cs[i].translation() + Vec3::new(0.0, 5.5, 11.0))
                .unwrap_or(Vec3::new(16.0, 32.0, 140.0));
            let halo_z = match prof.species_key {
                "rex" => 260.0,
                "dodo" => 96.0 + df.dino_hop_cm * 0.55,
                _ => 170.0 + df.dino_hop_cm * 0.75,
            };
            let halo_anchor = dino_pos_world + Vec3::new(0.0, 0.0, halo_z);
            if let Some((hx, hy, hz)) = cam.project(halo_anchor) {
                fb.draw_soft_disc_depth(hx, hy, hz, 22.0 + df.resonance_glow * 24.0, prof.accent_rgb, df.tether_strength * 0.25);
            }
            for strand in 0..2usize {
                let phase_s = strand as f32 * core::f32::consts::PI;
                for k in 0..20 {
                    let t0 = k as f32 / 20.0;
                    let t1 = (k + 1) as f32 / 20.0;
                    let arc = |t: f32| {
                        book_origin.lerp(halo_anchor, t)
                            + Vec3::new(
                                (t * 8.0 - ts * 4.0 + phase_s).sin() * (8.0 + ring_r * 0.04) * (t * core::f32::consts::PI).sin(),
                                0.0,
                                (t * core::f32::consts::PI).sin() * (34.0 + ring_r * 0.14),
                            )
                    };
                    fb.draw_line_3d_depth(&cam, arc(t0), arc(t1), prof.accent_rgb, df.tether_strength * 0.44, 1.8);
                }
            }
        }

        // Creature-specific climax VFX (Rex stomp embers, Dodo soft feather motes, Argent wing downwash!)
        match prof.species_key {
            "rex" => {
                // Ground stomp dust/ember ring expanding outward around feet + rising hot embers
                if df.climax_pulse > 0.05 {
                    fb.draw_ring_ground(&cam, dino_pos_world, ring_r * (1.1 + df.shockwave_t * 1.3), 18.0, [1.0, 0.56, 0.18], df.climax_pulse * 0.55, 36);
                }
                for mi in 0..18usize {
                    let a = mi as f32 * 0.9 + ts * 1.4;
                    let hf = ((mi as f32 / 18.0) + ts * 0.25).fract();
                    let mp = dino_pos_world + Vec3::new(a.cos() * ring_r * 0.9, a.sin() * ring_r * 0.9, hf * 380.0);
                    if let Some((sx, sy, _)) = cam.project(mp) {
                        fb.draw_soft_disc(sx, sy, 4.0 + df.climax_pulse * 6.0, [1.0, 0.50, 0.16], 0.28 + df.climax_pulse * 0.35);
                    }
                }
            }
            "dodo" => {
                // Playful puff ring at launch point + soft fluttering feather motes (no matchstick lines!)
                if df.dino_hop_cm > 2.0 {
                    fb.draw_ring_ground(&cam, dino_pos_world, 34.0 + df.dino_hop_cm * 1.1, 6.0, [0.98, 0.88, 0.55], df.climax_pulse * 0.45, 24);
                }
                for fi2 in 0..16usize {
                    let a = fi2 as f32 * 1.3 + ts * 2.4;
                    let spread = 24.0 + df.feather_burst * 46.0;
                    let fp = dino_pos_world + Vec3::new(a.cos() * spread, a.sin() * spread, 28.0 + df.dino_hop_cm + (a * 2.0).sin() * 22.0);
                    if let Some((sx, sy, sz)) = cam.project(fp) {
                        fb.draw_soft_disc_depth(sx, sy, sz, 4.5 + df.feather_burst * 4.5, [1.0, 0.92, 0.58], 0.36 + df.feather_burst * 0.34);
                    }
                }
            }
            _ => {
                // Sweeping horizontal wing-downwash wind rings pulsing downward under soaring Argentavis!
                for ri in 0..2usize {
                    let phase = (ts * 1.8 + ri as f32 * 0.5).fract();
                    let wz = (df.dino_hop_cm + 20.0) * (1.0 - phase);
                    let wr = 120.0 + phase * 190.0;
                    fb.draw_ring_ground(&cam, dino_pos_world, wr, wz, [0.76, 0.90, 1.0], (1.0 - phase) * (0.22 + df.climax_pulse * 0.42), 32);
                }
            }
        }

        // Crisp title, act badge, and safe-camera telemetry bar
        let act_label = match df.act {
            dino_motion::discover::SceneAct::Notice => "ACT 1: NOTICE",
            dino_motion::discover::SceneAct::Study => "ACT 2: STUDY",
            dino_motion::discover::SceneAct::Resonance => "ACT 3: RESONANCE",
            dino_motion::discover::SceneAct::Climax => prof.climax_title,
            dino_motion::discover::SceneAct::Seal => "ACT 5: ENTRY RECORDED",
        };
        fb.draw_bar(0, 0, w as i32, 58, [0.04, 0.05, 0.08], 0.72);
        fb.draw_text(22, 16, &format!("DISCOVER: {}", prof.display_name), 3, [0.97, 0.96, 0.92]);
        fb.draw_text(740, 20, act_label, 2, prof.accent_rgb);
        fb.draw_text(
            22,
            h as i32 - 30,
            &format!(
                "SAFE CAM: YAW {:+.1}  PITCH {:+.1}  FOV {:+.1}  (BREAKOUT INSTANT)",
                df.camera.yaw_deg, df.camera.pitch_deg, df.camera.fov_delta_deg
            ),
            2,
            [0.78, 0.85, 0.92],
        );
        fb.draw_bar(0, h as i32 - 6, (w as f32 * p) as i32, 6, prof.accent_rgb, 0.95);

        // Capture the true visual climax peak (e.g., wide-open jaw / peak hop / wide-spread upstroke!).
        if (0.71..=0.86).contains(&p) {
            let score = match prof.species_key {
                // On `l_wing_shoulder`, positive Y rotation folds wings down; negative Y spreads them wide & high!
                "argentavis" => df.dino_wing_spread * 0.4 - df.dino_wing_flap + df.dino_hop_cm * 0.006,
                "dodo" => df.dino_hop_cm * 0.04 + df.climax_pulse * 0.5,
                _ => df.climax_pulse + df.dino_jaw_open * 0.6,
            };
            if score > best_climax_score {
                best_climax_score = score;
                best_climax_rgb.clone_from(&fb.rgb);
            }
        }

        stdin.write_all(&fb.rgb).unwrap();
    }
    if !best_climax_rgb.is_empty() {
        let ppm = out_dir.join(format!("_{out_name}_climax.ppm"));
        write_ppm(&ppm, w, h, &best_climax_rgb);
        let _ = Command::new("ffmpeg")
            .args(["-y", "-i", ppm.to_str().unwrap(), out_dir.join(format!("{out_name}_climax.png")).to_str().unwrap()])
            .output();
        let _ = fs::remove_file(&ppm);
    }
    drop(stdin);
    let st = child.wait_with_output().unwrap();
    assert!(st.status.success(), "ffmpeg discover failed: {}", String::from_utf8_lossy(&st.stderr));
    let _ = fs::remove_file(&wav_path);
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut assets = PathBuf::from(".");
    let mut out_dir = PathBuf::from("proof_out");
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--assets" if i + 1 < args.len() => { assets = PathBuf::from(&args[i + 1]); i += 1; }
            "--out" if i + 1 < args.len() => { out_dir = PathBuf::from(&args[i + 1]); i += 1; }
            _ => {}
        }
        i += 1;
    }
    fs::create_dir_all(&out_dir).expect("create out dir");

    let audit = dino_motion::hand_grammar::audit_diversity(1.40);
    println!(
        "Diversity audit: TPV {}/{}, FPV {}/{}, BOTH {}/{} (min_hand_sep TPV={:.1}cm FPV={:.1}cm)",
        audit.tpv_accepted, audit.catalog_size, audit.fpv_accepted, audit.catalog_size,
        audit.both_accepted, audit.catalog_size, audit.min_tpv_hand_sep_cm, audit.min_fpv_hand_sep_cm
    );
    fs::write(
        out_dir.join("00_pose_diversity_check.txt"),
        format!(
            concat!(
                "Dino Books Procedural Cast Diversity & Collision Audit\n",
                "Catalog size: {} curated combinations (54,000 theoretical from 5x10x6x6x6x5 grammar)\n",
                "Metric: Euclidean L2 over 96-D descriptor (8 frames t=1/9..8/9 x [L/R wrist xyz cm * 0.05 (TPV) or 0.12 (FPV), pelvis_drop cm * 0.14, lean/twist rad * 4.5, tilt rad * 4.0, L/R index curl rad])\n",
                "3rd-person (TPV) passing L2 >= 1.40: {}/{} (failed: {}, accepted min L2: {:.3}, all-144 min L2: {:.3}, all-144 avg L2: {:.3})\n",
                "1st-person (FPV) passing L2 >= 1.40: {}/{} (failed: {}, accepted min L2: {:.3}, all-144 min L2: {:.3}, all-144 avg L2: {:.3})\n",
                "Passing BOTH TPV and FPV simultaneously: {}/{}\n",
                "Inter-hand wrist separation clamp floor across all 144 casts: TPV={:.1} cm (floor 24.0), FPV={:.1} cm (floor 19.0)\n",
                "Anatomical caps: wrist bend <= 24 deg, axial twist <= 52 deg (62% distributed along forearm twist bones in component space)\n",
                "Note: metric measures trajectory spread (not perceptual render similarity); real in-game feel awaits live ARK validation.\n",
            ),
            audit.catalog_size,
            audit.tpv_accepted, audit.catalog_size, audit.tpv_failed, audit.tpv_accepted_min_l2, audit.tpv_all_min_l2, audit.tpv_avg_l2,
            audit.fpv_accepted, audit.catalog_size, audit.fpv_failed, audit.fpv_accepted_min_l2, audit.fpv_all_min_l2, audit.fpv_avg_l2,
            audit.both_accepted, audit.catalog_size,
            audit.min_tpv_hand_sep_cm, audit.min_fpv_hand_sep_cm,
        ),
    )
    .unwrap();

    let tpv = load_mesh(&assets, "human_male_tpv");
    let fpv = load_mesh(&assets, "human_male_fpv");
    let tpv_rig = SurvivorRig::from_skeleton(&tpv.skel).expect("TPV survivor rig");
    let fpv_rig = SurvivorRig::from_skeleton(&fpv.skel).expect("FPV survivor rig");

    println!("Rendering 01_ten_casts_with_sound.mp4 (TPV + FPV real survivor)...");
    render_ten_casts(&tpv, &tpv_rig, &fpv, &fpv_rig, &out_dir);

    // Dramatic distinct hero camera angles per species (no templated flat broadsides!).
    let rex = load_mesh(&assets, "rex_new");
    println!("Rendering 02_discover_rex.mp4 (low 3/4 heroic angle looking UP at roaring Rex)...");
    render_discover_proof(
        &tpv,
        &tpv_rig,
        &rex,
        "Rex_Character_BP_C",
        [0.44, 0.34, 0.25],
        Vec3::new(110.0, 720.0, 0.0),
        core::f32::consts::PI * 0.62,
        1.0,
        Vec3::new(-520.0, -400.0, 128.0), // heroic low 3/4 view showing full boots + roaring profile + tail!
        Vec3::new(30.0, 480.0, 200.0),
        13.0,
        0.72,
        5,
        false,
        &[("rex_roar_01.ogg", 0.66, 0.92), ("rex_attack_01.ogg", 0.69, 0.45)],
        &assets,
        &out_dir,
        "02_discover_rex",
    );

    let dodo = load_mesh(&assets, "dodo");
    println!("Rendering 03_discover_dodo.mp4 (intimate golden-meadow angle at Dodo eye level)...");
    render_discover_proof(
        &tpv,
        &tpv_rig,
        &dodo,
        "Dodo_Character_BP_C",
        [0.62, 0.50, 0.38],
        Vec3::new(-28.0, 215.0, 0.0),
        core::f32::consts::PI * 1.15,
        1.0,
        Vec3::new(-395.0, 425.0, 118.0), // pulled back cleanly so full head & boots have breathing room!
        Vec3::new(-10.0, 130.0, 88.0),
        10.0,
        0.40,
        2,
        true,
        &[("dodo_idle.ogg", 0.26, 0.78), ("dodo_attack_01.ogg", 0.71, 0.96)],
        &assets,
        &out_dir,
        "03_discover_dodo",
    );

    let argent = load_mesh(&assets, "argentavis");
    println!("Rendering 04_discover_argentavis.mp4 (upward alpine angle tracking soaring Argentavis)...");
    render_discover_proof(
        &tpv,
        &tpv_rig,
        &argent,
        "Argent_Character_BP_C",
        [0.54, 0.44, 0.37],
        Vec3::new(-60.0, 430.0, 0.0),
        core::f32::consts::PI * 0.58,
        1.45, // authentic imposing wild ARK Argentavis scale!
        Vec3::new(-610.0, -255.0, 122.0), // pulled back so full survivor boots clear SAFE CAM bar!
        Vec3::new(-20.0, 275.0, 195.0),
        11.0,
        0.65,
        4,
        false,
        &[
            ("argent_takeoff_foley_01.ogg", 0.65, 0.85),
            ("argent_takeoff_voice_01.ogg", 0.71, 0.92),
            ("argent_fly_01.ogg", 0.80, 0.65),
        ],
        &assets,
        &out_dir,
        "04_discover_argentavis",
    );

    println!("DONE! Proofs written to {}", out_dir.display());
}
