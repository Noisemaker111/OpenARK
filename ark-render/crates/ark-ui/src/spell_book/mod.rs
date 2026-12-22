//! Spell Book (Dino Grimoire): trait-driven + hand-tuned creature glyph language,
//! 3 selectable visual directions (`RunicGrimoire`, `AstralStarMap`, `PrimalTekRelic`),
//! 2D book-page and 3D ground-rising glyph rendering, and the interactive Spell Book UI.
//!
//! Pure data in, `DrawList` out — renders identically on UE4 `FCanvas` in-game and offline via
//! `openark mod ui`.

pub mod book_draw;
pub mod catalog;
pub mod glyph_draw;
pub mod page_designs;

use crate::color::Color;
use serde::{Deserialize, Serialize};

/// The 3 visual directions for both the glyphs and the Spell Book UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GlyphDirection {
    /// Carved stone & illuminated leather grimoire — dark scorch underlay + glowing runic core.
    #[default]
    RunicGrimoire,
    /// Midnight celestial codex — star-node constellations + gilded astrolabe rings.
    AstralStarMap,
    /// ARK Obelisk & Implant hologram — angular hex circuits + ARK cyan-teal glass folio.
    PrimalTekRelic,
}

impl GlyphDirection {
    pub const ALL: [Self; 3] = [Self::RunicGrimoire, Self::AstralStarMap, Self::PrimalTekRelic];

    pub const fn label(self) -> &'static str {
        match self {
            Self::RunicGrimoire => "Direction A — Runic Grimoire",
            Self::AstralStarMap => "Direction B — Astral Star-Map",
            Self::PrimalTekRelic => "Direction C — Primal Tek-Relic",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::RunicGrimoire => "Runic Grimoire",
            Self::AstralStarMap => "Astral Star-Map",
            Self::PrimalTekRelic => "Primal Tek-Relic",
        }
    }
}

/// Primary elemental theme derived from what the creature is and where it lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Element {
    Flame,
    Volcanic,
    Meadow,
    Verdant,
    Sky,
    Frost,
    Abyss,
    Venom,
    Bio,
    Tek,
    Sand,
    Shadow,
}

/// How the creature moves — shapes the outer ring geometry and whether the glyph hovers in air/water.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locomotion {
    Land,
    Flyer,
    Swimmer,
    Amphibious,
    Climber,
    Burrower,
}

/// Creature scale bucket — drives ring count, line weight, ground radius, and rise tempo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeClass {
    Tiny,
    Small,
    Medium,
    Large,
    Massive,
    Colossal,
}

impl SizeClass {
    pub const fn ring_count(self) -> usize {
        match self {
            Self::Tiny => 1,
            Self::Small => 2,
            Self::Medium => 2,
            Self::Large => 3,
            Self::Massive => 3,
            Self::Colossal => 4,
        }
    }

    pub const fn ground_radius_uu(self) -> f32 {
        match self {
            Self::Tiny => 110.0,
            Self::Small => 180.0,
            Self::Medium => 280.0,
            Self::Large => 430.0,
            Self::Massive => 620.0,
            Self::Colossal => 860.0,
        }
    }
}

/// Diet/ecological role — shapes rune accent tips and inner motif.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DietRole {
    ApexPredator,
    PackHunter,
    Herbivore,
    Harvester,
    Support,
    Tank,
    Piscivore,
    Insectivore,
    Omnivore,
}

/// ARK regional/special variant — overlays a recognizable family frame onto the base dino's glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VariantKind {
    #[default]
    Standard,
    Aberrant,
    Tek,
    XVariant,
    RVariant,
    Alpha,
    Corrupted,
    Skeletal,
}

impl VariantKind {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Standard => "",
            Self::Aberrant => "ABERRANT",
            Self::Tek => "TEK",
            Self::XVariant => "X-VARIANT",
            Self::RVariant => "R-VARIANT",
            Self::Alpha => "ALPHA",
            Self::Corrupted => "CORRUPTED",
            Self::Skeletal => "SKELETAL",
        }
    }
}

/// Hand-crafted iconic centerpieces plus a procedural multi-part anatomical composer for all other/modded dinos.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmblemKind {
    // 5 primary showcase icons
    RexJaw,
    DodoBird,
    ArgentWings,
    MegalodonFin,
    GigaTitanMaw,
    // Additional iconic ARK centerpieces
    RaptorClaw,
    TrikeHorns,
    StegoPlates,
    SauropodNeck,
    SpinoSail,
    PteroCrest,
    WyvernDragon,
    RockDrakeHood,
    ReaperTail,
    ShadowmaneFins,
    ThylaClaws,
    WolfFang,
    MammothTusks,
    AnkyloClub,
    TurtleShell,
    KrakenTentacles,
    WhaleFluke,
    MantisScythe,
    BatWings,
    OwlPlume,
    ShoulderCritter,
    BeetleCarapace,
    GolemBoulder,
    MagmaForge,
    /// Composed automatically from traits + species hash so every unknown/modded dino gets a distinct emblem.
    Procedural,
}

/// Outer frame motif around the creature emblem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OuterMotif {
    CarvedPillars,
    PlayfulDots,
    WindArcs,
    TideWaves,
    TitanFissures,
    ClawNotches,
    ShieldPlates,
    CrystalShards,
    SpiralVortex,
}

/// Complete visual specification for one dino's summoning glyph.
#[derive(Clone, Debug, PartialEq)]
pub struct DinoGlyphSpec {
    pub species_key: String,
    pub display_name: String,
    pub emblem: EmblemKind,
    pub element: Element,
    pub locomotion: Locomotion,
    pub size: SizeClass,
    pub role: DietRole,
    pub variant: VariantKind,
    pub outer_motif: OuterMotif,
    pub primary: Color,
    pub secondary: Color,
    pub glow: Color,
    pub scorch: Color,
    pub ring_count: usize,
    pub spokes: usize,
    pub rune_seed: u64,
    pub hand_tuned: bool,
}

