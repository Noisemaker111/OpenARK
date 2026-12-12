use super::grass::*;
use super::heightfield::*;
use super::test_support::*;
use super::weightmap::*;
use super::*;
use crate::live_mesh::material_vt::{
    MIP_BULK_DATA, MIP_BULK_SIZE_5B, MIP_SIZE_X, MIP_SIZE_Y, PLATFORM_DATA_MIPS, PLATFORM_DATA_PIXEL_FORMAT,
    TEX2D_PLATFORM_DATA,
};
use crate::live_mesh::LandscapeMeshData;
use crate::{globals, LandscapeTilePod, SliceMemory, TransformPod, CLIENT_98_15_LAYOUT};

#[test]
fn ue583_landscape_and_grass_offsets_match_verified_client_layout() {
    let l = CLIENT_98_15_LAYOUT;
    // Cross-check ULandscapeComponent offsets against CLIENT_98_15_LAYOUT.
    assert_eq!(offsets::PROXY_LANDSCAPE_MATERIAL as usize, l.landscape_proxy_material);
    assert_eq!(
        offsets::PROXY_LANDSCAPE_COMPONENTS as usize,
        l.landscape_proxy_components
    );
    assert_eq!(offsets::COMP_SECTION_BASE_X as usize, l.landscape_comp_section_base_x);
    assert_eq!(offsets::COMP_SECTION_BASE_Y as usize, l.landscape_comp_section_base_y);
    assert_eq!(offsets::COMP_SIZE_QUADS as usize, l.landscape_comp_size_quads);
    assert_eq!(
        offsets::COMP_SUBSECTION_SIZE_QUADS as usize,
        l.landscape_comp_subsection_size_quads
    );
    assert_eq!(offsets::COMP_NUM_SUBSECTIONS as usize, l.landscape_comp_num_subsections);
    assert_eq!(
        offsets::COMP_WEIGHTMAP_SCALE_BIAS as usize,
        l.landscape_comp_weightmap_scale_bias
    );
    assert_eq!(
        offsets::COMP_HEIGHTMAP_SCALE_BIAS as usize,
        l.landscape_comp_heightmap_scale_bias
    );
    assert_eq!(
        offsets::COMP_HEIGHTMAP_TEXTURE as usize,
        l.landscape_comp_heightmap_texture
    );
    assert_eq!(
        offsets::COMP_WEIGHTMAP_TEXTURES as usize,
        l.landscape_comp_weightmap_textures
    );

    // Verify exact UE 5.8.3 client struct alignment/stride invariants from ArkAscended.exe (0x8B49AECB).
    assert_eq!(offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET, 0x0730);
    assert_eq!(offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS, 0x07C0);
    assert_eq!(offsets::COMP_NAMED_GRASS_TYPES, 0x07F0);
    assert_eq!(offsets::COMP_MOBILE_WEIGHTMAP_TEXTURES, 0x08A0);
    assert_eq!(offsets::COMP_MOBILE_WEIGHTMAP_LAYER_ALLOCATIONS, 0x08B8);
    assert_eq!(offsets::COMP_GRASS_DATA_PTR, 0x08C8);
    assert_eq!(offsets::COLLISION_RENDER_COMPONENT_REF, 0x0730);
    assert_eq!(offsets::WLA_STRIDE, 0x0010);
    assert_eq!(offsets::WLA_LAYER_INFO, 0x0000);
    assert_eq!(offsets::WLA_TEXTURE_INDEX, 0x0008);
    assert_eq!(offsets::WLA_TEXTURE_CHANNEL, 0x0009);
    assert_eq!(offsets::LLIO_LAYER_NAME, 0x0028);
    assert_eq!(offsets::LLIO_PHYS_MATERIAL, 0x0030);
    assert_eq!(offsets::LLIO_HARDNESS, 0x0038);
    assert_eq!(offsets::LGT_GRASS_VARIETIES, 0x0028);
    assert_eq!(offsets::GV_STRIDE, 0x0230);
    assert_eq!(offsets::GV_SCALE_X, 0x01F0);
    assert_eq!(offsets::GV_SCALE_Y, 0x01F8);
    assert_eq!(offsets::GV_SCALE_Z, 0x0200);
    assert_eq!(offsets::GV_RANDOM_ROTATION, 0x0210);
    assert_eq!(offsets::GV_ALIGN_TO_SURFACE, 0x0211);
    assert_eq!(offsets::TMAP_NAME_PTR_STRIDE, 0x18);
}

