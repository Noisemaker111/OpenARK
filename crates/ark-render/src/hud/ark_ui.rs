//! Native ARK: Survival Evolved UI asset cache (`UTexture2D`, `UFont`, `UPrimalItem::ItemIcon`,
//! local cooked map textures) and authentic ARK cyan-teal glass/9-slice/item-slot/stat-bar builders.
//!
//! Resolves ARK's own cooked UI textures and fonts from the player's local game files via
//! `StaticFindObject` / `StaticLoadObject` + PDB-verified CDO offsets (0 bytes downloaded from VPS),
//! pins loaded objects with `RF_RootSet` while active, and unpins everything in `on_deactivate()`
//! for crash-free `ark_payload.dll` hot-swaps.

use crate::game::field::{
    UObjectBase_ObjectFlags, UPrimalGameData_ItemQualityDefinitions, UPrimalItem_ItemIcon,
    UTexture_Resource,
};
use crate::hud::canvas::{Color, FontKind, palette};
use crate::hud::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
use crate::ue::{TArray, read, sym, wide};
use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// PDB-verified UE4 symbol names & offsets (`ShooterGame.pdb`)
// ---------------------------------------------------------------------------

const SYM_STATIC_FIND_OBJECT: &str =
    "?StaticFindObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W_N@Z";
const SYM_STATIC_LOAD_OBJECT: &str =
    "?StaticLoadObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@PEB_W2IPEAVUPackageMap@@_N@Z";
const SYM_STATIC_LOAD_CLASS: &str =
    "?StaticLoadClass@@YAPEAVUClass@@PEAV1@PEAVUObject@@PEB_W2IPEAVUPackageMap@@@Z";
const SYM_TEX2D_STATIC_CLASS: &str = "?StaticClass@UTexture2D@@SAPEAVUClass@@XZ";
const SYM_UFONT_STATIC_CLASS: &str = "?StaticClass@UFont@@SAPEAVUClass@@XZ";
const SYM_PRIMAL_ITEM_STATIC_CLASS: &str = "?StaticClass@UPrimalItem@@SAPEAVUClass@@XZ";
const SYM_UCLASS_STATIC_CLASS: &str = "?StaticClass@UClass@@SAPEAV1@XZ";
const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";

/// `ANY_PACKAGE` sentinel (`(UObject*)-1`) for `StaticFindObject`.
const ANY_PACKAGE: *mut c_void = usize::MAX as *mut c_void;
/// `EObjectFlags::RF_RootSet` keeps loaded UI textures/fonts alive while payload is active.
const RF_ROOT_SET: u32 = 0x0000_0080;

/// Verified `ShooterGame.pdb` offsets (audited in `ark-native-ui-blueprint.md`).
const UCLASS_CDO_OFF: usize = 0x00f8;
const UTEXTURE2D_STREAM_FLAGS_OFF: usize = 0x00e0;
const UTEXTURE2D_FORCE_RESIDENT_BIT: u8 = 1 << 4;
const UENGINE_GAME_SINGLETON_OFF: usize = 0x01d0;
const UPRIMAL_GLOBALS_GAMEDATA_OFF: usize = 0x0028;
const UPRIMAL_GLOBALS_GAMEDATA_OVERRIDE_OFF: usize = 0x0030;
const UPRIMAL_GAMEDATA_STATUS_DEFS_OFF: usize = 0x0078;
const STATUS_DEF_STRIDE: usize = 0x20;

// ---------------------------------------------------------------------------
// Exact ARK UI Texture & Font Catalog
// ---------------------------------------------------------------------------

/// Official cooked ARK `UTexture2D` assets under `/Game/PrimalEarth/...`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum ArkUiTex {
    // Panels, glass fills & borders (9-slice / backdrop)
    BigBackground,
    BorderBg,
    PanelBorderHighlight,
    BaseBorderNormal,
    BaseBorderBold,
    BaseBorderHighlight,
    BaseBoxProgressbar,
    SplittingLine,
    PanelTabTextGlow,
    ToolTipBg,
    StatTabSeparator,
    // Buttons (9-slice)
    StatsBtnNormal,
    StatsBtnHover,
    StatsBtnPressed,
    StatsBtnDangerNormal,
    StatsBtnDangerHover,
    StatsBtnDangerPressed,
    // Inventory & hotbar slots
    ItemNormalBox,
    ItemHighlightBox,
    ItemSelectedBox,
    ItemQualityOverlay,
    SlotEquippedOverlay,
    WeaponSelectionBox,
    // All 11 official white tintable StatsIcons/*
    StatHealth,
    StatStamina,
    StatOxygen,
    StatFood,
    StatWater,
    StatWeight,
    StatMelee,
    StatSpeed,
    StatFortitude,
    StatTorpor,
    StatCrafting,
    // World, map, bed, death & dialog icons
    IconBedSelected,
    IconBedUnselected,
    IconBedUnavailable,
    IconPlayerCorpse,
    SkullIcon,
    IconMapMarker,
    PoiArrow,
    PoiLocation,
    CircleGlow,
    GenderMale,
    GenderFemale,
    ExitIcon,
    IconSettings,
    IconSearch,
    DinoPteroHead,
    DinoOtterHead,
}

