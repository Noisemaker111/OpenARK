//! Wire types shared by the ASA client and the dynamically linked renderer host.

use crate::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, SkeletalMeshPod,
    StaticMeshInstancePod, WorldSnapshotHeader,
};

pub const HOST_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKH");
pub const HOST_ABI_VERSION: u32 = 3;
pub const HOST_LIVE_INGRESS: u32 = 1;
pub const HOST_ERR_PRESENT_UNAVAILABLE: i32 = -6;
pub const ASA_ENGINE_FLAVOR: u32 = 1;

/// Bitflags in [`LiveSceneLightingPod::present_flags`] indicating which live UE 5.8.3
/// world lighting/atmosphere/cloud/fog/post-process components were observed in `UWorld`.
pub const SCENE_LIGHTING_HAS_SUN: u32 = 1 << 0;
pub const SCENE_LIGHTING_HAS_SKY_LIGHT: u32 = 1 << 1;
pub const SCENE_LIGHTING_HAS_SKY_ATMOSPHERE: u32 = 1 << 2;
pub const SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD: u32 = 1 << 3;
pub const SCENE_LIGHTING_HAS_HEIGHT_FOG: u32 = 1 << 4;
pub const SCENE_LIGHTING_HAS_POST_PROCESS: u32 = 1 << 5;
pub const SCENE_LIGHTING_HAS_WATER_LEVEL: u32 = 1 << 6;
pub const SCENE_LIGHTING_HAS_FOG_ORIGIN_Z: u32 = 1 << 7;

/// Live Slate cutover mode reported from `asa-client-prof/src/cutover.rs` to `ark-renderer-host`.
pub const CUTOVER_SLATE_MODE_MISSING: u32 = 0;
pub const CUTOVER_SLATE_MODE_DEDICATED_RGBA8: u32 = 1;
pub const CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK: u32 = 2;

/// C-ABI live Slate cutover telemetry pushed from `asa-client-prof` into `ark-renderer-host`
/// so `RenderParityAudit::cutover` records real D3D12 `OMSetRenderTargets` redirect state,
/// hit counts, and fail-closed fallback reasons (never guessed from DXGI format alone).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveCutoverAuditPod {
    pub abi_version: u32,
    /// One of `CUTOVER_SLATE_MODE_*` (`0` = Missing, `1` = DedicatedRgba8Redirect, `2` = BackbufferCopyFallback).
    pub slate_rt_mode: u32,
    /// Active Slate surface `DXGI_FORMAT` (`28` = `R8G8B8A8_UNORM`, `24` = `R10G10B10A2_UNORM`, `0` = unknown).
    pub slate_dxgi_format: u32,
    /// Cumulative `OMSetRenderTargets` redirect hit count observed by `cutover.rs`.
    pub redirect_hits: u32,
    /// Cumulative client-side interop/cutover error count.
    pub interop_errors: u32,
    /// Byte length of valid UTF-8 in `fallback_reason_utf8` (`0` = no fallback / `None`).
    pub fallback_reason_len: u32,
    /// Optional UTF-8 fallback reason message (truncated cleanly at 128 bytes).
    pub fallback_reason_utf8: [u8; 128],
    /// Explicit padding to keep struct size 16-byte aligned (160 bytes).
    pub _pad: [u32; 2],
}

impl Default for LiveCutoverAuditPod {
    fn default() -> Self {
        Self {
            abi_version: HOST_ABI_VERSION,
            slate_rt_mode: CUTOVER_SLATE_MODE_MISSING,
            slate_dxgi_format: 0,
            redirect_hits: 0,
            interop_errors: 0,
            fallback_reason_len: 0,
            fallback_reason_utf8: [0u8; 128],
            _pad: [0; 2],
        }
    }
}

impl LiveCutoverAuditPod {
    /// Stores an optional UTF-8 fallback reason, truncating cleanly on a UTF-8 char boundary.
    pub fn set_fallback_reason(&mut self, reason: Option<&str>) {
        self.fallback_reason_utf8 = [0u8; 128];
        match reason {
            Some(s) if !s.is_empty() => {
                let mut end = s.len().min(self.fallback_reason_utf8.len());
                while end > 0 && !s.is_char_boundary(end) {
                    end -= 1;
                }
                self.fallback_reason_utf8[..end].copy_from_slice(&s.as_bytes()[..end]);
                self.fallback_reason_len = end as u32;
            }
            _ => {
                self.fallback_reason_len = 0;
            }
        }
    }

    /// Reads the UTF-8 fallback reason if present and non-empty.
    #[inline]
    pub fn fallback_reason(&self) -> Option<&str> {
        let len = (self.fallback_reason_len as usize).min(self.fallback_reason_utf8.len());
        if len == 0 {
            return None;
        }
        core::str::from_utf8(&self.fallback_reason_utf8[..len])
            .ok()
            .filter(|s| !s.is_empty())
    }
}

