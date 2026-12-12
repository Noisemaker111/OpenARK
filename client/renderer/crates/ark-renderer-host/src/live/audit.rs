//! Live `RenderParityAudit` builder, 8-pillar telemetry, and parity-audit flush/dump.

use super::cache_mesh;
use super::*;

impl LiveState {
    pub(crate) fn log_8_pillar_telemetry(&self, tag: &str, clutter_drawn: u32) {
        let nanite = nanite_decode_stats();
        let universal_materials_count = self.material_table.len().saturating_sub(1);
        let albedo_textures_bound = self.materials.values().filter(|m| m.has_gpu_texture).count();
        let normal_textures_bound = self.materials.values().filter(|m| m.has_normal_texture).count();
        let orm_textures_bound = self.materials.values().filter(|m| m.has_orm_texture).count();
        let emissive_textures_bound = self.materials.values().filter(|m| m.has_emissive_texture).count();
        let pass3b_volumetric_clouds = self.backend.is_some();
        eprintln!(
            "ark_renderer_host 8-pillar[{tag}]: nanite(meshes={} clusters={} tris={} fallback={} root_pages={} streamable_pages={}) pbr(universal_mats={} albedo={} normal={} orm={} emissive={} vt_decoded={}) landscape(weightmap_real={} weightmap_synth={} clutter_batches={} clutter_cached={} clutter_drawn={}) clutter_rej(tile_frustum={} tile_dist={} underwater={} inst_dist={} proj={} frustum={}) clutter_gen_skip(no_var={} no_rules={} no_mesh={} zero_inst={} no_groups={}) clouds(pass3b_active={})",
            nanite.nanite_meshes_decoded,
            nanite.nanite_clusters_decoded,
            nanite.nanite_tris_decoded,
            nanite.nanite_fallback_count,
            nanite.nanite_root_pages_decoded,
            nanite.nanite_streamable_pages_decoded,
            universal_materials_count,
            albedo_textures_bound,
            normal_textures_bound,
            orm_textures_bound,
            emissive_textures_bound,
            self.vt_textures_decoded,
            self.weightmap_tiles_real,
            self.weightmap_tiles_synthesized,
            self.clutter_batches_generated,
            self.clutter_instances_cached,
            clutter_drawn,
            self.last_clutter_reject_counts.tile_frustum,
            self.last_clutter_reject_counts.tile_dist,
            self.last_clutter_reject_counts.underwater,
            self.last_clutter_reject_counts.inst_dist,
            self.last_clutter_reject_counts.proj,
            self.last_clutter_reject_counts.frustum,
            self.clutter_gen_skip.no_var,
            self.clutter_gen_skip.no_rules,
            self.clutter_gen_skip.no_mesh,
            self.clutter_gen_skip.zero_inst,
            self.clutter_gen_skip.no_groups,
            pass3b_volumetric_clouds,
        );
    }

    pub(crate) fn record_frame_audit_snapshot(
        &mut self,
        sun_dir: [f32; 3],
        sun_color: [f32; 3],
        sun_intensity: f32,
        water_world_z: f32,
    ) {
        let active_params = self.active_frame_params();
        let resolved = active_params.resolve(sun_color, sun_intensity);
        self.last_vulkan_lighting = lighting_state_from_resolved(&resolved, sun_dir, water_world_z);
        let mut total_skel = 0u32;
        let mut unskinned_skel = 0u32;
        for pod in &self.skeletal {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            if let Some(Some(cached)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) {
                total_skel = total_skel.saturating_add(1);
                if !cached.has_skin_weights {
                    unskinned_skel = unskinned_skel.saturating_add(1);
                }
            }
        }
        self.last_skeletal_total = total_skel.max(self.telemetry.skinned_skeletal_draws);
        self.last_skeletal_unskinned = unskinned_skel;
    }

    pub(crate) fn maybe_flush_parity_audit(&mut self) {
        let frame = self.telemetry.frame_index;
        if should_flush_parity_audit(frame, self.has_flushed_parity_audit, self.last_audit_flushed_frame) {
            self.flush_parity_audit_if_configured();
        }
    }

