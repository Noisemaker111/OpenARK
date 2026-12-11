//! Nanite decoder tests (split by size; see `tests_support` for shared fixtures).

use super::tests_support::*;
use super::*;
use crate::SliceMemory;

#[test]
fn bit_reader_cross_word_and_zigzag() {
    let mut w = BitWriter::new();
    let vals: &[(u32, u32)] = &[
        (0b101, 3),
        (0x1F_ABCD, 21),
        (0xDEAD_BEEF, 32),
        (0b1, 1),
        (0x7FF, 11),
        (0x1234_5678, 32),
    ];
    for &(v, bits) in vals {
        w.write_bits(v, bits);
    }
    let zig_vals = [0i32, -1, 1, -2, 2, -127, 127, -64, 63];
    for &z in &zig_vals {
        w.write_zigzag(z, 9);
    }
    let buf = w.finish_aligned4();

    let mut r = BitReader::new(&buf);
    for &(expected, bits) in vals {
        assert_eq!(r.read_bits(bits).unwrap(), expected);
    }
    for &expected in &zig_vals {
        assert_eq!(r.read_zigzag(9).unwrap(), expected);
    }
    assert_eq!(r.read_bits(0).unwrap(), 0);
    assert!(matches!(r.read_bits(33), Err(NaniteDecodeError::InvalidBitWidth(33))));
    // Seeking past end fails closed.
    let mut eof_r = BitReader::new(&[0xAA]);
    assert_eq!(eof_r.read_bits(8).unwrap(), 0xAA);
    assert!(matches!(
        eof_r.read_bits(1),
        Err(NaniteDecodeError::BitStreamEof { .. })
    ));
}

#[test]
fn fixup_chunk_size_formula_matches_ue583_disasm() {
    let mut raw = vec![0u8; 256];
    raw[0x00..0x02].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
    raw[0x02..0x04].copy_from_slice(&3u16.to_le_bytes()); // 3 * 16 = 48
    raw[0x04..0x06].copy_from_slice(&2u16.to_le_bytes()); // 2 * 12 = 24
    raw[0x06..0x08].copy_from_slice(&12u16.to_le_bytes()); // NumClusters = 12
    raw[0x08..0x0A].copy_from_slice(&4u16.to_le_bytes()); // 4 * 2 = 8
    raw[0x0C..0x10].copy_from_slice(&5u32.to_le_bytes()); // 5 * 10 = 50
    raw[0x10..0x14].copy_from_slice(&6u32.to_le_bytes()); // 6 * 4 = 24
    raw[0x14..0x18].copy_from_slice(&7u32.to_le_bytes()); // 7 * 1 = 7

    let hdr = FixupChunkHeader::parse(&raw).unwrap();
    assert_eq!(hdr.num_clusters, 12);
    // 24 + 48 + 24 + 50 + 24 + 8 + 7 = 185 bytes
    assert_eq!(hdr.total_byte_size(), Some(185));

    let (parsed, tail) = strip_fixup_chunk(&raw).unwrap();
    assert_eq!(parsed.unwrap().num_clusters, 12);
    assert_eq!(tail.len(), 256 - 185);

    // Corrupt magic rejected fail-closed.
    raw[0] = 0x00;
    assert!(matches!(
        FixupChunkHeader::parse(&raw),
        Err(NaniteDecodeError::InvalidFixupMagic { .. })
    ));
}

