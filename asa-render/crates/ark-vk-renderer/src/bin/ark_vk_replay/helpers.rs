//! Replay helpers: PNG IO, snapshot application, steady-state render timing, and per-pass GPU ms JSON.

use std::{
    fs::File,
    io::{BufWriter, Read, Write},
    path::Path,
};

use ark_vk_renderer::{
    live::{LiveBackend, LiveFramePacket, LiveTextureUpload},
    snapshot::SceneSnapshotV2,
};

const RAW_RGBA_MAGIC: &[u8; 8] = b"ARKRGBA1";

pub(super) fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

pub(super) fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc
        .write_header()
        .map_err(|e| format!("png header {}: {e}", path.display()))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| format!("png write {}: {e}", path.display()))
}

pub(super) fn read_png_rgba(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let dec = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = dec
        .read_info()
        .map_err(|e| format!("png info {}: {e}", path.display()))?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("png decode {}: {e}", path.display()))?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for px in raw.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        other => return Err(format!("unsupported ref color type {other:?}")),
    };
    Ok((info.width, info.height, rgba))
}

/// Loads raw RGBA from a sibling `.rgba` sidecar (~2 ms) if fresher than the `.png`,
/// otherwise decodes the PNG once and writes the uncompressed `.rgba` sidecar for future runs.
pub(super) fn load_ref_rgba_fast(png_path: &Path) -> Result<(u32, u32, Vec<u8>, bool), String> {
    let sidecar = png_path.with_extension("rgba");
    let png_mtime = std::fs::metadata(png_path).and_then(|m| m.modified()).ok();
    let sc_mtime = std::fs::metadata(&sidecar).and_then(|m| m.modified()).ok();
    if let (Some(pm), Some(sm)) = (png_mtime, sc_mtime) {
        if sm >= pm {
            if let Ok(mut f) = File::open(&sidecar) {
                let mut hdr = [0u8; 16];
                if f.read_exact(&mut hdr).is_ok() && &hdr[0..8] == RAW_RGBA_MAGIC {
                    let w = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
                    let h = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
                    let expected = (w as usize) * (h as usize) * 4;
                    let mut rgba = vec![0u8; expected];
                    if f.read_exact(&mut rgba).is_ok() {
                        return Ok((w, h, rgba, true));
                    }
                }
            }
        }
    }
    let (w, h, rgba) = read_png_rgba(png_path)?;
    if let Ok(mut f) = File::create(&sidecar) {
        let _ = f.write_all(RAW_RGBA_MAGIC);
        let _ = f.write_all(&w.to_le_bytes());
        let _ = f.write_all(&h.to_le_bytes());
        let _ = f.write_all(&rgba);
    }
    Ok((w, h, rgba, false))
}

pub(super) fn apply_snapshot_v2(backend: &mut LiveBackend, snap_v2: &SceneSnapshotV2) {
    let snap = &snap_v2.base;
    for m in &snap.meshes {
        backend.upload_mesh(m.key, &m.vertices, &m.indices);
    }
    for nm in &snap_v2.nanite_meshes {
        backend.upload_mesh(nm.key, &nm.vertices, &nm.indices);
    }
    for m in &snap.skinned_meshes {
        backend.upload_skinned_mesh(m.key, &m.vertices, &m.indices);
    }
    for t in &snap.textures {
        backend.upload_texture(
            t.key,
            LiveTextureUpload {
                width: t.width,
                height: t.height,
                format: t.format,
                bytes: &t.bytes,
            },
        );
    }
    if !snap_v2.universal_materials.is_empty() {
        backend.upload_universal_materials(&snap_v2.universal_materials, snap_v2.material_table_hash);
    }
    for mb in &snap_v2.material_bindings {
        backend.register_material_binding(mb.key, mb.binding);
    }
    for lw in &snap_v2.landscape_weightmaps {
        backend.upload_landscape_weightmap(lw.tile_mesh_key, lw.width, lw.height, &lw.splat_weights);
    }
    if let Some(fp) = snap_v2.frame_params {
        backend.set_frame_params(fp);
    }
}

pub(super) fn render_steady(
    backend: &mut LiveBackend,
    packet: &LiveFramePacket,
    frames: usize,
) -> Result<(f64, f64, f64, Vec<u8>), String> {
    let mut gpu_times = Vec::with_capacity(frames);
    let mut last_rgba = Vec::new();
    for _ in 0..frames {
        let img = backend.render(packet)?;
        gpu_times.push(img.gpu_ms);
        last_rgba = img.rgba;
    }
    let mut steady = if frames > 1 { gpu_times[1..].to_vec() } else { gpu_times };
    steady.sort_by(|a, b| a.total_cmp(b));
    let med = steady[steady.len() / 2];
    let min = steady[0];
    let max = *steady.last().unwrap();
    Ok((med, min, max, last_rgba))
}

