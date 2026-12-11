//! Texture upload & material bind-group caching: hardware BC1/2/3/4/5/7 views,
//! sRGB-vs-linear (`E008`) channel-role enforcement, 1x1 fallback PBR textures,
//! landscape weightmaps, and the universal-material table uploads.

use wgpu::util::DeviceExt;

use crate::snapshot::{
    universal_material_from_le_bytes, universal_material_to_exact_le_bytes, SavedLandscapeWeightmap, SavedTexture,
};

use super::super::{
    LandscapeWeightmapMeta, LiveBackend, LiveMaterialBinding, LiveTextureFormat, LiveTextureUpload,
    UniversalMaterialGpu,
};

use super::{
    make_frame_bg, try_create_buffer, try_create_buffer_init, try_create_texture, xy_bounds_to_uv_scale_bias,
    CachedGpuTexture, CachedLandscapeWeightmap, CachedMaterialBindGroup, FallbackLandscapeWeightmap,
    FallbackPbrTextures, LANDSCAPE_FAR_LOD_KEY_BIT,
};

/// Semantic PBR / environment role of a GPU texture, governing its mandatory linear vs sRGB
/// `wgpu::TextureFormat` color-space contract (`E008`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureChannelRole {
    /// Base color / albedo texture: MUST decode sRGB -> linear on GPU (`*.is_srgb() == true`).
    Albedo,
    /// Emissive color texture: MUST decode sRGB -> linear on GPU (`*.is_srgb() == true`).
    Emissive,
    /// Tangent-space normal map (`BC5` unpacked to `RGBA8` or `RGBA8`): MUST be linear (`Rgba8Unorm`).
    Normal,
    /// Packed ORM / ORD / MRAO / RMO / SRM roughness-metallic-AO mask: MUST be linear (`Rgba8Unorm` / `R8Unorm`).
    Orm,
    /// 4-channel semantic landscape weightmap splat: MUST be linear (`Rgba8Unorm`).
    LandscapeWeightmap,
    /// 3D volumetric cloud Perlin-Worley / detail LUT: MUST be linear (`Rgba8Unorm`).
    CloudVolume3D,
    /// 2D volumetric cloud weather map: MUST be linear (`Rgba8Unorm`).
    CloudWeather2D,
    /// 2D blue-noise raymarch jitter LUT: MUST be linear (`R8Unorm`).
    CloudBlueNoise2D,
}

/// Maps a [`LiveTextureFormat`] to its exact GPU [`wgpu::TextureFormat`].
#[inline]
#[must_use]
pub const fn wgpu_format_for_live_texture(fmt: LiveTextureFormat) -> wgpu::TextureFormat {
    match fmt {
        LiveTextureFormat::Bgra8Srgb => wgpu::TextureFormat::Bgra8UnormSrgb,
        LiveTextureFormat::Rgba8Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
        LiveTextureFormat::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
        LiveTextureFormat::R8Unorm => wgpu::TextureFormat::R8Unorm,
        LiveTextureFormat::Bc1Srgb => wgpu::TextureFormat::Bc1RgbaUnormSrgb,
        LiveTextureFormat::Bc2Srgb => wgpu::TextureFormat::Bc2RgbaUnormSrgb,
        LiveTextureFormat::Bc3Srgb => wgpu::TextureFormat::Bc3RgbaUnormSrgb,
        LiveTextureFormat::Bc7Srgb => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
        LiveTextureFormat::Bc1Unorm => wgpu::TextureFormat::Bc1RgbaUnorm,
        LiveTextureFormat::Bc3Unorm => wgpu::TextureFormat::Bc3RgbaUnorm,
        LiveTextureFormat::Bc4Unorm => wgpu::TextureFormat::Bc4RUnorm,
        LiveTextureFormat::Bc5Unorm => wgpu::TextureFormat::Bc5RgUnorm,
        LiveTextureFormat::Bc7Unorm => wgpu::TextureFormat::Bc7RgbaUnorm,
    }
}

