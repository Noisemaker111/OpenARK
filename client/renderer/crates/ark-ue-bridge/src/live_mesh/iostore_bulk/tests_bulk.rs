//! IoStore bulk-descriptor, Nanite leaf-page and VT chunk tests.

use super::tests_support::*;
use super::*;
use crate::live_mesh::material_vt::{
    self, decode_mip_to_rgba8, VirtualTextureInfo, MIP_BULK_DATA, PLATFORM_DATA_VT_DATA, TEX2D_PLATFORM_DATA,
    VT_CHUNKS, VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP, VT_CHUNK_SIZE_IN_BYTES, VT_TILE_INDEX_PER_CHUNK,
    VT_TILE_INDEX_PER_MIP, VT_TILE_OFFSET_IN_CHUNK,
};
use crate::live_mesh::nanite::{self, merge_clusters_to_mesh, PageStreamingState};
use crate::live_mesh::PixelFormatKind;
use crate::SliceMemory;

#[test]
fn bulk_data_descriptor_reads_ue583_layout_and_handles_invalid_offset() {
    const BASE: u64 = 0x0000_0001_0000_0000;
    let mut mem = vec![0u8; 0x100];
    let bulk_addr = BASE + 0x20;
    let cid = IoChunkId::new(0x1122_3344_5566_7788, 0, IoChunkType::OptionalBulkData);

    write_5b_le(
        &mut mem,
        BASE,
        bulk_addr + nanite::offsets::FBULKDATA_SIZE_5B,
        0x0001_2345,
    );
    write_5b_le(
        &mut mem,
        BASE,
        bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B,
        0x0000_8000,
    );
    write_bytes_at(&mut mem, BASE, bulk_addr + nanite::offsets::FBULKDATA_LOCK_STATUS, &[1]);
    write_bytes_at(
        &mut mem,
        BASE,
        bulk_addr + nanite::offsets::FBULKDATA_FLAGS,
        &(format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE | format::BULKDATA_OPTIONAL_PAYLOAD).to_le_bytes(),
    );
    write_bytes_at(&mut mem, BASE, bulk_addr + format::FBULKDATA_CHUNK_ID, &cid.raw);

    let reader = SliceMemory::new(BASE, &mem);
    let desc = BulkDataDescriptor::read_from_memory(&reader, bulk_addr).expect("parse bulk");
    assert_eq!(desc.bulk_size, 0x0001_2345);
    assert_eq!(desc.bulk_offset, Some(0x0000_8000));
    assert_eq!(desc.lock_status, 1);
    assert!(desc.is_optional_payload());
    assert!(desc.has_iostore_location());
    assert_eq!(desc.chunk_id, cid);

    // Verify 40-bit INDEX_NONE (0xFF_FFFF_FFFF) decodes as None and fails has_iostore_location().
    write_5b_le(
        &mut mem,
        BASE,
        bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B,
        format::FBULKDATA_OFFSET_INVALID,
    );
    let reader2 = SliceMemory::new(BASE, &mem);
    let desc2 = BulkDataDescriptor::read_from_memory(&reader2, bulk_addr).expect("parse bulk2");
    assert_eq!(desc2.bulk_offset, None);
    assert!(!desc2.has_iostore_location());
}

