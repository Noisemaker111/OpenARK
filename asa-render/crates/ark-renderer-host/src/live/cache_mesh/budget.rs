//! Nanite VRAM budget, adaptive LOD error, decode mode/counters, and Nanite audit metadata.

use super::*;

/// Strict per-mesh triangle budget for crisp near-camera Nanite cuts (`16_384` tris: foreground
/// cliffs/hero palms stay crisp while all 328+ Nanite meshes fit the `<= 3.7 GiB` total-VRAM floor;
/// the tight budget below engages once < 25% headroom remains).
pub(crate) const NANITE_NEAR_TRI_BUDGET: usize = 16_384;

/// Tightened per-mesh near triangle budget once `< 25%` of total Nanite VRAM headroom remains.
pub(crate) const NANITE_NEAR_TIGHT_TRI_BUDGET: usize = 6_144;

/// Strict per-mesh triangle budget for distant (`> 95 m`) Nanite far-LOD cuts.
pub(crate) const NANITE_FAR_TRI_BUDGET: usize = 3_072;

/// Nanite far-LOD target error used when decoding a secondary distant (`> 95 m`) Nanite cut.
pub(crate) const NANITE_FAR_LOD_TARGET_ERROR: f32 = 3.0;

/// Default total GPU VRAM cap for decoded Nanite meshes (`512 MiB`, overridable via
/// `ASA_NANITE_VRAM_MB`) so 310 live meshes coexist cleanly alongside UE5 on an 8 GB RTX 3070.
pub(crate) const DEFAULT_NANITE_VRAM_BUDGET_MB: u64 = 512;

/// Minimum remaining Nanite VRAM headroom (`256 KiB`) required before attempting another Nanite
/// decode (below this floor, meshes fail closed to classic `LODResources`).
pub(crate) const NANITE_MIN_HEADROOM_BYTES: u64 = 256 * 1024;

/// Conservative estimated GPU bytes per Nanite triangle (`48 B LiveVertex * ~1.75 + 12 B indices`).
pub(crate) const NANITE_EST_BYTES_PER_TRI: u64 = 96;

/// Ascending LOD error ladder walked when an initial Nanite decode exceeds the per-mesh triangle
/// or remaining VRAM budget.
pub(crate) const NANITE_NEAR_ERROR_LADDER: &[f32] = &[0.5, 1.5, 4.0, 10.0, 24.0, 64.0];

/// Ascending LOD error ladder for distant (`> 95 m`) Nanite far-LOD cuts.
pub(crate) const NANITE_FAR_ERROR_LADDER: &[f32] = &[3.0, 8.0, 20.0, 48.0];

/// Exact GPU vertex + index buffer byte footprint for one uploaded static/Nanite mesh.
#[inline]
pub(crate) fn mesh_gpu_vram_bytes(vert_count: usize, index_count: usize) -> u64 {
    (vert_count as u64)
        .saturating_mul(std::mem::size_of::<LiveVertex>() as u64)
        .saturating_add((index_count as u64).saturating_mul(std::mem::size_of::<u32>() as u64))
}

/// Parses `ASA_NANITE_VRAM_MB` into a byte budget (default `512 MiB`, clamped `0..=4096 MiB`).
pub(crate) fn parse_nanite_vram_budget_bytes() -> u64 {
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
            match self
                .used_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed)
            {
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
            match self
                .used_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed)
            {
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

pub(crate) fn global_nanite_vram_budget() -> &'static NaniteVramBudget {
    static BUDGET: OnceLock<NaniteVramBudget> = OnceLock::new();
    BUDGET.get_or_init(|| NaniteVramBudget::new(parse_nanite_vram_budget_bytes()))
}

/// Computes a crisp adaptive initial Nanite `target_lod_error` from `Nanite::FResources`
/// metadata and the active per-mesh triangle budget so huge 500k-tri Megascans assets jump
/// straight to a ~28k-tri hierarchy cut without decoding hundreds of thousands of leaf triangles.
#[allow(dead_code)]
#[inline]
pub(crate) fn adaptive_nanite_near_error(meta: Option<&NaniteResourcesMeta>, tri_budget: usize) -> f32 {
    let Some(m) = meta else {
        return 0.0;
    };
    let input_tris = m.num_input_triangles as usize;
    if input_tris == 0 || input_tris <= tri_budget {
        return 0.0;
    }
    let ratio = (input_tris as f32 / tri_budget.max(1) as f32).sqrt();
    let radius_cm = if m.mesh_bounds.sphere_radius.is_finite() && m.mesh_bounds.sphere_radius > 1.0 {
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
            nanite_streamable_pages_decoded: self.nanite_streamable_pages_decoded.load(Ordering::Relaxed),
        }
    }
}

pub(crate) static NANITE_DECODE_COUNTERS: NaniteDecodeCounters = NaniteDecodeCounters {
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

pub(crate) fn nanite_decode_mode() -> NaniteDecodeMode {
    static MODE: OnceLock<NaniteDecodeMode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("ASA_NANITE_DECODE").ok().as_deref() {
        Some(v) if v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") => {
            NaniteDecodeMode::Disabled
        }
        Some(v) if v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("force") || v.eq_ignore_ascii_case("true") => {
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

pub(crate) static NANITE_MESH_AUDIT_META: OnceLock<Mutex<HashMap<u64, NaniteMeshAuditMeta>>> = OnceLock::new();

pub(crate) fn nanite_mesh_audit_meta_map() -> &'static Mutex<HashMap<u64, NaniteMeshAuditMeta>> {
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
