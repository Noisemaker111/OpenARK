//! Nanite decoder tests (split by size; see `tests_support` for shared fixtures).

use super::tests_support::*;
use super::*;
use crate::SliceMemory;

#[test]
fn stage3b3_diagnose_missing_data_memory_free_classification() {
    // Classic / never-streamed mesh -> no_nanite_data with full counts.
    let classic = stage3b3_meta(&[
        ("root_data_len", 0),
        ("streamable_pages_size", 0),
        ("page_streaming_states_num", 0),
        ("num_root_pages", 0),
        ("num_resident_clusters", 0),
        ("runtime_resource_id", u32::MAX as u64),
    ]);
    let r = classic.diagnose_missing_data().unwrap();
    assert_eq!(r.code(), "no_nanite_data");
    assert!(r.to_string().contains("runtime_resource_id=0xFFFFFFFF"), "{r}");

    // Null resources ptr collapses to its own code regardless of the other fields.
    let null_res = stage3b3_meta(&[("resources_ptr", 0)]);
    assert_eq!(
        null_res.diagnose_missing_data().unwrap().code(),
        "nanite_resources_ptr_null"
    );

    // DDC/.ucas-only foliage shape: Nanite claimed, nothing CPU-resident.
    let ddc_only = stage3b3_meta(&[
        ("root_data_len", 0),
        ("streamable_pages_data_ptr", 0),
        ("streamable_pages_size", 0),
    ]);
    assert!(ddc_only.has_nanite_data());
    let r = ddc_only.diagnose_missing_data().unwrap();
    assert_eq!(r.code(), "no_root_data_or_streamable_pages");
    assert!(r.to_string().contains("bulk_data_flags_0x40000000"), "{r}");

    // Healthy resident header diagnoses to None.
    assert!(stage3b3_meta(&[]).diagnose_missing_data().is_none());
}

#[test]
fn stage3b3_diagnosed_decoder_propagates_exact_failures() {
    const BASE: u64 = 0x10_0000;
    const EMPTY_MESH: u64 = BASE;
    let mut mem_bytes = vec![0u8; 0x2000];
    // Wire EMPTY_MESH -> RenderData -> Nanite::FResources, then leave FResources all-zero
    // (classic empty mesh) for the first case.
    let write_at = |buf: &mut [u8], addr: u64, data: &[u8]| {
        let off = (addr - BASE) as usize;
        buf[off..off + data.len()].copy_from_slice(data);
    };
    const RD: u64 = BASE + 0x200;
    const RES: u64 = BASE + 0x400;
    write_at(
        &mut mem_bytes,
        EMPTY_MESH + offsets::USTATIC_MESH_RENDER_DATA,
        &RD.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        RD + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
        &RES.to_le_bytes(),
    );

    // Case 1: classic empty FResources -> exact no_nanite_data reason (not a bare None).
    let mem = SliceMemory::new(BASE, &mem_bytes);
    let err = decode_static_mesh_nanite_diag(&mem, EMPTY_MESH, 0.0).unwrap_err();
    assert_eq!(err.code(), "no_nanite_data", "{err}");

    // Case 2: header-chain diagnosis pinpoints the first unreadable link.
    assert_eq!(
        diagnose_static_mesh_nanite_header(&mem, 0).code(),
        "static_mesh_ptr_out_of_range"
    );
    assert_eq!(
        diagnose_static_mesh_nanite_header(&mem, EMPTY_MESH).code(),
        "nanite_resources_header_unreadable"
    );

    // Case 3: valid chain, but RootData evicted + StreamablePages empty (DDC-only) while
    // PageStreamingStates claim pages -> exact no_root_data_or_streamable_pages token.
    const PAGE_STATES: u64 = BASE + 0x1000;
    write_at(
        &mut mem_bytes,
        RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
        &PAGE_STATES.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
        &2u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
        &2u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
        &1u32.to_le_bytes(),
    );
    write_at(
        &mut mem_bytes,
        RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
        &7u32.to_le_bytes(),
    );
    // StreamablePages bulk flags = 0x40000000 (memory-mapped), size stays 0.
    let bulk_flags_addr = RES + offsets::FRESOURCES_STREAMABLE_PAGES + offsets::FBULKDATA_FLAGS;
    write_at(&mut mem_bytes, bulk_flags_addr, &0x4000_0000u32.to_le_bytes());
    let mem = SliceMemory::new(BASE, &mem_bytes);
    let meta = read_static_mesh_nanite_header(&mem, EMPTY_MESH).unwrap();
    assert!(meta.has_nanite_data());
    assert!(!meta.has_resident_root_data() && !meta.has_resident_streamable_pages());
    let err = decode_static_mesh_nanite_diag(&mem, EMPTY_MESH, 0.0).unwrap_err();
    assert_eq!(err.code(), "no_root_data_or_streamable_pages", "{err}");
    let s = err.to_string();
    assert!(s.contains("bulk_data_flags_0x40000000"), "{s}");
    assert!(s.contains("runtime_resource_id=0x00000007"), "{s}");
    // And the plain Option API still hard-nulls (no behavior change for existing callers).
    assert!(decode_static_mesh_nanite(&mem, EMPTY_MESH, 0.0).is_none());
}

