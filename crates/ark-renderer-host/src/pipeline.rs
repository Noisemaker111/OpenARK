//! Unified zero-allocation frame pipeline fusing `ark-ue-bridge`, `ark-simd`, `ark-subsystems`,
//! and `ark-vk-renderer` into one embeddable `RendererHost`.

use std::time::Instant;

use ark_simd::{
    ark_simd_bones_mul_mat3x4_soa, frustum_cull_soa, has_avx2_fma, mask_word_count, AabbSoa,
    BoneMatricesSoa, FrustumPlanes6, SoaMat3x4MutPtrs, SoaMat3x4Ptrs, MAT3X4_LANES,
};
use ark_subsystems::anim::{SkeletonDef, VisibilityLod};
use ark_subsystems::arena::FrameArena;
use ark_subsystems::math::{Aabb, Frustum, Plane, Vec3};
use ark_subsystems::spatial::SpatialBvh;
use ark_ue_bridge::{
    HotToggleRegistry, LightPod, SkeletalMeshPod, StaticMeshInstancePod, SubsystemId,
    WorldSnapshotHeader, ALL_HOOKS,
};
use ark_vk_renderer::backend::{
    build_ark_test_scene, ArkRendererBackend, RenderSceneInput, RenderedFrame,
};
use ark_vk_renderer::math::{extract_frustum_planes_zo, Mat3x4};
use ark_vk_renderer::scene_abi::{
    pack_lod_flags, scene_flags, vis_mask, BoneMatrix3x4, EngineFlavor, MeshInstance,
    PipelineBucket, PointSpotLight, SceneFrameHeader, ScenePacketAbi, ScenePacketView,
    SkeletalInstance, SlateCompositeDesc,
};

use crate::HOST_ABI_VERSION;

/// Error returned by [`RendererHost`] lifecycle and frame operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    InvalidConfig(&'static str),
    InvalidSubmission(&'static str),
    GpuInitFailed(String),
    GpuRenderFailed(String),
}

impl core::fmt::Display for HostError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidConfig(m) => write!(f, "invalid host config: {m}"),
            Self::InvalidSubmission(m) => write!(f, "invalid world submission: {m}"),
            Self::GpuInitFailed(m) => write!(f, "GPU backend init failed: {m}"),
            Self::GpuRenderFailed(m) => write!(f, "GPU frame render failed: {m}"),
        }
    }
}

impl std::error::Error for HostError {}

/// Startup configuration for [`RendererHost`].
#[derive(Clone, Copy, Debug)]
pub struct HostConfig {
    pub engine_flavor: EngineFlavor,
    pub width: u32,
    pub height: u32,
    pub max_static_instances: usize,
    pub max_skeletal_instances: usize,
    pub bones_per_skeleton: usize,
    pub max_lights: usize,
    /// When `true`, initializes the real headless `wgpu` (Vulkan/DX12) 6-pass GPU backend.
    pub enable_gpu: bool,
    /// Initial Exact-Parity Layer-4 subsystem enable bitmask (`SubsystemId::bit()`).
    pub initial_subsystem_mask: u32,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            engine_flavor: EngineFlavor::AsaUe58,
            width: 1920,
            height: 1080,
            max_static_instances: 32_768,
            max_skeletal_instances: 512,
            bones_per_skeleton: 60,
            max_lights: 64,
            enable_gpu: true,
            initial_subsystem_mask: SubsystemId::Renderer3D.bit()
                | SubsystemId::SlateUi.bit()
                | SubsystemId::SceneExtraction.bit()
                | SubsystemId::AnimationRigVm.bit()
                | SubsystemId::PhysicsMovement.bit(),
        }
    }
}

/// Per-frame measured timing & pipeline telemetry (`#[repr(C)]` for direct C-ABI readback).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HostTelemetry {
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub frame_index: u64,
    pub active_subsystem_mask: u32,
    pub avx2_fma_active: u32,
    pub gpu_enabled: u32,
    pub gpu_discrete: u32,

    // Pipeline entity & visibility counts
    pub input_static_instances: u32,
    pub visible_static_instances: u32,
    pub bvh_visible_actors: u32,
    pub input_skeletal_instances: u32,
    pub visible_skeletal_instances: u32,
    pub evaluated_skeletal_instances: u32,
    pub skipped_hidden_skeletal: u32,
    pub woke_instant_skeletal: u32,
    pub evaluated_bones: u32,
    pub active_lights: u32,
    pub indirect_draws: u32,
    pub verified_bridge_hooks: u32,

    // Measured wall-clock stage timings
    pub extract_us: f64,
    pub avx2_cull_and_bvh_us: f64,
    pub avx2_bones_us: f64,
    pub packet_build_us: f64,
    pub cpu_prep_total_us: f64,
    pub gpu_render_ms: f64,
    pub total_frame_ms: f64,
    pub equivalent_fps: f64,

    // Deterministic output verification
    pub pixel_hash_fnv1a: u64,
    pub viewport_width: u32,
    pub viewport_height: u32,
}

