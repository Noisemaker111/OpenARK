//! ASA 98.15 GameThread view-family and live world extraction.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::host_abi::{CameraSnapshot, LiveWorldSubmission, HOST_ABI_VERSION};
use crate::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, MemoryReader, SceneExtractor,
    SkeletalMeshPod, SliceMemory, StaticMeshInstancePod, WorldSnapshotHeader, CLIENT_98_15_LAYOUT,
};

const FAMILY_VIEWS: u64 = 0x08; // Draw at 0x02F2C0A3; family base rbp+2F0 at 0x02F2C5A6.
const FAMILY_SCENE: u64 = 0x40; // BeginRenderingViewFamilies at 0x04027029.
const VIEW_MATRICES: u64 = 0x3C0; // FSceneView constructor at 0x0350315F.
const PROJECTION_MATRIX: u64 = 0; // FViewMatrices constructor at 0x03501BDC.
const VIEW_MATRIX: u64 = 0x180; // FViewMatrices constructor at 0x03501ECA.
const VIEW_ORIGIN: u64 = 0x898; // FViewMatrices constructor at 0x035021B0.
const CLASS_PRIVATE: u64 = 0x10;
const SUPER_STRUCT: u64 = 0x40;
// The gather/clear paths in UWorld at 0x03129493 and 0x031295C9 select these
// three TArrays before the renderer drains them (0x04027099).
const END_OF_FRAME_COMPONENTS: [u64; 3] = [0x638, 0x648, 0x658];
const DISCOVERY_SLICE: Duration = Duration::from_micros(350);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComponentKind {
    Scene,
    Static,
    Ism,
    Skeletal,
    Light,
    DirectionalLight,
    Landscape,
    LandscapeCollision,
    WaterMesh,
}

pub struct ComponentClasses {
    pub exe_base: u64,
    scene: u64,
    statics: u64,
    ism: u64,
    skeletal: u64,
    light: u64,
    directional_light: u64,
    landscape: u64,
    landscape_collision: u64,
    water_mesh: u64,
    water_body: u64,
    shooter_character: u64,
}

impl ComponentClasses {
    /// Read registered UClass pointers from the fast paths of the compiled class getters.
    pub fn read(reader: &impl MemoryReader, base: u64) -> Option<Self> {
        let class = |rva| reader.read_u64(base + rva).filter(|p| *p != 0);
        Some(Self {
            exe_base: base,
            scene: class(0x0DED_6FC8)?,               // 0x02CF662F.
            statics: class(0x0DED_9958)?,             // 0x02D8945F.
            ism: class(0x0DEC_9470)?,                 // 0x029028FF.
            skeletal: class(0x0DED_86D0)?,            // 0x02D1BD7F.
            light: class(0x0DED_66C0)?,               // 0x02C9424F.
            directional_light: class(0x0DED_6C68).unwrap_or(0), // 0x02C736CF.
            landscape: class(0x0DF5_49C8).unwrap_or(0),         // 0x049D0BDF.
            landscape_collision: class(0x0DF5_4540).unwrap_or(0), // 0x049B4DE0.
            water_mesh: class(0x0DF9_7DD0).unwrap_or(0),        // 0x0710C65F.
            water_body: class(0x0DF9_67F8).unwrap_or(0),        // 0x070E536F.
            shooter_character: class(0x0DF8_C7D0).unwrap_or(0), // 0x05DE704F (AShooterCharacter::Mesh1P +0x21B0).
        })
    }

    fn is_shooter_character(&self, reader: &impl MemoryReader, mut class: u64) -> bool {
        if self.shooter_character == 0 {
            return false;
        }
        for _ in 0..64 {
            if class == 0 {
                return false;
            }
            if class == self.shooter_character {
                return true;
            }
            class = match reader.read_u64(class.checked_add(SUPER_STRUCT).unwrap_or(0)) {
                Some(next) => next,
                None => return false,
            };
        }
        false
    }

