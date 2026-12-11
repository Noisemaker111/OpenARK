//! Compute selftest cases for `ark-vk-pipeline selftest` using real DXC-compiled SM 6.0–6.6
//! DXIL fixtures: ALU+CBV+StructuredBuffer, embedded RTS0 push constants + raw ByteAddressBuffer,
//! 3-mip Texture2D + Texture2DArray + Texture3D with linear/point samplers, and SM 6.6 bindless
//! `ResourceDescriptorHeap` / `SamplerDescriptorHeap` (`VK_EXT_descriptor_indexing`).

use std::sync::Arc;

use ark_dxil_vk::difftest::{FIXTURE_CS_ALU, FIXTURE_CS_BINDLESS, FIXTURE_CS_RAW_RC, FIXTURE_CS_TEX};
use ark_dxil_vk::translator::{
    TranslateOptions, BINDLESS_SET_SAMPLED_IMAGE, BINDLESS_SET_SAMPLER, BINDLESS_SET_SRV_BUFFER,
    BINDLESS_SET_UAV_BUFFER,
};
use ash::vk;
use bytemuck::{Pod, Zeroable};

use crate::device::{SamplerSpec, TextureUploadSpec};
use crate::executor::{ComputePassDesc, PassExecutor, ResourceBinding};
use crate::pso_map::{default_compute_pso, TranslatedComputePso};
use crate::selftest::{assert_spirv_valid, SelftestCaseReport, SelftestError};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct AluParams {
    scale: f32,
    bias: f32,
    count: u32,
    xor_mask: u32,
    weights: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct AluInput {
    v: [f32; 4],
    flags: u32,
    exponent: f32,
    pad: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct AluOutput {
    result: [f32; 4],
    mixed_bits: u32,
    dot_val: f32,
    mag: f32,
    branch_tag: u32,
}

pub(crate) fn case_compute_alu_cbv_sbuf(exec: &mut PassExecutor) -> Result<SelftestCaseReport, SelftestError> {
    const CASE: &str = "cs_6_0_alu_cbv_sbuf";
    let (cs, _) = exec
        .cache()
        .get_or_translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default())?;
    let val = assert_spirv_valid(CASE, &cs.spirv)?;
    let pso_rec = default_compute_pso("selftest_pso_cs_alu", &cs.reflection.sha256);
    let pso = TranslatedComputePso::from_manifest(&pso_rec, &cs, None)?;

    let ctx = Arc::clone(exec.device_ctx());
    let count = 16usize;
    let params = AluParams {
        scale: 1.75,
        bias: -0.5,
        count: count as u32,
        xor_mask: 0xA55A_1234,
        weights: [0.25, -0.5, 0.75, 1.25],
    };
    let inputs: Vec<AluInput> = (0..count)
        .map(|i| AluInput {
            v: [
                (i as f32) * 0.5 - 3.0,
                (i as f32) * -0.25 + 1.5,
                (i as f32) * 0.125 + 0.25,
                1.0 + (i as f32) * 0.1,
            ],
            flags: (i as u32) * 3 + 1,
            exponent: 2.0,
            pad: [0, 0],
        })
        .collect();

    let cbv = ctx.create_host_buffer(
        std::mem::size_of::<AluParams>() as vk::DeviceSize,
        vk::BufferUsageFlags::UNIFORM_BUFFER,
    )?;
    let srv = ctx.create_host_buffer(
        (count * std::mem::size_of::<AluInput>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    let uav = ctx.create_host_buffer(
        (count * std::mem::size_of::<AluOutput>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    ctx.write_buffer(&cbv, &[params])?;
    ctx.write_buffer(&srv, &inputs)?;
    ctx.write_buffer(&uav, &vec![AluOutput::zeroed(); count])?;

    let bindings = [
        ResourceBinding::cbv(0, 0, &cbv),
        ResourceBinding::srv_buffer(0, 0, &srv),
        ResourceBinding::uav_buffer(0, 0, &uav),
    ];
    let res = exec.execute_compute_pass(
        &pso,
        &cs,
        &ComputePassDesc {
            name: "Compute/AluCbvSbuf",
            dispatch: [(count as u32).div_ceil(8), 1, 1],
            bindings: &bindings,
            push_constants: &[],
        },
    )?;

    let outputs: Vec<AluOutput> = ctx.read_buffer(&uav, count)?;
    ctx.destroy_buffer(cbv);
    ctx.destroy_buffer(srv);
    ctx.destroy_buffer(uav);

    let mut max_err = 0.0f64;
    let mut checks = 0usize;
    for (i, (inp, got)) in inputs.iter().zip(outputs.iter()).enumerate() {
        let scaled = [
            inp.v[0] * params.scale + params.bias,
            inp.v[1] * params.scale + params.bias,
            inp.v[2] * params.scale + params.bias,
            inp.v[3] * params.scale + params.bias,
        ];
        let exp_dot = scaled[0] * params.weights[0]
            + scaled[1] * params.weights[1]
            + scaled[2] * params.weights[2]
            + scaled[3] * params.weights[3];
        let exp_mag = (scaled[0] * scaled[0] + scaled[1] * scaled[1] + scaled[2] * scaled[2])
            .max(0.0001)
            .sqrt();
        let (exp_v, exp_tag) = if (inp.flags & 1) != 0 {
            (
                [
                    scaled[0].abs() + 0.5,
                    scaled[1].abs() + 1.0,
                    scaled[2].abs() + 1.5,
                    scaled[3].abs() + 2.0,
                ],
                10u32,
            )
        } else {
            (
                [
                    scaled[0] * 0.5 - 0.25,
                    scaled[1] * 0.5 - 0.5,
                    scaled[2] * 0.5 - 0.75,
                    scaled[3] * 0.5 - 1.0,
                ],
                20u32,
            )
        };
        let exp_mixed = ((inp.flags ^ params.xor_mask) << 2) | ((i as u32) & 3);

        for c in 0..4 {
            let e = (f64::from(got.result[c]) - f64::from(exp_v[c])).abs();
            max_err = max_err.max(e);
            checks += 1;
            if e > 1e-4 {
                return Err(SelftestError::Assertion {
                    case: CASE,
                    reason: format!("item {i} result[{c}] got {} exp {}", got.result[c], exp_v[c]),
                });
            }
        }
        let ed = (f64::from(got.dot_val) - f64::from(exp_dot)).abs();
        let em = (f64::from(got.mag) - f64::from(exp_mag)).abs();
        max_err = max_err.max(ed).max(em);
        checks += 4;
        if ed > 1e-4 || em > 1e-4 || got.mixed_bits != exp_mixed || got.branch_tag != exp_tag {
            return Err(SelftestError::Assertion {
                case: CASE,
                reason: format!(
                    "item {i} scalar mismatch: dot={}({exp_dot}) mag={}({exp_mag}) bits={:#x}({exp_mixed:#x}) tag={}({exp_tag})",
                    got.dot_val, got.mag, got.mixed_bits, got.branch_tag
                ),
            });
        }
    }

    Ok(SelftestCaseReport {
        name: CASE.to_owned(),
        kind: "compute(cs_6_0)".to_owned(),
        passed: true,
        assertions_checked: checks,
        max_abs_error: max_err,
        gpu_time_ms: res.timing.gpu_time_ms,
        detail: format!("16 items verified value-by-value ({val}), max_abs_err={max_err:.2e}"),
    })
}

pub(crate) fn case_compute_raw_rootconst(exec: &mut PassExecutor) -> Result<SelftestCaseReport, SelftestError> {
    const CASE: &str = "cs_6_2_raw_rootconst_push_constants";
    let (cs, _) = exec
        .cache()
        .get_or_translate_dxil(FIXTURE_CS_RAW_RC, &TranslateOptions::default())?;
    let val = assert_spirv_valid(CASE, &cs.spirv)?;
    let pso_rec = default_compute_pso("selftest_pso_cs_raw_rc", &cs.reflection.sha256);
    let pso = TranslatedComputePso::from_manifest(&pso_rec, &cs, None)?;

    let ctx = Arc::clone(exec.device_ctx());
    let count = 16usize;
    let inputs: Vec<[u32; 4]> = (0..count)
        .map(|i| {
            let k = i as u32;
            [k * 7 + 3, 0x1234_0000 ^ (k * 19), 0x00AB_00CD + k, 0x0011_0022 + k * 3]
        })
        .collect();
    let root_consts: [u32; 4] = [13, 5, count as u32, 0xCAFE_BABE];

    let raw_in = ctx.create_host_buffer((count * 16) as vk::DeviceSize, vk::BufferUsageFlags::STORAGE_BUFFER)?;
    let raw_out = ctx.create_host_buffer((count * 16) as vk::DeviceSize, vk::BufferUsageFlags::STORAGE_BUFFER)?;
    ctx.write_buffer(&raw_in, &inputs)?;
    ctx.write_buffer(&raw_out, &vec![[0u32; 4]; count])?;

    let bindings = [
        ResourceBinding::srv_buffer(0, 0, &raw_in),
        ResourceBinding::uav_buffer(0, 0, &raw_out),
    ];
    let res = exec.execute_compute_pass(
        &pso,
        &cs,
        &ComputePassDesc {
            name: "Compute/RawRootConstants",
            dispatch: [(count as u32).div_ceil(8), 1, 1],
            bindings: &bindings,
            push_constants: bytemuck::cast_slice(&root_consts),
        },
    )?;

    let outputs: Vec<[u32; 4]> = ctx.read_buffer(&raw_out, count)?;
    ctx.destroy_buffer(raw_in);
    ctx.destroy_buffer(raw_out);

    let mut checks = 0usize;
    for (i, (v, got)) in inputs.iter().zip(outputs.iter()).enumerate() {
        let exp = [
            v[0].wrapping_mul(root_consts[1]).wrapping_add(root_consts[0]),
            (v[1] ^ root_consts[3]).wrapping_add(i as u32),
            (v[2] & 0x00FF_00FF) | ((v[3] & 0x00FF_00FF) << 8),
            v[0].wrapping_add(v[1]).wrapping_add(v[2]).wrapping_add(v[3]),
        ];
        checks += 4;
        if *got != exp {
            return Err(SelftestError::Assertion {
                case: CASE,
                reason: format!("item {i}: got {got:?} expected {exp:?}"),
            });
        }
    }

    Ok(SelftestCaseReport {
        name: CASE.to_owned(),
        kind: "compute(cs_6_2)".to_owned(),
        passed: true,
        assertions_checked: checks,
        max_abs_error: 0.0,
        gpu_time_ms: res.timing.gpu_time_ms,
        detail: format!("RTS0 root constants -> Vulkan push constants + raw SSBO bit-exact ({val})"),
    })
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SampleQuery {
    uv2d: [f32; 2],
    array_slice: f32,
    lod: f32,
    uvw3d: [f32; 3],
    texel_x: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SampleResult {
    sample_2d: [f32; 4],
    load_2d: [f32; 4],
    sample_array: [f32; 4],
    sample_3d: [f32; 4],
}

pub(crate) fn case_compute_mip2d_array_3d(exec: &mut PassExecutor) -> Result<SelftestCaseReport, SelftestError> {
    const CASE: &str = "cs_6_0_textures_mip2d_array_3d";
    let (cs, _) = exec
        .cache()
        .get_or_translate_dxil(FIXTURE_CS_TEX, &TranslateOptions::default())?;
    let val = assert_spirv_valid(CASE, &cs.spirv)?;
    let pso_rec = default_compute_pso("selftest_pso_cs_textures", &cs.reflection.sha256);
    let pso = TranslatedComputePso::from_manifest(&pso_rec, &cs, None)?;

    let ctx = Arc::clone(exec.device_ctx());

    // 4x4 mip0 + 2x2 mip1 + 1x1 mip2 Texture2D (proves real mip-chain upload & SampleLevel(lod)).
    let mip0: [[f32; 4]; 16] = std::array::from_fn(|i| [(i as f32) * 0.05, 0.25, 0.5, 1.0]);
    let mip1: [[f32; 4]; 4] = [
        [0.9, 0.1, 0.2, 1.0],
        [0.8, 0.2, 0.3, 1.0],
        [0.7, 0.3, 0.4, 1.0],
        [0.6, 0.4, 0.5, 1.0],
    ];
    let mip2: [[f32; 4]; 1] = [[0.42, 0.84, 0.21, 1.0]];

    let tex2d = ctx.create_texture_with_mips(&TextureUploadSpec {
        image_type: vk::ImageType::TYPE_2D,
        view_type: vk::ImageViewType::TYPE_2D,
        format: vk::Format::R32G32B32A32_SFLOAT,
        extent: vk::Extent3D {
            width: 4,
            height: 4,
            depth: 1,
        },
        array_layers: 1,
        usage: vk::ImageUsageFlags::SAMPLED,
        final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        mips: vec![
            bytemuck::cast_slice(&mip0),
            bytemuck::cast_slice(&mip1),
            bytemuck::cast_slice(&mip2),
        ],
    })?;

    let arr_data: [[f32; 4]; 8] = [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
        [0.1, 0.2, 0.3, 1.0],
        [0.4, 0.5, 0.6, 1.0],
        [0.7, 0.8, 0.9, 1.0],
        [0.9, 0.1, 0.9, 1.0],
    ];
    let tex_arr = ctx.create_texture_with_mips(&TextureUploadSpec {
        image_type: vk::ImageType::TYPE_2D,
        view_type: vk::ImageViewType::TYPE_2D_ARRAY,
        format: vk::Format::R32G32B32A32_SFLOAT,
        extent: vk::Extent3D {
            width: 2,
            height: 2,
            depth: 1,
        },
        array_layers: 2,
        usage: vk::ImageUsageFlags::SAMPLED,
        final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        mips: vec![bytemuck::cast_slice(&arr_data)],
    })?;

    let vol_data: [[f32; 4]; 8] = [
        [0.10, 0.11, 0.12, 1.0],
        [0.20, 0.21, 0.22, 1.0],
        [0.30, 0.31, 0.32, 1.0],
        [0.40, 0.41, 0.42, 1.0],
        [0.50, 0.51, 0.52, 1.0],
        [0.60, 0.61, 0.62, 1.0],
        [0.70, 0.71, 0.72, 1.0],
        [0.80, 0.81, 0.82, 1.0],
    ];
    let tex_3d = ctx.create_texture_with_mips(&TextureUploadSpec {
        image_type: vk::ImageType::TYPE_3D,
        view_type: vk::ImageViewType::TYPE_3D,
        format: vk::Format::R32G32B32A32_SFLOAT,
        extent: vk::Extent3D {
            width: 2,
            height: 2,
            depth: 2,
        },
        array_layers: 1,
        usage: vk::ImageUsageFlags::SAMPLED,
        final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        mips: vec![bytemuck::cast_slice(&vol_data)],
    })?;

    let linear_sampler = ctx.create_sampler(&SamplerSpec::linear_clamp())?;
    let point_sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp())?;

    let queries = [
        SampleQuery {
            uv2d: [0.125, 0.125],
            array_slice: 0.0,
            lod: 0.0,
            uvw3d: [0.25, 0.25, 0.25],
            texel_x: 0,
        },
        SampleQuery {
            uv2d: [0.25, 0.25],
            array_slice: 1.0,
            lod: 1.0,
            uvw3d: [0.75, 0.25, 0.75],
            texel_x: 1,
        },
        SampleQuery {
            uv2d: [0.75, 0.75],
            array_slice: 0.0,
            lod: 1.0,
            uvw3d: [0.25, 0.75, 0.75],
            texel_x: 2,
        },
        SampleQuery {
            uv2d: [0.5, 0.5],
            array_slice: 1.0,
            lod: 2.0,
            uvw3d: [0.75, 0.75, 0.75],
            texel_x: 3,
        },
    ];
    let expected = [
        (mip0[0], mip0[0], arr_data[0], vol_data[0]),
        (mip1[0], mip0[1], arr_data[4], vol_data[5]),
        (mip1[3], mip0[2], arr_data[3], vol_data[6]),
        (mip2[0], mip0[3], arr_data[7], vol_data[7]),
    ];

    let q_buf = ctx.create_host_buffer(
        std::mem::size_of_val(&queries) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    let out_buf = ctx.create_host_buffer(
        (4 * std::mem::size_of::<SampleResult>()) as vk::DeviceSize,
        vk::BufferUsageFlags::STORAGE_BUFFER,
    )?;
    ctx.write_buffer(&q_buf, &queries)?;
    ctx.write_buffer(&out_buf, &[SampleResult::zeroed(); 4])?;

    let bindings = [
        ResourceBinding::srv_image(0, 0, &tex2d),
        ResourceBinding::srv_image(0, 1, &tex_arr),
        ResourceBinding::srv_image(0, 2, &tex_3d),
        ResourceBinding::srv_buffer(0, 3, &q_buf),
        ResourceBinding::sampler(0, 0, linear_sampler),
        ResourceBinding::sampler(0, 1, point_sampler),
        ResourceBinding::uav_buffer(0, 0, &out_buf),
    ];
    let res = exec.execute_compute_pass(
        &pso,
        &cs,
        &ComputePassDesc {
            name: "Compute/MipTextures2DArray3D",
            dispatch: [1, 1, 1],
            bindings: &bindings,
            push_constants: &[],
        },
    )?;

    let results: Vec<SampleResult> = ctx.read_buffer(&out_buf, 4)?;
    unsafe {
        ctx.device.destroy_sampler(linear_sampler, None);
        ctx.device.destroy_sampler(point_sampler, None);
    }
    ctx.destroy_image(tex2d);
    ctx.destroy_image(tex_arr);
    ctx.destroy_image(tex_3d);
    ctx.destroy_buffer(q_buf);
    ctx.destroy_buffer(out_buf);

    let mut max_err = 0.0f64;
    let mut checks = 0usize;
    for (i, (got, (e2d, eload, earr, e3d))) in results.iter().zip(expected.iter()).enumerate() {
        for (label, g, e) in [
            ("sample_2d", got.sample_2d, *e2d),
            ("load_2d", got.load_2d, *eload),
            ("sample_array", got.sample_array, *earr),
            ("sample_3d", got.sample_3d, *e3d),
        ] {
            for c in 0..4 {
                let err = (f64::from(g[c]) - f64::from(e[c])).abs();
                max_err = max_err.max(err);
                checks += 1;
                if err > 1e-4 {
                    return Err(SelftestError::Assertion {
                        case: CASE,
                        reason: format!("query {i} {label}[{c}]: got {} expected {}", g[c], e[c]),
                    });
                }
            }
        }
    }

    Ok(SelftestCaseReport {
        name: CASE.to_owned(),
        kind: "compute(cs_6_0)".to_owned(),
        passed: true,
        assertions_checked: checks,
        max_abs_error: max_err,
        gpu_time_ms: res.timing.gpu_time_ms,
        detail: format!(
            "3-mip Texture2D + Texture2DArray + Texture3D + linear/point samplers ({val}), max_abs_err={max_err:.2e}"
        ),
    })
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BindlessPush {
    srv_buf_idx: u32,
    srv_tex_idx: u32,
    uav_buf_idx: u32,
    sampler_idx: u32,
    count: u32,
    scale: f32,
    pad0: u32,
    pad1: u32,
}

pub(crate) fn case_compute_bindless_heap(exec: &mut PassExecutor) -> Result<SelftestCaseReport, SelftestError> {
    const CASE: &str = "cs_6_6_bindless_descriptor_indexing";
    let (cs, _) = exec
        .cache()
        .get_or_translate_dxil(FIXTURE_CS_BINDLESS, &TranslateOptions::default())?;
    let val = assert_spirv_valid(CASE, &cs.spirv)?;
    let pso_rec = default_compute_pso("selftest_pso_cs_bindless", &cs.reflection.sha256);
    let pso = TranslatedComputePso::from_manifest(&pso_rec, &cs, None)?;

    let ctx = Arc::clone(exec.device_ctx());
    let in_vals: [[f32; 4]; 4] = [
        [1.0, 2.0, 3.0, 4.0],
        [0.5, 1.5, 2.5, 3.5],
        [-1.0, 0.0, 1.0, 2.0],
        [4.0, 3.0, 2.0, 1.0],
    ];
    let tex_vals: [[f32; 4]; 4] = [
        [0.1, 0.2, 0.3, 0.4],
        [0.2, 0.3, 0.4, 0.5],
        [0.3, 0.4, 0.5, 0.6],
        [0.4, 0.5, 0.6, 0.7],
    ];

    let in_buf = ctx.create_host_buffer(64, vk::BufferUsageFlags::STORAGE_BUFFER)?;
    let out_buf = ctx.create_host_buffer(64, vk::BufferUsageFlags::STORAGE_BUFFER)?;
    ctx.write_buffer(&in_buf, &in_vals)?;
    ctx.write_buffer(&out_buf, &[[0.0f32; 4]; 4])?;

    let tex = ctx.create_texture_with_mips(&TextureUploadSpec {
        image_type: vk::ImageType::TYPE_2D,
        view_type: vk::ImageViewType::TYPE_2D,
        format: vk::Format::R32G32B32A32_SFLOAT,
        extent: vk::Extent3D {
            width: 4,
            height: 1,
            depth: 1,
        },
        array_layers: 1,
        usage: vk::ImageUsageFlags::SAMPLED,
        final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        mips: vec![bytemuck::cast_slice(&tex_vals)],
    })?;
    let sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp())?;

    let push = BindlessPush {
        srv_buf_idx: 2,
        srv_tex_idx: 3,
        uav_buf_idx: 5,
        sampler_idx: 1,
        count: 4,
        scale: 2.5,
        pad0: 0,
        pad1: 0,
    };

    let bindings = [
        ResourceBinding::bindless_storage_buffer(BINDLESS_SET_SRV_BUFFER, push.srv_buf_idx, &in_buf),
        ResourceBinding::bindless_sampled_image(BINDLESS_SET_SAMPLED_IMAGE, push.srv_tex_idx, &tex),
        ResourceBinding::bindless_storage_buffer(BINDLESS_SET_UAV_BUFFER, push.uav_buf_idx, &out_buf),
        ResourceBinding::bindless_sampler(BINDLESS_SET_SAMPLER, push.sampler_idx, sampler),
    ];

    let res = exec.execute_compute_pass(
        &pso,
        &cs,
        &ComputePassDesc {
            name: "Compute/SM66BindlessHeap",
            dispatch: [1, 1, 1],
            bindings: &bindings,
            push_constants: bytemuck::bytes_of(&push),
        },
    )?;

    let out_vals: Vec<[f32; 4]> = ctx.read_buffer(&out_buf, 4)?;
    unsafe { ctx.device.destroy_sampler(sampler, None) };
    ctx.destroy_image(tex);
    ctx.destroy_buffer(in_buf);
    ctx.destroy_buffer(out_buf);

    let mut max_err = 0.0f64;
    let mut checks = 0usize;
    for i in 0..4 {
        for c in 0..4 {
            let exp = in_vals[i][c] * push.scale + tex_vals[i][c];
            let err = (f64::from(out_vals[i][c]) - f64::from(exp)).abs();
            max_err = max_err.max(err);
            checks += 1;
            if err > 1e-4 {
                return Err(SelftestError::Assertion {
                    case: CASE,
                    reason: format!("idx {i} ch {c}: got {} exp {exp}", out_vals[i][c]),
                });
            }
        }
    }

    Ok(SelftestCaseReport {
        name: CASE.to_owned(),
        kind: "compute(cs_6_6)".to_owned(),
        passed: true,
        assertions_checked: checks,
        max_abs_error: max_err,
        gpu_time_ms: res.timing.gpu_time_ms,
        detail: format!(
            "VK_EXT_descriptor_indexing bindless heap[2,3,5]+sampler[1] ({val}), max_abs_err={max_err:.2e}"
        ),
    })
}