impl ArkUiTex {
    /// Exact UE4 cooked asset object path for `StaticFindObject` / `StaticLoadObject`.
    pub const fn unreal_path(self) -> &'static str {
        match self {
            Self::BigBackground => "/Game/PrimalEarth/UI/Inventory/Textures/FullBgAnim/Big_Background.Big_Background",
            Self::BorderBg => "/Game/PrimalEarth/UI/Inventory/Textures/BorderBg.BorderBg",
            Self::PanelBorderHighlight => "/Game/PrimalEarth/UI/Inventory/Textures/PanelBorderHighlight.PanelBorderHighlight",
            Self::BaseBorderNormal => "/Game/PrimalEarth/UI/Textures/BaseBorderNormal.BaseBorderNormal",
            Self::BaseBorderBold => "/Game/PrimalEarth/UI/Textures/BaseBorderBold.BaseBorderBold",
            Self::BaseBorderHighlight => "/Game/PrimalEarth/UI/Textures/BaseBorderHighlight.BaseBorderHighlight",
            Self::BaseBoxProgressbar => "/Game/PrimalEarth/UI/Textures/BaseBoxProgressbar.BaseBoxProgressbar",
            Self::SplittingLine => "/Game/PrimalEarth/UI/Textures/SplittingLine.SplittingLine",
            Self::PanelTabTextGlow => "/Game/PrimalEarth/UI/Textures/PanelTabTextGlow.PanelTabTextGlow",
            Self::ToolTipBg => "/Game/PrimalEarth/UI/Textures/ToolTipBg.ToolTipBg",
            Self::StatTabSeparator => "/Game/PrimalEarth/UI/Inventory/Textures/StatTabSeparator.StatTabSeparator",
            Self::StatsBtnNormal => "/Game/PrimalEarth/UI/Inventory/Textures/StatsButtonNormal.StatsButtonNormal",
            Self::StatsBtnHover => "/Game/PrimalEarth/UI/Inventory/Textures/StatsButtonHover.StatsButtonHover",
            Self::StatsBtnPressed => "/Game/PrimalEarth/UI/Inventory/Textures/StatsButtonPressed.StatsButtonPressed",
            Self::StatsBtnDangerNormal => "/Game/PrimalEarth/UI/Inventory/Textures/StatsButtonNormal_Danger.StatsButtonNormal_Danger",
            Self::StatsBtnDangerHover => "/Game/PrimalEarth/UI/Inventory/Textures/StatsButtonHover_Danger.StatsButtonHover_Danger",
            Self::StatsBtnDangerPressed => "/Game/PrimalEarth/UI/Inventory/Textures/StatsButtonPressed_Danger.StatsButtonPressed_Danger",
            Self::ItemNormalBox => "/Game/PrimalEarth/UI/Inventory/Textures/ItemNormalBox.ItemNormalBox",
            Self::ItemHighlightBox => "/Game/PrimalEarth/UI/Inventory/Textures/ItemHighlightBox.ItemHighlightBox",
            Self::ItemSelectedBox => "/Game/PrimalEarth/UI/Inventory/Textures/ItemSelectedBox.ItemSelectedBox",
            Self::ItemQualityOverlay => "/Game/PrimalEarth/UI/Textures/Slot_Item_Quality_Overlay_BG.Slot_Item_Quality_Overlay_BG",
            Self::SlotEquippedOverlay => "/Game/PrimalEarth/UI/Inventory/Textures/SlotEquippedBgOverlay.SlotEquippedBgOverlay",
            Self::WeaponSelectionBox => "/Game/PrimalEarth/Test/WeaponSelectionBox.WeaponSelectionBox",
            Self::StatHealth => "/Game/PrimalEarth/UI/Textures/StatsIcons/Health_Icon.Health_Icon",
            Self::StatStamina => "/Game/PrimalEarth/UI/Textures/StatsIcons/Stamina_Icon.Stamina_Icon",
            Self::StatOxygen => "/Game/PrimalEarth/UI/Textures/StatsIcons/O2_Icon.O2_Icon",
            Self::StatFood => "/Game/PrimalEarth/UI/Textures/StatsIcons/Food_Icon.Food_Icon",
            Self::StatWater => "/Game/PrimalEarth/UI/Textures/StatsIcons/Water_Icon.Water_Icon",
            Self::StatWeight => "/Game/PrimalEarth/UI/Textures/StatsIcons/Weight_Icon.Weight_Icon",
            Self::StatMelee => "/Game/PrimalEarth/UI/Textures/StatsIcons/Melee_Icon.Melee_Icon",
            Self::StatSpeed => "/Game/PrimalEarth/UI/Textures/StatsIcons/Speed_Icon.Speed_Icon",
            Self::StatFortitude => "/Game/PrimalEarth/UI/Textures/StatsIcons/Fortitude_Icon.Fortitude_Icon",
            Self::StatTorpor => "/Game/PrimalEarth/UI/Textures/StatsIcons/Torpid_Icon.Torpid_Icon",
            Self::StatCrafting => "/Game/PrimalEarth/UI/Textures/StatsIcons/CraftSpeed_Icon.CraftSpeed_Icon",
            Self::IconBedSelected => "/Game/PrimalEarth/UI/Textures/IconBedSelected.IconBedSelected",
            Self::IconBedUnselected => "/Game/PrimalEarth/UI/Textures/IconBedUnselected.IconBedUnselected",
            Self::IconBedUnavailable => "/Game/PrimalEarth/UI/Textures/IconBedUnavailable.IconBedUnavailable",
            Self::IconPlayerCorpse => "/Game/PrimalEarth/UI/Textures/IconPlayerCorpse.IconPlayerCorpse",
            Self::SkullIcon => "/Game/PrimalEarth/Test/SkullIcon.SkullIcon",
            Self::IconMapMarker => "/Game/PrimalEarth/UI/Textures/IconMapMarker.IconMapMarker",
            Self::PoiArrow => "/Game/PrimalEarth/UI/Textures/T_UI_HUDPointOfInterest_PointerArrow.T_UI_HUDPointOfInterest_PointerArrow",
            Self::PoiLocation => "/Game/PrimalEarth/UI/Textures/T_UI_HUDPointOfInterest_Location.T_UI_HUDPointOfInterest_Location",
            Self::CircleGlow => "/Game/PrimalEarth/UI/Textures/T_CircleGlow.T_CircleGlow",
            Self::GenderMale => "/Game/PrimalEarth/UI/Textures/Gender_Small_Male.Gender_Small_Male",
            Self::GenderFemale => "/Game/PrimalEarth/UI/Textures/Gender_Small_Female.Gender_Small_Female",
            Self::ExitIcon => "/Game/PrimalEarth/UI/Textures/ExitIcon.ExitIcon",
            Self::IconSettings => "/Game/PrimalEarth/UI/Textures/IconAdvancedSettings.IconAdvancedSettings",
            Self::IconSearch => "/Game/PrimalEarth/UI/Textures/IconSearch.IconSearch",
            Self::DinoPteroHead => "/Game/PrimalEarth/UI/Empty_PteranadonHead_Icon.Empty_PteranadonHead_Icon",
            Self::DinoOtterHead => "/Game/PrimalEarth/UI/Empty_OtterHead_Icon.Empty_OtterHead_Icon",
        }
    }

    /// Stable key matching the exported PNG asset bundle in offline HTML5 previews.
    pub const fn key(self) -> &'static str {
        match self {
            Self::BigBackground => "big_background",
            Self::BorderBg => "border_panel_bg",
            Self::PanelBorderHighlight => "border_panel_highlight",
            Self::BaseBorderNormal => "border_normal",
            Self::BaseBorderBold => "border_bold",
            Self::BaseBorderHighlight => "border_highlight",
            Self::BaseBoxProgressbar => "border_progressbar",
            Self::SplittingLine => "panel_divider",
            Self::PanelTabTextGlow => "panel_tab_text_glow",
            Self::ToolTipBg => "panel_bg_tooltip",
            Self::StatTabSeparator => "stat_tab_separator",
            Self::StatsBtnNormal => "button_normal",
            Self::StatsBtnHover => "button_hover",
            Self::StatsBtnPressed => "button_pressed",
            Self::StatsBtnDangerNormal => "button_danger_normal",
            Self::StatsBtnDangerHover => "button_danger_hover",
            Self::StatsBtnDangerPressed => "button_danger_pressed",
            Self::ItemNormalBox => "slot_normal",
            Self::ItemHighlightBox => "slot_highlight",
            Self::ItemSelectedBox => "slot_selected",
            Self::ItemQualityOverlay => "slot_quality_overlay",
            Self::SlotEquippedOverlay => "slot_equipped_overlay",
            Self::WeaponSelectionBox => "weapon_selection_box",
            Self::StatHealth => "stat_health",
            Self::StatStamina => "stat_stamina",
            Self::StatOxygen => "stat_oxygen",
            Self::StatFood => "stat_food",
            Self::StatWater => "stat_water",
            Self::StatWeight => "stat_weight",
            Self::StatMelee => "stat_melee",
            Self::StatSpeed => "stat_speed",
            Self::StatFortitude => "stat_fortitude",
            Self::StatTorpor => "stat_torpor",
            Self::StatCrafting => "stat_crafting",
            Self::IconBedSelected => "map_bed_selected",
            Self::IconBedUnselected => "map_bed_unselected",
            Self::IconBedUnavailable => "map_bed_unavailable",
            Self::IconPlayerCorpse => "map_death_corpse",
            Self::SkullIcon => "skull_icon",
            Self::IconMapMarker => "map_marker",
            Self::PoiArrow => "poi_arrow",
            Self::PoiLocation => "poi_location",
            Self::CircleGlow => "circle_glow",
            Self::GenderMale => "gender_male",
            Self::GenderFemale => "gender_female",
            Self::ExitIcon => "button_close",
            Self::IconSettings => "icon_settings",
            Self::IconSearch => "icon_search",
            Self::DinoPteroHead => "dino_ptero_head",
            Self::DinoOtterHead => "dino_otter_head",
        }
    }

    /// UV slice margin (0.0..0.48) matching each cooked 9-slice asset's corner pixels.
    pub const fn uv_border(self) -> f32 {
        match self {
            // 9x9 BGRA8 9-slice assets have a 3px border -> 3/9 = 0.333
            Self::BorderBg
            | Self::PanelBorderHighlight
            | Self::BaseBorderNormal
            | Self::BaseBorderBold
            | Self::BaseBorderHighlight
            | Self::BaseBoxProgressbar
            | Self::ItemSelectedBox => 0.333,
            // 16x16 DXT5 beveled buttons have a 4px rim -> 4/16 = 0.25
            Self::StatsBtnNormal
            | Self::StatsBtnHover
            | Self::StatsBtnPressed
            | Self::StatsBtnDangerNormal
            | Self::StatsBtnDangerHover
            | Self::StatsBtnDangerPressed => 0.25,
            Self::ToolTipBg => 0.14,
            _ => 0.20,
        }
    }

    /// Maps `EPrimalCharacterStatusValue` index (`0..11`) to its official `StatsIcons/*` texture.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn for_status_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::StatHealth),
            1 => Some(Self::StatStamina),
            2 => Some(Self::StatTorpor),
            3 => Some(Self::StatOxygen),
            4 => Some(Self::StatFood),
            5 => Some(Self::StatWater),
            7 => Some(Self::StatWeight),
            8 => Some(Self::StatMelee),
            9 => Some(Self::StatSpeed),
            10 => Some(Self::StatFortitude),
            11 => Some(Self::StatCrafting),
            _ => None,
        }
    }

    /// True ONLY for 9-slice panel/button/slot frames that may safely draw a solid ARK color
    /// fallback while textures finish streaming. Non-panel icons (`SkullIcon`, `PoiLocation`,
    /// `PoiArrow`, `CircleGlow`, etc.) MUST return `false` so they NEVER draw a solid blue/teal box!
    pub const fn is_panel_frame(self) -> bool {
        matches!(
            self,
            Self::BigBackground
                | Self::BorderBg
                | Self::PanelBorderHighlight
                | Self::BaseBorderNormal
                | Self::BaseBorderBold
                | Self::BaseBorderHighlight
                | Self::BaseBoxProgressbar
                | Self::ToolTipBg
                | Self::StatsBtnNormal
                | Self::StatsBtnHover
                | Self::StatsBtnPressed
                | Self::StatsBtnDangerNormal
                | Self::StatsBtnDangerHover
                | Self::StatsBtnDangerPressed
                | Self::ItemNormalBox
                | Self::ItemHighlightBox
                | Self::ItemSelectedBox
        )
    }

    /// Exact fallback `(fill, border)` colors from decoded `.uasset` pixels when a texture isn't loaded.
    /// Non-panel icons return fully transparent `(a = 0)` so they NEVER render a solid blue/teal square!
    pub const fn fallback_colors(self) -> (Color, Color) {
        match self {
            Self::BigBackground => (palette::ARK_PANEL_GLASS, palette::ARK_BEVEL),
            Self::BorderBg => (palette::ARK_INNER_DARK, palette::ARK_BEVEL),
            Self::PanelBorderHighlight => (Color::rgba(0.0, 0.0, 0.0, 0.0), palette::ARK_HIGHLIGHT),
            Self::BaseBorderNormal | Self::BaseBoxProgressbar => (palette::ARK_INNER_DARK, palette::ARK_RIM),
            Self::BaseBorderBold | Self::BaseBorderHighlight => (palette::ARK_INNER_DARK, palette::ARK_HIGHLIGHT),
            Self::ToolTipBg => (Color::hex(0x06485C, 0.94), palette::ARK_RIM),
            Self::StatsBtnNormal => (palette::ARK_BTN_NORMAL, palette::ARK_BTN_RIM),
            Self::StatsBtnHover => (palette::ARK_BTN_NORMAL, palette::ARK_BTN_HOVER_RIM),
            Self::StatsBtnPressed => (palette::ARK_BTN_PRESSED, palette::ARK_BTN_HOVER_RIM),
            Self::StatsBtnDangerNormal => (palette::ARK_DANGER_NORMAL, palette::ARK_DANGER_RIM),
            Self::StatsBtnDangerHover => (palette::ARK_DANGER_NORMAL, palette::ARK_DANGER_HOVER_RIM),
            Self::StatsBtnDangerPressed => (palette::ARK_DANGER_PRESSED, palette::ARK_DANGER_HOVER_RIM),
            Self::ItemNormalBox | Self::ItemHighlightBox => (palette::ARK_SLOT_BG, palette::ARK_SLOT_RIM),
            Self::ItemSelectedBox => (palette::ARK_SLOT_SEL_BG, palette::ARK_SLOT_SEL_RIM),
            _ => (Color::rgba(0.0, 0.0, 0.0, 0.0), Color::rgba(0.0, 0.0, 0.0, 0.0)),
        }
    }
}

