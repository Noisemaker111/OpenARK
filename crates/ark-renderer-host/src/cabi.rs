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

pub use ark_ue_bridge::host_abi::ArkHostConfigC;
use ark_ue_bridge::host_abi::{
    LiveSlice, LiveWorldSubmission, HOST_ERR_PRESENT_UNAVAILABLE, HOST_LIVE_INGRESS,
};
use ark_ue_bridge::{
    LightPod, SkeletalMeshPod, StaticMeshInstancePod, SubsystemId, WorldSnapshotHeader,
};
use ark_vk_renderer::scene_abi::{
    EngineFlavor, PipelineBucket, SceneFrameHeader, SlateCompositeDesc,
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
pub const ARK_HOST_ERR_PANIC: i32 = -99;

/// Opaque host handle owned across the C-ABI boundary.
#[repr(C)]
pub struct ArkHostHandle {
    state: HostState,
}

enum HostState {
    Standalone(Box<RendererHost>),
    Live(Box<LiveState>),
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

unsafe fn submit_live(live: &mut LiveState, world: &LiveWorldSubmission) -> i32 {
    if world.abi_version != HOST_ABI_VERSION {
        return ARK_HOST_ERR_ABI_MISMATCH;
    }
    if live.telemetry.active_subsystem_mask & SubsystemId::Renderer3D.bit() == 0 {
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
    live.telemetry.frame_index += 1;
    live.telemetry.input_static_instances = statics.len() as u32;
    live.telemetry.input_ism_batches = ism.len() as u32;
    live.telemetry.input_ism_instances = instance_count;
    live.telemetry.input_skeletal_instances = skeletal.len() as u32;
    live.telemetry.active_lights = lights.len() as u32;
    live.telemetry.landscape_components = landscapes.len() as u32;
    if live.gpu_requested {
        if live.world_ptr != 0 && live.world_ptr != world.world.world_ptr {
            live.evict_world_caches();
        }
        live.world_ptr = world.world.world_ptr;
        live.exe_base = world.exe_base;
        live.time_seconds = world.world.time_seconds;
        live.water_level_z = world.water_level_z;
        live.has_water_level = world.has_water_level != 0;
        live.camera = Some(world.camera);
        live.statics.clear();
        live.statics.extend_from_slice(statics);
        live.ism.clear();
        live.ism.extend_from_slice(ism);
        live.skeletal.clear();
        live.skeletal.extend_from_slice(skeletal);
        live.lights.clear();
        live.lights.extend_from_slice(lights);
        live.landscapes.clear();
        live.landscapes.extend_from_slice(landscapes);
    }
    live.telemetry.cpu_prep_total_us = start.elapsed().as_secs_f64() * 1e6;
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
            if flavor != EngineFlavor::AsaUe58 {
                return HOST_ERR_PRESENT_UNAVAILABLE;
            }
            if cfg.enable_gpu != 0
                && (!(1..=8192).contains(&cfg.width) || !(1..=8192).contains(&cfg.height))
            {
                return ARK_HOST_ERR_INVALID_ARG;
            }
            *out_handle = Box::into_raw(Box::new(ArkHostHandle {
                state: HostState::Live(Box::new(LiveState::new(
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
                ))),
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
                    state: HostState::Standalone(Box::new(host)),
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
        let host = match &mut (*handle).state {
            HostState::Live(live) => {
                return submit_live(live, &*world.cast::<LiveWorldSubmission>())
            }
            HostState::Standalone(host) => host,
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
        let host = match &mut (*handle).state {
            HostState::Live(live) => {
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
        match &mut (*handle).state {
            HostState::Live(live) => {
                if enabled != 0 {
                    live.telemetry.active_subsystem_mask |= id.bit();
                } else {
                    live.telemetry.active_subsystem_mask &= !id.bit();
                    if id == SubsystemId::Renderer3D {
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
        *out_telemetry = match &(*handle).state {
            HostState::Live(live) => live.telemetry,
            HostState::Standalone(host) => host.telemetry(),
        };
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
        if let HostState::Standalone(host) = Box::from_raw(handle).state {
            host.shutdown();
        }
        ARK_HOST_OK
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
}
