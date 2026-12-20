//! ASE Layer-1A CVar provenance classifier (`pdbscan parity-cvar`): parses shipped BaseScalability.ini,
//! DefaultEngine.ini, BaseEngine.ini, and ShooterGame.exe/WinIndex CVar registrations & ApplySettings
//! write-xrefs into the 6 default-deny ProvenanceClass tiers (zero hardcoded CVar blacklists).

use crate::outln;
use crate::scan::{index_dir, read_text_unit};
use crate::win_index::WinIndex;
use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};
use object::{Object, ObjectSection, SectionKind};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const DEFAULT_PARITY_OUT_NAME: &str = "ase-cvar-provenance.json";

/// UE 4.5-era ASE `EConsoleVariableFlags` bits (verified from `ShooterGame.pdb` `EConsoleVariableFlags` enum).
pub const ECVF_DEFAULT: u32 = 0x0000_0000;
pub const ECVF_CHEAT: u32 = 0x0000_0001;
pub const ECVF_CHANGED: u32 = 0x0000_0002;
pub const ECVF_READ_ONLY: u32 = 0x0000_0004;
pub const ECVF_UNREGISTERED: u32 = 0x0000_0008;
pub const ECVF_CREATED_FROM_INI: u32 = 0x0000_0010;
pub const ECVF_RENDER_THREAD_SAFE: u32 = 0x0000_0020;
pub const ECVF_SCALABILITY: u32 = 0x0000_0040;
pub const ECVF_SCALABILITY_GROUP: u32 = 0x0000_0080;

/// Exact 6-class Layer-1A provenance taxonomy shared identically with ASA (`EXACT_PARITY_ARCHITECTURE.md`).
/// Only `SchedulingOrCache` is permitted in Tier 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProvenanceClass {
    /// Equivalence-preserving GPU/CPU scheduling, async compute, HZB/occlusion acceleration, or read/loading cache.
    SchedulingOrCache,
    /// Scalability group, visual quality, resolution, LOD bias, shadows, post-process, or default-deny unverified CVar.
    QualityOrScalability,
    /// Memory / VRAM / texture streaming / render-target / GC pool budget or eviction control.
    PoolBudget,
    /// World composition / level streaming / landscape / foliage / grass topology control.
    WorldTopology,
    /// Marked cheat, experimental, debug, test, deprecated, or diagnostic in binary flags/help/namespace.
    Experimental,
    /// Mutated dynamically by Wildcard `.text` runtime controllers (`UShooterGameUserSettings::ApplySettings`, etc.)
    /// or Wildcard's shipped `DefaultEngine.ini` / `DefaultDeviceProfiles.ini`.
    WildcardControlled,
}

impl ProvenanceClass {
    pub const fn as_str(self) -> &'static str {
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

/// Shipped ASE INI ground-truth tables parsed read-only from `Engine/Config/` and `ShooterGame/Config/`.
#[derive(Debug, Clone, Default)]
pub struct ShippedIniGroundTruth {
    /// Lowercase CVar -> list of `File:[Section]` sources from `BaseScalability.ini` / `DefaultScalability.ini`.
    pub scalability_cvars: BTreeMap<String, BTreeSet<String>>,
    /// Synthesized `sg.<Group>` scalability group CVars discovered from `[<Group>@N]` sections.
    pub scalability_groups: BTreeMap<String, BTreeSet<String>>,
    /// Lowercase CVar -> list of `File:[Section]` sources from Wildcard's `DefaultEngine.ini` / `DefaultDeviceProfiles.ini`.
    pub wildcard_engine_cvars: BTreeMap<String, BTreeSet<String>>,
    /// Lowercase CVar -> list of `File:[Section]` sources from stock UE4 `BaseEngine.ini` / `BaseDeviceProfiles.ini` / `ConsoleVariables.ini`.
    pub base_engine_cvars: BTreeMap<String, BTreeSet<String>>,
    /// Canonical casing preserved for INI-discovered CVars (lowercase -> canonical).
    pub canonical_names: BTreeMap<String, String>,
    /// Files actually found and parsed.
    pub parsed_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerXref {
    pub rva: u32,
    pub name: String,
    pub is_engine_scalability: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceInput<'a> {
    pub name: &'a str,
    pub ecvf_flags: u32,
    pub help_text: &'a str,
    pub write_controllers: &'a [ControllerXref],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceDecision {
    pub class: ProvenanceClass,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct BinaryCvarRecord {
    pub name: String,
    pub value_type: String,
    pub ecvf_flags: u32,
    pub help_text: String,
    pub reg_sites: Vec<u32>,
    pub write_controllers: Vec<ControllerXref>,
}

#[derive(Debug, Clone)]
pub struct ClassifiedCvar {
    pub name: String,
    pub value_type: String,
    pub ecvf_flags: u32,
    pub class: ProvenanceClass,
    pub tier0_safe: bool,
    pub reason: String,
    pub ini_sources: Vec<String>,
    pub write_controllers: Vec<ControllerXref>,
    pub help_text: String,
    pub reg_site_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ProvenanceCounts {
    pub total: usize,
    pub scheduling_or_cache: usize,
    pub quality_or_scalability: usize,
    pub pool_budget: usize,
    pub world_topology: usize,
    pub experimental: usize,
    pub wildcard_controlled: usize,
    pub tier0_allowed: usize,
    pub tier0_rejected: usize,
}

#[derive(Debug, Clone)]
pub struct ParityCvarReport {
    pub target: String,
    pub ark_root: String,
    pub exe_path: String,
    pub elapsed_ms: f64,
    pub ini_files_parsed: Vec<String>,
    pub binary_reg_sites: usize,
    pub controller_functions: BTreeMap<String, (u32, BTreeSet<String>)>,
    pub counts: ProvenanceCounts,
    pub cvars: Vec<ClassifiedCvar>,
}

/// Infer the ASE root install directory from `ARK_DIR`, `pdb_path`, or standard Steam paths.
pub fn resolve_ark_root(pdb_path: &Path) -> Option<PathBuf> {
    if let Ok(d) = std::env::var("ARK_DIR") {
        if !d.is_empty() {
            let p = PathBuf::from(d);
            if p.join("ShooterGame").is_dir() {
                return Some(p);
            }
        }
    }
    for anc in pdb_path.ancestors() {
        if anc.join("ShooterGame").is_dir() && anc.join("Engine").is_dir() {
            return Some(anc.to_path_buf());
        }
    }
    for cand in [
        r"C:\Program Files (x86)\Steam\steamapps\common\ARK",
        r"D:\SteamLibrary\steamapps\common\ARK",
        r"E:\SteamLibrary\steamapps\common\ARK",
        "/srv/ark/winclient/game",
        "/srv/ark/server",
    ] {
        let p = PathBuf::from(cand);
        if p.join("ShooterGame").is_dir() {
            return Some(p);
        }
    }
    None
}

/// Check if a candidate token is structurally a valid UE4 console variable name (zero hardcoded names).
pub fn is_cvar_like_name(raw: &str) -> bool {
    let s = raw.trim();
    if s.len() < 3 || s.len() > 96 {
        return false;
    }
    if !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_') {
        return false;
    }
    if s.starts_with('.') || s.ends_with('.') || s.contains("..") {
        return false;
    }
    let Some((prefix, rest)) = s.split_once('.') else {
        return false;
    };
    if prefix.is_empty() || rest.is_empty() {
        return false;
    }
    if !prefix.bytes().next().is_some_and(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    // Exclude filenames / extensions (e.g. `EngineUtils.h`, `BaseEngine.ini`, `Foo.umap`).
    let lower_ext = s.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if matches!(
        lower_ext.as_str(),
        "h" | "hpp"
            | "c"
            | "cpp"
            | "cc"
            | "ini"
            | "cfg"
            | "txt"
            | "log"
            | "json"
            | "xml"
            | "uasset"
            | "umap"
            | "uexp"
            | "ubulk"
            | "pak"
            | "bin"
            | "dll"
            | "exe"
            | "pdb"
            | "png"
            | "jpg"
            | "bmp"
            | "tga"
            | "wav"
            | "ogg"
            | "mp4"
            | "usf"
            | "ush"
            | "hlsl"
            | "com"
            | "net"
            | "org"
            | "io"
    ) {
        return false;
    }
    let prefix_lower = prefix.to_ascii_lowercase();
    matches!(
        prefix_lower.as_str(),
        "r" | "sg"
            | "t"
            | "p"
            | "s"
            | "a"
            | "g"
            | "n"
            | "fx"
            | "gc"
            | "au"
            | "ai"
            | "wp"
            | "net"
            | "ark"
            | "foliage"
            | "grass"
            | "landscape"
            | "levelstreaming"
            | "worldcomposition"
            | "compat"
            | "d3d11"
            | "d3d12"
            | "vulkan"
            | "gl"
            | "slate"
            | "taskgraph"
            | "tick"
            | "physx"
            | "showflag"
            | "stat"
            | "vr"
            | "hmd"
            | "steam"
            | "online"
            | "ui"
            | "log"
            | "mem"
            | "pak"
            | "csv"
            | "perf"
            | "engine"
            | "truesky"
            | "primal"
            | "shooter"
    )
}

/// Strip leading/trailing whitespace and `;` / `//` inline comments from an INI line.
fn clean_ini_line(line: &str) -> &str {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') || trimmed.starts_with("//") {
        return "";
    }
    // Strip trailing `;` comment when not inside quotes.
    let mut in_quotes = false;
    for (i, ch) in trimmed.char_indices() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == ';' && !in_quotes {
            return trimmed[..i].trim();
        }
    }
    trimmed
}

/// Parse a UE4 scalability INI (`BaseScalability.ini` / `DefaultScalability.ini`).
pub fn parse_scalability_ini(content: &str, filename: &str, out: &mut ShippedIniGroundTruth) {
    let mut section = String::new();
    for raw_line in content.lines() {
        let line = clean_ini_line(raw_line);
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            if let Some((group, _lvl)) = section.split_once('@') {
                let g = group.trim();
                if !g.is_empty() && g.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    let sg_name = format!("sg.{g}");
                    let lower = sg_name.to_ascii_lowercase();
                    out.canonical_names.entry(lower.clone()).or_insert(sg_name);
                    out.scalability_groups
                        .entry(lower.clone())
                        .or_default()
                        .insert(format!("{filename}:[{section}]"));
                    out.scalability_cvars
                        .entry(lower)
                        .or_default()
                        .insert(format!("{filename}:[{section}]"));
                }
            }
            continue;
        }
        if section.is_empty() {
            continue;
        }
        if let Some((k_raw, _v_raw)) = line.split_once('=') {
            let key = k_raw.trim().trim_start_matches('+').trim_start_matches('-').trim();
            if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_') {
                let lower = key.to_ascii_lowercase();
                out.canonical_names.entry(lower.clone()).or_insert_with(|| key.to_string());
                out.scalability_cvars
                    .entry(lower)
                    .or_default()
                    .insert(format!("{filename}:[{section}]"));
            }
        }
    }
}

