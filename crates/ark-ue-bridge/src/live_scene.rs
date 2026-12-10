//! ASA 98.15 GameThread view-family and live world extraction.

use std::collections::{HashMap, HashSet};

use crate::extract::{is_valid_user_range, TArrayHeader};
use crate::host_abi::{CameraSnapshot, LiveWorldSubmission, HOST_ABI_VERSION};
use crate::{
    InstancedStaticMeshBatchPod, LightPod, MemoryReader, SceneExtractor, SkeletalMeshPod,
    SliceMemory, StaticMeshInstancePod, WorldSnapshotHeader, CLIENT_98_15_LAYOUT,
};

const FAMILY_VIEWS: u64 = 0x08; // Draw at 0x02F2C0A3; family base rbp+2F0 at 0x02F2C5A6.
const FAMILY_SCENE: u64 = 0x40; // BeginRenderingViewFamilies at 0x04027029.
const VIEW_MATRICES: u64 = 0x3C0; // FSceneView constructor at 0x0350315F.
const PROJECTION_MATRIX: u64 = 0; // FViewMatrices constructor at 0x03501BDC.
const VIEW_MATRIX: u64 = 0x180; // FViewMatrices constructor at 0x03501ECA.
const VIEW_ORIGIN: u64 = 0x898; // FViewMatrices constructor at 0x035021B0.
const CLASS_PRIVATE: u64 = 0x10;
const SUPER_STRUCT: u64 = 0x40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComponentKind {
    Scene,
    Static,
    Ism,
    Skeletal,
    Light,
}

pub struct ComponentClasses {
    scene: u64,
    statics: u64,
    ism: u64,
    skeletal: u64,
    light: u64,
}

impl ComponentClasses {
    /// Read registered UClass pointers from the fast paths of the compiled class getters.
    pub fn read(reader: &impl MemoryReader, base: u64) -> Option<Self> {
        let class = |rva| reader.read_u64(base + rva).filter(|p| *p != 0);
        Some(Self {
            scene: class(0x0DED_6FC8)?,    // 0x02CF662F.
            statics: class(0x0DED_9958)?,  // 0x02D8945F.
            ism: class(0x0DEC_9470)?,      // 0x029028FF.
            skeletal: class(0x0DED_86D0)?, // 0x02D1BD7F.
            light: class(0x0DED_66C0)?,    // 0x02C9424F.
        })
    }

