//! Nanite decoder tests (split by size; see `tests_support` for shared fixtures).

use super::tests_support::*;
use super::*;
use crate::SliceMemory;

#[test]
fn streaming_manager_pending_pages_and_virtual_pages_extract_staged_leaf_page() {
    const BASE: u64 = 0x1_0000_0000;
    const EXE_BASE: u64 = BASE;
    const SM_ADDR: u64 = EXE_BASE + offsets::GSTREAMING_MANAGER_RVA;
    // Allocate compact SliceMemory around GStreamingManager using a synthetic EXE_BASE offset
    // where all pointers live inside a single contiguous buffer.
    const BUF_BASE: u64 = 0x40_0000;
    let _ = (EXE_BASE, SM_ADDR);
    // Set exe_base such that exe_base + GSTREAMING_MANAGER_RVA == BUF_BASE + 0x1000!
    // Use a high virtual base (>= GSTREAMING_MANAGER_RVA + 0x10_0000) so checked_add stays in range.
    const HIGH_EXE: u64 = 0x0001_0000_0000;
    const HIGH_SM: u64 = HIGH_EXE + offsets::GSTREAMING_MANAGER_RVA;
    const MESH: u64 = HIGH_SM + 0x1000;
    const RENDER_DATA: u64 = HIGH_SM + 0x1200;
    const NANITE_RES: u64 = HIGH_SM + 0x1400;
    const PAGE_STATES: u64 = HIGH_SM + 0x1700;
    const ROOT_DATA: u64 = HIGH_SM + 0x1800;
    const PENDING_ARR: u64 = HIGH_SM + 0x2400;
    const MEM_HANDLE: u64 = HIGH_SM + 0x2500;
    const STAGED_PAGE: u64 = HIGH_SM + 0x2600;
    const REG_RES: u64 = HIGH_SM + 0x3400;
    const VPAGES_ARR: u64 = HIGH_SM + 0x3600;
    let _ = BUF_BASE;

    let make_page = |tris: Vec<[u32; 3]>, flags: u32, lod_err: f32| {
        build_synthetic_nanite_page(
            true,
            &[SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_bits: [8, 8, 8],
                pos_precision: 2,
                q_positions: vec![[0, 0, 0], [16, 0, 0], [16, 16, 0], [0, 16, 0]],
                normals: vec![[0.0, 0.0, 1.0]; 4],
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
                q_uv0: vec![[0, 0], [255, 0], [255, 255], [0, 255]],
                uv1_range: None,
                q_uv1: None,
                triangles: tris,
                use_strip: false,
                bits_per_index: 4,
                lod_error: lod_err,
                edge_length: 1.0,
                flags,
                material_encoding: 0,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        )
    };

    let root_page = make_page(vec![[0, 1, 2]], offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, 2.0);
    let staged_leaf = make_page(
        vec![[0, 1, 2], [0, 2, 3]],
        offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
        0.0,
    );

    let mut buf = vec![0u8; 0x4000];
    let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
        let off = (addr - HIGH_SM) as usize;
        b[off..off + data.len()].copy_from_slice(data);
    };

    // Wire UStaticMesh -> FStaticMeshRenderData -> Nanite::FResources (StreamablePages = null!)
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
    write_at(&mut buf, ROOT_DATA, &root_page);
    write_at(&mut buf, STAGED_PAGE, &staged_leaf);

    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
        &ROOT_DATA.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
        &(root_page.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
        &(root_page.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &2u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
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
        &8i32.to_le_bytes(),
    );
    let res_id = 5u32;
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
        &res_id.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX,
        &0i32.to_le_bytes(),
    );

    // PageStreamingStates[0] = root, [1] = streaming leaf
    write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
    write_at(&mut buf, PAGE_STATES + 4, &(root_page.len() as u32).to_le_bytes());
    write_at(
        &mut buf,
        PAGE_STATES + 8,
        &((root_page.len() - 52) as u32).to_le_bytes(),
    );
    let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
    write_at(&mut buf, s1, &0u32.to_le_bytes());
    write_at(&mut buf, s1 + 4, &(staged_leaf.len() as u32).to_le_bytes());
    write_at(&mut buf, s1 + 8, &((staged_leaf.len() - 52) as u32).to_le_bytes());

    // Populate GStreamingManager::PendingPages (+0x5B0) with 1 staged leaf entry for (res_id=5, page=1)
    write_at(&mut buf, MEM_HANDLE, &STAGED_PAGE.to_le_bytes());
    write_at(
        &mut buf,
        PENDING_ARR + offsets::FSM_PENDING_PAGE_MEM_HANDLE,
        &MEM_HANDLE.to_le_bytes(),
    );
    write_at(
        &mut buf,
        PENDING_ARR + offsets::FSM_PENDING_PAGE_GPU_INDEX,
        &12u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        PENDING_ARR + offsets::FSM_PENDING_PAGE_RESOURCE_ID,
        &res_id.to_le_bytes(),
    );
    write_at(
        &mut buf,
        PENDING_ARR + offsets::FSM_PENDING_PAGE_INDEX,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        HIGH_SM + offsets::FSM_PENDING_PAGES,
        &PENDING_ARR.to_le_bytes(),
    );
    write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 8, &1u32.to_le_bytes());
    write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 12, &1u32.to_le_bytes());

    // Populate GStreamingManager::RegisteredResources (+0x10) & RegisteredVirtualPages (+0x580)
    write_at(
        &mut buf,
        HIGH_SM + offsets::FSM_REGISTERED_RESOURCES_DATA,
        &REG_RES.to_le_bytes(),
    );
    write_at(
        &mut buf,
        HIGH_SM + offsets::FSM_REGISTERED_RESOURCES_NUM,
        &8u32.to_le_bytes(),
    );
    let slot_addr = REG_RES + u64::from(res_id) * offsets::FSM_REGISTERED_RESOURCE_STRIDE as u64;
    write_at(
        &mut buf,
        slot_addr + offsets::FSM_REGISTERED_RESOURCE_PTR,
        &NANITE_RES.to_le_bytes(),
    );
    write_at(
        &mut buf,
        slot_addr + offsets::FSM_REGISTERED_RESOURCE_ID,
        &res_id.to_le_bytes(),
    );
    write_at(
        &mut buf,
        slot_addr + offsets::FSM_REGISTERED_RESOURCE_VPAGE_START,
        &0u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        slot_addr + offsets::FSM_REGISTERED_RESOURCE_FLAGS,
        &0u32.to_le_bytes(),
    );

    write_at(
        &mut buf,
        HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES,
        &VPAGES_ARR.to_le_bytes(),
    );
    write_at(
        &mut buf,
        HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES + 8,
        &4u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES + 12,
        &4u32.to_le_bytes(),
    );
    write_at(&mut buf, VPAGES_ARR, &0xFFFFu16.to_le_bytes()); // page 0 (root)
    write_at(&mut buf, VPAGES_ARR + 2, &12u16.to_le_bytes()); // page 1 installed at GPU slot 12!

    let mem = SliceMemory::new(HIGH_SM, &buf);
    let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
    let states = read_nanite_page_streaming_states(&mem, &meta).unwrap();

    let vpages = read_streaming_manager_resident_virtual_pages(&mem, HIGH_EXE, &meta, &states);
    assert_eq!(vpages, vec![1]);

    let mesh = decode_static_mesh_nanite_ex(&mem, HIGH_EXE, MESH, 0.0).unwrap();
    assert_eq!(mesh.root_pages_decoded, 1);
    assert_eq!(mesh.streamable_pages_decoded, 1);
    // Must pick ONLY the 2-tri FULL_LEAF from GStreamingManager::PendingPages, NOT the 1-tri root parent!
    assert_eq!(mesh.selected_cluster_count, 1);
    assert_eq!(mesh.indices.len() / 3, 2);
}

