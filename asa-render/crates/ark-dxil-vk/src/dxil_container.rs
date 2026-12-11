//! Pure-Rust DXBC/DXIL container parser and static reflection layer.
//!
//! Parses DXBC containers emitted by DXC (SM 6.0-6.8 DXIL) or FXC (SM 5.x DXBC)
//! without requiring any C/C++ runtime, extracting:
//! - Deterministic SHA-256 hash of the raw blob
//! - Container chunk inventory (`DXIL`, `ISG1`/`ISGN`, `OSG1`/`OSGN`, `RTS0`, `SFI0`, `PSV0`, `HASH`, `STAT`, ...)
//! - Shader stage & shader model (`vs_6_0`, `ps_6_0`, `cs_6_6`, `ms_6_5`, etc.)
//! - Embedded LLVM 3.7 bitcode slice verification (`BC\xc0\xde`)
//! - Input / output / patch-constant signatures (`SignatureElement`)
//! - Embedded Root Signature (`RTS0` v1.0 & v1.1: root constants, root descriptors, descriptor tables/ranges, static samplers, heap flags)
//! - Shader feature flags (`SFI0`)
//! - Pipeline State Validation (`PSV0`) resource binding table and compute threadgroup size

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

const DXBC_MAGIC: &[u8; 4] = b"DXBC";
const DXIL_MAGIC: u32 = u32::from_le_bytes(*b"DXIL");
const LLVM_BITCODE_MAGIC: [u8; 4] = [b'B', b'C', 0xC0, 0xDE];

#[derive(Debug, Error)]
pub enum ContainerError {
    #[error("DXBC container too small ({0} bytes)")]
    TooSmall(usize),
    #[error("invalid DXBC magic (expected 'DXBC')")]
    InvalidMagic,
    #[error("truncated DXBC chunk table (declared {declared} chunks, container {size} bytes)")]
    TruncatedChunkTable { declared: u32, size: usize },
    #[error("chunk {index} offset {offset} out of bounds (container {size} bytes)")]
    ChunkOutOfBounds { index: u32, offset: u32, size: usize },
    #[error("chunk '{fourcc}' payload [{start}..{end}] exceeds container size {size}")]
    ChunkPayloadOutOfBounds {
        fourcc: String,
        start: usize,
        end: usize,
        size: usize,
    },
    #[error("container has no DXIL, ILDB, SHEX, or SHDR shader bytecode chunk")]
    MissingBytecodeChunk,
    #[error("malformed {chunk} chunk: {reason}")]
    MalformedChunk { chunk: &'static str, reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderStage {
    Pixel,
    Vertex,
    Geometry,
    Hull,
    Domain,
    Compute,
    Library,
    RayGeneration,
    Intersection,
    AnyHit,
    ClosestHit,
    Miss,
    Callable,
    Mesh,
    Amplification,
    Node,
    Unknown(u16),
}

impl ShaderStage {
    pub fn from_dxil_program_type(ty: u16) -> Self {
        match ty {
            0 => Self::Pixel,
            1 => Self::Vertex,
            2 => Self::Geometry,
            3 => Self::Hull,
            4 => Self::Domain,
            5 => Self::Compute,
            6 => Self::Library,
            7 => Self::RayGeneration,
            8 => Self::Intersection,
            9 => Self::AnyHit,
            10 => Self::ClosestHit,
            11 => Self::Miss,
            12 => Self::Callable,
            13 => Self::Mesh,
            14 => Self::Amplification,
            15 => Self::Node,
            other => Self::Unknown(other),
        }
    }

