//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::super::f16_to_f32;
use super::format::*;

/// Binary-verified UE 5.8.3 `FFixupChunk::FHeader` (`24` bytes = `0x18`, `0x0349C502` & `0x0349E230`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixupChunkHeader {
    pub magic: u16,
    pub num_group_fixups: u16,
    pub num_part_fixups: u16,
    pub num_clusters: u16,
    pub num_reconsider_pages: u16,
    pub padding: u16,
    pub num_parent_fixups: u32,
    pub num_hierarchy_locations: u32,
    pub num_cluster_indices: u32,
}

impl FixupChunkHeader {
    /// Parse and validate `FFixupChunk::FHeader` (`Magic == 0x464E`).
    pub fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::FFIXUP_CHUNK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("FFixupChunk"));
        }
        let magic = rd_u16(bytes, 0x00).ok_or(NaniteDecodeError::TruncatedHeader("FFixupChunk"))?;
        if magic != offsets::NANITE_FIXUP_MAGIC {
            return Err(NaniteDecodeError::InvalidFixupMagic {
                expected: offsets::NANITE_FIXUP_MAGIC,
                actual: magic,
            });
        }
        Ok(Self {
            magic,
            num_group_fixups: rd_u16(bytes, 0x02).unwrap_or(0),
            num_part_fixups: rd_u16(bytes, 0x04).unwrap_or(0),
            num_clusters: rd_u16(bytes, 0x06).unwrap_or(0),
            num_reconsider_pages: rd_u16(bytes, 0x08).unwrap_or(0),
            padding: rd_u16(bytes, 0x0A).unwrap_or(0),
            num_parent_fixups: rd_u32(bytes, 0x0C).unwrap_or(0),
            num_hierarchy_locations: rd_u32(bytes, 0x10).unwrap_or(0),
            num_cluster_indices: rd_u32(bytes, 0x14).unwrap_or(0),
        })
    }

    /// Exact UE 5.8.3 `FFixupChunk::GetSize()` verified against `0x0349E230..0x0349E267`:
    /// `24 + 16*NumGroupFixups + 12*NumPartFixups + 10*NumParentFixups + 4*NumHierarchyLocations + 2*NumReconsiderPages + NumClusterIndices`.
    pub fn total_byte_size(&self) -> Option<usize> {
        let mut sz: usize = offsets::FFIXUP_CHUNK_HEADER_SIZE;
        sz = sz.checked_add((self.num_group_fixups as usize).checked_mul(16)?)?;
        sz = sz.checked_add((self.num_part_fixups as usize).checked_mul(12)?)?;
        sz = sz.checked_add((self.num_parent_fixups as usize).checked_mul(10)?)?;
        sz = sz.checked_add((self.num_hierarchy_locations as usize).checked_mul(4)?)?;
        sz = sz.checked_add((self.num_reconsider_pages as usize).checked_mul(2)?)?;
        sz = sz.checked_add(self.num_cluster_indices as usize)?;
        Some(sz)
    }
}

/// Binary-verified UE 5.8.3 `FGroupFixup` (`16` bytes, `ApplyFixups` @ `0x0349C570..0x0349C7A7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupFixup {
    pub page_dependencies: u32,
    pub flags: u32,
    pub first_part_fixup: u16,
    pub num_part_fixups: u16,
    pub first_parent_fixup: u16,
    pub num_parent_fixups: u16,
}

/// Binary-verified UE 5.8.3 `FPartFixup` (`12` bytes, `ApplyFixups` @ `0x0349C636..0x0349C6CE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartFixup {
    pub page_index: u16,
    pub start_cluster_index: u8,
    pub leaf_counter: u8,
    pub first_hierarchy_location: u32,
    pub num_hierarchy_locations: u32,
}

/// Binary-verified UE 5.8.3 `FParentFixup` (`10` bytes, `ApplyFixups` @ `0x0349C7ED..0x0349CAAA`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentFixup {
    pub page_index: u16,
    pub part_fixup_page_index: u16,
    pub part_fixup_index: u16,
    pub num_cluster_indices: u16,
    pub first_cluster_index: u16,
}

