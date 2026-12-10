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
