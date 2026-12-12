//! UE 5.8.3 Virtual Texture bulk-data reading, tile/Morton decoding and mip extraction.

use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::MemoryReader;

use super::*;
use crate::live_mesh::{PixelFormatKind, ReaderExt, TextureMipData};

fn read_bulk_data_size(reader: &impl MemoryReader, bulk_owner: u64) -> Option<usize> {
    let mut size_raw = [0u8; 5];
    if !reader.read_bytes(bulk_owner + MIP_BULK_SIZE_5B, &mut size_raw) {
        return None;
    }
    let size = (u64::from(size_raw[0]))
        | (u64::from(size_raw[1]) << 8)
        | (u64::from(size_raw[2]) << 16)
        | (u64::from(size_raw[3]) << 24)
        | (u64::from(size_raw[4]) << 32);
    let size = usize::try_from(size).ok()?;
    (size > 0 && size <= 64 * 1024 * 1024).then_some(size)
}

fn read_bulk_data_ptr(reader: &impl MemoryReader, bulk_owner: u64) -> Option<(u64, usize)> {
    let size = read_bulk_data_size(reader, bulk_owner)?;
    let flags = reader.read_u32_le(bulk_owner + MIP_BULK_FLAGS)?;
    let raw_ptr = reader.read_u64(bulk_owner + MIP_BULK_DATA)?;
    if raw_ptr == 0 {
        return None;
    }
    let data_ptr = if (flags & 0x4000_0000) != 0 {
        // FOwnedBulkDataPtr*: [+0x00] = direct heap buffer, else [+0x10]->[+0x08] = mapped file ptr.
        if !is_valid_user_range(raw_ptr, 0x18) {
            return None;
        }
        let direct = reader.read_u64(raw_ptr)?;
        if direct != 0 {
            direct
        } else {
            let mapped = reader.read_u64(raw_ptr + 0x10)?;
            if !is_valid_user_range(mapped, 0x10) {
                return None;
            }
            reader.read_u64(mapped + 0x08)?
        }
    } else {
        raw_ptr
    };
    if !is_valid_user_range(data_ptr, size) {
        return None;
    }
    Some((data_ptr, size))
}

/// Reads `FBulkDataBase` payload bytes from an owner (`FTexture2DMipMap` or `FVirtualTextureDataChunk`,
/// both having `FBulkDataBase` at `+0x20`). First tries zero-call CPU-resident RAM (`read_bulk_data_ptr`),
/// then falls back to `FBulkDataBase::GetCopy` (`exe_base + 0x017EC050`, synchronous thread-safe
/// `FIoDispatcher::LoadDataDirectly` into caller-owned buffer without mutating `BulkData`).
pub(super) fn read_bulk_data_bytes(
    reader: &impl MemoryReader,
    #[allow(unused_variables)] exe_base: u64,
    bulk_owner: u64,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let size = read_bulk_data_size(reader, bulk_owner)?;
    if size > max_bytes {
        return None;
    }
    if let Some((data_ptr, ram_size)) = read_bulk_data_ptr(reader, bulk_owner) {
        let len = ram_size.min(max_bytes);
        let mut out = vec![0u8; len];
        if reader.read_bytes(data_ptr, &mut out) {
            return Some(out);
        }
    }
    #[cfg(windows)]
    {
        if exe_base != 0 {
            let fn_addr = exe_base.checked_add(BULK_DATA_GET_COPY_RVA)?;
            let mut pro = [0u8; 8];
            if reader.read_bytes(fn_addr, &mut pro) && pro == BULK_DATA_GET_COPY_PROLOGUE {
                let bulk_base = bulk_owner.checked_add(MIP_BULK_DATA)?;
                if !is_valid_user_range(bulk_base, 0x28) {
                    return None;
                }
                let flags = reader.read_u32_le(bulk_owner + MIP_BULK_FLAGS).unwrap_or(0);
                // Reject BULKDATA_Unused (0x20000) or completely zeroed bulk headers.
                if flags == 0 || (flags & 0x0002_0000) != 0 {
                    return None;
                }
                // Fill with an unmistakable 4-byte sentinel so we can verify GetCopy wrote real bytes.
                let mut out = vec![0u8; size];
                for chunk in out.chunks_mut(4) {
                    for (i, b) in chunk.iter_mut().enumerate() {
                        *b = [0xDE, 0xAD, 0xBE, 0xEF][i];
                    }
                }
                type BulkGetCopy = unsafe extern "system" fn(*const core::ffi::c_void, *mut *mut core::ffi::c_void, u8);
                let get_copy: BulkGetCopy = unsafe { core::mem::transmute(fn_addr as usize) };
                let mut dst_ptr = out.as_mut_ptr().cast::<core::ffi::c_void>();
                unsafe {
                    get_copy(bulk_base as *const core::ffi::c_void, &mut dst_ptr, 0);
                }
                let untouched = out.len() >= 4 && out.chunks_exact(4).all(|c| c == [0xDE, 0xAD, 0xBE, 0xEF]);
                if !untouched {
                    return Some(out);
                }
            }
        }
    }
    None
}

