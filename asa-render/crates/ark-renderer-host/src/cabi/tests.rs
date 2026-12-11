//! C-ABI surface tests (handshake, null/OOB fail-closed, live ingress, ASE parity round-trip).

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
            scene_lighting: LiveSceneLightingPod::default(),
        };
        let submit = |s: &LiveWorldSubmission| ark_host_submit_world(raw, core::ptr::from_ref(s).cast());
        assert_eq!(submit(&snapshot), ARK_HOST_OK);
        let mut receipt = HostTelemetry::default();
        assert_eq!(ark_host_render_frame(raw, &mut receipt), HOST_ERR_PRESENT_UNAVAILABLE);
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

#[test]
fn interop_cabi_validates_nulls_magic_and_zero_luid_fail_closed() {
    let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
    config.mode = HOST_LIVE_INGRESS;
    let mut raw = core::ptr::null_mut();
    unsafe {
        assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
        assert_eq!(
            ark_host_configure_interop(core::ptr::null_mut(), core::ptr::null()),
            ARK_HOST_ERR_NULL_PTR
        );
        assert_eq!(
            ark_host_query_vk_luid(raw, core::ptr::null_mut()),
            ARK_HOST_ERR_NULL_PTR
        );
        let mut desc = ArkHostInteropDescC {
            magic: 0xDEAD_BEEF,
            abi_version: INTEROP_ABI_VERSION,
            d3d_adapter_luid: 0,
            resize_epoch: 1,
            width: 1920,
            height: 1080,
            backbuffer_count: 2,
            backbuffer_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
            slate_handle: 0x100,
            slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
            slate_blend_mode: 2,
            timeline_fence_handle: 0x200,
            timeline_initial_value: 0,
            backbuffer_handles: [0x300, 0x301, 0, 0],
        };
        assert_eq!(ark_host_configure_interop(raw, &desc), ARK_HOST_ERR_ABI_MISMATCH);
        desc.magic = INTEROP_ABI_MAGIC;
        assert_eq!(ark_host_configure_interop(raw, &desc), ARK_HOST_ERR_LUID_MISMATCH);
        assert_eq!(ark_host_teardown_interop(raw), ARK_HOST_OK);
        assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
    }
}

#[test]
fn update_camera_validates_null_nan_and_updates_live_mailbox() {
    let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
    config.mode = HOST_LIVE_INGRESS;
    let mut raw = core::ptr::null_mut();
    unsafe {
        assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
        assert_eq!(
            ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
            ARK_HOST_OK
        );
        assert_eq!(
            ark_host_update_camera(core::ptr::null_mut(), core::ptr::null(), 1.0),
            ARK_HOST_ERR_NULL_PTR
        );
        assert_eq!(
            ark_host_update_camera(raw, core::ptr::null(), 1.0),
            ARK_HOST_ERR_NULL_PTR
        );
        let mut cam = CameraSnapshot {
            origin: [1.0, 2.0, 3.0],
            projection: [0.0; 16],
            view: [0.0; 16],
        };
        assert_eq!(ark_host_update_camera(raw, &cam, 42.5), ARK_HOST_OK);
        cam.origin[0] = f64::NAN;
        assert_eq!(ark_host_update_camera(raw, &cam, 42.5), ARK_HOST_ERR_INVALID_ARG);
        assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
    }
}

#[test]
fn last_pass_gpu_ms_getter_validates_nulls_and_reports_zero_before_first_frame() {
    let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
    config.mode = HOST_LIVE_INGRESS;
    let mut raw = core::ptr::null_mut();
    unsafe {
        assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
        let mut out = [9.0f32; 6];
        assert_eq!(
            ark_host_last_pass_gpu_ms(core::ptr::null(), out.as_mut_ptr()),
            ARK_HOST_ERR_NULL_PTR
        );
        assert_eq!(
            ark_host_last_pass_gpu_ms(raw, core::ptr::null_mut()),
            ARK_HOST_ERR_NULL_PTR
        );
        assert_eq!(ark_host_last_pass_gpu_ms(raw, out.as_mut_ptr()), ARK_HOST_OK);
        assert_eq!(out, [0.0f32; 6]);
        assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
    }
}