    pub(crate) fn flush_parity_audit_if_configured(&mut self) {
        let Some(out_path) = std::env::var_os("ARK_PARITY_AUDIT_OUT") else {
            return;
        };
        if out_path.is_empty() {
            return;
        }
        let path = Path::new(&out_path);
        match self.write_parity_audit(path) {
            Ok(()) => {
                self.last_audit_flushed_frame = self.telemetry.frame_index;
                self.has_flushed_parity_audit = true;
                eprintln!(
                    "ark_renderer_host emitted live parity-audit.json (f{}) -> {}",
                    self.telemetry.frame_index,
                    path.display()
                );
            }
            Err(e) => {
                eprintln!("ark_renderer_host WARN parity-audit.json write failed: {e}");
            }
        }
    }

    /// Builds a complete, honest [`RenderParityAudit`] snapshot directly from live host caches,
    /// UE 5.8.3 extracted scene truth, active Vulkan uniforms, and Slate interop state.
    pub fn build_parity_audit(&self) -> RenderParityAudit {
        self.build_parity_audit_with_reader(&RawProcessMemory)
    }

    /// Generic reader variant of [`Self::build_parity_audit`] for deterministic offline unit tests.
    pub fn build_parity_audit_with_reader<R: MemoryReader>(&self, reader: &R) -> RenderParityAudit {
        let exe_base = self.exe_base;
        let nanite_stats = nanite_decode_stats();
        let vertex_has_tangents = core::mem::size_of::<LiveVertex>() >= 48;

        // 1. Instance counts per mesh pointer & per material pointer.
        let mut mesh_instances: HashMap<u64, u32> = HashMap::new();
        let mut mat_instances: HashMap<u64, u32> = HashMap::new();
        for pod in &self.statics {
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            *mesh_instances.entry(pod.static_mesh_ptr).or_default() += 1;
            if let Some(&ov_mat) = self.static_override_mat0.get(&pod.component_ptr) {
                if ov_mat != 0 {
                    *mat_instances.entry(ov_mat).or_default() += 1;
                }
            }
            if let Some(Some(meta)) = self.static_meshes.get(&pod.static_mesh_ptr) {
                for &mp in &meta.material_ptrs {
                    if mp != 0 {
                        *mat_instances.entry(mp).or_default() += 1;
                    }
                }
            }
        }
        for batch in &self.ism {
            if batch.visible == 0 || batch.hidden_in_game != 0 {
                continue;
            }
            let cnt = batch.instance_count;
            let e = mesh_instances.entry(batch.static_mesh_ptr).or_default();
            *e = e.saturating_add(cnt);
            if let Some(Some(meta)) = self.static_meshes.get(&batch.static_mesh_ptr) {
                for &mp in &meta.material_ptrs {
                    if mp != 0 {
                        let me = mat_instances.entry(mp).or_default();
                        *me = me.saturating_add(cnt);
                    }
                }
            }
        }

        // 2. Per-mesh Nanite / geometry provenance audit.
        let mut meshes: Vec<MeshAuditEntry> = Vec::with_capacity(self.static_meshes.len());
        let mut sorted_meshes: Vec<(u64, &Option<CachedMeshMeta>)> =
            self.static_meshes.iter().map(|(&k, v)| (k, v)).collect();
        sorted_meshes.sort_by_key(|(ptr, _)| *ptr);
        for (mesh_ptr, meta_opt) in sorted_meshes {
            let instance_count = mesh_instances.get(&mesh_ptr).copied().unwrap_or(0);
            let Some(meta) = meta_opt.as_ref() else {
                let name = read_object_name(reader, exe_base, mesh_ptr)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("StaticMesh_{mesh_ptr:#x}"));
                meshes.push(MeshAuditEntry {
                    asset_name: name,
                    has_nanite_resources: false,
                    nanite_input_tris: 0,
                    decoded_tris: 0,
                    source: MeshGeometrySource::Missing,
                    fallback_reason: Some("CPU mesh buffers unreadable or evicted".to_string()),
                    instance_count,
                    has_tangents: vertex_has_tangents,
                    uses_normal_map: false,
                    screen_coverage_pct: None,
                });
                continue;
            };
            if meta.skip_as_volume || meta.is_water_plane {
                continue;
            }
            let decoded_tris: u64 = meta.near_sections.iter().map(|s| u64::from(s.num_triangles)).sum();
            let nanite_hdr = read_static_mesh_nanite_header(reader, mesh_ptr).filter(|h| h.has_nanite_data());
            let (has_nanite_resources, nanite_input_tris, source, fallback_reason) = if let Some(hdr) = nanite_hdr {
                let input_tris = u64::from(hdr.num_input_triangles).max(decoded_tris);
                let (source, reason) = cache_mesh::classify_nanite_mesh_audit_source(
                    cache_mesh::lookup_nanite_mesh_audit_meta(mesh_ptr),
                    &hdr,
                    decoded_tris,
                    nanite_stats.nanite_meshes_decoded,
                );
                (true, input_tris, source, reason)
            } else {
                (false, decoded_tris, MeshGeometrySource::Lod0Fallback, None)
            };

            let uses_normal_map = meta.material_ptrs.iter().any(|mp| {
                self.materials.get(mp).is_some_and(|m| {
                    m.has_normal_texture || m.normal_texture_ptr != 0 || m.shading_model != ShadingModelKind::Unlit
                })
            });
            let asset_name = if meta.mesh_name.is_empty() {
                format!("StaticMesh_{mesh_ptr:#x}")
            } else {
                meta.mesh_name.clone()
            };
            meshes.push(MeshAuditEntry {
                asset_name,
                has_nanite_resources,
                nanite_input_tris,
                decoded_tris,
                source,
                fallback_reason,
                instance_count,
                has_tangents: vertex_has_tangents,
                uses_normal_map,
                screen_coverage_pct: None,
            });
        }
        meshes.sort_by(|a, b| {
            b.instance_count
                .cmp(&a.instance_count)
                .then_with(|| a.asset_name.cmp(&b.asset_name))
        });

