//! Versioned `'ARKV'` C-ABI live execution bridge (`live_bridge`).
//!
//! Exposes `#[no_mangle] pub extern "C"` entry points so `asa-client-prof` can load
//! `ark_vk_pipeline.dll` (`LoadLibrary` / `GetProcAddress`) and drive pass-by-pass real-shader
//! Vulkan 1.3 execution through [`PassCutoverRouter`] and [`PassExecutor`] safely:
//! - FourCC magic (`'ARKV'`) + `PIPELINE_ABI_VERSION` handshake on every descriptor
//! - Compile-time `size_of` and `offset_of!` ABI layout assertions
//! - `std::panic::catch_unwind` FFI panic boundary on every entry point
//! - Poisoned-mutex recovery (`lock_recover`) so a transient panic never wedges subsequent frames
//! - Fail-closed routing to native D3D12 whenever a PSO is unknown, unsupported, invalid, or
//!   missing a verified `E010` pixel-exact receipt

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use ark_dxil_vk::dxil_container::sha256_hex;
use ark_dxil_vk::translator::{
    translate_dxil, ResourceKind, TranslateOptions, TranslatedShader, VulkanDescriptorKind,
};
use ash::vk;

use crate::device::{
    DeviceError, GpuBuffer, GpuImage, SamplerSpec, TextureUploadSpec, VkDeviceContext,
};
use crate::executor::{
    ComputePassDesc, DrawCommand, GraphicsPassDesc, IndexBufferBinding, PassExecutor,
    ResourceBinding,
};
use crate::manifest::{parse_rts0_blob, ManifestPsoKind};
use crate::pass_router::{
    E010ReceiptRecord, NativeFallbackReason, PassCutoverRouter, PassEligibility,
    PassExecutionReceipt, RegisteredPsoEntry,
};
use crate::pso_map::{
    default_compute_pso, default_graphics_pso, TranslatedComputePso, TranslatedGraphicsPso,
};

/// Little-endian FourCC `'ARKV'` identifying the `ark-vk-pipeline` live C-ABI.
pub const PIPELINE_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKV");
/// Current `'ARKV'` C-ABI version.
pub const PIPELINE_ABI_VERSION: u32 = 1;

/// C-ABI status codes (`0` = OK, `< 0` = error).
pub const ARK_VK_OK: i32 = 0;
pub const ARK_VK_ERR_NULL_PTR: i32 = -1;
pub const ARK_VK_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_VK_ERR_INVALID_ARG: i32 = -3;
pub const ARK_VK_ERR_GPU_INIT: i32 = -4;
pub const ARK_VK_ERR_SHADER_TRANSLATE: i32 = -5;
pub const ARK_VK_ERR_SPIRV_INVALID: i32 = -6;
pub const ARK_VK_ERR_PSO_MAP: i32 = -7;
pub const ARK_VK_ERR_EXECUTION: i32 = -8;
pub const ARK_VK_ERR_NO_RECEIPT: i32 = -9;
pub const ARK_VK_ERR_BUFFER_TOO_SMALL: i32 = -10;
pub const ARK_VK_ERR_PANIC: i32 = -99;

/// PSO kind discriminants across the `'ARKV'` C-ABI.
pub const ARK_VK_PSO_KIND_GRAPHICS: u32 = 1;
pub const ARK_VK_PSO_KIND_COMPUTE: u32 = 2;
pub const ARK_VK_PSO_KIND_MESH: u32 = 3;

const MAX_STR_LEN: usize = 4096;
const MAX_DXIL_LEN: usize = 32 * 1024 * 1024;
const MAX_PUSH_CONST_LEN: usize = 256;

/// Pipeline bridge initialization descriptor passed to [`ark_vk_pipeline_create`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPipelineConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub enable_gpu: u32,
    pub validate_spirv: u32,
    pub cache_dir_utf8: *const u8,
    pub cache_dir_len: u64,
    pub icd_path_utf8: *const u8,
    pub icd_path_len: u64,
}

impl Default for ArkVkPipelineConfigC {
    fn default() -> Self {
        Self {
            magic: PIPELINE_ABI_MAGIC, abi_version: PIPELINE_ABI_VERSION, enable_gpu: 1,
            validate_spirv: 1, cache_dir_utf8: core::ptr::null(), cache_dir_len: 0,
            icd_path_utf8: core::ptr::null(), icd_path_len: 0,
        }
    }
}

/// D3D12 PSO + real DXIL bytecode registration descriptor passed to [`ark_vk_pipeline_register_pso`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPsoRegistrationC {
    pub magic: u32,
    pub abi_version: u32,
    pub pso_kind: u32,
    pub rt_count: u32,
    pub rt_dxgi_formats: [u32; 8],
    pub dsv_dxgi_format: u32,
    pub sample_count: u32,
    pub desired_eligibility: u32,
    pub e010_pixel_exact: u32,
    pub e010_delta_e_mean: f64,
    pub e010_delta_e_max: f64,
    pub e010_ssim: f64,
    pub e010_failing_tiles: u32,
    pub _pad0: u32,
    pub pso_hash_utf8: *const u8,
    pub pso_hash_len: u64,
    pub pass_signature_utf8: *const u8,
    pub pass_signature_len: u64,
    pub e010_receipt_hash_utf8: *const u8,
    pub e010_receipt_hash_len: u64,
    pub vs_or_cs_dxil: *const u8,
    pub vs_or_cs_dxil_len: u64,
    pub ps_dxil: *const u8,
    pub ps_dxil_len: u64,
    pub root_sig_rts0: *const u8,
    pub root_sig_rts0_len: u64,
}

impl Default for ArkVkPsoRegistrationC {
    fn default() -> Self {
        let null = core::ptr::null();
        Self {
            magic: PIPELINE_ABI_MAGIC, abi_version: PIPELINE_ABI_VERSION,
            pso_kind: ARK_VK_PSO_KIND_COMPUTE, rt_count: 0, rt_dxgi_formats: [0; 8],
            dsv_dxgi_format: 0, sample_count: 1, desired_eligibility: 0, e010_pixel_exact: 0,
            e010_delta_e_mean: 0.0, e010_delta_e_max: 0.0, e010_ssim: 0.0, e010_failing_tiles: 0,
            _pad0: 0, pso_hash_utf8: null, pso_hash_len: 0, pass_signature_utf8: null,
            pass_signature_len: 0, e010_receipt_hash_utf8: null, e010_receipt_hash_len: 0,
            vs_or_cs_dxil: null, vs_or_cs_dxil_len: 0, ps_dxil: null, ps_dxil_len: 0,
            root_sig_rts0: null, root_sig_rts0_len: 0,
        }
    }
}

