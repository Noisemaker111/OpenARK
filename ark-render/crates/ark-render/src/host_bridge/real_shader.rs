//! Opt-in ASE (UE 4.5) real-shader Vulkan 1.3 pass cutover coordinator.
//!
//! Bridges real UE 4.5 D3D11 shader bytecode into the shared `'ARKV'` ABI v2
//! pass runner (`ark_vk_pipeline.dll`, owned by ASA's `ark-vk-pipeline`) while
//! guaranteeing:
//! - **Default OFF, zero overhead:** nothing loads, hooks, or allocates unless
//!   `ARK_REAL_SHADER_CUTOVER=1` or `-arkrealshader` is explicitly requested.
//! - **DXBC -> SPIR-V locally:** every registered shader is translated with the
//!   verified `dxbc` crate (`dxbc::spirv::translate`) and magic-checked before
//!   it is forwarded across `'ARKV'`.
//! - **Zero-TDR GPU safety (fail-closed, pre-submit):** a pass is submitted only
//!   when 100% of its bound resources are real imported D3D11 shared resources
//!   (non-zero NT handle + matching adapter LUID) already registered with the
//!   backend. Any unbound/unshared/missing binding returns
//!   `NativeOnly(UnboundRealResource)` with **zero** backend submits — the
//!   backend is never even called, so no dummy/scratch resource can reach a
//!   hardware GPU `vkQueueSubmit`.
//! - **Native Slate untouched:** passes targeting Slate/DrawWindows always fail
//!   closed to native D3D11 (`PassPolicyNativeOnly`). The synchronized
//!   `DirectD3d11BeforeSlate` handoff in `d3d11_interop` remains the only path
//!   that presents Vulkan output, and only for `PixelExactCutover` receipts.
//! - **Clean detach:** every imported resource is evicted from the backend
//!   before its handle is dropped, receipts flush to `pass_receipts.json`, and
//!   the pipeline DLL handle is destroyed before the module is unmapped
//!   (`0` leaked Win32 handles).
//!
//! The `'ARKV'` wire structs are **not duplicated**: they are compiled directly
//! from the single source of truth in
//! `asa-render/crates/ark-vk-pipeline/src/abi.rs` (see `arkv_abi` below), so
//! ASE and ASA share byte-exact layout parity guaranteed by that file's
//! compile-time assertions.
//!
//! SPIR-V passthrough (Phase 3 · Track 1): registrations set
//! `ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH` and the `vs_or_cs_dxil`/`ps_dxil` slots
//! carry ASE's locally translated SPIR-V words. The pipeline validates them
//! (`spirv-val` + `OpEntryPoint`/descriptor reflection) and compiles them
//! through the same router/cache path as ASA DXIL. Pass submissions bind the
//! router policy with `SHA-256(vs_spirv || ps_spirv)` (the pipeline's
//! passthrough material hash); receipts keep ASE's FNV-1a `spirv_hash`.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::d3d11_interop::{AseFrameReceipt, D3d11SharedKind, D3d11SharedResourceRef};

// =============================================================================
// 0. Shared `'ARKV'` ABI v2 (single source of truth in asa-render)
// =============================================================================

/// Byte-exact shared `'ARKV'` ABI v2 definitions, compiled directly from
/// `asa-render/crates/ark-vk-pipeline/src/abi.rs` — zero duplicated structs.
#[path = "../../../../../asa-render/crates/ark-vk-pipeline/src/abi.rs"]
pub mod arkv_abi;

pub use arkv_abi::{
    ARK_VK_ERR_ABI_MISMATCH, ARK_VK_ERR_BUFFER_TOO_SMALL, ARK_VK_ERR_EXECUTION,
    ARK_VK_ERR_GPU_INIT, ARK_VK_ERR_INVALID_ARG, ARK_VK_ERR_NO_RECEIPT, ARK_VK_ERR_NULL_PTR,
    ARK_VK_ERR_PANIC, ARK_VK_ERR_PSO_MAP, ARK_VK_ERR_SHADER_TRANSLATE, ARK_VK_ERR_SPIRV_INVALID,
    ARK_VK_ERR_UNBOUND_RESOURCE, ARK_VK_IMPORT_KIND_BUFFER, ARK_VK_IMPORT_KIND_SAMPLER,
    ARK_VK_IMPORT_KIND_TEXTURE_2D, ARK_VK_IMPORT_KIND_TEXTURE_2D_ARRAY,
    ARK_VK_IMPORT_KIND_TEXTURE_3D, ARK_VK_MAX_PUSH_CONST_LEN, ARK_VK_OK,
    ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH, ARK_VK_PSO_KIND_COMPUTE,
    ARK_VK_PSO_KIND_GRAPHICS, ARK_VK_RESOURCE_FLAG_IMPORTED_ID, ARK_VK_RESOURCE_KIND_MASK,
    ARK_VK_RESOURCE_KIND_RENDER_TARGET, ARK_VK_RESOURCE_KIND_SAMPLED_IMAGE,
    ARK_VK_RESOURCE_KIND_SAMPLER, ARK_VK_RESOURCE_KIND_STORAGE_BUFFER,
    ARK_VK_RESOURCE_KIND_STORAGE_IMAGE, ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
    ARK_VK_RESOURCE_KIND_VERTEX_BUFFER, ARK_VK_SYM_ABI_VERSION, ARK_VK_SYM_CREATE,
    ARK_VK_SYM_DESTROY, ARK_VK_SYM_EVICT_RESOURCE, ARK_VK_SYM_IMPORT_RESOURCE,
    ARK_VK_SYM_LAST_RECEIPT, ARK_VK_SYM_LAST_RECEIPT_JSON, ARK_VK_SYM_REGISTER_PSO,
    ARK_VK_SYM_SUBMIT_PASS, ArkVkBoundResourceC, ArkVkOpaqueHandle, ArkVkPassReceiptC,
    ArkVkPassSubmitC, ArkVkPipelineConfigC, ArkVkPsoRegistrationC, ArkVkResourceImportC,
    NativeFallbackReasonC, PASS_RECEIPT_SCHEMA_VERSION, PIPELINE_ABI_MAGIC, PIPELINE_ABI_VERSION,
    PassEligibilityC,
};

/// Opaque handle returned by `ark_vk_pipeline_create`.
pub type ArkVkPipelineHandle = ArkVkOpaqueHandle;

/// SPIR-V stream magic (`0x07230203`, little-endian bytes `03 02 23 07`).
pub const SPIRV_MAGIC: u32 = 0x0723_0203;

// =============================================================================
// 1. Environment Flags & Configuration (Default OFF, Zero Overhead)
// =============================================================================

/// Opt-in env flag enabling ASE real-shader Vulkan cutover (`"1"`).
pub const ENV_REAL_SHADER_CUTOVER: &str = "ARK_REAL_SHADER_CUTOVER";
/// Opt-in command-line switch enabling ASE real-shader Vulkan cutover.
pub const REAL_SHADER_SWITCH: &str = "-arkrealshader";
/// Optional explicit path to `ark_vk_pipeline.dll`.
pub const ENV_VK_PIPELINE_DLL: &str = "ARK_VK_PIPELINE_DLL";
/// Optional JSON receipt output file path (default `<exe_dir>/pass_receipts.json` when enabled).
pub const ENV_REAL_SHADER_RECEIPTS_OUT: &str = "ARK_REAL_SHADER_RECEIPTS_OUT";
/// Optional Vulkan pipeline cache directory forwarded into `ArkVkPipelineConfigC`.
pub const ENV_VK_PIPELINE_CACHE_DIR: &str = "ARK_VK_PIPELINE_CACHE_DIR";
/// Optional Vulkan ICD JSON path forwarded into `ArkVkPipelineConfigC`.
pub const ENV_VK_ICD_PATH: &str = "ARK_VK_ICD_PATH";
/// Optional toggle for GPU device creation inside `ark_vk_pipeline.dll` (`"0"` = routing-only).
pub const ENV_REAL_SHADER_ENABLE_GPU: &str = "ARK_REAL_SHADER_ENABLE_GPU";
/// Optional toggle for SPIR-V validation inside `ark_vk_pipeline.dll` (default on).
pub const ENV_REAL_SHADER_VALIDATE_SPIRV: &str = "ARK_REAL_SHADER_VALIDATE_SPIRV";
/// Explicit opt-in allowing the pipeline to allocate CPU (Lavapipe) scratch only.
/// Forwarded verbatim; the pipeline itself strictly forbids it on hardware GPUs.
pub const ENV_REAL_SHADER_ALLOW_CPU_SCRATCH: &str = "ARK_REAL_SHADER_ALLOW_CPU_SCRATCH";

/// Default sibling DLL file name loaded dynamically via `'ARKV'` C-ABI.
pub const DEFAULT_VK_PIPELINE_DLL_NAME: &str = "ark_vk_pipeline.dll";
/// Default receipt file name written next to the game executable.
pub const DEFAULT_RECEIPTS_NAME: &str = "pass_receipts.json";

const MAX_RETAINED_RECEIPTS: usize = 4096;
const RECEIPT_FLUSH_FRAME_INTERVAL: u64 = 30;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn env_flag_enabled(env_val: Option<&str>) -> bool {
    match env_val.map(str::trim) {
        Some(v) => {
            v == "1"
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
                || v.eq_ignore_ascii_case("on")
        }
        None => false,
    }
}

/// Pure opt-in predicate so default-off gating is unit-testable without
/// mutating process environment or command line.
pub fn real_shader_requested_in(cmdline: &str, env_val: Option<&str>) -> bool {
    if ark_loader_abi::shared::has_switch_in(cmdline, REAL_SHADER_SWITCH) {
        return true;
    }
    env_flag_enabled(env_val)
}

/// Returns `true` ONLY when `ARK_REAL_SHADER_CUTOVER=1` or `-arkrealshader` was requested.
/// When `false`, zero DLLs are loaded and zero coordinator state is allocated.
pub fn requested() -> bool {
    let env_val = std::env::var(ENV_REAL_SHADER_CUTOVER).ok();
    real_shader_requested_in(&crate::command_line(), env_val.as_deref())
}

#[derive(Debug, Clone, PartialEq)]
pub struct AseRealShaderConfig {
    pub enabled: bool,
    pub dll_path: Option<PathBuf>,
    pub receipts_out: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub icd_path: Option<PathBuf>,
    pub enable_gpu: bool,
    pub validate_spirv: bool,
    pub allow_cpu_scratch: bool,
}

impl Default for AseRealShaderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dll_path: None,
            receipts_out: None,
            cache_dir: None,
            icd_path: None,
            enable_gpu: true,
            validate_spirv: true,
            allow_cpu_scratch: false,
        }
    }
}

impl AseRealShaderConfig {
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
        Self {
            enabled: env_flag_enabled(get(ENV_REAL_SHADER_CUTOVER).as_deref()),
            dll_path: non_empty(ENV_VK_PIPELINE_DLL),
            receipts_out: non_empty(ENV_REAL_SHADER_RECEIPTS_OUT),
            cache_dir: non_empty(ENV_VK_PIPELINE_CACHE_DIR),
            icd_path: non_empty(ENV_VK_ICD_PATH),
            enable_gpu: get(ENV_REAL_SHADER_ENABLE_GPU).as_deref() != Some("0"),
            validate_spirv: get(ENV_REAL_SHADER_VALIDATE_SPIRV).as_deref() != Some("0"),
            allow_cpu_scratch: get(ENV_REAL_SHADER_ALLOW_CPU_SCRATCH).as_deref() == Some("1"),
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

/// Resolves `ark_vk_pipeline.dll` (`ARK_VK_PIPELINE_DLL` override or `<exe_dir>/ark_vk_pipeline.dll`).
pub fn resolve_pipeline_dll_path(exe_dir: &Path, env_override: Option<&str>) -> PathBuf {
    if let Some(p) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(p);
        if candidate.is_absolute() {
            return candidate;
        }
        return exe_dir.join(candidate);
    }
    exe_dir.join(DEFAULT_VK_PIPELINE_DLL_NAME)
}

// =============================================================================
// 2. Mockable Backend Trait (real `ark_vk_pipeline.dll` or offline mock)
// =============================================================================

/// Backend abstraction over the `'ARKV'` v2 C-ABI (real DLL or deterministic mock).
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

// =============================================================================
// 3. DXBC -> SPIR-V Translation (verified `dxbc` crate) & Hashing
// =============================================================================

/// PSO pipeline kind for ASE D3D11 shaders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsePsoKind {
    Graphics,
    Compute,
}

