use super::*;
use ark_ue_bridge::live_mesh::nanite::{offsets as noff, zigzag_encode, UvRange};

fn synthetic_grid_mesh(n: usize) -> MeshTriangles {
    let mut positions = Vec::with_capacity(n * n);
    let mut normals = Vec::with_capacity(n * n);
    let mut uvs = Vec::with_capacity(n * n);
    for iy in 0..n {
        for ix in 0..n {
            positions.push([ix as f32 * 10.0, iy as f32 * 10.0, 0.0]);
            normals.push([0.0, 0.0, 1.0]);
            uvs.push([ix as f32 / n as f32, iy as f32 / n as f32]);
        }
    }
    let mut indices = Vec::new();
    for iy in 0..n - 1 {
        for ix in 0..n - 1 {
            let a = (iy * n + ix) as u32;
            let b = a + 1;
            let c = a + n as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }
    let tris = (indices.len() / 3) as u32;
    MeshTriangles {
        positions,
        normals,
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; n * n],
        uvs,
        indices,
        sections: vec![MeshSection {
            material_index: 0,
            first_index: 0,
            num_triangles: tris,
        }],
        render_data_ptr: 0,
        lod_index: 0,
    }
}

fn f32_to_f16(v: f32) -> u16 {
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

/// Builds a minimal valid UE 5.8.3 Nanite page (with `FFixupChunk` header) for cache_mesh tests.
fn build_test_nanite_page(clusters: &[(Vec<[u32; 3]>, Vec<[u32; 3]>, u32, f32, u32)]) -> Vec<u8> {
    let n = clusters.len();
    let cluster_hdrs_off = noff::FPAGE_DISK_HEADER_SIZE;
    let raw_f4_off = cluster_hdrs_off + n * noff::FCLUSTER_DISK_HEADER_SIZE;
    let decode_info_off = raw_f4_off + n * noff::FPACKED_CLUSTER_SIZE;
    let decode_info_len = n * noff::FUV_RANGE_SIZE;
    let strip_off = decode_info_off + decode_info_len;
    let streams_start = strip_off + n * 16;

    let mut disk = vec![0u8; streams_start];
    let uv_r = UvRange {
        min: [0, 0],
        gap_start: [999, 999],
        gap_length: [0, 0],
        precision: 8,
        num_bits: [8, 8],
    };
    for c in 0..n {
        let off = decode_info_off + c * noff::FUV_RANGE_SIZE;
        disk[off + 8..off + 12].copy_from_slice(&uv_r.gap_start[0].to_le_bytes());
        disk[off + 12..off + 16].copy_from_slice(&uv_r.gap_start[1].to_le_bytes());
        disk[off + 24..off + 28].copy_from_slice(&uv_r.precision.to_le_bytes());
        let pb = u32::from(uv_r.num_bits[0]) | (u32::from(uv_r.num_bits[1]) << 8);
        disk[off + 28..off + 32].copy_from_slice(&pb.to_le_bytes());
    }

    for (c, (qpos, tris, mat_enc, lod_err, flags)) in clusters.iter().enumerate() {
        let pos_off = disk.len() as u32;
        let mut pw = TestBitWriter::new();
        for q in qpos {
            pw.write_bits(q[0], 8);
            pw.write_bits(q[1], 8);
            pw.write_bits(q[2], 8);
        }
        disk.extend_from_slice(&pw.finish_aligned4());

        let idx_off = disk.len() as u32;
        let mut iw = TestBitWriter::new();
        for t in tris {
            iw.write_bits(t[0], 5);
            iw.write_zigzag(t[1] as i32 - t[0] as i32, 5);
            iw.write_zigzag(t[2] as i32 - t[0] as i32, 5);
        }
        disk.extend_from_slice(&iw.finish_aligned4());

        let attr_off = disk.len() as u32;
        let mut aw = TestBitWriter::new();
        for _ in 0..qpos.len() {
            aw.write_bits(128, 8);
            aw.write_bits(128, 8);
        }
        disk.extend_from_slice(&aw.finish_aligned4());

        let ch = cluster_hdrs_off + c * noff::FCLUSTER_DISK_HEADER_SIZE;
        disk[ch..ch + 4].copy_from_slice(&idx_off.to_le_bytes());
        disk[ch + 0x18..ch + 0x1C].copy_from_slice(&pos_off.to_le_bytes());
        disk[ch + 0x1C..ch + 0x20].copy_from_slice(&attr_off.to_le_bytes());

        let pos_prec_field = (2 - noff::NANITE_MIN_POSITION_PRECISION + 1) as u32;
        let w7 = (4 & 0x7) | ((pos_prec_field & 0x3F) << 3) | (8 << 9) | (8 << 14) | (8 << 19);
        let w12 = u32::from(f32_to_f16(*lod_err)) | (u32::from(f32_to_f16(1.0)) << 16);
        let w13 = (*flags & 0xFFFF) | (1 << 18);
        let words: [u32; 16] = [
            qpos.len() as u32,
            tris.len() as u32,
            0,
            (c as u32) << 16,
            0,
            0,
            0,
            w7,
            0,
            0,
            0,
            100.0f32.to_bits(),
            w12,
            w13,
            0,
            *mat_enc,
        ];
        for stripe in 0..4 {
            let base = raw_f4_off + (stripe * n + c) * 16;
            for lane in 0..4 {
                disk[base + lane * 4..base + lane * 4 + 4].copy_from_slice(&words[stripe * 4 + lane].to_le_bytes());
            }
        }
    }

    disk[0..4].copy_from_slice(&(n as u32).to_le_bytes());
    disk[4..8].copy_from_slice(&((n * 4) as u32).to_le_bytes());
    disk[8..12].copy_from_slice(&1u32.to_le_bytes());
    disk[16..20].copy_from_slice(&(decode_info_off as u32).to_le_bytes());
    disk[20..24].copy_from_slice(&(strip_off as u32).to_le_bytes());
    disk[24..28].copy_from_slice(&(streams_start as u32).to_le_bytes());

    let mut out = vec![0u8; 24];
    out[0..2].copy_from_slice(&noff::NANITE_FIXUP_MAGIC.to_le_bytes());
    out[6..8].copy_from_slice(&(n as u16).to_le_bytes());
    out.extend_from_slice(&disk);
    out
}

/// Writes a minimal 1-triangle classic fallback `FStaticMeshLODResources` into `buf` at `lod_addr`.
fn write_fallback_lod(
    buf: &mut [u8],
    base: u64,
    render_data: u64,
    lod_slot_arr: u64,
    lod: u64,
    pos_storage: u64,
    pos_data: u64,
    idx_data: u64,
) {
    let mut write = |addr: u64, data: &[u8]| {
        let off = (addr - base) as usize;
        buf[off..off + data.len()].copy_from_slice(data);
    };
    // FStaticMeshRenderData::LODResources TArray at +0x00 (1 LOD)
    write(render_data, &lod_slot_arr.to_le_bytes());
    write(render_data + 8, &1i32.to_le_bytes());
    write(render_data + 12, &1i32.to_le_bytes());
    write(lod_slot_arr, &lod.to_le_bytes());

    // 3 vertices (1 fallback triangle)
    let verts: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]];
    for (i, v) in verts.iter().enumerate() {
        for k in 0..3 {
            write(pos_data + (i * 12 + k * 4) as u64, &v[k].to_le_bytes());
        }
    }
    let idxs: [u16; 3] = [0, 1, 2];
    for (i, &ix) in idxs.iter().enumerate() {
        write(idx_data + (i * 2) as u64, &ix.to_le_bytes());
    }

    // TStaticMeshVertexData storage (+0x10 = data ptr, +0x18 = count)
    write(pos_storage + 0x10, &pos_data.to_le_bytes());
    write(pos_storage + 0x18, &3i32.to_le_bytes());

    // FStaticMeshLODResources fields
    write(lod + 0x178, &pos_storage.to_le_bytes());
    write(lod + 0x180, &pos_data.to_le_bytes());
    write(lod + 0x188, &12i32.to_le_bytes());
    write(lod + 0x18C, &3i32.to_le_bytes());
    write(lod + 0x1F8, &idx_data.to_le_bytes());
    write(lod + 0x200, &6i32.to_le_bytes());
    write(lod + 0x214, &[0u8]); // 16-bit indices
}

