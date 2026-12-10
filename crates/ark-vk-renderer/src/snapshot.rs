//! Zero-dependency binary scene snapshot recorder & loader for instant `<1 s` offline RTX 3070
//! visual & performance iteration without relaunching `ArkAscended.exe`.
//!
//! Supports:
//! - **v1 (`ARKVKSP1`)**: base meshes, skeletal meshes, VT/non-VT textures, and `LiveFramePacket`.
//! - **v2 (`ARKVKSP2`)**: backward-compatible superset adding rich PBR material descriptors
//!   (albedo/normal/ORM/emissive maps + tint), decoded Nanite meshes, Landscape weightmap splat
//!   masks, beach/foliage clutter instance batches, and native Slate HUD overlay buffers.

use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
};

use bytemuck::{cast_slice, Pod, Zeroable};

use crate::live::{
    LiveBoneMatrix, LiveFramePacket, LiveInstance, LiveLandscapeDraw, LiveLight, LiveMeshDraw,
    LiveSkinnedDraw, LiveSkinnedInstance, LiveSkinnedVertex, LiveTextureFormat, LiveVertex,
};

const MAGIC_V1: &[u8; 8] = b"ARKVKSP1";
const MAGIC_V2: &[u8; 8] = b"ARKVKSP2";

#[derive(Debug, Clone)]
pub struct SavedMesh {
    pub key: u64,
    pub vertices: Vec<LiveVertex>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct SavedSkinnedMesh {
    pub key: u64,
    pub vertices: Vec<LiveSkinnedVertex>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct SavedTexture {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub format: LiveTextureFormat,
    pub bytes: Vec<u8>,
}

/// Self-contained GPU scene capture (v1 core payload): all cached meshes, skinned meshes,
/// real VT/non-VT textures, and one complete `LiveFramePacket` from live `TheIsland_WP`.
pub struct SceneSnapshot {
    pub width: u32,
    pub height: u32,
    pub meshes: Vec<SavedMesh>,
    pub skinned_meshes: Vec<SavedSkinnedMesh>,
    pub textures: Vec<SavedTexture>,
    pub packet: LiveFramePacket,
}

/// Rich v2 PBR material descriptor carrying multi-channel maps (normal/ORM/emissive) + tints.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedPbrMaterial {
    pub material_key: u64,
    pub name: String,
    pub albedo_tex_key: u64,
    pub normal_tex_key: u64,
    /// Packed Occlusion (R) / Roughness (G) / Metallic (B) map texture key (`0` if absent).
    pub orm_tex_key: u64,
    pub emissive_tex_key: u64,
    pub base_tint: [f32; 4],
    pub emissive_tint: [f32; 4],
    /// `[roughness_factor, metallic_factor, specular, ao_strength]`.
    pub pbr_scalars: [f32; 4],
    pub alpha_cutoff: f32,
    /// Bitflags: bit0=two_sided, bit1=alpha_masked, bit2=foliage_sss, bit3=water, bit4=emissive.
    pub flags: u32,
}

/// Decoded Nanite cluster mesh captured for `<1 s` offline Vulkan replay.
#[derive(Debug, Clone)]
pub struct SavedNaniteMesh {
    pub key: u64,
    pub cluster_count: u32,
    pub lod_error_px: f32,
    pub vertices: Vec<LiveVertex>,
    pub indices: Vec<u32>,
    pub material_keys: Vec<u64>,
}

/// Per-tile `ALandscape` multi-layer weightmap splat mask + referenced terrain layer textures.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedLandscapeWeightmap {
    pub tile_mesh_key: u64,
    pub width: u32,
    pub height: u32,
    pub layer_count: u32,
    pub layer_names: Vec<String>,
    pub layer_albedo_keys: Vec<u64>,
    pub layer_normal_keys: Vec<u64>,
    /// Packed splat weights (4 channels per texel as RGBA8, or `layer_count * width * height`).
    pub splat_weights: Vec<u8>,
}

/// Ground/beach/foliage clutter instance batch (pebbles, driftwood, grass tufts, shrubs).
#[derive(Debug, Clone)]
pub struct SavedClutterBatch {
    pub mesh_key: u64,
    pub material_key: u64,
    pub texture_key: u64,
    pub instances: Vec<LiveInstance>,
    pub alpha_masked: bool,
    pub two_sided: bool,
    pub cast_shadow: bool,
}

/// Captured native UE5 Slate HUD overlay buffer for offline Pass 6 composite verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSlateOverlay {
    pub width: u32,
    pub height: u32,
    /// Matches `fs_post_composite` blend modes: 0=straight, 1=premul, 2=adaptive, 3=transmittance.
    pub blend_mode: u32,
    pub rgba8: Vec<u8>,
}

