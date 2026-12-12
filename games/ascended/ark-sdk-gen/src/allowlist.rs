// allowlist.rs — Per-field allowlists for tracked SDK regeneration.
//
// Default mode for `ark-sdk-gen` (no flags): emit ONLY the classes, fields, and
// UFunctions listed here. Everything else is omitted from the tracked crates
// (`asa-sdk`, `asa-client-sdk`), which drops ~276k generated lines to ~2.4k
// with zero broken references. `--full` / `--all-classes` / `--preset` /
// `--classes` switch back to the legacy full-field emission on demand.
//
// Inventory basis (2026-12-11): `git grep` for `asa_sdk::` /
// `asa_client_sdk::` plus every `Class::CONST` / `Class::method` use of the
// imported classes across `asa-render/**`, `games/ascended/asatool`, and both
// SDK crates' own `lib.rs` tests. `asa-client-sdk` has no in-repo consumers
// at all (its `lib.rs` test uses only `r.HZBOcclusion`, identity constants,
// and the hand-written `render_structs`), so its allowlist emits no classes
// or UFunctions and only that one CVar: regenerate with `--preset renderer`
// plus `--full`-style CVar resolution if client classes are ever needed.
// `asa-sdk` keeps its full CVar tables: `hooks.rs` and the SDK tests verify
// every entry of `cvars::client::ALL` bit-for-bit.

/// Per-class field/UFunction allowlist: class name -> allowed reflected names.
/// `"*"` as the sole entry means every field (or UFunction) of that class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowlist {
    pub classes: &'static [(&'static str, &'static [&'static str])],
    pub ufuncs: &'static [(&'static str, &'static [&'static str])],
    /// `None` keeps every resolved CVar; `Some(names)` keeps only those names
    /// (case-insensitive) in both the client and server CVar tables.
    pub cvars: Option<&'static [&'static str]>,
}

impl Default for Allowlist {
    fn default() -> Self {
        Self {
            classes: &[],
            ufuncs: &[],
            cvars: None,
        }
    }
}

impl Allowlist {
    /// Allowlist for a generation target (`"server"` or `"client"`).
    pub fn for_target(target_name: &str) -> &'static Allowlist {
        match target_name {
            "client" => &DEFAULT_CLIENT_ALLOWLIST,
            _ => &DEFAULT_SERVER_ALLOWLIST,
        }
    }

    /// Allowed field names for `class`, or `None` when the class is omitted.
    pub fn fields_for(&self, class: &str) -> Option<&'static [&'static str]> {
        self.classes
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(class))
            .map(|(_, fields)| *fields)
    }

    /// Whether `field` of `class` may be emitted (`"*"` allows all fields).
    pub fn allows_field(&self, class: &str, field: &str) -> bool {
        match self.fields_for(class) {
            Some(fields) => fields.iter().any(|f| *f == "*" || f.eq_ignore_ascii_case(field)),
            None => false,
        }
    }

    /// Allowed UFunction names for `class`, or `None` when none are emitted.
    pub fn ufuncs_for(&self, class: &str) -> Option<&'static [&'static str]> {
        self.ufuncs
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(class))
            .map(|(_, funcs)| *funcs)
    }

    /// Whether UFunction `func` of `class` may be emitted (`"*"` allows all).
    pub fn allows_ufunc(&self, class: &str, func: &str) -> bool {
        match self.ufuncs_for(class) {
            Some(funcs) => funcs.iter().any(|f| *f == "*" || f.eq_ignore_ascii_case(func)),
            None => false,
        }
    }

    /// Class names to emit, in allowlist order.
    pub fn class_names(&self) -> Vec<String> {
        self.classes.iter().map(|(name, _)| (*name).to_owned()).collect()
    }

    /// Whether CVar `name` may be emitted (`None` filter keeps every CVar).
    pub fn allows_cvar(&self, name: &str) -> bool {
        match self.cvars {
            None => true,
            Some(names) => names.iter().any(|n| n.eq_ignore_ascii_case(name)),
        }
    }
}

