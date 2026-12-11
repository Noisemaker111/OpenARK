//! Track 26 `manifest.json` replay engine (`replay_manifest`).
//!
//! Loads a captured `manifest.json` + referenced `.dxil` / `.rts0` files, translates shaders via
//! `ark-dxil-vk` (with `spirv-val` validation and persistent disk cache), translates every PSO
//! via `pso_map.rs`, compiles & caches Vulkan 1.3 pipelines, executes graphics and compute passes
//! with GPU timestamps, and writes per-pass readback PNG / RGBA32F outputs + `replay_report.json`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ark_dxil_vk::dxil_container::ShaderStage;
use ark_dxil_vk::translator::{ResourceKind, TranslateOptions, TranslatedShader, VulkanDescriptorKind};
use ark_dxil_vk::validate::validate_spirv;
use ash::vk;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::cache::{CacheError, CacheStats};
use crate::device::{
    DeviceError, DriverIdentity, GpuBuffer, GpuImage, SamplerSpec, TextureUploadSpec, VkDeviceContext,
};
use crate::executor::{
    ComputePassDesc, DrawCommand, ExecutorError, GraphicsPassDesc, IndexBufferBinding, PassExecutor, PassTiming,
    ResourceBinding,
};
use crate::manifest::{parse_rts0_blob, CaptureManifest, DecodedRootSignature, ManifestError, ManifestPsoKind};
use crate::pso_map::{PsoMapError, TranslatedComputePso, TranslatedGraphicsPso};
use crate::readback::ReadbackError;