#[test]
fn stage3b3_truncated_attribute_stream_keeps_real_geometry() {
    // Regression: a legacy cluster whose attribute stream is truncated mid-UV must still
    // decode positions+indices (smooth normals / synthetic UVs), not hard-error the whole
    // cluster. Build a valid page, then chop the tail bytes so the attribute bitstream
    // hits EOF (positions/indices live in earlier streams and stay intact).
    let page = build_synthetic_nanite_page(
        false,
        &[SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [10, 10, 10],
            pos_precision: 4,
            q_positions: vec![[0, 0, 0], [160, 0, 0], [160, 160, 0], [0, 160, 160]],
            normals: vec![[0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]],
            normal_bits: 9,
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: UvRange {
                min: [0, 0],
                gap_start: [1000, 1000],
                gap_length: [0, 0],
                precision: 8,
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
            material_encoding: 0,
            material_table_entries: Vec::new(),
            extra_uv_channels: Vec::new(),
        }],
    );
    // Sanity: the intact page decodes.
    let intact = decode_nanite_page(&page, 4, 9, 0.0).expect("intact page must decode");
    assert_eq!(intact.len(), 1);
    assert_eq!(intact[0].indices.len(), 6);

    // Truncate the last 4 bytes (tail of the attribute stream incl. its dword padding).
    let truncated = &page[..page.len() - 4];
    let decoded = decode_nanite_page(truncated, 4, 9, 0.0).expect("truncated attribute stream must keep real geometry");
    assert_eq!(decoded.len(), 1);
    let cl = &decoded[0];
    assert_eq!(cl.positions.len(), 4);
    assert_eq!(cl.indices.len(), 6);
    assert_eq!(cl.normals.len(), 4);
    assert!(cl.normals.iter().all(|n| n.iter().all(|c| c.is_finite())));
    assert_eq!(cl.uv0.len(), 4);
    assert!(cl.uv0.iter().all(|uv| uv.iter().all(|c| c.is_finite())));
    assert_eq!(cl.tangents.len(), 4);
}

