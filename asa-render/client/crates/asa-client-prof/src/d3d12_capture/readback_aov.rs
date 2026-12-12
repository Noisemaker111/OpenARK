//! Lossless raw AOV readback: format/footprint tables, tight packing (2D + Texture3D),
//! depth preview, MRT/DSV/UAV binding resolution, caps (`ASA_CAPTURE_RT_READBACK=1`).

use super::CaptureStore;
use super::dump::RtReadbackError;
use super::resources::{DescriptorViewKind, DescriptorViewRecord, ResourceDimension};

/// Env cap: max staged AOV readbacks per captured frame (default [`DEFAULT_MAX_AOV_COUNT`]).
pub const ENV_CAPTURE_RT_MAX_COUNT: &str = "ASA_CAPTURE_RT_MAX_COUNT";
/// Env cap: max total staged readback bytes per frame (default 512 MiB).
pub const ENV_CAPTURE_RT_MAX_BYTES: &str = "ASA_CAPTURE_RT_MAX_BYTES";
/// Env cap: max staged bytes for a single RT/AOV (default 64 MiB).
pub const ENV_CAPTURE_RT_MAX_PER_RT_BYTES: &str = "ASA_CAPTURE_RT_MAX_PER_RT_BYTES";

pub const DEFAULT_MAX_AOV_COUNT: usize = 64;
pub const DEFAULT_MAX_AOV_FRAME_BYTES: usize = 512 * 1024 * 1024;
pub const DEFAULT_MAX_AOV_PER_RT_BYTES: usize = 64 * 1024 * 1024;

/// Descriptor-table UAV window scan depth past a table base (base may be an SRV).
pub const UAV_TABLE_SCAN_DESCRIPTORS: usize = 64;

/// Configurable AOV readback budgets (`ASA_CAPTURE_RT_MAX_*` env vars).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadbackCaps {
    pub max_count: usize,
    pub max_frame_bytes: usize,
    pub max_per_rt_bytes: usize,
}

impl Default for ReadbackCaps {
    fn default() -> Self {
        Self {
            max_count: DEFAULT_MAX_AOV_COUNT,
            max_frame_bytes: DEFAULT_MAX_AOV_FRAME_BYTES,
            max_per_rt_bytes: DEFAULT_MAX_AOV_PER_RT_BYTES,
        }
    }
}

impl ReadbackCaps {
    pub fn from_env_fn<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let parse = |key: &str, default: usize| {
            get(key)
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(default)
        };
        Self {
            max_count: parse(ENV_CAPTURE_RT_MAX_COUNT, DEFAULT_MAX_AOV_COUNT),
            max_frame_bytes: parse(ENV_CAPTURE_RT_MAX_BYTES, DEFAULT_MAX_AOV_FRAME_BYTES),
            max_per_rt_bytes: parse(ENV_CAPTURE_RT_MAX_PER_RT_BYTES, DEFAULT_MAX_AOV_PER_RT_BYTES),
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }

    /// `true` when staging `next_bytes` fits count + per-RT + frame budgets.
    #[inline]
    pub fn allows(&self, staged_count: usize, staged_bytes: usize, next_bytes: usize) -> bool {
        staged_count < self.max_count
            && next_bytes <= self.max_per_rt_bytes
            && staged_bytes.saturating_add(next_bytes) <= self.max_frame_bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AovKind {
    Rtv,
    Dsv,
    Uav,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AovDimension {
    Texture2D,
    Texture3D,
}

impl AovDimension {
    pub const fn from_resource_dimension(dim: ResourceDimension) -> Option<Self> {
        match dim {
            ResourceDimension::Texture2D => Some(Self::Texture2D),
            ResourceDimension::Texture3D => Some(Self::Texture3D),
            _ => None,
        }
    }
}

/// Tight bpp for lossless-raw DXGI formats (+ plane formats 21/46). `None` = fail closed.
pub const fn raw_format_bpp(dxgi_format: u32) -> Option<usize> {
    match dxgi_format {
        61 => Some(1),      // R8_UNORM
        49 | 54 => Some(2), // R8G8_UNORM, R16_FLOAT
        23 | 24 | 26 | 27 | 28 | 29 | 34 | 39 | 40 | 41 | 44 | 45 | 46 | 87 | 90 | 91 => Some(4),
        9 | 10 | 11 | 16 | 19 | 20 | 21 => Some(8),
        2 => Some(16), // R32G32B32A32_FLOAT
        _ => None,
    }
}

/// `true` for D3D12 depth resource formats (plane 0 only is dumped).
pub const fn is_depth_format(dxgi_format: u32) -> bool {
    matches!(dxgi_format, 20 | 40 | 45 | 19 | 39 | 44)
}

pub const fn align_up_256(v: usize) -> usize {
    v.div_ceil(256) * 256
}

/// Effective footprint-plane bpp: prefer footprint format bpp (21->8, 46->4); packed depth
/// disambiguates 4 vs 8 bpp via the candidate reproducing the 256-aligned `RowPitch`.
pub fn footprint_plane_bpp(
    resource_format: u32,
    footprint_format: u32,
    footprint_width: u32,
    footprint_row_pitch: u32,
) -> Option<usize> {
    if let Some(bpp) = raw_format_bpp(footprint_format) {
        return Some(bpp);
    }
    let candidates: &[usize] = match resource_format {
        19 | 20 => &[8, 4],
        44 | 45 => &[4],
        _ => &[raw_format_bpp(resource_format)?],
    };
    let (w, pitch) = (footprint_width as usize, footprint_row_pitch as usize);
    if w == 0 || pitch == 0 {
        return None;
    }
    for &bpp in candidates {
        if align_up_256(w.checked_mul(bpp)?) == pitch {
            return Some(bpp);
        }
    }
    candidates.first().copied().filter(|&bpp| pitch >= w * bpp)
}

pub fn tight_layout(width: u32, height: u32, depth: u32, bpp: usize) -> Option<(usize, usize, usize)> {
    if width == 0 || height == 0 || depth == 0 || bpp == 0 {
        return None;
    }
    let row = (width as usize).checked_mul(bpp)?;
    let slice = row.checked_mul(height as usize)?;
    let total = slice.checked_mul(depth as usize)?;
    Some((row, slice, total))
}

/// Strips row/slice padding into tightly packed `depth x height x (width*bpp)` bytes.
pub fn pack_tightly_packed(
    raw: &[u8],
    width: u32,
    height: u32,
    depth: u32,
    src_row_pitch: usize,
    src_slice_pitch: usize,
    bpp: usize,
) -> Result<Vec<u8>, RtReadbackError> {
    let (w, h, d) = (width as usize, height as usize, depth as usize);
    if w == 0 || h == 0 || d == 0 || bpp == 0 {
        return Err(RtReadbackError::ZeroDimensions);
    }
    let over = || RtReadbackError::ExceedsByteBudget {
        required: usize::MAX,
        budget: DEFAULT_MAX_AOV_PER_RT_BYTES,
    };
    let tight_row = w.checked_mul(bpp).ok_or_else(over)?;
    if src_row_pitch < tight_row {
        return Err(RtReadbackError::InvalidRowPitch {
            row_pitch: src_row_pitch,
            min_bytes: tight_row,
        });
    }
    if d > 1 {
        let min_slice = (h - 1)
            .checked_mul(src_row_pitch)
            .and_then(|n| n.checked_add(tight_row))
            .ok_or_else(over)?;
        if src_slice_pitch < min_slice {
            return Err(RtReadbackError::InvalidRowPitch {
                row_pitch: src_slice_pitch,
                min_bytes: min_slice,
            });
        }
    }
    let needed = (d - 1)
        .checked_mul(src_slice_pitch)
        .and_then(|n| n.checked_add((h - 1) * src_row_pitch))
        .and_then(|n| n.checked_add(tight_row))
        .ok_or_else(over)?;
    if raw.len() < needed {
        return Err(RtReadbackError::BufferTooSmall {
            actual: raw.len(),
            needed,
        });
    }
    let mut out = Vec::with_capacity(tight_row * h * d);
    for slice in 0..d {
        let slice_base = slice * src_slice_pitch;
        for y in 0..h {
            let start = slice_base + y * src_row_pitch;
            out.extend_from_slice(&raw[start..start + tight_row]);
        }
    }
    Ok(out)
}

fn depth_norm_to_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= 1.0 {
        255
    } else {
        (v * 255.0 + 0.5) as u8
    }
}

/// Normalized grayscale RGBA8 depth preview (preview only; `.raw.bin` is authoritative).
pub fn depth_to_rgba8(
    tight: &[u8],
    width: u32,
    height: u32,
    dxgi_format: u32,
    bpp: usize,
) -> Result<Vec<u8>, RtReadbackError> {
    if width == 0 || height == 0 || bpp == 0 {
        return Err(RtReadbackError::ZeroDimensions);
    }
    let px = (width as usize) * (height as usize);
    let needed = px.checked_mul(bpp).ok_or(RtReadbackError::ZeroDimensions)?;
    if tight.len() < needed {
        return Err(RtReadbackError::BufferTooSmall {
            actual: tight.len(),
            needed,
        });
    }
    let mut out = vec![0u8; px * 4];
    for (i, px_bytes) in tight[..needed].chunks_exact(bpp).enumerate() {
        let depth = match dxgi_format {
            40 | 39 | 20 | 19 => f32::from_le_bytes([px_bytes[0], px_bytes[1], px_bytes[2], px_bytes[3]]),
            45 | 44 => {
                let v = u32::from_le_bytes([px_bytes[0], px_bytes[1], px_bytes[2], px_bytes[3]]) & 0x00FF_FFFF;
                v as f32 / 16_777_215.0
            }
            other => return Err(RtReadbackError::UnsupportedFormat(other)),
        };
        let g = depth_norm_to_u8(depth);
        out[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, 255]);
    }
    Ok(out)
}

/// One bound AOV to dump: MRT slot, DSV, or UAV texture resolved from live bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AovBinding {
    pub binding_slot: String,
    pub kind: AovKind,
    pub cpu_handle: usize,
    pub resource_ptr: usize,
    pub resource_id: Option<u64>,
    pub view_format: u32,
    pub mip_slice: u32,
    pub first_array_slice: u32,
    /// Explicit resource state to transition `COPY_SOURCE -> restore` after the copy
    /// (bindless LUT barrier capture). `None` = derive from `kind` (pass-boundary MRT/UAV).
    pub restore_state: Option<u32>,
}