/// Borrowed zero-copy world snapshot submitted to [`RendererHost::prepare_frame_cpu`].
pub struct WorldSubmission<'a> {
    pub world_header: WorldSnapshotHeader,
    pub frame_header: SceneFrameHeader,
    /// Double-precision LWC camera origin subtracted from every `TransformPod` for zero-jitter `f32` coords.
    pub camera_origin_lwc: [f64; 3],
    pub static_instances: &'a [StaticMeshInstancePod],
    pub static_mesh_handles: &'a [u32],
    pub static_material_handles: &'a [u32],
    pub static_buckets: &'a [PipelineBucket],
    pub static_half_extents: &'a [[f32; 3]],
    pub skeletal_instances: &'a [SkeletalMeshPod],
    pub skeletal_material_handles: &'a [u32],
    pub skeletal_mesh_handle: u32,
    pub skeletal_half_extents: [f32; 3],
    pub lights: &'a [LightPod],
    pub dynamic_bvh_moves: &'a [(u32, Aabb)],
    pub delta_time_sec: f32,
    /// Optional deterministic animation clock override (seconds).
    pub anim_time_override: Option<f32>,
    /// Optional Slate UI overlay descriptor override.
    pub slate_desc: Option<SlateCompositeDesc>,
    /// Optional Slate UI RGBA8 pixels (copied only when provided & matching viewport size).
    pub slate_rgba: Option<&'a [u8]>,
}

/// Unified drop-in renderer host owning all pre-allocated CPU SIMD/subsystem workspaces
/// and the headless 6-pass `wgpu` (Vulkan/DX12) GPU backend.
pub struct RendererHost {
    config: HostConfig,
    hot_toggles: HotToggleRegistry,

    // Skeletal hierarchy & [!CanSee] 0-frame wake state (`ark-subsystems` + `ark-simd`)
    skeleton: SkeletonDef,
    bone_stride: usize,
    anim_clock: Vec<f32>,
    anim_was_visible: Vec<u8>,
    anim_woke_flag: Vec<u8>,
    anim_last_eval_frame: Vec<u64>,
    anim_lod_tier: Vec<VisibilityLod>,
    dino_local_active: BoneMatricesSoa,
    dino_world_active: BoneMatricesSoa,
    dino_bone_cache: Vec<BoneMatrix3x4>,
    active_dino_indices: Vec<usize>,

    // 32-byte aligned SoA bounds & bitmasks (`ark-simd`)
    static_aabb_soa: AabbSoa,
    static_cull_masks: Vec<u64>,
    static_vis_flags: Vec<u8>,
    skeletal_aabb_soa: AabbSoa,
    skeletal_cull_masks: Vec<u64>,
    skeletal_vis_flags: Vec<u8>,

    // Full-3D Island / Cave / Space spatial BVH + per-frame bump arena (`ark-subsystems`)
    spatial_bvh: Option<SpatialBvh>,
    bvh_visible_ids: Vec<u32>,
    frame_arena: FrameArena,

    // Persistent zero-copy GPU scene buffer (`ark-vk-renderer`)
    scene_buf: RenderSceneInput,
    backend: Option<ArkRendererBackend>,
    last_frame: Option<RenderedFrame>,

    // Telemetry & counters
    telemetry: HostTelemetry,
    frame_counter: u64,
    cpu_prepared: bool,
}

