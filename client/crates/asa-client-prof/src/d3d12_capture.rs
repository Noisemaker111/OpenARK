//! Opt-in D3D12 shader, PSO, root-signature, and per-pass draw/dispatch frame capture
//! (`ASA_CAPTURE_D3D12_FRAME=1`, default OFF with zero overhead).
//!
//! Captures `ArkAscended.exe`'s actual compiled DXBC/DXIL bytecode, serialized root signatures,
//! graphics/compute/mesh pipeline state objects, PIX/RDG pass hierarchy, and per-pass draw/dispatch
//! timeline into an atomic, content-addressed directory (`manifest.json` + `shaders/<sha256>.dxil`
//! + `rootsigs/<sha256>.rts0`) so the Vulkan renderer can translate real engine shaders rather than
//! guessing materials from game-thread UObjects (`docs/HACK_AUDIT_SOL.md` P0 #1–#6).
//!
//! Safety invariants:
//! - Default OFF: when `ASA_CAPTURE_D3D12_FRAME` is not `"1"`, `attach()` performs a single env
//!   lookup and installs zero detours and zero COM vtable patches.
//! - Clean restore on detach: every patched COM vtable slot is restored atomically via
//!   `VirtualProtect` + `AtomicUsize::swap` before `FreeLibrary`.
//! - Bounds-checked parsing: all DXBC/DXIL containers, `RTS0` root signatures, PIX events, and
//!   D3D12 pipeline state subobject streams are parsed in pure safe Rust with checked arithmetic.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::metrics::json_escape;

/// Opt-in environment flag enabling D3D12 shader/PSO/pass capture (must be `"1"`).
pub const ENV_CAPTURE_FRAME: &str = "ASA_CAPTURE_D3D12_FRAME";
/// Optional explicit present-frame index to capture (`u64`); unset = capture first frame once world is active.
pub const ENV_CAPTURE_FRAME_INDEX: &str = "ASA_CAPTURE_D3D12_FRAME_INDEX";
/// Optional output directory for `manifest.json`, `shaders/`, and `rootsigs/`.
pub const ENV_CAPTURE_OUT: &str = "ASA_CAPTURE_D3D12_OUT";
/// Default output directory when `ASA_CAPTURE_D3D12_OUT` is unset.
pub const DEFAULT_CAPTURE_OUT: &str = ".runs/d3d12-capture/frame";

/// Current manifest schema version consumed by downstream DXIL->SPIR-V & pass replay tooling.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

const MAX_CONTAINER_PARTS: u32 = 4096;
const MAX_CAPTURE_EVENTS: usize = 65_536;
const MAX_STREAM_SUBOBJECTS: usize = 128;

// =============================================================================
// 1. Configuration & Frame Trigger State Machine (Pure, Offline-Testable)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    pub enabled: bool,
    pub trigger_frame_index: Option<u64>,
    pub out_dir: PathBuf,
}

impl CaptureConfig {
    pub fn from_env_fn<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let enabled = get(ENV_CAPTURE_FRAME).as_deref() == Some("1");
        let trigger_frame_index = get(ENV_CAPTURE_FRAME_INDEX)
            .and_then(|s| s.trim().parse::<u64>().ok());
        let out_dir = get(ENV_CAPTURE_OUT)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CAPTURE_OUT));
        Self {
            enabled,
            trigger_frame_index,
            out_dir,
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
///
/// - When `target_frame_index` is `Some(N)`: starts capturing after frame `N - 1` presents
///   (or immediately on frame `0` if `N == 0`), then finishes and flushes when frame `N` presents.
/// - When `target_frame_index` is `None`: waits until `world_active == true`, arms capture for
///   the very next complete frame, and flushes on the following `PresentChecked`.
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
                        // Start capturing at the end of frame `target - 1` (so the entire `target`
                        // frame is captured), or immediately on frame 0 when `target == 0`.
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
// 2. Pure FIPS 180-4 SHA-256 (Zero External Dependencies)
// =============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const SHA256_IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

#[inline]
fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, chunk) in block.chunks_exact(4).enumerate() {
        w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Computes the FIPS 180-4 SHA-256 digest of `data`.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut state = SHA256_IV;
    let mut chunks = data.chunks_exact(64);
    for chunk in chunks.by_ref() {
        let block: &[u8; 64] = chunk.try_into().expect("64-byte chunk");
        sha256_compress(&mut state, block);
    }

    let rem = chunks.remainder();
    let mut pad = [0u8; 128];
    pad[..rem.len()].copy_from_slice(rem);
    pad[rem.len()] = 0x80;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let total_pad_len = if rem.len() < 56 { 64 } else { 128 };
    pad[total_pad_len - 8..total_pad_len].copy_from_slice(&bit_len.to_be_bytes());

    let first: &[u8; 64] = pad[..64].try_into().expect("first pad block");
    sha256_compress(&mut state, first);
    if total_pad_len == 128 {
        let second: &[u8; 64] = pad[64..128].try_into().expect("second pad block");
        sha256_compress(&mut state, second);
    }

    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Computes the 64-character lowercase hex SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256_bytes(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

// =============================================================================
// 3. Pure Bounds-Checked DXBC / DXIL Shader Container & Root Signature Parser
// =============================================================================

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_i32_le(buf: &[u8], off: usize) -> Option<i32> {
    read_u32_le(buf, off).map(|v| v as i32)
}

#[inline]
fn read_f32_le(buf: &[u8], off: usize) -> Option<f32> {
    read_u32_le(buf, off).map(f32::from_bits)
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let slice = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContainerFormat {
    Dxil,
    Dxbc,
    Unknown,
}

impl ContainerFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dxil => "dxil",
            Self::Dxbc => "dxbc",
            Self::Unknown => "unknown",
        }
    }
}

/// D3D12 / DXIL shader stage (`DXIL::ShaderKind` & DXBC `D3D10_SB_TOKENIZED_PROGRAM_TYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShaderStage {
    Ps,
    Vs,
    Gs,
    Hs,
    Ds,
    Cs,
    Lib,
    RayGen,
    Intersection,
    AnyHit,
    ClosestHit,
    Miss,
    Callable,
    Ms,
    As,
    Node,
    Unknown(u16),
}

impl ShaderStage {
    pub const fn from_program_type(kind: u16) -> Self {
        match kind {
            0 => Self::Ps,
            1 => Self::Vs,
            2 => Self::Gs,
            3 => Self::Hs,
            4 => Self::Ds,
            5 => Self::Cs,
            6 => Self::Lib,
            7 => Self::RayGen,
            8 => Self::Intersection,
            9 => Self::AnyHit,
            10 => Self::ClosestHit,
            11 => Self::Miss,
            12 => Self::Callable,
            13 => Self::Ms,
            14 => Self::As,
            15 => Self::Node,
            other => Self::Unknown(other),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ps => "PS",
            Self::Vs => "VS",
            Self::Gs => "GS",
            Self::Hs => "HS",
            Self::Ds => "DS",
            Self::Cs => "CS",
            Self::Lib => "LIB",
            Self::RayGen => "RGS",
            Self::Intersection => "IS",
            Self::AnyHit => "AHS",
            Self::ClosestHit => "CHS",
            Self::Miss => "MISS",
            Self::Callable => "CALL",
            Self::Ms => "MS",
            Self::As => "AS",
            Self::Node => "NODE",
            Self::Unknown(_) => "UNKNOWN",
        }
    }

    pub const fn profile_prefix(self) -> &'static str {
        match self {
            Self::Ps => "ps",
            Self::Vs => "vs",
            Self::Gs => "gs",
            Self::Hs => "hs",
            Self::Ds => "ds",
            Self::Cs => "cs",
            Self::Lib => "lib",
            Self::RayGen => "rgs",
            Self::Intersection => "is",
            Self::AnyHit => "ahs",
            Self::ClosestHit => "chs",
            Self::Miss => "miss",
            Self::Callable => "call",
            Self::Ms => "ms",
            Self::As => "as",
            Self::Node => "node",
            Self::Unknown(_) => "unk",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShaderModel {
    pub major: u8,
    pub minor: u8,
}

impl fmt::Display for ShaderModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}_{}", self.major, self.minor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderPartInfo {
    pub fourcc: [u8; 4],
    pub offset: u32,
    pub size: u32,
}

impl ShaderPartInfo {
    pub fn fourcc_str(&self) -> String {
        self.fourcc
            .iter()
            .map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShaderContainer {
    pub sha256: String,
    pub format: ContainerFormat,
    pub stage: ShaderStage,
    pub shader_model: ShaderModel,
    pub dxil_version: Option<(u8, u8)>,
    pub version_major: u16,
    pub version_minor: u16,
    pub container_size: u32,
    pub blob_size: usize,
    pub dxbc_digest: [u8; 16],
    pub has_bitcode: bool,
    pub bitcode_size: u32,
    pub has_embedded_root_signature: bool,
    pub feature_flags: Option<u64>,
    pub parts: Vec<ShaderPartInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerParseError {
    TooShort { actual: usize, needed: usize },
    BadMagic([u8; 4]),
    InvalidContainerSize { declared: u32, actual: usize },
    TooManyParts(u32),
    PartTableOutOfBounds { part_count: u32, container_size: u32 },
    PartOutOfBounds { index: usize, offset: u32, size: u32, container_size: u32 },
    MalformedProgramHeader { fourcc: [u8; 4] },
    MalformedRootSignature,
}

impl fmt::Display for ContainerParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { actual, needed } => {
                write!(f, "container too short: {actual} bytes (need >= {needed})")
            }
            Self::BadMagic(m) => write!(f, "bad container magic: {:02x?}", m),
            Self::InvalidContainerSize { declared, actual } => {
                write!(f, "invalid container size {declared} (buffer len {actual})")
            }
            Self::TooManyParts(n) => write!(f, "part count {n} exceeds safety cap"),
            Self::PartTableOutOfBounds {
                part_count,
                container_size,
            } => write!(
                f,
                "part table ({part_count} parts) exceeds container size {container_size}"
            ),
            Self::PartOutOfBounds {
                index,
                offset,
                size,
                container_size,
            } => write!(
                f,
                "part[{index}] at {offset}+{size} exceeds container size {container_size}"
            ),
            Self::MalformedProgramHeader { fourcc } => {
                write!(f, "malformed program header in part {:?}", fourcc)
            }
            Self::MalformedRootSignature => write!(f, "malformed serialized root signature blob"),
        }
    }
}

impl std::error::Error for ContainerParseError {}

/// Parses a DXBC/DXIL shader container in pure, bounds-checked Rust.
///
/// Validates the 32-byte `DXBC` header, part offset table, part bounds, and extracts shader stage
/// (`VS`/`PS`/`CS`/`MS`/`AS`/etc.), shader model (`major_minor`), DXIL version, LLVM bitcode magic
/// (`BC\xC0\xDE`), `SFI0` feature flags, embedded `RTS0` presence, and full-blob SHA-256 hash.
pub fn parse_shader_container(data: &[u8]) -> Result<ParsedShaderContainer, ContainerParseError> {
    if data.len() < 32 {
        return Err(ContainerParseError::TooShort {
            actual: data.len(),
            needed: 32,
        });
    }
    let magic = [data[0], data[1], data[2], data[3]];
    if &magic != b"DXBC" {
        return Err(ContainerParseError::BadMagic(magic));
    }

    let mut dxbc_digest = [0u8; 16];
    dxbc_digest.copy_from_slice(&data[4..20]);
    let version_major = read_u16_le(data, 20).unwrap_or(0);
    let version_minor = read_u16_le(data, 22).unwrap_or(0);
    let container_size = read_u32_le(data, 24).unwrap_or(0);
    let part_count = read_u32_le(data, 28).unwrap_or(0);

    if container_size < 32 || (container_size as usize) > data.len() {
        return Err(ContainerParseError::InvalidContainerSize {
            declared: container_size,
            actual: data.len(),
        });
    }
    if part_count > MAX_CONTAINER_PARTS {
        return Err(ContainerParseError::TooManyParts(part_count));
    }
    let part_table_bytes = (part_count as usize)
        .checked_mul(4)
        .and_then(|n| n.checked_add(32))
        .ok_or(ContainerParseError::PartTableOutOfBounds {
            part_count,
            container_size,
        })?;
    if part_table_bytes > container_size as usize {
        return Err(ContainerParseError::PartTableOutOfBounds {
            part_count,
            container_size,
        });
    }

    let container_slice = &data[..container_size as usize];
    let mut parts = Vec::with_capacity(part_count as usize);
    let mut format = ContainerFormat::Unknown;
    let mut stage = ShaderStage::Unknown(u16::MAX);
    let mut shader_model = ShaderModel::default();
    let mut dxil_version = None;
    let mut has_bitcode = false;
    let mut bitcode_size = 0u32;
    let mut has_embedded_root_signature = false;
    let mut feature_flags = None;

    for idx in 0..(part_count as usize) {
        let part_off = read_u32_le(container_slice, 32 + idx * 4).unwrap_or(u32::MAX);
        let header_end = (part_off as usize)
            .checked_add(8)
            .ok_or(ContainerParseError::PartOutOfBounds {
                index: idx,
                offset: part_off,
                size: 8,
                container_size,
            })?;
        if header_end > container_slice.len() {
            return Err(ContainerParseError::PartOutOfBounds {
                index: idx,
                offset: part_off,
                size: 8,
                container_size,
            });
        }

        let off_usize = part_off as usize;
        let fourcc = [
            container_slice[off_usize],
            container_slice[off_usize + 1],
            container_slice[off_usize + 2],
            container_slice[off_usize + 3],
        ];
        let part_size = read_u32_le(container_slice, off_usize + 4).unwrap_or(0);
        let payload_end = header_end
            .checked_add(part_size as usize)
            .ok_or(ContainerParseError::PartOutOfBounds {
                index: idx,
                offset: part_off,
                size: part_size,
                container_size,
            })?;
        if payload_end > container_slice.len() {
            return Err(ContainerParseError::PartOutOfBounds {
                index: idx,
                offset: part_off,
                size: part_size,
                container_size,
            });
        }
        let payload = &container_slice[header_end..payload_end];

        parts.push(ShaderPartInfo {
            fourcc,
            offset: part_off,
            size: part_size,
        });

        match &fourcc {
            b"DXIL" | b"ILDB" => {
                // Only let `ILDB` fill in if we haven't already parsed primary `DXIL`.
                if &fourcc == b"DXIL" || format != ContainerFormat::Dxil {
                    if payload.len() < 24 {
                        return Err(ContainerParseError::MalformedProgramHeader { fourcc });
                    }
                    let prog_ver = read_u32_le(payload, 0).unwrap();
                    let dxil_magic = &payload[8..12];
                    if dxil_magic != b"DXIL" {
                        return Err(ContainerParseError::MalformedProgramHeader { fourcc });
                    }
                    let dxil_ver_raw = read_u32_le(payload, 12).unwrap();
                    let bc_off_from_magic = read_u32_le(payload, 16).unwrap() as usize;
                    let bc_len = read_u32_le(payload, 20).unwrap();

                    let kind = ((prog_ver >> 16) & 0xFFFF) as u16;
                    let sm_major = ((prog_ver >> 4) & 0xF) as u8;
                    let sm_minor = (prog_ver & 0xF) as u8;
                    format = ContainerFormat::Dxil;
                    stage = ShaderStage::from_program_type(kind);
                    shader_model = ShaderModel {
                        major: sm_major,
                        minor: sm_minor,
                    };
                    dxil_version = Some((
                        ((dxil_ver_raw >> 8) & 0xFF) as u8,
                        (dxil_ver_raw & 0xFF) as u8,
                    ));

                    // `BitcodeOffset` is measured from `&DxilMagic` (offset 8 in `DxilProgramHeader`).
                    if let Some(bc_start) = 8usize.checked_add(bc_off_from_magic) {
                        if let Some(bc_end) = bc_start.checked_add(bc_len as usize) {
                            if bc_end <= payload.len() && bc_len >= 4 {
                                let bc = &payload[bc_start..bc_end];
                                has_bitcode = bc.starts_with(&[0x42, 0x43, 0xC0, 0xDE]);
                                bitcode_size = bc_len;
                            }
                        }
                    }
                }
            }
            b"SHEX" | b"SHDR" => {
                if format == ContainerFormat::Unknown {
                    if payload.len() < 8 {
                        return Err(ContainerParseError::MalformedProgramHeader { fourcc });
                    }
                    let ver_tok = read_u32_le(payload, 0).unwrap();
                    let kind = ((ver_tok >> 16) & 0xFFFF) as u16;
                    let sm_major = ((ver_tok >> 4) & 0xF) as u8;
                    let sm_minor = (ver_tok & 0xF) as u8;
                    format = ContainerFormat::Dxbc;
                    stage = ShaderStage::from_program_type(kind);
                    shader_model = ShaderModel {
                        major: sm_major,
                        minor: sm_minor,
                    };
                }
            }
            b"RTS0" => {
                has_embedded_root_signature = true;
            }
            b"SFI0" => {
                if payload.len() >= 8 {
                    feature_flags = read_u64_le(payload, 0);
                }
            }
            _ => {}
        }
    }

    Ok(ParsedShaderContainer {
        sha256: sha256_hex(data),
        format,
        stage,
        shader_model,
        dxil_version,
        version_major,
        version_minor,
        container_size,
        blob_size: data.len(),
        dxbc_digest,
        has_bitcode,
        bitcode_size,
        has_embedded_root_signature,
        feature_flags,
        parts,
    })
}

/// Parsed metadata for a serialized D3D12 root signature (`CreateRootSignature` blob or `RTS0` part).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRootSignature {
    pub sha256: String,
    pub byte_size: usize,
    pub wrapped_in_dxbc: bool,
    pub version: u32,
    pub num_parameters: u32,
    pub num_static_samplers: u32,
    pub flags: u32,
}