/// Multi-pillar v2 snapshot (`ARKVKSP2`) extending `SceneSnapshot` with PBR materials,
/// decoded Nanite meshes, Landscape weightmap splats, clutter instances, and Slate HUD overlays.
/// Backward-compatible: `load_from_file` reads both `ARKVKSP1` (empty v2 sections) and `ARKVKSP2`.
pub struct SceneSnapshotV2 {
    pub version: u32,
    pub base: SceneSnapshot,
    pub materials: Vec<SavedPbrMaterial>,
    pub nanite_meshes: Vec<SavedNaniteMesh>,
    pub landscape_weightmaps: Vec<SavedLandscapeWeightmap>,
    pub clutter_batches: Vec<SavedClutterBatch>,
    pub slate_overlay: Option<SavedSlateOverlay>,
}

fn format_to_u8(f: LiveTextureFormat) -> u8 {
    match f {
        LiveTextureFormat::Bgra8Srgb => 0,
        LiveTextureFormat::Rgba8Srgb => 1,
        LiveTextureFormat::Bc1Srgb => 2,
        LiveTextureFormat::Bc2Srgb => 3,
        LiveTextureFormat::Bc3Srgb => 4,
        LiveTextureFormat::Bc7Srgb => 5,
        LiveTextureFormat::R8Unorm => 6,
        LiveTextureFormat::Rgba8Unorm => 7,
    }
}

fn u8_to_format(v: u8) -> Result<LiveTextureFormat, String> {
    match v {
        0 => Ok(LiveTextureFormat::Bgra8Srgb),
        1 => Ok(LiveTextureFormat::Rgba8Srgb),
        2 => Ok(LiveTextureFormat::Bc1Srgb),
        3 => Ok(LiveTextureFormat::Bc2Srgb),
        4 => Ok(LiveTextureFormat::Bc3Srgb),
        5 => Ok(LiveTextureFormat::Bc7Srgb),
        6 => Ok(LiveTextureFormat::R8Unorm),
        7 => Ok(LiveTextureFormat::Rgba8Unorm),
        other => Err(format!("unknown snapshot texture format tag {other}")),
    }
}