/// Optional live-reloadable per-species tweaks from `spell-book.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GlyphTweaks {
    pub primary_hex: Option<String>,
    pub secondary_hex: Option<String>,
    pub glow_hex: Option<String>,
    pub ring_count: Option<usize>,
    pub spokes: Option<usize>,
    pub scale_mult: Option<f32>,
}

/// Surface type under the cast point (affects ground projection & hover behavior).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CastSurface {
    #[default]
    Ground,
    Snow,
    DarkCave,
    Water,
    Air,
}

/// Live animation state of one rising glyph cast in the world or preview.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CastAnimation {
    /// Normalized animation progress `0.0..=1.0` (0.0..0.35 etch & rise, 0.35..0.75 peak summon, 0.75..1.0 dissolve).
    pub progress: f32,
    /// Continuous world clock in seconds for subtle rune rotation & breathing glow.
    pub time_s: f32,
    /// Surface tilt in degrees `(pitch_deg, roll_deg)` for slope-following preview.
    pub slope_pitch_deg: f32,
    pub slope_roll_deg: f32,
    pub surface: CastSurface,
}

impl Default for CastAnimation {
    fn default() -> Self {
        Self {
            progress: 0.55,
            time_s: 1.4,
            slope_pitch_deg: 0.0,
            slope_roll_deg: 0.0,
            surface: CastSurface::Ground,
        }
    }
}

/// Stored dino summary shown inside the Spell Book UI.
#[derive(Clone, Debug, PartialEq)]
pub struct SpellEntry {
    pub spell_id: u64,
    pub species_class: String,
    pub species_name: String,
    pub custom_name: String,
    pub level: u16,
    pub base_level: u16,
    pub is_female: bool,
    pub is_baby: bool,
    pub baby_age: f32,
    pub imprint_pct: u8,
    pub favorite: bool,
    pub mating_ready_secs: u32,
    pub health_cur: f32,
    pub health_max: f32,
    pub stamina_max: f32,
    pub weight_max: f32,
    pub melee_pct: f32,
    /// Wild + tamed point pairs `(wild, tamed)` for `[HP, Stam, Oxy, Food, Weight, Melee]`.
    pub stat_points: [(u16, u16); 6],
    /// Up to 6 ARK color region swatches as sRGB `Color` (`None` = unused region).
    pub color_regions: [Option<Color>; 6],
    pub saddle_label: Option<String>,
    pub inventory_count: u16,
    pub buffs_count: u8,
    pub hotbar_slot: Option<u8>,
    /// What the page shows beyond the summary (food, role, where it was stored).
    pub page: page_designs::PageNotes,
}

impl SpellEntry {
    pub fn display_title(&self) -> &str {
        if self.custom_name.trim().is_empty() { &self.species_name } else { &self.custom_name }
    }

    pub fn glyph_spec(&self) -> DinoGlyphSpec {
        glyph_spec_for(&self.species_class, Some(&self.species_name))
    }
}

/// Filter category tab along the Spell Book's edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum BookTab {
    #[default]
    All,
    Land,
    Sky,
    Sea,
    Favorites,
    Babies,
}

impl BookTab {
    pub const ALL: [Self; 6] = [Self::All, Self::Land, Self::Sky, Self::Sea, Self::Favorites, Self::Babies];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All dinos",
            Self::Land => "Land",
            Self::Sky => "Sky",
            Self::Sea => "Sea",
            Self::Favorites => "Favorites",
            Self::Babies => "Babies",
        }
    }

    pub fn matches(self, entry: &SpellEntry, spec: &DinoGlyphSpec) -> bool {
        match self {
            Self::All => true,
            Self::Land => matches!(spec.locomotion, Locomotion::Land | Locomotion::Climber | Locomotion::Burrower),
            Self::Sky => spec.locomotion == Locomotion::Flyer,
            Self::Sea => matches!(spec.locomotion, Locomotion::Swimmer | Locomotion::Amphibious),
            Self::Favorites => entry.favorite,
            Self::Babies => entry.is_baby,
        }
    }
}

/// Complete view model for the open Spell Book UI.
#[derive(Clone, Debug, PartialEq)]
pub struct BookModel {
    pub book_name: String,
    pub direction: GlyphDirection,
    pub search: String,
    pub tab: BookTab,
    pub entries: Vec<SpellEntry>,
    pub selected: usize,
    pub scroll_offset: usize,
    pub total_stored: usize,
    pub max_capacity: usize,
    pub cooldown_secs: u32,
    pub status_hint: String,
    pub anim_time_s: f32,
    /// Page-turn progress: `0.0` flat; `0..1` the leaf sweeping forward from the previous page;
    /// `-1..0` sweeping back from the next one (`-1` starts, `0` lands).
    pub page_turn_t: f32,
}

impl BookModel {
    /// Returns indices of entries matching the active tab and search query (supports comma AND and `!` NOT).
    pub fn filtered_indices(&self) -> Vec<usize> {
        let terms: Vec<&str> = self.search.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let spec = e.glyph_spec();
                if !self.tab.matches(e, &spec) {
                    return false;
                }
                if terms.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} lv{} {} {} {}",
                    e.custom_name,
                    e.species_name,
                    e.species_class,
                    e.level,
                    if e.is_female { "female" } else { "male" },
                    if e.is_baby { "baby" } else { "adult" },
                    spec.variant.tag(),
                )
                .to_ascii_lowercase();
                terms.iter().all(|raw| {
                    if let Some(neg) = raw.strip_prefix('!') {
                        let n = neg.trim().to_ascii_lowercase();
                        n.is_empty() || !hay.contains(&n)
                    } else {
                        hay.contains(&raw.to_ascii_lowercase())
                    }
                })
            })
            .map(|(i, _)| i)
            .collect()
    }
}

