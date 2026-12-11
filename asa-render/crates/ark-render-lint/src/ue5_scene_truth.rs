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
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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
pub const ALL_REFLECTED_FIELDS: &[FieldOffsetSpec] = &[
    // --- SceneComponent ---
    field_spec!(
        "SceneComponent",
        "RelativeLocation",
        scene_component::RELATIVE_LOCATION,
        24,
        "StructProperty",
        Some("Vector"),
        BoolStorage::NotBool,
        "Component local translation (FVector3d LWC)"
    ),
    field_spec!(
        "SceneComponent",
        "RelativeRotation",
        scene_component::RELATIVE_ROTATION,
        24,
        "StructProperty",
        Some("Rotator"),
        BoolStorage::NotBool,
        "Component local orientation (FRotator3d LWC)"
    ),
    field_spec!(
        "SceneComponent",
        "RelativeScale3D",
        scene_component::RELATIVE_SCALE_3D,
        24,
        "StructProperty",
        Some("Vector"),
        BoolStorage::NotBool,
        "Component local scale (FVector3d LWC)"
    ),
    // --- LightComponentBase ---
    field_spec!(
        "LightComponentBase",
        "Brightness",
        light_component_base::BRIGHTNESS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Legacy brightness scalar"
    ),
    field_spec!(
        "LightComponentBase",
        "Intensity",
        light_component_base::INTENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Primary light radiance / lux intensity"
    ),
    field_spec!(
        "LightComponentBase",
        "IntensityScale",
        light_component_base::INTENSITY_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "ASA runtime intensity multiplier"
    ),
    field_spec!(
        "LightComponentBase",
        "FinalIntensityScale",
        light_component_base::FINAL_INTENSITY_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "ASA final time-of-day light scale"
    ),
    field_spec!(
        "LightComponentBase",
        "ColorIntensity",
        light_component_base::COLOR_INTENSITY,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Pre-multiplied linear RGB light color"
    ),
    field_spec!(
        "LightComponentBase",
        "LightColor",
        light_component_base::LIGHT_COLOR,
        4,
        "StructProperty",
        Some("Color"),
        BoolStorage::NotBool,
        "SRGB FColor (BGRA8) tint"
    ),
    field_spec!(
        "LightComponentBase",
        "bAffectsWorld",
        light_component_base::B_AFFECTS_WORLD_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(light_component_base::B_AFFECTS_WORLD_MASK),
        "Active world-lighting gate"
    ),
    field_spec!(
        "LightComponentBase",
        "CastShadows",
        light_component_base::CAST_SHADOWS_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(light_component_base::CAST_SHADOWS_MASK),
        "Primary shadow-casting gate"
    ),
    field_spec!(
        "LightComponentBase",
        "IndirectLightingIntensity",
        light_component_base::INDIRECT_LIGHTING_INTENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "GI bounce multiplier"
    ),
    field_spec!(
        "LightComponentBase",
        "VolumetricScatteringIntensity",
        light_component_base::VOLUMETRIC_SCATTERING_INTENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Volumetric fog / cloud scattering weight"
    ),
    // --- LightComponent ---
    field_spec!(
        "LightComponent",
        "Temperature",
        light_component::TEMPERATURE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Blackbody Kelvin color temperature"
    ),
    field_spec!(
        "LightComponent",
        "MaxDrawDistance",
        light_component::MAX_DRAW_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Light culling distance"
    ),
    field_spec!(
        "LightComponent",
        "bUseTemperature",
        light_component::B_USE_TEMPERATURE_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(light_component::B_USE_TEMPERATURE_MASK),
        "Enables Kelvin temperature tinting"
    ),
    field_spec!(
        "LightComponent",
        "SpecularScale",
        light_component::SPECULAR_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Specular highlight multiplier"
    ),
    field_spec!(
        "LightComponent",
        "ShadowBias",
        light_component::SHADOW_BIAS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Depth bias for shadow cascades"
    ),
    // --- DirectionalLightComponent ---
    field_spec!(
        "DirectionalLightComponent",
        "DynamicShadowDistanceMovableLight",
        directional_light::DYNAMIC_SHADOW_DISTANCE_MOVABLE_LIGHT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "CSM coverage radius in cm"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "DynamicShadowCascades",
        directional_light::DYNAMIC_SHADOW_CASCADES,
        4,
        "IntProperty",
        None,
        BoolStorage::NotBool,
        "Cascade count for directional shadow map"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "CascadeDistributionExponent",
        directional_light::CASCADE_DISTRIBUTION_EXPONENT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Cascade split curve exponent"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "ForwardShadingPriority",
        directional_light::FORWARD_SHADING_PRIORITY,
        4,
        "IntProperty",
        None,
        BoolStorage::NotBool,
        "Primary directional light tie-breaker"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "LightSourceAngle",
        directional_light::LIGHT_SOURCE_ANGLE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Sun angular diameter in degrees (client +0x0498, +0x20 shifted vs server)"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "bUsedAsAtmosphereSunLight",
        directional_light::B_USED_AS_ATMOSPHERE_SUN_LIGHT_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(directional_light::B_USED_AS_ATMOSPHERE_SUN_LIGHT_MASK),
        "Legacy atmosphere sun flag"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "bAtmosphereSunLight",
        directional_light::B_ATMOSPHERE_SUN_LIGHT_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(directional_light::B_ATMOSPHERE_SUN_LIGHT_MASK),
        "Identifies active SkyAtmosphere sun/moon light"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "AtmosphereSunLightIndex",
        directional_light::ATMOSPHERE_SUN_LIGHT_INDEX,
        4,
        "IntProperty",
        None,
        BoolStorage::NotBool,
        "0 = primary sun, 1 = moon / secondary sun"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "AtmosphereSunDiskColorScale",
        directional_light::ATMOSPHERE_SUN_DISK_COLOR_SCALE,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Sun disk radiance multiplier"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "bCastCloudShadows",
        directional_light::B_CAST_CLOUD_SHADOWS_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(directional_light::B_CAST_CLOUD_SHADOWS_MASK),
        "Enables volumetric cloud shadows on ground"
    ),
    field_spec!(
        "DirectionalLightComponent",
        "CloudShadowStrength",
        directional_light::CLOUD_SHADOW_STRENGTH,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Cloud shadow opacity factor"
    ),
    // --- SkyLightComponent (includes inherited Intensity & LightColor verified via super chain) ---
    field_spec!(
        "SkyLightComponent",
        "Intensity",
        sky_light::INTENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Sky ambient intensity (inherited from LightComponentBase)"
    ),
    field_spec!(
        "SkyLightComponent",
        "LightColor",
        sky_light::LIGHT_COLOR,
        4,
        "StructProperty",
        Some("Color"),
        BoolStorage::NotBool,
        "Sky ambient tint (inherited from LightComponentBase)"
    ),
    field_spec!(
        "SkyLightComponent",
        "bRealTimeCapture",
        sky_light::B_REAL_TIME_CAPTURE,
        1,
        "BoolProperty",
        None,
        BoolStorage::NativeBool,
        "Real-time SkyAtmosphere + VolumetricCloud cubemap capture"
    ),
    field_spec!(
        "SkyLightComponent",
        "SourceType",
        sky_light::SOURCE_TYPE,
        1,
        "ByteProperty",
        None,
        BoolStorage::NotBool,
        "SLS_CapturedScene vs SLS_SpecifiedCubemap"
    ),
    field_spec!(
        "SkyLightComponent",
        "Cubemap",
        sky_light::CUBEMAP,
        8,
        "ObjectProperty",
        Some("TextureCube"),
        BoolStorage::NotBool,
        "Specified IBL cubemap asset"
    ),
    field_spec!(
        "SkyLightComponent",
        "bLowerHemisphereIsBlack",
        sky_light::B_LOWER_HEMISPHERE_IS_BLACK,
        1,
        "BoolProperty",
        None,
        BoolStorage::NativeBool,
        "Forces lower IBL hemisphere to solid LowerHemisphereColor"
    ),
    field_spec!(
        "SkyLightComponent",
        "LowerHemisphereColor",
        sky_light::LOWER_HEMISPHERE_COLOR,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Ground bounce IBL lower hemisphere color"
    ),
    field_spec!(
        "SkyLightComponent",
        "OcclusionMaxDistance",
        sky_light::OCCLUSION_MAX_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Sky occlusion trace range"
    ),
    field_spec!(
        "SkyLightComponent",
        "MinOcclusion",
        sky_light::MIN_OCCLUSION,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Minimum ambient visibility floor"
    ),
    // --- SkyAtmosphereComponent ---
    field_spec!(
        "SkyAtmosphereComponent",
        "BottomRadius",
        sky_atmosphere::BOTTOM_RADIUS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Planet ground radius in km"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "GroundAlbedo",
        sky_atmosphere::GROUND_ALBEDO,
        4,
        "StructProperty",
        Some("Color"),
        BoolStorage::NotBool,
        "Ground reflectance for multi-scattering LUT"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "AtmosphereHeight",
        sky_atmosphere::ATMOSPHERE_HEIGHT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Top-of-atmosphere thickness in km"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "MultiScatteringFactor",
        sky_atmosphere::MULTI_SCATTERING_FACTOR,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "High-order atmospheric bounce scale"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "RayleighScatteringScale",
        sky_atmosphere::RAYLEIGH_SCATTERING_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Rayleigh scattering scalar multiplier"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "RayleighScattering",
        sky_atmosphere::RAYLEIGH_SCATTERING,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Rayleigh wavelength scattering coefficients"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "RayleighExponentialDistribution",
        sky_atmosphere::RAYLEIGH_EXPONENTIAL_DISTRIBUTION,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Rayleigh scale height in km"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "MieScatteringScale",
        sky_atmosphere::MIE_SCATTERING_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Mie aerosol scattering scalar"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "MieScattering",
        sky_atmosphere::MIE_SCATTERING,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Mie scattering RGB coefficients"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "MieAbsorptionScale",
        sky_atmosphere::MIE_ABSORPTION_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Mie absorption scalar"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "MieAbsorption",
        sky_atmosphere::MIE_ABSORPTION,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Mie absorption RGB coefficients"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "MieAnisotropy",
        sky_atmosphere::MIE_ANISOTROPY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Henyey-Greenstein phase g"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "MieExponentialDistribution",
        sky_atmosphere::MIE_EXPONENTIAL_DISTRIBUTION,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Mie aerosol scale height in km"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "OtherAbsorptionScale",
        sky_atmosphere::OTHER_ABSORPTION_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Ozone absorption scale"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "OtherAbsorption",
        sky_atmosphere::OTHER_ABSORPTION,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Ozone absorption RGB spectrum"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "SkyLuminanceFactor",
        sky_atmosphere::SKY_LUMINANCE_FACTOR,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Global sky radiance tint"
    ),
    field_spec!(
        "SkyAtmosphereComponent",
        "AerialPespectiveViewDistanceScale",
        sky_atmosphere::AERIAL_PERSPECTIVE_VIEW_DISTANCE_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Aerial perspective distance scale (upstream UE5 spelling)"
    ),
    // --- VolumetricCloudComponent ---
    field_spec!(
        "VolumetricCloudComponent",
        "LayerBottomAltitude",
        volumetric_cloud::LAYER_BOTTOM_ALTITUDE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Cloud shell floor altitude in km"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "LayerHeight",
        volumetric_cloud::LAYER_HEIGHT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Cloud shell thickness in km"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "TracingStartMaxDistance",
        volumetric_cloud::TRACING_START_MAX_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Max distance to enter cloud layer in km"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "TracingMaxDistance",
        volumetric_cloud::TRACING_MAX_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Max cloud raymarch distance in km"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "PlanetRadius",
        volumetric_cloud::PLANET_RADIUS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Curved planet shell radius in km"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "GroundAlbedo",
        volumetric_cloud::GROUND_ALBEDO,
        4,
        "StructProperty",
        Some("Color"),
        BoolStorage::NotBool,
        "Cloud bottom bounce albedo"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "Material",
        volumetric_cloud::MATERIAL,
        40,
        "SoftObjectProperty",
        Some("MaterialInterface"),
        BoolStorage::NotBool,
        "Soft reference to volumetric cloud material"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "bUsePerSampleAtmosphericLightTransmittance",
        volumetric_cloud::B_USE_PER_SAMPLE_ATMOSPHERIC_LIGHT_TRANSMITTANCE_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(
            volumetric_cloud::B_USE_PER_SAMPLE_ATMOSPHERIC_LIGHT_TRANSMITTANCE_MASK
        ),
        "Per-step atmosphere sun transmittance inside cloud raymarch"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "SkyLightCloudBottomOcclusion",
        volumetric_cloud::SKY_LIGHT_CLOUD_BOTTOM_OCCLUSION,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Ambient darkening on cloud undersides"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "StopTracingTransmittanceThreshold",
        volumetric_cloud::STOP_TRACING_TRANSMITTANCE_THRESHOLD,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Early raymarch termination threshold"
    ),
    field_spec!(
        "VolumetricCloudComponent",
        "MaterialLifetimePtr",
        volumetric_cloud::MATERIAL_LIFETIME_PTR,
        8,
        "ObjectProperty",
        Some("MaterialInterface"),
        BoolStorage::NotBool,
        "Resolved raw UMaterialInterface* for cloud density/coverage parameters"
    ),
    // --- ExponentialHeightFogComponent ---
    field_spec!(
        "ExponentialHeightFogComponent",
        "FogDensity",
        exponential_height_fog::FOG_DENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Primary exponential height fog density"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "FogHeightFalloff",
        exponential_height_fog::FOG_HEIGHT_FALLOFF,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Exponential vertical fog decay rate"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "SecondFogData",
        exponential_height_fog::SECOND_FOG_DATA,
        12,
        "StructProperty",
        Some("ExponentialHeightFogData"),
        BoolStorage::NotBool,
        "Secondary layered height fog parameters"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "FogInscatteringColor",
        exponential_height_fog::FOG_INSCATTERING_COLOR,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Legacy fog inscattering color"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "FogInscatteringLuminance",
        exponential_height_fog::FOG_INSCATTERING_LUMINANCE,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "UE5 fog inscattering luminance"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "DirectionalInscatteringExponent",
        exponential_height_fog::DIRECTIONAL_INSCATTERING_EXPONENT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Sun-facing fog lobe sharpness"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "DirectionalInscatteringStartDistance",
        exponential_height_fog::DIRECTIONAL_INSCATTERING_START_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Start distance for directional fog glow"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "DirectionalInscatteringColor",
        exponential_height_fog::DIRECTIONAL_INSCATTERING_COLOR,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "Sun-facing fog tint"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "DirectionalInscatteringLuminance",
        exponential_height_fog::DIRECTIONAL_INSCATTERING_LUMINANCE,
        16,
        "StructProperty",
        Some("LinearColor"),
        BoolStorage::NotBool,
        "UE5 directional fog inscattering luminance"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "FogMaxOpacity",
        exponential_height_fog::FOG_MAX_OPACITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Upper bound on fog alpha"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "StartDistance",
        exponential_height_fog::START_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Fog onset distance from camera in cm"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "FogCutoffDistance",
        exponential_height_fog::FOG_CUTOFF_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Distance beyond which fog stops applying"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "bEnableVolumetricFog",
        exponential_height_fog::B_ENABLE_VOLUMETRIC_FOG,
        1,
        "BoolProperty",
        None,
        BoolStorage::NativeBool,
        "Volumetric froxel fog enable flag"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "VolumetricFogScatteringDistribution",
        exponential_height_fog::VOLUMETRIC_FOG_SCATTERING_DISTRIBUTION,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Volumetric fog Henyey-Greenstein anisotropy"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "VolumetricFogAlbedo",
        exponential_height_fog::VOLUMETRIC_FOG_ALBEDO,
        4,
        "StructProperty",
        Some("Color"),
        BoolStorage::NotBool,
        "Volumetric fog scatter albedo"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "VolumetricFogExtinctionScale",
        exponential_height_fog::VOLUMETRIC_FOG_EXTINCTION_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Volumetric fog extinction multiplier"
    ),
    field_spec!(
        "ExponentialHeightFogComponent",
        "VolumetricFogDistance",
        exponential_height_fog::VOLUMETRIC_FOG_DISTANCE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Volumetric fog froxel far plane in cm"
    ),
    // --- ExponentialHeightFogData ---
    field_spec!(
        "ExponentialHeightFogData",
        "FogDensity",
        exponential_height_fog_data::FOG_DENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Second fog layer density"
    ),
    field_spec!(
        "ExponentialHeightFogData",
        "FogHeightFalloff",
        exponential_height_fog_data::FOG_HEIGHT_FALLOFF,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Second fog layer vertical decay"
    ),
    field_spec!(
        "ExponentialHeightFogData",
        "FogHeightOffset",
        exponential_height_fog_data::FOG_HEIGHT_OFFSET,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Second fog layer height offset in cm"
    ),
    // --- PostProcessVolume ---
    field_spec!(
        "PostProcessVolume",
        "Settings",
        post_process_volume::SETTINGS,
        2256,
        "StructProperty",
        Some("PostProcessSettings"),
        BoolStorage::NotBool,
        "Embedded FPostProcessSettings block"
    ),
    field_spec!(
        "PostProcessVolume",
        "HDR_Override_Settings",
        post_process_volume::HDR_OVERRIDE_SETTINGS,
        2256,
        "StructProperty",
        Some("PostProcessSettings"),
        BoolStorage::NotBool,
        "ASA HDR override FPostProcessSettings block"
    ),
    field_spec!(
        "PostProcessVolume",
        "Priority",
        post_process_volume::PRIORITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Volume blend priority"
    ),
    field_spec!(
        "PostProcessVolume",
        "BlendRadius",
        post_process_volume::BLEND_RADIUS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Spatial blend falloff distance"
    ),
    field_spec!(
        "PostProcessVolume",
        "BlendWeight",
        post_process_volume::BLEND_WEIGHT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Volume contribution weight [0..1]"
    ),
    field_spec!(
        "PostProcessVolume",
        "bEnabled",
        post_process_volume::B_ENABLED_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(post_process_volume::B_ENABLED_MASK),
        "Active post-process volume flag"
    ),
    field_spec!(
        "PostProcessVolume",
        "bUnbound",
        post_process_volume::B_UNBOUND_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(post_process_volume::B_UNBOUND_MASK),
        "Infinite global volume flag"
    ),
    field_spec!(
        "PostProcessVolume",
        "GlobalExposureCompensationOffset",
        post_process_volume::GLOBAL_EXPOSURE_COMPENSATION_OFFSET,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Wildcard global EV100 exposure compensation offset"
    ),
    field_spec!(
        "PostProcessVolume",
        "bWaterPP",
        post_process_volume::B_WATER_PP_OFFSET,
        1,
        "BoolProperty",
        None,
        BoolStorage::Bitmask(post_process_volume::B_WATER_PP_MASK),
        "Marks underwater post-process volume"
    ),
    field_spec!(
        "PostProcessVolume",
        "MaterialWaterLineParameterValue",
        post_process_volume::MATERIAL_WATER_LINE_PARAMETER_VALUE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Wildcard waterline height parameter"
    ),
    // --- PostProcessSettings ---
    field_spec!(
        "PostProcessSettings",
        "AutoExposureMethod",
        post_process_settings::AUTO_EXPOSURE_METHOD,
        1,
        "ByteProperty",
        None,
        BoolStorage::NotBool,
        "Histogram / Basic / Manual exposure mode"
    ),
    field_spec!(
        "PostProcessSettings",
        "WhiteTemp",
        post_process_settings::WHITE_TEMP,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "White balance color temperature"
    ),
    field_spec!(
        "PostProcessSettings",
        "WhiteTint",
        post_process_settings::WHITE_TINT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "White balance green/magenta tint"
    ),
    field_spec!(
        "PostProcessSettings",
        "FilmSlope",
        post_process_settings::FILM_SLOPE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "ACES filmic tonemapper slope"
    ),
    field_spec!(
        "PostProcessSettings",
        "FilmToe",
        post_process_settings::FILM_TOE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "ACES filmic tonemapper shadow toe"
    ),
    field_spec!(
        "PostProcessSettings",
        "FilmShoulder",
        post_process_settings::FILM_SHOULDER,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "ACES filmic tonemapper highlight shoulder"
    ),
    field_spec!(
        "PostProcessSettings",
        "FilmBlackClip",
        post_process_settings::FILM_BLACK_CLIP,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "ACES filmic black clip"
    ),
    field_spec!(
        "PostProcessSettings",
        "FilmWhiteClip",
        post_process_settings::FILM_WHITE_CLIP,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "ACES filmic white clip"
    ),
    field_spec!(
        "PostProcessSettings",
        "BloomIntensity",
        post_process_settings::BLOOM_INTENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "HDR bloom strength"
    ),
    field_spec!(
        "PostProcessSettings",
        "BloomThreshold",
        post_process_settings::BLOOM_THRESHOLD,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "HDR bloom luminance cutoff"
    ),
    field_spec!(
        "PostProcessSettings",
        "AutoExposureBias",
        post_process_settings::AUTO_EXPOSURE_BIAS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "EV100 exposure compensation bias"
    ),
    field_spec!(
        "PostProcessSettings",
        "AutoExposureMinBrightness",
        post_process_settings::AUTO_EXPOSURE_MIN_BRIGHTNESS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Auto-exposure lower EV100 clamp"
    ),
    field_spec!(
        "PostProcessSettings",
        "AutoExposureMaxBrightness",
        post_process_settings::AUTO_EXPOSURE_MAX_BRIGHTNESS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Auto-exposure upper EV100 clamp"
    ),
    field_spec!(
        "PostProcessSettings",
        "AutoExposureSpeedUp",
        post_process_settings::AUTO_EXPOSURE_SPEED_UP,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Dark-to-bright eye adaptation speed"
    ),
    field_spec!(
        "PostProcessSettings",
        "AutoExposureSpeedDown",
        post_process_settings::AUTO_EXPOSURE_SPEED_DOWN,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Bright-to-dark eye adaptation speed"
    ),
    field_spec!(
        "PostProcessSettings",
        "VignetteIntensity",
        post_process_settings::VIGNETTE_INTENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Screen-edge darkening strength"
    ),
    field_spec!(
        "PostProcessSettings",
        "AmbientOcclusionIntensity",
        post_process_settings::AMBIENT_OCCLUSION_INTENSITY,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "SSAO/GTAO occlusion weight"
    ),
    field_spec!(
        "PostProcessSettings",
        "AmbientOcclusionRadius",
        post_process_settings::AMBIENT_OCCLUSION_RADIUS,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "SSAO/GTAO sample radius in cm"
    ),
    // --- WaterBody / WaterBodyComponent / WaterBodyOceanComponent / WaterMeshComponent / WaterZone ---
    field_spec!(
        "WaterBody",
        "SplineComp",
        water::WATER_BODY_SPLINE_COMP,
        8,
        "ObjectProperty",
        Some("WaterSplineComponent"),
        BoolStorage::NotBool,
        "Water body boundary/river spline"
    ),
    field_spec!(
        "WaterBody",
        "WaterBodyComponent",
        water::WATER_BODY_COMPONENT,
        8,
        "ObjectProperty",
        Some("WaterBodyComponent"),
        BoolStorage::NotBool,
        "Primary UWaterBodyComponent pointer"
    ),
    field_spec!(
        "WaterBody",
        "WaterBodyType",
        water::WATER_BODY_TYPE,
        1,
        "EnumProperty",
        None,
        BoolStorage::NotBool,
        "River / Lake / Ocean / Transition enum"
    ),
    field_spec!(
        "WaterBodyComponent",
        "TargetWaveMaskDepth",
        water::TARGET_WAVE_MASK_DEPTH,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Shoreline wave attenuation depth"
    ),
    field_spec!(
        "WaterBodyComponent",
        "MaxWaveHeightOffset",
        water::MAX_WAVE_HEIGHT_OFFSET,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Peak wave vertical displacement"
    ),
    field_spec!(
        "WaterBodyComponent",
        "UnderwaterPostProcessSettings",
        water::UNDERWATER_POST_PROCESS_SETTINGS,
        2288,
        "StructProperty",
        Some("UnderwaterPostProcessSettings"),
        BoolStorage::NotBool,
        "Underwater absorption/fog post-process settings"
    ),
    field_spec!(
        "WaterBodyComponent",
        "WaterMaterial",
        water::WATER_MATERIAL,
        8,
        "ObjectProperty",
        Some("MaterialInterface"),
        BoolStorage::NotBool,
        "SingleLayerWater material holding absorption/scattering coefficients"
    ),
    field_spec!(
        "WaterBodyComponent",
        "UnderwaterPostProcessMaterial",
        water::UNDERWATER_POST_PROCESS_MATERIAL,
        8,
        "ObjectProperty",
        Some("MaterialInterface"),
        BoolStorage::NotBool,
        "Underwater screen-space optical shader"
    ),
    field_spec!(
        "WaterBodyComponent",
        "WaterInfoMaterial",
        water::WATER_INFO_MATERIAL,
        8,
        "ObjectProperty",
        Some("MaterialInterface"),
        BoolStorage::NotBool,
        "Water depth/velocity info pass material"
    ),
    field_spec!(
        "WaterBodyComponent",
        "WaterMeshOverride",
        water::WATER_MESH_OVERRIDE,
        8,
        "ObjectProperty",
        Some("StaticMesh"),
        BoolStorage::NotBool,
        "Optional static mesh override for custom water body"
    ),
    field_spec!(
        "WaterBodyComponent",
        "CurrentPostProcessSettings",
        water::CURRENT_POST_PROCESS_SETTINGS,
        2256,
        "StructProperty",
        Some("PostProcessSettings"),
        BoolStorage::NotBool,
        "Evaluated underwater post-process settings"
    ),
    field_spec!(
        "WaterBodyComponent",
        "FixedWaterDepth",
        water::FIXED_WATER_DEPTH,
        8,
        "DoubleProperty",
        None,
        BoolStorage::NotBool,
        "Default ocean/lake column depth in cm"
    ),
    field_spec!(
        "WaterBodyOceanComponent",
        "OceanExtents",
        water::OCEAN_EXTENTS,
        16,
        "StructProperty",
        Some("Vector2D"),
        BoolStorage::NotBool,
        "World XY span of ocean plane"
    ),
    field_spec!(
        "WaterBodyOceanComponent",
        "HeightOffset",
        water::OCEAN_HEIGHT_OFFSET,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Ocean elevation Z offset in cm"
    ),
    field_spec!(
        "WaterMeshComponent",
        "FarDistanceMaterial",
        water::FAR_DISTANCE_MATERIAL,
        8,
        "ObjectProperty",
        Some("MaterialInterface"),
        BoolStorage::NotBool,
        "Horizon ocean material"
    ),
    field_spec!(
        "WaterMeshComponent",
        "FarDistanceMeshExtent",
        water::FAR_DISTANCE_MESH_EXTENT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Horizon ocean radius"
    ),
    field_spec!(
        "WaterMeshComponent",
        "TileSize",
        water::TILE_SIZE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Quadtree water tile size in cm"
    ),
    field_spec!(
        "WaterMeshComponent",
        "QuadTreeResolution",
        water::QUAD_TREE_RESOLUTION,
        8,
        "StructProperty",
        Some("IntPoint"),
        BoolStorage::NotBool,
        "Water quadtree grid resolution"
    ),
    field_spec!(
        "WaterMeshComponent",
        "bUseFarMeshWithoutOcean",
        water::B_USE_FAR_MESH_WITHOUT_OCEAN,
        1,
        "BoolProperty",
        None,
        BoolStorage::NativeBool,
        "Enables fallback ocean plane height"
    ),
    field_spec!(
        "WaterMeshComponent",
        "FarDistanceMeshHeightWithoutOcean",
        water::FAR_DISTANCE_MESH_HEIGHT_WITHOUT_OCEAN,
        8,
        "DoubleProperty",
        None,
        BoolStorage::NotBool,
        "Ocean surface elevation Z in cm (e.g., -14455.2 on TheIsland_WP)"
    ),
    field_spec!(
        "WaterMeshComponent",
        "TessellationFactor",
        water::TESSELLATION_FACTOR,
        4,
        "IntProperty",
        None,
        BoolStorage::NotBool,
        "Water mesh subdivision factor"
    ),
    field_spec!(
        "WaterMeshComponent",
        "LODScale",
        water::LOD_SCALE,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Water quadtree LOD distance multiplier"
    ),
    field_spec!(
        "WaterZone",
        "WaterMesh",
        water::WATER_ZONE_WATER_MESH,
        8,
        "ObjectProperty",
        Some("WaterMeshComponent"),
        BoolStorage::NotBool,
        "Owned UWaterMeshComponent for the zone"
    ),
    field_spec!(
        "WaterZone",
        "ZoneExtent",
        water::WATER_ZONE_EXTENT,
        16,
        "StructProperty",
        Some("Vector2D"),
        BoolStorage::NotBool,
        "Water zone world XY bounds"
    ),
    field_spec!(
        "WaterZone",
        "CaptureZOffset",
        water::WATER_ZONE_CAPTURE_Z_OFFSET,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Water info capture plane Z offset"
    ),
    field_spec!(
        "UnderwaterPostProcessSettings",
        "bEnabled",
        water::UNDERWATER_PP_B_ENABLED,
        1,
        "BoolProperty",
        None,
        BoolStorage::NativeBool,
        "Enables underwater optical post-process"
    ),
    field_spec!(
        "UnderwaterPostProcessSettings",
        "PostProcessSettings",
        water::UNDERWATER_PP_SETTINGS,
        2256,
        "StructProperty",
        Some("PostProcessSettings"),
        BoolStorage::NotBool,
        "Underwater color grading & exposure settings"
    ),
    // --- Camera / MinimalViewInfo ---
    field_spec!(
        "CameraComponent",
        "FieldOfView",
        camera::CAMERA_COMPONENT_FOV,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Horizontal camera FOV in degrees"
    ),
    field_spec!(
        "CameraComponent",
        "AspectRatio",
        camera::CAMERA_COMPONENT_ASPECT_RATIO,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Camera aspect ratio"
    ),
    field_spec!(
        "CameraComponent",
        "PostProcessBlendWeight",
        camera::CAMERA_COMPONENT_PP_BLEND_WEIGHT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Camera-attached post-process blend weight"
    ),
    field_spec!(
        "CameraComponent",
        "PostProcessSettings",
        camera::CAMERA_COMPONENT_PP_SETTINGS,
        2256,
        "StructProperty",
        Some("PostProcessSettings"),
        BoolStorage::NotBool,
        "Camera-attached FPostProcessSettings"
    ),
    field_spec!(
        "PlayerCameraManager",
        "CameraCachePrivate",
        camera::PLAYER_CAMERA_MANAGER_CACHE_PRIVATE,
        2640,
        "StructProperty",
        Some("CameraCacheEntry"),
        BoolStorage::NotBool,
        "Current frame resolved camera POV and post-process blend"
    ),
    field_spec!(
        "CameraCacheEntry",
        "Timestamp",
        camera::CAMERA_CACHE_TIMESTAMP,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "World timestamp of cached POV"
    ),
    field_spec!(
        "CameraCacheEntry",
        "POV",
        camera::CAMERA_CACHE_POV,
        2624,
        "StructProperty",
        Some("MinimalViewInfo"),
        BoolStorage::NotBool,
        "Active FMinimalViewInfo for the main viewport"
    ),
    field_spec!(
        "MinimalViewInfo",
        "Location",
        camera::MINIMAL_VIEW_LOCATION,
        24,
        "StructProperty",
        Some("Vector"),
        BoolStorage::NotBool,
        "Active world camera location (FVector3d)"
    ),
    field_spec!(
        "MinimalViewInfo",
        "Rotation",
        camera::MINIMAL_VIEW_ROTATION,
        24,
        "StructProperty",
        Some("Rotator"),
        BoolStorage::NotBool,
        "Active world camera rotation (FRotator3d)"
    ),
    field_spec!(
        "MinimalViewInfo",
        "FOV",
        camera::MINIMAL_VIEW_FOV,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Active horizontal FOV in degrees"
    ),
    field_spec!(
        "MinimalViewInfo",
        "AspectRatio",
        camera::MINIMAL_VIEW_ASPECT_RATIO,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Active viewport aspect ratio"
    ),
    field_spec!(
        "MinimalViewInfo",
        "PostProcessBlendWeight",
        camera::MINIMAL_VIEW_PP_BLEND_WEIGHT,
        4,
        "FloatProperty",
        None,
        BoolStorage::NotBool,
        "Resolved camera POV post-process weight"
    ),
    field_spec!(
        "MinimalViewInfo",
        "PostProcessSettings",
        camera::MINIMAL_VIEW_PP_SETTINGS,
        2256,
        "StructProperty",
        Some("PostProcessSettings"),
        BoolStorage::NotBool,
        "Resolved camera POV FPostProcessSettings"
    ),
];