/// Per-pass RDG submission descriptor passed to [`ark_vk_pipeline_submit_pass`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPassSubmitC {
    pub magic: u32,
    pub abi_version: u32,
    pub frame_index: u64,
    pub pass_kind: u32,
    pub width: u32,
    pub height: u32,
    pub dispatch_x: u32,
    pub dispatch_y: u32,
    pub dispatch_z: u32,
    pub vertex_or_index_count: u32,
    pub instance_count: u32,
    pub wait_timeline_value: u64,
    pub signal_timeline_value: u64,
    pub pass_name_utf8: *const u8,
    pub pass_name_len: u64,
    pub pass_signature_utf8: *const u8,
    pub pass_signature_len: u64,
    pub pso_hash_utf8: *const u8,
    pub pso_hash_len: u64,
    pub shader_sha256_utf8: *const u8,
    pub shader_sha256_len: u64,
    pub push_constants: *const u8,
    pub push_constants_len: u64,
}

impl Default for ArkVkPassSubmitC {
    fn default() -> Self {
        let null = core::ptr::null();
        Self {
            magic: PIPELINE_ABI_MAGIC, abi_version: PIPELINE_ABI_VERSION, frame_index: 0,
            pass_kind: ARK_VK_PSO_KIND_COMPUTE, width: 64, height: 64, dispatch_x: 1,
            dispatch_y: 1, dispatch_z: 1, vertex_or_index_count: 6, instance_count: 1,
            wait_timeline_value: 0, signal_timeline_value: 0, pass_name_utf8: null,
            pass_name_len: 0, pass_signature_utf8: null, pass_signature_len: 0,
            pso_hash_utf8: null, pso_hash_len: 0, shader_sha256_utf8: null, shader_sha256_len: 0,
            push_constants: null, push_constants_len: 0,
        }
    }
}

/// Fixed-layout C-ABI execution receipt written by [`ark_vk_pipeline_submit_pass`] and
/// [`ark_vk_pipeline_last_receipt`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArkVkPassReceiptC {
    pub magic: u32,
    pub abi_version: u32,
    pub frame_index: u64,
    pub decision: u32,
    pub fallback_reason: u32,
    pub executed_on_vulkan: u32,
    pub replaced_native: u32,
    pub vulkan_gpu_ms: f64,
    pub timeline_fence_value: u64,
    pub pass_name: [u8; 64],
    pub pso_hash: [u8; 65],
    pub spirv_hash: [u8; 65],
    pub e010_receipt_hash: [u8; 65],
    pub _pad: [u8; 5],
}

impl Default for ArkVkPassReceiptC {
    fn default() -> Self {
        Self {
            magic: PIPELINE_ABI_MAGIC, abi_version: PIPELINE_ABI_VERSION, frame_index: 0,
            decision: 0, fallback_reason: 0, executed_on_vulkan: 0, replaced_native: 0,
            vulkan_gpu_ms: 0.0, timeline_fence_value: 0, pass_name: [0; 64], pso_hash: [0; 65],
            spirv_hash: [0; 65], e010_receipt_hash: [0; 65], _pad: [0; 5],
        }
    }
}

// Compile-time `'ARKV'` ABI-1 layout invariants guaranteeing byte-exact parity across Linux & Windows MSVC.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(PIPELINE_ABI_MAGIC == 0x564B_5241);
    assert!(PIPELINE_ABI_VERSION == 1);

    assert!(core::mem::size_of::<ArkVkPipelineConfigC>() == 48);
    assert!(core::mem::offset_of!(ArkVkPipelineConfigC, magic) == 0);
    assert!(core::mem::offset_of!(ArkVkPipelineConfigC, enable_gpu) == 8);
    assert!(core::mem::offset_of!(ArkVkPipelineConfigC, cache_dir_utf8) == 16);
    assert!(core::mem::offset_of!(ArkVkPipelineConfigC, icd_path_utf8) == 32);

    assert!(core::mem::size_of::<ArkVkPsoRegistrationC>() == 192);
    assert!(core::mem::offset_of!(ArkVkPsoRegistrationC, rt_dxgi_formats) == 16);
    assert!(core::mem::offset_of!(ArkVkPsoRegistrationC, desired_eligibility) == 56);
    assert!(core::mem::offset_of!(ArkVkPsoRegistrationC, e010_delta_e_mean) == 64);
    assert!(core::mem::offset_of!(ArkVkPsoRegistrationC, pso_hash_utf8) == 96);
    assert!(core::mem::offset_of!(ArkVkPsoRegistrationC, vs_or_cs_dxil) == 144);
    assert!(core::mem::offset_of!(ArkVkPsoRegistrationC, root_sig_rts0) == 176);

    assert!(core::mem::size_of::<ArkVkPassSubmitC>() == 144);
    assert!(core::mem::offset_of!(ArkVkPassSubmitC, frame_index) == 8);
    assert!(core::mem::offset_of!(ArkVkPassSubmitC, wait_timeline_value) == 48);
    assert!(core::mem::offset_of!(ArkVkPassSubmitC, pass_name_utf8) == 64);
    assert!(core::mem::offset_of!(ArkVkPassSubmitC, pso_hash_utf8) == 96);
    assert!(core::mem::offset_of!(ArkVkPassSubmitC, push_constants) == 128);

    assert!(core::mem::size_of::<ArkVkPassReceiptC>() == 312);
    assert!(core::mem::offset_of!(ArkVkPassReceiptC, decision) == 16);
    assert!(core::mem::offset_of!(ArkVkPassReceiptC, vulkan_gpu_ms) == 32);
    assert!(core::mem::offset_of!(ArkVkPassReceiptC, timeline_fence_value) == 40);
    assert!(core::mem::offset_of!(ArkVkPassReceiptC, pass_name) == 48);
    assert!(core::mem::offset_of!(ArkVkPassReceiptC, pso_hash) == 112);
    assert!(core::mem::offset_of!(ArkVkPassReceiptC, spirv_hash) == 177);
    assert!(core::mem::offset_of!(ArkVkPassReceiptC, e010_receipt_hash) == 242);
};

enum CompiledBridgePso {
    Graphics {
        pso: TranslatedGraphicsPso,
        vs: TranslatedShader,
        ps: Option<TranslatedShader>,
    },
    Compute {
        pso: TranslatedComputePso,
        cs: TranslatedShader,
    },
}