#[test]
fn nanite_streamable_leaf_page_slicing_and_decode() {
    let leaf_page = build_synthetic_nanite_page(
        24,
        0.05,
        nanite::offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | nanite::offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF,
        7,
        2,
    );
    let leaf_size = leaf_page.len() as u32;

    // Place leaf_page inside a larger .ubulk chunk at BulkDataOffset(512) + PageBulkOffset(256)
    let mut ubulk_payload = vec![0xCCu8; 512 + 256 + leaf_page.len() + 128];
    ubulk_payload[768..768 + leaf_page.len()].copy_from_slice(&leaf_page);

    let chunk_id = IoChunkId::new(0xBEEF_0042, 0, IoChunkType::BulkData);
    let mut builder = SyntheticContainerBuilder::new(4096);
    builder.add_chunk(chunk_id, ubulk_payload, 0);
    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

    let mut io = IoStoreBulkReader::new(4 * 1024 * 1024);
    io.mount_memory_container("nanite_ubulk", &utoc, ucas).expect("mount");

    let desc = BulkDataDescriptor::from_iostore(
        chunk_id,
        512,
        (256 + leaf_page.len()) as u64,
        format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE,
    );
    let page_state = PageStreamingState {
        bulk_offset: 256,
        bulk_size: leaf_size,
        page_size: leaf_size - 24,
        dependencies_start: 0,
        dependencies_num: 0,
        max_hierarchy_depth: 1,
        flags: 0,
    };

    let clusters = io
        .decode_nanite_leaf_page(&desc, &page_state, 4, 8, 0.0)
        .expect("decode leaf page from IoStore");
    assert_eq!(clusters.len(), 1);
    assert_eq!(clusters[0].positions.len(), 26);
    assert_eq!(clusters[0].indices.len(), 24 * 3);
    assert_eq!(clusters[0].material_ranges[0].material_slot, 2);

    let mesh = merge_clusters_to_mesh(&clusters);
    assert_eq!(mesh.sections.len(), 1);
    assert_eq!(mesh.sections[0].material_index, 2);
    assert_eq!(mesh.sections[0].num_triangles, 24);
}

#[test]
fn nanite_live_memory_plus_iostore_leaf_page_supersedes_coarse_root() {
    const BASE: u64 = 0x0000_0002_0000_0000;
    let root_page = build_synthetic_nanite_page(4, 4.0, nanite::offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, 1, 0);
    let leaf_page = build_synthetic_nanite_page(
        32,
        0.05,
        nanite::offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | nanite::offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF,
        1,
        0,
    );

    let chunk_id = IoChunkId::new(0xCAFE_1001, 0, IoChunkType::BulkData);
    let mut ubulk = vec![0x55u8; 128 + leaf_page.len()];
    ubulk[128..].copy_from_slice(&leaf_page);

    let mut builder = SyntheticContainerBuilder::new(4096);
    builder.add_chunk(chunk_id, ubulk, 0);
    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

    let mut io = IoStoreBulkReader::new(4 * 1024 * 1024);
    io.mount_memory_container("nanite_live", &utoc, ucas).expect("mount");

    // Build synthetic UStaticMesh -> FStaticMeshRenderData -> Nanite::FResources in SliceMemory
    // where RootData is CPU-resident (4 tris) and StreamablePages has Data == 0 (only in IoStore!).
    let mut mem = vec![0u8; 0x4000];
    let mesh_ptr = BASE + 0x100;
    let rd_ptr = BASE + 0x400;
    let res_ptr = BASE + 0x600;
    let root_buf_ptr = BASE + 0x1000;
    let states_ptr = BASE + 0x2000;

    write_bytes_at(
        &mut mem,
        BASE,
        mesh_ptr + nanite::offsets::USTATIC_MESH_RENDER_DATA,
        &rd_ptr.to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        rd_ptr + nanite::offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
        &res_ptr.to_le_bytes(),
    );

    // RootData TArray
    write_bytes_at(&mut mem, BASE, root_buf_ptr, &root_page);
    write_tarray(
        &mut mem,
        BASE,
        res_ptr + nanite::offsets::FRESOURCES_ROOT_DATA,
        root_buf_ptr,
        root_page.len() as u32,
    );

    // StreamablePages FByteBulkData (Data == 0, only BulkOffset/BulkSize/BulkChunkId set)
    let sp_addr = res_ptr + nanite::offsets::FRESOURCES_STREAMABLE_PAGES;
    write_5b_le(
        &mut mem,
        BASE,
        sp_addr + nanite::offsets::FBULKDATA_SIZE_5B,
        leaf_page.len() as u64,
    );
    write_5b_le(&mut mem, BASE, sp_addr + nanite::offsets::FBULKDATA_OFFSET_5B, 128);
    write_bytes_at(
        &mut mem,
        BASE,
        sp_addr + nanite::offsets::FBULKDATA_FLAGS,
        &format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
    );
    write_bytes_at(&mut mem, BASE, sp_addr + format::FBULKDATA_CHUNK_ID, &chunk_id.raw);

    // PageStreamingStates[2]: [0] = root, [1] = streaming leaf
    write_tarray(
        &mut mem,
        BASE,
        res_ptr + nanite::offsets::FRESOURCES_PAGE_STREAMING_STATES,
        states_ptr,
        2,
    );
    let write_state = |mem: &mut [u8], idx: u64, off: u32, sz: u32| {
        let a = states_ptr + idx * (nanite::offsets::FPAGE_STREAMING_STATE_STRIDE as u64);
        write_bytes_at(mem, BASE, a, &off.to_le_bytes());
        write_bytes_at(mem, BASE, a + 4, &sz.to_le_bytes());
        write_bytes_at(mem, BASE, a + 8, &(sz - 24).to_le_bytes());
    };
    write_state(&mut mem, 0, 0, root_page.len() as u32);
    write_state(&mut mem, 1, 0, leaf_page.len() as u32);

    // NumRootPages = 1, PositionPrecision = 4, NormalPrecision = 8, RuntimeResourceID = u32::MAX
    write_bytes_at(
        &mut mem,
        BASE,
        res_ptr + nanite::offsets::FRESOURCES_NUM_ROOT_PAGES,
        &1u32.to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        res_ptr + nanite::offsets::FRESOURCES_POSITION_PRECISION,
        &4i32.to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        res_ptr + nanite::offsets::FRESOURCES_NORMAL_PRECISION,
        &8i32.to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        res_ptr + nanite::offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
        &u32::MAX.to_le_bytes(),
    );

    let mem_reader = SliceMemory::new(BASE, &mem);
    let decoded = io
        .decode_static_mesh_nanite_with_iostore(&mem_reader, 0, mesh_ptr, 0.0)
        .expect("decode Nanite with IoStore leaf pages");

    assert_eq!(decoded.root_pages_decoded, 1);
    assert_eq!(decoded.streamable_pages_decoded, 1);
    // Must select ONLY the 32-tri streaming leaf cluster (not 32 + 4 double-drawn!)
    assert_eq!(decoded.indices.len() / 3, 32);
    assert_eq!(decoded.selected_cluster_count, 1);
}

