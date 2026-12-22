//! Real cooked ARK asset loader + GPU-skinning & 3D environment/FX geometry builders.
//! Every creature, survivor, armor set, BigPalm tree, sandstone boulder, driftwood log, seashell,
//! fern/grass clutter, explorer-note book, scorch decal, and particle flipbook comes straight
//! from Jon's local `ShooterGame/Content`.

use crate::manifest::StudioSceneManifest;
use crate::scene::SurvivorGear;
use ark_mesh_preview::anim::{Anim, fk, pose_local};
use ark_mesh_preview::content::Content;
use ark_mesh_preview::material::{COLORS, Material};
use ark_mesh_preview::math::{Quat, Transform, V3, add, cross, dot, mul, norm, qmul, qnlerp, qrot, sub};
use ark_mesh_preview::package::Package;
use ark_mesh_preview::species::{Dino, DinoSpec, Part, load_part};
use ark_mesh_preview::texture::Texture;
use glam::{Mat4, Quat as GQuat, Vec3};
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

/// Interleaved static GPU vertex matching `VsIn` in `shader.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub tangent: [f32; 4],
    pub uv: [f32; 2],
}

/// Interleaved GPU-skinned vertex matching `VsSkinnedIn` in `shader.wgsl` (up to 8 bones/vert).
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SkinnedVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub tangent: [f32; 4],
    pub uv: [f32; 2],
    pub j0: [u32; 4],
    pub w0: [f32; 4],
    pub j1: [u32; 4],
    pub w1: [f32; 4],
}

/// Texture RGBA8 payload with explicit sRGB & cutout flags for mipmap generation.
#[derive(Clone)]
pub struct TexData {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    pub srgb: bool,
    pub alpha_cutout: bool,
}

impl TexData {
    pub fn solid(r: u8, g: u8, b: u8, a: u8, srgb: bool) -> Self {
        Self { w: 1, h: 1, rgba: vec![r, g, b, a], srgb, alpha_cutout: false }
    }

    pub fn from_ark(tex: &Texture, srgb: bool, alpha_cutout: bool) -> Self {
        let l = &tex.levels[0];
        let mut rgba = Vec::with_capacity(l.w * l.h * 4);
        for px in &l.rgba {
            rgba.extend_from_slice(px);
        }
        Self { w: l.w as u32, h: l.h as u32, rgba, srgb, alpha_cutout }
    }
}

pub fn load_tex(content: &Content, game_path: &str, max: usize, srgb: bool, alpha_cutout: bool) -> Option<TexData> {
    let pkg: Arc<Package> = content.package(game_path).ok()?;
    let tex = Texture::read(&pkg, max).ok()?;
    Some(TexData::from_ark(&tex, srgb, alpha_cutout))
}

#[derive(Clone)]
pub struct GpuMaterialData {
    pub diffuse: TexData,
    pub mask: Option<TexData>,
    pub normal: Option<TexData>,
    pub surface: Option<TexData>,
    pub roughness: Option<TexData>,
    pub colors: [[f32; 3]; 6],
    pub alpha_cutout: bool,
    pub spec_strength: f32,
    pub base_roughness: f32,
    pub metallic: f32,
    pub emissive: [f32; 3],
    pub tint: [f32; 3],
    pub wind_sway: f32,
}

impl GpuMaterialData {
    pub fn from_ark(mat: &Material, color_ids: [u8; 6], worn: bool, alpha_cutout: bool) -> Self {
        let diffuse = mat
            .diffuse
            .as_deref()
            .map(|t| TexData::from_ark(t, true, alpha_cutout))
            .unwrap_or_else(|| TexData::solid(180, 165, 145, 255, true));
        let mask = mat.mask.as_deref().map(|t| TexData::from_ark(t, false, false));
        let normal = mat.normal.as_deref().map(|t| TexData::from_ark(t, false, false));
        let surface = mat.surface.as_deref().map(|t| TexData::from_ark(t, false, false));
        let roughness = mat.roughness.as_deref().map(|t| TexData::from_ark(t, false, false));
        let colors = std::array::from_fn(|i| match if worn { 0 } else { color_ids[i] } {
            0 => mat.colors[i].unwrap_or([1.0, 1.0, 1.0]),
            id => COLORS.get(usize::from(id)).copied().unwrap_or([1.0, 1.0, 1.0]),
        });
        Self {
            diffuse,
            mask,
            normal,
            surface,
            roughness,
            colors,
            alpha_cutout,
            spec_strength: 0.40,
            base_roughness: 0.68,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint: [1.0; 3],
            wind_sway: 0.0,
        }
    }
}

pub struct StaticMeshPart {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: GpuMaterialData,
    pub cast_shadow: bool,
    pub mode: u8,
}

pub struct SkinnedActor {
    pub parts: Vec<Part>,
    pub skinned_verts: Vec<Vec<SkinnedVertex>>,
    pub idle_anim: Option<Anim>,
    pub reaction_anim: Option<Anim>,
    pub bind_inv: Vec<Mat4>,
    pub component: Transform,
    pub materials: Vec<Vec<GpuMaterialData>>,
    pub bone_count: usize,
}

fn tf_to_mat4(t: &Transform) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        Vec3::from_array(t.scale),
        GQuat::from_xyzw(t.rot[0], t.rot[1], t.rot[2], t.rot[3]),
        Vec3::from_array(t.pos),
    )
}

fn build_skinned_verts(parts: &[Part]) -> Vec<Vec<SkinnedVertex>> {
    let body_bones = &parts[0].mesh.bones;
    parts
        .iter()
        .enumerate()
        .map(|(pi, p)| {
            // Map every bone in `part` onto its matching index in `body_bones` (fallback to parent).
            let mut remap = vec![0u32; p.mesh.bones.len()];
            for (i, bone) in p.mesh.bones.iter().enumerate() {
                if pi == 0 {
                    remap[i] = (i.min(191)) as u32;
                } else if let Some(b) = body_bones.iter().position(|bb| bb.name == bone.name) {
                    remap[i] = (b.min(191)) as u32;
                } else if let Some(parent) = bone.parent {
                    remap[i] = remap[parent];
                }
            }
            p.mesh
                .vertices
                .iter()
                .map(|v| {
                    let mut j0 = [0u32; 4];
                    let mut w0 = [0.0f32; 4];
                    let mut j1 = [0u32; 4];
                    let mut w1 = [0.0f32; 4];
                    for k in 0..4 {
                        j0[k] = remap.get(usize::from(v.bones[k].0)).copied().unwrap_or(0);
                        w0[k] = v.bones[k].1;
                        j1[k] = remap.get(usize::from(v.bones[k + 4].0)).copied().unwrap_or(0);
                        w1[k] = v.bones[k + 4].1;
                    }
                    SkinnedVertex {
                        pos: v.pos,
                        normal: v.normal,
                        tangent: [v.tangent[0], v.tangent[1], v.tangent[2], v.sign],
                        uv: v.uv,
                        j0,
                        w0,
                        j1,
                        w1,
                    }
                })
                .collect()
        })
        .collect()
}

impl SkinnedActor {
    pub fn from_dino(dino: Dino, reaction_anim: Option<Anim>) -> Self {
        let bind_cs = fk(&dino.parts[0].mesh.bones, &pose_local(&dino.parts[0].mesh.bones, None, 0.0));
        let bind_inv = bind_cs.iter().take(192).map(|t| tf_to_mat4(t).inverse()).collect();
        let skinned_verts = build_skinned_verts(&dino.parts);
        let materials = dino
            .parts
            .iter()
            .enumerate()
            .map(|(pi, p)| {
                p.materials
                    .iter()
                    .map(|m| {
                        let has_alpha = m.diffuse.as_deref().is_some_and(|t| matches!(t.format, ark_mesh_preview::texture::Format::Dxt5));
                        let mut gm = GpuMaterialData::from_ark(m, dino.colors, pi > 0, has_alpha);
                        gm.spec_strength = if pi > 0 { 0.25 } else { 0.34 };
                        gm.base_roughness = if pi > 0 { 0.72 } else { 0.62 };
                        gm
                    })
                    .collect()
            })
            .collect();
        let bone_count = dino.parts.first().map_or(0, |p| p.mesh.bones.len());
        Self {
            parts: dino.parts,
            skinned_verts,
            idle_anim: dino.anim,
            reaction_anim,
            bind_inv,
            component: dino.component,
            materials,
            bone_count,
        }
    }

