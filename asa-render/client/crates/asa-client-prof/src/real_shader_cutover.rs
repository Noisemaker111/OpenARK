//! Opt-in live ASA real-shader Vulkan 1.3 pass-by-pass cutover coordinator (`ASA_REAL_SHADER_CUTOVER=1`).
//!
//! Wires `ark_vk_pipeline.dll` (`'ARKV'` v1 C-ABI from `crates/ark-vk-pipeline/src/live_bridge.rs`)
//! and zero-copy D3D12 -> Vulkan resource import + timeline synchronization
//! (`ark_swapchain_interop::d3d12_resource_import`) into `asa-client-prof` while guaranteeing:
//! - Default OFF with zero overhead (zero DLL loads, zero hooks, zero handle exports).
//! - Fail-closed routing to native D3D12 on missing DLL, ABI mismatch, unknown PSO, unsupported
//!   shader stage/feature, missing/unverified `E010` receipt, LUID mismatch, or runtime error.
//! - Lazy shared-handle export ONLY for D3D12 resources referenced by passes eligible for Vulkan
//!   execution (`ShadowVerify` / `PixelExactCutover`), with deterministic `0` leaked NT handles
//!   on reset and `detach()`.
//! - Unmodified native UE5 Slate (`DirectBackbufferBeforeSlate`) is never intercepted or replaced.

#[cfg(windows)]
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Write;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use ark_swapchain_interop::d3d12_resource_import::{
    BufferUsageFlags, D3d12ResourceFormat, ImportedResourceEntry, ImportedResourceKind,
    ImportedResourceTable, PassSyncDirection, PassSyncToken, PassTimelineClock, ResourceTableStats,
    SharedD3d12BufferDesc, SharedD3d12TextureDesc, TextureDimension, TextureUsageFlags,
    max_mip_levels,
};
use ark_swapchain_interop::{AdapterLuid, OwnedWin32Handle, SharedHandleKind};

use crate::crash_guard::{self, CrashPhase};
use crate::d3d12_capture::container::sha256_bytes;
use crate::d3d12_capture::resources::{
    MAX_TRACKED_RESOURCES, PassFilter, ResourceDescRecord, ResourceDimension, RootBindKind,
};
use crate::d3d12_capture::{DrawOpKind, PsoKind, format_dxgi_token};
use crate::metrics::json_escape;
use crate::visibility::{
    GpuCullReason, GpuOpKind, GpuPassCategory, GpuPassVisCuller, GpuVisDecision, GpuWorkProbe,
    VisMask, classify_gpu_pass_category,
};

// =============================================================================
// 1. Environment Flags & Configuration (Default OFF, Zero Overhead)
// =============================================================================

/// Opt-in environment flag enabling live real-shader Vulkan 1.3 pass cutover (strictly `"1"`).
pub const ENV_REAL_SHADER_CUTOVER: &str = "ASA_REAL_SHADER_CUTOVER";
/// Optional explicit path to `ark_vk_pipeline.dll` (defaults to sibling of `asa_client_prof.dll`).
pub const ENV_VK_PIPELINE_DLL: &str = "ASA_VK_PIPELINE_DLL";
/// Optional JSON receipt output file path flushed on frame updates and `detach()`.
pub const ENV_REAL_SHADER_RECEIPTS_OUT: &str = "ASA_REAL_SHADER_RECEIPTS_OUT";
/// Optional Vulkan pipeline cache directory forwarded into `ArkVkPipelineConfigC`.
pub const ENV_VK_PIPELINE_CACHE_DIR: &str = "ASA_VK_PIPELINE_CACHE_DIR";
/// Optional Vulkan ICD JSON path forwarded into `ArkVkPipelineConfigC`.
pub const ENV_VK_ICD_PATH: &str = "ASA_VK_ICD_PATH";
/// Optional toggle for GPU device creation inside `ark_vk_pipeline.dll` (`"0"` = routing-only).
pub const ENV_REAL_SHADER_ENABLE_GPU: &str = "ASA_REAL_SHADER_ENABLE_GPU";
/// Optional toggle for `spirv-val` validation inside `ark_vk_pipeline.dll` (default `"1"`).
pub const ENV_REAL_SHADER_VALIDATE_SPIRV: &str = "ASA_REAL_SHADER_VALIDATE_SPIRV";
/// Optional comma-separated case-insensitive pass filter (`ASA_REAL_SHADER_PASS_FILTER`).
pub const ENV_REAL_SHADER_PASS_FILTER: &str = "ASA_REAL_SHADER_PASS_FILTER";
/// Opt-in flag enabling live Vulkan 1.3 `ShadowVerify` pass execution after world settles (default OFF).
pub const ENV_REAL_SHADER_SHADOW_MODE: &str = "ASA_REAL_SHADER_SHADOW_MODE";
/// Optional per-frame cap on `ShadowVerify` Vulkan pass executions (default `8`, max `64`).
pub const ENV_REAL_SHADER_MAX_SHADOW_PASSES: &str = "ASA_REAL_SHADER_MAX_SHADOW_PASSES";
/// Optional consecutive `world_active` Present frames required before auto-promoting shadow passes (default `30`).
pub const ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES: &str = "ASA_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES";
/// Opt-in safe `D3D12_HEAP_FLAG_SHARED` promotion for DEFAULT-heap committed resources and
/// heaps (strictly `"1"`; honored only while real-shader cutover is active, with fail-safe
/// retry using the original flags so no allocation can fail from promotion alone).
pub const ENV_REAL_SHADER_PROMOTE_SHARED_HEAPS: &str = "ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS";
/// Optional output directory for same-frame ShadowVerify Vulkan pass PNGs
/// (`shadow_<seq>_vulkan.png`); read by both this host and `ark_vk_pipeline.dll` from env.
pub const ENV_REAL_SHADER_SHADOW_OUT: &str = "ASA_REAL_SHADER_SHADOW_OUT";
/// Opt-in flag enabling the unified `[!CanSee] -> Zero Work` GPU pass/draw culler
/// (`ASA_REAL_SHADER_VIS_CULL=1` strictly; default OFF keeps Phase 2 1:1 parity
/// runs untouched with zero overhead, and never disables visible features).
pub const ENV_REAL_SHADER_VIS_CULL: &str = "ASA_REAL_SHADER_VIS_CULL";
/// Optional single-pass binary-isolation allowlist (`ASA_REAL_SHADER_PASS_ALLOWLIST`):
/// `seq=0`, `seq=0..4`, `seq=2,5,10`, `pso=ab12cd`, `class=post_process,sky`
/// (clauses ANDed, `;`-separated; unset/empty allows all eligible passes).
pub const ENV_REAL_SHADER_PASS_ALLOWLIST: &str = "ASA_REAL_SHADER_PASS_ALLOWLIST";
/// Minimum free local VRAM (MiB) required before live bridge work; below it passes
/// fail closed to `NativeOnly(low_vram_headroom)` before any submit (default `512`).
pub const ENV_REAL_SHADER_MIN_VRAM_MB: &str = "ASA_REAL_SHADER_MIN_VRAM_MB";
/// Explicit crash-breadcrumb output path (mirrors `crate::crash_guard`).
pub const ENV_CRASH_BREADCRUMB_PATH: &str = crate::crash_guard::ENV_CRASH_BREADCRUMB_PATH;
/// Default minimum free-VRAM headroom in MiB (`ASA_REAL_SHADER_MIN_VRAM_MB` unset).
pub const DEFAULT_MIN_VRAM_MB: u32 = crate::crash_guard::DEFAULT_MIN_VRAM_MB;

/// Pure DXGI VRAM headroom policy: `true` when `budget_mb - usage_mb >= min_headroom_mb`.
/// Re-exported from `crate::crash_guard` for callers of the cutover coordinator.
pub use crate::crash_guard::check_vram_headroom;

/// Default sibling DLL file name loaded dynamically via `'ARKV'` C-ABI.
pub const DEFAULT_VK_PIPELINE_DLL_NAME: &str = "ark_vk_pipeline.dll";
/// Default per-frame cap on opt-in live `ShadowVerify` Vulkan executions.
pub const DEFAULT_MAX_SHADOW_PASSES_PER_FRAME: u32 = 8;
/// Hard safety upper bound on per-frame `ShadowVerify` executions.
pub const MAX_SHADOW_PASSES_HARD_CAP: u32 = 64;
/// Default consecutive `world_active` frames before live `ShadowVerify` auto-promotion begins.
pub const DEFAULT_SHADOW_MIN_WORLD_FRAMES: u64 = 30;
/// Floor for lazy Vulkan PSO compile attempts per frame during live
/// `ShadowVerify` (see [`shadow_compile_budget`]).
const MAX_SHADOW_COMPILE_ATTEMPTS_PER_FRAME: u32 = 8;

/// Per-frame lazy PSO compile budget for live `ShadowVerify`: at least the
/// historical floor, but never below the configured per-frame execution cap
/// (Phase 2 · Track 3e) — a `seq=0..60` rung cannot execute 61 passes in its
/// opening frame if only 8 first-encounter PSOs may compile there. Still
/// bounded by [`MAX_SHADOW_PASSES_HARD_CAP`] and the VRAM guard, so the
/// Zero-TDR fail-closed discipline is unchanged.
pub fn shadow_compile_budget(max_shadow_passes_per_frame: u32) -> u32 {
    max_shadow_passes_per_frame
        .max(MAX_SHADOW_COMPILE_ATTEMPTS_PER_FRAME)
        .min(MAX_SHADOW_PASSES_HARD_CAP)
}
/// Maximum retained Vulkan-executed (`ShadowVerify` / `PixelExactCutover`) receipts in memory.
const MAX_RETAINED_VULKAN_RECEIPTS: usize = 2048;
/// Maximum retained `NativeOnly` receipts in memory (never evicts Vulkan receipts).
const MAX_RETAINED_NATIVE_RECEIPTS: usize = 2048;
/// Present-frame interval between periodic `pass_receipts.json` flushes (always flushes on first dirty frame & detach).
const RECEIPT_FLUSH_FRAME_INTERVAL: u64 = 30;
/// Idle frames before an imported D3D12 resource handle is lazily evicted.
const DEFAULT_STALE_EVICT_FRAMES: u64 = 300;
/// Maximum push constant bytes forwarded across `'ARKV'` C-ABI (from shared `abi.rs`).
const MAX_PUSH_CONST_LEN: usize = ARK_VK_MAX_PUSH_CONST_LEN;
/// Top of the copied-resource id space. Regular imported resources use the
/// D3D12 resource pointer as `resource_id`; copied upload-heap CBV snapshots
/// use `COPY_RESOURCE_ID_BASE + fnv1a(ptr, offset)` so they can never collide
/// with a heap pointer, and are evicted (never kept) after one submit.
const COPY_RESOURCE_ID_BASE: u64 = 0xC000_0000_0000_0000;
/// Max bytes of one copied root-buffer range (one CBV register range is
/// <= 64 KiB by D3D12 spec; mirrors the bridge `initial_data` gate).
const MAX_COPIED_ROOT_BUFFER_BYTES: u64 = 64 * 1024;

/// FNV-1a 64 over `(ptr, byte_offset)` — stable copied-snapshot resource id
/// (offset included so distinct slices of one ring buffer stay distinct).
pub fn copied_resource_id(ptr: usize, byte_offset: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in (ptr as u64).to_le_bytes().into_iter().chain(byte_offset.to_le_bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    COPY_RESOURCE_ID_BASE | (h & 0x3FFF_FFFF_FFFF_FFFF)
}

// Vulkan `VkPipelineStageFlags` raw bit values (`ash::vk::PipelineStageFlags` is `#[repr(transparent)] u32`).
const VK_PIPELINE_STAGE_COMPUTE_SHADER: u32 = 0x0000_0800;
const VK_PIPELINE_STAGE_ALL_GRAPHICS: u32 = 0x0000_8000;
const VK_PIPELINE_STAGE_ALL_COMMANDS: u32 = 0x0001_0000;

/// Host-side hardening fallback reasons with no spare `'ARKV'` ABI discriminant
/// (`ark-vk-pipeline` ABI is frozen for this track): recorded verbatim as the
/// receipt `fallback_reason` string and counted in telemetry, with
/// `decision == NativeOnly` and zero Vulkan submits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardeningFallbackReason {
    /// DXGI free local VRAM below `ASA_REAL_SHADER_MIN_VRAM_MB` — fail closed
    /// before any `ark_vk_pipeline_submit_pass` / shadow compile / export.
    LowVramHeadroom,
    /// Pass sequence/PSO/class outside `ASA_REAL_SHADER_PASS_ALLOWLIST`.
    PassAllowlistFiltered,
}

impl HardeningFallbackReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LowVramHeadroom => "low_vram_headroom",
            Self::PassAllowlistFiltered => "pass_allowlist_filtered",
        }
    }
}

/// Snake-case class token for a pass category (`class=post_process,sky` matching).
pub const fn pass_class_name(category: GpuPassCategory) -> &'static str {
    match category {
        GpuPassCategory::Primary => "primary",
        GpuPassCategory::ShadowCaster => "shadow_caster",
        GpuPassCategory::SlateUi => "slate_ui",
        GpuPassCategory::PostProcess => "post_process",
        GpuPassCategory::Sky => "sky",
        GpuPassCategory::Water => "water",
        GpuPassCategory::Lumen => "lumen",
        GpuPassCategory::Nanite => "nanite",
        GpuPassCategory::Compute => "compute",
        GpuPassCategory::Clear => "clear",
        GpuPassCategory::Unknown => "unknown",
    }
}

fn normalize_class_token(token: &str) -> String {
    token
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| *c != '_' && *c != '-' && *c != ' ')
        .collect()
}

/// Single-pass binary-isolation allowlist (`ASA_REAL_SHADER_PASS_ALLOWLIST`).
///
/// Grammar (clauses ANDed; `;` separates clauses, a single clause may also be the
/// whole spec):
/// - unset/empty = all eligible passes (existing behavior)
/// - `seq=0`, `seq=0..4` (inclusive range), `seq=2,5,10` (list; ranges may mix)
/// - `pso=ab12cd` (case-insensitive PSO-hash prefix; multiple comma-separated ok)
/// - `class=post_process,sky` (pass-class tokens, `_`/`-` insensitive)
///
/// Bare numeric specs (`"0..4"`, `"2,5"`) are treated as `seq=` clauses. A malformed
/// spec parses to a never-matching allowlist (fail closed, never "allow all").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassAllowlist {
    seq_ranges: Vec<(u64, u64)>,
    pso_prefixes: Vec<String>,
    classes: Vec<String>,
    present: bool,
    valid: bool,
    raw: String,
}

impl PassAllowlist {
    /// Parses an optional allowlist spec (`None`/empty = allow all).
    pub fn parse(spec: Option<&str>) -> Self {
        let raw = spec.unwrap_or("").trim().to_owned();
        if raw.is_empty() {
            return Self {
                valid: true,
                raw,
                present: false,
                ..Self::default()
            };
        }
        let mut out = Self {
            present: true,
            valid: true,
            raw: raw.clone(),
            ..Self::default()
        };
        // Split into keyed clauses at `seq=`/`pso=`/`class=` boundaries so values
        // containing commas (`seq=2,5,10`, `class=post_process,sky`) survive, while
        // `seq=0,pso=ab12` and `seq=0..4;class=sky` also parse as two clauses.
        let lower = raw.to_ascii_lowercase();
        let mut starts: Vec<usize> = Vec::new();
        let mut i = 0usize;
        while i < lower.len() {
            if lower[i..].starts_with("seq=")
                || lower[i..].starts_with("pso=")
                || lower[i..].starts_with("class=")
            {
                starts.push(i);
                i += 4;
            } else {
                i += 1;
            }
        }
        let mut clauses: Vec<String> = Vec::new();
        if starts.is_empty() {
            clauses.push(raw.clone());
        } else {
            // Any leading text before the first key (e.g. a bare seq spec) is a clause.
            let lead = raw[..starts[0]].trim().trim_matches(|c| c == ';' || c == ',');
            if !lead.is_empty() {
                clauses.push(lead.to_owned());
            }
            for (idx, &start) in starts.iter().enumerate() {
                let end = starts.get(idx + 1).copied().unwrap_or(raw.len());
                clauses.push(
                    raw[start..end]
                        .trim()
                        .trim_end_matches(|c| c == ';' || c == ',')
                        .trim()
                        .to_owned(),
                );
            }
        }
        for clause in clauses.iter().filter(|c| !c.trim().is_empty()) {
            let (key, value) = match clause.split_once('=') {
                Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_owned()),
                None => ("seq".to_owned(), clause.trim().to_owned()),
            };
            match key.as_str() {
                "seq" => {
                    if value.is_empty() {
                        out.valid = false;
                        continue;
                    }
                    for tok in value.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                        if let Some((a, b)) = tok.split_once("..") {
                            match (a.trim().parse::<u64>(), b.trim().parse::<u64>()) {
                                (Ok(lo), Ok(hi)) if lo <= hi => out.seq_ranges.push((lo, hi)),
                                _ => out.valid = false,
                            }
                        } else if let Ok(n) = tok.parse::<u64>() {
                            out.seq_ranges.push((n, n));
                        } else {
                            out.valid = false;
                        }
                    }
                }
                "pso" => {
                    for tok in value.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                        out.pso_prefixes.push(tok.to_ascii_lowercase());
                    }
                    if out.pso_prefixes.is_empty() {
                        out.valid = false;
                    }
                }
                "class" => {
                    for tok in value
                        .split(|c| c == ',' || c == ';')
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                    {
                        out.classes.push(normalize_class_token(tok));
                    }
                    if out.classes.is_empty() {
                        out.valid = false;
                    }
                }
                _ => out.valid = false,
            }
        }
        if clauses.iter().all(|c| c.trim().is_empty()) {
            out.valid = false;
        }
        out
    }

    /// Parses the spec from an env-getter (used by `RealShaderCutoverConfig::from_env_fn`).
    pub fn from_env_fn<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::parse(get(ENV_REAL_SHADER_PASS_ALLOWLIST).as_deref())
    }

    /// Raw spec text (`""` when unset/allow-all).
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// `true` when the spec was present but malformed (matches nothing, fail closed).
    pub fn is_valid(&self) -> bool {
        self.valid
    }

    /// `true` when unset/empty (existing behavior: all eligible passes).
    pub fn allows_all(&self) -> bool {
        !self.present
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.allows_all()
    }

    /// Strict matcher: every clause type present must match (AND across clause
    /// types, OR within a type). `pass_class` is a `pass_class_name` token.
    pub fn matches(&self, pass_seq: u64, pso_hash: &str, pass_class: &str) -> bool {
        if self.allows_all() {
            return true;
        }
        if !self.valid {
            return false;
        }
        if !self.seq_ranges.is_empty()
            && !self
                .seq_ranges
                .iter()
                .any(|&(lo, hi)| pass_seq >= lo && pass_seq <= hi)
        {
            return false;
        }
        if !self.pso_prefixes.is_empty() {
            let hash_l = pso_hash.to_ascii_lowercase();
            if hash_l.is_empty()
                || !self
                    .pso_prefixes
                    .iter()
                    .any(|p| hash_l.starts_with(p.as_str()))
            {
                return false;
            }
        }
        if !self.classes.is_empty()
            && !self
                .classes
                .iter()
                .any(|c| *c == normalize_class_token(pass_class))
        {
            return false;
        }
        true
    }

    /// Request matcher: class tokens may also match the pass name/path text
    /// (normalized, `_`/`-`-insensitive) so `class=sky` isolates SkyAtmosphere
    /// even when the classifier token differs in spelling.
    pub fn matches_request(
        &self,
        pass_seq: u64,
        pso_hash: &str,
        pass_class: &str,
        pass_name: &str,
        pass_path: &str,
    ) -> bool {
        if self.allows_all() || !self.valid {
            return self.matches(pass_seq, pso_hash, pass_class);
        }
        if self.classes.is_empty() {
            return self.matches(pass_seq, pso_hash, pass_class);
        }
        // Re-check seq/pso strictly, then accept class by token or name/path hit.
        let class_ok = {
            let norm_name = normalize_class_token(pass_name);
            let norm_path = normalize_class_token(pass_path);
            self.classes.iter().any(|c| {
                *c == normalize_class_token(pass_class)
                    || (!c.is_empty() && (norm_name.contains(c.as_str()) || norm_path.contains(c.as_str())))
            })
        };
        if !class_ok {
            return false;
        }
        let mut probe = self.clone();
        probe.classes.clear();
        probe.matches(pass_seq, pso_hash, pass_class)
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealShaderCutoverConfig {
    pub enabled: bool,
    pub dll_path: Option<PathBuf>,
    pub receipts_out: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub icd_path: Option<PathBuf>,
    pub pass_filter: PassFilter,
    pub enable_gpu: bool,
    pub validate_spirv: bool,
    pub shadow_mode: bool,
    pub max_shadow_passes_per_frame: u32,
    pub shadow_min_world_frames: u64,
    pub promote_shared_heaps: bool,
    pub shadow_out: Option<PathBuf>,
    pub vis_cull: bool,
    /// Single-pass isolation allowlist (`ASA_REAL_SHADER_PASS_ALLOWLIST`); empty = all.
    pub pass_allowlist: PassAllowlist,
    /// Minimum free local VRAM MiB before live bridge work (`ASA_REAL_SHADER_MIN_VRAM_MB`).
    pub min_vram_mb: u32,
    /// Explicit crash-breadcrumb path (`ASA_CRASH_BREADCRUMB_PATH`).
    pub crash_breadcrumb_path: Option<PathBuf>,
    /// Test/live override for free VRAM MiB; `None` reads the latest DXGI sample.
    pub vram_free_mb_override: Option<u32>,
}

impl Default for RealShaderCutoverConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dll_path: None,
            receipts_out: None,
            cache_dir: None,
            icd_path: None,
            pass_filter: PassFilter::default(),
            enable_gpu: true,
            validate_spirv: true,
            shadow_mode: false,
            max_shadow_passes_per_frame: DEFAULT_MAX_SHADOW_PASSES_PER_FRAME,
            shadow_min_world_frames: DEFAULT_SHADOW_MIN_WORLD_FRAMES,
            promote_shared_heaps: false,
            shadow_out: None,
            vis_cull: false,
            pass_allowlist: PassAllowlist::default(),
            min_vram_mb: DEFAULT_MIN_VRAM_MB,
            crash_breadcrumb_path: None,
            vram_free_mb_override: None,
        }
    }
}

impl RealShaderCutoverConfig {
    pub fn from_env_fn<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let non_empty = |k: &str| {
            get(k)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        };
        let enabled = get(ENV_REAL_SHADER_CUTOVER).as_deref() == Some("1");
        let enable_gpu = get(ENV_REAL_SHADER_ENABLE_GPU).as_deref() != Some("0");
        let validate_spirv = get(ENV_REAL_SHADER_VALIDATE_SPIRV).as_deref() != Some("0");
        let pass_filter = PassFilter::new(get(ENV_REAL_SHADER_PASS_FILTER));
        let shadow_mode = get(ENV_REAL_SHADER_SHADOW_MODE).as_deref() == Some("1");
        let max_shadow_passes_per_frame = get(ENV_REAL_SHADER_MAX_SHADOW_PASSES)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|n| n.min(MAX_SHADOW_PASSES_HARD_CAP))
            .unwrap_or(DEFAULT_MAX_SHADOW_PASSES_PER_FRAME);
        let shadow_min_world_frames = get(ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_SHADOW_MIN_WORLD_FRAMES);
        let promote_shared_heaps = get(ENV_REAL_SHADER_PROMOTE_SHARED_HEAPS).as_deref() == Some("1");
        let vis_cull = get(ENV_REAL_SHADER_VIS_CULL).as_deref() == Some("1");
        Self {
            enabled,
            dll_path: non_empty(ENV_VK_PIPELINE_DLL),
            receipts_out: non_empty(ENV_REAL_SHADER_RECEIPTS_OUT),
            cache_dir: non_empty(ENV_VK_PIPELINE_CACHE_DIR),
            icd_path: non_empty(ENV_VK_ICD_PATH),
            pass_filter,
            enable_gpu,
            validate_spirv,
            shadow_mode,
            max_shadow_passes_per_frame,
            shadow_min_world_frames,
            promote_shared_heaps,
            shadow_out: non_empty(ENV_REAL_SHADER_SHADOW_OUT),
            vis_cull,
            pass_allowlist: PassAllowlist::from_env_fn(&get),
            min_vram_mb: crash_guard::min_vram_mb_from_env_fn(&get),
            crash_breadcrumb_path: non_empty(ENV_CRASH_BREADCRUMB_PATH),
            vram_free_mb_override: None,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

/// Pure opt-in predicate (`ASA_REAL_SHADER_CUTOVER=1` strictly).
#[inline]
pub fn is_enabled() -> bool {
    std::env::var(ENV_REAL_SHADER_CUTOVER).ok().as_deref() == Some("1")
}

/// Pure opt-in predicate (`ASA_REAL_SHADER_PROMOTE_SHARED_HEAPS=1` strictly).
#[inline]
pub fn is_promote_shared_heaps_enabled() -> bool {
    std::env::var(ENV_REAL_SHADER_PROMOTE_SHARED_HEAPS).ok().as_deref() == Some("1")
}

/// Pure opt-in predicate (`ASA_REAL_SHADER_VIS_CULL=1` strictly; default OFF).
#[inline]
pub fn is_vis_cull_enabled() -> bool {
    std::env::var(ENV_REAL_SHADER_VIS_CULL).ok().as_deref() == Some("1")
}

#[inline]
fn gpu_op_kind(op: DrawOpKind) -> GpuOpKind {
    match op {
        DrawOpKind::DrawInstanced => GpuOpKind::DrawInstanced,
        DrawOpKind::DrawIndexedInstanced => GpuOpKind::DrawIndexedInstanced,
        DrawOpKind::Dispatch => GpuOpKind::Dispatch,
        DrawOpKind::DispatchMesh => GpuOpKind::DispatchMesh,
        DrawOpKind::ExecuteIndirect => GpuOpKind::ExecuteIndirect,
    }
}

/// Conservative clear/noop heuristic for duplicate suppression: only passes whose
/// name/path reads as a clear or explicit no-op may ever be duplicate-culled.
fn is_clear_or_noop_pass(pass_name: &str, pass_path: &str) -> bool {
    let hay = format!("{}{}", pass_name.to_ascii_lowercase(), pass_path.to_ascii_lowercase());
    ["clear", "noop", "no_op", "empty"].iter().any(|m| hay.contains(m))
}

/// Resolves the absolute path to `ark_vk_pipeline.dll` from `ASA_VK_PIPELINE_DLL` or the
/// sibling directory of `asa_client_prof.dll` (falling back to the host executable directory).
pub fn resolve_pipeline_dll_path(
    cfg: &RealShaderCutoverConfig,
    self_dll_dir: Option<&Path>,
    exe_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(explicit) = cfg.dll_path.as_ref() {
        if explicit.is_absolute() {
            return Some(explicit.clone());
        }
        if let Some(dir) = self_dll_dir.or(exe_dir) {
            return Some(dir.join(explicit));
        }
        return std::env::current_dir().ok().map(|cwd| cwd.join(explicit));
    }
    self_dll_dir
        .or(exe_dir)
        .map(|dir| dir.join(DEFAULT_VK_PIPELINE_DLL_NAME))
}

// =============================================================================
// 2. Shared `'ARKV'` v1 C-ABI (Single Source of Truth: `crates/ark-vk-pipeline/src/abi.rs`)
// =============================================================================

pub use crate::arkv_abi::{
    ArkVkBoundResourceC, ArkVkOpaqueHandle, ArkVkPassReceiptC, ArkVkPassSubmitC,
    ArkVkPipelineConfigC, ArkVkPsoRegistrationC, ArkVkResourceImportC,
    ARK_VK_DIRECT_CBV_BINDING_BASE, ARK_VK_DIRECT_SAMPLER_BINDING_BASE,
    ARK_VK_DIRECT_SRV_BINDING_BASE, ARK_VK_DIRECT_UAV_BINDING_BASE, ARK_VK_ERR_ABI_MISMATCH,
    ARK_VK_ERR_BUFFER_TOO_SMALL, ARK_VK_ERR_EXECUTION, ARK_VK_ERR_GPU_INIT,
    ARK_VK_ERR_INVALID_ARG, ARK_VK_ERR_NO_RECEIPT, ARK_VK_ERR_NULL_PTR, ARK_VK_ERR_PANIC,
    ARK_VK_ERR_PSO_MAP, ARK_VK_ERR_SHADER_TRANSLATE, ARK_VK_ERR_SPIRV_INVALID,
    ARK_VK_ERR_UNBOUND_RESOURCE, ARK_VK_IMPORT_KIND_BUFFER, ARK_VK_IMPORT_KIND_SAMPLER,
    ARK_VK_IMPORT_KIND_TEXTURE_2D, ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY,
    ARK_VK_IMPORT_KIND_TEXTURE_3D, ARK_VK_MAX_PUSH_CONST_LEN, ARK_VK_OK, ARK_VK_PSO_KIND_COMPUTE,
    ARK_VK_PSO_KIND_GRAPHICS, ARK_VK_PSO_KIND_MESH, ARK_VK_RESOURCE_FLAG_IMPORTED_ID,
    ARK_VK_RESOURCE_KIND_DEPTH_TARGET, ARK_VK_RESOURCE_KIND_INDEX_BUFFER,
    ARK_VK_RESOURCE_KIND_MASK, ARK_VK_RESOURCE_KIND_RENDER_TARGET,
    ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE, ARK_VK_RESOURCE_KIND_SAMPLER,
    ARK_VK_RESOURCE_KIND_STORAGE_BUFFER, ARK_VK_RESOURCE_KIND_STORAGE_IMAGE,
    ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER, ARK_VK_RESOURCE_KIND_VERTEX_BUFFER,
    ARK_VK_SYM_ABI_VERSION, ARK_VK_SYM_CREATE, ARK_VK_SYM_DESTROY, ARK_VK_SYM_EVICT_RESOURCE,
    ARK_VK_SYM_IMPORT_RESOURCE, ARK_VK_SYM_LAST_RECEIPT, ARK_VK_SYM_LAST_RECEIPT_JSON,
    ARK_VK_SYM_REGISTER_PSO, ARK_VK_SYM_SUBMIT_PASS, NativeFallbackReasonC,
    PASS_RECEIPT_SCHEMA_VERSION, PIPELINE_ABI_MAGIC, PIPELINE_ABI_VERSION, PassEligibilityC,
};

/// Opaque handle returned by `ark_vk_pipeline_create`.
pub type ArkVkPipelineHandle = ArkVkOpaqueHandle;

fn c_str_from_fixed(buf: &[u8]) -> String {
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..nul]).into_owned()
}

/// Converts a raw Vulkan `VkPipelineStageFlags` bitmask into `ash::vk::PipelineStageFlags`
/// (`#[repr(transparent)] u32`) without adding a direct `ash` Cargo dependency to `asa-client-prof`.
#[inline]
fn vk_stage_flags_from_raw<T>(raw: u32) -> T {
    const {
        assert!(size_of::<T>() == size_of::<u32>());
        assert!(core::mem::align_of::<T>() == core::mem::align_of::<u32>());
    }
    unsafe { core::mem::transmute_copy(&raw) }
}

// =============================================================================
// 3. Mockable Backend & Resource-Exporter Traits
// =============================================================================

/// Backend abstraction over the `'ARKV'` v2 C-ABI (real `ark_vk_pipeline.dll` or offline mock).
pub trait VkPipelineBackend: Send {
    fn abi_version(&self) -> u32;
    fn register_pso(&mut self, desc: &ArkVkPsoRegistrationC) -> i32;
    fn import_resource(&mut self, desc: &ArkVkResourceImportC) -> i32;
    fn evict_resource(&mut self, resource_id: u64) -> i32;
    fn submit_pass(&mut self, submit: &ArkVkPassSubmitC, out_receipt: &mut ArkVkPassReceiptC) -> i32;
    fn last_receipt(&self, out_receipt: &mut ArkVkPassReceiptC) -> i32;
    fn last_receipt_json(&self) -> Result<String, i32>;
    fn shutdown(&mut self) {}
}

/// Typed result error from lazy D3D12 shared-handle export so non-shared UE5 resources fail closed
/// cleanly to `NativeOnly(UnboundRealResource)` with `last_error: null` and `0` GPU submits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceExportError {
    /// Resource was not created with `D3D12_HEAP_FLAG_SHARED` and cannot be exported zero-copy.
    UnsharedResource(String),
    /// Unexpected export failure (e.g. invalid pointer, LUID mismatch, Win32 failure).
    Fatal(String),
}

/// Lazy D3D12 shared-handle exporter abstraction (live Win32 `ID3D12Device::CreateSharedHandle`
/// or offline mock producing `OwnedWin32Handle::new_mock`).
pub trait ResourceHandleExporter: Send {
    fn adapter_luid(&self) -> AdapterLuid;
    fn export_resource(
        &mut self,
        resource_ptr: usize,
        known_kind: Option<ImportedResourceKind>,
    ) -> Result<(AdapterLuid, ImportedResourceKind, OwnedWin32Handle), ResourceExportError>;
}

// =============================================================================
// 4. Canonical Pass Signature, Slate Guard & Resource Descriptor Mapping
// =============================================================================

#[inline]
pub const fn pso_kind_to_ark_vk(kind: PsoKind) -> u32 {
    match kind {
        PsoKind::Graphics => ARK_VK_PSO_KIND_GRAPHICS,
        PsoKind::Compute => ARK_VK_PSO_KIND_COMPUTE,
        PsoKind::Mesh => ARK_VK_PSO_KIND_MESH,
    }
}

/// Computes lowercase SHA-256 hex matching `ark_dxil_vk::dxil_container::sha256_hex`.
pub fn sha256_hex_bytes(data: &[u8]) -> String {
    let digest = sha256_bytes(data);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Deterministic combined SHA-256 across ordered `(stage_label, hash_hex)` pairs,
/// matching `ark_vk_pipeline::pass_router::combine_stage_hashes` byte-for-byte.
pub fn combine_stage_hashes(stages: &[(&str, &str)]) -> String {
    let mut buf = Vec::with_capacity(32 + stages.len() * 72);
    buf.extend_from_slice(b"ark-stage-hashes-v1:");
    for (stage, hash) in stages {
        buf.extend_from_slice(stage.as_bytes());
        buf.extend_from_slice(b"=");
        buf.extend_from_slice(hash.as_bytes());
        buf.extend_from_slice(b";");
    }
    sha256_hex_bytes(&buf)
}

/// Computes the exact canonical pass signature matching `ark_vk_pipeline::pass_router::PassSignature::canonical_id`.
pub fn canonical_pass_signature(
    pass_path: &str,
    kind: PsoKind,
    rt_dxgi_formats: &[u32],
    dsv_dxgi_format: Option<u32>,
    sample_count: u32,
) -> String {
    let mut buf = Vec::with_capacity(64 + pass_path.len() + rt_dxgi_formats.len() * 8);
    buf.extend_from_slice(b"ark-rdg-pass-sig-v1:");
    buf.extend_from_slice(pass_path.as_bytes());
    buf.extend_from_slice(match kind {
        PsoKind::Graphics => b"|gfx".as_slice(),
        PsoKind::Compute => b"|cs".as_slice(),
        PsoKind::Mesh => b"|ms".as_slice(),
    });
    for &fmt in rt_dxgi_formats {
        buf.extend_from_slice(b"|rt=");
        buf.extend_from_slice(&fmt.to_le_bytes());
    }
    if let Some(dsv) = dsv_dxgi_format.filter(|&f| f != 0) {
        buf.extend_from_slice(b"|dsv=");
        buf.extend_from_slice(&dsv.to_le_bytes());
    }
    buf.extend_from_slice(b"|msaa=");
    buf.extend_from_slice(&sample_count.max(1).to_le_bytes());
    let digest = sha256_bytes(&buf);
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!("{pass_path}#{hex}")
}

/// Fail-closed guard ensuring unmodified native UE5 Slate (`DirectBackbufferBeforeSlate`) is
/// never intercepted or replaced by real-shader pass cutover.
pub fn is_native_slate_pass(pass_name: &str, pass_path: &str) -> bool {
    const SLATE_MARKERS: &[&str] = &["slate", "drawwindows", "drawwindow", "backbufferpresent", "imgui"];
    let name_l = pass_name.to_ascii_lowercase();
    let path_l = pass_path.to_ascii_lowercase();
    SLATE_MARKERS
        .iter()
        .any(|m| name_l.contains(m) || path_l.contains(m))
}

/// Converts a captured `ResourceDescRecord` into a validated `ark-swapchain-interop` resource kind.
///
/// Dimension-class mapping (D3D12 resource level; shader-view classes such as
/// `TextureCube`/`TextureCubeArray`/`Texture2DMS` are views over these resources):
/// - `Buffer` (Typed/Raw/Structured SRV/UAV/CBV backing stores) -> `Buffer`
/// - `Texture2D` with `depth_or_array_size == 1` -> `Tex2D` (incl. MSAA when
///   `sample_count > 1`, propagated verbatim)
/// - `Texture2D` with `depth_or_array_size > 1` -> `Tex2DArray` (a 6-layer cube
///   texture is a `Texture2D` with `ArraySize == 6` in D3D12, so it lands here;
///   cube vs array is decided by the SRV view at bind time downstream)
/// - `Texture3D` -> `Tex3D` with `depth_or_array_layers == depth_or_array_size`
/// - `Texture1D` / `Unknown` / unknown DXGI format / failed validation -> `None`
///   (fail closed to native D3D12; never a guessed dimension)
/// - `mip_levels == 0` (D3D12 "full mip chain") expands via `max_mip_levels`.
pub fn resource_desc_to_imported_kind(rec: &ResourceDescRecord) -> Option<ImportedResourceKind> {
    const D3D12_FLAG_ALLOW_RT: u32 = 0x1;
    const D3D12_FLAG_ALLOW_DSV: u32 = 0x2;
    const D3D12_FLAG_ALLOW_UAV: u32 = 0x4;

    match rec.dimension {
        ResourceDimension::Buffer => {
            let mut usage = BufferUsageFlags::ALL_GPU_PASS;
            if (rec.flags & D3D12_FLAG_ALLOW_UAV) != 0 {
                usage |= BufferUsageFlags::STORAGE;
            }
            let desc = SharedD3d12BufferDesc::new(rec.width, 0, usage);
            desc.validate().ok()?;
            Some(ImportedResourceKind::Buffer(desc))
        }
        ResourceDimension::Texture2D | ResourceDimension::Texture3D => {
            let format = D3d12ResourceFormat::from_dxgi(rec.dxgi_format)?;
            let width = u32::try_from(rec.width).ok()?;
            let dimension = if rec.dimension == ResourceDimension::Texture3D {
                TextureDimension::Tex3D
            } else if rec.depth_or_array_size > 1 {
                TextureDimension::Tex2DArray
            } else {
                TextureDimension::Tex2D
            };
            let mut usage = TextureUsageFlags::SAMPLED
                | TextureUsageFlags::TRANSFER_SRC
                | TextureUsageFlags::TRANSFER_DST;
            if (rec.flags & D3D12_FLAG_ALLOW_RT) != 0
                && !format.is_depth()
                && !format.is_block_compressed()
            {
                usage |= TextureUsageFlags::COLOR_ATTACHMENT;
            }
            if (rec.flags & D3D12_FLAG_ALLOW_DSV) != 0 && format.is_depth() {
                usage |= TextureUsageFlags::DEPTH_STENCIL_ATTACHMENT;
            }
            if (rec.flags & D3D12_FLAG_ALLOW_UAV) != 0
                && !format.is_depth()
                && !format.is_block_compressed()
                && !format.is_srgb()
            {
                usage |= TextureUsageFlags::STORAGE;
            }
            // `D3D12_RESOURCE_DESC.MipLevels == 0` means "all mip levels" (the full
            // chain), NOT 1: expand it so the Vulkan image gets the real mip count
            // instead of a silently truncated single-mip import.
            let mip_levels = if rec.mip_levels == 0 {
                let d_mips = if rec.dimension == ResourceDimension::Texture3D {
                    u32::from(rec.depth_or_array_size.max(1))
                } else {
                    1
                };
                max_mip_levels(width, rec.height, d_mips).max(1)
            } else {
                u32::from(rec.mip_levels)
            };
            let desc = SharedD3d12TextureDesc {
                dimension,
                width,
                height: rec.height,
                depth_or_array_layers: u32::from(rec.depth_or_array_size.max(1)),
                mip_levels,
                sample_count: rec.sample_count.max(1),
                format,
                usage,
                handle_kind: SharedHandleKind::D3d12Resource,
            };
            desc.validate().ok()?;
            Some(ImportedResourceKind::Texture(desc))
        }
        ResourceDimension::Unknown | ResourceDimension::Texture1D => None,
    }
}

/// Builds an [`ArkVkResourceImportC`] descriptor from a validated `ark-swapchain-interop` resource kind.
pub fn build_resource_import_c(
    resource_id: u64,
    generation: u64,
    win32_handle: u64,
    adapter_luid: AdapterLuid,
    kind: ImportedResourceKind,
) -> ArkVkResourceImportC {
    match kind {
        ImportedResourceKind::Buffer(buf) => ArkVkResourceImportC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            resource_id,
            generation,
            win32_handle,
            adapter_luid: adapter_luid.to_u64(),
            import_kind: ARK_VK_IMPORT_KIND_BUFFER,
            dxgi_format: 0,
            width: 0,
            height: 0,
            depth_or_array_layers: 1,
            mip_levels: 1,
            sample_count: 1,
            usage_flags: buf.usage.0,
            size_bytes: buf.size_bytes,
            initial_data: core::ptr::null(),
            initial_data_len: 0,
        },
        ImportedResourceKind::Texture(tex) => ArkVkResourceImportC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            resource_id,
            generation,
            win32_handle,
            adapter_luid: adapter_luid.to_u64(),
            import_kind: match tex.dimension {
                TextureDimension::Tex2D => ARK_VK_IMPORT_KIND_TEXTURE_2D,
                TextureDimension::Tex2DArray => ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY,
                TextureDimension::Tex3D => ARK_VK_IMPORT_KIND_TEXTURE_3D,
            },
            dxgi_format: tex.format.as_dxgi(),
            width: tex.width,
            height: tex.height,
            depth_or_array_layers: tex.depth_or_array_layers.max(1),
            mip_levels: tex.mip_levels.max(1),
            sample_count: tex.sample_count.max(1),
            usage_flags: tex.usage.0,
            size_bytes: tex.estimated_byte_size(),
            initial_data: core::ptr::null(),
            initial_data_len: 0,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rts0RootDescBinding {
    visibility: u32,
    shader_register: u32,
    register_space: u32,
}

/// One range inside a `DescriptorTable` root parameter
/// (`D3D12_DESCRIPTOR_RANGE`: RangeType, NumDescriptors, ShaderRegister,
/// RegisterSpace, OffsetInDescriptorsFromTableStart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rts0DescRange {
    range_type: u32,
    num_descriptors: u32,
    shader_register: u32,
    register_space: u32,
    offset_in_table: u32,
}

/// Decoded `DescriptorTable` root parameter: ordered ranges plus the
/// parameter visibility (1 = VS, 5 = PS, 0 = all stages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rts0RootTableBinding {
    visibility: u32,
    ranges: [Option<Rts0DescRange>; 8],
    range_count: u8,
}

