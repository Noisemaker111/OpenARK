//! Opt-in D3D12 shader, PSO, root-signature, resource/descriptor, pass-timeline, and
//! pass-boundary render-target readback frame capture (`ASA_CAPTURE_D3D12_FRAME=1`, default OFF
//! with zero overhead).
//!
//! Modular layout (every submodule strictly `<1,200` lines):
//! - [`container`]: pure FIPS 180-4 SHA-256, DXBC/DXIL container & `RTS0` root-signature parsers,
//!   and PIX/RDG event name decoder.
//! - [`pso_stream`]: pure bounds-checked `D3D12_PIPELINE_STATE_STREAM_DESC` subobject decoder +
//!   Win64 compile-time ABI proofs.
//! - [`resources`]: committed/placed texture & buffer registry, GPU VA resolution, sampler &
//!   descriptor view tracking, command-list root/IA bindings, and `ASA_CAPTURE_PASS_FILTER`.
//! - [`dump`]: row-pitch RT unpacking, pure-Rust RGBA8 PNG encoder, atomic `manifest.json` +
//!   `shaders/` + `rootsigs/` + `passes/` flush, and bounded GPU readback helper.
//! - `hooks` (`#[cfg(windows)]`): opt-in `FD3D12Viewport::PresentChecked` detour and COM vtable
//!   hooks with atomic reverse-order restore on `detach()`.

pub mod container;
pub mod dump;
#[cfg(windows)]
pub mod hooks;
pub mod pso_stream;
pub mod resources;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

pub use container::{
    ContainerFormat, ContainerParseError, PIX_EVENT_ANSI_VERSION, PIX_EVENT_PIX3BLOB_VERSION,
    PIX_EVENT_UNICODE_VERSION, ParsedRootSignature, ParsedShaderContainer, ShaderModel,
    ShaderPartInfo, ShaderStage, decode_pix_event_name, parse_root_signature_blob,
    parse_shader_container, sha256_bytes, sha256_hex,
};
pub use dump::{
    FlushReport, MAX_FRAME_RT_READBACK_BYTES, MAX_RT_READBACKS_PER_FRAME, MAX_RT_READBACK_BYTES,
    RtReadbackCapture, RtReadbackError, RtReadbackMetadata, dxgi_format_bpp, encode_rgba8_png,
    flush_capture_atomic, sanitize_pass_filename, serialize_manifest_json, serialize_rt_meta_json,
    unpack_rt_to_rgba8,
};
pub use pso_stream::{
    BlendStateSummary, DecodedPipelineStream, DepthStencilStateSummary, RasterizerStateSummary,
    RenderTargetBlendSummary, SampleDescSummary, ShaderBytecodeRef, StreamDecodeError,
    decode_pipeline_state_stream, subobject_type,
};
pub use resources::{
    CmdListBindings, DescriptorViewKind, DescriptorViewRecord, IndexBufferBinding,
    MAX_PASS_ROOT_BINDINGS, MAX_TRACKED_RESOURCES, MAX_TRACKED_SAMPLERS, PassBindingSummary,
    PassFilter, ResourceDescRecord, ResourceDimension, ResourceOrigin, ResourceRegistry,
    RootBindKind, RootBindingRecord, SamplerDescRecord, VertexBufferBinding,
};

/// Opt-in environment flag enabling D3D12 shader/PSO/pass capture (must be `"1"`).
pub const ENV_CAPTURE_FRAME: &str = "ASA_CAPTURE_D3D12_FRAME";
/// Optional explicit present-frame index to capture (`u64`); unset = capture first frame once world is active.
pub const ENV_CAPTURE_FRAME_INDEX: &str = "ASA_CAPTURE_D3D12_FRAME_INDEX";
/// Optional output directory for `manifest.json`, `shaders/`, `rootsigs/`, and `passes/`.
pub const ENV_CAPTURE_OUT: &str = "ASA_CAPTURE_D3D12_OUT";
/// Optional substring (or comma-separated substrings) filtering targeted passes for RT readback.
pub const ENV_CAPTURE_PASS_FILTER: &str = "ASA_CAPTURE_PASS_FILTER";
/// Opt-in flag enabling bounded GPU color RT readback at matching RDG pass boundaries (`"1"`).
pub const ENV_CAPTURE_RT_READBACK: &str = "ASA_CAPTURE_RT_READBACK";
/// Default output directory when `ASA_CAPTURE_D3D12_OUT` is unset.
pub const DEFAULT_CAPTURE_OUT: &str = ".runs/d3d12-capture/frame";

/// Current manifest schema version consumed by downstream DXIL->SPIR-V & pass replay tooling.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

const MAX_CAPTURE_EVENTS: usize = 65_536;

