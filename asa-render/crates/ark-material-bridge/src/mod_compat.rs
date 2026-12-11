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

/// Returns all 26 black-box material archetypes (18 ARK/UE5 + 8 unseen Workshop mods).
pub fn build_archetype_corpus() -> Vec<MaterialArchetypeCase> {
    vec![
        // 1. Tropical Palm Frond (TwoSidedFoliage + Masked + FoliageTint + WindWPO + ORM)
        MaterialArchetypeCase {
            id: "ase_asa_tropical_palm_frond",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Island_PalmFrond_01")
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
                .with_texture(tex(
                    "BaseColor",
                    "/Game/Environment/Foliage/T_PalmFrond_BC.T_PalmFrond_BC",
                    101,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "NormalMap",
                    "/Game/Environment/Foliage/T_PalmFrond_N.T_PalmFrond_N",
                    102,
                    TexturePixelFormat::Bc5,
                    Some(false),
                ))
                .with_texture(
                    tex(
                        "ORM",
                        "/Game/Environment/Foliage/T_PalmFrond_ORM.T_PalmFrond_ORM",
                        103,
                        TexturePixelFormat::Bc1,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Masks),
                ),
            expect_albedo_id: Some(101),
            expect_normal_id: Some(102),
            expect_orm_id: Some(103),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Orm),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::NORMAL_IS_BC5)
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::TWO_SIDED_FOLIAGE)
                .union(MaterialFeatureFlags::HAS_SUBSURFACE)
                .union(MaterialFeatureFlags::ALPHA_MASKED)
                .union(MaterialFeatureFlags::ALPHA_TO_COVERAGE)
                .union(MaterialFeatureFlags::WIND_WPO),
            forbidden_flags: MaterialFeatureFlags::UNLIT.union(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED),
        },
        // 2. Island Cliff Rock (Triplanar + Megascans ORD + DetailNormal)
        MaterialArchetypeCase {
            id: "island_cliff_triplanar_ord",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Cliff_Granite_03")
                .with_id(0x1002)
                .with_parent_chain(["M_Rock_WorldAligned_Master"])
                .with_switch("UseWorldAligned", true)
                .with_scalar("WorldScale", 400.0)
                .with_scalar("DetailNormalStrength", 0.65)
                .with_scalar("DetailTiling", 12.0)
                .with_texture(tex(
                    "Albedo",
                    "/Game/Rocks/T_Granite_D.T_Granite_D",
                    201,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "Normal",
                    "/Game/Rocks/T_Granite_N.T_Granite_N",
                    202,
                    TexturePixelFormat::Bc5,
                    Some(false),
                ))
                .with_texture(
                    tex(
                        "ORD_Map",
                        "/Game/Rocks/T_Granite_ORD.T_Granite_ORD",
                        203,
                        TexturePixelFormat::Bc1,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Masks),
                )
                .with_texture(tex(
                    "DetailNormal",
                    "/Game/Rocks/T_MicroRock_Detail_N.T_MicroRock_Detail_N",
                    204,
                    TexturePixelFormat::Bc5,
                    Some(false),
                )),
            expect_albedo_id: Some(201),
            expect_normal_id: Some(202),
            expect_orm_id: Some(203),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: Some(204),
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Ord),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::DETAIL_NORMAL)
                .union(MaterialFeatureFlags::DETAIL_NORMAL_IS_BC5)
                .union(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED),
            forbidden_flags: MaterialFeatureFlags::TWO_SIDED_FOLIAGE.union(MaterialFeatureFlags::WIND_WPO),
        },
        // 3. Tek Obelisk / Tek Structure (High metallic + HDR Emissive boost)
        MaterialArchetypeCase {
            id: "tek_obelisk_emissive_hdr",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Tek_Obelisk_Blue")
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
                .with_texture(tex(
                    "EmissiveMap",
                    "T_TekWall_E",
                    304,
                    TexturePixelFormat::Bc1,
                    Some(true),
                )),
            expect_albedo_id: Some(301),
            expect_normal_id: Some(302),
            expect_orm_id: Some(303),
            expect_emissive_id: Some(304),
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Orm),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::HAS_EMISSIVE_TEX),
            forbidden_flags: MaterialFeatureFlags::UNLIT.union(MaterialFeatureFlags::ALPHA_MASKED),
        },
        // 4. Dinosaur Skin (Subsurface + Micro-scale DetailNormal + SSS mask)
        MaterialArchetypeCase {
            id: "dino_rex_skin_subsurface",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Rex_Body_Skin")
                .with_id(0x1004)
                .with_parent_chain(["M_Dino_Master"])
                .with_shading_model(UeShadingModel::Subsurface)
                .with_vector("SubsurfaceColor", [0.75, 0.28, 0.18, 1.0])
                .with_scalar("SSSIntensity", 0.45)
                .with_texture(tex(
                    "BaseColor",
                    "T_Rex_Albedo",
                    401,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex("Normal", "T_Rex_NRM", 402, TexturePixelFormat::Bc5, Some(false)))
                .with_texture(
                    tex("ORM", "T_Rex_ORM", 403, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                )
                .with_texture(tex(
                    "SubsurfaceMap",
                    "T_Rex_SSS",
                    404,
                    TexturePixelFormat::Bc1,
                    Some(true),
                ))
                .with_texture(tex(
                    "MicroNormal",
                    "T_DinoScales_Micro_N",
                    405,
                    TexturePixelFormat::Bc5,
                    Some(false),
                )),
            expect_albedo_id: Some(401),
            expect_normal_id: Some(402),
            expect_orm_id: Some(403),
            expect_emissive_id: None,
            expect_subsurface_id: Some(404),
            expect_detail_normal_id: Some(405),
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Orm),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::HAS_SUBSURFACE)
                .union(MaterialFeatureFlags::HAS_SUBSURFACE_TEX)
                .union(MaterialFeatureFlags::DETAIL_NORMAL),
            forbidden_flags: MaterialFeatureFlags::TWO_SIDED_FOLIAGE,
        },
        // 5. Multi-Layer Virtual Texture Rock (VT layers auto-route layer 1 BC5 normal + layer 2 ORM)
        MaterialArchetypeCase {
            id: "multilayer_vt_auto_route",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Landscape_VT_Cliff")
                .with_id(0x1005)
                .with_parent_chain(["M_VT_Master"])
                .with_texture(
                    tex(
                        "BaseColor",
                        "VT_IslandRock_BC",
                        501,
                        TexturePixelFormat::Bc7,
                        Some(true),
                    )
                    .with_virtual_texture(vec![
                        TexturePixelFormat::Bc7,
                        TexturePixelFormat::Bc5,
                        TexturePixelFormat::Bc1,
                    ]),
                ),
            expect_albedo_id: Some(501),
            expect_normal_id: Some(501),
            expect_orm_id: Some(501),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Orm),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::NORMAL_IS_BC5)
                .union(MaterialFeatureFlags::HAS_ORM_TEX),
            forbidden_flags: MaterialFeatureFlags::HAS_EMISSIVE_TEX,
        },
        // 6. Clear-Coat Obsidian / Wet Chitin
        MaterialArchetypeCase {
            id: "clear_coat_wet_obsidian",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Obsidian_Node")
                .with_id(0x1006)
                .with_shading_model(UeShadingModel::ClearCoat)
                .with_switch("EnableWetness", true)
                .with_scalar("ClearCoat", 0.85)
                .with_scalar("ClearCoatRoughness", 0.08)
                .with_texture(tex("Albedo", "T_Obsidian_D", 601, TexturePixelFormat::Bc7, Some(true)))
                .with_texture(tex("Normal", "T_Obsidian_N", 602, TexturePixelFormat::Bc5, Some(false))),
            expect_albedo_id: Some(601),
            expect_normal_id: Some(602),
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::CLEAR_COAT)
                .union(MaterialFeatureFlags::WETNESS_RESPONSE),
            forbidden_flags: MaterialFeatureFlags::UNLIT,
        },
        // 7. Unlit Energy Barrier / Hologram (Additive + Unlit)
        MaterialArchetypeCase {
            id: "unlit_additive_hologram",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_TekForcefield_Holo")
                .with_id(0x1007)
                .with_blend_mode(UeBlendMode::Additive)
                .with_shading_model(UeShadingModel::Unlit)
                .with_vector("EmissiveColor", [0.1, 0.85, 1.0, 1.0])
                .with_scalar("EmissivePower", 6.0)
                .with_texture(tex(
                    "Emissive",
                    "T_HoloHex_Emissive",
                    701,
                    TexturePixelFormat::Bc7,
                    Some(true),
                )),
            expect_albedo_id: None,
            expect_normal_id: None,
            expect_orm_id: None,
            expect_emissive_id: Some(701),
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::UNLIT
                .union(MaterialFeatureFlags::TRANSLUCENT)
                .union(MaterialFeatureFlags::HAS_EMISSIVE_TEX),
            forbidden_flags: MaterialFeatureFlags::ALPHA_MASKED,
        },
        // 8. Beach Sand (WetnessResponse + high roughness)
        MaterialArchetypeCase {
            id: "beach_sand_wetness",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Beach_Sand_Shore")
                .with_id(0x1008)
                .with_scalar("Roughness", 0.91)
                .with_scalar("RainWetness", 0.80)
                .with_texture(tex(
                    "BaseColor",
                    "T_BeachSand_BC",
                    801,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "Normal",
                    "T_BeachSand_N",
                    802,
                    TexturePixelFormat::Bc5,
                    Some(false),
                ))
                .with_texture(
                    tex("ORM", "T_BeachSand_ORM", 803, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            expect_albedo_id: Some(801),
            expect_normal_id: Some(802),
            expect_orm_id: Some(803),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Orm),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::WETNESS_RESPONSE),
            forbidden_flags: MaterialFeatureFlags::TWO_SIDED_FOLIAGE,
        },
        // 9. Deep Parent-Chain Child Shadowing (child overrides parent textures/scalars & gates UseEmissive=false)
        MaterialArchetypeCase {
            id: "parent_chain_child_shadowing",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_StoneWall_Child")
                .with_id(0x1009)
                .with_parent_chain(["MI_StoneWall_Parent", "M_Structure_Master"])
                .with_switch_at_depth("UseEmissive", false, 0)
                .with_switch_at_depth("UseEmissive", true, 1)
                .with_scalar_at_depth("Roughness", 0.72, 0)
                .with_scalar_at_depth("Roughness", 0.20, 1)
                .with_texture(
                    tex("BaseColor", "T_ChildStone_BC", 901, TexturePixelFormat::Bc7, Some(true)).with_depth(0),
                )
                .with_texture(
                    tex(
                        "BaseColor",
                        "T_ParentBrick_BC",
                        999,
                        TexturePixelFormat::Bc7,
                        Some(true),
                    )
                    .with_depth(1),
                )
                .with_texture(tex("Normal", "T_ParentBrick_N", 902, TexturePixelFormat::Bc5, Some(false)).with_depth(1))
                .with_texture(
                    tex("Emissive", "T_MasterGlow_E", 998, TexturePixelFormat::Bc1, Some(true)).with_depth(2),
                ),
            expect_albedo_id: Some(901),
            expect_normal_id: Some(902),
            expect_orm_id: None,
            expect_emissive_id: None, // Gated OFF by child UseEmissive=false!
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX.union(MaterialFeatureFlags::HAS_NORMAL_TEX),
            forbidden_flags: MaterialFeatureFlags::HAS_EMISSIVE_TEX,
        },
        // 10. UE 5.8 DoubleVector Parameter Material
        MaterialArchetypeCase {
            id: "ue58_double_vector_tint",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_MetalCrate_UE58")
                .with_id(0x100A)
                .with_double_vector("BaseColorTint", [0.82, 0.55, 0.25, 1.0])
                .with_double_vector("EmissiveColor", [1.0, 0.4, 0.05, 1.0])
                .with_scalar("EmissiveIntensity", 3.5)
                .with_texture(tex("Albedo", "T_Crate_D", 1001, TexturePixelFormat::Bc7, Some(true))),
            expect_albedo_id: Some(1001),
            expect_normal_id: None,
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX,
            forbidden_flags: MaterialFeatureFlags::UNLIT,
        },
        // 11. Single-Channel BC4 Roughness-Only Prop
        MaterialArchetypeCase {
            id: "single_channel_bc4_roughness",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_WoodPlank_BC4")
                .with_id(0x100B)
                .with_texture(tex(
                    "Diffuse",
                    "T_WoodPlank_D",
                    1101,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "RoughnessMap",
                    "T_WoodPlank_R",
                    1102,
                    TexturePixelFormat::Bc4,
                    Some(false),
                )),
            expect_albedo_id: Some(1101),
            expect_normal_id: None,
            expect_orm_id: Some(1102),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::SingleChannelRoughness),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX.union(MaterialFeatureFlags::HAS_ORM_TEX),
            forbidden_flags: MaterialFeatureFlags::HAS_NORMAL_TEX,
        },
        // 12. MRAO Packed Armor Material
        MaterialArchetypeCase {
            id: "mrao_packed_armor",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_FlakArmor_Chest")
                .with_id(0x100C)
                .with_texture(tex(
                    "BaseColor",
                    "T_Flak_Alb",
                    1201,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex("Normal", "T_Flak_NRM", 1202, TexturePixelFormat::Bc5, Some(false)))
                .with_texture(
                    tex("MRAO_Map", "T_Flak_MRAO", 1203, TexturePixelFormat::Bc7, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            expect_albedo_id: Some(1201),
            expect_normal_id: Some(1202),
            expect_orm_id: Some(1203),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Mrao),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX),
            forbidden_flags: MaterialFeatureFlags::ALPHA_MASKED,
        },
        // 13. RMA / RMO Packed Weapon Material
        MaterialArchetypeCase {
            id: "rma_packed_rifle",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_FabricatedRifle")
                .with_id(0x100D)
                .with_texture(tex("Albedo", "T_Rifle_BC", 1301, TexturePixelFormat::Bc7, Some(true)))
                .with_texture(tex("Normal", "T_Rifle_N", 1302, TexturePixelFormat::Bc5, Some(false)))
                .with_texture(
                    tex("PackedMap", "T_Rifle_RMA", 1303, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            expect_albedo_id: Some(1301),
            expect_normal_id: Some(1302),
            expect_orm_id: Some(1303),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Rmo),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX),
            forbidden_flags: MaterialFeatureFlags::TWO_SIDED_FOLIAGE,
        },
        // 14. SRM Packed Legacy Asset
        MaterialArchetypeCase {
            id: "srm_packed_legacy_prop",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_LegacyBarrel")
                .with_id(0x100E)
                .with_texture(tex("Diffuse", "T_Barrel_D", 1401, TexturePixelFormat::Bc1, Some(true)))
                .with_texture(
                    tex("SRM", "T_Barrel_SRM", 1402, TexturePixelFormat::Bc1, Some(false))
                        .with_compression(TextureCompression::Masks),
                ),
            expect_albedo_id: Some(1401),
            expect_normal_id: None,
            expect_orm_id: Some(1402),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Srm),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX.union(MaterialFeatureFlags::HAS_ORM_TEX),
            forbidden_flags: MaterialFeatureFlags::UNLIT,
        },
        // 15. Translucent Swamp Water
        MaterialArchetypeCase {
            id: "translucent_swamp_water",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Swamp_Water")
                .with_id(0x100F)
                .with_blend_mode(UeBlendMode::Translucent)
                .with_shading_model(UeShadingModel::Water)
                .with_texture(tex(
                    "Normal",
                    "T_WaterRipple_N",
                    1501,
                    TexturePixelFormat::Bc5,
                    Some(false),
                )),
            expect_albedo_id: None,
            expect_normal_id: Some(1501),
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::TRANSLUCENT
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::WETNESS_RESPONSE),
            forbidden_flags: MaterialFeatureFlags::ALPHA_MASKED,
        },
        // 16. Jungle Canopy Fern with Dedicated AlphaMask Texture
        MaterialArchetypeCase {
            id: "jungle_fern_dedicated_alpha_mask",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_Jungle_Fern_02")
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
            expect_albedo_id: Some(1601),
            expect_normal_id: None,
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: Some(1602),
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_ALPHA_MASK_TEX)
                .union(MaterialFeatureFlags::ALPHA_MASKED)
                .union(MaterialFeatureFlags::TWO_SIDED_FOLIAGE)
                .union(MaterialFeatureFlags::HAS_SUBSURFACE),
            forbidden_flags: MaterialFeatureFlags::UNLIT,
        },
        // 17. Aberration Bioluminescent Mushroom (Subsurface + HDR BC6H Emissive)
        MaterialArchetypeCase {
            id: "aberration_bioluminescent_mushroom",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_AB_BioMushroom_Cyan")
                .with_id(0x1011)
                .with_shading_model(UeShadingModel::Subsurface)
                .with_vector("EmissiveColor", [0.1, 0.95, 0.85, 1.0])
                .with_scalar("EmissiveIntensity", 8.0)
                .with_vector("SubsurfaceColor", [0.2, 0.75, 0.70, 1.0])
                .with_texture(tex(
                    "Albedo",
                    "T_BioMushroom_D",
                    1701,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "Normal",
                    "T_BioMushroom_N",
                    1702,
                    TexturePixelFormat::Bc5,
                    Some(false),
                ))
                .with_texture(tex(
                    "Emissive",
                    "T_BioMushroom_Emissive",
                    1703,
                    TexturePixelFormat::Bc6h,
                    Some(false),
                )),
            expect_albedo_id: Some(1701),
            expect_normal_id: Some(1702),
            expect_orm_id: None,
            expect_emissive_id: Some(1703),
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_EMISSIVE_TEX)
                .union(MaterialFeatureFlags::HAS_SUBSURFACE),
            forbidden_flags: MaterialFeatureFlags::UNLIT,
        },
        // 18. Scorched Earth False-Positive Name Trap (`Warm` != `_arm`, `Border` != `_ord`)
        MaterialArchetypeCase {
            id: "false_positive_warm_border_sandstone",
            is_synthetic_workshop_mod: false,
            snapshot: RawUeMaterialSnapshot::new("MI_WarmBorder_Sandstone")
                .with_id(0x1012)
                .with_texture(tex(
                    "BaseColor",
                    "T_WarmBorder_Sandstone_D",
                    1801,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "Normal",
                    "T_WarmBorder_Sandstone_N",
                    1802,
                    TexturePixelFormat::Bc5,
                    Some(false),
                )),
            expect_albedo_id: Some(1801),
            expect_normal_id: Some(1802),
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX.union(MaterialFeatureFlags::HAS_NORMAL_TEX),
            forbidden_flags: MaterialFeatureFlags::HAS_ORM_TEX,
        },
        // =========================================================================
        // 8 COMPLETELY SYNTHETIC "UNSEEN WORKSHOP MOD" ARCHETYPES
        // =========================================================================

        // 19. Synthetic Mod 1: Crystal Spire (`Custom_Diff_Tex`, `ModNormMap`, `Crystal_Opacity`, `GlowTint`)
        MaterialArchetypeCase {
            id: "mod_crystal_spire",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_Workshop_CrystalSpire_V2")
                .with_id(0x2001)
                .with_parent_chain(["M_MyCustomCrystalShader"])
                .with_blend_mode(UeBlendMode::Masked)
                .with_vector("GlowTint", [0.65, 0.25, 1.0, 1.0])
                .with_scalar("GlowPower", 9.5)
                .with_scalar("Crystal_Opacity", 0.42)
                .with_texture(tex(
                    "Custom_Diff_Tex",
                    "/Game/Mods/987654/T_CrystalBody_Alb.T_CrystalBody_Alb",
                    2001,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "ModNormMap",
                    "/Game/Mods/987654/T_CrystalFacet_Norm.T_CrystalFacet_Norm",
                    2002,
                    TexturePixelFormat::Bc5,
                    Some(false),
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
            expect_albedo_id: Some(2001),
            expect_normal_id: Some(2002),
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: Some(2003),
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::NORMAL_IS_BC5)
                .union(MaterialFeatureFlags::HAS_ALPHA_MASK_TEX)
                .union(MaterialFeatureFlags::ALPHA_MASKED),
            forbidden_flags: MaterialFeatureFlags::UNLIT,
        },
        // 20. Synthetic Mod 2: Alien Jungle Tree (`Custom_Diff_Tex`, `LeafBacklight`, `SwayAmount`, `CanopyAlphaMask`)
        MaterialArchetypeCase {
            id: "mod_alien_jungle_tree",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_XenoTree_Canopy")
                .with_id(0x2002)
                .with_parent_chain(["M_XenoFlora_Base"])
                .with_blend_mode(UeBlendMode::Masked)
                .with_shading_model(UeShadingModel::TwoSidedFoliage)
                .with_vector("LeafBacklight", [0.85, 0.30, 0.95, 1.0])
                .with_scalar("SwayAmount", 0.48)
                .with_texture(tex(
                    "Custom_Diff_Tex",
                    "/Game/Mods/Xeno/Tex_AlienFrond_Col",
                    2101,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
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
            expect_albedo_id: Some(2101),
            expect_normal_id: Some(2102),
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: Some(2103),
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ALPHA_MASK_TEX)
                .union(MaterialFeatureFlags::ALPHA_MASKED)
                .union(MaterialFeatureFlags::TWO_SIDED_FOLIAGE)
                .union(MaterialFeatureFlags::HAS_SUBSURFACE)
                .union(MaterialFeatureFlags::WIND_WPO),
            forbidden_flags: MaterialFeatureFlags::NORMAL_IS_BC5,
        },
        // 21. Synthetic Mod 3: Dwarven Megastructure (`RoughMetalAO_Map` -> Rmo, `WorldScale_CM`, `ModNormMap`, `MicroBump_N`)
        MaterialArchetypeCase {
            id: "mod_dwarven_megastructure",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_DwarvenVault_Masonry")
                .with_id(0x2003)
                .with_scalar("WorldScale_CM", 250.0)
                .with_scalar("MicroBumpStrength", 0.75)
                .with_texture(tex(
                    "Custom_Diff_Tex",
                    "/Game/Mods/Dwarf/DwarfStone_Diff",
                    2201,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "ModNormMap",
                    "/Game/Mods/Dwarf/DwarfStone_Bump",
                    2202,
                    TexturePixelFormat::Bc5,
                    Some(false),
                ))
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
                .with_texture(tex(
                    "MicroBump_N",
                    "/Game/Mods/Dwarf/DwarfChisel_Micro_N",
                    2204,
                    TexturePixelFormat::Bc5,
                    Some(false),
                )),
            expect_albedo_id: Some(2201),
            expect_normal_id: Some(2202),
            expect_orm_id: Some(2203),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: Some(2204),
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Rmo),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::DETAIL_NORMAL)
                .union(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED),
            forbidden_flags: MaterialFeatureFlags::WIND_WPO,
        },
        // 22. Synthetic Mod 4: Cyber-Tek Relic (`NeonCoreTint`, `SelfIllumTex`, `HDRBoost`, `ClearCoatLayer`, `MetalRoughAO`)
        MaterialArchetypeCase {
            id: "mod_cyber_tek_relic",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_CyberRelic_Altar")
                .with_id(0x2004)
                .with_vector("NeonCoreTint", [1.0, 0.15, 0.45, 1.0])
                .with_scalar("HDRBoost", 18.0)
                .with_scalar("ClearCoatLayer", 0.90)
                .with_texture(tex(
                    "MainTex",
                    "/Game/Mods/Cyber/Relic_Albedo",
                    2301,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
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
            expect_albedo_id: Some(2301),
            expect_normal_id: None,
            expect_orm_id: Some(2302),
            expect_emissive_id: Some(2303),
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Mrao),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::HAS_EMISSIVE_TEX)
                .union(MaterialFeatureFlags::CLEAR_COAT),
            forbidden_flags: MaterialFeatureFlags::UNLIT,
        },
        // 23. Synthetic Mod 5: Volcanic Basalt Cave (`LavaGlow_E`, `WorldScale_CM`, `WetRainMask`, unlabeled BC5 normal!)
        MaterialArchetypeCase {
            id: "mod_volcanic_basalt_cave",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_ModVolcano_BasaltWall")
                .with_id(0x2005)
                .with_scalar("WorldScale_CM", 300.0)
                .with_scalar("WetRainMask", 0.70)
                .with_scalar("GlowStrength", 11.0)
                .with_texture(tex(
                    "Basalt_Albedo_Col",
                    "/Game/Mods/Volcano/Basalt_Col",
                    2401,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                // Unlabeled parameter name, purely detected via BC5 normal format signal!
                .with_texture(tex(
                    "TexSlot_B",
                    "/Game/Mods/Volcano/Basalt_Surface",
                    2402,
                    TexturePixelFormat::Bc5,
                    Some(false),
                ))
                .with_texture(tex(
                    "LavaGlow_E",
                    "/Game/Mods/Volcano/Basalt_Lava_E",
                    2403,
                    TexturePixelFormat::Bc1,
                    Some(true),
                )),
            expect_albedo_id: Some(2401),
            expect_normal_id: Some(2402),
            expect_orm_id: None,
            expect_emissive_id: Some(2403),
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::NORMAL_IS_BC5)
                .union(MaterialFeatureFlags::HAS_EMISSIVE_TEX)
                .union(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED)
                .union(MaterialFeatureFlags::WETNESS_RESPONSE),
            forbidden_flags: MaterialFeatureFlags::TWO_SIDED_FOLIAGE,
        },
        // 24. Synthetic Mod 6: Steampunk Brass Gear (`Brass_BC`, `Patina_RMO`, `Scratch_Detail_NRM`, `MetalFactor`, `RoughFactor`)
        MaterialArchetypeCase {
            id: "mod_steampunk_brass_gear",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_Clockwork_Gear_Brass")
                .with_id(0x2006)
                .with_scalar("MetalFactor", 0.94)
                .with_scalar("RoughFactor", 0.28)
                .with_texture(tex(
                    "Brass_BC",
                    "/Game/Mods/Clockwork/Gear_BC",
                    2501,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "ModNormMap",
                    "/Game/Mods/Clockwork/Gear_NRM",
                    2502,
                    TexturePixelFormat::Bc5,
                    Some(false),
                ))
                .with_texture(
                    tex(
                        "Patina_RMO",
                        "/Game/Mods/Clockwork/Gear_RMO",
                        2503,
                        TexturePixelFormat::Bc1,
                        Some(false),
                    )
                    .with_compression(TextureCompression::Masks),
                )
                .with_texture(tex(
                    "Scratch_Detail_NRM",
                    "/Game/Mods/Clockwork/Scratch_Detail_NRM",
                    2504,
                    TexturePixelFormat::Bc5,
                    Some(false),
                )),
            expect_albedo_id: Some(2501),
            expect_normal_id: Some(2502),
            expect_orm_id: Some(2503),
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: Some(2504),
            expect_alpha_mask_id: None,
            expect_orm_swizzle: Some(OrmChannelSwizzle::Rmo),
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::HAS_ORM_TEX)
                .union(MaterialFeatureFlags::DETAIL_NORMAL),
            forbidden_flags: MaterialFeatureFlags::ALPHA_MASKED,
        },
        // 25. Synthetic Mod 7: Underwater Coral (`Reef_Diff`, `BacklightTint`, `BacklightPower`, `WaveFlutter`, `Translucent`)
        MaterialArchetypeCase {
            id: "mod_underwater_coral",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_ModReef_GlowingCoral")
                .with_id(0x2007)
                .with_blend_mode(UeBlendMode::Translucent)
                .with_shading_model(UeShadingModel::Subsurface)
                .with_vector("BacklightTint", [1.0, 0.45, 0.65, 1.0])
                .with_scalar("BacklightPower", 0.85)
                .with_scalar("WaveFlutter", 0.22)
                .with_texture(tex(
                    "Reef_Diff",
                    "/Game/Mods/Ocean/Coral_Diff",
                    2601,
                    TexturePixelFormat::Bc7,
                    Some(true),
                ))
                .with_texture(tex(
                    "BacklightMap",
                    "/Game/Mods/Ocean/Coral_Backlight",
                    2602,
                    TexturePixelFormat::Bc1,
                    Some(true),
                )),
            expect_albedo_id: Some(2601),
            expect_normal_id: None,
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: Some(2602),
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_SUBSURFACE)
                .union(MaterialFeatureFlags::HAS_SUBSURFACE_TEX)
                .union(MaterialFeatureFlags::WIND_WPO)
                .union(MaterialFeatureFlags::TRANSLUCENT)
                .union(MaterialFeatureFlags::WETNESS_RESPONSE),
            forbidden_flags: MaterialFeatureFlags::ALPHA_MASKED,
        },
        // 26. Synthetic Mod 8: Adversarial / Pathological Workshop Mod (NaN/Inf scalars, placeholder traps, sRGB normal trap)
        MaterialArchetypeCase {
            id: "mod_adversarial_nan_placeholder_fuzz",
            is_synthetic_workshop_mod: true,
            snapshot: RawUeMaterialSnapshot::new("MI_BrokenMod_FuzzTest")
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
                .with_texture(
                    tex(
                        "Custom_Diff_Tex",
                        "/Game/Mods/Chaos/RealWood_Alb",
                        2701,
                        TexturePixelFormat::Bc7,
                        Some(true),
                    )
                    .with_depth(1),
                )
                // sRGB-flagged fake normal must be rejected; real linear BC5 normal must win!
                .with_texture(
                    tex(
                        "Normal",
                        "/Game/Mods/Chaos/BadSrgb_Normal",
                        9902,
                        TexturePixelFormat::Bc7,
                        Some(true),
                    )
                    .with_depth(0),
                )
                .with_texture(
                    tex(
                        "ModNormMap",
                        "/Game/Mods/Chaos/RealWood_N",
                        2702,
                        TexturePixelFormat::Bc5,
                        Some(false),
                    )
                    .with_depth(1),
                )
                .with_texture(
                    tex(
                        "Emissive",
                        "T_Default_Emissive",
                        9903,
                        TexturePixelFormat::Bc1,
                        Some(true),
                    )
                    .with_depth(0),
                ),
            expect_albedo_id: Some(2701),
            expect_normal_id: Some(2702),
            expect_orm_id: None,
            expect_emissive_id: None,
            expect_subsurface_id: None,
            expect_detail_normal_id: None,
            expect_alpha_mask_id: None,
            expect_orm_swizzle: None,
            required_flags: MaterialFeatureFlags::HAS_ALBEDO_TEX
                .union(MaterialFeatureFlags::HAS_NORMAL_TEX)
                .union(MaterialFeatureFlags::NORMAL_IS_BC5),
            forbidden_flags: MaterialFeatureFlags::HAS_EMISSIVE_TEX,
        },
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
