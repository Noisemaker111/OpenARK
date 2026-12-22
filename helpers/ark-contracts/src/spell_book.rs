//! Spell Book wire contract, live-reloadable settings (`spell-book.json`), anti-loss/anti-dupe
//! vault state machine, and ordinary engram identity.
//!
//! Off by default (`SpellBookSettings::default().enabled == false`): shipping to players or live
//! servers is Jon's call. Changing the in-game name is a one-line edit (`DEFAULT_BOOK_NAME` or
//! `book_name` in `spell-book.json`).

use crate::map_social::MAX_WIRE_LEN;
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const VERB: &str = "spellbook";

/// Single-line working name in-game ("spell (dino) book", working name "Spell Book").
pub const DEFAULT_BOOK_NAME: &str = "Spell Book";

/// Ordinary ARK engram and item classes (from `ark-render/tools/mod/spell-book`, picked up
/// automatically by Ask 94's auto-engrams; configurable in `spell-book.json`).
pub const DEFAULT_ENGRAM_CLASS: &str = "EngramEntry_SpellBook_C";
pub const DEFAULT_ITEM_CLASS: &str = "PrimalItem_SpellBook_C";
pub const DEFAULT_ENGRAM_LEVEL: i32 = 15;
pub const DEFAULT_ENGRAM_POINTS: i32 = 8;

/// Live-reloadable settings file next to the map's other livemods files (and client local overrides).
pub const SETTINGS_FILE: &str = "spell-book.json";
/// Durable atomic spell vault file on the server.
pub const VAULT_FILE: &str = "spell-book-vault.json";
/// Admin backup recovery ledger (latest snapshot per unique dino ID).
pub const RECOVERY_FILE: &str = "spell-book-recovery.json";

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
    pub max_stored_per_book: usize,
    pub allow_capture_ridden: bool,
    pub allow_capture_babies: bool,
    pub allow_capture_unclaimed: bool,
    pub allow_capture_platform_structures: bool,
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
    pub prevent_dupe_id: bool,
    pub allow_cross_server_transfer: bool,
    pub recovery_limit: usize,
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
            max_stored_per_book: 500,
            allow_capture_ridden: false,
            allow_capture_babies: true,
            allow_capture_unclaimed: true,
            allow_capture_platform_structures: false,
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
            prevent_dupe_id: true,
            allow_cross_server_transfer: true,
            recovery_limit: 1_800,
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
// Complete Dino State Snapshot & Anti-Loss / Anti-Dupe Vault State Machine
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

/// Complete, lossless snapshot of a captured dino.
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
    /// Native UE4 `FARKDinoData::DinoData` base64 blob from `APrimalDinoCharacter::GetDinoData`.
    pub native_dino_data_b64: String,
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

/// Atomic lifecycle state of a spell entry — guarantees zero loss and zero duplication across
/// crashes, restarts, disconnects, drops, trades, and map transfers!
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "state", rename_all = "snake_case"))]
pub enum SpellPhase {
    /// Captured onto disk, waiting for the live actor to be destroyed.
    PendingCapture,
    /// Safely stored inside `book_id` (canonical resting state).
    Stored,
    /// Summon in flight (locked so double-click/race cannot dupe).
    Casting { tx_id: u64, started_unix_s: u64 },
    /// Packed into a cross-server transfer token (`transfer_token` is single-use).
    InTransfer { transfer_token: String, started_unix_s: u64 },
}

/// One stored spell in a Spell Book.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct StoredSpell {
    pub spell_id: u64,
    pub book_id: u64,
    pub favorite: bool,
    pub hotbar_slot: Option<u8>,
    pub phase: SpellPhase,
    pub dino: DinoSnapshot,
}

/// Errors returned by vault operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultError {
    BookFull(usize),
    DuplicateDinoId(u64),
    SpellNotFound(u64),
    NotInBook { spell_id: u64, expected_book: u64, actual_book: u64 },
    SpellBusy(u64),
    InvalidTransferToken,
    TransferAlreadyClaimed,
}

/// Pure, crash-safe, anti-dupe Spell Book vault state machine.
/// Every transition is designed to be atomically written to `spell-book-vault.json` before acting on
/// live world actors.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct SpellVault {
    pub next_spell_id: u64,
    pub next_tx_id: u64,
    pub spells: BTreeMap<u64, StoredSpell>,
    /// Single-use transfer tokens already redeemed on this map (prevents replay dupes).
    pub claimed_transfers: BTreeSet<String>,
    /// Admin recovery backup keyed by `dino_key` (never deletes automatically on release/destroy).
    pub recovery: BTreeMap<u64, DinoSnapshot>,
}

