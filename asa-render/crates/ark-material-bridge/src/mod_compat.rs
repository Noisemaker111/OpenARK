//! Black-Box Material & Workshop Mod Compatibility Harness.
//!
//! Defines **26 diverse UE5 material archetypes** (18 base-game / DLC UE5 patterns +
//! 8 completely synthetic unseen Workshop mod materials with unconventional parameter names
//! and adversarial inputs) and proves:
//! - 100% deterministic classification (independent of parameter input order)
//! - Zero panics, zero NaN/Inf GPU scalars
//! - Exact 7-channel texture routing (`Albedo`, `Normal`, `ORM`, `Emissive`, `Subsurface`,
//!   `DetailNormal`, `AlphaMask`)
//! - Exact `OrmChannelSwizzle`, `MaterialFeatureFlags`, and parent-chain child shadowing

use crate::classifier::{translate_material, TranslatedMaterial};
use crate::descriptor::{MaterialFeatureFlags, OrmChannelSwizzle};
const ALPHA_MASKED: MaterialFeatureFlags = MaterialFeatureFlags::ALPHA_MASKED;
const ALPHA_TO_COVERAGE: MaterialFeatureFlags = MaterialFeatureFlags::ALPHA_TO_COVERAGE;
const CLEAR_COAT: MaterialFeatureFlags = MaterialFeatureFlags::CLEAR_COAT;
const DETAIL_NORMAL: MaterialFeatureFlags = MaterialFeatureFlags::DETAIL_NORMAL;
const DETAIL_NORMAL_IS_BC5: MaterialFeatureFlags = MaterialFeatureFlags::DETAIL_NORMAL_IS_BC5;
const HAS_ALBEDO_TEX: MaterialFeatureFlags = MaterialFeatureFlags::HAS_ALBEDO_TEX;
const HAS_ALPHA_MASK_TEX: MaterialFeatureFlags = MaterialFeatureFlags::HAS_ALPHA_MASK_TEX;
const HAS_EMISSIVE_TEX: MaterialFeatureFlags = MaterialFeatureFlags::HAS_EMISSIVE_TEX;
const HAS_NORMAL_TEX: MaterialFeatureFlags = MaterialFeatureFlags::HAS_NORMAL_TEX;
const HAS_ORM_TEX: MaterialFeatureFlags = MaterialFeatureFlags::HAS_ORM_TEX;
const HAS_SUBSURFACE: MaterialFeatureFlags = MaterialFeatureFlags::HAS_SUBSURFACE;
const HAS_SUBSURFACE_TEX: MaterialFeatureFlags = MaterialFeatureFlags::HAS_SUBSURFACE_TEX;
const NORMAL_IS_BC5: MaterialFeatureFlags = MaterialFeatureFlags::NORMAL_IS_BC5;
const TRANSLUCENT: MaterialFeatureFlags = MaterialFeatureFlags::TRANSLUCENT;
const TRIPLANAR_WORLD_ALIGNED: MaterialFeatureFlags = MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED;
const TWO_SIDED_FOLIAGE: MaterialFeatureFlags = MaterialFeatureFlags::TWO_SIDED_FOLIAGE;
const UNLIT: MaterialFeatureFlags = MaterialFeatureFlags::UNLIT;
const WETNESS_RESPONSE: MaterialFeatureFlags = MaterialFeatureFlags::WETNESS_RESPONSE;
const WIND_WPO: MaterialFeatureFlags = MaterialFeatureFlags::WIND_WPO;
use crate::schema::{
    RawUeMaterialSnapshot, TextureCompression, TexturePixelFormat, TextureSlot, UeBlendMode, UeShadingModel,
};

/// Single test archetype in the black-box compatibility harness.
#[derive(Clone, Debug)]
pub struct MaterialArchetypeCase {
    pub id: &'static str,
    pub is_synthetic_workshop_mod: bool,
    pub snapshot: RawUeMaterialSnapshot,
    pub expect_albedo_id: Option<u64>,
    pub expect_normal_id: Option<u64>,
    pub expect_orm_id: Option<u64>,
    pub expect_emissive_id: Option<u64>,
    pub expect_subsurface_id: Option<u64>,
    pub expect_detail_normal_id: Option<u64>,
    pub expect_alpha_mask_id: Option<u64>,
    pub expect_orm_swizzle: Option<OrmChannelSwizzle>,
    pub required_flags: MaterialFeatureFlags,
    pub forbidden_flags: MaterialFeatureFlags,
}

/// Summary report produced by running the full black-box compatibility corpus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatSuiteReport {
    pub total_archetypes: usize,
    pub workshop_mod_archetypes: usize,
    pub passed: usize,
    pub failures: Vec<String>,
}

impl CompatSuiteReport {
    pub fn is_all_green(&self) -> bool {
        self.failures.is_empty() && self.passed == self.total_archetypes
    }
}

fn tex(param: &str, asset: &str, id: u64, fmt: TexturePixelFormat, srgb: Option<bool>) -> TextureSlot {
    TextureSlot::new(param, asset, id, fmt, srgb, 1024, 1024)
}

/// Bc7 sRGB albedo / Bc5 linear normal / Bc1 linear masked ORM / Bc1 sRGB emissive shortcuts.
fn alb(param: &str, asset: &str, id: u64) -> TextureSlot {
    tex(param, asset, id, TexturePixelFormat::Bc7, Some(true))
}

fn nrm(param: &str, asset: &str, id: u64) -> TextureSlot {
    tex(param, asset, id, TexturePixelFormat::Bc5, Some(false))
}

fn orm(param: &str, asset: &str, id: u64) -> TextureSlot {
    tex(param, asset, id, TexturePixelFormat::Bc1, Some(false)).with_compression(TextureCompression::Masks)
}

fn glow(param: &str, asset: &str, id: u64) -> TextureSlot {
    tex(param, asset, id, TexturePixelFormat::Bc1, Some(true))
}

fn fl(flags: &[MaterialFeatureFlags]) -> MaterialFeatureFlags {
    flags.iter().fold(MaterialFeatureFlags::NONE, |acc, f| acc.union(*f))
}