    fn classify(&self, reader: &impl MemoryReader, mut class: u64) -> Option<ComponentKind> {
        for _ in 0..128 {
            match class {
                0 => break,
                cls if cls == self.ism => return Some(ComponentKind::Ism),
                cls if cls == self.statics => return Some(ComponentKind::Static),
                cls if cls == self.skeletal => return Some(ComponentKind::Skeletal),
                cls if self.directional_light != 0 && cls == self.directional_light => {
                    return Some(ComponentKind::DirectionalLight);
                }
                cls if cls == self.light => return Some(ComponentKind::Light),
                cls if self.landscape_collision != 0 && cls == self.landscape_collision => {
                    return Some(ComponentKind::LandscapeCollision);
                }
                cls if self.landscape_collision == 0
                    && self.landscape != 0
                    && cls == self.landscape =>
                {
                    return Some(ComponentKind::Landscape);
                }
                cls if (self.water_mesh != 0 && cls == self.water_mesh)
                    || (self.water_body != 0 && cls == self.water_body) =>
                {
                    return Some(ComponentKind::WaterMesh);
                }
                cls if cls == self.scene => return Some(ComponentKind::Scene),
                _ => class = reader.read_u64(class.checked_add(SUPER_STRUCT)?)?,
            }
        }
        None
    }
}

fn read_doubles<const N: usize>(reader: &impl MemoryReader, address: u64) -> Option<[f64; N]> {
    let mut bytes = [0u8; 128];
    if !reader.read_bytes(address, bytes.get_mut(..N * 8)?) {
        return None;
    }
    let result =
        std::array::from_fn(|i| f64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap()));
    result.iter().all(|v| v.is_finite()).then_some(result)
}

fn read_camera(reader: &impl MemoryReader, family: u64, scene: u64) -> Option<CameraSnapshot> {
    if scene == 0 || reader.read_u64(family.checked_add(FAMILY_SCENE)?)? != scene {
        return None;
    }
    let views = reader.read_tarray_header(family.checked_add(FAMILY_VIEWS)?)?;
    if views.num != 1 {
        return None;
    }
    let view = reader.read_u64(views.data)?.checked_add(VIEW_MATRICES)?;
    let origin = read_doubles(reader, view.checked_add(VIEW_ORIGIN)?)?;
    let projection = read_doubles(reader, view.checked_add(PROJECTION_MATRIX)?)?;
    let matrix: [f64; 16] = read_doubles(reader, view.checked_add(VIEW_MATRIX)?)?;
    if projection[0] <= 0.0 || projection[5] <= 0.0 || matrix[15] != 1.0 {
        return None;
    }
    Some(CameraSnapshot {
        origin,
        projection,
        view: matrix,
    })
}

#[derive(Default)]
struct Components {
    statics: Vec<StaticMeshInstancePod>,
    ism: Vec<InstancedStaticMeshBatchPod>,
    skeletal: Vec<SkeletalMeshPod>,
    lights: Vec<LightPod>,
    landscapes: Vec<LandscapeTilePod>,
    water_level_z: Option<f64>,
}

#[derive(Default)]
struct CachedLevel {
    header: TArrayHeader,
    next_actor: u32,
    scanned: bool,
    published: bool,
    seen: HashSet<u64>,
    pending: Vec<u64>,
    components: Components,
}

#[derive(Clone, Copy)]
enum ComponentSlot {
    Static(usize),
    Ism(usize),
    Skeletal(usize),
    Light(usize, bool),
    Landscape(usize, bool),
}