/// Deterministic FNV-1a 64-bit hash for stable procedural glyph fingerprints across platforms.
pub fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Detects ARK creature variant (`Aberrant`, `Tek`/`Bionic`, `X-`, `R-`, `Alpha`, `Corrupted`, `Bone`)
/// and returns `(variant, base_key_without_variant_markers)`.
pub fn detect_variant(class_name: &str) -> (VariantKind, String) {
    let low = class_name.to_ascii_lowercase();
    let variant = if low.contains("bionic") || low.contains("_tek_") || low.starts_with("tek") || low.contains("tek_") {
        VariantKind::Tek
    } else if low.contains("_ab_") || low.contains("aberrant") || low.ends_with("_ab_c") || low.contains("_bp_ab") {
        VariantKind::Aberrant
    } else if low.contains("corrupt") {
        VariantKind::Corrupted
    } else if low.contains("mega_") || low.contains("alpha_") || low.starts_with("alpha") || low.contains("megarex") || low.contains("megaraptor") || low.contains("megacarno") {
        VariantKind::Alpha
    } else if low.contains("_bone") || low.contains("skeletal") {
        VariantKind::Skeletal
    } else if low.contains("volcano_") || low.contains("bog_") || low.contains("ocean_") || low.contains("snow_") || low.contains("lunar_") || low.contains("_x_") {
        VariantKind::XVariant
    } else if low.contains("eden_") || low.contains("rockwell_") || low.contains("_r_") || low.contains("summoner_") {
        VariantKind::RVariant
    } else {
        VariantKind::Standard
    };
    let mut base = low;
    for tok in [
        "bionic", "aberrant", "_ab", "corrupt", "alpha_", "mega_", "_bone", "volcano_", "bog_", "ocean_", "snow_",
        "lunar_", "eden_", "rockwell_", "_character_bp_c", "_character_bp", "_character_c", "_bp_c", "_c",
    ] {
        base = base.replace(tok, "");
    }
    let clean = base.trim_matches('_').to_string();
    (variant, clean)
}

/// Palette `(primary, secondary, glow, scorch)` for each element — engineered for high contrast
/// on both bright snow and pitch-black caves.
pub fn element_palette(el: Element) -> (Color, Color, Color, Color) {
    match el {
        Element::Flame => (Color::hex(0xFF5A26, 1.0), Color::hex(0xFFB84D, 1.0), Color::hex(0xFFE08A, 1.0), Color::hex(0x1C0904, 0.88)),
        Element::Volcanic => (Color::hex(0xFF245B, 1.0), Color::hex(0xB13BFF, 1.0), Color::hex(0xFFAA44, 1.0), Color::hex(0x17040E, 0.90)),
        Element::Meadow => (Color::hex(0xF2C94C, 1.0), Color::hex(0x7ED957, 1.0), Color::hex(0xFFF3B0, 1.0), Color::hex(0x181406, 0.86)),
        Element::Verdant => (Color::hex(0x45D67B, 1.0), Color::hex(0xB6E866, 1.0), Color::hex(0xC8FFE0, 1.0), Color::hex(0x07190E, 0.88)),
        Element::Sky => (Color::hex(0x6CE5FF, 1.0), Color::hex(0xF5C76B, 1.0), Color::hex(0xE8FAFF, 1.0), Color::hex(0x071420, 0.88)),
        Element::Frost => (Color::hex(0x70D6FF, 1.0), Color::hex(0xC9F0FF, 1.0), Color::hex(0xFFFFFF, 1.0), Color::hex(0x071424, 0.90)),
        Element::Abyss => (Color::hex(0x22F2C8, 1.0), Color::hex(0x1794CC, 1.0), Color::hex(0xB8FFF1, 1.0), Color::hex(0x04121B, 0.90)),
        Element::Venom => (Color::hex(0x9EF01A, 1.0), Color::hex(0x38B000, 1.0), Color::hex(0xDEFF99, 1.0), Color::hex(0x0D1805, 0.90)),
        Element::Bio => (Color::hex(0x29F2E4, 1.0), Color::hex(0xB54CFF, 1.0), Color::hex(0xB8FFF9, 1.0), Color::hex(0x0A091E, 0.90)),
        Element::Tek => (Color::hex(0x36D7FF, 1.0), Color::hex(0x7A8CFF, 1.0), Color::hex(0xD4F6FF, 1.0), Color::hex(0x050E1E, 0.90)),
        Element::Sand => (Color::hex(0xE8A84B, 1.0), Color::hex(0xD96B27, 1.0), Color::hex(0xFFE3B3, 1.0), Color::hex(0x1A1006, 0.88)),
        Element::Shadow => (Color::hex(0xA663FF, 1.0), Color::hex(0xFF4D8D, 1.0), Color::hex(0xE2C4FF, 1.0), Color::hex(0x12061D, 0.90)),
    }
}

