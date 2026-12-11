//! Nanite decoder tests (split by size; see `tests_support` for shared fixtures).

use super::tests_support::*;
use super::*;
use crate::SliceMemory;
use std::collections::BTreeSet;

#[test]
fn ue58_packed_cluster_unpacks_stripe6_curve_and_voxel_words() {
    let mut w = [0u32; 32];
    w[24] = 0x123 | (7 << 22); // ExtendedDataOffset=0x123, Num=7
    w[25] = 0x456 | (3 << 22); // BrickDataOffset=0x456, Num=3
                               // NumCurves=5, NumPointsPerCurve=4, CurveRadiusScale bits=480 (-> f16 1.0),
                               // CurveRadiusBits=9, bHasCurveRadius=1.
    w[26] = 5 | (4 << 8) | (480 << 16) | (9 << 26) | (1 << 30);
    w[27] = 0x3E00 | (0x67D0 << 16); // f16 1.5 | f16 2000.0
    let (_hdr, ex) = unpack_ue58_cluster(w, 4, 8);
    assert_eq!(ex.extended_data_offset, 0x123);
    assert_eq!(ex.extended_data_num, 7);
    assert_eq!(ex.brick_data_offset, 0x456);
    assert_eq!(ex.brick_data_num, 3);
    assert_eq!(ex.num_curves, 5);
    assert_eq!(ex.num_points_per_curve, 4);
    assert!(
        (ex.curve_radius_scale - 1.0).abs() < 1e-6,
        "scale={}",
        ex.curve_radius_scale
    );
    assert_eq!(ex.curve_radius_bits, 9);
    assert!(ex.has_curve_radius);
    assert!((ex.parent_lod_error - 1.5).abs() < 1e-3);
    assert!((ex.parent_sphere_bound_radius - 2000.0).abs() < 1.0);

    // Voxel word shape (BigPalm root): no curves -> no curve radius even if bit set.
    let mut w2 = [0u32; 32];
    w2[26] = 1 << 30;
    let (_h2, ex2) = unpack_ue58_cluster(w2, 4, 8);
    assert_eq!(ex2.num_curves, 0);
    assert!(!ex2.has_curve_radius);
}

#[test]
fn ue58_brick_parse_matches_cue4parse_fbbrick_layout() {
    // FBrick (20B): ReverseBrickBits u64 | z u32 | w u32 | VertOffset|BoneIndex u32.
    let mut b = vec![0u8; 20];
    b[0..8].copy_from_slice(&0b1011u64.to_le_bytes()); // 3 occupied cells
    let z: u32 = 0 | (1 << 2) | (2 << 4) | (7 << 6) | (9 << 25); // max=(1,2,3), start=(7,9 unconstrained lo)
    let w: u32 = 11 << 12; // start_z = 11
    b[8..12].copy_from_slice(&z.to_le_bytes());
    b[12..16].copy_from_slice(&w.to_le_bytes());
    b[16..20].copy_from_slice(&(5u32 | (2 << 16)).to_le_bytes());
    let brick = Ue58Brick::parse(&b).expect("20B brick must parse");
    assert_eq!(brick.reverse_brick_bits, 0b1011);
    assert_eq!(brick.occupied_count(), 3);
    assert_eq!(brick.brick_max, [1, 2, 3]);
    assert_eq!(brick.start_pos[0], 7);
    assert_eq!(brick.start_pos[1], 9);
    assert_eq!(brick.start_pos[2], 11);
    assert_eq!(brick.vert_offset, 5);
    assert_eq!(brick.bone_index, 2);
    // Truncated brick fails closed.
    assert!(Ue58Brick::parse(&b[..19]).is_none());
    assert!(Ue58Brick::parse(&[]).is_none());
}

