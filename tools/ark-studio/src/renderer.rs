//! `wgpu` V6 PBR GPU renderer for OpenARK Mod Studio:
//! - Full mipmap generation with alpha-coverage preservation + 16x anisotropic filtering
//! - GPU 8-bone vertex skinning (zero CPU vertex loops!)
//! - Pre-baked `GroundOnlyProjector` rune baked ONCE at load + WGSL carved-relief etching shader
//! - Real animated ocean shader, lush BigPalm trees with breeze sway, driftwood, distant islands
//! - True 3D monolith blades, floating halo ring + fins, fractured rock slabs, spiralling ribbons
//! - Dirty-cached `ark-ui` overlay (studio HUD OR live projected shipping `tame_card`!)

use crate::assets::{
    GpuMaterialData, SkinnedActor, SkinnedVertex, StaticMeshPart, StudioAssets, TexData, Vertex,
    build_energy_ribbons_mesh, build_floating_slabs_mesh, build_ground_quad,
    build_monolith_blades_mesh, build_world_ping_mesh, pose_dodo_cue, pose_survivor_casting,
    terrain_height,
};
use crate::manifest::{FxSpec, StudioSceneManifest, UiOverlaySpec};
use crate::scene::{FrameStats, SpeciesFxFrame, SpotPreset};
use ark_mesh_preview::math::Transform;
use ark_ui::color::Color;
use ark_ui::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle};
use ark_ui::geom::FontKind;
use ark_ui::preview::{Fonts, Textures, render_transparent_ss};
use ark_ui::spell_book::glyph_draw::{FlatProjector, GlyphProjector};
use ark_ui::spell_book::glyph_spec_for;
use ark_ui::spell_book::rune::{Rune, RuneBuild, draw_rune_built, stage_scale};
use glam::{Mat4, Quat as GQuat, Vec3, Vec4};
use std::f32::consts::{PI, TAU};
use std::time::Instant;
use ui_raster::Image;
use wgpu::util::DeviceExt;

const SHADOW_SIZE: u32 = 2048;
const RUNE_TEX_SIZE: u32 = 512;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GlobalUniform {
    view_proj: [[f32; 4]; 4],
    light_vp: [[f32; 4]; 4],
    cam_pos: [f32; 4],
    sun_dir: [f32; 4],
    sun_color: [f32; 4],
    fog_color: [f32; 4],
    sky_zenith: [f32; 4],
    sky_horizon: [f32; 4],
    point_pos: [f32; 4],
    point_color: [f32; 4],
    screen: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MatUniform {
    model: [[f32; 4]; 4],
    c0: [f32; 4],
    c1: [f32; 4],
    c2: [f32; 4],
    c3: [f32; 4],
    c4: [f32; 4],
    c5: [f32; 4],
    tint_alpha: [f32; 4],
    emissive_mask: [f32; 4],
    flags: [f32; 4],
    params: [f32; 4],
    extra: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PVert {
    pos: [f32; 3],
    uv: [f32; 2],
    color: [f32; 4],
    local_uv: [f32; 2],
    soft_edge: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SkyUniform {
    inv_vp: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PostUniform {
    params: [f32; 4],
}

pub struct OrbitCam {
    pub target: Vec3,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub dist: f32,
    pub fov_deg: f32,
}

impl OrbitCam {
    pub fn from_spec(spec: crate::manifest::CameraSpec) -> Self {
        Self {
            target: Vec3::from_array(spec.target),
            yaw_deg: spec.yaw_deg,
            pitch_deg: spec.pitch_deg,
            dist: spec.dist,
            fov_deg: spec.fov_deg,
        }
    }

    pub fn eye(&self) -> Vec3 {
        let yaw = self.yaw_deg.to_radians();
        let pitch = self.pitch_deg.to_radians();
        let off = Vec3::new(pitch.cos() * yaw.cos(), pitch.cos() * yaw.sin(), pitch.sin()) * self.dist;
        self.target + off
    }

    pub fn view_proj(&self, aspect: f32) -> (Mat4, Vec3, Vec3, Vec3) {
        let eye = self.eye();
        let forward = (self.target - eye).normalize();
        let right = Vec3::Z.cross(forward).normalize();
        let up = forward.cross(right).normalize();
        let view = Mat4::look_at_lh(eye, self.target, Vec3::Z);
        let proj = Mat4::perspective_lh(self.fov_deg.to_radians(), aspect.max(0.1), 5.0, 18_000.0);
        (proj * view, eye, right, up)
    }
}

/// Projects ONLY flat ground-plane (`lz <= 0.02`) rune strokes so stage 5's 3D blades, mid-air
/// halo ring, and fins are rendered as genuine 3D geometry instead of smashed flat onto the sand!
struct GroundOnlyProjector(FlatProjector);
impl GlyphProjector for GroundOnlyProjector {
    fn project(&self, lx: f32, ly: f32, lz: f32) -> Option<([f32; 2], f32)> {
        // Keep the central carved species emblem (`lz = 0.03..0.04` in `rune.rs`), drop tall 3D parts.
        if lz > 0.06 { return None; }
        self.0.project(lx, ly, 0.0)
    }
    fn is_3d(&self) -> bool { false }
}

/// Generates a full box-filtered mipmap chain with alpha-coverage preservation on cutout assets
/// (Dodo feathers, BigPalm fronds, ferns, grass, hair) so zero speckling/pixelation appears!
fn generate_mips(data: &TexData) -> Vec<(u32, u32, Vec<u8>)> {
    let mut mips = vec![(data.w.max(1), data.h.max(1), data.rgba.clone())];
    let target_cov = if data.alpha_cutout {
        let total = (data.w * data.h).max(1) as f32;
        let solid = data.rgba.chunks_exact(4).filter(|p| p[3] >= 85).count() as f32;
        Some((solid / total).max(0.01))
    } else {
        None
    };

    let srgb_to_lin: [f32; 256] = std::array::from_fn(|i| if data.srgb { (i as f32 / 255.0).powf(2.2) } else { i as f32 / 255.0 });
    let to_enc = |v: f32| {
        let c = v.clamp(0.0, 1.0);
        (if data.srgb { c.sqrt() } else { c } * 255.0).round() as u8
    };

    while mips.last().is_some_and(|(w, h, _)| *w > 1 || *h > 1) {
        let (pw, ph, ref prev) = *mips.last().unwrap();
        let nw = (pw / 2).max(1);
        let nh = (ph / 2).max(1);
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                let (mut r, mut g, mut b, mut a, mut wsum) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
                for dy in 0..2 {
                    for dx in 0..2 {
                        let sx = (x * 2 + dx).min(pw - 1);
                        let sy = (y * 2 + dy).min(ph - 1);
                        let i = ((sy * pw + sx) * 4) as usize;
                        let pa = prev[i + 3] as f32 / 255.0;
                        let w = if data.alpha_cutout { pa.max(0.001) } else { 1.0 };
                        r += srgb_to_lin[usize::from(prev[i])] * w;
                        g += srgb_to_lin[usize::from(prev[i + 1])] * w;
                        b += srgb_to_lin[usize::from(prev[i + 2])] * w;
                        a += pa;
                        wsum += w;
                    }
                }
                let o = ((y * nw + x) * 4) as usize;
                let inv = 1.0 / wsum.max(1e-5);
                next[o] = to_enc(r * inv);
                next[o + 1] = to_enc(g * inv);
                next[o + 2] = to_enc(b * inv);
                next[o + 3] = ((a * 0.25).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        // Preserve cutout foliage/feather silhouette coverage across mips so distant palms stay lush!
        if let Some(cov_goal) = target_cov {
            let mut scale = 1.0f32;
            let count = (nw * nh).max(1) as f32;
            for _ in 0..4 {
                let cov = next.chunks_exact(4).filter(|p| (p[3] as f32 * scale) >= 85.0).count() as f32 / count;
                if cov >= cov_goal * 0.96 || scale >= 2.1 { break; }
                scale *= 1.18;
            }
            if scale > 1.01 {
                for px in next.chunks_exact_mut(4) {
                    px[3] = ((px[3] as f32 * scale).clamp(0.0, 255.0)) as u8;
                }
            }
        }
        mips.push((nw, nh, next));
    }
    mips
}

fn upload_tex_mips(device: &wgpu::Device, queue: &wgpu::Queue, data: &TexData, bytes_acc: &mut u64) -> wgpu::Texture {
    let mips = generate_mips(data);
    let format = if data.srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("studio_tex_mip"),
        size: wgpu::Extent3d { width: data.w.max(1), height: data.h.max(1), depth_or_array_layers: 1 },
        mip_level_count: mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, (w, h, rgba)) in mips.iter().enumerate() {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(*h) },
            wgpu::Extent3d { width: *w, height: *h, depth_or_array_layers: 1 },
        );
        *bytes_acc += (*w as u64) * (*h as u64) * 4;
    }
    tex
}

fn mat_uniform(m: &GpuMaterialData, model: Mat4, mode: f32, opacity: f32, extra: [f32; 4]) -> MatUniform {
    MatUniform {
        model: model.to_cols_array_2d(),
        c0: [m.colors[0][0], m.colors[0][1], m.colors[0][2], 1.0],
        c1: [m.colors[1][0], m.colors[1][1], m.colors[1][2], 1.0],
        c2: [m.colors[2][0], m.colors[2][1], m.colors[2][2], 1.0],
        c3: [m.colors[3][0], m.colors[3][1], m.colors[3][2], 1.0],
        c4: [m.colors[4][0], m.colors[4][1], m.colors[4][2], 1.0],
        c5: [m.colors[5][0], m.colors[5][1], m.colors[5][2], 1.0],
        tint_alpha: [m.tint[0], m.tint[1], m.tint[2], if m.alpha_cutout { 1.0 } else { 0.0 }],
        emissive_mask: [m.emissive[0], m.emissive[1], m.emissive[2], if m.mask.is_some() { 1.0 } else { 0.0 }],
        flags: [if m.normal.is_some() { 1.0 } else { 0.0 }, if m.surface.is_some() { 1.0 } else { 0.0 }, if m.roughness.is_some() { 1.0 } else { 0.0 }, m.metallic],
        params: [m.spec_strength, m.base_roughness, mode, opacity],
        extra,
    }
}

struct GpuMesh {
    vb: wgpu::Buffer,
    ib: wgpu::Buffer,
    index_count: u32,
    bind_group: wgpu::BindGroup,
    cast_shadow: bool,
    mode: u8,
    mat_buf: wgpu::Buffer,
}

fn create_mat_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    mat_buf: &wgpu::Buffer,
    diff: &wgpu::TextureView,
    mask: &wgpu::TextureView,
    nrm: &wgpu::TextureView,
    surf: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mat_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: mat_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(diff) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(mask) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(nrm) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(surf) },
        ],
    })
}