/// Builds one archetype case from the 7 expected channel ids
/// ([albedo, normal, orm, emissive, subsurface, detail_normal, alpha_mask]).
#[allow(clippy::too_many_arguments)]
fn archetype_case(
    id: &'static str,
    is_synthetic_workshop_mod: bool,
    snapshot: RawUeMaterialSnapshot,
    expects: [Option<u64>; 7],
    expect_orm_swizzle: Option<OrmChannelSwizzle>,
    required_flags: MaterialFeatureFlags,
    forbidden_flags: MaterialFeatureFlags,
) -> MaterialArchetypeCase {
    let [albedo, normal, orm, emissive, subsurface, detail_normal, alpha_mask] = expects;
    MaterialArchetypeCase {
        id,
        is_synthetic_workshop_mod,
        snapshot,
        expect_albedo_id: albedo,
        expect_normal_id: normal,
        expect_orm_id: orm,
        expect_emissive_id: emissive,
        expect_subsurface_id: subsurface,
        expect_detail_normal_id: detail_normal,
        expect_alpha_mask_id: alpha_mask,
        expect_orm_swizzle,
        required_flags,
        forbidden_flags,
    }
}

/// Returns all 26 black-box material archetypes (18 ARK/UE5 + 8 unseen Workshop mods).
pub fn build_archetype_corpus() -> Vec<MaterialArchetypeCase> {
    vec![
        // 1. Tropical Palm Frond (TwoSidedFoliage + Masked + FoliageTint + WindWPO + ORM)
        archetype_case(
            "ase_asa_tropical_palm_frond",
            false,
            RawUeMaterialSnapshot::new("MI_Island_PalmFrond_01")
                .with_id(0x1001)
                .with_parent_chain(["MI_Foliage_Tropical_Parent", "M_Foliage_Master"])
                .with_blend_mode(UeBlendMode::Masked)
                .with_shading_model(UeShadingModel::TwoSidedFoliage)
                .with_two_sided(true)
                .with_opacity_mask_clip(0.38)
                .with_vector("FoliageTint", [0.42, 0.78, 0.24, 1.0])
                .with_vector("SubsurfaceColor", [0.55, 0.82, 0.20, 1.0])
                .with_scalar("SubsurfaceIntensity", 0.72)
                .with_scalar("WindIntensity", 0.35)
                .with_texture(alb(
                    "BaseColor",
                    "/Game/Environment/Foliage/T_PalmFrond_BC.T_PalmFrond_BC",
                    101,
                ))
                .with_texture(nrm(
                    "NormalMap",
                    "/Game/Environment/Foliage/T_PalmFrond_N.T_PalmFrond_N",
                    102,
                ))
                .with_texture(orm(
                    "ORM",
                    "/Game/Environment/Foliage/T_PalmFrond_ORM.T_PalmFrond_ORM",
                    103,
                )),
            [Some(101), Some(102), Some(103), None, None, None, None],
            Some(OrmChannelSwizzle::Orm),
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_NORMAL_TEX,
                NORMAL_IS_BC5,
                HAS_ORM_TEX,
                TWO_SIDED_FOLIAGE,
                HAS_SUBSURFACE,
                ALPHA_MASKED,
                ALPHA_TO_COVERAGE,
                WIND_WPO,
            ]),
            fl(&[UNLIT, TRIPLANAR_WORLD_ALIGNED]),
        ),
        // 2. Island Cliff Rock (Triplanar + Megascans ORD + DetailNormal)
        archetype_case(
            "island_cliff_triplanar_ord",
            false,
            RawUeMaterialSnapshot::new("MI_Cliff_Granite_03")
                .with_id(0x1002)
                .with_parent_chain(["M_Rock_WorldAligned_Master"])
                .with_switch("UseWorldAligned", true)
                .with_scalar("WorldScale", 400.0)
                .with_scalar("DetailNormalStrength", 0.65)
                .with_scalar("DetailTiling", 12.0)
                .with_texture(alb("Albedo", "/Game/Rocks/T_Granite_D.T_Granite_D", 201))
                .with_texture(nrm("Normal", "/Game/Rocks/T_Granite_N.T_Granite_N", 202))
                .with_texture(orm("ORD_Map", "/Game/Rocks/T_Granite_ORD.T_Granite_ORD", 203))
                .with_texture(nrm(
                    "DetailNormal",
                    "/Game/Rocks/T_MicroRock_Detail_N.T_MicroRock_Detail_N",
                    204,
                )),
            [Some(201), Some(202), Some(203), None, None, Some(204), None],
            Some(OrmChannelSwizzle::Ord),
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_NORMAL_TEX,
                HAS_ORM_TEX,
                DETAIL_NORMAL,
                DETAIL_NORMAL_IS_BC5,
                TRIPLANAR_WORLD_ALIGNED,
            ]),
            fl(&[TWO_SIDED_FOLIAGE, WIND_WPO]),
        ),
        // 3. Tek Obelisk / Tek Structure (High metallic + HDR Emissive boost)
        archetype_case(
            "tek_obelisk_emissive_hdr",
            false,
            RawUeMaterialSnapshot::new("MI_Tek_Obelisk_Blue")
                .with_id(0x1003)
                .with_parent_chain(["M_Tek_Structure_Master"])
                .with_scalar("Metallic", 0.92)
                .with_scalar("Roughness", 0.24)
                .with_scalar("EmissiveIntensity", 14.5)
                .with_vector("EmissiveColor", [0.15, 0.72, 1.0, 1.0])
                .with_texture(tex("Diffuse", "T_TekWall_D", 301, TexturePixelFormat::Bc7, Some(true)))
                .with_texture(tex("Normal", "T_TekWall_N", 302, TexturePixelFormat::Bc5, Some(false)))
                .with_texture(
                    tex("ORM", "T_TekWall_ORM", 303, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                )
                .with_texture(glow("EmissiveMap", "T_TekWall_E", 304)),
            [Some(301), Some(302), Some(303), Some(304), None, None, None],
            Some(OrmChannelSwizzle::Orm),
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, HAS_ORM_TEX, HAS_EMISSIVE_TEX]),
            fl(&[UNLIT, ALPHA_MASKED]),
        ),
        // 4. Dinosaur Skin (Subsurface + Micro-scale DetailNormal + SSS mask)
        archetype_case(
            "dino_rex_skin_subsurface",
            false,
            RawUeMaterialSnapshot::new("MI_Rex_Body_Skin")
                .with_id(0x1004)
                .with_parent_chain(["M_Dino_Master"])
                .with_shading_model(UeShadingModel::Subsurface)
                .with_vector("SubsurfaceColor", [0.75, 0.28, 0.18, 1.0])
                .with_scalar("SSSIntensity", 0.45)
                .with_texture(alb("BaseColor", "T_Rex_Albedo", 401))
                .with_texture(tex("Normal", "T_Rex_NRM", 402, TexturePixelFormat::Bc5, Some(false)))
                .with_texture(
                    tex("ORM", "T_Rex_ORM", 403, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                )
                .with_texture(glow("SubsurfaceMap", "T_Rex_SSS", 404))
                .with_texture(nrm("MicroNormal", "T_DinoScales_Micro_N", 405)),
            [Some(401), Some(402), Some(403), None, Some(404), Some(405), None],
            Some(OrmChannelSwizzle::Orm),
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_NORMAL_TEX,
                HAS_ORM_TEX,
                HAS_SUBSURFACE,
                HAS_SUBSURFACE_TEX,
                DETAIL_NORMAL,
            ]),
            fl(&[TWO_SIDED_FOLIAGE]),
        ),
        // 5. Multi-Layer Virtual Texture Rock (VT layers auto-route layer 1 BC5 normal + layer 2 ORM)
        archetype_case(
            "multilayer_vt_auto_route",
            false,
            RawUeMaterialSnapshot::new("MI_Landscape_VT_Cliff")
                .with_id(0x1005)
                .with_parent_chain(["M_VT_Master"])
                .with_texture(alb("BaseColor", "VT_IslandRock_BC", 501).with_virtual_texture(vec![
                    TexturePixelFormat::Bc7,
                    TexturePixelFormat::Bc5,
                    TexturePixelFormat::Bc1,
                ])),
            [Some(501), Some(501), Some(501), None, None, None, None],
            Some(OrmChannelSwizzle::Orm),
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, NORMAL_IS_BC5, HAS_ORM_TEX]),
            fl(&[HAS_EMISSIVE_TEX]),
        ),
        // 6. Clear-Coat Obsidian / Wet Chitin
        archetype_case(
            "clear_coat_wet_obsidian",
            false,
            RawUeMaterialSnapshot::new("MI_Obsidian_Node")
                .with_id(0x1006)
                .with_shading_model(UeShadingModel::ClearCoat)
                .with_switch("EnableWetness", true)
                .with_scalar("ClearCoat", 0.85)
                .with_scalar("ClearCoatRoughness", 0.08)
                .with_texture(tex("Albedo", "T_Obsidian_D", 601, TexturePixelFormat::Bc7, Some(true)))
                .with_texture(tex("Normal", "T_Obsidian_N", 602, TexturePixelFormat::Bc5, Some(false))),
            [Some(601), Some(602), None, None, None, None, None],
            None,
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, CLEAR_COAT, WETNESS_RESPONSE]),
            fl(&[UNLIT]),
        ),
        // 7. Unlit Energy Barrier / Hologram (Additive + Unlit)
        archetype_case(
            "unlit_additive_hologram",
            false,
            RawUeMaterialSnapshot::new("MI_TekForcefield_Holo")
                .with_id(0x1007)
                .with_blend_mode(UeBlendMode::Additive)
                .with_shading_model(UeShadingModel::Unlit)
                .with_vector("EmissiveColor", [0.1, 0.85, 1.0, 1.0])
                .with_scalar("EmissivePower", 6.0)
                .with_texture(alb("Emissive", "T_HoloHex_Emissive", 701)),
            [None, None, None, Some(701), None, None, None],
            None,
            fl(&[UNLIT, TRANSLUCENT, HAS_EMISSIVE_TEX]),
            fl(&[ALPHA_MASKED]),
        ),
        // 8. Beach Sand (WetnessResponse + high roughness)
        archetype_case(
            "beach_sand_wetness",
            false,
            RawUeMaterialSnapshot::new("MI_Beach_Sand_Shore")
                .with_id(0x1008)
                .with_scalar("Roughness", 0.91)
                .with_scalar("RainWetness", 0.80)
                .with_texture(alb("BaseColor", "T_BeachSand_BC", 801))
                .with_texture(nrm("Normal", "T_BeachSand_N", 802))
                .with_texture(
                    tex("ORM", "T_BeachSand_ORM", 803, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            [Some(801), Some(802), Some(803), None, None, None, None],
            Some(OrmChannelSwizzle::Orm),
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, HAS_ORM_TEX, WETNESS_RESPONSE]),
            fl(&[TWO_SIDED_FOLIAGE]),
        ),
        // 9. Deep Parent-Chain Child Shadowing (child overrides parent textures/scalars & gates UseEmissive=false)
        archetype_case(
            "parent_chain_child_shadowing",
            false,
            RawUeMaterialSnapshot::new("MI_StoneWall_Child")
                .with_id(0x1009)
                .with_parent_chain(["MI_StoneWall_Parent", "M_Structure_Master"])
                .with_switch_at_depth("UseEmissive", false, 0)
                .with_switch_at_depth("UseEmissive", true, 1)
                .with_scalar_at_depth("Roughness", 0.72, 0)
                .with_scalar_at_depth("Roughness", 0.20, 1)
                .with_texture(
                    tex("BaseColor", "T_ChildStone_BC", 901, TexturePixelFormat::Bc7, Some(true)).with_depth(0),
                )
                .with_texture(alb("BaseColor", "T_ParentBrick_BC", 999).with_depth(1))
                .with_texture(tex("Normal", "T_ParentBrick_N", 902, TexturePixelFormat::Bc5, Some(false)).with_depth(1))
                .with_texture(
                    tex("Emissive", "T_MasterGlow_E", 998, TexturePixelFormat::Bc1, Some(true)).with_depth(2),
                ),
            [Some(901), Some(902), None, None, None, None, None],
            None,
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX]),
            fl(&[HAS_EMISSIVE_TEX]),
        ),
        // 10. UE 5.8 DoubleVector Parameter Material
        archetype_case(
            "ue58_double_vector_tint",
            false,
            RawUeMaterialSnapshot::new("MI_MetalCrate_UE58")
                .with_id(0x100A)
                .with_double_vector("BaseColorTint", [0.82, 0.55, 0.25, 1.0])
                .with_double_vector("EmissiveColor", [1.0, 0.4, 0.05, 1.0])
                .with_scalar("EmissiveIntensity", 3.5)
                .with_texture(tex("Albedo", "T_Crate_D", 1001, TexturePixelFormat::Bc7, Some(true))),
            [Some(1001), None, None, None, None, None, None],
            None,
            fl(&[HAS_ALBEDO_TEX]),
            fl(&[UNLIT]),
        ),
        // 11. Single-Channel BC4 Roughness-Only Prop
        archetype_case(
            "single_channel_bc4_roughness",
            false,
            RawUeMaterialSnapshot::new("MI_WoodPlank_BC4")
                .with_id(0x100B)
                .with_texture(alb("Diffuse", "T_WoodPlank_D", 1101))
                .with_texture(tex(
                    "RoughnessMap",
                    "T_WoodPlank_R",
                    1102,
                    TexturePixelFormat::Bc4,
                    Some(false),
                )),
            [Some(1101), None, Some(1102), None, None, None, None],
            Some(OrmChannelSwizzle::SingleChannelRoughness),
            fl(&[HAS_ALBEDO_TEX, HAS_ORM_TEX]),
            fl(&[HAS_NORMAL_TEX]),
        ),
        // 12. MRAO Packed Armor Material
        archetype_case(
            "mrao_packed_armor",
            false,
            RawUeMaterialSnapshot::new("MI_FlakArmor_Chest")
                .with_id(0x100C)
                .with_texture(alb("BaseColor", "T_Flak_Alb", 1201))
                .with_texture(tex("Normal", "T_Flak_NRM", 1202, TexturePixelFormat::Bc5, Some(false)))
                .with_texture(
                    tex("MRAO_Map", "T_Flak_MRAO", 1203, TexturePixelFormat::Bc7, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            [Some(1201), Some(1202), Some(1203), None, None, None, None],
            Some(OrmChannelSwizzle::Mrao),
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, HAS_ORM_TEX]),
            fl(&[ALPHA_MASKED]),
        ),
        // 13. RMA / RMO Packed Weapon Material
        archetype_case(
            "rma_packed_rifle",
            false,
            RawUeMaterialSnapshot::new("MI_FabricatedRifle")
                .with_id(0x100D)
                .with_texture(tex("Albedo", "T_Rifle_BC", 1301, TexturePixelFormat::Bc7, Some(true)))
                .with_texture(tex("Normal", "T_Rifle_N", 1302, TexturePixelFormat::Bc5, Some(false)))
                .with_texture(
                    tex("PackedMap", "T_Rifle_RMA", 1303, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            [Some(1301), Some(1302), Some(1303), None, None, None, None],
            Some(OrmChannelSwizzle::Rmo),
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, HAS_ORM_TEX]),
            fl(&[TWO_SIDED_FOLIAGE]),
        ),
        // 14. SRM Packed Legacy Asset
        archetype_case(
            "srm_packed_legacy_prop",
            false,
            RawUeMaterialSnapshot::new("MI_LegacyBarrel")
                .with_id(0x100E)
                .with_texture(tex("Diffuse", "T_Barrel_D", 1401, TexturePixelFormat::Bc1, Some(true)))
                .with_texture(
                    tex("SRM", "T_Barrel_SRM", 1402, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            [Some(1401), None, Some(1402), None, None, None, None],
            Some(OrmChannelSwizzle::Srm),
            fl(&[HAS_ALBEDO_TEX, HAS_ORM_TEX]),
            fl(&[UNLIT]),
        ),
        // 15. Translucent Swamp Water
        archetype_case(
            "translucent_swamp_water",
            false,
            RawUeMaterialSnapshot::new("MI_Swamp_Water")
                .with_id(0x100F)
                .with_blend_mode(UeBlendMode::Translucent)
                .with_shading_model(UeShadingModel::Water)
                .with_texture(nrm("Normal", "T_WaterRipple_N", 1501)),
            [None, Some(1501), None, None, None, None, None],
            None,
            fl(&[TRANSLUCENT, HAS_NORMAL_TEX, WETNESS_RESPONSE]),
            fl(&[ALPHA_MASKED]),
        ),
        // 16. Jungle Canopy Fern with Dedicated AlphaMask Texture
        archetype_case(
            "jungle_fern_dedicated_alpha_mask",
            false,
            RawUeMaterialSnapshot::new("MI_Jungle_Fern_02")
                .with_id(0x1010)
                .with_blend_mode(UeBlendMode::Masked)
                .with_shading_model(UeShadingModel::TwoSidedFoliage)
                .with_scalar("OpacityMaskClipValue", 0.45)
                .with_texture(tex("BaseColor", "T_Fern_D", 1601, TexturePixelFormat::Bc1, Some(true)))
                .with_texture(
                    tex(
                        "OpacityMask",
                        "T_Fern_Opacity",
                        1602,
                        TexturePixelFormat::Bc4,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Alpha),
                ),
            [Some(1601), None, None, None, None, None, Some(1602)],
            None,
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_ALPHA_MASK_TEX,
                ALPHA_MASKED,
                TWO_SIDED_FOLIAGE,
                HAS_SUBSURFACE,
            ]),
            fl(&[UNLIT]),
        ),
        // 17. Aberration Bioluminescent Mushroom (Subsurface + HDR BC6H Emissive)
        archetype_case(
            "aberration_bioluminescent_mushroom",
            false,
            RawUeMaterialSnapshot::new("MI_AB_BioMushroom_Cyan")
                .with_id(0x1011)
                .with_shading_model(UeShadingModel::Subsurface)
                .with_vector("EmissiveColor", [0.1, 0.95, 0.85, 1.0])
                .with_scalar("EmissiveIntensity", 8.0)
                .with_vector("SubsurfaceColor", [0.2, 0.75, 0.70, 1.0])
                .with_texture(alb("Albedo", "T_BioMushroom_D", 1701))
                .with_texture(nrm("Normal", "T_BioMushroom_N", 1702))
                .with_texture(tex(
                    "Emissive",
                    "T_BioMushroom_Emissive",
                    1703,
                    TexturePixelFormat::Bc6h,
                    Some(false),
                )),
            [Some(1701), Some(1702), None, Some(1703), None, None, None],
            None,
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, HAS_EMISSIVE_TEX, HAS_SUBSURFACE]),
            fl(&[UNLIT]),
        ),
        // 18. Scorched Earth False-Positive Name Trap (`Warm` != `_arm`, `Border` != `_ord`)
        archetype_case(
            "false_positive_warm_border_sandstone",
            false,
            RawUeMaterialSnapshot::new("MI_WarmBorder_Sandstone")
                .with_id(0x1012)
                .with_texture(alb("BaseColor", "T_WarmBorder_Sandstone_D", 1801))
                .with_texture(nrm("Normal", "T_WarmBorder_Sandstone_N", 1802)),
            [Some(1801), Some(1802), None, None, None, None, None],
            None,
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX]),
            fl(&[HAS_ORM_TEX]),
        ),
        // =========================================================================
        // 8 COMPLETELY SYNTHETIC "UNSEEN WORKSHOP MOD" ARCHETYPES
        // =========================================================================

        // 19. Synthetic Mod 1: Crystal Spire (`Custom_Diff_Tex`, `ModNormMap`, `Crystal_Opacity`, `GlowTint`)
        archetype_case(
            "mod_crystal_spire",
            true,
            RawUeMaterialSnapshot::new("MI_Workshop_CrystalSpire_V2")
                .with_id(0x2001)
                .with_parent_chain(["M_MyCustomCrystalShader"])
                .with_blend_mode(UeBlendMode::Masked)
                .with_vector("GlowTint", [0.65, 0.25, 1.0, 1.0])
                .with_scalar("GlowPower", 9.5)
                .with_scalar("Crystal_Opacity", 0.42)
                .with_texture(alb(
                    "Custom_Diff_Tex",
                    "/Game/Mods/987654/T_CrystalBody_Alb.T_CrystalBody_Alb",
                    2001,
                ))
                .with_texture(nrm(
                    "ModNormMap",
                    "/Game/Mods/987654/T_CrystalFacet_Norm.T_CrystalFacet_Norm",
                    2002,
                ))
                .with_texture(
                    tex(
                        "Crystal_Opacity",
                        "/Game/Mods/987654/T_CrystalEdge_Mask.T_CrystalEdge_Mask",
                        2003,
                        TexturePixelFormat::Bc4,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Alpha),
                ),
            [Some(2001), Some(2002), None, None, None, None, Some(2003)],
            None,
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_NORMAL_TEX,
                NORMAL_IS_BC5,
                HAS_ALPHA_MASK_TEX,
                ALPHA_MASKED,
            ]),
            fl(&[UNLIT]),
        ),
        // 20. Synthetic Mod 2: Alien Jungle Tree (`Custom_Diff_Tex`, `LeafBacklight`, `SwayAmount`, `CanopyAlphaMask`)
        archetype_case(
            "mod_alien_jungle_tree",
            true,
            RawUeMaterialSnapshot::new("MI_XenoTree_Canopy")
                .with_id(0x2002)
                .with_parent_chain(["M_XenoFlora_Base"])
                .with_blend_mode(UeBlendMode::Masked)
                .with_shading_model(UeShadingModel::TwoSidedFoliage)
                .with_vector("LeafBacklight", [0.85, 0.30, 0.95, 1.0])
                .with_scalar("SwayAmount", 0.48)
                .with_texture(alb("Custom_Diff_Tex", "/Game/Mods/Xeno/Tex_AlienFrond_Col", 2101))
                .with_texture(
                    tex(
                        "ModNormMap",
                        "/Game/Mods/Xeno/Tex_AlienFrond_NRM",
                        2102,
                        TexturePixelFormat::Rgba8,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Normalmap),
                )
                .with_texture(tex(
                    "CanopyAlphaMask",
                    "/Game/Mods/Xeno/Tex_AlienFrond_Cutout",
                    2103,
                    TexturePixelFormat::G8,
                    Some(false),
                )),
            [Some(2101), Some(2102), None, None, None, None, Some(2103)],
            None,
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_NORMAL_TEX,
                HAS_ALPHA_MASK_TEX,
                ALPHA_MASKED,
                TWO_SIDED_FOLIAGE,
                HAS_SUBSURFACE,
                WIND_WPO,
            ]),
            fl(&[NORMAL_IS_BC5]),
        ),
        // 21. Synthetic Mod 3: Dwarven Megastructure (`RoughMetalAO_Map` -> Rmo, `WorldScale_CM`, `ModNormMap`, `MicroBump_N`)
        archetype_case(
            "mod_dwarven_megastructure",
            true,
            RawUeMaterialSnapshot::new("MI_DwarvenVault_Masonry")
                .with_id(0x2003)
                .with_scalar("WorldScale_CM", 250.0)
                .with_scalar("MicroBumpStrength", 0.75)
                .with_texture(alb("Custom_Diff_Tex", "/Game/Mods/Dwarf/DwarfStone_Diff", 2201))
                .with_texture(nrm("ModNormMap", "/Game/Mods/Dwarf/DwarfStone_Bump", 2202))
                .with_texture(
                    tex(
                        "RoughMetalAO_Map",
                        "/Game/Mods/Dwarf/DwarfStone_Packed",
                        2203,
                        TexturePixelFormat::Bc7,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Masks),
                )
                .with_texture(nrm("MicroBump_N", "/Game/Mods/Dwarf/DwarfChisel_Micro_N", 2204)),
            [Some(2201), Some(2202), Some(2203), None, None, Some(2204), None],
            Some(OrmChannelSwizzle::Rmo),
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_NORMAL_TEX,
                HAS_ORM_TEX,
                DETAIL_NORMAL,
                TRIPLANAR_WORLD_ALIGNED,
            ]),
            fl(&[WIND_WPO]),
        ),
        // 22. Synthetic Mod 4: Cyber-Tek Relic (`NeonCoreTint`, `SelfIllumTex`, `HDRBoost`, `ClearCoatLayer`, `MetalRoughAO`)
        archetype_case(
            "mod_cyber_tek_relic",
            true,
            RawUeMaterialSnapshot::new("MI_CyberRelic_Altar")
                .with_id(0x2004)
                .with_vector("NeonCoreTint", [1.0, 0.15, 0.45, 1.0])
                .with_scalar("HDRBoost", 18.0)
                .with_scalar("ClearCoatLayer", 0.90)
                .with_texture(alb("MainTex", "/Game/Mods/Cyber/Relic_Albedo", 2301))
                .with_texture(
                    tex(
                        "MetalRoughAO",
                        "/Game/Mods/Cyber/Relic_PBR",
                        2302,
                        TexturePixelFormat::Bc7,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Masks),
                )
                .with_texture(tex(
                    "SelfIllumTex",
                    "/Game/Mods/Cyber/Relic_Neon_Glow",
                    2303,
                    TexturePixelFormat::Bc6h,
                    Some(false),
                )),
            [Some(2301), None, Some(2302), Some(2303), None, None, None],
            Some(OrmChannelSwizzle::Mrao),
            fl(&[HAS_ALBEDO_TEX, HAS_ORM_TEX, HAS_EMISSIVE_TEX, CLEAR_COAT]),
            fl(&[UNLIT]),
        ),
        // 23. Synthetic Mod 5: Volcanic Basalt Cave (`LavaGlow_E`, `WorldScale_CM`, `WetRainMask`, unlabeled BC5 normal!)
        archetype_case(
            "mod_volcanic_basalt_cave",
            true,
            RawUeMaterialSnapshot::new("MI_ModVolcano_BasaltWall")
                .with_id(0x2005)
                .with_scalar("WorldScale_CM", 300.0)
                .with_scalar("WetRainMask", 0.70)
                .with_scalar("GlowStrength", 11.0)
                .with_texture(alb("Basalt_Albedo_Col", "/Game/Mods/Volcano/Basalt_Col", 2401))
                // Unlabeled parameter name, purely detected via BC5 normal format signal!
                .with_texture(nrm("TexSlot_B", "/Game/Mods/Volcano/Basalt_Surface", 2402))
                .with_texture(glow("LavaGlow_E", "/Game/Mods/Volcano/Basalt_Lava_E", 2403)),
            [Some(2401), Some(2402), None, Some(2403), None, None, None],
            None,
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_NORMAL_TEX,
                NORMAL_IS_BC5,
                HAS_EMISSIVE_TEX,
                TRIPLANAR_WORLD_ALIGNED,
                WETNESS_RESPONSE,
            ]),
            fl(&[TWO_SIDED_FOLIAGE]),
        ),
        // 24. Synthetic Mod 6: Steampunk Brass Gear (`Brass_BC`, `Patina_RMO`, `Scratch_Detail_NRM`, `MetalFactor`, `RoughFactor`)
        archetype_case(
            "mod_steampunk_brass_gear",
            true,
            RawUeMaterialSnapshot::new("MI_Clockwork_Gear_Brass")
                .with_id(0x2006)
                .with_scalar("MetalFactor", 0.94)
                .with_scalar("RoughFactor", 0.28)
                .with_texture(alb("Brass_BC", "/Game/Mods/Clockwork/Gear_BC", 2501))
                .with_texture(nrm("ModNormMap", "/Game/Mods/Clockwork/Gear_NRM", 2502))
                .with_texture(orm("Patina_RMO", "/Game/Mods/Clockwork/Gear_RMO", 2503))
                .with_texture(nrm(
                    "Scratch_Detail_NRM",
                    "/Game/Mods/Clockwork/Scratch_Detail_NRM",
                    2504,
                )),
            [Some(2501), Some(2502), Some(2503), None, None, Some(2504), None],
            Some(OrmChannelSwizzle::Rmo),
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, HAS_ORM_TEX, DETAIL_NORMAL]),
            fl(&[ALPHA_MASKED]),
        ),
        // 25. Synthetic Mod 7: Underwater Coral (`Reef_Diff`, `BacklightTint`, `BacklightPower`, `WaveFlutter`, `Translucent`)
        archetype_case(
            "mod_underwater_coral",
            true,
            RawUeMaterialSnapshot::new("MI_ModReef_GlowingCoral")
                .with_id(0x2007)
                .with_blend_mode(UeBlendMode::Translucent)
                .with_shading_model(UeShadingModel::Subsurface)
                .with_vector("BacklightTint", [1.0, 0.45, 0.65, 1.0])
                .with_scalar("BacklightPower", 0.85)
                .with_scalar("WaveFlutter", 0.22)
                .with_texture(alb("Reef_Diff", "/Game/Mods/Ocean/Coral_Diff", 2601))
                .with_texture(glow("BacklightMap", "/Game/Mods/Ocean/Coral_Backlight", 2602)),
            [Some(2601), None, None, None, Some(2602), None, None],
            None,
            fl(&[
                HAS_ALBEDO_TEX,
                HAS_SUBSURFACE,
                HAS_SUBSURFACE_TEX,
                WIND_WPO,
                TRANSLUCENT,
                WETNESS_RESPONSE,
            ]),
            fl(&[ALPHA_MASKED]),
        ),
        // 26. Synthetic Mod 8: Adversarial / Pathological Workshop Mod (NaN/Inf scalars, placeholder traps, sRGB normal trap)
        archetype_case(
            "mod_adversarial_nan_placeholder_fuzz",
            true,
            RawUeMaterialSnapshot::new("MI_BrokenMod_FuzzTest")
                .with_id(0x2008)
                .with_parent_chain(["P1", "P2", "P3", "P4", "P5", "M_Root"])
                .with_opacity_mask_clip(f32::NAN)
                .with_scalar("Roughness", f32::NAN)
                .with_scalar("Metallic", f32::INFINITY)
                .with_scalar("EmissiveIntensity", f32::NEG_INFINITY)
                .with_scalar("NormalStrength", -999.0)
                .with_scalar("WorldScale_CM", 0.0)
                .with_vector("BaseColorTint", [f32::NAN, 1.0, 1.0, 1.0])
                .with_vector("EmissiveColor", [9999.0, -5.0, 0.0, 1.0])
                // Engine placeholder should be ignored in favor of real albedo!
                .with_texture(tex("BaseColor", "T_Default_BC", 9901, TexturePixelFormat::Bc7, Some(true)).with_depth(0))
                .with_texture(alb("Custom_Diff_Tex", "/Game/Mods/Chaos/RealWood_Alb", 2701).with_depth(1))
                // sRGB-flagged fake normal must be rejected; real linear BC5 normal must win!
                .with_texture(alb("Normal", "/Game/Mods/Chaos/BadSrgb_Normal", 9902).with_depth(0))
                .with_texture(nrm("ModNormMap", "/Game/Mods/Chaos/RealWood_N", 2702).with_depth(1))
                .with_texture(glow("Emissive", "T_Default_Emissive", 9903).with_depth(0)),
            [Some(2701), Some(2702), None, None, None, None, None],
            None,
            fl(&[HAS_ALBEDO_TEX, HAS_NORMAL_TEX, NORMAL_IS_BC5]),
            fl(&[HAS_EMISSIVE_TEX]),
        ),
    ]
}