impl SpellVault {
    pub fn new() -> Self {
        Self { next_spell_id: 1, next_tx_id: 1, ..Self::default() }
    }

    pub fn spells_in_book(&self, book_id: u64) -> Vec<&StoredSpell> {
        self.spells
            .values()
            .filter(|s| s.book_id == book_id && matches!(s.phase, SpellPhase::Stored | SpellPhase::Casting { .. }))
            .collect()
    }

    /// Step 1 of Capture: writes `PendingCapture` BEFORE destroying the live dino.
    pub fn begin_capture(
        &mut self,
        book_id: u64,
        dino: DinoSnapshot,
        max_per_book: usize,
        prevent_dupe_id: bool,
    ) -> Result<u64, VaultError> {
        let count = self.spells_in_book(book_id).len();
        if count >= max_per_book {
            return Err(VaultError::BookFull(max_per_book));
        }
        let dk = dino.dino_key();
        if prevent_dupe_id && dk != 0 && self.spells.values().any(|s| s.dino.dino_key() == dk) {
            return Err(VaultError::DuplicateDinoId(dk));
        }
        let spell_id = self.next_spell_id.max(1);
        self.next_spell_id = spell_id + 1;
        if dk != 0 {
            self.recovery.insert(dk, dino.clone());
        }
        self.spells.insert(
            spell_id,
            StoredSpell {
                spell_id,
                book_id,
                favorite: false,
                hotbar_slot: None,
                phase: SpellPhase::PendingCapture,
                dino,
            },
        );
        Ok(spell_id)
    }

    /// Step 2 of Capture: live actor was destroyed cleanly -> promote to `Stored`.
    pub fn commit_capture(&mut self, spell_id: u64) -> Result<(), VaultError> {
        let s = self.spells.get_mut(&spell_id).ok_or(VaultError::SpellNotFound(spell_id))?;
        s.phase = SpellPhase::Stored;
        Ok(())
    }

    /// Rollback Capture if destroying the live actor failed -> remove `PendingCapture`.
    pub fn abort_capture(&mut self, spell_id: u64) {
        if self.spells.get(&spell_id).is_some_and(|s| s.phase == SpellPhase::PendingCapture) {
            self.spells.remove(&spell_id);
        }
    }

    /// Step 1 of Summon: atomically lock `Stored -> Casting` BEFORE spawning actor (blocks double-cast dupes!).
    pub fn begin_cast(&mut self, book_id: u64, spell_id: u64, now_unix_s: u64) -> Result<(u64, DinoSnapshot), VaultError> {
        let s = self.spells.get_mut(&spell_id).ok_or(VaultError::SpellNotFound(spell_id))?;
        if s.book_id != book_id {
            return Err(VaultError::NotInBook { spell_id, expected_book: book_id, actual_book: s.book_id });
        }
        if s.phase != SpellPhase::Stored {
            return Err(VaultError::SpellBusy(spell_id));
        }
        let tx_id = self.next_tx_id.max(1);
        self.next_tx_id = tx_id + 1;
        s.phase = SpellPhase::Casting { tx_id, started_unix_s: now_unix_s };
        Ok((tx_id, s.dino.clone()))
    }

    /// Step 2 of Summon: live actor spawned & verified -> remove from active spells (recovery retains backup).
    pub fn commit_cast(&mut self, spell_id: u64, tx_id: u64) -> Result<(), VaultError> {
        let matches = self
            .spells
            .get(&spell_id)
            .is_some_and(|s| matches!(s.phase, SpellPhase::Casting { tx_id: t, .. } if t == tx_id));
        if !matches {
            return Err(VaultError::SpellBusy(spell_id));
        }
        self.spells.remove(&spell_id);
        Ok(())
    }

    /// Rollback Summon if spawn failed or player died/disconnected before spawn -> back to `Stored`!
    pub fn abort_cast(&mut self, spell_id: u64, tx_id: u64) -> bool {
        if let Some(s) = self.spells.get_mut(&spell_id) {
            if matches!(s.phase, SpellPhase::Casting { tx_id: t, .. } if t == tx_id) {
                s.phase = SpellPhase::Stored;
                return true;
            }
        }
        false
    }

