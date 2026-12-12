//! Nanite decoder tests (split by size; see `tests_support` for shared fixtures).

use super::tests_support::*;
use super::*;
use crate::{SliceMemory, ARK_CLIENT_98_15, DEFAULT_STEAM_CLIENT_EXE};

#[test]
fn binary_verifies_ue583_nanite_instruction_anchors_in_steam_exe_when_present() {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};
    use std::path::Path;

    let exe_path = Path::new(DEFAULT_STEAM_CLIENT_EXE);
    if !exe_path.exists() {
        return;
    }
    let mut f = File::open(exe_path).expect("open ArkAscended.exe read-only");
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).unwrap();
    let e_lfanew = u32::from_le_bytes(dos[0x3C..0x40].try_into().unwrap()) as u64;
    f.seek(SeekFrom::Start(e_lfanew)).unwrap();
    let mut coff = [0u8; 24];
    f.read_exact(&mut coff).unwrap();
    let timestamp = u32::from_le_bytes(coff[8..12].try_into().unwrap());
    if timestamp != ARK_CLIENT_98_15.timestamp {
        return;
    }
    let num_sections = u16::from_le_bytes(coff[6..8].try_into().unwrap()) as usize;
    let opt_size = u16::from_le_bytes(coff[20..22].try_into().unwrap()) as u64;
    f.seek(SeekFrom::Start(e_lfanew + 24 + opt_size)).unwrap();
    let mut sec_buf = vec![0u8; num_sections * 40];
    f.read_exact(&mut sec_buf).unwrap();

    let rva_to_file_off = |rva: u32| -> Option<u64> {
        for s in sec_buf.chunks_exact(40) {
            let va = u32::from_le_bytes(s[12..16].try_into().unwrap());
            let raw_sz = u32::from_le_bytes(s[16..20].try_into().unwrap());
            let raw_off = u32::from_le_bytes(s[20..24].try_into().unwrap());
            if rva >= va && rva < va.saturating_add(raw_sz) {
                return Some(u64::from(raw_off) + u64::from(rva - va));
            }
        }
        None
    };

    // Every single anchor below was disassembled live from ArkAscended.exe (TS=0x8B49AECB):
    let anchors: &[(&str, u32, &[u8])] = &[
        (
            "FStaticMeshRenderData::NaniteResourcesPtr (+0x40) in InitResources",
            0x0364_8160,
            &[0x49, 0x8B, 0x4F, 0x40],
        ),
        (
            "FStaticMeshRenderData::NaniteResourcesPtr (+0x40) in Serialize",
            0x0364_A905,
            &[0x48, 0x8B, 0x4E, 0x40],
        ),
        (
            "NANITE_FIXUP_MAGIC (0x464E) in ApplyFixups",
            0x0349_C511,
            &[0x3D, 0x4E, 0x46, 0x00, 0x00],
        ),
        (
            "Nanite::FResources::NumRootPages (+0xD4) in Add",
            0x0349_2D32,
            &[0x8B, 0x97, 0xD4, 0x00, 0x00, 0x00],
        ),
        (
            "Nanite::FResources::NumInputTriangles (+0xE4)",
            0x0364_8A81,
            &[0x44, 0x8B, 0xB2, 0xE4, 0x00, 0x00, 0x00],
        ),
        (
            "Nanite::FResources::NumInputVertices (+0xEC)",
            0x0364_8A92,
            &[0x8B, 0xB2, 0xEC, 0x00, 0x00, 0x00],
        ),
        (
            "sizeof(FPackedHierarchyNode) = 0xF0 (240B)",
            0x0348_7DAE,
            &[0x4C, 0x69, 0xC0, 0xF0, 0x00, 0x00, 0x00],
        ),
        (
            "sizeof(FPageStreamingState) = 0x14 (20B)",
            0x0348_7CAE,
            &[0xB9, 0x14, 0x00, 0x00, 0x00],
        ),
        (
            "NANITE_ROOT_PAGE_GPU_SIZE_BITS = 15 (32 KiB)",
            0x0349_E2C7,
            &[0x41, 0xC1, 0xE1, 0x0F],
        ),
        (
            "NANITE_STREAMING_PAGE_GPU_SIZE_BITS = 17 (128 KiB)",
            0x0349_DC76,
            &[0x41, 0xC1, 0xE4, 0x11],
        ),
        (
            "PageDependencies TArray<u16> (+0x68) in InstallReadyPages",
            0x0349_FAB5,
            &[0x49, 0x8B, 0x47, 0x68],
        ),
        (
            "FByteBulkData 5B BulkDataSize (+0x08..+0x0C) in FBulkData::Copy",
            0x017E_C06F,
            &[0x0F, 0xB6, 0x41, 0x0B],
        ),
        (
            "FByteBulkData BULKDATA_FLAG_OWNED_PTR (0x40000000) check",
            0x017E_C0BD,
            &[0xF7, 0x41, 0x14, 0x00, 0x00, 0x00, 0x40],
        ),
        (
            "FOwnedBulkDataPtr::MappedRegion (+0x10) -> MappedPtr (+0x08)",
            0x017E_C0D3,
            &[
                0x48, 0x8B, 0x5B, 0x10, 0x48, 0x85, 0xDB, 0x74, 0x04, 0x48, 0x8B, 0x5B, 0x08,
            ],
        ),
        (
            "GStreamingManager global RVA (0x0DAB3490) -> InstallReadyPages",
            0x0349_EF22,
            &[0x48, 0x8D, 0x0D, 0x67, 0x45, 0x61, 0x0A],
        ),
        (
            "FStreamingManager::PendingPages (+0x5B0) in InstallReadyPages",
            0x0349_F826,
            &[0x48, 0x8B, 0x87, 0xB0, 0x05, 0x00, 0x00],
        ),
        (
            "FStreamingManager::RegisteredVirtualPages (+0x580) in InstallReadyPages",
            0x0349_F8FD,
            &[0x48, 0x8B, 0x8F, 0x80, 0x05, 0x00, 0x00],
        ),
        (
            "FPendingPage::InstallKey.PageIndex (+0x18) in InstallReadyPages",
            0x0349_F8DE,
            &[0x48, 0x63, 0x4E, 0x18],
        ),
        (
            "FPendingPage::Memory handle double-deref in InstallReadyPages",
            0x0349_F8B8,
            &[0x48, 0x8B, 0x06, 0x4C, 0x8B, 0x30],
        ),
    ];

    for &(label, rva, expected) in anchors {
        let file_off = rva_to_file_off(rva).unwrap_or_else(|| panic!("unmapped RVA 0x{rva:08X} for {label}"));
        f.seek(SeekFrom::Start(file_off)).unwrap();
        let mut actual = vec![0u8; expected.len()];
        f.read_exact(&mut actual).unwrap();
        assert_eq!(
            actual.as_slice(),
            expected,
            "machine-code mismatch at 0x{rva:08X} ({label})"
        );
    }
}