#[test]
fn ue58_voxel_page_decodes_vertex_only_and_bricks_parse_fail_closed() {
    // Minimal UE58 page: 1 voxel cluster (NumTris=0, NumCurves=0, PosBits=0,
    // NumVerts=3) + one appended 20B brick with 3 occupied cells.
    // Layout mirrors `ue58_curve_clusters_do_not_reject...` builder.
    let n = 1usize;
    let raw_f4_off = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
    let cl_base = raw_f4_off + offsets::UE58_PAGE_GPU_HEADER_SIZE;
    let packed_end = cl_base + n * offsets::UE58_PACKED_CLUSTER_SIZE;
    let brick_blob_off = packed_end; // immediately after FPackedCluster SOA
    let brick_dword_off = ((brick_blob_off - raw_f4_off) / 4) as u32;
    let mut disk = vec![0u8; packed_end];
    disk[raw_f4_off..raw_f4_off + 4].copy_from_slice(&(n as u32).to_le_bytes());
    // Brick blob: 3 occupied cells, vert_offset 0.
    let mut brick = vec![0u8; 20];
    brick[0..8].copy_from_slice(&0b111u64.to_le_bytes());
    disk.extend_from_slice(&brick);
    // DecodeInfo (8B) + index (16B) + strip bitmask (48B) + vref bitmask (32B).
    let decode_info_off = disk.len() as u32;
    disk.extend_from_slice(&8u32.to_le_bytes());
    disk.extend_from_slice(&8u32.to_le_bytes());
    let dh_index = disk.len() as u32;
    disk.extend_from_slice(&[0u8; 16]);
    let strip_off = disk.len() as u32;
    disk.extend_from_slice(&vec![0u8; 48]);
    let vref_bm_off = disk.len() as u32;
    disk.extend_from_slice(&vec![0u8; 32]);
    // LMH low: PosBits=0 -> 0 pos bytes; normal 2B + UV0 2B per vert (=4B x 3).
    let dh_low = disk.len() as u32;
    disk.extend_from_slice(&vec![0u8; 4 * 3]);
    let raw_float4s = ((disk.len() - raw_f4_off) / 16) as u32;
    for (i, v) in [n as u32, raw_float4s, 0, strip_off, vref_bm_off].iter().enumerate() {
        disk[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let dh = [
        decode_info_off,
        dh_index,
        vref_bm_off,
        vref_bm_off,
        dh_low,
        dh_low,
        dh_low,
        0,
        0,
        0,
    ];
    let base = offsets::UE58_PAGE_DISK_HEADER_SIZE;
    for (i, v) in dh.iter().enumerate() {
        disk[base + i * 4..base + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let mut w = [0u32; 32];
    w[0] = 3; // NumVerts = 3 (occupied cells)
    w[1] = 0; // NumTris = 0
    w[7] = (24 << 3) | (8 << 24); // PosPrecision enc, PosBits all 0, NormalPrecision 8
    w[19] = offsets::NANITE_CLUSTER_FLAG_FULL_LEAF;
    w[21] = 1 << 24; // NumUVs=1
    w[25] = brick_dword_off | (1 << 22); // BrickDataNum=1
    for stripe in 0..8 {
        let b = cl_base + (stripe * n) * 16;
        for lane in 0..4 {
            disk[b + lane * 4..b + lane * 4 + 4].copy_from_slice(&w[stripe * 4 + lane].to_le_bytes());
        }
    }

    // Bricks parse from the real dword offset; fail-closed on OOB/huge counts.
    let bricks = parse_ue58_bricks(&disk, raw_f4_off, brick_dword_off, 1);
    assert_eq!(bricks.len(), 1);
    assert_eq!(bricks[0].occupied_count(), 3);
    assert!(parse_ue58_bricks(&disk, raw_f4_off, 999_999, 1).is_empty());
    // Huge declared count is capped to bricks actually present in the page bytes.
    let present = (disk.len() - brick_blob_off) / offsets::UE58_FBRICK_SIZE;
    assert_eq!(
        parse_ue58_bricks(&disk, raw_f4_off, brick_dword_off, 1_000_000).len(),
        present
    );

    // Page decodes vertex-only (fail-closed tessellation): no indices, finite verts,
    // and merge yields zero triangles rather than fabricated voxel quads.
    let decoded = decode_nanite_page(&disk, 4, 8, 0.0).expect("voxel page must decode");
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].positions.len(), 3);
    assert!(decoded[0].indices.is_empty());
    assert!(decoded[0].positions.iter().all(|p| p.iter().all(|v| v.is_finite())));
    let mesh = merge_clusters_to_mesh(&decoded);
    assert!(mesh.indices.is_empty());

    // Corrupt brick offset in the packed cluster -> cluster skipped fail-closed,
    // no panic, no fabricated geometry (page still parses).
    let mut bad = disk.clone();
    let w25_off = cl_base + (6 * n) * 16 + 4; // stripe 6 lane 1 = w[25]
    bad[w25_off..w25_off + 4].copy_from_slice(&(999_999u32 | (1 << 22)).to_le_bytes());
    let decoded_bad = decode_nanite_page(&bad, 4, 8, 0.0).expect("bad-brick page must not panic");
    assert!(
        decoded_bad.is_empty(),
        "OOB brick blob must skip the voxel cluster: {decoded_bad:?}"
    );
}

#[test]
fn budgeted_fixup_hierarchy_cut_enforces_triangle_budget_with_zero_holes_or_overlap() {
    use std::cell::RefCell;

    // Helper to build a synthetic cluster with `tri_count` triangles (<= 128).
    let make_cluster = |tri_count: usize, lod_error: f32, flags: u32, x_offset: u32| -> SynthClusterSpec {
        let mut q_positions = Vec::with_capacity(tri_count + 2);
        let mut normals = Vec::with_capacity(tri_count + 2);
        let mut q_uv0 = Vec::with_capacity(tri_count + 2);
        let mut triangles = Vec::with_capacity(tri_count);
        for v in 0..(tri_count + 2) {
            q_positions.push([x_offset + (v as u32 % 16) * 2, (v as u32 / 16) * 2, (v as u32 % 2) * 2]);
            normals.push([0.0, 0.0, 1.0]);
            q_uv0.push([v as u32 % 8, v as u32 / 8]);
        }
        for t in 0..tri_count {
            triangles.push([0, (t + 1) as u32, (t + 2) as u32]);
        }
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
    };

    // Helper to prepend an exact binary-verified UE 5.8.3 FFixupChunk header + payload to a synthetic disk page.
    // Payload order (`ArkAscended.exe` 0x0349C4E0 / `FFixupChunk::GetSize` 0x0349E230):
    //   FHeader(24B) | GroupFixup(16B) | PartFixup(12B) | ParentFixup(10B) | ClusterIndices(1B)
    let wrap_with_fixup = |disk_page: &[u8],
                           num_clusters: u16,
                           group_fixups: &[(u32, u32, u16, u16, u16, u16)],
                           part_fixups: &[(u16, u8, u8)],
                           parent_fixups: &[(u16, u16, u16, u16, u16)],
                           cluster_indices: &[u8]|
     -> Vec<u8> {
        let mut out = vec![0u8; offsets::FFIXUP_CHUNK_HEADER_SIZE];
        out[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
        out[2..4].copy_from_slice(&(group_fixups.len() as u16).to_le_bytes());
        out[4..6].copy_from_slice(&(part_fixups.len() as u16).to_le_bytes());
        out[6..8].copy_from_slice(&num_clusters.to_le_bytes());
        out[12..16].copy_from_slice(&(parent_fixups.len() as u32).to_le_bytes());
        out[16..20].copy_from_slice(&0u32.to_le_bytes()); // num_hierarchy_locations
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
    };

    // 3-page DAG:
    // - Page 0 (root): 2 coarse clusters × 64 tris = 128 tris (lod_error=10.0)
    // - Page 1 (mid):  8 clusters × 64 tris = 512 tris (lod_error=3.0),
    //                  2 GroupFixups each replacing 1 root cluster with 4 mid clusters (+192 tris each)
    // - Page 2 (fine): 16 clusters × 64 tris = 1,024 tris (lod_error=0.5),
    //                  4 GroupFixups each replacing 2 mid clusters with 4 fine clusters (+128 tris each)
    // Helper to assign UE 5.8.3 FPackedCluster::GroupIndex (w[3] >> 16) in SOA stripe 0
    // so all clusters belonging to the same FClusterGroupPart share their exact GroupIndex.
    let set_cluster_group_indices = |disk: &mut [u8], num_clusters: usize, group_size: usize| {
        let raw_f4_off = offsets::FPAGE_DISK_HEADER_SIZE + num_clusters * offsets::FCLUSTER_DISK_HEADER_SIZE;
        for c in 0..num_clusters {
            let gid = (c / group_size) as u32;
            let w3_off = raw_f4_off + c * 16 + 12;
            disk[w3_off..w3_off + 4].copy_from_slice(&(gid << 16).to_le_bytes());
        }
    };

    let p0_specs: Vec<_> = (0..2)
        .map(|i| make_cluster(64, 10.0, offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, i * 4))
        .collect();
    let p0_disk = build_synthetic_nanite_page(false, &p0_specs);
    let page0 = wrap_with_fixup(&p0_disk, 2, &[], &[], &[], &[]);

    let p1_specs: Vec<_> = (0..8).map(|i| make_cluster(64, 3.0, 0, i * 4)).collect();
    let mut p1_disk = build_synthetic_nanite_page(false, &p1_specs);
    set_cluster_group_indices(&mut p1_disk, 8, 4);
    // FPageRangeKey: bit 30 (HasStreamingPages) | (start << 5) | count
    let prk_p1 = (1u32 << 30) | (1u32 << 5) | 1u32;
    let page1 = wrap_with_fixup(
        &p1_disk,
        8,
        &[
            (prk_p1, 0, 0, 1, 0, 1), // group 0: part 0 (p1[0..4]) replaces parent 0 (p0[0])
            (prk_p1, 0, 1, 1, 1, 1), // group 1: part 1 (p1[4..8]) replaces parent 1 (p0[1])
        ],
        &[(1, 0, 4), (1, 4, 4)],
        &[(0, 1, 0, 1, 0), (0, 1, 1, 1, 1)],
        &[0, 1],
    );

    let p2_specs: Vec<_> = (0..16)
        .map(|i| make_cluster(64, 0.5, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, i * 2))
        .collect();
    let mut p2_disk = build_synthetic_nanite_page(false, &p2_specs);
    set_cluster_group_indices(&mut p2_disk, 16, 4);
    let prk_p2 = (1u32 << 30) | (1u32 << 5) | 2u32; // requires pages 1..=2
    let page2 = wrap_with_fixup(
        &p2_disk,
        16,
        &[
            (prk_p2, 0, 0, 1, 0, 1), // p2[0..4] replaces p1[0, 1]
            (prk_p2, 0, 1, 1, 1, 1), // p2[4..8] replaces p1[2, 3]
            (prk_p2, 0, 2, 1, 2, 1), // p2[8..12] replaces p1[4, 5]
            (prk_p2, 0, 3, 1, 3, 1), // p2[12..16] replaces p1[6, 7]
        ],
        &[(2, 0, 4), (2, 4, 4), (2, 8, 4), (2, 12, 4)],
        &[(1, 2, 0, 2, 0), (1, 2, 1, 2, 2), (1, 2, 2, 2, 4), (1, 2, 3, 2, 6)],
        &[0, 1, 2, 3, 4, 5, 6, 7],
    );

    // Sanity-check ParsedFixupChunk & page_range_key_is_resident directly.
    let parsed1 = ParsedFixupChunk::parse(&page1).expect("page1 fixup must parse");
    assert_eq!(parsed1.group_fixups.len(), 2);
    assert_eq!(parsed1.part_fixups.len(), 2);
    assert_eq!(parsed1.parent_fixups.len(), 2);
    assert_eq!(parsed1.cluster_indices, vec![0, 1]);
    let mut resident = BTreeSet::new();
    resident.insert(0u32);
    assert!(!page_range_key_is_resident(prk_p1, &[], 1, &|p| resident.contains(&p)));
    resident.insert(1u32);
    assert!(page_range_key_is_resident(prk_p1, &[], 1, &|p| resident.contains(&p)));
    assert!(!page_range_key_is_resident(prk_p2, &[], 1, &|p| resident.contains(&p)));
    resident.insert(2u32);
    assert!(page_range_key_is_resident(prk_p2, &[], 1, &|p| resident.contains(&p)));

    // Lay out UStaticMesh -> FStaticMeshRenderData -> Nanite::FResources in SliceMemory.
    const BASE: u64 = 0x7FF2_0000;
    const MESH: u64 = BASE;
    const RENDER_DATA: u64 = BASE + 0x200;
    const NANITE_RES: u64 = BASE + 0x400;
    const PAGE_STATES: u64 = BASE + 0x600;
    const PAGE_DEPS_ARR: u64 = BASE + 0x700;
    const ROOT_DATA: u64 = BASE + 0x800;

    let mut buf = vec![0u8; 0x8000];
    let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
        let off = (addr - BASE) as usize;
        b[off..off + data.len()].copy_from_slice(data);
    };
    write_at(
        &mut buf,
        MESH + offsets::USTATIC_MESH_RENDER_DATA,
        &RENDER_DATA.to_le_bytes(),
    );
    write_at(
        &mut buf,
        RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
        &NANITE_RES.to_le_bytes(),
    );
    write_at(&mut buf, ROOT_DATA, &page0);
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
        &ROOT_DATA.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
        &(page0.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
        &(page0.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &3u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
        &3u32.to_le_bytes(),
    );
    // PageDependencies array (TArray<uint16>): [0 (for page 1), 1 (for page 2)]
    write_at(&mut buf, PAGE_DEPS_ARR, &0u16.to_le_bytes());
    write_at(&mut buf, PAGE_DEPS_ARR + 2, &1u16.to_le_bytes());
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES,
        &PAGE_DEPS_ARR.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 8,
        &2u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 12,
        &2u32.to_le_bytes(),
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

    // Write 3 FPageStreamingState entries (20 bytes each):
    //   0: bulk_off=0, bulk_size=page0.len(), page_size=p0_disk.len(), deps_start=0, deps_num=0
    //   1: bulk_off=0, bulk_size=page1.len(), page_size=p1_disk.len(), deps_start=0, deps_num=1
    //   2: bulk_off=page1.len(), bulk_size=page2.len(), page_size=p2_disk.len(), deps_start=1, deps_num=1
    let write_state = |b: &mut [u8], idx: u64, off: u32, bsz: u32, psz: u32, ds: u32, dn: u16| {
        let a = PAGE_STATES + idx * offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(b, a, &off.to_le_bytes());
        write_at(b, a + 4, &bsz.to_le_bytes());
        write_at(b, a + 8, &psz.to_le_bytes());
        write_at(b, a + 12, &ds.to_le_bytes());
        write_at(b, a + 16, &dn.to_le_bytes());
    };
    write_state(&mut buf, 0, 0, page0.len() as u32, p0_disk.len() as u32, 0, 0);
    write_state(&mut buf, 1, 0, page1.len() as u32, p1_disk.len() as u32, 0, 1);
    write_state(
        &mut buf,
        2,
        page1.len() as u32,
        page2.len() as u32,
        p2_disk.len() as u32,
        1,
        1,
    );

    let mem = SliceMemory::new(BASE, &buf);

    // Case 1: Budget = 128 tris -> stays at root (128 tris), fetches 0 streaming pages!
    let fetched = RefCell::new(Vec::<u32>::new());
    let cut_root = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 128, |pi, _| {
        fetched.borrow_mut().push(pi);
        match pi {
            1 => Some(page1.clone()),
            2 => Some(page2.clone()),
            _ => None,
        }
    })
    .expect("root-budget cut must succeed");
    assert_eq!(cut_root.indices.len() / 3, 128);
    assert_eq!(cut_root.selected_cluster_count, 2);
    assert_eq!(cut_root.streamable_pages_decoded, 0);
    assert!(
        fetched.borrow().is_empty(),
        "must not read streaming pages when root already fills budget"
    );

    // Case 2: Budget = 320 tris -> fetches ONLY page 1, refines 1 root cluster into 4 mid clusters
    // (1 root cluster 64 tris + 4 mid clusters 256 tris = 320 tris, zero overlap, zero holes).
    fetched.borrow_mut().clear();
    let cut_mid = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 320, |pi, _| {
        fetched.borrow_mut().push(pi);
        match pi {
            1 => Some(page1.clone()),
            2 => Some(page2.clone()),
            _ => None,
        }
    })
    .expect("mid-budget cut must succeed");
    assert_eq!(cut_mid.indices.len() / 3, 320);
    assert_eq!(cut_mid.selected_cluster_count, 5);
    assert_eq!(cut_mid.streamable_pages_decoded, 1);
    assert_eq!(*fetched.borrow(), vec![1], "must stop early before fetching page 2");

    // Case 3: Budget = 640 tris -> fetches page 1 + page 2, upgrades all of page 1 (512 tris) +
    // 1 fine group from page 2 (+128 tris = 640 tris), strictly <= budget, zero overlap!
    fetched.borrow_mut().clear();
    let cut_hybrid = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 640, |pi, _| {
        fetched.borrow_mut().push(pi);
        match pi {
            1 => Some(page1.clone()),
            2 => Some(page2.clone()),
            _ => None,
        }
    })
    .expect("hybrid-budget cut must succeed");
    assert_eq!(cut_hybrid.indices.len() / 3, 640);
    assert_eq!(cut_hybrid.selected_cluster_count, 10);
    assert_eq!(cut_hybrid.streamable_pages_decoded, 2);

    // Case 4: Near budget 16_384 -> full 1,024-tri leaf cut (page 2 completely supersedes
    // page 1 with zero parent/child overlap, so only 1 streaming page remains in the cut).
    let cut_full = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 16_384, |pi, _| match pi {
        1 => Some(page1.clone()),
        2 => Some(page2.clone()),
        _ => None,
    })
    .expect("full-budget cut must succeed");
    assert_eq!(cut_full.indices.len() / 3, 1_024);
    assert_eq!(cut_full.selected_cluster_count, 16);
    assert_eq!(cut_full.streamable_pages_decoded, 1);
}