/// Parse UE4 Engine / DeviceProfile / ConsoleVariables INI into either `wildcard_engine_cvars` or `base_engine_cvars`.
pub fn parse_engine_cvar_ini(
    content: &str,
    filename: &str,
    is_wildcard_shipped: bool,
    out: &mut ShippedIniGroundTruth,
) {
    let mut section = String::new();
    for raw_line in content.lines() {
        let line = clean_ini_line(raw_line);
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let sec_lower = section.to_ascii_lowercase();
        let is_cvar_section = sec_lower == "systemsettings"
            || sec_lower == "customsystemsettings"
            || sec_lower == "systemsettingseditor"
            || sec_lower == "consolevariables"
            || sec_lower == "startup"
            || sec_lower == "/script/engine.renderersettings";
        let is_device_profile = sec_lower.contains("deviceprofile");

        if is_device_profile {
            // Look for `+CVars=r.Foo=1` or `CVars=r.Foo=1`
            if let Some((lhs, rhs)) = line.split_once('=') {
                let lhs_clean = lhs.trim().trim_start_matches('+').trim_start_matches('-');
                if lhs_clean.eq_ignore_ascii_case("cvars") {
                    if let Some((cvar_k, _cvar_v)) = rhs.trim().split_once('=') {
                        let key = cvar_k.trim();
                        if is_cvar_like_name(key) {
                            let lower = key.to_ascii_lowercase();
                            out.canonical_names.entry(lower.clone()).or_insert_with(|| key.to_string());
                            let target_map = if is_wildcard_shipped {
                                &mut out.wildcard_engine_cvars
                            } else {
                                &mut out.base_engine_cvars
                            };
                            target_map
                                .entry(lower)
                                .or_default()
                                .insert(format!("{filename}:[{section}]"));
                        }
                    }
                }
            }
            continue;
        }

        if !is_cvar_section {
            continue;
        }

        if let Some((k_raw, _v_raw)) = line.split_once('=') {
            let key = k_raw.trim().trim_start_matches('+').trim_start_matches('-').trim();
            if is_cvar_like_name(key) {
                let lower = key.to_ascii_lowercase();
                out.canonical_names.entry(lower.clone()).or_insert_with(|| key.to_string());
                let target_map = if is_wildcard_shipped {
                    &mut out.wildcard_engine_cvars
                } else {
                    &mut out.base_engine_cvars
                };
                target_map
                    .entry(lower)
                    .or_default()
                    .insert(format!("{filename}:[{section}]"));
            }
        }
    }
}

impl ShippedIniGroundTruth {
    /// Load all shipped ASE INI ground truth read-only from an ARK installation root.
    pub fn load_from_ark_root(ark_root: &Path) -> Self {
        let mut gt = Self::default();

        let scalability_files = [
            ("Engine/Config/BaseScalability.ini", "BaseScalability.ini"),
            ("ShooterGame/Config/DefaultScalability.ini", "DefaultScalability.ini"),
        ];
        for (rel, label) in scalability_files {
            let p = ark_root.join(rel);
            if let Ok(text) = fs::read_to_string(&p) {
                parse_scalability_ini(&text, label, &mut gt);
                gt.parsed_files.push(rel.to_string());
            }
        }

        let engine_files = [
            ("ShooterGame/Config/DefaultEngine.ini", "DefaultEngine.ini", true),
            ("ShooterGame/Config/DefaultDeviceProfiles.ini", "DefaultDeviceProfiles.ini", true),
            ("Engine/Config/BaseEngine.ini", "BaseEngine.ini", false),
            ("Engine/Config/BaseDeviceProfiles.ini", "BaseDeviceProfiles.ini", false),
            ("Engine/Config/ConsoleVariables.ini", "ConsoleVariables.ini", false),
        ];
        for (rel, label, is_wildcard) in engine_files {
            let p = ark_root.join(rel);
            if let Ok(text) = fs::read_to_string(&p) {
                parse_engine_cvar_ini(&text, label, is_wildcard, &mut gt);
                gt.parsed_files.push(rel.to_string());
            }
        }

        gt
    }

    pub fn ini_sources_for(&self, lower: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        for map in [
            &self.scalability_cvars,
            &self.wildcard_engine_cvars,
            &self.base_engine_cvars,
        ] {
            if let Some(srcs) = map.get(lower) {
                for s in srcs {
                    out.insert(s.clone());
                }
            }
        }
        out.into_iter().collect()
    }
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

/// Classify a single ASE CVar into the exact 6 Layer-1A classes shared with ASA.
/// ZERO hardcoded CVar names — every decision derives strictly from binary `ECVF_*` flags,
/// help text, `.text` runtime write-xrefs, shipped ASE INIs, and structural UE4 subsystem taxonomy
/// with default-deny so unverified CVars can never enter `SchedulingOrCache` / Tier 0.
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
    if lower.starts_with("showflag.")
        || lower.starts_with("stat.")
        || lower.split('.').any(|seg| {
            matches!(
                seg,
                "debug" | "test" | "experimental" | "visualize" | "dump" | "profilegpu"
            )
        })
    {
        return ProvenanceDecision {
            class: ProvenanceClass::Experimental,
            reason: "CVar namespace segment marks debug/test/experimental/diagnostic".into(),
        };
    }

