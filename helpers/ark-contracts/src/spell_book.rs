//! Spell Book wire contract, live-reloadable settings (`spell-book.json`), the stored-dino record,
//! and ordinary engram identity. The files and their crash rules live in `livemods`.
//!
//! Off by default (`SpellBookSettings::default().enabled == false`): shipping to players or live
//! servers is Jon's call. Changing the in-game name is a one-line edit (`DEFAULT_BOOK_NAME` or
//! `book_name` in `spell-book.json`).

use crate::dino_books::{Line, decode_lines, encode_lines};
use crate::map_social::MAX_WIRE_LEN;
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const VERB: &str = "spellbook";

/// Single-line display name in-game.
pub const DEFAULT_BOOK_NAME: &str = "Dino Book";

/// Ordinary ARK engram and item classes (from `ark-render/tools/mod/spell-book`, picked up
/// automatically by Ask 94's auto-engrams; configurable in `spell-book.json`).
pub const DEFAULT_ENGRAM_CLASS: &str = "EngramEntry_SpellBook_C";
/// The radius of the seal a dino is placed on, before the glyph scale: aimed and cast at one size.
pub const DEPLOY_SEAL_RADIUS_UU: f32 = 380.0;
pub const DEFAULT_ITEM_CLASS: &str = "PrimalItem_SpellBook_C";
pub const DEFAULT_ENGRAM_LEVEL: i32 = 15;
pub const DEFAULT_ENGRAM_POINTS: i32 = 8;
/// The three books, lowest first: metal, fabricator/electronic, Tek.
pub const BOOK_ITEM_CLASSES: [&str; 3] = ["PrimalItem_DinoBook_Metal_C", "PrimalItem_DinoBook_Fab_C", "PrimalItem_DinoBook_Tek_C"];
pub const BOOK_ENGRAM_CLASSES: [&str; 3] = ["EngramEntry_DinoBook_Metal_C", "EngramEntry_DinoBook_Fab_C", "EngramEntry_DinoBook_Tek_C"];
pub const BOOK_DISPLAY_NAMES: [&str; 3] = ["Dino Book (Metal)", "Dino Book (Fabricator)", "Dino Book (Tek)"];
/// Highest level of rune stages 1 to 4; anything above is stage 5.
pub const STAGE_LEVEL_BOUNDS: [u16; 4] = [50, 100, 200, 300];

/// Maps a dino's total level to rune stage `1..=5` using the Dino Book cut-offs (50/100/200/300).
pub fn stage_for_level(level: u16) -> u8 {
    1 + STAGE_LEVEL_BOUNDS.iter().filter(|&&b| level > b).count() as u8
}

/// Detects Shiny! Dinos (Workshop 2016338122) and similar shiny buffs/tags on a dino actor.
/// Kept pure so server (`livemods`) and client (`ark-render`) agree identically.
pub fn is_shiny_markers(buff_classes: &[&str], tags: &[&str], class_name: &str) -> bool {
    let has_shiny = |s: &str| {
        let low = s.to_ascii_lowercase();
        low.contains("shiny") && !low.contains("nonshiny") && !low.contains("antishiny")
    };
    has_shiny(class_name) || buff_classes.iter().any(|b| has_shiny(b)) || tags.iter().any(|t| has_shiny(t))
}

/// Detects the agreed variant byte (`0..=7`, matching `ark_contracts::dino_motion::DinoVariant`).
pub fn variant_code_for_class(class_name: &str) -> u8 {
    let low = class_name.to_ascii_lowercase();
    if low.contains("bionic") || low.contains("_tek_") || low.starts_with("tek") || low.contains("tek_") {
        1
    } else if low.contains("_ab_") || low.contains("aberrant") || low.ends_with("_ab_c") || low.contains("_bp_ab") {
        2
    } else if low.contains("corrupt") {
        6
    } else if low.contains("mega_") || low.contains("alpha_") || low.starts_with("alpha") || low.contains("megarex") || low.contains("megaraptor") || low.contains("megacarno") {
        5
    } else if low.contains("_bone") || low.contains("skeletal") {
        7
    } else if low.contains("volcano_") || low.contains("bog_") || low.contains("ocean_") || low.contains("snow_") || low.contains("lunar_") || low.contains("_x_") {
        3
    } else if low.contains("eden_") || low.contains("rockwell_") || low.contains("_r_") || low.contains("summoner_") {
        4
    } else {
        0
    }
}

/// Live-reloadable settings file next to the map's other livemods files (and client local overrides).
pub const SETTINGS_FILE: &str = "spell-book.json";
/// Folder of stored dinos, in the cluster's shared directory so a book follows its owner between maps.
pub const VAULT_DIR: &str = "spell-book-vault";

/// Visual direction selectable live in `spell-book.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum VisualDirection {
    #[default]
    RunicGrimoire,
    AstralStarMap,
    PrimalTekRelic,
}

impl VisualDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunicGrimoire => "runic_grimoire",
            Self::AstralStarMap => "astral_star_map",
            Self::PrimalTekRelic => "primal_tek_relic",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "runic_grimoire" | "runic" | "grimoire" | "a" => Some(Self::RunicGrimoire),
            "astral_star_map" | "astral" | "starmap" | "b" => Some(Self::AstralStarMap),
            "primal_tek_relic" | "tek" | "relic" | "c" => Some(Self::PrimalTekRelic),
            _ => None,
        }
    }
}

/// Glyph appearance and animation timing — all live-reloadable without restarting ARK.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct GlyphSettings {
    pub direction: VisualDirection,
    pub scale: f32,
    pub rise_secs: f32,
    pub linger_secs: f32,
    pub brightness: f32,
    pub light_intensity: f32,
    pub light_radius_uu: f32,
    pub show_scorch_underlay: bool,
    pub show_pillars: bool,
    pub show_motes: bool,
}