/// Stage 3B/3C.3: a 15,374-tri rock must select near at 10 m AND at 45 m (the
/// `UltimateRock_06` proof cliff that turned blocky under the old 25 m switch),
/// mid (~20%) at 55 m, far (~4%) at 120 m.
#[test]
fn distance_lod_tiers_select_near_mid_far_for_high_tri_rock() {
    let tris = 15_374usize;
    let sq = |m: f32| (m * 100.0) * (m * 100.0);
    assert_eq!(lod_tier_for_dist_sq(sq(10.0), tris, true, true), LodTier::Near);
    assert_eq!(
        lod_tier_for_dist_sq(sq(45.0), tris, true, true),
        LodTier::Near,
        "Stage 3C.3: close cliff at 45 m must stay full-detail near (was blocky at 25 m switch)"
    );
    assert_eq!(lod_tier_for_dist_sq(sq(54.0), tris, true, true), LodTier::Near);
    assert_eq!(lod_tier_for_dist_sq(sq(55.0), tris, true, true), LodTier::Mid);
    assert_eq!(lod_tier_for_dist_sq(sq(100.0), tris, true, true), LodTier::Mid);
    assert_eq!(lod_tier_for_dist_sq(sq(119.0), tris, true, true), LodTier::Mid);
    assert_eq!(lod_tier_for_dist_sq(sq(120.0), tris, true, true), LodTier::Far);
    assert_eq!(lod_tier_for_dist_sq(sq(200.0), tris, true, true), LodTier::Far);
    assert_eq!(MID_LOD_DIST_CM, 5_500.0);
    assert_eq!(FAR_LOD_DIST_CM, 12_000.0);
    // Stage U4.1: far-only high-tri meshes switch near -> far at 55 m (not 95 m).
    assert_eq!(lod_tier_for_dist_sq(sq(40.0), tris, false, true), LodTier::Near);
    assert_eq!(lod_tier_for_dist_sq(sq(54.0), tris, false, true), LodTier::Near);
    assert_eq!(lod_tier_for_dist_sq(sq(55.0), tris, false, true), LodTier::Far);
    assert_eq!(lod_tier_for_dist_sq(sq(100.0), tris, false, true), LodTier::Far);
    // Mid-only high-tri meshes use mid beyond 55 m at every farther distance.
    assert_eq!(lod_tier_for_dist_sq(sq(100.0), tris, true, false), LodTier::Mid);
    // Low-tri meshes never engage mid tiers.
    assert_eq!(lod_tier_for_dist_sq(sq(40.0), 800, true, true), LodTier::Near);
    assert_eq!(lod_tier_for_dist_sq(sq(100.0), 800, true, true), LodTier::Far);
    // Low-tri far-only meshes keep the legacy 95 m threshold (Stage U4.1 is high-tri only).
    assert_eq!(lod_tier_for_dist_sq(sq(60.0), 800, false, true), LodTier::Near);
}