/// Complete parsed UE 5.8.3 `FFixupChunk` tables enabling exact, hole-free, non-overlapping
/// coarse-to-fine streaming cuts under strict per-mesh triangle budgets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFixupChunk {
    pub header: FixupChunkHeader,
    pub group_fixups: Vec<GroupFixup>,
    pub part_fixups: Vec<PartFixup>,
    pub parent_fixups: Vec<ParentFixup>,
    pub hierarchy_locations: Vec<u32>,
    pub cluster_indices: Vec<u8>,
}

impl ParsedFixupChunk {
    /// Parses all binary-verified `FFixupChunk` tables from `page_bytes` starting with `0x464E`.
    pub fn parse(page_bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        let header = FixupChunkHeader::parse(page_bytes)?;
        let total = header.total_byte_size().ok_or(NaniteDecodeError::InvalidFixupSize {
            computed: usize::MAX,
            available: page_bytes.len(),
        })?;
        if total > page_bytes.len() {
            return Err(NaniteDecodeError::InvalidFixupSize {
                computed: total,
                available: page_bytes.len(),
            });
        }

        let mut off = offsets::FFIXUP_CHUNK_HEADER_SIZE;
        let ng = header.num_group_fixups as usize;
        let mut group_fixups = Vec::with_capacity(ng);
        for _ in 0..ng {
            group_fixups.push(GroupFixup {
                page_dependencies: rd_u32(page_bytes, off).unwrap_or(0),
                flags: rd_u32(page_bytes, off + 4).unwrap_or(0),
                first_part_fixup: rd_u16(page_bytes, off + 8).unwrap_or(0),
                num_part_fixups: rd_u16(page_bytes, off + 10).unwrap_or(0),
                first_parent_fixup: rd_u16(page_bytes, off + 12).unwrap_or(0),
                num_parent_fixups: rd_u16(page_bytes, off + 14).unwrap_or(0),
            });
            off += 16;
        }

        let np = header.num_part_fixups as usize;
        let mut part_fixups = Vec::with_capacity(np);
        for _ in 0..np {
            part_fixups.push(PartFixup {
                page_index: rd_u16(page_bytes, off).unwrap_or(0),
                start_cluster_index: page_bytes[off + 2],
                leaf_counter: page_bytes[off + 3],
                first_hierarchy_location: rd_u32(page_bytes, off + 4).unwrap_or(0),
                num_hierarchy_locations: rd_u32(page_bytes, off + 8).unwrap_or(0),
            });
            off += 12;
        }

        let npar = header.num_parent_fixups as usize;
        let mut parent_fixups = Vec::with_capacity(npar);
        for _ in 0..npar {
            parent_fixups.push(ParentFixup {
                page_index: rd_u16(page_bytes, off).unwrap_or(0),
                part_fixup_page_index: rd_u16(page_bytes, off + 2).unwrap_or(0),
                part_fixup_index: rd_u16(page_bytes, off + 4).unwrap_or(0),
                num_cluster_indices: rd_u16(page_bytes, off + 6).unwrap_or(0),
                first_cluster_index: rd_u16(page_bytes, off + 8).unwrap_or(0),
            });
            off += 10;
        }

        let nh = header.num_hierarchy_locations as usize;
        let mut hierarchy_locations = Vec::with_capacity(nh);
        for _ in 0..nh {
            hierarchy_locations.push(rd_u32(page_bytes, off).unwrap_or(0));
            off += 4;
        }

        // Skip ReconsiderPages (`2 * NumReconsiderPages`).
        off += (header.num_reconsider_pages as usize) * 2;

        let nci = header.num_cluster_indices as usize;
        let cluster_indices = page_bytes[off..off + nci].to_vec();

        Ok(Self {
            header,
            group_fixups,
            part_fixups,
            parent_fixups,
            hierarchy_locations,
            cluster_indices,
        })
    }

    #[inline]
    pub fn has_hierarchy_fixups(&self) -> bool {
        !self.part_fixups.is_empty()
            && !self.parent_fixups.is_empty()
            && !self.cluster_indices.is_empty()
            && self
                .group_fixups
                .iter()
                .any(|g| g.num_part_fixups > 0 && g.num_parent_fixups > 0)
    }
}

