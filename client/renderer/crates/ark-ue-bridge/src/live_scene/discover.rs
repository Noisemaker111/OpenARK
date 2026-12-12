//! Incremental level/actor/component discovery and dirty-component refresh.

use std::time::{Duration, Instant};

use super::camera::read_camera;
use super::*;
use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::host_abi::{CameraSnapshot, LiveWorldSubmission, HOST_ABI_VERSION};
use crate::{LandscapeTilePod, MemoryReader, SceneExtractor, SliceMemory, WorldSnapshotHeader, CLIENT_98_15_LAYOUT};
use ark_render_lint::ue5_scene_truth::{directional_light, water};

impl LiveSceneScratch {
    fn add_pointers(reader: &impl MemoryReader, array: TArrayHeader, out: &mut Vec<u64>) {
        let mut part = [0; 512];
        for start in (0..array.num as usize).step_by(part.len() / 8) {
            let bytes = ((array.num as usize - start) * 8).min(part.len());
            let Some(address) = array.data.checked_add((start * 8) as u64) else {
                break;
            };
            if !reader.read_bytes(address, &mut part[..bytes]) {
                break;
            }
            out.extend(
                part[..bytes]
                    .chunks_exact(8)
                    .map(|p| u64::from_le_bytes(p.try_into().unwrap()))
                    .filter(|p| *p != 0),
            );
        }
    }

    pub(super) fn collect_component(
        level: &mut CachedLevel,
        kinds: &mut HashMap<u64, Option<ComponentKind>>,
        reader: &impl MemoryReader,
        classes: &ComponentClasses,
        component: u64,
    ) {
        if !level.seen.insert(component) {
            return;
        }
        let layout = CLIENT_98_15_LAYOUT;
        let mut prefix = [0; CLIENT_98_15_LAYOUT.scene_attach_children + 16];
        if !reader.read_bytes(component, &mut prefix) {
            return;
        }
        let fields = SliceMemory::new(component, &prefix);
        let Some(class) = fields.read_u64(component + CLASS_PRIVATE) else {
            return;
        };
        let Some(kind) = *kinds.entry(class).or_insert_with(|| classes.classify(reader, class)) else {
            return;
        };
        if let Some(children) = fields.read_tarray_header(component + layout.scene_attach_children as u64) {
            Self::add_pointers(reader, children, &mut level.pending);
        }
        Self::read_component(reader, component, kind, &mut level.components, None);
    }