/// Official cooked ARK UI font paths for `TextStyle`.
pub const fn font_unreal_path(style: TextStyle) -> &'static str {
    match style {
        TextStyle::HeaderGoBold => "/Game/PrimalEarth/UI/Fonts/GoBoldRegular30.GoBoldRegular30",
        TextStyle::UiSemiBold | TextStyle::StatValue => {
            "/Game/PrimalEarth/UI/Fonts/OpenSansSemiBold30-em34.OpenSansSemiBold30-em34"
        }
        TextStyle::HudShadowed => "/Game/PrimalEarth/UI/Fonts/OpenSansRegular30-em34.OpenSansRegular30-em34",
    }
}

/// Official local cooked ARK map texture paths per map name (0 bytes downloaded over network!).
pub fn local_map_texture_paths(map_name: &str, terrain: bool) -> &'static [&'static str] {
    let lower = map_name.trim().to_ascii_lowercase();
    if lower.contains("ragnarok") {
        &[
            "/Game/Mods/Ragnarok/Custom_Assets/Map/RagMap_SE_REV.RagMap_SE_REV",
            "/Game/PrimalEarth/WeaponGPS/Textures/pagesTopSnow_Drawn_MAP_BC.pagesTopSnow_Drawn_MAP_BC",
        ]
    } else if lower.contains("aberration") {
        if terrain {
            &[
                "/Game/Aberration/WeaponMap/Textures/MapAberrationTwitchCon.MapAberrationTwitchCon",
                "/Game/Aberration/WeaponMap/Textures/RespawnMapTwitchCon.RespawnMapTwitchCon",
            ]
        } else {
            &[
                "/Game/Aberration/WeaponMap/Textures/RespawnMapTwitchCon.RespawnMapTwitchCon",
                "/Game/Aberration/WeaponMap/Textures/MapAberrationTwitchCon.MapAberrationTwitchCon",
            ]
        }
    } else if lower.contains("extinction") {
        if terrain {
            &[
                "/Game/Extinction/WeaponMap/Textures/T_PagesTop_GPSExtinction_D_1024x1024.T_PagesTop_GPSExtinction_D_1024x1024",
                "/Game/Extinction/WeaponMap/Textures/SpawnMapFilledExtinction.SpawnMapFilledExtinction",
            ]
        } else {
            &[
                "/Game/Extinction/WeaponMap/Textures/SpawnMapFilledExtinction.SpawnMapFilledExtinction",
                "/Game/Extinction/WeaponMap/Textures/T_PagesTop_GPSExtinction_D_1024x1024.T_PagesTop_GPSExtinction_D_1024x1024",
            ]
        }
    } else if lower.contains("gen2") || lower.contains("genesis2") {
        &["/Game/Genesis2/UI/Gen2_Map.Gen2_Map"]
    } else if lower.contains("genesis") {
        if terrain {
            &[
                "/Game/Genesis/UI/Map/GenesisHandmadeMapV1.GenesisHandmadeMapV1",
                "/Game/Genesis/UI/Map/GenesisMapV1.GenesisMapV1",
            ]
        } else {
            &[
                "/Game/Genesis/UI/Map/GenesisMapV1.GenesisMapV1",
                "/Game/Genesis/UI/Map/GenesisHandmadeMapV1.GenesisHandmadeMapV1",
            ]
        }
    } else if lower.contains("scorched") {
        &["/Game/ScorchedEarth/WeaponMap/Textures/SpawnMapFilledScorched.SpawnMapFilledScorched"]
    } else if lower.contains("center") {
        &["/Game/Mods/TheCenter/Assets/Textures/Map/SpawnMapFilledCenter.SpawnMapFilledCenter"]
    } else if lower.contains("crystal") {
        &["/Game/Mods/CrystalIsles/Textures/MapCrystalisland_UI.MapCrystalisland_UI"]
    } else if lower.contains("lostisland") {
        &["/Game/Mods/LostIsland/Assets/UI/LostIslandsMap_Handraw.LostIslandsMap_Handraw"]
    } else if lower.contains("fjordur") {
        &["/Game/Mods/FjordurOfficial/Assets/Textures/MAP/FJ-UIMap.FJ-UIMap"]
    } else if terrain {
        &[
            "/Game/PrimalEarth/WeaponGPS/Textures/pagesTopSnow_Drawn_MAP_BC.pagesTopSnow_Drawn_MAP_BC",
            "/Game/PrimalEarth/UI/Textures/SpawnMapFilled.SpawnMapFilled",
        ]
    } else {
        &[
            "/Game/PrimalEarth/UI/Textures/SpawnMapFilled.SpawnMapFilled",
            "/Game/PrimalEarth/WeaponGPS/Textures/pagesTopSnow_Drawn_MAP_BC.pagesTopSnow_Drawn_MAP_BC",
        ]
    }
}