/// Evaluates UE 5.8.3 `FPageRangeKey` residency (binary-verified @ `0x034ADA40..0x034ADB55`).
///
/// - Bit 30 (`0x4000_0000`): `HasStreamingPages` (when clear, all dependencies are root pages -> true).
/// - Bit 31 (`0x8000_0000`): `IsMultiRange` (recursively checks `PageRangeLookup[start..start+count]`).
/// - Bits 0..5: `count`, Bits 5..30: `start`.
pub fn page_range_key_is_resident(
    key: u32,
    page_range_lookup: &[u32],
    num_root_pages: u32,
    is_page_loaded: &impl Fn(u32) -> bool,
) -> bool {
    pub(crate) fn check_inner(
        key: u32,
        lookup: &[u32],
        num_root_pages: u32,
        is_page_loaded: &impl Fn(u32) -> bool,
        depth: u32,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        // Bit 30 clear => no streaming page dependencies (root-only).
        if (key & (1u32 << 30)) == 0 {
            return true;
        }
        let count = key & 0x1F;
        if count == 0 {
            return true;
        }
        let is_multi = (key & (1u32 << 31)) != 0;
        let start = (key >> 5) & 0x01FF_FFFF;
        if is_multi {
            for i in 0..count {
                let Some(&sub_key) = lookup.get((start as usize).saturating_add(i as usize)) else {
                    return false;
                };
                if !check_inner(sub_key, lookup, num_root_pages, is_page_loaded, depth + 1) {
                    return false;
                }
            }
            true
        } else {
            for i in 0..count {
                let p = start.saturating_add(i);
                if p >= num_root_pages && !is_page_loaded(p) {
                    return false;
                }
            }
            true
        }
    }
    check_inner(key, page_range_lookup, num_root_pages, is_page_loaded, 0)
}

/// Strips an optional leading `FFixupChunk` (`0x464E`) and returns `(Option<FixupChunkHeader>, page_disk_bytes)`.
pub fn strip_fixup_chunk(page_bytes: &[u8]) -> Result<(Option<FixupChunkHeader>, &[u8]), NaniteDecodeError> {
    if page_bytes.len() >= offsets::FFIXUP_CHUNK_HEADER_SIZE
        && rd_u16(page_bytes, 0) == Some(offsets::NANITE_FIXUP_MAGIC)
    {
        let fixup = FixupChunkHeader::parse(page_bytes)?;
        let fixup_size = fixup.total_byte_size().ok_or(NaniteDecodeError::InvalidFixupSize {
            computed: usize::MAX,
            available: page_bytes.len(),
        })?;
        if fixup_size > page_bytes.len() {
            return Err(NaniteDecodeError::InvalidFixupSize {
                computed: fixup_size,
                available: page_bytes.len(),
            });
        }
        Ok((Some(fixup), &page_bytes[fixup_size..]))
    } else {
        Ok((None, page_bytes))
    }
}

/// `FPageDiskHeader` at offset `0` of `PageDiskData` (`28` bytes = 7 x `u32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageDiskHeader {
    pub num_clusters: u32,
    pub num_raw_float4s: u32,
    pub num_tex_coords: u32,
    pub num_vertex_refs: u32,
    pub decode_info_offset: u32,
    pub strip_bitmask_offset: u32,
    pub vertex_ref_bitmask_offset: u32,
}

