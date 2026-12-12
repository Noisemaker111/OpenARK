//! `ULandscapeGrassType` / `FGrassVariety` parsing from live UE5 memory.

use super::clutter::ClutterKind;
use super::heightfield::resolve_landscape_render_component;
use super::offsets;
use crate::extract::is_valid_user_range;
use crate::live_mesh::ism::{read_fname, read_object_name};
use crate::live_mesh::ReaderExt;
use crate::{LandscapeTilePod, MemoryReader};

/// UE5 `EGrassScaling` (`0=Uniform, 1=Free, 2=LockXY`, verified in `ArkAscended.exe` @ `0x0B88CBA8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GrassScalingMode {
    Uniform = 0,
    Free = 1,
    LockXY = 2,
}

impl GrassScalingMode {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Free,
            2 => Self::LockXY,
            _ => Self::Uniform,
        }
    }
}

/// UE5 `EGrassSurfaceFilter` (`0=None, 1=UpFacing, 2=DownFacing, 3=All`, verified @ `0x0B88CB30`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GrassSurfaceFilter {
    None = 0,
    UpFacing = 1,
    DownFacing = 2,
    All = 3,
}

impl GrassSurfaceFilter {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::None,
            1 => Self::UpFacing,
            2 => Self::DownFacing,
            _ => Self::All,
        }
    }
}

/// Extracted `FGrassVariety` descriptor from a live `ULandscapeGrassType`.
#[derive(Clone, Debug, PartialEq)]
pub struct LandscapeGrassVarietyDesc {
    pub grass_type_ptr: u64,
    pub grass_type_name: String,
    pub variety_index: u32,
    pub layer_id: i32,
    pub grass_mesh_ptr: u64,
    pub grass_mesh_name: String,
    /// UE5 density in instances per 10m x 10m (`100 m^2`) tile area.
    pub grass_density: f32,
    pub use_grid: bool,
    pub placement_jitter: f32,
    pub min_draw_distance: i32,
    pub start_cull_distance: i32,
    pub end_cull_distance: i32,
    pub allowed_density_range: [f32; 2],
    pub scaling: GrassScalingMode,
    pub scale_x: [f32; 2],
    pub scale_y: [f32; 2],
    pub scale_z: [f32; 2],
    pub weight_attenuates_max_scale: bool,
    pub max_scale_weight_attenuation: f32,
    pub random_rotation: bool,
    pub align_to_surface: bool,
    pub align_to_triangle_normals: bool,
    pub cast_dynamic_shadow: bool,
    pub surface_filter: GrassSurfaceFilter,
    pub clutter_kind: ClutterKind,
}

/// Computes a safe projected-radius culling threshold (`ratio^2`) for small ground clutter
/// (pebbles, twigs, shells, grass tufts) so they remain visible up to their UE5 `EndCullDistance`
/// rather than disappearing at 11 m under the coarse foliage ratio.
#[inline]
pub fn recommended_clutter_proj_ratio_sq(mesh_radius_cm: f32, end_cull_cm: f32) -> f32 {
    if mesh_radius_cm <= 0.0 || !mesh_radius_cm.is_finite() {
        return 0.0110 * 0.0110;
    }
    // Stage V3.3: honor `end_cull_cm` up to the host clutter floor (150 m,
    // `HOST_CLUTTER_END_CULL_FLOOR_CM`) instead of clamping at 80 m — the old
    // 8_000 cm cap projected 669 shoreline pebbles at 60-150 m out of draw
    // range (`warning[W004]`) even after the host floor was raised to 150 m.
    let end = if end_cull_cm > 500.0 && end_cull_cm.is_finite() {
        end_cull_cm.min(15_000.0)
    } else {
        3_500.0
    };
    if mesh_radius_cm < 45.0 {
        // Ensure a 6 cm pebble stays visible to ~25 m and a 15 cm grass tuft to ~45 m.
        let r = (mesh_radius_cm / end).clamp(0.0015, 0.0085);
        r * r
    } else if mesh_radius_cm < 120.0 {
        // Stage 3.1: named ground clutter at/above 45 cm (driftwood, shoreline rocks,
        // grass tufts) previously fell back to the coarse `0.011^2` foliage ratio and
        // was projected-size culled well before its UE5 `EndCullDistance` (e.g. a
        // 60 cm driftwood stick vanished at ~55 m despite a 65 m end-cull). Calibrate
        // the ratio to the same radius/end curve so culling lands at `end_cull_cm`.
        let r = (mesh_radius_cm / end).clamp(0.0015, 0.0110);
        r * r
    } else {
        0.0110 * 0.0110
    }
}