#[test]
fn reads_verified_nanite_resources_and_detects_non_nanite_mesh() {
    const BASE: u64 = 0x10_0000;
    const MESH: u64 = BASE;
    const RENDER_DATA: u64 = BASE + 0x200;
    const NANITE_RES: u64 = BASE + 0x400;
    const ROOT_DATA: u64 = BASE + 0x800;
    const PAGE_STATES: u64 = BASE + 0x1000;
    const HIERARCHY: u64 = BASE + 0x1200;

    let mut mem_bytes = vec![0u8; 0x2000];
    let write_at = |buf: &mut [u8], addr: u64, data: &[u8]| {
        let off = (addr - BASE) as usize;
        buf[off..off + data.len()].copy_from_slice(data);
    };

    // Wire UStaticMesh -> RenderData (+0xF0) -> NaniteResourcesPtr (+0x40)
    write_at(
        &mut mem_bytes,
        MESH + offsets::USTATIC_MESH_RENDER_DATA,
        &RENDER_DATA.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
        &NANITE_RES.to_le_bytes(),
    );

    // Classic non-Nanite mesh (empty Nanite::FResources) -> has_nanite_data() == false
    let classic_mem = SliceMemory::new(BASE, &mem_bytes);
    let classic_meta = read_static_mesh_nanite_header(&classic_mem, MESH).unwrap();
    assert!(!classic_meta.has_nanite_data());
    assert!(decode_static_mesh_nanite(&classic_mem, MESH, 0.0).is_none());

    // Now populate real UE 5.8.3 Nanite::FResources fields + synthetic root page!
    let synth_page = build_synthetic_nanite_page(
        true,
        &[SynthClusterSpec {
            pos_start: [160, 320, 0],
            pos_bits: [8, 8, 8],
            pos_precision: 4, // 2^-4 = 0.0625 cm
            q_positions: vec![[0, 0, 0], [16, 0, 0], [16, 16, 0], [0, 16, 16]],
            normals: vec![
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.70710677, 0.70710677],
                [-0.57735026, 0.57735026, 0.57735026],
            ],
            normal_bits: 9,
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: UvRange {
                min: [0, 0],
                gap_start: [1000, 1000],
                gap_length: [0, 0],
                precision: 8, // 1/256
                num_bits: [9, 9],
            },
            q_uv0: vec![[0, 0], [256, 0], [256, 256], [0, 256]],
            uv1_range: None,
            q_uv1: None,
            triangles: vec![[0, 1, 2], [0, 2, 3]],
            use_strip: false,
            bits_per_index: 4,
            lod_error: 0.0,
            edge_length: 1.0,
            flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            material_encoding: 2, // single material slot 2
            material_table_entries: Vec::new(),
            extra_uv_channels: Vec::new(),
        }],
    );
    let page_len = synth_page.len() as u32;
    write_at(&mut mem_bytes, ROOT_DATA, &synth_page);

    // RootData TArray<u8> at +0x00
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
        &ROOT_DATA.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
        &page_len.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
        &page_len.to_le_bytes(),
    );

    // HierarchyNodes TArray<FPackedHierarchyNode> at +0x38 (1 node = 240B)
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES,
        &HIERARCHY.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES + 8,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES + 12,
        &1u32.to_le_bytes(),
    );

    // Populate 1 leaf slice in HierarchyNodes[0] child 0 (page 0, cluster 0, count 1)
    write_at(
        &mut mem_bytes,
        HIERARCHY + 0x4C,
        &(u32::from(f32_to_f16(0.0)) | (u32::from(f32_to_f16(5.0)) << 16)).to_le_bytes(),
    );
    write_at(&mut mem_bytes, HIERARCHY + 0x80, &10.0f32.to_le_bytes());
    write_at(&mut mem_bytes, HIERARCHY + 0x8C, &0u32.to_le_bytes()); // page 0, cluster 0
    write_at(&mut mem_bytes, HIERARCHY + 0xC4, &((1u32 << 1) | 1).to_le_bytes()); // is_leaf=1, count=1
                                                                                  // Mark children 1..4 disabled
    for child in 1..4u64 {
        write_at(&mut mem_bytes, HIERARCHY + 0x8C + child * 16, &u32::MAX.to_le_bytes());
    }

    // PageStreamingStates TArray<FPageStreamingState> at +0x58 (1 entry = 20B)
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
        &1u32.to_le_bytes(),
    );
    write_at(&mut mem_bytes, PAGE_STATES + 0x00, &0u32.to_le_bytes()); // bulk_offset
    write_at(&mut mem_bytes, PAGE_STATES + 0x04, &page_len.to_le_bytes()); // bulk_size
    write_at(&mut mem_bytes, PAGE_STATES + 0x08, &(page_len - 52).to_le_bytes()); // page_size
    write_at(&mut mem_bytes, PAGE_STATES + 0x10, &0u16.to_le_bytes()); // deps_num
    write_at(
        &mut mem_bytes,
        PAGE_STATES + 0x12,
        &[2u8, offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING],
    );

    // Scalar metadata (+0xD4..+0x120)
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
        &4i32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
        &9i32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_NUM_INPUT_TRIANGLES,
        &12_345u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_NUM_CLUSTERS,
        &96u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_NUM_INPUT_VERTICES,
        &8_192u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_NUM_INPUT_MESHES,
        &1u16.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_NUM_INPUT_TEXCOORDS,
        &1u16.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
        &7u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX,
        &3i32.to_le_bytes(),
    );

    let mem = SliceMemory::new(BASE, &mem_bytes);
    let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
    assert!(meta.has_nanite_data());
    assert!(meta.has_resident_root_data());
    assert!(meta.is_registered_in_streaming_manager());
    assert_eq!(meta.num_root_pages, 1);
    assert_eq!(meta.position_precision, 4);
    assert_eq!(meta.normal_precision, 9);
    assert_eq!(meta.num_input_triangles, 12_345);
    assert_eq!(meta.num_input_vertices, 8_192);
    assert_eq!(meta.num_clusters, 96);

    let nodes = read_nanite_hierarchy_nodes(&mem, &meta).unwrap();
    assert_eq!(nodes.len(), 1);
    let refs = select_hierarchy_clusters(&nodes, 0, 1.0);
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].page_index, 0);
    assert_eq!(refs[0].first_cluster, 0);
    assert_eq!(refs[0].num_clusters, 1);

    let decoded = decode_static_mesh_nanite(&mem, MESH, 0.0).unwrap();
    assert_eq!(decoded.positions.len(), 4);
    assert_eq!(decoded.indices, vec![0, 1, 2, 0, 2, 3]);
    assert_eq!(decoded.sections.len(), 1);
    assert_eq!(decoded.sections[0].material_index, 2);
    assert_eq!(decoded.sections[0].num_triangles, 2);
    // Verify exact dequantized positions: (160 + 0) / 16 = 10.0, (320 + 0) / 16 = 20.0
    assert!((decoded.positions[0][0] - 10.0).abs() < 1e-5);
    assert!((decoded.positions[0][1] - 20.0).abs() < 1e-5);
    assert!((decoded.positions[3][2] - 1.0).abs() < 1e-5);
    // Verify octahedral normal accuracy (<0.01 dot error at 9 bits)
    let n3 = decoded.normals[3];
    let expected_n3 = [-0.57735026f32, 0.57735026, 0.57735026];
    let dot = n3[0] * expected_n3[0] + n3[1] * expected_n3[1] + n3[2] * expected_n3[2];
    assert!(dot > 0.999, "octahedral normal dot {dot} too low");
    // Verify UV0 round-trip
    assert!((decoded.uv0[2][0] - 1.0).abs() < 1e-4);
    assert!((decoded.uv0[2][1] - 1.0).abs() < 1e-4);

    let mesh_tris = decoded.into_mesh_triangles(RENDER_DATA, 0);
    assert_eq!(mesh_tris.positions.len(), 4);
    assert_eq!(mesh_tris.sections[0].material_index, 2);
}

