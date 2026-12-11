//! Realistic deterministic synthetic ARK world generator (Island + Multi-Layer Aberration Cave +
//! Genesis Zero-G Space) producing native `ark-ue-bridge` POD slices:
//! - `25,000` static & foliage `StaticMeshInstancePod`s (`15,000` Island + `6,000` Cave + `4,000` Space)
//! - `200` animated `60`-bone `SkeletalMeshPod` dinos (`12,000` total bones)
//! - `32` `LightPod`s (campfires, obelisks, bioluminescent cave crystals, orbital beacons)
//! - Full-3D `SpatialBvh` AABBs + dynamic mover updates
//! - Native-style `1920×1080` Slate HUD overlay (status pill, 10-slot hotbar, center crosshair)

use ark_subsystems::math::{Aabb, FastRng, Vec3};
use ark_ue_bridge::{
    LightPod, SkeletalMeshPod, StaticMeshInstancePod, TransformPod, WorldSnapshotHeader,
};
use ark_vk_renderer::math::{
    mat4_look_at_rh, mat4_mul, mat4_ortho_rh_zo, mat4_perspective_rh_zo, vec3_normalize,
};
use ark_vk_renderer::scene_abi::{
    EngineFlavor, PipelineBucket, SceneFrameHeader, SlateCompositeDesc,
};

use crate::cabi::ArkWorldSubmissionC;
use crate::pipeline::WorldSubmission;
use crate::HOST_ABI_VERSION;

/// Default LWC double-precision world origin (420 km offset) proving zero-jitter `f64 -> f32` extraction.
pub const DEFAULT_LWC_ORIGIN: [f64; 3] = [420_000.0, 12_500.0, -310_000.0];

/// Complete synthetic Island + Cave + Space world stored in flat POD arrays ready for zero-copy submission.
pub struct SyntheticArkWorld {
    pub width: u32,
    pub height: u32,
    pub world_header: WorldSnapshotHeader,
    pub frame_header: SceneFrameHeader,
    pub camera_origin_lwc: [f64; 3],

    pub static_instances: Vec<StaticMeshInstancePod>,
    pub static_mesh_handles: Vec<u32>,
    pub static_material_handles: Vec<u32>,
    pub static_buckets: Vec<PipelineBucket>,
    pub static_half_extents: Vec<[f32; 3]>,

    pub skeletal_instances: Vec<SkeletalMeshPod>,
    pub skeletal_material_handles: Vec<u32>,
    pub skeletal_mesh_handle: u32,
    pub skeletal_half_extents: [f32; 3],

    pub lights: Vec<LightPod>,
    pub bvh_aabbs: Vec<Aabb>,
    pub dynamic_bvh_moves: Vec<(u32, Aabb)>,

    pub slate_desc: SlateCompositeDesc,
    pub slate_rgba: Vec<u8>,
}