fn shift_for_variant(
    variant: VariantKind,
    (mut pri, mut sec, mut glow, scorch): (Color, Color, Color, Color),
) -> (Color, Color, Color, Color) {
    match variant {
        VariantKind::Standard => (pri, sec, glow, scorch),
        VariantKind::Tek => {
            pri = Color::rgba(pri.r * 0.45 + 0.14, pri.g * 0.55 + 0.38, (pri.b * 0.55 + 0.50).min(1.0), 1.0);
            sec = Color::hex(0x4EE8FF, 1.0);
            glow = Color::hex(0xD8F8FF, 1.0);
            (pri, sec, glow, Color::hex(0x050F1E, 0.90))
        }
        VariantKind::Aberrant => {
            sec = Color::hex(0x2BF5E0, 1.0);
            glow = Color::hex(0xD68CFF, 1.0);
            (pri, sec, glow, Color::hex(0x0B061E, 0.90))
        }
        VariantKind::XVariant => {
            sec = Color::hex(0xFF7B33, 1.0);
            (pri, sec, glow, scorch)
        }
        VariantKind::RVariant => {
            sec = Color::hex(0xFFD25A, 1.0);
            (pri, sec, glow, scorch)
        }
        VariantKind::Alpha => (Color::hex(0xFF2B2B, 1.0), Color::hex(0xFFC857, 1.0), Color::hex(0xFFE6A7, 1.0), Color::hex(0x1E0404, 0.92)),
        VariantKind::Corrupted => (Color::hex(0xC026D3, 1.0), Color::hex(0x3B0764, 1.0), Color::hex(0xF0ABFC, 1.0), Color::hex(0x12031B, 0.92)),
        VariantKind::Skeletal => (Color::hex(0xE8E2D2, 1.0), Color::hex(0x9BA4B5, 1.0), Color::hex(0xFFFFFF, 1.0), Color::hex(0x121214, 0.90)),
    }
}

