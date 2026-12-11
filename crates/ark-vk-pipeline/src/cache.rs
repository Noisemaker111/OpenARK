//! Persistent `VkPipelineCache`, `VkShaderModule`, and `VkPipeline` cache keyed by
//! `pso_hash + driver_uuid` (plus vendor/device/driver identity) with atomic disk persistence
//! and automatic corruption / driver-upgrade recovery.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ark_dxil_vk::cache::SpirvDiskCache;
use ark_dxil_vk::dxil_container::sha256_hex;
use ark_dxil_vk::translator::{TranslateOptions, TranslatedShader};
use ash::vk;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::device::{DriverIdentity, VkDeviceContext};
use crate::pso_map::{PipelineLayoutSpec, TranslatedComputePso, TranslatedGraphicsPso};

static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("I/O error in pipeline cache at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Vulkan call `{op}` failed in pipeline cache: {err:?}")]
    Vulkan { op: &'static str, err: vk::Result },
    #[error("DXIL -> SPIR-V cache error: {0}")]
    SpirvCache(String),
    #[error("invalid entry point `{0}` contains interior NUL byte")]
    InvalidEntryPoint(String),
}

/// Composite key uniquely identifying a compiled Vulkan pipeline for a specific GPU & driver.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PsoCacheKey {
    pub pso_hash: String,
    pub driver_uuid: String,
}

impl PsoCacheKey {
    pub fn new(pso_hash: impl Into<String>, identity: &DriverIdentity) -> Self {
        Self {
            pso_hash: pso_hash.into(),
            driver_uuid: identity.pipeline_cache_uuid_hex.clone(),
        }
    }

    pub fn disk_stem(&self) -> String {
        let short_pso = &self.pso_hash[..self.pso_hash.len().min(32)];
        format!("{short_pso}_{}", self.driver_uuid)
    }
}

/// Live Vulkan handles owned by the cache for one compiled PSO.
#[derive(Debug, Clone)]
pub struct CachedPipeline {
    pub pso_hash: String,
    pub pipeline: vk::Pipeline,
    pub pipeline_layout: vk::PipelineLayout,
    pub descriptor_set_layouts: Vec<vk::DescriptorSetLayout>,
    pub layout_spec: PipelineLayoutSpec,
    pub from_memory_cache: bool,
    pub from_disk_cache: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CacheStats {
    pub driver_fingerprint: String,
    pub pipeline_cache_uuid_hex: String,
    pub spirv_hits: u64,
    pub spirv_misses: u64,
    pub shader_module_hits: u64,
    pub shader_module_misses: u64,
    pub pipeline_mem_hits: u64,
    pub pipeline_mem_misses: u64,
    pub pipeline_disk_warm_hits: u64,
    pub pipeline_disk_cold_builds: u64,
    pub master_cache_loaded_bytes: usize,
    pub master_cache_flushed_bytes: usize,
    pub corrupted_blobs_recovered: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PsoDiskMeta {
    pso_hash: String,
    driver_fingerprint: String,
    pipeline_cache_uuid_hex: String,
    vkpc_bytes: usize,
}

/// Validate Vulkan 1.x `VkPipelineCacheHeaderVersionOne` (32-byte header) against the current
/// physical device's vendor ID, device ID, and `pipelineCacheUUID`.
pub fn validate_vk_pipeline_cache_header(
    bytes: &[u8],
    identity: &DriverIdentity,
) -> bool {
    if bytes.len() < 32 {
        return false;
    }
    let header_size = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let header_version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let vendor_id = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let device_id = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let uuid = &bytes[16..32];

    header_size >= 32
        && header_version == vk::PipelineCacheHeaderVersion::ONE.as_raw() as u32
        && vendor_id == identity.vendor_id
        && device_id == identity.device_id
        && uuid == identity.pipeline_cache_uuid
}

fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), CacheError> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|source| CacheError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("cache");
    let tmp = target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp).map_err(|source| CacheError::Io {
            path: tmp.clone(),
            source,
        })?;
        f.write_all(bytes).map_err(|source| CacheError::Io {
            path: tmp.clone(),
            source,
        })?;
        f.sync_all().map_err(|source| CacheError::Io {
            path: tmp.clone(),
            source,
        })?;
    }
    if let Err(err) = fs::rename(&tmp, target) {
        if target.exists() {
            let _ = fs::remove_file(target);
            fs::rename(&tmp, target).map_err(|source| {
                let _ = fs::remove_file(&tmp);
                CacheError::Io {
                    path: target.to_path_buf(),
                    source,
                }
            })?;
        } else {
            let _ = fs::remove_file(&tmp);
            return Err(CacheError::Io {
                path: target.to_path_buf(),
                source: err,
            });
        }
    }
    Ok(())
}