fn rts0_payload<'a>(data: &'a [u8]) -> Option<&'a [u8]> {
    fn r_u32(b: &[u8], off: usize) -> Option<u32> {
        let s = b.get(off..off.checked_add(4)?)?;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    if data.len() >= 32 && &data[0..4] == b"DXBC" {
        let part_count = r_u32(data, 28).unwrap_or(0) as usize;
        for i in 0..part_count {
            let Some(off) = r_u32(data, 32 + i * 4).map(|v| v as usize) else {
                break;
            };
            if data.get(off..off + 4) == Some(b"RTS0") {
                let sz = r_u32(data, off + 4).map(|v| v as usize)?;
                return data.get(off + 8..off + 8 + sz);
            }
        }
        None
    } else {
        Some(data)
    }
}

fn parse_rts0_root_descriptors_inner(payload: &[u8]) -> Vec<Option<Rts0RootDescBinding>> {
    fn r_u32(b: &[u8], off: usize) -> Option<u32> {
        let s = b.get(off..off.checked_add(4)?)?;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    if payload.len() < 24 {
        return Vec::new();
    }
    let version = r_u32(payload, 0).unwrap_or(0);
    if version != 1 && version != 2 {
        return Vec::new();
    }
    let num_params = (r_u32(payload, 4).unwrap_or(0) as usize).min(256);
    let params_off = r_u32(payload, 8).unwrap_or(0) as usize;
    let mut out = Vec::with_capacity(num_params);
    for i in 0..num_params {
        let entry = params_off.saturating_add(i * 12);
        let Some(param_type) = r_u32(payload, entry) else {
            break;
        };
        let Some(visibility) = r_u32(payload, entry + 4) else {
            break;
        };
        let Some(data_off) = r_u32(payload, entry + 8).map(|v| v as usize) else {
            break;
        };
        if matches!(param_type, 2 | 3 | 4) {
            if let (Some(reg), Some(space)) = (r_u32(payload, data_off), r_u32(payload, data_off + 4))
            {
                out.push(Some(Rts0RootDescBinding {
                    visibility,
                    shader_register: reg,
                    register_space: space,
                }));
                continue;
            }
        }
        out.push(None);
    }
    out
}

/// Decodes root descriptor slots (`RootCbv`/`RootSrv`/`RootUav`) from a standalone or DXBC-wrapped
/// `RTS0` root-signature blob so `Set*RootConstantBufferView`/`SRV`/`UAV(root_param_index, va)`
/// maps accurately to Vulkan `(set, binding)`.
fn parse_rts0_root_descriptors(data: &[u8]) -> Vec<Option<Rts0RootDescBinding>> {
    match rts0_payload(data) {
        Some(p) => parse_rts0_root_descriptors_inner(p),
        None => Vec::new(),
    }
}

/// Decodes `DescriptorTable` root parameters (`D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE` = 1)
/// from the same `RTS0` blob so `Set*RootDescriptorTable` GPU handles resolve to
/// `(space, register + slot)` Vulkan bindings at draw time.
fn parse_rts0_root_tables(data: &[u8]) -> Vec<Option<Rts0RootTableBinding>> {
    fn r_u32(b: &[u8], off: usize) -> Option<u32> {
        let s = b.get(off..off.checked_add(4)?)?;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    let Some(payload) = rts0_payload(data) else {
        return Vec::new();
    };
    if payload.len() < 24 {
        return Vec::new();
    }
    let version = r_u32(payload, 0).unwrap_or(0);
    if version != 1 && version != 2 {
        return Vec::new();
    }
    let num_params = (r_u32(payload, 4).unwrap_or(0) as usize).min(256);
    let params_off = r_u32(payload, 8).unwrap_or(0) as usize;
    let mut out = Vec::with_capacity(num_params);
    for i in 0..num_params {
        let entry = params_off.saturating_add(i * 12);
        let Some(param_type) = r_u32(payload, entry) else {
            break;
        };
        let Some(visibility) = r_u32(payload, entry + 4) else {
            break;
        };
        let Some(data_off) = r_u32(payload, entry + 8).map(|v| v as usize) else {
            break;
        };
        // D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE = 0.
        if param_type != 0 {
            out.push(None);
            continue;
        }
        // DescriptorTable union: { NumDescriptorRanges, pDescriptorRanges }.
        let Some(num_ranges) = r_u32(payload, data_off).map(|v| v as usize) else {
            out.push(None);
            continue;
        };
        let Some(ranges_off) = r_u32(payload, data_off + 4).map(|v| v as usize) else {
            out.push(None);
            continue;
        };
        let mut ranges = [None; 8];
        let mut count = 0u8;
        for ri in 0..num_ranges.min(8) {
            let ro = ranges_off.saturating_add(ri * 20);
            let Some(rt) = r_u32(payload, ro) else { break };
            let Some(nd) = r_u32(payload, ro + 4) else { break };
            let Some(reg) = r_u32(payload, ro + 8) else { break };
            let Some(space) = r_u32(payload, ro + 12) else { break };
            let Some(off) = r_u32(payload, ro + 16) else { break };
            ranges[ri] = Some(Rts0DescRange {
                range_type: rt,
                num_descriptors: nd,
                shader_register: reg,
                register_space: space,
                offset_in_table: off,
            });
            count += 1;
        }
        out.push(Some(Rts0RootTableBinding {
            visibility,
            ranges,
            range_count: count,
        }));
    }
    out
}



/// One shadow-executed pass awaiting a post-draw native RT readback
/// (`shadow_<seq>_native.png` beside the bridge's `shadow_<seq>_vulkan.png`).
#[derive(Debug, Clone)]
pub struct PendingNativeReadback {
    pub seq: u64,
    pub resource_ptr: usize,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
}

/// Active root CBV/SRV/UAV buffer binding captured from a D3D12 command list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundRootBuffer {
    pub kind: RootBindKind,
    pub root_param_index: u32,
    pub resource_ptr: usize,
    pub byte_offset: u64,
    pub range_bytes: u64,
    /// CPU-mapped pointer to the live bytes at `byte_offset` when the buffer
    /// sits in a CPU-visible (UPLOAD) heap and could be mapped at capture
    /// time. `None` keeps today's fail-closed behavior for that binding
    /// (the bridge still rejects any binding it cannot resolve to a real
    /// imported/copied Vulkan resource before submit).
    pub cpu_data_ptr: usize,
}

/// Active input-assembler vertex buffer slot captured from `IASetVertexBuffers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundVertexBuffer {
    pub slot: u32,
    pub resource_ptr: usize,
    pub byte_offset: u64,
    pub size_bytes: u64,
    pub stride_bytes: u32,
}

/// Active input-assembler index buffer binding captured from `IASetIndexBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundIndexBuffer {
    pub resource_ptr: usize,
    pub byte_offset: u64,
    pub size_bytes: u64,
    pub dxgi_format: u32,
}

// =============================================================================
// 5. Coordinator Data Types, Receipts & Telemetry Snapshot
// =============================================================================

/// E010 pixel-exact proof metadata bound to a `(pass_signature, pso_hash)` policy.
#[derive(Debug, Clone, PartialEq)]
pub struct E010ReceiptSpec {
    pub receipt_hash: String,
    pub pixel_exact: bool,
    pub delta_e_mean: f64,
    pub delta_e_max: f64,
    pub ssim: f64,
    pub failing_tiles: u32,
}

/// Maximum mean ΔE for a `PixelExactCutover` receipt to count as pixel-exact.
/// Aligned with the strict `ark-render-lint E010` contract (Phase 2 · Track 3f):
/// real RTX 3070 hardware passes E010 at ΔE mean 0.0014 / SSIM 0.9999 / 0 tiles,
/// which the old bit-exact `ΔE == 0.0 && SSIM == 1.0` predicate wrongly rejected.
pub const E010_MAX_DELTA_E_MEAN: f64 = 0.05;
/// Minimum SSIM for a `PixelExactCutover` receipt (strict E010 contract).
pub const E010_MIN_SSIM: f64 = 0.999;

impl E010ReceiptSpec {
    pub fn is_pixel_exact_valid(&self) -> Result<(), NativeFallbackReasonC> {
        if self.receipt_hash.is_empty() {
            return Err(NativeFallbackReasonC::MissingE010Receipt);
        }
        let exact = self.pixel_exact
            && self.delta_e_mean.is_finite()
            && self.delta_e_max.is_finite()
            && self.ssim.is_finite()
            && (0.0..=E010_MAX_DELTA_E_MEAN).contains(&self.delta_e_mean)
            && self.ssim >= E010_MIN_SSIM
            && self.failing_tiles == 0;
        if !exact {
            return Err(NativeFallbackReasonC::E010NotPixelExact);
        }
        Ok(())
    }
}

/// Cutover policy authorizing a specific `(pass_signature, pso_hash)` for shadow or cutover execution.
#[derive(Debug, Clone, PartialEq)]
pub struct PassPolicySpec {
    pub pass_signature: String,
    pub pso_hash: String,
    pub desired_eligibility: PassEligibilityC,
    pub e010_receipt: Option<E010ReceiptSpec>,
}

/// Captured D3D12 PSO + real DXIL/RTS0 bytecode forwarded from `d3d12_capture/hooks.rs`.
#[derive(Debug, Clone)]
pub struct PsoRegistrationInput {
    pub pso_ptr: usize,
    pub pso_hash: String,
    pub kind: PsoKind,
    pub rt_formats: Vec<u32>,
    pub dsv_format: Option<u32>,
    pub sample_count: u32,
    pub shader_sha256: String,
    pub vs_or_cs_dxil: Vec<u8>,
    pub ps_dxil: Vec<u8>,
    pub root_sig_rts0: Vec<u8>,
}

/// Per-pass submission input (used both by command-list hooks and direct offline tests).
#[derive(Debug, Clone)]
pub struct PassSubmissionRequest {
    pub frame_index: u64,
    pub pass_name: String,
    pub pass_path: String,
    pub pass_signature_override: Option<String>,
    pub pso_ptr: usize,
    pub pso_hash_override: Option<String>,
    pub op: DrawOpKind,
    pub width: u32,
    pub height: u32,
    pub args: [u32; 4],
    pub push_constants: Vec<u8>,
    pub referenced_resource_ptrs: Vec<usize>,
    pub root_buffers: Vec<BoundRootBuffer>,
    pub vertex_buffers: Vec<BoundVertexBuffer>,
    pub index_buffer: Option<BoundIndexBuffer>,
    pub rtv_resource_ptrs: Vec<(u32, usize)>,
    pub dsv_resource_ptr: Option<usize>,
    /// Root descriptor-table GPU handles by root_param_index, captured from
    /// `Set*RootDescriptorTable` (resolved to resources at submit time).
    pub root_tables: std::collections::BTreeMap<u32, usize>,
    /// RTS0 blob of the CL's active root signature at draw time (may differ
    /// from the PSO-embedded sig; empty = use PSO sig).
    pub root_sig_rts0_cl: Vec<u8>,
}

/// Outcome returned for each routed/executed pass.
#[derive(Debug, Clone, PartialEq)]
pub struct PassCutoverOutcome {
    pub decision: PassEligibilityC,
    pub fallback_reason: NativeFallbackReasonC,
    pub executed_on_vulkan: bool,
    pub replaced_native: bool,
    pub vulkan_gpu_ms: f64,
    pub timeline_fence_value: u64,
    pub sync_token: Option<PassSyncToken>,
    /// `Some(reason)` when the `[!CanSee]` culler skipped genuinely zero work
    /// without executing it anywhere. `replaced_native` stays `false` for
    /// ShadowVerify culls so native D3D12 still runs the pass untouched.
    pub vis_cull_reason: Option<GpuCullReason>,
    /// `Some(reason)` when the VRAM guard or pass allowlist failed the pass
    /// closed host-side (no spare `'ARKV'` ABI discriminant exists for these).
    pub hardening_reason: Option<HardeningFallbackReason>,
}

impl PassCutoverOutcome {
    fn native(reason: NativeFallbackReasonC) -> Self {
        Self {
            decision: PassEligibilityC::NativeOnly,
            fallback_reason: reason,
            executed_on_vulkan: false,
            replaced_native: false,
            vulkan_gpu_ms: 0.0,
            timeline_fence_value: 0,
            sync_token: None,
            vis_cull_reason: None,
            hardening_reason: None,
        }
    }

    fn hardening(reason: HardeningFallbackReason) -> Self {
        Self {
            hardening_reason: Some(reason),
            ..Self::native(
                // Closest frozen-ABI discriminant; the receipt/telemetry carry the
                // exact host-side hardening reason string.
                match reason {
                    HardeningFallbackReason::LowVramHeadroom => {
                        NativeFallbackReasonC::ExecutionFailed
                    }
                    HardeningFallbackReason::PassAllowlistFiltered => {
                        NativeFallbackReasonC::PassPolicyNativeOnly
                    }
                },
            )
        }
    }
}

/// Recorded pass execution receipt serialized to `ASA_REAL_SHADER_RECEIPTS_OUT`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientPassReceipt {
    pub frame_index: u64,
    pub pass_name: String,
    pub pass_signature: String,
    pub pso_hash: String,
    pub spirv_hash: String,
    pub e010_receipt_hash: Option<String>,
    pub decision: PassEligibilityC,
    pub fallback_reason: NativeFallbackReasonC,
    pub executed_on_vulkan: bool,
    pub replaced_native: bool,
    pub vulkan_gpu_ms: f64,
    pub acquire_fence_value: u64,
    pub signal_fence_value: u64,
    pub imported_resource_count: usize,
    /// Truthful `[!CanSee]` cull reason (`null` when the pass was not culled).
    pub cull_reason: Option<GpuCullReason>,
    /// Host-side hardening reason string (`low_vram_headroom` /
    /// `pass_allowlist_filtered`); `None` for ordinary ABI fallback reasons.
    pub hardening_reason: Option<HardeningFallbackReason>,
}

/// Telemetry counters exposed in `runtime.rs` JSONL window snapshots (`real_shader_cutover`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RealShaderCutoverTelemetry {
    pub active: bool,
    pub registered_psos: usize,
    pub skipped_mesh_psos: u64,
    pub unshared_resource_skips: u64,
    pub promoted_shared_heaps: u64,
    pub shared_heap_fallbacks: u64,
    pub cutover_passes: u64,
    pub shadow_passes: u64,
    pub native_fallback_passes: u64,
    pub vis_culled_draws: u64,
    pub vis_culled_passes: u64,
    /// Passes failed closed by the DXGI VRAM headroom guard before any GPU work.
    pub vram_guard_skips: u64,
    /// Passes filtered out by `ASA_REAL_SHADER_PASS_ALLOWLIST`.
    pub pass_allowlist_filtered: u64,
    pub total_vulkan_gpu_ms: f64,
    pub last_error: Option<String>,
}

impl RealShaderCutoverTelemetry {
    pub fn to_json(&self) -> String {
        let gpu_ms = if self.total_vulkan_gpu_ms.is_finite() {
            self.total_vulkan_gpu_ms.max(0.0)
        } else {
            0.0
        };
        let err_json = match &self.last_error {
            Some(err) => format!("\"{}\"", json_escape(err)),
            None => "null".to_owned(),
        };
        format!(
            r#"{{"active":{},"registered_psos":{},"skipped_mesh_psos":{},"unshared_resource_skips":{},"promoted_shared_heaps":{},"shared_heap_fallbacks":{},"cutover_passes":{},"shadow_passes":{},"native_fallback_passes":{},"vis_culled_draws":{},"vis_culled_passes":{},"vram_guard_skips":{},"pass_allowlist_filtered":{},"total_vulkan_gpu_ms":{:.3},"last_error":{}}}"#,
            self.active,
            self.registered_psos,
            self.skipped_mesh_psos,
            self.unshared_resource_skips,
            self.promoted_shared_heaps,
            self.shared_heap_fallbacks,
            self.cutover_passes,
            self.shadow_passes,
            self.native_fallback_passes,
            self.vis_culled_draws,
            self.vis_culled_passes,
            self.vram_guard_skips,
            self.pass_allowlist_filtered,
            gpu_ms,
            err_json,
        )
    }
}

#[derive(Debug, Clone)]
struct RegisteredClientPso {
    input: PsoRegistrationInput,
    backend_accepted: bool,
}

#[derive(Debug, Clone)]
struct TrackedD3d12Resource {
    resource_id: u64,
    dxgi_format: u32,
    kind: ImportedResourceKind,
    is_shared: bool,
    /// `D3D12_HEAP_TYPE_*` when known from creation (`1`=DEFAULT, `2`=UPLOAD, `3`=READBACK).
    heap_type: Option<u32>,
    debug_name: Option<String>,
    /// GPU VA range from `ResourceDescRecord` (CBV sub-allocation lookup).
    gpu_va_start: Option<u64>,
    gpu_va_size: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct TrackedViewTarget {
    resource_ptr: usize,
    resource_id: Option<u64>,
    dxgi_format: u32,
}

#[derive(Debug, Clone, Copy)]
struct TrackedDescriptorHeap {
    #[allow(dead_code)]
    heap_ptr: usize,
    /// GPU descriptor handle base (`GetGPUDescriptorHandleForHeapStart`).
    gpu_start: usize,
    increment: u32,
    is_sampler: bool,
}

#[derive(Debug, Clone, Default)]
struct ClPassState {
    pass_stack: Vec<String>,
    bound_pso_ptr: usize,
    bound_rtvs: Vec<usize>,
    bound_dsv: Option<usize>,
    bound_resource_ptrs: BTreeSet<usize>,
    gfx_root_buffers: BTreeMap<u32, BoundRootBuffer>,
    comp_root_buffers: BTreeMap<u32, BoundRootBuffer>,
    /// Root descriptor-table GPU handles by root_param_index (gfx/comp).
    gfx_root_tables: BTreeMap<u32, usize>,
    comp_root_tables: BTreeMap<u32, usize>,
    /// Active root-signature pointers (gfx/comp) for draw-time RTS0 lookup.
    gfx_root_sig_ptr: usize,
    comp_root_sig_ptr: usize,
    vertex_buffers: BTreeMap<u32, BoundVertexBuffer>,
    index_buffer: Option<BoundIndexBuffer>,
    gfx_push_consts: Vec<u32>,
    comp_push_consts: Vec<u32>,
}

// =============================================================================
// 6. Pure-Rust Mockable `RealShaderPassCoordinator` State Machine
// =============================================================================

pub struct RealShaderPassCoordinator {
    config: RealShaderCutoverConfig,
    active: bool,
    backend: Option<Box<dyn VkPipelineBackend>>,
    exporter: Option<Box<dyn ResourceHandleExporter>>,
    resource_table: Option<ImportedResourceTable<u64>>,
    timeline_clock: Option<PassTimelineClock>,
    tracked_resources: HashMap<usize, TrackedD3d12Resource>,
    rtv_targets: HashMap<usize, TrackedViewTarget>,
    dsv_targets: HashMap<usize, TrackedViewTarget>,
    /// CBV/SRV/UAV CPU handle -> resource (descriptor-table resolution).
    cbv_srv_uav_targets: HashMap<usize, TrackedViewTarget>,
    /// CBV/SRV/UAV CPU handle -> (buffer VA, buffer size) for range checks.
    cbv_srv_uav_ranges: HashMap<usize, (Option<u64>, Option<u32>)>,
    /// Root-signature ptr -> serialized RTS0 blob (CL sig table parsing).
    root_sig_blobs: HashMap<usize, Vec<u8>>,
    /// Set when a Vulkan-executed receipt landed since the last flush;
    /// forces a same-frame `pass_receipts.json` flush at next Present.
    vulkan_receipt_since_flush: bool,
    /// Mirror of the bridge's shadow submit counter (1-based PNG seq).
    shadow_submit_seq: u64,
    /// Shadow-executed passes awaiting post-draw native RT readbacks.
    pending_native_readbacks: Vec<PendingNativeReadback>,
    /// Descriptor heap CPU start -> heap meta (slot arithmetic).
    descriptor_heaps: HashMap<usize, TrackedDescriptorHeap>,
    next_resource_id: u64,
    pso_ptr_to_hash: HashMap<usize, String>,
    registered_psos: HashMap<String, RegisteredClientPso>,
    skipped_mesh_psos: u64,
    unshared_resource_skips: u64,
    /// Copied upload-heap CBV snapshots imported for the current submit and
    /// evicted immediately after it (ring contents change per frame).
    pending_copy_evictions: Vec<u64>,
    shadow_rejected_psos: HashSet<String>,
    policies: HashMap<(String, String), PassPolicySpec>,
    auto_shadow_policies: HashSet<(String, String)>,
    cmd_lists: HashMap<usize, ClPassState>,
    current_frame: u64,
    world_active: bool,
    world_active_frames: u64,
    shadow_passes_this_frame: u32,
    shadow_compile_attempts_this_frame: u32,
    next_pass_id: u64,
    vis_culler: GpuPassVisCuller,
    vis_culled_draws: u64,
    vis_culled_passes: u64,
    vram_guard_skips: u64,
    pass_allowlist_filtered: u64,
    /// Monotonic per-`submit_pass` sequence (first shadow-eligible routed pass
    /// = seq 0) used by `ASA_REAL_SHADER_PASS_ALLOWLIST` (`seq=...` clauses)
    /// and the breadcrumb. Counting starts only once live ShadowVerify is
    /// ready (`is_shadow_ready()`), so progressive ladder rungs such as
    /// `seq=0..1` are never spent on pre-settlement passes that cannot
    /// execute; with an explicit policy (no shadow mode) counting starts at
    /// the first routed pass. `current_pass_seq` stays 0 until armed.
    allowlist_next_seq: u64,
    allowlist_seq_armed: bool,
    current_pass_seq: u64,
    entity_vis_masks: HashMap<u64, VisMask>,
    pass_entity: HashMap<String, u64>,
    cutover_passes: u64,
    shadow_passes: u64,
    native_fallback_passes: u64,
    total_vulkan_gpu_ms: f64,
    last_error: Option<String>,
    last_sync_token: Option<PassSyncToken>,
    next_receipt_seq: u64,
    vulkan_receipts: VecDeque<(u64, ClientPassReceipt)>,
    native_receipts: VecDeque<(u64, ClientPassReceipt)>,
    receipts_dirty: bool,
    ever_flushed_receipts: bool,
}

impl RealShaderPassCoordinator {
    /// Creates a coordinator with explicit config, optional `'ARKV'` backend, and optional lazy
    /// D3D12 resource exporter. Verifies `'ARKV'` ABI version immediately and fails closed on mismatch.
    pub fn new(
        config: RealShaderCutoverConfig,
        backend: Option<Box<dyn VkPipelineBackend>>,
        exporter: Option<Box<dyn ResourceHandleExporter>>,
    ) -> Self {
        let vis_cull = config.vis_cull;
        if let Some(path) = config.crash_breadcrumb_path.clone() {
            crash_guard::configure_breadcrumb_path(Some(path));
        }
        if let Some(free) = config.vram_free_mb_override {
            crash_guard::set_free_vram_mb(free);
        }
        let mut coord = Self {
            active: false,
            config,
            backend: None,
            exporter: None,
            resource_table: None,
            timeline_clock: None,
            tracked_resources: HashMap::new(),
            rtv_targets: HashMap::new(),
            dsv_targets: HashMap::new(),
            cbv_srv_uav_targets: HashMap::new(),
            cbv_srv_uav_ranges: HashMap::new(),
            root_sig_blobs: HashMap::new(),
            vulkan_receipt_since_flush: false,
            shadow_submit_seq: 0,
            pending_native_readbacks: Vec::new(),
            descriptor_heaps: HashMap::new(),
            next_resource_id: 1,
            pso_ptr_to_hash: HashMap::new(),
            registered_psos: HashMap::new(),
            skipped_mesh_psos: 0,
            unshared_resource_skips: 0,
            pending_copy_evictions: Vec::new(),
            shadow_rejected_psos: HashSet::new(),
            policies: HashMap::new(),
            auto_shadow_policies: HashSet::new(),
            cmd_lists: HashMap::new(),
            current_frame: 0,
            world_active: false,
            world_active_frames: 0,
            shadow_passes_this_frame: 0,
            shadow_compile_attempts_this_frame: 0,
            next_pass_id: 1,
            vis_culler: GpuPassVisCuller::new(vis_cull),
            vis_culled_draws: 0,
            vis_culled_passes: 0,
            vram_guard_skips: 0,
            pass_allowlist_filtered: 0,
            allowlist_next_seq: 0,
            allowlist_seq_armed: false,
            current_pass_seq: 0,
            entity_vis_masks: HashMap::new(),
            pass_entity: HashMap::new(),
            cutover_passes: 0,
            shadow_passes: 0,
            native_fallback_passes: 0,
            total_vulkan_gpu_ms: 0.0,
            last_error: None,
            last_sync_token: None,
            next_receipt_seq: 1,
            vulkan_receipts: VecDeque::new(),
            native_receipts: VecDeque::new(),
            receipts_dirty: false,
            ever_flushed_receipts: false,
        };

        if !coord.config.enabled {
            return coord;
        }

        match backend {
            None => {
                coord.last_error = Some("ark_vk_pipeline backend unavailable (fail closed to native D3D12)".into());
            }
            Some(mut b) => {
                let actual = b.abi_version();
                if actual != PIPELINE_ABI_VERSION {
                    b.shutdown();
                    coord.last_error = Some(format!(
                        "ark_vk_pipeline ABI mismatch: got {actual}, expected {PIPELINE_ABI_VERSION}"
                    ));
                } else {
                    coord.backend = Some(b);
                    coord.active = true;
                }
            }
        }

        if let Some(exp) = exporter {
            if let Err(err) = coord.attach_device_exporter(exp) {
                coord.last_error = Some(err);
                coord.active = false;
                if let Some(mut b) = coord.backend.take() {
                    b.shutdown();
                }
            }
        }

        coord
    }

    /// Attaches (or replaces) the live D3D12 shared-handle exporter once `ID3D12Device` is known,
    /// initializing `ImportedResourceTable` and `PassTimelineClock` bound to its adapter LUID.
    pub fn attach_device_exporter(
        &mut self,
        exporter: Box<dyn ResourceHandleExporter>,
    ) -> Result<(), String> {
        let luid = exporter.adapter_luid();
        let table = ImportedResourceTable::new(luid)
            .map_err(|e| format!("ImportedResourceTable init failed: {e}"))?;
        let clock = PassTimelineClock::new(luid, 0)
            .map_err(|e| format!("PassTimelineClock init failed: {e}"))?;
        if let Some(mut old) = self.resource_table.take() {
            let drained = old.drain_all();
            self.evict_entries_from_backend(drained);
        }
        self.resource_table = Some(table);
        self.timeline_clock = Some(clock);
        self.exporter = Some(exporter);
        Ok(())
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active && self.backend.is_some()
    }

    /// Advances the crash breadcrumb and synchronously flushes it when a crash path
    /// is configured (zero I/O otherwise, keeping offline runs untouched).
    fn breadcrumb(phase: CrashPhase, pass_seq: u64, pso_hash: &str, binding_count: u32, resource_ptr: u64, free_vram_mb: Option<u32>) {
        crash_guard::update_breadcrumb(&crash_guard::BreadcrumbUpdate {
            phase: Some(phase),
            pass_seq: Some(pass_seq),
            pso_hash_prefix: Some(crash_guard::pso_hash_prefix_u64(pso_hash)),
            binding_count: Some(binding_count),
            resource_ptr: Some(resource_ptr),
            free_vram_mb,
        });
        crash_guard::flush_breadcrumb_if_configured();
    }

    /// Records the current free VRAM in the breadcrumb: override first, then the
    /// latest 1 Hz DXGI sample (seeded at attach and refreshed by the runtime
    /// worker via `IDXGIAdapter3::QueryVideoMemoryInfo`). `None` when nothing is
    /// known yet — per-pass paths never pay a fresh DXGI factory enumeration.
    fn current_free_vram_mb(&self) -> Option<u32> {
        if let Some(free) = self.config.vram_free_mb_override {
            crash_guard::set_free_vram_mb(free);
            return Some(free);
        }
        if let Some(sample) = crate::vram::latest_vram_sample() {
            let free = (sample.local_budget_mb - sample.local_usage_mb).max(0.0) as u64;
            let free_mb = u32::try_from(free).unwrap_or(u32::MAX);
            crash_guard::set_free_vram_mb(free_mb);
            return Some(free_mb);
        }
        None
    }

    /// DXGI VRAM headroom gate: `true` when live bridge work may proceed. Unknown
    /// VRAM (no sample yet) never blocks; a known tight budget fails closed.
    fn vram_headroom_ok(&self) -> bool {
        if self.config.min_vram_mb == 0 {
            return true;
        }
        match self.current_free_vram_mb() {
            Some(free) => crash_guard::vram_headroom_ok(free, self.config.min_vram_mb),
            None => true,
        }
    }

    /// Configured pass allowlist (empty = all eligible passes).
    pub fn pass_allowlist(&self) -> &PassAllowlist {
        &self.config.pass_allowlist
    }

    /// Records a hardening fail-closed outcome (`NativeOnly` + reason) with a
    /// receipt in `pass_receipts.json` and the matching telemetry counter.
    fn record_hardening_fallback(
        &mut self,
        req: &PassSubmissionRequest,
        pso_hash: &str,
        pass_sig: &str,
        reason: HardeningFallbackReason,
    ) -> PassCutoverOutcome {
        match reason {
            HardeningFallbackReason::LowVramHeadroom => {
                self.vram_guard_skips = self.vram_guard_skips.saturating_add(1);
            }
            HardeningFallbackReason::PassAllowlistFiltered => {
                self.pass_allowlist_filtered = self.pass_allowlist_filtered.saturating_add(1);
            }
        }
        self.native_fallback_passes += 1;
        self.push_receipt(ClientPassReceipt {
            frame_index: req.frame_index,
            pass_name: req.pass_name.clone(),
            pass_signature: pass_sig.to_owned(),
            pso_hash: pso_hash.to_owned(),
            spirv_hash: String::new(),
            e010_receipt_hash: None,
            decision: PassEligibilityC::NativeOnly,
            fallback_reason: match reason {
                HardeningFallbackReason::LowVramHeadroom => NativeFallbackReasonC::ExecutionFailed,
                HardeningFallbackReason::PassAllowlistFiltered => {
                    NativeFallbackReasonC::PassPolicyNativeOnly
                }
            },
            executed_on_vulkan: false,
            replaced_native: false,
            vulkan_gpu_ms: 0.0,
            acquire_fence_value: 0,
            signal_fence_value: 0,
            imported_resource_count: 0,
            cull_reason: None,
            hardening_reason: Some(reason),
        });
        PassCutoverOutcome::hardening(reason)
    }

    pub fn set_last_error(&mut self, err: impl Into<String>) {
        self.last_error = Some(err.into());
    }

    pub fn telemetry(&self) -> RealShaderCutoverTelemetry {
        let accepted_psos = self
            .registered_psos
            .values()
            .filter(|p| p.backend_accepted)
            .count();
        RealShaderCutoverTelemetry {
            active: self.is_active(),
            registered_psos: accepted_psos,
            skipped_mesh_psos: self.skipped_mesh_psos,
            unshared_resource_skips: self.unshared_resource_skips,
            // Live hook promotions are process-global (recorded in `hooks.rs`); they are
            // merged into the snapshot by `telemetry_snapshot()`, keeping this pure
            // coordinator telemetry deterministic for offline tests.
            promoted_shared_heaps: 0,
            shared_heap_fallbacks: 0,
            cutover_passes: self.cutover_passes,
            shadow_passes: self.shadow_passes,
            native_fallback_passes: self.native_fallback_passes,
            vis_culled_draws: self.vis_culled_draws,
            vis_culled_passes: self.vis_culled_passes,
            vram_guard_skips: self.vram_guard_skips,
            pass_allowlist_filtered: self.pass_allowlist_filtered,
            total_vulkan_gpu_ms: self.total_vulkan_gpu_ms,
            last_error: self.last_error.clone(),
        }
    }

    pub fn resource_table_stats(&self) -> Option<ResourceTableStats> {
        self.resource_table.as_ref().map(ImportedResourceTable::stats)
    }

    pub fn last_sync_token(&self) -> Option<PassSyncToken> {
        self.last_sync_token
    }

    /// Returns all retained pass receipts (Vulkan-executed + recent NativeOnly) in chronological order.
    pub fn receipts(&self) -> Vec<ClientPassReceipt> {
        let mut combined: Vec<(u64, &ClientPassReceipt)> =
            Vec::with_capacity(self.vulkan_receipts.len() + self.native_receipts.len());
        for (seq, r) in &self.vulkan_receipts {
            combined.push((*seq, r));
        }
        for (seq, r) in &self.native_receipts {
            combined.push((*seq, r));
        }
        combined.sort_unstable_by_key(|(seq, _)| *seq);
        combined.into_iter().map(|(_, r)| r.clone()).collect()
    }

    /// Records the latest `VisibilityOracle` mask for one entity so pass routing
    /// can cull only passes explicitly proven non-contributing (`VisMask::NONE`).
    pub fn set_entity_vis_mask(&mut self, entity_id: u64, mask: VisMask) {
        self.entity_vis_masks.insert(entity_id, mask);
    }

    /// Binds a pass name/path to the entity whose `VisMask` gates its culling.
    pub fn bind_pass_to_entity(&mut self, pass_name: &str, entity_id: u64) {
        self.pass_entity.insert(pass_name.to_owned(), entity_id);
    }

    /// Looks up the recorded entity mask for a pass (`None` = incomplete proof).
    fn entity_mask_for_pass(&self, req: &PassSubmissionRequest) -> Option<VisMask> {
        let entity = self
            .pass_entity
            .get(req.pass_name.as_str())
            .or_else(|| self.pass_entity.get(req.pass_path.as_str()))?;
        self.entity_vis_masks.get(entity).copied()
    }

    /// Records D3D12 resource metadata WITHOUT exporting an NT shared handle (lazy export).
    pub fn track_resource(
        &mut self,
        resource_ptr: usize,
        kind: ImportedResourceKind,
        debug_name: Option<String>,
    ) {
        self.track_resource_shared(resource_ptr, kind, true, debug_name);
    }

    /// Records D3D12 resource metadata with explicit `D3D12_HEAP_FLAG_SHARED` eligibility.
    pub fn track_resource_shared(
        &mut self,
        resource_ptr: usize,
        kind: ImportedResourceKind,
        is_shared: bool,
        debug_name: Option<String>,
    ) {
        let dxgi_format = match kind {
            ImportedResourceKind::Texture(ref tex) => tex.format.as_dxgi(),
            ImportedResourceKind::Buffer(_) => 0,
        };
        self.track_resource_with_meta(resource_ptr, 0, dxgi_format, kind, is_shared, None, debug_name);
    }

    fn track_resource_with_meta(
        &mut self,
        resource_ptr: usize,
        explicit_resource_id: u64,
        dxgi_format: u32,
        kind: ImportedResourceKind,
        is_shared: bool,
        heap_type: Option<u32>,
        debug_name: Option<String>,
    ) {
        if resource_ptr == 0 || self.tracked_resources.len() >= MAX_TRACKED_RESOURCES {
            return;
        }
        let resource_id = if explicit_resource_id != 0 {
            self.next_resource_id = self.next_resource_id.max(explicit_resource_id.saturating_add(1));
            explicit_resource_id
        } else if let Some(existing) = self.tracked_resources.get(&resource_ptr) {
            existing.resource_id
        } else {
            let id = self.next_resource_id;
            self.next_resource_id = self.next_resource_id.saturating_add(1);
            id
        };
        // A resource once observed shared stays shared: later view-based re-tracks can
        // carry heap_flags=0 (failed GetHeapProperties probe) and must never downgrade
        // a promoted resource back to unshared.
        let is_shared = is_shared
            || self
                .tracked_resources
                .get(&resource_ptr)
                .is_some_and(|e| e.is_shared);
        let heap_type = heap_type.or_else(|| {
            self.tracked_resources
                .get(&resource_ptr)
                .and_then(|e| e.heap_type)
        });
        self.tracked_resources.insert(
            resource_ptr,
            TrackedD3d12Resource {
                resource_id,
                dxgi_format,
                kind,
                is_shared,
                heap_type,
                debug_name,
                gpu_va_start: None,
                gpu_va_size: None,
            },
        );
    }