/// Stage 3J.2: per-pass GPU timestamp snapshot captured from `LiveBackend`
/// after the timed frames render. Values are sanitized to finite, non-negative
/// ms so the stdout line and `--json-out` field are always valid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PassGpuSnapshot {
    pub(super) shadow_ms: f32,
    pub(super) opaque_total_ms: f32,
    pub(super) sky_clouds_ms: f32,
    pub(super) water_ms: f32,
    pub(super) z_prepass_ms: f32,
    pub(super) post_ms: f32,
    pub(super) opaque_shade_ms: f32,
    pub(super) state_changes_saved: u64,
    pub(super) far_shadow_skips: u64,
    pub(super) far_shadow_skipped: bool,
}

pub(super) fn sanitize_pass_ms(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

impl PassGpuSnapshot {
    pub(super) fn from_parts(
        pass_gpu_ms: [f32; 6],
        z_prepass_ms: f32,
        opaque_shade_ms: f32,
        state_changes_saved: u64,
        far_shadow_skipped: bool,
        far_shadow_skips: u64,
    ) -> Self {
        // `pass_gpu_ms` order: [shadow, opaque_total, sky_clouds, water, z_prepass, post].
        Self {
            shadow_ms: sanitize_pass_ms(pass_gpu_ms[0]),
            opaque_total_ms: sanitize_pass_ms(pass_gpu_ms[1]),
            sky_clouds_ms: sanitize_pass_ms(pass_gpu_ms[2]),
            water_ms: sanitize_pass_ms(pass_gpu_ms[3]),
            z_prepass_ms: sanitize_pass_ms(z_prepass_ms),
            post_ms: sanitize_pass_ms(pass_gpu_ms[5]),
            opaque_shade_ms: sanitize_pass_ms(opaque_shade_ms),
            state_changes_saved,
            far_shadow_skips,
            far_shadow_skipped,
        }
    }

    pub(super) fn capture(backend: &LiveBackend) -> Self {
        Self::from_parts(
            backend.last_pass_gpu_ms(),
            backend.last_z_prepass_ms(),
            backend.last_opaque_shade_ms(),
            backend.last_draw_state_changes_saved(),
            backend.last_far_shadow_skipped(),
            backend.far_shadow_skips(),
        )
    }

    pub(super) fn format_line(&self) -> String {
        format!(
            "passes_ms: shadow={:.2} z_prepass={:.2} opaque_shade={:.2} sky_clouds={:.2} water={:.2} post={:.2} | state_saved={} far_shadow_skips={}",
            self.shadow_ms,
            self.z_prepass_ms,
            self.opaque_shade_ms,
            self.sky_clouds_ms,
            self.water_ms,
            self.post_ms,
            self.state_changes_saved,
            self.far_shadow_skips,
        )
    }

    pub(super) fn to_json_field(&self) -> String {
        format!(
            "\"pass_gpu_ms\":{{\"shadow_ms\":{:.2},\"z_prepass_ms\":{:.2},\"opaque_shade_ms\":{:.2},\"opaque_total_ms\":{:.2},\"sky_clouds_ms\":{:.2},\"water_ms\":{:.2},\"post_ms\":{:.2},\"state_changes_saved\":{},\"far_shadow_skips\":{},\"far_shadow_skipped\":{}}}",
            self.shadow_ms,
            self.z_prepass_ms,
            self.opaque_shade_ms,
            self.opaque_total_ms,
            self.sky_clouds_ms,
            self.water_ms,
            self.post_ms,
            self.state_changes_saved,
            self.far_shadow_skips,
            self.far_shadow_skipped,
        )
    }
}

/// Append the additive `"pass_gpu_ms":{...}` field to an existing JSON object
/// string (before its closing `}`), preserving a trailing newline if present.
/// Existing fields are untouched.
pub(super) fn inject_pass_gpu_ms(json: &str, snap: &PassGpuSnapshot) -> String {
    let had_newline = json.ends_with('\n');
    let trimmed = json.trim_end();
    let suffix = if had_newline { "\n" } else { "" };
    match trimmed.strip_suffix('}') {
        Some(body) => format!("{body},{}}}{suffix}", snap.to_json_field()),
        None => format!("{trimmed},{}", snap.to_json_field()),
    }
}
