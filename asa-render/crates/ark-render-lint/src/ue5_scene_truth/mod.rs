//! Verified UE 5.8.3 (`ArkAscended.exe`, ARK `98.15`, `TS=0x8B49AECB`, `exe_size=0x0EE81000`)
//! live scene ground-truth offsets extracted from `target/asatool-index/sdk-client.json`
//! (`11,743` UClasses, `9,167` UScriptStructs, `155,482` FProperties).
//!
//! Every reflected constant below is backed by `ALL_CLASS_LAYOUTS` and `ALL_REFLECTED_FIELDS`
//! and verified offline against `sdk-client.json` via `verify_against_sdk_file` and
//! `ark-render-lint verify-offsets`.
//!
//! Key client-vs-server shift caught by reflection verification:
//! - `UDirectionalLightComponent::LightSourceAngle` is `+0x0498` in `ArkAscended.exe`
//!   (`+0x20` shifted from server `+0x0478`, which is `CascadeDistributionExponent` on client!).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Verified Unreal Engine version for `ArkAscended.exe` (`ARK 98.15`).
pub const UE_VERSION: &str = "5.8.3";
/// PE `TimeDateStamp` of verified `ArkAscended.exe` client binary.
pub const CLIENT_EXE_TIMESTAMP: &str = "0x8B49AECB";
/// PE `SizeOfImage` of verified `ArkAscended.exe` client binary.
pub const CLIENT_EXE_SIZE: &str = "0x0EE81000";

/// Default relative path to the dumped client reflection SDK inside `asa-render`.
pub const DEFAULT_SDK_REL_PATH: &str = "target/asatool-index/sdk-client.json";
/// The SDK dump inside the `asa-render` workspace this crate was compiled from.
pub const BUILD_CHECKOUT_SDK_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/asatool-index/sdk-client.json"
);

/// The primary OpenARK checkout's SDK dump, found through Git so a worktree can read it.
fn primary_checkout_sdk_path() -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let common_dir = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    Some(
        common_dir
            .parent()?
            .join("asa-render/target/asatool-index/sdk-client.json"),
    )
}

/// Bitfield storage encoding matching `sdk-client.json`'s `bit` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoolStorage {
    /// Non-boolean property (`bit == -1`).
    NotBool,
    /// Native C++ `bool` (`sz == 1`, `bit == 255` / `0xFF`).
    NativeBool,
    /// Packed `uint8` bitfield flag (`bit == mask`, e.g., `0x01`, `0x02`, `0x04`, `0x08`).
    Bitmask(u8),
}

impl BoolStorage {
    #[must_use]
    pub const fn expected_sdk_bit(self) -> i32 {
        match self {
            Self::NotBool => -1,
            Self::NativeBool => 255,
            Self::Bitmask(mask) => mask as i32,
        }
    }
}

/// Verified reflected class or struct layout metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassLayoutSpec {
    pub name: &'static str,
    pub kind: &'static str,
    pub super_name: Option<&'static str>,
    pub size: usize,
    pub align: usize,
}

/// Verified reflected UE 5.8.3 field offset contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldOffsetSpec {
    /// UE reflection class or struct name (without `U`/`A`/`F` prefix, matching `sdk-client.json`).
    pub class_name: &'static str,
    /// Exact UE FProperty name.
    pub field_name: &'static str,
    /// Byte offset from the start of the `UObject` or `UScriptStruct`.
    pub offset: usize,
    /// Property storage size in bytes.
    pub size: usize,
    /// UE FProperty class (e.g., `"FloatProperty"`, `"StructProperty"`, `"BoolProperty"`).
    pub prop_type: &'static str,
    /// Optional inner struct/object/enum name (e.g., `Some("LinearColor")`).
    pub sub_type: Option<&'static str>,
    /// Boolean storage mask (`NotBool`, `NativeBool`, or `Bitmask(u8)`).
    pub bool_storage: BoolStorage,
    /// Short engineering note describing why the renderer needs this ground-truth field.
    pub purpose: &'static str,
}

/// Non-reflected C++ field verified via `ArkAscended.exe` x64 disassembly (`asatool`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonReflectedOffsetSpec {
    pub class_name: &'static str,
    pub field_name: &'static str,
    pub offset: usize,
    pub size: usize,
    pub disasm_rva: &'static str,
    pub purpose: &'static str,
}