#[test]
fn stage3h_voxel_root_descends_to_streaming_leaf_pages_fixup_path() {
    // Root page 0: ONE zero-triangle voxel cluster (BigPalm_SM root shape).
    // Page 1: 4 real triangle clusters (16 tris each) whose GroupFixup replaces it.
    let voxel = s3h_make_cluster(
        0,
        10.0,
        offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
        0,
    );
    let p0_disk = build_synthetic_nanite_page(false, &[voxel]);
    let page0 = s3h_wrap_with_fixup(&p0_disk, 1, &[], &[], &[], &[]);

    let p1_specs: Vec<_> = (0..4)
        .map(|i| s3h_make_cluster(16, 0.5, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, i * 100))
        .collect();
    let mut p1_disk = build_synthetic_nanite_page(false, &p1_specs);
    s3h_set_cluster_group_indices(&mut p1_disk, 4, 4);
    let prk_p1 = (1u32 << 30) | (1u32 << 5) | 1u32;
    let page1 = s3h_wrap_with_fixup(
        &p1_disk,
        4,
        &[(prk_p1, 0, 0, 1, 0, 1)],
        &[(1, 0, 4)],
        &[(0, 1, 0, 1, 0)],
        &[0],
    );

    let buf = s3h_layout(&page0, &[page1.len()]);
    let mem = SliceMemory::new(S3H_BASE, &buf);
    let mesh = decode_static_mesh_nanite_budgeted_diag(&mem, 0, S3H_MESH, 0.0, 16_384, |pi, _| {
        if pi == 1 {
            Some(page1.clone())
        } else {
            None
        }
    })
    .expect("voxel root must descend to streaming triangle leaves, never ZeroOutputTriangles");
    assert_eq!(mesh.indices.len() / 3, 64, "all 4x16 leaf triangles must be output");
    assert_eq!(
        mesh.selected_cluster_count, 4,
        "voxel placeholder must be replaced, not drawn"
    );
    assert_eq!(mesh.streamable_pages_decoded, 1);
}

