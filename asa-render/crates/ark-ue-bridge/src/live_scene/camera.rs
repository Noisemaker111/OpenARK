//! `FSceneViewFamily` camera extraction.

use super::*;
use crate::host_abi::CameraSnapshot;
use crate::MemoryReader;

pub(super) fn read_doubles<const N: usize>(reader: &impl MemoryReader, address: u64) -> Option<[f64; N]> {
    let mut bytes = [0u8; 128];
    if !reader.read_bytes(address, bytes.get_mut(..N * 8)?) {
        return None;
    }
    let result = std::array::from_fn(|i| f64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap()));
    result.iter().all(|v| v.is_finite()).then_some(result)
}

pub(super) fn read_camera(reader: &impl MemoryReader, family: u64, scene: u64) -> Option<CameraSnapshot> {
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