/// Stage 3B: synthesized distance LODs for a high-tri rock land in the target
/// triangle bands (mid <= 25%, far <= 8% of near) with valid sections/tangents.
#[test]
fn synthesize_distance_lods_for_rock_meet_triangle_bands() {
    let near = synthetic_grid_mesh(60);
    let near_tris = near.indices.len() / 3;
    assert!(near_tris > HIGH_TRI_LOD_MIN_TRIS);
    let (mid, far) = synthesize_distance_lods("SM_UltimateRock_06", &near, None);
    let mid = mid.expect("high-tri rock must synthesize a mid tier");
    let far = far.expect("high-tri rock must synthesize a far tier");
    let mid_tris = mid.indices.len() / 3;
    let far_tris = far.indices.len() / 3;
    assert!(
        mid_tris > 0 && (mid_tris as f32) <= (near_tris as f32) * 0.25,
        "mid tris {mid_tris} must be <= 25% of near {near_tris}"
    );
    assert!(
        far_tris > 0 && (far_tris as f32) <= (near_tris as f32) * 0.08,
        "far tris {far_tris} must be <= 8% of near {near_tris}"
    );
    assert!(far_tris < mid_tris, "far tier must be strictly smaller than mid");
    assert!(!mid.sections.is_empty() && !far.sections.is_empty());
    assert_eq!(mid.tangents.len(), mid.positions.len());
    assert_eq!(far.tangents.len(), far.positions.len());
    // Effective drawn-triangle reduction at 100 m vs near.
    let reduction_pct = 100.0 * (1.0 - far_tris as f32 / near_tris as f32);
    assert!(reduction_pct >= 92.0, "far reduction {reduction_pct}%");
    // Thin foliage is never synthesized.
    let (m2, f2) = synthesize_distance_lods("SM_PalmTree_Fronds", &near, None);
    assert!(m2.is_none() && f2.is_none(), "foliage must keep its single LOD");
    // Low-tri meshes are untouched.
    let small = synthetic_grid_mesh(10);
    let (m3, f3) = synthesize_distance_lods("SM_UltimateRock_06", &small, None);
    assert!(m3.is_none() && f3.is_none());
}
use ark_ue_bridge::{SliceMemory, TransformPod};

struct TestBitWriter {
    bytes: Vec<u8>,
    bit_pos: usize,
}

impl TestBitWriter {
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

    fn write_zigzag(&mut self, val: i32, count: u32) {
        self.write_bits(zigzag_encode(val), count);
    }

    fn finish_aligned4(mut self) -> Vec<u8> {
        while self.bytes.len() % 4 != 0 {
            self.bytes.push(0);
        }
        self.bytes
    }
}