#[test]
fn has_nanite_data_recognizes_registered_mesh_after_cpu_root_data_release() {
    let mut meta = NaniteResourcesMeta {
        render_data_ptr: 0x10_0000,
        resources_ptr: 0x20_0000,
        root_data_ptr: 0,
        root_data_len: 0, // UE5 FStreamingManager::Add empties RootData on CPU after GPU upload
        streamable_pages_ptr: 0x30_0000,
        streamable_pages_data_ptr: 0x40_0000,
        streamable_pages_size: 65_536,
        streamable_pages_flags: 0,
        hierarchy_nodes_ptr: 0,
        hierarchy_nodes_num: 0,
        hierarchy_root_offsets_ptr: 0,
        hierarchy_root_offsets_num: 0,
        page_streaming_states_ptr: 0x50_0000,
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
        normal_precision: 0,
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
    assert!(
        meta.has_nanite_data(),
        "registered Nanite mesh with released CPU RootData must still be detected"
    );
    assert!(!meta.has_resident_root_data());
    meta.streamable_pages_size = 0;
    meta.num_resident_clusters = 0;
    meta.runtime_resource_id = u32::MAX;
    assert!(
        !meta.has_nanite_data(),
        "empty unregistered Nanite::FResources must return false"
    );
}

#[test]
fn ue583_live_disk_page_decodes_zigzag_positions_strip_indices_uvs_and_same_page_vrefs() {
    // Builds a byte-accurate UE 5.8.3 disk page matching NaniteTranscode.usf:
    // 20B FPageDiskHeader (NumVertexRefs=6 > 4, which previously triggered InvalidTexCoordCount),
    // 40B FClusterDiskHeader[2], 16B FPageHeader, 128B 8-stripe SOA FPackedCluster[2],
    // 48B StripBitmask[2], 32B VertexRefBitmask[2], 8B FUVHeader[2], ZigZag Low/Mid bytes,
    // and same-page VertexRefData + PageClusterMap.
    let n = 2usize;
    let page_vrefs = 6u32; // > NANITE_MAX_TEXCOORDS (4) to regress E001!

    let pos_bits = [13u32, 13, 13]; // 2 bytes/value (Low + Mid)
    let pos_prec = 4i32; // 1/16 cm -> PosScale = 1/16
    let pos_prec_enc = (pos_prec - offsets::NANITE_MIN_POSITION_PRECISION) as u32; // 24
    let norm_prec = 8u32; // 1 byte/value (Low only)
    let pos_start_c0 = [160i32, 320, 480]; // [10.0, 20.0, 30.0] cm
    let pos_start_c1 = [0i32, 0, 0];

    // Target quantized positions (all in 0..8192):
    let qpos_c0 = [[16u32, 0, 0], [48, 0, 0], [32, 64, 16]];
    // Expected world pos of c0.v2 = ([160+32, 320+64, 480+16]) / 16 = [12.0, 24.0, 31.0] cm
    let qpos_c1_new = [[0u32, 0, 0], [160, 0, 0], [160, 160, 0]];

    let encode_pos_deltas = |qs: &[[u32; 3]]| -> (Vec<u8>, Vec<u8>) {
        let mut prev = [(1i32 << pos_bits[0]) >> 1; 3];
        let mask = ((1u32 << pos_bits[0]) - 1) as i32;
        let mut lo = Vec::new();
        let mut mid = Vec::new();
        for q in qs {
            for k in 0..3 {
                let mut d = (q[k] as i32) - (prev[k] & mask);
                let half = 1i32 << (pos_bits[0] - 1);
                let modulus = 1i32 << pos_bits[0];
                if d >= half {
                    d -= modulus;
                } else if d < -half {
                    d += modulus;
                }
                let zz = zigzag_encode(d);
                lo.push((zz & 0xFF) as u8);
                mid.push(((zz >> 8) & 0xFF) as u8);
                prev[k] = prev[k].wrapping_add(d);
            }
        }
        (lo, mid)
    };

    let encode_norm_deltas = |octs: &[[u32; 2]]| -> Vec<u8> {
        let mut prev = [0i32; 2];
        let mut lo = Vec::new();
        for o in octs {
            for k in 0..2 {
                let d = (o[k] as i32) - prev[k];
                lo.push((zigzag_encode(d) & 0xFF) as u8);
                prev[k] += d;
            }
        }
        lo
    };

    let (c0_pos_lo, c0_pos_mid) = encode_pos_deltas(&qpos_c0);
    let c0_nrm_lo = encode_norm_deltas(&[[128, 128], [128, 128], [128, 128]]);
    let (c1_pos_lo, c1_pos_mid) = encode_pos_deltas(&qpos_c1_new);
    let c1_nrm_lo = encode_norm_deltas(&[[128, 128], [128, 128], [128, 128]]);

    let raw_f4_off = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
    let cl_base = raw_f4_off + offsets::UE58_PAGE_GPU_HEADER_SIZE;
    let decode_info_off = cl_base + n * offsets::UE58_PACKED_CLUSTER_SIZE;

    let mut disk = vec![0u8; decode_info_off];
    disk[raw_f4_off..raw_f4_off + 4].copy_from_slice(&(n as u32).to_le_bytes());

    // DecodeInfo: 1 FUVHeader (8 bytes) per cluster: bits=0, min=2^19 (decodes to 0.0)
    let c0_decode_info = disk.len() as u32;
    disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());
    disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());
    let c1_decode_info = disk.len() as u32;
    disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());
    disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());

    let c0_idx_off = disk.len() as u32;
    disk.extend_from_slice(&[0u8; 4]);
    let c1_idx_off = disk.len() as u32;
    disk.extend_from_slice(&[0u8; 4]);

    // StripBitmask: 48 B/cluster
    let strip_bm_off = disk.len() as u32;
    let mut c0_strip = [0u8; 48];
    c0_strip[0..4].copy_from_slice(&1u32.to_le_bytes());
    disk.extend_from_slice(&c0_strip);
    let mut c1_strip = [0u8; 48];
    c1_strip[0..4].copy_from_slice(&1u32.to_le_bytes());
    disk.extend_from_slice(&c1_strip);

    // PageClusterMap: entry 0 = (page 0 << 8) | cluster 0
    let pcm_off = disk.len() as u32;
    disk.extend_from_slice(&0u32.to_le_bytes());

    // VertexRefBitmask: 32 B/cluster
    let vref_bm_off = disk.len() as u32;
    disk.extend_from_slice(&[0u8; 32]);
    let mut c1_vbm = [0u8; 32];
    c1_vbm[0..4].copy_from_slice(&(1u32 << 3).to_le_bytes()); // vertex 3 is a ref
    disk.extend_from_slice(&c1_vbm);

    // VertexRefData: page_vrefs bytes of PageClusterIndex + page_vrefs bytes of ZigZag RefVertexIndex
    let vref_data_off = disk.len() as u32;
    let mut vref_buf = vec![0u8; (page_vrefs as usize) * 2];
    vref_buf[0] = 0; // pci = 0 -> (page 0, cluster 0)
    vref_buf[page_vrefs as usize] = zigzag_encode(2) as u8; // ref_v = 2 (c0.v2)
    disk.extend_from_slice(&vref_buf);

    let c0_lo_off = disk.len() as u32;
    disk.extend_from_slice(&c0_pos_lo);
    disk.extend_from_slice(&c0_nrm_lo);
    let c1_lo_off = disk.len() as u32;
    disk.extend_from_slice(&c1_pos_lo);
    disk.extend_from_slice(&c1_nrm_lo);

    let c0_mid_off = disk.len() as u32;
    disk.extend_from_slice(&c0_pos_mid);
    let c1_mid_off = disk.len() as u32;
    disk.extend_from_slice(&c1_pos_mid);
    let hi_off = disk.len() as u32;

    let page_hdr_words = [n as u32, (1 + 8 * n) as u32, page_vrefs, strip_bm_off, vref_bm_off];
    for (i, w) in page_hdr_words.iter().enumerate() {
        disk[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }

    let c0_dh = [
        c0_decode_info,
        c0_idx_off,
        pcm_off,
        vref_data_off,
        c0_lo_off,
        c0_mid_off,
        hi_off,
        0,
        0,
        0,
    ];
    let c1_dh = [
        c1_decode_info,
        c1_idx_off,
        pcm_off,
        vref_data_off,
        c1_lo_off,
        c1_mid_off,
        hi_off,
        1,
        0,
        0,
    ];
    for (ci, dh) in [c0_dh, c1_dh].iter().enumerate() {
        let base = offsets::UE58_PAGE_DISK_HEADER_SIZE + ci * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
        for (i, w) in dh.iter().enumerate() {
            disk[base + i * 4..base + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
    }

    let pack_cluster =
        |disk: &mut [u8], c: usize, num_verts: u32, num_tris: u32, pos_start: [i32; 3], flags: u32, mat_slot: u32| {
            let mut w = [0u32; 32];
            w[0] = num_verts;
            w[1] = num_tris;
            w[4] = pos_start[0] as u32;
            w[5] = pos_start[1] as u32;
            w[6] = pos_start[2] as u32;
            w[7] = 7u32
                | (pos_prec_enc << 3)
                | (pos_bits[0] << 9)
                | (pos_bits[1] << 14)
                | (pos_bits[2] << 19)
                | (norm_prec << 24);
            w[11] = 100.0f32.to_bits();
            w[16] = 50.0f32.to_bits();
            w[17] = 50.0f32.to_bits();
            w[18] = 50.0f32.to_bits();
            w[19] = flags;
            w[21] = 1u32 << 24; // NumUVs = 1
            w[23] = (mat_slot & 0x3F) | (((num_tris - 1) & 0x7F) << 18);

            for stripe in 0..8 {
                let base = cl_base + (stripe * n + c) * 16;
                for lane in 0..4 {
                    disk[base + lane * 4..base + lane * 4 + 4].copy_from_slice(&w[stripe * 4 + lane].to_le_bytes());
                }
            }
        };
    pack_cluster(
        &mut disk,
        0,
        3,
        1,
        pos_start_c0,
        offsets::NANITE_CLUSTER_FLAG_ROOT_GROUP,
        0,
    );
    pack_cluster(
        &mut disk,
        1,
        4,
        2,
        pos_start_c1,
        offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF,
        1,
    );

    let mut page = vec![0u8; offsets::FFIXUP_CHUNK_HEADER_SIZE];
    page[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
    page[6..8].copy_from_slice(&(n as u16).to_le_bytes());
    page.extend_from_slice(&disk);

    // 1. Direct page decode must auto-detect UE 5.8.3 format, select ROOT_LEAF cluster 1,
    //    and resolve vertex 3 via same-page vertex ref to c0.v2 = [12.0, 24.0, 31.0]!
    let decoded = decode_nanite_page(&page, pos_prec, norm_prec as i32, 0.0)
        .expect("UE 5.8.3 disk page must decode without InvalidTexCoordCount");
    assert_eq!(decoded.len(), 1);
    let c1 = &decoded[0];
    assert_eq!(c1.positions.len(), 4);
    assert_eq!(c1.indices, vec![0, 1, 2, 0, 2, 3]);
    assert!((c1.positions[1][0] - 10.0).abs() < 1e-3);
    assert!((c1.positions[2][1] - 10.0).abs() < 1e-3);
    assert!((c1.positions[3][0] - 12.0).abs() < 1e-3, "got {:?}", c1.positions[3]);
    assert!((c1.positions[3][1] - 24.0).abs() < 1e-3, "got {:?}", c1.positions[3]);
    assert!((c1.positions[3][2] - 31.0).abs() < 1e-3, "got {:?}", c1.positions[3]);
    assert_eq!(c1.material_ranges.len(), 1);
    assert_eq!(c1.material_ranges[0].material_slot, 1);

    // 2. End-to-end live-memory decode_static_mesh_nanite_ex must report root_pages_decoded == 1!
    const BASE: u64 = 0x7FF0_0000;
    const MESH: u64 = BASE;
    const RENDER_DATA: u64 = BASE + 0x200;
    const NANITE_RES: u64 = BASE + 0x400;
    const PAGE_STATES: u64 = BASE + 0x600;
    const ROOT_DATA: u64 = BASE + 0x800;
    let mut buf = vec![0u8; 0x2000];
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
    write_at(&mut buf, ROOT_DATA, &page);
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
        &ROOT_DATA.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
        &(page.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
        &(page.len() as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
        &pos_prec.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
        &(norm_prec as i32).to_le_bytes(),
    );
    write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
    write_at(&mut buf, PAGE_STATES + 4, &(page.len() as u32).to_le_bytes());
    write_at(&mut buf, PAGE_STATES + 8, &(disk.len() as u32).to_le_bytes());

    let mem = SliceMemory::new(BASE, &buf);
    let mesh = decode_static_mesh_nanite_ex(&mem, 0, MESH, 0.0)
        .expect("decode_static_mesh_nanite_ex must decode UE 5.8.3 root page");
    assert_eq!(mesh.root_pages_decoded, 1);
    assert_eq!(mesh.selected_cluster_count, 1);
    assert_eq!(mesh.indices.len(), 6);
    assert_eq!(mesh.sections.len(), 1);
    assert_eq!(mesh.sections[0].material_index, 1);
    assert_eq!(mesh.tangents.len(), mesh.positions.len());

    // 3. into_mesh_triangles preserves real unit-length orthogonal UV-aligned tangents.
    let tris = mesh.into_mesh_triangles(RENDER_DATA, 0);
    assert_eq!(tris.tangents.len(), tris.positions.len());
    for (n, t) in tris.normals.iter().zip(&tris.tangents) {
        let len_sq = t[0] * t[0] + t[1] * t[1] + t[2] * t[2];
        assert!((len_sq - 1.0).abs() < 1e-3, "Nanite tangent must be unit length: {t:?}");
        let dot_nt = n[0] * t[0] + n[1] * t[1] + n[2] * t[2];
        assert!(
            dot_nt.abs() < 1e-3,
            "Nanite tangent must be orthogonal to normal: dot={dot_nt}"
        );
        assert!(
            t[3] == 1.0 || t[3] == -1.0,
            "Nanite tangent handedness sign must be +-1: {t:?}"
        );
    }
}

#[test]
fn ue58_curve_clusters_do_not_reject_or_poison_triangle_siblings() {
    // Regression (Stage 3E.1): ASA foliage root pages (BigPalm_SM, Kapok_SM, ...) contain
    // UE 5.8.3 curve clusters — `NumTris == 0` with `NumVerts` curve control points that
    // legitimately exceed `NANITE_MAX_CLUSTER_VERTICES` (256). The old pass-1 gate
    // (`num_verts > 256 || num_tris == 0`) returned `None` for every such cluster, and
    // because foliage root-leaf selection picks the curve cluster, the whole mesh fell
    // back to `Lod0Fallback` (`geometry/strip bounds or vertex-ref bitmask mismatch`).
    // Curve clusters must now decode vertex-only (empty indices, skipped by merge) while
    // triangle siblings in the same page still decode.
    #[derive(Clone, Copy)]
    struct Spec {
        num_verts: u32,
        num_tris: u32,
        flags: u32,
    }
    let build_page = |specs: &[Spec]| -> Vec<u8> {
        let n = specs.len();
        let pos_prec_enc = 24u32; // prec = 24 - 20 = 4 (scale 1/16)
        let raw_f4_off = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
        let cl_base = raw_f4_off + offsets::UE58_PAGE_GPU_HEADER_SIZE;
        let packed_end = cl_base + n * offsets::UE58_PACKED_CLUSTER_SIZE;
        let mut disk = vec![0u8; packed_end];
        disk[raw_f4_off..raw_f4_off + 4].copy_from_slice(&(n as u32).to_le_bytes());

        // DecodeInfo: one 8-byte FUVHeader per cluster (bits=8, min=0).
        let decode_info_off = disk.len() as u32;
        for _ in 0..n {
            disk.extend_from_slice(&8u32.to_le_bytes());
            disk.extend_from_slice(&8u32.to_le_bytes());
        }
        // Index data: 16 zero bytes per cluster.
        let mut dh_index = Vec::with_capacity(n);
        for _ in 0..n {
            dh_index.push(disk.len() as u32);
            disk.extend_from_slice(&[0u8; 16]);
        }
        // Strip bitmasks: 48 B/cluster; cluster 1 (triangle) starts its strip at tri 0.
        let strip_off = disk.len() as u32;
        for c in 0..n {
            let mut bm = [0u8; offsets::UE58_STRIP_BITMASK_STRIDE];
            if specs[c].num_tris > 0 {
                bm[0..4].copy_from_slice(&1u32.to_le_bytes());
            }
            disk.extend_from_slice(&bm);
        }
        // Vertex-ref bitmasks: 32 B/cluster, all-zero (no refs).
        let vref_bm_off = disk.len() as u32;
        disk.extend_from_slice(&vec![0u8; n * offsets::UE58_VERTEX_REF_BITMASK_STRIDE]);
        // LMH low streams: 7 bytes/vert (pos 3x1B + normal 2x1B + UV0 2x1B at 8-bit
        // precisions, all zero -> zigzag 0 -> finite positions). Mid/high unused (bpv=1).
        let mut dh_low = Vec::with_capacity(n);
        for sp in specs {
            dh_low.push(disk.len() as u32);
            disk.extend_from_slice(&vec![0u8; 7 * sp.num_verts as usize]);
        }

        let raw_float4s = ((disk.len() - raw_f4_off) / 16) as u32;
        let page_hdr = [n as u32, raw_float4s, 0, strip_off, vref_bm_off];
        for (i, w) in page_hdr.iter().enumerate() {
            disk[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        for (c, sp) in specs.iter().enumerate() {
            let dh = [
                decode_info_off + 8 * c as u32,
                dh_index[c],
                vref_bm_off,
                vref_bm_off,
                dh_low[c],
                dh_low[c],
                dh_low[c],
                0,
                0,
                0,
            ];
            let base = offsets::UE58_PAGE_DISK_HEADER_SIZE + c * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
            for (i, w) in dh.iter().enumerate() {
                disk[base + i * 4..base + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            let mut w = [0u32; 32];
            w[0] = sp.num_verts;
            w[1] = sp.num_tris;
            w[7] = (pos_prec_enc << 3) | (8 << 9) | (8 << 14) | (8 << 19) | (8 << 24);
            w[11] = 100.0f32.to_bits();
            w[19] = sp.flags;
            w[21] = 1 << 24; // NumUVs = 1, no tangents, color mode 0
            if sp.num_tris > 0 {
                w[23] = ((sp.num_tris - 1) & 0x7F) << 18;
            }
            for stripe in 0..8 {
                let b = cl_base + (stripe * n + c) * 16;
                for lane in 0..4 {
                    disk[b + lane * 4..b + lane * 4 + 4].copy_from_slice(&w[stripe * 4 + lane].to_le_bytes());
                }
            }
        }
        disk
    };

    const ROOT_GROUP: u32 = offsets::NANITE_CLUSTER_FLAG_ROOT_GROUP;
    const FULL_LEAF: u32 = offsets::NANITE_CLUSTER_FLAG_FULL_LEAF;

    // Mixed page: 300-vert curve cluster (>256 cap), 1-triangle leaf, 10-vert curve.
    let page = build_page(&[
        Spec {
            num_verts: 300,
            num_tris: 0,
            flags: FULL_LEAF,
        },
        Spec {
            num_verts: 3,
            num_tris: 1,
            flags: FULL_LEAF,
        },
        Spec {
            num_verts: 10,
            num_tris: 0,
            flags: ROOT_GROUP,
        },
    ]);
    let decoded = decode_nanite_page(&page, 4, 8, 0.0).expect("mixed curve/triangle page must decode");
    assert_eq!(
        decoded.len(),
        2,
        "both FULL_LEAF clusters (curve + triangle) must decode: {decoded:?}"
    );
    let curve = decoded
        .iter()
        .find(|cl| cl.positions.len() == 300)
        .expect("curve cluster must decode");
    assert!(
        curve.indices.is_empty(),
        "curve cluster must be vertex-only: {:?}",
        curve.indices
    );
    assert!(curve.positions.iter().all(|p| p.iter().all(|v| v.is_finite())));
    let tri = decoded
        .iter()
        .find(|cl| cl.positions.len() == 3)
        .expect("triangle cluster must decode");
    assert_eq!(tri.indices, vec![0, 1, 2]);
    // Merge must skip the index-less curve cluster and keep the triangle geometry.
    let mesh = merge_clusters_to_mesh(&decoded);
    assert_eq!(mesh.positions.len(), 3);
    assert_eq!(mesh.indices, vec![0, 1, 2]);

    // All-curve page (palm/kapok root-page shape): must decode vertex-only instead of
    // being dropped as `None` by the old verts>256 / tris==0 gate.
    let curve_only = build_page(&[Spec {
        num_verts: 300,
        num_tris: 0,
        flags: FULL_LEAF,
    }]);
    let decoded = decode_nanite_page(&curve_only, 4, 8, 0.0).expect("curve-only page must decode");
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].positions.len(), 300);
    assert!(decoded[0].indices.is_empty());
}

#[test]
fn ue58_cluster_kind_matches_cue4parse_curve_voxel_semantics() {
    // CUE4Parse FCluster (UE 5.8): bCurve = NumCurves > 0;
    // bVoxel = NumTris == 0 && NumCurves == 0 (curve/voxel mutually exclusive).
    assert_eq!(ue58_cluster_kind(7, 0), Ue58ClusterKind::Triangle);
    assert_eq!(ue58_cluster_kind(0, 3), Ue58ClusterKind::Curve);
    assert_eq!(ue58_cluster_kind(0, 0), Ue58ClusterKind::Voxel);
    // BigPalm/Kapok root-page shape: NumTris==0, NumCurves==0, PosBits==0 -> Voxel.
    assert_eq!(ue58_cluster_kind(0, 0), Ue58ClusterKind::Voxel);
}