#[test]
fn stage3h_voxel_root_descends_to_streaming_leaf_pages_nonfixup_path() {
    // No FFixupChunk tables anywhere: root voxel (FULL_LEAF, finest lod_error 0.1) +
    // streaming leaves that carry STREAMING_LEAF only / no leaf flags at all. Pre-3H.3
    // both shapes selected the lone voxel cluster -> `zero_output_tris:decoded_clusters=1`.
    for (leaf_flags, leaf_lod) in [(offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF, 1.0f32), (0u32, 1.0f32)] {
        let voxel = s3h_make_cluster(0, 0.1, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, 0);
        let page0 = build_synthetic_nanite_page(false, &[voxel]);
        let p1_specs: Vec<_> = (0..4)
            .map(|i| s3h_make_cluster(16, leaf_lod, leaf_flags, i * 100))
            .collect();
        let page1 = build_synthetic_nanite_page(false, &p1_specs);

        let buf = s3h_layout(&page0, &[page1.len()]);
        let mem = SliceMemory::new(S3H_BASE, &buf);
        let mesh = decode_static_mesh_nanite_budgeted_diag(&mem, 0, S3H_MESH, 0.0, 16_384, |pi, _| {
            if pi == 1 {
                Some(page1.clone())
            } else {
                None
            }
        })
        .unwrap_or_else(|e| panic!("voxel root (flags={leaf_flags:#x}) must descend to leaves, got {e}"));
        assert_eq!(mesh.indices.len() / 3, 64, "flags={leaf_flags:#x}: all leaf triangles");
        assert_eq!(
            mesh.selected_cluster_count, 4,
            "flags={leaf_flags:#x}: voxel must not be selected"
        );
        assert_eq!(mesh.streamable_pages_decoded, 1, "flags={leaf_flags:#x}");
    }
}

