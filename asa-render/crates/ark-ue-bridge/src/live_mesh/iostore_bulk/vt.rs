//! Virtual Texture chunk slicing, high-res VT mip stitching and decoding.

use std::fmt;

use crate::extract::{is_valid_user_range, MemoryReader, TArrayHeader};

use super::format;
use super::*;
use crate::live_mesh::material_vt::{
    self, decode_mip_to_rgba8, decode_normal_mip_to_rgba8, morton_encode_2d, read_virtual_texture_info,
    vt_get_tile_offset, VirtualTextureInfo, PLATFORM_DATA_VT_DATA, TEX2D_PLATFORM_DATA, VT_BASE_OFFSET_PER_MIP,
    VT_CHUNKS, VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP, VT_CHUNK_SIZE_IN_BYTES, VT_CHUNK_STRIDE,
    VT_TILE_DATA_OFFSET_PER_LAYER, VT_TILE_INDEX_PER_CHUNK, VT_TILE_INDEX_PER_MIP, VT_TILE_OFFSET_ADDRESSES,
    VT_TILE_OFFSET_DATA, VT_TILE_OFFSET_DATA_STRIDE, VT_TILE_OFFSET_IN_CHUNK, VT_TILE_OFFSET_OFFSETS,
};
use crate::live_mesh::{PixelFormatKind, ReaderExt, TextureMipData};

/// Offline or live descriptor for a single `FVirtualTextureDataChunk` slice inside IoStore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VtChunkRequest {
    pub chunk_id: IoChunkId,
    /// Byte offset inside the IoStore `.ubulk`/`.uptnl` chunk (`BulkDataOffset`).
    pub chunk_offset: u64,
    /// Byte size of the VT chunk (`ChunkSize` / `BulkDataSize` / `SizeInBytes`).
    pub chunk_size: u32,
    /// UE5 `EVirtualTextureCodec` byte for the target layer (`4` = `RawGPU`).
    pub codec_type: u8,
}

/// Metadata required to stitch a single mip level (`v_level`) and layer (`layer_index`) from a
/// raw `FVirtualTextureDataChunk` byte buffer using [`material_vt::vt_get_tile_offset`].
pub struct VtMipLayout<'a> {
    pub info: VirtualTextureInfo,
    pub v_level: u32,
    pub layer_index: u32,
    pub chunk_size_in_bytes: u32,
    pub tile_offset_in_chunk: &'a [u32],
    pub tile_index_per_mip: &'a [u32],
    pub tile_index_per_chunk: &'a [u32],
    pub chunk_index_per_mip: &'a [u32],
    pub base_offset_per_mip: &'a [u32],
    pub tile_data_offset_per_layer: &'a [u32],
    pub v2_addresses: &'a [u32],
    pub v2_offsets: &'a [u32],
}

/// Stitched + CPU-decoded high-res Virtual Texture mip (`512px`–`2048px`) ready for GPU upload
/// or offline pixel verification.
pub struct DecodedVtMip {
    /// Contiguous native-format mip (`BC1`/`BC3`/`BC4`/`BC5`/`BC7`/`RGBA8`/`BGRA8`).
    pub mip: TextureMipData,
    /// Full `RGBA8` (`width * height * 4` bytes) produced by `material_vt`'s BC1/BC3/BC4/BC5/BC7 decoders.
    pub rgba8: Vec<u8>,
    pub v_level: u32,
    pub layer_index: u32,
    pub tiles_decoded: u32,
    pub tiles_total: u32,
}

impl fmt::Debug for DecodedVtMip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedVtMip")
            .field("width", &self.mip.width)
            .field("height", &self.mip.height)
            .field("format", &self.mip.format)
            .field("mip_bytes_len", &self.mip.bytes.len())
            .field("rgba8_len", &self.rgba8.len())
            .field("v_level", &self.v_level)
            .field("layer_index", &self.layer_index)
            .field("tiles_decoded", &self.tiles_decoded)
            .field("tiles_total", &self.tiles_total)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// IoStoreBulkReader
// ---------------------------------------------------------------------------

