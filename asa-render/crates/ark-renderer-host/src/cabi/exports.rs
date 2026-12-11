//! `#[no_mangle] pub extern "C"` surface for `ark_renderer_host.dll` (panic-safe FFI boundaries).

use super::*;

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
pub unsafe extern "C" fn ark_host_create(config: *const ArkHostConfigC, out_handle: *mut *mut ArkHostHandle) -> i32 {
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
            if cfg.enable_gpu != 0 && (!(1..=8192).contains(&cfg.width) || !(1..=8192).contains(&cfg.height)) {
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
pub unsafe extern "C" fn ark_host_submit_world(handle: *mut ArkHostHandle, world: *const ArkWorldSubmissionC) -> i32 {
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

        let static_mesh_handles = if w.static_mesh_handles.is_null() || w.static_instance_count == 0 {
            &[][..]
        } else {
            core::slice::from_raw_parts(w.static_mesh_handles, w.static_instance_count as usize)
        };

        let static_material_handles = if w.static_material_handles.is_null() || w.static_instance_count == 0 {
            &[][..]
        } else {
            core::slice::from_raw_parts(w.static_material_handles, w.static_instance_count as usize)
        };

        let static_half_extents = if w.static_half_extents.is_null() || w.static_instance_count == 0 {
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

        let skeletal_material_handles = if w.skeletal_material_handles.is_null() || w.skeletal_instance_count == 0 {
            &[][..]
        } else {
            core::slice::from_raw_parts(w.skeletal_material_handles, w.skeletal_instance_count as usize)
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
            Some(core::slice::from_raw_parts(w.slate_rgba, w.slate_rgba_len as usize))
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
pub unsafe extern "C" fn ark_host_render_frame(handle: *mut ArkHostHandle, out_telemetry: *mut HostTelemetry) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ARK_HOST_ERR_NULL_PTR;
        }
        let h = &*handle;
        let mut guard = lock_recover(&h.state);
        let host = match &mut *guard {
            HostState::Live(live) => {
                drain_pending_live(&h.pending_live, live);
                let rc = if live.telemetry.active_subsystem_mask & SubsystemId::Renderer3D.bit() == 0 {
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
pub unsafe extern "C" fn ark_host_toggle_subsystem(handle: *mut ArkHostHandle, subsystem_id: u8, enabled: u8) -> i32 {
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
pub unsafe extern "C" fn ark_host_last_pass_gpu_ms(handle: *const ArkHostHandle, out_pass_gpu_ms: *mut f32) -> i32 {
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
        match boxed.state.into_inner().unwrap_or_else(|e| e.into_inner()) {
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
pub unsafe extern "C" fn ark_host_query_vk_luid(handle: *mut ArkHostHandle, out_luid: *mut u64) -> i32 {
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