/// 2D Morton Z-order encoder matching UE5 `FMath::MortonCode2` (`tx`, `ty` -> interleaved bits).
#[inline]
pub fn morton_encode_2d(x: u32, y: u32) -> u32 {
    #[inline]
    fn part1by1(mut n: u32) -> u32 {
        n &= 0x0000_FFFF;
        n = (n ^ (n << 8)) & 0x00FF_00FF;
        n = (n ^ (n << 4)) & 0x0F0F_0F0F;
        n = (n ^ (n << 2)) & 0x3333_3333;
        n = (n ^ (n << 1)) & 0x5555_5555;
        n
    }
    part1by1(x) | (part1by1(y) << 1)
}

pub(super) fn read_u32_tarray(reader: &impl MemoryReader, addr: u64, max_elems: usize) -> Option<Vec<u32>> {
    let hdr = reader.read_tarray_header(addr)?;
    let count = hdr.num as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > max_elems || !is_valid_user_range(hdr.data, count * 4) {
        return None;
    }
    let mut raw = vec![0u8; count * 4];
    if !reader.read_bytes(hdr.data, &mut raw) {
        return None;
    }
    Some(
        raw.chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect(),
    )
}

/// Exact port of `FVirtualTextureBuiltData::GetTileOffset` (`0x03762180..0x03762368`).
/// Returns byte offset inside `Chunks[chunk_idx]` for `(v_level, v_address, layer_index)`,
/// or `None` if the tile is empty (`0xFFFFFFFF`) or out of bounds.
pub fn vt_get_tile_offset(
    num_layers: u32,
    v_level: u32,
    v_address: u32,
    layer_index: u32,
    chunk_size_in_bytes: u32,
    tile_offset_in_chunk: &[u32],
    tile_index_per_mip: &[u32],
    tile_index_per_chunk: &[u32],
    chunk_index_per_mip: &[u32],
    base_offset_per_mip: &[u32],
    tile_data_offset_per_layer: &[u32],
    v2_addresses: &[u32],
    v2_offsets: &[u32],
) -> Option<u32> {
    if layer_index >= num_layers {
        return None;
    }
    let level = v_level as usize;
    if !tile_offset_in_chunk.is_empty() {
        // Path A (v1): TileOffsetInChunk table
        let mip_start = *tile_index_per_mip.get(level)?;
        let mip_end = *tile_index_per_mip.get(level + 1)?;
        let tile_index = mip_start.checked_add(v_address.checked_mul(num_layers)?)?;
        if tile_index >= mip_end {
            return None;
        }
        let chunk_idx = *chunk_index_per_mip.get(level)? as usize;
        let end_tile = *tile_index_per_chunk.get(chunk_idx + 1)?;
        let lookup = |idx: u32| -> u32 {
            if idx < end_tile {
                tile_offset_in_chunk
                    .get(idx as usize)
                    .copied()
                    .unwrap_or(chunk_size_in_bytes)
            } else {
                chunk_size_in_bytes
            }
        };
        let start_off = lookup(tile_index);
        let end_off = lookup(tile_index.saturating_add(num_layers));
        if start_off == end_off {
            return None;
        }
        let layer_start = lookup(tile_index.saturating_add(layer_index));
        let layer_end = lookup(tile_index.saturating_add(layer_index + 1));
        if layer_start == layer_end {
            return None;
        }
        Some(layer_start)
    } else {
        // Path B (v2): BaseOffsetPerMip + TileOffsetData run-length binary search + TileDataOffsetPerLayer
        let base_offset = *base_offset_per_mip.get(level)?;
        if v2_addresses.is_empty() || v2_addresses.len() != v2_offsets.len() {
            return None;
        }
        // Upper bound of v_address in sorted v2_addresses, minus 1
        let ub = v2_addresses.partition_point(|&a| a <= v_address);
        if ub == 0 {
            return None;
        }
        let run_idx = ub - 1;
        let run_off = v2_offsets[run_idx];
        if run_off == u32::MAX {
            return None;
        }
        let tile_idx = run_off.checked_add(v_address.checked_sub(v2_addresses[run_idx])?)?;
        let tile_stride = *tile_data_offset_per_layer.last()?;
        let layer_off = if layer_index == 0 {
            0
        } else {
            *tile_data_offset_per_layer.get((layer_index - 1) as usize)?
        };
        base_offset
            .checked_add(tile_idx.checked_mul(tile_stride)?)?
            .checked_add(layer_off)
    }
}

