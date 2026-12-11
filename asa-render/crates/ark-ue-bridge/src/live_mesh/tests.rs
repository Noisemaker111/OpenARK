use super::landscape::*;
use super::material_vt::*;
use super::skeletal::*;
use super::static_mesh::*;
use super::*;
use crate::{LandscapeTilePod, SliceMemory, TransformPod};

    fn set(bytes: &mut [u8], base: u64, address: u64, val: &[u8]) {
        let offset = (address - base) as usize;
        bytes[offset..offset + val.len()].copy_from_slice(val);
    }

    #[test]
    fn copies_native_triangles_normals_uvs_and_rejects_stripped_buffers() {
        const BASE: u64 = 0x10000;
        const RENDER: u64 = BASE + 0x200;
        const LODS: u64 = BASE + 0x280;
        const LOD: u64 = BASE + 0x300;
        const VERTEX_ARRAY: u64 = BASE + 0x600;
        const POSITIONS: u64 = BASE + 0x640;
        const INDICES: u64 = BASE + 0x680;
        const TANGENT_ARRAY: u64 = BASE + 0x700;
        const TANGENTS: u64 = BASE + 0x740;
        const UV_ARRAY: u64 = BASE + 0x800;
        const UVS: u64 = BASE + 0x840;
        let mut bytes = [0u8; 0x1000];
        for (address, value) in [
            (BASE + STATIC_RENDER_DATA, RENDER),
            (RENDER, LODS),
            (LODS, LOD),
            (LOD + POSITION_STORAGE, VERTEX_ARRAY),
            (LOD + POSITION_DATA, POSITIONS),
            (VERTEX_ARRAY + 0x10, POSITIONS),
            (LOD + SMVB_TANGENTS_STORAGE, TANGENT_ARRAY),
            (LOD + SMVB_TANGENTS_PTR, TANGENTS),
            (TANGENT_ARRAY + 0x10, TANGENTS),
            (LOD + SMVB_TEXCOORD_STORAGE, UV_ARRAY),
            (LOD + SMVB_TEXCOORD_PTR, UVS),
            (UV_ARRAY + 0x10, UVS),
        ] {
            set(&mut bytes, BASE, address, &value.to_le_bytes());
        }
        let displacement = INDICES - (LOD + INDEX_DATA);
        set(
            &mut bytes,
            BASE,
            LOD + INDEX_DATA,
            &((displacement << 24) | 1).to_le_bytes(),
        );
        for (address, value) in [
            (RENDER + 8, 1u32),
            (RENDER + 12, 1),
            (LOD + POSITION_STRIDE, 12),
            (LOD + POSITION_COUNT, 3),
            (VERTEX_ARRAY + 0x18, 3),
            (LOD + SMVB_NUM_TEXCOORDS, 1),
            (LOD + SMVB_NUM_VERTICES, 3),
            (TANGENT_ARRAY + 0x18, 3),
            (UV_ARRAY + 0x18, 3),
            (LOD + INDEX_BYTES, 6),
            // Inline section 0: material_index=2, first_index=0, num_triangles=1
            (LOD + STATIC_SECTIONS_NUM, 1),
            (LOD + STATIC_SECTIONS_INLINE, 2),
            (LOD + STATIC_SECTIONS_INLINE + 4, 0),
            (LOD + STATIC_SECTIONS_INLINE + 8, 1),
        ] {
            set(&mut bytes, BASE, address, &value.to_le_bytes());
        }
        // Full-precision UVs = 1
        set(&mut bytes, BASE, LOD + SMVB_FULL_PRECISION_UVS, &[1]);
        let vertices: [f32; 9] = [1.0, 0.0, 0.5, 0.0, 2.0, 0.5, 3.0, 4.0, 2.0];
        for (vertex, value) in vertices.into_iter().enumerate() {
            set(
                &mut bytes,
                BASE,
                POSITIONS + vertex as u64 * 4,
                &value.to_le_bytes(),
            );
        }
        // Low-precision TangentZ = (0, 0, 127, 127) -> normal (0, 0, 1)
        for v in 0..3u64 {
            set(
                &mut bytes,
                BASE,
                TANGENTS + v * 8,
                &[127, 0, 0, 0, 0, 0, 127, 127],
            );
            set(
                &mut bytes,
                BASE,
                UVS + v * 8,
                &(v as f32 * 0.5).to_le_bytes(),
            );
            set(
                &mut bytes,
                BASE,
                UVS + v * 8 + 4,
                &(1.0f32 - v as f32 * 0.25).to_le_bytes(),
            );
        }
        set(&mut bytes, BASE, INDICES, &[2, 0, 0, 0, 1, 0]);
        let mesh = static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).unwrap();
        assert_eq!(
            mesh.positions,
            [[1.0, 0.0, 0.5], [0.0, 2.0, 0.5], [3.0, 4.0, 2.0]]
        );
        assert_eq!(mesh.normals, [[0.0, 0.0, 1.0]; 3]);
        assert_eq!(mesh.uvs, [[0.0, 1.0], [0.5, 0.75], [1.0, 0.5]]);
        assert_eq!(mesh.indices, [2, 0, 1]);
        assert_eq!(
            mesh.sections,
            [MeshSection {
                material_index: 2,
                first_index: 0,
                num_triangles: 1
            }]
        );

        set(&mut bytes, BASE, INDICES, &[3, 0]);
        assert!(static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).is_none());
        set(&mut bytes, BASE, INDICES, &[2, 0]);
        set(&mut bytes, BASE, VERTEX_ARRAY + 0x18, &0u32.to_le_bytes());
        assert!(static_mesh_triangles(&SliceMemory::new(BASE, &bytes), BASE).is_none());
    }

    #[test]
    fn f16_decoder_matches_ieee754() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert!((f16_to_f32(0x3400) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn landscape_heightmap_extracts_exact_ue5_16bit_heights() {
        const BASE: u64 = 0x20000;
        const TEX: u64 = BASE;
        const PLATFORM: u64 = BASE + 0x200;
        const MIP_PTRS: u64 = BASE + 0x280;
        const MIP: u64 = BASE + 0x300;
        const PIXELS: u64 = BASE + 0x400;
        let mut mem = [0u8; 0x1000];
        // UTexture2D -> PlatformData
        set(&mut mem, BASE, TEX + TEX2D_PLATFORM_DATA, &PLATFORM.to_le_bytes());
        // PF_B8G8R8A8 = 2 (u8 at +0x0C with non-zero garbage padding in upper 3 bytes!)
        set(
            &mut mem,
            BASE,
            PLATFORM + PLATFORM_DATA_PIXEL_FORMAT,
            &[2u8, 0x00, 0x44, 0xFF],
        );
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_MIPS, &MIP_PTRS.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_MIPS + 8, &1u32.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_MIPS + 12, &1u32.to_le_bytes());
        set(&mut mem, BASE, MIP_PTRS, &MIP.to_le_bytes());
        // 4x4 BGRA8 heightmap (64 bytes)
        set(&mut mem, BASE, MIP + MIP_BULK_DATA, &PIXELS.to_le_bytes());
        set(&mut mem, BASE, MIP + MIP_BULK_SIZE_5B, &[64, 0, 0, 0, 0]);
        set(&mut mem, BASE, MIP + MIP_SIZE_X, &4u16.to_le_bytes());
        set(&mut mem, BASE, MIP + MIP_SIZE_Y, &4u16.to_le_bytes());
        // Write height 32768 (z = 0.0) everywhere except (2,2) = 32768 + 1280 (z = +10.0)
        for y in 0..4usize {
            for x in 0..4usize {
                let h16: u16 = if x == 2 && y == 2 { 32768 + 1280 } else { 32768 };
                let r = (h16 >> 8) as u8;
                let g = (h16 & 0xFF) as u8;
                set(
                    &mut mem,
                    BASE,
                    PIXELS + ((y * 4 + x) * 4) as u64,
                    &[128, g, r, 128],
                );
            }
        }
        let tile = LandscapeTilePod {
            component_ptr: BASE + 0x800,
            heightmap_texture_ptr: TEX,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, 0.0],
                scale_xyz: [100.0, 100.0, 100.0],
            },
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 3,
            subsection_size_quads: 3,
            num_subsections: 1,
            _pad0: 0,
            heightmap_scale_bias: [0.25, 0.25, 0.0, 0.0],
            weightmap_scale_bias: [0.25, 0.25, 0.0, 0.0],
        };
        let mesh = read_landscape_tile_mesh(&SliceMemory::new(BASE, &mem), 0, &tile).unwrap();
        assert_eq!(mesh.positions.len(), 16);
        assert_eq!(mesh.indices.len(), 3 * 3 * 6);
        // Vertex (2, 2) = index 2*4 + 2 = 10 -> z == 10.0
        assert!((mesh.positions[10][2] - 10.0).abs() < 1e-4);
        assert!((mesh.positions[0][2] - 0.0).abs() < 1e-4);
    }

    #[test]
    fn chaos_heightfield_extracts_exact_16bit_terrain_grid() {
        const BASE: u64 = 0x30000;
        const HF_REF: u64 = BASE;
        const HF: u64 = BASE + 0x100;
        const HEIGHTS: u64 = BASE + 0x300;
        let mut mem = [0u8; 0x800];
        set(&mut mem, BASE, HF_REF + HF_REF_GEOMETRY_PTR, &HF.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHTS_TARRAY, &HEIGHTS.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHTS_TARRAY + 8, &16u32.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHTS_TARRAY + 12, &16u32.to_le_bytes());
        set(&mut mem, BASE, HF + HF_SCALE_XYZ, &100.0f64.to_le_bytes());
        set(&mut mem, BASE, HF + HF_SCALE_XYZ + 8, &100.0f64.to_le_bytes());
        set(&mut mem, BASE, HF + HF_SCALE_XYZ + 16, &(1.0f64 / 128.0).to_le_bytes());
        set(&mut mem, BASE, HF + HF_MIN_VALUE, &(-32768.0f64).to_le_bytes());
        set(&mut mem, BASE, HF + HF_MAX_VALUE, &32767.0f64.to_le_bytes());
        set(&mut mem, BASE, HF + HF_NUM_ROWS, &4u16.to_le_bytes());
        set(&mut mem, BASE, HF + HF_NUM_COLS, &4u16.to_le_bytes());
        set(&mut mem, BASE, HF + HF_HEIGHT_PER_UNIT, &1.0f64.to_le_bytes());
        for row in 0..4usize {
            for col in 0..4usize {
                let h: u16 = if row == 2 && col == 1 {
                    32768 + 640 // z = +5.0 cm
                } else {
                    32768
                };
                set(&mut mem, BASE, HEIGHTS + ((row * 4 + col) * 2) as u64, &h.to_le_bytes());
            }
        }
        let tile = LandscapeTilePod {
            component_ptr: BASE + 0x700,
            heightmap_texture_ptr: HF_REF,
            transform: TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                translation_xyz: [0.0, 0.0, 0.0],
                scale_xyz: [100.0, 100.0, 100.0],
            },
            section_base_x: 0,
            section_base_y: 0,
            component_size_quads: 3,
            subsection_size_quads: 3,
            num_subsections: 1,
            _pad0: 1,
            heightmap_scale_bias: [0.0; 4],
            weightmap_scale_bias: [0.0; 4],
        };
        let mesh = read_landscape_tile_mesh(&SliceMemory::new(BASE, &mem), 0, &tile).unwrap();
        assert_eq!(mesh.positions.len(), 16);
        assert_eq!(mesh.indices.len(), 3 * 3 * 6);
        // row=2, col=1 -> index 2*4 + 1 = 9 -> (100.0, 200.0, 5.0)
        assert!((mesh.positions[9][0] - 100.0).abs() < 1e-4);
        assert!((mesh.positions[9][1] - 200.0).abs() < 1e-4);
        assert!((mesh.positions[9][2] - 5.0).abs() < 1e-4);
    }

    #[test]
    fn far_lod_decimator_shrinks_high_poly_mesh_preserving_sections() {
        // Build a 40x40 grid (3200 triangles) split into 2 material sections
        let n = 41usize;
        let mut positions = Vec::with_capacity(n * n);
        let mut normals = Vec::with_capacity(n * n);
        let mut uvs = Vec::with_capacity(n * n);
        for y in 0..n {
            for x in 0..n {
                positions.push([x as f32 * 10.0, y as f32 * 10.0, ((x + y) % 3) as f32 * 2.0]);
                normals.push([0.0, 0.0, 1.0]);
                uvs.push([x as f32 / 40.0, y as f32 / 40.0]);
            }
        }
        let mut indices = Vec::new();
        for y in 0..40usize {
            for x in 0..40usize {
                let a = (y * n + x) as u32;
                let b = (y * n + x + 1) as u32;
                let c = ((y + 1) * n + x) as u32;
                let d = ((y + 1) * n + x + 1) as u32;
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        let half_tris = (indices.len() / 6) as u32;
        let mesh = MeshTriangles {
            positions,
            normals,
            tangents: Vec::new(),
            uvs,
            indices,
            sections: vec![
                MeshSection { material_index: 0, first_index: 0, num_triangles: half_tris },
                MeshSection { material_index: 1, first_index: half_tris * 3, num_triangles: half_tris },
            ],
            render_data_ptr: 0x1234,
            lod_index: 0,
        };
        let far = decimate_mesh_far_lod(&mesh).expect("decimates 3200-tri mesh");
        assert!(far.indices.len() * 3 < mesh.indices.len());
        assert_eq!(far.sections.len(), 2);
        assert_eq!(far.tangents.len(), far.positions.len());
        assert!(far.indices.iter().all(|&i| (i as usize) < far.positions.len()));
    }

    #[test]
    fn vt_v2_morton_bc1_tile_stitching_and_border_cropping() {
        // Synthesize a 256x256 BC1 Virtual Texture with tile_size=128, tile_border=4
        // (padded tile = 136x136 -> 34x34 BC1 blocks = 9248 bytes per tile, 2x2 tiles).
        const BASE: u64 = 0x50000;
        const TEX: u64 = BASE;
        const PLATFORM: u64 = BASE + 0x200;
        const VT: u64 = BASE + 0x300;
        const CHUNKS: u64 = BASE + 0x500;
        const CHUNK_IDX: u64 = BASE + 0x600;
        const BASE_OFF: u64 = BASE + 0x620;
        const LAYER_OFF: u64 = BASE + 0x640;
        const TOD_ARR: u64 = BASE + 0x680;
        const TOD_ADDRS: u64 = BASE + 0x700;
        const TOD_OFFS: u64 = BASE + 0x720;
        const PAYLOAD: u64 = BASE + 0x1000;

        let tile_bytes: usize = 34 * 34 * 8; // 9248 bytes per padded 136x136 BC1 tile
        let total_chunk = 4 * tile_bytes;
        let mut mem = vec![0u8; 0x1000 + total_chunk + 0x200];

        let put_tarray = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            set(buf, BASE, addr, &data.to_le_bytes());
            set(buf, BASE, addr + 8, &num.to_le_bytes());
            set(buf, BASE, addr + 12, &num.to_le_bytes());
        };

        // UTexture2D -> PlatformData -> VTData
        set(&mut mem, BASE, TEX + TEX2D_PLATFORM_DATA, &PLATFORM.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_VT_DATA, &VT.to_le_bytes());

        // FVirtualTextureBuiltData header
        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &256u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &256u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &128u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
        // Layer 0 = PF_DXT1 (fallback ID 5)
        set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[5u8]);

        put_tarray(&mut mem, VT + VT_CHUNKS, CHUNKS, 1);
        put_tarray(&mut mem, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
        put_tarray(&mut mem, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
        put_tarray(&mut mem, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
        put_tarray(&mut mem, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);

        set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF, &(tile_bytes as u32).to_le_bytes());

        // TileOffsetData[0]: single contiguous run starting at vAddress=0 -> offset=0
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
        set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());

        // FVirtualTextureDataChunk[0]: inline RAM bulk ptr, CodecType[0] = 4 (RawGPU)
        set(&mut mem, BASE, CHUNKS + MIP_BULK_DATA, &PAYLOAD.to_le_bytes());
        let sz_le = (total_chunk as u64).to_le_bytes();
        set(&mut mem, BASE, CHUNKS + MIP_BULK_SIZE_5B, &sz_le[..5]);
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_SIZE_IN_BYTES, &(total_chunk as u32).to_le_bytes());
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8]);

        // Stamp unique marker bytes in interior (1..33, 1..33) vs border (0 or 33) of each Morton tile!
        // Morton order: (0,0)=0, (1,0)=1, (0,1)=2, (1,1)=3.
        for ty in 0..2u32 {
            for tx in 0..2u32 {
                let m = morton_encode_2d(tx, ty) as usize;
                let tag = (0x10 + tx * 0x10 + ty * 0x40) as u8;
                for by in 0..34usize {
                    for bx in 0..34usize {
                        let is_border = bx == 0 || bx == 33 || by == 0 || by == 33;
                        let val = if is_border { 0xFF } else { tag };
                        let off = PAYLOAD + (m * tile_bytes + (by * 34 + bx) * 8) as u64;
                        set(&mut mem, BASE, off, &[val; 8]);
                    }
                }
            }
        }

        let (mip, is_vt) =
            read_texture2d_mip_ex(&SliceMemory::new(BASE, &mem), 0, TEX, 512).expect("decode VT");
        assert!(is_vt);
        assert_eq!(mip.width, 256);
        assert_eq!(mip.height, 256);
        assert_eq!(mip.format, PixelFormatKind::Bc1);
        assert_eq!(mip.bytes.len(), 64 * 64 * 8);
        // Zero border bytes (0xFF) must survive into the stitched 64x64 BC1 block grid!
        assert!(mip.bytes.iter().all(|&b| b != 0xFF));
        // Check each quadrant matches its exact Morton-decoded tile tag:
        let block_at = |bx: usize, by: usize| mip.bytes[(by * 64 + bx) * 8];
        assert_eq!(block_at(0, 0), 0x10); // tx=0, ty=0
        assert_eq!(block_at(32, 0), 0x20); // tx=1, ty=0
        assert_eq!(block_at(0, 32), 0x50); // tx=0, ty=1
        assert_eq!(block_at(32, 32), 0x60); // tx=1, ty=1
    }

    #[test]
    fn vt_v1_tile_offset_in_chunk_decodes_cleanly() {
        let off = vt_get_tile_offset(
            2,
            0,
            1,
            0,
            4096,
            &[0, 1000, 2000, 3000],
            &[0, 4],
            &[0, 4],
            &[0],
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(off, Some(2000));
        // Empty tile (start == end) returns None
        let empty = vt_get_tile_offset(
            1,
            0,
            0,
            0,
            1024,
            &[512, 512],
            &[0, 2],
            &[0, 2],
            &[0],
            &[],
            &[],
            &[],
            &[],
        );
        assert_eq!(empty, None);
    }

    #[test]
    fn skeletal_mesh_skinned_data_extracts_bonemap_weights_and_inv_bind() {
        const BASE: u64 = 0x60000;
        const MESH: u64 = BASE;
        const RENDER: u64 = BASE + 0x600;
        const LODS: u64 = BASE + 0x640;
        const LOD: u64 = BASE + 0x700;
        const IDX_BUF: u64 = BASE + 0xA00;
        const IDX_DATA: u64 = BASE + 0xA60;
        const POS_ARR: u64 = BASE + 0xB00;
        const POS_DATA: u64 = BASE + 0xB40;
        const SEC_DATA: u64 = BASE + 0xC00;
        const BONE_MAP: u64 = BASE + 0xE00;
        const SW_ARR: u64 = BASE + 0xE40;
        const SW_DATA: u64 = BASE + 0xE80;
        const MAT_DATA: u64 = BASE + 0xF00;
        const INV_BIND: u64 = BASE + 0x1000;
        let mut mem = vec![0u8; 0x1400];

        let put_tarray = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            set(buf, BASE, addr, &data.to_le_bytes());
            set(buf, BASE, addr + 8, &num.to_le_bytes());
            set(buf, BASE, addr + 12, &num.to_le_bytes());
        };

        // USkeletalMesh -> RenderData, Materials (1), RefBasesInvMatrix (2)
        set(&mut mem, BASE, MESH + SKELETAL_RENDER_DATA, &RENDER.to_le_bytes());
        put_tarray(&mut mem, MESH + SKELETAL_MATERIALS, MAT_DATA, 1);
        set(&mut mem, BASE, MAT_DATA, &0x0000_0000_0077_0000u64.to_le_bytes());
        put_tarray(&mut mem, MESH + SKELETAL_REF_BASES_INV_MATRIX, INV_BIND, 2);

        // Write 2 UE row-vector FMatrix44f inverse bind matrices:
        // bone 0 = identity, bone 1 = translation (-10, 20, -30) in row 3 (m[12..15])
        let m0: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        let m1: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -10.0, 20.0, -30.0, 1.0,
        ];
        for (mi, mat) in [m0, m1].iter().enumerate() {
            for (k, v) in mat.iter().enumerate() {
                set(&mut mem, BASE, INV_BIND + (mi * 64 + k * 4) as u64, &v.to_le_bytes());
            }
        }

        // FSkeletalMeshRenderData -> LOD[0]
        put_tarray(&mut mem, RENDER, LODS, 1);
        set(&mut mem, BASE, LODS, &LOD.to_le_bytes());

        // Index buffer (3 x u16)
        set(&mut mem, BASE, LOD + SKELETAL_INDEX_STRIDE, &[2u8]);
        set(&mut mem, BASE, LOD + SKELETAL_INDEX_BUFFER, &IDX_BUF.to_le_bytes());
        set(&mut mem, BASE, IDX_BUF + SKELETAL_INDEX_DATA, &IDX_DATA.to_le_bytes());
        set(&mut mem, BASE, IDX_BUF + SKELETAL_INDEX_COUNT, &3u32.to_le_bytes());
        set(&mut mem, BASE, IDX_BUF + SKELETAL_INDEX_CPU_ACCESS, &[1u8]);
        set(&mut mem, BASE, IDX_DATA, &[0, 0, 1, 0, 2, 0]);

        // Position buffer (3 verts)
        set(&mut mem, BASE, LOD + SKELETAL_POSITIONS - 8, &POS_ARR.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_POSITIONS, &POS_DATA.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_POSITION_STRIDE, &12u32.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_POSITION_COUNT, &3u32.to_le_bytes());
        set(&mut mem, BASE, POS_ARR + 0x10, &POS_DATA.to_le_bytes());
        set(&mut mem, BASE, POS_ARR + 0x18, &3u32.to_le_bytes());
        let pos: [f32; 9] = [0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0, 10.0, 0.0];
        for (k, v) in pos.iter().enumerate() {
            set(&mut mem, BASE, POS_DATA + (k * 4) as u64, &v.to_le_bytes());
        }

        // RenderSections[0]: mat=0, base_idx=0, num_tris=1, base_vert=0, num_verts=3, bone_map=[5, 1]
        put_tarray(&mut mem, LOD + SKELETAL_SECTIONS, SEC_DATA, 1);
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_MATERIAL_INDEX, &0u16.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_BASE_INDEX, &0u32.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_NUM_TRIANGLES, &1u32.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_BASE_VERTEX, &0u32.to_le_bytes());
        set(&mut mem, BASE, SEC_DATA + SKELETAL_SECTION_NUM_VERTICES, &3u32.to_le_bytes());
        put_tarray(&mut mem, SEC_DATA + SKELETAL_SECTION_BONE_MAP, BONE_MAP, 2);
        set(&mut mem, BASE, BONE_MAP, &[5, 0, 1, 0]); // local 0 -> global 5, local 1 -> global 1

        // Fixed 4-influence 8-bit SkinWeightDataVertexBuffer (8 bytes/vert * 3 verts = 24 bytes)
        set(&mut mem, BASE, LOD + SKELETAL_SW_VARIABLE_BONES, &[0u8]);
        set(&mut mem, BASE, LOD + SKELETAL_SW_MAX_INFLUENCES, &4u32.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_USE_16BIT_INDEX, &[0u8]);
        set(&mut mem, BASE, LOD + SKELETAL_SW_USE_16BIT_WEIGHT, &[0u8]);
        set(&mut mem, BASE, LOD + SKELETAL_SW_WEIGHT_STORAGE, &SW_ARR.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_WEIGHT_DATA_PTR, &SW_DATA.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_NUM_VERTICES, &3u32.to_le_bytes());
        set(&mut mem, BASE, LOD + SKELETAL_SW_NUM_WEIGHTS, &12u32.to_le_bytes());
        set(&mut mem, BASE, SW_ARR + 0x10, &SW_DATA.to_le_bytes());
        set(&mut mem, BASE, SW_ARR + 0x18, &24u32.to_le_bytes());
        // Vert 0..2: local bone 0 (w=128) + local bone 1 (w=127)
        for v in 0..3u64 {
            set(&mut mem, BASE, SW_DATA + v * 8, &[0, 1, 0, 0, 128, 127, 0, 0]);
        }

        let skel = skeletal_mesh_skinned_data(&SliceMemory::new(BASE, &mem), MESH)
            .expect("extract skinned skeletal mesh");
        assert!(skel.has_skin_weights);
        assert_eq!(skel.material_ptrs, vec![0x0000_0000_0077_0000]);
        assert_eq!(skel.inv_bind_matrices.len(), 2);
        assert_eq!(skel.inv_bind_matrices[1][0][3], -10.0);
        assert_eq!(skel.inv_bind_matrices[1][1][3], 20.0);
        assert_eq!(skel.inv_bind_matrices[1][2][3], -30.0);
        // Check local [0, 1] remapped via bone_map -> global [5, 1] with normalized weights summing to 1.0
        let sum: f32 = skel.weights[0].iter().sum();
        assert!((sum - 1.0).abs() < 1e-5);
        assert!(skel.joints[0].contains(&5));
        assert!(skel.joints[0].contains(&1));
    }

    #[test]
    fn vt_multi_mip_selects_highest_crisp_512_and_composites_partial_tiles_gutter_free() {
        // Synthesize a 2-mip BC7 Virtual Texture:
        //   mip 0 = 512x512 (4x4 tiles of 128, border=4 -> padded 136x136 = 34x34 BC7 blocks = 18496 B/tile)
        //   mip 1 = 256x256 (2x2 tiles of 128, border=4 -> padded 136x136 = 34x34 BC7 blocks = 18496 B/tile)
        const BASE: u64 = 0x10_0000;
        const TEX: u64 = BASE;
        const PLATFORM: u64 = BASE + 0x200;
        const VT: u64 = BASE + 0x300;
        const CHUNKS: u64 = BASE + 0x500;
        const CHUNK_IDX: u64 = BASE + 0x700;
        const BASE_OFF: u64 = BASE + 0x720;
        const LAYER_OFF: u64 = BASE + 0x740;
        const TOD_ARR: u64 = BASE + 0x780;
        const TOD0_ADDRS: u64 = BASE + 0x840;
        const TOD0_OFFS: u64 = BASE + 0x880;
        const TOD1_ADDRS: u64 = BASE + 0x8C0;
        const TOD1_OFFS: u64 = BASE + 0x900;
        const PAYLOAD0: u64 = BASE + 0x1000;

        let tile_bytes: usize = 34 * 34 * 16; // BC7 = 16 B/block
        let chunk0_bytes = 16 * tile_bytes;
        let chunk1_bytes = 4 * tile_bytes;
        let payload1 = PAYLOAD0 + chunk0_bytes as u64 + 0x100;
        let mut mem = vec![0u8; 0x1000 + chunk0_bytes + 0x100 + chunk1_bytes + 0x200];

        let put_tarray = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            set(buf, BASE, addr, &data.to_le_bytes());
            set(buf, BASE, addr + 8, &num.to_le_bytes());
            set(buf, BASE, addr + 12, &num.to_le_bytes());
        };

        set(&mut mem, BASE, TEX + TEX2D_PLATFORM_DATA, &PLATFORM.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_VT_DATA, &VT.to_le_bytes());

        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_MIPS, &2u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &512u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &512u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &128u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[39u8]); // PF_BC7

        put_tarray(&mut mem, VT + VT_CHUNKS, CHUNKS, 2);
        put_tarray(&mut mem, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 2);
        put_tarray(&mut mem, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 2);
        put_tarray(&mut mem, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
        put_tarray(&mut mem, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 2);

        set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
        set(&mut mem, BASE, CHUNK_IDX + 4, &1u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF + 4, &0u32.to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF, &(tile_bytes as u32).to_le_bytes());

        // Mip 0 (512x512): contiguous run 0..16
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD0_ADDRS, 1);
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD0_OFFS, 1);
        set(&mut mem, BASE, TOD0_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD0_OFFS, &0u32.to_le_bytes());

        // Mip 1 (256x256): contiguous run 0..4
        let tod1 = TOD_ARR + VT_TILE_OFFSET_DATA_STRIDE;
        put_tarray(&mut mem, tod1 + VT_TILE_OFFSET_ADDRESSES, TOD1_ADDRS, 1);
        put_tarray(&mut mem, tod1 + VT_TILE_OFFSET_OFFSETS, TOD1_OFFS, 1);
        set(&mut mem, BASE, TOD1_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD1_OFFS, &0u32.to_le_bytes());

        // Chunk 0 (512x512) & Chunk 1 (256x256)
        set(&mut mem, BASE, CHUNKS + MIP_BULK_DATA, &PAYLOAD0.to_le_bytes());
        set(&mut mem, BASE, CHUNKS + MIP_BULK_SIZE_5B, &(chunk0_bytes as u64).to_le_bytes()[..5]);
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_SIZE_IN_BYTES, &(chunk0_bytes as u32).to_le_bytes());
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8]);

        let ch1 = CHUNKS + VT_CHUNK_STRIDE;
        set(&mut mem, BASE, ch1 + MIP_BULK_DATA, &payload1.to_le_bytes());
        set(&mut mem, BASE, ch1 + MIP_BULK_SIZE_5B, &(chunk1_bytes as u64).to_le_bytes()[..5]);
        set(&mut mem, BASE, ch1 + VT_CHUNK_SIZE_IN_BYTES, &(chunk1_bytes as u32).to_le_bytes());
        set(&mut mem, BASE, ch1 + VT_CHUNK_CODEC_TYPE, &[4u8]);

        // Fill mip 0 tiles with tag 0x20 + morton and border sentinel 0xFF
        for ty in 0..4u32 {
            for tx in 0..4u32 {
                let m = morton_encode_2d(tx, ty) as usize;
                let tag = (0x20 + m) as u8;
                for by in 0..34usize {
                    for bx in 0..34usize {
                        let is_border = bx == 0 || bx == 33 || by == 0 || by == 33;
                        let val = if is_border { 0xFF } else { tag };
                        let off = PAYLOAD0 + (m * tile_bytes + (by * 34 + bx) * 16) as u64;
                        set(&mut mem, BASE, off, &[val; 16]);
                    }
                }
            }
        }
        // Fill mip 1 (256x256) tiles with tag 0xA0 + morton and border sentinel 0xFE
        for ty in 0..2u32 {
            for tx in 0..2u32 {
                let m = morton_encode_2d(tx, ty) as usize;
                let tag = (0xA0 + m) as u8;
                for by in 0..34usize {
                    for bx in 0..34usize {
                        let is_border = bx == 0 || bx == 33 || by == 0 || by == 33;
                        let val = if is_border { 0xFE } else { tag };
                        let off = payload1 + (m * tile_bytes + (by * 34 + bx) * 16) as u64;
                        set(&mut mem, BASE, off, &[val; 16]);
                    }
                }
            }
        }

        // 1. max_dim=1024 selects full crisp 512x512 BC7 with zero gutter bytes
        let (mip512, is_vt) =
            read_texture2d_mip_ex(&SliceMemory::new(BASE, &mem), 0, TEX, 1024).expect("decode 512 VT");
        assert!(is_vt);
        assert_eq!((mip512.width, mip512.height, mip512.format), (512, 512, PixelFormatKind::Bc7));
        assert_eq!(mip512.bytes.len(), 128 * 128 * 16);
        assert!(mip512.bytes.iter().all(|&b| b != 0xFF));
        // Tile (3, 2) -> morton(3, 2) = 11 -> tag = 0x2B at block (96, 64)
        assert_eq!(mip512.bytes[(64 * 128 + 96) * 16], 0x20 + morton_encode_2d(3, 2) as u8);

        // 2. max_dim=256 falls down to 256x256
        let (mip256, _) =
            read_texture2d_mip_ex(&SliceMemory::new(BASE, &mem), 0, TEX, 256).expect("decode 256 VT");
        assert_eq!((mip256.width, mip256.height), (256, 256));
        assert!(mip256.bytes.iter().all(|&b| b != 0xFE));

        // 3. Make mip 0 sparse (missing morton tiles 14..16, i.e., 14/16 resident) ->
        //    decoder must keep 512x512 AND seamlessly fill missing tiles from mip 1 (no zero holes!)
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD0_ADDRS, 2);
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD0_OFFS, 2);
        set(&mut mem, BASE, TOD0_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD0_ADDRS + 4, &14u32.to_le_bytes());
        set(&mut mem, BASE, TOD0_OFFS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD0_OFFS + 4, &u32::MAX.to_le_bytes()); // tiles 14, 15 empty!

        let (comp512, _) =
            read_texture2d_mip_ex(&SliceMemory::new(BASE, &mem), 0, TEX, 1024).expect("composite 512 VT");
        assert_eq!((comp512.width, comp512.height), (512, 512));
        // Tile (0,0) = morton 0 stays crisp mip 0 (0x20), while tile (3,3) = morton 15 gets filled from mip 1 tile (1,1) = morton 3 (0xA3)!
        assert_eq!(comp512.bytes[0], 0x20);
        assert_eq!(comp512.bytes[(96 * 128 + 96) * 16], 0xA3);
        assert!(comp512.bytes.iter().all(|&b| b != 0x00 && b != 0xFF && b != 0xFE));
    }

    #[test]
    fn vt_multilayer_and_unaligned_border_pixel_crop_decode_cleanly() {
        // Part A: 2-layer VT (Layer 0 = BC1 8 B/blk, Layer 1 = BC5 Normal 16 B/blk), 16x16, tile=16, border=4 -> padded 24x24 (6x6 blocks)
        const BASE: u64 = 0x20_0000;
        const TEX: u64 = BASE;
        const PLATFORM: u64 = BASE + 0x200;
        const VT: u64 = BASE + 0x300;
        const CHUNKS: u64 = BASE + 0x500;
        const CHUNK_IDX: u64 = BASE + 0x600;
        const BASE_OFF: u64 = BASE + 0x620;
        const LAYER_OFF: u64 = BASE + 0x640;
        const TOD_ARR: u64 = BASE + 0x680;
        const TOD_ADDRS: u64 = BASE + 0x700;
        const TOD_OFFS: u64 = BASE + 0x720;
        const PAYLOAD: u64 = BASE + 0x1000;

        let l0_bytes = 6 * 6 * 8; // 288 B
        let l1_bytes = 6 * 6 * 16; // 576 B
        let stride = l0_bytes + l1_bytes;
        let mut mem = vec![0u8; 0x1000 + stride + 0x200];
        let put_tarray = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            set(buf, BASE, addr, &data.to_le_bytes());
            set(buf, BASE, addr + 8, &num.to_le_bytes());
            set(buf, BASE, addr + 12, &num.to_le_bytes());
        };
        set(&mut mem, BASE, TEX + TEX2D_PLATFORM_DATA, &PLATFORM.to_le_bytes());
        set(&mut mem, BASE, PLATFORM + PLATFORM_DATA_VT_DATA, &VT.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &2u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &16u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &16u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &16u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[5u8, 21u8]); // Layer 0 = BC1, Layer 1 = BC5
        put_tarray(&mut mem, VT + VT_CHUNKS, CHUNKS, 1);
        put_tarray(&mut mem, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
        put_tarray(&mut mem, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
        put_tarray(&mut mem, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 2);
        put_tarray(&mut mem, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);
        set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
        set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF, &(l0_bytes as u32).to_le_bytes());
        set(&mut mem, BASE, LAYER_OFF + 4, &(stride as u32).to_le_bytes());
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
        put_tarray(&mut mem, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
        set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
        set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());
        set(&mut mem, BASE, CHUNKS + MIP_BULK_DATA, &PAYLOAD.to_le_bytes());
        set(&mut mem, BASE, CHUNKS + MIP_BULK_SIZE_5B, &(stride as u64).to_le_bytes()[..5]);
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_SIZE_IN_BYTES, &(stride as u32).to_le_bytes());
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8, 4u8]);

        // Write valid BC5 flat normal blocks (X=128, Y=128) in layer 1 interior (1..5, 1..5), sentinel in border
        let flat_bc5 = [128u8, 128, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0];
        let bad_bc5 = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for by in 0..6usize {
            for bx in 0..6usize {
                let border = bx == 0 || bx == 5 || by == 0 || by == 5;
                let off = PAYLOAD + (l0_bytes + (by * 6 + bx) * 16) as u64;
                set(&mut mem, BASE, off, if border { &bad_bc5 } else { &flat_bc5 });
            }
        }

        let reader = SliceMemory::new(BASE, &mem);
        let info = read_texture2d_vt_info(&reader, 0, TEX).expect("vt info");
        assert_eq!(info.num_layers, 2);
        assert_eq!(info.layer_formats[0], Some(PixelFormatKind::Bc1));
        assert_eq!(info.layer_formats[1], Some(PixelFormatKind::Bc5));

        let (nrm_mip, is_vt) = read_texture2d_mip_layer_ex(&reader, 0, TEX, 1, 512).expect("layer 1 BC5");
        assert!(is_vt);
        assert_eq!((nrm_mip.width, nrm_mip.height, nrm_mip.format), (16, 16, PixelFormatKind::Bc5));
        let nrm_rgba = decode_normal_mip_to_rgba8(&nrm_mip).expect("unpack BC5");
        assert_eq!(nrm_rgba.len(), 16 * 16 * 4);
        assert!(nrm_rgba.chunks_exact(4).all(|px| px == [128, 128, 255, 255]));

        // Part B: Unaligned border (tile_size=8, tile_border=2 -> padded 12x12 = 3x3 BC1 blocks) pixel-crop fallback
        set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_WIDTH, &8u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_HEIGHT, &8u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_SIZE, &8u32.to_le_bytes());
        set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &2u32.to_le_bytes());
        let tile9_bytes = 3 * 3 * 8;
        set(&mut mem, BASE, LAYER_OFF, &(tile9_bytes as u32).to_le_bytes());
        put_tarray(&mut mem, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
        set(&mut mem, BASE, CHUNKS + MIP_BULK_SIZE_5B, &(tile9_bytes as u64).to_le_bytes()[..5]);
        set(&mut mem, BASE, CHUNKS + VT_CHUNK_SIZE_IN_BYTES, &(tile9_bytes as u32).to_le_bytes());
        // Center BC1 block (1,1) = pure green (RGB565 0x07E0), outer border blocks = pure red (0xF800)
        let green_blk = [0xE0, 0x07, 0x00, 0x00, 0, 0, 0, 0];
        let red_blk = [0x00, 0xF8, 0x00, 0x00, 0, 0, 0, 0];
        for by in 0..3usize {
            for bx in 0..3usize {
                let blk = if bx == 1 && by == 1 { &green_blk } else { &red_blk };
                set(&mut mem, BASE, PAYLOAD + ((by * 3 + bx) * 8) as u64, blk);
            }
        }
        let (cropped, _) =
            read_texture2d_mip_ex(&SliceMemory::new(BASE, &mem), 0, TEX, 512).expect("unaligned border crop");
        assert_eq!((cropped.width, cropped.height, cropped.format), (8, 8, PixelFormatKind::Rgba8));
        // Center pixels (2..6, 2..6) come strictly from green block (1,1) after stripping 2px border!
        let center_px = &cropped.bytes[(3 * 8 + 3) * 4..(3 * 8 + 3) * 4 + 4];
        assert_eq!(center_px, &[0, 255, 0, 255]);
    }

    #[test]
    fn bc1_bc3_bc5_normal_unpack_and_bc7_all_tables_and_modes() {
        // 1. BC1 punch-through alpha (c0 <= c1 -> index 3 is [0,0,0,0])
        let bc1_alpha_blk = [0x00, 0x00, 0xFF, 0xFF, 0b11_10_01_00, 0, 0, 0];
        let p1 = decode_bc1_block(&bc1_alpha_blk);
        assert_eq!(p1[0], [0, 0, 0, 255]);
        assert_eq!(p1[1], [255, 255, 255, 255]);
        assert_eq!(p1[2], [127, 127, 127, 255]);
        assert_eq!(p1[3], [0, 0, 0, 0]);

        // 2. BC3 alpha + color
        let mut bc3_blk = [0u8; 16];
        bc3_blk[0] = 200; // a0
        bc3_blk[1] = 60;  // a1 (> a1 => 8-step)
        bc3_blk[2] = 0b00_001_000; // px0 -> a0=200, px1 -> a1=60
        bc3_blk[8..10].copy_from_slice(&0xF800u16.to_le_bytes()); // red
        bc3_blk[10..12].copy_from_slice(&0x001Fu16.to_le_bytes()); // blue
        let p3 = decode_bc3_block(&bc3_blk);
        assert_eq!(p3[0], [255, 0, 0, 200]);
        assert_eq!(p3[1], [255, 0, 0, 60]);

        // 3. BC5 normal unpacking: verify unit-length reconstruction across flat, tilted, and diagonal normals
        let mut bc5_blk = [0u8; 16];
        // X channel: a0=128 (0.0), a1=255 (+1.0) -> idx 0=128, idx 1=255, idx 2=192
        bc5_blk[0] = 255;
        bc5_blk[1] = 128;
        bc5_blk[2] = 0b00_000_001; // px0->128 (0.0), px1->255 (+1.0)
        // Y channel: a0=128 (0.0), a1=64 (-0.5)
        bc5_blk[8] = 128;
        bc5_blk[9] = 64;
        bc5_blk[10] = 0b00_000_000; // px0->128, px1->128
        let nrms = unpack_bc5_normal_block(&bc5_blk);
        // px0: nx≈0, ny≈0, nz≈1
        assert!(nrms[0][0].abs() < 0.01 && nrms[0][1].abs() < 0.01 && (nrms[0][2] - 1.0).abs() < 0.01);
        // px1: nx=+1, ny≈0, nz≈0
        assert!((nrms[1][0] - 1.0).abs() < 0.01 && nrms[1][2].abs() < 0.05);
        for n in nrms {
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            assert!((len - 1.0).abs() < 0.02, "unpacked BC5 normal not unit length: {n:?}");
        }

        // 4. BC7 Mode 6 exact solid color block: mode bit 6 (0x40), R0=R1=100 (7-bit), G0=G1=50, B0=B1=25, A0=A1=127, P0=P1=1
        // Expected 8-bit values: (100<<1)|1 = 201, (50<<1)|1 = 101, (25<<1)|1 = 51, (127<<1)|1 = 255!
        let mut bits: u128 = 1u128 << 6;
        let mut pos = 7u32;
        let mut put = |v: u128, n: u32| {
            bits |= (v & ((1u128 << n) - 1)) << pos;
            pos += n;
        };
        put(100, 7); put(100, 7); // R0, R1
        put(50, 7);  put(50, 7);  // G0, G1
        put(25, 7);  put(25, 7);  // B0, B1
        put(127, 7); put(127, 7); // A0, A1
        put(1, 1);   put(1, 1);   // P0, P1
        assert_eq!(pos, 65);
        let bc7_blk = bits.to_le_bytes();
        let p7 = decode_bc7_block(&bc7_blk);
        assert!(p7.iter().all(|&px| px == [201, 101, 51, 255]), "got {:?}", p7[0]);

        // 5. BC7 Mode 5 with rotation=1 (swap R and A): R=10, G=20, B=30, A=240 -> output [240, 20, 30, 10]
        let mut m5: u128 = 1u128 << 5;
        let mut p5 = 6u32;
        let mut put5 = |v: u128, n: u32| {
            m5 |= (v & ((1u128 << n) - 1)) << p5;
            p5 += n;
        };
        put5(1, 2); // rotation = 1 (swap R <-> A)
        put5(5, 7);  put5(5, 7);   // R unquantized = (5<<1)|(5>>6) = 10
        put5(10, 7); put5(10, 7);  // G = 20
        put5(15, 7); put5(15, 7);  // B = 30
        put5(240, 8); put5(240, 8); // A = 240
        let dec5 = decode_bc7_block(&m5.to_le_bytes());
        assert_eq!(dec5[0], [240, 20, 30, 10]);

        // 6. Verify ALL 64 Khronos BC7 Table.P2 / Table.P3 / Table.A2 / Table.A3a / Table.A3b invariants!
        for p in 0..64usize {
            assert_eq!(BC7_PART2[p] & 1, 0, "P2[{p}] texel 0 must be subset 0");
            assert_eq!(
                (BC7_PART2[p] >> BC7_ANCHOR2[p]) & 1,
                1,
                "A2[{p}]={} not in subset 1 of P2[{p}]",
                BC7_ANCHOR2[p]
            );
            assert_eq!(BC7_PART3[p] & 3, 0, "P3[{p}] texel 0 must be subset 0");
            assert_eq!(
                (BC7_PART3[p] >> (BC7_ANCHOR3_1[p] * 2)) & 3,
                1,
                "A3a[{p}]={} not in subset 1 of P3[{p}]",
                BC7_ANCHOR3_1[p]
            );
            assert_eq!(
                (BC7_PART3[p] >> (BC7_ANCHOR3_2[p] * 2)) & 3,
                2,
                "A3b[{p}]={} not in subset 2 of P3[{p}]",
                BC7_ANCHOR3_2[p]
            );
        }
    }

    #[test]
    fn material_instance_parent_chain_pbr_channels_foliage_tints_and_static_switches() {
        // Two-segment virtual MemoryReader so GNamePool & UClass pointers resolve at real RVAs offline!
        struct SegMem<'a> {
            segs: Vec<(u64, &'a [u8])>,
        }
        impl MemoryReader for SegMem<'_> {
            fn read_bytes(&self, address: u64, out: &mut [u8]) -> bool {
                for &(base, data) in &self.segs {
                    if address >= base {
                        let off = (address - base) as usize;
                        if off.checked_add(out.len()).is_some_and(|e| e <= data.len()) {
                            out.copy_from_slice(&data[off..off + out.len()]);
                            return true;
                        }
                    }
                }
                false
            }
        }

        const EXE: u64 = 0x0000_7FF6_0000_0000;
        const HEAP: u64 = 0x0000_0200_0000_0000;
        const CLS_MAT: u64 = HEAP + 0x0000;
        const CLS_MI: u64 = HEAP + 0x0080;
        const NAME_BLK0: u64 = HEAP + 0x0200;
        const MI_CHILD: u64 = HEAP + 0x1000;
        const MI_PARENT: u64 = HEAP + 0x1400;
        const MAT_BASE: u64 = HEAP + 0x1800;
        const MI_NANITE_EMPTY: u64 = HEAP + 0x1C00;
        const TEX_CHILD_ALB: u64 = HEAP + 0x2000;
        const TEX_PARENT_ALB: u64 = HEAP + 0x2200;
        const TEX_NRM: u64 = HEAP + 0x2400;
        const TEX_ORD: u64 = HEAP + 0x2600;
        const TEX_EMISSIVE: u64 = HEAP + 0x2800;
        const TEX_SSS: u64 = HEAP + 0x2A00;
        const CHILD_TEX_ARR: u64 = HEAP + 0x3000;
        const PARENT_TEX_ARR: u64 = HEAP + 0x3200;
        const CHILD_VEC_ARR: u64 = HEAP + 0x3400;
        const CHILD_SCALAR_ARR: u64 = HEAP + 0x3600;
        const CHILD_SW_ARR: u64 = HEAP + 0x3800;

        let mut pool_page = [0u8; 0x40];
        pool_page[0x10..0x18].copy_from_slice(&NAME_BLK0.to_le_bytes());
        let cls_mat_bytes = CLS_MAT.to_le_bytes();
        let cls_mi_bytes = CLS_MI.to_le_bytes();
        let mut heap = vec![0u8; 0x4000];

        let mut cursor = 1u32;
        let mut add_name = |buf: &mut [u8], s: &str| -> u32 {
            let idx = cursor;
            let addr = NAME_BLK0 + u64::from(idx) * 2;
            let hdr = ((s.len() as u16) << 6) & 0xFFC0;
            set(buf, HEAP, addr, &hdr.to_le_bytes());
            set(buf, HEAP, addr + 2, s.as_bytes());
            cursor += (2 + s.len()).div_ceil(2) as u32;
            idx
        };

        let put_tarray = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
            set(buf, HEAP, addr, &data.to_le_bytes());
            set(buf, HEAP, addr + 8, &num.to_le_bytes());
            set(buf, HEAP, addr + 12, &num.to_le_bytes());
        };

        // Intern FNames
        let fn_mi_child = add_name(&mut heap, "MI_Palm_Crown_Far");
        let fn_alb_param = add_name(&mut heap, "Albedo");
        let fn_nrm_param = add_name(&mut heap, "NormalMap");
        let fn_ord_param = add_name(&mut heap, "Packed_ORD");
        let fn_em_param = add_name(&mut heap, "EmissiveTex");
        let fn_sss_param = add_name(&mut heap, "SubsurfaceMap");
        let fn_shadow_col = add_name(&mut heap, "ShadowColor");
        let fn_foliage_tint = add_name(&mut heap, "FoliageTint");
        let fn_sss_col = add_name(&mut heap, "SubsurfaceColor");
        let fn_rough_sc = add_name(&mut heap, "Roughness");
        let fn_nrm_sc = add_name(&mut heap, "NormalStrength");
        let fn_sw_em = add_name(&mut heap, "UseEmissive");
        let fn_t_child_alb = add_name(&mut heap, "T_Palm_Frond_A"); // tests `_a` accepted when param="Albedo"!
        let fn_t_parent_alb = add_name(&mut heap, "T_Generic_Leaf_Diffuse_D");
        let fn_t_nrm = add_name(&mut heap, "T_Palm_Frond_N");
        let fn_t_ord = add_name(&mut heap, "T_Palm_Frond_ORD");
        let fn_t_em = add_name(&mut heap, "T_Palm_Glow_E");
        let fn_t_sss = add_name(&mut heap, "T_Palm_SSS");

        // Setup Texture UObject headers (+0x18 NamePrivate, +0x100 CompressionSettings, +0x10E SRGB)
        for &(ptr, fname, comp, srgb) in &[
            (TEX_CHILD_ALB, fn_t_child_alb, 0u8, 1u8),
            (TEX_PARENT_ALB, fn_t_parent_alb, 0u8, 1u8),
            (TEX_NRM, fn_t_nrm, 1u8, 0u8),      // TC_Normalmap
            (TEX_ORD, fn_t_ord, 2u8, 0u8),      // TC_Masks
            (TEX_EMISSIVE, fn_t_em, 0u8, 1u8),
            (TEX_SSS, fn_t_sss, 0u8, 1u8),
        ] {
            set(&mut heap, HEAP, ptr + 0x18, &fname.to_le_bytes());
            set(&mut heap, HEAP, ptr + TEX_COMPRESSION_SETTINGS, &[comp]);
            set(&mut heap, HEAP, ptr + TEX_SRGB, &[srgb]);
        }

        // Base UMaterial: Masked (1), TwoSidedFoliage (6), TwoSided bit 0x10, clip=0.35
        set(&mut heap, HEAP, MAT_BASE + UOBJECT_CLASS_PRIVATE, &CLS_MAT.to_le_bytes());
        set(&mut heap, HEAP, MAT_BASE + MAT_BLEND_MODE, &[1u8]);
        set(&mut heap, HEAP, MAT_BASE + MAT_SHADING_MODEL, &[6u8]);
        set(&mut heap, HEAP, MAT_BASE + MAT_TWO_SIDED, &[MAT_TWO_SIDED_MASK]);
        set(&mut heap, HEAP, MAT_BASE + MAT_OPACITY_MASK_CLIP, &0.35f32.to_le_bytes());

        // Parent MI: defines Albedo (parent default), Normal, ORD, Emissive, Subsurface
        set(&mut heap, HEAP, MI_PARENT + UOBJECT_CLASS_PRIVATE, &CLS_MI.to_le_bytes());
        set(&mut heap, HEAP, MI_PARENT + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());
        put_tarray(&mut heap, MI_PARENT + MAT_INSTANCE_TEXTURE_PARAMS, PARENT_TEX_ARR, 5);
        for (i, &(pn, tp)) in [
            (fn_alb_param, TEX_PARENT_ALB),
            (fn_nrm_param, TEX_NRM),
            (fn_ord_param, TEX_ORD),
            (fn_em_param, TEX_EMISSIVE),
            (fn_sss_param, TEX_SSS),
        ]
        .iter()
        .enumerate()
        {
            let e = PARENT_TEX_ARR + (i as u64) * TEXTURE_PARAM_STRIDE;
            set(&mut heap, HEAP, e, &pn.to_le_bytes());
            set(&mut heap, HEAP, e + 0x10, &tp.to_le_bytes());
        }

        // Child MI: overrides Albedo -> TEX_CHILD_ALB (must shadow Parent MI's higher-keyword Diffuse!),
        // sets ShadowColor (must be rejected!), FoliageTint (warm lime-green), SubsurfaceColor,
        // scalars Roughness=0.52 & NormalStrength=1.25, and StaticSwitch UseEmissive=false!
        set(&mut heap, HEAP, MI_CHILD + UOBJECT_CLASS_PRIVATE, &CLS_MI.to_le_bytes());
        set(&mut heap, HEAP, MI_CHILD + 0x18, &fn_mi_child.to_le_bytes());
        set(&mut heap, HEAP, MI_CHILD + MAT_INSTANCE_PARENT, &MI_PARENT.to_le_bytes());
        put_tarray(&mut heap, MI_CHILD + MAT_INSTANCE_TEXTURE_PARAMS, CHILD_TEX_ARR, 1);
        set(&mut heap, HEAP, CHILD_TEX_ARR, &fn_alb_param.to_le_bytes());
        set(&mut heap, HEAP, CHILD_TEX_ARR + 0x10, &TEX_CHILD_ALB.to_le_bytes());

        put_tarray(&mut heap, MI_CHILD + MAT_INSTANCE_VECTOR_PARAMS, CHILD_VEC_ARR, 3);
        let write_vec = |buf: &mut [u8], idx: u64, fname: u32, col: [f32; 4]| {
            let e = CHILD_VEC_ARR + idx * VECTOR_PARAM_STRIDE;
            set(buf, HEAP, e, &fname.to_le_bytes());
            for (k, v) in col.iter().enumerate() {
                set(buf, HEAP, e + 0x10 + (k as u64) * 4, &v.to_le_bytes());
            }
        };
        write_vec(&mut heap, 0, fn_shadow_col, [0.05, 0.05, 0.10, 1.0]); // must be ignored!
        write_vec(&mut heap, 1, fn_foliage_tint, [0.82, 1.30, 0.36, 1.0]);
        write_vec(&mut heap, 2, fn_sss_col, [0.58, 0.92, 0.18, 1.0]);

        put_tarray(&mut heap, MI_CHILD + MAT_INSTANCE_SCALAR_PARAMS, CHILD_SCALAR_ARR, 2);
        set(&mut heap, HEAP, CHILD_SCALAR_ARR, &fn_rough_sc.to_le_bytes());
        set(&mut heap, HEAP, CHILD_SCALAR_ARR + 0x10, &0.52f32.to_le_bytes());
        set(&mut heap, HEAP, CHILD_SCALAR_ARR + SCALAR_PARAM_STRIDE, &fn_nrm_sc.to_le_bytes());
        set(&mut heap, HEAP, CHILD_SCALAR_ARR + SCALAR_PARAM_STRIDE + 0x10, &1.25f32.to_le_bytes());

        // StaticSwitch: UseEmissive (bOverride=1, Value=0 -> gates OFF emissive channel!)
        put_tarray(&mut heap, MI_CHILD + MAT_INSTANCE_STATIC_SWITCH_PARAMS, CHILD_SW_ARR, 1);
        set(&mut heap, HEAP, CHILD_SW_ARR, &fn_sw_em.to_le_bytes());
        set(&mut heap, HEAP, CHILD_SW_ARR + STATIC_SWITCH_OVERRIDE_OFF, &[1u8]);
        set(&mut heap, HEAP, CHILD_SW_ARR + STATIC_SWITCH_VALUE_OFF, &[0u8]);

        // NaniteOverrideMaterial fallback test: empty MI with NaniteOverride -> MI_CHILD
        set(&mut heap, HEAP, MI_NANITE_EMPTY + UOBJECT_CLASS_PRIVATE, &CLS_MI.to_le_bytes());
        set(&mut heap, HEAP, MI_NANITE_EMPTY + MAT_INSTANCE_NANITE_OVERRIDE, &[1u8]);
        set(&mut heap, HEAP, MI_NANITE_EMPTY + MAT_INSTANCE_NANITE_OVERRIDE + 0x08, &MI_CHILD.to_le_bytes());

        let reader = SegMem {
            segs: vec![
                (EXE + u64::from(crate::globals::GNAME_POOL_RVA), &pool_page),
                (EXE + u64::from(crate::globals::CLASS_MATERIAL_RVA), &cls_mat_bytes),
                (EXE + u64::from(crate::globals::CLASS_MATERIAL_INSTANCE_RVA), &cls_mi_bytes),
                (HEAP, &heap),
            ],
        };

        let pbr = resolve_material_pbr(&reader, EXE, MI_CHILD);
        assert_eq!(pbr.base.material_name, "MI_Palm_Crown_Far");
        // Child's Albedo override ("T_Palm_Frond_A") MUST shadow Parent's "T_Generic_Leaf_Diffuse_D"!
        assert_eq!(pbr.base.albedo_texture_ptr, TEX_CHILD_ALB);
        assert_eq!(pbr.base.texture_name, "T_Palm_Frond_A");
        // Inherited channels from Parent MI:
        assert_eq!(pbr.normal_texture_ptr, TEX_NRM);
        assert_eq!(pbr.orm_texture_ptr, TEX_ORD);
        assert_eq!(pbr.orm_layout, OrmChannelLayout::Ord);
        assert_eq!(pbr.subsurface_texture_ptr, TEX_SSS);
        // Emissive MUST be gated off by StaticSwitchParameter UseEmissive=false!
        assert_eq!(pbr.switch_use_emissive, Some(false));
        assert_eq!(pbr.emissive_texture_ptr, 0);
        // FoliageTint & SubsurfaceColor extracted cleanly (ShadowColor rejected!):
        assert_eq!(pbr.foliage_tint, Some([0.82, 1.30, 0.36, 1.0]));
        assert_eq!(pbr.base.base_color, Some([0.82, 1.30, 0.36, 1.0]));
        assert_eq!(pbr.subsurface_color, Some([0.58, 0.92, 0.18, 1.0]));
        // Scalars & base material ShadingModel:
        assert_eq!(pbr.roughness_scalar, Some(0.52));
        assert_eq!(pbr.normal_strength, Some(1.25));
        assert_eq!(pbr.shading_model, ShadingModelKind::TwoSidedFoliage);
        assert_eq!(pbr.base.blend_mode, BlendModeKind::Masked);
        assert!(pbr.base.two_sided);

        // NaniteOverrideMaterial fallback recovers albedo for empty wrapper material!
        let nanite_fb = resolve_material_pbr(&reader, EXE, MI_NANITE_EMPTY);
        assert_eq!(nanite_fb.base.albedo_texture_ptr, TEX_CHILD_ALB);

        // Flip UseEmissive=true -> Emissive channel resolves cleanly!
        set(&mut heap, HEAP, CHILD_SW_ARR + STATIC_SWITCH_VALUE_OFF, &[1u8]);
        let reader2 = SegMem {
            segs: vec![
                (EXE + u64::from(crate::globals::GNAME_POOL_RVA), &pool_page),
                (EXE + u64::from(crate::globals::CLASS_MATERIAL_RVA), &cls_mat_bytes),
                (EXE + u64::from(crate::globals::CLASS_MATERIAL_INSTANCE_RVA), &cls_mi_bytes),
                (HEAP, &heap),
            ],
        };
        let pbr2 = resolve_material_pbr(&reader2, EXE, MI_CHILD);
        assert_eq!(pbr2.switch_use_emissive, Some(true));
        assert_eq!(pbr2.emissive_texture_ptr, TEX_EMISSIVE);
    }
