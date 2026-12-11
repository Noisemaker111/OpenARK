//! Drop-in C-ABI surface (`#[no_mangle] pub extern "C"`) for `ark_renderer_host.dll`.
//!
//! Designed so both **ASA (`asa_client_payload.dll` / `VERSION.dll`)** and
//! **ASE (`ark_payload.dll` / `d3d11.dll`)** can dynamically load (`LoadLibrary` / `GetProcAddress`)
//! or link against `ark-renderer-host` with:
//! - Strict FourCC magic + ABI version handshake (`HOST_ABI_MAGIC`, `HOST_ABI_VERSION`)
//! - Safe panic boundaries (`std::panic::catch_unwind`) on every single FFI entry point
//! - Null-pointer and slice-length validation before dereferencing any caller pointer
//! - Clean GPU drain & zero-leak teardown via [`ark_host_destroy`]

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use ark_swapchain_interop::{AdapterLuid, InteropFormat, INTEROP_ABI_MAGIC, INTEROP_ABI_VERSION};
pub use ark_ue_bridge::host_abi::ArkHostConfigC;
use ark_ue_bridge::host_abi::{
    CameraSnapshot, LiveCutoverAuditPod, LiveSceneLightingPod, LiveSlice, LiveWorldSubmission,
    CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK, HOST_ERR_PRESENT_UNAVAILABLE, HOST_LIVE_INGRESS,
};
use ark_ue_bridge::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, SkeletalMeshPod, StaticMeshInstancePod, SubsystemId,
    WorldSnapshotHeader,
};
use ark_vk_renderer::live::SwapchainInteropConfig;
use ark_vk_renderer::scene_abi::{EngineFlavor, PipelineBucket, SceneFrameHeader, SlateCompositeDesc};

use crate::live::ase_parity::{validate_ase_parity_submission, AseParityValidationError, PendingAseParityUpdate};
pub use crate::live::ase_parity::{
    AseBoneMatrixPod, AseLandscapeLayerPod, AseLandscapeSurfacePod, AseMaterialPbrPod, AseSkeletalLod0Pod,
    AseSkeletalSkinningPod, AseTextureMipPod, LiveWorldParitySubmission, ASE_MAT_HAS_BASE_COLOR_TINT,
    ASE_MAT_HAS_EMISSIVE_COLOR, ASE_MAT_HAS_EMISSIVE_INTENSITY, ASE_MAT_HAS_METALLIC_SCALAR,
    ASE_MAT_HAS_NORMAL_STRENGTH, ASE_MAT_HAS_ROUGHNESS_SCALAR, ASE_MAT_HAS_SUBSURFACE_COLOR, ASE_MAT_IS_INSTANCE,
    ASE_MAT_OVERRIDES_BASE_PROPERTIES, ASE_PARITY_MAGIC, ASE_PARITY_VERSION, ASE_SKEL_BONE_SRC_CACHED_SPACE_BASES,
    ASE_SKEL_BONE_SRC_GPU_SKIN_REF_TO_LOCAL, ASE_SKEL_BONE_SRC_MASTER_POSE, ASE_SKEL_BONE_SRC_NONE,
    ASE_SKEL_BONE_SRC_SPACE_BASES,
};
use crate::live::LiveState;
use crate::pipeline::{HostConfig, HostError, HostTelemetry, RendererHost, WorldSubmission};
use crate::{HOST_ABI_MAGIC, HOST_ABI_VERSION};

mod exports;

#[cfg(test)]
mod tests;

pub use exports::{
    ark_host_abi_version, ark_host_configure_interop, ark_host_create, ark_host_destroy, ark_host_dump_parity_audit,
    ark_host_get_telemetry, ark_host_last_pass_gpu_ms, ark_host_query_vk_luid, ark_host_render_frame,
    ark_host_render_interop_frame, ark_host_set_cutover_audit, ark_host_submit_ase_parity, ark_host_submit_world,
    ark_host_teardown_interop, ark_host_toggle_subsystem, ark_host_update_camera,
};

/// Status codes returned across the C-ABI boundary (`0` = success, `< 0` = error).
pub const ARK_HOST_OK: i32 = 0;
pub const ARK_HOST_ERR_NULL_PTR: i32 = -1;
pub const ARK_HOST_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_HOST_ERR_INVALID_ARG: i32 = -3;
pub const ARK_HOST_ERR_GPU_INIT: i32 = -4;
pub const ARK_HOST_ERR_GPU_RENDER: i32 = -5;
pub const ARK_HOST_ERR_LUID_MISMATCH: i32 = -7;
pub const ARK_HOST_ERR_PANIC: i32 = -99;

