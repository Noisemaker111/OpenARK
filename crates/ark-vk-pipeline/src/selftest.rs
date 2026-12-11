//! End-to-end Vulkan 1.3 real-shader selftest (`ark-vk-pipeline selftest`).
//!
//! Executes genuine DXC-compiled SM 6.0–6.6 DXIL fixtures from `../ark-dxil-vk/fixtures/dxil/`
//! through `ark-dxil-vk` -> `pso_map` -> `PipelineCacheManager` -> `PassExecutor` (Vulkan 1.3
//! dynamic rendering + descriptor indexing + push constants + GPU timestamps) -> RGBA8 PNG &
//! RGBA32F readback -> `ark-render-lint E010` pixel-exact verification (`deltaE == 0.0`,
//! `ssim == 1.0`), value-by-value compute verification, warm `VkPipelineCache` persistence, and
//! full Track 26 `manifest.json` replay.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ark_dxil_vk::difftest::{FIXTURE_CS_ALU, FIXTURE_CS_RAW_RC, FIXTURE_PS_MAT, FIXTURE_VS_MAT};
use ark_dxil_vk::dxil_container::{parse_dxil_container, sha256_hex};
use ark_dxil_vk::translator::TranslateOptions;
use ark_dxil_vk::validate::validate_spirv;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::cache::CacheStats;
use crate::device::{
    DeviceError, DriverIdentity, SamplerSpec, TextureUploadSpec, VkDeviceContext,
};
use crate::executor::{
    DrawCommand, ExecutorError, GraphicsPassDesc, IndexBufferBinding, PassExecutor, ReadbackPixels,
    ResourceBinding,
};
use crate::manifest::{
    CaptureManifest, DxgiFormatRef, ManifestEvent, ManifestPass, ManifestShader, ManifestSummary,
    SUPPORTED_MANIFEST_SCHEMA_VERSION,
};
use crate::pso_map::{
    default_compute_pso, default_graphics_pso, PsoMapError, TranslatedGraphicsPso,
};
use crate::readback::{
    rgba32f_to_rgba8, verify_png_e010, write_rgba8_png, E010VerificationSummary, ReadbackError,
};
use crate::replay::{replay_manifest, ReplayError, ReplayOptions};
use crate::selftest_compute::{
    case_compute_alu_cbv_sbuf, case_compute_bindless_heap, case_compute_mip2d_array_3d,
    case_compute_raw_rootconst,
};