#[test]
fn stage3h_fixup_budget_escape_does_not_block_fitting_sibling_group() {
    // Two voxel roots; group 0 (highest parent error, processed first) alone exceeds the
    // 100-tri budget (256 tris) while group 1 fits (64 tris). Pre-3H.3 the
    // `active_tris == 0` escape installed group 0 and blocked group 1, leaving a
    // one-region holey over-budget mesh. The fitting sibling must win instead.
    let v0 = s3h_make_cluster(0, 10.0, offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, 0);
    let v1 = s3h_make_cluster(0, 5.0, offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, 0);
    let p0_disk = build_synthetic_nanite_page(false, &[v0, v1]);
    let page0 = s3h_wrap_with_fixup(&p0_disk, 2, &[], &[], &[], &[]);

    let mut p1_specs: Vec<_> = (0..4).map(|i| s3h_make_cluster(64, 3.0, 0, i * 4)).collect();
    // x_offset stays within the clusters' 8-bit position quantization (values wrap mod 256).
    p1_specs.extend((0..4).map(|i| s3h_make_cluster(16, 3.0, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, 200 - i * 40)));
    let mut p1_disk = build_synthetic_nanite_page(false, &p1_specs);
    s3h_set_cluster_group_indices(&mut p1_disk, 8, 4);
    let prk_p1 = (1u32 << 30) | (1u32 << 5) | 1u32;
    let page1 = s3h_wrap_with_fixup(
        &p1_disk,
        8,
        &[(prk_p1, 0, 0, 1, 0, 1), (prk_p1, 0, 1, 1, 1, 1)],
        &[(1, 0, 4), (1, 4, 4)],
        &[(0, 1, 0, 1, 0), (0, 1, 1, 1, 1)],
        &[0, 1],
    );

    let buf = s3h_layout(&page0, &[page1.len()]);
    let mem = SliceMemory::new(S3H_BASE, &buf);
    let mesh = decode_static_mesh_nanite_budgeted_diag(&mem, 0, S3H_MESH, 0.0, 100, |pi, _| {
        if pi == 1 {
            Some(page1.clone())
        } else {
            None
        }
    })
    .expect("fitting sibling group must install under budget");
    assert_eq!(mesh.indices.len() / 3, 64);
    // The 4 installed triangle clusters (the still-unrefined voxel0 placeholder
    // contributes no decoded cluster / no indices).
    assert_eq!(mesh.selected_cluster_count, 4);
    let max_x = mesh.positions.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_x > 40.0,
        "surviving geometry must come from the far (group 1) region, max_x={max_x}"
    );
}

