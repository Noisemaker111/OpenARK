//! GPU device/queue initialization, offscreen/swapchain render target management,
//! dynamic per-frame buffers, and persistent GPU mesh & texture upload/eviction caches.

use std::collections::HashMap;

use bytemuck::Zeroable;
use wgpu::util::DeviceExt;

use crate::snapshot::{SavedMesh, SavedSkinnedMesh, SavedTexture};

use super::pipelines::LiveBindGroupLayouts;
use super::{
    build_water_grid, LiveBackend, LiveBoneMatrix, LiveFramePacket, LiveFrameUniform,
    LiveInstance, LiveLight, LiveSkinnedInstance, LiveSkinnedVertex, LiveTextureFormat,
    LiveTextureUpload, LiveVertex,
};

pub(super) const SHADOW_MAP_SIZE: u32 = 2048;

pub(super) struct CachedGpuMesh {
    pub(super) vertices: wgpu::Buffer,
    pub(super) indices: wgpu::Buffer,
    pub(super) index_count: u32,
}

pub(super) struct CachedGpuTexture {
    pub(super) _texture: wgpu::Texture,
    pub(super) _view: wgpu::TextureView,
    pub(super) bind_group: wgpu::BindGroup,
}

#[derive(Default)]
pub(super) struct SnapshotRecorder {
    pub(super) meshes: HashMap<u64, SavedMesh>,
    pub(super) skinned_meshes: HashMap<u64, SavedSkinnedMesh>,
    pub(super) textures: HashMap<u64, SavedTexture>,
}

pub(super) struct DeviceAndTargets {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) adapter: String,
    pub(super) supports_bc: bool,
    pub(super) linear_sampler: wgpu::Sampler,
    pub(super) clamp_sampler: wgpu::Sampler,
    pub(super) shadow_sampler: wgpu::Sampler,
    pub(super) hdr_color: wgpu::Texture,
    pub(super) hdr_view: wgpu::TextureView,
    pub(super) depth_tex: wgpu::Texture,
    pub(super) depth_view: wgpu::TextureView,
    pub(super) depth_copy_tex: wgpu::Texture,
    pub(super) depth_copy_view: wgpu::TextureView,
    pub(super) shadow_view: wgpu::TextureView,
    pub(super) shadow_near_view: wgpu::TextureView,
    pub(super) target: wgpu::Texture,
    pub(super) readback: wgpu::Buffer,
    pub(super) query: wgpu::QuerySet,
    pub(super) resolve: wgpu::Buffer,
    pub(super) extent: wgpu::Extent3d,
    pub(super) pitch: u32,
}

pub(super) struct WaterResources {
    pub(super) water_vb: wgpu::Buffer,
    pub(super) water_ib: wgpu::Buffer,
    pub(super) water_index_count: u32,
    pub(super) water_depth_bg: wgpu::BindGroup,
}

pub(super) struct DynamicFrameBuffers {
    pub(super) frame_uniform: wgpu::Buffer,
    pub(super) instance_buffer: wgpu::Buffer,
    pub(super) instance_capacity: usize,
    pub(super) skinned_instance_buffer: wgpu::Buffer,
    pub(super) skinned_instance_capacity: usize,
    pub(super) bone_buffer: wgpu::Buffer,
    pub(super) bone_capacity: usize,
    pub(super) bone_bind_group: wgpu::BindGroup,
    pub(super) lights_buffer: wgpu::Buffer,
    pub(super) lights_capacity: usize,
    pub(super) frame_bind_group: wgpu::BindGroup,
    pub(super) shadow_frame_bind_group: wgpu::BindGroup,
    pub(super) post_bg: wgpu::BindGroup,
}