#[test]
fn octahedral_normal_all_8_octants_and_tangent_orthogonality() {
    let directions: &[[f32; 3]] = &[
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [0.57735026, 0.57735026, 0.57735026],
        [-0.57735026, 0.57735026, 0.57735026],
        [0.57735026, -0.57735026, 0.57735026],
        [-0.57735026, -0.57735026, 0.57735026],
        [0.57735026, 0.57735026, -0.57735026],
        [-0.57735026, 0.57735026, -0.57735026],
        [0.57735026, -0.57735026, -0.57735026],
        [-0.57735026, -0.57735026, -0.57735026],
    ];
    for &dir in directions {
        let (ox, oy) = encode_octahedral_normal(dir, 9);
        let dec = decode_octahedral_normal(ox, oy, 9);
        let len = (dec[0] * dec[0] + dec[1] * dec[1] + dec[2] * dec[2]).sqrt();
        assert!((len - 1.0).abs() < 1e-5, "non-unit normal {dec:?}");
        let dot = dec[0] * dir[0] + dec[1] * dir[1] + dec[2] * dir[2];
        assert!(
            dot > 0.999,
            "octahedral normal mismatch for {dir:?}: got {dec:?} (dot={dot})"
        );

        for &(ang, neg) in &[(0u32, false), (17, true), (45, false)] {
            let t = decode_tangent_from_normal(dec, ang, 6, neg);
            let t_len = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
            assert!((t_len - 1.0).abs() < 1e-5);
            let ortho = dec[0] * t[0] + dec[1] * t[1] + dec[2] * t[2];
            assert!(ortho.abs() < 1e-4, "tangent not orthogonal: dot={ortho}");
            assert_eq!(t[3], if neg { -1.0 } else { 1.0 });
        }
    }
}