#[test]
fn strip_indices_gap_uvs_tangents_slow_material_table_and_lod_selection() {
    // Cluster 0: fine detail (LOD error 0.0, FULL_LEAF), strip-encoded quad + fan,
    // UV0 with gap encoding + UV1 + tangents + slow-path material table (2 slots: 5 and 9).
    let c_fine = SynthClusterSpec {
        pos_start: [0, 0, 0],
        pos_bits: [10, 10, 10],
        pos_precision: 2, // 0.25 cm
        q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0], [20, 20, 20]],
        normals: vec![
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
        ],
        normal_bits: 8,
        tangent_angles: Some(vec![(0, false), (16, true), (32, false), (48, true), (8, false)]),
        tangent_bits: 6,
        uv0_range: UvRange {
            min: [-128, 0],
            gap_start: [100, 100],
            gap_length: [56, 28], // q >= 100 skips gap!
            precision: 7,         // 1/128
            num_bits: [8, 8],
        },
        q_uv0: vec![[0, 0], [100, 0], [100, 100], [0, 100], [64, 64]],
        uv1_range: Some(UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 6,
            num_bits: [7, 7],
        }),
        q_uv1: Some(vec![[0, 0], [64, 0], [64, 64], [0, 64], [32, 32]]),
        // Strip: tri 0 = [0,1,2], tri 1 = [1,2,3] (continuation!), tri 2 = [0,2,4] (left continuation!)
        triangles: vec![[0, 1, 2], [1, 2, 3], [0, 2, 4]],
        use_strip: true,
        bits_per_index: 5,
        lod_error: 0.0,
        edge_length: 2.0,
        flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
        material_encoding: 0,
        // Slow-path table: tri 0..2 -> slot 5; tri 2..3 -> slot 9
        material_table_entries: vec![(0u32) | (2u32 << 8) | (5u32 << 16), (2u32) | (1u32 << 8) | (9u32 << 16)],
        extra_uv_channels: Vec::new(),
    };

    // Cluster 1: coarser LOD level (LOD error 3.5, non-leaf) with fast-path 2 materials (slot 5 + slot 9)
    let c_coarse = SynthClusterSpec {
        pos_start: [0, 0, 0],
        pos_bits: [8, 8, 8],
        pos_precision: 2,
        q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0]],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        normal_bits: 8,
        tangent_angles: None,
        tangent_bits: 0,
        uv0_range: UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 7,
            num_bits: [8, 8],
        },
        q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128]],
        uv1_range: None,
        q_uv1: None,
        triangles: vec![[0, 1, 2], [0, 2, 3]],
        use_strip: false,
        bits_per_index: 4,
        lod_error: 3.5,
        edge_length: 8.0,
        flags: 0,
        // Fast-path: mat0=5 (len 1), mat1=9 (len 1)
        material_encoding: 5 | (9 << 6) | (1 << 18) | (1 << 25),
        material_table_entries: Vec::new(),
        extra_uv_channels: Vec::new(),
    };

    let page = build_synthetic_nanite_page(true, &[c_fine, c_coarse]);

    // Near camera (target_lod_error = 0.0) selects ONLY the fine leaf cluster (3 tris, 5 verts).
    let near = decode_nanite_page(&page, 2, 8, 0.0).unwrap();
    assert_eq!(near.len(), 1);
    assert_eq!(near[0].indices, vec![0, 1, 2, 1, 2, 3, 0, 2, 4]);
    assert_eq!(near[0].material_ranges.len(), 2);
    assert_eq!(near[0].material_ranges[0].material_slot, 5);
    assert_eq!(near[0].material_ranges[1].material_slot, 9);
    // Verify tangent binormal signs preserved
    assert_eq!(near[0].tangents[0][3], 1.0);
    assert_eq!(near[0].tangents[1][3], -1.0);
    // Verify gap-encoded UV0: vert 1 has qu=100 >= gap_start=100 -> 100+56=156; (-128 + 156) / 128 = 28/128 = 0.21875
    assert!((near[0].uv0[1][0] - 0.21875).abs() < 1e-5);
    // Verify UV1 decoded cleanly
    let uv1 = near[0].uv1.as_ref().unwrap();
    assert!((uv1[2][0] - 1.0).abs() < 1e-4);

    // Far camera (target_lod_error = 4.0) selects ONLY the coarser cluster (2 tris, 4 verts).
    let far = decode_nanite_page(&page, 2, 8, 4.0).unwrap();
    assert_eq!(far.len(), 1);
    assert!((far[0].lod_error - 3.5).abs() < 0.05);
    assert_eq!(far[0].indices.len(), 6);

    // Merging both clusters groups triangles by material_slot (slot 5 then slot 9).
    let mut combined = near;
    combined.extend(far);
    let merged = merge_clusters_to_mesh(&combined);
    assert_eq!(merged.sections.len(), 2);
    assert_eq!(merged.sections[0].material_index, 5);
    assert_eq!(merged.sections[0].num_triangles, 3); // 2 + 1
    assert_eq!(merged.sections[1].material_index, 9);
    assert_eq!(merged.sections[1].num_triangles, 2); // 1 + 1
    assert_eq!(merged.indices.len(), 15);
    assert!(merged.uv1.is_some());
}

