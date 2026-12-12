//! Shared synthetic `.utoc`/`.ucas` fixtures for IoStore bulk tests.

use super::*;
use crate::live_mesh::nanite::{self};

/// Minimal UE 5.8.3 v8 `.utoc` + `.ucas` builder for deterministic offline tests.
pub(super) struct SyntheticContainerBuilder {
    block_size: u32,
    compression_methods: Vec<String>,
    entries: Vec<(IoChunkId, Vec<u8>, u8)>,
    use_perfect_hash: bool,
}

impl SyntheticContainerBuilder {
    pub(super) fn new(block_size: u32) -> Self {
        Self {
            block_size,
            compression_methods: Vec::new(),
            entries: Vec::new(),
            use_perfect_hash: true,
        }
    }

    pub(super) fn add_method(&mut self, name: &str) -> u8 {
        self.compression_methods.push(name.to_string());
        self.compression_methods.len() as u8
    }

    pub(super) fn add_chunk(&mut self, id: IoChunkId, data: Vec<u8>, method_index: u8) {
        self.entries.push((id, data, method_index));
    }

    /// Builds `(utoc_bytes, ucas_bytes)` using `encode_block` for compressed methods (`method_idx > 0`).
    pub(super) fn build_with_encoder<F>(&self, mut encode_block: F) -> (Vec<u8>, Vec<u8>)
    where
        F: FnMut(&str, &[u8]) -> Vec<u8>,
    {
        let n = self.entries.len();
        let raw_ids: Vec<IoChunkId> = self.entries.iter().map(|(id, _, _)| *id).collect();
        let (perm, seeds, overflow) = if self.use_perfect_hash && n > 0 {
            build_perfect_hash_reordered(&raw_ids)
        } else {
            ((0..n).collect(), Vec::new(), Vec::new())
        };

        let mut chunk_ids = Vec::with_capacity(n);
        let mut offset_lengths = Vec::with_capacity(n);
        let mut compression_blocks = Vec::new();
        let mut ucas = Vec::new();
        let mut logical_offset = 0u64;
        let bs = self.block_size as usize;

        for &orig_idx in &perm {
            let (id, ref payload, method_idx) = self.entries[orig_idx];
            chunk_ids.push(id);
            offset_lengths.push(OffsetAndLength {
                offset: logical_offset,
                length: payload.len() as u64,
            });

            let mut pos = 0usize;
            while pos < payload.len() {
                let end = (pos + bs).min(payload.len());
                let slice = &payload[pos..end];
                let encoded = if method_idx == 0 {
                    slice.to_vec()
                } else {
                    let mname = &self.compression_methods[(method_idx - 1) as usize];
                    encode_block(mname, slice)
                };
                compression_blocks.push(CompressedBlockEntry {
                    offset: ucas.len() as u64,
                    compressed_size: encoded.len() as u32,
                    uncompressed_size: slice.len() as u32,
                    compression_method_index: method_idx,
                });
                ucas.extend_from_slice(&encoded);
                // Pad logical stream to compression_block_size boundary so next chunk starts on block boundary.
                logical_offset += bs as u64;
                pos = end;
            }
        }

        let mut hdr = [0u8; format::UTOC_HEADER_SIZE];
        hdr[0..16].copy_from_slice(&format::UTOC_MAGIC);
        hdr[0x10] = format::UTOC_VERSION_V8;
        hdr[0x14..0x18].copy_from_slice(&(format::UTOC_HEADER_SIZE as u32).to_le_bytes());
        hdr[0x18..0x1C].copy_from_slice(&(chunk_ids.len() as u32).to_le_bytes());
        hdr[0x1C..0x20].copy_from_slice(&(compression_blocks.len() as u32).to_le_bytes());
        hdr[0x20..0x24].copy_from_slice(&(format::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
        hdr[0x24..0x28].copy_from_slice(&(self.compression_methods.len() as u32).to_le_bytes());
        hdr[0x28..0x2C].copy_from_slice(&(format::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
        hdr[0x2C..0x30].copy_from_slice(&self.block_size.to_le_bytes());
        hdr[0x34..0x38].copy_from_slice(&1u32.to_le_bytes()); // partition_count = 1
        hdr[0x38..0x40].copy_from_slice(&0x1234_5678_9ABC_DEF0u64.to_le_bytes());
        let flags = if self.compression_methods.is_empty() {
            0
        } else {
            format::CONTAINER_FLAG_COMPRESSED
        };
        hdr[0x50] = flags;
        hdr[0x54..0x58].copy_from_slice(&(seeds.len() as u32).to_le_bytes());
        hdr[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());
        hdr[0x60..0x64].copy_from_slice(&(overflow.len() as u32).to_le_bytes());

        let mut utoc = Vec::new();
        utoc.extend_from_slice(&hdr);
        for id in &chunk_ids {
            utoc.extend_from_slice(&id.raw);
        }
        for ol in &offset_lengths {
            utoc.extend_from_slice(&ol.encode());
        }
        for &s in &seeds {
            utoc.extend_from_slice(&s.to_le_bytes());
        }
        for &ov in &overflow {
            utoc.extend_from_slice(&ov.to_le_bytes());
        }
        for blk in &compression_blocks {
            utoc.extend_from_slice(&blk.encode());
        }
        for m in &self.compression_methods {
            let mut slot = [0u8; format::COMPRESSION_METHOD_NAME_LEN];
            let mb = m.as_bytes();
            let copy_len = mb.len().min(slot.len() - 1);
            slot[..copy_len].copy_from_slice(&mb[..copy_len]);
            utoc.extend_from_slice(&slot);
        }
        // v8 entry metas (24 B each)
        for _ in 0..chunk_ids.len() {
            utoc.extend_from_slice(&[0u8; 24]);
        }

        (utoc, ucas)
    }
}

pub(super) fn build_perfect_hash_reordered(chunk_ids: &[IoChunkId]) -> (Vec<usize>, Vec<i32>, Vec<u32>) {
    let n = chunk_ids.len();
    let seed_count = (n / 2).max(1);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); seed_count];
    for (idx, id) in chunk_ids.iter().enumerate() {
        let b = (hash_chunk_id_with_seed(id, 0) % (seed_count as u64)) as usize;
        buckets[b].push(idx);
    }
    let mut order: Vec<usize> = (0..seed_count).collect();
    order.sort_by(|&a, &b| buckets[b].len().cmp(&buckets[a].len()));

    let mut seeds = vec![0i32; seed_count];
    let mut slot_to_orig: Vec<Option<usize>> = vec![None; n];
    let mut overflow_orig = Vec::new();
    let mut single_buckets = Vec::new();
    let mut trial = Vec::new();

    for &b_idx in &order {
        let bucket = &buckets[b_idx];
        if bucket.is_empty() {
            continue;
        }
        if bucket.len() == 1 {
            single_buckets.push((b_idx, bucket[0]));
            continue;
        }
        let mut placed = false;
        for seed in 1i32..=10_000 {
            trial.clear();
            let mut ok = true;
            for &orig_i in bucket {
                let s = (hash_chunk_id_with_seed(&chunk_ids[orig_i], seed) % (n as u64)) as usize;
                if slot_to_orig[s].is_some() || trial.contains(&s) {
                    ok = false;
                    break;
                }
                trial.push(s);
            }
            if ok {
                seeds[b_idx] = seed;
                for (&orig_i, &s) in bucket.iter().zip(trial.iter()) {
                    slot_to_orig[s] = Some(orig_i);
                }
                placed = true;
                break;
            }
        }
        if !placed {
            for &orig_i in bucket {
                overflow_orig.push(orig_i);
            }
        }
    }

    let free_slots: Vec<usize> = slot_to_orig
        .iter()
        .enumerate()
        .filter_map(|(s, v)| v.is_none().then_some(s))
        .collect();
    let mut cursor = 0usize;
    for (b_idx, orig_i) in single_buckets {
        let s = free_slots[cursor];
        cursor += 1;
        slot_to_orig[s] = Some(orig_i);
        seeds[b_idx] = -((s as i32) + 1);
    }
    let mut overflow_new = Vec::with_capacity(overflow_orig.len());
    for orig_i in overflow_orig {
        let s = free_slots[cursor];
        cursor += 1;
        slot_to_orig[s] = Some(orig_i);
        overflow_new.push(s as u32);
    }
    let perm = slot_to_orig.into_iter().map(|v| v.unwrap()).collect();
    (perm, seeds, overflow_new)
}

struct BitWriter {
    bytes: Vec<u8>,
    bit_pos: usize,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit_pos: 0,
        }
    }