/// Reads all `ULandscapeGrassType*` pointers (with their `FName` keys) from a UE5
/// `TMap<FName, ULandscapeGrassType*>` (`TSparseArray` + `TBitArray<TInlineAllocator<4>>`),
/// verified against `ULandscapeComponent::GetGrassTypesBP` (`0x049BBA46..0x049BBAD9`) and
/// `0x015A6B60`.
fn read_named_grass_types_tmap(reader: &impl MemoryReader, exe_base: u64, map_addr: u64) -> Vec<(String, u64)> {
    if !is_valid_user_range(map_addr, 0x38) {
        return Vec::new();
    }
    let Some(elements_data) = reader.read_u64(map_addr + offsets::TMAP_ELEMENTS_DATA) else {
        return Vec::new();
    };
    let Some(elements_num) = reader.read_i32(map_addr + offsets::TMAP_ELEMENTS_NUM) else {
        return Vec::new();
    };
    let Some(num_bits) = reader.read_i32(map_addr + offsets::TMAP_ALLOC_NUM_BITS) else {
        return Vec::new();
    };
    if elements_num <= 0 || num_bits <= 0 {
        return Vec::new();
    }
    let count = (elements_num as usize).min(num_bits as usize).min(256);
    if !is_valid_user_range(elements_data, count * offsets::TMAP_NAME_PTR_STRIDE as usize) {
        return Vec::new();
    }

    // Read AllocationFlags bitmask: SecondaryData (+0x20) if non-null, else InlineData (+0x10..+0x20).
    let secondary_ptr = reader.read_u64(map_addr + offsets::TMAP_ALLOC_SECONDARY).unwrap_or(0);
    let bit_words = count.div_ceil(32);
    let mut alloc_words = vec![0u32; bit_words];
    let bits_src = if secondary_ptr != 0 {
        if !is_valid_user_range(secondary_ptr, bit_words * 4) {
            return Vec::new();
        }
        secondary_ptr
    } else {
        if bit_words > 4 {
            return Vec::new();
        }
        map_addr + offsets::TMAP_ALLOC_INLINE
    };
    for (wi, slot) in alloc_words.iter_mut().enumerate() {
        *slot = reader.read_u32_le(bits_src + (wi * 4) as u64).unwrap_or(0);
    }

    let mut out = Vec::new();
    for idx in 0..count {
        let is_allocated = ((alloc_words[idx / 32] >> (idx % 32)) & 1) != 0;
        if !is_allocated {
            continue;
        }
        let elem = elements_data + (idx as u64) * offsets::TMAP_NAME_PTR_STRIDE;
        let Some(grass_ptr) = reader.read_u64(elem + offsets::TMAP_NAME_PTR_VALUE) else {
            continue;
        };
        if !is_valid_user_range(grass_ptr, 0x60) {
            continue;
        }
        let key_name = reader
            .read_i32(elem + offsets::TMAP_NAME_PTR_KEY)
            .and_then(|ci| read_fname(reader, exe_base, ci as u32))
            .or_else(|| read_object_name(reader, exe_base, grass_ptr))
            .unwrap_or_else(|| format!("GrassType_{idx}"));
        out.push((key_name, grass_ptr));
    }
    out
}