#[test]
fn nanite_over_fallback_selection_preserves_material_slots_and_respects_opt_out() {
    const BASE: u64 = 0x50_0000;
    const MESH: u64 = BASE;
    const RENDER_DATA: u64 = BASE + 0x200;
    const LOD_ARR: u64 = BASE + 0x280;
    const LOD0: u64 = BASE + 0x300;
    const POS_STOR: u64 = BASE + 0x600;
    const POS_DATA: u64 = BASE + 0x640;
    const IDX_DATA: u64 = BASE + 0x6A0;
    const NANITE_RES: u64 = BASE + 0x800;
    const PAGE_STATES: u64 = BASE + 0xA00;
    const ROOT_DATA: u64 = BASE + 0xC00;

    let mut buf = vec![0u8; 0x4000];
    write_fallback_lod(&mut buf, BASE, RENDER_DATA, LOD_ARR, LOD0, POS_STOR, POS_DATA, IDX_DATA);
    let mut write = |addr: u64, data: &[u8]| {
        let off = (addr - BASE) as usize;
        buf[off..off + data.len()].copy_from_slice(data);
    };

    write(MESH + noff::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
    write(
        RENDER_DATA + noff::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
        &NANITE_RES.to_le_bytes(),
    );

    // Multi-material Nanite palm tree (4 fine leaf tris across slot 0 bark + slot 1 fronds,
    // plus 2 coarse tris at lod_error=2.5 for far LOD).
    let mat_bark_and_fronds = (1u32 << 6) | (2u32 << 18) | (2u32 << 25);
    let page = build_test_nanite_page(&[
        (
            vec![
                [0, 0, 0],
                [20, 0, 0],
                [40, 0, 0],
                [0, 20, 20],
                [20, 20, 40],
                [0, 40, 60],
            ],
            vec![[0, 1, 3], [1, 4, 3], [1, 2, 4], [3, 4, 5]],
            mat_bark_and_fronds,
            0.0,
            noff::NANITE_CLUSTER_FLAG_FULL_LEAF,
        ),
        (
            vec![[0, 0, 0], [40, 0, 0], [20, 20, 40], [0, 40, 60]],
            vec![[0, 1, 2], [0, 2, 3]],
            0,
            2.5,
            0,
        ),
    ]);
    let page_len = page.len() as u32;
    write(ROOT_DATA, &page);
    write(NANITE_RES + noff::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
    write(NANITE_RES + noff::FRESOURCES_ROOT_DATA + 8, &page_len.to_le_bytes());
    write(NANITE_RES + noff::FRESOURCES_ROOT_DATA + 12, &page_len.to_le_bytes());
    write(
        NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write(
        NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &1u32.to_le_bytes(),
    );
    write(
        NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 12,
        &1u32.to_le_bytes(),
    );
    write(PAGE_STATES, &0u32.to_le_bytes());
    write(PAGE_STATES + 4, &page_len.to_le_bytes());
    write(PAGE_STATES + 8, &(page_len - 24).to_le_bytes());
    write(NANITE_RES + noff::FRESOURCES_NUM_ROOT_PAGES, &1u32.to_le_bytes());
    write(NANITE_RES + noff::FRESOURCES_POSITION_PRECISION, &2i32.to_le_bytes());
    write(NANITE_RES + noff::FRESOURCES_NORMAL_PRECISION, &0i32.to_le_bytes());

    let mem = SliceMemory::new(BASE, &buf);
    let counters = NaniteDecodeCounters::default();

    // 1. Default mode prefers richer 4-tri Nanite mesh over 1-tri fallback LOD and preserves both material slots!
    let res = resolve_static_mesh_lods(
        &mem,
        0,
        MESH,
        "SM_PalmTree_01",
        NaniteDecodeMode::PreferRicher,
        &counters,
    )
    .unwrap();
    assert!(res.used_nanite);
    assert_eq!(res.near_mesh.indices.len() / 3, 4);
    assert_eq!(res.near_mesh.sections.len(), 2);
    assert_eq!(res.near_mesh.sections[0].material_index, 0);
    assert_eq!(res.near_mesh.sections[0].num_triangles, 2);
    assert_eq!(res.near_mesh.sections[1].material_index, 1);
    assert_eq!(res.near_mesh.sections[1].num_triangles, 2);
    // Coarser 2-tri Nanite LOD (2/4 = 50% >= 25%) accepted cleanly as far_mesh!
    assert_eq!(res.far_mesh.as_ref().unwrap().indices.len() / 3, 2);
    let snap = counters.snapshot();
    assert_eq!(snap.nanite_meshes_decoded, 1);
    assert_eq!(snap.nanite_clusters_decoded, 1);
    assert_eq!(snap.nanite_tris_decoded, 4);
    assert_eq!(snap.nanite_fallback_count, 0);

    // 2. ASA_NANITE_DECODE=0 opt-out falls back cleanly to 1-tri LODResources and increments fallback counter.
    let opt_out =
        resolve_static_mesh_lods(&mem, 0, MESH, "SM_PalmTree_01", NaniteDecodeMode::Disabled, &counters).unwrap();
    assert!(!opt_out.used_nanite);
    assert_eq!(opt_out.near_mesh.indices.len() / 3, 1);
    assert_eq!(counters.snapshot().nanite_fallback_count, 1);
}

#[test]
fn iostore_nanite_leaf_fallback_upgrades_coarse_root_and_evicted_root_before_lod0() {
    use ark_ue_bridge::live_mesh::iostore_bulk::{
        format as iofmt, CompressedBlockEntry, IoChunkId, IoChunkType, OffsetAndLength,
    };

    const BASE: u64 = 0x60_0000;
    const MESH: u64 = BASE;
    const RENDER_DATA: u64 = BASE + 0x200;
    const LOD_ARR: u64 = BASE + 0x280;
    const LOD0: u64 = BASE + 0x300;
    const POS_STOR: u64 = BASE + 0x600;
    const POS_DATA: u64 = BASE + 0x640;
    const IDX_DATA: u64 = BASE + 0x6A0;
    const NANITE_RES: u64 = BASE + 0x800;
    const PAGE_STATES: u64 = BASE + 0xA00;
    const ROOT_DATA: u64 = BASE + 0xC00;

    // Coarse root page (2 tris, ROOT_LEAF only) vs full leaf page stored in IoStore (4 tris, FULL_LEAF).
    let root_page = build_test_nanite_page(&[(
        vec![[0, 0, 0], [40, 0, 0], [20, 20, 40], [0, 40, 60]],
        vec![[0, 1, 2], [0, 2, 3]],
        0,
        2.5,
        noff::NANITE_CLUSTER_FLAG_ROOT_LEAF,
    )]);
    let leaf_page = build_test_nanite_page(&[(
        vec![
            [0, 0, 0],
            [20, 0, 0],
            [40, 0, 0],
            [0, 20, 20],
            [20, 20, 40],
            [0, 40, 60],
        ],
        vec![[0, 1, 3], [1, 4, 3], [1, 2, 4], [3, 4, 5]],
        0,
        0.0,
        noff::NANITE_CLUSTER_FLAG_FULL_LEAF,
    )]);

    // Pack the streamable leaf page into an in-memory UE 5.8.3 .utoc/.ucas container!
    let chunk_id = IoChunkId::new(0xDEAD_BEEF_CAFE_0001, 0, IoChunkType::BulkData);
    let leaf_bulk_offset: u32 = 128;
    let mut chunk_payload = vec![0u8; leaf_bulk_offset as usize];
    chunk_payload.extend_from_slice(&leaf_page);
    let blk = CompressedBlockEntry {
        offset: 0,
        compressed_size: chunk_payload.len() as u32,
        uncompressed_size: chunk_payload.len() as u32,
        compression_method_index: 0,
    };
    let mut utoc = vec![0u8; iofmt::UTOC_HEADER_SIZE];
    utoc[0..16].copy_from_slice(&iofmt::UTOC_MAGIC);
    utoc[0x10] = iofmt::UTOC_VERSION_V8;
    utoc[0x14..0x18].copy_from_slice(&(iofmt::UTOC_HEADER_SIZE as u32).to_le_bytes());
    utoc[0x18..0x1C].copy_from_slice(&1u32.to_le_bytes());
    utoc[0x1C..0x20].copy_from_slice(&1u32.to_le_bytes());
    utoc[0x20..0x24].copy_from_slice(&(iofmt::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
    utoc[0x28..0x2C].copy_from_slice(&(iofmt::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
    utoc[0x2C..0x30].copy_from_slice(&iofmt::DEFAULT_COMPRESSION_BLOCK_SIZE.to_le_bytes());
    utoc[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
    utoc[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());
    utoc.extend_from_slice(&chunk_id.raw);
    utoc.extend_from_slice(
        &OffsetAndLength {
            offset: 0,
            length: chunk_payload.len() as u64,
        }
        .encode(),
    );
    utoc.extend_from_slice(&blk.encode());

    let mut iostore = IoStoreBulkReader::default();
    iostore
        .mount_memory_container("rock_leaf_test", &utoc, chunk_payload.clone())
        .expect("mount synthetic rock container");

    // Build UltimateRock_06 in memory with coarse RootData in RAM and StreamablePages Data==0 (GPU-only)!
    let mut buf = vec![0u8; 0x5000];
    write_fallback_lod(&mut buf, BASE, RENDER_DATA, LOD_ARR, LOD0, POS_STOR, POS_DATA, IDX_DATA);
    let write = |b: &mut [u8], addr: u64, data: &[u8]| {
        let off = (addr - BASE) as usize;
        b[off..off + data.len()].copy_from_slice(data);
    };
    write(
        &mut buf,
        MESH + noff::USTATIC_MESH_RENDER_DATA,
        &RENDER_DATA.to_le_bytes(),
    );
    write(
        &mut buf,
        RENDER_DATA + noff::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
        &NANITE_RES.to_le_bytes(),
    );

    let root_len = root_page.len() as u32;
    let leaf_len = leaf_page.len() as u32;
    write(&mut buf, ROOT_DATA, &root_page);
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_ROOT_DATA,
        &ROOT_DATA.to_le_bytes(),
    );
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_ROOT_DATA + 8,
        &root_len.to_le_bytes(),
    );
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_ROOT_DATA + 12,
        &root_len.to_le_bytes(),
    );

    // StreamablePages FByteBulkData (+0x10): Data == 0 (evicted), BulkDataSize, BulkDataOffset = 0, ChunkId
    let sb_addr = NANITE_RES + noff::FRESOURCES_STREAMABLE_PAGES;
    write(
        &mut buf,
        sb_addr + noff::FBULKDATA_SIZE_5B,
        &(chunk_payload.len() as u64).to_le_bytes()[..5],
    );
    write(&mut buf, sb_addr + noff::FBULKDATA_OFFSET_5B, &0u64.to_le_bytes()[..5]);
    write(
        &mut buf,
        sb_addr + noff::FBULKDATA_FLAGS,
        &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
    );
    write(&mut buf, sb_addr + iofmt::FBULKDATA_CHUNK_ID, &chunk_id.raw);

    // PageStreamingStates: [0] = root page, [1] = streaming leaf page in IoStore
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &2u32.to_le_bytes(),
    );
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_PAGE_STREAMING_STATES + 12,
        &2u32.to_le_bytes(),
    );
    write(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
    write(&mut buf, PAGE_STATES + 4, &root_len.to_le_bytes());
    write(&mut buf, PAGE_STATES + 8, &(root_len - 24).to_le_bytes());
    let st1 = PAGE_STATES + noff::FPAGE_STREAMING_STATE_STRIDE as u64;
    write(&mut buf, st1, &leaf_bulk_offset.to_le_bytes());
    write(&mut buf, st1 + 4, &leaf_len.to_le_bytes());
    write(&mut buf, st1 + 8, &(leaf_len - 24).to_le_bytes());

    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_NUM_ROOT_PAGES,
        &1u32.to_le_bytes(),
    );
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_POSITION_PRECISION,
        &2i32.to_le_bytes(),
    );
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_NORMAL_PRECISION,
        &0i32.to_le_bytes(),
    );

    // Case 1: Coarse root in RAM (2 tris) + StreamablePages evicted -> IoStore upgrades to 4-tri leaf!
    let mem1 = SliceMemory::new(BASE, &buf);
    let counters = NaniteDecodeCounters::default();
    let res1 = resolve_static_mesh_lods_with_iostore(
        &mem1,
        0,
        MESH,
        "UltimateRock_06",
        NaniteDecodeMode::PreferRicher,
        &counters,
        &mut iostore,
    )
    .expect("resolve UltimateRock_06 with IoStore leaf upgrade");
    assert!(res1.used_nanite);
    assert_eq!(res1.near_mesh.indices.len() / 3, 4);
    let snap1 = counters.snapshot();
    assert_eq!(snap1.nanite_meshes_decoded, 1);
    assert_eq!(snap1.nanite_streamable_pages_decoded, 1);
    assert_eq!(snap1.nanite_fallback_count, 0);

    // Case 2: CPU RootData ALSO evicted (Data==0, Num==0) so RAM-only returns None ->
    // IoStore decodes full 4-tri leaf cluster before ever dropping to 1-tri LODResources!
    write(&mut buf, NANITE_RES + noff::FRESOURCES_ROOT_DATA, &0u64.to_le_bytes());
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_ROOT_DATA + 8,
        &0u32.to_le_bytes(),
    );
    write(
        &mut buf,
        NANITE_RES + noff::FRESOURCES_ROOT_DATA + 12,
        &0u32.to_le_bytes(),
    );
    let mem2 = SliceMemory::new(BASE, &buf);
    let res2 = resolve_static_mesh_lods_with_iostore(
        &mem2,
        0,
        MESH,
        "UltimateRock_04",
        NaniteDecodeMode::PreferRicher,
        &counters,
        &mut iostore,
    )
    .expect("resolve UltimateRock_04 with evicted RootData via IoStore");
    assert!(res2.used_nanite);
    assert_eq!(res2.near_mesh.indices.len() / 3, 4);
    let snap2 = counters.snapshot();
    assert_eq!(snap2.nanite_meshes_decoded, 2);
    assert_eq!(snap2.nanite_streamable_pages_decoded, 2);
    assert_eq!(snap2.nanite_fallback_count, 0);
}