pub(super) fn create_device_and_targets(width: u32, height: u32) -> Result<DeviceAndTargets, String> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .map_err(|e| e.to_string())?;
    let info = adapter.get_info();
    if info.device_type != wgpu::DeviceType::DiscreteGpu {
        return Err(format!(
            "live Vulkan requires a discrete adapter, selected {}",
            info.name
        ));
    }
    let adapter_features = adapter.features();
    let supports_bc = adapter_features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
    let mut required_features = wgpu::Features::TIMESTAMP_QUERY;
    if supports_bc {
        required_features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("ASA live Vulkan 2C"),
        required_features,
        ..Default::default()
    }))
    .map_err(|e| e.to_string())?;

    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let make_tex = |label, size, format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };

    let hdr_format = wgpu::TextureFormat::Rgba16Float;
    let ldr_format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let depth_format = wgpu::TextureFormat::Depth32Float;

    let hdr_color = make_tex(
        "live HDR color",
        extent,
        hdr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let hdr_view = hdr_color.create_view(&Default::default());
    let target = make_tex(
        "live sRGB target",
        extent,
        ldr_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth_tex = make_tex(
        "live reversed Z",
        extent,
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth_view = depth_tex.create_view(&Default::default());
    let depth_copy_tex = make_tex(
        "live depth copy for water",
        extent,
        depth_format,
        wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let depth_copy_view = depth_copy_tex.create_view(&Default::default());
    let shadow_tex = make_tex(
        "live sun shadow map far",
        wgpu::Extent3d {
            width: SHADOW_MAP_SIZE,
            height: SHADOW_MAP_SIZE,
            depth_or_array_layers: 1,
        },
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let shadow_view = shadow_tex.create_view(&Default::default());
    let shadow_near_tex = make_tex(
        "live sun shadow map near",
        wgpu::Extent3d {
            width: SHADOW_MAP_SIZE,
            height: SHADOW_MAP_SIZE,
            depth_or_array_layers: 1,
        },
        depth_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let shadow_near_view = shadow_near_tex.create_view(&Default::default());

    let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live linear repeat"),
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        address_mode_w: wgpu::AddressMode::Repeat,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        anisotropy_clamp: 4,
        ..Default::default()
    });
    let clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live clamp linear"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("live shadow pcf"),
        compare: Some(wgpu::CompareFunction::LessEqual),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live color and timestamps"),
        size: u64::from(pitch) * u64::from(height) + 16,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live timestamps"),
        size: 16,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let query = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("live render duration"),
        ty: wgpu::QueryType::Timestamp,
        count: 2,
    });

    Ok(DeviceAndTargets {
        device,
        queue,
        adapter: info.name,
        supports_bc,
        linear_sampler,
        clamp_sampler,
        shadow_sampler,
        hdr_color,
        hdr_view,
        depth_tex,
        depth_view,
        depth_copy_tex,
        depth_copy_view,
        shadow_view,
        shadow_near_view,
        target,
        readback,
        query,
        resolve,
        extent,
        pitch,
    })
}

pub(super) fn create_fallback_texture_bg(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture_bgl: &wgpu::BindGroupLayout,
    linear_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    // Persistent 1x1 white fallback texture for untextured materials
    let white_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("fallback white"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        white_tex.as_image_copy(),
        &[255u8, 255, 255, 255],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let white_view = white_tex.create_view(&Default::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fallback white bg"),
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
        ],
    })
}

pub(super) fn create_water_resources(
    device: &wgpu::Device,
    water_depth_bgl: &wgpu::BindGroupLayout,
    depth_copy_view: &wgpu::TextureView,
) -> WaterResources {
    // Persistent camera-centered water plane grid (±4 km, 48x48 subdivisions)
    let (water_verts, water_indices) = build_water_grid(48, 400_000.0);
    let water_vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("live water vb"),
        contents: bytemuck::cast_slice(&water_verts),
        usage: wgpu::BufferUsages::VERTEX,
    });
    let water_ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("live water ib"),
        contents: bytemuck::cast_slice(&water_indices),
        usage: wgpu::BufferUsages::INDEX,
    });
    let water_depth_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("water depth bg"),
        layout: water_depth_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(depth_copy_view),
        }],
    });
    WaterResources {
        water_vb,
        water_ib,
        water_index_count: water_indices.len() as u32,
        water_depth_bg,
    }
}