#[test]
fn vt_high_res_512_to_2048_chunk_slicing_and_bc1_bc3_bc4_bc5_bc7_decoders() {
    struct VtCase {
        label: &'static str,
        dim: u32,
        fmt: PixelFormatKind,
        interior: Vec<u8>,
        gutter: Vec<u8>,
        expected_px: [u8; 4],
        ctype: IoChunkType,
    }
    let cases = [
        VtCase {
            label: "bc1_512",
            dim: 512,
            fmt: PixelFormatKind::Bc1,
            interior: make_solid_bc1_block(31, 0, 0).to_vec(), // pure red interior
            gutter: make_solid_bc1_block(0, 0, 31).to_vec(),   // blue gutter (must be cropped!)
            expected_px: [255, 0, 0, 255],
            ctype: IoChunkType::BulkData,
        },
        VtCase {
            label: "bc3_1024",
            dim: 1024,
            fmt: PixelFormatKind::Bc3,
            interior: make_solid_bc3_block(0, 63, 0, 180).to_vec(), // green + alpha=180
            gutter: make_solid_bc3_block(31, 0, 0, 0).to_vec(),
            expected_px: [0, 255, 0, 180],
            ctype: IoChunkType::BulkData,
        },
        VtCase {
            label: "bc4_1024",
            dim: 1024,
            fmt: PixelFormatKind::Bc4,
            interior: make_solid_bc4_block(200).to_vec(),
            gutter: make_solid_bc4_block(10).to_vec(),
            expected_px: [200, 200, 200, 255],
            ctype: IoChunkType::OptionalBulkData,
        },
        VtCase {
            label: "bc5_1024_normal",
            dim: 1024,
            fmt: PixelFormatKind::Bc5,
            interior: make_solid_bc5_block(128, 128).to_vec(), // flat +Z tangent normal
            gutter: make_solid_bc5_block(0, 0).to_vec(),
            expected_px: [128, 128, 255, 255],
            ctype: IoChunkType::BulkData,
        },
        VtCase {
            label: "bc7_2048",
            dim: 2048,
            fmt: PixelFormatKind::Bc7,
            interior: make_solid_bc7_mode6_block(100, 50, 25, 127).to_vec(),
            gutter: make_solid_bc7_mode6_block(0, 0, 0, 0).to_vec(),
            expected_px: [201, 101, 51, 255], // (x << 1) | 1 with p-bit=1
            ctype: IoChunkType::OptionalBulkData,
        },
    ];

    let mut builder = SyntheticContainerBuilder::new(65_536);
    let mut prepared = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let tile_size = 256u32;
        let tile_border = 4u32;
        let (chunk, tile_offsets, tipm, tipc) =
            build_synthetic_vt_chunk(case.dim, tile_size, tile_border, &case.interior, &case.gutter);
        let prefix_pad = 64u64;
        let mut full = vec![0xEEu8; prefix_pad as usize + chunk.len()];
        full[prefix_pad as usize..].copy_from_slice(&chunk);

        let cid = IoChunkId::new(0x7700 + i as u64, 0, case.ctype);
        builder.add_chunk(cid, full, 0);
        prepared.push((
            case.label,
            case.dim,
            case.fmt,
            case.expected_px,
            cid,
            prefix_pad,
            chunk.len() as u32,
            tile_size,
            tile_border,
            tile_offsets,
            tipm,
            tipc,
        ));
    }

    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());
    let mut io = IoStoreBulkReader::new(32 * 1024 * 1024);
    io.mount_memory_container("vt_highres", &utoc, ucas)
        .expect("mount VT container");

    for (label, dim, fmt, expected_px, cid, chunk_off, chunk_sz, tile_size, tile_border, tile_offsets, tipm, tipc) in
        prepared
    {
        let mut layer_formats = [None; 8];
        layer_formats[0] = Some(fmt);
        let info = VirtualTextureInfo {
            num_layers: 1,
            num_mips: 1,
            width: dim,
            height: dim,
            block_width: dim,
            block_height: dim,
            tile_size,
            tile_border,
            layer_formats,
        };
        let chunk_index_per_mip = [0u32];
        let layout = VtMipLayout {
            info,
            v_level: 0,
            layer_index: 0,
            chunk_size_in_bytes: chunk_sz,
            tile_offset_in_chunk: &tile_offsets,
            tile_index_per_mip: &tipm,
            tile_index_per_chunk: &tipc,
            chunk_index_per_mip: &chunk_index_per_mip,
            base_offset_per_mip: &[],
            tile_data_offset_per_layer: &[],
            v2_addresses: &[],
            v2_offsets: &[],
        };
        let req = VtChunkRequest {
            chunk_id: cid,
            chunk_offset: chunk_off,
            chunk_size: chunk_sz,
            codec_type: format::VT_CODEC_RAW_GPU,
        };

        let decoded = io
            .decode_vt_chunk_mip_rgba8(&req, &layout)
            .unwrap_or_else(|e| panic!("{label} decode failed: {e}"));
        assert_eq!(decoded.mip.width, dim, "{label} width");
        assert_eq!(decoded.mip.height, dim, "{label} height");
        assert_eq!(decoded.mip.format, fmt, "{label} format");
        assert_eq!(decoded.tiles_decoded, (dim / tile_size) * (dim / tile_size));
        assert_eq!(decoded.rgba8.len(), (dim as usize) * (dim as usize) * 4);

        // Check corner (0,0), tile seam (256, 256), and far corner (dim-1, dim-1) to verify
        // border gutters were cleanly cropped across the entire high-res image!
        for (px, py) in [(0usize, 0usize), (256, 256), ((dim - 1) as usize, (dim - 1) as usize)] {
            let o = (py * dim as usize + px) * 4;
            assert_eq!(
                &decoded.rgba8[o..o + 4],
                &expected_px,
                "{label} pixel mismatch at ({px},{py})"
            );
        }
    }
}