/// Parses a serialized D3D12 root signature blob (either `DXBC`-wrapped with an `RTS0` part,
/// which `D3D12SerializeRootSignature` produces, or a raw `RTS0` header).
pub fn parse_root_signature_blob(data: &[u8]) -> Result<ParsedRootSignature, ContainerParseError> {
    let sha256 = sha256_hex(data);
    if data.len() >= 32 && &data[0..4] == b"DXBC" {
        let parsed = parse_shader_container(data)?;
        let rts0 = parsed
            .parts
            .iter()
            .find(|p| &p.fourcc == b"RTS0")
            .ok_or(ContainerParseError::MalformedRootSignature)?;
        let start = (rts0.offset as usize)
            .checked_add(8)
            .ok_or(ContainerParseError::MalformedRootSignature)?;
        let end = start
            .checked_add(rts0.size as usize)
            .ok_or(ContainerParseError::MalformedRootSignature)?;
        let payload = data
            .get(start..end)
            .ok_or(ContainerParseError::MalformedRootSignature)?;
        let (version, num_parameters, num_static_samplers, flags) =
            parse_rts0_header(payload).ok_or(ContainerParseError::MalformedRootSignature)?;
        return Ok(ParsedRootSignature {
            sha256,
            byte_size: data.len(),
            wrapped_in_dxbc: true,
            version,
            num_parameters,
            num_static_samplers,
            flags,
        });
    }

    let (version, num_parameters, num_static_samplers, flags) =
        parse_rts0_header(data).ok_or(ContainerParseError::MalformedRootSignature)?;
    Ok(ParsedRootSignature {
        sha256,
        byte_size: data.len(),
        wrapped_in_dxbc: false,
        version,
        num_parameters,
        num_static_samplers,
        flags,
    })
}

fn parse_rts0_header(payload: &[u8]) -> Option<(u32, u32, u32, u32)> {
    // D3D12 serialized root signature header (24 bytes):
    //   0: Version (1 = ROOT_SIGNATURE_VERSION_1_0, 2 = 1_1, 3 = 1_2)
    //   4: NumParameters
    //   8: RootParametersOffset
    //  12: NumStaticSamplers
    //  16: StaticSamplersOffset
    //  20: Flags
    if payload.len() < 24 {
        return None;
    }
    let version = read_u32_le(payload, 0)?;
    if version == 0 || version > 3 {
        return None;
    }
    let num_parameters = read_u32_le(payload, 4)?;
    let num_static_samplers = read_u32_le(payload, 12)?;
    let flags = read_u32_le(payload, 20)?;
    Some((version, num_parameters, num_static_samplers, flags))
}

// =============================================================================
// 4. Pure Bounds-Checked D3D12 Pipeline State Stream Subobject Decoder
// =============================================================================