#[test]
fn fast_path_three_material_ranges_and_fallback_smooth_normals() {
    // Fast-path 3-material cluster (mat0=1 len 2, mat1=4 len 1, mat2=7 remainder 1) with normal_bits=0
    // to prove fallback smooth normal synthesis and 3-section merge.
    let mat_enc = 1u32 | (4u32 << 6) | (7u32 << 12) | (2u32 << 18) | (1u32 << 25);
    let page = build_synthetic_nanite_page(
        false, // raw PageDiskData without FFixupChunk prefix
        &[SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [8, 8, 8],
            pos_precision: 2,
            q_positions: vec![[0, 0, 0], [20, 0, 0], [20, 20, 0], [0, 20, 0], [10, 10, 20]],
            normals: vec![[0.0, 0.0, 1.0]; 5],
            normal_bits: 0, // force smooth normal fallback!
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: UvRange {
                min: [0, 0],
                gap_start: [999, 999],
                gap_length: [0, 0],
                precision: 8,
                num_bits: [8, 8],
            },
            q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128], [64, 64]],
            uv1_range: None,
            q_uv1: None,
            triangles: vec![[0, 1, 4], [1, 2, 4], [2, 3, 4], [3, 0, 4]],
            use_strip: false,
            bits_per_index: 4,
            lod_error: 0.0,
            edge_length: 2.0,
            flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            material_encoding: mat_enc,
            material_table_entries: Vec::new(),
            extra_uv_channels: Vec::new(),
        }],
    );
    let clusters = decode_nanite_page(&page, 2, 0, 0.0).unwrap();
    assert_eq!(clusters.len(), 1);
    assert_eq!(clusters[0].material_ranges.len(), 3);
    assert_eq!(
        clusters[0].material_ranges[0],
        NaniteMaterialRange {
            tri_start: 0,
            tri_length: 2,
            material_slot: 1
        }
    );
    assert_eq!(
        clusters[0].material_ranges[1],
        NaniteMaterialRange {
            tri_start: 2,
            tri_length: 1,
            material_slot: 4
        }
    );
    assert_eq!(
        clusters[0].material_ranges[2],
        NaniteMaterialRange {
            tri_start: 3,
            tri_length: 1,
            material_slot: 7
        }
    );

    // Apex vertex 4 smooth normal must point along Z axis (unit length).
    let apex_n = clusters[0].normals[4];
    assert!(apex_n[2].abs() > 0.99, "expected Z-aligned apex normal, got {apex_n:?}");

    let merged = merge_clusters_to_mesh(&clusters);
    assert_eq!(merged.sections.len(), 3);
    assert_eq!(merged.sections[0].material_index, 1);
    assert_eq!(merged.sections[0].num_triangles, 2);
    assert_eq!(merged.sections[1].material_index, 4);
    assert_eq!(merged.sections[1].num_triangles, 1);
    assert_eq!(merged.sections[2].material_index, 7);
    assert_eq!(merged.sections[2].num_triangles, 1);
}