/// Manages persistent on-disk `VkPipelineCache`, SPIR-V disk cache, `VkShaderModule` reuse, and
/// compiled graphics/compute `VkPipeline` objects for a `VkDeviceContext`.
pub struct PipelineCacheManager {
    ctx: Arc<VkDeviceContext>,
    cache_dir: PathBuf,
    master_cache_path: PathBuf,
    pso_dir: PathBuf,
    master_vk_cache: vk::PipelineCache,
    spirv_cache: SpirvDiskCache,
    shader_modules: HashMap<String, vk::ShaderModule>,
    pipelines: HashMap<PsoCacheKey, CachedPipeline>,
    stats: CacheStats,
}

impl PipelineCacheManager {
    /// Open or initialize a persistent pipeline & shader cache at `cache_dir` for `ctx`.
    pub fn open(ctx: Arc<VkDeviceContext>, cache_dir: &Path) -> Result<Self, CacheError> {
        let pso_dir = cache_dir.join("pso");
        let spirv_dir = cache_dir.join("spirv");
        fs::create_dir_all(&pso_dir).map_err(|source| CacheError::Io {
            path: pso_dir.clone(),
            source,
        })?;

        let spirv_cache = SpirvDiskCache::open(&spirv_dir)
            .map_err(|e| CacheError::SpirvCache(e.to_string()))?;

        let master_cache_path = cache_dir.join(format!(
            "vk_pipeline_cache_{}.vkpc",
            ctx.identity.driver_fingerprint
        ));

        let mut stats = CacheStats {
            driver_fingerprint: ctx.identity.driver_fingerprint.clone(),
            pipeline_cache_uuid_hex: ctx.identity.pipeline_cache_uuid_hex.clone(),
            ..CacheStats::default()
        };

        let initial_bytes = if master_cache_path.is_file() {
            match fs::read(&master_cache_path) {
                Ok(raw) if validate_vk_pipeline_cache_header(&raw, &ctx.identity) => {
                    stats.master_cache_loaded_bytes = raw.len();
                    raw
                }
                Ok(_) | Err(_) => {
                    stats.corrupted_blobs_recovered += 1;
                    let _ = fs::remove_file(&master_cache_path);
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let cache_info = vk::PipelineCacheCreateInfo::default().initial_data(&initial_bytes);
        let master_vk_cache = unsafe { ctx.device.create_pipeline_cache(&cache_info, None) }
            .map_err(|err| CacheError::Vulkan {
                op: "create_pipeline_cache(master)",
                err,
            })?;

        Ok(Self {
            ctx,
            cache_dir: cache_dir.to_path_buf(),
            master_cache_path,
            pso_dir,
            master_vk_cache,
            spirv_cache,
            shader_modules: HashMap::new(),
            pipelines: HashMap::new(),
            stats,
        })
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn master_cache_path(&self) -> &Path {
        &self.master_cache_path
    }

    pub fn pso_cache_path(&self, key: &PsoCacheKey) -> PathBuf {
        self.pso_dir.join(format!("{}.vkpc", key.disk_stem()))
    }

    pub fn stats(&self) -> CacheStats {
        let mut s = self.stats.clone();
        let spv_stats = self.spirv_cache.stats();
        s.spirv_hits = spv_stats.hits;
        s.spirv_misses = spv_stats.misses;
        s
    }

    /// Translate DXIL -> SPIR-V through the persistent content-addressed `SpirvDiskCache`.
    pub fn get_or_translate_dxil(
        &self,
        dxil_bytes: &[u8],
        options: &TranslateOptions,
    ) -> Result<(TranslatedShader, bool), CacheError> {
        self.spirv_cache
            .get_or_translate(dxil_bytes, options)
            .map_err(|e| CacheError::SpirvCache(e.to_string()))
    }

    /// Retrieve or create a `VkShaderModule` deduplicated by SPIR-V SHA-256.
    pub fn get_or_create_shader_module(
        &mut self,
        spirv_words: &[u32],
    ) -> Result<vk::ShaderModule, CacheError> {
        let key = sha256_hex(bytemuck::cast_slice(spirv_words));
        if let Some(&module) = self.shader_modules.get(&key) {
            self.stats.shader_module_hits += 1;
            return Ok(module);
        }
        self.stats.shader_module_misses += 1;
        let info = vk::ShaderModuleCreateInfo::default().code(spirv_words);
        let module = unsafe { self.ctx.device.create_shader_module(&info, None) }.map_err(
            |err| CacheError::Vulkan {
                op: "create_shader_module",
                err,
            },
        )?;
        self.shader_modules.insert(key, module);
        Ok(module)
    }

    /// Retrieve or compile a Vulkan 1.3 dynamic-rendering graphics pipeline keyed by
    /// `(pso_hash, driver_uuid)`.
    pub fn get_or_create_graphics_pipeline(
        &mut self,
        pso: &TranslatedGraphicsPso,
        vs: &TranslatedShader,
        ps: Option<&TranslatedShader>,
    ) -> Result<CachedPipeline, CacheError> {
        let key = PsoCacheKey::new(&pso.pso_hash, &self.ctx.identity);
        if let Some(existing) = self.pipelines.get(&key) {
            self.stats.pipeline_mem_hits += 1;
            let mut hit = existing.clone();
            hit.from_memory_cache = true;
            return Ok(hit);
        }
        self.stats.pipeline_mem_misses += 1;

        let (pso_vk_cache, warm_disk_hit) = self.open_pso_disk_cache(&key)?;
        let (dsls, pipeline_layout) = self.create_pipeline_layout(&pso.layout_spec)?;

        let vs_mod = self.get_or_create_shader_module(&vs.spirv)?;
        let vs_ep = CString::new(vs.entry_point.as_str())
            .map_err(|_| CacheError::InvalidEntryPoint(vs.entry_point.clone()))?;

        let mut stage_infos = vec![vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vs_mod)
            .name(&vs_ep)];

        let ps_ep_owned;
        if let Some(ps_shader) = ps {
            let ps_mod = self.get_or_create_shader_module(&ps_shader.spirv)?;
            ps_ep_owned = CString::new(ps_shader.entry_point.as_str())
                .map_err(|_| CacheError::InvalidEntryPoint(ps_shader.entry_point.clone()))?;
            stage_infos.push(
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(ps_mod)
                    .name(&ps_ep_owned),
            );
        }

        let pipe_res = pso.with_vk_create_info(
            &stage_infos,
            pipeline_layout,
            &self.ctx.optional_features,
            |ci| unsafe {
                self.ctx
                    .device
                    .create_graphics_pipelines(pso_vk_cache, std::slice::from_ref(ci), None)
            },
        );

        let pipeline = match pipe_res {
            Ok(mut pipes) => pipes.remove(0),
            Err((_, err)) => {
                unsafe {
                    self.ctx.device.destroy_pipeline_cache(pso_vk_cache, None);
                    self.ctx.device.destroy_pipeline_layout(pipeline_layout, None);
                    for dsl in dsls {
                        self.ctx.device.destroy_descriptor_set_layout(dsl, None);
                    }
                }
                return Err(CacheError::Vulkan {
                    op: "create_graphics_pipelines",
                    err,
                });
            }
        };

        self.merge_and_persist_pso_cache(&key, pso_vk_cache)?;
        unsafe {
            self.ctx.device.destroy_pipeline_cache(pso_vk_cache, None);
        }

        let entry = CachedPipeline {
            pso_hash: pso.pso_hash.clone(),
            pipeline,
            pipeline_layout,
            descriptor_set_layouts: dsls,
            layout_spec: pso.layout_spec.clone(),
            from_memory_cache: false,
            from_disk_cache: warm_disk_hit,
        };
        self.pipelines.insert(key, entry.clone());
        Ok(entry)
    }

    /// Retrieve or compile a Vulkan 1.3 compute pipeline keyed by `(pso_hash, driver_uuid)`.
    pub fn get_or_create_compute_pipeline(
        &mut self,
        pso: &TranslatedComputePso,
        cs: &TranslatedShader,
    ) -> Result<CachedPipeline, CacheError> {
        let key = PsoCacheKey::new(&pso.pso_hash, &self.ctx.identity);
        if let Some(existing) = self.pipelines.get(&key) {
            self.stats.pipeline_mem_hits += 1;
            let mut hit = existing.clone();
            hit.from_memory_cache = true;
            return Ok(hit);
        }
        self.stats.pipeline_mem_misses += 1;

        let (pso_vk_cache, warm_disk_hit) = self.open_pso_disk_cache(&key)?;
        let (dsls, pipeline_layout) = self.create_pipeline_layout(&pso.layout_spec)?;

        let cs_mod = self.get_or_create_shader_module(&cs.spirv)?;
        let cs_ep = CString::new(cs.entry_point.as_str())
            .map_err(|_| CacheError::InvalidEntryPoint(cs.entry_point.clone()))?;
        let ci = pso.to_vk_create_info(cs_mod, &cs_ep, pipeline_layout);

        let pipe_res = unsafe {
            self.ctx
                .device
                .create_compute_pipelines(pso_vk_cache, &[ci], None)
        };

        let pipeline = match pipe_res {
            Ok(mut pipes) => pipes.remove(0),
            Err((_, err)) => {
                unsafe {
                    self.ctx.device.destroy_pipeline_cache(pso_vk_cache, None);
                    self.ctx.device.destroy_pipeline_layout(pipeline_layout, None);
                    for dsl in dsls {
                        self.ctx.device.destroy_descriptor_set_layout(dsl, None);
                    }
                }
                return Err(CacheError::Vulkan {
                    op: "create_compute_pipelines",
                    err,
                });
            }
        };

        self.merge_and_persist_pso_cache(&key, pso_vk_cache)?;
        unsafe {
            self.ctx.device.destroy_pipeline_cache(pso_vk_cache, None);
        }

        let entry = CachedPipeline {
            pso_hash: pso.pso_hash.clone(),
            pipeline,
            pipeline_layout,
            descriptor_set_layouts: dsls,
            layout_spec: pso.layout_spec.clone(),
            from_memory_cache: false,
            from_disk_cache: warm_disk_hit,
        };
        self.pipelines.insert(key, entry.clone());
        Ok(entry)
    }

    /// Flush the merged master `VkPipelineCache` atomically to disk.
    pub fn flush(&mut self) -> Result<usize, CacheError> {
        let data = unsafe { self.ctx.device.get_pipeline_cache_data(self.master_vk_cache) }
            .map_err(|err| CacheError::Vulkan {
                op: "get_pipeline_cache_data(master)",
                err,
            })?;
        write_file_atomic(&self.master_cache_path, &data)?;
        self.stats.master_cache_flushed_bytes = data.len();
        Ok(data.len())
    }

    fn open_pso_disk_cache(
        &mut self,
        key: &PsoCacheKey,
    ) -> Result<(vk::PipelineCache, bool), CacheError> {
        let pso_path = self.pso_cache_path(key);
        let (initial_data, warm_hit) = if pso_path.is_file() {
            match fs::read(&pso_path) {
                Ok(raw) if validate_vk_pipeline_cache_header(&raw, &self.ctx.identity) => {
                    self.stats.pipeline_disk_warm_hits += 1;
                    (raw, true)
                }
                Ok(_) | Err(_) => {
                    self.stats.corrupted_blobs_recovered += 1;
                    let _ = fs::remove_file(&pso_path);
                    self.stats.pipeline_disk_cold_builds += 1;
                    (Vec::new(), false)
                }
            }
        } else {
            self.stats.pipeline_disk_cold_builds += 1;
            (Vec::new(), false)
        };

        let ci = vk::PipelineCacheCreateInfo::default().initial_data(&initial_data);
        let vk_cache = unsafe { self.ctx.device.create_pipeline_cache(&ci, None) }.map_err(
            |err| CacheError::Vulkan {
                op: "create_pipeline_cache(pso)",
                err,
            },
        )?;
        Ok((vk_cache, warm_hit))
    }

    fn merge_and_persist_pso_cache(
        &mut self,
        key: &PsoCacheKey,
        pso_vk_cache: vk::PipelineCache,
    ) -> Result<(), CacheError> {
        let data = unsafe { self.ctx.device.get_pipeline_cache_data(pso_vk_cache) }.map_err(
            |err| CacheError::Vulkan {
                op: "get_pipeline_cache_data(pso)",
                err,
            },
        )?;
        if !data.is_empty() {
            let pso_path = self.pso_cache_path(key);
            write_file_atomic(&pso_path, &data)?;
            let meta = PsoDiskMeta {
                pso_hash: key.pso_hash.clone(),
                driver_fingerprint: self.ctx.identity.driver_fingerprint.clone(),
                pipeline_cache_uuid_hex: self.ctx.identity.pipeline_cache_uuid_hex.clone(),
                vkpc_bytes: data.len(),
            };
            let meta_path = self.pso_dir.join(format!("{}.meta.json", key.disk_stem()));
            let json = serde_json::to_string_pretty(&meta).unwrap_or_default();
            write_file_atomic(&meta_path, json.as_bytes())?;
        }
        unsafe {
            self.ctx
                .device
                .merge_pipeline_caches(self.master_vk_cache, &[pso_vk_cache])
        }
        .map_err(|err| CacheError::Vulkan {
            op: "merge_pipeline_caches",
            err,
        })?;
        Ok(())
    }

    fn create_pipeline_layout(
        &self,
        spec: &PipelineLayoutSpec,
    ) -> Result<(Vec<vk::DescriptorSetLayout>, vk::PipelineLayout), CacheError> {
        let mut dsls = Vec::with_capacity(spec.sets.len());
        for set_spec in &spec.sets {
            let vk_bindings: Vec<vk::DescriptorSetLayoutBinding<'_>> = set_spec
                .bindings
                .iter()
                .map(|b| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(b.binding)
                        .descriptor_type(b.descriptor_type)
                        .descriptor_count(b.descriptor_count)
                        .stage_flags(b.stage_flags)
                })
                .collect();

            let has_partial = set_spec.bindings.iter().any(|b| b.partially_bound);
            let flags: Vec<vk::DescriptorBindingFlags> = set_spec
                .bindings
                .iter()
                .map(|b| {
                    if b.partially_bound {
                        vk::DescriptorBindingFlags::PARTIALLY_BOUND
                    } else {
                        vk::DescriptorBindingFlags::empty()
                    }
                })
                .collect();

            let mut flags_info =
                vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&flags);
            let mut dsl_info =
                vk::DescriptorSetLayoutCreateInfo::default().bindings(&vk_bindings);
            if has_partial {
                dsl_info = dsl_info.push_next(&mut flags_info);
            }

            let dsl = unsafe { self.ctx.device.create_descriptor_set_layout(&dsl_info, None) }
                .map_err(|err| {
                    for prev in &dsls {
                        unsafe {
                            self.ctx.device.destroy_descriptor_set_layout(*prev, None);
                        }
                    }
                    CacheError::Vulkan {
                        op: "create_descriptor_set_layout",
                        err,
                    }
                })?;
            dsls.push(dsl);
        }

        let pl_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&dsls)
            .push_constant_ranges(&spec.push_constant_ranges);
        let pipeline_layout = unsafe { self.ctx.device.create_pipeline_layout(&pl_info, None) }
            .map_err(|err| {
                for dsl in &dsls {
                    unsafe {
                        self.ctx.device.destroy_descriptor_set_layout(*dsl, None);
                    }
                }
                CacheError::Vulkan {
                    op: "create_pipeline_layout",
                    err,
                }
            })?;

        Ok((dsls, pipeline_layout))
    }
}

impl Drop for PipelineCacheManager {
    fn drop(&mut self) {
        let _ = self.flush();
        unsafe {
            let _ = self.ctx.device.device_wait_idle();
            for (_, entry) in self.pipelines.drain() {
                self.ctx.device.destroy_pipeline(entry.pipeline, None);
                self.ctx
                    .device
                    .destroy_pipeline_layout(entry.pipeline_layout, None);
                for dsl in entry.descriptor_set_layouts {
                    self.ctx.device.destroy_descriptor_set_layout(dsl, None);
                }
            }
            for (_, module) in self.shader_modules.drain() {
                self.ctx.device.destroy_shader_module(module, None);
            }
            self.ctx
                .device
                .destroy_pipeline_cache(self.master_vk_cache, None);
        }
    }
}