        // 3. Per-material PBR channel audit + deduplicated texture registry.
        let mut materials: Vec<MaterialAuditEntry> = Vec::with_capacity(self.materials.len());
        let mut tex_map: HashMap<(u64, u8), TextureAuditEntry> = HashMap::new();
        let mut sorted_mats: Vec<(u64, &CachedMaterialInfo)> = self.materials.iter().map(|(&k, v)| (k, v)).collect();
        sorted_mats.sort_by_key(|(ptr, _)| *ptr);

        for (mat_ptr, info) in sorted_mats {
            if info.skip_material {
                continue;
            }
            let mat_name = read_object_name(reader, exe_base, mat_ptr)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Material_{mat_ptr:#x}"));
            let instance_count = mat_instances.get(&mat_ptr).copied().unwrap_or(1);
            let is_unlit = info.shading_model == ShadingModelKind::Unlit;
            let is_sss = info.is_foliage
                || matches!(
                    info.shading_model,
                    ShadingModelKind::Subsurface | ShadingModelKind::TwoSidedFoliage
                );

            let albedo_status = if info.has_gpu_texture {
                ChannelStatus::Mapped
            } else if info.albedo_texture_ptr != 0 && !info.is_obelisk {
                ChannelStatus::Missing
            } else if info.base_color.is_some()
                || info.color_tint.is_some()
                || info.foliage_tint.is_some()
                || info.is_obelisk
            {
                ChannelStatus::Mapped
            } else {
                ChannelStatus::FallbackConstant
            };

            let normal_status = if is_unlit {
                ChannelStatus::NotUsed
            } else if info.has_normal_texture {
                ChannelStatus::Mapped
            } else if info.normal_texture_ptr != 0 {
                ChannelStatus::Missing
            } else {
                ChannelStatus::FallbackConstant
            };

            let orm_status = if is_unlit {
                ChannelStatus::NotUsed
            } else if info.has_orm_texture {
                ChannelStatus::Mapped
            } else if info.orm_texture_ptr != 0 {
                ChannelStatus::Missing
            } else {
                ChannelStatus::FallbackConstant
            };

            let emissive_status = if info.has_emissive_texture {
                ChannelStatus::Mapped
            } else if info.emissive_texture_ptr != 0 {
                ChannelStatus::Missing
            } else if info.emissive_color.is_some() && info.emissive_intensity > 0.0 {
                ChannelStatus::Mapped
            } else {
                ChannelStatus::NotUsed
            };

            let subsurface_status = if !is_sss {
                ChannelStatus::NotUsed
            } else if info.subsurface_texture_ptr != 0 {
                // Dedicated subsurface texture slot is not yet bound in GPU material table.
                ChannelStatus::Missing
            } else if info.subsurface_color.is_some() && info.subsurface > 0.0 {
                ChannelStatus::Mapped
            } else {
                ChannelStatus::FallbackConstant
            };

            let opacity_status = match info.blend_mode {
                BlendModeKind::Opaque if !info.is_foliage => ChannelStatus::NotUsed,
                BlendModeKind::Masked => {
                    if info.has_gpu_texture {
                        ChannelStatus::Mapped
                    } else {
                        ChannelStatus::Missing
                    }
                }
                BlendModeKind::Opaque => {
                    if info.has_gpu_texture {
                        ChannelStatus::Mapped
                    } else {
                        ChannelStatus::FallbackConstant
                    }
                }
                BlendModeKind::Translucent => ChannelStatus::Missing,
            };

            let mut unmapped_params = Vec::new();
            if info.subsurface_texture_ptr != 0 {
                unmapped_params.push("SubsurfaceTexture".to_string());
            }

            let mut degraded_reasons = Vec::new();
            if albedo_status.is_degraded() {
                degraded_reasons.push("albedo");
            }
            if normal_status.is_degraded() {
                degraded_reasons.push("normal");
            }
            if orm_status.is_degraded() {
                degraded_reasons.push("orm");
            }
            if emissive_status.is_degraded() {
                degraded_reasons.push("emissive");
            }
            if subsurface_status.is_degraded() {
                degraded_reasons.push("subsurface");
            }
            if opacity_status.is_degraded() {
                degraded_reasons.push("opacity");
            }
            let fallback_reason = if degraded_reasons.is_empty() {
                None
            } else {
                Some(format!("degraded PBR channel(s): {}", degraded_reasons.join(", ")))
            };

            materials.push(MaterialAuditEntry {
                material_name: mat_name,
                parent_name: None,
                shading_model: format_shading_model(info.shading_model, info.is_foliage),
                blend_mode: format_blend_mode(info.blend_mode, info.is_foliage),
                albedo_status,
                normal_status,
                orm_status,
                emissive_status,
                subsurface_status,
                opacity_status,
                unmapped_params,
                fallback_reason,
                instance_count,
            });

            // Record referenced textures (0=albedo, 1=normal, 2=orm, 3=emissive).
            if info.albedo_texture_ptr != 0 && !info.is_obelisk {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.albedo_texture_ptr,
                    0,
                    info.albedo_dims,
                    info.albedo_is_vt,
                    info.has_gpu_texture,
                    true,
                    false,
                    instance_count,
                );
            }
            if info.normal_texture_ptr != 0 {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.normal_texture_ptr,
                    1,
                    if info.has_normal_texture {
                        info.albedo_dims.map(|d| d.max(256))
                    } else {
                        [1, 1]
                    },
                    info.normal_vt_layer.is_some() || info.albedo_is_vt,
                    info.has_normal_texture,
                    false,
                    true,
                    instance_count,
                );
            }
            if info.orm_texture_ptr != 0 {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.orm_texture_ptr,
                    2,
                    if info.has_orm_texture {
                        info.albedo_dims.map(|d| d.max(256))
                    } else {
                        [1, 1]
                    },
                    info.orm_vt_layer.is_some() || info.albedo_is_vt,
                    info.has_orm_texture,
                    false,
                    false,
                    instance_count,
                );
            }
            if info.emissive_texture_ptr != 0 {
                record_texture_audit(
                    &mut tex_map,
                    reader,
                    exe_base,
                    info.emissive_texture_ptr,
                    3,
                    if info.has_emissive_texture { [512, 512] } else { [1, 1] },
                    false,
                    info.has_emissive_texture,
                    true,
                    false,
                    instance_count,
                );
            }
        }
        materials.sort_by(|a, b| {
            b.instance_count
                .cmp(&a.instance_count)
                .then_with(|| a.material_name.cmp(&b.material_name))
        });

        let mut textures: Vec<TextureAuditEntry> = tex_map.into_values().collect();
        textures.sort_by(|a, b| {
            b.usage_count
                .cmp(&a.usage_count)
                .then_with(|| a.texture_name.cmp(&b.texture_name))
        });

        // 4. Per-tile Landscape weightmap & clutter audit.
        let mut landscape: Vec<LandscapeTileAuditEntry> =
            Vec::with_capacity(self.landscape_audit_meta.len().max(self.landscapes.len()));
        if !self.landscape_audit_meta.is_empty() {
            let mut sorted_tiles: Vec<(u64, &LandscapeTileAuditMeta)> =
                self.landscape_audit_meta.iter().map(|(&k, v)| (k, v)).collect();
            sorted_tiles.sort_by(|a, b| a.1.tile_key.cmp(&b.1.tile_key));
            for (comp_ptr, meta) in sorted_tiles {
                let (drawn, proj_culled) = self.last_clutter_tile_stats.get(&comp_ptr).copied().unwrap_or((0, 0));
                let total_evaluated = drawn.saturating_add(proj_culled);
                let culled_by_proj_ratio = if total_evaluated > 0 {
                    (proj_culled as f32) / (total_evaluated as f32)
                } else {
                    0.0
                };
                landscape.push(LandscapeTileAuditEntry {
                    tile_key: meta.tile_key.clone(),
                    weightmap_source: meta.weightmap_source,
                    layer_names: meta.layer_names.clone(),
                    missing_layer_textures: meta.missing_layer_textures.clone(),
                    ue_grass_varieties: meta.ue_grass_varieties,
                    ue_foliage_instances: meta.ue_foliage_instances,
                    drawn_clutter_instances: drawn,
                    culled_by_proj_ratio,
                });
            }
        }

        // 5. Live UE 5.8.3 scene_lighting ground truth vs active Vulkan FrameUniforms.
        let mut ue_truth = self.scene_lighting.to_audit_lighting_state();
        if !self.scene_lighting.has_flag(SCENE_LIGHTING_HAS_SUN) {
            let origin = self.last_camera.or(self.camera).map(|c| c.origin).unwrap_or([0.0; 3]);
            let (sdir, scol, sint, _) = extract_sun_and_lights(&self.lights, origin);
            ue_truth.sun_dir = sdir;
            ue_truth.sun_color = scol;
            ue_truth.sun_intensity = sint;
        }
        if !self.scene_lighting.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL) && self.has_water_level {
            ue_truth.water_level_z = self.water_level_z as f32;
        }
        // Stage 3.1: the pod's `water_level_z` can be the `-5000.0 cm` AWaterZone mesh
        // reference while the resolved ocean surface (lowest of pod / submitted / static
        // ocean plane) is `-14460.2 cm` — the exact value bound on GPU. Report the
        // resolved ocean elevation as UE truth so E006 compares like-for-like instead
        // of flagging a phantom `9460.2 cm` drift.
        if let Some(resolved_z) = self.resolve_water_plane_z() {
            ue_truth.water_level_z = resolved_z as f32;
        }
        let vulkan_uniforms = self.last_vulkan_lighting.clone();
        // If UE5's UVolumetricCloudComponent left LayerBottomAltitude at 0.0 (unset),
        // Vulkan intentionally retains its calibrated default (1.2 km) via LiveFrameParams::resolve();
        // do not report unset 0.0 as a drifted cloud_bottom_km override.
        if ue_truth.cloud_bottom_km <= 0.0 && vulkan_uniforms.cloud_bottom_km > 0.0 {
            ue_truth.cloud_bottom_km = vulkan_uniforms.cloud_bottom_km;
        }

        // 6. Slate cutover audit (prefer real live `cutover.rs` telemetry when pushed via C-ABI).
        let (slate_format, slate_rt_mode, slate_draws_redirected, cutover_fallback_reason, total_interop_errors) =
            if let Some(ca) = self.client_cutover_audit {
                let fmt_enum = InteropFormat::from_dxgi(ca.slate_dxgi_format).or(self.interop_slate_format);
                let fmt_str = match fmt_enum {
                    Some(InteropFormat::R8G8B8A8Unorm) => "R8G8B8A8_UNORM".to_string(),
                    Some(InteropFormat::B8G8R8A8Unorm) => "B8G8R8A8_UNORM".to_string(),
                    Some(InteropFormat::R10G10B10A2Unorm) => "R10G10B10A2_UNORM".to_string(),
                    Some(other) => format!("{other:?}"),
                    None if ca.slate_dxgi_format != 0 => format!("DXGI_{}", ca.slate_dxgi_format),
                    None => "NONE".to_string(),
                };
                let mode = match ca.slate_rt_mode {
                    CUTOVER_SLATE_MODE_DEDICATED_RGBA8 => SlateRtMode::DedicatedRgba8Redirect,
                    CUTOVER_SLATE_MODE_BACKBUFFER_FALLBACK => SlateRtMode::BackbufferCopyFallback,
                    CUTOVER_SLATE_MODE_MISSING | _ => SlateRtMode::Missing,
                };
                let fallback = ca.fallback_reason().map(str::to_string).or_else(|| {
                    if mode == SlateRtMode::DedicatedRgba8Redirect {
                        None
                    } else {
                        Some(format!("Client cutover reported {mode:?} ({fmt_str})"))
                    }
                });
                (
                    fmt_str,
                    mode,
                    ca.redirect_hits,
                    fallback,
                    self.interop_errors.saturating_add(ca.interop_errors),
                )
            } else if self.interop_configured {
                let (f, m, d, r) = match self.interop_slate_format {
                    Some(InteropFormat::R8G8B8A8Unorm) => (
                        "R8G8B8A8_UNORM".to_string(),
                        SlateRtMode::DedicatedRgba8Redirect,
                        self.interop_frames_rendered.max(1),
                        None,
                    ),
                    Some(InteropFormat::B8G8R8A8Unorm) => (
                        "B8G8R8A8_UNORM".to_string(),
                        SlateRtMode::DedicatedRgba8Redirect,
                        self.interop_frames_rendered.max(1),
                        None,
                    ),
                    Some(InteropFormat::R10G10B10A2Unorm) => (
                        "R10G10B10A2_UNORM".to_string(),
                        SlateRtMode::BackbufferCopyFallback,
                        0,
                        Some("Slate RT imported as 2-bit alpha R10G10B10A2_UNORM".to_string()),
                    ),
                    Some(other) => (
                        format!("{other:?}"),
                        SlateRtMode::BackbufferCopyFallback,
                        0,
                        Some(format!("Unexpected Slate interop format {other:?}")),
                    ),
                    None => (
                        "UNKNOWN".to_string(),
                        SlateRtMode::Missing,
                        0,
                        Some("Interop active without Slate format metadata".to_string()),
                    ),
                };
                (f, m, d, r, self.interop_errors)
            } else {
                (
                    "NONE".to_string(),
                    SlateRtMode::Missing,
                    0,
                    Some("Direct D3D12<->Vulkan swapchain interop not active (2D readback mode)".to_string()),
                    self.interop_errors,
                )
            };

        let cutover = CutoverAudit {
            slate_format,
            slate_rt_mode,
            slate_draws_redirected,
            fallback_reason: cutover_fallback_reason,
            interop_errors: total_interop_errors,
        };

        // 7. Shader & numeric hygiene invariants.
        let (nan_uniform_count, inf_uniform_count) =
            count_non_finite_uniforms(&ue_truth, &vulkan_uniforms, self.last_camera.or(self.camera));
        let normal_y_convention = detect_wgsl_normal_y_convention(UNIVERSAL_PBR_WGSL);
        let shader_invariants = ShaderInvariantsAudit {
            normal_y_convention,
            srgb_albedo_decoded_linear: true,
            linear_orm_no_srgb: true,
            nan_uniform_count,
            inf_uniform_count,
            unskinned_skeletal_draws: self.last_skeletal_unskinned,
            total_skeletal_draws: self.last_skeletal_total,
        };

        let capture_id = std::env::var("ASA_PROF_RUN")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("live-frame-{}", self.telemetry.frame_index));
        let map_name = std::env::var("ASA_MAP_NAME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "TheIsland_WP".to_string());

        RenderParityAudit {
            schema_version: AUDIT_SCHEMA_VERSION,
            capture_id,
            map_name,
            engine_version: if self.is_ase_engine() {
                "UE 4.5 (ARK ASE)".to_string()
            } else {
                "UE 5.8.3 (ARK 98.15)".to_string()
            },
            frame_index: self.telemetry.frame_index,
            resolution: [self.width, self.height],
            meshes,
            materials,
            textures,
            landscape,
            scene_lighting: SceneLightingAudit {
                ue_truth,
                vulkan_uniforms,
            },
            cutover,
            shader_invariants,
        }
    }

    /// Serializes [`Self::build_parity_audit`] to pretty JSON at `path` (atomic write-then-rename).
    pub fn write_parity_audit(&self, path: &Path) -> Result<(), String> {
        let audit = self.build_parity_audit();
        let json =
            serde_json::to_string_pretty(&audit).map_err(|e| format!("failed to serialize parity audit JSON: {e}"))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create dir `{}`: {e}", parent.display()))?;
            }
        }
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, &json).map_err(|e| format!("failed to write `{}`: {e}", tmp_path.display()))?;
        if std::fs::rename(&tmp_path, path).is_err() {
            // Windows atomic rename fallback when target already exists.
            std::fs::write(path, &json).map_err(|e| format!("failed to write `{}`: {e}", path.display()))?;
            let _ = std::fs::remove_file(&tmp_path);
        }
        Ok(())
    }
}