#[test]
fn hierarchy_bvh_multi_level_lod_cut_and_cycle_guard() {
    let make_slice =
        |min_err: f32, max_parent_err: f32, child_ref: u32, is_leaf: bool, count: u32| HierarchyNodeSlice {
            lod_bounds: [0.0, 0.0, 0.0, 100.0],
            box_bounds_center: [0.0; 3],
            box_bounds_extent: [50.0; 3],
            min_lod_error: min_err,
            max_parent_lod_error: max_parent_err,
            child_start_reference: child_ref,
            resource_page_range_key: 0,
            misc2_word1: if is_leaf { (count << 1) | 1 } else { 0 },
            misc2_word2: 0,
        };
    let disabled = HierarchyNodeSlice {
        lod_bounds: [0.0; 4],
        box_bounds_center: [0.0; 3],
        box_bounds_extent: [-1.0; 3],
        min_lod_error: 0.0,
        max_parent_lod_error: 0.0,
        child_start_reference: u32::MAX,
        resource_page_range_key: 0,
        misc2_word1: 0,
        misc2_word2: 0,
    };

    // Node 0 (root): child 0 -> internal node 1 (parent_err 8.0), child 1 -> coarse leaf (page 0, cluster 0, parent_err 12.0)
    // Node 1 (fine): child 0 -> fine leaf (page 1, cluster 2, count 3, parent_err 2.0)
    let nodes = vec![
        PackedHierarchyNode {
            children: [
                make_slice(0.0, 8.0, 1, false, 0),
                make_slice(2.0, 12.0, 0, true, 1),
                disabled,
                disabled,
            ],
        },
        PackedHierarchyNode {
            children: [
                make_slice(0.0, 2.0, (1 << 8) | 2, true, 3),
                disabled,
                disabled,
                disabled,
            ],
        },
    ];

    // Near (target 0.5): selects both fine leaf (page 1, cluster 2, count 3) and coarse sibling.
    let near_refs = select_hierarchy_clusters(&nodes, 0, 0.5);
    assert_eq!(near_refs.len(), 2);
    assert!(near_refs
        .iter()
        .any(|r| r.page_index == 1 && r.first_cluster == 2 && r.num_clusters == 3));

    // Mid/far (target 5.0): skips fine leaf (max_parent_err 2.0 <= 5.0), keeps coarse sibling (12.0 > 5.0).
    let far_refs = select_hierarchy_clusters(&nodes, 0, 5.0);
    assert_eq!(far_refs.len(), 1);
    assert_eq!(far_refs[0].page_index, 0);

    // Corrupted cyclic hierarchy (node 0 -> node 0) must terminate safely.
    let cyclic = vec![PackedHierarchyNode {
        children: [make_slice(0.0, 10.0, 0, false, 0), disabled, disabled, disabled],
    }];
    let cyc_refs = select_hierarchy_clusters(&cyclic, 0, 0.0);
    assert!(cyc_refs.is_empty());
}

