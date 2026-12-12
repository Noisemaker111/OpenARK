//! Procedural ARK Island test-scene builder (terrain, foliage, skeletal dinos, lights, Slate HUD).

use super::*;

// ============================================================================
// Procedural ARK Island Test Scene Builder (Terrain + Foliage + Skeletal Dinos + Lights + Slate HUD)
// ============================================================================

/// Builds a rich deterministic ARK test scene at `(width, height)` with:
/// - Multi-elevation island terrain (beach, grassy clearing, volcanic ridge)
/// - Instanced palm trees, foliage shrubs, and basalt boulders
/// - Animated multi-bone skeletal dinos using `BoneMatrix3x4` GPU skinning
/// - Directional sun + warm campfire `PointSpotLight`s
/// - Native-style Slate HUD overlay (top status bar, bottom hotbar slots, center crosshair)
pub fn build_ark_test_scene(width: u32, height: u32, anim_phase: f32) -> RenderSceneInput {
    let mut header = SceneFrameHeader::new(EngineFlavor::AsaUe58, width, height);
    let eye = [0.0, 9.5, 36.0];
    let target = [0.0, 5.5, -18.0];
    let view = mat4_look_at_rh(eye, target, [0.0, 1.0, 0.0]);
    let proj = mat4_perspective_rh_zo(55.0_f32.to_radians(), width as f32 / height as f32, 0.5, 800.0);
    let sun_dir = vec3_normalize([0.52, 0.68, 0.52]);
    let sun_eye = [sun_dir[0] * 110.0, sun_dir[1] * 110.0, sun_dir[2] * 110.0];
    let sun_view = mat4_look_at_rh(sun_eye, [0.0, 3.0, -5.0], [0.0, 1.0, 0.0]);
    let sun_proj = mat4_ortho_rh_zo(-80.0, 80.0, -60.0, 60.0, 1.0, 260.0);

    header.camera_pos_near = [eye[0], eye[1], eye[2], 0.5];
    header.camera_forward_far = [0.0, -0.07, -0.997, 800.0];
    header.view_matrix = view;
    header.proj_matrix = proj;
    header.view_proj_matrix = mat4_mul(&proj, &view);
    header.prev_view_proj_matrix = header.view_proj_matrix;
    header.sun_view_proj_matrix = mat4_mul(&sun_proj, &sun_view);
    header.sun_direction = [sun_dir[0], sun_dir[1], sun_dir[2], 0.0093];
    header.exposure = 1.15;

    // Materials: 0=Basalt Rock, 1=Tree Trunk, 2=Lush Foliage Canopy, 3=Rex Crimson Scale, 4=Raptor Teal Scale
    let materials = vec![
        MaterialDesc {
            base_color: [0.30, 0.29, 0.27, 1.0],
            pbr_params: [0.85, 0.05, 0.5, 0.0],
            pipeline_bucket: PipelineBucket::Opaque as u32,
            ..Default::default()
        },
        MaterialDesc {
            base_color: [0.36, 0.24, 0.14, 1.0],
            pbr_params: [0.88, 0.0, 0.5, 0.0],
            pipeline_bucket: PipelineBucket::Opaque as u32,
            ..Default::default()
        },
        MaterialDesc {
            base_color: [0.14, 0.42, 0.12, 1.0],
            pbr_params: [0.65, 0.0, 0.45, 0.08],
            pipeline_bucket: PipelineBucket::Foliage as u32,
            ..Default::default()
        },
        MaterialDesc {
            base_color: [0.58, 0.18, 0.12, 1.0],
            pbr_params: [0.48, 0.05, 0.5, 0.0],
            pipeline_bucket: PipelineBucket::Skeletal as u32,
            ..Default::default()
        },
        MaterialDesc {
            base_color: [0.14, 0.46, 0.44, 1.0],
            pbr_params: [0.42, 0.08, 0.5, 0.0],
            pipeline_bucket: PipelineBucket::Skeletal as u32,
            ..Default::default()
        },
    ];

    // Static mega-buffer: Mesh 0 = Boulder box, Mesh 1 = Tree trunk pillar, Mesh 2 = Foliage crown pyramid
    let mut static_vertices = Vec::new();
    let mut static_indices = Vec::new();
    let mut meshes = Vec::new();

    meshes.push(append_box_mesh(
        0,
        &mut static_vertices,
        &mut static_indices,
        [1.4, 1.0, 1.3],
        [0.0, 0.9, 0.0],
    ));
    meshes.push(append_box_mesh(
        1,
        &mut static_vertices,
        &mut static_indices,
        [0.45, 3.2, 0.45],
        [0.0, 3.2, 0.0],
    ));
    meshes.push(append_box_mesh(
        2,
        &mut static_vertices,
        &mut static_indices,
        [2.4, 1.5, 2.4],
        [0.0, 6.8, 0.0],
    ));

    // Procedural terrain (64x64 grid covering [-90..90] x [-110..70])
    let (terrain_vertices, terrain_indices, landscape_chunks) = build_terrain_mesh(64);
    header.terrain_chunk_count = landscape_chunks.len() as u32;

    // Instanced rocks, trees & foliage across the island
    let mut instances = Vec::new();
    for i in 0..90u32 {
        let angle = (i as f32) * 2.399_963_2;
        let radius = 14.0 + ((i as f32) / 90.0).sqrt() * 62.0;
        let x = radius * angle.cos();
        let z = -14.0 + radius * angle.sin() * 0.7;
        // Keep central camera sightline open for the hero skeletal dinos
        if x.abs() < 8.0 && (-16.0..=28.0).contains(&z) {
            continue;
        }
        let y = sample_terrain_height(x, z);
        if i % 3 == 0 {
            let s = 0.8 + ((i % 5) as f32) * 0.35;
            instances.push(MeshInstance::new(
                mat3x4_trs([x, y - 0.2, z], angle, [s, s * 0.85, s]),
                [x - 2.0 * s, y - 1.0, z - 2.0 * s],
                [x + 2.0 * s, y + 2.5 * s, z + 2.0 * s],
                0,
                0,
                vis_mask::ALL_VISIBLE,
                PipelineBucket::Opaque,
            ));
        } else {
            let s = 0.85 + ((i % 4) as f32) * 0.25;
            // Trunk
            instances.push(MeshInstance::new(
                mat3x4_trs([x, y - 0.1, z], angle, [s, s, s]),
                [x - s, y, z - s],
                [x + s, y + 6.5 * s, z + s],
                1,
                1,
                vis_mask::ALL_VISIBLE,
                PipelineBucket::Opaque,
            ));
            // Foliage crown
            instances.push(MeshInstance::new(
                mat3x4_trs([x, y - 0.1, z], angle * 1.3, [s, s, s]),
                [x - 2.6 * s, y + 5.0 * s, z - 2.6 * s],
                [x + 2.6 * s, y + 8.8 * s, z + 2.6 * s],
                2,
                2,
                vis_mask::ALL_VISIBLE,
                PipelineBucket::Foliage,
            ));
        }
    }

    // Articulated 4-bone skeletal dino mesh (Mesh 3): bone 0=pelvis/torso, 1=head/neck, 2=tail, 3=legs
    let (skinned_vertices, skinned_indices, dino_mesh_desc) = build_skinned_dino_mesh(3);
    meshes.push(dino_mesh_desc);

    let mut skeletal_instances = Vec::new();
    let mut bone_matrices = Vec::new();
    let dino_placements: [([f32; 2], f32, f32, u32); 6] = [
        ([-3.5, 4.0], 0.35, 1.35, 3),  // Hero Crimson Rex left-center
        ([5.5, -2.0], -0.45, 1.10, 4), // Teal Raptor right-center
        ([-11.0, -14.0], 0.80, 1.25, 3),
        ([12.0, -18.0], -0.90, 1.05, 4),
        ([0.5, -16.0], 0.10, 1.45, 3),
        ([-7.0, 11.0], 0.60, 0.95, 4),
    ];
    for (idx, &([x, z], yaw, scale, mat_id)) in dino_placements.iter().enumerate() {
        let y = sample_terrain_height(x, z);
        let bone_offset = bone_matrices.len() as u32;
        let phase = anim_phase + idx as f32 * 0.9;
        // 4 real animated 3x4 affine bone matrices
        bone_matrices.push(BoneMatrix3x4 {
            rows: mat3x4_pitch_translate([0.0, 0.08 * phase.sin(), 0.0], 0.04 * phase.cos(), [1.0; 3]),
        });
        bone_matrices.push(BoneMatrix3x4 {
            rows: mat3x4_pitch_translate([0.0, 0.18 * phase.sin(), 0.0], 0.18 * phase.sin(), [1.0; 3]),
        });
        bone_matrices.push(BoneMatrix3x4 {
            rows: mat3x4_trs([0.0, 0.0, 0.0], 0.25 * phase.cos(), [1.0; 3]),
        });
        bone_matrices.push(BoneMatrix3x4 {
            rows: mat3x4_pitch_translate([0.0, 0.0, 0.0], 0.22 * phase.sin(), [1.0; 3]),
        });
        skeletal_instances.push(SkeletalInstance::new(
            mat3x4_trs([x, y, z], yaw, [scale; 3]),
            [x - 4.0 * scale, y - 0.5, z - 4.0 * scale],
            [x + 4.0 * scale, y + 5.5 * scale, z + 4.0 * scale],
            3,
            mat_id,
            vis_mask::ALL_VISIBLE,
            bone_offset,
            4,
        ));
    }

    // Warm campfire / torch point lights illuminating foreground dinos & beach
    let lights = vec![
        PointSpotLight::point(
            [0.0, sample_terrain_height(0.0, 8.0) + 2.2, 8.0],
            26.0,
            [1.0, 0.58, 0.22],
            14.0,
        ),
        PointSpotLight::point(
            [-9.0, sample_terrain_height(-9.0, -4.0) + 2.5, -4.0],
            22.0,
            [0.35, 0.78, 1.0],
            10.0,
        ),
    ];
    header.point_light_count = lights.len() as u32;

    // Native-style UE Slate HUD overlay (top status bar, bottom hotbar slots, center crosshair)
    let slate_desc = SlateCompositeDesc::full_screen(width, height, 0);
    let slate_rgba = build_slate_hud_overlay(width, height);

    RenderSceneInput {
        header,
        meshes,
        materials,
        static_vertices,
        static_indices,
        instances,
        terrain_vertices,
        terrain_indices,
        landscape_chunks,
        skinned_vertices,
        skinned_indices,
        skeletal_instances,
        bone_matrices,
        lights,
        slate_desc,
        slate_rgba,
    }
}