#[test]
fn dump_parity_audit_cabi_roundtrips_live_scene_lighting_and_lints() {
    use ark_render_lint::audit::RenderParityAudit;
    use ark_render_lint::rules::lint_audit;
    use ark_ue_bridge::host_abi::{
        SCENE_LIGHTING_HAS_HEIGHT_FOG, SCENE_LIGHTING_HAS_POST_PROCESS, SCENE_LIGHTING_HAS_SKY_LIGHT,
        SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD, SCENE_LIGHTING_HAS_WATER_LEVEL,
    };

    let mut config = ArkHostConfigC::new(EngineFlavor::AsaUe58, 1920, 1080, false);
    config.mode = HOST_LIVE_INGRESS;
    let mut raw = core::ptr::null_mut();
    unsafe {
        assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
        assert_eq!(
            ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
            ARK_HOST_OK
        );
        let snapshot = LiveWorldSubmission {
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
            ism: (&[][..]).into(),
            landscapes: (&[][..]).into(),
            exe_base: 0,
            water_level_z: -14455.2,
            has_water_level: 1,
            _pad2: 0,
            scene_lighting: LiveSceneLightingPod {
                present_flags: SCENE_LIGHTING_HAS_SUN
                    | SCENE_LIGHTING_HAS_SKY_LIGHT
                    | SCENE_LIGHTING_HAS_VOLUMETRIC_CLOUD
                    | SCENE_LIGHTING_HAS_HEIGHT_FOG
                    | SCENE_LIGHTING_HAS_POST_PROCESS
                    | SCENE_LIGHTING_HAS_WATER_LEVEL,
                sun_dir: [0.412, -0.585, 0.699],
                sun_intensity: 11.4,
                sun_color: [1.0, 0.94, 0.84],
                sky_intensity: 1.35,
                fog_density: 0.018,
                fog_height_falloff: 0.22,
                cloud_bottom_km: 1.6,
                cloud_height_km: 4.5,
                exposure_ev100: 0.45,
                water_level_z: -14455.2,
                ..Default::default()
            },
        };
        assert_eq!(
            ark_host_submit_world(raw, core::ptr::from_ref(&snapshot).cast()),
            ARK_HOST_OK
        );
        assert_eq!(
            ark_host_dump_parity_audit(core::ptr::null_mut(), core::ptr::null(), 0),
            ARK_HOST_ERR_NULL_PTR
        );

        let out_path = std::env::temp_dir().join("ark_host_cabi_parity_audit.json");
        let path_str = out_path.to_string_lossy().into_owned();
        let cutover_pod = LiveCutoverAuditPod {
            abi_version: HOST_ABI_VERSION,
            slate_rt_mode: ark_ue_bridge::host_abi::CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
            slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
            redirect_hits: 32,
            interop_errors: 0,
            ..Default::default()
        };
        assert_eq!(ark_host_set_cutover_audit(raw, &cutover_pod), ARK_HOST_OK);
        assert_eq!(
            ark_host_dump_parity_audit(raw, path_str.as_ptr(), path_str.len()),
            ARK_HOST_OK
        );
        let parsed = RenderParityAudit::from_file(&out_path).expect("valid audit JSON");
        assert!((parsed.scene_lighting.ue_truth.sun_intensity - 11.4).abs() < 1e-3);
        assert!((parsed.scene_lighting.ue_truth.exposure_ev100 - 0.45).abs() < 1e-3);
        assert!((parsed.scene_lighting.ue_truth.water_level_z - (-14455.2)).abs() < 0.1);
        assert!((parsed.scene_lighting.vulkan_uniforms.sun_intensity - 11.4).abs() < 1e-3);
        assert!((parsed.scene_lighting.vulkan_uniforms.sky_intensity - 1.35).abs() < 1e-3);
        assert!((parsed.scene_lighting.vulkan_uniforms.fog_density - 0.018).abs() < 1e-5);
        assert!((parsed.scene_lighting.vulkan_uniforms.cloud_bottom_km - 1.6).abs() < 1e-3);
        assert!((parsed.scene_lighting.vulkan_uniforms.cloud_height_km - 4.5).abs() < 1e-3);
        assert!((parsed.scene_lighting.vulkan_uniforms.exposure_ev100 - 0.45).abs() < 1e-3);
        assert!((parsed.scene_lighting.vulkan_uniforms.water_level_z - (-14455.2)).abs() < 0.1);
        assert_eq!(parsed.cutover.slate_draws_redirected, 32);
        let lint = lint_audit(&parsed);
        assert!(
            !lint.diagnostics.iter().any(|d| d.code == "E006"),
            "expected 0 E006 lighting drift errors once LiveSceneLightingPod drives LiveFrameParams, got: {:?}",
            lint.diagnostics
        );
        assert!(
            !lint.diagnostics.iter().any(|d| d.code == "E007"),
            "expected 0 E007 Slate errors with DedicatedRgba8Redirect cutover audit, got: {:?}",
            lint.diagnostics
        );
        let _ = std::fs::remove_file(&out_path);
        assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
    }
}

