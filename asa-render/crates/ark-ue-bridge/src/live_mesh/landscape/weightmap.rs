//! `ULandscapeComponent` weightmap decoding, semantic splat packing, and
//! elevation/slope fallback weightmap synthesis.

use super::heightfield::{
    infer_mesh_grid_dims, read_pointer_tarray, resolve_landscape_render_component, transform_landscape_local_point,
};
use super::offsets;
use super::MAX_WEIGHTMAP_LAYERS;
use crate::extract::is_valid_user_range;
use crate::live_mesh::ism::{read_fname, read_object_name};
use crate::live_mesh::material_vt::{decode_mip_to_rgba8, read_texture2d_mip};
use crate::live_mesh::LandscapeMeshData;
use crate::{LandscapeTilePod, MemoryReader};

/// Semantic terrain material class derived from a `ULandscapeLayerInfoObject::LayerName`
/// so shaders and clutter rules work consistently across The Island, Scorched Earth,
/// Aberration, Extinction, and mod maps while preserving the exact UE5 layer name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LandscapeLayerKind {
    DrySand = 0,
    WetSand = 1,
    Grass = 2,
    Rock = 3,
    Dirt = 4,
    Pebbles = 5,
    Snow = 6,
    Other = 7,
}

/// Whether a landscape layer is a UE5 procedural/PCG data mask (`Data_*`,
/// `Mask_*`, `PCG_*`, `bNoWeightBlend`) rather than visual paint. Data masks
/// must stay readable via `splat0`/`splat1` (clutter rules sample e.g.
/// `Data_Wetness`) but never contribute to the visual semantic splat.
pub fn is_data_mask_layer_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("data_") || lower.starts_with("mask_") || lower.starts_with("pcg_")
}

impl LandscapeLayerKind {
    /// Classifies a UE5 layer name into a material channel; material nouns take precedence
    /// over biome prefixes so `BeachGrass`, `CliffDirt`, `MountainSnow` map cleanly.
    pub fn from_layer_name(name: &str) -> Self {
        // Data masks are not visual paint: classify as Other (see `sample_kind_weight`).
        if is_data_mask_layer_name(name) {
            return Self::Other;
        }
        let lower = name.to_ascii_lowercase();
        // Wet/tidal/submerged sand MUST be tested before dry sand.
        if lower.contains("wetsand")
            || lower.contains("wet_sand")
            || lower.contains("sand_wet")
            || lower.contains("tidal")
            || lower.contains("underwater")
            || lower.contains("seabed")
            || lower.contains("oceanfloor")
            || lower.contains("ocean_floor")
            || lower.contains("seafloor")
        {
            return Self::WetSand;
        }
        // Pebbles tested before generic rock/sand/beach: The Island's `Cliff_Talus_Gravel`
        // and `Riverbed` layers are exactly where UE5 places shoreline pebbles.
        if lower.contains("pebble")
            || lower.contains("gravel")
            || lower.contains("shingle")
            || lower.contains("cobble")
            || lower.contains("scree")
            || lower.contains("rubble")
            || lower.contains("shell")
            || lower.contains("riverbed")
            || lower.contains("talus")
        {
            return Self::Pebbles;
        }
        if lower.contains("snow")
            || lower.contains("ice")
            || lower.contains("frost")
            || lower.contains("glacier")
            || lower.contains("tundra")
        {
            return Self::Snow;
        }
        if lower.contains("grass")
            || lower.contains("meadow")
            || lower.contains("turf")
            || lower.contains("moss")
            || lower.contains("jungle")
            || lower.contains("fern")
            || lower.contains("foliage")
            || lower.contains("lawn")
        {
            return Self::Grass;
        }
        if lower.contains("dirt")
            || lower.contains("mud")
            || lower.contains("soil")
            || lower.contains("loam")
            || lower.contains("earth")
            || lower.contains("clay")
            || lower.contains("forestfloor")
            || lower.contains("forest_floor")
            || lower.contains("path")
            || lower.contains("trail")
        {
            return Self::Dirt;
        }
        if lower.contains("rock")
            || lower.contains("cliff")
            || lower.contains("stone")
            || lower.contains("crag")
            || lower.contains("slate")
            || lower.contains("granite")
            || lower.contains("boulder")
            || lower.contains("shale")
            || lower.contains("obsidian")
        {
            return Self::Rock;
        }
        if lower.contains("shoreline") || lower.contains("shore") {
            return Self::WetSand;
        }
        if lower.contains("sand") || lower.contains("beach") || lower.contains("dune") {
            return Self::DrySand;
        }
        if lower.contains("mountain") {
            return Self::Rock;
        }
        Self::Other
    }

    /// Maps the semantic layer kind into the compact 4-channel beach/island GPU blend channel:
    /// `0 = R (DrySand/Pebbles)`, `1 = G (WetSand)`, `2 = B (Grass/Dirt)`, `3 = A (Rock/Snow/Other)`.
    #[inline]
    pub const fn semantic_rgba_channel(self) -> usize {
        match self {
            Self::DrySand | Self::Pebbles => 0,
            Self::WetSand => 1,
            Self::Grass | Self::Dirt => 2,
            Self::Rock | Self::Snow | Self::Other => 3,
        }
    }
}