/// Builds a creature's complete `DinoGlyphSpec` from its class name (vanilla, DLC, variant, or modded).
pub fn glyph_spec_for(species_class: &str, display_name_hint: Option<&str>) -> DinoGlyphSpec {
    let (variant, base) = detect_variant(species_class);
    let seed = fnv1a_64(species_class);
    let nice_name = display_name_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let clean = base.replace('_', " ");
            clean
                .split_whitespace()
                .map(|w| {
                    let mut cs = w.chars();
                    match cs.next() {
                        Some(f) => format!("{}{}", f.to_ascii_uppercase(), cs.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        });

    // Hand-tuned showcase & iconic species first (base-name match so Tek Rex / X-Rex inherit Rex's soul!).
    let tuned: Option<(EmblemKind, Element, Locomotion, SizeClass, DietRole, OuterMotif, usize)> = match base.as_str() {
        "rex" => Some((EmblemKind::RexJaw, Element::Flame, Locomotion::Land, SizeClass::Large, DietRole::ApexPredator, OuterMotif::CarvedPillars, 8)),
        "dodo" => Some((EmblemKind::DodoBird, Element::Meadow, Locomotion::Land, SizeClass::Tiny, DietRole::Herbivore, OuterMotif::PlayfulDots, 6)),
        "argent" | "argentavis" => Some((EmblemKind::ArgentWings, Element::Sky, Locomotion::Flyer, SizeClass::Medium, DietRole::ApexPredator, OuterMotif::WindArcs, 8)),
        "megalodon" => Some((EmblemKind::MegalodonFin, Element::Abyss, Locomotion::Swimmer, SizeClass::Large, DietRole::Piscivore, OuterMotif::TideWaves, 10)),
        "gigant" | "giganotosaurus" => Some((EmblemKind::GigaTitanMaw, Element::Volcanic, Locomotion::Land, SizeClass::Colossal, DietRole::ApexPredator, OuterMotif::TitanFissures, 12)),
        "carcha" | "carcharodontosaurus" => Some((EmblemKind::GigaTitanMaw, Element::Flame, Locomotion::Land, SizeClass::Colossal, DietRole::ApexPredator, OuterMotif::ClawNotches, 10)),
        "raptor" | "deinonychus" => Some((EmblemKind::RaptorClaw, Element::Flame, Locomotion::Land, SizeClass::Small, DietRole::PackHunter, OuterMotif::ClawNotches, 6)),
        "trike" | "pachyrhino" | "woollyrhino" => Some((EmblemKind::TrikeHorns, Element::Verdant, Locomotion::Land, SizeClass::Large, DietRole::Tank, OuterMotif::ShieldPlates, 6)),
        "stego" | "kentrosaurus" | "kentro" => Some((EmblemKind::StegoPlates, Element::Verdant, Locomotion::Land, SizeClass::Large, DietRole::Tank, OuterMotif::ShieldPlates, 8)),
        "sauropod" | "bronto" | "diplodocus" | "titanosaur" | "paracer" => Some((EmblemKind::SauropodNeck, Element::Verdant, Locomotion::Land, SizeClass::Colossal, DietRole::Herbivore, OuterMotif::CarvedPillars, 10)),
        "spino" | "baryonyx" | "sarco" => Some((EmblemKind::SpinoSail, Element::Abyss, Locomotion::Amphibious, SizeClass::Large, DietRole::Piscivore, OuterMotif::TideWaves, 8)),
        "ptero" | "tapejara" | "quetz" | "pelagornis" | "tropeognathus" => Some((EmblemKind::PteroCrest, Element::Sky, Locomotion::Flyer, SizeClass::Medium, DietRole::Piscivore, OuterMotif::WindArcs, 6)),
        "wyvern" | "crystalwyvern" | "griffin" => Some((EmblemKind::WyvernDragon, Element::Flame, Locomotion::Flyer, SizeClass::Massive, DietRole::ApexPredator, OuterMotif::WindArcs, 10)),
        "rockdrake" => Some((EmblemKind::RockDrakeHood, Element::Bio, Locomotion::Climber, SizeClass::Large, DietRole::ApexPredator, OuterMotif::CrystalShards, 8)),
        "xenomorph" | "reaper" => Some((EmblemKind::ReaperTail, Element::Shadow, Locomotion::Land, SizeClass::Massive, DietRole::ApexPredator, OuterMotif::TitanFissures, 9)),
        "lionfishlion" | "shadowmane" => Some((EmblemKind::ShadowmaneFins, Element::Bio, Locomotion::Amphibious, SizeClass::Medium, DietRole::ApexPredator, OuterMotif::SpiralVortex, 8)),
        "thylacoleo" | "megalania" | "dinopithecus" => Some((EmblemKind::ThylaClaws, Element::Sand, Locomotion::Climber, SizeClass::Medium, DietRole::PackHunter, OuterMotif::ClawNotches, 6)),
        "direwolf" | "saber" | "ravager" | "hyenadon" | "fenrir" => Some((EmblemKind::WolfFang, Element::Frost, Locomotion::Land, SizeClass::Small, DietRole::PackHunter, OuterMotif::ClawNotches, 7)),
        "mammoth" => Some((EmblemKind::MammothTusks, Element::Frost, Locomotion::Land, SizeClass::Massive, DietRole::Harvester, OuterMotif::CarvedPillars, 8)),
        "ankylo" | "doed" => Some((EmblemKind::AnkyloClub, Element::Sand, Locomotion::Land, SizeClass::Medium, DietRole::Harvester, OuterMotif::ShieldPlates, 6)),
        "turtle" | "carbonemys" | "megachelon" => Some((EmblemKind::TurtleShell, Element::Abyss, Locomotion::Amphibious, SizeClass::Medium, DietRole::Tank, OuterMotif::ShieldPlates, 6)),
        "tusoteuthis" | "squid" => Some((EmblemKind::KrakenTentacles, Element::Abyss, Locomotion::Swimmer, SizeClass::Colossal, DietRole::ApexPredator, OuterMotif::SpiralVortex, 8)),
        "basilosaurus" | "mosa" | "plesiosaur" | "dolphin" | "dunkleo" => Some((EmblemKind::WhaleFluke, Element::Abyss, Locomotion::Swimmer, SizeClass::Massive, DietRole::Piscivore, OuterMotif::TideWaves, 8)),
        "mantis" | "rhyniognatha" | "arthro" | "spider" | "scorpion" => Some((EmblemKind::MantisScythe, Element::Venom, Locomotion::Land, SizeClass::Medium, DietRole::Insectivore, OuterMotif::ClawNotches, 6)),
        "desmodus" | "bat" => Some((EmblemKind::BatWings, Element::Shadow, Locomotion::Flyer, SizeClass::Small, DietRole::PackHunter, OuterMotif::WindArcs, 6)),
        "owl" | "snowowl" => Some((EmblemKind::OwlPlume, Element::Frost, Locomotion::Flyer, SizeClass::Medium, DietRole::Support, OuterMotif::WindArcs, 8)),
        "otter" => Some((EmblemKind::ShoulderCritter, Element::Abyss, Locomotion::Amphibious, SizeClass::Tiny, DietRole::Support, OuterMotif::TideWaves, 6)),
        "jerboa" => Some((EmblemKind::ShoulderCritter, Element::Sand, Locomotion::Land, SizeClass::Tiny, DietRole::Support, OuterMotif::PlayfulDots, 5)),
        "lanternpug" => Some((EmblemKind::ShoulderCritter, Element::Bio, Locomotion::Land, SizeClass::Tiny, DietRole::Support, OuterMotif::PlayfulDots, 5)),
        "lanternbird" | "sinomacrops" | "dimorph" => Some((EmblemKind::ShoulderCritter, Element::Sky, Locomotion::Flyer, SizeClass::Tiny, DietRole::Support, OuterMotif::WindArcs, 7)),
        "lanterngoat" => Some((EmblemKind::ShoulderCritter, Element::Meadow, Locomotion::Land, SizeClass::Tiny, DietRole::Herbivore, OuterMotif::ShieldPlates, 6)),
        "lanternlizard" => Some((EmblemKind::ShoulderCritter, Element::Bio, Locomotion::Climber, SizeClass::Tiny, DietRole::Support, OuterMotif::CrystalShards, 8)),
        "monkey" => Some((EmblemKind::ShoulderCritter, Element::Verdant, Locomotion::Climber, SizeClass::Tiny, DietRole::Omnivore, OuterMotif::PlayfulDots, 6)),
        "microraptor" | "comp" => Some((EmblemKind::RaptorClaw, Element::Flame, Locomotion::Land, SizeClass::Tiny, DietRole::PackHunter, OuterMotif::ClawNotches, 5)),
        "dungbeetle" | "achatina" | "trilobite" => Some((EmblemKind::BeetleCarapace, Element::Verdant, Locomotion::Land, SizeClass::Tiny, DietRole::Support, OuterMotif::ShieldPlates, 6)),
        "rockgolem" | "golem" => Some((EmblemKind::GolemBoulder, Element::Sand, Locomotion::Land, SizeClass::Massive, DietRole::Tank, OuterMotif::CrystalShards, 8)),
        "cherufe" | "magmasaur" | "phoenix" => Some((EmblemKind::MagmaForge, Element::Volcanic, Locomotion::Land, SizeClass::Massive, DietRole::Harvester, OuterMotif::TitanFissures, 8)),
        _ => None,
    };

    if let Some((emblem, element, locomotion, size, role, outer_motif, base_spokes)) = tuned {
        let (mut primary, mut secondary, glow, scorch) = shift_for_variant(variant, element_palette(element));
        let is_showcase = matches!(base.as_str(), "rex" | "dodo" | "argent" | "argentavis" | "megalodon" | "gigant" | "giganotosaurus");
        let (spokes, outer_motif) = if is_showcase {
            (base_spokes, outer_motif)
        } else {
            // Vibrant deterministic per-species accent & spoke distinction so siblings sharing an
            // emblem family (e.g. Trike vs Pachyrhino, Bronto vs Diplo) stay unmistakably unique.
            let ang1 = (((seed >> 8) & 0xFF) as f32 / 255.0) * std::f32::consts::TAU;
            let ang2 = (((seed >> 16) & 0xFF) as f32 / 255.0) * std::f32::consts::TAU;
            let shift_col = |c: Color, ang: f32, amp: f32| {
                Color::rgba(
                    (c.r + ang.cos() * amp).clamp(0.10, 1.0),
                    (c.g + (ang + 2.094).cos() * amp).clamp(0.10, 1.0),
                    (c.b + (ang + 4.188).cos() * amp).clamp(0.10, 1.0),
                    1.0,
                )
            };
            primary = shift_col(primary, ang1, 0.28);
            secondary = shift_col(secondary, ang2, 0.30);
            let sp = 5 + ((seed >> 32) as usize % 8);
            let motifs = [
                outer_motif,
                OuterMotif::CarvedPillars,
                OuterMotif::ClawNotches,
                OuterMotif::ShieldPlates,
                OuterMotif::CrystalShards,
                OuterMotif::SpiralVortex,
            ];
            let m = if matches!(locomotion, Locomotion::Flyer | Locomotion::Swimmer) {
                outer_motif
            } else {
                motifs[((seed >> 24) as usize) % motifs.len()]
            };
            (sp, m)
        };
        return DinoGlyphSpec {
            species_key: base,
            display_name: nice_name,
            emblem,
            element,
            locomotion,
            size,
            role,
            variant,
            outer_motif,
            primary,
            secondary,
            glow,
            scorch,
            ring_count: size.ring_count(),
            spokes,
            rune_seed: seed,
            hand_tuned: true,
        };
    }

    // Automatic trait inference + deterministic procedural glyph for ANY vanilla/DLC/modded dino!
    let low = species_class.to_ascii_lowercase();
    let locomotion = if low.contains("fly") || low.contains("wing") || low.contains("bird") || low.contains("hawk") || low.contains("moth") || low.contains("wyvern") || low.contains("drake") || low.contains("griff") || low.contains("ptera") || low.contains("quetz") || low.contains("bat") {
        Locomotion::Flyer
    } else if low.contains("fish") || low.contains("shark") || low.contains("whale") || low.contains("eel") || low.contains("squid") || low.contains("mosa") || low.contains("plesio") || low.contains("manta") || low.contains("angler") || low.contains("coel") || low.contains("leeds") || low.contains("cnidaria") {
        Locomotion::Swimmer
    } else if low.contains("frog") || low.contains("toad") || low.contains("croc") || low.contains("kapro") || low.contains("beaver") || low.contains("spino") || low.contains("turtle") {
        Locomotion::Amphibious
    } else if low.contains("climb") || low.contains("spider") || low.contains("drake") || low.contains("monkey") || low.contains("ape") {
        Locomotion::Climber
    } else {
        Locomotion::Land
    };

    let size = if low.contains("titan") || low.contains("giga") || low.contains("bronto") || low.contains("boss") || low.contains("coloss") {
        SizeClass::Colossal
    } else if low.contains("golem") || low.contains("wyvern") || low.contains("mammoth") || low.contains("mosa") || low.contains("reaper") {
        SizeClass::Massive
    } else if low.contains("rex") || low.contains("spino") || low.contains("allo") || low.contains("carno") || low.contains("stego") || low.contains("trike") {
        SizeClass::Large
    } else if low.contains("dodo") || low.contains("comp") || low.contains("otter") || low.contains("jerboa") || low.contains("bug") || low.contains("ant") || low.contains("bee") || low.contains("mini") {
        SizeClass::Tiny
    } else {
        match (seed >> 8) % 3 {
            0 => SizeClass::Small,
            1 => SizeClass::Medium,
            _ => SizeClass::Large,
        }
    };

    let element = if variant == VariantKind::Tek {
        Element::Tek
    } else if variant == VariantKind::Aberrant {
        Element::Bio
    } else if low.contains("ice") || low.contains("snow") || low.contains("frost") || low.contains("mana") || low.contains("yuty") || low.contains("wolf") {
        Element::Frost
    } else if low.contains("fire") || low.contains("magma") || low.contains("flame") || low.contains("phoenix") || low.contains("ember") {
        Element::Volcanic
    } else if low.contains("poison") || low.contains("venom") || low.contains("boa") || low.contains("basilisk") || low.contains("spider") || low.contains("scorp") {
        Element::Venom
    } else if low.contains("shadow") || low.contains("night") || low.contains("reaper") || low.contains("bat") {
        Element::Shadow
    } else if locomotion == Locomotion::Swimmer || locomotion == Locomotion::Amphibious {
        Element::Abyss
    } else if locomotion == Locomotion::Flyer {
        Element::Sky
    } else {
        const LAND_ELS: [Element; 6] = [Element::Flame, Element::Verdant, Element::Sand, Element::Meadow, Element::Venom, Element::Shadow];
        LAND_ELS[(seed as usize) % LAND_ELS.len()]
    };

    let role = if low.contains("carno") || low.contains("allo") || low.contains("raptor") || low.contains("wolf") || low.contains("rex") {
        DietRole::ApexPredator
    } else if locomotion == Locomotion::Swimmer {
        DietRole::Piscivore
    } else {
        const ROLES: [DietRole; 5] = [DietRole::Herbivore, DietRole::PackHunter, DietRole::Harvester, DietRole::Tank, DietRole::Omnivore];
        ROLES[((seed >> 16) as usize) % ROLES.len()]
    };

    let outer_motif = match locomotion {
        Locomotion::Flyer => OuterMotif::WindArcs,
        Locomotion::Swimmer | Locomotion::Amphibious => OuterMotif::TideWaves,
        _ => match size {
            SizeClass::Tiny => OuterMotif::PlayfulDots,
            SizeClass::Colossal => OuterMotif::TitanFissures,
            _ => match (seed >> 24) % 4 {
                0 => OuterMotif::CarvedPillars,
                1 => OuterMotif::ClawNotches,
                2 => OuterMotif::ShieldPlates,
                _ => OuterMotif::CrystalShards,
            },
        },
    };

    // Hue-jitter secondary slightly from seed so modded species sharing an element stay visually distinct.
    let (mut pri, mut sec, glow, scorch) = shift_for_variant(variant, element_palette(element));
    let jitter = ((seed >> 32) & 0xFF) as f32 / 255.0 - 0.5;
    pri = Color::rgba((pri.r + jitter * 0.14).clamp(0.12, 1.0), (pri.g - jitter * 0.10).clamp(0.12, 1.0), (pri.b + jitter * 0.12).clamp(0.12, 1.0), 1.0);
    sec = Color::rgba((sec.r - jitter * 0.12).clamp(0.15, 1.0), (sec.g + jitter * 0.14).clamp(0.15, 1.0), (sec.b - jitter * 0.08).clamp(0.15, 1.0), 1.0);

    let spokes = 5 + ((seed >> 40) as usize % 8);
    DinoGlyphSpec {
        species_key: base,
        display_name: nice_name,
        emblem: EmblemKind::Procedural,
        element,
        locomotion,
        size,
        role,
        variant,
        outer_motif,
        primary: pri,
        secondary: sec,
        glow,
        scorch,
        ring_count: size.ring_count(),
        spokes,
        rune_seed: seed,
        hand_tuned: false,
    }
}

/// The 5 iconic showcase dinos requested for the direction exploration.
pub fn showcase_five_entries() -> Vec<SpellEntry> {
    vec![
        SpellEntry {
            spell_id: 1001,
            page: page_designs::sample_notes(1001),
            species_class: "Rex_Character_BP_C".into(),
            species_name: "Tyrannosaurus Rex".into(),
            custom_name: "Cinderjaw".into(),
            level: 284,
            base_level: 224,
            is_female: false,
            is_baby: false,
            baby_age: 1.0,
            imprint_pct: 100,
            favorite: true,
            mating_ready_secs: 0,
            health_cur: 38_420.0,
            health_max: 38_420.0,
            stamina_max: 1_920.0,
            weight_max: 1_140.0,
            melee_pct: 842.0,
            stat_points: [(46, 40), (34, 0), (28, 0), (31, 0), (38, 0), (47, 20)],
            color_regions: [
                Some(Color::hex(0x8E291A, 1.0)),
                Some(Color::hex(0x2B2420, 1.0)),
                None,
                Some(Color::hex(0xD87A30, 1.0)),
                Some(Color::hex(0x1E1A18, 1.0)),
                Some(Color::hex(0xF2B84B, 1.0)),
            ],
            saddle_label: Some("Ascendant Rex Saddle (124.0 Armor)".into()),
            inventory_count: 14,
            buffs_count: 1,
            hotbar_slot: Some(1),
        },
        SpellEntry {
            spell_id: 1002,
            page: page_designs::sample_notes(1002),
            species_class: "Dodo_Character_BP_C".into(),
            species_name: "Dodo".into(),
            custom_name: "Sir Waddles".into(),
            level: 94,
            base_level: 72,
            is_female: true,
            is_baby: false,
            baby_age: 1.0,
            imprint_pct: 0,
            favorite: true,
            mating_ready_secs: 0,
            health_cur: 412.0,
            health_max: 412.0,
            stamina_max: 240.0,
            weight_max: 148.0,
            melee_pct: 185.0,
            stat_points: [(14, 12), (11, 0), (10, 0), (13, 0), (12, 10), (11, 0)],
            color_regions: [
                Some(Color::hex(0xE8C86A, 1.0)),
                Some(Color::hex(0x78A854, 1.0)),
                Some(Color::hex(0xD9863B, 1.0)),
                None,
                Some(Color::hex(0xF5E6C4, 1.0)),
                Some(Color::hex(0x523E28, 1.0)),
            ],
            saddle_label: Some("Flak Captain Hat Skin".into()),
            inventory_count: 3,
            buffs_count: 0,
            hotbar_slot: Some(2),
        },
        SpellEntry {
            spell_id: 1003,
            page: page_designs::sample_notes(1003),
            species_class: "Argent_Character_BP_C".into(),
            species_name: "Argentavis".into(),
            custom_name: "Zephyr".into(),
            level: 268,
            base_level: 215,
            is_female: true,
            is_baby: false,
            baby_age: 1.0,
            imprint_pct: 100,
            favorite: true,
            mating_ready_secs: 1_840,
            health_cur: 7_850.0,
            health_max: 7_850.0,
            stamina_max: 3_480.0,
            weight_max: 2_910.0,
            melee_pct: 512.0,
            stat_points: [(36, 10), (42, 18), (24, 0), (29, 0), (45, 25), (38, 0)],
            color_regions: [
                Some(Color::hex(0xD8E8F2, 1.0)),
                Some(Color::hex(0x5A7C99, 1.0)),
                Some(Color::hex(0xE6B85C, 1.0)),
                None,
                Some(Color::hex(0x2B3B4C, 1.0)),
                Some(Color::hex(0xA4D8F0, 1.0)),
            ],
            saddle_label: Some("Mastercraft Argentavis Saddle (88.4 Armor)".into()),
            inventory_count: 27,
            buffs_count: 0,
            hotbar_slot: Some(3),
        },
        SpellEntry {
            spell_id: 1004,
            page: page_designs::sample_notes(1004),
            species_class: "Megalodon_Character_BP_C".into(),
            species_name: "Megalodon".into(),
            custom_name: "Riptide".into(),
            level: 241,
            base_level: 201,
            is_female: false,
            is_baby: false,
            baby_age: 1.0,
            imprint_pct: 96,
            favorite: false,
            mating_ready_secs: 0,
            health_cur: 16_200.0,
            health_max: 16_200.0,
            stamina_max: 1_650.0,
            weight_max: 1_020.0,
            melee_pct: 618.0,
            stat_points: [(39, 18), (32, 0), (0, 0), (30, 0), (34, 0), (41, 22)],
            color_regions: [
                Some(Color::hex(0x285A72, 1.0)),
                Some(Color::hex(0x4EE8C8, 1.0)),
                None,
                Some(Color::hex(0x163042, 1.0)),
                Some(Color::hex(0xD8F2F5, 1.0)),
                None,
            ],
            saddle_label: Some("Tek Megalodon Saddle (96.0 Armor)".into()),
            inventory_count: 8,
            buffs_count: 1,
            hotbar_slot: Some(4),
        },
        SpellEntry {
            spell_id: 1005,
            page: page_designs::sample_notes(1005),
            species_class: "Gigant_Character_BP_C".into(),
            species_name: "Giganotosaurus".into(),
            custom_name: "Worldbreaker".into(),
            level: 312,
            base_level: 248,
            is_female: false,
            is_baby: false,
            baby_age: 1.0,
            imprint_pct: 100,
            favorite: true,
            mating_ready_secs: 14_200,
            health_cur: 34_800.0,
            health_max: 34_800.0,
            stamina_max: 610.0,
            weight_max: 1_280.0,
            melee_pct: 1_185.0,
            stat_points: [(44, 0), (32, 0), (26, 0), (30, 0), (36, 0), (58, 64)],
            color_regions: [
                Some(Color::hex(0x28121E, 1.0)),
                Some(Color::hex(0xB81D3A, 1.0)),
                None,
                Some(Color::hex(0x7B2CBF, 1.0)),
                Some(Color::hex(0x1A0B14, 1.0)),
                Some(Color::hex(0xF59E0B, 1.0)),
            ],
            saddle_label: Some("Ascendant Giga Saddle (118.6 Armor)".into()),
            inventory_count: 5,
            buffs_count: 2,
            hotbar_slot: Some(5),
        },
        // Extra entries so the Spell Book preview proves quick scanning & filtering with many dinos!
        SpellEntry {
            spell_id: 1006,
            page: page_designs::sample_notes(1006),
            species_class: "BionicRex_Character_BP_C".into(),
            species_name: "Tek Rex".into(),
            custom_name: "Voltjaw".into(),
            level: 298,
            base_level: 240,
            is_female: true,
            is_baby: false,
            baby_age: 1.0,
            imprint_pct: 100,
            favorite: true,
            mating_ready_secs: 0,
            health_cur: 41_200.0,
            health_max: 41_200.0,
            stamina_max: 2_010.0,
            weight_max: 1_210.0,
            melee_pct: 890.0,
            stat_points: [(48, 36), (36, 0), (28, 0), (32, 0), (40, 0), (50, 22)],
            color_regions: [Some(Color::hex(0x1F3A52, 1.0)), Some(Color::hex(0x38D9FF, 1.0)), None, None, Some(Color::hex(0xB4E6FF, 1.0)), None],
            saddle_label: Some("Tek Rex Saddle (110.0 Armor)".into()),
            inventory_count: 11,
            buffs_count: 0,
            hotbar_slot: None,
        },
        SpellEntry {
            spell_id: 1007,
            page: page_designs::sample_notes(1007),
            species_class: "RockDrake_Character_BP_C".into(),
            species_name: "Rock Drake".into(),
            custom_name: "Glimmer".into(),
            level: 235,
            base_level: 190,
            is_female: true,
            is_baby: true,
            baby_age: 0.42,
            imprint_pct: 48,
            favorite: false,
            mating_ready_secs: 0,
            health_cur: 5_210.0,
            health_max: 8_940.0,
            stamina_max: 2_100.0,
            weight_max: 880.0,
            melee_pct: 410.0,
            stat_points: [(35, 0), (38, 0), (22, 0), (28, 0), (33, 0), (34, 0)],
            color_regions: [Some(Color::hex(0x2B4B5E, 1.0)), Some(Color::hex(0x22F2C8, 1.0)), Some(Color::hex(0xA855F7, 1.0)), None, None, None],
            saddle_label: None,
            inventory_count: 2,
            buffs_count: 1,
            hotbar_slot: None,
        },
        SpellEntry {
            spell_id: 1008,
            page: page_designs::sample_notes(1008),
            species_class: "Ankylo_Character_BP_AB_C".into(),
            species_name: "Aberrant Ankylosaurus".into(),
            custom_name: "Glowcrush".into(),
            level: 220,
            base_level: 184,
            is_female: false,
            is_baby: false,
            baby_age: 1.0,
            imprint_pct: 100,
            favorite: false,
            mating_ready_secs: 0,
            health_cur: 6_400.0,
            health_max: 6_400.0,
            stamina_max: 820.0,
            weight_max: 1_960.0,
            melee_pct: 695.0,
            stat_points: [(30, 0), (28, 0), (20, 0), (26, 0), (38, 12), (42, 24)],
            color_regions: [Some(Color::hex(0x2D3142, 1.0)), Some(Color::hex(0x29F2E4, 1.0)), None, None, Some(Color::hex(0xB54CFF, 1.0)), None],
            saddle_label: Some("Journeyman Ankylo Saddle (64.2 Armor)".into()),
            inventory_count: 42,
            buffs_count: 0,
            hotbar_slot: None,
        },
    ]
}