pub(super) fn pixel_format_block_layout(format: PixelFormatKind) -> Option<(u32, usize)> {
    match format {
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => Some((4, 8)),
        PixelFormatKind::Bc2 | PixelFormatKind::Bc3 | PixelFormatKind::Bc5 | PixelFormatKind::Bc7 => Some((4, 16)),
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => Some((1, 4)),
        PixelFormatKind::G8 => Some((1, 1)),
        PixelFormatKind::G16 => Some((1, 2)),
    }
}

/// Reads header metadata and per-layer pixel formats from a UE5 `FVirtualTextureBuiltData`.
pub fn read_virtual_texture_info(reader: &impl MemoryReader, exe_base: u64, vt_ptr: u64) -> Option<VirtualTextureInfo> {
    if !is_valid_user_range(vt_ptr, 0x128) {
        return None;
    }
    let num_layers = reader.read_u32_le(vt_ptr + VT_NUM_LAYERS)?;
    let num_mips = reader.read_u32_le(vt_ptr + VT_NUM_MIPS)?;
    let width = reader.read_u32_le(vt_ptr + VT_WIDTH)?;
    let height = reader.read_u32_le(vt_ptr + VT_HEIGHT)?;
    let w_blocks = reader
        .read_u32_le(vt_ptr + VT_WIDTH_IN_BLOCKS)
        .filter(|&b| (1..=16).contains(&b))
        .unwrap_or(1);
    let h_blocks = reader
        .read_u32_le(vt_ptr + VT_HEIGHT_IN_BLOCKS)
        .filter(|&b| (1..=16).contains(&b))
        .unwrap_or(1);
    let tile_size = reader.read_u32_le(vt_ptr + VT_TILE_SIZE)?;
    let tile_border = reader.read_u32_le(vt_ptr + VT_TILE_BORDER_SIZE)?;

    if !(1..=8).contains(&num_layers)
        || !(1..=16).contains(&num_mips)
        || width == 0
        || height == 0
        || width > 65536
        || height > 65536
        || tile_size == 0
        || tile_size > 1024
        || tile_border > 32
    {
        return None;
    }

    let mut layer_formats = [None; 8];
    for l in 0..(num_layers as usize) {
        if let Some(fmt_id) = reader.read_u8(vt_ptr + VT_LAYER_TYPES + l as u64) {
            layer_formats[l] = resolve_pixel_format(reader, exe_base, u32::from(fmt_id));
        }
    }

    Some(VirtualTextureInfo {
        num_layers,
        num_mips,
        width,
        height,
        block_width: (width / w_blocks).max(1),
        block_height: (height / h_blocks).max(1),
        tile_size,
        tile_border,
        layer_formats,
    })
}

