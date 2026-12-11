//! Zero-clone buffered `ARKVKSP2` writer: streams the byte-identical v2 wire format directly
//! from borrowed slices (sorted `&SavedMesh` / `&SavedTexture` / ... references plus
//! `&LiveFramePacket`) with no vertex, index, or texture heap cloning. Only bounded
//! 8,192-vertex scratch chunks are reused to strip the in-memory tangent field for the
//! legacy vertex layout (and to emit tangents in Section 9) without materializing a
//! second copy of any mesh. Output goes through a 4 MiB `BufWriter` to a `.tmp` sibling
//! that is atomically renamed over the target path.

use std::path::PathBuf;

use super::io::*;
use super::*;

/// Max vertices encoded into the reused scratch buffer at a time (256 KiB legacy vertices,
/// 512 KiB legacy skinned vertices, 128 KiB tangents) — bounded regardless of snapshot size.
const BORROWED_CHUNK_VERTS: usize = 8192;

/// Borrowed view of a v2 snapshot: every collection is a slice of references (or a plain
/// borrowed slice) owned by the caller, so writing never clones vertex/index/texture data.
pub struct BorrowedSnapshotV2<'a> {
    pub width: u32,
    pub height: u32,
    pub meshes: &'a [&'a SavedMesh],
    pub skinned_meshes: &'a [&'a SavedSkinnedMesh],
    pub textures: &'a [&'a SavedTexture],
    pub packet: &'a LiveFramePacket,
    pub materials: &'a [&'a SavedPbrMaterial],
    pub nanite_meshes: &'a [&'a SavedNaniteMesh],
    pub landscape_weightmaps: &'a [&'a SavedLandscapeWeightmap],
    pub clutter_batches: &'a [&'a SavedClutterBatch],
    pub slate_overlay: Option<&'a SavedSlateOverlay>,
    pub universal_materials: &'a [UniversalMaterialGpu],
    pub material_table_hash: u64,
    pub material_bindings: &'a [SavedMaterialBinding],
    pub frame_params: Option<LiveFrameParams>,
}

/// Reused bounded scratch for legacy-vertex / tangent chunk encoding (never grows with
/// total snapshot size beyond one chunk).
#[derive(Default)]
struct BorrowedScratch {
    legacy: Vec<LegacyLiveVertex>,
    legacy_skinned: Vec<LegacyLiveSkinnedVertex>,
    tangents: Vec<[f32; 4]>,
}

fn write_legacy_vertices<W: Write>(
    w: &mut W,
    vertices: &[LiveVertex],
    scratch: &mut Vec<LegacyLiveVertex>,
) -> std::io::Result<()> {
    write_u32(w, vertices.len() as u32)?;
    for chunk in vertices.chunks(BORROWED_CHUNK_VERTS) {
        scratch.clear();
        scratch.extend(chunk.iter().map(|v| LegacyLiveVertex {
            pos: v.pos,
            normal: v.normal,
            uv: v.uv,
        }));
        w.write_all(cast_slice(scratch))?;
    }
    Ok(())
}

fn write_legacy_skinned_vertices<W: Write>(
    w: &mut W,
    vertices: &[LiveSkinnedVertex],
    scratch: &mut Vec<LegacyLiveSkinnedVertex>,
) -> std::io::Result<()> {
    write_u32(w, vertices.len() as u32)?;
    for chunk in vertices.chunks(BORROWED_CHUNK_VERTS) {
        scratch.clear();
        scratch.extend(chunk.iter().map(|v| LegacyLiveSkinnedVertex {
            pos: v.pos,
            normal: v.normal,
            uv: v.uv,
            joints: v.joints,
            weights: v.weights,
        }));
        w.write_all(cast_slice(scratch))?;
    }
    Ok(())
}

fn write_tangent_values<W: Write, I: Iterator<Item = [f32; 4]>>(
    w: &mut W,
    len: usize,
    tangents: I,
    scratch: &mut Vec<[f32; 4]>,
) -> std::io::Result<()> {
    write_u32(w, len as u32)?;
    scratch.clear();
    for tangent in tangents {
        scratch.push(tangent);
        if scratch.len() == BORROWED_CHUNK_VERTS {
            w.write_all(cast_slice(scratch))?;
            scratch.clear();
        }
    }
    if !scratch.is_empty() {
        w.write_all(cast_slice(scratch))?;
        scratch.clear();
    }
    Ok(())
}