struct BridgeScratchResources {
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

impl BridgeScratchResources {
    fn upload_rgba32f(
        ctx: &VkDeviceContext,
        image_type: vk::ImageType,
        view_type: vk::ImageViewType,
        extent: vk::Extent3D,
        array_layers: u32,
        usage: vk::ImageUsageFlags,
        final_layout: vk::ImageLayout,
        pixels: &[[f32; 4]],
    ) -> Result<GpuImage, DeviceError> {
        ctx.create_texture_with_mips(&TextureUploadSpec {
            image_type,
            view_type,
            format: vk::Format::R32G32B32A32_SFLOAT,
            extent,
            array_layers,
            usage,
            final_layout,
            mips: vec![bytemuck::cast_slice(pixels)],
        })
    }

    fn new(ctx: &VkDeviceContext) -> Result<Self, DeviceError> {
        let cbv_buf = ctx.create_host_buffer(
            4096,
            vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::STORAGE_BUFFER,
        )?;
        ctx.write_buffer(&cbv_buf, &[[1.0f32, 1.0, 0.0, 0.0]; 64])?;
        let ssbo_buf = ctx.create_host_buffer(65536, vk::BufferUsageFlags::STORAGE_BUFFER)?;
        ctx.write_buffer_bytes(&ssbo_buf, &vec![0u8; 65536])?;

        #[repr(C)]
        #[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
        struct DefaultVert {
            pos: [f32; 4],
            uv: [f32; 2],
            color: [f32; 4],
        }
        let verts = [
            DefaultVert { pos: [-1.0, -1.0, 0.25, 1.0], uv: [0.0, 0.0], color: [1.0; 4] },
            DefaultVert { pos: [ 1.0, -1.0, 0.25, 1.0], uv: [1.0, 0.0], color: [1.0; 4] },
            DefaultVert { pos: [ 1.0,  1.0, 0.25, 1.0], uv: [1.0, 1.0], color: [1.0; 4] },
            DefaultVert { pos: [-1.0,  1.0, 0.25, 1.0], uv: [0.0, 1.0], color: [1.0; 4] },
        ];
        let vertex_buf = ctx.create_host_buffer(
            std::mem::size_of_val(&verts) as u64,
            vk::BufferUsageFlags::VERTEX_BUFFER,
        )?;
        ctx.write_buffer(&vertex_buf, &verts)?;
        let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];
        let index_buf = ctx.create_host_buffer(
            std::mem::size_of_val(&indices) as u64,
            vk::BufferUsageFlags::INDEX_BUFFER,
        )?;
        ctx.write_buffer(&index_buf, &indices)?;

        let px4 = [[0.5f32, 0.5, 0.5, 1.0]; 4];
        let px8 = [[0.5f32, 0.5, 0.5, 1.0]; 8];
        let ext2 = vk::Extent3D { width: 2, height: 2, depth: 1 };
        let tex_2d = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D, ext2, 1,
            vk::ImageUsageFlags::SAMPLED, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, &px4,
        )?;
        let tex_2d_array = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D_ARRAY, ext2, 2,
            vk::ImageUsageFlags::SAMPLED, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, &px8,
        )?;
        let tex_3d = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_3D, vk::ImageViewType::TYPE_3D,
            vk::Extent3D { width: 2, height: 2, depth: 2 }, 1,
            vk::ImageUsageFlags::SAMPLED, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, &px8,
        )?;
        let storage_img_2d = Self::upload_rgba32f(
            ctx, vk::ImageType::TYPE_2D, vk::ImageViewType::TYPE_2D, ext2, 1,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::GENERAL, &px4,
        )?;
        let sampler = ctx.create_sampler(&SamplerSpec::nearest_clamp())?;
        Ok(Self {
            cbv_buf, ssbo_buf, vertex_buf, index_buf,
            tex_2d, tex_2d_array, tex_3d, storage_img_2d, sampler,
        })
    }

    fn bindings_for_shaders(&self, shaders: &[&TranslatedShader]) -> Vec<ResourceBinding> {
        let mut out = Vec::new();
        for shader in shaders {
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
                        set: b.vk_set, binding: b.vk_binding, array_element: 0,
                        buffer: self.cbv_buf.buffer, offset: 0, range: self.cbv_buf.size,
                    }),
                    VulkanDescriptorKind::StorageBuffer => out.push(ResourceBinding::StorageBuffer {
                        set: b.vk_set, binding: b.vk_binding, array_element: 0,
                        buffer: self.ssbo_buf.buffer, offset: 0, range: self.ssbo_buf.size,
                    }),
                    VulkanDescriptorKind::SampledImage => {
                        let img = match b.kind {
                            ResourceKind::Texture2DArray => &self.tex_2d_array,
                            ResourceKind::Texture3D => &self.tex_3d,
                            _ => &self.tex_2d,
                        };
                        out.push(ResourceBinding::SampledImage {
                            set: b.vk_set, binding: b.vk_binding, array_element: 0,
                            view: img.view, layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        });
                    }
                    VulkanDescriptorKind::StorageImage => out.push(ResourceBinding::StorageImage {
                        set: b.vk_set, binding: b.vk_binding, array_element: 0,
                        view: self.storage_img_2d.view, layout: vk::ImageLayout::GENERAL,
                    }),
                    VulkanDescriptorKind::Sampler => out.push(ResourceBinding::Sampler {
                        set: b.vk_set, binding: b.vk_binding, array_element: 0, sampler: self.sampler,
                    }),
                    _ => {}
                }
            }
        }
        out
    }

    fn destroy(self, ctx: &VkDeviceContext) {
        unsafe { ctx.device.destroy_sampler(self.sampler, None) };
        ctx.destroy_image(self.tex_2d);
        ctx.destroy_image(self.tex_2d_array);
        ctx.destroy_image(self.tex_3d);
        ctx.destroy_image(self.storage_img_2d);
        ctx.destroy_buffer(self.cbv_buf);
        ctx.destroy_buffer(self.ssbo_buf);
        ctx.destroy_buffer(self.vertex_buf);
        ctx.destroy_buffer(self.index_buf);
    }
}

struct LivePipelineState {
    validate_spirv: bool,
    router: PassCutoverRouter,
    compiled_psos: HashMap<String, CompiledBridgePso>,
    scratch: Option<BridgeScratchResources>,
    executor: Option<PassExecutor>,
    ctx: Option<Arc<VkDeviceContext>>,
}

impl LivePipelineState {
    fn record_failed_pso(
        &mut self,
        pso_hash: &str,
        kind: ManifestPsoKind,
        dxil: &[u8],
        unsupported: Vec<String>,
        detail: impl Into<String>,
    ) {
        let sha = if dxil.is_empty() { String::new() } else { sha256_hex(dxil) };
        self.router.register_pso(RegisteredPsoEntry::failed(
            pso_hash, kind, sha, unsupported, false, false, detail,
        ));
    }
}

impl Drop for LivePipelineState {
    fn drop(&mut self) {
        if let (Some(scratch), Some(ctx)) = (self.scratch.take(), self.ctx.as_ref()) {
            scratch.destroy(ctx);
        }
        self.executor = None;
        self.ctx = None;
    }
}

