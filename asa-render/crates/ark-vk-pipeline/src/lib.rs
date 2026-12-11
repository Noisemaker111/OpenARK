//! Standalone Vulkan 1.3 real-shader pipeline & pass executor (`ark-vk-pipeline`).
//!
//! Translates Track 26 D3D12 PSO manifests and Track 27 `ark-dxil-vk` SPIR-V shaders into
//! Vulkan 1.3 dynamic-rendering graphics and compute pipelines with persistent `VkPipelineCache`,
//! per-pass GPU timestamps, RGBA8 PNG / RGBA32F readback, and `ark-render-lint E010` verification.

pub mod abi;
pub mod async_compute;
pub mod cache;
pub mod capture_replay;
pub mod device;
pub mod executor;
pub mod live_bridge;
pub mod manifest;
pub mod pass_router;
pub mod pso_map;
pub mod readback;
pub mod replay;
pub mod selftest;
mod selftest_compute;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    use ark_dxil_vk::difftest::{FIXTURE_CS_RAW_RC, FIXTURE_PS_MAT, FIXTURE_VS_MAT};
    use ark_dxil_vk::translator::{translate_dxil, TranslateOptions};
    use ash::vk;

    use crate::cache::{validate_vk_pipeline_cache_header, PsoCacheKey};
    use crate::device::DriverIdentity;
    use crate::manifest::{
        parse_rts0_blob, BlendManifest, CaptureManifest, DepthStencilManifest, DxgiFormatRef, ManifestPso,
        ManifestPsoKind, ParsedRootParam, RasterizerManifest, SampleDescManifest, StencilOpFaceManifest,
    };
    use crate::pso_map::{
        d3d12_blend_op_to_vk, d3d12_blend_to_vk, d3d12_compare_func_to_vk, d3d12_cull_mode_to_vk,
        d3d12_fill_mode_to_vk, d3d12_primitive_topology_to_vk, d3d12_sample_count_to_vk, d3d12_stencil_op_to_vk,
        d3d12_topology_type_to_vk, d3d12_write_mask_to_vk, dxgi_to_vk_format, translate_depth_stencil,
        translate_rasterizer, translate_rt_blend, DeviceOptionalFeatures, TranslatedComputePso, TranslatedGraphicsPso,
    };
    use crate::readback::{rgba32f_to_rgba8, verify_png_e010, write_rgba32f_buffer, write_rgba8_png};
    use crate::selftest::{run_selftest, SelftestOptions};

    #[test]
    fn pso_map_translates_all_d3d12_fixed_function_states() {
        // DXGI -> VkFormat coverage
        assert_eq!(dxgi_to_vk_format(2).unwrap(), vk::Format::R32G32B32A32_SFLOAT);
        assert_eq!(dxgi_to_vk_format(10).unwrap(), vk::Format::R16G16B16A16_SFLOAT);
        assert_eq!(dxgi_to_vk_format(24).unwrap(), vk::Format::A2B10G10R10_UNORM_PACK32);
        assert_eq!(dxgi_to_vk_format(26).unwrap(), vk::Format::B10G11R11_UFLOAT_PACK32);
        assert_eq!(dxgi_to_vk_format(28).unwrap(), vk::Format::R8G8B8A8_UNORM);
        assert_eq!(dxgi_to_vk_format(29).unwrap(), vk::Format::R8G8B8A8_SRGB);
        assert_eq!(dxgi_to_vk_format(40).unwrap(), vk::Format::D32_SFLOAT);
        assert_eq!(dxgi_to_vk_format(20).unwrap(), vk::Format::D32_SFLOAT_S8_UINT);
        assert_eq!(dxgi_to_vk_format(45).unwrap(), vk::Format::D24_UNORM_S8_UINT);
        assert_eq!(dxgi_to_vk_format(87).unwrap(), vk::Format::B8G8R8A8_UNORM);
        assert_eq!(dxgi_to_vk_format(91).unwrap(), vk::Format::B8G8R8A8_SRGB);
        assert_eq!(dxgi_to_vk_format(98).unwrap(), vk::Format::BC7_UNORM_BLOCK);
        assert!(dxgi_to_vk_format(9999).is_err());

        // Blend factors, ops, write masks
        assert_eq!(d3d12_blend_to_vk(1).unwrap(), vk::BlendFactor::ZERO);
        assert_eq!(d3d12_blend_to_vk(5).unwrap(), vk::BlendFactor::SRC_ALPHA);
        assert_eq!(d3d12_blend_to_vk(6).unwrap(), vk::BlendFactor::ONE_MINUS_SRC_ALPHA);
        assert_eq!(d3d12_blend_to_vk(14).unwrap(), vk::BlendFactor::CONSTANT_COLOR);
        assert_eq!(d3d12_blend_op_to_vk(1).unwrap(), vk::BlendOp::ADD);
        assert_eq!(d3d12_blend_op_to_vk(3).unwrap(), vk::BlendOp::REVERSE_SUBTRACT);
        assert_eq!(d3d12_blend_op_to_vk(5).unwrap(), vk::BlendOp::MAX);
        assert_eq!(
            d3d12_write_mask_to_vk(0x5),
            vk::ColorComponentFlags::R | vk::ColorComponentFlags::B
        );

        let rt_blend = translate_rt_blend(&crate::manifest::RenderTargetBlendManifest {
            blend_enable: true,
            src_blend: 5,
            dest_blend: 6,
            blend_op: 1,
            src_blend_alpha: 2,
            dest_blend_alpha: 6,
            blend_op_alpha: 1,
            write_mask: 0x0F,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(rt_blend.blend_enable, vk::TRUE);
        assert_eq!(rt_blend.src_color_blend_factor, vk::BlendFactor::SRC_ALPHA);
        assert_eq!(rt_blend.dst_color_blend_factor, vk::BlendFactor::ONE_MINUS_SRC_ALPHA);

        // Rasterizer
        assert_eq!(d3d12_fill_mode_to_vk(2).unwrap(), vk::PolygonMode::LINE);
        assert_eq!(d3d12_fill_mode_to_vk(3).unwrap(), vk::PolygonMode::FILL);
        assert_eq!(d3d12_cull_mode_to_vk(1).unwrap(), vk::CullModeFlags::NONE);
        assert_eq!(d3d12_cull_mode_to_vk(2).unwrap(), vk::CullModeFlags::FRONT);
        assert_eq!(d3d12_cull_mode_to_vk(3).unwrap(), vk::CullModeFlags::BACK);

        let ras = translate_rasterizer(&RasterizerManifest {
            fill_mode: 2,
            cull_mode: 3,
            front_ccw: true,
            depth_bias: -1.5,
            depth_bias_clamp: 0.01,
            slope_scaled_depth_bias: -2.0,
            depth_clip_enable: false,
            conservative_raster: 0,
        })
        .unwrap();
        assert_eq!(ras.polygon_mode, vk::PolygonMode::LINE);
        assert_eq!(ras.cull_mode, vk::CullModeFlags::BACK);
        assert_eq!(ras.front_face, vk::FrontFace::COUNTER_CLOCKWISE);
        assert_eq!(ras.depth_clamp_enable, vk::TRUE);
        assert_eq!(ras.depth_bias_enable, vk::TRUE);
        assert_eq!(ras.depth_bias_constant_factor, -1.5);
        assert_eq!(ras.depth_bias_slope_factor, -2.0);

        // Depth-stencil (UE5 reversed-Z GREATER_EQUAL + stencil replace)
        assert_eq!(d3d12_compare_func_to_vk(7).unwrap(), vk::CompareOp::GREATER_OR_EQUAL);
        assert_eq!(d3d12_stencil_op_to_vk(3).unwrap(), vk::StencilOp::REPLACE);
        let ds = translate_depth_stencil(&DepthStencilManifest {
            depth_enable: true,
            depth_write_mask: 1,
            depth_func: 7,
            stencil_enable: true,
            stencil_read_mask: 0x0F,
            stencil_write_mask: 0xF0,
            depth_bounds_test_enable: true,
            front_face: Some(StencilOpFaceManifest {
                fail_op: 1,
                depth_fail_op: 2,
                pass_op: 3,
                func: 3,
            }),
            back_face: None,
        })
        .unwrap();
        assert_eq!(ds.depth_test_enable, vk::TRUE);
        assert_eq!(ds.depth_write_enable, vk::TRUE);
        assert_eq!(ds.depth_compare_op, vk::CompareOp::GREATER_OR_EQUAL);
        assert_eq!(ds.stencil_test_enable, vk::TRUE);
        assert_eq!(ds.front.pass_op, vk::StencilOp::REPLACE);
        assert_eq!(ds.front.compare_mask, 0x0F);
        assert_eq!(ds.front.write_mask, 0xF0);

        // Topology & MSAA
        assert_eq!(
            d3d12_topology_type_to_vk(3).unwrap(),
            vk::PrimitiveTopology::TRIANGLE_LIST
        );
        assert_eq!(
            d3d12_primitive_topology_to_vk(5).unwrap(),
            vk::PrimitiveTopology::TRIANGLE_STRIP
        );
        assert_eq!(d3d12_sample_count_to_vk(4).unwrap(), vk::SampleCountFlags::TYPE_4);
        assert!(d3d12_sample_count_to_vk(3).is_err());
    }

    #[test]
    fn manifest_json_roundtrip_and_dynamic_rendering_pso_translation() {
        let json = r#"{
          "schema_version": 1,
          "frame_index": 7,
          "world_active": true,
          "summary": { "total_passes": 1, "total_draws": 1, "unique_shaders": 2, "unique_psos": 1 },
          "shaders": [
            { "sha256": "aaaa", "path": "shaders/aaaa.dxil", "format": "dxil", "stage": "VS", "shader_model": "vs_6_0" },
            { "sha256": "bbbb", "path": "shaders/bbbb.dxil", "format": "dxil", "stage": "PS", "shader_model": "ps_6_0" }
          ],
          "root_signatures": [],
          "psos": [
            {
              "pso_hash": "pso_gbuffer_0",
              "kind": "graphics",
              "root_signature_sha256": null,
              "shaders": { "VS": "aaaa", "PS": "bbbb" },
              "rt_formats": [
                { "dxgi": 10, "name": "R16G16B16A16_FLOAT" },
                { "dxgi": 28, "name": "R8G8B8A8_UNORM" }
              ],
              "dsv_format": { "dxgi": 20, "name": "D32_FLOAT_S8X24_UINT" },
              "sample_desc": { "count": 1, "quality": 0 },
              "blend": {
                "alpha_to_coverage": false,
                "independent_blend": false,
                "rt0_blend_enable": true,
                "rt0_src_blend": 5,
                "rt0_dest_blend": 6,
                "rt0_blend_op": 1,
                "rt0_src_blend_alpha": 2,
                "rt0_dest_blend_alpha": 1,
                "rt0_blend_op_alpha": 1,
                "rt0_write_mask": 15
              },
              "rasterizer": {
                "fill_mode": 3,
                "cull_mode": 3,
                "front_ccw": false,
                "depth_bias": 0.0,
                "depth_bias_clamp": 0.0,
                "slope_scaled_depth_bias": 0.0,
                "depth_clip_enable": true,
                "conservative_raster": 0
              },
              "depth_stencil": {
                "depth_enable": true,
                "depth_write_mask": 1,
                "depth_func": 7,
                "stencil_enable": false,
                "depth_bounds_test_enable": false
              }
            }
          ],
          "passes": []
        }"#;

        let manifest: CaptureManifest = serde_json::from_str(json).expect("parse Track 26 JSON");
        assert_eq!(manifest.psos.len(), 1);
        let pso_rec = &manifest.psos[0];

        let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
        let ps = translate_dxil(
            FIXTURE_PS_MAT,
            &TranslateOptions {
                descriptor_set_offset: 1,
                ..TranslateOptions::default()
            },
        )
        .unwrap();

        let gfx =
            TranslatedGraphicsPso::from_manifest(pso_rec, &vs, Some(&ps), None, None).expect("translate graphics PSO");
        assert_eq!(
            gfx.color_attachment_formats,
            vec![vk::Format::R16G16B16A16_SFLOAT, vk::Format::R8G8B8A8_UNORM]
        );
        assert_eq!(gfx.depth_attachment_format, vk::Format::D32_SFLOAT_S8_UINT);
        assert_eq!(gfx.stencil_attachment_format, vk::Format::D32_SFLOAT_S8_UINT);
        assert_eq!(gfx.color_blend_attachments.len(), 2);
        assert_eq!(gfx.vertex_attributes.len(), 3);
        assert_eq!(gfx.layout_spec.sets.len(), 2);

        // Verify VkGraphicsPipelineCreateInfo chains VkPipelineRenderingCreateInfo with null renderPass.
        gfx.with_vk_create_info(
            &[],
            vk::PipelineLayout::null(),
            &DeviceOptionalFeatures::default(),
            |ci| {
                assert_eq!(ci.render_pass, vk::RenderPass::null());
                assert!(!ci.p_next.is_null());
            },
        );
    }

    #[test]
    fn rts0_embedded_root_signature_maps_push_constants_in_compute_pso() {
        let decoded = parse_rts0_blob(FIXTURE_CS_RAW_RC).expect("decode embedded RTS0");
        assert!(decoded.parameters.iter().any(|p| matches!(
            p,
            ParsedRootParam::Constants32Bit {
                shader_register: 0,
                register_space: 0,
                num_32bit_values: 4,
                ..
            }
        )));

        let cs = translate_dxil(FIXTURE_CS_RAW_RC, &TranslateOptions::default()).unwrap();
        let mut shaders = BTreeMap::new();
        shaders.insert("CS".to_owned(), cs.reflection.sha256.clone());
        let pso_rec = ManifestPso {
            pso_hash: "cs_rc_test".to_owned(),
            kind: ManifestPsoKind::Compute,
            root_signature_sha256: None,
            shaders,
            rt_formats: vec![],
            dsv_format: None,
            sample_desc: Some(SampleDescManifest::default()),
            blend: Some(BlendManifest::default()),
            rasterizer: None,
            depth_stencil: None,
            primitive_topology_type: None,
            sample_mask: None,
        };
        let comp = TranslatedComputePso::from_manifest(&pso_rec, &cs, Some(&decoded)).unwrap();
        assert_eq!(comp.workgroup_size, [8, 1, 1]);
        assert_eq!(comp.layout_spec.push_constant_ranges.len(), 1);
        assert_eq!(comp.layout_spec.push_constant_ranges[0].size, 16);
        assert!(!comp.layout_spec.sets.is_empty());
    }

    #[test]
    fn pipeline_cache_header_validation_rejects_mismatched_driver_uuid() {
        let id = DriverIdentity {
            device_name: "TestGPU".into(),
            api_version: "1.3.0".into(),
            vendor_id: 0x10DE,
            device_id: 0x2484,
            driver_version: 12345,
            pipeline_cache_uuid: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
            pipeline_cache_uuid_hex: "0102030405060708090a0b0c0d0e0f10".into(),
            driver_fingerprint: "10de_2484_00003039_0102030405060708090a0b0c0d0e0f10".into(),
            subgroup_size: 32,
            timestamp_period_ns: 1,
            timestamps_supported: true,
        };
        let mut hdr = vec![0u8; 48];
        hdr[0..4].copy_from_slice(&32u32.to_le_bytes());
        hdr[4..8].copy_from_slice(&1u32.to_le_bytes());
        hdr[8..12].copy_from_slice(&id.vendor_id.to_le_bytes());
        hdr[12..16].copy_from_slice(&id.device_id.to_le_bytes());
        hdr[16..32].copy_from_slice(&id.pipeline_cache_uuid);
        assert!(validate_vk_pipeline_cache_header(&hdr, &id));

        // Flip 1 UUID byte -> must reject!
        let mut bad_uuid = hdr.clone();
        bad_uuid[20] ^= 0xFF;
        assert!(!validate_vk_pipeline_cache_header(&bad_uuid, &id));

        // Truncated blob -> must reject!
        assert!(!validate_vk_pipeline_cache_header(&hdr[..16], &id));

        let key = PsoCacheKey::new("abcdef0123456789", &id);
        assert!(key.disk_stem().contains(&id.pipeline_cache_uuid_hex));
    }

    #[test]
    fn readback_png_and_rgba32f_and_e010_zero_diff() {
        let dir = PathBuf::from(std::env::temp_dir()).join(format!("ark-vk-readback-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let w = 16u32;
        let h = 16u32;
        let pixels: Vec<[f32; 4]> = (0..(w * h))
            .map(|i| {
                let x = (i % w) as f32 / (w as f32);
                let y = (i / w) as f32 / (h as f32);
                [x, y, 0.5, 1.0]
            })
            .collect();
        let rgba8 = rgba32f_to_rgba8(&pixels);
        let p1 = dir.join("ref.png");
        let p2 = dir.join("vk.png");
        let f32p = dir.join("buf.rgba32f");

        write_rgba8_png(&p1, w, h, &rgba8).unwrap();
        write_rgba8_png(&p2, w, h, &rgba8).unwrap();
        let sidecar = write_rgba32f_buffer(&f32p, w, h, &pixels).unwrap();
        assert_eq!(sidecar.byte_size, (w * h * 16) as usize);
        assert_eq!(sidecar.non_finite_values, 0);

        let (summary, _report) = verify_png_e010(&p1, &p2).unwrap();
        assert!(summary.passed);
        assert!(summary.pixel_exact);
        assert_eq!(summary.delta_e_mean, 0.0);
        assert_eq!(summary.ssim, 1.0);

        let _ = fs::remove_dir_all(&dir);
        let _ = DxgiFormatRef {
            dxgi: 28,
            name: "R8G8B8A8_UNORM".into(),
        };
    }

    #[test]
    fn vulkan_13_end_to_end_selftest_passes() {
        let out_dir = PathBuf::from(std::env::temp_dir()).join(format!("ark-vk-pipeline-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&out_dir);

        let report = run_selftest(&SelftestOptions::new(out_dir.clone())).expect("ark-vk-pipeline selftest failed");
        assert_eq!(report.failed_cases, 0, "selftest failures: {report:#?}");
        assert_eq!(report.passed_cases, 8);
        assert!(
            report
                .cases
                .iter()
                .any(|c| c.name == "multipass_rdg_chain_router_e010" && c.passed),
            "expected multipass_rdg_chain_router_e010 selftest case to pass"
        );
        assert!(report.graphics_e010.pixel_exact);
        assert_eq!(report.graphics_e010.delta_e_mean, 0.0);
        assert_eq!(report.graphics_e010.delta_e_max, 0.0);
        assert!(
            (report.graphics_e010.ssim - 1.0).abs() <= 1e-12,
            "expected ssim ~= 1.0, got {}",
            report.graphics_e010.ssim
        );
        assert!(report.warm_cache_stats.pipeline_disk_warm_hits >= 3);

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn persistent_pipeline_cache_warm_restart_zero_cold_compiles() {
        use std::sync::Arc;

        use crate::device::VkDeviceContext;
        use crate::executor::PassExecutor;
        use crate::selftest_compute::case_compute_alu_cbv_sbuf;

        let cache_dir = PathBuf::from(std::env::temp_dir()).join(format!("ark-vk-warm100-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache_dir);
        fs::create_dir_all(&cache_dir).unwrap();

        // Cold startup: compiles the compute pipeline and persists per-PSO +
        // master VkPipelineCache artifacts to disk.
        {
            let ctx = Arc::new(VkDeviceContext::new(None).expect("init Vulkan 1.3 device"));
            let mut exec = PassExecutor::new(Arc::clone(&ctx), &cache_dir).unwrap();
            let report = case_compute_alu_cbv_sbuf(&mut exec).expect("cold compute case");
            assert!(report.passed, "cold case failed: {}", report.detail);
            exec.cache_mut().flush().expect("flush cold cache");
            let stats = exec.cache().stats();
            assert!(
                stats.pipeline_disk_lookups >= 1,
                "cold startup must record a disk lookup"
            );
            assert!(
                stats.pipeline_disk_cold_builds >= 1,
                "first startup is cold by definition"
            );
        }

        // Warm restart (new device context + executor, same cache dir): every
        // per-PSO lookup must be a disk warm hit — 100% hits, 0 cold compiles.
        {
            let ctx = Arc::new(VkDeviceContext::new(None).expect("init Vulkan 1.3 device (warm)"));
            let mut exec = PassExecutor::new(Arc::clone(&ctx), &cache_dir).unwrap();
            let report = case_compute_alu_cbv_sbuf(&mut exec).expect("warm compute case");
            assert!(report.passed, "warm case failed: {}", report.detail);
            let stats = exec.cache().stats();
            assert!(
                stats.master_cache_loaded_bytes >= 32,
                "master VkPipelineCache must reload on warm restart, got {} bytes",
                stats.master_cache_loaded_bytes
            );
            assert_eq!(
                stats.pipeline_disk_cold_builds, 0,
                "warm restart must perform 0 cold pipeline compiles (stats: {stats:?})"
            );
            assert!(
                stats.is_fully_warm(),
                "expected 100% disk hits on warm restart: {stats:?}"
            );
            assert_eq!(stats.disk_hit_ratio, 1.0);
            assert!(stats.pipeline_disk_warm_hits >= 1);
        }

        let _ = fs::remove_dir_all(&cache_dir);
    }
}
