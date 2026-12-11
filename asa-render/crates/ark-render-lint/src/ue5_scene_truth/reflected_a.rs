//! First half of `ALL_REFLECTED_FIELDS` (see `super`).

use super::{
    directional_light, exponential_height_fog, light_component, light_component_base, scene_component, sky_atmosphere,
    sky_light, volumetric_cloud, BoolStorage, FieldOffsetSpec,
};

pub(super) const REFLECTED_A: [FieldOffsetSpec; 76] = [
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
        BoolStorage::Bitmask(volumetric_cloud::B_USE_PER_SAMPLE_ATMOSPHERIC_LIGHT_TRANSMITTANCE_MASK),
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
];
