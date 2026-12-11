//! `ARKVKSP2` snapshot capture hooks on `LiveBackend` (recorded upload replay persistence).

use std::path::Path;

use crate::snapshot::{
    SavedMaterialBinding, SavedMesh, SavedSkinnedMesh, SavedTexture, SceneSnapshot, SceneSnapshotV2,
};

use super::resources::SnapshotRecorder;
use super::{LiveBackend, LiveFramePacket};

impl LiveBackend {
    pub fn enable_snapshot_capture(&mut self) {
        if self.recorder.is_none() {
            self.recorder = Some(SnapshotRecorder::default());
        }
    }

    pub fn save_snapshot(&self, packet: &LiveFramePacket, path: &Path) -> Result<(), String> {
        let Some(rec) = &self.recorder else {
            return Err("snapshot capture is not enabled".into());
        };
        let mut meshes: Vec<SavedMesh> = rec
            .meshes
            .values()
            .map(|m| SavedMesh {
                key: m.key,
                vertices: m.vertices.clone(),
                indices: m.indices.clone(),
            })
            .collect();
        meshes.sort_by_key(|m| m.key);

        let mut skinned_meshes: Vec<SavedSkinnedMesh> = rec
            .skinned_meshes
            .values()
            .map(|m| SavedSkinnedMesh {
                key: m.key,
                vertices: m.vertices.clone(),
                indices: m.indices.clone(),
            })
            .collect();
        skinned_meshes.sort_by_key(|m| m.key);

        let mut textures: Vec<SavedTexture> = rec
            .textures
            .values()
            .map(|t| SavedTexture {
                key: t.key,
                width: t.width,
                height: t.height,
                format: t.format,
                bytes: t.bytes.clone(),
            })
            .collect();
        textures.sort_by_key(|t| t.key);

        let mut landscape_weightmaps: Vec<_> = rec.landscape_weightmaps.values().cloned().collect();
        landscape_weightmaps.sort_by_key(|lw| lw.tile_mesh_key);

        let mut material_bindings: Vec<SavedMaterialBinding> = rec
            .material_bindings
            .iter()
            .map(|(&key, &binding)| SavedMaterialBinding { key, binding })
            .collect();
        material_bindings.sort_by_key(|mb| mb.key);

        let base = SceneSnapshot {
            width: self.extent.width,
            height: self.extent.height,
            meshes,
            skinned_meshes,
            textures,
            packet: LiveFramePacket {
                view_projection: packet.view_projection,
                inv_view_projection: packet.inv_view_projection,
                camera_world_z: packet.camera_world_z,
                water_level_rel_z: packet.water_level_rel_z,
                water_enabled: packet.water_enabled,
                time_seconds: packet.time_seconds,
                sun_direction: packet.sun_direction,
                sun_color: packet.sun_color,
                sun_intensity: packet.sun_intensity,
                instances: packet.instances.clone(),
                skinned_instances: packet.skinned_instances.clone(),
                bone_matrices: packet.bone_matrices.clone(),
                lights: packet.lights.clone(),
                draws: packet.draws.clone(),
                skinned_draws: packet.skinned_draws.clone(),
                landscape_draws: packet.landscape_draws.clone(),
            },
        };
        let mut snap_v2 = SceneSnapshotV2::from_v1(base);
        snap_v2.landscape_weightmaps = landscape_weightmaps;
        snap_v2.universal_materials = rec.universal_materials.clone();
        snap_v2.material_table_hash = rec.material_table_hash;
        snap_v2.material_bindings = material_bindings;
        snap_v2.frame_params = Some(self.frame_params);
        snap_v2.save_to_file(path)
    }
}