#[test]
fn vt_live_memory_reads_1024px_mip_from_iostore_when_cpu_ptr_is_null() {
    const BASE: u64 = 0x0000_0003_0000_0000;
    let dim = 1024u32;
    let tile_size = 256u32;
    let tile_border = 4u32;
    let (chunk, tile_offsets, tipm, tipc) = build_synthetic_vt_chunk(
        dim,
        tile_size,
        tile_border,
        &make_solid_bc1_block(0, 63, 31), // cyan
        &make_solid_bc1_block(31, 0, 0),  // red gutter
    );

    let cid = IoChunkId::new(0x9988_7766, 0, IoChunkType::BulkData);
    let mut builder = SyntheticContainerBuilder::new(65_536);
    builder.add_chunk(cid, chunk.clone(), 0);
    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

    let mut io = IoStoreBulkReader::new(16 * 1024 * 1024);
    io.mount_memory_container("vt_live_1024", &utoc, ucas).expect("mount");

    let mut mem = vec![0u8; 0x8000];
    let tex_ptr = BASE + 0x100;
    let plat_ptr = BASE + 0x400;
    let vt_ptr = BASE + 0x600;
    let chunks_ptr = BASE + 0x900;
    let cipm_ptr = BASE + 0xB00;
    let toic_ptr = BASE + 0xC00;
    let tipm_ptr = BASE + 0xE00;
    let tipc_ptr = BASE + 0xF00;

    write_bytes_at(&mut mem, BASE, tex_ptr + TEX2D_PLATFORM_DATA, &plat_ptr.to_le_bytes());
    write_bytes_at(&mut mem, BASE, plat_ptr + PLATFORM_DATA_VT_DATA, &vt_ptr.to_le_bytes());
    write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_NUM_LAYERS, &1u32.to_le_bytes());
    write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_NUM_MIPS, &1u32.to_le_bytes());
    write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_WIDTH, &dim.to_le_bytes());
    write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_HEIGHT, &dim.to_le_bytes());
    write_bytes_at(
        &mut mem,
        BASE,
        vt_ptr + material_vt::VT_WIDTH_IN_BLOCKS,
        &1u32.to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        vt_ptr + material_vt::VT_HEIGHT_IN_BLOCKS,
        &1u32.to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        vt_ptr + material_vt::VT_TILE_SIZE,
        &tile_size.to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        vt_ptr + material_vt::VT_TILE_BORDER_SIZE,
        &tile_border.to_le_bytes(),
    );
    // EPixelFormat 5 = PF_DXT1 (BC1)
    write_bytes_at(&mut mem, BASE, vt_ptr + material_vt::VT_LAYER_TYPES, &[5u8]);

    write_tarray(&mut mem, BASE, vt_ptr + VT_CHUNKS, chunks_ptr, 1);
    write_tarray(&mut mem, BASE, vt_ptr + VT_CHUNK_INDEX_PER_MIP, cipm_ptr, 1);
    write_tarray(
        &mut mem,
        BASE,
        vt_ptr + VT_TILE_OFFSET_IN_CHUNK,
        toic_ptr,
        tile_offsets.len() as u32,
    );
    write_tarray(
        &mut mem,
        BASE,
        vt_ptr + VT_TILE_INDEX_PER_MIP,
        tipm_ptr,
        tipm.len() as u32,
    );
    write_tarray(
        &mut mem,
        BASE,
        vt_ptr + VT_TILE_INDEX_PER_CHUNK,
        tipc_ptr,
        tipc.len() as u32,
    );

    write_bytes_at(&mut mem, BASE, cipm_ptr, &0u32.to_le_bytes());
    for (i, &v) in tile_offsets.iter().enumerate() {
        write_bytes_at(&mut mem, BASE, toic_ptr + (i as u64) * 4, &v.to_le_bytes());
    }
    for (i, &v) in tipm.iter().enumerate() {
        write_bytes_at(&mut mem, BASE, tipm_ptr + (i as u64) * 4, &v.to_le_bytes());
    }
    for (i, &v) in tipc.iter().enumerate() {
        write_bytes_at(&mut mem, BASE, tipc_ptr + (i as u64) * 4, &v.to_le_bytes());
    }

    // FVirtualTextureDataChunk[0]: BulkData at +0x20 has Data == 0 (GPU-only!), points to IoStore
    let bulk_addr = chunks_ptr + MIP_BULK_DATA;
    write_5b_le(
        &mut mem,
        BASE,
        bulk_addr + nanite::offsets::FBULKDATA_SIZE_5B,
        chunk.len() as u64,
    );
    write_5b_le(&mut mem, BASE, bulk_addr + nanite::offsets::FBULKDATA_OFFSET_5B, 0);
    write_bytes_at(
        &mut mem,
        BASE,
        bulk_addr + nanite::offsets::FBULKDATA_FLAGS,
        &format::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
    );
    write_bytes_at(&mut mem, BASE, bulk_addr + format::FBULKDATA_CHUNK_ID, &cid.raw);
    write_bytes_at(
        &mut mem,
        BASE,
        chunks_ptr + VT_CHUNK_SIZE_IN_BYTES,
        &(chunk.len() as u32).to_le_bytes(),
    );
    write_bytes_at(
        &mut mem,
        BASE,
        chunks_ptr + VT_CHUNK_CODEC_TYPE,
        &[format::VT_CODEC_RAW_GPU],
    );

    let mem_reader = SliceMemory::new(BASE, &mem);
    // Stock RAM-only reader cannot fetch this chunk (exe_base == 0, Data == 0):
    assert!(material_vt::read_texture2d_mip(&mem_reader, 0, tex_ptr, 1024).is_none());

    // IoStore bulk reader recovers full 1024x1024 BC1 mip directly!
    let mip = io
        .read_texture2d_vt_mip_with_iostore(&mem_reader, 0, tex_ptr, 0, 1024)
        .expect("1024px VT mip from IoStore");
    assert_eq!(mip.width, 1024);
    assert_eq!(mip.height, 1024);
    assert_eq!(mip.format, PixelFormatKind::Bc1);
    let rgba = decode_mip_to_rgba8(&mip).expect("BC1 -> RGBA8");
    assert_eq!(&rgba[0..4], &[0, 255, 255, 255]);
}