impl SyntheticArkWorld {
    /// Generates the canonical benchmark & proof world:
    /// `25,000` static/foliage instances + `200` animated `60`-bone dinos (`12,000` bones) + `32` lights + Slate HUD.
    pub fn generate_island_cave_space(
        width: u32,
        height: u32,
        flavor: EngineFlavor,
    ) -> Self {
        const STATIC_TOTAL: usize = 25_000;
        const ISLAND_COUNT: usize = 15_000;
        const CAVE_COUNT: usize = 6_000;
        const DINO_COUNT: usize = 200;
        const BONES_PER_DINO: u32 = 60;
        const LIGHT_COUNT: usize = 32;

        let mut rng = FastRng::new(0xA8C_2026_1210);
        let cam_lwc = DEFAULT_LWC_ORIGIN;

        // Camera matches `ark-vk-renderer`'s island clearing vista so foreground terrain, dinos,
        // foliage, clouds, and Slate HUD composite cleanly into a verifiable 1080p frame.
        let mut frame_header = SceneFrameHeader::new(flavor, width, height);
        let eye = [0.0f32, 9.5, 36.0];
        let target = [0.0f32, 5.5, -18.0];
        let view = mat4_look_at_rh(eye, target, [0.0, 1.0, 0.0]);
        let proj = mat4_perspective_rh_zo(
            55.0_f32.to_radians(),
            width as f32 / height as f32,
            0.5,
            800.0,
        );
        let sun_dir = vec3_normalize([0.52, 0.68, 0.52]);
        let sun_eye = [sun_dir[0] * 110.0, sun_dir[1] * 110.0, sun_dir[2] * 110.0];
        let sun_view = mat4_look_at_rh(sun_eye, [0.0, 3.0, -5.0], [0.0, 1.0, 0.0]);
        let sun_proj = mat4_ortho_rh_zo(-80.0, 80.0, -60.0, 60.0, 1.0, 260.0);

        frame_header.camera_pos_near = [eye[0], eye[1], eye[2], 0.5];
        frame_header.camera_forward_far = [0.0, -0.07, -0.997, 800.0];
        frame_header.view_matrix = view;
        frame_header.proj_matrix = proj;
        frame_header.view_proj_matrix = mat4_mul(&proj, &view);
        frame_header.prev_view_proj_matrix = frame_header.view_proj_matrix;
        frame_header.sun_view_proj_matrix = mat4_mul(&sun_proj, &sun_view);
        frame_header.sun_direction = [sun_dir[0], sun_dir[1], sun_dir[2], 0.0093];
        frame_header.exposure = 1.15;

        let world_header = WorldSnapshotHeader {
            world_ptr: 0x0000_01A0_0000_1000,
            persistent_level_ptr: 0x0000_01A0_0001_0000,
            levels_data_ptr: 0x0000_01A0_0002_0000,
            level_count: 3, // Island + Aberration Cave + Space Belt
            _pad0: 0,
            scene_ptr: 0x0000_01A0_0003_0000,
            physics_scene_ptr: 0x0000_01A0_0004_0000,
            net_driver_ptr: 0x0000_01A0_0005_0000,
            time_seconds: 120.0,
        };

        let mut static_instances = Vec::with_capacity(STATIC_TOTAL);
        let mut static_mesh_handles = Vec::with_capacity(STATIC_TOTAL);
        let mut static_material_handles = Vec::with_capacity(STATIC_TOTAL);
        let mut static_buckets = Vec::with_capacity(STATIC_TOTAL);
        let mut static_half_extents = Vec::with_capacity(STATIC_TOTAL);
        let mut bvh_aabbs = Vec::with_capacity(STATIC_TOTAL);

        for i in 0..STATIC_TOTAL {
            let (x, y, z, yaw, scale, mesh_id, mat_id, bucket, half_ext, hidden) =
                if i < ISLAND_COUNT {
                    // Biome 1: Outdoor Island (hero foreground ring + wide 1,200m jungle/coast spread)
                    if i < 120 {
                        // Curated scenic clearing ring matching `ark-vk-renderer` visual proof
                        let angle = (i as f32) * 2.399_963_2;
                        let radius = 15.0 + ((i as f32) / 120.0).sqrt() * 62.0;
                        let mut rx = radius * angle.cos();
                        let rz = -14.0 + radius * angle.sin() * 0.7;
                        if rx.abs() < 8.5 && (-18.0..=28.0).contains(&rz) {
                            rx = if rx < 0.0 { -11.0 } else { 11.0 };
                        }
                        let ry = sample_island_height(rx, rz);
                        if i % 3 == 0 {
                            let s = 0.8 + ((i % 5) as f32) * 0.3;
                            (
                                rx,
                                ry - 0.2,
                                rz,
                                angle,
                                [s, s * 0.85, s],
                                0u32,
                                0u32,
                                PipelineBucket::Opaque,
                                [1.4, 1.0, 1.3],
                                false,
                            )
                        } else if i % 3 == 1 {
                            let s = 0.85 + ((i % 4) as f32) * 0.22;
                            (
                                rx,
                                ry - 0.1,
                                rz,
                                angle,
                                [s, s, s],
                                1u32,
                                1u32,
                                PipelineBucket::Opaque,
                                [0.55, 3.2, 0.55],
                                false,
                            )
                        } else {
                            let s = 0.85 + ((i % 4) as f32) * 0.22;
                            (
                                rx,
                                ry - 0.1,
                                rz,
                                angle * 1.3,
                                [s, s, s],
                                2u32,
                                2u32,
                                PipelineBucket::Foliage,
                                [2.4, 1.6, 2.4],
                                false,
                            )
                        }
                    } else {
                        // Dense island jungle & volcanic cliffs spanning [-900..900] x [-900..900]
                        let rx = rng.range_f32(-900.0, 900.0);
                        let rz = rng.range_f32(-900.0, 900.0);
                        // Keep immediate foreground clearing uncluttered for clean hero dino silhouette
                        let (rx, rz) = if rx.abs() < 32.0 && (-35.0..=45.0).contains(&rz) {
                            (rx + 95.0, rz - 85.0)
                        } else {
                            (rx, rz)
                        };
                        let ry = sample_island_height(rx, rz);
                        let yaw = rng.range_f32(0.0, core::f32::consts::TAU);
                        let s = rng.range_f32(0.75, 1.9);
                        let kind = i % 3;
                        let hidden = (i % 19) == 0;
                        match kind {
                            0 => (
                                rx,
                                ry - 0.2,
                                rz,
                                yaw,
                                [s, s * 0.85, s],
                                0,
                                0,
                                PipelineBucket::Opaque,
                                [1.4, 1.0, 1.3],
                                hidden,
                            ),
                            1 => (
                                rx,
                                ry - 0.1,
                                rz,
                                yaw,
                                [s, s, s],
                                1,
                                1,
                                PipelineBucket::Opaque,
                                [0.5, 3.2, 0.5],
                                hidden,
                            ),
                            _ => (
                                rx,
                                ry - 0.1,
                                rz,
                                yaw,
                                [s, s, s],
                                2,
                                2,
                                PipelineBucket::Foliage,
                                [2.4, 1.5, 2.4],
                                hidden,
                            ),
                        }
                    }
                } else if i < ISLAND_COUNT + CAVE_COUNT {
                    // Biome 2: 4 vertically stacked Aberration Cave decks directly beneath the island
                    let deck = (i - ISLAND_COUNT) % 4;
                    let rx = rng.range_f32(-220.0, 220.0);
                    let rz = rng.range_f32(-240.0, 160.0);
                    let ry = -45.0 - (deck as f32) * 42.0 + rng.range_f32(-4.0, 4.0);
                    let yaw = rng.range_f32(0.0, core::f32::consts::TAU);
                    let s = rng.range_f32(0.9, 2.2);
                    (
                        rx,
                        ry,
                        rz,
                        yaw,
                        [s, s * 1.1, s],
                        0,
                        0,
                        PipelineBucket::Opaque,
                        [1.5, 1.2, 1.5],
                        (i % 23) == 0,
                    )
                } else {
                    // Biome 3: Genesis Zero-G Space asteroid belt high above & behind the horizon
                    let angle = rng.range_f32(0.0, core::f32::consts::TAU);
                    let radius = rng.range_f32(180.0, 750.0);
                    let rx = radius * angle.cos();
                    let rz = 120.0 + radius * angle.sin();
                    let ry = rng.range_f32(160.0, 420.0);
                    let yaw = rng.range_f32(0.0, core::f32::consts::TAU);
                    let s = rng.range_f32(1.4, 3.8);
                    (
                        rx,
                        ry,
                        rz,
                        yaw,
                        [s, s, s],
                        0,
                        0,
                        PipelineBucket::Opaque,
                        [1.6, 1.6, 1.6],
                        (i % 29) == 0,
                    )
                };

            let (sy, cy) = (0.5 * yaw).sin_cos();
            let transform = TransformPod {
                rotation_xyzw: [0.0, sy as f64, 0.0, cy as f64],
                translation_xyz: [
                    cam_lwc[0] + x as f64,
                    cam_lwc[1] + y as f64,
                    cam_lwc[2] + z as f64,
                ],
                scale_xyz: [scale[0] as f64, scale[1] as f64, scale[2] as f64],
            };

            static_instances.push(StaticMeshInstancePod {
                component_ptr: 0x0000_0200_0000_0000 + (i as u64) * 0x400,
                static_mesh_ptr: 0x0000_0210_0000_0000 + (mesh_id as u64) * 0x1000,
                transform,
                bounds_scale: 1.0,
                visibility_id: i as i32,
                visible: u8::from(!hidden),
                hidden_in_game: u8::from(hidden),
                _pad: [0; 6],
            });
            static_mesh_handles.push(mesh_id);
            static_material_handles.push(mat_id);
            static_buckets.push(bucket);
            static_half_extents.push(half_ext);

            let ext = Vec3::new(
                half_ext[0] * scale[0],
                half_ext[1] * scale[1],
                half_ext[2] * scale[2],
            );
            let center = Vec3::new(x, y + ext.y, z);
            bvh_aabbs.push(Aabb::from_center_extents(center, ext));
        }

        // Dynamic 3D Cave/Space BVH movers (64 moving asteroids/cave crystals updated incrementally each frame)
        let mut dynamic_bvh_moves = Vec::with_capacity(64);
        for k in 0..64u32 {
            let actor_id = (ISLAND_COUNT as u32) + k * 37;
            let base = bvh_aabbs[actor_id as usize];
            let delta = Vec3::new(1.5, 0.8, -1.2);
            dynamic_bvh_moves.push((
                actor_id,
                Aabb::new(base.min.add(delta), base.max.add(delta)),
            ));
        }

        // 200 animated 60-bone skeletal dinos (12,000 total bones):
        // - 0..16: Hero pack directly visible in the island clearing
        // - 16..80: Mid/far island roaming pack (mix of visible & off-frustum)
        // - 80..140: Stacked Aberration cave pack (hidden below ground -> [!CanSee] = 0 work)
        // - 140..200: Behind-camera / Space pack (hidden behind camera -> [!CanSee] = 0 work)
        let mut skeletal_instances = Vec::with_capacity(DINO_COUNT);
        let mut skeletal_material_handles = Vec::with_capacity(DINO_COUNT);
        let hero_placements: [([f32; 2], f32, f32, u32); 8] = [
            ([-3.5, 4.0], 0.35, 1.35, 3),
            ([5.5, -2.0], -0.45, 1.10, 4),
            ([-11.0, -14.0], 0.80, 1.25, 3),
            ([12.0, -18.0], -0.90, 1.05, 4),
            ([0.5, -16.0], 0.10, 1.45, 3),
            ([-7.0, 11.0], 0.60, 0.95, 4),
            ([8.5, 9.0], -0.55, 1.15, 3),
            ([-1.5, -26.0], 0.25, 1.30, 4),
        ];

        for i in 0..DINO_COUNT {
            let (x, y, z, yaw, scale, mat_id) = if i < hero_placements.len() {
                let ([hx, hz], hyaw, hs, hmat) = hero_placements[i];
                (hx, sample_island_height(hx, hz), hz, hyaw, hs, hmat)
            } else if i < 80 {
                let rx = rng.range_f32(-180.0, 180.0);
                let rz = rng.range_f32(-220.0, 80.0);
                let ry = sample_island_height(rx, rz);
                (
                    rx,
                    ry,
                    rz,
                    rng.range_f32(-3.14, 3.14),
                    rng.range_f32(0.9, 1.45),
                    if (i & 1) == 0 { 3 } else { 4 },
                )
            } else if i < 140 {
                // Multi-layer Aberration cave dinos (hidden below surface!)
                let deck = i % 4;
                let rx = rng.range_f32(-120.0, 120.0);
                let rz = rng.range_f32(-120.0, 60.0);
                let ry = -50.0 - (deck as f32) * 42.0;
                (
                    rx,
                    ry,
                    rz,
                    rng.range_f32(-3.14, 3.14),
                    1.15,
                    if (i & 1) == 0 { 3 } else { 4 },
                )
            } else {
                // Behind camera (z > 65.0, guaranteed outside frustum!)
                let rx = rng.range_f32(-90.0, 90.0);
                let rz = rng.range_f32(75.0, 260.0);
                let ry = sample_island_height(rx, rz);
                (
                    rx,
                    ry,
                    rz,
                    rng.range_f32(-3.14, 3.14),
                    1.10,
                    if (i & 1) == 0 { 3 } else { 4 },
                )
            };

            let (sy, cy) = (0.5 * yaw).sin_cos();
            skeletal_instances.push(SkeletalMeshPod {
                component_ptr: 0x0000_0300_0000_0000 + (i as u64) * 0x800,
                skinned_asset_ptr: 0x0000_0310_0000_0000,
                anim_instance_ptr: 0x0000_0320_0000_0000 + (i as u64) * 0x200,
                transform: TransformPod {
                    rotation_xyzw: [0.0, sy as f64, 0.0, cy as f64],
                    translation_xyz: [
                        cam_lwc[0] + x as f64,
                        cam_lwc[1] + y as f64,
                        cam_lwc[2] + z as f64,
                    ],
                    scale_xyz: [scale as f64; 3],
                },
                bone_buffer_ptr: 0x0000_0330_0000_0000 + (i as u64) * 0x2000,
                bone_count: BONES_PER_DINO,
                read_buffer_index: 0,
                global_anim_rate_scale: 1.0,
                vis_based_anim_tick_opt: 2,
                visible: 1,
                hidden_in_game: 0,
                _pad: 0,
            });
            skeletal_material_handles.push(mat_id);
        }

        // 32 Point/Spot `LightPod`s across Island campfires, Obelisks, Cave crystals & Space beacons
        let mut lights = Vec::with_capacity(LIGHT_COUNT);
        for i in 0..LIGHT_COUNT {
            let (lx, ly, lz, radius, color, intensity) = if i == 0 {
                (
                    0.0,
                    sample_island_height(0.0, 8.0) + 2.2,
                    8.0,
                    26.0,
                    [1.0, 0.58, 0.22, 1.0],
                    14.0,
                )
            } else if i == 1 {
                (
                    -9.0,
                    sample_island_height(-9.0, -4.0) + 2.5,
                    -4.0,
                    22.0,
                    [0.35, 0.78, 1.0, 1.0],
                    10.0,
                )
            } else if i < 20 {
                let angle = (i as f32) * 0.618_034 * core::f32::consts::TAU;
                let r = 18.0 + (i as f32) * 4.5;
                let x = r * angle.cos();
                let z = -10.0 + r * angle.sin();
                let y = sample_island_height(x, z) + 3.0;
                let col = if (i & 1) == 0 {
                    [1.0, 0.62, 0.25, 1.0]
                } else {
                    [0.30, 0.85, 0.95, 1.0]
                };
                (x, y, z, 28.0, col, 9.0)
            } else {
                // Cave bioluminescent mushrooms & Space orbital lights
                let x = rng.range_f32(-140.0, 140.0);
                let z = rng.range_f32(-140.0, 140.0);
                let y = if i < 26 { -65.0 } else { 190.0 };
                (x, y, z, 36.0, [0.45, 0.95, 0.65, 1.0], 8.0)
            };

            lights.push(LightPod {
                component_ptr: 0x0000_0400_0000_0000 + (i as u64) * 0x400,
                transform: TransformPod {
                    rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
                    translation_xyz: [
                        cam_lwc[0] + lx as f64,
                        cam_lwc[1] + ly as f64,
                        cam_lwc[2] + lz as f64,
                    ],
                    scale_xyz: [1.0, 1.0, 1.0],
                },
                intensity,
                color_bgra: [255, 200, 128, 255],
                color_linear: color,
                temperature: 4500.0,
                attenuation_radius: radius,
                inner_cone_angle: 0.0,
                outer_cone_angle: 0.0,
                light_source_angle: 0.0,
                cast_shadows: 0,
                use_temperature: 0,
                visible: 1,
                _pad: 0,
            });
        }

        let slate_desc = SlateCompositeDesc::full_screen(width, height, 0);
        let slate_rgba = build_slate_hud_rgba(width, height);

        Self {
            width,
            height,
            world_header,
            frame_header,
            camera_origin_lwc: cam_lwc,
            static_instances,
            static_mesh_handles,
            static_material_handles,
            static_buckets,
            static_half_extents,
            skeletal_instances,
            skeletal_material_handles,
            skeletal_mesh_handle: 3,
            skeletal_half_extents: [4.0, 3.0, 4.0],
            lights,
            bvh_aabbs,
            dynamic_bvh_moves,
            slate_desc,
            slate_rgba,
        }
    }

