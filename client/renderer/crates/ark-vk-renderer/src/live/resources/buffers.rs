//! Mesh/skinned vertex+index buffer uploads, dynamic per-frame instance/bone/light
//! buffers, water/dynamic buffer creation, cache eviction queries, and render-target
//! resize. Includes the shared OOM-scoped `try_create_*` allocation helpers.

use ark_swapchain_interop::AdapterLuid;
use bytemuck::Zeroable;
use wgpu::util::DeviceExt;

use crate::snapshot::{SavedMesh, SavedSkinnedMesh};

use super::super::pipelines::LiveBindGroupLayouts;
use super::super::{
    build_water_grid, half_res_cloud_extent, LandscapeWeightmapMeta, LiveBackend, LiveBoneMatrix, LiveFramePacket,
    LiveFrameUniform, LiveInstance, LiveLight, LiveSkinnedInstance, LiveSkinnedVertex, LiveVertex,
    UniversalMaterialGpu, TIMESTAMP_READBACK_BYTES,
};

use super::{
    xy_bounds_to_uv_scale_bias, CachedGpuMesh, DynamicFrameBuffers, WaterResources, LANDSCAPE_FAR_LOD_KEY_BIT,
};

/// Allocates a GPU buffer inside `OutOfMemory` + `Validation` error scopes so VRAM exhaustion
/// returns `Err(msg)` cleanly instead of triggering wgpu's default panic and poisoning host locks.
pub(in crate::live) fn try_create_buffer(
    device: &wgpu::Device,
    desc: &wgpu::BufferDescriptor<'_>,
) -> Result<wgpu::Buffer, String> {
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let buf = device.create_buffer(desc);
    let val_err = pollster::block_on(val_scope.pop());
    let oom_err = pollster::block_on(oom_scope.pop());
    if let Some(e) = oom_err {
        return Err(format!(
            "GPU OutOfMemory creating buffer {:?} ({} B): {e}",
            desc.label, desc.size
        ));
    }
    if let Some(e) = val_err {
        return Err(format!(
            "GPU validation error creating buffer {:?} ({} B): {e}",
            desc.label, desc.size
        ));
    }
    Ok(buf)
}

/// Allocates and initializes a GPU buffer inside `OutOfMemory` + `Validation` error scopes so
/// VRAM exhaustion returns `Err(msg)` cleanly instead of panicking.
pub(in crate::live) fn try_create_buffer_init(
    device: &wgpu::Device,
    desc: &wgpu::util::BufferInitDescriptor<'_>,
) -> Result<wgpu::Buffer, String> {
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let buf = device.create_buffer_init(desc);
    let val_err = pollster::block_on(val_scope.pop());
    let oom_err = pollster::block_on(oom_scope.pop());
    if let Some(e) = oom_err {
        return Err(format!(
            "GPU OutOfMemory creating buffer {:?} ({} B): {e}",
            desc.label,
            desc.contents.len()
        ));
    }
    if let Some(e) = val_err {
        return Err(format!(
            "GPU validation error creating buffer {:?} ({} B): {e}",
            desc.label,
            desc.contents.len()
        ));
    }
    Ok(buf)
}

/// Allocates a GPU texture inside `OutOfMemory` + `Validation` error scopes so VRAM exhaustion
/// or out-of-range dimensions return `Err(msg)` cleanly instead of panicking.
pub(in crate::live) fn try_create_texture(
    device: &wgpu::Device,
    desc: &wgpu::TextureDescriptor<'_>,
) -> Result<wgpu::Texture, String> {
    let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let tex = device.create_texture(desc);
    let val_err = pollster::block_on(val_scope.pop());
    let oom_err = pollster::block_on(oom_scope.pop());
    if let Some(e) = oom_err {
        return Err(format!(
            "GPU OutOfMemory creating texture {:?} ({}x{} {:?}): {e}",
            desc.label, desc.size.width, desc.size.height, desc.format
        ));
    }
    if let Some(e) = val_err {
        return Err(format!(
            "GPU validation error creating texture {:?} ({}x{} {:?}): {e}",
            desc.label, desc.size.width, desc.size.height, desc.format
        ));
    }
    Ok(tex)
}

