//! `ARKVKSP2` snapshot capture hooks on `LiveBackend` (recorded upload replay persistence).

use std::path::Path;

use crate::snapshot::{write_v2_snapshot_borrowed, BorrowedSnapshotV2, SavedMaterialBinding};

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
        // Sort references only — vertex/index/texture bytes stay in the recorder and are
        // streamed straight to disk by the borrowed writer (zero heap cloning).
        let mut meshes: Vec<_> = rec.meshes.values().collect();
        meshes.sort_by_key(|m| m.key);

        let mut skinned_meshes: Vec<_> = rec.skinned_meshes.values().collect();
        skinned_meshes.sort_by_key(|m| m.key);

        let mut textures: Vec<_> = rec.textures.values().collect();
        textures.sort_by_key(|t| t.key);

        let mut landscape_weightmaps: Vec<_> = rec.landscape_weightmaps.values().collect();
        landscape_weightmaps.sort_by_key(|lw| lw.tile_mesh_key);

        // `SavedMaterialBinding` is a small `Copy` descriptor (key + binding), so this
        // collects no heap payload — unlike the mesh/texture/weightmap data above.
        let mut material_bindings: Vec<SavedMaterialBinding> = rec
            .material_bindings
            .iter()
            .map(|(&key, &binding)| SavedMaterialBinding { key, binding })
            .collect();
        material_bindings.sort_by_key(|mb| mb.key);

        let borrowed = BorrowedSnapshotV2 {
            width: self.extent.width,
            height: self.extent.height,
            meshes: &meshes,
            skinned_meshes: &skinned_meshes,
            textures: &textures,
            packet,
            materials: &[],
            nanite_meshes: &[],
            landscape_weightmaps: &landscape_weightmaps,
            clutter_batches: &[],
            slate_overlay: None,
            universal_materials: &rec.universal_materials,
            material_table_hash: rec.material_table_hash,
            material_bindings: &material_bindings,
            frame_params: Some(self.frame_params),
        };
        write_v2_snapshot_borrowed(&borrowed, path)
    }
}