    /// Moves `count` currently hidden behind-camera dinos (`140..140+count`) directly into the
    /// camera frustum so tests can prove **0-frame instant wake** (`[!CanSee]` -> visible).
    pub fn wake_hidden_dinos_into_view(&mut self, count: usize) -> usize {
        let start = 140usize;
        let end = (start + count).min(self.skeletal_instances.len());
        let lwc = self.camera_origin_lwc;
        for (k, idx) in (start..end).enumerate() {
            let x = -22.0 + (k as f32) * 2.4;
            let z = -22.0 - ((k % 4) as f32) * 5.0;
            let y = sample_island_height(x, z);
            self.skeletal_instances[idx].transform.translation_xyz = [
                lwc[0] + x as f64,
                lwc[1] + y as f64,
                lwc[2] + z as f64,
            ];
            self.skeletal_instances[idx].visible = 1;
            self.skeletal_instances[idx].hidden_in_game = 0;
        }
        end - start
    }

    /// Places all `200` dinos inside the foreground `VisibilityLod::Full` camera frustum (`< 60 m`)
    /// so tests can measure worst-case 100%-visible `12,000`-bone AVX2+FMA evaluation throughput.
    pub fn place_all_dinos_in_frustum(&mut self) {
        let lwc = self.camera_origin_lwc;
        for (i, skel) in self.skeletal_instances.iter_mut().enumerate() {
            let col = (i % 20) as f32;
            let row = (i / 20) as f32;
            let x = -18.0 + col * 1.9;
            let z = 12.0 - row * 3.0;
            let y = sample_island_height(x, z);
            skel.transform.translation_xyz = [
                lwc[0] + x as f64,
                lwc[1] + y as f64,
                lwc[2] + z as f64,
            ];
            skel.visible = 1;
            skel.hidden_in_game = 0;
        }
    }

