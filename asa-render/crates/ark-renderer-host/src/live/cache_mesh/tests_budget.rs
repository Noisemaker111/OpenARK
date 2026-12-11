use super::*;
use ark_ue_bridge::live_mesh::nanite::{offsets as noff, zigzag_encode, UvRange};

use ark_ue_bridge::SliceMemory;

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

#[test]
fn adaptive_nanite_lod_error_and_vram_budget_prevent_8gb_gpu_oom() {
    use ark_ue_bridge::live_mesh::nanite::NaniteBounds;

    // 1. Small mesh (<= 28k tris) keeps full leaf detail (target_lod_error = 0.0), while a
    //    500k-tri Megascans cliff computes a crisp positive initial LOD error target.
    let make_meta = |input_tris: u32, radius_cm: f32| NaniteResourcesMeta {
        render_data_ptr: 0x1000,
        resources_ptr: 0x2000,
        root_data_ptr: 0x3000,
        root_data_len: 1024,
        streamable_pages_ptr: 0,
        streamable_pages_data_ptr: 0,
        streamable_pages_size: 0,
        streamable_pages_flags: 0,
        hierarchy_nodes_ptr: 0,
        hierarchy_nodes_num: 0,
        hierarchy_root_offsets_ptr: 0,
        hierarchy_root_offsets_num: 0,
        page_streaming_states_ptr: 0x4000,
        page_streaming_states_num: 1,
        page_dependencies_ptr: 0,
        page_dependencies_num: 0,
        page_range_lookup_ptr: 0,
        page_range_lookup_num: 0,
        mesh_bounds: NaniteBounds {
            origin: [0.0; 3],
            box_extent: [radius_cm; 3],
            sphere_radius: radius_cm,
        },
        num_root_pages: 1,
        position_precision: 2,
        normal_precision: 8,
        tangent_precision: 0,
        num_input_triangles: input_tris,
        num_clusters: 100,
        num_input_vertices: input_tris,
        num_input_meshes: 1,
        num_input_texcoords: 1,
        resource_flags: 0,
        voxel_materials_mask: 0,
        runtime_resource_id: 1,
        hierarchy_offset: 0,
        root_page_index: 0,
        num_resident_clusters: 100,
        persistent_hash: 0,
    };
    assert_eq!(
        adaptive_nanite_near_error(Some(&make_meta(12_000, 150.0)), NANITE_NEAR_TRI_BUDGET),
        0.0
    );
    let cliff_err = adaptive_nanite_near_error(Some(&make_meta(500_000, 600.0)), NANITE_NEAR_TRI_BUDGET);
    assert!(
        cliff_err > 1.0 && cliff_err <= 16.0,
        "500k-tri cliff must start at a positive adaptive LOD error (got {cliff_err})"
    );

    // 2. NaniteVramBudget enforces the hard cap, tightens near triangle budget below 25%
    //    headroom, disables optional far-LOD caching under pressure, and fails closed at cap.
    let budget = NaniteVramBudget::new(16 * 1024 * 1024); // 16 MiB test budget
    assert_eq!(budget.near_tri_budget(), Some(NANITE_NEAR_TRI_BUDGET));
    assert!(budget.allow_far_lod());

    assert!(budget.try_reserve(14_680_064)); // 2 MiB (12.5%) remaining -> tightened budget!
    assert_eq!(budget.near_tri_budget(), Some(NANITE_NEAR_TIGHT_TRI_BUDGET));
    assert!(!budget.allow_far_lod());

    assert!(!budget.try_reserve(3_000_000)); // exceeds 16 MiB cap -> rejected without mutating!
    assert_eq!(budget.used_bytes(), 14_680_064);

    assert!(budget.try_reserve(1_900_000)); // only ~193 KiB left (< 256 KiB floor) -> exhausted!
    assert_eq!(budget.near_tri_budget(), None);

    budget.release(1_900_000);
    assert_eq!(budget.used_bytes(), 14_680_064);
    budget.reset();
    assert_eq!(budget.used_bytes(), 0);
    assert_eq!(budget.budget_bytes(), 16 * 1024 * 1024);

    // 3. Budget-fitting ladder climbs from coarse/fine tiers and fails closed to fallback LOD
    //    once total Nanite VRAM is exhausted.
    const BASE: u64 = 0x70_0000;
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
            0,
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
    // Zero VRAM budget -> cleanly skips Nanite decode and falls back to 1-tri LODResources!
    let zero_budget = NaniteVramBudget::new(0);
    let fb = resolve_static_mesh_lods_with_decoder(
        &mem,
        0,
        MESH,
        "SM_Cliff_Huge",
        NaniteDecodeMode::PreferRicher,
        &counters,
        &zero_budget,
        |_, _, _, _, _| None,
    )
    .expect("exhausted Nanite VRAM budget must fail closed to LODResources fallback");
    assert!(!fb.used_nanite);
    assert_eq!(fb.near_mesh.indices.len() / 3, 1);
    assert_eq!(counters.snapshot().nanite_fallback_count, 1);

    // Tight budget that fits ONLY the 2-tri coarse cut (4 verts*48 + 6 idx*4 = 216 B) and NOT
    // the 4-tri fine cut (6 verts*48 + 12 idx*4 = 336 B) -> ladder climbs to lod_error=2.5!
    let tight_budget = NaniteVramBudget::new(256);
    let coarse = resolve_static_mesh_lods_with_decoder(
        &mem,
        0,
        MESH,
        "SM_Cliff_Tight",
        NaniteDecodeMode::PreferRicher,
        &counters,
        &tight_budget,
        |_, _, _, _, _| None,
    )
    .expect("tight Nanite VRAM budget must climb error ladder to coarse 2-tri cut");
    assert!(coarse.used_nanite);
    assert_eq!(coarse.near_mesh.indices.len() / 3, 2);
}