fn sample_terrain_height(x: f32, z: f32) -> f32 {
    let ridge = ((z + 45.0) * 0.055).cos() * 4.5 + (x * 0.045).sin() * 2.8;
    let hill = ((-z - 25.0).max(0.0) * 0.14).min(12.0);
    let shore_dip = ((z - 22.0).max(0.0) * 0.10).min(3.0);
    (2.4 + ridge * 0.55 + hill - shore_dip).max(-0.6)
}

fn build_terrain_mesh(grid: u32) -> (Vec<StaticVertex>, Vec<u32>, Vec<LandscapeChunkDesc>) {
    let x_min = -95.0f32;
    let x_max = 95.0f32;
    let z_min = -115.0f32;
    let z_max = 65.0f32;
    let step_x = (x_max - x_min) / (grid - 1) as f32;
    let step_z = (z_max - z_min) / (grid - 1) as f32;

    let mut verts = Vec::with_capacity((grid * grid) as usize);
    for gz in 0..grid {
        for gx in 0..grid {
            let x = x_min + gx as f32 * step_x;
            let z = z_min + gz as f32 * step_z;
            let y = sample_terrain_height(x, z);
            let h_l = sample_terrain_height(x - 0.5, z);
            let h_r = sample_terrain_height(x + 0.5, z);
            let h_d = sample_terrain_height(x, z - 0.5);
            let h_u = sample_terrain_height(x, z + 0.5);
            let n = vec3_normalize([h_l - h_r, 1.0, h_d - h_u]);
            verts.push(StaticVertex {
                pos: [x, y, z],
                normal: n,
                uv: [gx as f32 / (grid - 1) as f32, gz as f32 / (grid - 1) as f32],
            });
        }
    }

    let mut indices = Vec::with_capacity(((grid - 1) * (grid - 1) * 6) as usize);
    for gz in 0..(grid - 1) {
        for gx in 0..(grid - 1) {
            let i00 = gz * grid + gx;
            let i10 = i00 + 1;
            let i01 = i00 + grid;
            let i11 = i01 + 1;
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
        }
    }

    let chunks = vec![LandscapeChunkDesc {
        world_origin_scale: [x_min, 0.0, z_min, step_x],
        bounds_min: [x_min, -2.0, z_min, 0.0],
        bounds_max: [x_max, 22.0, z_max, 0.0],
        chunk_coords: [0, 0],
        grid_verts_per_side: grid,
        lod_level: 0,
        heightmap_handle: 0,
        splatmap_handle: 0,
        mesh_handle: 0,
        vis_mask: vis_mask::ALL_VISIBLE,
    }];

    (verts, indices, chunks)
}