impl AsePsoKind {
    #[inline]
    pub const fn to_ark_vk(self) -> u32 {
        match self {
            Self::Graphics => ARK_VK_PSO_KIND_GRAPHICS,
            Self::Compute => ARK_VK_PSO_KIND_COMPUTE,
        }
    }
}

/// Raw shader registration input: real UE 4.5 DXBC containers exactly as the
/// game handed them to D3D11. For `Compute`, `vs_or_cs_dxbc` holds the CS blob
/// and `ps_dxbc` must be empty.
#[derive(Debug, Clone)]
pub struct AseShaderRegistrationInput {
    pub pso_hash: String,
    pub kind: AsePsoKind,
    pub vs_or_cs_dxbc: Vec<u8>,
    pub ps_dxbc: Vec<u8>,
    pub rt_dxgi_formats: Vec<u32>,
    pub dsv_dxgi_format: u32,
    pub sample_count: u32,
}

impl AseShaderRegistrationInput {
    pub fn graphics(pso_hash: impl Into<String>, vs_dxbc: Vec<u8>, ps_dxbc: Vec<u8>) -> Self {
        Self {
            pso_hash: pso_hash.into(),
            kind: AsePsoKind::Graphics,
            vs_or_cs_dxbc: vs_dxbc,
            ps_dxbc,
            rt_dxgi_formats: Vec::new(),
            dsv_dxgi_format: 0,
            sample_count: 1,
        }
    }

    pub fn compute(pso_hash: impl Into<String>, cs_dxbc: Vec<u8>) -> Self {
        Self {
            pso_hash: pso_hash.into(),
            kind: AsePsoKind::Compute,
            vs_or_cs_dxbc: cs_dxbc,
            ps_dxbc: Vec::new(),
            rt_dxgi_formats: Vec::new(),
            dsv_dxgi_format: 0,
            sample_count: 1,
        }
    }
}

/// Result of locally translating one ASE shader registration DXBC -> SPIR-V.
#[derive(Debug, Clone)]
pub struct AseTranslatedShader {
    pub pso_hash: String,
    pub kind: AsePsoKind,
    /// FNV-1a 64-bit hex over the concatenated SPIR-V stage bytes.
    pub spirv_hash: String,
    pub vs_or_cs_spirv: Vec<u8>,
    pub ps_spirv: Vec<u8>,
    /// Descriptor bindings declared by the translated stages (`dxbc::spirv::Binding`).
    pub bindings: Vec<dxbc::spirv::Binding>,
}

/// FNV-1a 64-bit hex (`{:016x}`) — the ASE-local content hash used for PSO/SPIR-V ids.
pub fn fnv1a64_hex(data: &[u8]) -> String {
    format!("{:016x}", dxbc::hash(data))
}

/// SHA-256 hex over `vs_or_cs_spirv || ps_spirv` — the exact material hash the
/// pipeline binds passthrough router policies to (`shader_sha256` on submit).
pub fn spirv_material_sha256_hex(translated: &AseTranslatedShader) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(&translated.vs_or_cs_spirv);
    h.update(&translated.ps_spirv);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn spirv_words_to_le_bytes(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 4);
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// Returns `true` when `bytes` is a well-formed SPIR-V stream (magic + header).
pub fn is_valid_spirv_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 20
        && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == SPIRV_MAGIC
}

/// DXBC shader stage index of a container (`0`=pixel, `1`=vertex, `2`=geometry, `5`=compute).
pub fn dxbc_stage_of(blob: &[u8]) -> Option<usize> {
    dxbc::program(blob).map(|p| p.stage)
}

/// Translates one DXBC container to SPIR-V bytes via the verified `dxbc`
/// translator, verifying the expected stage and the SPIR-V magic. Fail-closed:
/// any error returns `Err` and nothing is forwarded to the backend.
pub fn translate_dxbc_stage(blob: &[u8], expected_stage: usize) -> Result<(Vec<u8>, Vec<dxbc::spirv::Binding>), String> {
    if blob.len() < 32 || &blob[0..4] != b"DXBC" {
        return Err(format!("not a DXBC container ({} bytes)", blob.len()));
    }
    let translated = dxbc::spirv::translate(blob).map_err(|e| format!("DXBC->SPIR-V failed: {}", e.0))?;
    if translated.stage != expected_stage {
        return Err(format!(
            "DXBC stage mismatch: got {}, expected {expected_stage}",
            translated.stage
        ));
    }
    let bytes = spirv_words_to_le_bytes(&translated.words);
    if !is_valid_spirv_bytes(&bytes) {
        return Err("translated SPIR-V failed magic/header validation".to_owned());
    }
    Ok((bytes, translated.bindings))
}

/// Translates a full ASE shader registration (VS+PS graphics or CS compute).
pub fn translate_registration(input: &AseShaderRegistrationInput) -> Result<AseTranslatedShader, String> {
    let pso_hash = if input.pso_hash.trim().is_empty() {
        let mut material = input.vs_or_cs_dxbc.clone();
        material.extend_from_slice(&input.ps_dxbc);
        fnv1a64_hex(&material)
    } else {
        input.pso_hash.clone()
    };
    let (vs_or_cs_spirv, mut bindings) = match input.kind {
        AsePsoKind::Graphics => translate_dxbc_stage(&input.vs_or_cs_dxbc, 1)?,
        AsePsoKind::Compute => translate_dxbc_stage(&input.vs_or_cs_dxbc, 5)?,
    };
    let ps_spirv = match input.kind {
        AsePsoKind::Graphics => {
            if input.ps_dxbc.is_empty() {
                Vec::new()
            } else {
                let (bytes, ps_bindings) = translate_dxbc_stage(&input.ps_dxbc, 0)?;
                bindings.extend(ps_bindings);
                bytes
            }
        }
        AsePsoKind::Compute => {
            if !input.ps_dxbc.is_empty() {
                return Err("compute registration must not carry a pixel shader".to_owned());
            }
            Vec::new()
        }
    };
    let mut spirv_material = vs_or_cs_spirv.clone();
    spirv_material.extend_from_slice(&ps_spirv);
    Ok(AseTranslatedShader {
        pso_hash,
        kind: input.kind,
        spirv_hash: fnv1a64_hex(&spirv_material),
        vs_or_cs_spirv,
        ps_spirv,
        bindings,
    })
}

// =============================================================================
// 4. Slate Guard, Policies & E010 Receipts
// =============================================================================

/// Fail-closed guard ensuring unmodified native UE4 Slate is never intercepted
/// or replaced by real-shader pass cutover (the `DirectD3d11BeforeSlate`
/// handoff owns presentation; Slate itself always draws natively on top).
pub fn is_native_slate_pass(pass_name: &str) -> bool {
    const SLATE_MARKERS: &[&str] = &["slate", "drawwindows", "drawwindow", "backbufferpresent"];
    let name_l = pass_name.to_ascii_lowercase();
    SLATE_MARKERS.iter().any(|m| name_l.contains(m))
}

/// E010 pixel-exact proof metadata bound to a `(pass_signature, pso_hash)` policy.
#[derive(Debug, Clone, PartialEq)]
pub struct AseE010ReceiptSpec {
    pub receipt_hash: String,
    pub pixel_exact: bool,
    pub delta_e_mean: f64,
    pub delta_e_max: f64,
    pub ssim: f64,
    pub failing_tiles: u32,
}

impl AseE010ReceiptSpec {
    pub fn is_pixel_exact_valid(&self) -> Result<(), NativeFallbackReasonC> {
        if self.receipt_hash.is_empty() {
            return Err(NativeFallbackReasonC::MissingE010Receipt);
        }
        let exact = self.pixel_exact
            && self.delta_e_mean == 0.0
            && self.delta_e_max == 0.0
            && (self.ssim - 1.0).abs() <= 1e-12
            && self.failing_tiles == 0;
        if !exact {
            return Err(NativeFallbackReasonC::E010NotPixelExact);
        }
        Ok(())
    }
}

/// Cutover policy authorizing a specific `(pass_signature, pso_hash)` for
/// shadow verification or verified pixel-exact cutover.
#[derive(Debug, Clone, PartialEq)]
pub struct AsePassPolicySpec {
    pub pass_signature: String,
    pub pso_hash: String,
    pub desired_eligibility: PassEligibilityC,
    pub e010_receipt: Option<AseE010ReceiptSpec>,
}

// =============================================================================
// 5. D3D11 Resource Tracking & `'ARKV'` Import Descriptors
// =============================================================================

/// One explicit bound-resource input for an ASE pass submission. `resource_ptr`
/// is the live D3D11 resource pointer previously given to
/// [`AseRealShaderCoordinator::track_resource`] / `import_d3d11_resource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AseBoundResourceInput {
    pub resource_ptr: u64,
    /// Base kind (`ARK_VK_RESOURCE_KIND_*`, without the imported-id flag).
    pub kind: u32,
    pub set: u32,
    pub binding: u32,
    pub array_element: u32,
    pub offset_or_layout: u64,
    pub range_bytes: u64,
}