/// Live UE 5.8.3 (`ArkAscended.exe`, `ARK 98.15`, `TS=0x8B49AECB`) scene ground truth
/// extracted directly from `UDirectionalLightComponent`, `USkyLightComponent`,
/// `USkyAtmosphereComponent`, `UVolumetricCloudComponent`, `UExponentialHeightFogComponent`,
/// `APostProcessVolume`, and `UWaterMeshComponent` using SDK-verified offsets.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveSceneLightingPod {
    /// Bitmask of `SCENE_LIGHTING_HAS_*` flags denoting live-extracted UE5 components.
    pub present_flags: u32,
    /// `UDirectionalLightComponent::AtmosphereSunLightIndex` (`0` = primary sun, `1` = moon).
    pub sun_atmosphere_index: i32,
    /// Unit vector pointing toward the active UE5 directional sun (`-ComponentToWorld.XAxis`).
    pub sun_dir: [f32; 3],
    /// Effective directional sun intensity (`Intensity * FinalIntensityScale` / `IntensityScale`).
    pub sun_intensity: f32,
    /// Linear RGB sun color (Kelvin-tinted when `bUseTemperature` is active).
    pub sun_color: [f32; 3],
    /// `UDirectionalLightComponent::LightSourceAngle` (client `+0x0498`, degrees).
    pub sun_source_angle_deg: f32,

    /// `USkyLightComponent` effective intensity (`Intensity * FinalIntensityScale`).
    pub sky_intensity: f32,
    /// `USkyLightComponent` linear RGB sky tint color.
    pub sky_color: [f32; 3],
    /// `USkyLightComponent::LowerHemisphereColor` (`+0x0330`, linear RGB).
    pub sky_lower_hemisphere_color: [f32; 3],
    /// `USkyAtmosphereComponent::BottomRadius` (`+0x029C`, planet radius in km).
    pub atmosphere_bottom_radius_km: f32,
    /// `USkyAtmosphereComponent::AtmosphereHeight` (`+0x02A4`, km).
    pub atmosphere_height_km: f32,
    /// `USkyAtmosphereComponent::RayleighScatteringScale` (`+0x02B0`).
    pub rayleigh_scattering_scale: f32,
    /// `USkyAtmosphereComponent::MieScatteringScale` (`+0x02D0`).
    pub mie_scattering_scale: f32,
    /// `USkyAtmosphereComponent::MieAnisotropy` (`+0x0308`, `g in [-1, 1]`).
    pub mie_anisotropy: f32,
    /// `USkyAtmosphereComponent::SkyLuminanceFactor` (`+0x0330`, linear RGB).
    pub sky_luminance_factor: [f32; 3],
    /// `USkyAtmosphereComponent::AerialPespectiveViewDistanceScale` (`+0x0350`).
    pub aerial_perspective_scale: f32,

    /// `UExponentialHeightFogComponent::FogDensity` (`+0x029C`).
    pub fog_density: f32,
    /// `UExponentialHeightFogComponent::FogHeightFalloff` (`+0x02A0`).
    pub fog_height_falloff: f32,
    /// `UExponentialHeightFogComponent::FogMaxOpacity` (`+0x0334`).
    pub fog_max_opacity: f32,
    /// `UExponentialHeightFogComponent::StartDistance` (`+0x0338`, cm).
    pub fog_start_distance: f32,
    /// `UExponentialHeightFogComponent` inscattering linear RGB color.
    pub fog_color: [f32; 3],
    /// `UExponentialHeightFogComponent::bEnableVolumetricFog` (`+0x0344`, `0 | 1`).
    pub volumetric_fog_enabled: u32,

    /// `UVolumetricCloudComponent::LayerBottomAltitude` (`+0x0298`, km).
    pub cloud_bottom_km: f32,
    /// `UVolumetricCloudComponent::LayerHeight` (`+0x029C`, km).
    pub cloud_height_km: f32,
    /// `UVolumetricCloudComponent::TracingMaxDistance` (`+0x02AC`, km).
    pub cloud_tracing_max_dist_km: f32,
    /// `UVolumetricCloudComponent::PlanetRadius` (`+0x02B0`, km).
    pub cloud_planet_radius_km: f32,

    /// Effective EV100 exposure bias (`Settings.AutoExposureBias + GlobalExposureCompensationOffset`).
    pub exposure_ev100: f32,
    /// `FPostProcessSettings::AutoExposureMinBrightness` (`+0x04E8`).
    pub exposure_min_brightness: f32,
    /// `FPostProcessSettings::AutoExposureMaxBrightness` (`+0x04EC`).
    pub exposure_max_brightness: f32,
    /// Highest-priority unbound/enabled `APostProcessVolume::Priority` (`+0x1690`).
    pub post_process_priority: f32,

    /// World-space water surface elevation in cm (`UWaterMeshComponent` / `APostProcessVolume`).
    pub water_level_z: f32,
    /// `FPostProcessSettings::BloomIntensity` (`+0x0308`).
    pub bloom_intensity: f32,
    /// `FPostProcessSettings::FilmSlope` (`+0x02DC`).
    pub film_slope: f32,
    /// `UExponentialHeightFogComponent::ComponentToWorld.Translation.Z` in cm (height-fog reference Z).
    pub fog_origin_z_cm: f32,
    /// Explicit alignment padding to keep struct size 16-byte aligned (192 bytes).
    pub _pad: [u32; 2],
}