/// Enforces the `E008` linear-vs-sRGB color-space invariant for a given [`TextureChannelRole`]:
/// - Albedo & Emissive MUST use hardware sRGB formats (`is_srgb() == true`).
/// - Normal, ORM, LandscapeWeightmap, and all Cloud LUTs MUST use linear UNORM formats (`is_srgb() == false`).
#[inline]
#[must_use]
pub fn is_wgpu_format_valid_for_role(role: TextureChannelRole, fmt: wgpu::TextureFormat) -> bool {
    match role {
        TextureChannelRole::Albedo | TextureChannelRole::Emissive => fmt.is_srgb(),
        TextureChannelRole::Normal
        | TextureChannelRole::Orm
        | TextureChannelRole::LandscapeWeightmap
        | TextureChannelRole::CloudVolume3D
        | TextureChannelRole::CloudWeather2D
        | TextureChannelRole::CloudBlueNoise2D => !fmt.is_srgb(),
    }
}

/// Canonical GPU formats of all persistent 1x1 fallback textures created by `resources.rs`.
#[must_use]
pub const fn fallback_pbr_texture_formats() -> [(TextureChannelRole, wgpu::TextureFormat); 5] {
    [
        (TextureChannelRole::Albedo, wgpu::TextureFormat::Rgba8UnormSrgb),
        (TextureChannelRole::Normal, wgpu::TextureFormat::Rgba8Unorm),
        (TextureChannelRole::Orm, wgpu::TextureFormat::Rgba8Unorm),
        (TextureChannelRole::Emissive, wgpu::TextureFormat::Rgba8UnormSrgb),
        (TextureChannelRole::LandscapeWeightmap, wgpu::TextureFormat::Rgba8Unorm),
    ]
}

fn create_1x1_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    format: wgpu::TextureFormat,
    rgba: [u8; 4],
) -> (wgpu::Texture, wgpu::TextureView) {
    let size = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        size,
    );
    let view = tex.create_view(&Default::default());
    (tex, view)
}

pub(in crate::live) fn create_fallback_pbr_resources(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture_bgl: &wgpu::BindGroupLayout,
    linear_sampler: &wgpu::Sampler,
) -> (FallbackPbrTextures, wgpu::BindGroup) {
    // Persistent 1x1 neutral fallback PBR textures (E008 color-space verified):
    // - White albedo (1,1,1,1) -> Rgba8UnormSrgb
    // - Flat tangent-space normal (128,128,255,255 -> [0,0,1]) -> linear Rgba8Unorm
    // - Default linear ORM (255,209,0,255 -> AO=1.0, Roughness=0.82, Metallic=0.0) -> linear Rgba8Unorm
    // - Black emissive (0,0,0,255) -> Rgba8UnormSrgb (matches live Emissive sRGB contract!)
    let formats = fallback_pbr_texture_formats();
    let (white_tex, white_view) = create_1x1_texture(
        device,
        queue,
        "fallback white albedo",
        formats[0].1,
        [255, 255, 255, 255],
    );
    let (flat_normal_tex, flat_normal_view) = create_1x1_texture(
        device,
        queue,
        "fallback flat normal",
        formats[1].1,
        [128, 128, 255, 255],
    );
    let (default_orm_tex, default_orm_view) =
        create_1x1_texture(device, queue, "fallback default orm", formats[2].1, [255, 209, 0, 255]);
    let (black_emissive_tex, black_emissive_view) =
        create_1x1_texture(device, queue, "fallback black emissive", formats[3].1, [0, 0, 0, 255]);
    let default_draw_mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("fallback draw material ref"),
        contents: bytemuck::cast_slice(&[0u32; 4]),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let fallback_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fallback pbr texture bg"),
        layout: texture_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&white_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(linear_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&flat_normal_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&default_orm_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&black_emissive_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: default_draw_mat_buf.as_entire_binding(),
            },
        ],
    });
    let fb = FallbackPbrTextures {
        _white_tex: white_tex,
        white_view,
        _flat_normal_tex: flat_normal_tex,
        flat_normal_view,
        _default_orm_tex: default_orm_tex,
        default_orm_view,
        _black_emissive_tex: black_emissive_tex,
        black_emissive_view,
        default_draw_mat_buf,
    };
    (fb, fallback_bg)
}

pub(in crate::live) fn create_fallback_landscape_weightmap(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    landscape_weightmap_bgl: &wgpu::BindGroupLayout,
    clamp_sampler: &wgpu::Sampler,
) -> FallbackLandscapeWeightmap {
    let (tex, view) = create_1x1_texture(
        device,
        queue,
        "fallback neutral landscape weightmap",
        wgpu::TextureFormat::Rgba8Unorm,
        [255, 0, 0, 0],
    );
    let meta = LandscapeWeightmapMeta {
        uv_scale_bias: [1.0, 1.0, 0.0, 0.0],
        flags: [0.0, 1.0, 1.0, 0.0],
    };
    let meta_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("fallback landscape weightmap meta"),
        contents: bytemuck::bytes_of(&meta),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fallback landscape weightmap bg"),
        layout: landscape_weightmap_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(clamp_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: meta_buf.as_entire_binding(),
            },
        ],
    });
    FallbackLandscapeWeightmap {
        _tex: tex,
        _view: view,
        _meta_buf: meta_buf,
        bind_group,
    }
}