#[derive(Default)]
pub struct LiveSceneScratch {
    scene: (u64, u64, u64),
    active_levels: Vec<u64>,
    levels: HashMap<u64, CachedLevel>,
    kinds: HashMap<u64, Option<ComponentKind>>,
    slots: HashMap<u64, ComponentSlot>,
    components: Components,
    previous_slots: HashMap<u64, ComponentSlot>,
    previous_components: Components,
    dirty: Vec<u64>,
    needs_publish: bool,
    discovery_started: Option<Instant>,
    discovery_cpu: Duration,
    pub warmup_ms: f64,
    pub discovery_ms: f64,
    pub topology_rebuilt: bool,
}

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

    fn collect_component(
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
        let Some(kind) = *kinds
            .entry(class)
            .or_insert_with(|| classes.classify(reader, class))
        else {
            return;
        };
        if let Some(children) =
            fields.read_tarray_header(component + layout.scene_attach_children as u64)
        {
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
            ComponentKind::Static => layout.static_mesh_asset + 8,
            ComponentKind::Ism => layout.ism_per_instance_custom_data + 16,
            ComponentKind::Skeletal => layout.skel_global_anim_rate_scale + 4,
            ComponentKind::Light | ComponentKind::DirectionalLight => {
                (layout.local_light_attenuation_radius + 4)
                    .max(layout.dir_light_source_angle + 4)
                    .max(layout.light_temperature + 4)
                    .max(layout.light_b_use_temperature.byte_offset + 1)
            }
            ComponentKind::Landscape => layout.landscape_comp_heightmap_texture + 8,
            ComponentKind::LandscapeCollision => 0x770, // HeightfieldRef at +0x768 (0x049CAE9F)
            ComponentKind::WaterMesh => layout.water_mesh_far_height + 8,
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
                    (Some(ComponentSlot::$kind(index)), None) => {
                        components.$list[index].visible = 0
                    }
                    (None, Some(pod)) => components.$list.push(pod),
                    _ => {}
                }
            };
        }
        match kind {
            ComponentKind::Scene => {}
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
                let pod = available
                    .then(|| {
                        let mut p = ex.read_light_component(component)?;
                        if is_dir {
                            p.attenuation_radius = 0.0;
                            p._pad = 1; // Explicit directional light marker.
                        }
                        Some(p)
                    })
                    .flatten();
                match (slot, pod) {
                    (Some(ComponentSlot::Light(index, _)), Some(p)) => {
                        components.lights[index] = p
                    }
                    (Some(ComponentSlot::Light(index, _)), None) => {
                        components.lights[index].visible = 0
                    }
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
                    (Some(ComponentSlot::Landscape(index, false)), Some(p)) => {
                        components.landscapes[index] = p
                    }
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
                const COLLISION_HEIGHTFIELD_REF: u64 = 0x768;
                const COLLISION_SECTION_BASE_X: u64 = 0x6B8;
                const COLLISION_SECTION_BASE_Y: u64 = 0x6BC;
                const COLLISION_SIZE_QUADS: u64 = 0x6C0;
                let pod = available
                    .then(|| {
                        let hf_ref = fields.read_u64(component + COLLISION_HEIGHTFIELD_REF)?;
                        if !is_valid_user_range(hf_ref, 0x40) {
                            return None;
                        }
                        let transform = ex.read_ftransform(
                            component + layout.scene_component_to_world as u64,
                        )?;
                        let section_base_x =
                            fields.read_i32(component + COLLISION_SECTION_BASE_X).unwrap_or(0);
                        let section_base_y =
                            fields.read_i32(component + COLLISION_SECTION_BASE_Y).unwrap_or(0);
                        let size_quads =
                            fields.read_i32(component + COLLISION_SIZE_QUADS).unwrap_or(255);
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
                    (Some(ComponentSlot::Landscape(index, true)), Some(p)) => {
                        components.landscapes[index] = p
                    }
                    (Some(ComponentSlot::Landscape(index, true)), None) => {
                        components.landscapes[index].heightmap_texture_ptr = 0
                    }
                    (None, Some(p)) => components.landscapes.push(p),
                    _ => {}
                }
            }
            ComponentKind::WaterMesh => {
                if available {
                    if let Some(tr) = ex.read_ftransform(
                        component + layout.scene_component_to_world as u64,
                    ) {
                        let z = tr.translation_xyz[2];
                        if z.is_finite() {
                            components.water_level_z = Some(z);
                        }
                    }
                    if components.water_level_z.is_none() {
                        if let Some(far_h) =
                            fields.read_f64(component + layout.water_mesh_far_height as u64)
                        {
                            if far_h.is_finite() {
                                components.water_level_z = Some(far_h);
                            }
                        }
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
            if self
                .levels
                .get(&level)
                .is_some_and(|entry| entry.header == header)
            {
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

    fn discover(&mut self, reader: &impl MemoryReader, classes: &ComponentClasses) -> bool {
        let start = Instant::now();
        let layout = CLIENT_98_15_LAYOUT;
        for address in &self.active_levels {
            let Some(level) = self.levels.get_mut(address) else {
                continue;
            };
            if level.scanned {
                continue;
            }
            loop {
                if start.elapsed() >= DISCOVERY_SLICE {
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
                // Skip actors marked bHidden=true (HLOD proxies, hidden collision/volume actors).
                if reader
                    .read_bool_bitfield(actor, layout.actor_b_hidden)
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(root) = reader
                    .read_u64(actor + layout.actor_root_component as u64)
                    .filter(|&p| p != 0)
                {
                    level.pending.push(root);
                }
                if let Some(instances) =
                    reader.read_tarray_header(actor + layout.actor_instance_components as u64)
                {
                    Self::add_pointers(reader, instances, &mut level.pending);
                }
                // AShooterCharacter::Mesh1P (+0x21B0, verified at 0x062F2FDD) is a C++ subobject
                // not attached to RootComponent in the constructor; push it explicitly for 1P arms!
                if classes.shooter_character != 0 {
                    if let Some(actor_cls) = reader.read_u64(actor + CLASS_PRIVATE) {
                        if classes.is_shooter_character(reader, actor_cls) {
                            if let Some(mesh_1p) =
                                reader.read_u64(actor + 0x21B0).filter(|&p| p != 0)
                            {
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
        self.components.water_level_z = None;
        for address in &self.active_levels {
            let Some(level) = self.levels.get_mut(address) else {
                continue;
            };
            macro_rules! append {
                ($kind:ident, $list:ident) => {
                    for &pod in &level.components.$list {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            self.slots.entry(pod.component_ptr)
                        {
                            entry.insert(ComponentSlot::$kind(self.components.$list.len()));
                            let latest = if level.published {
                                match self.previous_slots.get(&pod.component_ptr) {
                                    Some(ComponentSlot::$kind(index)) => {
                                        self.previous_components.$list[*index]
                                    }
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
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.slots.entry(pod.component_ptr)
                {
                    let is_dir = pod._pad == 1;
                    entry.insert(ComponentSlot::Light(self.components.lights.len(), is_dir));
                    let latest = if level.published {
                        match self.previous_slots.get(&pod.component_ptr) {
                            Some(ComponentSlot::Light(index, _)) => {
                                self.previous_components.lights[*index]
                            }
                            _ => pod,
                        }
                    } else {
                        pod
                    };
                    self.components.lights.push(latest);
                }
            }
            for &pod in &level.components.landscapes {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.slots.entry(pod.component_ptr)
                {
                    let is_collision = pod._pad0 == 1;
                    entry.insert(ComponentSlot::Landscape(
                        self.components.landscapes.len(),
                        is_collision,
                    ));
                    let latest = if level.published {
                        match self.previous_slots.get(&pod.component_ptr) {
                            Some(ComponentSlot::Landscape(index, _)) => {
                                self.previous_components.landscapes[*index]
                            }
                            _ => pod,
                        }
                    } else {
                        pod
                    };
                    self.components.landscapes.push(latest);
                }
            }
            if self.components.water_level_z.is_none() {
                self.components.water_level_z = level.components.water_level_z;
            }
            level.published = true;
        }
    }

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
        let camera =
            read_camera(reader, family, world.scene_ptr).ok_or("unsupported_view_family")?;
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
        {
            return Err("no_scene_components");
        }
        Ok(self.submission(world, camera, classes.exe_base))
    }

    fn submission(
        &self,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
    ) -> LiveWorldSubmission {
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SliceMemory;

    #[test]
    fn view_family_rejects_wrong_world_and_truncated_matrices() {
        let base = 0x10000;
        let view = base + 0x100;
        let scene = base + 0x40;
        let mut bytes = [0; 0x1200];
        bytes[0x08..0x10].copy_from_slice(&(base + 0x60u64).to_le_bytes());
        bytes[0x10..0x14].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x40..0x48].copy_from_slice(&scene.to_le_bytes());
        bytes[0x60..0x68].copy_from_slice(&view.to_le_bytes());
        let matrices = (view - base + VIEW_MATRICES) as usize;
        for (offset, value) in [
            (0, 1.25f64),
            (40, 2.5),
            (VIEW_MATRIX as usize + 120, 1.0),
            (VIEW_ORIGIN as usize, 42_000_000.125),
        ] {
            bytes[matrices + offset..matrices + offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        let mem = SliceMemory::new(base, &bytes);
        let camera = read_camera(&mem, base, scene).unwrap();
        assert_eq!(camera.origin[0], 42_000_000.125);
        assert_eq!(camera.projection[5], 2.5);
        assert!(read_camera(&mem, base, scene + 8).is_none());
        let truncated = SliceMemory::new(base, &bytes[..matrices + VIEW_ORIGIN as usize + 16]);
        assert!(read_camera(&truncated, base, scene).is_none());
    }

    #[test]
    fn batched_light_read_includes_the_temperature_flag() {
        let base = 0x10000u64;
        let class = base + 0x1000;
        let layout = CLIENT_98_15_LAYOUT;
        let mut bytes = [0; 0x600];
        bytes[CLASS_PRIVATE as usize..CLASS_PRIVATE as usize + 8]
            .copy_from_slice(&class.to_le_bytes());
        bytes[layout.light_temperature..layout.light_temperature + 4]
            .copy_from_slice(&6200.0f32.to_le_bytes());
        bytes[layout.light_b_use_temperature.byte_offset] = layout.light_b_use_temperature.mask;
        let classes = ComponentClasses {
            exe_base: 0,
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: class,
            directional_light: 0,
            landscape: 0,
            landscape_collision: 0,
            water_mesh: 0,
            water_body: 0,
            shooter_character: 0,
        };
        let mut level = CachedLevel::default();
        LiveSceneScratch::collect_component(
            &mut level,
            &mut HashMap::new(),
            &SliceMemory::new(base, &bytes),
            &classes,
            base,
        );
        assert_eq!(level.components.lights.len(), 1);
        assert_eq!(level.components.lights[0].temperature, 6200.0);
        assert_eq!(level.components.lights[0].use_temperature, 1);
    }

    #[test]
    fn stable_levels_skip_discovery_but_dirty_transforms_and_level_removal_are_observed() {
        const BASE: u64 = 0x10000;
        const LEVELS: u64 = BASE + 0x1000;
        const LEVEL: u64 = BASE + 0x1100;
        const ACTORS: u64 = BASE + 0x1400;
        const ACTOR: u64 = BASE + 0x1500;
        const COMPONENT: u64 = BASE + 0x1a00;
        const FAMILY: u64 = BASE + 0x2400;
        const VIEW: u64 = BASE + 0x2500;
        const SCENE: u64 = BASE + 0x3900;
        const LIGHT: u64 = BASE + 0x3a00;
        const DIRTY: u64 = BASE + 0x3b00;
        let mut mem = [0; 0x4000];
        fn write(mem: &mut [u8], address: u64, val: &[u8]) {
            let offset = (address - BASE) as usize;
            mem[offset..offset + val.len()].copy_from_slice(val);
        }
        fn header(mem: &mut [u8], address: u64, data: u64) {
            write(mem, address, &data.to_le_bytes());
            write(mem, address + 8, &1u32.to_le_bytes());
            write(mem, address + 12, &1u32.to_le_bytes());
        }
        let l = CLIENT_98_15_LAYOUT;
        header(&mut mem, BASE + l.world_levels as u64, LEVELS);
        write(&mut mem, BASE + l.world_scene as u64, &SCENE.to_le_bytes());
        write(&mut mem, LEVELS, &LEVEL.to_le_bytes());
        write(
            &mut mem,
            LEVEL + l.level_owning_world as u64,
            &BASE.to_le_bytes(),
        );
        header(&mut mem, LEVEL + l.level_actors as u64, ACTORS);
        write(&mut mem, ACTORS, &ACTOR.to_le_bytes());
        write(
            &mut mem,
            ACTOR + l.actor_root_component as u64,
            &COMPONENT.to_le_bytes(),
        );
        write(&mut mem, COMPONENT + CLASS_PRIVATE, &LIGHT.to_le_bytes());
        header(&mut mem, FAMILY + FAMILY_VIEWS, FAMILY + 0x60);
        write(&mut mem, FAMILY + 0x60, &VIEW.to_le_bytes());
        write(&mut mem, FAMILY + FAMILY_SCENE, &SCENE.to_le_bytes());
        let matrices = VIEW + VIEW_MATRICES;
        for offset in [0, 40, VIEW_MATRIX + 120] {
            write(&mut mem, matrices + offset, &1.0f64.to_le_bytes());
        }
        let classes = ComponentClasses {
            exe_base: 0,
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: LIGHT,
            directional_light: 0,
            landscape: 0,
            landscape_collision: 0,
            water_mesh: 0,
            water_body: 0,
            shooter_character: 0,
        };
        let mut scratch = LiveSceneScratch::default();
        while matches!(
            scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY),
            Err("discovering_scene")
        ) {}
        assert!(scratch.topology_rebuilt);
        assert_eq!(scratch.components.lights.len(), 1);

        let translation = COMPONENT + l.scene_component_to_world as u64 + 32;
        write(&mut mem, translation, &123.0f64.to_le_bytes());
        header(&mut mem, BASE + END_OF_FRAME_COMPONENTS[0], DIRTY);
        write(&mut mem, DIRTY, &COMPONENT.to_le_bytes());
        scratch
            .capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY)
            .unwrap();
        assert!(!scratch.topology_rebuilt);
        assert_eq!(
            scratch.components.lights[0].transform.translation_xyz[0],
            123.0
        );

        write(&mut mem, LEVELS, &0u64.to_le_bytes());
        assert!(matches!(
            scratch.capture(&SliceMemory::new(BASE, &mem), &classes, BASE, FAMILY),
            Err("no_scene_components")
        ));
        assert!(scratch.components.lights.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn live_reader_rejects_unmapped_addresses() {
        assert_eq!(crate::RawProcessMemory.read_u64(0x1_0000), None);
        let live = 0xbeef_u64;
        assert_eq!(
            crate::RawProcessMemory.read_u64(&live as *const u64 as u64),
            Some(live)
        );
    }
}
