//! Clean 6-pass frame graph designed for `200+ FPS` (`<= 5.0 ms` frame time) on RTX 3070.
//!
//! Replaces UE5's `~250–400`-pass RDG with 6 tightly coupled, zero-redundancy passes:
//! 1. **Depth / Hi-Z Prepass** (`0.55 ms` budget)
//! 2. **Cached Directional + Local Shadow Maps** (`0.45 ms` budget — static cascades cached)
//! 3. **GPU-Driven Opaque / Terrain / Skeletal BasePass** (`1.45 ms` budget)
//! 4. **Hardware-RT / DDGI Indirect GI Probe Pass** (`0.55 ms` budget — async compute overlap)
//! 5. **Temporal Volumetric Clouds & Atmosphere** (`0.65 ms` budget — HZB sky early-out, async overlap)
//! 6. **Post + DLSS/TAA + Native Slate UI Composite** (`0.85 ms` budget — shared UE Slate handle)

/// Logical pass identifier in the 6-pass ARK frame graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArkPassKind {
    DepthPrepassAndHiZ,
    CachedShadows,
    GpuDrivenBasePass,
    IndirectGiProbes,
    TemporalVolumetricAtmosphere,
    PostUpscaleAndSlateComposite,
}

/// Hardware queue class for explicit async-compute overlap planning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueClass {
    Graphics,
    AsyncCompute,
}

/// Resource access state used to synthesize minimal pipeline barriers / transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceState {
    Undefined,
    DepthWrite,
    DepthReadShader,
    ColorAttachmentWrite,
    ShaderRead,
    StorageWrite,
    StorageReadWrite,
    CopySrc,
    Present,
}

/// Opaque handle to a resource declared inside `FrameGraphBuilder`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResourceId(pub u32);

/// Pixel/buffer format summary for transient VRAM footprint & aliasing calculation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceFormat {
    D32Float,
    R32Float,
    Rgba16Float,
    Rgba8Unorm,
    R11G11B10Float,
    Rg16Float,
    StorageBuffer,
}