    /// Records a captured `ResourceDescRecord` lazily (metadata only, zero handle export).
    pub fn track_resource_desc(&mut self, rec: &ResourceDescRecord) {
        if let Some(kind) = resource_desc_to_imported_kind(rec) {
            self.track_resource_with_meta(
                rec.ptr,
                rec.resource_id,
                rec.dxgi_format,
                kind,
                rec.is_shared(),
                rec.heap_type,
                None,
            );
            if let Some(t) = self.tracked_resources.get_mut(&rec.ptr) {
                t.gpu_va_start = rec.gpu_va_start;
                t.gpu_va_size = rec.gpu_va_size;
            }
        }
    }

    /// Finds a tracked buffer containing GPU VA (CBV sub-allocations).
    /// Returns `(resource_ptr, byte_offset_within_buffer)`.
    pub fn find_buffer_by_va(&self, va: u64) -> Option<(usize, u64)> {
        for (ptr, t) in &self.tracked_resources {
            if let (Some(start), Some(size)) = (t.gpu_va_start, t.gpu_va_size) {
                if va >= start && va < start.saturating_add(size.max(1)) {
                    return Some((*ptr, va - start));
                }
            }
        }
        None
    }

    /// Records a CBV/SRV/UAV CPU descriptor handle -> resource mapping (the
    /// CBV/SRV/UAV heap used by descriptor-table root parameters). Mirrors
    /// `track_view_handle_with_meta` for RTV/DSV so `Set*RootDescriptorTable`
    /// GPU handles can be resolved to real resources at draw time.
    pub fn track_cbv_srv_uav_handle(
        &mut self,
        cpu_handle: usize,
        resource_ptr: usize,
        resource_id: Option<u64>,
        dxgi_format: u32,
        buffer_gpu_va: Option<u64>,
        buffer_size: Option<u32>,
    ) {
        if cpu_handle == 0 {
            return;
        }
        let resolved_id = resource_id
            .or_else(|| {
                self.tracked_resources
                    .get(&resource_ptr)
                    .map(|r| r.resource_id)
            })
            .or_else(|| {
                // Buffer VA -> resource resolution needs a VA index the
                // coordinator does not keep; CBV root buffers arrive via
                // Set*RootConstantBufferView instead. Fail closed (None).
                let _ = buffer_gpu_va;
                None
            });
        let resolved_fmt = if dxgi_format != 0 {
            dxgi_format
        } else {
            self.tracked_resources
                .get(&resource_ptr)
                .map(|r| r.dxgi_format)
                .unwrap_or(0)
        };
        if self.cbv_srv_uav_targets.len() < MAX_TRACKED_RESOURCES
            || self.cbv_srv_uav_targets.contains_key(&cpu_handle)
        {
            self.cbv_srv_uav_targets.insert(
                cpu_handle,
                TrackedViewTarget {
                    resource_ptr,
                    resource_id: resolved_id,
                    dxgi_format: resolved_fmt,
                },
            );
        }
        // Bounded live diagnostic (first 24): proves table-resource capture.
        {
            static TABLE_TRACK_LOG: AtomicU64 = AtomicU64::new(0);
            let n = TABLE_TRACK_LOG.fetch_add(1, Ordering::AcqRel);
            if n < 24 {
                eprintln!(
                    "asa-client-prof real_shader_cutover: track_cbv_srv_uav cpu={cpu_handle:#x} res={resource_ptr:#x} buf_va={buffer_gpu_va:?} targets={} heaps={}",
                    self.cbv_srv_uav_targets.len(),
                    self.descriptor_heaps.len()
                );
            }
        }
        if buffer_gpu_va.is_some() || buffer_size.is_some() {
            self.cbv_srv_uav_ranges.insert(cpu_handle, (buffer_gpu_va, buffer_size));
        }
    }

    /// Records a descriptor heap's CPU/GPU start handles and per-descriptor
    /// increment so GPU descriptor-table handles resolve to heap slots.
    /// GPU handles are NOT CPU-based: slot math uses the GPU base, then maps
    /// back to the CPU handle for target lookup.
    pub fn track_descriptor_heap(
        &mut self,
        heap_ptr: usize,
        cpu_start: usize,
        gpu_start: usize,
        increment: u32,
        is_sampler: bool,
    ) {
        if cpu_start == 0 || increment == 0 {
            return;
        }
        self.descriptor_heaps.insert(
            cpu_start,
            TrackedDescriptorHeap {
                heap_ptr,
                gpu_start,
                increment,
                is_sampler,
            },
        );
    }

    /// Resolves a GPU descriptor handle to a tracked resource pointer.
    /// Returns `None` for unknown heaps/slots (fail closed).
    pub fn resolve_table_resource_ptr(&self, gpu_handle: usize) -> Option<usize> {
        self.resolve_table_slot(gpu_handle, 0).map(|(p, _)| p)
    }

    /// Resolves table entry `entry_idx` (0-based from the table base GPU handle)
    /// to `(resource_ptr, byte_offset)`. CBV entries resolve by buffer GPU VA
    /// when no resource ptr was captured.
    pub fn resolve_table_slot(&self, table_base_gpu: usize, entry_idx: u32) -> Option<(usize, u64)> {
        for (cpu_base, heap) in &self.descriptor_heaps {
            if heap.is_sampler {
                continue;
            }
            let (gpu_lo, gpu_hi) = if heap.gpu_start != 0 {
                (
                    heap.gpu_start,
                    heap.gpu_start.saturating_add(1_000_000 * heap.increment as usize),
                )
            } else {
                (*cpu_base, cpu_base.saturating_add(1_000_000 * heap.increment as usize))
            };
            if table_base_gpu < gpu_lo || table_base_gpu >= gpu_hi {
                continue;
            }
            let base_slot = (table_base_gpu - gpu_lo) / heap.increment as usize;
            let slot = base_slot.saturating_add(entry_idx as usize);
            if slot > 1_000_000 {
                continue;
            }
            let cpu = cpu_base.saturating_add(slot * heap.increment as usize);
            if let Some(t) = self.cbv_srv_uav_targets.get(&cpu) {
                if t.resource_ptr != 0 {
                    return Some((t.resource_ptr, 0));
                }
                if let Some(Some(va)) = self.cbv_srv_uav_ranges.get(&cpu).map(|r| r.0) {
                    if let Some(found) = self.find_buffer_by_va(va) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }

    /// Records an RTV/DSV CPU descriptor handle -> resource pointer mapping.
    pub fn track_view_handle(&mut self, cpu_handle: usize, resource_ptr: usize, is_dsv: bool) {
        self.track_view_handle_with_meta(cpu_handle, resource_ptr, None, 0, is_dsv);
    }

    /// Records an RTV/DSV CPU descriptor handle along with its resolved `resource_id` and `dxgi_format`
    /// so Shipping UE 5.8.3 synthetic pass naming matches `d3d12_capture` (`rt_<fmt>_<res_id>`).
    pub fn track_view_handle_with_meta(
        &mut self,
        cpu_handle: usize,
        resource_ptr: usize,
        resource_id: Option<u64>,
        dxgi_format: u32,
        is_dsv: bool,
    ) {
        if cpu_handle == 0 || (resource_ptr == 0 && dxgi_format == 0) {
            return;
        }
        let resolved_id = resource_id.or_else(|| {
            self.tracked_resources
                .get(&resource_ptr)
                .map(|r| r.resource_id)
        });
        let resolved_fmt = if dxgi_format != 0 {
            dxgi_format
        } else {
            self.tracked_resources
                .get(&resource_ptr)
                .map(|r| r.dxgi_format)
                .unwrap_or(0)
        };
        let map = if is_dsv { &mut self.dsv_targets } else { &mut self.rtv_targets };
        if map.len() < MAX_TRACKED_RESOURCES || map.contains_key(&cpu_handle) {
            map.insert(
                cpu_handle,
                TrackedViewTarget {
                    resource_ptr,
                    resource_id: resolved_id,
                    dxgi_format: resolved_fmt,
                },
            );
        }
    }

    /// Evicts Vulkan-side imported handles BEFORE dropping the owning Win32 NT handles (`0` leaks).
    fn evict_entries_from_backend(&mut self, entries: Vec<ImportedResourceEntry<u64>>) {
        if let Some(backend) = self.backend.as_mut() {
            for entry in &entries {
                let _ = backend.evict_resource(entry.shared.resource_id);
            }
        }
        drop(entries);
    }

    /// Evicts copied-snapshot resource ids that never entered `resource_table`.
    fn evict_entries_from_backend_ids(&mut self, ids: &[u64]) {
        if let Some(backend) = self.backend.as_mut() {
            for &id in ids {
                let _ = backend.evict_resource(id);
            }
        }
    }

    /// Invalidates a destroyed/recreated D3D12 resource and closes its Vulkan + Win32 handles immediately.
    pub fn invalidate_resource(&mut self, resource_ptr: usize) {
        self.tracked_resources.remove(&resource_ptr);
        if let Some(entry) = self
            .resource_table
            .as_mut()
            .and_then(|t| t.invalidate(resource_ptr as u64))
        {
            self.evict_entries_from_backend(vec![entry]);
        }
    }

    /// Configures or promotes cutover policy for `(pass_signature, pso_hash)`.
    /// If the PSO is already registered and backend is active, forwards the updated policy to `'ARKV'`.
    pub fn configure_pass_policy(&mut self, policy: PassPolicySpec) -> Result<(), String> {
        let key = (policy.pass_signature.clone(), policy.pso_hash.clone());
        let pso_hash = policy.pso_hash.clone();
        self.auto_shadow_policies.remove(&key);
        self.policies.insert(key, policy.clone());
        if let Some(existing) = self.registered_psos.get(&pso_hash).map(|p| p.input.clone()) {
            return self.push_pso_to_backend(&existing, Some(&policy));
        }
        Ok(())
    }

    /// Registers a D3D12 PSO + real DXIL/RTS0 bytecode with the `'ARKV'` backend.
    pub fn register_pso(&mut self, input: PsoRegistrationInput) -> Result<(), String> {
        if input.pso_ptr != 0 {
            self.pso_ptr_to_hash.insert(input.pso_ptr, input.pso_hash.clone());
        }
        let matching_policy = self
            .policies
            .values()
            .find(|p| p.pso_hash == input.pso_hash)
            .cloned();
        self.registered_psos.insert(
            input.pso_hash.clone(),
            RegisteredClientPso {
                input: input.clone(),
                backend_accepted: false,
            },
        );
        self.push_pso_to_backend(&input, matching_policy.as_ref())
    }

    fn push_pso_to_backend(
        &mut self,
        input: &PsoRegistrationInput,
        policy: Option<&PassPolicySpec>,
    ) -> Result<(), String> {
        if !self.is_active() {
            return Err("real_shader_cutover inactive".into());
        }
        let Some(backend) = self.backend.as_mut() else {
            return Err("ark_vk_pipeline backend missing".into());
        };
        if backend.abi_version() != PIPELINE_ABI_VERSION {
            let msg = format!(
                "ark_vk_pipeline ABI mismatch during register_pso: got {}, expected {PIPELINE_ABI_VERSION}",
                backend.abi_version()
            );
            self.last_error = Some(msg.clone());
            self.active = false;
            return Err(msg);
        }

        let mut rt_fmts = [0u32; 8];
        let rt_count = input.rt_formats.len().min(8);
        rt_fmts[..rt_count].copy_from_slice(&input.rt_formats[..rt_count]);

        let (pass_sig, desired_elig, e010) = match policy {
            Some(pol) => (
                pol.pass_signature.as_str(),
                pol.desired_eligibility as u32,
                pol.e010_receipt.as_ref(),
            ),
            None => ("", PassEligibilityC::NativeOnly as u32, None),
        };
        let e010_hash = e010.map(|r| r.receipt_hash.as_str()).unwrap_or("");

        let desc = ArkVkPsoRegistrationC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            pso_kind: pso_kind_to_ark_vk(input.kind),
            rt_count: rt_count as u32,
            rt_dxgi_formats: rt_fmts,
            dsv_dxgi_format: input.dsv_format.unwrap_or(0),
            sample_count: input.sample_count.max(1),
            desired_eligibility: desired_elig,
            e010_pixel_exact: u32::from(e010.is_some_and(|r| r.pixel_exact)),
            e010_delta_e_mean: e010.map_or(0.0, |r| r.delta_e_mean),
            e010_delta_e_max: e010.map_or(0.0, |r| r.delta_e_max),
            e010_ssim: e010.map_or(0.0, |r| r.ssim),
            e010_failing_tiles: e010.map_or(0, |r| r.failing_tiles),
            flags: 0,
            pso_hash_utf8: slice_ptr(input.pso_hash.as_bytes()),
            pso_hash_len: input.pso_hash.len() as u64,
            pass_signature_utf8: slice_ptr(pass_sig.as_bytes()),
            pass_signature_len: pass_sig.len() as u64,
            e010_receipt_hash_utf8: slice_ptr(e010_hash.as_bytes()),
            e010_receipt_hash_len: e010_hash.len() as u64,
            vs_or_cs_dxil: slice_ptr(&input.vs_or_cs_dxil),
            vs_or_cs_dxil_len: input.vs_or_cs_dxil.len() as u64,
            ps_dxil: slice_ptr(&input.ps_dxil),
            ps_dxil_len: input.ps_dxil.len() as u64,
            root_sig_rts0: slice_ptr(&input.root_sig_rts0),
            root_sig_rts0_len: input.root_sig_rts0.len() as u64,
        };

        Self::breadcrumb(CrashPhase::RegisterPso, 0, &input.pso_hash, 0, 0, None);
        let rc = backend.register_pso(&desc);
        if rc == ARK_VK_OK {
            if let Some(entry) = self.registered_psos.get_mut(&input.pso_hash) {
                entry.backend_accepted = true;
            }
            Ok(())
        } else {
            if let Some(entry) = self.registered_psos.get_mut(&input.pso_hash) {
                entry.backend_accepted = false;
            }
            let msg = format!("ark_vk_pipeline_register_pso({}) failed rc={rc}", input.pso_hash);
            // Expected fail-closed rejection of unsupported Nanite Mesh PSOs (rc = ARK_VK_ERR_PSO_MAP):
            // track separately in `skipped_mesh_psos` so healthy runs keep `last_error: null`.
            if input.kind == PsoKind::Mesh && rc == ARK_VK_ERR_PSO_MAP {
                self.skipped_mesh_psos = self.skipped_mesh_psos.saturating_add(1);
            } else {
                self.last_error = Some(msg.clone());
            }
            Err(msg)
        }
    }

    /// Opt-in live `ShadowVerify` gate: active only after `world_active` has been true for
    /// `shadow_min_world_frames` consecutive Present frames.
    #[inline]
    pub fn is_shadow_ready(&self) -> bool {
        self.config.shadow_mode
            && self.config.max_shadow_passes_per_frame > 0
            && self.world_active
            && self.world_active_frames >= self.config.shadow_min_world_frames
    }

    /// True when the next routed pass could plausibly execute on Vulkan (live
    /// shadow armed, or an explicit policy exists). Consulted inside
    /// `submit_pass` routing — where the coordinator lock is already held —
    /// never from the D3D12 draw hooks (their zero-lock atomic fast path is
    /// load-bearing: Present holds a reentrancy guard while calling here,
    /// so a hook-side lock would self-deadlock the render thread).
    #[inline]
    pub fn vulkan_may_execute(&self) -> bool {
        self.is_active() && (self.is_shadow_ready() || !self.policies.is_empty())
    }

    /// Cross-API sync gate, consulted inside `submit_pass` routing (lock
    /// already held) before any Vulkan submit: `true` unless the hooks'
    /// zero-lock state positively reports "D3D12 GPU not proven quiet".
    /// Fail-open is correct: with no signalled queue there is no cross-API
    /// writer to race, and the bridge's bounded seed copy degrades to
    /// CLEAR on any residual stall instead of hanging.
    pub fn vulkan_sync_gate_open(&self) -> bool {
        !sync_gate_not_quiet()
    }

    /// Phase 2 · Track 3e: prove D3D12 GPU quiescence *at this pass*, not
    /// only at Present. `true` immediately when the Present-time gate is
    /// already open; otherwise runs the hooks' bounded per-queue fence flush
    /// (`prove_d3d12_queues_quiet_now`) over exactly the fence values
    /// signalled up to this draw and reports its verdict. Mid-frame
    /// `ExecuteCommandLists` submissions therefore no longer hold passes
    /// `seq=4..60` native for the rest of the frame — the flush either
    /// proves the queue quiet (same proof as the Present gate) or the caller
    /// fails closed to native before any handle export or Vulkan submit.
    /// Offline (non-Windows) there are no queues to flush, so this reduces
    /// to the atomic gate.
    #[cfg(windows)]
    pub fn prove_d3d12_quiet_before_vulkan(&self) -> bool {
        self.vulkan_sync_gate_open()
            || crate::d3d12_capture::hooks::prove_d3d12_queues_quiet_now()
    }

    #[cfg(not(windows))]
    pub fn prove_d3d12_quiet_before_vulkan(&self) -> bool {
        self.vulkan_sync_gate_open()
    }

    /// Lazily promotes an eligible Graphics/Compute PSO to `PassEligibilityC::ShadowVerify` on
    /// `ark_vk_pipeline.dll` without ever setting fatal `last_error` on expected compile/mapping
    /// failures. Returns `Ok(true)` if promoted, `Ok(false)` if deferred for this frame's compile
    /// budget, or `Err(reason)` if permanently ineligible for shadow execution.
    fn try_promote_for_shadow_verify(
        &mut self,
        input: &PsoRegistrationInput,
        pass_sig: &str,
    ) -> Result<bool, NativeFallbackReasonC> {
        if !self.vram_headroom_ok() {
            self.vram_guard_skips = self.vram_guard_skips.saturating_add(1);
            return Err(NativeFallbackReasonC::ExecutionFailed);
        }
        if self.shadow_rejected_psos.contains(&input.pso_hash) {
            return Err(NativeFallbackReasonC::PipelineCreationFailed);
        }
        if self.shadow_compile_attempts_this_frame
            >= shadow_compile_budget(self.config.max_shadow_passes_per_frame)
        {
            return Ok(false);
        }
        let Some(backend) = self.backend.as_mut() else {
            return Err(NativeFallbackReasonC::ExecutionFailed);
        };
        if backend.abi_version() != PIPELINE_ABI_VERSION {
            let msg = format!(
                "ark_vk_pipeline ABI mismatch during shadow promote: got {}, expected {PIPELINE_ABI_VERSION}",
                backend.abi_version()
            );
            self.last_error = Some(msg);
            self.active = false;
            return Err(NativeFallbackReasonC::ExecutionFailed);
        }
        self.shadow_compile_attempts_this_frame =
            self.shadow_compile_attempts_this_frame.saturating_add(1);

        let mut rt_fmts = [0u32; 8];
        let rt_count = input.rt_formats.len().min(8);
        rt_fmts[..rt_count].copy_from_slice(&input.rt_formats[..rt_count]);

        let desc = ArkVkPsoRegistrationC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            pso_kind: pso_kind_to_ark_vk(input.kind),
            rt_count: rt_count as u32,
            rt_dxgi_formats: rt_fmts,
            dsv_dxgi_format: input.dsv_format.unwrap_or(0),
            sample_count: input.sample_count.max(1),
            desired_eligibility: PassEligibilityC::ShadowVerify as u32,
            e010_pixel_exact: 0,
            e010_delta_e_mean: 0.0,
            e010_delta_e_max: 0.0,
            e010_ssim: 0.0,
            e010_failing_tiles: 0,
            flags: 0,
            pso_hash_utf8: slice_ptr(input.pso_hash.as_bytes()),
            pso_hash_len: input.pso_hash.len() as u64,
            pass_signature_utf8: slice_ptr(pass_sig.as_bytes()),
            pass_signature_len: pass_sig.len() as u64,
            e010_receipt_hash_utf8: core::ptr::null(),
            e010_receipt_hash_len: 0,
            vs_or_cs_dxil: slice_ptr(&input.vs_or_cs_dxil),
            vs_or_cs_dxil_len: input.vs_or_cs_dxil.len() as u64,
            ps_dxil: slice_ptr(&input.ps_dxil),
            ps_dxil_len: input.ps_dxil.len() as u64,
            root_sig_rts0: slice_ptr(&input.root_sig_rts0),
            root_sig_rts0_len: input.root_sig_rts0.len() as u64,
        };

        Self::breadcrumb(CrashPhase::RegisterPso, 0, &input.pso_hash, 0, 0, None);
        let rc = backend.register_pso(&desc);
        if rc == ARK_VK_OK {
            let key = (pass_sig.to_owned(), input.pso_hash.clone());
            self.policies.insert(
                key.clone(),
                PassPolicySpec {
                    pass_signature: pass_sig.to_owned(),
                    pso_hash: input.pso_hash.clone(),
                    desired_eligibility: PassEligibilityC::ShadowVerify,
                    e010_receipt: None,
                },
            );
            self.auto_shadow_policies.insert(key);
            Ok(true)
        } else {
            self.shadow_rejected_psos.insert(input.pso_hash.clone());
            let reason = match rc {
                ARK_VK_ERR_SPIRV_INVALID => NativeFallbackReasonC::SpirvValidationFailed,
                ARK_VK_ERR_SHADER_TRANSLATE => NativeFallbackReasonC::PsoTranslationFailed,
                ARK_VK_ERR_PSO_MAP => NativeFallbackReasonC::PipelineCreationFailed,
                _ => NativeFallbackReasonC::ExecutionFailed,
            };
            Err(reason)
        }
    }

    /// Deterministic Shipping UE 5.8.3 pass naming when PIX `BeginEvent`/`EndEvent` markers are
    /// stripped, reusing `d3d12_capture::format_dxgi_token` (`rt_<fmt>_<res_id>`,
    /// `dsv_<fmt>_<res_id>`, `compute_<pso_short>`, `gfx_<pso_short>`).
    fn synthetic_pass_name(
        &self,
        op: DrawOpKind,
        pso_ptr: usize,
        rtvs: &[usize],
        dsv: Option<usize>,
    ) -> String {
        let pso_hash = self.pso_ptr_to_hash.get(&pso_ptr).map(String::as_str);
        let pso_input = pso_hash
            .and_then(|h| self.registered_psos.get(h))
            .map(|p| &p.input);

        if op.is_compute() {
            if let Some(h) = pso_hash.filter(|s| !s.is_empty()) {
                return format!("compute_{}", &h[..h.len().min(8)]);
            }
            if pso_ptr != 0 {
                return format!("compute_ptr_{pso_ptr:x}");
            }
            return "compute_unscoped".to_owned();
        }
        if let Some(rtv0) = rtvs.first().copied().filter(|&h| h != 0) {
            let target = self.rtv_targets.get(&rtv0);
            let tracked = target
                .map(|t| t.resource_ptr)
                .and_then(|ptr| self.tracked_resources.get(&ptr));
            let fmt = target
                .map(|t| t.dxgi_format)
                .filter(|&f| f != 0)
                .or_else(|| tracked.map(|r| r.dxgi_format).filter(|&f| f != 0))
                .or_else(|| {
                    pso_input
                        .and_then(|p| p.rt_formats.first().copied())
                        .filter(|&f| f != 0)
                })
                .unwrap_or(0);
            let fmt_tok = format_dxgi_token(fmt);
            let res_id = target
                .and_then(|t| t.resource_id)
                .or_else(|| tracked.map(|r| r.resource_id));
            if let Some(id) = res_id {
                return format!("rt_{fmt_tok}_{id}");
            }
            return format!("rt_{fmt_tok}_h{rtv0:x}");
        }
        if let Some(dsv_h) = dsv.filter(|&h| h != 0) {
            let target = self.dsv_targets.get(&dsv_h);
            let tracked = target
                .map(|t| t.resource_ptr)
                .and_then(|ptr| self.tracked_resources.get(&ptr));
            let fmt = target
                .map(|t| t.dxgi_format)
                .filter(|&f| f != 0)
                .or_else(|| tracked.map(|r| r.dxgi_format).filter(|&f| f != 0))
                .or_else(|| pso_input.and_then(|p| p.dsv_format).filter(|&f| f != 0))
                .unwrap_or(0);
            let fmt_tok = format_dxgi_token(fmt);
            let res_id = target
                .and_then(|t| t.resource_id)
                .or_else(|| tracked.map(|r| r.resource_id));
            if let Some(id) = res_id {
                return format!("dsv_{fmt_tok}_{id}");
            }
            return format!("dsv_{fmt_tok}_h{dsv_h:x}");
        }
        if let Some(h) = pso_hash.filter(|s| !s.is_empty()) {
            return format!("gfx_{}", &h[..h.len().min(8)]);
        }
        "<unscoped>".to_owned()
    }

    // -------------------------------------------------------------------------
    // Command-List RDG Pass Tracking
    // -------------------------------------------------------------------------

    pub fn on_cl_reset(&mut self, cl_id: usize, initial_pso_ptr: usize) {
        self.cmd_lists.remove(&cl_id);
        if initial_pso_ptr != 0 {
            self.cmd_lists.entry(cl_id).or_default().bound_pso_ptr = initial_pso_ptr;
        }
    }

    pub fn on_cl_begin_event(&mut self, cl_id: usize, name: &str) {
        let label = if name.is_empty() { "<unnamed>" } else { name };
        self.cmd_lists
            .entry(cl_id)
            .or_default()
            .pass_stack
            .push(label.to_owned());
    }

    pub fn on_cl_end_event(&mut self, cl_id: usize) {
        if let Some(state) = self.cmd_lists.get_mut(&cl_id) {
            state.pass_stack.pop();
            state.bound_resource_ptrs.clear();
        }
    }

    pub fn on_cl_set_pipeline_state(&mut self, cl_id: usize, pso_ptr: usize) {
        self.cmd_lists.entry(cl_id).or_default().bound_pso_ptr = pso_ptr;
    }

    pub fn on_cl_om_set_render_targets(
        &mut self,
        cl_id: usize,
        rtv_handles: &[usize],
        dsv_handle: Option<usize>,
    ) {
        let state = self.cmd_lists.entry(cl_id).or_default();
        state.bound_rtvs.clear();
        state.bound_rtvs.extend_from_slice(rtv_handles);
        state.bound_dsv = dsv_handle;
    }

    pub fn on_cl_set_root_32bit_constants(
        &mut self,
        cl_id: usize,
        is_compute: bool,
        _param_index: u32,
        dest_offset: u32,
        values: &[u32],
    ) {
        let state = self.cmd_lists.entry(cl_id).or_default();
        let dst = if is_compute {
            &mut state.comp_push_consts
        } else {
            &mut state.gfx_push_consts
        };
        let start = (dest_offset as usize).min(MAX_PUSH_CONST_LEN / 4);
        let end = start.saturating_add(values.len()).min(MAX_PUSH_CONST_LEN / 4);
        if dst.len() < end {
            dst.resize(end, 0);
        }
        let copy_n = end.saturating_sub(start);
        dst[start..end].copy_from_slice(&values[..copy_n]);
    }

    /// Records a root-signature blob by pointer (`CreateRootSignature`).
    pub fn track_root_signature(&mut self, rs_ptr: usize, blob: &[u8]) {
        if rs_ptr == 0 || blob.is_empty() || blob.len() > 1_048_576 {
            return;
        }
        self.root_sig_blobs.insert(rs_ptr, blob.to_vec());
    }

    pub fn on_cl_set_root_signature(&mut self, cl_id: usize, is_compute: bool, rs_ptr: usize) {
        let state = self.cmd_lists.entry(cl_id).or_default();
        if is_compute {
            state.comp_root_buffers.clear();
            state.comp_root_tables.clear();
            state.comp_root_sig_ptr = rs_ptr;
        } else {
            state.gfx_root_buffers.clear();
            state.gfx_root_tables.clear();
            state.gfx_root_sig_ptr = rs_ptr;
        }
    }

    /// Records a `Set*RootDescriptorTable(root_param_index, gpu_handle)` call.
    pub fn on_cl_set_root_descriptor_table(
        &mut self,
        cl_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        gpu_handle: usize,
    ) {
        if gpu_handle == 0 {
            return;
        }
        let state = self.cmd_lists.entry(cl_id).or_default();
        if kind.is_compute() {
            state.comp_root_tables.insert(root_param_index, gpu_handle);
        } else {
            state.gfx_root_tables.insert(root_param_index, gpu_handle);
        }
    }

    pub fn on_cl_set_root_va(
        &mut self,
        cl_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        resource_ptr: usize,
        byte_offset: u64,
        range_bytes: u64,
    ) {
        self.on_cl_set_root_va_with_cpu(
            cl_id, kind, root_param_index, resource_ptr, byte_offset, range_bytes, 0,
        );
    }

    /// [`on_cl_set_root_va`] plus the live CPU pointer for CPU-visible
    /// UPLOAD-heap buffers (snapshotted at submit time; see
    /// `import_copied_root_buffer`).
    pub fn on_cl_set_root_va_with_cpu(
        &mut self,
        cl_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        resource_ptr: usize,
        byte_offset: u64,
        range_bytes: u64,
        cpu_data_ptr: usize,
    ) {
        if resource_ptr == 0 {
            return;
        }
        let state = self.cmd_lists.entry(cl_id).or_default();
        let rec = BoundRootBuffer {
            kind,
            root_param_index,
            resource_ptr,
            byte_offset,
            range_bytes,
            cpu_data_ptr,
        };
        if kind.is_compute() {
            state.comp_root_buffers.insert(root_param_index, rec);
        } else {
            state.gfx_root_buffers.insert(root_param_index, rec);
        }
        if state.bound_resource_ptrs.len() < 128 {
            state.bound_resource_ptrs.insert(resource_ptr);
        }
    }

    pub fn on_cl_set_vertex_buffer(
        &mut self,
        cl_id: usize,
        slot: u32,
        resource_ptr: usize,
        byte_offset: u64,
        size_bytes: u64,
        stride_bytes: u32,
    ) {
        let state = self.cmd_lists.entry(cl_id).or_default();
        if resource_ptr == 0 {
            state.vertex_buffers.remove(&slot);
            return;
        }
        state.vertex_buffers.insert(
            slot,
            BoundVertexBuffer {
                slot,
                resource_ptr,
                byte_offset,
                size_bytes,
                stride_bytes,
            },
        );
        if state.bound_resource_ptrs.len() < 128 {
            state.bound_resource_ptrs.insert(resource_ptr);
        }
    }

    pub fn on_cl_set_index_buffer(&mut self, cl_id: usize, binding: Option<BoundIndexBuffer>) {
        let state = self.cmd_lists.entry(cl_id).or_default();
        state.index_buffer = binding;
        if let Some(ib) = binding {
            if ib.resource_ptr != 0 && state.bound_resource_ptrs.len() < 128 {
                state.bound_resource_ptrs.insert(ib.resource_ptr);
            }
        }
    }

    pub fn on_cl_bind_resource_ptr(&mut self, cl_id: usize, resource_ptr: usize) {
        if resource_ptr == 0 {
            return;
        }
        let state = self.cmd_lists.entry(cl_id).or_default();
        if state.bound_resource_ptrs.len() < 128 {
            state.bound_resource_ptrs.insert(resource_ptr);
        }
    }

    /// Routes a draw/dispatch call on a hooked D3D12 command list.
    /// Returns [`PassCutoverOutcome`]; native D3D12 may be skipped ONLY when `replaced_native == true`.
    pub fn on_cl_draw_or_dispatch(
        &mut self,
        cl_id: usize,
        op: DrawOpKind,
        args: [u32; 4],
    ) -> PassCutoverOutcome {
        let (
            explicit_name,
            explicit_path,
            pso_ptr,
            rtvs,
            dsv,
            mut res_ptrs,
            root_buffers,
            vertex_buffers,
            index_buffer,
            push_words,
            root_tables,
            root_sig_ptr,
        ) = {
            let Some(state) = self.cmd_lists.get(&cl_id) else {
                let fallback_name = if op.is_compute() {
                    "compute_unscoped".to_owned()
                } else {
                    "<unscoped>".to_owned()
                };
                return self.submit_pass(PassSubmissionRequest {
                    frame_index: self.current_frame,
                    pass_name: fallback_name.clone(),
                    pass_path: fallback_name,
                    pass_signature_override: None,
                    pso_ptr: 0,
                    pso_hash_override: None,
                    op,
                    width: 64,
                    height: 64,
                    args,
                    push_constants: Vec::new(),
                    referenced_resource_ptrs: Vec::new(),
                    root_buffers: Vec::new(),
                    vertex_buffers: Vec::new(),
                    index_buffer: None,
                    rtv_resource_ptrs: Vec::new(),
                    dsv_resource_ptr: None,
                    root_tables: std::collections::BTreeMap::new(),
                    root_sig_rts0_cl: Vec::new(),
                });
            };
            let explicit_name = state.pass_stack.last().cloned();
            let explicit_path = (!state.pass_stack.is_empty()).then(|| state.pass_stack.join("/"));
            let push_words = if op.is_compute() {
                state.comp_push_consts.clone()
            } else {
                state.gfx_push_consts.clone()
            };
            let root_buffers: Vec<BoundRootBuffer> = if op.is_compute() {
                state.comp_root_buffers.values().copied().collect()
            } else {
                state.gfx_root_buffers.values().copied().collect()
            };
            let vertex_buffers: Vec<BoundVertexBuffer> = if op.is_compute() {
                Vec::new()
            } else {
                state.vertex_buffers.values().copied().collect()
            };
            let index_buffer = if op.is_compute() {
                None
            } else {
                state.index_buffer
            };
            let root_tables: std::collections::BTreeMap<u32, usize> = if op.is_compute() {
                state.comp_root_tables.clone()
            } else {
                state.gfx_root_tables.clone()
            };
            let root_sig_ptr = if op.is_compute() {
                state.comp_root_sig_ptr
            } else {
                state.gfx_root_sig_ptr
            };
            (
                explicit_name,
                explicit_path,
                state.bound_pso_ptr,
                state.bound_rtvs.clone(),
                state.bound_dsv,
                state.bound_resource_ptrs.iter().copied().collect::<Vec<_>>(),
                root_buffers,
                vertex_buffers,
                index_buffer,
                push_words,
                root_tables,
                root_sig_ptr,
            )
        };

        let (pass_name, pass_path) = match (explicit_name, explicit_path) {
            (Some(name), Some(path)) => (name, path),
            _ => {
                let synth = self.synthetic_pass_name(op, pso_ptr, &rtvs, dsv);
                (synth.clone(), synth)
            }
        };

        let mut width = 64u32;
        let mut height = 64u32;
        let mut rtv_resource_ptrs = Vec::with_capacity(rtvs.len());
        for (rt_idx, &rtv) in rtvs.iter().enumerate() {
            if let Some(target) = self.rtv_targets.get(&rtv) {
                let res_ptr = target.resource_ptr;
                if res_ptr != 0 {
                    rtv_resource_ptrs.push((rt_idx as u32, res_ptr));
                    if !res_ptrs.contains(&res_ptr) {
                        res_ptrs.push(res_ptr);
                    }
                    if width == 64 && height == 64 {
                        if let Some(TrackedD3d12Resource {
                            kind: ImportedResourceKind::Texture(tex),
                            ..
                        }) = self.tracked_resources.get(&res_ptr)
                        {
                            width = tex.width;
                            height = tex.height;
                        }
                    }
                }
            }
        }
        let mut dsv_resource_ptr = None;
        if let Some(dsv_h) = dsv {
            if let Some(target) = self.dsv_targets.get(&dsv_h) {
                let res_ptr = target.resource_ptr;
                if res_ptr != 0 {
                    dsv_resource_ptr = Some(res_ptr);
                    if !res_ptrs.contains(&res_ptr) {
                        res_ptrs.push(res_ptr);
                    }
                }
            }
        }
        for rb in &root_buffers {
            if rb.resource_ptr != 0 && !res_ptrs.contains(&rb.resource_ptr) {
                res_ptrs.push(rb.resource_ptr);
            }
        }
        for vb in &vertex_buffers {
            if vb.resource_ptr != 0 && !res_ptrs.contains(&vb.resource_ptr) {
                res_ptrs.push(vb.resource_ptr);
            }
        }
        if let Some(ib) = index_buffer {
            if ib.resource_ptr != 0 && !res_ptrs.contains(&ib.resource_ptr) {
                res_ptrs.push(ib.resource_ptr);
            }
        }

        let mut push_bytes = Vec::with_capacity((push_words.len() * 4).min(MAX_PUSH_CONST_LEN));
        for w in push_words {
            if push_bytes.len() + 4 > MAX_PUSH_CONST_LEN {
                break;
            }
            push_bytes.extend_from_slice(&w.to_le_bytes());
        }

        self.submit_pass(PassSubmissionRequest {
            frame_index: self.current_frame,
            pass_name,
            pass_path,
            pass_signature_override: None,
            pso_ptr,
            pso_hash_override: None,
            op,
            width,
            height,
            args,
            push_constants: push_bytes,
            referenced_resource_ptrs: res_ptrs,
            root_buffers,
            vertex_buffers,
            index_buffer,
            rtv_resource_ptrs,
            dsv_resource_ptr,
            root_tables,
            root_sig_rts0_cl: self
                .root_sig_blobs
                .get(&root_sig_ptr)
                .cloned()
                .unwrap_or_default(),
        })
    }

    // -------------------------------------------------------------------------
    // Core Fail-Closed Pass Routing, Lazy Resource Export & Timeline Sync
    // -------------------------------------------------------------------------

    /// Drains shadow-executed passes awaiting post-draw native RT readbacks.
    pub fn take_pending_native_readbacks(&mut self) -> Vec<PendingNativeReadback> {
        std::mem::take(&mut self.pending_native_readbacks)
    }

    pub fn submit_pass(&mut self, req: PassSubmissionRequest) -> PassCutoverOutcome {
        // Arm seq counting at the first shadow-eligible routed pass. In live
        // ShadowVerify mode passes routed before world settlement can never
        // execute, so counting them would spend ladder rungs (`seq=0..N`) on
        // passes that always fall back natively. With an explicit policy but
        // no shadow mode, counting starts immediately (offline tests).
        if !self.allowlist_seq_armed
            && (!self.config.shadow_mode || self.is_shadow_ready() || !self.policies.is_empty())
        {
            self.allowlist_seq_armed = true;
        }
        if self.allowlist_seq_armed {
            self.current_pass_seq = self.allowlist_next_seq;
            self.allowlist_next_seq = self.allowlist_next_seq.saturating_add(1);
        }
        let pso_hash = req
            .pso_hash_override
            .clone()
            .or_else(|| self.pso_ptr_to_hash.get(&req.pso_ptr).cloned())
            .unwrap_or_default();

        // 0. Opt-in `[!CanSee] -> Zero Work` GPU cull (`ASA_REAL_SHADER_VIS_CULL=1`,
        //    default OFF). Runs before any backend/PSO/policy work so culled
        //    submissions cost zero Vulkan submits and zero handle exports, and a
        //    `ShadowVerify` cull keeps `replaced_native == false` (native D3D12
        //    still executes the genuinely-zero work untouched). Protected
        //    categories (Slate/post/sky/water/Lumen/Nanite) fail closed to Keep
        //    inside `GpuPassVisCuller` — visible features are never disabled.
        if self.config.vis_cull {
            let category = classify_gpu_pass_category(&req.pass_name, &req.pass_path, gpu_op_kind(req.op));
            let mask = self.entity_mask_for_pass(&req);
            let probe = GpuWorkProbe {
                frame_index: req.frame_index,
                pass_name: req.pass_name.clone(),
                pass_path: req.pass_path.clone(),
                category,
                op: gpu_op_kind(req.op),
                args: req.args,
                push_constants: req.push_constants.clone(),
                width: req.width,
                height: req.height,
                resource_ptrs: req.referenced_resource_ptrs.iter().map(|&p| p as u64).collect(),
                vis_mask: mask,
                shadow_receiver_intersects: mask.is_some_and(|m| m.contains(VisMask::SHADOW)),
                is_clear_or_noop: is_clear_or_noop_pass(&req.pass_name, &req.pass_path),
            };
            if let GpuVisDecision::Cull(reason) = self.vis_culler.evaluate(&probe) {
                let is_draw = matches!(req.op, DrawOpKind::DrawInstanced | DrawOpKind::DrawIndexedInstanced);
                match reason {
                    GpuCullReason::ZeroInstance | GpuCullReason::ZeroVertexOrIndexCount => {
                        self.vis_culled_draws = self.vis_culled_draws.saturating_add(1);
                    }
                    GpuCullReason::ZeroDispatchGroups if is_draw => {
                        self.vis_culled_draws = self.vis_culled_draws.saturating_add(1);
                    }
                    _ => {
                        self.vis_culled_passes = self.vis_culled_passes.saturating_add(1);
                    }
                }
                let sig = req.pass_signature_override.clone().unwrap_or_else(|| req.pass_path.clone());
                self.push_receipt(ClientPassReceipt {
                    frame_index: req.frame_index,
                    pass_name: req.pass_name.clone(),
                    pass_signature: sig,
                    pso_hash: pso_hash.clone(),
                    spirv_hash: String::new(),
                    e010_receipt_hash: None,
                    decision: PassEligibilityC::NativeOnly,
                    fallback_reason: NativeFallbackReasonC::None,
                    executed_on_vulkan: false,
                    replaced_native: false,
                    vulkan_gpu_ms: 0.0,
                    acquire_fence_value: 0,
                    signal_fence_value: 0,
                    imported_resource_count: 0,
                    cull_reason: Some(reason),
                    hardening_reason: None,
                });
                return PassCutoverOutcome {
                    decision: PassEligibilityC::NativeOnly,
                    fallback_reason: NativeFallbackReasonC::None,
                    executed_on_vulkan: false,
                    replaced_native: false,
                    vulkan_gpu_ms: 0.0,
                    timeline_fence_value: 0,
                    sync_token: None,
                    vis_cull_reason: Some(reason),
                    hardening_reason: None,
                };
            }
        }

        // 1. Unmodified native UE5 Slate guard (`DirectBackbufferBeforeSlate` stays 100% native).
        if is_native_slate_pass(&req.pass_name, &req.pass_path) {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &req.pass_path,
                &pso_hash,
                NativeFallbackReasonC::PassPolicyNativeOnly,
            );
        }

        // 1b. Optional pass filter (`ASA_REAL_SHADER_PASS_FILTER`) fails closed to native D3D12.
        if !self.config.pass_filter.matches(&req.pass_name, &req.pass_path) {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &req.pass_path,
                &pso_hash,
                NativeFallbackReasonC::PassPolicyNativeOnly,
            );
        }

