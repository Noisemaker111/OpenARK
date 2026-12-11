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
use ark_dxil_vk::dxil_container::{sha256_hex, ShaderStage};
use ark_dxil_vk::translator::{TranslateOptions, TranslatedShader};
use ash::vk;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::device::{DriverIdentity, VkDeviceContext};
use crate::pso_map::{
    format_has_depth, format_has_stencil, PipelineLayoutSpec, TranslatedComputePso,
    TranslatedGraphicsPso,
};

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
    #[error("invalid Vulkan pipeline specification (failed closed before driver call): {0}")]
    InvalidPipelineSpec(String),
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
    /// Total per-PSO disk-cache lookups (`warm_hits + cold_builds`).
    #[serde(default)]
    pub pipeline_disk_lookups: u64,
    /// `warm_hits / lookups` (0.0 when no lookups yet) — `1.0` with `0` cold
    /// builds is the zero-stutter warm-restart proof.
    #[serde(default)]
    pub disk_hit_ratio: f64,
    pub master_cache_loaded_bytes: usize,
    pub master_cache_flushed_bytes: usize,
    pub corrupted_blobs_recovered: u64,
}

impl CacheStats {
    /// Recomputes `disk_hit_ratio` from the live counters.
    pub fn refresh_disk_hit_ratio(&mut self) {
        let lookups = self.pipeline_disk_warm_hits.saturating_add(self.pipeline_disk_cold_builds);
        // Keep the explicit counter authoritative when both are tracked.
        self.pipeline_disk_lookups = self.pipeline_disk_lookups.max(lookups);
        self.disk_hit_ratio = if self.pipeline_disk_lookups > 0 {
            self.pipeline_disk_warm_hits as f64 / self.pipeline_disk_lookups as f64
        } else {
            0.0
        };
    }