impl Default for GlyphSettings {
    fn default() -> Self {
        Self {
            direction: VisualDirection::RunicGrimoire,
            scale: 1.0,
            rise_secs: 1.15,
            linger_secs: 1.35,
            brightness: 1.0,
            light_intensity: 5_200.0,
            light_radius_uu: 900.0,
            show_scorch_underlay: true,
            show_pillars: true,
            show_motes: true,
        }
    }
}

/// Spatial audio cues (vanilla cooked Unreal sound cues or muted) — live-reloadable.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct SoundSettings {
    pub enabled: bool,
    pub volume: f32,
    pub cast_sound: String,
    pub capture_sound: String,
    pub page_turn_sound: String,
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            volume: 0.85,
            cast_sound: "/Game/PrimalEarth/Sound/SFX/Obelisk/Obelisk_Teleport_Cue.Obelisk_Teleport_Cue".into(),
            capture_sound: "/Game/PrimalEarth/Sound/SFX/Items/Cryopod_Capture_Cue.Cryopod_Capture_Cue".into(),
            page_turn_sound: "/Game/PrimalEarth/Sound/UI/UI_Note_Open_Cue.UI_Note_Open_Cue".into(),
        }
    }
}

/// Optional per-cast resource cost item (e.g., Element Dust, Crystal, or empty for free casting).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CastCostItem {
    pub item_class: String,
    pub quantity: u32,
}

/// Gameplay, balance, protection, and passive-storage rules — inspired by Dino Storage v2's best QoL.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct RulesSettings {
    pub cast_cooldown_secs: f32,
    pub capture_delay_secs: f32,
    pub capture_range_uu: f32,
    pub release_range_uu: f32,
    /// How many dinos each book carries at once, metal to Tek.
    pub book_slots: [usize; 3],
    /// The first discovery of a dino takes between these, longer for a higher level and a bigger body.
    pub discover_min_secs: f32,
    pub discover_max_secs: f32,
    /// A kind once learned by a survivor or their tribe is learned at once on the next dino of it;
    /// `false` makes every dino its own discovery.
    pub learn_by_kind: bool,
    /// How long a hit holds a discovery up.
    pub discover_hit_pause_secs: f32,
    /// Only the survivor's own tames, not the whole tribe's.
    pub own_dinos_only: bool,
    pub allow_capture_ridden: bool,
    pub allow_capture_babies: bool,
    pub allow_capture_unclaimed: bool,
    pub allow_release_boss_arena: bool,
    pub allow_release_caves: bool,
    pub enemy_structure_range_foundations: f32,
    pub keep_buffs: bool,
    pub passive_xp_mult: f32,
    pub passive_hp_mult: f32,
    pub passive_stam_mult: f32,
    pub passive_torpor_mult: f32,
    /// Mating waits and pregnancies go on in the book.
    pub mating_cooldown_ticks_in_book: bool,
    /// One book across every map of the cluster; `false` keeps a separate book per map.
    pub share_across_cluster: bool,
    pub cast_cost_items: Vec<CastCostItem>,
    pub excluded_classes: Vec<String>,
    pub included_classes: Vec<String>,
}

impl Default for RulesSettings {
    fn default() -> Self {
        Self {
            cast_cooldown_secs: 1.5,
            capture_delay_secs: 0.25,
            capture_range_uu: 2_400.0,
            release_range_uu: 2_800.0,
            book_slots: [3, 5, 7],
            discover_min_secs: 2.0,
            discover_max_secs: 12.0,
            learn_by_kind: true,
            discover_hit_pause_secs: 0.6,
            own_dinos_only: false,
            allow_capture_ridden: false,
            allow_capture_babies: true,
            allow_capture_unclaimed: false,
            allow_release_boss_arena: false,
            allow_release_caves: true,
            enemy_structure_range_foundations: 10.0,
            keep_buffs: true,
            passive_xp_mult: 1.05,
            passive_hp_mult: 1.05,
            passive_stam_mult: 1.05,
            passive_torpor_mult: 1.05,
            mating_cooldown_ticks_in_book: true,
            share_across_cluster: true,
            cast_cost_items: Vec::new(),
            excluded_classes: Vec::new(),
            included_classes: Vec::new(),
        }
    }
}

/// Per-species visual overrides Jon can edit live in `spell-book.json`.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct SpeciesGlyphOverride {
    pub primary_hex: Option<String>,
    pub secondary_hex: Option<String>,
    pub glow_hex: Option<String>,
    pub ring_count: Option<usize>,
    pub spokes: Option<usize>,
    pub scale_mult: Option<f32>,
}

/// Complete plain-JSON settings file (`spell-book.json`). Reloads live on edit!
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct SpellBookSettings {
    /// Off by default on trunk; Jon turns it on when ready.
    pub enabled: bool,
    /// Single-line configurable display name in-game.
    pub book_name: String,
    pub engram_class: String,
    pub item_class: String,
    pub engram_level: i32,
    pub engram_points: i32,
    pub glyph: GlyphSettings,
    pub sounds: SoundSettings,
    pub rules: RulesSettings,
    pub species_overrides: BTreeMap<String, SpeciesGlyphOverride>,
}

impl Default for SpellBookSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            book_name: DEFAULT_BOOK_NAME.to_string(),
            engram_class: DEFAULT_ENGRAM_CLASS.to_string(),
            item_class: DEFAULT_ITEM_CLASS.to_string(),
            engram_level: DEFAULT_ENGRAM_LEVEL,
            engram_points: DEFAULT_ENGRAM_POINTS,
            glyph: GlyphSettings::default(),
            sounds: SoundSettings::default(),
            rules: RulesSettings::default(),
            species_overrides: BTreeMap::new(),
        }
    }
}