// ---------------------------------------------------------------------------
// Lazy, Hot-Swap-Safe Runtime Asset Resolver (`ArkUiAssetCache`)
// ---------------------------------------------------------------------------

type StaticFindObjectFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const u16, bool) -> *mut c_void;
type StaticLoadObjectFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const u16,
    *const u16,
    u32,
    *mut c_void,
    bool,
) -> *mut c_void;
type StaticLoadClassFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const u16,
    *const u16,
    u32,
    *mut c_void,
) -> *mut c_void;
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;

struct LoaderFns {
    find_obj: StaticFindObjectFn,
    load_obj: Option<StaticLoadObjectFn>,
    load_cls: Option<StaticLoadClassFn>,
    tex2d_cls: StaticClassFn,
    font_cls: Option<StaticClassFn>,
    item_cls: Option<StaticClassFn>,
    uclass_cls: Option<StaticClassFn>,
    gengine_addr: usize,
}

static LOADER_FNS: OnceLock<Option<LoaderFns>> = OnceLock::new();

fn loader_fns() -> Option<&'static LoaderFns> {
    LOADER_FNS
        .get_or_init(|| {
            let (Some(fo), Some(tc)) = (sym(SYM_STATIC_FIND_OBJECT), sym(SYM_TEX2D_STATIC_CLASS)) else {
                return None;
            };
            Some(unsafe {
                LoaderFns {
                    find_obj: std::mem::transmute(fo),
                    load_obj: sym(SYM_STATIC_LOAD_OBJECT).map(|a| std::mem::transmute(a)),
                    load_cls: sym(SYM_STATIC_LOAD_CLASS).map(|a| std::mem::transmute(a)),
                    tex2d_cls: std::mem::transmute(tc),
                    font_cls: sym(SYM_UFONT_STATIC_CLASS).map(|a| std::mem::transmute(a)),
                    item_cls: sym(SYM_PRIMAL_ITEM_STATIC_CLASS).map(|a| std::mem::transmute(a)),
                    uclass_cls: sym(SYM_UCLASS_STATIC_CLASS).map(|a| std::mem::transmute(a)),
                    gengine_addr: sym(SYM_GENGINE).unwrap_or(0),
                }
            })
        })
        .as_ref()
}