// =============================================================================
// 1. Configuration & Frame Trigger State Machine (Pure, Offline-Testable)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    pub enabled: bool,
    pub trigger_frame_index: Option<u64>,
    pub out_dir: PathBuf,
    pub pass_filter: PassFilter,
    pub rt_readback: bool,
}

impl CaptureConfig {
    pub fn from_env_fn<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let enabled = get(ENV_CAPTURE_FRAME).as_deref() == Some("1");
        let trigger_frame_index =
            get(ENV_CAPTURE_FRAME_INDEX).and_then(|s| s.trim().parse::<u64>().ok());
        let out_dir = get(ENV_CAPTURE_OUT)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CAPTURE_OUT));
        let pass_filter = PassFilter::new(get(ENV_CAPTURE_PASS_FILTER));
        let rt_readback = get(ENV_CAPTURE_RT_READBACK).as_deref() == Some("1");
        Self {
            enabled,
            trigger_frame_index,
            out_dir,
            pass_filter,
            rt_readback,
        }
    }

    pub fn from_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

/// Pure opt-in predicate (`ASA_CAPTURE_D3D12_FRAME=1` strictly).
#[inline]
pub fn is_enabled() -> bool {
    std::env::var(ENV_CAPTURE_FRAME).ok().as_deref() == Some("1")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturePhase {
    WaitingForTrigger,
    Capturing { frame_index: u64, world_active: bool },
    Completed { frame_index: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerTransition {
    Noop,
    StartCapture { frame_index: u64 },
    FinishAndFlush { frame_index: u64, world_active: bool },
}

/// Deterministic frame-boundary trigger state machine driven once per `PresentChecked`.
#[derive(Debug, Clone)]
pub struct FrameTriggerMachine {
    target_frame_index: Option<u64>,
    phase: CapturePhase,
    present_count: u64,
}

impl FrameTriggerMachine {
    pub fn new(target_frame_index: Option<u64>) -> Self {
        Self {
            target_frame_index,
            phase: CapturePhase::WaitingForTrigger,
            present_count: 0,
        }
    }

    pub fn phase(&self) -> CapturePhase {
        self.phase
    }

    pub fn present_count(&self) -> u64 {
        self.present_count
    }

    /// Advances the state machine at each `Present` boundary (0-indexed present call).
    pub fn on_present(&mut self, world_active: bool) -> TriggerTransition {
        let cur_frame = self.present_count;
        self.present_count = self.present_count.saturating_add(1);

        match self.phase {
            CapturePhase::Completed { .. } => TriggerTransition::Noop,
            CapturePhase::Capturing {
                frame_index,
                world_active: started_world_active,
            } => {
                self.phase = CapturePhase::Completed { frame_index };
                TriggerTransition::FinishAndFlush {
                    frame_index,
                    world_active: started_world_active || world_active,
                }
            }
            CapturePhase::WaitingForTrigger => {
                let should_arm = match self.target_frame_index {
                    Some(target) => {
                        let arm_at = target.saturating_sub(1);
                        cur_frame >= arm_at
                    }
                    None => world_active,
                };
                if should_arm {
                    let captured_idx = cur_frame.saturating_add(1);
                    self.phase = CapturePhase::Capturing {
                        frame_index: captured_idx,
                        world_active,
                    };
                    TriggerTransition::StartCapture {
                        frame_index: captured_idx,
                    }
                } else {
                    TriggerTransition::Noop
                }
            }
        }
    }
}

// =============================================================================
// 2. DXGI Format Names, Deduplication Store & Frame Pass Recorder
// =============================================================================

pub fn dxgi_format_name(fmt: u32) -> &'static str {
    match fmt {
        0 => "UNKNOWN",
        2 => "R32G32B32A32_FLOAT",
        3 => "R32G32B32A32_UINT",
        9 => "R16G16B16A16_TYPELESS",
        10 => "R16G16B16A16_FLOAT",
        11 => "R16G16B16A16_UNORM",
        16 => "R32G32_FLOAT",
        17 => "R32G32_UINT",
        20 => "D32_FLOAT_S8X24_UINT",
        23 => "R10G10B10A2_TYPELESS",
        24 => "R10G10B10A2_UNORM",
        26 => "R11G11B10_FLOAT",
        27 => "R8G8B8A8_TYPELESS",
        28 => "R8G8B8A8_UNORM",
        29 => "R8G8B8A8_UNORM_SRGB",
        31 => "R8G8B8A8_SNORM",
        34 => "R16G16_FLOAT",
        35 => "R16G16_UNORM",
        36 => "R16G16_UINT",
        40 => "D32_FLOAT",
        41 => "R32_FLOAT",
        42 => "R32_UINT",
        45 => "D24_UNORM_S8_UINT",
        49 => "R8G8_UNORM",
        50 => "R8G8_UINT",
        54 => "R16_FLOAT",
        55 => "D16_UNORM",
        56 => "R16_UNORM",
        57 => "R16_UINT",
        61 => "R8_UNORM",
        62 => "R8_UINT",
        71 => "BC1_UNORM",
        72 => "BC1_UNORM_SRGB",
        77 => "BC3_UNORM",
        78 => "BC3_UNORM_SRGB",
        80 => "BC4_UNORM",
        83 => "BC5_UNORM",
        87 => "B8G8R8A8_UNORM",
        90 => "B8G8R8A8_TYPELESS",
        91 => "B8G8R8A8_UNORM_SRGB",
        95 => "BC6H_UF16",
        98 => "BC7_UNORM",
        99 => "BC7_UNORM_SRGB",
        _ => "OTHER",
    }
}

#[derive(Debug, Clone)]
pub struct StoredShader {
    pub parsed: ParsedShaderContainer,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct StoredRootSignature {
    pub parsed: ParsedRootSignature,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsoKind {
    Graphics,
    Compute,
    Mesh,
}

impl PsoKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Graphics => "graphics",
            Self::Compute => "compute",
            Self::Mesh => "mesh",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PsoRecord {
    pub pso_hash: String,
    pub kind: PsoKind,
    pub root_signature_sha256: Option<String>,
    pub shaders: BTreeMap<String, String>,
    pub rt_formats: Vec<u32>,
    pub dsv_format: Option<u32>,
    pub sample_desc: Option<SampleDescSummary>,
    pub blend: Option<BlendStateSummary>,
    pub rasterizer: Option<RasterizerStateSummary>,
    pub depth_stencil: Option<DepthStencilStateSummary>,
    pub primitive_topology_type: Option<u32>,
    pub sample_mask: Option<u32>,
}

impl PsoRecord {
    /// Computes a deterministic SHA-256 content hash over all shaders and render states of this PSO.
    pub fn compute_hash(&self) -> String {
        let mut key = String::with_capacity(512);
        key.push_str(self.kind.as_str());
        key.push('|');
        if let Some(rs) = &self.root_signature_sha256 {
            key.push_str(rs);
        }
        for (stage, hash) in &self.shaders {
            key.push('|');
            key.push_str(stage);
            key.push('=');
            key.push_str(hash);
        }
        key.push_str("|rt=");
        for &f in &self.rt_formats {
            key.push_str(&format!("{f},"));
        }
        key.push_str(&format!(
            "|dsv={:?}|sd={:?}|sm={:?}|pt={:?}",
            self.dsv_format, self.sample_desc, self.sample_mask, self.primitive_topology_type
        ));
        if let Some(b) = &self.blend {
            key.push_str(&format!(
                "|bl={},{},{},{},{},{},{},{},{},{}",
                b.alpha_to_coverage_enable as u8,
                b.independent_blend_enable as u8,
                b.render_targets[0].blend_enable as u8,
                b.render_targets[0].src_blend,
                b.render_targets[0].dest_blend,
                b.render_targets[0].blend_op,
                b.render_targets[0].src_blend_alpha,
                b.render_targets[0].dest_blend_alpha,
                b.render_targets[0].blend_op_alpha,
                b.render_targets[0].write_mask,
            ));
        }
        if let Some(r) = &self.rasterizer {
            key.push_str(&format!(
                "|rs={},{},{},{:08x},{:08x},{:08x},{},{}",
                r.fill_mode,
                r.cull_mode,
                r.front_counter_clockwise as u8,
                r.depth_bias.to_bits(),
                r.depth_bias_clamp.to_bits(),
                r.slope_scaled_depth_bias.to_bits(),
                r.depth_clip_enable as u8,
                r.conservative_raster,
            ));
        }
        if let Some(ds) = &self.depth_stencil {
            key.push_str(&format!(
                "|ds={},{},{},{},{},{},{}",
                ds.depth_enable as u8,
                ds.depth_write_mask,
                ds.depth_func,
                ds.stencil_enable as u8,
                ds.stencil_read_mask,
                ds.stencil_write_mask,
                ds.depth_bounds_test_enable as u8,
            ));
        }
        sha256_hex(key.as_bytes())
    }
}

/// Process-lifetime deduplicated store of captured shaders, root signatures, PSOs, resources, and COM maps.
#[derive(Debug, Default)]
pub struct CaptureStore {
    pub shaders: BTreeMap<String, StoredShader>,
    pub root_sigs: BTreeMap<String, StoredRootSignature>,
    pub psos: BTreeMap<String, PsoRecord>,
    pub rs_ptr_to_hash: HashMap<usize, String>,
    pub pso_ptr_to_hash: HashMap<usize, String>,
    pub rtv_handle_to_format: HashMap<usize, u32>,
    pub dsv_handle_to_format: HashMap<usize, u32>,
    pub shader_dedup_hits: u64,
    pub rootsig_dedup_hits: u64,
    pub pso_dedup_hits: u64,
    pub resources: ResourceRegistry,
}

impl CaptureStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_shader_blob(&mut self, bytes: &[u8]) -> Result<String, ContainerParseError> {
        let hash = sha256_hex(bytes);
        if self.shaders.contains_key(&hash) {
            self.shader_dedup_hits += 1;
            return Ok(hash);
        }
        let parsed = parse_shader_container(bytes)?;
        self.shaders.insert(
            hash.clone(),
            StoredShader {
                parsed,
                bytes: bytes.to_vec(),
            },
        );
        Ok(hash)
    }

    pub fn register_root_signature(&mut self, rs_ptr: usize, bytes: &[u8]) -> String {
        let hash = sha256_hex(bytes);
        if self.root_sigs.contains_key(&hash) {
            self.rootsig_dedup_hits += 1;
        } else {
            let parsed = parse_root_signature_blob(bytes).unwrap_or_else(|_| ParsedRootSignature {
                sha256: hash.clone(),
                byte_size: bytes.len(),
                wrapped_in_dxbc: false,
                version: 0,
                num_parameters: 0,
                num_static_samplers: 0,
                flags: 0,
            });
            self.root_sigs.insert(
                hash.clone(),
                StoredRootSignature {
                    parsed,
                    bytes: bytes.to_vec(),
                },
            );
        }
        if rs_ptr != 0 {
            self.rs_ptr_to_hash.insert(rs_ptr, hash.clone());
        }
        hash
    }

    pub fn register_pso(&mut self, pso_ptr: usize, mut record: PsoRecord) -> String {
        let hash = record.compute_hash();
        record.pso_hash = hash.clone();
        if self.psos.contains_key(&hash) {
            self.pso_dedup_hits += 1;
        } else {
            self.psos.insert(hash.clone(), record);
        }
        if pso_ptr != 0 {
            self.pso_ptr_to_hash.insert(pso_ptr, hash.clone());
        }
        hash
    }

    pub fn lookup_pso(&self, pso_ptr: usize) -> Option<&PsoRecord> {
        let hash = self.pso_ptr_to_hash.get(&pso_ptr)?;
        self.psos.get(hash)
    }

    pub fn lookup_rs_hash(&self, rs_ptr: usize) -> Option<&str> {
        self.rs_ptr_to_hash.get(&rs_ptr).map(String::as_str)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawOpKind {
    DrawInstanced,
    DrawIndexedInstanced,
    Dispatch,
    DispatchMesh,
    ExecuteIndirect,
}

impl DrawOpKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DrawInstanced => "DrawInstanced",
            Self::DrawIndexedInstanced => "DrawIndexedInstanced",
            Self::Dispatch => "Dispatch",
            Self::DispatchMesh => "DispatchMesh",
            Self::ExecuteIndirect => "ExecuteIndirect",
        }
    }

    pub const fn is_compute(self) -> bool {
        matches!(self, Self::Dispatch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawDispatchEvent {
    pub op: DrawOpKind,
    pub pso_hash: Option<String>,
    pub root_signature_sha256: Option<String>,
    pub rt_count: u32,
    pub has_dsv: bool,
    pub args: [u32; 4],
}

#[derive(Debug, Clone, Default)]
pub struct PassRecord {
    pub pass_index: usize,
    pub name: String,
    pub path: String,
    pub depth: usize,
    pub matched_filter: bool,
    pub draw_instanced_count: u64,
    pub draw_indexed_count: u64,
    pub dispatch_count: u64,
    pub dispatch_mesh_count: u64,
    pub execute_indirect_count: u64,
    pub pso_hashes: BTreeSet<String>,
    pub root_signature_hashes: BTreeSet<String>,
    pub rt_formats: Vec<u32>,
    pub dsv_format: Option<u32>,
    pub events: Vec<DrawDispatchEvent>,
    pub bindings: PassBindingSummary,
    pub rt_readback_png: Option<String>,
}

impl PassRecord {
    pub fn total_draws(&self) -> u64 {
        self.draw_instanced_count + self.draw_indexed_count + self.dispatch_mesh_count
    }

    pub fn total_dispatches(&self) -> u64 {
        self.dispatch_count
    }
}

#[derive(Debug, Clone, Default)]
struct CmdListTrackState {
    pass_stack: Vec<String>,
    active_pass_idx: Option<usize>,
    bound_pso_ptr: usize,
    bound_gfx_rs_ptr: usize,
    bound_comp_rs_ptr: usize,
    bound_rtvs: Vec<usize>,
    bound_dsv: Option<usize>,
    bindings: CmdListBindings,
}

#[derive(Debug, Clone, Default)]
pub struct CapturedFrame {
    pub passes: Vec<PassRecord>,
    pub total_draw_instanced: u64,
    pub total_draw_indexed: u64,
    pub total_dispatches: u64,
    pub total_dispatch_mesh: u64,
    pub total_execute_indirect: u64,
    pub unresolved_pso_binds: u64,
    pub total_events_recorded: usize,
    pub events_truncated: bool,
    pub pass_filter: PassFilter,
    pub rt_readbacks: Vec<RtReadbackCapture>,
    pub rt_readbacks_skipped: Vec<RtReadbackMetadata>,
    cmd_lists: HashMap<usize, CmdListTrackState>,
}

impl CapturedFrame {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_pass_filter(&mut self, filter: PassFilter) {
        self.pass_filter = filter;
    }

    pub fn reset(&mut self) {
        self.passes.clear();
        self.total_draw_instanced = 0;
        self.total_draw_indexed = 0;
        self.total_dispatches = 0;
        self.total_dispatch_mesh = 0;
        self.total_execute_indirect = 0;
        self.unresolved_pso_binds = 0;
        self.total_events_recorded = 0;
        self.events_truncated = false;
        self.rt_readbacks.clear();
        self.rt_readbacks_skipped.clear();
        self.cmd_lists.clear();
    }

    pub fn on_reset_cmdlist(&mut self, cmd_list_id: usize) {
        self.cmd_lists.remove(&cmd_list_id);
    }

    pub fn on_begin_event(&mut self, cmd_list_id: usize, name: String) {
        let label = if name.is_empty() {
            "<unnamed>".to_owned()
        } else {
            name
        };
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.pass_stack.push(label.clone());
        let path = state.pass_stack.join("/");
        let depth = state.pass_stack.len();
        let matched_filter = self.pass_filter.matches(&label, &path);
        let pass_index = self.passes.len();
        self.passes.push(PassRecord {
            pass_index,
            name: label,
            path,
            depth,
            matched_filter,
            ..PassRecord::default()
        });
        state.active_pass_idx = Some(pass_index);
    }

    /// Returns `(pass_index, pass_name, pass_path, rtv0_handle)` if the active pass on
    /// `cmd_list_id` matches `pass_filter`, performed at least one graphics draw, and has a
    /// bound color RTV0 eligible for pass-boundary readback.
    pub fn active_pass_rtv0_context(
        &self,
        cmd_list_id: usize,
    ) -> Option<(usize, String, String, usize)> {
        let state = self.cmd_lists.get(&cmd_list_id)?;
        let pass_idx = state.active_pass_idx?;
        let pass = self.passes.get(pass_idx)?;
        if !pass.matched_filter || pass.total_draws() == 0 {
            return None;
        }
        let &rtv0 = state.bound_rtvs.first()?;
        if rtv0 == 0 {
            return None;
        }
        Some((pass_idx, pass.name.clone(), pass.path.clone(), rtv0))
    }

    pub fn on_end_event(&mut self, cmd_list_id: usize) {
        let Some(state) = self.cmd_lists.get_mut(&cmd_list_id) else {
            return;
        };
        state.pass_stack.pop();
        if state.pass_stack.is_empty() {
            state.active_pass_idx = None;
        } else {
            let parent_path = state.pass_stack.join("/");
            state.active_pass_idx = self.passes.iter().rposition(|p| p.path == parent_path);
        }
    }

    pub fn on_set_pipeline_state(&mut self, cmd_list_id: usize, pso_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_pso_ptr = pso_ptr;
    }

    pub fn on_set_graphics_root_signature(&mut self, cmd_list_id: usize, rs_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_gfx_rs_ptr = rs_ptr;
        state.bindings.gfx_root_bindings.clear();
    }

    pub fn on_set_compute_root_signature(&mut self, cmd_list_id: usize, rs_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_comp_rs_ptr = rs_ptr;
        state.bindings.comp_root_bindings.clear();
    }

    pub fn on_om_set_render_targets(
        &mut self,
        cmd_list_id: usize,
        rtvs: &[usize],
        dsv: Option<usize>,
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_rtvs.clear();
        state.bound_rtvs.extend_from_slice(rtvs);
        state.bound_dsv = dsv;
    }

    pub fn on_set_root_va(
        &mut self,
        store: &CaptureStore,
        cmd_list_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        gpu_va: u64,
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state
            .bindings
            .set_root_va(&store.resources, kind, root_param_index, gpu_va);
    }

    pub fn on_set_root_descriptor_table(
        &mut self,
        cmd_list_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        gpu_handle: u64,
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state
            .bindings
            .set_root_descriptor_table(kind, root_param_index, gpu_handle);
    }

    pub fn on_set_root_32bit_constants(
        &mut self,
        cmd_list_id: usize,
        kind: RootBindKind,
        root_param_index: u32,
        dest_offset: u32,
        values: &[u32],
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state
            .bindings
            .set_root_32bit_constants(kind, root_param_index, dest_offset, values);
    }

    pub fn on_ia_set_vertex_buffers(
        &mut self,
        store: &CaptureStore,
        cmd_list_id: usize,
        start_slot: u32,
        views: &[(u64, u32, u32)],
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state
            .bindings
            .set_vertex_buffers(&store.resources, start_slot, views);
    }

    pub fn on_ia_set_index_buffer(
        &mut self,
        store: &CaptureStore,
        cmd_list_id: usize,
        view: Option<(u64, u32, u32)>,
    ) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bindings.set_index_buffer(&store.resources, view);
    }

    pub fn on_draw_or_dispatch(
        &mut self,
        store: &CaptureStore,
        cmd_list_id: usize,
        op: DrawOpKind,
        args: [u32; 4],
    ) {
        match op {
            DrawOpKind::DrawInstanced => self.total_draw_instanced += 1,
            DrawOpKind::DrawIndexedInstanced => self.total_draw_indexed += 1,
            DrawOpKind::Dispatch => self.total_dispatches += 1,
            DrawOpKind::DispatchMesh => self.total_dispatch_mesh += 1,
            DrawOpKind::ExecuteIndirect => self.total_execute_indirect += 1,
        }

        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        let pass_idx = match state.active_pass_idx {
            Some(idx) if idx < self.passes.len() => idx,
            _ => {
                let idx = self.passes.len();
                let matched_filter = self.pass_filter.matches("<unscoped>", "<unscoped>");
                self.passes.push(PassRecord {
                    pass_index: idx,
                    name: "<unscoped>".to_owned(),
                    path: "<unscoped>".to_owned(),
                    depth: 0,
                    matched_filter,
                    ..PassRecord::default()
                });
                state.active_pass_idx = Some(idx);
                idx
            }
        };

        let pso_rec = store.lookup_pso(state.bound_pso_ptr);
        let pso_hash = pso_rec.map(|p| p.pso_hash.clone());
        if state.bound_pso_ptr != 0 && pso_hash.is_none() {
            self.unresolved_pso_binds += 1;
        }
        let active_rs_ptr = if op.is_compute() {
            state.bound_comp_rs_ptr
        } else {
            state.bound_gfx_rs_ptr
        };
        let rs_hash = store
            .lookup_rs_hash(active_rs_ptr)
            .map(str::to_owned)
            .or_else(|| pso_rec.and_then(|p| p.root_signature_sha256.clone()));

        let rt_count = state.bound_rtvs.len() as u32;
        let has_dsv = state.bound_dsv.is_some();

        let rtv_res_ids: Vec<u64> = state
            .bound_rtvs
            .iter()
            .filter_map(|&h| store.resources.lookup_rtv(h).and_then(|v| v.resource_id))
            .collect();
        let dsv_res_id = state
            .bound_dsv
            .and_then(|h| store.resources.lookup_dsv(h).and_then(|v| v.resource_id));

        let pass = &mut self.passes[pass_idx];
        match op {
            DrawOpKind::DrawInstanced => pass.draw_instanced_count += 1,
            DrawOpKind::DrawIndexedInstanced => pass.draw_indexed_count += 1,
            DrawOpKind::Dispatch => pass.dispatch_count += 1,
            DrawOpKind::DispatchMesh => pass.dispatch_mesh_count += 1,
            DrawOpKind::ExecuteIndirect => pass.execute_indirect_count += 1,
        }
        if let Some(h) = &pso_hash {
            pass.pso_hashes.insert(h.clone());
        }
        if let Some(h) = &rs_hash {
            pass.root_signature_hashes.insert(h.clone());
        }

        if pass.rt_formats.is_empty() {
            if let Some(pso) = pso_rec {
                if !pso.rt_formats.is_empty() {
                    pass.rt_formats = pso.rt_formats.clone();
                }
            }
            if pass.rt_formats.is_empty() && !state.bound_rtvs.is_empty() {
                let resolved: Vec<u32> = state
                    .bound_rtvs
                    .iter()
                    .filter_map(|h| {
                        store
                            .rtv_handle_to_format
                            .get(h)
                            .copied()
                            .or_else(|| {
                                store
                                    .resources
                                    .lookup_rtv(*h)
                                    .map(|v| v.dxgi_format)
                                    .filter(|&f| f != 0)
                            })
                    })
                    .collect();
                if !resolved.is_empty() {
                    pass.rt_formats = resolved;
                }
            }
        }
        if pass.dsv_format.is_none() {
            pass.dsv_format = pso_rec
                .and_then(|p| p.dsv_format)
                .filter(|&f| f != 0)
                .or_else(|| {
                    state.bound_dsv.and_then(|h| {
                        store
                            .dsv_handle_to_format
                            .get(&h)
                            .copied()
                            .or_else(|| {
                                store
                                    .resources
                                    .lookup_dsv(h)
                                    .map(|v| v.dxgi_format)
                                    .filter(|&f| f != 0)
                            })
                    })
                });
        }

        pass.bindings
            .record_snapshot(&state.bindings, op.is_compute(), &rtv_res_ids, dsv_res_id);

        if self.total_events_recorded < MAX_CAPTURE_EVENTS {
            pass.events.push(DrawDispatchEvent {
                op,
                pso_hash,
                root_signature_sha256: rs_hash,
                rt_count,
                has_dsv,
                args,
            });
            self.total_events_recorded += 1;
        } else {
            self.events_truncated = true;
        }
    }
}

/// Installs opt-in D3D12 shader/PSO/pass capture hooks ONLY when `ASA_CAPTURE_D3D12_FRAME=1`.
#[cfg(windows)]
pub fn attach(host: Option<&crate::host_abi::ClientHostApi>) -> bool {
    hooks::attach(host)
}

/// Restores all patched D3D12 COM vtable slots cleanly on payload detach.
#[cfg(windows)]
pub fn detach() {
    hooks::detach();
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::container::test_helpers::{build_dxbc_container, build_dxil_part};
    use super::*;

    #[test]
    fn opt_in_config_defaults_off_and_parses_env() {
        let off = CaptureConfig::from_env_fn(|_| None);
        assert!(!off.enabled);
        assert_eq!(off.trigger_frame_index, None);
        assert_eq!(off.out_dir, PathBuf::from(DEFAULT_CAPTURE_OUT));
        assert!(!off.rt_readback);
        assert!(!off.pass_filter.is_filtered());

        let off_zero = CaptureConfig::from_env_fn(|k| (k == ENV_CAPTURE_FRAME).then(|| "0".into()));
        assert!(!off_zero.enabled);

        let on = CaptureConfig::from_env_fn(|k| match k {
            ENV_CAPTURE_FRAME => Some("1".into()),
            ENV_CAPTURE_FRAME_INDEX => Some("42".into()),
            ENV_CAPTURE_OUT => Some("/tmp/custom-capture".into()),
            ENV_CAPTURE_PASS_FILTER => Some("BasePass,Tonemap".into()),
            ENV_CAPTURE_RT_READBACK => Some("1".into()),
            _ => None,
        });
        assert!(on.enabled);
        assert_eq!(on.trigger_frame_index, Some(42));
        assert_eq!(on.out_dir, PathBuf::from("/tmp/custom-capture"));
        assert!(on.rt_readback);
        assert!(on.pass_filter.is_filtered());
        assert!(on.pass_filter.matches("BasePass", "Scene/BasePass"));
        assert!(on.pass_filter.matches("Tonemap", "Post/Tonemap"));
        assert!(!on.pass_filter.matches("ShadowDepths", "Scene/ShadowDepths"));
    }

    #[test]
    fn frame_trigger_machine_handles_world_active_and_explicit_index() {
        let mut m = FrameTriggerMachine::new(None);
        assert_eq!(m.on_present(false), TriggerTransition::Noop);
        assert_eq!(m.on_present(false), TriggerTransition::Noop);
        assert_eq!(
            m.on_present(true),
            TriggerTransition::StartCapture { frame_index: 3 }
        );
        assert_eq!(
            m.on_present(true),
            TriggerTransition::FinishAndFlush {
                frame_index: 3,
                world_active: true
            }
        );
        assert_eq!(m.on_present(true), TriggerTransition::Noop);

        let mut explicit = FrameTriggerMachine::new(Some(3));
        assert_eq!(explicit.on_present(false), TriggerTransition::Noop);
        assert_eq!(explicit.on_present(false), TriggerTransition::Noop);
        assert_eq!(
            explicit.on_present(false),
            TriggerTransition::StartCapture { frame_index: 3 }
        );
        assert_eq!(
            explicit.on_present(false),
            TriggerTransition::FinishAndFlush {
                frame_index: 3,
                world_active: false
            }
        );
        assert_eq!(explicit.on_present(true), TriggerTransition::Noop);
    }

    #[test]
    fn interleaved_command_lists_reset_dispatch_mesh_and_nan_json_sanitization() {
        let mut store = CaptureStore::new();
        store.rtv_handle_to_format.insert(0xF001, 28);
        store.dsv_handle_to_format.insert(0xF002, 40);

        let ms_blob = build_dxbc_container(&[(b"ILDB", &build_dxil_part(13, 6, 5, 1, 5))]);
        let ms_hash = store
            .register_shader_blob(&ms_blob)
            .expect("ILDB mesh shader");
        let mut shaders = BTreeMap::new();
        shaders.insert("MS".into(), ms_hash);
        store.register_pso(
            0x5555,
            PsoRecord {
                pso_hash: String::new(),
                kind: PsoKind::Mesh,
                root_signature_sha256: None,
                shaders,
                rt_formats: vec![24],
                dsv_format: Some(40),
                sample_desc: None,
                blend: None,
                rasterizer: Some(RasterizerStateSummary {
                    depth_bias: f32::NAN,
                    depth_bias_clamp: f32::INFINITY,
                    slope_scaled_depth_bias: f32::NEG_INFINITY,
                    ..RasterizerStateSummary::default()
                }),
                depth_stencil: None,
                primitive_topology_type: None,
                sample_mask: None,
            },
        );

        let mut frame = CapturedFrame::new();
        frame.on_set_pipeline_state(0x101, 0x9999);
        frame.on_om_set_render_targets(0x101, &[0xF001], Some(0xF002));
        frame.on_draw_or_dispatch(&store, 0x101, DrawOpKind::DrawInstanced, [6, 1, 0, 0]);
        frame.on_begin_event(0x202, "Nanite::MeshPass".into());
        frame.on_set_pipeline_state(0x202, 0x5555);
        frame.on_draw_or_dispatch(&store, 0x202, DrawOpKind::DispatchMesh, [32, 1, 1, 0]);
        frame.on_end_event(0x202);
        frame.on_reset_cmdlist(0x202);

        assert_eq!(frame.unresolved_pso_binds, 1);
        assert_eq!(frame.total_dispatch_mesh, 1);
        assert_eq!(frame.passes.len(), 2);
        assert_eq!(frame.passes[0].name, "<unscoped>");
        assert_eq!(frame.passes[0].rt_formats, vec![28]);
        assert_eq!(frame.passes[0].dsv_format, Some(40));
        assert_eq!(frame.passes[1].name, "Nanite::MeshPass");
        assert_eq!(frame.passes[1].dispatch_mesh_count, 1);
        assert_eq!(frame.passes[1].total_draws(), 1);

        let json = serialize_manifest_json(12, true, &store, &frame);
        assert!(!json.contains("NaN"), "manifest JSON must never emit NaN");
        assert!(!json.contains("inf"), "manifest JSON must never emit inf");
        assert!(json.contains("\"kind\": \"mesh\""));
        assert!(json.contains("\"shader_model\": \"ms_6_5\""));
        assert!(json.contains("\"unresolved_pso_binds\": 1"));
    }

    #[test]
    fn pass_filter_gates_rtv0_readback_context_while_recording_all_pass_metadata() {
        let store = CaptureStore::new();
        let mut frame = CapturedFrame::new();
        frame.set_pass_filter(PassFilter::new(Some("BasePass".into())));

        frame.on_begin_event(0x1, "ShadowDepths".into());
        frame.on_om_set_render_targets(0x1, &[0xA001], None);
        frame.on_draw_or_dispatch(&store, 0x1, DrawOpKind::DrawIndexedInstanced, [12, 1, 0, 0]);
        assert_eq!(frame.active_pass_rtv0_context(0x1), None);
        frame.on_end_event(0x1);

        frame.on_begin_event(0x1, "BasePass".into());
        frame.on_om_set_render_targets(0x1, &[0xA002], None);
        frame.on_draw_or_dispatch(&store, 0x1, DrawOpKind::DrawIndexedInstanced, [36, 1, 0, 0]);
        let ctx = frame
            .active_pass_rtv0_context(0x1)
            .expect("BasePass matches filter");
        assert_eq!(ctx.0, 1);
        assert_eq!(ctx.1, "BasePass");
        assert_eq!(ctx.3, 0xA002);
        frame.on_end_event(0x1);

        assert_eq!(frame.passes.len(), 2);
        assert!(!frame.passes[0].matched_filter);
        assert!(frame.passes[1].matched_filter);
        assert_eq!(frame.passes[0].total_draws(), 1);
        assert_eq!(frame.passes[1].total_draws(), 1);
    }

    #[test]
    fn every_d3d12_capture_submodule_is_strictly_under_1200_lines() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/d3d12_capture");
        let expected = [
            "mod.rs",
            "container.rs",
            "pso_stream.rs",
            "resources.rs",
            "dump.rs",
            "hooks.rs",
        ];
        for file in expected {
            let p = dir.join(file);
            let content = fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("failed reading {}: {e}", p.display()));
            let lines = content.lines().count();
            assert!(
                lines < 1200,
                "submodule {} has {lines} lines (must be strictly < 1200)",
                p.display()
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_attach_and_detach_are_zero_overhead_noops_when_env_unset() {
        if std::env::var(ENV_CAPTURE_FRAME).ok().as_deref() != Some("1") {
            assert!(!attach(None));
            detach();
        }
    }
}
