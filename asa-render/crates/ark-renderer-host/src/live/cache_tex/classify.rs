//! Material name classification: wood/skin/foliage/rock heuristics,
//! warm-island rock calibration, and volume/sky detection (UE 5.8.3 names).

use ark_ue_bridge::live_mesh::material_vt::{AlbedoMipSummary, ResolvedMaterialPbr, ShadingModelKind};
use ark_ue_bridge::live_mesh::BlendModeKind;

use super::recover::RecoveredMaterialExtras;

/// Saturation-only achromatic test (any brightness level). Stage 3.1: an authored
/// mid-grey UE5 vector parameter such as `[0.8, 0.8, 0.8]` on `MI_Shared_Rocks` is
/// still neutral — it must not block warm-sandstone calibration the way the
/// near-white-only test did.
fn is_achromatic(c: [f32; 4]) -> bool {
    if !c[0].is_finite() || !c[1].is_finite() || !c[2].is_finite() {
        return false;
    }
    let max_c = c[0].max(c[1]).max(c[2]);
    let min_c = c[0].min(c[1]).min(c[2]);
    (max_c - min_c) / max_c.max(1e-4) < 0.08
}

/// Returns `true` for shared/tileable rock materials (`MI_Shared_Rocks`, `T_Rock_01_Albedo`,
/// `WorldAligned` cliff masters) whose base texture is a repeating tileable surface intended
/// for world-space triplanar mapping rather than stretched 1x cliff UVs.
pub(in super::super) fn is_tileable_world_aligned_rock_material(
    mat_name: &str,
    tex_name: &str,
    parent_names: &[String],
) -> bool {
    let m = mat_name.to_ascii_lowercase();
    let t = tex_name.to_ascii_lowercase();
    let any_parent_triplanar = parent_names.iter().any(|p| {
        let lp = p.to_ascii_lowercase();
        lp.contains("worldaligned")
            || lp.contains("world_aligned")
            || lp.contains("triplanar")
            || lp.contains("shared_rock")
            || lp.contains("sharedrock")
    });
    if any_parent_triplanar
        || m.contains("worldaligned")
        || m.contains("world_aligned")
        || m.contains("triplanar")
        || m.contains("shared_rocks")
        || m.contains("shared_beachrocks")
        || m.contains("sharedrock")
        || m.contains("inst_smallrocks")
        || m.contains("riverrocks")
    {
        return true;
    }
    t.contains("t_rock_01_albedo")
        || t.contains("t_rock_02_albedo")
        || t.contains("t_rock_03_albedo")
        || t.contains("t_tiledrock")
}

/// Returns `true` when a material represents warm sunlit Island cliffs/boulders/sandstone
/// (excluding snow/ice/volcanic/obsidian/metal/crystal/coral/ruin surfaces, and underwater
/// surfaces other than the named coastal boulders `UnderWaterRock_*` / `CoastalRock_*`).
pub(in super::super) fn is_warm_island_rock_material(mat_name: &str, tex_name: &str, parent_names: &[String]) -> bool {
    let mut combined = mat_name.to_ascii_lowercase();
    combined.push(' ');
    combined.push_str(&tex_name.to_ascii_lowercase());
    for p in parent_names {
        combined.push(' ');
        combined.push_str(&p.to_ascii_lowercase());
    }
    // Coastal beach boulders (`UnderWaterRock_01` at the Island shoreline) are warm
    // sunlit rock despite the `UnderWater` prefix; only the underwater/ocean exclusions
    // are waived for them — snow/coral/etc. below still reject.
    let is_coastal_warm_rock = combined.contains("underwaterrock")
        || combined.contains("underwater_rock")
        || combined.contains("coastalrock")
        || combined.contains("coastal_rock")
        || combined.contains("rock_0");
    for exclude in [
        "snow",
        "ice",
        "glacier",
        "frost",
        "lava",
        "magma",
        "volcan",
        "obsidian",
        "basalt",
        "ash",
        "charcoal",
        "cave",
        "underwater",
        "ocean",
        "coral",
        "metal",
        "iron",
        "crystal",
        "element",
        "tek",
        "obelisk",
        "boss",
        "ruin",
        "marble",
        "concrete",
        "brick",
        "chalk",
    ] {
        if is_coastal_warm_rock && (exclude == "underwater" || exclude == "ocean") {
            continue;
        }
        if combined.contains(exclude) {
            return false;
        }
    }
    combined.contains("underwaterrock")
        || combined.contains("underwater_rock")
        || combined.contains("coastalrock")
        || combined.contains("coastal_rock")
        || combined.contains("rock_0")
        || combined.contains("shared_rocks")
        || combined.contains("beachrocks")
        || combined.contains("smallrocks")
        || combined.contains("riverrocks")
        || combined.contains("t_rock_01_albedo")
        || combined.contains("t_rock_02_albedo")
        || combined.contains("t_rock_03_albedo")
        || combined.contains("t_tiledrock")
        || combined.contains("sandstone")
        || combined.contains("cliff")
        || combined.contains("boulder")
}