#[test]
fn oversized_slice_bypasses_lru_and_optional_payload_plus_patch_override_resolve() {
    let base_cid = IoChunkId::new(0x5555, 0, IoChunkType::BulkData);
    let opt_cid = IoChunkId::new(0x6666, 0, IoChunkType::OptionalBulkData);

    let mut base_b = SyntheticContainerBuilder::new(2048);
    base_b.add_chunk(base_cid, vec![0x11u8; 256], 0);
    base_b.add_chunk(opt_cid, vec![0x77u8; 600], 0);
    let (base_utoc, base_ucas) = base_b.build_with_encoder(|_, s| s.to_vec());

    // Patch container overrides base_cid with 0x22 bytes
    let mut patch_b = SyntheticContainerBuilder::new(2048);
    patch_b.add_chunk(base_cid, vec![0x22u8; 256], 0);
    let (patch_utoc, patch_ucas) = patch_b.build_with_encoder(|_, s| s.to_vec());

    // Cache budget = 512 bytes (smaller than 600-byte opt_cid slice).
    let mut io = IoStoreBulkReader::new(512);
    io.mount_memory_container("base", &base_utoc, base_ucas)
        .expect("mount base");
    io.mount_memory_container("patch", &patch_utoc, patch_ucas)
        .expect("mount patch");

    // Patch container overrides base container.
    let patched = io.read_chunk_slice(base_cid, 0, 256).expect("read patched");
    assert_eq!(patched[0], 0x22);
    assert_eq!(io.stats().cached_bytes, 256);

    // Descriptor carries BulkData type + BULKDATA_OPTIONAL_PAYLOAD flag -> resolves opt_cid (.uptnl).
    let opt_desc = BulkDataDescriptor::from_iostore(
        IoChunkId::new(0x6666, 0, IoChunkType::BulkData),
        0,
        600,
        format::BULKDATA_OPTIONAL_PAYLOAD,
    );
    let big = io
        .read_bulk_descriptor_slice(&opt_desc, 0, 600)
        .expect("optional payload oversized read");
    assert_eq!(big.len(), 600);
    assert_eq!(big[599], 0x77);
    // Oversized slice must NOT evict existing 256-byte entry or exceed 512-byte budget!
    assert_eq!(io.stats().cached_bytes, 256);
    assert_eq!(io.stats().evictions, 0);
    assert_eq!(io.read_chunk_slice(base_cid, 0, 256).unwrap()[0], 0x22);
    assert_eq!(io.stats().hits, 1);
}