fn write_u32(w: &mut impl Write, v: u32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_u64(w: &mut impl Write, v: u64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_f32(w: &mut impl Write, v: f32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_string(w: &mut impl Write, s: &str) -> std::io::Result<()> {
    let bytes = s.as_bytes();
    write_u32(w, bytes.len() as u32)?;
    w.write_all(bytes)
}

fn write_bytes(w: &mut impl Write, b: &[u8]) -> std::io::Result<()> {
    write_u32(w, b.len() as u32)?;
    w.write_all(b)
}

fn write_pod_vec<T: Pod>(w: &mut impl Write, v: &[T]) -> std::io::Result<()> {
    write_u32(w, v.len() as u32)?;
    w.write_all(cast_slice(v))
}

fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_f32(r: &mut impl Read) -> std::io::Result<f32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(f32::from_le_bytes(b))
}

fn read_u8(r: &mut impl Read) -> std::io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_bytes(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let len = read_u32(r)? as usize;
    let mut out = vec![0u8; len];
    r.read_exact(&mut out)?;
    Ok(out)
}

fn read_string(r: &mut impl Read) -> std::io::Result<String> {
    let bytes = read_bytes(r)?;
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn read_pod_vec<T: Pod + Zeroable>(r: &mut impl Read) -> std::io::Result<Vec<T>> {
    let len = read_u32(r)? as usize;
    let mut out = vec![T::zeroed(); len];
    let byte_len = len * std::mem::size_of::<T>();
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, byte_len) };
    r.read_exact(bytes)?;
    Ok(out)
}

fn write_base_payload(snap: &SceneSnapshot, w: &mut impl Write) -> std::io::Result<()> {
    write_u32(w, snap.width)?;
    write_u32(w, snap.height)?;

    write_u32(w, snap.meshes.len() as u32)?;
    for m in &snap.meshes {
        write_u64(w, m.key)?;
        write_pod_vec(w, &m.vertices)?;
        write_pod_vec(w, &m.indices)?;
    }

    write_u32(w, snap.skinned_meshes.len() as u32)?;
    for m in &snap.skinned_meshes {
        write_u64(w, m.key)?;
        write_pod_vec(w, &m.vertices)?;
        write_pod_vec(w, &m.indices)?;
    }

    write_u32(w, snap.textures.len() as u32)?;
    for t in &snap.textures {
        write_u64(w, t.key)?;
        write_u32(w, t.width)?;
        write_u32(w, t.height)?;
        w.write_all(&[format_to_u8(t.format)])?;
        write_bytes(w, &t.bytes)?;
    }

    let p = &snap.packet;
    w.write_all(cast_slice(&p.view_projection))?;
    w.write_all(cast_slice(&p.inv_view_projection))?;
    write_f32(w, p.camera_world_z)?;
    write_f32(w, p.water_level_rel_z)?;
    w.write_all(&[u8::from(p.water_enabled)])?;
    write_f32(w, p.time_seconds)?;
    w.write_all(cast_slice(&p.sun_direction))?;
    w.write_all(cast_slice(&p.sun_color))?;
    write_f32(w, p.sun_intensity)?;

    write_pod_vec(w, &p.instances)?;
    write_pod_vec(w, &p.skinned_instances)?;
    write_pod_vec(w, &p.bone_matrices)?;
    write_pod_vec(w, &p.lights)?;

    write_u32(w, p.draws.len() as u32)?;
    for d in &p.draws {
        write_u64(w, d.mesh_key)?;
        write_u64(w, d.texture_key)?;
        write_u32(w, d.indices.start)?;
        write_u32(w, d.indices.end)?;
        write_u32(w, d.instances.start)?;
        write_u32(w, d.instances.end)?;
        let flags = u8::from(d.alpha_masked)
            | (u8::from(d.two_sided) << 1)
            | (u8::from(d.cast_shadow) << 2)
            | (u8::from(d.shadow_only) << 3)
            | (u8::from(d.near_shadow) << 4);
        w.write_all(&[flags])?;
    }

    write_u32(w, p.skinned_draws.len() as u32)?;
    for d in &p.skinned_draws {
        write_u64(w, d.mesh_key)?;
        write_u64(w, d.texture_key)?;
        write_u32(w, d.indices.start)?;
        write_u32(w, d.indices.end)?;
        write_u32(w, d.instances.start)?;
        write_u32(w, d.instances.end)?;
        let flags = u8::from(d.alpha_masked)
            | (u8::from(d.two_sided) << 1)
            | (u8::from(d.cast_shadow) << 2)
            | (u8::from(d.shadow_only) << 3);
        w.write_all(&[flags])?;
    }

    write_u32(w, p.landscape_draws.len() as u32)?;
    for d in &p.landscape_draws {
        write_u64(w, d.mesh_key)?;
        write_u32(w, d.instances.start)?;
        write_u32(w, d.instances.end)?;
    }
    Ok(())
}

fn read_base_payload(r: &mut impl Read, path: &Path) -> Result<SceneSnapshot, String> {
    let io = |e: std::io::Error| format!("read {}: {e}", path.display());

    let width = read_u32(r).map_err(io)?;
    let height = read_u32(r).map_err(io)?;

    let mesh_count = read_u32(r).map_err(io)? as usize;
    let mut meshes = Vec::with_capacity(mesh_count);
    for _ in 0..mesh_count {
        let key = read_u64(r).map_err(io)?;
        let vertices = read_pod_vec::<LiveVertex>(r).map_err(io)?;
        let indices = read_pod_vec::<u32>(r).map_err(io)?;
        meshes.push(SavedMesh {
            key,
            vertices,
            indices,
        });
    }

    let skel_count = read_u32(r).map_err(io)? as usize;
    let mut skinned_meshes = Vec::with_capacity(skel_count);
    for _ in 0..skel_count {
        let key = read_u64(r).map_err(io)?;
        let vertices = read_pod_vec::<LiveSkinnedVertex>(r).map_err(io)?;
        let indices = read_pod_vec::<u32>(r).map_err(io)?;
        skinned_meshes.push(SavedSkinnedMesh {
            key,
            vertices,
            indices,
        });
    }

    let tex_count = read_u32(r).map_err(io)? as usize;
    let mut textures = Vec::with_capacity(tex_count);
    for _ in 0..tex_count {
        let key = read_u64(r).map_err(io)?;
        let tw = read_u32(r).map_err(io)?;
        let th = read_u32(r).map_err(io)?;
        let format = u8_to_format(read_u8(r).map_err(io)?)?;
        let bytes = read_bytes(r).map_err(io)?;
        textures.push(SavedTexture {
            key,
            width: tw,
            height: th,
            format,
            bytes,
        });
    }

    let mut vp = [[0.0f32; 4]; 4];
    let mut ivp = [[0.0f32; 4]; 4];
    r.read_exact(bytemuck::cast_slice_mut(&mut vp)).map_err(io)?;
    r.read_exact(bytemuck::cast_slice_mut(&mut ivp))
        .map_err(io)?;
    let camera_world_z = read_f32(r).map_err(io)?;
    let water_level_rel_z = read_f32(r).map_err(io)?;
    let water_enabled = read_u8(r).map_err(io)? != 0;
    let time_seconds = read_f32(r).map_err(io)?;
    let mut sun_direction = [0.0f32; 3];
    let mut sun_color = [0.0f32; 3];
    r.read_exact(bytemuck::cast_slice_mut(&mut sun_direction))
        .map_err(io)?;
    r.read_exact(bytemuck::cast_slice_mut(&mut sun_color))
        .map_err(io)?;
    let sun_intensity = read_f32(r).map_err(io)?;

    let instances = read_pod_vec::<LiveInstance>(r).map_err(io)?;
    let skinned_instances = read_pod_vec::<LiveSkinnedInstance>(r).map_err(io)?;
    let bone_matrices = read_pod_vec::<LiveBoneMatrix>(r).map_err(io)?;
    let lights = read_pod_vec::<LiveLight>(r).map_err(io)?;

    let draw_count = read_u32(r).map_err(io)? as usize;
    let mut draws = Vec::with_capacity(draw_count);
    for _ in 0..draw_count {
        let mesh_key = read_u64(r).map_err(io)?;
        let texture_key = read_u64(r).map_err(io)?;
        let is = read_u32(r).map_err(io)?;
        let ie = read_u32(r).map_err(io)?;
        let ins = read_u32(r).map_err(io)?;
        let ine = read_u32(r).map_err(io)?;
        let flags = read_u8(r).map_err(io)?;
        draws.push(LiveMeshDraw {
            mesh_key,
            texture_key,
            indices: is..ie,
            instances: ins..ine,
            alpha_masked: (flags & 1) != 0,
            two_sided: (flags & 2) != 0,
            cast_shadow: (flags & 4) != 0,
            near_shadow: (flags & 16) != 0,
            shadow_only: (flags & 8) != 0,
        });
    }

    let sdraw_count = read_u32(r).map_err(io)? as usize;
    let mut skinned_draws = Vec::with_capacity(sdraw_count);
    for _ in 0..sdraw_count {
        let mesh_key = read_u64(r).map_err(io)?;
        let texture_key = read_u64(r).map_err(io)?;
        let is = read_u32(r).map_err(io)?;
        let ie = read_u32(r).map_err(io)?;
        let ins = read_u32(r).map_err(io)?;
        let ine = read_u32(r).map_err(io)?;
        let flags = read_u8(r).map_err(io)?;
        skinned_draws.push(LiveSkinnedDraw {
            mesh_key,
            texture_key,
            indices: is..ie,
            instances: ins..ine,
            alpha_masked: (flags & 1) != 0,
            two_sided: (flags & 2) != 0,
            cast_shadow: (flags & 4) != 0,
            shadow_only: (flags & 8) != 0,
        });
    }

    let ldraw_count = read_u32(r).map_err(io)? as usize;
    let mut landscape_draws = Vec::with_capacity(ldraw_count);
    for _ in 0..ldraw_count {
        let mesh_key = read_u64(r).map_err(io)?;
        let ins = read_u32(r).map_err(io)?;
        let ine = read_u32(r).map_err(io)?;
        landscape_draws.push(LiveLandscapeDraw {
            mesh_key,
            instances: ins..ine,
        });
    }

    Ok(SceneSnapshot {
        width,
        height,
        meshes,
        skinned_meshes,
        textures,
        packet: LiveFramePacket {
            view_projection: vp,
            inv_view_projection: ivp,
            camera_world_z,
            water_level_rel_z,
            water_enabled,
            time_seconds,
            sun_direction,
            sun_color,
            sun_intensity,
            instances,
            skinned_instances,
            bone_matrices,
            lights,
            draws,
            skinned_draws,
            landscape_draws,
        },
    })
}

impl SceneSnapshot {
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("write {}: {e}", path.display());

        w.write_all(MAGIC_V1).map_err(io)?;
        write_base_payload(self, &mut w).map_err(io)?;
        w.flush().map_err(io)?;
        Ok(())
    }

    /// Reads both `ARKVKSP1` and `ARKVKSP2` files (returning the base v1 `SceneSnapshot`).
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("read {}: {e}", path.display());

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io)?;
        if &magic != MAGIC_V1 && &magic != MAGIC_V2 {
            return Err(format!("bad snapshot magic in {}", path.display()));
        }
        read_base_payload(&mut r, path)
    }
}