/// Opaque C-ABI handle owning the pass cutover router and optional live Vulkan 1.3 executor.
pub struct ArkVkPipelineHandle {
    state: Mutex<LivePipelineState>,
}

/// Recovers a potentially poisoned `Mutex` guard so a transient panic never permanently bricks
/// subsequent `'ARKV'` C-ABI calls with `ARK_VK_ERR_PANIC`.
#[inline]
fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn ffi_guard(f: impl FnOnce() -> Result<i32, i32>) -> i32 {
    catch_unwind(AssertUnwindSafe(|| match f() {
        Ok(code) | Err(code) => code,
    }))
    .unwrap_or(ARK_VK_ERR_PANIC)
}

unsafe fn read_bytes<'a>(ptr: *const u8, len: u64, max_len: usize) -> Result<&'a [u8], i32> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(ARK_VK_ERR_NULL_PTR);
    }
    let len_usize = usize::try_from(len).map_err(|_| ARK_VK_ERR_INVALID_ARG)?;
    if len_usize > max_len {
        return Err(ARK_VK_ERR_INVALID_ARG);
    }
    Ok(unsafe { core::slice::from_raw_parts(ptr, len_usize) })
}

unsafe fn read_utf8<'a>(ptr: *const u8, len: u64) -> Result<&'a str, i32> {
    core::str::from_utf8(unsafe { read_bytes(ptr, len, MAX_STR_LEN)? })
        .map_err(|_| ARK_VK_ERR_INVALID_ARG)
}

fn write_c_str_trunc<const N: usize>(dst: &mut [u8; N], src: &str) {
    dst.fill(0);
    if N == 0 {
        return;
    }
    let bytes = src.as_bytes();
    let mut take = bytes.len().min(N - 1);
    while take > 0 && !src.is_char_boundary(take) {
        take -= 1;
    }
    dst[..take].copy_from_slice(&bytes[..take]);
    dst[take] = 0;
}

fn receipt_to_c(r: &PassExecutionReceipt) -> ArkVkPassReceiptC {
    let mut out = ArkVkPassReceiptC {
        magic: PIPELINE_ABI_MAGIC,
        abi_version: PIPELINE_ABI_VERSION,
        frame_index: r.frame_index,
        decision: r.decision as u32,
        fallback_reason: r.fallback_reason as u32,
        executed_on_vulkan: u32::from(r.executed_on_vulkan),
        replaced_native: u32::from(r.replaced_native),
        vulkan_gpu_ms: r.vulkan_gpu_ms,
        timeline_fence_value: r.timeline_fence_value,
        ..ArkVkPassReceiptC::default()
    };
    write_c_str_trunc(&mut out.pass_name, &r.pass_name);
    write_c_str_trunc(&mut out.pso_hash, &r.pso_hash);
    write_c_str_trunc(&mut out.spirv_hash, &r.spirv_hash);
    if let Some(ref h) = r.e010_receipt_hash {
        write_c_str_trunc(&mut out.e010_receipt_hash, h);
    }
    out
}

fn translate_stage_dxil(
    exec: Option<&PassExecutor>,
    bytes: &[u8],
    set_offset: u32,
) -> Result<TranslatedShader, String> {
    let opts = TranslateOptions {
        descriptor_set_offset: set_offset,
        ..TranslateOptions::default()
    };
    if let Some(ex) = exec {
        ex.cache().get_or_translate_dxil(bytes, &opts).map(|(s, _)| s).map_err(|e| e.to_string())
    } else {
        translate_dxil(bytes, &opts).map_err(|e| e.to_string())
    }
}

/// Returns [`PIPELINE_ABI_VERSION`] for fail-closed loader compatibility checks.
#[no_mangle]
pub extern "C" fn ark_vk_pipeline_abi_version() -> u32 {
    PIPELINE_ABI_VERSION
}

/// Creates a new `'ARKV'` real-shader Vulkan 1.3 pipeline & cutover-router handle.
///
/// # Safety
/// `config` and `out_handle` must be valid, properly aligned non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_create(
    config: *const ArkVkPipelineConfigC,
    out_handle: *mut *mut ArkVkPipelineHandle,
) -> i32 {
    ffi_guard(|| {
        if config.is_null() || out_handle.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        unsafe { *out_handle = core::ptr::null_mut() };
        let cfg = unsafe { &*config };
        if cfg.magic != PIPELINE_ABI_MAGIC || cfg.abi_version != PIPELINE_ABI_VERSION {
            return Err(ARK_VK_ERR_ABI_MISMATCH);
        }
        let cache_dir_str = unsafe { read_utf8(cfg.cache_dir_utf8, cfg.cache_dir_len)? };
        let icd_str = unsafe { read_utf8(cfg.icd_path_utf8, cfg.icd_path_len)? };

        let (ctx, executor, scratch) = if cfg.enable_gpu != 0 {
            let icd_path = (!icd_str.is_empty()).then(|| PathBuf::from(icd_str));
            let cache_dir = if cache_dir_str.is_empty() {
                std::env::temp_dir().join(format!("ark-vk-bridge-cache-{}", std::process::id()))
            } else {
                PathBuf::from(cache_dir_str)
            };
            let vk_ctx = Arc::new(VkDeviceContext::new(icd_path.as_deref()).map_err(|_| ARK_VK_ERR_GPU_INIT)?);
            let exec = PassExecutor::new(Arc::clone(&vk_ctx), &cache_dir).map_err(|_| ARK_VK_ERR_GPU_INIT)?;
            let scr = BridgeScratchResources::new(&vk_ctx).map_err(|_| ARK_VK_ERR_GPU_INIT)?;
            (Some(vk_ctx), Some(exec), Some(scr))
        } else {
            (None, None, None)
        };

        unsafe {
            *out_handle = Box::into_raw(Box::new(ArkVkPipelineHandle {
                state: Mutex::new(LivePipelineState {
                    validate_spirv: cfg.validate_spirv != 0,
                    router: PassCutoverRouter::new(),
                    compiled_psos: HashMap::new(),
                    scratch,
                    executor,
                    ctx,
                }),
            }));
        }
        Ok(ARK_VK_OK)
    })
}

