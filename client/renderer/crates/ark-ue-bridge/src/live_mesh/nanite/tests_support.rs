//! Shared synthetic-fixture helpers for the Nanite decoder tests.

use super::{bitstream::*, format::*, hierarchy::*, meta::*};

/// Simple LSB-first bit writer for synthetic round-trip Nanite page tests.
pub(crate) struct BitWriter {
    pub(crate) bytes: Vec<u8>,
    pub(crate) bit_pos: usize,
}

impl BitWriter {
    pub(crate) fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit_pos: 0,
        }
    }

    pub(crate) fn write_bits(&mut self, val: u32, count: u32) {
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

    pub(crate) fn write_bit(&mut self, val: bool) {
        self.write_bits(u32::from(val), 1);
    }

    pub(crate) fn write_zigzag(&mut self, val: i32, count: u32) {
        self.write_bits(zigzag_encode(val), count);
    }

    pub(crate) fn finish_aligned4(mut self) -> Vec<u8> {
        while self.bytes.len() % 4 != 0 {
            self.bytes.push(0);
        }
        self.bytes
    }
}

/// Encodes a unit normal into UE5 octahedral `(oct_x, oct_y)` at `bits` precision.
pub(crate) fn encode_octahedral_normal(n: [f32; 3], bits: u32) -> (u32, u32) {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let mut u = n[0] / l1;
    let mut v = n[1] / l1;
    if n[2] < 0.0 {
        let old_u = u;
        let old_v = v;
        u = (1.0 - old_v.abs()) * if old_u >= 0.0 { 1.0 } else { -1.0 };
        v = (1.0 - old_u.abs()) * if old_v >= 0.0 { 1.0 } else { -1.0 };
    }
    let max_val = ((1u32 << bits) - 1) as f32;
    let qx = (((u * 0.5 + 0.5).clamp(0.0, 1.0)) * max_val).round() as u32;
    let qy = (((v * 0.5 + 0.5).clamp(0.0, 1.0)) * max_val).round() as u32;
    (qx, qy)
}

/// Convert f32 to IEEE 754 binary16 (round-to-nearest-even for normal positive test values).
pub(crate) fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    if exp == 0 {
        return sign;
    }
    let new_exp = exp - 127 + 15;
    if new_exp <= 0 {
        return sign;
    }
    if new_exp >= 31 {
        return sign | 0x7C00;
    }
    sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
}

pub(crate) struct SynthClusterSpec {
    pub(crate) pos_start: [i32; 3],
    pub(crate) pos_bits: [u32; 3],
    pub(crate) pos_precision: i32,
    pub(crate) q_positions: Vec<[u32; 3]>,
    pub(crate) normals: Vec<[f32; 3]>,
    pub(crate) normal_bits: u32,
    pub(crate) tangent_angles: Option<Vec<(u32, bool)>>,
    pub(crate) tangent_bits: u32,
    pub(crate) uv0_range: UvRange,
    pub(crate) q_uv0: Vec<[u32; 2]>,
    pub(crate) uv1_range: Option<UvRange>,
    pub(crate) q_uv1: Option<Vec<[u32; 2]>>,
    pub(crate) triangles: Vec<[u32; 3]>,
    pub(crate) use_strip: bool,
    pub(crate) bits_per_index: u32,
    pub(crate) lod_error: f32,
    pub(crate) edge_length: f32,
    pub(crate) flags: u32,
    pub(crate) material_encoding: u32,
    pub(crate) material_table_entries: Vec<u32>,
    /// Extra UV channels beyond UV0/UV1 (foliage wind-pivot UV2, lightmap/VT auxiliaries).
    pub(crate) extra_uv_channels: Vec<(UvRange, Vec<[u32; 2]>)>,
}