        // 1c. Single-pass binary isolation (`ASA_REAL_SHADER_PASS_ALLOWLIST`) + DXGI
        //     VRAM headroom guard. Both fail closed BEFORE any shared-heap shadow
        //     work, PSO promotion, handle export, or `ark_vk_pipeline_submit_pass`
        //     (zero GPU submits, never a TDR). The allowlist runs first so a
        //     filtered pass never consumes VRAM-guard accounting.
        {
            let pass_seq = self.current_pass_seq;
            let category = classify_gpu_pass_category(
                &req.pass_name,
                &req.pass_path,
                gpu_op_kind(req.op),
            );
            // Unarmed (pre-settlement live shadow mode): never filter by seq —
            // these passes cannot execute yet, and counting/filtering them
            // would spend ladder rungs on guaranteed native fallbacks.
            if self.allowlist_seq_armed
                && !self.config.pass_allowlist.matches_request(
                    pass_seq,
                    &pso_hash,
                    pass_class_name(category),
                    &req.pass_name,
                    &req.pass_path,
                )
            {
                crash_guard::update_breadcrumb(&crash_guard::BreadcrumbUpdate {
                    phase: Some(CrashPhase::SubmitPass),
                    pass_seq: Some(pass_seq),
                    pso_hash_prefix: Some(crash_guard::pso_hash_prefix_u64(&pso_hash)),
                    free_vram_mb: self.current_free_vram_mb(),
                    ..Default::default()
                });
                crash_guard::flush_breadcrumb_if_configured();
                return self.record_hardening_fallback(
                    &req,
                    &pso_hash,
                    &req.pass_path,
                    HardeningFallbackReason::PassAllowlistFiltered,
                );
            }
            if !self.vram_headroom_ok() {
                crash_guard::update_breadcrumb(&crash_guard::BreadcrumbUpdate {
                    phase: Some(CrashPhase::SubmitPass),
                    pass_seq: Some(pass_seq),
                    pso_hash_prefix: Some(crash_guard::pso_hash_prefix_u64(&pso_hash)),
                    free_vram_mb: self.current_free_vram_mb(),
                    ..Default::default()
                });
                crash_guard::flush_breadcrumb_if_configured();
                return self.record_hardening_fallback(
                    &req,
                    &pso_hash,
                    &req.pass_path,
                    HardeningFallbackReason::LowVramHeadroom,
                );
            }
        }

        // 2. Coordinator inactive / backend missing / ABI mismatch -> fail closed immediately.
        if !self.is_active() {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &req.pass_path,
                &pso_hash,
                NativeFallbackReasonC::ExecutionFailed,
            );
        }

        // 3. Unknown PSO -> fail closed with ZERO lazy resource exports and ZERO timeline advance.
        let Some(pso_entry) = self.registered_psos.get(&pso_hash).cloned() else {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &req.pass_path,
                &pso_hash,
                NativeFallbackReasonC::UnknownPso,
            );
        };

        let pass_sig = req.pass_signature_override.clone().unwrap_or_else(|| {
            canonical_pass_signature(
                &req.pass_path,
                pso_entry.input.kind,
                &pso_entry.input.rt_formats,
                pso_entry.input.dsv_format,
                pso_entry.input.sample_count,
            )
        });

        // 4. Unsupported stage/PSO or rejected by backend -> fail closed with ZERO handle export.
        if pso_entry.input.kind == PsoKind::Mesh || req.op == DrawOpKind::DispatchMesh {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &pass_sig,
                &pso_hash,
                NativeFallbackReasonC::UnsupportedShaderFeature,
            );
        }
        if !pso_entry.backend_accepted {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &pass_sig,
                &pso_hash,
                NativeFallbackReasonC::PipelineCreationFailed,
            );
        }

        // 5. Look up pass policy; fail closed unless explicitly authorized for ShadowVerify or
        //    verified PixelExactCutover (with valid E010 receipt), OR opt-in live ShadowVerify
        //    mode (`ASA_REAL_SHADER_SHADOW_MODE=1`) is armed and world has settled.
        let policy_key = (pass_sig.clone(), pso_hash.clone());
        let mut is_auto_shadow = self.auto_shadow_policies.contains(&policy_key);
        let mut policy = self
            .policies
            .get(&policy_key)
            .or_else(|| self.policies.get(&(req.pass_path.clone(), pso_hash.clone())))
            .cloned();

        if policy.is_none() && self.is_shadow_ready() {
            let op_matches_pso = match pso_entry.input.kind {
                PsoKind::Compute => req.op == DrawOpKind::Dispatch,
                PsoKind::Graphics => matches!(
                    req.op,
                    DrawOpKind::DrawInstanced | DrawOpKind::DrawIndexedInstanced
                ),
                PsoKind::Mesh => false,
            };
            if !op_matches_pso || self.shadow_passes_this_frame >= self.config.max_shadow_passes_per_frame {
                return self.record_native_fallback(
                    req.frame_index,
                    &req.pass_name,
                    &pass_sig,
                    &pso_hash,
                    NativeFallbackReasonC::PassPolicyNativeOnly,
                );
            }
            match self.try_promote_for_shadow_verify(&pso_entry.input, &pass_sig) {
                Ok(true) => {
                    policy = self.policies.get(&policy_key).cloned();
                    is_auto_shadow = true;
                }
                Ok(false) => {
                    // Deferred to a later frame once per-frame compile attempt budget resets.
                    return self.record_native_fallback(
                        req.frame_index,
                        &req.pass_name,
                        &pass_sig,
                        &pso_hash,
                        NativeFallbackReasonC::PassPolicyNativeOnly,
                    );
                }
                Err(reason) => {
                    return self.record_native_fallback(
                        req.frame_index,
                        &req.pass_name,
                        &pass_sig,
                        &pso_hash,
                        reason,
                    );
                }
            }
        }

        let Some(policy) = policy else {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &pass_sig,
                &pso_hash,
                NativeFallbackReasonC::MissingE010Receipt,
            );
        };

        if is_auto_shadow && self.shadow_passes_this_frame >= self.config.max_shadow_passes_per_frame {
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &pass_sig,
                &pso_hash,
                NativeFallbackReasonC::PassPolicyNativeOnly,
            );
        }

        // Cross-API sync gate (Phase 2 · Track 3c, per-pass proof in 3e):
        // shadow Vulkan executes synchronously at D3D12 recording time while
        // previously submitted D3D12 work may still be writing the imported
        // resources it reads. The hooks signal a per-queue fence after every
        // ExecuteCommandLists. The Present-time flush (3c) clears this state
        // once per frame; when a mid-frame submission re-closes it, 3e first
        // re-proves quiescence *for this pass* with the same bounded fence
        // flush (`prove_d3d12_quiet_before_vulkan`) — the T3d per-pass
        // COMMON/DCC barrier+fence runs later on the same DIRECT queue FIFO,
        // but the gate verdict here covers every registered queue. Only when
        // no bounded proof succeeds do we fail closed to native BEFORE any
        // handle export or bridge submit (zero cross-API races, correct
        // pixels, Zero-TDR intact).
        if self.vulkan_may_execute() && !self.prove_d3d12_quiet_before_vulkan() {
            static SYNC_GATE_LOG_COUNT: AtomicU64 = AtomicU64::new(0);
            let n = SYNC_GATE_LOG_COUNT.fetch_add(1, Ordering::AcqRel);
            if n < 16 {
                eprintln!(
                    "asa-client-prof real_shader_cutover: shadow pass {} held native (#{n}): D3D12 GPU not proven quiet (cross-API sync gate)",
                    req.pass_name
                );
            }
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &pass_sig,
                &pso_hash,
                NativeFallbackReasonC::PassPolicyNativeOnly,
            );
        }

        match policy.desired_eligibility {
            PassEligibilityC::NativeOnly => {
                return self.record_native_fallback(
                    req.frame_index,
                    &req.pass_name,
                    &pass_sig,
                    &pso_hash,
                    NativeFallbackReasonC::PassPolicyNativeOnly,
                );
            }
            PassEligibilityC::PixelExactCutover => {
                let Some(ref e010) = policy.e010_receipt else {
                    return self.record_native_fallback(
                        req.frame_index,
                        &req.pass_name,
                        &pass_sig,
                        &pso_hash,
                        NativeFallbackReasonC::MissingE010Receipt,
                    );
                };
                if let Err(reason) = e010.is_pixel_exact_valid() {
                    return self.record_native_fallback(
                        req.frame_index,
                        &req.pass_name,
                        &pass_sig,
                        &pso_hash,
                        reason,
                    );
                }
            }
            PassEligibilityC::ShadowVerify => {}
        }

        // 6. Lazily export shared handles for ALL resources used by Vulkan-eligible passes
        //    (`ShadowVerify` & `PixelExactCutover`), import them into `ark_vk_pipeline` via
        //    `ark_vk_pipeline_import_resource`, and populate `ArkVkPassSubmitC::bound_resources`.
        //    If ANY resource lacks `D3D12_HEAP_FLAG_SHARED` (cannot be exported zero-copy),
        //    fail closed cleanly to `NativeOnly(UnboundRealResource)` with `last_error: null`
        //    and `0` GPU submits (recording `unshared_resource_skips`).
        let mut all_pass_ptrs = req.referenced_resource_ptrs.clone();
        for rb in &req.root_buffers {
            if rb.resource_ptr != 0 && !all_pass_ptrs.contains(&rb.resource_ptr) {
                all_pass_ptrs.push(rb.resource_ptr);
            }
        }
        for vb in &req.vertex_buffers {
            if vb.resource_ptr != 0 && !all_pass_ptrs.contains(&vb.resource_ptr) {
                all_pass_ptrs.push(vb.resource_ptr);
            }
        }
        if let Some(ib) = req.index_buffer {
            if ib.resource_ptr != 0 && !all_pass_ptrs.contains(&ib.resource_ptr) {
                all_pass_ptrs.push(ib.resource_ptr);
            }
        }
        for &(_, ptr) in &req.rtv_resource_ptrs {
            if ptr != 0 && !all_pass_ptrs.contains(&ptr) {
                all_pass_ptrs.push(ptr);
            }
        }
        if let Some(ptr) = req.dsv_resource_ptr {
            if ptr != 0 && !all_pass_ptrs.contains(&ptr) {
                all_pass_ptrs.push(ptr);
            }
        }
        // Descriptor-table resources resolve at submit time via heap slots.
        for &gpu_handle in req.root_tables.values() {
            if let Some(ptr) = self.resolve_table_resource_ptr(gpu_handle) {
                if ptr != 0 && !all_pass_ptrs.contains(&ptr) {
                    all_pass_ptrs.push(ptr);
                }
            }
            // Also export every resolvable slot in this table (bounded).
            for entry_idx in 0..64u32 {
                if let Some((ptr, _off)) = self.resolve_table_slot(gpu_handle, entry_idx) {
                    if ptr != 0 && !all_pass_ptrs.contains(&ptr) {
                        all_pass_ptrs.push(ptr);
                    }
                } else {
                    break;
                }
            }
        }
        // CPU-visible UPLOAD/READBACK staging buffers (UE root-constant ring buffers)
        // can never carry D3D12_HEAP_FLAG_SHARED and must not block the whole pass:
        // they are simply not exported; if the shader truly binds them, the bridge's
        // validate_real_pass_bindings gate still fails closed before any submit.
        let required_ptrs: Vec<usize> = all_pass_ptrs
            .iter()
            .copied()
            .filter(|&ptr| {
                !self
                    .tracked_resources
                    .get(&ptr)
                    .is_some_and(|t| matches!(t.heap_type, Some(2) | Some(3)))
            })
            .collect();

        let imported_count = match self.ensure_pass_resources_exported(&required_ptrs, req.frame_index) {
            Ok(n) => n,
            Err(ResourceExportError::UnsharedResource(detail)) => {
                self.unshared_resource_skips = self.unshared_resource_skips.saturating_add(1);
                // Bounded diagnostic (first 8 only): names the blocking resource so live
                // runs show whether promotion coverage or binding capture is the gap.
                static UNBOUND_LOG_COUNT: AtomicU64 = AtomicU64::new(0);
                let n = UNBOUND_LOG_COUNT.fetch_add(1, Ordering::AcqRel);
                if n < 8 {
                    eprintln!(
                        "asa-client-prof real_shader_cutover: shadow pass {} blocked unshared (#{n}): {detail}",
                        req.pass_name
                    );
                }
                return self.record_native_fallback(
                    req.frame_index,
                    &req.pass_name,
                    &pass_sig,
                    &pso_hash,
                    NativeFallbackReasonC::UnboundRealResource,
                );
            }
            Err(ResourceExportError::Fatal(err)) => {
                self.last_error = Some(err);
                return self.record_native_fallback(
                    req.frame_index,
                    &req.pass_name,
                    &pass_sig,
                    &pso_hash,
                    NativeFallbackReasonC::ExecutionFailed,
                );
            }
        };

        let bound_resources_c = self.build_bound_resources_c(&req, &pso_entry.input);

        // 7. Issue monotonic `PassSyncToken` from `PassTimelineClock` (if initialized).
        let pass_id = self.next_pass_id;
        self.next_pass_id = self.next_pass_id.saturating_add(1);
        let stage_bits = if pso_entry.input.kind == PsoKind::Compute {
            VK_PIPELINE_STAGE_COMPUTE_SHADER
        } else if pso_entry.input.kind == PsoKind::Graphics {
            VK_PIPELINE_STAGE_ALL_GRAPHICS
        } else {
            VK_PIPELINE_STAGE_ALL_COMMANDS
        };
        let sync_token = if let Some(clock) = self.timeline_clock.as_mut() {
            match clock.issue_pass_token(
                req.frame_index,
                pass_id,
                vk_stage_flags_from_raw(stage_bits),
                PassSyncDirection::D3d12ToVulkan,
            ) {
                Ok(tok) => Some(tok),
                Err(err) => {
                    self.last_error = Some(format!("PassTimelineClock error: {err}"));
                    return self.record_native_fallback(
                        req.frame_index,
                        &req.pass_name,
                        &pass_sig,
                        &pso_hash,
                        NativeFallbackReasonC::ExecutionFailed,
                    );
                }
            }
        } else {
            None
        };

        let (wait_val, signal_val) = sync_token
            .map(|t| (t.acquire_value, t.signal_value))
            .unwrap_or((0, 0));

        // 8. Submit pass over `'ARKV'` C-ABI and validate the returned receipt strictly.
        let (dx, dy, dz, vert_cnt, inst_cnt) = match req.op {
            DrawOpKind::Dispatch => (req.args[0].max(1), req.args[1].max(1), req.args[2].max(1), 0, 1),
            DrawOpKind::DrawInstanced | DrawOpKind::DrawIndexedInstanced => {
                (1, 1, 1, req.args[0].max(1), req.args[1].max(1))
            }
            _ => (1, 1, 1, req.args[0].max(1), 1),
        };
        let push_len = req.push_constants.len().min(MAX_PUSH_CONST_LEN);
        let submit = ArkVkPassSubmitC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            frame_index: req.frame_index,
            pass_kind: pso_kind_to_ark_vk(pso_entry.input.kind),
            width: req.width.max(1),
            height: req.height.max(1),
            dispatch_x: dx,
            dispatch_y: dy,
            dispatch_z: dz,
            vertex_or_index_count: vert_cnt,
            instance_count: inst_cnt,
            wait_timeline_value: wait_val,
            signal_timeline_value: signal_val,
            pass_name_utf8: slice_ptr(req.pass_name.as_bytes()),
            pass_name_len: req.pass_name.len() as u64,
            pass_signature_utf8: slice_ptr(pass_sig.as_bytes()),
            pass_signature_len: pass_sig.len() as u64,
            pso_hash_utf8: slice_ptr(pso_hash.as_bytes()),
            pso_hash_len: pso_hash.len() as u64,
            shader_sha256_utf8: slice_ptr(pso_entry.input.shader_sha256.as_bytes()),
            shader_sha256_len: pso_entry.input.shader_sha256.len() as u64,
            push_constants: slice_ptr(&req.push_constants[..push_len]),
            push_constants_len: push_len as u64,
            bound_resources: if bound_resources_c.is_empty() {
                core::ptr::null()
            } else {
                bound_resources_c.as_ptr()
            },
            bound_resource_count: bound_resources_c.len() as u32,
            _pad0: 0,
        };

        // Phase 2 · Track 3d (DCC): transition the bound attachments
        // RENDER_TARGET/DEPTH_WRITE -> COMMON on a dedicated D3D12 list and
        // bounded-wait, so Vulkan reads DCC-decompressed pixels instead of
        // dying with ERROR_DEVICE_LOST. Fail closed to native (before any
        // Vulkan submit) when the transition cannot be proven complete.
        let attached_rt_ptrs: Vec<usize> = req.rtv_resource_ptrs.iter().map(|&(_, p)| p).collect();
        let decompress_guard = match decompress_attachments_for_vulkan(&attached_rt_ptrs, req.dsv_resource_ptr) {
            Some(g) => Some(g),
            None => {
                static DCC_SKIP_LOG_COUNT: AtomicU64 = AtomicU64::new(0);
                let n = DCC_SKIP_LOG_COUNT.fetch_add(1, Ordering::AcqRel);
                if n < 16 {
                    eprintln!(
                        "asa-client-prof real_shader_cutover: shadow pass {} held native (#{n}): DCC COMMON transition not proven (Phase 2 Track 3d)",
                        req.pass_name
                    );
                }
                return self.record_native_fallback(
                    req.frame_index,
                    &req.pass_name,
                    &pass_sig,
                    &pso_hash,
                    NativeFallbackReasonC::PassPolicyNativeOnly,
                );
            }
        };

        let mut receipt_c = ArkVkPassReceiptC::default();
        Self::breadcrumb(
            CrashPhase::SubmitPass,
            self.current_pass_seq,
            &pso_hash,
            bound_resources_c.len() as u32,
            req.referenced_resource_ptrs.first().copied().unwrap_or(0) as u64,
            self.current_free_vram_mb(),
        );
        crash_guard::note_submit();
        let rc = {
            let Some(backend) = self.backend.as_mut() else {
                return self.record_native_fallback(
                    req.frame_index,
                    &req.pass_name,
                    &pass_sig,
                    &pso_hash,
                    NativeFallbackReasonC::ExecutionFailed,
                );
            };
            backend.submit_pass(&submit, &mut receipt_c)
        };
        // Restore attachments COMMON -> RENDER_TARGET/DEPTH_WRITE before UE's
        // next submitted CL runs (queue FIFO orders it), on every rc path.
        if let Some(guard) = decompress_guard {
            restore_attachments_after_vulkan(guard);
        }
        // Copied upload-heap CBV snapshots were one-submit scratch: evict now
        // (ring contents are rewritten per frame; never reuse stale bytes).
        self.evict_pending_copy_imports();

        // Hardware GPU anti-TDR safety gate: passes without 100% real imported Vulkan resources
        // return `ARK_VK_ERR_UNBOUND_RESOURCE` BEFORE `vkQueueSubmit`. Record cleanly as
        // `NativeOnly(UnboundRealResource)` without setting `last_error` and without GPU execution.
        if rc == ARK_VK_ERR_UNBOUND_RESOURCE {
            let spv_hash = if receipt_c.magic == PIPELINE_ABI_MAGIC
                && receipt_c.abi_version == PIPELINE_ABI_VERSION
            {
                c_str_from_fixed(&receipt_c.spirv_hash)
            } else {
                String::new()
            };
            self.native_fallback_passes += 1;
            self.push_receipt(ClientPassReceipt {
                frame_index: req.frame_index,
                pass_name: req.pass_name,
                pass_signature: pass_sig,
                pso_hash,
                spirv_hash: spv_hash,
                e010_receipt_hash: None,
                decision: PassEligibilityC::NativeOnly,
                fallback_reason: NativeFallbackReasonC::UnboundRealResource,
                executed_on_vulkan: false,
                replaced_native: false,
                vulkan_gpu_ms: 0.0,
                acquire_fence_value: 0,
                signal_fence_value: 0,
                imported_resource_count: imported_count,
                cull_reason: None,
                hardening_reason: None,
            });
            return PassCutoverOutcome::native(NativeFallbackReasonC::UnboundRealResource);
        }

        if rc != ARK_VK_OK
            || receipt_c.magic != PIPELINE_ABI_MAGIC
            || receipt_c.abi_version != PIPELINE_ABI_VERSION
        {
            self.demote_policy(&pass_sig, &pso_hash);
            if is_auto_shadow {
                self.shadow_rejected_psos.insert(pso_hash.clone());
            }
            let fatal_abi_or_panic = rc == ARK_VK_ERR_ABI_MISMATCH
                || rc == ARK_VK_ERR_PANIC
                || (rc == ARK_VK_OK
                    && (receipt_c.magic != PIPELINE_ABI_MAGIC
                        || receipt_c.abi_version != PIPELINE_ABI_VERSION));
            if !is_auto_shadow || fatal_abi_or_panic {
                self.last_error = Some(format!(
                    "ark_vk_pipeline_submit_pass({}) failed rc={rc} (magic={:#x}, abi={})",
                    req.pass_name, receipt_c.magic, receipt_c.abi_version
                ));
            }
            return self.record_native_fallback(
                req.frame_index,
                &req.pass_name,
                &pass_sig,
                &pso_hash,
                NativeFallbackReasonC::ExecutionFailed,
            );
        }

        let decision = PassEligibilityC::from_u32(receipt_c.decision)
            .unwrap_or(PassEligibilityC::NativeOnly);
        let fallback_reason = NativeFallbackReasonC::from_u32(receipt_c.fallback_reason)
            .unwrap_or(NativeFallbackReasonC::ExecutionFailed);
        let executed_on_vulkan = receipt_c.executed_on_vulkan != 0
            && matches!(decision, PassEligibilityC::ShadowVerify | PassEligibilityC::PixelExactCutover);
        let replaced_native =
            receipt_c.replaced_native != 0 && decision == PassEligibilityC::PixelExactCutover && executed_on_vulkan;
        let gpu_ms = if executed_on_vulkan && receipt_c.vulkan_gpu_ms.is_finite() {
            receipt_c.vulkan_gpu_ms.max(0.0)
        } else {
            0.0
        };

        match decision {
            PassEligibilityC::PixelExactCutover if executed_on_vulkan => {
                self.cutover_passes += 1;
                self.total_vulkan_gpu_ms += gpu_ms;
            }
            PassEligibilityC::ShadowVerify if executed_on_vulkan => {
                self.shadow_passes += 1;
                if is_auto_shadow {
                    self.shadow_passes_this_frame =
                        self.shadow_passes_this_frame.saturating_add(1);
                }
                self.total_vulkan_gpu_ms += gpu_ms;
                // Queue the post-draw native RT readback (same 1-based seq the
                // bridge uses for `shadow_<seq>_vulkan.png`).
                self.shadow_submit_seq = self.shadow_submit_seq.saturating_add(1);
                if let Some(&(_, rt_ptr)) = req.rtv_resource_ptrs.first() {
                    let fmt = self
                        .tracked_resources
                        .get(&rt_ptr)
                        .map(|t| t.dxgi_format)
                        .unwrap_or(0);
                    self.pending_native_readbacks.push(PendingNativeReadback {
                        seq: self.shadow_submit_seq,
                        resource_ptr: rt_ptr,
                        width: req.width,
                        height: req.height,
                        dxgi_format: fmt,
                    });
                }
            }
            _ => {
                self.native_fallback_passes += 1;
            }
        }

        let effective_fence = if executed_on_vulkan {
            receipt_c.timeline_fence_value.max(signal_val)
        } else {
            0
        };
        if executed_on_vulkan {
            if let (Some(clock), Some(tok)) = (self.timeline_clock.as_mut(), sync_token) {
                let _ = clock.observe_d3d12_completed(tok.acquire_value);
                let _ = clock.observe_vulkan_completed(tok.signal_value);
                self.last_sync_token = Some(tok);
            }
        }

        let e010_str = c_str_from_fixed(&receipt_c.e010_receipt_hash);
        self.push_receipt(ClientPassReceipt {
            frame_index: req.frame_index,
            pass_name: req.pass_name,
            pass_signature: pass_sig,
            pso_hash,
            spirv_hash: c_str_from_fixed(&receipt_c.spirv_hash),
            e010_receipt_hash: (!e010_str.is_empty()).then_some(e010_str),
            decision,
            fallback_reason,
            executed_on_vulkan,
            replaced_native,
            vulkan_gpu_ms: gpu_ms,
            acquire_fence_value: if executed_on_vulkan { wait_val } else { 0 },
            signal_fence_value: effective_fence,
            imported_resource_count: imported_count,
            cull_reason: None,
            hardening_reason: None,
        });

        PassCutoverOutcome {
            decision,
            fallback_reason,
            executed_on_vulkan,
            replaced_native,
            vulkan_gpu_ms: gpu_ms,
            timeline_fence_value: effective_fence,
            sync_token: executed_on_vulkan.then_some(sync_token).flatten(),
            vis_cull_reason: None,
            hardening_reason: None,
        }
    }

    fn ensure_pass_resources_exported(
        &mut self,
        resource_ptrs: &[usize],
        frame_index: u64,
    ) -> Result<usize, ResourceExportError> {
        if resource_ptrs.is_empty() {
            return Ok(0);
        }
        // Fail closed cleanly if any tracked resource was created without D3D12_HEAP_FLAG_SHARED
        // BEFORE making any COM CreateSharedHandle calls.
        for &ptr in resource_ptrs {
            if ptr == 0 {
                continue;
            }
            if let Some(tracked) = self.tracked_resources.get(&ptr) {
                if !tracked.is_shared {
                    return Err(ResourceExportError::UnsharedResource(format!(
                        "resource {ptr:#x} lacks D3D12_HEAP_FLAG_SHARED (kind={:?})",
                        tracked.kind
                    )));
                }
            }
        }
        if self.resource_table.is_none() || self.exporter.is_none() {
            // No live D3D12 exporter attached yet (offline unit-test or pre-device-ready):
            // hardware GPU backends still hard-reject `bound_resource_count == 0` with
            // `ARK_VK_ERR_UNBOUND_RESOURCE`.
            return Ok(0);
        }

        let mut exported_or_hit = 0usize;
        for &ptr in resource_ptrs {
            if ptr == 0 {
                continue;
            }
            let res_id = ptr as u64;
            if let Some(table) = self.resource_table.as_mut() {
                if table.touch(res_id, frame_index).is_some() {
                    exported_or_hit += 1;
                    continue;
                }
            }
            let tracked = self.tracked_resources.get(&ptr);
            let known_kind = tracked.map(|t| t.kind);
            let debug_name = tracked.and_then(|t| t.debug_name.clone());
            Self::breadcrumb(CrashPhase::ExportSharedHandle, 0, "", 0, ptr as u64, None);
            let (luid, kind, handle) = {
                let exporter = self.exporter.as_mut().expect("exporter verified present");
                exporter.export_resource(ptr, known_kind)?
            };
            let raw_handle_u64 = handle.as_raw_u64();
            let (generation, replaced) = {
                let table = self.resource_table.as_mut().expect("table verified present");
                table
                    .insert_or_replace(
                        res_id,
                        luid,
                        kind,
                        handle,
                        0,
                        frame_index,
                        debug_name,
                    )
                    .map_err(|e| {
                        ResourceExportError::Fatal(format!(
                            "resource {ptr:#x} import rejected: {e}"
                        ))
                    })?
            };
            if let Some(old_entry) = replaced {
                self.evict_entries_from_backend(vec![old_entry]);
            }
            let import_c = build_resource_import_c(res_id, generation, raw_handle_u64, luid, kind);
            Self::breadcrumb(CrashPhase::ImportResource, 0, "", 0, ptr as u64, None);
            let rc = {
                let Some(backend) = self.backend.as_mut() else {
                    return Err(ResourceExportError::Fatal(
                        "ark_vk_pipeline backend missing during import_resource".into(),
                    ));
                };
                backend.import_resource(&import_c)
            };
            if rc != ARK_VK_OK {
                if let Some(table) = self.resource_table.as_mut() {
                    let _ = table.invalidate(res_id);
                }
                return Err(ResourceExportError::Fatal(format!(
                    "ark_vk_pipeline_import_resource({ptr:#x}) failed rc={rc}"
                )));
            }
            exported_or_hit += 1;
        }
        Ok(exported_or_hit)
    }

    /// Snapshots one CPU-visible root-buffer range into a real Vulkan buffer
    /// (`win32_handle == 0` + `initial_data` = the live mapped bytes). Zero-TDR
    /// by construction: the bridge only creates the host buffer when the
    /// import carries real bytes, and still fails closed on any mismatch.
    /// Returns the copied resource id on success; `None` keeps today's
    /// fail-closed fallback for that binding.
    fn import_copied_root_buffer(&mut self, rb: &BoundRootBuffer) -> Option<u64> {
        if rb.resource_ptr == 0 || rb.cpu_data_ptr == 0 || rb.range_bytes == 0 {
            return None;
        }
        // Tracked size clamps the snapshot when known; an untracked/non-buffer
        // record must not drop the binding when the hook already proved CPU
        // visibility by delivering live mapped bytes (`cpu_data_ptr != 0`):
        // the snapshot range itself is the real byte count (Phase 2 Track 3f).
        let avail = match self.tracked_resources.get(&rb.resource_ptr) {
            Some(tracked) => match &tracked.kind {
                ImportedResourceKind::Buffer(buf) => buf.size_bytes.checked_sub(rb.byte_offset)?,
                ImportedResourceKind::Texture(_) => return None,
            },
            None => rb.range_bytes,
        };
        let range = rb.range_bytes.min(avail).min(MAX_COPIED_ROOT_BUFFER_BYTES);
        if range == 0 {
            return None;
        }
        let id = copied_resource_id(rb.resource_ptr, rb.byte_offset);
        let Some(backend) = self.backend.as_mut() else {
            return None;
        };
        let desc = ArkVkResourceImportC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            resource_id: id,
            generation: 1,
            win32_handle: 0,
            adapter_luid: 0,
            import_kind: ARK_VK_IMPORT_KIND_BUFFER,
            dxgi_format: 0,
            width: 0,
            height: 0,
            depth_or_array_layers: 1,
            mip_levels: 1,
            sample_count: 1,
            usage_flags: 0,
            size_bytes: range,
            initial_data: rb.cpu_data_ptr as *const u8,
            initial_data_len: range,
        };
        if backend.import_resource(&desc) != ARK_VK_OK {
            return None;
        }
        self.pending_copy_evictions.push(id);
        Some(id)
    }

    /// Evicts every copied snapshot imported for the last submit.
    fn evict_pending_copy_imports(&mut self) {
        if self.pending_copy_evictions.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.pending_copy_evictions);
        self.evict_entries_from_backend_ids(&ids);
    }

    fn build_bound_resources_c(
        &mut self,
        req: &PassSubmissionRequest,
        pso: &PsoRegistrationInput,
    ) -> Vec<ArkVkBoundResourceC> {
        if self.resource_table.is_none() {
            return Vec::new();
        }
        // On-demand lookup (no retained borrow): the root-buffer loop may
        // import copied snapshots (`&mut self`) while resolving bindings.
        let is_imported = |this: &Self, ptr: usize| -> Option<(u64, ImportedResourceKind)> {
            if ptr == 0 {
                return None;
            }
            let entry = this.resource_table.as_ref()?.get(ptr as u64)?;
            Some((entry.shared.resource_id, entry.shared.kind.clone()))
        };

        // Prefer the CL's active root signature (may be a superset of the
        // PSO-embedded sig, e.g. bindless SRV tables); fall back to PSO sig.
        let effective_rts0: &[u8] = if !req.root_sig_rts0_cl.is_empty() {
            &req.root_sig_rts0_cl
        } else {
            &pso.root_sig_rts0
        };
        let rts0_params = parse_rts0_root_descriptors(effective_rts0);
        let rts0_tables = parse_rts0_root_tables(effective_rts0);
        let mut out = Vec::new();

        // Root descriptor tables (`Set*RootDescriptorTable`): expand each RTS0
        // range slot via heap slot arithmetic to a real imported resource.
        {
            static TABLE_BUILD_LOG: AtomicU64 = AtomicU64::new(0);
            let n = TABLE_BUILD_LOG.fetch_add(1, Ordering::AcqRel);
            if n < 24 {
                let rb_dbg: Vec<String> = req
                    .root_buffers
                    .iter()
                    .map(|rb| format!("{:?}:p{}@{:#x}", rb.kind, rb.root_param_index, rb.resource_ptr))
                    .collect();
                eprintln!(
                    "asa-client-prof real_shader_cutover: build_bound tables={:?} heaps={} targets={} pass={} cl_rts0={} pso_rts0={} root_bufs={:?}",
                    req.root_tables,
                    self.descriptor_heaps.len(),
                    self.cbv_srv_uav_targets.len(),
                    req.pass_name,
                    req.root_sig_rts0_cl.len(),
                    pso.root_sig_rts0.len(),
                    rb_dbg
                );

            }
        }
        for (&param_idx, &gpu_handle) in &req.root_tables {
            {
                static TABLE_RANGE_LOG: AtomicU64 = AtomicU64::new(0);
                let n = TABLE_RANGE_LOG.fetch_add(1, Ordering::AcqRel);
                if n < 8 {
                    let parsed = rts0_tables.get(param_idx as usize).copied().flatten();
                    eprintln!(
                        "asa-client-prof real_shader_cutover: table param={param_idx} gpu={gpu_handle:#x} parsed={parsed:?}"
                    );
                }
            }
            let Some(Some(table)) = rts0_tables.get(param_idx as usize) else {
                continue;
            };
            for range_opt in table.ranges.iter().take(table.range_count as usize) {
                let Some(range) = range_opt else { continue };
                // D3D12_DESCRIPTOR_RANGE_TYPE: SRV=0, UAV=1, CBV=2, SAMPLER=3.
                // SRV/UAV kind is refined per-resource below (texture vs buffer).
                let base_binding = match range.range_type {
                    0 => ARK_VK_DIRECT_SRV_BINDING_BASE,
                    1 => ARK_VK_DIRECT_UAV_BINDING_BASE,
                    2 => ARK_VK_DIRECT_CBV_BINDING_BASE,
                    3 => ARK_VK_DIRECT_SAMPLER_BINDING_BASE,
                    _ => continue,
                };
                let n = range.num_descriptors.min(64);
                for slot in 0..n {
                    // Slot handle = table base + (offset_in_table + slot) increments.
                    // Heap increment is recovered from the tracked heap that
                    // resolves the base handle; fall back to entry i.
                    let entry_idx = range.offset_in_table.saturating_add(slot);
                    let Some((res_ptr, byte_off)) = self.resolve_table_slot(gpu_handle, entry_idx) else {
                        continue;
                    };
                    let Some((res_id, res_kind)) = is_imported(self, res_ptr) else {
                        continue;
                    };
                    let binding = base_binding.saturating_add(range.shader_register).saturating_add(slot);
                    let base_kind = match (range.range_type, &res_kind) {
                        (0, ImportedResourceKind::Texture(_)) => ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
                        (0, ImportedResourceKind::Buffer(_)) => ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
                        (1, ImportedResourceKind::Texture(_)) => ARK_VK_RESOURCE_KIND_STORAGE_IMAGE,
                        (1, ImportedResourceKind::Buffer(_)) => ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
                        (2, _) => ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
                        (3, _) => ARK_VK_RESOURCE_KIND_SAMPLER,
                        _ => continue,
                    };
                    let emit = |out: &mut Vec<ArkVkBoundResourceC>, set: u32| {
                        let (off, len) = match &res_kind {
                            ImportedResourceKind::Buffer(b) => (byte_off, b.size_bytes.saturating_sub(byte_off)),
                            ImportedResourceKind::Texture(_) => (0, 0),
                        };
                        out.push(ArkVkBoundResourceC::imported(
                            base_kind, set, binding, 0, res_id, off, len,
                        ));
                    };
                    if pso.kind == PsoKind::Graphics {
                        match table.visibility {
                            1 => emit(&mut out, range.register_space),
                            5 => emit(&mut out, range.register_space.saturating_add(1)),
                            _ => {
                                emit(&mut out, range.register_space);
                                emit(&mut out, range.register_space.saturating_add(1));
                            }
                        }
                    } else {
                        emit(&mut out, range.register_space);
                    }
                }
            }
        }
        let mut fallback_cbv_reg = 0u32;
        let mut fallback_srv_reg = 0u32;
        let mut fallback_uav_reg = 0u32;

        for rb in req.root_buffers.iter() {
            // CPU-visible UPLOAD root buffers (UE constant ring buffers) can
            // never be SHARED/exported: snapshot the live mapped bytes into a
            // real Vulkan buffer instead of dropping the binding (the
            // bridge's `missing UniformBuffer` fallback on rt_939). The
            // snapshot is evicted right after this submit.
            // `cpu_data_ptr != 0` is itself proof of CPU visibility (the hook
            // only Maps live UPLOAD-heap resources); tracked `heap_type` is
            // frequently `None` for ObservedView-tracked UE ring buffers.
            let copied_id = if is_imported(self, rb.resource_ptr).is_none()
                && rb.cpu_data_ptr != 0
            {
                self.import_copied_root_buffer(rb)
            } else {
                None
            };
            let Some((res_id, kind)) = is_imported(self, rb.resource_ptr).or_else(|| {
                copied_id.map(|id| {
                    (
                        id,
                        // Copied snapshot contents start at Vulkan offset 0 and
                        // span only the copied range, but the desc size must
                        // still cover `byte_offset` so the shared avail/range
                        // math below does not double-subtract the ring offset
                        // (Phase 2 Track 3f: `range == 0` dropped every
                        // ring-buffer CBV whose offset exceeded its range).
                        ImportedResourceKind::Buffer(SharedD3d12BufferDesc::new(
                            rb.byte_offset
                                .saturating_add(rb.range_bytes.min(MAX_COPIED_ROOT_BUFFER_BYTES)),
                            0,
                            BufferUsageFlags::ALL_GPU_PASS,
                        )),
                    )
                })
            }) else {
                continue;
            };
            // Root SRV/UAV textures (e.g. t64 space3): emit sampled/storage
            // image bindings instead of dropping non-buffer resources.
            if matches!(kind, ImportedResourceKind::Texture(_))
                && matches!(
                    rb.kind,
                    RootBindKind::GraphicsSrv
                        | RootBindKind::ComputeSrv
                        | RootBindKind::GraphicsUav
                        | RootBindKind::ComputeUav
                )
            {
                let is_uav = matches!(
                    rb.kind,
                    RootBindKind::GraphicsUav | RootBindKind::ComputeUav
                );
                let (tex_kind, binding_base) = if is_uav {
                    (
                        ARK_VK_RESOURCE_KIND_STORAGE_IMAGE,
                        ARK_VK_DIRECT_UAV_BINDING_BASE,
                    )
                } else {
                    (
                        ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
                        ARK_VK_DIRECT_SRV_BINDING_BASE,
                    )
                };
                if let Some(Some(rp)) = rts0_params.get(rb.root_param_index as usize) {
                    let binding = binding_base.saturating_add(rp.shader_register);
                    if pso.kind == PsoKind::Graphics {
                        match rp.visibility {
                            1 => out.push(ArkVkBoundResourceC::imported(
                                tex_kind, rp.register_space, binding, 0, res_id, 0, 0,
                            )),
                            5 => out.push(ArkVkBoundResourceC::imported(
                                tex_kind,
                                rp.register_space.saturating_add(1),
                                binding,
                                0,
                                res_id,
                                0,
                                0,
                            )),
                            _ => {
                                out.push(ArkVkBoundResourceC::imported(
                                    tex_kind, rp.register_space, binding, 0, res_id, 0, 0,
                                ));
                                out.push(ArkVkBoundResourceC::imported(
                                    tex_kind,
                                    rp.register_space.saturating_add(1),
                                    binding,
                                    0,
                                    res_id,
                                    0,
                                    0,
                                ));
                            }
                        }
                    } else {
                        out.push(ArkVkBoundResourceC::imported(
                            tex_kind, rp.register_space, binding, 0, res_id, 0, 0,
                        ));
                    }
                }
                continue;
            }
            let ImportedResourceKind::Buffer(buf_desc) = kind else {
                continue;
            };
            let (base_kind, binding_base, fallback_reg) = match rb.kind {
                RootBindKind::GraphicsCbv | RootBindKind::ComputeCbv => {
                    let r = fallback_cbv_reg;
                    fallback_cbv_reg += 1;
                    (ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER, ARK_VK_DIRECT_CBV_BINDING_BASE, r)
                }
                RootBindKind::GraphicsSrv | RootBindKind::ComputeSrv => {
                    let r = fallback_srv_reg;
                    fallback_srv_reg += 1;
                    (ARK_VK_RESOURCE_KIND_STORAGE_BUFFER, ARK_VK_DIRECT_SRV_BINDING_BASE, r)
                }
                RootBindKind::GraphicsUav | RootBindKind::ComputeUav => {
                    let r = fallback_uav_reg;
                    fallback_uav_reg += 1;
                    (ARK_VK_RESOURCE_KIND_STORAGE_BUFFER, ARK_VK_DIRECT_UAV_BINDING_BASE, r)
                }
                _ => continue,
            };
            let avail = buf_desc.size_bytes.saturating_sub(rb.byte_offset);
            let range = if rb.range_bytes > 0 {
                rb.range_bytes.min(avail)
            } else {
                avail
            };
            // Copied snapshots are standalone Vulkan buffers whose byte 0 is
            // the ring offset's contents; imported shared buffers keep the
            // real D3D12 byte offset.
            let emit_offset = if copied_id.is_some() { 0 } else { rb.byte_offset };
            if range == 0 {
                continue;
            }
            if let Some(Some(rp)) = rts0_params.get(rb.root_param_index as usize) {
                let binding = binding_base.saturating_add(rp.shader_register);
                if pso.kind == PsoKind::Graphics {
                    match rp.visibility {
                        1 => out.push(ArkVkBoundResourceC::imported(
                            base_kind,
                            rp.register_space,
                            binding,
                            0,
                            res_id,
                            emit_offset,
                            range,
                        )),
                        5 => out.push(ArkVkBoundResourceC::imported(
                            base_kind,
                            rp.register_space.saturating_add(1),
                            binding,
                            0,
                            res_id,
                            emit_offset,
                            range,
                        )),
                        _ => {
                            out.push(ArkVkBoundResourceC::imported(
                                base_kind,
                                rp.register_space,
                                binding,
                                0,
                                res_id,
                                emit_offset,
                                range,
                            ));
                            out.push(ArkVkBoundResourceC::imported(
                                base_kind,
                                rp.register_space.saturating_add(1),
                                binding,
                                0,
                                res_id,
                                emit_offset,
                                range,
                            ));
                        }
                    }
                } else {
                    out.push(ArkVkBoundResourceC::imported(
                        base_kind,
                        rp.register_space,
                        binding,
                        0,
                        res_id,
                        emit_offset,
                        range,
                    ));
                }
            } else {
                out.push(ArkVkBoundResourceC::imported(
                    base_kind,
                    0,
                    binding_base.saturating_add(fallback_reg),
                    0,
                    res_id,
                    emit_offset,
                    range,
                ));
            }
        }

        if pso.kind == PsoKind::Graphics {
            for vb in &req.vertex_buffers {
                let Some((res_id, ImportedResourceKind::Buffer(buf_desc))) =
                    is_imported(self, vb.resource_ptr)
                else {
                    continue;
                };
                let avail = buf_desc.size_bytes.saturating_sub(vb.byte_offset);
                let range = if vb.size_bytes > 0 {
                    vb.size_bytes.min(avail)
                } else {
                    avail
                };
                if range > 0 {
                    out.push(ArkVkBoundResourceC::imported(
                        ARK_VK_RESOURCE_KIND_VERTEX_BUFFER,
                        vb.slot,
                        0,
                        0,
                        res_id,
                        vb.byte_offset,
                        range,
                    ));
                }
            }
            if let Some(ib) = req.index_buffer {
                if let Some((res_id, ImportedResourceKind::Buffer(buf_desc))) =
                    is_imported(self, ib.resource_ptr)
                {
                    let avail = buf_desc.size_bytes.saturating_sub(ib.byte_offset);
                    let range = if ib.size_bytes > 0 {
                        ib.size_bytes.min(avail)
                    } else {
                        avail
                    };
                    if range > 0 {
                        out.push(ArkVkBoundResourceC::imported(
                            ARK_VK_RESOURCE_KIND_INDEX_BUFFER,
                            0,
                            0,
                            ib.dxgi_format,
                            res_id,
                            ib.byte_offset,
                            range,
                        ));
                    }
                }
            }
            for &(rt_idx, ptr) in &req.rtv_resource_ptrs {
                if let Some((res_id, ImportedResourceKind::Texture(_))) = is_imported(self, ptr) {
                    // offset_or_layout=1: content persists across D3D12 draws,
                    // so the bridge seeds shadow offscreens with a LOAD copy.
                    out.push(ArkVkBoundResourceC::imported(
                        ARK_VK_RESOURCE_KIND_RENDER_TARGET,
                        rt_idx,
                        0,
                        0,
                        res_id,
                        1,
                        0,
                    ));
                }
            }
            if let Some(dsv_ptr) = req.dsv_resource_ptr {
                if let Some((res_id, ImportedResourceKind::Texture(_))) = is_imported(self, dsv_ptr) {
                    out.push(ArkVkBoundResourceC::imported(
                        ARK_VK_RESOURCE_KIND_DEPTH_TARGET,
                        0,
                        0,
                        0,
                        res_id,
                        1,
                        0,
                    ));
                }
            }
        }

        out
    }

    fn demote_policy(&mut self, pass_sig: &str, pso_hash: &str) {
        if let Some(pol) = self.policies.get_mut(&(pass_sig.to_owned(), pso_hash.to_owned())) {
            pol.desired_eligibility = PassEligibilityC::NativeOnly;
            pol.e010_receipt = None;
        }
    }

    fn record_native_fallback(
        &mut self,
        frame_index: u64,
        pass_name: &str,
        pass_sig: &str,
        pso_hash: &str,
        reason: NativeFallbackReasonC,
    ) -> PassCutoverOutcome {
        self.native_fallback_passes += 1;
        self.push_receipt(ClientPassReceipt {
            frame_index,
            pass_name: pass_name.to_owned(),
            pass_signature: pass_sig.to_owned(),
            pso_hash: pso_hash.to_owned(),
            spirv_hash: String::new(),
            e010_receipt_hash: None,
            decision: PassEligibilityC::NativeOnly,
            fallback_reason: reason,
            executed_on_vulkan: false,
            replaced_native: false,
            vulkan_gpu_ms: 0.0,
            acquire_fence_value: 0,
            signal_fence_value: 0,
            imported_resource_count: 0,
            cull_reason: None,
            hardening_reason: None,
        });
        PassCutoverOutcome::native(reason)
    }

    fn push_receipt(&mut self, receipt: ClientPassReceipt) {
        let seq = self.next_receipt_seq;
        self.next_receipt_seq = self.next_receipt_seq.saturating_add(1);
        if receipt.executed_on_vulkan {
            self.vulkan_receipt_since_flush = true;
            if self.vulkan_receipts.len() >= MAX_RETAINED_VULKAN_RECEIPTS {
                self.vulkan_receipts.pop_front();
            }
            self.vulkan_receipts.push_back((seq, receipt));
        } else {
            if self.native_receipts.len() >= MAX_RETAINED_NATIVE_RECEIPTS {
                self.native_receipts.pop_front();
            }
            self.native_receipts.push_back((seq, receipt));
        }
        self.receipts_dirty = true;
    }

    // -------------------------------------------------------------------------
    // Frame Boundary, Atomic JSON Receipt Flush & Leak-Free Reset/Detach
    // -------------------------------------------------------------------------

    pub fn on_present_frame(&mut self, frame_index: u64) {
        self.on_present_frame_with_world(frame_index, self.world_active);
    }

    pub fn on_present_frame_with_world(&mut self, frame_index: u64, world_active: bool) {
        Self::breadcrumb(CrashPhase::PresentHandoff, self.current_pass_seq, "", 0, 0, self.current_free_vram_mb());
        crash_guard::set_pass_seq(self.current_pass_seq);
        self.vis_culler.begin_frame(frame_index);
        self.current_frame = frame_index;
        self.world_active = world_active;
        if world_active {
            self.world_active_frames = self.world_active_frames.saturating_add(1);
        } else {
            self.world_active_frames = 0;
        }
        self.shadow_passes_this_frame = 0;
        self.shadow_compile_attempts_this_frame = 0;
        if frame_index > 0 && frame_index % 60 == 0 {
            let stale = self
                .resource_table
                .as_mut()
                .map(|t| t.evict_stale(frame_index, DEFAULT_STALE_EVICT_FRAMES))
                .unwrap_or_default();
            if !stale.is_empty() {
                self.evict_entries_from_backend(stale);
            }
        }
        // Flush same-frame when a Vulkan-executed receipt landed: the 2048-slot
        // native ring evicts early receipts within a few frames at live rates,
        // so a periodic-only flush loses the seq=0..N ladder evidence.
        let should_flush = self.receipts_dirty
            && (self.vulkan_receipt_since_flush
                || !self.ever_flushed_receipts
                || frame_index % RECEIPT_FLUSH_FRAME_INTERVAL == 0);
        if should_flush {
            if let Some(path) = self.config.receipts_out.clone() {
                if self.flush_receipts_to_path(&path).is_ok() {
                    self.receipts_dirty = false;
                    self.ever_flushed_receipts = true;
                    self.vulkan_receipt_since_flush = false;
                }
            }
        }
    }

    pub fn serialize_receipts_json(&self) -> String {
        let tel = self.telemetry();
        let active_imported = self.resource_table.as_ref().map_or(0, ImportedResourceTable::len);
        let fence = self
            .timeline_clock
            .as_ref()
            .map_or(0, PassTimelineClock::last_issued_value);
        let all_receipts = self.receipts();
        let mut out = String::with_capacity(512 + all_receipts.len() * 220);
        out.push_str("{\n");
        out.push_str(&format!(
            "  \"schema_version\": {PASS_RECEIPT_SCHEMA_VERSION},\n"
        ));
        out.push_str(&format!("  \"telemetry\": {},\n", tel.to_json()));
        out.push_str(&format!("  \"imported_resources_active\": {active_imported},\n"));
        out.push_str(&format!("  \"timeline_fence\": {fence},\n"));
        out.push_str("  \"receipts\": [");
        for (idx, r) in all_receipts.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let e010_json = match &r.e010_receipt_hash {
                Some(h) => format!("\"{}\"", json_escape(h)),
                None => "null".to_owned(),
            };
            let gpu_ms = if r.vulkan_gpu_ms.is_finite() {
                r.vulkan_gpu_ms.max(0.0)
            } else {
                0.0
            };
            let fallback_str = match r.hardening_reason {
                Some(reason) => reason.as_str(),
                None => r.fallback_reason.as_str(),
            };
            let cull_json = match r.cull_reason {
                Some(reason) => format!("\"{}\"", reason.as_str()),
                None => "null".to_owned(),
            };
            out.push_str(&format!(
                "\n    {{\"frame_index\":{},\"pass_name\":\"{}\",\"pass_signature\":\"{}\",\"pso_hash\":\"{}\",\"spirv_hash\":\"{}\",\"e010_receipt_hash\":{},\"decision\":\"{}\",\"fallback_reason\":\"{}\",\"executed_on_vulkan\":{},\"replaced_native\":{},\"vulkan_gpu_ms\":{:.3},\"acquire_fence_value\":{},\"signal_fence_value\":{},\"imported_resource_count\":{},\"cull_reason\":{}}}",
                r.frame_index,
                json_escape(&r.pass_name),
                json_escape(&r.pass_signature),
                json_escape(&r.pso_hash),
                json_escape(&r.spirv_hash),
                e010_json,
                r.decision.as_str(),
                fallback_str,
                r.executed_on_vulkan,
                r.replaced_native,
                gpu_ms,
                r.acquire_fence_value,
                r.signal_fence_value,
                r.imported_resource_count,
                cull_json,
            ));
        }
        if !all_receipts.is_empty() {
            out.push('\n');
        }
        out.push_str("  ]\n}\n");
        out
    }

    pub fn flush_receipts_to_path(&self, path: &Path) -> std::io::Result<usize> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            ".{}.tmp.{}.{seq}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("real_shader_receipts.json"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        let total_receipts = self.vulkan_receipts.len() + self.native_receipts.len();
        let json = self.serialize_receipts_json();
        {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }
        let _ = fs::remove_file(path);
        fs::rename(&tmp_path, path)?;
        Ok(total_receipts)
    }

    /// Evicts and closes every imported Vulkan + Win32 NT shared handle immediately (`0` leaks).
    pub fn reset_resources(&mut self) {
        let drained = self
            .resource_table
            .as_mut()
            .map(ImportedResourceTable::drain_all)
            .unwrap_or_default();
        if !drained.is_empty() {
            self.evict_entries_from_backend(drained);
        }
        self.cmd_lists.clear();
        self.rtv_targets.clear();
        self.dsv_targets.clear();
    }

    /// Flushes configured receipts, drains all imported NT handles, and shuts down the backend DLL.
    pub fn detach(&mut self) {
        Self::breadcrumb(CrashPhase::Idle, self.current_pass_seq, "", 0, 0, None);
        if self.receipts_dirty {
            if let Some(path) = self.config.receipts_out.clone() {
                let _ = self.flush_receipts_to_path(&path);
                self.receipts_dirty = false;
            }
        }
        self.reset_resources();
        self.tracked_resources.clear();
        self.resource_table = None;
        self.timeline_clock = None;
        self.exporter = None;
        if let Some(mut backend) = self.backend.take() {
            backend.shutdown();
        }
        self.active = false;
    }
}