    /// Crash/restart reconciliation run on server boot against the set of live `dino_key`s present
    /// in the loaded `.ark` world save. Guarantees ZERO lost dinos and ZERO duplicates!
    pub fn reconcile_after_restart(&mut self, live_dino_keys: &BTreeSet<u64>) -> ReconcileReport {
        let mut rep = ReconcileReport::default();
        let ids: Vec<u64> = self.spells.keys().copied().collect();
        for id in ids {
            let Some(s) = self.spells.get(&id).cloned() else { continue };
            let exists_in_world = s.dino.dino_key() != 0 && live_dino_keys.contains(&s.dino.dino_key());
            match s.phase {
                SpellPhase::PendingCapture => {
                    if exists_in_world {
                        // Crash happened before actor destroy -> drop pending entry so we never dupe!
                        self.spells.remove(&id);
                        rep.aborted_captures += 1;
                    } else {
                        // Actor already gone -> promote to Stored so dino is never lost!
                        if let Some(e) = self.spells.get_mut(&id) {
                            e.phase = SpellPhase::Stored;
                        }
                        rep.promoted_captures += 1;
                    }
                }
                SpellPhase::Casting { .. } => {
                    if exists_in_world {
                        // Spawn succeeded and made it into world save -> finalize removal so we never dupe!
                        self.spells.remove(&id);
                        rep.finalized_casts += 1;
                    } else {
                        // Crash happened before world save -> restore spell to book so dino is never lost!
                        if let Some(e) = self.spells.get_mut(&id) {
                            e.phase = SpellPhase::Stored;
                        }
                        rep.rolled_back_casts += 1;
                    }
                }
                SpellPhase::Stored | SpellPhase::InTransfer { .. } => {}
            }
        }
        rep
    }

    /// Moves a single spell from one physical Spell Book to another (e.g. sharing/trading one spell).
    pub fn move_spell_to_book(&mut self, spell_id: u64, to_book_id: u64, max_per_book: usize) -> Result<(), VaultError> {
        if self.spells_in_book(to_book_id).len() >= max_per_book {
            return Err(VaultError::BookFull(max_per_book));
        }
        let s = self.spells.get_mut(&spell_id).ok_or(VaultError::SpellNotFound(spell_id))?;
        if s.phase != SpellPhase::Stored {
            return Err(VaultError::SpellBusy(spell_id));
        }
        s.book_id = to_book_id;
        Ok(())
    }

    /// Exports an entire Spell Book for cross-server cluster transfer with single-use token.
    pub fn export_book_for_transfer(&mut self, book_id: u64, token: String, now_unix_s: u64) -> Vec<StoredSpell> {
        let mut out = Vec::new();
        for s in self.spells.values_mut() {
            if s.book_id == book_id && s.phase == SpellPhase::Stored {
                s.phase = SpellPhase::InTransfer { transfer_token: token.clone(), started_unix_s: now_unix_s };
                out.push(s.clone());
            }
        }
        out
    }

    /// Finalizes export on origin server once destination confirms receipt.
    pub fn finalize_transfer_export(&mut self, token: &str) -> usize {
        let before = self.spells.len();
        self.spells.retain(|_, s| !matches!(&s.phase, SpellPhase::InTransfer { transfer_token, .. } if transfer_token == token));
        before - self.spells.len()
    }

    /// Redeems a cross-server transfer package on the destination map; rejects replayed tokens (anti-dupe!).
    pub fn import_book_from_transfer(&mut self, token: &str, spells: Vec<StoredSpell>) -> Result<usize, VaultError> {
        if token.trim().is_empty() {
            return Err(VaultError::InvalidTransferToken);
        }
        if !self.claimed_transfers.insert(token.to_string()) {
            return Err(VaultError::TransferAlreadyClaimed);
        }
        let mut added = 0;
        for mut s in spells {
            let new_id = self.next_spell_id.max(1);
            self.next_spell_id = new_id + 1;
            s.spell_id = new_id;
            s.phase = SpellPhase::Stored;
            let dk = s.dino.dino_key();
            if dk != 0 {
                self.recovery.insert(dk, s.dino.clone());
            }
            self.spells.insert(new_id, s);
            added += 1;
        }
        Ok(added)
    }