#[test]
fn ase_parity_cabi_roundtrips_materials_textures_landscape_skinning_and_audit() {
    use ark_render_lint::audit::{ChannelStatus, RenderParityAudit, WeightmapSource};

    let mut config = ArkHostConfigC::new(EngineFlavor::AseUe45, 1920, 1080, false);
    config.mode = HOST_LIVE_INGRESS;
    let mut raw = core::ptr::null_mut();
    unsafe {
        assert_eq!(ark_host_create(&config, &mut raw), ARK_HOST_OK);
        assert_eq!(
            ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
            ARK_HOST_OK
        );

        let mut tex_bytes = Vec::new();
        tex_bytes.extend_from_slice(&[200u8, 150, 100, 255].repeat(4)); // 0..16 albedo
        tex_bytes.extend_from_slice(&[128u8, 128, 255, 255].repeat(4)); // 16..32 normal
        tex_bytes.extend_from_slice(&[255u8, 128, 0, 255].repeat(4)); // 32..48 orm
        tex_bytes.extend_from_slice(&[255u8, 0, 0, 0].repeat(16)); // 48..112 weightmap

        let textures = [
            AseTextureMipPod {
                texture_ptr: 0x7101,
                byte_offset: 0,
                byte_len: 16,
                size_x: 2,
                size_y: 2,
                mip_size_x: 2,
                mip_size_y: 2,
                pixel_format: 37,
                srgb: 1,
                ..Default::default()
            },
            AseTextureMipPod {
                texture_ptr: 0x7102,
                byte_offset: 16,
                byte_len: 16,
                size_x: 2,
                size_y: 2,
                mip_size_x: 2,
                mip_size_y: 2,
                pixel_format: 37,
                compression_settings: 1,
                ..Default::default()
            },
            AseTextureMipPod {
                texture_ptr: 0x7103,
                byte_offset: 32,
                byte_len: 16,
                size_x: 2,
                size_y: 2,
                mip_size_x: 2,
                mip_size_y: 2,
                pixel_format: 37,
                compression_settings: 2,
                ..Default::default()
            },
            AseTextureMipPod {
                texture_ptr: 0x7104,
                byte_offset: 48,
                byte_len: 64,
                size_x: 4,
                size_y: 4,
                mip_size_x: 4,
                mip_size_y: 4,
                pixel_format: 37,
                ..Default::default()
            },
        ];
        let materials = [AseMaterialPbrPod {
            material_ptr: 0x8101,
            albedo_texture_ptr: 0x7101,
            normal_texture_ptr: 0x7102,
            orm_texture_ptr: 0x7103,
            roughness_scalar: 0.42,
            param_flags: ASE_MAT_IS_INSTANCE | ASE_MAT_HAS_ROUGHNESS_SCALAR,
            ..Default::default()
        }];
        let layers = [AseLandscapeLayerPod {
            layer_info_ptr: 0x9101,
            weightmap_texture_ptr: 0x7104,
            debug_color: [0.85, 0.72, 0.30, 1.0],
            texture_index: 0,
            texture_channel: 0,
            ..Default::default()
        }];
        let surfaces = [AseLandscapeSurfacePod {
            component_ptr: 0x9201,
            material_ptr: 0x8101,
            section_base_x: 1,
            section_base_y: 2,
            component_size_quads: 3,
            subsection_size_quads: 3,
            num_subsections: 1,
            layer_offset: 0,
            layer_count: 1,
            weightmap_texture_count: 1,
            weightmap_texture_ptrs: [0x7104, 0, 0, 0, 0, 0, 0, 0],
            ..Default::default()
        }];
        let bones = [AseBoneMatrixPod::IDENTITY; 2];
        let skins = [AseSkeletalSkinningPod {
            component_ptr: 0x9301,
            skeletal_mesh_ptr: 0x9401,
            bone_matrix_offset: 0,
            bone_matrix_count: 2,
            source_kind: ASE_SKEL_BONE_SRC_SPACE_BASES,
            has_inv_bind_matrices: 1,
            visible: 1,
            ..Default::default()
        }];
        let lods = [AseSkeletalLod0Pod {
            skeletal_mesh_ptr: 0x9401,
            ..Default::default()
        }];
        let skel_pods = [SkeletalMeshPod {
            component_ptr: 0x9301,
            skinned_asset_ptr: 0x9401,
            visible: 1,
            ..Default::default()
        }];

        let parity = LiveWorldParitySubmission {
            base: LiveWorldSubmission {
                abi_version: HOST_ABI_VERSION,
                _pad: 0,
                world: WorldSnapshotHeader {
                    world_ptr: 0x1001,
                    scene_ptr: 0x1002,
                    time_seconds: 5.0,
                    ..Default::default()
                },
                camera: CameraSnapshot {
                    origin: [0.0; 3],
                    projection: [0.0; 16],
                    view: [0.0; 16],
                },
                statics: (&[][..]).into(),
                ism: (&[][..]).into(),
                skeletal: skel_pods.as_slice().into(),
                lights: (&[][..]).into(),
                landscapes: (&[][..]).into(),
                exe_base: 0x14000_0000,
                water_level_z: -140.0,
                has_water_level: 1,
                _pad2: 0,
                scene_lighting: LiveSceneLightingPod::default(),
            },
            parity_magic: ASE_PARITY_MAGIC,
            parity_version: ASE_PARITY_VERSION,
            materials: materials.as_slice().into(),
            textures: textures.as_slice().into(),
            texture_bytes: tex_bytes.as_slice().into(),
            landscape_surfaces: surfaces.as_slice().into(),
            landscape_layers: layers.as_slice().into(),
            skeletal_skins: skins.as_slice().into(),
            skeletal_bones: bones.as_slice().into(),
            skeletal_lods: lods.as_slice().into(),
        };

        assert_eq!(ark_host_submit_ase_parity(raw, &parity), ARK_HOST_OK);
        let mut tel = HostTelemetry::default();
        assert_eq!(ark_host_get_telemetry(raw, &mut tel), ARK_HOST_OK);
        assert_eq!(tel.engine_flavor, EngineFlavor::AseUe45 as u32);
        assert_eq!(tel.frame_index, 1);
        assert_eq!(tel.input_skeletal_instances, 1);

        let out_path = std::env::temp_dir().join("ark_host_ase_parity_cabi_audit.json");
        let path_str = out_path.to_string_lossy().into_owned();
        assert_eq!(
            ark_host_dump_parity_audit(raw, path_str.as_ptr(), path_str.len()),
            ARK_HOST_OK
        );
        let parsed = RenderParityAudit::from_file(&out_path).expect("valid ASE parity audit");
        assert_eq!(parsed.engine_version, "UE 4.5 (ARK ASE)");
        assert_eq!(parsed.materials.len(), 1);
        assert_eq!(parsed.materials[0].albedo_status, ChannelStatus::Mapped);
        assert_eq!(parsed.materials[0].normal_status, ChannelStatus::Mapped);
        assert_eq!(parsed.materials[0].orm_status, ChannelStatus::Mapped);
        assert_eq!(parsed.landscape.len(), 1);
        assert_eq!(parsed.landscape[0].weightmap_source, WeightmapSource::RealUeWeightmap);

        let _ = std::fs::remove_file(&out_path);
        assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
    }
}

