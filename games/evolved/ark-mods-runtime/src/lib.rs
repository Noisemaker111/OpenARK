//! Native Rust ASE (UE 4.5) dedicated server mod, config, PrimalGameData overlay, and
//! `.arkprofile` / `.arktribe` / cluster-transfer runtime (Module 11 of the 1:1 native server).
//!
//! Architecture:
//! - [`vfs`]: Case-insensitive UE4/ARK virtual filesystem (`/Game/...`, `/Game/Mods/...`) across
//!   base `Content` plus ordered `-ActiveMods` overlays, with binary codecs for `<id>.mod`,
//!   `mod.info`, and `modmeta.info`.
//! - [`ini`]: Full UE4/ARK INI parser preserving repeated keys and UE4 array-mutation prefixes
//!   (`+`, `-`, `.`, `!`), typed config models for `GameUserSettings.ini`, `Game.ini`, and
//!   `Engine.ini`, plus an O(1) `OverrideEngramEntries` / `OverrideNamedEngramEntries` resolver
//!   matching exact stock `UPrimalEngramEntry` / `AShooterGameState` semantics.
//! - [`pgd`]: `UPrimalGameData` overlay and remap engine decoding cooked `.uasset` exports via
//!   `ark-package` and stacking mod additions (`Remap_Items`, `Remap_NPC`, `Remap_Engrams`,
//!   `Remap_SupplyCrates`, `Remap_ResourceComponents`, `Remap_NPCSpawnEntries`,
//!   `AdditionalEngramBlueprintClasses`, `RemoveEngramBlueprintClasses`,
//!   `AdditionalStructuresToPlace`, `AdditionalStructureEngrams`, `AdditionalDefaultBuffs`,
//!   `ServerExtraWorldSingletonActorClasses`, `MasterItemList`, `AdditionalDinoEntries`) in
//!   `-ActiveMods` order into O(1) lookup tables.
//! - [`profiles`]: Binary `.arkprofile`, `.arktribe`, and ARK obelisk cluster-transfer codec built
//!   on `ue-archive` with typed accessors, safe in-place mutation, and byte-identical round-trip
//!   serialization.

pub mod ini;
pub mod pgd;
pub mod profiles;
pub mod vfs;

/// Unified runtime context combining mounted VFS, parsed INI configs, and stacked PrimalGameData.
#[derive(Clone, Debug, Default)]
pub struct ModRuntime {
    pub vfs: vfs::VirtualFs,
    pub config: ini::ServerConfig,
    pub pgd: pgd::PrimalGameDataStack,
}

impl ModRuntime {
    pub fn new(vfs: vfs::VirtualFs, config: ini::ServerConfig, pgd: pgd::PrimalGameDataStack) -> Self {
        Self { vfs, config, pgd }
    }

    /// Builds an O(1) engram override index combining `Game.ini` overrides with the stacked
    /// `PrimalGameData` engram list and removals.
    pub fn build_engram_index(&self) -> ini::EngramOverrideIndex {
        let entries: Vec<&str> = self
            .pgd
            .engram_blueprint_entries()
            .iter()
            .map(|c| c.short_name.as_str())
            .collect();
        let removed: Vec<&str> = self
            .pgd
            .removed_engram_classes()
            .iter()
            .map(|c| c.short_name.as_str())
            .collect();
        ini::EngramOverrideIndex::build(
            &entries,
            &removed,
            &self.config.game.override_engram_entries,
            &self.config.game.engram_entry_auto_unlocks,
            self.config.game.only_allow_specified_engrams,
        )
    }

    /// Resolves an NPC class through both stacked PGD `Remap_NPC` and `Game.ini` `NPCReplacements`.
    /// Returns `Ok(None)` when `NPCReplacements` disables the spawn (`ToClassName=""`).
    pub fn resolve_npc_class(&self, class_name: &str) -> Option<String> {
        let after_pgd = self.pgd.resolve_npc(class_name);
        self.config.game.resolve_npc_replacement(&after_pgd)
    }

    /// Resolves an item class through stacked PGD `Remap_Items` in O(1).
    pub fn resolve_item_class(&self, class_name: &str) -> String {
        self.pgd.resolve_item(class_name)
    }

    /// Estimated heap memory footprint across VFS, config, and PGD tables.
    pub fn estimated_heap_bytes(&self) -> usize {
        self.vfs.estimated_heap_bytes()
            + self.config.estimated_heap_bytes()
            + self.pgd.estimated_heap_bytes()
    }
}