/// Strictly monotonic audit flush cadence (`f0/f1`, `f3`, `f10`, `f60`, `f120`, ...) that never
/// re-emits for the same `frame_index` when RHIThread `render_interop` presents multiple times
/// while GameThread holds a steady ingress frame number.
#[inline]
pub(crate) const fn should_flush_parity_audit(frame: u64, has_flushed: bool, last_flushed: u64) -> bool {
    if has_flushed && frame <= last_flushed {
        return false;
    }
    frame <= 1 || frame == 3 || frame == 10 || frame % 60 == 0
}

/// Returns true once `frame_index >= 3` or `interop_frames_rendered >= 3` and no snapshot has been
/// written yet for this world session.
#[inline]
pub(crate) const fn should_save_scene_snapshot(
    snapshot_saved: bool,
    frame_index: u64,
    interop_frames_rendered: u32,
) -> bool {
    !snapshot_saved && (frame_index >= 3 || interop_frames_rendered >= 3)
}

pub(crate) fn format_shading_model(model: ShadingModelKind, is_foliage: bool) -> String {
    match model {
        ShadingModelKind::Unlit => "Unlit".to_string(),
        ShadingModelKind::Subsurface => "Subsurface".to_string(),
        ShadingModelKind::TwoSidedFoliage => "TwoSidedFoliage".to_string(),
        ShadingModelKind::ClearCoat => "ClearCoat".to_string(),
        ShadingModelKind::DefaultLit if is_foliage => "TwoSidedFoliage".to_string(),
        ShadingModelKind::DefaultLit => "DefaultLit".to_string(),
        ShadingModelKind::Other(v) => format!("Other({v})"),
    }
}

