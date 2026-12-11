// host_abi.rs — Shared #[repr(C)] Host API between asa-client-loader (VERSION.dll) and hot-swappable asa_client_payload.dll.

use std::ffi::c_void;
use std::sync::atomic::AtomicUsize;

pub const CLIENT_HOST_ABI_VERSION: u32 = 1;

/// Callback invoked by `asa-client-loader`'s permanent `KERNEL32.dll` IAT thunks into the
/// currently attached client payload's `VirtualUcasEngine`.
/// Return codes: `0` = success (`*out_bytes_read` filled), `1` = EOF, `< 0` = `-win32_error`.
pub type VucasReadAtFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    offset: u64,
    dst: *mut u8,
    len: usize,
    out_bytes_read: *mut usize,
) -> i32;

/// Callback to probe total virtual `.ucas` file size via the active payload's HTTP Range client.
/// Return codes: `0` = success (`*out_size` filled), `< 0` = error.
pub type VucasProbeSizeFn = unsafe extern "C" fn(ctx: *mut c_void, out_size: *mut u64) -> i32;

/// Function signature exported by `asa_client_payload.dll` (`asa_payload_attach` / `asa_client_payload_attach`).
/// `host` may be null in standalone/offline test mode.
pub type ClientPayloadAttachFn = unsafe extern "C" fn(host: *const ClientHostApi) -> i32;

/// Function signature exported by `asa_client_payload.dll` (`asa_payload_detach` / `asa_client_payload_detach`).
pub type ClientPayloadDetachFn = unsafe extern "C" fn() -> i32;

/// Compiler-checked ABI table passed from `asa-client-loader` (`VERSION.dll`) into `asa_payload_attach`.
#[repr(C)]
pub struct ClientHostApi {
    pub abi_version: u32,
    pub generation: u32,
    pub exe_base: usize,
    pub main_tid: u32,
    pub _pad: u32,
    pub log: extern "C" fn(ptr: *const u8, len: usize),
    pub hook_detour: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub hook_detour_rip: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        rip_disp_off: usize,
        rip_insn_end: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,
    pub patch_bytes_once: unsafe extern "C" fn(
        addr: usize,
        expected_ptr: *const u8,
        expected_len: usize,
        repl_ptr: *const u8,
        repl_len: usize,
    ) -> i32,
    pub detach_all: extern "C" fn() -> usize,
    pub set_vucas_reader: unsafe extern "C" fn(
        ctx: *mut c_void,
        read_at: Option<VucasReadAtFn>,
        probe_size: Option<VucasProbeSizeFn>,
    ),
    pub vucas_open_handle_count: extern "C" fn() -> usize,
    pub vucas_hooked_slots: extern "C" fn() -> usize,
}

// =============================================================================
// Dynamic `ark_renderer_host.dll` C-ABI v3 contract & compile-time layout proofs
// =============================================================================

pub use ark_ue_bridge::host_abi::{
    CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK, CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
    CUTOVER_SLATE_MODE_MISSING, HOST_ABI_VERSION as RENDERER_HOST_ABI_VERSION, LiveCutoverAuditPod,
    LiveSceneLightingPod, LiveWorldSubmission,
};

/// C-ABI interop descriptor matching `ark_renderer_host::cabi::ArkHostInteropDescC`.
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
    pub slate_blend_mode: u32,
    pub timeline_fence_handle: u64,
    pub timeline_initial_value: u64,
    pub backbuffer_handles: [u64; 4],
}

