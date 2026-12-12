//! Live-scene extraction tests.

use super::camera::read_camera;
use super::*;
use ark_render_lint::ue5_scene_truth::{
    directional_light, exponential_height_fog, light_component_base, post_process_settings, post_process_volume,
    scene_component, sky_atmosphere, sky_light, volumetric_cloud, water,
};

use crate::host_abi::{
    SCENE_LIGHTING_HAS_FOG_ORIGIN_Z, SCENE_LIGHTING_HAS_HEIGHT_FOG, SCENE_LIGHTING_HAS_POST_PROCESS,
    SCENE_LIGHTING_HAS_SKY_ATMOSPHERE, SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN,
    SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, SCENE_LIGHTING_HAS_WATER_LEVEL,
};
use crate::SliceMemory;

#[test]
fn view_family_rejects_wrong_world_and_truncated_matrices() {
    let base = 0x10000;
    let view = base + 0x100;
    let scene = base + 0x40;
    let mut bytes = [0; 0x1200];
    bytes[0x08..0x10].copy_from_slice(&(base + 0x60u64).to_le_bytes());
    bytes[0x10..0x14].copy_from_slice(&1u32.to_le_bytes());
    bytes[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
    bytes[0x40..0x48].copy_from_slice(&scene.to_le_bytes());
    bytes[0x60..0x68].copy_from_slice(&view.to_le_bytes());
    let matrices = (view - base + VIEW_MATRICES) as usize;
    for (offset, value) in [
        (0, 1.25f64),
        (40, 2.5),
        (VIEW_MATRIX as usize + 120, 1.0),
        (VIEW_ORIGIN as usize, 42_000_000.125),
    ] {
        bytes[matrices + offset..matrices + offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    let mem = SliceMemory::new(base, &bytes);
    let camera = read_camera(&mem, base, scene).unwrap();
    assert_eq!(camera.origin[0], 42_000_000.125);
    assert_eq!(camera.projection[5], 2.5);
    assert!(read_camera(&mem, base, scene + 8).is_none());
    let truncated = SliceMemory::new(base, &bytes[..matrices + VIEW_ORIGIN as usize + 16]);
    assert!(read_camera(&truncated, base, scene).is_none());
}

#[test]
fn batched_light_read_includes_the_temperature_flag() {
    let base = 0x10000u64;
    let class = base + 0x1000;
    let layout = CLIENT_98_15_LAYOUT;
    let mut bytes = [0; 0x600];
    bytes[CLASS_PRIVATE as usize..CLASS_PRIVATE as usize + 8].copy_from_slice(&class.to_le_bytes());
    bytes[layout.light_temperature..layout.light_temperature + 4].copy_from_slice(&6200.0f32.to_le_bytes());
    bytes[layout.light_b_use_temperature.byte_offset] = layout.light_b_use_temperature.mask;
    let classes = ComponentClasses {
        exe_base: 0,
        scene: 0,
        statics: 0,
        ism: 0,
        skeletal: 0,
        light: class,
        directional_light: 0,
        sky_light: 0,
        sky_atmosphere: 0,
        volumetric_cloud: 0,
        exponential_height_fog: 0,
        post_process_volume: 0,
        landscape: 0,
        landscape_collision: 0,
        water_mesh: 0,
        water_body_ocean: 0,
        water_body: 0,
        water_body_actor: 0,
        shooter_character: 0,
    };
    let mut level = CachedLevel::default();
    LiveSceneScratch::collect_component(
        &mut level,
        &mut HashMap::new(),
        &SliceMemory::new(base, &bytes),
        &classes,
        base,
    );
    assert_eq!(level.components.lights.len(), 1);
    assert_eq!(level.components.lights[0].temperature, 6200.0);
    assert_eq!(level.components.lights[0].use_temperature, 1);
}

#[test]
fn stable_levels_skip_discovery_but_dirty_transforms_and_level_removal_are_observed() {
    const BASE: u64 = 0x10000;
    const LEVELS: u64 = BASE + 0x1000;
    const LEVEL: u64 = BASE + 0x1100;
    const ACTORS: u64 = BASE + 0x1400;
    const ACTOR: u64 = BASE + 0x1500;
    const COMPONENT: u64 = BASE + 0x1a00;
    const FAMILY: u64 = BASE + 0x2400;
    const VIEW: u64 = BASE + 0x2500;
    const SCENE: u64 = BASE + 0x3900;
    const LIGHT: u64 = BASE + 0x3a00;
    const DIRTY: u64 = BASE + 0x3b00;
    let mut mem = [0; 0x4000];
    fn write(mem: &mut [u8], address: u64, val: &[u8]) {
        let offset = (address - BASE) as usize;
        mem[offset..offset + val.len()].copy_from_slice(val);
    }
    fn header(mem: &mut [u8], address: u64, data: u64) {
        write(mem, address, &data.to_le_bytes());
        write(mem, address + 8, &1u32.to_le_bytes());
        write(mem, address + 12, &1u32.to_le_bytes());
    }
    let l = CLIENT_98_15_LAYOUT;
    header(&mut mem, BASE + l.world_levels as u64, LEVELS);
    write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
    write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
    write(&mut mem, LEVEL + l.level_owning_world as u64, &BASE.to_le_bytes());
    header(&mut mem, LEVEL + l.level_actors as u64, ACTORS);
    write(&mut mem, ACTORS, &ACTOR.to_le_bytes());
    write(
        &mut mem,
        ACTOR + l.actor_root_component as u64,
        &COMPONENT.to_le_bytes(),
    );
    write(&mut mem, COMPONENT + CLASS_PRIVATE, &LIGHT.to_le_bytes());
    header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60);
    write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
    write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
    let matrices = VIEW + VIEW_MATRICES;
    for offset in [0, 40, VIEW_MATRIX + 120] {
        write(&mut mem, matrices + offset, &1.0f64.to_le_bytes());
    }
    let classes = ComponentClasses {
        exe_base: 0,
        scene: 0,
        statics: 0,
        ism: 0,
        skeletal: 0,
        light: LIGHT,
        directional_light: 0,
        sky_light: 0,
        sky_atmosphere: 0,
        volumetric_cloud: 0,
        exponential_height_fog: 0,
        post_process_volume: 0,
        landscape: 0,
        landscape_collision: 0,
        water_mesh: 0,
        water_body_ocean: 0,
        water_body: 0,
        water_body_actor: 0,
        shooter_character: 0,
    };
    let mut scratch = LiveSceneScratch::default();
    while matches!(
        scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY),
        Err("discovering_scene")
    ) {}
    assert!(scratch.topology_rebuilt);
    assert_eq!(scratch.components.lights.len(), 1);

    let translation = COMPONENT + l.scene_component_to_world as u64 + 32;
    write(&mut mem, translation, &123.0f64.to_le_bytes());
    header(&mut mem, BASE + END_OF_FRAME_COMPONENTS[0], DIRTY);
    write(&mut mem, DIRTY, &COMPONENT.to_le_bytes());
    scratch
        .capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY)
        .unwrap();
    assert!(!scratch.topology_rebuilt);
    assert_eq!(scratch.components.lights[0].transform.translation_xyz[0], 123.0);

    write(&mut mem, LEVELS, &0u64.to_le_bytes());
    assert!(matches!(
        scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY),
        Err("no_scene_components")
    ));
    assert!(scratch.components.lights.is_empty());
}

