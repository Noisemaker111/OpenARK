//! The survivor's own arms holding the map, for the pictures: ARK's first-person mesh and skin from
//! `ARK_DIR`, posed by the code the game's bone hook runs and drawn on the processor.

use crate::map::settings::MapSettings;
use crate::map::ui::MapUiState;
use ::ark_ui::paper_map::held::Held;
use ::ark_ui::preview::Image;
use ark_mesh_preview::{Content, mesh::Mesh, texture::Texture};
use dino_motion::held_map::{Eye, Frame, Raise, Sheet, THUMB_CM, pose};
use dino_motion::math::{Quat, Transform, Vec3};
use dino_motion::skeleton::{BoneInfo, Skeleton, SurvivorRig};

const MESH: &str = "/Game/PrimalEarth/Human/Male/human_male_fpv";
const SKIN: &str = "/Game/PrimalEarth/Human/Male/base/textures/colorized/human_male_fpv_d";

pub struct Arms {
    mesh: Mesh,
    skin: Texture,
    skel: Skeleton,
    rig: SurvivorRig,
    rest: Vec<Transform>,
}

impl Arms {
    pub fn load(content: &Content) -> Result<Self, String> {
        let mesh = Mesh::read(&*content.package(MESH)?)?;
        let skin = Texture::read(&*content.package(SKIN)?, 1024)?;
        let bones = mesh.bones.iter().map(|b| BoneInfo { name: b.name.clone(), parent: b.parent.map_or(-1, |p| p as i32) }).collect();
        let ref_pose = mesh.bones.iter().map(|b| Transform::new(Quat::from_arr(b.local.rot), Vec3::from_arr(b.local.pos), Vec3::from_arr(b.local.scale))).collect();
        let skel = Skeleton { bones, ref_pose };
        let rig = SurvivorRig::from_skeleton(&skel).ok_or("not the first-person arms")?;
        let rest = skel.ref_space_bases();
        Ok(Self { mesh, skin, skel, rig, rest })
    }

    /// The view `seconds` after the map was opened, at ARK's 90 degrees, and the sheet in it.
    pub fn hold(&self, ui: &MapUiState, cfg: &MapSettings, [w, h]: [usize; 2], seconds: f32) -> (Image, Held) {
        let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
        let flat = ui.sheet_rect([w as f32, h as f32], cfg);
        let view = Frame {
            tan: [1.0, cy / cx],
            center: [(flat[0] + flat[2] * 0.5) / cx - 1.0, 1.0 - (flat[1] + flat[3] * 0.5) / cy],
            half: [flat[2] * 0.5 / cx, flat[3] * 0.5 / cy],
        };
        let mut raise = Raise::default();
        for _ in 0..(seconds * 120.0) as usize {
            raise.step(true, 1.0 / 120.0);
        }
        let sheet = Sheet::at(&raise, view);
        let mut local = self.skel.ref_pose.clone();
        let thumbs = pose(&self.skel, &self.rig, &self.rest, &mut local, &sheet, raise.grasp(), Eye::AHEAD);
        let mut cs = Vec::new();
        self.skel.fill_space_bases(&local, &mut cs);

        let project = |[f, r, u]: [f32; 3]| [cx + r / f * cx, cy - u / f * cx];
        let [front, back] = sheet.corners().map(|c| c.map(project));
        let thumbs = thumbs.map_or(Vec::new(), |t| t.map(|t| core::array::from_fn(|i| {
            let [x, y] = project([t[i].y, -t[i].x, t[i].z]);
            [x, y, THUMB_CM[i] / t[i].y * cx]
        })).to_vec());
        let held = Held::new([w as f32, h as f32], flat, front, (sheet.bow != 0.0).then_some(back), thumbs).expect("the sheet is in view");
        (self.draw(&cs, [w, h]), held)
    }

    fn draw(&self, cs: &[Transform], [w, h]: [usize; 2]) -> Image {
        let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
        // Dull sky over dull ground.
        let mut rgb: Vec<[f32; 3]> = (0..w * h)
            .map(|i| {
                let y = (i / w) as f32 / h as f32;
                if y < 0.52 { [0.44 + 0.2 * y, 0.55 + 0.16 * y, 0.62 + 0.06 * y] } else { [0.36 - 0.16 * y, 0.37 - 0.14 * y, 0.27 - 0.12 * y] }
            })
            .collect();
        let mut depth = vec![f32::MAX; w * h];
        let posed: Vec<(Vec3, Vec3)> = self
            .mesh
            .vertices
            .iter()
            .map(|v| {
                let (mut p, mut n) = (Vec3::ZERO, Vec3::ZERO);
                for &(b, weight) in v.bones.iter().filter(|b| b.1 > 0.0) {
                    let (now, rest) = (cs[usize::from(b)], self.rest[usize::from(b)]);
                    let turn = now.quat().mul(rest.quat().conj());
                    p = p + (turn.rotate(Vec3::from_arr(v.pos) - rest.translation()) + now.translation()) * weight;
                    n = n + turn.rotate(Vec3::from_arr(v.normal)) * weight;
                }
                (p, n)
            })
            .collect();
        let sun = Vec3::new(0.35, -0.45, 0.82).normalized_or(Vec3::Z);
        for t in self.mesh.indices.as_chunks::<3>().0 {
            let v = t.map(|i| posed[i as usize]);
            if v.iter().any(|(p, _)| p.y < 2.0) {
                continue;
            }
            let s = v.map(|(p, _)| [cx - p.x / p.y * cx, cy - p.z / p.y * cx, p.y]);
            let cross = |a: [f32; 3], b: [f32; 3], x: f32, y: f32| (b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1]);
            let area = cross(s[0], s[1], s[2][0], s[2][1]);
            if area.abs() < 1e-6 {
                continue;
            }
            let span = |k: usize, most: usize| {
                let (lo, hi) = s.iter().fold((f32::MAX, 0.0f32), |(lo, hi), p| (lo.min(p[k]), hi.max(p[k])));
                lo.max(0.0) as usize..(hi.max(0.0) as usize + 1).min(most)
            };
            for y in span(1, h) {
                for x in span(0, w) {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let part = [cross(s[1], s[2], px, py) / area, cross(s[2], s[0], px, py) / area, cross(s[0], s[1], px, py) / area];
                    if part.iter().any(|&p| p < -1e-4) {
                        continue;
                    }
                    let near = 1.0 / (0..3).map(|i| part[i] / s[i][2]).sum::<f32>();
                    if near >= depth[y * w + x] {
                        continue;
                    }
                    depth[y * w + x] = near;
                    let k: [f32; 3] = core::array::from_fn(|i| part[i] / s[i][2] * near);
                    let uv: [f32; 2] = core::array::from_fn(|c| (0..3).map(|i| self.mesh.vertices[t[i] as usize].uv[c] * k[i]).sum());
                    let normal = (v[0].1 * k[0] + v[1].1 * k[1] + v[2].1 * k[2]).normalized_or(Vec3::Z);
                    let light = 0.5 + 0.7 * normal.dot(sun).max(0.0);
                    let c = self.skin.sample(uv[0], uv[1], 0);
                    rgb[y * w + x] = core::array::from_fn(|i| (c[i] * light).min(1.0));
                }
            }
        }
        Image { w: w as u32, h: h as u32, rgba: rgb.iter().flat_map(|c| [c[0], c[1], c[2], 1.0].map(|v| (v * 255.0) as u8)).collect() }
    }
}