/// Per-layer metadata from `WeightmapLayerAllocations` / `ULandscapeLayerInfoObject`.
#[derive(Clone, Debug, PartialEq)]
pub struct WeightmapLayerInfo {
    /// Resolved `LayerName` FName (`+0x28`), or fallback `"Layer_<index>"` if GNamePool unavailable.
    pub layer_name: String,
    /// Semantic material class for cross-map shader and clutter rules.
    pub layer_kind: LandscapeLayerKind,
    /// Live `ULandscapeLayerInfoObject*` pointer.
    pub layer_info_ptr: u64,
    /// Live `UPhysicalMaterial*` pointer (`+0x30`), `0` if unset.
    pub phys_material_ptr: u64,
    /// `ULandscapeLayerInfoObject::Hardness` (`+0x38`, `[0.0, 1.0]`).
    pub hardness: f32,
    /// `ULandscapeLayerInfoObject::BlendMethod` (`+0x4C`).
    pub blend_method: u8,
    /// Source index into `ULandscapeComponent::WeightmapTextures` (`+0x7D0`).
    pub texture_index: u8,
    /// Source RGBA channel (`0 = R, 1 = G, 2 = B, 3 = A`) inside the source weightmap texture.
    pub channel: u8,
    /// Whether the source `UTexture2D` had CPU-readable mip data.
    pub source_readable: bool,
}

/// GPU-ready weightmap tile: up to 8 layers in `splat0`/`splat1` RGBA8 plus a 4-channel
/// semantic splat (`R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow`).
#[derive(Clone, Debug)]
pub struct LandscapeWeightmapTile {
    /// Live `ULandscapeComponent*` pointer from which weightmaps were extracted.
    pub landscape_component_ptr: u64,
    /// Owning `ALandscapeProxy*` pointer (`OuterPrivate +0x20`), `0` if unavailable.
    pub landscape_proxy_ptr: u64,
    /// Component `SectionBaseX` / `SectionBaseY` in landscape quad units.
    pub section_base_x: i32,
    pub section_base_y: i32,
    /// Component grid parameters (`component_size_quads = num_subsections * subsection_size_quads`).
    pub component_size_quads: u32,
    pub subsection_size_quads: u32,
    pub num_subsections: u32,
    /// Raw UE5 `WeightmapScaleBias` (`ScaleU, ScaleV, BiasU, BiasV`) and `WeightmapSubsectionOffset`.
    pub weightmap_scale_bias: [f64; 4],
    pub weightmap_subsection_offset: f32,
    /// Output splat map dimensions in texels (`width = height = component_size_quads + 1` or downsampled).
    pub width: u32,
    pub height: u32,
    /// Ordered metadata table for layers `0..layers.len()` (at most `MAX_WEIGHTMAP_LAYERS = 8`).
    pub layers: Vec<WeightmapLayerInfo>,
    /// Tightly packed `RGBA8` (`width * height * 4` bytes) holding normalized weights for layers `0..4`.
    pub splat0_rgba8: Vec<u8>,
    /// Optional RGBA8 for layers `4..8`; empty when `layers.len() <= 4`.
    pub splat1_rgba8: Vec<u8>,
    /// Semantic RGBA8 folding all layers into 4 channels, summing to 255 per texel.
    pub semantic_splat_rgba8: Vec<u8>,
    /// Number of distinct `WeightmapTextures` slots referenced by allocations.
    pub referenced_texture_count: u32,
    /// Number of referenced textures whose CPU/mip bytes were successfully decoded.
    pub readable_texture_count: u32,
    /// `true` if any texel or missing texture required fail-closed fallback normalization.
    pub used_fallback_weights: bool,
}