#[test]
fn foliage_page_with_six_uv_sets_and_slow_path_materials_decodes() {
    // Stage 3.9 regression: palm/tree foliage source meshes carry VT + lightmap + wind-pivot
    // (`UV2`) + auxiliary texcoord sets (here 6 total) and >3 material ranges per cluster
    // (slow path). The old >4-texcoord page guard and slow-path `InvalidMaterialTable` error
    // dropped every such cluster, collapsing 73 foliage meshes to coarse `Lod0Fallback`
    // while single-UV/single-material rocks decoded as `NaniteLeafPages`.
    let extra_range = UvRange {
        min: [0, 0],
        gap_start: [999, 999],
        gap_length: [0, 0],
        precision: 6,
        num_bits: [6, 6],
    };
    let extra_q = vec![[0u32, 0], [32, 0], [32, 32], [0, 32], [16, 16]];
    let make_extras = |n_extra: usize| -> Vec<(UvRange, Vec<[u32; 2]>)> {
        (0..n_extra).map(|_| (extra_range, extra_q.clone())).collect()
    };
    let base_range = UvRange {
        min: [0, 0],
        gap_start: [999, 999],
        gap_length: [0, 0],
        precision: 7,
        num_bits: [8, 8],
    };
    let fine = SynthClusterSpec {
        pos_start: [0, 0, 0],
        pos_bits: [8, 8, 8],
        pos_precision: 2,
        q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0], [20, 20, 20]],
        normals: vec![[0.0, 0.0, 1.0]; 5],
        normal_bits: 8,
        tangent_angles: None,
        tangent_bits: 0,
        uv0_range: base_range,
        q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128], [64, 64]],
        uv1_range: Some(UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 6,
            num_bits: [7, 7],
        }),
        q_uv1: Some(vec![[0, 0], [64, 0], [64, 64], [0, 64], [32, 32]]),
        triangles: vec![[0, 1, 2], [0, 2, 3], [0, 3, 4]],
        use_strip: false,
        bits_per_index: 4,
        lod_error: 0.0,
        edge_length: 2.0,
        flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
        material_encoding: 0,
        // Slow-path table: tri 0..2 -> slot 5 (bark); tri 2..end -> slot 9 (fronds).
        // Second entry deliberately overruns num_tris (200 > remaining 1): must clamp,
        // never drop the cluster or its triangles.
        material_table_entries: vec![
            (0u32) | (2u32 << 8) | (5u32 << 16),
            (2u32) | (200u32 << 8) | (9u32 << 16),
        ],
        extra_uv_channels: make_extras(4), // UV2 wind pivot + 3 auxiliaries = 6 sets total
    };
    let coarse = SynthClusterSpec {
        pos_start: [0, 0, 0],
        pos_bits: [8, 8, 8],
        pos_precision: 2,
        q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0]],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        normal_bits: 8,
        tangent_angles: None,
        tangent_bits: 0,
        uv0_range: base_range,
        q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128]],
        uv1_range: Some(UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 6,
            num_bits: [7, 7],
        }),
        q_uv1: Some(vec![[0, 0], [64, 0], [64, 64], [0, 64]]),
        triangles: vec![[0, 1, 2], [0, 2, 3]],
        use_strip: false,
        bits_per_index: 4,
        lod_error: 3.5,
        edge_length: 8.0,
        flags: 0,
        material_encoding: 5 | (9 << 6) | (1 << 18) | (1 << 25),
        material_table_entries: Vec::new(),
        extra_uv_channels: make_extras(4),
    };

    let page = build_synthetic_nanite_page(true, &[fine, coarse]);

    // Near: only the FULL_LEAF 6-UV slow-path cluster, fully decoded.
    let near =
        decode_nanite_page(&page, 2, 8, 0.0).expect("6-texcoord slow-path foliage page must decode, not hard-error");
    assert_eq!(near.len(), 1);
    assert_eq!(near[0].positions.len(), 5);
    assert_eq!(near[0].indices.len(), 9);
    assert_eq!(near[0].material_ranges.len(), 2);
    assert_eq!(near[0].material_ranges[0].material_slot, 5);
    assert_eq!(near[0].material_ranges[0].tri_length, 2);
    assert_eq!(near[0].material_ranges[1].material_slot, 9);
    assert_eq!(near[0].material_ranges[1].tri_start, 2);
    assert_eq!(
        near[0].material_ranges[1].tri_length, 1,
        "entry length must clamp to remaining tris"
    );
    // UV0/UV1 exact despite 4 skipped auxiliary channels in the attribute stream.
    assert!((near[0].uv0[2][0] - 1.0).abs() < 1e-4 && (near[0].uv0[2][1] - 1.0).abs() < 1e-4);
    let uv1 = near[0].uv1.as_ref().expect("UV1 (lightmap) must decode");
    assert!((uv1[2][0] - 1.0).abs() < 1e-4 && (uv1[2][1] - 1.0).abs() < 1e-4);
    assert_eq!(near[0].tangents.len(), 5);

    // Far: coarse cluster at DecodeInfo stride 6*32 must still land on its own UV ranges.
    let far = decode_nanite_page(&page, 2, 8, 4.0).unwrap();
    assert_eq!(far.len(), 1);
    assert_eq!(far[0].positions.len(), 4);
    assert!(
        (far[0].uv0[1][0] - 1.0).abs() < 1e-4,
        "cluster 1 UV0 stride wrong: {:?}",
        far[0].uv0[1]
    );

    // Merge preserves every triangle across both material slots (zero holes).
    let merged = merge_clusters_to_mesh(&near);
    assert_eq!(merged.indices.len() / 3, 3);
    let merged_tris: u32 = merged.sections.iter().map(|s| s.num_triangles).sum();
    assert_eq!(merged_tris, 3);
}