/// Parses all `FGrassVariety` descriptors from a single `ULandscapeGrassType*` (falling back
/// to the legacy single-variety properties at `+0x40..+0x59` if `GrassVarieties` is empty).
pub fn read_grass_type_varieties(
    reader: &impl MemoryReader,
    exe_base: u64,
    grass_type_ptr: u64,
    fallback_name: &str,
) -> Vec<LandscapeGrassVarietyDesc> {
    if !is_valid_user_range(grass_type_ptr, 0x60) {
        return Vec::new();
    }
    let grass_type_name = read_object_name(reader, exe_base, grass_type_ptr)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_name.to_string());
    let layer_id = reader.read_i32(grass_type_ptr + offsets::LGT_LAYER_ID).unwrap_or(0);

    let mut out = Vec::new();
    if let Some(hdr) = reader.read_tarray_header(grass_type_ptr + offsets::LGT_GRASS_VARIETIES) {
        let count = (hdr.num as usize).min(64);
        if count > 0 && is_valid_user_range(hdr.data, count * offsets::GV_STRIDE as usize) {
            for vi in 0..count {
                let base = hdr.data + (vi as u64) * offsets::GV_STRIDE;
                let grass_mesh_ptr = reader.read_u64(base + offsets::GV_GRASS_MESH).unwrap_or(0);
                let grass_mesh_name = if is_valid_user_range(grass_mesh_ptr, 0x20) {
                    read_object_name(reader, exe_base, grass_mesh_ptr).unwrap_or_default()
                } else {
                    String::new()
                };
                let d0 = reader
                    .read_f32(base + offsets::GV_GRASS_DENSITY)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let d1 = reader
                    .read_f32(base + offsets::GV_GRASS_DENSITY_QUALITY_DEFAULT)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let grass_density = d0.or(d1).unwrap_or(0.0);
                let use_grid = reader.read_u8(base + offsets::GV_USE_GRID).unwrap_or(1) != 0;
                let placement_jitter = reader
                    .read_f32(base + offsets::GV_PLACEMENT_JITTER)
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                let min_draw_distance = reader
                    .read_i32(base + offsets::GV_MIN_DRAW_DISTANCE)
                    .unwrap_or(0)
                    .max(0);
                let start_cull_distance = reader
                    .read_i32(base + offsets::GV_START_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0);
                let end_cull_distance = reader
                    .read_i32(base + offsets::GV_END_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0);

                let read_interval = |off: u64, def: [f32; 2]| -> [f32; 2] {
                    let lo = reader.read_f32(base + off).filter(|v| v.is_finite()).unwrap_or(def[0]);
                    let hi = reader
                        .read_f32(base + off + 4)
                        .filter(|v| v.is_finite())
                        .unwrap_or(def[1]);
                    if lo <= hi {
                        [lo, hi]
                    } else {
                        [hi, lo]
                    }
                };
                let allowed_density_range = read_interval(offsets::GV_ALLOWED_DENSITY_RANGE, [0.1, 1.0]);
                let scaling = GrassScalingMode::from_u8(reader.read_u8(base + offsets::GV_SCALING).unwrap_or(0));
                let scale_x = read_interval(offsets::GV_SCALE_X, [1.0, 1.0]);
                let scale_y = read_interval(offsets::GV_SCALE_Y, [1.0, 1.0]);
                let scale_z = read_interval(offsets::GV_SCALE_Z, [1.0, 1.0]);
                let weight_attenuates_max_scale = reader
                    .read_u8(base + offsets::GV_WEIGHT_ATTENUATES_MAX_SCALE)
                    .unwrap_or(0)
                    != 0;
                let max_scale_weight_attenuation = reader
                    .read_f32(base + offsets::GV_MAX_SCALE_WEIGHT_ATTENUATION)
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                let random_rotation = reader.read_u8(base + offsets::GV_RANDOM_ROTATION).unwrap_or(1) != 0;
                let align_to_surface = reader.read_u8(base + offsets::GV_ALIGN_TO_SURFACE).unwrap_or(1) != 0;
                let align_to_triangle_normals = reader
                    .read_u8(base + offsets::GV_ALIGN_TO_TRIANGLE_NORMALS)
                    .unwrap_or(0)
                    != 0;
                let cast_dynamic_shadow = reader.read_u8(base + offsets::GV_CAST_DYNAMIC_SHADOW).unwrap_or(0) != 0;
                let surface_filter =
                    GrassSurfaceFilter::from_u8(reader.read_u8(base + offsets::GV_SURFACE_FILTER).unwrap_or(3));
                let clutter_kind = ClutterKind::from_name(if !grass_mesh_name.is_empty() {
                    grass_mesh_name.as_str()
                } else {
                    grass_type_name.as_str()
                });
                out.push(LandscapeGrassVarietyDesc {
                    grass_type_ptr,
                    grass_type_name: grass_type_name.clone(),
                    variety_index: vi as u32,
                    layer_id,
                    grass_mesh_ptr,
                    grass_mesh_name,
                    grass_density,
                    use_grid,
                    placement_jitter,
                    min_draw_distance,
                    start_cull_distance,
                    end_cull_distance,
                    allowed_density_range,
                    scaling,
                    scale_x,
                    scale_y,
                    scale_z,
                    weight_attenuates_max_scale,
                    max_scale_weight_attenuation,
                    random_rotation,
                    align_to_surface,
                    align_to_triangle_normals,
                    cast_dynamic_shadow,
                    surface_filter,
                    clutter_kind,
                });
            }
        }
    }

    // Legacy single-variety fallback on ULandscapeGrassType (+0x40..+0x59).
    if out.is_empty() {
        let grass_mesh_ptr = reader
            .read_u64(grass_type_ptr + offsets::LGT_LEGACY_GRASS_MESH)
            .unwrap_or(0);
        let grass_density = reader
            .read_f32(grass_type_ptr + offsets::LGT_LEGACY_GRASS_DENSITY)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        if grass_mesh_ptr != 0 || grass_density > 0.0 {
            let grass_mesh_name = if is_valid_user_range(grass_mesh_ptr, 0x20) {
                read_object_name(reader, exe_base, grass_mesh_ptr).unwrap_or_default()
            } else {
                String::new()
            };
            let clutter_kind = ClutterKind::from_name(if !grass_mesh_name.is_empty() {
                grass_mesh_name.as_str()
            } else {
                grass_type_name.as_str()
            });
            out.push(LandscapeGrassVarietyDesc {
                grass_type_ptr,
                grass_type_name,
                variety_index: 0,
                layer_id,
                grass_mesh_ptr,
                grass_mesh_name,
                grass_density,
                use_grid: true,
                placement_jitter: reader
                    .read_f32(grass_type_ptr + offsets::LGT_LEGACY_PLACEMENT_JITTER)
                    .filter(|v| v.is_finite())
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0),
                min_draw_distance: 0,
                start_cull_distance: reader
                    .read_i32(grass_type_ptr + offsets::LGT_LEGACY_START_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0),
                end_cull_distance: reader
                    .read_i32(grass_type_ptr + offsets::LGT_LEGACY_END_CULL_DISTANCE)
                    .unwrap_or(0)
                    .max(0),
                allowed_density_range: [0.1, 1.0],
                scaling: GrassScalingMode::Uniform,
                scale_x: [1.0, 1.0],
                scale_y: [1.0, 1.0],
                scale_z: [1.0, 1.0],
                weight_attenuates_max_scale: false,
                max_scale_weight_attenuation: 1.0,
                random_rotation: reader
                    .read_u8(grass_type_ptr + offsets::LGT_LEGACY_RANDOM_ROTATION)
                    .unwrap_or(1)
                    != 0,
                align_to_surface: reader
                    .read_u8(grass_type_ptr + offsets::LGT_LEGACY_ALIGN_TO_SURFACE)
                    .unwrap_or(1)
                    != 0,
                align_to_triangle_normals: false,
                cast_dynamic_shadow: false,
                surface_filter: GrassSurfaceFilter::UpFacing,
                clutter_kind,
            });
        }
    }

    out
}