impl SceneSnapshotV2 {
    pub fn from_v1(base: SceneSnapshot) -> Self {
        Self {
            version: 2,
            base,
            materials: Vec::new(),
            nanite_meshes: Vec::new(),
            landscape_weightmaps: Vec::new(),
            clutter_batches: Vec::new(),
            slate_overlay: None,
        }
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("write {}: {e}", path.display());

        w.write_all(MAGIC_V2).map_err(io)?;
        write_base_payload(&self.base, &mut w).map_err(io)?;

        // Section 1: Rich PBR material descriptors
        write_u32(&mut w, self.materials.len() as u32).map_err(io)?;
        for m in &self.materials {
            write_u64(&mut w, m.material_key).map_err(io)?;
            write_string(&mut w, &m.name).map_err(io)?;
            write_u64(&mut w, m.albedo_tex_key).map_err(io)?;
            write_u64(&mut w, m.normal_tex_key).map_err(io)?;
            write_u64(&mut w, m.orm_tex_key).map_err(io)?;
            write_u64(&mut w, m.emissive_tex_key).map_err(io)?;
            w.write_all(cast_slice(&m.base_tint)).map_err(io)?;
            w.write_all(cast_slice(&m.emissive_tint)).map_err(io)?;
            w.write_all(cast_slice(&m.pbr_scalars)).map_err(io)?;
            write_f32(&mut w, m.alpha_cutoff).map_err(io)?;
            write_u32(&mut w, m.flags).map_err(io)?;
        }

        // Section 2: Decoded Nanite cluster meshes
        write_u32(&mut w, self.nanite_meshes.len() as u32).map_err(io)?;
        for nm in &self.nanite_meshes {
            write_u64(&mut w, nm.key).map_err(io)?;
            write_u32(&mut w, nm.cluster_count).map_err(io)?;
            write_f32(&mut w, nm.lod_error_px).map_err(io)?;
            write_pod_vec(&mut w, &nm.vertices).map_err(io)?;
            write_pod_vec(&mut w, &nm.indices).map_err(io)?;
            write_pod_vec(&mut w, &nm.material_keys).map_err(io)?;
        }

        // Section 3: Landscape multi-layer weightmap splat masks
        write_u32(&mut w, self.landscape_weightmaps.len() as u32).map_err(io)?;
        for lw in &self.landscape_weightmaps {
            write_u64(&mut w, lw.tile_mesh_key).map_err(io)?;
            write_u32(&mut w, lw.width).map_err(io)?;
            write_u32(&mut w, lw.height).map_err(io)?;
            write_u32(&mut w, lw.layer_count).map_err(io)?;
            write_u32(&mut w, lw.layer_names.len() as u32).map_err(io)?;
            for name in &lw.layer_names {
                write_string(&mut w, name).map_err(io)?;
            }
            write_pod_vec(&mut w, &lw.layer_albedo_keys).map_err(io)?;
            write_pod_vec(&mut w, &lw.layer_normal_keys).map_err(io)?;
            write_bytes(&mut w, &lw.splat_weights).map_err(io)?;
        }

        // Section 4: Clutter instance batches
        write_u32(&mut w, self.clutter_batches.len() as u32).map_err(io)?;
        for cb in &self.clutter_batches {
            write_u64(&mut w, cb.mesh_key).map_err(io)?;
            write_u64(&mut w, cb.material_key).map_err(io)?;
            write_u64(&mut w, cb.texture_key).map_err(io)?;
            write_pod_vec(&mut w, &cb.instances).map_err(io)?;
            let flags = u8::from(cb.alpha_masked)
                | (u8::from(cb.two_sided) << 1)
                | (u8::from(cb.cast_shadow) << 2);
            w.write_all(&[flags]).map_err(io)?;
        }

        // Section 5: Optional Slate HUD overlay buffer
        match &self.slate_overlay {
            Some(slate) => {
                w.write_all(&[1u8]).map_err(io)?;
                write_u32(&mut w, slate.width).map_err(io)?;
                write_u32(&mut w, slate.height).map_err(io)?;
                write_u32(&mut w, slate.blend_mode).map_err(io)?;
                write_bytes(&mut w, &slate.rgba8).map_err(io)?;
            }
            None => {
                w.write_all(&[0u8]).map_err(io)?;
            }
        }

        w.flush().map_err(io)?;
        Ok(())
    }