fn create_gpu_mesh(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bgl: &wgpu::BindGroupLayout,
    part: &StaticMeshPart,
    white: &wgpu::TextureView,
    flat_nrm: &wgpu::TextureView,
    opacity: f32,
    tex_bytes: &mut u64,
) -> GpuMesh {
    let diff = upload_tex_mips(device, queue, &part.material.diffuse, tex_bytes).create_view(&Default::default());
    let mask = part.material.mask.as_ref().map(|t| upload_tex_mips(device, queue, t, tex_bytes).create_view(&Default::default()));
    let nrm = part.material.normal.as_ref().map(|t| upload_tex_mips(device, queue, t, tex_bytes).create_view(&Default::default()));
    let surf = part.material.surface.as_ref().or(part.material.roughness.as_ref()).map(|t| upload_tex_mips(device, queue, t, tex_bytes).create_view(&Default::default()));
    let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("mat_u"),
        contents: bytemuck::bytes_of(&mat_uniform(&part.material, Mat4::IDENTITY, part.mode as f32, opacity, [0.0, 0.0, 0.0, part.material.wind_sway])),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });
    let bind_group = create_mat_bg(device, bgl, &mat_buf, &diff, mask.as_ref().unwrap_or(white), nrm.as_ref().unwrap_or(flat_nrm), surf.as_ref().unwrap_or(white));
    let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("mesh_vb"), contents: bytemuck::cast_slice(&part.vertices), usage: wgpu::BufferUsages::VERTEX });
    let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("mesh_ib"), contents: bytemuck::cast_slice(&part.indices), usage: wgpu::BufferUsages::INDEX });
    GpuMesh { vb, ib, index_count: part.indices.len() as u32, bind_group, cast_shadow: part.cast_shadow, mode: part.mode, mat_buf }
}

fn push_billboard(out: &mut Vec<PVert>, center: Vec3, right: Vec3, up: Vec3, half_size: f32, rot: f32, uv0: [f32; 2], uv1: [f32; 2], color: [f32; 4], soft_edge: f32) {
    let (s, c) = rot.sin_cos();
    let r = (right * c + up * s) * half_size;
    let u = (-right * s + up * c) * half_size;
    let p0 = (center - r - u).to_array();
    let p1 = (center + r - u).to_array();
    let p2 = (center + r + u).to_array();
    let p3 = (center - r + u).to_array();
    out.extend_from_slice(&[
        PVert { pos: p0, uv: [uv0[0], uv1[1]], color, local_uv: [0.0, 1.0], soft_edge },
        PVert { pos: p1, uv: [uv1[0], uv1[1]], color, local_uv: [1.0, 1.0], soft_edge },
        PVert { pos: p2, uv: [uv1[0], uv0[1]], color, local_uv: [1.0, 0.0], soft_edge },
        PVert { pos: p0, uv: [uv0[0], uv1[1]], color, local_uv: [0.0, 1.0], soft_edge },
        PVert { pos: p2, uv: [uv1[0], uv0[1]], color, local_uv: [1.0, 0.0], soft_edge },
        PVert { pos: p3, uv: [uv0[0], uv0[1]], color, local_uv: [0.0, 0.0], soft_edge },
    ]);
}

/// Bakes `GroundOnlyProjector` rune base + glow ONCE per species/stage/shiny (0 ms CPU per frame!).
fn bake_rune_ground_textures(class_name: &str, stage: u8, shiny: bool, textures: &Textures, fonts: &Fonts) -> (TexData, TexData) {
    let spec = glyph_spec_for(class_name, None);
    let s = RUNE_TEX_SIZE as f32;
    let proj = GroundOnlyProjector(FlatProjector { cx: s * 0.5, cy: s * 0.5, radius: s * 0.255 });
    let mut full = DrawList::new(s, s);
    draw_rune_built(&mut full, Rune::Dino { spec: &spec, stage, shiny }, &proj, s * 0.255, 0.0, RuneBuild::default());
    let mut base_list = DrawList::new(s, s);
    let mut glow_list = DrawList::new(s, s);
    for cmd in full.cmds {
        match &cmd {
            DrawCmd::Triangle { blend: BlendMode::Additive, .. } | DrawCmd::Rect { blend: BlendMode::Additive, .. } => glow_list.cmds.push(cmd),
            _ => base_list.cmds.push(cmd),
        }
    }
    let base_img = render_transparent_ss(&base_list, textures, fonts, 2);
    let mut glow_img = render_transparent_ss(&glow_list, textures, fonts, 2);
    // Tone down the soft radial center glow wash so the carved Dodo glyph emblem reads razor-sharp!
    let (cw, ch) = (glow_img.w as f32, glow_img.h as f32);
    for y in 0..glow_img.h {
        for x in 0..glow_img.w {
            let dx = (x as f32 + 0.5) / cw * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / ch * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            if r < 0.36 {
                let i = ((y * glow_img.w + x) * 4) as usize;
                let a = glow_img.rgba[i + 3];
                if a < 185 {
                    glow_img.rgba[i + 3] = (a as f32 * 0.25) as u8;
                }
            }
        }
    }
    (
        TexData { w: base_img.w, h: base_img.h, rgba: base_img.rgba, srgb: true, alpha_cutout: false },
        TexData { w: glow_img.w, h: glow_img.h, rgba: glow_img.rgba, srgb: true, alpha_cutout: false },
    )
}

fn spot_lighting(spot: SpotPreset) -> ([f32; 4], [f32; 4], [f32; 4], [f32; 4], [f32; 4]) {
    match spot {
        SpotPreset::Beach => (
            [-0.44, -0.52, 0.73, 3.25],
            [1.0, 0.91, 0.73, 0.85],
            [0.54, 0.74, 0.94, 0.000055],
            [0.10, 0.36, 0.86, 0.19],
            [0.44, 0.72, 0.95, 0.0],
        ),
        SpotPreset::Jungle => (
            [-0.42, -0.54, 0.73, 2.95],
            [0.98, 0.96, 0.80, 0.88],
            [0.24, 0.38, 0.24, 0.00018],
            [0.14, 0.32, 0.20, 0.22],
            [0.42, 0.62, 0.38, 1.0],
        ),
        SpotPreset::Redwood => (
            [-0.36, -0.45, 0.82, 2.55],
            [1.0, 0.86, 0.66, 0.92],
            [0.44, 0.42, 0.34, 0.00045],
            [0.24, 0.30, 0.26, 0.32],
            [0.64, 0.58, 0.46, 2.0],
        ),
        SpotPreset::Cave => (
            [-0.25, -0.35, 0.90, 0.40],
            [0.45, 0.58, 0.82, 1.15],
            [0.03, 0.04, 0.06, 0.00075],
            [0.05, 0.07, 0.12, 0.22],
            [0.09, 0.11, 0.18, 3.0],
        ),
    }
}