/// Builds a valid UE 5.8.3 binary Nanite page (with optional leading `FFixupChunk`)
/// matching our verified `FFixupChunk` + `FPageDiskHeader` + `FClusterDiskHeader[]` + SOA `FPackedCluster[]` layout.
pub(crate) fn build_synthetic_nanite_page(with_fixup: bool, specs: &[SynthClusterSpec]) -> Vec<u8> {
    let num_clusters = specs.len();
    let num_tex_coords = specs
        .iter()
        .map(|s| 1 + u32::from(s.uv1_range.is_some()) + s.extra_uv_channels.len() as u32)
        .max()
        .unwrap_or(1);

    let mut disk = Vec::new();
    // Reserve FPageDiskHeader (28B) + FClusterDiskHeader[] (44B * N) + FPackedCluster SOA (64B * N)
    let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
    let raw_float4_off = cluster_hdrs_off + num_clusters * offsets::FCLUSTER_DISK_HEADER_SIZE;
    let decode_info_off = raw_float4_off + num_clusters * offsets::FPACKED_CLUSTER_SIZE;
    let decode_info_len = num_clusters * (num_tex_coords as usize) * offsets::FUV_RANGE_SIZE;
    let strip_bitmask_off = decode_info_off + decode_info_len;
    let strip_bitmask_len = num_clusters * 16;
    let streams_start = strip_bitmask_off + strip_bitmask_len;

    disk.resize(streams_start, 0u8);

    // Write DecodeInfo (FUVRange entries)
    for (c, s) in specs.iter().enumerate() {
        let mut write_uv_range = |tc: usize, r: &UvRange| {
            let off = decode_info_off + (c * (num_tex_coords as usize) + tc) * offsets::FUV_RANGE_SIZE;
            disk[off..off + 4].copy_from_slice(&r.min[0].to_le_bytes());
            disk[off + 4..off + 8].copy_from_slice(&r.min[1].to_le_bytes());
            disk[off + 8..off + 12].copy_from_slice(&r.gap_start[0].to_le_bytes());
            disk[off + 12..off + 16].copy_from_slice(&r.gap_start[1].to_le_bytes());
            disk[off + 16..off + 20].copy_from_slice(&r.gap_length[0].to_le_bytes());
            disk[off + 20..off + 24].copy_from_slice(&r.gap_length[1].to_le_bytes());
            disk[off + 24..off + 28].copy_from_slice(&r.precision.to_le_bytes());
            let packed_bits = u32::from(r.num_bits[0]) | (u32::from(r.num_bits[1]) << 8);
            disk[off + 28..off + 32].copy_from_slice(&packed_bits.to_le_bytes());
        };
        write_uv_range(0, &s.uv0_range);
        if let Some(ref r1) = s.uv1_range {
            write_uv_range(1, r1);
        }
        for (ei, (er, _)) in s.extra_uv_channels.iter().enumerate() {
            write_uv_range(2 + ei, er);
        }
    }

    // Write cluster streams & patch ClusterDiskHeader + SOA FPackedCluster
    for (c, s) in specs.iter().enumerate() {
        // 1. Position stream
        let pos_off = disk.len() as u32;
        let mut pw = BitWriter::new();
        for q in &s.q_positions {
            pw.write_bits(q[0], s.pos_bits[0]);
            pw.write_bits(q[1], s.pos_bits[1]);
            pw.write_bits(q[2], s.pos_bits[2]);
        }
        disk.extend_from_slice(&pw.finish_aligned4());

        // 2. Index stream (+ strip bitmask if strip-encoded)
        let idx_off = disk.len() as u32;
        let mut iw = BitWriter::new();
        if s.use_strip {
            let mut sw = BitWriter::new();
            let mut prev = [0u32; 3];
            for (ti, tri) in s.triangles.iter().enumerate() {
                if ti > 0 && tri[0] == prev[1] && tri[1] == prev[2] {
                    // Strip continuation (is_start=0, is_left=0, is_prev=1)
                    sw.write_bit(false);
                    sw.write_bit(false);
                    sw.write_bit(true);
                    iw.write_zigzag(tri[2] as i32 - tri[1] as i32, s.bits_per_index);
                } else if ti > 0 && tri[0] == prev[0] && tri[1] == prev[2] {
                    // Strip left continuation (is_start=0, is_left=1, is_prev=0)
                    sw.write_bit(false);
                    sw.write_bit(true);
                    sw.write_bit(false);
                    iw.write_zigzag(tri[2] as i32 - tri[1] as i32, s.bits_per_index);
                } else {
                    // Start triangle
                    sw.write_bit(true);
                    sw.write_bit(false);
                    sw.write_bit(false);
                    iw.write_bits(tri[0], s.bits_per_index);
                    iw.write_zigzag(tri[1] as i32 - tri[0] as i32, s.bits_per_index);
                    iw.write_zigzag(tri[2] as i32 - tri[0] as i32, s.bits_per_index);
                }
                prev = *tri;
            }
            let sbytes = sw.finish_aligned4();
            let soff = strip_bitmask_off + c * 16;
            disk[soff..soff + sbytes.len().min(16)].copy_from_slice(&sbytes[..sbytes.len().min(16)]);
        } else {
            for tri in &s.triangles {
                iw.write_bits(tri[0], s.bits_per_index);
                iw.write_zigzag(tri[1] as i32 - tri[0] as i32, s.bits_per_index);
                iw.write_zigzag(tri[2] as i32 - tri[0] as i32, s.bits_per_index);
            }
        }
        disk.extend_from_slice(&iw.finish_aligned4());

        // 3. Attribute stream (octahedral normal + optional tangent + UV0 + optional UV1)
        let attr_off = disk.len() as u32;
        let mut aw = BitWriter::new();
        for vi in 0..s.q_positions.len() {
            if s.normal_bits > 0 {
                let (ox, oy) = encode_octahedral_normal(s.normals[vi], s.normal_bits);
                aw.write_bits(ox, s.normal_bits);
                aw.write_bits(oy, s.normal_bits);
            }
            if let Some(ref tangs) = s.tangent_angles {
                let (ang_q, neg) = tangs[vi];
                aw.write_bit(neg);
                aw.write_bits(ang_q, s.tangent_bits);
            }
            let q0 = s.q_uv0[vi];
            aw.write_bits(q0[0], u32::from(s.uv0_range.num_bits[0]));
            aw.write_bits(q0[1], u32::from(s.uv0_range.num_bits[1]));
            if let (Some(ref r1), Some(ref q1s)) = (&s.uv1_range, &s.q_uv1) {
                let q1 = q1s[vi];
                aw.write_bits(q1[0], u32::from(r1.num_bits[0]));
                aw.write_bits(q1[1], u32::from(r1.num_bits[1]));
            }
            for (er, eqs) in &s.extra_uv_channels {
                let q = eqs[vi];
                aw.write_bits(q[0], u32::from(er.num_bits[0]));
                aw.write_bits(q[1], u32::from(er.num_bits[1]));
            }
        }
        disk.extend_from_slice(&aw.finish_aligned4());

        // 4. Optional slow-path material table
        let mat_enc = if !s.material_table_entries.is_empty() {
            while disk.len() % 4 != 0 {
                disk.push(0);
            }
            let dword_off = (disk.len() / 4) as u32;
            for &entry in &s.material_table_entries {
                disk.extend_from_slice(&entry.to_le_bytes());
            }
            let len_m1 = (s.material_table_entries.len() as u32 - 1) & 0x3F;
            offsets::NANITE_MATERIAL_TABLE_SENTINEL | (len_m1 << 19) | (dword_off & 0x7FFFF)
        } else {
            s.material_encoding
        };

        // Write FClusterDiskHeader
        let ch_off = cluster_hdrs_off + c * offsets::FCLUSTER_DISK_HEADER_SIZE;
        disk[ch_off..ch_off + 4].copy_from_slice(&idx_off.to_le_bytes());
        disk[ch_off + 0x18..ch_off + 0x1C].copy_from_slice(&pos_off.to_le_bytes());
        disk[ch_off + 0x1C..ch_off + 0x20].copy_from_slice(&attr_off.to_le_bytes());

        // Write SOA FPackedCluster (4 stripes)
        let bits_idx_field = if s.bits_per_index >= 8 { 0 } else { s.bits_per_index - 1 };
        let pos_prec_field = (s.pos_precision - offsets::NANITE_MIN_POSITION_PRECISION + 1) as u32;
        let w7 = (bits_idx_field & 0x7)
            | ((pos_prec_field & 0x3F) << 3)
            | ((s.pos_bits[0] & 0x1F) << 9)
            | ((s.pos_bits[1] & 0x1F) << 14)
            | ((s.pos_bits[2] & 0x1F) << 19)
            | ((s.normal_precision_bits() & 0xF) << 24)
            | ((s.tangent_bits & 0xF) << 28);
        let w12 = u32::from(f32_to_f16(s.lod_error)) | (u32::from(f32_to_f16(s.edge_length)) << 16);
        let uv_count = 1 + u32::from(s.uv1_range.is_some()) + s.extra_uv_channels.len() as u32;
        let w13 = (s.flags & 0xFFFF)
            | (u32::from(s.use_strip) << 16)
            | (u32::from(s.tangent_angles.is_some()) << 17)
            | ((uv_count & 0x7) << 18);

        let words: [u32; 16] = [
            s.q_positions.len() as u32,
            s.triangles.len() as u32,
            0,
            (c as u32) << 16,
            s.pos_start[0] as u32,
            s.pos_start[1] as u32,
            s.pos_start[2] as u32,
            w7,
            0.0f32.to_bits(),
            0.0f32.to_bits(),
            0.0f32.to_bits(),
            100.0f32.to_bits(),
            w12,
            w13,
            0,
            mat_enc,
        ];
        for stripe in 0..4 {
            let base = raw_float4_off + (stripe * num_clusters + c) * 16;
            for lane in 0..4 {
                disk[base + lane * 4..base + lane * 4 + 4].copy_from_slice(&words[stripe * 4 + lane].to_le_bytes());
            }
        }
    }

    // Write FPageDiskHeader
    disk[0x00..0x04].copy_from_slice(&(num_clusters as u32).to_le_bytes());
    disk[0x04..0x08].copy_from_slice(&((num_clusters * 4) as u32).to_le_bytes());
    disk[0x08..0x0C].copy_from_slice(&num_tex_coords.to_le_bytes());
    disk[0x0C..0x10].copy_from_slice(&0u32.to_le_bytes());
    disk[0x10..0x14].copy_from_slice(&(decode_info_off as u32).to_le_bytes());
    disk[0x14..0x18].copy_from_slice(&(strip_bitmask_off as u32).to_le_bytes());
    disk[0x18..0x1C].copy_from_slice(&(streams_start as u32).to_le_bytes());

    if !with_fixup {
        return disk;
    }

    // Prepend verified 24-byte FFixupChunk header + 1 group fixup (16B) + 1 part fixup (12B)
    // Total fixup size = 24 + 16 + 12 = 52 bytes.
    let mut out = vec![0u8; 52];
    out[0x00..0x02].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
    out[0x02..0x04].copy_from_slice(&1u16.to_le_bytes()); // num_group_fixups
    out[0x04..0x06].copy_from_slice(&1u16.to_le_bytes()); // num_part_fixups
    out[0x06..0x08].copy_from_slice(&(num_clusters as u16).to_le_bytes());
    out.extend_from_slice(&disk);
    out
}