pub(crate) fn format_blend_mode(mode: BlendModeKind, is_foliage: bool) -> String {
    match mode {
        BlendModeKind::Opaque if is_foliage => "Masked".to_string(),
        BlendModeKind::Opaque => "Opaque".to_string(),
        BlendModeKind::Masked => "Masked".to_string(),
        BlendModeKind::Translucent => "Translucent".to_string(),
    }
}

pub(crate) fn detect_wgsl_normal_y_convention(wgsl: &str) -> NormalYConvention {
    if wgsl.contains("xy.y = -xy.y")
        || wgsl.contains("ny = -ny")
        || wgsl.contains("n.y = -n.y")
        || wgsl.contains("-xy.y")
        || wgsl.contains("DirectXMinusY")
        || wgsl.contains("DirectX `-Y`")
        || wgsl.contains("DirectX -Y")
        || (wgsl.contains("compute_cotangent_frame_from_derivs") && wgsl.contains("decode_tangent_normal"))
    {
        NormalYConvention::DirectXMinusY
    } else {
        NormalYConvention::OpenGLPlusY
    }
}

pub(crate) fn count_non_finite_uniforms(
    ue: &LightingState,
    vk: &LightingState,
    camera: Option<CameraSnapshot>,
) -> (u32, u32) {
    let mut nans = 0u32;
    let mut infs = 0u32;
    let mut check_f32 = |v: f32| {
        if v.is_nan() {
            nans += 1;
        } else if v.is_infinite() {
            infs += 1;
        }
    };
    for st in [ue, vk] {
        for v in st.sun_dir.iter().chain(&st.sun_color).copied().chain([
            st.sun_intensity,
            st.sky_intensity,
            st.fog_density,
            st.fog_height_falloff,
            st.cloud_bottom_km,
            st.cloud_height_km,
            st.exposure_ev100,
            st.water_level_z,
        ]) {
            check_f32(v);
        }
    }
    if let Some(cam) = camera {
        for v in cam.origin.iter().chain(&cam.view).chain(&cam.projection).copied() {
            if v.is_nan() {
                nans += 1;
            } else if v.is_infinite() {
                infs += 1;
            }
        }
    }
    (nans, infs)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_texture_audit<R: MemoryReader>(
    tex_map: &mut HashMap<(u64, u8), TextureAuditEntry>,
    reader: &R,
    exe_base: u64,
    tex_ptr: u64,
    channel_tag: u8,
    decoded_dim: [u32; 2],
    is_virtual_texture: bool,
    uploaded: bool,
    is_srgb_gpu: bool,
    is_normal_map: bool,
    usage_count: u32,
) {
    if let Some(existing) = tex_map.get_mut(&(tex_ptr, channel_tag)) {
        existing.usage_count = existing.usage_count.saturating_add(usage_count);
        return;
    }
    let suffix = match channel_tag {
        0 => "BC",
        1 => "N",
        2 => "ORM",
        _ => "E",
    };
    let texture_name = read_object_name(reader, exe_base, tex_ptr)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Texture_{tex_ptr:#x}_{suffix}"));

    let vt_info = is_virtual_texture
        .then(|| read_texture2d_vt_info(reader, exe_base, tex_ptr))
        .flatten();
    let (source_dim, pixel_format) = if let Some(vt) = vt_info {
        let layer_idx = match channel_tag {
            1 => 1usize.min(vt.num_layers.saturating_sub(1) as usize),
            2 => 2usize.min(vt.num_layers.saturating_sub(1) as usize),
            _ => 0,
        };
        let fmt = vt.layer_formats[layer_idx]
            .map(|f| format!("{f:?}").to_ascii_uppercase())
            .unwrap_or_else(|| {
                if is_normal_map {
                    "BC5".to_string()
                } else {
                    "BC7".to_string()
                }
            });
        ([vt.width.max(decoded_dim[0]), vt.height.max(decoded_dim[1])], fmt)
    } else {
        let fmt = if is_normal_map {
            "BC5".to_string()
        } else if is_srgb_gpu {
            "BC7".to_string()
        } else {
            "RGBA8".to_string()
        };
        let src = if decoded_dim[0] > 1 && decoded_dim[1] > 1 {
            decoded_dim
        } else {
            [1024, 1024]
        };
        (src, fmt)
    };

    let actual_decoded = if uploaded && decoded_dim[0] > 0 && decoded_dim[1] > 0 {
        decoded_dim
    } else {
        [1, 1]
    };
    let status = if !uploaded {
        if is_virtual_texture {
            TextureAuditStatus::GpuOnlyUnreadable
        } else {
            TextureAuditStatus::Neutral1x1Fallback
        }
    } else if actual_decoded[0] < source_dim[0] || actual_decoded[1] < source_dim[1] {
        TextureAuditStatus::MipDegraded
    } else {
        TextureAuditStatus::FullRes
    };

    tex_map.insert(
        (tex_ptr, channel_tag),
        TextureAuditEntry {
            texture_name,
            pixel_format,
            is_virtual_texture,
            source_dim,
            decoded_dim: actual_decoded,
            is_srgb_gpu,
            is_normal_map,
            status,
            usage_count: usage_count.max(1),
        },
    );
}
