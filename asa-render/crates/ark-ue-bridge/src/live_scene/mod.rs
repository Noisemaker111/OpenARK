//! ASA 98.15 GameThread view-family and live world extraction.

pub mod camera;
pub mod discover;
pub mod lighting;

pub use lighting::*;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::extract::TArrayHeader;
use crate::host_abi::LiveSceneLightingPod;
use crate::{
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, MemoryReader, SceneExtractor, SkeletalMeshPod,
    SliceMemory, StaticMeshInstancePod, CLIENT_98_15_LAYOUT,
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
// Fast initial scene scan slice before the first cutover frame is published (~23x faster initial
// cutover: <1 s instead of 12-24 s, and ~4 s even under heavy GPU contention), while incremental
// World Partition streaming stays strictly capped at 0.35 ms so 200+ FPS gameplay never hitches.
const INITIAL_DISCOVERY_SLICE: Duration = Duration::from_millis(8);
const DISCOVERY_SLICE: Duration = Duration::from_micros(350);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComponentKind {
    Scene,
    Static,
    Ism,
    Skeletal,
    Light,
    DirectionalLight,
    SkyLight,
    SkyAtmosphere,
    VolumetricCloud,
    ExponentialHeightFog,
    Landscape,
    LandscapeCollision,
    WaterMesh,
    WaterBodyOcean,
    WaterBody,
}

pub struct ComponentClasses {
    pub exe_base: u64,
    pub(super) scene: u64,
    pub(super) statics: u64,
    pub(super) ism: u64,
    pub(super) skeletal: u64,
    pub(super) light: u64,
    pub(super) directional_light: u64,
    pub(super) sky_light: u64,
    pub(super) sky_atmosphere: u64,
    pub(super) volumetric_cloud: u64,
    pub(super) exponential_height_fog: u64,
    pub(super) post_process_volume: u64,
    pub(super) landscape: u64,
    pub(super) landscape_collision: u64,
    pub(super) water_mesh: u64,
    pub(super) water_body_ocean: u64,
    pub(super) water_body: u64,
    pub(super) water_body_actor: u64,
    pub(super) shooter_character: u64,
}

impl ComponentClasses {
    /// Read registered UClass pointers from the fast paths of the compiled class getters.
    pub fn read(reader: &impl MemoryReader, base: u64) -> Option<Self> {
        let class = |rva| reader.read_u64(base + rva).filter(|p| *p != 0);
        Some(Self {
            exe_base: base,
            scene: class(0x0DED_6FC8)?,                              // 0x02CF662F.
            statics: class(0x0DED_9958)?,                            // 0x02D8945F.
            ism: class(0x0DEC_9470)?,                                // 0x029028FF.
            skeletal: class(0x0DED_86D0)?,                           // 0x02D1BD7F.
            light: class(0x0DED_66C0)?,                              // 0x02C9424F.
            directional_light: class(0x0DED_6C68).unwrap_or(0),      // 0x02C736CF.
            sky_light: class(0x0DED_8200).unwrap_or(0),              // 0x02D46B6F.
            sky_atmosphere: class(0x0DED_8298).unwrap_or(0),         // 0x02D4386F.
            volumetric_cloud: class(0x0DED_9618).unwrap_or(0),       // 0x02D9E3BF.
            exponential_height_fog: class(0x0DED_6B28).unwrap_or(0), // 0x02C7C17F.
            post_process_volume: class(0x0DEE_A8C0).unwrap_or(0),    // 0x03436E1F.
            landscape: class(0x0DF5_49C8).unwrap_or(0),              // 0x049D0BDF.
            landscape_collision: class(0x0DF5_4540).unwrap_or(0),    // 0x049B4DE0.
            water_mesh: class(0x0DF9_7DD0).unwrap_or(0),             // 0x0710C65F.
            water_body_ocean: class(0x0DF9_66D0).unwrap_or(0),       // 0x070F1A6F.
            water_body: class(0x0DF9_67F8).unwrap_or(0),             // 0x070E536F.
            water_body_actor: class(0x0DF9_6948).unwrap_or(0),       // 0x070E0E8F.
            shooter_character: class(0x0DF8_C7D0).unwrap_or(0),      // 0x05DE704F (AShooterCharacter::Mesh1P +0x21B0).
        })
    }

    pub(super) fn is_subclass(&self, reader: &impl MemoryReader, mut class: u64, target: u64) -> bool {
        if target == 0 {
            return false;
        }
        for _ in 0..64 {
            if class == 0 {
                return false;
            }
            if class == target {
                return true;
            }
            class = match reader.read_u64(class.checked_add(SUPER_STRUCT).unwrap_or(0)) {
                Some(next) => next,
                None => return false,
            };
        }
        false
    }

    pub(super) fn is_shooter_character(&self, reader: &impl MemoryReader, class: u64) -> bool {
        self.is_subclass(reader, class, self.shooter_character)
    }

    pub(super) fn is_post_process_volume(&self, reader: &impl MemoryReader, class: u64) -> bool {
        self.is_subclass(reader, class, self.post_process_volume)
    }

    pub(super) fn is_water_body_actor(&self, reader: &impl MemoryReader, class: u64) -> bool {
        self.is_subclass(reader, class, self.water_body_actor)
    }

    pub(super) fn classify(&self, reader: &impl MemoryReader, mut class: u64) -> Option<ComponentKind> {
        for _ in 0..128 {
            match class {
                0 => break,
                cls if cls == self.ism => return Some(ComponentKind::Ism),
                cls if cls == self.statics => return Some(ComponentKind::Static),
                cls if cls == self.skeletal => return Some(ComponentKind::Skeletal),
                cls if self.directional_light != 0 && cls == self.directional_light => {
                    return Some(ComponentKind::DirectionalLight);
                }
                cls if self.sky_light != 0 && cls == self.sky_light => {
                    return Some(ComponentKind::SkyLight);
                }
                cls if cls == self.light => return Some(ComponentKind::Light),
                cls if self.sky_atmosphere != 0 && cls == self.sky_atmosphere => {
                    return Some(ComponentKind::SkyAtmosphere);
                }
                cls if self.volumetric_cloud != 0 && cls == self.volumetric_cloud => {
                    return Some(ComponentKind::VolumetricCloud);
                }
                cls if self.exponential_height_fog != 0 && cls == self.exponential_height_fog => {
                    return Some(ComponentKind::ExponentialHeightFog);
                }
                cls if self.landscape_collision != 0 && cls == self.landscape_collision => {
                    return Some(ComponentKind::LandscapeCollision);
                }
                cls if self.landscape_collision == 0 && self.landscape != 0 && cls == self.landscape => {
                    return Some(ComponentKind::Landscape);
                }
                cls if self.water_mesh != 0 && cls == self.water_mesh => {
                    return Some(ComponentKind::WaterMesh);
                }
                cls if self.water_body_ocean != 0 && cls == self.water_body_ocean => {
                    return Some(ComponentKind::WaterBodyOcean);
                }
                cls if self.water_body != 0 && cls == self.water_body => {
                    return Some(ComponentKind::WaterBody);
                }
                cls if cls == self.scene => return Some(ComponentKind::Scene),
                _ => class = reader.read_u64(class.checked_add(SUPER_STRUCT)?)?,
            }
        }
        None
    }
}

#[derive(Default)]
pub(super) struct Components {
    pub(super) statics: Vec<StaticMeshInstancePod>,
    pub(super) ism: Vec<InstancedStaticMeshBatchPod>,
    pub(super) skeletal: Vec<SkeletalMeshPod>,
    pub(super) lights: Vec<LightPod>,
    pub(super) landscapes: Vec<LandscapeTilePod>,
    pub(super) water_ocean_z: Option<f64>,
    pub(super) water_mesh_z: Option<f64>,
    pub(super) water_body_z: Option<f64>,
    pub(super) water_level_z: Option<f64>,
    pub(super) dir_light_ptrs: Vec<u64>,
    pub(super) sky_light_ptrs: Vec<u64>,
    pub(super) sky_atmosphere_ptrs: Vec<u64>,
    pub(super) volumetric_cloud_ptrs: Vec<u64>,
    pub(super) height_fog_ptrs: Vec<u64>,
    pub(super) post_process_actors: Vec<u64>,
    pub(super) scene_lighting: LiveSceneLightingPod,
}

#[derive(Default)]
pub(super) struct CachedLevel {
    pub(super) header: TArrayHeader,
    pub(super) next_actor: u32,
    pub(super) scanned: bool,
    pub(super) published: bool,
    pub(super) seen: HashSet<u64>,
    pub(super) pending: Vec<u64>,
    pub(super) components: Components,
}

#[derive(Clone, Copy)]
pub(super) enum ComponentSlot {
    Static(usize),
    Ism(usize),
    Skeletal(usize),
    Light(usize, bool),
    Landscape(usize, bool),
}

#[derive(Default)]
pub struct LiveSceneScratch {
    pub(super) scene: (u64, u64, u64),
    pub(super) active_levels: Vec<u64>,
    pub(super) levels: HashMap<u64, CachedLevel>,
    pub(super) kinds: HashMap<u64, Option<ComponentKind>>,
    pub(super) slots: HashMap<u64, ComponentSlot>,
    pub(super) components: Components,
    pub(super) previous_slots: HashMap<u64, ComponentSlot>,
    pub(super) previous_components: Components,
    pub(super) dirty: Vec<u64>,
    needs_publish: bool,
    pub(super) discovery_started: Option<Instant>,
    pub(super) discovery_cpu: Duration,
    pub warmup_ms: f64,
    pub discovery_ms: f64,
    pub topology_rebuilt: bool,
}

#[cfg(test)]
mod tests;
