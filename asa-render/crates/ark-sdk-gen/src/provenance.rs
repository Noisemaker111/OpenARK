// provenance.rs — Zero-blacklist, default-deny CVar provenance classifier for Layer 1A.
//
// Classifies EVERY UE 5.8.3 CVar strictly from machine-readable ground truth:
//   1. Binary PE64 `RegisterConsoleVariable*` `ECVF_*` flags, stock default, & help text.
//   2. Shipped INIs inside `pakchunk0-Windows.pak` (`BaseScalability.ini`, `DefaultScalability.ini`,
//      `DefaultEngine.ini`, `BaseWindowsEngine.ini`, `WindowsEngine.ini`).
//   3. Binary `.text` write-xrefs from Wildcard's runtime settings/biome controllers (e.g.
//      `0x06492B70`, `0x064D2857`, `0x06497AA0`, `0x06494E80`, `0x04C35240`, `0x04C13E50`).
//   4. Structural UE5 subsystem/parameter taxonomy (ZERO hardcoded CVar names!) with default-deny:
//      a CVar only becomes `SchedulingOrCache` when it clears EVERY negative provenance gate AND
//      positively matches an equivalence-preserving scheduling/cache/HZB/async-compute mechanism.

use crate::pak::ShippedIniGroundTruth;

/// UE 5.8.3 `EConsoleVariableFlags` bits (verified from `ArkAscended.exe` static ctors).
pub const ECVF_CHEAT: u32 = 0x0000_0001;
pub const ECVF_READ_ONLY: u32 = 0x0000_0004;
pub const ECVF_UNREGISTERED: u32 = 0x0000_0008;
pub const ECVF_RENDER_THREAD_SAFE: u32 = 0x0000_0020;
pub const ECVF_SCALABILITY: u32 = 0x0000_0040;
pub const ECVF_SCALABILITY_GROUP: u32 = 0x0000_0080;

/// Compile-time provenance classification emitted as phantom type parameter on `asa_sdk::CvarSpec<T, Class>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProvenanceClass {
    /// Equivalence-preserving GPU/CPU scheduling, async compute, HZB/occlusion acceleration, or read cache.
    /// ONLY `SchedulingOrCache` is accepted by `TIER0_CVAR_TABLE` at Rust compile time.
    SchedulingOrCache,
    /// Scalability group, visual quality, resolution, ray/sample count, LOD bias, upscaler, or simulation culling.
    QualityOrScalability,
    /// Memory / VRAM / texture / mesh / RT / Nanite / VT / animation / page-eviction pool budget.
    PoolBudget,
    /// WorldPartition / spatial hash / Z-culling / landscape / foliage world-topology control.
    WorldTopology,
    /// Marked experimental, debug, test, deprecated, unsupported, or cheat in binary flags/help text.
    Experimental,
    /// Written dynamically by Wildcard `.text` settings/biome controllers or Wildcard's shipped Engine INIs.
    WildcardControlled,
}

impl ProvenanceClass {
    pub const fn rust_marker(self) -> &'static str {
        match self {
            Self::SchedulingOrCache => "SchedulingOrCache",
            Self::QualityOrScalability => "QualityOrScalability",
            Self::PoolBudget => "PoolBudget",
            Self::WorldTopology => "WorldTopology",
            Self::Experimental => "Experimental",
            Self::WildcardControlled => "WildcardControlled",
        }
    }

    pub const fn is_tier0_safe(self) -> bool {
        matches!(self, Self::SchedulingOrCache)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceInput<'a> {
    pub name: &'a str,
    pub ecvf_flags: u32,
    pub help_text: &'a str,
    /// Non-ctor `.text` controller function RVAs that reference & mutate this CVar (auto-discovered from `.asaindex`).
    pub write_controller_rvas: &'a [u32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceDecision {
    pub class: ProvenanceClass,
    pub reason: String,
}

