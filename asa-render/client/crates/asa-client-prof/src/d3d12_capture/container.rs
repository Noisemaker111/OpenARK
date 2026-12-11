//! Pure bounds-checked FIPS 180-4 SHA-256, DXBC/DXIL container parser, `RTS0` root-signature
//! parser, and PIX/RDG event name decoder (ANSI / UTF-16LE / PIX3 binary blob).

use std::fmt;

const MAX_CONTAINER_PARTS: u32 = 4096;

// =============================================================================
// 1. Checked Little-Endian Readers
// =============================================================================

#[inline]
pub(crate) fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
pub(crate) fn read_i32_le(buf: &[u8], off: usize) -> Option<i32> {
    read_u32_le(buf, off).map(|v| v as i32)
}

#[inline]
pub(crate) fn read_f32_le(buf: &[u8], off: usize) -> Option<f32> {
    read_u32_le(buf, off).map(f32::from_bits)
}

#[inline]
pub(crate) fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let slice = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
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
// 3. DXBC / DXIL Shader Container & Root Signature Parser
// =============================================================================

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
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                }
            })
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
    PartOutOfBounds {
        index: usize,
        offset: u32,
        size: u32,
        container_size: u32,
    },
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

/// Parses a serialized D3D12 root signature blob (`DXBC`-wrapped `RTS0` or raw `RTS0`).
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
// 4. PIX Event String Decoder (ANSI / UTF-16LE / PIX3 Blob)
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
            if data.len() >= 4 && data[0].is_ascii_graphic() && data[1] == 0 && data[3] == 0 {
                decode_pix_event_name(PIX_EVENT_UNICODE_VERSION, data)
            } else {
                decode_pix_event_name(PIX_EVENT_ANSI_VERSION, data)
            }
        }
    }
}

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

#[cfg(test)]
pub(crate) mod test_helpers {
    pub(crate) fn build_dxbc_container(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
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
        out.extend_from_slice(&[0x11u8; 16]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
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

    pub(crate) fn build_dxil_part(
        kind: u16,
        sm_major: u8,
        sm_minor: u8,
        dxil_maj: u8,
        dxil_min: u8,
    ) -> Vec<u8> {
        let bitcode = [0x42u8, 0x43, 0xC0, 0xDE, 0x01, 0x02, 0x03, 0x04];
        let total_dwords = ((24 + bitcode.len()) / 4) as u32;
        let prog_ver =
            ((kind as u32) << 16) | (((sm_major as u32) & 0xF) << 4) | ((sm_minor as u32) & 0xF);
        let dxil_ver = ((dxil_maj as u32) << 8) | (dxil_min as u32);
        let mut p = Vec::with_capacity(24 + bitcode.len());
        p.extend_from_slice(&prog_ver.to_le_bytes());
        p.extend_from_slice(&total_dwords.to_le_bytes());
        p.extend_from_slice(b"DXIL");
        p.extend_from_slice(&dxil_ver.to_le_bytes());
        p.extend_from_slice(&16u32.to_le_bytes());
        p.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
        p.extend_from_slice(&bitcode);
        p
    }

    pub(crate) fn build_rts0_blob(
        version: u32,
        num_params: u32,
        num_samplers: u32,
        flags: u32,
        wrapped: bool,
    ) -> Vec<u8> {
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
}

#[cfg(test)]
mod tests {
    use super::test_helpers::{build_dxbc_container, build_dxil_part, build_rts0_blob};
    use super::*;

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
        shex.extend_from_slice(&((0u32 << 16) | (5u32 << 4) | 1u32).to_le_bytes());
        shex.extend_from_slice(&2u32.to_le_bytes());
        let blob = build_dxbc_container(&[(b"SHEX", &shex)]);
        let parsed = parse_shader_container(&blob).expect("valid DXBC");
        assert_eq!(parsed.format, ContainerFormat::Dxbc);
        assert_eq!(parsed.stage, ShaderStage::Ps);
        assert_eq!(parsed.shader_model, ShaderModel { major: 5, minor: 1 });
        assert!(!parsed.has_bitcode);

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
}