#[derive(Debug, Error)]
pub enum ReplayError {
    #[error("manifest error: {0}")]
    Manifest(#[from] ManifestError),
    #[error("device error: {0}")]
    Device(#[from] DeviceError),
    #[error("cache error: {0}")]
    Cache(#[from] CacheError),
    #[error("PSO mapping error: {0}")]
    PsoMap(#[from] PsoMapError),
    #[error("executor error: {0}")]
    Executor(#[from] ExecutorError),
    #[error("readback error: {0}")]
    Readback(#[from] ReadbackError),
    #[error("SPIR-V validation failed for shader `{sha256}` ({validator}): {message}")]
    SpirvValidation {
        sha256: String,
        validator: String,
        message: String,
    },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct ReplayOptions {
    pub out_dir: PathBuf,
    pub cache_dir: Option<PathBuf>,
    pub icd_override: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub validate_spirv: bool,
}

impl ReplayOptions {
    pub fn new(out_dir: PathBuf) -> Self {
        Self {
            out_dir,
            cache_dir: None,
            icd_override: None,
            width: 64,
            height: 64,
            validate_spirv: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayedPassRecord {
    pub pass_index: usize,
    pub pass_name: String,
    pub pass_path: String,
    pub event_index: usize,
    pub op: String,
    pub timing: PassTiming,
    pub png_path: Option<String>,
    pub rgba32f_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayReport {
    pub manifest_path: String,
    pub out_dir: String,
    pub driver: DriverIdentity,
    pub shaders_translated: usize,
    pub shaders_validated: usize,
    pub psos_compiled: usize,
    pub psos_skipped_unsupported: usize,
    pub passes_executed: usize,
    pub total_gpu_time_ms: f64,
    pub cache_stats: CacheStats,
    pub executed_passes: Vec<ReplayedPassRecord>,
}

enum CompiledPsoKind {
    Graphics {
        translated: TranslatedGraphicsPso,
        vs: TranslatedShader,
        ps: Option<TranslatedShader>,
    },
    Compute {
        translated: TranslatedComputePso,
        cs: TranslatedShader,
    },
}

/// Replay a Track 26 `manifest.json` capture end-to-end on Vulkan 1.3.
pub fn replay_manifest(manifest_path: &Path, opts: &ReplayOptions) -> Result<ReplayReport, ReplayError> {
    let manifest = CaptureManifest::load(manifest_path)?;
    let base_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(&opts.out_dir)?;

    let cache_dir = opts
        .cache_dir
        .clone()
        .unwrap_or_else(|| opts.out_dir.join("pipeline-cache"));
    let ctx = Arc::new(VkDeviceContext::new(opts.icd_override.as_deref())?);
    let mut executor = PassExecutor::new(Arc::clone(&ctx), &cache_dir)?;

    // Parse all referenced RTS0 root signatures.
    let mut decoded_rs: HashMap<String, DecodedRootSignature> = HashMap::new();
    for rs_meta in &manifest.root_signatures {
        if let Ok(bytes) = manifest.load_root_signature_bytes(base_dir, &rs_meta.sha256) {
            if let Ok(parsed) = parse_rts0_blob(&bytes) {
                decoded_rs.insert(rs_meta.sha256.clone(), parsed);
            }
        }
    }

    // Translate and validate shaders on demand keyed by `(sha256, descriptor_set_offset)`.
    let mut translated_shaders: HashMap<(String, u32), TranslatedShader> = HashMap::new();
    let mut shaders_validated = 0usize;

    let mut translate_stage =
        |exec: &PassExecutor, sha: &str, set_offset: u32| -> Result<TranslatedShader, ReplayError> {
            let key = (sha.to_owned(), set_offset);
            if let Some(cached) = translated_shaders.get(&key) {
                return Ok(cached.clone());
            }
            let raw = manifest.load_shader_bytes(base_dir, sha)?;
            let tx_opts = TranslateOptions {
                descriptor_set_offset: set_offset,
                ..TranslateOptions::default()
            };
            let (shader, _hit) = exec.cache().get_or_translate_dxil(&raw, &tx_opts)?;
            if opts.validate_spirv {
                let v = validate_spirv(&shader.spirv, false);
                if !v.valid {
                    return Err(ReplayError::SpirvValidation {
                        sha256: sha.to_owned(),
                        validator: v.validator,
                        message: v.message.unwrap_or_else(|| "unknown error".into()),
                    });
                }
                shaders_validated += 1;
            }
            translated_shaders.insert(key, shader.clone());
            Ok(shader)
        };

    // Translate and compile every supported graphics & compute PSO in the manifest.
    let mut compiled_psos: HashMap<String, CompiledPsoKind> = HashMap::new();
    let mut psos_skipped_unsupported = 0usize;

    for pso in &manifest.psos {
        let rs = pso.root_signature_sha256.as_deref().and_then(|h| decoded_rs.get(h));

        match pso.kind {
            ManifestPsoKind::Graphics => {
                let Some(vs_hash) = pso.shaders.get("VS") else {
                    psos_skipped_unsupported += 1;
                    continue;
                };
                let vs = translate_stage(&executor, vs_hash, 0)?;
                let ps = match pso.shaders.get("PS") {
                    Some(ps_hash) => Some(translate_stage(&executor, ps_hash, 1)?),
                    None => None,
                };
                let translated = TranslatedGraphicsPso::from_manifest(pso, &vs, ps.as_ref(), rs, None)?;
                let _ = executor
                    .cache_mut()
                    .get_or_create_graphics_pipeline(&translated, &vs, ps.as_ref())?;
                compiled_psos.insert(pso.pso_hash.clone(), CompiledPsoKind::Graphics { translated, vs, ps });
            }
            ManifestPsoKind::Compute => {
                let Some(cs_hash) = pso.shaders.get("CS") else {
                    psos_skipped_unsupported += 1;
                    continue;
                };
                let cs = translate_stage(&executor, cs_hash, 0)?;
                let translated = TranslatedComputePso::from_manifest(pso, &cs, rs)?;
                let _ = executor.cache_mut().get_or_create_compute_pipeline(&translated, &cs)?;
                compiled_psos.insert(pso.pso_hash.clone(), CompiledPsoKind::Compute { translated, cs });
            }
            ManifestPsoKind::Mesh => {
                psos_skipped_unsupported += 1;
            }
        }
    }

    // Create shared fallback resources for replaying manifest events without raw GPU buffer dumps.
    let mut dummy_res = ReplayDummyResources::new(&ctx)?;
    let mut executed_passes = Vec::new();
    let mut total_gpu_time_ns = 0u64;

    for pass in &manifest.passes {
        for (ev_idx, ev) in pass.events.iter().enumerate() {
            let Some(pso_hash) = ev.pso.as_deref() else {
                continue;
            };
            let Some(compiled) = compiled_psos.get(pso_hash) else {
                continue;
            };

            match compiled {
                CompiledPsoKind::Graphics { translated, vs, ps } => {
                    if translated.color_attachment_formats.is_empty() {
                        continue;
                    }
                    let mut shaders: Vec<&TranslatedShader> = vec![vs];
                    if let Some(p) = ps {
                        shaders.push(p);
                    }
                    let bindings = dummy_res.bindings_for_shaders(&shaders);
                    let push_bytes = vec![0u8; push_constant_byte_len(&translated.layout_spec)];
                    let draw_cmd = if ev.op == "DrawIndexedInstanced" {
                        DrawCommand::DrawIndexed {
                            index_count: 6,
                            instance_count: 1,
                            first_index: 0,
                            vertex_offset: 0,
                            first_instance: 0,
                        }
                    } else {
                        DrawCommand::Draw {
                            vertex_count: 6,
                            instance_count: 1,
                            first_vertex: 0,
                            first_instance: 0,
                        }
                    };
                    let vbs = [&dummy_res.vertex_buf];
                    let ib = if matches!(draw_cmd, DrawCommand::DrawIndexed { .. }) {
                        Some(IndexBufferBinding {
                            buffer: &dummy_res.index_buf,
                            index_type: vk::IndexType::UINT16,
                            offset: 0,
                        })
                    } else {
                        None
                    };
                    let desc = GraphicsPassDesc {
                        name: &pass.name,
                        width: opts.width,
                        height: opts.height,
                        clear_color: [0.0, 0.0, 0.0, 1.0],
                        clear_depth: 1.0,
                        clear_stencil: 0,
                        vertex_buffers: if translated.vertex_bindings.is_empty() {
                            &[]
                        } else {
                            &vbs
                        },
                        index_buffer: ib,
                        draw: draw_cmd,
                        bindings: &bindings,
                        push_constants: &push_bytes,
                    };
                    let res = executor.execute_graphics_pass(translated, vs, ps.as_ref(), &desc)?;
                    total_gpu_time_ns += res.timing.gpu_time_ns;

                    let safe_name = sanitize_filename(&pass.name);
                    let stem = format!("pass_{:03}_ev_{:03}_{}", pass.pass_index, ev_idx, safe_name);
                    let png_path = opts.out_dir.join(format!("{stem}.png"));
                    res.pixels.write_png(&png_path)?;

                    let rgba32f_path = if matches!(res.pixels, crate::executor::ReadbackPixels::Rgba32f { .. }) {
                        let p = opts.out_dir.join(format!("{stem}.rgba32f"));
                        res.pixels.write_rgba32f(&p)?;
                        Some(p.display().to_string())
                    } else {
                        None
                    };

                    executed_passes.push(ReplayedPassRecord {
                        pass_index: pass.pass_index,
                        pass_name: pass.name.clone(),
                        pass_path: pass.path.clone(),
                        event_index: ev_idx,
                        op: ev.op.clone(),
                        timing: res.timing,
                        png_path: Some(png_path.display().to_string()),
                        rgba32f_path,
                    });
                }
                CompiledPsoKind::Compute { translated, cs } => {
                    let bindings = dummy_res.bindings_for_shaders(&[cs]);
                    let push_bytes = vec![0u8; push_constant_byte_len(&translated.layout_spec)];
                    let dispatch = [
                        ev.args[0].clamp(1, 16),
                        ev.args[1].clamp(1, 16),
                        ev.args[2].clamp(1, 16),
                    ];
                    let desc = ComputePassDesc {
                        name: &pass.name,
                        dispatch,
                        bindings: &bindings,
                        push_constants: &push_bytes,
                    };
                    let res = executor.execute_compute_pass(translated, cs, &desc)?;
                    total_gpu_time_ns += res.timing.gpu_time_ns;
                    executed_passes.push(ReplayedPassRecord {
                        pass_index: pass.pass_index,
                        pass_name: pass.name.clone(),
                        pass_path: pass.path.clone(),
                        event_index: ev_idx,
                        op: ev.op.clone(),
                        timing: res.timing,
                        png_path: None,
                        rgba32f_path: None,
                    });
                }
            }
        }
    }

    dummy_res.destroy(&ctx);
    executor.cache_mut().flush()?;

    let report = ReplayReport {
        manifest_path: manifest_path.display().to_string(),
        out_dir: opts.out_dir.display().to_string(),
        driver: ctx.identity.clone(),
        shaders_translated: translated_shaders.len(),
        shaders_validated,
        psos_compiled: compiled_psos.len(),
        psos_skipped_unsupported,
        passes_executed: executed_passes.len(),
        total_gpu_time_ms: (total_gpu_time_ns as f64) / 1_000_000.0,
        cache_stats: executor.cache().stats(),
        executed_passes,
    };

    let report_path = opts.out_dir.join("replay_report.json");
    let report_json = serde_json::to_string_pretty(&report).unwrap_or_default();
    fs::write(&report_path, report_json)?;

    Ok(report)
}

fn push_constant_byte_len(spec: &crate::pso_map::PipelineLayoutSpec) -> usize {
    spec.push_constant_ranges.first().map(|r| r.size as usize).unwrap_or(0)
}

fn sanitize_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "pass".to_owned()
    } else {
        clean
    }
}

/// Deterministic fallback GPU buffers/textures/samplers for replaying standalone Track 26
/// manifests that do not yet carry captured resource dumps.
struct ReplayDummyResources {
    cbv_buf: GpuBuffer,
    ssbo_buf: GpuBuffer,
    vertex_buf: GpuBuffer,
    index_buf: GpuBuffer,
    tex_2d: GpuImage,
    tex_2d_array: GpuImage,
    tex_3d: GpuImage,
    storage_img_2d: GpuImage,
    sampler: vk::Sampler,
}

impl ReplayDummyResources {
    fn new(ctx: &VkDeviceContext) -> Result<Self, DeviceError> {
        let cbv_buf = ctx.create_host_buffer(
            4096,
            vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;
        // Populate first few float4s with neutral scale=(1,1,0,0) so default VS quads stay visible.
        let mut cbv_init = vec![[1.0f32, 1.0, 0.0, 0.0]; 64];
        cbv_init[0] = [1.0, 1.0, 0.0, 0.0];
        cbv_init[1] = [1.0, 1.0, 0.0, 0.0];
        ctx.write_buffer(&cbv_buf, &cbv_init)?;

        let ssbo_buf = ctx.create_host_buffer(65536, vk::BufferUsageFlags::STORAGE_BUFFER)?;
        let zeros = vec![0u8; 65536];
        ctx.write_buffer_bytes(&ssbo_buf, &zeros)?;

        // Fullscreen quad vertex buffer compatible with `(pos: float4, uv: float2, color: float4)`.
        #[repr(C)]
        #[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
        struct DefaultVert {
            pos: [f32; 4],
            uv: [f32; 2],
            color: [f32; 4],
        }
        let verts = [
            DefaultVert {
                pos: [-1.0, -1.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            DefaultVert {
                pos: [1.0, -1.0, 0.0, 1.0],
                uv: [1.0, 0.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            DefaultVert {
                pos: [1.0, 1.0, 0.0, 1.0],
                uv: [1.0, 1.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            DefaultVert {
                pos: [-1.0, 1.0, 0.0, 1.0],
                uv: [0.0, 1.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            DefaultVert {
                pos: [-1.0, -1.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
            DefaultVert {
                pos: [1.0, 1.0, 0.0, 1.0],
                uv: [1.0, 1.0],
                color: [1.0, 1.0, 1.0, 1.0],
            },
        ];
        let vertex_buf = ctx.create_host_buffer(
            std::mem::size_of_val(&verts) as vk::DeviceSize,
            vk::BufferUsageFlags::VERTEX_BUFFER,
        )?;
        ctx.write_buffer(&vertex_buf, &verts)?;

        let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
        let index_buf = ctx.create_host_buffer(
            std::mem::size_of_val(&indices) as vk::DeviceSize,
            vk::BufferUsageFlags::INDEX_BUFFER,
        )?;
        ctx.write_buffer(&index_buf, &indices)?;

        let tex2d_px: [[f32; 4]; 4] = [
            [0.8, 0.4, 0.2, 1.0],
            [0.2, 0.7, 0.5, 1.0],
            [0.3, 0.5, 0.9, 1.0],
            [0.9, 0.8, 0.3, 1.0],
        ];
        let tex_2d = ctx.create_texture_with_mips(&TextureUploadSpec {
            image_type: vk::ImageType::TYPE_2D,
            view_type: vk::ImageViewType::TYPE_2D,
            format: vk::Format::R32G32B32A32_SFLOAT,
            extent: vk::Extent3D {
                width: 2,
                height: 2,
                depth: 1,
            },
            array_layers: 1,
            usage: vk::ImageUsageFlags::SAMPLED,
            final_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            mips: vec![bytemuck::cast_slice(&tex2d_px)],
        })?;

        let arr_px = [[0.5f32, 0.5, 0.5, 1.0]; 8];
        let tex_2d_array = ctx.create_texture_with_mips(&TextureUploadSpec {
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
            mips: vec![bytemuck::cast_slice(&arr_px)],
        })?;

        let vol_px = [[0.5f32, 0.5, 0.5, 1.0]; 8];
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
            mips: vec![bytemuck::cast_slice(&vol_px)],
        })?;

        let storage_img_2d = ctx.create_texture_with_mips(&TextureUploadSpec {
            image_type: vk::ImageType::TYPE_2D,
            view_type: vk::ImageViewType::TYPE_2D,
            format: vk::Format::R32G32B32A32_SFLOAT,
            extent: vk::Extent3D {
                width: 2,
                height: 2,
                depth: 1,
            },
            array_layers: 1,
            usage: vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            final_layout: vk::ImageLayout::GENERAL,
            mips: vec![bytemuck::cast_slice(&tex2d_px)],
        })?;

        let sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp())?;

        Ok(Self {
            cbv_buf,
            ssbo_buf,
            vertex_buf,
            index_buf,
            tex_2d,
            tex_2d_array,
            tex_3d,
            storage_img_2d,
            sampler,
        })
    }

    fn bindings_for_shaders(&self, shaders: &[&TranslatedShader]) -> Vec<ResourceBinding> {
        let mut out = Vec::new();
        for shader in shaders {
            let _ = ShaderStage::Compute; // keep stage import clear
            for b in &shader.bindings {
                if b.is_bindless_heap {
                    match b.vk_descriptor {
                        VulkanDescriptorKind::SampledImage => {
                            out.push(ResourceBinding::bindless_sampled_image(b.vk_set, 0, &self.tex_2d));
                        }
                        VulkanDescriptorKind::StorageBuffer => {
                            out.push(ResourceBinding::bindless_storage_buffer(b.vk_set, 0, &self.ssbo_buf));
                        }
                        VulkanDescriptorKind::Sampler => {
                            out.push(ResourceBinding::bindless_sampler(b.vk_set, 0, self.sampler));
                        }
                        _ => {}
                    }
                    continue;
                }
                match b.vk_descriptor {
                    VulkanDescriptorKind::UniformBuffer => out.push(ResourceBinding::UniformBuffer {
                        set: b.vk_set,
                        binding: b.vk_binding,
                        array_element: 0,
                        buffer: self.cbv_buf.buffer,
                        offset: 0,
                        range: self.cbv_buf.size,
                    }),
                    VulkanDescriptorKind::StorageBuffer => out.push(ResourceBinding::StorageBuffer {
                        set: b.vk_set,
                        binding: b.vk_binding,
                        array_element: 0,
                        buffer: self.ssbo_buf.buffer,
                        offset: 0,
                        range: self.ssbo_buf.size,
                    }),
                    VulkanDescriptorKind::SampledImage => {
                        let img = match b.kind {
                            ResourceKind::Texture2DArray => &self.tex_2d_array,
                            ResourceKind::Texture3D => &self.tex_3d,
                            _ => &self.tex_2d,
                        };
                        out.push(ResourceBinding::SampledImage {
                            set: b.vk_set,
                            binding: b.vk_binding,
                            array_element: 0,
                            view: img.view,
                            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        });
                    }
                    VulkanDescriptorKind::StorageImage => out.push(ResourceBinding::StorageImage {
                        set: b.vk_set,
                        binding: b.vk_binding,
                        array_element: 0,
                        view: self.storage_img_2d.view,
                        layout: vk::ImageLayout::GENERAL,
                    }),
                    VulkanDescriptorKind::Sampler => out.push(ResourceBinding::Sampler {
                        set: b.vk_set,
                        binding: b.vk_binding,
                        array_element: 0,
                        sampler: self.sampler,
                    }),
                    _ => {}
                }
            }
        }
        out
    }

    fn destroy(&mut self, ctx: &VkDeviceContext) {
        unsafe {
            ctx.device.destroy_sampler(self.sampler, None);
        }
        ctx.destroy_image(std::mem::replace(
            &mut self.tex_2d,
            GpuImage {
                image: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                format: vk::Format::UNDEFINED,
                extent: vk::Extent3D::default(),
                mip_levels: 0,
                array_layers: 0,
                aspect: vk::ImageAspectFlags::empty(),
            },
        ));
        ctx.destroy_image(std::mem::replace(
            &mut self.tex_2d_array,
            GpuImage {
                image: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                format: vk::Format::UNDEFINED,
                extent: vk::Extent3D::default(),
                mip_levels: 0,
                array_layers: 0,
                aspect: vk::ImageAspectFlags::empty(),
            },
        ));
        ctx.destroy_image(std::mem::replace(
            &mut self.tex_3d,
            GpuImage {
                image: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                format: vk::Format::UNDEFINED,
                extent: vk::Extent3D::default(),
                mip_levels: 0,
                array_layers: 0,
                aspect: vk::ImageAspectFlags::empty(),
            },
        ));
        ctx.destroy_image(std::mem::replace(
            &mut self.storage_img_2d,
            GpuImage {
                image: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                format: vk::Format::UNDEFINED,
                extent: vk::Extent3D::default(),
                mip_levels: 0,
                array_layers: 0,
                aspect: vk::ImageAspectFlags::empty(),
            },
        ));
        ctx.destroy_buffer(std::mem::replace(
            &mut self.cbv_buf,
            GpuBuffer {
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                size: 0,
            },
        ));
        ctx.destroy_buffer(std::mem::replace(
            &mut self.ssbo_buf,
            GpuBuffer {
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                size: 0,
            },
        ));
        ctx.destroy_buffer(std::mem::replace(
            &mut self.vertex_buf,
            GpuBuffer {
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                size: 0,
            },
        ));
        ctx.destroy_buffer(std::mem::replace(
            &mut self.index_buf,
            GpuBuffer {
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                size: 0,
            },
        ));
    }
}
