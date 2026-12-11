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

pub use ark_ue_bridge::host_abi::ArkHostConfigC;
use ark_swapchain_interop::{
    AdapterLuid, InteropFormat, INTEROP_ABI_MAGIC, INTEROP_ABI_VERSION,
};
use ark_ue_bridge::host_abi::{
    CameraSnapshot, LiveCutoverAuditPod, LiveSceneLightingPod, LiveSlice, LiveWorldSubmission,
    CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK, HOST_ERR_PRESENT_UNAVAILABLE, HOST_LIVE_INGRESS,
};
use ark_ue_bridge::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, SkeletalMeshPod,
    StaticMeshInstancePod, SubsystemId, WorldSnapshotHeader,
};
use ark_vk_renderer::live::SwapchainInteropConfig;
use ark_vk_renderer::scene_abi::{
    EngineFlavor, PipelineBucket, SceneFrameHeader, SlateCompositeDesc,
};

pub use crate::live::ase_parity::{
    AseBoneMatrixPod, AseLandscapeLayerPod, AseLandscapeSurfacePod, AseMaterialPbrPod,
    AseSkeletalLod0Pod, AseSkeletalSkinningPod, AseTextureMipPod, LiveWorldParitySubmission,
    ASE_MAT_HAS_BASE_COLOR_TINT, ASE_MAT_HAS_EMISSIVE_COLOR, ASE_MAT_HAS_EMISSIVE_INTENSITY,
    ASE_MAT_HAS_METALLIC_SCALAR, ASE_MAT_HAS_NORMAL_STRENGTH, ASE_MAT_HAS_ROUGHNESS_SCALAR,
    ASE_MAT_HAS_SUBSURFACE_COLOR, ASE_MAT_IS_INSTANCE, ASE_MAT_OVERRIDES_BASE_PROPERTIES,
    ASE_PARITY_MAGIC, ASE_PARITY_VERSION, ASE_SKEL_BONE_SRC_CACHED_SPACE_BASES,
    ASE_SKEL_BONE_SRC_GPU_SKIN_REF_TO_LOCAL, ASE_SKEL_BONE_SRC_MASTER_POSE,
    ASE_SKEL_BONE_SRC_NONE, ASE_SKEL_BONE_SRC_SPACE_BASES,
};
use crate::live::ase_parity::{
    validate_ase_parity_submission, AseParityValidationError, PendingAseParityUpdate,
};
use crate::live::LiveState;
use crate::pipeline::{HostConfig, HostError, HostTelemetry, RendererHost, WorldSubmission};
use crate::{HOST_ABI_MAGIC, HOST_ABI_VERSION};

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
    if raw.data.is_null()
        || !raw.data.is_aligned()
        || raw.len > ark_ue_bridge::extract::MAX_SAFE_ARRAY_ELEMENTS
    {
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

unsafe fn submit_ase_parity_staged(
    handle: &ArkHostHandle,
    parity: &LiveWorldParitySubmission,
) -> i32 {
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

/// Returns the compiled C-ABI version (`HOST_ABI_VERSION`) for DLL handshake verification.
#[no_mangle]
pub extern "C" fn ark_host_abi_version() -> u32 {
    HOST_ABI_VERSION
}

/// Creates a new [`RendererHost`] instance behind an opaque [`ArkHostHandle`].
///
/// # Safety
/// - `config` must point to a valid [`ArkHostConfigC`].
/// - `out_handle` must point to writable storage for a `*mut ArkHostHandle`.
#[no_mangle]
pub unsafe extern "C" fn ark_host_create(
    config: *const ArkHostConfigC,
    out_handle: *mut *mut ArkHostHandle,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if config.is_null() || out_handle.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        *out_handle = core::ptr::null_mut();

        let cfg = &*config;
        if cfg.magic != HOST_ABI_MAGIC || cfg.abi_version != HOST_ABI_VERSION {
            return ARK_HOST_ERR_ABI_MISMATCH;
        }
        let Some(flavor) = decode_engine_flavor(cfg.engine_flavor) else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        if cfg.mode == HOST_LIVE_INGRESS {
            if !matches!(flavor, EngineFlavor::AsaUe58 | EngineFlavor::AseUe45) {
                return HOST_ERR_PRESENT_UNAVAILABLE;
            }
            if cfg.enable_gpu != 0
                && (!(1..=8192).contains(&cfg.width) || !(1..=8192).contains(&cfg.height))
            {
                return ARK_HOST_ERR_INVALID_ARG;
            }
            *out_handle = Box::into_raw(Box::new(ArkHostHandle {
                is_live: true,
                gpu_requested: cfg.enable_gpu != 0,
                active_mask: AtomicU32::new(cfg.initial_subsystem_mask),
                pending_live: Mutex::new(PendingLiveUpdate::default()),
                state: Mutex::new(HostState::Live(Box::new(LiveState::new(
                    cfg.width,
                    cfg.height,
                    cfg.enable_gpu != 0,
                    HostTelemetry {
                        abi_version: HOST_ABI_VERSION,
                        engine_flavor: cfg.engine_flavor,
                        active_subsystem_mask: cfg.initial_subsystem_mask,
                        viewport_width: cfg.width,
                        viewport_height: cfg.height,
                        ..Default::default()
                    },
                )))),
            }));
            return ARK_HOST_OK;
        }
        if cfg.mode != 0 {
            return ARK_HOST_ERR_INVALID_ARG;
        }

        let def = HostConfig::default();
        let rust_cfg = HostConfig {
            engine_flavor: flavor,
            width: cfg.width,
            height: cfg.height,
            max_static_instances: if cfg.max_static_instances > 0 {
                cfg.max_static_instances as usize
            } else {
                def.max_static_instances
            },
            max_skeletal_instances: if cfg.max_skeletal_instances > 0 {
                cfg.max_skeletal_instances as usize
            } else {
                def.max_skeletal_instances
            },
            bones_per_skeleton: if cfg.bones_per_skeleton > 0 {
                cfg.bones_per_skeleton as usize
            } else {
                def.bones_per_skeleton
            },
            max_lights: if cfg.max_lights > 0 {
                cfg.max_lights as usize
            } else {
                def.max_lights
            },
            enable_gpu: cfg.enable_gpu != 0,
            initial_subsystem_mask: if cfg.initial_subsystem_mask != 0 {
                cfg.initial_subsystem_mask
            } else {
                def.initial_subsystem_mask
            },
        };

        match RendererHost::new(rust_cfg) {
            Ok(host) => {
                *out_handle = Box::into_raw(Box::new(ArkHostHandle {
                    is_live: false,
                    gpu_requested: cfg.enable_gpu != 0,
                    active_mask: AtomicU32::new(cfg.initial_subsystem_mask),
                    pending_live: Mutex::new(PendingLiveUpdate::default()),
                    state: Mutex::new(HostState::Standalone(Box::new(host))),
                }));
                ARK_HOST_OK
            }
            Err(e) => map_host_error(e),
        }
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Submits a zero-copy UE world snapshot and executes the full zero-allocation CPU prep pipeline
/// (`Extract -> AVX2 Cull & 3D BVH -> AVX2 Bones & [!CanSee] Wake -> ScenePacketAbi`).
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`].
/// - `world` and any non-null slice pointers inside it must be valid for their declared counts.
#[no_mangle]
pub unsafe extern "C" fn ark_host_submit_world(
    handle: *mut ArkHostHandle,
    world: *const ArkWorldSubmissionC,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || world.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        if h.is_live {
            return submit_live_staged(h, &*world.cast::<LiveWorldSubmission>());
        }
        let mut guard = lock_recover(&h.state);
        let HostState::Standalone(host) = &mut *guard else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        let w = &*world;
        if w.abi_version != HOST_ABI_VERSION {
            return ARK_HOST_ERR_ABI_MISMATCH;
        }

        let static_instances = if w.static_instance_count == 0 {
            &[][..]
        } else if w.static_instances.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        } else {
            core::slice::from_raw_parts(w.static_instances, w.static_instance_count as usize)
        };

        let static_mesh_handles = if w.static_mesh_handles.is_null() || w.static_instance_count == 0
        {
            &[][..]
        } else {
            core::slice::from_raw_parts(w.static_mesh_handles, w.static_instance_count as usize)
        };

        let static_material_handles = if w.static_material_handles.is_null()
            || w.static_instance_count == 0
        {
            &[][..]
        } else {
            core::slice::from_raw_parts(w.static_material_handles, w.static_instance_count as usize)
        };

        let static_half_extents = if w.static_half_extents.is_null() || w.static_instance_count == 0
        {
            &[][..]
        } else {
            core::slice::from_raw_parts(w.static_half_extents, w.static_instance_count as usize)
        };

        let skeletal_instances = if w.skeletal_instance_count == 0 {
            &[][..]
        } else if w.skeletal_instances.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        } else {
            core::slice::from_raw_parts(w.skeletal_instances, w.skeletal_instance_count as usize)
        };

        let skeletal_material_handles =
            if w.skeletal_material_handles.is_null() || w.skeletal_instance_count == 0 {
                &[][..]
            } else {
                core::slice::from_raw_parts(
                    w.skeletal_material_handles,
                    w.skeletal_instance_count as usize,
                )
            };

        let lights = if w.light_count == 0 {
            &[][..]
        } else if w.lights.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        } else {
            core::slice::from_raw_parts(w.lights, w.light_count as usize)
        };

        let slate_rgba = if w.slate_rgba.is_null() || w.slate_rgba_len == 0 {
            None
        } else {
            Some(core::slice::from_raw_parts(
                w.slate_rgba,
                w.slate_rgba_len as usize,
            ))
        };

        const EMPTY_BUCKETS: &[PipelineBucket] = &[];
        let sub = WorldSubmission {
            world_header: w.world_header,
            frame_header: w.frame_header,
            camera_origin_lwc: w.camera_origin_lwc,
            static_instances,
            static_mesh_handles,
            static_material_handles,
            static_buckets: EMPTY_BUCKETS,
            static_half_extents,
            skeletal_instances,
            skeletal_material_handles,
            skeletal_mesh_handle: w.skeletal_mesh_handle,
            skeletal_half_extents: w.skeletal_half_extents,
            lights,
            dynamic_bvh_moves: &[],
            delta_time_sec: w.delta_time_sec,
            anim_time_override: (w.use_anim_time_override != 0).then_some(w.anim_time_override),
            slate_desc: (w.has_slate_desc != 0).then_some(w.slate_desc),
            slate_rgba,
        };

        match host.prepare_frame_cpu(&sub) {
            Ok(_) => ARK_HOST_OK,
            Err(e) => map_host_error(e),
        }
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Submits a zero-copy ASE (UE 4.5) `'ARKP'` v1 visual-parity world bundle (`LiveWorldParitySubmission`)
/// carrying the embedded 648-byte ABI-3 `LiveWorldSubmission` plus resolved PBR materials, resident
/// texture mips, landscape weightmap surfaces & layers, skeletal LOD0 buffers, and live bone matrices.
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`] in `HOST_LIVE_INGRESS` mode.
/// - `submission` and any non-empty slice pointers inside it must be valid for their declared lengths.
#[no_mangle]
pub unsafe extern "C" fn ark_host_submit_ase_parity(
    handle: *mut ArkHostHandle,
    submission: *const LiveWorldParitySubmission,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || submission.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        if !h.is_live {
            return ARK_HOST_ERR_INVALID_ARG;
        }
        submit_ase_parity_staged(h, &*submission)
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Renders the last submitted world on the 6-pass Vulkan/DX12 GPU backend + Slate HUD composite
/// and optionally writes measured [`HostTelemetry`] into `out_telemetry`.
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`].
/// - `out_telemetry` may be null; if non-null it must point to writable [`HostTelemetry`] storage.
#[no_mangle]
pub unsafe extern "C" fn ark_host_render_frame(
    handle: *mut ArkHostHandle,
    out_telemetry: *mut HostTelemetry,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let host = match &mut *guard {
            HostState::Live(live) => {
                drain_pending_live(&h.pending_live, live);
                let rc =
                    if live.telemetry.active_subsystem_mask & SubsystemId::Renderer3D.bit() == 0 {
                        ARK_HOST_OK
                    } else if live.gpu_requested {
                        live.telemetry.gpu_render_ms = 0.0;
                        live.telemetry.total_frame_ms = 0.0;
                        match live.render() {
                            Ok(()) => ARK_HOST_OK,
                            Err(reason) => {
                                eprintln!("ark_renderer_host live render: {reason}");
                                ARK_HOST_ERR_GPU_RENDER
                            }
                        }
                    } else {
                        HOST_ERR_PRESENT_UNAVAILABLE
                    };
                if !out_telemetry.is_null() {
                    *out_telemetry = live.telemetry;
                }
                return rc;
            }
            HostState::Standalone(host) => host,
        };
        match host.render_prepared_frame() {
            Ok(tel) => {
                if !out_telemetry.is_null() {
                    *out_telemetry = tel;
                }
                ARK_HOST_OK
            }
            Err(e) => map_host_error(e),
        }
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Atomically toggles a Layer-4 subsystem (`0..=6` matching [`SubsystemId`]) for live in-game A/B.
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`].
#[no_mangle]
pub unsafe extern "C" fn ark_host_toggle_subsystem(
    handle: *mut ArkHostHandle,
    subsystem_id: u8,
    enabled: u8,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let Some(id) = decode_subsystem_id(subsystem_id) else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        let h = &*handle;
        if enabled != 0 {
            h.active_mask.fetch_or(id.bit(), Ordering::AcqRel);
        } else {
            h.active_mask.fetch_and(!id.bit(), Ordering::AcqRel);
        }
        let mut guard = lock_recover(&h.state);
        match &mut *guard {
            HostState::Live(live) => {
                if enabled != 0 {
                    live.telemetry.active_subsystem_mask |= id.bit();
                } else {
                    live.telemetry.active_subsystem_mask &= !id.bit();
                    if id == SubsystemId::Renderer3D {
                        let mut p = lock_recover(&h.pending_live);
                        p.camera = None;
                        p.has_full_snapshot = false;
                        p.ase_parity.clear();
                        drop(p);
                        live.reset();
                    }
                }
            }
            HostState::Standalone(host) => host.toggle_subsystem(id, enabled != 0),
        }
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Copies the latest [`HostTelemetry`] snapshot into `out_telemetry`.
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`].
/// - `out_telemetry` must point to writable [`HostTelemetry`] storage.
#[no_mangle]
pub unsafe extern "C" fn ark_host_get_telemetry(
    handle: *const ArkHostHandle,
    out_telemetry: *mut HostTelemetry,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || out_telemetry.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        *out_telemetry = match &mut *guard {
            HostState::Live(live) => {
                let p = lock_recover(&h.pending_live);
                let mut tel = live.telemetry;
                if p.has_counts {
                    tel.frame_index = p.ingress_frames;
                    tel.input_static_instances = p.input_static_instances;
                    tel.input_ism_batches = p.input_ism_batches;
                    tel.input_ism_instances = p.input_ism_instances;
                    tel.input_skeletal_instances = p.input_skeletal_instances;
                    tel.active_lights = p.active_lights;
                    tel.landscape_components = p.landscape_components;
                    tel.cpu_prep_total_us = p.cpu_prep_total_us;
                }
                tel
            }
            HostState::Standalone(host) => host.telemetry(),
        };
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Copies the most recently harvested per-pass GPU timestamps (ms) into `out_pass_gpu_ms`
/// (caller-provided storage for exactly 6 `f32`s in `PASS_GPU_LABELS` order:
/// `[shadow, main_opaque, sky_clouds, water, lighting_ao, post_slate]`; slot 2 sums sky+clouds
/// and slot 4 stays `0.0` while lighting/AO remains fused into Pass 2).
///
/// Additive ABI-3-safe getter: existing structs keep their byte layout and older hosts simply
/// lack this export. A live handle with no backend yet (or a standalone host) reports all-zero
/// passes with [`ARK_HOST_OK`]; non-finite / negative samples are sanitized to `0.0`.
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`].
/// - `out_pass_gpu_ms` must point to writable storage for 6 consecutive `f32`s.
#[no_mangle]
pub unsafe extern "C" fn ark_host_last_pass_gpu_ms(
    handle: *const ArkHostHandle,
    out_pass_gpu_ms: *mut f32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || out_pass_gpu_ms.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let mut passes = [0.0f32; 6];
        if let HostState::Live(live) = &mut *guard {
            if let Some(backend) = live.backend.as_ref() {
                passes = backend.last_pass_gpu_ms();
            }
        }
        let out = unsafe { core::slice::from_raw_parts_mut(out_pass_gpu_ms, 6) };
        for (dst, src) in out.iter_mut().zip(passes.iter()) {
            *dst = if src.is_finite() && *src > 0.0 { *src } else { 0.0 };
        }
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Drains all GPU work and destroys the [`RendererHost`] cleanly (`0` leaks).
/// Passing a null pointer is a safe no-op returning [`ARK_HOST_OK`].
///
/// # Safety
/// - `handle` must be null or a live handle returned by [`ark_host_create`] that has not been
///   previously destroyed.
#[no_mangle]
pub unsafe extern "C" fn ark_host_destroy(handle: *mut ArkHostHandle) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ARK_HOST_OK;
        }
        let boxed = Box::from_raw(handle);
        match boxed
            .state
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
        {
            HostState::Standalone(host) => host.shutdown(),
            HostState::Live(mut live) => live.teardown_interop(),
        }
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Configures Phase 2E direct D3D12 <-> Vulkan swapchain & Slate HUD interop on a live host.
///
/// # Safety
/// `handle` and `desc` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_host_configure_interop(
    handle: *mut ArkHostHandle,
    desc: *const ArkHostInteropDescC,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || desc.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let d = &*desc;
        if d.magic != INTEROP_ABI_MAGIC || d.abi_version != INTEROP_ABI_VERSION {
            return ARK_HOST_ERR_ABI_MISMATCH;
        }
        if d.width == 0
            || d.height == 0
            || d.width > 16_384
            || d.height > 16_384
            || !(1..=4).contains(&d.backbuffer_count)
            || d.slate_handle == 0
            || d.timeline_fence_handle == 0
        {
            return ARK_HOST_ERR_INVALID_ARG;
        }
        let Some(slate_format) = InteropFormat::from_dxgi(d.slate_dxgi_format) else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        let Some(backbuffer_format) = InteropFormat::from_dxgi(d.backbuffer_dxgi_format) else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        let expected_luid = AdapterLuid::from_u64(d.d3d_adapter_luid);
        if expected_luid.is_zero() {
            return ARK_HOST_ERR_LUID_MISMATCH;
        }
        let mut backbuffer_handles = Vec::with_capacity(d.backbuffer_count as usize);
        for i in 0..(d.backbuffer_count as usize) {
            if d.backbuffer_handles[i] == 0 {
                return ARK_HOST_ERR_INVALID_ARG;
            }
            backbuffer_handles.push(d.backbuffer_handles[i]);
        }

        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let HostState::Live(live) = &mut *guard else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        let cfg = SwapchainInteropConfig {
            expected_luid,
            resize_epoch: d.resize_epoch,
            width: d.width,
            height: d.height,
            slate_handle: d.slate_handle,
            slate_format,
            backbuffer_handles,
            backbuffer_format,
            timeline_fence_handle: d.timeline_fence_handle,
            timeline_initial_value: d.timeline_initial_value,
        };
        match live.configure_interop(cfg, d.slate_blend_mode) {
            Ok(()) => ARK_HOST_OK,
            Err(reason) => {
                live.interop_errors = live.interop_errors.saturating_add(1);
                eprintln!("ark_renderer_host configure_interop failed: {reason}");
                if reason.contains("LUID") {
                    ARK_HOST_ERR_LUID_MISMATCH
                } else {
                    ARK_HOST_ERR_GPU_INIT
                }
            }
        }
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Tears down all imported D3D12 <-> Vulkan swapchain images & timeline semaphores (`vkDeviceWaitIdle`
/// + zero leaks). Must be called right before `IDXGISwapChain::ResizeBuffers` reallocates buffers.
///
/// # Safety
/// `handle` must be null or a live handle returned by [`ark_host_create`].
#[no_mangle]
pub unsafe extern "C" fn ark_host_teardown_interop(handle: *mut ArkHostHandle) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ARK_HOST_OK;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        if let HostState::Live(live) = &mut *guard {
            live.teardown_interop();
        }
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Queries the active Vulkan discrete adapter LUID on a live host (for strict LUID verification).
///
/// # Safety
/// `handle` and `out_luid` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_host_query_vk_luid(
    handle: *mut ArkHostHandle,
    out_luid: *mut u64,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || out_luid.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let HostState::Live(live) = &mut *guard else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        match live.query_vk_luid() {
            Ok(luid) => {
                *out_luid = luid;
                ARK_HOST_OK
            }
            Err(_) => ARK_HOST_ERR_GPU_INIT,
        }
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Renders the latest live world snapshot + native UE5 Slate HUD composite directly into the
/// imported swapchain target for `backbuffer_index` with **ZERO CPU staging readback**, waiting
/// GPU-side on `wait_fence_value` and signaling `signal_fence_value` back to D3D12!
///
/// # Safety
/// `handle` must be a live handle returned by [`ark_host_create`]; `out_telemetry` may be null.
#[no_mangle]
pub unsafe extern "C" fn ark_host_render_interop_frame(
    handle: *mut ArkHostHandle,
    backbuffer_index: u32,
    wait_fence_value: u64,
    signal_fence_value: u64,
    out_telemetry: *mut HostTelemetry,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let HostState::Live(live) = &mut *guard else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        drain_pending_live(&h.pending_live, live);
        let rc = if live.telemetry.active_subsystem_mask & SubsystemId::Renderer3D.bit() == 0 {
            ARK_HOST_OK
        } else if live.gpu_requested {
            match live.render_interop(backbuffer_index, wait_fence_value, signal_fence_value) {
                Ok(()) => ARK_HOST_OK,
                Err(reason) => {
                    live.interop_errors = live.interop_errors.saturating_add(1);
                    eprintln!("ark_renderer_host live interop render: {reason}");
                    ARK_HOST_ERR_GPU_RENDER
                }
            }
        } else {
            HOST_ERR_PRESENT_UNAVAILABLE
        };
        if !out_telemetry.is_null() {
            *out_telemetry = live.telemetry;
        }
        rc
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Ultra-fast (<1 us) lock-decoupled camera-only update for GameThread frames where incremental
/// World Partition discovery is in progress (`Err("discovering_scene")`): updates the live camera
/// without touching `state` so UE5's 20.6 ms 3D renderer stays 100% skipped!
///
/// # Safety
/// `handle` and `camera` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_host_update_camera(
    handle: *mut ArkHostHandle,
    camera: *const CameraSnapshot,
    time_seconds: f64,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || camera.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        if !h.is_live {
            return ARK_HOST_ERR_INVALID_ARG;
        }
        let cam = *camera;
        if !cam
            .origin
            .iter()
            .chain(&cam.view)
            .chain(&cam.projection)
            .all(|v| v.is_finite())
        {
            return ARK_HOST_ERR_INVALID_ARG;
        }
        if h.active_mask.load(Ordering::Acquire) & SubsystemId::Renderer3D.bit() == 0 {
            return ARK_HOST_OK;
        }
        let mut p = lock_recover(&h.pending_live);
        p.camera = Some(cam);
        if time_seconds.is_finite() {
            p.time_seconds = time_seconds;
        }
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Records real live Slate cutover telemetry (`SlateRtMode`, `redirect_hits`, `fallback_reason`)
/// pushed from `asa-client-prof/src/cutover.rs` so `parity-audit.json` reflects exact D3D12
/// `OMSetRenderTargets` redirect state rather than inferring it from DXGI format alone.
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`].
/// - `audit` must point to a valid [`LiveCutoverAuditPod`].
#[no_mangle]
pub unsafe extern "C" fn ark_host_set_cutover_audit(
    handle: *mut ArkHostHandle,
    audit: *const LiveCutoverAuditPod,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() || audit.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let pod = *audit;
        if pod.abi_version != HOST_ABI_VERSION {
            return ARK_HOST_ERR_ABI_MISMATCH;
        }
        if pod.slate_rt_mode > CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK {
            return ARK_HOST_ERR_INVALID_ARG;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let HostState::Live(live) = &mut *guard else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        live.set_cutover_audit(pod);
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

/// Writes a complete live `RenderParityAudit` JSON (`parity-audit.json`) from a live host handle
/// to `out_path_utf8` (or falls back to `ARK_PARITY_AUDIT_OUT` env var when `out_path_utf8` is null
/// or `out_path_len == 0`).
///
/// # Safety
/// - `handle` must be a live handle returned by [`ark_host_create`].
/// - If `out_path_len > 0`, `out_path_utf8` must point to `out_path_len` readable UTF-8 bytes.
#[no_mangle]
pub unsafe extern "C" fn ark_host_dump_parity_audit(
    handle: *mut ArkHostHandle,
    out_path_utf8: *const u8,
    out_path_len: usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let path_str = if !out_path_utf8.is_null() && out_path_len > 0 {
            if out_path_len > 4096 {
                return ARK_HOST_ERR_INVALID_ARG;
            }
            let bytes = core::slice::from_raw_parts(out_path_utf8, out_path_len);
            let Ok(s) = core::str::from_utf8(bytes) else {
                return ARK_HOST_ERR_INVALID_ARG;
            };
            s.to_string()
        } else if let Ok(env_path) = std::env::var("ARK_PARITY_AUDIT_OUT") {
            if env_path.is_empty() {
                return ARK_HOST_ERR_INVALID_ARG;
            }
            env_path
        } else {
            return ARK_HOST_ERR_INVALID_ARG;
        };

        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let HostState::Live(live) = &mut *guard else {
            return ARK_HOST_ERR_INVALID_ARG;
        };
        drain_pending_live(&h.pending_live, live);
        match live.write_parity_audit(std::path::Path::new(&path_str)) {
            Ok(()) => ARK_HOST_OK,
            Err(reason) => {
                eprintln!("ark_renderer_host dump_parity_audit failed: {reason}");
                ARK_HOST_ERR_GPU_RENDER
            }
        }
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_ue_bridge::host_abi::CameraSnapshot;
    use ark_ue_bridge::InstancedStaticMeshBatchPod;

    #[test]
    fn live_ingress_hot_toggle_stops_submission() {
        let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, true);
        config.mode = HOST_LIVE_INGRESS;
        let mut raw = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
            config.enable_gpu = 0;
            assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
            let renderer_id = SubsystemId::Renderer3D as u8;
            assert_eq!(ark_host_toggle_subsystem(raw, renderer_id, 1), ARK_HOST_OK);
            let batches = [InstancedStaticMeshBatchPod {
                instance_count: 37,
                ..Default::default()
            }];
            let mut snapshot = LiveWorldSubmission {
                abi_version: HOST_ABI_VERSION,
                _pad: 0,
                world: WorldSnapshotHeader {
                    world_ptr: 1,
                    scene_ptr: 2,
                    ..Default::default()
                },
                camera: CameraSnapshot {
                    origin: [0.0; 3],
                    projection: [0.0; 16],
                    view: [0.0; 16],
                },
                statics: (&[][..]).into(),
                skeletal: (&[][..]).into(),
                lights: (&[][..]).into(),
                ism: batches.as_slice().into(),
                landscapes: (&[][..]).into(),
                exe_base: 0,
                water_level_z: 0.0,
                has_water_level: 0,
                _pad2: 0,
                scene_lighting: LiveSceneLightingPod::default(),
            };
            let submit =
                |s: &LiveWorldSubmission| ark_host_submit_world(raw, core::ptr::from_ref(s).cast());
            assert_eq!(submit(&snapshot), ARK_HOST_OK);
            let mut receipt = HostTelemetry::default();
            assert_eq!(
                ark_host_render_frame(raw, &mut receipt),
                HOST_ERR_PRESENT_UNAVAILABLE
            );
            assert_eq!(
                (
                    receipt.frame_index,
                    receipt.input_ism_batches,
                    receipt.input_ism_instances,
                    receipt.gpu_enabled
                ),
                (1, 1, 37, 0)
            );
            assert_eq!(ark_host_toggle_subsystem(raw, renderer_id, 0), ARK_HOST_OK);
            assert_eq!(submit(&snapshot), ARK_HOST_OK);
            assert_eq!(ark_host_render_frame(raw, &mut receipt), ARK_HOST_OK);
            assert_eq!((receipt.frame_index, receipt.active_subsystem_mask), (1, 0));
            assert_eq!(ark_host_toggle_subsystem(raw, renderer_id, 1), ARK_HOST_OK);
            snapshot.ism.data = core::ptr::null();
            assert_eq!(submit(&snapshot), ARK_HOST_ERR_INVALID_ARG);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
        }
    }

    #[test]
    fn interop_cabi_validates_nulls_magic_and_zero_luid_fail_closed() {
        let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
        config.mode = HOST_LIVE_INGRESS;
        let mut raw = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
            assert_eq!(
                ark_host_configure_interop(core::ptr::null_mut(), core::ptr::null()),
                ARK_HOST_ERR_NULL_PTR
            );
            assert_eq!(
                ark_host_query_vk_luid(raw, core::ptr::null_mut()),
                ARK_HOST_ERR_NULL_PTR
            );
            let mut desc = ArkHostInteropDescC {
                magic: 0xDEAD_BEEF,
                abi_version: INTEROP_ABI_VERSION,
                d3d_adapter_luid: 0,
                resize_epoch: 1,
                width: 1920,
                height: 1080,
                backbuffer_count: 2,
                backbuffer_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
                slate_handle: 0x100,
                slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
                slate_blend_mode: 2,
                timeline_fence_handle: 0x200,
                timeline_initial_value: 0,
                backbuffer_handles: [0x300, 0x301, 0, 0],
            };
            assert_eq!(
                ark_host_configure_interop(raw, &desc),
                ARK_HOST_ERR_ABI_MISMATCH
            );
            desc.magic = INTEROP_ABI_MAGIC;
            assert_eq!(
                ark_host_configure_interop(raw, &desc),
                ARK_HOST_ERR_LUID_MISMATCH
            );
            assert_eq!(ark_host_teardown_interop(raw), ARK_HOST_OK);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
        }
    }

    #[test]
    fn update_camera_validates_null_nan_and_updates_live_mailbox() {
        let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
        config.mode = HOST_LIVE_INGRESS;
        let mut raw = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
            assert_eq!(
                ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
                ARK_HOST_OK
            );
            assert_eq!(
                ark_host_update_camera(core::ptr::null_mut(), core::ptr::null(), 1.0),
                ARK_HOST_ERR_NULL_PTR
            );
            assert_eq!(
                ark_host_update_camera(raw, core::ptr::null(), 1.0),
                ARK_HOST_ERR_NULL_PTR
            );
            let mut cam = CameraSnapshot {
                origin: [1.0, 2.0, 3.0],
                projection: [0.0; 16],
                view: [0.0; 16],
            };
            assert_eq!(ark_host_update_camera(raw, &cam, 42.5), ARK_HOST_OK);
            cam.origin[0] = f64::NAN;
            assert_eq!(ark_host_update_camera(raw, &cam, 42.5), ARK_HOST_ERR_INVALID_ARG);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
        }
    }

    #[test]
    fn last_pass_gpu_ms_getter_validates_nulls_and_reports_zero_before_first_frame() {
        let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
        config.mode = HOST_LIVE_INGRESS;
        let mut raw = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
            let mut out = [9.0f32; 6];
            assert_eq!(
                ark_host_last_pass_gpu_ms(core::ptr::null(), out.as_mut_ptr()),
                ARK_HOST_ERR_NULL_PTR
            );
            assert_eq!(
                ark_host_last_pass_gpu_ms(raw, core::ptr::null_mut()),
                ARK_HOST_ERR_NULL_PTR
            );
            assert_eq!(ark_host_last_pass_gpu_ms(raw, out.as_mut_ptr()), ARK_HOST_OK);
            assert_eq!(out, [0.0f32; 6]);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
        }
    }

    #[test]
    fn dump_parity_audit_cabi_roundtrips_live_scene_lighting_and_lints() {
        use ark_render_lint::audit::RenderParityAudit;
        use ark_render_lint::rules::lint_audit;
        use ark_ue_bridge::host_abi::{
            SCENE_LIGHTING_HAS_HEIGHT_FOG, SCENE_LIGHTING_HAS_POST_PROCESS,
            SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN,
            SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, SCENE_LIGHTING_HAS_WATER_LEVEL,
        };

        let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
        config.mode = HOST_LIVE_INGRESS;
        let mut raw = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
            assert_eq!(
                ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
                ARK_HOST_OK
            );
            let snapshot = LiveWorldSubmission {
                abi_version: HOST_ABI_VERSION,
                _pad: 0,
                world: WorldSnapshotHeader {
                    world_ptr: 1,
                    scene_ptr: 2,
                    ..Default::default()
                },
                camera: CameraSnapshot {
                    origin: [0.0; 3],
                    projection: [0.0; 16],
                    view: [0.0; 16],
                },
                statics: (&[][..]).into(),
                skeletal: (&[][..]).into(),
                lights: (&[][..]).into(),
                ism: (&[][..]).into(),
                landscapes: (&[][..]).into(),
                exe_base: 0,
                water_level_z: -14455.2,
                has_water_level: 1,
                _pad2: 0,
                scene_lighting: LiveSceneLightingPod {
                    present_flags: SCENE_LIGHTING_HAS_SUN
                        | SCENE_LIGHTING_HAS_SKY_LIGHT
                        | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
                        | SCENE_LIGHTING_HAS_HEIGHT_FOG
                        | SCENE_LIGHTING_HAS_POST_PROCESS
                        | SCENE_LIGHTING_HAS_WATER_LEVEL,
                    sun_dir: [0.412, -0.585, 0.699],
                    sun_intensity: 11.4,
                    sun_color: [1.0, 0.94, 0.84],
                    sky_intensity: 1.35,
                    fog_density: 0.018,
                    fog_height_falloff: 0.22,
                    cloud_bottom_km: 1.6,
                    cloud_height_km: 4.5,
                    exposure_ev100: 0.45,
                    water_level_z: -14455.2,
                    ..Default::default()
                },
            };
            assert_eq!(
                ark_host_submit_world(raw, core::ptr::from_ref(&snapshot).cast()),
                ARK_HOST_OK
            );
            assert_eq!(
                ark_host_dump_parity_audit(core::ptr::null_mut(), core::ptr::null(), 0),
                ARK_HOST_ERR_NULL_PTR
            );

            let out_path = std::env::temp_dir().join("ark_host_cabi_parity_audit.json");
            let path_str = out_path.to_string_lossy().into_owned();
            let cutover_pod = LiveCutoverAuditPod {
                abi_version: HOST_ABI_VERSION,
                slate_rt_mode: ark_ue_bridge::host_abi::CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
                slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
                redirect_hits: 32,
                interop_errors: 0,
                ..Default::default()
            };
            assert_eq!(
                ark_host_set_cutover_audit(raw, &cutover_pod),
                ARK_HOST_OK
            );
            assert_eq!(
                ark_host_dump_parity_audit(raw, path_str.as_ptr(), path_str.len()),
                ARK_HOST_OK
            );
            let parsed = RenderParityAudit::from_file(&out_path).expect("valid audit JSON");
            assert!((parsed.scene_lighting.ue_truth.sun_intensity - 11.4).abs() < 1e-3);
            assert!((parsed.scene_lighting.ue_truth.exposure_ev100 - 0.45).abs() < 1e-3);
            assert!((parsed.scene_lighting.ue_truth.water_level_z - (-14455.2)).abs() < 0.1);
            assert!((parsed.scene_lighting.vulkan_uniforms.sun_intensity - 11.4).abs() < 1e-3);
            assert!((parsed.scene_lighting.vulkan_uniforms.sky_intensity - 1.35).abs() < 1e-3);
            assert!((parsed.scene_lighting.vulkan_uniforms.fog_density - 0.018).abs() < 1e-5);
            assert!((parsed.scene_lighting.vulkan_uniforms.cloud_bottom_km - 1.6).abs() < 1e-3);
            assert!((parsed.scene_lighting.vulkan_uniforms.cloud_height_km - 4.5).abs() < 1e-3);
            assert!((parsed.scene_lighting.vulkan_uniforms.exposure_ev100 - 0.45).abs() < 1e-3);
            assert!((parsed.scene_lighting.vulkan_uniforms.water_level_z - (-14455.2)).abs() < 0.1);
            assert_eq!(parsed.cutover.slate_draws_redirected, 32);
            let lint = lint_audit(&parsed);
            assert!(
                !lint.diagnostics.iter().any(|d| d.code == "E006"),
                "expected 0 E006 lighting drift errors once LiveSceneLightingPod drives LiveFrameParams, got: {:?}",
                lint.diagnostics
            );
            assert!(
                !lint.diagnostics.iter().any(|d| d.code == "E007"),
                "expected 0 E007 Slate errors with DedicatedRgba8Redirect cutover audit, got: {:?}",
                lint.diagnostics
            );
            let _ = std::fs::remove_file(&out_path);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
        }
    }

    #[test]
    fn ase_parity_cabi_roundtrips_materials_textures_landscape_skinning_and_audit() {
        use ark_render_lint::audit::{ChannelStatus, RenderParityAudit, WeightmapSource};

        let mut config = ArkHostConfigC::new(EngineFlavor::AseUe45, 1920, 1080, false);
        config.mode = HOST_LIVE_INGRESS;
        let mut raw = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
            assert_eq!(
                ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
                ARK_HOST_OK
            );

            let mut tex_bytes = Vec::new();
            tex_bytes.extend_from_slice(&[200u8, 150, 100, 255].repeat(4)); // 0..16 albedo
            tex_bytes.extend_from_slice(&[128u8, 128, 255, 255].repeat(4)); // 16..32 normal
            tex_bytes.extend_from_slice(&[255u8, 128, 0, 255].repeat(4)); // 32..48 orm
            tex_bytes.extend_from_slice(&[255u8, 0, 0, 0].repeat(16)); // 48..112 weightmap

            let textures = [
                AseTextureMipPod {
                    texture_ptr: 0x7101,
                    byte_offset: 0,
                    byte_len: 16,
                    size_x: 2,
                    size_y: 2,
                    mip_size_x: 2,
                    mip_size_y: 2,
                    pixel_format: 37,
                    srgb: 1,
                    ..Default::default()
                },
                AseTextureMipPod {
                    texture_ptr: 0x7102,
                    byte_offset: 16,
                    byte_len: 16,
                    size_x: 2,
                    size_y: 2,
                    mip_size_x: 2,
                    mip_size_y: 2,
                    pixel_format: 37,
                    compression_settings: 1,
                    ..Default::default()
                },
                AseTextureMipPod {
                    texture_ptr: 0x7103,
                    byte_offset: 32,
                    byte_len: 16,
                    size_x: 2,
                    size_y: 2,
                    mip_size_x: 2,
                    mip_size_y: 2,
                    pixel_format: 37,
                    compression_settings: 2,
                    ..Default::default()
                },
                AseTextureMipPod {
                    texture_ptr: 0x7104,
                    byte_offset: 48,
                    byte_len: 64,
                    size_x: 4,
                    size_y: 4,
                    mip_size_x: 4,
                    mip_size_y: 4,
                    pixel_format: 37,
                    ..Default::default()
                },
            ];
            let materials = [AseMaterialPbrPod {
                material_ptr: 0x8101,
                albedo_texture_ptr: 0x7101,
                normal_texture_ptr: 0x7102,
                orm_texture_ptr: 0x7103,
                roughness_scalar: 0.42,
                param_flags: ASE_MAT_IS_INSTANCE | ASE_MAT_HAS_ROUGHNESS_SCALAR,
                ..Default::default()
            }];
            let layers = [AseLandscapeLayerPod {
                layer_info_ptr: 0x9101,
                weightmap_texture_ptr: 0x7104,
                debug_color: [0.85, 0.72, 0.30, 1.0],
                texture_index: 0,
                texture_channel: 0,
                ..Default::default()
            }];
            let surfaces = [AseLandscapeSurfacePod {
                component_ptr: 0x9201,
                material_ptr: 0x8101,
                section_base_x: 1,
                section_base_y: 2,
                component_size_quads: 3,
                subsection_size_quads: 3,
                num_subsections: 1,
                layer_offset: 0,
                layer_count: 1,
                weightmap_texture_count: 1,
                weightmap_texture_ptrs: [0x7104, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            }];
            let bones = [AseBoneMatrixPod::IDENTITY; 2];
            let skins = [AseSkeletalSkinningPod {
                component_ptr: 0x9301,
                skeletal_mesh_ptr: 0x9401,
                bone_matrix_offset: 0,
                bone_matrix_count: 2,
                source_kind: ASE_SKEL_BONE_SRC_SPACE_BASES,
                has_inv_bind_matrices: 1,
                visible: 1,
                ..Default::default()
            }];
            let lods = [AseSkeletalLod0Pod {
                skeletal_mesh_ptr: 0x9401,
                ..Default::default()
            }];
            let skel_pods = [SkeletalMeshPod {
                component_ptr: 0x9301,
                skinned_asset_ptr: 0x9401,
                visible: 1,
                ..Default::default()
            }];

            let parity = LiveWorldParitySubmission {
                base: LiveWorldSubmission {
                    abi_version: HOST_ABI_VERSION,
                    _pad: 0,
                    world: WorldSnapshotHeader {
                        world_ptr: 0x1001,
                        scene_ptr: 0x1002,
                        time_seconds: 5.0,
                        ..Default::default()
                    },
                    camera: CameraSnapshot {
                        origin: [0.0; 3],
                        projection: [0.0; 16],
                        view: [0.0; 16],
                    },
                    statics: (&[][..]).into(),
                    ism: (&[][..]).into(),
                    skeletal: skel_pods.as_slice().into(),
                    lights: (&[][..]).into(),
                    landscapes: (&[][..]).into(),
                    exe_base: 0x14000_0000,
                    water_level_z: -140.0,
                    has_water_level: 1,
                    _pad2: 0,
                    scene_lighting: LiveSceneLightingPod::default(),
                },
                parity_magic: ASE_PARITY_MAGIC,
                parity_version: ASE_PARITY_VERSION,
                materials: materials.as_slice().into(),
                textures: textures.as_slice().into(),
                texture_bytes: tex_bytes.as_slice().into(),
                landscape_surfaces: surfaces.as_slice().into(),
                landscape_layers: layers.as_slice().into(),
                skeletal_skins: skins.as_slice().into(),
                skeletal_bones: bones.as_slice().into(),
                skeletal_lods: lods.as_slice().into(),
            };

            assert_eq!(ark_host_submit_ase_parity(raw, &parity), ARK_HOST_OK);
            let mut tel = HostTelemetry::default();
            assert_eq!(ark_host_get_telemetry(raw, &mut tel), ARK_HOST_OK);
            assert_eq!(tel.engine_flavor, EngineFlavor::AseUe45 as u32);
            assert_eq!(tel.frame_index, 1);
            assert_eq!(tel.input_skeletal_instances, 1);

            let out_path = std::env::temp_dir().join("ark_host_ase_parity_cabi_audit.json");
            let path_str = out_path.to_string_lossy().into_owned();
            assert_eq!(
                ark_host_dump_parity_audit(raw, path_str.as_ptr(), path_str.len()),
                ARK_HOST_OK
            );
            let parsed = RenderParityAudit::from_file(&out_path).expect("valid ASE parity audit");
            assert_eq!(parsed.engine_version, "UE 4.5 (ARK ASE)");
            assert_eq!(parsed.materials.len(), 1);
            assert_eq!(parsed.materials[0].albedo_status, ChannelStatus::Mapped);
            assert_eq!(parsed.materials[0].normal_status, ChannelStatus::Mapped);
            assert_eq!(parsed.materials[0].orm_status, ChannelStatus::Mapped);
            assert_eq!(parsed.landscape.len(), 1);
            assert_eq!(
                parsed.landscape[0].weightmap_source,
                WeightmapSource::RealUeWeightmap
            );

            let _ = std::fs::remove_file(&out_path);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
        }
    }

    #[test]
    fn ase_parity_cabi_rejects_null_bad_magic_and_oob_fail_closed() {
        let mut live_cfg = ArkHostConfigC::new(EngineFlavor::AseUe45, 1920, 1080, false);
        live_cfg.mode = HOST_LIVE_INGRESS;
        let standalone_cfg = ArkHostConfigC::new(EngineFlavor::AseUe45, 1280, 720, false);
        let mut live_handle = core::ptr::null_mut();
        let mut standalone_handle = core::ptr::null_mut();

        unsafe {
            assert_eq!(ark_host_create(&live_cfg, &mut live_handle), ARK_HOST_OK);
            assert_eq!(
                ark_host_create(&standalone_cfg, &mut standalone_handle),
                ARK_HOST_OK
            );
            assert_eq!(
                ark_host_toggle_subsystem(live_handle, SubsystemId::Renderer3D as u8, 1),
                ARK_HOST_OK
            );

            // Null pointers rejected
            assert_eq!(
                ark_host_submit_ase_parity(core::ptr::null_mut(), core::ptr::null()),
                ARK_HOST_ERR_NULL_PTR
            );
            assert_eq!(
                ark_host_submit_ase_parity(live_handle, core::ptr::null()),
                ARK_HOST_ERR_NULL_PTR
            );

            let mut parity = LiveWorldParitySubmission {
                base: LiveWorldSubmission {
                    abi_version: HOST_ABI_VERSION,
                    _pad: 0,
                    world: WorldSnapshotHeader {
                        world_ptr: 1,
                        scene_ptr: 2,
                        ..Default::default()
                    },
                    camera: CameraSnapshot {
                        origin: [0.0; 3],
                        projection: [0.0; 16],
                        view: [0.0; 16],
                    },
                    statics: (&[][..]).into(),
                    ism: (&[][..]).into(),
                    skeletal: (&[][..]).into(),
                    lights: (&[][..]).into(),
                    landscapes: (&[][..]).into(),
                    exe_base: 0,
                    water_level_z: 0.0,
                    has_water_level: 0,
                    _pad2: 0,
                    scene_lighting: LiveSceneLightingPod::default(),
                },
                parity_magic: ASE_PARITY_MAGIC,
                parity_version: ASE_PARITY_VERSION,
                materials: (&[][..]).into(),
                textures: (&[][..]).into(),
                texture_bytes: (&[][..]).into(),
                landscape_surfaces: (&[][..]).into(),
                landscape_layers: (&[][..]).into(),
                skeletal_skins: (&[][..]).into(),
                skeletal_bones: (&[][..]).into(),
                skeletal_lods: (&[][..]).into(),
            };

            // Standalone handle rejected
            assert_eq!(
                ark_host_submit_ase_parity(standalone_handle, &parity),
                ARK_HOST_ERR_INVALID_ARG
            );

            // Bad magic / bad version / bad base abi_version rejected with ABI_MISMATCH
            parity.parity_magic = 0xDEAD_BEEF;
            assert_eq!(
                ark_host_submit_ase_parity(live_handle, &parity),
                ARK_HOST_ERR_ABI_MISMATCH
            );
            parity.parity_magic = ASE_PARITY_MAGIC;

            parity.parity_version = 2;
            assert_eq!(
                ark_host_submit_ase_parity(live_handle, &parity),
                ARK_HOST_ERR_ABI_MISMATCH
            );
            parity.parity_version = ASE_PARITY_VERSION;

            parity.base.abi_version = HOST_ABI_VERSION + 1;
            assert_eq!(
                ark_host_submit_ase_parity(live_handle, &parity),
                ARK_HOST_ERR_ABI_MISMATCH
            );
            parity.base.abi_version = HOST_ABI_VERSION;

            // Null slice data with non-zero length rejected
            parity.materials = LiveSlice {
                data: core::ptr::null(),
                len: 1,
            };
            assert_eq!(
                ark_host_submit_ase_parity(live_handle, &parity),
                ARK_HOST_ERR_INVALID_ARG
            );
            parity.materials = (&[][..]).into();

            // OOB texture byte offset/len rejected
            let oob_tex = [AseTextureMipPod {
                texture_ptr: 0x100,
                byte_offset: 0,
                byte_len: 16,
                size_x: 2,
                size_y: 2,
                mip_size_x: 2,
                mip_size_y: 2,
                pixel_format: 37,
                ..Default::default()
            }];
            parity.textures = oob_tex.as_slice().into();
            assert_eq!(
                ark_host_submit_ase_parity(live_handle, &parity),
                ARK_HOST_ERR_INVALID_ARG
            );
            parity.textures = (&[][..]).into();

            // OOB skeletal bone slice rejected
            let oob_skin = [AseSkeletalSkinningPod {
                component_ptr: 0x200,
                bone_matrix_offset: 1,
                bone_matrix_count: 2,
                ..Default::default()
            }];
            parity.skeletal_skins = oob_skin.as_slice().into();
            assert_eq!(
                ark_host_submit_ase_parity(live_handle, &parity),
                ARK_HOST_ERR_INVALID_ARG
            );

            // Confirm no rejected call incremented frame_index
            let mut tel = HostTelemetry::default();
            assert_eq!(ark_host_get_telemetry(live_handle, &mut tel), ARK_HOST_OK);
            assert_eq!(tel.frame_index, 0);

            assert_eq!(ark_host_destroy(standalone_handle), ARK_HOST_OK);
            assert_eq!(ark_host_destroy(live_handle), ARK_HOST_OK);
        }
    }

    #[test]
    fn poisoned_host_mutex_recovers_without_permanent_panic() {
        let mut cfg = ArkHostConfigC::new(EngineFlavor::AseUe45, 1920, 1080, false);
        cfg.mode = HOST_LIVE_INGRESS;
        let mut raw = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_host_create(&cfg, &mut raw), ARK_HOST_OK);
            assert_eq!(
                ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
                ARK_HOST_OK
            );

            // Simulate a transient panic (e.g. wgpu OOM) while holding both locks.
            let h = &*raw;
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _g = h.state.lock().unwrap();
                panic!("simulated transient wgpu OOM");
            }));
            let _ = catch_unwind(AssertUnwindSafe(|| {
                let _p = h.pending_live.lock().unwrap();
                panic!("simulated transient mailbox panic");
            }));
            assert!(h.state.is_poisoned());
            assert!(h.pending_live.is_poisoned());

            // Subsequent C-ABI calls must recover cleanly instead of returning ARK_HOST_ERR_PANIC (-99).
            let cutover = LiveCutoverAuditPod {
                abi_version: HOST_ABI_VERSION,
                slate_rt_mode: ark_ue_bridge::host_abi::CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
                slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
                redirect_hits: 1,
                ..Default::default()
            };
            assert_eq!(ark_host_set_cutover_audit(raw, &cutover), ARK_HOST_OK);

            let cam = CameraSnapshot {
                origin: [1.0, 2.0, 3.0],
                projection: [0.0; 16],
                view: [0.0; 16],
            };
            assert_eq!(ark_host_update_camera(raw, &cam, 2.0), ARK_HOST_OK);

            let mut tel = HostTelemetry::default();
            assert_eq!(ark_host_get_telemetry(raw, &mut tel), ARK_HOST_OK);
            assert_eq!(
                ark_host_render_interop_frame(raw, 0, 0, 0, &mut tel),
                HOST_ERR_PRESENT_UNAVAILABLE
            );
            assert_eq!(ark_host_teardown_interop(raw), ARK_HOST_OK);
            assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
        }
    }
}