/// `USceneComponent` (size `0x298`, align `16`) — world transform & orientation for lights, fog, water, and camera.
pub mod scene_component {
    pub const CLASS_SIZE: usize = 0x0298;
    pub const RELATIVE_LOCATION: usize = 0x0180; // FVector3d (24B)
    pub const RELATIVE_ROTATION: usize = 0x0198; // FRotator3d (24B)
    pub const RELATIVE_SCALE_3D: usize = 0x01B0; // FVector3d (24B)
    /// Non-reflected `FTransform` (96B LWC: Quat4d + Vec3d + Vec3d), client disasm `0x028D4495`.
    pub const COMPONENT_TO_WORLD_NON_REFLECTED: usize = 0x0230;
}

/// `ULightComponentBase` (size `0x310`, align `16`, inherits `SceneComponent`).
pub mod light_component_base {
    pub const CLASS_SIZE: usize = 0x0310;
    pub const BRIGHTNESS: usize = 0x02B8; // f32
    pub const INTENSITY: usize = 0x02BC; // f32 (shared by DirectionalLight & SkyLight!)
    pub const INTENSITY_SCALE: usize = 0x02C0; // f32
    pub const FINAL_INTENSITY_SCALE: usize = 0x02C4; // f32
    pub const COLOR_INTENSITY: usize = 0x02C8; // FLinearColor (16B)
    pub const LIGHT_COLOR: usize = 0x02D8; // FColor BGRA8 (4B)
    pub const B_AFFECTS_WORLD_OFFSET: usize = 0x02DC;
    pub const B_AFFECTS_WORLD_MASK: u8 = 0x01;
    pub const CAST_SHADOWS_OFFSET: usize = 0x02DC;
    pub const CAST_SHADOWS_MASK: u8 = 0x04;
    pub const INDIRECT_LIGHTING_INTENSITY: usize = 0x02F4; // f32
    pub const VOLUMETRIC_SCATTERING_INTENSITY: usize = 0x02F8; // f32
}

/// `ULightComponent` (size `0x440`, align `16`, inherits `LightComponentBase`).
pub mod light_component {
    pub const CLASS_SIZE: usize = 0x0440;
    pub const TEMPERATURE: usize = 0x0310; // f32 Kelvin
    pub const MAX_DRAW_DISTANCE: usize = 0x0314; // f32
    pub const B_USE_TEMPERATURE_OFFSET: usize = 0x031C;
    pub const B_USE_TEMPERATURE_MASK: u8 = 0x01;
    pub const SPECULAR_SCALE: usize = 0x032C; // f32
    pub const SHADOW_BIAS: usize = 0x0338; // f32
}

/// `UDirectionalLightComponent` (size `0x518`, align `16`, inherits `LightComponent`).
pub mod directional_light {
    pub const CLASS_SIZE: usize = 0x0518;
    pub const DYNAMIC_SHADOW_DISTANCE_MOVABLE_LIGHT: usize = 0x046C; // f32
    pub const DYNAMIC_SHADOW_CASCADES: usize = 0x0474; // i32
    pub const CASCADE_DISTRIBUTION_EXPONENT: usize = 0x0478; // f32
    pub const FORWARD_SHADING_PRIORITY: usize = 0x0494; // i32
    /// Client-verified `+0x0498` (`+0x20` shifted vs server `+0x0478`!).
    pub const LIGHT_SOURCE_ANGLE: usize = 0x0498; // f32
    pub const B_USED_AS_ATMOSPHERE_SUN_LIGHT_OFFSET: usize = 0x04A8;
    pub const B_USED_AS_ATMOSPHERE_SUN_LIGHT_MASK: u8 = 0x01;
    pub const B_ATMOSPHERE_SUN_LIGHT_OFFSET: usize = 0x04A8;
    pub const B_ATMOSPHERE_SUN_LIGHT_MASK: u8 = 0x02;
    pub const ATMOSPHERE_SUN_LIGHT_INDEX: usize = 0x04AC; // i32
    pub const ATMOSPHERE_SUN_DISK_COLOR_SCALE: usize = 0x04B0; // FLinearColor (16B)
    pub const B_CAST_CLOUD_SHADOWS_OFFSET: usize = 0x04C0;
    pub const B_CAST_CLOUD_SHADOWS_MASK: u8 = 0x08;
    pub const CLOUD_SHADOW_STRENGTH: usize = 0x04C4; // f32
}