impl LandscapeWeightmapTile {
    /// Returns normalized weights `[f32; 8]` at integer splat texel `(x, y)` (clamped to bounds).
    pub fn weights_at_texel(&self, x: u32, y: u32) -> [f32; MAX_WEIGHTMAP_LAYERS] {
        let mut out = [0.0f32; MAX_WEIGHTMAP_LAYERS];
        if self.width == 0 || self.height == 0 {
            return out;
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        let off = (cy * self.width as usize + cx) * 4;
        if off + 4 <= self.splat0_rgba8.len() {
            for c in 0..4 {
                out[c] = f32::from(self.splat0_rgba8[off + c]) * (1.0 / 255.0);
            }
        }
        if off + 4 <= self.splat1_rgba8.len() {
            for c in 0..4 {
                out[4 + c] = f32::from(self.splat1_rgba8[off + c]) * (1.0 / 255.0);
            }
        }
        out
    }

    /// Bilinearly samples all up-to-8 normalized layer weights at normalized component UV `(u, v) in [0, 1]`.
    pub fn sample_weights_bilinear(&self, u: f32, v: f32) -> [f32; MAX_WEIGHTMAP_LAYERS] {
        if self.width == 0 || self.height == 0 {
            return [0.0; MAX_WEIGHTMAP_LAYERS];
        }
        let fx = u.clamp(0.0, 1.0) * (self.width.saturating_sub(1)) as f32;
        let fy = v.clamp(0.0, 1.0) * (self.height.saturating_sub(1)) as f32;
        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let w00 = self.weights_at_texel(x0, y0);
        let w10 = self.weights_at_texel(x1, y0);
        let w01 = self.weights_at_texel(x0, y1);
        let w11 = self.weights_at_texel(x1, y1);

        let mut out = [0.0f32; MAX_WEIGHTMAP_LAYERS];
        let a = (1.0 - tx) * (1.0 - ty);
        let b = tx * (1.0 - ty);
        let c = (1.0 - tx) * ty;
        let d = tx * ty;
        for i in 0..MAX_WEIGHTMAP_LAYERS {
            out[i] = w00[i] * a + w10[i] * b + w01[i] * c + w11[i] * d;
        }
        out
    }

    /// Bilinearly samples summed weight of layers matching `kind` at `(u, v) in [0, 1]`.
    /// `DrySand` also matches `Pebbles` (shared semantic channel `R`; The Island's
    /// beach pebbles live on `Cliff_Talus_Gravel`/`Riverbed`, not only `Beach_Sands`).
    pub fn sample_kind_weight(&self, u: f32, v: f32, kind: LandscapeLayerKind) -> f32 {
        let w = self.sample_weights_bilinear(u, v);
        let mut sum = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            if i >= MAX_WEIGHTMAP_LAYERS {
                continue;
            }
            let matches = match kind {
                LandscapeLayerKind::DrySand => {
                    layer.layer_kind == LandscapeLayerKind::DrySand || layer.layer_kind == LandscapeLayerKind::Pebbles
                }
                // The Island has no `WetSand` layer: sample the shoreline family
                // (wet sand, pebbles, wetness data) or every shoreline rule zeroes.
                LandscapeLayerKind::WetSand => {
                    layer.layer_kind == LandscapeLayerKind::WetSand
                        || layer.layer_kind == LandscapeLayerKind::Pebbles
                        || (layer.layer_kind == LandscapeLayerKind::Other
                            && layer.layer_name.to_ascii_lowercase().contains("wetness"))
                }
                _ => layer.layer_kind == kind,
            };
            if matches {
                sum += w[i];
            }
        }
        sum.clamp(0.0, 1.0)
    }

    /// Bilinearly samples a specific layer by case-insensitive exact or substring name match.
    pub fn sample_layer_weight_by_name(&self, u: f32, v: f32, layer_name: &str) -> f32 {
        let w = self.sample_weights_bilinear(u, v);
        let needle = layer_name.to_ascii_lowercase();
        let mut sum = 0.0f32;
        for (i, layer) in self.layers.iter().enumerate() {
            if i < MAX_WEIGHTMAP_LAYERS {
                let hay = layer.layer_name.to_ascii_lowercase();
                if hay == needle || hay.contains(&needle) {
                    sum += w[i];
                }
            }
        }
        sum.clamp(0.0, 1.0)
    }
}

fn read_fvector4d(reader: &impl MemoryReader, addr: u64) -> Option<[f64; 4]> {
    let mut buf = [0u8; 32];
    if !reader.read_bytes(addr, &mut buf) {
        return None;
    }
    let f = |o: usize| f64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
    let v = [f(0), f(8), f(16), f(24)];
    v.iter().all(|x| x.is_finite()).then_some(v)
}