    fn read_component(
        reader: &impl MemoryReader,
        component: u64,
        kind: ComponentKind,
        components: &mut Components,
        slot: Option<ComponentSlot>,
    ) {
        let layout = CLIENT_98_15_LAYOUT;
        let end = match kind {
            ComponentKind::Scene => return,
            ComponentKind::SkyLight => {
                if slot.is_none() && !components.sky_light_ptrs.contains(&component) {
                    components.sky_light_ptrs.push(component);
                }
                return;
            }
            ComponentKind::SkyAtmosphere => {
                if slot.is_none() && !components.sky_atmosphere_ptrs.contains(&component) {
                    components.sky_atmosphere_ptrs.push(component);
                }
                return;
            }
            ComponentKind::VolumetricCloud => {
                if slot.is_none() && !components.volumetric_cloud_ptrs.contains(&component) {
                    components.volumetric_cloud_ptrs.push(component);
                }
                return;
            }
            ComponentKind::ExponentialHeightFog => {
                if slot.is_none() && !components.height_fog_ptrs.contains(&component) {
                    components.height_fog_ptrs.push(component);
                }
                return;
            }
            ComponentKind::Static => layout.static_mesh_asset + 8,
            ComponentKind::Ism => layout.ism_per_instance_custom_data + 16,
            ComponentKind::Skeletal => layout.skel_global_anim_rate_scale + 4,
            ComponentKind::Light => (layout.local_light_attenuation_radius + 4)
                .max(layout.light_temperature + 4)
                .max(layout.light_b_use_temperature.byte_offset + 1),
            ComponentKind::DirectionalLight => directional_light::CLASS_SIZE,
            ComponentKind::Landscape => layout.landscape_comp_heightmap_texture + 8,
            ComponentKind::LandscapeCollision => 0x770, // HeightfieldRef at +0x768 (0x049CAE9F)
            ComponentKind::WaterMesh | ComponentKind::WaterBodyOcean | ComponentKind::WaterBody => {
                (water::FAR_DISTANCE_MESH_HEIGHT_WITHOUT_OCEAN + 8).max(layout.water_mesh_far_height + 8)
            }
        };
        let begin = layout.scene_b_visible.byte_offset & !7;
        let mut component_fields = [0; 0xC80];
        let bytes = &mut component_fields[..end - begin];
        let address = component + begin as u64;
        // One guarded read covers an object's requested fields. The original scalar
        // readers decode the local bytes, keeping their TArray and bone-buffer checks.
        let available = reader.read_bytes(address, bytes);
        let fields = SliceMemory::new(address, bytes);
        let ex = SceneExtractor::client_98_15(&fields);
        macro_rules! update {
            ($kind:ident, $list:ident, $pod:expr $(,)?) => {
                match (slot, available.then(|| $pod).flatten()) {
                    (Some(ComponentSlot::$kind(index)), Some(pod)) => components.$list[index] = pod,
                    (Some(ComponentSlot::$kind(index)), None) => components.$list[index].visible = 0,
                    (None, Some(pod)) => components.$list.push(pod),
                    _ => {}
                }
            };
        }
        match kind {
            ComponentKind::Scene
            | ComponentKind::SkyLight
            | ComponentKind::SkyAtmosphere
            | ComponentKind::VolumetricCloud
            | ComponentKind::ExponentialHeightFog => {}
            ComponentKind::Static => update!(
                Static,
                statics,
                ex.read_static_mesh_component(component)
                    .filter(|p| is_valid_user_range(p.static_mesh_ptr, 8)),
            ),
            ComponentKind::Ism => update!(
                Ism,
                ism,
                ex.read_ism_component(component).filter(|p| {
                    is_valid_user_range(p.static_mesh_ptr, 8)
                        && p.instance_count != 0
                        && is_valid_user_range(
                            p.instance_data_ptr,
                            p.instance_count as usize * layout.ism_instance_stride,
                        )
                }),
            ),
            ComponentKind::Skeletal => update!(
                Skeletal,
                skeletal,
                ex.read_skeletal_mesh_component(component)
                    .filter(|p| is_valid_user_range(p.skinned_asset_ptr, 8)),
            ),
            ComponentKind::Light | ComponentKind::DirectionalLight => {
                let is_dir = kind == ComponentKind::DirectionalLight;
                if is_dir && slot.is_none() && !components.dir_light_ptrs.contains(&component) {
                    components.dir_light_ptrs.push(component);
                }
                let pod = available
                    .then(|| {
                        let mut p = ex.read_light_component(component)?;
                        if is_dir {
                            p.attenuation_radius = 0.0;
                            p._pad = 1; // Explicit directional light marker.
                                        // Use client-verified +0x0498 (server +0x0478 is CascadeDistributionExponent!).
                            if let Some(angle) = fields
                                .read_f32(component + directional_light::LIGHT_SOURCE_ANGLE as u64)
                                .filter(|v| v.is_finite() && *v >= 0.0)
                            {
                                p.light_source_angle = angle;
                            }
                        }
                        Some(p)
                    })
                    .flatten();
                match (slot, pod) {
                    (Some(ComponentSlot::Light(index, _)), Some(p)) => components.lights[index] = p,
                    (Some(ComponentSlot::Light(index, _)), None) => components.lights[index].visible = 0,
                    (None, Some(p)) => components.lights.push(p),
                    _ => {}
                }
            }
            ComponentKind::Landscape => {
                // Skip ULandscapeComponent when ULandscapeHeightfieldCollisionComponent provides
                // the 100% CPU-resident Chaos FHeightField (HeightmapTexture CPU bulk data is
                // discarded after UE5 GPU upload on cooked builds).
                let pod = available
                    .then(|| {
                        let visible = fields
                            .read_bool_bitfield(component, layout.scene_b_visible)
                            .unwrap_or(true);
                        let hidden = fields
                            .read_bool_bitfield(component, layout.scene_b_hidden_in_game)
                            .unwrap_or(false);
                        if !visible || hidden {
                            return None;
                        }
                        ex.read_landscape_component(component).filter(|p| {
                            p.component_size_quads > 0
                                && p.component_size_quads <= 512
                                && p.num_subsections > 0
                                && p.num_subsections <= 4
                                && is_valid_user_range(p.heightmap_texture_ptr, 0x168)
                        })
                    })
                    .flatten();
                match (slot, pod) {
                    (Some(ComponentSlot::Landscape(index, false)), Some(p)) => components.landscapes[index] = p,
                    (Some(ComponentSlot::Landscape(index, false)), None) => {
                        components.landscapes[index].heightmap_texture_ptr = 0
                    }
                    (None, Some(p)) => components.landscapes.push(p),
                    _ => {}
                }
            }
            ComponentKind::LandscapeCollision => {
                // ULandscapeHeightfieldCollisionComponent::HeightfieldRef at +0x768 (verified at
                // 0x049CAE9F & 0x049CB3AB in ArkAscended.exe). Chaos::FHeightField stays 100%
                // CPU-resident in RAM for physics queries even when HeightmapTexture drops CPU mips.
                // Verified in sdk-client.json: ComponentLayerInfos is +0x6B0 (TArray, 16 B),
                // SectionBaseX = +0x6C0, SectionBaseY = +0x6C4, CollisionSizeQuads = +0x6C8.
                const COLLISION_HEIGHTFIELD_REF: u64 = 0x768;
                const COLLISION_SECTION_BASE_X: u64 = 0x6C0;
                const COLLISION_SECTION_BASE_Y: u64 = 0x6C4;
                const COLLISION_SIZE_QUADS: u64 = 0x6C8;
                let pod = available
                    .then(|| {
                        let hf_ref = fields.read_u64(component + COLLISION_HEIGHTFIELD_REF)?;
                        if !is_valid_user_range(hf_ref, 0x40) {
                            return None;
                        }
                        let transform = ex.read_ftransform(component + layout.scene_component_to_world as u64)?;
                        let section_base_x = fields.read_i32(component + COLLISION_SECTION_BASE_X).unwrap_or(0);
                        let section_base_y = fields.read_i32(component + COLLISION_SECTION_BASE_Y).unwrap_or(0);
                        let size_quads = fields.read_i32(component + COLLISION_SIZE_QUADS).unwrap_or(255);
                        Some(LandscapeTilePod {
                            component_ptr: component,
                            heightmap_texture_ptr: hf_ref,
                            transform,
                            section_base_x,
                            section_base_y,
                            component_size_quads: size_quads,
                            subsection_size_quads: size_quads,
                            num_subsections: 1,
                            _pad0: 1, // Marks Chaos FHeightFieldRef mode
                            heightmap_scale_bias: [0.0; 4],
                            weightmap_scale_bias: [0.0; 4],
                        })
                    })
                    .flatten();
                match (slot, pod) {
                    (Some(ComponentSlot::Landscape(index, true)), Some(p)) => components.landscapes[index] = p,
                    (Some(ComponentSlot::Landscape(index, true)), None) => {
                        components.landscapes[index].heightmap_texture_ptr = 0
                    }
                    (None, Some(p)) => components.landscapes.push(p),
                    _ => {}
                }
            }
            ComponentKind::WaterMesh | ComponentKind::WaterBodyOcean | ComponentKind::WaterBody => {
                if available {
                    // UE5's Water Plugin renders water surfaces via UWaterMeshComponent and
                    // frequently marks UWaterBodyOceanComponent / UWaterBodyComponent non-visible
                    // or bHiddenInGame=true. Do NOT filter water elevation components on visibility!
                    let mut z_opt = ex
                        .read_ftransform(component + layout.scene_component_to_world as u64)
                        .map(|tr| tr.translation_xyz[2])
                        .filter(|z| z.is_finite());
                    if kind == ComponentKind::WaterMesh && z_opt.is_none() {
                        z_opt = fields
                            .read_f64(component + layout.water_mesh_far_height as u64)
                            .filter(|z| z.is_finite());
                    }
                    if let Some(z) = z_opt {
                        let slot_z = match kind {
                            ComponentKind::WaterBodyOcean => &mut components.water_ocean_z,
                            ComponentKind::WaterMesh => &mut components.water_mesh_z,
                            _ => &mut components.water_body_z,
                        };
                        *slot_z = Some(match *slot_z {
                            Some(prev) => prev.min(z),
                            None => z,
                        });
                        components.water_level_z = resolve_ocean_water_level_z(
                            components.water_ocean_z,
                            components.water_body_z,
                            components.water_mesh_z,
                            None,
                        );
                    }
                }
            }
        }
    }