impl IoStoreBulkReader {
    /// Reads raw bytes of one `FVirtualTextureDataChunk` from `.utoc`/`.ucas` by
    /// `ChunkOffset` / `ChunkSize`, enforcing `EVirtualTextureCodec::RawGPU` (`4`) and LRU caching.
    pub fn read_vt_chunk_bytes(&mut self, req: &VtChunkRequest) -> Result<Vec<u8>, IoStoreBulkError> {
        if req.codec_type != format::VT_CODEC_RAW_GPU {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "VT chunk codec is not RawGPU (4)",
            ));
        }
        if req.chunk_size == 0 {
            return Err(IoStoreBulkError::VirtualTextureDecode("VT chunk_size is 0"));
        }
        self.read_chunk_slice(req.chunk_id, req.chunk_offset, req.chunk_size as usize)
    }

    /// Fetches a high-res VT chunk (`512px`–`2048px`) from IoStore and stitches all Morton-ordered
    /// tiles for `(layout.v_level, layout.layer_index)` with exact gutter stripping into a
    /// contiguous GPU-ready [`TextureMipData`] (`BC1`/`BC3`/`BC4`/`BC5`/`BC7`/`RGBA8`/`BGRA8`).
    pub fn decode_vt_chunk_mip(
        &mut self,
        req: &VtChunkRequest,
        layout: &VtMipLayout<'_>,
    ) -> Result<TextureMipData, IoStoreBulkError> {
        let chunk_bytes = self.read_vt_chunk_bytes(req)?;
        let (mip, _, _) = stitch_vt_mip_from_chunk_bytes(layout, &chunk_bytes)?;
        Ok(mip)
    }

    /// Fetches a high-res VT chunk (`512px`–`2048px`) from IoStore, stitches it, and decodes it
    /// directly through [`material_vt`]'s BC1/BC3/BC4/BC5/BC7 CPU decoders (`decode_normal_mip_to_rgba8`
    /// for `BC5`, `decode_mip_to_rgba8` for all other formats).
    pub fn decode_vt_chunk_mip_rgba8(
        &mut self,
        req: &VtChunkRequest,
        layout: &VtMipLayout<'_>,
    ) -> Result<DecodedVtMip, IoStoreBulkError> {
        let chunk_bytes = self.read_vt_chunk_bytes(req)?;
        let (mip, tiles_decoded, tiles_total) = stitch_vt_mip_from_chunk_bytes(layout, &chunk_bytes)?;
        let rgba8 = if mip.format == PixelFormatKind::Bc5 {
            decode_normal_mip_to_rgba8(&mip)
        } else {
            decode_mip_to_rgba8(&mip)
        }
        .ok_or(IoStoreBulkError::VirtualTextureDecode(
            "material_vt BC/RGBA decoder rejected stitched VT mip",
        ))?;

        Ok(DecodedVtMip {
            mip,
            rgba8,
            v_level: layout.v_level,
            layer_index: layout.layer_index,
            tiles_decoded,
            tiles_total,
        })
    }

    /// Live-memory + IoStore high-res Virtual Texture layer extractor ready for
    /// `ark-renderer-host/src/live/cache_tex.rs`.
    ///
    /// Walks `v_level = 0..info.num_mips` up to `max_dim` (e.g. `1024` or `2048`). For each mip's
    /// `FVirtualTextureDataChunk`, uses CPU-resident RAM when mapped, otherwise fetches the chunk
    /// directly from `.utoc`/`.ucas` via `BulkDataDescriptor` (`BulkChunkId`, `BulkDataOffset`,
    /// `BulkDataSize`) + bounded LRU cache — never stopping at coarse resident mip-tails!
    pub fn read_virtual_texture_layer_mip_with_iostore(
        &mut self,
        reader: &impl MemoryReader,
        exe_base: u64,
        vt_ptr: u64,
        layer_index: u32,
        max_dim: u32,
    ) -> Result<TextureMipData, IoStoreBulkError> {
        let info = read_virtual_texture_info(reader, exe_base, vt_ptr).ok_or(
            IoStoreBulkError::VirtualTextureDecode("unreadable FVirtualTextureBuiltData"),
        )?;
        if layer_index >= info.num_layers || layer_index >= 8 {
            return Err(IoStoreBulkError::VirtualTextureDecode("VT layer_index out of range"));
        }
        let format = info.layer_formats[layer_index as usize]
            .ok_or(IoStoreBulkError::VirtualTextureDecode("unknown VT layer pixel format"))?;
        let (block_dim, _) = pixel_format_block_layout(format)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("unsupported VT pixel format"))?;
        let padded_tile = info
            .tile_size
            .checked_add(
                info.tile_border
                    .checked_mul(2)
                    .ok_or(IoStoreBulkError::VirtualTextureDecode("VT tile_border overflow"))?,
            )
            .ok_or(IoStoreBulkError::VirtualTextureDecode("VT padded_tile overflow"))?;
        if padded_tile == 0 || !padded_tile.is_multiple_of(block_dim) {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "VT padded_tile not block-aligned",
            ));
        }

        let chunks_hdr = reader
            .read_tarray_header(vt_ptr + VT_CHUNKS)
            .filter(|h| (1..=64).contains(&h.num))
            .ok_or(IoStoreBulkError::VirtualTextureDecode("invalid VT Chunks TArray"))?;

        let chunk_index_per_mip = read_u32_tarray(reader, vt_ptr + VT_CHUNK_INDEX_PER_MIP, 32)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable ChunkIndexPerMip"))?;
        let tile_offset_in_chunk =
            read_u32_tarray(reader, vt_ptr + VT_TILE_OFFSET_IN_CHUNK, 1 << 18).unwrap_or_default();
        let tile_index_per_mip = if !tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_MIP, 32)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable TileIndexPerMip"))?
        } else {
            Vec::new()
        };
        let tile_index_per_chunk = if !tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_TILE_INDEX_PER_CHUNK, 128)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable TileIndexPerChunk"))?
        } else {
            Vec::new()
        };
        let base_offset_per_mip = if tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_BASE_OFFSET_PER_MIP, 32)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable BaseOffsetPerMip"))?
        } else {
            Vec::new()
        };
        let tile_data_offset_per_layer = if tile_offset_in_chunk.is_empty() {
            read_u32_tarray(reader, vt_ptr + VT_TILE_DATA_OFFSET_PER_LAYER, 16).ok_or(
                IoStoreBulkError::VirtualTextureDecode("unreadable TileDataOffsetPerLayer"),
            )?
        } else {
            Vec::new()
        };
        let tile_offset_data_hdr = if tile_offset_in_chunk.is_empty() {
            reader
                .read_tarray_header(vt_ptr + VT_TILE_OFFSET_DATA)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("unreadable TileOffsetData"))?
        } else {
            TArrayHeader::default()
        };

        let mut last_err = IoStoreBulkError::VirtualTextureDecode("no readable VT mip within max_dim");

        for v_level in 0..info.num_mips {
            let mip_w = (info.block_width >> v_level).max(1);
            let mip_h = (info.block_height >> v_level).max(1);
            if mip_w > max_dim || mip_h > max_dim {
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
                .unwrap_or(format::VT_CODEC_RAW_GPU);
            if codec != format::VT_CODEC_RAW_GPU {
                continue;
            }

            let Some(desc) = read_vt_chunk_bulk_descriptor(reader, chunk_addr) else {
                continue;
            };

            let read_len = usize::try_from(desc.bulk_size)
                .ok()
                .filter(|&n| n > 0 && n <= format::MAX_SAFE_BULK_SLICE_BYTES)
                .or_else(|| {
                    (chunk_size_in_bytes > 0 && (chunk_size_in_bytes as usize) <= format::MAX_SAFE_BULK_SLICE_BYTES)
                        .then_some(chunk_size_in_bytes as usize)
                });
            let Some(read_len) = read_len else {
                continue;
            };

            // 1. Prefer CPU-resident mapped RAM when already present; 2. Else read from IoStore!
            let chunk_bytes = if desc.resolved_cpu_ptr != 0 && is_valid_user_range(desc.resolved_cpu_ptr, read_len) {
                let mut buf = vec![0u8; read_len];
                if reader.read_bytes(desc.resolved_cpu_ptr, &mut buf) {
                    Ok(buf)
                } else {
                    self.read_bulk_descriptor_slice(&desc, 0, read_len)
                }
            } else {
                self.read_bulk_descriptor_slice(&desc, 0, read_len)
            };

            let chunk_bytes = match chunk_bytes {
                Ok(b) => b,
                Err(e) => {
                    last_err = e;
                    continue;
                }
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

            let layout = VtMipLayout {
                info,
                v_level,
                layer_index,
                chunk_size_in_bytes,
                tile_offset_in_chunk: &tile_offset_in_chunk,
                tile_index_per_mip: &tile_index_per_mip,
                tile_index_per_chunk: &tile_index_per_chunk,
                chunk_index_per_mip: &chunk_index_per_mip,
                base_offset_per_mip: &base_offset_per_mip,
                tile_data_offset_per_layer: &tile_data_offset_per_layer,
                v2_addresses: &v2_addresses,
                v2_offsets: &v2_offsets,
            };

            match stitch_vt_mip_from_chunk_bytes(&layout, &chunk_bytes) {
                Ok((mip, decoded, total)) if decoded == total && decoded > 0 => return Ok(mip),
                Ok((mip, decoded, _)) if decoded > 0 => return Ok(mip),
                Ok(_) => {}
                Err(e) => last_err = e,
            }
        }

        Err(last_err)
    }

    /// Convenience wrapper taking a `UTexture2D*`, chasing `PlatformData` (`+0x160`) -> `VTData`
    /// (`+0x28`), and decoding the highest crisp VT mip up to `max_dim` (`512`–`2048`) via IoStore.
    pub fn read_texture2d_vt_mip_with_iostore(
        &mut self,
        reader: &impl MemoryReader,
        exe_base: u64,
        tex_ptr: u64,
        layer_index: u32,
        max_dim: u32,
    ) -> Result<TextureMipData, IoStoreBulkError> {
        if !is_valid_user_range(tex_ptr, 0x168) {
            return Err(IoStoreBulkError::VirtualTextureDecode("invalid UTexture2D pointer"));
        }
        let platform = reader
            .read_u64(tex_ptr + TEX2D_PLATFORM_DATA)
            .filter(|&p| is_valid_user_range(p, 0x38))
            .ok_or(IoStoreBulkError::VirtualTextureDecode(
                "invalid FTexturePlatformData pointer",
            ))?;
        let vt_ptr = reader
            .read_u64(platform + PLATFORM_DATA_VT_DATA)
            .filter(|&p| p != 0)
            .ok_or(IoStoreBulkError::VirtualTextureDecode(
                "UTexture2D has no FVirtualTextureBuiltData",
            ))?;
        self.read_virtual_texture_layer_mip_with_iostore(reader, exe_base, vt_ptr, layer_index, max_dim)
    }
}