#[test]
fn weightmap_scale_bias_multi_subsection_has_zero_seam_discontinuity() {
    // 2x2 subsections of 3 quads each -> component_size_quads = 6, sub_verts = 4, texture = 8x8.
    // Real UE5 WeightmapScaleBias = [1/8, 1/8, 0.5/8, 0.5/8], WeightmapSubsectionOffset = 4/8 = 0.5.
    let sb = [0.125, 0.125, 0.0625, 0.0625];
    let sub_off = 0.5f32;
    let tex_w = 8usize;
    let tex_h = 8usize;

    // Paint a smooth ramp along world quad coord X = 0..=6, duplicating the shared boundary
    // at quad X=3 into BOTH texel 3 (right edge of sub 0) AND texel 4 (left edge of sub 1),
    // exactly as UE5 cooks landscape weightmaps!
    let mut rgba = vec![0u8; tex_w * tex_h * 4];
    for sy in 0..2usize {
        for ly in 0..4usize {
            let ty = sy * 4 + ly;
            for sx in 0..2usize {
                for lx in 0..4usize {
                    let tx = sx * 4 + lx;
                    let world_qx = sx * 3 + lx; // 0..=6
                    let val = ((world_qx as f32 / 6.0) * 255.0).round() as u8;
                    let off = (ty * tex_w + tx) * 4;
                    rgba[off] = val;
                    rgba[off + 1] = 255 - val;
                    rgba[off + 2] = 0;
                    rgba[off + 3] = 0;
                }
            }
        }
    }

    // Check exact endpoints & boundary continuity across the seam at qx = 3.0!
    let sample = |qx: f64, qy: f64| -> f32 {
        let (px, py, min_x, max_x, min_y, max_y) =
            map_weightmap_subsection_texel(qx, qy, 3, 2, sb, sub_off, tex_w, tex_h);
        sample_rgba8_channel_clamped(&rgba, tex_w, 0, px, py, min_x, max_x, min_y, max_y)
    };

    let left_of_seam = sample(2.9999, 3.0);
    let at_seam = sample(3.0, 3.0);
    let right_of_seam = sample(3.0001, 3.0);
    assert!(
        (left_of_seam - at_seam).abs() < 1e-3 && (right_of_seam - at_seam).abs() < 1e-3,
        "seam discontinuity: left={left_of_seam} at={at_seam} right={right_of_seam}"
    );
    assert!((sample(0.0, 0.0) - 0.0).abs() < 1e-3);
    assert!((sample(6.0, 6.0) - 1.0).abs() < 1e-3);

    // Verify subsection clamp prevents bleeding if sub 1 had a different color than sub 0.
    let (px0, _, min_x0, max_x0, _, _) = map_weightmap_subsection_texel(2.9, 1.0, 3, 2, sb, sub_off, tex_w, tex_h);
    assert_eq!((min_x0, max_x0), (0, 3));
    assert!(px0 >= 0.0 && px0 <= 3.0);
    let (px1, _, min_x1, max_x1, _, _) = map_weightmap_subsection_texel(3.1, 1.0, 3, 2, sb, sub_off, tex_w, tex_h);
    assert_eq!((min_x1, max_x1), (4, 7));
    assert!(px1 >= 4.0 && px1 <= 7.0);
}

