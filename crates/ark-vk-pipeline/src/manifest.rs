//! Track 26 D3D12 capture `manifest.json` loader and pure-Rust `RTS0` root-signature parser.
//!
//! Mirrors the exact `schema_version: 1` JSON emitted by
//! `client/crates/asa-client-prof/src/d3d12_capture.rs`, plus optional forward-compatible
//! per-RT blend arrays and stencil op fields.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SUPPORTED_MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("failed to read manifest `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse manifest `{path}`: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported manifest schema_version {0} (expected {SUPPORTED_MANIFEST_SCHEMA_VERSION})")]
    UnsupportedSchemaVersion(u32),
    #[error("referenced shader `{0}` not found in manifest")]
    MissingShader(String),
    #[error("referenced root signature `{0}` not found in manifest")]
    MissingRootSignature(String),
    #[error("malformed RTS0 root signature blob: {0}")]
    MalformedRootSignature(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureManifest {
    pub schema_version: u32,
    pub frame_index: u64,
    #[serde(default)]
    pub world_active: bool,
    #[serde(default)]
    pub summary: ManifestSummary,
    #[serde(default)]
    pub shaders: Vec<ManifestShader>,
    #[serde(default)]
    pub root_signatures: Vec<ManifestRootSignature>,
    #[serde(default)]
    pub psos: Vec<ManifestPso>,
    #[serde(default)]
    pub passes: Vec<ManifestPass>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManifestSummary {
    #[serde(default)]
    pub total_passes: usize,
    #[serde(default)]
    pub total_draws: u64,
    #[serde(default)]
    pub total_draw_instanced: u64,
    #[serde(default)]
    pub total_draw_indexed_instanced: u64,
    #[serde(default)]
    pub total_dispatches: u64,
    #[serde(default)]
    pub total_dispatch_mesh: u64,
    #[serde(default)]
    pub total_execute_indirect: u64,
    #[serde(default)]
    pub unique_shaders: usize,
    #[serde(default)]
    pub unique_root_signatures: usize,
    #[serde(default)]
    pub unique_psos: usize,
    #[serde(default)]
    pub shader_dedup_hits: u64,
    #[serde(default)]
    pub rootsig_dedup_hits: u64,
    #[serde(default)]
    pub pso_dedup_hits: u64,
    #[serde(default)]
    pub unresolved_pso_binds: u64,
    #[serde(default)]
    pub events_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestShader {
    pub sha256: String,
    pub path: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub shader_model: String,
    #[serde(default)]
    pub dxil_version: Option<String>,
    #[serde(default)]
    pub byte_size: usize,
    #[serde(default)]
    pub container_size: usize,
    #[serde(default)]
    pub has_bitcode: bool,
    #[serde(default)]
    pub bitcode_size: usize,
    #[serde(default)]
    pub has_embedded_root_signature: bool,
    #[serde(default)]
    pub feature_flags: Option<u64>,
    #[serde(default)]
    pub parts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestRootSignature {
    pub sha256: String,
    pub path: String,
    #[serde(default)]
    pub byte_size: usize,
    #[serde(default)]
    pub wrapped_in_dxbc: bool,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub num_parameters: u32,
    #[serde(default)]
    pub num_static_samplers: u32,
    #[serde(default)]
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifestPsoKind {
    Graphics,
    Compute,
    Mesh,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DxgiFormatRef {
    pub dxgi: u32,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleDescManifest {
    pub count: u32,
    #[serde(default)]
    pub quality: u32,
}

impl Default for SampleDescManifest {
    fn default() -> Self {
        Self {
            count: 1,
            quality: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderTargetBlendManifest {
    #[serde(default)]
    pub blend_enable: bool,
    #[serde(default)]
    pub logic_op_enable: bool,
    #[serde(default = "default_blend_one")]
    pub src_blend: u32,
    #[serde(default = "default_blend_zero")]
    pub dest_blend: u32,
    #[serde(default = "default_blend_op_add")]
    pub blend_op: u32,
    #[serde(default = "default_blend_one")]
    pub src_blend_alpha: u32,
    #[serde(default = "default_blend_zero")]
    pub dest_blend_alpha: u32,
    #[serde(default = "default_blend_op_add")]
    pub blend_op_alpha: u32,
    #[serde(default)]
    pub logic_op: u32,
    #[serde(default = "default_write_mask_all")]
    pub write_mask: u8,
}

fn default_blend_one() -> u32 {
    2 // D3D12_BLEND_ONE
}
fn default_blend_zero() -> u32 {
    1 // D3D12_BLEND_ZERO
}
fn default_blend_op_add() -> u32 {
    1 // D3D12_BLEND_OP_ADD
}
fn default_write_mask_all() -> u8 {
    0x0F // D3D12_COLOR_WRITE_ENABLE_ALL
}

impl Default for RenderTargetBlendManifest {
    fn default() -> Self {
        Self {
            blend_enable: false,
            logic_op_enable: false,
            src_blend: default_blend_one(),
            dest_blend: default_blend_zero(),
            blend_op: default_blend_op_add(),
            src_blend_alpha: default_blend_one(),
            dest_blend_alpha: default_blend_zero(),
            blend_op_alpha: default_blend_op_add(),
            logic_op: 0,
            write_mask: default_write_mask_all(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlendManifest {
    #[serde(default)]
    pub alpha_to_coverage: bool,
    #[serde(default)]
    pub independent_blend: bool,
    #[serde(default)]
    pub rt0_blend_enable: bool,
    #[serde(default = "default_blend_one")]
    pub rt0_src_blend: u32,
    #[serde(default = "default_blend_zero")]
    pub rt0_dest_blend: u32,
    #[serde(default = "default_blend_op_add")]
    pub rt0_blend_op: u32,
    #[serde(default = "default_blend_one")]
    pub rt0_src_blend_alpha: u32,
    #[serde(default = "default_blend_zero")]
    pub rt0_dest_blend_alpha: u32,
    #[serde(default = "default_blend_op_add")]
    pub rt0_blend_op_alpha: u32,
    #[serde(default = "default_write_mask_all")]
    pub rt0_write_mask: u8,
    /// Optional extended per-RT blend entries (when `independent_blend == true`).
    #[serde(default)]
    pub render_targets: Vec<RenderTargetBlendManifest>,
}

impl Default for BlendManifest {
    fn default() -> Self {
        Self {
            alpha_to_coverage: false,
            independent_blend: false,
            rt0_blend_enable: false,
            rt0_src_blend: default_blend_one(),
            rt0_dest_blend: default_blend_zero(),
            rt0_blend_op: default_blend_op_add(),
            rt0_src_blend_alpha: default_blend_one(),
            rt0_dest_blend_alpha: default_blend_zero(),
            rt0_blend_op_alpha: default_blend_op_add(),
            rt0_write_mask: default_write_mask_all(),
            render_targets: Vec::new(),
        }
    }
}

impl BlendManifest {
    pub fn rt0(&self) -> RenderTargetBlendManifest {
        if let Some(&first) = self.render_targets.first() {
            return first;
        }
        RenderTargetBlendManifest {
            blend_enable: self.rt0_blend_enable,
            logic_op_enable: false,
            src_blend: self.rt0_src_blend,
            dest_blend: self.rt0_dest_blend,
            blend_op: self.rt0_blend_op,
            src_blend_alpha: self.rt0_src_blend_alpha,
            dest_blend_alpha: self.rt0_dest_blend_alpha,
            blend_op_alpha: self.rt0_blend_op_alpha,
            logic_op: 0,
            write_mask: self.rt0_write_mask,
        }
    }

    pub fn attachment_at(&self, index: usize) -> RenderTargetBlendManifest {
        if self.independent_blend {
            if let Some(&rt) = self.render_targets.get(index) {
                return rt;
            }
        }
        self.rt0()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RasterizerManifest {
    #[serde(default = "default_fill_solid")]
    pub fill_mode: u32,
    #[serde(default = "default_cull_back")]
    pub cull_mode: u32,
    #[serde(default)]
    pub front_ccw: bool,
    #[serde(default)]
    pub depth_bias: f32,
    #[serde(default)]
    pub depth_bias_clamp: f32,
    #[serde(default)]
    pub slope_scaled_depth_bias: f32,
    #[serde(default = "default_true")]
    pub depth_clip_enable: bool,
    #[serde(default)]
    pub conservative_raster: u32,
}

fn default_fill_solid() -> u32 {
    3 // D3D12_FILL_MODE_SOLID
}
fn default_cull_back() -> u32 {
    3 // D3D12_CULL_MODE_BACK
}
fn default_true() -> bool {
    true
}

impl Default for RasterizerManifest {
    fn default() -> Self {
        Self {
            fill_mode: default_fill_solid(),
            cull_mode: default_cull_back(),
            front_ccw: false,
            depth_bias: 0.0,
            depth_bias_clamp: 0.0,
            slope_scaled_depth_bias: 0.0,
            depth_clip_enable: true,
            conservative_raster: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StencilOpFaceManifest {
    #[serde(default = "default_stencil_keep")]
    pub fail_op: u32,
    #[serde(default = "default_stencil_keep")]
    pub depth_fail_op: u32,
    #[serde(default = "default_stencil_keep")]
    pub pass_op: u32,
    #[serde(default = "default_compare_always")]
    pub func: u32,
}

fn default_stencil_keep() -> u32 {
    1 // D3D12_STENCIL_OP_KEEP
}
fn default_compare_always() -> u32 {
    8 // D3D12_COMPARISON_FUNC_ALWAYS
}
fn default_compare_less() -> u32 {
    2 // D3D12_COMPARISON_FUNC_LESS
}
fn default_stencil_mask() -> u8 {
    0xFF
}

impl Default for StencilOpFaceManifest {
    fn default() -> Self {
        Self {
            fail_op: default_stencil_keep(),
            depth_fail_op: default_stencil_keep(),
            pass_op: default_stencil_keep(),
            func: default_compare_always(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepthStencilManifest {
    #[serde(default)]
    pub depth_enable: bool,
    #[serde(default)]
    pub depth_write_mask: u32,
    #[serde(default = "default_compare_less")]
    pub depth_func: u32,
    #[serde(default)]
    pub stencil_enable: bool,
    #[serde(default = "default_stencil_mask")]
    pub stencil_read_mask: u8,
    #[serde(default = "default_stencil_mask")]
    pub stencil_write_mask: u8,
    #[serde(default)]
    pub depth_bounds_test_enable: bool,
    #[serde(default)]
    pub front_face: Option<StencilOpFaceManifest>,
    #[serde(default)]
    pub back_face: Option<StencilOpFaceManifest>,
}

impl Default for DepthStencilManifest {
    fn default() -> Self {
        Self {
            depth_enable: false,
            depth_write_mask: 0,
            depth_func: default_compare_less(),
            stencil_enable: false,
            stencil_read_mask: 0xFF,
            stencil_write_mask: 0xFF,
            depth_bounds_test_enable: false,
            front_face: None,
            back_face: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestPso {
    pub pso_hash: String,
    pub kind: ManifestPsoKind,
    #[serde(default)]
    pub root_signature_sha256: Option<String>,
    #[serde(default)]
    pub shaders: BTreeMap<String, String>,
    #[serde(default)]
    pub rt_formats: Vec<DxgiFormatRef>,
    #[serde(default)]
    pub dsv_format: Option<DxgiFormatRef>,
    #[serde(default)]
    pub sample_desc: Option<SampleDescManifest>,
    #[serde(default)]
    pub blend: Option<BlendManifest>,
    #[serde(default)]
    pub rasterizer: Option<RasterizerManifest>,
    #[serde(default)]
    pub depth_stencil: Option<DepthStencilManifest>,
    /// Optional D3D12_PRIMITIVE_TOPOLOGY_TYPE (1=Point, 2=Line, 3=Triangle, 4=Patch).
    #[serde(default)]
    pub primitive_topology_type: Option<u32>,
    /// Optional 32-bit sample mask (`0xFFFF_FFFF` default).
    #[serde(default)]
    pub sample_mask: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEvent {
    pub op: String,
    #[serde(default)]
    pub pso: Option<String>,
    #[serde(default)]
    pub rs: Option<String>,
    #[serde(default)]
    pub rt_count: u32,
    #[serde(default)]
    pub has_dsv: bool,
    #[serde(default)]
    pub args: [u32; 4],
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManifestPass {
    pub pass_index: usize,
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub depth: usize,
    #[serde(default)]
    pub draw_count: u64,
    #[serde(default)]
    pub draw_instanced_count: u64,
    #[serde(default)]
    pub draw_indexed_count: u64,
    #[serde(default)]
    pub dispatch_count: u64,
    #[serde(default)]
    pub dispatch_mesh_count: u64,
    #[serde(default)]
    pub execute_indirect_count: u64,
    #[serde(default)]
    pub pso_hashes: Vec<String>,
    #[serde(default)]
    pub root_signature_hashes: Vec<String>,
    #[serde(default)]
    pub rt_formats: Vec<DxgiFormatRef>,
    #[serde(default)]
    pub dsv_format: Option<DxgiFormatRef>,
    #[serde(default)]
    pub events: Vec<ManifestEvent>,
}

impl CaptureManifest {
    /// Load and validate a Track 26 `manifest.json` from disk.
    pub fn load(path: &Path) -> Result<Self, ManifestError> {
        let raw = fs::read_to_string(path).map_err(|source| ManifestError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let manifest: Self = serde_json::from_str(&raw).map_err(|source| ManifestError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        if manifest.schema_version != SUPPORTED_MANIFEST_SCHEMA_VERSION {
            return Err(ManifestError::UnsupportedSchemaVersion(
                manifest.schema_version,
            ));
        }
        Ok(manifest)
    }

    /// Resolve a shader entry by SHA-256 and read its raw DXBC/DXIL bytes relative to `base_dir`.
    pub fn load_shader_bytes(&self, base_dir: &Path, sha256: &str) -> Result<Vec<u8>, ManifestError> {
        let entry = self
            .shaders
            .iter()
            .find(|s| s.sha256 == sha256)
            .ok_or_else(|| ManifestError::MissingShader(sha256.to_owned()))?;
        let full = resolve_relative_path(base_dir, &entry.path);
        fs::read(&full).map_err(|source| ManifestError::Io { path: full, source })
    }

    /// Resolve a root signature entry by SHA-256 and read its raw `.rts0` bytes relative to `base_dir`.
    pub fn load_root_signature_bytes(
        &self,
        base_dir: &Path,
        sha256: &str,
    ) -> Result<Vec<u8>, ManifestError> {
        let entry = self
            .root_signatures
            .iter()
            .find(|r| r.sha256 == sha256)
            .ok_or_else(|| ManifestError::MissingRootSignature(sha256.to_owned()))?;
        let full = resolve_relative_path(base_dir, &entry.path);
        fs::read(&full).map_err(|source| ManifestError::Io { path: full, source })
    }

    pub fn find_pso(&self, pso_hash: &str) -> Option<&ManifestPso> {
        self.psos.iter().find(|p| p.pso_hash == pso_hash)
    }
}

fn resolve_relative_path(base_dir: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

// =============================================================================
// Pure-Rust RTS0 Root Signature Binary Decoder (Standalone + DXBC-Wrapped)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootRangeType {
    Srv,
    Uav,
    Cbv,
    Sampler,
    Unknown(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedRootRange {
    pub range_type: RootRangeType,
    pub num_descriptors: u32,
    pub base_shader_register: u32,
    pub register_space: u32,
    pub flags: u32,
    pub offset_in_table: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ParsedRootParam {
    DescriptorTable {
        visibility: u32,
        ranges: Vec<ParsedRootRange>,
    },
    Constants32Bit {
        visibility: u32,
        shader_register: u32,
        register_space: u32,
        num_32bit_values: u32,
    },
    RootCbv {
        visibility: u32,
        shader_register: u32,
        register_space: u32,
        flags: u32,
    },
    RootSrv {
        visibility: u32,
        shader_register: u32,
        register_space: u32,
        flags: u32,
    },
    RootUav {
        visibility: u32,
        shader_register: u32,
        register_space: u32,
        flags: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedStaticSampler {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: u32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub shader_register: u32,
    pub register_space: u32,
    pub shader_visibility: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodedRootSignature {
    pub version: u32,
    pub flags: u32,
    pub cbv_srv_uav_heap_directly_indexed: bool,
    pub sampler_heap_directly_indexed: bool,
    pub parameters: Vec<ParsedRootParam>,
    pub static_samplers: Vec<ParsedStaticSampler>,
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, ManifestError> {
    let slice = buf.get(off..off.saturating_add(4)).ok_or_else(|| {
        ManifestError::MalformedRootSignature(format!(
            "out-of-bounds u32 read at offset {off} (len {})",
            buf.len()
        ))
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_f32_le(buf: &[u8], off: usize) -> Result<f32, ManifestError> {
    Ok(f32::from_bits(read_u32_le(buf, off)?))
}

/// Extract raw `RTS0` payload from either a DXBC container or a raw serialized `RTS0` blob.
fn unwrap_rts0_payload(data: &[u8]) -> Result<&[u8], ManifestError> {
    if data.len() >= 32 && &data[0..4] == b"DXBC" {
        let part_count = read_u32_le(data, 28)? as usize;
        if 32usize.saturating_add(part_count.saturating_mul(4)) > data.len() {
            return Err(ManifestError::MalformedRootSignature(
                "truncated DXBC chunk offset table".into(),
            ));
        }
        for i in 0..part_count {
            let off = read_u32_le(data, 32 + i * 4)? as usize;
            if off + 8 > data.len() {
                continue;
            }
            if &data[off..off + 4] == b"RTS0" {
                let sz = read_u32_le(data, off + 4)? as usize;
                let end = off.saturating_add(8).saturating_add(sz);
                if end > data.len() {
                    return Err(ManifestError::MalformedRootSignature(
                        "RTS0 chunk payload truncated".into(),
                    ));
                }
                return Ok(&data[off + 8..end]);
            }
        }
        return Err(ManifestError::MalformedRootSignature(
            "DXBC container has no RTS0 chunk".into(),
        ));
    }
    Ok(data)
}

/// Decode a D3D12 serialized root signature blob (`v1.0` / `v1.1` / `v1.2`), DXBC-wrapped or raw.
pub fn parse_rts0_blob(data: &[u8]) -> Result<DecodedRootSignature, ManifestError> {
    let payload = unwrap_rts0_payload(data)?;
    if payload.len() < 24 {
        return Err(ManifestError::MalformedRootSignature(format!(
            "RTS0 header too short ({} bytes)",
            payload.len()
        )));
    }
    let version = read_u32_le(payload, 0)?;
    if version == 0 || version > 3 {
        return Err(ManifestError::MalformedRootSignature(format!(
            "unsupported RTS0 version {version}"
        )));
    }
    let num_params = read_u32_le(payload, 4)? as usize;
    let params_off = read_u32_le(payload, 8)? as usize;
    let num_samplers = read_u32_le(payload, 12)? as usize;
    let samplers_off = read_u32_le(payload, 16)? as usize;
    let flags = read_u32_le(payload, 20)?;

    let mut parameters = Vec::with_capacity(num_params);
    for i in 0..num_params {
        let p_off = params_off.saturating_add(i.saturating_mul(12));
        let param_type = read_u32_le(payload, p_off)?;
        let visibility = read_u32_le(payload, p_off + 4)?;
        let data_off = read_u32_le(payload, p_off + 8)? as usize;

        let param = match param_type {
            0 => {
                let num_ranges = read_u32_le(payload, data_off)? as usize;
                let ranges_off = read_u32_le(payload, data_off + 4)? as usize;
                let stride = if version >= 2 { 24 } else { 20 };
                let mut ranges = Vec::with_capacity(num_ranges);
                for r in 0..num_ranges {
                    let r_off = ranges_off.saturating_add(r.saturating_mul(stride));
                    let range_type = match read_u32_le(payload, r_off)? {
                        0 => RootRangeType::Srv,
                        1 => RootRangeType::Uav,
                        2 => RootRangeType::Cbv,
                        3 => RootRangeType::Sampler,
                        other => RootRangeType::Unknown(other),
                    };
                    let num_descriptors = read_u32_le(payload, r_off + 4)?;
                    let base_shader_register = read_u32_le(payload, r_off + 8)?;
                    let register_space = read_u32_le(payload, r_off + 12)?;
                    let (r_flags, offset_in_table) = if version >= 2 {
                        (read_u32_le(payload, r_off + 16)?, read_u32_le(payload, r_off + 20)?)
                    } else {
                        (0, read_u32_le(payload, r_off + 16)?)
                    };
                    ranges.push(ParsedRootRange {
                        range_type,
                        num_descriptors,
                        base_shader_register,
                        register_space,
                        flags: r_flags,
                        offset_in_table,
                    });
                }
                ParsedRootParam::DescriptorTable { visibility, ranges }
            }
            1 => ParsedRootParam::Constants32Bit {
                visibility,
                shader_register: read_u32_le(payload, data_off)?,
                register_space: read_u32_le(payload, data_off + 4)?,
                num_32bit_values: read_u32_le(payload, data_off + 8)?,
            },
            2 | 3 | 4 => {
                let shader_register = read_u32_le(payload, data_off)?;
                let register_space = read_u32_le(payload, data_off + 4)?;
                let r_flags = if version >= 2 {
                    read_u32_le(payload, data_off + 8)?
                } else {
                    0
                };
                match param_type {
                    2 => ParsedRootParam::RootCbv {
                        visibility,
                        shader_register,
                        register_space,
                        flags: r_flags,
                    },
                    3 => ParsedRootParam::RootSrv {
                        visibility,
                        shader_register,
                        register_space,
                        flags: r_flags,
                    },
                    _ => ParsedRootParam::RootUav {
                        visibility,
                        shader_register,
                        register_space,
                        flags: r_flags,
                    },
                }
            }
            other => {
                return Err(ManifestError::MalformedRootSignature(format!(
                    "unknown root parameter type {other}"
                )));
            }
        };
        parameters.push(param);
    }

    let sampler_stride = if version >= 3 { 56 } else { 52 };
    let mut static_samplers = Vec::with_capacity(num_samplers);
    for s in 0..num_samplers {
        let s_off = samplers_off.saturating_add(s.saturating_mul(sampler_stride));
        if s_off + 52 > payload.len() {
            return Err(ManifestError::MalformedRootSignature(format!(
                "static sampler {s} out of bounds"
            )));
        }
        static_samplers.push(ParsedStaticSampler {
            filter: read_u32_le(payload, s_off)?,
            address_u: read_u32_le(payload, s_off + 4)?,
            address_v: read_u32_le(payload, s_off + 8)?,
            address_w: read_u32_le(payload, s_off + 12)?,
            mip_lod_bias: read_f32_le(payload, s_off + 16)?,
            max_anisotropy: read_u32_le(payload, s_off + 20)?,
            comparison_func: read_u32_le(payload, s_off + 24)?,
            border_color: read_u32_le(payload, s_off + 28)?,
            min_lod: read_f32_le(payload, s_off + 32)?,
            max_lod: read_f32_le(payload, s_off + 36)?,
            shader_register: read_u32_le(payload, s_off + 40)?,
            register_space: read_u32_le(payload, s_off + 44)?,
            shader_visibility: read_u32_le(payload, s_off + 48)?,
        });
    }

    Ok(DecodedRootSignature {
        version,
        flags,
        cbv_srv_uav_heap_directly_indexed: (flags & 0x400) != 0,
        sampler_heap_directly_indexed: (flags & 0x800) != 0,
        parameters,
        static_samplers,
    })
}