/// Retry cooldown after a failed (`0`) asset lookup so late-streaming cooked textures recover
/// instead of staying missing for the entire session.
const MISS_RETRY_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct CachedRes {
    #[allow(dead_code)]
    obj: usize,
    res: usize,
    retry_after: Option<Instant>,
}

impl CachedRes {
    fn hit(obj: usize, res: usize) -> Self {
        Self { obj, res, retry_after: None }
    }

    fn miss(now: Instant) -> Self {
        Self { obj: 0, res: 0, retry_after: Some(now + MISS_RETRY_COOLDOWN) }
    }

    fn ready(&self, now: Instant) -> Option<usize> {
        if self.res >= 0x10000 {
            Some(self.res)
        } else if self.retry_after.is_some_and(|until| now < until) {
            Some(0)
        } else {
            None
        }
    }
}

#[derive(Default)]
struct ArkUiAssetCache {
    textures: HashMap<ArkUiTex, CachedRes>,
    fonts: HashMap<u8, CachedRes>,
    item_icons: HashMap<String, CachedRes>,
    local_maps: HashMap<(String, bool), CachedRes>,
    pinned_objects: Vec<usize>,
}

static CACHE: OnceLock<Mutex<ArkUiAssetCache>> = OnceLock::new();

fn cache() -> &'static Mutex<ArkUiAssetCache> {
    CACHE.get_or_init(|| Mutex::new(ArkUiAssetCache::default()))
}

unsafe fn pin_uobject(cache: &mut ArkUiAssetCache, obj: usize) {
    if obj >= 0x10000 && !cache.pinned_objects.contains(&obj) {
        let flags_ptr = (obj + UObjectBase_ObjectFlags) as *mut u32;
        unsafe { *flags_ptr |= RF_ROOT_SET };
        cache.pinned_objects.push(obj);
    }
}

unsafe fn force_tex_resident_and_resource(tex: *mut c_void) -> usize {
    if (tex as usize) < 0x10000 {
        return 0;
    }
    let flags_ptr = (tex as usize + UTEXTURE2D_STREAM_FLAGS_OFF) as *mut u8;
    unsafe { *flags_ptr |= UTEXTURE2D_FORCE_RESIDENT_BIT };
    let res: *const c_void = unsafe { read(tex, UTexture_Resource) };
    if (res as usize) >= 0x10000 { res as usize } else { 0 }
}

unsafe fn find_or_load_uobject(
    f: &LoaderFns,
    cls: *mut c_void,
    unreal_path: &str,
) -> *mut c_void {
    if (cls as usize) < 0x10000 || unreal_path.is_empty() {
        return std::ptr::null_mut();
    }
    let w = wide(unreal_path);
    let found = unsafe { (f.find_obj)(cls, ANY_PACKAGE, w.as_ptr(), false) };
    if (found as usize) >= 0x10000 {
        return found;
    }
    if let Some(load) = f.load_obj {
        let loaded = unsafe {
            load(
                cls,
                std::ptr::null_mut(),
                w.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                true,
            )
        };
        if (loaded as usize) >= 0x10000 {
            return loaded;
        }
    }
    std::ptr::null_mut()
}

/// Reads `UPrimalGameData*` from `GEngine->GameSingleton->PrimalGameDataOverride` (fallback `PrimalGameData`).
unsafe fn current_primal_game_data(f: &LoaderFns) -> *const c_void {
    if f.gengine_addr < 0x10000 {
        return std::ptr::null();
    }
    let engine: *const c_void = unsafe { *(f.gengine_addr as *const *const c_void) };
    if (engine as usize) < 0x10000 {
        return std::ptr::null();
    }
    let globals: *const c_void = unsafe { read(engine, UENGINE_GAME_SINGLETON_OFF) };
    if (globals as usize) < 0x10000 {
        return std::ptr::null();
    }
    let ovr: *const c_void = unsafe { read(globals, UPRIMAL_GLOBALS_GAMEDATA_OVERRIDE_OFF) };
    if (ovr as usize) >= 0x10000 {
        return ovr;
    }
    let base: *const c_void = unsafe { read(globals, UPRIMAL_GLOBALS_GAMEDATA_OFF) };
    if (base as usize) >= 0x10000 { base } else { std::ptr::null() }
}

/// Resolves a cooked ARK `UTexture2D` `FTexture*` pointer lazily on the Game Thread.
/// Returns `0` cleanly when running offline (unit tests) or if the asset is unavailable.
pub fn resolve_ui_tex(tex: ArkUiTex) -> usize {
    let now = Instant::now();
    if let Ok(c) = cache().lock() {
        if let Some(entry) = c.textures.get(&tex) {
            if let Some(res) = entry.ready(now) {
                return res;
            }
        }
    }
    let Some(f) = loader_fns() else {
        return 0;
    };
    let mut obj = std::ptr::null_mut();

    // Fast path for Stat icons: check already-resident `UPrimalGameData::StatusValueDefinitions` first (0 disk I/O).
    let status_idx = match tex {
        ArkUiTex::StatHealth => Some(0usize),
        ArkUiTex::StatStamina => Some(1),
        ArkUiTex::StatTorpor => Some(2),
        ArkUiTex::StatOxygen => Some(3),
        ArkUiTex::StatFood => Some(4),
        ArkUiTex::StatWater => Some(5),
        ArkUiTex::StatWeight => Some(7),
        ArkUiTex::StatMelee => Some(8),
        ArkUiTex::StatSpeed => Some(9),
        ArkUiTex::StatFortitude => Some(10),
        ArkUiTex::StatCrafting => Some(11),
        _ => None,
    };
    if let Some(idx) = status_idx {
        let gd = unsafe { current_primal_game_data(f) };
        if (gd as usize) >= 0x10000 {
            let icon_ptr: *mut c_void =
                unsafe { read(gd, UPRIMAL_GAMEDATA_STATUS_DEFS_OFF + idx * STATUS_DEF_STRIDE) };
            if (icon_ptr as usize) >= 0x10000 {
                obj = icon_ptr;
            }
        }
    }

    if (obj as usize) < 0x10000 {
        let cls = unsafe { (f.tex2d_cls)() };
        obj = unsafe { find_or_load_uobject(f, cls, tex.unreal_path()) };
    }
    let res = unsafe { force_tex_resident_and_resource(obj) };
    if let Ok(mut c) = cache().lock() {
        if res >= 0x10000 {
            unsafe { pin_uobject(&mut c, obj as usize) };
            c.textures.insert(tex, CachedRes::hit(obj as usize, res));
        } else {
            c.textures.insert(tex, CachedRes::miss(now));
        }
    }
    res
}