/// Phase 2E direct D3D12 <-> Vulkan swapchain & native Slate HUD interop descriptor.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkHostInteropDescC {
    pub magic: u32,
    pub abi_version: u32,
    pub d3d_adapter_luid: u64,
    pub resize_epoch: u64,
    pub width: u32,
    pub height: u32,
    pub backbuffer_count: u32,
    pub backbuffer_dxgi_format: u32,
    pub slate_handle: u64,
    pub slate_dxgi_format: u32,
    /// `0` = straight alpha, `1` = premultiplied alpha, `2` = UE5 adaptive Slate composite.
    pub slate_blend_mode: u32,
    pub timeline_fence_handle: u64,
    pub timeline_initial_value: u64,
    pub backbuffer_handles: [u64; 4],
}

/// Staging mailbox decoupling GameThread snapshot/camera ingress (`pending_live`) from
/// RHIThread Vulkan rendering (`state`) so neither thread ever stalls waiting on the other!
#[derive(Default)]
struct PendingLiveUpdate {
    ingress_frames: u64,
    input_static_instances: u32,
    input_ism_batches: u32,
    input_ism_instances: u32,
    input_skeletal_instances: u32,
    active_lights: u32,
    landscape_components: u32,
    cpu_prep_total_us: f64,
    has_counts: bool,

    world_ptr: u64,
    exe_base: u64,
    time_seconds: f64,
    water_level_z: f64,
    has_water_level: bool,
    scene_lighting: LiveSceneLightingPod,
    has_scene_lighting: bool,
    camera: Option<CameraSnapshot>,
    has_full_snapshot: bool,
    statics: Vec<StaticMeshInstancePod>,
    ism: Vec<InstancedStaticMeshBatchPod>,
    skeletal: Vec<SkeletalMeshPod>,
    lights: Vec<LightPod>,
    landscapes: Vec<LandscapeTilePod>,
    ase_parity: PendingAseParityUpdate,
}

/// Opaque host handle owned across the C-ABI boundary.
///
/// Lock order invariant: NEVER acquire `state` while holding `pending_live` (always `state` ->
/// `pending_live`, or `pending_live` alone on the GameThread ingress fast path).
#[repr(C)]
pub struct ArkHostHandle {
    is_live: bool,
    gpu_requested: bool,
    active_mask: AtomicU32,
    pending_live: Mutex<PendingLiveUpdate>,
    state: Mutex<HostState>,
}

enum HostState {
    Standalone(Box<RendererHost>),
    Live(Box<LiveState>),
}

/// Recovers a potentially poisoned `Mutex` guard so a single transient GPU/OOM panic inside a
/// C-ABI entry point never permanently wedges every subsequent call with `PoisonError` (`-99`).
#[inline]
fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn drain_pending_live(pending_lock: &Mutex<PendingLiveUpdate>, live: &mut LiveState) {
    let mut p = lock_recover(pending_lock);
    if p.has_counts {
        live.telemetry.frame_index = p.ingress_frames;
        live.telemetry.input_static_instances = p.input_static_instances;
        live.telemetry.input_ism_batches = p.input_ism_batches;
        live.telemetry.input_ism_instances = p.input_ism_instances;
        live.telemetry.input_skeletal_instances = p.input_skeletal_instances;
        live.telemetry.active_lights = p.active_lights;
        live.telemetry.landscape_components = p.landscape_components;
        live.telemetry.cpu_prep_total_us = p.cpu_prep_total_us;
        p.has_counts = false;
    }
    if p.has_full_snapshot {
        if live.world_ptr != 0 && live.world_ptr != p.world_ptr {
            live.evict_world_caches();
        }
        live.world_ptr = p.world_ptr;
        live.exe_base = p.exe_base;
        live.time_seconds = p.time_seconds;
        live.water_level_z = p.water_level_z;
        live.has_water_level = p.has_water_level;
        core::mem::swap(&mut live.statics, &mut p.statics);
        core::mem::swap(&mut live.ism, &mut p.ism);
        core::mem::swap(&mut live.skeletal, &mut p.skeletal);
        core::mem::swap(&mut live.lights, &mut p.lights);
        core::mem::swap(&mut live.landscapes, &mut p.landscapes);
        live.scene_dirty = true;
        p.has_full_snapshot = false;
    } else if p.has_water_level {
        live.water_level_z = p.water_level_z;
        live.has_water_level = true;
    }
    if p.has_scene_lighting {
        live.apply_scene_lighting(p.scene_lighting);
        p.has_scene_lighting = false;
    }
    if p.ase_parity.has_parity {
        live.ingest_ase_parity(&mut p.ase_parity);
    }
    if let Some(cam) = p.camera.take() {
        live.camera = Some(cam);
        live.last_camera = Some(cam);
        if p.time_seconds.is_finite() {
            live.time_seconds = p.time_seconds;
        }
    }
}