/// Minimal deserialization schema for `target/asatool-index/sdk-client.json`.
#[derive(Debug, Deserialize)]
struct SdkDumpFile {
    target: String,
    exe_timestamp: String,
    exe_size: String,
    ue_version: String,
    types: Vec<SdkTypeEntry>,
}

#[derive(Debug, Deserialize)]
struct SdkTypeEntry {
    name: String,
    kind: String,
    #[serde(default)]
    super_name: Option<String>,
    #[serde(rename = "super", default)]
    super_raw: Option<String>,
    size: usize,
    align: usize,
    #[serde(default)]
    fields: Vec<SdkFieldEntry>,
}

impl SdkTypeEntry {
    fn parent(&self) -> Option<&str> {
        let s = self.super_raw.as_deref().or(self.super_name.as_deref())?;
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

#[derive(Debug, Deserialize)]
struct SdkFieldEntry {
    name: String,
    #[serde(rename = "type")]
    prop_type: String,
    #[serde(default)]
    sub: String,
    off: usize,
    size: usize,
    #[serde(default = "default_neg_one")]
    bit: i32,
}

fn default_neg_one() -> i32 {
    -1
}

/// Single discrepancy found while verifying `ue5_scene_truth` against `sdk-client.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetMismatch {
    pub symbol: String,
    pub expected: String,
    pub actual: String,
}

/// Full offline verification report for `ue5_scene_truth` against `sdk-client.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkVerificationReport {
    pub sdk_path: String,
    pub target: String,
    pub ue_version: String,
    pub exe_timestamp: String,
    pub exe_size: String,
    pub classes_checked: usize,
    pub classes_passed: usize,
    pub fields_checked: usize,
    pub fields_passed: usize,
    pub non_reflected_documented: usize,
    pub mismatches: Vec<OffsetMismatch>,
}