    /// Reads both `ARKVKSP1` (returning `version = 1` and empty v2 sections) and `ARKVKSP2`.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("read {}: {e}", path.display());

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io)?;
        let version = if &magic == MAGIC_V1 {
            1
        } else if &magic == MAGIC_V2 {
            2
        } else {
            return Err(format!("bad snapshot magic in {}", path.display()));
        };

        let base = read_base_payload(&mut r, path)?;
        if version == 1 {
            return Ok(Self {
                version: 1,
                base,
                materials: Vec::new(),
                nanite_meshes: Vec::new(),
                landscape_weightmaps: Vec::new(),
                clutter_batches: Vec::new(),
                slate_overlay: None,
            });
        }

        // Section 1: PBR materials
        let mat_count = read_u32(&mut r).map_err(io)? as usize;
        let mut materials = Vec::with_capacity(mat_count);
        for _ in 0..mat_count {
            let material_key = read_u64(&mut r).map_err(io)?;
            let name = read_string(&mut r).map_err(io)?;
            let albedo_tex_key = read_u64(&mut r).map_err(io)?;
            let normal_tex_key = read_u64(&mut r).map_err(io)?;
            let orm_tex_key = read_u64(&mut r).map_err(io)?;
            let emissive_tex_key = read_u64(&mut r).map_err(io)?;
            let mut base_tint = [0.0f32; 4];
            let mut emissive_tint = [0.0f32; 4];
            let mut pbr_scalars = [0.0f32; 4];
            r.read_exact(bytemuck::cast_slice_mut(&mut base_tint))
                .map_err(io)?;
            r.read_exact(bytemuck::cast_slice_mut(&mut emissive_tint))
                .map_err(io)?;
            r.read_exact(bytemuck::cast_slice_mut(&mut pbr_scalars))
                .map_err(io)?;
            let alpha_cutoff = read_f32(&mut r).map_err(io)?;
            let flags = read_u32(&mut r).map_err(io)?;
            materials.push(SavedPbrMaterial {
                material_key,
                name,
                albedo_tex_key,
                normal_tex_key,
                orm_tex_key,
                emissive_tex_key,
                base_tint,
                emissive_tint,
                pbr_scalars,
                alpha_cutoff,
                flags,
            });
        }

        // Section 2: Decoded Nanite meshes
        let nanite_count = read_u32(&mut r).map_err(io)? as usize;
        let mut nanite_meshes = Vec::with_capacity(nanite_count);
        for _ in 0..nanite_count {
            let key = read_u64(&mut r).map_err(io)?;
            let cluster_count = read_u32(&mut r).map_err(io)?;
            let lod_error_px = read_f32(&mut r).map_err(io)?;
            let vertices = read_pod_vec::<LiveVertex>(&mut r).map_err(io)?;
            let indices = read_pod_vec::<u32>(&mut r).map_err(io)?;
            let material_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            nanite_meshes.push(SavedNaniteMesh {
                key,
                cluster_count,
                lod_error_px,
                vertices,
                indices,
                material_keys,
            });
        }

        // Section 3: Landscape weightmaps
        let lw_count = read_u32(&mut r).map_err(io)? as usize;
        let mut landscape_weightmaps = Vec::with_capacity(lw_count);
        for _ in 0..lw_count {
            let tile_mesh_key = read_u64(&mut r).map_err(io)?;
            let width = read_u32(&mut r).map_err(io)?;
            let height = read_u32(&mut r).map_err(io)?;
            let layer_count = read_u32(&mut r).map_err(io)?;
            let name_count = read_u32(&mut r).map_err(io)? as usize;
            let mut layer_names = Vec::with_capacity(name_count);
            for _ in 0..name_count {
                layer_names.push(read_string(&mut r).map_err(io)?);
            }
            let layer_albedo_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let layer_normal_keys = read_pod_vec::<u64>(&mut r).map_err(io)?;
            let splat_weights = read_bytes(&mut r).map_err(io)?;
            landscape_weightmaps.push(SavedLandscapeWeightmap {
                tile_mesh_key,
                width,
                height,
                layer_count,
                layer_names,
                layer_albedo_keys,
                layer_normal_keys,
                splat_weights,
            });
        }

        // Section 4: Clutter batches
        let cb_count = read_u32(&mut r).map_err(io)? as usize;
        let mut clutter_batches = Vec::with_capacity(cb_count);
        for _ in 0..cb_count {
            let mesh_key = read_u64(&mut r).map_err(io)?;
            let material_key = read_u64(&mut r).map_err(io)?;
            let texture_key = read_u64(&mut r).map_err(io)?;
            let instances = read_pod_vec::<LiveInstance>(&mut r).map_err(io)?;
            let flags = read_u8(&mut r).map_err(io)?;
            clutter_batches.push(SavedClutterBatch {
                mesh_key,
                material_key,
                texture_key,
                instances,
                alpha_masked: (flags & 1) != 0,
                two_sided: (flags & 2) != 0,
                cast_shadow: (flags & 4) != 0,
            });
        }

        // Section 5: Optional Slate HUD overlay
        let has_slate = read_u8(&mut r).map_err(io)? != 0;
        let slate_overlay = if has_slate {
            let width = read_u32(&mut r).map_err(io)?;
            let height = read_u32(&mut r).map_err(io)?;
            let blend_mode = read_u32(&mut r).map_err(io)?;
            let rgba8 = read_bytes(&mut r).map_err(io)?;
            Some(SavedSlateOverlay {
                width,
                height,
                blend_mode,
                rgba8,
            })
        } else {
            None
        };

        Ok(Self {
            version: 2,
            base,
            materials,
            nanite_meshes,
            landscape_weightmaps,
            clutter_batches,
            slate_overlay,
        })
    }

    /// Merges any v2 clutter instance batches into a cloned `LiveFramePacket` so offline replay
    /// can draw them through the existing mesh pipelines alongside base draws.
    pub fn build_replay_packet(&self) -> LiveFramePacket {
        let mut pkt = LiveFramePacket {
            view_projection: self.base.packet.view_projection,
            inv_view_projection: self.base.packet.inv_view_projection,
            camera_world_z: self.base.packet.camera_world_z,
            water_level_rel_z: self.base.packet.water_level_rel_z,
            water_enabled: self.base.packet.water_enabled,
            time_seconds: self.base.packet.time_seconds,
            sun_direction: self.base.packet.sun_direction,
            sun_color: self.base.packet.sun_color,
            sun_intensity: self.base.packet.sun_intensity,
            instances: self.base.packet.instances.clone(),
            skinned_instances: self.base.packet.skinned_instances.clone(),
            bone_matrices: self.base.packet.bone_matrices.clone(),
            lights: self.base.packet.lights.clone(),
            draws: self.base.packet.draws.clone(),
            skinned_draws: self.base.packet.skinned_draws.clone(),
            landscape_draws: self.base.packet.landscape_draws.clone(),
        };
        for batch in &self.clutter_batches {
            if batch.instances.is_empty() {
                continue;
            }
            let mesh_idx_count = self
                .base
                .meshes
                .iter()
                .find(|m| m.key == batch.mesh_key)
                .map(|m| m.indices.len() as u32)
                .or_else(|| {
                    self.nanite_meshes
                        .iter()
                        .find(|m| m.key == batch.mesh_key)
                        .map(|m| m.indices.len() as u32)
                })
                .unwrap_or(0);
            if mesh_idx_count == 0 {
                continue;
            }
            let start = pkt.instances.len() as u32;
            pkt.instances.extend_from_slice(&batch.instances);
            let end = pkt.instances.len() as u32;
            pkt.draws.push(LiveMeshDraw {
                mesh_key: batch.mesh_key,
                texture_key: batch.texture_key,
                indices: 0..mesh_idx_count,
                instances: start..end,
                alpha_masked: batch.alpha_masked,
                two_sided: batch.two_sided,
                cast_shadow: batch.cast_shadow,
                near_shadow: batch.cast_shadow,
                shadow_only: false,
            });
        }
        pkt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_v1_snapshot() -> SceneSnapshot {
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        SceneSnapshot {
            width: 320,
            height: 180,
            meshes: vec![SavedMesh {
                key: 101,
                vertices: vec![
                    LiveVertex {
                        pos: [0.0, 100.0, 0.0],
                        normal: [0.0, -1.0, 0.0],
                        uv: [0.0, 0.0],
                    },
                    LiveVertex {
                        pos: [10.0, 100.0, 0.0],
                        normal: [0.0, -1.0, 0.0],
                        uv: [1.0, 0.0],
                    },
                    LiveVertex {
                        pos: [5.0, 100.0, 10.0],
                        normal: [0.0, -1.0, 0.0],
                        uv: [0.5, 1.0],
                    },
                ],
                indices: vec![0, 1, 2],
            }],
            skinned_meshes: Vec::new(),
            textures: vec![SavedTexture {
                key: 55,
                width: 2,
                height: 2,
                format: LiveTextureFormat::Rgba8Srgb,
                bytes: vec![200u8; 16],
            }],
            packet: LiveFramePacket {
                view_projection: [[1.0; 4]; 4],
                inv_view_projection: [[1.0; 4]; 4],
                camera_world_z: 120.0,
                water_level_rel_z: -50.0,
                water_enabled: true,
                time_seconds: 12.5,
                sun_direction: [0.3, -0.4, 0.86],
                sun_color: [1.0, 0.95, 0.88],
                sun_intensity: 3.1,
                instances: vec![LiveInstance {
                    rows: ident,
                    tint: [1.0, 1.0, 1.0, 0.0],
                    material_params: [0.7, 0.0, 0.0, 0.0],
                }],
                skinned_instances: Vec::new(),
                bone_matrices: Vec::new(),
                lights: Vec::new(),
                draws: vec![LiveMeshDraw {
                    mesh_key: 101,
                    texture_key: 55,
                    indices: 0..3,
                    instances: 0..1,
                    alpha_masked: false,
                    two_sided: false,
                    cast_shadow: true,
                    near_shadow: true,
                    shadow_only: false,
                }],
                skinned_draws: Vec::new(),
                landscape_draws: Vec::new(),
            },
        }
    }

    #[test]
    fn v1_snapshot_reads_cleanly_in_both_v1_and_v2_loaders() {
        let dir = std::env::temp_dir().join(format!("ark_snap_v1_{}", std::process::id()));
        let path = dir.join("scene_v1.bin");
        let snap = sample_v1_snapshot();
        snap.save_to_file(&path).expect("save v1");

        let loaded_v1 = SceneSnapshot::load_from_file(&path).expect("load v1");
        assert_eq!(loaded_v1.width, 320);
        assert_eq!(loaded_v1.meshes.len(), 1);
        assert_eq!(loaded_v1.textures.len(), 1);

        let loaded_v2 = SceneSnapshotV2::load_from_file(&path).expect("load v1 via v2 reader");
        assert_eq!(loaded_v2.version, 1);
        assert_eq!(loaded_v2.base.width, 320);
        assert!(loaded_v2.materials.is_empty());
        assert!(loaded_v2.nanite_meshes.is_empty());
        assert!(loaded_v2.landscape_weightmaps.is_empty());
        assert!(loaded_v2.clutter_batches.is_empty());
        assert!(loaded_v2.slate_overlay.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v2_snapshot_roundtrips_all_pillars_and_is_v1_readable() {
        let dir = std::env::temp_dir().join(format!("ark_snap_v2_{}", std::process::id()));
        let path = dir.join("scene_v2.bin");

        let mut v2 = SceneSnapshotV2::from_v1(sample_v1_snapshot());
        v2.materials.push(SavedPbrMaterial {
            material_key: 9001,
            name: "MI_PalmFrond_Tropical".into(),
            albedo_tex_key: 55,
            normal_tex_key: 56,
            orm_tex_key: 57,
            emissive_tex_key: 0,
            base_tint: [0.45, 0.72, 0.22, 1.0],
            emissive_tint: [0.0, 0.0, 0.0, 0.0],
            pbr_scalars: [0.62, 0.0, 0.5, 1.0],
            alpha_cutoff: 0.33,
            flags: 0b111,
        });
        v2.nanite_meshes.push(SavedNaniteMesh {
            key: 7007,
            cluster_count: 14,
            lod_error_px: 0.85,
            vertices: vec![
                LiveVertex {
                    pos: [1.0, 2.0, 3.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                },
                LiveVertex {
                    pos: [4.0, 2.0, 3.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [1.0, 0.0],
                },
                LiveVertex {
                    pos: [2.0, 5.0, 3.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.5, 1.0],
                },
            ],
            indices: vec![0, 1, 2],
            material_keys: vec![9001],
        });
        v2.landscape_weightmaps.push(SavedLandscapeWeightmap {
            tile_mesh_key: 101,
            width: 4,
            height: 4,
            layer_count: 4,
            layer_names: vec![
                "BeachSand".into(),
                "WetSand".into(),
                "JungleGrass".into(),
                "CliffRock".into(),
            ],
            layer_albedo_keys: vec![1, 2, 3, 4],
            layer_normal_keys: vec![11, 12, 13, 14],
            splat_weights: vec![255, 0, 0, 0].repeat(16),
        });
        v2.clutter_batches.push(SavedClutterBatch {
            mesh_key: 7007,
            material_key: 9001,
            texture_key: 55,
            instances: vec![LiveInstance {
                rows: [
                    [1.0, 0.0, 0.0, 15.0],
                    [0.0, 1.0, 0.0, 25.0],
                    [0.0, 0.0, 1.0, 0.0],
                ],
                tint: [0.8, 0.75, 0.65, 0.0],
                material_params: [0.85, 0.0, 0.0, 0.0],
            }],
            alpha_masked: true,
            two_sided: true,
            cast_shadow: true,
        });
        v2.slate_overlay = Some(SavedSlateOverlay {
            width: 4,
            height: 2,
            blend_mode: 3,
            rgba8: vec![255, 220, 90, 128].repeat(8),
        });

        v2.save_to_file(&path).expect("save v2");

        // Backward-compatible base load from v2 file succeeds
        let base_only = SceneSnapshot::load_from_file(&path).expect("v1 loader reads v2 base");
        assert_eq!(base_only.width, 320);

        // Full v2 roundtrip preserves every pillar cleanly
        let back = SceneSnapshotV2::load_from_file(&path).expect("load v2");
        assert_eq!(back.version, 2);
        assert_eq!(back.materials, v2.materials);
        assert_eq!(back.nanite_meshes.len(), 1);
        assert_eq!(back.nanite_meshes[0].cluster_count, 14);
        assert_eq!(back.nanite_meshes[0].material_keys, vec![9001]);
        assert_eq!(back.landscape_weightmaps, v2.landscape_weightmaps);
        assert_eq!(back.clutter_batches.len(), 1);
        assert_eq!(back.clutter_batches[0].instances.len(), 1);
        assert_eq!(back.slate_overlay, v2.slate_overlay);

        // Replay packet merges clutter batch cleanly
        let pkt = back.build_replay_packet();
        assert_eq!(pkt.draws.len(), 2);
        assert_eq!(pkt.instances.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