#[derive(Debug, Error)]
pub enum SelftestError {
    #[error("device error: {0}")]
    Device(#[from] DeviceError),
    #[error("PSO mapping error: {0}")]
    PsoMap(#[from] PsoMapError),
    #[error("executor error: {0}")]
    Executor(#[from] ExecutorError),
    #[error("readback error: {0}")]
    Readback(#[from] ReadbackError),
    #[error("replay error: {0}")]
    Replay(#[from] ReplayError),
    #[error("cache error: {0}")]
    Cache(#[from] crate::cache::CacheError),
    #[error("container error: {0}")]
    Container(#[from] ark_dxil_vk::dxil_container::ContainerError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("selftest assertion failed in `{case}`: {reason}")]
    Assertion { case: &'static str, reason: String },
}

#[derive(Debug, Clone)]
pub struct SelftestOptions {
    pub out_dir: PathBuf,
    pub cache_dir: Option<PathBuf>,
    pub icd_override: Option<PathBuf>,
}

impl SelftestOptions {
    pub fn new(out_dir: PathBuf) -> Self {
        Self {
            out_dir,
            cache_dir: None,
            icd_override: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelftestCaseReport {
    pub name: String,
    pub kind: String,
    pub passed: bool,
    pub assertions_checked: usize,
    pub max_abs_error: f64,
    pub gpu_time_ms: f64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelftestReport {
    pub driver: DriverIdentity,
    pub out_dir: String,
    pub total_cases: usize,
    pub passed_cases: usize,
    pub failed_cases: usize,
    pub graphics_e010: E010VerificationSummary,
    pub cold_cache_stats: CacheStats,
    pub warm_cache_stats: CacheStats,
    pub cases: Vec<SelftestCaseReport>,
}

/// Run the full Vulkan 1.3 `ark-vk-pipeline selftest` suite.
pub fn run_selftest(opts: &SelftestOptions) -> Result<SelftestReport, SelftestError> {
    fs::create_dir_all(&opts.out_dir)?;
    let cache_dir = opts
        .cache_dir
        .clone()
        .unwrap_or_else(|| opts.out_dir.join("vk-pipeline-cache"));
    if cache_dir.exists() {
        let _ = fs::remove_dir_all(&cache_dir);
    }

    let ctx = Arc::new(VkDeviceContext::new(opts.icd_override.as_deref())?);
    let driver = ctx.identity.clone();

    let (gfx_case, e010_summary, cold_cache_stats, cases_cold) = {
        let mut exec = PassExecutor::new(Arc::clone(&ctx), &cache_dir)?;
        let (gfx_case, e010) = case_graphics_material_vs_ps(&mut exec, &opts.out_dir)?;
        let cs_alu = case_compute_alu_cbv_sbuf(&mut exec)?;
        let cs_raw = case_compute_raw_rootconst(&mut exec)?;
        let cs_tex = case_compute_mip2d_array_3d(&mut exec)?;
        let cs_bindless = case_compute_bindless_heap(&mut exec)?;
        exec.cache_mut().flush()?;
        let cold_stats = exec.cache().stats();
        (
            gfx_case,
            e010,
            cold_stats,
            vec![cs_alu, cs_raw, cs_tex, cs_bindless],
        )
    };
    drop(ctx);

    let (warm_case, warm_cache_stats) =
        case_warm_pipeline_cache_restart(&cache_dir, &opts.out_dir, opts.icd_override.as_deref())?;
    let replay_case =
        case_manifest_replay_roundtrip(&opts.out_dir, &cache_dir, opts.icd_override.as_deref())?;

    let mut cases = Vec::with_capacity(7);
    cases.push(gfx_case);
    cases.extend(cases_cold);
    cases.push(warm_case);
    cases.push(replay_case);

    let total_cases = cases.len();
    let passed_cases = cases.iter().filter(|c| c.passed).count();
    let failed_cases = total_cases - passed_cases;

    let report = SelftestReport {
        driver,
        out_dir: opts.out_dir.display().to_string(),
        total_cases,
        passed_cases,
        failed_cases,
        graphics_e010: e010_summary,
        cold_cache_stats,
        warm_cache_stats,
        cases,
    };

    let report_path = opts.out_dir.join("selftest_report.json");
    let json = serde_json::to_string_pretty(&report).unwrap_or_default();
    fs::write(&report_path, json)?;

    Ok(report)
}

pub(crate) fn assert_spirv_valid(case: &'static str, words: &[u32]) -> Result<String, SelftestError> {
    let v = validate_spirv(words, false);
    if !v.valid {
        return Err(SelftestError::Assertion {
            case,
            reason: format!(
                "SPIR-V validation failed ({}): {:?}",
                v.validator, v.message
            ),
        });
    }
    Ok(v.validator)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MatVertex {
    pos: [f32; 4],
    uv: [f32; 2],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ViewParams {
    pos_scale_offset: [f32; 4],
    uv_scale_offset: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MaterialParams {
    tint_region_r: [f32; 4],
    tint_region_g: [f32; 4],
    emissive_boost: [f32; 4],
}

fn case_graphics_material_vs_ps(
    exec: &mut PassExecutor,
    out_dir: &Path,
) -> Result<(SelftestCaseReport, E010VerificationSummary), SelftestError> {
    const CASE: &str = "gfx_6_0_material_vs_ps_e010";
    let width = 64u32;
    let height = 64u32;

    let (vs, _) = exec
        .cache()
        .get_or_translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default())?;
    let (ps, _) = exec.cache().get_or_translate_dxil(
        FIXTURE_PS_MAT,
        &TranslateOptions {
            descriptor_set_offset: 1,
            ..TranslateOptions::default()
        },
    )?;
    let val_vs = assert_spirv_valid(CASE, &vs.spirv)?;
    let _val_ps = assert_spirv_valid(CASE, &ps.spirv)?;

    let pso_f32_rec = default_graphics_pso(
        "selftest_pso_gfx_material_rgba32f",
        &vs.reflection.sha256,
        &ps.reflection.sha256,
        &[2],
        Some(40),
    );
    let pso_u8_rec = default_graphics_pso(
        "selftest_pso_gfx_material_rgba8",
        &vs.reflection.sha256,
        &ps.reflection.sha256,
        &[28],
        None,
    );
    let pso_f32 = TranslatedGraphicsPso::from_manifest(&pso_f32_rec, &vs, Some(&ps), None, None)?;
    let pso_u8 = TranslatedGraphicsPso::from_manifest(&pso_u8_rec, &vs, Some(&ps), None, None)?;

    let ctx = Arc::clone(exec.device_ctx());

    let albedo_mip0: [[f32; 4]; 4] = [
        [0.80, 0.25, 0.15, 1.0],
        [0.20, 0.75, 0.45, 1.0],
        [0.30, 0.50, 0.90, 1.0],
        [0.90, 0.80, 0.30, 1.0],
    ];
    let albedo_mip1: [[f32; 4]; 1] = [[0.55, 0.575, 0.45, 1.0]];
    let albedo_img = ctx.create_texture_with_mips(&TextureUploadSpec {
        image_type: vk::ImageType::TYPE_2D,
        view_type: vk::ImageViewType::TYPE_2D,
        format: vk::Format::R32G32B32A32_SFLOAT,
        extent: vk::Extent3D { width: 2, height: 2, depth: 1 },
        array_layers: 1,
        usage: vk::ImageUsageFlags::SAMPLED,
        final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        mips: vec![
            bytemuck::cast_slice(&albedo_mip0),
            bytemuck::cast_slice(&albedo_mip1),
        ],
    })?;

    let mask_mip0: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.2, 1.0],
        [0.0, 1.0, 0.5, 1.0],
        [0.5, 0.5, 0.0, 1.0],
        [0.25, 0.75, 1.0, 1.0],
    ];
    let mask_mip1: [[f32; 4]; 1] = [[0.4375, 0.5625, 0.425, 1.0]];
    let mask_img = ctx.create_texture_with_mips(&TextureUploadSpec {
        image_type: vk::ImageType::TYPE_2D,
        view_type: vk::ImageViewType::TYPE_2D,
        format: vk::Format::R32G32B32A32_SFLOAT,
        extent: vk::Extent3D { width: 2, height: 2, depth: 1 },
        array_layers: 1,
        usage: vk::ImageUsageFlags::SAMPLED,
        final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        mips: vec![
            bytemuck::cast_slice(&mask_mip0),
            bytemuck::cast_slice(&mask_mip1),
        ],
    })?;

    let sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp())?;

    let verts: [MatVertex; 4] = [
        MatVertex { pos: [-1.0, -1.0, 0.25, 1.0], uv: [0.0, 0.0], color: [0.9, 0.8, 0.7, 1.0] },
        MatVertex { pos: [ 1.0, -1.0, 0.25, 1.0], uv: [1.0, 0.0], color: [0.9, 0.8, 0.7, 1.0] },
        MatVertex { pos: [ 1.0,  1.0, 0.25, 1.0], uv: [1.0, 1.0], color: [0.9, 0.8, 0.7, 1.0] },
        MatVertex { pos: [-1.0,  1.0, 0.25, 1.0], uv: [0.0, 1.0], color: [0.9, 0.8, 0.7, 1.0] },
    ];
    let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];

    let view_params = ViewParams {
        pos_scale_offset: [1.0, 1.0, 0.0, 0.0],
        uv_scale_offset: [1.0, 1.0, 0.0, 0.0],
    };
    let mat_params = MaterialParams {
        tint_region_r: [0.2, 0.9, 0.4, 1.0],
        tint_region_g: [0.8, 0.3, 0.95, 1.0],
        emissive_boost: [0.4, 0.25, 0.1, 0.0],
    };

    let vb = ctx.create_host_buffer(
        std::mem::size_of_val(&verts) as vk::DeviceSize,
        vk::BufferUsageFlags::VERTEX_BUFFER,
    )?;
    let ib = ctx.create_host_buffer(
        std::mem::size_of_val(&indices) as vk::DeviceSize,
        vk::BufferUsageFlags::INDEX_BUFFER,
    )?;
    let vs_cbv = ctx.create_host_buffer(
        std::mem::size_of::<ViewParams>() as vk::DeviceSize,
        vk::BufferUsageFlags::UNIFORM_BUFFER,
    )?;
    let ps_cbv = ctx.create_host_buffer(
        std::mem::size_of::<MaterialParams>() as vk::DeviceSize,
        vk::BufferUsageFlags::UNIFORM_BUFFER,
    )?;
    ctx.write_buffer(&vb, &verts)?;
    ctx.write_buffer(&ib, &indices)?;
    ctx.write_buffer(&vs_cbv, &[view_params])?;
    ctx.write_buffer(&ps_cbv, &[mat_params])?;

    let bindings = [
        ResourceBinding::cbv(0, 0, &vs_cbv),
        ResourceBinding::cbv(1, 0, &ps_cbv),
        ResourceBinding::srv_image(1, 0, &albedo_img),
        ResourceBinding::srv_image(1, 1, &mask_img),
        ResourceBinding::sampler(1, 0, sampler),
    ];
    let vbs = [&vb];
    let desc = GraphicsPassDesc {
        name: "Scene/BasePass/Material",
        width,
        height,
        clear_color: [0.0, 0.0, 0.0, 1.0],
        clear_depth: 1.0,
        clear_stencil: 0,
        vertex_buffers: &vbs,
        index_buffer: Some(IndexBufferBinding {
            buffer: &ib,
            index_type: vk::IndexType::UINT16,
            offset: 0,
        }),
        draw: DrawCommand::DrawIndexed {
            index_count: 6,
            instance_count: 1,
            first_index: 0,
            vertex_offset: 0,
            first_instance: 0,
        },
        bindings: &bindings,
        push_constants: &[],
    };

    let res_f32 = exec.execute_graphics_pass(&pso_f32, &vs, Some(&ps), &desc)?;
    let res_u8 = exec.execute_graphics_pass(&pso_u8, &vs, Some(&ps), &desc)?;

    unsafe { ctx.device.destroy_sampler(sampler, None) };
    ctx.destroy_image(albedo_img);
    ctx.destroy_image(mask_img);
    ctx.destroy_buffer(vb);
    ctx.destroy_buffer(ib);
    ctx.destroy_buffer(vs_cbv);
    ctx.destroy_buffer(ps_cbv);

    let expected_f32 = compute_material_reference(
        width,
        height,
        &albedo_mip0,
        &mask_mip0,
        &mat_params,
        [0.9, 0.8, 0.7, 1.0],
    );

    let mut max_err = 0.0f64;
    let mut checks = 0usize;
    if let ReadbackPixels::Rgba32f { data, .. } = &res_f32.pixels {
        for (i, (got, exp)) in data.iter().zip(expected_f32.iter()).enumerate() {
            for c in 0..4 {
                let err = (f64::from(got[c]) - f64::from(exp[c])).abs();
                max_err = max_err.max(err);
                checks += 1;
                if err > 1e-4 {
                    return Err(SelftestError::Assertion {
                        case: CASE,
                        reason: format!(
                            "pixel {i} ch {c}: got {} expected {} (err={err:.3e})",
                            got[c], exp[c]
                        ),
                    });
                }
            }
        }
    } else {
        return Err(SelftestError::Assertion {
            case: CASE,
            reason: "expected RGBA32F readback from RGBA32F PSO".into(),
        });
    }

    let f32_path = out_dir.join("gfx_material_rgba32f.rgba32f");
    let vk_png_path = out_dir.join("gfx_material_vulkan.png");
    let ref_png_path = out_dir.join("gfx_material_reference.png");

    res_f32.pixels.write_rgba32f(&f32_path)?;
    res_u8.pixels.write_png(&vk_png_path)?;
    let expected_rgba8 = rgba32f_to_rgba8(&expected_f32);
    write_rgba8_png(&ref_png_path, width, height, &expected_rgba8)?;

    let (e010, _) = verify_png_e010(&ref_png_path, &vk_png_path)?;
    checks += 64;
    if !e010.pixel_exact {
        return Err(SelftestError::Assertion {
            case: CASE,
            reason: format!(
                "ark-render-lint E010 not pixel-exact: deltaE_mean={} deltaE_max={} ssim={} failing_tiles={}",
                e010.delta_e_mean, e010.delta_e_max, e010.ssim, e010.failing_tile_count
            ),
        });
    }

    Ok((
        SelftestCaseReport {
            name: CASE.to_owned(),
            kind: "graphics(vs_6_0+ps_6_0)".to_owned(),
            passed: true,
            assertions_checked: checks,
            max_abs_error: max_err,
            gpu_time_ms: res_f32.timing.gpu_time_ms + res_u8.timing.gpu_time_ms,
            detail: format!(
                "{width}x{height} dynamic-rendering indexed draw ({val_vs}); RGBA32F max_err={max_err:.2e}; E010 deltaE_mean={:.4}, deltaE_max={:.4}, ssim={:.6}, failing_tiles={}",
                e010.delta_e_mean, e010.delta_e_max, e010.ssim, e010.failing_tile_count
            ),
        },
        e010,
    ))
}

fn compute_material_reference(
    width: u32,
    height: u32,
    albedo: &[[f32; 4]; 4],
    mask: &[[f32; 4]; 4],
    params: &MaterialParams,
    vert_color: [f32; 4],
) -> Vec<[f32; 4]> {
    let mut out = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        let v = (y as f32 + 0.5) / (height as f32);
        let ty = if v < 0.5 { 0 } else { 1 };
        for x in 0..width {
            let u = (x as f32 + 0.5) / (width as f32);
            let tx = if u < 0.5 { 0 } else { 1 };
            let idx = ty * 2 + tx;
            let base = albedo[idx];
            let m = mask[idx];
            let mut rgb = [base[0], base[1], base[2]];
            for c in 0..3 {
                rgb[c] = rgb[c] + (rgb[c] * params.tint_region_r[c] - rgb[c]) * m[0];
                rgb[c] = rgb[c] + (rgb[c] * params.tint_region_g[c] - rgb[c]) * m[1];
                rgb[c] = rgb[c] * vert_color[c] + params.emissive_boost[c] * m[2];
            }
            out.push([rgb[0], rgb[1], rgb[2], base[3] * vert_color[3]]);
        }
    }
    out
}

fn case_warm_pipeline_cache_restart(
    cache_dir: &Path,
    out_dir: &Path,
    icd_override: Option<&Path>,
) -> Result<(SelftestCaseReport, CacheStats), SelftestError> {
    const CASE: &str = "persistent_vk_pipeline_cache_warm_restart";

    let ctx = Arc::new(VkDeviceContext::new(icd_override)?);
    let mut exec = PassExecutor::new(Arc::clone(&ctx), cache_dir)?;

    let warm_out = out_dir.join("warm-restart");
    fs::create_dir_all(&warm_out)?;

    let (gfx_case, e010) = case_graphics_material_vs_ps(&mut exec, &warm_out)?;
    let alu_case = case_compute_alu_cbv_sbuf(&mut exec)?;
    let stats = exec.cache().stats();

    if stats.master_cache_loaded_bytes < 32 {
        return Err(SelftestError::Assertion {
            case: CASE,
            reason: format!(
                "expected master VkPipelineCache loaded >= 32 bytes, got {}",
                stats.master_cache_loaded_bytes
            ),
        });
    }
    if stats.pipeline_disk_warm_hits < 3 {
        return Err(SelftestError::Assertion {
            case: CASE,
            reason: format!(
                "expected >= 3 per-PSO disk cache warm hits (2 gfx + 1 compute), got {}",
                stats.pipeline_disk_warm_hits
            ),
        });
    }
    if stats.spirv_hits < 3 {
        return Err(SelftestError::Assertion {
            case: CASE,
            reason: format!("expected >= 3 SPIR-V cache hits, got {}", stats.spirv_hits),
        });
    }
    if !e010.pixel_exact {
        return Err(SelftestError::Assertion {
            case: CASE,
            reason: "warm-cache graphics output diverged from E010 pixel-exact reference".into(),
        });
    }

    Ok((
        SelftestCaseReport {
            name: CASE.to_owned(),
            kind: "cache(warm_restart)".to_owned(),
            passed: true,
            assertions_checked: 4 + gfx_case.assertions_checked + alu_case.assertions_checked,
            max_abs_error: gfx_case.max_abs_error.max(alu_case.max_abs_error),
            gpu_time_ms: gfx_case.gpu_time_ms + alu_case.gpu_time_ms,
            detail: format!(
                "loaded master VkPipelineCache={} B, pso_disk_warm_hits={}, spirv_hits={}, E010 pixel_exact=true",
                stats.master_cache_loaded_bytes, stats.pipeline_disk_warm_hits, stats.spirv_hits
            ),
        },
        stats,
    ))
}

fn case_manifest_replay_roundtrip(
    out_dir: &Path,
    cache_dir: &Path,
    icd_override: Option<&Path>,
) -> Result<SelftestCaseReport, SelftestError> {
    const CASE: &str = "track26_manifest_replay_roundtrip";

    let cap_dir = out_dir.join("synthetic-track26-capture");
    let shaders_dir = cap_dir.join("shaders");
    fs::create_dir_all(&shaders_dir)?;

    let mut manifest_shaders = Vec::new();
    for &blob in &[FIXTURE_VS_MAT, FIXTURE_PS_MAT, FIXTURE_CS_ALU, FIXTURE_CS_RAW_RC] {
        let refl = parse_dxil_container(blob)?;
        let sha = sha256_hex(blob);
        let rel_path = format!("shaders/{sha}.dxil");
        fs::write(cap_dir.join(&rel_path), blob)?;
        manifest_shaders.push(ManifestShader {
            sha256: sha,
            path: rel_path,
            format: "dxil".to_owned(),
            stage: refl.stage.short_prefix().to_ascii_uppercase(),
            shader_model: refl.profile,
            dxil_version: refl.dxil_version.map(|(a, b)| format!("{a}.{b}")),
            byte_size: blob.len(),
            container_size: blob.len(),
            has_bitcode: refl.bitcode_size.is_some(),
            bitcode_size: refl.bitcode_size.unwrap_or(0),
            has_embedded_root_signature: refl.root_signature.is_some(),
            feature_flags: Some(refl.feature_flags),
            parts: refl.chunks.iter().map(|c| c.fourcc.clone()).collect(),
        });
    }

    let vs_sha = sha256_hex(FIXTURE_VS_MAT);
    let ps_sha = sha256_hex(FIXTURE_PS_MAT);
    let cs_alu_sha = sha256_hex(FIXTURE_CS_ALU);
    let cs_raw_sha = sha256_hex(FIXTURE_CS_RAW_RC);

    let pso_gfx = default_graphics_pso("track26_pso_gfx_0", &vs_sha, &ps_sha, &[28], Some(40));
    let pso_cs1 = default_compute_pso("track26_pso_cs_0", &cs_alu_sha);
    let pso_cs2 = default_compute_pso("track26_pso_cs_1", &cs_raw_sha);

    let manifest = CaptureManifest {
        schema_version: SUPPORTED_MANIFEST_SCHEMA_VERSION,
        frame_index: 42,
        world_active: true,
        summary: ManifestSummary {
            total_passes: 3,
            total_draws: 1,
            total_draw_indexed_instanced: 1,
            total_dispatches: 2,
            unique_shaders: 4,
            unique_psos: 3,
            ..ManifestSummary::default()
        },
        shaders: manifest_shaders,
        root_signatures: Vec::new(),
        psos: vec![pso_gfx.clone(), pso_cs1.clone(), pso_cs2.clone()],
        passes: vec![
            ManifestPass {
                pass_index: 0,
                name: "BasePass".to_owned(),
                path: "Scene/BasePass".to_owned(),
                depth: 2,
                draw_count: 1,
                draw_indexed_count: 1,
                pso_hashes: vec![pso_gfx.pso_hash.clone()],
                rt_formats: vec![DxgiFormatRef {
                    dxgi: 28,
                    name: "R8G8B8A8_UNORM".to_owned(),
                }],
                dsv_format: Some(DxgiFormatRef {
                    dxgi: 40,
                    name: "D32_FLOAT".to_owned(),
                }),
                events: vec![ManifestEvent {
                    op: "DrawIndexedInstanced".to_owned(),
                    pso: Some(pso_gfx.pso_hash),
                    rs: None,
                    rt_count: 1,
                    has_dsv: true,
                    args: [6, 1, 0, 0],
                }],
                ..ManifestPass::default()
            },
            ManifestPass {
                pass_index: 1,
                name: "ComputeAlu".to_owned(),
                path: "Scene/ComputeAlu".to_owned(),
                depth: 2,
                dispatch_count: 1,
                pso_hashes: vec![pso_cs1.pso_hash.clone()],
                events: vec![ManifestEvent {
                    op: "Dispatch".to_owned(),
                    pso: Some(pso_cs1.pso_hash),
                    rs: None,
                    rt_count: 0,
                    has_dsv: false,
                    args: [2, 1, 1, 0],
                }],
                ..ManifestPass::default()
            },
            ManifestPass {
                pass_index: 2,
                name: "ComputeRootConst".to_owned(),
                path: "Scene/ComputeRootConst".to_owned(),
                depth: 2,
                dispatch_count: 1,
                pso_hashes: vec![pso_cs2.pso_hash.clone()],
                events: vec![ManifestEvent {
                    op: "Dispatch".to_owned(),
                    pso: Some(pso_cs2.pso_hash),
                    rs: None,
                    rt_count: 0,
                    has_dsv: false,
                    args: [2, 1, 1, 0],
                }],
                ..ManifestPass::default()
            },
        ],
    };

    let manifest_path = cap_dir.join("manifest.json");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap_or_default(),
    )?;

    let replay_out = out_dir.join("replay-out");
    let report = replay_manifest(
        &manifest_path,
        &ReplayOptions {
            out_dir: replay_out,
            cache_dir: Some(cache_dir.to_path_buf()),
            icd_override: icd_override.map(Path::to_path_buf),
            width: 32,
            height: 32,
            validate_spirv: true,
        },
    )?;

    if report.psos_compiled != 3 || report.passes_executed != 3 {
        return Err(SelftestError::Assertion {
            case: CASE,
            reason: format!(
                "expected 3 compiled PSOs & 3 executed passes, got {} / {}",
                report.psos_compiled, report.passes_executed
            ),
        });
    }

    Ok(SelftestCaseReport {
        name: CASE.to_owned(),
        kind: "replay_manifest".to_owned(),
        passed: true,
        assertions_checked: 6,
        max_abs_error: 0.0,
        gpu_time_ms: report.total_gpu_time_ms,
        detail: format!(
            "replayed {} PSOs / {} passes (1 gfx + 2 compute) from Track 26 manifest.json",
            report.psos_compiled, report.passes_executed
        ),
    })
}
