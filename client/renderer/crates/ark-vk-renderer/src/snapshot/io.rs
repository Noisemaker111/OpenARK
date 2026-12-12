//! Binary snapshot IO: universal-material LE codecs, pod/string readers & writers, base v1/v2 payload.

use super::*;

/// Decodes one 144-byte little-endian `UniversalMaterialGpu` descriptor preserving exact bit patterns.
#[must_use]
pub fn universal_material_from_le_bytes(bytes: &[u8; UniversalMaterialGpu::SIZE_BYTES]) -> UniversalMaterialGpu {
    let word = |idx: usize| -> u32 {
        let off = idx * 4;
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let fword = |idx: usize| -> f32 { f32::from_bits(word(idx)) };
    UniversalMaterialGpu {
        tex_primary: [word(0), word(1), word(2), word(3)],
        tex_secondary: [word(4), word(5), word(6), word(7)],
        flags_and_swizzle: [word(8), word(9), word(10), word(11)],
        base_color_alpha_clip: [fword(12), fword(13), fword(14), fword(15)],
        pbr_scalars: [fword(16), fword(17), fword(18), fword(19)],
        emissive_color_intensity: [fword(20), fword(21), fword(22), fword(23)],
        subsurface_color_strength: [fword(24), fword(25), fword(26), fword(27)],
        detail_triplanar_wind: [fword(28), fword(29), fword(30), fword(31)],
        coat_wetness_uv: [fword(32), fword(33), fword(34), fword(35)],
    }
}

/// Encodes one 144-byte little-endian `UniversalMaterialGpu` preserving exact raw bit patterns.
#[must_use]
pub fn universal_material_to_exact_le_bytes(m: &UniversalMaterialGpu) -> [u8; UniversalMaterialGpu::SIZE_BYTES] {
    let mut out = [0u8; UniversalMaterialGpu::SIZE_BYTES];
    let mut put = |idx: usize, bits: u32| {
        let off = idx * 4;
        out[off..off + 4].copy_from_slice(&bits.to_le_bytes());
    };
    for i in 0..4 {
        put(i, m.tex_primary[i]);
        put(4 + i, m.tex_secondary[i]);
        put(8 + i, m.flags_and_swizzle[i]);
        put(12 + i, m.base_color_alpha_clip[i].to_bits());
        put(16 + i, m.pbr_scalars[i].to_bits());
        put(20 + i, m.emissive_color_intensity[i].to_bits());
        put(24 + i, m.subsurface_color_strength[i].to_bits());
        put(28 + i, m.detail_triplanar_wind[i].to_bits());
        put(32 + i, m.coat_wetness_uv[i].to_bits());
    }
    out
}

pub(super) fn format_to_u8(f: LiveTextureFormat) -> u8 {
    match f {
        LiveTextureFormat::Bgra8Srgb => 0,
        LiveTextureFormat::Rgba8Srgb => 1,
        LiveTextureFormat::Bc1Srgb => 2,
        LiveTextureFormat::Bc2Srgb => 3,
        LiveTextureFormat::Bc3Srgb => 4,
        LiveTextureFormat::Bc7Srgb => 5,
        LiveTextureFormat::R8Unorm => 6,
        LiveTextureFormat::Rgba8Unorm => 7,
        LiveTextureFormat::Bc1Unorm => 8,
        LiveTextureFormat::Bc3Unorm => 9,
        LiveTextureFormat::Bc4Unorm => 10,
        LiveTextureFormat::Bc5Unorm => 11,
        LiveTextureFormat::Bc7Unorm => 12,
    }
}

pub(super) fn u8_to_format(v: u8) -> Result<LiveTextureFormat, String> {
    match v {
        0 => Ok(LiveTextureFormat::Bgra8Srgb),
        1 => Ok(LiveTextureFormat::Rgba8Srgb),
        2 => Ok(LiveTextureFormat::Bc1Srgb),
        3 => Ok(LiveTextureFormat::Bc2Srgb),
        4 => Ok(LiveTextureFormat::Bc3Srgb),
        5 => Ok(LiveTextureFormat::Bc7Srgb),
        6 => Ok(LiveTextureFormat::R8Unorm),
        7 => Ok(LiveTextureFormat::Rgba8Unorm),
        8 => Ok(LiveTextureFormat::Bc1Unorm),
        9 => Ok(LiveTextureFormat::Bc3Unorm),
        10 => Ok(LiveTextureFormat::Bc4Unorm),
        11 => Ok(LiveTextureFormat::Bc5Unorm),
        12 => Ok(LiveTextureFormat::Bc7Unorm),
        other => Err(format!("unknown snapshot texture format tag {other}")),
    }
}

pub(super) fn write_u32(w: &mut impl Write, v: u32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

pub(super) fn write_u64(w: &mut impl Write, v: u64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

pub(super) fn write_f32(w: &mut impl Write, v: f32) -> std::io::Result<()> {
    w.write_all(&v.to_bits().to_le_bytes())
}

pub(super) fn write_f32x3(w: &mut impl Write, v: [f32; 3]) -> std::io::Result<()> {
    write_f32(w, v[0])?;
    write_f32(w, v[1])?;
    write_f32(w, v[2])
}

pub(super) fn write_string(w: &mut impl Write, s: &str) -> std::io::Result<()> {
    let bytes = s.as_bytes();
    write_u32(w, bytes.len() as u32)?;
    w.write_all(bytes)
}

pub(super) fn write_bytes(w: &mut impl Write, b: &[u8]) -> std::io::Result<()> {
    write_u32(w, b.len() as u32)?;
    w.write_all(b)
}

pub(super) fn write_pod_vec<T: Pod>(w: &mut impl Write, v: &[T]) -> std::io::Result<()> {
    write_u32(w, v.len() as u32)?;
    w.write_all(cast_slice(v))
}

pub(super) fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub(super) fn read_u64(r: &mut impl Read) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

pub(super) fn read_f32(r: &mut impl Read) -> std::io::Result<f32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(f32::from_bits(u32::from_le_bytes(b)))
}

pub(super) fn read_f32x3(r: &mut impl Read) -> std::io::Result<[f32; 3]> {
    Ok([read_f32(r)?, read_f32(r)?, read_f32(r)?])
}

pub(super) fn read_u8(r: &mut impl Read) -> std::io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

pub(super) fn read_bytes(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let len = read_u32(r)? as usize;
    let mut out = vec![0u8; len];
    r.read_exact(&mut out)?;
    Ok(out)
}

pub(super) fn read_string(r: &mut impl Read) -> std::io::Result<String> {
    let bytes = read_bytes(r)?;
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub(super) fn read_pod_vec<T: Pod + Zeroable>(r: &mut impl Read) -> std::io::Result<Vec<T>> {
    let len = read_u32(r)? as usize;
    let mut out = vec![T::zeroed(); len];
    let byte_len = len * std::mem::size_of::<T>();
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, byte_len) };
    r.read_exact(bytes)?;
    Ok(out)
}

pub(super) fn write_base_payload(snap: &SceneSnapshot, w: &mut impl Write) -> std::io::Result<()> {
    write_u32(w, snap.width)?;
    write_u32(w, snap.height)?;

    write_u32(w, snap.meshes.len() as u32)?;
    for m in &snap.meshes {
        write_u64(w, m.key)?;
        let legacy: Vec<LegacyLiveVertex> = m
            .vertices
            .iter()
            .map(|v| LegacyLiveVertex {
                pos: v.pos,
                normal: v.normal,
                uv: v.uv,
            })
            .collect();
        write_pod_vec(w, &legacy)?;
        write_pod_vec(w, &m.indices)?;
    }

    write_u32(w, snap.skinned_meshes.len() as u32)?;
    for m in &snap.skinned_meshes {
        write_u64(w, m.key)?;
        let legacy: Vec<LegacyLiveSkinnedVertex> = m
            .vertices
            .iter()
            .map(|v| LegacyLiveSkinnedVertex {
                pos: v.pos,
                normal: v.normal,
                uv: v.uv,
                joints: v.joints,
                weights: v.weights,
            })
            .collect();
        write_pod_vec(w, &legacy)?;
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

pub(super) fn read_base_payload(r: &mut impl Read, path: &Path) -> Result<SceneSnapshot, String> {
    let io = |e: std::io::Error| format!("read {}: {e}", path.display());

    let width = read_u32(r).map_err(io)?;
    let height = read_u32(r).map_err(io)?;

    let mesh_count = read_u32(r).map_err(io)? as usize;
    let mut meshes = Vec::with_capacity(mesh_count);
    for _ in 0..mesh_count {
        let key = read_u64(r).map_err(io)?;
        let legacy_vertices = read_pod_vec::<LegacyLiveVertex>(r).map_err(io)?;
        let indices = read_pod_vec::<u32>(r).map_err(io)?;
        let vertices = upgrade_legacy_vertices(legacy_vertices, &indices);
        meshes.push(SavedMesh { key, vertices, indices });
    }

    let skel_count = read_u32(r).map_err(io)? as usize;
    let mut skinned_meshes = Vec::with_capacity(skel_count);
    for _ in 0..skel_count {
        let key = read_u64(r).map_err(io)?;
        let legacy_vertices = read_pod_vec::<LegacyLiveSkinnedVertex>(r).map_err(io)?;
        let indices = read_pod_vec::<u32>(r).map_err(io)?;
        let vertices = upgrade_legacy_skinned_vertices(legacy_vertices, &indices);
        skinned_meshes.push(SavedSkinnedMesh { key, vertices, indices });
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
    r.read_exact(bytemuck::cast_slice_mut(&mut ivp)).map_err(io)?;
    let camera_world_z = read_f32(r).map_err(io)?;
    let water_level_rel_z = read_f32(r).map_err(io)?;
    let water_enabled = read_u8(r).map_err(io)? != 0;
    let time_seconds = read_f32(r).map_err(io)?;
    let mut sun_direction = [0.0f32; 3];
    let mut sun_color = [0.0f32; 3];
    r.read_exact(bytemuck::cast_slice_mut(&mut sun_direction)).map_err(io)?;
    r.read_exact(bytemuck::cast_slice_mut(&mut sun_color)).map_err(io)?;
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