impl AseBoundResourceInput {
    pub fn new(resource_ptr: u64, kind: u32, set: u32, binding: u32) -> Self {
        Self {
            resource_ptr,
            kind,
            set,
            binding,
            array_element: 0,
            offset_or_layout: 0,
            range_bytes: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct TrackedAseResource {
    resource_id: u64,
    /// Real exported shared-resource reference when imported; `None` = metadata-only.
    shared: Option<D3d11SharedResourceRef>,
    is_shared: bool,
}

/// Builds an `'ARKV'` import descriptor from an exported D3D11 shared-resource
/// reference. `win32_handle == 0` is never produced for a valid reference
/// (the Zero-TDR gate rejects it before this is called).
pub fn build_resource_import_c(
    resource_id: u64,
    generation: u64,
    shared: &D3d11SharedResourceRef,
    usage_flags: u32,
) -> ArkVkResourceImportC {
    let (import_kind, size_bytes) = match shared.kind {
        D3d11SharedKind::Texture2d => (ARK_VK_IMPORT_KIND_TEXTURE_2D, shared.size_bytes),
        D3d11SharedKind::Buffer => (ARK_VK_IMPORT_KIND_BUFFER, shared.size_bytes),
    };
    ArkVkResourceImportC {
        magic: PIPELINE_ABI_MAGIC,
        abi_version: PIPELINE_ABI_VERSION,
        resource_id,
        generation,
        win32_handle: shared.handle_u64,
        adapter_luid: shared.adapter_luid.to_u64(),
        import_kind,
        dxgi_format: shared.dxgi_format,
        width: shared.width,
        height: shared.height,
        depth_or_array_layers: 1,
        mip_levels: 1,
        sample_count: 1,
        usage_flags,
        size_bytes,
        initial_data: core::ptr::null(),
        initial_data_len: 0,
    }
}

// =============================================================================
// 6. Pass Submission, Receipts & Telemetry
// =============================================================================

/// Per-pass submission request routed by [`AseRealShaderCoordinator::submit_pass`].
#[derive(Debug, Clone)]
pub struct AsePassSubmission {
    pub frame_index: u64,
    pub pass_name: String,
    pub pass_signature: String,
    pub pso_hash: String,
    pub width: u32,
    pub height: u32,
    pub dispatch: [u32; 3],
    pub vertex_or_index_count: u32,
    pub instance_count: u32,
    pub push_constants: Vec<u8>,
    pub bound_resources: Vec<AseBoundResourceInput>,
}

impl AsePassSubmission {
    pub fn new(pass_name: impl Into<String>, pass_signature: impl Into<String>, pso_hash: impl Into<String>) -> Self {
        Self {
            frame_index: 0,
            pass_name: pass_name.into(),
            pass_signature: pass_signature.into(),
            pso_hash: pso_hash.into(),
            width: 64,
            height: 64,
            dispatch: [1, 1, 1],
            vertex_or_index_count: 6,
            instance_count: 1,
            push_constants: Vec::new(),
            bound_resources: Vec::new(),
        }
    }
}

/// Outcome returned for each routed/executed ASE pass.
#[derive(Debug, Clone, PartialEq)]
pub struct AsePassOutcome {
    pub decision: PassEligibilityC,
    pub fallback_reason: NativeFallbackReasonC,
    pub executed_on_vulkan: bool,
    pub replaced_native: bool,
    pub vulkan_gpu_ms: f64,
    pub timeline_fence_value: u64,
}

impl AsePassOutcome {
    fn native(reason: NativeFallbackReasonC) -> Self {
        Self {
            decision: PassEligibilityC::NativeOnly,
            fallback_reason: reason,
            executed_on_vulkan: false,
            replaced_native: false,
            vulkan_gpu_ms: 0.0,
            timeline_fence_value: 0,
        }
    }
}

/// Recorded ASE real-shader pass receipt serialized to `pass_receipts.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct AseRealShaderReceipt {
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
    pub signal_fence_value: u64,
    pub imported_resource_count: usize,
}

/// Telemetry counters for the ASE real-shader coordinator.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AseRealShaderTelemetry {
    pub active: bool,
    pub registered_psos: usize,
    pub imported_resources: usize,
    pub cutover_passes: u64,
    pub shadow_passes: u64,
    pub native_fallback_passes: u64,
    pub unbound_real_resource_skips: u64,
    pub total_vulkan_gpu_ms: f64,
    pub last_error: Option<String>,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

impl AseRealShaderTelemetry {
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
            r#"{{"active":{},"registered_psos":{},"imported_resources":{},"cutover_passes":{},"shadow_passes":{},"native_fallback_passes":{},"unbound_real_resource_skips":{},"total_vulkan_gpu_ms":{:.3},"last_error":{}}}"#,
            self.active,
            self.registered_psos,
            self.imported_resources,
            self.cutover_passes,
            self.shadow_passes,
            self.native_fallback_passes,
            self.unbound_real_resource_skips,
            gpu_ms,
            err_json,
        )
    }
}

#[derive(Debug, Clone)]
struct RegisteredAsePso {
    translated: AseTranslatedShader,
    input: AseShaderRegistrationInput,
    backend_accepted: bool,
}

// =============================================================================
// 7. Pure-Rust Mockable `AseRealShaderCoordinator` State Machine
// =============================================================================

pub struct AseRealShaderCoordinator {
    config: AseRealShaderConfig,
    active: bool,
    backend: Option<Box<dyn VkPipelineBackend>>,
    tracked_resources: HashMap<u64, TrackedAseResource>,
    imported_resources: HashMap<u64, u64>, // resource_ptr -> resource_id
    next_resource_id: u64,
    next_generation: u64,
    registered_psos: HashMap<String, RegisteredAsePso>,
    policies: HashMap<(String, String), AsePassPolicySpec>,
    last_frame_receipt: Option<AseFrameReceipt>,
    cutover_passes: u64,
    shadow_passes: u64,
    native_fallback_passes: u64,
    unbound_real_resource_skips: u64,
    total_vulkan_gpu_ms: f64,
    last_error: Option<String>,
    receipts: Vec<AseRealShaderReceipt>,
    receipts_dirty: bool,
    ever_flushed_receipts: bool,
}