fn append_box_mesh(
    handle: u32,
    verts: &mut Vec<StaticVertex>,
    indices: &mut Vec<u32>,
    half: [f32; 3],
    center: [f32; 3],
) -> MeshAssetDesc {
    let base_vertex = verts.len() as i32;
    let first_index = indices.len() as u32;
    let [hx, hy, hz] = half;
    let [cx, cy, cz] = center;

    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, 1.0],
            [[-hx, -hy, hz], [hx, -hy, hz], [hx, hy, hz], [-hx, hy, hz]],
        ),
        (
            [0.0, 0.0, -1.0],
            [[hx, -hy, -hz], [-hx, -hy, -hz], [-hx, hy, -hz], [hx, hy, -hz]],
        ),
        (
            [1.0, 0.0, 0.0],
            [[hx, -hy, hz], [hx, -hy, -hz], [hx, hy, -hz], [hx, hy, hz]],
        ),
        (
            [-1.0, 0.0, 0.0],
            [[-hx, -hy, -hz], [-hx, -hy, hz], [-hx, hy, hz], [-hx, hy, -hz]],
        ),
        (
            [0.0, 1.0, 0.0],
            [[-hx, hy, hz], [hx, hy, hz], [hx, hy, -hz], [-hx, hy, -hz]],
        ),
        (
            [0.0, -1.0, 0.0],
            [[-hx, -hy, -hz], [hx, -hy, -hz], [hx, -hy, hz], [-hx, -hy, hz]],
        ),
    ];
    let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];

    for (f_idx, (n, corners)) in faces.iter().enumerate() {
        let v0 = (f_idx * 4) as u32;
        for (c_idx, p) in corners.iter().enumerate() {
            verts.push(StaticVertex {
                pos: [p[0] + cx, p[1] + cy, p[2] + cz],
                normal: *n,
                uv: uvs[c_idx],
            });
        }
        indices.extend_from_slice(&[v0, v0 + 1, v0 + 2, v0, v0 + 2, v0 + 3]);
    }

    MeshAssetDesc {
        mesh_handle: handle,
        first_meshlet: 0,
        meshlet_count: 1,
        index_offset: first_index,
        index_count: 36,
        vertex_offset: base_vertex,
        lod_count: 1,
        flags: 0,
        local_bounds_min: [cx - hx, cy - hy, cz - hz, 0.0],
        local_bounds_max: [cx + hx, cy + hy, cz + hz, 0.0],
        lod_screen_thresholds: [0.0; 4],
    }
}