#[test]
fn budgeted_328_nanite_meshes_fit_within_512mib_vram_with_zero_fallbacks() {
    assert!(
        NANITE_NEAR_TRI_BUDGET <= 32_768,
        "near Nanite budget must be <= 32,768 tris (got {NANITE_NEAR_TRI_BUDGET})"
    );
    assert!(
        NANITE_NEAR_TIGHT_TRI_BUDGET <= 12_288,
        "tight Nanite budget must be <= 12,288 tris (got {NANITE_NEAR_TIGHT_TRI_BUDGET})"
    );
    assert!(
        NANITE_FAR_TRI_BUDGET <= 3_072,
        "far Nanite budget must be <= 3,072 tris (got {NANITE_FAR_TRI_BUDGET})"
    );

    // Simulate 328 unique Island Nanite meshes (UltimateRock_06, UltimateRock_04,
    // SM_MediumRock_01, BigPalm_SM, etc.) where each mesh decodes at the active per-mesh
    // near/tight + far triangle ceiling (~0.75 verts/tri × 48 B + 3 idx × 4 B = 48 B/tri).
    let cap_bytes = DEFAULT_NANITE_VRAM_BUDGET_MB * 1024 * 1024;
    let budget = NaniteVramBudget::new(cap_bytes);
    let mut decoded_count = 0usize;
    let mut total_near_tris = 0usize;
    for i in 0..328usize {
        let near_tris = if budget.remaining_bytes().saturating_mul(4) < budget.budget_bytes() {
            NANITE_NEAR_TIGHT_TRI_BUDGET
        } else {
            NANITE_NEAR_TRI_BUDGET
        };
        let far_tris = NANITE_FAR_TRI_BUDGET;
        let near_verts = (near_tris * 3) / 4;
        let far_verts = (far_tris * 3) / 4;
        let mesh_bytes =
            mesh_gpu_vram_bytes(near_verts, near_tris * 3).saturating_add(mesh_gpu_vram_bytes(far_verts, far_tris * 3));
        assert!(
            budget.try_reserve(mesh_bytes),
            "mesh #{i} ({near_tris} near tris, {mesh_bytes} B) exhausted 512 MiB budget early at {} B",
            budget.used_bytes()
        );
        decoded_count += 1;
        total_near_tris += near_tris;
    }
    assert_eq!(
        decoded_count, 328,
        "all 328/328 Nanite meshes must fit with zero fallbacks"
    );
    assert!(
        budget.used_bytes() <= cap_bytes,
        "total VRAM {} B must stay <= {} B",
        budget.used_bytes(),
        cap_bytes
    );
    assert!(
        total_near_tris <= 9_000_000,
        "total scene near tris ({total_near_tris}) must be far below old 12.1M blowup"
    );
}