/// Registers a captured D3D12 PSO + real DXIL bytecode with the pipeline bridge and router.
///
/// # Safety
/// `handle` and `desc` must be valid non-null pointers; all non-empty slice pointers inside `desc`
/// must remain valid for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_register_pso(
    handle: *mut ArkVkPipelineHandle,
    desc: *const ArkVkPsoRegistrationC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || desc.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let d = unsafe { &*desc };
        if d.magic != PIPELINE_ABI_MAGIC || d.abi_version != PIPELINE_ABI_VERSION {
            return Err(ARK_VK_ERR_ABI_MISMATCH);
        }
        if d.rt_count > 8 {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let pso_hash = unsafe { read_utf8(d.pso_hash_utf8, d.pso_hash_len)? }.to_owned();
        if pso_hash.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let pass_sig = unsafe { read_utf8(d.pass_signature_utf8, d.pass_signature_len)? }.to_owned();
        let e010_hash = unsafe { read_utf8(d.e010_receipt_hash_utf8, d.e010_receipt_hash_len)? }.to_owned();
        let vs_or_cs = unsafe { read_bytes(d.vs_or_cs_dxil, d.vs_or_cs_dxil_len, MAX_DXIL_LEN)? };
        let ps_bytes = unsafe { read_bytes(d.ps_dxil, d.ps_dxil_len, MAX_DXIL_LEN)? };
        let rts0_bytes = unsafe { read_bytes(d.root_sig_rts0, d.root_sig_rts0_len, MAX_DXIL_LEN)? };
        let desired_elig = PassEligibility::from_u32(d.desired_eligibility).ok_or(ARK_VK_ERR_INVALID_ARG)?;

        let mut state = lock_recover(&unsafe { &*handle }.state);
        if d.pso_kind == ARK_VK_PSO_KIND_MESH {
            state.record_failed_pso(
                &pso_hash, ManifestPsoKind::Mesh, vs_or_cs,
                vec!["mesh_shader_pipeline".to_owned()],
                "mesh shader pipeline unsupported for direct Vulkan cutover",
            );
            return Err(ARK_VK_ERR_PSO_MAP);
        }
        if vs_or_cs.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let decoded_rs = if rts0_bytes.is_empty() {
            None
        } else {
            match parse_rts0_blob(rts0_bytes) {
                Ok(rs) => Some(rs),
                Err(e) => {
                    let kind = if d.pso_kind == ARK_VK_PSO_KIND_GRAPHICS {
                        ManifestPsoKind::Graphics
                    } else {
                        ManifestPsoKind::Compute
                    };
                    state.record_failed_pso(&pso_hash, kind, vs_or_cs, Vec::new(), format!("RTS0 decode failed: {e}"));
                    return Err(ARK_VK_ERR_PSO_MAP);
                }
            }
        };

        let validate = state.validate_spirv;
        let (entry, compiled) = match d.pso_kind {
            ARK_VK_PSO_KIND_GRAPHICS => {
                let vs = match translate_stage_dxil(state.executor.as_ref(), vs_or_cs, 0) {
                    Ok(s) => s,
                    Err(err) => {
                        state.record_failed_pso(&pso_hash, ManifestPsoKind::Graphics, vs_or_cs, Vec::new(), format!("VS translation failed: {err}"));
                        return Err(ARK_VK_ERR_SHADER_TRANSLATE);
                    }
                };
                let ps = if ps_bytes.is_empty() {
                    None
                } else {
                    match translate_stage_dxil(state.executor.as_ref(), ps_bytes, 1) {
                        Ok(s) => Some(s),
                        Err(err) => {
                            state.record_failed_pso(&pso_hash, ManifestPsoKind::Graphics, ps_bytes, Vec::new(), format!("PS translation failed: {err}"));
                            return Err(ARK_VK_ERR_SHADER_TRANSLATE);
                        }
                    }
                };
                let mut stages: Vec<(&str, &TranslatedShader)> = vec![("VS", &vs)];
                if let Some(ref p) = ps { stages.push(("PS", p)); }
                let mut entry = RegisteredPsoEntry::from_translated_shaders(&pso_hash, ManifestPsoKind::Graphics, &stages, validate);
                if !entry.spirv_valid {
                    state.router.register_pso(entry);
                    return Err(ARK_VK_ERR_SPIRV_INVALID);
                }
                let rt_formats = &d.rt_dxgi_formats[..(d.rt_count as usize)];
                let mut pso_rec = default_graphics_pso(
                    &pso_hash, &vs.reflection.sha256,
                    ps.as_ref().map(|p| p.reflection.sha256.as_str()).unwrap_or(""),
                    rt_formats, (d.dsv_dxgi_format != 0).then_some(d.dsv_dxgi_format),
                );
                if ps.is_none() { pso_rec.shaders.remove("PS"); }
                let translated = match TranslatedGraphicsPso::from_manifest(&pso_rec, &vs, ps.as_ref(), decoded_rs.as_ref(), None) {
                    Ok(t) => t,
                    Err(e) => {
                        entry.pso_translated = false;
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("graphics PSO map failed: {e}"));
                        state.router.register_pso(entry);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                };
                if let Some(exec) = state.executor.as_mut() {
                    if let Err(e) = exec.cache_mut().get_or_create_graphics_pipeline(&translated, &vs, ps.as_ref()) {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("VkPipeline compile failed: {e}"));
                        state.router.register_pso(entry);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                }
                (entry, CompiledBridgePso::Graphics { pso: translated, vs, ps })
            }
            ARK_VK_PSO_KIND_COMPUTE => {
                let cs = match translate_stage_dxil(state.executor.as_ref(), vs_or_cs, 0) {
                    Ok(s) => s,
                    Err(err) => {
                        state.record_failed_pso(&pso_hash, ManifestPsoKind::Compute, vs_or_cs, Vec::new(), format!("CS translation failed: {err}"));
                        return Err(ARK_VK_ERR_SHADER_TRANSLATE);
                    }
                };
                let mut entry = RegisteredPsoEntry::from_translated_shaders(&pso_hash, ManifestPsoKind::Compute, &[("CS", &cs)], validate);
                if !entry.spirv_valid {
                    state.router.register_pso(entry);
                    return Err(ARK_VK_ERR_SPIRV_INVALID);
                }
                let pso_rec = default_compute_pso(&pso_hash, &cs.reflection.sha256);
                let translated = match TranslatedComputePso::from_manifest(&pso_rec, &cs, decoded_rs.as_ref()) {
                    Ok(t) => t,
                    Err(e) => {
                        entry.pso_translated = false;
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("compute PSO map failed: {e}"));
                        state.router.register_pso(entry);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                };
                if let Some(exec) = state.executor.as_mut() {
                    if let Err(e) = exec.cache_mut().get_or_create_compute_pipeline(&translated, &cs) {
                        entry.pipeline_ready = false;
                        entry.validation_detail = Some(format!("VkPipeline compile failed: {e}"));
                        state.router.register_pso(entry);
                        return Err(ARK_VK_ERR_PSO_MAP);
                    }
                }
                (entry, CompiledBridgePso::Compute { pso: translated, cs })
            }
            _ => return Err(ARK_VK_ERR_INVALID_ARG),
        };

        let (dxil_sha, spv_sha) = (entry.dxil_sha256.clone(), entry.spirv_sha256.clone());
        let has_unsupported = !entry.unsupported_features.is_empty();
        state.router.register_pso(entry);
        state.compiled_psos.insert(pso_hash.clone(), compiled);

        if !pass_sig.is_empty() {
            let receipt = (!e010_hash.is_empty()).then(|| E010ReceiptRecord {
                receipt_hash: e010_hash,
                pass_signature: pass_sig.clone(),
                pso_hash: pso_hash.clone(),
                spirv_sha256: spv_sha,
                pixel_exact: d.e010_pixel_exact != 0,
                delta_e_mean: d.e010_delta_e_mean,
                delta_e_max: d.e010_delta_e_max,
                ssim: d.e010_ssim,
                failing_tile_count: d.e010_failing_tiles as usize,
                reference_png: None,
                vulkan_png: None,
            });
            let _ = state.router.set_pass_policy(pass_sig, pso_hash, dxil_sha, desired_elig, receipt);
        }
        Ok(if has_unsupported { ARK_VK_ERR_PSO_MAP } else { ARK_VK_OK })
    })
}