#[test]
fn weightmap_extracts_and_normalizes_4_and_8_layers_plus_fail_closed_fallback() {
    // Place exe_base inside our synthetic memory slice so GNamePool resolves real FName strings!
    const BASE: u64 = 0x01_0000_0000;
    // Choose exe_base so exe_base + GNAME_POOL_RVA + 0x10 lands at BASE + 0x100.
    let exe_base = (BASE + 0x100) - u64::from(globals::GNAME_POOL_RVA) - 0x10;
    const FNAME_BLOCK: u64 = BASE + 0x200;
    const COLLISION_COMP: u64 = BASE + 0x1000;
    const LANDSCAPE_COMP: u64 = BASE + 0x2000;
    const ALLOC_ARR: u64 = BASE + 0x3000;
    const TEX_ARR: u64 = BASE + 0x3200;
    const LAYER_INFOS: u64 = BASE + 0x3400;
    const TEX0: u64 = BASE + 0x4000;
    const TEX1: u64 = BASE + 0x4400;

    let mut mem = vec![0u8; 0x8000];

    // Wire CollisionComponent -> RenderComponentRef -> LandscapeComponent.
    write_bytes(
        &mut mem,
        BASE,
        COLLISION_COMP + offsets::COLLISION_RENDER_COMPONENT_REF,
        &LANDSCAPE_COMP.to_le_bytes(),
    );

    // Configure 3x3 quads (4x4 vertices, 1 subsection) on LandscapeComponent.
    write_bytes(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_SECTION_BASE_X,
        &12i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_SECTION_BASE_Y,
        &24i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_SIZE_QUADS,
        &3i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_SUBSECTION_SIZE_QUADS,
        &3i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_NUM_SUBSECTIONS,
        &1i32.to_le_bytes(),
    );
    for (k, v) in [0.25f64, 0.25, 0.125, 0.125].iter().enumerate() {
        write_bytes(
            &mut mem,
            BASE,
            LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_SCALE_BIAS + (k * 8) as u64,
            &v.to_le_bytes(),
        );
    }
    write_bytes(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET,
        &1.0f32.to_le_bytes(),
    );

    // 8 layers across 2 RGBA8 weightmap textures (4 channels each).
    let names = [
        "DrySand",
        "WetSand",
        "BeachGrass",
        "CliffRock",
        "ForestDirt",
        "BeachPebbles",
        "MountainSnow",
        "CustomModLayer",
    ];
    let mut fname_off = 2u64;
    for (i, &name) in names.iter().enumerate() {
        let ci = write_fname_pool_entry(&mut mem, BASE, exe_base, FNAME_BLOCK, fname_off, name);
        fname_off += (2 + name.len() as u64 + 1) & !1;
        let li_ptr = LAYER_INFOS + (i as u64) * 0x60;
        write_bytes(&mut mem, BASE, li_ptr + offsets::LLIO_LAYER_NAME, &ci.to_le_bytes());
        write_bytes(&mut mem, BASE, li_ptr + offsets::LLIO_HARDNESS, &0.75f32.to_le_bytes());
        let alloc = ALLOC_ARR + (i as u64) * offsets::WLA_STRIDE;
        write_bytes(&mut mem, BASE, alloc + offsets::WLA_LAYER_INFO, &li_ptr.to_le_bytes());
        write_bytes(&mut mem, BASE, alloc + offsets::WLA_TEXTURE_INDEX, &[(i / 4) as u8]);
        write_bytes(&mut mem, BASE, alloc + offsets::WLA_TEXTURE_CHANNEL, &[(i % 4) as u8]);
    }

    // Write 4x4 RGBA8 pixels for TEX0 and TEX1 (unnormalized raw values to prove exact normalization).
    let mut pix0 = vec![0u8; 4 * 4 * 4];
    let mut pix1 = vec![0u8; 4 * 4 * 4];
    for y in 0..4usize {
        for x in 0..4usize {
            let o = (y * 4 + x) * 4;
            // Deliberately unnormalized sum = 100+60+40+20 + 20+10+5+5 = 260 (>255)
            pix0[o..o + 4].copy_from_slice(&[100, 60, 40, 20]);
            pix1[o..o + 4].copy_from_slice(&[20, 10, 5, 5]);
        }
    }
    write_rgba8_texture(
        &mut mem,
        BASE,
        TEX0,
        TEX0 + 0x200,
        TEX0 + 0x260,
        TEX0 + 0x280,
        TEX0 + 0x300,
        4,
        4,
        &pix0,
    );
    write_rgba8_texture(
        &mut mem,
        BASE,
        TEX1,
        TEX1 + 0x200,
        TEX1 + 0x260,
        TEX1 + 0x280,
        TEX1 + 0x300,
        4,
        4,
        &pix1,
    );

    write_bytes(&mut mem, BASE, TEX_ARR, &TEX0.to_le_bytes());
    write_bytes(&mut mem, BASE, TEX_ARR + 8, &TEX1.to_le_bytes());
    write_tarray(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_TEXTURES,
        TEX_ARR,
        2,
    );

    // --- Case A: 4-layer extraction via Chaos collision component back-pointer ---
    write_tarray(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS,
        ALLOC_ARR,
        4,
    );
    let tile = LandscapeTilePod {
        component_ptr: COLLISION_COMP,
        _pad0: 1,
        ..Default::default()
    };
    let reader = SliceMemory::new(BASE, &mem);
    let wm4 = read_landscape_weightmap_tile(&reader, exe_base, &tile).expect("4-layer tile");
    assert_eq!(wm4.landscape_component_ptr, LANDSCAPE_COMP);
    assert_eq!(wm4.layers.len(), 4);
    assert!(wm4.splat1_rgba8.is_empty());
    assert_eq!(wm4.layers[0].layer_name, "DrySand");
    assert_eq!(wm4.layers[0].layer_kind, LandscapeLayerKind::DrySand);
    assert_eq!(wm4.layers[1].layer_kind, LandscapeLayerKind::WetSand);
    assert_eq!(wm4.layers[2].layer_kind, LandscapeLayerKind::Grass);
    assert_eq!(wm4.layers[3].layer_kind, LandscapeLayerKind::Rock);
    assert!(!wm4.used_fallback_weights);
    let sum4: u32 = wm4.splat0_rgba8[0..4].iter().map(|&b| u32::from(b)).sum();
    assert_eq!(sum4, 255);

    // --- Case B: 8-layer extraction across 2 textures ---
    write_tarray(
        &mut mem,
        BASE,
        LANDSCAPE_COMP + offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS,
        ALLOC_ARR,
        8,
    );
    let reader8 = SliceMemory::new(BASE, &mem);
    let wm8 = read_landscape_weightmap_tile(&reader8, exe_base, &tile).expect("8-layer tile");
    assert_eq!(wm8.layers.len(), 8);
    assert_eq!(wm8.splat1_rgba8.len(), 4 * 4 * 4);
    assert_eq!(wm8.layers[4].layer_kind, LandscapeLayerKind::Dirt);
    assert_eq!(wm8.layers[5].layer_kind, LandscapeLayerKind::Pebbles);
    assert_eq!(wm8.layers[6].layer_kind, LandscapeLayerKind::Snow);
    assert_eq!(wm8.layers[7].layer_kind, LandscapeLayerKind::Other);
    assert_eq!(wm8.referenced_texture_count, 2);
    assert_eq!(wm8.readable_texture_count, 2);
    for t in 0..(4 * 4) {
        let s0: u32 = wm8.splat0_rgba8[t * 4..t * 4 + 4].iter().map(|&b| u32::from(b)).sum();
        let s1: u32 = wm8.splat1_rgba8[t * 4..t * 4 + 4].iter().map(|&b| u32::from(b)).sum();
        assert_eq!(s0 + s1, 255, "8-layer weights must sum to exact 255");
        let sem_s: u32 = wm8.semantic_splat_rgba8[t * 4..t * 4 + 4]
            .iter()
            .map(|&b| u32::from(b))
            .sum();
        assert_eq!(sem_s, 255, "semantic splat must sum to exact 255");
    }

    // --- Case C: Sparse/unreadable TEX1 fail-closed fallback ---
    write_bytes(&mut mem, BASE, TEX1 + TEX2D_PLATFORM_DATA, &0u64.to_le_bytes());
    let reader_sparse = SliceMemory::new(BASE, &mem);
    let wm_sparse = read_landscape_weightmap_tile(&reader_sparse, exe_base, &tile).expect("sparse fallback tile");
    assert_eq!(wm_sparse.referenced_texture_count, 2);
    assert_eq!(wm_sparse.readable_texture_count, 1);
    assert!(wm_sparse.used_fallback_weights);
    assert!(wm_sparse.layers[0].source_readable);
    assert!(!wm_sparse.layers[4].source_readable);
    let w = wm_sparse.weights_at_texel(1, 1);
    let sum_f: f32 = w.iter().sum();
    assert!((sum_f - 1.0).abs() < 0.01);
    assert_eq!(w[4], 0.0);
}