impl SynthClusterSpec {
    pub(crate) fn normal_precision_bits(&self) -> u32 {
        self.normal_bits
    }
}

// ---------------------------------------------------------------------------
// Stage 3H.3: voxel/curve root page must descend to streamable triangle leaf pages
// (live `BigPalm_SM`/`Kapok_SM`/`UmbrellaTree_SM` = `zero_output_tris:decoded_clusters=1`)
// ---------------------------------------------------------------------------

pub(crate) const S3H_BASE: u64 = 0x7FF3_0000;
pub(crate) const S3H_MESH: u64 = S3H_BASE;

pub(crate) fn s3h_make_cluster(tri_count: usize, lod_error: f32, flags: u32, x_offset: u32) -> SynthClusterSpec {
    let nverts = if tri_count == 0 { 3 } else { tri_count + 2 };
    let mut q_positions = Vec::with_capacity(nverts);
    let mut normals = Vec::with_capacity(nverts);
    let mut q_uv0 = Vec::with_capacity(nverts);
    for v in 0..nverts {
        q_positions.push([x_offset + (v as u32 % 16) * 2, (v as u32 / 16) * 2, (v as u32 % 2) * 2]);
        normals.push([0.0, 0.0, 1.0]);
        q_uv0.push([v as u32 % 8, v as u32 / 8]);
    }
    let triangles = (0..tri_count).map(|t| [0, (t + 1) as u32, (t + 2) as u32]).collect();
    SynthClusterSpec {
        pos_start: [0, 0, 0],
        pos_precision: 2,
        pos_bits: [8, 8, 8],
        q_positions,
        normal_bits: 6,
        normals,
        tangent_bits: 0,
        tangent_angles: None,
        uv0_range: UvRange {
            min: [0, 0],
            gap_start: [0, 0],
            gap_length: [0, 0],
            precision: 4,
            num_bits: [4, 4],
        },
        q_uv0,
        uv1_range: None,
        q_uv1: None,
        triangles,
        use_strip: false,
        bits_per_index: 7,
        lod_error,
        edge_length: 1.0,
        flags,
        material_encoding: 0,
        material_table_entries: Vec::new(),
        extra_uv_channels: Vec::new(),
    }
}