/// Maps a component quad coordinate `(qx, qy)` (`0..=component_size_quads`) into exact
/// subsection-clamped texel coordinates `(px, py)` inside a UE5 weightmap texture of size `(tex_w, tex_h)`.
///
/// UE5 stores each subsection as `(subsection_size_quads + 1)` texels with duplicated shared
/// boundary vertices so adjacent subsections never bleed across seams. `WeightmapScaleBias`
/// encodes `(ScaleU, ScaleV, BiasU, BiasV)` with UE5's half-texel center bias (`+0.5 / tex_dim`),
/// and `WeightmapSubsectionOffset` encodes `(subsection_size_quads + 1) / tex_w`.
///
/// Returns `(px, py, sub_min_x, sub_max_x, sub_min_y, sub_max_y)` in texel-center index space
/// `[0, tex_dim - 1]`, guaranteeing bilinear taps stay strictly inside the owning subsection.
pub fn map_weightmap_subsection_texel(
    qx: f64,
    qy: f64,
    subsection_size_quads: usize,
    num_subsections: usize,
    weightmap_scale_bias: [f64; 4],
    weightmap_subsection_offset: f32,
    tex_w: usize,
    tex_h: usize,
) -> (f64, f64, usize, usize, usize, usize) {
    let sub_q = subsection_size_quads.max(1);
    let n_sub = num_subsections.max(1);
    let max_quad = (sub_q * n_sub) as f64;
    let qx = qx.clamp(0.0, max_quad);
    let qy = qy.clamp(0.0, max_quad);

    let sub_x = ((qx / sub_q as f64).floor() as usize).min(n_sub - 1);
    let sub_y = ((qy / sub_q as f64).floor() as usize).min(n_sub - 1);
    let lx = (qx - (sub_x * sub_q) as f64).clamp(0.0, sub_q as f64);
    let ly = (qy - (sub_y * sub_q) as f64).clamp(0.0, sub_q as f64);

    let [sx, sy, bx, by] = weightmap_scale_bias;
    let wf = tex_w.max(1) as f64;
    let hf = tex_h.max(1) as f64;

    let sub_verts = (sub_q + 1) as f64;
    let sub_off_u = if weightmap_subsection_offset.is_finite() && weightmap_subsection_offset > 0.0 {
        f64::from(weightmap_subsection_offset)
    } else {
        sub_verts * sx
    };
    let sub_off_v = if weightmap_subsection_offset.is_finite() && weightmap_subsection_offset > 0.0 {
        let ratio = if sx.abs() > 1e-12 { sy / sx } else { 1.0 };
        f64::from(weightmap_subsection_offset) * ratio
    } else {
        sub_verts * sy
    };

    // Detect whether BiasU/BiasV already includes UE5's +0.5/W texel-center offset.
    // Real UE5 WeightmapScaleBias.zw = (BaseTexel + 0.5) / Dim -> Bias * Dim has fract ~ 0.5.
    let bx_tex = bx * wf;
    let by_tex = by * hf;
    let half_x = if (bx_tex - bx_tex.floor() - 0.5).abs() < 0.25 {
        0.5
    } else {
        0.0
    };
    let half_y = if (by_tex - by_tex.floor() - 0.5).abs() < 0.25 {
        0.5
    } else {
        0.0
    };

    let u0 = bx + (sub_x as f64) * sub_off_u;
    let v0 = by + (sub_y as f64) * sub_off_v;
    let u1 = u0 + (sub_q as f64) * sx;
    let v1 = v0 + (sub_q as f64) * sy;

    let max_x_idx = tex_w.saturating_sub(1);
    let max_y_idx = tex_h.saturating_sub(1);

    let sub_min_x = ((u0 * wf - half_x).round() as isize).clamp(0, max_x_idx as isize) as usize;
    let sub_max_x = ((u1 * wf - half_x).round() as isize).clamp(0, max_x_idx as isize) as usize;
    let sub_min_y = ((v0 * hf - half_y).round() as isize).clamp(0, max_y_idx as isize) as usize;
    let sub_max_y = ((v1 * hf - half_y).round() as isize).clamp(0, max_y_idx as isize) as usize;

    let (min_x, max_x) = if sub_min_x <= sub_max_x {
        (sub_min_x, sub_max_x)
    } else {
        (sub_max_x, sub_min_x)
    };
    let (min_y, max_y) = if sub_min_y <= sub_max_y {
        (sub_min_y, sub_max_y)
    } else {
        (sub_max_y, sub_min_y)
    };

    let px = ((u0 + lx * sx) * wf - half_x).clamp(min_x as f64, max_x as f64);
    let py = ((v0 + ly * sy) * hf - half_y).clamp(min_y as f64, max_y as f64);

    (px, py, min_x, max_x, min_y, max_y)
}

/// Bilinearly samples a single channel (`0=R, 1=G, 2=B, 3=A`) from a decoded `RGBA8` texture
/// clamped strictly within `[min_x..=max_x] x [min_y..=max_y]` to prevent cross-subsection bleed.
#[inline]
pub(crate) fn sample_rgba8_channel_clamped(
    rgba: &[u8],
    tex_w: usize,
    channel: usize,
    px: f64,
    py: f64,
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
) -> f32 {
    let ch = channel.min(3);
    let x0 = (px.floor() as usize).clamp(min_x, max_x);
    let y0 = (py.floor() as usize).clamp(min_y, max_y);
    let x1 = (x0 + 1).min(max_x);
    let y1 = (y0 + 1).min(max_y);
    let fx = (px - x0 as f64).clamp(0.0, 1.0) as f32;
    let fy = (py - y0 as f64).clamp(0.0, 1.0) as f32;

    let at = |x: usize, y: usize| -> f32 {
        let off = (y * tex_w + x) * 4 + ch;
        rgba.get(off).copied().map(f32::from).unwrap_or(0.0) * (1.0 / 255.0)
    };
    let v00 = at(x0, y0);
    let v10 = at(x1, y0);
    let v01 = at(x0, y1);
    let v11 = at(x1, y1);

    let top = v00 + (v10 - v00) * fx;
    let bot = v01 + (v11 - v01) * fx;
    top + (bot - top) * fy
}