fn build_skinned_dino_mesh(handle: u32) -> (Vec<SkinnedVertex>, Vec<u32>, MeshAssetDesc) {
    let mut verts = Vec::new();
    let mut indices = Vec::new();

    // Articulated dino silhouette built from 4 weighted anatomical parts (torso, neck/head, tail, legs)
    let parts: [([f32; 3], [f32; 3], [u32; 4], [f32; 4]); 5] = [
        // Torso (bone 0)
        ([0.95, 0.85, 1.80], [0.0, 2.2, 0.0], [0, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]),
        // Neck + head (bone 1 blended with torso bone 0)
        (
            [0.65, 0.75, 1.15],
            [0.0, 3.3, 2.1],
            [1, 0, 0, 0],
            [0.85, 0.15, 0.0, 0.0],
        ),
        // Tail (bone 2 blended with torso bone 0)
        (
            [0.45, 0.45, 2.00],
            [0.0, 2.1, -2.6],
            [2, 0, 0, 0],
            [0.80, 0.20, 0.0, 0.0],
        ),
        // Left leg (bone 3)
        (
            [0.38, 1.05, 0.48],
            [-0.65, 1.05, -0.1],
            [3, 0, 0, 0],
            [0.90, 0.10, 0.0, 0.0],
        ),
        // Right leg (bone 3)
        (
            [0.38, 1.05, 0.48],
            [0.65, 1.05, -0.1],
            [3, 0, 0, 0],
            [0.90, 0.10, 0.0, 0.0],
        ),
    ];

    let mut tmp_v = Vec::new();
    let mut tmp_i = Vec::new();
    for (half, center, b_idx, b_w) in parts {
        tmp_v.clear();
        tmp_i.clear();
        let _ = append_box_mesh(0, &mut tmp_v, &mut tmp_i, half, center);
        let base = verts.len() as u32;
        for v in &tmp_v {
            verts.push(SkinnedVertex {
                pos: v.pos,
                normal: v.normal,
                uv: v.uv,
                bone_indices: b_idx,
                bone_weights: b_w,
            });
        }
        for &idx in &tmp_i {
            indices.push(base + idx);
        }
    }

    let desc = MeshAssetDesc {
        mesh_handle: handle,
        first_meshlet: 0,
        meshlet_count: 5,
        index_offset: 0,
        index_count: indices.len() as u32,
        vertex_offset: 0,
        lod_count: 1,
        flags: 0,
        local_bounds_min: [-1.5, 0.0, -4.6, 0.0],
        local_bounds_max: [1.5, 4.2, 3.3, 0.0],
        lod_screen_thresholds: [0.0; 4],
    };
    (verts, indices, desc)
}