pub(in crate::live) fn create_water_resources(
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

#[allow(clippy::too_many_arguments)]
pub(in crate::live) fn create_dynamic_buffers(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bgls: &LiveBindGroupLayouts,
    hdr_view: &wgpu::TextureView,
    clamp_sampler: &wgpu::Sampler,
    shadow_view: &wgpu::TextureView,
    shadow_near_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
    cloud_weather_view: &wgpu::TextureView,
    cloud_linear_sampler: &wgpu::Sampler,
    sky_view_view: &wgpu::TextureView,
    transmittance_view: &wgpu::TextureView,
    sky_lut_sampler: &wgpu::Sampler,
) -> DynamicFrameBuffers {
    // Pre-allocate persistent dynamic buffers (16k static instances, 256 skinned, 4096 bones, 64 lights, 256 materials)
    let instance_capacity = 16_384;
    let skinned_instance_capacity = 256;
    let bone_capacity = 4_096;
    let lights_capacity = 64;
    let material_capacity = 256;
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
    let material_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("live universal materials"),
        size: (material_capacity * UniversalMaterialGpu::SIZE_BYTES) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&material_buffer, 0, &UniversalMaterialGpu::default().to_le_bytes());
    let frame_bind_group = make_frame_bg(
        device,
        &bgls.frame_bgl,
        &frame_uniform,
        &lights_buffer,
        shadow_view,
        shadow_near_view,
        shadow_sampler,
        &material_buffer,
        cloud_weather_view,
        cloud_linear_sampler,
        sky_view_view,
        transmittance_view,
        sky_lut_sampler,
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
        material_buffer,
        material_capacity,
        frame_bind_group,
        shadow_frame_bind_group,
        post_bg,
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::live) fn make_frame_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    frame_uniform: &wgpu::Buffer,
    lights_buffer: &wgpu::Buffer,
    shadow_view: &wgpu::TextureView,
    shadow_near_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
    material_buffer: &wgpu::Buffer,
    cloud_weather_view: &wgpu::TextureView,
    cloud_linear_sampler: &wgpu::Sampler,
    sky_view_view: &wgpu::TextureView,
    transmittance_view: &wgpu::TextureView,
    sky_lut_sampler: &wgpu::Sampler,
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
            wgpu::BindGroupEntry {
                binding: 5,
                resource: material_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::TextureView(cloud_weather_view),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::Sampler(cloud_linear_sampler),
            },
            // Stage V2.3: physical SkyAtmosphere LUTs (persistent textures, views
            // stable across rebakes — contents rewritten in place on sun moves).
            wgpu::BindGroupEntry {
                binding: 8,
                resource: wgpu::BindingResource::TextureView(sky_view_view),
            },
            wgpu::BindGroupEntry {
                binding: 9,
                resource: wgpu::BindingResource::TextureView(transmittance_view),
            },
            wgpu::BindGroupEntry {
                binding: 10,
                resource: wgpu::BindingResource::Sampler(sky_lut_sampler),
            },
        ],
    })
}