    pub fn short_prefix(self) -> &'static str {
        match self {
            Self::Pixel => "ps",
            Self::Vertex => "vs",
            Self::Geometry => "gs",
            Self::Hull => "hs",
            Self::Domain => "ds",
            Self::Compute => "cs",
            Self::Library => "lib",
            Self::RayGeneration => "rgen",
            Self::Intersection => "rint",
            Self::AnyHit => "rahit",
            Self::ClosestHit => "rchit",
            Self::Miss => "rmiss",
            Self::Callable => "rcall",
            Self::Mesh => "ms",
            Self::Amplification => "as",
            Self::Node => "node",
            Self::Unknown(_) => "unk",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Pixel => "pixel",
            Self::Vertex => "vertex",
            Self::Geometry => "geometry",
            Self::Hull => "hull",
            Self::Domain => "domain",
            Self::Compute => "compute",
            Self::Library => "library",
            Self::RayGeneration => "ray_generation",
            Self::Intersection => "intersection",
            Self::AnyHit => "any_hit",
            Self::ClosestHit => "closest_hit",
            Self::Miss => "miss",
            Self::Callable => "callable",
            Self::Mesh => "mesh",
            Self::Amplification => "amplification",
            Self::Node => "node",
            Self::Unknown(_) => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ShaderModel {
    pub major: u8,
    pub minor: u8,
}

impl ShaderModel {
    pub fn profile_string(self, stage: ShaderStage) -> String {
        format!("{}_{}_{}", stage.short_prefix(), self.major, self.minor)
    }

    pub fn sm_string(self) -> String {
        format!("{}.{}", self.major, self.minor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkInfo {
    pub fourcc: String,
    pub offset: usize,
    pub size: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentType {
    Unknown(u32),
    Uint32,
    Sint32,
    Float32,
    Uint16,
    Sint16,
    Float16,
    Uint64,
    Sint64,
    Float64,
}

impl ComponentType {
    fn from_raw(raw: u32) -> Self {
        match raw {
            1 => Self::Uint32,
            2 => Self::Sint32,
            3 => Self::Float32,
            4 => Self::Uint16,
            5 => Self::Sint16,
            6 => Self::Float16,
            7 => Self::Uint64,
            8 => Self::Sint64,
            9 => Self::Float64,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureElement {
    pub semantic_name: String,
    pub semantic_index: u32,
    pub system_value_type: u32,
    pub component_type: ComponentType,
    pub register: u32,
    pub mask: u8,
    pub rw_mask: u8,
    pub stream: u32,
    pub min_precision: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DescriptorRangeType {
    Srv,
    Uav,
    Cbv,
    Sampler,
    Unknown(u32),
}

impl DescriptorRangeType {
    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::Srv,
            1 => Self::Uav,
            2 => Self::Cbv,
            3 => Self::Sampler,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorRange {
    pub range_type: DescriptorRangeType,
    pub num_descriptors: u32,
    pub base_shader_register: u32,
    pub register_space: u32,
    pub flags: u32,
    pub offset_in_descriptors_from_table_start: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RootParameterData {
    DescriptorTable {
        ranges: Vec<DescriptorRange>,
    },
    Constants32Bit {
        shader_register: u32,
        register_space: u32,
        num_32bit_values: u32,
    },
    RootCbv {
        shader_register: u32,
        register_space: u32,
        flags: u32,
    },
    RootSrv {
        shader_register: u32,
        register_space: u32,
        flags: u32,
    },
    RootUav {
        shader_register: u32,
        register_space: u32,
        flags: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootParameter {
    pub visibility: u32,
    pub data: RootParameterData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticSamplerDesc {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub shader_register: u32,
    pub register_space: u32,
    pub visibility: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootSignatureInfo {
    pub version: u32,
    pub flags: u32,
    pub cbv_srv_uav_heap_directly_indexed: bool,
    pub sampler_heap_directly_indexed: bool,
    pub parameters: Vec<RootParameter>,
    pub static_samplers: Vec<StaticSamplerDesc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PsvResourceType {
    Invalid,
    Cbv,
    SrvTyped,
    SrvRaw,
    SrvStructured,
    UavTyped,
    UavRaw,
    UavStructured,
    UavStructuredWithCounter,
    Sampler,
    SrvRaytracingAs,
    UavFeedback,
    Unknown(u32),
}

impl PsvResourceType {
    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::Invalid,
            1 => Self::Cbv,
            2 => Self::SrvTyped,
            3 => Self::SrvRaw,
            4 => Self::SrvStructured,
            5 => Self::UavTyped,
            6 => Self::UavRaw,
            7 => Self::UavStructured,
            8 => Self::UavStructuredWithCounter,
            9 => Self::Sampler,
            10 => Self::SrvRaytracingAs,
            11 => Self::UavFeedback,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsvResourceBinding {
    pub resource_type: PsvResourceType,
    pub space: u32,
    pub lower_bound: u32,
    pub upper_bound: u32,
    pub resource_kind: u32,
    pub resource_flags: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsvInfo {
    pub runtime_info_size: u32,
    pub resources: Vec<PsvResourceBinding>,
    pub compute_threads: Option<[u32; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DxilContainerReflection {
    pub sha256: String,
    pub total_size: usize,
    pub is_dxil: bool,
    pub stage: ShaderStage,
    pub shader_model: ShaderModel,
    pub profile: String,
    pub dxil_version: Option<(u16, u16)>,
    pub bitcode_size: Option<usize>,
    pub chunks: Vec<ChunkInfo>,
    pub inputs: Vec<SignatureElement>,
    pub outputs: Vec<SignatureElement>,
    pub patch_constants: Vec<SignatureElement>,
    pub root_signature: Option<RootSignatureInfo>,
    pub feature_flags: u64,
    pub feature_names: Vec<String>,
    pub psv: Option<PsvInfo>,
    pub has_shader_hash: bool,
    pub has_stat_reflection: bool,
}

/// Compute lowercase hex SHA-256 of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Parse a DXBC/DXIL container blob into full reflection metadata.
pub fn parse_dxil_container(bytes: &[u8]) -> Result<DxilContainerReflection, ContainerError> {
    if bytes.len() < 32 {
        return Err(ContainerError::TooSmall(bytes.len()));
    }
    if &bytes[0..4] != DXBC_MAGIC {
        return Err(ContainerError::InvalidMagic);
    }

    let declared_size = read_u32(bytes, 24)? as usize;
    let chunk_count = read_u32(bytes, 28)?;
    let table_end =
        32usize
            .checked_add((chunk_count as usize).saturating_mul(4))
            .ok_or(ContainerError::TruncatedChunkTable {
                declared: chunk_count,
                size: bytes.len(),
            })?;
    if table_end > bytes.len() {
        return Err(ContainerError::TruncatedChunkTable {
            declared: chunk_count,
            size: bytes.len(),
        });
    }

    let mut chunks = Vec::with_capacity(chunk_count as usize);
    let mut slices: Vec<([u8; 4], &[u8])> = Vec::with_capacity(chunk_count as usize);

    for i in 0..chunk_count {
        let offset = read_u32(bytes, 32 + (i as usize) * 4)? as usize;
        if offset.saturating_add(8) > bytes.len() {
            return Err(ContainerError::ChunkOutOfBounds {
                index: i,
                offset: offset as u32,
                size: bytes.len(),
            });
        }
        let fourcc_bytes: [u8; 4] = bytes[offset..offset + 4].try_into().unwrap();
        let fourcc = String::from_utf8_lossy(&fourcc_bytes).into_owned();
        let chunk_len = read_u32(bytes, offset + 4)? as usize;
        let payload_start = offset + 8;
        let payload_end =
            payload_start
                .checked_add(chunk_len)
                .ok_or_else(|| ContainerError::ChunkPayloadOutOfBounds {
                    fourcc: fourcc.clone(),
                    start: payload_start,
                    end: usize::MAX,
                    size: bytes.len(),
                })?;
        if payload_end > bytes.len() {
            return Err(ContainerError::ChunkPayloadOutOfBounds {
                fourcc,
                start: payload_start,
                end: payload_end,
                size: bytes.len(),
            });
        }
        chunks.push(ChunkInfo {
            fourcc,
            offset,
            size: chunk_len,
        });
        slices.push((fourcc_bytes, &bytes[payload_start..payload_end]));
    }

    let mut stage = None;
    let mut shader_model = None;
    let mut is_dxil = false;
    let mut dxil_version = None;
    let mut bitcode_size = None;
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    let mut patch_constants = Vec::new();
    let mut root_signature = None;
    let mut feature_flags = 0u64;
    let mut psv = None;
    let mut has_shader_hash = false;
    let mut has_stat_reflection = false;

    for (fourcc, payload) in &slices {
        match fourcc {
            b"DXIL" => {
                let parsed = parse_dxil_program_header(payload, "DXIL")?;
                stage = Some(parsed.stage);
                shader_model = Some(parsed.shader_model);
                is_dxil = true;
                dxil_version = Some(parsed.dxil_version);
                bitcode_size = Some(parsed.bitcode_size);
            }
            b"ILDB" if stage.is_none() => {
                let parsed = parse_dxil_program_header(payload, "ILDB")?;
                stage = Some(parsed.stage);
                shader_model = Some(parsed.shader_model);
                is_dxil = true;
                dxil_version = Some(parsed.dxil_version);
                bitcode_size = Some(parsed.bitcode_size);
            }
            b"SHEX" | b"SHDR" if stage.is_none() => {
                if payload.len() < 4 {
                    return Err(ContainerError::MalformedChunk {
                        chunk: "SHEX/SHDR",
                        reason: "payload shorter than 4 bytes".into(),
                    });
                }
                let ver = read_u32(payload, 0)?;
                let prog_ty = ((ver >> 16) & 0xFFFF) as u16;
                let major = ((ver >> 4) & 0xF) as u8;
                let minor = (ver & 0xF) as u8;
                stage = Some(ShaderStage::from_dxil_program_type(prog_ty));
                shader_model = Some(ShaderModel { major, minor });
            }
            b"ISGN" => inputs = parse_signature_chunk(payload, false, "ISGN")?,
            b"ISG1" => inputs = parse_signature_chunk(payload, true, "ISG1")?,
            b"OSGN" => outputs = parse_signature_chunk(payload, false, "OSGN")?,
            b"OSG1" => outputs = parse_signature_chunk(payload, true, "OSG1")?,
            b"PCSG" => patch_constants = parse_signature_chunk(payload, false, "PCSG")?,
            b"PSG1" => patch_constants = parse_signature_chunk(payload, true, "PSG1")?,
            b"RTS0" => root_signature = Some(parse_root_signature_chunk(payload)?),
            b"SFI0" if payload.len() >= 8 => {
                feature_flags = u64::from_le_bytes(payload[0..8].try_into().unwrap());
            }
            b"PSV0" => {
                psv = Some(parse_psv0_chunk(payload)?);
            }
            b"HASH" => has_shader_hash = true,
            b"STAT" => has_stat_reflection = true,
            _ => {}
        }
    }

    let stage = stage.ok_or(ContainerError::MissingBytecodeChunk)?;
    let shader_model = shader_model.ok_or(ContainerError::MissingBytecodeChunk)?;
    let profile = shader_model.profile_string(stage);
    let feature_names = decode_sfi0_features(feature_flags);

    Ok(DxilContainerReflection {
        sha256: sha256_hex(bytes),
        total_size: declared_size.min(bytes.len()),
        is_dxil,
        stage,
        shader_model,
        profile,
        dxil_version,
        bitcode_size,
        chunks,
        inputs,
        outputs,
        patch_constants,
        root_signature,
        feature_flags,
        feature_names,
        psv,
        has_shader_hash,
        has_stat_reflection,
    })
}

struct ParsedDxilHeader {
    stage: ShaderStage,
    shader_model: ShaderModel,
    dxil_version: (u16, u16),
    bitcode_size: usize,
}

fn parse_dxil_program_header(payload: &[u8], chunk_name: &'static str) -> Result<ParsedDxilHeader, ContainerError> {
    // DxilProgramHeader: 6 u32 words (24 bytes):
    //   ProgramVersion, SizeInUint32, DxilMagic, DxilVersion, BitcodeOffset, BitcodeSize
    if payload.len() < 24 {
        return Err(ContainerError::MalformedChunk {
            chunk: chunk_name,
            reason: format!("header too small ({} bytes)", payload.len()),
        });
    }
    let program_version = read_u32(payload, 0)?;
    let dxil_magic = read_u32(payload, 8)?;
    if dxil_magic != DXIL_MAGIC {
        return Err(ContainerError::MalformedChunk {
            chunk: chunk_name,
            reason: format!("unexpected DxilMagic 0x{dxil_magic:08x}"),
        });
    }
    let dxil_ver_raw = read_u32(payload, 12)?;
    let bitcode_offset = read_u32(payload, 16)? as usize;
    let bitcode_size = read_u32(payload, 20)? as usize;

    // BitcodeOffset is relative to DxilMagic (byte offset 8 in DxilProgramHeader).
    let bc_start = 8usize.saturating_add(bitcode_offset);
    let bc_end = bc_start.saturating_add(bitcode_size);
    if bc_end > payload.len() || bitcode_size < 4 {
        return Err(ContainerError::MalformedChunk {
            chunk: chunk_name,
            reason: format!(
                "LLVM bitcode slice [{bc_start}..{bc_end}] invalid for payload len {}",
                payload.len()
            ),
        });
    }
    if payload[bc_start..bc_start + 4] != LLVM_BITCODE_MAGIC {
        return Err(ContainerError::MalformedChunk {
            chunk: chunk_name,
            reason: "embedded DXIL bitcode missing LLVM 'BC\\xc0\\xde' header".into(),
        });
    }

    let prog_ty = ((program_version >> 16) & 0xFFFF) as u16;
    let major = ((program_version >> 4) & 0xF) as u8;
    let minor = (program_version & 0xF) as u8;
    let dxil_major = ((dxil_ver_raw >> 8) & 0xFF) as u16;
    let dxil_minor = (dxil_ver_raw & 0xFF) as u16;

    Ok(ParsedDxilHeader {
        stage: ShaderStage::from_dxil_program_type(prog_ty),
        shader_model: ShaderModel { major, minor },
        dxil_version: (dxil_major, dxil_minor),
        bitcode_size,
    })
}

fn parse_signature_chunk(
    payload: &[u8],
    is_v1: bool,
    chunk_name: &'static str,
) -> Result<Vec<SignatureElement>, ContainerError> {
    if payload.len() < 8 {
        return Err(ContainerError::MalformedChunk {
            chunk: chunk_name,
            reason: "signature header shorter than 8 bytes".into(),
        });
    }
    let count = read_u32(payload, 0)? as usize;
    let elem_size = if is_v1 { 32 } else { 24 };
    let needed = 8usize.saturating_add(count.saturating_mul(elem_size));
    if needed > payload.len() {
        return Err(ContainerError::MalformedChunk {
            chunk: chunk_name,
            reason: format!("declared {count} elements ({needed} bytes) > {}", payload.len()),
        });
    }

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = 8 + i * elem_size;
        let (stream, name_off, sem_idx, sys_val, comp_ty, reg, mask, rw_mask, min_prec) = if is_v1 {
            (
                read_u32(payload, base)?,
                read_u32(payload, base + 4)? as usize,
                read_u32(payload, base + 8)?,
                read_u32(payload, base + 12)?,
                read_u32(payload, base + 16)?,
                read_u32(payload, base + 20)?,
                payload[base + 24],
                payload[base + 25],
                read_u32(payload, base + 28)?,
            )
        } else {
            (
                0,
                read_u32(payload, base)? as usize,
                read_u32(payload, base + 4)?,
                read_u32(payload, base + 8)?,
                read_u32(payload, base + 12)?,
                read_u32(payload, base + 16)?,
                payload[base + 20],
                payload[base + 21],
                0,
            )
        };

        let semantic_name = read_cstr(payload, name_off).ok_or_else(|| ContainerError::MalformedChunk {
            chunk: chunk_name,
            reason: format!("semantic string offset {name_off} out of bounds"),
        })?;

        out.push(SignatureElement {
            semantic_name,
            semantic_index: sem_idx,
            system_value_type: sys_val,
            component_type: ComponentType::from_raw(comp_ty),
            register: reg,
            mask,
            rw_mask,
            stream,
            min_precision: min_prec,
        });
    }
    Ok(out)
}

fn parse_root_signature_chunk(payload: &[u8]) -> Result<RootSignatureInfo, ContainerError> {
    if payload.len() < 24 {
        return Err(ContainerError::MalformedChunk {
            chunk: "RTS0",
            reason: "root signature header shorter than 24 bytes".into(),
        });
    }
    let version = read_u32(payload, 0)?;
    let num_params = read_u32(payload, 4)? as usize;
    let params_off = read_u32(payload, 8)? as usize;
    let num_samplers = read_u32(payload, 12)? as usize;
    let samplers_off = read_u32(payload, 16)? as usize;
    let flags = read_u32(payload, 20)?;

    let mut parameters = Vec::with_capacity(num_params);
    for i in 0..num_params {
        let p_off = params_off.saturating_add(i.saturating_mul(12));
        if p_off + 12 > payload.len() {
            return Err(ContainerError::MalformedChunk {
                chunk: "RTS0",
                reason: format!("root parameter {i} header out of bounds"),
            });
        }
        let param_type = read_u32(payload, p_off)?;
        let visibility = read_u32(payload, p_off + 4)?;
        let data_off = read_u32(payload, p_off + 8)? as usize;

        let data = match param_type {
            0 => {
                // DescriptorTable
                if data_off + 8 > payload.len() {
                    return Err(ContainerError::MalformedChunk {
                        chunk: "RTS0",
                        reason: "descriptor table header out of bounds".into(),
                    });
                }
                let num_ranges = read_u32(payload, data_off)? as usize;
                let ranges_off = read_u32(payload, data_off + 4)? as usize;
                let range_size = if version >= 2 { 24 } else { 20 };
                let mut ranges = Vec::with_capacity(num_ranges);
                for r in 0..num_ranges {
                    let r_off = ranges_off.saturating_add(r.saturating_mul(range_size));
                    if r_off + range_size > payload.len() {
                        return Err(ContainerError::MalformedChunk {
                            chunk: "RTS0",
                            reason: format!("descriptor range {r} out of bounds"),
                        });
                    }
                    let range_type = DescriptorRangeType::from_raw(read_u32(payload, r_off)?);
                    let num_descriptors = read_u32(payload, r_off + 4)?;
                    let base_shader_register = read_u32(payload, r_off + 8)?;
                    let register_space = read_u32(payload, r_off + 12)?;
                    let (r_flags, offset_in_table) = if version >= 2 {
                        (read_u32(payload, r_off + 16)?, read_u32(payload, r_off + 20)?)
                    } else {
                        (0, read_u32(payload, r_off + 16)?)
                    };
                    ranges.push(DescriptorRange {
                        range_type,
                        num_descriptors,
                        base_shader_register,
                        register_space,
                        flags: r_flags,
                        offset_in_descriptors_from_table_start: offset_in_table,
                    });
                }
                RootParameterData::DescriptorTable { ranges }
            }
            1 => {
                // 32-bit Root Constants
                if data_off + 12 > payload.len() {
                    return Err(ContainerError::MalformedChunk {
                        chunk: "RTS0",
                        reason: "root constants payload out of bounds".into(),
                    });
                }
                RootParameterData::Constants32Bit {
                    shader_register: read_u32(payload, data_off)?,
                    register_space: read_u32(payload, data_off + 4)?,
                    num_32bit_values: read_u32(payload, data_off + 8)?,
                }
            }
            2..=4 => {
                // Root CBV / SRV / UAV
                let desc_size = if version >= 2 { 12 } else { 8 };
                if data_off + desc_size > payload.len() {
                    return Err(ContainerError::MalformedChunk {
                        chunk: "RTS0",
                        reason: "root descriptor payload out of bounds".into(),
                    });
                }
                let shader_register = read_u32(payload, data_off)?;
                let register_space = read_u32(payload, data_off + 4)?;
                let d_flags = if version >= 2 {
                    read_u32(payload, data_off + 8)?
                } else {
                    0
                };
                match param_type {
                    2 => RootParameterData::RootCbv {
                        shader_register,
                        register_space,
                        flags: d_flags,
                    },
                    3 => RootParameterData::RootSrv {
                        shader_register,
                        register_space,
                        flags: d_flags,
                    },
                    _ => RootParameterData::RootUav {
                        shader_register,
                        register_space,
                        flags: d_flags,
                    },
                }
            }
            other => {
                return Err(ContainerError::MalformedChunk {
                    chunk: "RTS0",
                    reason: format!("unknown root parameter type {other}"),
                });
            }
        };

        parameters.push(RootParameter { visibility, data });
    }

    let mut static_samplers = Vec::with_capacity(num_samplers);
    for i in 0..num_samplers {
        let s_off = samplers_off.saturating_add(i.saturating_mul(52));
        if s_off + 52 > payload.len() {
            return Err(ContainerError::MalformedChunk {
                chunk: "RTS0",
                reason: format!("static sampler {i} out of bounds"),
            });
        }
        static_samplers.push(StaticSamplerDesc {
            filter: read_u32(payload, s_off)?,
            address_u: read_u32(payload, s_off + 4)?,
            address_v: read_u32(payload, s_off + 8)?,
            address_w: read_u32(payload, s_off + 12)?,
            shader_register: read_u32(payload, s_off + 40)?,
            register_space: read_u32(payload, s_off + 44)?,
            visibility: read_u32(payload, s_off + 48)?,
        });
    }

    const FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED: u32 = 0x400;
    const FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED: u32 = 0x800;

    Ok(RootSignatureInfo {
        version,
        flags,
        cbv_srv_uav_heap_directly_indexed: (flags & FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED) != 0,
        sampler_heap_directly_indexed: (flags & FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED) != 0,
        parameters,
        static_samplers,
    })
}

fn parse_psv0_chunk(payload: &[u8]) -> Result<PsvInfo, ContainerError> {
    if payload.len() < 4 {
        return Err(ContainerError::MalformedChunk {
            chunk: "PSV0",
            reason: "shorter than 4 bytes".into(),
        });
    }
    let runtime_info_size = read_u32(payload, 0)? as usize;
    let after_info = 4usize.saturating_add(runtime_info_size);
    if after_info + 4 > payload.len() {
        return Err(ContainerError::MalformedChunk {
            chunk: "PSV0",
            reason: format!(
                "runtime_info_size {runtime_info_size} exceeds chunk len {}",
                payload.len()
            ),
        });
    }

    // In PSVRuntimeInfo2+ (>= 48 bytes), NumThreadsX/Y/Z live at offset 36..48 of RuntimeInfo.
    let compute_threads = if runtime_info_size >= 48 {
        let tx = read_u32(payload, 4 + 36)?;
        let ty = read_u32(payload, 4 + 40)?;
        let tz = read_u32(payload, 4 + 44)?;
        if tx > 0 && ty > 0 && tz > 0 {
            Some([tx, ty, tz])
        } else {
            None
        }
    } else {
        None
    };

    let resource_count = read_u32(payload, after_info)? as usize;
    let mut resources = Vec::with_capacity(resource_count);
    if resource_count > 0 {
        if after_info + 8 > payload.len() {
            return Err(ContainerError::MalformedChunk {
                chunk: "PSV0",
                reason: "missing resource_bind_info_size".into(),
            });
        }
        let bind_size = read_u32(payload, after_info + 4)? as usize;
        if bind_size < 16 {
            return Err(ContainerError::MalformedChunk {
                chunk: "PSV0",
                reason: format!("invalid resource_bind_info_size {bind_size}"),
            });
        }
        let mut cursor = after_info + 8;
        for _ in 0..resource_count {
            if cursor + bind_size > payload.len() {
                break;
            }
            let res_type = PsvResourceType::from_raw(read_u32(payload, cursor)?);
            let space = read_u32(payload, cursor + 4)?;
            let lower_bound = read_u32(payload, cursor + 8)?;
            let upper_bound = read_u32(payload, cursor + 12)?;
            let (resource_kind, resource_flags) = if bind_size >= 24 {
                (read_u32(payload, cursor + 16)?, read_u32(payload, cursor + 20)?)
            } else {
                (0, 0)
            };
            resources.push(PsvResourceBinding {
                resource_type: res_type,
                space,
                lower_bound,
                upper_bound,
                resource_kind,
                resource_flags,
            });
            cursor += bind_size;
        }
    }

    Ok(PsvInfo {
        runtime_info_size: runtime_info_size as u32,
        resources,
        compute_threads,
    })
}

fn decode_sfi0_features(flags: u64) -> Vec<String> {
    const KNOWN: &[(u64, &str)] = &[
        (1 << 0, "Doubles"),
        (1 << 1, "ComputeShadersPlusRawAndStructuredBuffers"),
        (1 << 2, "UAVsAtEveryStage"),
        (1 << 3, "64UAVs"),
        (1 << 4, "MinimumPrecision"),
        (1 << 5, "11_1_DoubleExtensions"),
        (1 << 6, "11_1_ShaderExtensions"),
        (1 << 7, "LEVEL9ComparisonFiltering"),
        (1 << 8, "TiledResources"),
        (1 << 9, "StencilRef"),
        (1 << 10, "InnerCoverage"),
        (1 << 11, "TypedUAVLoadAdditionalFormats"),
        (1 << 12, "ROVs"),
        (1 << 13, "ViewportAndRTArrayIndexFromAnyShader"),
        (1 << 14, "WaveOps"),
        (1 << 15, "Int64Ops"),
        (1 << 16, "ViewID"),
        (1 << 17, "Barycentrics"),
        (1 << 18, "NativeLowPrecision"),
        (1 << 19, "ShadingRate"),
        (1 << 20, "RaytracingTier1_1"),
        (1 << 21, "SamplerFeedback"),
        (1 << 22, "AtomicInt64OnTypedResource"),
        (1 << 23, "AtomicInt64OnGroupShared"),
        (1 << 24, "DerivativesInMeshAndAmpShaders"),
        (1 << 25, "ResourceDescriptorHeapIndexing"),
        (1 << 26, "SamplerDescriptorHeapIndexing"),
        (1 << 27, "WaveMMA"),
        (1 << 28, "AtomicInt64OnHeapResource"),
    ];
    let mut names = Vec::new();
    for &(mask, name) in KNOWN {
        if (flags & mask) != 0 {
            names.push(name.to_string());
        }
    }
    names
}

fn read_u32(buf: &[u8], offset: usize) -> Result<u32, ContainerError> {
    let end = offset.saturating_add(4);
    if end > buf.len() {
        return Err(ContainerError::TooSmall(buf.len()));
    }
    Ok(u32::from_le_bytes(buf[offset..end].try_into().unwrap()))
}

fn read_cstr(buf: &[u8], offset: usize) -> Option<String> {
    if offset >= buf.len() {
        return None;
    }
    let slice = &buf[offset..];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    Some(String::from_utf8_lossy(&slice[..end]).into_owned())
}