impl AseRealShaderCoordinator {
    /// Creates a coordinator with explicit config and an optional `'ARKV'`
    /// backend. Verifies `ark_vk_pipeline_abi_version() == 2` immediately and
    /// fails closed (inactive) on any mismatch or when disabled.
    pub fn new(config: AseRealShaderConfig, backend: Option<Box<dyn VkPipelineBackend>>) -> Self {
        let mut coord = Self {
            config,
            active: false,
            backend: None,
            tracked_resources: HashMap::new(),
            imported_resources: HashMap::new(),
            next_resource_id: 1,
            next_generation: 1,
            registered_psos: HashMap::new(),
            policies: HashMap::new(),
            last_frame_receipt: None,
            cutover_passes: 0,
            shadow_passes: 0,
            native_fallback_passes: 0,
            unbound_real_resource_skips: 0,
            total_vulkan_gpu_ms: 0.0,
            last_error: None,
            receipts: Vec::new(),
            receipts_dirty: false,
            ever_flushed_receipts: false,
        };
        if !coord.config.enabled {
            coord.last_error = Some("ARK_REAL_SHADER_CUTOVER not enabled (fail closed to native D3D11)".into());
            return coord;
        }
        match backend {
            None => {
                coord.last_error = Some("ark_vk_pipeline backend unavailable (fail closed to native D3D11)".into());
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
        coord
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active && self.backend.is_some()
    }

    pub fn set_last_error(&mut self, err: impl Into<String>) {
        self.last_error = Some(err.into());
    }

    pub fn telemetry(&self) -> AseRealShaderTelemetry {
        let accepted = self.registered_psos.values().filter(|p| p.backend_accepted).count();
        AseRealShaderTelemetry {
            active: self.is_active(),
            registered_psos: accepted,
            imported_resources: self.imported_resources.len(),
            cutover_passes: self.cutover_passes,
            shadow_passes: self.shadow_passes,
            native_fallback_passes: self.native_fallback_passes,
            unbound_real_resource_skips: self.unbound_real_resource_skips,
            total_vulkan_gpu_ms: self.total_vulkan_gpu_ms,
            last_error: self.last_error.clone(),
        }
    }

    /// Records the most recent D3D11 `Present` receipt from
    /// `DirectD3d11BeforeSlate` so pass receipts can be correlated with the
    /// per-frame presentation proof in `pass_receipts.json`.
    pub fn record_frame_receipt(&mut self, receipt: AseFrameReceipt) {
        self.last_frame_receipt = Some(receipt);
    }

    #[inline]
    pub fn last_frame_receipt(&self) -> Option<AseFrameReceipt> {
        self.last_frame_receipt
    }

    #[inline]
    pub fn receipts(&self) -> &[AseRealShaderReceipt] {
        &self.receipts
    }

    #[inline]
    pub fn imported_resource_count(&self) -> usize {
        self.imported_resources.len()
    }

    /// Records D3D11 resource metadata WITHOUT importing anything into Vulkan
    /// (lazy import happens in `import_d3d11_resource` for eligible passes).
    pub fn track_resource(&mut self, resource_ptr: u64, is_shared: bool) {
        if resource_ptr == 0 {
            return;
        }
        let entry = self.tracked_resources.entry(resource_ptr).or_insert_with(|| TrackedAseResource {
            resource_id: 0,
            shared: None,
            is_shared,
        });
        entry.is_shared = is_shared;
    }

    /// Configures cutover policy for `(pass_signature, pso_hash)`. If the PSO is
    /// already registered and backend-accepted, the updated policy is not
    /// re-pushed (registration policy is fixed at `register_shader` time);
    /// demotion on execution failure is handled internally.
    pub fn configure_pass_policy(&mut self, policy: AsePassPolicySpec) {
        let key = (policy.pass_signature.clone(), policy.pso_hash.clone());
        self.policies.insert(key, policy);
    }

    /// Translates DXBC -> SPIR-V locally with the verified `dxbc` translator,
    /// then registers the translated stages with the `'ARKV'` backend.
    /// Fail-closed: translation errors and backend rejections leave the PSO
    /// recorded as not backend-accepted, so later passes route `NativeOnly`.
    pub fn register_shader(&mut self, input: AseShaderRegistrationInput) -> Result<AseTranslatedShader, String> {
        let pso_hash_for_map = if input.pso_hash.trim().is_empty() {
            let mut material = input.vs_or_cs_dxbc.clone();
            material.extend_from_slice(&input.ps_dxbc);
            fnv1a64_hex(&material)
        } else {
            input.pso_hash.clone()
        };
        let translated = match translate_registration(&input) {
            Ok(t) => t,
            Err(e) => {
                self.last_error = Some(e.clone());
                // Record the rejection so submit_pass routes deterministically
                // to PipelineCreationFailed instead of UnknownPso. The stored
                // entry needs translated bytes; keep them empty (never submitted).
                let stub = AseTranslatedShader {
                    pso_hash: pso_hash_for_map.clone(),
                    kind: input.kind,
                    spirv_hash: String::new(),
                    vs_or_cs_spirv: Vec::new(),
                    ps_spirv: Vec::new(),
                    bindings: Vec::new(),
                };
                self.registered_psos.insert(
                    pso_hash_for_map,
                    RegisteredAsePso {
                        translated: stub,
                        input,
                        backend_accepted: false,
                    },
                );
                return Err(e);
            }
        };
        let pso_hash = translated.pso_hash.clone();
        self.registered_psos.insert(
            pso_hash.clone(),
            RegisteredAsePso {
                translated: translated.clone(),
                input: input.clone(),
                backend_accepted: false,
            },
        );
        self.push_pso_to_backend(&pso_hash)?;
        Ok(translated)
    }

    /// Returns the translated shader recorded for `pso_hash`, if any.
    pub fn translated_shader(&self, pso_hash: &str) -> Option<&AseTranslatedShader> {
        self.registered_psos.get(pso_hash).map(|p| &p.translated)
    }

    fn push_pso_to_backend(&mut self, pso_hash: &str) -> Result<(), String> {
        if !self.is_active() {
            let msg = "ASE real-shader coordinator inactive".to_owned();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let entry = self
            .registered_psos
            .get(pso_hash)
            .cloned()
            .ok_or_else(|| format!("unknown PSO {pso_hash}"))?;
        let backend = self.backend.as_mut().expect("active coordinator has backend");
        if backend.abi_version() != PIPELINE_ABI_VERSION {
            let msg = format!(
                "ark_vk_pipeline ABI mismatch during register_shader: got {}, expected {PIPELINE_ABI_VERSION}",
                backend.abi_version()
            );
            self.last_error = Some(msg.clone());
            self.active = false;
            return Err(msg);
        }

        let policy = self
            .policies
            .values()
            .find(|p| p.pso_hash == pso_hash)
            .cloned();
        let (pass_sig, desired, e010) = match &policy {
            Some(pol) => (
                pol.pass_signature.as_str(),
                pol.desired_eligibility as u32,
                pol.e010_receipt.as_ref(),
            ),
            None => ("", PassEligibilityC::NativeOnly as u32, None),
        };
        let e010_hash = e010.map(|r| r.receipt_hash.as_str()).unwrap_or("");
        let mut rt_fmts = [0u32; 8];
        let rt_count = entry.input.rt_dxgi_formats.len().min(8);
        rt_fmts[..rt_count].copy_from_slice(&entry.input.rt_dxgi_formats[..rt_count]);

        // `vs_or_cs_dxil`/`ps_dxil` carry ASE's locally translated SPIR-V under
        // `ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH`; backend rejection is fail-closed
        // and recorded, never a GPU submit.
        let desc = ArkVkPsoRegistrationC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            pso_kind: entry.translated.kind.to_ark_vk(),
            rt_count: rt_count as u32,
            rt_dxgi_formats: rt_fmts,
            dsv_dxgi_format: entry.input.dsv_dxgi_format,
            sample_count: entry.input.sample_count.max(1),
            desired_eligibility: desired,
            e010_pixel_exact: u32::from(e010.is_some_and(|r| r.pixel_exact)),
            e010_delta_e_mean: e010.map_or(0.0, |r| r.delta_e_mean),
            e010_delta_e_max: e010.map_or(0.0, |r| r.delta_e_max),
            e010_ssim: e010.map_or(0.0, |r| r.ssim),
            e010_failing_tiles: e010.map_or(0, |r| r.failing_tiles),
            flags: ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH,
            pso_hash_utf8: slice_ptr(pso_hash.as_bytes()),
            pso_hash_len: pso_hash.len() as u64,
            pass_signature_utf8: slice_ptr(pass_sig.as_bytes()),
            pass_signature_len: pass_sig.len() as u64,
            e010_receipt_hash_utf8: slice_ptr(e010_hash.as_bytes()),
            e010_receipt_hash_len: e010_hash.len() as u64,
            vs_or_cs_dxil: slice_ptr(&entry.translated.vs_or_cs_spirv),
            vs_or_cs_dxil_len: entry.translated.vs_or_cs_spirv.len() as u64,
            ps_dxil: slice_ptr(&entry.translated.ps_spirv),
            ps_dxil_len: entry.translated.ps_spirv.len() as u64,
            root_sig_rts0: core::ptr::null(),
            root_sig_rts0_len: 0,
        };
        let rc = backend.register_pso(&desc);
        if rc == ARK_VK_OK {
            if let Some(e) = self.registered_psos.get_mut(pso_hash) {
                e.backend_accepted = true;
            }
            Ok(())
        } else {
            let msg = format!("ark_vk_pipeline_register_pso({pso_hash}) failed rc={rc}");
            self.last_error = Some(msg.clone());
            Err(msg)
        }
    }

    /// Imports a real exported D3D11 shared resource into the `'ARKV'` backend
    /// and returns its assigned `resource_id`. Fail-closed: zero handles,
    /// zero LUIDs, and non-shared resources are rejected before any backend
    /// call, so an imported id always denotes 100% real GPU resources.
    pub fn import_d3d11_resource(
        &mut self,
        resource_ptr: u64,
        shared: D3d11SharedResourceRef,
        usage_flags: u32,
    ) -> Result<u64, String> {
        if resource_ptr == 0 {
            return Err("resource_ptr is null".to_owned());
        }
        if shared.handle_u64 == 0 {
            self.track_resource(resource_ptr, false);
            return Err(format!(
                "resource {resource_ptr:#x} has no exported D3D11 shared handle (unshared)"
            ));
        }
        if shared.adapter_luid.is_zero() {
            return Err(format!("resource {resource_ptr:#x} has zero adapter LUID"));
        }
        if let Some(existing) = self.imported_resources.get(&resource_ptr) {
            return Ok(*existing);
        }
        if !self.is_active() {
            return Err("ASE real-shader coordinator inactive".to_owned());
        }
        let resource_id = self.next_resource_id;
        self.next_resource_id = self.next_resource_id.saturating_add(1);
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        let desc = build_resource_import_c(resource_id, generation, &shared, usage_flags);
        let rc = {
            let backend = self.backend.as_mut().expect("active coordinator has backend");
            backend.import_resource(&desc)
        };
        if rc != ARK_VK_OK {
            let msg = format!("ark_vk_pipeline_import_resource({resource_ptr:#x}) failed rc={rc}");
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        self.tracked_resources.insert(
            resource_ptr,
            TrackedAseResource {
                resource_id,
                shared: Some(shared),
                is_shared: true,
            },
        );
        self.imported_resources.insert(resource_ptr, resource_id);
        Ok(resource_id)
    }

    /// Evicts one imported resource from the backend and forgets it locally.
    pub fn evict_resource(&mut self, resource_ptr: u64) {
        if let Some(resource_id) = self.imported_resources.remove(&resource_ptr) {
            if let Some(backend) = self.backend.as_mut() {
                let _ = backend.evict_resource(resource_id);
            }
        }
        self.tracked_resources.remove(&resource_ptr);
    }

    /// Zero-TDR safety gate: every bound resource must already be a real
    /// imported D3D11 shared resource (non-zero handle, non-zero LUID,
    /// backend-registered). Returns the imported ids in input order, or
    /// `None` when any binding is unbound — in which case the caller must
    /// NOT submit (0 backend calls).
    fn resolve_bound_resources(&self, bound: &[AseBoundResourceInput]) -> Option<Vec<u64>> {
        if bound.is_empty() {
            return None;
        }
        let mut ids = Vec::with_capacity(bound.len());
        for input in bound {
            let tracked = self.tracked_resources.get(&input.resource_ptr)?;
            if !tracked.is_shared {
                return None;
            }
            let shared = tracked.shared.as_ref()?;
            if shared.handle_u64 == 0 || shared.adapter_luid.is_zero() {
                return None;
            }
            if !self.imported_resources.contains_key(&input.resource_ptr) {
                return None;
            }
            ids.push(tracked.resource_id);
        }
        Some(ids)
    }

    /// Routes one ASE pass: Slate/inactive/unknown/unproven/unbound passes fail
    /// closed to native D3D11 with zero Vulkan submits; only fully-bound,
    /// policy-authorized passes reach the `'ARKV'` backend.
    pub fn submit_pass(&mut self, req: AsePassSubmission) -> AsePassOutcome {
        // 1. Native Slate guard: unmodified UE4 Slate always draws on top.
        if is_native_slate_pass(&req.pass_name) {
            return self.record_native_fallback(&req, NativeFallbackReasonC::PassPolicyNativeOnly);
        }
        // 2. Inactive / backend missing / ABI mismatch -> fail closed.
        if !self.is_active() {
            return self.record_native_fallback(&req, NativeFallbackReasonC::ExecutionFailed);
        }
        // 3. Unknown or backend-rejected PSO -> fail closed, zero submits.
        let Some(entry) = self.registered_psos.get(&req.pso_hash).cloned() else {
            return self.record_native_fallback(&req, NativeFallbackReasonC::UnknownPso);
        };
        if !entry.backend_accepted {
            return self.record_native_fallback(&req, NativeFallbackReasonC::PipelineCreationFailed);
        }
        // 4. Policy gate: explicit ShadowVerify or verified PixelExactCutover only.
        let key = (req.pass_signature.clone(), req.pso_hash.clone());
        let Some(policy) = self.policies.get(&key).cloned().or_else(|| {
            self.policies
                .values()
                .find(|p| p.pso_hash == req.pso_hash && p.pass_signature == req.pass_signature)
                .cloned()
        }) else {
            return self.record_native_fallback(&req, NativeFallbackReasonC::MissingE010Receipt);
        };
        match policy.desired_eligibility {
            PassEligibilityC::NativeOnly => {
                return self.record_native_fallback(&req, NativeFallbackReasonC::PassPolicyNativeOnly);
            }
            PassEligibilityC::PixelExactCutover => {
                let Some(ref e010) = policy.e010_receipt else {
                    return self.record_native_fallback(&req, NativeFallbackReasonC::MissingE010Receipt);
                };
                if let Err(reason) = e010.is_pixel_exact_valid() {
                    return self.record_native_fallback(&req, reason);
                }
            }
            PassEligibilityC::ShadowVerify => {}
        }

        // 5. ZERO-TDR GATE (client-side, pre-submit): 100% of bindings must be
        //    real imported resources. On failure the backend is never called.
        let Some(imported_ids) = self.resolve_bound_resources(&req.bound_resources) else {
            self.unbound_real_resource_skips = self.unbound_real_resource_skips.saturating_add(1);
            return self.record_native_fallback(&req, NativeFallbackReasonC::UnboundRealResource);
        };
        let imported_count = imported_ids.len();
        let bound_c: Vec<ArkVkBoundResourceC> = req
            .bound_resources
            .iter()
            .zip(imported_ids.iter())
            .map(|(input, resource_id)| {
                ArkVkBoundResourceC::imported(
                    input.kind,
                    input.set,
                    input.binding,
                    input.array_element,
                    *resource_id,
                    input.offset_or_layout,
                    input.range_bytes,
                )
            })
            .collect();

        // 6. Submit over `'ARKV'` and validate the receipt strictly.
        // The pipeline binds passthrough policies to SHA-256(spirv material),
        // so submit that (not ASE's FNV receipt hash) as `shader_sha256`.
        let shader_sha = spirv_material_sha256_hex(&entry.translated);
        let push_len = req.push_constants.len().min(ARK_VK_MAX_PUSH_CONST_LEN);
        let submit = ArkVkPassSubmitC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            frame_index: req.frame_index,
            pass_kind: entry.translated.kind.to_ark_vk(),
            width: req.width.max(1),
            height: req.height.max(1),
            dispatch_x: req.dispatch[0].max(1),
            dispatch_y: req.dispatch[1].max(1),
            dispatch_z: req.dispatch[2].max(1),
            vertex_or_index_count: req.vertex_or_index_count,
            instance_count: req.instance_count.max(1),
            wait_timeline_value: 0,
            signal_timeline_value: 0,
            pass_name_utf8: slice_ptr(req.pass_name.as_bytes()),
            pass_name_len: req.pass_name.len() as u64,
            pass_signature_utf8: slice_ptr(req.pass_signature.as_bytes()),
            pass_signature_len: req.pass_signature.len() as u64,
            pso_hash_utf8: slice_ptr(req.pso_hash.as_bytes()),
            pso_hash_len: req.pso_hash.len() as u64,
            shader_sha256_utf8: slice_ptr(shader_sha.as_bytes()),
            shader_sha256_len: shader_sha.len() as u64,
            push_constants: slice_ptr(&req.push_constants[..push_len]),
            push_constants_len: push_len as u64,
            bound_resources: if bound_c.is_empty() {
                core::ptr::null()
            } else {
                bound_c.as_ptr()
            },
            bound_resource_count: bound_c.len() as u32,
            _pad0: 0,
        };
        let mut receipt_c = ArkVkPassReceiptC::default();
        let rc = {
            let backend = self.backend.as_mut().expect("active coordinator has backend");
            backend.submit_pass(&submit, &mut receipt_c)
        };

        // Backend-side Zero-TDR rejection (defense in depth): record cleanly
        // as NativeOnly(UnboundRealResource) with no last_error, no execution.
        if rc == ARK_VK_ERR_UNBOUND_RESOURCE {
            self.unbound_real_resource_skips = self.unbound_real_resource_skips.saturating_add(1);
            self.push_receipt(AseRealShaderReceipt {
                frame_index: req.frame_index,
                pass_name: req.pass_name.clone(),
                pass_signature: req.pass_signature.clone(),
                pso_hash: req.pso_hash.clone(),
                spirv_hash: entry.translated.spirv_hash.clone(),
                e010_receipt_hash: None,
                decision: PassEligibilityC::NativeOnly,
                fallback_reason: NativeFallbackReasonC::UnboundRealResource,
                executed_on_vulkan: false,
                replaced_native: false,
                vulkan_gpu_ms: 0.0,
                signal_fence_value: 0,
                imported_resource_count: imported_count,
            });
            return AsePassOutcome::native(NativeFallbackReasonC::UnboundRealResource);
        }
        if rc != ARK_VK_OK
            || receipt_c.magic != PIPELINE_ABI_MAGIC
            || receipt_c.abi_version != PIPELINE_ABI_VERSION
        {
            self.demote_policy(&key);
            self.last_error = Some(format!(
                "ark_vk_pipeline_submit_pass({}) failed rc={rc} (magic={:#x}, abi={})",
                req.pass_name, receipt_c.magic, receipt_c.abi_version
            ));
            return self.record_native_fallback(&req, NativeFallbackReasonC::ExecutionFailed);
        }

        let decision = PassEligibilityC::from_u32(receipt_c.decision).unwrap_or(PassEligibilityC::NativeOnly);
        let fallback_reason =
            NativeFallbackReasonC::from_u32(receipt_c.fallback_reason).unwrap_or(NativeFallbackReasonC::ExecutionFailed);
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
                self.total_vulkan_gpu_ms += gpu_ms;
            }
            _ => {
                self.native_fallback_passes += 1;
            }
        }
        let effective_fence = if executed_on_vulkan {
            receipt_c.timeline_fence_value
        } else {
            0
        };
        let spirv_from_receipt = c_str_from_fixed(&receipt_c.spirv_hash);
        let e010_str = c_str_from_fixed(&receipt_c.e010_receipt_hash);
        self.push_receipt(AseRealShaderReceipt {
            frame_index: req.frame_index,
            pass_name: req.pass_name.clone(),
            pass_signature: req.pass_signature.clone(),
            pso_hash: req.pso_hash.clone(),
            spirv_hash: if spirv_from_receipt.is_empty() {
                entry.translated.spirv_hash.clone()
            } else {
                spirv_from_receipt
            },
            e010_receipt_hash: (!e010_str.is_empty()).then_some(e010_str),
            decision,
            fallback_reason,
            executed_on_vulkan,
            replaced_native,
            vulkan_gpu_ms: gpu_ms,
            signal_fence_value: effective_fence,
            imported_resource_count: imported_count,
        });
        AsePassOutcome {
            decision,
            fallback_reason,
            executed_on_vulkan,
            replaced_native,
            vulkan_gpu_ms: gpu_ms,
            timeline_fence_value: effective_fence,
        }
    }