// Compile-time ABI-3 byte-layout invariants matching `crates/ark-ue-bridge/src/host_abi.rs`
// and `crates/ark-renderer-host/src/cabi.rs` (`ArkWorldSubmissionC` / `LiveWorldSubmission`).
const _: () = {
    assert!(RENDERER_HOST_ABI_VERSION == 3);

    assert!(core::mem::size_of::<LiveSceneLightingPod>() == 192);
    assert!(core::mem::align_of::<LiveSceneLightingPod>() == 4);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, present_flags) == 0);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, sun_dir) == 8);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, sun_intensity) == 20);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, sun_color) == 24);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, sky_intensity) == 40);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, sky_color) == 44);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, sky_lower_hemisphere_color) == 56);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, fog_density) == 104);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, fog_height_falloff) == 108);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, fog_start_distance) == 116);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, fog_color) == 120);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, cloud_bottom_km) == 136);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, cloud_height_km) == 140);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, exposure_ev100) == 152);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, water_level_z) == 168);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, bloom_intensity) == 172);

    assert!(core::mem::size_of::<LiveCutoverAuditPod>() == 160);
    assert!(core::mem::align_of::<LiveCutoverAuditPod>() == 4);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, abi_version) == 0);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, slate_rt_mode) == 4);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, slate_dxgi_format) == 8);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, redirect_hits) == 12);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, interop_errors) == 16);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, fallback_reason_len) == 20);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, fallback_reason_utf8) == 24);

    assert!(core::mem::size_of::<ArkHostInteropDescC>() == 104);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, magic) == 0);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, abi_version) == 4);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, d3d_adapter_luid) == 8);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, slate_handle) == 40);
    assert!(core::mem::offset_of!(ArkHostInteropDescC, backbuffer_handles) == 72);

    #[cfg(target_pointer_width = "64")]
    {
        assert!(core::mem::size_of::<LiveWorldSubmission>() == 648);
        assert!(core::mem::offset_of!(LiveWorldSubmission, abi_version) == 0);
        assert!(core::mem::offset_of!(LiveWorldSubmission, world) == 8);
        assert!(core::mem::offset_of!(LiveWorldSubmission, camera) == 72);
        assert!(core::mem::offset_of!(LiveWorldSubmission, statics) == 352);
        assert!(core::mem::offset_of!(LiveWorldSubmission, ism) == 368);
        assert!(core::mem::offset_of!(LiveWorldSubmission, skeletal) == 384);
        assert!(core::mem::offset_of!(LiveWorldSubmission, lights) == 400);
        assert!(core::mem::offset_of!(LiveWorldSubmission, landscapes) == 416);
        assert!(core::mem::offset_of!(LiveWorldSubmission, exe_base) == 432);
        assert!(core::mem::offset_of!(LiveWorldSubmission, water_level_z) == 440);
        assert!(core::mem::offset_of!(LiveWorldSubmission, has_water_level) == 448);
        assert!(core::mem::offset_of!(LiveWorldSubmission, scene_lighting) == 456);
    }
};

/// Number of per-pass GPU timestamp slots exposed by `ark_host_last_pass_gpu_ms`.
pub const PASS_GPU_MS_COUNT: usize = 6;

/// Labels for the 6 `pass_gpu_ms` slots in host order: slot 2 sums sky+clouds, slot 4
/// (lighting/AO, fused into Pass 2) stays `0.0`.
pub const PASS_GPU_MS_LABELS: [&str; PASS_GPU_MS_COUNT] =
    ["shadow", "opaque", "sky_clouds", "water", "lighting", "post_slate"];

/// Additive C-ABI getter exported by `ark_renderer_host.dll` (`ark_host_last_pass_gpu_ms`):
/// writes 6 pass GPU times in ms (`PASS_GPU_LABELS` order) into caller storage.
/// Optional at load time so older ABI-3 hosts without the export keep working.
pub type ArkHostLastPassGpuMsFn =
    unsafe extern "C" fn(handle: *mut c_void, out_pass_gpu_ms: *mut f32) -> i32;

/// Sanitizes raw pass GPU ms: non-finite or negative samples become `0.0` so telemetry
/// JSON never emits `NaN`/`Infinity`/negative durations.
#[must_use]
pub fn sanitize_pass_gpu_ms(values: [f32; PASS_GPU_MS_COUNT]) -> [f32; PASS_GPU_MS_COUNT] {
    let mut out = [0.0f32; PASS_GPU_MS_COUNT];
    for (dst, src) in out.iter_mut().zip(values.iter()) {
        *dst = if src.is_finite() && *src > 0.0 { *src } else { 0.0 };
    }
    out
}

/// Serializes `pass_gpu_ms` as the named object `asa-render/tools/frame-profiler.ts`
/// consumes (`findPassGpuMs` requires an object, not an array): `shadow_ms`, `opaque_ms`,
/// `sky_clouds_ms` (+ `sky_ms` alias for the profiler's Pass-3 slot, same combined value),
/// `water_ms`, `lighting_ms`, `post_slate_ms`.
#[must_use]
pub fn pass_gpu_ms_json(values: [f32; PASS_GPU_MS_COUNT]) -> String {
    let v = sanitize_pass_gpu_ms(values);
    format!(
        r#"{{"shadow_ms":{:.3},"opaque_ms":{:.3},"sky_clouds_ms":{:.3},"sky_ms":{:.3},"water_ms":{:.3},"lighting_ms":{:.3},"post_slate_ms":{:.3}}}"#,
        v[0], v[1], v[2], v[2], v[3], v[4], v[5]
    )
}