    /// `true` when at least one per-PSO disk lookup happened and every lookup
    /// was a warm hit (zero cold pipeline compiles this startup).
    pub fn is_fully_warm(&self) -> bool {
        self.pipeline_disk_lookups > 0
            && self.pipeline_disk_cold_builds == 0
            && self.pipeline_disk_warm_hits == self.pipeline_disk_lookups
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PsoDiskMeta {
    pso_hash: String,
    driver_fingerprint: String,
    pipeline_cache_uuid_hex: String,
    vkpc_bytes: usize,
}

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_OP_ENTRY_POINT: u16 = 15;
const SPIRV_EXEC_MODEL_VERTEX: u32 = 0;
const SPIRV_EXEC_MODEL_FRAGMENT: u32 = 4;
const SPIRV_EXEC_MODEL_GL_COMPUTE: u32 = 5;

fn validate_spirv_words(words: &[u32], stage: &str) -> Result<(), CacheError> {
    if words.len() < 5 || words[0] != SPIRV_MAGIC {
        return Err(CacheError::InvalidPipelineSpec(format!(
            "{stage} SPIR-V stream invalid (len={}, magic=0x{:08x})",
            words.len(),
            words.first().copied().unwrap_or(0)
        )));
    }
    Ok(())
}

/// Extracts the exact SPIR-V `OpEntryPoint` name for `expected_exec_model` directly from the
/// validated SPIR-V word stream. `dxil-spirv` normalizes UE 5.8.3 HLSL entry points (e.g.
/// `MainVS`, `MainPS`, `InstanceCull`) to `"main"` in SPIR-V while reflection retains the HLSL
/// name; passing the SPIR-V `OpEntryPoint` name ensures `vkCreate*Pipelines` always matches.
fn spirv_entry_point_name(words: &[u32], expected_exec_model: u32, fallback: &str) -> String {
    let mut i = 5usize;
    let mut first_any: Option<String> = None;
    while i < words.len() {
        let header = words[i];
        let wc = (header >> 16) as usize;
        let op = (header & 0xFFFF) as u16;
        if wc == 0 || i + wc > words.len() {
            break;
        }
        if op == SPIRV_OP_ENTRY_POINT && wc >= 4 {
            let exec_model = words[i + 1];
            let str_words = &words[i + 3..i + wc];
            let mut bytes = Vec::with_capacity(str_words.len() * 4);
            for &w in str_words {
                bytes.extend_from_slice(&w.to_le_bytes());
            }
            let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            if let Ok(name) = std::str::from_utf8(&bytes[..nul]) {
                if !name.is_empty() {
                    if exec_model == expected_exec_model {
                        return name.to_owned();
                    }
                    if first_any.is_none() {
                        first_any = Some(name.to_owned());
                    }
                }
            }
        }
        i += wc;
    }
    first_any.unwrap_or_else(|| fallback.to_owned())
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
        s.refresh_disk_hit_ratio();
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
        validate_spirv_words(spirv_words, "shader")?;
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
        self.validate_graphics_pipeline_spec(pso, vs, ps)?;
        self.stats.pipeline_mem_misses += 1;

        let vs_ep_str =
            spirv_entry_point_name(&vs.spirv, SPIRV_EXEC_MODEL_VERTEX, vs.entry_point.as_str());
        let vs_ep = CString::new(vs_ep_str.as_str())
            .map_err(|_| CacheError::InvalidEntryPoint(vs_ep_str))?;
        let ps_ep_owned = if let Some(ps_shader) = ps {
            let ps_ep_str = spirv_entry_point_name(
                &ps_shader.spirv,
                SPIRV_EXEC_MODEL_FRAGMENT,
                ps_shader.entry_point.as_str(),
            );
            Some(
                CString::new(ps_ep_str.as_str())
                    .map_err(|_| CacheError::InvalidEntryPoint(ps_ep_str))?,
            )
        } else {
            None
        };
        let vs_mod = self.get_or_create_shader_module(&vs.spirv)?;
        let ps_mod = if let Some(ps_shader) = ps {
            Some(self.get_or_create_shader_module(&ps_shader.spirv)?)
        } else {
            None
        };

        let (pso_vk_cache, warm_disk_hit) = self.open_pso_disk_cache(&key)?;
        let (dsls, pipeline_layout) = match self.create_pipeline_layout(&pso.layout_spec) {
            Ok(pair) => pair,
            Err(e) => {
                unsafe { self.ctx.device.destroy_pipeline_cache(pso_vk_cache, None) };
                return Err(e);
            }
        };

        let mut stage_infos = vec![vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vs_mod)
            .name(&vs_ep)];
        if let (Some(pm), Some(ref pep)) = (ps_mod, &ps_ep_owned) {
            stage_infos.push(
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(pm)
                    .name(pep),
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
        self.validate_compute_pipeline_spec(pso, cs)?;
        self.stats.pipeline_mem_misses += 1;

        let cs_ep_str =
            spirv_entry_point_name(&cs.spirv, SPIRV_EXEC_MODEL_GL_COMPUTE, cs.entry_point.as_str());
        let cs_ep = CString::new(cs_ep_str.as_str())
            .map_err(|_| CacheError::InvalidEntryPoint(cs_ep_str))?;
        let cs_mod = self.get_or_create_shader_module(&cs.spirv)?;

        let (pso_vk_cache, warm_disk_hit) = self.open_pso_disk_cache(&key)?;
        let (dsls, pipeline_layout) = match self.create_pipeline_layout(&pso.layout_spec) {
            Ok(pair) => pair,
            Err(e) => {
                unsafe { self.ctx.device.destroy_pipeline_cache(pso_vk_cache, None) };
                return Err(e);
            }
        };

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
        self.stats.pipeline_disk_lookups = self.stats.pipeline_disk_lookups.saturating_add(1);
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

    fn validate_layout_spec(&self, spec: &PipelineLayoutSpec) -> Result<(), CacheError> {
        let max_sets = self.ctx.limits.max_bound_descriptor_sets as usize;
        if spec.sets.len() > max_sets {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "descriptor set count {} exceeds physical device maxBoundDescriptorSets ({max_sets})",
                spec.sets.len()
            )));
        }
        let unsupported_stages = vk::ShaderStageFlags::MESH_EXT | vk::ShaderStageFlags::TASK_EXT;
        for set_spec in &spec.sets {
            for b in &set_spec.bindings {
                if b.descriptor_count == 0 {
                    return Err(CacheError::InvalidPipelineSpec(format!(
                        "set {} binding {} has zero descriptor_count",
                        set_spec.set, b.binding
                    )));
                }
                if b.descriptor_type == vk::DescriptorType::ACCELERATION_STRUCTURE_KHR {
                    return Err(CacheError::InvalidPipelineSpec(format!(
                        "set {} binding {} uses ACCELERATION_STRUCTURE_KHR without ray-tracing extension",
                        set_spec.set, b.binding
                    )));
                }
                if b.stage_flags.is_empty() || b.stage_flags.intersects(unsupported_stages) {
                    return Err(CacheError::InvalidPipelineSpec(format!(
                        "set {} binding {} has unsupported stage_flags {:?}",
                        set_spec.set, b.binding, b.stage_flags
                    )));
                }
            }
        }
        let max_pc = self.ctx.limits.max_push_constants_size;
        for r in &spec.push_constant_ranges {
            if r.size == 0 || (r.offset % 4) != 0 || (r.size % 4) != 0 {
                return Err(CacheError::InvalidPipelineSpec(format!(
                    "invalid push constant range offset={} size={}",
                    r.offset, r.size
                )));
            }
            if r.offset.checked_add(r.size).is_none_or(|end| end > max_pc) {
                return Err(CacheError::InvalidPipelineSpec(format!(
                    "push constant range [{}..+{}) exceeds maxPushConstantsSize ({max_pc})",
                    r.offset, r.size
                )));
            }
            if r.stage_flags.is_empty() || r.stage_flags.intersects(unsupported_stages) {
                return Err(CacheError::InvalidPipelineSpec(format!(
                    "push constant range has unsupported stage_flags {:?}",
                    r.stage_flags
                )));
            }
        }
        Ok(())
    }