impl SpellBookSettings {
    /// True when the mod is turned on and has a non-empty display name.
    pub fn active_name(&self) -> &str {
        let s = self.book_name.trim();
        if s.is_empty() { DEFAULT_BOOK_NAME } else { s }
    }
}

// ---------------------------------------------------------------------------
// The stored dino
// ---------------------------------------------------------------------------

/// One serialized inventory or equipped item carried by a stored dino.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct StoredItem {
    pub class_path: String,
    pub custom_name: String,
    pub quantity: u32,
    pub quality: u8,
    pub durability: f32,
    pub armor: f32,
    pub damage: f32,
    pub slot_kind: ItemSlotKind,
    pub skin_class: Option<String>,
    pub color_ids: [u8; 6],
    /// Opaque serialized item blob when available (preserves blueprints/custom data).
    pub raw_b64: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ItemSlotKind {
    #[default]
    Inventory,
    Saddle,
    Helmet,
    Costume,
    Weapon,
}

/// One field of a dino as the book keeps it.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum KeptValue {
    Nothing,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Real(f64),
    Text(String),
    /// A class, by its asset path.
    Class(String),
    /// A time on the clock of the map it was stored on.
    Moment(f64),
    List(Vec<KeptValue>),
    Fields(Vec<(String, KeptValue)>),
    /// A link to a dino, by `dino_key`.
    Dino(u64),
    /// A link to a survivor's body, by its player data ID.
    Survivor(u64),
    /// A link to anything else that stands on the map it was stored on.
    Placed { name: String, class: String },
    /// Not read, and why it is left as the game has it.
    Left(String),
}

/// All that a world save would hold of a dino as it was stored, but for its items and what the game
/// writes anew.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct SavedDino {
    pub map: String,
    /// That map's clock when it was stored.
    pub world_time: f64,
    /// Where it stood.
    pub at: [f32; 3],
    pub parts: Vec<SavedPart>,
    /// Dinos that were following it, by `dino_key`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub followers: Vec<u64>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub paint: Option<Paint>,
}

/// The dino itself, or an object of its own that it links to.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct SavedPart {
    /// The dino's field with the link, empty for the dino itself.
    pub field: String,
    /// Every field that is not what its class starts with. One that is not here was.
    pub values: Vec<(String, KeptValue)>,
}

/// Which picture is painted on a dino: `UStructurePaintingComponent`. The picture is a file of the map's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Paint {
    pub id: i32,
    pub revision: i32,
}

/// A dino's orders, as records written before `DinoSnapshot::saved` hold them.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct DinoBehavior {
    pub aggression_level: i32,
    pub follow_distance: i32,
    pub target_range: i32,
    pub victim_item_collection: bool,
    pub harvest_resources: bool,
    pub enable_mating: bool,
    pub enable_wandering: bool,
    pub turret_mode: bool,
    pub ignore_whistles: bool,
    pub ally_looking: bool,
    pub ai_special_attacks: bool,
    pub tribe_rank_group: u8,
}

/// What the book shows about a stored dino. The dino itself travels as the engine's own save bytes,
/// kept beside this record.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct DinoSnapshot {
    pub dino_id1: u32,
    pub dino_id2: u32,
    pub species_class: String,
    pub species_path: String,
    pub species_name: String,
    pub tamed_name: String,
    pub owner_name: String,
    pub tribe_id: i32,
    pub tribe_name: String,
    pub imprinter_name: String,
    pub imprinter_id: u64,
    pub is_female: bool,
    pub is_neutered: bool,
    pub is_baby: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_shiny: bool,
    pub baby_age: f32,
    /// Until the next cuddle; below 0, how long the baby has been asking for one. 0 = none set.
    pub next_cuddle_secs: f32,
    pub imprint_quality: f32,
    pub base_level: u16,
    pub extra_level: u16,
    pub xp: f32,
    /// Wild stat points (12 status channels) and tamed stat points (12 status channels).
    pub wild_points: [u16; 12],
    pub tamed_points: [u16; 12],
    /// Current live values for `[HP, Stam, Torpor, Oxy, Food, Water, Temp, Weight, Melee, Speed, Fort, Craft]`.
    pub current_stats: [f32; 12],
    pub max_stats: [f32; 12],
    /// 6 ARK color region IDs (0 = unset).
    pub color_ids: [u8; 6],
    /// Real-time Unix timestamp when mating cooldown finishes (0 = ready).
    pub mating_ready_unix_s: u64,
    /// Unix time it was tamed at; 0 when the game does not say.
    #[cfg_attr(feature = "serde", serde(default))]
    pub tamed_unix_s: u64,
    /// ARK's "uploaded from, tamed on" text.
    #[cfg_attr(feature = "serde", serde(default))]
    pub uploaded_from: String,
    /// Orders, in records from before `saved`; unset beside it. This and the next three are written still: the book of
    /// v0.1.26 to v0.4.11 shows no dino without them, and a release can be taken back.
    #[cfg_attr(feature = "serde", serde(default))]
    pub behavior: DinoBehavior,
    #[cfg_attr(feature = "serde", serde(default))]
    pub cuddle_food_class: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub light_pet_charge: f32,
    #[cfg_attr(feature = "serde", serde(default))]
    pub sheep_wool: f32,
    /// Only in the record of a dino that is in a book.
    #[cfg_attr(feature = "serde", serde(default))]
    pub saved: Option<SavedDino>,
    pub buffs: Vec<String>,
    pub items: Vec<StoredItem>,
    /// `FARKDinoData::DinoName` and `DinoNameInMap`, which restoring the bytes needs.
    pub dino_name: String,
    pub name_in_map: String,
    pub captured_unix_s: u64,
}

impl DinoSnapshot {
    pub fn dino_key(&self) -> u64 {
        (u64::from(self.dino_id1) << 32) | u64::from(self.dino_id2)
    }