#[test]
fn avoids_destructive_far_lod_on_palms_cliffs_and_nanite_meshes() {
    assert!(should_avoid_destructive_far_lod("SM_PalmTree_Tall", false, 35_000));
    assert!(should_avoid_destructive_far_lod("SM_Beach_Cliff_A", false, 40_000));
    assert!(should_avoid_destructive_far_lod("SM_Boulder_Large", false, 25_000));
    assert!(should_avoid_destructive_far_lod("SM_GenericProp", true, 50_000));
    assert!(should_avoid_destructive_far_lod("SM_GenericProp", false, 8_000));
    assert!(!should_avoid_destructive_far_lod("SM_MetalWall_Giant", false, 30_000));
}

#[test]
fn extract_landscape_weightmap_and_clutter_generates_beach_pebbles_fallback() {
    let mut positions = Vec::with_capacity(25);
    let mut normals = Vec::with_capacity(25);
    let mut uvs = Vec::with_capacity(25);
    for y in 0..5 {
        for x in 0..5 {
            positions.push([x as f32 * 500.0, y as f32 * 500.0, 200.0]);
            normals.push([0.0, 0.0, 1.0]);
            uvs.push([x as f32 / 4.0, y as f32 / 4.0]);
        }
    }
    let lmesh = LandscapeMeshData {
        positions,
        normals,
        uvs,
        indices: vec![0, 1, 5, 1, 6, 5],
        min_local: [0.0, 0.0, 200.0],
        max_local: [2000.0, 2000.0, 200.0],
    };
    let tile = LandscapeTilePod {
        component_ptr: 0x10_0000,
        heightmap_texture_ptr: 0,
        transform: TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [0.0, 0.0, 0.0],
            scale_xyz: [1.0, 1.0, 1.0],
        },
        weightmap_scale_bias: [1.0, 1.0, 0.0, 0.0],
        heightmap_scale_bias: [1.0, 1.0, 0.0, 0.0],
        section_base_x: 0,
        section_base_y: 0,
        component_size_quads: 4,
        subsection_size_quads: 4,
        num_subsections: 1,
        _pad0: 1,
    };
    let empty_mem = SliceMemory::new(0x1000, &[0u8; 64]);
    let res = extract_landscape_weightmap_and_clutter(&empty_mem, 0, &tile, &lmesh, 0.0)
        .expect("fallback elevation/slope weightmap + clutter");
    assert!(res.weightmap.used_fallback_weights);
    let clutter = res.clutter.expect("clutter batch generated on dry sand beach");
    assert!(
        !clutter.instances.is_empty(),
        "flat 200 cm dry-sand beach tile must generate deterministic beach clutter"
    );
}