    fn demote_policy(&mut self, key: &(String, String)) {
        if let Some(pol) = self.policies.get_mut(key) {
            pol.desired_eligibility = PassEligibilityC::NativeOnly;
            pol.e010_receipt = None;
        }
    }

    fn record_native_fallback(
        &mut self,
        req: &AsePassSubmission,
        reason: NativeFallbackReasonC,
    ) -> AsePassOutcome {
        self.native_fallback_passes = self.native_fallback_passes.saturating_add(1);
        let spirv_hash = self
            .registered_psos
            .get(&req.pso_hash)
            .map(|p| p.translated.spirv_hash.clone())
            .unwrap_or_default();
        self.push_receipt(AseRealShaderReceipt {
            frame_index: req.frame_index,
            pass_name: req.pass_name.clone(),
            pass_signature: req.pass_signature.clone(),
            pso_hash: req.pso_hash.clone(),
            spirv_hash,
            e010_receipt_hash: None,
            decision: PassEligibilityC::NativeOnly,
            fallback_reason: reason,
            executed_on_vulkan: false,
            replaced_native: false,
            vulkan_gpu_ms: 0.0,
            signal_fence_value: 0,
            imported_resource_count: 0,
        });
        AsePassOutcome::native(reason)
    }

    fn push_receipt(&mut self, receipt: AseRealShaderReceipt) {
        if self.receipts.len() >= MAX_RETAINED_RECEIPTS {
            self.receipts.remove(0);
        }
        self.receipts.push(receipt);
        self.receipts_dirty = true;
    }

    /// Present-frame boundary: periodic atomic `pass_receipts.json` flush.
    pub fn on_present_frame(&mut self, frame_index: u64) {
        let should_flush =
            self.receipts_dirty && (!self.ever_flushed_receipts || frame_index % RECEIPT_FLUSH_FRAME_INTERVAL == 0);
        if should_flush {
            if let Some(path) = self.config.receipts_out.clone() {
                if self.flush_receipts_to_path(&path).is_ok() {
                    self.receipts_dirty = false;
                    self.ever_flushed_receipts = true;
                }
            }
        }
    }

    pub fn serialize_receipts_json(&self) -> String {
        let tel = self.telemetry();
        let mut out = String::with_capacity(512 + self.receipts.len() * 220);
        out.push_str("{\n");
        out.push_str(&format!("  \"schema_version\": {PASS_RECEIPT_SCHEMA_VERSION},\n"));
        out.push_str("  \"engine\": \"ase-ue45\",\n");
        out.push_str(&format!("  \"abi_version\": {PIPELINE_ABI_VERSION},\n"));
        out.push_str(&format!("  \"telemetry\": {},\n", tel.to_json()));
        match &self.last_frame_receipt {
            Some(frame) => out.push_str(&format!("  \"ase_frame_receipt\": {},\n", frame.pass_receipt_json())),
            None => out.push_str("  \"ase_frame_receipt\": null,\n"),
        }
        out.push_str("  \"receipts\": [");
        for (idx, r) in self.receipts.iter().enumerate() {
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
            out.push_str(&format!(
                "\n    {{\"frame_index\":{},\"pass_name\":\"{}\",\"pass_signature\":\"{}\",\"pso_hash\":\"{}\",\"spirv_hash\":\"{}\",\"e010_receipt_hash\":{},\"decision\":\"{}\",\"fallback_reason\":\"{}\",\"executed_on_vulkan\":{},\"replaced_native\":{},\"vulkan_gpu_ms\":{:.3},\"signal_fence_value\":{},\"imported_resource_count\":{}}}",
                r.frame_index,
                json_escape(&r.pass_name),
                json_escape(&r.pass_signature),
                json_escape(&r.pso_hash),
                json_escape(&r.spirv_hash),
                e010_json,
                r.decision.as_str(),
                r.fallback_reason.as_str(),
                r.executed_on_vulkan,
                r.replaced_native,
                gpu_ms,
                r.signal_fence_value,
                r.imported_resource_count,
            ));
        }
        if !self.receipts.is_empty() {
            out.push('\n');
        }
        out.push_str("  ]\n}\n");
        out
    }

    /// Atomically writes `pass_receipts.json` (temp file + rename, like ASA).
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
                .unwrap_or(DEFAULT_RECEIPTS_NAME),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        let json = self.serialize_receipts_json();
        {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }
        let _ = fs::remove_file(path);
        fs::rename(&tmp_path, path)?;
        Ok(self.receipts.len())
    }

    /// Evicts every imported backend resource (`0` leaked handles/ids).
    pub fn reset_resources(&mut self) {
        let mut ids: Vec<u64> = self.imported_resources.drain().map(|(_, id)| id).collect();
        ids.sort_unstable();
        if let Some(backend) = self.backend.as_mut() {
            for id in ids {
                let _ = backend.evict_resource(id);
            }
        }
        self.tracked_resources.clear();
    }

    /// Flushes receipts, evicts all imports, and shuts down the backend.
    /// Idempotent; `Drop` calls it, so dropping the coordinator never leaks.
    pub fn detach(&mut self) {
        if self.receipts_dirty {
            if let Some(path) = self.config.receipts_out.clone() {
                let _ = self.flush_receipts_to_path(&path);
                self.receipts_dirty = false;
            }
        }
        self.reset_resources();
        if let Some(mut backend) = self.backend.take() {
            backend.shutdown();
        }
        self.active = false;
    }
}

impl Drop for AseRealShaderCoordinator {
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

fn c_str_from_fixed(buf: &[u8]) -> String {
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..nul]).into_owned()
}

// =============================================================================
// 8. Global Singleton & Lifecycle (wired from host_bridge install/deactivate)
// =============================================================================

static REAL_SHADER_ACTIVE: AtomicBool = AtomicBool::new(false);
static GLOBAL_COORDINATOR: Mutex<Option<AseRealShaderCoordinator>> = Mutex::new(None);
static LAST_INIT_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// 1-instruction atomic fast-path (`0` overhead when not opted in).
#[inline]
pub fn is_active() -> bool {
    REAL_SHADER_ACTIVE.load(Ordering::Acquire)
}

/// Telemetry snapshot for `host_bridge` logging (`last_error` surfaced on init failure).
pub fn telemetry_snapshot() -> AseRealShaderTelemetry {
    let guard = lock_recover(&GLOBAL_COORDINATOR);
    if let Some(coord) = guard.as_ref() {
        coord.telemetry()
    } else {
        let last_error = lock_recover(&LAST_INIT_ERROR).clone();
        AseRealShaderTelemetry {
            active: false,
            last_error,
            ..AseRealShaderTelemetry::default()
        }
    }
}

/// Opt-in attach invoked from `host_bridge::install()` alongside the existing
/// `DirectD3d11BeforeSlate` handoff (which is left completely untouched).
/// Default OFF = zero-overhead no-op; any load/ABI failure fails closed to
/// stock D3D11 with the error recorded in telemetry.
#[cfg(windows)]
pub fn attach_from_env(exe_dir: &Path) -> bool {
    let mut cfg = AseRealShaderConfig::from_env();
    cfg.enabled = requested();
    if !cfg.enabled {
        return false;
    }
    if cfg.receipts_out.is_none() {
        cfg.receipts_out = Some(exe_dir.join(DEFAULT_RECEIPTS_NAME));
    }
    let dll_path = resolve_pipeline_dll_path(exe_dir, std::env::var(ENV_VK_PIPELINE_DLL).ok().as_deref());
    match ArkVkPipelineDll::load(&dll_path, &cfg) {
        Ok(dll) => {
            let coord = AseRealShaderCoordinator::new(cfg, Some(Box::new(dll)));
            let ok = coord.is_active();
            let err = coord.telemetry().last_error;
            *lock_recover(&LAST_INIT_ERROR) = err.clone();
            *lock_recover(&GLOBAL_COORDINATOR) = Some(coord);
            REAL_SHADER_ACTIVE.store(ok, Ordering::Release);
            if ok {
                crate::log(&format!(
                    "host_bridge: ASE real-shader cutover armed ('ARKV' ABI v{PIPELINE_ABI_VERSION}, dll={})",
                    dll_path.display()
                ));
            } else if let Some(msg) = err {
                crate::log(&format!("host_bridge: ASE real-shader cutover disabled ({msg}); stock D3D11 preserved"));
            }
            ok
        }
        Err(err) => {
            *lock_recover(&LAST_INIT_ERROR) = Some(err.clone());
            REAL_SHADER_ACTIVE.store(false, Ordering::Release);
            crate::log(&format!(
                "host_bridge: ASE real-shader cutover fail-closed ({err}); stock D3D11 preserved"
            ));
            false
        }
    }
}

#[cfg(not(windows))]
pub fn attach_from_env(_exe_dir: &Path) -> bool {
    if requested() {
        *lock_recover(&LAST_INIT_ERROR) =
            Some("ark_vk_pipeline.dll loading is Windows-only (fail closed)".to_owned());
    }
    false
}

/// Clean teardown invoked from `host_bridge::on_deactivate()`.
pub fn detach_global() {
    REAL_SHADER_ACTIVE.store(false, Ordering::Release);
    if let Some(mut coord) = lock_recover(&GLOBAL_COORDINATOR).take() {
        coord.detach();
    }
    *lock_recover(&LAST_INIT_ERROR) = None;
}

// =============================================================================
// 9. Windows Dynamic `'ARKV'` DLL Loader (fail-closed, ABI v2 verified)
// =============================================================================