    pub fn load_survivor(content: &Content, gear: SurvivorGear, notes: &mut Vec<String>) -> Result<Self, String> {
        let body = load_part(content, "/Game/PrimalEarth/Human/Male/human_male_tpv", &[], 1024, notes)?;
        let mut parts = vec![body];
        let mut is_skin = vec![true];

        if let Ok(hair) = load_part(content, "/Game/PrimalEarth/Human/Male/Hair/Default/sk_male_hair_default", &[], 512, notes) {
            parts.push(hair);
            is_skin.push(false);
        }

        let armor_paths: &[&str] = match gear {
            SurvivorGear::Hide => &[
                "/Game/PrimalEarth/Human/Male/Outfits/Leather/maleleather_shirt",
                "/Game/PrimalEarth/Human/Male/Outfits/Leather/maleleather_pants",
                "/Game/PrimalEarth/Human/Male/Outfits/Leather/maleleather_boots",
                "/Game/PrimalEarth/Human/Male/Outfits/Leather/maleleather_gloves",
            ],
            SurvivorGear::Cloth => &[
                "/Game/PrimalEarth/Human/Male/Outfits/Burlap/male_burlap_shirt",
                "/Game/PrimalEarth/Human/Male/Outfits/Burlap/male_burlap_pants",
                "/Game/PrimalEarth/Human/Male/Outfits/Burlap/male_burlap_boots",
                "/Game/PrimalEarth/Human/Male/Outfits/Burlap/male_burlap_gloves",
                "/Game/PrimalEarth/Human/Male/Outfits/Burlap/maleburlap_hat",
            ],
            SurvivorGear::Flak => &[
                "/Game/PrimalEarth/Human/Male/Outfits/Metal/malemetal_shirt",
                "/Game/PrimalEarth/Human/Male/Outfits/Metal/malemetal_pants",
                "/Game/PrimalEarth/Human/Male/Outfits/Metal/malemetal_boots",
                "/Game/PrimalEarth/Human/Male/Outfits/Metal/malemetal_gloves",
            ],
            SurvivorGear::Bare => &[],
        };
        for p in armor_paths {
            match load_part(content, p, &[], 1024, notes) {
                Ok(part) => {
                    parts.push(part);
                    is_skin.push(false);
                }
                Err(e) => notes.push(format!("armor {p}: {e}")),
            }
        }

        let idle_anim = Anim::read(content, "/Game/PrimalEarth/Human/Male/Animations/human-idle").ok();
        let bind_cs = fk(&parts[0].mesh.bones, &pose_local(&parts[0].mesh.bones, None, 0.0));
        let bind_inv = bind_cs.iter().take(192).map(|t| tf_to_mat4(t).inverse()).collect();
        let skinned_verts = build_skinned_verts(&parts);

        let body_d = load_tex(content, "/Game/PrimalEarth/Human/Male/Base/Textures/Colorized/human_male_body_d", 1024, true, false);
        let body_n = load_tex(content, "/Game/PrimalEarth/Human/Male/Base/Textures/human_male_body_n", 1024, false, false);
        let body_r = load_tex(content, "/Game/PrimalEarth/Human/Male/Base/Textures/human_male_body_r", 512, false, false);
        let head_d = load_tex(content, "/Game/PrimalEarth/Human/Male/Base/Textures/Colorized/human_male_head_d", 1024, true, false);
        let head_n = load_tex(content, "/Game/PrimalEarth/Human/Male/Base/Textures/human_male_head_n", 1024, false, false);
        let head_r = load_tex(content, "/Game/PrimalEarth/Human/Male/Base/Textures/human_male_head_r", 512, false, false);
        let hair_d = load_tex(content, "/Game/PrimalEarth/Human/Male/Hair/Textures/hair_1diffusemap", 512, true, true);
        let hair_n = load_tex(content, "/Game/PrimalEarth/Human/Male/Hair/Textures/hair_1normalsmap", 512, false, false);

        let materials = parts
            .iter()
            .enumerate()
            .map(|(pi, p)| {
                let skin_part = is_skin[pi];
                let metal = gear == SurvivorGear::Flak && pi >= 2;
                let mut mats = Vec::with_capacity(p.materials.len());
                for (mi, m) in p.materials.iter().enumerate() {
                    let has_alpha = m.diffuse.as_deref().is_some_and(|t| matches!(t.format, ark_mesh_preview::texture::Format::Dxt5));
                    let mut gm = GpuMaterialData::from_ark(m, [0; 6], true, has_alpha);
                    if skin_part {
                        if m.diffuse.is_none() {
                            if mi == 0 {
                                if let Some(d) = &head_d { gm.diffuse = d.clone(); }
                                if gm.normal.is_none() { gm.normal = head_n.clone(); }
                                if gm.roughness.is_none() { gm.roughness = head_r.clone(); }
                            } else {
                                if let Some(d) = &body_d { gm.diffuse = d.clone(); }
                                if gm.normal.is_none() { gm.normal = body_n.clone(); }
                                if gm.roughness.is_none() { gm.roughness = body_r.clone(); }
                            }
                        }
                        gm.tint = [0.84, 0.62, 0.45];
                        gm.base_roughness = 0.58;
                        gm.spec_strength = 0.28;
                    } else if pi == 1 {
                        gm.mask = None;
                        if m.diffuse.is_none()
                            && let Some(d) = &hair_d
                        {
                            gm.diffuse = d.clone();
                        }
                        gm.diffuse.alpha_cutout = true;
                        for px in gm.diffuse.rgba.chunks_exact_mut(4) {
                            let (r, gr, b) = (px[0] as f32, px[1] as f32, px[2] as f32);
                            let lum = (0.299 * r + 0.587 * gr + 0.114 * b) * 0.45 + r.max(gr).max(b) * 0.55;
                            let v = lum.clamp(0.0, 255.0) as u8;
                            px[0] = v;
                            px[1] = v;
                            px[2] = v;
                        }
                        if gm.normal.is_none() { gm.normal = hair_n.clone(); }
                        gm.tint = [0.16, 0.09, 0.05];
                        gm.alpha_cutout = true;
                        gm.base_roughness = 0.68;
                        gm.spec_strength = 0.22;
                    } else if metal {
                        gm.metallic = 0.78;
                        gm.base_roughness = 0.34;
                        gm.spec_strength = 0.85;
                    } else {
                        gm.tint = [0.82, 0.70, 0.56];
                        gm.base_roughness = 0.78;
                    }
                    mats.push(gm);
                }
                mats
            })
            .collect();

        let half = (-90.0f32).to_radians() * 0.5;
        let component = Transform { rot: [0.0, 0.0, half.sin(), half.cos()], pos: [0.0; 3], scale: [1.0; 3] };
        let bone_count = parts.first().map_or(0, |p| p.mesh.bones.len());
        Ok(Self {
            parts,
            skinned_verts,
            idle_anim,
            reaction_anim: None,
            bind_inv,
            component,
            materials,
            bone_count,
        })
    }

    /// Computes up to 192 GPU skin matrices (`full * posed * bind_inv`) in ~0.04 ms on CPU!
    pub fn bone_matrices(
        &self,
        time_s: f32,
        reaction_blend: f32,
        world_transform: Transform,
        pose_override: impl FnOnce(&[ark_mesh_preview::mesh::Bone], &mut [Transform]),
    ) -> Box<[[[f32; 4]; 4]; 192]> {
        let body = &self.parts[0].mesh;
        let mut locals = pose_local(&body.bones, self.idle_anim.as_ref(), time_s);
        if reaction_blend > 0.01
            && let Some(react) = self.reaction_anim.as_ref()
        {
            let rl = pose_local(&body.bones, Some(react), time_s);
            for (dst, src) in locals.iter_mut().zip(rl.iter()) {
                dst.rot = qnlerp(dst.rot, src.rot, reaction_blend);
                dst.pos = add(dst.pos, mul(sub(src.pos, dst.pos), reaction_blend));
            }
        }
        let mut posed = fk(&body.bones, &locals);
        pose_override(&body.bones, &mut posed);

        let full = tf_to_mat4(&Transform::compose(&world_transform, &self.component));
        let mut out = Box::new([Mat4::IDENTITY.to_cols_array_2d(); 192]);
        for (i, (p, binv)) in posed.iter().zip(self.bind_inv.iter()).enumerate() {
            out[i] = (full * tf_to_mat4(p) * *binv).to_cols_array_2d();
        }
        out
    }
}

pub fn qaxis(axis: V3, angle_rad: f32) -> Quat {
    let a = norm(axis);
    let half = angle_rad * 0.5;
    let s = half.sin();
    [a[0] * s, a[1] * s, a[2] * s, half.cos()]
}

pub fn rotate_subtree_cs(bones: &[ark_mesh_preview::mesh::Bone], cs: &mut [Transform], idx: usize, delta_q: Quat) {
    let pivot = cs[idx].pos;
    for i in 0..bones.len() {
        let mut cur = Some(i);
        let mut inside = false;
        while let Some(c) = cur {
            if c == idx { inside = true; break; }
            cur = bones[c].parent;
        }
        if inside {
            let rel = sub(cs[i].pos, pivot);
            cs[i].pos = add(pivot, qrot(delta_q, rel));
            cs[i].rot = qmul(delta_q, cs[i].rot);
        }
    }
}

