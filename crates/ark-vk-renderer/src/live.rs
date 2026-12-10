//! Offscreen Vulkan rasterization of captured UE triangles with their original projection.

use std::{ops::Range, sync::mpsc, time::Instant};

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::math::Mat4;

const SHADER: &str = r#"
struct Light {
    position_radius: vec4f,
    direction_intensity: vec4f,
    color: vec4f,
};
@group(0) @binding(0) var<uniform> view_projection: mat4x4f;
@group(0) @binding(1) var<storage, read> lights: array<Light>;

struct Vertex {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) tint: vec3f,
};

@vertex fn vs(
    @location(0) pos: vec3f,
    @location(1) x: vec4f,
    @location(2) y: vec4f,
    @location(3) z: vec4f,
    @location(4) color: vec4f,
) -> Vertex {
    let local = vec4f(pos, 1.0);
    let world = vec3f(dot(x, local), dot(y, local), dot(z, local));
    return Vertex(view_projection * vec4f(world, 1.0), world, color.rgb);
}

@fragment fn fs(v: Vertex) -> @location(0) vec4f {
    let cross_normal = cross(dpdy(v.world), dpdx(v.world));
    let normal = cross_normal * inverseSqrt(max(dot(cross_normal, cross_normal), 1e-12));
    var illumination = vec3f(0.12);
    for (var i = 0u; i < arrayLength(&lights); i++) {
        let light = lights[i];
        let offset = light.position_radius.xyz - v.world;
        let distance = max(length(offset), 0.001);
        let radius = light.position_radius.w;
        let directional = radius <= 0.0;
        let direction = select(offset / distance, -light.direction_intensity.xyz, directional);
        let attenuation = select(pow(max(1.0 - distance / max(radius, 0.001), 0.0), 2.0), 1.0, directional);
        illumination += light.color.rgb * light.direction_intensity.w * abs(dot(normal, direction)) * attenuation;
    }
    let lit = illumination * v.tint;
    return vec4f(lit / (1.0 + lit), 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct LiveInstance {
    pub rows: [[f32; 4]; 3],
    pub tint: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct LiveLight {
    pub position_radius: [f32; 4],
    pub direction_intensity: [f32; 4],
    pub color: [f32; 4],
}

pub struct LiveDraw {
    pub indices: Range<u32>,
    pub base_vertex: i32,
    pub instances: Range<u32>,
}

pub struct LiveGeometry {
    pub view_projection: Mat4,
    pub vertices: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub instances: Vec<LiveInstance>,
    pub lights: Vec<LiveLight>,
    pub draws: Vec<LiveDraw>,
}

pub struct LiveImage {
    pub rgba: Vec<u8>,
    pub gpu_ms: f64,
    pub submit_and_readback_ms: f64,
}

pub struct LiveBackend {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pub adapter: String,
    pipeline: wgpu::RenderPipeline,
    target: wgpu::Texture,
    depth: wgpu::TextureView,
    readback: wgpu::Buffer,
    query: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    extent: wgpu::Extent3d,
    pitch: u32,
}

impl LiveBackend {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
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
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ASA live Vulkan"),
            required_features: wgpu::Features::TIMESTAMP_QUERY,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = |label, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let color = wgpu::TextureFormat::Rgba8UnormSrgb;
        let target = texture(
            "live color",
            color,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let depth_format = wgpu::TextureFormat::Depth32Float;
        let depth = texture(
            "live reversed Z",
            depth_format,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        )
        .create_view(&Default::default());
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ASA live triangle shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ASA live triangles"), layout: None,
            vertex: wgpu::VertexState {
                module: &shader, entry_point: Some("vs"), compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout {
                        array_stride: 12, step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3],
                    }),
                    Some(wgpu::VertexBufferLayout {
                        array_stride: 64, step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4],
                    }),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader, entry_point: Some("fs"), compilation_options: Default::default(),
                targets: &[Some(color.into())],
            }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format, depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Greater), stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let pitch = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let readback = buffer(
            "live color and timestamps",
            u64::from(pitch) * u64::from(height) + 16,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let resolve = buffer(
            "live timestamps",
            16,
            wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        );
        let query = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("live render duration"),
            ty: wgpu::QueryType::Timestamp,
            count: 2,
        });
        Ok(Self {
            device,
            queue,
            adapter: info.name,
            pipeline,
            target,
            depth,
            readback,
            query,
            resolve,
            extent,
            pitch,
        })
    }

    pub fn render(&self, scene: &LiveGeometry) -> Result<LiveImage, String> {
        if scene.draws.is_empty() {
            return Err("no live UE triangles in the captured view".into());
        }
        let start = Instant::now();
        let upload = |label, contents, usage| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents,
                    usage,
                })
        };
        let vertices = upload(
            "UE vertices",
            bytemuck::cast_slice(&scene.vertices),
            wgpu::BufferUsages::VERTEX,
        );
        let indices = upload(
            "UE indices",
            bytemuck::cast_slice(&scene.indices),
            wgpu::BufferUsages::INDEX,
        );
        let transforms = upload(
            "UE transforms",
            bytemuck::cast_slice(&scene.instances),
            wgpu::BufferUsages::VERTEX,
        );
        let camera = upload(
            "UE camera",
            bytemuck::bytes_of(&scene.view_projection),
            wgpu::BufferUsages::UNIFORM,
        );
        let unlit = [LiveLight::zeroed()];
        let lights = if scene.lights.is_empty() {
            &unlit[..]
        } else {
            &scene.lights
        };
        let lights = upload(
            "UE lights",
            bytemuck::cast_slice(lights),
            wgpu::BufferUsages::STORAGE,
        );
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: lights.as_entire_binding(),
                },
            ],
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let view = self.target.create_view(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ASA live mesh preview"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.01,
                            g: 0.01,
                            b: 0.01,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    stencil_ops: None,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                }),
                timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                    query_set: &self.query,
                    beginning_of_pass_write_index: Some(0),
                    end_of_pass_write_index: Some(1),
                }),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.set_vertex_buffer(1, transforms.slice(..));
            pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
            for draw in &scene.draws {
                pass.draw_indexed(
                    draw.indices.clone(),
                    draw.base_vertex,
                    draw.instances.clone(),
                );
            }
        }
        encoder.copy_texture_to_buffer(
            self.target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.pitch),
                    rows_per_image: Some(self.extent.height),
                },
            },
            self.extent,
        );
        let image_bytes = u64::from(self.pitch) * u64::from(self.extent.height);
        encoder.resolve_query_set(&self.query, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, image_bytes, 16);
        let index = self.queue.submit([encoder.finish()]);
        let (send, recv) = mpsc::sync_channel(1);
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .map_err(|e| e.to_string())?;
        recv.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let mapped = self
            .readback
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        let (pixels, timestamps) = mapped.split_at(image_bytes as usize);
        let t0 = u64::from_le_bytes(timestamps[..8].try_into().unwrap());
        let t1 = u64::from_le_bytes(timestamps[8..].try_into().unwrap());
        let rgba = pixels
            .chunks_exact(self.pitch as usize)
            .flat_map(|row| &row[..self.extent.width as usize * 4])
            .copied()
            .collect();
        drop(mapped);
        self.readback.unmap();
        Ok(LiveImage {
            rgba,
            gpu_ms: t1.saturating_sub(t0) as f64 * f64::from(self.queue.get_timestamp_period())
                / 1e6,
            submit_and_readback_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }
}