/// Calibrated linear warm sandstone tint for achromatic tileable Island rock bases
/// (`T_Rock_01_Albedo` on `MI_Shared_Rocks`) when UE5's material graph computes its warm
/// world-space blend in shader nodes rather than exposing a chromatic `FVectorParameterValue`.
pub(in super::super) const WARM_ISLAND_SANDSTONE_TINT: [f32; 4] = [1.0, 0.72, 0.42, 1.0];

/// Applies [`WARM_ISLAND_SANDSTONE_TINT`] ONLY when:
/// - the material is a warm Island rock surface (`MI_Shared_Rocks` / `T_Rock_01_Albedo`),
/// - no chromatic UE5 vector tint was authored (either `None` or near-white `[1, 1, 1]`), and
/// - the decoded albedo mip is achromatic grey (`saturation < 0.16`, `mean_luma >= 0.18`).
///
/// Explicitly preserves any chromatic tint authored in UE5 `VectorParameterValues` and never
/// alters already-warm sandstone textures or non-rock materials.
pub(in super::super) fn maybe_calibrate_neutral_rock_tint(
    resolved: &mut ResolvedMaterialPbr,
    extras: &RecoveredMaterialExtras,
    is_foliage: bool,
    is_obelisk: bool,
    albedo_summary: Option<AlbedoMipSummary>,
) -> bool {
    if is_foliage || is_obelisk {
        return false;
    }
    if !is_warm_island_rock_material(
        &resolved.base.material_name,
        &resolved.base.texture_name,
        &extras.parent_names,
    ) {
        return false;
    }
    let tint_is_neutral =
        resolved.color_tint.is_none_or(is_achromatic) && resolved.base.base_color.is_none_or(is_achromatic);
    if !tint_is_neutral {
        return false;
    }
    let albedo_is_neutral_grey = albedo_summary.is_some_and(|s| {
        let luma = 0.299 * s.mean_rgb[0] + 0.587 * s.mean_rgb[1] + 0.114 * s.mean_rgb[2];
        s.saturation < 0.16 && luma >= 0.18
    });
    if !albedo_is_neutral_grey {
        return false;
    }
    resolved.color_tint = Some(WARM_ISLAND_SANDSTONE_TINT);
    true
}

pub(super) fn is_solid_wood_material_name(lower: &str) -> bool {
    let has_wood = lower.contains("cut_surface")
        || lower.contains("cutsurface")
        || lower.contains("bark")
        || lower.contains("trunk")
        || lower.contains("stump")
        || lower.contains("wood")
        || lower.contains("log")
        || lower.contains("root")
        || lower.contains("stem");
    if !has_wood {
        return false;
    }
    // UE5's `FoliageInteraction` (dino-walk bend) rides on wood/trunk masters
    // (`MI_cut_surface_FoliageInteraction`); it is not leaf material, so strip
    // it before the foliage rejection below.
    let without_interaction = lower
        .replace("foliageinteraction", "")
        .replace("foliage_interaction", "");
    !(lower.contains("leaf")
        || lower.contains("leaves")
        || lower.contains("frond")
        || without_interaction.contains("foliage")
        || lower.contains("needle")
        || lower.contains("canopy")
        || lower.contains("bush")
        || lower.contains("grass")
        || lower.contains("fern"))
}