impl LiveSceneLightingPod {
    #[inline]
    pub const fn has_flag(&self, flag: u32) -> bool {
        (self.present_flags & flag) != 0
    }

    /// Converts live extracted UE 5.8.3 scene lighting/atmosphere/cloud/fog/exposure truth into
    /// `ark-render-lint`'s [`ark_render_lint::audit::LightingState`] contract.
    #[inline]
    pub fn to_audit_lighting_state(&self) -> ark_render_lint::audit::LightingState {
        ark_render_lint::audit::LightingState {
            sun_dir: self.sun_dir,
            sun_intensity: self.sun_intensity,
            sun_color: self.sun_color,
            sky_intensity: self.sky_intensity,
            fog_density: self.fog_density,
            fog_height_falloff: self.fog_height_falloff,
            cloud_bottom_km: self.cloud_bottom_km,
            cloud_height_km: self.cloud_height_km,
            exposure_ev100: self.exposure_ev100,
            water_level_z: self.water_level_z,
        }
    }
}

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
    pub scene_lighting: LiveSceneLightingPod,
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

// Compile-time ABI-3 wire-layout invariants shared between `asa-client-prof` and `ark-renderer-host`.
const _: () = {
    assert!(HOST_ABI_VERSION == 3);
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
    assert!(core::mem::offset_of!(LiveSceneLightingPod, film_slope) == 176);
    assert!(core::mem::offset_of!(LiveSceneLightingPod, fog_origin_z_cm) == 180);

    assert!(core::mem::size_of::<LiveCutoverAuditPod>() == 160);
    assert!(core::mem::align_of::<LiveCutoverAuditPod>() == 4);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, abi_version) == 0);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, slate_rt_mode) == 4);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, slate_dxgi_format) == 8);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, redirect_hits) == 12);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, interop_errors) == 16);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, fallback_reason_len) == 20);
    assert!(core::mem::offset_of!(LiveCutoverAuditPod, fallback_reason_utf8) == 24);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_scene_lighting_pod_layout_and_audit_conversion() {
        assert_eq!(HOST_ABI_VERSION, 3);
        assert_eq!(core::mem::size_of::<LiveSceneLightingPod>(), 192);
        assert_eq!(core::mem::align_of::<LiveSceneLightingPod>(), 4);
        assert_eq!(core::mem::size_of::<LiveSceneLightingPod>() % 16, 0);

        let pod = LiveSceneLightingPod {
            present_flags: SCENE_LIGHTING_HAS_SUN
                | SCENE_LIGHTING_HAS_SKY_LIGHT
                | SCENE_LIGHTING_HAS_SKY_ATMOSPHERE
                | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
                | SCENE_LIGHTING_HAS_HEIGHT_FOG
                | SCENE_LIGHTING_HAS_POST_PROCESS
                | SCENE_LIGHTING_HAS_WATER_LEVEL,
            sun_dir: [0.412, -0.585, 0.699],
            sun_intensity: 11.4,
            sun_color: [1.0, 0.94, 0.84],
            sky_intensity: 1.35,
            sky_color: [0.68, 0.82, 1.0],
            fog_density: 0.018,
            fog_height_falloff: 0.22,
            fog_color: [0.52, 0.68, 0.82],
            cloud_bottom_km: 1.6,
            cloud_height_km: 4.5,
            exposure_ev100: 0.45,
            water_level_z: -14455.2,
            ..Default::default()
        };
        assert!(pod.has_flag(SCENE_LIGHTING_HAS_SUN));
        assert!(pod.has_flag(SCENE_LIGHTING_HAS_POST_PROCESS));
        let audit = pod.to_audit_lighting_state();
        assert_eq!(audit.sun_dir, pod.sun_dir);
        assert_eq!(audit.sun_intensity, pod.sun_intensity);
        assert_eq!(audit.sun_color, pod.sun_color);
        assert_eq!(audit.sky_intensity, pod.sky_intensity);
        assert_eq!(audit.fog_density, pod.fog_density);
        assert_eq!(audit.fog_height_falloff, pod.fog_height_falloff);
        assert_eq!(audit.cloud_bottom_km, pod.cloud_bottom_km);
        assert_eq!(audit.cloud_height_km, pod.cloud_height_km);
        assert_eq!(audit.exposure_ev100, pod.exposure_ev100);
        assert_eq!(audit.water_level_z, pod.water_level_z);
    }
}