#[test]
fn stage3b3_ex_gate_no_longer_blocks_staged_pages_without_resident_data() {
    // Regression for the decode_static_mesh_nanite_ex early gate: RootData released after
    // GPU upload (root_data_len == 0) + StreamablePages empty, but a leaf page staged in
    // GStreamingManager::PendingPages. Old gate -> immediate None -> Lod0Fallback. New core
    // fetches the staged page and decodes it.
    const HIGH_EXE: u64 = 0x0001_0000_0000;
    const HIGH_SM: u64 = HIGH_EXE + offsets::GSTREAMING_MANAGER_RVA;
    const MESH: u64 = HIGH_SM + 0x1000;
    const RENDER_DATA: u64 = HIGH_SM + 0x1200;
    const NANITE_RES: u64 = HIGH_SM + 0x1400;
    const PAGE_STATES: u64 = HIGH_SM + 0x1700;
    const MEM_HANDLE: u64 = HIGH_SM + 0x2500;
    const PENDING_ARR: u64 = HIGH_SM + 0x2400;
    const STAGED_PAGE: u64 = HIGH_SM + 0x2600;

    let make_page = |tris: &[[u32; 3]], flags: u32, lod_error: f32| {
        build_synthetic_nanite_page(
            true,
            &[SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_bits: [10, 10, 10],
                pos_precision: 4,
                q_positions: vec![[0, 0, 0], [160, 0, 0], [160, 160, 0], [0, 160, 160]],
                normals: vec![[0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]],
                normal_bits: 8,
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: UvRange {
                    min: [0, 0],
                    gap_start: [1000, 1000],
                    gap_length: [0, 0],
                    precision: 8,
                    num_bits: [9, 9],
                },
                q_uv0: vec![[0, 0], [256, 0], [256, 256], [0, 256]],
                uv1_range: None,
                q_uv1: None,
                triangles: tris.to_vec(),
                use_strip: false,
                bits_per_index: 4,
                lod_error,
                edge_length: 1.0,
                flags,
                material_encoding: 0,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        )
    };
    let staged_leaf = make_page(
        &[[0, 1, 2], [0, 2, 3]],
        offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
        0.0,
    );

    let mut buf = vec![0u8; 0x4000];
    let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
        let off = (addr - HIGH_SM) as usize;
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
    // NO RootData bytes written; RootData TArray stays {ptr=0, num=0} (released after upload).
    write_at(&mut buf, STAGED_PAGE, &staged_leaf);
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
        &4i32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
        &8i32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
        &9u32.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX,
        &0i32.to_le_bytes(),
    );
    // PageStreamingStates: [0]=root (bulk_size = staged len, unused), [1]=streaming leaf.
    write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
    write_at(&mut buf, PAGE_STATES + 4, &(staged_leaf.len() as u32).to_le_bytes());
    write_at(
        &mut buf,
        PAGE_STATES + 8,
        &((staged_leaf.len() - 52) as u32).to_le_bytes(),
    );
    let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
    write_at(&mut buf, s1, &0u32.to_le_bytes());
    write_at(&mut buf, s1 + 4, &(staged_leaf.len() as u32).to_le_bytes());
    write_at(&mut buf, s1 + 8, &((staged_leaf.len() - 52) as u32).to_le_bytes());
    // GStreamingManager::PendingPages: one staged entry (res_id=9, page=1).
    write_at(&mut buf, MEM_HANDLE, &STAGED_PAGE.to_le_bytes());
    write_at(
        &mut buf,
        PENDING_ARR + offsets::FSM_PENDING_PAGE_MEM_HANDLE,
        &MEM_HANDLE.to_le_bytes(),
    );
    write_at(
        &mut buf,
        PENDING_ARR + offsets::FSM_PENDING_PAGE_RESOURCE_ID,
        &9u32.to_le_bytes(),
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

    let mem = SliceMemory::new(HIGH_SM, &buf);
    let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
    assert!(meta.has_nanite_data());
    assert!(!meta.has_resident_root_data() && !meta.has_resident_streamable_pages());
    // Diagnosed ex must NOT short-circuit on the old resident gate: staged page decodes.
    let mesh = decode_static_mesh_nanite_ex_diag(&mem, HIGH_EXE, MESH, 0.0)
        .expect("staged leaf page must decode despite released RootData");
    assert_eq!(mesh.streamable_pages_decoded, 1);
    assert_eq!(mesh.indices.len() / 3, 2);
    // Option wrapper inherits the fix.
    let mesh2 = decode_static_mesh_nanite_ex(&mem, HIGH_EXE, MESH, 0.0).expect("Option ex must decode staged page");
    assert_eq!(mesh2.indices.len() / 3, 2);
}