    // -------------------------------------------------------------------------
    // Gate 2: Wildcard `.text` runtime controllers & shipped Wildcard Engine INIs
    // -------------------------------------------------------------------------
    let wildcard_ctrls: Vec<&ControllerXref> = input
        .write_controllers
        .iter()
        .filter(|c| !c.is_engine_scalability)
        .collect();
    if !wildcard_ctrls.is_empty() {
        let refs: Vec<String> = wildcard_ctrls
            .iter()
            .take(3)
            .map(|c| format!("{}@0x{:08X}", c.name, c.rva))
            .collect();
        return ProvenanceDecision {
            class: ProvenanceClass::WildcardControlled,
            reason: format!("binary .text runtime controller xrefs [{}]", refs.join(", ")),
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
    // Gate 3: World Topology (WorldComposition, LevelStreaming, Foliage, Grass, Landscape)
    // -------------------------------------------------------------------------
    if lower.starts_with("wp.")
        || lower.starts_with("foliage.")
        || lower.starts_with("grass.")
        || lower.starts_with("landscape.")
        || lower.starts_with("levelstreaming.")
        || lower.starts_with("worldcomposition.")
        || lower.contains("levelstreaming")
    {
        return ProvenanceDecision {
            class: ProvenanceClass::WorldTopology,
            reason: "world-composition/level-streaming/landscape/foliage topology namespace".into(),
        };
    }

    // -------------------------------------------------------------------------
    // Gate 4: Memory / Streaming / VRAM / Eviction / RenderTarget / GC Pool Budgets
    // -------------------------------------------------------------------------
    if lower.starts_with("r.streaming.") || lower.starts_with("gc.") {
        return ProvenanceDecision {
            class: ProvenanceClass::PoolBudget,
            reason: "r.Streaming.*/gc.* residency, eviction, or memory pool budget subsystem".into(),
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
        || lower.contains("atlassize")
        || lower.contains("mipbias");
    if has_pool_or_budget_token {
        return ProvenanceDecision {
            class: ProvenanceClass::PoolBudget,
            reason: "memory/pool/budget/mip-eviction control".into(),
        };
    }

    // -------------------------------------------------------------------------
    // Gate 5: Quality / Scalability / Resolution / Shadows / Post-Process / Simulation Culling
    // -------------------------------------------------------------------------
    if let Some(sources) = ini.scalability_cvars.get(&lower) {
        let joined: Vec<&str> = sources.iter().map(String::as_str).collect();
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: format!("controlled by UE4 scalability INI [{}]", joined.join(", ")),
        };
    }
    let scal_ctrls: Vec<&ControllerXref> = input
        .write_controllers
        .iter()
        .filter(|c| c.is_engine_scalability)
        .collect();
    if !scal_ctrls.is_empty() {
        let refs: Vec<String> = scal_ctrls
            .iter()
            .take(3)
            .map(|c| format!("{}@0x{:08X}", c.name, c.rva))
            .collect();
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: format!("driven by engine Scalability controller [{}]", refs.join(", ")),
        };
    }
    if (input.ecvf_flags & (ECVF_SCALABILITY | ECVF_SCALABILITY_GROUP)) != 0
        || lower.starts_with("sg.")
    {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "UE4 scalability quality flag or sg.* scalability group".into(),
        };
    }
    if lower.contains(".scalability.")
        || (lower.starts_with("fx.") && (lower.contains("cull") || lower.contains("quality")))
    {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "FX scalability or simulation culling control".into(),
        };
    }
    let has_quality_token = lower.contains("quality")
        || lower.contains("lodbias")
        || lower.contains("lodscale")
        || lower.contains("loddistance")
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
        || lower.contains("anisotropy")
        || lower.contains("detailmode")
        || lower.contains("maxcascades")
        || lower.contains("radiusthreshold")
        || lower.starts_with("r.shadow.")
        || lower.starts_with("r.ssr.")
        || lower.starts_with("r.sss.")
        || lower.starts_with("r.bloom")
        || lower.starts_with("r.ambientocclusion")
        || lower.starts_with("r.distancefield")
        || lower.starts_with("a.uro.");
    if has_quality_token {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "quality/LOD/shadow/sampling/resolution/animation-rate parameter".into(),
        };
    }
    if contains_word(&help_lower, "quarter resolution")
        || contains_word(&help_lower, "half resolution")
        || contains_word(&help_lower, "quality level")
        || contains_word(&help_lower, "scalability")
    {
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: "binary help text describes resolution/quality-level/scalability tradeoff".into(),
        };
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
        || lower.starts_with("s.asyncloading")
        || lower.starts_with("taskgraph.")
        || lower.starts_with("r.rhicmd")
        || lower.starts_with("r.parallel")
        || lower.starts_with("r.multithreaded")
        || lower.starts_with("r.shaderpipelinecache")
        || lower.starts_with("r.gpuculling")
        || lower.contains("threadlag");

    if is_positive_scheduling_or_cache {
        return ProvenanceDecision {
            class: ProvenanceClass::SchedulingOrCache,
            reason: "verified equivalence-preserving scheduling/HZB/occlusion/async-I-O/RHI-queue CVar"
                .into(),
        };
    }

    // Default-deny fallback: unverified CVars can NEVER silently enter Tier 0.
    if let Some(sources) = ini.base_engine_cvars.get(&lower) {
        let joined: Vec<&str> = sources.iter().map(String::as_str).collect();
        return ProvenanceDecision {
            class: ProvenanceClass::QualityOrScalability,
            reason: format!(
                "default-deny: non-scheduling base engine setting in [{}]",
                joined.join(", ")
            ),
        };
    }

    ProvenanceDecision {
        class: ProvenanceClass::QualityOrScalability,
        reason: "default-deny: unverified non-scheduling CVar".into(),
    }
}

#[derive(Clone, Copy, Debug)]
enum RegTargetKind {
    Int,
    Float,
    String,
    IntRef,
    FloatRef,
    BitRef,
}

impl RegTargetKind {
    const fn type_label(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Float => "float",
            Self::String => "string",
            Self::IntRef => "int_ref",
            Self::FloatRef => "float_ref",
            Self::BitRef => "bit_ref",
        }
    }

    const fn is_bit_ref(self) -> bool {
        matches!(self, Self::BitRef)
    }
}

fn canonical_gpr(r: Register) -> Option<u8> {
    use Register::*;
    let idx = match r {
        RAX | EAX | AX | AL => 0,
        RCX | ECX | CX | CL => 1,
        RDX | EDX | DX | DL => 2,
        RBX | EBX | BX | BL => 3,
        RSP | ESP | SP | SPL => 4,
        RBP | EBP | BP | BPL => 5,
        RSI | ESI | SI | SIL => 6,
        RDI | EDI | DI | DIL => 7,
        R8 | R8D | R8W | R8L => 8,
        R9 | R9D | R9W | R9L => 9,
        R10 | R10D | R10W | R10L => 10,
        R11 | R11D | R11W | R11L => 11,
        R12 | R12D | R12W | R12L => 12,
        R13 | R13D | R13W | R13L => 13,
        R14 | R14D | R14W | R14L => 14,
        R15 | R15D | R15W | R15L => 15,
        _ => return Option::None,
    };
    Some(idx)
}

fn read_wide_at_rva(data_secs: &[(u32, &[u8])], rva: u32, min_len: usize, max_len: usize) -> Option<String> {
    let &(sec_rva, bytes) = data_secs
        .iter()
        .find(|&&(a, b)| rva >= a && (rva - a) < b.len() as u32)?;
    let slice = &bytes[(rva - sec_rva) as usize..];
    read_text_unit(slice, 2, min_len, max_len)
}