#[test]
fn ase_parity_cabi_rejects_null_bad_magic_and_oob_fail_closed() {
    let mut live_cfg = ArkHostConfigC::new(EngineFlavor::AseUe45, 1920, 1080, false);
    live_cfg.mode = HOST_LIVE_INGRESS;
    let standalone_cfg = ArkHostConfigC::new(EngineFlavor::AseUe45, 1280, 720, false);
    let mut live_handle = core::ptr::null_mut();
    let mut standalone_handle = core::ptr::null_mut();

    unsafe {
        assert_eq!(ark_host_create(&live_cfg, &mut live_handle), ARK_HOST_OK);
        assert_eq!(ark_host_create(&standalone_cfg, &mut standalone_handle), ARK_HOST_OK);
        assert_eq!(
            ark_host_toggle_subsystem(live_handle, SubsystemId::Renderer3D as u8, 1),
            ARK_HOST_OK
        );

        // Null pointers rejected
        assert_eq!(
            ark_host_submit_ase_parity(core::ptr::null_mut(), core::ptr::null()),
            ARK_HOST_ERR_NULL_PTR
        );
        assert_eq!(
            ark_host_submit_ase_parity(live_handle, core::ptr::null()),
            ARK_HOST_ERR_NULL_PTR
        );

        let mut parity = LiveWorldParitySubmission {
            base: LiveWorldSubmission {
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
                ism: (&[][..]).into(),
                skeletal: (&[][..]).into(),
                lights: (&[][..]).into(),
                landscapes: (&[][..]).into(),
                exe_base: 0,
                water_level_z: 0.0,
                has_water_level: 0,
                _pad2: 0,
                scene_lighting: LiveSceneLightingPod::default(),
            },
            parity_magic: ASE_PARITY_MAGIC,
            parity_version: ASE_PARITY_VERSION,
            materials: (&[][..]).into(),
            textures: (&[][..]).into(),
            texture_bytes: (&[][..]).into(),
            landscape_surfaces: (&[][..]).into(),
            landscape_layers: (&[][..]).into(),
            skeletal_skins: (&[][..]).into(),
            skeletal_bones: (&[][..]).into(),
            skeletal_lods: (&[][..]).into(),
        };

        // Standalone handle rejected
        assert_eq!(
            ark_host_submit_ase_parity(standalone_handle, &parity),
            ARK_HOST_ERR_INVALID_ARG
        );

        // Bad magic / bad version / bad base abi_version rejected with ABI_MISMATCH
        parity.parity_magic = 0xDEAD_BEEF;
        assert_eq!(
            ark_host_submit_ase_parity(live_handle, &parity),
            ARK_HOST_ERR_ABI_MISMATCH
        );
        parity.parity_magic = ASE_PARITY_MAGIC;

        parity.parity_version = 2;
        assert_eq!(
            ark_host_submit_ase_parity(live_handle, &parity),
            ARK_HOST_ERR_ABI_MISMATCH
        );
        parity.parity_version = ASE_PARITY_VERSION;

        parity.base.abi_version = HOST_ABI_VERSION + 1;
        assert_eq!(
            ark_host_submit_ase_parity(live_handle, &parity),
            ARK_HOST_ERR_ABI_MISMATCH
        );
        parity.base.abi_version = HOST_ABI_VERSION;

        // Null slice data with non-zero length rejected
        parity.materials = LiveSlice {
            data: core::ptr::null(),
            len: 1,
        };
        assert_eq!(
            ark_host_submit_ase_parity(live_handle, &parity),
            ARK_HOST_ERR_INVALID_ARG
        );
        parity.materials = (&[][..]).into();

        // OOB texture byte offset/len rejected
        let oob_tex = [AseTextureMipPod {
            texture_ptr: 0x100,
            byte_offset: 0,
            byte_len: 16,
            size_x: 2,
            size_y: 2,
            mip_size_x: 2,
            mip_size_y: 2,
            pixel_format: 37,
            ..Default::default()
        }];
        parity.textures = oob_tex.as_slice().into();
        assert_eq!(
            ark_host_submit_ase_parity(live_handle, &parity),
            ARK_HOST_ERR_INVALID_ARG
        );
        parity.textures = (&[][..]).into();

        // OOB skeletal bone slice rejected
        let oob_skin = [AseSkeletalSkinningPod {
            component_ptr: 0x200,
            bone_matrix_offset: 1,
            bone_matrix_count: 2,
            ..Default::default()
        }];
        parity.skeletal_skins = oob_skin.as_slice().into();
        assert_eq!(
            ark_host_submit_ase_parity(live_handle, &parity),
            ARK_HOST_ERR_INVALID_ARG
        );

        // Confirm no rejected call incremented frame_index
        let mut tel = HostTelemetry::default();
        assert_eq!(ark_host_get_telemetry(live_handle, &mut tel), ARK_HOST_OK);
        assert_eq!(tel.frame_index, 0);

        assert_eq!(ark_host_destroy(standalone_handle), ARK_HOST_OK);
        assert_eq!(ark_host_destroy(live_handle), ARK_HOST_OK);
    }
}