impl LiveBackend {
    /// Uploads a serialized `UniversalMaterialGpu` storage buffer (`144 B` per slot) when
    /// `table_hash` changes (zero GPU upload in steady state, zero overhead when snapshot capture is off).
    pub fn upload_material_table(&mut self, gpu_bytes: &[u8], table_hash: u64) {
        if table_hash != 0 && table_hash == self.material_table_hash && self.recorder.is_none() {
            return;
        }
        let default_bytes = UniversalMaterialGpu::default().to_le_bytes();
        let bytes = if gpu_bytes.len() < UniversalMaterialGpu::SIZE_BYTES
            || !gpu_bytes.len().is_multiple_of(UniversalMaterialGpu::SIZE_BYTES)
        {
            &default_bytes[..]
        } else {
            gpu_bytes
        };
        if let Some(rec) = self.recorder.as_mut() {
            if table_hash == 0 || rec.material_table_hash != table_hash || rec.universal_materials.is_empty() {
                rec.universal_materials = bytes
                    .chunks_exact(UniversalMaterialGpu::SIZE_BYTES)
                    .map(|c| {
                        let arr: &[u8; UniversalMaterialGpu::SIZE_BYTES] = c.try_into().unwrap();
                        universal_material_from_le_bytes(arr)
                    })
                    .collect();
                rec.material_table_hash = table_hash;
            }
        }
        if table_hash != 0 && table_hash == self.material_table_hash {
            return;
        }
        let needed_slots = (bytes.len() / UniversalMaterialGpu::SIZE_BYTES).max(1);
        if needed_slots > self.material_capacity {
            let next_cap = needed_slots.next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live universal materials"),
                    size: (next_cap * UniversalMaterialGpu::SIZE_BYTES) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.material_capacity = next_cap;
                self.material_buffer = buf;
                self.frame_bind_group = make_frame_bg(
                    &self.device,
                    &self.frame_bgl,
                    &self.frame_uniform,
                    &self.lights_buffer,
                    &self.shadow_view,
                    &self.shadow_near_view,
                    &self.shadow_sampler,
                    &self.material_buffer,
                    &self.cloud_gpu.weather_view,
                    &self.cloud_gpu.linear_repeat_sampler,
                );
            }
        }
        let max_bytes = self.material_capacity * UniversalMaterialGpu::SIZE_BYTES;
        let write_len = bytes.len().min(max_bytes);
        self.queue.write_buffer(&self.material_buffer, 0, &bytes[..write_len]);
        self.material_table_hash = table_hash;
    }

    /// Uploads a slice of `UniversalMaterialGpu` descriptors when `table_hash` changes.
    pub fn upload_materials(&mut self, descriptors: &[UniversalMaterialGpu], table_hash: u64) {
        if table_hash != 0 && table_hash == self.material_table_hash && self.recorder.is_none() {
            return;
        }
        let mut bytes = Vec::with_capacity(descriptors.len() * UniversalMaterialGpu::SIZE_BYTES);
        for d in descriptors {
            bytes.extend_from_slice(&universal_material_to_exact_le_bytes(d));
        }
        self.upload_material_table(&bytes, table_hash);
    }

    /// Uploads a slice of `UniversalMaterialGpu` descriptors (used by `ARKVKSP2` replay & live bridge).
    #[inline]
    pub fn upload_universal_materials(&mut self, descriptors: &[UniversalMaterialGpu], table_hash: u64) {
        self.upload_materials(descriptors, table_hash);
    }

    /// Returns the currently uploaded `UniversalMaterialGpu` table hash (`0` if default/cleared).
    #[inline]
    #[must_use]
    pub fn material_table_hash(&self) -> u64 {
        self.material_table_hash
    }

    /// Registers a persistent per-material bind group combining Albedo + Normal + ORM + Emissive
    /// texture views (automatically falling back to neutral 1x1 textures when a channel is absent)
    /// and a uniform `draw_material` descriptor (`[material_slot, feature_flags, 0, 0]`).
    /// Returns `false` cleanly on GPU OutOfMemory instead of panicking.
    pub fn register_material_binding(&mut self, key: u64, binding: LiveMaterialBinding) -> bool {
        let albedo_view = self
            .textures
            .get(&binding.albedo_tex_key)
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.white_view);
        // E008 guard: NEVER bind an sRGB texture into Normal or ORM slots (gamma decoding corrupts
        // tangent-space normal vectors and linear roughness/metallic/AO channels!).
        let normal_view = self
            .textures
            .get(&binding.normal_tex_key)
            .filter(|t| is_wgpu_format_valid_for_role(TextureChannelRole::Normal, t.wgpu_format))
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.flat_normal_view);
        let orm_view = self
            .textures
            .get(&binding.orm_tex_key)
            .filter(|t| is_wgpu_format_valid_for_role(TextureChannelRole::Orm, t.wgpu_format))
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.default_orm_view);
        let emissive_view = self
            .textures
            .get(&binding.emissive_tex_key)
            .map(|t| &t.view)
            .unwrap_or(&self.fallback_pbr.black_emissive_view);

        let draw_mat_words = [binding.material_slot, binding.feature_flags, 0u32, 0u32];
        let Ok(draw_mat_buf) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("live draw material ref"),
                contents: bytemuck::cast_slice(&draw_mat_words),
                usage: wgpu::BufferUsages::UNIFORM,
            },
        ) else {
            return false;
        };
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cached UE pbr material bg"),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(albedo_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(normal_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(orm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(emissive_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: draw_mat_buf.as_entire_binding(),
                },
            ],
        });
        if let Some(rec) = self.recorder.as_mut() {
            rec.material_bindings.insert(key, binding);
        }
        self.material_bgs.insert(
            key,
            CachedMaterialBindGroup {
                _draw_mat_buf: draw_mat_buf,
                bind_group,
            },
        );
        true
    }

    pub fn has_material_binding(&self, key: u64) -> bool {
        self.material_bgs.contains_key(&key)
    }

    pub fn cached_material_binding_count(&self) -> usize {
        self.material_bgs.len()
    }

    #[inline]
    pub(in crate::live) fn resolve_texture_bg(&self, key: u64) -> &wgpu::BindGroup {
        if let Some(mbg) = self.material_bgs.get(&key) {
            return &mbg.bind_group;
        }
        self.textures
            .get(&key)
            .map(|t| &t.bind_group)
            .unwrap_or(&self.fallback_texture_bg)
    }

    /// Uploads a per-tile 4-channel semantic landscape weightmap splat texture
    /// (`R = DrySand/Pebbles, G = WetSand, B = Grass/Dirt, A = Rock/Cliff`) once into the
    /// persistent GPU cache for Pass 2 `fs_terrain` `@group(1)` binding.
    pub fn upload_landscape_weightmap(&mut self, tile_key: u64, width: u32, height: u32, rgba8: &[u8]) -> bool {
        let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if width == 0 || height == 0 || rgba8.len() < expected {
            return false;
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let Ok(texture) = try_create_texture(
            &self.device,
            &wgpu::TextureDescriptor {
                label: Some("cached landscape weightmap splat"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
        ) else {
            return false;
        };
        self.queue.write_texture(
            texture.as_image_copy(),
            &rgba8[..expected],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let uv_scale_bias = self
            .meshes
            .get(&tile_key)
            .or_else(|| self.meshes.get(&(tile_key & !LANDSCAPE_FAR_LOD_KEY_BIT)))
            .map(|m| xy_bounds_to_uv_scale_bias(m.local_xy_bounds))
            .unwrap_or([1.0, 1.0, 0.0, 0.0]);
        let meta = LandscapeWeightmapMeta {
            uv_scale_bias,
            flags: [1.0, width as f32, height as f32, 0.0],
        };
        let Ok(meta_buf) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached landscape weightmap meta"),
                contents: bytemuck::bytes_of(&meta),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            },
        ) else {
            return false;
        };
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cached landscape weightmap bg"),
            layout: &self.landscape_weightmap_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: meta_buf.as_entire_binding(),
                },
            ],
        });
        if let Some(rec) = self.recorder.as_mut() {
            rec.landscape_weightmaps.insert(
                tile_key,
                SavedLandscapeWeightmap {
                    tile_mesh_key: tile_key,
                    width,
                    height,
                    layer_count: 4,
                    layer_names: vec!["DrySand".into(), "WetSand".into(), "Grass".into(), "CliffRock".into()],
                    layer_albedo_keys: Vec::new(),
                    layer_normal_keys: Vec::new(),
                    splat_weights: rgba8[..expected].to_vec(),
                },
            );
        }
        self.landscape_weightmaps.insert(
            tile_key,
            CachedLandscapeWeightmap {
                _texture: texture,
                _view: view,
                meta_buf,
                width,
                height,
                bind_group,
            },
        );
        true
    }

    pub fn has_landscape_weightmap(&self, tile_key: u64) -> bool {
        self.landscape_weightmaps.contains_key(&tile_key)
            || self
                .landscape_weightmaps
                .contains_key(&(tile_key & !LANDSCAPE_FAR_LOD_KEY_BIT))
    }

    pub fn cached_landscape_weightmap_count(&self) -> usize {
        self.landscape_weightmaps.len()
    }

    #[inline]
    pub(in crate::live) fn resolve_landscape_weightmap_bg(&self, mesh_key: u64) -> &wgpu::BindGroup {
        self.landscape_weightmaps
            .get(&mesh_key)
            .or_else(|| self.landscape_weightmaps.get(&(mesh_key & !LANDSCAPE_FAR_LOD_KEY_BIT)))
            .map(|w| &w.bind_group)
            .unwrap_or(&self.fallback_landscape_weightmap.bind_group)
    }

    /// Upload a resident UE `UTexture2D` mip once into the persistent GPU texture cache.
    /// Supports hardware sRGB (`Bc1/2/3/7Srgb`) and linear (`Bc1/3/4/5/7Unorm`) block compression
    /// (4-8x VRAM savings for Normal/ORM textures) and returns `false` cleanly on GPU OutOfMemory.
    pub fn upload_texture(&mut self, key: u64, upload: LiveTextureUpload<'_>) -> bool {
        if upload.width == 0 || upload.height == 0 || upload.bytes.is_empty() {
            return false;
        }
        let wgpu_fmt = wgpu_format_for_live_texture(upload.format);
        let (bytes_per_row, rows_per_image) = match upload.format {
            LiveTextureFormat::Bgra8Srgb | LiveTextureFormat::Rgba8Srgb | LiveTextureFormat::Rgba8Unorm => {
                (upload.width * 4, upload.height)
            }
            LiveTextureFormat::R8Unorm => (upload.width, upload.height),
            LiveTextureFormat::Bc1Srgb | LiveTextureFormat::Bc1Unorm | LiveTextureFormat::Bc4Unorm => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                ((upload.width / 4) * 8, upload.height / 4)
            }
            LiveTextureFormat::Bc2Srgb
            | LiveTextureFormat::Bc3Srgb
            | LiveTextureFormat::Bc7Srgb
            | LiveTextureFormat::Bc3Unorm
            | LiveTextureFormat::Bc5Unorm
            | LiveTextureFormat::Bc7Unorm => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                ((upload.width / 4) * 16, upload.height / 4)
            }
        };
        let expected = (bytes_per_row as usize).saturating_mul(rows_per_image as usize);
        if upload.bytes.len() < expected {
            return false;
        }
        let size = wgpu::Extent3d {
            width: upload.width,
            height: upload.height,
            depth_or_array_layers: 1,
        };
        let Ok(texture) = try_create_texture(
            &self.device,
            &wgpu::TextureDescriptor {
                label: Some("cached UE texture"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_fmt,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
        ) else {
            return false;
        };
        self.queue.write_texture(
            texture.as_image_copy(),
            &upload.bytes[..expected],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(rows_per_image),
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cached UE texture bg"),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&self.fallback_pbr.flat_normal_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&self.fallback_pbr.default_orm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&self.fallback_pbr.black_emissive_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: self.fallback_pbr.default_draw_mat_buf.as_entire_binding(),
                },
            ],
        });
        if let Some(rec) = self.recorder.as_mut() {
            rec.textures.insert(
                key,
                SavedTexture {
                    key,
                    width: upload.width,
                    height: upload.height,
                    format: upload.format,
                    bytes: upload.bytes[..expected].to_vec(),
                },
            );
        }
        self.textures.insert(
            key,
            CachedGpuTexture {
                _texture: texture,
                view,
                bind_group,
                wgpu_format: wgpu_fmt,
            },
        );
        true
    }
}
