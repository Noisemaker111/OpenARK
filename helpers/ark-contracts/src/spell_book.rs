//! Spell Book wire contract, live-reloadable settings (`spell-book.json`), the stored-dino record,
//! and ordinary engram identity. The files and their crash rules live in `livemods`.
//!
//! Off by default (`SpellBookSettings::default().enabled == false`): shipping to players or live
//! servers is Jon's call. Changing the in-game name is a one-line edit (`DEFAULT_BOOK_NAME` or
//! `book_name` in `spell-book.json`).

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
pub const DEFAULT_ITEM_CLASS: &str = "PrimalItem_SpellBook_C";
pub const DEFAULT_ENGRAM_LEVEL: i32 = 15;
pub const DEFAULT_ENGRAM_POINTS: i32 = 8;
/// The three books, lowest first: metal, fabricator/electronic, Tek.
pub const BOOK_ITEM_CLASSES: [&str; 3] = ["PrimalItem_DinoBook_Metal_C", "PrimalItem_DinoBook_Fab_C", "PrimalItem_DinoBook_Tek_C"];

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
    pub keep_saddle: bool,
    pub keep_inventory: bool,
    pub keep_buffs: bool,
    pub keep_behavior_toggles: bool,
    pub passive_xp_mult: f32,
    pub passive_hp_mult: f32,
    pub passive_stam_mult: f32,
    pub passive_torpor_mult: f32,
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
            discover_min_secs: 10.0,
            discover_max_secs: 60.0,
            discover_hit_pause_secs: 3.0,
            own_dinos_only: false,
            allow_capture_ridden: false,
            allow_capture_babies: true,
            allow_capture_unclaimed: false,
            allow_release_boss_arena: false,
            allow_release_caves: true,
            enemy_structure_range_foundations: 10.0,
            keep_saddle: true,
            keep_inventory: true,
            keep_buffs: true,
            keep_behavior_toggles: true,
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

/// Behavioral toggles preserved across storage (Dino Storage v2's signature QoL over Cryopods).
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
    pub baby_age: f32,
    pub next_cuddle_secs: f32,
    pub cuddle_food_class: String,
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
    pub light_pet_charge: f32,
    pub sheep_wool: f32,
    pub behavior: DinoBehavior,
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
    pub species_name: String,
    pub custom_name: String,
    pub level: u16,
    pub base_level: u16,
    pub flags: u8, // FLAG_*
    pub imprint_pct: u8,
    pub mating_ready_secs: u32,
    pub melee_pct: u16,
    pub color_ids: [u8; 6],
    pub items_count: u16,
    pub stats: WireStats,
}

pub const FLAG_FEMALE: u8 = 1;
pub const FLAG_BABY: u8 = 2;
pub const FLAG_FAVORITE: u8 = 4;
/// Carried in the book right now; without it the dino is only remembered as discovered.
pub const FLAG_IN_BOOK: u8 = 8;

/// ARK's bars for a stored dino, each `[health, stamina, torpor, oxygen, food, weight]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WireStats {
    pub current: [u32; 6],
    pub max: [u32; 6],
    pub speed_pct: u16,
}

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
    /// The list follows; the holder's book carries `slots` dinos.
    ListReset {
        slots: usize,
    },
    /// The discovery of `dino` is `progress` of the way (`0..=1`); `1` means done.
    Discover {
        dino: u64,
        progress: f32,
        paused: bool,
    },
    ListAdd(Vec<WireSpellSummary>),
    ListDel(u64),
    Fx(WireCastFx),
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

pub fn encode_discover(dino: u64, progress: f32, paused: bool) -> String {
    format!("{VERB} disc {dino}|{progress:.3}|{}", u8::from(paused))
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
        let stats = e.stats.current.iter().chain(&e.stats.max).map(u32::to_string).chain([e.stats.speed_pct.to_string()]);
        let stats = stats.collect::<Vec<_>>().join(",");
        let item = format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            e.spell_id,
            sanitize(&e.species_class),
            sanitize(&e.species_name),
            sanitize(&e.custom_name),
            e.level,
            e.base_level,
            e.flags,
            e.imprint_pct,
            e.mating_ready_secs,
            e.melee_pct,
            cols,
            e.items_count,
            stats,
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
        "lreset" => Some(SpellBookMsg::ListReset { slots: rest.trim().parse().ok()? }),
        "disc" => {
            let mut p = rest.split('|');
            let dino = p.next()?.trim().parse().ok()?;
            let progress: f32 = p.next()?.trim().parse().ok()?;
            let paused = p.next()?.trim() == "1";
            progress.is_finite().then_some(SpellBookMsg::Discover { dino, progress: progress.clamp(0.0, 1.0), paused })
        }
        "ldel" => Some(SpellBookMsg::ListDel(rest.trim().parse().ok()?)),
        "ladd" => {
            let mut out = Vec::new();
            for part in rest.split(';').filter(|s| !s.trim().is_empty()) {
                let p: Vec<&str> = part.split('|').collect();
                if p.len() < 13 {
                    return None;
                }
                let cols: Vec<u8> = p[10].split(',').filter_map(|x| x.trim().parse().ok()).collect();
                let stats: Vec<u32> = p[12].split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if cols.len() != 6 || stats.len() != 13 {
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
                    imprint_pct: p[7].trim().parse().ok()?,
                    mating_ready_secs: p[8].trim().parse().ok()?,
                    melee_pct: p[9].trim().parse().ok()?,
                    color_ids: [cols[0], cols[1], cols[2], cols[3], cols[4], cols[5]],
                    items_count: p[11].trim().parse().ok()?,
                    stats: WireStats {
                        current: std::array::from_fn(|i| stats[i]),
                        max: std::array::from_fn(|i| stats[6 + i]),
                        speed_pct: u16::try_from(stats[12]).unwrap_or(u16::MAX),
                    },
                });
            }
            Some(SpellBookMsg::ListAdd(out))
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
            baby_age: 1.0,
            next_cuddle_secs: 0.0,
            cuddle_food_class: String::new(),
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
            light_pet_charge: 0.0,
            sheep_wool: 0.0,
            behavior: DinoBehavior::default(),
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
        assert_eq!(decode_server_msg(disc.strip_prefix("spellbook ").unwrap()), Some(SpellBookMsg::Discover { dino: u64::MAX, progress: 0.5, paused: true }));
        let fx_enc = encode_fx(&fx);
        assert_eq!(decode_server_msg(fx_enc.strip_prefix("spellbook ").unwrap()), Some(SpellBookMsg::Fx(fx)));

        let entries: Vec<WireSpellSummary> = (1..=40)
            .map(|i| WireSpellSummary {
                spell_id: i,
                species_class: "Rex_Character_BP_C".into(),
                species_name: "Tyrannosaurus Rex".into(),
                custom_name: format!("Rex {i}"),
                level: 250,
                base_level: 200,
                flags: 1,
                imprint_pct: 100,
                mating_ready_secs: 0,
                melee_pct: 820,
                color_ids: [1, 2, 3, 4, 5, 6],
                items_count: 10,
                stats: WireStats { current: [35000, 1500, 0, 750, 4200, 310], max: [38000, 1920, 2800, 750, 6000, 500], speed_pct: 108 },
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
}