#[test]
fn nanite_audit_meta_classifies_iostore_decoded_meshes_as_leaf_pages_not_root_only() {
    let mesh_ptr_iostore = 0x0000_7777_0000_1001u64;
    let mesh_ptr_root_only = 0x0000_7777_0000_1002u64;
    let mesh_ptr_single_root = 0x0000_7777_0000_1003u64;

    let make_hdr = |total_pages: u32, root_pages: u32, cpu_stream_ptr: u64| -> NaniteResourcesMeta {
        NaniteResourcesMeta {
            render_data_ptr: 0x08_0000,
            resources_ptr: 0x09_0000,
            root_data_ptr: 0x10_0000,
            root_data_len: 4096,
            streamable_pages_ptr: 0x09_0048,
            streamable_pages_data_ptr: cpu_stream_ptr,
            streamable_pages_size: if cpu_stream_ptr != 0 { 65536 } else { 0 },
            streamable_pages_flags: 0,
            hierarchy_nodes_ptr: 0,
            hierarchy_nodes_num: 0,
            hierarchy_root_offsets_ptr: 0,
            hierarchy_root_offsets_num: 0,
            page_streaming_states_ptr: 0x20_0000,
            page_streaming_states_num: total_pages,
            page_dependencies_ptr: 0,
            page_dependencies_num: 0,
            page_range_lookup_ptr: 0,
            page_range_lookup_num: 0,
            mesh_bounds: ark_ue_bridge::live_mesh::nanite::NaniteBounds {
                origin: [0.0; 3],
                box_extent: [100.0; 3],
                sphere_radius: 173.2,
            },
            num_root_pages: root_pages,
            position_precision: 2,
            normal_precision: 0,
            tangent_precision: 0,
            num_input_triangles: 120_000,
            num_clusters: 960,
            num_input_vertices: 80_000,
            num_input_meshes: 1,
            num_input_texcoords: 1,
            resource_flags: 0,
            voxel_materials_mask: 0,
            runtime_resource_id: 1,
            hierarchy_offset: 0,
            root_page_index: 0,
            num_resident_clusters: 96,
            persistent_hash: 0xABCD_1234,
        }
    };

    // 1. IoStore-decoded mesh: CPU StreamablePages.Data == 0, but streamable_pages_decoded == 3 -> NaniteLeafPages!
    record_nanite_mesh_audit_meta(
        mesh_ptr_iostore,
        NaniteMeshAuditMeta {
            used_nanite: true,
            root_pages_decoded: 1,
            streamable_pages_decoded: 3,
            clusters_decoded: 96,
            tris_decoded: 12_288,
            fallback_reason: None,
        },
    );
    let hdr_iostore = make_hdr(12, 1, 0);
    let (src_io, reason_io) = classify_nanite_mesh_audit_source(
        lookup_nanite_mesh_audit_meta(mesh_ptr_iostore),
        &hdr_iostore,
        12_288,
        328,
    );
    assert_eq!(
        src_io,
        MeshGeometrySource::NaniteLeafPages,
        "IoStore-decoded streaming pages must report NaniteLeafPages even when CPU StreamablePages.Data == 0"
    );
    assert!(reason_io.is_none());

    // 2. Truly root-only mesh: 12 total pages, 0 streaming pages decoded -> NaniteRootOnly!
    record_nanite_mesh_audit_meta(
        mesh_ptr_root_only,
        NaniteMeshAuditMeta {
            used_nanite: true,
            root_pages_decoded: 1,
            streamable_pages_decoded: 0,
            clusters_decoded: 16,
            tris_decoded: 1_800,
            fallback_reason: None,
        },
    );
    let (src_root, _) = classify_nanite_mesh_audit_source(
        lookup_nanite_mesh_audit_meta(mesh_ptr_root_only),
        &hdr_iostore,
        1_800,
        328,
    );
    assert_eq!(src_root, MeshGeometrySource::NaniteRootOnly);

    // 3. Complete single-page root mesh (total_pages == root_pages == 1) -> NaniteLeafPages!
    record_nanite_mesh_audit_meta(
        mesh_ptr_single_root,
        NaniteMeshAuditMeta {
            used_nanite: true,
            root_pages_decoded: 1,
            streamable_pages_decoded: 0,
            clusters_decoded: 24,
            tris_decoded: 2_400,
            fallback_reason: None,
        },
    );
    let hdr_single = make_hdr(1, 1, 0);
    let (src_single, reason_single) = classify_nanite_mesh_audit_source(
        lookup_nanite_mesh_audit_meta(mesh_ptr_single_root),
        &hdr_single,
        2_400,
        328,
    );
    assert_eq!(src_single, MeshGeometrySource::NaniteLeafPages);
    assert!(reason_single.is_none());

    // 4. Stage 3C.3: failed budgeted decode records its exact
    // `NaniteFallbackReason` Display token; classify must surface it verbatim
    // instead of the generic "fell back to classic LODResources" string.
    let exact = NaniteFallbackReason::NoResidentPages {
        root_data_len: 0,
        streamable_pages_data_ptr: 0,
        streamable_pages_size: 0,
        streamable_pages_flags: 0,
        page_streaming_states_num: 12,
        num_root_pages: 1,
        runtime_resource_id: 7,
        root_page_index: 0,
        resource_flags: 0,
    }
    .to_string();
    let (src_fb, reason_fb) = classify_nanite_mesh_audit_source(
        Some(NaniteMeshAuditMeta {
            used_nanite: false,
            root_pages_decoded: 0,
            streamable_pages_decoded: 0,
            clusters_decoded: 0,
            tris_decoded: 0,
            fallback_reason: Some(exact.clone()),
        }),
        &hdr_iostore,
        12_288,
        328,
    );
    assert_eq!(src_fb, MeshGeometrySource::Lod0Fallback);
    assert_eq!(reason_fb.as_deref(), Some(exact.as_str()));
    assert!(exact.starts_with("no_root_data_or_streamable_pages:"));
}