#[test]
fn extracts_live_ue583_scene_lighting_atmosphere_clouds_fog_and_post_process_truth() {
    const BASE: u64 = 0x10000;
    const LEVELS: u64 = BASE + 0x0C00;
    const LEVEL: u64 = BASE + 0x0D00;
    const ACTORS: u64 = BASE + 0x1100;
    const FAMILY: u64 = BASE + 0x1200;
    const VIEW: u64 = BASE + 0x1300;
    const SCENE: u64 = BASE + 0x2800;

    // Distinct fake UClass pointers for all 6 UE 5.8.3 scene environment classes + water.
    const CLS_DIR: u64 = BASE + 0x2900;
    const CLS_SKY: u64 = BASE + 0x2980;
    const CLS_ATMO: u64 = BASE + 0x2A00;
    const CLS_CLOUD: u64 = BASE + 0x2A80;
    const CLS_FOG: u64 = BASE + 0x2B00;
    const CLS_PP: u64 = BASE + 0x2B80;
    const CLS_WATER: u64 = BASE + 0x2C00;

    // Actor pointers (7 actors in ULevel::Actors: sun, moon, skylight, skyatmo, cloud, fog, pp_main, pp_low, water)
    const A_SUN: u64 = BASE + 0x3000;
    const A_MOON: u64 = BASE + 0x3500;
    const A_SKY: u64 = BASE + 0x3A00;
    const A_ATMO: u64 = BASE + 0x3F00;
    const A_CLOUD: u64 = BASE + 0x4400;
    const A_FOG: u64 = BASE + 0x4900;
    const A_WATER: u64 = BASE + 0x4E00;
    const A_PP_HIGH: u64 = BASE + 0x5400; // size 0x2030 -> ends at 0x7430
    const A_PP_LOW: u64 = BASE + 0x7600; // size 0x2030 -> ends at 0x9630

    // Component pointers
    const C_SUN: u64 = BASE + 0xA000; // size 0x518
    const C_MOON: u64 = BASE + 0xA800; // size 0x518
    const C_SKY: u64 = BASE + 0xB000; // size 0x4F0
    const C_ATMO: u64 = BASE + 0xB800; // size 0x3C0
    const C_CLOUD: u64 = BASE + 0xC000; // size 0x338
    const C_FOG: u64 = BASE + 0xC800; // size 0x398
    const C_WATER: u64 = BASE + 0xD000; // size 0x950

    let mut mem = vec![0u8; 0x10000];
    let write = |mem: &mut [u8], address: u64, val: &[u8]| {
        let off = (address - BASE) as usize;
        mem[off..off + val.len()].copy_from_slice(val);
    };
    let write_f32 = |mem: &mut [u8], address: u64, val: f32| {
        write(mem, address, &val.to_le_bytes());
    };
    let write_linear = |mem: &mut [u8], address: u64, rgba: [f32; 4]| {
        for (i, ch) in rgba.iter().enumerate() {
            write_f32(mem, address + (i * 4) as u64, *ch);
        }
    };
    let header = |mem: &mut [u8], address: u64, data: u64, n: u32| {
        write(mem, address, &data.to_le_bytes());
        write(mem, address + 8, &n.to_le_bytes());
        write(mem, address + 12, &n.to_le_bytes());
    };

    let l = CLIENT_98_15_LAYOUT;
    header(&mut mem, BASE + l.world_levels as u64, LEVELS, 1);
    write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
    write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
    write(&mut mem, LEVEL + l.level_owning_world as u64, &BASE.to_le_bytes());

    let actor_list = [
        A_SUN, A_MOON, A_SKY, A_ATMO, A_CLOUD, A_FOG, A_WATER, A_PP_HIGH, A_PP_LOW,
    ];
    header(&mut mem, LEVEL + l.level_actors as u64, ACTORS, actor_list.len() as u32);
    for (i, &a) in actor_list.iter().enumerate() {
        write(&mut mem, ACTORS + (i * 8) as u64, &a.to_le_bytes());
    }

    // Link actors -> root components
    for (actor, comp, cls) in [
        (A_SUN, C_SUN, CLS_DIR),
        (A_MOON, C_MOON, CLS_DIR),
        (A_SKY, C_SKY, CLS_SKY),
        (A_ATMO, C_ATMO, CLS_ATMO),
        (A_CLOUD, C_CLOUD, CLS_CLOUD),
        (A_FOG, C_FOG, CLS_FOG),
        (A_WATER, C_WATER, CLS_WATER),
    ] {
        write(&mut mem, actor + l.actor_root_component as u64, &comp.to_le_bytes());
        write(&mut mem, comp + CLASS_PRIVATE, &cls.to_le_bytes());
        write(
            &mut mem,
            comp + l.scene_b_visible.byte_offset as u64,
            &[l.scene_b_visible.mask],
        );
    }

    // 1A. Primary Sun UDirectionalLightComponent (pitch -45 deg -> local +X points down, so -X points up!)
    // Quaternion for rotation around Y by +45 deg: q = [0, sin(22.5 deg), 0, cos(22.5 deg)]
    // Local +X = [cos(45), 0, -sin(45)] -> to_sun = -X = [-0.7071, 0, +0.7071]
    let half = std::f64::consts::FRAC_PI_8;
    let q_sun = [0.0f64, half.sin(), 0.0, half.cos()];
    for (i, v) in q_sun.iter().enumerate() {
        write(
            &mut mem,
            C_SUN + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + (i * 8) as u64,
            &v.to_le_bytes(),
        );
    }
    write_f32(&mut mem, C_SUN + light_component_base::INTENSITY as u64, 10.0);
    write_f32(
        &mut mem,
        C_SUN + light_component_base::FINAL_INTENSITY_SCALE as u64,
        1.14,
    );
    // FColor BGRA8: R=255, G=245, B=225, A=255
    write(
        &mut mem,
        C_SUN + light_component_base::LIGHT_COLOR as u64,
        &[225, 245, 255, 255],
    );
    write(
        &mut mem,
        C_SUN + light_component_base::B_AFFECTS_WORLD_OFFSET as u64,
        &[light_component_base::B_AFFECTS_WORLD_MASK],
    );
    write_f32(&mut mem, C_SUN + directional_light::LIGHT_SOURCE_ANGLE as u64, 0.72);
    write(
        &mut mem,
        C_SUN + directional_light::B_ATMOSPHERE_SUN_LIGHT_OFFSET as u64,
        &[directional_light::B_ATMOSPHERE_SUN_LIGHT_MASK],
    );
    write(
        &mut mem,
        C_SUN + directional_light::ATMOSPHERE_SUN_LIGHT_INDEX as u64,
        &0i32.to_le_bytes(),
    );

    // 1B. Moon UDirectionalLightComponent (AtmosphereSunLightIndex = 1, higher raw intensity to prove index 0 wins!)
    for (i, v) in q_sun.iter().enumerate() {
        write(
            &mut mem,
            C_MOON + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + (i * 8) as u64,
            &v.to_le_bytes(),
        );
    }
    write_f32(&mut mem, C_MOON + light_component_base::INTENSITY as u64, 99.0);
    write(
        &mut mem,
        C_MOON + light_component_base::B_AFFECTS_WORLD_OFFSET as u64,
        &[light_component_base::B_AFFECTS_WORLD_MASK],
    );
    write(
        &mut mem,
        C_MOON + directional_light::B_ATMOSPHERE_SUN_LIGHT_OFFSET as u64,
        &[directional_light::B_ATMOSPHERE_SUN_LIGHT_MASK],
    );
    write(
        &mut mem,
        C_MOON + directional_light::ATMOSPHERE_SUN_LIGHT_INDEX as u64,
        &1i32.to_le_bytes(),
    );

    // 2. USkyLightComponent
    write_f32(&mut mem, C_SKY + sky_light::INTENSITY as u64, 1.35);
    write(&mut mem, C_SKY + sky_light::LIGHT_COLOR as u64, &[255, 220, 180, 255]);
    write(
        &mut mem,
        C_SKY + light_component_base::B_AFFECTS_WORLD_OFFSET as u64,
        &[light_component_base::B_AFFECTS_WORLD_MASK],
    );
    write_linear(
        &mut mem,
        C_SKY + sky_light::LOWER_HEMISPHERE_COLOR as u64,
        [0.12, 0.14, 0.16, 1.0],
    );

    // 3. USkyAtmosphereComponent
    write_f32(&mut mem, C_ATMO + sky_atmosphere::BOTTOM_RADIUS as u64, 6360.0);
    write_f32(&mut mem, C_ATMO + sky_atmosphere::ATMOSPHERE_HEIGHT as u64, 60.0);
    write_f32(
        &mut mem,
        C_ATMO + sky_atmosphere::RAYLEIGH_SCATTERING_SCALE as u64,
        0.0331,
    );
    write_f32(&mut mem, C_ATMO + sky_atmosphere::MIE_SCATTERING_SCALE as u64, 0.0042);
    write_f32(&mut mem, C_ATMO + sky_atmosphere::MIE_ANISOTROPY as u64, 0.82);
    write_linear(
        &mut mem,
        C_ATMO + sky_atmosphere::SKY_LUMINANCE_FACTOR as u64,
        [1.0, 1.05, 1.12, 1.0],
    );
    write_f32(
        &mut mem,
        C_ATMO + sky_atmosphere::AERIAL_PERSPECTIVE_VIEW_DISTANCE_SCALE as u64,
        1.25,
    );

    // 4. UVolumetricCloudComponent
    write_f32(&mut mem, C_CLOUD + volumetric_cloud::LAYER_BOTTOM_ALTITUDE as u64, 1.6);
    write_f32(&mut mem, C_CLOUD + volumetric_cloud::LAYER_HEIGHT as u64, 4.5);
    write_f32(&mut mem, C_CLOUD + volumetric_cloud::TRACING_MAX_DISTANCE as u64, 65.0);
    write_f32(&mut mem, C_CLOUD + volumetric_cloud::PLANET_RADIUS as u64, 6360.0);

    // 5. UExponentialHeightFogComponent
    write_f32(&mut mem, C_FOG + exponential_height_fog::FOG_DENSITY as u64, 0.018);
    write_f32(
        &mut mem,
        C_FOG + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64,
        0.22,
    );
    write_linear(
        &mut mem,
        C_FOG + exponential_height_fog::FOG_INSCATTERING_LUMINANCE as u64,
        [0.45, 0.65, 0.88, 1.0],
    );
    write_f32(&mut mem, C_FOG + exponential_height_fog::FOG_MAX_OPACITY as u64, 0.85);
    write_f32(&mut mem, C_FOG + exponential_height_fog::START_DISTANCE as u64, 500.0);
    write(
        &mut mem,
        C_FOG + exponential_height_fog::B_ENABLE_VOLUMETRIC_FOG as u64,
        &[1],
    );

    // 6. UWaterMeshComponent (translation Z = -14455.2 cm)
    write(
        &mut mem,
        C_WATER + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
        &(-14455.2f64).to_le_bytes(),
    );

    // 7. APostProcessVolume actors (mark A_PP_HIGH as bHidden=true to prove volumes survive bHidden!)
    write(&mut mem, A_PP_HIGH + CLASS_PRIVATE, &CLS_PP.to_le_bytes());
    write(
        &mut mem,
        A_PP_HIGH + l.actor_b_hidden.byte_offset as u64,
        &[l.actor_b_hidden.mask],
    );
    write(
        &mut mem,
        A_PP_HIGH + post_process_volume::B_ENABLED_OFFSET as u64,
        &[post_process_volume::B_ENABLED_MASK | post_process_volume::B_UNBOUND_MASK],
    );
    write_f32(&mut mem, A_PP_HIGH + post_process_volume::PRIORITY as u64, 10.0);
    write_f32(&mut mem, A_PP_HIGH + post_process_volume::BLEND_WEIGHT as u64, 1.0);
    write_f32(
        &mut mem,
        A_PP_HIGH + post_process_volume::SETTINGS as u64 + post_process_settings::AUTO_EXPOSURE_BIAS as u64,
        0.30,
    );
    write_f32(
        &mut mem,
        A_PP_HIGH + post_process_volume::GLOBAL_EXPOSURE_COMPENSATION_OFFSET as u64,
        0.15,
    );
    write_f32(
        &mut mem,
        A_PP_HIGH + post_process_volume::SETTINGS as u64 + post_process_settings::FILM_SLOPE as u64,
        0.88,
    );

    // Lower priority volume that must NOT win over A_PP_HIGH
    write(&mut mem, A_PP_LOW + CLASS_PRIVATE, &CLS_PP.to_le_bytes());
    write(
        &mut mem,
        A_PP_LOW + post_process_volume::B_ENABLED_OFFSET as u64,
        &[post_process_volume::B_ENABLED_MASK | post_process_volume::B_UNBOUND_MASK],
    );
    write_f32(&mut mem, A_PP_LOW + post_process_volume::PRIORITY as u64, 1.0);
    write_f32(&mut mem, A_PP_LOW + post_process_volume::BLEND_WEIGHT as u64, 1.0);
    write_f32(
        &mut mem,
        A_PP_LOW + post_process_volume::SETTINGS as u64 + post_process_settings::AUTO_EXPOSURE_BIAS as u64,
        -3.0,
    );

    // Camera view family
    header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60, 1);
    write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
    write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
    let matrices = VIEW + VIEW_MATRICES;
    for offset in [0, 40, VIEW_MATRIX + 120] {
        write(&mut mem, matrices + offset, &1.0f64.to_le_bytes());
    }

    let classes = ComponentClasses {
        exe_base: 0,
        scene: 0,
        statics: 0,
        ism: 0,
        skeletal: 0,
        light: 0,
        directional_light: CLS_DIR,
        sky_light: CLS_SKY,
        sky_atmosphere: CLS_ATMO,
        volumetric_cloud: CLS_CLOUD,
        exponential_height_fog: CLS_FOG,
        post_process_volume: CLS_PP,
        landscape: 0,
        landscape_collision: 0,
        water_mesh: CLS_WATER,
        water_body_ocean: 0,
        water_body: 0,
        water_body_actor: 0,
        shooter_character: 0,
    };

    let mut scratch = LiveSceneScratch::default();
    let submission = loop {
        match scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY) {
            Ok(sub) => break sub,
            Err("discovering_scene") => continue,
            Err(e) => panic!("unexpected capture error: {e}"),
        }
    };

    let sl = submission.scene_lighting;
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_SUN));
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT));
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_SKY_ATMOSPHERE));
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD));
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_HEIGHT_FOG));
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_POST_PROCESS));
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL));

    assert_eq!(
        sl.sun_atmosphere_index, 0,
        "primary sun (index 0) must beat moon (index 1)"
    );
    assert!((sl.sun_dir[2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4);
    assert!((sl.sun_intensity - 11.4).abs() < 1e-3);
    assert!((sl.sun_source_angle_deg - 0.72).abs() < 1e-4);
    assert!((sl.sky_intensity - 1.35).abs() < 1e-4);
    assert!((sl.atmosphere_bottom_radius_km - 6360.0).abs() < 1e-3);
    assert!((sl.atmosphere_height_km - 60.0).abs() < 1e-3);
    assert!((sl.cloud_bottom_km - 1.6).abs() < 1e-4);
    assert!((sl.cloud_height_km - 4.5).abs() < 1e-4);
    assert!((sl.fog_density - 0.018).abs() < 1e-5);
    assert!((sl.fog_height_falloff - 0.22).abs() < 1e-4);
    assert_eq!(sl.volumetric_fog_enabled, 1);
    assert!(
        (sl.exposure_ev100 - 0.45).abs() < 1e-4,
        "expected 0.30 + 0.15 = 0.45 EV100"
    );
    assert!((sl.water_level_z - (-14455.2)).abs() < 0.1);

    // Live time-of-day update on next frame (no topology rebuild!) must immediately observe new fog & exposure.
    write_f32(&mut mem, C_FOG + exponential_height_fog::FOG_DENSITY as u64, 0.042);
    write_f32(
        &mut mem,
        A_PP_HIGH + post_process_volume::GLOBAL_EXPOSURE_COMPENSATION_OFFSET as u64,
        0.55,
    );
    let sub2 = scratch
        .capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY)
        .expect("second capture");
    assert!(!scratch.topology_rebuilt);
    assert!((sub2.scene_lighting.fog_density - 0.042).abs() < 1e-5);
    assert!((sub2.scene_lighting.exposure_ev100 - 0.85).abs() < 1e-4);
}

