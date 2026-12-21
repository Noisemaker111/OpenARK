//! ARK UI colours: `Color` (straight RGBA, 0..1) and the `palette` decoded from ARK's cooked UI.

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn hex(rgb: u32, a: f32) -> Self {
        Self {
            r: ((rgb >> 16) & 0xFF) as f32 / 255.0,
            g: ((rgb >> 8) & 0xFF) as f32 / 255.0,
            b: (rgb & 0xFF) as f32 / 255.0,
            a,
        }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    pub fn from_hex(s: &str, a: f32) -> Self {
        let clean = s.trim().trim_start_matches('#');
        if clean.len() == 6
            && let Ok(rgb) = u32::from_str_radix(clean, 16)
        {
            return Self::hex(rgb, a);
        }
        palette::ACCENT_AMBER.with_alpha(a)
    }

    #[inline]
    pub const fn to_linear(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Packs into UE4 `FColor` memory order (B, G, R, A -> little-endian `0xAARRGGBB`).
    #[inline]
    pub fn to_fcolor_u32(self) -> u32 {
        let clamp = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        (clamp(self.a) << 24) | (clamp(self.r) << 16) | (clamp(self.g) << 8) | clamp(self.b)
    }
}

/// Authentic ARK: Survival Evolved cyan-teal glass, bevel, HUD, and 6-tier quality palette
/// extracted directly from cooked `/Game/PrimalEarth/UI/` `.uasset` textures and `COREMEDIA_PrimalGameData_BP`.
#[allow(dead_code)]
pub mod palette {
    use super::Color;

    // --- Core ARK UI Glass, Borders & Typography (verified from decoded .uasset pixels) ---
    pub const ARK_PANEL_GLASS: Color = Color::hex(0x002A3A, 0.81);
    pub const ARK_INNER_DARK: Color = Color::hex(0x000D14, 0.55);
    pub const ARK_BEVEL: Color = Color::hex(0x368596, 0.65);
    pub const ARK_RIM: Color = Color::hex(0x117F9A, 1.00);
    pub const ARK_HIGHLIGHT: Color = Color::hex(0x80E7FF, 1.00);
    pub const ARK_HEADER_TEXT: Color = Color::hex(0x88E9FF, 1.00);
    pub const ARK_UI_TEXT: Color = Color::hex(0xBCF4FF, 1.00);
    pub const ARK_MUTED_TEXT: Color = Color::hex(0x71C8D6, 0.72);
    pub const ARK_HUD_LIGHT: Color = Color::hex(0xAFCAD5, 1.00);
    pub const ARK_STAT_FILL: Color = Color::hex(0x008CAB, 0.60);
    pub const ARK_HUD_FILL: Color = Color::hex(0x00A3CE, 1.00);
    pub const ARK_DURA_FG: Color = Color::hex(0x80E7FF, 0.88);
    pub const ARK_DURA_BG: Color = Color::hex(0x164353, 0.88);
    pub const ARK_BTN_NORMAL: Color = Color::hex(0x08617B, 0.96);
    pub const ARK_BTN_RIM: Color = Color::hex(0x00394A, 0.78);
    pub const ARK_BTN_HOVER_RIM: Color = Color::hex(0x7BE7FF, 1.00);
    pub const ARK_BTN_PRESSED: Color = Color::hex(0x21829C, 0.98);
    pub const ARK_DANGER_NORMAL: Color = Color::hex(0x7B2D0B, 0.97);
    pub const ARK_DANGER_RIM: Color = Color::hex(0x4A2400, 0.75);
    pub const ARK_DANGER_HOVER_RIM: Color = Color::hex(0xFF7984, 1.00);
    pub const ARK_DANGER_PRESSED: Color = Color::hex(0x9C2821, 0.98);
    pub const ARK_SLOT_BG: Color = Color::hex(0x082E3A, 0.64);
    pub const ARK_SLOT_RIM: Color = Color::hex(0x002029, 0.62);
    pub const ARK_SLOT_SEL_BG: Color = Color::hex(0x008CAB, 0.42);
    pub const ARK_SLOT_SEL_RIM: Color = Color::hex(0xC4F3FF, 1.00);
    pub const ARK_STATUS_GOOD: Color = Color::hex(0x00AE00, 1.00);

    // --- Semantic UI Aliases (mapped cleanly onto ARK's real cyan-teal visual language) ---
    pub const BG_SURFACE: Color = ARK_INNER_DARK;
    pub const BG_PANEL: Color = ARK_PANEL_GLASS;
    pub const BG_HOVER: Color = Color::hex(0x0B4B5F, 0.90);
    pub const BG_ACTIVE: Color = Color::hex(0x106882, 0.94);
    pub const BORDER: Color = ARK_RIM;
    pub const TEXT_PRIMARY: Color = ARK_UI_TEXT;
    pub const TEXT_MUTED: Color = ARK_MUTED_TEXT;
    pub const ACCENT: Color = ARK_HIGHLIGHT;
    pub const ACCENT_AMBER: Color = Color::hex(0x80E7FF, 0.98);
    pub const ACCENT_BLUE: Color = Color::hex(0x5CE1FF, 0.96);
    pub const OUTLINE: Color = Color::hex(0x00080D, 0.88);
    pub const OUTLINE_DARK: Color = Color::hex(0x00080D, 0.88);
    pub const TRIBE: Color = Color::hex(0x52E06B, 0.98);
    pub const ALLY: Color = Color::hex(0x5CE1FF, 0.98);
    pub const TAME: Color = Color::hex(0x6BFF9B, 0.96);
    pub const BED: Color = Color::hex(0x84F7FF, 0.98);
    pub const RARITY_COMMON: Color = Color::hex(0x52E06B, 0.92);
    pub const RARITY_UNCOMMON: Color = Color::hex(0x80E7FF, 0.92);
    pub const RARITY_RARE: Color = Color::hex(0xFFAA33, 0.92);
    pub const RARITY_VERY_RARE: Color = Color::hex(0xFF5C5C, 0.92);
    pub const GRID_LINE: Color = Color::hex(0x80E7FF, 0.20);
    pub const MAP_FALLBACK_BG: Color = Color::hex(0x002A3A, 0.92);
    pub const DANGER: Color = Color::hex(0xFF7984, 0.98);
    pub const DANGER_BG: Color = ARK_DANGER_NORMAL;
    pub const DANGER_HOVER: Color = ARK_DANGER_PRESSED;
    pub const DEATH_SKULL: Color = Color::hex(0xFF7979, 0.98);

    // --- Exact 6 `ItemQualityDefinitions` rarity colors (`COREMEDIA_PrimalGameData_BP`) ---
    pub const QUALITY_PRIMITIVE: Color = Color::hex(0xBCBCBC, 1.00);
    pub const QUALITY_RAMSHACKLE: Color = Color::hex(0x00FF00, 1.00);
    pub const QUALITY_APPRENTICE: Color = Color::hex(0x0059FF, 1.00);
    pub const QUALITY_JOURNEYMAN: Color = Color::hex(0xFF00FF, 1.00);
    pub const QUALITY_MASTERCRAFT: Color = Color::hex(0xFFFF00, 1.00);
    pub const QUALITY_ASCENDANT: Color = Color::hex(0x00FFFF, 1.00);

    /// `ItemQualityDefinitions[quality].QualityColor` (`UPrimalItem::ItemQualityIndex`); past the
    /// last tier, the last tier's colour.
    pub const fn quality(quality: u8) -> Color {
        match quality {
            0 => QUALITY_PRIMITIVE,
            1 => QUALITY_RAMSHACKLE,
            2 => QUALITY_APPRENTICE,
            3 => QUALITY_JOURNEYMAN,
            4 => QUALITY_MASTERCRAFT,
            _ => QUALITY_ASCENDANT,
        }
    }
}

/// Parses `"#RRGGBB"` or `"RRGGBB"` into a `Color` with the given alpha.
pub fn parse_hex_color(s: &str, alpha: f32) -> Option<Color> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::hex(rgb, alpha))
}
