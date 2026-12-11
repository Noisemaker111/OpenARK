//! Standalone DXIL (SM 6.0–6.6) -> Vulkan 1.3 SPIR-V shader translator, pure-Rust
//! container parser/reflection layer, content-addressed SPIR-V cache, and Vulkan 1.3
//! GPU differential test suite.

pub mod cache;
pub mod difftest;
pub mod dxil_container;
pub mod ffi;
pub mod set_remap;
pub mod spirv_opt;
pub mod translator;
pub mod validate;

#[cfg(test)]
mod tests {
    use crate::cache::SpirvDiskCache;
    use crate::difftest::{
        FIXTURE_CS_ALU, FIXTURE_CS_BINDLESS, FIXTURE_CS_RAW_RC, FIXTURE_CS_TEX, FIXTURE_CS_WAVE,
        FIXTURE_MS_CLUSTER, FIXTURE_PS_MAT, FIXTURE_VS_MAT,
    };
    use crate::dxil_container::{
        parse_dxil_container, RootParameterData, ShaderModel, ShaderStage,
    };
    use crate::translator::{
        dxil_spirv_version, translate_dxil, BindingModel, TranslateOptions, VulkanDescriptorKind,
    };
    use crate::validate::{validate_spirv, validate_structural};

    #[test]
    fn dxil_spirv_abi_version_matches() {
        let (maj, min, pat) = dxil_spirv_version();
        assert_eq!((maj, min, pat), (2, 80, 0));
    }

    #[test]
    fn container_parser_reflects_all_real_sm6x_fixtures() {
        let alu = parse_dxil_container(FIXTURE_CS_ALU).expect("parse cs_6_0_alu_cbv_sbuf");
        assert!(alu.is_dxil);
        assert_eq!(alu.stage, ShaderStage::Compute);
        assert_eq!(alu.shader_model, ShaderModel { major: 6, minor: 0 });
        assert_eq!(alu.profile, "cs_6_0");
        assert_eq!(alu.sha256.len(), 64);
        assert!(alu.bitcode_size.unwrap_or(0) > 100);
        assert_eq!(
            alu.psv.as_ref().and_then(|p| p.compute_threads),
            Some([8, 1, 1])
        );

        let raw = parse_dxil_container(FIXTURE_CS_RAW_RC).expect("parse cs_6_2_raw_rootconst");
        assert_eq!(raw.profile, "cs_6_2");
        let rs = raw.root_signature.as_ref().expect("RTS0 present");
        assert!(rs.parameters.iter().any(|p| matches!(
            p.data,
            RootParameterData::Constants32Bit {
                shader_register: 0,
                register_space: 0,
                num_32bit_values: 4
            }
        )));

        let wave = parse_dxil_container(FIXTURE_CS_WAVE).expect("parse cs_6_0_wave_ops");
        assert!(
            wave.feature_names.iter().any(|f| f == "WaveOps"),
            "expected WaveOps feature flag, got {:?}",
            wave.feature_names
        );

        let vs = parse_dxil_container(FIXTURE_VS_MAT).expect("parse vs_6_0_material");
        assert_eq!(vs.stage, ShaderStage::Vertex);
        assert_eq!(vs.inputs.len(), 3);
        assert_eq!(vs.inputs[0].semantic_name, "POSITION");
        assert_eq!(vs.inputs[1].semantic_name, "TEXCOORD");
        assert_eq!(vs.inputs[2].semantic_name, "COLOR");
        assert!(vs.outputs.iter().any(|o| o.semantic_name == "SV_Position"));

        let ps = parse_dxil_container(FIXTURE_PS_MAT).expect("parse ps_6_0_material");
        assert_eq!(ps.stage, ShaderStage::Pixel);
        assert!(ps.outputs.iter().any(|o| o.semantic_name == "SV_Target"));

        let bindless = parse_dxil_container(FIXTURE_CS_BINDLESS).expect("parse cs_6_6_bindless");
        assert_eq!(bindless.profile, "cs_6_6");
        let brs = bindless.root_signature.as_ref().expect("bindless RTS0");
        assert!(brs.cbv_srv_uav_heap_directly_indexed);
        assert!(brs.sampler_heap_directly_indexed);
        assert!(bindless
            .feature_names
            .iter()
            .any(|f| f == "ResourceDescriptorHeapIndexing"));
        assert!(bindless
            .feature_names
            .iter()
            .any(|f| f == "SamplerDescriptorHeapIndexing"));

        let mesh = parse_dxil_container(FIXTURE_MS_CLUSTER).expect("parse ms_6_5_mesh_cluster");
        assert_eq!(mesh.stage, ShaderStage::Mesh);
        assert_eq!(mesh.profile, "ms_6_5");
    }