fn write_base_payload_borrowed<W: Write>(
    width: u32,
    height: u32,
    meshes: &[&SavedMesh],
    skinned_meshes: &[&SavedSkinnedMesh],
    textures: &[&SavedTexture],
    packet: &LiveFramePacket,
    scratch: &mut BorrowedScratch,
    w: &mut W,
) -> std::io::Result<()> {
    write_u32(w, width)?;
    write_u32(w, height)?;

    write_u32(w, meshes.len() as u32)?;
    for m in meshes {
        write_u64(w, m.key)?;
        write_legacy_vertices(w, &m.vertices, &mut scratch.legacy)?;
        write_pod_vec(w, &m.indices)?;
    }

    write_u32(w, skinned_meshes.len() as u32)?;
    for m in skinned_meshes {
        write_u64(w, m.key)?;
        write_legacy_skinned_vertices(w, &m.vertices, &mut scratch.legacy_skinned)?;
        write_pod_vec(w, &m.indices)?;
    }

    write_u32(w, textures.len() as u32)?;
    for t in textures {
        write_u64(w, t.key)?;
        write_u32(w, t.width)?;
        write_u32(w, t.height)?;
        w.write_all(&[format_to_u8(t.format)])?;
        write_bytes(w, &t.bytes)?;
    }

    let p = packet;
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

impl BorrowedSnapshotV2<'_> {
    /// Streams the exact `ARKVKSP2` bytes of the equivalent owned `SceneSnapshotV2`
    /// (same section order, tags, and field encodings as `SceneSnapshotV2::save_to_file`).
    pub fn write_to<W: Write>(&self, w: &mut W) -> std::io::Result<()> {
        let mut scratch = BorrowedScratch::default();

        w.write_all(MAGIC_V2)?;
        write_base_payload_borrowed(
            self.width,
            self.height,
            self.meshes,
            self.skinned_meshes,
            self.textures,
            self.packet,
            &mut scratch,
            w,
        )?;

        // Section 1: Rich PBR material descriptors
        write_u32(w, self.materials.len() as u32)?;
        for m in self.materials {
            write_u64(w, m.material_key)?;
            write_string(w, &m.name)?;
            write_u64(w, m.albedo_tex_key)?;
            write_u64(w, m.normal_tex_key)?;
            write_u64(w, m.orm_tex_key)?;
            write_u64(w, m.emissive_tex_key)?;
            w.write_all(cast_slice(&m.base_tint))?;
            w.write_all(cast_slice(&m.emissive_tint))?;
            w.write_all(cast_slice(&m.pbr_scalars))?;
            write_f32(w, m.alpha_cutoff)?;
            write_u32(w, m.flags)?;
        }

        // Section 2: Decoded Nanite cluster meshes
        write_u32(w, self.nanite_meshes.len() as u32)?;
        for nm in self.nanite_meshes {
            write_u64(w, nm.key)?;
            write_u32(w, nm.cluster_count)?;
            write_f32(w, nm.lod_error_px)?;
            write_legacy_vertices(w, &nm.vertices, &mut scratch.legacy)?;
            write_pod_vec(w, &nm.indices)?;
            write_pod_vec(w, &nm.material_keys)?;
        }

        // Section 3: Landscape multi-layer weightmap splat masks
        write_u32(w, self.landscape_weightmaps.len() as u32)?;
        for lw in self.landscape_weightmaps {
            write_u64(w, lw.tile_mesh_key)?;
            write_u32(w, lw.width)?;
            write_u32(w, lw.height)?;
            write_u32(w, lw.layer_count)?;
            write_u32(w, lw.layer_names.len() as u32)?;
            for name in &lw.layer_names {
                write_string(w, name)?;
            }
            write_pod_vec(w, &lw.layer_albedo_keys)?;
            write_pod_vec(w, &lw.layer_normal_keys)?;
            write_bytes(w, &lw.splat_weights)?;
        }

        // Section 4: Clutter instance batches
        write_u32(w, self.clutter_batches.len() as u32)?;
        for cb in self.clutter_batches {
            write_u64(w, cb.mesh_key)?;
            write_u64(w, cb.material_key)?;
            write_u64(w, cb.texture_key)?;
            write_pod_vec(w, &cb.instances)?;
            let flags = u8::from(cb.alpha_masked) | (u8::from(cb.two_sided) << 1) | (u8::from(cb.cast_shadow) << 2);
            w.write_all(&[flags])?;
        }

        // Section 5: Optional Slate HUD overlay buffer
        match self.slate_overlay {
            Some(slate) => {
                w.write_all(&[1u8])?;
                write_u32(w, slate.width)?;
                write_u32(w, slate.height)?;
                write_u32(w, slate.blend_mode)?;
                write_bytes(w, &slate.rgba8)?;
            }
            None => {
                w.write_all(&[0u8])?;
            }
        }

        // Trailing v2 live PBR/environment sections (EOF-safe for earlier 5-section v2 files):
        w.write_all(&[V2_LIVE_EXT_TAG])?;

        // Section 6: UniversalMaterialGpu storage-buffer table
        write_u64(w, self.material_table_hash)?;
        write_u32(w, self.universal_materials.len() as u32)?;
        for um in self.universal_materials {
            w.write_all(&universal_material_to_exact_le_bytes(um))?;
        }

        // Section 7: Per-material texture & slot bindings
        write_u32(w, self.material_bindings.len() as u32)?;
        for mb in self.material_bindings {
            write_u64(w, mb.key)?;
            write_u32(w, mb.binding.material_slot)?;
            write_u32(w, mb.binding.feature_flags)?;
            write_u64(w, mb.binding.albedo_tex_key)?;
            write_u64(w, mb.binding.normal_tex_key)?;
            write_u64(w, mb.binding.orm_tex_key)?;
            write_u64(w, mb.binding.emissive_tex_key)?;
        }

        // Section 8: Active UE5 LiveFrameParams
        match &self.frame_params {
            Some(fp) => {
                w.write_all(&[1u8])?;
                write_f32(w, fp.sun_intensity)?;
                write_f32x3(w, fp.sun_color_rgb)?;
                write_f32(w, fp.sky_intensity)?;
                write_f32x3(w, fp.sky_zenith_rgb)?;
                write_f32x3(w, fp.sky_horizon_rgb)?;
                write_f32x3(w, fp.lower_hemisphere_rgb)?;
                write_f32(w, fp.fog_density)?;
                write_f32(w, fp.fog_height_falloff)?;
                write_f32x3(w, fp.fog_inscattering_rgb)?;
                write_f32(w, fp.fog_start_distance)?;
                write_f32(w, fp.cloud_bottom_km)?;
                write_f32(w, fp.cloud_height_km)?;
                write_f32(w, fp.exposure_ev100)?;
                write_f32(w, fp.bloom_intensity)?;
                write_f32(w, fp.ao_intensity)?;
            }
            None => {
                w.write_all(&[0u8])?;
            }
        }

        // Section 9: Exact per-vertex [f32; 4] tangents (EOF-safe for earlier 5-/8-section v2 files)
        w.write_all(&[V2_TANGENT_EXT_TAG])?;
        write_u32(w, self.meshes.len() as u32)?;
        for m in self.meshes {
            write_tangent_values(
                w,
                m.vertices.len(),
                m.vertices.iter().map(|v| v.tangent),
                &mut scratch.tangents,
            )?;
        }
        write_u32(w, self.skinned_meshes.len() as u32)?;
        for m in self.skinned_meshes {
            write_tangent_values(
                w,
                m.vertices.len(),
                m.vertices.iter().map(|v| v.tangent),
                &mut scratch.tangents,
            )?;
        }
        write_u32(w, self.nanite_meshes.len() as u32)?;
        for nm in self.nanite_meshes {
            write_tangent_values(
                w,
                nm.vertices.len(),
                nm.vertices.iter().map(|v| v.tangent),
                &mut scratch.tangents,
            )?;
        }

        Ok(())
    }

    /// Writes to `<path>.tmp` through a 4 MiB `BufWriter`, flushes/closes, then atomically
    /// renames over `path`. On any write error the `.tmp` file is removed and `path` is
    /// left untouched.
    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let tmp = tmp_path(path);
        let file = File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        let write_result = {
            let mut w = BufWriter::with_capacity(4 * 1024 * 1024, file);
            self.write_to(&mut w).and_then(|()| w.flush())
        };
        if let Err(e) = write_result {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("write {}: {e}", path.display()));
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("rename {} -> {}: {e}", tmp.display(), path.display())
        })
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    PathBuf::from(tmp)
}

/// Streams `snapshot` (borrowed, zero vertex/texture cloning) to `path` via a 4 MiB
/// `BufWriter` and an atomic `.tmp` rename. Byte-identical to the equivalent owned
/// `SceneSnapshotV2::save_to_file`.
pub fn write_v2_snapshot_borrowed(snapshot: &BorrowedSnapshotV2<'_>, path: &Path) -> Result<(), String> {
    snapshot.save_to_file(path)
}