#[test]
fn multi_root_page_decode_and_streaming_state_20b_stride() {
    const BASE: u64 = 0x20_0000;
    const MESH: u64 = BASE;
    const RENDER_DATA: u64 = BASE + 0x100;
    const NANITE_RES: u64 = BASE + 0x200;
    const PAGE_STATES: u64 = BASE + 0x500;
    const ROOT_DATA: u64 = BASE + 0x800;

    let make_tri_page = |x_offset: i32, mat_slot: u32| {
        build_synthetic_nanite_page(
            true,
            &[SynthClusterSpec {
                pos_start: [x_offset, 0, 0],
                pos_bits: [6, 6, 6],
                pos_precision: 2,
                q_positions: vec![[0, 0, 0], [4, 0, 0], [0, 4, 0]],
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
                q_uv0: vec![[0, 0], [255, 0], [0, 255]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 2]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 0.0,
                edge_length: 1.0,
                flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                material_encoding: mat_slot,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        )
    };

    let p0 = make_tri_page(0, 0);
    let p1 = make_tri_page(40, 3);
    let total_root = p0.len() + p1.len();
    let mut buf = vec![0u8; 0x3000];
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
    write_at(&mut buf, ROOT_DATA, &p0);
    write_at(&mut buf, ROOT_DATA + p0.len() as u64, &p1);

    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
        &ROOT_DATA.to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
        &(total_root as u32).to_le_bytes(),
    );
    write_at(
        &mut buf,
        NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
        &(total_root as u32).to_le_bytes(),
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
        &2u32.to_le_bytes(),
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

    // State 0 (stride 20B)
    write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
    write_at(&mut buf, PAGE_STATES + 4, &(p0.len() as u32).to_le_bytes());
    write_at(&mut buf, PAGE_STATES + 8, &((p0.len() - 52) as u32).to_le_bytes());
    // State 1 (at +20 = +0x14)
    let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
    write_at(&mut buf, s1, &(p0.len() as u32).to_le_bytes());
    write_at(&mut buf, s1 + 4, &(p1.len() as u32).to_le_bytes());
    write_at(&mut buf, s1 + 8, &((p1.len() - 52) as u32).to_le_bytes());

    let mem = SliceMemory::new(BASE, &buf);
    let mesh = decode_static_mesh_nanite(&mem, MESH, 0.0).unwrap();
    assert_eq!(mesh.positions.len(), 6);
    assert_eq!(mesh.indices.len(), 6);
    assert_eq!(mesh.sections.len(), 2);
    assert_eq!(mesh.sections[0].material_index, 0);
    assert_eq!(mesh.sections[1].material_index, 3);
    // Page 1 vertex 0 at PosStart.x = 40, prec = 2 -> 40 / 4 = 10.0
    assert!((mesh.positions[3][0] - 10.0).abs() < 1e-5);
    assert_eq!(mesh.root_pages_decoded, 2);
    assert_eq!(mesh.streamable_pages_decoded, 0);
}

#[test]
fn streamable_pages_leaf_decode_prevents_parent_child_duplication_and_preserves_material_slots() {
    const BASE: u64 = 0x30_0000;
    const MESH: u64 = BASE;
    const RENDER_DATA: u64 = BASE + 0x100;
    const NANITE_RES: u64 = BASE + 0x200;
    const PAGE_STATES: u64 = BASE + 0x500;
    const OWNED_BULK: u64 = BASE + 0x600;
    const MAPPED_REGION: u64 = BASE + 0x640;
    const ROOT_DATA: u64 = BASE + 0x800;
    const STREAM_DATA: u64 = BASE + 0x2000;

    let make_uv = || UvRange {
        min: [0, 0],
        gap_start: [999, 999],
        gap_length: [0, 0],
        precision: 8,
        num_bits: [8, 8],
    };

    // Page 0 (RootData):
    //   - Cluster 0: coarse ROOT_LEAF parent (NOT FULL_LEAF, lod_error = 2.5, 1 tri, slot 0 bark)
    //   - Cluster 1: fine ROOT_LEAF | FULL_LEAF detail that stays in root (lod_error = 0.0, 1 tri, slot 0 bark)
    let root_page = build_synthetic_nanite_page(
        true,
        &[
            SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_bits: [8, 8, 8],
                pos_precision: 2,
                q_positions: vec![[0, 0, 0], [40, 0, 0], [0, 40, 0]],
                normals: vec![[0.0, 0.0, 1.0]; 3],
                normal_bits: 8,
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: make_uv(),
                q_uv0: vec![[0, 0], [255, 0], [0, 255]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 2]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 2.5,
                edge_length: 8.0,
                flags: offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, // parent replaced by streaming leaf!
                material_encoding: 0,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            },
            SynthClusterSpec {
                pos_start: [100, 0, 0],
                pos_bits: [8, 8, 8],
                pos_precision: 2,
                q_positions: vec![[0, 0, 0], [16, 0, 0], [0, 16, 0]],
                normals: vec![[0.0, 0.0, 1.0]; 3],
                normal_bits: 8,
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: make_uv(),
                q_uv0: vec![[0, 0], [128, 0], [0, 128]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 2]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 0.0,
                edge_length: 1.0,
                flags: offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                material_encoding: 0, // bark slot 0
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            },
        ],
    );

    // Page 1 (StreamablePages): fine STREAMING_LEAF | FULL_LEAF child replacing Page 0 Cluster 0!
    // Has 2 material slots: bark trunk (slot 0, 2 tris) + palm leaf fronds (slot 1, 2 tris).
    let stream_page = build_synthetic_nanite_page(
        true,
        &[SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [8, 8, 8],
            pos_precision: 2,
            q_positions: vec![[0, 0, 0], [20, 0, 0], [40, 0, 0], [0, 20, 0], [20, 20, 12], [0, 40, 8]],
            normals: vec![[0.0, 0.0, 1.0]; 6],
            normal_bits: 8,
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: make_uv(),
            q_uv0: vec![[0, 0], [128, 0], [255, 0], [0, 128], [128, 128], [0, 255]],
            uv1_range: None,
            q_uv1: None,
            triangles: vec![[0, 1, 3], [1, 4, 3], [1, 2, 4], [3, 4, 5]],
            use_strip: false,
            bits_per_index: 4,
            lod_error: 0.0,
            edge_length: 1.0,
            flags: offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            // Fast-path: mat0=0 (len 2, bark), mat1=1 (len 2, fronds)
            material_encoding: (1u32 << 6) | (2u32 << 18) | (2u32 << 25),
            material_table_entries: Vec::new(),
            extra_uv_channels: Vec::new(),
        }],
    );

    let mut buf = vec![0u8; 0x4000];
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
    write_at(&mut buf, ROOT_DATA, &root_page);
    write_at(&mut buf, STREAM_DATA, &stream_page);

    // RootData TArray<u8>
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

    // StreamablePages (FByteBulkData at +0x10) using FOwnedBulkDataPtr -> MappedRegion -> MappedPtr!
    write_at(
        &mut buf,
        OWNED_BULK + offsets::FOWNED_BULK_DATA_ALLOCATED_PTR,
        &0u64.to_le_bytes(),
    );
    write_at(
        &mut buf,
        OWNED_BULK + offsets::FOWNED_BULK_DATA_MAPPED_REGION,
        &MAPPED_REGION.to_le_bytes(),
    );
    write_at(
        &mut buf,
        MAPPED_REGION + offsets::IMAPPED_FILE_REGION_MAPPED_PTR,
        &STREAM_DATA.to_le_bytes(),
    );

    let bulk_base = NANITE_RES + offsets::FRESOURCES_STREAMABLE_PAGES;
    write_at(
        &mut buf,
        bulk_base + offsets::FBULKDATA_DATA_PTR,
        &OWNED_BULK.to_le_bytes(),
    );
    let stream_sz_bytes = (stream_page.len() as u64).to_le_bytes();
    write_at(&mut buf, bulk_base + offsets::FBULKDATA_SIZE_5B, &stream_sz_bytes[..5]);
    write_at(
        &mut buf,
        bulk_base + offsets::FBULKDATA_FLAGS,
        &offsets::FBULKDATA_FLAG_OWNED_PTR.to_le_bytes(),
    );

    // PageStreamingStates (2 pages: page 0 = root, page 1 = streamable)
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
    // State 0
    write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
    write_at(&mut buf, PAGE_STATES + 4, &(root_page.len() as u32).to_le_bytes());
    write_at(
        &mut buf,
        PAGE_STATES + 8,
        &((root_page.len() - 52) as u32).to_le_bytes(),
    );
    // State 1
    let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
    write_at(&mut buf, s1, &0u32.to_le_bytes());
    write_at(&mut buf, s1 + 4, &(stream_page.len() as u32).to_le_bytes());
    write_at(&mut buf, s1 + 8, &((stream_page.len() - 52) as u32).to_le_bytes());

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

    let mem = SliceMemory::new(BASE, &buf);
    let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
    assert!(meta.has_resident_root_data());
    assert!(meta.has_resident_streamable_pages());
    assert_eq!(meta.streamable_pages_data_ptr, STREAM_DATA);
    assert_eq!(meta.streamable_pages_size, stream_page.len() as u64);

    // Near camera (target_lod_error = 0.0): MUST select ONLY FULL_LEAF clusters:
    // Page 0 Cluster 1 (1 tri, slot 0) + Page 1 Cluster 0 (2 tris slot 0 + 2 tris slot 1) = 5 tris!
    // Coarse parent Page 0 Cluster 0 (1 tri) MUST NOT be double-drawn!
    let near = decode_static_mesh_nanite(&mem, MESH, 0.0).unwrap();
    assert_eq!(near.root_pages_decoded, 1);
    assert_eq!(near.streamable_pages_decoded, 1);
    assert_eq!(near.selected_cluster_count, 2);
    assert_eq!(near.indices.len() / 3, 5);
    assert_eq!(near.sections.len(), 2);
    assert_eq!(near.sections[0].material_index, 0);
    assert_eq!(near.sections[0].num_triangles, 3); // 1 root leaf + 2 streaming bark tris
    assert_eq!(near.sections[1].material_index, 1);
    assert_eq!(near.sections[1].num_triangles, 2); // 2 streaming frond tris

    // Far camera (target_lod_error = 3.0): selects ONLY the coarse parent tier (lod_error = 2.5 -> 1 tri).
    let far = decode_static_mesh_nanite(&mem, MESH, 3.0).unwrap();
    assert_eq!(far.selected_cluster_count, 1);
    assert_eq!(far.indices.len() / 3, 1);

    // Now clear StreamablePages pointer (simulate unstreamed bulk data): MUST fall back cleanly
    // to RootData pages including Page 0 Cluster 0 (ROOT_LEAF) + Cluster 1 (FULL_LEAF) = 2 tris!
    write_at(&mut buf, bulk_base + offsets::FBULKDATA_DATA_PTR, &0u64.to_le_bytes());
    let root_only_mem = SliceMemory::new(BASE, &buf);
    let root_only = decode_static_mesh_nanite(&root_only_mem, MESH, 0.0).unwrap();
    assert_eq!(root_only.root_pages_decoded, 1);
    assert_eq!(root_only.streamable_pages_decoded, 0);
    assert_eq!(root_only.selected_cluster_count, 2);
    assert_eq!(root_only.indices.len() / 3, 2);
}
