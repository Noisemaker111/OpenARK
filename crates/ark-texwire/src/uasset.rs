//! Read-only UE4.5-ARK `UTexture2D` `.uasset` parser and mip-chain extractor.
//!
//! Strictly read-only: parses `FPackageFileSummary` + `FTexturePlatformData` directly from
//! cooked ARK `.uasset` buffers (`PF_DXT1`, `PF_DXT5`, `PF_BC5`, `PF_B8G8R8A8`, `PF_G8`) and
//! extracts every mip level's raw GPU bytes, storage mode (inline vs external tail), and role.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const PACKAGE_FILE_TAG: u32 = 0x9E2A_83C1;
const BULKDATA_FORCE_INLINE: u32 = 0x40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    Dxt1,
    Dxt5,
    Bc5,
    Bgra8,
    G8,
}

impl PixelFormat {
    pub fn from_ue_name(name: &str) -> Option<Self> {
        match name {
            "PF_DXT1" => Some(Self::Dxt1),
            "PF_DXT5" => Some(Self::Dxt5),
            "PF_BC5" => Some(Self::Bc5),
            "PF_B8G8R8A8" => Some(Self::Bgra8),
            "PF_G8" => Some(Self::G8),
            _ => None,
        }
    }

    pub fn ue_name(self) -> &'static str {
        match self {
            Self::Dxt1 => "PF_DXT1",
            Self::Dxt5 => "PF_DXT5",
            Self::Bc5 => "PF_BC5",
            Self::Bgra8 => "PF_B8G8R8A8",
            Self::G8 => "PF_G8",
        }
    }

    /// Bytes per 4x4 block for block-compressed formats, or None for uncompressed formats.
    pub fn block_bytes(self) -> Option<usize> {
        match self {
            Self::Dxt1 => Some(8),
            Self::Dxt5 | Self::Bc5 => Some(16),
            Self::Bgra8 | Self::G8 => None,
        }
    }

    /// Expected raw GPU payload bytes for a single mip of size `w x h`.
    pub fn expected_mip_bytes(self, w: u32, h: u32) -> usize {
        let bx = ((w as usize) + 3) / 4;
        let by = ((h as usize) + 3) / 4;
        match self {
            Self::Dxt1 => bx * by * 8,
            Self::Dxt5 | Self::Bc5 => bx * by * 16,
            Self::Bgra8 => (w as usize) * (h as usize) * 4,
            Self::G8 => (w as usize) * (h as usize),
        }
    }

    pub fn is_bcn(self) -> bool {
        matches!(self, Self::Dxt1 | Self::Dxt5 | Self::Bc5)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TextureRole {
    /// Standard color diffuse/albedo (`DXT1` or opaque `DXT5`).
    AlbedoOpaque,
    /// Color texture with real non-constant alpha (foliage cutouts, hair, UI, VFX).
    AlbedoAlpha,
    /// Two-channel tangent-space normal map (`PF_BC5`).
    NormalBc5,
    /// Packed multi-channel PBR/colorization/roughness/AO mask (`_M`, `_R`, `_AO`, `_Mask`, `_C`).
    MaskPacked,
}

impl TextureRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::AlbedoOpaque => "albedo-opaque",
            Self::AlbedoAlpha => "albedo-alpha",
            Self::NormalBc5 => "normal-bc5",
            Self::MaskPacked => "mask-packed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct MipLevel {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub inline: bool,
    pub bulk_flags: u32,
    pub data_offset: usize,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ParsedTexture {
    pub name: String,
    pub rel_path: String,
    pub category: String,
    pub format: PixelFormat,
    pub file_size: usize,
    pub mips: Vec<MipLevel>,
    pub has_active_alpha: bool,
    pub role: TextureRole,
}

impl ParsedTexture {
    pub fn total_mip_bytes(&self) -> usize {
        self.mips.iter().map(|m| m.data.len()).sum()
    }

    pub fn mip0(&self) -> Option<&MipLevel> {
        self.mips.first()
    }
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > buf.len() {
        return Err("unexpected EOF reading u32".into());
    }
    let v = u32::from_le_bytes(buf[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(v)
}

fn read_i32(buf: &[u8], pos: &mut usize) -> Result<i32, String> {
    if *pos + 4 > buf.len() {
        return Err("unexpected EOF reading i32".into());
    }
    let v = i32::from_le_bytes(buf[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(v)
}

fn read_i64(buf: &[u8], pos: &mut usize) -> Result<i64, String> {
    if *pos + 8 > buf.len() {
        return Err("unexpected EOF reading i64".into());
    }
    let v = i64::from_le_bytes(buf[*pos..*pos + 8].try_into().unwrap());
    *pos += 8;
    Ok(v)
}

fn skip_fstring(buf: &[u8], pos: &mut usize) -> Result<(), String> {
    let n = read_i32(buf, pos)?;
    if n == 0 {
        return Ok(());
    }
    let bytes = if n > 0 {
        n as usize
    } else {
        (-n) as usize * 2
    };
    if *pos + bytes > buf.len() {
        return Err("truncated FString in package summary".into());
    }
    *pos += bytes;
    Ok(())
}

/// Finds the first valid `PF_*` FString in `FTexturePlatformData` starting from `search_from`.
fn find_pixel_format(buf: &[u8], search_from: usize) -> Option<(usize, usize, String)> {
    let mut cursor = search_from.max(4);
    while cursor + 6 < buf.len() {
        let rel = buf[cursor..].windows(3).position(|w| w == b"PF_")?;
        let idx = cursor + rel;
        cursor = idx + 3;
        if idx < 4 {
            continue;
        }
        let slen = i32::from_le_bytes(buf[idx - 4..idx].try_into().ok()?);
        if !(5..=40).contains(&slen) {
            continue;
        }
        let slen_u = slen as usize;
        if idx + slen_u > buf.len() || buf[idx + slen_u - 1] != 0 {
            continue;
        }
        let raw = &buf[idx..idx + slen_u - 1];
        if !raw.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            continue;
        }
        let fmt = std::str::from_utf8(raw).ok()?.to_string();
        return Some((idx, slen_u, fmt));
    }
    None
}

/// Checks if a `PF_DXT5` mip payload has any alpha value below 254 (i.e. real non-constant alpha).
pub fn dxt5_has_active_alpha(raw: &[u8]) -> bool {
    let mut off = 0;
    while off + 16 <= raw.len() {
        let a0 = raw[off];
        let a1 = raw[off + 1];
        if a0 < 254 || a1 < 254 {
            // Check whether indices actually reference non-255 values
            let bits_lo = (raw[off + 2] as u32)
                | ((raw[off + 3] as u32) << 8)
                | ((raw[off + 4] as u32) << 16);
            let bits_hi = (raw[off + 5] as u32)
                | ((raw[off + 6] as u32) << 8)
                | ((raw[off + 7] as u32) << 16);
            let mut pal = [0u8; 8];
            pal[0] = a0;
            pal[1] = a1;
            if a0 > a1 {
                for i in 1..=6 {
                    pal[i + 1] = (((7 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 3) / 7) as u8;
                }
            } else {
                for i in 1..=4 {
                    pal[i + 1] = (((5 - i) as u32 * a0 as u32 + i as u32 * a1 as u32 + 2) / 5) as u8;
                }
                pal[6] = 0;
                pal[7] = 255;
            }
            for k in 0..16 {
                let idx = if k < 8 {
                    (bits_lo >> (k * 3)) & 7
                } else {
                    (bits_hi >> ((k - 8) * 3)) & 7
                } as usize;
                if pal[idx] < 254 {
                    return true;
                }
            }
        }
        off += 16;
    }
    false
}

/// Classifies a texture's semantic role from its pixel format, alpha usage, and UE4 naming convention.
pub fn classify_role(name: &str, format: PixelFormat, has_active_alpha: bool) -> TextureRole {
    if format == PixelFormat::Bc5 {
        return TextureRole::NormalBc5;
    }
    let lower = name.to_ascii_lowercase();
    let is_mask = lower.ends_with("_m")
        || lower.ends_with("_mask")
        || lower.ends_with("_masks")
        || lower.ends_with("_r")
        || lower.ends_with("_roughness")
        || lower.ends_with("_ao")
        || lower.ends_with("_orm")
        || lower.ends_with("_c")
        || lower.ends_with("_colorize")
        || lower.ends_with("_layered")
        || lower.contains("_mask_")
        || lower.contains("colorize")
        || lower.contains("layered")
        || lower.contains("_rough")
        || lower.contains("_metal")
        || lower.contains("_spec");
    if is_mask {
        return TextureRole::MaskPacked;
    }
    if has_active_alpha {
        TextureRole::AlbedoAlpha
    } else {
        TextureRole::AlbedoOpaque
    }
}

/// Parses all valid mips from a cooked UE4.5-ARK `UTexture2D` `.uasset` buffer.
pub fn parse_uasset_texture(
    buf: &[u8],
    name: String,
    rel_path: String,
    category: String,
) -> Result<ParsedTexture, String> {
    if buf.len() < 180 {
        return Err("uasset buffer too small".into());
    }
    let mut pos = 0usize;
    let tag = read_u32(buf, &mut pos)?;
    if tag != PACKAGE_FILE_TAG {
        return Err(format!("invalid UE4 package magic 0x{tag:08x}"));
    }
    let _legacy_ver = read_i32(buf, &mut pos)?;
    let _legacy_ue3 = read_i32(buf, &mut pos)?;
    let _ue4_ver = read_i32(buf, &mut pos)?;
    let _lic_ver = read_i32(buf, &mut pos)?;
    let custom_count = read_i32(buf, &mut pos)?;
    if !(0..=1024).contains(&custom_count) {
        return Err(format!("invalid custom version count {custom_count}"));
    }
    pos += (custom_count as usize) * 20;
    let total_header_size = read_i32(buf, &mut pos)? as usize;
    skip_fstring(buf, &mut pos)?; // folderName
    let _pkg_flags = read_u32(buf, &mut pos)?;
    let _name_count = read_i32(buf, &mut pos)?;
    let name_offset = read_i32(buf, &mut pos)? as usize;

    if name_offset < 16 || name_offset > buf.len() {
        return Err(format!("invalid name_offset {name_offset}"));
    }
    let bulk_data_start_offset =
        i64::from_le_bytes(buf[name_offset - 16..name_offset - 8].try_into().unwrap());

    if total_header_size == 0 || total_header_size >= buf.len() {
        return Err(format!("invalid total_header_size {total_header_size}"));
    }

    let (fmt_idx, fmt_len, fmt_str) = find_pixel_format(buf, total_header_size)
        .ok_or_else(|| "no PF_* pixel format found in uasset".to_string())?;
    let format = PixelFormat::from_ue_name(&fmt_str)
        .ok_or_else(|| format!("unsupported pixel format {fmt_str}"))?;

    let p = fmt_idx - 4;
    let q = p + 4 + fmt_len;
    if q + 8 > buf.len() {
        return Err("truncated FTexturePlatformData header".into());
    }
    let num_mips = i32::from_le_bytes(buf[q + 4..q + 8].try_into().unwrap());
    if !(1..=32).contains(&num_mips) {
        return Err(format!("unexpected mip count {num_mips}"));
    }

    let mut mp = q + 8;
    let mut mips = Vec::with_capacity(num_mips as usize);
    for m in 0..num_mips as usize {
        if mp + 24 > buf.len() {
            break;
        }
        let _cooked = read_i32(buf, &mut mp)?;
        let bulk_flags = read_u32(buf, &mut mp)?;
        let _elem_count = read_i32(buf, &mut mp)?;
        let size_on_disk = read_i32(buf, &mut mp)?;
        let offset_in_file = read_i64(buf, &mut mp)?;

        let inline = (bulk_flags & BULKDATA_FORCE_INLINE) != 0;
        let data_offset_i64 = if inline {
            let off = mp as i64;
            if size_on_disk < 0 || mp + size_on_disk as usize > buf.len() {
                break;
            }
            mp += size_on_disk as usize;
            off
        } else {
            bulk_data_start_offset + offset_in_file
        };

        if mp + 8 > buf.len() {
            break;
        }
        let mip_w = read_i32(buf, &mut mp)?;
        let mip_h = read_i32(buf, &mut mp)?;

        if size_on_disk > 0
            && mip_w > 0
            && mip_h > 0
            && data_offset_i64 >= 0
            && (data_offset_i64 as usize) + (size_on_disk as usize) <= buf.len()
        {
            let data_offset = data_offset_i64 as usize;
            let data = buf[data_offset..data_offset + size_on_disk as usize].to_vec();
            mips.push(MipLevel {
                index: m,
                width: mip_w as u32,
                height: mip_h as u32,
                inline,
                bulk_flags,
                data_offset,
                data,
            });
        }
    }

    if mips.is_empty() {
        return Err("no valid mip payloads found".into());
    }

    let has_active_alpha = match format {
        PixelFormat::Dxt5 => dxt5_has_active_alpha(&mips[0].data),
        PixelFormat::Bgra8 => mips[0].data.chunks_exact(4).any(|px| px[3] < 254),
        _ => false,
    };
    let role = classify_role(&name, format, has_active_alpha);

    Ok(ParsedTexture {
        name,
        rel_path,
        category,
        format,
        file_size: buf.len(),
        mips,
        has_active_alpha,
        role,
    })
}

/// Strictly read-only file loader for a single `.uasset` texture.
pub fn load_uasset_texture(
    path: &Path,
    rel_path: String,
    category: String,
) -> Result<ParsedTexture, String> {
    let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    parse_uasset_texture(&buf, name, rel_path, category)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expected_mip_bytes_match_bcn_spec() {
        assert_eq!(PixelFormat::Dxt1.expected_mip_bytes(1024, 1024), 524_288);
        assert_eq!(PixelFormat::Dxt5.expected_mip_bytes(1024, 1024), 1_048_576);
        assert_eq!(PixelFormat::Bc5.expected_mip_bytes(2048, 2048), 4_194_304);
        assert_eq!(PixelFormat::Dxt1.expected_mip_bytes(2, 2), 8);
    }

    #[test]
    fn dxt5_alpha_detection_distinguishes_opaque_and_transparent() {
        let opaque_block = [255u8, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(!dxt5_has_active_alpha(&opaque_block));

        let alpha_block = [255u8, 64, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(dxt5_has_active_alpha(&alpha_block));
    }

    #[test]
    fn role_classification_handles_normals_masks_and_alpha() {
        assert_eq!(
            classify_role("T_Rex_N", PixelFormat::Bc5, false),
            TextureRole::NormalBc5
        );
        assert_eq!(
            classify_role("T_Rex_M", PixelFormat::Dxt1, false),
            TextureRole::MaskPacked
        );
        assert_eq!(
            classify_role("Dodorex_Layered", PixelFormat::Dxt1, false),
            TextureRole::MaskPacked
        );
        assert_eq!(
            classify_role("T_Leaf_D", PixelFormat::Dxt5, true),
            TextureRole::AlbedoAlpha
        );
        assert_eq!(
            classify_role("T_Rock_D", PixelFormat::Dxt5, false),
            TextureRole::AlbedoOpaque
        );
    }
}