impl Drop for RealShaderPassCoordinator {
    fn drop(&mut self) {
        self.detach();
    }
}

#[inline]
fn slice_ptr(bytes: &[u8]) -> *const u8 {
    if bytes.is_empty() {
        core::ptr::null()
    } else {
        bytes.as_ptr()
    }
}

// =============================================================================
// 7. Windows Dynamic `'ARKV'` DLL Loader & Live D3D12 Resource Exporter
// =============================================================================

#[cfg(windows)]
mod win_live {
    use std::ffi::{CStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;

    use ark_swapchain_interop::d3d12_export::win32::query_d3d12_adapter_luid;
    use ark_swapchain_interop::d3d12_resource_import::win32::{
        describe_d3d12_resource, export_existing_d3d12_resource_handle,
    };
    use ark_swapchain_interop::d3d12_resource_import::ImportedResourceKind;
    use ark_swapchain_interop::{AdapterLuid, InteropError, OwnedWin32Handle};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_FLAGS, ID3D12Device, ID3D12Resource,
    };
    use windows_core::{IUnknown, Interface};

    use super::{
        ARK_VK_ERR_BUFFER_TOO_SMALL, ARK_VK_OK, ARK_VK_SYM_ABI_VERSION, ARK_VK_SYM_CREATE,
        ARK_VK_SYM_DESTROY, ARK_VK_SYM_EVICT_RESOURCE, ARK_VK_SYM_IMPORT_RESOURCE,
        ARK_VK_SYM_LAST_RECEIPT, ARK_VK_SYM_LAST_RECEIPT_JSON, ARK_VK_SYM_REGISTER_PSO,
        ARK_VK_SYM_SUBMIT_PASS, ArkVkPassReceiptC, ArkVkPassSubmitC, ArkVkPipelineConfigC,
        ArkVkPipelineHandle, ArkVkPsoRegistrationC, ArkVkResourceImportC, PIPELINE_ABI_MAGIC,
        PIPELINE_ABI_VERSION, RealShaderCutoverConfig, ResourceExportError, ResourceHandleExporter,
        VkPipelineBackend, slice_ptr,
    };

    type AbiVersionFn = unsafe extern "C" fn() -> u32;
    type CreateFn =
        unsafe extern "C" fn(*const ArkVkPipelineConfigC, *mut *mut ArkVkPipelineHandle) -> i32;
    type RegisterPsoFn =
        unsafe extern "C" fn(*mut ArkVkPipelineHandle, *const ArkVkPsoRegistrationC) -> i32;
    type ImportResourceFn =
        unsafe extern "C" fn(*mut ArkVkPipelineHandle, *const ArkVkResourceImportC) -> i32;
    type EvictResourceFn = unsafe extern "C" fn(*mut ArkVkPipelineHandle, u64) -> i32;
    type SubmitPassFn = unsafe extern "C" fn(
        *mut ArkVkPipelineHandle,
        *const ArkVkPassSubmitC,
        *mut ArkVkPassReceiptC,
    ) -> i32;
    type LastReceiptFn =
        unsafe extern "C" fn(*const ArkVkPipelineHandle, *mut ArkVkPassReceiptC) -> i32;
    type LastReceiptJsonFn =
        unsafe extern "C" fn(*const ArkVkPipelineHandle, *mut u8, usize, *mut usize) -> i32;
    type DestroyFn = unsafe extern "C" fn(*mut ArkVkPipelineHandle) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
        fn GetModuleHandleExW(flags: u32, address: *const u16, out: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, buf: *mut u16, size: u32) -> u32;
    }

    /// Resolves the directory containing `asa_client_prof.dll` itself (sibling DLL lookup).
    pub fn current_module_dir() -> Option<PathBuf> {
        let mut hmod: *mut c_void = null_mut();
        // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS (0x4) | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT (0x2)
        let ok = unsafe {
            GetModuleHandleExW(0x4 | 0x2, current_module_dir as *const () as *const u16, &mut hmod)
        };
        if ok == 0 || hmod.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 {
            return None;
        }
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
        path.parent().map(Path::to_path_buf)
    }

    struct DllModuleGuard(*mut c_void);

    impl DllModuleGuard {
        fn open(path: &Path) -> Result<Self, String> {
            if !path.is_absolute() {
                return Err(format!(
                    "ark_vk_pipeline DLL path must be absolute: {}",
                    path.display()
                ));
            }
            if !path.exists() {
                return Err(format!("ark_vk_pipeline DLL not found: {}", path.display()));
            }
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            // LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR (0x0100) | LOAD_LIBRARY_SEARCH_SYSTEM32 (0x0800)
            let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), 0x0100 | 0x0800) };
            if module.is_null() {
                return Err(format!(
                    "LoadLibraryExW({}) failed: {}",
                    path.display(),
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self(module))
        }

        fn symbol(&self, name: &CStr) -> Result<*const c_void, String> {
            let ptr = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
            if ptr.is_null() {
                Err(format!(
                    "missing ark_vk_pipeline export {}",
                    name.to_string_lossy()
                ))
            } else {
                Ok(ptr)
            }
        }
    }

    impl Drop for DllModuleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { FreeLibrary(self.0) };
                self.0 = null_mut();
            }
        }
    }

    /// Fail-closed dynamic loader for `ark_vk_pipeline.dll` (`'ARKV'` v2 C-ABI).
    /// Destroys the pipeline handle strictly BEFORE `FreeLibrary`.
    pub struct ArkVkPipelineDll {
        handle: *mut ArkVkPipelineHandle,
        abi_version_fn: AbiVersionFn,
        register_pso_fn: RegisterPsoFn,
        import_resource_fn: ImportResourceFn,
        evict_resource_fn: EvictResourceFn,
        submit_pass_fn: SubmitPassFn,
        last_receipt_fn: LastReceiptFn,
        last_receipt_json_fn: LastReceiptJsonFn,
        destroy_fn: DestroyFn,
        _module: DllModuleGuard,
    }

    // `ArkVkPipelineHandle` synchronizes internal state with a poisoned-safe `Mutex`.
    unsafe impl Send for ArkVkPipelineDll {}

    impl ArkVkPipelineDll {
        /// Loads `ark_vk_pipeline.dll` dynamically via Win32 `LoadLibraryExW` / `GetProcAddress`,
        /// verifies `ark_vk_pipeline_abi_version() == 1`, and creates an `'ARKV'` pipeline handle.
        pub fn load(path: &Path, cfg: &RealShaderCutoverConfig) -> Result<Self, String> {
            Self::open(path, cfg)
        }

        pub fn open(path: &Path, cfg: &RealShaderCutoverConfig) -> Result<Self, String> {
            let module = DllModuleGuard::open(path)?;
            let abi_version_fn: AbiVersionFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_ABI_VERSION)?) };
            let actual = unsafe { abi_version_fn() };
            if actual != PIPELINE_ABI_VERSION {
                return Err(format!(
                    "ark_vk_pipeline ABI mismatch: got {actual}, expected {PIPELINE_ABI_VERSION}"
                ));
            }

            let create_fn: CreateFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_CREATE)?) };
            let register_pso_fn: RegisterPsoFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_REGISTER_PSO)?) };
            let import_resource_fn: ImportResourceFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_IMPORT_RESOURCE)?) };
            let evict_resource_fn: EvictResourceFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_EVICT_RESOURCE)?) };
            let submit_pass_fn: SubmitPassFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_SUBMIT_PASS)?) };
            let last_receipt_fn: LastReceiptFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_LAST_RECEIPT)?) };
            let last_receipt_json_fn: LastReceiptJsonFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_LAST_RECEIPT_JSON)?) };
            let destroy_fn: DestroyFn =
                unsafe { std::mem::transmute(module.symbol(ARK_VK_SYM_DESTROY)?) };

            let cache_str = cfg
                .cache_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let icd_str = cfg
                .icd_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let c_cfg = ArkVkPipelineConfigC {
                magic: PIPELINE_ABI_MAGIC,
                abi_version: PIPELINE_ABI_VERSION,
                enable_gpu: u32::from(cfg.enable_gpu),
                validate_spirv: u32::from(cfg.validate_spirv),
                cache_dir_utf8: slice_ptr(cache_str.as_bytes()),
                cache_dir_len: cache_str.len() as u64,
                icd_path_utf8: slice_ptr(icd_str.as_bytes()),
                icd_path_len: icd_str.len() as u64,
                allow_cpu_scratch: 0,
                _pad0: 0,
            };

            let mut handle: *mut ArkVkPipelineHandle = null_mut();
            let rc = unsafe { create_fn(&c_cfg, &mut handle) };
            if rc != ARK_VK_OK || handle.is_null() {
                return Err(format!("ark_vk_pipeline_create failed rc={rc}"));
            }

            Ok(Self {
                handle,
                abi_version_fn,
                register_pso_fn,
                import_resource_fn,
                evict_resource_fn,
                submit_pass_fn,
                last_receipt_fn,
                last_receipt_json_fn,
                destroy_fn,
                _module: module,
            })
        }
    }

    impl VkPipelineBackend for ArkVkPipelineDll {
        fn abi_version(&self) -> u32 {
            unsafe { (self.abi_version_fn)() }
        }

        fn register_pso(&mut self, desc: &ArkVkPsoRegistrationC) -> i32 {
            if self.handle.is_null() {
                return super::ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.register_pso_fn)(self.handle, desc) }
        }

        fn import_resource(&mut self, desc: &ArkVkResourceImportC) -> i32 {
            if self.handle.is_null() {
                return super::ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.import_resource_fn)(self.handle, desc) }
        }

        fn evict_resource(&mut self, resource_id: u64) -> i32 {
            if self.handle.is_null() {
                return super::ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.evict_resource_fn)(self.handle, resource_id) }
        }

        fn submit_pass(
            &mut self,
            submit: &ArkVkPassSubmitC,
            out_receipt: &mut ArkVkPassReceiptC,
        ) -> i32 {
            if self.handle.is_null() {
                return super::ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.submit_pass_fn)(self.handle, submit, out_receipt) }
        }

        fn last_receipt(&self, out_receipt: &mut ArkVkPassReceiptC) -> i32 {
            if self.handle.is_null() {
                return super::ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.last_receipt_fn)(self.handle, out_receipt) }
        }

        fn last_receipt_json(&self) -> Result<String, i32> {
            if self.handle.is_null() {
                return Err(super::ARK_VK_ERR_NULL_PTR);
            }
            let mut buf = vec![0u8; 4096];
            let mut written = 0usize;
            let mut rc = unsafe {
                (self.last_receipt_json_fn)(self.handle, buf.as_mut_ptr(), buf.len(), &mut written)
            };
            if rc == ARK_VK_ERR_BUFFER_TOO_SMALL && written > buf.len() && written <= 1024 * 1024 {
                buf.resize(written, 0);
                rc = unsafe {
                    (self.last_receipt_json_fn)(
                        self.handle,
                        buf.as_mut_ptr(),
                        buf.len(),
                        &mut written,
                    )
                };
            }
            if rc != ARK_VK_OK {
                return Err(rc);
            }
            Ok(String::from_utf8_lossy(&buf[..written.min(buf.len())]).into_owned())
        }

        fn shutdown(&mut self) {
            if !self.handle.is_null() {
                let h = self.handle;
                self.handle = null_mut();
                unsafe {
                    let _ = (self.destroy_fn)(h);
                }
            }
        }
    }

    impl Drop for ArkVkPipelineDll {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    /// Live Windows D3D12 lazy shared-handle exporter using `ark_swapchain_interop::d3d12_resource_import::win32`.
    pub struct Win32D3d12ResourceExporter {
        device: ID3D12Device,
        adapter_luid: AdapterLuid,
    }

    // `ID3D12Device` is free-threaded per D3D12 specification.
    unsafe impl Send for Win32D3d12ResourceExporter {}

    impl Win32D3d12ResourceExporter {
        pub fn new(device: ID3D12Device) -> Result<Self, String> {
            let adapter_luid = query_d3d12_adapter_luid(&device)
                .map_err(|e| format!("query_d3d12_adapter_luid failed: {e}"))?;
            Ok(Self {
                device,
                adapter_luid,
            })
        }
    }

    impl ResourceHandleExporter for Win32D3d12ResourceExporter {
        fn adapter_luid(&self) -> AdapterLuid {
            self.adapter_luid
        }

        fn export_resource(
            &mut self,
            resource_ptr: usize,
            known_kind: Option<ImportedResourceKind>,
        ) -> Result<(AdapterLuid, ImportedResourceKind, OwnedWin32Handle), ResourceExportError> {
            if resource_ptr < 0x1_0000 {
                return Err(ResourceExportError::Fatal(format!(
                    "invalid D3D12 resource pointer {resource_ptr:#x}"
                )));
            }
            let resource: ID3D12Resource = unsafe {
                let borrowed = core::mem::ManuallyDrop::new(IUnknown::from_raw(
                    resource_ptr as *mut c_void,
                ));
                borrowed
                    .cast::<ID3D12Resource>()
                    .map_err(|e| {
                        // Stale/reused pointer (resource destroyed, memory recycled):
                        // fail closed cleanly like an unshared resource, never poison
                        // `last_error` for the whole run.
                        ResourceExportError::UnsharedResource(format!(
                            "cast<ID3D12Resource>({resource_ptr:#x}) failed: {e}"
                        ))
                    })?
            };
            // Check D3D12_HEAP_FLAG_SHARED before calling CreateSharedHandle so non-shared
            // UE5 resources fail closed cleanly without COM error noise.
            let mut heap_flags = D3D12_HEAP_FLAGS(0);
            if unsafe { resource.GetHeapProperties(None, Some(&mut heap_flags)) }.is_ok()
                && (heap_flags & D3D12_HEAP_FLAG_SHARED).0 == 0
            {
                return Err(ResourceExportError::UnsharedResource(format!(
                    "resource {resource_ptr:#x} heap_flags={:#x} lacks D3D12_HEAP_FLAG_SHARED",
                    heap_flags.0
                )));
            }
            let kind = match known_kind {
                Some(k) => k,
                None => describe_d3d12_resource(&resource).map_err(|e| {
                    ResourceExportError::Fatal(format!(
                        "describe_d3d12_resource({resource_ptr:#x}) failed: {e}"
                    ))
                })?,
            };
            let shared = export_existing_d3d12_resource_handle(
                &self.device,
                &resource,
                resource_ptr as u64,
                1,
                self.adapter_luid,
                kind,
                None,
            )
            .map_err(|e| match e {
                InteropError::Win32Api { code, .. }
                    if code == 0x8007_0057u32 as i32 || code == 0x8007_0005u32 as i32 =>
                {
                    ResourceExportError::UnsharedResource(format!(
                        "resource {resource_ptr:#x} rejected CreateSharedHandle ({e})"
                    ))
                }
                other => ResourceExportError::Fatal(format!(
                    "export_existing_d3d12_resource_handle({resource_ptr:#x}) failed: {other}"
                )),
            })?;
            Ok((shared.adapter_luid, shared.kind, shared.handle))
        }
    }
}

#[cfg(windows)]
pub use win_live::ArkVkPipelineDll;

// =============================================================================
// 8. Global Process Singleton & Lifecycle Entry Points (`lib.rs`, `hooks.rs`, `runtime.rs`)
// =============================================================================

static CUTOVER_ACTIVE: AtomicBool = AtomicBool::new(false);
static CUTOVER_OPTED_IN: AtomicBool = AtomicBool::new(false);

/// Hook-side cross-API sync state written by `d3d12_capture/hooks.rs`:
/// `true` once any registered D3D12 queue has been signalled but not yet
/// proven GPU-quiet. Zero-lock atomic so the draw hooks never contend on
/// the coordinator mutex (Present holds a reentrancy guard while calling
/// into the coordinator — a hook-side lock self-deadlocks the render
/// thread). The authoritative check is in `submit_pass` under the lock.
pub static SYNC_GATE_NOT_QUIET: AtomicBool = AtomicBool::new(false);

/// Sets/clears the hook-side sync-gate state. Called by the hooks after
/// signalling a queue (`true`) and after a bounded wait proves quiescence
/// (`false`).
pub fn note_d3d12_sync_pending(pending: bool) {
    SYNC_GATE_NOT_QUIET.store(pending, Ordering::Release);
}

#[inline]
fn sync_gate_not_quiet() -> bool {
    SYNC_GATE_NOT_QUIET.load(Ordering::Acquire)
}

/// Phase 2 · Track 3d DCC guard: while held, the pass's color RT(s)/DSV are
/// in `D3D12_RESOURCE_STATE_COMMON` (NVIDIA DCC decompressed) so the bridge's
/// Vulkan seed copy/native readback reads them spec-legally. Restored to
/// `RENDER_TARGET`/`DEPTH_WRITE` immediately after the Vulkan submit.
/// On non-Windows (offline tests, no D3D12) the guard is a no-op token.
#[cfg(windows)]
pub(crate) struct AttachmentDecompressGuard(crate::d3d12_capture::hooks::DccDecompressGuard);
#[cfg(not(windows))]
pub(crate) struct AttachmentDecompressGuard;

#[cfg(windows)]
fn decompress_attachments_for_vulkan(
    rt_ptrs: &[usize],
    dsv_ptr: Option<usize>,
) -> Option<AttachmentDecompressGuard> {
    crate::d3d12_capture::hooks::decompress_attachments_to_common(rt_ptrs, dsv_ptr)
        .map(AttachmentDecompressGuard)
}

#[cfg(not(windows))]
fn decompress_attachments_for_vulkan(
    _rt_ptrs: &[usize],
    _dsv_ptr: Option<usize>,
) -> Option<AttachmentDecompressGuard> {
    Some(AttachmentDecompressGuard)
}

#[cfg(windows)]
fn restore_attachments_after_vulkan(guard: AttachmentDecompressGuard) {
    crate::d3d12_capture::hooks::restore_attachments_from_common(guard.0);
}

#[cfg(not(windows))]
fn restore_attachments_after_vulkan(_guard: AttachmentDecompressGuard) {}
/// Latched from config at `attach()`; promotion additionally requires `CUTOVER_ACTIVE`.
static PROMOTE_SHARED_HEAPS: AtomicBool = AtomicBool::new(false);
static PROMOTED_SHARED_HEAPS: AtomicU64 = AtomicU64::new(0);
static SHARED_HEAP_FALLBACKS: AtomicU64 = AtomicU64::new(0);

/// `true` only when cutover is active AND shared-heap promotion was opted in.
#[inline]
pub fn is_shared_heap_promotion_active() -> bool {
    CUTOVER_ACTIVE.load(Ordering::Acquire) && PROMOTE_SHARED_HEAPS.load(Ordering::Acquire)
}

/// Records one promotion outcome from the D3D12 hooks (telemetry only, never fatal).
pub fn note_shared_heap_promotion(used_fallback: bool) {
    if used_fallback {
        SHARED_HEAP_FALLBACKS.fetch_add(1, Ordering::AcqRel);
    } else {
        PROMOTED_SHARED_HEAPS.fetch_add(1, Ordering::AcqRel);
    }
}
static GLOBAL_COORDINATOR: Mutex<Option<RealShaderPassCoordinator>> = Mutex::new(None);
static LAST_INIT_ERROR: Mutex<Option<String>> = Mutex::new(None);

#[inline]
fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// 1-instruction atomic fast-path checked by `d3d12_capture/hooks.rs` before forwarding.
#[inline]
pub fn is_active() -> bool {
    CUTOVER_ACTIVE.load(Ordering::Acquire)
}

/// Returns current telemetry counters for `runtime.rs` JSONL window snapshots.
/// Zero locks on the default-off fast path.
pub fn telemetry_snapshot() -> RealShaderCutoverTelemetry {
    if !CUTOVER_OPTED_IN.load(Ordering::Acquire) {
        return RealShaderCutoverTelemetry::default();
    }
    let guard = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(coord) = guard.as_ref() {
        let mut tel = coord.telemetry();
        tel.promoted_shared_heaps = PROMOTED_SHARED_HEAPS.load(Ordering::Acquire);
        tel.shared_heap_fallbacks = SHARED_HEAP_FALLBACKS.load(Ordering::Acquire);
        tel
    } else {
        let last_error = lock_recover(&LAST_INIT_ERROR).clone();
        RealShaderCutoverTelemetry {
            active: false,
            last_error,
            ..RealShaderCutoverTelemetry::default()
        }
    }
}

/// Formats `real_shader_cutover` telemetry JSON for `runtime.rs`.
pub fn window_json() -> String {
    telemetry_snapshot().to_json()
}

#[cfg(windows)]
thread_local! {
    static IN_CUTOVER_CALL: Cell<u32> = const { Cell::new(0) };
}