/// Routes and (when eligible) executes one RDG pass on Vulkan 1.3, writing [`ArkVkPassReceiptC`].
///
/// # Safety
/// `handle` and `submit` must be valid non-null pointers; `out_receipt` may be null.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_submit_pass(
    handle: *mut ArkVkPipelineHandle,
    submit: *const ArkVkPassSubmitC,
    out_receipt: *mut ArkVkPassReceiptC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || submit.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let s = unsafe { &*submit };
        if s.magic != PIPELINE_ABI_MAGIC || s.abi_version != PIPELINE_ABI_VERSION {
            return Err(ARK_VK_ERR_ABI_MISMATCH);
        }
        let pass_name = unsafe { read_utf8(s.pass_name_utf8, s.pass_name_len)? }.to_owned();
        if pass_name.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let pass_sig_raw = unsafe { read_utf8(s.pass_signature_utf8, s.pass_signature_len)? };
        let pass_sig = if pass_sig_raw.is_empty() { pass_name.clone() } else { pass_sig_raw.to_owned() };
        let pso_hash = unsafe { read_utf8(s.pso_hash_utf8, s.pso_hash_len)? }.to_owned();
        if pso_hash.is_empty() {
            return Err(ARK_VK_ERR_INVALID_ARG);
        }
        let shader_sha = {
            let v = unsafe { read_utf8(s.shader_sha256_utf8, s.shader_sha256_len)? };
            (!v.is_empty()).then(|| v.to_owned())
        };
        let push_bytes = unsafe { read_bytes(s.push_constants, s.push_constants_len, MAX_PUSH_CONST_LEN)? };

        let mut state = lock_recover(&unsafe { &*handle }.state);
        let decision = state.router.route_pass(&pass_sig, &pso_hash, shader_sha.as_deref());
        let explicit_fence = (s.signal_timeline_value != 0).then_some(s.signal_timeline_value);

        if !decision.execute_on_vulkan {
            let receipt = state.router.record_receipt(
                s.frame_index, &pass_name, &pass_sig, &pso_hash, &decision, 0.0, None,
            );
            if !out_receipt.is_null() {
                unsafe { *out_receipt = receipt_to_c(&receipt) };
            }
            return Ok(ARK_VK_OK);
        }

        let mut gpu_ms = 0.0f64;
        if state.executor.is_some() && state.scratch.is_some() {
            let LivePipelineState { ref mut executor, ref scratch, ref compiled_psos, .. } = *state;
            let exec = executor.as_mut().expect("executor present");
            let scr = scratch.as_ref().expect("scratch present");
            let exec_result: Result<f64, String> = match compiled_psos.get(&pso_hash) {
                Some(CompiledBridgePso::Compute { pso, cs }) => {
                    let bindings = scr.bindings_for_shaders(&[cs]);
                    let needed_pc = pso.layout_spec.push_constant_ranges.first().map(|r| r.size as usize).unwrap_or(0);
                    let mut pc_buf = vec![0u8; needed_pc.max(push_bytes.len())];
                    pc_buf[..push_bytes.len()].copy_from_slice(push_bytes);
                    exec.execute_compute_pass(
                        pso, cs,
                        &ComputePassDesc {
                            name: &pass_name,
                            dispatch: [s.dispatch_x.clamp(1, 64), s.dispatch_y.clamp(1, 64), s.dispatch_z.clamp(1, 64)],
                            bindings: &bindings,
                            push_constants: &pc_buf[..needed_pc],
                        },
                    )
                    .map(|r| r.timing.gpu_time_ms)
                    .map_err(|e| e.to_string())
                }
                Some(CompiledBridgePso::Graphics { pso, vs, ps }) => {
                    let mut shaders: Vec<&TranslatedShader> = vec![vs];
                    if let Some(p) = ps { shaders.push(p); }
                    let bindings = scr.bindings_for_shaders(&shaders);
                    let needed_pc = pso.layout_spec.push_constant_ranges.first().map(|r| r.size as usize).unwrap_or(0);
                    let mut pc_buf = vec![0u8; needed_pc.max(push_bytes.len())];
                    pc_buf[..push_bytes.len()].copy_from_slice(push_bytes);
                    let vbs = [&scr.vertex_buf];
                    exec.execute_graphics_pass(
                        pso, vs, ps.as_ref(),
                        &GraphicsPassDesc {
                            name: &pass_name,
                            width: s.width.clamp(1, 4096),
                            height: s.height.clamp(1, 4096),
                            clear_color: [0.0, 0.0, 0.0, 1.0],
                            clear_depth: 1.0,
                            clear_stencil: 0,
                            vertex_buffers: if pso.vertex_bindings.is_empty() { &[] } else { &vbs },
                            index_buffer: Some(IndexBufferBinding {
                                buffer: &scr.index_buf, index_type: vk::IndexType::UINT16, offset: 0,
                            }),
                            draw: DrawCommand::DrawIndexed {
                                index_count: s.vertex_or_index_count.clamp(3, 6),
                                instance_count: s.instance_count.max(1),
                                first_index: 0, vertex_offset: 0, first_instance: 0,
                            },
                            bindings: &bindings,
                            push_constants: &pc_buf[..needed_pc],
                        },
                    )
                    .map(|r| r.timing.gpu_time_ms)
                    .map_err(|e| e.to_string())
                }
                None => Err(format!("compiled PSO `{pso_hash}` missing from bridge table")),
            };
            match exec_result {
                Ok(ms) => gpu_ms = ms,
                Err(err_msg) => {
                    let receipt = state.router.record_runtime_fallback(
                        s.frame_index, &pass_name, &pass_sig, &pso_hash,
                        NativeFallbackReason::ExecutionFailed, err_msg,
                    );
                    if !out_receipt.is_null() {
                        unsafe { *out_receipt = receipt_to_c(&receipt) };
                    }
                    return Err(ARK_VK_ERR_EXECUTION);
                }
            }
        }

        let receipt = state.router.record_receipt(
            s.frame_index, &pass_name, &pass_sig, &pso_hash, &decision, gpu_ms, explicit_fence,
        );
        if !out_receipt.is_null() {
            unsafe { *out_receipt = receipt_to_c(&receipt) };
        }
        Ok(ARK_VK_OK)
    })
}

