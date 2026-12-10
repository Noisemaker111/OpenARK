//! Wire types shared by the ASA client and the dynamically linked renderer host.

use crate::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, SkeletalMeshPod,
    StaticMeshInstancePod, WorldSnapshotHeader,
};

pub const HOST_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKH");
pub const HOST_ABI_VERSION: u32 = 2;
pub const HOST_LIVE_INGRESS: u32 = 1;
pub const HOST_ERR_PRESENT_UNAVAILABLE: i32 = -6;
pub const ASA_ENGINE_FLAVOR: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkHostConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub width: u32,
    pub height: u32,
    pub max_static_instances: u32,
    pub max_skeletal_instances: u32,
    pub bones_per_skeleton: u32,
    pub max_lights: u32,
    pub enable_gpu: u32,
    pub initial_subsystem_mask: u32,
    pub mode: u32,
}

impl ArkHostConfigC {
    pub fn new(engine_flavor: impl Into<u32>, width: u32, height: u32, enable_gpu: bool) -> Self {
        Self {
            magic: HOST_ABI_MAGIC,
            abi_version: HOST_ABI_VERSION,
            engine_flavor: engine_flavor.into(),
            width,
            height,
            max_static_instances: 0,
            max_skeletal_instances: 0,
            bones_per_skeleton: 0,
            max_lights: 0,
            enable_gpu: u32::from(enable_gpu),
            initial_subsystem_mask: 0,
            mode: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CameraSnapshot {
    pub origin: [f64; 3],
    /// Unreal's row-vector, reversed-Z projection and LWC view matrices.
    pub projection: [f64; 16],
    pub view: [f64; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LiveSlice<T> {
    pub data: *const T,
    pub len: usize,
}

impl<T> From<&[T]> for LiveSlice<T> {
    fn from(slice: &[T]) -> Self {
        Self {
            data: slice.as_ptr(),
            len: slice.len(),
        }
    }
}

/// Borrowed for the duration of ark_host_submit_world. In live GPU mode the host
/// copies the descriptors and uses guarded reads of the in-process engine addresses
/// to copy resident mesh and instance buffers. No borrowed Rust slice is retained.
#[repr(C)]
pub struct LiveWorldSubmission {
    pub abi_version: u32,
    pub _pad: u32,
    pub world: WorldSnapshotHeader,
    pub camera: CameraSnapshot,
    pub statics: LiveSlice<StaticMeshInstancePod>,
    pub ism: LiveSlice<InstancedStaticMeshBatchPod>,
    pub skeletal: LiveSlice<SkeletalMeshPod>,
    pub lights: LiveSlice<LightPod>,
    pub landscapes: LiveSlice<LandscapeTilePod>,
    pub exe_base: u64,
    pub water_level_z: f64,
    pub has_water_level: u32,
    pub _pad2: u32,
}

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
    pub extract_us: f64,
    pub avx2_cull_and_bvh_us: f64,
    pub avx2_bones_us: f64,
    pub packet_build_us: f64,
    pub cpu_prep_total_us: f64,
    pub gpu_render_ms: f64,
    pub total_frame_ms: f64,
    pub equivalent_fps: f64,
    pub pixel_hash_fnv1a: u64,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub input_ism_batches: u32,
    pub input_ism_instances: u32,
    pub upload_ms: f64,
    pub cached_meshes: u32,
    pub cached_textures: u32,
    pub landscape_components: u32,
    pub drawn_landscape_components: u32,
    pub total_input_instances: u32,
    pub total_drawn_instances: u32,
    pub vt_textures_decoded: u32,
    pub skinned_skeletal_draws: u32,
}