impl PageDiskHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::FPAGE_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("FPageDiskHeader"));
        }
        let num_clusters = rd_u32(bytes, 0x00).unwrap_or(0);
        if num_clusters == 0 || (num_clusters as usize) > offsets::NANITE_MAX_CLUSTERS_PER_PAGE {
            return Err(NaniteDecodeError::InvalidClusterCount(num_clusters));
        }
        // Never reject a whole page over its texcoord-set count: multi-UV foliage/tree meshes
        // carry more sets than rocks (VT + lightmap + wind UV2 + ...). We only *consume* UV0/UV1
        // and skip extras, and per-cluster range bounds are still checked in `decode_single_cluster`.
        // Clamp the stored count to the UE 8-set ceiling so a corrupt/misdetected header cannot
        // produce an absurd DecodeInfo stride; genuine counts (<= 8) pass through untouched.
        let num_tex_coords = rd_u32(bytes, 0x08)
            .unwrap_or(0)
            .min(offsets::NANITE_MAX_TEXCOORDS as u32);
        Ok(Self {
            num_clusters,
            num_raw_float4s: rd_u32(bytes, 0x04).unwrap_or(0),
            num_tex_coords,
            num_vertex_refs: rd_u32(bytes, 0x0C).unwrap_or(0),
            decode_info_offset: rd_u32(bytes, 0x10).unwrap_or(0),
            strip_bitmask_offset: rd_u32(bytes, 0x14).unwrap_or(0),
            vertex_ref_bitmask_offset: rd_u32(bytes, 0x18).unwrap_or(0),
        })
    }
}

/// Per-cluster disk stream offsets (`FClusterDiskHeader`, `44` bytes = 11 x `u32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterDiskHeader {
    pub index_data_offset: u32,
    pub page_cluster_map_offset: u32,
    pub vertex_ref_data_offset: u32,
    pub low_bytes_data_offset: u32,
    pub mid_bytes_data_offset: u32,
    pub high_bytes_data_offset: u32,
    pub position_data_offset: u32,
    pub attribute_data_offset: u32,
    pub num_vertex_refs: u32,
    pub num_prev_ref_vertices_before_dwords_not_aligned: u32,
    pub num_prev_new_vertices_before_dwords_not_aligned: u32,
}

impl ClusterDiskHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::FCLUSTER_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader"));
        }
        Ok(Self {
            index_data_offset: rd_u32(bytes, 0x00).unwrap_or(0),
            page_cluster_map_offset: rd_u32(bytes, 0x04).unwrap_or(0),
            vertex_ref_data_offset: rd_u32(bytes, 0x08).unwrap_or(0),
            low_bytes_data_offset: rd_u32(bytes, 0x0C).unwrap_or(0),
            mid_bytes_data_offset: rd_u32(bytes, 0x10).unwrap_or(0),
            high_bytes_data_offset: rd_u32(bytes, 0x14).unwrap_or(0),
            position_data_offset: rd_u32(bytes, 0x18).unwrap_or(0),
            attribute_data_offset: rd_u32(bytes, 0x1C).unwrap_or(0),
            num_vertex_refs: rd_u32(bytes, 0x20).unwrap_or(0),
            num_prev_ref_vertices_before_dwords_not_aligned: rd_u32(bytes, 0x24).unwrap_or(0),
            num_prev_new_vertices_before_dwords_not_aligned: rd_u32(bytes, 0x28).unwrap_or(0),
        })
    }
}

/// Unpacked `FPackedCluster` (`4 x uint4` = `64` bytes SOA in `PageDiskData`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PackedClusterHeader {
    pub num_verts: u32,
    pub position_offset: u32,
    pub num_tris: u32,
    pub index_offset: u32,
    pub color_min: [u8; 4],
    pub color_bits: [u8; 4],
    pub group_index: u32,
    pub pos_start: [i32; 3],
    pub bits_per_index: u32,
    pub pos_precision: i32,
    pub pos_bits: [u32; 3],
    pub normal_precision: u32,
    pub tangent_precision: u32,
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,
    pub lod_error: f32,
    pub edge_length: f32,
    pub flags: u32,
    pub attribute_offset: u32,
    pub bits_per_attribute: u32,
    pub num_uvs: u32,
    pub has_tangents: bool,
    pub use_strip_indices: bool,
    pub material_encoding: u32,
}