/// Convenience helper returning a `TextureRef::ArkUi` bound to its live `FTexture*` resource (or `0` offline).
#[inline]
pub fn tex_ref(tex: ArkUiTex) -> TextureRef {
    TextureRef::ArkUi { tex, native_res: resolve_ui_tex(tex) }
}

/// Resolves an official ARK `UFont*` (`GoBoldRegular30`, `OpenSansSemiBold30-em34`, `OpenSansRegular30-em34`)
/// lazily on the Game Thread. Returns null cleanly when offline so `CanvasCtx` falls back to `AShooterHUD` fonts.
pub fn resolve_font(style: TextStyle) -> *mut c_void {
    let key = style.cache_idx();
    let now = Instant::now();
    if let Ok(c) = cache().lock() {
        if let Some(entry) = c.fonts.get(&key) {
            if let Some(ptr) = entry.ready(now) {
                return ptr as *mut c_void;
            }
        }
    }
    let Some(f) = loader_fns() else {
        return std::ptr::null_mut();
    };
    let Some(font_cls_fn) = f.font_cls else {
        return std::ptr::null_mut();
    };
    let cls = unsafe { font_cls_fn() };
    let obj = unsafe { find_or_load_uobject(f, cls, font_unreal_path(style)) };
    let ptr = if (obj as usize) >= 0x10000 { obj as usize } else { 0 };
    if let Ok(mut c) = cache().lock() {
        if ptr >= 0x10000 {
            unsafe { pin_uobject(&mut c, ptr) };
            c.fonts.insert(key, CachedRes::hit(ptr, ptr));
        } else {
            c.fonts.insert(key, CachedRes::miss(now));
        }
    }
    ptr as *mut c_void
}

/// Resolves ANY vanilla or modded `UPrimalItem::ItemIcon` `FTexture*` directly from its cooked
/// blueprint class path (`bp_path` -> `UClass*` -> `CDO + 0x05f0` -> `UTexture::Resource`).
pub fn resolve_item_icon(bp_path: &str) -> usize {
    let bp = bp_path.trim();
    if bp.is_empty() {
        return 0;
    }
    let now = Instant::now();
    if let Ok(c) = cache().lock() {
        if let Some(entry) = c.item_icons.get(bp) {
            if let Some(res) = entry.ready(now) {
                return res;
            }
        }
    }
    let Some(f) = loader_fns() else {
        return 0;
    };
    let mut cls_obj = std::ptr::null_mut();
    let w = wide(bp);
    if let Some(uclass_fn) = f.uclass_cls {
        let uclass_cls = unsafe { uclass_fn() };
        if (uclass_cls as usize) >= 0x10000 {
            cls_obj = unsafe { (f.find_obj)(uclass_cls, ANY_PACKAGE, w.as_ptr(), false) };
        }
    }
    if (cls_obj as usize) < 0x10000 {
        if let (Some(load_cls), Some(item_cls_fn)) = (f.load_cls, f.item_cls) {
            let item_base = unsafe { item_cls_fn() };
            if (item_base as usize) >= 0x10000 {
                cls_obj = unsafe {
                    load_cls(item_base, std::ptr::null_mut(), w.as_ptr(), std::ptr::null(), 0, std::ptr::null_mut())
                };
            }
        }
    }
    let mut icon_obj = std::ptr::null_mut();
    let mut res = 0usize;
    if (cls_obj as usize) >= 0x10000 {
        let cdo: *const c_void = unsafe { read(cls_obj, UCLASS_CDO_OFF) };
        if (cdo as usize) >= 0x10000 {
            let icon: *mut c_void = unsafe { read(cdo, UPrimalItem_ItemIcon) };
            if (icon as usize) >= 0x10000 {
                icon_obj = icon;
                res = unsafe { force_tex_resident_and_resource(icon) };
            }
        }
    }
    if let Ok(mut c) = cache().lock() {
        if res >= 0x10000 {
            unsafe { pin_uobject(&mut c, icon_obj as usize) };
            c.item_icons.insert(bp.to_string(), CachedRes::hit(icon_obj as usize, res));
        } else {
            c.item_icons.insert(bp.to_string(), CachedRes::miss(now));
        }
    }
    res
}

/// Resolves the official cooked local ARK map texture for `map_name` (`0` bytes downloaded from VPS!).
pub fn resolve_local_map_tex(map_name: &str, terrain: bool) -> usize {
    let key = (map_name.to_ascii_lowercase(), terrain);
    let now = Instant::now();
    if let Ok(c) = cache().lock() {
        if let Some(entry) = c.local_maps.get(&key) {
            if let Some(res) = entry.ready(now) {
                return res;
            }
        }
    }
    let Some(f) = loader_fns() else {
        return 0;
    };
    let cls = unsafe { (f.tex2d_cls)() };
    let mut found_obj = std::ptr::null_mut();
    let mut res = 0usize;
    for path in local_map_texture_paths(map_name, terrain) {
        let obj = unsafe { find_or_load_uobject(f, cls, path) };
        let r = unsafe { force_tex_resident_and_resource(obj) };
        if r >= 0x10000 {
            found_obj = obj;
            res = r;
            break;
        }
    }
    if let Ok(mut c) = cache().lock() {
        if res >= 0x10000 {
            unsafe { pin_uobject(&mut c, found_obj as usize) };
            c.local_maps.insert(key, CachedRes::hit(found_obj as usize, res));
        } else {
            c.local_maps.insert(key, CachedRes::miss(now));
        }
    }
    res
}

/// Reads the live `ItemQualityDefinitions[quality].QualityColor` from `UPrimalGameData` when available,
/// falling back to the exact verified 6-tier `ItemQualityDefinitions` sRGB colors.
pub fn resolve_quality_color(quality: u8) -> Color {
    if let Some(f) = loader_fns() {
        let gd = unsafe { current_primal_game_data(f) };
        if (gd as usize) >= 0x10000 {
            let arr = unsafe {
                &*((gd as *const u8).add(UPrimalGameData_ItemQualityDefinitions) as *const TArray<u8>)
            };
            let idx = quality as i32;
            let stride = crate::game::size::FPrimalItemQuality.max(0x30);
            if (arr.data as usize) >= 0x10000 && idx >= 0 && idx < arr.num && arr.num <= 32 {
                let linear: [f32; 4] =
                    unsafe { read(arr.data.add(idx as usize * stride).cast(), 0) };
                if linear.iter().all(|v| v.is_finite()) {
                    // Convert linear RGB back to sRGB for our Color representation.
                    let to_srgb = |v: f32| v.clamp(0.0, 1.0).powf(1.0 / 2.2);
                    return Color::rgba(to_srgb(linear[0]), to_srgb(linear[1]), to_srgb(linear[2]), 1.0);
                }
            }
        }
    }
    match quality {
        1 => palette::QUALITY_RAMSHACKLE,
        2 => palette::QUALITY_APPRENTICE,
        3 => palette::QUALITY_JOURNEYMAN,
        4 => palette::QUALITY_MASTERCRAFT,
        5.. => palette::QUALITY_ASCENDANT,
        _ => palette::QUALITY_PRIMITIVE,
    }
}