    fn write_bits(&mut self, val: u32, count: u32) {
        for b in 0..count {
            let byte_idx = self.bit_pos >> 3;
            let bit_idx = self.bit_pos & 7;
            if byte_idx >= self.bytes.len() {
                self.bytes.push(0);
            }
            if ((val >> b) & 1) != 0 {
                self.bytes[byte_idx] |= 1u8 << bit_idx;
            }
            self.bit_pos += 1;
        }
    }
}

pub(super) fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 31) & 1) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = (bits & 0x007F_FFFF) >> 13;
    if exp <= 0 {
        sign << 15
    } else if exp >= 31 {
        (sign << 15) | (31 << 10)
    } else {
        (sign << 15) | ((exp as u16) << 10) | (mant as u16)
    }
}

/// Synthesizes a valid UE 5.8.3 Nanite page (`FFixupChunk` + `FPageDiskHeader` + `FClusterDiskHeader`
/// + SOA `FPackedCluster` + quantized positions/indices/attributes) with `tri_count` triangles.
pub(super) fn build_synthetic_nanite_page(
    tri_count: u32,
    lod_error: f32,
    cluster_flags: u32,
    group_index: u32,
    material_slot: u32,
) -> Vec<u8> {
    let num_verts = tri_count + 2;
    let mut pos_bw = BitWriter::new();
    for vi in 0..num_verts {
        let x = (vi % 16) * 4;
        let y = (vi / 16) * 4;
        let z = (vi % 3) * 2;
        pos_bw.write_bits(x, 8);
        pos_bw.write_bits(y, 8);
        pos_bw.write_bits(z, 8);
    }

    let mut idx_bw = BitWriter::new();
    for t in 0..tri_count {
        let v0 = t;
        let v1 = t + 1;
        let v2 = t + 2;
        idx_bw.write_bits(v0, 8);
        idx_bw.write_bits(nanite::zigzag_encode((v1 as i32) - (v0 as i32)), 8);
        idx_bw.write_bits(nanite::zigzag_encode((v2 as i32) - (v0 as i32)), 8);
    }

    // Encode octahedral normal (8 bits each, pointing +Z => (128, 128)) + UV0 (8 bits each).
    let mut attr_bw = BitWriter::new();
    for vi in 0..num_verts {
        attr_bw.write_bits(128, 8);
        attr_bw.write_bits(128, 8);
        attr_bw.write_bits((vi * 13) & 0xFF, 8);
        attr_bw.write_bits((vi * 7) & 0xFF, 8);
    }

    let mut uv_range = [0u8; 32];
    uv_range[0x18..0x1C].copy_from_slice(&8i32.to_le_bytes()); // precision = 8 (scale 1/256)
    uv_range[0x1C..0x20].copy_from_slice(&(8u32 | (8u32 << 8)).to_le_bytes());

    // Layout of PageDiskData:
    // [0..28) FPageDiskHeader
    // [28..72) FClusterDiskHeader (1 cluster)
    // [72..136) FPackedCluster (4 x uint4 = 64 B)
    // [136..168) DecodeInfo (1 FUVRange = 32 B)
    // [168..) PositionData, IndexData, AttributeData
    let decode_info_offset = 136u32;
    let pos_off = decode_info_offset + 32;
    let idx_off = pos_off + pos_bw.bytes.len() as u32;
    let attr_off = idx_off + idx_bw.bytes.len() as u32;

    let mut disk = Vec::new();
    // FPageDiskHeader (28 B)
    disk.extend_from_slice(&1u32.to_le_bytes()); // num_clusters
    disk.extend_from_slice(&4u32.to_le_bytes()); // num_raw_float4s
    disk.extend_from_slice(&1u32.to_le_bytes()); // num_tex_coords
    disk.extend_from_slice(&0u32.to_le_bytes()); // num_vertex_refs
    disk.extend_from_slice(&decode_info_offset.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes()); // strip_bitmask_offset
    disk.extend_from_slice(&0u32.to_le_bytes()); // vertex_ref_bitmask_offset

    // FClusterDiskHeader (44 B)
    disk.extend_from_slice(&idx_off.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());
    disk.extend_from_slice(&pos_off.to_le_bytes());
    disk.extend_from_slice(&attr_off.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());
    disk.extend_from_slice(&0u32.to_le_bytes());

    // FPackedCluster (16 dwords, 1 cluster => SOA == AOS)
    let mut w = [0u32; 16];
    w[0] = num_verts;
    w[1] = tri_count;
    w[3] = group_index << 16;
    // bits_per_index_raw = 7 => 8 bits; pos_prec_raw = 0 => default; pos_bits = [8, 8, 8]; norm_prec = 8
    w[7] = 7 | (8 << 9) | (8 << 14) | (8 << 19) | (8 << 24);
    w[11] = 100.0f32.to_bits();
    w[12] = u32::from(f32_to_f16(lod_error)) | (u32::from(f32_to_f16(1.0)) << 16);
    w[13] = (cluster_flags & 0xFFFF) | (1 << 18); // num_uvs = 1, packed indices
    w[14] = 32; // bits_per_attribute = 32
    w[15] = material_slot & 0x3F;
    for word in w {
        disk.extend_from_slice(&word.to_le_bytes());
    }
    disk.extend_from_slice(&uv_range);
    disk.extend_from_slice(&pos_bw.bytes);
    disk.extend_from_slice(&idx_bw.bytes);
    disk.extend_from_slice(&attr_bw.bytes);

    // Prepend 24-byte FFixupChunk header (Magic = 0x464E, NumClusters = 1)
    let mut page = Vec::with_capacity(24 + disk.len());
    page.extend_from_slice(&nanite::offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
    page.extend_from_slice(&0u16.to_le_bytes()); // num_group_fixups
    page.extend_from_slice(&0u16.to_le_bytes()); // num_part_fixups
    page.extend_from_slice(&1u16.to_le_bytes()); // num_clusters
    page.extend_from_slice(&0u16.to_le_bytes()); // num_reconsider_pages
    page.extend_from_slice(&0u16.to_le_bytes()); // padding
    page.extend_from_slice(&0u32.to_le_bytes()); // num_parent_fixups
    page.extend_from_slice(&0u32.to_le_bytes()); // num_hierarchy_locations
    page.extend_from_slice(&0u32.to_le_bytes()); // num_cluster_indices
    page.extend_from_slice(&disk);
    page
}

pub(super) fn write_bytes_at(mem: &mut [u8], base: u64, addr: u64, data: &[u8]) {
    let off = (addr - base) as usize;
    mem[off..off + data.len()].copy_from_slice(data);
}

pub(super) fn write_tarray(mem: &mut [u8], base: u64, addr: u64, data_ptr: u64, num: u32) {
    write_bytes_at(mem, base, addr, &data_ptr.to_le_bytes());
    write_bytes_at(mem, base, addr + 8, &(num as i32).to_le_bytes());
    write_bytes_at(mem, base, addr + 12, &(num as i32).to_le_bytes());
}

pub(super) fn write_5b_le(mem: &mut [u8], base: u64, addr: u64, val: u64) {
    let b = [
        (val & 0xFF) as u8,
        ((val >> 8) & 0xFF) as u8,
        ((val >> 16) & 0xFF) as u8,
        ((val >> 24) & 0xFF) as u8,
        ((val >> 32) & 0xFF) as u8,
    ];
    write_bytes_at(mem, base, addr, &b);
}

pub(super) fn make_solid_bc1_block(r5: u16, g6: u16, b5: u16) -> [u8; 8] {
    let c0 = (r5 << 11) | (g6 << 5) | b5;
    let c1 = c0.saturating_sub(1);
    let mut blk = [0u8; 8];
    blk[0..2].copy_from_slice(&c0.to_le_bytes());
    blk[2..4].copy_from_slice(&c1.to_le_bytes());
    // All 16 texels pick index 0 -> c0
    blk
}

pub(super) fn make_solid_bc3_block(r5: u16, g6: u16, b5: u16, alpha: u8) -> [u8; 16] {
    let mut blk = [0u8; 16];
    blk[0] = alpha;
    blk[1] = alpha.saturating_sub(1);
    // Alpha indices all 0 -> alpha
    blk[8..16].copy_from_slice(&make_solid_bc1_block(r5, g6, b5));
    blk
}

pub(super) fn make_solid_bc4_block(val: u8) -> [u8; 8] {
    [val, val.saturating_sub(1), 0, 0, 0, 0, 0, 0]
}

pub(super) fn make_solid_bc5_block(nx: u8, ny: u8) -> [u8; 16] {
    let mut blk = [0u8; 16];
    blk[0..8].copy_from_slice(&make_solid_bc4_block(nx));
    blk[8..16].copy_from_slice(&make_solid_bc4_block(ny));
    blk
}

/// Valid BC7 Mode 6 block (1 subset, 7-bit RGBA + 1-bit p-bit, all indices = 0).
pub(super) fn make_solid_bc7_mode6_block(r7: u8, g7: u8, b7: u8, a7: u8) -> [u8; 16] {
    let mut v: u128 = 0;
    let mut pos = 0u32;
    let mut push = |bits: u32, n: u32| {
        v |= u128::from(bits) << pos;
        pos += n;
    };
    push(0b100_0000, 7); // Mode 6: 6 zero bits then 1
    push(u32::from(r7 & 0x7F), 7);
    push(u32::from(r7 & 0x7F), 7);
    push(u32::from(g7 & 0x7F), 7);
    push(u32::from(g7 & 0x7F), 7);
    push(u32::from(b7 & 0x7F), 7);
    push(u32::from(b7 & 0x7F), 7);
    push(u32::from(a7 & 0x7F), 7);
    push(u32::from(a7 & 0x7F), 7);
    push(1, 1); // ep0 p-bit
    push(1, 1); // ep1 p-bit
                // Remaining 63 index bits all 0 -> endpoint 0
    v.to_le_bytes()
}

/// Builds a Morton-ordered, border-padded single-mip VT chunk for `dim x dim` with `tile_size`
/// and `tile_border`, painting interior blocks with `interior_block` and border gutter blocks
/// with `gutter_block` so tests prove exact gutter cropping!
pub(super) fn build_synthetic_vt_chunk(
    dim: u32,
    tile_size: u32,
    tile_border: u32,
    interior_block: &[u8],
    gutter_block: &[u8],
) -> (Vec<u8>, Vec<u32>, Vec<u32>, Vec<u32>) {
    let block_dim = 4u32;
    let block_bytes = interior_block.len();
    assert_eq!(block_bytes, gutter_block.len());
    let padded = tile_size + tile_border * 2;
    let pad_blocks = (padded / block_dim) as usize;
    let border_blocks = (tile_border / block_dim) as usize;
    let inner_blocks = (tile_size / block_dim) as usize;

    let tiles_x = dim / tile_size;
    let tiles_y = dim / tile_size;
    let total_tiles = (tiles_x * tiles_y) as usize;
    let one_tile_bytes = pad_blocks * pad_blocks * block_bytes;

    let mut chunk = vec![0u8; total_tiles * one_tile_bytes];
    let mut tile_offsets = Vec::with_capacity(total_tiles + 1);

    // Construct one reusable tile with distinct gutter vs interior blocks.
    let mut single_tile = vec![0u8; one_tile_bytes];
    for by in 0..pad_blocks {
        for bx in 0..pad_blocks {
            let is_gutter = bx < border_blocks
                || by < border_blocks
                || bx >= border_blocks + inner_blocks
                || by >= border_blocks + inner_blocks;
            let src = if is_gutter { gutter_block } else { interior_block };
            let dst = (by * pad_blocks + bx) * block_bytes;
            single_tile[dst..dst + block_bytes].copy_from_slice(src);
        }
    }

    // Store tiles in Morton Z-order slots so vt_get_tile_offset finds every (tx, ty).
    for m in 0..total_tiles {
        let off = m * one_tile_bytes;
        tile_offsets.push(off as u32);
        chunk[off..off + one_tile_bytes].copy_from_slice(&single_tile);
    }
    tile_offsets.push(chunk.len() as u32);

    let tile_index_per_mip = vec![0u32, total_tiles as u32];
    let tile_index_per_chunk = vec![0u32, total_tiles as u32];
    (chunk, tile_offsets, tile_index_per_mip, tile_index_per_chunk)
}