#[test]
fn pack_vertices_and_parity_audit_record_real_tangents_with_zero_e008_missing_tangents() {
    use crate::live::cache_tex::CachedMaterialInfo;
    use ark_material_bridge::OrmChannelSwizzle;
    use ark_render_lint::rules::lint_audit;
    use ark_ue_bridge::live_mesh::material_vt::{OrmChannelLayout, ShadingModelKind};
    use ark_ue_bridge::live_mesh::BlendModeKind;
    use ark_ue_bridge::StaticMeshInstancePod;

    let mesh = MeshTriangles {
        positions: vec![[0.0, 0.0, 10.0], [0.0, 10.0, 10.0], [0.0, 0.0, 0.0]],
        normals: vec![[-1.0, 0.0, 0.0]; 3],
        tangents: vec![[0.0, 1.0, 0.0, 1.0]; 3],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        indices: vec![0, 1, 2],
        sections: vec![MeshSection {
            material_index: 0,
            first_index: 0,
            num_triangles: 1,
        }],
        render_data_ptr: 0x1000,
        lod_index: 0,
    };
    let packed = pack_vertices(&mesh);
    assert_eq!(packed.len(), 3);
    assert_eq!(std::mem::size_of::<LiveVertex>(), 48);
    assert_eq!(std::mem::size_of::<LiveSkinnedVertex>(), 80);
    for v in &packed {
        assert_eq!(v.tangent, [0.0, 1.0, 0.0, 1.0]);
    }

    let meta = build_mesh_meta(&mesh, None, "SM_NormalMapped_Rock".into(), vec![0x9000]);
    assert!(meta.has_tangents, "CachedMeshMeta must record has_tangents = true");

    // Verify ark-render-lint sees has_tangents == true and emits ZERO E008 missing_vertex_tangents!
    let mut state = LiveState::new(1280, 720, false, Default::default());
    state.static_meshes.insert(0x8000, Some(meta));
    state.materials.insert(
        0x9000,
        CachedMaterialInfo {
            blend_mode: BlendModeKind::Opaque,
            two_sided: false,
            opacity_mask_clip: 0.333,
            base_color: Some([0.5, 0.4, 0.3, 1.0]),
            albedo_texture_ptr: 0xA000,
            has_gpu_texture: true,
            skip_material: false,
            is_foliage: false,
            is_obelisk: false,
            shading_model: ShadingModelKind::DefaultLit,
            normal_texture_ptr: 0xA001,
            normal_vt_layer: None,
            orm_texture_ptr: 0xA002,
            orm_vt_layer: None,
            orm_layout: OrmChannelLayout::Orm,
            emissive_texture_ptr: 0,
            subsurface_texture_ptr: 0,
            has_normal_texture: true,
            has_orm_texture: true,
            has_emissive_texture: false,
            albedo_dims: [128, 128],
            albedo_is_vt: false,
            color_tint: None,
            foliage_tint: None,
            subsurface_color: None,
            emissive_color: None,
            roughness: 0.75,
            metallic: 0.0,
            ao: 1.0,
            subsurface: 0.0,
            emissive_intensity: 0.0,
            normal_strength: 1.0,
            universal_slot: 1,
            universal_flags: 0,
            orm_swizzle: OrmChannelSwizzle::default(),
            gpu_material_bind_key: 0x9000,
        },
    );
    state.statics.push(StaticMeshInstancePod {
        component_ptr: 0x7000,
        static_mesh_ptr: 0x8000,
        transform: TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [0.0, 0.0, 0.0],
            scale_xyz: [1.0, 1.0, 1.0],
        },
        bounds_scale: 1.0,
        visibility_id: 0,
        visible: 1,
        hidden_in_game: 0,
        _pad: [0; 6],
    });
    let empty_mem = SliceMemory::new(0, &[]);
    let audit = state.build_parity_audit_with_reader(&empty_mem);
    assert_eq!(audit.meshes.len(), 1);
    assert!(audit.meshes[0].uses_normal_map);
    assert!(audit.meshes[0].has_tangents);
    let lint = lint_audit(&audit);
    let missing_tan: Vec<_> = lint
        .diagnostics
        .iter()
        .filter(|d| d.code == "E008" && d.slug == "missing_vertex_tangents")
        .collect();
    assert!(
        missing_tan.is_empty(),
        "normal-mapped mesh with real 48 B LiveVertex tangents must emit 0 E008 missing_vertex_tangents errors, got: {missing_tan:?}"
    );
}