#[test]
fn prefers_ocean_water_mesh_outdoor_fog_and_positive_cloud_bottom() {
    const BASE: u64 = 0x10_0000;
    const LEVEL: u64 = BASE + 0x1000;
    const ACTORS: u64 = BASE + 0x2000;
    const LEVELS: u64 = BASE + 0x2100;
    const FAMILY: u64 = BASE + 0x2200;
    const VIEW: u64 = BASE + 0x3000;
    const SCENE: u64 = BASE + 0x4000;

    const CLS_CLOUD: u64 = BASE + 0x5000;
    const CLS_FOG: u64 = BASE + 0x5100;
    const CLS_WATER_MESH: u64 = BASE + 0x5200;
    const CLS_WATER_BODY: u64 = BASE + 0x5300;

    const A_CLOUD_ZERO: u64 = BASE + 0x6000;
    const A_CLOUD_REAL: u64 = BASE + 0x6400;
    const A_FOG_CAVE: u64 = BASE + 0x6800;
    const A_FOG_OUTDOOR: u64 = BASE + 0x6C00;
    const A_OCEAN: u64 = BASE + 0x7000;
    const A_RIVER: u64 = BASE + 0x7400;

    const C_CLOUD_ZERO: u64 = BASE + 0x8000;
    const C_CLOUD_REAL: u64 = BASE + 0x9000;
    const C_FOG_CAVE: u64 = BASE + 0xA000;
    const C_FOG_OUTDOOR: u64 = BASE + 0xB000;
    const C_OCEAN: u64 = BASE + 0xC000;
    const C_RIVER: u64 = BASE + 0xD000;

    let mut mem = vec![0u8; 0x1_0000];
    let l = CLIENT_98_15_LAYOUT;
    let write = |buf: &mut [u8], addr: u64, bytes: &[u8]| {
        let off = (addr - BASE) as usize;
        buf[off..off + bytes.len()].copy_from_slice(bytes);
    };
    let write_f32 = |buf: &mut [u8], addr: u64, v: f32| write(buf, addr, &v.to_le_bytes());
    let header = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
        write(buf, addr, &data.to_le_bytes());
        write(buf, addr + 8, &num.to_le_bytes());
        write(buf, addr + 12, &num.to_le_bytes());
    };

    write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
    header(&mut mem, BASE + l.world_levels as u64, LEVELS, 1);
    write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
    write(&mut mem, LEVEL + l.level_owning_world as u64, &BASE.to_le_bytes());

    // Order deliberately places zero-altitude cloud BEFORE real cloud, cave 1.0 fog BEFORE
    // outdoor 0.025 fog, and inland river (-5000 cm) AFTER ocean (-14455.2 cm).
    let actor_list = [A_CLOUD_ZERO, A_CLOUD_REAL, A_FOG_CAVE, A_FOG_OUTDOOR, A_OCEAN, A_RIVER];
    header(&mut mem, LEVEL + l.level_actors as u64, ACTORS, actor_list.len() as u32);
    for (i, &a) in actor_list.iter().enumerate() {
        write(&mut mem, ACTORS + (i * 8) as u64, &a.to_le_bytes());
    }
    for (actor, comp, cls) in [
        (A_CLOUD_ZERO, C_CLOUD_ZERO, CLS_CLOUD),
        (A_CLOUD_REAL, C_CLOUD_REAL, CLS_CLOUD),
        (A_FOG_CAVE, C_FOG_CAVE, CLS_FOG),
        (A_FOG_OUTDOOR, C_FOG_OUTDOOR, CLS_FOG),
        (A_OCEAN, C_OCEAN, CLS_WATER_MESH),
        (A_RIVER, C_RIVER, CLS_WATER_BODY),
    ] {
        write(&mut mem, actor + l.actor_root_component as u64, &comp.to_le_bytes());
        write(&mut mem, comp + CLASS_PRIVATE, &cls.to_le_bytes());
        write(
            &mut mem,
            comp + l.scene_b_visible.byte_offset as u64,
            &[l.scene_b_visible.mask],
        );
    }

    // Cloud 0 has unset LayerBottomAltitude=0.0; Cloud 1 has 1.5 km.
    write_f32(
        &mut mem,
        C_CLOUD_ZERO + volumetric_cloud::LAYER_BOTTOM_ALTITUDE as u64,
        0.0,
    );
    write_f32(&mut mem, C_CLOUD_ZERO + volumetric_cloud::LAYER_HEIGHT as u64, 2.7);
    write_f32(
        &mut mem,
        C_CLOUD_REAL + volumetric_cloud::LAYER_BOTTOM_ALTITUDE as u64,
        1.5,
    );
    write_f32(&mut mem, C_CLOUD_REAL + volumetric_cloud::LAYER_HEIGHT as u64, 3.0);

    // Fog 0 is cave/underwater density=1.0; Fog 1 is outdoor atmosphere density=0.025.
    write_f32(&mut mem, C_FOG_CAVE + exponential_height_fog::FOG_DENSITY as u64, 1.0);
    write_f32(
        &mut mem,
        C_FOG_CAVE + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64,
        1.0,
    );
    write_f32(
        &mut mem,
        C_FOG_OUTDOOR + exponential_height_fog::FOG_DENSITY as u64,
        0.025,
    );
    write_f32(
        &mut mem,
        C_FOG_OUTDOOR + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64,
        0.2,
    );

    // Ocean UWaterMeshComponent at -14455.2 cm; inland river UWaterBodyComponent at -5000.0 cm.
    write(
        &mut mem,
        C_OCEAN + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
        &(-14455.2f64).to_le_bytes(),
    );
    write(
        &mut mem,
        C_RIVER + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
        &(-5000.0f64).to_le_bytes(),
    );

    header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60, 1);
    write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
    write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
    for offset in [0, 40, VIEW_MATRIX + 120] {
        write(&mut mem, VIEW + VIEW_MATRICES + offset, &1.0f64.to_le_bytes());
    }

    let classes = ComponentClasses {
        exe_base: 0,
        scene: 0,
        statics: 0,
        ism: 0,
        skeletal: 0,
        light: 0,
        directional_light: 0,
        sky_light: 0,
        sky_atmosphere: 0,
        volumetric_cloud: CLS_CLOUD,
        exponential_height_fog: CLS_FOG,
        post_process_volume: 0,
        landscape: 0,
        landscape_collision: 0,
        water_mesh: CLS_WATER_MESH,
        water_body_ocean: 0,
        water_body: CLS_WATER_BODY,
        water_body_actor: 0,
        shooter_character: 0,
    };

    let mut scratch = LiveSceneScratch::default();
    let sub = loop {
        match scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY) {
            Ok(sub) => break sub,
            Err("discovering_scene") => continue,
            Err(e) => panic!("unexpected capture error: {e}"),
        }
    };

    let sl = sub.scene_lighting;
    assert!(
        (sl.cloud_bottom_km - 1.5).abs() < 1e-4,
        "positive cloud_bottom_km must beat 0.0"
    );
    assert!(
        (sl.fog_density - 0.025).abs() < 1e-5,
        "outdoor fog 0.025 must beat cave fog 1.0"
    );
    assert!(
        (sl.water_level_z - (-14455.2)).abs() < 0.1,
        "ocean -14455.2 must beat river -5000.0"
    );
}