    fn validate_graphics_pipeline_spec(
        &self,
        pso: &TranslatedGraphicsPso,
        vs: &TranslatedShader,
        ps: Option<&TranslatedShader>,
    ) -> Result<(), CacheError> {
        if vs.stage != ShaderStage::Vertex {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` VS has wrong stage {:?}",
                pso.pso_hash, vs.stage
            )));
        }
        validate_spirv_words(&vs.spirv, "VS")?;
        if let Some(p) = ps {
            if p.stage != ShaderStage::Pixel {
                return Err(CacheError::InvalidPipelineSpec(format!(
                    "graphics PSO `{}` PS has wrong stage {:?}",
                    pso.pso_hash, p.stage
                )));
            }
            validate_spirv_words(&p.spirv, "PS")?;
        }
        let max_rts = self.ctx.limits.max_color_attachments as usize;
        if pso.color_attachment_formats.len() > max_rts {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` has {} color attachments (max {max_rts})",
                pso.pso_hash,
                pso.color_attachment_formats.len()
            )));
        }
        if pso.color_blend_attachments.len() != pso.color_attachment_formats.len() {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` blend attachment count {} != color attachment count {}",
                pso.pso_hash,
                pso.color_blend_attachments.len(),
                pso.color_attachment_formats.len()
            )));
        }
        if pso
            .color_attachment_formats
            .iter()
            .any(|&f| f == vk::Format::UNDEFINED)
        {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` contains VK_FORMAT_UNDEFINED in color_attachment_formats",
                pso.pso_hash
            )));
        }
        if pso.depth_attachment_format != vk::Format::UNDEFINED
            && !format_has_depth(pso.depth_attachment_format)
        {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` has non-depth depth_attachment_format {:?}",
                pso.pso_hash, pso.depth_attachment_format
            )));
        }
        if pso.stencil_attachment_format != vk::Format::UNDEFINED
            && !format_has_stencil(pso.stencil_attachment_format)
        {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` has non-stencil stencil_attachment_format {:?}",
                pso.pso_hash, pso.stencil_attachment_format
            )));
        }
        if pso.topology == vk::PrimitiveTopology::PATCH_LIST {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` uses PATCH_LIST topology without tessellation stages",
                pso.pso_hash
            )));
        }
        if pso.sample_count.as_raw().count_ones() != 1 {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "graphics PSO `{}` has invalid sample_count {:?}",
                pso.pso_hash, pso.sample_count
            )));
        }
        if !self.ctx.optional_features.dual_src_blend {
            let uses_dual = pso.color_blend_attachments.iter().any(|att| {
                att.blend_enable == vk::TRUE
                    && [
                        att.src_color_blend_factor,
                        att.dst_color_blend_factor,
                        att.src_alpha_blend_factor,
                        att.dst_alpha_blend_factor,
                    ]
                    .into_iter()
                    .any(|f| {
                        matches!(
                            f,
                            vk::BlendFactor::SRC1_COLOR
                                | vk::BlendFactor::ONE_MINUS_SRC1_COLOR
                                | vk::BlendFactor::SRC1_ALPHA
                                | vk::BlendFactor::ONE_MINUS_SRC1_ALPHA
                        )
                    })
            });
            if uses_dual {
                return Err(CacheError::InvalidPipelineSpec(format!(
                    "graphics PSO `{}` uses dual-source blend without dualSrcBlend feature",
                    pso.pso_hash
                )));
            }
        }
        self.validate_layout_spec(&pso.layout_spec)
    }

    fn validate_compute_pipeline_spec(
        &self,
        pso: &TranslatedComputePso,
        cs: &TranslatedShader,
    ) -> Result<(), CacheError> {
        if cs.stage != ShaderStage::Compute {
            return Err(CacheError::InvalidPipelineSpec(format!(
                "compute PSO `{}` CS has wrong stage {:?}",
                pso.pso_hash, cs.stage
            )));
        }
        validate_spirv_words(&cs.spirv, "CS")?;
        self.validate_layout_spec(&pso.layout_spec)
    }

    fn create_pipeline_layout(
        &self,
        spec: &PipelineLayoutSpec,
    ) -> Result<(Vec<vk::DescriptorSetLayout>, vk::PipelineLayout), CacheError> {
        self.validate_layout_spec(spec)?;
        let allow_partial = self.ctx.optional_features.descriptor_binding_partially_bound;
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

            let has_partial = allow_partial && set_spec.bindings.iter().any(|b| b.partially_bound);
            let flags: Vec<vk::DescriptorBindingFlags> = set_spec
                .bindings
                .iter()
                .map(|b| {
                    if allow_partial && b.partially_bound {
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