#[cfg(windows)]
struct CutoverReentrancyGuard;
#[cfg(windows)]
impl CutoverReentrancyGuard {
    #[inline]
    fn try_enter() -> Option<Self> {
        IN_CUTOVER_CALL.with(|c| {
            if c.get() > 0 {
                None
            } else {
                c.set(1);
                Some(Self)
            }
        })
    }
}
#[cfg(windows)]
impl Drop for CutoverReentrancyGuard {
    fn drop(&mut self) {
        IN_CUTOVER_CALL.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Opt-in lifecycle attach invoked from `asa_payload_attach` (default OFF = zero-overhead no-op).
#[cfg(windows)]
pub fn attach(_host: Option<&crate::host_abi::ClientHostApi>) -> bool {
    let cfg = RealShaderCutoverConfig::from_env();
    if !cfg.enabled {
        return false;
    }
    let shadow_mode = cfg.shadow_mode;
    let max_shadow = cfg.max_shadow_passes_per_frame;
    let promote_shared = cfg.promote_shared_heaps;
    let pass_filter = cfg.pass_filter.as_str().map(str::to_owned);
    // Crash flight recorder: install the VEH once at attach (removed on detach).
    crash_guard::install_crash_guard(cfg.crash_breadcrumb_path.clone());
    // Seed the lock-free DXGI sample once at attach (1 Hz runtime poll refreshes it;
    // per-pass guard checks then stay COM-free on the render thread).
    if let Ok(snap) = crate::vram::query_vram_snapshot() {
        crate::vram::publish_vram_sample(&snap);
        crash_guard::note_vram_sample_mb(snap.local_budget_mb, snap.local_usage_mb);
    }
    PROMOTE_SHARED_HEAPS.store(promote_shared, Ordering::Release);
    CUTOVER_OPTED_IN.store(true, Ordering::Release);
    let self_dir = win_live::current_module_dir();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let Some(dll_path) =
        resolve_pipeline_dll_path(&cfg, self_dir.as_deref(), exe_dir.as_deref())
    else {
        let err = "unable to resolve ark_vk_pipeline.dll path".to_owned();
        *lock_recover(&LAST_INIT_ERROR) = Some(err.clone());
        eprintln!("asa-client-prof real_shader_cutover: {err} -> fail closed to native D3D12");
        return false;
    };

    match win_live::ArkVkPipelineDll::open(&dll_path, &cfg) {
        Ok(dll) => {
            let coord = RealShaderPassCoordinator::new(cfg, Some(Box::new(dll)), None);
            let ok = coord.is_active();
            let err = coord.telemetry().last_error;
            *lock_recover(&GLOBAL_COORDINATOR) = Some(coord);
            *lock_recover(&LAST_INIT_ERROR) = err.clone();
            CUTOVER_ACTIVE.store(ok, Ordering::Release);
            if ok {
                eprintln!(
                    "asa-client-prof real_shader_cutover: armed ('ARKV' ABI v{PIPELINE_ABI_VERSION}, dll={}, shadow_mode={shadow_mode}, max_shadow_passes={max_shadow}, pass_filter={pass_filter:?})",
                    dll_path.display()
                );
            } else if let Some(msg) = err {
                eprintln!("asa-client-prof real_shader_cutover: disabled ({msg})");
            }
            ok
        }
        Err(err) => {
            *lock_recover(&LAST_INIT_ERROR) = Some(err.clone());
            CUTOVER_ACTIVE.store(false, Ordering::Release);
            eprintln!("asa-client-prof real_shader_cutover: {err} -> fail closed to native D3D12");
            false
        }
    }
}

/// Clean teardown invoked from `asa_payload_detach` AFTER `d3d12_capture::detach()`.
#[cfg(windows)]
pub fn detach() {
    CUTOVER_ACTIVE.store(false, Ordering::Release);
    PROMOTE_SHARED_HEAPS.store(false, Ordering::Release);
    CUTOVER_OPTED_IN.store(false, Ordering::Release);
    if let Some(mut coord) = lock_recover(&GLOBAL_COORDINATOR).take() {
        coord.detach();
    }
    crash_guard::flush_breadcrumb_if_configured();
    crash_guard::uninstall_crash_guard();
    *lock_recover(&LAST_INIT_ERROR) = None;
}

/// Non-Windows attach/detach no-ops for cross-platform compilation.
#[cfg(not(windows))]
pub fn attach() -> bool {
    false
}

#[cfg(not(windows))]
pub fn detach() {
    CUTOVER_ACTIVE.store(false, Ordering::Release);
    CUTOVER_OPTED_IN.store(false, Ordering::Release);
    if let Some(mut coord) = lock_recover(&GLOBAL_COORDINATOR).take() {
        coord.detach();
    }
    crash_guard::flush_breadcrumb_if_configured();
    crash_guard::uninstall_crash_guard();
    *lock_recover(&LAST_INIT_ERROR) = None;
}

/// Lazily binds the live `ID3D12Device` adapter LUID & shared-handle exporter once captured.
#[cfg(windows)]
pub(crate) fn on_d3d12_device_ready(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) {
    if !is_active() {
        return;
    }
    let exporter = match win_live::Win32D3d12ResourceExporter::new(device.clone()) {
        Ok(e) => e,
        Err(err) => {
            let mut g = lock_recover(&GLOBAL_COORDINATOR);
            if let Some(c) = g.as_mut() {
                c.set_last_error(err);
            }
            return;
        }
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        if let Err(err) = c.attach_device_exporter(Box::new(exporter)) {
            c.set_last_error(err);
        }
    }
}

#[cfg(windows)]
pub(crate) fn on_create_pso(input: PsoRegistrationInput) {
    if !is_active() {
        return;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        let _ = c.register_pso(input);
    }
}

#[cfg(windows)]
pub(crate) fn on_track_resource(rec: &ResourceDescRecord) {
    if !is_active() {
        return;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.track_resource_desc(rec);
    }
}

#[cfg(windows)]
pub(crate) fn on_track_view_handle_meta(
    cpu_handle: usize,
    resource_ptr: usize,
    resource_id: Option<u64>,
    dxgi_format: u32,
    is_dsv: bool,
) {
    if !is_active() {
        return;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.track_view_handle_with_meta(cpu_handle, resource_ptr, resource_id, dxgi_format, is_dsv);
    }
}

#[cfg(windows)]
pub(crate) fn on_present_frame(frame_index: u64, world_active: bool) {
    if !is_active() {
        return;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_present_frame_with_world(frame_index, world_active);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_reset(cl_id: usize, initial_pso_ptr: usize) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_reset(cl_id, initial_pso_ptr);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_begin_event(cl_id: usize, name: &str) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_begin_event(cl_id, name);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_end_event(cl_id: usize) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_end_event(cl_id);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_set_pipeline_state(cl_id: usize, pso_ptr: usize) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_set_pipeline_state(cl_id, pso_ptr);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_om_set_render_targets(
    cl_id: usize,
    rtvs: &[usize],
    dsv: Option<usize>,
) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_om_set_render_targets(cl_id, rtvs, dsv);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_set_root_32bit_constants(
    cl_id: usize,
    is_compute: bool,
    param_index: u32,
    dest_offset: u32,
    values: &[u32],
) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_set_root_32bit_constants(cl_id, is_compute, param_index, dest_offset, values);
    }
}

#[cfg(windows)]
pub(crate) fn on_track_root_signature(rs_ptr: usize, blob: &[u8]) {
    if !is_active() {
        return;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.track_root_signature(rs_ptr, blob);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_set_root_signature(cl_id: usize, is_compute: bool, rs_ptr: usize) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_set_root_signature(cl_id, is_compute, rs_ptr);
    }
}

#[cfg(windows)]
pub(crate) fn on_track_cbv_srv_uav_handle(
    cpu_handle: usize,
    resource_ptr: usize,
    resource_id: Option<u64>,
    dxgi_format: u32,
    buffer_gpu_va: Option<u64>,
    buffer_size: Option<u32>,
) {
    if !is_active() {
        return;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.track_cbv_srv_uav_handle(
            cpu_handle,
            resource_ptr,
            resource_id,
            dxgi_format,
            buffer_gpu_va,
            buffer_size,
        );
    }
}

#[cfg(windows)]
pub(crate) fn on_track_descriptor_heap(
    heap_ptr: usize,
    cpu_start: usize,
    gpu_start: usize,
    increment: u32,
    is_sampler: bool,
) {
    if !is_active() {
        return;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.track_descriptor_heap(heap_ptr, cpu_start, gpu_start, increment, is_sampler);
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_set_root_descriptor_table(
    cl_id: usize,
    kind: RootBindKind,
    root_param_index: u32,
    gpu_handle: usize,
) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_set_root_descriptor_table(cl_id, kind, root_param_index, gpu_handle);
    }
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn on_cl_set_root_va(
    cl_id: usize,
    kind: RootBindKind,
    root_param_index: u32,
    resource_ptr: usize,
    byte_offset: u64,
    range_bytes: u64,
) {
    on_cl_set_root_va_with_cpu(
        cl_id, kind, root_param_index, resource_ptr, byte_offset, range_bytes, 0,
    );
}

#[cfg(windows)]
pub(crate) fn on_cl_set_root_va_with_cpu(
    cl_id: usize,
    kind: RootBindKind,
    root_param_index: u32,
    resource_ptr: usize,
    byte_offset: u64,
    range_bytes: u64,
    cpu_data_ptr: usize,
) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_set_root_va_with_cpu(
            cl_id,
            kind,
            root_param_index,
            resource_ptr,
            byte_offset,
            range_bytes,
            cpu_data_ptr,
        );
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_set_vertex_buffer(
    cl_id: usize,
    slot: u32,
    resource_ptr: usize,
    byte_offset: u64,
    size_bytes: u64,
    stride_bytes: u32,
) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_set_vertex_buffer(
            cl_id,
            slot,
            resource_ptr,
            byte_offset,
            size_bytes,
            stride_bytes,
        );
    }
}

#[cfg(windows)]
pub(crate) fn on_cl_set_index_buffer(cl_id: usize, binding: Option<BoundIndexBuffer>) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_set_index_buffer(cl_id, binding);
    }
}

#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn on_cl_bind_resource_ptr(cl_id: usize, resource_ptr: usize) {
    if !is_active() {
        return;
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(c) = g.as_mut() {
        c.on_cl_bind_resource_ptr(cl_id, resource_ptr);
    }
}

#[cfg(windows)]
pub(crate) fn take_pending_native_readbacks() -> Vec<PendingNativeReadback> {
    if !is_active() {
        return Vec::new();
    }
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    match g.as_mut() {
        Some(c) => c.take_pending_native_readbacks(),
        None => Vec::new(),
    }
}

/// Returns `true` ONLY when a verified `PixelExactCutover` pass executed on Vulkan and replaced
/// the native D3D12 draw/dispatch (`false` = fail closed -> execute native D3D12 untouched).
#[cfg(windows)]
pub(crate) fn on_cl_draw_or_dispatch(cl_id: usize, op: DrawOpKind, args: [u32; 4]) -> bool {
    if !is_active() {
        return false;
    }
    let Some(_guard) = CutoverReentrancyGuard::try_enter() else {
        return false;
    };
    let mut g = lock_recover(&GLOBAL_COORDINATOR);
    g.as_mut()
        .is_some_and(|c| c.on_cl_draw_or_dispatch(cl_id, op, args).replaced_native)
}

