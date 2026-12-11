//! Persistent CPU & GPU static mesh, skeletal mesh, far-LOD, and landscape tile caches.

#[path = "oodle_iostore.rs"]
pub(super) mod oodle_iostore;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use ark_render_lint::audit::MeshGeometrySource;
use ark_simd::aligned::AlignedBuf;
use ark_simd::frustum::AabbSoa;
#[cfg(test)]
use ark_ue_bridge::live_mesh::iostore_bulk::IoStoreBulkReader;
#[cfg(test)]
use ark_ue_bridge::live_mesh::landscape::{
    default_beach_clutter_rules, generate_landscape_clutter, read_landscape_grass_varieties,
    read_landscape_weightmap_tile, synthesize_elevation_slope_weightmap, ClutterKind,
    ClutterScatterRule, ClutterWeightMask, LandscapeClutterBatch, LandscapeLayerKind,
    LandscapeWeightmapTile,
};
use ark_ue_bridge::live_mesh::nanite::{
    decode_static_mesh_nanite_budgeted_diag, read_static_mesh_nanite_header, DecodedNaniteMesh,
    NaniteFallbackReason, NaniteResourcesMeta,
};
#[cfg(test)]
use ark_ue_bridge::live_mesh::LandscapeMeshData;
use ark_ue_bridge::live_mesh::{
    compute_mikkt_tangents, decimate_mesh_far_lod, diagnose_chaos_heightfield, diagnose_texture2d,
    read_chaos_heightfield_mesh_step, read_landscape_tile_mesh, read_object_name,
    read_static_mesh_materials, skeletal_mesh_skinned_data, static_mesh_lod_pair, MeshSection,
    MeshTriangles,
};
use ark_ue_bridge::{InstancedStaticMeshBatchPod, LandscapeTilePod, MemoryReader, RawProcessMemory};
use ark_vk_renderer::live::{LiveSkinnedVertex, LiveVertex};

use super::cache_tex::{is_foliage_keyword, is_volume_or_sky_name};
use super::{
    compose_ism, world_aabb, Affine, LiveState, FAR_LOD_KEY_BIT, LANDSCAPE_KEY_BIT,
    MID_LOD_KEY_BIT, NEAR_LOD_DIST_SQ, SKELETAL_KEY_BIT,
};

/// Strict per-mesh triangle budget for crisp near-camera Nanite cuts (<= 16_384 tris so all
/// 328+ Nanite meshes fit comfortably under 384–512 MiB VRAM and <12 ms GPU on an 8 GB GPU).
const NANITE_NEAR_TRI_BUDGET: usize = 16_384;

/// Tightened per-mesh near triangle budget once `< 25%` of total Nanite VRAM headroom remains.
const NANITE_NEAR_TIGHT_TRI_BUDGET: usize = 6_144;

/// Strict per-mesh triangle budget for distant (`> 95 m`) Nanite far-LOD cuts.
const NANITE_FAR_TRI_BUDGET: usize = 3_072;

/// Nanite far-LOD target error used when decoding a secondary distant (`> 95 m`) Nanite cut.
const NANITE_FAR_LOD_TARGET_ERROR: f32 = 3.0;

/// Default total GPU VRAM cap for decoded Nanite meshes (`512 MiB`, overridable via
/// `ASA_NANITE_VRAM_MB`) so 310 live meshes coexist cleanly alongside UE5 on an 8 GB RTX 3070.
const DEFAULT_NANITE_VRAM_BUDGET_MB: u64 = 512;

/// Minimum remaining Nanite VRAM headroom (`256 KiB`) required before attempting another Nanite
/// decode (below this floor, meshes fail closed to classic `LODResources`).
const NANITE_MIN_HEADROOM_BYTES: u64 = 256 * 1024;

/// Conservative estimated GPU bytes per Nanite triangle (`48 B LiveVertex * ~1.75 + 12 B indices`).
const NANITE_EST_BYTES_PER_TRI: u64 = 96;

/// Ascending LOD error ladder walked when an initial Nanite decode exceeds the per-mesh triangle
/// or remaining VRAM budget.
const NANITE_NEAR_ERROR_LADDER: &[f32] = &[0.5, 1.5, 4.0, 10.0, 24.0, 64.0];

/// Ascending LOD error ladder for distant (`> 95 m`) Nanite far-LOD cuts.
const NANITE_FAR_ERROR_LADDER: &[f32] = &[3.0, 8.0, 20.0, 48.0];

/// Minimum triangle count for accepting a coarser Nanite or UE far LOD so distant silhouettes
/// never collapse into PS2 blobs.
const MIN_CLEAN_FAR_LOD_TRIS: usize = 64;

/// Minimum triangle count on non-hero/non-foliage/non-rock classic meshes before spatial
/// vertex-clustering decimation is even considered.
const DESTRUCTIVE_DECIMATE_MIN_TRIS: usize = 20_000;

/// Minimum near triangle count (`> 1,500`) for deterministic distance-LOD tiers to engage.
/// Small props keep their single near LOD (or the legacy `> 95 m` far LOD) because their
/// absolute GPU cost is negligible and extra uploads would only churn VRAM.
pub(super) const HIGH_TRI_LOD_MIN_TRIS: usize = 1_500;
/// Distance (`55 m`) where high-tri meshes switch near -> mid (`~20%` tris) sections.
/// Stage 3C.3: raised from `25 m` — at `25 m` the mid cut turned close left-cliff
/// sandstone (`UltimateRock_06` at ~25–45 m) into blocky cubes in the proof frame.
pub(super) const MID_LOD_DIST_CM: f32 = 5_500.0;
pub(super) const MID_LOD_DIST_SQ: f32 = MID_LOD_DIST_CM * MID_LOD_DIST_CM;
/// Distance (`120 m`) where high-tri meshes with both tiers switch mid -> far (`~4%` tris).
/// Stage 3C.3: raised from `65 m` in step with the mid threshold above.
pub(super) const FAR_LOD_DIST_CM: f32 = 12_000.0;
pub(super) const FAR_LOD_DIST_SQ: f32 = FAR_LOD_DIST_CM * FAR_LOD_DIST_CM;

/// Deterministic distance-LOD tier for one instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LodTier {
    Near,
    Mid,
    Far,
}

/// Selects the LOD tier for an instance at `dist_sq` (cm^2, camera-relative).
/// High-tri (`> 1,500`) meshes: near `< 55 m`, mid `55..120 m` (when a mid tier exists),
/// far `> 120 m` (only when BOTH tiers exist, so a legacy far-only cut keeps its proven
/// `> 95 m` threshold and never pops in coarse at 120 m). Low-tri meshes keep legacy
/// behaviour: far only at `> 95 m`.
#[inline]
pub(super) fn lod_tier_for_dist_sq(
    dist_sq: f32,
    near_tris: usize,
    has_mid: bool,
    has_far: bool,
) -> LodTier {
    if !dist_sq.is_finite() {
        return LodTier::Near;
    }
    if near_tris > HIGH_TRI_LOD_MIN_TRIS {
        if has_far && has_mid && dist_sq >= FAR_LOD_DIST_SQ {
            return LodTier::Far;
        }
        if has_mid && dist_sq >= MID_LOD_DIST_SQ {
            return LodTier::Mid;
        }
        if has_far && dist_sq >= NEAR_LOD_DIST_SQ {
            return LodTier::Far;
        }
        return LodTier::Near;
    }
    if has_far && dist_sq >= NEAR_LOD_DIST_SQ {
        LodTier::Far
    } else {
        LodTier::Near
    }
}

/// Total triangle count across mesh sections.
#[inline]
pub(super) fn section_tri_count(sections: &[MeshSection]) -> usize {
    sections.iter().map(|s| s.num_triangles as usize).sum()
}

/// Exact GPU vertex + index buffer byte footprint for one uploaded static/Nanite mesh.
#[inline]
pub(crate) fn mesh_gpu_vram_bytes(vert_count: usize, index_count: usize) -> u64 {
    (vert_count as u64)
        .saturating_mul(std::mem::size_of::<LiveVertex>() as u64)
        .saturating_add((index_count as u64).saturating_mul(std::mem::size_of::<u32>() as u64))
}