pub(crate) fn s3h_wrap_with_fixup(
    disk_page: &[u8],
    num_clusters: u16,
    group_fixups: &[(u32, u32, u16, u16, u16, u16)],
    part_fixups: &[(u16, u8, u8)],
    parent_fixups: &[(u16, u16, u16, u16, u16)],
    cluster_indices: &[u8],
) -> Vec<u8> {
    let mut out = vec![0u8; offsets::FFIXUP_CHUNK_HEADER_SIZE];
    out[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
    out[2..4].copy_from_slice(&(group_fixups.len() as u16).to_le_bytes());
    out[4..6].copy_from_slice(&(part_fixups.len() as u16).to_le_bytes());
    out[6..8].copy_from_slice(&num_clusters.to_le_bytes());
    out[12..16].copy_from_slice(&(parent_fixups.len() as u32).to_le_bytes());
    out[20..24].copy_from_slice(&(cluster_indices.len() as u32).to_le_bytes());
    for &(prk, flags, fpart, npart, fpar, npar) in group_fixups {
        out.extend_from_slice(&prk.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&fpart.to_le_bytes());
        out.extend_from_slice(&npart.to_le_bytes());
        out.extend_from_slice(&fpar.to_le_bytes());
        out.extend_from_slice(&npar.to_le_bytes());
    }
    for &(page_idx, start_cl, leaf_cnt) in part_fixups {
        out.extend_from_slice(&page_idx.to_le_bytes());
        out.push(start_cl);
        out.push(leaf_cnt);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
    }
    for &(page_idx, part_page_idx, part_idx, num_ci, first_ci) in parent_fixups {
        out.extend_from_slice(&page_idx.to_le_bytes());
        out.extend_from_slice(&part_page_idx.to_le_bytes());
        out.extend_from_slice(&part_idx.to_le_bytes());
        out.extend_from_slice(&num_ci.to_le_bytes());
        out.extend_from_slice(&first_ci.to_le_bytes());
    }
    out.extend_from_slice(cluster_indices);
    out.extend_from_slice(disk_page);
    out
}

pub(crate) fn s3h_set_cluster_group_indices(disk: &mut [u8], num_clusters: usize, group_size: usize) {
    let raw_f4_off = offsets::FPAGE_DISK_HEADER_SIZE + num_clusters * offsets::FCLUSTER_DISK_HEADER_SIZE;
    for c in 0..num_clusters {
        let gid = (c / group_size) as u32;
        let w3_off = raw_f4_off + c * 16 + 12;
        disk[w3_off..w3_off + 4].copy_from_slice(&(gid << 16).to_le_bytes());
    }
}

/// Lays out `UStaticMesh -> RenderData -> Nanite::FResources` in a flat buffer whose
/// `RootData` holds `root` (page 0) and whose streaming pages are supplied by the loader.
pub(crate) fn s3h_layout(root: &[u8], streaming_lens: &[usize]) -> Vec<u8> {
    const RENDER_DATA: u64 = S3H_BASE + 0x200;
    const NANITE_RES: u64 = S3H_BASE + 0x400;
    const PAGE_STATES: u64 = S3H_BASE + 0x600;
    const PAGE_DEPS_ARR: u64 = S3H_BASE + 0x700;
    const ROOT_DATA: u64 = S3H_BASE + 0x800;
    let total_pages = 1 + streaming_lens.len() as u32;
    let mut buf = vec![0u8; 0x10000];
    let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
        let off = (addr - S3H_BASE) as usize;
        b[off..off + data.len()].copy_from_slice(data);
    };
    write_at(
        &mut buf,
        S3H_MESH + offsets::USTATIC_MESH_RENDER_DATA,
        &RENDER_DATA.to_le_bytes(),
    );
    write_at(
        &mut buf,
        RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
        &NANITE_RES.to_le_bytes(),
    );
    write_at(&mut buf, ROOT_DATA, root);
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
        &ROOT_DATA.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
        &(root.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
        &(root.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &total_pages.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
        &total_pages.to_le_bytes(),
    );
    // PageDependencies all zero (every streaming page depends on page 0).
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES,
        &PAGE_DEPS_ARR.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 8,
        &total_pages.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 12,
        &total_pages.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
        &2i32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
        &0i32.to_le_bytes(),
    );
    let write_state = |b: &mut [u8], idx: u64, off: u32, bsz: u32, psz: u32, ds: u32, dn: u16| {
        let a = PAGE_STATES + idx * offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(b, a, &off.to_le_bytes());
        write_at(b, a + 4, &bsz.to_le_bytes());
        write_at(b, a + 8, &psz.to_le_bytes());
        write_at(b, a + 12, &ds.to_le_bytes());
        write_at(b, a + 16, &dn.to_le_bytes());
    };
    write_state(&mut buf, 0, 0, root.len() as u32, root.len() as u32, 0, 0);
    let mut cum = 0u32;
    for (i, &len) in streaming_lens.iter().enumerate() {
        write_state(&mut buf, (i + 1) as u64, cum, len as u32, len as u32, 0, 1);
        cum += len as u32;
    }
    buf
}