#[test]
fn decode_nanite_within_budget_rejects_over_tri_budget_even_with_spare_vram() {
    let make_decoded = |tris: usize| -> DecodedNaniteMesh {
        DecodedNaniteMesh {
            positions: vec![[0.0; 3]; tris + 2],
            normals: vec![[0.0, 0.0, 1.0]; tris + 2],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; tris + 2],
            uv0: vec![[0.0; 2]; tris + 2],
            uv1: None,
            indices: vec![0u32; tris * 3],
            sections: Vec::new(),
            source_cluster_count: (tris / 64).max(1),
            selected_cluster_count: (tris / 64).max(1),
            root_pages_decoded: 1,
            streamable_pages_decoded: 2,
            min_lod_error: 0.5,
            max_lod_error: 1.0,
        }
    };
    let empty_mem = SliceMemory::new(0x10_0000, &[0u8; 64]);

    // Even with 512 MiB free VRAM, a decoder that ignores tri_budget and returns 119k tris
    // must be rejected cleanly instead of blowing up GPU time to 63.5 ms!
    let (rejected, _) = decode_nanite_within_budget(
        &empty_mem,
        0,
        0,
        true,
        0.5,
        NANITE_NEAR_TRI_BUDGET,
        512 * 1024 * 1024,
        NANITE_NEAR_ERROR_LADDER,
        false,
        &mut |_, _, _, _, _| Some(make_decoded(119_000)),
    );
    assert!(
        rejected.is_none(),
        "decode_nanite_within_budget must strictly reject meshes exceeding tri_budget"
    );

    // When the decoder honors tri_budget (14,000 <= 16,384 NANITE_NEAR_TRI_BUDGET), it is accepted immediately on attempt 1!
    let mut calls = 0usize;
    let (accepted_opt, used_io) = decode_nanite_within_budget(
        &empty_mem,
        0,
        0,
        true,
        0.5,
        NANITE_NEAR_TRI_BUDGET,
        512 * 1024 * 1024,
        NANITE_NEAR_ERROR_LADDER,
        false,
        &mut |_, _, _, _, cap| {
            calls += 1;
            Some(make_decoded(cap.min(14_000)))
        },
    );
    let accepted = accepted_opt.expect("budget-compliant cut must be accepted");
    assert!(used_io);
    assert_eq!(calls, 1);
    assert_eq!(accepted.indices.len() / 3, 14_000);
}