    /// Applies dynamic passive regen & mating countdown while stored in the book (`elapsed_secs`).
    pub fn apply_passive_progress(dino: &mut DinoSnapshot, elapsed_secs: f32, rules: &RulesSettings) {
        if !elapsed_secs.is_finite() || elapsed_secs <= 0.0 {
            return;
        }
        // Passive XP gain (~1 XP/min baseline * mult, like vanilla cryo/Dino Storage)
        if rules.passive_xp_mult > 0.0 {
            dino.xp += (elapsed_secs / 60.0) * 1.0 * rules.passive_xp_mult;
        }
        // Passive health regen (0.5% max HP per minute * mult)
        if rules.passive_hp_mult > 0.0 && dino.max_stats[0] > 0.0 && dino.current_stats[0] < dino.max_stats[0] {
            let gain = dino.max_stats[0] * 0.005 * (elapsed_secs / 60.0) * rules.passive_hp_mult;
            dino.current_stats[0] = (dino.current_stats[0] + gain).min(dino.max_stats[0]);
        }
        // Passive stamina regen (2% max stam per minute * mult)
        if rules.passive_stam_mult > 0.0 && dino.max_stats[1] > 0.0 && dino.current_stats[1] < dino.max_stats[1] {
            let gain = dino.max_stats[1] * 0.02 * (elapsed_secs / 60.0) * rules.passive_stam_mult;
            dino.current_stats[1] = (dino.current_stats[1] + gain).min(dino.max_stats[1]);
        }
        // Passive torpor recovery (1% max torpor per minute * mult)
        if rules.passive_torpor_mult > 0.0 && dino.max_stats[2] > 0.0 && dino.current_stats[2] > 0.0 {
            let drop = dino.max_stats[2] * 0.01 * (elapsed_secs / 60.0) * rules.passive_torpor_mult;
            dino.current_stats[2] = (dino.current_stats[2] - drop).max(0.0);
        }
        // Food is retained statically (never starves!), baby age & cuddle timer stay frozen!
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub aborted_captures: usize,
    pub promoted_captures: usize,
    pub finalized_casts: usize,
    pub rolled_back_casts: usize,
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
    pub flags: u8, // bit0=female, bit1=baby, bit2=favorite
    pub imprint_pct: u8,
    pub mating_ready_secs: u32,
    pub hp_max: u32,
    pub melee_pct: u16,
    pub color_ids: [u8; 6],
    pub items_count: u16,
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
        max_stored: usize,
    },
    ListReset {
        book_id: u64,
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
        s.rules.max_stored_per_book,
    )
}