/// Standard `D3D12_PIPELINE_STATE_SUBOBJECT_TYPE` discriminants (`d3d12.h`).
pub mod subobject_type {
    pub const ROOT_SIGNATURE: u32 = 0;
    pub const VS: u32 = 1;
    pub const PS: u32 = 2;
    pub const DS: u32 = 3;
    pub const HS: u32 = 4;
    pub const GS: u32 = 5;
    pub const CS: u32 = 6;
    pub const STREAM_OUTPUT: u32 = 7;
    pub const BLEND: u32 = 8;
    pub const SAMPLE_MASK: u32 = 9;
    pub const RASTERIZER: u32 = 10;
    pub const DEPTH_STENCIL: u32 = 11;
    pub const INPUT_LAYOUT: u32 = 12;
    pub const IB_STRIP_CUT_VALUE: u32 = 13;
    pub const PRIMITIVE_TOPOLOGY: u32 = 14;
    pub const RENDER_TARGET_FORMATS: u32 = 15;
    pub const DEPTH_STENCIL_FORMAT: u32 = 16;
    pub const SAMPLE_DESC: u32 = 17;
    pub const NODE_MASK: u32 = 18;
    pub const CACHED_PSO: u32 = 19;
    pub const FLAGS: u32 = 20;
    pub const DEPTH_STENCIL1: u32 = 21;
    pub const VIEW_INSTANCING: u32 = 22;
    pub const AS: u32 = 24;
    pub const MS: u32 = 25;
    pub const DEPTH_STENCIL2: u32 = 26;
    pub const RASTERIZER1: u32 = 27;
    pub const RASTERIZER2: u32 = 28;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShaderBytecodeRef {
    pub ptr: u64,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderTargetBlendSummary {
    pub blend_enable: bool,
    pub logic_op_enable: bool,
    pub src_blend: u32,
    pub dest_blend: u32,
    pub blend_op: u32,
    pub src_blend_alpha: u32,
    pub dest_blend_alpha: u32,
    pub blend_op_alpha: u32,
    pub logic_op: u32,
    pub write_mask: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlendStateSummary {
    pub alpha_to_coverage_enable: bool,
    pub independent_blend_enable: bool,
    pub render_targets: [RenderTargetBlendSummary; 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RasterizerStateSummary {
    pub fill_mode: u32,
    pub cull_mode: u32,
    pub front_counter_clockwise: bool,
    pub depth_bias: f32,
    pub depth_bias_clamp: f32,
    pub slope_scaled_depth_bias: f32,
    pub depth_clip_enable: bool,
    pub multisample_enable: bool,
    pub antialiased_line_enable: bool,
    pub forced_sample_count: u32,
    pub conservative_raster: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepthStencilStateSummary {
    pub depth_enable: bool,
    pub depth_write_mask: u32,
    pub depth_func: u32,
    pub stencil_enable: bool,
    pub stencil_read_mask: u8,
    pub stencil_write_mask: u8,
    pub depth_bounds_test_enable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SampleDescSummary {
    pub count: u32,
    pub quality: u32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DecodedPipelineStream {
    pub root_signature_ptr: Option<u64>,
    pub vs: Option<ShaderBytecodeRef>,
    pub ps: Option<ShaderBytecodeRef>,
    pub ds: Option<ShaderBytecodeRef>,
    pub hs: Option<ShaderBytecodeRef>,
    pub gs: Option<ShaderBytecodeRef>,
    pub cs: Option<ShaderBytecodeRef>,
    pub as_shader: Option<ShaderBytecodeRef>,
    pub ms: Option<ShaderBytecodeRef>,
    pub blend: Option<BlendStateSummary>,
    pub sample_mask: Option<u32>,
    pub rasterizer: Option<RasterizerStateSummary>,
    pub depth_stencil: Option<DepthStencilStateSummary>,
    pub input_element_count: Option<u32>,
    pub ib_strip_cut_value: Option<u32>,
    pub primitive_topology_type: Option<u32>,
    pub rt_formats: Vec<u32>,
    pub dsv_format: Option<u32>,
    pub sample_desc: Option<SampleDescSummary>,
    pub node_mask: Option<u32>,
    pub flags: Option<u32>,
    pub subobject_count: usize,
    pub stopped_at_unknown_type: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDecodeError {
    TruncatedHeader { offset: usize, stream_len: usize },
    TruncatedSubobject { subobject_type: u32, offset: usize, needed: usize, stream_len: usize },
    TooManySubobjects,
}

impl fmt::Display for StreamDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { offset, stream_len } => {
                write!(f, "stream header truncated at {offset}/{stream_len}")
            }
            Self::TruncatedSubobject {
                subobject_type,
                offset,
                needed,
                stream_len,
            } => write!(
                f,
                "subobject type {subobject_type} at {offset} needs {needed} bytes (len {stream_len})"
            ),
            Self::TooManySubobjects => write!(f, "pipeline state stream exceeded subobject cap"),
        }
    }
}

impl std::error::Error for StreamDecodeError {}

#[inline]
const fn align_up(val: usize, align: usize) -> usize {
    (val + (align - 1)) & !(align - 1)
}

fn parse_blend_desc_bytes(b: &[u8]) -> Option<BlendStateSummary> {
    if b.len() < 328 {
        return None;
    }
    let alpha_to_coverage_enable = read_i32_le(b, 0)? != 0;
    let independent_blend_enable = read_i32_le(b, 4)? != 0;
    let mut render_targets = [RenderTargetBlendSummary::default(); 8];
    for (i, rt) in render_targets.iter_mut().enumerate() {
        let base = 8 + i * 40;
        *rt = RenderTargetBlendSummary {
            blend_enable: read_i32_le(b, base)? != 0,
            logic_op_enable: read_i32_le(b, base + 4)? != 0,
            src_blend: read_u32_le(b, base + 8)?,
            dest_blend: read_u32_le(b, base + 12)?,
            blend_op: read_u32_le(b, base + 16)?,
            src_blend_alpha: read_u32_le(b, base + 20)?,
            dest_blend_alpha: read_u32_le(b, base + 24)?,
            blend_op_alpha: read_u32_le(b, base + 28)?,
            logic_op: read_u32_le(b, base + 32)?,
            write_mask: *b.get(base + 36)?,
        };
    }
    Some(BlendStateSummary {
        alpha_to_coverage_enable,
        independent_blend_enable,
        render_targets,
    })
}

fn parse_rasterizer_desc_bytes(b: &[u8], depth_bias_is_float: bool) -> Option<RasterizerStateSummary> {
    if b.len() < 44 {
        return None;
    }
    let depth_bias = if depth_bias_is_float {
        read_f32_le(b, 12)?
    } else {
        read_i32_le(b, 12)? as f32
    };
    Some(RasterizerStateSummary {
        fill_mode: read_u32_le(b, 0)?,
        cull_mode: read_u32_le(b, 4)?,
        front_counter_clockwise: read_i32_le(b, 8)? != 0,
        depth_bias,
        depth_bias_clamp: read_f32_le(b, 16)?,
        slope_scaled_depth_bias: read_f32_le(b, 20)?,
        depth_clip_enable: read_i32_le(b, 24)? != 0,
        multisample_enable: read_i32_le(b, 28)? != 0,
        antialiased_line_enable: read_i32_le(b, 32)? != 0,
        forced_sample_count: read_u32_le(b, 36)?,
        conservative_raster: read_u32_le(b, 40)?,
    })
}

fn parse_rasterizer_desc2_bytes(b: &[u8]) -> Option<RasterizerStateSummary> {
    if b.len() < 40 {
        return None;
    }
    let line_mode = read_u32_le(b, 28)?;
    Some(RasterizerStateSummary {
        fill_mode: read_u32_le(b, 0)?,
        cull_mode: read_u32_le(b, 4)?,
        front_counter_clockwise: read_i32_le(b, 8)? != 0,
        depth_bias: read_f32_le(b, 12)?,
        depth_bias_clamp: read_f32_le(b, 16)?,
        slope_scaled_depth_bias: read_f32_le(b, 20)?,
        depth_clip_enable: read_i32_le(b, 24)? != 0,
        multisample_enable: line_mode == 1,
        antialiased_line_enable: line_mode == 2,
        forced_sample_count: read_u32_le(b, 32)?,
        conservative_raster: read_u32_le(b, 36)?,
    })
}

fn parse_depth_stencil_desc_bytes(b: &[u8], has_depth_bounds: bool) -> Option<DepthStencilStateSummary> {
    let min_len = if has_depth_bounds { 56 } else { 52 };
    if b.len() < min_len {
        return None;
    }
    Some(DepthStencilStateSummary {
        depth_enable: read_i32_le(b, 0)? != 0,
        depth_write_mask: read_u32_le(b, 4)?,
        depth_func: read_u32_le(b, 8)?,
        stencil_enable: read_i32_le(b, 12)? != 0,
        stencil_read_mask: *b.get(16)?,
        stencil_write_mask: *b.get(17)?,
        depth_bounds_test_enable: if has_depth_bounds {
            read_i32_le(b, 52)? != 0
        } else {
            false
        },
    })
}

fn parse_depth_stencil_desc2_bytes(b: &[u8]) -> Option<DepthStencilStateSummary> {
    if b.len() < 60 {
        return None;
    }
    Some(DepthStencilStateSummary {
        depth_enable: read_i32_le(b, 0)? != 0,
        depth_write_mask: read_u32_le(b, 4)?,
        depth_func: read_u32_le(b, 8)?,
        stencil_enable: read_i32_le(b, 12)? != 0,
        // FrontFace is D3D12_DEPTH_STENCILOP_DESC1 at +16 (ops at +16..+32, masks at +32,+33)
        stencil_read_mask: *b.get(32)?,
        stencil_write_mask: *b.get(33)?,
        depth_bounds_test_enable: read_i32_le(b, 56)? != 0,
    })
}

/// Decodes a 64-bit D3D12 `D3D12_PIPELINE_STATE_STREAM_DESC` subobject byte stream in pure,
/// bounds-checked Rust.
///
/// Honors exact Win64 `alignas(void*)` (`8`-byte) subobject alignment AND inner struct alignment
/// (`+4` for 4-byte aligned inner structs like `D3D12_BLEND_DESC`, `D3D12_RASTERIZER_DESC`,
/// `D3D12_DEPTH_STENCIL_DESC`, `D3D12_RT_FORMAT_ARRAY`, `DXGI_SAMPLE_DESC`; `+8` for 8-byte
/// aligned inner structs containing pointers like `D3D12_SHADER_BYTECODE` and `ID3D12RootSignature*`).
pub fn decode_pipeline_state_stream(
    stream: &[u8],
) -> Result<DecodedPipelineStream, StreamDecodeError> {
    let mut out = DecodedPipelineStream::default();
    let mut cursor = 0usize;

    while cursor < stream.len() {
        cursor = align_up(cursor, 8);
        if cursor >= stream.len() {
            break;
        }
        if out.subobject_count >= MAX_STREAM_SUBOBJECTS {
            return Err(StreamDecodeError::TooManySubobjects);
        }
        let Some(ty) = read_u32_le(stream, cursor) else {
            return Err(StreamDecodeError::TruncatedHeader {
                offset: cursor,
                stream_len: stream.len(),
            });
        };

        // Determine `(inner_align, inner_size)` per D3D12 Win64 ABI.
        let layout: Option<(usize, usize)> = match ty {
            subobject_type::ROOT_SIGNATURE => Some((8, 8)),
            subobject_type::VS
            | subobject_type::PS
            | subobject_type::DS
            | subobject_type::HS
            | subobject_type::GS
            | subobject_type::CS
            | subobject_type::AS
            | subobject_type::MS
            | subobject_type::INPUT_LAYOUT
            | subobject_type::CACHED_PSO => Some((8, 16)),
            subobject_type::STREAM_OUTPUT => Some((8, 32)),
            subobject_type::VIEW_INSTANCING => Some((8, 24)),
            subobject_type::BLEND => Some((4, 328)),
            subobject_type::RASTERIZER | subobject_type::RASTERIZER1 => Some((4, 44)),
            subobject_type::RASTERIZER2 => Some((4, 40)),
            subobject_type::DEPTH_STENCIL => Some((4, 52)),
            subobject_type::DEPTH_STENCIL1 => Some((4, 56)),
            subobject_type::DEPTH_STENCIL2 => Some((4, 60)),
            subobject_type::RENDER_TARGET_FORMATS => Some((4, 36)),
            subobject_type::SAMPLE_DESC => Some((4, 8)),
            subobject_type::SAMPLE_MASK
            | subobject_type::IB_STRIP_CUT_VALUE
            | subobject_type::PRIMITIVE_TOPOLOGY
            | subobject_type::DEPTH_STENCIL_FORMAT
            | subobject_type::NODE_MASK
            | subobject_type::FLAGS => Some((4, 4)),
            _ => None,
        };

        let Some((inner_align, inner_size)) = layout else {
            // Fail closed on unknown subobject types: stop decoding without misreading offsets.
            out.stopped_at_unknown_type = Some(ty);
            break;
        };

        let inner_start = align_up(cursor + 4, inner_align);
        let Some(inner_end) = inner_start.checked_add(inner_size) else {
            return Err(StreamDecodeError::TruncatedSubobject {
                subobject_type: ty,
                offset: cursor,
                needed: inner_size,
                stream_len: stream.len(),
            });
        };
        if inner_end > stream.len() {
            return Err(StreamDecodeError::TruncatedSubobject {
                subobject_type: ty,
                offset: cursor,
                needed: inner_end - cursor,
                stream_len: stream.len(),
            });
        }
        let payload = &stream[inner_start..inner_end];

        match ty {
            subobject_type::ROOT_SIGNATURE => {
                let ptr = read_u64_le(payload, 0).unwrap_or(0);
                if ptr != 0 {
                    out.root_signature_ptr = Some(ptr);
                }
            }
            subobject_type::VS
            | subobject_type::PS
            | subobject_type::DS
            | subobject_type::HS
            | subobject_type::GS
            | subobject_type::CS
            | subobject_type::AS
            | subobject_type::MS => {
                let ptr = read_u64_le(payload, 0).unwrap_or(0);
                let len = read_u64_le(payload, 8).unwrap_or(0) as usize;
                let sref = if ptr != 0 && len > 0 {
                    Some(ShaderBytecodeRef { ptr, len })
                } else {
                    None
                };
                match ty {
                    subobject_type::VS => out.vs = sref,
                    subobject_type::PS => out.ps = sref,
                    subobject_type::DS => out.ds = sref,
                    subobject_type::HS => out.hs = sref,
                    subobject_type::GS => out.gs = sref,
                    subobject_type::CS => out.cs = sref,
                    subobject_type::AS => out.as_shader = sref,
                    subobject_type::MS => out.ms = sref,
                    _ => {}
                }
            }
            subobject_type::BLEND => {
                out.blend = parse_blend_desc_bytes(payload);
            }
            subobject_type::SAMPLE_MASK => {
                out.sample_mask = read_u32_le(payload, 0);
            }
            subobject_type::RASTERIZER => {
                out.rasterizer = parse_rasterizer_desc_bytes(payload, false);
            }
            subobject_type::RASTERIZER1 => {
                out.rasterizer = parse_rasterizer_desc_bytes(payload, true);
            }
            subobject_type::RASTERIZER2 => {
                out.rasterizer = parse_rasterizer_desc2_bytes(payload);
            }
            subobject_type::DEPTH_STENCIL => {
                out.depth_stencil = parse_depth_stencil_desc_bytes(payload, false);
            }
            subobject_type::DEPTH_STENCIL1 => {
                out.depth_stencil = parse_depth_stencil_desc_bytes(payload, true);
            }
            subobject_type::DEPTH_STENCIL2 => {
                out.depth_stencil = parse_depth_stencil_desc2_bytes(payload);
            }
            subobject_type::INPUT_LAYOUT => {
                out.input_element_count = read_u32_le(payload, 8);
            }
            subobject_type::IB_STRIP_CUT_VALUE => {
                out.ib_strip_cut_value = read_u32_le(payload, 0);
            }
            subobject_type::PRIMITIVE_TOPOLOGY => {
                out.primitive_topology_type = read_u32_le(payload, 0);
            }
            subobject_type::RENDER_TARGET_FORMATS => {
                // D3D12_RT_FORMAT_ARRAY: RTFormats[8] (bytes 0..32), NumRenderTargets (bytes 32..36)
                let num_rts = read_u32_le(payload, 32).unwrap_or(0).min(8) as usize;
                let mut fmts = Vec::with_capacity(num_rts);
                for i in 0..num_rts {
                    fmts.push(read_u32_le(payload, i * 4).unwrap_or(0));
                }
                out.rt_formats = fmts;
            }
            subobject_type::DEPTH_STENCIL_FORMAT => {
                out.dsv_format = read_u32_le(payload, 0);
            }
            subobject_type::SAMPLE_DESC => {
                out.sample_desc = Some(SampleDescSummary {
                    count: read_u32_le(payload, 0).unwrap_or(1),
                    quality: read_u32_le(payload, 4).unwrap_or(0),
                });
            }
            subobject_type::NODE_MASK => {
                out.node_mask = read_u32_le(payload, 0);
            }
            subobject_type::FLAGS => {
                out.flags = read_u32_le(payload, 0);
            }
            subobject_type::STREAM_OUTPUT
            | subobject_type::CACHED_PSO
            | subobject_type::VIEW_INSTANCING => {}
            _ => {}
        }

        out.subobject_count += 1;
        cursor = align_up(inner_end, 8);
    }

    Ok(out)
}

// =============================================================================
// 5. PIX Event String Decoder (ANSI / UTF-16LE / PIX3 Blob)
// =============================================================================

pub const PIX_EVENT_UNICODE_VERSION: u32 = 0;
pub const PIX_EVENT_ANSI_VERSION: u32 = 1;
pub const PIX_EVENT_PIX3BLOB_VERSION: u32 = 2;

/// Decodes a `ID3D12GraphicsCommandList::BeginEvent(Metadata, pData, Size)` payload into a clean
/// pass name string.
pub fn decode_pix_event_name(metadata: u32, data: &[u8]) -> String {
    if data.is_empty() {
        return String::new();
    }
    match metadata {
        PIX_EVENT_ANSI_VERSION => {
            let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
            String::from_utf8_lossy(&data[..end]).trim().to_owned()
        }
        PIX_EVENT_UNICODE_VERSION => {
            let mut units = Vec::with_capacity(data.len() / 2);
            for pair in data.chunks_exact(2) {
                let u = u16::from_le_bytes([pair[0], pair[1]]);
                if u == 0 {
                    break;
                }
                units.push(u);
            }
            String::from_utf16_lossy(&units).trim().to_owned()
        }
        PIX_EVENT_PIX3BLOB_VERSION => decode_pix3_blob_name(data),
        _ => {
            // Heuristic fallback: detect UTF-16LE (every odd byte 0 for ASCII prefix) vs UTF-8.
            if data.len() >= 4 && data[0].is_ascii_graphic() && data[1] == 0 && data[3] == 0 {
                decode_pix_event_name(PIX_EVENT_UNICODE_VERSION, data)
            } else {
                decode_pix_event_name(PIX_EVENT_ANSI_VERSION, data)
            }
        }
    }
}

/// Decodes the format/label string from a WinPixEventRuntime v2/v3 binary event blob.
/// Layout (64-bit QWORDs): `[0]=Header`, `[1]=Color`, `[2]=StringInfo (bits 59..55 = chunkSize,
/// bit 54 = isANSI)`, `[3..]=NUL-terminated string bytes`.
fn decode_pix3_blob_name(data: &[u8]) -> String {
    if data.len() < 32 {
        return String::new();
    }
    let str_info = read_u64_le(data, 16).unwrap_or(0);
    let is_ansi = ((str_info >> 54) & 1) != 0;
    let payload = &data[24..];
    if is_ansi {
        decode_pix_event_name(PIX_EVENT_ANSI_VERSION, payload)
    } else {
        decode_pix_event_name(PIX_EVENT_UNICODE_VERSION, payload)
    }
}

// =============================================================================
// 6. DXGI Format Names, Deduplication Store & Frame Pass Recorder
// =============================================================================

pub fn dxgi_format_name(fmt: u32) -> &'static str {
    match fmt {
        0 => "UNKNOWN",
        2 => "R32G32B32A32_FLOAT",
        3 => "R32G32B32A32_UINT",
        10 => "R16G16B16A16_FLOAT",
        11 => "R16G16B16A16_UNORM",
        16 => "R32G32_FLOAT",
        17 => "R32G32_UINT",
        20 => "D32_FLOAT_S8X24_UINT",
        24 => "R10G10B10A2_UNORM",
        26 => "R11G11B10_FLOAT",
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
        87 => "B8G8R8A8_UNORM",
        91 => "B8G8R8A8_UNORM_SRGB",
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
    pub shaders: BTreeMap<String, String>, // stage ("VS","PS","CS","MS","AS","GS","HS","DS") -> sha256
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
        key.push_str(&format!("|dsv={:?}|sd={:?}|sm={:?}|pt={:?}",
            self.dsv_format, self.sample_desc, self.sample_mask, self.primitive_topology_type));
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

/// Process-lifetime deduplicated store of captured shaders, root signatures, PSOs, and COM pointer maps.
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
}

impl CaptureStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deduplicates a shader blob by SHA-256 and parses its DXBC/DXIL container on first sight.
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

    /// Deduplicates a serialized root signature by SHA-256 and maps its live COM pointer.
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

    /// Deduplicates a PSO by content hash and maps its live COM `ID3D12PipelineState*` pointer.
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
}

impl PassRecord {
    pub fn total_draws(&self) -> u64 {
        self.draw_instanced_count
            + self.draw_indexed_count
            + self.dispatch_mesh_count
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
    cmd_lists: HashMap<usize, CmdListTrackState>,
}

impl CapturedFrame {
    pub fn new() -> Self {
        Self::default()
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
        let pass_index = self.passes.len();
        self.passes.push(PassRecord {
            pass_index,
            name: label,
            path,
            depth,
            ..PassRecord::default()
        });
        state.active_pass_idx = Some(pass_index);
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
            state.active_pass_idx = self
                .passes
                .iter()
                .rposition(|p| p.path == parent_path);
        }
    }

    pub fn on_set_pipeline_state(&mut self, cmd_list_id: usize, pso_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_pso_ptr = pso_ptr;
    }

    pub fn on_set_graphics_root_signature(&mut self, cmd_list_id: usize, rs_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_gfx_rs_ptr = rs_ptr;
    }

    pub fn on_set_compute_root_signature(&mut self, cmd_list_id: usize, rs_ptr: usize) {
        let state = self.cmd_lists.entry(cmd_list_id).or_default();
        state.bound_comp_rs_ptr = rs_ptr;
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
                self.passes.push(PassRecord {
                    pass_index: idx,
                    name: "<unscoped>".to_owned(),
                    path: "<unscoped>".to_owned(),
                    depth: 0,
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

        // Record RT/DSV formats from the bound PSO first, falling back to tracked RTV/DSV descriptors.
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
                    .filter_map(|h| store.rtv_handle_to_format.get(h).copied())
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
                    state
                        .bound_dsv
                        .and_then(|h| store.dsv_handle_to_format.get(&h).copied())
                });
        }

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

// =============================================================================
// 7. Atomic Manifest & Content-Addressed Artifact Flush
// =============================================================================

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlushReport {
    pub out_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub shaders_written: usize,
    pub shaders_reused: usize,
    pub rootsigs_written: usize,
    pub rootsigs_reused: usize,
    pub pso_count: usize,
    pub pass_count: usize,
    pub total_draws: u64,
    pub total_dispatches: u64,
}

fn write_file_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("artifact");
    let tmp_path = parent.join(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    // On Windows, `fs::rename` fails if destination already exists; replace atomically/cleanly.
    if let Err(err) = fs::rename(&tmp_path, target) {
        if target.exists() {
            let _ = fs::remove_file(target);
            fs::rename(&tmp_path, target).map_err(|e2| {
                let _ = fs::remove_file(&tmp_path);
                e2
            })?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    }
    Ok(())
}

#[inline]
fn json_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Serializes the captured frame manifest to deterministic, pretty-printed JSON.
pub fn serialize_manifest_json(
    frame_index: u64,
    world_active: bool,
    store: &CaptureStore,
    frame: &CapturedFrame,
) -> String {
    use std::fmt::Write as _;

    let total_draws =
        frame.total_draw_instanced + frame.total_draw_indexed + frame.total_dispatch_mesh;
    let mut s = String::with_capacity(8192);
    s.push_str("{\n");
    let _ = writeln!(s, "  \"schema_version\": {MANIFEST_SCHEMA_VERSION},");
    let _ = writeln!(s, "  \"frame_index\": {frame_index},");
    let _ = writeln!(s, "  \"world_active\": {world_active},");

    // Summary block
    s.push_str("  \"summary\": {\n");
    let _ = writeln!(s, "    \"total_passes\": {},", frame.passes.len());
    let _ = writeln!(s, "    \"total_draws\": {total_draws},");
    let _ = writeln!(
        s,
        "    \"total_draw_instanced\": {},",
        frame.total_draw_instanced
    );
    let _ = writeln!(
        s,
        "    \"total_draw_indexed_instanced\": {},",
        frame.total_draw_indexed
    );
    let _ = writeln!(s, "    \"total_dispatches\": {},", frame.total_dispatches);
    let _ = writeln!(
        s,
        "    \"total_dispatch_mesh\": {},",
        frame.total_dispatch_mesh
    );
    let _ = writeln!(
        s,
        "    \"total_execute_indirect\": {},",
        frame.total_execute_indirect
    );
    let _ = writeln!(s, "    \"unique_shaders\": {},", store.shaders.len());
    let _ = writeln!(
        s,
        "    \"unique_root_signatures\": {},",
        store.root_sigs.len()
    );
    let _ = writeln!(s, "    \"unique_psos\": {},", store.psos.len());
    let _ = writeln!(
        s,
        "    \"shader_dedup_hits\": {},",
        store.shader_dedup_hits
    );
    let _ = writeln!(
        s,
        "    \"rootsig_dedup_hits\": {},",
        store.rootsig_dedup_hits
    );
    let _ = writeln!(s, "    \"pso_dedup_hits\": {},", store.pso_dedup_hits);
    let _ = writeln!(
        s,
        "    \"unresolved_pso_binds\": {},",
        frame.unresolved_pso_binds
    );
    let _ = writeln!(s, "    \"events_truncated\": {}", frame.events_truncated);
    s.push_str("  },\n");

    // Deduplicated shaders
    s.push_str("  \"shaders\": [\n");
    for (i, (hash, sh)) in store.shaders.iter().enumerate() {
        let p = &sh.parsed;
        let comma = if i + 1 < store.shaders.len() { "," } else { "" };
        s.push_str("    {\n");
        let _ = writeln!(s, "      \"sha256\": \"{}\",", json_escape(hash));
        let _ = writeln!(s, "      \"path\": \"shaders/{}.dxil\",", json_escape(hash));
        let _ = writeln!(s, "      \"format\": \"{}\",", p.format.as_str());
        let _ = writeln!(s, "      \"stage\": \"{}\",", p.stage.as_str());
        let _ = writeln!(
            s,
            "      \"shader_model\": \"{}_{}\",",
            p.stage.profile_prefix(),
            p.shader_model
        );
        match p.dxil_version {
            Some((maj, min)) => {
                let _ = writeln!(s, "      \"dxil_version\": \"{maj}.{min}\",");
            }
            None => {
                s.push_str("      \"dxil_version\": null,\n");
            }
        }
        let _ = writeln!(s, "      \"byte_size\": {},", p.blob_size);
        let _ = writeln!(s, "      \"container_size\": {},", p.container_size);
        let _ = writeln!(s, "      \"has_bitcode\": {},", p.has_bitcode);
        let _ = writeln!(s, "      \"bitcode_size\": {},", p.bitcode_size);
        let _ = writeln!(
            s,
            "      \"has_embedded_root_signature\": {},",
            p.has_embedded_root_signature
        );
        match p.feature_flags {
            Some(ff) => {
                let _ = writeln!(s, "      \"feature_flags\": {ff},");
            }
            None => {
                s.push_str("      \"feature_flags\": null,\n");
            }
        }
        s.push_str("      \"parts\": [");
        for (pi, part) in p.parts.iter().enumerate() {
            if pi > 0 {
                s.push_str(", ");
            }
            let _ = write!(s, "\"{}\"", json_escape(&part.fourcc_str()));
        }
        s.push_str("]\n");
        let _ = writeln!(s, "    }}{comma}");
    }
    s.push_str("  ],\n");

    // Deduplicated root signatures
    s.push_str("  \"root_signatures\": [\n");
    for (i, (hash, rs)) in store.root_sigs.iter().enumerate() {
        let p = &rs.parsed;
        let comma = if i + 1 < store.root_sigs.len() { "," } else { "" };
        s.push_str("    {\n");
        let _ = writeln!(s, "      \"sha256\": \"{}\",", json_escape(hash));
        let _ = writeln!(s, "      \"path\": \"rootsigs/{}.rts0\",", json_escape(hash));
        let _ = writeln!(s, "      \"byte_size\": {},", p.byte_size);
        let _ = writeln!(s, "      \"wrapped_in_dxbc\": {},", p.wrapped_in_dxbc);
        let _ = writeln!(s, "      \"version\": {},", p.version);
        let _ = writeln!(s, "      \"num_parameters\": {},", p.num_parameters);
        let _ = writeln!(
            s,
            "      \"num_static_samplers\": {},",
            p.num_static_samplers
        );
        let _ = writeln!(s, "      \"flags\": {}", p.flags);
        let _ = writeln!(s, "    }}{comma}");
    }
    s.push_str("  ],\n");

    // Deduplicated PSOs
    s.push_str("  \"psos\": [\n");
    for (i, (hash, pso)) in store.psos.iter().enumerate() {
        let comma = if i + 1 < store.psos.len() { "," } else { "" };
        s.push_str("    {\n");
        let _ = writeln!(s, "      \"pso_hash\": \"{}\",", json_escape(hash));
        let _ = writeln!(s, "      \"kind\": \"{}\",", pso.kind.as_str());
        match &pso.root_signature_sha256 {
            Some(rsh) => {
                let _ = writeln!(s, "      \"root_signature_sha256\": \"{}\",", json_escape(rsh));
            }
            None => s.push_str("      \"root_signature_sha256\": null,\n"),
        }
        s.push_str("      \"shaders\": {");
        for (si, (stage, shash)) in pso.shaders.iter().enumerate() {
            if si > 0 {
                s.push_str(", ");
            }
            let _ = write!(
                s,
                "\"{}\": \"{}\"",
                json_escape(stage),
                json_escape(shash)
            );
        }
        s.push_str("},\n");

        s.push_str("      \"rt_formats\": [");
        for (fi, &fmt) in pso.rt_formats.iter().enumerate() {
            if fi > 0 {
                s.push_str(", ");
            }
            let _ = write!(
                s,
                "{{\"dxgi\": {fmt}, \"name\": \"{}\"}}",
                dxgi_format_name(fmt)
            );
        }
        s.push_str("],\n");

        match pso.dsv_format {
            Some(fmt) if fmt != 0 => {
                let _ = writeln!(
                    s,
                    "      \"dsv_format\": {{\"dxgi\": {fmt}, \"name\": \"{}\"}},",
                    dxgi_format_name(fmt)
                );
            }
            _ => s.push_str("      \"dsv_format\": null,\n"),
        }

        match pso.sample_desc {
            Some(sd) => {
                let _ = writeln!(
                    s,
                    "      \"sample_desc\": {{\"count\": {}, \"quality\": {}}},",
                    sd.count, sd.quality
                );
            }
            None => s.push_str("      \"sample_desc\": null,\n"),
        }

        match &pso.blend {
            Some(b) => {
                let rt0 = b.render_targets[0];
                let _ = writeln!(
                    s,
                    "      \"blend\": {{\"alpha_to_coverage\": {}, \"independent_blend\": {}, \"rt0_blend_enable\": {}, \"rt0_src_blend\": {}, \"rt0_dest_blend\": {}, \"rt0_blend_op\": {}, \"rt0_src_blend_alpha\": {}, \"rt0_dest_blend_alpha\": {}, \"rt0_blend_op_alpha\": {}, \"rt0_write_mask\": {}}},",
                    b.alpha_to_coverage_enable,
                    b.independent_blend_enable,
                    rt0.blend_enable,
                    rt0.src_blend,
                    rt0.dest_blend,
                    rt0.blend_op,
                    rt0.src_blend_alpha,
                    rt0.dest_blend_alpha,
                    rt0.blend_op_alpha,
                    rt0.write_mask
                );
            }
            None => s.push_str("      \"blend\": null,\n"),
        }

        match pso.rasterizer {
            Some(r) => {
                let _ = writeln!(
                    s,
                    "      \"rasterizer\": {{\"fill_mode\": {}, \"cull_mode\": {}, \"front_ccw\": {}, \"depth_bias\": {}, \"depth_bias_clamp\": {}, \"slope_scaled_depth_bias\": {}, \"depth_clip_enable\": {}, \"conservative_raster\": {}}},",
                    r.fill_mode,
                    r.cull_mode,
                    r.front_counter_clockwise,
                    json_f32(r.depth_bias),
                    json_f32(r.depth_bias_clamp),
                    json_f32(r.slope_scaled_depth_bias),
                    r.depth_clip_enable,
                    r.conservative_raster
                );
            }
            None => s.push_str("      \"rasterizer\": null,\n"),
        }

        match pso.depth_stencil {
            Some(ds) => {
                let _ = writeln!(
                    s,
                    "      \"depth_stencil\": {{\"depth_enable\": {}, \"depth_write_mask\": {}, \"depth_func\": {}, \"stencil_enable\": {}, \"depth_bounds_test_enable\": {}}}",
                    ds.depth_enable,
                    ds.depth_write_mask,
                    ds.depth_func,
                    ds.stencil_enable,
                    ds.depth_bounds_test_enable
                );
            }
            None => s.push_str("      \"depth_stencil\": null\n"),
        }
        let _ = writeln!(s, "    }}{comma}");
    }
    s.push_str("  ],\n");

    // Ordered RDG / PIX pass timeline
    s.push_str("  \"passes\": [\n");
    for (i, pass) in frame.passes.iter().enumerate() {
        let comma = if i + 1 < frame.passes.len() { "," } else { "" };
        s.push_str("    {\n");
        let _ = writeln!(s, "      \"pass_index\": {},", pass.pass_index);
        let _ = writeln!(s, "      \"name\": \"{}\",", json_escape(&pass.name));
        let _ = writeln!(s, "      \"path\": \"{}\",", json_escape(&pass.path));
        let _ = writeln!(s, "      \"depth\": {},", pass.depth);
        let _ = writeln!(s, "      \"draw_count\": {},", pass.total_draws());
        let _ = writeln!(
            s,
            "      \"draw_instanced_count\": {},",
            pass.draw_instanced_count
        );
        let _ = writeln!(
            s,
            "      \"draw_indexed_count\": {},",
            pass.draw_indexed_count
        );
        let _ = writeln!(s, "      \"dispatch_count\": {},", pass.dispatch_count);
        let _ = writeln!(
            s,
            "      \"dispatch_mesh_count\": {},",
            pass.dispatch_mesh_count
        );
        let _ = writeln!(
            s,
            "      \"execute_indirect_count\": {},",
            pass.execute_indirect_count
        );

        s.push_str("      \"pso_hashes\": [");
        for (pi, h) in pass.pso_hashes.iter().enumerate() {
            if pi > 0 {
                s.push_str(", ");
            }
            let _ = write!(s, "\"{}\"", json_escape(h));
        }
        s.push_str("],\n");

        s.push_str("      \"root_signature_hashes\": [");
        for (ri, h) in pass.root_signature_hashes.iter().enumerate() {
            if ri > 0 {
                s.push_str(", ");
            }
            let _ = write!(s, "\"{}\"", json_escape(h));
        }
        s.push_str("],\n");

        s.push_str("      \"rt_formats\": [");
        for (fi, &fmt) in pass.rt_formats.iter().enumerate() {
            if fi > 0 {
                s.push_str(", ");
            }
            let _ = write!(
                s,
                "{{\"dxgi\": {fmt}, \"name\": \"{}\"}}",
                dxgi_format_name(fmt)
            );
        }
        s.push_str("],\n");

        match pass.dsv_format {
            Some(fmt) if fmt != 0 => {
                let _ = writeln!(
                    s,
                    "      \"dsv_format\": {{\"dxgi\": {fmt}, \"name\": \"{}\"}},",
                    dxgi_format_name(fmt)
                );
            }
            _ => s.push_str("      \"dsv_format\": null,\n"),
        }

        s.push_str("      \"events\": [");
        for (ei, ev) in pass.events.iter().enumerate() {
            if ei > 0 {
                s.push_str(", ");
            }
            let pso_json = match &ev.pso_hash {
                Some(h) => format!("\"{}\"", json_escape(h)),
                None => "null".to_owned(),
            };
            let rs_json = match &ev.root_signature_sha256 {
                Some(h) => format!("\"{}\"", json_escape(h)),
                None => "null".to_owned(),
            };
            let _ = write!(
                s,
                "{{\"op\": \"{}\", \"pso\": {pso_json}, \"rs\": {rs_json}, \"rt_count\": {}, \"has_dsv\": {}, \"args\": [{}, {}, {}, {}]}}",
                ev.op.as_str(),
                ev.rt_count,
                ev.has_dsv,
                ev.args[0],
                ev.args[1],
                ev.args[2],
                ev.args[3]
            );
        }
        s.push_str("]\n");
        let _ = writeln!(s, "    }}{comma}");
    }
    s.push_str("  ]\n");
    s.push_str("}\n");
    s
}

/// Atomically flushes deduplicated `shaders/<sha256>.dxil`, `rootsigs/<sha256>.rts0`, and
/// `manifest.json` (written last!) into `out_dir`.
pub fn flush_capture_atomic(
    out_dir: &Path,
    frame_index: u64,
    world_active: bool,
    store: &CaptureStore,
    frame: &CapturedFrame,
) -> std::io::Result<FlushReport> {
    let shaders_dir = out_dir.join("shaders");
    let rootsigs_dir = out_dir.join("rootsigs");
    fs::create_dir_all(&shaders_dir)?;
    fs::create_dir_all(&rootsigs_dir)?;

    let mut shaders_written = 0usize;
    let mut shaders_reused = 0usize;
    for (hash, sh) in &store.shaders {
        let dst = shaders_dir.join(format!("{hash}.dxil"));
        if dst.metadata().is_ok_and(|m| m.len() == sh.bytes.len() as u64) {
            shaders_reused += 1;
        } else {
            write_file_atomic(&dst, &sh.bytes)?;
            shaders_written += 1;
        }
    }

    let mut rootsigs_written = 0usize;
    let mut rootsigs_reused = 0usize;
    for (hash, rs) in &store.root_sigs {
        let dst = rootsigs_dir.join(format!("{hash}.rts0"));
        if dst.metadata().is_ok_and(|m| m.len() == rs.bytes.len() as u64) {
            rootsigs_reused += 1;
        } else {
            write_file_atomic(&dst, &rs.bytes)?;
            rootsigs_written += 1;
        }
    }

    let manifest_json = serialize_manifest_json(frame_index, world_active, store, frame);
    let manifest_path = out_dir.join("manifest.json");
    write_file_atomic(&manifest_path, manifest_json.as_bytes())?;

    let total_draws =
        frame.total_draw_instanced + frame.total_draw_indexed + frame.total_dispatch_mesh;
    Ok(FlushReport {
        out_dir: out_dir.to_path_buf(),
        manifest_path,
        shaders_written,
        shaders_reused,
        rootsigs_written,
        rootsigs_reused,
        pso_count: store.psos.len(),
        pass_count: frame.passes.len(),
        total_draws,
        total_dispatches: frame.total_dispatches,
    })
}

// =============================================================================
// 8. Windows D3D12 COM Vtable Hooks & Present Frame Driver (`#[cfg(windows)]`)
// =============================================================================

#[cfg(windows)]
mod win_capture {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::mem::{align_of, offset_of, size_of};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use ark_ue_bridge::hooks::ENGINE_GET_CURRENT_PLAY_WORLD;
    use ark_ue_bridge::{MemoryReader, RawProcessMemory, globals};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BLEND_DESC, D3D12_CACHED_PIPELINE_STATE, D3D12_COMMAND_LIST_TYPE_COMPUTE,
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMPUTE_PIPELINE_STATE_DESC,
        D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DEPTH_STENCIL_DESC, D3D12_DEPTH_STENCIL_DESC1,
        D3D12_DEPTH_STENCIL_DESC2, D3D12_DEPTH_STENCIL_VIEW_DESC,
        D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_INPUT_LAYOUT_DESC,
        D3D12_PIPELINE_STATE_STREAM_DESC, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL2,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_NODE_MASK,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER1,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER2,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_STREAM_OUTPUT,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_RASTERIZER_DESC, D3D12_RASTERIZER_DESC1,
        D3D12_RASTERIZER_DESC2, D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RT_FORMAT_ARRAY,
        D3D12_SHADER_BYTECODE, D3D12_STREAM_OUTPUT_DESC, D3D12_VIEW_INSTANCING_DESC,
        ID3D12CommandAllocator, ID3D12CommandQueue, ID3D12Device, ID3D12Device_Vtbl,
        ID3D12Device2, ID3D12Device2_Vtbl, ID3D12GraphicsCommandList,
        ID3D12GraphicsCommandList_Vtbl, ID3D12GraphicsCommandList6,
        ID3D12GraphicsCommandList6_Vtbl,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows_core::{GUID, IUnknown, Interface};

    use super::{
        BlendStateSummary, CaptureConfig, CaptureStore, CapturedFrame, DepthStencilStateSummary,
        DrawOpKind, FrameTriggerMachine, PsoKind, PsoRecord, RasterizerStateSummary,
        RenderTargetBlendSummary, SampleDescSummary, TriggerTransition, decode_pipeline_state_stream,
        decode_pix_event_name, flush_capture_atomic,
    };
    use crate::host_abi::ClientHostApi;

    // Compile-time proofs that our pure stream decoder's byte layouts match Win64 `d3d12.h` 1:1.
    const _: () = {
        assert!(size_of::<D3D12_SHADER_BYTECODE>() == 16);
        assert!(align_of::<D3D12_SHADER_BYTECODE>() == 8);
        assert!(size_of::<D3D12_STREAM_OUTPUT_DESC>() == 32);
        assert!(align_of::<D3D12_STREAM_OUTPUT_DESC>() == 8);
        assert!(size_of::<D3D12_BLEND_DESC>() == 328);
        assert!(align_of::<D3D12_BLEND_DESC>() == 4);
        assert!(size_of::<D3D12_RASTERIZER_DESC>() == 44);
        assert!(align_of::<D3D12_RASTERIZER_DESC>() == 4);
        assert!(size_of::<D3D12_RASTERIZER_DESC1>() == 44);
        assert!(align_of::<D3D12_RASTERIZER_DESC1>() == 4);
        assert!(size_of::<D3D12_RASTERIZER_DESC2>() == 40);
        assert!(align_of::<D3D12_RASTERIZER_DESC2>() == 4);
        assert!(size_of::<D3D12_DEPTH_STENCIL_DESC>() == 52);
        assert!(align_of::<D3D12_DEPTH_STENCIL_DESC>() == 4);
        assert!(size_of::<D3D12_DEPTH_STENCIL_DESC1>() == 56);
        assert!(align_of::<D3D12_DEPTH_STENCIL_DESC1>() == 4);
        assert!(size_of::<D3D12_DEPTH_STENCIL_DESC2>() == 60);
        assert!(align_of::<D3D12_DEPTH_STENCIL_DESC2>() == 4);
        assert!(size_of::<D3D12_INPUT_LAYOUT_DESC>() == 16);
        assert!(align_of::<D3D12_INPUT_LAYOUT_DESC>() == 8);
        assert!(size_of::<D3D12_RT_FORMAT_ARRAY>() == 36);
        assert!(align_of::<D3D12_RT_FORMAT_ARRAY>() == 4);
        assert!(size_of::<DXGI_SAMPLE_DESC>() == 8);
        assert!(align_of::<DXGI_SAMPLE_DESC>() == 4);
        assert!(size_of::<D3D12_CACHED_PIPELINE_STATE>() == 16);
        assert!(align_of::<D3D12_CACHED_PIPELINE_STATE>() == 8);
        assert!(size_of::<D3D12_VIEW_INSTANCING_DESC>() == 24);
        assert!(align_of::<D3D12_VIEW_INSTANCING_DESC>() == 8);

        // Compile-time proofs that every `subobject_type::*` constant matches `d3d12.h`.
        use super::subobject_type as st;
        assert!(st::ROOT_SIGNATURE == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE.0 as u32);
        assert!(st::VS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS.0 as u32);
        assert!(st::PS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS.0 as u32);
        assert!(st::DS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS.0 as u32);
        assert!(st::HS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS.0 as u32);
        assert!(st::GS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS.0 as u32);
        assert!(st::CS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0 as u32);
        assert!(st::STREAM_OUTPUT == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_STREAM_OUTPUT.0 as u32);
        assert!(st::BLEND == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND.0 as u32);
        assert!(st::SAMPLE_MASK == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK.0 as u32);
        assert!(st::RASTERIZER == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER.0 as u32);
        assert!(st::DEPTH_STENCIL == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL.0 as u32);
        assert!(st::INPUT_LAYOUT == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT.0 as u32);
        assert!(
            st::IB_STRIP_CUT_VALUE
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE.0 as u32
        );
        assert!(
            st::PRIMITIVE_TOPOLOGY
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY.0 as u32
        );
        assert!(
            st::RENDER_TARGET_FORMATS
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS.0 as u32
        );
        assert!(
            st::DEPTH_STENCIL_FORMAT
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT.0 as u32
        );
        assert!(st::SAMPLE_DESC == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC.0 as u32);
        assert!(st::NODE_MASK == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_NODE_MASK.0 as u32);
        assert!(st::CACHED_PSO == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO.0 as u32);
        assert!(st::FLAGS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS.0 as u32);
        assert!(st::DEPTH_STENCIL1 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1.0 as u32);
        assert!(
            st::VIEW_INSTANCING == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING.0 as u32
        );
        assert!(st::AS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS.0 as u32);
        assert!(st::MS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS.0 as u32);
        assert!(st::DEPTH_STENCIL2 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL2.0 as u32);
        assert!(st::RASTERIZER1 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER1.0 as u32);
        assert!(st::RASTERIZER2 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER2.0 as u32);
    };

    // Compile-time verified COM vtable slot indices derived directly from `windows` crate vtables.
    const SLOT_DEV_CREATE_GRAPHICS_PSO: usize =
        offset_of!(ID3D12Device_Vtbl, CreateGraphicsPipelineState) / size_of::<usize>();
    const SLOT_DEV_CREATE_COMPUTE_PSO: usize =
        offset_of!(ID3D12Device_Vtbl, CreateComputePipelineState) / size_of::<usize>();
    const SLOT_DEV_CREATE_ROOT_SIG: usize =
        offset_of!(ID3D12Device_Vtbl, CreateRootSignature) / size_of::<usize>();
    const SLOT_DEV_CREATE_RTV: usize =
        offset_of!(ID3D12Device_Vtbl, CreateRenderTargetView) / size_of::<usize>();
    const SLOT_DEV_CREATE_DSV: usize =
        offset_of!(ID3D12Device_Vtbl, CreateDepthStencilView) / size_of::<usize>();
    const SLOT_DEV2_CREATE_PIPELINE_STATE: usize =
        offset_of!(ID3D12Device2_Vtbl, CreatePipelineState) / size_of::<usize>();

    const SLOT_CL_RESET: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, Reset) / size_of::<usize>();
    const SLOT_CL_DRAW_INSTANCED: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, DrawInstanced) / size_of::<usize>();
    const SLOT_CL_DRAW_INDEXED_INSTANCED: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, DrawIndexedInstanced) / size_of::<usize>();
    const SLOT_CL_DISPATCH: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, Dispatch) / size_of::<usize>();
    const SLOT_CL_SET_PIPELINE_STATE: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, SetPipelineState) / size_of::<usize>();
    const SLOT_CL_SET_COMPUTE_ROOT_SIG: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, SetComputeRootSignature) / size_of::<usize>();
    const SLOT_CL_SET_GRAPHICS_ROOT_SIG: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, SetGraphicsRootSignature) / size_of::<usize>();
    const SLOT_CL_OM_SET_RENDER_TARGETS: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, OMSetRenderTargets) / size_of::<usize>();
    const SLOT_CL_EXECUTE_INDIRECT: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, ExecuteIndirect) / size_of::<usize>();
    const SLOT_CL_BEGIN_EVENT: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, BeginEvent) / size_of::<usize>();
    const SLOT_CL_END_EVENT: usize =
        offset_of!(ID3D12GraphicsCommandList_Vtbl, EndEvent) / size_of::<usize>();
    const SLOT_CL6_DISPATCH_MESH: usize =
        offset_of!(ID3D12GraphicsCommandList6_Vtbl, DispatchMesh) / size_of::<usize>();

    // Verified `ArkAscended.exe` (98.15, TS 0x8B49AECB) `FD3D12Viewport::PresentChecked` & struct offsets.
    const FD3D12_VIEWPORT_PRESENT_CHECKED_RVA: u32 = 0x0499_A9A0;
    const FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE: &[u8] = &[
        0x40, 0x53, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x59, 0x10, 0x48, 0x8B, 0xF9,
    ];
    const VIEWPORT_ADAPTER_OFF: u64 = 0x70;
    const ADAPTER_DEVICE0_OFF: u64 = 0x7E8;
    const DEVICE_DIRECT_QUEUE_OFF: u64 = 0xB50;

    const PAGE_READWRITE: u32 = 0x04;
    const MAX_SHADER_BLOB_BYTES: usize = 64 * 1024 * 1024;
    const MAX_ROOTSIG_BLOB_BYTES: usize = 16 * 1024 * 1024;
    const MAX_STREAM_BYTES: usize = 64 * 1024;
    const MAX_PIX_EVENT_BYTES: usize = 4096;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualProtect(
            lp_address: *const c_void,
            dw_size: usize,
            fl_new_protect: u32,
            lpfl_old_protect: *mut u32,
        ) -> i32;
    }

    type PresentCheckedFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    type GetWorldFn = unsafe extern "system" fn(u64) -> u64;
    type CreateRootSigFn = unsafe extern "system" fn(
        *mut c_void,
        u32,
        *const c_void,
        usize,
        *const GUID,
        *mut *mut c_void,
    ) -> i32;
    type CreateGraphicsPsoFn = unsafe extern "system" fn(
        *mut c_void,
        *const D3D12_GRAPHICS_PIPELINE_STATE_DESC,
        *const GUID,
        *mut *mut c_void,
    ) -> i32;
    type CreateComputePsoFn = unsafe extern "system" fn(
        *mut c_void,
        *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
        *const GUID,
        *mut *mut c_void,
    ) -> i32;
    type CreatePipelineStateFn = unsafe extern "system" fn(
        *mut c_void,
        *const D3D12_PIPELINE_STATE_STREAM_DESC,
        *const GUID,
        *mut *mut c_void,
    ) -> i32;
    type CreateRtvFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const D3D12_RENDER_TARGET_VIEW_DESC,
        D3D12_CPU_DESCRIPTOR_HANDLE,
    );
    type CreateDsvFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const D3D12_DEPTH_STENCIL_VIEW_DESC,
        D3D12_CPU_DESCRIPTOR_HANDLE,
    );

    type ClResetFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;
    type ClDrawInstancedFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32);
    type ClDrawIndexedInstancedFn =
        unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32);
    type ClDispatchFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32);
    type ClDispatchMeshFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32);
    type ClSetPsoFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
    type ClSetRootSigFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
    type ClOmSetRtsFn = unsafe extern "system" fn(
        *mut c_void,
        u32,
        *const D3D12_CPU_DESCRIPTOR_HANDLE,
        i32,
        *const D3D12_CPU_DESCRIPTOR_HANDLE,
    );
    type ClExecuteIndirectFn = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *mut c_void,
        u64,
        *mut c_void,
        u64,
    );
    type ClBeginEventFn = unsafe extern "system" fn(*mut c_void, u32, *const c_void, u32);
    type ClEndEventFn = unsafe extern "system" fn(*mut c_void);

    thread_local! {
        static IN_CAPTURE_HOOK: Cell<u32> = const { Cell::new(0) };
    }

    struct ReentrancyGuard;
    impl ReentrancyGuard {
        #[inline]
        fn try_enter() -> Option<Self> {
            IN_CAPTURE_HOOK.with(|c| {
                if c.get() > 0 {
                    None
                } else {
                    c.set(1);
                    Some(Self)
                }
            })
        }
    }
    impl Drop for ReentrancyGuard {
        fn drop(&mut self) {
            IN_CAPTURE_HOOK.with(|c| c.set(c.get().saturating_sub(1)));
        }
    }

    static ATTACHED: AtomicBool = AtomicBool::new(false);
    static CAPTURING_ACTIVE: AtomicBool = AtomicBool::new(false);
    static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
    static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_PRESENT_CHECKED: AtomicUsize = AtomicUsize::new(0);

    // Original COM function pointers (shared across identical vtables).
    static ORIG_CREATE_ROOT_SIG: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CREATE_GRAPHICS_PSO: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CREATE_COMPUTE_PSO: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CREATE_PIPELINE_STATE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CREATE_RTV: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CREATE_DSV: AtomicUsize = AtomicUsize::new(0);

    static ORIG_CL_RESET: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_DRAW_INSTANCED: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_DRAW_INDEXED: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_DISPATCH: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_DISPATCH_MESH: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_SET_PSO: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_SET_COMPUTE_RS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_SET_GRAPHICS_RS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_OM_SET_RTS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_EXECUTE_INDIRECT: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_BEGIN_EVENT: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CL_END_EVENT: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Copy)]
    struct PatchedSlot {
        vtable: usize,
        slot: usize,
        orig_fn: usize,
    }

    struct CaptureRuntime {
        config: CaptureConfig,
        trigger: FrameTriggerMachine,
        store: CaptureStore,
        frame: CapturedFrame,
        patched_slots: Vec<PatchedSlot>,
    }

    static CAPTURE_STATE: Mutex<Option<CaptureRuntime>> = Mutex::new(None);

    unsafe fn patch_vtable_slot(vtable: *mut usize, slot: usize, new_fn: usize) -> Option<usize> {
        if vtable.is_null() || new_fn == 0 {
            return None;
        }
        let entry = unsafe { vtable.add(slot) };
        let mut old_prot = 0u32;
        if unsafe {
            VirtualProtect(
                entry.cast(),
                size_of::<usize>(),
                PAGE_READWRITE,
                &mut old_prot,
            )
        } == 0
        {
            return None;
        }
        let slot_atomic = unsafe { &*(entry as *const AtomicUsize) };
        let prev = slot_atomic.swap(new_fn, Ordering::AcqRel);
        let mut ignored = 0u32;
        unsafe { VirtualProtect(entry.cast(), size_of::<usize>(), old_prot, &mut ignored) };
        Some(prev)
    }

    fn install_slot_once(
        patched: &mut Vec<PatchedSlot>,
        vtable: *mut usize,
        slot: usize,
        detour: usize,
        orig_atomic: &AtomicUsize,
    ) -> bool {
        if vtable.is_null() {
            return false;
        }
        let cur = unsafe { *vtable.add(slot) };
        if cur == detour {
            return true;
        }
        if let Some(prev) = unsafe { patch_vtable_slot(vtable, slot, detour) } {
            let _ = orig_atomic.compare_exchange(0, prev, Ordering::AcqRel, Ordering::Acquire);
            patched.push(PatchedSlot {
                vtable: vtable as usize,
                slot,
                orig_fn: prev,
            });
            true
        } else {
            false
        }
    }

    /// Opt-in initialization invoked from `asa_payload_attach`.
    /// Zero overhead (single env var check) when `ASA_CAPTURE_D3D12_FRAME` is unset or != `"1"`.
    pub fn attach(host: Option<&ClientHostApi>) -> bool {
        let cfg = CaptureConfig::from_env();
        if !cfg.enabled {
            return false;
        }
        let Some(host_api) = host else {
            eprintln!("asa-client-prof d3d12_capture: skipped (no ClientHostApi)");
            return false;
        };
        if ATTACHED.swap(true, Ordering::AcqRel) {
            return true;
        }

        let base = host_api.exe_base as u64;
        EXE_BASE.store(host_api.exe_base, Ordering::Release);

        // Verify `FD3D12Viewport::PresentChecked` prologue before detouring (fail-closed!).
        let reader = RawProcessMemory;
        let mut buf = [0u8; 16];
        let plen = FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.len();
        if !reader.read_bytes(
            base + u64::from(FD3D12_VIEWPORT_PRESENT_CHECKED_RVA),
            &mut buf[..plen],
        ) || &buf[..plen] != FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE
        {
            ATTACHED.store(false, Ordering::Release);
            eprintln!(
                "asa-client-prof d3d12_capture: PresentChecked prologue mismatch (cutover active or binary drift) -> disabled"
            );
            return false;
        }

        if let Ok(mut guard) = CAPTURE_STATE.lock() {
            *guard = Some(CaptureRuntime {
                trigger: FrameTriggerMachine::new(cfg.trigger_frame_index),
                config: cfg.clone(),
                store: CaptureStore::new(),
                frame: CapturedFrame::new(),
                patched_slots: Vec::with_capacity(24),
            });
        }

        let rc = unsafe {
            (host_api.hook_detour)(
                (base + u64::from(FD3D12_VIEWPORT_PRESENT_CHECKED_RVA)) as usize,
                FD3D12_VIEWPORT_PRESENT_CHECKED_PROLOGUE.as_ptr(),
                plen,
                detour_present_checked as *const () as usize,
                &ORIG_PRESENT_CHECKED,
            )
        };
        if rc != 0 {
            detach();
            eprintln!("asa-client-prof d3d12_capture: hook_detour(PresentChecked) failed rc={rc}");
            return false;
        }

        eprintln!(
            "asa-client-prof d3d12_capture: armed (frame_index={:?}, out={})",
            cfg.trigger_frame_index,
            cfg.out_dir.display()
        );
        true
    }

    /// Cleanly disarms capture and restores every patched COM vtable slot in reverse order.
    pub fn detach() {
        CAPTURING_ACTIVE.store(false, Ordering::Release);
        HOOKS_INSTALLED.store(false, Ordering::Release);
        if !ATTACHED.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut guard) = CAPTURE_STATE.lock() {
            if let Some(rt) = guard.take() {
                for p in rt.patched_slots.into_iter().rev() {
                    let _ = unsafe { patch_vtable_slot(p.vtable as *mut usize, p.slot, p.orig_fn) };
                }
            }
        }
        ORIG_CREATE_ROOT_SIG.store(0, Ordering::Release);
        ORIG_CREATE_GRAPHICS_PSO.store(0, Ordering::Release);
        ORIG_CREATE_COMPUTE_PSO.store(0, Ordering::Release);
        ORIG_CREATE_PIPELINE_STATE.store(0, Ordering::Release);
        ORIG_CREATE_RTV.store(0, Ordering::Release);
        ORIG_CREATE_DSV.store(0, Ordering::Release);
        ORIG_CL_RESET.store(0, Ordering::Release);
        ORIG_CL_DRAW_INSTANCED.store(0, Ordering::Release);
        ORIG_CL_DRAW_INDEXED.store(0, Ordering::Release);
        ORIG_CL_DISPATCH.store(0, Ordering::Release);
        ORIG_CL_DISPATCH_MESH.store(0, Ordering::Release);
        ORIG_CL_SET_PSO.store(0, Ordering::Release);
        ORIG_CL_SET_COMPUTE_RS.store(0, Ordering::Release);
        ORIG_CL_SET_GRAPHICS_RS.store(0, Ordering::Release);
        ORIG_CL_OM_SET_RTS.store(0, Ordering::Release);
        ORIG_CL_EXECUTE_INDIRECT.store(0, Ordering::Release);
        ORIG_CL_BEGIN_EVENT.store(0, Ordering::Release);
        ORIG_CL_END_EVENT.store(0, Ordering::Release);
    }

    fn is_world_active() -> bool {
        let base = EXE_BASE.load(Ordering::Acquire) as u64;
        if base < 0x1_0000 {
            return false;
        }
        let reader = RawProcessMemory;
        let Some(engine) = reader
            .read_u64(base + u64::from(globals::GENGINE_RVA))
            .filter(|&p| p >= 0x1_0000)
        else {
            return false;
        };
        let get_world: GetWorldFn = unsafe {
            std::mem::transmute((base + u64::from(ENGINE_GET_CURRENT_PLAY_WORLD.rva)) as usize)
        };
        unsafe { get_world(engine) != 0 }
    }

    fn try_install_d3d12_vtables(viewport_addr: u64, rt: &mut CaptureRuntime) {
        if HOOKS_INSTALLED.load(Ordering::Acquire) {
            return;
        }
        let reader = RawProcessMemory;
        let Some(adapter_ptr) = reader
            .read_u64(viewport_addr + VIEWPORT_ADAPTER_OFF)
            .filter(|&p| p >= 0x1_0000)
        else {
            return;
        };
        let Some(dev0_ptr) = reader
            .read_u64(adapter_ptr + ADAPTER_DEVICE0_OFF)
            .filter(|&p| p >= 0x1_0000)
        else {
            return;
        };
        let Some(queue_ptr) = reader
            .read_u64(dev0_ptr + DEVICE_DIRECT_QUEUE_OFF)
            .filter(|&p| p >= 0x1_0000)
        else {
            return;
        };

        let queue: ID3D12CommandQueue = unsafe {
            let borrowed = core::mem::ManuallyDrop::new(IUnknown::from_raw(queue_ptr as *mut c_void));
            let Ok(q) = borrowed.cast::<ID3D12CommandQueue>() else {
                return;
            };
            q
        };
        let mut dev_opt: Option<ID3D12Device> = None;
        if unsafe { queue.GetDevice(&mut dev_opt) }.is_err() {
            return;
        }
        let Some(device) = dev_opt else {
            return;
        };

        let dev_vtable = unsafe { *(device.as_raw() as *const *mut usize) };
        install_slot_once(
            &mut rt.patched_slots,
            dev_vtable,
            SLOT_DEV_CREATE_ROOT_SIG,
            detour_create_root_signature as *const () as usize,
            &ORIG_CREATE_ROOT_SIG,
        );
        install_slot_once(
            &mut rt.patched_slots,
            dev_vtable,
            SLOT_DEV_CREATE_GRAPHICS_PSO,
            detour_create_graphics_pso as *const () as usize,
            &ORIG_CREATE_GRAPHICS_PSO,
        );
        install_slot_once(
            &mut rt.patched_slots,
            dev_vtable,
            SLOT_DEV_CREATE_COMPUTE_PSO,
            detour_create_compute_pso as *const () as usize,
            &ORIG_CREATE_COMPUTE_PSO,
        );
        install_slot_once(
            &mut rt.patched_slots,
            dev_vtable,
            SLOT_DEV_CREATE_RTV,
            detour_create_rtv as *const () as usize,
            &ORIG_CREATE_RTV,
        );
        install_slot_once(
            &mut rt.patched_slots,
            dev_vtable,
            SLOT_DEV_CREATE_DSV,
            detour_create_dsv as *const () as usize,
            &ORIG_CREATE_DSV,
        );

        if let Ok(dev2) = device.cast::<ID3D12Device2>() {
            let dev2_vtable = unsafe { *(dev2.as_raw() as *const *mut usize) };
            install_slot_once(
                &mut rt.patched_slots,
                dev2_vtable,
                SLOT_DEV2_CREATE_PIPELINE_STATE,
                detour_create_pipeline_state as *const () as usize,
                &ORIG_CREATE_PIPELINE_STATE,
            );
        }

        // Probe BOTH Direct and Compute command lists so async compute dispatches are also captured.
        for cl_type in [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COMPUTE] {
            let Ok(alloc) = (unsafe { device.CreateCommandAllocator::<ID3D12CommandAllocator>(cl_type) }) else {
                continue;
            };
            let Ok(cl): Result<ID3D12GraphicsCommandList, _> =
                (unsafe { device.CreateCommandList(0, cl_type, &alloc, None) })
            else {
                continue;
            };
            let _ = unsafe { cl.Close() };
            let cl_vtable = unsafe { *(cl.as_raw() as *const *mut usize) };

            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_RESET,
                detour_cl_reset as *const () as usize,
                &ORIG_CL_RESET,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_DRAW_INSTANCED,
                detour_cl_draw_instanced as *const () as usize,
                &ORIG_CL_DRAW_INSTANCED,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_DRAW_INDEXED_INSTANCED,
                detour_cl_draw_indexed_instanced as *const () as usize,
                &ORIG_CL_DRAW_INDEXED,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_DISPATCH,
                detour_cl_dispatch as *const () as usize,
                &ORIG_CL_DISPATCH,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_SET_PIPELINE_STATE,
                detour_cl_set_pipeline_state as *const () as usize,
                &ORIG_CL_SET_PSO,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_SET_COMPUTE_ROOT_SIG,
                detour_cl_set_compute_root_signature as *const () as usize,
                &ORIG_CL_SET_COMPUTE_RS,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_SET_GRAPHICS_ROOT_SIG,
                detour_cl_set_graphics_root_signature as *const () as usize,
                &ORIG_CL_SET_GRAPHICS_RS,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_OM_SET_RENDER_TARGETS,
                detour_cl_om_set_render_targets as *const () as usize,
                &ORIG_CL_OM_SET_RTS,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_EXECUTE_INDIRECT,
                detour_cl_execute_indirect as *const () as usize,
                &ORIG_CL_EXECUTE_INDIRECT,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_BEGIN_EVENT,
                detour_cl_begin_event as *const () as usize,
                &ORIG_CL_BEGIN_EVENT,
            );
            install_slot_once(
                &mut rt.patched_slots,
                cl_vtable,
                SLOT_CL_END_EVENT,
                detour_cl_end_event as *const () as usize,
                &ORIG_CL_END_EVENT,
            );

            if let Ok(cl6) = cl.cast::<ID3D12GraphicsCommandList6>() {
                let cl6_vtable = unsafe { *(cl6.as_raw() as *const *mut usize) };
                install_slot_once(
                    &mut rt.patched_slots,
                    cl6_vtable,
                    SLOT_CL6_DISPATCH_MESH,
                    detour_cl6_dispatch_mesh as *const () as usize,
                    &ORIG_CL_DISPATCH_MESH,
                );
            }
        }

        HOOKS_INSTALLED.store(true, Ordering::Release);
        eprintln!(
            "asa-client-prof d3d12_capture: hooked {} D3D12 COM vtable slots",
            rt.patched_slots.len()
        );
    }

    unsafe extern "system" fn detour_present_checked(viewport: *mut c_void, sync_interval: i32) -> i32 {
        if ATTACHED.load(Ordering::Acquire) && !viewport.is_null() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = ReentrancyGuard::try_enter();
                if _guard.is_none() {
                    return;
                }
                let world_active = is_world_active();
                if let Ok(mut state_guard) = CAPTURE_STATE.lock() {
                    if let Some(rt) = state_guard.as_mut() {
                        if !HOOKS_INSTALLED.load(Ordering::Acquire) {
                            try_install_d3d12_vtables(viewport as u64, rt);
                        }
                        if HOOKS_INSTALLED.load(Ordering::Acquire) {
                            match rt.trigger.on_present(world_active) {
                                TriggerTransition::Noop => {}
                                TriggerTransition::StartCapture { frame_index } => {
                                    rt.frame.reset();
                                    CAPTURING_ACTIVE.store(true, Ordering::Release);
                                    eprintln!(
                                        "asa-client-prof d3d12_capture: recording frame {frame_index} (world_active={world_active})"
                                    );
                                }
                                TriggerTransition::FinishAndFlush {
                                    frame_index,
                                    world_active: captured_world_active,
                                } => {
                                    CAPTURING_ACTIVE.store(false, Ordering::Release);
                                    match flush_capture_atomic(
                                        &rt.config.out_dir,
                                        frame_index,
                                        captured_world_active,
                                        &rt.store,
                                        &rt.frame,
                                    ) {
                                        Ok(rep) => {
                                            eprintln!(
                                                "asa-client-prof d3d12_capture: flushed frame {frame_index} -> {} (passes={}, draws={}, dispatches={}, shaders={} written/{} reused, rootsigs={} written/{} reused, psos={})",
                                                rep.manifest_path.display(),
                                                rep.pass_count,
                                                rep.total_draws,
                                                rep.total_dispatches,
                                                rep.shaders_written,
                                                rep.shaders_reused,
                                                rep.rootsigs_written,
                                                rep.rootsigs_reused,
                                                rep.pso_count
                                            );
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "asa-client-prof d3d12_capture: atomic flush failed: {err}"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }));
        }

        let orig_addr = ORIG_PRESENT_CHECKED.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: PresentCheckedFn = unsafe { std::mem::transmute(orig_addr) };
            unsafe { orig(viewport, sync_interval) }
        } else {
            0
        }
    }

    // -------------------------------------------------------------------------
    // Device creation COM detours (always active while attached so PSOs/shaders
    // created before the trigger frame are already hashed & indexed!)
    // -------------------------------------------------------------------------

    unsafe extern "system" fn detour_create_root_signature(
        device: *mut c_void,
        node_mask: u32,
        p_blob: *const c_void,
        blob_len: usize,
        riid: *const GUID,
        ppv_rs: *mut *mut c_void,
    ) -> i32 {
        let orig_addr = ORIG_CREATE_ROOT_SIG.load(Ordering::Acquire);
        let orig: CreateRootSigFn = unsafe { std::mem::transmute(orig_addr) };
        let hr = unsafe { orig(device, node_mask, p_blob, blob_len, riid, ppv_rs) };

        if hr >= 0
            && ATTACHED.load(Ordering::Acquire)
            && !p_blob.is_null()
            && blob_len > 0
            && blob_len <= MAX_ROOTSIG_BLOB_BYTES
            && !ppv_rs.is_null()
        {
            if let Some(_g) = ReentrancyGuard::try_enter() {
                let rs_ptr = unsafe { *ppv_rs } as usize;
                let bytes = unsafe { std::slice::from_raw_parts(p_blob.cast::<u8>(), blob_len) };
                if let Ok(mut guard) = CAPTURE_STATE.lock() {
                    if let Some(rt) = guard.as_mut() {
                        let _ = rt.store.register_root_signature(rs_ptr, bytes);
                    }
                }
            }
        }
        hr
    }

    fn register_d3d_bytecode(
        store: &mut CaptureStore,
        stage: &str,
        bc: &D3D12_SHADER_BYTECODE,
        out_shaders: &mut BTreeMap<String, String>,
    ) {
        if bc.pShaderBytecode.is_null()
            || bc.BytecodeLength == 0
            || bc.BytecodeLength > MAX_SHADER_BLOB_BYTES
        {
            return;
        }
        let bytes = unsafe {
            std::slice::from_raw_parts(bc.pShaderBytecode.cast::<u8>(), bc.BytecodeLength)
        };
        if let Ok(hash) = store.register_shader_blob(bytes) {
            out_shaders.insert(stage.to_owned(), hash);
        }
    }

    fn blend_from_win32(d: &D3D12_BLEND_DESC) -> BlendStateSummary {
        let mut rts = [RenderTargetBlendSummary::default(); 8];
        for (i, rt) in rts.iter_mut().enumerate() {
            let src = &d.RenderTarget[i];
            *rt = RenderTargetBlendSummary {
                blend_enable: src.BlendEnable.as_bool(),
                logic_op_enable: src.LogicOpEnable.as_bool(),
                src_blend: src.SrcBlend.0 as u32,
                dest_blend: src.DestBlend.0 as u32,
                blend_op: src.BlendOp.0 as u32,
                src_blend_alpha: src.SrcBlendAlpha.0 as u32,
                dest_blend_alpha: src.DestBlendAlpha.0 as u32,
                blend_op_alpha: src.BlendOpAlpha.0 as u32,
                logic_op: src.LogicOp.0 as u32,
                write_mask: src.RenderTargetWriteMask,
            };
        }
        BlendStateSummary {
            alpha_to_coverage_enable: d.AlphaToCoverageEnable.as_bool(),
            independent_blend_enable: d.IndependentBlendEnable.as_bool(),
            render_targets: rts,
        }
    }

    fn rasterizer_from_win32(d: &D3D12_RASTERIZER_DESC) -> RasterizerStateSummary {
        RasterizerStateSummary {
            fill_mode: d.FillMode.0 as u32,
            cull_mode: d.CullMode.0 as u32,
            front_counter_clockwise: d.FrontCounterClockwise.as_bool(),
            depth_bias: d.DepthBias as f32,
            depth_bias_clamp: d.DepthBiasClamp,
            slope_scaled_depth_bias: d.SlopeScaledDepthBias,
            depth_clip_enable: d.DepthClipEnable.as_bool(),
            multisample_enable: d.MultisampleEnable.as_bool(),
            antialiased_line_enable: d.AntialiasedLineEnable.as_bool(),
            forced_sample_count: d.ForcedSampleCount,
            conservative_raster: d.ConservativeRaster.0 as u32,
        }
    }

    fn depth_stencil_from_win32(d: &D3D12_DEPTH_STENCIL_DESC) -> DepthStencilStateSummary {
        DepthStencilStateSummary {
            depth_enable: d.DepthEnable.as_bool(),
            depth_write_mask: d.DepthWriteMask.0 as u32,
            depth_func: d.DepthFunc.0 as u32,
            stencil_enable: d.StencilEnable.as_bool(),
            stencil_read_mask: d.StencilReadMask,
            stencil_write_mask: d.StencilWriteMask,
            depth_bounds_test_enable: false,
        }
    }

    unsafe extern "system" fn detour_create_graphics_pso(
        device: *mut c_void,
        p_desc: *const D3D12_GRAPHICS_PIPELINE_STATE_DESC,
        riid: *const GUID,
        pp_pso: *mut *mut c_void,
    ) -> i32 {
        let orig_addr = ORIG_CREATE_GRAPHICS_PSO.load(Ordering::Acquire);
        let orig: CreateGraphicsPsoFn = unsafe { std::mem::transmute(orig_addr) };
        let hr = unsafe { orig(device, p_desc, riid, pp_pso) };

        if hr >= 0 && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !pp_pso.is_null() {
            if let Some(_g) = ReentrancyGuard::try_enter() {
                let pso_ptr = unsafe { *pp_pso } as usize;
                let desc = unsafe { &*p_desc };
                if let Ok(mut guard) = CAPTURE_STATE.lock() {
                    if let Some(rt) = guard.as_mut() {
                        let mut shaders = BTreeMap::new();
                        register_d3d_bytecode(&mut rt.store, "VS", &desc.VS, &mut shaders);
                        register_d3d_bytecode(&mut rt.store, "PS", &desc.PS, &mut shaders);
                        register_d3d_bytecode(&mut rt.store, "DS", &desc.DS, &mut shaders);
                        register_d3d_bytecode(&mut rt.store, "HS", &desc.HS, &mut shaders);
                        register_d3d_bytecode(&mut rt.store, "GS", &desc.GS, &mut shaders);

                        let rs_ptr = desc
                            .pRootSignature
                            .as_ref()
                            .map(|rs| rs.as_raw() as usize)
                            .unwrap_or(0);
                        let rs_hash = rt.store.lookup_rs_hash(rs_ptr).map(str::to_owned);
                        let num_rts = (desc.NumRenderTargets as usize).min(8);
                        let rt_formats: Vec<u32> = desc.RTVFormats[..num_rts]
                            .iter()
                            .map(|f| f.0 as u32)
                            .collect();
                        let dsv_format = (desc.DSVFormat.0 != 0).then_some(desc.DSVFormat.0 as u32);
                        let record = PsoRecord {
                            pso_hash: String::new(),
                            kind: PsoKind::Graphics,
                            root_signature_sha256: rs_hash,
                            shaders,
                            rt_formats,
                            dsv_format,
                            sample_desc: Some(SampleDescSummary {
                                count: desc.SampleDesc.Count,
                                quality: desc.SampleDesc.Quality,
                            }),
                            blend: Some(blend_from_win32(&desc.BlendState)),
                            rasterizer: Some(rasterizer_from_win32(&desc.RasterizerState)),
                            depth_stencil: Some(depth_stencil_from_win32(&desc.DepthStencilState)),
                            primitive_topology_type: Some(desc.PrimitiveTopologyType.0 as u32),
                            sample_mask: Some(desc.SampleMask),
                        };
                        let _ = rt.store.register_pso(pso_ptr, record);
                    }
                }
            }
        }
        hr
    }

    unsafe extern "system" fn detour_create_compute_pso(
        device: *mut c_void,
        p_desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
        riid: *const GUID,
        pp_pso: *mut *mut c_void,
    ) -> i32 {
        let orig_addr = ORIG_CREATE_COMPUTE_PSO.load(Ordering::Acquire);
        let orig: CreateComputePsoFn = unsafe { std::mem::transmute(orig_addr) };
        let hr = unsafe { orig(device, p_desc, riid, pp_pso) };

        if hr >= 0 && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !pp_pso.is_null() {
            if let Some(_g) = ReentrancyGuard::try_enter() {
                let pso_ptr = unsafe { *pp_pso } as usize;
                let desc = unsafe { &*p_desc };
                if let Ok(mut guard) = CAPTURE_STATE.lock() {
                    if let Some(rt) = guard.as_mut() {
                        let mut shaders = BTreeMap::new();
                        register_d3d_bytecode(&mut rt.store, "CS", &desc.CS, &mut shaders);
                        let rs_ptr = desc
                            .pRootSignature
                            .as_ref()
                            .map(|rs| rs.as_raw() as usize)
                            .unwrap_or(0);
                        let rs_hash = rt.store.lookup_rs_hash(rs_ptr).map(str::to_owned);
                        let record = PsoRecord {
                            pso_hash: String::new(),
                            kind: PsoKind::Compute,
                            root_signature_sha256: rs_hash,
                            shaders,
                            rt_formats: Vec::new(),
                            dsv_format: None,
                            sample_desc: None,
                            blend: None,
                            rasterizer: None,
                            depth_stencil: None,
                            primitive_topology_type: None,
                            sample_mask: None,
                        };
                        let _ = rt.store.register_pso(pso_ptr, record);
                    }
                }
            }
        }
        hr
    }

    unsafe extern "system" fn detour_create_pipeline_state(
        device: *mut c_void,
        p_desc: *const D3D12_PIPELINE_STATE_STREAM_DESC,
        riid: *const GUID,
        pp_pso: *mut *mut c_void,
    ) -> i32 {
        let orig_addr = ORIG_CREATE_PIPELINE_STATE.load(Ordering::Acquire);
        let orig: CreatePipelineStateFn = unsafe { std::mem::transmute(orig_addr) };
        let hr = unsafe { orig(device, p_desc, riid, pp_pso) };

        if hr >= 0 && ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && !pp_pso.is_null() {
            if let Some(_g) = ReentrancyGuard::try_enter() {
                let pso_ptr = unsafe { *pp_pso } as usize;
                let desc = unsafe { &*p_desc };
                if !desc.pPipelineStateSubobjectStream.is_null()
                    && desc.SizeInBytes > 0
                    && desc.SizeInBytes <= MAX_STREAM_BYTES
                {
                    let stream_bytes = unsafe {
                        std::slice::from_raw_parts(
                            desc.pPipelineStateSubobjectStream.cast::<u8>(),
                            desc.SizeInBytes,
                        )
                    };
                    if let Ok(decoded) = decode_pipeline_state_stream(stream_bytes) {
                        if let Ok(mut guard) = CAPTURE_STATE.lock() {
                            if let Some(rt) = guard.as_mut() {
                                let mut shaders = BTreeMap::new();
                                let stage_refs = [
                                    ("VS", decoded.vs),
                                    ("PS", decoded.ps),
                                    ("DS", decoded.ds),
                                    ("HS", decoded.hs),
                                    ("GS", decoded.gs),
                                    ("CS", decoded.cs),
                                    ("AS", decoded.as_shader),
                                    ("MS", decoded.ms),
                                ];
                                for (stage_name, opt_ref) in stage_refs {
                                    if let Some(sref) = opt_ref {
                                        if sref.ptr >= 0x1_0000 && sref.len <= MAX_SHADER_BLOB_BYTES
                                        {
                                            let bytes = unsafe {
                                                std::slice::from_raw_parts(
                                                    sref.ptr as *const u8,
                                                    sref.len,
                                                )
                                            };
                                            if let Ok(hash) = rt.store.register_shader_blob(bytes) {
                                                shaders.insert(stage_name.to_owned(), hash);
                                            }
                                        }
                                    }
                                }

                                let kind = if decoded.cs.is_some() {
                                    PsoKind::Compute
                                } else if decoded.ms.is_some() || decoded.as_shader.is_some() {
                                    PsoKind::Mesh
                                } else {
                                    PsoKind::Graphics
                                };
                                let rs_hash = decoded
                                    .root_signature_ptr
                                    .and_then(|p| rt.store.lookup_rs_hash(p as usize))
                                    .map(str::to_owned);
                                let record = PsoRecord {
                                    pso_hash: String::new(),
                                    kind,
                                    root_signature_sha256: rs_hash,
                                    shaders,
                                    rt_formats: decoded.rt_formats,
                                    dsv_format: decoded.dsv_format.filter(|&f| f != 0),
                                    sample_desc: decoded.sample_desc,
                                    blend: decoded.blend,
                                    rasterizer: decoded.rasterizer,
                                    depth_stencil: decoded.depth_stencil,
                                    primitive_topology_type: decoded.primitive_topology_type,
                                    sample_mask: decoded.sample_mask,
                                };
                                let _ = rt.store.register_pso(pso_ptr, record);
                            }
                        }
                    }
                }
            }
        }
        hr
    }

    unsafe extern "system" fn detour_create_rtv(
        device: *mut c_void,
        p_resource: *mut c_void,
        p_desc: *const D3D12_RENDER_TARGET_VIEW_DESC,
        dest_descriptor: D3D12_CPU_DESCRIPTOR_HANDLE,
    ) {
        if ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && dest_descriptor.ptr != 0 {
            let fmt = unsafe { (*p_desc).Format.0 as u32 };
            if fmt != 0 {
                if let Ok(mut guard) = CAPTURE_STATE.try_lock() {
                    if let Some(rt) = guard.as_mut() {
                        rt.store
                            .rtv_handle_to_format
                            .insert(dest_descriptor.ptr, fmt);
                    }
                }
            }
        }
        let orig_addr = ORIG_CREATE_RTV.load(Ordering::Acquire);
        let orig: CreateRtvFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(device, p_resource, p_desc, dest_descriptor) };
    }

    unsafe extern "system" fn detour_create_dsv(
        device: *mut c_void,
        p_resource: *mut c_void,
        p_desc: *const D3D12_DEPTH_STENCIL_VIEW_DESC,
        dest_descriptor: D3D12_CPU_DESCRIPTOR_HANDLE,
    ) {
        if ATTACHED.load(Ordering::Acquire) && !p_desc.is_null() && dest_descriptor.ptr != 0 {
            let fmt = unsafe { (*p_desc).Format.0 as u32 };
            if fmt != 0 {
                if let Ok(mut guard) = CAPTURE_STATE.try_lock() {
                    if let Some(rt) = guard.as_mut() {
                        rt.store
                            .dsv_handle_to_format
                            .insert(dest_descriptor.ptr, fmt);
                    }
                }
            }
        }
        let orig_addr = ORIG_CREATE_DSV.load(Ordering::Acquire);
        let orig: CreateDsvFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(device, p_resource, p_desc, dest_descriptor) };
    }

    // -------------------------------------------------------------------------
    // Command-list COM detours (1 atomic load fast-path when not capturing!)
    // -------------------------------------------------------------------------

    unsafe extern "system" fn detour_cl_reset(
        cmd_list: *mut c_void,
        p_alloc: *mut c_void,
        p_initial_pso: *mut c_void,
    ) -> i32 {
        let orig_addr = ORIG_CL_RESET.load(Ordering::Acquire);
        let orig: ClResetFn = unsafe { std::mem::transmute(orig_addr) };
        let hr = unsafe { orig(cmd_list, p_alloc, p_initial_pso) };
        if hr >= 0 && CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    rt.frame.on_reset_cmdlist(cmd_list as usize);
                    if !p_initial_pso.is_null() {
                        rt.frame
                            .on_set_pipeline_state(cmd_list as usize, p_initial_pso as usize);
                    }
                }
            }
        }
        hr
    }

    unsafe extern "system" fn detour_cl_begin_event(
        cmd_list: *mut c_void,
        metadata: u32,
        p_data: *const c_void,
        size: u32,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            let name = if !p_data.is_null() && size > 0 {
                let capped = (size as usize).min(MAX_PIX_EVENT_BYTES);
                let slice = unsafe { std::slice::from_raw_parts(p_data.cast::<u8>(), capped) };
                decode_pix_event_name(metadata, slice)
            } else {
                String::new()
            };
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    rt.frame.on_begin_event(cmd_list as usize, name);
                }
            }
        }
        let orig_addr = ORIG_CL_BEGIN_EVENT.load(Ordering::Acquire);
        let orig: ClBeginEventFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list, metadata, p_data, size) };
    }

    unsafe extern "system" fn detour_cl_end_event(cmd_list: *mut c_void) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    rt.frame.on_end_event(cmd_list as usize);
                }
            }
        }
        let orig_addr = ORIG_CL_END_EVENT.load(Ordering::Acquire);
        let orig: ClEndEventFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list) };
    }

    unsafe extern "system" fn detour_cl_set_pipeline_state(
        cmd_list: *mut c_void,
        p_pso: *mut c_void,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    rt.frame
                        .on_set_pipeline_state(cmd_list as usize, p_pso as usize);
                }
            }
        }
        let orig_addr = ORIG_CL_SET_PSO.load(Ordering::Acquire);
        let orig: ClSetPsoFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list, p_pso) };
    }

    unsafe extern "system" fn detour_cl_set_compute_root_signature(
        cmd_list: *mut c_void,
        p_rs: *mut c_void,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    rt.frame
                        .on_set_compute_root_signature(cmd_list as usize, p_rs as usize);
                }
            }
        }
        let orig_addr = ORIG_CL_SET_COMPUTE_RS.load(Ordering::Acquire);
        let orig: ClSetRootSigFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list, p_rs) };
    }

    unsafe extern "system" fn detour_cl_set_graphics_root_signature(
        cmd_list: *mut c_void,
        p_rs: *mut c_void,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    rt.frame
                        .on_set_graphics_root_signature(cmd_list as usize, p_rs as usize);
                }
            }
        }
        let orig_addr = ORIG_CL_SET_GRAPHICS_RS.load(Ordering::Acquire);
        let orig: ClSetRootSigFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list, p_rs) };
    }

    unsafe extern "system" fn detour_cl_om_set_render_targets(
        cmd_list: *mut c_void,
        num_rtvs: u32,
        p_rtv_descs: *const D3D12_CPU_DESCRIPTOR_HANDLE,
        rts_single_handle: i32,
        p_dsv: *const D3D12_CPU_DESCRIPTOR_HANDLE,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            let mut rtvs = [0usize; 8];
            let count = if !p_rtv_descs.is_null() {
                let n = (num_rtvs as usize).min(8);
                if rts_single_handle != 0 && n > 0 {
                    // Single contiguous range: record base handle for slot 0.
                    rtvs[0] = unsafe { (*p_rtv_descs).ptr };
                    1
                } else {
                    for (i, slot) in rtvs.iter_mut().enumerate().take(n) {
                        *slot = unsafe { (*p_rtv_descs.add(i)).ptr };
                    }
                    n
                }
            } else {
                0
            };
            let dsv = if !p_dsv.is_null() {
                let ptr = unsafe { (*p_dsv).ptr };
                (ptr != 0).then_some(ptr)
            } else {
                None
            };
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    rt.frame
                        .on_om_set_render_targets(cmd_list as usize, &rtvs[..count], dsv);
                }
            }
        }
        let orig_addr = ORIG_CL_OM_SET_RTS.load(Ordering::Acquire);
        let orig: ClOmSetRtsFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list, num_rtvs, p_rtv_descs, rts_single_handle, p_dsv) };
    }

    unsafe extern "system" fn detour_cl_draw_instanced(
        cmd_list: *mut c_void,
        vertex_count: u32,
        instance_count: u32,
        start_vertex: u32,
        start_instance: u32,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    let store = &rt.store;
                    rt.frame.on_draw_or_dispatch(
                        store,
                        cmd_list as usize,
                        DrawOpKind::DrawInstanced,
                        [vertex_count, instance_count, start_vertex, start_instance],
                    );
                }
            }
        }
        let orig_addr = ORIG_CL_DRAW_INSTANCED.load(Ordering::Acquire);
        let orig: ClDrawInstancedFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe {
            orig(
                cmd_list,
                vertex_count,
                instance_count,
                start_vertex,
                start_instance,
            )
        };
    }

    unsafe extern "system" fn detour_cl_draw_indexed_instanced(
        cmd_list: *mut c_void,
        index_count: u32,
        instance_count: u32,
        start_index: u32,
        base_vertex: i32,
        start_instance: u32,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    let store = &rt.store;
                    rt.frame.on_draw_or_dispatch(
                        store,
                        cmd_list as usize,
                        DrawOpKind::DrawIndexedInstanced,
                        [index_count, instance_count, start_index, start_instance],
                    );
                }
            }
        }
        let orig_addr = ORIG_CL_DRAW_INDEXED.load(Ordering::Acquire);
        let orig: ClDrawIndexedInstancedFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe {
            orig(
                cmd_list,
                index_count,
                instance_count,
                start_index,
                base_vertex,
                start_instance,
            )
        };
    }

    unsafe extern "system" fn detour_cl_dispatch(
        cmd_list: *mut c_void,
        x: u32,
        y: u32,
        z: u32,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    let store = &rt.store;
                    rt.frame.on_draw_or_dispatch(
                        store,
                        cmd_list as usize,
                        DrawOpKind::Dispatch,
                        [x, y, z, 0],
                    );
                }
            }
        }
        let orig_addr = ORIG_CL_DISPATCH.load(Ordering::Acquire);
        let orig: ClDispatchFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list, x, y, z) };
    }

    unsafe extern "system" fn detour_cl6_dispatch_mesh(
        cmd_list: *mut c_void,
        x: u32,
        y: u32,
        z: u32,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    let store = &rt.store;
                    rt.frame.on_draw_or_dispatch(
                        store,
                        cmd_list as usize,
                        DrawOpKind::DispatchMesh,
                        [x, y, z, 0],
                    );
                }
            }
        }
        let orig_addr = ORIG_CL_DISPATCH_MESH.load(Ordering::Acquire);
        let orig: ClDispatchMeshFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe { orig(cmd_list, x, y, z) };
    }

    unsafe extern "system" fn detour_cl_execute_indirect(
        cmd_list: *mut c_void,
        p_cmd_sig: *mut c_void,
        max_cmd_count: u32,
        p_arg_buf: *mut c_void,
        arg_offset: u64,
        p_count_buf: *mut c_void,
        count_offset: u64,
    ) {
        if CAPTURING_ACTIVE.load(Ordering::Acquire) {
            if let Ok(mut guard) = CAPTURE_STATE.lock() {
                if let Some(rt) = guard.as_mut() {
                    let store = &rt.store;
                    rt.frame.on_draw_or_dispatch(
                        store,
                        cmd_list as usize,
                        DrawOpKind::ExecuteIndirect,
                        [
                            max_cmd_count,
                            u32::from(!p_count_buf.is_null()),
                            0,
                            0,
                        ],
                    );
                }
            }
        }
        let orig_addr = ORIG_CL_EXECUTE_INDIRECT.load(Ordering::Acquire);
        let orig: ClExecuteIndirectFn = unsafe { std::mem::transmute(orig_addr) };
        unsafe {
            orig(
                cmd_list,
                p_cmd_sig,
                max_cmd_count,
                p_arg_buf,
                arg_offset,
                p_count_buf,
                count_offset,
            )
        };
    }
}