/// `USkyLightComponent` (size `0x4F0`, align `16`, inherits `LightComponentBase`).
pub mod sky_light {
    pub const CLASS_SIZE: usize = 0x04F0;
    /// Inherited from `ULightComponentBase::Intensity`.
    pub const INTENSITY: usize = super::light_component_base::INTENSITY;
    /// Inherited from `ULightComponentBase::LightColor`.
    pub const LIGHT_COLOR: usize = super::light_component_base::LIGHT_COLOR;
    pub const B_REAL_TIME_CAPTURE: usize = 0x0310; // native bool
    pub const SOURCE_TYPE: usize = 0x0311; // u8 (ESkyLightSourceType)
    pub const CUBEMAP: usize = 0x0318; // UTextureCube* (8B)
    pub const B_LOWER_HEMISPHERE_IS_BLACK: usize = 0x032D; // native bool
    pub const LOWER_HEMISPHERE_COLOR: usize = 0x0330; // FLinearColor (16B)
    pub const OCCLUSION_MAX_DISTANCE: usize = 0x0340; // f32
    pub const MIN_OCCLUSION: usize = 0x034C; // f32
}

/// `USkyAtmosphereComponent` (size `0x3C0`, align `16`, inherits `SceneComponent`).
pub mod sky_atmosphere {
    pub const CLASS_SIZE: usize = 0x03C0;
    pub const BOTTOM_RADIUS: usize = 0x029C; // f32 (km)
    pub const GROUND_ALBEDO: usize = 0x02A0; // FColor (4B)
    pub const ATMOSPHERE_HEIGHT: usize = 0x02A4; // f32 (km)
    pub const MULTI_SCATTERING_FACTOR: usize = 0x02A8; // f32
    pub const RAYLEIGH_SCATTERING_SCALE: usize = 0x02B0; // f32
    pub const RAYLEIGH_SCATTERING: usize = 0x02BC; // FLinearColor (16B)
    pub const RAYLEIGH_EXPONENTIAL_DISTRIBUTION: usize = 0x02CC; // f32 (km)
    pub const MIE_SCATTERING_SCALE: usize = 0x02D0; // f32
    pub const MIE_SCATTERING: usize = 0x02DC; // FLinearColor (16B)
    pub const MIE_ABSORPTION_SCALE: usize = 0x02EC; // f32
    pub const MIE_ABSORPTION: usize = 0x02F8; // FLinearColor (16B)
    pub const MIE_ANISOTROPY: usize = 0x0308; // f32 (g in [-1, 1])
    pub const MIE_EXPONENTIAL_DISTRIBUTION: usize = 0x030C; // f32 (km)
    pub const OTHER_ABSORPTION_SCALE: usize = 0x0310; // f32 (ozone)
    pub const OTHER_ABSORPTION: usize = 0x0314; // FLinearColor (16B)
    pub const SKY_LUMINANCE_FACTOR: usize = 0x0330; // FLinearColor (16B)
    /// Note UE5's upstream spelling: `AerialPespectiveViewDistanceScale`.
    pub const AERIAL_PERSPECTIVE_VIEW_DISTANCE_SCALE: usize = 0x0350; // f32
}

/// `UVolumetricCloudComponent` (size `0x338`, align `16`, inherits `SceneComponent`).
pub mod volumetric_cloud {
    pub const CLASS_SIZE: usize = 0x0338;
    pub const LAYER_BOTTOM_ALTITUDE: usize = 0x0298; // f32 (km)
    pub const LAYER_HEIGHT: usize = 0x029C; // f32 (km)
    pub const TRACING_START_MAX_DISTANCE: usize = 0x02A0; // f32 (km)
    pub const TRACING_MAX_DISTANCE: usize = 0x02AC; // f32 (km)
    pub const PLANET_RADIUS: usize = 0x02B0; // f32 (km)
    pub const GROUND_ALBEDO: usize = 0x02B4; // FColor (4B)
    pub const MATERIAL: usize = 0x02B8; // TSoftObjectPtr<UMaterialInterface> (40B)
    pub const B_USE_PER_SAMPLE_ATMOSPHERIC_LIGHT_TRANSMITTANCE_OFFSET: usize = 0x02E0;
    pub const B_USE_PER_SAMPLE_ATMOSPHERIC_LIGHT_TRANSMITTANCE_MASK: u8 = 0x01;
    pub const SKY_LIGHT_CLOUD_BOTTOM_OCCLUSION: usize = 0x02E4; // f32
    pub const STOP_TRACING_TRANSMITTANCE_THRESHOLD: usize = 0x030C; // f32
    pub const MATERIAL_LIFETIME_PTR: usize = 0x0330; // UMaterialInterface* (8B)
}