/// Releases every `RF_RootSet` pin held by `ArkUiAssetCache` on `ark_payload_deactivate_v1`.
pub fn on_deactivate() {
    if let Ok(mut c) = cache().lock() {
        for obj in c.pinned_objects.drain(..) {
            if obj >= 0x10000 {
                let flags_ptr = (obj + UObjectBase_ObjectFlags) as *mut u32;
                unsafe { *flags_ptr &= !RF_ROOT_SET };
            }
        }
        c.textures.clear();
        c.fonts.clear();
        c.item_icons.clear();
        c.local_maps.clear();
    }
}

// ---------------------------------------------------------------------------
// Reusable ARK-Native UI Widget Draw Helpers (`DrawList` -> UE4 & HTML5 1:1)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArkBtnState {
    Normal,
    Hover,
    Pressed,
    Disabled,
}

/// Draws a full ARK glass panel (`Big_Background` + `BorderBg` 9-slice + optional `PanelBorderHighlight`).
pub fn draw_ark_panel(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, alpha: f32, highlight: bool) {
    let a = alpha.clamp(0.25, 1.0);
    // 1. Translucent cyan-teal glass backdrop (`Big_Background`)
    list.draw_nine_slice(
        x,
        y,
        w,
        h,
        12.0,
        Color::rgba(1.0, 1.0, 1.0, a),
        tex_ref(ArkUiTex::BigBackground),
    );
    // 2. Crisp chamfered bevel frame (`BorderBg`)
    list.draw_nine_slice(
        x,
        y,
        w,
        h,
        4.0,
        Color::rgba(1.0, 1.0, 1.0, (a + 0.08).min(1.0)),
        tex_ref(ArkUiTex::BorderBg),
    );
    // 3. Signature ice-cyan highlight rim (`PanelBorderHighlight`)
    if highlight {
        list.draw_nine_slice(
            x,
            y,
            w,
            h,
            4.0,
            Color::rgba(1.0, 1.0, 1.0, 0.78 * a),
            tex_ref(ArkUiTex::PanelBorderHighlight),
        );
    }
}

/// Draws an inner ARK sub-panel / frame (`BaseBorderNormal` or `BaseBorderHighlight` 9-slice).
pub fn draw_ark_box(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, highlighted: bool) {
    let tex = if highlighted { ArkUiTex::BaseBorderHighlight } else { ArkUiTex::BaseBorderNormal };
    list.draw_nine_slice(x, y, w, h, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.96), tex_ref(tex));
}

/// Draws an ARK tooltip / context-menu glass frame (`ToolTipBg` + `BaseBorderNormal`).
pub fn draw_ark_tooltip_frame(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32) {
    list.draw_nine_slice(x, y, w, h, 10.0, Color::rgba(1.0, 1.0, 1.0, 0.96), tex_ref(ArkUiTex::ToolTipBg));
    list.draw_nine_slice(x, y, w, h, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.92), tex_ref(ArkUiTex::BaseBorderNormal));
}

/// Draws ARK's horizontal tapered cyan divider (`SplittingLine`).
pub fn draw_ark_divider(list: &mut DrawList, x: f32, y: f32, w: f32) {
    list.draw_ui_icon(x, y, w, 2.0, Color::rgba(1.0, 1.0, 1.0, 0.85), ArkUiTex::SplittingLine);
}

/// Draws ARK's centered uppercase `GoBoldRegular30` header with soft `PanelTabTextGlow` halo.
pub fn draw_ark_header_centered(list: &mut DrawList, cx: f32, cy: f32, title: &str, scale: f32) {
    let glow_w = (title.len() as f32 * 14.0 * scale).clamp(110.0, 360.0);
    let glow_h = 34.0 * scale;
    list.draw_ui_icon_blend(
        cx - glow_w * 0.5,
        cy - glow_h * 0.5,
        glow_w,
        glow_h,
        Color::rgba(0.65, 0.95, 1.0, 0.36),
        ArkUiTex::PanelTabTextGlow,
        BlendMode::Additive,
    );
    list.draw_styled_text(
        cx,
        cy,
        title,
        TextStyle::HeaderGoBold,
        FontKind::Big,
        scale,
        palette::ARK_HEADER_TEXT,
        TextAlign::Center,
        true,
    );
}

/// Draws an authentic ARK 9-slice beveled button (`StatsButtonNormal/Hover/Pressed` or `_Danger`).
#[allow(clippy::too_many_arguments)]
pub fn draw_ark_button(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    state: ArkBtnState,
    danger: bool,
    scale: f32,
) {
    let tex = match (danger, state) {
        (false, ArkBtnState::Pressed) => ArkUiTex::StatsBtnPressed,
        (false, ArkBtnState::Hover) => ArkUiTex::StatsBtnHover,
        (false, _) => ArkUiTex::StatsBtnNormal,
        (true, ArkBtnState::Pressed) => ArkUiTex::StatsBtnDangerPressed,
        (true, ArkBtnState::Hover) => ArkUiTex::StatsBtnDangerHover,
        (true, _) => ArkUiTex::StatsBtnDangerNormal,
    };
    let tint = if state == ArkBtnState::Disabled {
        Color::rgba(0.55, 0.62, 0.66, 0.62)
    } else {
        Color::rgba(1.0, 1.0, 1.0, 0.98)
    };
    list.draw_nine_slice(x, y, w, h, 4.0, tint, tex_ref(tex));
    let fg = if state == ArkBtnState::Disabled {
        palette::ARK_MUTED_TEXT.with_alpha(0.55)
    } else if danger {
        Color::hex(0xFFE5E5, 1.0)
    } else if state == ArkBtnState::Hover || state == ArkBtnState::Pressed {
        Color::hex(0xE6FBFF, 1.0)
    } else {
        palette::ARK_UI_TEXT
    };
    list.draw_styled_text(
        x + w * 0.5,
        y + h * 0.5,
        label,
        TextStyle::UiSemiBold,
        FontKind::Small,
        scale,
        fg,
        TextAlign::Center,
        true,
    );
}