    fn refresh_levels(&mut self, reader: &impl MemoryReader, world: WorldSnapshotHeader) {
        let layout = CLIENT_98_15_LAYOUT;
        self.active_levels.clear();
        Self::add_pointers(
            reader,
            TArrayHeader {
                data: world.levels_data_ptr,
                num: world.level_count,
                max: world.level_count,
            },
            &mut self.active_levels,
        );
        // Shared attachments can appear in multiple actor/level walks. Preserve the same
        // deterministic order when selecting the source for each component.
        self.active_levels.sort_unstable();
        self.active_levels.dedup();
        let old_count = self.levels.len();
        self.levels
            .retain(|level, _| self.active_levels.binary_search(level).is_ok());
        self.needs_publish |= old_count != self.levels.len();
        for &level in &self.active_levels {
            let Some(header) = reader.read_tarray_header(level + layout.level_actors as u64) else {
                self.needs_publish |= self.levels.remove(&level).is_some();
                continue;
            };
            if self.levels.get(&level).is_some_and(|entry| entry.header == header) {
                continue;
            }
            if reader.read_u64(level + layout.level_owning_world as u64) != Some(world.world_ptr) {
                self.needs_publish |= self.levels.remove(&level).is_some();
                continue;
            }
            let entry = self.levels.entry(level).or_default();
            *entry = CachedLevel {
                header,
                ..Default::default()
            };
            self.needs_publish = true;
        }
    }