/// `UExponentialHeightFogComponent` (size `0x398`, align `16`, inherits `SceneComponent`).
pub mod exponential_height_fog {
    pub const CLASS_SIZE: usize = 0x0398;
    pub const FOG_DENSITY: usize = 0x029C; // f32
    pub const FOG_HEIGHT_FALLOFF: usize = 0x02A0; // f32
    pub const SECOND_FOG_DATA: usize = 0x02A4; // FExponentialHeightFogData (12B)
    pub const FOG_INSCATTERING_COLOR: usize = 0x02B0; // FLinearColor (16B)
    pub const FOG_INSCATTERING_LUMINANCE: usize = 0x02C0; // FLinearColor (16B)
    pub const DIRECTIONAL_INSCATTERING_EXPONENT: usize = 0x030C; // f32
    pub const DIRECTIONAL_INSCATTERING_START_DISTANCE: usize = 0x0310; // f32
    pub const DIRECTIONAL_INSCATTERING_COLOR: usize = 0x0314; // FLinearColor (16B)
    pub const DIRECTIONAL_INSCATTERING_LUMINANCE: usize = 0x0324; // FLinearColor (16B)
    pub const FOG_MAX_OPACITY: usize = 0x0334; // f32
    pub const START_DISTANCE: usize = 0x0338; // f32
    pub const FOG_CUTOFF_DISTANCE: usize = 0x0340; // f32
    pub const B_ENABLE_VOLUMETRIC_FOG: usize = 0x0344; // native bool
    pub const VOLUMETRIC_FOG_SCATTERING_DISTRIBUTION: usize = 0x034C; // f32
    pub const VOLUMETRIC_FOG_ALBEDO: usize = 0x0350; // FColor (4B)
    pub const VOLUMETRIC_FOG_EXTINCTION_SCALE: usize = 0x0364; // f32
    pub const VOLUMETRIC_FOG_DISTANCE: usize = 0x0368; // f32
}

/// `FExponentialHeightFogData` (size `0x0C`, align `4`).
pub mod exponential_height_fog_data {
    pub const STRUCT_SIZE: usize = 0x000C;
    pub const FOG_DENSITY: usize = 0x0000; // f32
    pub const FOG_HEIGHT_FALLOFF: usize = 0x0004; // f32
    pub const FOG_HEIGHT_OFFSET: usize = 0x0008; // f32
}

/// `APostProcessVolume` (size `0x2030`, align `16`, inherits `Volume`).
pub mod post_process_volume {
    pub const CLASS_SIZE: usize = 0x2030;
    pub const SETTINGS: usize = 0x04F0; // FPostProcessSettings (2256B)
    pub const HDR_OVERRIDE_SETTINGS: usize = 0x0DC0; // FPostProcessSettings (2256B)
    pub const PRIORITY: usize = 0x1690; // f32
    pub const BLEND_RADIUS: usize = 0x1694; // f32
    pub const BLEND_WEIGHT: usize = 0x1698; // f32
    pub const B_ENABLED_OFFSET: usize = 0x169C;
    pub const B_ENABLED_MASK: u8 = 0x01;
    pub const B_UNBOUND_OFFSET: usize = 0x169C;
    pub const B_UNBOUND_MASK: u8 = 0x02;
    /// Wildcard ASA custom exposure offset applied across world post-process volumes.
    pub const GLOBAL_EXPOSURE_COMPENSATION_OFFSET: usize = 0x1720; // f32
    pub const B_WATER_PP_OFFSET: usize = 0x1748;
    pub const B_WATER_PP_MASK: u8 = 0x02;
    /// Wildcard ASA custom waterline Z parameter for underwater post-process transitions.
    pub const MATERIAL_WATER_LINE_PARAMETER_VALUE: usize = 0x1758; // f32
}