#[test]
fn water_body_ocean_and_lower_water_body_beat_water_zone_mesh_at_minus_5000_and_extracts_fog_origin_z() {
    // Pure resolver proof covering all combinations:
    // 1. AWaterZone's UWaterMeshComponent at -5000.0 + UWaterBodyOceanComponent at -14455.2 -> -14455.2.
    assert_eq!(
        resolve_ocean_water_level_z(Some(-14455.2), Some(-5000.0), Some(-5000.0), Some(-5000.0)),
        Some(-14455.2)
    );
    // 2. Even without explicit WaterBodyOcean class, UWaterMeshComponent at -5000.0 + UWaterBodyComponent at -14455.2 -> -14455.2.
    assert_eq!(
        resolve_ocean_water_level_z(None, Some(-14455.2), Some(-5000.0), None),
        Some(-14455.2)
    );
    // 3. UWaterMeshComponent at -14455.2 + inland river UWaterBodyComponent at -5000.0 -> -14455.2.
    assert_eq!(
        resolve_ocean_water_level_z(None, Some(-5000.0), Some(-14455.2), None),
        Some(-14455.2)
    );

    // Full synthetic UWorld proof: AWaterZone (WaterMesh at -5000.0 cm) + hidden AWaterBodyOcean
    // actor with hidden UWaterBodyOceanComponent at -14455.2 cm + UExponentialHeightFogComponent
    // at ComponentToWorld.Z = -14455.2 cm (plus a denser secondary fog at 0.1).
    const BASE: u64 = 0x20_0000;
    const LEVEL: u64 = BASE + 0x1000;
    const ACTORS: u64 = BASE + 0x2000;
    const LEVELS: u64 = BASE + 0x2100;
    const FAMILY: u64 = BASE + 0x2200;
    const VIEW: u64 = BASE + 0x3000;
    const SCENE: u64 = BASE + 0x4000;

    const CLS_WATER_MESH: u64 = BASE + 0x5000;
    const CLS_WATER_OCEAN: u64 = BASE + 0x5100;
    const CLS_WATER_BODY_ACTOR: u64 = BASE + 0x5200;
    const CLS_FOG: u64 = BASE + 0x5300;

    const A_ZONE: u64 = BASE + 0x6000;
    const A_OCEAN_HIDDEN: u64 = BASE + 0x6600;
    const A_FOG_DENSE: u64 = BASE + 0x6C00;
    const A_FOG_MAIN: u64 = BASE + 0x7200;

    const C_WATER_MESH: u64 = BASE + 0x8000;
    const C_WATER_OCEAN: u64 = BASE + 0x9000;
    const C_FOG_DENSE: u64 = BASE + 0xA000;
    const C_FOG_MAIN: u64 = BASE + 0xB000;

    let mut mem = vec![0u8; 0x1_0000];
    let l = CLIENT_98_15_LAYOUT;
    let write = |buf: &mut [u8], addr: u64, bytes: &[u8]| {
        let off = (addr - BASE) as usize;
        buf[off..off + bytes.len()].copy_from_slice(bytes);
    };
    let write_f32 = |buf: &mut [u8], addr: u64, v: f32| write(buf, addr, &v.to_le_bytes());
    let header = |buf: &mut [u8], addr: u64, data: u64, num: u32| {
        write(buf, addr, &data.to_le_bytes());
        write(buf, addr + 8, &num.to_le_bytes());
        write(buf, addr + 12, &num.to_le_bytes());
    };

    write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
    header(&mut mem, BASE + l.world_levels as u64, LEVELS, 1);
    write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
    write(&mut mem, LEVEL + l.level_owning_world as u64, &BASE.to_le_bytes());

    let actors = [A_ZONE, A_OCEAN_HIDDEN, A_FOG_DENSE, A_FOG_MAIN];
    header(&mut mem, LEVEL + l.level_actors as u64, ACTORS, actors.len() as u32);
    for (i, &a) in actors.iter().enumerate() {
        write(&mut mem, ACTORS + (i * 8) as u64, &a.to_le_bytes());
    }

    // AWaterZone -> visible UWaterMeshComponent at -5000.0 cm (inland/zone reference Z!).
    write(
        &mut mem,
        A_ZONE + l.actor_root_component as u64,
        &C_WATER_MESH.to_le_bytes(),
    );
    write(&mut mem, C_WATER_MESH + CLASS_PRIVATE, &CLS_WATER_MESH.to_le_bytes());
    write(
        &mut mem,
        C_WATER_MESH + l.scene_b_visible.byte_offset as u64,
        &[l.scene_b_visible.mask],
    );
    write(
        &mut mem,
        C_WATER_MESH + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
        &(-5000.0f64).to_le_bytes(),
    );

    // Hidden AWaterBodyOcean actor -> WaterBodyComponent (+0x4B0) marked bHiddenInGame=true at -14455.2 cm!
    write(
        &mut mem,
        A_OCEAN_HIDDEN + CLASS_PRIVATE,
        &CLS_WATER_BODY_ACTOR.to_le_bytes(),
    );
    write(
        &mut mem,
        A_OCEAN_HIDDEN + l.actor_b_hidden.byte_offset as u64,
        &[l.actor_b_hidden.mask],
    );
    write(
        &mut mem,
        A_OCEAN_HIDDEN + water::WATER_BODY_COMPONENT as u64,
        &C_WATER_OCEAN.to_le_bytes(),
    );
    write(&mut mem, C_WATER_OCEAN + CLASS_PRIVATE, &CLS_WATER_OCEAN.to_le_bytes());
    write(
        &mut mem,
        C_WATER_OCEAN + l.scene_b_hidden_in_game.byte_offset as u64,
        &[l.scene_b_hidden_in_game.mask],
    );
    write(
        &mut mem,
        C_WATER_OCEAN + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
        &(-14455.2f64).to_le_bytes(),
    );

    // Dense local fog (0.1) vs main sky fog (0.02) at ComponentToWorld.Z = -14455.2 cm.
    for (actor, comp, density, origin_z) in [
        (A_FOG_DENSE, C_FOG_DENSE, 0.1f32, -5000.0f64),
        (A_FOG_MAIN, C_FOG_MAIN, 0.02f32, -14455.2f64),
    ] {
        write(&mut mem, actor + l.actor_root_component as u64, &comp.to_le_bytes());
        write(&mut mem, comp + CLASS_PRIVATE, &CLS_FOG.to_le_bytes());
        write(
            &mut mem,
            comp + l.scene_b_visible.byte_offset as u64,
            &[l.scene_b_visible.mask],
        );
        write_f32(&mut mem, comp + exponential_height_fog::FOG_DENSITY as u64, density);
        write_f32(
            &mut mem,
            comp + exponential_height_fog::FOG_HEIGHT_FALLOFF as u64,
            0.118275,
        );
        write(
            &mut mem,
            comp + scene_component::COMPONENT_TO_WORLD_NON_REFLECTED as u64 + 48,
            &origin_z.to_le_bytes(),
        );
    }

    header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60, 1);
    write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
    write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
    for offset in [0, 40, VIEW_MATRIX + 120] {
        write(&mut mem, VIEW + VIEW_MATRICES + offset, &1.0f64.to_le_bytes());
    }

    let classes = ComponentClasses {
        exe_base: 0,
        scene: 0,
        statics: 0,
        ism: 0,
        skeletal: 0,
        light: 0,
        directional_light: 0,
        sky_light: 0,
        sky_atmosphere: 0,
        volumetric_cloud: 0,
        exponential_height_fog: CLS_FOG,
        post_process_volume: 0,
        landscape: 0,
        landscape_collision: 0,
        water_mesh: CLS_WATER_MESH,
        water_body_ocean: CLS_WATER_OCEAN,
        water_body: 0,
        water_body_actor: CLS_WATER_BODY_ACTOR,
        shooter_character: 0,
    };

    let mut scratch = LiveSceneScratch::default();
    let sub = loop {
        match scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY) {
            Ok(sub) => break sub,
            Err("discovering_scene") => continue,
            Err(e) => panic!("unexpected capture error: {e}"),
        }
    };

    let sl = sub.scene_lighting;
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL));
    assert!(
        (sl.water_level_z - (-14455.2)).abs() < 0.1,
        "hidden UWaterBodyOceanComponent (-14455.2) must beat AWaterZone WaterMesh (-5000.0), got {}",
        sl.water_level_z
    );
    assert!(
        (sub.water_level_z - (-14455.2)).abs() < 0.1,
        "submission.water_level_z must be -14455.2, got {}",
        sub.water_level_z
    );
    assert!(sl.has_flag(SCENE_LIGHTING_HAS_FOG_ORIGIN_Z));
    assert!(
        (sl.fog_density - 0.02).abs() < 1e-5,
        "clearer outdoor fog (0.02) must beat dense localized fog (0.10), got {}",
        sl.fog_density
    );
    assert!(
        (sl.fog_origin_z_cm - (-14455.2)).abs() < 0.2,
        "fog_origin_z_cm must extract ComponentToWorld.Z (-14455.2), got {}",
        sl.fog_origin_z_cm
    );
}

#[test]
fn initial_discovery_uses_fast_slice_and_steady_streaming_stays_350us() {
    let mut scratch = LiveSceneScratch::default();
    assert_eq!(scratch.discovery_slice(), DISCOVERY_SLICE);
    scratch.discovery_started = Some(Instant::now());
    assert_eq!(scratch.discovery_slice(), INITIAL_DISCOVERY_SLICE);
    scratch.discovery_started = None;
    assert_eq!(scratch.discovery_slice(), DISCOVERY_SLICE);
}

#[cfg(windows)]
#[test]
fn live_reader_rejects_unmapped_addresses() {
    assert_eq!(crate::RawProcessMemory.read_u64(0x1_0000), None);
    let live = 0xbeef_u64;
    assert_eq!(crate::RawProcessMemory.read_u64(&live as *const u64 as u64), Some(live));
}