#[cfg(windows)]
mod win_live {
    use std::ffi::CStr;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    use super::{
        ARK_VK_ERR_BUFFER_TOO_SMALL, ARK_VK_ERR_NULL_PTR, ARK_VK_OK, ARK_VK_SYM_ABI_VERSION,
        ARK_VK_SYM_CREATE, ARK_VK_SYM_DESTROY, ARK_VK_SYM_EVICT_RESOURCE,
        ARK_VK_SYM_IMPORT_RESOURCE, ARK_VK_SYM_LAST_RECEIPT, ARK_VK_SYM_LAST_RECEIPT_JSON,
        ARK_VK_SYM_REGISTER_PSO, ARK_VK_SYM_SUBMIT_PASS, ArkVkPassReceiptC, ArkVkPassSubmitC,
        ArkVkPipelineConfigC, ArkVkPipelineHandle, ArkVkPsoRegistrationC, ArkVkResourceImportC,
        AseRealShaderConfig, PIPELINE_ABI_MAGIC, PIPELINE_ABI_VERSION, VkPipelineBackend,
        slice_ptr,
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

    unsafe fn proc_addr(
        module: HMODULE,
        name: &'static CStr,
    ) -> Result<*const core::ffi::c_void, String> {
        match unsafe { GetProcAddress(module, name.as_ptr().cast::<u8>()) } {
            Some(f) => Ok(f as *const core::ffi::c_void),
            None => Err(format!(
                "ark_vk_pipeline.dll missing required export {}",
                name.to_string_lossy()
            )),
        }
    }

    /// Fail-closed dynamic loader for `ark_vk_pipeline.dll` (`'ARKV'` v2).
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
        module: HMODULE,
    }

    // SAFETY: `HMODULE` and C-ABI function pointers are immutable process-wide handles;
    // the pipeline handle synchronizes internally.
    unsafe impl Send for ArkVkPipelineDll {}

    impl ArkVkPipelineDll {
        pub fn load(path: &Path, cfg: &AseRealShaderConfig) -> Result<Self, String> {
            if !path.is_file() {
                return Err(format!("ark_vk_pipeline.dll not found at {}", path.display()));
            }
            let wide_path = crate::ue::wide(&path.to_string_lossy());
            let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
            if module.is_null() {
                let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
                return Err(format!(
                    "LoadLibraryW({}) failed (win32 error {err})",
                    path.display()
                ));
            }
            let opened = Self::open(module, cfg);
            match opened {
                Ok(dll) => Ok(dll),
                Err(e) => {
                    unsafe { FreeLibrary(module) };
                    Err(e)
                }
            }
        }

        fn open(module: HMODULE, cfg: &AseRealShaderConfig) -> Result<Self, String> {
            let abi_version_fn: AbiVersionFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_ABI_VERSION)?) };
            let actual = unsafe { abi_version_fn() };
            if actual != PIPELINE_ABI_VERSION {
                return Err(format!(
                    "ark_vk_pipeline ABI mismatch: got {actual}, expected {PIPELINE_ABI_VERSION}"
                ));
            }
            let create_fn: CreateFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_CREATE)?) };
            let register_pso_fn: RegisterPsoFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_REGISTER_PSO)?) };
            let import_resource_fn: ImportResourceFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_IMPORT_RESOURCE)?) };
            let evict_resource_fn: EvictResourceFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_EVICT_RESOURCE)?) };
            let submit_pass_fn: SubmitPassFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_SUBMIT_PASS)?) };
            let last_receipt_fn: LastReceiptFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_LAST_RECEIPT)?) };
            let last_receipt_json_fn: LastReceiptJsonFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_LAST_RECEIPT_JSON)?) };
            let destroy_fn: DestroyFn =
                unsafe { core::mem::transmute(proc_addr(module, ARK_VK_SYM_DESTROY)?) };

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
                allow_cpu_scratch: u32::from(cfg.allow_cpu_scratch),
                _pad0: 0,
            };
            let mut handle: *mut ArkVkPipelineHandle = core::ptr::null_mut();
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
                module,
            })
        }
    }

    impl VkPipelineBackend for ArkVkPipelineDll {
        fn abi_version(&self) -> u32 {
            unsafe { (self.abi_version_fn)() }
        }

        fn register_pso(&mut self, desc: &ArkVkPsoRegistrationC) -> i32 {
            if self.handle.is_null() {
                return ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.register_pso_fn)(self.handle, desc) }
        }

        fn import_resource(&mut self, desc: &ArkVkResourceImportC) -> i32 {
            if self.handle.is_null() {
                return ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.import_resource_fn)(self.handle, desc) }
        }

        fn evict_resource(&mut self, resource_id: u64) -> i32 {
            if self.handle.is_null() {
                return ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.evict_resource_fn)(self.handle, resource_id) }
        }

        fn submit_pass(
            &mut self,
            submit: &ArkVkPassSubmitC,
            out_receipt: &mut ArkVkPassReceiptC,
        ) -> i32 {
            if self.handle.is_null() {
                return ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.submit_pass_fn)(self.handle, submit, out_receipt) }
        }

        fn last_receipt(&self, out_receipt: &mut ArkVkPassReceiptC) -> i32 {
            if self.handle.is_null() {
                return ARK_VK_ERR_NULL_PTR;
            }
            unsafe { (self.last_receipt_fn)(self.handle, out_receipt) }
        }

        fn last_receipt_json(&self) -> Result<String, i32> {
            if self.handle.is_null() {
                return Err(ARK_VK_ERR_NULL_PTR);
            }
            let mut buf = vec![0u8; 4096];
            let mut written = 0usize;
            let mut rc = unsafe {
                (self.last_receipt_json_fn)(self.handle, buf.as_mut_ptr(), buf.len(), &mut written)
            };
            if rc == ARK_VK_ERR_BUFFER_TOO_SMALL && written > buf.len() && written <= 1024 * 1024 {
                buf.resize(written, 0);
                rc = unsafe {
                    (self.last_receipt_json_fn)(self.handle, buf.as_mut_ptr(), buf.len(), &mut written)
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
                self.handle = core::ptr::null_mut();
                unsafe {
                    let _ = (self.destroy_fn)(h);
                }
            }
        }
    }

    impl Drop for ArkVkPipelineDll {
        fn drop(&mut self) {
            self.shutdown();
            if !self.module.is_null() {
                unsafe { FreeLibrary(self.module) };
                self.module = core::ptr::null_mut();
            }
        }
    }
}

#[cfg(windows)]
pub use win_live::ArkVkPipelineDll;