unsafe fn live_slice<T>(raw: &LiveSlice<T>) -> Option<&[T]> {
    if raw.len == 0 {
        return Some(&[]);
    }
    if raw.data.is_null() || !raw.data.is_aligned() || raw.len > ark_ue_bridge::extract::MAX_SAFE_ARRAY_ELEMENTS {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(raw.data, raw.len) })
}

unsafe fn submit_live_staged(handle: &ArkHostHandle, world: &LiveWorldSubmission) -> i32 {
    if world.abi_version != HOST_ABI_VERSION {
        return ARK_HOST_ERR_ABI_MISMATCH;
    }
    if handle.active_mask.load(Ordering::Acquire) & SubsystemId::Renderer3D.bit() == 0 {
        return ARK_HOST_OK;
    }
    let start = std::time::Instant::now();
    let (Some(statics), Some(ism), Some(skeletal), Some(lights), Some(landscapes)) = (unsafe {
        (
            live_slice(&world.statics),
            live_slice(&world.ism),
            live_slice(&world.skeletal),
            live_slice(&world.lights),
            live_slice(&world.landscapes),
        )
    }) else {
        return ARK_HOST_ERR_INVALID_ARG;
    };
    if world.world.world_ptr == 0
        || world.world.scene_ptr == 0
        || !world
            .camera
            .origin
            .iter()
            .chain(&world.camera.view)
            .chain(&world.camera.projection)
            .all(|v| v.is_finite())
    {
        return ARK_HOST_ERR_INVALID_ARG;
    }
    let Some(instance_count) = ism
        .iter()
        .try_fold(0u32, |sum, batch| sum.checked_add(batch.instance_count))
    else {
        return ARK_HOST_ERR_INVALID_ARG;
    };
    let mut p = lock_recover(&handle.pending_live);
    p.ingress_frames += 1;
    p.input_static_instances = statics.len() as u32;
    p.input_ism_batches = ism.len() as u32;
    p.input_ism_instances = instance_count;
    p.input_skeletal_instances = skeletal.len() as u32;
    p.active_lights = lights.len() as u32;
    p.landscape_components = landscapes.len() as u32;
    p.scene_lighting = world.scene_lighting;
    p.has_scene_lighting = true;
    p.water_level_z = world.water_level_z;
    p.has_water_level = world.has_water_level != 0;
    p.has_counts = true;
    if handle.gpu_requested {
        p.world_ptr = world.world.world_ptr;
        p.exe_base = world.exe_base;
        p.time_seconds = world.world.time_seconds;
        p.camera = Some(world.camera);
        p.statics.clear();
        p.statics.extend_from_slice(statics);
        p.ism.clear();
        p.ism.extend_from_slice(ism);
        p.skeletal.clear();
        p.skeletal.extend_from_slice(skeletal);
        p.lights.clear();
        p.lights.extend_from_slice(lights);
        p.landscapes.clear();
        p.landscapes.extend_from_slice(landscapes);
        p.has_full_snapshot = true;
    }
    p.cpu_prep_total_us = start.elapsed().as_secs_f64() * 1e6;
    ARK_HOST_OK
}

unsafe fn submit_ase_parity_staged(handle: &ArkHostHandle, parity: &LiveWorldParitySubmission) -> i32 {
    let valid_parity = match unsafe { validate_ase_parity_submission(parity) } {
        Ok(v) => v,
        Err(AseParityValidationError::AbiMismatch) => return ARK_HOST_ERR_ABI_MISMATCH,
        Err(AseParityValidationError::InvalidArg) => return ARK_HOST_ERR_INVALID_ARG,
    };
    if handle.active_mask.load(Ordering::Acquire) & SubsystemId::Renderer3D.bit() == 0 {
        return ARK_HOST_OK;
    }
    let world = &parity.base;
    let start = std::time::Instant::now();
    let (Some(statics), Some(ism), Some(skeletal), Some(lights), Some(landscapes)) = (unsafe {
        (
            live_slice(&world.statics),
            live_slice(&world.ism),
            live_slice(&world.skeletal),
            live_slice(&world.lights),
            live_slice(&world.landscapes),
        )
    }) else {
        return ARK_HOST_ERR_INVALID_ARG;
    };
    if world.world.world_ptr == 0
        || world.world.scene_ptr == 0
        || !world
            .camera
            .origin
            .iter()
            .chain(&world.camera.view)
            .chain(&world.camera.projection)
            .all(|v| v.is_finite())
    {
        return ARK_HOST_ERR_INVALID_ARG;
    }
    let Some(instance_count) = ism
        .iter()
        .try_fold(0u32, |sum, batch| sum.checked_add(batch.instance_count))
    else {
        return ARK_HOST_ERR_INVALID_ARG;
    };

    let mut p = lock_recover(&handle.pending_live);
    p.ingress_frames += 1;
    p.input_static_instances = statics.len() as u32;
    p.input_ism_batches = ism.len() as u32;
    p.input_ism_instances = instance_count;
    p.input_skeletal_instances = skeletal.len() as u32;
    p.active_lights = lights.len() as u32;
    p.landscape_components = landscapes.len() as u32;
    p.scene_lighting = world.scene_lighting;
    p.has_scene_lighting = true;
    p.water_level_z = world.water_level_z;
    p.has_water_level = world.has_water_level != 0;
    p.has_counts = true;
    if handle.gpu_requested {
        p.world_ptr = world.world.world_ptr;
        p.exe_base = world.exe_base;
        p.time_seconds = world.world.time_seconds;
        p.camera = Some(world.camera);
        p.statics.clear();
        p.statics.extend_from_slice(statics);
        p.ism.clear();
        p.ism.extend_from_slice(ism);
        p.skeletal.clear();
        p.skeletal.extend_from_slice(skeletal);
        p.lights.clear();
        p.lights.extend_from_slice(lights);
        p.landscapes.clear();
        p.landscapes.extend_from_slice(landscapes);
        p.has_full_snapshot = true;
    }
    p.ase_parity.copy_from(&valid_parity);
    p.cpu_prep_total_us = start.elapsed().as_secs_f64() * 1e6;
    ARK_HOST_OK
}

