//! Own the live snapshot on the host side and render CPU-resident UE geometry off the GameThread.

use std::collections::btree_map::{BTreeMap, Entry};

use ark_ue_bridge::host_abi::{CameraSnapshot, HostTelemetry};
use ark_ue_bridge::live_mesh::{
    read_ism_batch, skeletal_mesh_triangles, static_mesh_triangles, MeshTriangles,
};
use ark_ue_bridge::{
    InstancedStaticMeshBatchPod, LightPod, RawProcessMemory, SkeletalMeshPod,
    StaticMeshInstancePod, TransformPod,
};
use ark_vk_renderer::live::{LiveBackend, LiveDraw, LiveGeometry, LiveInstance, LiveLight};
use ark_vk_renderer::math::{mat4_mul, mat4_mul_vec4, Mat4};

pub struct LiveState {
    pub telemetry: HostTelemetry,
    pub width: u32,
    pub height: u32,
    pub gpu_requested: bool,
    pub camera: Option<CameraSnapshot>,
    pub statics: Vec<StaticMeshInstancePod>,
    pub ism: Vec<InstancedStaticMeshBatchPod>,
    pub lights: Vec<LightPod>,
    pub skeletal: Vec<SkeletalMeshPod>,
    pub backend: Option<LiveBackend>,
}