/// Runs the full black-box compatibility corpus and returns a detailed [`CompatSuiteReport`].
pub fn run_compat_suite() -> CompatSuiteReport {
    let cases = build_archetype_corpus();
    let total_archetypes = cases.len();
    let workshop_mod_archetypes = cases.iter().filter(|c| c.is_synthetic_workshop_mod).count();
    let mut passed = 0usize;
    let mut failures = Vec::new();

    for case in &cases {
        let translated = translate_material(&case.snapshot);
        if let Err(msg) = verify_case(case, &translated) {
            failures.push(format!("[{}] {}", case.id, msg));
        } else {
            passed += 1;
        }
    }

    CompatSuiteReport {
        total_archetypes,
        workshop_mod_archetypes,
        passed,
        failures,
    }
}

fn verify_case(case: &MaterialArchetypeCase, t: &TranslatedMaterial) -> Result<(), String> {
    if !t.gpu.all_scalars_finite() {
        return Err(format!("non-finite GPU scalar detected: {:?}", t.gpu));
    }

    let check_id = |label: &str, got: Option<u64>, want: Option<u64>| -> Result<(), String> {
        if got != want {
            Err(format!("{label} texture mismatch: got {got:?}, expected {want:?}"))
        } else {
            Ok(())
        }
    };

    check_id(
        "albedo",
        t.channels.albedo.as_ref().map(|c| c.texture_id),
        case.expect_albedo_id,
    )?;
    check_id(
        "normal",
        t.channels.normal.as_ref().map(|c| c.texture_id),
        case.expect_normal_id,
    )?;
    check_id("orm", t.channels.orm.as_ref().map(|c| c.texture_id), case.expect_orm_id)?;
    check_id(
        "emissive",
        t.channels.emissive.as_ref().map(|c| c.texture_id),
        case.expect_emissive_id,
    )?;
    check_id(
        "subsurface",
        t.channels.subsurface.as_ref().map(|c| c.texture_id),
        case.expect_subsurface_id,
    )?;
    check_id(
        "detail_normal",
        t.channels.detail_normal.as_ref().map(|c| c.texture_id),
        case.expect_detail_normal_id,
    )?;
    check_id(
        "alpha_mask",
        t.channels.alpha_mask.as_ref().map(|c| c.texture_id),
        case.expect_alpha_mask_id,
    )?;

    if let Some(expected_swizzle) = case.expect_orm_swizzle {
        if t.orm_swizzle != expected_swizzle {
            return Err(format!(
                "orm_swizzle mismatch: got {:?}, expected {:?}",
                t.orm_swizzle, expected_swizzle
            ));
        }
        if t.gpu.orm_swizzle() != expected_swizzle {
            return Err(format!(
                "gpu packed orm_swizzle mismatch: got {:?}, expected {:?}",
                t.gpu.orm_swizzle(),
                expected_swizzle
            ));
        }
    }

    if !t.feature_flags.contains(case.required_flags) {
        return Err(format!(
            "missing required feature flags: got 0x{:08X}, required 0x{:08X}",
            t.feature_flags.bits(),
            case.required_flags.bits()
        ));
    }

    let forbidden_overlap = t.feature_flags.bits() & case.forbidden_flags.bits();
    if forbidden_overlap != 0 {
        return Err(format!(
            "forbidden feature flags set: overlap 0x{forbidden_overlap:08X} (got 0x{:08X})",
            t.feature_flags.bits()
        ));
    }

    // Verify determinism on repeated translation.
    let repeat = translate_material(&case.snapshot);
    if repeat.gpu.to_le_bytes() != t.gpu.to_le_bytes() {
        return Err("non-deterministic GPU bytes between repeated translations".to_string());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::{BindlessTextureIndices, MaterialTableBuilder, UniversalMaterialGpu};

    #[test]
    fn all_26_archetypes_pass_black_box_compatibility_suite() {
        let report = run_compat_suite();
        assert!(
            report.total_archetypes >= 24,
            "expected at least 24 archetypes, got {}",
            report.total_archetypes
        );
        assert!(
            report.workshop_mod_archetypes >= 8,
            "expected at least 8 synthetic Workshop mod archetypes, got {}",
            report.workshop_mod_archetypes
        );
        assert!(
            report.is_all_green(),
            "Mod compatibility failures:\n{}",
            report.failures.join("\n")
        );
    }

    #[test]
    fn translation_is_order_independent_for_same_depth_parameters() {
        for case in build_archetype_corpus() {
            let baseline = translate_material(&case.snapshot);
            let mut reversed = case.snapshot.clone();
            reversed.texture_slots.reverse();
            reversed.scalar_params.reverse();
            reversed.vector_params.reverse();
            reversed.double_vector_params.reverse();
            reversed.layered_static_switches.reverse();

            let shuffled = translate_material(&reversed);
            assert_eq!(
                baseline.gpu.to_le_bytes(),
                shuffled.gpu.to_le_bytes(),
                "Archetype `{}` must produce identical GPU bytes when input vectors are reversed",
                case.id
            );
            assert_eq!(baseline.channels, shuffled.channels);
        }
    }

    #[test]
    fn specific_workshop_mod_parameter_semantics_are_exact() {
        let corpus = build_archetype_corpus();

        // Dwarven Megastructure: WorldScale_CM = 250.0 cm -> 100 / 250 = 0.4 repeats/meter.
        let dwarf = corpus.iter().find(|c| c.id == "mod_dwarven_megastructure").unwrap();
        let td = translate_material(&dwarf.snapshot);
        assert!((td.gpu.detail_triplanar_wind[2] - 0.4).abs() < 1e-5);
        assert_eq!(td.orm_swizzle, OrmChannelSwizzle::Rmo);

        // Crystal Spire: GlowTint + GlowPower + Crystal_Opacity.
        let crystal = corpus.iter().find(|c| c.id == "mod_crystal_spire").unwrap();
        let tc = translate_material(&crystal.snapshot);
        assert!((tc.gpu.emissive_color_intensity[0] - 0.65).abs() < 1e-5);
        assert!((tc.gpu.emissive_color_intensity[3] - 9.5).abs() < 1e-5);
        assert!((tc.gpu.base_color_alpha_clip[3] - 0.42).abs() < 1e-5);

        // Alien Jungle Tree: LeafBacklight -> subsurface color, SwayAmount -> wind WPO.
        let xeno = corpus.iter().find(|c| c.id == "mod_alien_jungle_tree").unwrap();
        let tx = translate_material(&xeno.snapshot);
        assert!((tx.gpu.subsurface_color_strength[0] - 0.85).abs() < 1e-5);
        assert!((tx.gpu.detail_triplanar_wind[3] - 0.48).abs() < 1e-5);

        // Multi-layer VT: layer indices packed into flags_and_swizzle[2] (albedo=0, normal=1, orm=2).
        let vt = corpus.iter().find(|c| c.id == "multilayer_vt_auto_route").unwrap();
        let tv = translate_material(&vt.snapshot);
        assert_eq!(tv.channels.normal.as_ref().unwrap().vt_layer, 1);
        assert_eq!(tv.channels.orm.as_ref().unwrap().vt_layer, 2);
        assert_eq!(tv.gpu.flags_and_swizzle[2] & 0xFF, 0);
        assert_eq!((tv.gpu.flags_and_swizzle[2] >> 8) & 0xFF, 1);
        assert_eq!((tv.gpu.flags_and_swizzle[2] >> 16) & 0xFF, 2);

        // Deep child shadowing: child Roughness=0.72 shadows parent Roughness=0.20, UseEmissive=false zeroes emissive.
        let child = corpus.iter().find(|c| c.id == "parent_chain_child_shadowing").unwrap();
        let tch = translate_material(&child.snapshot);
        assert!((tch.gpu.pbr_scalars[0] - 0.72).abs() < 1e-5);
        assert_eq!(tch.gpu.emissive_color_intensity[3], 0.0);
    }

    #[test]
    fn material_table_builder_deduplicates_deterministically_and_serializes() {
        let corpus = build_archetype_corpus();
        let mut table = MaterialTableBuilder::with_capacity(corpus.len());

        for case in &corpus {
            let t = translate_material(&case.snapshot);
            let idx = BindlessTextureIndices {
                albedo: t
                    .channels
                    .albedo
                    .as_ref()
                    .map(|c| c.texture_id as u32)
                    .unwrap_or(u32::MAX),
                normal: t
                    .channels
                    .normal
                    .as_ref()
                    .map(|c| c.texture_id as u32)
                    .unwrap_or(u32::MAX),
                orm: t.channels.orm.as_ref().map(|c| c.texture_id as u32).unwrap_or(u32::MAX),
                emissive: t
                    .channels
                    .emissive
                    .as_ref()
                    .map(|c| c.texture_id as u32)
                    .unwrap_or(u32::MAX),
                subsurface: t
                    .channels
                    .subsurface
                    .as_ref()
                    .map(|c| c.texture_id as u32)
                    .unwrap_or(u32::MAX),
                detail_normal: t
                    .channels
                    .detail_normal
                    .as_ref()
                    .map(|c| c.texture_id as u32)
                    .unwrap_or(u32::MAX),
                alpha_mask: t
                    .channels
                    .alpha_mask
                    .as_ref()
                    .map(|c| c.texture_id as u32)
                    .unwrap_or(u32::MAX),
            };
            let gpu = t.gpu_with_bindless(idx);
            let slot_a = table.insert(case.snapshot.material_id, gpu);
            // Re-inserting an identical descriptor under a different material key must deduplicate!
            let slot_b = table.insert(case.snapshot.material_id | 0x8000_0000, gpu);
            assert_eq!(slot_a, slot_b);
            assert_eq!(table.lookup_key(case.snapshot.material_id), Some(slot_a));
            assert_eq!(table.lookup_key(case.snapshot.material_id | 0x8000_0000), Some(slot_a));
        }

        assert_eq!(table.len(), corpus.len());
        assert_eq!(table.dedup_hits(), corpus.len() as u64);

        let gpu_bytes = table.to_gpu_bytes();
        assert_eq!(gpu_bytes.len(), corpus.len() * UniversalMaterialGpu::SIZE_BYTES);
        assert_ne!(table.table_hash(), 0);
    }
}