#[test]
fn vt_unaligned_border_pixel_crop_decodes_cleanly_from_iostore() {
    // tile_size=12, tile_border=2 => padded_tile=16 (4x4 BC1 blocks), border not multiple of 4!
    let tile_size = 12u32;
    let tile_border = 2u32;
    let dim = 24u32; // 2x2 tiles
    let block = make_solid_bc1_block(0, 63, 0); // green
    let one_tile = block.repeat(16); // 4x4 BC1 blocks = 16x16 padded tile
    let mut chunk = Vec::new();
    let mut tile_offsets = Vec::new();
    for _ in 0..4 {
        tile_offsets.push(chunk.len() as u32);
        chunk.extend_from_slice(&one_tile);
    }
    tile_offsets.push(chunk.len() as u32);

    let cid = IoChunkId::new(0x4242, 0, IoChunkType::BulkData);
    let mut builder = SyntheticContainerBuilder::new(4096);
    builder.add_chunk(cid, chunk.clone(), 0);
    let (utoc, ucas) = builder.build_with_encoder(|_, s| s.to_vec());

    let mut io = IoStoreBulkReader::new(1024 * 1024);
    io.mount_memory_container("vt_unaligned", &utoc, ucas).expect("mount");

    let mut layer_formats = [None; 8];
    layer_formats[0] = Some(PixelFormatKind::Bc1);
    let info = VirtualTextureInfo {
        num_layers: 1,
        num_mips: 1,
        width: dim,
        height: dim,
        block_width: dim,
        block_height: dim,
        tile_size,
        tile_border,
        layer_formats,
    };
    let layout = VtMipLayout {
        info,
        v_level: 0,
        layer_index: 0,
        chunk_size_in_bytes: chunk.len() as u32,
        tile_offset_in_chunk: &tile_offsets,
        tile_index_per_mip: &[0, 4],
        tile_index_per_chunk: &[0, 4],
        chunk_index_per_mip: &[0],
        base_offset_per_mip: &[],
        tile_data_offset_per_layer: &[],
        v2_addresses: &[],
        v2_offsets: &[],
    };
    let req = VtChunkRequest {
        chunk_id: cid,
        chunk_offset: 0,
        chunk_size: chunk.len() as u32,
        codec_type: format::VT_CODEC_RAW_GPU,
    };

    let decoded = io
        .decode_vt_chunk_mip_rgba8(&req, &layout)
        .expect("decode unaligned border VT");
    assert_eq!(decoded.mip.width, dim);
    assert_eq!(decoded.mip.height, dim);
    assert_eq!(decoded.mip.format, PixelFormatKind::Rgba8);
    assert_eq!(decoded.tiles_decoded, 4);
    assert_eq!(&decoded.rgba8[0..4], &[0, 255, 0, 255]);
}