impl SdkVerificationReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.mismatches.is_empty()
            && self.classes_passed == self.classes_checked
            && self.fields_passed == self.fields_checked
    }
}

/// Resolves `sdk-client.json` from an explicit path, `ASA_SDK_CLIENT_PATH`, current repo
/// `target/asatool-index/sdk-client.json`, the checkout this crate was built from, or the
/// primary OpenARK checkout (read-only lookup from worktrees).
#[must_use]
pub fn discover_sdk_client_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    if let Ok(env_path) = std::env::var("ASA_SDK_CLIENT_PATH") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates = [
        Some(PathBuf::from(DEFAULT_SDK_REL_PATH)),
        Some(PathBuf::from("../../target/asatool-index/sdk-client.json")),
        Some(PathBuf::from(BUILD_CHECKOUT_SDK_PATH)),
        primary_checkout_sdk_path(),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Verifies every constant in `ALL_CLASS_LAYOUTS` and `ALL_REFLECTED_FIELDS` against an
/// `sdk-client.json` dump file.
pub fn verify_against_sdk_file(path: &Path) -> Result<SdkVerificationReport, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read SDK dump `{}`: {e}", path.display()))?;
    verify_against_sdk_json(&raw, &path.display().to_string())
}

/// Verifies every constant in `ALL_CLASS_LAYOUTS` and `ALL_REFLECTED_FIELDS` against an
/// in-memory `sdk-client.json` JSON string.
pub fn verify_against_sdk_json(
    json_text: &str,
    sdk_label: &str,
) -> Result<SdkVerificationReport, String> {
    let dump: SdkDumpFile = serde_json::from_str(json_text)
        .map_err(|e| format!("failed to parse SDK JSON `{sdk_label}`: {e}"))?;

    let mut by_name: HashMap<&str, &SdkTypeEntry> = HashMap::with_capacity(dump.types.len());
    for ty in &dump.types {
        by_name.insert(ty.name.as_str(), ty);
    }

    let mut mismatches = Vec::new();
    let mut classes_passed = 0usize;
    let mut fields_passed = 0usize;

    if dump.ue_version != UE_VERSION {
        mismatches.push(OffsetMismatch {
            symbol: "META::ue_version".to_string(),
            expected: UE_VERSION.to_string(),
            actual: dump.ue_version.clone(),
        });
    }
    if dump.exe_timestamp != CLIENT_EXE_TIMESTAMP {
        mismatches.push(OffsetMismatch {
            symbol: "META::exe_timestamp".to_string(),
            expected: CLIENT_EXE_TIMESTAMP.to_string(),
            actual: dump.exe_timestamp.clone(),
        });
    }
    if dump.exe_size != CLIENT_EXE_SIZE {
        mismatches.push(OffsetMismatch {
            symbol: "META::exe_size".to_string(),
            expected: CLIENT_EXE_SIZE.to_string(),
            actual: dump.exe_size.clone(),
        });
    }

    for spec in ALL_CLASS_LAYOUTS {
        let Some(actual) = by_name.get(spec.name) else {
            mismatches.push(OffsetMismatch {
                symbol: format!("{} {}", spec.kind, spec.name),
                expected: format!("size=0x{:X} align={}", spec.size, spec.align),
                actual: "MISSING".to_string(),
            });
            continue;
        };
        let mut ok = true;
        if actual.kind != spec.kind {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::kind", spec.name),
                expected: spec.kind.to_string(),
                actual: actual.kind.clone(),
            });
        }
        if actual.parent() != spec.super_name {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::super", spec.name),
                expected: format!("{:?}", spec.super_name),
                actual: format!("{:?}", actual.parent()),
            });
        }
        if actual.size != spec.size {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::size", spec.name),
                expected: format!("0x{:X} ({})", spec.size, spec.size),
                actual: format!("0x{:X} ({})", actual.size, actual.size),
            });
        }
        if actual.align != spec.align {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::align", spec.name),
                expected: spec.align.to_string(),
                actual: actual.align.to_string(),
            });
        }
        if ok {
            classes_passed += 1;
        }
    }

    for spec in ALL_REFLECTED_FIELDS {
        let found = find_field_in_hierarchy(&by_name, spec.class_name, spec.field_name);
        let Some(actual) = found else {
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{}", spec.class_name, spec.field_name),
                expected: format!("+0x{:04X} sz={} {}", spec.offset, spec.size, spec.prop_type),
                actual: "MISSING".to_string(),
            });
            continue;
        };

        let mut ok = true;
        if actual.off != spec.offset {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (offset)", spec.class_name, spec.field_name),
                expected: format!("+0x{:04X}", spec.offset),
                actual: format!("+0x{:04X}", actual.off),
            });
        }
        if actual.size != spec.size {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (size)", spec.class_name, spec.field_name),
                expected: format!("{}B", spec.size),
                actual: format!("{}B", actual.size),
            });
        }
        if actual.prop_type != spec.prop_type {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (type)", spec.class_name, spec.field_name),
                expected: spec.prop_type.to_string(),
                actual: actual.prop_type.clone(),
            });
        }
        if let Some(expected_sub) = spec.sub_type {
            if actual.sub != expected_sub {
                ok = false;
                mismatches.push(OffsetMismatch {
                    symbol: format!("{}::{} (sub_type)", spec.class_name, spec.field_name),
                    expected: expected_sub.to_string(),
                    actual: actual.sub.clone(),
                });
            }
        }
        let expected_bit = spec.bool_storage.expected_sdk_bit();
        if actual.bit != expected_bit {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (bitmask)", spec.class_name, spec.field_name),
                expected: format!("{expected_bit} (0x{:02X})", expected_bit.max(0)),
                actual: format!("{} (0x{:02X})", actual.bit, actual.bit.max(0)),
            });
        }
        if ok {
            fields_passed += 1;
        }
    }

    Ok(SdkVerificationReport {
        sdk_path: sdk_label.to_string(),
        target: dump.target,
        ue_version: dump.ue_version,
        exe_timestamp: dump.exe_timestamp,
        exe_size: dump.exe_size,
        classes_checked: ALL_CLASS_LAYOUTS.len(),
        classes_passed,
        fields_checked: ALL_REFLECTED_FIELDS.len(),
        fields_passed,
        non_reflected_documented: ALL_NON_REFLECTED_FIELDS.len(),
        mismatches,
    })
}

fn find_field_in_hierarchy<'a>(
    by_name: &HashMap<&'a str, &'a SdkTypeEntry>,
    start_class: &str,
    field_name: &str,
) -> Option<&'a SdkFieldEntry> {
    let mut current = Some(start_class);
    let mut hops = 0usize;
    while let Some(name) = current {
        if hops > 32 {
            break;
        }
        hops += 1;
        let ty = by_name.get(name)?;
        if let Some(field) = ty.fields.iter().find(|f| f.name == field_name) {
            return Some(field);
        }
        current = ty.parent();
    }
    None
}