impl ResourceFormat {
    #[inline]
    pub const fn bytes_per_element(self) -> usize {
        match self {
            Self::D32Float | Self::R32Float | Self::Rgba8Unorm | Self::R11G11B10Float
            | Self::Rg16Float => 4,
            Self::Rgba16Float => 8,
            Self::StorageBuffer => 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GraphResourceDesc {
    pub id: ResourceId,
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub format: ResourceFormat,
    pub external: bool,
    pub byte_size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceAccess {
    pub resource: ResourceId,
    pub state: ResourceState,
    pub is_write: bool,
}

#[derive(Clone, Debug)]
pub struct PassNode {
    pub kind: ArkPassKind,
    pub name: &'static str,
    pub queue: QueueClass,
    pub budget_ms: f32,
    pub accesses: Vec<ResourceAccess>,
    pub has_side_effects: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceBarrier {
    pub resource: ResourceId,
    pub from: ResourceState,
    pub to: ResourceState,
}

#[derive(Clone, Debug)]
pub struct CompiledPass {
    pub pass_index: usize,
    pub kind: ArkPassKind,
    pub name: &'static str,
    pub queue: QueueClass,
    pub budget_ms: f32,
    pub barriers_before: Vec<ResourceBarrier>,
    pub depends_on_passes: Vec<usize>,
}

/// Resource lifetime `[first_pass, last_pass]` for transient heap aliasing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceLifetime {
    pub resource: ResourceId,
    pub first_pass: usize,
    pub last_pass: usize,
    pub byte_size: usize,
    pub aliased_offset: usize,
}

/// Output of `FrameGraphBuilder::compile()`: execution order, exact barriers, memory plan & budget.
#[derive(Clone, Debug)]
pub struct CompiledFrameGraph {
    pub passes: Vec<CompiledPass>,
    pub lifetimes: Vec<ResourceLifetime>,
    pub unaliased_transient_bytes: usize,
    pub aliased_transient_bytes: usize,
    pub sum_pass_budget_ms: f32,
    pub critical_path_budget_ms: f32,
}

/// Builder for the 6-pass render graph.
#[derive(Default)]
pub struct FrameGraphBuilder {
    resources: Vec<GraphResourceDesc>,
    passes: Vec<PassNode>,
}

impl FrameGraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create_texture(
        &mut self,
        name: &'static str,
        width: u32,
        height: u32,
        mip_levels: u32,
        format: ResourceFormat,
        external: bool,
    ) -> ResourceId {
        let id = ResourceId(self.resources.len() as u32);
        let mut bytes = 0usize;
        let (mut w, mut h) = (width.max(1) as usize, height.max(1) as usize);
        for _ in 0..mip_levels.max(1) {
            bytes += w * h * format.bytes_per_element();
            w = (w >> 1).max(1);
            h = (h >> 1).max(1);
        }
        self.resources.push(GraphResourceDesc {
            id,
            name,
            width,
            height,
            mip_levels,
            format,
            external,
            byte_size: bytes,
        });
        id
    }

    pub fn create_buffer(&mut self, name: &'static str, byte_size: usize, external: bool) -> ResourceId {
        let id = ResourceId(self.resources.len() as u32);
        self.resources.push(GraphResourceDesc {
            id,
            name,
            width: byte_size as u32,
            height: 1,
            mip_levels: 1,
            format: ResourceFormat::StorageBuffer,
            external,
            byte_size,
        });
        id
    }

    pub fn add_pass(&mut self, pass: PassNode) {
        self.passes.push(pass);
    }

    /// Builds the canonical 6-pass ARK 200+ FPS frame graph for `(render_width, render_height)`
    /// internal shading resolution and `(viewport_width, viewport_height)` output + Slate UI resolution.
    pub fn build_ark_6pass(
        render_width: u32,
        render_height: u32,
        viewport_width: u32,
        viewport_height: u32,
    ) -> (Self, ArkFrameResources) {
        let mut g = Self::new();

        let depth = g.create_texture(
            "SceneDepth_D32",
            render_width,
            render_height,
            1,
            ResourceFormat::D32Float,
            false,
        );
        let hiz = g.create_texture(
            "HiZ_Pyramid",
            (render_width / 2).max(1),
            (render_height / 2).max(1),
            8,
            ResourceFormat::R32Float,
            false,
        );
        let shadow_atlas = g.create_texture(
            "CachedShadowMap_2048",
            2048,
            2048,
            1,
            ResourceFormat::D32Float,
            true, // persistent across frames for static-cascade caching
        );
        let hdr_color = g.create_texture(
            "SceneHdrColor_RGBA16F",
            render_width,
            render_height,
            1,
            ResourceFormat::Rgba16Float,
            false,
        );
        let motion_vectors = g.create_texture(
            "MotionVectors_RG16F",
            render_width,
            render_height,
            1,
            ResourceFormat::Rg16Float,
            false,
        );
        let ddgi_probes = g.create_texture(
            "DDGI_IrradianceProbes",
            512,
            512,
            1,
            ResourceFormat::Rgba16Float,
            true, // persistent temporal probe grid
        );
        let cloud_rt = g.create_texture(
            "TemporalClouds_HalfRes",
            (render_width / 2).max(1),
            (render_height / 2).max(1),
            1,
            ResourceFormat::Rgba16Float,
            true, // temporal 1/16 reprojection history
        );
        let slate_ui = g.create_texture(
            "UE_SlateOverlay_Shared",
            viewport_width,
            viewport_height,
            1,
            ResourceFormat::Rgba8Unorm,
            true, // external shared DX12/Vulkan texture from Unreal Slate
        );
        let backbuffer = g.create_texture(
            "FinalBackbuffer_RGBA8",
            viewport_width,
            viewport_height,
            1,
            ResourceFormat::Rgba8Unorm,
            true,
        );

        // Pass 1: Depth / Hi-Z Prepass (0.55 ms)
        g.add_pass(PassNode {
            kind: ArkPassKind::DepthPrepassAndHiZ,
            name: "1. DepthPrepass + HiZ Pyramid",
            queue: QueueClass::Graphics,
            budget_ms: 0.55,
            accesses: vec![
                ResourceAccess {
                    resource: depth,
                    state: ResourceState::DepthWrite,
                    is_write: true,
                },
                ResourceAccess {
                    resource: hiz,
                    state: ResourceState::StorageWrite,
                    is_write: true,
                },
            ],
            has_side_effects: false,
        });

        // Pass 2: Cached Directional + Local Shadow Maps (0.45 ms — static cascades cached!)
        g.add_pass(PassNode {
            kind: ArkPassKind::CachedShadows,
            name: "2. Cached Directional+Local Shadows",
            queue: QueueClass::Graphics,
            budget_ms: 0.45,
            accesses: vec![ResourceAccess {
                resource: shadow_atlas,
                state: ResourceState::DepthWrite,
                is_write: true,
            }],
            has_side_effects: false,
        });

        // Pass 3: Hardware-RT / DDGI Indirect GI Probe Pass (0.55 ms — overlaps async compute)
        g.add_pass(PassNode {
            kind: ArkPassKind::IndirectGiProbes,
            name: "3. Hardware-RT / DDGI Indirect GI Probes",
            queue: QueueClass::AsyncCompute,
            budget_ms: 0.55,
            accesses: vec![
                ResourceAccess {
                    resource: hiz,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: ddgi_probes,
                    state: ResourceState::StorageReadWrite,
                    is_write: true,
                },
            ],
            has_side_effects: false,
        });

        // Pass 4: GPU-Driven Opaque / Terrain / Skeletal BasePass (1.45 ms)
        g.add_pass(PassNode {
            kind: ArkPassKind::GpuDrivenBasePass,
            name: "4. GPU-Driven Opaque/Terrain/Skeletal BasePass",
            queue: QueueClass::Graphics,
            budget_ms: 1.45,
            accesses: vec![
                ResourceAccess {
                    resource: depth,
                    state: ResourceState::DepthReadShader,
                    is_write: false,
                },
                ResourceAccess {
                    resource: shadow_atlas,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: ddgi_probes,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: hdr_color,
                    state: ResourceState::ColorAttachmentWrite,
                    is_write: true,
                },
                ResourceAccess {
                    resource: motion_vectors,
                    state: ResourceState::ColorAttachmentWrite,
                    is_write: true,
                },
            ],
            has_side_effects: false,
        });

        // Pass 5: Temporal Volumetric Clouds & Atmosphere (0.65 ms — HZB sky early-out, async overlap)
        g.add_pass(PassNode {
            kind: ArkPassKind::TemporalVolumetricAtmosphere,
            name: "5. Temporal Volumetric Clouds & Atmosphere",
            queue: QueueClass::AsyncCompute,
            budget_ms: 0.65,
            accesses: vec![
                ResourceAccess {
                    resource: hiz,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: cloud_rt,
                    state: ResourceState::StorageReadWrite,
                    is_write: true,
                },
            ],
            has_side_effects: false,
        });

        // Pass 6: Post + DLSS/TAA + Native Slate UI Composite (0.85 ms)
        g.add_pass(PassNode {
            kind: ArkPassKind::PostUpscaleAndSlateComposite,
            name: "6. Post + DLSS/TAA + Native Slate UI Composite",
            queue: QueueClass::Graphics,
            budget_ms: 0.85,
            accesses: vec![
                ResourceAccess {
                    resource: hdr_color,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: motion_vectors,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: cloud_rt,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: slate_ui,
                    state: ResourceState::ShaderRead,
                    is_write: false,
                },
                ResourceAccess {
                    resource: backbuffer,
                    state: ResourceState::ColorAttachmentWrite,
                    is_write: true,
                },
            ],
            has_side_effects: true,
        });

        let handles = ArkFrameResources {
            depth,
            hiz,
            shadow_atlas,
            hdr_color,
            motion_vectors,
            ddgi_probes,
            cloud_rt,
            slate_ui,
            backbuffer,
        };
        (g, handles)
    }

    /// Compiles the declared graph: culls unused passes, validates DAG acyclicity, generates minimal
    /// barriers, computes transient VRAM aliasing offsets, and calculates the async-overlapped critical path.
    pub fn compile(&self) -> Result<CompiledFrameGraph, &'static str> {
        let n = self.passes.len();
        if n == 0 {
            return Err("render graph has no passes");
        }

        // Build resource writer -> reader dependencies (preserving declaration order for WAW/WAR).
        let mut last_writer: Vec<Option<usize>> = vec![None; self.resources.len()];
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut indegree = vec![0usize; n];

        for (p_idx, pass) in self.passes.iter().enumerate() {
            for acc in &pass.accesses {
                let r = acc.resource.0 as usize;
                if r >= self.resources.len() {
                    return Err("pass references unknown ResourceId");
                }
                if let Some(writer) = last_writer[r] {
                    if writer != p_idx && !deps[p_idx].contains(&writer) {
                        deps[p_idx].push(writer);
                        adj[writer].push(p_idx);
                        indegree[p_idx] += 1;
                    }
                }
                if acc.is_write {
                    last_writer[r] = Some(p_idx);
                }
            }
        }

        // Mark live passes reachable backwards from passes with side effects (e.g., backbuffer present).
        let mut live = vec![false; n];
        let mut stack: Vec<usize> = self
            .passes
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.has_side_effects.then_some(i))
            .collect();
        while let Some(u) = stack.pop() {
            if live[u] {
                continue;
            }
            live[u] = true;
            for &pred in &deps[u] {
                if !live[pred] {
                    stack.push(pred);
                }
            }
        }

        // Kahn topological sort over live passes (deterministic tie-breaking by declaration index).
        let mut ready: Vec<usize> = (0..n)
            .filter(|&i| live[i] && indegree[i] == 0)
            .collect();
        let mut order = Vec::with_capacity(n);
        while !ready.is_empty() {
            ready.sort_unstable();
            let u = ready.remove(0);
            order.push(u);
            for &v in &adj[u] {
                if !live[v] {
                    continue;
                }
                indegree[v] -= 1;
                if indegree[v] == 0 {
                    ready.push(v);
                }
            }
        }

        let live_count = live.iter().filter(|&&b| b).count();
        if order.len() != live_count {
            return Err("render graph contains a dependency cycle");
        }

        // Synthesize minimal barriers & track lifetimes.
        let mut current_state = vec![ResourceState::Undefined; self.resources.len()];
        let mut first_use: Vec<Option<usize>> = vec![None; self.resources.len()];
        let mut last_use: Vec<Option<usize>> = vec![None; self.resources.len()];
        let mut compiled_passes = Vec::with_capacity(order.len());
        let mut finish_time = vec![0.0f32; n];
        let mut sum_budget = 0.0f32;

        for (exec_idx, &orig_idx) in order.iter().enumerate() {
            let pass = &self.passes[orig_idx];
            let mut barriers = Vec::new();
            for acc in &pass.accesses {
                let r = acc.resource.0 as usize;
                if first_use[r].is_none() {
                    first_use[r] = Some(exec_idx);
                }
                last_use[r] = Some(exec_idx);
                if current_state[r] != acc.state {
                    barriers.push(ResourceBarrier {
                        resource: acc.resource,
                        from: current_state[r],
                        to: acc.state,
                    });
                    current_state[r] = acc.state;
                }
            }

            // Critical-path model: Graphics queue serializes with previous Graphics pass + deps;
            // AsyncCompute overlaps with independent Graphics passes after its own deps finish.
            let mut start_ms = 0.0f32;
            for &pred in &deps[orig_idx] {
                start_ms = start_ms.max(finish_time[pred]);
            }
            if pass.queue == QueueClass::Graphics {
                for &prev_orig in &order[..exec_idx] {
                    if self.passes[prev_orig].queue == QueueClass::Graphics {
                        start_ms = start_ms.max(finish_time[prev_orig]);
                    }
                }
            }
            finish_time[orig_idx] = start_ms + pass.budget_ms;
            sum_budget += pass.budget_ms;

            compiled_passes.push(CompiledPass {
                pass_index: exec_idx,
                kind: pass.kind,
                name: pass.name,
                queue: pass.queue,
                budget_ms: pass.budget_ms,
                barriers_before: barriers,
                depends_on_passes: deps[orig_idx].clone(),
            });
        }

        // First-fit transient memory aliasing for non-external resources.
        let mut lifetimes = Vec::new();
        let mut unaliased_transient_bytes = 0usize;
        let mut placed: Vec<(usize, usize, usize, usize)> = Vec::new(); // (offset, size, first, last)
        let mut aliased_transient_bytes = 0usize;

        for (r_idx, res) in self.resources.iter().enumerate() {
            if res.external {
                continue;
            }
            let (Some(first), Some(last)) = (first_use[r_idx], last_use[r_idx]) else {
                continue;
            };
            unaliased_transient_bytes += res.byte_size;
            let aligned_size = (res.byte_size + 65_535) & !65_535; // 64 KB GPU page alignment

            // Find lowest offset that doesn't overlap any active live range.
            let mut candidate = 0usize;
            loop {
                let mut collision = None;
                for &(p_off, p_size, p_first, p_last) in &placed {
                    let time_overlap = first <= p_last && p_first <= last;
                    let mem_overlap = candidate < p_off + p_size && p_off < candidate + aligned_size;
                    if time_overlap && mem_overlap {
                        collision = Some(p_off + p_size);
                        break;
                    }
                }
                if let Some(next_off) = collision {
                    candidate = next_off;
                } else {
                    break;
                }
            }

            placed.push((candidate, aligned_size, first, last));
            aliased_transient_bytes = aliased_transient_bytes.max(candidate + aligned_size);
            lifetimes.push(ResourceLifetime {
                resource: res.id,
                first_pass: first,
                last_pass: last,
                byte_size: res.byte_size,
                aliased_offset: candidate,
            });
        }

        let critical_path_budget_ms = finish_time.into_iter().fold(0.0f32, f32::max);

        Ok(CompiledFrameGraph {
            passes: compiled_passes,
            lifetimes,
            unaliased_transient_bytes,
            aliased_transient_bytes,
            sum_pass_budget_ms: sum_budget,
            critical_path_budget_ms,
        })
    }
}

/// Strongly typed handles to the 9 resources of the canonical 6-pass ARK frame graph.
#[derive(Clone, Copy, Debug)]
pub struct ArkFrameResources {
    pub depth: ResourceId,
    pub hiz: ResourceId,
    pub shadow_atlas: ResourceId,
    pub hdr_color: ResourceId,
    pub motion_vectors: ResourceId,
    pub ddgi_probes: ResourceId,
    pub cloud_rt: ResourceId,
    pub slate_ui: ResourceId,
    pub backbuffer: ResourceId,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ark_6pass_graph_compiles_under_5ms_200fps_budget() {
        // DLSS Quality internal resolution (1280x720) -> 1920x1080 output + native Slate UI
        let (builder, _res) = FrameGraphBuilder::build_ark_6pass(1280, 720, 1920, 1080);
        let compiled = builder.compile().expect("6-pass graph must compile cleanly");

        assert_eq!(compiled.passes.len(), 6, "all 6 passes must remain live");
        assert_eq!(compiled.passes[0].kind, ArkPassKind::DepthPrepassAndHiZ);
        assert_eq!(
            compiled.passes.last().unwrap().kind,
            ArkPassKind::PostUpscaleAndSlateComposite
        );
        // With async-compute overlap (DDGI probes & Temporal Clouds), critical path <= 4.50 ms (< 5.0 ms / 200 FPS!)
        assert!(
            compiled.critical_path_budget_ms <= 4.50,
            "critical path {:.2} ms exceeds 4.50 ms RTX 3070 200 FPS target",
            compiled.critical_path_budget_ms
        );
        assert!(
            compiled.aliased_transient_bytes <= compiled.unaliased_transient_bytes + 65_536 * 4
        );
        // Every pass must have explicit barriers synthesized
        assert!(compiled.passes.iter().all(|p| !p.barriers_before.is_empty()));
    }

    #[test]
    fn dead_pass_culling_strips_unused_debug_pass() {
        let (mut builder, _res) = FrameGraphBuilder::build_ark_6pass(1280, 720, 1920, 1080);
        let unused_rt = builder.create_texture(
            "UnusedDebugHeatmap",
            640,
            360,
            1,
            ResourceFormat::Rgba8Unorm,
            false,
        );
        builder.add_pass(PassNode {
            kind: ArkPassKind::IndirectGiProbes,
            name: "DeadDebugPass",
            queue: QueueClass::AsyncCompute,
            budget_ms: 2.0,
            accesses: vec![ResourceAccess {
                resource: unused_rt,
                state: ResourceState::StorageWrite,
                is_write: true,
            }],
            has_side_effects: false,
        });

        let compiled = builder.compile().unwrap();
        assert_eq!(compiled.passes.len(), 6, "unused pass must be culled");
        assert!(compiled.passes.iter().all(|p| p.name != "DeadDebugPass"));
    }
}