pub(super) fn create_dynamic_buffers(
    device: &wgpu::Device,
    bgls: &LiveBindGroupLayouts,
    hdr_view: &wgpu::TextureView,
    clamp_sampler: &wgpu::Sampler,
    shadow_view: &wgpu::TextureView,
    shadow_near_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
) -> DynamicFrameBuffers {
    // Pre-allocate persistent dynamic buffers (16k static instances, 256 skinned, 4096 bones, 64 lights)
    let instance_capacity = 16_384;
    let skinned_instance_capacity = 256;
    let bone_capacity = 4_096;
    let lights_capacity = 64;
    let frame_uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live frame uniform"),
        size: std::mem::size_of::<LiveFrameUniform>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live instances"),
        size: (instance_capacity * std::mem::size_of::<LiveInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let skinned_instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live skinned instances"),
        size: (skinned_instance_capacity * std::mem::size_of::<LiveSkinnedInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bone_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live bone matrices"),
        size: (bone_capacity * std::mem::size_of::<LiveBoneMatrix>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bone_bind_group = make_bone_bg(device, &bgls.bone_bgl, &bone_buffer);
    let lights_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live lights"),
        size: (lights_capacity * std::mem::size_of::<LiveLight>()) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let frame_bind_group = make_frame_bg(
        device,
        &bgls.frame_bgl,
        &frame_uniform,
        &lights_buffer,
        shadow_view,
        shadow_near_view,
        shadow_sampler,
    );
    let shadow_frame_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live shadow frame bg"),
        layout: &bgls.shadow_frame_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: frame_uniform.as_entire_binding(),
        }],
    });
    let post_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live post bg"),
        layout: &bgls.post_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(hdr_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(clamp_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: frame_uniform.as_entire_binding(),
            },
        ],
    });

    DynamicFrameBuffers {
        frame_uniform,
        instance_buffer,
        instance_capacity,
        skinned_instance_buffer,
        skinned_instance_capacity,
        bone_buffer,
        bone_capacity,
        bone_bind_group,
        lights_buffer,
        lights_capacity,
        frame_bind_group,
        shadow_frame_bind_group,
        post_bg,
    }
}

pub(super) fn make_frame_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    frame_uniform: &wgpu::Buffer,
    lights_buffer: &wgpu::Buffer,
    shadow_view: &wgpu::TextureView,
    shadow_near_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live frame bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: lights_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(shadow_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(shadow_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(shadow_near_view),
            },
        ],
    })
}

pub(super) fn make_bone_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bone_buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("live bone palette bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: bone_buffer.as_entire_binding(),
        }],
    })
}