#[test]
fn stage3b3_fallback_reason_codes_are_exact_and_complete() {
    // (reason, expected snake_case code prefix) — every variant has a distinct code.
    let cases: Vec<(NaniteFallbackReason, &str)> = vec![
        (
            NaniteFallbackReason::StaticMeshPtrOutOfRange { addr: 0x1_0000_0000 },
            "static_mesh_ptr_out_of_range",
        ),
        (
            NaniteFallbackReason::RenderDataUnreadable {
                static_mesh_ptr: 0x10_0000,
            },
            "render_data_unreadable",
        ),
        (
            NaniteFallbackReason::RenderDataPtrInvalid {
                render_data_ptr: 0x1_0000_0000,
            },
            "render_data_ptr_invalid",
        ),
        (
            NaniteFallbackReason::NaniteResourcesPtrUnreadable {
                render_data_ptr: 0x10_0000,
            },
            "nanite_resources_ptr_unreadable",
        ),
        (
            NaniteFallbackReason::NaniteResourcesPtrNull,
            "nanite_resources_ptr_null",
        ),
        (
            NaniteFallbackReason::NaniteResourcesPtrInvalid {
                resources_ptr: 0x1_0000_0000,
            },
            "nanite_resources_ptr_invalid",
        ),
        (
            NaniteFallbackReason::ResourcesHeaderUnreadable,
            "nanite_resources_header_unreadable",
        ),
        (
            NaniteFallbackReason::NoNaniteData {
                page_streaming_states_num: 0,
                num_root_pages: 0,
                root_data_len: 0,
                streamable_pages_size: 0,
                num_resident_clusters: 0,
                runtime_resource_id: u32::MAX,
                resource_flags: 0,
            },
            "no_nanite_data",
        ),
        (
            NaniteFallbackReason::NoResidentPages {
                root_data_len: 0,
                streamable_pages_data_ptr: 0,
                streamable_pages_size: 0,
                streamable_pages_flags: 0x4000_0000,
                page_streaming_states_num: 4,
                num_root_pages: 1,
                runtime_resource_id: 7,
                root_page_index: 0,
                resource_flags: 0,
            },
            "no_root_data_or_streamable_pages",
        ),
        (
            NaniteFallbackReason::PageStreamingStatesUnreadable {
                page_streaming_states_ptr: 0x60_0000,
                page_streaming_states_num: 4,
            },
            "page_streaming_states_unreadable",
        ),
        (
            NaniteFallbackReason::PageStreamingStatesEmpty {
                page_streaming_states_num: 0,
            },
            "page_streaming_states_empty",
        ),
        (
            NaniteFallbackReason::RootPageBytesUnavailable {
                page_index: 0,
                bulk_offset: 0,
                bulk_size: 0,
                root_data_len: 0,
                root_data_ptr: 0,
            },
            "root_page_bytes_unavailable",
        ),
        (
            NaniteFallbackReason::StreamablePageBytesUnavailable {
                page_index: 1,
                bulk_offset: 0,
                bulk_size: 4096,
                streamable_pages_size: 0,
                streamable_pages_data_ptr: 0,
                streamable_pages_flags: 0x4000_0000,
            },
            "streamable_page_bytes_unavailable",
        ),
        (
            NaniteFallbackReason::PageReadFailed { page_index: 2 },
            "page_read_failed",
        ),
        (
            NaniteFallbackReason::PageHeaderParseFailed {
                page_index: 0,
                source: NaniteDecodeError::InvalidClusterCount(0),
            },
            "invalid_page_header",
        ),
        (
            NaniteFallbackReason::NoPagesParsed {
                root_pages_attempted: 1,
                streamable_pages_attempted: 3,
                first_error: Box::new(NaniteFallbackReason::RootPageBytesUnavailable {
                    page_index: 0,
                    bulk_offset: 0,
                    bulk_size: 0,
                    root_data_len: 0,
                    root_data_ptr: 0,
                }),
            },
            "no_pages_parsed",
        ),
        (
            NaniteFallbackReason::NoClustersSelected { parsed_pages: 2 },
            "no_clusters_selected",
        ),
        (
            NaniteFallbackReason::AllClustersFailedDecode {
                selected_clusters: 3,
                first_error: "cluster_decode_err:page=0 cluster=0: x".to_string(),
            },
            "cluster_decode_err",
        ),
        (
            NaniteFallbackReason::ZeroOutputTriangles { decoded_clusters: 1 },
            "zero_output_tris",
        ),
    ];
    assert_eq!(cases.len(), 19);
    let mut codes: Vec<&str> = cases.iter().map(|(r, _)| r.code()).collect();
    codes.sort();
    codes.dedup();
    assert_eq!(codes.len(), 19, "fallback codes must be unique: {codes:?}");
    for (reason, code) in &cases {
        assert_eq!(reason.code(), *code, "{reason:?}");
        assert!(reason.to_string().starts_with(code), "{reason} must start with {code}");
    }
    // Bulk flags survive verbatim in the two resident/streamable diagnostics.
    let no_res = stage3b3_meta(&[
        ("root_data_len", 0),
        ("streamable_pages_data_ptr", 0),
        ("streamable_pages_size", 0),
        ("streamable_pages_flags", 0x4000_0000),
    ])
    .diagnose_missing_data()
    .unwrap();
    let s = no_res.to_string();
    assert!(s.starts_with("no_root_data_or_streamable_pages:"), "{s}");
    assert!(s.contains("bulk_data_flags_0x40000000"), "{s}");
    assert!(s.contains("runtime_resource_id=0x00000007"), "{s}");
}