pub struct StudioRenderer {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub width: u32,
    pub height: u32,
    hdr_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    shadow_view: wgpu::TextureView,
    ui_tex: wgpu::Texture,
    out_tex: wgpu::Texture,
    global_buf: wgpu::Buffer,
    shadow_global_bg: wgpu::BindGroup,
    global_bg: wgpu::BindGroup,
    sky_buf: wgpu::Buffer,
    sky_bg: wgpu::BindGroup,
    post_buf: wgpu::Buffer,
    post_bg: wgpu::BindGroup,
    shadow_pipe: wgpu::RenderPipeline,
    shadow_skinned_pipe: wgpu::RenderPipeline,
    sky_pipe: wgpu::RenderPipeline,
    pbr_pipe: wgpu::RenderPipeline,
    pbr_skinned_pipe: wgpu::RenderPipeline,
    ocean_pipe: wgpu::RenderPipeline,
    decal_pipe: wgpu::RenderPipeline,
    add_pipe: wgpu::RenderPipeline,
    part_alpha_pipe: wgpu::RenderPipeline,
    part_add_pipe: wgpu::RenderPipeline,
    post_pipe: wgpu::RenderPipeline,
    // Persistent static + ocean + book meshes
    static_meshes: Vec<GpuMesh>,
    ocean_mesh: Option<GpuMesh>,
    book_cover_mesh: GpuMesh,
    book_pages_mesh: GpuMesh,
    book_cover_mat: GpuMaterialData,
    book_pages_mat: GpuMaterialData,
    // GPU-skinned actors + persistent 192-bone uniform buffers
    dino_meshes: Vec<GpuMesh>,
    dino_bone_buf: wgpu::Buffer,
    dino_bone_bg: wgpu::BindGroup,
    survivor_meshes: Vec<GpuMesh>,
    surv_bone_buf: wgpu::Buffer,
    surv_bone_bg: wgpu::BindGroup,
    // Pre-baked etched ground rune & scorch decal
    scorch_mesh: GpuMesh,
    rune_mesh: GpuMesh,
    rune_dummy_mat: GpuMaterialData,
    // Dynamic 3D FX buffers (zero per-frame allocations!)
    monolith_vb: wgpu::Buffer,
    monolith_ib: wgpu::Buffer,
    monolith_bg: wgpu::BindGroup,
    monolith_mat_buf: wgpu::Buffer,
    slabs_vb: wgpu::Buffer,
    slabs_ib: wgpu::Buffer,
    slabs_bg: wgpu::BindGroup,
    ribbon_vb: wgpu::Buffer,
    ribbon_ib: wgpu::Buffer,
    ribbon_bg: wgpu::BindGroup,
    ribbon_mat_buf: wgpu::Buffer,
    // Particles
    dust_bg: wgpu::BindGroup,
    spark_bg: wgpu::BindGroup,
    energy_bg: wgpu::BindGroup,
    dust_vb: wgpu::Buffer,
    spark_vb: wgpu::Buffer,
    energy_vb: wgpu::Buffer,
    // Cached UI overlay
    ui_fonts: Fonts,
    ui_textures: Textures,
    last_ui_key: String,
    tex_bytes: u64,
    last_gpu_ms: f32,
}