/// `FPostProcessSettings` (size `0x8D0` = 2256B, align `16`).
pub mod post_process_settings {
    pub const STRUCT_SIZE: usize = 0x08D0;
    pub const AUTO_EXPOSURE_METHOD: usize = 0x0036; // u8 (EAutoExposureMethod)
    pub const WHITE_TEMP: usize = 0x0038; // f32
    pub const WHITE_TINT: usize = 0x003C; // f32
    pub const FILM_SLOPE: usize = 0x02DC; // f32
    pub const FILM_TOE: usize = 0x02E0; // f32
    pub const FILM_SHOULDER: usize = 0x02E4; // f32
    pub const FILM_BLACK_CLIP: usize = 0x02E8; // f32
    pub const FILM_WHITE_CLIP: usize = 0x02EC; // f32
    pub const BLOOM_INTENSITY: usize = 0x0308; // f32
    pub const BLOOM_THRESHOLD: usize = 0x0310; // f32
    pub const AUTO_EXPOSURE_BIAS: usize = 0x04BC; // f32 (EV100 bias)
    pub const AUTO_EXPOSURE_MIN_BRIGHTNESS: usize = 0x04E8; // f32
    pub const AUTO_EXPOSURE_MAX_BRIGHTNESS: usize = 0x04EC; // f32
    pub const AUTO_EXPOSURE_SPEED_UP: usize = 0x04F0; // f32
    pub const AUTO_EXPOSURE_SPEED_DOWN: usize = 0x04F4; // f32
    pub const VIGNETTE_INTENSITY: usize = 0x0618; // f32
    pub const AMBIENT_OCCLUSION_INTENSITY: usize = 0x0688; // f32
    pub const AMBIENT_OCCLUSION_RADIUS: usize = 0x0690; // f32
}

/// `AWaterBody`, `UWaterBodyComponent`, `UWaterBodyOceanComponent`, `UWaterMeshComponent`,
/// `AWaterZone`, and `FUnderwaterPostProcessSettings`.
pub mod water {
    pub const WATER_BODY_SIZE: usize = 0x0508;
    pub const WATER_BODY_SPLINE_COMP: usize = 0x04A0; // UWaterSplineComponent* (8B)
    pub const WATER_BODY_COMPONENT: usize = 0x04B0; // UWaterBodyComponent* (8B)
    pub const WATER_BODY_TYPE: usize = 0x04BC; // EWaterBodyType (1B)

    pub const WATER_BODY_COMPONENT_SIZE: usize = 0x1AB0;
    pub const TARGET_WAVE_MASK_DEPTH: usize = 0x06B0; // f32
    pub const MAX_WAVE_HEIGHT_OFFSET: usize = 0x06B4; // f32
    pub const UNDERWATER_POST_PROCESS_SETTINGS: usize = 0x06C0; // FUnderwaterPostProcessSettings (2288B)
    pub const WATER_MATERIAL: usize = 0x0FD0; // UMaterialInterface* (8B)
    pub const UNDERWATER_POST_PROCESS_MATERIAL: usize = 0x0FE8; // UMaterialInterface* (8B)
    pub const WATER_INFO_MATERIAL: usize = 0x0FF0; // UMaterialInterface* (8B)
    pub const WATER_MESH_OVERRIDE: usize = 0x1110; // UStaticMesh* (8B)
    pub const CURRENT_POST_PROCESS_SETTINGS: usize = 0x11C0; // FPostProcessSettings (2256B)
    pub const FIXED_WATER_DEPTH: usize = 0x1A98; // f64

    pub const WATER_BODY_OCEAN_COMPONENT_SIZE: usize = 0x1B10;
    pub const OCEAN_EXTENTS: usize = 0x1AE8; // FVector2D (16B)
    pub const OCEAN_HEIGHT_OFFSET: usize = 0x1B0C; // f32