/// Largest-remainder quantization of normalized weights (`sum == 1.0`) into `u8` values
/// whose exact sum is `255` (zero rounding error across all active channels).
pub fn quantize_normalized_weights_u8(
    weights: &[f32; MAX_WEIGHTMAP_LAYERS],
    count: usize,
) -> [u8; MAX_WEIGHTMAP_LAYERS] {
    let n = count.clamp(1, MAX_WEIGHTMAP_LAYERS);
    let mut sum = 0.0f32;
    let mut clamped = [0.0f32; MAX_WEIGHTMAP_LAYERS];
    for i in 0..n {
        let w = if weights[i].is_finite() && weights[i] > 0.0 {
            weights[i]
        } else {
            0.0
        };
        clamped[i] = w;
        sum += w;
    }

    let mut out = [0u8; MAX_WEIGHTMAP_LAYERS];
    if sum <= 1e-8 {
        out[0] = 255;
        return out;
    }

    let mut fracs = [0.0f32; MAX_WEIGHTMAP_LAYERS];
    let mut total: u32 = 0;
    for i in 0..n {
        let scaled = (clamped[i] / sum) * 255.0;
        let floor = scaled.floor().clamp(0.0, 255.0) as u8;
        out[i] = floor;
        fracs[i] = scaled - f32::from(floor);
        total += u32::from(floor);
    }

    while total < 255 {
        let mut best_idx = 0usize;
        let mut best_frac = -1.0f32;
        for (i, &fr) in fracs.iter().enumerate().take(n) {
            if out[i] < 255 && fr > best_frac {
                best_frac = fr;
                best_idx = i;
            }
        }
        out[best_idx] += 1;
        fracs[best_idx] = -1.0;
        total += 1;
    }
    while total > 255 {
        let mut best_idx = 0usize;
        let mut best_val = 0u8;
        for (i, &val) in out.iter().enumerate().take(n) {
            if val > best_val {
                best_val = val;
                best_idx = i;
            }
        }
        out[best_idx] -= 1;
        total -= 1;
    }
    out
}

fn read_weightmap_allocations(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
    alloc_offset: u64,
    tex_array_len: usize,
) -> Vec<WeightmapLayerInfo> {
    let Some(hdr) = reader.read_tarray_header(comp_ptr + alloc_offset) else {
        return Vec::new();
    };
    let count = (hdr.num as usize).min(32);
    if count == 0 || !is_valid_user_range(hdr.data, count * offsets::WLA_STRIDE as usize) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count.min(MAX_WEIGHTMAP_LAYERS));
    for i in 0..count {
        if out.len() >= MAX_WEIGHTMAP_LAYERS {
            break;
        }
        let elem = hdr.data + (i as u64) * offsets::WLA_STRIDE;
        let layer_info_ptr = reader.read_u64(elem + offsets::WLA_LAYER_INFO).unwrap_or(0);
        let tex_idx = reader.read_u8(elem + offsets::WLA_TEXTURE_INDEX).unwrap_or(u8::MAX);
        let channel = reader.read_u8(elem + offsets::WLA_TEXTURE_CHANNEL).unwrap_or(u8::MAX);
        // UE5 uses 255 (`INDEX_NONE`) for unassigned weightmap allocations.
        if tex_idx == u8::MAX || channel > 3 || (tex_idx as usize) >= tex_array_len {
            continue;
        }

        let mut layer_name = String::new();
        let mut phys_material_ptr = 0u64;
        let mut hardness = 0.5f32;
        let mut blend_method = 0u8;

        if is_valid_user_range(layer_info_ptr, 0x58) {
            if let Some(name_idx) = reader.read_i32(layer_info_ptr + offsets::LLIO_LAYER_NAME) {
                if let Some(s) = read_fname(reader, exe_base, name_idx as u32) {
                    layer_name = s;
                }
            }
            if layer_name.is_empty() {
                if let Some(obj_name) = read_object_name(reader, exe_base, layer_info_ptr) {
                    layer_name = obj_name;
                }
            }
            phys_material_ptr = reader
                .read_u64(layer_info_ptr + offsets::LLIO_PHYS_MATERIAL)
                .unwrap_or(0);
            if let Some(h) = reader.read_f32(layer_info_ptr + offsets::LLIO_HARDNESS) {
                if h.is_finite() {
                    hardness = h.clamp(0.0, 1.0);
                }
            }
            blend_method = reader.read_u8(layer_info_ptr + offsets::LLIO_BLEND_METHOD).unwrap_or(0);
        }
        if layer_name.is_empty() {
            layer_name = format!("Layer_{i}");
        }
        let layer_kind = LandscapeLayerKind::from_layer_name(&layer_name);
        out.push(WeightmapLayerInfo {
            layer_name,
            layer_kind,
            layer_info_ptr,
            phys_material_ptr,
            hardness,
            blend_method,
            texture_index: tex_idx,
            channel,
            source_readable: false,
        });
    }
    out
}