/// Installs opt-in D3D12 shader/PSO/pass capture hooks ONLY when `ASA_CAPTURE_D3D12_FRAME=1`.
#[cfg(windows)]
pub fn attach(host: Option<&crate::host_abi::ClientHostApi>) -> bool {
    win_capture::attach(host)
}

/// Restores all patched D3D12 COM vtable slots cleanly on payload detach.
#[cfg(windows)]
pub fn detach() {
    win_capture::detach();
}

// =============================================================================
// 9. Comprehensive Offline Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthesizes a valid DXBC container from `(fourcc, payload)` parts.
    fn build_dxbc_container(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let part_count = parts.len() as u32;
        let header_and_table = 32 + parts.len() * 4;
        let mut offsets = Vec::with_capacity(parts.len());
        let mut cursor = header_and_table;
        for (_, payload) in parts {
            offsets.push(cursor as u32);
            cursor += 8 + payload.len();
        }
        let total_size = cursor as u32;
        let mut out = Vec::with_capacity(cursor);
        out.extend_from_slice(b"DXBC");
        out.extend_from_slice(&[0x11u8; 16]); // digest
        out.extend_from_slice(&1u16.to_le_bytes()); // major
        out.extend_from_slice(&0u16.to_le_bytes()); // minor
        out.extend_from_slice(&total_size.to_le_bytes());
        out.extend_from_slice(&part_count.to_le_bytes());
        for off in offsets {
            out.extend_from_slice(&off.to_le_bytes());
        }
        for (fourcc, payload) in parts {
            out.extend_from_slice(*fourcc);
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(payload);
        }
        out
    }

    /// Synthesizes a valid `DXIL` program header + LLVM bitcode magic payload.
    fn build_dxil_part(kind: u16, sm_major: u8, sm_minor: u8, dxil_maj: u8, dxil_min: u8) -> Vec<u8> {
        let bitcode = [0x42u8, 0x43, 0xC0, 0xDE, 0x01, 0x02, 0x03, 0x04];
        let total_dwords = ((24 + bitcode.len()) / 4) as u32;
        let prog_ver = ((kind as u32) << 16) | (((sm_major as u32) & 0xF) << 4) | ((sm_minor as u32) & 0xF);
        let dxil_ver = ((dxil_maj as u32) << 8) | (dxil_min as u32);
        let mut p = Vec::with_capacity(24 + bitcode.len());
        p.extend_from_slice(&prog_ver.to_le_bytes());
        p.extend_from_slice(&total_dwords.to_le_bytes());
        p.extend_from_slice(b"DXIL");
        p.extend_from_slice(&dxil_ver.to_le_bytes());
        p.extend_from_slice(&16u32.to_le_bytes()); // BitcodeOffset from &DxilMagic (+8) -> 24
        p.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
        p.extend_from_slice(&bitcode);
        p
    }

    /// Synthesizes a serialized `RTS0` root signature payload (optionally DXBC-wrapped).
    fn build_rts0_blob(version: u32, num_params: u32, num_samplers: u32, flags: u32, wrapped: bool) -> Vec<u8> {
        let mut payload = Vec::with_capacity(24);
        payload.extend_from_slice(&version.to_le_bytes());
        payload.extend_from_slice(&num_params.to_le_bytes());
        payload.extend_from_slice(&24u32.to_le_bytes());
        payload.extend_from_slice(&num_samplers.to_le_bytes());
        payload.extend_from_slice(&24u32.to_le_bytes());
        payload.extend_from_slice(&flags.to_le_bytes());
        if wrapped {
            build_dxbc_container(&[(b"RTS0", &payload)])
        } else {
            payload
        }
    }

    /// Helper to append a D3D12 pipeline state stream subobject respecting exact Win64 alignment.
    fn push_stream_subobject(buf: &mut Vec<u8>, ty: u32, inner_align: usize, payload: &[u8]) {
        while buf.len() % 8 != 0 {
            buf.push(0);
        }
        buf.extend_from_slice(&ty.to_le_bytes());
        while buf.len() % inner_align != 0 {
            buf.push(0);
        }
        buf.extend_from_slice(payload);
        while buf.len() % 8 != 0 {
            buf.push(0);
        }
    }

    #[test]
    fn sha256_matches_nist_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn opt_in_config_defaults_off_and_parses_env() {
        let off = CaptureConfig::from_env_fn(|_| None);
        assert!(!off.enabled);
        assert_eq!(off.trigger_frame_index, None);
        assert_eq!(off.out_dir, PathBuf::from(DEFAULT_CAPTURE_OUT));

        let off_zero = CaptureConfig::from_env_fn(|k| (k == ENV_CAPTURE_FRAME).then(|| "0".into()));
        assert!(!off_zero.enabled);

        let on = CaptureConfig::from_env_fn(|k| match k {
            ENV_CAPTURE_FRAME => Some("1".into()),
            ENV_CAPTURE_FRAME_INDEX => Some("42".into()),
            ENV_CAPTURE_OUT => Some("/tmp/custom-capture".into()),
            _ => None,
        });
        assert!(on.enabled);
        assert_eq!(on.trigger_frame_index, Some(42));
        assert_eq!(on.out_dir, PathBuf::from("/tmp/custom-capture"));
    }

    #[test]
    fn frame_trigger_machine_handles_world_active_and_explicit_index() {
        // Default mode: waits until world is active, captures one complete frame, then stays done.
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

        // Explicit frame index mode: N=3 arms at present #2 and flushes at present #3.
        let mut explicit = FrameTriggerMachine::new(Some(3));
        assert_eq!(explicit.on_present(false), TriggerTransition::Noop); // present 0
        assert_eq!(explicit.on_present(false), TriggerTransition::Noop); // present 1
        assert_eq!(
            explicit.on_present(false),
            TriggerTransition::StartCapture { frame_index: 3 }
        ); // present 2 -> captures frame 3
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
    fn parses_dxil_containers_for_vs_ps_cs_ms_as_and_feature_flags() {
        let cases = [
            (1u16, ShaderStage::Vs, 6, 6),
            (0u16, ShaderStage::Ps, 6, 6),
            (5u16, ShaderStage::Cs, 6, 7),
            (13u16, ShaderStage::Ms, 6, 5),
            (14u16, ShaderStage::As, 6, 5),
        ];
        let sfi0 = 0x0000_0040_0000_0015u64.to_le_bytes();
        let rts0 = build_rts0_blob(2, 4, 2, 0x1, false);

        for (kind, expected_stage, maj, min) in cases {
            let dxil_part = build_dxil_part(kind, maj, min, 1, min);
            let blob = build_dxbc_container(&[
                (b"SFI0", &sfi0),
                (b"RTS0", &rts0),
                (b"DXIL", &dxil_part),
            ]);
            let parsed = parse_shader_container(&blob).expect("valid DXIL container");
            assert_eq!(parsed.format, ContainerFormat::Dxil);
            assert_eq!(parsed.stage, expected_stage);
            assert_eq!(parsed.shader_model, ShaderModel { major: maj, minor: min });
            assert_eq!(parsed.dxil_version, Some((1, min)));
            assert!(parsed.has_bitcode);
            assert_eq!(parsed.bitcode_size, 8);
            assert!(parsed.has_embedded_root_signature);
            assert_eq!(parsed.feature_flags, Some(0x0000_0040_0000_0015));
            assert_eq!(parsed.parts.len(), 3);
            assert_eq!(parsed.sha256, sha256_hex(&blob));
        }
    }

    #[test]
    fn parses_legacy_dxbc_shex_and_rejects_corrupt_containers() {
        let mut shex = Vec::new();
        // PS 5.1: kind=0, major=5, minor=1
        shex.extend_from_slice(&((0u32 << 16) | (5u32 << 4) | 1u32).to_le_bytes());
        shex.extend_from_slice(&2u32.to_le_bytes());
        let blob = build_dxbc_container(&[(b"SHEX", &shex)]);
        let parsed = parse_shader_container(&blob).expect("valid DXBC");
        assert_eq!(parsed.format, ContainerFormat::Dxbc);
        assert_eq!(parsed.stage, ShaderStage::Ps);
        assert_eq!(parsed.shader_model, ShaderModel { major: 5, minor: 1 });
        assert!(!parsed.has_bitcode);

        // Bounds-check failures
        assert!(matches!(
            parse_shader_container(&[0u8; 12]),
            Err(ContainerParseError::TooShort { .. })
        ));
        let mut bad_magic = blob.clone();
        bad_magic[0] = b'X';
        assert!(matches!(
            parse_shader_container(&bad_magic),
            Err(ContainerParseError::BadMagic(_))
        ));
        let mut bad_size = blob.clone();
        bad_size[24..28].copy_from_slice(&999_999u32.to_le_bytes());
        assert!(matches!(
            parse_shader_container(&bad_size),
            Err(ContainerParseError::InvalidContainerSize { .. })
        ));
        // Out-of-bounds part offset
        let mut bad_part = blob.clone();
        bad_part[32..36].copy_from_slice(&5000u32.to_le_bytes());
        assert!(matches!(
            parse_shader_container(&bad_part),
            Err(ContainerParseError::PartOutOfBounds { .. })
        ));
    }

    #[test]
    fn parses_dxbc_wrapped_and_raw_root_signatures() {
        let wrapped = build_rts0_blob(2, 7, 3, 0x11, true);
        let pw = parse_root_signature_blob(&wrapped).expect("wrapped RTS0");
        assert!(pw.wrapped_in_dxbc);
        assert_eq!(pw.version, 2);
        assert_eq!(pw.num_parameters, 7);
        assert_eq!(pw.num_static_samplers, 3);
        assert_eq!(pw.flags, 0x11);

        let raw = build_rts0_blob(1, 3, 1, 0x5, false);
        let pr = parse_root_signature_blob(&raw).expect("raw RTS0");
        assert!(!pr.wrapped_in_dxbc);
        assert_eq!(pr.version, 1);
        assert_eq!(pr.num_parameters, 3);
        assert_eq!(pr.num_static_samplers, 1);
        assert_eq!(pr.flags, 0x5);
    }

    #[test]
    fn decodes_full_d3d12_pipeline_state_stream_with_mixed_alignments() {
        let mut stream = Vec::new();
        // Root signature (align 8, size 8)
        push_stream_subobject(
            &mut stream,
            subobject_type::ROOT_SIGNATURE,
            8,
            &0x1234_5678_9ABC_0000u64.to_le_bytes(),
        );
        // AS + MS + PS shader stages (align 8, size 16)
        let mut bc = [0u8; 16];
        bc[0..8].copy_from_slice(&0x1000_1000u64.to_le_bytes());
        bc[8..16].copy_from_slice(&512u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::AS, 8, &bc);
        bc[0..8].copy_from_slice(&0x1000_2000u64.to_le_bytes());
        bc[8..16].copy_from_slice(&1024u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::MS, 8, &bc);
        bc[0..8].copy_from_slice(&0x1000_3000u64.to_le_bytes());
        bc[8..16].copy_from_slice(&2048u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::PS, 8, &bc);

        // Blend desc (align 4, size 328)
        let mut blend = [0u8; 328];
        blend[0..4].copy_from_slice(&1i32.to_le_bytes()); // AlphaToCoverage
        blend[8..12].copy_from_slice(&1i32.to_le_bytes()); // RT0 BlendEnable
        blend[16..20].copy_from_slice(&5u32.to_le_bytes()); // SrcBlend = SRC_ALPHA
        blend[20..24].copy_from_slice(&6u32.to_le_bytes()); // DestBlend = INV_SRC_ALPHA
        blend[24..28].copy_from_slice(&1u32.to_le_bytes()); // BlendOp = ADD
        blend[44] = 0x0F; // WriteMask RGBA
        push_stream_subobject(&mut stream, subobject_type::BLEND, 4, &blend);

        // Rasterizer desc (align 4, size 44)
        let mut rast = [0u8; 44];
        rast[0..4].copy_from_slice(&3u32.to_le_bytes()); // SOLID
        rast[4..8].copy_from_slice(&3u32.to_le_bytes()); // BACK
        rast[8..12].copy_from_slice(&1i32.to_le_bytes()); // FrontCCW
        rast[24..28].copy_from_slice(&1i32.to_le_bytes()); // DepthClipEnable
        push_stream_subobject(&mut stream, subobject_type::RASTERIZER, 4, &rast);

        // DepthStencil1 desc (align 4, size 56)
        let mut ds1 = [0u8; 56];
        ds1[0..4].copy_from_slice(&1i32.to_le_bytes()); // DepthEnable
        ds1[4..8].copy_from_slice(&1u32.to_le_bytes()); // DepthWriteMask = ALL
        ds1[8..12].copy_from_slice(&6u32.to_le_bytes()); // GREATER_EQUAL (reverse-Z)
        ds1[52..56].copy_from_slice(&1i32.to_le_bytes()); // DepthBoundsTestEnable
        push_stream_subobject(&mut stream, subobject_type::DEPTH_STENCIL1, 4, &ds1);

        // RT formats (align 4, size 36): 3 G-buffer targets
        let mut rts = [0u8; 36];
        rts[0..4].copy_from_slice(&10u32.to_le_bytes()); // R16G16B16A16_FLOAT
        rts[4..8].copy_from_slice(&28u32.to_le_bytes()); // R8G8B8A8_UNORM
        rts[8..12].copy_from_slice(&24u32.to_le_bytes()); // R10G10B10A2_UNORM
        rts[32..36].copy_from_slice(&3u32.to_le_bytes()); // NumRenderTargets = 3
        push_stream_subobject(&mut stream, subobject_type::RENDER_TARGET_FORMATS, 4, &rts);

        // DSV format (align 4, size 4): D32_FLOAT_S8X24_UINT (20)
        push_stream_subobject(
            &mut stream,
            subobject_type::DEPTH_STENCIL_FORMAT,
            4,
            &20u32.to_le_bytes(),
        );

        // Sample desc (align 4, size 8): 4x MSAA quality 1
        let mut sd = [0u8; 8];
        sd[0..4].copy_from_slice(&4u32.to_le_bytes());
        sd[4..8].copy_from_slice(&1u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::SAMPLE_DESC, 4, &sd);

        let dec = decode_pipeline_state_stream(&stream).expect("valid stream");
        assert_eq!(dec.subobject_count, 10);
        assert_eq!(dec.stopped_at_unknown_type, None);
        assert_eq!(dec.root_signature_ptr, Some(0x1234_5678_9ABC_0000));
        assert_eq!(
            dec.as_shader,
            Some(ShaderBytecodeRef {
                ptr: 0x1000_1000,
                len: 512
            })
        );
        assert_eq!(
            dec.ms,
            Some(ShaderBytecodeRef {
                ptr: 0x1000_2000,
                len: 1024
            })
        );
        assert_eq!(
            dec.ps,
            Some(ShaderBytecodeRef {
                ptr: 0x1000_3000,
                len: 2048
            })
        );
        let b = dec.blend.expect("blend");
        assert!(b.alpha_to_coverage_enable);
        assert!(b.render_targets[0].blend_enable);
        assert_eq!(b.render_targets[0].src_blend, 5);
        assert_eq!(b.render_targets[0].dest_blend, 6);
        assert_eq!(b.render_targets[0].write_mask, 0x0F);

        let r = dec.rasterizer.expect("rasterizer");
        assert_eq!(r.fill_mode, 3);
        assert_eq!(r.cull_mode, 3);
        assert!(r.front_counter_clockwise);
        assert!(r.depth_clip_enable);

        let d = dec.depth_stencil.expect("depth_stencil");
        assert!(d.depth_enable);
        assert_eq!(d.depth_write_mask, 1);
        assert_eq!(d.depth_func, 6);
        assert!(d.depth_bounds_test_enable);

        assert_eq!(dec.rt_formats, vec![10, 28, 24]);
        assert_eq!(dec.dsv_format, Some(20));
        assert_eq!(
            dec.sample_desc,
            Some(SampleDescSummary {
                count: 4,
                quality: 1
            })
        );
    }

    #[test]
    fn stream_decoder_rejects_truncated_subobject_and_stops_cleanly_on_unknown() {
        let mut truncated = Vec::new();
        truncated.extend_from_slice(&subobject_type::BLEND.to_le_bytes());
        truncated.extend_from_slice(&[0u8; 20]); // far shorter than 328
        assert!(matches!(
            decode_pipeline_state_stream(&truncated),
            Err(StreamDecodeError::TruncatedSubobject {
                subobject_type: subobject_type::BLEND,
                ..
            })
        ));

        let mut with_unknown = Vec::new();
        push_stream_subobject(
            &mut with_unknown,
            subobject_type::DEPTH_STENCIL_FORMAT,
            4,
            &40u32.to_le_bytes(),
        );
        push_stream_subobject(&mut with_unknown, 9999, 4, &[0u8; 8]);
        let dec = decode_pipeline_state_stream(&with_unknown).expect("graceful unknown stop");
        assert_eq!(dec.dsv_format, Some(40));
        assert_eq!(dec.subobject_count, 1);
        assert_eq!(dec.stopped_at_unknown_type, Some(9999));
    }

    #[test]
    fn decodes_pix_event_names_for_ansi_utf16_and_pix3_blob() {
        assert_eq!(
            decode_pix_event_name(PIX_EVENT_ANSI_VERSION, b"BasePass\0junk"),
            "BasePass"
        );
        let utf16: Vec<u8> = "Nanite::VisBuffer\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            decode_pix_event_name(PIX_EVENT_UNICODE_VERSION, &utf16),
            "Nanite::VisBuffer"
        );

        // PIX3 binary event blob with ANSI flag (bit 54 set on QWORD[2])
        let mut pix3 = Vec::new();
        pix3.extend_from_slice(&0u64.to_le_bytes());
        pix3.extend_from_slice(&0xFFFF_00FFu64.to_le_bytes());
        pix3.extend_from_slice(&(1u64 << 54).to_le_bytes());
        pix3.extend_from_slice(b"LumenScreenProbeGather\0\0");
        assert_eq!(
            decode_pix_event_name(PIX_EVENT_PIX3BLOB_VERSION, &pix3),
            "LumenScreenProbeGather"
        );
    }

    #[test]
    fn deduplication_store_and_atomic_manifest_flush_roundtrip() {
        let mut store = CaptureStore::new();
        let vs_blob = build_dxbc_container(&[(b"DXIL", &build_dxil_part(1, 6, 6, 1, 6))]);
        let ps_blob = build_dxbc_container(&[(b"DXIL", &build_dxil_part(0, 6, 6, 1, 6))]);
        let cs_blob = build_dxbc_container(&[(b"DXIL", &build_dxil_part(5, 6, 6, 1, 6))]);
        let rs_blob = build_rts0_blob(2, 5, 2, 0x3, true);

        let vs_h1 = store.register_shader_blob(&vs_blob).expect("vs1");
        let vs_h2 = store.register_shader_blob(&vs_blob).expect("vs2 dedup");
        let ps_h = store.register_shader_blob(&ps_blob).expect("ps");
        let cs_h = store.register_shader_blob(&cs_blob).expect("cs");
        assert_eq!(vs_h1, vs_h2);
        assert_eq!(store.shaders.len(), 3);
        assert_eq!(store.shader_dedup_hits, 1);

        let rs_h1 = store.register_root_signature(0xAA00, &rs_blob);
        let rs_h2 = store.register_root_signature(0xAA10, &rs_blob);
        assert_eq!(rs_h1, rs_h2);
        assert_eq!(store.root_sigs.len(), 1);
        assert_eq!(store.rootsig_dedup_hits, 1);

        let mut gfx_shaders = BTreeMap::new();
        gfx_shaders.insert("VS".into(), vs_h1.clone());
        gfx_shaders.insert("PS".into(), ps_h.clone());
        let gfx_pso_hash = store.register_pso(
            0xBB00,
            PsoRecord {
                pso_hash: String::new(),
                kind: PsoKind::Graphics,
                root_signature_sha256: Some(rs_h1.clone()),
                shaders: gfx_shaders,
                rt_formats: vec![10, 28],
                dsv_format: Some(20),
                sample_desc: Some(SampleDescSummary {
                    count: 1,
                    quality: 0,
                }),
                blend: Some(BlendStateSummary::default()),
                rasterizer: Some(RasterizerStateSummary {
                    fill_mode: 3,
                    cull_mode: 3,
                    depth_clip_enable: true,
                    ..RasterizerStateSummary::default()
                }),
                depth_stencil: Some(DepthStencilStateSummary {
                    depth_enable: true,
                    depth_write_mask: 1,
                    depth_func: 6,
                    ..DepthStencilStateSummary::default()
                }),
                primitive_topology_type: Some(3),
                sample_mask: Some(u32::MAX),
            },
        );

        let mut comp_shaders = BTreeMap::new();
        comp_shaders.insert("CS".into(), cs_h.clone());
        let comp_pso_hash = store.register_pso(
            0xBB10,
            PsoRecord {
                pso_hash: String::new(),
                kind: PsoKind::Compute,
                root_signature_sha256: Some(rs_h1.clone()),
                shaders: comp_shaders,
                rt_formats: Vec::new(),
                dsv_format: None,
                sample_desc: None,
                blend: None,
                rasterizer: None,
                depth_stencil: None,
                primitive_topology_type: None,
                sample_mask: None,
            },
        );

        // Simulate a frame with nested PIX passes, graphics draws, compute dispatch, and indirect call
        let mut frame = CapturedFrame::new();
        let cl_id = 0xCC00;
        frame.on_begin_event(cl_id, "Scene".into());
        frame.on_begin_event(cl_id, "BasePass".into());
        frame.on_set_graphics_root_signature(cl_id, 0xAA00);
        frame.on_set_pipeline_state(cl_id, 0xBB00);
        frame.on_om_set_render_targets(cl_id, &[0xD001, 0xD002], Some(0xD100));
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::DrawIndexedInstanced, [36, 4, 0, 0]);
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::DrawInstanced, [3, 1, 0, 0]);
        frame.on_end_event(cl_id);

        frame.on_begin_event(cl_id, "LumenGI".into());
        frame.on_set_compute_root_signature(cl_id, 0xAA10);
        frame.on_set_pipeline_state(cl_id, 0xBB10);
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::Dispatch, [64, 36, 1, 0]);
        frame.on_draw_or_dispatch(&store, cl_id, DrawOpKind::ExecuteIndirect, [128, 1, 0, 0]);
        frame.on_end_event(cl_id);
        frame.on_end_event(cl_id);

        let tmp_dir = std::env::temp_dir().join(format!(
            "asa-d3d12-capture-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let rep1 = flush_capture_atomic(&tmp_dir, 7, true, &store, &frame).expect("first flush");
        assert_eq!(rep1.shaders_written, 3);
        assert_eq!(rep1.shaders_reused, 0);
        assert_eq!(rep1.rootsigs_written, 1);
        assert_eq!(rep1.rootsigs_reused, 0);
        assert_eq!(rep1.pso_count, 2);
        assert_eq!(rep1.pass_count, 3);
        assert_eq!(rep1.total_draws, 2);
        assert_eq!(rep1.total_dispatches, 1);

        // Verify content-addressed blobs on disk match exact bytes & SHA-256 filenames!
        let vs_disk = fs::read(tmp_dir.join("shaders").join(format!("{vs_h1}.dxil"))).unwrap();
        assert_eq!(vs_disk, vs_blob);
        assert_eq!(sha256_hex(&vs_disk), vs_h1);
        let rs_disk = fs::read(tmp_dir.join("rootsigs").join(format!("{rs_h1}.rts0"))).unwrap();
        assert_eq!(rs_disk, rs_blob);

        let manifest = fs::read_to_string(&rep1.manifest_path).unwrap();
        assert!(manifest.contains("\"schema_version\": 1"));
        assert!(manifest.contains("\"frame_index\": 7"));
        assert!(manifest.contains("\"world_active\": true"));
        assert!(manifest.contains("\"path\": \"Scene/BasePass\""));
        assert!(manifest.contains("\"path\": \"Scene/LumenGI\""));
        assert!(manifest.contains(&gfx_pso_hash));
        assert!(manifest.contains(&comp_pso_hash));
        assert!(manifest.contains("R16G16B16A16_FLOAT"));
        assert!(manifest.contains("D32_FLOAT_S8X24_UINT"));
        assert!(manifest.contains("\"shader_model\": \"vs_6_6\""));
        assert!(manifest.contains("\"shader_model\": \"ps_6_6\""));
        assert!(manifest.contains("\"shader_model\": \"cs_6_6\""));

        // Second flush into same directory reuses already-written blobs cleanly!
        let rep2 = flush_capture_atomic(&tmp_dir, 8, true, &store, &frame).expect("second flush");
        assert_eq!(rep2.shaders_written, 0);
        assert_eq!(rep2.shaders_reused, 3);
        assert_eq!(rep2.rootsigs_written, 0);
        assert_eq!(rep2.rootsigs_reused, 1);

        // No stray temp files left behind
        for entry in fs::read_dir(&tmp_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.contains(".tmp."), "stray temp file left: {name}");
        }

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn decodes_extended_stream_subobjects_rasterizer2_ds2_stream_output_and_compute() {
        let mut stream = Vec::new();
        // STREAM_OUTPUT (align 8, size 32)
        push_stream_subobject(&mut stream, subobject_type::STREAM_OUTPUT, 8, &[0u8; 32]);
        // INPUT_LAYOUT (align 8, size 16) with NumElements = 5
        let mut il = [0u8; 16];
        il[8..12].copy_from_slice(&5u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::INPUT_LAYOUT, 8, &il);
        // SAMPLE_MASK, IB_STRIP_CUT_VALUE, PRIMITIVE_TOPOLOGY, NODE_MASK, FLAGS (all align 4, size 4)
        push_stream_subobject(&mut stream, subobject_type::SAMPLE_MASK, 4, &0xFFFF_FFFFu32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::IB_STRIP_CUT_VALUE, 4, &2u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::PRIMITIVE_TOPOLOGY, 4, &3u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::NODE_MASK, 4, &1u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::FLAGS, 4, &0u32.to_le_bytes());
        // VIEW_INSTANCING (align 8, size 24) & CACHED_PSO (align 8, size 16)
        push_stream_subobject(&mut stream, subobject_type::VIEW_INSTANCING, 8, &[0u8; 24]);
        push_stream_subobject(&mut stream, subobject_type::CACHED_PSO, 8, &[0u8; 16]);
        // RASTERIZER2 (align 4, size 40) with float depth_bias = -1.5 and conservative_raster = 1
        let mut r2 = [0u8; 40];
        r2[0..4].copy_from_slice(&3u32.to_le_bytes());
        r2[4..8].copy_from_slice(&2u32.to_le_bytes());
        r2[12..16].copy_from_slice(&(-1.5f32).to_le_bytes());
        r2[28..32].copy_from_slice(&2u32.to_le_bytes()); // antialiased line mode
        r2[36..40].copy_from_slice(&1u32.to_le_bytes()); // conservative raster
        push_stream_subobject(&mut stream, subobject_type::RASTERIZER2, 4, &r2);
        // DEPTH_STENCIL2 (align 4, size 60) with masks at +32,+33 and DepthBoundsTestEnable at +56
        let mut ds2 = [0u8; 60];
        ds2[0..4].copy_from_slice(&1i32.to_le_bytes());
        ds2[4..8].copy_from_slice(&1u32.to_le_bytes());
        ds2[8..12].copy_from_slice(&4u32.to_le_bytes());
        ds2[12..16].copy_from_slice(&1i32.to_le_bytes());
        ds2[32] = 0xAA;
        ds2[33] = 0x55;
        ds2[56..60].copy_from_slice(&1i32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::DEPTH_STENCIL2, 4, &ds2);
        // CS shader (align 8, size 16)
        let mut cs_bc = [0u8; 16];
        cs_bc[0..8].copy_from_slice(&0x2000_0000u64.to_le_bytes());
        cs_bc[8..16].copy_from_slice(&768u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::CS, 8, &cs_bc);

        let dec = decode_pipeline_state_stream(&stream).expect("extended stream");
        assert_eq!(dec.subobject_count, 12);
        assert_eq!(dec.input_element_count, Some(5));
        assert_eq!(dec.sample_mask, Some(u32::MAX));
        assert_eq!(dec.ib_strip_cut_value, Some(2));
        assert_eq!(dec.primitive_topology_type, Some(3));
        assert_eq!(dec.node_mask, Some(1));
        assert_eq!(dec.flags, Some(0));
        let rast = dec.rasterizer.expect("rasterizer2");
        assert_eq!(rast.depth_bias, -1.5);
        assert!(rast.antialiased_line_enable);
        assert_eq!(rast.conservative_raster, 1);
        let ds = dec.depth_stencil.expect("depth_stencil2");
        assert!(ds.stencil_enable);
        assert_eq!(ds.stencil_read_mask, 0xAA);
        assert_eq!(ds.stencil_write_mask, 0x55);
        assert!(ds.depth_bounds_test_enable);
        assert_eq!(
            dec.cs,
            Some(ShaderBytecodeRef {
                ptr: 0x2000_0000,
                len: 768
            })
        );
    }

    #[test]
    fn interleaved_command_lists_reset_dispatch_mesh_and_nan_json_sanitization() {
        let mut store = CaptureStore::new();
        store.rtv_handle_to_format.insert(0xF001, 28); // R8G8B8A8_UNORM
        store.dsv_handle_to_format.insert(0xF002, 40); // D32_FLOAT

        // Register a PSO with a NaN depth_bias to verify JSON output stays strictly finite.
        let ms_blob = build_dxbc_container(&[(b"ILDB", &build_dxil_part(13, 6, 5, 1, 5))]);
        let ms_hash = store.register_shader_blob(&ms_blob).expect("ILDB mesh shader");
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
        // CL1 draws outside any BeginEvent with an unresolved PSO pointer -> `<unscoped>` + RTV fallback
        frame.on_set_pipeline_state(0x101, 0x9999);
        frame.on_om_set_render_targets(0x101, &[0xF001], Some(0xF002));
        frame.on_draw_or_dispatch(&store, 0x101, DrawOpKind::DrawInstanced, [6, 1, 0, 0]);
        // CL2 records a Nanite DispatchMesh pass interleaved with CL1
        frame.on_begin_event(0x202, "Nanite::MeshPass".into());
        frame.on_set_pipeline_state(0x202, 0x5555);
        frame.on_draw_or_dispatch(&store, 0x202, DrawOpKind::DispatchMesh, [32, 1, 1, 0]);
        frame.on_end_event(0x202);
        // Reset CL2 clears its bound PSO so subsequent draw has no PSO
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

    #[cfg(windows)]
    #[test]
    fn windows_attach_and_detach_are_zero_overhead_noops_when_env_unset() {
        if std::env::var(ENV_CAPTURE_FRAME).ok().as_deref() != Some("1") {
            assert!(!attach(None));
            detach();
        }
    }
}