    /// Borrows this world as a zero-copy Rust [`WorldSubmission`].
    pub fn as_submission(
        &self,
        delta_time_sec: f32,
        anim_time_override: Option<f32>,
        include_slate_rgba: bool,
    ) -> WorldSubmission<'_> {
        WorldSubmission {
            world_header: self.world_header,
            frame_header: self.frame_header,
            camera_origin_lwc: self.camera_origin_lwc,
            static_instances: &self.static_instances,
            static_mesh_handles: &self.static_mesh_handles,
            static_material_handles: &self.static_material_handles,
            static_buckets: &self.static_buckets,
            static_half_extents: &self.static_half_extents,
            skeletal_instances: &self.skeletal_instances,
            skeletal_material_handles: &self.skeletal_material_handles,
            skeletal_mesh_handle: self.skeletal_mesh_handle,
            skeletal_half_extents: self.skeletal_half_extents,
            lights: &self.lights,
            dynamic_bvh_moves: &self.dynamic_bvh_moves,
            delta_time_sec,
            anim_time_override,
            slate_desc: Some(self.slate_desc),
            slate_rgba: include_slate_rgba.then_some(self.slate_rgba.as_slice()),
        }
    }

    /// Builds a zero-copy C-ABI [`ArkWorldSubmissionC`] borrowing directly from `self`.
    pub fn as_c_submission(
        &self,
        delta_time_sec: f32,
        anim_time_override: Option<f32>,
        include_slate_rgba: bool,
    ) -> ArkWorldSubmissionC {
        ArkWorldSubmissionC {
            abi_version: HOST_ABI_VERSION,
            _pad0: 0,
            world_header: self.world_header,
            frame_header: self.frame_header,
            camera_origin_lwc: self.camera_origin_lwc,
            static_instances: self.static_instances.as_ptr(),
            static_instance_count: self.static_instances.len() as u32,
            _pad1: 0,
            static_mesh_handles: self.static_mesh_handles.as_ptr(),
            static_material_handles: self.static_material_handles.as_ptr(),
            static_half_extents: self.static_half_extents.as_ptr(),
            skeletal_instances: self.skeletal_instances.as_ptr(),
            skeletal_instance_count: self.skeletal_instances.len() as u32,
            skeletal_mesh_handle: self.skeletal_mesh_handle,
            skeletal_material_handles: self.skeletal_material_handles.as_ptr(),
            skeletal_half_extents: self.skeletal_half_extents,
            delta_time_sec,
            lights: self.lights.as_ptr(),
            light_count: self.lights.len() as u32,
            use_anim_time_override: u32::from(anim_time_override.is_some()),
            anim_time_override: anim_time_override.unwrap_or(0.0),
            has_slate_desc: 1,
            slate_desc: self.slate_desc,
            slate_rgba: if include_slate_rgba {
                self.slate_rgba.as_ptr()
            } else {
                core::ptr::null()
            },
            slate_rgba_len: if include_slate_rgba {
                self.slate_rgba.len() as u32
            } else {
                0
            },
            _pad2: 0,
        }
    }
}