/// Folds normalized per-layer weights into the 4 semantic channels
/// (`R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow/Other`).
/// Procedural `Data_*` mask layers are excluded and the result renormalized
/// over the visual paint layers whenever any visual weight exists, so e.g.
/// `Data_Sandiness`/`Data_Rockiness` cannot drown out hillside grass; with no
/// visual weight the data layers still fold in (fail-soft, texel sums to 1).
pub(crate) fn semantic_splat_f32(
    raw_w: &[f32; MAX_WEIGHTMAP_LAYERS],
    layers: &[WeightmapLayerInfo],
) -> [f32; MAX_WEIGHTMAP_LAYERS] {
    let mut visual_sum = 0.0f32;
    for (li, layer) in layers.iter().enumerate() {
        if li >= MAX_WEIGHTMAP_LAYERS {
            break;
        }
        if !is_data_mask_layer_name(&layer.layer_name) && raw_w[li] > 0.0 {
            visual_sum += raw_w[li];
        }
    }
    let include_data = visual_sum <= 1e-6;
    let mut sem_f = [0.0f32; MAX_WEIGHTMAP_LAYERS];
    let mut included_sum = 0.0f32;
    for (li, layer) in layers.iter().enumerate() {
        if li >= MAX_WEIGHTMAP_LAYERS {
            break;
        }
        if !include_data && is_data_mask_layer_name(&layer.layer_name) {
            continue;
        }
        sem_f[layer.layer_kind.semantic_rgba_channel()] += raw_w[li];
        included_sum += raw_w[li];
    }
    if included_sum > 1e-6 {
        for ch in sem_f.iter_mut().take(4) {
            *ch /= included_sum;
        }
    }
    sem_f
}

/// Extracts real UE 5.8.3 multi-layer weightmaps from a live `ULandscapeComponent` (or
/// `ULandscapeHeightfieldCollisionComponent` via `RenderComponentRef` at `+0x0730`).
///
/// - Reads `WeightmapLayerAllocations` (`+0x07C0`) and `WeightmapTextures` (`+0x07D0`),
///   falling back to `MobileWeightmapLayerAllocations` (`+0x08B8`) + `MobileWeightmapTextures`
///   (`+0x08A0`) when desktop arrays are empty.
/// - Resolves every `ULandscapeLayerInfoObject::LayerName` (`+0x28`) through `GNamePool` and
///   assigns a semantic `LandscapeLayerKind`.
/// - Decodes resident CPU/mip weightmap `UTexture2D` data (`RGBA8`, `BGRA8`, `BC1`, `BC3`, `BC7`,
///   `G8`, `G16`, or Virtual Texture), handles `WeightmapScaleBias` (`+0x0710`) +
///   `WeightmapSubsectionOffset` (`+0x0730`) with zero subsection-seam bleed, normalizes up to
///   8 layers so `sum == 1.0`, and packs compact GPU-ready `RGBA8` splat maps.
/// - Fails closed gracefully when weightmap textures are sparse or CPU-stripped.
pub fn read_landscape_weightmap_tile(
    reader: &impl MemoryReader,
    exe_base: u64,
    tile: &LandscapeTilePod,
) -> Option<LandscapeWeightmapTile> {
    let comp_ptr = resolve_landscape_render_component(reader, tile)?;
    read_landscape_weightmap_component(reader, exe_base, comp_ptr)
}