    pub const WATER_MESH_COMPONENT_SIZE: usize = 0x0950;
    pub const FAR_DISTANCE_MATERIAL: usize = 0x0718; // UMaterialInterface* (8B)
    pub const FAR_DISTANCE_MESH_EXTENT: usize = 0x0720; // f32
    pub const TILE_SIZE: usize = 0x0724; // f32
    pub const QUAD_TREE_RESOLUTION: usize = 0x0728; // FIntPoint (8B)
    pub const B_USE_FAR_MESH_WITHOUT_OCEAN: usize = 0x0928; // native bool
    pub const FAR_DISTANCE_MESH_HEIGHT_WITHOUT_OCEAN: usize = 0x0930; // f64 (world Z cm!)
    pub const TESSELLATION_FACTOR: usize = 0x0948; // i32
    pub const LOD_SCALE: usize = 0x094C; // f32

    pub const WATER_ZONE_SIZE: usize = 0x0530;
    pub const WATER_ZONE_WATER_MESH: usize = 0x04C0; // UWaterMeshComponent* (8B)
    pub const WATER_ZONE_EXTENT: usize = 0x04C8; // FVector2D (16B)
    pub const WATER_ZONE_CAPTURE_Z_OFFSET: usize = 0x04D8; // f32

    pub const UNDERWATER_PP_SIZE: usize = 0x08F0;
    pub const UNDERWATER_PP_B_ENABLED: usize = 0x0000; // native bool
    pub const UNDERWATER_PP_SETTINGS: usize = 0x0010; // FPostProcessSettings (2256B)
}

/// `UCameraComponent`, `APlayerCameraManager`, `FCameraCacheEntry`, and `FMinimalViewInfo`.
pub mod camera {
    pub const CAMERA_COMPONENT_SIZE: usize = 0x0C50;
    pub const CAMERA_COMPONENT_FOV: usize = 0x0298; // f32
    pub const CAMERA_COMPONENT_ASPECT_RATIO: usize = 0x02BC; // f32
    pub const CAMERA_COMPONENT_PP_BLEND_WEIGHT: usize = 0x0350; // f32
    pub const CAMERA_COMPONENT_PP_SETTINGS: usize = 0x0380; // FPostProcessSettings (2256B)

    pub const PLAYER_CAMERA_MANAGER_CACHE_PRIVATE: usize = 0x1A20; // FCameraCacheEntry (2640B)

    pub const CAMERA_CACHE_ENTRY_SIZE: usize = 0x0A50;
    pub const CAMERA_CACHE_TIMESTAMP: usize = 0x0000; // f32
    pub const CAMERA_CACHE_POV: usize = 0x0010; // FMinimalViewInfo (2624B)

    pub const MINIMAL_VIEW_INFO_SIZE: usize = 0x0A40;
    pub const MINIMAL_VIEW_LOCATION: usize = 0x0000; // FVector3d (24B)
    pub const MINIMAL_VIEW_ROTATION: usize = 0x0018; // FRotator3d (24B)
    pub const MINIMAL_VIEW_FOV: usize = 0x0030; // f32
    pub const MINIMAL_VIEW_ASPECT_RATIO: usize = 0x005C; // f32
    pub const MINIMAL_VIEW_PP_BLEND_WEIGHT: usize = 0x008C; // f32
    pub const MINIMAL_VIEW_PP_SETTINGS: usize = 0x0090; // FPostProcessSettings (2256B)
}

