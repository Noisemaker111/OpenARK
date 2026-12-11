//! Second half of `ALL_REFLECTED_FIELDS` (see `super`).

use super::{
    camera, exponential_height_fog, exponential_height_fog_data, post_process_settings, post_process_volume, water,
    BoolStorage, FieldOffsetSpec,
};

pub(super) const REFLECTED_B: [FieldOffsetSpec; 78] = [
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