/// Inspects whether a `UTexture2D*` is backed by a UE5 Virtual Texture and returns its metadata.
pub fn read_texture2d_vt_info(reader: &impl MemoryReader, exe_base: u64, tex_ptr: u64) -> Option<VirtualTextureInfo> {
    if !is_valid_user_range(tex_ptr, 0x168) {
        return None;
    }
    let platform = reader.read_u64(tex_ptr + TEX2D_PLATFORM_DATA)?;
    if !is_valid_user_range(platform, 0x38) {
        return None;
    }
    let vt_ptr = reader.read_u64(platform + PLATFORM_DATA_VT_DATA).unwrap_or(0);
    if vt_ptr == 0 {
        return None;
    }
    read_virtual_texture_info(reader, exe_base, vt_ptr)
}

/// Fills missing tile slots in a partially-resident high-res VT mip using block/pixel replication
/// from a complete coarser mip of the same format (zero black holes, zero gutter bleed).
fn fill_missing_vt_tiles_from_coarse(
    high: &mut TextureMipData,
    tile_size: u32,
    tiles_x: u32,
    tiles_y: u32,
    present: &[bool],
    coarse: &TextureMipData,
) {
    if high.format != coarse.format || coarse.width == 0 || coarse.height == 0 {
        return;
    }
    let Some((block_dim, block_bytes)) = pixel_format_block_layout(high.format) else {
        return;
    };
    let hi_bx = (high.width / block_dim) as usize;
    let hi_by = (high.height / block_dim) as usize;
    let lo_bx = (coarse.width / block_dim) as usize;
    let lo_by = (coarse.height / block_dim) as usize;
    if hi_bx == 0 || hi_by == 0 || lo_bx == 0 || lo_by == 0 {
        return;
    }
    let hi_row = hi_bx * block_bytes;
    let lo_row = lo_bx * block_bytes;
    if high.bytes.len() < hi_by * hi_row || coarse.bytes.len() < lo_by * lo_row {
        return;
    }
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let tidx = (ty * tiles_x + tx) as usize;
            if present.get(tidx).copied().unwrap_or(true) {
                continue;
            }
            let copy_w = (high.width - tx * tile_size).min(tile_size);
            let copy_h = (high.height - ty * tile_size).min(tile_size);
            let bx0 = ((tx * tile_size) / block_dim) as usize;
            let by0 = ((ty * tile_size) / block_dim) as usize;
            let cbx = (copy_w / block_dim) as usize;
            let cby = (copy_h / block_dim) as usize;
            for dy in 0..cby {
                let hy = by0 + dy;
                let ly = (hy * lo_by / hi_by).min(lo_by - 1);
                for dx in 0..cbx {
                    let hx = bx0 + dx;
                    let lx = (hx * lo_bx / hi_bx).min(lo_bx - 1);
                    let src = ly * lo_row + lx * block_bytes;
                    let dst = hy * hi_row + hx * block_bytes;
                    high.bytes[dst..dst + block_bytes].copy_from_slice(&coarse.bytes[src..src + block_bytes]);
                }
            }
        }
    }
}