impl LiveBackend {
    /// Grow & upload per-frame dynamic buffers (instances, skinned instances, bone matrices, lights).
    pub(super) fn upload_frame_dynamic_buffers(&mut self, packet: &LiveFramePacket) {
        // Grow persistent instance buffer only if needed (zero alloc in steady state)
        let needed_instances = packet.instances.len().max(1);
        if needed_instances > self.instance_capacity {
            self.instance_capacity = needed_instances.next_power_of_two();
            self.instance_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live instances"),
                size: (self.instance_capacity * std::mem::size_of::<LiveInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !packet.instances.is_empty() {
            self.queue.write_buffer(
                &self.instance_buffer,
                0,
                bytemuck::cast_slice(&packet.instances),
            );
        }

        // Grow persistent skinned instance & bone palette buffers only if needed
        let needed_skinned = packet.skinned_instances.len().max(1);
        if needed_skinned > self.skinned_instance_capacity {
            self.skinned_instance_capacity = needed_skinned.next_power_of_two();
            self.skinned_instance_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live skinned instances"),
                size: (self.skinned_instance_capacity * std::mem::size_of::<LiveSkinnedInstance>())
                    as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !packet.skinned_instances.is_empty() {
            self.queue.write_buffer(
                &self.skinned_instance_buffer,
                0,
                bytemuck::cast_slice(&packet.skinned_instances),
            );
        }
        let dummy_bone = [LiveBoneMatrix {
            row0: [1.0, 0.0, 0.0, 0.0],
            row1: [0.0, 1.0, 0.0, 0.0],
            row2: [0.0, 0.0, 1.0, 0.0],
        }];
        let bone_slice = if packet.bone_matrices.is_empty() {
            &dummy_bone[..]
        } else {
            &packet.bone_matrices[..]
        };
        if bone_slice.len() > self.bone_capacity {
            self.bone_capacity = bone_slice.len().next_power_of_two();
            self.bone_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live bone matrices"),
                size: (self.bone_capacity * std::mem::size_of::<LiveBoneMatrix>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.bone_bind_group = make_bone_bg(&self.device, &self.bone_bgl, &self.bone_buffer);
        }
        self.queue
            .write_buffer(&self.bone_buffer, 0, bytemuck::cast_slice(bone_slice));

        // Grow persistent lights buffer only if needed
        let dummy_light = [LiveLight::zeroed()];
        let lights_slice = if packet.lights.is_empty() {
            &dummy_light[..]
        } else {
            &packet.lights[..]
        };
        if lights_slice.len() > self.lights_capacity {
            self.lights_capacity = lights_slice.len().next_power_of_two();
            self.lights_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("live lights"),
                size: (self.lights_capacity * std::mem::size_of::<LiveLight>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.frame_bind_group = make_frame_bg(
                &self.device,
                &self.frame_bgl,
                &self.frame_uniform,
                &self.lights_buffer,
                &self.shadow_view,
                &self.shadow_near_view,
                &self.shadow_sampler,
            );
        }
        self.queue
            .write_buffer(&self.lights_buffer, 0, bytemuck::cast_slice(lights_slice));
    }

    /// Evict all cached GPU meshes and textures on world teardown.
    pub fn clear_caches(&mut self) {
        self.generation += 1;
        self.meshes.clear();
        self.skinned_meshes.clear();
        self.textures.clear();
        if let Some(rec) = self.recorder.as_mut() {
            rec.meshes.clear();
            rec.skinned_meshes.clear();
            rec.textures.clear();
        }
    }

    pub fn has_mesh(&self, key: u64) -> bool {
        self.meshes.contains_key(&key)
    }

    pub fn has_skinned_mesh(&self, key: u64) -> bool {
        self.skinned_meshes.contains_key(&key)
    }

    pub fn has_texture(&self, key: u64) -> bool {
        self.textures.contains_key(&key)
    }

    pub fn cached_mesh_count(&self) -> usize {
        self.meshes.len() + self.skinned_meshes.len()
    }

    pub fn cached_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Upload a static or landscape mesh once into the persistent GPU mesh cache.
    pub fn upload_mesh(&mut self, key: u64, vertices: &[LiveVertex], indices: &[u32]) {
        if vertices.is_empty() || indices.is_empty() {
            return;
        }
        let vb = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        let ib = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            });
        if let Some(rec) = self.recorder.as_mut() {
            rec.meshes.insert(
                key,
                SavedMesh {
                    key,
                    vertices: vertices.to_vec(),
                    indices: indices.to_vec(),
                },
            );
        }
        self.meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
            },
        );
    }

    /// Upload a GPU-skinned skeletal mesh once into the persistent GPU mesh cache.
    pub fn upload_skinned_mesh(
        &mut self,
        key: u64,
        vertices: &[LiveSkinnedVertex],
        indices: &[u32],
    ) {
        if vertices.is_empty() || indices.is_empty() {
            return;
        }
        let vb = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        let ib = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            });
        if let Some(rec) = self.recorder.as_mut() {
            rec.skinned_meshes.insert(
                key,
                SavedSkinnedMesh {
                    key,
                    vertices: vertices.to_vec(),
                    indices: indices.to_vec(),
                },
            );
        }
        self.skinned_meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
            },
        );
    }

    /// Upload a resident UE `UTexture2D` mip once into the persistent GPU texture cache.
    pub fn upload_texture(&mut self, key: u64, upload: LiveTextureUpload<'_>) -> bool {
        if upload.width == 0 || upload.height == 0 || upload.bytes.is_empty() {
            return false;
        }
        let (wgpu_fmt, bytes_per_row, rows_per_image) = match upload.format {
            LiveTextureFormat::Bgra8Srgb => (
                wgpu::TextureFormat::Bgra8UnormSrgb,
                upload.width * 4,
                upload.height,
            ),
            LiveTextureFormat::Rgba8Srgb => (
                wgpu::TextureFormat::Rgba8UnormSrgb,
                upload.width * 4,
                upload.height,
            ),
            LiveTextureFormat::R8Unorm => (
                wgpu::TextureFormat::R8Unorm,
                upload.width,
                upload.height,
            ),
            LiveTextureFormat::Bc1Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc1RgbaUnormSrgb,
                    (upload.width / 4) * 8,
                    upload.height / 4,
                )
            }
            LiveTextureFormat::Bc2Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc2RgbaUnormSrgb,
                    (upload.width / 4) * 16,
                    upload.height / 4,
                )
            }
            LiveTextureFormat::Bc3Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc3RgbaUnormSrgb,
                    (upload.width / 4) * 16,
                    upload.height / 4,
                )
            }
            LiveTextureFormat::Bc7Srgb => {
                if !self.supports_bc || upload.width % 4 != 0 || upload.height % 4 != 0 {
                    return false;
                }
                (
                    wgpu::TextureFormat::Bc7RgbaUnormSrgb,
                    (upload.width / 4) * 16,
                    upload.height / 4,
                )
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
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cached UE texture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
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
                _view: view,
                bind_group,
            },
        );
        true
    }
}