impl LiveState {
    pub fn render(&mut self) -> Result<(), String> {
        let camera = self.camera.take().ok_or("no fresh live snapshot")?;
        let project = view_projection(camera);
        let mut scene = LiveGeometry {
            view_projection: project,
            vertices: Vec::new(),
            indices: Vec::new(),
            instances: Vec::new(),
            lights: self
                .lights
                .iter()
                .filter(|l| l.visible != 0)
                .map(|light| {
                    let (_, t, _) = light.transform.to_camera_relative_f32(camera.origin);
                    let rows = transform_rows(light.transform, camera.origin);
                    LiveLight {
                        position_radius: [t[0], t[1], t[2], light.attenuation_radius],
                        direction_intensity: [
                            rows[0][0],
                            rows[1][0],
                            rows[2][0],
                            (light.intensity.max(0.0) / 5.0).min(3.0),
                        ],
                        color: light.color_linear,
                    }
                })
                .collect(),
            draws: Vec::new(),
        };
        let mem = RawProcessMemory;
        let mut assets = BTreeMap::new();
        let mut matrices = Vec::new();
        let mut static_drawn = 0;
        let mut ism_drawn = 0;
        let mut skeletal_drawn = 0;
        for pod in &self.statics {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            if let Some(asset) = static_asset(&mut assets, pod.static_mesh_ptr, &mem) {
                let rows = transform_rows(pod.transform, camera.origin);
                if asset.visible(project, rows) {
                    asset.instances.push(LiveInstance {
                        rows,
                        tint: [0.36, 0.38, 0.41, 1.0],
                    });
                    static_drawn += 1;
                }
            }
        }
        for batch in &self.ism {
            if batch.visible == 0 || batch.hidden_in_game != 0 {
                continue;
            }
            let Some(asset) = static_asset(&mut assets, batch.static_mesh_ptr, &mem) else {
                continue;
            };
            if !read_ism_batch(&mem, batch, &mut matrices) {
                continue;
            }
            let parent = transform_rows(batch.transform, camera.origin);
            for bytes in matrices.chunks_exact(64) {
                let rows = compose_ism(parent, bytes);
                if asset.visible(project, rows) {
                    asset.instances.push(LiveInstance {
                        rows,
                        tint: [0.23, 0.38, 0.16, 1.0],
                    });
                    ism_drawn += 1;
                }
            }
        }
        let mut skeletal_assets = BTreeMap::new();
        for pod in &self.skeletal {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            let asset = skeletal_assets
                .entry(pod.skinned_asset_ptr)
                .or_insert_with(|| {
                    skeletal_mesh_triangles(&mem, pod.skinned_asset_ptr).map(Asset::new)
                });
            let Some(asset) = asset else { continue };
            let rows = transform_rows(pod.transform, camera.origin);
            // A first-person view can originate inside the owning mesh's bind pose.
            // UE uses view-dependent visibility and a separate animated arms mesh.
            // Omit that enclosing bind pose from this diagnostic pass.
            if !asset.contains_camera(rows) && asset.visible(project, rows) {
                asset.instances.push(LiveInstance {
                    rows,
                    tint: [0.47, 0.30, 0.22, 1.0],
                });
                skeletal_drawn += 1;
            }
        }
        for (_, asset) in assets.into_iter().chain(skeletal_assets) {
            let Some(asset) = asset else { continue };
            if asset.instances.is_empty() {
                continue;
            }
            let base_vertex = scene.vertices.len() as i32;
            let start_i = scene.indices.len() as u32;
            let start_instance = scene.instances.len() as u32;
            scene.vertices.extend(asset.mesh.positions);
            scene.indices.extend(asset.mesh.indices);
            scene.instances.extend(asset.instances);
            scene.draws.push(LiveDraw {
                indices: start_i..scene.indices.len() as u32,
                base_vertex,
                instances: start_instance..scene.instances.len() as u32,
            });
        }
        self.telemetry.visible_static_instances = static_drawn;
        self.telemetry.bvh_visible_actors = ism_drawn;
        self.telemetry.visible_skeletal_instances = skeletal_drawn;
        self.telemetry.indirect_draws = scene.draws.len() as u32;
        if scene.draws.is_empty() {
            return Err("no CPU-resident UE triangles intersect the view".into());
        }
        if self.backend.is_none() {
            let backend = LiveBackend::new(self.width, self.height)?;
            eprintln!("ark_renderer_host live Vulkan adapter {}", backend.adapter);
            self.backend = Some(backend);
        }
        self.telemetry.gpu_enabled = 1;
        self.telemetry.gpu_discrete = 1;
        let frame = self.backend.as_ref().unwrap().render(&scene)?;
        // A clear-only result provides no proof that the captured world reached the GPU.
        if !frame
            .rgba
            .chunks_exact(4)
            .any(|pixel| pixel != &frame.rgba[..4])
        {
            return Err("live raster contained only the clear color".into());
        }
        if let Some(dir) = std::env::var_os("ASA_RENDERER_FRAME_DIR") {
            let path = std::path::Path::new(&dir)
                .join(format!("renderer-rust-{}.png", self.telemetry.frame_index));
            let mut encoder = png::Encoder::new(
                std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| e.to_string())?),
                self.width,
                self.height,
            );
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .and_then(|mut writer| writer.write_image_data(&frame.rgba))
                .map_err(|e| e.to_string())?;
        }
        self.telemetry.gpu_render_ms = frame.gpu_ms;
        self.telemetry.total_frame_ms = frame.submit_and_readback_ms;
        Ok(())
    }

    pub fn reset(&mut self) {
        self.camera = None;
        self.backend = None;
        self.telemetry.gpu_enabled = 0;
        self.telemetry.gpu_discrete = 0;
    }
}

struct Asset {
    mesh: MeshTriangles,
    center: [f32; 3],
    extent: [f32; 3],
    instances: Vec<LiveInstance>,
}

type Affine = [[f32; 4]; 3];

fn static_asset<'a>(
    assets: &'a mut BTreeMap<u64, Option<Asset>>,
    ptr: u64,
    reader: &RawProcessMemory,
) -> Option<&'a mut Asset> {
    match assets.entry(ptr) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(static_mesh_triangles(reader, ptr).map(Asset::new)),
    }
    .as_mut()
}

impl Asset {
    fn new(mesh: MeshTriangles) -> Self {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for position in &mesh.positions {
            for i in 0..3 {
                min[i] = min[i].min(position[i]);
                max[i] = max[i].max(position[i]);
            }
        }
        Self {
            mesh,
            center: std::array::from_fn(|i| 0.5 * (max[i] + min[i])),
            extent: std::array::from_fn(|i| 0.5 * (max[i] - min[i])),
            instances: Vec::new(),
        }
    }