/// Expands an `OMSetRenderTargets(RTsSingleHandleToDescriptorRange=TRUE)` base handle
/// into `count` contiguous CPU handles spaced by the descriptor `increment`.
/// `increment == 0` (unknown) fails closed to just the base handle.
pub fn expand_single_handle_range(base: usize, count: usize, increment: usize) -> Vec<usize> {
    if base == 0 || count == 0 || increment == 0 {
        return if base != 0 && count > 0 { vec![base] } else { Vec::new() };
    }
    (0..count).map(|i| base + i * increment).collect()
}

// =============================================================================
// Bindless atmosphere LUT capture (`ResourceBarrier` transition hook, SM 6.6)
// =============================================================================

/// `D3D12_RESOURCE_STATE_RENDER_TARGET` bit.
pub const STATE_RENDER_TARGET: u32 = 0x4;
/// `D3D12_RESOURCE_STATE_UNORDERED_ACCESS` bit.
pub const STATE_UNORDERED_ACCESS: u32 = 0x8;
/// `D3D12_RESOURCE_STATE_COPY_SOURCE` bit.
pub const STATE_COPY_SOURCE: u32 = 0x2;
/// `D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | NON_PIXEL_SHADER_RESOURCE` bits.
pub const STATE_SHADER_RESOURCE_BITS: u32 = 0xC0;
/// `D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES`.
pub const BARRIER_ALL_SUBRESOURCES: u32 = 0xFFFF_FFFF;
/// Max bindless LUT readbacks staged per captured frame.
pub const MAX_LUT_READBACKS_PER_FRAME: usize = 16;

/// Slot label for a Stage V1 atmosphere LUT resource, or `None` when it is not one.
/// Pure dimension/format gate over the registry record (SM 6.6 bindless LUTs never
/// appear in legacy root-descriptor-table UAV scans, so the barrier hook matches on
/// tracked-resource metadata instead).
pub fn lut_slot_label(
    dimension: ResourceDimension,
    width: u32,
    height: u32,
    depth_or_array: u32,
    sample_count: u32,
) -> Option<String> {
    if sample_count != 1 {
        return None;
    }
    match dimension {
        ResourceDimension::Texture3D if width == 32 && height == 32 && depth_or_array == 32 => {
            Some("lut3d_32x32x32".to_owned())
        }
        ResourceDimension::Texture2D => match (width, height) {
            (192, 104) => Some("lut2d_192x104".to_owned()),
            (200, 100) => Some("lut2d_200x100".to_owned()),
            (256, 64) => Some("lut2d_256x64".to_owned()),
            (32, 32) => Some("lut2d_32x32".to_owned()),
            (1024, 32) => Some("lut2d_1024x32".to_owned()),
            _ => None,
        },
        _ => None,
    }
}

/// `true` when a `D3D12_RESOURCE_BARRIER_TYPE_TRANSITION` barrier is a completed
/// compute/graphics write (`UAV`/`RT`) transitioning into a shader-read state on
/// subresource 0 (or all subresources) — the moment a bindless LUT becomes readable.
pub fn is_lut_capture_transition(
    is_transition_barrier: bool,
    state_before: u32,
    state_after: u32,
    subresource: u32,
) -> bool {
    if !is_transition_barrier || !(subresource == 0 || subresource == BARRIER_ALL_SUBRESOURCES) {
        return false;
    }
    let writes = state_before & (STATE_UNORDERED_ACCESS | STATE_RENDER_TARGET) != 0;
    let reads = state_after & STATE_SHADER_RESOURCE_BITS != 0;
    writes && reads
}

/// Claims one LUT readback slot for `resource_ptr` in a frame: `Some(slot_suffix)`
/// on first claim (deduped by pointer), `None` when already captured or at cap.
/// `seen` holds `(resource_ptr, slot)` pairs already claimed this frame.
pub fn claim_lut_readback(seen: &[(usize, String)], resource_ptr: usize, label: &str) -> Option<String> {
    if resource_ptr == 0 || seen.len() >= MAX_LUT_READBACKS_PER_FRAME {
        return None;
    }
    if seen.iter().any(|(p, _)| *p == resource_ptr) {
        return None;
    }
    let same_label = seen.iter().filter(|(_, s)| s == label).count();
    Some(if same_label == 0 {
        label.to_owned()
    } else {
        format!("{label}_{same_label}")
    })
}

/// Handle-level snapshot taken at a pass boundary (before bindings are overwritten).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AovPassContext {
    pub pass_index: usize,
    pub pass_name: String,
    pub pass_path: String,
    pub rtv_handles: Vec<usize>,
    pub dsv_handle: Option<usize>,
    pub uav_resource_ptrs: Vec<usize>,
    pub descriptor_table_gpus: Vec<u64>,
}