/// Extracts real UE 5.8.3 multi-layer weightmaps directly from a `ULandscapeComponent*`.
pub fn read_landscape_weightmap_component(
    reader: &impl MemoryReader,
    exe_base: u64,
    comp_ptr: u64,
) -> Option<LandscapeWeightmapTile> {
    if !is_valid_user_range(comp_ptr, 0x8D0) {
        return None;
    }
    let section_base_x = reader.read_i32(comp_ptr + offsets::COMP_SECTION_BASE_X)?;
    let section_base_y = reader.read_i32(comp_ptr + offsets::COMP_SECTION_BASE_Y)?;
    let comp_quads = reader.read_i32(comp_ptr + offsets::COMP_SIZE_QUADS)?;
    let sub_quads = reader.read_i32(comp_ptr + offsets::COMP_SUBSECTION_SIZE_QUADS)?;
    let num_subs = reader.read_i32(comp_ptr + offsets::COMP_NUM_SUBSECTIONS)?;
    if !(1..=512).contains(&comp_quads) || !(1..=512).contains(&sub_quads) || !(1..=4).contains(&num_subs) {
        return None;
    }
    let weightmap_scale_bias = read_fvector4d(reader, comp_ptr + offsets::COMP_WEIGHTMAP_SCALE_BIAS)?;
    let weightmap_subsection_offset = reader
        .read_f32(comp_ptr + offsets::COMP_WEIGHTMAP_SUBSECTION_OFFSET)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let landscape_proxy_ptr = reader
        .read_u64(comp_ptr + offsets::UOBJECT_OUTER_PRIVATE)
        .filter(|&p| is_valid_user_range(p, 0x6A0))
        .unwrap_or(0);

    // Desktop weightmaps first; fall back to MobileWeightmap* if desktop is absent.
    let mut tex_ptrs = read_pointer_tarray(reader, comp_ptr, offsets::COMP_WEIGHTMAP_TEXTURES, 32);
    let mut layers = read_weightmap_allocations(
        reader,
        exe_base,
        comp_ptr,
        offsets::COMP_WEIGHTMAP_LAYER_ALLOCATIONS,
        tex_ptrs.len(),
    );
    if layers.is_empty() {
        let mobile_tex = read_pointer_tarray(reader, comp_ptr, offsets::COMP_MOBILE_WEIGHTMAP_TEXTURES, 32);
        let mobile_layers = read_weightmap_allocations(
            reader,
            exe_base,
            comp_ptr,
            offsets::COMP_MOBILE_WEIGHTMAP_LAYER_ALLOCATIONS,
            mobile_tex.len(),
        );
        if !mobile_layers.is_empty() {
            tex_ptrs = mobile_tex;
            layers = mobile_layers;
        }
    }
    if layers.is_empty() {
        return None;
    }

    // Decode each referenced UTexture2D* at most once into canonical RGBA8.
    let mut decoded_textures: Vec<Option<(usize, usize, Vec<u8>)>> = vec![None; tex_ptrs.len()];
    let mut referenced_mask = 0u64;
    let mut readable_mask = 0u64;
    for layer in &mut layers {
        let idx = usize::from(layer.texture_index);
        if idx >= tex_ptrs.len() {
            continue;
        }
        let bit = 1u64 << (idx.min(63));
        if (referenced_mask & bit) == 0 {
            referenced_mask |= bit;
            let tex_ptr = tex_ptrs[idx];
            if let Some(mip) = read_texture2d_mip(reader, exe_base, tex_ptr, 2048) {
                if let Some(rgba) = decode_mip_to_rgba8(&mip) {
                    decoded_textures[idx] = Some((mip.width as usize, mip.height as usize, rgba));
                    readable_mask |= bit;
                }
            }
        }
        layer.source_readable = decoded_textures[idx].is_some();
    }

    let referenced_texture_count = referenced_mask.count_ones();
    let readable_texture_count = readable_mask.count_ones();

    let comp_q = comp_quads as usize;
    let sub_q = sub_quads as usize;
    let n_sub = num_subs as usize;
    let out_dim = comp_q + 1;
    let num_texels = out_dim * out_dim;
    let layer_count = layers.len();
    let has_splat1 = layer_count > 4;

    let mut splat0_rgba8 = vec![0u8; num_texels * 4];
    let mut splat1_rgba8 = if has_splat1 {
        vec![0u8; num_texels * 4]
    } else {
        Vec::new()
    };
    let mut semantic_splat_rgba8 = vec![0u8; num_texels * 4];
    let mut used_fallback_weights = readable_texture_count < referenced_texture_count;

    for qy in 0..out_dim {
        for qx in 0..out_dim {
            let mut raw_w = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            let mut sum = 0.0f32;
            for (li, layer) in layers.iter().enumerate() {
                if let Some((tw, th, ref rgba)) = decoded_textures[usize::from(layer.texture_index)] {
                    let (px, py, min_x, max_x, min_y, max_y) = map_weightmap_subsection_texel(
                        qx as f64,
                        qy as f64,
                        sub_q,
                        n_sub,
                        weightmap_scale_bias,
                        weightmap_subsection_offset,
                        tw,
                        th,
                    );
                    let v = sample_rgba8_channel_clamped(
                        rgba,
                        tw,
                        usize::from(layer.channel),
                        px,
                        py,
                        min_x,
                        max_x,
                        min_y,
                        max_y,
                    );
                    raw_w[li] = v;
                    sum += v;
                }
            }

            if sum <= 1e-6 {
                used_fallback_weights = true;
                raw_w[0] = 1.0;
                sum = 1.0;
            }
            for w in raw_w.iter_mut().take(layer_count) {
                *w /= sum;
            }

            let q8 = quantize_normalized_weights_u8(&raw_w, layer_count);
            let off = (qy * out_dim + qx) * 4;
            splat0_rgba8[off..off + 4].copy_from_slice(&q8[0..4]);
            if has_splat1 {
                splat1_rgba8[off..off + 4].copy_from_slice(&q8[4..8]);
            }

            // Fold visual paint layers into the 4 semantic channels
            // (R=DrySand/Pebbles, G=WetSand, B=Grass/Dirt, A=Rock/Snow);
            // `Data_*` masks stay in splat0/splat1 only (see semantic_splat_f32).
            let sem_f = semantic_splat_f32(&raw_w, &layers);
            let sem_q8 = quantize_normalized_weights_u8(&sem_f, 4);
            semantic_splat_rgba8[off..off + 4].copy_from_slice(&sem_q8[0..4]);
        }
    }

    Some(LandscapeWeightmapTile {
        landscape_component_ptr: comp_ptr,
        landscape_proxy_ptr,
        section_base_x,
        section_base_y,
        component_size_quads: comp_quads as u32,
        subsection_size_quads: sub_quads as u32,
        num_subsections: num_subs as u32,
        weightmap_scale_bias,
        weightmap_subsection_offset,
        width: out_dim as u32,
        height: out_dim as u32,
        layers,
        splat0_rgba8,
        splat1_rgba8,
        semantic_splat_rgba8,
        referenced_texture_count,
        readable_texture_count,
        used_fallback_weights,
    })
}