#[test]
fn ocean_surface_sheet_classified_as_water_plane() {
    // Stage 3.1: a huge near-flat ocean sheet whose name matches none of the legacy
    // substrings must still classify as a water plane (so its `-14460.2 cm` surface
    // feeds `resolve_water_plane_z`); small ocean-named rocks must not.
    let sheet = MeshTriangles {
        positions: vec![
            [-200_000.0, -200_000.0, 0.0],
            [200_000.0, -200_000.0, 0.0],
            [200_000.0, 200_000.0, 10.0],
            [-200_000.0, 200_000.0, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 4],
        uvs: vec![[0.0, 0.0]; 4],
        indices: vec![0, 1, 2],
        sections: vec![MeshSection {
            material_index: 0,
            first_index: 0,
            num_triangles: 1,
        }],
        render_data_ptr: 0x1000,
        lod_index: 0,
    };
    let meta = build_mesh_meta(&sheet, None, "SM_Ocean".into(), vec![0x9000]);
    assert!(meta.is_water_plane, "huge flat SM_Ocean sheet must be a water plane");

    let rock = MeshTriangles {
        positions: vec![[0.0, 0.0, 0.0], [50.0, 0.0, 0.0], [0.0, 50.0, 40.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
        uvs: vec![[0.0, 0.0]; 3],
        indices: vec![0, 1, 2],
        sections: vec![MeshSection {
            material_index: 0,
            first_index: 0,
            num_triangles: 1,
        }],
        render_data_ptr: 0x1000,
        lod_index: 0,
    };
    let meta = build_mesh_meta(&rock, None, "SM_OceanRock_01".into(), vec![0x9000]);
    assert!(!meta.is_water_plane, "small ocean-named rock must not be a water plane");
}