    pub fn total_level(&self) -> u16 {
        self.base_level.saturating_add(self.extra_level)
    }
}

/// Where a stored dino stands against its map's world save. A crash rolls the world back to the last
/// save but not this record, so until a save lands the record has to say what that save may hold.
/// `boot` names the server process: only a new process has reloaded the world.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "state", rename_all = "snake_case"))]
pub enum SpellState {
    /// In the book, and no world save holds it.
    Stored,
    /// Taken out of `map`'s world; its last save may still hold the live dino.
    Captured { map: String, boot: String, at_unix_s: u64 },
    /// Put back into `map`'s world; until a save lands this record is the only durable copy.
    Summoned { map: String, boot: String, at_unix_s: u64 },
}

/// One dino being carried in a book. `spell_id` is the dino's own ID, so it is in one book at most.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct StoredSpell {
    pub spell_id: u64,
    /// The owner's player data ID, the same on every map of a cluster.
    pub owner: u64,
    pub state: SpellState,
    /// File name of the engine's save bytes, beside this record.
    pub data_file: String,
    pub dino: DinoSnapshot,
}

impl RulesSettings {
    /// What `elapsed_secs` in the book does for a dino: slow regeneration and XP. Food, age and
    /// cuddle timers stay frozen.
    pub fn apply_passive_progress(&self, dino: &mut DinoSnapshot, elapsed_secs: f32) {
        if !elapsed_secs.is_finite() || elapsed_secs <= 0.0 {
            return;
        }
        let minutes = elapsed_secs / 60.0;
        if self.passive_xp_mult > 0.0 {
            dino.xp += minutes * self.passive_xp_mult;
        }
        // Health 0.5%, stamina 2% and torpor 1% of the maximum per minute.
        for (stat, rate, mult) in [(0, 0.005, self.passive_hp_mult), (1, 0.02, self.passive_stam_mult)] {
            let max = dino.max_stats[stat];
            if mult > 0.0 && max > 0.0 && dino.current_stats[stat] < max {
                dino.current_stats[stat] = (dino.current_stats[stat] + max * rate * minutes * mult).min(max);
            }
        }
        if self.passive_torpor_mult > 0.0 && dino.max_stats[2] > 0.0 && dino.current_stats[2] > 0.0 {
            let drop = dino.max_stats[2] * 0.01 * minutes * self.passive_torpor_mult;
            dino.current_stats[2] = (dino.current_stats[2] - drop).max(0.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Wire Messages (`arkmods spellbook ...`)
// ---------------------------------------------------------------------------

/// Compact spell summary sent over the wire to render in the player's Spell Book UI.
#[derive(Clone, Debug, PartialEq)]
pub struct WireSpellSummary {
    pub spell_id: u64,
    pub species_class: String,
    /// The class's full asset path, so a client can load a species that is nowhere near.
    pub species_path: String,
    pub species_name: String,
    pub custom_name: String,
    pub level: u16,
    pub base_level: u16,
    pub flags: u8, // FLAG_*
    pub color_ids: [u8; 6],
    /// What the holder's book shows about it (`dino_books::lines`).
    pub lines: Vec<Line>,
}

pub const FLAG_FEMALE: u8 = 1;
pub const FLAG_BABY: u8 = 2;
pub const FLAG_FAVORITE: u8 = 4;
/// Carried in the book right now; without it the dino is only remembered as discovered.
pub const FLAG_IN_BOOK: u8 = 8;
/// Marked shiny (e.g. Shiny! Dinos mod 2016338122).
pub const FLAG_SHINY: u8 = 16;

/// Broadcast visual cast FX so every nearby player sees the glyph rise out of the ground!
#[derive(Clone, Debug, PartialEq)]
pub struct WireCastFx {
    pub cast_id: u64,
    pub species_class: String,
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub yaw_deg: f32,
    pub radius_uu: f32,
    pub duration_ms: u32,
    pub direction: VisualDirection,
}

/// Broadcast ground rune preview while a survivor holds a Dino Book out.
#[derive(Clone, Debug, PartialEq)]
pub struct WireAimRune {
    pub caster_id: u64,
    pub unknown: bool,
    pub progress: f32,
    pub species_class: String,
    pub stage: u8,
    pub shiny: bool,
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub yaw_deg: f32,
    pub radius_uu: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpellBookMsg {
    Config {
        enabled: bool,
        book_name: String,
        direction: VisualDirection,
        engram_level: i32,
        engram_points: i32,
        cooldown_secs: f32,
        /// Slots of the lowest book; `ListReset` carries the holder's own.
        max_stored: usize,
    },
    /// The list follows; the holder's book carries `slots` dinos (`tier`: 1=metal, 2=fab, 3=tek).
    ListReset {
        slots: usize,
        tier: u8,
    },
    /// The discovery of `dino` is `progress` of the way (`0..=1`); `1` means done.
    Discover {
        dino: u64,
        progress: f32,
        paused: bool,
        show_id: u64,
    },
    ListAdd(Vec<WireSpellSummary>),
    ListDel(u64),
    /// What the viewer's book shows about a dino they pinged.
    Card { dino: u64, title: String, sub: String, lines: Vec<Line> },
    Fx(WireCastFx),
    Show(crate::dino_motion::CastShowEvent),
    Aim(WireAimRune),
    /// Which book tier another survivor has in hand (0: none), by their `LinkedPlayerDataID`.
    Held { player_id: u64, tier: u8 },
    Result {
        ok: bool,
        text: String,
    },
}

fn sanitize(s: &str) -> String {
    s.chars().filter(|&c| c != '|' && c != ';' && c != '\n' && c != '\r' && !c.is_control()).take(48).collect()
}

pub fn encode_config(s: &SpellBookSettings) -> String {
    format!(
        "{VERB} cfg {}|{}|{}|{}|{}|{:.2}|{}",
        if s.enabled { 1 } else { 0 },
        sanitize(&s.book_name),
        s.glyph.direction.as_str(),
        s.engram_level,
        s.engram_points,
        s.rules.cast_cooldown_secs,
        s.rules.book_slots[0],
    )
}

pub fn encode_list_reset(slots: usize) -> String {
    format!("{VERB} lreset {slots}")
}

pub fn encode_list_reset_tier(slots: usize, tier: u8) -> String {
    format!("{VERB} lreset {slots}|{}", tier.clamp(1, 3))
}

pub fn encode_discover(dino: u64, progress: f32, paused: bool) -> String {
    format!("{VERB} disc {dino}|{progress:.3}|{}", u8::from(paused))
}

pub fn encode_discover_show(dino: u64, progress: f32, paused: bool, show_id: u64) -> String {
    format!("{VERB} disc {dino}|{progress:.3}|{}|{show_id}", u8::from(paused))
}

fn action_to_code(a: crate::dino_motion::CastAction) -> u8 {
    match a {
        crate::dino_motion::CastAction::Deploy => 0,
        crate::dino_motion::CastAction::Reclaim => 1,
        crate::dino_motion::CastAction::DiscoverStart => 2,
        crate::dino_motion::CastAction::DiscoverComplete => 3,
        crate::dino_motion::CastAction::Cancel => 4,
        crate::dino_motion::CastAction::Scan => 5,
    }
}

fn action_from_code(c: u8) -> Option<crate::dino_motion::CastAction> {
    Some(match c {
        0 => crate::dino_motion::CastAction::Deploy,
        1 => crate::dino_motion::CastAction::Reclaim,
        2 => crate::dino_motion::CastAction::DiscoverStart,
        3 => crate::dino_motion::CastAction::DiscoverComplete,
        4 => crate::dino_motion::CastAction::Cancel,
        5 => crate::dino_motion::CastAction::Scan,
        _ => return None,
    })
}

pub fn encode_show(ev: &crate::dino_motion::CastShowEvent) -> String {
    format!(
        "{VERB} show {}|{}|{}|{}|{:.1},{:.1},{:.1}|{:.1}|{}|{}|{}|{:.1}|{}|{}|{}|{}|{}|{:.1},{:.1},{:.1}|{:.2},{:.2},{:.2}|{:.1}|{}|{}",
        ev.show_id,
        ev.seed,
        action_to_code(ev.action),
        ev.caster_id,
        ev.caster_pos[0], ev.caster_pos[1], ev.caster_pos[2],
        ev.caster_yaw_deg,
        u8::from(ev.is_local_player),
        sanitize(&ev.dino_class),
        ev.dino_id,
        ev.dino_radius_uu,
        ev.variant,
        ev.level,
        ev.rune_stage,
        u8::from(ev.is_shiny),
        ev.book_tier,
        ev.target_pos[0], ev.target_pos[1], ev.target_pos[2],
        ev.target_normal[0], ev.target_normal[1], ev.target_normal[2],
        ev.radius_uu,
        ev.duration_ms,
        ev.appear_ms,
    )
}

pub fn encode_held(player_id: u64, tier: u8) -> String {
    format!("{VERB} held {player_id}|{tier}")
}

pub fn encode_aim(a: &WireAimRune) -> String {
    format!(
        "{VERB} aim {}|{}|{:.2}|{}|{}|{}|{:.1},{:.1},{:.1}|{:.2},{:.2},{:.2}|{:.1}|{:.1}",
        a.caster_id,
        u8::from(a.unknown),
        a.progress.clamp(0.0, 1.0),
        sanitize(&a.species_class),
        a.stage.clamp(1, 5),
        u8::from(a.shiny),
        a.pos[0], a.pos[1], a.pos[2],
        a.normal[0], a.normal[1], a.normal[2],
        a.yaw_deg,
        a.radius_uu,
    )
}

pub fn encode_client_aim(a: &WireAimRune) -> String {
    encode_aim(a)
}

pub fn encode_client_aim_clear() -> String {
    format!("{VERB} aim off")
}

pub fn encode_list_del(spell_id: u64) -> String {
    format!("{VERB} ldel {spell_id}")
}

pub fn encode_list_chunks(entries: &[WireSpellSummary]) -> Vec<String> {
    let mut out = Vec::new();
    let head = format!("{VERB} ladd ");
    let mut cur = String::new();
    for e in entries {
        let cols = e.color_ids.map(|c| c.to_string()).join(",");
        let item = format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            e.spell_id,
            sanitize(&e.species_class),
            sanitize(&e.species_name),
            sanitize(&e.custom_name),
            e.level,
            e.base_level,
            e.flags,
            cols,
            encode_lines(&e.lines),
            // A modded class's path is longer than a name may be.
            e.species_path.chars().filter(|&c| !matches!(c, '|' | ';') && !c.is_control()).take(200).collect::<String>(),
        );
        if !cur.is_empty() && head.len() + cur.len() + 1 + item.len() > MAX_WIRE_LEN {
            out.push(format!("{head}{cur}"));
            cur.clear();
        }
        if !cur.is_empty() {
            cur.push(';');
        }
        cur.push_str(&item);
    }
    if !cur.is_empty() {
        out.push(format!("{head}{cur}"));
    }
    out
}

pub fn encode_fx(fx: &WireCastFx) -> String {
    format!(
        "{VERB} fx {}|{}|{:.1},{:.1},{:.1}|{:.3},{:.3},{:.3}|{:.1}|{:.1}|{}|{}",
        fx.cast_id,
        sanitize(&fx.species_class),
        fx.pos[0],
        fx.pos[1],
        fx.pos[2],
        fx.normal[0],
        fx.normal[1],
        fx.normal[2],
        fx.yaw_deg,
        fx.radius_uu,
        fx.duration_ms,
        fx.direction.as_str(),
    )
}

pub fn encode_result(ok: bool, text: &str) -> String {
    format!("{VERB} res {}|{}", if ok { "ok" } else { "err" }, sanitize(text))
}

pub fn encode_card(dino: u64, title: &str, sub: &str, lines: &[Line]) -> String {
    format!("{VERB} card {dino}|{}|{}|{}", sanitize(title), sanitize(sub), encode_lines(lines))
}

/// A dino was pinged: with a book in hand it is learned, and a learned one is answered with its card.
pub fn encode_client_ping(dino_key: u64) -> String {
    format!("{VERB} ping {dino_key}")
}

/// Left click on a dino: discover it the first time, take it into the book after that.
pub fn encode_client_take(dino_key: u64) -> String {
    format!("{VERB} take {dino_key}")
}

pub fn encode_client_cast(spell_id: u64, pos: [f32; 3], normal: [f32; 3], yaw_deg: f32) -> String {
    format!(
        "{VERB} cast {spell_id}|{:.1},{:.1},{:.1}|{:.3},{:.3},{:.3}|{:.1}",
        pos[0], pos[1], pos[2], normal[0], normal[1], normal[2], yaw_deg
    )
}

fn parse_vec3(s: &str) -> Option<[f32; 3]> {
    let mut it = s.split(',');
    let x = it.next()?.trim().parse::<f32>().ok()?;
    let y = it.next()?.trim().parse::<f32>().ok()?;
    let z = it.next()?.trim().parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some([x, y, z])
}

/// Decodes what follows `spellbook ` (server -> client messages).
pub fn decode_server_msg(arg: &str) -> Option<SpellBookMsg> {
    let (kind, rest) = arg.trim().split_once(' ').unwrap_or((arg.trim(), ""));
    match kind {
        "cfg" => {
            let p: Vec<&str> = rest.split('|').collect();
            if p.len() < 7 {
                return None;
            }
            Some(SpellBookMsg::Config {
                enabled: p[0].trim() == "1",
                book_name: p[1].trim().to_string(),
                direction: VisualDirection::parse(p[2]).unwrap_or_default(),
                engram_level: p[3].trim().parse().ok()?,
                engram_points: p[4].trim().parse().ok()?,
                cooldown_secs: p[5].trim().parse().ok()?,
                max_stored: p[6].trim().parse().ok()?,
            })
        }
        "lreset" => {
            let mut p = rest.split('|');
            let slots = p.next()?.trim().parse().ok()?;
            let tier = p.next().and_then(|t| t.trim().parse().ok()).unwrap_or(1u8).clamp(1, 3);
            Some(SpellBookMsg::ListReset { slots, tier })
        }
        "disc" => {
            let mut p = rest.split('|');
            let dino = p.next()?.trim().parse().ok()?;
            let progress: f32 = p.next()?.trim().parse().ok()?;
            let paused = p.next()?.trim() == "1";
            let show_id = p.next().and_then(|s| s.trim().parse().ok()).unwrap_or(dino);
            progress.is_finite().then_some(SpellBookMsg::Discover { dino, progress: progress.clamp(0.0, 1.0), paused, show_id })
        }
        "ldel" => Some(SpellBookMsg::ListDel(rest.trim().parse().ok()?)),
        "ladd" => {
            let mut out = Vec::new();
            for part in rest.split(';').filter(|s| !s.trim().is_empty()) {
                let p: Vec<&str> = part.split('|').collect();
                if p.len() < 10 {
                    return None;
                }
                let cols: Vec<u8> = p[7].split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if cols.len() != 6 {
                    return None;
                }
                out.push(WireSpellSummary {
                    spell_id: p[0].trim().parse().ok()?,
                    species_class: p[1].trim().to_string(),
                    species_name: p[2].trim().to_string(),
                    custom_name: p[3].trim().to_string(),
                    level: p[4].trim().parse().ok()?,
                    base_level: p[5].trim().parse().ok()?,
                    flags: p[6].trim().parse().ok()?,
                    color_ids: [cols[0], cols[1], cols[2], cols[3], cols[4], cols[5]],
                    lines: decode_lines(p[8]),
                    species_path: p[9].trim().to_string(),
                });
            }
            Some(SpellBookMsg::ListAdd(out))
        }
        "card" => {
            let mut p = rest.splitn(4, '|');
            Some(SpellBookMsg::Card { dino: p.next()?.trim().parse().ok()?, title: p.next()?.to_string(), sub: p.next()?.to_string(), lines: decode_lines(p.next()?) })
        }
        "fx" => {
            let p: Vec<&str> = rest.split('|').collect();
            if p.len() < 8 {
                return None;
            }
            Some(SpellBookMsg::Fx(WireCastFx {
                cast_id: p[0].trim().parse().ok()?,
                species_class: p[1].trim().to_string(),
                pos: parse_vec3(p[2])?,
                normal: parse_vec3(p[3])?,
                yaw_deg: p[4].trim().parse().ok()?,
                radius_uu: p[5].trim().parse().ok()?,
                duration_ms: p[6].trim().parse().ok()?,
                direction: VisualDirection::parse(p[7]).unwrap_or_default(),
            }))
        }
        "show" => {
            let p: Vec<&str> = rest.split('|').collect();
            if p.len() < 20 {
                return None;
            }
            Some(SpellBookMsg::Show(crate::dino_motion::CastShowEvent {
                show_id: p[0].trim().parse().ok()?,
                seed: p[1].trim().parse().ok()?,
                action: action_from_code(p[2].trim().parse().ok()?)?,
                caster_id: p[3].trim().parse().ok()?,
                caster_pos: parse_vec3(p[4])?,
                caster_yaw_deg: p[5].trim().parse().ok()?,
                is_local_player: p[6].trim() == "1",
                dino_class: p[7].trim().to_string(),
                dino_id: p[8].trim().parse().ok()?,
                dino_radius_uu: p[9].trim().parse().ok()?,
                variant: p[10].trim().parse().ok()?,
                level: p[11].trim().parse().ok()?,
                rune_stage: p[12].trim().parse().ok()?,
                is_shiny: p[13].trim() == "1",
                book_tier: p[14].trim().parse().ok()?,
                target_pos: parse_vec3(p[15])?,
                target_normal: parse_vec3(p[16])?,
                radius_uu: p[17].trim().parse().ok()?,
                duration_ms: p[18].trim().parse().ok()?,
                appear_ms: p[19].trim().parse().ok()?,
            }))
        }
        "held" => {
            let (id, tier) = rest.split_once('|')?;
            Some(SpellBookMsg::Held { player_id: id.trim().parse().ok()?, tier: tier.trim().parse().ok().filter(|&t: &u8| t <= 3)? })
        }
        "aim" => {
            if rest.trim() == "off" {
                return Some(SpellBookMsg::Aim(WireAimRune {
                    caster_id: 0,
                    unknown: false,
                    progress: 0.0,
                    species_class: String::new(),
                    stage: 1,
                    shiny: false,
                    pos: [0.0; 3],
                    normal: [0.0, 0.0, 1.0],
                    yaw_deg: 0.0,
                    radius_uu: 0.0,
                }));
            }
            let p: Vec<&str> = rest.split('|').collect();
            if p.len() < 10 {
                return None;
            }
            let progress: f32 = p[2].trim().parse().ok()?;
            Some(SpellBookMsg::Aim(WireAimRune {
                caster_id: p[0].trim().parse().ok()?,
                unknown: p[1].trim() == "1",
                progress: if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 },
                species_class: p[3].trim().to_string(),
                stage: p[4].trim().parse::<u8>().ok()?.clamp(1, 5),
                shiny: p[5].trim() == "1",
                pos: parse_vec3(p[6])?,
                normal: parse_vec3(p[7])?,
                yaw_deg: p[8].trim().parse().ok()?,
                radius_uu: p[9].trim().parse().ok()?,
            }))
        }
        "res" => {
            let (tag, text) = rest.split_once('|')?;
            Some(SpellBookMsg::Result { ok: tag.trim() == "ok", text: text.trim().to_string() })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dino(id1: u32, id2: u32, species: &str) -> DinoSnapshot {
        DinoSnapshot {
            dino_id1: id1,
            dino_id2: id2,
            species_class: species.into(),
            species_path: format!("/Game/PrimalEarth/Dinos/{species}"),
            species_name: "Rex".into(),
            tamed_name: "Cinderjaw".into(),
            owner_name: "Jon".into(),
            tribe_id: 50_000_001,
            tribe_name: "Arcane".into(),
            imprinter_name: "Jon".into(),
            imprinter_id: 12345,
            is_female: false,
            is_neutered: false,
            is_baby: false,
            is_shiny: false,
            baby_age: 1.0,
            next_cuddle_secs: 0.0,
            imprint_quality: 1.0,
            base_level: 224,
            extra_level: 60,
            xp: 12000.0,
            wild_points: [46, 34, 28, 31, 38, 47, 0, 0, 0, 0, 0, 0],
            tamed_points: [40, 0, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0],
            current_stats: [30000.0, 1500.0, 200.0, 8000.0, 5000.0, 0.0, 0.0, 1140.0, 8.42, 1.0, 0.0, 0.0],
            max_stats: [38420.0, 1920.0, 4000.0, 8000.0, 5000.0, 0.0, 0.0, 1140.0, 8.42, 1.0, 0.0, 0.0],
            color_ids: [1, 14, 0, 36, 79, 4],
            mating_ready_unix_s: 0,
            tamed_unix_s: 0,
            uploaded_from: String::new(),
            behavior: DinoBehavior::default(),
            cuddle_food_class: String::new(),
            light_pet_charge: 0.0,
            sheep_wool: 0.0,
            saved: None,
            buffs: vec!["Buff_TekGlow_C".into()],
            items: vec![StoredItem {
                class_path: "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Saddles/PrimalItemArmor_RexSaddle.PrimalItemArmor_RexSaddle_C".into(),
                custom_name: String::new(),
                quantity: 1,
                quality: 5,
                durability: 100.0,
                armor: 124.0,
                damage: 0.0,
                slot_kind: ItemSlotKind::Saddle,
                skin_class: None,
                color_ids: [0; 6],
                raw_b64: String::new(),
            }],
            dino_name: "Cinderjaw".into(),
            name_in_map: "Rex_Character_BP_C_1".into(),
            captured_unix_s: 1_700_000_000,
        }
    }

    /// What the book of v0.1.26 to v0.4.11 asks of a record beyond today's fields.
    #[cfg(feature = "serde")]
    #[test]
    fn a_record_can_be_read_by_the_book_a_release_is_taken_back_to() {
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct Older {
            cuddle_food_class: String,
            light_pet_charge: f32,
            sheep_wool: f32,
            behavior: DinoBehavior,
        }
        let mut dino = sample_dino(1, 2, "Rex_Character_BP_C");
        dino.saved = Some(SavedDino { map: "TheIsland".into(), world_time: 1.0, at: [0.0; 3], parts: Vec::new(), followers: Vec::new(), paint: None });
        serde_json::from_str::<Older>(&serde_json::to_string(&dino).unwrap()).unwrap();
    }

    #[test]
    fn settings_are_off_by_default_and_round_trip_json() {
        let def = SpellBookSettings::default();
        assert!(!def.enabled, "Spell Book must default to OFF on trunk");
        assert_eq!(def.book_name, "Dino Book");
        assert_eq!(def.rules.book_slots, [3, 5, 7]);
        assert_eq!(def.glyph.direction, VisualDirection::RunicGrimoire);
        #[cfg(feature = "serde")]
        {
            let j = serde_json::to_string_pretty(&def).unwrap();
            let back: SpellBookSettings = serde_json::from_str(&j).unwrap();
            assert_eq!(back, def);
        }
    }

    #[test]
    fn passive_progress_heals_and_never_touches_food() {
        let rules = RulesSettings::default();
        let mut dino = sample_dino(1, 2, "Rex_Character_BP_C");
        let food = dino.current_stats[4];
        rules.apply_passive_progress(&mut dino, 3_600.0);
        assert_eq!(dino.current_stats[0], dino.max_stats[0]);
        assert_eq!(dino.current_stats[2], 0.0);
        assert_eq!(dino.current_stats[4], food);
    }

    #[test]
    fn wire_messages_round_trip_under_wire_limit() {
        let mut cfg = SpellBookSettings::default();
        cfg.enabled = true;
        let enc = encode_config(&cfg);
        assert!(enc.len() <= MAX_WIRE_LEN);
        assert!(matches!(
            decode_server_msg(enc.strip_prefix("spellbook ").unwrap()),
            Some(SpellBookMsg::Config { enabled: true, ref book_name, .. }) if book_name == "Dino Book"
        ));

        let fx = WireCastFx {
            cast_id: 9,
            species_class: "Rex_Character_BP_C".into(),
            pos: [100.0, 200.0, 300.0],
            normal: [0.0, 0.0, 1.0],
            yaw_deg: 45.0,
            radius_uu: 430.0,
            duration_ms: 2500,
            direction: VisualDirection::RunicGrimoire,
        };
        let disc = encode_discover(u64::MAX, 0.5, true);
        assert_eq!(decode_server_msg(disc.strip_prefix("spellbook ").unwrap()), Some(SpellBookMsg::Discover { dino: u64::MAX, progress: 0.5, paused: true, show_id: u64::MAX }));
        let show = crate::dino_motion::CastShowEvent {
            show_id: 77,
            seed: 123456,
            action: crate::dino_motion::CastAction::Deploy,
            caster_id: 99,
            caster_pos: [1.0, 2.0, 3.0],
            caster_yaw_deg: 90.0,
            is_local_player: true,
            dino_class: "Rex_Character_BP_C".into(),
            dino_id: 55,
            dino_radius_uu: 180.0,
            variant: 1,
            level: 280,
            rune_stage: 4,
            is_shiny: true,
            book_tier: 3,
            target_pos: [400.0, 200.0, 10.0],
            target_normal: [0.0, 0.0, 1.0],
            radius_uu: 430.0,
            duration_ms: 1900,
            appear_ms: crate::dino_motion::DEPLOY_APPEAR_MS,
        };
        let show_enc = encode_show(&show);
        assert!(show_enc.len() <= MAX_WIRE_LEN, "show wire {} > {MAX_WIRE_LEN}", show_enc.len());
        assert_eq!(decode_server_msg(show_enc.strip_prefix("spellbook ").unwrap()), Some(SpellBookMsg::Show(show)));
        let aim = WireAimRune {
            caster_id: 99,
            unknown: true,
            progress: 0.42,
            species_class: "Dodo_Character_BP_C".into(),
            stage: 2,
            shiny: true,
            pos: [10.0, 20.0, 30.0],
            normal: [0.0, 0.0, 1.0],
            yaw_deg: 15.0,
            radius_uu: 180.0,
        };
        let aim_enc = encode_aim(&aim);
        assert!(aim_enc.len() <= MAX_WIRE_LEN);
        assert_eq!(decode_server_msg(aim_enc.strip_prefix("spellbook ").unwrap()), Some(SpellBookMsg::Aim(aim)));
        assert!(is_shiny_markers(&["Buff_ShinyDinos_C"], &[], "Rex_Character_BP_C"));
        assert!(!is_shiny_markers(&["Buff_TekGlow_C"], &[], "Rex_Character_BP_C"));
        assert_eq!([1, 50, 51, 100, 101, 200, 201, 300, 301].map(stage_for_level), [1, 1, 2, 2, 3, 3, 4, 4, 5]);
        let fx_enc = encode_fx(&fx);
        assert_eq!(decode_server_msg(fx_enc.strip_prefix("spellbook ").unwrap()), Some(SpellBookMsg::Fx(fx)));

        let entries: Vec<WireSpellSummary> = (1..=40)
            .map(|i| WireSpellSummary {
                spell_id: i,
                species_class: "Rex_Character_BP_C".into(),
                species_name: "Tyrannosaurus Rex".into(),
                species_path: "/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.Rex_Character_BP_C".into(),
                custom_name: format!("Rex {i}"),
                level: 250,
                base_level: 200,
                flags: 1,
                color_ids: [1, 2, 3, 4, 5, 6],
                lines: decode_lines("Health=35000 / 38000=35000,38000~Weight=500"),
            })
            .collect();
        let chunks = encode_list_chunks(&entries);
        assert!(chunks.len() > 1);
        let mut back = Vec::new();
        for ch in chunks {
            assert!(ch.len() <= MAX_WIRE_LEN);
            if let Some(SpellBookMsg::ListAdd(v)) = decode_server_msg(ch.strip_prefix("spellbook ").unwrap()) {
                back.extend(v);
            }
        }
        assert_eq!(back, entries);
    }

    #[test]
    fn a_held_book_round_trips_and_an_unknown_tier_is_refused() {
        let body = encode_held(42, 2);
        let arg = body.strip_prefix(&format!("{VERB} ")).unwrap();
        assert_eq!(decode_server_msg(arg), Some(SpellBookMsg::Held { player_id: 42, tier: 2 }));
        assert_eq!(decode_server_msg("held 42|4"), None);
    }
}