    #[inline]
    pub(super) fn discovery_slice(&self) -> Duration {
        if self.discovery_started.is_some() {
            INITIAL_DISCOVERY_SLICE
        } else {
            DISCOVERY_SLICE
        }
    }

    fn discover(&mut self, reader: &impl MemoryReader, classes: &ComponentClasses) -> bool {
        let start = Instant::now();
        let slice = self.discovery_slice();
        let layout = CLIENT_98_15_LAYOUT;
        for address in &self.active_levels {
            let Some(level) = self.levels.get_mut(address) else {
                continue;
            };
            if level.scanned {
                continue;
            }
            loop {
                if start.elapsed() >= slice {
                    self.discovery_cpu += start.elapsed();
                    return false;
                }
                if let Some(component) = level.pending.pop() {
                    Self::collect_component(level, &mut self.kinds, reader, classes, component);
                    continue;
                }
                if level.next_actor == level.header.num {
                    level.scanned = true;
                    break;
                }
                let actor_slot = level.header.data + u64::from(level.next_actor) * 8;
                level.next_actor += 1;
                let Some(actor) = reader.read_u64(actor_slot).filter(|&p| p != 0) else {
                    continue;
                };
                // Record APostProcessVolume and AWaterBody BEFORE bHidden skip: UE5 AVolume and
                // AWaterBodyOcean actors frequently have bHidden=true in-game while still actively
                // driving global exposure/tonemap and ocean elevation!
                if classes.post_process_volume != 0 || classes.water_body_actor != 0 {
                    if let Some(actor_cls) = reader.read_u64(actor + CLASS_PRIVATE) {
                        if classes.post_process_volume != 0
                            && classes.is_post_process_volume(reader, actor_cls)
                            && !level.components.post_process_actors.contains(&actor)
                        {
                            level.components.post_process_actors.push(actor);
                        }
                        if classes.water_body_actor != 0 && classes.is_water_body_actor(reader, actor_cls) {
                            if let Some(wb_comp) = reader
                                .read_u64(actor + water::WATER_BODY_COMPONENT as u64)
                                .filter(|&p| p != 0)
                            {
                                level.pending.push(wb_comp);
                            }
                            if let Some(root) = reader
                                .read_u64(actor + layout.actor_root_component as u64)
                                .filter(|&p| p != 0)
                            {
                                level.pending.push(root);
                            }
                        }
                    }
                }
                // Skip actors marked bHidden=true (HLOD proxies, hidden collision/volume actors).
                if reader.read_bool_bitfield(actor, layout.actor_b_hidden).unwrap_or(false) {
                    continue;
                }
                if let Some(root) = reader
                    .read_u64(actor + layout.actor_root_component as u64)
                    .filter(|&p| p != 0)
                {
                    level.pending.push(root);
                }
                if let Some(instances) = reader.read_tarray_header(actor + layout.actor_instance_components as u64) {
                    Self::add_pointers(reader, instances, &mut level.pending);
                }
                // AShooterCharacter::Mesh1P (+0x21B0, verified at 0x062F2FDD) is a C++ subobject
                // not attached to RootComponent in the constructor; push it explicitly for 1P arms!
                if classes.shooter_character != 0 {
                    if let Some(actor_cls) = reader.read_u64(actor + CLASS_PRIVATE) {
                        if classes.is_shooter_character(reader, actor_cls) {
                            if let Some(mesh_1p) = reader.read_u64(actor + 0x21B0).filter(|&p| p != 0) {
                                level.pending.push(mesh_1p);
                            }
                        }
                    }
                }
            }
        }
        self.discovery_cpu += start.elapsed();
        true
    }