#[test]
fn concurrent_positional_reads_from_temp_ucas_across_8_threads() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let comp_id = IoChunkId::new(0xC0FF_EE01, 0, IoChunkType::BulkData);
    let raw_id = IoChunkId::new(0xC0FF_EE02, 0, IoChunkType::BulkData);
    let comp_payload: Vec<u8> = (0..5120).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
    let raw_payload: Vec<u8> = (0..4096).map(|i| ((i * 17 + 3) & 0xFF) as u8).collect();

    let mut builder = SyntheticContainerBuilder::new(1024);
    let oodle_idx = builder.add_method("Oodle");
    builder.add_chunk(comp_id, comp_payload.clone(), oodle_idx);
    builder.add_chunk(raw_id, raw_payload.clone(), 0);
    let (utoc, ucas) = builder.build_with_encoder(|method, src| {
        assert_eq!(method, "Oodle");
        let mut out = Vec::with_capacity(4 + src.len());
        out.extend_from_slice(b"ODL!");
        out.extend(src.iter().map(|b| b ^ 0xA5));
        out
    });

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("ark_iostore_concurrent_test_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir temp");
    let utoc_path = dir.join("pakchunk99-Windows.utoc");
    std::fs::write(&utoc_path, &utoc).expect("write utoc");
    std::fs::write(dir.join("pakchunk99-Windows.ucas"), &ucas).expect("write ucas");

    // Decompressor overlap probe: proves no lock is held across decompression when >= 2
    // worker threads are inside the callback at once.
    let in_decomp = Arc::new(AtomicUsize::new(0));
    let max_in_decomp = Arc::new(AtomicUsize::new(0));
    let (in_c, max_c) = (in_decomp.clone(), max_in_decomp.clone());

    {
        let mut io = IoStoreBulkReader::with_decompressor(
            4 * 1024 * 1024,
            Box::new(move |method, src, expected| {
                let now = in_c.fetch_add(1, Ordering::SeqCst) + 1;
                max_c.fetch_max(now, Ordering::SeqCst);
                for _ in 0..1000 {
                    std::hint::spin_loop();
                }
                std::thread::yield_now();
                let decode = || -> Result<Vec<u8>, String> {
                    if method != "Oodle" || src.get(0..4) != Some(b"ODL!") {
                        return Err("bad synthetic Oodle frame".into());
                    }
                    let dec: Vec<u8> = src[4..].iter().map(|b| b ^ 0xA5).collect();
                    if dec.len() != expected {
                        return Err("size mismatch".into());
                    }
                    Ok(dec)
                };
                let out = decode();
                in_c.fetch_sub(1, Ordering::SeqCst);
                out
            }),
        );
        // Real temp .ucas file: partitions are persistent handles opened at mount.
        assert_eq!(io.mount_utoc_file(&utoc_path).expect("mount temp utoc"), 2);

        // 8 scoped threads share `&IoStoreBulkReader` (Sync proof) over positional reads:
        // overlapping contested slices plus a distinct slice pair per thread, byte-exact.
        let total_calls: u64 = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for tid in 0..8u64 {
                let reader = &io;
                let comp_payload = &comp_payload;
                let raw_payload = &raw_payload;
                handles.push(scope.spawn(move || {
                    let tasks: [(IoChunkId, u64, usize, Vec<u8>); 5] = [
                        (comp_id, 1500, 1100, comp_payload[1500..2600].to_vec()),
                        (comp_id, 0, 512, comp_payload[0..512].to_vec()),
                        (raw_id, 100, 500, raw_payload[100..600].to_vec()),
                        (
                            raw_id,
                            tid * 256,
                            256,
                            raw_payload[(tid * 256) as usize..(tid * 256 + 256) as usize].to_vec(),
                        ),
                        (
                            comp_id,
                            tid * 512,
                            512,
                            comp_payload[(tid * 512) as usize..(tid * 512 + 512) as usize].to_vec(),
                        ),
                    ];
                    let mut done = 0u64;
                    for _ in 0..25 {
                        for (chunk_id, offset, length, expected) in &tasks {
                            let got = reader
                                .read_chunk_slice(*chunk_id, *offset, *length)
                                .expect("concurrent positional read");
                            assert_eq!(got.as_slice(), expected.as_slice());
                            done += 1;
                        }
                    }
                    done
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().expect("worker thread panicked"))
                .sum()
        });
        assert_eq!(total_calls, 8 * 5 * 25);

        let stats = io.stats();
        // Every call accounted exactly once as a hit or a miss, despite the races.
        assert_eq!(stats.hits + stats.misses, total_calls);
        assert!(stats.disk_block_reads > 0 && stats.disk_block_reads <= total_calls * 2);
        assert!(stats.cached_bytes <= stats.max_cache_bytes);
        assert!(
            max_in_decomp.load(Ordering::SeqCst) >= 2,
            "decompressor never overlapped across threads (max={})",
            max_in_decomp.load(Ordering::SeqCst)
        );

        // Sequential re-read of the contested slice is a pure cache hit (zero block reads).
        let before = io.stats();
        let got = io.read_chunk_slice(comp_id, 1500, 1100).expect("warm slice");
        assert_eq!(got.as_slice(), &comp_payload[1500..2600]);
        let after = io.stats();
        assert_eq!(after.hits, before.hits + 1);
        assert_eq!(after.disk_block_reads, before.disk_block_reads);

        // `clear_cache` takes `&self`: callable through the shared reader with no lock held.
        io.clear_cache();
        assert_eq!(io.stats().cached_bytes, 0);
        assert_eq!(io.stats().cached_entries, 0);
    }

    // Reader (and its open partition handles) dropped above, so cleanup can remove the files.
    let _ = std::fs::remove_dir_all(&dir);
}