/// Parses `ASA_NANITE_VRAM_MB` into a byte budget (default `512 MiB`, clamped `0..=4096 MiB`).
fn parse_nanite_vram_budget_bytes() -> u64 {
    let mb = std::env::var("ASA_NANITE_VRAM_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|v| v.min(4096))
        .unwrap_or(DEFAULT_NANITE_VRAM_BUDGET_MB);
    mb.saturating_mul(1024 * 1024)
}

/// Lock-free atomic GPU VRAM budget tracker for decoded Nanite meshes.
pub(crate) struct NaniteVramBudget {
    budget_bytes: u64,
    used_bytes: AtomicU64,
}

impl NaniteVramBudget {
    pub(crate) const fn new(budget_bytes: u64) -> Self {
        Self {
            budget_bytes,
            used_bytes: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    #[inline]
    pub(crate) fn used_bytes(&self) -> u64 {
        self.used_bytes.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn remaining_bytes(&self) -> u64 {
        self.budget_bytes.saturating_sub(self.used_bytes())
    }

    #[inline]
    pub(crate) fn reset(&self) {
        self.used_bytes.store(0, Ordering::Relaxed);
    }

    /// Atomically reserves `bytes` if within `budget_bytes`, returning `false` without mutating
    /// `used_bytes` if the allocation would exceed the cap.
    pub(crate) fn try_reserve(&self, bytes: u64) -> bool {
        if bytes == 0 {
            return true;
        }
        let mut cur = self.used_bytes.load(Ordering::Relaxed);
        loop {
            let Some(next) = cur.checked_add(bytes) else {
                return false;
            };
            if next > self.budget_bytes {
                return false;
            }
            match self.used_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Releases previously reserved bytes (e.g. if GPU `upload_mesh` returned `false` on OOM).
    pub(crate) fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut cur = self.used_bytes.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(bytes);
            match self.used_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Computes the per-mesh near triangle budget given remaining total Nanite VRAM headroom,
    /// returning `None` once the budget is exhausted.
    #[inline]
    pub(crate) fn near_tri_budget(&self) -> Option<usize> {
        let rem = self.remaining_bytes();
        if self.budget_bytes == 0 || rem < NANITE_MIN_HEADROOM_BYTES.min(self.budget_bytes) {
            return None;
        }
        let max_by_vram = (rem / NANITE_EST_BYTES_PER_TRI) as usize;
        if max_by_vram == 0 {
            return None;
        }
        let target = if rem.saturating_mul(4) < self.budget_bytes {
            NANITE_NEAR_TIGHT_TRI_BUDGET
        } else {
            NANITE_NEAR_TRI_BUDGET
        };
        Some(target.min(max_by_vram).max(1))
    }

    /// Returns `true` while enough Nanite VRAM headroom (`>= 25%`) remains to also cache an
    /// optional secondary distant far-LOD mesh.
    #[inline]
    pub(crate) fn allow_far_lod(&self) -> bool {
        let rem = self.remaining_bytes();
        self.budget_bytes > 0 && rem.saturating_mul(4) >= self.budget_bytes
    }
}

fn global_nanite_vram_budget() -> &'static NaniteVramBudget {
    static BUDGET: OnceLock<NaniteVramBudget> = OnceLock::new();
    BUDGET.get_or_init(|| NaniteVramBudget::new(parse_nanite_vram_budget_bytes()))
}

/// Computes a crisp adaptive initial Nanite `target_lod_error` from `Nanite::FResources`
/// metadata and the active per-mesh triangle budget so huge 500k-tri Megascans assets jump
/// straight to a ~28k-tri hierarchy cut without decoding hundreds of thousands of leaf triangles.
#[allow(dead_code)]
#[inline]
pub(crate) fn adaptive_nanite_near_error(
    meta: Option<&NaniteResourcesMeta>,
    tri_budget: usize,
) -> f32 {
    let Some(m) = meta else {
        return 0.0;
    };
    let input_tris = m.num_input_triangles as usize;
    if input_tris == 0 || input_tris <= tri_budget {
        return 0.0;
    }
    let ratio = (input_tris as f32 / tri_budget.max(1) as f32).sqrt();
    let radius_cm = if m.mesh_bounds.sphere_radius.is_finite() && m.mesh_bounds.sphere_radius > 1.0
    {
        m.mesh_bounds.sphere_radius
    } else {
        200.0
    };
    let radius_scale = (radius_cm / 200.0).clamp(0.25, 8.0);
    (0.35 * ratio * radius_scale).clamp(0.25, 16.0)
}

/// Runtime mode controlling Nanite cluster decoding (`ASA_NANITE_DECODE` env override).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NaniteDecodeMode {
    /// Disabled via `ASA_NANITE_DECODE=0` (always use classic `LODResources` fallback).
    Disabled,
    /// Default: prefer decoded Nanite clusters whenever they yield richer valid geometry
    /// (`tri_count > fallback_tri_count`, no fallback LOD exists, or leaf streaming pages decoded).
    PreferRicher,
    /// Forced via `ASA_NANITE_DECODE=1` / `force`: always use valid decoded Nanite clusters.
    Force,
}

/// Snapshot of Nanite cluster decode & fallback telemetry counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NaniteDecodeStats {
    pub nanite_meshes_decoded: u64,
    pub nanite_clusters_decoded: u64,
    pub nanite_tris_decoded: u64,
    pub nanite_fallback_count: u64,
    pub nanite_root_pages_decoded: u64,
    pub nanite_streamable_pages_decoded: u64,
}

/// Lock-free atomic counters backing [`NaniteDecodeStats`].
#[derive(Default)]
pub(crate) struct NaniteDecodeCounters {
    pub nanite_meshes_decoded: AtomicU64,
    pub nanite_clusters_decoded: AtomicU64,
    pub nanite_tris_decoded: AtomicU64,
    pub nanite_fallback_count: AtomicU64,
    pub nanite_root_pages_decoded: AtomicU64,
    pub nanite_streamable_pages_decoded: AtomicU64,
}

impl NaniteDecodeCounters {
    #[inline]
    pub(crate) fn snapshot(&self) -> NaniteDecodeStats {
        NaniteDecodeStats {
            nanite_meshes_decoded: self.nanite_meshes_decoded.load(Ordering::Relaxed),
            nanite_clusters_decoded: self.nanite_clusters_decoded.load(Ordering::Relaxed),
            nanite_tris_decoded: self.nanite_tris_decoded.load(Ordering::Relaxed),
            nanite_fallback_count: self.nanite_fallback_count.load(Ordering::Relaxed),
            nanite_root_pages_decoded: self.nanite_root_pages_decoded.load(Ordering::Relaxed),
            nanite_streamable_pages_decoded: self
                .nanite_streamable_pages_decoded
                .load(Ordering::Relaxed),
        }
    }
}

static NANITE_DECODE_COUNTERS: NaniteDecodeCounters = NaniteDecodeCounters {
    nanite_meshes_decoded: AtomicU64::new(0),
    nanite_clusters_decoded: AtomicU64::new(0),
    nanite_tris_decoded: AtomicU64::new(0),
    nanite_fallback_count: AtomicU64::new(0),
    nanite_root_pages_decoded: AtomicU64::new(0),
    nanite_streamable_pages_decoded: AtomicU64::new(0),
};

/// Returns process-wide Nanite decode telemetry counters (`nanite_meshes_decoded`,
/// `nanite_clusters_decoded`, `nanite_tris_decoded`, `nanite_fallback_count`,
/// `nanite_root_pages_decoded`, `nanite_streamable_pages_decoded`).
pub fn nanite_decode_stats() -> NaniteDecodeStats {
    NANITE_DECODE_COUNTERS.snapshot()
}

fn nanite_decode_mode() -> NaniteDecodeMode {
    static MODE: OnceLock<NaniteDecodeMode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("ASA_NANITE_DECODE").ok().as_deref() {
        Some(v)
            if v.eq_ignore_ascii_case("0")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off") =>
        {
            NaniteDecodeMode::Disabled
        }
        Some(v)
            if v.eq_ignore_ascii_case("1")
                || v.eq_ignore_ascii_case("force")
                || v.eq_ignore_ascii_case("true") =>
        {
            NaniteDecodeMode::Force
        }
        _ => NaniteDecodeMode::PreferRicher,
    })
}

/// Per-mesh Nanite decode audit metadata recorded when `ensure_static_mesh` resolves a mesh,
/// allowing `parity-audit.json` to report `MeshGeometrySource::NaniteLeafPages` accurately for
/// IoStore-decoded Nanite meshes whose `StreamablePages.Data` pointer is evicted on CPU.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NaniteMeshAuditMeta {
    pub used_nanite: bool,
    pub root_pages_decoded: usize,
    pub streamable_pages_decoded: usize,
    pub clusters_decoded: usize,
    pub tris_decoded: usize,
    /// Exact `NaniteFallbackReason` `Display` token (`code:detail`) recorded when the
    /// budgeted Nanite decode failed and classic `LODResources` was used instead
    /// (Stage 3C.3: replaces the generic "fell back to classic LODResources" string).
    pub fallback_reason: Option<String>,
}

static NANITE_MESH_AUDIT_META: OnceLock<Mutex<HashMap<u64, NaniteMeshAuditMeta>>> = OnceLock::new();

fn nanite_mesh_audit_meta_map() -> &'static Mutex<HashMap<u64, NaniteMeshAuditMeta>> {
    NANITE_MESH_AUDIT_META.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn record_nanite_mesh_audit_meta(mesh_ptr: u64, meta: NaniteMeshAuditMeta) {
    if let Ok(mut map) = nanite_mesh_audit_meta_map().lock() {
        map.insert(mesh_ptr, meta);
    }
}

#[allow(dead_code)]
pub(crate) fn lookup_nanite_mesh_audit_meta(mesh_ptr: u64) -> Option<NaniteMeshAuditMeta> {
    nanite_mesh_audit_meta_map()
        .lock()
        .ok()
        .and_then(|map| map.get(&mesh_ptr).cloned())
}

pub(crate) fn clear_nanite_mesh_audit_meta() {
    if let Ok(mut map) = nanite_mesh_audit_meta_map().lock() {
        map.clear();
    }
}

/// Classifies a Nanite static mesh's [`MeshGeometrySource`] using its recorded decode metadata
/// (reporting [`MeshGeometrySource::NaniteLeafPages`] whenever `streamable_pages_decoded > 0`
/// or a root-only mesh decoded all its pages cleanly, fixing false `NaniteRootOnly` reports).
#[allow(dead_code)]
pub(crate) fn classify_nanite_mesh_audit_source(
    audit_meta: Option<NaniteMeshAuditMeta>,
    hdr: &NaniteResourcesMeta,
    decoded_tris: u64,
    nanite_meshes_decoded: u64,
) -> (MeshGeometrySource, Option<String>) {
    let input_tris = u64::from(hdr.num_input_triangles).max(decoded_tris);
    let all_pages_root = hdr.page_streaming_states_num <= hdr.num_root_pages;
    if decoded_tris == 0 {
        return (
            MeshGeometrySource::Missing,
            Some("Nanite mesh decoded 0 triangles".to_string()),
        );
    }
    if let Some(m) = audit_meta {
        if m.used_nanite {
            if m.streamable_pages_decoded > 0 || all_pages_root {
                return (MeshGeometrySource::NaniteLeafPages, None);
            }
            return (
                MeshGeometrySource::NaniteRootOnly,
                Some("Nanite decoded RootData pages only (0 streamable leaf pages)".to_string()),
            );
        }
        return (
            MeshGeometrySource::Lod0Fallback,
            Some(
                m.fallback_reason
                    .clone()
                    .unwrap_or_else(|| "Nanite mesh fell back to classic LODResources".to_string()),
            ),
        );
    }
    let has_streamable = hdr.streamable_pages_data_ptr != 0 && hdr.streamable_pages_size > 0;
    if nanite_meshes_decoded == 0 {
        (
            MeshGeometrySource::Lod0Fallback,
            Some("Coarse LODResources fallback active (0 Nanite meshes decoded)".to_string()),
        )
    } else if (has_streamable || all_pages_root) && decoded_tris.saturating_mul(2) >= input_tris {
        (MeshGeometrySource::NaniteLeafPages, None)
    } else if !has_streamable {
        (
            MeshGeometrySource::NaniteRootOnly,
            Some("FNaniteResources::StreamablePages not CPU-resident (RootData only)".to_string()),
        )
    } else {
        (
            MeshGeometrySource::Lod0Fallback,
            Some("Decoded triangle count far below Nanite input detail".to_string()),
        )
    }
}

/// Output of resolving a `UStaticMesh`'s near + optional far LOD geometry (Nanite-first with
/// fail-closed `LODResources` fallback).
pub(crate) struct ResolvedStaticMeshLods {
    pub near_mesh: MeshTriangles,
    /// Stage 3B mid distance LOD (`55..120 m`, `~20%` tris) for high-tri meshes.
    pub mid_mesh: Option<MeshTriangles>,
    pub far_mesh: Option<MeshTriangles>,
    pub used_nanite: bool,
    pub nanite_clusters_decoded: usize,
    pub nanite_tris_decoded: usize,
    pub nanite_root_pages_decoded: usize,
    pub nanite_streamable_pages_decoded: usize,
    /// Exact `NaniteFallbackReason` `Display` token when Nanite was attempted but the
    /// mesh resolved from classic `LODResources` (Stage 3C.3); `None` on Nanite success
    /// or when no Nanite decode was attempted (non-Nanite mesh).
    pub nanite_fallback_reason: Option<String>,
}

/// Returns `true` if destructive spatial vertex-clustering decimation (`decimate_mesh_far_lod`)
/// MUST be skipped so palm crowns, trees, cliffs, boulders, and Nanite meshes never collapse
/// into PS2 blobs past 90 m.
#[inline]
pub(crate) fn should_avoid_destructive_far_lod(
    mesh_name: &str,
    used_nanite: bool,
    near_tris: usize,
) -> bool {
    if used_nanite || near_tris < DESTRUCTIVE_DECIMATE_MIN_TRIS {
        return true;
    }
    let lower = mesh_name.to_ascii_lowercase();
    is_foliage_keyword(&lower)
        || lower.contains("palm")
        || lower.contains("tree")
        || lower.contains("crown")
        || lower.contains("frond")
        || lower.contains("trunk")
        || lower.contains("bark")
        || lower.contains("cliff")
        || lower.contains("rock")
        || lower.contains("boulder")
        || lower.contains("stone")
        || lower.contains("crag")
}

/// Deterministic section-safe spatial vertex-clustering decimation at a fixed grid
/// resolution (Stage 3B distance LODs). The representative vertex of each cell is its
/// FIRST source vertex (an actual surface vertex), so silhouettes and UVs stay anchored
/// to real geometry instead of shrinking toward cell centroids. Vertices are never merged
/// across material sections. Returns `None` when the grid does not reduce the mesh.
fn decimate_mesh_grid(src: &MeshTriangles, grid: f32) -> Option<MeshTriangles> {
    let src_tris = src.indices.len() / 3;
    if src_tris < 220 || src.positions.len() < 64 || !grid.is_finite() || grid <= 0.0 {
        return None;
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &src.positions {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    let span: [f32; 3] = std::array::from_fn(|k| (max[k] - min[k]).max(1e-3));
    let max_span = span[0].max(span[1]).max(span[2]);
    let inv_cell = grid / max_span;

    let mut vert_sec = vec![0u16; src.positions.len()];
    for (si, sec) in src.sections.iter().enumerate() {
        let first = sec.first_index as usize;
        let end = first
            .saturating_add(sec.num_triangles as usize * 3)
            .min(src.indices.len());
        let tag = (si as u16).min(u16::MAX - 1);
        for &idx in &src.indices[first..end] {
            if let Some(slot) = vert_sec.get_mut(idx as usize) {
                *slot = tag;
            }
        }
    }

    let mut cell_to_vid: std::collections::BTreeMap<(u16, u32, u32, u32), u32> =
        std::collections::BTreeMap::new();
    let mut vert_remap = vec![0u32; src.positions.len()];
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();

    for (vi, &p) in src.positions.iter().enumerate() {
        let gx = ((p[0] - min[0]) * inv_cell).clamp(0.0, grid) as u32;
        let gy = ((p[1] - min[1]) * inv_cell).clamp(0.0, grid) as u32;
        let gz = ((p[2] - min[2]) * inv_cell).clamp(0.0, grid) as u32;
        let key = (vert_sec[vi], gx, gy, gz);
        let id = match cell_to_vid.get(&key) {
            Some(&id) => id,
            None => {
                let id = positions.len() as u32;
                cell_to_vid.insert(key, id);
                positions.push(p);
                normals.push(src.normals.get(vi).copied().unwrap_or([0.0, 0.0, 1.0]));
                uvs.push(src.uvs.get(vi).copied().unwrap_or([0.0, 0.0]));
                id
            }
        };
        vert_remap[vi] = id;
    }

    let mut indices: Vec<u32> = Vec::new();
    let mut sections: Vec<MeshSection> = Vec::new();
    for sec in &src.sections {
        let first_src = sec.first_index as usize;
        let end_src = first_src
            .saturating_add(sec.num_triangles as usize * 3)
            .min(src.indices.len());
        let new_first = indices.len() as u32;
        let mut seen: std::collections::BTreeSet<(u32, u32, u32)> =
            std::collections::BTreeSet::new();
        for tri in src.indices[first_src..end_src].chunks_exact(3) {
            let a = vert_remap[tri[0] as usize];
            let b = vert_remap[tri[1] as usize];
            let c = vert_remap[tri[2] as usize];
            if a == b || b == c || a == c {
                continue;
            }
            let key = if a < b && a < c {
                (a, b, c)
            } else if b < c {
                (b, c, a)
            } else {
                (c, a, b)
            };
            if seen.insert(key) {
                indices.push(a);
                indices.push(b);
                indices.push(c);
            }
        }
        let emitted = (indices.len() as u32 - new_first) / 3;
        if emitted > 0 {
            sections.push(MeshSection {
                material_index: sec.material_index,
                first_index: new_first,
                num_triangles: emitted,
            });
        }
    }

    let tris = indices.len() / 3;
    if tris == 0 || tris >= src_tris {
        return None;
    }
    let tangents = compute_mikkt_tangents(&positions, &normals, &uvs, &indices);
    Some(MeshTriangles {
        positions,
        normals,
        tangents,
        uvs,
        indices,
        sections,
        render_data_ptr: src.render_data_ptr,
        lod_index: src.lod_index.saturating_add(1),
    })
}

/// Walks a descending grid ladder (finest first) and returns the FIRST decimation whose
/// triangle count is `<= max_ratio` of the source — i.e. the crispest tier that meets the
/// ratio budget, deterministically, regardless of source density.
fn decimate_to_ratio(src: &MeshTriangles, max_ratio: f32) -> Option<MeshTriangles> {
    let src_tris = src.indices.len() / 3;
    if src_tris == 0 {
        return None;
    }
    const GRIDS: &[f32] = &[
        28.0, 24.0, 20.0, 17.0, 14.0, 12.0, 10.0, 8.5, 7.0, 6.0, 5.0, 4.0, 3.2, 2.5,
    ];
    for &grid in GRIDS {
        if let Some(cand) = decimate_mesh_grid(src, grid) {
            let tris = cand.indices.len() / 3;
            if tris > 0 && (tris as f32) <= (src_tris as f32) * max_ratio {
                return Some(cand);
            }
        }
    }
    None
}

/// Builds deterministic `(mid, far)` distance-LOD tiers for high-tri (`> 1,500`) meshes
/// (Stage 3B: rocks drew all ~15,374 tris at every distance because
/// [`should_avoid_destructive_far_lod`] vetoed decimation for rock names and UE/Nanite
/// far cuts were filtered out or never uploaded, leaving `has_far_lod == false`).
/// An existing far cut at `<= 8%` of near tris is kept as far; at `8..=40%` it becomes
/// the mid tier; otherwise mid (`<= 25%`) and far (`<= 8%`) are synthesized by adaptive
/// vertex clustering. Thin foliage/fronds/trunks are never synthesized (clustering
/// destroys them); closed solid props (rocks, boulders, cliffs, generic high-tri meshes)
/// are silhouette-safe at `>= 25 m`.
fn synthesize_distance_lods(
    mesh_name: &str,
    near: &MeshTriangles,
    far: Option<MeshTriangles>,
) -> (Option<MeshTriangles>, Option<MeshTriangles>) {
    let near_tris = near.indices.len() / 3;
    if near_tris <= HIGH_TRI_LOD_MIN_TRIS {
        return (None, far);
    }
    let lower = mesh_name.to_ascii_lowercase();
    let thin_foliage = is_foliage_keyword(&lower)
        || lower.contains("palm")
        || lower.contains("frond")
        || lower.contains("crown")
        || lower.contains("trunk")
        || lower.contains("bark")
        || lower.contains("branch")
        || lower.contains("leaf")
        || lower.contains("leaves");
    if thin_foliage {
        return (None, far);
    }

    let (mut mid, mut far_out): (Option<MeshTriangles>, Option<MeshTriangles>) = (None, None);
    if let Some(f) = far {
        let ft = f.indices.len() / 3;
        let ratio = ft as f32 / near_tris.max(1) as f32;
        if ft > 0 && ratio <= 0.08 {
            far_out = Some(f);
        } else if ft > 0 && ratio <= 0.40 {
            mid = Some(f);
        }
        // Denser existing cuts (> 40%) are dropped as tiers: synthesized tiers are
        // strictly smaller and the near LOD remains authoritative below 55 m.
    }
    if mid.is_none() {
        mid = decimate_to_ratio(near, 0.25);
    }
    if far_out.is_none() {
        far_out = decimate_to_ratio(near, 0.08).or_else(|| {
            mid.as_ref().and_then(|m| decimate_to_ratio(m, 0.35))
        });
    }
    if let (Some(m), Some(f)) = (&mid, &far_out) {
        let mt = m.indices.len() / 3;
        let ft = f.indices.len() / 3;
        if ft >= mt {
            far_out = decimate_to_ratio(m, 0.35);
        }
    }
    (mid, far_out)
}

/// Returns `true` if a lowercased mesh name matches small beach/ground clutter props
/// (pebbles, twigs, driftwood, grass tufts, shells, ferns, small shoreline stones).
#[inline]
pub(super) fn is_ground_clutter_name(lower: &str) -> bool {
    lower.contains("pebble")
        || lower.contains("gravel")
        || lower.contains("twig")
        || lower.contains("stick")
        || lower.contains("driftwood")
        || lower.contains("debris")
        || lower.contains("shell")
        || lower.contains("clam")
        || lower.contains("grass")
        || lower.contains("tuft")
        || lower.contains("fern")
        || lower.contains("reed")
        || lower.contains("weed")
        || lower.contains("clump")
        || lower.contains("smallrock")
        || lower.contains("small_rock")
        || lower.contains("rock_small")
        || lower.contains("rock_s_")
        || lower.contains("stone_small")
        || lower.contains("groundcover")
        || lower.contains("ground_cover")
}

/// Resolves near and optional far `MeshTriangles` for `mesh_ptr`:
/// 1. When `has_nanite_data()` (`NumRootPages > 0` or registered) and `mode != Disabled`, attempts
///    `decode_static_mesh_nanite_ex` FIRST (reading CPU-resident `RootData`, `StreamablePages`, and
///    `GStreamingManager::PendingPages`).
/// 2. Whenever CPU-resident Nanite decoding returns `None` OR only coarse root pages
///    (`streamable_pages_decoded == 0` while `page_streaming_states_num > num_root_pages`),
///    falls back to IoStore (`decode_static_mesh_nanite_with_iostore`) to decode full leaf
///    clusters directly from `.utoc`/`.ucas` BEFORE ever dropping to 250-tri `LODResources`.
/// 3. Prefers decoded Nanite geometry whenever it is valid and richer than the fallback LOD
///    (or `mode == Force`, or no fallback LOD exists, or streaming leaf pages decoded).
/// 4. Preserves exact `material_slot` `MeshSection` grouping and local bounds, and avoids
///    destructive vertex-clustered far LODs that turn palm crowns/cliffs into PS2 blobs.
/// 5. Fails closed to classic `LODResources` for non-Nanite meshes or unreadable pages.
pub(crate) fn resolve_static_mesh_lods<R: MemoryReader>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    mesh_name: &str,
    mode: NaniteDecodeMode,
    counters: &NaniteDecodeCounters,
) -> Option<ResolvedStaticMeshLods> {
    resolve_static_mesh_lods_with_decoder(
        mem,
        exe_base,
        mesh_ptr,
        mesh_name,
        mode,
        counters,
        global_nanite_vram_budget(),
        |r, base, ptr, err, max_tris| {
            oodle_iostore::try_decode_nanite_mesh_iostore_budgeted(r, base, ptr, err, max_tris)
        },
    )
}

#[cfg(test)]
pub(crate) fn resolve_static_mesh_lods_with_iostore<R: MemoryReader>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    mesh_name: &str,
    mode: NaniteDecodeMode,
    counters: &NaniteDecodeCounters,
    iostore: &mut IoStoreBulkReader,
) -> Option<ResolvedStaticMeshLods> {
    let test_budget = NaniteVramBudget::new(DEFAULT_NANITE_VRAM_BUDGET_MB * 1024 * 1024);
    resolve_static_mesh_lods_with_decoder(
        mem,
        exe_base,
        mesh_ptr,
        mesh_name,
        mode,
        counters,
        &test_budget,
        |r, base, ptr, err, max_tris| {
            oodle_iostore::decode_nanite_mesh_with_reader_budgeted(
                iostore, None, r, base, ptr, err, max_tris,
            )
        },
    )
}

fn decode_nanite_at_error<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    has_streaming_pages: bool,
    target_err: f32,
    max_triangles: usize,
    decode_iostore: &mut F,
) -> (Option<DecodedNaniteMesh>, bool, Option<NaniteFallbackReason>)
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    // Stage 3C.3: use the diagnosed decoder so a RAM failure carries its exact
    // `NaniteFallbackReason` instead of a blind `None` (cleared when IoStore succeeds).
    let (ram_mesh, ram_reason) = match decode_static_mesh_nanite_budgeted_diag(
        mem,
        exe_base,
        mesh_ptr,
        target_err,
        max_triangles,
        |_, _| None,
    ) {
        Ok(m) => (Some(m), None),
        Err(reason) => (None, Some(reason)),
    };
    let needs_iostore = match &ram_mesh {
        None => true,
        Some(m) => {
            m.streamable_pages_decoded == 0
                && has_streaming_pages
                && (m.indices.len() / 3) < max_triangles
        }
    };
    if !needs_iostore {
        return (ram_mesh, false, ram_reason);
    }
    match (
        ram_mesh,
        decode_iostore(mem, exe_base, mesh_ptr, target_err, max_triangles),
    ) {
        (None, Some(io_mesh)) => (Some(io_mesh), true, None),
        (Some(ram), Some(io_mesh)) => {
            let io_tris = io_mesh.indices.len() / 3;
            let ram_tris = ram.indices.len() / 3;
            let io_fits = io_tris > 0 && io_tris <= max_triangles;
            let ram_fits = ram_tris > 0 && ram_tris <= max_triangles;
            let io_richer = if io_fits && !ram_fits {
                true
            } else if !io_fits && ram_fits {
                false
            } else {
                io_mesh.streamable_pages_decoded > ram.streamable_pages_decoded
                    || io_mesh.indices.len() > ram.indices.len()
            };
            if io_richer {
                (Some(io_mesh), true, None)
            } else {
                (Some(ram), false, None)
            }
        }
        (ram_opt, None) => (ram_opt, false, ram_reason),
    }
}