// ---------------------------------------------------------------------------
// Pure Offline VT Tile Stitcher (reuses material_vt::vt_get_tile_offset & BC decoders)
// ---------------------------------------------------------------------------

#[inline]
fn pixel_format_block_layout(format: PixelFormatKind) -> Option<(u32, usize)> {
    match format {
        PixelFormatKind::Bc1 | PixelFormatKind::Bc4 => Some((4, 8)),
        PixelFormatKind::Bc2 | PixelFormatKind::Bc3 | PixelFormatKind::Bc5 | PixelFormatKind::Bc7 => Some((4, 16)),
        PixelFormatKind::Bgra8 | PixelFormatKind::Rgba8 => Some((1, 4)),
        PixelFormatKind::G8 => Some((1, 1)),
        PixelFormatKind::G16 => Some((1, 2)),
    }
}

fn read_u32_tarray(reader: &impl MemoryReader, addr: u64, max_elems: usize) -> Option<Vec<u32>> {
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
    Some(raw.as_chunks::<4>().0.iter().map(|&c| u32::from_le_bytes(c)).collect())
}

/// Stitches Morton-ordered, border-padded tiles from `chunk_bytes` for one Virtual Texture mip
/// level and layer into a contiguous [`TextureMipData`], returning `(mip, valid_tiles, total_tiles)`.
pub fn stitch_vt_mip_from_chunk_bytes(
    layout: &VtMipLayout<'_>,
    chunk_bytes: &[u8],
) -> Result<(TextureMipData, u32, u32), IoStoreBulkError> {
    let info = layout.info;
    if layout.layer_index >= info.num_layers || layout.layer_index >= 8 {
        return Err(IoStoreBulkError::VirtualTextureDecode("layer_index out of bounds"));
    }
    if layout.v_level >= info.num_mips {
        return Err(IoStoreBulkError::VirtualTextureDecode("v_level out of bounds"));
    }
    let format = info.layer_formats[layout.layer_index as usize]
        .ok_or(IoStoreBulkError::VirtualTextureDecode("missing layer pixel format"))?;
    let (block_dim, block_bytes) = pixel_format_block_layout(format)
        .ok_or(IoStoreBulkError::VirtualTextureDecode("unsupported layer pixel format"))?;

    let mip_w = (info.block_width >> layout.v_level).max(1);
    let mip_h = (info.block_height >> layout.v_level).max(1);
    let padded_tile = info
        .tile_size
        .checked_add(
            info.tile_border
                .checked_mul(2)
                .ok_or(IoStoreBulkError::VirtualTextureDecode("tile_border overflow"))?,
        )
        .ok_or(IoStoreBulkError::VirtualTextureDecode("padded_tile overflow"))?;
    if info.tile_size == 0 || padded_tile == 0 || !padded_tile.is_multiple_of(block_dim) {
        return Err(IoStoreBulkError::VirtualTextureDecode("invalid VT tile dimensions"));
    }

    let block_aligned_gutter = info.tile_size.is_multiple_of(block_dim)
        && info.tile_border.is_multiple_of(block_dim)
        && mip_w >= block_dim
        && mip_h >= block_dim
        && mip_w.is_multiple_of(block_dim)
        && mip_h.is_multiple_of(block_dim);

    let tile_blocks = (padded_tile / block_dim) as usize;
    let src_row_bytes = tile_blocks
        .checked_mul(block_bytes)
        .ok_or(IoStoreBulkError::VirtualTextureDecode("tile row overflow"))?;
    let one_tile_bytes = tile_blocks
        .checked_mul(src_row_bytes)
        .ok_or(IoStoreBulkError::VirtualTextureDecode("tile bytes overflow"))?;
    let border_blocks = (info.tile_border / block_dim) as usize;

    let tiles_x = mip_w.div_ceil(info.tile_size);
    let tiles_y = mip_h.div_ceil(info.tile_size);
    let total_tiles = tiles_x
        .checked_mul(tiles_y)
        .ok_or(IoStoreBulkError::VirtualTextureDecode("tile grid overflow"))?;
    let mut valid_tiles = 0u32;

    if block_aligned_gutter {
        let dst_blocks_x = (mip_w / block_dim) as usize;
        let dst_blocks_y = (mip_h / block_dim) as usize;
        let dst_row_bytes = dst_blocks_x
            .checked_mul(block_bytes)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("dst row overflow"))?;
        let total_out_bytes = dst_blocks_y
            .checked_mul(dst_row_bytes)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("dst image overflow"))?;
        if total_out_bytes > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: total_out_bytes,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        let mut out_bytes = vec![0u8; total_out_bytes];

        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let v_addr = morton_encode_2d(tx, ty);
                let Some(tile_off) = vt_get_tile_offset(
                    info.num_layers,
                    layout.v_level,
                    v_addr,
                    layout.layer_index,
                    layout.chunk_size_in_bytes,
                    layout.tile_offset_in_chunk,
                    layout.tile_index_per_mip,
                    layout.tile_index_per_chunk,
                    layout.chunk_index_per_mip,
                    layout.base_offset_per_mip,
                    layout.tile_data_offset_per_layer,
                    layout.v2_addresses,
                    layout.v2_offsets,
                ) else {
                    continue;
                };
                let tile_off = tile_off as usize;
                let Some(tile_end) = tile_off.checked_add(one_tile_bytes) else {
                    return Err(IoStoreBulkError::VirtualTextureDecode("VT tile offset overflow"));
                };
                if tile_end > chunk_bytes.len() {
                    return Err(IoStoreBulkError::VirtualTextureDecode(
                        "VT tile truncated beyond chunk bytes",
                    ));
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
                valid_tiles += 1;
            }
        }

        if valid_tiles == 0 {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "no valid tiles decoded from VT chunk",
            ));
        }

        Ok((
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format,
                bytes: out_bytes,
            },
            valid_tiles,
            total_tiles,
        ))
    } else {
        // Unaligned gutter border: decode each padded tile via material_vt BC/RGBA decoder, then pixel-crop.
        let dst_row_bytes = (mip_w as usize)
            .checked_mul(4)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("rgba row overflow"))?;
        let total_out_bytes = (mip_h as usize)
            .checked_mul(dst_row_bytes)
            .ok_or(IoStoreBulkError::VirtualTextureDecode("rgba image overflow"))?;
        if total_out_bytes > format::MAX_SAFE_BULK_SLICE_BYTES {
            return Err(IoStoreBulkError::SliceTooLarge {
                requested: total_out_bytes,
                limit: format::MAX_SAFE_BULK_SLICE_BYTES,
            });
        }
        let mut out_bytes = vec![0u8; total_out_bytes];
        let pad_stride = (padded_tile as usize) * 4;
        let b_px = info.tile_border as usize;

        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let v_addr = morton_encode_2d(tx, ty);
                let Some(tile_off) = vt_get_tile_offset(
                    info.num_layers,
                    layout.v_level,
                    v_addr,
                    layout.layer_index,
                    layout.chunk_size_in_bytes,
                    layout.tile_offset_in_chunk,
                    layout.tile_index_per_mip,
                    layout.tile_index_per_chunk,
                    layout.chunk_index_per_mip,
                    layout.base_offset_per_mip,
                    layout.tile_data_offset_per_layer,
                    layout.v2_addresses,
                    layout.v2_offsets,
                ) else {
                    continue;
                };
                let tile_off = tile_off as usize;
                let Some(tile_end) = tile_off.checked_add(one_tile_bytes) else {
                    return Err(IoStoreBulkError::VirtualTextureDecode("VT tile offset overflow"));
                };
                if tile_end > chunk_bytes.len() {
                    return Err(IoStoreBulkError::VirtualTextureDecode(
                        "VT tile truncated beyond chunk bytes",
                    ));
                }
                let tile_mip = TextureMipData {
                    width: padded_tile,
                    height: padded_tile,
                    format,
                    bytes: chunk_bytes[tile_off..tile_end].to_vec(),
                };
                let rgba = if format == PixelFormatKind::Bc5 {
                    decode_normal_mip_to_rgba8(&tile_mip)
                } else {
                    decode_mip_to_rgba8(&tile_mip)
                }
                .ok_or(IoStoreBulkError::VirtualTextureDecode(
                    "material_vt failed to decode unaligned VT tile",
                ))?;
                let copy_w = (mip_w - tx * info.tile_size).min(info.tile_size) as usize;
                let copy_h = (mip_h - ty * info.tile_size).min(info.tile_size) as usize;
                let dst_x0 = (tx * info.tile_size) as usize;
                let dst_y0 = (ty * info.tile_size) as usize;
                for py in 0..copy_h {
                    let src_off = (b_px + py) * pad_stride + b_px * 4;
                    let dst_off = (dst_y0 + py) * dst_row_bytes + dst_x0 * 4;
                    out_bytes[dst_off..dst_off + copy_w * 4].copy_from_slice(&rgba[src_off..src_off + copy_w * 4]);
                }
                valid_tiles += 1;
            }
        }

        if valid_tiles == 0 {
            return Err(IoStoreBulkError::VirtualTextureDecode(
                "no valid tiles decoded from VT chunk",
            ));
        }

        Ok((
            TextureMipData {
                width: mip_w,
                height: mip_h,
                format: PixelFormatKind::Rgba8,
                bytes: out_bytes,
            },
            valid_tiles,
            total_tiles,
        ))
    }
}

/// Re-export [`material_vt::VT_CODEC_RAW_GPU`] reference check helper for callers verifying
/// whether a chunk's layer codec is GPU-decodable (`4`).
#[inline]
pub const fn is_raw_gpu_vt_codec(codec_byte: u8) -> bool {
    codec_byte == format::VT_CODEC_RAW_GPU
}

/// Keeps `material_vt` module symbols referenced cleanly when only unit-tested or wired selectively.
#[inline]
pub const fn vt_bulk_data_field_offset() -> u64 {
    material_vt::MIP_BULK_DATA
}