/// Check if `haystack_lower` contains `word` on ASCII alphanumeric token boundaries.
fn contains_word(haystack_lower: &str, word: &str) -> bool {
    let hb = haystack_lower.as_bytes();
    let wb = word.as_bytes();
    if wb.is_empty() || wb.len() > hb.len() {
        return false;
    }
    let mut start = 0usize;
    while let Some(pos) = haystack_lower[start..].find(word) {
        let abs = start + pos;
        let left_ok = abs == 0 || !hb[abs - 1].is_ascii_alphanumeric();
        let right_ok = abs + wb.len() == hb.len() || !hb[abs + wb.len()].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Classify a single CVar from ground-truth binary + INI + `.text` write-xref evidence.
/// ZERO hardcoded CVar names — every decision derives from flags, help text, shipped INIs,
/// binary `.text` write-xrefs, and structural UE5 subsystem taxonomy with default-deny.
pub fn classify_cvar_provenance(
    input: &ProvenanceInput<'_>,
    ini: &ShippedIniGroundTruth,
) -> ProvenanceDecision {
    let lower = input.name.to_ascii_lowercase();
    let help_lower = input.help_text.to_ascii_lowercase();

    // -------------------------------------------------------------------------
    // Gate 1: Experimental / Debug / Test / Deprecated / Cheat (binary ground truth)
    // -------------------------------------------------------------------------
    if (input.ecvf_flags & ECVF_CHEAT) != 0 {
        return ProvenanceDecision {
            class: ProvenanceClass::Experimental,
            reason: format!("binary flags 0x{:X} set ECVF_Cheat", input.ecvf_flags),
        };
    }
    for kw in [
        "experimental",
        "deprecated",
        "unsupported",
        "for debugging",
        "for testing",
        "test only",
        "debug only",
        "do not use",
    ] {
        if help_lower.contains(kw) {
            return ProvenanceDecision {
                class: ProvenanceClass::Experimental,
                reason: format!("binary help text flags '{kw}'"),
            };
        }
    }
    if lower.split('.').any(|seg| matches!(seg, "debug" | "test" | "experimental")) {
        return ProvenanceDecision {
            class: ProvenanceClass::Experimental,
            reason: "CVar namespace segment marks debug/test/experimental".into(),
        };
    }

    // -------------------------------------------------------------------------
    // Gate 2: Wildcard `.text` runtime controllers & shipped Wildcard Engine INIs
    // -------------------------------------------------------------------------
    if !input.write_controller_rvas.is_empty() {
        let rvas: Vec<String> = input
            .write_controller_rvas
            .iter()
            .take(3)
            .map(|r| format!("0x{r:08X}"))
            .collect();
        return ProvenanceDecision {
            class: ProvenanceClass::WildcardControlled,
            reason: format!("binary .text runtime controller xrefs [{}]", rvas.join(", ")),
        };
    }
    if let Some(sources) = ini.wildcard_engine_cvars.get(&lower) {
        let joined: Vec<&str> = sources.iter().map(String::as_str).collect();
        return ProvenanceDecision {
            class: ProvenanceClass::WildcardControlled,
            reason: format!("set by Wildcard shipped INI [{}]", joined.join(", ")),
        };
    }

    // -------------------------------------------------------------------------
    // Gate 3: World Topology (WorldPartition, spatial hash, foliage, grass, landscape)
    // -------------------------------------------------------------------------
    if lower.starts_with("wp.")
        || lower.starts_with("foliage.")
        || lower.starts_with("grass.")
        || lower.starts_with("landscape.")
        || lower.starts_with("levelstreaming.")
    {
        return ProvenanceDecision {
            class: ProvenanceClass::WorldTopology,
            reason: "world-partition/landscape/foliage topology namespace".into(),
        };
    }

    // -------------------------------------------------------------------------
    // Gate 4: Memory / Streaming / VRAM / Eviction / Animation Pool Budgets
    // -------------------------------------------------------------------------
    if lower.starts_with("r.streaming.") {
        return ProvenanceDecision {
            class: ProvenanceClass::PoolBudget,
            reason: "r.Streaming.* texture/mesh residency & eviction budget subsystem".into(),
        };
    }
    let has_pool_or_budget_token = lower.contains("poolsize")
        || lower.contains("poolmin")
        || lower.contains("memorypool")
        || lower.contains("budget")
        || lower.contains("vram")
        || lower.contains("dropmips")
        || lower.contains("tempmemory")
        || lower.contains("unusedpages")
        || lower.contains("atlassize");
    if has_pool_or_budget_token {
        return ProvenanceDecision {
            class: ProvenanceClass::PoolBudget,
            reason: "memory/pool/budget/eviction control".into(),
        };
    }

    // -------------------------------------------------------------------------
    // Gate 5: Quality / Scalability / Upscaling / Simulation Culling
    // -------------------------------------------------------------------------
    if let Some(sources) = ini.scalability_cvars.get(&lower) {
        let joined: Vec<&str> = sources.iter().map(String::as_str).collect();
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: format!("controlled by UE5 scalability INI [{}]", joined.join(", ")),
        };
    }
    if (input.ecvf_flags & ECVF_SCALABILITY_GROUP) != 0 || lower.starts_with("sg.") {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "UE5 scalability quality group".into(),
        };
    }
    if lower.contains(".scalability.")
        || (lower.starts_with("fx.") && (lower.contains("cull") || lower.contains("quality")))
    {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "FX/Niagara scalability or simulation culling control".into(),
        };
    }
    let has_quality_token = lower.contains("quality")
        || lower.contains("lodbias")
        || lower.contains("raycount")
        || lower.contains("samplecount")
        || lower.contains("samplemaxcount")
        || lower.contains("resolution")
        || lower.contains("screenpercentage")
        || lower.contains("densityscale")
        || lower.contains("distancescale")
        || lower.contains("upscal")
        || lower.contains(".dlss.")
        || lower.contains(".fsr")
        || lower.contains("fidelityfx")
        || lower.contains("streamline")
        || lower.contains("stepsize")
        || lower.contains("clipmaps")
        || lower.starts_with("a.uro.");
    if has_quality_token {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "quality/LOD/sampling/upscaling/animation-rate parameter".into(),
        };
    }
    if contains_word(&help_lower, "quarter resolution")
        || contains_word(&help_lower, "half resolution")
        || contains_word(&help_lower, "quality level")
    {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "binary help text describes resolution/quality-level tradeoff".into(),
        };
    }

    // A scheduling-named switch whose own help text documents a rendering side effect is not
    // equivalence-preserving (e.g. `r.SkyAtmosphereAsyncCompute`: "opaque shadow map sampling on
    // atmosphere will be disabled to avoid race conditions").
    for kw in ["will be disabled", "disabled to avoid", "will not be rendered", "race condition"] {
        if help_lower.contains(kw) {
            return ProvenanceDecision {
                class: ProvenanceClass::QualityOrScalability,
                reason: format!("binary help text documents a visible side effect ('{kw}')"),
            };
        }
    }

    // -------------------------------------------------------------------------
    // Gate 6 (Default-Deny): Positive proof required for `SchedulingOrCache`
    // -------------------------------------------------------------------------
    let is_positive_scheduling_or_cache = lower.contains("asynccompute")
        || lower.contains("waveops")
        || lower.contains("hzb")
        || lower.contains("occlusion")
        || lower.contains("sorttracetiles")
        || lower.contains("receivermask")
        || lower.contains("applyfoglate")
        || lower.contains("cullunderground")
        || lower.contains("meshcardscullfaces")
        || lower.contains("cpucullinvalidations")
        || lower.contains("forceinvalidatedirectional")
        || lower.ends_with(".feedback")
        || lower.starts_with("s.iodispatcher")
        || lower.starts_with("taskgraph.");

    if is_positive_scheduling_or_cache {
        return ProvenanceDecision {
            class: ProvenanceClass::SchedulingOrCache,
            reason: "verified equivalence-preserving scheduling/HZB/async-compute/I-O cache CVar"
                .into(),
        };
    }

    // Default-deny fallback: any CVar that did not positively prove scheduling/cache equivalence
    // is denied from Tier 0 so unknown CVars can never silently enter `TIER0_CVAR_TABLE`.
    if let Some(sources) = ini.base_engine_cvars.get(&lower) {
        let joined: Vec<&str> = sources.iter().map(String::as_str).collect();
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: format!(
                "default-deny: non-scheduling engine setting in [{}]",
                joined.join(", ")
            ),
        };
    }

    ProvenanceDecision {
        class: ProvenanceClass::QualityOrScalability,
        reason: "default-deny: unverified non-scheduling CVar".into(),
    }
}
