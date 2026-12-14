//! The catalog of ARK's own cooked UI textures (`/Game/PrimalEarth/UI/...`) the HUD draws:
//! each variant's object path, 9-slice border and fallback colours. `hud::ark_ui` loads them
//! (`resolve_ui_tex`), pins them while the payload is active and hands out `TextureRef::ArkUi`.

use crate::hud::canvas::{Color, palette};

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
    // Radial wheel icons (hold middle mouse: player side, dino side, a tame's commands)
    HubTame,
    HubTameGroup,
    HubInventory,
    PoiWait,
    PoiKill,
    IconCrosshair,
    IconExploration,
    IconRename,
    IconTribeRank,
    ArrowDown,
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
            Self::HubTame => "/Game/PrimalEarth/UI/Textures/HubTameIcon.HubTameIcon",
            Self::HubTameGroup => "/Game/PrimalEarth/UI/Textures/HubTameGroupIcon.HubTameGroupIcon",
            Self::HubInventory => "/Game/PrimalEarth/UI/Textures/HubInventoryIcon.HubInventoryIcon",
            Self::PoiWait => "/Game/PrimalEarth/UI/Textures/T_UI_HUDPointOfInterest_Wait.T_UI_HUDPointOfInterest_Wait",
            Self::PoiKill => "/Game/PrimalEarth/UI/Textures/T_UI_HUDPointOfInterest_Kill.T_UI_HUDPointOfInterest_Kill",
            Self::IconCrosshair => "/Game/PrimalEarth/UI/Textures/IconCrosshair.IconCrosshair",
            Self::IconExploration => "/Game/PrimalEarth/UI/Inventory/Textures/IconExploration.IconExploration",
            Self::IconRename => "/Game/PrimalEarth/UI/Inventory/Textures/IconRename.IconRename",
            Self::IconTribeRank => "/Game/PrimalEarth/UI/Inventory/Textures/IconTribeRank.IconTribeRank",
            Self::ArrowDown => "/Game/PrimalEarth/UI/Textures/ArrowDown.ArrowDown",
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