/// Draws an authentic ARK `UStatWidget` row (`BaseBoxProgressbar` + `#008CAB@0.60` fill + white `StatsIcons/*` + value).
#[allow(clippy::too_many_arguments)]
pub fn draw_ark_stat_row(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    icon: ArkUiTex,
    label: &str,
    value_text: &str,
    fill_frac: f32,
    points_badge: Option<&str>,
) {
    // 1. Base progressbar frame (`BaseBoxProgressbar`)
    list.draw_nine_slice(x, y, w, h, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.94), tex_ref(ArkUiTex::BaseBoxProgressbar));
    // 2. ARK stat bar fill (`#008CAB` @ 0.60, exact `StatWidget.uasset` fill)
    let frac = fill_frac.clamp(0.0, 1.0);
    let inner_w = (w - 4.0).max(0.0);
    if frac > 0.005 && inner_w > 1.0 {
        list.fill_rect(x + 2.0, y + 2.0, inner_w * frac, (h - 4.0).max(1.0), palette::ARK_STAT_FILL);
    }
    // 3. Official white `StatsIcons/*` icon tinted ice-cyan `#80E7FF`
    let icon_sz = (h - 6.0).clamp(14.0, 22.0);
    let iy = y + (h - icon_sz) * 0.5;
    list.draw_ui_icon(x + 6.0, iy, icon_sz, icon_sz, palette::ARK_HIGHLIGHT, icon);

    // 4. Stat name on left
    let text_x = x + 6.0 + icon_sz + 7.0;
    let cy = y + h * 0.5;
    list.draw_styled_text(
        text_x,
        cy,
        label,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.78,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );

    // 5. Optional subtle wild+tamed points badge (e.g. "42+18")
    let val_right = x + w - 7.0;
    if let Some(pts) = points_badge {
        let (vw, _) = list.measure_text(value_text, FontKind::Small, 0.78);
        list.draw_styled_text(
            val_right - vw - 8.0,
            cy,
            pts,
            TextStyle::HudShadowed,
            FontKind::Small,
            0.66,
            palette::ARK_MUTED_TEXT,
            TextAlign::Right,
            true,
        );
    }

    // 6. Exact stat value on right (`1,840 / 1,840` or `412.5%`)
    list.draw_styled_text(
        val_right,
        cy,
        value_text,
        TextStyle::StatValue,
        FontKind::Small,
        0.78,
        palette::ARK_HEADER_TEXT,
        TextAlign::Right,
        true,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_ark_ui_asset_path_and_local_map_without_network() {
        assert!(ArkUiTex::BigBackground.unreal_path().contains("Big_Background"));
        assert!(ArkUiTex::StatsBtnDangerNormal.unreal_path().contains("StatsButtonNormal_Danger"));
        assert!(ArkUiTex::ItemQualityOverlay.unreal_path().contains("Slot_Item_Quality_Overlay_BG"));
        assert!(ArkUiTex::StatHealth.unreal_path().contains("StatsIcons/Health_Icon"));
        assert!(ArkUiTex::StatTorpor.unreal_path().contains("StatsIcons/Torpid_Icon"));
        assert!(ArkUiTex::StatCrafting.unreal_path().contains("StatsIcons/CraftSpeed_Icon"));
        assert_eq!(ArkUiTex::for_status_index(0), Some(ArkUiTex::StatHealth));
        assert_eq!(ArkUiTex::for_status_index(6), None);
        assert_eq!(ArkUiTex::for_status_index(11), Some(ArkUiTex::StatCrafting));

        // Local cooked map textures cover all 6 cluster maps + official DLCs with 0 bytes downloaded.
        assert!(local_map_texture_paths("TheIsland", true)[0].contains("pagesTopSnow_Drawn_MAP_BC"));
        assert!(local_map_texture_paths("Ragnarok", true)[0].contains("RagMap_SE_REV"));
        assert!(local_map_texture_paths("Aberration_P", true)[0].contains("MapAberrationTwitchCon"));
        assert!(local_map_texture_paths("Extinction", true)[0].contains("T_PagesTop_GPSExtinction_D_1024x1024"));
        assert!(local_map_texture_paths("Genesis", true)[0].contains("GenesisHandmadeMapV1"));
        assert!(local_map_texture_paths("Gen2", true)[0].contains("Gen2_Map"));
    }

    #[test]
    fn offline_asset_resolver_returns_zero_cleanly_and_exact_six_rarity_colors() {
        assert_eq!(resolve_ui_tex(ArkUiTex::BigBackground), 0);
        assert_eq!(resolve_item_icon("/Game/PrimalEarth/CoreBlueprints/Items/Armor/TEK/PrimalItemArmor_TekHelmet.PrimalItemArmor_TekHelmet_C"), 0);
        assert!(resolve_font(TextStyle::HeaderGoBold).is_null());

        // Exact 6 ItemQualityDefinitions colors verified from COREMEDIA_PrimalGameData_BP
        assert_eq!(resolve_quality_color(0).to_fcolor_u32() & 0x00FF_FFFF, 0x00BC_BCBC);
        assert_eq!(resolve_quality_color(1).to_fcolor_u32() & 0x00FF_FFFF, 0x0000_FF00);
        assert_eq!(resolve_quality_color(2).to_fcolor_u32() & 0x00FF_FFFF, 0x0000_59FF);
        assert_eq!(resolve_quality_color(3).to_fcolor_u32() & 0x00FF_FFFF, 0x00FF_00FF);
        assert_eq!(resolve_quality_color(4).to_fcolor_u32() & 0x00FF_FFFF, 0x00FF_FF00);
        assert_eq!(resolve_quality_color(5).to_fcolor_u32() & 0x00FF_FFFF, 0x0000_FFFF);
    }

    #[test]
    fn non_panel_icons_never_fall_back_to_solid_blue_boxes_and_misses_retry() {
        for icon in [
            ArkUiTex::SkullIcon,
            ArkUiTex::IconPlayerCorpse,
            ArkUiTex::IconMapMarker,
            ArkUiTex::PoiLocation,
            ArkUiTex::PoiArrow,
            ArkUiTex::CircleGlow,
            ArkUiTex::IconBedSelected,
        ] {
            assert!(!icon.is_panel_frame(), "{icon:?} must not be treated as a panel frame");
            let (fill, border) = icon.fallback_colors();
            assert_eq!(fill.a, 0.0, "{icon:?} fallback fill must be transparent");
            assert_eq!(border.a, 0.0, "{icon:?} fallback border must be transparent");
        }
        assert!(ArkUiTex::BigBackground.is_panel_frame());
        assert!(ArkUiTex::StatsBtnNormal.is_panel_frame());

        // Failed lookup (`0`) retries after cooldown instead of poisoning session forever.
        let t0 = Instant::now();
        let miss = CachedRes::miss(t0);
        assert_eq!(miss.ready(t0 + Duration::from_millis(500)), Some(0));
        assert_eq!(miss.ready(t0 + MISS_RETRY_COOLDOWN + Duration::from_millis(10)), None);
        let hit = CachedRes::hit(0x20000, 0x30000);
        assert_eq!(hit.ready(t0 + Duration::from_secs(600)), Some(0x30000));
    }
}