    fn publish(&mut self) {
        std::mem::swap(&mut self.slots, &mut self.previous_slots);
        std::mem::swap(&mut self.components, &mut self.previous_components);
        self.slots.clear();
        self.components.statics.clear();
        self.components.ism.clear();
        self.components.skeletal.clear();
        self.components.lights.clear();
        self.components.landscapes.clear();
        self.components.water_ocean_z = None;
        self.components.water_mesh_z = None;
        self.components.water_body_z = None;
        self.components.water_level_z = None;
        self.components.dir_light_ptrs.clear();
        self.components.sky_light_ptrs.clear();
        self.components.sky_atmosphere_ptrs.clear();
        self.components.volumetric_cloud_ptrs.clear();
        self.components.height_fog_ptrs.clear();
        self.components.post_process_actors.clear();
        self.components.scene_lighting = LiveSceneLightingPod::default();
        for address in &self.active_levels {
            let Some(level) = self.levels.get_mut(address) else {
                continue;
            };
            macro_rules! append {
                ($kind:ident, $list:ident) => {
                    for &pod in &level.components.$list {
                        if let std::collections::hash_map::Entry::Vacant(entry) = self.slots.entry(pod.component_ptr) {
                            entry.insert(ComponentSlot::$kind(self.components.$list.len()));
                            let latest = if level.published {
                                match self.previous_slots.get(&pod.component_ptr) {
                                    Some(ComponentSlot::$kind(index)) => self.previous_components.$list[*index],
                                    _ => pod,
                                }
                            } else {
                                pod
                            };
                            self.components.$list.push(latest);
                        }
                    }
                };
            }
            append!(Static, statics);
            append!(Ism, ism);
            append!(Skeletal, skeletal);
            for &pod in &level.components.lights {
                if let std::collections::hash_map::Entry::Vacant(entry) = self.slots.entry(pod.component_ptr) {
                    let is_dir = pod._pad == 1;
                    entry.insert(ComponentSlot::Light(self.components.lights.len(), is_dir));
                    let latest = if level.published {
                        match self.previous_slots.get(&pod.component_ptr) {
                            Some(ComponentSlot::Light(index, _)) => self.previous_components.lights[*index],
                            _ => pod,
                        }
                    } else {
                        pod
                    };
                    self.components.lights.push(latest);
                }
            }
            for &pod in &level.components.landscapes {
                if let std::collections::hash_map::Entry::Vacant(entry) = self.slots.entry(pod.component_ptr) {
                    let is_collision = pod._pad0 == 1;
                    entry.insert(ComponentSlot::Landscape(self.components.landscapes.len(), is_collision));
                    let latest = if level.published {
                        match self.previous_slots.get(&pod.component_ptr) {
                            Some(ComponentSlot::Landscape(index, _)) => self.previous_components.landscapes[*index],
                            _ => pod,
                        }
                    } else {
                        pod
                    };
                    self.components.landscapes.push(latest);
                }
            }
            if let Some(z) = level.components.water_ocean_z {
                self.components.water_ocean_z = Some(match self.components.water_ocean_z {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
            if let Some(z) = level.components.water_mesh_z {
                self.components.water_mesh_z = Some(match self.components.water_mesh_z {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
            if let Some(z) = level.components.water_body_z {
                self.components.water_body_z = Some(match self.components.water_body_z {
                    Some(prev) => prev.min(z),
                    None => z,
                });
            }
            self.components.water_level_z = resolve_ocean_water_level_z(
                self.components.water_ocean_z,
                self.components.water_body_z,
                self.components.water_mesh_z,
                None,
            );
            macro_rules! merge_ptrs {
                ($field:ident) => {
                    for &ptr in &level.components.$field {
                        if !self.components.$field.contains(&ptr) {
                            self.components.$field.push(ptr);
                        }
                    }
                };
            }
            merge_ptrs!(dir_light_ptrs);
            merge_ptrs!(sky_light_ptrs);
            merge_ptrs!(sky_atmosphere_ptrs);
            merge_ptrs!(volumetric_cloud_ptrs);
            merge_ptrs!(height_fog_ptrs);
            merge_ptrs!(post_process_actors);
            level.published = true;
        }
    }
}

impl LiveSceneScratch {
    fn refresh_components(&mut self, reader: &impl MemoryReader, world: u64) {
        self.dirty.clear();
        for offset in END_OF_FRAME_COMPONENTS {
            if let Some(array) = reader.read_tarray_header(world + offset) {
                Self::add_pointers(reader, array, &mut self.dirty);
            }
        }
        for &component in &self.dirty {
            let Some(&slot) = self.slots.get(&component) else {
                continue;
            };
            let kind = match slot {
                ComponentSlot::Static(_) => ComponentKind::Static,
                ComponentSlot::Ism(_) => ComponentKind::Ism,
                ComponentSlot::Light(_, true) => ComponentKind::DirectionalLight,
                ComponentSlot::Light(_, false) => ComponentKind::Light,
                ComponentSlot::Landscape(_, false) => ComponentKind::Landscape,
                ComponentSlot::Landscape(_, true) => ComponentKind::LandscapeCollision,
                ComponentSlot::Skeletal(_) => continue,
            };
            Self::read_component(reader, component, kind, &mut self.components, Some(slot));
        }
        // Pose buffer selection can flip without a primitive transform notification.
        for index in 0..self.components.skeletal.len() {
            let component = self.components.skeletal[index].component_ptr;
            Self::read_component(
                reader,
                component,
                ComponentKind::Skeletal,
                &mut self.components,
                Some(ComponentSlot::Skeletal(index)),
            );
        }
        // Keep live time-of-day lighting/atmosphere/cloud/fog/exposure fresh every frame (<2 us).
        self.refresh_scene_lighting(reader);
    }

    pub fn capture(
        &mut self,
        reader: &impl MemoryReader,
        classes: &ComponentClasses,
        world: u64,
        family: u64,
    ) -> Result<LiveWorldSubmission, &'static str> {
        self.topology_rebuilt = false;
        let ex = SceneExtractor::client_98_15(reader);
        let world = ex.read_world(world).ok_or("invalid_world")?;
        let camera = read_camera(reader, family, world.scene_ptr).ok_or("unsupported_view_family")?;
        let identity = (world.world_ptr, world.persistent_level_ptr, world.scene_ptr);
        if self.scene != identity {
            *self = Self {
                scene: identity,
                discovery_started: Some(Instant::now()),
                ..Default::default()
            };
        }
        self.refresh_levels(reader, world);
        if self.needs_publish {
            if !self.discover(reader, classes) {
                self.refresh_components(reader, world.world_ptr);
                return Err("discovering_scene");
            }
            self.publish();
            self.needs_publish = false;
            self.topology_rebuilt = true;
            if let Some(start) = self.discovery_started.take() {
                self.warmup_ms = start.elapsed().as_secs_f64() * 1000.0;
                self.discovery_ms = self.discovery_cpu.as_secs_f64() * 1000.0;
            }
        }
        self.refresh_components(reader, world.world_ptr);
        if self.components.statics.is_empty()
            && self.components.ism.is_empty()
            && self.components.skeletal.is_empty()
            && self.components.lights.is_empty()
            && self.components.landscapes.is_empty()
            && self.components.scene_lighting.present_flags == 0
        {
            return Err("no_scene_components");
        }
        Ok(self.submission(world, camera, classes.exe_base))
    }

    fn submission(&self, world: WorldSnapshotHeader, camera: CameraSnapshot, exe_base: u64) -> LiveWorldSubmission {
        LiveWorldSubmission {
            abi_version: HOST_ABI_VERSION,
            _pad: 0,
            world,
            camera,
            statics: self.components.statics.as_slice().into(),
            ism: self.components.ism.as_slice().into(),
            skeletal: self.components.skeletal.as_slice().into(),
            lights: self.components.lights.as_slice().into(),
            landscapes: self.components.landscapes.as_slice().into(),
            exe_base,
            water_level_z: self.components.water_level_z.unwrap_or(0.0),
            has_water_level: u32::from(self.components.water_level_z.is_some()),
            _pad2: 0,
            scene_lighting: self.components.scene_lighting,
        }
    }
}