    fn classify(&self, reader: &impl MemoryReader, mut class: u64) -> Option<ComponentKind> {
        for _ in 0..128 {
            match class {
                0 => break,
                cls if cls == self.ism => return Some(ComponentKind::Ism),
                cls if cls == self.statics => return Some(ComponentKind::Static),
                cls if cls == self.skeletal => return Some(ComponentKind::Skeletal),
                cls if cls == self.light => return Some(ComponentKind::Light),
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
pub struct LiveSceneScratch {
    seen: HashSet<u64>,
    actors: Vec<u64>,
    pending: Vec<u64>,
    kinds: HashMap<u64, Option<ComponentKind>>,
    statics: Vec<StaticMeshInstancePod>,
    ism: Vec<InstancedStaticMeshBatchPod>,
    skeletal: Vec<SkeletalMeshPod>,
    lights: Vec<LightPod>,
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
        &mut self,
        reader: &impl MemoryReader,
        classes: &ComponentClasses,
        component: u64,
    ) {
        if !self.seen.insert(component) {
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
        let Some(kind) = *self
            .kinds
            .entry(class)
            .or_insert_with(|| classes.classify(reader, class))
        else {
            return;
        };
        if let Some(children) =
            fields.read_tarray_header(component + layout.scene_attach_children as u64)
        {
            Self::add_pointers(reader, children, &mut self.pending);
        }
        let end = match kind {
            ComponentKind::Scene => return,
            ComponentKind::Static => layout.static_mesh_asset + 8,
            ComponentKind::Ism => layout.ism_per_instance_custom_data + 16,
            ComponentKind::Skeletal => layout.skel_global_anim_rate_scale + 4,
            ComponentKind::Light => {
                (layout.light_temperature + 4).max(layout.light_b_use_temperature.byte_offset + 1)
            }
        };
        let begin = layout.scene_b_visible.byte_offset & !7;
        let mut component_fields = [0; 0xC80];
        let bytes = &mut component_fields[..end - begin];
        let address = component + begin as u64;
        // One guarded read covers an object's requested fields. The original scalar
        // readers decode the local bytes, keeping their TArray and bone-buffer checks.
        if !reader.read_bytes(address, bytes) {
            return;
        }
        let fields = SliceMemory::new(address, bytes);
        let ex = SceneExtractor::client_98_15(&fields);
        match kind {
            ComponentKind::Scene => {}
            ComponentKind::Static => self.statics.extend(
                ex.read_static_mesh_component(component)
                    .filter(|p| is_valid_user_range(p.static_mesh_ptr, 8)),
            ),
            ComponentKind::Ism => self
                .ism
                .extend(ex.read_ism_component(component).filter(|p| {
                    is_valid_user_range(p.static_mesh_ptr, 8)
                        && p.instance_count != 0
                        && is_valid_user_range(
                            p.instance_data_ptr,
                            p.instance_count as usize * layout.ism_instance_stride,
                        )
                })),
            ComponentKind::Skeletal => self.skeletal.extend(
                ex.read_skeletal_mesh_component(component)
                    .filter(|p| is_valid_user_range(p.skinned_asset_ptr, 8)),
            ),
            ComponentKind::Light => self.lights.extend(ex.read_light_component(component)),
        }
    }

    pub fn capture(
        &mut self,
        reader: &impl MemoryReader,
        classes: &ComponentClasses,
        world: u64,
        family: u64,
    ) -> Result<LiveWorldSubmission, &'static str> {
        let ex = SceneExtractor::client_98_15(reader);
        let layout = CLIENT_98_15_LAYOUT;
        let world = ex.read_world(world).ok_or("invalid_world")?;
        let camera =
            read_camera(reader, family, world.scene_ptr).ok_or("unsupported_view_family")?;
        self.seen.clear();
        self.pending.clear();
        self.kinds.clear();
        self.statics.clear();
        self.ism.clear();
        self.skeletal.clear();
        self.lights.clear();

        for level_index in 0..world.level_count {
            let address = world
                .levels_data_ptr
                .checked_add(u64::from(level_index) * 8);
            let Some(level) = address.and_then(|p| reader.read_u64(p)).filter(|p| *p != 0) else {
                continue;
            };
            if reader.read_u64(level.saturating_add(layout.level_owning_world as u64))
                != Some(world.world_ptr)
            {
                continue;
            }
            let Some(actors) =
                reader.read_tarray_header(level.saturating_add(layout.level_actors as u64))
            else {
                continue;
            };
            self.actors.clear();
            Self::add_pointers(reader, actors, &mut self.actors);
            for actor_index in 0..self.actors.len() {
                let actor = self.actors[actor_index];
                if let Some(root) = reader
                    .read_u64(actor.saturating_add(layout.actor_root_component as u64))
                    .filter(|p| *p != 0)
                {
                    self.pending.push(root);
                }
                if let Some(instances) = reader.read_tarray_header(
                    actor.saturating_add(layout.actor_instance_components as u64),
                ) {
                    Self::add_pointers(reader, instances, &mut self.pending);
                }
                while let Some(component) = self.pending.pop() {
                    self.collect_component(reader, classes, component);
                }
            }
        }
        if self.statics.is_empty()
            && self.ism.is_empty()
            && self.skeletal.is_empty()
            && self.lights.is_empty()
        {
            return Err("no_scene_components");
        }
        Ok(self.submission(world, camera))
    }

    fn submission(
        &self,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
    ) -> LiveWorldSubmission {
        LiveWorldSubmission {
            abi_version: HOST_ABI_VERSION,
            _pad: 0,
            world,
            camera,
            statics: self.statics.as_slice().into(),
            ism: self.ism.as_slice().into(),
            skeletal: self.skeletal.as_slice().into(),
            lights: self.lights.as_slice().into(),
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
            scene: 0,
            statics: 0,
            ism: 0,
            skeletal: 0,
            light: class,
        };
        let mut scratch = LiveSceneScratch::default();
        scratch.collect_component(&SliceMemory::new(base, &bytes), &classes, base);
        assert_eq!(scratch.lights.len(), 1);
        assert_eq!(scratch.lights[0].temperature, 6200.0);
        assert_eq!(scratch.lights[0].use_temperature, 1);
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