#[test]
fn data_mask_layers_do_not_drown_visual_grass_in_semantic_splat() {
    // Classification: every Data_* layer is Other, never a visual kind.
    for name in ["Data_Sandiness", "Data_Rockiness", "Data_Fertility", "Data_Wetness"] {
        assert!(is_data_mask_layer_name(name), "{name} is a data mask");
        assert_eq!(
            LandscapeLayerKind::from_layer_name(name),
            LandscapeLayerKind::Other,
            "{name} must not classify as a visual layer"
        );
    }
    assert!(is_data_mask_layer_name("Mask_Slope"));
    assert!(is_data_mask_layer_name("PCG_Density"));
    assert!(!is_data_mask_layer_name("Grass_and_UW_Grass"));
    assert!(!is_data_mask_layer_name("Beach_Sands"));
    assert_eq!(
        LandscapeLayerKind::from_layer_name("Data_Sandiness"),
        LandscapeLayerKind::Other
    );
    assert_eq!(
        LandscapeLayerKind::from_layer_name("Grass_and_UW_Grass"),
        LandscapeLayerKind::Grass
    );

    // Exact 8 Island layers, hillside paint drowned by data masks.
    let layer_names = [
        "Cliff_Talus_Gravel",
        "Grass_and_UW_Grass",
        "Data_Rockiness",
        "Data_Fertility",
        "Data_Sandiness",
        "Jungle_and_Coral",
        "Riverbed",
        "Beach_Sands",
    ];
    let layers: Vec<WeightmapLayerInfo> = layer_names
        .iter()
        .enumerate()
        .map(|(i, name)| WeightmapLayerInfo {
            layer_name: (*name).to_string(),
            layer_kind: LandscapeLayerKind::from_layer_name(name),
            layer_info_ptr: 0,
            phys_material_ptr: 0,
            hardness: 0.5,
            blend_method: 0,
            texture_index: (i / 4) as u8,
            channel: (i % 4) as u8,
            source_readable: true,
        })
        .collect();
    // Grass_and_UW_Grass=0.35, Jungle_and_Coral=0.15 (both Grass),
    // Data_Sandiness=Data_Fertility=Data_Rockiness=1.0.
    let raw_w: [f32; MAX_WEIGHTMAP_LAYERS] = [0.0, 0.35, 1.0, 1.0, 1.0, 0.15, 0.0, 0.0];
    let sem_f = semantic_splat_f32(&raw_w, &layers);
    let sem_q8 = quantize_normalized_weights_u8(&sem_f, 4);
    assert_eq!(
        sem_q8[0..4],
        [0, 0, 255, 0],
        "hillside must be 100% Grass (B=255, R=0, A=0), got {:?}",
        &sem_q8[0..4]
    );

    // No visual weight at all: data layers still fold in (Other -> A)
    // instead of collapsing the texel to the quantizer's R=255 fallback.
    let data_only: [f32; MAX_WEIGHTMAP_LAYERS] = [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    let sem_q8 = quantize_normalized_weights_u8(&semantic_splat_f32(&data_only, &layers), 4);
    assert_eq!(sem_q8[0..4], [0, 0, 0, 255]);

    // 3H.2 preserved: `Data_Wetness` stays readable via splat0 for
    // WetSand shoreline sampling (kind Other + "wetness" name).
    let wet_layers: Vec<WeightmapLayerInfo> = [
        "Data_Wetness",
        "Beach_Sands",
        "Cliff_Talus_Gravel",
        "Riverbed",
        "Grass_and_UW_Grass",
        "Jungle_and_Coral",
        "Data_Rockiness",
        "Data_Fertility",
    ]
    .iter()
    .enumerate()
    .map(|(i, name)| WeightmapLayerInfo {
        layer_name: (*name).to_string(),
        layer_kind: LandscapeLayerKind::from_layer_name(name),
        layer_info_ptr: 0,
        phys_material_ptr: 0,
        hardness: 0.5,
        blend_method: 0,
        texture_index: (i / 4) as u8,
        channel: (i % 4) as u8,
        source_readable: true,
    })
    .collect();
    let wm = LandscapeWeightmapTile {
        landscape_component_ptr: 0x6000,
        landscape_proxy_ptr: 0,
        section_base_x: 0,
        section_base_y: 0,
        component_size_quads: 0,
        subsection_size_quads: 0,
        num_subsections: 1,
        weightmap_scale_bias: [0.0; 4],
        weightmap_subsection_offset: 0.0,
        width: 1,
        height: 1,
        layers: wet_layers,
        splat0_rgba8: vec![60, 120, 45, 30],
        splat1_rgba8: vec![0, 0, 0, 0],
        semantic_splat_rgba8: vec![0, 0, 255, 0],
        referenced_texture_count: 2,
        readable_texture_count: 2,
        used_fallback_weights: false,
    };
    // WetSand family = Data_Wetness(60) + gravel(45) + riverbed(30).
    let wet_w = wm.sample_kind_weight(0.5, 0.5, LandscapeLayerKind::WetSand);
    assert!(wet_w > 0.5, "Data_Wetness shoreline weight must survive: {wet_w}");
}

#[test]
fn weightmap_decodes_bgra8_and_bc3_compressed_textures_with_exact_channel_swizzle() {
    const BASE: u64 = 0x40_0000;
    const COMP: u64 = BASE + 0x1000;
    const ALLOC_ARR: u64 = BASE + 0x2000;
    const TEX_ARR: u64 = BASE + 0x2200;
    const TEX_BGRA: u64 = BASE + 0x2400;
    const TEX_BC3: u64 = BASE + 0x2C00;
    let mut mem = vec![0u8; 0x4000];

    write_bytes(&mut mem, BASE, COMP + offsets::COMP_SIZE_QUADS, &3i32.to_le_bytes());
    write_bytes(
        &mut mem,
        BASE,
        COMP + offsets::COMP_SUBSECTION_SIZE_QUADS,
        &3i32.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        COMP + offsets::COMP_NUM_SUBSECTIONS,
        &1i32.to_le_bytes(),
    );
    for (k, v) in [0.25f64, 0.25, 0.125, 0.125].iter().enumerate() {
        write_bytes(
            &mut mem,
            BASE,
            COMP + offsets::COMP_WEIGHTMAP_SCALE_BIAS + (k * 8) as u64,
            &v.to_le_bytes(),
        );
    }
    write_bytes(
        &mut mem,
        BASE,
        COMP + offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET,
        &1.0f32.to_le_bytes(),
    );

    // TEX0 = 4x4 PF_B8G8R8A8 (ID 2): B=0, G=51, R=204, A=0 -> decoded RGBA = [204, 51, 0, 0] (80% R, 20% G).
    let mut bgra = vec![0u8; 4 * 4 * 4];
    for px in bgra.chunks_exact_mut(4) {
        px.copy_from_slice(&[0u8, 51, 204, 0]);
    }
    write_bytes(
        &mut mem,
        BASE,
        TEX_BGRA + TEX2D_PLATFORM_DATA,
        &(TEX_BGRA + 0x200).to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        TEX_BGRA + 0x200 + PLATFORM_DATA_PIXEL_FORMAT,
        &[2u8, 0, 0, 0],
    );
    write_tarray(
        &mut mem,
        BASE,
        TEX_BGRA + 0x200 + PLATFORM_DATA_MIPS,
        TEX_BGRA + 0x260,
        1,
    );
    write_bytes(&mut mem, BASE, TEX_BGRA + 0x260, &(TEX_BGRA + 0x280).to_le_bytes());
    write_bytes(
        &mut mem,
        BASE,
        TEX_BGRA + 0x280 + MIP_BULK_DATA,
        &(TEX_BGRA + 0x300).to_le_bytes(),
    );
    write_bytes(&mut mem, BASE, TEX_BGRA + 0x280 + MIP_BULK_SIZE_5B, &[64, 0, 0, 0, 0]);
    write_bytes(&mut mem, BASE, TEX_BGRA + 0x280 + MIP_SIZE_X, &4u16.to_le_bytes());
    write_bytes(&mut mem, BASE, TEX_BGRA + 0x280 + MIP_SIZE_Y, &4u16.to_le_bytes());
    write_bytes(&mut mem, BASE, TEX_BGRA + 0x300, &bgra);

    // TEX1 = 4x4 PF_DXT5 / BC3 (ID 7): 1 block (16 bytes) encoding solid Alpha = 255, RGB = (0, 0, 0).
    // BC3 alpha block: a0=255, a1=255, indices=0 -> alpha=255 everywhere. Color block: c0=0, c1=0, indices=0 -> RGB=0.
    let bc3_block: [u8; 16] = [255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    write_bytes(
        &mut mem,
        BASE,
        TEX_BC3 + TEX2D_PLATFORM_DATA,
        &(TEX_BC3 + 0x200).to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        TEX_BC3 + 0x200 + PLATFORM_DATA_PIXEL_FORMAT,
        &[7u8, 0, 0, 0],
    );
    write_tarray(&mut mem, BASE, TEX_BC3 + 0x200 + PLATFORM_DATA_MIPS, TEX_BC3 + 0x260, 1);
    write_bytes(&mut mem, BASE, TEX_BC3 + 0x260, &(TEX_BC3 + 0x280).to_le_bytes());
    write_bytes(
        &mut mem,
        BASE,
        TEX_BC3 + 0x280 + MIP_BULK_DATA,
        &(TEX_BC3 + 0x300).to_le_bytes(),
    );
    write_bytes(&mut mem, BASE, TEX_BC3 + 0x280 + MIP_BULK_SIZE_5B, &[16, 0, 0, 0, 0]);
    write_bytes(&mut mem, BASE, TEX_BC3 + 0x280 + MIP_SIZE_X, &4u16.to_le_bytes());
    write_bytes(&mut mem, BASE, TEX_BC3 + 0x280 + MIP_SIZE_Y, &4u16.to_le_bytes());
    write_bytes(&mut mem, BASE, TEX_BC3 + 0x300, &bc3_block);

    // Allocations: Layer 0 = TEX0.R (204), Layer 1 = TEX0.G (51), Layer 2 = TEX1.A (255).
    // Normalized weights: 204/510 = 0.40, 51/510 = 0.10, 255/510 = 0.50!
    for (i, (ti, ch)) in [(0u8, 0u8), (0, 1), (1, 3)].iter().enumerate() {
        let a = ALLOC_ARR + (i as u64) * offsets::WLA_STRIDE;
        write_bytes(&mut mem, BASE, a + offsets::WLA_TEXTURE_INDEX, &[*ti]);
        write_bytes(&mut mem, BASE, a + offsets::WLA_TEXTURE_CHANNEL, &[*ch]);
    }
    write_bytes(&mut mem, BASE, TEX_ARR, &TEX_BGRA.to_le_bytes());
    write_bytes(&mut mem, BASE, TEX_ARR + 8, &TEX_BC3.to_le_bytes());
    // Place in MobileWeightmap* arrays to also prove automatic Mobile fallback when desktop arrays are empty!
    write_tarray(
        &mut mem,
        BASE,
        COMP + offsets::COMP_MOBILE_WEIGHTMAP_TEXTURES,
        TEX_ARR,
        2,
    );
    write_tarray(
        &mut mem,
        BASE,
        COMP + offsets::COMP_MOBILE_WEIGHTMAP_LAYER_ALLOCATIONS,
        ALLOC_ARR,
        3,
    );

    let wm =
        read_landscape_weightmap_component(&SliceMemory::new(BASE, &mem), 0, COMP).expect("mobile BGRA8+BC3 weightmap");
    assert_eq!(wm.layers.len(), 3);
    assert_eq!(wm.readable_texture_count, 2);
    let w = wm.weights_at_texel(2, 2);
    assert!((w[0] - 0.40).abs() < 0.01, "expected 0.40 got {}", w[0]);
    assert!((w[1] - 0.10).abs() < 0.01, "expected 0.10 got {}", w[1]);
    assert!((w[2] - 0.50).abs() < 0.01, "expected 0.50 got {}", w[2]);
}

#[test]
fn proxy_helpers_grass_slice_count_and_elevation_slope_fallback_work() {
    const BASE: u64 = 0x50_0000;
    const PROXY: u64 = BASE + 0x1000;
    const COMP: u64 = BASE + 0x2000;
    const FOLIAGE: u64 = BASE + 0x3000;
    const MAT: u64 = BASE + 0x3400;
    const GRASS_DATA: u64 = BASE + 0x3800;
    const PTR_LIST_COMP: u64 = BASE + 0x3A00;
    const PTR_LIST_FOL: u64 = BASE + 0x3B00;
    let mut mem = vec![0u8; 0x4000];

    write_bytes(
        &mut mem,
        BASE,
        PROXY + offsets::PROXY_LANDSCAPE_MATERIAL,
        &MAT.to_le_bytes(),
    );
    write_bytes(&mut mem, BASE, PTR_LIST_COMP, &COMP.to_le_bytes());
    write_bytes(&mut mem, BASE, PTR_LIST_FOL, &FOLIAGE.to_le_bytes());
    write_tarray(
        &mut mem,
        BASE,
        PROXY + offsets::PROXY_LANDSCAPE_COMPONENTS,
        PTR_LIST_COMP,
        1,
    );
    write_tarray(
        &mut mem,
        BASE,
        PROXY + offsets::PROXY_FOLIAGE_COMPONENTS,
        PTR_LIST_FOL,
        1,
    );
    write_bytes(
        &mut mem,
        BASE,
        COMP + offsets::COMP_GRASS_DATA_PTR,
        &GRASS_DATA.to_le_bytes(),
    );
    write_bytes(
        &mut mem,
        BASE,
        GRASS_DATA + offsets::GRASS_DATA_SLICE_COUNT,
        &7i32.to_le_bytes(),
    );

    let reader = SliceMemory::new(BASE, &mem);
    assert_eq!(read_landscape_proxy_material(&reader, PROXY), Some(MAT));
    assert_eq!(read_landscape_proxy_components(&reader, PROXY), vec![COMP]);
    assert_eq!(read_landscape_proxy_foliage_components(&reader, PROXY), vec![FOLIAGE]);
    let tile = LandscapeTilePod {
        component_ptr: COMP,
        _pad0: 0,
        ..Default::default()
    };
    assert_eq!(read_landscape_grass_slice_count(&reader, &tile), Some(7));

    // Verify elevation/slope fallback produces wet sand near water, dry sand mid-beach, grass inland, rock on cliffs.
    let mesh = LandscapeMeshData {
        positions: vec![
            [0.0, 0.0, 10.0],      // shoreline -> WetSand
            [100.0, 0.0, 300.0],   // beach -> DrySand
            [0.0, 100.0, 1500.0],  // upland flat -> Grass
            [100.0, 100.0, 800.0], // cliff -> Rock
        ],
        normals: vec![
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.85, 0.0, 0.52], // steep ~59 deg slope
        ],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
        indices: Vec::new(),
        min_local: [0.0, 0.0, 10.0],
        max_local: [100.0, 100.0, 1500.0],
    };
    let chaos_tile = LandscapeTilePod {
        component_ptr: COMP,
        transform: TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [0.0, 0.0, 0.0],
            scale_xyz: [1.0, 1.0, 1.0],
        },
        _pad0: 1,
        ..Default::default()
    };
    let fb = synthesize_elevation_slope_weightmap(&chaos_tile, &mesh, 0.0).expect("fallback wm");
    assert!(fb.used_fallback_weights);
    assert!(fb.weights_at_texel(0, 0)[1] > 0.7, "shoreline should be WetSand");
    assert!(fb.weights_at_texel(1, 0)[0] > 0.7, "mid-beach should be DrySand");
    assert!(fb.weights_at_texel(0, 1)[2] > 0.7, "upland flat should be Grass");
    assert!(fb.weights_at_texel(1, 1)[3] > 0.5, "steep cliff should be Rock");
}
