//! Zero-dependency binary scene snapshot recorder & loader for instant `<1 s` offline RTX 3070
//! visual & performance iteration without relaunching `ArkAscended.exe`.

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

const MAGIC: &[u8; 8] = b"ARKVKSP1";

pub struct SavedMesh {
    pub key: u64,
    pub vertices: Vec<LiveVertex>,
    pub indices: Vec<u32>,
}

pub struct SavedSkinnedMesh {
    pub key: u64,
    pub vertices: Vec<LiveSkinnedVertex>,
    pub indices: Vec<u32>,
}

pub struct SavedTexture {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub format: LiveTextureFormat,
    pub bytes: Vec<u8>,
}

/// Self-contained GPU scene capture: all cached meshes, skinned meshes, real VT/non-VT textures,
/// and one complete `LiveFramePacket` from live `TheIsland_WP`.
pub struct SceneSnapshot {
    pub width: u32,
    pub height: u32,
    pub meshes: Vec<SavedMesh>,
    pub skinned_meshes: Vec<SavedSkinnedMesh>,
    pub textures: Vec<SavedTexture>,
    pub packet: LiveFramePacket,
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

fn read_pod_vec<T: Pod + Zeroable>(r: &mut impl Read) -> std::io::Result<Vec<T>> {
    let len = read_u32(r)? as usize;
    let mut out = vec![T::zeroed(); len];
    let byte_len = len * std::mem::size_of::<T>();
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, byte_len) };
    r.read_exact(bytes)?;
    Ok(out)
}

impl SceneSnapshot {
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("write {}: {e}", path.display());

        w.write_all(MAGIC).map_err(io)?;
        write_u32(&mut w, self.width).map_err(io)?;
        write_u32(&mut w, self.height).map_err(io)?;

        write_u32(&mut w, self.meshes.len() as u32).map_err(io)?;
        for m in &self.meshes {
            write_u64(&mut w, m.key).map_err(io)?;
            write_pod_vec(&mut w, &m.vertices).map_err(io)?;
            write_pod_vec(&mut w, &m.indices).map_err(io)?;
        }

        write_u32(&mut w, self.skinned_meshes.len() as u32).map_err(io)?;
        for m in &self.skinned_meshes {
            write_u64(&mut w, m.key).map_err(io)?;
            write_pod_vec(&mut w, &m.vertices).map_err(io)?;
            write_pod_vec(&mut w, &m.indices).map_err(io)?;
        }

        write_u32(&mut w, self.textures.len() as u32).map_err(io)?;
        for t in &self.textures {
            write_u64(&mut w, t.key).map_err(io)?;
            write_u32(&mut w, t.width).map_err(io)?;
            write_u32(&mut w, t.height).map_err(io)?;
            w.write_all(&[format_to_u8(t.format)]).map_err(io)?;
            write_u32(&mut w, t.bytes.len() as u32).map_err(io)?;
            w.write_all(&t.bytes).map_err(io)?;
        }

        let p = &self.packet;
        w.write_all(cast_slice(&p.view_projection)).map_err(io)?;
        w.write_all(cast_slice(&p.inv_view_projection)).map_err(io)?;
        write_f32(&mut w, p.camera_world_z).map_err(io)?;
        write_f32(&mut w, p.water_level_rel_z).map_err(io)?;
        w.write_all(&[u8::from(p.water_enabled)]).map_err(io)?;
        write_f32(&mut w, p.time_seconds).map_err(io)?;
        w.write_all(cast_slice(&p.sun_direction)).map_err(io)?;
        w.write_all(cast_slice(&p.sun_color)).map_err(io)?;
        write_f32(&mut w, p.sun_intensity).map_err(io)?;

        write_pod_vec(&mut w, &p.instances).map_err(io)?;
        write_pod_vec(&mut w, &p.skinned_instances).map_err(io)?;
        write_pod_vec(&mut w, &p.bone_matrices).map_err(io)?;
        write_pod_vec(&mut w, &p.lights).map_err(io)?;

        write_u32(&mut w, p.draws.len() as u32).map_err(io)?;
        for d in &p.draws {
            write_u64(&mut w, d.mesh_key).map_err(io)?;
            write_u64(&mut w, d.texture_key).map_err(io)?;
            write_u32(&mut w, d.indices.start).map_err(io)?;
            write_u32(&mut w, d.indices.end).map_err(io)?;
            write_u32(&mut w, d.instances.start).map_err(io)?;
            write_u32(&mut w, d.instances.end).map_err(io)?;
            let flags = u8::from(d.alpha_masked)
                | (u8::from(d.two_sided) << 1)
                | (u8::from(d.cast_shadow) << 2)
                | (u8::from(d.shadow_only) << 3)
                | (u8::from(d.near_shadow) << 4);
            w.write_all(&[flags]).map_err(io)?;
        }

        write_u32(&mut w, p.skinned_draws.len() as u32).map_err(io)?;
        for d in &p.skinned_draws {
            write_u64(&mut w, d.mesh_key).map_err(io)?;
            write_u64(&mut w, d.texture_key).map_err(io)?;
            write_u32(&mut w, d.indices.start).map_err(io)?;
            write_u32(&mut w, d.indices.end).map_err(io)?;
            write_u32(&mut w, d.instances.start).map_err(io)?;
            write_u32(&mut w, d.instances.end).map_err(io)?;
            let flags = u8::from(d.alpha_masked)
                | (u8::from(d.two_sided) << 1)
                | (u8::from(d.cast_shadow) << 2)
                | (u8::from(d.shadow_only) << 3);
            w.write_all(&[flags]).map_err(io)?;
        }

