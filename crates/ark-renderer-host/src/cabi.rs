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

use ark_ue_bridge::{
    LightPod, SkeletalMeshPod, StaticMeshInstancePod, SubsystemId, WorldSnapshotHeader,
};
use ark_vk_renderer::scene_abi::{
    EngineFlavor, PipelineBucket, SceneFrameHeader, SlateCompositeDesc,
};

use crate::pipeline::{HostConfig, HostError, HostTelemetry, RendererHost, WorldSubmission};
use crate::{HOST_ABI_MAGIC, HOST_ABI_VERSION};

/// Status codes returned across the C-ABI boundary (`0` = success, `< 0` = error).
pub const ARK_HOST_OK: i32 = 0;
pub const ARK_HOST_ERR_NULL_PTR: i32 = -1;
pub const ARK_HOST_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_HOST_ERR_INVALID_ARG: i32 = -3;
pub const ARK_HOST_ERR_GPU_INIT: i32 = -4;
pub const ARK_HOST_ERR_GPU_RENDER: i32 = -5;
pub const ARK_HOST_ERR_PANIC: i32 = -99;

/// Opaque host handle owned across the C-ABI boundary.
#[repr(C)]
pub struct ArkHostHandle {
    _private: [u8; 0],
}

/// C-ABI startup configuration passed to [`ark_host_create`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkHostConfigC {
    pub magic: u32,
    pub abi_version: u32,
    /// `1` = `EngineFlavor::AsaUe58` (ASA UE 5.8.3), `2` = `EngineFlavor::AseUe45` (ASE UE 4.5).
    pub engine_flavor: u32,
    pub width: u32,
    pub height: u32,
    pub max_static_instances: u32,
    pub max_skeletal_instances: u32,
    pub bones_per_skeleton: u32,
    pub max_lights: u32,
    /// `1` = enable real Vulkan/DX12 headless GPU backend, `0` = CPU-only mode.
    pub enable_gpu: u32,
    /// Initial Exact-Parity Layer-4 subsystem bitmask (`0` uses default active mask).
    pub initial_subsystem_mask: u32,
    pub _reserved: u32,
}

impl ArkHostConfigC {
    /// Constructs a valid default C-ABI config for the given engine flavor and resolution.
    pub fn new(engine_flavor: EngineFlavor, width: u32, height: u32, enable_gpu: bool) -> Self {
        let def = HostConfig::default();
        Self {
            magic: HOST_ABI_MAGIC,
            abi_version: HOST_ABI_VERSION,
            engine_flavor: engine_flavor as u32,
            width,
            height,
            max_static_instances: def.max_static_instances as u32,
            max_skeletal_instances: def.max_skeletal_instances as u32,
            bones_per_skeleton: def.bones_per_skeleton as u32,
            max_lights: def.max_lights as u32,
            enable_gpu: u32::from(enable_gpu),
            initial_subsystem_mask: def.initial_subsystem_mask,
            _reserved: 0,
        }
    }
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
                let boxed = Box::new(host);
                *out_handle = Box::into_raw(boxed) as *mut ArkHostHandle;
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

        let static_material_handles =
            if w.static_material_handles.is_null() || w.static_instance_count == 0 {
                &[][..]
            } else {
                core::slice::from_raw_parts(
                    w.static_material_handles,
                    w.static_instance_count as usize,
                )
            };

        let static_half_extents =
            if w.static_half_extents.is_null() || w.static_instance_count == 0 {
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

        let host = &mut *(handle as *mut RendererHost);
        match host.prepare_frame_cpu(&sub) {
            Ok(_) => ARK_HOST_OK,
            Err(e) => map_host_error(e),
        }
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
        let host = &mut *(handle as *mut RendererHost);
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
        let host = &mut *(handle as *mut RendererHost);
        host.toggle_subsystem(id, enabled != 0);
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
        let host = &*(handle as *const RendererHost);
        *out_telemetry = host.telemetry();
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
        let host = Box::from_raw(handle as *mut RendererHost);
        host.shutdown();
        ARK_HOST_OK
    }))
    .unwrap_or(ARK_HOST_ERR_PANIC)
}