impl AovPassContext {
    pub const fn has_any(&self) -> bool {
        !self.rtv_handles.is_empty() || self.dsv_handle.is_some() || !self.uav_resource_ptrs.is_empty()
    }
}

/// `(raw_rel, png_rel, meta_rel)` for `<stem>_<slot>` under `passes/`.
pub fn aov_filenames(stem: &str, slot: &str) -> (String, String, String) {
    let base = format!("passes/{stem}_{slot}");
    (
        format!("{base}.raw.bin"),
        format!("{base}.png"),
        format!("{base}.meta.json"),
    )
}

/// Resolves handle/UAV snapshots into ordered `rtv0..`, `dsv`, `uav0..` bindings (deduped).
pub fn resolve_aov_bindings(store: &CaptureStore, ctx: &AovPassContext) -> Vec<AovBinding> {
    let reg = &store.resources;
    let (mut out, mut seen_rtv, mut seen_uav) = (Vec::new(), Vec::new(), Vec::new());
    fn mk(slot: String, kind: AovKind, cpu: usize, v: &DescriptorViewRecord) -> AovBinding {
        AovBinding {
            binding_slot: slot,
            kind,
            cpu_handle: cpu,
            resource_ptr: v.resource_ptr,
            resource_id: v.resource_id,
            view_format: v.dxgi_format,
            mip_slice: v.mip_slice,
            first_array_slice: v.first_array_slice,
            restore_state: None,
        }
    }
    let push = |b: AovBinding, seen: &mut Vec<usize>, out: &mut Vec<AovBinding>| {
        if b.resource_ptr >= 0x1_0000 && !seen.contains(&b.resource_ptr) {
            seen.push(b.resource_ptr);
            out.push(b);
        }
    };
    for (i, &h) in ctx.rtv_handles.iter().enumerate() {
        if let Some(v) = reg.lookup_rtv(h) {
            let b = mk(format!("rtv{i}"), AovKind::Rtv, h, v);
            push(b, &mut seen_rtv, &mut out);
        }
    }
    if let Some(h) = ctx.dsv_handle.filter(|&h| h != 0) {
        if let Some(v) = reg.lookup_dsv(h) {
            let b = mk("dsv".to_owned(), AovKind::Dsv, h, v);
            push(b, &mut seen_rtv, &mut out);
        }
    }
    // UAV candidates: root-UAV pointers first, then descriptor-table window scan.
    let mut uav_ptrs = ctx.uav_resource_ptrs.clone();
    for &gpu in &ctx.descriptor_table_gpus {
        let Some((cpu_base, inc)) = reg.resolve_gpu_descriptor(gpu) else {
            continue;
        };
        if inc == 0 {
            continue;
        }
        let end = cpu_base.saturating_add((inc as usize) * UAV_TABLE_SCAN_DESCRIPTORS);
        let mut w: Vec<(usize, usize)> = reg
            .cbv_srv_uav_views
            .values()
            .filter(|v| {
                v.kind == DescriptorViewKind::Uav
                    && (cpu_base..end).contains(&v.cpu_handle)
                    && v.resource_ptr >= 0x1_0000
            })
            .map(|v| (v.cpu_handle, v.resource_ptr))
            .collect();
        w.sort_unstable();
        for (_, p) in w {
            if !uav_ptrs.contains(&p) {
                uav_ptrs.push(p);
            }
        }
    }
    for ptr in uav_ptrs {
        if seen_uav.contains(&ptr) {
            continue;
        }
        if let Some(rec) = reg.lookup_by_ptr(ptr) {
            if AovDimension::from_resource_dimension(rec.dimension).is_none() {
                continue;
            }
        }
        let (cpu, fmt, id) = match reg.lookup_uav_by_resource_ptr(ptr) {
            Some(v) => (v.cpu_handle, v.dxgi_format, v.resource_id),
            None => (0, 0, reg.lookup_id_by_ptr(ptr)),
        };
        seen_uav.push(ptr);
        out.push(AovBinding {
            binding_slot: format!("uav{}", seen_uav.len() - 1),
            kind: AovKind::Uav,
            cpu_handle: cpu,
            resource_ptr: ptr,
            resource_id: id,
            view_format: fmt,
            mip_slice: 0,
            first_array_slice: 0,
            restore_state: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12_capture::dump::{RtReadbackMetadata, serialize_rt_meta_json};
    use crate::d3d12_capture::dxgi_format_name;
    use crate::d3d12_capture::resources::{
        DescriptorViewKind, DescriptorViewRecord, PassFilter, ResourceDescRecord, ResourceDimension, ResourceOrigin,
    };

    #[test]
    fn raw_format_table_covers_hdr_ldr_depth_and_plane_formats() {
        for (fmt, bpp, name) in [
            (2, 16, "R32G32B32A32_FLOAT"),
            (10, 8, "R16G16B16A16_FLOAT"),
            (11, 8, "R16G16B16A16_UNORM"),
            (16, 8, "R32G32_FLOAT"),
            (24, 4, "R10G10B10A2_UNORM"),
            (26, 4, "R11G11B10_FLOAT"),
            (28, 4, "R8G8B8A8_UNORM"),
            (29, 4, "R8G8B8A8_UNORM_SRGB"),
            (27, 4, "R8G8B8A8_TYPELESS"),
            (34, 4, "R16G16_FLOAT"),
            (41, 4, "R32_FLOAT"),
            (54, 2, "R16_FLOAT"),
            (61, 1, "R8_UNORM"),
            (87, 4, "B8G8R8A8_UNORM"),
            (90, 4, "B8G8R8A8_TYPELESS"),
            (91, 4, "B8G8R8A8_UNORM_SRGB"),
            (40, 4, "D32_FLOAT"),
            (39, 4, "R32_TYPELESS"),
            (20, 8, "D32_FLOAT_S8X24_UINT"),
            (19, 8, "R32G8X24_TYPELESS"),
            (45, 4, "D24_UNORM_S8_UINT"),
            (44, 4, "R24G8_TYPELESS"),
            (21, 8, "R32_FLOAT_X8X24_TYPELESS"),
            (46, 4, "R24_UNORM_X8_TYPELESS"),
        ] {
            assert_eq!(raw_format_bpp(fmt), Some(bpp), "fmt {fmt}");
            assert_eq!(dxgi_format_name(fmt), name, "fmt {fmt}");
        }
        assert!(is_depth_format(40) && is_depth_format(20) && is_depth_format(44));
        assert!(!is_depth_format(10));
        assert_eq!(raw_format_bpp(98), None); // BC7 unsupported fail-closed
    }

    #[test]
    fn footprint_plane_bpp_prefers_plane_format_then_pitch_disambiguation() {
        assert_eq!(footprint_plane_bpp(20, 21, 1024, 8192), Some(8));
        assert_eq!(footprint_plane_bpp(45, 46, 1024, 4096), Some(4));
        assert_eq!(footprint_plane_bpp(10, 10, 64, 512), Some(8));
        // Packed depth, unknown footprint format: candidate reproducing pitch wins.
        assert_eq!(footprint_plane_bpp(20, 0, 1024, 8192), Some(8));
        assert_eq!(footprint_plane_bpp(20, 0, 1024, 4096), Some(4));
    }

    #[test]
    fn pack_strips_256b_row_padding_2d() {
        let mut src = vec![0xEEu8; 256 * 2];
        src[0..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        src[256..264].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        let packed = pack_tightly_packed(&src, 2, 2, 1, 256, 512, 4).unwrap();
        assert_eq!(packed, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(tight_layout(2, 2, 1, 4), Some((8, 16, 16)));
        assert!(matches!(
            pack_tightly_packed(&src, 2, 2, 1, 4, 8, 4),
            Err(RtReadbackError::InvalidRowPitch { .. })
        ));
        assert!(matches!(
            pack_tightly_packed(&src[..8], 2, 2, 1, 256, 512, 4),
            Err(RtReadbackError::BufferTooSmall { .. })
        ));
    }

    #[test]
    fn pack_strips_texture3d_32cube_lut() {
        // 32x32x32 R16_FLOAT: tight row 64, staged row pitch 256, slice pitch 256*32.
        let mut src = vec![0xEEu8; 256 * 32 * 32];
        for i in 0..32 * 32 * 32usize {
            let (x, y, z) = (i % 32, (i / 32) % 32, i / 1024);
            let off = z * (256 * 32) + y * 256 + x * 2;
            src[off] = ((x + y + z) % 251) as u8;
            src[off + 1] = 0;
        }
        let packed = pack_tightly_packed(&src, 32, 32, 32, 256, 256 * 32, 2).unwrap();
        assert_eq!(packed.len(), 32 * 32 * 32 * 2);
        assert_eq!(tight_layout(32, 32, 32, 2), Some((64, 2048, 65536)));
        for (i, px) in packed.chunks_exact(2).enumerate() {
            let (x, y, z) = (i % 32, (i / 32) % 32, i / 1024);
            assert_eq!(px[0], ((x + y + z) % 251) as u8, "x{x} y{y} z{z}");
        }
    }

    fn view(kind: DescriptorViewKind, handle: usize, ptr: usize, fmt: u32) -> DescriptorViewRecord {
        DescriptorViewRecord {
            kind,
            cpu_handle: handle,
            resource_ptr: ptr,
            resource_gen: 0,
            resource_id: None,
            dxgi_format: fmt,
            view_dimension: 0,
            mip_slice: 0,
            first_array_slice: 0,
            buffer_gpu_va: None,
            buffer_size: None,
        }
    }

    fn tex_rec(id_ptr: usize, dim: ResourceDimension, depth: u16, fmt: u32) -> ResourceDescRecord {
        ResourceDescRecord {
            resource_id: 0,
            ptr: id_ptr,
            origin: ResourceOrigin::Committed,
            dimension: dim,
            width: 32,
            height: 32,
            depth_or_array_size: depth,
            mip_levels: 1,
            dxgi_format: fmt,
            sample_count: 1,
            sample_quality: 0,
            flags: 0,
            heap_type: Some(1),
            heap_flags: 0,
            gpu_va_start: None,
            gpu_va_size: None,
        }
    }

    #[test]
    fn resolve_assigns_multi_slot_names_and_dedups() {
        let mut store = CaptureStore::new();
        let reg = &mut store.resources;
        for (ptr, fmt) in [(0x1000_0000usize, 10u32), (0x1000_1000, 10), (0x1000_2000, 28)] {
            reg.register_resource(tex_rec(ptr, ResourceDimension::Texture2D, 1, fmt));
        }
        reg.register_resource(tex_rec(0x1000_3000, ResourceDimension::Texture2D, 1, 40));
        reg.register_resource(tex_rec(0x1000_4000, ResourceDimension::Texture2D, 1, 10));
        reg.register_resource(tex_rec(0x1000_5000, ResourceDimension::Texture3D, 32, 10));
        reg.register_descriptor_heap(0xA000, 0x5000_0000, 32, 64, false);
        reg.register_view(view(DescriptorViewKind::Rtv, 0xD001, 0x1000_0000, 10));
        reg.register_view(view(DescriptorViewKind::Rtv, 0xD002, 0x1000_1000, 10));
        reg.register_view(view(DescriptorViewKind::Rtv, 0xD003, 0x1000_2000, 28));
        reg.register_view(view(DescriptorViewKind::Dsv, 0xD010, 0x1000_3000, 40));
        reg.register_view(view(DescriptorViewKind::Uav, 0xA000, 0x1000_4000, 10));
        reg.register_view(view(DescriptorViewKind::Uav, 0xA020, 0x1000_5000, 10));

        let ctx = AovPassContext {
            pass_index: 3,
            pass_name: "BasePass".into(),
            pass_path: "Scene/BasePass".into(),
            rtv_handles: vec![0xD001, 0xD002, 0xD003],
            dsv_handle: Some(0xD010),
            uav_resource_ptrs: vec![0x1000_5000, 0x1000_5000],
            descriptor_table_gpus: vec![0x5000_0000],
        };
        let bindings = resolve_aov_bindings(&store, &ctx);
        let slots: Vec<&str> = bindings.iter().map(|b| b.binding_slot.as_str()).collect();
        assert_eq!(slots, vec!["rtv0", "rtv1", "rtv2", "dsv", "uav0", "uav1"]);
        // Root-UAV pointer (Texture3D) resolves first; table window adds the 2D UAV.
        assert_eq!(bindings[4].resource_ptr, 0x1000_5000);
        assert_eq!(bindings[5].resource_ptr, 0x1000_4000);
        assert_eq!(aov_filenames("3_BasePass", "rtv1").0, "passes/3_BasePass_rtv1.raw.bin");
        assert_eq!(aov_filenames("3_BasePass", "dsv").2, "passes/3_BasePass_dsv.meta.json");
        assert_eq!(aov_filenames("3_BasePass", "uav0").1, "passes/3_BasePass_uav0.png");
    }

    #[test]
    fn meta_json_roundtrip_has_shared_schema_and_legacy_fields() {
        let meta = RtReadbackMetadata {
            pass_index: 3,
            pass_name: "CombineLUTs".into(),
            pass_path: "Sky/CombineLUTs".into(),
            png_rel_path: String::new(),
            meta_rel_path: "passes/3_CombineLUTs_uav0.meta.json".into(),
            width: 32,
            height: 32,
            dxgi_format: 10,
            sample_count: 1,
            row_pitch: 256,
            raw_byte_size: 262_144,
            rgba8_sha256: String::new(),
            resource_id: Some(7),
            status: "ok".into(),
            binding_slot: "uav0".into(),
            resource_ptr: 0x1000_5000,
            dimension: "Texture3D".into(),
            depth: 32,
            slice_pitch: 8192,
            bytes_per_pixel: 8,
            raw_rel_path: "passes/3_CombineLUTs_uav0.raw.bin".into(),
            raw_sha256: "abc".into(),
        };
        let json = serialize_rt_meta_json(&meta);
        for needle in [
            "\"pass_index\": 3",
            "\"pass_name\": \"CombineLUTs\"",
            "\"binding_slot\": \"uav0\"",
            "\"resource_ptr\": \"0x10005000\"",
            "\"dxgi_format\": 10",
            "\"dxgi_format_name\": \"DXGI_FORMAT_R16G16B16A16_FLOAT\"",
            "\"dimension\": \"Texture3D\"",
            "\"width\": 32",
            "\"depth\": 32",
            "\"row_pitch\": 256",
            "\"slice_pitch\": 8192",
            "\"bytes_per_pixel\": 8",
            "\"raw_file\": \"3_CombineLUTs_uav0.raw.bin\"",
            "\"png_file\": null",
            "\"png_path\": \"\"",
            "\"raw_sha256\": \"abc\"",
        ] {
            assert!(json.contains(needle), "meta missing {needle} in {json}");
        }
    }

    #[test]
    fn pass_filter_matches_multi_pass_comma_list() {
        let f = PassFilter::new(Some("BasePass,SkyViewLUT,CombineLUTs,PostProcessTonemap".into()));
        for name in ["BasePass", "SkyViewLUT", "CombineLUTs", "PostProcessTonemap"] {
            assert!(f.matches(name, &format!("Scene/{name}")), "{name}");
        }
        assert!(!f.matches("ShadowDepths", "Scene/ShadowDepths"));
    }

    #[test]
    fn caps_default_and_env_override() {
        let d = ReadbackCaps::from_env_fn(|_| None);
        assert_eq!(d, ReadbackCaps::default());
        assert_eq!(
            (d.max_count, d.max_frame_bytes, d.max_per_rt_bytes),
            (64, 512 * 1024 * 1024, 64 * 1024 * 1024)
        );
        let custom = ReadbackCaps::from_env_fn(|k| match k {
            ENV_CAPTURE_RT_MAX_COUNT => Some("4".into()),
            ENV_CAPTURE_RT_MAX_BYTES => Some("1024".into()),
            ENV_CAPTURE_RT_MAX_PER_RT_BYTES => Some("bogus".into()),
            _ => None,
        });
        assert_eq!((custom.max_count, custom.max_frame_bytes), (4, 1024));
        assert_eq!(custom.max_per_rt_bytes, DEFAULT_MAX_AOV_PER_RT_BYTES);
        assert!(d.allows(0, 0, 1024));
        assert!(!d.allows(64, 0, 1024));
        assert!(!d.allows(0, 0, DEFAULT_MAX_AOV_PER_RT_BYTES + 1));
        assert!(!d.allows(0, d.max_frame_bytes, 1));
    }

    #[test]
    fn depth_preview_normalizes_d32_and_d24() {
        let tight: Vec<u8> = [0.0f32, 0.5, 1.0, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let rgba = depth_to_rgba8(&tight, 2, 2, 40, 4).unwrap();
        assert_eq!(
            rgba,
            vec![0, 0, 0, 255, 128, 128, 128, 255, 255, 255, 255, 255, 255, 255, 255, 255]
        );
        let t24: Vec<u8> = [0u32, 0x80_0000, 0xFF_FFFF]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let rgba24 = depth_to_rgba8(&t24, 3, 1, 45, 4).unwrap();
        assert_eq!((rgba24[4], rgba24[8]), (128, 255));
    }

    #[test]
    fn single_handle_range_expands_all_mrt_slots() {
        // GBuffer MRT: 6 handles, single-handle=TRUE, RTV increment 32.
        let got = expand_single_handle_range(0x5000, 6, 32);
        assert_eq!(got, vec![0x5000, 0x5020, 0x5040, 0x5060, 0x5080, 0x50A0]);
        // Unknown increment fails closed to the base handle only.
        assert_eq!(expand_single_handle_range(0x5000, 6, 0), vec![0x5000]);
        assert!(expand_single_handle_range(0, 6, 32).is_empty());
        assert!(expand_single_handle_range(0x5000, 0, 32).is_empty());
    }

    #[test]
    fn copied_rtv_descriptors_mirror_onto_destination_handles() {
        // UE RDG copies scattered RTVs into a contiguous OM range via
        // CopyDescriptorsSimple: destination handles 2/3 had no Create*View
        // record, so `lookup_rtv` failed and GBufferB/C were dropped. The
        // mirror clones the source record (incl. resource_gen) onto the dest.
        let mut store = CaptureStore::new();
        {
            let reg = &mut store.resources;
            reg.register_descriptor_heap(0xA000, 0x6000_0000, 32, 64, false);
            reg.register_descriptor_heap(0xB000, 0x7000_0000, 32, 64, false);
            let mut src_views = Vec::new();
            for (h, p, fmt) in [
                (0xA000usize, 0x1000_0000usize, 26u32),
                (0xA020, 0x1000_1000, 24),
                (0xA040, 0x1000_2000, 87),
                (0xA060, 0x1000_3000, 91),
            ] {
                let mut v = view(DescriptorViewKind::Rtv, h, p, fmt);
                v.resource_gen = 7;
                reg.register_view(v);
                src_views.push(h);
            }
            assert_eq!(reg.descriptor_increment_for_cpu(0xA040), Some(32));
            assert_eq!(reg.descriptor_increment_for_cpu(0xA041), None);
            // Copy the scattered 4 RTVs into the contiguous OM heap range at 0xB000.
            assert_eq!(reg.mirror_descriptor_range(0xA000, 0xB000, 4, 32), 4);
            for (i, &src) in src_views.iter().enumerate() {
                let dst = reg.lookup_rtv(0xB000 + i * 32).expect("mirrored rtv");
                let src_rec = reg.lookup_rtv(src).unwrap();
                assert_eq!(dst.resource_ptr, src_rec.resource_ptr);
                assert_eq!(dst.dxgi_format, src_rec.dxgi_format);
                assert_eq!(dst.resource_gen, 7, "generation preserved across copy");
            }
        }
        // End-to-end: an OM snapshot over the copied range resolves all 4 slots,
        // including slots 2/3 (B8G8R8A8 + _SRGB) that were missing live.
        let ctx = AovPassContext {
            pass_index: 414,
            pass_name: "BasePass".into(),
            pass_path: "Scene/BasePass".into(),
            rtv_handles: (0..4).map(|i| 0xB000 + i * 32).collect(),
            dsv_handle: None,
            uav_resource_ptrs: vec![],
            descriptor_table_gpus: vec![],
        };
        let bindings = resolve_aov_bindings(&store, &ctx);
        let slots: Vec<&str> = bindings.iter().map(|b| b.binding_slot.as_str()).collect();
        assert_eq!(slots, vec!["rtv0", "rtv1", "rtv2", "rtv3"]);
        assert_eq!(bindings[2].view_format, 87);
        assert_eq!(bindings[3].view_format, 91);
        // Missing source invents nothing.
        assert!(!store.resources.mirror_view_at(0xDEAD, 0xB200));
    }

    #[test]
    fn lut_label_matches_stage_v1_dimensions_only() {
        use ResourceDimension::{Texture2D, Texture3D};
        assert_eq!(
            lut_slot_label(Texture3D, 32, 32, 32, 1).as_deref(),
            Some("lut3d_32x32x32")
        );
        assert_eq!(
            lut_slot_label(Texture2D, 192, 104, 1, 1).as_deref(),
            Some("lut2d_192x104")
        );
        assert_eq!(
            lut_slot_label(Texture2D, 200, 100, 1, 1).as_deref(),
            Some("lut2d_200x100")
        );
        assert_eq!(
            lut_slot_label(Texture2D, 256, 64, 1, 1).as_deref(),
            Some("lut2d_256x64")
        );
        assert_eq!(lut_slot_label(Texture2D, 32, 32, 1, 1).as_deref(), Some("lut2d_32x32"));
        assert_eq!(
            lut_slot_label(Texture2D, 1024, 32, 1, 1).as_deref(),
            Some("lut2d_1024x32")
        );
        // Rejects unrelated textures, wrong kind, and MSAA.
        assert_eq!(lut_slot_label(Texture2D, 1920, 1080, 1, 1), None);
        assert_eq!(lut_slot_label(Texture3D, 192, 104, 1, 1), None);
        assert_eq!(
            lut_slot_label(ResourceDimension::Texture2D, 32, 32, 32, 1).as_deref(),
            Some("lut2d_32x32")
        );
        assert_eq!(lut_slot_label(Texture2D, 192, 104, 1, 4), None);
        assert_eq!(lut_slot_label(Texture3D, 32, 32, 16, 1), None);
    }

    #[test]
    fn lut_transition_matcher_requires_write_to_shader_read() {
        // UAV (0x8) -> PIXEL_SHADER_RESOURCE (0x80): capture.
        assert!(is_lut_capture_transition(true, 0x8, 0x80, BARRIER_ALL_SUBRESOURCES));
        // RT (0x4) -> NON_PIXEL|PIXEL (0xC0) on subresource 0: capture.
        assert!(is_lut_capture_transition(true, 0x4, 0xC0, 0));
        // Non-transition (UAV barrier) type: never.
        assert!(!is_lut_capture_transition(false, 0x8, 0x80, 0));
        // Write -> COPY_SOURCE (0x2) or COMMON (0x1): not a shader-read completion.
        assert!(!is_lut_capture_transition(true, 0x8, 0x2, 0));
        assert!(!is_lut_capture_transition(true, 0x8, 0x1, 0));
        // Shader-read -> shader-read (no completed write): never.
        assert!(!is_lut_capture_transition(true, 0x80, 0x40, 0));
        // Deep subresource (mip 3): never (LUT copies take subresource 0).
        assert!(!is_lut_capture_transition(true, 0x8, 0x80, 3));
    }

    #[test]
    fn lut_claim_dedups_by_pointer_and_caps_at_16() {
        let mut seen: Vec<(usize, String)> = Vec::new();
        let a = claim_lut_readback(&seen, 0x1000, "lut3d_32x32x32").unwrap();
        assert_eq!(a, "lut3d_32x32x32");
        seen.push((0x1000, a));
        // Same resource again (second transition in a frame): deduped.
        assert_eq!(claim_lut_readback(&seen, 0x1000, "lut3d_32x32x32"), None);
        // Different resource, same label: suffixed slot.
        let b = claim_lut_readback(&seen, 0x2000, "lut3d_32x32x32").unwrap();
        assert_eq!(b, "lut3d_32x32x32_1");
        seen.push((0x2000, b));
        for i in 0..14 {
            let s = claim_lut_readback(&seen, 0x3000 + i * 0x1000, "lut2d_192x104").unwrap();
            seen.push((0x3000 + i * 0x1000, s));
        }
        assert_eq!(seen.len(), MAX_LUT_READBACKS_PER_FRAME);
        assert_eq!(claim_lut_readback(&seen, 0x9999_0000, "lut2d_32x32"), None);
        assert_eq!(claim_lut_readback(&seen, 0, "lut2d_32x32"), None);
    }
}