// ---------------------------------------------------------------------------
// Stage 3B.3: diagnosed fallbacks + gate/attribute tolerance regressions
// ---------------------------------------------------------------------------

pub(crate) fn stage3b3_meta(overrides: &[(&str, u64)]) -> NaniteResourcesMeta {
    let mut m = NaniteResourcesMeta {
        render_data_ptr: 0x10_0000,
        resources_ptr: 0x20_0000,
        root_data_ptr: 0x30_0000,
        root_data_len: 65_536,
        streamable_pages_ptr: 0x40_0000,
        streamable_pages_data_ptr: 0x50_0000,
        streamable_pages_size: 65_536,
        streamable_pages_flags: 0x4000_0000,
        hierarchy_nodes_ptr: 0,
        hierarchy_nodes_num: 0,
        hierarchy_root_offsets_ptr: 0,
        hierarchy_root_offsets_num: 0,
        page_streaming_states_ptr: 0x60_0000,
        page_streaming_states_num: 4,
        page_dependencies_ptr: 0,
        page_dependencies_num: 0,
        page_range_lookup_ptr: 0,
        page_range_lookup_num: 0,
        mesh_bounds: NaniteBounds {
            origin: [0.0; 3],
            box_extent: [100.0; 3],
            sphere_radius: 173.2,
        },
        num_root_pages: 1,
        position_precision: 2,
        normal_precision: 8,
        tangent_precision: 0,
        num_input_triangles: 12_000,
        num_clusters: 96,
        num_input_vertices: 8_000,
        num_input_meshes: 1,
        num_input_texcoords: 1,
        resource_flags: 0,
        voxel_materials_mask: 0,
        runtime_resource_id: 7,
        hierarchy_offset: 0,
        root_page_index: 0,
        num_resident_clusters: 32,
        persistent_hash: 0x1234_5678,
    };
    for &(k, v) in overrides.iter() {
        match k {
            "resources_ptr" => m.resources_ptr = v,
            "root_data_ptr" => m.root_data_ptr = v,
            "root_data_len" => m.root_data_len = v as u32,
            "streamable_pages_data_ptr" => m.streamable_pages_data_ptr = v,
            "streamable_pages_size" => m.streamable_pages_size = v,
            "streamable_pages_flags" => m.streamable_pages_flags = v as u32,
            "page_streaming_states_num" => m.page_streaming_states_num = v as u32,
            "num_root_pages" => m.num_root_pages = v as u32,
            "runtime_resource_id" => m.runtime_resource_id = v as u32,
            "num_resident_clusters" => m.num_resident_clusters = v as u32,
            "resource_flags" => m.resource_flags = v as u32,
            _ => panic!("unknown stage3b3_meta override {k}"),
        }
    }
    m
}