#[test]
fn poisoned_host_mutex_recovers_without_permanent_panic() {
    let mut cfg = ArkHostConfigC::new(EngineFlavor::AseUe45, 1920, 1080, false);
    cfg.mode = HOST_LIVE_INGRESS;
    let mut raw = core::ptr::null_mut();
    unsafe {
        assert_eq!(ark_host_create(&cfg, &mut raw), ARK_HOST_OK);
        assert_eq!(
            ark_host_toggle_subsystem(raw, SubsystemId::Renderer3D as u8, 1),
            ARK_HOST_OK
        );

        // Simulate a transient panic (e.g. wgpu OOM) while holding both locks.
        let h = &*raw;
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _g = h.state.lock().unwrap();
            panic!("simulated transient wgpu OOM");
        }));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _p = h.pending_live.lock().unwrap();
            panic!("simulated transient mailbox panic");
        }));
        assert!(h.state.is_poisoned());
        assert!(h.pending_live.is_poisoned());

        // Subsequent C-ABI calls must recover cleanly instead of returning ARK_HOST_ERR_PANIC (-99).
        let cutover = LiveCutoverAuditPod {
            abi_version: HOST_ABI_VERSION,
            slate_rt_mode: ark_ue_bridge::host_abi::CUTOVER_SLATE_MODE_DEDICATED_RGBA8,
            slate_dxgi_format: ark_swapchain_interop::dxgi_format::R8G8B8A8_UNORM,
            redirect_hits: 1,
            ..Default::default()
        };
        assert_eq!(ark_host_set_cutover_audit(raw, &cutover), ARK_HOST_OK);

        let cam = CameraSnapshot {
            origin: [1.0, 2.0, 3.0],
            projection: [0.0; 16],
            view: [0.0; 16],
        };
        assert_eq!(ark_host_update_camera(raw, &cam, 2.0), ARK_HOST_OK);

        let mut tel = HostTelemetry::default();
        assert_eq!(ark_host_get_telemetry(raw, &mut tel), ARK_HOST_OK);
        assert_eq!(
            ark_host_render_interop_frame(raw, 0, 0, 0, &mut tel),
            HOST_ERR_PRESENT_UNAVAILABLE
        );
        assert_eq!(ark_host_teardown_interop(raw), ARK_HOST_OK);
        assert_eq!(ark_host_destroy(raw), ARK_HOST_OK);
    }
}