impl RendererHost {
    /// Constructs a new [`RendererHost`], pre-allocating every CPU workspace so steady-state
    /// calls to [`Self::prepare_frame_cpu`] perform **literally 0 heap allocations**.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        if config.width == 0 || config.height == 0 {
            return Err(HostError::InvalidConfig("viewport dimensions must be non-zero"));
        }
        if config.bones_per_skeleton == 0 {
            return Err(HostError::InvalidConfig("bones_per_skeleton must be >= 1"));
        }
        if config.max_static_instances == 0 || config.max_skeletal_instances == 0 {
            return Err(HostError::InvalidConfig(
                "instance capacities must be >= 1",
            ));
        }

        let hot_toggles = HotToggleRegistry::all_stock();
        hot_toggles.apply_bisect_mask(config.initial_subsystem_mask);

        // Build default procedural ARK geometry kit (terrain + static boxes + skinned dino + Slate HUD)
        let mut scene_buf = build_ark_test_scene(config.width, config.height, 0.0);
        scene_buf.header.engine_flavor = config.engine_flavor as u32;
        scene_buf.instances.clear();
        scene_buf.instances.reserve(config.max_static_instances);
        scene_buf.skeletal_instances.clear();
        scene_buf.skeletal_instances.reserve(config.max_skeletal_instances);
        scene_buf.bone_matrices.clear();
        scene_buf
            .bone_matrices
            .reserve(config.max_skeletal_instances * config.bones_per_skeleton);
        scene_buf.lights.clear();
        scene_buf.lights.reserve(config.max_lights);

        // Align bone stride to multiple of 8 lanes (= 32 bytes) so every bone level's AVX2 slice is 32B-aligned.
        let bone_stride = (config.max_skeletal_instances + 7) & !7usize;
        let skeleton = SkeletonDef::dino_hierarchy(config.bones_per_skeleton);
        let total_bone_slots = config.bones_per_skeleton * bone_stride;
        let mut dino_local_active = BoneMatricesSoa::identity(total_bone_slots);
        let dino_world_active = BoneMatricesSoa::identity(total_bone_slots);

        // Seed subtle non-trivial local rest offsets across the 60-bone hierarchy so all 60 bone
        // levels exercise full affine rotation + translation propagation without distorting the dino mesh.
        for b in 1..config.bones_per_skeleton {
            let off = b * bone_stride;
            let tiny_ty = if b < 4 { 0.0 } else { 0.002 * ((b % 5) as f32 - 2.0) };
            for lane in 0..bone_stride {
                dino_local_active.m[7][off + lane] = tiny_ty;
            }
        }

        let backend = if config.enable_gpu {
            Some(
                ArkRendererBackend::new_headless(config.width, config.height)
                    .map_err(HostError::GpuInitFailed)?,
            )
        } else {
            None
        };

        let gpu_discrete = backend
            .as_ref()
            .map(|b| u32::from(b.device_type.contains("Discrete")))
            .unwrap_or(0);

        let telemetry = HostTelemetry {
            abi_version: HOST_ABI_VERSION,
            engine_flavor: config.engine_flavor as u32,
            active_subsystem_mask: hot_toggles.active_mask(),
            avx2_fma_active: u32::from(has_avx2_fma()),
            gpu_enabled: u32::from(backend.is_some()),
            gpu_discrete,
            verified_bridge_hooks: ALL_HOOKS.len() as u32,
            viewport_width: config.width,
            viewport_height: config.height,
            ..Default::default()
        };

        Ok(Self {
            config,
            hot_toggles,
            skeleton,
            bone_stride,
            anim_clock: vec![0.0; config.max_skeletal_instances],
            anim_was_visible: vec![0; config.max_skeletal_instances],
            anim_woke_flag: vec![0; config.max_skeletal_instances],
            anim_last_eval_frame: vec![u64::MAX; config.max_skeletal_instances],
            anim_lod_tier: vec![VisibilityLod::Hidden; config.max_skeletal_instances],
            dino_local_active,
            dino_world_active,
            dino_bone_cache: vec![
                BoneMatrix3x4::identity();
                config.max_skeletal_instances * config.bones_per_skeleton
            ],
            active_dino_indices: Vec::with_capacity(config.max_skeletal_instances),
            static_aabb_soa: AabbSoa::zeroed(config.max_static_instances),
            static_cull_masks: vec![0u64; mask_word_count(config.max_static_instances)],
            static_vis_flags: vec![0u8; config.max_static_instances],
            skeletal_aabb_soa: AabbSoa::zeroed(config.max_skeletal_instances),
            skeletal_cull_masks: vec![0u64; mask_word_count(config.max_skeletal_instances)],
            skeletal_vis_flags: vec![0u8; config.max_skeletal_instances],
            spatial_bvh: None,
            bvh_visible_ids: Vec::with_capacity(config.max_static_instances),
            frame_arena: FrameArena::new(4 * 1024 * 1024),
            scene_buf,
            backend,
            last_frame: None,
            telemetry,
            frame_counter: 0,
            cpu_prepared: false,
        })
    }

    /// Initializes or replaces the persistent full-3D Island/Cave/Space [`SpatialBvh`] once per level load.
    pub fn build_spatial_bvh(&mut self, aabbs: &[Aabb], fat_margin: f32) {
        self.spatial_bvh = Some(SpatialBvh::build(aabbs, fat_margin));
        if self.bvh_visible_ids.capacity() < aabbs.len() {
            self.bvh_visible_ids.reserve(aabbs.len() - self.bvh_visible_ids.capacity());
        }
    }

    /// Returns the selected GPU adapter metadata `(name, backend, device_type)` if GPU mode is enabled.
    pub fn gpu_adapter_info(&self) -> Option<(&str, &str, &str)> {
        self.backend.as_ref().map(|b| {
            (
                b.adapter_name.as_str(),
                b.backend_name.as_str(),
                b.device_type.as_str(),
            )
        })
    }

    /// Atomically toggles a Layer-4 subsystem (`HotToggle`) for live A/B and `O(log N)` bisection.
    #[inline]
    pub fn toggle_subsystem(&mut self, id: SubsystemId, enabled: bool) {
        self.hot_toggles.set_enabled(id, enabled);
        self.telemetry.active_subsystem_mask = self.hot_toggles.active_mask();
    }

    /// Returns whether a Layer-4 subsystem is currently active.
    #[inline]
    pub fn is_subsystem_enabled(&self, id: SubsystemId) -> bool {
        self.hot_toggles.is_enabled(id)
    }

    /// Returns the active Layer-4 subsystem bitmask.
    #[inline]
    pub fn active_subsystem_mask(&self) -> u32 {
        self.hot_toggles.active_mask()
    }

    /// Returns the latest measured [`HostTelemetry`].
    #[inline]
    pub fn telemetry(&self) -> HostTelemetry {
        self.telemetry
    }

    /// Returns a zero-copy borrowed [`ScenePacketView`] over the prepared frame buffers.
    #[inline]
    pub fn scene_packet_view(&self) -> ScenePacketView<'_> {
        ScenePacketView {
            header: &self.scene_buf.header,
            meshes: &self.scene_buf.meshes,
            meshlets: &[],
            materials: &self.scene_buf.materials,
            instances: &self.scene_buf.instances,
            skeletal_instances: &self.scene_buf.skeletal_instances,
            bone_matrices: &self.scene_buf.bone_matrices,
            lights: &self.scene_buf.lights,
            landscape_chunks: &self.scene_buf.landscape_chunks,
            slate_composite: &self.scene_buf.slate_desc,
        }
    }

    /// Returns the zero-copy C-ABI [`ScenePacketAbi`] pointing directly at the host's prepared buffers.
    #[inline]
    pub fn scene_packet_abi(&self) -> ScenePacketAbi {
        self.scene_packet_view().as_abi()
    }

    /// Returns the most recently rendered offscreen RGBA8 frame, if any.
    #[inline]
    pub fn last_rendered_frame(&self) -> Option<&RenderedFrame> {
        self.last_frame.as_ref()
    }

    /// Returns the cached 60-bone world matrix palette for dino `dino_idx` (for wake/pose verification).
    #[inline]
    pub fn dino_world_bones(&self, dino_idx: usize) -> Option<&[BoneMatrix3x4]> {
        let bcount = self.config.bones_per_skeleton;
        let start = dino_idx.checked_mul(bcount)?;
        let end = start.checked_add(bcount)?;
        self.dino_bone_cache.get(start..end)
    }

    /// Executes the entire CPU frame-prep pipeline in ONE zero-allocation pass:
    /// 1. **Extract** (`ark-ue-bridge` LWC `f64` PODs -> camera-relative `f32` SoA + 3D BVH incremental updates)
    /// 2. **AVX2 Cull + 3D Cave/Space BVH** (`ark-simd` 8-wide AVX2+FMA frustum cull + `ark-subsystems` 3D BVH query)
    /// 3. **AVX2 Skeletal Bones + `[!CanSee]` 0-Frame Wake** (`ark-subsystems` visibility LOD + `ark-simd` 8-wide 3×4 affine hierarchy)
    /// 4. **Zero-Copy `ScenePacketAbi` Build** (bit-scan visible survivors directly into persistent GPU scene slices)
    pub fn prepare_frame_cpu(&mut self, sub: &WorldSubmission<'_>) -> Result<ScenePacketAbi, HostError> {
        let t_total = Instant::now();

        if sub.static_instances.len() > self.config.max_static_instances {
            return Err(HostError::InvalidSubmission(
                "static_instances exceeds configured max_static_instances",
            ));
        }
        if sub.skeletal_instances.len() > self.config.max_skeletal_instances {
            return Err(HostError::InvalidSubmission(
                "skeletal_instances exceeds configured max_skeletal_instances",
            ));
        }
        if sub.lights.len() > self.config.max_lights {
            return Err(HostError::InvalidSubmission(
                "lights exceeds configured max_lights",
            ));
        }
        sub.frame_header
            .validate()
            .map_err(HostError::InvalidSubmission)?;

        // Wait-free O(1) per-frame arena reset.
        self.frame_arena.reset();
        let frame_idx = self.frame_counter;
        self.frame_counter = self.frame_counter.wrapping_add(1);

        // If SceneExtraction is toggled off, keep the previous scene intact (live A/B).
        if !self.hot_toggles.is_enabled(SubsystemId::SceneExtraction) {
            self.telemetry.frame_index = frame_idx;
            self.telemetry.active_subsystem_mask = self.hot_toggles.active_mask();
            return Ok(self.scene_packet_abi());
        }

        // Update frame header & Slate UI composite contract without allocating.
        let mut header = sub.frame_header;
        if sub.anim_time_override.is_none() {
            header.frame_index = frame_idx;
        }
        header.timestamp_sec = sub.world_header.time_seconds;
        header.delta_time_sec = sub.delta_time_sec;
        header.engine_flavor = self.config.engine_flavor as u32;
        header.terrain_chunk_count = self.scene_buf.landscape_chunks.len() as u32;
        let slate_on = self.hot_toggles.is_enabled(SubsystemId::SlateUi);
        if slate_on {
            header.flags |= scene_flags::SLATE_COMPOSITE_ACTIVE;
        } else {
            header.flags &= !scene_flags::SLATE_COMPOSITE_ACTIVE;
        }
        self.scene_buf.header = header;

        if let Some(mut sd) = sub.slate_desc {
            sd.flags = u32::from(slate_on && sd.flags != 0);
            self.scene_buf.slate_desc = sd;
        } else {
            self.scene_buf.slate_desc.flags = u32::from(slate_on);
        }
        if let Some(rgba) = sub.slate_rgba {
            if rgba.len() == self.scene_buf.slate_rgba.len() {
                self.scene_buf.slate_rgba.copy_from_slice(rgba);
            }
        }

        let cam_lwc = sub.camera_origin_lwc;
        let static_count = sub.static_instances.len();
        let skel_count = sub.skeletal_instances.len();

        // ====================================================================
        // STAGE 1: EXTRACT (`ark-ue-bridge` PODs -> camera-relative 32B SoA + BVH refit)
        // ====================================================================
        let t_extract = Instant::now();
        {
            let cx = &mut self.static_aabb_soa.cx[..static_count];
            let cy = &mut self.static_aabb_soa.cy[..static_count];
            let cz = &mut self.static_aabb_soa.cz[..static_count];
            let ex = &mut self.static_aabb_soa.ex[..static_count];
            let ey = &mut self.static_aabb_soa.ey[..static_count];
            let ez = &mut self.static_aabb_soa.ez[..static_count];
            let vis_flags = &mut self.static_vis_flags[..static_count];
            let has_extents = sub.static_half_extents.len() == static_count;

            for i in 0..static_count {
                let pod = &sub.static_instances[i];
                let is_vis = pod.visible != 0 && pod.hidden_in_game == 0;
                vis_flags[i] = u8::from(is_vis);

                let (_, t, s) = pod.transform.to_camera_relative_f32(cam_lwc);
                let base_ext = if has_extents {
                    sub.static_half_extents[i]
                } else {
                    [1.5, 2.0, 1.5]
                };
                let bs = pod.bounds_scale.max(0.01);
                cx[i] = t[0];
                cy[i] = t[1] + base_ext[1] * s[1].abs();
                cz[i] = t[2];
                ex[i] = base_ext[0] * s[0].abs() * bs;
                ey[i] = base_ext[1] * s[1].abs() * bs;
                ez[i] = base_ext[2] * s[2].abs() * bs;
            }
        }

        {
            let scx = &mut self.skeletal_aabb_soa.cx[..skel_count];
            let scy = &mut self.skeletal_aabb_soa.cy[..skel_count];
            let scz = &mut self.skeletal_aabb_soa.cz[..skel_count];
            let sex = &mut self.skeletal_aabb_soa.ex[..skel_count];
            let sey = &mut self.skeletal_aabb_soa.ey[..skel_count];
            let sez = &mut self.skeletal_aabb_soa.ez[..skel_count];
            let svis = &mut self.skeletal_vis_flags[..skel_count];
            let base_ext = sub.skeletal_half_extents;

            for i in 0..skel_count {
                let pod = &sub.skeletal_instances[i];
                svis[i] = u8::from(pod.visible != 0 && pod.hidden_in_game == 0);
                let (_, t, s) = pod.transform.to_camera_relative_f32(cam_lwc);
                scx[i] = t[0];
                scy[i] = t[1] + base_ext[1] * s[1].abs();
                scz[i] = t[2];
                sex[i] = base_ext[0] * s[0].abs();
                sey[i] = base_ext[1] * s[1].abs();
                sez[i] = base_ext[2] * s[2].abs();
            }
        }

        // Incremental zero-alloc dynamic 3D Cave/Space BVH updates
        if let Some(bvh) = self.spatial_bvh.as_mut() {
            if !sub.dynamic_bvh_moves.is_empty() {
                let _ = bvh.batch_update_actors(sub.dynamic_bvh_moves);
            }
        }
        let extract_us = t_extract.elapsed().as_secs_f64() * 1e6;

        // ====================================================================
        // STAGE 2: 8-WIDE AVX2+FMA FRUSTUM CULL + FULL-3D CAVE/SPACE BVH
        // ====================================================================
        let t_cull = Instant::now();
        let raw_planes = extract_frustum_planes_zo(&header.view_proj_matrix);
        let frustum_simd = FrustumPlanes6::from_planes(raw_planes);

        let static_words = mask_word_count(static_count);
        if static_count > 0 {
            let _ = frustum_cull_soa(
                &frustum_simd,
                &self.static_aabb_soa.cx[..static_count],
                &self.static_aabb_soa.cy[..static_count],
                &self.static_aabb_soa.cz[..static_count],
                &self.static_aabb_soa.ex[..static_count],
                &self.static_aabb_soa.ey[..static_count],
                &self.static_aabb_soa.ez[..static_count],
                &mut self.static_cull_masks[..static_words],
            );
        }

        let skel_words = mask_word_count(skel_count);
        if skel_count > 0 {
            let _ = frustum_cull_soa(
                &frustum_simd,
                &self.skeletal_aabb_soa.cx[..skel_count],
                &self.skeletal_aabb_soa.cy[..skel_count],
                &self.skeletal_aabb_soa.cz[..skel_count],
                &self.skeletal_aabb_soa.ex[..skel_count],
                &self.skeletal_aabb_soa.ey[..skel_count],
                &self.skeletal_aabb_soa.ez[..skel_count],
                &mut self.skeletal_cull_masks[..skel_words],
            );
        }

        // Full-3D Island/Cave/Space BVH frustum query (`ark-subsystems`, zero allocs)
        let bvh_visible_actors = if let Some(bvh) = self.spatial_bvh.as_ref() {
            let bvh_frustum = Frustum {
                planes: core::array::from_fn(|p| Plane {
                    normal: Vec3::new(raw_planes[p][0], raw_planes[p][1], raw_planes[p][2]),
                    d: raw_planes[p][3],
                }),
            };
            bvh.query_frustum(&bvh_frustum, &mut self.bvh_visible_ids);
            self.bvh_visible_ids.len() as u32
        } else {
            0
        };
        let avx2_cull_and_bvh_us = t_cull.elapsed().as_secs_f64() * 1e6;

        // ====================================================================
        // STAGE 3: AVX2+FMA 3x4 BONE HIERARCHY + [!CanSee] 0-FRAME INSTANT WAKE
        // ====================================================================
        let t_bones = Instant::now();
        self.active_dino_indices.clear();
        let cam_pos = [
            header.camera_pos_near[0],
            header.camera_pos_near[1],
            header.camera_pos_near[2],
        ];
        let anim_enabled = self.hot_toggles.is_enabled(SubsystemId::AnimationRigVm);
        let mut visible_skel_count = 0u32;
        let mut skipped_hidden_skel = 0u32;
        let mut woke_instant_skel = 0u32;

        for i in 0..skel_count {
            if let Some(t_ov) = sub.anim_time_override {
                self.anim_clock[i] = t_ov + (i as f32) * 0.17;
            } else {
                self.anim_clock[i] += sub.delta_time_sec;
            }
            self.anim_woke_flag[i] = 0;

            let word = self.skeletal_cull_masks[i >> 6];
            let in_frustum = ((word >> (i & 63)) & 1) != 0;
            let visible = in_frustum && self.skeletal_vis_flags[i] != 0;

            if !visible {
                // [!CanSee] -> Zero Work: advance clock only, 0 bone math.
                self.anim_lod_tier[i] = VisibilityLod::Hidden;
                self.anim_was_visible[i] = 0;
                skipped_hidden_skel += 1;
                continue;
            }

            visible_skel_count += 1;
            let dx = self.skeletal_aabb_soa.cx[i] - cam_pos[0];
            let dy = self.skeletal_aabb_soa.cy[i] - cam_pos[1];
            let dz = self.skeletal_aabb_soa.cz[i] - cam_pos[2];
            let dist_sq = dx * dx + dy * dy + dz * dz;
            let lod = if dist_sq < 65.0 * 65.0 {
                VisibilityLod::Full
            } else if dist_sq < 160.0 * 160.0 {
                VisibilityLod::Lod1
            } else {
                VisibilityLod::Lod2
            };
            self.anim_lod_tier[i] = lod;

            let waking = self.anim_was_visible[i] == 0;
            self.anim_was_visible[i] = 1;

            let should_eval = if !anim_enabled {
                false
            } else if waking {
                // 0-frame instant wake: bypass LOD cadence immediately so there are ZERO T-pose/stale frames!
                self.anim_woke_flag[i] = 1;
                woke_instant_skel += 1;
                true
            } else if sub.anim_time_override.is_some() {
                // Deterministic timestamp override evaluates every visible dino cleanly at the exact requested time.
                true
            } else {
                match lod {
                    VisibilityLod::Hidden => false,
                    VisibilityLod::Full => true,
                    VisibilityLod::Lod1 => ((frame_idx.wrapping_add(i as u64)) & 1) == 0,
                    VisibilityLod::Lod2 => ((frame_idx.wrapping_add(i as u64)) & 3) == 0,
                }
            };

            if should_eval {
                self.active_dino_indices.push(i);
            }
        }

        let active_dinos = self.active_dino_indices.len();
        let bone_count = self.config.bones_per_skeleton;
        let evaluated_bones = (active_dinos * bone_count) as u32;

        if active_dinos > 0 {
            let stride = self.bone_stride;
            // Write animated local transforms for driving articulated bones into compact lanes [0..active_dinos].
            for (lane, &dino_idx) in self.active_dino_indices.iter().enumerate() {
                let phase = self.anim_clock[dino_idx];
                let (s0, c0) = (0.04 * phase.cos()).sin_cos();
                let (s1, c1) = (0.18 * phase.sin()).sin_cos();
                let (s2, c2) = (0.25 * phase.cos()).sin_cos();
                let (s3, c3) = (0.22 * phase.sin()).sin_cos();

                // Bone 0 (pelvis/root): gentle bob + pitch
                let b0 = lane;
                self.dino_local_active.m[0][b0] = 1.0;
                self.dino_local_active.m[5][b0] = c0;
                self.dino_local_active.m[6][b0] = -s0;
                self.dino_local_active.m[7][b0] = 0.08 * phase.sin();
                self.dino_local_active.m[9][b0] = s0;
                self.dino_local_active.m[10][b0] = c0;

                // Bone 1 (neck/head): pitch nod
                if bone_count > 1 {
                    let b1 = stride + lane;
                    self.dino_local_active.m[5][b1] = c1;
                    self.dino_local_active.m[6][b1] = -s1;
                    self.dino_local_active.m[7][b1] = 0.14 * phase.sin();
                    self.dino_local_active.m[9][b1] = s1;
                    self.dino_local_active.m[10][b1] = c1;
                }
                // Bone 2 (tail): yaw sweep
                if bone_count > 2 {
                    let b2 = 2 * stride + lane;
                    self.dino_local_active.m[0][b2] = c2;
                    self.dino_local_active.m[2][b2] = s2;
                    self.dino_local_active.m[8][b2] = -s2;
                    self.dino_local_active.m[10][b2] = c2;
                }
                // Bone 3 (legs): stride swing
                if bone_count > 3 {
                    let b3 = 3 * stride + lane;
                    self.dino_local_active.m[5][b3] = c3;
                    self.dino_local_active.m[6][b3] = -s3;
                    self.dino_local_active.m[9][b3] = s3;
                    self.dino_local_active.m[10][b3] = c3;
                }
                self.anim_last_eval_frame[dino_idx] = frame_idx;
            }

            // Evaluate the FULL 60-bone parent->child hierarchy across `active_dinos` using 8-wide AVX2+FMA!
            let parents = &self.skeleton.parents;
            let lm = self.dino_local_active.as_const_ptrs();
            let wm = self.dino_world_active.as_mut_ptrs();
            for (b, &p) in parents.iter().enumerate() {
                let dst_off = b * stride;
                if p < 0 {
                    for k in 0..MAT3X4_LANES {
                        // SAFETY: disjoint aligned buffers with capacity >= (b+1)*stride >= dst_off+active_dinos.
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                lm.m[k].add(dst_off),
                                wm.m[k].add(dst_off),
                                active_dinos,
                            );
                        }
                    }
                } else {
                    let par_off = (p as usize) * stride;
                    // SAFETY: `p < b` guarantees `par_off != dst_off`, so parent and world slices never overlap;
                    // `stride` is a multiple of 8 floats (32 bytes), so every level starts on a 32-byte boundary.
                    unsafe {
                        let parent_ptrs = SoaMat3x4Ptrs {
                            m: core::array::from_fn(|k| wm.m[k].add(par_off) as *const f32),
                        };
                        let local_ptrs = SoaMat3x4Ptrs {
                            m: core::array::from_fn(|k| lm.m[k].add(dst_off)),
                        };
                        let world_ptrs = SoaMat3x4MutPtrs {
                            m: core::array::from_fn(|k| wm.m[k].add(dst_off)),
                        };
                        ark_simd_bones_mul_mat3x4_soa(
                            &parent_ptrs,
                            &local_ptrs,
                            &world_ptrs,
                            active_dinos,
                        );
                    }
                }
            }

            // Scatter evaluated SoA world matrices into per-dino persistent bone cache.
            for (lane, &dino_idx) in self.active_dino_indices.iter().enumerate() {
                let dst_base = dino_idx * bone_count;
                for b in 0..bone_count {
                    let idx = b * stride + lane;
                    self.dino_bone_cache[dst_base + b] = BoneMatrix3x4 {
                        rows: [
                            [
                                self.dino_world_active.m[0][idx],
                                self.dino_world_active.m[1][idx],
                                self.dino_world_active.m[2][idx],
                                self.dino_world_active.m[3][idx],
                            ],
                            [
                                self.dino_world_active.m[4][idx],
                                self.dino_world_active.m[5][idx],
                                self.dino_world_active.m[6][idx],
                                self.dino_world_active.m[7][idx],
                            ],
                            [
                                self.dino_world_active.m[8][idx],
                                self.dino_world_active.m[9][idx],
                                self.dino_world_active.m[10][idx],
                                self.dino_world_active.m[11][idx],
                            ],
                        ],
                    };
                }
            }
        }
        let avx2_bones_us = t_bones.elapsed().as_secs_f64() * 1e6;

        // ====================================================================
        // STAGE 4: ZERO-COPY `ScenePacketAbi` BUILD (Visible Survivors Only!)
        // ====================================================================
        let t_pack = Instant::now();
        self.scene_buf.instances.clear();
        self.scene_buf.skeletal_instances.clear();
        self.scene_buf.bone_matrices.clear();
        self.scene_buf.lights.clear();

        let has_mesh_handles = sub.static_mesh_handles.len() == static_count;
        let has_mat_handles = sub.static_material_handles.len() == static_count;
        let has_buckets = sub.static_buckets.len() == static_count;

        for (w_idx, &word_raw) in self.static_cull_masks[..static_words].iter().enumerate() {
            let mut w = word_raw;
            let base = w_idx << 6;
            while w != 0 {
                let tz = w.trailing_zeros() as usize;
                w &= w - 1;
                let idx = base + tz;
                if idx >= static_count || self.static_vis_flags[idx] == 0 {
                    continue;
                }
                let pod = &sub.static_instances[idx];
                let (q, t, s) = pod.transform.to_camera_relative_f32(cam_lwc);
                let mat = trs_to_mat3x4(q, t, s);
                let cx = self.static_aabb_soa.cx[idx];
                let cy = self.static_aabb_soa.cy[idx];
                let cz = self.static_aabb_soa.cz[idx];
                let ex = self.static_aabb_soa.ex[idx];
                let ey = self.static_aabb_soa.ey[idx];
                let ez = self.static_aabb_soa.ez[idx];
                let radius = (ex * ex + ey * ey + ez * ez).sqrt();

                let mesh_handle = if has_mesh_handles {
                    sub.static_mesh_handles[idx]
                } else {
                    (idx as u32) % 3
                };
                let mat_handle = if has_mat_handles {
                    sub.static_material_handles[idx]
                } else {
                    mesh_handle
                };
                let bucket = if has_buckets {
                    sub.static_buckets[idx]
                } else if mesh_handle == 2 {
                    PipelineBucket::Foliage
                } else {
                    PipelineBucket::Opaque
                };

                self.scene_buf.instances.push(MeshInstance {
                    transform: mat,
                    prev_transform: mat,
                    aabb_min: [cx - ex, cy - ey, cz - ez, radius],
                    aabb_max: [cx + ex, cy + ey, cz + ez, 0.0],
                    mesh_handle,
                    material_handle: mat_handle,
                    vis_mask: vis_mask::ALL_VISIBLE,
                    lod_flags: pack_lod_flags(bucket, 0, true, bucket == PipelineBucket::Foliage),
                });
            }
        }

        let has_skel_mats = sub.skeletal_material_handles.len() == skel_count;
        for (w_idx, &word_raw) in self.skeletal_cull_masks[..skel_words].iter().enumerate() {
            let mut w = word_raw;
            let base = w_idx << 6;
            while w != 0 {
                let tz = w.trailing_zeros() as usize;
                w &= w - 1;
                let idx = base + tz;
                if idx >= skel_count || self.skeletal_vis_flags[idx] == 0 {
                    continue;
                }
                let pod = &sub.skeletal_instances[idx];
                let (q, t, s) = pod.transform.to_camera_relative_f32(cam_lwc);
                let mat = trs_to_mat3x4(q, t, s);
                let cx = self.skeletal_aabb_soa.cx[idx];
                let cy = self.skeletal_aabb_soa.cy[idx];
                let cz = self.skeletal_aabb_soa.cz[idx];
                let ex = self.skeletal_aabb_soa.ex[idx];
                let ey = self.skeletal_aabb_soa.ey[idx];
                let ez = self.skeletal_aabb_soa.ez[idx];
                let radius = (ex * ex + ey * ey + ez * ez).sqrt();

                let bone_offset = self.scene_buf.bone_matrices.len() as u32;
                let src_base = idx * bone_count;
                self.scene_buf
                    .bone_matrices
                    .extend_from_slice(&self.dino_bone_cache[src_base..src_base + bone_count]);

                let mat_handle = if has_skel_mats {
                    sub.skeletal_material_handles[idx]
                } else if (idx & 1) == 0 {
                    3
                } else {
                    4
                };

                self.scene_buf.skeletal_instances.push(SkeletalInstance {
                    transform: mat,
                    prev_transform: mat,
                    aabb_min: [cx - ex, cy - ey, cz - ez, radius],
                    aabb_max: [cx + ex, cy + ey, cz + ez, 0.0],
                    mesh_handle: sub.skeletal_mesh_handle,
                    material_handle: mat_handle,
                    vis_mask: vis_mask::ALL_VISIBLE,
                    lod_flags: pack_lod_flags(PipelineBucket::Skeletal, 0, true, false),
                    bone_offset,
                    bone_count: bone_count as u32,
                    prev_bone_offset: bone_offset,
                    anim_state_flags: u32::from(self.anim_woke_flag[idx]),
                });
            }
        }

        // Pack visible `LightPod`s into GPU `PointSpotLight` SSBO slice
        for lp in sub.lights {
            if lp.visible == 0 {
                continue;
            }
            let (_, pos, _) = lp.transform.to_camera_relative_f32(cam_lwc);
            let radius = if lp.attenuation_radius > 0.1 {
                lp.attenuation_radius
            } else {
                24.0
            };
            let color = [
                lp.color_linear[0].max(0.0),
                lp.color_linear[1].max(0.0),
                lp.color_linear[2].max(0.0),
            ];
            self.scene_buf
                .lights
                .push(PointSpotLight::point(pos, radius, color, lp.intensity));
        }
        self.scene_buf.header.point_light_count = self.scene_buf.lights.len() as u32;

        let packet_build_us = t_pack.elapsed().as_secs_f64() * 1e6;
        let cpu_prep_total_us = t_total.elapsed().as_secs_f64() * 1e6;

        // Update telemetry snapshot
        self.telemetry.frame_index = frame_idx;
        self.telemetry.active_subsystem_mask = self.hot_toggles.active_mask();
        self.telemetry.input_static_instances = static_count as u32;
        self.telemetry.visible_static_instances = self.scene_buf.instances.len() as u32;
        self.telemetry.bvh_visible_actors = bvh_visible_actors;
        self.telemetry.input_skeletal_instances = skel_count as u32;
        self.telemetry.visible_skeletal_instances = visible_skel_count;
        self.telemetry.evaluated_skeletal_instances = active_dinos as u32;
        self.telemetry.skipped_hidden_skeletal = skipped_hidden_skel;
        self.telemetry.woke_instant_skeletal = woke_instant_skel;
        self.telemetry.evaluated_bones = evaluated_bones;
        self.telemetry.active_lights = self.scene_buf.lights.len() as u32;
        self.telemetry.extract_us = extract_us;
        self.telemetry.avx2_cull_and_bvh_us = avx2_cull_and_bvh_us;
        self.telemetry.avx2_bones_us = avx2_bones_us;
        self.telemetry.packet_build_us = packet_build_us;
        self.telemetry.cpu_prep_total_us = cpu_prep_total_us;
        self.cpu_prepared = true;

        Ok(self.scene_packet_abi())
    }

    /// Executes the 6-pass `wgpu` (Vulkan/DX12) 1080p GPU frame + Slate UI composite on the
    /// prepared scene packet. When `SubsystemId::Renderer3D` is toggled off (stock UE bypass),
    /// skips GPU rendering cleanly and returns updated telemetry.
    pub fn render_prepared_frame(&mut self) -> Result<HostTelemetry, HostError> {
        if !self.cpu_prepared {
            return Err(HostError::InvalidSubmission(
                "prepare_frame_cpu must be called before render_prepared_frame",
            ));
        }

        let renderer_on = self.hot_toggles.is_enabled(SubsystemId::Renderer3D);
        if renderer_on {
            if let Some(backend) = self.backend.as_mut() {
                let frame = backend
                    .render_offscreen(&self.scene_buf)
                    .map_err(HostError::GpuRenderFailed)?;
                let hash = frame.pixel_hash_fnv1a();
                let gpu_ms = frame.gpu_submit_and_readback_ms;
                let total_ms = (self.telemetry.cpu_prep_total_us * 1e-3) + gpu_ms;
                self.telemetry.gpu_render_ms = gpu_ms;
                self.telemetry.total_frame_ms = total_ms;
                self.telemetry.equivalent_fps = if total_ms > 1e-6 {
                    1000.0 / total_ms
                } else {
                    0.0
                };
                self.telemetry.indirect_draws = frame.indirect_draws;
                self.telemetry.pixel_hash_fnv1a = hash;
                self.last_frame = Some(frame);
                return Ok(self.telemetry);
            }
        }

        // Stock UE pass-through or CPU-only mode
        let total_ms = self.telemetry.cpu_prep_total_us * 1e-3;
        self.telemetry.gpu_render_ms = 0.0;
        self.telemetry.total_frame_ms = total_ms;
        self.telemetry.equivalent_fps = if total_ms > 1e-6 {
            1000.0 / total_ms
        } else {
            0.0
        };
        self.telemetry.indirect_draws = 0;
        Ok(self.telemetry)
    }

    /// Convenience helper combining [`Self::prepare_frame_cpu`] and [`Self::render_prepared_frame`].
    pub fn submit_and_render(&mut self, sub: &WorldSubmission<'_>) -> Result<HostTelemetry, HostError> {
        let _ = self.prepare_frame_cpu(sub)?;
        self.render_prepared_frame()
    }

    /// Explicitly drains pending GPU work and frees all GPU/CPU resources cleanly (0 leaks).
    pub fn shutdown(mut self) {
        self.last_frame = None;
        if let Some(backend) = self.backend.take() {
            backend.shutdown();
        }
    }
}

/// Converts unit quaternion `(x, y, z, w)`, translation, and scale into a row-major 3×4 affine matrix.
#[inline(always)]
pub fn trs_to_mat3x4(q: [f32; 4], t: [f32; 3], s: [f32; 3]) -> Mat3x4 {
    let (qx, qy, qz, qw) = (q[0], q[1], q[2], q[3]);
    let x2 = qx + qx;
    let y2 = qy + qy;
    let z2 = qz + qz;
    let xx = qx * x2;
    let xy = qx * y2;
    let xz = qx * z2;
    let yy = qy * y2;
    let yz = qy * z2;
    let zz = qz * z2;
    let wx = qw * x2;
    let wy = qw * y2;
    let wz = qw * z2;
    [
        [(1.0 - (yy + zz)) * s[0], (xy - wz) * s[1], (xz + wy) * s[2], t[0]],
        [(xy + wz) * s[0], (1.0 - (xx + zz)) * s[1], (yz - wx) * s[2], t[1]],
        [(xz - wy) * s[0], (yz + wx) * s[1], (1.0 - (xx + yy)) * s[2], t[2]],
    ]
}