/// Selects the finest complete Nanite hierarchy cut whose triangle count strictly fits
/// `tri_budget` and whose GPU vertex+index buffer footprint strictly fits `max_vram_bytes`.
#[allow(clippy::too_many_arguments)]
fn decode_nanite_within_budget<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    has_streaming_pages: bool,
    initial_err: f32,
    tri_budget: usize,
    max_vram_bytes: u64,
    error_ladder: &[f32],
    allow_finer_probe: bool,
    decode_iostore: &mut F,
) -> (Option<DecodedNaniteMesh>, bool)
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    let (mesh, used_io, _reason) = decode_nanite_within_budget_diag(
        mem,
        exe_base,
        mesh_ptr,
        has_streaming_pages,
        initial_err,
        tri_budget,
        max_vram_bytes,
        error_ladder,
        allow_finer_probe,
        decode_iostore,
    );
    (mesh, used_io)
}

/// Diagnosed variant of [`decode_nanite_within_budget`]: also returns the exact
/// [`NaniteFallbackReason`] of the last failed decode attempt when no cut fits.
#[allow(clippy::too_many_arguments)]
fn decode_nanite_within_budget_diag<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    has_streaming_pages: bool,
    initial_err: f32,
    tri_budget: usize,
    max_vram_bytes: u64,
    error_ladder: &[f32],
    allow_finer_probe: bool,
    decode_iostore: &mut F,
) -> (Option<DecodedNaniteMesh>, bool, Option<NaniteFallbackReason>)
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    let fits = |m: &DecodedNaniteMesh| -> bool {
        let tris = m.indices.len() / 3;
        let bytes = mesh_gpu_vram_bytes(m.positions.len(), m.indices.len());
        tris > 0 && tris <= tri_budget && bytes <= max_vram_bytes
    };

    let (mut best, mut best_used_io, mut best_reason) = decode_nanite_at_error(
        mem,
        exe_base,
        mesh_ptr,
        has_streaming_pages,
        initial_err,
        tri_budget,
        decode_iostore,
    );

    if let Some(ref cur) = best {
        if fits(cur) {
            // If an adaptive near initial_err > 0 jumped much coarser than our budget (< 25% of
            // budget), probe one finer cut (initial_err * 0.25) so we keep the crispest near LOD
            // that still fits (disabled for far-LOD cuts, which intentionally stay coarse).
            let cur_tris = cur.indices.len() / 3;
            if allow_finer_probe && initial_err > 0.0 && cur_tris.saturating_mul(4) < tri_budget {
                let finer_err = if initial_err * 0.25 >= 0.125 {
                    initial_err * 0.25
                } else {
                    0.0
                };
                let (finer, finer_io, _finer_reason) = decode_nanite_at_error(
                    mem,
                    exe_base,
                    mesh_ptr,
                    has_streaming_pages,
                    finer_err,
                    tri_budget,
                    decode_iostore,
                );
                if let Some(f_mesh) = finer {
                    if fits(&f_mesh) && f_mesh.indices.len() > cur.indices.len() {
                        return (Some(f_mesh), finer_io, None);
                    }
                }
            }
            return (best, best_used_io, None);
        }

        // Initial cut exceeded tri_budget or max_vram_bytes -> climb error ladder until it fits.
        for &err in error_ladder {
            if err <= initial_err * 1.15 {
                continue;
            }
            let (cand, cand_io, cand_reason) = decode_nanite_at_error(
                mem,
                exe_base,
                mesh_ptr,
                has_streaming_pages,
                err,
                tri_budget,
                decode_iostore,
            );
            if cand_reason.is_some() {
                best_reason = cand_reason;
            }
            if let Some(c_mesh) = cand {
                if fits(&c_mesh) {
                    return (Some(c_mesh), cand_io, None);
                }
                let smaller = best.as_ref().is_none_or(|b| {
                    mesh_gpu_vram_bytes(c_mesh.positions.len(), c_mesh.indices.len())
                        < mesh_gpu_vram_bytes(b.positions.len(), b.indices.len())
                });
                if smaller {
                    best = Some(c_mesh);
                    best_used_io = cand_io;
                }
            }
        }
    }

    // Strictly enforce BOTH `tri_budget` and `max_vram_bytes` so no single mega-mesh can ever
    // blow past the per-mesh triangle budget and starve sibling meshes out of VRAM!
    if best.as_ref().is_some_and(|m| !fits(m)) {
        return (None, false, best_reason);
    }
    (best, best_used_io, best_reason)
}

#[allow(clippy::too_many_arguments)]
fn resolve_static_mesh_lods_with_decoder<R: MemoryReader, F>(
    mem: &R,
    exe_base: u64,
    mesh_ptr: u64,
    mesh_name: &str,
    mode: NaniteDecodeMode,
    counters: &NaniteDecodeCounters,
    vram_budget: &NaniteVramBudget,
    mut decode_iostore: F,
) -> Option<ResolvedStaticMeshLods>
where
    F: FnMut(&R, u64, u64, f32, usize) -> Option<DecodedNaniteMesh>,
{
    let nanite_meta = read_static_mesh_nanite_header(mem, mesh_ptr);
    let has_nanite = nanite_meta.as_ref().is_some_and(|m| m.has_nanite_data());
    // Stage 3C.3: exact `NaniteFallbackReason` token threaded into the audit meta
    // whenever this mesh ultimately resolves from classic `LODResources`.
    let mut nanite_fallback_reason: Option<String> = None;

    if has_nanite {
        if mode == NaniteDecodeMode::Disabled {
            counters
                .nanite_fallback_count
                .fetch_add(1, Ordering::Relaxed);
            nanite_fallback_reason = Some(
                nanite_meta
                    .as_ref()
                    .and_then(|m| m.diagnose_missing_data())
                    .map(|r| r.to_string())
                    .unwrap_or_else(|| "nanite_decode_disabled_by_mode".to_string()),
            );
        } else if let Some(near_tri_budget) = vram_budget.near_tri_budget() {
            let has_streaming_pages = nanite_meta
                .as_ref()
                .is_some_and(|m| m.page_streaming_states_num > m.num_root_pages);
            // Pass `0.0` initial error into our strictly budgeted progressive hierarchy decoder so
            // FFixupChunk-backed meshes fill cleanly right up to `near_tri_budget` in a single pass
            // (and non-fixup meshes still honor `near_tri_budget` + climb `NANITE_NEAR_ERROR_LADDER`
            // if a cut exceeds VRAM).
            let initial_err = 0.0;
            let remaining_vram = vram_budget.remaining_bytes();
            let (nanite_near, used_iostore_near, diag_reason) =
                decode_nanite_within_budget_diag(
                    mem,
                    exe_base,
                    mesh_ptr,
                    has_streaming_pages,
                    initial_err,
                    near_tri_budget,
                    remaining_vram,
                    NANITE_NEAR_ERROR_LADDER,
                    false,
                    &mut decode_iostore,
                );
            if nanite_near.is_none() {
                nanite_fallback_reason = diag_reason.as_ref().map(|r| r.to_string());
            }

            if let Some(nanite_near) = nanite_near {
                let nanite_tris = nanite_near.indices.len() / 3;
                let near_vram_bytes =
                    mesh_gpu_vram_bytes(nanite_near.positions.len(), nanite_near.indices.len());
                let fallback_pair = static_mesh_lod_pair(mem, mesh_ptr);
                let fallback_tris = fallback_pair
                    .as_ref()
                    .map(|(near, _)| near.indices.len() / 3)
                    .unwrap_or(0);

                let prefer_nanite = nanite_tris > 0
                    && nanite_tris <= near_tri_budget
                    && near_vram_bytes <= remaining_vram
                    && (mode == NaniteDecodeMode::Force
                        || fallback_pair.is_none()
                        || nanite_tris > fallback_tris
                        || nanite_near.streamable_pages_decoded > 0);

                if prefer_nanite {
                    let clusters_decoded = nanite_near.selected_cluster_count;
                    let root_pages = nanite_near.root_pages_decoded;
                    let streamable_pages = nanite_near.streamable_pages_decoded;
                    let render_data_ptr = nanite_meta.map(|m| m.render_data_ptr).unwrap_or(0);
                    let near_mesh = nanite_near.into_mesh_triangles(render_data_ptr, 0);

                    // Prefer a real coarser Nanite LOD cut (<= 3,072 tris) for distant (> 95 m)
                    // instances while sufficient VRAM headroom remains; never run destructive decimation.
                    let far_budget_bytes = remaining_vram.saturating_sub(near_vram_bytes);
                    let nanite_far = if vram_budget.allow_far_lod() && far_budget_bytes > 0 {
                        let (raw_far, _) = if used_iostore_near {
                            decode_nanite_within_budget(
                                mem,
                                exe_base,
                                mesh_ptr,
                                has_streaming_pages,
                                NANITE_FAR_LOD_TARGET_ERROR,
                                NANITE_FAR_TRI_BUDGET,
                                far_budget_bytes,
                                NANITE_FAR_ERROR_LADDER,
                                false,
                                &mut decode_iostore,
                            )
                        } else {
                            let mut no_io = |_: &R, _: u64, _: u64, _: f32, _: usize| None;
                            decode_nanite_within_budget(
                                mem,
                                exe_base,
                                mesh_ptr,
                                false,
                                NANITE_FAR_LOD_TARGET_ERROR,
                                NANITE_FAR_TRI_BUDGET,
                                far_budget_bytes,
                                NANITE_FAR_ERROR_LADDER,
                                false,
                                &mut no_io,
                            )
                        };
                        raw_far
                            .filter(|far| {
                                let far_tris = far.indices.len() / 3;
                                far_tris > 0
                                    && far_tris < nanite_tris
                                    && far_tris <= NANITE_FAR_TRI_BUDGET
                                    && (far_tris >= MIN_CLEAN_FAR_LOD_TRIS
                                        || far_tris * 4 >= nanite_tris)
                            })
                            .map(|far| far.into_mesh_triangles(render_data_ptr, 1))
                    } else {
                        None
                    };

                    let far_mesh = nanite_far.or_else(|| {
                        fallback_pair.and_then(|(_, ue_far)| {
                            ue_far.filter(|f| {
                                let ft = f.indices.len() / 3;
                                ft >= MIN_CLEAN_FAR_LOD_TRIS
                                    && ft < nanite_tris
                                    && ft * 5 >= nanite_tris
                            })
                        })
                    });

                    counters
                        .nanite_meshes_decoded
                        .fetch_add(1, Ordering::Relaxed);
                    counters
                        .nanite_clusters_decoded
                        .fetch_add(clusters_decoded as u64, Ordering::Relaxed);
                    counters
                        .nanite_tris_decoded
                        .fetch_add(nanite_tris as u64, Ordering::Relaxed);
                    counters
                        .nanite_root_pages_decoded
                        .fetch_add(root_pages as u64, Ordering::Relaxed);
                    counters
                        .nanite_streamable_pages_decoded
                        .fetch_add(streamable_pages as u64, Ordering::Relaxed);

                    // Stage 3B: synthesize 55/120 m distance tiers for high-tri rocks whose
                    // Nanite/UE far cut is missing, filtered out, or only mid-density.
                    let (mid_mesh, far_mesh) =
                        synthesize_distance_lods(mesh_name, &near_mesh, far_mesh);
                    return Some(ResolvedStaticMeshLods {
                        near_mesh,
                        mid_mesh,
                        far_mesh,
                        used_nanite: true,
                        nanite_clusters_decoded: clusters_decoded,
                        nanite_tris_decoded: nanite_tris,
                        nanite_root_pages_decoded: root_pages,
                        nanite_streamable_pages_decoded: streamable_pages,
                        nanite_fallback_reason: None,
                    });
                }

                // Fallback LOD had strictly more triangles than root-only Nanite decode -> keep richer fallback.
                if nanite_fallback_reason.is_none() {
                    nanite_fallback_reason =
                        Some("nanite_cut_not_preferred_over_classic_lod".to_string());
                }
                counters
                    .nanite_fallback_count
                    .fetch_add(1, Ordering::Relaxed);
                if let Some((near_mesh, ue_far_mesh)) = fallback_pair {
                    let near_tris = near_mesh.indices.len() / 3;
                    let far_mesh = ue_far_mesh.or_else(|| {
                        if should_avoid_destructive_far_lod(mesh_name, false, near_tris) {
                            None
                        } else {
                            decimate_mesh_far_lod(&near_mesh)
                        }
                    });
                    let (mid_mesh, far_mesh) =
                        synthesize_distance_lods(mesh_name, &near_mesh, far_mesh);
                    return Some(ResolvedStaticMeshLods {
                        near_mesh,
                        mid_mesh,
                        far_mesh,
                        used_nanite: false,
                        nanite_clusters_decoded: 0,
                        nanite_tris_decoded: 0,
                        nanite_root_pages_decoded: 0,
                        nanite_streamable_pages_decoded: 0,
                        nanite_fallback_reason: diag_reason
                            .as_ref()
                            .map(|r| r.to_string())
                            .or_else(|| {
                                Some("nanite_cut_not_preferred_over_classic_lod".to_string())
                            }),
                    });
                }
            } else {
                counters
                    .nanite_fallback_count
                    .fetch_add(1, Ordering::Relaxed);
            }
        } else {
            // Total Nanite VRAM budget reached -> fail closed cleanly to classic LODResources.
            counters
                .nanite_fallback_count
                .fetch_add(1, Ordering::Relaxed);
            nanite_fallback_reason = Some(
                nanite_meta
                    .as_ref()
                    .and_then(|m| m.diagnose_missing_data())
                    .map(|r| r.to_string())
                    .unwrap_or_else(|| "nanite_vram_budget_exhausted".to_string()),
            );
        }
    }

    let (near_mesh, ue_far_mesh) = static_mesh_lod_pair(mem, mesh_ptr)?;
    let near_tris = near_mesh.indices.len() / 3;
    // Use real UE far LOD whenever present; skip destructive 13x13x13 vertex clustering on palm
    // crowns, foliage, rocks, and cliffs so distant silhouettes never become PS2 blobs!
    let far_mesh = ue_far_mesh.or_else(|| {
        if should_avoid_destructive_far_lod(mesh_name, false, near_tris) {
            None
        } else {
            decimate_mesh_far_lod(&near_mesh)
        }
    });
    let (mid_mesh, far_mesh) = synthesize_distance_lods(mesh_name, &near_mesh, far_mesh);
    Some(ResolvedStaticMeshLods {
        near_mesh,
        mid_mesh,
        far_mesh,
        used_nanite: false,
        nanite_clusters_decoded: 0,
        nanite_tris_decoded: 0,
        nanite_root_pages_decoded: 0,
        nanite_streamable_pages_decoded: 0,
        nanite_fallback_reason,
    })
}