/// Extracts all `FGrassVariety` descriptors bound to a `ULandscapeComponent` via
/// `ULandscapeComponent::NamedGrassTypes` (`+0x07F0`, `TMap<FName, ULandscapeGrassType*>`).
pub fn read_landscape_grass_varieties(
    reader: &impl MemoryReader,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> Vec<LandscapeGrassVarietyDesc> {
    let Some(comp_ptr) = resolve_landscape_render_component(reader, tile) else {
        return Vec::new();
    };
    let entries = read_named_grass_types_tmap(reader, exe_base, comp_ptr + offsets::COMP_NAMED_GRASS_TYPES);
    let mut out = Vec::new();
    for (key_name, gt_ptr) in entries {
        out.extend(read_grass_type_varieties(reader, exe_base, gt_ptr, &key_name));
    }
    out
}

/// Reads the live `FLandscapeComponentGrassData::NumGrassSlices` (`ULandscapeComponent + 0x08C8 -> +0x60`,
/// verified at `0x049D06C5..0x049D06CC`), returning `None` if `GrassData` is null/unreadable.
pub fn read_landscape_grass_slice_count(reader: &impl MemoryReader, tile: &LandscapeTilePod) -> Option<i32> {
    let comp_ptr = resolve_landscape_render_component(reader, tile)?;
    let grass_data_ptr = reader.read_u64(comp_ptr + offsets::COMP_GRASS_DATA_PTR)?;
    if !is_valid_user_range(grass_data_ptr, 0x68) {
        return None;
    }
    reader.read_i32(grass_data_ptr + offsets::GRASS_DATA_SLICE_COUNT)
}