/// Copies the most recent [`ArkVkPassReceiptC`] into `out_receipt`.
///
/// # Safety
/// `handle` and `out_receipt` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_last_receipt(
    handle: *const ArkVkPipelineHandle,
    out_receipt: *mut ArkVkPassReceiptC,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_receipt.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let state = lock_recover(&unsafe { &*handle }.state);
        let last = state.router.last_receipt().ok_or(ARK_VK_ERR_NO_RECEIPT)?;
        unsafe { *out_receipt = receipt_to_c(last) };
        Ok(ARK_VK_OK)
    })
}

/// Serializes the most recent [`PassExecutionReceipt`] to UTF-8 JSON for `ark-render-lint`.
///
/// # Safety
/// `handle`, `out_buf`, and `out_written` must be valid non-null pointers.
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_last_receipt_json(
    handle: *const ArkVkPipelineHandle,
    out_buf: *mut u8,
    out_cap: usize,
    out_written: *mut usize,
) -> i32 {
    ffi_guard(|| {
        if handle.is_null() || out_written.is_null() {
            return Err(ARK_VK_ERR_NULL_PTR);
        }
        let state = lock_recover(&unsafe { &*handle }.state);
        let last = state.router.last_receipt().ok_or(ARK_VK_ERR_NO_RECEIPT)?;
        let json = serde_json::to_string(last).map_err(|_| ARK_VK_ERR_EXECUTION)?;
        let bytes = json.as_bytes();
        unsafe { *out_written = bytes.len() };
        if out_buf.is_null() || out_cap < bytes.len() {
            return Err(ARK_VK_ERR_BUFFER_TOO_SMALL);
        }
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, bytes.len()) };
        Ok(ARK_VK_OK)
    })
}