/// Cached multi-layer landscape weightmap splat maps + deterministic heightfield-seated beach
/// clutter batch for one landscape tile.
#[cfg(test)]
pub(super) struct LandscapeWeightmapAndClutter {
    pub(super) weightmap: LandscapeWeightmapTile,
    pub(super) clutter: Option<LandscapeClutterBatch>,
}

/// Maps a `ClutterKind` to its primary semantic `LandscapeLayerKind` mask when a live UE5
/// `FGrassVariety` does not explicitly specify a layer name.
#[cfg(test)]
#[inline]
fn default_weight_mask_for_clutter(kind: ClutterKind) -> ClutterWeightMask {
    match kind {
        ClutterKind::BeachPebble | ClutterKind::Driftwood | ClutterKind::Shell => {
            ClutterWeightMask::Kind(LandscapeLayerKind::DrySand)
        }
        ClutterKind::ShorelineRock => ClutterWeightMask::Kind(LandscapeLayerKind::WetSand),
        ClutterKind::Twig => ClutterWeightMask::Kind(LandscapeLayerKind::Dirt),
        ClutterKind::GrassTuft | ClutterKind::Fern | ClutterKind::Custom => {
            ClutterWeightMask::Kind(LandscapeLayerKind::Grass)
        }
    }
}

/// Pure, self-contained helper extracting real UE 5.8.3 landscape weightmaps (with elevation/slope
/// fallback) and deterministic beach/ground clutter scatter instances for one landscape tile.
#[cfg(test)]
pub(super) fn extract_landscape_weightmap_and_clutter<R: MemoryReader>(
    mem: &R,
    exe_base: u64,
    tile: &LandscapeTilePod,
    lmesh: &LandscapeMeshData,
    water_level_z: f64,
) -> Option<LandscapeWeightmapAndClutter> {
    let weightmap = read_landscape_weightmap_tile(mem, exe_base, tile)
        .or_else(|| synthesize_elevation_slope_weightmap(tile, lmesh, water_level_z))?;

    let live_varieties = read_landscape_grass_varieties(mem, exe_base, tile);
    let rules: Vec<ClutterScatterRule> = if !live_varieties.is_empty() {
        live_varieties
            .iter()
            .filter(|v| v.grass_density > 0.0)
            .map(|v| {
                let mask = if v.layer_id >= 0 && (v.layer_id as usize) < weightmap.layers.len() {
                    ClutterWeightMask::LayerIndex(v.layer_id as usize)
                } else {
                    default_weight_mask_for_clutter(v.clutter_kind)
                };
                ClutterScatterRule::from_grass_variety(v, mask)
            })
            .collect()
    } else {
        default_beach_clutter_rules()
    };

    let seed = tile.component_ptr ^ 0xA5A5_5A5A_1234_5678;
    let clutter =
        generate_landscape_clutter(tile, lmesh, &weightmap, &rules, water_level_z, seed);
    Some(LandscapeWeightmapAndClutter { weightmap, clutter })
}

pub(super) struct CachedMeshMeta {
    pub(super) center: [f32; 3],
    pub(super) extent: [f32; 3],
    pub(super) radius: f32,
    pub(super) near_sections: Vec<MeshSection>,
    /// Stage 3B mid distance LOD sections (`55..120 m`, `~20%` tris), uploaded under
    /// `MID_LOD_KEY_BIT` when present.
    pub(super) mid_sections: Option<Vec<MeshSection>>,
    pub(super) far_sections: Option<Vec<MeshSection>>,
    pub(super) material_ptrs: Vec<u64>,
    pub(super) mesh_name: String,
    pub(super) skip_as_volume: bool,
    pub(super) is_water_plane: bool,
    pub(super) is_hlod: bool,
    pub(super) is_underwater_prop: bool,
    pub(super) is_foliage_name: bool,
    pub(super) is_rock_name: bool,
    pub(super) is_bark_name: bool,
    pub(super) is_obelisk_name: bool,
    #[allow(dead_code)]
    pub(super) has_tangents: bool,
}

pub(super) struct CachedSkeletalMeta {
    pub(super) meta: CachedMeshMeta,
    pub(super) inv_bind_matrices: Vec<Affine>,
    pub(super) has_skin_weights: bool,
    pub(super) is_fpv_arms: bool,
}

pub(super) struct CachedLandscapeTile {
    pub(super) heightmap_texture_ptr: u64,
    pub(super) is_chaos_heightfield: bool,
    pub(super) has_far_mesh: bool,
    pub(super) local_center: [f32; 3],
    pub(super) local_extent: [f32; 3],
}

pub(super) struct CachedIsmBatch {
    pub(super) static_mesh_ptr: u64,
    pub(super) instance_data_ptr: u64,
    pub(super) instance_count: u32,
    pub(super) origin: [f64; 3],
    pub(super) parent_rot_scale: [[f32; 3]; 3],
    pub(super) end_cull_distance: f32,
    pub(super) batch_center: [f32; 3],
    pub(super) batch_extent: [f32; 3],
    pub(super) max_rad_sq: f32,
    pub(super) rel_rows: Vec<Affine>,
    pub(super) rad_sq: AlignedBuf<f32>,
    pub(super) aabb_soa: AabbSoa,
    /// Optional 64-instance chunk hierarchy for fast early-reject of large batches (`len >= 128`).
    pub(super) chunk_aabbs: Option<AabbSoa>,
    pub(super) chunk_max_rad_sq: Vec<f32>,
    pub(super) override_mat0: u64,
}

impl LiveState {
    pub(super) fn ensure_static_mesh(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        mesh_ptr: u64,
    ) {
        if self.static_meshes.contains_key(&mesh_ptr) {
            return;
        }
        if self.static_meshes.is_empty() {
            global_nanite_vram_budget().reset();
            clear_nanite_mesh_audit_meta();
        }
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        let Some(resolved) = resolve_static_mesh_lods(
            mem,
            exe_base,
            mesh_ptr,
            &mesh_name,
            nanite_decode_mode(),
            &NANITE_DECODE_COUNTERS,
        ) else {
            self.static_meshes.insert(mesh_ptr, None);
            return;
        };
        let used_nanite = resolved.used_nanite;
        record_nanite_mesh_audit_meta(
            mesh_ptr,
            NaniteMeshAuditMeta {
                used_nanite,
                root_pages_decoded: resolved.nanite_root_pages_decoded,
                streamable_pages_decoded: resolved.nanite_streamable_pages_decoded,
                clusters_decoded: resolved.nanite_clusters_decoded,
                tris_decoded: resolved.nanite_tris_decoded,
                fallback_reason: resolved.nanite_fallback_reason.clone(),
            },
        );
        let near_mesh = resolved.near_mesh;
        let mid_mesh = resolved.mid_mesh;
        let far_mesh = resolved.far_mesh;
        let material_ptrs = read_static_mesh_materials(mem, mesh_ptr);
        for &mat_ptr in &material_ptrs {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        self.inherit_sibling_wood_pbr_channels(mem, exe_base, &material_ptrs);
        let mut uploaded_far = false;
        let mut uploaded_mid = false;
        let mut meta = build_mesh_meta(&near_mesh, None, mesh_name, material_ptrs);
        if !meta.skip_as_volume && !meta.is_water_plane {
            let near_verts = pack_vertices(&near_mesh);
            let near_bytes = mesh_gpu_vram_bytes(near_verts.len(), near_mesh.indices.len());
            if let Some(backend) = self.backend.as_mut() {
                let budget = global_nanite_vram_budget();
                let near_allowed = !used_nanite || budget.try_reserve(near_bytes);
                if near_allowed {
                    if backend.upload_mesh(mesh_ptr, &near_verts, &near_mesh.indices) {
                        if let Some(mid) = &mid_mesh {
                            let mid_verts = pack_vertices(mid);
                            let mid_bytes = mesh_gpu_vram_bytes(mid_verts.len(), mid.indices.len());
                            let mid_allowed = !used_nanite || budget.try_reserve(mid_bytes);
                            if mid_allowed {
                                if backend.upload_mesh(
                                    mesh_ptr | MID_LOD_KEY_BIT,
                                    &mid_verts,
                                    &mid.indices,
                                ) {
                                    uploaded_mid = true;
                                } else if used_nanite {
                                    budget.release(mid_bytes);
                                }
                            }
                        }
                        if let Some(far) = &far_mesh {
                            let far_verts = pack_vertices(far);
                            let far_bytes = mesh_gpu_vram_bytes(far_verts.len(), far.indices.len());
                            let far_allowed = !used_nanite
                                || (budget.allow_far_lod() && budget.try_reserve(far_bytes));
                            if far_allowed {
                                if backend.upload_mesh(
                                    mesh_ptr | FAR_LOD_KEY_BIT,
                                    &far_verts,
                                    &far.indices,
                                ) {
                                    uploaded_far = true;
                                } else if used_nanite {
                                    budget.release(far_bytes);
                                }
                            }
                        }
                    } else if used_nanite {
                        budget.release(near_bytes);
                    }
                }
            }
        }
        if uploaded_mid {
            meta.mid_sections = mid_mesh.map(|m| m.sections);
        }
        if uploaded_far {
            meta.far_sections = far_mesh.map(|m| m.sections);
        }
        self.static_meshes.insert(mesh_ptr, Some(meta));
    }

    pub(super) fn ensure_skeletal_mesh(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        mesh_ptr: u64,
    ) {
        if self.skeletal_meshes.contains_key(&mesh_ptr) {
            return;
        }
        let Some(skel) = skeletal_mesh_skinned_data(mem, mesh_ptr) else {
            self.skeletal_meshes.insert(mesh_ptr, None);
            return;
        };
        let mesh_name = read_object_name(mem, exe_base, mesh_ptr).unwrap_or_default();
        for &mat_ptr in &skel.material_ptrs {
            if mat_ptr != 0 {
                self.ensure_material(mem, exe_base, mat_ptr);
            }
        }
        let meta = build_mesh_meta(&skel.triangles, None, mesh_name, skel.material_ptrs);
        let skel_tangents = resolve_mesh_tangents(&skel.triangles);
        let skinned_verts: Vec<LiveSkinnedVertex> = skel
            .triangles
            .positions
            .iter()
            .zip(&skel.triangles.normals)
            .zip(&skel.triangles.uvs)
            .zip(skel_tangents.iter())
            .zip(&skel.joints)
            .zip(&skel.weights)
            .map(|(((((&pos, &normal), &uv), &tangent), &j), &weights)| LiveSkinnedVertex {
                pos,
                normal,
                uv,
                tangent,
                joints: [
                    u32::from(j[0]),
                    u32::from(j[1]),
                    u32::from(j[2]),
                    u32::from(j[3]),
                ],
                weights,
            })
            .collect();
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_skinned_mesh(
                mesh_ptr | SKELETAL_KEY_BIT,
                &skinned_verts,
                &skel.triangles.indices,
            );
        }
        let ln = meta.mesh_name.to_ascii_lowercase();
        let is_fpv_arms =
            ln.contains("fpv") || ln.contains("arms") || ln.contains("1p") || ln.contains("hands");
        self.skeletal_meshes.insert(
            mesh_ptr,
            Some(CachedSkeletalMeta {
                meta,
                inv_bind_matrices: skel.inv_bind_matrices,
                has_skin_weights: skel.has_skin_weights,
                is_fpv_arms,
            }),
        );
    }

    pub(super) fn ensure_landscape_tile(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        tile: &LandscapeTilePod,
    ) {
        if let Some(existing) = self.landscape_tiles.get(&tile.component_ptr) {
            if existing
                .as_ref()
                .is_none_or(|c| c.heightmap_texture_ptr == tile.heightmap_texture_ptr)
            {
                return;
            }
        }
        let Some(lmesh) = read_landscape_tile_mesh(mem, exe_base, tile) else {
            if self.land_diag_count < 4 {
                self.land_diag_count += 1;
                if tile._pad0 == 1 {
                    eprintln!(
                        "  landscape-diag[chaos]: comp={:#x} pos={:?} {}",
                        tile.component_ptr,
                        tile.transform.translation_xyz,
                        diagnose_chaos_heightfield(mem, tile.heightmap_texture_ptr)
                    );
                } else {
                    eprintln!(
                        "  landscape-diag[tex]: comp={:#x} quads={} tex={}",
                        tile.component_ptr,
                        tile.component_size_quads,
                        diagnose_texture2d(mem, exe_base, tile.heightmap_texture_ptr)
                    );
                }
            }
            self.landscape_tiles.insert(tile.component_ptr, None);
            return;
        };
        let near_tangents = compute_mikkt_tangents(
            &lmesh.positions,
            &lmesh.normals,
            &lmesh.uvs,
            &lmesh.indices,
        );
        let verts: Vec<LiveVertex> = lmesh
            .positions
            .iter()
            .zip(&lmesh.normals)
            .zip(&lmesh.uvs)
            .zip(&near_tangents)
            .map(|(((&pos, &normal), &uv), &tangent)| LiveVertex {
                pos,
                normal,
                uv,
                tangent,
            })
            .collect();
        let mut has_far_mesh = false;
        if let Some(backend) = self.backend.as_mut() {
            backend.upload_mesh(
                tile.component_ptr | LANDSCAPE_KEY_BIT,
                &verts,
                &lmesh.indices,
            );
            if tile._pad0 == 1 {
                if let Some(far_lmesh) = read_chaos_heightfield_mesh_step(mem, tile, 8) {
                    let far_tangents = compute_mikkt_tangents(
                        &far_lmesh.positions,
                        &far_lmesh.normals,
                        &far_lmesh.uvs,
                        &far_lmesh.indices,
                    );
                    let far_verts: Vec<LiveVertex> = far_lmesh
                        .positions
                        .iter()
                        .zip(&far_lmesh.normals)
                        .zip(&far_lmesh.uvs)
                        .zip(&far_tangents)
                        .map(|(((&pos, &normal), &uv), &tangent)| LiveVertex {
                            pos,
                            normal,
                            uv,
                            tangent,
                        })
                        .collect();
                    backend.upload_mesh(
                        tile.component_ptr | LANDSCAPE_KEY_BIT | FAR_LOD_KEY_BIT,
                        &far_verts,
                        &far_lmesh.indices,
                    );
                    has_far_mesh = true;
                }
            }
        }
        let center = std::array::from_fn(|k| 0.5 * (lmesh.min_local[k] + lmesh.max_local[k]));
        let extent = std::array::from_fn(|k| 0.5 * (lmesh.max_local[k] - lmesh.min_local[k]));
        self.landscape_tiles.insert(
            tile.component_ptr,
            Some(CachedLandscapeTile {
                heightmap_texture_ptr: tile.heightmap_texture_ptr,
                is_chaos_heightfield: tile._pad0 == 1,
                has_far_mesh,
                local_center: center,
                local_extent: extent,
            }),
        );
    }
}