// =============================================================================
// 10. Offline Unit Tests (mock backend, synthetic DXBC, zero-hardware-GPU)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_bridge::abi::AdapterLuid;
    use crate::host_bridge::d3d11_interop::{
        AcquiredBackbufferIdentity, AsePresentMode, D3d11SlateSurfaceDesc, ExportedD3d11Surface,
        FallbackReason, PresentOutcome, SharedVulkanSceneSurface, VulkanCompletionStatus,
        live_win32_handle_count,
    };
    use std::mem::{offset_of, size_of};

    // -- Mock `'ARKV'` backend -------------------------------------------------

    #[derive(Debug, Clone)]
    struct MockPsoRecord {
        pso_hash: String,
        vs_magic: u32,
        vs_len: usize,
        ps_len: usize,
        desired_eligibility: u32,
    }

    #[derive(Debug)]
    struct MockVkBackend {
        abi: u32,
        register_rc: i32,
        import_rc: i32,
        submit_rc: i32,
        registered: Vec<MockPsoRecord>,
        imported: Vec<u64>,
        evicted: Vec<u64>,
        submit_calls: usize,
        shutdown_calls: usize,
        receipt_decision: u32,
        receipt_executed: u32,
        receipt_replaced: u32,
        receipt_gpu_ms: f64,
    }

    impl Default for MockVkBackend {
        fn default() -> Self {
            Self {
                abi: PIPELINE_ABI_VERSION,
                register_rc: ARK_VK_OK,
                import_rc: ARK_VK_OK,
                submit_rc: ARK_VK_OK,
                registered: Vec::new(),
                imported: Vec::new(),
                evicted: Vec::new(),
                submit_calls: 0,
                shutdown_calls: 0,
                receipt_decision: PassEligibilityC::PixelExactCutover as u32,
                receipt_executed: 1,
                receipt_replaced: 1,
                receipt_gpu_ms: 1.5,
            }
        }
    }

    unsafe fn copy_slice(ptr: *const u8, len: u64) -> Vec<u8> {
        if ptr.is_null() || len == 0 {
            return Vec::new();
        }
        unsafe { core::slice::from_raw_parts(ptr, len as usize) }.to_vec()
    }

    unsafe fn copy_utf8(ptr: *const u8, len: u64) -> String {
        String::from_utf8_lossy(&unsafe { copy_slice(ptr, len) }).into_owned()
    }

    impl VkPipelineBackend for MockVkBackend {
        fn abi_version(&self) -> u32 {
            self.abi
        }

        fn register_pso(&mut self, desc: &ArkVkPsoRegistrationC) -> i32 {
            let vs = unsafe { copy_slice(desc.vs_or_cs_dxil, desc.vs_or_cs_dxil_len) };
            let vs_magic = if vs.len() >= 4 {
                u32::from_le_bytes([vs[0], vs[1], vs[2], vs[3]])
            } else {
                0
            };
            self.registered.push(MockPsoRecord {
                pso_hash: unsafe { copy_utf8(desc.pso_hash_utf8, desc.pso_hash_len) },
                vs_magic,
                vs_len: vs.len(),
                ps_len: desc.ps_dxil_len as usize,
                desired_eligibility: desc.desired_eligibility,
            });
            self.register_rc
        }

        fn import_resource(&mut self, desc: &ArkVkResourceImportC) -> i32 {
            if self.import_rc == ARK_VK_OK {
                self.imported.push(desc.resource_id);
            }
            self.import_rc
        }

        fn evict_resource(&mut self, resource_id: u64) -> i32 {
            self.evicted.push(resource_id);
            ARK_VK_OK
        }

        fn submit_pass(
            &mut self,
            _submit: &ArkVkPassSubmitC,
            out_receipt: &mut ArkVkPassReceiptC,
        ) -> i32 {
            self.submit_calls += 1;
            if self.submit_rc == ARK_VK_ERR_UNBOUND_RESOURCE {
                *out_receipt = ArkVkPassReceiptC {
                    magic: PIPELINE_ABI_MAGIC,
                    abi_version: PIPELINE_ABI_VERSION,
                    decision: PassEligibilityC::NativeOnly as u32,
                    fallback_reason: NativeFallbackReasonC::UnboundRealResource as u32,
                    ..ArkVkPassReceiptC::default()
                };
                return self.submit_rc;
            }
            *out_receipt = ArkVkPassReceiptC {
                magic: PIPELINE_ABI_MAGIC,
                abi_version: PIPELINE_ABI_VERSION,
                decision: self.receipt_decision,
                fallback_reason: NativeFallbackReasonC::None as u32,
                executed_on_vulkan: self.receipt_executed,
                replaced_native: self.receipt_replaced,
                vulkan_gpu_ms: self.receipt_gpu_ms,
                timeline_fence_value: 7,
                ..ArkVkPassReceiptC::default()
            };
            let hash = b"mock-spirv-hash";
            out_receipt.spirv_hash[..hash.len()].copy_from_slice(hash);
            self.submit_rc
        }

        fn last_receipt(&self, out_receipt: &mut ArkVkPassReceiptC) -> i32 {
            *out_receipt = ArkVkPassReceiptC::default();
            ARK_VK_OK
        }

        fn last_receipt_json(&self) -> Result<String, i32> {
            Ok("{}".to_owned())
        }

        fn shutdown(&mut self) {
            self.shutdown_calls += 1;
        }
    }

    // -- Synthetic minimal DXBC containers -------------------------------------
    // Header: DXBC magic + 16B hash + version(1)@20 + total@24 + chunkcount@28,
    // one chunk-offset entry, then one SHEX chunk whose body is
    // [version_token, word_len, tokens...] with a single `ret` instruction
    // (opcode 62, length 1 word). Stage: 0=pixel, 1=vertex, 5=compute.

    fn synthetic_dxbc(stage: u32) -> Vec<u8> {
        let version_token: u32 = (stage << 16) | (5 << 4);
        let ret_token: u32 = 62 | (1 << 24);
        let mut shex_body = Vec::new();
        for w in [version_token, 3u32, ret_token] {
            shex_body.extend_from_slice(&w.to_le_bytes());
        }
        let chunk_count: u32 = 1;
        let chunk_offset: u32 = 32 + 4 * chunk_count;
        let total = (chunk_offset + 8) as usize + shex_body.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"DXBC");
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&chunk_count.to_le_bytes());
        out.extend_from_slice(&chunk_offset.to_le_bytes());
        out.extend_from_slice(b"SHEX");
        out.extend_from_slice(&(shex_body.len() as u32).to_le_bytes());
        out.extend_from_slice(&shex_body);
        out
    }

    fn enabled_config() -> AseRealShaderConfig {
        AseRealShaderConfig {
            enabled: true,
            ..AseRealShaderConfig::default()
        }
    }

    fn valid_e010() -> Option<AseE010ReceiptSpec> {
        Some(AseE010ReceiptSpec {
            receipt_hash: "e010-receipt-abc".to_owned(),
            pixel_exact: true,
            delta_e_mean: 0.0,
            delta_e_max: 0.0,
            ssim: 1.0,
            failing_tiles: 0,
        })
    }

    fn pixel_exact_policy(pass_signature: &str, pso_hash: &str) -> AsePassPolicySpec {
        AsePassPolicySpec {
            pass_signature: pass_signature.to_owned(),
            pso_hash: pso_hash.to_owned(),
            desired_eligibility: PassEligibilityC::PixelExactCutover,
            e010_receipt: valid_e010(),
        }
    }

    fn mock_shared_texture_ref(handle: u64) -> D3d11SharedResourceRef {
        D3d11SharedResourceRef {
            kind: D3d11SharedKind::Texture2d,
            handle_u64: handle,
            adapter_luid: AdapterLuid::from_parts(0xc9fd, 0),
            resize_epoch: 1,
            width: 1920,
            height: 1080,
            dxgi_format: 87, // DXGI_FORMAT_B8G8R8A8_UNORM
            size_bytes: 1920 * 1080 * 4,
        }
    }

    fn register_graphics(coord: &mut AseRealShaderCoordinator, pso_hash: &str) {
        coord
            .register_shader(AseShaderRegistrationInput::graphics(
                pso_hash,
                synthetic_dxbc(1),
                synthetic_dxbc(0),
            ))
            .expect("synthetic DXBC registration must succeed");
    }

    #[test]
    fn arkv_abi_v2_layout_parity() {
        assert_eq!(PIPELINE_ABI_MAGIC, 0x564B_5241);
        assert_eq!(PIPELINE_ABI_VERSION, 2);
        assert_eq!(PASS_RECEIPT_SCHEMA_VERSION, 1);
        assert_eq!(size_of::<ArkVkPipelineConfigC>(), 56);
        assert_eq!(offset_of!(ArkVkPipelineConfigC, allow_cpu_scratch), 48);
        assert_eq!(size_of::<ArkVkPsoRegistrationC>(), 192);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, vs_or_cs_dxil), 144);
        assert_eq!(offset_of!(ArkVkPsoRegistrationC, ps_dxil), 160);
        assert_eq!(size_of::<ArkVkResourceImportC>(), 96);
        assert_eq!(offset_of!(ArkVkResourceImportC, win32_handle), 24);
        assert_eq!(offset_of!(ArkVkResourceImportC, adapter_luid), 32);
        assert_eq!(size_of::<ArkVkBoundResourceC>(), 40);
        assert_eq!(size_of::<ArkVkPassSubmitC>(), 160);
        assert_eq!(offset_of!(ArkVkPassSubmitC, bound_resources), 144);
        assert_eq!(offset_of!(ArkVkPassSubmitC, bound_resource_count), 152);
        assert_eq!(size_of::<ArkVkPassReceiptC>(), 312);
        assert_eq!(offset_of!(ArkVkPassReceiptC, spirv_hash), 177);
        let bound = ArkVkBoundResourceC::imported(
            ARK_VK_RESOURCE_KIND_RENDER_TARGET,
            0,
            0,
            0,
            42,
            0,
            0,
        );
        assert_eq!(bound.kind & ARK_VK_RESOURCE_KIND_MASK, ARK_VK_RESOURCE_KIND_RENDER_TARGET);
        assert_ne!(bound.kind & ARK_VK_RESOURCE_FLAG_IMPORTED_ID, 0);
        assert_eq!(bound.vk_handle, 42);
        assert_eq!(NativeFallbackReasonC::UnboundRealResource as u32, 12);
        assert_eq!(PassEligibilityC::PixelExactCutover as u32, 2);
    }

    #[test]
    fn default_off_zero_overhead_and_opt_in_gating() {
        assert!(!requested_in_shim("-arkrealshaderx", None));
        assert!(!real_shader_requested_in("ShooterGame.exe -NoBattlEye", None));
        assert!(!real_shader_requested_in("ShooterGame.exe", Some("0")));
        assert!(!real_shader_requested_in("ShooterGame.exe", Some("false")));
        assert!(real_shader_requested_in("ShooterGame.exe -arkrealshader", None));
        assert!(real_shader_requested_in("ShooterGame.exe -ArkRealShader -nosplash", None));
        assert!(real_shader_requested_in("ShooterGame.exe", Some("1")));
        assert!(!is_active());

        // Disabled coordinator with a backend: totally inactive, zero submits.
        let mut coord = AseRealShaderCoordinator::new(
            AseRealShaderConfig::default(),
            Some(Box::new(MockVkBackend::default())),
        );
        assert!(!coord.is_active());
        let outcome = coord.submit_pass(AsePassSubmission::new("ScenePass", "sig", "pso"));
        assert_eq!(outcome.decision, PassEligibilityC::NativeOnly);
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::ExecutionFailed);
        assert!(!outcome.executed_on_vulkan);
        coord.detach();

        // Config resolution mirrors host_bridge conventions.
        let exe_dir = PathBuf::from(r"C:\ARK\Win64");
        assert_eq!(
            resolve_pipeline_dll_path(&exe_dir, None),
            PathBuf::from(r"C:\ARK\Win64\ark_vk_pipeline.dll")
        );
        assert_eq!(
            resolve_pipeline_dll_path(&exe_dir, Some(r"D:\custom\ark_vk_pipeline.dll")),
            PathBuf::from(r"D:\custom\ark_vk_pipeline.dll")
        );
    }

    fn requested_in_shim(cmdline: &str, env: Option<&str>) -> bool {
        real_shader_requested_in(cmdline, env)
    }

    #[test]
    fn dxbc_to_spirv_registration_graphics_and_compute() {
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(MockVkBackend::default())));
        assert!(coord.is_active());

        let translated = coord
            .register_shader(AseShaderRegistrationInput::graphics(
                "pso-gfx",
                synthetic_dxbc(1),
                synthetic_dxbc(0),
            ))
            .expect("graphics DXBC must translate");
        assert!(is_valid_spirv_bytes(&translated.vs_or_cs_spirv));
        assert!(is_valid_spirv_bytes(&translated.ps_spirv));
        assert_eq!(
            u32::from_le_bytes(translated.vs_or_cs_spirv[0..4].try_into().unwrap()),
            SPIRV_MAGIC
        );
        assert_eq!(translated.pso_hash, "pso-gfx");
        assert!(!translated.spirv_hash.is_empty());

        // Stable content hash: identical DXBC yields identical SPIR-V hash.
        let again = translate_registration(&AseShaderRegistrationInput::graphics(
            "pso-gfx-2",
            synthetic_dxbc(1),
            synthetic_dxbc(0),
        ))
        .expect("re-translation must succeed");
        assert_eq!(again.spirv_hash, translated.spirv_hash);

        // Passthrough material hash: SHA-256(vs || ps), 64 hex chars, stable,
        // and distinct from the FNV receipt hash.
        let material_sha = spirv_material_sha256_hex(&translated);
        assert_eq!(material_sha.len(), 64);
        assert_eq!(material_sha, spirv_material_sha256_hex(&again));
        assert_ne!(material_sha, translated.spirv_hash);
        assert!(material_sha.chars().all(|c| c.is_ascii_hexdigit()));

        // Compute registration (stage 5) through the same path.
        let cs = coord
            .register_shader(AseShaderRegistrationInput::compute("pso-cs", synthetic_dxbc(5)))
            .expect("compute DXBC must translate");
        assert!(is_valid_spirv_bytes(&cs.vs_or_cs_spirv));
        assert!(cs.ps_spirv.is_empty());

        let tel = coord.telemetry();
        assert_eq!(tel.registered_psos, 2);
        assert!(tel.last_error.is_none());
        coord.detach();

        // The recording mock captures the exact registration descriptor it is
        // handed: PSO hash, shader-slot magic/lengths, desired eligibility.
        let mut direct = MockVkBackend::default();
        let vs = synthetic_dxbc(1);
        let pso_hash = b"pso-direct";
        let desc = ArkVkPsoRegistrationC {
            magic: PIPELINE_ABI_MAGIC,
            abi_version: PIPELINE_ABI_VERSION,
            flags: ARK_VK_PSO_FLAG_SPIRV_PASSTHROUGH,
            desired_eligibility: PassEligibilityC::PixelExactCutover as u32,
            pso_hash_utf8: pso_hash.as_ptr(),
            pso_hash_len: pso_hash.len() as u64,
            vs_or_cs_dxil: vs.as_ptr(),
            vs_or_cs_dxil_len: vs.len() as u64,
            ps_dxil_len: 7,
            ..ArkVkPsoRegistrationC::default()
        };
        assert_eq!(direct.register_pso(&desc), ARK_VK_OK);
        assert_eq!(direct.registered.len(), 1);
        let rec = &direct.registered[0];
        assert_eq!(rec.pso_hash, "pso-direct");
        assert_eq!(rec.vs_magic, u32::from_le_bytes(vs[0..4].try_into().unwrap()));
        assert_eq!(rec.vs_len, vs.len());
        assert_eq!(rec.ps_len, 7);
        assert_eq!(rec.desired_eligibility, PassEligibilityC::PixelExactCutover as u32);
    }

    #[test]
    fn abi_mismatch_fails_closed() {
        let mut mock = MockVkBackend::default();
        mock.abi = 1;
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(mock)));
        assert!(!coord.is_active());
        assert!(coord.register_shader(AseShaderRegistrationInput::compute("pso-cs", synthetic_dxbc(5))).is_err());
        let outcome = coord.submit_pass(AsePassSubmission::new("ComputePass", "sig", "pso-cs"));
        assert_eq!(outcome.decision, PassEligibilityC::NativeOnly);
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::ExecutionFailed);
        coord.detach();
    }

    #[test]
    fn translate_rejects_garbage_and_wrong_stage() {
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(MockVkBackend::default())));
        // Non-DXBC garbage fails closed before any backend registration.
        assert!(
            coord
                .register_shader(AseShaderRegistrationInput::compute("bad", b"not a shader at all".to_vec()))
                .is_err()
        );
        // A pixel-stage blob registered as a vertex shader fails the stage check.
        assert!(
            coord
                .register_shader(AseShaderRegistrationInput::graphics("wrong-stage", synthetic_dxbc(0), synthetic_dxbc(0)))
                .is_err()
        );
        let tel = coord.telemetry();
        assert_eq!(tel.registered_psos, 0);
        assert!(tel.last_error.is_some());
        coord.detach();
    }

    #[test]
    fn unbound_resource_zero_tdr_gate_zero_submits() {
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(MockVkBackend::default())));
        coord.configure_pass_policy(pixel_exact_policy("scene-sig", "pso-gfx"));
        register_graphics(&mut coord, "pso-gfx");

        // Bound resource was never imported -> NativeOnly(UnboundRealResource),
        // and the backend submit must never be called (0 submits).
        let mut req = AsePassSubmission::new("ScenePass", "scene-sig", "pso-gfx");
        req.bound_resources = vec![AseBoundResourceInput::new(
            0xDEAD_0001,
            ARK_VK_RESOURCE_KIND_UNIFORM_BUFFER,
            0,
            0,
        )];
        let outcome = coord.submit_pass(req);
        assert_eq!(outcome.decision, PassEligibilityC::NativeOnly);
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::UnboundRealResource);
        assert!(!outcome.executed_on_vulkan);
        let tel = coord.telemetry();
        assert_eq!(tel.unbound_real_resource_skips, 1);
        assert!(tel.last_error.is_none(), "clean fail-closed skip keeps last_error null");

        // Zero bound resources also fails the gate (no dummy/scratch submits).
        let outcome = coord.submit_pass(AsePassSubmission::new("ScenePass", "scene-sig", "pso-gfx"));
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::UnboundRealResource);
        assert_eq!(coord.telemetry().unbound_real_resource_skips, 2);
        coord.detach();
    }

    #[test]
    fn backend_unbound_rc_maps_to_native_only() {
        let mut mock = MockVkBackend::default();
        mock.submit_rc = ARK_VK_ERR_UNBOUND_RESOURCE;
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(mock)));
        coord.configure_pass_policy(pixel_exact_policy("scene-sig", "pso-gfx"));
        register_graphics(&mut coord, "pso-gfx");
        let id = coord
            .import_d3d11_resource(0xABCD_0001, mock_shared_texture_ref(0x1234), 0)
            .expect("import must succeed");
        assert_eq!(id, 1);

        let mut req = AsePassSubmission::new("ScenePass", "scene-sig", "pso-gfx");
        req.bound_resources = vec![AseBoundResourceInput::new(
            0xABCD_0001,
            ARK_VK_RESOURCE_KIND_RENDER_TARGET,
            0,
            0,
        )];
        let outcome = coord.submit_pass(req);
        assert_eq!(outcome.decision, PassEligibilityC::NativeOnly);
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::UnboundRealResource);
        assert!(!outcome.executed_on_vulkan);
        assert_eq!(coord.telemetry().unbound_real_resource_skips, 1);
        coord.detach();
    }

    #[test]
    fn imported_resource_pixel_exact_cutover_success() {
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(MockVkBackend::default())));
        coord.configure_pass_policy(pixel_exact_policy("scene-sig", "pso-gfx"));
        register_graphics(&mut coord, "pso-gfx");
        coord
            .import_d3d11_resource(0xABCD_0002, mock_shared_texture_ref(0x1235), 0)
            .expect("import must succeed");

        let mut req = AsePassSubmission::new("ScenePass", "scene-sig", "pso-gfx");
        req.frame_index = 42;
        req.bound_resources = vec![AseBoundResourceInput::new(
            0xABCD_0002,
            ARK_VK_RESOURCE_KIND_RENDER_TARGET,
            0,
            0,
        )];
        let outcome = coord.submit_pass(req);
        assert_eq!(outcome.decision, PassEligibilityC::PixelExactCutover);
        assert!(outcome.executed_on_vulkan);
        assert!(outcome.replaced_native);
        assert_eq!(outcome.vulkan_gpu_ms, 1.5);
        assert_eq!(outcome.timeline_fence_value, 7);
        let tel = coord.telemetry();
        assert_eq!(tel.cutover_passes, 1);
        assert_eq!(tel.imported_resources, 1);
        assert_eq!(tel.unbound_real_resource_skips, 0);
        coord.detach();
    }

    #[test]
    fn slate_guard_and_missing_e010_fail_closed() {
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(MockVkBackend::default())));
        coord.configure_pass_policy(pixel_exact_policy("scene-sig", "pso-gfx"));
        register_graphics(&mut coord, "pso-gfx");
        coord
            .import_d3d11_resource(0xABCD_0003, mock_shared_texture_ref(0x1236), 0)
            .expect("import must succeed");

        // Slate passes never reach Vulkan even when fully bound + authorized.
        let mut slate_req = AsePassSubmission::new("FSlateRHIRenderer::DrawWindows", "scene-sig", "pso-gfx");
        slate_req.bound_resources = vec![AseBoundResourceInput::new(
            0xABCD_0003,
            ARK_VK_RESOURCE_KIND_RENDER_TARGET,
            0,
            0,
        )];
        let outcome = coord.submit_pass(slate_req);
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::PassPolicyNativeOnly);
        assert!(!outcome.executed_on_vulkan);

        // PixelExactCutover without an E010 receipt fails closed pre-submit.
        coord.configure_pass_policy(AsePassPolicySpec {
            pass_signature: "unproven-sig".to_owned(),
            pso_hash: "pso-gfx".to_owned(),
            desired_eligibility: PassEligibilityC::PixelExactCutover,
            e010_receipt: None,
        });
        let mut req = AsePassSubmission::new("UnprovenPass", "unproven-sig", "pso-gfx");
        req.bound_resources = vec![AseBoundResourceInput::new(
            0xABCD_0003,
            ARK_VK_RESOURCE_KIND_RENDER_TARGET,
            0,
            0,
        )];
        let outcome = coord.submit_pass(req);
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::MissingE010Receipt);
        assert!(!outcome.executed_on_vulkan);
        coord.detach();
    }

    #[test]
    fn unknown_pso_fails_closed() {
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(MockVkBackend::default())));
        let outcome = coord.submit_pass(AsePassSubmission::new("ScenePass", "sig", "never-registered"));
        assert_eq!(outcome.decision, PassEligibilityC::NativeOnly);
        assert_eq!(outcome.fallback_reason, NativeFallbackReasonC::UnknownPso);
        coord.detach();
    }

    #[test]
    fn receipt_json_emission_and_atomic_flush() {
        let receipts_path = std::env::temp_dir().join(format!(
            "ark-ase-real-shader-receipts-{}-{}.json",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut coord = AseRealShaderCoordinator::new(
            AseRealShaderConfig {
                enabled: true,
                receipts_out: Some(receipts_path.clone()),
                ..AseRealShaderConfig::default()
            },
            Some(Box::new(MockVkBackend::default())),
        );
        coord.configure_pass_policy(pixel_exact_policy("scene-sig", "pso-gfx"));
        register_graphics(&mut coord, "pso-gfx");
        coord
            .import_d3d11_resource(0xABCD_0004, mock_shared_texture_ref(0x1237), 0)
            .expect("import must succeed");

        // Correlate with a synthetic DirectD3d11BeforeSlate frame receipt.
        coord.record_frame_receipt(AseFrameReceipt {
            frame_index: 42,
            present_mode: AsePresentMode::DirectD3d11BeforeSlate,
            backbuffer: AcquiredBackbufferIdentity {
                resource_ptr: 0xBEEF,
                generation: 1,
                resize_epoch: 1,
                width: 1920,
                height: 1080,
                dxgi_format: 87,
                sample_count: 1,
            },
            vulkan_status: VulkanCompletionStatus::Completed,
            native_ue4_3d_skipped: true,
            copy_before_slate_executed: true,
            keyed_mutex_synced: true,
            present_outcome: PresentOutcome::Ok,
            present_hresult: 0,
            fallback_reason: FallbackReason::None,
        });

        let mut req = AsePassSubmission::new("ScenePass", "scene-sig", "pso-gfx");
        req.frame_index = 42;
        req.bound_resources = vec![AseBoundResourceInput::new(
            0xABCD_0004,
            ARK_VK_RESOURCE_KIND_RENDER_TARGET,
            0,
            0,
        )];
        coord.submit_pass(req);
        // One native fallback receipt (unknown PSO) for JSON breadth.
        coord.submit_pass(AsePassSubmission::new("OtherPass", "other-sig", "unknown-pso"));

        let json = coord.serialize_receipts_json();
        assert!(json.contains("\"schema_version\": 1"), "json: {json}");
        assert!(json.contains("\"engine\": \"ase-ue45\""));
        assert!(json.contains("\"ase_frame_receipt\""));
        assert!(json.contains("\"pass_name\":\"ScenePass\""));
        assert!(json.contains("\"decision\":\"PixelExactCutover\""));
        assert!(json.contains("\"decision\":\"NativeOnly\""));
        assert!(json.contains("\"fallback_reason\":\"unknown_pso\""));
        assert!(json.contains("mock-spirv-hash"));

        let written = coord.flush_receipts_to_path(&receipts_path).expect("flush must succeed");
        assert_eq!(written, 2);
        let on_disk = fs::read_to_string(&receipts_path).expect("receipts file must exist");
        assert!(on_disk.contains("\"schema_version\": 1"));
        coord.detach();
        let _ = fs::remove_file(&receipts_path);
    }

    #[test]
    fn clean_detach_zero_leaks() {
        let handles_before = live_win32_handle_count();
        let mut coord = AseRealShaderCoordinator::new(enabled_config(), Some(Box::new(MockVkBackend::default())));
        coord.configure_pass_policy(pixel_exact_policy("scene-sig", "pso-gfx"));
        register_graphics(&mut coord, "pso-gfx");

        // Real RAII scenarios through the new d3d11_interop helpers: mock
        // surface + mock exported surface hand their refs to the coordinator.
        let surface = SharedVulkanSceneSurface::new_mock(
            1920,
            1080,
            crate::host_bridge::abi::InteropFormat::B8G8R8A8Unorm,
            AdapterLuid::from_parts(0xc9fd, 0),
            1,
            0x9001,
            0x7777,
        )
        .expect("mock surface must build");
        let surface_ref = surface.shared_resource_ref();
        assert_eq!(surface_ref.handle_u64, 0x7777);
        assert!(surface_ref.is_valid());
        drop(surface);

        let desc = D3d11SlateSurfaceDesc::slate_rgba8_read_only(64, 64, true).expect("desc must validate");
        let exported = ExportedD3d11Surface::new_mock(&desc, AdapterLuid::from_parts(0xc9fd, 0), 1, 0x4242)
            .expect("mock exported surface must build");
        assert_eq!(exported.shared_handle_u64(), 0x4242);
        let exported_ref = exported.shared_resource_ref();
        assert_eq!(exported_ref.handle_u64, 0x4242);
        drop(exported);

        let id_a = coord.import_d3d11_resource(0xABCD_0010, surface_ref, 0).expect("import A");
        let id_b = coord.import_d3d11_resource(0xABCD_0011, exported_ref, 0).expect("import B");
        assert_eq!(coord.imported_resource_count(), 2);

        // Zero-handle references are rejected before any backend import.
        let mut bad = mock_shared_texture_ref(0);
        bad.adapter_luid = AdapterLuid::from_parts(0xc9fd, 0);
        assert!(coord.import_d3d11_resource(0xABCD_0012, bad, 0).is_err());
        assert_eq!(coord.imported_resource_count(), 2);

        coord.detach();
        assert!(!coord.is_active());
        assert_eq!(coord.imported_resource_count(), 0);
        // Detach is idempotent.
        coord.detach();
        assert_eq!(live_win32_handle_count(), handles_before);
        let _ = (id_a, id_b);
    }
}