impl PackedClusterHeader {
    /// Unpacks one cluster from the 4 SOA `uint4` stripes (`[w0..w3]`, `[w4..w7]`, `[w8..w11]`, `[w12..w15]`).
    pub fn unpack_from_words(w: [u32; 16], default_pos_prec: i32, default_norm_prec: i32) -> Self {
        let num_verts = w[0] & 0x1FF;
        let position_offset = w[0] >> 9;
        let num_tris = w[1] & 0xFF;
        let index_offset = w[1] >> 8;

        let color_min = w[2].to_le_bytes();
        let color_bits = [
            (w[3] & 0xF) as u8,
            ((w[3] >> 4) & 0xF) as u8,
            ((w[3] >> 8) & 0xF) as u8,
            ((w[3] >> 12) & 0xF) as u8,
        ];
        let group_index = w[3] >> 16;

        let pos_start = [w[4] as i32, w[5] as i32, w[6] as i32];

        // Word 7: BitsPerIndex(3) | PosPrecEncoded(6) | PosBitsX(5) | PosBitsY(5) | PosBitsZ(5) | NormPrec(4) | TanPrec(4)
        let bits_per_index_raw = w[7] & 0x7;
        let bits_per_index = if bits_per_index_raw == 0 {
            8
        } else {
            bits_per_index_raw + 1
        };
        let pos_prec_raw = ((w[7] >> 3) & 0x3F) as i32;
        let pos_precision = if pos_prec_raw == 0 {
            default_pos_prec
        } else {
            pos_prec_raw + offsets::NANITE_MIN_POSITION_PRECISION - 1
        };
        let pos_bits = [(w[7] >> 9) & 0x1F, (w[7] >> 14) & 0x1F, (w[7] >> 19) & 0x1F];
        let norm_raw = (w[7] >> 24) & 0xF;
        let normal_precision = if norm_raw == 0 {
            default_norm_prec.clamp(0, offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS as i32) as u32
        } else {
            norm_raw.min(offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS)
        };
        let tangent_precision = ((w[7] >> 28) & 0xF).min(offsets::NANITE_MAX_TANGENT_QUANTIZATION_BITS);

        let bounds_center = [f32::from_bits(w[8]), f32::from_bits(w[9]), f32::from_bits(w[10])];
        let bounds_radius = f32::from_bits(w[11]);

        let lod_error = f16_to_f32((w[12] & 0xFFFF) as u16);
        let edge_length = f16_to_f32(((w[12] >> 16) & 0xFFFF) as u16);

        let flags = w[13] & 0xFFFF;
        let use_strip_indices = ((w[13] >> 16) & 1) != 0;
        let has_tangents = ((w[13] >> 17) & 1) != 0;
        let num_uvs = ((w[13] >> 18) & 0x7).min(offsets::NANITE_MAX_TEXCOORDS as u32);

        let bits_per_attribute = w[14] & 0x3FF;
        let attribute_offset = w[14] >> 10;

        let material_encoding = w[15];

        Self {
            num_verts,
            position_offset,
            num_tris,
            index_offset,
            color_min,
            color_bits,
            group_index,
            pos_start,
            bits_per_index,
            pos_precision,
            pos_bits,
            normal_precision,
            tangent_precision,
            bounds_center,
            bounds_radius,
            lod_error,
            edge_length,
            flags,
            attribute_offset,
            bits_per_attribute,
            num_uvs,
            has_tangents,
            use_strip_indices,
            material_encoding,
        }
    }
}

/// Per-cluster, per-channel UV dequantization range (`FUVRange`, `32` bytes in `DecodeInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UvRange {
    pub min: [i32; 2],
    pub gap_start: [u32; 2],
    pub gap_length: [u32; 2],
    pub precision: i32,
    pub num_bits: [u8; 2],
}

impl UvRange {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < offsets::FUV_RANGE_SIZE {
            return None;
        }
        let packed_bits = rd_u32(bytes, 0x1C)?;
        Some(Self {
            min: [rd_i32(bytes, 0x00)?, rd_i32(bytes, 0x04)?],
            gap_start: [rd_u32(bytes, 0x08)?, rd_u32(bytes, 0x0C)?],
            gap_length: [rd_u32(bytes, 0x10)?, rd_u32(bytes, 0x14)?],
            precision: rd_i32(bytes, 0x18)?,
            num_bits: [(packed_bits & 0xFF) as u8, ((packed_bits >> 8) & 0xFF) as u8],
        })
    }
}

/// Contiguous triangle range assigned to a single material slot inside a Nanite cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NaniteMaterialRange {
    pub tri_start: u32,
    pub tri_length: u32,
    pub material_slot: u32,
}