/// Builds a crisp RGBA8 Slate HUD overlay (top status bar, bottom hotbar slots, center crosshair)
/// matching how Unreal Slate draws over our 3D render target with alpha compositing.
fn build_slate_hud_overlay(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (width * height * 4) as usize];
    let mut put = |x: u32, y: u32, rgba: [u8; 4]| {
        if x < width && y < height {
            let i = ((y * width + x) * 4) as usize;
            buf[i..i + 4].copy_from_slice(&rgba);
        }
    };

    // 1. Top-left ARK performance / tribe status pill (cyan-bordered dark glass)
    for y in 20..56.min(height) {
        for x in 24..300.min(width) {
            let border = y == 20 || y == 55 || x == 24 || x == 299;
            let px = if border { [56, 224, 240, 235] } else { [12, 20, 28, 175] };
            put(x, y, px);
        }
    }

    // 2. Bottom centered 10-slot ARK hotbar
    let slot_w = 52u32;
    let gap = 8u32;
    let slots = 10u32;
    let total_w = slots * slot_w + (slots - 1) * gap;
    let start_x = width.saturating_sub(total_w) / 2;
    let start_y = height.saturating_sub(74);
    for s in 0..slots {
        let sx = start_x + s * (slot_w + gap);
        for y in start_y..(start_y + slot_w).min(height) {
            for x in sx..(sx + slot_w).min(width) {
                let border = y == start_y || y == start_y + slot_w - 1 || x == sx || x == sx + slot_w - 1;
                let px = if border {
                    if s == 0 {
                        [245, 200, 72, 255] // Active slot highlight
                    } else {
                        [90, 195, 220, 220]
                    }
                } else {
                    [16, 24, 34, 165]
                };
                put(x, y, px);
            }
        }
    }

    // 3. Center crosshair (pure white, alpha 255)
    let cx = width / 2;
    let cy = height / 2;
    for d in 3..=10u32 {
        put(cx.saturating_sub(d), cy, [255, 255, 255, 255]);
        put(cx + d, cy, [255, 255, 255, 255]);
        put(cx, cy.saturating_sub(d), [255, 255, 255, 255]);
        put(cx, cy + d, [255, 255, 255, 255]);
    }
    put(cx, cy, [255, 255, 255, 255]);

    buf
}