pub(in crate::live) fn make_bone_bg(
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
    pub(in crate::live) fn upload_frame_dynamic_buffers(&mut self, packet: &LiveFramePacket) {
        // Grow persistent instance buffer only if needed (zero alloc in steady state)
        let needed_instances = packet.instances.len().max(1);
        if needed_instances > self.instance_capacity {
            let next_cap = needed_instances.next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live instances"),
                    size: (next_cap * std::mem::size_of::<LiveInstance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.instance_capacity = next_cap;
                self.instance_buffer = buf;
            }
        }
        let upload_instances = packet.instances.len().min(self.instance_capacity);
        if upload_instances > 0 {
            self.queue.write_buffer(
                &self.instance_buffer,
                0,
                bytemuck::cast_slice(&packet.instances[..upload_instances]),
            );
        }

        // Grow persistent skinned instance & bone palette buffers only if needed
        let needed_skinned = packet.skinned_instances.len().max(1);
        if needed_skinned > self.skinned_instance_capacity {
            let next_cap = needed_skinned.next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live skinned instances"),
                    size: (next_cap * std::mem::size_of::<LiveSkinnedInstance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.skinned_instance_capacity = next_cap;
                self.skinned_instance_buffer = buf;
            }
        }
        let upload_skinned = packet.skinned_instances.len().min(self.skinned_instance_capacity);
        if upload_skinned > 0 {
            self.queue.write_buffer(
                &self.skinned_instance_buffer,
                0,
                bytemuck::cast_slice(&packet.skinned_instances[..upload_skinned]),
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
            let next_cap = bone_slice.len().next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live bone matrices"),
                    size: (next_cap * std::mem::size_of::<LiveBoneMatrix>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.bone_capacity = next_cap;
                self.bone_buffer = buf;
                self.bone_bind_group = make_bone_bg(&self.device, &self.bone_bgl, &self.bone_buffer);
            }
        }
        let upload_bones = bone_slice.len().min(self.bone_capacity);
        if upload_bones > 0 {
            self.queue
                .write_buffer(&self.bone_buffer, 0, bytemuck::cast_slice(&bone_slice[..upload_bones]));
        }

        // Grow persistent lights buffer only if needed
        let dummy_light = [LiveLight::zeroed()];
        let lights_slice = if packet.lights.is_empty() {
            &dummy_light[..]
        } else {
            &packet.lights[..]
        };
        if lights_slice.len() > self.lights_capacity {
            let next_cap = lights_slice.len().next_power_of_two();
            if let Ok(buf) = try_create_buffer(
                &self.device,
                &wgpu::BufferDescriptor {
                    label: Some("live lights"),
                    size: (next_cap * std::mem::size_of::<LiveLight>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ) {
                self.lights_capacity = next_cap;
                self.lights_buffer = buf;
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
                    &self.sky_atmo.sky_view_view,
                    &self.sky_atmo.transmittance_view,
                    &self.sky_atmo.sampler,
                );
            }
        }
        let upload_lights = lights_slice.len().min(self.lights_capacity);
        if upload_lights > 0 {
            self.queue.write_buffer(
                &self.lights_buffer,
                0,
                bytemuck::cast_slice(&lights_slice[..upload_lights]),
            );
        }
    }

    /// Evict all cached GPU meshes and textures on world teardown.
    pub fn clear_caches(&mut self) {
        self.generation += 1;
        self.meshes.clear();
        self.skinned_meshes.clear();
        self.textures.clear();
        self.material_bgs.clear();
        self.landscape_weightmaps.clear();
        self.material_table_hash = 0;
        self.queue
            .write_buffer(&self.material_buffer, 0, &UniversalMaterialGpu::default().to_le_bytes());
        if let Some(rec) = self.recorder.as_mut() {
            rec.meshes.clear();
            rec.skinned_meshes.clear();
            rec.textures.clear();
            rec.universal_materials.clear();
            rec.material_table_hash = 0;
            rec.material_bindings.clear();
            rec.landscape_weightmaps.clear();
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
    /// Returns `false` cleanly on GPU OutOfMemory or empty/invalid input instead of panicking.
    pub fn upload_mesh(&mut self, key: u64, vertices: &[LiveVertex], indices: &[u32]) -> bool {
        if vertices.is_empty() || indices.is_empty() {
            return false;
        }
        let Ok(vb) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            },
        ) else {
            return false;
        };
        let Ok(ib) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            },
        ) else {
            return false;
        };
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
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut min_z = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut max_z = f32::NEG_INFINITY;
        for v in vertices {
            min_x = min_x.min(v.pos[0]);
            min_y = min_y.min(v.pos[1]);
            min_z = min_z.min(v.pos[2]);
            max_x = max_x.max(v.pos[0]);
            max_y = max_y.max(v.pos[1]);
            max_z = max_z.max(v.pos[2]);
        }
        let local_xy_bounds = [min_x, min_y, max_x, max_y];
        let local_bounds = [min_x, min_y, min_z, max_x, max_y, max_z];
        if let Some(wm) = self
            .landscape_weightmaps
            .get(&key)
            .or_else(|| self.landscape_weightmaps.get(&(key & !LANDSCAPE_FAR_LOD_KEY_BIT)))
        {
            let meta = LandscapeWeightmapMeta {
                uv_scale_bias: xy_bounds_to_uv_scale_bias(local_xy_bounds),
                flags: [1.0, wm.width as f32, wm.height as f32, 0.0],
            };
            self.queue.write_buffer(&wm.meta_buf, 0, bytemuck::bytes_of(&meta));
        }
        self.meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
                local_xy_bounds,
                local_bounds,
            },
        );
        true
    }

    /// Upload a GPU-skinned skeletal mesh once into the persistent GPU mesh cache.
    /// Returns `false` cleanly on GPU OutOfMemory or empty/invalid input instead of panicking.
    pub fn upload_skinned_mesh(&mut self, key: u64, vertices: &[LiveSkinnedVertex], indices: &[u32]) -> bool {
        if vertices.is_empty() || indices.is_empty() {
            return false;
        }
        let Ok(vb) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh vb"),
                contents: bytemuck::cast_slice(vertices),
                usage: wgpu::BufferUsages::VERTEX,
            },
        ) else {
            return false;
        };
        let Ok(ib) = try_create_buffer_init(
            &self.device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("cached UE skinned mesh ib"),
                contents: bytemuck::cast_slice(indices),
                usage: wgpu::BufferUsages::INDEX,
            },
        ) else {
            return false;
        };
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
        let mut sb = [
            f32::INFINITY,
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for v in vertices {
            for a in 0..3 {
                sb[a] = sb[a].min(v.pos[a]);
                sb[a + 3] = sb[a + 3].max(v.pos[a]);
            }
        }
        self.skinned_meshes.insert(
            key,
            CachedGpuMesh {
                vertices: vb,
                indices: ib,
                index_count: indices.len() as u32,
                local_xy_bounds: [0.0, 0.0, 1.0, 1.0],
                local_bounds: sb,
            },
        );
        true
    }

    /// Returns the Vulkan physical device's canonical 64-bit Windows `AdapterLuid`.
    #[inline]
    pub fn adapter_luid(&self) -> AdapterLuid {
        self.adapter_luid
    }

    /// Returns `true` when Win32 external memory + semaphore extensions are enabled on this device.
    #[inline]
    pub fn supports_win32_interop(&self) -> bool {
        self.supports_win32_interop
    }

    /// Returns the active swapchain interop resize epoch (`0` when interop is not configured).
    #[inline]
    pub fn interop_resize_epoch(&self) -> u64 {
        self.swapchain_interop.as_ref().map(|s| s.resize_epoch).unwrap_or(0)
    }

    /// Rebuilds resolution-dependent HDR/depth/post render targets without evicting any cached
    /// GPU meshes or textures (used during `IDXGISwapChain3::ResizeBuffers` cutover transitions).
    pub fn resize_render_targets(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (self.extent.width == width && self.extent.height == height) {
            return;
        }
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let make_tex = |label, format, usage| {
            try_create_texture(
                &self.device,
                &wgpu::TextureDescriptor {
                    label: Some(label),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                },
            )
        };
        let Ok(hdr_color) = make_tex(
            "live HDR color",
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let hdr_view = hdr_color.create_view(&Default::default());
        let Ok(target) = make_tex(
            "live sRGB target",
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        ) else {
            return;
        };
        let Ok(depth_tex) = make_tex(
            "live reversed Z",
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        ) else {
            return;
        };
        let depth_view = depth_tex.create_view(&Default::default());
        let Ok(depth_copy_tex) = make_tex(
            "live depth copy for water",
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let depth_copy_view = depth_copy_tex.create_view(&Default::default());
        // Half-res cloud targets at the new size (same 1/2 x 1/2 sizing as backend creation).
        let (half_w, half_h) = half_res_cloud_extent(width, height);
        let half_extent = wgpu::Extent3d {
            width: half_w,
            height: half_h,
            depth_or_array_layers: 1,
        };
        let make_half_tex = |label, format, usage| {
            try_create_texture(
                &self.device,
                &wgpu::TextureDescriptor {
                    label: Some(label),
                    size: half_extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                },
            )
        };
        let Ok(cloud_half_tex) = make_half_tex(
            "live volumetric clouds half-res",
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let cloud_half_view = cloud_half_tex.create_view(&Default::default());
        let Ok(cloud_half_depth_tex) = make_half_tex(
            "live volumetric clouds half-res depth",
            wgpu::TextureFormat::Depth32Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        ) else {
            return;
        };
        let cloud_half_depth_view = cloud_half_depth_tex.create_view(&Default::default());
        let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let Ok(readback) = try_create_buffer(
            &self.device,
            &wgpu::BufferDescriptor {
                label: Some("live color and timestamps"),
                size: u64::from(pitch) * u64::from(height) + TIMESTAMP_READBACK_BYTES,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            },
        ) else {
            return;
        };
        self.water_depth_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("water depth bg"),
            layout: &self.water_depth_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&depth_copy_view),
            }],
        });
        self.cloud_half_bg = self.cloud_gpu.create_bind_group(&self.device, &cloud_half_depth_view);
        self.cloud_depth_downsample_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cloud half-res depth downsample bg"),
            layout: &self.cloud_depth_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&depth_copy_view),
            }],
        });
        self.cloud_upsample_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cloud half-res upsample bg"),
            layout: &self.cloud_upsample_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&cloud_half_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                },
            ],
        });
        self.post_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("live post bg"),
            layout: &self.post_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&hdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.clamp_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.frame_uniform.as_entire_binding(),
                },
            ],
        });
        self._hdr_color = hdr_color;
        self.hdr_view = hdr_view;
        self.depth_tex = depth_tex;
        self.depth_view = depth_view;
        self.depth_copy_tex = depth_copy_tex;
        self._cloud_half_tex = cloud_half_tex;
        self.cloud_half_view = cloud_half_view;
        self._cloud_half_depth_tex = cloud_half_depth_tex;
        self.cloud_half_depth_view = cloud_half_depth_view;
        self.target = target;
        self.readback = readback;
        self.extent = extent;
        self.pitch = pitch;
    }
}