    #[test]
    fn container_parser_rejects_corrupt_blobs() {
        assert!(parse_dxil_container(b"").is_err());
        assert!(parse_dxil_container(b"NOT_DXBC_HEADER_PADDING_0123456789").is_err());
        let mut truncated = FIXTURE_CS_ALU[..40].to_vec();
        truncated[24..28].copy_from_slice(&(40u32).to_le_bytes());
        assert!(parse_dxil_container(&truncated).is_err());
    }

    #[test]
    fn translate_and_validate_all_fixtures_direct_and_bindless() {
        let fixtures: &[(&str, &[u8])] = &[
            ("cs_6_0_alu_cbv_sbuf", FIXTURE_CS_ALU),
            ("cs_6_2_raw_rootconst", FIXTURE_CS_RAW_RC),
            ("cs_6_0_wave_ops", FIXTURE_CS_WAVE),
            ("cs_6_0_textures_2d_array_3d", FIXTURE_CS_TEX),
            ("vs_6_0_material", FIXTURE_VS_MAT),
            ("ps_6_0_material", FIXTURE_PS_MAT),
            ("cs_6_6_bindless_heap", FIXTURE_CS_BINDLESS),
            ("ms_6_5_mesh_cluster", FIXTURE_MS_CLUSTER),
        ];

        for &(name, bytes) in fixtures {
            let direct = translate_dxil(bytes, &TranslateOptions::default())
                .unwrap_or_else(|e| panic!("direct translation failed for {name}: {e}"));
            let structural = validate_structural(&direct.spirv);
            assert!(
                structural.valid,
                "structural validation failed for {name}: {:?}",
                structural.message
            );
            let full = validate_spirv(&direct.spirv, false);
            assert!(
                full.valid,
                "SPIR-V validation failed for {name} ({}): {:?}",
                full.validator, full.message
            );

            // Also verify VKD3D-Proton bindless translation mode validates cleanly.
            let bindless_opts = TranslateOptions {
                binding_model: BindingModel::BindlessVkd3d,
                ..TranslateOptions::default()
            };
            let bindless = translate_dxil(bytes, &bindless_opts)
                .unwrap_or_else(|e| panic!("bindless translation failed for {name}: {e}"));
            let bval = validate_spirv(&bindless.spirv, false);
            assert!(
                bval.valid,
                "bindless SPIR-V validation failed for {name} ({}): {:?}",
                bval.validator, bval.message
            );
        }

        // Verify root-constant promotion to push constants on cs_6_2_raw_rootconst.
        let raw = translate_dxil(FIXTURE_CS_RAW_RC, &TranslateOptions::default()).unwrap();
        assert_eq!(raw.push_constant_words, 4);
        assert!(raw
            .bindings
            .iter()
            .any(|b| b.vk_descriptor == VulkanDescriptorKind::PushConstants));
    }

    #[test]
    fn on_disk_spirv_cache_hits_and_recovers_from_corruption() {
        let dir = std::env::temp_dir().join(format!("ark-dxil-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = SpirvDiskCache::open(&dir).expect("open cache");
        let opts = TranslateOptions::default();

        let (first, hit1) = cache.get_or_translate(FIXTURE_CS_ALU, &opts).unwrap();
        assert!(!hit1);
        assert_eq!(cache.stats().misses, 1);
        assert_eq!(cache.stats().hits, 0);

        let (second, hit2) = cache.get_or_translate(FIXTURE_CS_ALU, &opts).unwrap();
        assert!(hit2);
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(first.spirv, second.spirv);
        assert_eq!(first.reflection.sha256, second.reflection.sha256);

        // Corrupt the cached .spv file and confirm automatic rebuild on next lookup.
        let key = SpirvDiskCache::cache_key(FIXTURE_CS_ALU, &opts);
        let (spv_path, _) = cache.entry_paths(&key);
        std::fs::write(&spv_path, b"CORRUPT").unwrap();

        let (third, hit3) = cache.get_or_translate(FIXTURE_CS_ALU, &opts).unwrap();
        assert!(!hit3);
        assert_eq!(third.spirv, first.spirv);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vulkan_optimized_difftest_value_exact_on_lavapipe_or_gpu() {
        let report = crate::difftest::run_difftest_optimized(None).expect("optimized difftest");
        assert_eq!(report.failed_cases, 0, "optimized difftest failures: {report:#?}");
        assert_eq!(report.passed_cases, 7);
    }

    #[test]
    fn vulkan_difftest_passes_on_lavapipe_or_gpu() {
        let report = crate::difftest::run_difftest(None).expect("run_difftest failed");
        assert_eq!(report.failed_cases, 0, "difftest failures: {report:#?}");
        assert_eq!(report.passed_cases, 7);
    }
}