/// Serializes the 6 pass GPU times as a plain JSON array in host slot order.
#[must_use]
pub fn pass_gpu_ms_array_json(values: [f32; PASS_GPU_MS_COUNT]) -> String {
    let v = sanitize_pass_gpu_ms(values);
    format!(
        "[{:.3},{:.3},{:.3},{:.3},{:.3},{:.3}]",
        v[0], v[1], v[2], v[3], v[4], v[5]
    )
}

/// Returns the non-empty `ARK_PARITY_AUDIT_OUT` path when live parity auditing is enabled.
#[inline]
pub fn parity_audit_out_path() -> Option<String> {
    std::env::var("ARK_PARITY_AUDIT_OUT")
        .ok()
        .filter(|s| !s.is_empty())
}

/// Builds a wire-ready ABI-3 [`LiveCutoverAuditPod`] from live `cutover.rs` telemetry.
pub fn build_cutover_audit_pod(
    slate_rt_mode: u32,
    slate_dxgi_format: u32,
    redirect_hits: u64,
    interop_errors: u32,
    fallback_reason: Option<&str>,
) -> LiveCutoverAuditPod {
    let mut pod = LiveCutoverAuditPod {
        abi_version: RENDERER_HOST_ABI_VERSION,
        slate_rt_mode,
        slate_dxgi_format,
        redirect_hits: redirect_hits.min(u64::from(u32::MAX)) as u32,
        interop_errors,
        ..Default::default()
    };
    pod.set_fallback_reason(fallback_reason);
    pod
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_host_abi_v3_layout_and_cutover_audit_pod_roundtrip() {
        assert_eq!(RENDERER_HOST_ABI_VERSION, 3);
        assert_eq!(core::mem::size_of::<LiveSceneLightingPod>(), 192);
        assert_eq!(core::mem::size_of::<LiveCutoverAuditPod>(), 160);
        assert_eq!(core::mem::size_of::<ArkHostInteropDescC>(), 104);

        let ok_pod = build_cutover_audit_pod(
            CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
            28, // DXGI_FORMAT_R8G8B8A8_UNORM
            128,
            0,
            None,
        );
        assert_eq!(ok_pod.abi_version, 3);
        assert_eq!(ok_pod.slate_rt_mode, CUTOVER_SLATE_MODE_DEDICATED_RGBA8);
        assert_eq!(ok_pod.slate_dxgi_format, 28);
        assert_eq!(ok_pod.redirect_hits, 128);
        assert_eq!(ok_pod.interop_errors, 0);
        assert_eq!(ok_pod.fallback_reason(), None);

        let long_reason = "fallback: ".to_string() + &"x".repeat(200);
        let fb_pod = build_cutover_audit_pod(
            CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK,
            24, // DXGI_FORMAT_R10G10B10A2_UNORM
            0,
            2,
            Some(&long_reason),
        );
        assert_eq!(fb_pod.slate_rt_mode, CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK);
        assert_eq!(fb_pod.interop_errors, 2);
        let stored = fb_pod.fallback_reason().expect("fallback reason stored");
        assert_eq!(stored.len(), 128);
        assert!(stored.starts_with("fallback: "));
    }

    #[test]
    fn pass_gpu_ms_json_matches_frame_profiler_named_fields() {
        let values = [0.401, 1.202, 2.503, 0.104, 0.0, 0.306];
        let json = pass_gpu_ms_json(values);
        for expected in [
            r#""shadow_ms":0.401"#,
            r#""opaque_ms":1.202"#,
            r#""sky_clouds_ms":2.503"#,
            r#""sky_ms":2.503"#,
            r#""water_ms":0.104"#,
            r#""lighting_ms":0.000"#,
            r#""post_slate_ms":0.306"#,
        ] {
            assert!(json.contains(expected), "missing {expected} in {json}");
        }
        assert_eq!(
            pass_gpu_ms_array_json(values),
            "[0.401,1.202,2.503,0.104,0.000,0.306]"
        );
        assert_eq!(PASS_GPU_MS_LABELS[2], "sky_clouds");
    }

    #[test]
    fn pass_gpu_ms_json_sanitizes_non_finite_and_negative() {
        let dirty = [f32::NAN, f32::INFINITY, -1.5, 0.25, f32::NEG_INFINITY, 2.0];
        assert_eq!(sanitize_pass_gpu_ms(dirty), [0.0, 0.0, 0.0, 0.25, 0.0, 2.0]);
        let json = pass_gpu_ms_json(dirty);
        assert!(!json.contains("NaN") && !json.contains("inf"), "{json}");
        assert!(json.contains(r#""water_ms":0.250"#), "{json}");
    }
}