/// Returns `true` for character/skin/dino surfaces (`MID_Human_Female_FPV_*`,
/// `Female_Underwear_MIC`, `MI_EyeRefractive_*`, saddles/armor/clothing) whose
/// `Masked` blend or `TwoSidedFoliage` shading model must never promote them to
/// foliage leaf shading. `lower` must already be ASCII-lowercased (matching
/// [`is_solid_wood_material_name`]).
pub(super) fn is_character_or_skin_material_name(lower: &str) -> bool {
    // `eyebright` is a plant name, not an eye; strip it before the `eye` check.
    let without_eyebright = lower.replace("eyebright", "");
    for kw in [
        "human",
        "fpv",
        "skin",
        "facial",
        "character",
        "underwear",
        "implant",
        "hair",
        "dino",
        "saddle",
        "armor",
        "cloth",
        "player",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    without_eyebright.contains("eye")
}

pub(super) fn classify_material_flags(resolved: &ResolvedMaterialPbr) -> (bool, bool, bool) {
    let lower_mat = resolved.base.material_name.to_ascii_lowercase();
    let lower_tex = resolved.base.texture_name.to_ascii_lowercase();
    let skip_material = resolved.base.blend_mode == BlendModeKind::Translucent
        || is_volume_or_sky_name(&lower_mat)
        || is_volume_or_sky_name(&lower_tex);
    let solid_wood =
        is_solid_wood_material_name(&lower_mat) || (lower_mat.is_empty() && is_solid_wood_material_name(&lower_tex));
    // Character/skin/dino surfaces (1P hands, eyes, underwear, implants) are
    // often `Masked` and sometimes borrow the `TwoSidedFoliage` shading model;
    // that must never give them two-sided backlit leaf shading / canopy normals.
    let character_surface =
        is_character_or_skin_material_name(&lower_mat) || is_character_or_skin_material_name(&lower_tex);
    let is_non_foliage_surface =
        solid_wood || character_surface || resolved.shading_model == ShadingModelKind::Subsurface;
    // Solid wood, character/skin, and `Subsurface` (skin SSS, not leaf SSS) never
    // take the foliage leaf tint or SSS, even when Masked / TwoSidedFoliage lends
    // it foliage signals. `Masked` still preserves alpha-masking via blend_mode;
    // it just must not set `is_foliage` for these surfaces.
    let is_foliage = !character_surface
        && !solid_wood
        && !(is_non_foliage_surface && resolved.shading_model != ShadingModelKind::TwoSidedFoliage)
        && (resolved.shading_model == ShadingModelKind::TwoSidedFoliage
            || resolved.base.blend_mode == BlendModeKind::Masked
            || is_foliage_keyword(&lower_mat)
            || is_foliage_keyword(&lower_tex));
    let is_obelisk = lower_mat.contains("obelisk") || lower_tex.contains("obelisk");
    (skip_material, is_foliage, is_obelisk)
}

pub(in super::super) fn is_cut_surface_material_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("cut_surface")
        || lower.contains("cutsurface")
        || lower.contains("stumpcap")
        || lower.contains("stump_cap")
        || lower.contains("trunk_cap")
        || lower.contains("bark_cap")
}

pub(in super::super) fn is_volume_or_sky_name(lower: &str) -> bool {
    for kw in [
        "skysphere",
        "sky_sphere",
        "skydome",
        "sky_dome",
        "skybox",
        "sky_box",
        "volumetriccloud",
        "cloudvolume",
        "heightfog",
        "fogsheet",
        "fog_sheet",
        "godray",
        "lightshaft",
        "blockingvolume",
        "collision",
        "trigger",
        "postprocess",
        "waterbody",
        "watermesh",
        "oceanplane",
        "ocean_plane",
        "water_plane",
        "waterplane",
        "riverspline",
        "river_water",
        "water_river",
        "spline",
        "shoreline_foam",
        "foam_decal",
        "worldbounds",
        "killz",
        "decal",
        "caustic",
        "dome_sky",
        "atmosphere",
        "proxy",
        "blocker",
        "navmesh",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

pub(in super::super) fn is_foliage_keyword(lower: &str) -> bool {
    for kw in [
        "leaf", "leaves", "frond", "foliage", "fern", "bush", "grass", "canopy", "palm", "vine", "ivy", "shrub",
        "weed", "hedge", "plant", "reed", "kelp", "seaweed", "branch", "needle", "tree", "jungle", "flora", "clover",
        "moss", "bamboo",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}