    fn contains_camera(&self, rows: Affine) -> bool {
        let translation = [rows[0][3], rows[1][3], rows[2][3]];
        // A component transform is rotation times a diagonal scale, so its
        // columns are orthogonal even with nonuniform or negative scale.
        (0..3).all(|i| {
            let axis = [rows[0][i], rows[1][i], rows[2][i]];
            let scale_sq = ark_vk_renderer::math::vec3_dot(axis, axis);
            scale_sq > 0.0
                && (-ark_vk_renderer::math::vec3_dot(axis, translation) / scale_sq - self.center[i])
                    .abs()
                    <= self.extent[i]
        })
    }

    fn visible(&self, vp: Mat4, rows: Affine) -> bool {
        let world: [f32; 4] = std::array::from_fn(|i| {
            if i == 3 {
                return 1.0;
            }
            rows[i][3] + (0..3).map(|j| rows[i][j] * self.center[j]).sum::<f32>()
        });
        let center = mat4_mul_vec4(&vp, world);
        let axes: [[f32; 4]; 3] =
            std::array::from_fn(|j| mat4_mul_vec4(&vp, [rows[0][j], rows[1][j], rows[2][j], 0.0]));
        // Test each homogeneous clip plane against the transformed local AABB.
        let inside = |a: usize, b: usize, sign: f32| {
            center[a]
                + sign * center[b]
                + (0..3)
                    .map(|j| (axes[j][a] + sign * axes[j][b]).abs() * self.extent[j])
                    .sum::<f32>()
                >= 0.0
        };
        let far = center[2]
            + (0..3)
                .map(|j| axes[j][2].abs() * self.extent[j])
                .sum::<f32>();
        inside(3, 0, 1.0)
            && inside(3, 0, -1.0)
            && inside(3, 1, 1.0)
            && inside(3, 1, -1.0)
            && inside(3, 2, -1.0)
            && far >= 0.0
    }
}

fn view_projection(camera: CameraSnapshot) -> Mat4 {
    // The engine stores rows for row-vector multiplication. Those rows are columns
    // in WGSL without a data transpose. Shift translation before narrowing LWC to f32.
    let mut view = camera.view;
    for j in 0..3 {
        view[12 + j] += (0..3)
            .map(|i| camera.origin[i] * view[i * 4 + j])
            .sum::<f64>();
    }
    let matrix =
        |flat: [f64; 16]| std::array::from_fn(|c| std::array::from_fn(|r| flat[c * 4 + r] as f32));
    mat4_mul(&matrix(camera.projection), &matrix(view))
}

fn transform_rows(transform: TransformPod, origin: [f64; 3]) -> Affine {
    let ([x, y, z, w], t, s) = transform.to_camera_relative_f32(origin);
    [
        [
            (1.0 - 2.0 * (y * y + z * z)) * s[0],
            2.0 * (x * y - z * w) * s[1],
            2.0 * (x * z + y * w) * s[2],
            t[0],
        ],
        [
            2.0 * (x * y + z * w) * s[0],
            (1.0 - 2.0 * (x * x + z * z)) * s[1],
            2.0 * (y * z - x * w) * s[2],
            t[1],
        ],
        [
            2.0 * (x * z - y * w) * s[0],
            2.0 * (y * z + x * w) * s[1],
            (1.0 - 2.0 * (x * x + y * y)) * s[2],
            t[2],
        ],
    ]
}

fn compose_ism(parent: Affine, bytes: &[u8]) -> Affine {
    let local = |c: usize, r: usize| {
        let i = (c * 4 + r) * 4;
        f32::from_le_bytes(bytes[i..i + 4].try_into().unwrap())
    };
    std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            (0..3).map(|i| parent[r][i] * local(c, i)).sum::<f32>()
                + if c == 3 { parent[r][3] } else { 0.0 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_inside_bind_pose_is_detected_with_mirrored_nonuniform_scale() {
        let asset = Asset::new(MeshTriangles {
            positions: vec![[-2.0, 1.0, -1.0], [4.0, 3.0, 8.0]],
            indices: Vec::new(),
        });
        let mut transform = [
            [-2.0, 0.0, 0.0, 2.0],
            [0.0, 4.0, 0.0, -8.0],
            [0.0, 0.0, 1.0, -4.0],
        ];
        assert!(asset.contains_camera(transform));
        transform[1][3] = 0.0;
        assert!(!asset.contains_camera(transform));
    }
}