pub(super) fn build_mesh_meta(
    mesh: &MeshTriangles,
    far_sections: Option<Vec<MeshSection>>,
    mesh_name: String,
    material_ptrs: Vec<u64>,
) -> CachedMeshMeta {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &mesh.positions {
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    }
    let center = std::array::from_fn(|i| 0.5 * (max[i] + min[i]));
    let extent = std::array::from_fn(|i| 0.5 * (max[i] - min[i]));
    let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
    let lower = mesh_name.to_ascii_lowercase();
    let is_water_plane = lower.contains("oceanplane")
        || lower.contains("waterplane")
        || lower.contains("water_plane")
        || lower.contains("ocean_plane")
        || lower.contains("waterbody")
        || lower.contains("watermesh")
        // Stage 3.1: ASA ocean surface assets named e.g. `SM_Ocean` / `OceanSurface`
        // match none of the substrings above; recognize a huge, near-flat ocean-named
        // sheet geometrically so `static_index.water_plane_z` finds the true ocean
        // (`-14460.2 cm`) instead of falling back to the `-5000.0 cm` zone plane.
        || (lower.contains("ocean")
            && lower.contains("surface")
            && extent[0] > 100_000.0
            && extent[1] > 100_000.0
            && extent[2] < 1_000.0)
        || (lower.contains("ocean")
            && extent[0] > 100_000.0
            && extent[1] > 100_000.0
            && extent[2] < 100.0);
    let skip_as_volume = is_volume_or_sky_name(&lower);
    let is_hlod = lower.contains("hlod") || lower.contains("impostor");
    let is_underwater_prop = lower.contains("sponge")
        || lower.contains("coral")
        || lower.contains("seaweed")
        || lower.contains("kelp")
        || lower.contains("anemone")
        || lower.contains("barnacle")
        || lower.contains("underwater");
    let is_foliage_name = is_foliage_keyword(&lower);
    let is_rock_name = lower.contains("rock")
        || lower.contains("stone")
        || lower.contains("boulder")
        || lower.contains("cliff")
        || lower.contains("pebble")
        || lower.contains("sand")
        || lower.contains("crag");
    let is_bark_name = lower.contains("trunk")
        || lower.contains("bark")
        || lower.contains("wood")
        || lower.contains("log")
        || lower.contains("driftwood")
        || lower.contains("stump");
    let is_obelisk_name = lower.contains("obelisk") || lower.contains("beacon");
    let has_tangents = mesh_has_valid_tangents(mesh);
    CachedMeshMeta {
        center,
        extent,
        radius,
        near_sections: mesh.sections.clone(),
        mid_sections: None,
        far_sections,
        material_ptrs,
        mesh_name,
        skip_as_volume,
        is_water_plane,
        is_hlod,
        is_underwater_prop,
        is_foliage_name,
        is_rock_name,
        is_bark_name,
        is_obelisk_name,
        has_tangents,
    }
}

/// Returns `true` when `mesh` carries a complete, finite, non-zero per-vertex tangent stream
/// (`dot(T.xyz, T.xyz) > 0.25`) ready for `LiveVertex` / `LiveSkinnedVertex` GPU TBN upload.
#[inline]
pub(super) fn mesh_has_valid_tangents(mesh: &MeshTriangles) -> bool {
    !mesh.positions.is_empty()
        && mesh.tangents.len() == mesh.positions.len()
        && mesh.tangents.iter().all(|t| {
            let len_sq = t[0] * t[0] + t[1] * t[1] + t[2] * t[2];
            len_sq.is_finite() && len_sq > 0.25 && t[3].is_finite()
        })
}

fn resolve_mesh_tangents(mesh: &MeshTriangles) -> std::borrow::Cow<'_, [[f32; 4]]> {
    if mesh_has_valid_tangents(mesh) {
        std::borrow::Cow::Borrowed(&mesh.tangents)
    } else {
        std::borrow::Cow::Owned(compute_mikkt_tangents(
            &mesh.positions,
            &mesh.normals,
            &mesh.uvs,
            &mesh.indices,
        ))
    }
}

pub(super) fn pack_vertices(mesh: &MeshTriangles) -> Vec<LiveVertex> {
    let tangents = resolve_mesh_tangents(mesh);
    mesh.positions
        .iter()
        .zip(&mesh.normals)
        .zip(&mesh.uvs)
        .zip(tangents.iter())
        .map(|(((&pos, &normal), &uv), &tangent)| LiveVertex {
            pos,
            normal,
            uv,
            tangent,
        })
        .collect()
}