/// C-ABI zero-copy world submission descriptor passed to [`ark_host_submit_world`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkWorldSubmissionC {
    pub abi_version: u32,
    pub _pad0: u32,
    pub world_header: WorldSnapshotHeader,
    pub frame_header: SceneFrameHeader,
    pub camera_origin_lwc: [f64; 3],

    pub static_instances: *const StaticMeshInstancePod,
    pub static_instance_count: u32,
    pub _pad1: u32,
    /// Optional parallel arrays (null = use default handles/extents).
    pub static_mesh_handles: *const u32,
    pub static_material_handles: *const u32,
    pub static_half_extents: *const [f32; 3],

    pub skeletal_instances: *const SkeletalMeshPod,
    pub skeletal_instance_count: u32,
    pub skeletal_mesh_handle: u32,
    pub skeletal_material_handles: *const u32,
    pub skeletal_half_extents: [f32; 3],
    pub delta_time_sec: f32,

    pub lights: *const LightPod,
    pub light_count: u32,
    pub use_anim_time_override: u32,
    pub anim_time_override: f32,
    pub has_slate_desc: u32,

    pub slate_desc: SlateCompositeDesc,
    pub slate_rgba: *const u8,
    pub slate_rgba_len: u32,
    pub _pad2: u32,
}

// Compile-time ABI-3 layout invariants guaranteeing byte-exact C-ABI parity with `asa-client-prof`.
const _: () = {
    assert!(HOST_ABI_VERSION == 3);
    assert!(core::mem::size_of::<ArkHostInteropDescC>() == 104);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, magic) == 0);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, abi_version) == 4);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, d3d_adapter_luid) == 8);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, slate_handle) == 40);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, backbuffer_handles) == 72);

    assert!(core::mem::offset_of!(ArkWorldSubmissionC, abi_version) == 0);
    assert!(core::mem::offset_of!(ArkWorldSubmissionC, world_header) == 8);
    assert!(core::mem::offset_of!(LiveWorldSubmission, abi_version) == 0);
    assert!(core::mem::offset_of!(LiveWorldSubmission, world) == 8);
    assert!(core::mem::size_of::<LiveSceneLightingPod>() == 192);
    assert!(core::mem::size_of::<LiveCutoverAuditPod>() == 160);
};

#[inline]
fn decode_engine_flavor(raw: u32) -> Option<EngineFlavor> {
    match raw {
        1 => Some(EngineFlavor::AsaUe58),
        2 => Some(EngineFlavor::AseUe45),
        _ => None,
    }
}

#[inline]
fn decode_subsystem_id(raw: u8) -> Option<SubsystemId> {
    match raw {
        0 => Some(SubsystemId::Renderer3D),
        1 => Some(SubsystemId::SlateUi),
        2 => Some(SubsystemId::SceneExtraction),
        3 => Some(SubsystemId::AnimationRigVm),
        4 => Some(SubsystemId::PhysicsMovement),
        5 => Some(SubsystemId::NetworkReplication),
        6 => Some(SubsystemId::NiagaraFoliageAudio),
        _ => None,
    }
}

#[inline]
fn map_host_error(err: HostError) -> i32 {
    match err {
        HostError::InvalidConfig(_) | HostError::InvalidSubmission(_) => ARK_HOST_ERR_INVALID_ARG,
        HostError::GpuInitFailed(_) => ARK_HOST_ERR_GPU_INIT,
        HostError::GpuRenderFailed(_) => ARK_HOST_ERR_GPU_RENDER,
    }
}