/// Server (`asa-sdk`) allowlist: every field/UFunction referenced by
/// `asa-payload`, `asatool`, `asa-sdk`'s own tests, and `hooks.rs` CVars.
pub const DEFAULT_SERVER_ALLOWLIST: Allowlist = Allowlist {
    classes: &[
        (
            "NPCZoneManager",
            &[
                "bDirectlyLinkDinoCount",
                "bEnabled",
                "bForcePreventHibernation",
                "bIsCaveManager",
                "bIsPatrolManager",
                "bNPCPreventSaving",
                "bUsesManualSpawning",
                "DefaultZoneSpawnVolumeFloors",
                "DefaultZoneSpawnVolumeFloorTags",
                "DirectLinkedDinos",
                "DirectLinkDinoCount",
                "LinkedZoneSpawnVolumeEntries",
                "LinkedZoneVolumes",
                "NPCSpawnLimits",
                "NumNPCSpawned",
                "NumSpawnFailures",
                "OnlyAllowSpawningOnActorTags",
                "UseDesiredNumberOfNPC",
            ],
        ),
        (
            "PrimalDinoCharacter",
            &[
                "bHibernateChange",
                "bIncrementedZoneManagerDirectLink",
                "bIsBaby",
                "bIsDead",
                "bIsFemale",
                "bIsMapActor",
                "bIsOceanManagerDino",
                "bIsParentWildDino",
                "bPreventHibernation",
                "bStasised",
                "DirectLinkNPCZoneManager",
                "GeneTraits",
                "LastEnterStasisTime",
                "LastExitStasisTime",
                "MyInventoryComponent",
                "TargetingTeam",
            ],
        ),
        (
            "ShooterGameMode",
            &[
                "HibernationManager",
                "NPCActiveCount",
                "NPCActiveCountTamed",
                "NPCCount",
            ],
        ),
        (
            "ShooterGameUserSettings",
            &["EnableDLSS", "SuperResolutionQualityLevel"],
        ),
        (
            "WorldSettings",
            &[
                "bPlaceCellsOnlyAlongCameraTracks",
                "bPrecomputeVisibility",
                "MaxUndilatedFrameTime",
            ],
        ),
        ("PrimitiveComponent", &["RelativeLocation"]),
        ("ShooterCharacter", &["RootComponent"]),
        ("ShooterPlayerController", &["Pawn"]),
        (
            "WorldPartition",
            &["bEnableStreaming", "DataLayerManager", "RuntimeHash"],
        ),
    ],
    // Only the two UFunctions referenced by `asa-sdk`'s own unit tests.
    ufuncs: &[
        ("PrimalDinoCharacter", &["AbortCurrentMoveTo"]),
        ("ShooterGameUserSettings", &["SetEnableDLSS"]),
    ],
    cvars: None,
};

/// Client (`asa-client-sdk`) allowlist: no in-repo consumers reference any
/// reflected class, UFunction, or CVar beyond the one named here (see module
/// doc), so emit none of the former and only that CVar. Identity constants
/// (`*_EXE_TIMESTAMP` / `*_EXE_SIZE`) are unaffected.
pub const DEFAULT_CLIENT_ALLOWLIST: Allowlist = Allowlist {
    classes: &[],
    ufuncs: &[],
    cvars: Some(&["r.HZBOcclusion"]),
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_matching_is_case_insensitive_and_supports_wildcard() {
        let a = Allowlist {
            classes: &[("WorldSettings", &["bPrecomputeVisibility"]), ("Small", &["*"])],
            ufuncs: &[("WorldSettings", &["Tick"])],
            cvars: Some(&["r.HZBOcclusion"]),
        };
        assert!(a.allows_field("worldsettings", "BPrecomputeVisibility"));
        assert!(!a.allows_field("WorldSettings", "bOther"));
        assert!(!a.allows_field("Unlisted", "bPrecomputeVisibility"));
        assert!(a.allows_field("Small", "AnythingAtAll"));
        assert!(a.allows_ufunc("WorldSettings", "tick"));
        assert!(!a.allows_ufunc("WorldSettings", "Other"));
        assert!(!a.allows_ufunc("Unlisted", "Tick"));
        assert!(a.allows_cvar("R.HZBOCCLUSION"));
        assert!(!a.allows_cvar("r.Streaming.PoolSize"));
        assert!(Allowlist::default().allows_cvar("r.Streaming.PoolSize"));
    }

    #[test]
    fn default_allowlists_cover_every_referenced_server_symbol() {
        let server = Allowlist::for_target("server");
        // Referenced by asa-payload / asatool / asa-sdk tests (spot-lock the class set).
        for class in [
            "NPCZoneManager",
            "PrimalDinoCharacter",
            "ShooterGameMode",
            "ShooterGameUserSettings",
            "WorldSettings",
            "PrimitiveComponent",
            "ShooterCharacter",
            "ShooterPlayerController",
            "WorldPartition",
        ] {
            assert!(server.fields_for(class).is_some(), "missing class {class}");
        }
        assert!(server.allows_field("PrimalDinoCharacter", "TargetingTeam"));
        assert!(server.allows_field("NPCZoneManager", "bEnabled"));
        assert!(server.allows_ufunc("PrimalDinoCharacter", "AbortCurrentMoveTo"));
        assert!(server.allows_ufunc("ShooterGameUserSettings", "SetEnableDLSS"));
        assert!(!server.allows_field("PrimalDinoCharacter", "WildRandomScale"));

        let client = Allowlist::for_target("client");
        assert!(client.classes.is_empty());
        assert!(client.ufuncs.is_empty());
        assert_eq!(client.cvars, Some(&["r.HZBOcclusion"][..]));
        assert!(server.allows_cvar("r.Streaming.PoolSize"));
    }
}