// =============================================================================
// 9. Offline Unit Tests (ABI Parity, Default-Off, Fail-Closed, Full Cutover Lifecycle)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ark_swapchain_interop::{dxgi_format, live_win32_handle_count};
    use std::mem::offset_of;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    static HANDLE_TEST_LOCK: Mutex<()> = Mutex::new(());
    const TEST_LUID: AdapterLuid = AdapterLuid::from_parts(0x0001_C9FD, 0);
    const OTHER_LUID: AdapterLuid = AdapterLuid::from_parts(0x0000_BAD1, 1);

    fn write_c_fixed<const N: usize>(dst: &mut [u8; N], s: &str) {
        dst.fill(0);
        let n = s.len().min(N - 1);
        dst[..n].copy_from_slice(&s.as_bytes()[..n]);
    }

    fn read_c_slice(ptr: *const u8, len: u64) -> String {
        if ptr.is_null() || len == 0 {
            return String::new();
        }
        let slice = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
        String::from_utf8_lossy(slice).into_owned()
    }

    struct MockPolicy {
        eligibility: PassEligibilityC,
        e010_hash: String,
    }

    struct MockPipelineBackend {
        abi: u32,
        psos: HashMap<String, (u32, String)>,
        policies: HashMap<(String, String), MockPolicy>,
        imported: HashMap<u64, (u64, u32)>,
        import_calls: Arc<AtomicUsize>,
        evict_calls: Arc<AtomicUsize>,
        last_bound_resources: Arc<Mutex<Vec<ArkVkBoundResourceC>>>,
        force_shadow_promote_error: HashMap<String, i32>,
        force_submit_error: Option<i32>,
        force_bad_receipt_magic: bool,
        require_real_resources: bool,
        gpu_ms_per_pass: f64,
        last_receipt: Option<ArkVkPassReceiptC>,
        shutdown_called: Arc<AtomicBool>,
        submit_calls: Arc<AtomicUsize>,
    }

    impl MockPipelineBackend {
        fn new() -> (Self, Arc<AtomicBool>, Arc<AtomicUsize>) {
            let shutdown = Arc::new(AtomicBool::new(false));
            let submits = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    abi: PIPELINE_ABI_VERSION,
                    psos: HashMap::new(),
                    policies: HashMap::new(),
                    imported: HashMap::new(),
                    import_calls: Arc::new(AtomicUsize::new(0)),
                    evict_calls: Arc::new(AtomicUsize::new(0)),
                    last_bound_resources: Arc::new(Mutex::new(Vec::new())),
                    force_shadow_promote_error: HashMap::new(),
                    force_submit_error: None,
                    force_bad_receipt_magic: false,
                    require_real_resources: false,
                    gpu_ms_per_pass: 0.42,
                    last_receipt: None,
                    shutdown_called: Arc::clone(&shutdown),
                    submit_calls: Arc::clone(&submits),
                },
                shutdown,
                submits,
            )
        }
    }

    impl VkPipelineBackend for MockPipelineBackend {
        fn abi_version(&self) -> u32 {
            self.abi
        }

        fn import_resource(&mut self, desc: &ArkVkResourceImportC) -> i32 {
            if desc.magic != PIPELINE_ABI_MAGIC || desc.abi_version != PIPELINE_ABI_VERSION {
                return ARK_VK_ERR_ABI_MISMATCH;
            }
            if desc.resource_id == 0 {
                return ARK_VK_ERR_INVALID_ARG;
            }
            self.import_calls.fetch_add(1, Ordering::AcqRel);
            self.imported.insert(desc.resource_id, (desc.generation, desc.import_kind));
            ARK_VK_OK
        }

        fn evict_resource(&mut self, resource_id: u64) -> i32 {
            if resource_id == 0 {
                return ARK_VK_ERR_INVALID_ARG;
            }
            self.evict_calls.fetch_add(1, Ordering::AcqRel);
            self.imported.remove(&resource_id);
            ARK_VK_OK
        }

        fn register_pso(&mut self, desc: &ArkVkPsoRegistrationC) -> i32 {
            if desc.magic != PIPELINE_ABI_MAGIC || desc.abi_version != PIPELINE_ABI_VERSION {
                return ARK_VK_ERR_ABI_MISMATCH;
            }
            if desc.pso_kind == ARK_VK_PSO_KIND_MESH {
                return ARK_VK_ERR_PSO_MAP;
            }
            let pso_hash = read_c_slice(desc.pso_hash_utf8, desc.pso_hash_len);
            if pso_hash.is_empty() || desc.vs_or_cs_dxil.is_null() || desc.vs_or_cs_dxil_len == 0 {
                return ARK_VK_ERR_INVALID_ARG;
            }
            if desc.desired_eligibility == PassEligibilityC::ShadowVerify as u32 {
                if let Some(&err_rc) = self.force_shadow_promote_error.get(&pso_hash) {
                    return err_rc;
                }
            }
            let spv_hash = format!("{:0<64}", format!("spv_{pso_hash}"));
            self.psos.insert(pso_hash.clone(), (desc.pso_kind, spv_hash));
            let pass_sig = read_c_slice(desc.pass_signature_utf8, desc.pass_signature_len);
            if !pass_sig.is_empty() {
                let elig = PassEligibilityC::from_u32(desc.desired_eligibility)
                    .unwrap_or(PassEligibilityC::NativeOnly);
                let e010_hash =
                    read_c_slice(desc.e010_receipt_hash_utf8, desc.e010_receipt_hash_len);
                let final_elig = if elig == PassEligibilityC::PixelExactCutover
                    && (desc.e010_pixel_exact == 0 || e010_hash.is_empty())
                {
                    PassEligibilityC::NativeOnly
                } else {
                    elig
                };
                self.policies.insert(
                    (pass_sig, pso_hash),
                    MockPolicy {
                        eligibility: final_elig,
                        e010_hash,
                    },
                );
            }
            ARK_VK_OK
        }

        fn submit_pass(
            &mut self,
            submit: &ArkVkPassSubmitC,
            out_receipt: &mut ArkVkPassReceiptC,
        ) -> i32 {
            self.submit_calls.fetch_add(1, Ordering::AcqRel);
            if submit.magic != PIPELINE_ABI_MAGIC || submit.abi_version != PIPELINE_ABI_VERSION {
                return ARK_VK_ERR_ABI_MISMATCH;
            }
            if let Some(err) = self.force_submit_error {
                return err;
            }
            let bound_slice = if !submit.bound_resources.is_null() && submit.bound_resource_count > 0 {
                unsafe {
                    core::slice::from_raw_parts(
                        submit.bound_resources,
                        submit.bound_resource_count as usize,
                    )
                }
            } else {
                &[]
            };
            *self.last_bound_resources.lock().unwrap() = bound_slice.to_vec();
            let pass_name = read_c_slice(submit.pass_name_utf8, submit.pass_name_len);
            let pass_sig = read_c_slice(submit.pass_signature_utf8, submit.pass_signature_len);
            let pso_hash = read_c_slice(submit.pso_hash_utf8, submit.pso_hash_len);

            let mut rec = ArkVkPassReceiptC {
                magic: if self.force_bad_receipt_magic {
                    0xBAD0_BEEF
                } else {
                    PIPELINE_ABI_MAGIC
                },
                abi_version: PIPELINE_ABI_VERSION,
                frame_index: submit.frame_index,
                ..Default::default()
            };
            write_c_fixed(&mut rec.pass_name, &pass_name);
            write_c_fixed(&mut rec.pso_hash, &pso_hash);

            let Some((_, spv_hash)) = self.psos.get(&pso_hash) else {
                rec.decision = PassEligibilityC::NativeOnly as u32;
                rec.fallback_reason = NativeFallbackReasonC::UnknownPso as u32;
                *out_receipt = rec;
                self.last_receipt = Some(rec);
                return ARK_VK_OK;
            };
            write_c_fixed(&mut rec.spirv_hash, spv_hash);

            match self.policies.get(&(pass_sig, pso_hash)) {
                Some(pol) if pol.eligibility == PassEligibilityC::ShadowVerify => {
                    if self.require_real_resources && submit.bound_resource_count == 0 {
                        rec.decision = PassEligibilityC::NativeOnly as u32;
                        rec.fallback_reason = NativeFallbackReasonC::UnboundRealResource as u32;
                        *out_receipt = rec;
                        self.last_receipt = Some(rec);
                        return ARK_VK_ERR_UNBOUND_RESOURCE;
                    }
                    rec.decision = PassEligibilityC::ShadowVerify as u32;
                    rec.fallback_reason = NativeFallbackReasonC::None as u32;
                    rec.executed_on_vulkan = 1;
                    rec.replaced_native = 0;
                    rec.vulkan_gpu_ms = self.gpu_ms_per_pass;
                    rec.timeline_fence_value = submit.signal_timeline_value.max(1);
                }
                Some(pol) if pol.eligibility == PassEligibilityC::PixelExactCutover => {
                    if self.require_real_resources && submit.bound_resource_count == 0 {
                        rec.decision = PassEligibilityC::NativeOnly as u32;
                        rec.fallback_reason = NativeFallbackReasonC::UnboundRealResource as u32;
                        *out_receipt = rec;
                        self.last_receipt = Some(rec);
                        return ARK_VK_ERR_UNBOUND_RESOURCE;
                    }
                    rec.decision = PassEligibilityC::PixelExactCutover as u32;
                    rec.fallback_reason = NativeFallbackReasonC::None as u32;
                    rec.executed_on_vulkan = 1;
                    rec.replaced_native = 1;
                    rec.vulkan_gpu_ms = self.gpu_ms_per_pass;
                    rec.timeline_fence_value = submit.signal_timeline_value.max(1);
                    write_c_fixed(&mut rec.e010_receipt_hash, &pol.e010_hash);
                }
                _ => {
                    rec.decision = PassEligibilityC::NativeOnly as u32;
                    rec.fallback_reason = NativeFallbackReasonC::MissingE010Receipt as u32;
                }
            }
            *out_receipt = rec;
            self.last_receipt = Some(rec);
            ARK_VK_OK
        }

        fn last_receipt(&self, out_receipt: &mut ArkVkPassReceiptC) -> i32 {
            match self.last_receipt {
                Some(r) => {
                    *out_receipt = r;
                    ARK_VK_OK
                }
                None => ARK_VK_ERR_NO_RECEIPT,
            }
        }

        fn last_receipt_json(&self) -> Result<String, i32> {
            self.last_receipt
                .map(|r| format!(r#"{{"frame_index":{},"decision":{}}}"#, r.frame_index, r.decision))
                .ok_or(ARK_VK_ERR_NO_RECEIPT)
        }

        fn shutdown(&mut self) {
            self.shutdown_called.store(true, Ordering::Release);
        }
    }

    struct MockResourceExporter {
        luid: AdapterLuid,
        return_luid: AdapterLuid,
        next_handle: isize,
        export_calls: Arc<AtomicUsize>,
        fail_export: bool,
        unshared_ptrs: HashSet<usize>,
    }

    impl MockResourceExporter {
        fn new(luid: AdapterLuid) -> (Self, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    luid,
                    return_luid: luid,
                    next_handle: 0x4000,
                    export_calls: Arc::clone(&calls),
                    fail_export: false,
                    unshared_ptrs: HashSet::new(),
                },
                calls,
            )
        }
    }

    impl ResourceHandleExporter for MockResourceExporter {
        fn adapter_luid(&self) -> AdapterLuid {
            self.luid
        }

        fn export_resource(
            &mut self,
            resource_ptr: usize,
            known_kind: Option<ImportedResourceKind>,
        ) -> Result<(AdapterLuid, ImportedResourceKind, OwnedWin32Handle), ResourceExportError> {
            self.export_calls.fetch_add(1, Ordering::AcqRel);
            if self.unshared_ptrs.contains(&resource_ptr) {
                return Err(ResourceExportError::UnsharedResource(format!(
                    "simulated unshared D3D12 resource {resource_ptr:#x}"
                )));
            }
            if self.fail_export {
                return Err(ResourceExportError::Fatal(
                    "simulated CreateSharedHandle failure".into(),
                ));
            }
            let kind = known_kind.unwrap_or_else(|| {
                ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(
                    1280,
                    720,
                    1,
                    D3d12ResourceFormat::R8G8B8A8Unorm,
                ))
            });
            let raw = self.next_handle;
            self.next_handle += 4;
            let handle = OwnedWin32Handle::new_mock(raw, SharedHandleKind::D3d12Resource)
                .map_err(|e| ResourceExportError::Fatal(e.to_string()))?;
            Ok((self.return_luid, kind, handle))
        }
    }

    fn enabled_cfg(receipts_out: Option<PathBuf>) -> RealShaderCutoverConfig {
        RealShaderCutoverConfig {
            enabled: true,
            receipts_out,
            ..Default::default()
        }
    }

    fn sample_gfx_pso(ptr: usize, hash: &str) -> PsoRegistrationInput {
        PsoRegistrationInput {
            pso_ptr: ptr,
            pso_hash: hash.to_owned(),
            kind: PsoKind::Graphics,
            rt_formats: vec![dxgi_format::R8G8B8A8_UNORM],
            dsv_format: Some(dxgi_format::D32_FLOAT),
            sample_count: 1,
            shader_sha256: format!("sha_{hash}"),
            vs_or_cs_dxil: vec![0x44, 0x58, 0x42, 0x43, 1, 2, 3, 4],
            ps_dxil: vec![0x44, 0x58, 0x42, 0x43, 5, 6, 7, 8],
            root_sig_rts0: vec![0x52, 0x54, 0x53, 0x30],
        }
    }

    #[test]
    fn arkv_cabi_struct_sizes_and_field_offsets_match_live_bridge_exactly() {
        assert_eq!(PIPELINE_ABI_MAGIC, 0x564B_5241);
        assert_eq!(PIPELINE_ABI_VERSION, 2);
        assert_eq!(ARK_VK_ERR_UNBOUND_RESOURCE, -11);
        assert_eq!(NativeFallbackReasonC::UnboundRealResource as u32, 12);
        assert_eq!(NativeFallbackReasonC::UnboundRealResource.as_str(), "unbound_real_resource");

        assert_eq!(size_of::<ArkVkPipelineConfigC>(), 56);
        assert_eq!(offset_of!(ArkVkPipelineConfigC, cache_dir_utf8), 16);
        assert_eq!(offset_of!(ArkVkPipelineConfigC, icd_path_utf8), 32);
        assert_eq!(offset_of!(ArkVkPipelineConfigC, allow_cpu_scratch), 48);

        assert_eq!(size_of::<ArkVkResourceImportC>(), 96);
        assert_eq!(offset_of!(ArkVkResourceImportC, resource_id), 8);
        assert_eq!(offset_of!(ArkVkResourceImportC, win32_handle), 24);
        assert_eq!(offset_of!(ArkVkResourceImportC, adapter_luid), 32);
        assert_eq!(offset_of!(ArkVkResourceImportC, import_kind), 40);
        assert_eq!(offset_of!(ArkVkResourceImportC, size_bytes), 72);
        assert_eq!(offset_of!(ArkVkResourceImportC, initial_data), 80);

        assert_eq!(size_of::<ArkVkBoundResourceC>(), 40);
        assert_eq!(offset_of!(ArkVkBoundResourceC, vk_handle), 16);
        assert_eq!(offset_of!(ArkVkBoundResourceC, offset_or_layout), 24);
        assert_eq!(offset_of!(ArkVkBoundResourceC, range_bytes), 32);

        assert_eq!(size_of::<ArkVkPsoRegistrationC>(), 192);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, rt_dxgi_formats), 16);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, desired_eligibility), 56);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, e010_delta_e_mean), 64);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, pso_hash_utf8), 96);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, vs_or_cs_dxil), 144);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, root_sig_rts0), 176);

        assert_eq!(size_of::<ArkVkPassSubmitC>(), 160);
        assert_eq!(offset_of!(ArkVkPassSubmitC, frame_index), 8);
        assert_eq!(offset_of!(ArkVkPassSubmitC, wait_timeline_value), 48);
        assert_eq!(offset_of!(ArkVkPassSubmitC, pass_name_utf8), 64);
        assert_eq!(offset_of!(ArkVkPassSubmitC, pso_hash_utf8), 96);
        assert_eq!(offset_of!(ArkVkPassSubmitC, push_constants), 128);
        assert_eq!(offset_of!(ArkVkPassSubmitC, bound_resources), 144);
        assert_eq!(offset_of!(ArkVkPassSubmitC, bound_resource_count), 152);

        assert_eq!(size_of::<ArkVkPassReceiptC>(), 312);
        assert_eq!(offset_of!(ArkVkPassReceiptC, decision), 16);
        assert_eq!(offset_of!(ArkVkPassReceiptC, vulkan_gpu_ms), 32);
        assert_eq!(offset_of!(ArkVkPassReceiptC, timeline_fence_value), 40);
        assert_eq!(offset_of!(ArkVkPassReceiptC, pass_name), 48);
        assert_eq!(offset_of!(ArkVkPassReceiptC, pso_hash), 112);
        assert_eq!(offset_of!(ArkVkPassReceiptC, spirv_hash), 177);
        assert_eq!(offset_of!(ArkVkPassReceiptC, e010_receipt_hash), 242);
    }

    #[test]
    fn default_off_config_has_zero_overhead_and_resolves_dll_paths_cleanly() {
        let off = RealShaderCutoverConfig::from_env_fn(|_| None);
        assert!(!off.enabled);
        assert!(!off.promote_shared_heaps);
        assert_eq!(off.shadow_out, None);
        assert!(off.enable_gpu);
        assert!(off.validate_spirv);
        assert_eq!(off.dll_path, None);
        assert_eq!(off.receipts_out, None);

        let off_zero = RealShaderCutoverConfig::from_env_fn(|k| {
            (k == ENV_REAL_SHADER_CUTOVER).then(|| "0".into())
        });
        assert!(!off_zero.enabled);

        let coord = RealShaderPassCoordinator::new(off, None, None);
        assert!(!coord.is_active());
        assert_eq!(coord.telemetry(), RealShaderCutoverTelemetry::default());
        assert_eq!(
            coord.telemetry().to_json(),
            r#"{"active":false,"registered_psos":0,"skipped_mesh_psos":0,"unshared_resource_skips":0,"promoted_shared_heaps":0,"shared_heap_fallbacks":0,"cutover_passes":0,"shadow_passes":0,"native_fallback_passes":0,"vis_culled_draws":0,"vis_culled_passes":0,"vram_guard_skips":0,"pass_allowlist_filtered":0,"total_vulkan_gpu_ms":0.000,"last_error":null}"#
        );

        let on = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_VK_PIPELINE_DLL => Some("custom_vk.dll".into()),
            ENV_REAL_SHADER_RECEIPTS_OUT => Some("/tmp/receipts.json".into()),
            ENV_REAL_SHADER_ENABLE_GPU => Some("0".into()),
            ENV_REAL_SHADER_PROMOTE_SHARED_HEAPS => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_OUT => Some("/tmp/shadow-passes".into()),
            _ => None,
        });
        assert!(on.enabled);
        assert!(on.promote_shared_heaps);
        assert_eq!(on.shadow_out, Some(PathBuf::from("/tmp/shadow-passes")));
        assert!(!on.enable_gpu);
        let resolved = resolve_pipeline_dll_path(&on, Some(Path::new("/bin/dlls")), None).unwrap();
        assert_eq!(resolved, PathBuf::from("/bin/dlls/custom_vk.dll"));

        let default_sibling = resolve_pipeline_dll_path(
            &enabled_cfg(None),
            Some(Path::new("/game/Win64")),
            Some(Path::new("/fallback")),
        )
        .unwrap();
        assert_eq!(
            default_sibling,
            PathBuf::from("/game/Win64/ark_vk_pipeline.dll")
        );
    }

    #[test]
    fn shadow_compile_budget_scales_with_frame_cap_but_stays_bounded() {
        // Floor preserved for small rungs; a `seq=0..60` rung (61 passes) must
        // be able to compile its first-encounter PSOs within the opening
        // frame instead of being throttled to 8 compiles/frame (3e).
        assert_eq!(shadow_compile_budget(0), MAX_SHADOW_COMPILE_ATTEMPTS_PER_FRAME);
        assert_eq!(shadow_compile_budget(4), MAX_SHADOW_COMPILE_ATTEMPTS_PER_FRAME);
        assert_eq!(shadow_compile_budget(61), 61);
        assert_eq!(shadow_compile_budget(u32::MAX), MAX_SHADOW_PASSES_HARD_CAP);
    }

    #[test]
    fn fail_closed_on_missing_dll_abi_mismatch_unknown_pso_unverified_pass_slate_and_runtime_error() {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        // 1. Missing DLL / backend -> inactive, last_error populated, passes stay native.
        let mut missing = RealShaderPassCoordinator::new(enabled_cfg(None), None, None);
        assert!(!missing.is_active());
        assert!(missing.telemetry().last_error.is_some());
        let out_missing = missing.on_cl_draw_or_dispatch(0x1, DrawOpKind::DrawInstanced, [6, 1, 0, 0]);
        assert_eq!(out_missing.decision, PassEligibilityC::NativeOnly);
        assert!(!out_missing.replaced_native);

        // 2. ABI mismatch -> immediately rejected, backend shut down cleanly.
        let (mut bad_abi_backend, bad_shutdown, bad_submits) = MockPipelineBackend::new();
        bad_abi_backend.abi = PIPELINE_ABI_VERSION + 99;
        let mut bad_abi = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(bad_abi_backend)),
            None,
        );
        assert!(!bad_abi.is_active());
        assert!(bad_shutdown.load(Ordering::Acquire));
        assert!(
            bad_abi
                .telemetry()
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("ABI mismatch")
        );
        let out_abi = bad_abi.on_cl_draw_or_dispatch(0x1, DrawOpKind::Dispatch, [1, 1, 1, 0]);
        assert!(!out_abi.replaced_native);
        assert_eq!(bad_submits.load(Ordering::Acquire), 0);

        // 3. Valid backend + exporter: verify unknown PSO, mesh PSO, missing/imperfect E010, Slate, and LUID/runtime errors.
        let (backend, _sh, submits) = MockPipelineBackend::new();
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        assert!(coord.is_active());

        // Unknown PSO -> NativeOnly(UnknownPso), ZERO lazy handle exports.
        coord.on_cl_begin_event(0x10, "UnknownPass");
        coord.on_cl_set_pipeline_state(0x10, 0xDEAD);
        coord.on_cl_bind_resource_ptr(0x10, 0xA000);
        let out_unk = coord.on_cl_draw_or_dispatch(0x10, DrawOpKind::DrawInstanced, [6, 1, 0, 0]);
        assert_eq!(out_unk.fallback_reason, NativeFallbackReasonC::UnknownPso);
        assert!(!out_unk.replaced_native);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);

        // Mesh PSO -> rejected & UnsupportedShaderFeature, ZERO handle exports.
        let mut mesh_pso = sample_gfx_pso(0x2000, "pso_mesh");
        mesh_pso.kind = PsoKind::Mesh;
        assert!(coord.register_pso(mesh_pso).is_err());
        coord.on_cl_set_pipeline_state(0x10, 0x2000);
        let out_mesh = coord.on_cl_draw_or_dispatch(0x10, DrawOpKind::DispatchMesh, [8, 1, 1, 0]);
        assert_eq!(
            out_mesh.fallback_reason,
            NativeFallbackReasonC::UnsupportedShaderFeature
        );
        assert_eq!(export_calls.load(Ordering::Acquire), 0);

        // Registered graphics PSO with NO policy -> MissingE010Receipt, ZERO handle exports.
        coord.register_pso(sample_gfx_pso(0x3000, "pso_gfx")).unwrap();
        coord.on_cl_set_pipeline_state(0x10, 0x3000);
        let out_unver = coord.on_cl_draw_or_dispatch(0x10, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        assert_eq!(out_unver.fallback_reason, NativeFallbackReasonC::MissingE010Receipt);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);

        // Imperfect E010 (delta_e_mean > 0) -> E010NotPixelExact, ZERO handle exports.
        let sig_gfx = canonical_pass_signature(
            "UnknownPass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: sig_gfx.clone(),
                pso_hash: "pso_gfx".into(),
                desired_eligibility: PassEligibilityC::PixelExactCutover,
                e010_receipt: Some(E010ReceiptSpec {
                    receipt_hash: "abc123".into(),
                    pixel_exact: false,
                    delta_e_mean: 0.25,
                    delta_e_max: 0.5,
                    ssim: 0.99,
                    failing_tiles: 2,
                }),
            })
            .unwrap();
        let out_imperfect =
            coord.on_cl_draw_or_dispatch(0x10, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        assert_eq!(out_imperfect.fallback_reason, NativeFallbackReasonC::E010NotPixelExact);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);

        // Unmodified native UE5 Slate pass is ALWAYS NativeOnly even with a registered PSO.
        coord.on_cl_end_event(0x10);
        coord.on_cl_begin_event(0x10, "Slate::DrawWindows");
        coord.on_cl_set_pipeline_state(0x10, 0x3000);
        let out_slate = coord.on_cl_draw_or_dispatch(0x10, DrawOpKind::DrawIndexedInstanced, [6, 1, 0, 0]);
        assert_eq!(out_slate.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_slate.fallback_reason, NativeFallbackReasonC::PassPolicyNativeOnly);
        assert!(!out_slate.replaced_native);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);

        // Runtime backend execution error -> fail closed + demote to NativeOnly.
        let (mut err_backend, _, _) = MockPipelineBackend::new();
        err_backend.force_submit_error = Some(ARK_VK_ERR_EXECUTION);
        let (err_exp, _) = MockResourceExporter::new(TEST_LUID);
        let mut err_coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(err_backend)),
            Some(Box::new(err_exp)),
        );
        err_coord.register_pso(sample_gfx_pso(0x4000, "pso_err")).unwrap();
        let sig_err = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        err_coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: sig_err,
                pso_hash: "pso_err".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();
        err_coord.on_cl_begin_event(0x20, "Scene");
        err_coord.on_cl_begin_event(0x20, "BasePass");
        err_coord.on_cl_set_pipeline_state(0x20, 0x4000);
        let out_err = err_coord.on_cl_draw_or_dispatch(0x20, DrawOpKind::DrawIndexedInstanced, [12, 1, 0, 0]);
        assert_eq!(out_err.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_err.fallback_reason, NativeFallbackReasonC::ExecutionFailed);
        assert!(!out_err.replaced_native);
        // Subsequent call stays demoted to NativeOnly(PassPolicyNativeOnly).
        let out_demoted =
            err_coord.on_cl_draw_or_dispatch(0x20, DrawOpKind::DrawIndexedInstanced, [12, 1, 0, 0]);
        assert_eq!(out_demoted.fallback_reason, NativeFallbackReasonC::PassPolicyNativeOnly);

        // LUID mismatch on lazy resource export -> fail closed with 0 leaked handles.
        let (luid_backend, _, _) = MockPipelineBackend::new();
        let (mut luid_exp, _) = MockResourceExporter::new(TEST_LUID);
        luid_exp.return_luid = OTHER_LUID;
        let mut luid_coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(luid_backend)),
            Some(Box::new(luid_exp)),
        );
        luid_coord.register_pso(sample_gfx_pso(0x5000, "pso_luid")).unwrap();
        let sig_luid = canonical_pass_signature(
            "Tonemap",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        luid_coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: sig_luid,
                pso_hash: "pso_luid".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();
        luid_coord.on_cl_begin_event(0x30, "Tonemap");
        luid_coord.on_cl_set_pipeline_state(0x30, 0x5000);
        luid_coord.on_cl_bind_resource_ptr(0x30, 0xB000);
        let out_luid = luid_coord.on_cl_draw_or_dispatch(0x30, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out_luid.fallback_reason, NativeFallbackReasonC::ExecutionFailed);
        assert_eq!(luid_coord.resource_table_stats().unwrap().luid_rejections, 1);

        coord.detach();
        err_coord.detach();
        luid_coord.detach();
        assert_eq!(live_win32_handle_count(), handles_before);
    }

    #[test]
    fn end_to_end_mock_cutover_lifecycle_shadow_to_pixel_exact_fences_receipts_and_zero_leaks() {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        let receipts_path = std::env::temp_dir().join(format!(
            "asa-real-shader-cutover-lifecycle-{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&receipts_path);

        let (backend, shutdown_flag, submit_calls) = MockPipelineBackend::new();
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(Some(receipts_path.clone())),
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        assert!(coord.is_active());

        // Track two D3D12 resources lazily (0 NT handles exported at creation time!).
        let tex_rt_ptr = 0x1000_1000usize;
        let buf_cb_ptr = 0x1000_2000usize;
        coord.track_resource(
            tex_rt_ptr,
            ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(
                1920,
                1080,
                1,
                D3d12ResourceFormat::R8G8B8A8Unorm,
            )),
            Some("SceneColor".into()),
        );
        coord.track_resource(
            buf_cb_ptr,
            ImportedResourceKind::Buffer(SharedD3d12BufferDesc::uniform(4096)),
            Some("ViewUniforms".into()),
        );
        coord.track_view_handle(0xF100, tex_rt_ptr, false);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);
        assert_eq!(live_win32_handle_count(), handles_before);

        // Register real Graphics PSO.
        coord.register_pso(sample_gfx_pso(0x7000, "pso_basepass")).unwrap();
        assert_eq!(coord.telemetry().registered_psos, 1);

        let pass_sig = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );

        // Frame 1: ShadowVerify -> executes on Vulkan, lazily exports 2 resources, native D3D12 kept.
        coord.on_present_frame(1);
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: pass_sig.clone(),
                pso_hash: "pso_basepass".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();

        coord.on_cl_begin_event(0x99, "Scene");
        coord.on_cl_begin_event(0x99, "BasePass");
        coord.on_cl_set_pipeline_state(0x99, 0x7000);
        coord.on_cl_om_set_render_targets(0x99, &[0xF100], None);
        coord.on_cl_bind_resource_ptr(0x99, buf_cb_ptr);
        coord.on_cl_set_root_32bit_constants(0x99, false, 0, 0, &[0x3F80_0000, 0x4000_0000]);

        let out_shadow =
            coord.on_cl_draw_or_dispatch(0x99, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        assert_eq!(out_shadow.decision, PassEligibilityC::ShadowVerify);
        assert!(out_shadow.executed_on_vulkan);
        assert!(!out_shadow.replaced_native);
        let tok1 = out_shadow.sync_token.expect("ShadowVerify issues PassSyncToken");
        assert_eq!((tok1.acquire_value, tok1.signal_value), (1, 2));
        assert_eq!(export_calls.load(Ordering::Acquire), 2);
        assert_eq!(live_win32_handle_count(), handles_before + 2);
        coord.on_cl_end_event(0x99);
        coord.on_cl_end_event(0x99);

        // Frame 2: Promote with verified E010 pixel-exact receipt -> PixelExactCutover!
        coord.on_present_frame(2);
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: pass_sig.clone(),
                pso_hash: "pso_basepass".into(),
                desired_eligibility: PassEligibilityC::PixelExactCutover,
                e010_receipt: Some(E010ReceiptSpec {
                    receipt_hash: "e010_verified_sha256_deadbeef".into(),
                    pixel_exact: true,
                    delta_e_mean: 0.0,
                    delta_e_max: 0.0,
                    ssim: 1.0,
                    failing_tiles: 0,
                }),
            })
            .unwrap();

        coord.on_cl_begin_event(0x99, "Scene");
        coord.on_cl_begin_event(0x99, "BasePass");
        coord.on_cl_set_pipeline_state(0x99, 0x7000);
        coord.on_cl_om_set_render_targets(0x99, &[0xF100], None);
        coord.on_cl_bind_resource_ptr(0x99, buf_cb_ptr);

        let out_cutover =
            coord.on_cl_draw_or_dispatch(0x99, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        assert_eq!(out_cutover.decision, PassEligibilityC::PixelExactCutover);
        assert!(out_cutover.executed_on_vulkan);
        assert!(out_cutover.replaced_native);
        let tok2 = out_cutover.sync_token.expect("PixelExactCutover issues PassSyncToken");
        assert!(tok2.follows(&tok1).is_ok());
        assert_eq!((tok2.acquire_value, tok2.signal_value), (3, 4));
        // Cached shared handles reused -> still only 2 total exports!
        assert_eq!(export_calls.load(Ordering::Acquire), 2);
        assert_eq!(submit_calls.load(Ordering::Acquire), 2);

        let tel = coord.telemetry();
        assert!(tel.active);
        assert_eq!(tel.registered_psos, 1);
        assert_eq!(tel.shadow_passes, 1);
        assert_eq!(tel.cutover_passes, 1);
        assert_eq!(tel.native_fallback_passes, 0);
        assert!((tel.total_vulkan_gpu_ms - 0.84).abs() < 1e-6);
        assert_eq!(tel.last_error, None);

        // Detach flushes JSON receipts atomically, destroys backend, and frees every NT handle (0 leaks).
        coord.detach();
        assert!(!coord.is_active());
        assert!(shutdown_flag.load(Ordering::Acquire));
        assert_eq!(
            live_win32_handle_count(),
            handles_before,
            "detach must leak 0 Win32 NT handles"
        );

        let json_text = fs::read_to_string(&receipts_path).expect("receipts JSON flushed on detach");
        assert!(json_text.contains("\"schema_version\": 1"));
        assert!(json_text.contains("\"cutover_passes\":1"));
        assert!(json_text.contains("\"shadow_passes\":1"));
        assert!(json_text.contains("\"decision\":\"ShadowVerify\""));
        assert!(json_text.contains("\"decision\":\"PixelExactCutover\""));
        assert!(json_text.contains("\"e010_receipt_hash\":\"e010_verified_sha256_deadbeef\""));
        assert!(json_text.contains("\"signal_fence_value\":4"));
        let _ = fs::remove_file(&receipts_path);
    }

    #[test]
    fn e010_receipt_accepts_strict_live_metrics_and_rejects_violations() {
        // Phase 2 Track 3f: real RTX 3070 E010 (ΔE 0.0014 / SSIM 0.9999 / 0 tiles) passes.
        let live = E010ReceiptSpec {
            receipt_hash: "live".into(),
            pixel_exact: true,
            delta_e_mean: 0.0014,
            delta_e_max: 0.02,
            ssim: 0.9999,
            failing_tiles: 0,
        };
        assert_eq!(live.is_pixel_exact_valid(), Ok(()));
        for bad in [
            E010ReceiptSpec { failing_tiles: 1, ..live.clone() },
            E010ReceiptSpec { delta_e_mean: 0.06, ..live.clone() },
            E010ReceiptSpec { ssim: 0.998, ..live.clone() },
            E010ReceiptSpec { pixel_exact: false, ..live.clone() },
            E010ReceiptSpec { delta_e_mean: f64::NAN, ..live.clone() },
            E010ReceiptSpec { receipt_hash: String::new(), ..live.clone() },
        ] {
            assert!(bad.is_pixel_exact_valid().is_err(), "must fail closed: {bad:?}");
        }
    }

    #[test]
    fn resource_desc_conversion_maps_buffers_hdr_depth_and_bc_textures() {
        let rt_desc = ResourceDescRecord {
            resource_id: 1,
            ptr: 0x1000,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Texture2D,
            width: 1920,
            height: 1080,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: dxgi_format::R16G16B16A16_FLOAT,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x1 | 0x4,
            heap_type: Some(1),
            heap_flags: 0,
            gpu_va_start: None,
            gpu_va_size: None,
        };
        let kind = resource_desc_to_imported_kind(&rt_desc).expect("HDR RT texture maps");
        assert!(kind.is_texture());

        let buf_desc = ResourceDescRecord {
            resource_id: 2,
            ptr: 0x2000,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Buffer,
            width: 65536,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: 0,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x4,
            heap_type: Some(1),
            heap_flags: 0,
            gpu_va_start: Some(0x1000_0000),
            gpu_va_size: Some(65536),
        };
        let bkind = resource_desc_to_imported_kind(&buf_desc).expect("UAV buffer maps");
        assert!(bkind.is_buffer());
    }

    fn tex_rec(
        dimension: ResourceDimension,
        width: u64,
        height: u32,
        depth_or_array_size: u16,
        mip_levels: u16,
        dxgi_format: u32,
        sample_count: u32,
        flags: u32,
    ) -> ResourceDescRecord {
        ResourceDescRecord {
            resource_id: 900,
            ptr: 0x9000,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension,
            width,
            height,
            depth_or_array_size,
            mip_levels,
            dxgi_format,
            sample_count,
            sample_quality: 0,
            flags,
            heap_type: Some(1),
            heap_flags: 0,
            gpu_va_start: None,
            gpu_va_size: None,
        }
    }

    fn import_c_for(rec: &ResourceDescRecord) -> ArkVkResourceImportC {
        let kind = resource_desc_to_imported_kind(rec).expect("record maps to an imported kind");
        build_resource_import_c(900, 1, 0xABCD, TEST_LUID, kind)
    }

    #[test]
    fn resource_dims_single_2d_preserves_layers_mips_and_samples() {
        let rec = tex_rec(
            ResourceDimension::Texture2D,
            1920,
            1080,
            1,
            4,
            dxgi_format::R16G16B16A16_FLOAT,
            1,
            0x1 | 0x4,
        );
        let imp = import_c_for(&rec);
        assert_eq!(imp.import_kind, ARK_VK_IMPORT_KIND_TEXTURE_2D);
        assert_eq!((imp.width, imp.height), (1920, 1080));
        assert_eq!(imp.depth_or_array_layers, 1);
        assert_eq!(imp.mip_levels, 4);
        assert_eq!(imp.sample_count, 1);
        assert_eq!(imp.dxgi_format, dxgi_format::R16G16B16A16_FLOAT);
    }

    #[test]
    fn resource_dims_2d_array_and_cube_six_layers_map_to_tex_2d_array() {
        // Generic multi-layer 2D array.
        let arr = tex_rec(
            ResourceDimension::Texture2D,
            512,
            512,
            16,
            3,
            dxgi_format::R8G8B8A8_UNORM,
            1,
            0x1,
        );
        let imp = import_c_for(&arr);
        assert_eq!(imp.import_kind, ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY);
        assert_eq!(imp.depth_or_array_layers, 16);
        assert_eq!(imp.mip_levels, 3);

        // D3D12 cube textures are Texture2D resources with ArraySize == 6.
        let cube = tex_rec(
            ResourceDimension::Texture2D,
            256,
            256,
            6,
            1,
            dxgi_format::R8G8B8A8_UNORM,
            1,
            0,
        );
        let imp = import_c_for(&cube);
        assert_eq!(imp.import_kind, ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY);
        assert_eq!(imp.depth_or_array_layers, 6);
        assert_eq!(imp.mip_levels, 1);
    }

    #[test]
    fn resource_dims_msaa_2d_propagates_sample_count() {
        let rec = tex_rec(
            ResourceDimension::Texture2D,
            1920,
            1080,
            1,
            1,
            dxgi_format::R8G8B8A8_UNORM,
            4,
            0x1,
        );
        let imp = import_c_for(&rec);
        assert_eq!(imp.import_kind, ARK_VK_IMPORT_KIND_TEXTURE_2D);
        assert_eq!(imp.sample_count, 4);
        assert_eq!(imp.depth_or_array_layers, 1);
        assert_eq!(imp.mip_levels, 1);
    }

    #[test]
    fn resource_dims_texture_3d_preserves_depth_and_mips() {
        let rec = tex_rec(
            ResourceDimension::Texture3D,
            128,
            128,
            32,
            3,
            dxgi_format::R8G8B8A8_UNORM,
            1,
            0x4,
        );
        let imp = import_c_for(&rec);
        assert_eq!(imp.import_kind, ARK_VK_IMPORT_KIND_TEXTURE_3D);
        assert_eq!(imp.depth_or_array_layers, 32);
        assert_eq!(imp.mip_levels, 3);
        // Estimated import size must account for the full volume, not one slice.
        let vol = resource_desc_to_imported_kind(&rec).expect("3D volume maps");
        let flat = resource_desc_to_imported_kind(&tex_rec(
            ResourceDimension::Texture3D,
            128,
            128,
            1,
            3,
            dxgi_format::R8G8B8A8_UNORM,
            1,
            0x4,
        ))
        .expect("single-slice 3D maps");
        assert!(vol.estimated_byte_size() > flat.estimated_byte_size() * 8);
    }

    #[test]
    fn resource_dims_mip_levels_zero_expands_to_full_d3d12_chain() {
        // D3D12 MipLevels==0 means "all mip levels": 256x128 -> 9 levels, 64^3 -> 7.
        let rec2d = tex_rec(
            ResourceDimension::Texture2D,
            256,
            128,
            1,
            0,
            dxgi_format::R8G8B8A8_UNORM,
            1,
            0,
        );
        assert_eq!(import_c_for(&rec2d).mip_levels, 9);

        let rec3d = tex_rec(
            ResourceDimension::Texture3D,
            64,
            64,
            64,
            0,
            dxgi_format::R8G8B8A8_UNORM,
            1,
            0,
        );
        let imp3d = import_c_for(&rec3d);
        assert_eq!(imp3d.import_kind, ARK_VK_IMPORT_KIND_TEXTURE_3D);
        assert_eq!(imp3d.depth_or_array_layers, 64);
        assert_eq!(imp3d.mip_levels, 7);
    }

    #[test]
    fn resource_dims_zero_array_size_clamps_to_single_layer() {
        let rec = tex_rec(
            ResourceDimension::Texture2D,
            64,
            64,
            0,
            1,
            dxgi_format::R8G8B8A8_UNORM,
            1,
            0,
        );
        let imp = import_c_for(&rec);
        assert_eq!(imp.import_kind, ARK_VK_IMPORT_KIND_TEXTURE_2D);
        assert_eq!(imp.depth_or_array_layers, 1);
    }

    #[test]
    fn resource_dims_unsupported_dimensions_and_formats_fail_closed() {
        for dim in [ResourceDimension::Texture1D, ResourceDimension::Unknown] {
            let rec = tex_rec(dim, 256, 1, 1, 1, dxgi_format::R8G8B8A8_UNORM, 1, 0);
            assert_eq!(resource_desc_to_imported_kind(&rec), None, "{dim:?} must fail closed");
        }
        // DXGI_FORMAT_UNKNOWN (0) has no D3d12ResourceFormat mapping.
        let rec = tex_rec(ResourceDimension::Texture2D, 256, 256, 1, 1, 0, 1, 0);
        assert_eq!(resource_desc_to_imported_kind(&rec), None);
    }

    #[test]
    fn resource_dims_buffer_maps_to_buffer_import_kind() {
        // Typed/Raw/Structured buffers are all D3D12 Buffer-dimension resources.
        let rec = tex_rec(ResourceDimension::Buffer, 4096, 1, 1, 1, 0, 1, 0x4);
        let kind = resource_desc_to_imported_kind(&rec).expect("buffer maps");
        assert!(kind.is_buffer());
        let imp = build_resource_import_c(901, 1, 0xABCD, TEST_LUID, kind);
        assert_eq!(imp.import_kind, ARK_VK_IMPORT_KIND_BUFFER);
        assert_eq!(imp.depth_or_array_layers, 1);
        assert_eq!(imp.mip_levels, 1);
        assert_eq!(imp.size_bytes, 4096);
    }

    #[test]
    fn resource_dims_block_compressed_texture_drops_rt_and_storage_usage() {
        let rec = tex_rec(
            ResourceDimension::Texture2D,
            512,
            512,
            1,
            2,
            dxgi_format::BC7_UNORM,
            1,
            0x1 | 0x4,
        );
        match resource_desc_to_imported_kind(&rec).expect("BC7 texture maps") {
            ImportedResourceKind::Texture(tex) => {
                assert_eq!(tex.dimension, TextureDimension::Tex2D);
                assert_eq!(tex.mip_levels, 2);
                assert!(!tex.usage.contains(TextureUsageFlags::COLOR_ATTACHMENT));
                assert!(!tex.usage.contains(TextureUsageFlags::STORAGE));
                assert!(tex.usage.contains(TextureUsageFlags::SAMPLED));
            }
            other => panic!("expected texture kind, got {other:?}"),
        }
    }

    #[test]
    fn resource_dims_depth_texture_gets_depth_stencil_not_color_usage() {
        let rec = tex_rec(
            ResourceDimension::Texture2D,
            1920,
            1080,
            1,
            1,
            dxgi_format::D32_FLOAT,
            1,
            0x1 | 0x2,
        );
        match resource_desc_to_imported_kind(&rec).expect("depth texture maps") {
            ImportedResourceKind::Texture(tex) => {
                assert!(tex.usage.contains(TextureUsageFlags::DEPTH_STENCIL_ATTACHMENT));
                assert!(!tex.usage.contains(TextureUsageFlags::COLOR_ATTACHMENT));
            }
            other => panic!("expected texture kind, got {other:?}"),
        }
    }

    #[test]
    fn canonical_pass_signature_is_deterministic_and_sensitive_to_kind_formats_and_msaa() {
        let base = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        let same = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        let diff_rt = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R16G16B16A16_FLOAT],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        let diff_msaa = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            4,
        );
        let diff_kind = canonical_pass_signature("Scene/BasePass", PsoKind::Compute, &[], None, 1);

        assert_eq!(base, same);
        assert!(base.starts_with("Scene/BasePass#"));
        assert_eq!(base.len(), "Scene/BasePass#".len() + 16);
        assert_ne!(base, diff_rt);
        assert_ne!(base, diff_msaa);
        assert_ne!(base, diff_kind);
    }

    #[cfg(windows)]
    #[test]
    fn windows_dynamic_loader_rejects_missing_dll_and_non_arkv_system_dll() {
        let cfg = enabled_cfg(None);
        let missing = std::env::temp_dir().join("nonexistent_ark_vk_pipeline_999.dll");
        let err_missing = win_live::ArkVkPipelineDll::open(&missing, &cfg)
            .err()
            .expect("missing DLL must fail closed");
        assert!(
            err_missing.contains("not found"),
            "unexpected missing-DLL error: {err_missing}"
        );

        let system = std::env::var_os("SystemRoot").unwrap();
        let sys_dll = PathBuf::from(system).join("System32/version.dll");
        let err_non_arkv = win_live::ArkVkPipelineDll::open(&sys_dll, &cfg)
            .err()
            .expect("non-ARKV DLL must fail closed");
        assert_eq!(
            err_non_arkv,
            "missing ark_vk_pipeline export ark_vk_pipeline_abi_version"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_attach_and_detach_are_zero_overhead_noops_when_env_unset() {
        if std::env::var(ENV_REAL_SHADER_CUTOVER).ok().as_deref() != Some("1") {
            assert!(!attach(None));
            assert!(!is_active());
            detach();
        }
    }

    #[test]
    fn pass_filter_fails_closed_for_non_matching_passes_without_exporting_handles() {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        let cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_PASS_FILTER => Some("PostProcess,Tonemap".into()),
            _ => None,
        });
        assert_eq!(cfg.pass_filter.as_str(), Some("PostProcess,Tonemap"));

        let (backend, _, submits) = MockPipelineBackend::new();
        let (exporter, exports) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            cfg,
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        coord.register_pso(sample_gfx_pso(0x8000, "pso_filtered")).unwrap();

        let non_match_sig = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: non_match_sig,
                pso_hash: "pso_filtered".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();
        coord.on_cl_begin_event(0x40, "Scene");
        coord.on_cl_begin_event(0x40, "BasePass");
        coord.on_cl_set_pipeline_state(0x40, 0x8000);
        coord.on_cl_bind_resource_ptr(0x40, 0xC000);
        let out_skip =
            coord.on_cl_draw_or_dispatch(0x40, DrawOpKind::DrawIndexedInstanced, [6, 1, 0, 0]);
        assert_eq!(out_skip.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_skip.fallback_reason, NativeFallbackReasonC::PassPolicyNativeOnly);
        assert!(!out_skip.executed_on_vulkan);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(exports.load(Ordering::Acquire), 0);

        let match_sig = canonical_pass_signature(
            "PostProcess/Tonemap",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: match_sig,
                pso_hash: "pso_filtered".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();
        coord.on_cl_reset(0x40, 0x8000);
        coord.on_cl_begin_event(0x40, "PostProcess");
        coord.on_cl_begin_event(0x40, "Tonemap");
        let out_hit =
            coord.on_cl_draw_or_dispatch(0x40, DrawOpKind::DrawIndexedInstanced, [6, 1, 0, 0]);
        assert_eq!(out_hit.decision, PassEligibilityC::ShadowVerify);
        assert!(out_hit.executed_on_vulkan);
        assert_eq!(submits.load(Ordering::Acquire), 1);

        coord.detach();
        assert_eq!(live_win32_handle_count(), handles_before);
    }

    #[test]
    fn mesh_pso_rejection_increments_skipped_mesh_psos_without_polluting_last_error() {
        let (backend, _, _) = MockPipelineBackend::new();
        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(backend)),
            None,
        );
        assert!(coord.is_active());
        coord.register_pso(sample_gfx_pso(0x1000, "pso_ok_gfx")).unwrap();
        for idx in 0..3usize {
            let mut mesh = sample_gfx_pso(0x2000 + idx, &format!("pso_nanite_mesh_{idx}"));
            mesh.kind = PsoKind::Mesh;
            assert!(coord.register_pso(mesh).is_err());
        }
        let tel = coord.telemetry();
        assert_eq!(tel.registered_psos, 1);
        assert_eq!(tel.skipped_mesh_psos, 3);
        assert_eq!(
            tel.last_error, None,
            "expected Mesh-PSO rejections must NOT pollute fatal last_error"
        );
        let json = tel.to_json();
        assert!(json.contains("\"skipped_mesh_psos\":3"), "{json}");
        assert!(json.contains("\"last_error\":null"), "{json}");
        coord.detach();
    }

    #[test]
    fn shipping_ue5_synthetic_pass_naming_matches_d3d12_capture_and_supports_pass_filter() {
        let cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_PASS_FILTER => Some("rt_R11G11B10_FLOAT,compute_".into()),
            _ => None,
        });
        let (backend, _, _) = MockPipelineBackend::new();
        let mut coord = RealShaderPassCoordinator::new(cfg, Some(Box::new(backend)), None);

        // Register HDR R11G11B10_FLOAT RT (res_id=42), Depth D32_FLOAT (res_id=7), Graphics + Compute PSOs.
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 42,
            ptr: 0x1000_0042,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Texture2D,
            width: 1920,
            height: 1080,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: dxgi_format::R11G11B10_FLOAT,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x1,
            heap_type: Some(1),
            heap_flags: 0,
            gpu_va_start: None,
            gpu_va_size: None,
        });
        coord.track_view_handle_with_meta(0xA042, 0x1000_0042, Some(42), dxgi_format::R11G11B10_FLOAT, false);
        coord.track_view_handle_with_meta(0xD007, 0x1000_0007, Some(7), dxgi_format::D32_FLOAT, true);

        let mut hdr_pso = sample_gfx_pso(0x3100, "abcdef1234567890");
        hdr_pso.rt_formats = vec![dxgi_format::R11G11B10_FLOAT];
        coord.register_pso(hdr_pso).unwrap();

        let mut cs_pso = sample_gfx_pso(0x3200, "9988776655443322");
        cs_pso.kind = PsoKind::Compute;
        cs_pso.rt_formats.clear();
        cs_pso.dsv_format = None;
        cs_pso.ps_dxil.clear();
        coord.register_pso(cs_pso).unwrap();

        // No PIX BeginEvent/EndEvent (Shipping UE 5.8.3):
        // 1. HDR color RT draw -> rt_R11G11B10_FLOAT_42 (matches filter -> MissingE010Receipt)
        coord.on_cl_reset(0x1, 0x3100);
        coord.on_cl_om_set_render_targets(0x1, &[0xA042], Some(0xD007));
        let out_rt = coord.on_cl_draw_or_dispatch(0x1, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out_rt.fallback_reason, NativeFallbackReasonC::MissingE010Receipt);

        // 2. Depth-only draw -> dsv_D32_FLOAT_7 (filtered out -> PassPolicyNativeOnly)
        coord.on_cl_om_set_render_targets(0x1, &[], Some(0xD007));
        let out_dsv = coord.on_cl_draw_or_dispatch(0x1, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        assert_eq!(out_dsv.fallback_reason, NativeFallbackReasonC::PassPolicyNativeOnly);

        // 3. Graphics draw with no RTV/DSV -> gfx_abcdef12 (filtered out -> PassPolicyNativeOnly)
        coord.on_cl_om_set_render_targets(0x1, &[], None);
        let out_gfx = coord.on_cl_draw_or_dispatch(0x1, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out_gfx.fallback_reason, NativeFallbackReasonC::PassPolicyNativeOnly);

        // 4. Compute dispatch -> compute_99887766 (matches filter -> MissingE010Receipt)
        coord.on_cl_set_pipeline_state(0x1, 0x3200);
        let out_cs = coord.on_cl_draw_or_dispatch(0x1, DrawOpKind::Dispatch, [8, 8, 1, 0]);
        assert_eq!(out_cs.fallback_reason, NativeFallbackReasonC::MissingE010Receipt);

        let names: Vec<String> = coord.receipts().into_iter().map(|r| r.pass_name).collect();
        assert_eq!(
            names,
            vec![
                "rt_R11G11B10_FLOAT_42",
                "dsv_D32_FLOAT_7",
                "gfx_abcdef12",
                "compute_99887766",
            ]
        );
        coord.detach();
    }

    #[test]
    fn opt_in_shadow_mode_waits_for_world_settle_executes_vulkan_passes_caps_per_frame_and_isolates_compile_failures() {
        let cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MODE => Some("1".into()),
            ENV_REAL_SHADER_MAX_SHADOW_PASSES => Some("2".into()),
            ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES => Some("3".into()),
            ENV_REAL_SHADER_PASS_FILTER => Some("rt_R11G11B10_FLOAT,compute_".into()),
            _ => None,
        });
        assert!(cfg.shadow_mode);
        assert_eq!(cfg.max_shadow_passes_per_frame, 2);
        assert_eq!(cfg.shadow_min_world_frames, 3);

        let (mut backend, _, submit_calls) = MockPipelineBackend::new();
        backend
            .force_shadow_promote_error
            .insert("pso_bad_lazy_compile".to_owned(), ARK_VK_ERR_PSO_MAP);
        let mut coord = RealShaderPassCoordinator::new(cfg, Some(Box::new(backend)), None);

        // Register 1 HDR graphics PSO, 1 compute PSO, and 1 failing graphics PSO.
        let mut hdr_pso = sample_gfx_pso(0x4100, "11223344aabbccdd");
        hdr_pso.rt_formats = vec![dxgi_format::R11G11B10_FLOAT];
        coord.register_pso(hdr_pso).unwrap();

        let mut bad_pso = sample_gfx_pso(0x4200, "pso_bad_lazy_compile");
        bad_pso.rt_formats = vec![dxgi_format::R11G11B10_FLOAT];
        coord.register_pso(bad_pso).unwrap();

        let mut cs_pso = sample_gfx_pso(0x4300, "55667788eeff0011");
        cs_pso.kind = PsoKind::Compute;
        cs_pso.rt_formats.clear();
        cs_pso.dsv_format = None;
        cs_pso.ps_dxil.clear();
        coord.register_pso(cs_pso).unwrap();

        coord.track_view_handle_with_meta(0xB001, 0x2000_0001, Some(11), dxgi_format::R11G11B10_FLOAT, false);

        // Before world_active settles (frames 1..2): shadow mode MUST stay NativeOnly (0 Vulkan submits).
        for f in 1..=2 {
            coord.on_present_frame_with_world(f, true);
            assert!(!coord.is_shadow_ready());
            coord.on_cl_reset(0x5, 0x4100);
            coord.on_cl_om_set_render_targets(0x5, &[0xB001], None);
            let out = coord.on_cl_draw_or_dispatch(0x5, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
            assert_eq!(out.decision, PassEligibilityC::NativeOnly);
        }
        assert_eq!(submit_calls.load(Ordering::Acquire), 0);

        // Frame 3: world_active settled! Eligible passes auto-promote to ShadowVerify up to cap=2/frame.
        coord.on_present_frame_with_world(3, true);
        assert!(coord.is_shadow_ready());

        // 1. Failing PSO during lazy shadow compile -> cleanly NativeOnly, last_error stays None!
        coord.on_cl_reset(0x5, 0x4200);
        coord.on_cl_om_set_render_targets(0x5, &[0xB001], None);
        let out_bad = coord.on_cl_draw_or_dispatch(0x5, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out_bad.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_bad.fallback_reason, NativeFallbackReasonC::PipelineCreationFailed);
        assert_eq!(coord.telemetry().last_error, None);

        // 2. First good HDR graphics pass -> ShadowVerify executed on Vulkan (native untouched)!
        coord.on_cl_set_pipeline_state(0x5, 0x4100);
        let out_g1 = coord.on_cl_draw_or_dispatch(0x5, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out_g1.decision, PassEligibilityC::ShadowVerify);
        assert!(out_g1.executed_on_vulkan);
        assert!(!out_g1.replaced_native);
        assert!(out_g1.vulkan_gpu_ms > 0.0);

        // 3. Second good compute pass -> ShadowVerify executed on Vulkan (reaches per-frame cap=2)!
        coord.on_cl_set_pipeline_state(0x5, 0x4300);
        let out_c1 = coord.on_cl_draw_or_dispatch(0x5, DrawOpKind::Dispatch, [4, 4, 1, 0]);
        assert_eq!(out_c1.decision, PassEligibilityC::ShadowVerify);
        assert!(out_c1.executed_on_vulkan);
        assert!(!out_c1.replaced_native);

        // 4. Third pass in same frame exceeds cap=2 -> cleanly NativeOnly without hitting Vulkan!
        let out_capped = coord.on_cl_draw_or_dispatch(0x5, DrawOpKind::Dispatch, [4, 4, 1, 0]);
        assert_eq!(out_capped.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_capped.fallback_reason, NativeFallbackReasonC::PassPolicyNativeOnly);
        assert_eq!(submit_calls.load(Ordering::Acquire), 2);

        // 5. Even after flooding 2,500 NativeOnly passes, ShadowVerify receipts are NEVER evicted!
        for _ in 0..2500 {
            let _ = coord.on_cl_draw_or_dispatch(0x5, DrawOpKind::Dispatch, [1, 1, 1, 0]);
        }
        let tel = coord.telemetry();
        assert_eq!(tel.shadow_passes, 2);
        assert!(tel.total_vulkan_gpu_ms > 0.0);
        assert_eq!(tel.last_error, None);
        let vk_receipts: Vec<_> = coord
            .receipts()
            .into_iter()
            .filter(|r| r.executed_on_vulkan)
            .collect();
        assert_eq!(vk_receipts.len(), 2);
        assert!(vk_receipts.iter().all(|r| r.decision == PassEligibilityC::ShadowVerify));
        assert!(vk_receipts.iter().all(|r| r.spirv_hash.len() == 64));
        coord.detach();
    }

    #[cfg(windows)]
    #[test]
    fn real_compiled_ark_vk_pipeline_dll_dynamic_load_register_submit_and_unload_zero_leaks() {
        let Some(dll_env) = std::env::var_os(ENV_VK_PIPELINE_DLL).filter(|v| !v.is_empty()) else {
            return;
        };
        let dll_path = PathBuf::from(dll_env);
        assert!(
            dll_path.is_file(),
            "{ENV_VK_PIPELINE_DLL} points to missing DLL: {}",
            dll_path.display()
        );

        const FIXTURE_CS_ALU: &[u8] =
            include_bytes!("../../../../crates/ark-dxil-vk/fixtures/dxil/cs_6_0_alu_cbv_sbuf.dxil");
        const FIXTURE_VS_MAT: &[u8] =
            include_bytes!("../../../../crates/ark-dxil-vk/fixtures/dxil/vs_6_0_material.dxil");
        const FIXTURE_PS_MAT: &[u8] =
            include_bytes!("../../../../crates/ark-dxil-vk/fixtures/dxil/ps_6_0_material.dxil");
        const FIXTURE_MS_CLUSTER: &[u8] =
            include_bytes!("../../../../crates/ark-dxil-vk/fixtures/dxil/ms_6_5_mesh_cluster.dxil");

        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        let cfg = RealShaderCutoverConfig {
            enabled: true,
            dll_path: Some(dll_path.clone()),
            enable_gpu: false,
            validate_spirv: true,
            ..Default::default()
        };

        // 1. Direct FFI dynamic-load test via Win32 LoadLibraryExW / GetProcAddress.
        let mut dll = ArkVkPipelineDll::load(&dll_path, &cfg)
            .expect("ArkVkPipelineDll::load must load compiled ark_vk_pipeline.dll");
        assert_eq!(dll.abi_version(), PIPELINE_ABI_VERSION);

        // Register a real DXIL compute PSO (freshly captured, no policy/E010 yet) -> translates & validates cleanly.
        let cs_pso = "pso_real_dll_cs_alu";
        let cs_sig = canonical_pass_signature("PostProcess/ComputeAlu", PsoKind::Compute, &[], None, 1);
        let reg_cs = ArkVkPsoRegistrationC {
            pso_kind: ARK_VK_PSO_KIND_COMPUTE,
            pso_hash_utf8: slice_ptr(cs_pso.as_bytes()),
            pso_hash_len: cs_pso.len() as u64,
            vs_or_cs_dxil: slice_ptr(FIXTURE_CS_ALU),
            vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
            ..Default::default()
        };
        assert_eq!(dll.register_pso(&reg_cs), ARK_VK_OK);

        // Submit unverified pass -> MUST fail closed to NativeOnly(MissingE010Receipt).
        let pass_name = "ComputeAlu";
        let cs_sha = sha256_hex_bytes(FIXTURE_CS_ALU);
        let submit_cs = ArkVkPassSubmitC {
            frame_index: 1,
            pass_kind: ARK_VK_PSO_KIND_COMPUTE,
            dispatch_x: 4,
            pass_name_utf8: slice_ptr(pass_name.as_bytes()),
            pass_name_len: pass_name.len() as u64,
            pass_signature_utf8: slice_ptr(cs_sig.as_bytes()),
            pass_signature_len: cs_sig.len() as u64,
            pso_hash_utf8: slice_ptr(cs_pso.as_bytes()),
            pso_hash_len: cs_pso.len() as u64,
            shader_sha256_utf8: slice_ptr(cs_sha.as_bytes()),
            shader_sha256_len: cs_sha.len() as u64,
            ..Default::default()
        };
        let mut rec = ArkVkPassReceiptC::default();
        assert_eq!(dll.submit_pass(&submit_cs, &mut rec), ARK_VK_OK);
        assert_eq!(rec.magic, PIPELINE_ABI_MAGIC);
        assert_eq!(rec.abi_version, PIPELINE_ABI_VERSION);
        assert_eq!(rec.decision, PassEligibilityC::NativeOnly as u32);
        assert_eq!(
            rec.fallback_reason,
            NativeFallbackReasonC::MissingE010Receipt as u32
        );
        assert_eq!(rec.executed_on_vulkan, 0);
        assert_eq!(rec.replaced_native, 0);
        // NativeOnly registration is lazy (zero eager DXIL->SPIR-V translation on boot).
        assert!(
            c_str_from_fixed(&rec.spirv_hash).is_empty(),
            "NativeOnly PSO must defer DXIL->SPIR-V translation until promoted"
        );

        // Verify last_receipt + last_receipt_json round-trip across the DLL boundary.
        let mut last = ArkVkPassReceiptC::default();
        assert_eq!(dll.last_receipt(&mut last), ARK_VK_OK);
        assert_eq!(c_str_from_fixed(&last.pso_hash), cs_pso);
        let receipt_json = dll
            .last_receipt_json()
            .expect("ark_vk_pipeline_last_receipt_json must return JSON");
        assert!(receipt_json.contains("\"decision\":\"NativeOnly\""), "{receipt_json}");
        assert!(
            receipt_json.contains("\"fallback_reason\":\"MissingE010Receipt\""),
            "{receipt_json}"
        );

        // Requesting PixelExactCutover without an E010 receipt triggers lazy DXIL->SPIR-V
        // translation + validation, then demotes fail-closed to PassPolicyNativeOnly.
        let reg_cs_unverified_cutover = ArkVkPsoRegistrationC {
            desired_eligibility: PassEligibilityC::PixelExactCutover as u32,
            pass_signature_utf8: slice_ptr(cs_sig.as_bytes()),
            pass_signature_len: cs_sig.len() as u64,
            ..reg_cs
        };
        assert_eq!(dll.register_pso(&reg_cs_unverified_cutover), ARK_VK_OK);
        assert_eq!(dll.submit_pass(&submit_cs, &mut rec), ARK_VK_OK);
        assert_eq!(rec.decision, PassEligibilityC::NativeOnly as u32);
        assert_eq!(
            rec.fallback_reason,
            NativeFallbackReasonC::PassPolicyNativeOnly as u32
        );
        assert_eq!(rec.executed_on_vulkan, 0);
        assert_eq!(rec.replaced_native, 0);
        let cs_spv_hash = c_str_from_fixed(&rec.spirv_hash);
        assert_eq!(cs_spv_hash.len(), 64, "expected real translated SPIR-V SHA-256 after promotion");
        let promoted_json = dll
            .last_receipt_json()
            .expect("ark_vk_pipeline_last_receipt_json after promotion");
        assert!(promoted_json.contains(&cs_spv_hash), "{promoted_json}");

        // Mesh shader PSO -> rejected & fail-closed UnsupportedShaderFeature.
        let mesh_pso = "pso_real_dll_mesh";
        let reg_mesh = ArkVkPsoRegistrationC {
            pso_kind: ARK_VK_PSO_KIND_MESH,
            pso_hash_utf8: slice_ptr(mesh_pso.as_bytes()),
            pso_hash_len: mesh_pso.len() as u64,
            vs_or_cs_dxil: slice_ptr(FIXTURE_MS_CLUSTER),
            vs_or_cs_dxil_len: FIXTURE_MS_CLUSTER.len() as u64,
            ..Default::default()
        };
        assert_eq!(dll.register_pso(&reg_mesh), ARK_VK_ERR_PSO_MAP);

        // Clean destroy & FreeLibrary unload.
        dll.shutdown();
        drop(dll);

        // 2. Full RealShaderPassCoordinator integration against the real compiled DLL.
        let receipts_path = std::env::temp_dir().join(format!(
            "asa-real-dll-receipts-{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&receipts_path);

        let coord_cfg = RealShaderCutoverConfig {
            receipts_out: Some(receipts_path.clone()),
            ..cfg
        };
        let dll2 = ArkVkPipelineDll::load(&dll_path, &coord_cfg)
            .expect("second ArkVkPipelineDll::load after unload must succeed");
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            coord_cfg,
            Some(Box::new(dll2)),
            Some(Box::new(exporter)),
        );
        assert!(coord.is_active());

        // Real VS+PS Graphics PSO with combined multi-stage SHA-256 (matching pass_router).
        let vs_sha = sha256_hex_bytes(FIXTURE_VS_MAT);
        let ps_sha = sha256_hex_bytes(FIXTURE_PS_MAT);
        let gfx_sha = combine_stage_hashes(&[("VS", &vs_sha), ("PS", &ps_sha)]);
        coord
            .register_pso(PsoRegistrationInput {
                pso_ptr: 0x9100,
                pso_hash: "pso_real_dll_gfx_mat".into(),
                kind: PsoKind::Graphics,
                rt_formats: vec![dxgi_format::R8G8B8A8_UNORM],
                dsv_format: Some(dxgi_format::D32_FLOAT),
                sample_count: 1,
                shader_sha256: gfx_sha,
                vs_or_cs_dxil: FIXTURE_VS_MAT.to_vec(),
                ps_dxil: FIXTURE_PS_MAT.to_vec(),
                root_sig_rts0: Vec::new(),
            })
            .expect("real VS+PS DXIL PSO must translate & register cleanly via DLL");

        let gfx_sig = canonical_pass_signature(
            "PostProcess/MaterialPass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );

        // Unverified graphics pass -> fail-closed NativeOnly(MissingE010Receipt), 0 handle exports.
        coord.on_present_frame(1);
        coord.on_cl_begin_event(0x77, "PostProcess");
        coord.on_cl_begin_event(0x77, "MaterialPass");
        coord.on_cl_set_pipeline_state(0x77, 0x9100);
        coord.on_cl_bind_resource_ptr(0x77, 0xD000);
        let out_unv =
            coord.on_cl_draw_or_dispatch(0x77, DrawOpKind::DrawIndexedInstanced, [6, 1, 0, 0]);
        assert_eq!(out_unv.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_unv.fallback_reason, NativeFallbackReasonC::MissingE010Receipt);
        assert!(!out_unv.executed_on_vulkan);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);

        // Authorize ShadowVerify -> executes through real DLL, emits non-empty SPIR-V hash & PassSyncToken.
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: gfx_sig,
                pso_hash: "pso_real_dll_gfx_mat".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .expect("ShadowVerify policy registration via real DLL must succeed");
        coord.on_present_frame(2);
        let out_shadow =
            coord.on_cl_draw_or_dispatch(0x77, DrawOpKind::DrawIndexedInstanced, [6, 1, 0, 0]);
        assert_eq!(out_shadow.decision, PassEligibilityC::ShadowVerify);
        assert_eq!(out_shadow.fallback_reason, NativeFallbackReasonC::None);
        assert!(out_shadow.executed_on_vulkan);
        assert!(!out_shadow.replaced_native);
        assert!(out_shadow.sync_token.is_some());
        assert_eq!(export_calls.load(Ordering::Acquire), 1);

        let shadow_spirv_hash = coord
            .receipts()
            .last()
            .expect("receipt recorded")
            .spirv_hash
            .clone();
        assert_eq!(shadow_spirv_hash.len(), 64);

        coord.detach();
        assert!(!coord.is_active());
        assert_eq!(
            live_win32_handle_count(),
            handles_before,
            "real DLL coordinator detach must leak 0 Win32 handles"
        );

        let flushed = fs::read_to_string(&receipts_path).expect("pass_receipts.json flushed");
        assert!(flushed.contains("\"schema_version\": 1"), "{flushed}");
        assert!(flushed.contains("\"shadow_passes\":1"), "{flushed}");
        assert!(flushed.contains("\"native_fallback_passes\":1"), "{flushed}");
        assert!(flushed.contains("\"decision\":\"ShadowVerify\""), "{flushed}");
        assert!(flushed.contains(&shadow_spirv_hash), "{flushed}");
        let _ = fs::remove_file(&receipts_path);
    }

    #[test]
    fn hardware_gpu_shadow_verify_records_unbound_real_resource_without_last_error() {
        let cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MODE => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES => Some("1".into()),
            _ => None,
        });
        let (mut backend, _, _) = MockPipelineBackend::new();
        backend.require_real_resources = true;
        let mut coord = RealShaderPassCoordinator::new(cfg, Some(Box::new(backend)), None);
        assert!(coord.is_active());

        let mut hdr_pso = sample_gfx_pso(0x6100, "hw_shadow_pso_01");
        hdr_pso.rt_formats = vec![dxgi_format::R11G11B10_FLOAT];
        coord.register_pso(hdr_pso).unwrap();
        coord.track_view_handle_with_meta(
            0xC001,
            0x3000_0001,
            Some(99),
            dxgi_format::R11G11B10_FLOAT,
            false,
        );

        coord.on_present_frame_with_world(1, true);
        assert!(coord.is_shadow_ready());

        coord.on_cl_reset(0x7, 0x6100);
        coord.on_cl_om_set_render_targets(0x7, &[0xC001], None);
        let out = coord.on_cl_draw_or_dispatch(0x7, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out.fallback_reason, NativeFallbackReasonC::UnboundRealResource);
        assert!(!out.executed_on_vulkan);
        assert!(!out.replaced_native);
        assert_eq!(out.timeline_fence_value, 0);

        let tel = coord.telemetry();
        assert!(tel.active);
        assert_eq!(tel.last_error, None, "UnboundRealResource must NOT set fatal last_error");
        assert_eq!(tel.shadow_passes, 0);
        assert_eq!(tel.native_fallback_passes, 1);

        let json = coord.serialize_receipts_json();
        assert!(json.contains("\"fallback_reason\":\"unbound_real_resource\""), "{json}");
        assert!(json.contains("\"last_error\":null"), "{json}");
        assert!(json.contains("\"executed_on_vulkan\":false"), "{json}");
        coord.detach();
    }

    #[test]
    fn shared_d3d12_bindings_lazy_export_import_populate_bound_resources_and_evict_zero_leaks() {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        let (mut backend, _, submits) = MockPipelineBackend::new();
        backend.require_real_resources = true;
        let import_calls = Arc::clone(&backend.import_calls);
        let evict_calls = Arc::clone(&backend.evict_calls);
        let last_bound = Arc::clone(&backend.last_bound_resources);

        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        assert!(coord.is_active());

        // Track 5 shared D3D12 resources (CBV, VB, IB, Color RT, Depth DSV) with D3D12_HEAP_FLAG_SHARED.
        let shared_bit = crate::d3d12_capture::resources::D3D12_HEAP_FLAG_SHARED_BIT;
        let cbv_ptr = 0x5000_0100usize;
        let vb_ptr = 0x5000_0200usize;
        let ib_ptr = 0x5000_0300usize;
        let rt_ptr = 0x5000_0400usize;
        let dsv_ptr = 0x5000_0500usize;
        for (id, ptr, width) in [
            (1u64, cbv_ptr, 4096u64),
            (2u64, vb_ptr, 16384u64),
            (3u64, ib_ptr, 2048u64),
        ] {
            coord.track_resource_desc(&ResourceDescRecord {
                resource_id: id,
                ptr,
                origin: crate::d3d12_capture::ResourceOrigin::Committed,
                dimension: ResourceDimension::Buffer,
                width,
                height: 1,
                depth_or_array_size: 1,
                mip_levels: 1,
                dxgi_format: 0,
                sample_count: 1,
                sample_quality: 0,
                flags: 0,
                heap_type: Some(1),
                heap_flags: shared_bit,
                gpu_va_start: Some(ptr as u64),
                gpu_va_size: Some(width),
            });
        }
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 4,
            ptr: rt_ptr,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Texture2D,
            width: 1280,
            height: 720,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: dxgi_format::R8G8B8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x1,
            heap_type: Some(1),
            heap_flags: shared_bit,
            gpu_va_start: None,
            gpu_va_size: None,
        });
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 5,
            ptr: dsv_ptr,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Texture2D,
            width: 1280,
            height: 720,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: dxgi_format::D32_FLOAT,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x2,
            heap_type: Some(1),
            heap_flags: shared_bit,
            gpu_va_start: None,
            gpu_va_size: None,
        });
        coord.track_view_handle_with_meta(0xE100, rt_ptr, Some(4), dxgi_format::R8G8B8A8_UNORM, false);
        coord.track_view_handle_with_meta(0xE200, dsv_ptr, Some(5), dxgi_format::D32_FLOAT, true);

        coord.register_pso(sample_gfx_pso(0x9000, "pso_real_bind_gfx")).unwrap();
        let pass_sig = canonical_pass_signature(
            "Scene/BasePass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: pass_sig,
                pso_hash: "pso_real_bind_gfx".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();

        coord.on_present_frame(1);
        coord.on_cl_reset(0x55, 0x9000);
        coord.on_cl_begin_event(0x55, "Scene");
        coord.on_cl_begin_event(0x55, "BasePass");
        coord.on_cl_om_set_render_targets(0x55, &[0xE100], Some(0xE200));
        coord.on_cl_set_root_va(0x55, RootBindKind::GraphicsCbv, 0, cbv_ptr, 256, 512);
        coord.on_cl_set_vertex_buffer(0x55, 0, vb_ptr, 64, 4096, 40);
        coord.on_cl_set_index_buffer(
            0x55,
            Some(BoundIndexBuffer {
                resource_ptr: ib_ptr,
                byte_offset: 16,
                size_bytes: 512,
                dxgi_format: 57, // R16_UINT
            }),
        );

        let out = coord.on_cl_draw_or_dispatch(0x55, DrawOpKind::DrawIndexedInstanced, [6, 1, 0, 0]);
        assert_eq!(out.decision, PassEligibilityC::ShadowVerify);
        assert!(out.executed_on_vulkan);
        assert_eq!(submits.load(Ordering::Acquire), 1);
        assert_eq!(export_calls.load(Ordering::Acquire), 5);
        assert_eq!(import_calls.load(Ordering::Acquire), 5);
        assert_eq!(live_win32_handle_count(), handles_before + 5);

        let bound = last_bound.lock().unwrap().clone();
        assert_eq!(bound.len(), 5, "expected CBV + VB + IB + RT + DSV bound resources");
        assert!(bound.iter().any(|r| {
            r.kind == (ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER | ARK_VK_RESOURCE_FLAG_IMPORTED_ID)
                && r.vk_handle == cbv_ptr as u64
                && r.offset_or_layout == 256
                && r.range_bytes == 512
        }));
        assert!(bound.iter().any(|r| {
            r.kind == (ARK_VK_RESOURCE_KIND_VERTEX_BUFFER | ARK_VK_RESOURCE_FLAG_IMPORTED_ID)
                && r.set == 0
                && r.vk_handle == vb_ptr as u64
                && r.offset_or_layout == 64
                && r.range_bytes == 4096
        }));
        assert!(bound.iter().any(|r| {
            r.kind == (ARK_VK_RESOURCE_KIND_INDEX_BUFFER | ARK_VK_RESOURCE_FLAG_IMPORTED_ID)
                && r.array_element == 57
                && r.vk_handle == ib_ptr as u64
                && r.offset_or_layout == 16
                && r.range_bytes == 512
        }));
        assert!(bound.iter().any(|r| {
            r.kind == (ARK_VK_RESOURCE_KIND_RENDER_TARGET | ARK_VK_RESOURCE_FLAG_IMPORTED_ID)
                && r.set == 0
                && r.vk_handle == rt_ptr as u64
        }));
        assert!(bound.iter().any(|r| {
            r.kind == (ARK_VK_RESOURCE_KIND_DEPTH_TARGET | ARK_VK_RESOURCE_FLAG_IMPORTED_ID)
                && r.vk_handle == dsv_ptr as u64
        }));

        // Explicit invalidate evicts from backend + closes Win32 handle immediately.
        coord.invalidate_resource(cbv_ptr);
        assert_eq!(evict_calls.load(Ordering::Acquire), 1);
        assert_eq!(live_win32_handle_count(), handles_before + 4);

        // Detach evicts remaining 4 imported resources and leaks 0 Win32 handles.
        coord.detach();
        assert_eq!(evict_calls.load(Ordering::Acquire), 5);
        assert_eq!(live_win32_handle_count(), handles_before);
    }

    #[test]
    fn unshared_d3d12_resource_fails_closed_to_unbound_real_resource_with_zero_submits_and_counts_skips()
    {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        let (mut backend, _, submits) = MockPipelineBackend::new();
        backend.require_real_resources = true;
        let import_calls = Arc::clone(&backend.import_calls);
        let (mut exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let exporter_unshared_ptr = 0x6000_0200usize;
        exporter.unshared_ptrs.insert(exporter_unshared_ptr);

        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );

        // Case A: tracked resource with heap_flags = 0 (not D3D12_HEAP_FLAG_SHARED) -> skipped before export!
        let unshared_tracked_ptr = 0x6000_0100usize;
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 10,
            ptr: unshared_tracked_ptr,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Texture2D,
            width: 1920,
            height: 1080,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: dxgi_format::R8G8B8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x1,
            heap_type: Some(1),
            heap_flags: 0, // NOT shared!
            gpu_va_start: None,
            gpu_va_size: None,
        });
        coord.track_view_handle_with_meta(
            0xF800,
            unshared_tracked_ptr,
            Some(10),
            dxgi_format::R8G8B8A8_UNORM,
            false,
        );
        coord.track_view_handle_with_meta(
            0xF801,
            exporter_unshared_ptr,
            Some(11),
            dxgi_format::R8G8B8A8_UNORM,
            false,
        );

        coord.register_pso(sample_gfx_pso(0x9500, "pso_unshared_test")).unwrap();
        let sig = canonical_pass_signature(
            "Scene/UnsharedPass",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: sig,
                pso_hash: "pso_unshared_test".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();

        coord.on_present_frame(1);
        coord.on_cl_reset(0x66, 0x9500);
        coord.on_cl_begin_event(0x66, "Scene");
        coord.on_cl_begin_event(0x66, "UnsharedPass");
        coord.on_cl_om_set_render_targets(0x66, &[0xF800], None);

        let out_a = coord.on_cl_draw_or_dispatch(0x66, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out_a.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_a.fallback_reason, NativeFallbackReasonC::UnboundRealResource);
        assert!(!out_a.executed_on_vulkan);
        assert!(!out_a.replaced_native);
        assert_eq!(out_a.timeline_fence_value, 0);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);
        assert_eq!(import_calls.load(Ordering::Acquire), 0);

        // Case B: untracked resource whose exporter reports ResourceExportError::UnsharedResource.
        coord.on_cl_om_set_render_targets(0x66, &[0xF801], None);
        let out_b = coord.on_cl_draw_or_dispatch(0x66, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out_b.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out_b.fallback_reason, NativeFallbackReasonC::UnboundRealResource);
        assert!(!out_b.executed_on_vulkan);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(import_calls.load(Ordering::Acquire), 0);

        let tel = coord.telemetry();
        assert_eq!(tel.unshared_resource_skips, 2);
        assert_eq!(
            tel.last_error, None,
            "unshared D3D12 resource skips must keep last_error: null"
        );
        assert_eq!(tel.shadow_passes, 0);
        assert_eq!(tel.native_fallback_passes, 2);
        let json = tel.to_json();
        assert!(json.contains("\"unshared_resource_skips\":2"), "{json}");
        assert!(json.contains("\"last_error\":null"), "{json}");

        coord.detach();
        assert_eq!(live_win32_handle_count(), handles_before);
    }

    #[test]
    fn upload_heap_root_buffer_does_not_block_shadow_verify_pass() {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        let (backend, _, submits) = MockPipelineBackend::new();
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );

        let shared_bit = crate::d3d12_capture::resources::D3D12_HEAP_FLAG_SHARED_BIT;
        let rt_ptr = 0x6000_0300usize;
        let upload_ptr = 0x6000_0400usize;
        // Shared DEFAULT color RT (exportable zero-copy).
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 20,
            ptr: rt_ptr,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Texture2D,
            width: 1280,
            height: 720,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: dxgi_format::R8G8B8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x1,
            heap_type: Some(1),
            heap_flags: shared_bit,
            gpu_va_start: None,
            gpu_va_size: None,
        });
        // UPLOAD-heap root-constant ring buffer: CPU-visible, can never be SHARED.
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 21,
            ptr: upload_ptr,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Buffer,
            width: 4_194_304,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: 0,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x4,
            heap_type: Some(2),
            heap_flags: 0x1800,
            gpu_va_start: Some(0x9000_0000),
            gpu_va_size: Some(4_194_304),
        });

        coord.register_pso(sample_gfx_pso(0x9600, "pso_upload_optional")).unwrap();
        let sig = canonical_pass_signature(
            "Scene/UploadOptional",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: sig.clone(),
                pso_hash: "pso_upload_optional".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();

        let out = coord.submit_pass(PassSubmissionRequest {
            frame_index: 1,
            pass_name: "UploadOptional".into(),
            pass_path: "Scene/UploadOptional".into(),
            pass_signature_override: Some(sig),
            pso_ptr: 0x9600,
            pso_hash_override: None,
            op: DrawOpKind::DrawInstanced,
            width: 1280,
            height: 720,
            args: [3, 1, 0, 0],
            push_constants: Vec::new(),
            referenced_resource_ptrs: vec![rt_ptr, upload_ptr],
            root_buffers: vec![BoundRootBuffer {
                kind: RootBindKind::GraphicsCbv,
                root_param_index: 0,
                resource_ptr: upload_ptr,
                byte_offset: 0,
                range_bytes: 4096,
                cpu_data_ptr: 0,
            }],
            vertex_buffers: Vec::new(),
            index_buffer: None,
            rtv_resource_ptrs: vec![(0, rt_ptr)],
            dsv_resource_ptr: None,
            root_tables: std::collections::BTreeMap::new(),
            root_sig_rts0_cl: Vec::new(),
        });
        assert_eq!(out.decision, PassEligibilityC::ShadowVerify);
        assert!(out.executed_on_vulkan, "upload root buffer must not block shadow execution");
        assert_eq!(submits.load(Ordering::Acquire), 1);
        // Only the shared RT is exported; the upload buffer is skipped, never exported.
        assert_eq!(export_calls.load(Ordering::Acquire), 1);
        let tel = coord.telemetry();
        assert_eq!(tel.unshared_resource_skips, 0);
        assert_eq!(tel.shadow_passes, 1);
        assert_eq!(tel.last_error, None);

        coord.detach();
        assert_eq!(live_win32_handle_count(), handles_before);
    }

    #[test]
    fn upload_heap_root_cbv_snapshot_binds_real_import_and_evicts_after_submit() {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();

        let (backend, _, submits) = MockPipelineBackend::new();
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );

        let shared_bit = crate::d3d12_capture::resources::D3D12_HEAP_FLAG_SHARED_BIT;
        let rt_ptr = 0x6000_0500usize;
        let upload_ptr = 0x6000_0600usize;
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 30,
            ptr: rt_ptr,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Texture2D,
            width: 1280,
            height: 720,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: dxgi_format::R8G8B8A8_UNORM,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x1,
            heap_type: Some(1),
            heap_flags: shared_bit,
            gpu_va_start: None,
            gpu_va_size: None,
        });
        coord.track_resource_desc(&ResourceDescRecord {
            resource_id: 31,
            ptr: upload_ptr,
            origin: crate::d3d12_capture::ResourceOrigin::Committed,
            dimension: ResourceDimension::Buffer,
            width: 4_194_304,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            dxgi_format: 0,
            sample_count: 1,
            sample_quality: 0,
            flags: 0x4,
            heap_type: Some(2),
            heap_flags: 0x1800,
            gpu_va_start: Some(0x9100_0000),
            gpu_va_size: Some(4_194_304),
        });

        coord.register_pso(sample_gfx_pso(0x9700, "pso_upload_cbv")).unwrap();
        let sig = canonical_pass_signature(
            "Scene/UploadCbv",
            PsoKind::Graphics,
            &[dxgi_format::R8G8B8A8_UNORM],
            Some(dxgi_format::D32_FLOAT),
            1,
        );
        coord
            .configure_pass_policy(PassPolicySpec {
                pass_signature: sig.clone(),
                pso_hash: "pso_upload_cbv".into(),
                desired_eligibility: PassEligibilityC::ShadowVerify,
                e010_receipt: None,
            })
            .unwrap();

        // Live mapped UPLOAD bytes (static so the pointer stays valid).
        static CBV_BYTES: [u8; 4096] = [7u8; 4096];
        let out = coord.submit_pass(PassSubmissionRequest {
            frame_index: 1,
            pass_name: "UploadCbv".into(),
            pass_path: "Scene/UploadCbv".into(),
            pass_signature_override: Some(sig.clone()),
            pso_ptr: 0x9700,
            pso_hash_override: None,
            op: DrawOpKind::DrawInstanced,
            width: 1280,
            height: 720,
            args: [3, 1, 0, 0],
            push_constants: Vec::new(),
            referenced_resource_ptrs: vec![rt_ptr, upload_ptr],
            // Non-zero ring offset (the live UE shape): offset > range must
            // still emit the copied CBV at Vulkan offset 0 (Track 3f fix).
            root_buffers: vec![BoundRootBuffer {
                kind: RootBindKind::GraphicsCbv,
                root_param_index: 0,
                resource_ptr: upload_ptr,
                byte_offset: 512,
                range_bytes: 256,
                cpu_data_ptr: unsafe { CBV_BYTES.as_ptr().add(512) } as usize,
            }],
            vertex_buffers: Vec::new(),
            index_buffer: None,
            rtv_resource_ptrs: vec![(0, rt_ptr)],
            dsv_resource_ptr: None,
            root_tables: std::collections::BTreeMap::new(),
            root_sig_rts0_cl: Vec::new(),
        });
        assert_eq!(out.decision, PassEligibilityC::ShadowVerify);
        assert!(out.executed_on_vulkan, "upload CBV snapshot must execute");
        assert_eq!(submits.load(Ordering::Acquire), 1);
        // One shared RT export + one copied CBV import; copy evicted after.
        assert_eq!(export_calls.load(Ordering::Acquire), 1);
        assert!(
            coord.pending_copy_evictions.is_empty(),
            "copied snapshot must be evicted after submit"
        );
        let copy_id = copied_resource_id(upload_ptr, 512);
        assert!(copy_id >= COPY_RESOURCE_ID_BASE);
        {
            let tel = coord.telemetry();
            assert_eq!(tel.shadow_passes, 1);
            assert_eq!(tel.last_error, None);
        }

        coord.detach();
        assert_eq!(live_win32_handle_count(), handles_before);
    }

    #[test]
    fn copied_resource_id_is_stable_and_offset_sensitive() {
        let a = copied_resource_id(0x1234_0000, 0);
        assert_eq!(a, copied_resource_id(0x1234_0000, 0));
        assert_ne!(a, copied_resource_id(0x1234_0000, 4096));
        assert_ne!(a, copied_resource_id(0x5678_0000, 0));
        assert!(a >= COPY_RESOURCE_ID_BASE);
    }

    fn vis_req(frame: u64, name: &str, op: DrawOpKind, args: [u32; 4]) -> PassSubmissionRequest {
        PassSubmissionRequest {
            frame_index: frame,
            pass_name: name.to_owned(),
            pass_path: name.to_owned(),
            pass_signature_override: None,
            pso_ptr: 0x9999,
            pso_hash_override: None,
            op,
            width: 1280,
            height: 720,
            args,
            push_constants: Vec::new(),
            referenced_resource_ptrs: Vec::new(),
            root_buffers: Vec::new(),
            vertex_buffers: Vec::new(),
            index_buffer: None,
            rtv_resource_ptrs: Vec::new(),
            dsv_resource_ptr: None,
            root_tables: std::collections::BTreeMap::new(),
            root_sig_rts0_cl: Vec::new(),
        }
    }

    #[test]
    fn vis_cull_env_gate_defaults_off_and_parses_on_only_for_exact_one() {
        assert!(!RealShaderCutoverConfig::default().vis_cull);
        assert!(!RealShaderCutoverConfig::from_env_fn(|_| None).vis_cull);
        let on = RealShaderCutoverConfig::from_env_fn(|k| {
            (k == ENV_REAL_SHADER_VIS_CULL).then(|| "1".into())
        });
        assert!(on.vis_cull);
        let off = RealShaderCutoverConfig::from_env_fn(|k| {
            (k == ENV_REAL_SHADER_VIS_CULL).then(|| "true".into())
        });
        assert!(!off.vis_cull, "only literal \"1\" enables vis cull");
    }

    #[test]
    fn vis_cull_off_never_culls_and_records_zero_telemetry() {
        // Default OFF: a zero-instance draw with a proven-NONE mask still routes
        // through the normal fail-closed path (unknown PSO here), never culled.
        let (backend, _, submits) = MockPipelineBackend::new();
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut coord = RealShaderPassCoordinator::new(
            enabled_cfg(None),
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        assert!(coord.is_active());
        coord.set_entity_vis_mask(9001, VisMask::NONE);
        coord.bind_pass_to_entity("BasePass", 9001);
        let out = coord.submit_pass(vis_req(1, "BasePass", DrawOpKind::DrawInstanced, [0, 0, 0, 0]));
        assert_eq!(out.vis_cull_reason, None);
        let tel = coord.telemetry();
        assert_eq!(tel.vis_culled_draws, 0);
        assert_eq!(tel.vis_culled_passes, 0);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);
        let json = tel.to_json();
        assert!(json.contains("\"vis_culled_draws\":0"), "{json}");
        assert!(json.contains("\"vis_culled_passes\":0"), "{json}");
        coord.detach();
    }

    #[test]
    fn vis_cull_on_culls_zero_and_proven_none_without_gpu_work() {
        let _lock = HANDLE_TEST_LOCK.lock().unwrap();
        let handles_before = live_win32_handle_count();
        let (backend, _, submits) = MockPipelineBackend::new();
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut cfg = enabled_cfg(None);
        cfg.vis_cull = true;
        let mut coord = RealShaderPassCoordinator::new(
            cfg,
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        assert!(coord.is_active());
        coord.on_present_frame(1);

        // Zero-instance draw: culled before any PSO/policy/backend work.
        let out = coord.submit_pass(vis_req(1, "BasePass", DrawOpKind::DrawInstanced, [3, 0, 0, 0]));
        assert_eq!(out.vis_cull_reason, Some(GpuCullReason::ZeroInstance));
        assert!(!out.executed_on_vulkan && !out.replaced_native);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);

        // Zero dispatch groups: culled to the dispatch counter.
        let out = coord.submit_pass(vis_req(1, "SomeCompute", DrawOpKind::Dispatch, [0, 0, 0, 0]));
        assert_eq!(out.vis_cull_reason, Some(GpuCullReason::ZeroDispatchGroups));

        // Proven-NONE shadow pass bound to an unseen entity: culled.
        coord.set_entity_vis_mask(4242, VisMask::NONE);
        coord.bind_pass_to_entity("VirtualShadowMapCache", 4242);
        let out = coord.submit_pass(vis_req(1, "VirtualShadowMapCache", DrawOpKind::DrawInstanced, [12, 2, 0, 0]));
        assert_eq!(out.vis_cull_reason, Some(GpuCullReason::ProvenInvisiblePass));

        let tel = coord.telemetry();
        assert_eq!(tel.vis_culled_draws, 1);
        assert_eq!(tel.vis_culled_passes, 2);
        assert_eq!(tel.native_fallback_passes, 0, "culls must not count as fallbacks");
        let json = tel.to_json();
        assert!(json.contains("\"vis_culled_draws\":1"), "{json}");
        assert!(json.contains("\"vis_culled_passes\":2"), "{json}");

        // Receipts serialize the truthful cull reason + fallback-free decision.
        let receipts = coord.serialize_receipts_json();
        assert!(receipts.contains("\"cull_reason\":\"zero_instance\""), "{receipts}");
        assert!(receipts.contains("\"cull_reason\":\"zero_dispatch_groups\""), "{receipts}");
        assert!(receipts.contains("\"cull_reason\":\"proven_invisible_pass\""), "{receipts}");
        assert!(receipts.contains("\"fallback_reason\":\"none\""), "{receipts}");
        coord.detach();
        assert_eq!(live_win32_handle_count(), handles_before);
    }

    #[test]
    fn vis_cull_on_never_culls_visible_shadow_slate_sky_water_or_post() {
        let (backend, _, submits) = MockPipelineBackend::new();
        let (exporter, export_calls) = MockResourceExporter::new(TEST_LUID);
        let mut cfg = enabled_cfg(None);
        cfg.vis_cull = true;
        let mut coord = RealShaderPassCoordinator::new(
            cfg,
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        coord.set_entity_vis_mask(7, VisMask::NONE);
        for name in [
            "VirtualShadowMapCache", // shadow pass, mask below set SHADOW
            "SlateDrawWindows",
            "SkyVolumetricCloud",
            "WaterSurface",
            "PostProcessTonemap",
            "LumenReflections",
        ] {
            coord.bind_pass_to_entity(name, 7);
        }
        // Shadow-casting (SHADOW bit) shadow pass: never culled.
        coord.set_entity_vis_mask(7, VisMask::SHADOW);
        let out = coord.submit_pass(vis_req(1, "VirtualShadowMapCache", DrawOpKind::DrawInstanced, [12, 2, 0, 0]));
        assert_eq!(out.vis_cull_reason, None, "shadow-casting pass must keep");

        // Protected categories with a proven-NONE mask: never culled.
        coord.set_entity_vis_mask(7, VisMask::NONE);
        for name in [
            "SlateDrawWindows",
            "SkyVolumetricCloud",
            "WaterSurface",
            "PostProcessTonemap",
            "LumenReflections",
        ] {
            let out = coord.submit_pass(vis_req(1, name, DrawOpKind::DrawInstanced, [6, 1, 0, 0]));
            assert_eq!(out.vis_cull_reason, None, "{name} must never be vis-culled");
        }

        // Visible primary pass: never culled.
        coord.set_entity_vis_mask(7, VisMask::PRIMARY);
        coord.bind_pass_to_entity("BasePass", 7);
        let out = coord.submit_pass(vis_req(1, "BasePass", DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]));
        assert_eq!(out.vis_cull_reason, None);

        let tel = coord.telemetry();
        assert_eq!(tel.vis_culled_draws, 0, "0 false culls required");
        assert_eq!(tel.vis_culled_passes, 0, "0 false culls required");
        // All submissions fell through to the normal fail-closed path (unknown PSO).
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(export_calls.load(Ordering::Acquire), 0);
        coord.detach();
    }

    #[test]
    fn vis_cull_on_culls_duplicate_back_to_back_clear_noop_only() {
        let (backend, _, _) = MockPipelineBackend::new();
        let (exporter, _) = MockResourceExporter::new(TEST_LUID);
        let mut cfg = enabled_cfg(None);
        cfg.vis_cull = true;
        let mut coord = RealShaderPassCoordinator::new(
            cfg,
            Some(Box::new(backend)),
            Some(Box::new(exporter)),
        );
        coord.on_present_frame(3);
        let mut clear = vis_req(3, "SceneClear", DrawOpKind::Dispatch, [8, 8, 1, 0]);
        clear.push_constants = vec![1, 2, 3, 4];
        let first = coord.submit_pass(clear.clone());
        assert_eq!(first.vis_cull_reason, None);
        let dup = coord.submit_pass(clear.clone());
        assert_eq!(dup.vis_cull_reason, Some(GpuCullReason::DuplicateClearNoop));
        // Changed inputs in the same frame are not duplicates.
        let mut other = clear;
        other.push_constants = vec![9, 9, 9, 9];
        let out = coord.submit_pass(other);
        assert_eq!(out.vis_cull_reason, None);
        assert_eq!(coord.telemetry().vis_culled_passes, 1);
        coord.detach();
    }

    #[test]
    fn pass_allowlist_parsing_ranges_lists_pso_prefixes_and_classes() {
        // Unset/empty = all eligible (existing behavior).
        assert!(PassAllowlist::parse(None).allows_all());
        assert!(PassAllowlist::parse(Some("")).allows_all());
        assert!(PassAllowlist::parse(Some("  ")).matches(99, "anything", "sky"));

        // Exact + inclusive range + list sequence numbers.
        let exact = PassAllowlist::parse(Some("seq=0"));
        assert!(exact.matches(0, "pso", "primary"));
        assert!(!exact.matches(1, "pso", "primary"));
        let range = PassAllowlist::parse(Some("seq=0..4"));
        assert!(range.matches(0, "", ""));
        assert!(range.matches(4, "", ""));
        assert!(!range.matches(5, "", ""));
        let list = PassAllowlist::parse(Some("seq=2,5,10"));
        assert!(list.matches(5, "", ""));
        assert!(!list.matches(3, "", ""));
        let bare = PassAllowlist::parse(Some("0..2"));
        assert!(bare.matches(2, "", ""));
        assert!(!bare.matches(3, "", ""));

        // PSO hash prefix (case-insensitive).
        let pso = PassAllowlist::parse(Some("pso=ab12cd"));
        assert!(pso.matches(0, "AB12CD34ef", "primary"));
        assert!(!pso.matches(0, "ab12ce34", "primary"));
        assert!(!pso.matches(0, "", "primary"));

        // Pass-class filter (underscore/hyphen-insensitive).
        let class = PassAllowlist::parse(Some("class=post_process,sky"));
        assert!(class.matches(0, "", "post_process"));
        assert!(class.matches(0, "", "PostProcess"));
        assert!(class.matches(0, "", "sky"));
        assert!(!class.matches(0, "", "primary"));
        assert!(class.matches_request(9, "", "primary", "SkyAtmosphere", "Scene/SkyAtmosphere"));
        assert!(!class.matches_request(9, "", "primary", "Tonemap", "Scene/Tonemap"));

        // Combined clauses AND together (`;` or following key after comma).
        let combo = PassAllowlist::parse(Some("seq=0..4;pso=ab12;class=sky"));
        assert!(combo.matches(3, "ab12ffff", "sky"));
        assert!(!combo.matches(3, "ab12ffff", "primary"));
        assert!(!combo.matches(9, "ab12ffff", "sky"));
        let comma_combo = PassAllowlist::parse(Some("seq=2,pso=ab12"));
        assert!(comma_combo.matches(2, "ab12aa", ""));
        assert!(!comma_combo.matches(2, "zz12aa", ""));

        // Malformed specs fail closed (never match, never silently allow-all).
        for bad in ["seq=abc", "seq=9..2", "pso=", "bogus=1"] {
            let parsed = PassAllowlist::parse(Some(bad));
            assert!(!parsed.is_valid(), "{bad}");
            assert!(!parsed.matches(0, "ab12", "sky"), "{bad}");
        }

        // Env wiring + defaults.
        let cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_PASS_ALLOWLIST => Some("seq=1..2".into()),
            ENV_REAL_SHADER_MIN_VRAM_MB => Some("768".into()),
            ENV_CRASH_BREADCRUMB_PATH => Some("C:/runs/crash-breadcrumb.txt".into()),
            _ => None,
        });
        assert_eq!(cfg.pass_allowlist.raw(), "seq=1..2");
        assert_eq!(cfg.min_vram_mb, 768);
        assert_eq!(
            cfg.crash_breadcrumb_path,
            Some(PathBuf::from("C:/runs/crash-breadcrumb.txt"))
        );
        let defaulted = RealShaderCutoverConfig::from_env_fn(|_| None);
        assert!(defaulted.pass_allowlist.allows_all());
        assert_eq!(defaulted.min_vram_mb, DEFAULT_MIN_VRAM_MB);
    }

    fn shadow_ready_coord(
        cfg: RealShaderCutoverConfig,
    ) -> (RealShaderPassCoordinator, Arc<AtomicUsize>) {
        let (backend, _, submits) = MockPipelineBackend::new();
        let mut coord = RealShaderPassCoordinator::new(cfg, Some(Box::new(backend)), None);
        coord.register_pso(sample_gfx_pso(0x6100, "ab12cd34ef567890")).unwrap();
        for f in 1..=3 {
            coord.on_present_frame_with_world(f, true);
        }
        assert!(coord.is_shadow_ready());
        (coord, submits)
    }

    #[test]
    fn low_vram_headroom_fails_closed_before_any_submit() {
        let mut cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MODE => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES => Some("3".into()),
            ENV_REAL_SHADER_MIN_VRAM_MB => Some("512".into()),
            _ => None,
        });
        cfg.vram_free_mb_override = Some(100);
        let (mut coord, submits) = shadow_ready_coord(cfg);
        coord.on_cl_reset(0x9, 0x6100);
        let out = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out.decision, PassEligibilityC::NativeOnly);
        assert_eq!(out.hardening_reason, Some(HardeningFallbackReason::LowVramHeadroom));
        assert!(!out.executed_on_vulkan);
        assert!(!out.replaced_native);
        assert_eq!(submits.load(Ordering::Acquire), 0, "VRAM guard must block before submit");
        let tel = coord.telemetry();
        assert_eq!(tel.vram_guard_skips, 1);
        assert_eq!(tel.pass_allowlist_filtered, 0);
        assert!(tel.to_json().contains("\"vram_guard_skips\":1"), "{}", tel.to_json());
        let receipts = coord.receipts();
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            receipts[0].hardening_reason,
            Some(HardeningFallbackReason::LowVramHeadroom)
        );
        let json = coord.serialize_receipts_json();
        assert!(json.contains("\"fallback_reason\":\"low_vram_headroom\""), "{json}");
        assert!(json.contains("\"vram_guard_skips\":1"), "{json}");
        coord.detach();
    }

    #[test]
    fn vram_headroom_allow_case_executes_shadow_pass() {
        let mut cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MODE => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES => Some("3".into()),
            _ => None,
        });
        cfg.vram_free_mb_override = Some(4096);
        let (mut coord, submits) = shadow_ready_coord(cfg);
        coord.on_cl_reset(0x9, 0x6100);
        let out = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out.hardening_reason, None);
        assert_eq!(out.decision, PassEligibilityC::ShadowVerify);
        assert!(out.executed_on_vulkan);
        assert_eq!(submits.load(Ordering::Acquire), 1);
        assert_eq!(coord.telemetry().vram_guard_skips, 0);
        coord.detach();
    }

    #[test]
    fn pass_allowlist_filters_outside_passes_with_zero_submits() {
        let mut cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MODE => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES => Some("3".into()),
            ENV_REAL_SHADER_PASS_ALLOWLIST => Some("seq=99".into()),
            _ => None,
        });
        cfg.vram_free_mb_override = Some(4096);
        let (mut coord, submits) = shadow_ready_coord(cfg);
        coord.on_cl_reset(0x9, 0x6100);
        let out = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(out.decision, PassEligibilityC::NativeOnly);
        assert_eq!(
            out.hardening_reason,
            Some(HardeningFallbackReason::PassAllowlistFiltered)
        );
        assert!(!out.executed_on_vulkan);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        let tel = coord.telemetry();
        assert_eq!(tel.pass_allowlist_filtered, 1);
        assert_eq!(tel.vram_guard_skips, 0);
        assert!(
            tel.to_json().contains("\"pass_allowlist_filtered\":1"),
            "{}",
            tel.to_json()
        );
        let json = coord.serialize_receipts_json();
        assert!(
            json.contains("\"fallback_reason\":\"pass_allowlist_filtered\""),
            "{json}"
        );
        coord.detach();
    }

    #[test]
    fn pass_allowlist_seq_counts_from_first_shadow_ready_pass() {
        // Live prove-renderer ladder regression: seq counting used to start at
        // process launch, so `seq=0..1` was spent on pre-settlement passes that
        // could never execute (shadow promotion needs settled world frames).
        // Counting must start at the first shadow-eligible routed pass.
        let mut cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
            ENV_REAL_SHADER_CUTOVER => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MODE => Some("1".into()),
            ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES => Some("3".into()),
            ENV_REAL_SHADER_PASS_ALLOWLIST => Some("seq=0..1".into()),
            _ => None,
        });
        cfg.vram_free_mb_override = Some(4096);
        let (backend, _, submits) = MockPipelineBackend::new();
        let mut coord = RealShaderPassCoordinator::new(cfg, Some(Box::new(backend)), None);
        coord.register_pso(sample_gfx_pso(0x6100, "ab12cd34ef567890")).unwrap();
        coord.on_cl_reset(0x9, 0x6100);
        // Pre-settlement pass: must NOT consume seq 0.
        let pre = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(pre.decision, PassEligibilityC::NativeOnly);
        assert_eq!(pre.hardening_reason, None);
        assert_eq!(submits.load(Ordering::Acquire), 0);
        assert_eq!(coord.telemetry().pass_allowlist_filtered, 0);
        for f in 1..=3 {
            coord.on_present_frame_with_world(f, true);
        }
        assert!(coord.is_shadow_ready());
        let first = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(first.decision, PassEligibilityC::ShadowVerify);
        assert_eq!(first.hardening_reason, None);
        assert_eq!(submits.load(Ordering::Acquire), 1);
        let second = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(second.hardening_reason, None);
        assert_eq!(submits.load(Ordering::Acquire), 2);
        let third = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        assert_eq!(third.hardening_reason, Some(HardeningFallbackReason::PassAllowlistFiltered));
        assert_eq!(third.decision, PassEligibilityC::NativeOnly);
        assert_eq!(submits.load(Ordering::Acquire), 2);
        assert_eq!(coord.telemetry().pass_allowlist_filtered, 1);
        assert_eq!(coord.telemetry().shadow_passes, 2);
        coord.detach();
    }

    #[test]
    fn pass_allowlist_seq_zero_and_pso_prefix_allow_the_shadow_pass() {
        for spec in ["seq=0", "pso=ab12cd", "seq=0..4;pso=AB12CD"] {
            let mut cfg = RealShaderCutoverConfig::from_env_fn(|k| match k {
                ENV_REAL_SHADER_CUTOVER => Some("1".into()),
                ENV_REAL_SHADER_SHADOW_MODE => Some("1".into()),
                ENV_REAL_SHADER_SHADOW_MIN_WORLD_FRAMES => Some("3".into()),
                ENV_REAL_SHADER_PASS_ALLOWLIST => Some(spec.into()),
                _ => None,
            });
            cfg.vram_free_mb_override = Some(4096);
            let (mut coord, submits) = shadow_ready_coord(cfg);
            coord.on_cl_reset(0x9, 0x6100);
            let out = coord.on_cl_draw_or_dispatch(0x9, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
            assert_eq!(out.hardening_reason, None, "spec={spec}");
            assert_eq!(out.decision, PassEligibilityC::ShadowVerify, "spec={spec}");
            assert_eq!(submits.load(Ordering::Acquire), 1, "spec={spec}");
            assert_eq!(coord.telemetry().pass_allowlist_filtered, 0, "spec={spec}");
            coord.detach();
        }
    }

}