/// Complete table of UE 5.8.3 client classes and structs verified by `verify-offsets`.
pub const ALL_CLASS_LAYOUTS: &[ClassLayoutSpec] = &[
    ClassLayoutSpec {
        name: "SceneComponent",
        kind: "class",
        super_name: Some("ActorComponent"),
        size: scene_component::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "LightComponentBase",
        kind: "class",
        super_name: Some("SceneComponent"),
        size: light_component_base::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "LightComponent",
        kind: "class",
        super_name: Some("LightComponentBase"),
        size: light_component::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "DirectionalLightComponent",
        kind: "class",
        super_name: Some("LightComponent"),
        size: directional_light::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "SkyLightComponent",
        kind: "class",
        super_name: Some("LightComponentBase"),
        size: sky_light::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "SkyAtmosphereComponent",
        kind: "class",
        super_name: Some("SceneComponent"),
        size: sky_atmosphere::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "VolumetricCloudComponent",
        kind: "class",
        super_name: Some("SceneComponent"),
        size: volumetric_cloud::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "ExponentialHeightFogComponent",
        kind: "class",
        super_name: Some("SceneComponent"),
        size: exponential_height_fog::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "ExponentialHeightFogData",
        kind: "struct",
        super_name: None,
        size: exponential_height_fog_data::STRUCT_SIZE,
        align: 4,
    },
    ClassLayoutSpec {
        name: "PostProcessVolume",
        kind: "class",
        super_name: Some("Volume"),
        size: post_process_volume::CLASS_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "PostProcessSettings",
        kind: "struct",
        super_name: None,
        size: post_process_settings::STRUCT_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "WaterBody",
        kind: "class",
        super_name: Some("Actor"),
        size: water::WATER_BODY_SIZE,
        align: 8,
    },
    ClassLayoutSpec {
        name: "WaterBodyComponent",
        kind: "class",
        super_name: Some("PrimitiveComponent"),
        size: water::WATER_BODY_COMPONENT_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "WaterBodyOceanComponent",
        kind: "class",
        super_name: Some("WaterBodyComponent"),
        size: water::WATER_BODY_OCEAN_COMPONENT_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "WaterMeshComponent",
        kind: "class",
        super_name: Some("MeshComponent"),
        size: water::WATER_MESH_COMPONENT_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "WaterZone",
        kind: "class",
        super_name: Some("Actor"),
        size: water::WATER_ZONE_SIZE,
        align: 8,
    },
    ClassLayoutSpec {
        name: "UnderwaterPostProcessSettings",
        kind: "struct",
        super_name: None,
        size: water::UNDERWATER_PP_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "CameraComponent",
        kind: "class",
        super_name: Some("SceneComponent"),
        size: camera::CAMERA_COMPONENT_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "CameraCacheEntry",
        kind: "struct",
        super_name: None,
        size: camera::CAMERA_CACHE_ENTRY_SIZE,
        align: 16,
    },
    ClassLayoutSpec {
        name: "MinimalViewInfo",
        kind: "struct",
        super_name: None,
        size: camera::MINIMAL_VIEW_INFO_SIZE,
        align: 16,
    },
];

/// Non-reflected C++ fields verified from `ArkAscended.exe` disassembly (`asatool`).
pub const ALL_NON_REFLECTED_FIELDS: &[NonReflectedOffsetSpec] = &[NonReflectedOffsetSpec {
    class_name: "SceneComponent",
    field_name: "ComponentToWorld",
    offset: scene_component::COMPONENT_TO_WORLD_NON_REFLECTED,
    size: 96,
    disasm_rva: "0x028D4495",
    purpose: "World-space FTransform (LWC Quat4d + Vec3d + Vec3d) for sun direction, water plane Z, and sky atmosphere origin",
}];

macro_rules! field_spec {
    ($cls:expr, $name:expr, $off:expr, $sz:expr, $ty:expr, $sub:expr, $bool:expr, $purpose:expr) => {
        FieldOffsetSpec {
            class_name: $cls,
            field_name: $name,
            offset: $off,
            size: $sz,
            prop_type: $ty,
            sub_type: $sub,
            bool_storage: $bool,
            purpose: $purpose,
        }
    };
}

/// Complete table of reflected UE 5.8.3 scene ground-truth offsets verified against `sdk-client.json`.
mod reflected_a;
mod reflected_b;

const fn concat_reflected(a: [FieldOffsetSpec; 76], b: [FieldOffsetSpec; 78]) -> [FieldOffsetSpec; 154] {
    let mut out = [a[0]; 154];
    let mut i = 0;
    while i < 76 {
        out[i] = a[i];
        i += 1;
    }
    let mut j = 0;
    while j < 78 {
        out[76 + j] = b[j];
        j += 1;
    }
    out
}

/// Complete table of reflected UE 5.8.3 scene ground-truth offsets verified against `sdk-client.json`
/// (first half `reflected_a::REFLECTED_A` + second half `reflected_b::REFLECTED_B`, const-concatenated).
pub const ALL_REFLECTED_FIELDS: &[FieldOffsetSpec] =
    &concat_reflected(reflected_a::REFLECTED_A, reflected_b::REFLECTED_B);

mod extract;

pub use extract::{
    discover_sdk_client_path, verify_against_sdk_file, verify_against_sdk_json, OffsetMismatch, SdkVerificationReport,
};