#[test]
fn slow_path_material_table_out_of_bounds_falls_back_without_dropping_geometry() {
    // Direct guard: a slow-path table offset far beyond the page must degrade to a single
    // slot-0 range covering all triangles (Ok), never Err the whole cluster.
    let disk = vec![0u8; 64];
    let enc_oob = offsets::NANITE_MATERIAL_TABLE_SENTINEL | 10_000;
    let ranges = decode_material_ranges(0, enc_oob, 7, &disk).unwrap();
    assert_eq!(
        ranges,
        vec![NaniteMaterialRange {
            tri_start: 0,
            tri_length: 7,
            material_slot: 0
        }]
    );

    // Entry overrunning the cluster clamps its length instead of dropping triangles.
    let mut disk = vec![0u8; 64];
    let entry = 2u32 | (200u32 << 8) | (9u32 << 16);
    disk[16..20].copy_from_slice(&entry.to_le_bytes());
    let enc = offsets::NANITE_MATERIAL_TABLE_SENTINEL | 4; // dword offset 4, len-1 = 0
    let ranges = decode_material_ranges(0, enc, 5, &disk).unwrap();
    assert_eq!(
        ranges,
        vec![NaniteMaterialRange {
            tri_start: 2,
            tri_length: 3,
            material_slot: 9
        }]
    );
}