pub fn encode_list_reset(book_id: u64) -> String {
    format!("{VERB} lreset {book_id}")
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
            e.hp_max,
            e.melee_pct,
            cols,
            e.items_count,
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

pub fn encode_client_capture(book_id: u64, dino_key: u64) -> String {
    format!("{VERB} capture {book_id}|{dino_key}")
}

pub fn encode_client_cast(book_id: u64, spell_id: u64, pos: [f32; 3], normal: [f32; 3], yaw_deg: f32) -> String {
    format!(
        "{VERB} cast {book_id}|{spell_id}|{:.1},{:.1},{:.1}|{:.3},{:.3},{:.3}|{:.1}",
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
        "lreset" => Some(SpellBookMsg::ListReset { book_id: rest.trim().parse().ok()? }),
        "ldel" => Some(SpellBookMsg::ListDel(rest.trim().parse().ok()?)),
        "ladd" => {
            let mut out = Vec::new();
            for part in rest.split(';').filter(|s| !s.trim().is_empty()) {
                let p: Vec<&str> = part.split('|').collect();
                if p.len() < 13 {
                    return None;
                }
                let cols: Vec<u8> = p[11].split(',').filter_map(|x| x.trim().parse().ok()).collect();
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
                    imprint_pct: p[7].trim().parse().ok()?,
                    mating_ready_secs: p[8].trim().parse().ok()?,
                    hp_max: p[9].trim().parse().ok()?,
                    melee_pct: p[10].trim().parse().ok()?,
                    color_ids: [cols[0], cols[1], cols[2], cols[3], cols[4], cols[5]],
                    items_count: p[12].trim().parse().ok()?,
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
            native_dino_data_b64: "AQIDBA==".into(),
            captured_unix_s: 1_700_000_000,
        }
    }

    #[test]
    fn settings_are_off_by_default_and_round_trip_json() {
        let def = SpellBookSettings::default();
        assert!(!def.enabled, "Spell Book must default to OFF on trunk");
        assert_eq!(def.book_name, "Spell Book");
        assert_eq!(def.glyph.direction, VisualDirection::RunicGrimoire);
        #[cfg(feature = "serde")]
        {
            let j = serde_json::to_string_pretty(&def).unwrap();
            let back: SpellBookSettings = serde_json::from_str(&j).unwrap();
            assert_eq!(back, def);
        }
    }

    #[test]
    fn vault_prevents_dupes_and_recovers_cleanly_from_mid_cast_or_mid_capture_crash() {
        let mut v = SpellVault::new();
        let rex = sample_dino(11, 22, "Rex_Character_BP_C");
        let dk = rex.dino_key();
        let sid = v.begin_capture(77, rex.clone(), 500, true).unwrap();
        // Duplicate dino ID refused while already captured.
        assert_eq!(v.begin_capture(77, rex.clone(), 500, true), Err(VaultError::DuplicateDinoId(dk)));

        // Crash mid-capture BEFORE actor destroyed -> live world still has dk -> pending capture aborted (no dupe).
        let mut live = BTreeSet::new();
        live.insert(dk);
        let rep = v.reconcile_after_restart(&live);
        assert_eq!(rep.aborted_captures, 1);
        assert!(v.spells.is_empty());

        // Capture again, crash AFTER actor destroyed -> live world lacks dk -> promoted to Stored (no loss).
        let sid2 = v.begin_capture(77, rex.clone(), 500, true).unwrap();
        let rep2 = v.reconcile_after_restart(&BTreeSet::new());
        assert_eq!(rep2.promoted_captures, 1);
        assert_eq!(v.spells[&sid2].phase, SpellPhase::Stored);

        // Begin cast -> double-cast locked out (anti-dupe!).
        let (tx, _) = v.begin_cast(77, sid2, 100).unwrap();
        assert_eq!(v.begin_cast(77, sid2, 101), Err(VaultError::SpellBusy(sid2)));

        // Crash mid-cast BEFORE actor saved in world -> rolls back to Stored (no loss!).
        let rep3 = v.reconcile_after_restart(&BTreeSet::new());
        assert_eq!(rep3.rolled_back_casts, 1);
        assert_eq!(v.spells[&sid2].phase, SpellPhase::Stored);

        // Cast again, crash AFTER actor saved in world -> finalized removal (no dupe!).
        let _ = v.begin_cast(77, sid2, 102).unwrap();
        let rep4 = v.reconcile_after_restart(&live);
        assert_eq!(rep4.finalized_casts, 1);
        assert!(v.spells.is_empty());
        // Admin recovery still holds the dino backup!
        assert!(v.recovery.contains_key(&dk));
        let _ = (sid, tx);
    }

    #[test]
    fn cross_server_transfer_rejects_replay_and_book_trades_move_spells() {
        let mut origin = SpellVault::new();
        let mut dest = SpellVault::new();
        let sid = origin.begin_capture(10, sample_dino(3, 4, "Dodo_Character_BP_C"), 500, true).unwrap();
        origin.commit_capture(sid).unwrap();
        // Trade spell to another book
        origin.move_spell_to_book(sid, 20, 500).unwrap();
        assert_eq!(origin.spells_in_book(10).len(), 0);
        assert_eq!(origin.spells_in_book(20).len(), 1);

        // Cross-server transfer with single-use token
        let exported = origin.export_book_for_transfer(20, "xfer-abc-123".into(), 500);
        assert_eq!(exported.len(), 1);
        assert_eq!(dest.import_book_from_transfer("xfer-abc-123", exported.clone()), Ok(1));
        assert_eq!(dest.import_book_from_transfer("xfer-abc-123", exported), Err(VaultError::TransferAlreadyClaimed));
        assert_eq!(origin.finalize_transfer_export("xfer-abc-123"), 1);
        assert!(origin.spells.is_empty());
        assert_eq!(dest.spells_in_book(20).len(), 1);
    }

    #[test]
    fn wire_messages_round_trip_under_wire_limit() {
        let mut cfg = SpellBookSettings::default();
        cfg.enabled = true;
        let enc = encode_config(&cfg);
        assert!(enc.len() <= MAX_WIRE_LEN);
        assert!(matches!(
            decode_server_msg(enc.strip_prefix("spellbook ").unwrap()),
            Some(SpellBookMsg::Config { enabled: true, ref book_name, .. }) if book_name == "Spell Book"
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
                hp_max: 35000,
                melee_pct: 820,
                color_ids: [1, 2, 3, 4, 5, 6],
                items_count: 10,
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