#[inline]
fn sample_island_height(x: f32, z: f32) -> f32 {
    let ridge = ((z + 45.0) * 0.055).cos() * 4.5 + (x * 0.045).sin() * 2.8;
    let hill = ((-z - 25.0).max(0.0) * 0.14).min(12.0);
    let shore_dip = ((z - 22.0).max(0.0) * 0.10).min(3.0);
    (2.4 + ridge * 0.55 + hill - shore_dip).max(-0.6)
}

/// Deterministic native-style ARK Slate HUD RGBA8 overlay (status pill, 10-slot hotbar, crosshair).
pub fn build_slate_hud_rgba(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (width * height * 4) as usize];
    let mut put = |x: u32, y: u32, rgba: [u8; 4]| {
        if x < width && y < height {
            let i = ((y * width + x) * 4) as usize;
            buf[i..i + 4].copy_from_slice(&rgba);
        }
    };

    // 1. Top-left ARK performance / tribe status pill
    for y in 20..56.min(height) {
        for x in 24..300.min(width) {
            let border = y == 20 || y == 55 || x == 24 || x == 299;
            let px = if border {
                [56, 224, 240, 235]
            } else {
                [12, 20, 28, 175]
            };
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
                let border = y == start_y
                    || y == start_y + slot_w - 1
                    || x == sx
                    || x == sx + slot_w - 1;
                let px = if border {
                    if s == 0 {
                        [245, 200, 72, 255]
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

    // 3. Center crosshair (pure white, opaque alpha 255)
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
