//! `UTexture2D` mip extraction: EPixelFormat resolution, resident mip reads, diagnostics.

use crate::extract::is_valid_user_range;
use crate::{globals, MemoryReader};

use super::vt::read_bulk_data_bytes;
use super::*;
use crate::live_mesh::ism::read_object_name;
use crate::live_mesh::{PixelFormatKind, ReaderExt, TextureMipData};

pub(super) fn read_utf16_zstring(reader: &impl MemoryReader, addr: u64, max_chars: usize) -> Option<String> {
    if !is_valid_user_range(addr, 2) {
        return None;
    }
    let mut raw = vec![0u8; max_chars * 2];
    if !reader.read_bytes(addr, &mut raw) {
        return None;
    }
    let mut units = Vec::new();
    for c in raw.chunks_exact(2) {
        let u = u16::from_le_bytes([c[0], c[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    Some(String::from_utf16_lossy(&units))
}

/// Resolves an Unreal `EPixelFormat` ID by reading `GPixelFormats[fmt].Name` from `ArkAscended.exe`,
/// with standard UE5 fallback IDs when `exe_base == 0` (offline tests).
pub fn resolve_pixel_format(reader: &impl MemoryReader, exe_base: u64, pixel_format: u32) -> Option<PixelFormatKind> {
    if exe_base != 0 && pixel_format < 128 {
        let entry = exe_base
            .checked_add(u64::from(globals::GPIXEL_FORMATS_RVA))?
            .checked_add(u64::from(pixel_format) * 0x30)?;
        if let Some(name_ptr) = reader.read_u64(entry) {
            if let Some(name) = read_utf16_zstring(reader, name_ptr, 32) {
                return match name.as_str() {
                    "B8G8R8A8" | "PF_B8G8R8A8" => Some(PixelFormatKind::Bgra8),
                    "R8G8B8A8" | "PF_R8G8B8A8" => Some(PixelFormatKind::Rgba8),
                    "DXT1" | "PF_DXT1" => Some(PixelFormatKind::Bc1),
                    "DXT3" | "PF_DXT3" => Some(PixelFormatKind::Bc2),
                    "DXT5" | "PF_DXT5" => Some(PixelFormatKind::Bc3),
                    "BC4" | "PF_BC4" => Some(PixelFormatKind::Bc4),
                    "BC5" | "PF_BC5" => Some(PixelFormatKind::Bc5),
                    "BC7" | "PF_BC7" => Some(PixelFormatKind::Bc7),
                    "G8" | "PF_G8" => Some(PixelFormatKind::G8),
                    "G16" | "PF_G16" => Some(PixelFormatKind::G16),
                    _ => None,
                };
            }
        }
    }
    // Standard UE5 EPixelFormat fallback for offline tests (exe_base == 0).
    match pixel_format {
        2 => Some(PixelFormatKind::Bgra8),
        3 => Some(PixelFormatKind::G8),
        4 => Some(PixelFormatKind::G16),
        5 => Some(PixelFormatKind::Bc1),
        6 => Some(PixelFormatKind::Bc2),
        7 => Some(PixelFormatKind::Bc3),
        20 => Some(PixelFormatKind::Bc4),
        21 => Some(PixelFormatKind::Bc5),
        37 => Some(PixelFormatKind::Rgba8),
        39 => Some(PixelFormatKind::Bc7),
        _ => None,
    }
}

pub fn expected_mip_bytes(width: u32, height: u32, format: PixelFormatKind) -> usize {
    let w = width as usize;
    let h = height as usize;
    match format {
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => w * h * 4,
        PixelFormatKind::G8 => w * h,
        PixelFormatKind::G16 => w * h * 2,
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => w.div_ceil(4) * h.div_ceil(4) * 8,
        PixelFormatKind::Bc2 | PixelFormatKind::Bc3 | PixelFormatKind::Bc5 | PixelFormatKind::Bc7 => {
            w.div_ceil(4) * h.div_ceil(4) * 16
        }
    }
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*` for a specific
/// Virtual Texture layer (`layer_index = 0` also falls back to standard non-VT mip chains).
/// Returns `(mip_data, was_virtual_texture)`.
pub fn read_texture2d_mip_layer_ex(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA)?;
    if !is_valid_user_range(platform, 0x38) {
        return None;
    }

    // Check Virtual Texture path first when VTData != 0.
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr != 0 {
        if let Some(vt_mip) = read_virtual_texture_layer_mip(reader, exe_base, vt_ptr, layer_index, max_dim) {
            return Some((vt_mip, true));
        }
    }
    if layer_index > 0 {
        return None;
    }

    // Standard mip chain path.
    // EPixelFormat at FTexturePlatformData + 0x0C is a 1-byte uint8 enum (upper 3 bytes are uninitialized padding!).
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT)?);
    let format = resolve_pixel_format(reader, exe_base, fmt_id)?;
    let mips = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS)?;
    if !(1..=16).contains(&mips.num) {
        return None;
    }

    let is_bc = matches!(
        format,
        PixelFormatKind::Bc1
            | PixelFormatKind::Bc2
            | PixelFormatKind::Bc3
            | PixelFormatKind::Bc4
            | PixelFormatKind::Bc5
            | PixelFormatKind::Bc7
    );

    let mut fallback_mip: Option<(u32, u32, u64, usize)> = None;
    for i in 0..mips.num {
        let Some(mip) = reader
            .read_u64(mips.data + u64::from(i) * 8)
            .filter(|&p| is_valid_user_range(p, 0x50))
        else {
            continue;
        };
        let width = u32::from(reader.read_u16_le(mip + MIP_SIZE_X)?);
        let height = u32::from(reader.read_u16_le(mip + MIP_SIZE_Y)?);
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            continue;
        }
        if is_bc && (width < 4 || height < 4 || width % 4 != 0 || height % 4 != 0) {
            continue;
        }
        let expected = expected_mip_bytes(width, height, format);
        if width <= max_dim && height <= max_dim {
            if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 16 * 1024 * 1024) {
                if bytes.len() >= expected {
                    bytes.truncate(expected);
                    return Some((
                        TextureMipData {
                            width,
                            height,
                            format,
                            bytes,
                        },
                        false,
                    ));
                }
            }
        } else if fallback_mip.is_none() {
            fallback_mip = Some((width, height, mip, expected));
        }
    }
    if let Some((width, height, mip, expected)) = fallback_mip {
        if let Some(mut bytes) = read_bulk_data_bytes(reader, exe_base, mip, 16 * 1024 * 1024) {
            if bytes.len() >= expected {
                bytes.truncate(expected);
                return Some((
                    TextureMipData {
                        width,
                        height,
                        format,
                        bytes,
                    },
                    false,
                ));
            }
        }
    }
    None
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*`, supporting
/// both standard mip chains (`Mips` inline RAM + `FBulkDataBase::GetCopy` IoStore fallback)
/// and UE5 Virtual Textures (`FVirtualTextureBuiltData` at `platform + 0x28`).
/// Returns `(mip_data, was_virtual_texture)`.
pub fn read_texture2d_mip_ex(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    max_dim: u32,
) -> Option<(TextureMipData, bool)> {
    read_texture2d_mip_layer_ex(reader, exe_base, tex_ptr, 0, max_dim)
}

/// Reads the highest-resolution mip (up to `max_dim`) from a `UTexture2D*`.
pub fn read_texture2d_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    tex_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    read_texture2d_mip_ex(reader, exe_base, tex_ptr, max_dim).map(|(m, _)| m)
}

/// Diagnostic summary of a `UTexture2D*`'s `PlatformData`, pixel format, VTData, and mip bulk data.
pub fn diagnose_texture2d(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> String {
    let name = read_object_name(reader, exe_base, tex_ptr).unwrap_or_else(|| "?".into());
    let Some(platform) = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA) else {
        return format!("{name}: unreadable platform ptr");
    };
    if !is_valid_user_range(platform, 0x38) {
        return format!("{name}: platform={platform:#x} invalid");
    }
    let sx = reader.read_i32(platform).unwrap_or(-1);
    let sy = reader.read_i32(platform + 4).unwrap_or(-1);
    let packed = reader.read_u32_le(platform + 8).unwrap_or(0);
    let fmt_id = u32::from(reader.read_u8(platform + PLATFORM_DATA_PIXEL_FORMAT).unwrap_or(0));
    let fmt_name = if exe_base != 0 && fmt_id < 128 {
        reader
            .read_u64(exe_base + u64::from(globals::GPIXEL_FORMATS_RVA) + u64::from(fmt_id) * 0x30)
            .and_then(|p| read_utf16_zstring(reader, p, 32))
            .unwrap_or_else(|| format!("id={fmt_id}"))
    } else {
        format!("id={fmt_id}")
    };
    let vt = reader.read_u64(platform + 0x28).unwrap_or(0);
    let cpu_copy = reader.read_u64(platform + 0x30).unwrap_or(0);
    let mips_hdr = reader.read_tarray_header(platform + PLATFORM_DATA_MIPS);
    let mut mip_info = String::new();
    if let Some(m) = mips_hdr {
        for idx in [0u32, m.num.saturating_sub(1)] {
            if idx < m.num {
                if let Some(mip) = reader.read_u64(m.data + u64::from(idx) * 8) {
                    let mw = reader.read_u16_le(mip + MIP_SIZE_X).unwrap_or(0);
                    let mh = reader.read_u16_le(mip + MIP_SIZE_Y).unwrap_or(0);
                    let raw_ptr = reader.read_u64(mip + MIP_BULK_DATA).unwrap_or(0);
                    let flags = reader.read_u32_le(mip + MIP_BULK_FLAGS).unwrap_or(0);
                    let mut s5 = [0u8; 5];
                    let _ = reader.read_bytes(mip + MIP_BULK_SIZE_5B, &mut s5);
                    let sz = u64::from(s5[0])
                        | (u64::from(s5[1]) << 8)
                        | (u64::from(s5[2]) << 16)
                        | (u64::from(s5[3]) << 24)
                        | (u64::from(s5[4]) << 32);
                    mip_info.push_str(&format!(
                        " mip[{idx}]={mw}x{mh}(ptr={raw_ptr:#x},sz={sz},fl={flags:#x})"
                    ));
                }
            }
        }
    }
    let mut vt_info = String::new();
    if vt != 0 && is_valid_user_range(vt, 0x128) {
        let nl = reader.read_u32_le(vt + VT_NUM_LAYERS).unwrap_or(0);
        let nm = reader.read_u32_le(vt + VT_NUM_MIPS).unwrap_or(0);
        let ts = reader.read_u32_le(vt + VT_TILE_SIZE).unwrap_or(0);
        let tb = reader.read_u32_le(vt + VT_TILE_BORDER_SIZE).unwrap_or(0);
        let l0 = reader.read_u8(vt + VT_LAYER_TYPES).unwrap_or(0);
        let chunks = reader.read_tarray_header(vt + VT_CHUNKS);
        let v1_len = reader
            .read_tarray_header(vt + VT_TILE_OFFSET_IN_CHUNK)
            .map(|h| h.num)
            .unwrap_or(0);
        let mut c0_info = String::new();
        if let Some(ch) = chunks {
            if ch.num > 0 && is_valid_user_range(ch.data, VT_CHUNK_STRIDE as usize) {
                let csz = reader.read_u32_le(ch.data + VT_CHUNK_SIZE_IN_BYTES).unwrap_or(0);
                let codec = reader.read_u8(ch.data + VT_CHUNK_CODEC_TYPE).unwrap_or(255);
                let bfl = reader.read_u32_le(ch.data + MIP_BULK_FLAGS).unwrap_or(0);
                let bptr = reader.read_u64(ch.data + MIP_BULK_DATA).unwrap_or(0);
                c0_info = format!(" c0(sz={csz},codec={codec},fl={bfl:#x},ptr={bptr:#x})");
            }
        }
        vt_info = format!(
            " VT[L={nl} M={nm} tile={ts}+{tb} fmt0={l0} chunks={} v1={v1_len}{c0_info}]",
            chunks.map(|c| c.num).unwrap_or(0)
        );
    }
    format!(
        "{name}: {sx}x{sy} fmt={fmt_name} packed={packed:#x} mips={} vt={vt:#x} cpu={cpu_copy:#x}{mip_info}{vt_info}",
        mips_hdr.map(|m| m.num).unwrap_or(0)
    )
}