impl StudioRenderer {
    pub fn new(assets: &StudioAssets, manifest: &StudioSceneManifest, width: u32, height: u32, window: Option<std::sync::Arc<winit::window::Window>>) -> Result<(Self, Option<wgpu::Surface<'static>>), String> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN | wgpu::Backends::METAL;
        let instance = wgpu::Instance::new(desc);
        let surface = match window {
            Some(w) => Some(instance.create_surface(w).map_err(|e| format!("create_surface: {e}"))?),
            None => None,
        };
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: surface.as_ref(),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("request_adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ark_studio_device"),
            ..Default::default()
        }))
        .map_err(|e| format!("request_device: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ark_studio_wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let hdr_format = wgpu::TextureFormat::Rgba16Float;
        let out_format = wgpu::TextureFormat::Rgba8Unorm;
        let depth_format = wgpu::TextureFormat::Depth32Float;

        let lin_samp = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let clamp_samp = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let shadow_samp = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow_map"),
            size: wgpu::Extent3d { width: SHADOW_SIZE, height: SHADOW_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: depth_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
        });
        let shadow_view = shadow_tex.create_view(&Default::default());
        let hdr_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hdr_color"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: hdr_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
        });
        let hdr_view = hdr_tex.create_view(&Default::default());
        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("main_depth"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: depth_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&Default::default());
        let out_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("out_rgba"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: out_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[],
        });
        let ui_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui_overlay"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[],
        });
        let ui_view = ui_tex.create_view(&Default::default());

        let mut tex_bytes = 0u64;
        let white_view = upload_tex_mips(&device, &queue, &TexData::solid(255, 255, 255, 255, false), &mut tex_bytes).create_view(&Default::default());
        let flat_nrm_view = upload_tex_mips(&device, &queue, &TexData::solid(128, 128, 255, 255, false), &mut tex_bytes).create_view(&Default::default());

        let shadow_global_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow_global_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None }],
        });
        let global_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("global_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison), count: None },
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let mat_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mat_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 4, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
            ],
        });
        let bone_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bone_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None }],
        });
        let sky_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None }],
        });
        let particle_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("part_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None }],
        });
        let post_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
            ],
        });

        let global_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("global_u"), size: std::mem::size_of::<GlobalUniform>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let shadow_global_bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("shadow_gbg"), layout: &shadow_global_bgl, entries: &[wgpu::BindGroupEntry { binding: 0, resource: global_buf.as_entire_binding() }] });
        let global_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("global_bg"), layout: &global_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: global_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&shadow_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&shadow_samp) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&lin_samp) },
            ],
        });
        let sky_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sky_u"), size: std::mem::size_of::<SkyUniform>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let sky_bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("sky_bg"), layout: &sky_bgl, entries: &[wgpu::BindGroupEntry { binding: 0, resource: sky_buf.as_entire_binding() }] });
        let post_buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("post_u"), size: std::mem::size_of::<PostUniform>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let post_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post_bg"), layout: &post_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&hdr_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&ui_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&clamp_samp) },
                wgpu::BindGroupEntry { binding: 3, resource: post_buf.as_entire_binding() },
            ],
        });

        let mesh_vbl = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 40, shader_location: 3 },
            ],
        };
        let skinned_vbl = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<SkinnedVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 40, shader_location: 3 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint32x4, offset: 48, shader_location: 4 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 64, shader_location: 5 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint32x4, offset: 80, shader_location: 6 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 96, shader_location: 7 },
            ],
        };
        let p_vbl = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<PVert>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 12, shader_location: 1 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 20, shader_location: 2 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 36, shader_location: 3 },
                wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 44, shader_location: 4 },
            ],
        };

        let shadow_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("shadow_pl"), bind_group_layouts: &[Some(&shadow_global_bgl), Some(&mat_bgl)], immediate_size: 0 });
        let shadow_sk_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("shadow_sk_pl"), bind_group_layouts: &[Some(&shadow_global_bgl), Some(&mat_bgl), Some(&bone_bgl)], immediate_size: 0 });
        let mesh_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mesh_pl"), bind_group_layouts: &[Some(&global_bgl), Some(&mat_bgl)], immediate_size: 0 });
        let mesh_sk_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("mesh_sk_pl"), bind_group_layouts: &[Some(&global_bgl), Some(&mat_bgl), Some(&bone_bgl)], immediate_size: 0 });
        let sky_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("sky_pl"), bind_group_layouts: &[Some(&global_bgl), Some(&sky_bgl)], immediate_size: 0 });
        let part_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("part_pl"), bind_group_layouts: &[Some(&global_bgl), Some(&particle_bgl)], immediate_size: 0 });
        let post_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("post_pl"), bind_group_layouts: &[Some(&post_bgl)], immediate_size: 0 });

        let ds_write = Some(wgpu::DepthStencilState { format: depth_format, depth_write_enabled: Some(true), depth_compare: Some(wgpu::CompareFunction::LessEqual), stencil: Default::default(), bias: Default::default() });
        let ds_read = Some(wgpu::DepthStencilState { format: depth_format, depth_write_enabled: Some(false), depth_compare: Some(wgpu::CompareFunction::LessEqual), stencil: Default::default(), bias: Default::default() });

        let shadow_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow_pipe"), layout: Some(&shadow_pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_shadow"), buffers: &[Some(mesh_vbl.clone())], compilation_options: Default::default() },
            fragment: None, primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState { format: depth_format, depth_write_enabled: Some(true), depth_compare: Some(wgpu::CompareFunction::Less), stencil: Default::default(), bias: Default::default() }),
            multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let shadow_skinned_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow_sk_pipe"), layout: Some(&shadow_sk_pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_shadow_skinned"), buffers: &[Some(skinned_vbl.clone())], compilation_options: Default::default() },
            fragment: None, primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState { format: depth_format, depth_write_enabled: Some(true), depth_compare: Some(wgpu::CompareFunction::Less), stencil: Default::default(), bias: Default::default() }),
            multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let sky_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sky_pipe"), layout: Some(&sky_pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_fullscreen"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs_sky"), targets: &[Some(hdr_format.into())], compilation_options: Default::default() }),
            primitive: Default::default(), depth_stencil: ds_read.clone(), multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let mk_mesh_pipe = |label: &str, pl: &wgpu::PipelineLayout, vs: &str, fs: &str, vbl: &wgpu::VertexBufferLayout<'_>, blend: Option<wgpu::BlendState>, depth_write: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label), layout: Some(pl),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some(vs), buffers: &[Some(vbl.clone())], compilation_options: Default::default() },
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some(fs), targets: &[Some(wgpu::ColorTargetState { format: hdr_format, blend, write_mask: wgpu::ColorWrites::ALL })], compilation_options: Default::default() }),
                primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                depth_stencil: if depth_write { ds_write.clone() } else { ds_read.clone() },
                multisample: Default::default(), multiview_mask: None, cache: None,
            })
        };
        let add_blend = wgpu::BlendState {
            color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add },
            alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add },
        };
        let pbr_pipe = mk_mesh_pipe("pbr_pipe", &mesh_pl, "vs_main", "fs_main", &mesh_vbl, None, true);
        let pbr_skinned_pipe = mk_mesh_pipe("pbr_sk_pipe", &mesh_sk_pl, "vs_skinned", "fs_main", &skinned_vbl, None, true);
        let ocean_pipe = mk_mesh_pipe("ocean_pipe", &mesh_pl, "vs_main", "fs_ocean", &mesh_vbl, Some(wgpu::BlendState::ALPHA_BLENDING), false);
        let decal_pipe = mk_mesh_pipe("decal_pipe", &mesh_pl, "vs_main", "fs_main", &mesh_vbl, Some(wgpu::BlendState::ALPHA_BLENDING), false);
        let add_pipe = mk_mesh_pipe("add_pipe", &mesh_pl, "vs_main", "fs_main", &mesh_vbl, Some(add_blend), false);

        let mk_part_pipe = |label: &str, blend: wgpu::BlendState| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label), layout: Some(&part_pl),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_particle"), buffers: &[Some(p_vbl.clone())], compilation_options: Default::default() },
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs_particle"), targets: &[Some(wgpu::ColorTargetState { format: hdr_format, blend: Some(blend), write_mask: wgpu::ColorWrites::ALL })], compilation_options: Default::default() }),
                primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                depth_stencil: ds_read.clone(), multisample: Default::default(), multiview_mask: None, cache: None,
            })
        };
        let part_alpha_pipe = mk_part_pipe("part_alpha", wgpu::BlendState::ALPHA_BLENDING);
        let part_add_pipe = mk_part_pipe("part_add", add_blend);
        let post_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("post_pipe"), layout: Some(&post_pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_fullscreen"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs_post"), targets: &[Some(out_format.into())], compilation_options: Default::default() }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache: None,
        });

        let mut static_meshes = vec![create_gpu_mesh(&device, &queue, &mat_bgl, &assets.terrain, &white_view, &flat_nrm_view, 1.0, &mut tex_bytes)];
        for p in &assets.props {
            static_meshes.push(create_gpu_mesh(&device, &queue, &mat_bgl, p, &white_view, &flat_nrm_view, 1.0, &mut tex_bytes));
        }
        let ocean_mesh = assets.ocean.as_ref().map(|o| create_gpu_mesh(&device, &queue, &mat_bgl, o, &white_view, &flat_nrm_view, 1.0, &mut tex_bytes));
        let book_cover_mat = assets.book_cover.material.clone();
        let book_pages_mat = assets.book_pages.material.clone();
        let book_cover_mesh = create_gpu_mesh(&device, &queue, &mat_bgl, &assets.book_cover, &white_view, &flat_nrm_view, 1.0, &mut tex_bytes);
        let book_pages_mesh = create_gpu_mesh(&device, &queue, &mat_bgl, &assets.book_pages, &white_view, &flat_nrm_view, 1.0, &mut tex_bytes);

        let build_actor_gpu = |actor: &SkinnedActor, tb: &mut u64| -> Vec<GpuMesh> {
            let mut out = Vec::new();
            for (pi, p) in actor.parts.iter().enumerate() {
                let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("actor_sk_vb"),
                    contents: bytemuck::cast_slice(&actor.skinned_verts[pi]),
                    usage: wgpu::BufferUsages::VERTEX,
                });
                for sec in &p.mesh.sections {
                    let Some(m) = actor.materials[pi].get(sec.material) else { continue };
                    let diff = upload_tex_mips(&device, &queue, &m.diffuse, tb).create_view(&Default::default());
                    let mask = m.mask.as_ref().map(|t| upload_tex_mips(&device, &queue, t, tb).create_view(&Default::default()));
                    let nrm = m.normal.as_ref().map(|t| upload_tex_mips(&device, &queue, t, tb).create_view(&Default::default()));
                    let surf = m.surface.as_ref().or(m.roughness.as_ref()).map(|t| upload_tex_mips(&device, &queue, t, tb).create_view(&Default::default()));
                    let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("actor_mat"),
                        contents: bytemuck::bytes_of(&mat_uniform(m, Mat4::IDENTITY, 0.0, 1.0, [0.0; 4])),
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    });
                    let bind_group = create_mat_bg(&device, &mat_bgl, &mat_buf, &diff, mask.as_ref().unwrap_or(&white_view), nrm.as_ref().unwrap_or(&flat_nrm_view), surf.as_ref().unwrap_or(&white_view));
                    let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("actor_ib"), contents: bytemuck::cast_slice(&p.mesh.indices[sec.indices.clone()]), usage: wgpu::BufferUsages::INDEX });
                    out.push(GpuMesh { vb: vb.clone(), ib, index_count: sec.indices.len() as u32, bind_group, cast_shadow: true, mode: 0, mat_buf });
                }
            }
            out
        };

        let bone_buf_size = (192 * std::mem::size_of::<[[f32; 4]; 4]>()) as u64;
        let mk_bone_pair = |label: &str| {
            let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: bone_buf_size, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some(label), layout: &bone_bgl, entries: &[wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }] });
            (buf, bg)
        };
        let (dino_bone_buf, dino_bone_bg) = mk_bone_pair("dino_bones");
        let (surv_bone_buf, surv_bone_bg) = mk_bone_pair("surv_bones");
        let dino_meshes = build_actor_gpu(&assets.dino, &mut tex_bytes);
        let survivor_meshes = assets.survivor.as_ref().map(|s| build_actor_gpu(s, &mut tex_bytes)).unwrap_or_default();

        // Pre-baked etched ground rune & scorch decal (0 ms CPU per frame!).
        let ui_fonts = Fonts::system();
        let ui_tex_dir = std::env::var_os("OPENARK_UI_TEXTURES")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join(".cache").join("openark").join("ui-textures")));
        let ui_textures = Textures::load(ui_tex_dir.as_deref());
        let (stage, shiny) = match manifest.fx {
            FxSpec::DinoDiscover { stage, shiny, .. } => (stage, shiny),
            _ => (1, false),
        };
        let (rune_base_td, rune_glow_td) = bake_rune_ground_textures(&manifest.actor.class_name, stage, shiny, &ui_textures, &ui_fonts);
        let rune_base_v = upload_tex_mips(&device, &queue, &rune_base_td, &mut tex_bytes).create_view(&Default::default());
        let rune_glow_v = upload_tex_mips(&device, &queue, &rune_glow_td, &mut tex_bytes).create_view(&Default::default());

        let scorch_part = build_ground_quad(manifest.actor.pos, 200.0, 0.5, manifest.spot, assets.scorch_tex.clone(), None, 4, [0.0; 3], [0.22, 0.14, 0.08]);
        let scorch_mesh = create_gpu_mesh(&device, &queue, &mat_bgl, &scorch_part, &white_view, &flat_nrm_view, 0.0, &mut tex_bytes);

        let rune_dummy_mat = GpuMaterialData {
            diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None,
            colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.0, base_roughness: 1.0, metallic: 0.0,
            emissive: [0.0; 3], tint: [1.08, 0.86, 0.44], wind_sway: 0.0,
        };
        let rune_quad = build_ground_quad(manifest.actor.pos, 186.0, 1.05, manifest.spot, TexData::solid(255, 255, 255, 0, true), None, 7, [0.0; 3], [1.0; 3]);
        let rune_mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rune_mat"),
            contents: bytemuck::bytes_of(&mat_uniform(&rune_dummy_mat, Mat4::IDENTITY, 7.0, 1.0, [0.0; 4])),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let rune_bg = create_mat_bg(&device, &mat_bgl, &rune_mat_buf, &rune_base_v, &rune_glow_v, &flat_nrm_view, &white_view);
        let rune_vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("rune_vb"), contents: bytemuck::cast_slice(&rune_quad.vertices), usage: wgpu::BufferUsages::VERTEX });
        let rune_ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("rune_ib"), contents: bytemuck::cast_slice(&rune_quad.indices), usage: wgpu::BufferUsages::INDEX });
        let rune_mesh = GpuMesh { vb: rune_vb, ib: rune_ib, index_count: rune_quad.indices.len() as u32, bind_group: rune_bg, cast_shadow: false, mode: 7, mat_buf: rune_mat_buf };

        // Dynamic 3D FX buffers (obsidian monolith blades, fractured sandstone slabs, volumetric ribbons).
        let rock_view = upload_tex_mips(&device, &queue, &assets.rock_tex, &mut tex_bytes).create_view(&Default::default());
        let energy_view = upload_tex_mips(&device, &queue, &assets.energy_tex, &mut tex_bytes).create_view(&Default::default());

        let monolith_vb = device.create_buffer(&wgpu::BufferDescriptor { label: Some("mono_vb"), size: (512 * std::mem::size_of::<Vertex>()) as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let monolith_ib = device.create_buffer(&wgpu::BufferDescriptor { label: Some("mono_ib"), size: (1024 * 4) as u64, usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let monolith_mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mono_mat"),
            contents: bytemuck::bytes_of(&mat_uniform(&GpuMaterialData {
                diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None,
                colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.65, base_roughness: 0.38, metallic: 0.28,
                emissive: [1.55, 0.96, 0.26], tint: [0.22, 0.19, 0.18], wind_sway: 0.0,
            }, Mat4::IDENTITY, 5.0, 1.0, [0.0; 4])),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let monolith_bg = create_mat_bg(&device, &mat_bgl, &monolith_mat_buf, &rock_view, &white_view, &flat_nrm_view, &white_view);

        let slabs_vb = device.create_buffer(&wgpu::BufferDescriptor { label: Some("slabs_vb"), size: (1024 * std::mem::size_of::<Vertex>()) as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let slabs_ib = device.create_buffer(&wgpu::BufferDescriptor { label: Some("slabs_ib"), size: (2048 * 4) as u64, usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let slabs_mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("slabs_mat"),
            contents: bytemuck::bytes_of(&mat_uniform(&GpuMaterialData {
                diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None,
                colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.22, base_roughness: 0.85, metallic: 0.0,
                emissive: [0.0; 3], tint: [0.68, 0.56, 0.42], wind_sway: 0.0,
            }, Mat4::IDENTITY, 0.0, 1.0, [0.0; 4])),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let slabs_bg = create_mat_bg(&device, &mat_bgl, &slabs_mat_buf, &rock_view, &white_view, &flat_nrm_view, &white_view);

        let ribbon_vb = device.create_buffer(&wgpu::BufferDescriptor { label: Some("rib_vb"), size: (2048 * std::mem::size_of::<Vertex>()) as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let ribbon_ib = device.create_buffer(&wgpu::BufferDescriptor { label: Some("rib_ib"), size: (4096 * 4) as u64, usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let ribbon_mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rib_mat"),
            contents: bytemuck::bytes_of(&mat_uniform(&GpuMaterialData {
                diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None,
                colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.0, base_roughness: 1.0, metallic: 0.0,
                emissive: [0.0; 3], tint: [1.35, 0.92, 0.34], wind_sway: 0.0,
            }, Mat4::IDENTITY, 2.0, 0.65, [0.0; 4])),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let ribbon_bg = create_mat_bg(&device, &mat_bgl, &ribbon_mat_buf, &energy_view, &white_view, &flat_nrm_view, &white_view);

        let mk_p_bg = |data: &TexData, tb: &mut u64| {
            let v = upload_tex_mips(&device, &queue, data, tb).create_view(&Default::default());
            device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("p_bg"), layout: &particle_bgl, entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&v) }] })
        };
        let dust_bg = mk_p_bg(&assets.dust_tex, &mut tex_bytes);
        let spark_bg = mk_p_bg(&assets.spark_tex, &mut tex_bytes);
        let energy_bg = mk_p_bg(&assets.energy_tex, &mut tex_bytes);
        let mk_p_vb = || device.create_buffer(&wgpu::BufferDescriptor { label: Some("p_vb"), size: (6 * 256 * std::mem::size_of::<PVert>()) as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let (dust_vb, spark_vb, energy_vb) = (mk_p_vb(), mk_p_vb(), mk_p_vb());

        Ok((
            Self {
                device, queue, width, height, hdr_view, depth_view, shadow_view, ui_tex, out_tex,
                global_buf, shadow_global_bg, global_bg, sky_buf, sky_bg, post_buf, post_bg,
                shadow_pipe, shadow_skinned_pipe, sky_pipe, pbr_pipe, pbr_skinned_pipe, ocean_pipe, decal_pipe, add_pipe, part_alpha_pipe, part_add_pipe, post_pipe,
                static_meshes, ocean_mesh, book_cover_mesh, book_pages_mesh, book_cover_mat, book_pages_mat,
                dino_meshes, dino_bone_buf, dino_bone_bg, survivor_meshes, surv_bone_buf, surv_bone_bg,
                scorch_mesh, rune_mesh, rune_dummy_mat,
                monolith_vb, monolith_ib, monolith_bg, monolith_mat_buf,
                slabs_vb, slabs_ib, slabs_bg,
                ribbon_vb, ribbon_ib, ribbon_bg, ribbon_mat_buf,
                dust_bg, spark_bg, energy_bg, dust_vb, spark_vb, energy_vb,
                ui_fonts, ui_textures, last_ui_key: String::new(), tex_bytes, last_gpu_ms: 0.0,
            },
            surface,
        ))
    }

    pub fn render_frame(&mut self, assets: &StudioAssets, manifest: &StudioSceneManifest, cam: &OrbitCam, fx: &SpeciesFxFrame, show_hud: bool) -> FrameStats {
        let t0 = Instant::now();
        let gz = terrain_height(manifest.actor.pos[0], manifest.actor.pos[1], manifest.spot);
        let (view_proj, eye, cam_right, cam_up) = cam.view_proj(self.width as f32 / self.height.max(1) as f32);
        let inv_vp = view_proj.inverse();
        let (sun_dir, sun_color, fog_color, sky_zenith, sky_horizon) = spot_lighting(manifest.spot);
        let sun_v = Vec3::new(sun_dir[0], sun_dir[1], sun_dir[2]).normalize();
        let light_target = Vec3::new(manifest.actor.pos[0] * 0.5 - 40.0, 0.0, gz + 40.0);
        let light_eye = light_target + sun_v * 950.0;
        let light_view = Mat4::look_at_lh(light_eye, light_target, Vec3::Z);
        let light_proj = Mat4::orthographic_lh(-520.0, 520.0, -520.0, 520.0, 100.0, 2400.0);
        let light_vp = light_proj * light_view;

        // GPU skinning matrix upload for the creature (~0.04 ms CPU!).
        let dino_yaw = manifest.actor.yaw_deg.to_radians() * 0.5;
        let dino_world = Transform { rot: [0.0, 0.0, dino_yaw.sin(), dino_yaw.cos()], pos: [manifest.actor.pos[0], manifest.actor.pos[1], gz], scale: [manifest.actor.scale; 3] };
        let dino_bm = assets.dino.bone_matrices(fx.time_s, fx.reaction_blend_01, dino_world, |bones, cs| {
            pose_dodo_cue(bones, cs, fx.dino_anim_cue.head_yaw, fx.dino_anim_cue.head_pitch, fx.dino_anim_cue.hop_cm);
        });
        self.queue.write_buffer(&self.dino_bone_buf, 0, bytemuck::cast_slice(&*dino_bm));

        // Optional survivor GPU skinning + persistent leather book matrix transform.
        let mut book_anchor = [manifest.survivor.pos[0] + 34.0, manifest.survivor.pos[1] + 10.0, gz + 114.0];
        let mut has_book = false;
        if let Some(surv) = &assets.survivor {
            let sx = manifest.survivor.pos[0];
            let sy = manifest.survivor.pos[1];
            let sz = terrain_height(sx, sy, manifest.spot);
            let syaw = manifest.survivor.yaw_deg.to_radians() * 0.5;
            let surv_world = Transform { rot: [0.0, 0.0, syaw.sin(), syaw.cos()], pos: [sx, sy, sz], scale: [1.0; 3] };
            let surv_bm = surv.bone_matrices(fx.time_s, 0.0, surv_world, |bones, cs| {
                let (bpos, _, _) = pose_survivor_casting(bones, cs, fx.progress_01, fx.time_s);
                let full = Transform::compose(&surv_world, &surv.component);
                book_anchor = full.point(bpos);
            });
            self.queue.write_buffer(&self.surv_bone_buf, 0, bytemuck::cast_slice(&*surv_bm));

            if manifest.survivor.held_book {
                has_book = true;
                let book_rot = GQuat::from_rotation_z((manifest.survivor.yaw_deg - 90.0).to_radians()) * GQuat::from_rotation_x(-0.22);
                let book_model = Mat4::from_rotation_translation(book_rot, Vec3::from_array(book_anchor));
                self.queue.write_buffer(&self.book_cover_mesh.mat_buf, 0, bytemuck::bytes_of(&mat_uniform(&self.book_cover_mat, book_model, 0.0, 1.0, [0.0; 4])));
                self.queue.write_buffer(&self.book_pages_mesh.mat_buf, 0, bytemuck::bytes_of(&mat_uniform(&self.book_pages_mat, book_model, 0.0, 1.0, [0.0; 4])));
            }
        }

        // Dynamic FX update: either Dino Books discovery OR World Ping beacon!
        let (mut mono_i_len, mut slabs_i_len, mut rib_i_len) = (0u32, 0u32, 0u32);
        let mut dust = Vec::new();
        let mut sparks = Vec::new();
        let mut energy = Vec::new();
        let mut gc = fx.ground_break.ground_glow_rgb;
        let mut light_int = fx.ground_break.ground_light_intensity;
        let mut light_rad = fx.ground_break.light_radius_uu;
        let mut draw_rune = false;

        match manifest.fx {
            FxSpec::DinoDiscover { stage, shiny, .. } => {
                draw_rune = true;
                let p = fx.progress_01;
                let rune_r = 128.0 * stage_scale(stage);
                let reveal = ((p - 0.04) / 0.56).clamp(0.0, 1.0);
                let rise = ((p - 0.36) / 0.32).clamp(0.0, 1.0);
                let halo = ((p - 0.44) / 0.30).clamp(0.0, 1.0);
                let slab_lift = ((p - 0.14) / 0.48).clamp(0.0, 1.0) * (1.0 - ((p - 0.88) / 0.12).clamp(0.0, 1.0) * 0.25);

                let scorch_u = mat_uniform(
                    &GpuMaterialData { diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None, colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.0, base_roughness: 1.0, metallic: 0.0, emissive: [0.0; 3], tint: [0.20, 0.12, 0.07], wind_sway: 0.0 },
                    Mat4::IDENTITY, 4.0, fx.rune_build.scorch_alpha * 0.82, [0.0; 4],
                );
                self.queue.write_buffer(&self.scorch_mesh.mat_buf, 0, bytemuck::bytes_of(&scorch_u));

                let mut rune_m = self.rune_dummy_mat.clone();
                if shiny { rune_m.tint = [gc[0] * 1.15, gc[1] * 1.15, gc[2] * 1.25]; }
                let rune_u = mat_uniform(&rune_m, Mat4::IDENTITY, 7.0, 1.0, [reveal, fx.rune_build.spin_rad, fx.rune_build.pulse.min(1.4), 0.0]);
                self.queue.write_buffer(&self.rune_mesh.mat_buf, 0, bytemuck::bytes_of(&rune_u));

                let (mv, mi) = if stage >= 4 { build_monolith_blades_mesh(rune_r, if stage >= 5 { 4 } else { 3 }, rise, fx.rune_build.spin_rad, gz) } else { (vec![], vec![]) };
                if !mv.is_empty() {
                    self.queue.write_buffer(&self.monolith_vb, 0, bytemuck::cast_slice(&mv));
                    self.queue.write_buffer(&self.monolith_ib, 0, bytemuck::cast_slice(&mi));
                    mono_i_len = mi.len() as u32;
                    let mono_u = mat_uniform(&GpuMaterialData {
                        diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None,
                        colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.65, base_roughness: 0.36, metallic: 0.30,
                        emissive: [gc[0] * 1.45, gc[1] * 1.02, gc[2] * 0.32], tint: [0.18, 0.16, 0.16], wind_sway: 0.0,
                    }, Mat4::IDENTITY, 5.0, 1.0, [0.0, 0.0, fx.rune_build.pulse.min(1.5), 0.0]);
                    self.queue.write_buffer(&self.monolith_mat_buf, 0, bytemuck::bytes_of(&mono_u));
                }

                let (sv, si) = build_floating_slabs_mesh(rune_r, slab_lift, fx.time_s, gz);
                if !sv.is_empty() {
                    self.queue.write_buffer(&self.slabs_vb, 0, bytemuck::cast_slice(&sv));
                    self.queue.write_buffer(&self.slabs_ib, 0, bytemuck::cast_slice(&si));
                    slabs_i_len = si.len() as u32;
                }

                let (rv, ri) = build_energy_ribbons_mesh(book_anchor, manifest.actor.pos, gz, rune_r, reveal, halo, fx.time_s);
                if !rv.is_empty() {
                    self.queue.write_buffer(&self.ribbon_vb, 0, bytemuck::cast_slice(&rv));
                    self.queue.write_buffer(&self.ribbon_ib, 0, bytemuck::cast_slice(&ri));
                    rib_i_len = ri.len() as u32;
                    let rib_u = mat_uniform(&GpuMaterialData {
                        diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None,
                        colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.0, base_roughness: 1.0, metallic: 0.0,
                        emissive: [0.0; 3], tint: [gc[0] * 1.4, gc[1] * 1.02, gc[2] * 0.42], wind_sway: 0.0,
                    }, Mat4::IDENTITY, 2.0, 0.72 * fx.rune_build.fade, [0.0; 4]);
                    self.queue.write_buffer(&self.ribbon_mat_buf, 0, bytemuck::bytes_of(&rib_u));
                }

                // Ground-break dust shock ring (`tx_dustpuffs_2x2` mipmapped soft fade).
                if p > 0.05 && p < 0.88 {
                    let dl = ((p - 0.05) / 0.83).clamp(0.0, 1.0);
                    for i in 0..20 {
                        let a = i as f32 / 20.0 * TAU + 0.15;
                        let r = 82.0 + 115.0 * dl + (i as f32 * 2.1).sin() * 14.0;
                        let h = 12.0 + dl * 42.0 + (i % 4) as f32 * 8.0;
                        let cell = ((fx.time_s * 5.0 + i as f32) as usize) % 4;
                        let (u0, v0) = ((cell % 2) as f32 * 0.5, (cell / 2) as f32 * 0.5);
                        let fade = (1.0 - dl).powf(0.8) * 0.24 * fx.rune_build.scorch_alpha;
                        push_billboard(&mut dust, Vec3::new(manifest.actor.pos[0] + a.cos() * r, manifest.actor.pos[1] + a.sin() * r, gz + h), cam_right, cam_up, 18.0 + dl * 18.0, a, [u0, v0], [u0 + 0.5, v0 + 0.5], [0.85, 0.70, 0.48, fade], 1.0);
                    }
                }
                // Crisp sparkling golden motes & embers spiraling upward.
                if p > 0.12 {
                    for i in 0..42 {
                        let phase = (fx.time_s * 0.65 + i as f32 * 0.173).fract();
                        let a = i as f32 * 2.39996 + fx.time_s * 0.75;
                        let r = (36.0 + (i % 9) as f32 * 14.5) * (0.85 + 0.22 * phase);
                        let z = gz + 8.0 + phase * 165.0;
                        let fade = (phase * PI).sin() * reveal * 1.45;
                        push_billboard(&mut sparks, Vec3::new(manifest.actor.pos[0] + a.cos() * r, manifest.actor.pos[1] + a.sin() * r, z), cam_right, cam_up, 4.2 + (i % 3) as f32 * 2.5, a, [0.0, 0.0], [0.5, 0.5], [gc[0] * 1.6, gc[1] * 1.25, gc[2] * 0.72, fade], 1.0);
                    }
                }
                if p > 0.10 {
                    for i in 0..8 {
                        let t = (fx.time_s * 0.8 + i as f32 / 8.0).fract();
                        let start = Vec3::from_array(book_anchor) + Vec3::new(0.0, 0.0, 6.0);
                        let end = Vec3::new(manifest.actor.pos[0], manifest.actor.pos[1], gz + 24.0);
                        let ctrl = (start + end) * 0.5 + Vec3::new(0.0, 0.0, 44.0);
                        let pos = start * (1.0 - t).powi(2) + ctrl * (2.0 * (1.0 - t) * t) + end * t * t;
                        push_billboard(&mut energy, pos, cam_right, cam_up, 7.5, fx.time_s + i as f32, [0.0, 0.0], [1.0, 1.0], [gc[0] * 1.4, gc[1] * 1.05, gc[2] * 0.52, (t * PI).sin() * 0.45 * reveal], 1.0);
                    }
                }
            }
            FxSpec::WorldPing { accent_rgb, radius_uu, pulse_hz } => {
                gc = accent_rgb;
                light_int = 1.45;
                light_rad = radius_uu * 2.2;
                let (rv, ri) = build_world_ping_mesh(manifest.actor.pos, gz, radius_uu, pulse_hz, fx.time_s);
                if !rv.is_empty() {
                    self.queue.write_buffer(&self.ribbon_vb, 0, bytemuck::cast_slice(&rv));
                    self.queue.write_buffer(&self.ribbon_ib, 0, bytemuck::cast_slice(&ri));
                    rib_i_len = ri.len() as u32;
                    let rib_u = mat_uniform(&GpuMaterialData {
                        diffuse: TexData::solid(255, 255, 255, 255, true), mask: None, normal: None, surface: None, roughness: None,
                        colors: [[1.0; 3]; 6], alpha_cutout: false, spec_strength: 0.0, base_roughness: 1.0, metallic: 0.0,
                        emissive: [0.0; 3], tint: [accent_rgb[0] * 1.5, accent_rgb[1] * 1.45, accent_rgb[2] * 1.2], wind_sway: 0.0,
                    }, Mat4::IDENTITY, 2.0, 0.90, [0.0; 4]);
                    self.queue.write_buffer(&self.ribbon_mat_buf, 0, bytemuck::bytes_of(&rib_u));
                }
            }
            FxSpec::None => { light_int = 0.0; }
        }

        if !dust.is_empty() { self.queue.write_buffer(&self.dust_vb, 0, bytemuck::cast_slice(&dust)); }
        if !sparks.is_empty() { self.queue.write_buffer(&self.spark_vb, 0, bytemuck::cast_slice(&sparks)); }
        if !energy.is_empty() { self.queue.write_buffer(&self.energy_vb, 0, bytemuck::cast_slice(&energy)); }

        let gu = GlobalUniform {
            view_proj: view_proj.to_cols_array_2d(),
            light_vp: light_vp.to_cols_array_2d(),
            cam_pos: [eye.x, eye.y, eye.z, fx.time_s],
            sun_dir, sun_color, fog_color, sky_zenith, sky_horizon,
            point_pos: [manifest.actor.pos[0], manifest.actor.pos[1], gz + 38.0, light_rad],
            point_color: [gc[0], gc[1], gc[2], light_int],
            screen: [self.width as f32, self.height as f32, 1.0 / self.width as f32, 1.0 / self.height as f32],
        };
        self.queue.write_buffer(&self.global_buf, 0, bytemuck::bytes_of(&gu));
        self.queue.write_buffer(&self.sky_buf, 0, bytemuck::bytes_of(&SkyUniform { inv_vp: inv_vp.to_cols_array_2d() }));
        self.queue.write_buffer(&self.post_buf, 0, bytemuck::bytes_of(&PostUniform { params: [sun_color[3], 0.22, 1.0 / self.width as f32, 1.0 / self.height as f32] }));

        // Stats + dirty-cached `ark-ui` overlay (0 ms CPU when text/bar unchanged!).
        let cpu_ms = t0.elapsed().as_secs_f32() * 1000.0;
        let gpu_start = Instant::now();
        let draw_calls = (self.static_meshes.len() + self.dino_meshes.len() + self.survivor_meshes.len() + usize::from(self.ocean_mesh.is_some()) + usize::from(draw_rune) * 2 + usize::from(has_book) * 2 + usize::from(mono_i_len > 0) + usize::from(slabs_i_len > 0) + usize::from(rib_i_len > 0)) as u32;
        let tris = self.static_meshes.iter().chain(&self.dino_meshes).chain(&self.survivor_meshes).chain(self.ocean_mesh.iter()).map(|m| m.index_count / 3).sum::<u32>() + (mono_i_len + slabs_i_len + rib_i_len) / 3;
        let part_count = ((dust.len() + sparks.len() + energy.len()) / 6) as u32;
        let bones = (assets.dino.bone_count + assets.survivor.as_ref().map_or(0, |s| s.bone_count)) as u32;
        let est_total_ms = cpu_ms + self.last_gpu_ms;
        let mut stats = FrameStats {
            cpu_ms, gpu_ms: self.last_gpu_ms, draw_calls, triangles: tris,
            rune_triangles: (mono_i_len + slabs_i_len + rib_i_len) / 3,
            particles: part_count, bones, textures_mb: self.tex_bytes as f32 / (1024.0 * 1024.0),
            fps_est: 1000.0 / est_total_ms.max(0.1),
        };
        let ui_key = format!("{}|{}|{:.0}|{}|{}|{}", show_hud, fx.dino_anim_cue.phase, stats.fps_est.min(999.0), (fx.progress_01 * 100.0) as u32, manifest.name, self.width);
        if ui_key != self.last_ui_key {
            let ui_img = self.build_ui_overlay(manifest, fx, &stats, view_proj, gz, show_hud);
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.ui_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &ui_img.rgba,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(self.width * 4), rows_per_image: Some(self.height) },
                wgpu::Extent3d { width: self.width, height: self.height, depth_or_array_layers: 1 },
            );
            self.last_ui_key = ui_key;
        }

        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("studio_enc") });
        // 1. Directional sun shadow pass (static + GPU-skinned actors!)
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow_pass"), color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            rp.set_pipeline(&self.shadow_pipe);
            rp.set_bind_group(0, &self.shadow_global_bg, &[]);
            for m in self.static_meshes.iter().chain(if has_book { Some(&self.book_cover_mesh) } else { None }) {
                if m.cast_shadow && m.index_count > 0 {
                    rp.set_bind_group(1, &m.bind_group, &[]);
                    rp.set_vertex_buffer(0, m.vb.slice(..));
                    rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                    rp.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
            if mono_i_len > 0 {
                rp.set_bind_group(1, &self.monolith_bg, &[]);
                rp.set_vertex_buffer(0, self.monolith_vb.slice(..));
                rp.set_index_buffer(self.monolith_ib.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..mono_i_len, 0, 0..1);
            }
            rp.set_pipeline(&self.shadow_skinned_pipe);
            rp.set_bind_group(2, &self.dino_bone_bg, &[]);
            for m in &self.dino_meshes {
                rp.set_bind_group(1, &m.bind_group, &[]);
                rp.set_vertex_buffer(0, m.vb.slice(..));
                rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..m.index_count, 0, 0..1);
            }
            if !self.survivor_meshes.is_empty() {
                rp.set_bind_group(2, &self.surv_bone_bg, &[]);
                for m in &self.survivor_meshes {
                    rp.set_bind_group(1, &m.bind_group, &[]);
                    rp.set_vertex_buffer(0, m.vb.slice(..));
                    rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                    rp.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
        }

        // 2. HDR main pass: sky -> static PBR -> GPU-skinned actors -> ocean -> AO/scorch/etched rune -> monoliths/slabs/ribbons -> particles
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hdr_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.hdr_view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.05, g: 0.08, b: 0.14, a: 1.0 }), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            rp.set_bind_group(0, &self.global_bg, &[]);
            rp.set_pipeline(&self.sky_pipe);
            rp.set_bind_group(1, &self.sky_bg, &[]);
            rp.draw(0..3, 0..1);

            rp.set_pipeline(&self.pbr_pipe);
            for m in &self.static_meshes {
                if m.mode != 1 && m.index_count > 0 {
                    rp.set_bind_group(1, &m.bind_group, &[]);
                    rp.set_vertex_buffer(0, m.vb.slice(..));
                    rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                    rp.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
            if has_book {
                for m in [&self.book_cover_mesh, &self.book_pages_mesh] {
                    rp.set_bind_group(1, &m.bind_group, &[]);
                    rp.set_vertex_buffer(0, m.vb.slice(..));
                    rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                    rp.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
            if mono_i_len > 0 {
                rp.set_bind_group(1, &self.monolith_bg, &[]);
                rp.set_vertex_buffer(0, self.monolith_vb.slice(..));
                rp.set_index_buffer(self.monolith_ib.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..mono_i_len, 0, 0..1);
            }
            if slabs_i_len > 0 {
                rp.set_bind_group(1, &self.slabs_bg, &[]);
                rp.set_vertex_buffer(0, self.slabs_vb.slice(..));
                rp.set_index_buffer(self.slabs_ib.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..slabs_i_len, 0, 0..1);
            }

            // GPU-skinned actors!
            rp.set_pipeline(&self.pbr_skinned_pipe);
            rp.set_bind_group(2, &self.dino_bone_bg, &[]);
            for m in &self.dino_meshes {
                rp.set_bind_group(1, &m.bind_group, &[]);
                rp.set_vertex_buffer(0, m.vb.slice(..));
                rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..m.index_count, 0, 0..1);
            }
            if !self.survivor_meshes.is_empty() {
                rp.set_bind_group(2, &self.surv_bone_bg, &[]);
                for m in &self.survivor_meshes {
                    rp.set_bind_group(1, &m.bind_group, &[]);
                    rp.set_vertex_buffer(0, m.vb.slice(..));
                    rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                    rp.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }

            // Animated ocean surface!
            if let Some(o) = &self.ocean_mesh {
                rp.set_pipeline(&self.ocean_pipe);
                rp.set_bind_group(1, &o.bind_group, &[]);
                rp.set_vertex_buffer(0, o.vb.slice(..));
                rp.set_index_buffer(o.ib.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..o.index_count, 0, 0..1);
            }

            // Contact AO discs, radial scorch decal, and GPU carved-relief ground rune!
            rp.set_pipeline(&self.decal_pipe);
            for m in &self.static_meshes {
                if m.mode == 1 && m.index_count > 0 {
                    rp.set_bind_group(1, &m.bind_group, &[]);
                    rp.set_vertex_buffer(0, m.vb.slice(..));
                    rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                    rp.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
            if draw_rune {
                for m in [&self.scorch_mesh, &self.rune_mesh] {
                    rp.set_bind_group(1, &m.bind_group, &[]);
                    rp.set_vertex_buffer(0, m.vb.slice(..));
                    rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
                    rp.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }

            // Additive volumetric energy ribbons / floating halo ring / world ping beacon!
            if rib_i_len > 0 {
                rp.set_pipeline(&self.add_pipe);
                rp.set_bind_group(1, &self.ribbon_bg, &[]);
                rp.set_vertex_buffer(0, self.ribbon_vb.slice(..));
                rp.set_index_buffer(self.ribbon_ib.slice(..), wgpu::IndexFormat::Uint32);
                rp.draw_indexed(0..rib_i_len, 0, 0..1);
            }

            // Particles
            if !dust.is_empty() {
                rp.set_pipeline(&self.part_alpha_pipe);
                rp.set_bind_group(1, &self.dust_bg, &[]);
                rp.set_vertex_buffer(0, self.dust_vb.slice(..));
                rp.draw(0..dust.len() as u32, 0..1);
            }
            rp.set_pipeline(&self.part_add_pipe);
            if !energy.is_empty() {
                rp.set_bind_group(1, &self.energy_bg, &[]);
                rp.set_vertex_buffer(0, self.energy_vb.slice(..));
                rp.draw(0..energy.len() as u32, 0..1);
            }
            if !sparks.is_empty() {
                rp.set_bind_group(1, &self.spark_bg, &[]);
                rp.set_vertex_buffer(0, self.spark_vb.slice(..));
                rp.draw(0..sparks.len() as u32, 0..1);
            }
        }

        // 3. Post-process: bloom + ACES + sRGB + cached `ark-ui` overlay
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("post_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.out_tex.create_view(&Default::default()), resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            rp.set_pipeline(&self.post_pipe);
            rp.set_bind_group(0, &self.post_bg, &[]);
            rp.draw(0..3, 0..1);
        }

        self.queue.submit(Some(enc.finish()));
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let gpu_ms = gpu_start.elapsed().as_secs_f32() * 1000.0;
        self.last_gpu_ms = gpu_ms;
        stats.gpu_ms = gpu_ms;
        stats.fps_est = 1000.0 / (cpu_ms + gpu_ms).max(0.1);
        stats
    }

    fn build_ui_overlay(&self, manifest: &StudioSceneManifest, fx: &SpeciesFxFrame, stats: &FrameStats, view_proj: Mat4, gz: f32, show_hud: bool) -> Image {
        if !show_hud {
            return Image { w: self.width, h: self.height, rgba: vec![0; (self.width * self.height * 4) as usize] };
        }
        let (w, h) = (self.width as f32, self.height as f32);
        let mut list = DrawList::new(w, h);
        let glass = Color::rgba(0.05, 0.07, 0.10, 0.64);
        let gold = Color::rgba(0.98, 0.78, 0.34, 1.0);
        let white = Color::rgba(0.96, 0.97, 0.99, 1.0);
        let muted = Color::rgba(0.76, 0.81, 0.87, 0.92);

        match &manifest.ui {
            UiOverlaySpec::StudioHud { title, subtitle } => {
                list.fill_rect(22.0, 18.0, 440.0, 62.0, glass);
                list.fill_rect(22.0, 18.0, 4.0, 62.0, gold);
                list.draw_styled_text(38.0, 30.0, subtitle, TextStyle::UiSemiBold, FontKind::Small, 0.66, muted, TextAlign::Left, true);
                list.draw_styled_text(38.0, 52.0, title, TextStyle::HeaderGoBold, FontKind::Big, 0.92, white, TextAlign::Left, true);
                let bar_w = (w - 44.0).max(200.0);
                list.fill_rect(22.0, h - 54.0, 580.0, 26.0, glass);
                list.fill_rect(22.0, h - 22.0, bar_w, 6.0, Color::rgba(0.08, 0.10, 0.14, 0.65));
                list.fill_rect(22.0, h - 22.0, bar_w * fx.progress_01, 6.0, gold);
                list.draw_styled_text(32.0, h - 41.0, &format!("{}   |   {}   |   REAL ARK ASSETS (LOCAL ONLY)", fx.dino_anim_cue.phase, manifest.survivor.gear.label().to_uppercase()), TextStyle::UiSemiBold, FontKind::Small, 0.68, white, TextAlign::Left, true);
            }
            UiOverlaySpec::TameCard { title, sex, chip, dist, health, torpor_cur, torpor_max, xbow_mult } => {
                use ark_ui::tame_card::{Capture, Card, HotbarWeapon, Row, TranqWeapon, draw, size, tranq_shots};
                // Project real pinged creature head anchor onto the screen, tucked cleanly ABOVE-RIGHT of the Raptor!
                let anchor = view_proj * Vec4::new(manifest.actor.pos[0] + 150.0, manifest.actor.pos[1], gz + 165.0, 1.0);
                let sx = if anchor.w > 0.1 { ((anchor.x / anchor.w) * 0.5 + 0.5) * w + 28.0 } else { w * 0.60 }.clamp(w * 0.59, w - 340.0);
                let sy = if anchor.w > 0.1 { (0.5 - (anchor.y / anchor.w) * 0.5) * h - 68.0 } else { h * 0.20 }.clamp(96.0, h * 0.24);
                let hotbar: Vec<HotbarWeapon> = xbow_mult.map(|m| vec![HotbarWeapon { weapon: TranqWeapon::Crossbow, damage_mult: m, quality: 4 }]).unwrap_or_default();
                let card = Card {
                    title: title.clone(),
                    sex: sex.as_deref().map(|s| (if s == "F" { "F" } else { "M" }, if s == "F" { Color::hex(0xFF8FC7, 0.98) } else { Color::hex(0x6CC4FF, 0.98) })),
                    chip: if chip == "PASSIVE" { "PASSIVE" } else { "AGGRESSIVE" },
                    accent: Color::hex(0xF2B84B, 1.0),
                    dist: dist.clone(),
                    row: Some(Row::Tranq { shots: tranq_shots(*torpor_cur, *torpor_max, &hotbar), captures: vec![Capture::Bola, Capture::Net, Capture::BearTrap] }),
                    health: Some(*health),
                    torpor: Some((*torpor_cur / torpor_max.max(1.0)).clamp(0.0, 1.0)),
                };
                let (cw, ch) = size(&list, &card, 1.65);
                draw(&mut list, &card, sx, sy, cw, ch, 1.0, 1.65);
                // Top-left minimal mod label
                list.fill_rect(22.0, 18.0, 390.0, 56.0, glass);
                list.fill_rect(22.0, 18.0, 4.0, 56.0, gold);
                list.draw_styled_text(38.0, 29.0, "OPENARK MOD STUDIO  -  JUNGLE CLEARING", TextStyle::UiSemiBold, FontKind::Small, 0.66, muted, TextAlign::Left, true);
                list.draw_styled_text(38.0, 50.0, &format!("MOD: {}  -  {}", manifest.mod_id.to_uppercase(), manifest.name.to_uppercase()), TextStyle::HeaderGoBold, FontKind::Big, 0.85, white, TextAlign::Left, true);
            }
            UiOverlaySpec::None => {}
        }

        // Live per-frame cost + budget badge (top-right).
        let over = stats.gpu_ms > manifest.budgets.max_gpu_ms || stats.cpu_ms > manifest.budgets.max_cpu_ms || stats.draw_calls > manifest.budgets.max_draws;
        let cw = 266.0;
        let cx = w - cw - 22.0;
        list.fill_rect(cx, 18.0, cw, 62.0, glass);
        list.fill_rect(cx + cw - 4.0, 18.0, 4.0, 62.0, if over { Color::rgba(0.95, 0.35, 0.25, 1.0) } else { Color::rgba(0.32, 0.88, 0.56, 1.0) });
        list.draw_styled_text(cx + 12.0, 29.0, &format!("FRAME {:.1} MS   ({:.0} FPS)", stats.cpu_ms + stats.gpu_ms, stats.fps_est), TextStyle::StatValue, FontKind::Small, 0.72, gold, TextAlign::Left, true);
        list.draw_styled_text(cx + 12.0, 52.0, &format!("{} draws | {:.1}k tris | {} bones", stats.draw_calls, stats.triangles as f32 / 1000.0, stats.bones), TextStyle::UiSemiBold, FontKind::Small, 0.60, muted, TextAlign::Left, true);
        render_transparent_ss(&list, &self.ui_textures, &self.ui_fonts, 1)
    }

    pub fn out_tex_copy_src(&self) -> wgpu::TexelCopyTextureInfo<'_> {
        wgpu::TexelCopyTextureInfo { texture: &self.out_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All }
    }

    pub fn readback_image(&self) -> Image {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let unpadded = self.width * 4;
        let padded = unpadded.div_ceil(align) * align;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"), size: (padded * self.height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &self.out_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(self.height) } },
            wgpu::Extent3d { width: self.width, height: self.height, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(enc.finish()));
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let _ = rx.recv();
        let data = slice.get_mapped_range().expect("map readback buffer");
        let mut rgba = Vec::with_capacity((self.width * self.height * 4) as usize);
        for y in 0..self.height as usize {
            let start = y * padded as usize;
            rgba.extend_from_slice(&data[start..start + unpadded as usize]);
        }
        drop(data);
        buf.unmap();
        Image { w: self.width, h: self.height, rgba }
    }
}