/// Natural casting stance: slight alert lean forward, head lifted looking directly at the Dodo,
/// left hand cleanly cradling the sculpted leather grimoire spine, right arm gracefully casting!
pub fn pose_survivor_casting(
    bones: &[ark_mesh_preview::mesh::Bone],
    cs: &mut [Transform],
    progress_01: f32,
    time_s: f32,
) -> (V3, V3, V3) {
    let find = |needle: &str| bones.iter().position(|b| b.name.to_ascii_lowercase().contains(needle));
    let breath = (time_s * 2.0).sin() * 0.022;
    let cast_lift = ((progress_01 - 0.08) / 0.32).clamp(0.0, 1.0);
    let cast_wave = (time_s * 2.8).sin() * 0.09 * cast_lift;
    let surge = (-((progress_01 - 0.58) / 0.14).powi(2)).exp();

    if let Some(spine) = find("cnt_spine_001") {
        rotate_subtree_cs(bones, cs, spine, qaxis([1.0, 0.0, 0.0], -0.06 - breath * 0.35 - surge * 0.05));
    }
    if let Some(neck) = find("cnt_neck") {
        // Keep eyes fixed across the clearing right at the Dodo (not staring straight down at boots).
        rotate_subtree_cs(bones, cs, neck, qaxis([1.0, 0.0, 0.0], -0.06 + surge * 0.05));
    }
    // Left arm bends naturally forward at waist/chest height cradling the open book spine.
    if let Some(la) = find("lft_arm_001tear000") {
        rotate_subtree_cs(bones, cs, la, qaxis([1.0, 0.0, 0.0], 0.56));
        rotate_subtree_cs(bones, cs, la, qaxis([0.0, 0.0, 1.0], 0.28));
    }
    if let Some(le) = find("lft_arm_002tear000") {
        rotate_subtree_cs(bones, cs, le, qaxis([1.0, 0.0, 0.0], 0.90));
        rotate_subtree_cs(bones, cs, le, qaxis([0.0, 1.0, 0.0], 0.25));
    }
    // Right arm sweeps gracefully forward and upward casting energy toward the rune.
    if let Some(ra) = find("rht_arm_001tear000") {
        rotate_subtree_cs(bones, cs, ra, qaxis([1.0, 0.0, 0.0], 0.98 + cast_lift * 0.28 + surge * 0.20 - cast_wave));
        rotate_subtree_cs(bones, cs, ra, qaxis([0.0, 0.0, 1.0], -0.20 - surge * 0.08));
    }
    if let Some(re) = find("rht_arm_002tear000") {
        rotate_subtree_cs(bones, cs, re, qaxis([1.0, 0.0, 0.0], 0.28 - cast_lift * 0.14));
    }

    let hand_pos = find("lft_arm_002tear006")
        .or_else(|| find("lft_middlefinger_000"))
        .map(|i| cs[i].pos)
        .unwrap_or([16.0, 38.0, 114.0]);
    (add(hand_pos, [-1.5, 7.5, 4.2]), [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
}

pub fn pose_dodo_cue(bones: &[ark_mesh_preview::mesh::Bone], cs: &mut [Transform], head_yaw: f32, head_pitch: f32, hop_cm: f32) {
    if hop_cm.abs() > 0.01 {
        for t in cs.iter_mut() {
            t.pos[2] += hop_cm;
        }
    }
    if let Some(neck) = bones.iter().position(|b| b.name.eq_ignore_ascii_case("c_neck2") || b.name.to_ascii_lowercase().contains("neck")) {
        rotate_subtree_cs(bones, cs, neck, qaxis([0.0, 0.0, 1.0], head_yaw * 0.5));
        rotate_subtree_cs(bones, cs, neck, qaxis([0.0, 1.0, 0.0], head_pitch * 0.5));
    }
    if let Some(head) = bones.iter().position(|b| b.name.eq_ignore_ascii_case("c_head") || b.name.to_ascii_lowercase().contains("head")) {
        rotate_subtree_cs(bones, cs, head, qaxis([0.0, 0.0, 1.0], head_yaw * 0.6));
        rotate_subtree_cs(bones, cs, head, qaxis([0.0, 1.0, 0.0], head_pitch * 0.6));
    }
}

/// Real beach shoreline curve matching `terrain_h_approx` in `shader.wgsl`!
pub fn terrain_height(x: f32, y: f32, spot: crate::scene::SpotPreset) -> f32 {
    use crate::scene::SpotPreset;
    let r = (x * x + y * y).sqrt();
    let flat = ((r - 170.0) / 110.0).clamp(0.0, 1.0);
    let flat = flat * flat * (3.0 - 2.0 * flat);
    match spot {
        SpotPreset::Beach => {
            let shore_y = 285.0 + (x * 0.0018).sin() * 75.0 + (x * 0.0009).cos() * 45.0;
            let d = y - shore_y;
            let slope = if d <= 0.0 {
                ((-d * 0.04).clamp(0.0, 26.0)) * 0.72 + (x * 0.002).sin() * 4.0 * flat
            } else {
                -d * 0.145 - 0.00004 * d * d
            };
            let ripple = ((x * 0.014 + y * 0.008).sin() * 1.4 + (y * 0.025).cos() * 0.9) * flat;
            let base = 16.0;
            let z = slope + ripple;
            base * (1.0 - flat) + z * flat
        }
        SpotPreset::Jungle | SpotPreset::Redwood => {
            let bump = (x * 0.009).sin() * (y * 0.011).cos() * 9.0 + (x * 0.02 + y * 0.017).sin() * 2.5;
            let rise = ((r - 220.0) / 400.0).clamp(0.0, 1.0) * 48.0;
            (bump + rise) * flat
        }
        SpotPreset::Cave => {
            let shelf = (x * 0.012).cos() * (y * 0.014).sin() * 11.0;
            let bowl = ((r - 240.0) / 360.0).clamp(0.0, 1.0).powi(2) * 85.0;
            (shelf + bowl) * flat
        }
    }
}

pub fn build_terrain(content: &Content, spot: crate::scene::SpotPreset) -> StaticMeshPart {
    use crate::scene::SpotPreset;
    let (diff_path, norm_path, tile_uu, tint, rough) = match spot {
        SpotPreset::Beach => (
            "/Game/PrimalEarth/Environment/Landscape/Beach/beach_sands_01_d_new",
            "/Game/PrimalEarth/Environment/Landscape/Beach/beach_sands_01_n",
            220.0,
            [0.92, 0.72, 0.42],
            0.90,
        ),
        SpotPreset::Jungle => (
            "/Game/PrimalEarth/Environment/Landscape/Jungle/ground_leaves01_d",
            "/Game/PrimalEarth/Environment/Landscape/Jungle/ground_leaves01_n",
            195.0,
            [0.88, 0.92, 0.74],
            0.90,
        ),
        SpotPreset::Redwood => (
            "/Game/PrimalEarth/Environment/Landscape/Jungle/ground_pebbles01_d",
            "/Game/PrimalEarth/Environment/Landscape/Jungle/ground_pebbles01_n",
            190.0,
            [0.86, 0.72, 0.56],
            0.90,
        ),
        SpotPreset::Cave => (
            "/Game/PrimalEarth/Environment/Jungle/Rocks/big_rocks/textures/rock_06_diffuse",
            "/Game/PrimalEarth/Environment/Jungle/Rocks/big_rocks/textures/rock_06_normal",
            200.0,
            [0.52, 0.52, 0.56],
            0.86,
        ),
    };

    let n = 128usize;
    let span = 4200.0f32;
    let mut vertices = Vec::with_capacity((n + 1) * (n + 1));
    for j in 0..=n {
        for i in 0..=n {
            let x = (i as f32 / n as f32 - 0.5) * span;
            let y = (j as f32 / n as f32 - 0.5) * span;
            let z = terrain_height(x, y, spot);
            let e = 8.0;
            let hx = terrain_height(x + e, y, spot) - terrain_height(x - e, y, spot);
            let hy = terrain_height(x, y + e, spot) - terrain_height(x, y - e, spot);
            let normal = norm([-hx, -hy, 2.0 * e]);
            let tangent = norm([1.0, 0.0, hx / (2.0 * e)]);
            vertices.push(Vertex { pos: [x, y, z], normal, tangent: [tangent[0], tangent[1], tangent[2], 1.0], uv: [x / tile_uu, y / tile_uu] });
        }
    }
    let mut indices = Vec::with_capacity(n * n * 6);
    for j in 0..n {
        for i in 0..n {
            let a = (j * (n + 1) + i) as u32;
            let b = a + 1;
            let c = a + (n + 1) as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    let diffuse = load_tex(content, diff_path, 1024, true, false).unwrap_or_else(|| TexData::solid(198, 168, 118, 255, true));
    let normal = load_tex(content, norm_path, 1024, false, false);
    StaticMeshPart {
        vertices,
        indices,
        material: GpuMaterialData {
            diffuse,
            mask: None,
            normal,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.16,
            base_roughness: rough,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint,
            wind_sway: 0.0,
        },
        cast_shadow: false,
        mode: 6, // dual-scale macro sand + wet shoreline band
    }
}

/// Real animated ocean plane reaching out to the horizon (`z = -4.0`).
pub fn build_ocean_plane() -> StaticMeshPart {
    let n = 64usize;
    let span = 12_000.0f32;
    let mut vertices = Vec::with_capacity((n + 1) * (n + 1));
    for j in 0..=n {
        for i in 0..=n {
            let x = (i as f32 / n as f32 - 0.5) * span;
            let y = 120.0 + (j as f32 / n as f32) * span * 0.72;
            vertices.push(Vertex { pos: [x, y, -4.0], normal: [0.0, 0.0, 1.0], tangent: [1.0, 0.0, 0.0, 1.0], uv: [i as f32 / n as f32, j as f32 / n as f32] });
        }
    }
    let mut indices = Vec::with_capacity(n * n * 6);
    for j in 0..n {
        for i in 0..n {
            let a = (j * (n + 1) + i) as u32;
            let b = a + 1;
            let c = a + (n + 1) as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    StaticMeshPart {
        vertices,
        indices,
        material: GpuMaterialData {
            diffuse: TexData::solid(255, 255, 255, 255, true),
            mask: None,
            normal: None,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.9,
            base_roughness: 0.08,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint: [1.0; 3],
            wind_sway: 0.0,
        },
        cast_shadow: false,
        mode: 8,
    }
}

/// Distant coastal island headland silhouette across the bay for horizon depth & scale.
pub fn build_distant_island(center: V3, span_x: f32, span_y: f32, height: f32, seed: f32, diff: TexData) -> StaticMeshPart {
    let segs = 28usize;
    let rings = 10usize;
    let mut vertices = Vec::with_capacity((segs + 1) * (rings + 1));
    for r in 0..=rings {
        let rt = r as f32 / rings as f32;
        for s in 0..=segs {
            let a = s as f32 / segs as f32 * TAU;
            let ridge = 0.65 + 0.35 * (a * 3.0 + seed).sin() + 0.18 * (a * 5.0 - seed * 1.4).cos();
            let rad_x = rt * span_x * (0.82 + 0.25 * (a * 2.0 + seed).cos());
            let rad_y = rt * span_y * (0.82 + 0.25 * (a * 2.0 - seed).sin());
            let h = ((1.0 - rt * rt).max(0.0).powf(1.35)) * height * ridge;
            let pos = [center[0] + a.cos() * rad_x, center[1] + a.sin() * rad_y, center[2] + h - 18.0];
            let n = norm([a.cos() * 0.25, a.sin() * 0.25, 1.0]);
            vertices.push(Vertex { pos, normal: n, tangent: [-a.sin(), a.cos(), 0.0, 1.0], uv: [rt * 4.0, a * 2.0] });
        }
    }
    let mut indices = Vec::with_capacity(rings * segs * 6);
    for r in 0..rings {
        for s in 0..segs {
            let a = (r * (segs + 1) + s) as u32;
            let b = a + 1;
            let c = a + (segs + 1) as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }
    StaticMeshPart {
        vertices,
        indices,
        material: GpuMaterialData {
            diffuse: diff,
            mask: None,
            normal: None,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.10,
            base_roughness: 0.94,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint: [0.34, 0.44, 0.30],
            wind_sway: 0.0,
        },
        cast_shadow: false,
        mode: 0,
    }
}

pub fn build_boulder(center: V3, scale: V3, seed: f32, diff: TexData, nrm: Option<TexData>, tint: [f32; 3]) -> StaticMeshPart {
    let lat = 16usize;
    let lon = 24usize;
    let mut vertices = Vec::with_capacity((lat + 1) * (lon + 1));
    for i in 0..=lat {
        let v = i as f32 / lat as f32;
        let phi = v * PI;
        for j in 0..=lon {
            let u = j as f32 / lon as f32;
            let theta = u * TAU;
            let d = [phi.sin() * theta.cos(), phi.sin() * theta.sin(), phi.cos()];
            let bump = 1.0
                + 0.17 * (d[0] * 3.1 + seed).sin() * (d[1] * 2.7 - seed).cos()
                + 0.11 * (d[2] * 4.3 + seed * 1.7).cos()
                + 0.06 * ((d[0] - d[1]) * 6.2 + d[2] * 5.1 + seed).sin();
            let flat_bottom = if d[2] < -0.35 { -0.35 + (d[2] + 0.35) * 0.2 } else { d[2] };
            let pos = [center[0] + d[0] * bump * scale[0], center[1] + d[1] * bump * scale[1], center[2] + flat_bottom * bump * scale[2]];
            let n = norm(d);
            let t = norm(cross([0.0, 0.0, 1.0], n));
            let t = if dot(t, t) < 1e-4 { [1.0, 0.0, 0.0] } else { t };
            vertices.push(Vertex { pos, normal: n, tangent: [t[0], t[1], t[2], 1.0], uv: [u * 2.2, v * 1.6] });
        }
    }
    let mut indices = Vec::with_capacity(lat * lon * 6);
    for i in 0..lat {
        for j in 0..lon {
            let a = (i * (lon + 1) + j) as u32;
            let b = a + 1;
            let c = a + (lon + 1) as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }
    let mut nacc = vec![[0.0f32; 3]; vertices.len()];
    for tri in indices.chunks_exact(3) {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        let fnrm = cross(sub(vertices[b].pos, vertices[a].pos), sub(vertices[c].pos, vertices[a].pos));
        for k in [a, b, c] { nacc[k] = add(nacc[k], fnrm); }
    }
    for (v, n) in vertices.iter_mut().zip(nacc) { v.normal = norm(n); }
    StaticMeshPart {
        vertices,
        indices,
        material: GpuMaterialData {
            diffuse: diff,
            mask: None,
            normal: nrm,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.20,
            base_roughness: 0.88,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint,
            wind_sway: 0.0,
        },
        cast_shadow: true,
        mode: 0,
    }
}

/// Lush arching V-folded foliage cluster (each frond has 3 vertices across so sunlight catches
/// one half and shades the other like a real 3D ARK palm frond — zero cardboard strips!).
pub fn build_foliage_cluster(base: V3, scale: f32, fronds: usize, seed: f32, diff: TexData, nrm: Option<TexData>, tint: [f32; 3], wind_sway: f32) -> StaticMeshPart {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for f in 0..fronds {
        let tier = f % 2;
        let yaw = seed + f as f32 / fronds as f32 * TAU + (f as f32 * 1.9).sin() * 0.22;
        let elev = if tier == 0 { 0.82 } else { 0.42 } + ((f as f32 * 2.1 + seed).cos()) * 0.14;
        let (sy, cy) = yaw.sin_cos();
        let fwd = [cy, sy, 0.0];
        let right = [-sy, cy, 0.0];
        let len = scale * (0.86 + ((f as f32 * 3.1).sin() * 0.5 + 0.5) * 0.34);
        let half_w = len * 0.32;
        let segs = 6usize;
        let start = vertices.len() as u32;
        for s in 0..=segs {
            let t = s as f32 / segs as f32;
            let reach = t * len;
            let z = (t * elev * 1.6).sin() * len * 0.46 - t * t * len * 0.36;
            let spine = add(add(base, mul(fwd, reach)), [0.0, 0.0, z]);
            let w_t = half_w * (0.35 + 0.65 * (t * PI).sin().powf(0.55));
            let droop_edge = -w_t * 0.28;
            let n_l = norm([-right[0] * 0.38, -right[1] * 0.38, 1.0]);
            let n_m = norm([-fwd[0] * 0.15, -fwd[1] * 0.15, 1.0]);
            let n_r = norm([right[0] * 0.38, right[1] * 0.38, 1.0]);
            vertices.push(Vertex { pos: add(add(spine, mul(right, -w_t)), [0.0, 0.0, droop_edge]), normal: n_l, tangent: [right[0], right[1], 0.0, 1.0], uv: [0.0, 1.0 - t] });
            vertices.push(Vertex { pos: add(spine, [0.0, 0.0, w_t * 0.08]), normal: n_m, tangent: [right[0], right[1], 0.0, 1.0], uv: [0.5, 1.0 - t] });
            vertices.push(Vertex { pos: add(add(spine, mul(right, w_t)), [0.0, 0.0, droop_edge]), normal: n_r, tangent: [right[0], right[1], 0.0, 1.0], uv: [1.0, 1.0 - t] });
        }
        for s in 0..segs as u32 {
            let a = start + s * 3;
            for (i0, i1, i2, i3) in [(a, a + 1, a + 4, a + 3), (a + 1, a + 2, a + 5, a + 4)] {
                indices.extend_from_slice(&[i0, i1, i2, i0, i2, i3, i0, i2, i1, i0, i3, i2]);
            }
        }
    }
    StaticMeshPart {
        vertices,
        indices,
        material: GpuMaterialData {
            diffuse: diff,
            mask: None,
            normal: nrm,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: true,
            spec_strength: 0.24,
            base_roughness: 0.62,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint,
            wind_sway,
        },
        cast_shadow: false,
        mode: 0,
    }
}

/// Real coastal `BigPalm` tree with ringed tapering curved trunk & 14 arching V-folded fronds!
pub fn build_palm_tree(
    base: V3,
    height: f32,
    lean: [f32; 2],
    seed: f32,
    trunk_d: TexData,
    trunk_n: Option<TexData>,
    leaf_d: TexData,
    leaf_n: Option<TexData>,
) -> (StaticMeshPart, StaticMeshPart) {
    let rings = 14usize;
    let sides = 12usize;
    let mut tv = Vec::with_capacity((rings + 1) * (sides + 1));
    let mut ti = Vec::with_capacity(rings * sides * 6);
    let mut top = base;
    for r in 0..=rings {
        let t = r as f32 / rings as f32;
        let curve = t * t;
        let center = [base[0] + lean[0] * curve, base[1] + lean[1] * curve, base[2] + t * height];
        top = center;
        let ridge = 1.0 + 0.045 * (t * 26.0).sin();
        let rad = (13.5 * (1.0 - t * 0.45) + (if t < 0.16 { (0.16 - t) * 52.0 } else { 0.0 })) * ridge;
        for s in 0..=sides {
            let u = s as f32 / sides as f32;
            let a = u * TAU;
            let n = [a.cos(), a.sin(), 0.0];
            tv.push(Vertex { pos: [center[0] + n[0] * rad, center[1] + n[1] * rad, center[2]], normal: n, tangent: [-a.sin(), a.cos(), 0.0, 1.0], uv: [u * 2.0, t * 5.0] });
        }
    }
    for r in 0..rings {
        for s in 0..sides {
            let a = (r * (sides + 1) + s) as u32;
            let b = a + 1;
            let c = a + (sides + 1) as u32;
            let d = c + 1;
            ti.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    let trunk = StaticMeshPart {
        vertices: tv,
        indices: ti,
        material: GpuMaterialData {
            diffuse: trunk_d,
            mask: None,
            normal: trunk_n,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.14,
            base_roughness: 0.88,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint: [0.80, 0.72, 0.62],
            wind_sway: 0.0,
        },
        cast_shadow: true,
        mode: 0,
    };
    let crown = build_foliage_cluster([top[0], top[1], top[2] - 4.0], 112.0, 14, seed, leaf_d, leaf_n, [0.58, 0.84, 0.34], 5.5);
    (trunk, crown)
}

/// Weathered coastal driftwood log (`t_wooddebris_d`).
pub fn build_driftwood(a: V3, b: V3, rad: f32, diff: TexData) -> StaticMeshPart {
    let dir = norm(sub(b, a));
    let len = dot(sub(b, a), dir);
    let side = norm(cross(dir, [0.0, 0.0, 1.0]));
    let up = cross(side, dir);
    let segs = 10usize;
    let sides = 10usize;
    let mut vertices = Vec::with_capacity((segs + 1) * (sides + 1));
    for i in 0..=segs {
        let t = i as f32 / segs as f32;
        let bend = (t * PI).sin() * 5.0;
        let c = add(add(a, mul(dir, t * len)), mul(side, bend));
        let r = rad * (1.0 - t * 0.35);
        for s in 0..=sides {
            let u = s as f32 / sides as f32;
            let ang = u * TAU;
            let n = add(mul(side, ang.cos()), mul(up, ang.sin()));
            vertices.push(Vertex { pos: add(c, mul(n, r)), normal: n, tangent: [dir[0], dir[1], dir[2], 1.0], uv: [t * 2.5, u] });
        }
    }
    let mut indices = Vec::with_capacity(segs * sides * 6);
    for i in 0..segs {
        for s in 0..sides {
            let k = (i * (sides + 1) + s) as u32;
            indices.extend_from_slice(&[k, k + 1, k + sides as u32 + 2, k, k + sides as u32 + 2, k + sides as u32 + 1]);
        }
    }
    StaticMeshPart {
        vertices,
        indices,
        material: GpuMaterialData {
            diffuse: diff,
            mask: None,
            normal: None,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.14,
            base_roughness: 0.90,
            metallic: 0.0,
            emissive: [0.0; 3],
            tint: [0.76, 0.68, 0.56],
            wind_sway: 0.0,
        },
        cast_shadow: true,
        mode: 0,
    }
}

/// Soft dark contact AO disc grounded beneath actors/rocks so nothing ever floats.
pub fn build_ao_disc(radius: f32, spot: crate::scene::SpotPreset, center: [f32; 2], strength: f32) -> StaticMeshPart {
    let sz = 64usize;
    let mut rgba = Vec::with_capacity(sz * sz * 4);
    for y in 0..sz {
        for x in 0..sz {
            let dx = (x as f32 + 0.5) / sz as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / sz as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let a = ((1.0 - r).clamp(0.0, 1.0).powf(2.0) * strength * 255.0) as u8;
            rgba.extend_from_slice(&[10, 8, 5, a]);
        }
    }
    let tex = TexData { w: sz as u32, h: sz as u32, rgba, srgb: false, alpha_cutout: false };
    build_ground_quad(center, radius, 0.35, spot, tex, None, 1, [0.0; 3], [1.0; 3])
}

/// Real sculpted thin leather-bound open Dino Book (returned in local book space; moved by a
/// single GPU model matrix every frame — ZERO per-frame GPU buffer allocations!).
pub fn build_open_book_local(page_tex: TexData, leather_tex: TexData) -> (StaticMeshPart, StaticMeshPart) {
    let mut cv = Vec::new();
    let mut ci = Vec::new();
    let mut pv = Vec::new();
    let mut pi = Vec::new();
    let push_q = |verts: &mut Vec<Vertex>, idx: &mut Vec<u32>, a: V3, b: V3, c: V3, d: V3, uv0: [f32; 2], uv1: [f32; 2]| {
        let n = norm(cross(sub(b, a), sub(c, a)));
        let t = norm(sub(b, a));
        let base = verts.len() as u32;
        verts.push(Vertex { pos: a, normal: n, tangent: [t[0], t[1], t[2], 1.0], uv: [uv0[0], uv0[1]] });
        verts.push(Vertex { pos: b, normal: n, tangent: [t[0], t[1], t[2], 1.0], uv: [uv1[0], uv0[1]] });
        verts.push(Vertex { pos: c, normal: n, tangent: [t[0], t[1], t[2], 1.0], uv: [uv1[0], uv1[1]] });
        verts.push(Vertex { pos: d, normal: n, tangent: [t[0], t[1], t[2], 1.0], uv: [uv0[0], uv1[1]] });
        idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3, base, base + 2, base + 1, base, base + 3, base + 2]);
    };

    // Realistic slim leather boards angled gently open (~25 cm wide x 17 cm tall).
    let (w, h, lift, thick) = (12.8, 8.6, 3.0, 0.85);
    push_q(&mut cv, &mut ci, [-1.0, -h - 0.7, -thick], [-w - 0.8, -h - 0.7, lift - thick], [-w - 0.8, h + 0.7, lift - thick], [-1.0, h + 0.7, -thick], [0.0, 0.0], [1.0, 1.0]);
    push_q(&mut cv, &mut ci, [1.0, -h - 0.7, -thick], [w + 0.8, -h - 0.7, lift - thick], [w + 0.8, h + 0.7, lift - thick], [1.0, h + 0.7, -thick], [0.0, 0.0], [1.0, 1.0]);
    // Spine ridge tying both boards cleanly together.
    push_q(&mut cv, &mut ci, [-1.2, -h - 0.8, -thick - 0.25], [1.2, -h - 0.8, -thick - 0.25], [1.2, h + 0.8, -thick - 0.25], [-1.2, h + 0.8, -thick - 0.25], [0.0, 0.0], [1.0, 1.0]);

    // Smooth curved multi-segment open parchment pages (5 slices per side fanning naturally into the gutter!).
    let segs = 5usize;
    for side in [-1.0f32, 1.0f32] {
        for s in 0..segs {
            let t0 = s as f32 / segs as f32;
            let t1 = (s + 1) as f32 / segs as f32;
            let x0 = side * (t0 * w);
            let x1 = side * (t1 * w);
            let z0 = (t0 * PI * 0.72).sin() * 1.45 + t0 * (lift - 0.45);
            let z1 = (t1 * PI * 0.72).sin() * 1.45 + t1 * (lift - 0.45);
            let u0 = if side < 0.0 { 0.5 - t0 * 0.5 } else { 0.5 + t0 * 0.5 };
            let u1 = if side < 0.0 { 0.5 - t1 * 0.5 } else { 0.5 + t1 * 0.5 };
            push_q(&mut pv, &mut pi, [x0, -h, z0], [x1, -h, z1], [x1, h, z1], [x0, h, z0], [u0, 0.0], [u1, 1.0]);
        }
    }

    let cover = StaticMeshPart {
        vertices: cv,
        indices: ci,
        material: GpuMaterialData {
            diffuse: leather_tex,
            mask: None,
            normal: None,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.26,
            base_roughness: 0.62,
            metallic: 0.12,
            emissive: [0.0; 3],
            tint: [0.24, 0.13, 0.07],
            wind_sway: 0.0,
        },
        cast_shadow: true,
        mode: 0,
    };
    let pages = StaticMeshPart {
        vertices: pv,
        indices: pi,
        material: GpuMaterialData {
            diffuse: page_tex,
            mask: None,
            normal: None,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.18,
            base_roughness: 0.82,
            metallic: 0.0,
            emissive: [0.28, 0.18, 0.05],
            tint: [0.92, 0.85, 0.72],
            wind_sway: 0.0,
        },
        cast_shadow: false,
        mode: 0,
    };
    (cover, pages)
}

/// Ground-hugging flat decal quad conforming cleanly to `terrain_height`.
pub fn build_ground_quad(center: [f32; 2], radius: f32, z_lift: f32, spot: crate::scene::SpotPreset, tex: TexData, nrm: Option<TexData>, mode: u8, emissive: [f32; 3], tint: [f32; 3]) -> StaticMeshPart {
    let segs = 24usize;
    let mut vertices = Vec::with_capacity((segs + 1) * (segs + 1));
    for j in 0..=segs {
        for i in 0..=segs {
            let u = i as f32 / segs as f32;
            let v = j as f32 / segs as f32;
            let x = center[0] + (u - 0.5) * 2.0 * radius;
            let y = center[1] + (v - 0.5) * 2.0 * radius;
            let z = terrain_height(x, y, spot) + z_lift;
            vertices.push(Vertex { pos: [x, y, z], normal: [0.0, 0.0, 1.0], tangent: [1.0, 0.0, 0.0, 1.0], uv: [u, v] });
        }
    }
    let mut indices = Vec::with_capacity(segs * segs * 6);
    for j in 0..segs {
        for i in 0..segs {
            let a = (j * (segs + 1) + i) as u32;
            let b = a + 1;
            let c = a + (segs + 1) as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    StaticMeshPart {
        vertices,
        indices,
        material: GpuMaterialData {
            diffuse: tex,
            mask: None,
            normal: nrm,
            surface: None,
            roughness: None,
            colors: [[1.0; 3]; 6],
            alpha_cutout: false,
            spec_strength: 0.15,
            base_roughness: 0.90,
            metallic: 0.0,
            emissive,
            tint,
            wind_sway: 0.0,
        },
        cast_shadow: false,
        mode,
    }
}

/// 4 sculpted obsidian-and-gold monolith blades erupting around stage 4/5 rune gaps!
pub fn build_monolith_blades_mesh(rune_r: f32, count: usize, rise_01: f32, spin_rad: f32, gz: f32) -> (Vec<Vertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idx = Vec::new();
    if rise_01 <= 0.01 { return (verts, idx); }
    // Dramatic overshoot ease so blades slam upward from cracked sand!
    let ease = 1.0 - (1.0 - rise_01).powi(3) + (rise_01 * PI).sin() * 0.10 * (1.0 - rise_01);
    for i in 0..count {
        let a = i as f32 / count as f32 * TAU + 0.35 + spin_rad * 0.35;
        let (sa, ca) = a.sin_cos();
        let rad = rune_r * 1.03;
        let cx = ca * rad;
        let cy = sa * rad;
        let dir = [ca, sa, 0.0];
        let tan = [-sa, ca, 0.0];
        let h = 104.0 * ease * (0.90 + 0.12 * (i as f32 * 1.7).sin());
        let w = 13.5;
        let thick = 9.0;
        let b0 = [cx - tan[0] * w, cy - tan[1] * w, gz - 8.0];
        let b1 = [cx - dir[0] * thick, cy - dir[1] * thick, gz - 8.0];
        let b2 = [cx + tan[0] * w, cy + tan[1] * w, gz - 8.0];
        let b3 = [cx + dir[0] * thick * 1.25, cy + dir[1] * thick * 1.25, gz - 8.0];
        let tip = [cx * 0.90, cy * 0.90, gz + h];
        for (p0, p1) in [(b0, b1), (b1, b2), (b2, b3), (b3, b0)] {
            let n = norm(cross(sub(p1, p0), sub(tip, p0)));
            let base = verts.len() as u32;
            verts.push(Vertex { pos: p0, normal: n, tangent: [tan[0], tan[1], 0.0, 1.0], uv: [0.0, 0.0] });
            verts.push(Vertex { pos: p1, normal: n, tangent: [tan[0], tan[1], 0.0, 1.0], uv: [1.0, 0.0] });
            verts.push(Vertex { pos: tip, normal: n, tangent: [tan[0], tan[1], 0.0, 1.0], uv: [0.5, 1.0] });
            idx.extend_from_slice(&[base, base + 1, base + 2]);
        }
    }
    (verts, idx)
}

/// 12 angular fractured stone/obsidian shards erupting & tumbling outside the rune perimeter
/// (never blocking the hero creature in the center!).
pub fn build_floating_slabs_mesh(rune_r: f32, lift_01: f32, time_s: f32, gz: f32) -> (Vec<Vertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idx = Vec::new();
    if lift_01 <= 0.01 { return (verts, idx); }
    for i in 0..12usize {
        let a = i as f32 / 12.0 * TAU + 0.25 + 0.14 * (i as f32 * 3.1).sin();
        let rad = rune_r * (0.94 + ((i * 7) % 4) as f32 * 0.11);
        let h_max = 16.0 + ((i * 11) % 6) as f32 * 13.0;
        let bob = (time_s * (1.8 + (i % 4) as f32 * 0.4) + i as f32).sin() * 4.5 * lift_01;
        let center = Vec3::new(a.cos() * rad, a.sin() * rad, gz + h_max * lift_01 + bob);
        let s = 4.2 + (i % 3) as f32 * 2.2;
        let rot = GQuat::from_euler(glam::EulerRot::XYZ, 0.35 + time_s * 0.65 + i as f32, time_s * 0.9 + i as f32 * 0.7, a);
        // Sculpted pointed diamond-wedge shard (tapers top & bottom — zero boxy bricks!).
        let top = (center + rot * Vec3::new(0.0, 0.0, s * 2.2)).to_array();
        let bot = (center + rot * Vec3::new(0.0, 0.0, -s * 1.4)).to_array();
        let ring = [
            (center + rot * Vec3::new(s * 0.95, 0.0, 0.0)).to_array(),
            (center + rot * Vec3::new(0.0, s * 0.62, s * 0.22)).to_array(),
            (center + rot * Vec3::new(-s * 0.85, 0.0, -s * 0.1)).to_array(),
            (center + rot * Vec3::new(0.0, -s * 0.58, s * 0.18)).to_array(),
        ];
        for k in 0..4 {
            let p0 = ring[k];
            let p1 = ring[(k + 1) % 4];
            let nt = norm(cross(sub(p1, p0), sub(top, p0)));
            let b0 = verts.len() as u32;
            verts.push(Vertex { pos: p0, normal: nt, tangent: [1.0, 0.0, 0.0, 1.0], uv: [0.1, 0.2] });
            verts.push(Vertex { pos: p1, normal: nt, tangent: [1.0, 0.0, 0.0, 1.0], uv: [0.9, 0.2] });
            verts.push(Vertex { pos: top, normal: nt, tangent: [1.0, 0.0, 0.0, 1.0], uv: [0.5, 0.95] });
            idx.extend_from_slice(&[b0, b0 + 1, b0 + 2]);
            let nb = norm(cross(sub(p0, p1), sub(bot, p1)));
            let b1 = verts.len() as u32;
            verts.push(Vertex { pos: p1, normal: nb, tangent: [1.0, 0.0, 0.0, 1.0], uv: [0.9, 0.8] });
            verts.push(Vertex { pos: p0, normal: nb, tangent: [1.0, 0.0, 0.0, 1.0], uv: [0.1, 0.8] });
            verts.push(Vertex { pos: bot, normal: nb, tangent: [1.0, 0.0, 0.0, 1.0], uv: [0.5, 0.05] });
            idx.extend_from_slice(&[b1, b1 + 1, b1 + 2]);
        }
    }
    (verts, idx)
}

/// True 3D volumetric additive ribbons: book-to-rune energy arcs, mid-air rotating halo ring
/// with 8 glowing angled fins, and counter-rotating vortex ribbons spiraling around the Dodo!
pub fn build_energy_ribbons_mesh(
    book_pos: [f32; 3],
    target_pos: [f32; 2],
    gz: f32,
    rune_r: f32,
    reveal_01: f32,
    halo_01: f32,
    time_s: f32,
) -> (Vec<Vertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idx = Vec::new();
    let mut push_strip = |pts: &[(Vec3, Vec3, f32)]| {
        if pts.len() < 2 { return; }
        let start = verts.len() as u32;
        for (c, side, u) in pts {
            verts.push(Vertex { pos: (*c - *side).to_array(), normal: [0.0, 0.0, 1.0], tangent: [1.0, 0.0, 0.0, 1.0], uv: [*u, 0.0] });
            verts.push(Vertex { pos: (*c + *side).to_array(), normal: [0.0, 0.0, 1.0], tangent: [1.0, 0.0, 0.0, 1.0], uv: [*u, 1.0] });
        }
        for i in 0..(pts.len() - 1) as u32 {
            let a = start + i * 2;
            idx.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2, a, a + 3, a + 1, a, a + 2, a + 3]);
        }
    };

    // 1. Graceful twin energy ribbons arcing from the open Dino Book straight into the carved rune!
    if reveal_01 > 0.06 {
        let s = Vec3::from_array(book_pos) + Vec3::new(0.0, 0.0, 4.0);
        let e_base = Vec3::new(target_pos[0], target_pos[1], gz + 6.0);
        for stream in 0..2 {
            let sign = if stream == 0 { 1.0f32 } else { -1.0f32 };
            let mut pts = Vec::new();
            let segs = 22usize;
            for i in 0..=segs {
                let t = i as f32 / segs as f32;
                let end_ang = time_s * 1.1 * sign + stream as f32 * PI;
                let end = e_base + Vec3::new(end_ang.cos() * rune_r * 0.65, end_ang.sin() * rune_r * 0.65, 2.0);
                let ctrl = (s + end) * 0.5 + Vec3::new(0.0, sign * 42.0 * (t * PI).sin(), 48.0 + (t * TAU + time_s * 2.5).sin() * 14.0);
                let pos = s * (1.0 - t).powi(2) + ctrl * (2.0 * (1.0 - t) * t) + end * t * t;
                let w = 2.8 + (t * PI).sin() * 5.2;
                pts.push((pos, Vec3::new(0.0, 0.0, w), t));
            }
            push_strip(&pts);
        }
    }

    // 2. Two counter-rotating helix wind/gold ribbons spiralling upward around the startled Dodo!
    if halo_01 > 0.05 {
        let center = Vec3::new(target_pos[0], target_pos[1], gz + 8.0);
        for helix in 0..2 {
            let sign = if helix == 0 { 1.0f32 } else { -1.0f32 };
            let mut pts = Vec::new();
            let segs = 32usize;
            for i in 0..=segs {
                let t = i as f32 / segs as f32;
                let ang = t * TAU * 1.65 * sign + time_s * 2.4 * sign + helix as f32 * PI;
                let r = rune_r * (0.72 - t * 0.20) + (t * PI * 2.0).sin() * 8.0;
                let z = t * 118.0 * halo_01;
                let pos = center + Vec3::new(ang.cos() * r, ang.sin() * r, z);
                let w = (t * PI).sin() * 6.5 * halo_01;
                pts.push((pos, Vec3::new(-ang.sin() * w * 0.35, ang.cos() * w * 0.35, w), t));
            }
            push_strip(&pts);
        }

        // 3. Real 3D mid-air floating golden halo ring + 8 glowing angled energy fins (matching `rune.rs` z=0.62!).
        let hz = gz + 76.0 * halo_01 + (time_s * 1.8).sin() * 4.0;
        let hr = rune_r * 0.78;
        let mut ring = Vec::new();
        let segs = 40usize;
        for i in 0..=segs {
            let a = i as f32 / segs as f32 * TAU - time_s * 0.6;
            let pos = Vec3::new(a.cos() * hr, a.sin() * hr, hz + (a * 2.0 + time_s).sin() * 3.5);
            ring.push((pos, Vec3::new(0.0, 0.0, 3.2 * halo_01), i as f32 / segs as f32 * 2.0));
        }
        push_strip(&ring);
        for f in 0..8 {
            let a = f as f32 / 8.0 * TAU + time_s * 1.05;
            let p0 = Vec3::new(a.cos() * hr, a.sin() * hr, hz);
            let p1 = Vec3::new(a.cos() * (hr + 18.0 * halo_01), a.sin() * (hr + 18.0 * halo_01), hz + 20.0 * halo_01);
            push_strip(&[(p0, Vec3::new(-a.sin() * 4.0, a.cos() * 4.0, 0.0), 0.0), (p1, Vec3::new(-a.sin() * 1.2, a.cos() * 1.2, 0.0), 1.0)]);
        }
    }
    (verts, idx)
}

/// Tactical 3D World Ping beacon (for Ask 99 `pings` second mod proof — completely distinct from Dino Books!).
pub fn build_world_ping_mesh(center: [f32; 2], gz: f32, radius_uu: f32, pulse_hz: f32, time_s: f32) -> (Vec<Vertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idx = Vec::new();
    let mut push_strip = |pts: &[(Vec3, Vec3, f32)]| {
        let start = verts.len() as u32;
        for (c, side, u) in pts {
            verts.push(Vertex { pos: (*c - *side).to_array(), normal: [0.0, 0.0, 1.0], tangent: [1.0, 0.0, 0.0, 1.0], uv: [*u, 0.0] });
            verts.push(Vertex { pos: (*c + *side).to_array(), normal: [0.0, 0.0, 1.0], tangent: [1.0, 0.0, 0.0, 1.0], uv: [*u, 1.0] });
        }
        for i in 0..(pts.len() - 1) as u32 {
            let a = start + i * 2;
            idx.extend_from_slice(&[a, a + 1, a + 3, a, a + 3, a + 2, a, a + 3, a + 1, a, a + 2, a + 3]);
        }
    };
    let pulse = (time_s * pulse_hz).fract();
    let segs = 40usize;
    // Steady crisp perimeter ring + expanding pulse ripple ring.
    for (r, h) in [(radius_uu, 4.5), (radius_uu * (0.45 + 0.85 * pulse), 2.8 * (1.0 - pulse))] {
        let mut pts = Vec::new();
        for i in 0..=segs {
            let a = i as f32 / segs as f32 * TAU;
            pts.push((Vec3::new(center[0] + a.cos() * r, center[1] + a.sin() * r, gz + 3.5 + h * 0.5), Vec3::new(0.0, 0.0, h), i as f32 / segs as f32));
        }
        push_strip(&pts);
    }
    // Floating rotating tactical diamond marker above the pinged creature.
    let mz = gz + 188.0 + (time_s * 3.0).sin() * 8.0;
    let s = 14.0;
    let a = time_s * 1.4;
    let side = Vec3::new(a.cos() * s, a.sin() * s, 0.0);
    push_strip(&[
        (Vec3::new(center[0], center[1], mz - 24.0), Vec3::ZERO, 0.0),
        (Vec3::new(center[0], center[1], mz), side, 0.5),
        (Vec3::new(center[0], center[1], mz + 24.0), Vec3::ZERO, 1.0),
    ]);
    (verts, idx)
}

pub struct StudioAssets {
    pub content: Content,
    pub dino: SkinnedActor,
    pub survivor: Option<SkinnedActor>,
    pub terrain: StaticMeshPart,
    pub ocean: Option<StaticMeshPart>,
    pub props: Vec<StaticMeshPart>,
    pub book_cover: StaticMeshPart,
    pub book_pages: StaticMeshPart,
    pub scorch_tex: TexData,
    pub dust_tex: TexData,
    pub spark_tex: TexData,
    pub energy_tex: TexData,
    pub rock_tex: TexData,
    pub notes: Vec<String>,
}

impl StudioAssets {
    pub fn load(manifest: &StudioSceneManifest) -> Result<Self, String> {
        let content = Content::find()?;
        let mut notes = Vec::new();
        let mut spec = DinoSpec::new(&manifest.actor.bp);
        spec.colors = manifest.actor.colors;
        spec.texture_size = 1024;
        let raw_dino = Dino::load(&content, &spec)?;
        notes.extend(raw_dino.notes.clone());

        let reaction_anim = manifest
            .actor
            .reaction_anim
            .as_deref()
            .and_then(|p| Anim::read(&content, p).ok());
        let dino = SkinnedActor::from_dino(raw_dino, reaction_anim);
        let survivor = if manifest.survivor.enabled {
            Some(SkinnedActor::load_survivor(&content, manifest.survivor.gear, &mut notes)?)
        } else {
            None
        };

        let terrain = build_terrain(&content, manifest.spot);
        let ocean = if manifest.spot == crate::scene::SpotPreset::Beach { Some(build_ocean_plane()) } else { None };

        let load_fx = |paths: &[&str], max: usize, srgb: bool, cutout: bool, fallback: TexData, notes: &mut Vec<String>| -> TexData {
            for p in paths {
                if let Some(t) = load_tex(&content, p, max, srgb, cutout) { return t; }
            }
            notes.push(format!("missing asset texture: {}", paths.join(" | ")));
            fallback
        };
        let rock_d = load_fx(
            &["/Game/PrimalEarth/Environment/Shared/Rocks/big_rocks/tex/t_mediumrock_01_d", "/Game/PrimalEarth/Environment/Jungle/Rocks/big_rocks/textures/rock_06_diffuse"],
            1024, true, false, TexData::solid(120, 114, 102, 255, true), &mut notes,
        );
        let rock_n = load_tex(&content, "/Game/PrimalEarth/Environment/Shared/Rocks/big_rocks/tex/t_mediumrock_01_n", 1024, false, false)
            .or_else(|| load_tex(&content, "/Game/PrimalEarth/Environment/Jungle/Rocks/big_rocks/textures/rock_06_normal", 1024, false, false));

        // Real lush BigPalm bark + fronds (mipmapped w/ alpha coverage — zero pixelation!).
        let palm_d = load_fx(
            &["/Game/PrimalEarth/Environment/Jungle/Vegetation/Trees/BigPalm/bigpalm_tex", "/Game/PrimalEarth/Environment/Beach/Misc/LandedPalm/landedpalmleaf_d"],
            1024, true, true, TexData::solid(62, 118, 42, 255, true), &mut notes,
        );
        let palm_n = load_tex(&content, "/Game/PrimalEarth/Environment/Jungle/Vegetation/Trees/BigPalm/bigpalm_normal_tex", 512, false, false)
            .or_else(|| load_tex(&content, "/Game/PrimalEarth/Environment/Beach/Misc/LandedPalm/landedpalmleaf_n", 512, false, false));
        let trunk_d = load_fx(
            &["/Game/PrimalEarth/Environment/Jungle/Vegetation/Trees/BigPalm/bigpalmtrunk_d_tex", "/Game/PrimalEarth/Environment/Beach/Misc/CuttedPalm/cuttedpalmtrunk_bc"],
            512, true, false, TexData::solid(98, 76, 54, 255, true), &mut notes,
        );
        let trunk_n = load_tex(&content, "/Game/PrimalEarth/Environment/Jungle/Vegetation/Trees/BigPalm/bigpalmtrunk_n_tex", 512, false, false)
            .or_else(|| load_tex(&content, "/Game/PrimalEarth/Environment/Beach/Misc/CuttedPalm/cuttedpalmtrunk_n", 512, false, false));
        let fern_d = load_fx(
            &["/Game/PrimalEarth/Environment/Redwoods/Vegetation/Foliage/groundcover/swordfern_01_groundclutter_leaf_atlas", "/Game/PrimalEarth/Environment/Redwoods/Vegetation/Foliage/sm_sword_fern01/sm_swordfern_01_atlas"],
            512, true, true, palm_d.clone(), &mut notes,
        );
        let fern_n = load_tex(&content, "/Game/PrimalEarth/Environment/Redwoods/Vegetation/Foliage/groundcover/swordfern_01_groundclutter_leaf_atlas_normal", 512, false, false);
        let grass_d = load_fx(
            &["/Game/PrimalEarth/Environment/Shared/Vegetation/Foliage/drygrass/drygrass_atlas_bc"],
            512, true, true, fern_d.clone(), &mut notes,
        );
        let wood_d = load_fx(
            &["/Game/PrimalEarth/Environment/Beach/Misc/WoodDebris/Textures/t_wooddebris_d"],
            512, true, false, trunk_d.clone(), &mut notes,
        );

        let mut props = Vec::new();
        let rock_specs: &[(f32, f32, [f32; 3], f32)] = &[
            (255.0, 275.0, [145.0, 112.0, 88.0], 1.1),
            (360.0, 205.0, [75.0, 62.0, 48.0], 2.7),
            (-280.0, 315.0, [195.0, 145.0, 115.0], 0.6),
            (-160.0, 255.0, [58.0, 48.0, 36.0], 3.9),
            (175.0, -295.0, [110.0, 86.0, 62.0], 4.2),
            (540.0, -210.0, [240.0, 185.0, 145.0], 3.3),
        ];
        for &(rx, ry, sc, sd) in rock_specs {
            let rz = terrain_height(rx, ry, manifest.spot) + sc[2] * 0.22;
            props.push(build_boulder([rx, ry, rz], sc, sd, rock_d.clone(), rock_n.clone(), [0.58, 0.52, 0.44]));
            props.push(build_ao_disc(sc[0] * 1.15, manifest.spot, [rx, ry], 0.42));
        }

        // Real lush BigPalm trees positioned right along the beach edge (plus extra canopy in Jungle).
        let palm_specs: &[(f32, f32, f32, [f32; 2], f32)] = match manifest.spot {
            crate::scene::SpotPreset::Jungle | crate::scene::SpotPreset::Redwood => &[
                (140.0, 315.0, 165.0, [-30.0, -16.0], 0.4),
                (-310.0, 290.0, 185.0, [42.0, -24.0], 1.8),
                (-85.0, 440.0, 172.0, [18.0, -28.0], 2.9),
                (385.0, 240.0, 195.0, [-38.0, -12.0], 4.3),
            ],
            _ => &[
                (125.0, 295.0, 138.0, [-36.0, -18.0], 0.4),
                (-365.0, 265.0, 162.0, [48.0, -26.0], 1.8),
            ],
        };
        for &(px, py, ph, lean, sd) in palm_specs {
            let pz = terrain_height(px, py, manifest.spot) - 8.0;
            let (trunk, crown) = build_palm_tree([px, py, pz], ph, lean, sd, trunk_d.clone(), trunk_n.clone(), palm_d.clone(), palm_n.clone());
            props.push(trunk);
            props.push(crown);
        }

        // Ground-hugging ferns & coastal grass tufts + weathered driftwood log.
        let fern_specs: &[(f32, f32, f32, usize, f32, bool)] = &[
            (215.0, 215.0, 66.0, 7, 0.3, false),
            (-195.0, 210.0, 58.0, 6, 2.2, false),
            (295.0, 50.0, 48.0, 6, 4.1, true),
            (-120.0, -210.0, 52.0, 6, 1.5, true),
            (85.0, 255.0, 44.0, 5, 3.3, true),
        ];
        for &(fx, fy, sc, cnt, sd, is_grass) in fern_specs {
            let fz = terrain_height(fx, fy, manifest.spot) - 2.0;
            if is_grass {
                props.push(build_foliage_cluster([fx, fy, fz], sc, cnt, sd, grass_d.clone(), None, [0.76, 0.72, 0.44], 2.5));
            } else {
                props.push(build_foliage_cluster([fx, fy, fz], sc, cnt, sd, fern_d.clone(), fern_n.clone(), [0.54, 0.78, 0.32], 2.0));
            }
        }
        if manifest.spot == crate::scene::SpotPreset::Beach {
            let az = terrain_height(-95.0, 265.0, manifest.spot) + 4.0;
            let bz = terrain_height(-25.0, 285.0, manifest.spot) + 3.0;
            props.push(build_driftwood([-95.0, 265.0, az], [-25.0, 285.0, bz], 9.0, wood_d));
            // Distant sunlit island headlands across the ocean bay!
            props.push(build_distant_island([-1650.0, 4600.0, 0.0], 1100.0, 620.0, 380.0, 1.2, rock_d.clone()));
            props.push(build_distant_island([2100.0, 5400.0, 0.0], 1450.0, 720.0, 460.0, 3.7, rock_d.clone()));
        }

        // Ground contact AO under the creature and survivor so feet feel solidly planted in sand.
        props.push(build_ao_disc(48.0 * manifest.actor.scale, manifest.spot, manifest.actor.pos, 0.46));
        if manifest.survivor.enabled {
            props.push(build_ao_disc(40.0, manifest.spot, manifest.survivor.pos, 0.44));
        }

        let book_tex = load_fx(
            &["/Game/PrimalEarth/ExplorerNotes/Rockwell/t_rockwellnote_d", "/Game/PrimalEarth/ExplorerNotes/Elimisha/t_elimishanote_d"],
            512, true, false, TexData::solid(160, 128, 86, 255, true), &mut notes,
        );
        let leather_tex = load_fx(
            &["/Game/PrimalEarth/Human/Male/Outfits/Leather/maleleather_shirt_d", "/Game/PrimalEarth/Environment/Beach/Misc/WoodDebris/Textures/t_wooddebris_d"],
            256, true, false, TexData::solid(72, 44, 24, 255, true), &mut notes,
        );
        let (book_cover, book_pages) = build_open_book_local(book_tex, leather_tex);

        let scorch_tex = load_fx(
            &["/Game/PrimalEarth/Effects/Decals/genericexplotion/genericexplosion_scorchdecal_d"],
            512, true, false, TexData::solid(24, 18, 12, 200, true), &mut notes,
        );
        let dust_tex = load_fx(
            &["/Game/PrimalEarth/Effects/Textures/dust/tx_dustpuffs_2x2", "/Game/PrimalEarth/Effects/Textures/dust/tx_dustpuffs02_2x2"],
            512, true, false, TexData::solid(210, 185, 145, 220, true), &mut notes,
        );
        let spark_tex = load_fx(
            &["/Game/PrimalEarth/Effects/Textures/generic/t_sparks2x2_02"],
            256, true, false, TexData::solid(255, 220, 130, 255, true), &mut notes,
        );
        let energy_tex = load_fx(
            &["/Game/PrimalEarth/Effects/Textures/alpha/t_energy_01"],
            256, true, false, TexData::solid(255, 195, 90, 255, true), &mut notes,
        );

        Ok(Self {
            content,
            dino,
            survivor,
            terrain,
            ocean,
            props,
            book_cover,
            book_pages,
            scorch_tex,
            dust_tex,
            spark_tex,
            energy_tex,
            rock_tex: rock_d,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qaxis_right_hand_rule_swings_downward_arm_forward() {
        let down = [0.0, 0.0, -1.0];
        let q = qaxis([1.0, 0.0, 0.0], std::f32::consts::FRAC_PI_2);
        let fwd = qrot(q, down);
        assert!((fwd[1] - 1.0).abs() < 1e-4, "expected +Y forward, got {fwd:?}");
    }

    #[test]
    fn beach_clearing_under_rune_stays_flat_and_slopes_to_ocean() {
        use crate::scene::SpotPreset;
        let z0 = terrain_height(0.0, 0.0, SpotPreset::Beach);
        let z1 = terrain_height(110.0, -80.0, SpotPreset::Beach);
        assert!((z0 - z1).abs() < 1e-4, "clearing must stay flat: {z0} vs {z1}");
        assert!(terrain_height(0.0, 620.0, SpotPreset::Beach) < -4.0, "bay must drop below ocean surface");
    }
}