/// Synthesizes a physically plausible elevation/slope-driven fallback `LandscapeWeightmapTile`
/// when a `ULandscapeComponent` is unavailable or its cooked weightmaps were GPU-only.
/// Ensures smooth transitions across wet sand -> dry sand -> grass/dirt -> cliff rock.
pub fn synthesize_elevation_slope_weightmap(
    tile: &LandscapeTilePod,
    mesh: &LandscapeMeshData,
    water_level_z: f64,
) -> Option<LandscapeWeightmapTile> {
    let (nx, ny) = infer_mesh_grid_dims(mesh)?;
    let layer_defs = [
        ("DrySand", LandscapeLayerKind::DrySand),
        ("WetSand", LandscapeLayerKind::WetSand),
        ("Grass", LandscapeLayerKind::Grass),
        ("Rock", LandscapeLayerKind::Rock),
        ("Dirt", LandscapeLayerKind::Dirt),
    ];
    let layers: Vec<WeightmapLayerInfo> = layer_defs
        .iter()
        .enumerate()
        .map(|(i, &(name, kind))| WeightmapLayerInfo {
            layer_name: name.to_string(),
            layer_kind: kind,
            layer_info_ptr: 0,
            phys_material_ptr: 0,
            hardness: 0.5,
            blend_method: 0,
            texture_index: (i / 4) as u8,
            channel: (i % 4) as u8,
            source_readable: false,
        })
        .collect();

    let n = nx * ny;
    let mut splat0_rgba8 = vec![0u8; n * 4];
    let mut splat1_rgba8 = vec![0u8; n * 4];
    let mut semantic_splat_rgba8 = vec![0u8; n * 4];
    let is_chaos = tile._pad0 == 1;

    for iy in 0..ny {
        for ix in 0..nx {
            let idx = iy * nx + ix;
            let world_p = transform_landscape_local_point(tile, mesh.positions[idx], is_chaos);
            let normal = mesh.normals.get(idx).copied().unwrap_or([0.0, 0.0, 1.0]);
            let above_water_cm = (world_p[2] - water_level_z) as f32;
            let up_z = normal[2].clamp(0.0, 1.0);

            // Steep slopes become cliff rock + dirt.
            let rock_w = smoothstep(0.86, 0.62, up_z);
            let wet_w = smoothstep(220.0, 40.0, above_water_cm) * (1.0 - rock_w * 0.65);
            let sand_band =
                smoothstep(20.0, 140.0, above_water_cm) * smoothstep(1400.0, 550.0, above_water_cm) * (1.0 - rock_w);
            let grass_w = smoothstep(450.0, 1200.0, above_water_cm) * smoothstep(0.72, 0.90, up_z);
            let dirt_w =
                smoothstep(300.0, 900.0, above_water_cm) * smoothstep(0.92, 0.72, up_z) * (1.0 - rock_w * 0.5) * 0.55;

            let mut w = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            w[0] = sand_band.max(0.0);
            w[1] = wet_w.max(0.0);
            w[2] = grass_w.max(0.0);
            w[3] = rock_w.max(0.0);
            w[4] = dirt_w.max(0.0);
            let sum: f32 = w.iter().take(5).sum();
            if sum <= 1e-6 {
                w[0] = 1.0;
            } else {
                for slot in w.iter_mut().take(5) {
                    *slot /= sum;
                }
            }

            let q8 = quantize_normalized_weights_u8(&w, 5);
            let off = idx * 4;
            splat0_rgba8[off..off + 4].copy_from_slice(&q8[0..4]);
            splat1_rgba8[off..off + 4].copy_from_slice(&q8[4..8]);

            let mut sem = [0.0f32; MAX_WEIGHTMAP_LAYERS];
            sem[0] = w[0];
            sem[1] = w[1];
            sem[2] = w[2] + w[4];
            sem[3] = w[3];
            let sem_q8 = quantize_normalized_weights_u8(&sem, 4);
            semantic_splat_rgba8[off..off + 4].copy_from_slice(&sem_q8[0..4]);
        }
    }

    Some(LandscapeWeightmapTile {
        landscape_component_ptr: tile.component_ptr,
        landscape_proxy_ptr: 0,
        section_base_x: tile.section_base_x,
        section_base_y: tile.section_base_y,
        component_size_quads: tile.component_size_quads.max(1) as u32,
        subsection_size_quads: tile.subsection_size_quads.max(1) as u32,
        num_subsections: tile.num_subsections.max(1) as u32,
        weightmap_scale_bias: tile.weightmap_scale_bias,
        weightmap_subsection_offset: 0.0,
        width: nx as u32,
        height: ny as u32,
        layers,
        splat0_rgba8,
        splat1_rgba8,
        semantic_splat_rgba8,
        referenced_texture_count: 0,
        readable_texture_count: 0,
        used_fallback_weights: true,
    })
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() < 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