        write_u32(&mut w, p.landscape_draws.len() as u32).map_err(io)?;
        for d in &p.landscape_draws {
            write_u64(&mut w, d.mesh_key).map_err(io)?;
            write_u32(&mut w, d.instances.start).map_err(io)?;
            write_u32(&mut w, d.instances.end).map_err(io)?;
        }

        w.flush().map_err(io)?;
        Ok(())
    }

    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, file);
        let io = |e: std::io::Error| format!("read {}: {e}", path.display());

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(io)?;
        if &magic != MAGIC {
            return Err(format!("bad snapshot magic in {}", path.display()));
        }
        let width = read_u32(&mut r).map_err(io)?;
        let height = read_u32(&mut r).map_err(io)?;

        let mesh_count = read_u32(&mut r).map_err(io)? as usize;
        let mut meshes = Vec::with_capacity(mesh_count);
        for _ in 0..mesh_count {
            let key = read_u64(&mut r).map_err(io)?;
            let vertices = read_pod_vec::<LiveVertex>(&mut r).map_err(io)?;
            let indices = read_pod_vec::<u32>(&mut r).map_err(io)?;
            meshes.push(SavedMesh {
                key,
                vertices,
                indices,
            });
        }

        let skel_count = read_u32(&mut r).map_err(io)? as usize;
        let mut skinned_meshes = Vec::with_capacity(skel_count);
        for _ in 0..skel_count {
            let key = read_u64(&mut r).map_err(io)?;
            let vertices = read_pod_vec::<LiveSkinnedVertex>(&mut r).map_err(io)?;
            let indices = read_pod_vec::<u32>(&mut r).map_err(io)?;
            skinned_meshes.push(SavedSkinnedMesh {
                key,
                vertices,
                indices,
            });
        }

        let tex_count = read_u32(&mut r).map_err(io)? as usize;
        let mut textures = Vec::with_capacity(tex_count);
        for _ in 0..tex_count {
            let key = read_u64(&mut r).map_err(io)?;
            let tw = read_u32(&mut r).map_err(io)?;
            let th = read_u32(&mut r).map_err(io)?;
            let format = u8_to_format(read_u8(&mut r).map_err(io)?)?;
            let blen = read_u32(&mut r).map_err(io)? as usize;
            let mut bytes = vec![0u8; blen];
            r.read_exact(&mut bytes).map_err(io)?;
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
        let camera_world_z = read_f32(&mut r).map_err(io)?;
        let water_level_rel_z = read_f32(&mut r).map_err(io)?;
        let water_enabled = read_u8(&mut r).map_err(io)? != 0;
        let time_seconds = read_f32(&mut r).map_err(io)?;
        let mut sun_direction = [0.0f32; 3];
        let mut sun_color = [0.0f32; 3];
        r.read_exact(bytemuck::cast_slice_mut(&mut sun_direction))
            .map_err(io)?;
        r.read_exact(bytemuck::cast_slice_mut(&mut sun_color))
            .map_err(io)?;
        let sun_intensity = read_f32(&mut r).map_err(io)?;

        let instances = read_pod_vec::<LiveInstance>(&mut r).map_err(io)?;
        let skinned_instances = read_pod_vec::<LiveSkinnedInstance>(&mut r).map_err(io)?;
        let bone_matrices = read_pod_vec::<LiveBoneMatrix>(&mut r).map_err(io)?;
        let lights = read_pod_vec::<LiveLight>(&mut r).map_err(io)?;

        let draw_count = read_u32(&mut r).map_err(io)? as usize;
        let mut draws = Vec::with_capacity(draw_count);
        for _ in 0..draw_count {
            let mesh_key = read_u64(&mut r).map_err(io)?;
            let texture_key = read_u64(&mut r).map_err(io)?;
            let is = read_u32(&mut r).map_err(io)?;
            let ie = read_u32(&mut r).map_err(io)?;
            let ins = read_u32(&mut r).map_err(io)?;
            let ine = read_u32(&mut r).map_err(io)?;
            let flags = read_u8(&mut r).map_err(io)?;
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

        let sdraw_count = read_u32(&mut r).map_err(io)? as usize;
        let mut skinned_draws = Vec::with_capacity(sdraw_count);
        for _ in 0..sdraw_count {
            let mesh_key = read_u64(&mut r).map_err(io)?;
            let texture_key = read_u64(&mut r).map_err(io)?;
            let is = read_u32(&mut r).map_err(io)?;
            let ie = read_u32(&mut r).map_err(io)?;
            let ins = read_u32(&mut r).map_err(io)?;
            let ine = read_u32(&mut r).map_err(io)?;
            let flags = read_u8(&mut r).map_err(io)?;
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

        let ldraw_count = read_u32(&mut r).map_err(io)? as usize;
        let mut landscape_draws = Vec::with_capacity(ldraw_count);
        for _ in 0..ldraw_count {
            let mesh_key = read_u64(&mut r).map_err(io)?;
            let ins = read_u32(&mut r).map_err(io)?;
            let ine = read_u32(&mut r).map_err(io)?;
            landscape_draws.push(LiveLandscapeDraw {
                mesh_key,
                instances: ins..ine,
            });
        }

        Ok(Self {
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
}