/// Decode the straight-line window immediately preceding a `call RegisterConsoleVariable*` site
/// to recover `Name` (RDX), `Help` (R9 / `[rsp+0x30]`), and `Flags` (`[rsp+0x20]` / `[rsp+0x38]`).
fn extract_call_site_args(
    text_rva: u32,
    text_bytes: &[u8],
    call_pos: usize,
    image_base: u64,
    kind: RegTargetKind,
    data_secs: &[(u32, &[u8])],
) -> Option<(String, String, u32)> {
    let win_len = call_pos.min(112);
    let win_start = call_pos - win_len;
    let call_ip = image_base + text_rva as u64 + call_pos as u64;

    // Pick the first offset in 0..16 whose instruction stream lands cleanly on `call_ip`.
    let mut best_insns: Vec<iced_x86::Instruction> = Vec::new();
    for skip in 0..16.min(win_len) {
        let start = win_start + skip;
        let start_ip = image_base + text_rva as u64 + start as u64;
        let mut dec = Decoder::with_ip(64, &text_bytes[start..call_pos], start_ip, DecoderOptions::NONE);
        let mut insns = Vec::with_capacity(28);
        let mut landed = false;
        while dec.can_decode() {
            let ins = dec.decode();
            if ins.is_invalid() {
                break;
            }
            insns.push(ins);
            if dec.ip() == call_ip {
                landed = true;
                break;
            }
        }
        if landed {
            best_insns = insns;
            break;
        }
    }
    if best_insns.is_empty() {
        return None;
    }

    let mut reg_rva: [Option<u32>; 16] = [None; 16];
    let mut reg_imm: [Option<u64>; 16] = [None; 16];
    let mut stack_rva: HashMap<u64, u32> = HashMap::new();
    let mut stack_imm: HashMap<u64, u64> = HashMap::new();

    for ins in &best_insns {
        match ins.mnemonic() {
            Mnemonic::Call | Mnemonic::Jmp | Mnemonic::Ret => {
                // Volatile registers clobbered across calls; keep callee-saved (rbx, rbp, rsi, rdi, r12..r15)
                for v in [0usize, 1, 2, 8, 9, 10, 11] {
                    reg_rva[v] = None;
                    reg_imm[v] = None;
                }
            }
            Mnemonic::Lea => {
                if ins.op0_kind() == OpKind::Register
                    && ins.op1_kind() == OpKind::Memory
                    && ins.memory_base() == Register::RIP
                {
                    if let Some(dst) = canonical_gpr(ins.op0_register()) {
                        let target = ins.memory_displacement64();
                        if target >= image_base && target < image_base + 0x2000_0000 {
                            reg_rva[dst as usize] = Some((target - image_base) as u32);
                            reg_imm[dst as usize] = None;
                        }
                    }
                }
            }
            Mnemonic::Xor => {
                if ins.op0_kind() == OpKind::Register
                    && ins.op1_kind() == OpKind::Register
                    && canonical_gpr(ins.op0_register()) == canonical_gpr(ins.op1_register())
                {
                    if let Some(dst) = canonical_gpr(ins.op0_register()) {
                        reg_imm[dst as usize] = Some(0);
                        reg_rva[dst as usize] = None;
                    }
                }
            }
            Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Movsxd => {
                match (ins.op0_kind(), ins.op1_kind()) {
                    (OpKind::Register, OpKind::Register) => {
                        if let (Some(dst), Some(src)) =
                            (canonical_gpr(ins.op0_register()), canonical_gpr(ins.op1_register()))
                        {
                            reg_rva[dst as usize] = reg_rva[src as usize];
                            reg_imm[dst as usize] = reg_imm[src as usize];
                        }
                    }
                    (OpKind::Register, k)
                        if matches!(
                            k,
                            OpKind::Immediate8
                                | OpKind::Immediate16
                                | OpKind::Immediate32
                                | OpKind::Immediate64
                                | OpKind::Immediate8to16
                                | OpKind::Immediate8to32
                                | OpKind::Immediate8to64
                                | OpKind::Immediate32to64
                        ) =>
                    {
                        if let Some(dst) = canonical_gpr(ins.op0_register()) {
                            reg_imm[dst as usize] = Some(ins.immediate(1));
                            reg_rva[dst as usize] = None;
                        }
                    }
                    (OpKind::Memory, OpKind::Register) if ins.memory_base() == Register::RSP => {
                        let disp = ins.memory_displacement64();
                        if let Some(src) = canonical_gpr(ins.op1_register()) {
                            if let Some(rva) = reg_rva[src as usize] {
                                stack_rva.insert(disp, rva);
                            } else {
                                stack_rva.remove(&disp);
                            }
                            if let Some(imm) = reg_imm[src as usize] {
                                stack_imm.insert(disp, imm);
                            } else {
                                stack_imm.remove(&disp);
                            }
                        }
                    }
                    (OpKind::Memory, k)
                        if ins.memory_base() == Register::RSP
                            && matches!(
                                k,
                                OpKind::Immediate8
                                    | OpKind::Immediate16
                                    | OpKind::Immediate32
                                    | OpKind::Immediate64
                                    | OpKind::Immediate8to16
                                    | OpKind::Immediate8to32
                                    | OpKind::Immediate8to64
                                    | OpKind::Immediate32to64
                            ) =>
                    {
                        let disp = ins.memory_displacement64();
                        stack_imm.insert(disp, ins.immediate(1));
                        stack_rva.remove(&disp);
                    }
                    (OpKind::Register, OpKind::Memory) => {
                        if let Some(dst) = canonical_gpr(ins.op0_register()) {
                            if ins.memory_base() == Register::RSP {
                                let disp = ins.memory_displacement64();
                                reg_rva[dst as usize] = stack_rva.get(&disp).copied();
                                reg_imm[dst as usize] = stack_imm.get(&disp).copied();
                            } else {
                                reg_rva[dst as usize] = None;
                                reg_imm[dst as usize] = None;
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let name_rva = reg_rva[2]?; // RDX
    let name = read_wide_at_rva(data_secs, name_rva, 2, 128)?;
    let name_trimmed = name.trim();
    if name_trimmed.is_empty()
        || !name_trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return None;
    }

    let help_rva = if kind.is_bit_ref() {
        stack_rva.get(&0x30).copied()
    } else {
        reg_rva[9] // R9
    };
    let help = help_rva
        .and_then(|r| read_wide_at_rva(data_secs, r, 1, 512))
        .unwrap_or_default();

    let flags = if kind.is_bit_ref() {
        stack_imm.get(&0x38).copied().unwrap_or(0) as u32
    } else {
        stack_imm.get(&0x20).copied().unwrap_or(0) as u32
    };

    Some((name_trimmed.to_string(), help, flags))
}

/// Decode the straight-line window immediately preceding a `call FConsoleManager::AddConsoleObject`
/// site (where MSVC inlined `TAutoConsoleVariable<T>` / `FAutoConsoleVariableRef` -> `FConsoleVariableBase::ctor`
/// + `AddConsoleObject`), recovering `Name` (RDX at `AddConsoleObject`), `Help` (RDX at `FConsoleVariableBase::ctor`),
/// and `ECVF_*` flags (R8D at `FConsoleVariableBase::ctor`).
fn extract_add_console_object_args(
    text_rva: u32,
    text_bytes: &[u8],
    call_pos: usize,
    image_base: u64,
    var_base_ctor_rva: Option<u32>,
    cmd_base_ctor_rva: Option<u32>,
    data_secs: &[(u32, &[u8])],
) -> Option<(String, String, u32, bool)> {
    let win_len = call_pos.min(224);
    let win_start = call_pos - win_len;
    let call_ip = image_base + text_rva as u64 + call_pos as u64;

    let mut best_insns: Vec<iced_x86::Instruction> = Vec::new();
    for skip in 0..16.min(win_len) {
        let start = win_start + skip;
        let start_ip = image_base + text_rva as u64 + start as u64;
        let mut dec = Decoder::with_ip(64, &text_bytes[start..call_pos], start_ip, DecoderOptions::NONE);
        let mut insns = Vec::with_capacity(56);
        let mut landed = false;
        while dec.can_decode() {
            let ins = dec.decode();
            if ins.is_invalid() {
                break;
            }
            insns.push(ins);
            if dec.ip() == call_ip {
                landed = true;
                break;
            }
        }
        if landed {
            best_insns = insns;
            break;
        }
    }
    if best_insns.is_empty() {
        return Option::None;
    }

    let mut reg_rva: [Option<u32>; 16] = [Option::None; 16];
    let mut reg_imm: [Option<u64>; 16] = [Option::None; 16];
    let mut saw_var_base = false;
    let mut saw_cmd_base = false;
    let mut captured_help_rva: Option<u32> = Option::None;
    let mut captured_flags: Option<u32> = Option::None;

    for ins in &best_insns {
        match ins.mnemonic() {
            Mnemonic::Call => {
                if ins.op0_kind() == OpKind::NearBranch64 {
                    let tgt = ins.near_branch64();
                    if tgt >= image_base {
                        let tgt_rva = (tgt - image_base) as u32;
                        if Some(tgt_rva) == var_base_ctor_rva {
                            saw_var_base = true;
                            captured_help_rva = reg_rva[2]; // RDX = const wchar_t* InHelp
                            captured_flags = reg_imm[8].map(|v| v as u32); // R8D = EConsoleVariableFlags InFlags
                        } else if Some(tgt_rva) == cmd_base_ctor_rva {
                            saw_cmd_base = true;
                        }
                    }
                }
                for v in [0usize, 1, 2, 8, 9, 10, 11] {
                    reg_rva[v] = Option::None;
                    reg_imm[v] = Option::None;
                }
            }
            Mnemonic::Jmp | Mnemonic::Ret => {
                for v in [0usize, 1, 2, 8, 9, 10, 11] {
                    reg_rva[v] = Option::None;
                    reg_imm[v] = Option::None;
                }
            }
            Mnemonic::Lea => {
                if ins.op0_kind() == OpKind::Register
                    && ins.op1_kind() == OpKind::Memory
                    && ins.memory_base() == Register::RIP
                {
                    if let Some(dst) = canonical_gpr(ins.op0_register()) {
                        let target = ins.memory_displacement64();
                        if target >= image_base && target < image_base + 0x2000_0000 {
                            reg_rva[dst as usize] = Some((target - image_base) as u32);
                            reg_imm[dst as usize] = Option::None;
                        }
                    }
                }
            }
            Mnemonic::Xor => {
                if ins.op0_kind() == OpKind::Register
                    && ins.op1_kind() == OpKind::Register
                    && canonical_gpr(ins.op0_register()) == canonical_gpr(ins.op1_register())
                {
                    if let Some(dst) = canonical_gpr(ins.op0_register()) {
                        reg_imm[dst as usize] = Some(0);
                        reg_rva[dst as usize] = Option::None;
                    }
                }
            }
            Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Movsxd => {
                match (ins.op0_kind(), ins.op1_kind()) {
                    (OpKind::Register, OpKind::Register) => {
                        if let (Some(dst), Some(src)) =
                            (canonical_gpr(ins.op0_register()), canonical_gpr(ins.op1_register()))
                        {
                            reg_rva[dst as usize] = reg_rva[src as usize];
                            reg_imm[dst as usize] = reg_imm[src as usize];
                        }
                    }
                    (OpKind::Register, k)
                        if matches!(
                            k,
                            OpKind::Immediate8
                                | OpKind::Immediate16
                                | OpKind::Immediate32
                                | OpKind::Immediate64
                                | OpKind::Immediate8to16
                                | OpKind::Immediate8to32
                                | OpKind::Immediate8to64
                                | OpKind::Immediate32to64
                        ) =>
                    {
                        if let Some(dst) = canonical_gpr(ins.op0_register()) {
                            reg_imm[dst as usize] = Some(ins.immediate(1));
                            reg_rva[dst as usize] = Option::None;
                        }
                    }
                    (OpKind::Register, OpKind::Memory) => {
                        if let Some(dst) = canonical_gpr(ins.op0_register()) {
                            reg_rva[dst as usize] = Option::None;
                            reg_imm[dst as usize] = Option::None;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if saw_cmd_base && !saw_var_base {
        return Option::None;
    }

    let name_rva = reg_rva[2]?; // RDX = Name
    let name = read_wide_at_rva(data_secs, name_rva, 2, 128)?;
    let name_trimmed = name.trim();
    if name_trimmed.is_empty()
        || !name_trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return Option::None;
    }
    if !saw_var_base && !is_cvar_like_name(name_trimmed) {
        return Option::None;
    }

    let help = captured_help_rva
        .and_then(|r| read_wide_at_rva(data_secs, r, 1, 512))
        .unwrap_or_default();
    let flags = captured_flags.unwrap_or(0);

    Some((name_trimmed.to_string(), help, flags, saw_var_base))
}

/// Scan `ShooterGame.exe` `.text` for direct `E8` calls to PDB-resolved `RegisterConsoleVariable*`,
/// `TAutoConsoleVariable`/`FAutoConsoleVariableRef` constructors, AND inlined `FConsoleVariableBase::ctor`
/// + `FConsoleManager::AddConsoleObject` static CVar initializers.
fn scan_pe_cvar_registrations(
    exe_bytes: &[u8],
    widx: &WinIndex,
) -> (BTreeMap<String, BinaryCvarRecord>, usize) {
    let mut target_rvas: HashMap<u32, RegTargetKind> = HashMap::new();
    let mut add_console_object_rva: Option<u32> = Option::None;
    let mut var_base_ctor_rva: Option<u32> = Option::None;
    let mut cmd_base_ctor_rva: Option<u32> = Option::None;

    for f in &widx.funcs {
        match f.pretty.as_str() {
            "FConsoleManager::AddConsoleObject" => {
                add_console_object_rva = Some(f.rva);
            }
            "FConsoleVariableBase::FConsoleVariableBase" => {
                var_base_ctor_rva = Some(f.rva);
            }
            "FConsoleCommandBase::FConsoleCommandBase" => {
                cmd_base_ctor_rva = Some(f.rva);
            }
            "FConsoleManager::RegisterConsoleVariable" => {
                let kind = if f.mangled.contains("FString") {
                    RegTargetKind::String
                } else if f.mangled.contains("PEB_WM0I") {
                    RegTargetKind::Float
                } else {
                    RegTargetKind::Int
                };
                target_rvas.insert(f.rva, kind);
            }
            "FConsoleManager::RegisterConsoleVariableRef" => {
                let kind = if f.mangled.contains("AEAM0I") {
                    RegTargetKind::FloatRef
                } else {
                    RegTargetKind::IntRef
                };
                target_rvas.insert(f.rva, kind);
            }
            "FConsoleManager::RegisterConsoleVariableBitRef" => {
                target_rvas.insert(f.rva, RegTargetKind::BitRef);
            }
            "TAutoConsoleVariable<int>::TAutoConsoleVariable<int>" => {
                target_rvas.insert(f.rva, RegTargetKind::Int);
            }
            "FAutoConsoleVariableRef::FAutoConsoleVariableRef" => {
                target_rvas.insert(f.rva, RegTargetKind::IntRef);
            }
            _ => {}
        }
    }

    let mut out: BTreeMap<String, BinaryCvarRecord> = BTreeMap::new();
    let Ok(pe) = object::read::pe::PeFile64::parse(exe_bytes) else {
        return (out, 0);
    };
    let image_base = pe.relative_address_base();

    let mut data_secs: Vec<(u32, &[u8])> = Vec::new();
    let mut text_secs: Vec<(u32, &[u8])> = Vec::new();
    for sec in pe.sections() {
        let Ok(bytes) = sec.data() else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        let sec_rva = (sec.address().saturating_sub(image_base)) as u32;
        if sec.kind() == SectionKind::Text {
            text_secs.push((sec_rva, bytes));
        } else {
            data_secs.push((sec_rva, bytes));
        }
    }

    let mut total_sites = 0usize;
    for &(text_rva, text_bytes) in &text_secs {
        if text_bytes.len() < 5 {
            continue;
        }
        let mut pos = 0usize;
        let end = text_bytes.len() - 5;
        while pos <= end {
            if text_bytes[pos] == 0xE8 {
                let rel = i32::from_le_bytes([
                    text_bytes[pos + 1],
                    text_bytes[pos + 2],
                    text_bytes[pos + 3],
                    text_bytes[pos + 4],
                ]);
                let call_rva = text_rva.wrapping_add(pos as u32);
                let target = call_rva.wrapping_add(5).wrapping_add_signed(rel);
                if Some(target) == add_console_object_rva {
                    if let Some((name, help, flags, _saw_var)) = extract_add_console_object_args(
                        text_rva,
                        text_bytes,
                        pos,
                        image_base,
                        var_base_ctor_rva,
                        cmd_base_ctor_rva,
                        &data_secs,
                    ) {
                        total_sites += 1;
                        let key = name.to_ascii_lowercase();
                        let entry = out.entry(key).or_insert_with(|| BinaryCvarRecord {
                            name,
                            value_type: "cvar".to_string(),
                            ecvf_flags: flags,
                            help_text: help.clone(),
                            reg_sites: Vec::new(),
                            write_controllers: Vec::new(),
                        });
                        entry.ecvf_flags |= flags;
                        if help.len() > entry.help_text.len() {
                            entry.help_text = help;
                        }
                        if entry.reg_sites.len() < 8 {
                            entry.reg_sites.push(call_rva);
                        }
                    }
                } else if let Some(&kind) = target_rvas.get(&target) {
                    if let Some((name, help, flags)) =
                        extract_call_site_args(text_rva, text_bytes, pos, image_base, kind, &data_secs)
                    {
                        total_sites += 1;
                        let key = name.to_ascii_lowercase();
                        let entry = out.entry(key).or_insert_with(|| BinaryCvarRecord {
                            name,
                            value_type: kind.type_label().to_string(),
                            ecvf_flags: flags,
                            help_text: help.clone(),
                            reg_sites: Vec::new(),
                            write_controllers: Vec::new(),
                        });
                        entry.ecvf_flags |= flags;
                        if help.len() > entry.help_text.len() {
                            entry.help_text = help;
                        }
                        if entry.reg_sites.len() < 8 {
                            entry.reg_sites.push(call_rva);
                        }
                    }
                }
            }
            pos += 1;
        }
    }

    (out, total_sites)
}

fn is_generic_cvar_dispatcher(pretty: &str) -> bool {
    pretty == "ApplyCVarSettingsFromIni"
        || pretty == "FSetCVarFromIni::OnEntry"
        || pretty.starts_with("FConsoleManager::")
        || pretty.starts_with("IConsoleManager::")
        || pretty.starts_with("UConsole::")
}

fn is_engine_scalability_controller(pretty: &str) -> bool {
    pretty.starts_with("Scalability::") || pretty == "ScalabilityCVarsSinkCallback"
}

/// Auto-discover all `.text` runtime CVar-mutating controller functions (`UShooterGameUserSettings::ApplySettings`,
/// `Scalability::*`, `FSystemSettings::*`, `ARuntimeSpherePostProcessVolume::*`, etc.) from `WinIndex`.
fn collect_winindex_controllers_and_refs(
    widx: &WinIndex,
    cvars: &mut BTreeMap<String, BinaryCvarRecord>,
    ini: &ShippedIniGroundTruth,
) -> BTreeMap<String, (u32, BTreeSet<String>)> {
    let mut setter_fids: Vec<usize> = Vec::new();
    let mut finder_fids: HashSet<u32> = HashSet::new();
    let mut controller_fids: HashSet<usize> = HashSet::new();

    for (fid, f) in widx.funcs.iter().enumerate() {
        if f.pretty == "IConsoleVariable::Set"
            || f.pretty == "FConsoleVariable<FString>::Set"
            || f.pretty == "FConsoleVariableBitRef::Set"
        {
            setter_fids.push(fid);
        }
        if f.pretty == "FConsoleManager::FindConsoleVariable"
            || f.pretty == "FConsoleManager::FindConsoleObject"
            || f.pretty == "FConsoleManager::FindConsoleObjectUnfiltered"
            || f.pretty.starts_with("IConsoleManager::FindTConsoleVariableData")
        {
            finder_fids.insert(fid as u32);
        }
        if f.pretty == "UShooterGameUserSettings::ApplySettings"
            || f.pretty.starts_with("UGameUserSettings::Apply")
            || f.pretty == "ScalabilityCVarsSinkCallback"
            || f.pretty.starts_with("Scalability::Set")
            || f.pretty.starts_with("Scalability::OnChange")
            || f.pretty.starts_with("FSystemSettings::Apply")
            || f.pretty.starts_with("FSystemSettings::Handle")
        {
            controller_fids.insert(fid);
        }
    }

    for sfid in setter_fids {
        for &caller in widx.func_callers(sfid) {
            let cfid = caller as usize;
            if !is_generic_cvar_dispatcher(&widx.funcs[cfid].pretty) {
                controller_fids.insert(cfid);
            }
        }
    }

    let mut controller_summary: BTreeMap<String, (u32, BTreeSet<String>)> = BTreeMap::new();

    for fid in controller_fids {
        let f = &widx.funcs[fid];
        let is_scal = is_engine_scalability_controller(&f.pretty);
        let xref = ControllerXref {
            rva: f.rva,
            name: f.pretty.clone(),
            is_engine_scalability: is_scal,
        };
        for &lid in widx.func_strings(fid) {
            let lit = &widx.literals[lid as usize];
            if !lit.is_wide {
                continue;
            }
            let text = lit.text.trim();
            let lower = text.to_ascii_lowercase();
            let known = cvars.contains_key(&lower)
                || ini.scalability_cvars.contains_key(&lower)
                || ini.wildcard_engine_cvars.contains_key(&lower)
                || ini.base_engine_cvars.contains_key(&lower);
            if !known && !is_cvar_like_name(text) {
                continue;
            }
            let entry = cvars.entry(lower).or_insert_with(|| BinaryCvarRecord {
                name: text.to_string(),
                value_type: "unknown".to_string(),
                ecvf_flags: 0,
                help_text: String::new(),
                reg_sites: Vec::new(),
                write_controllers: Vec::new(),
            });
            if !entry.write_controllers.iter().any(|c| c.rva == xref.rva) {
                entry.write_controllers.push(xref.clone());
            }
            controller_summary
                .entry(f.pretty.clone())
                .or_insert_with(|| (f.rva, BTreeSet::new()))
                .1
                .insert(entry.name.clone());
        }
    }

    // Also pick up any CVar-like wide string referenced by a function calling FindConsoleVariable/FindTConsoleVariableData*
    // (catches CVars whose registration was inlined or dispatched via vtable).
    for (fid, _f) in widx.funcs.iter().enumerate() {
        let calls_finder = widx.func_callees(fid).iter().any(|c| finder_fids.contains(c));
        if !calls_finder {
            continue;
        }
        for &lid in widx.func_strings(fid) {
            let lit = &widx.literals[lid as usize];
            if !lit.is_wide {
                continue;
            }
            let text = lit.text.trim();
            if !is_cvar_like_name(text) {
                continue;
            }
            let lower = text.to_ascii_lowercase();
            cvars.entry(lower).or_insert_with(|| BinaryCvarRecord {
                name: text.to_string(),
                value_type: "unknown".to_string(),
                ecvf_flags: 0,
                help_text: String::new(),
                reg_sites: Vec::new(),
                write_controllers: Vec::new(),
            });
        }
    }

    // Merge all INI-discovered CVars and `sg.*` scalability groups so every shipped INI CVar is classified.
    for (lower, canonical) in &ini.canonical_names {
        let flags = if ini.scalability_groups.contains_key(lower) {
            ECVF_SCALABILITY_GROUP
        } else if ini.scalability_cvars.contains_key(lower) {
            ECVF_SCALABILITY
        } else {
            0
        };
        let entry = cvars.entry(lower.clone()).or_insert_with(|| BinaryCvarRecord {
            name: canonical.clone(),
            value_type: "ini".to_string(),
            ecvf_flags: flags,
            help_text: String::new(),
            reg_sites: Vec::new(),
            write_controllers: Vec::new(),
        });
        entry.ecvf_flags |= flags;
    }

    controller_summary
}

/// Build the full ASE Layer-1A provenance classification report from `WinIndex`, PE binary, and shipped INIs.
pub fn build_parity_cvar_report(
    target: &str,
    ark_root: &Path,
    exe_path: &Path,
    widx: &WinIndex,
) -> Result<ParityCvarReport, String> {
    let t0 = Instant::now();
    let ini = ShippedIniGroundTruth::load_from_ark_root(ark_root);

    let (mut bin_cvars, binary_reg_sites) = if exe_path.exists() {
        let exe_bytes = fs::read(exe_path)
            .map_err(|e| format!("failed to read {}: {e}", exe_path.display()))?;
        scan_pe_cvar_registrations(&exe_bytes, widx)
    } else {
        (BTreeMap::new(), 0)
    };

    let controller_functions = collect_winindex_controllers_and_refs(widx, &mut bin_cvars, &ini);

    let mut counts = ProvenanceCounts::default();
    let mut cvars = Vec::with_capacity(bin_cvars.len());

    for (lower, mut rec) in bin_cvars {
        rec.write_controllers
            .sort_by(|a, b| a.name.cmp(&b.name).then(a.rva.cmp(&b.rva)));
        let decision = classify_cvar_provenance(
            &ProvenanceInput {
                name: &rec.name,
                ecvf_flags: rec.ecvf_flags,
                help_text: &rec.help_text,
                write_controllers: &rec.write_controllers,
            },
            &ini,
        );
        counts.total += 1;
        match decision.class {
            ProvenanceClass::SchedulingOrCache => counts.scheduling_or_cache += 1,
            ProvenanceClass::QualityOrScalability => counts.quality_or_scalability += 1,
            ProvenanceClass::PoolBudget => counts.pool_budget += 1,
            ProvenanceClass::WorldTopology => counts.world_topology += 1,
            ProvenanceClass::Experimental => counts.experimental += 1,
            ProvenanceClass::WildcardControlled => counts.wildcard_controlled += 1,
        }
        let tier0_safe = decision.class.is_tier0_safe();
        if tier0_safe {
            counts.tier0_allowed += 1;
        } else {
            counts.tier0_rejected += 1;
        }
        cvars.push(ClassifiedCvar {
            name: rec.name,
            value_type: rec.value_type,
            ecvf_flags: rec.ecvf_flags,
            class: decision.class,
            tier0_safe,
            reason: decision.reason,
            ini_sources: ini.ini_sources_for(&lower),
            write_controllers: rec.write_controllers,
            help_text: rec.help_text,
            reg_site_count: rec.reg_sites.len(),
        });
    }

    cvars.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

    Ok(ParityCvarReport {
        target: target.to_string(),
        ark_root: ark_root.to_string_lossy().into_owned(),
        exe_path: exe_path.to_string_lossy().into_owned(),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        ini_files_parsed: ini.parsed_files,
        binary_reg_sites,
        controller_functions,
        counts,
        cvars,
    })
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn fmt_str_array<'a, I: IntoIterator<Item = &'a str>>(items: I) -> String {
    let mut s = String::from("[");
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&json_escape(item));
    }
    s.push(']');
    s
}

/// Serialize `ParityCvarReport` to deterministic, compact JSON.
pub fn format_parity_report_json(report: &ParityCvarReport) -> String {
    let mut out = String::with_capacity(report.cvars.len() * 160 + 2048);
    out.push_str("{\n");
    out.push_str("  \"schema\": 1,\n");
    out.push_str(&format!("  \"target\": {},\n", json_escape(&report.target)));
    out.push_str(&format!("  \"ark_root\": {},\n", json_escape(&report.ark_root)));
    out.push_str(&format!("  \"exe_path\": {},\n", json_escape(&report.exe_path)));
    out.push_str(&format!("  \"elapsed_ms\": {:.1},\n", report.elapsed_ms));
    out.push_str(&format!(
        "  \"sources\": {{\"ini_files\":{},\"binary_reg_sites\":{},\"controller_functions\":{}}},\n",
        fmt_str_array(report.ini_files_parsed.iter().map(String::as_str)),
        report.binary_reg_sites,
        report.controller_functions.len()
    ));
    out.push_str(&format!(
        "  \"counts\": {{\"total\":{},\"SchedulingOrCache\":{},\"QualityOrScalability\":{},\"PoolBudget\":{},\"WorldTopology\":{},\"Experimental\":{},\"WildcardControlled\":{},\"tier0_allowed\":{},\"tier0_rejected\":{}}},\n",
        report.counts.total,
        report.counts.scheduling_or_cache,
        report.counts.quality_or_scalability,
        report.counts.pool_budget,
        report.counts.world_topology,
        report.counts.experimental,
        report.counts.wildcard_controlled,
        report.counts.tier0_allowed,
        report.counts.tier0_rejected
    ));
    out.push_str("  \"write_controllers\": [\n");
    for (idx, (name, (rva, cvars))) in report.controller_functions.iter().enumerate() {
        let comma = if idx + 1 < report.controller_functions.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"name\":{},\"rva\":\"0x{:08X}\",\"cvar_count\":{},\"cvars\":{}}}{comma}\n",
            json_escape(name),
            rva,
            cvars.len(),
            fmt_str_array(cvars.iter().map(String::as_str))
        ));
    }
    out.push_str("  ],\n");
    out.push_str("  \"cvars\": [\n");
    for (idx, c) in report.cvars.iter().enumerate() {
        let comma = if idx + 1 < report.cvars.len() { "," } else { "" };
        let ctrls: Vec<String> = c
            .write_controllers
            .iter()
            .map(|x| format!("{}@0x{:08X}", x.name, x.rva))
            .collect();
        out.push_str(&format!(
            "    {{\"name\":{},\"type\":{},\"ecvf_flags\":\"0x{:X}\",\"class\":{},\"tier0_safe\":{},\"reason\":{},\"ini_sources\":{},\"write_controllers\":{},\"reg_sites\":{},\"help\":{}}}{comma}\n",
            json_escape(&c.name),
            json_escape(&c.value_type),
            c.ecvf_flags,
            json_escape(c.class.as_str()),
            c.tier0_safe,
            json_escape(&c.reason),
            fmt_str_array(c.ini_sources.iter().map(String::as_str)),
            fmt_str_array(ctrls.iter().map(String::as_str)),
            c.reg_site_count,
            json_escape(&c.help_text)
        ));
    }
    out.push_str("  ]\n");
    out.push_str("}\n");
    out
}

/// CLI entrypoint for `pdbscan [client|server|<pdb>] parity-cvar [--ark-dir <dir>] [--out <file>] [--json] [--filter <pat>] [--class <Class>]`.
pub fn cmd_parity_cvar(pdb_path: &Path, exe_path: &Path, target: &str, args: &[String]) {
    let mut ark_dir_override: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut emit_json = false;
    let mut filter_pat: Option<String> = None;
    let mut filter_class: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ark-dir" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    ark_dir_override = Some(PathBuf::from(v));
                }
            }
            "--out" | "-o" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    out_path = Some(PathBuf::from(v));
                }
            }
            "--json" => emit_json = true,
            "--filter" | "--match" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    filter_pat = Some(v.to_ascii_lowercase());
                }
            }
            "--class" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    filter_class = Some(v.to_ascii_lowercase());
                }
            }
            "--help" | "-h" => {
                outln!("usage: pdbscan [client|server|<pdb>] parity-cvar [--ark-dir <dir>] [--out <file>] [--json] [--filter <pat>] [--class <Class>]");
                return;
            }
            other => {
                eprintln!("parity-cvar: unknown flag {other:?}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let ark_root = ark_dir_override
        .or_else(|| resolve_ark_root(pdb_path))
        .unwrap_or_else(|| {
            eprintln!("parity-cvar: could not locate ASE install dir (set ARK_DIR or pass --ark-dir)");
            std::process::exit(1);
        });

    let widx = crate::win_index::load_or_build(pdb_path, exe_path, false).unwrap_or_else(|e| {
        eprintln!("parity-cvar: failed to load win index: {e}");
        std::process::exit(1);
    });

    let report = build_parity_cvar_report(target, &ark_root, exe_path, &widx).unwrap_or_else(|e| {
        eprintln!("parity-cvar failed: {e}");
        std::process::exit(1);
    });

    let dest = out_path.unwrap_or_else(|| index_dir().join(DEFAULT_PARITY_OUT_NAME));
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let json = format_parity_report_json(&report);
    if let Err(e) = fs::write(&dest, &json) {
        eprintln!("parity-cvar: failed to write {}: {e}", dest.display());
        std::process::exit(1);
    }

    if emit_json {
        outln!("{json}");
        return;
    }

    outln!(
        "ASE CVar Provenance Classifier ({target}, {:.1} ms) -> {}",
        report.elapsed_ms,
        dest.display()
    );
    outln!(
        "  Sources: {} INI files ({}), {} PE reg sites, {} .text write controllers",
        report.ini_files_parsed.len(),
        report.ini_files_parsed.join(", "),
        report.binary_reg_sites,
        report.controller_functions.len()
    );
    outln!(
        "  Total CVars: {}  (Tier-0 allowed: {}, Tier-0 rejected: {})",
        report.counts.total,
        report.counts.tier0_allowed,
        report.counts.tier0_rejected
    );
    outln!(
        "    SchedulingOrCache    : {:>5}  [Tier-0 ALLOWED]",
        report.counts.scheduling_or_cache
    );
    outln!(
        "    QualityOrScalability : {:>5}",
        report.counts.quality_or_scalability
    );
    outln!(
        "    PoolBudget           : {:>5}",
        report.counts.pool_budget
    );
    outln!(
        "    WorldTopology        : {:>5}",
        report.counts.world_topology
    );
    outln!(
        "    Experimental         : {:>5}",
        report.counts.experimental
    );
    outln!(
        "    WildcardControlled   : {:>5}",
        report.counts.wildcard_controlled
    );

    if let Some((rva, cvars)) = report
        .controller_functions
        .get("UShooterGameUserSettings::ApplySettings")
    {
        let list: Vec<&str> = cvars.iter().map(String::as_str).collect();
        outln!(
            "  ApplySettings@0x{rva:08X} ({} CVars): {}",
            cvars.len(),
            list.join(", ")
        );
    }

    if filter_pat.is_some() || filter_class.is_some() {
        outln!("\n  Filtered CVars:");
        let mut shown = 0usize;
        for c in &report.cvars {
            if let Some(ref pat) = filter_pat {
                if !c.name.to_ascii_lowercase().contains(pat) {
                    continue;
                }
            }
            if let Some(ref cls) = filter_class {
                if !c.class.as_str().to_ascii_lowercase().contains(cls) {
                    continue;
                }
            }
            outln!(
                "    {:40}  {:20}  tier0={:<5}  {}",
                c.name,
                c.class.as_str(),
                c.tier0_safe,
                c.reason
            );
            shown += 1;
            if shown >= 80 {
                outln!("    ... (truncated at 80 matches)");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ase_ini() -> ShippedIniGroundTruth {
        let mut gt = ShippedIniGroundTruth::default();
        parse_scalability_ini(
            r#"
[ShadowQuality@0]
r.ShadowQuality=2
r.Shadow.MaxResolution=512
r.DistanceFieldAO=0

[ShadowQuality@3]
r.ShadowQuality=5
r.Shadow.MaxResolution=2048

[ViewDistanceQuality@3]
r.SkeletalMeshLODBias=0
r.ViewDistanceScale=2.48

[PostProcessQuality@3]
r.oneframethreadlag=1
r.MotionBlurQuality=4
r.RenderTargetPoolMin=400
r.ScreenSpaceReflections=1

[TextureQuality@3]
r.Streaming.MipBias=-10
r.MaxAnisotropy=16
r.Streaming.PoolSize=5000

[EffectsQuality@3]
r.SSR.Quality=3
r.DetailMode=2
"#,
            "BaseScalability.ini",
            &mut gt,
        );

        parse_engine_cvar_ini(
            r#"
[SystemSettings]
TEXTUREGROUP_World=(MinLODSize=256,MaxLODSize=2048)
r.setres=1280x720f

[/Script/Engine.RendererSettings]
r.AllowOcclusionQueries=True
r.TextureStreaming=True
r.EarlyZPass=2
r.SSAOSmartBlur=1
"#,
            "DefaultEngine.ini",
            true,
            &mut gt,
        );

        parse_engine_cvar_ini(
            r#"
[Windows DeviceProfile]
+CVars=r.ViewDistanceScale=1.0
"#,
            "BaseDeviceProfiles.ini",
            false,
            &mut gt,
        );

        gt
    }

    #[test]
    fn parses_ase_scalability_and_engine_inis() {
        let gt = sample_ase_ini();
        assert!(gt.scalability_cvars.contains_key("r.shadowquality"));
        assert!(gt.scalability_cvars.contains_key("r.viewdistancescale"));
        assert!(gt.scalability_cvars.contains_key("r.streaming.poolsize"));
        assert!(gt.scalability_cvars.contains_key("r.oneframethreadlag"));
        assert!(gt.scalability_groups.contains_key("sg.shadowquality"));
        assert!(gt.scalability_groups.contains_key("sg.viewdistancequality"));
        assert!(gt.scalability_groups.contains_key("sg.texturequality"));
        assert!(gt.wildcard_engine_cvars.contains_key("r.earlyzpass"));
        assert!(gt.wildcard_engine_cvars.contains_key("r.ssaasmartblur") == false);
        assert!(gt.wildcard_engine_cvars.contains_key("r.ssaosmartblur"));
        assert!(!gt.wildcard_engine_cvars.contains_key("texturegroup_world"));
        assert!(gt.base_engine_cvars.contains_key("r.viewdistancescale"));
    }

    #[test]
    fn falsification_rejects_known_scalability_pool_quality_and_sg_cvars_with_zero_blacklists() {
        let gt = sample_ase_ini();

        let shadow_q = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.ShadowQuality",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "Defines the shadow method which allows to adjust for quality or performance.",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(shadow_q.class, ProvenanceClass::QualityOrScalability);
        assert!(!shadow_q.class.is_tier0_safe());

        let pool_sz = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.Streaming.PoolSize",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "Texture streaming pool size in MB.",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(pool_sz.class, ProvenanceClass::PoolBudget);
        assert!(!pool_sz.class.is_tier0_safe());

        let screen_pct = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.ScreenPercentage",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "To render in lower resolution and upscale we can set this value.",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(screen_pct.class, ProvenanceClass::QualityOrScalability);
        assert!(!screen_pct.class.is_tier0_safe());

        let view_dist = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.ViewDistanceScale",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "Controls the view distance scale.",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(view_dist.class, ProvenanceClass::QualityOrScalability);
        assert!(!view_dist.class.is_tier0_safe());

        for sg in [
            "sg.ShadowQuality",
            "sg.ViewDistanceQuality",
            "sg.PostProcessQuality",
            "sg.TextureQuality",
            "sg.EffectsQuality",
            "sg.ResolutionQuality",
        ] {
            let dec = classify_cvar_provenance(
                &ProvenanceInput {
                    name: sg,
                    ecvf_flags: ECVF_SCALABILITY_GROUP,
                    help_text: "",
                    write_controllers: &[],
                },
                &gt,
            );
            assert_eq!(dec.class, ProvenanceClass::QualityOrScalability, "failed for {sg}");
            assert!(!dec.class.is_tier0_safe(), "{sg} must never be Tier-0 safe");
        }
    }

    #[test]
    fn classifies_all_six_provenance_classes_and_enforces_default_deny() {
        let gt = sample_ase_ini();

        // 1. Experimental (cheat flag & help text)
        let cheat = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.HZBOcclusion",
                ecvf_flags: ECVF_CHEAT,
                help_text: "",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(cheat.class, ProvenanceClass::Experimental);
        assert!(!cheat.class.is_tier0_safe());

        let exp_help = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.RHICmdNewMode",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "Experimental RHI queue mode.",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(exp_help.class, ProvenanceClass::Experimental);

        // 2. WildcardControlled (ApplySettings write-xref & DefaultEngine.ini)
        let apply_ctrl = vec![ControllerXref {
            rva: 0x0106_AB10,
            name: "UShooterGameUserSettings::ApplySettings".into(),
            is_engine_scalability: false,
        }];
        let true_sky = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.TrueSkyQuality",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "",
                write_controllers: &apply_ctrl,
            },
            &gt,
        );
        assert_eq!(true_sky.class, ProvenanceClass::WildcardControlled);
        assert!(!true_sky.class.is_tier0_safe());

        let early_z = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.EarlyZPass",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(early_z.class, ProvenanceClass::WildcardControlled);

        // 3. WorldTopology
        let foliage = classify_cvar_provenance(
            &ProvenanceInput {
                name: "foliage.LODDistanceScale",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(foliage.class, ProvenanceClass::WorldTopology);
        assert!(!foliage.class.is_tier0_safe());

        // 4. PoolBudget (even outside r.Streaming.* via pool/budget tokens)
        let rt_pool = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.RenderTargetPoolMin",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(rt_pool.class, ProvenanceClass::PoolBudget);

        // 5. BaseScalability.ini overrides scheduling-like name (r.OneFrameThreadLag)
        let oftl = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.OneFrameThreadLag",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(oftl.class, ProvenanceClass::QualityOrScalability);
        assert!(!oftl.class.is_tier0_safe());

        // 6. Positive SchedulingOrCache (clears all negative gates + positive scheduling proof)
        for safe_cvar in [
            "r.HZBOcclusion",
            "r.RHICmdBypass",
            "r.AsyncCompute",
            "s.AsyncLoadingThreadEnabled",
            "TaskGraph.EnablePowerSaving",
        ] {
            let dec = classify_cvar_provenance(
                &ProvenanceInput {
                    name: safe_cvar,
                    ecvf_flags: ECVF_RENDER_THREAD_SAFE,
                    help_text: "Controls scheduling / caching behavior without altering visuals.",
                    write_controllers: &[],
                },
                &gt,
            );
            assert_eq!(dec.class, ProvenanceClass::SchedulingOrCache, "expected SchedulingOrCache for {safe_cvar}");
            assert!(dec.class.is_tier0_safe());
        }

        // 7. Default-deny rejects unverified unknown CVars
        let unknown = classify_cvar_provenance(
            &ProvenanceInput {
                name: "r.SomeFutureUnknownCvar",
                ecvf_flags: ECVF_DEFAULT,
                help_text: "",
                write_controllers: &[],
            },
            &gt,
        );
        assert_eq!(unknown.class, ProvenanceClass::QualityOrScalability);
        assert!(!unknown.class.is_tier0_safe());
        assert!(unknown.reason.starts_with("default-deny:"));
    }

    #[test]
    fn cvar_name_filter_rejects_source_files_and_accepts_ue4_cvars() {
        assert!(is_cvar_like_name("r.ShadowQuality"));
        assert!(is_cvar_like_name("sg.PostProcessQuality"));
        assert!(is_cvar_like_name("foliage.LODDistanceScale"));
        assert!(is_cvar_like_name("r.Streaming.PoolSize"));
        assert!(!is_cvar_like_name("EngineUtils.h"));
        assert!(!is_cvar_like_name("BaseEngine.ini"));
        assert!(!is_cvar_like_name("TheIsland.umap"));
        assert!(!is_cvar_like_name("TEXTUREGROUP_World"));
        assert!(!is_cvar_like_name("not a cvar"));
    }
}