/// Drains GPU work and destroys an [`ArkVkPipelineHandle`] cleanly (null-safe, `0` leaks).
///
/// # Safety
/// `handle` must be null or a live pointer returned by [`ark_vk_pipeline_create`].
#[no_mangle]
pub unsafe extern "C" fn ark_vk_pipeline_destroy(handle: *mut ArkVkPipelineHandle) -> i32 {
    ffi_guard(|| {
        if handle.is_null() {
            return Ok(ARK_VK_OK);
        }
        let boxed = unsafe { Box::from_raw(handle) };
        let mut state = boxed.state.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut exec) = state.executor {
            let _ = exec.cache_mut().flush();
        }
        drop(state);
        Ok(ARK_VK_OK)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    use ark_dxil_vk::difftest::{FIXTURE_CS_ALU, FIXTURE_MS_CLUSTER, FIXTURE_PS_MAT, FIXTURE_VS_MAT};
    use crate::pass_router::{combine_stage_hashes, spirv_words_sha256};

    fn c_buf_to_str(buf: &[u8]) -> &str {
        CStr::from_bytes_until_nul(buf).unwrap().to_str().unwrap()
    }

    #[test]
    fn arkv_cabi_validates_handshake_fail_closed_and_executes_real_vulkan_passes() {
        assert_eq!(ark_vk_pipeline_abi_version(), PIPELINE_ABI_VERSION);
        let mut handle = core::ptr::null_mut();
        unsafe {
            assert_eq!(ark_vk_pipeline_create(core::ptr::null(), &mut handle), ARK_VK_ERR_NULL_PTR);
            let bad = ArkVkPipelineConfigC { magic: 0xDEAD_BEEF, ..Default::default() };
            assert_eq!(ark_vk_pipeline_create(&bad, &mut handle), ARK_VK_ERR_ABI_MISMATCH);

            let cache_dir = std::env::temp_dir()
                .join(format!("ark-vk-cabi-test-{}", std::process::id()))
                .to_string_lossy()
                .into_owned();
            let cfg = ArkVkPipelineConfigC {
                enable_gpu: 1, validate_spirv: 1,
                cache_dir_utf8: cache_dir.as_ptr(), cache_dir_len: cache_dir.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_last_receipt(handle, &mut rec), ARK_VK_ERR_NO_RECEIPT);

            // Unknown PSO -> NativeOnly(UnknownPso)
            let sub_u = ArkVkPassSubmitC {
                frame_index: 1,
                pass_name_utf8: "RDG/Unknown".as_ptr(), pass_name_len: 11,
                pso_hash_utf8: "pso_unregistered".as_ptr(), pso_hash_len: 16,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_u, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.fallback_reason, rec.executed_on_vulkan, rec.timeline_fence_value),
                (PassEligibility::NativeOnly as u32, NativeFallbackReason::UnknownPso as u32, 0, 0));

            // Mesh PSO -> rejected & routes fail-closed to NativeOnly(UnsupportedShaderFeature)
            let reg_m = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_MESH,
                pso_hash_utf8: "pso_mesh_0".as_ptr(), pso_hash_len: 10,
                vs_or_cs_dxil: FIXTURE_MS_CLUSTER.as_ptr(), vs_or_cs_dxil_len: FIXTURE_MS_CLUSTER.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_m), ARK_VK_ERR_PSO_MAP);
            let sub_m = ArkVkPassSubmitC {
                frame_index: 1, pass_name_utf8: "RDG/Mesh".as_ptr(), pass_name_len: 8,
                pso_hash_utf8: "pso_mesh_0".as_ptr(), pso_hash_len: 10, ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_m, &mut rec), ARK_VK_OK);
            assert_eq!(rec.fallback_reason, NativeFallbackReason::UnsupportedShaderFeature as u32);

            // Real Compute PSO with bound E010 receipt -> PixelExactCutover on Vulkan
            let cs = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
            let cs_spv = spirv_words_sha256(&cs.spirv);
            let (cs_sig, cs_pso) = ("RDG/ComputeAlu#v1", "pso_cabi_cs_alu");
            let cs_e010 = E010ReceiptRecord::compute_hash(cs_sig, cs_pso, &cs_spv, true, 0.0, 0.0, 1.0, 0);
            let reg_cs = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_COMPUTE,
                desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1, e010_ssim: 1.0,
                pso_hash_utf8: cs_pso.as_ptr(), pso_hash_len: cs_pso.len() as u64,
                pass_signature_utf8: cs_sig.as_ptr(), pass_signature_len: cs_sig.len() as u64,
                e010_receipt_hash_utf8: cs_e010.as_ptr(), e010_receipt_hash_len: cs_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_CS_ALU.as_ptr(), vs_or_cs_dxil_len: FIXTURE_CS_ALU.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_cs), ARK_VK_OK);
            let sub_cs = ArkVkPassSubmitC {
                frame_index: 2, pass_kind: ARK_VK_PSO_KIND_COMPUTE, dispatch_x: 2,
                pass_name_utf8: "ComputeAlu".as_ptr(), pass_name_len: 10,
                pass_signature_utf8: cs_sig.as_ptr(), pass_signature_len: cs_sig.len() as u64,
                pso_hash_utf8: cs_pso.as_ptr(), pso_hash_len: cs_pso.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_cs, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.executed_on_vulkan, rec.replaced_native, rec.timeline_fence_value),
                (PassEligibility::PixelExactCutover as u32, 1, 1, 1));
            assert_eq!(c_buf_to_str(&rec.spirv_hash), cs_spv);

            // Real Graphics VS+PS PSO with bound E010 receipt -> PixelExactCutover on Vulkan
            let vs = translate_dxil(FIXTURE_VS_MAT, &TranslateOptions::default()).unwrap();
            let ps = translate_dxil(
                FIXTURE_PS_MAT,
                &TranslateOptions { descriptor_set_offset: 1, ..Default::default() },
            )
            .unwrap();
            let gfx_spv = combine_stage_hashes(&[
                ("VS", &spirv_words_sha256(&vs.spirv)),
                ("PS", &spirv_words_sha256(&ps.spirv)),
            ]);
            let (gfx_sig, gfx_pso) = ("RDG/BasePass/Material#v1", "pso_cabi_gfx_mat");
            let gfx_e010 = E010ReceiptRecord::compute_hash(gfx_sig, gfx_pso, &gfx_spv, true, 0.0, 0.0, 1.0, 0);
            let mut rt_fmts = [0u32; 8];
            rt_fmts[0] = 28;
            let reg_gfx = ArkVkPsoRegistrationC {
                pso_kind: ARK_VK_PSO_KIND_GRAPHICS, rt_count: 1, rt_dxgi_formats: rt_fmts,
                dsv_dxgi_format: 40, desired_eligibility: PassEligibility::PixelExactCutover as u32,
                e010_pixel_exact: 1, e010_ssim: 1.0,
                pso_hash_utf8: gfx_pso.as_ptr(), pso_hash_len: gfx_pso.len() as u64,
                pass_signature_utf8: gfx_sig.as_ptr(), pass_signature_len: gfx_sig.len() as u64,
                e010_receipt_hash_utf8: gfx_e010.as_ptr(), e010_receipt_hash_len: gfx_e010.len() as u64,
                vs_or_cs_dxil: FIXTURE_VS_MAT.as_ptr(), vs_or_cs_dxil_len: FIXTURE_VS_MAT.len() as u64,
                ps_dxil: FIXTURE_PS_MAT.as_ptr(), ps_dxil_len: FIXTURE_PS_MAT.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_register_pso(handle, &reg_gfx), ARK_VK_OK);
            let sub_gfx = ArkVkPassSubmitC {
                frame_index: 2, pass_kind: ARK_VK_PSO_KIND_GRAPHICS, width: 32, height: 32,
                pass_name_utf8: "BasePass".as_ptr(), pass_name_len: 8,
                pass_signature_utf8: gfx_sig.as_ptr(), pass_signature_len: gfx_sig.len() as u64,
                pso_hash_utf8: gfx_pso.as_ptr(), pso_hash_len: gfx_pso.len() as u64,
                ..Default::default()
            };
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub_gfx, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.executed_on_vulkan, rec.replaced_native, rec.timeline_fence_value),
                (PassEligibility::PixelExactCutover as u32, 1, 1, 2));

            let mut last = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_last_receipt(handle, &mut last), ARK_VK_OK);
            assert_eq!((last.timeline_fence_value, c_buf_to_str(&last.pso_hash)), (2, gfx_pso));

            let mut json_buf = vec![0u8; 2048];
            let mut written = 0usize;
            assert_eq!(
                ark_vk_pipeline_last_receipt_json(handle, json_buf.as_mut_ptr(), json_buf.len(), &mut written),
                ARK_VK_OK
            );
            let parsed: PassExecutionReceipt = serde_json::from_slice(&json_buf[..written]).unwrap();
            assert_eq!((parsed.decision, parsed.timeline_fence_value), (PassEligibility::PixelExactCutover, 2));

            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
            assert_eq!(ark_vk_pipeline_destroy(core::ptr::null_mut()), ARK_VK_OK);
            let _ = std::fs::remove_dir_all(&cache_dir);
        }
    }

    #[test]
    fn poisoned_mutex_recovers_cleanly_across_cabi_calls() {
        let mut handle = core::ptr::null_mut();
        let cfg = ArkVkPipelineConfigC { enable_gpu: 0, validate_spirv: 1, ..Default::default() };
        unsafe {
            assert_eq!(ark_vk_pipeline_create(&cfg, &mut handle), ARK_VK_OK);
            let raw_addr = handle as usize;
            let _ = std::thread::spawn(move || {
                let h = &*(raw_addr as *const ArkVkPipelineHandle);
                let _guard = h.state.lock().unwrap();
                panic!("simulated transient panic while holding pipeline mutex");
            })
            .join();
            assert!((*handle).state.is_poisoned());

            let sub = ArkVkPassSubmitC {
                frame_index: 99,
                pass_name_utf8: "AfterPoison".as_ptr(), pass_name_len: 11,
                pso_hash_utf8: "pso_missing".as_ptr(), pso_hash_len: 11,
                ..Default::default()
            };
            let mut rec = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_submit_pass(handle, &sub, &mut rec), ARK_VK_OK);
            assert_eq!((rec.decision, rec.fallback_reason, c_buf_to_str(&rec.pass_name)),
                (PassEligibility::NativeOnly as u32, NativeFallbackReason::UnknownPso as u32, "AfterPoison"));

            let mut last = ArkVkPassReceiptC::default();
            assert_eq!(ark_vk_pipeline_last_receipt(handle, &mut last), ARK_VK_OK);
            assert_eq!(last.frame_index, 99);
            assert_eq!(ark_vk_pipeline_destroy(handle), ARK_VK_OK);
        }
    }
}