/// Decodes an arbitrary layer (`0` = albedo, `1` = normal, `2` = ORM, etc.) of a UE5 Virtual Texture
/// (`FVirtualTextureBuiltData` at `FTexturePlatformData + 0x28`), selecting the highest crisp
/// resident mip up to `max_dim` (e.g. `512` or `1024`), stitching Morton-ordered tiles with exact
/// tile-gutter stripping (native block-aligned fast path + pixel-crop fallback for unaligned borders),
/// and compositing sparse partial high-res mips cleanly from coarser complete mips.
pub fn read_virtual_texture_layer_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    vt_ptr: u64,
    layer_index: u32,
    max_dim: u32,
) -> Option<TextureMipData> {
    let info = read_virtual_texture_info(reader, exe_base, vt_ptr)?;
    if layer_index >= info.num_layers || layer_index >= 8 {
        return None;
    }
    let format = info.layer_formats[layer_index as usize]?;
    let (block_dim, block_bytes) = pixel_format_block_layout(format)?;
    let padded_tile = info.tile_size.checked_add(info.tile_border.checked_mul(2)?)?;
    if padded_tile == 0 {
        return None;
    }
    // Block-aligned gutter stripping preserves native BC1/BC2/BC3/BC5/BC7 blocks losslessly;
    // unaligned borders on BC formats fall back to per-tile RGBA8 decode + exact pixel crop.
    let block_aligned_gutter =
        info.tile_size % block_dim == 0 && info.tile_border % block_dim == 0 && padded_tile % block_dim == 0;
    if !block_aligned_gutter && padded_tile % block_dim != 0 {
        return None;
    }

    let chunks_hdr = reader.read_tarray_header(vt_ptr + VT_CHUNKS)?;
    if !(1..=64).contains(&chunks_hdr.num) {
        return None;
    }
    let chunk_index_per_mip = read_u32_tarray(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)?;
    let tile_offset_in_chunk = read_u32_tarray(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18).unwrap_or_default();
    let tile_index_per_mip = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_index_per_chunk = if !tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_CHUNK, 128)?
    } else {
        Vec::new()
    };
    let base_offset_per_mip = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_BASE_OFFSET_PER_MIP, 32)?
    } else {
        Vec::new()
    };
    let tile_data_offset_per_layer = if tile_offset_in_chunk.is_empty() {
        read_u32_tarray(reader, vt_ptr + VT_TILE_DATA_OFFSET_PER_LAYER, 16)?
    } else {
        Vec::new()
    };
    let tile_offset_data_hdr = if tile_offset_in_chunk.is_empty() {
        reader.read_tarray_header(vt_ptr + VT_TILE_OFFSET_DATA)?
    } else {
        TArrayHeader::default()
    };

    let tile_blocks = (padded_tile / block_dim) as usize;
    let src_row_bytes = tile_blocks * block_bytes;
    let one_tile_bytes = tile_blocks * src_row_bytes;
    let border_blocks = (info.tile_border / block_dim) as usize;

    struct PartialMip {
        mip: TextureMipData,
        tiles_x: u32,
        tiles_y: u32,
        present: Vec<bool>,
        valid_tiles: u32,
        total_tiles: u32,
    }
    let mut best_partial: Option<PartialMip> = None;

    // Walk mips from highest-res <= max_dim downward so we pick the crispest resident mip.
    for v_level in 0..info.num_mips {
        let mip_w = (info.block_width >> v_level).max(1);
        let mip_h = (info.block_height >> v_level).max(1);
        if mip_w > max_dim || mip_h > max_dim {
            continue;
        }
        if block_aligned_gutter
            && (mip_w < block_dim || mip_h < block_dim || mip_w % block_dim != 0 || mip_h % block_dim != 0)
        {
            continue;
        }
        let Some(&chunk_idx) = chunk_index_per_mip.get(v_level as usize) else {
            continue;
        };
        if chunk_idx >= chunks_hdr.num {
            continue;
        }
        let chunk_addr = chunks_hdr.data + u64::from(chunk_idx) * VT_CHUNK_STRIDE;
        if !is_valid_user_range(chunk_addr, VT_CHUNK_STRIDE as usize) {
            continue;
        }
        let Some(chunk_size_in_bytes) = reader.read_u32_le(chunk_addr + VT_CHUNK_SIZE_IN_BYTES) else {
            continue;
        };
        let codec = reader
            .read_u8(chunk_addr + VT_CHUNK_CODEC_TYPE + u64::from(layer_index))
            .unwrap_or(4);

        // Handle solid-color VT codecs (0=Black, 1=OpaqueBlack, 2=White, 3=Flat).
        if codec <= 3 {
            let linear_layer = layer_index > 0 || format == PixelFormatKind::Bc5 || format == PixelFormatKind::Bc4;
            let rgba: [u8; 4] = match codec {
                0 => [0, 0, 0, 0],
                1 => [0, 0, 0, 255],
                2 => [255, 255, 255, 255],
                _ => {
                    let mut raw = [0u8; 16];
                    if reader.read_bytes(
                        vt_ptr + VT_LAYER_FALLBACK_COLORS + u64::from(layer_index) * 16,
                        &mut raw,
                    ) {
                        let f = |i: usize| f32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
                        let conv = |lin: f32| -> u8 {
                            let c = lin.clamp(0.0, 1.0);
                            let v = if linear_layer { c } else { c.powf(1.0 / 2.2) };
                            (v * 255.0).round() as u8
                        };
                        [
                            conv(f(0)),
                            conv(f(1)),
                            conv(f(2)),
                            (f(3).clamp(0.0, 1.0) * 255.0).round() as u8,
                        ]
                    } else if format == PixelFormatKind::Bc5 {
                        [128, 128, 255, 255]
                    } else {
                        [128, 128, 128, 255]
                    }
                }
            };
            return Some(TextureMipData {
                width: 4,
                height: 4,
                format: PixelFormatKind::Rgba8,
                bytes: rgba.repeat(16),
            });
        }
        // Only RawGPU (4) is stitched directly as GPU BC/RGBA blocks.
        if codec != 4 {
            continue;
        }
        // Allow up to 32 MB VT chunks so high-res 512x512 / 1024x1024 multi-layer chunks are never skipped!
        let Some(chunk_bytes) = read_bulk_data_bytes(reader, exe_base, chunk_addr, 32 * 1024 * 1024) else {
            continue;
        };

        let (v2_addresses, v2_offsets) = if tile_offset_in_chunk.is_empty() {
            if v_level >= tile_offset_data_hdr.num {
                continue;
            }
            let tod = tile_offset_data_hdr.data + u64::from(v_level) * VT_TILE_OFFSET_DATA_STRIDE;
            let Some(addrs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_ADDRESSES, 1 << 16) else {
                continue;
            };
            let Some(offs) = read_u32_tarray(reader, tod + VT_TILE_OFFSET_OFFSETS, 1 << 16) else {
                continue;
            };
            (addrs, offs)
        } else {
            (Vec::new(), Vec::new())
        };

        let tiles_x = mip_w.div_ceil(info.tile_size);
        let tiles_y = mip_h.div_ceil(info.tile_size);
        let total_tiles = tiles_x.saturating_mul(tiles_y);
        let mut present = vec![false; total_tiles as usize];
        let mut valid_tiles = 0u32;

        let out_mip = if block_aligned_gutter {
            let dst_blocks_x = (mip_w / block_dim) as usize;
            let dst_blocks_y = (mip_h / block_dim) as usize;
            let dst_row_bytes = dst_blocks_x * block_bytes;
            let mut out_bytes = vec![0u8; dst_blocks_y * dst_row_bytes];

            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    let v_addr = morton_encode_2d(tx, ty);
                    let Some(tile_off) = vt_get_tile_offset(
                        info.num_layers,
                        v_level,
                        v_addr,
                        layer_index,
                        chunk_size_in_bytes,
                        &tile_offset_in_chunk,
                        &tile_index_per_mip,
                        &tile_index_per_chunk,
                        &chunk_index_per_mip,
                        &base_offset_per_mip,
                        &tile_data_offset_per_layer,
                        &v2_addresses,
                        &v2_offsets,
                    ) else {
                        continue;
                    };
                    let tile_off = tile_off as usize;
                    if tile_off.saturating_add(one_tile_bytes) > chunk_bytes.len() {
                        continue;
                    }
                    let copy_w = (mip_w - tx * info.tile_size).min(info.tile_size);
                    let copy_h = (mip_h - ty * info.tile_size).min(info.tile_size);
                    let copy_bx = (copy_w / block_dim) as usize;
                    let copy_by = (copy_h / block_dim) as usize;
                    let copy_row_bytes = copy_bx * block_bytes;
                    let dst_bx0 = ((tx * info.tile_size) / block_dim) as usize;
                    let dst_by0 = ((ty * info.tile_size) / block_dim) as usize;

                    for by in 0..copy_by {
                        let src_off = tile_off + (border_blocks + by) * src_row_bytes + border_blocks * block_bytes;
                        let dst_off = (dst_by0 + by) * dst_row_bytes + dst_bx0 * block_bytes;
                        out_bytes[dst_off..dst_off + copy_row_bytes]
                            .copy_from_slice(&chunk_bytes[src_off..src_off + copy_row_bytes]);
                    }
                    present[(ty * tiles_x + tx) as usize] = true;
                    valid_tiles += 1;
                }
            }
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format,
                bytes: out_bytes,
            }
        } else {
            // Unaligned border pixel-crop fallback: decode each padded tile to RGBA8, crop exact tile_border pixels!
            let dst_row_bytes = (mip_w as usize) * 4;
            let mut out_bytes = vec![0u8; (mip_h as usize) * dst_row_bytes];
            let pad_stride = (padded_tile as usize) * 4;
            let b_px = info.tile_border as usize;

            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    let v_addr = morton_encode_2d(tx, ty);
                    let Some(tile_off) = vt_get_tile_offset(
                        info.num_layers,
                        v_level,
                        v_addr,
                        layer_index,
                        chunk_size_in_bytes,
                        &tile_offset_in_chunk,
                        &tile_index_per_mip,
                        &tile_index_per_chunk,
                        &chunk_index_per_mip,
                        &base_offset_per_mip,
                        &tile_data_offset_per_layer,
                        &v2_addresses,
                        &v2_offsets,
                    ) else {
                        continue;
                    };
                    let tile_off = tile_off as usize;
                    if tile_off.saturating_add(one_tile_bytes) > chunk_bytes.len() {
                        continue;
                    }
                    let tile_mip = TextureMipData {
                        width: padded_tile,
                        height: padded_tile,
                        format,
                        bytes: chunk_bytes[tile_off..tile_off + one_tile_bytes].to_vec(),
                    };
                    let Some(rgba) = decode_mip_to_rgba8(&tile_mip) else {
                        continue;
                    };
                    let copy_w = (mip_w - tx * info.tile_size).min(info.tile_size) as usize;
                    let copy_h = (mip_h - ty * info.tile_size).min(info.tile_size) as usize;
                    let dst_x0 = (tx * info.tile_size) as usize;
                    let dst_y0 = (ty * info.tile_size) as usize;
                    for py in 0..copy_h {
                        let src_off = (b_px + py) * pad_stride + b_px * 4;
                        let dst_off = (dst_y0 + py) * dst_row_bytes + dst_x0 * 4;
                        out_bytes[dst_off..dst_off + copy_w * 4].copy_from_slice(&rgba[src_off..src_off + copy_w * 4]);
                    }
                    present[(ty * tiles_x + tx) as usize] = true;
                    valid_tiles += 1;
                }
            }
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format: PixelFormatKind::Rgba8,
                bytes: out_bytes,
            }
        };

        if valid_tiles == 0 {
            continue;
        }
        if valid_tiles == total_tiles {
            // If we already decoded a higher-res mip with >=50% resident tiles, composite its missing tiles
            // from this complete coarser mip so we keep maximum crispness with zero black holes!
            if let Some(mut hi) = best_partial.take() {
                if hi.valid_tiles * 2 >= hi.total_tiles && hi.mip.format == out_mip.format {
                    fill_missing_vt_tiles_from_coarse(
                        &mut hi.mip,
                        info.tile_size,
                        hi.tiles_x,
                        hi.tiles_y,
                        &hi.present,
                        &out_mip,
                    );
                    return Some(hi.mip);
                }
            }
            return Some(out_mip);
        }
        if best_partial.is_none() {
            best_partial = Some(PartialMip {
                mip: out_mip,
                tiles_x,
                tiles_y,
                present,
                valid_tiles,
                total_tiles,
            });
        }
    }
    best_partial.map(|p| p.mip)
}

/// Decodes layer 0 (albedo) of a UE5 Virtual Texture (`FVirtualTextureBuiltData` at
/// `FTexturePlatformData + 0x28`), stitching border-cropped Morton-ordered tiles into a
/// contiguous BC1/BC2/BC3/BC5/BC7/RGBA8/BGRA8 mip up to `max_dim`.
pub fn read_virtual_texture_mip(
    reader: &impl MemoryReader,
    exe_base: u64,
    vt_ptr: u64,
    max_dim: u32,
) -> Option<TextureMipData> {
    read_virtual_texture_layer_mip(reader, exe_base, vt_ptr, 0, max_dim)
}