#[test]
fn page_disk_header_accepts_six_and_eight_texcoord_sets() {
    // Foliage/tree pages legitimately carry up to the UE 8-set ceiling; the old 4-set
    // hard reject (`InvalidTexCoordCount`) failed the entire page before any cluster ran.
    let mut raw = [0u8; offsets::FPAGE_DISK_HEADER_SIZE];
    raw[0..4].copy_from_slice(&1u32.to_le_bytes());
    for (sets, expected) in [(6u32, 6u32), (8, 8), (u32::MAX, 8)] {
        raw[8..12].copy_from_slice(&sets.to_le_bytes());
        let hdr = PageDiskHeader::parse(&raw).unwrap_or_else(|e| panic!("{sets} texcoord sets must parse, got {e}"));
        assert_eq!(hdr.num_tex_coords, expected);
    }
}

#[test]
fn corrupt_and_truncated_pages_fail_closed_without_panics() {
    // Empty / truncated
    assert!(decode_nanite_page(&[], 4, 8, 0.0).is_err());
    assert!(decode_nanite_page(&[0u8; 12], 4, 8, 0.0).is_err());

    // FixupChunk claiming huge size
    let mut bad_fixup = vec![0u8; 64];
    bad_fixup[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
    bad_fixup[2..4].copy_from_slice(&500u16.to_le_bytes());
    assert!(matches!(
        decode_nanite_page(&bad_fixup, 4, 8, 0.0),
        Err(NaniteDecodeError::InvalidFixupSize { .. })
    ));

    // NumClusters = 0 and NumClusters = 999
    let mut bad_count = vec![0u8; 128];
    assert!(matches!(
        decode_nanite_page(&bad_count, 4, 8, 0.0),
        Err(NaniteDecodeError::InvalidClusterCount(0))
    ));
    bad_count[0..4].copy_from_slice(&999u32.to_le_bytes());
    assert!(matches!(
        decode_nanite_page(&bad_count, 4, 8, 0.0),
        Err(NaniteDecodeError::InvalidClusterCount(999))
    ));

    // Out-of-bounds vertex index inside packed index stream
    let mut iw = BitWriter::new();
    iw.write_bits(5, 4); // vertex 5 >= num_verts 3
    iw.write_zigzag(0, 4);
    iw.write_zigzag(0, 4);
    let ibuf = iw.finish_aligned4();
    assert!(matches!(
        decode_packed_indices(0, &ibuf, 1, 3, 4),
        Err(NaniteDecodeError::InvalidVertexIndex {
            vertex: 5,
            num_verts: 3,
            ..
        })
    ));

    // Truncating a valid synthetic page at EVERY prefix length must never panic!
    let valid = build_synthetic_nanite_page(
        true,
        &[SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [6, 6, 6],
            pos_precision: 4,
            q_positions: vec![[0, 0, 0], [8, 0, 0], [0, 8, 0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            normal_bits: 8,
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: UvRange {
                min: [0, 0],
                gap_start: [999, 999],
                gap_length: [0, 0],
                precision: 8,
                num_bits: [8, 8],
            },
            q_uv0: vec![[0, 0], [128, 0], [0, 128]],
            uv1_range: None,
            q_uv1: None,
            triangles: vec![[0, 1, 2]],
            use_strip: false,
            bits_per_index: 4,
            lod_error: 0.0,
            edge_length: 1.0,
            flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            material_encoding: 0,
            material_table_entries: Vec::new(),
            extra_uv_channels: Vec::new(),
        }],
    );
    for cut in 0..valid.len() {
        let _ = decode_nanite_page(&valid[..cut], 4, 8, 0.0);
    }
    assert!(decode_nanite_page(&valid, 4, 8, 0.0).is_ok());
}