pub(super) fn build_cached_ism_batch(
    batch: &InstancedStaticMeshBatchPod,
    parent_rs: [[f32; 3]; 3],
    raw_bytes: &[u8],
    local_center: [f32; 3],
    local_extent: [f32; 3],
    end_cull_distance: f32,
    override_mat0: u64,
) -> CachedIsmBatch {
    let count = raw_bytes.len() / 64;
    let mut rel_rows = Vec::with_capacity(count);
    let mut aabb_soa = AabbSoa::zeroed(count);
    let mut rad_sq = AlignedBuf::zeroed(count);
    let parent_rel: Affine = [
        [parent_rs[0][0], parent_rs[0][1], parent_rs[0][2], 0.0],
        [parent_rs[1][0], parent_rs[1][1], parent_rs[1][2], 0.0],
        [parent_rs[2][0], parent_rs[2][1], parent_rs[2][2], 0.0],
    ];
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut max_rad_sq = 0.0f32;
    let mut written = 0usize;
    for chunk in raw_bytes.chunks_exact(64) {
        let rows = compose_ism(parent_rel, chunk);
        let (wc, we, rad) = world_aabb(rows, local_center, local_extent);
        if !wc[0].is_finite() || !wc[1].is_finite() || !wc[2].is_finite() || !rad.is_finite() {
            continue;
        }
        let r2 = rad * rad;
        aabb_soa.cx[written] = wc[0];
        aabb_soa.cy[written] = wc[1];
        aabb_soa.cz[written] = wc[2];
        aabb_soa.ex[written] = we[0];
        aabb_soa.ey[written] = we[1];
        aabb_soa.ez[written] = we[2];
        rad_sq[written] = r2;
        max_rad_sq = max_rad_sq.max(r2);
        for k in 0..3 {
            bmin[k] = bmin[k].min(wc[k] - we[k]);
            bmax[k] = bmax[k].max(wc[k] + we[k]);
        }
        rel_rows.push(rows);
        written += 1;
    }
    if written < count {
        let mut trimmed = AabbSoa::zeroed(written);
        let mut trimmed_r2 = AlignedBuf::zeroed(written);
        trimmed.cx[..written].copy_from_slice(&aabb_soa.cx[..written]);
        trimmed.cy[..written].copy_from_slice(&aabb_soa.cy[..written]);
        trimmed.cz[..written].copy_from_slice(&aabb_soa.cz[..written]);
        trimmed.ex[..written].copy_from_slice(&aabb_soa.ex[..written]);
        trimmed.ey[..written].copy_from_slice(&aabb_soa.ey[..written]);
        trimmed.ez[..written].copy_from_slice(&aabb_soa.ez[..written]);
        trimmed_r2[..written].copy_from_slice(&rad_sq[..written]);
        aabb_soa = trimmed;
        rad_sq = trimmed_r2;
    }

    let (chunk_aabbs, chunk_max_rad_sq) = if written >= 128 {
        let n_chunks = written.div_ceil(64);
        let mut ca = AabbSoa::zeroed(n_chunks);
        let mut cr = vec![0.0f32; n_chunks];
        for c in 0..n_chunks {
            let start = c * 64;
            let end = (start + 64).min(written);
            let mut cmin = [f32::INFINITY; 3];
            let mut cmax = [f32::NEG_INFINITY; 3];
            let mut cmr2 = 0.0f32;
            for i in start..end {
                cmin[0] = cmin[0].min(aabb_soa.cx[i] - aabb_soa.ex[i]);
                cmin[1] = cmin[1].min(aabb_soa.cy[i] - aabb_soa.ey[i]);
                cmin[2] = cmin[2].min(aabb_soa.cz[i] - aabb_soa.ez[i]);
                cmax[0] = cmax[0].max(aabb_soa.cx[i] + aabb_soa.ex[i]);
                cmax[1] = cmax[1].max(aabb_soa.cy[i] + aabb_soa.ey[i]);
                cmax[2] = cmax[2].max(aabb_soa.cz[i] + aabb_soa.ez[i]);
                cmr2 = cmr2.max(rad_sq[i]);
            }
            ca.cx[c] = 0.5 * (cmin[0] + cmax[0]);
            ca.cy[c] = 0.5 * (cmin[1] + cmax[1]);
            ca.cz[c] = 0.5 * (cmin[2] + cmax[2]);
            ca.ex[c] = 0.5 * (cmax[0] - cmin[0]);
            ca.ey[c] = 0.5 * (cmax[1] - cmin[1]);
            ca.ez[c] = 0.5 * (cmax[2] - cmin[2]);
            cr[c] = cmr2;
        }
        (Some(ca), cr)
    } else {
        (None, Vec::new())
    };

    let batch_center = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmin[k] + bmax[k]))
    } else {
        [0.0; 3]
    };
    let batch_extent = if written > 0 {
        std::array::from_fn(|k| 0.5 * (bmax[k] - bmin[k]))
    } else {
        [0.0; 3]
    };
    CachedIsmBatch {
        static_mesh_ptr: batch.static_mesh_ptr,
        instance_data_ptr: batch.instance_data_ptr,
        instance_count: batch.instance_count,
        origin: batch.transform.translation_xyz,
        parent_rot_scale: parent_rs,
        end_cull_distance,
        batch_center,
        batch_extent,
        max_rad_sq,
        rel_rows,
        rad_sq,
        aabb_soa,
        chunk_aabbs,
        chunk_max_rad_sq,
        override_mat0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_ue_bridge::live_mesh::nanite::{offsets as noff, zigzag_encode, UvRange};

    /// Stage 3B/3C.3: a 15,374-tri rock must select near at 10 m AND at 45 m (the
    /// `UltimateRock_06` proof cliff that turned blocky under the old 25 m switch),
    /// mid (~20%) at 55 m, far (~4%) at 120 m.
    #[test]
    fn distance_lod_tiers_select_near_mid_far_for_high_tri_rock() {
        let tris = 15_374usize;
        let sq = |m: f32| (m * 100.0) * (m * 100.0);
        assert_eq!(
            lod_tier_for_dist_sq(sq(10.0), tris, true, true),
            LodTier::Near
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(45.0), tris, true, true),
            LodTier::Near,
            "Stage 3C.3: close cliff at 45 m must stay full-detail near (was blocky at 25 m switch)"
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(54.0), tris, true, true),
            LodTier::Near
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(55.0), tris, true, true),
            LodTier::Mid
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(100.0), tris, true, true),
            LodTier::Mid
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(119.0), tris, true, true),
            LodTier::Mid
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(120.0), tris, true, true),
            LodTier::Far
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(200.0), tris, true, true),
            LodTier::Far
        );
        assert_eq!(MID_LOD_DIST_CM, 5_500.0);
        assert_eq!(FAR_LOD_DIST_CM, 12_000.0);
        // Legacy far-only high-tri meshes keep the proven 95 m threshold.
        assert_eq!(
            lod_tier_for_dist_sq(sq(40.0), tris, false, true),
            LodTier::Near
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(100.0), tris, false, true),
            LodTier::Far
        );
        // Mid-only high-tri meshes use mid beyond 55 m at every farther distance.
        assert_eq!(
            lod_tier_for_dist_sq(sq(100.0), tris, true, false),
            LodTier::Mid
        );
        // Low-tri meshes never engage mid tiers.
        assert_eq!(
            lod_tier_for_dist_sq(sq(40.0), 800, true, true),
            LodTier::Near
        );
        assert_eq!(
            lod_tier_for_dist_sq(sq(100.0), 800, true, true),
            LodTier::Far
        );
    }

    fn synthetic_grid_mesh(n: usize) -> MeshTriangles {
        let mut positions = Vec::with_capacity(n * n);
        let mut normals = Vec::with_capacity(n * n);
        let mut uvs = Vec::with_capacity(n * n);
        for iy in 0..n {
            for ix in 0..n {
                positions.push([ix as f32 * 10.0, iy as f32 * 10.0, 0.0]);
                normals.push([0.0, 0.0, 1.0]);
                uvs.push([ix as f32 / n as f32, iy as f32 / n as f32]);
            }
        }
        let mut indices = Vec::new();
        for iy in 0..n - 1 {
            for ix in 0..n - 1 {
                let a = (iy * n + ix) as u32;
                let b = a + 1;
                let c = a + n as u32;
                let d = c + 1;
                indices.extend_from_slice(&[a, b, c, b, d, c]);
            }
        }
        let tris = (indices.len() / 3) as u32;
        MeshTriangles {
            positions,
            normals,
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; n * n],
            uvs,
            indices,
            sections: vec![MeshSection {
                material_index: 0,
                first_index: 0,
                num_triangles: tris,
            }],
            render_data_ptr: 0,
            lod_index: 0,
        }
    }

    /// Stage 3B: synthesized distance LODs for a high-tri rock land in the target
    /// triangle bands (mid <= 25%, far <= 8% of near) with valid sections/tangents.
    #[test]
    fn synthesize_distance_lods_for_rock_meet_triangle_bands() {
        let near = synthetic_grid_mesh(60);
        let near_tris = near.indices.len() / 3;
        assert!(near_tris > HIGH_TRI_LOD_MIN_TRIS);
        let (mid, far) = synthesize_distance_lods("SM_UltimateRock_06", &near, None);
        let mid = mid.expect("high-tri rock must synthesize a mid tier");
        let far = far.expect("high-tri rock must synthesize a far tier");
        let mid_tris = mid.indices.len() / 3;
        let far_tris = far.indices.len() / 3;
        assert!(
            mid_tris > 0 && (mid_tris as f32) <= (near_tris as f32) * 0.25,
            "mid tris {mid_tris} must be <= 25% of near {near_tris}"
        );
        assert!(
            far_tris > 0 && (far_tris as f32) <= (near_tris as f32) * 0.08,
            "far tris {far_tris} must be <= 8% of near {near_tris}"
        );
        assert!(far_tris < mid_tris, "far tier must be strictly smaller than mid");
        assert!(!mid.sections.is_empty() && !far.sections.is_empty());
        assert_eq!(mid.tangents.len(), mid.positions.len());
        assert_eq!(far.tangents.len(), far.positions.len());
        // Effective drawn-triangle reduction at 100 m vs near.
        let reduction_pct = 100.0 * (1.0 - far_tris as f32 / near_tris as f32);
        assert!(reduction_pct >= 92.0, "far reduction {reduction_pct}%");
        // Thin foliage is never synthesized.
        let (m2, f2) = synthesize_distance_lods("SM_PalmTree_Fronds", &near, None);
        assert!(m2.is_none() && f2.is_none(), "foliage must keep its single LOD");
        // Low-tri meshes are untouched.
        let small = synthetic_grid_mesh(10);
        let (m3, f3) = synthesize_distance_lods("SM_UltimateRock_06", &small, None);
        assert!(m3.is_none() && f3.is_none());
    }
    use ark_ue_bridge::{SliceMemory, TransformPod};

    struct TestBitWriter {
        bytes: Vec<u8>,
        bit_pos: usize,
    }

    impl TestBitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bit_pos: 0,
            }
        }

        fn write_bits(&mut self, val: u32, count: u32) {
            for b in 0..count {
                let byte_idx = self.bit_pos >> 3;
                let bit_idx = self.bit_pos & 7;
                if byte_idx >= self.bytes.len() {
                    self.bytes.push(0);
                }
                if ((val >> b) & 1) != 0 {
                    self.bytes[byte_idx] |= 1u8 << bit_idx;
                }
                self.bit_pos += 1;
            }
        }

        fn write_zigzag(&mut self, val: i32, count: u32) {
            self.write_bits(zigzag_encode(val), count);
        }

        fn finish_aligned4(mut self) -> Vec<u8> {
            while self.bytes.len() % 4 != 0 {
                self.bytes.push(0);
            }
            self.bytes
        }
    }

    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let mant = bits & 0x007F_FFFF;
        if exp == 0 {
            return sign;
        }
        let new_exp = exp - 127 + 15;
        if new_exp <= 0 {
            return sign;
        }
        if new_exp >= 31 {
            return sign | 0x7C00;
        }
        sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
    }

    /// Builds a minimal valid UE 5.8.3 Nanite page (with `FFixupChunk` header) for cache_mesh tests.
    fn build_test_nanite_page(
        clusters: &[(Vec<[u32; 3]>, Vec<[u32; 3]>, u32, f32, u32)],
    ) -> Vec<u8> {
        let n = clusters.len();
        let cluster_hdrs_off = noff::FPAGE_DISK_HEADER_SIZE;
        let raw_f4_off = cluster_hdrs_off + n * noff::FCLUSTER_DISK_HEADER_SIZE;
        let decode_info_off = raw_f4_off + n * noff::FPACKED_CLUSTER_SIZE;
        let decode_info_len = n * noff::FUV_RANGE_SIZE;
        let strip_off = decode_info_off + decode_info_len;
        let streams_start = strip_off + n * 16;

        let mut disk = vec![0u8; streams_start];
        let uv_r = UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 8,
            num_bits: [8, 8],
        };
        for c in 0..n {
            let off = decode_info_off + c * noff::FUV_RANGE_SIZE;
            disk[off + 8..off + 12].copy_from_slice(&uv_r.gap_start[0].to_le_bytes());
            disk[off + 12..off + 16].copy_from_slice(&uv_r.gap_start[1].to_le_bytes());
            disk[off + 24..off + 28].copy_from_slice(&uv_r.precision.to_le_bytes());
            let pb = u32::from(uv_r.num_bits[0]) | (u32::from(uv_r.num_bits[1]) << 8);
            disk[off + 28..off + 32].copy_from_slice(&pb.to_le_bytes());
        }

        for (c, (qpos, tris, mat_enc, lod_err, flags)) in clusters.iter().enumerate() {
            let pos_off = disk.len() as u32;
            let mut pw = TestBitWriter::new();
            for q in qpos {
                pw.write_bits(q[0], 8);
                pw.write_bits(q[1], 8);
                pw.write_bits(q[2], 8);
            }
            disk.extend_from_slice(&pw.finish_aligned4());

            let idx_off = disk.len() as u32;
            let mut iw = TestBitWriter::new();
            for t in tris {
                iw.write_bits(t[0], 5);
                iw.write_zigzag(t[1] as i32 - t[0] as i32, 5);
                iw.write_zigzag(t[2] as i32 - t[0] as i32, 5);
            }
            disk.extend_from_slice(&iw.finish_aligned4());

            let attr_off = disk.len() as u32;
            let mut aw = TestBitWriter::new();
            for _ in 0..qpos.len() {
                aw.write_bits(128, 8);
                aw.write_bits(128, 8);
            }
            disk.extend_from_slice(&aw.finish_aligned4());

            let ch = cluster_hdrs_off + c * noff::FCLUSTER_DISK_HEADER_SIZE;
            disk[ch..ch + 4].copy_from_slice(&idx_off.to_le_bytes());
            disk[ch + 0x18..ch + 0x1C].copy_from_slice(&pos_off.to_le_bytes());
            disk[ch + 0x1C..ch + 0x20].copy_from_slice(&attr_off.to_le_bytes());

            let pos_prec_field = (2 - noff::NANITE_MIN_POSITION_PRECISION + 1) as u32;
            let w7 = (4 & 0x7)
                | ((pos_prec_field & 0x3F) << 3)
                | (8 << 9)
                | (8 << 14)
                | (8 << 19);
            let w12 = u32::from(f32_to_f16(*lod_err)) | (u32::from(f32_to_f16(1.0)) << 16);
            let w13 = (*flags & 0xFFFF) | (1 << 18);
            let words: [u32; 16] = [
                qpos.len() as u32,
                tris.len() as u32,
                0,
                (c as u32) << 16,
                0,
                0,
                0,
                w7,
                0,
                0,
                0,
                100.0f32.to_bits(),
                w12,
                w13,
                0,
                *mat_enc,
            ];
            for stripe in 0..4 {
                let base = raw_f4_off + (stripe * n + c) * 16;
                for lane in 0..4 {
                    disk[base + lane * 4..base + lane * 4 + 4]
                        .copy_from_slice(&words[stripe * 4 + lane].to_le_bytes());
                }
            }
        }

        disk[0..4].copy_from_slice(&(n as u32).to_le_bytes());
        disk[4..8].copy_from_slice(&((n * 4) as u32).to_le_bytes());
        disk[8..12].copy_from_slice(&1u32.to_le_bytes());
        disk[16..20].copy_from_slice(&(decode_info_off as u32).to_le_bytes());
        disk[20..24].copy_from_slice(&(strip_off as u32).to_le_bytes());
        disk[24..28].copy_from_slice(&(streams_start as u32).to_le_bytes());

        let mut out = vec![0u8; 24];
        out[0..2].copy_from_slice(&noff::NANITE_FIXUP_MAGIC.to_le_bytes());
        out[6..8].copy_from_slice(&(n as u16).to_le_bytes());
        out.extend_from_slice(&disk);
        out
    }

    /// Writes a minimal 1-triangle classic fallback `FStaticMeshLODResources` into `buf` at `lod_addr`.
    fn write_fallback_lod(
        buf: &mut [u8],
        base: u64,
        render_data: u64,
        lod_slot_arr: u64,
        lod: u64,
        pos_storage: u64,
        pos_data: u64,
        idx_data: u64,
    ) {
        let mut write = |addr: u64, data: &[u8]| {
            let off = (addr - base) as usize;
            buf[off..off + data.len()].copy_from_slice(data);
        };
        // FStaticMeshRenderData::LODResources TArray at +0x00 (1 LOD)
        write(render_data, &lod_slot_arr.to_le_bytes());
        write(render_data + 8, &1i32.to_le_bytes());
        write(render_data + 12, &1i32.to_le_bytes());
        write(lod_slot_arr, &lod.to_le_bytes());

        // 3 vertices (1 fallback triangle)
        let verts: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]];
        for (i, v) in verts.iter().enumerate() {
            for k in 0..3 {
                write(pos_data + (i * 12 + k * 4) as u64, &v[k].to_le_bytes());
            }
        }
        let idxs: [u16; 3] = [0, 1, 2];
        for (i, &ix) in idxs.iter().enumerate() {
            write(idx_data + (i * 2) as u64, &ix.to_le_bytes());
        }

        // TStaticMeshVertexData storage (+0x10 = data ptr, +0x18 = count)
        write(pos_storage + 0x10, &pos_data.to_le_bytes());
        write(pos_storage + 0x18, &3i32.to_le_bytes());

        // FStaticMeshLODResources fields
        write(lod + 0x178, &pos_storage.to_le_bytes());
        write(lod + 0x180, &pos_data.to_le_bytes());
        write(lod + 0x188, &12i32.to_le_bytes());
        write(lod + 0x18C, &3i32.to_le_bytes());
        write(lod + 0x1F8, &idx_data.to_le_bytes());
        write(lod + 0x200, &6i32.to_le_bytes());
        write(lod + 0x214, &[0u8]); // 16-bit indices
    }

    #[test]
    fn nanite_over_fallback_selection_preserves_material_slots_and_respects_opt_out() {
        const BASE: u64 = 0x50_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x200;
        const LOD_ARR: u64 = BASE + 0x280;
        const LOD0: u64 = BASE + 0x300;
        const POS_STOR: u64 = BASE + 0x600;
        const POS_DATA: u64 = BASE + 0x640;
        const IDX_DATA: u64 = BASE + 0x6A0;
        const NANITE_RES: u64 = BASE + 0x800;
        const PAGE_STATES: u64 = BASE + 0xA00;
        const ROOT_DATA: u64 = BASE + 0xC00;

        let mut buf = vec![0u8; 0x4000];
        write_fallback_lod(
            &mut buf,
            BASE,
            RENDER_DATA,
            LOD_ARR,
            LOD0,
            POS_STOR,
            POS_DATA,
            IDX_DATA,
        );
        let mut write = |addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            buf[off..off + data.len()].copy_from_slice(data);
        };

        write(MESH + noff::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
        write(
            RENDER_DATA + noff::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );

        // Multi-material Nanite palm tree (4 fine leaf tris across slot 0 bark + slot 1 fronds,
        // plus 2 coarse tris at lod_error=2.5 for far LOD).
        let mat_bark_and_fronds = (1u32 << 6) | (2u32 << 18) | (2u32 << 25);
        let page = build_test_nanite_page(&[
            (
                vec![
                    [0, 0, 0],
                    [20, 0, 0],
                    [40, 0, 0],
                    [0, 20, 20],
                    [20, 20, 40],
                    [0, 40, 60],
                ],
                vec![[0, 1, 3], [1, 4, 3], [1, 2, 4], [3, 4, 5]],
                mat_bark_and_fronds,
                0.0,
                noff::NANITE_CLUSTER_FLAG_FULL_LEAF,
            ),
            (
                vec![[0, 0, 0], [40, 0, 0], [20, 20, 40], [0, 40, 60]],
                vec![[0, 1, 2], [0, 2, 3]],
                0,
                2.5,
                0,
            ),
        ]);
        let page_len = page.len() as u32;
        write(ROOT_DATA, &page);
        write(NANITE_RES + noff::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_ROOT_DATA + 8, &page_len.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_ROOT_DATA + 12, &page_len.to_le_bytes());
        write(
            NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write(NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 8, &1u32.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 12, &1u32.to_le_bytes());
        write(PAGE_STATES, &0u32.to_le_bytes());
        write(PAGE_STATES + 4, &page_len.to_le_bytes());
        write(PAGE_STATES + 8, &(page_len - 24).to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_NUM_ROOT_PAGES, &1u32.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_POSITION_PRECISION, &2i32.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_NORMAL_PRECISION, &0i32.to_le_bytes());

        let mem = SliceMemory::new(BASE, &buf);
        let counters = NaniteDecodeCounters::default();

        // 1. Default mode prefers richer 4-tri Nanite mesh over 1-tri fallback LOD and preserves both material slots!
        let res = resolve_static_mesh_lods(
            &mem,
            0,
            MESH,
            "SM_PalmTree_01",
            NaniteDecodeMode::PreferRicher,
            &counters,
        )
        .unwrap();
        assert!(res.used_nanite);
        assert_eq!(res.near_mesh.indices.len() / 3, 4);
        assert_eq!(res.near_mesh.sections.len(), 2);
        assert_eq!(res.near_mesh.sections[0].material_index, 0);
        assert_eq!(res.near_mesh.sections[0].num_triangles, 2);
        assert_eq!(res.near_mesh.sections[1].material_index, 1);
        assert_eq!(res.near_mesh.sections[1].num_triangles, 2);
        // Coarser 2-tri Nanite LOD (2/4 = 50% >= 25%) accepted cleanly as far_mesh!
        assert_eq!(res.far_mesh.as_ref().unwrap().indices.len() / 3, 2);
        let snap = counters.snapshot();
        assert_eq!(snap.nanite_meshes_decoded, 1);
        assert_eq!(snap.nanite_clusters_decoded, 1);
        assert_eq!(snap.nanite_tris_decoded, 4);
        assert_eq!(snap.nanite_fallback_count, 0);

        // 2. ASA_NANITE_DECODE=0 opt-out falls back cleanly to 1-tri LODResources and increments fallback counter.
        let opt_out = resolve_static_mesh_lods(
            &mem,
            0,
            MESH,
            "SM_PalmTree_01",
            NaniteDecodeMode::Disabled,
            &counters,
        )
        .unwrap();
        assert!(!opt_out.used_nanite);
        assert_eq!(opt_out.near_mesh.indices.len() / 3, 1);
        assert_eq!(counters.snapshot().nanite_fallback_count, 1);
    }

    #[test]
    fn iostore_nanite_leaf_fallback_upgrades_coarse_root_and_evicted_root_before_lod0() {
        use ark_ue_bridge::live_mesh::iostore_bulk::{
            format as iofmt, CompressedBlockEntry, IoChunkId, IoChunkType, OffsetAndLength,
        };

        const BASE: u64 = 0x60_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x200;
        const LOD_ARR: u64 = BASE + 0x280;
        const LOD0: u64 = BASE + 0x300;
        const POS_STOR: u64 = BASE + 0x600;
        const POS_DATA: u64 = BASE + 0x640;
        const IDX_DATA: u64 = BASE + 0x6A0;
        const NANITE_RES: u64 = BASE + 0x800;
        const PAGE_STATES: u64 = BASE + 0xA00;
        const ROOT_DATA: u64 = BASE + 0xC00;

        // Coarse root page (2 tris, ROOT_LEAF only) vs full leaf page stored in IoStore (4 tris, FULL_LEAF).
        let root_page = build_test_nanite_page(&[(
            vec![[0, 0, 0], [40, 0, 0], [20, 20, 40], [0, 40, 60]],
            vec![[0, 1, 2], [0, 2, 3]],
            0,
            2.5,
            noff::NANITE_CLUSTER_FLAG_ROOT_LEAF,
        )]);
        let leaf_page = build_test_nanite_page(&[(
            vec![
                [0, 0, 0],
                [20, 0, 0],
                [40, 0, 0],
                [0, 20, 20],
                [20, 20, 40],
                [0, 40, 60],
            ],
            vec![[0, 1, 3], [1, 4, 3], [1, 2, 4], [3, 4, 5]],
            0,
            0.0,
            noff::NANITE_CLUSTER_FLAG_FULL_LEAF,
        )]);

        // Pack the streamable leaf page into an in-memory UE 5.8.3 .utoc/.ucas container!
        let chunk_id = IoChunkId::new(0xDEAD_BEEF_CAFE_0001, 0, IoChunkType::BulkData);
        let leaf_bulk_offset: u32 = 128;
        let mut chunk_payload = vec![0u8; leaf_bulk_offset as usize];
        chunk_payload.extend_from_slice(&leaf_page);
        let blk = CompressedBlockEntry {
            offset: 0,
            compressed_size: chunk_payload.len() as u32,
            uncompressed_size: chunk_payload.len() as u32,
            compression_method_index: 0,
        };
        let mut utoc = vec![0u8; iofmt::UTOC_HEADER_SIZE];
        utoc[0..16].copy_from_slice(&iofmt::UTOC_MAGIC);
        utoc[0x10] = iofmt::UTOC_VERSION_V8;
        utoc[0x14..0x18].copy_from_slice(&(iofmt::UTOC_HEADER_SIZE as u32).to_le_bytes());
        utoc[0x18..0x1C].copy_from_slice(&1u32.to_le_bytes());
        utoc[0x1C..0x20].copy_from_slice(&1u32.to_le_bytes());
        utoc[0x20..0x24]
            .copy_from_slice(&(iofmt::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
        utoc[0x28..0x2C]
            .copy_from_slice(&(iofmt::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
        utoc[0x2C..0x30].copy_from_slice(&iofmt::DEFAULT_COMPRESSION_BLOCK_SIZE.to_le_bytes());
        utoc[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
        utoc[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());
        utoc.extend_from_slice(&chunk_id.raw);
        utoc.extend_from_slice(
            &OffsetAndLength {
                offset: 0,
                length: chunk_payload.len() as u64,
            }
            .encode(),
        );
        utoc.extend_from_slice(&blk.encode());

        let mut iostore = IoStoreBulkReader::default();
        iostore
            .mount_memory_container("rock_leaf_test", &utoc, chunk_payload.clone())
            .expect("mount synthetic rock container");

        // Build UltimateRock_06 in memory with coarse RootData in RAM and StreamablePages Data==0 (GPU-only)!
        let mut buf = vec![0u8; 0x5000];
        write_fallback_lod(
            &mut buf,
            BASE,
            RENDER_DATA,
            LOD_ARR,
            LOD0,
            POS_STOR,
            POS_DATA,
            IDX_DATA,
        );
        let write = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };
        write(&mut buf, MESH + noff::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
        write(
            &mut buf,
            RENDER_DATA + noff::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );

        let root_len = root_page.len() as u32;
        let leaf_len = leaf_page.len() as u32;
        write(&mut buf, ROOT_DATA, &root_page);
        write(&mut buf, NANITE_RES + noff::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_ROOT_DATA + 8, &root_len.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_ROOT_DATA + 12, &root_len.to_le_bytes());

        // StreamablePages FByteBulkData (+0x10): Data == 0 (evicted), BulkDataSize, BulkDataOffset = 0, ChunkId
        let sb_addr = NANITE_RES + noff::FRESOURCES_STREAMABLE_PAGES;
        write(&mut buf, sb_addr + noff::FBULKDATA_SIZE_5B, &(chunk_payload.len() as u64).to_le_bytes()[..5]);
        write(&mut buf, sb_addr + noff::FBULKDATA_OFFSET_5B, &0u64.to_le_bytes()[..5]);
        write(&mut buf, sb_addr + noff::FBULKDATA_FLAGS, &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes());
        write(&mut buf, sb_addr + iofmt::FBULKDATA_CHUNK_ID, &chunk_id.raw);

        // PageStreamingStates: [0] = root page, [1] = streaming leaf page in IoStore
        write(&mut buf, NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES, &PAGE_STATES.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 8, &2u32.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 12, &2u32.to_le_bytes());
        write(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write(&mut buf, PAGE_STATES + 4, &root_len.to_le_bytes());
        write(&mut buf, PAGE_STATES + 8, &(root_len - 24).to_le_bytes());
        let st1 = PAGE_STATES + noff::FPAGE_STREAMING_STATE_STRIDE as u64;
        write(&mut buf, st1, &leaf_bulk_offset.to_le_bytes());
        write(&mut buf, st1 + 4, &leaf_len.to_le_bytes());
        write(&mut buf, st1 + 8, &(leaf_len - 24).to_le_bytes());

        write(&mut buf, NANITE_RES + noff::FRESOURCES_NUM_ROOT_PAGES, &1u32.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_POSITION_PRECISION, &2i32.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_NORMAL_PRECISION, &0i32.to_le_bytes());

        // Case 1: Coarse root in RAM (2 tris) + StreamablePages evicted -> IoStore upgrades to 4-tri leaf!
        let mem1 = SliceMemory::new(BASE, &buf);
        let counters = NaniteDecodeCounters::default();
        let res1 = resolve_static_mesh_lods_with_iostore(
            &mem1,
            0,
            MESH,
            "UltimateRock_06",
            NaniteDecodeMode::PreferRicher,
            &counters,
            &mut iostore,
        )
        .expect("resolve UltimateRock_06 with IoStore leaf upgrade");
        assert!(res1.used_nanite);
        assert_eq!(res1.near_mesh.indices.len() / 3, 4);
        let snap1 = counters.snapshot();
        assert_eq!(snap1.nanite_meshes_decoded, 1);
        assert_eq!(snap1.nanite_streamable_pages_decoded, 1);
        assert_eq!(snap1.nanite_fallback_count, 0);

        // Case 2: CPU RootData ALSO evicted (Data==0, Num==0) so RAM-only returns None ->
        // IoStore decodes full 4-tri leaf cluster before ever dropping to 1-tri LODResources!
        write(&mut buf, NANITE_RES + noff::FRESOURCES_ROOT_DATA, &0u64.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_ROOT_DATA + 8, &0u32.to_le_bytes());
        write(&mut buf, NANITE_RES + noff::FRESOURCES_ROOT_DATA + 12, &0u32.to_le_bytes());
        let mem2 = SliceMemory::new(BASE, &buf);
        let res2 = resolve_static_mesh_lods_with_iostore(
            &mem2,
            0,
            MESH,
            "UltimateRock_04",
            NaniteDecodeMode::PreferRicher,
            &counters,
            &mut iostore,
        )
        .expect("resolve UltimateRock_04 with evicted RootData via IoStore");
        assert!(res2.used_nanite);
        assert_eq!(res2.near_mesh.indices.len() / 3, 4);
        let snap2 = counters.snapshot();
        assert_eq!(snap2.nanite_meshes_decoded, 2);
        assert_eq!(snap2.nanite_streamable_pages_decoded, 2);
        assert_eq!(snap2.nanite_fallback_count, 0);
    }

    #[test]
    fn avoids_destructive_far_lod_on_palms_cliffs_and_nanite_meshes() {
        assert!(should_avoid_destructive_far_lod("SM_PalmTree_Tall", false, 35_000));
        assert!(should_avoid_destructive_far_lod("SM_Beach_Cliff_A", false, 40_000));
        assert!(should_avoid_destructive_far_lod("SM_Boulder_Large", false, 25_000));
        assert!(should_avoid_destructive_far_lod("SM_GenericProp", true, 50_000));
        assert!(should_avoid_destructive_far_lod("SM_GenericProp", false, 8_000));
        assert!(!should_avoid_destructive_far_lod("SM_MetalWall_Giant", false, 30_000));
    }

    #[test]
    fn extract_landscape_weightmap_and_clutter_generates_beach_pebbles_fallback() {
        let mut positions = Vec::with_capacity(25);
        let mut normals = Vec::with_capacity(25);
        let mut uvs = Vec::with_capacity(25);
        for y in 0..5 {
            for x in 0..5 {
                positions.push([x as f32 * 500.0, y as f32 * 500.0, 200.0]);
                normals.push([0.0, 0.0, 1.0]);
                uvs.push([x as f32 / 4.0, y as f32 / 4.0]);
            }
        }
        let lmesh = LandscapeMeshData {
            positions,
            normals,
            uvs,
            indices: vec![0, 1, 5, 1, 6, 5],
            min_local: [0.0, 0.0, 200.0],
            max_local: [2000.0, 2000.0, 200.0],
        };
        let tile = LandscapeTilePod {
            component_ptr: 0x10_0000,
            heightmap_texture_ptr: 0,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, 0.0],
                scale_xyz: [1.0, 1.0, 1.0],
            },
            weightmap_scale_bias: [1.0, 1.0, 0.0, 0.0],
            heightmap_scale_bias: [1.0, 1.0, 0.0, 0.0],
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 4,
            subsection_size_quads: 4,
            num_subsections: 1,
            _pad0: 1,
        };
        let empty_mem = SliceMemory::new(0x1000, &[0u8; 64]);
        let res = extract_landscape_weightmap_and_clutter(&empty_mem, 0, &tile, &lmesh, 0.0)
            .expect("fallback elevation/slope weightmap + clutter");
        assert!(res.weightmap.used_fallback_weights);
        let clutter = res.clutter.expect("clutter batch generated on dry sand beach");
        assert!(
            !clutter.instances.is_empty(),
            "flat 200 cm dry-sand beach tile must generate deterministic beach clutter"
        );
    }

    #[test]
    fn pack_vertices_and_parity_audit_record_real_tangents_with_zero_e008_missing_tangents() {
        use crate::live::cache_tex::CachedMaterialInfo;
        use ark_material_bridge::OrmChannelSwizzle;
        use ark_render_lint::rules::lint_audit;
        use ark_ue_bridge::live_mesh::material_vt::{OrmChannelLayout, ShadingModelKind};
        use ark_ue_bridge::live_mesh::BlendModeKind;
        use ark_ue_bridge::StaticMeshInstancePod;

        let mesh = MeshTriangles {
            positions: vec![[0.0, 0.0, 10.0], [0.0, 10.0, 10.0], [0.0, 0.0, 0.0]],
            normals: vec![[-1.0, 0.0, 0.0]; 3],
            tangents: vec![[0.0, 1.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            indices: vec![0, 1, 2],
            sections: vec![MeshSection {
                material_index: 0,
                first_index: 0,
                num_triangles: 1,
            }],
            render_data_ptr: 0x1000,
            lod_index: 0,
        };
        let packed = pack_vertices(&mesh);
        assert_eq!(packed.len(), 3);
        assert_eq!(std::mem::size_of::<LiveVertex>(), 48);
        assert_eq!(std::mem::size_of::<LiveSkinnedVertex>(), 80);
        for v in &packed {
            assert_eq!(v.tangent, [0.0, 1.0, 0.0, 1.0]);
        }

        let meta = build_mesh_meta(&mesh, None, "SM_NormalMapped_Rock".into(), vec![0x9000]);
        assert!(meta.has_tangents, "CachedMeshMeta must record has_tangents = true");

        // Verify ark-render-lint sees has_tangents == true and emits ZERO E008 missing_vertex_tangents!
        let mut state = LiveState::new(1280, 720, false, Default::default());
        state.static_meshes.insert(0x8000, Some(meta));
        state.materials.insert(
            0x9000,
            CachedMaterialInfo {
                blend_mode: BlendModeKind::Opaque,
                two_sided: false,
                opacity_mask_clip: 0.333,
                base_color: Some([0.5, 0.4, 0.3, 1.0]),
                albedo_texture_ptr: 0xA000,
                has_gpu_texture: true,
                skip_material: false,
                is_foliage: false,
                is_obelisk: false,
                shading_model: ShadingModelKind::DefaultLit,
                normal_texture_ptr: 0xA001,
                normal_vt_layer: None,
                orm_texture_ptr: 0xA002,
                orm_vt_layer: None,
                orm_layout: OrmChannelLayout::Orm,
                emissive_texture_ptr: 0,
                subsurface_texture_ptr: 0,
                has_normal_texture: true,
                has_orm_texture: true,
                has_emissive_texture: false,
                albedo_dims: [128, 128],
                albedo_is_vt: false,
                color_tint: None,
                foliage_tint: None,
                subsurface_color: None,
                emissive_color: None,
                roughness: 0.75,
                metallic: 0.0,
                ao: 1.0,
                subsurface: 0.0,
                emissive_intensity: 0.0,
                normal_strength: 1.0,
                universal_slot: 1,
                universal_flags: 0,
                orm_swizzle: OrmChannelSwizzle::default(),
                gpu_material_bind_key: 0x9000,
            },
        );
        state.statics.push(StaticMeshInstancePod {
            component_ptr: 0x7000,
            static_mesh_ptr: 0x8000,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, 0.0],
                scale_xyz: [1.0, 1.0, 1.0],
            },
            bounds_scale: 1.0,
            visibility_id: 0,
            visible: 1,
            hidden_in_game: 0,
            _pad: [0; 6],
        });
        let empty_mem = SliceMemory::new(0, &[]);
        let audit = state.build_parity_audit_with_reader(&empty_mem);
        assert_eq!(audit.meshes.len(), 1);
        assert!(audit.meshes[0].uses_normal_map);
        assert!(audit.meshes[0].has_tangents);
        let lint = lint_audit(&audit);
        let missing_tan: Vec<_> = lint
            .diagnostics
            .iter()
            .filter(|d| d.code == "E008" && d.slug == "missing_vertex_tangents")
            .collect();
        assert!(
            missing_tan.is_empty(),
            "normal-mapped mesh with real 48 B LiveVertex tangents must emit 0 E008 missing_vertex_tangents errors, got: {missing_tan:?}"
        );
    }

    #[test]
    fn ocean_surface_sheet_classified_as_water_plane() {
        // Stage 3.1: a huge near-flat ocean sheet whose name matches none of the legacy
        // substrings must still classify as a water plane (so its `-14460.2 cm` surface
        // feeds `resolve_water_plane_z`); small ocean-named rocks must not.
        let sheet = MeshTriangles {
            positions: vec![
                [-200_000.0, -200_000.0, 0.0],
                [200_000.0, -200_000.0, 0.0],
                [200_000.0, 200_000.0, 10.0],
                [-200_000.0, 200_000.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; 4],
            uvs: vec![[0.0, 0.0]; 4],
            indices: vec![0, 1, 2],
            sections: vec![MeshSection {
                material_index: 0,
                first_index: 0,
                num_triangles: 1,
            }],
            render_data_ptr: 0x1000,
            lod_index: 0,
        };
        let meta = build_mesh_meta(&sheet, None, "SM_Ocean".into(), vec![0x9000]);
        assert!(meta.is_water_plane, "huge flat SM_Ocean sheet must be a water plane");

        let rock = MeshTriangles {
            positions: vec![[0.0, 0.0, 0.0], [50.0, 0.0, 0.0], [0.0, 50.0, 40.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
            sections: vec![MeshSection {
                material_index: 0,
                first_index: 0,
                num_triangles: 1,
            }],
            render_data_ptr: 0x1000,
            lod_index: 0,
        };
        let meta = build_mesh_meta(&rock, None, "SM_OceanRock_01".into(), vec![0x9000]);
        assert!(!meta.is_water_plane, "small ocean-named rock must not be a water plane");
    }

    #[test]
    fn adaptive_nanite_lod_error_and_vram_budget_prevent_8gb_gpu_oom() {
        use ark_ue_bridge::live_mesh::nanite::NaniteBounds;

        // 1. Small mesh (<= 28k tris) keeps full leaf detail (target_lod_error = 0.0), while a
        //    500k-tri Megascans cliff computes a crisp positive initial LOD error target.
        let make_meta = |input_tris: u32, radius_cm: f32| NaniteResourcesMeta {
            render_data_ptr: 0x1000,
            resources_ptr: 0x2000,
            root_data_ptr: 0x3000,
            root_data_len: 1024,
            streamable_pages_ptr: 0,
            streamable_pages_data_ptr: 0,
            streamable_pages_size: 0,
            streamable_pages_flags: 0,
            hierarchy_nodes_ptr: 0,
            hierarchy_nodes_num: 0,
            hierarchy_root_offsets_ptr: 0,
            hierarchy_root_offsets_num: 0,
            page_streaming_states_ptr: 0x4000,
            page_streaming_states_num: 1,
            page_dependencies_ptr: 0,
            page_dependencies_num: 0,
            page_range_lookup_ptr: 0,
            page_range_lookup_num: 0,
            mesh_bounds: NaniteBounds {
                origin: [0.0; 3],
                box_extent: [radius_cm; 3],
                sphere_radius: radius_cm,
            },
            num_root_pages: 1,
            position_precision: 2,
            normal_precision: 8,
            tangent_precision: 0,
            num_input_triangles: input_tris,
            num_clusters: 100,
            num_input_vertices: input_tris,
            num_input_meshes: 1,
            num_input_texcoords: 1,
            resource_flags: 0,
            voxel_materials_mask: 0,
            runtime_resource_id: 1,
            hierarchy_offset: 0,
            root_page_index: 0,
            num_resident_clusters: 100,
            persistent_hash: 0,
        };
        assert_eq!(
            adaptive_nanite_near_error(Some(&make_meta(12_000, 150.0)), NANITE_NEAR_TRI_BUDGET),
            0.0
        );
        let cliff_err =
            adaptive_nanite_near_error(Some(&make_meta(500_000, 600.0)), NANITE_NEAR_TRI_BUDGET);
        assert!(
            cliff_err > 1.0 && cliff_err <= 16.0,
            "500k-tri cliff must start at a positive adaptive LOD error (got {cliff_err})"
        );

        // 2. NaniteVramBudget enforces the hard cap, tightens near triangle budget below 25%
        //    headroom, disables optional far-LOD caching under pressure, and fails closed at cap.
        let budget = NaniteVramBudget::new(4 * 1024 * 1024); // 4 MiB test budget
        assert_eq!(budget.near_tri_budget(), Some(NANITE_NEAR_TRI_BUDGET));
        assert!(budget.allow_far_lod());

        assert!(budget.try_reserve(3_200_000)); // ~23.7% remaining -> tightened budget!
        assert_eq!(budget.near_tri_budget(), Some(NANITE_NEAR_TIGHT_TRI_BUDGET));
        assert!(!budget.allow_far_lod());

        assert!(!budget.try_reserve(1_500_000)); // exceeds 4 MiB cap -> rejected without mutating!
        assert_eq!(budget.used_bytes(), 3_200_000);

        assert!(budget.try_reserve(800_000)); // only ~194 KiB left (< 256 KiB floor) -> exhausted!
        assert_eq!(budget.near_tri_budget(), None);

        budget.release(800_000);
        assert_eq!(budget.used_bytes(), 3_200_000);
        budget.reset();
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.budget_bytes(), 4 * 1024 * 1024);

        // 3. Budget-fitting ladder climbs from coarse/fine tiers and fails closed to fallback LOD
        //    once total Nanite VRAM is exhausted.
        const BASE: u64 = 0x70_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x200;
        const LOD_ARR: u64 = BASE + 0x280;
        const LOD0: u64 = BASE + 0x300;
        const POS_STOR: u64 = BASE + 0x600;
        const POS_DATA: u64 = BASE + 0x640;
        const IDX_DATA: u64 = BASE + 0x6A0;
        const NANITE_RES: u64 = BASE + 0x800;
        const PAGE_STATES: u64 = BASE + 0xA00;
        const ROOT_DATA: u64 = BASE + 0xC00;

        let mut buf = vec![0u8; 0x4000];
        write_fallback_lod(
            &mut buf, BASE, RENDER_DATA, LOD_ARR, LOD0, POS_STOR, POS_DATA, IDX_DATA,
        );
        let mut write = |addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            buf[off..off + data.len()].copy_from_slice(data);
        };
        write(MESH + noff::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
        write(
            RENDER_DATA + noff::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        let page = build_test_nanite_page(&[
            (
                vec![[0, 0, 0], [20, 0, 0], [40, 0, 0], [0, 20, 20], [20, 20, 40], [0, 40, 60]],
                vec![[0, 1, 3], [1, 4, 3], [1, 2, 4], [3, 4, 5]],
                0,
                0.0,
                noff::NANITE_CLUSTER_FLAG_FULL_LEAF,
            ),
            (
                vec![[0, 0, 0], [40, 0, 0], [20, 20, 40], [0, 40, 60]],
                vec![[0, 1, 2], [0, 2, 3]],
                0,
                2.5,
                0,
            ),
        ]);
        let page_len = page.len() as u32;
        write(ROOT_DATA, &page);
        write(NANITE_RES + noff::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_ROOT_DATA + 8, &page_len.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_ROOT_DATA + 12, &page_len.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES, &PAGE_STATES.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 8, &1u32.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 12, &1u32.to_le_bytes());
        write(PAGE_STATES, &0u32.to_le_bytes());
        write(PAGE_STATES + 4, &page_len.to_le_bytes());
        write(PAGE_STATES + 8, &(page_len - 24).to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_NUM_ROOT_PAGES, &1u32.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_POSITION_PRECISION, &2i32.to_le_bytes());
        write(NANITE_RES + noff::FRESOURCES_NORMAL_PRECISION, &0i32.to_le_bytes());

        let mem = SliceMemory::new(BASE, &buf);
        let counters = NaniteDecodeCounters::default();
        // Zero VRAM budget -> cleanly skips Nanite decode and falls back to 1-tri LODResources!
        let zero_budget = NaniteVramBudget::new(0);
        let fb = resolve_static_mesh_lods_with_decoder(
            &mem,
            0,
            MESH,
            "SM_Cliff_Huge",
            NaniteDecodeMode::PreferRicher,
            &counters,
            &zero_budget,
            |_, _, _, _, _| None,
        )
        .expect("exhausted Nanite VRAM budget must fail closed to LODResources fallback");
        assert!(!fb.used_nanite);
        assert_eq!(fb.near_mesh.indices.len() / 3, 1);
        assert_eq!(counters.snapshot().nanite_fallback_count, 1);

        // Tight budget that fits ONLY the 2-tri coarse cut (4 verts*48 + 6 idx*4 = 216 B) and NOT
        // the 4-tri fine cut (6 verts*48 + 12 idx*4 = 336 B) -> ladder climbs to lod_error=2.5!
        let tight_budget = NaniteVramBudget::new(256);
        let coarse = resolve_static_mesh_lods_with_decoder(
            &mem,
            0,
            MESH,
            "SM_Cliff_Tight",
            NaniteDecodeMode::PreferRicher,
            &counters,
            &tight_budget,
            |_, _, _, _, _| None,
        )
        .expect("tight Nanite VRAM budget must climb error ladder to coarse 2-tri cut");
        assert!(coarse.used_nanite);
        assert_eq!(coarse.near_mesh.indices.len() / 3, 2);
    }

    #[test]
    fn budgeted_328_nanite_meshes_fit_within_512mib_vram_with_zero_fallbacks() {
        assert!(
            NANITE_NEAR_TRI_BUDGET <= 16_384,
            "near Nanite budget must be <= 16,384 tris (got {NANITE_NEAR_TRI_BUDGET})"
        );
        assert!(
            NANITE_NEAR_TIGHT_TRI_BUDGET <= 6_144,
            "tight Nanite budget must be <= 6,144 tris (got {NANITE_NEAR_TIGHT_TRI_BUDGET})"
        );
        assert!(
            NANITE_FAR_TRI_BUDGET <= 3_072,
            "far Nanite budget must be <= 3,072 tris (got {NANITE_FAR_TRI_BUDGET})"
        );

        // Simulate 328 unique Island Nanite meshes (UltimateRock_06, UltimateRock_04,
        // SM_MediumRock_01, BigPalm_SM, etc.) where each mesh decodes at the active per-mesh
        // near/tight + far triangle ceiling (~0.75 verts/tri × 48 B + 3 idx × 4 B = 48 B/tri).
        let cap_bytes = DEFAULT_NANITE_VRAM_BUDGET_MB * 1024 * 1024;
        let budget = NaniteVramBudget::new(cap_bytes);
        let mut decoded_count = 0usize;
        let mut total_near_tris = 0usize;
        for i in 0..328usize {
            let near_tris = if budget.remaining_bytes().saturating_mul(4) < budget.budget_bytes() {
                NANITE_NEAR_TIGHT_TRI_BUDGET
            } else {
                NANITE_NEAR_TRI_BUDGET
            };
            let far_tris = NANITE_FAR_TRI_BUDGET;
            let near_verts = (near_tris * 3) / 4;
            let far_verts = (far_tris * 3) / 4;
            let mesh_bytes = mesh_gpu_vram_bytes(near_verts, near_tris * 3)
                .saturating_add(mesh_gpu_vram_bytes(far_verts, far_tris * 3));
            assert!(
                budget.try_reserve(mesh_bytes),
                "mesh #{i} ({near_tris} near tris, {mesh_bytes} B) exhausted 512 MiB budget early at {} B",
                budget.used_bytes()
            );
            decoded_count += 1;
            total_near_tris += near_tris;
        }
        assert_eq!(decoded_count, 328, "all 328/328 Nanite meshes must fit with zero fallbacks");
        assert!(
            budget.used_bytes() <= cap_bytes,
            "total VRAM {} B must stay <= {} B",
            budget.used_bytes(),
            cap_bytes
        );
        assert!(
            total_near_tris <= 5_400_000,
            "total scene near tris ({total_near_tris}) must be far below old 12.1M blowup"
        );
    }

    #[test]
    fn nanite_audit_meta_classifies_iostore_decoded_meshes_as_leaf_pages_not_root_only() {
        let mesh_ptr_iostore = 0x0000_7777_0000_1001u64;
        let mesh_ptr_root_only = 0x0000_7777_0000_1002u64;
        let mesh_ptr_single_root = 0x0000_7777_0000_1003u64;

        let make_hdr = |total_pages: u32, root_pages: u32, cpu_stream_ptr: u64| -> NaniteResourcesMeta {
            NaniteResourcesMeta {
                render_data_ptr: 0x08_0000,
                resources_ptr: 0x09_0000,
                root_data_ptr: 0x10_0000,
                root_data_len: 4096,
                streamable_pages_ptr: 0x09_0048,
                streamable_pages_data_ptr: cpu_stream_ptr,
                streamable_pages_size: if cpu_stream_ptr != 0 { 65536 } else { 0 },
                streamable_pages_flags: 0,
                hierarchy_nodes_ptr: 0,
                hierarchy_nodes_num: 0,
                hierarchy_root_offsets_ptr: 0,
                hierarchy_root_offsets_num: 0,
                page_streaming_states_ptr: 0x20_0000,
                page_streaming_states_num: total_pages,
                page_dependencies_ptr: 0,
                page_dependencies_num: 0,
                page_range_lookup_ptr: 0,
                page_range_lookup_num: 0,
                mesh_bounds: ark_ue_bridge::live_mesh::nanite::NaniteBounds {
                    origin: [0.0; 3],
                    box_extent: [100.0; 3],
                    sphere_radius: 173.2,
                },
                num_root_pages: root_pages,
                position_precision: 2,
                normal_precision: 0,
                tangent_precision: 0,
                num_input_triangles: 120_000,
                num_clusters: 960,
                num_input_vertices: 80_000,
                num_input_meshes: 1,
                num_input_texcoords: 1,
                resource_flags: 0,
                voxel_materials_mask: 0,
                runtime_resource_id: 1,
                hierarchy_offset: 0,
                root_page_index: 0,
                num_resident_clusters: 96,
                persistent_hash: 0xABCD_1234,
            }
        };

        // 1. IoStore-decoded mesh: CPU StreamablePages.Data == 0, but streamable_pages_decoded == 3 -> NaniteLeafPages!
        record_nanite_mesh_audit_meta(
            mesh_ptr_iostore,
            NaniteMeshAuditMeta {
                used_nanite: true,
                root_pages_decoded: 1,
                streamable_pages_decoded: 3,
                clusters_decoded: 96,
                tris_decoded: 12_288,
                fallback_reason: None,
            },
        );
        let hdr_iostore = make_hdr(12, 1, 0);
        let (src_io, reason_io) = classify_nanite_mesh_audit_source(
            lookup_nanite_mesh_audit_meta(mesh_ptr_iostore),
            &hdr_iostore,
            12_288,
            328,
        );
        assert_eq!(
            src_io,
            MeshGeometrySource::NaniteLeafPages,
            "IoStore-decoded streaming pages must report NaniteLeafPages even when CPU StreamablePages.Data == 0"
        );
        assert!(reason_io.is_none());

        // 2. Truly root-only mesh: 12 total pages, 0 streaming pages decoded -> NaniteRootOnly!
        record_nanite_mesh_audit_meta(
            mesh_ptr_root_only,
            NaniteMeshAuditMeta {
                used_nanite: true,
                root_pages_decoded: 1,
                streamable_pages_decoded: 0,
                clusters_decoded: 16,
                tris_decoded: 1_800,
                fallback_reason: None,
            },
        );
        let (src_root, _) = classify_nanite_mesh_audit_source(
            lookup_nanite_mesh_audit_meta(mesh_ptr_root_only),
            &hdr_iostore,
            1_800,
            328,
        );
        assert_eq!(src_root, MeshGeometrySource::NaniteRootOnly);

        // 3. Complete single-page root mesh (total_pages == root_pages == 1) -> NaniteLeafPages!
        record_nanite_mesh_audit_meta(
            mesh_ptr_single_root,
            NaniteMeshAuditMeta {
                used_nanite: true,
                root_pages_decoded: 1,
                streamable_pages_decoded: 0,
                clusters_decoded: 24,
                tris_decoded: 2_400,
                fallback_reason: None,
            },
        );
        let hdr_single = make_hdr(1, 1, 0);
        let (src_single, reason_single) = classify_nanite_mesh_audit_source(
            lookup_nanite_mesh_audit_meta(mesh_ptr_single_root),
            &hdr_single,
            2_400,
            328,
        );
        assert_eq!(src_single, MeshGeometrySource::NaniteLeafPages);
        assert!(reason_single.is_none());

        // 4. Stage 3C.3: failed budgeted decode records its exact
        // `NaniteFallbackReason` Display token; classify must surface it verbatim
        // instead of the generic "fell back to classic LODResources" string.
        let exact = NaniteFallbackReason::NoResidentPages {
            root_data_len: 0,
            streamable_pages_data_ptr: 0,
            streamable_pages_size: 0,
            streamable_pages_flags: 0,
            page_streaming_states_num: 12,
            num_root_pages: 1,
            runtime_resource_id: 7,
            root_page_index: 0,
            resource_flags: 0,
        }
        .to_string();
        let (src_fb, reason_fb) = classify_nanite_mesh_audit_source(
            Some(NaniteMeshAuditMeta {
                used_nanite: false,
                root_pages_decoded: 0,
                streamable_pages_decoded: 0,
                clusters_decoded: 0,
                tris_decoded: 0,
                fallback_reason: Some(exact.clone()),
            }),
            &hdr_iostore,
            12_288,
            328,
        );
        assert_eq!(src_fb, MeshGeometrySource::Lod0Fallback);
        assert_eq!(reason_fb.as_deref(), Some(exact.as_str()));
        assert!(exact.starts_with("no_root_data_or_streamable_pages:"));
    }

    #[test]
    fn decode_nanite_within_budget_rejects_over_tri_budget_even_with_spare_vram() {
        let make_decoded = |tris: usize| -> DecodedNaniteMesh {
            DecodedNaniteMesh {
                positions: vec![[0.0; 3]; tris + 2],
                normals: vec![[0.0, 0.0, 1.0]; tris + 2],
                tangents: vec![[1.0, 0.0, 0.0, 1.0]; tris + 2],
                uv0: vec![[0.0; 2]; tris + 2],
                uv1: None,
                indices: vec![0u32; tris * 3],
                sections: Vec::new(),
                source_cluster_count: (tris / 64).max(1),
                selected_cluster_count: (tris / 64).max(1),
                root_pages_decoded: 1,
                streamable_pages_decoded: 2,
                min_lod_error: 0.5,
                max_lod_error: 1.0,
            }
        };
        let empty_mem = SliceMemory::new(0x10_0000, &[0u8; 64]);

        // Even with 512 MiB free VRAM, a decoder that ignores tri_budget and returns 119k tris
        // must be rejected cleanly instead of blowing up GPU time to 63.5 ms!
        let (rejected, _) = decode_nanite_within_budget(
            &empty_mem,
            0,
            0,
            true,
            0.5,
            16_384,
            512 * 1024 * 1024,
            NANITE_NEAR_ERROR_LADDER,
            false,
            &mut |_, _, _, _, _| Some(make_decoded(119_000)),
        );
        assert!(
            rejected.is_none(),
            "decode_nanite_within_budget must strictly reject meshes exceeding tri_budget"
        );

        // When the decoder honors tri_budget (14,000 <= 16,384), it is accepted immediately on attempt 1!
        let mut calls = 0usize;
        let (accepted_opt, used_io) = decode_nanite_within_budget(
            &empty_mem,
            0,
            0,
            true,
            0.5,
            16_384,
            512 * 1024 * 1024,
            NANITE_NEAR_ERROR_LADDER,
            false,
            &mut |_, _, _, _, cap| {
                calls += 1;
                Some(make_decoded(cap.min(14_000)))
            },
        );
        let accepted = accepted_opt.expect("budget-compliant cut must be accepted");
        assert!(used_io);
        assert_eq!(calls, 1);
        assert_eq!(accepted.indices.len() / 3, 14_000);
    }
}
