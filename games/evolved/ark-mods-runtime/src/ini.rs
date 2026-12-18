//! Full UE4/ARK INI parser and typed configuration model for `GameUserSettings.ini`, `Game.ini`,
//! and `Engine.ini`, plus an O(1) `OverrideEngramEntries` / `OverrideNamedEngramEntries` resolver
//! with exact stock `UPrimalEngramEntry` / `AShooterGameState` matching semantics.
//!
//! UE4 INI semantics implemented here:
//! - Case-insensitive section names and keys.
//! - Repeated keys preserved in file order (e.g. 291+ `OverrideNamedEngramEntries=...` lines).
//! - UE4 array-mutation prefixes: `+Key=Val` (add unique), `-Key=Val` (remove matching),
//!   `.Key=Val` (append duplicate), `!Key=ClearArray` (clear prior entries for `Key`).
//! - Nested parenthesized struct/list values `(...)` and `((...),(...))` with quoted strings.
//! - Exact stock engram override matching (`UPrimalEngramEntry::GetRequiredLevel`,
//!   `GetRequiredEngramPoints`, `UseEngramRequirementSets`, `AShooterGameState::IsEngramClassHidden`):
//!   `RemoveEngramBlueprintClasses` hides first; then `OverrideEngramEntries` resolves by first
//!   matching index in `EngramBlueprintEntries` order (first match wins, identical to stock's
//!   linear scan).

use std::collections::{HashMap, HashSet};
use std::mem::size_of;

/// Dense fast-path limit for O(1) engram index lookup (matches `cpufix/engrams.rs`).
const DENSE_ENGRAM_LIMIT: usize = 8192;

/// UE4 INI line operation prefix (`+`, `-`, `.`, `!`, or plain).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IniOp {
    Set,
    AddUnique,
    Remove,
    AddDuplicate,
    Clear,
}

/// One raw entry inside an INI section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IniEntry {
    pub op: IniOp,
    pub key: String,
    pub value: String,
}

/// One `[Section]` preserving entry order and repeated keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IniSection {
    pub name: String,
    pub entries: Vec<IniEntry>,
}

impl IniSection {
    pub fn get_last(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.key.eq_ignore_ascii_case(key))
            .map(|e| e.value.as_str())
    }

    pub fn get_all<'a>(&'a self, key: &'a str) -> Vec<&'a str> {
        self.entries
            .iter()
            .filter(|e| e.key.eq_ignore_ascii_case(key))
            .map(|e| e.value.as_str())
            .collect()
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get_last(key).and_then(parse_ini_bool)
    }

    pub fn get_f32(&self, key: &str) -> Option<f32> {
        self.get_last(key).and_then(|s| s.trim().parse::<f32>().ok())
    }

    pub fn get_i32(&self, key: &str) -> Option<i32> {
        self.get_last(key).and_then(|s| s.trim().parse::<i32>().ok())
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        self.get_last(key).and_then(|s| s.trim().parse::<u32>().ok())
    }

    /// Evaluates indexed array keys like `PerLevelStatsMultiplier_DinoTamed[0]=1.5`.
    pub fn get_indexed_f32<const N: usize>(&self, prefix: &str) -> [Option<f32>; N] {
        let mut out = [None; N];
        for e in &self.entries {
            if let Some((base, rest)) = e.key.split_once('[')
                && base.eq_ignore_ascii_case(prefix)
                && let Some(idx_str) = rest.strip_suffix(']')
                && let Ok(idx) = idx_str.trim().parse::<usize>()
                && idx < N
                && let Ok(val) = e.value.trim().parse::<f32>()
            {
                out[idx] = Some(val);
            }
        }
        out
    }

    fn apply_entry(&mut self, entry: IniEntry) {
        match entry.op {
            IniOp::Clear => {
                self.entries.retain(|e| !e.key.eq_ignore_ascii_case(&entry.key));
            }
            IniOp::Remove => {
                self.entries.retain(|e| {
                    !(e.key.eq_ignore_ascii_case(&entry.key)
                        && e.value.eq_ignore_ascii_case(&entry.value))
                });
            }
            IniOp::AddUnique => {
                let exists = self.entries.iter().any(|e| {
                    e.key.eq_ignore_ascii_case(&entry.key)
                        && e.value.eq_ignore_ascii_case(&entry.value)
                });
                if !exists {
                    self.entries.push(IniEntry { op: IniOp::Set, ..entry });
                }
            }
            IniOp::Set | IniOp::AddDuplicate => {
                self.entries.push(entry);
            }
        }
    }
}

/// Parsed UE4/ARK INI file preserving section order and repeated keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IniDocument {
    sections: Vec<IniSection>,
    index: HashMap<String, usize>,
}

impl IniDocument {
    pub fn parse(text: &str) -> Self {
        let mut doc = Self::default();
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut current_idx: Option<usize> = None;

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
                let sec_name = line[1..line.len() - 1].trim();
                current_idx = Some(doc.ensure_section(sec_name));
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else { continue };
            let raw_key = raw_key.trim();
            if raw_key.is_empty() {
                continue;
            }
            let (op, key) = match raw_key.as_bytes()[0] {
                b'+' => (IniOp::AddUnique, raw_key[1..].trim()),
                b'-' => (IniOp::Remove, raw_key[1..].trim()),
                b'.' => (IniOp::AddDuplicate, raw_key[1..].trim()),
                b'!' => (IniOp::Clear, raw_key[1..].trim()),
                _ => (IniOp::Set, raw_key),
            };
            if key.is_empty() {
                continue;
            }
            let value = raw_val.trim().to_string();
            let sec_idx = match current_idx {
                Some(i) => i,
                None => {
                    let i = doc.ensure_section("");
                    current_idx = Some(i);
                    i
                }
            };
            doc.sections[sec_idx].apply_entry(IniEntry {
                op,
                key: key.to_string(),
                value,
            });
        }
        doc
    }

    fn ensure_section(&mut self, name: &str) -> usize {
        let lower = name.to_ascii_lowercase();
        if let Some(&idx) = self.index.get(&lower) {
            return idx;
        }
        let idx = self.sections.len();
        self.sections.push(IniSection {
            name: name.to_string(),
            entries: Vec::new(),
        });
        self.index.insert(lower, idx);
        idx
    }

    pub fn section(&self, name: &str) -> Option<&IniSection> {
        self.index.get(&name.to_ascii_lowercase()).map(|&i| &self.sections[i])
    }

    pub fn sections(&self) -> &[IniSection] {
        &self.sections
    }

    pub fn get_last(&self, section: &str, key: &str) -> Option<&str> {
        self.section(section)?.get_last(key)
    }

    pub fn get_all<'a>(&'a self, section: &str, key: &'a str) -> Vec<&'a str> {
        self.section(section).map_or_else(Vec::new, |s| s.get_all(key))
    }

    /// Layers `overlay` onto `self` using UE4 array/scalar merge semantics.
    pub fn merge(&mut self, overlay: &IniDocument) {
        for sec in &overlay.sections {
            let idx = self.ensure_section(&sec.name);
            for entry in &sec.entries {
                self.sections[idx].apply_entry(entry.clone());
            }
        }
    }

    /// Renders this INI back to text, preserving section order and repeated keys.
    pub fn to_ini_string(&self) -> String {
        let mut out = String::new();
        for (i, sec) in self.sections.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            if !sec.name.is_empty() {
                out.push('[');
                out.push_str(&sec.name);
                out.push_str("]\n");
            }
            for e in &sec.entries {
                match e.op {
                    IniOp::Set => {}
                    IniOp::AddUnique => out.push('+'),
                    IniOp::Remove => out.push('-'),
                    IniOp::AddDuplicate => out.push('.'),
                    IniOp::Clear => out.push('!'),
                }
                out.push_str(&e.key);
                out.push('=');
                out.push_str(&e.value);
                out.push('\n');
            }
        }
        out
    }

    pub fn total_entries(&self) -> usize {
        self.sections.iter().map(|s| s.entries.len()).sum()
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.sections
            .iter()
            .map(|s| {
                size_of::<IniSection>()
                    + s.name.capacity()
                    + s.entries
                        .iter()
                        .map(|e| size_of::<IniEntry>() + e.key.capacity() + e.value.capacity())
                        .sum::<usize>()
            })
            .sum::<usize>()
            + self.index.capacity() * (size_of::<String>() + size_of::<usize>() + 8)
    }
}

/// Parses UE4 boolean INI values (`true`/`false`, `1`/`0`, `yes`/`no`, case-insensitive).
pub fn parse_ini_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Strips surrounding double quotes and unescapes `\"` / `\\` inside a UE4 INI string literal.
pub fn unquote_ue_string(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\'
                && let Some(next) = chars.next()
            {
                out.push(next);
            } else {
                out.push(c);
            }
        }
        out
    } else {
        t.to_string()
    }
}

/// Splits a comma-separated list at depth 0 (ignoring commas inside `(...)` or `"..."`).
pub fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut in_quotes = false;
    let mut escaped = false;

    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            b',' if depth == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() || !parts.is_empty() {
        parts.push(tail);
    }
    parts
}

/// Parses a UE4 parenthesized struct `(FieldA=ValA,FieldB="ValB",Nested=(...))` into `(key, raw_val)` pairs.
pub fn parse_ue_struct_fields(raw: &str) -> Result<Vec<(String, String)>, String> {
    let t = raw.trim();
    let inner = t
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| format!("expected parenthesized UE struct, got: {t}"))?;
    let mut out = Vec::new();
    for part in split_top_level_commas(inner) {
        if part.is_empty() {
            continue;
        }
        let Some((k, v)) = part.split_once('=') else {
            return Err(format!("expected Key=Value inside UE struct, got: {part}"));
        };
        out.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(out)
}

/// Parses a UE4 parenthesized array `((...),(...))` into its top-level element strings.
pub fn parse_ue_tuple_array(raw: &str) -> Result<Vec<String>, String> {
    let t = raw.trim();
    let inner = t
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| format!("expected parenthesized UE array, got: {t}"))?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(split_top_level_commas(inner)
        .into_iter()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect())
}

fn find_field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Parsed `OverrideEngramEntries` or `OverrideNamedEngramEntries` line from `Game.ini`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngramOverride {
    /// Set for `OverrideNamedEngramEntries=(EngramClassName="...",...)`.
    pub engram_class_name: Option<String>,
    /// Set for `OverrideEngramEntries=(EngramIndex=42,...)`.
    pub engram_index: Option<i32>,
    /// Whether the engram is hidden (`EngramHidden=true`).
    pub engram_hidden: Option<bool>,
    /// Overridden engram point cost (`EngramPointsCost=...`).
    pub engram_points_cost: Option<i32>,
    /// Overridden minimum character level (`EngramLevelRequirement=...`).
    pub engram_level_requirement: Option<i32>,
    /// Whether prerequisites are removed (`RemoveEngramPreReq=true`).
    pub remove_engram_pre_req: Option<bool>,
}

impl EngramOverride {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let engram_class_name = find_field(&fields, "EngramClassName")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty());
        let engram_index = find_field(&fields, "EngramIndex").and_then(|v| v.parse::<i32>().ok());
        let engram_hidden = find_field(&fields, "EngramHidden").and_then(parse_ini_bool);
        let engram_points_cost =
            find_field(&fields, "EngramPointsCost").and_then(|v| v.parse::<i32>().ok());
        let engram_level_requirement =
            find_field(&fields, "EngramLevelRequirement").and_then(|v| v.parse::<i32>().ok());
        let remove_engram_pre_req =
            find_field(&fields, "RemoveEngramPreReq").and_then(parse_ini_bool);
        if engram_class_name.is_none() && engram_index.is_none() {
            return Err(format!("engram override missing EngramClassName and EngramIndex: {raw}"));
        }
        Ok(Self {
            engram_class_name,
            engram_index,
            engram_hidden,
            engram_points_cost,
            engram_level_requirement,
            remove_engram_pre_req,
        })
    }
}

/// Parsed `EngramEntryAutoUnlocks=(EngramClassName="...",LevelToAutoUnlock=...)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngramAutoUnlock {
    pub engram_class_name: String,
    pub level_to_auto_unlock: i32,
}

impl EngramAutoUnlock {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let engram_class_name = find_field(&fields, "EngramClassName")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("EngramEntryAutoUnlocks missing EngramClassName: {raw}"))?;
        let level_to_auto_unlock = find_field(&fields, "LevelToAutoUnlock")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        Ok(Self { engram_class_name, level_to_auto_unlock })
    }
}

/// One resource requirement inside `ConfigOverrideItemCraftingCosts`.
#[derive(Clone, Debug, PartialEq)]
pub struct CraftingResourceReq {
    pub resource_item_type_string: String,
    pub base_resource_requirement: f32,
    pub require_exact_resource_type: bool,
}

impl CraftingResourceReq {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let resource_item_type_string = find_field(&fields, "ResourceItemTypeString")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("crafting req missing ResourceItemTypeString: {raw}"))?;
        let base_resource_requirement = find_field(&fields, "BaseResourceRequirement")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(1.0);
        let require_exact_resource_type = find_field(&fields, "bCraftingRequireExactResourceType")
            .and_then(parse_ini_bool)
            .unwrap_or(false);
        Ok(Self {
            resource_item_type_string,
            base_resource_requirement,
            require_exact_resource_type,
        })
    }
}

/// Parsed `ConfigOverrideItemCraftingCosts=(ItemClassString="...",BaseCraftingResourceRequirements=(...))`.
#[derive(Clone, Debug, PartialEq)]
pub struct CraftingCostOverride {
    pub item_class_string: String,
    pub requirements: Vec<CraftingResourceReq>,
}

impl CraftingCostOverride {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let item_class_string = find_field(&fields, "ItemClassString")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("ConfigOverrideItemCraftingCosts missing ItemClassString: {raw}"))?;
        let mut requirements = Vec::new();
        if let Some(arr_raw) = find_field(&fields, "BaseCraftingResourceRequirements") {
            for elem in parse_ue_tuple_array(arr_raw)? {
                requirements.push(CraftingResourceReq::parse(&elem)?);
            }
        }
        Ok(Self { item_class_string, requirements })
    }
}

/// Parsed `NPCReplacements=(FromClassName="...",ToClassName="...")`.
/// Empty `to_class_name` means the NPC spawn is disabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NpcReplacement {
    pub from_class_name: String,
    pub to_class_name: String,
}

impl NpcReplacement {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let from_class_name = find_field(&fields, "FromClassName")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("NPCReplacements missing FromClassName: {raw}"))?;
        let to_class_name = find_field(&fields, "ToClassName")
            .map(unquote_ue_string)
            .unwrap_or_default();
        Ok(Self { from_class_name, to_class_name })
    }
}

/// Parsed `DinoSpawnWeightMultipliers=(DinoNameTag="...",SpawnWeightMultiplier=...)`.
#[derive(Clone, Debug, PartialEq)]
pub struct DinoSpawnWeightMultiplier {
    pub dino_name_tag: String,
    pub spawn_weight_multiplier: f32,
    pub override_spawn_limit_percentage: bool,
    pub spawn_limit_percentage: f32,
}

impl DinoSpawnWeightMultiplier {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let dino_name_tag = find_field(&fields, "DinoNameTag")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("DinoSpawnWeightMultipliers missing DinoNameTag: {raw}"))?;
        let spawn_weight_multiplier = find_field(&fields, "SpawnWeightMultiplier")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(1.0);
        let override_spawn_limit_percentage = find_field(&fields, "OverrideSpawnLimitPercentage")
            .and_then(parse_ini_bool)
            .unwrap_or(false);
        let spawn_limit_percentage = find_field(&fields, "SpawnLimitPercentage")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(1.0);
        Ok(Self {
            dino_name_tag,
            spawn_weight_multiplier,
            override_spawn_limit_percentage,
            spawn_limit_percentage,
        })
    }
}

/// Parsed `HarvestResourceItemAmountClassMultipliers=(ClassName="...",Multiplier=...)`.
#[derive(Clone, Debug, PartialEq)]
pub struct HarvestResourceMultiplier {
    pub class_name: String,
    pub multiplier: f32,
}

impl HarvestResourceMultiplier {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let class_name = find_field(&fields, "ClassName")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("HarvestResourceItemAmountClassMultipliers missing ClassName: {raw}"))?;
        let multiplier = find_field(&fields, "Multiplier")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(1.0);
        Ok(Self { class_name, multiplier })
    }
}

/// Parsed `ConfigOverrideItemMaxQuantity=(ItemClassString="...",Quantity=(MaxItemQuantity=...,bIgnoreMultiplier=...))`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemMaxQuantityOverride {
    pub item_class_string: String,
    pub max_item_quantity: i32,
    pub ignore_multiplier: bool,
}

impl ItemMaxQuantityOverride {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let item_class_string = find_field(&fields, "ItemClassString")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("ConfigOverrideItemMaxQuantity missing ItemClassString: {raw}"))?;
        let qty_raw = find_field(&fields, "Quantity")
            .ok_or_else(|| format!("ConfigOverrideItemMaxQuantity missing Quantity: {raw}"))?;
        let qfields = parse_ue_struct_fields(qty_raw)?;
        let max_item_quantity = find_field(&qfields, "MaxItemQuantity")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(1);
        let ignore_multiplier = find_field(&qfields, "bIgnoreMultiplier")
            .and_then(parse_ini_bool)
            .unwrap_or(false);
        Ok(Self { item_class_string, max_item_quantity, ignore_multiplier })
    }
}

/// One NPC spawn entry inside `ConfigOverrideNPCSpawnEntriesContainer` /
/// `ConfigAddNPCSpawnEntriesContainer` / `ConfigSubtractNPCSpawnEntriesContainer`
/// (`FConfigNPCSpawnEntry`, verified against `ANPCZoneManager::BeginPlay` @ `0x1403ab160`).
#[derive(Clone, Debug, PartialEq)]
pub struct NpcSpawnEntryConfig {
    pub an_entry_name: String,
    pub entry_weight: f32,
    pub npcs_to_spawn_strings: Vec<String>,
    pub npcs_to_spawn_percentage_chance: Vec<f32>,
}

impl NpcSpawnEntryConfig {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let an_entry_name = find_field(&fields, "AnEntryName")
            .map(unquote_ue_string)
            .unwrap_or_default();
        let entry_weight = find_field(&fields, "EntryWeight")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(1.0);
        let mut npcs_to_spawn_strings = Vec::new();
        if let Some(arr_raw) = find_field(&fields, "NPCsToSpawnStrings") {
            for elem in parse_ue_tuple_array(arr_raw)? {
                let s = unquote_ue_string(&elem);
                if !s.is_empty() {
                    npcs_to_spawn_strings.push(s);
                }
            }
        }
        let mut npcs_to_spawn_percentage_chance = Vec::new();
        if let Some(arr_raw) = find_field(&fields, "NPCsToSpawnPercentageChance") {
            for elem in parse_ue_tuple_array(arr_raw)? {
                if let Ok(v) = elem.trim().parse::<f32>() {
                    npcs_to_spawn_percentage_chance.push(v);
                }
            }
        }
        Ok(Self {
            an_entry_name,
            entry_weight,
            npcs_to_spawn_strings,
            npcs_to_spawn_percentage_chance,
        })
    }
}

/// One NPC spawn limit inside `FConfigNPCSpawnEntriesContainer`.
#[derive(Clone, Debug, PartialEq)]
pub struct NpcSpawnLimitConfig {
    pub npc_class_string: String,
    pub max_percentage_of_desired_num_to_allow: f32,
}

impl NpcSpawnLimitConfig {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let npc_class_string = find_field(&fields, "NPCClassString")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("NPCSpawnLimits entry missing NPCClassString: {raw}"))?;
        let max_percentage_of_desired_num_to_allow =
            find_field(&fields, "MaxPercentageOfDesiredNumToAllow")
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(1.0);
        Ok(Self { npc_class_string, max_percentage_of_desired_num_to_allow })
    }
}

/// Parsed `ConfigOverrideNPCSpawnEntriesContainer` / `ConfigAddNPCSpawnEntriesContainer` /
/// `ConfigSubtractNPCSpawnEntriesContainer` entry (`FConfigNPCSpawnEntriesContainer`).
#[derive(Clone, Debug, PartialEq)]
pub struct NpcSpawnEntriesContainerConfig {
    pub container_class_string: String,
    pub npc_spawn_entries: Vec<NpcSpawnEntryConfig>,
    pub npc_spawn_limits: Vec<NpcSpawnLimitConfig>,
}

impl NpcSpawnEntriesContainerConfig {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let fields = parse_ue_struct_fields(raw)?;
        let container_class_string = find_field(&fields, "NPCSpawnEntriesContainerClassString")
            .map(unquote_ue_string)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!("NPCSpawnEntriesContainer config missing NPCSpawnEntriesContainerClassString: {raw}")
            })?;
        let mut npc_spawn_entries = Vec::new();
        if let Some(arr_raw) = find_field(&fields, "NPCSpawnEntries") {
            for elem in parse_ue_tuple_array(arr_raw)? {
                npc_spawn_entries.push(NpcSpawnEntryConfig::parse(&elem)?);
            }
        }
        let mut npc_spawn_limits = Vec::new();
        if let Some(arr_raw) = find_field(&fields, "NPCSpawnLimits") {
            for elem in parse_ue_tuple_array(arr_raw)? {
                npc_spawn_limits.push(NpcSpawnLimitConfig::parse(&elem)?);
            }
        }
        Ok(Self { container_class_string, npc_spawn_entries, npc_spawn_limits })
    }
}

/// Stock `AShooterGameMode` constructor (`0x140c8a090`) default per-level stat multipliers for
/// `PerLevelStatsMultiplier_DinoTamed` (indices 0=Health, 8=MeleeDamage; others 1.0).
pub const DEFAULT_DINO_TAMED_STAT_MULTIPLIERS: [f32; 12] = [
    0.2, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.17, 1.0, 1.0, 1.0,
];
/// Stock `AShooterGameMode` constructor (`0x140c8a090`) default `PerLevelStatsMultiplier_DinoTamed_Add`.
pub const DEFAULT_DINO_TAMED_ADD_STAT_MULTIPLIERS: [f32; 12] = [
    0.14, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.14, 1.0, 1.0, 1.0,
];
/// Stock `AShooterGameMode` constructor (`0x140c8a090`) default `PerLevelStatsMultiplier_DinoTamed_Affinity`.
pub const DEFAULT_DINO_TAMED_AFFINITY_STAT_MULTIPLIERS: [f32; 12] = [
    0.44, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.44, 1.0, 1.0, 1.0,
];
/// Stock `AShooterGameMode::SingleplayerSettingsCorpseLifespanMultiplier` (`0x140c8a090`).
pub const SINGLEPLAYER_CORPSE_LIFESPAN_MULTIPLIER: f32 = 6.0;

/// Typed cluster transfer configuration (from `GameUserSettings.ini` + CLI overrides).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClusterConfig {
    pub cluster_id: Option<String>,
    pub cluster_dir_override: Option<String>,
    pub no_tribute_downloads: bool,
    pub prevent_download_survivors: bool,
    pub prevent_download_items: bool,
    pub prevent_download_dinos: bool,
    pub prevent_upload_survivors: bool,
    pub prevent_upload_items: bool,
    pub prevent_upload_dinos: bool,
    pub cross_ark_allow_foreign_dino_downloads: bool,
}

/// Typed `GameUserSettings.ini` model (`[ServerSettings]`, `[SessionSettings]`, `[/Script/Engine.GameSession]`).
#[derive(Clone, Debug, PartialEq)]
pub struct GameUserSettings {
    pub active_mods: Vec<u64>,
    pub active_map_mod: Option<u64>,
    pub active_total_conversion: Option<u64>,
    pub session_name: String,
    pub server_password: String,
    pub server_admin_password: String,
    pub max_players: u32,
    pub server_pve: bool,
    pub server_hardcore: bool,
    pub server_crosshair: bool,
    pub show_map_player_location: bool,
    pub allow_third_person_player: bool,
    pub allow_cave_building_pve: bool,
    pub allow_flyer_carry_pve: bool,
    pub allow_anyone_baby_imprint_cuddle: bool,
    pub allow_integrated_splus_structures: bool,
    pub admin_logging: bool,
    pub difficulty_offset: f32,
    pub override_official_difficulty: Option<f32>,
    pub xp_multiplier: f32,
    pub taming_speed_multiplier: f32,
    pub harvest_amount_multiplier: f32,
    pub harvest_health_multiplier: f32,
    pub resources_respawn_period_multiplier: f32,
    pub day_cycle_speed_scale: f32,
    pub day_time_speed_scale: f32,
    pub night_time_speed_scale: f32,
    pub dino_count_multiplier: f32,
    pub item_stack_size_multiplier: f32,
    pub global_spoiling_time_multiplier: f32,
    pub global_item_decomposition_time_multiplier: f32,
    pub global_corpse_decomposition_time_multiplier: f32,
    pub auto_save_period_minutes: f32,
    pub kick_idle_players_period: f32,
    pub max_structures_in_range: u32,
    pub cluster: ClusterConfig,
    /// Raw document preserved for mod-specific sections (`[StructuresPlus]`, `[DinoStorage2]`, etc.).
    pub raw: IniDocument,
}

impl Default for GameUserSettings {
    fn default() -> Self {
        Self {
            active_mods: Vec::new(),
            active_map_mod: None,
            active_total_conversion: None,
            session_name: "ARK".into(),
            server_password: String::new(),
            server_admin_password: String::new(),
            max_players: 70,
            server_pve: false,
            server_hardcore: false,
            server_crosshair: true,
            show_map_player_location: false,
            allow_third_person_player: false,
            allow_cave_building_pve: false,
            allow_flyer_carry_pve: false,
            allow_anyone_baby_imprint_cuddle: false,
            allow_integrated_splus_structures: true,
            admin_logging: false,
            difficulty_offset: 0.2,
            override_official_difficulty: None,
            xp_multiplier: 1.0,
            taming_speed_multiplier: 1.0,
            harvest_amount_multiplier: 1.0,
            harvest_health_multiplier: 1.0,
            resources_respawn_period_multiplier: 1.0,
            day_cycle_speed_scale: 1.0,
            day_time_speed_scale: 1.0,
            night_time_speed_scale: 1.0,
            dino_count_multiplier: 1.0,
            item_stack_size_multiplier: 1.0,
            global_spoiling_time_multiplier: 1.0,
            global_item_decomposition_time_multiplier: 1.0,
            global_corpse_decomposition_time_multiplier: 1.0,
            auto_save_period_minutes: 15.0,
            kick_idle_players_period: 3600.0,
            max_structures_in_range: 10500,
            cluster: ClusterConfig::default(),
            raw: IniDocument::default(),
        }
    }
}

impl GameUserSettings {
    pub fn from_ini(text: &str) -> Self {
        Self::from_document(IniDocument::parse(text))
    }

    pub fn from_document(raw: IniDocument) -> Self {
        let mut cfg = Self::default();
        if let Some(ss) = raw.section("ServerSettings") {
            if let Some(mods) = ss.get_last("ActiveMods") {
                cfg.active_mods = parse_mod_id_list(mods);
            }
            cfg.active_map_mod = ss.get_last("ActiveMapMod").and_then(|s| s.trim().parse().ok());
            cfg.active_total_conversion =
                ss.get_last("ActiveTotalConversion").and_then(|s| s.trim().parse().ok());
            if let Some(v) = ss.get_last("ServerPassword") {
                cfg.server_password = v.to_string();
            }
            if let Some(v) = ss.get_last("ServerAdminPassword") {
                cfg.server_admin_password = v.to_string();
            }
            if let Some(v) = ss.get_bool("ServerPVE") {
                cfg.server_pve = v;
            }
            if let Some(v) = ss.get_bool("ServerHardcore") {
                cfg.server_hardcore = v;
            }
            if let Some(v) = ss.get_bool("ServerCrosshair") {
                cfg.server_crosshair = v;
            }
            if let Some(v) = ss.get_bool("ShowMapPlayerLocation") {
                cfg.show_map_player_location = v;
            }
            if let Some(v) = ss.get_bool("AllowThirdPersonPlayer") {
                cfg.allow_third_person_player = v;
            }
            if let Some(v) = ss.get_bool("AllowCaveBuildingPvE") {
                cfg.allow_cave_building_pve = v;
            }
            if let Some(v) = ss.get_bool("AllowFlyerCarryPvE") {
                cfg.allow_flyer_carry_pve = v;
            }
            if let Some(v) = ss.get_bool("AllowAnyoneBabyImprintCuddle") {
                cfg.allow_anyone_baby_imprint_cuddle = v;
            }
            if let Some(v) = ss.get_bool("AllowIntegratedSPlusStructures")
                .or_else(|| ss.get_bool("bAllowIntegratedSPlusStructures"))
            {
                cfg.allow_integrated_splus_structures = v;
            }
            if let Some(v) = ss.get_bool("AdminLogging") {
                cfg.admin_logging = v;
            }
            if let Some(v) = ss.get_f32("DifficultyOffset") {
                cfg.difficulty_offset = v;
            }
            cfg.override_official_difficulty = ss.get_f32("OverrideOfficialDifficulty");
            if let Some(v) = ss.get_f32("XPMultiplier") {
                cfg.xp_multiplier = v;
            }
            if let Some(v) = ss.get_f32("TamingSpeedMultiplier") {
                cfg.taming_speed_multiplier = v;
            }
            if let Some(v) = ss.get_f32("HarvestAmountMultiplier") {
                cfg.harvest_amount_multiplier = v;
            }
            if let Some(v) = ss.get_f32("HarvestHealthMultiplier") {
                cfg.harvest_health_multiplier = v;
            }
            if let Some(v) = ss.get_f32("ResourcesRespawnPeriodMultiplier") {
                cfg.resources_respawn_period_multiplier = v;
            }
            if let Some(v) = ss.get_f32("DayCycleSpeedScale") {
                cfg.day_cycle_speed_scale = v;
            }
            if let Some(v) = ss.get_f32("DayTimeSpeedScale") {
                cfg.day_time_speed_scale = v;
            }
            if let Some(v) = ss.get_f32("NightTimeSpeedScale") {
                cfg.night_time_speed_scale = v;
            }
            if let Some(v) = ss.get_f32("DinoCountMultiplier") {
                cfg.dino_count_multiplier = v;
            }
            if let Some(v) = ss.get_f32("ItemStackSizeMultiplier") {
                cfg.item_stack_size_multiplier = v;
            }
            if let Some(v) = ss.get_f32("GlobalSpoilingTimeMultiplier") {
                cfg.global_spoiling_time_multiplier = v;
            }
            if let Some(v) = ss.get_f32("GlobalItemDecompositionTimeMultiplier") {
                cfg.global_item_decomposition_time_multiplier = v;
            }
            if let Some(v) = ss.get_f32("GlobalCorpseDecompositionTimeMultiplier") {
                cfg.global_corpse_decomposition_time_multiplier = v;
            }
            if let Some(v) = ss.get_f32("AutoSavePeriodMinutes") {
                cfg.auto_save_period_minutes = v;
            }
            if let Some(v) = ss.get_f32("KickIdlePlayersPeriod") {
                cfg.kick_idle_players_period = v;
            }
            if let Some(v) = ss
                .get_u32("NewMaxStructuresInRange")
                .or_else(|| ss.get_u32("TheMaxStructuresInRange"))
                .or_else(|| ss.get_u32("MaxStructuresInRange"))
            {
                cfg.max_structures_in_range = v;
            }

            cfg.cluster.cluster_id = ss
                .get_last("ClusterId")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            cfg.cluster.cluster_dir_override = ss
                .get_last("ClusterDirOverride")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(v) = ss.get_bool("NoTributeDownloads") {
                cfg.cluster.no_tribute_downloads = v;
                if v {
                    cfg.cluster.prevent_download_survivors = true;
                    cfg.cluster.prevent_download_items = true;
                    cfg.cluster.prevent_download_dinos = true;
                }
            }
            if let Some(v) = ss.get_bool("PreventDownloadSurvivors") {
                cfg.cluster.prevent_download_survivors = v;
            }
            if let Some(v) = ss.get_bool("PreventDownloadItems") {
                cfg.cluster.prevent_download_items = v;
            }
            if let Some(v) = ss.get_bool("PreventDownloadDinos") {
                cfg.cluster.prevent_download_dinos = v;
            }
            if let Some(v) = ss.get_bool("PreventUploadSurvivors") {
                cfg.cluster.prevent_upload_survivors = v;
            }
            if let Some(v) = ss.get_bool("PreventUploadItems") {
                cfg.cluster.prevent_upload_items = v;
            }
            if let Some(v) = ss.get_bool("PreventUploadDinos") {
                cfg.cluster.prevent_upload_dinos = v;
            }
            if let Some(v) = ss.get_bool("CrossARKAllowForeignDinoDownloads") {
                cfg.cluster.cross_ark_allow_foreign_dino_downloads = v;
            }
        }
        if let Some(sess) = raw.section("SessionSettings")
            && let Some(name) = sess.get_last("SessionName")
        {
            cfg.session_name = name.to_string();
        }
        if let Some(gs) = raw.section("/Script/Engine.GameSession")
            && let Some(max_p) = gs.get_u32("MaxPlayers")
        {
            cfg.max_players = max_p;
        }
        cfg.raw = raw;
        cfg
    }

    /// Reads a mod-specific INI section (e.g. `[StructuresPlus]`, `[DinoStorage2]`, `[Shiny]`).
    pub fn mod_section(&self, name: &str) -> Option<&IniSection> {
        self.raw.section(name)
    }

    /// Replicated `AShooterGameState::MaxStructuresInRange` computed by `AShooterGameMode::InitGameState`
    /// (`(TheMaxStructuresInRange as f32 * 1.5) as u32`, default `10500 * 1.5 = 15750`).
    #[inline]
    pub fn effective_game_state_max_structures_in_range(&self) -> u32 {
        (self.max_structures_in_range as f32 * 1.5) as u32
    }
}

/// Parses comma-separated Steam Workshop mod IDs (`ActiveMods=731604991,2016338122,...`).
pub fn parse_mod_id_list(s: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let t = part.trim();
        if let Ok(id) = t.parse::<u64>()
            && id != 0
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

/// Typed `Game.ini` model (`[/Script/ShooterGame.ShooterGameMode]`).
#[derive(Clone, Debug, PartialEq)]
pub struct GameIniConfig {
    pub override_engram_entries: Vec<EngramOverride>,
    pub engram_entry_auto_unlocks: Vec<EngramAutoUnlock>,
    pub crafting_cost_overrides: Vec<CraftingCostOverride>,
    pub npc_replacements: Vec<NpcReplacement>,
    pub dino_spawn_weight_multipliers: Vec<DinoSpawnWeightMultiplier>,
    pub harvest_resource_multipliers: Vec<HarvestResourceMultiplier>,
    pub item_max_quantity_overrides: Vec<ItemMaxQuantityOverride>,
    pub config_override_npc_spawn_entries_containers: Vec<NpcSpawnEntriesContainerConfig>,
    pub config_add_npc_spawn_entries_containers: Vec<NpcSpawnEntriesContainerConfig>,
    pub config_subtract_npc_spawn_entries_containers: Vec<NpcSpawnEntriesContainerConfig>,
    pub only_allow_specified_engrams: bool,
    pub auto_unlock_all_engrams: bool,
    pub use_singleplayer_settings: bool,
    pub allow_unlimited_respecs: bool,
    pub allow_raid_dino_feeding: bool,
    pub mating_interval_multiplier: f32,
    /// `AShooterGameMode::MatingSpeedMultiplier` (+0x2c30), ini `MatingSpeedMultiplier`.
    pub mating_speed_multiplier: f32,
    pub egg_hatch_speed_multiplier: f32,
    pub baby_mature_speed_multiplier: f32,
    pub baby_cuddle_interval_multiplier: f32,
    /// `AShooterGameMode::BabyImprintAmountMultiplier` (+0x2318), ini `BabyImprintAmountMultiplier`.
    pub baby_imprint_amount_multiplier: f32,
    /// `AShooterGameMode::BabyCuddleGracePeriodMultiplier` (+0x231c), ini `BabyCuddleGracePeriodMultiplier`.
    pub baby_cuddle_grace_period_multiplier: f32,
    /// `AShooterGameMode::BabyCuddleLoseImprintQualitySpeedMultiplier` (+0x2320).
    pub baby_cuddle_lose_imprint_quality_speed_multiplier: f32,
    pub baby_imprinting_stat_scale_multiplier: f32,
    pub crop_growth_speed_multiplier: f32,
    /// `AShooterGameMode::CropDecaySpeedMultiplier` (+0x0e84), ini `CropDecaySpeedMultiplier`.
    pub crop_decay_speed_multiplier: f32,
    pub lay_egg_interval_multiplier: f32,
    pub poop_interval_multiplier: f32,
    pub use_corpse_life_span_multiplier: f32,
    pub per_level_stats_multiplier_player: [Option<f32>; 12],
    pub per_level_stats_multiplier_dino_tamed: [Option<f32>; 12],
    pub per_level_stats_multiplier_dino_wild: [Option<f32>; 12],
    pub per_level_stats_multiplier_dino_tamed_add: [Option<f32>; 12],
    pub per_level_stats_multiplier_dino_tamed_affinity: [Option<f32>; 12],
    /// Fast O(1) lookup tables built from the repeated `Game.ini` arrays.
    crafting_by_item: HashMap<String, usize>,
    npc_replace_by_from: HashMap<String, usize>,
    spawn_weight_by_tag: HashMap<String, usize>,
    harvest_by_class: HashMap<String, usize>,
    max_qty_by_item: HashMap<String, usize>,
    pub parse_warnings: Vec<String>,
    pub raw: IniDocument,
}

impl Default for GameIniConfig {
    fn default() -> Self {
        Self {
            override_engram_entries: Vec::new(),
            engram_entry_auto_unlocks: Vec::new(),
            crafting_cost_overrides: Vec::new(),
            npc_replacements: Vec::new(),
            dino_spawn_weight_multipliers: Vec::new(),
            harvest_resource_multipliers: Vec::new(),
            item_max_quantity_overrides: Vec::new(),
            config_override_npc_spawn_entries_containers: Vec::new(),
            config_add_npc_spawn_entries_containers: Vec::new(),
            config_subtract_npc_spawn_entries_containers: Vec::new(),
            only_allow_specified_engrams: false,
            auto_unlock_all_engrams: false,
            use_singleplayer_settings: false,
            allow_unlimited_respecs: false,
            allow_raid_dino_feeding: false,
            mating_interval_multiplier: 1.0,
            mating_speed_multiplier: 1.0,
            egg_hatch_speed_multiplier: 1.0,
            baby_mature_speed_multiplier: 1.0,
            baby_cuddle_interval_multiplier: 1.0,
            baby_imprint_amount_multiplier: 1.0,
            baby_cuddle_grace_period_multiplier: 1.0,
            baby_cuddle_lose_imprint_quality_speed_multiplier: 1.0,
            baby_imprinting_stat_scale_multiplier: 1.0,
            crop_growth_speed_multiplier: 1.0,
            crop_decay_speed_multiplier: 1.0,
            lay_egg_interval_multiplier: 1.0,
            poop_interval_multiplier: 1.0,
            use_corpse_life_span_multiplier: 1.0,
            per_level_stats_multiplier_player: [None; 12],
            per_level_stats_multiplier_dino_tamed: [None; 12],
            per_level_stats_multiplier_dino_wild: [None; 12],
            per_level_stats_multiplier_dino_tamed_add: [None; 12],
            per_level_stats_multiplier_dino_tamed_affinity: [None; 12],
            crafting_by_item: HashMap::new(),
            npc_replace_by_from: HashMap::new(),
            spawn_weight_by_tag: HashMap::new(),
            harvest_by_class: HashMap::new(),
            max_qty_by_item: HashMap::new(),
            parse_warnings: Vec::new(),
            raw: IniDocument::default(),
        }
    }
}

impl GameIniConfig {
    pub fn from_ini(text: &str) -> Self {
        Self::from_document(IniDocument::parse(text))
    }

    pub fn from_document(raw: IniDocument) -> Self {
        let mut cfg = Self::default();
        if let Some(gm) = raw.section("/Script/ShooterGame.ShooterGameMode") {
            for e in &gm.entries {
                if e.key.eq_ignore_ascii_case("OverrideNamedEngramEntries")
                    || e.key.eq_ignore_ascii_case("OverrideEngramEntries")
                {
                    match EngramOverride::parse(&e.value) {
                        Ok(ov) => cfg.override_engram_entries.push(ov),
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("EngramEntryAutoUnlocks") {
                    match EngramAutoUnlock::parse(&e.value) {
                        Ok(au) => cfg.engram_entry_auto_unlocks.push(au),
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("ConfigOverrideItemCraftingCosts") {
                    match CraftingCostOverride::parse(&e.value) {
                        Ok(cc) => {
                            let idx = cfg.crafting_cost_overrides.len();
                            cfg.crafting_by_item
                                .insert(cc.item_class_string.to_ascii_lowercase(), idx);
                            cfg.crafting_cost_overrides.push(cc);
                        }
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("NPCReplacements") {
                    match NpcReplacement::parse(&e.value) {
                        Ok(nr) => {
                            let idx = cfg.npc_replacements.len();
                            cfg.npc_replace_by_from
                                .entry(nr.from_class_name.to_ascii_lowercase())
                                .or_insert(idx);
                            cfg.npc_replacements.push(nr);
                        }
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("DinoSpawnWeightMultipliers") {
                    match DinoSpawnWeightMultiplier::parse(&e.value) {
                        Ok(sw) => {
                            let idx = cfg.dino_spawn_weight_multipliers.len();
                            // Stock `AShooterGameMode::GetExtraDinoSpawnWeight` (0x140d24f20) scans
                            // linearly 0..N and returns on FIRST matching `DinoNameTag`.
                            cfg.spawn_weight_by_tag
                                .entry(sw.dino_name_tag.to_ascii_lowercase())
                                .or_insert(idx);
                            cfg.dino_spawn_weight_multipliers.push(sw);
                        }
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("HarvestResourceItemAmountClassMultipliers") {
                    match HarvestResourceMultiplier::parse(&e.value) {
                        Ok(hm) => {
                            let idx = cfg.harvest_resource_multipliers.len();
                            // Stock `AShooterGameMode::GetHarvestResourceItemAmountMultiplier`
                            // (0x140d25080) scans linearly 0..N and returns on FIRST match.
                            cfg.harvest_by_class
                                .entry(hm.class_name.to_ascii_lowercase())
                                .or_insert(idx);
                            cfg.harvest_resource_multipliers.push(hm);
                        }
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("ConfigOverrideItemMaxQuantity") {
                    match ItemMaxQuantityOverride::parse(&e.value) {
                        Ok(mq) => {
                            let idx = cfg.item_max_quantity_overrides.len();
                            cfg.max_qty_by_item
                                .insert(mq.item_class_string.to_ascii_lowercase(), idx);
                            cfg.item_max_quantity_overrides.push(mq);
                        }
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("ConfigOverrideNPCSpawnEntriesContainer") {
                    match NpcSpawnEntriesContainerConfig::parse(&e.value) {
                        Ok(c) => cfg.config_override_npc_spawn_entries_containers.push(c),
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("ConfigAddNPCSpawnEntriesContainer") {
                    match NpcSpawnEntriesContainerConfig::parse(&e.value) {
                        Ok(c) => cfg.config_add_npc_spawn_entries_containers.push(c),
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                } else if e.key.eq_ignore_ascii_case("ConfigSubtractNPCSpawnEntriesContainer") {
                    match NpcSpawnEntriesContainerConfig::parse(&e.value) {
                        Ok(c) => cfg.config_subtract_npc_spawn_entries_containers.push(c),
                        Err(err) => cfg.parse_warnings.push(err),
                    }
                }
            }

            if let Some(v) = gm.get_bool("bOnlyAllowSpecifiedEngrams") {
                cfg.only_allow_specified_engrams = v;
            }
            if let Some(v) = gm.get_bool("bAutoUnlockAllEngrams") {
                cfg.auto_unlock_all_engrams = v;
            }
            if let Some(v) = gm.get_bool("bUseSingleplayerSettings") {
                cfg.use_singleplayer_settings = v;
            }
            if let Some(v) = gm.get_bool("bAllowUnlimitedRespecs") {
                cfg.allow_unlimited_respecs = v;
            }
            if let Some(v) = gm.get_bool("AllowRaidDinoFeeding")
                .or_else(|| gm.get_bool("bAllowRaidDinoFeeding"))
            {
                cfg.allow_raid_dino_feeding = v;
            }
            if let Some(v) = gm.get_f32("MatingIntervalMultiplier") {
                cfg.mating_interval_multiplier = v;
            }
            if let Some(v) = gm.get_f32("MatingSpeedMultiplier") {
                cfg.mating_speed_multiplier = v;
            }
            if let Some(v) = gm.get_f32("BabyImprintAmountMultiplier") {
                cfg.baby_imprint_amount_multiplier = v;
            }
            if let Some(v) = gm.get_f32("BabyCuddleGracePeriodMultiplier") {
                cfg.baby_cuddle_grace_period_multiplier = v;
            }
            if let Some(v) = gm.get_f32("BabyCuddleLoseImprintQualitySpeedMultiplier") {
                cfg.baby_cuddle_lose_imprint_quality_speed_multiplier = v;
            }
            if let Some(v) = gm.get_f32("EggHatchSpeedMultiplier") {
                cfg.egg_hatch_speed_multiplier = v;
            }
            if let Some(v) = gm.get_f32("BabyMatureSpeedMultiplier") {
                cfg.baby_mature_speed_multiplier = v;
            }
            if let Some(v) = gm.get_f32("BabyCuddleIntervalMultiplier") {
                cfg.baby_cuddle_interval_multiplier = v;
            }
            if let Some(v) = gm.get_f32("BabyImprintingStatScaleMultiplier") {
                cfg.baby_imprinting_stat_scale_multiplier = v;
            }
            if let Some(v) = gm.get_f32("CropGrowthSpeedMultiplier") {
                cfg.crop_growth_speed_multiplier = v;
            }
            if let Some(v) = gm.get_f32("CropDecaySpeedMultiplier") {
                cfg.crop_decay_speed_multiplier = v;
            }
            if let Some(v) = gm.get_f32("LayEggIntervalMultiplier") {
                cfg.lay_egg_interval_multiplier = v;
            }
            if let Some(v) = gm.get_f32("PoopIntervalMultiplier") {
                cfg.poop_interval_multiplier = v;
            }
            if let Some(v) = gm.get_f32("UseCorpseLifeSpanMultiplier") {
                cfg.use_corpse_life_span_multiplier = v;
            }

            cfg.per_level_stats_multiplier_player =
                gm.get_indexed_f32("PerLevelStatsMultiplier_Player");
            cfg.per_level_stats_multiplier_dino_tamed =
                gm.get_indexed_f32("PerLevelStatsMultiplier_DinoTamed");
            cfg.per_level_stats_multiplier_dino_wild =
                gm.get_indexed_f32("PerLevelStatsMultiplier_DinoWild");
            cfg.per_level_stats_multiplier_dino_tamed_add =
                gm.get_indexed_f32("PerLevelStatsMultiplier_DinoTamed_Add");
            cfg.per_level_stats_multiplier_dino_tamed_affinity =
                gm.get_indexed_f32("PerLevelStatsMultiplier_DinoTamed_Affinity");
        }
        cfg.raw = raw;
        cfg
    }

    /// O(1) lookup of crafting cost override by item class name (case-insensitive).
    pub fn crafting_cost(&self, item_class: &str) -> Option<&CraftingCostOverride> {
        let idx = *self.crafting_by_item.get(&item_class.to_ascii_lowercase())?;
        self.crafting_cost_overrides.get(idx)
    }

    /// O(1) NPC replacement lookup (`None` = disabled via `ToClassName=""`, `Some(cls)` = replacement or original).
    pub fn resolve_npc_replacement(&self, class_name: &str) -> Option<String> {
        if let Some(&idx) = self.npc_replace_by_from.get(&class_name.to_ascii_lowercase()) {
            let nr = &self.npc_replacements[idx];
            if nr.to_class_name.is_empty() {
                None
            } else {
                Some(nr.to_class_name.clone())
            }
        } else {
            Some(class_name.to_string())
        }
    }

    /// O(1) spawn weight override lookup by `DinoNameTag` (case-insensitive, first match wins;
    /// matches `AShooterGameMode::GetExtraDinoSpawnWeight` @ `0x140d24f20`).
    pub fn spawn_weight(&self, dino_name_tag: &str) -> Option<&DinoSpawnWeightMultiplier> {
        let idx = *self.spawn_weight_by_tag.get(&dino_name_tag.to_ascii_lowercase())?;
        self.dino_spawn_weight_multipliers.get(idx)
    }

    /// Stock `AShooterGameMode::GetExtraDinoSpawnWeight` (`0x140d24f20`): first matching tag's
    /// `SpawnWeightMultiplier`, or `1.0` when absent.
    pub fn extra_dino_spawn_weight(&self, dino_name_tag: &str) -> f32 {
        self.spawn_weight(dino_name_tag)
            .map_or(1.0, |s| s.spawn_weight_multiplier)
    }

    /// Stock `AShooterGameMode::ModifyNPCSpawnLimits` (`0x140d24d80`): scans
    /// `DinoSpawnWeightMultipliers` from `0..N` for the FIRST entry matching `dino_name_tag`
    /// (case-insensitive) whose `override_spawn_limit_percentage == true`, skipping earlier entries
    /// for the same tag where `override_spawn_limit_percentage == false`.
    pub fn modify_npc_spawn_limit(&self, dino_name_tag: &str, default_limit: f32) -> f32 {
        for sw in &self.dino_spawn_weight_multipliers {
            if sw.override_spawn_limit_percentage
                && sw.dino_name_tag.eq_ignore_ascii_case(dino_name_tag)
            {
                return sw.spawn_limit_percentage;
            }
        }
        default_limit
    }

    /// O(1) harvest resource multiplier lookup by item class name (defaults to 1.0, first match wins;
    /// matches `AShooterGameMode::GetHarvestResourceItemAmountMultiplier` @ `0x140d25080`).
    pub fn harvest_multiplier(&self, class_name: &str) -> f32 {
        self.harvest_by_class
            .get(&class_name.to_ascii_lowercase())
            .and_then(|&idx| self.harvest_resource_multipliers.get(idx))
            .map_or(1.0, |h| h.multiplier)
    }

    /// O(1) item stack max quantity override lookup.
    pub fn item_max_quantity(&self, item_class: &str) -> Option<&ItemMaxQuantityOverride> {
        let idx = *self.max_qty_by_item.get(&item_class.to_ascii_lowercase())?;
        self.item_max_quantity_overrides.get(idx)
    }

    /// Applies stock `ANPCZoneManager::BeginPlay` (`0x1403ab160`) container modification precedence for
    /// `container_class`:
    /// 1. `ConfigOverrideNPCSpawnEntriesContainer`: first case-insensitive substring match replaces
    ///    both entries and limits (`break`).
    /// 2. `pgd_additions` (`CoreNPCSpawnEntriesContainerAdditions`): all matching additions append
    ///    entries and limits (exact or substring when pattern length >= 2).
    /// 3. `ConfigSubtractNPCSpawnEntriesContainer`: ALL case-insensitive substring matches remove
    ///    entries containing a subtracted class name (case-insensitive) and matching limits.
    /// 4. `ConfigAddNPCSpawnEntriesContainer`: first case-insensitive substring match appends
    ///    entries and limits (`break`).
    pub fn resolve_npc_spawn_container(
        &self,
        container_class: &str,
        base_entries: &[NpcSpawnEntryConfig],
        base_limits: &[NpcSpawnLimitConfig],
        pgd_additions: &[NpcSpawnEntriesContainerConfig],
    ) -> (Vec<NpcSpawnEntryConfig>, Vec<NpcSpawnLimitConfig>) {
        let container_lower = container_class.to_ascii_lowercase();
        let mut entries = base_entries.to_vec();
        let mut limits = base_limits.to_vec();

        // 1. Override (first substring match wins and replaces base).
        for ov in &self.config_override_npc_spawn_entries_containers {
            if !ov.container_class_string.is_empty()
                && container_lower.contains(&ov.container_class_string.to_ascii_lowercase())
            {
                entries = ov.npc_spawn_entries.clone();
                limits = ov.npc_spawn_limits.clone();
                break;
            }
        }

        // 2. PGD CoreNPCSpawnEntriesContainerAdditions (all matching append).
        for add in pgd_additions {
            let pat = add.container_class_string.to_ascii_lowercase();
            let matches = if pat.len() >= 2 {
                container_lower.contains(&pat)
            } else {
                !pat.is_empty() && container_lower == pat
            };
            if matches {
                entries.extend(add.npc_spawn_entries.iter().cloned());
                limits.extend(add.npc_spawn_limits.iter().cloned());
            }
        }

        // 3. Subtract (all substring matches apply).
        for sub in &self.config_subtract_npc_spawn_entries_containers {
            if !sub.container_class_string.is_empty()
                && container_lower.contains(&sub.container_class_string.to_ascii_lowercase())
            {
                let sub_classes: Vec<String> = sub
                    .npc_spawn_entries
                    .iter()
                    .flat_map(|e| e.npcs_to_spawn_strings.iter())
                    .map(|s| s.to_ascii_lowercase())
                    .collect();
                if !sub_classes.is_empty() {
                    entries.retain(|entry| {
                        !entry.npcs_to_spawn_strings.iter().any(|cls| {
                            let cl = cls.to_ascii_lowercase();
                            sub_classes.iter().any(|sc| sc == &cl)
                        })
                    });
                }
                let sub_limits: Vec<String> = sub
                    .npc_spawn_limits
                    .iter()
                    .map(|l| l.npc_class_string.to_ascii_lowercase())
                    .collect();
                if !sub_limits.is_empty() {
                    limits.retain(|lim| {
                        let ll = lim.npc_class_string.to_ascii_lowercase();
                        !sub_limits.iter().any(|sl| sl == &ll)
                    });
                }
            }
        }

        // 4. Add (first substring match appends).
        for add in &self.config_add_npc_spawn_entries_containers {
            if !add.container_class_string.is_empty()
                && container_lower.contains(&add.container_class_string.to_ascii_lowercase())
            {
                entries.extend(add.npc_spawn_entries.iter().cloned());
                limits.extend(add.npc_spawn_limits.iter().cloned());
                break;
            }
        }

        (entries, limits)
    }
}

/// Typed `Engine.ini` network timeout & tick-rate configuration (`[/Script/OnlineSubsystemUtils.IpNetDriver]`).
#[derive(Clone, Debug, PartialEq)]
pub struct EngineNetConfig {
    pub initial_connect_timeout: f32,
    pub connection_timeout: f32,
    pub net_server_max_tick_rate: u32,
    pub raw: IniDocument,
}

impl Default for EngineNetConfig {
    fn default() -> Self {
        Self {
            initial_connect_timeout: 300.0,
            connection_timeout: 300.0,
            net_server_max_tick_rate: 30,
            raw: IniDocument::default(),
        }
    }
}

impl EngineNetConfig {
    pub fn from_ini(text: &str) -> Self {
        let raw = IniDocument::parse(text);
        let mut cfg = Self::default();
        if let Some(sec) = raw.section("/Script/OnlineSubsystemUtils.IpNetDriver") {
            if let Some(v) = sec.get_f32("InitialConnectTimeout") {
                cfg.initial_connect_timeout = v;
            }
            if let Some(v) = sec.get_f32("ConnectionTimeout") {
                cfg.connection_timeout = v;
            }
            if let Some(v) = sec.get_u32("NetServerMaxTickRate") {
                cfg.net_server_max_tick_rate = v;
            }
        }
        cfg.raw = raw;
        cfg
    }
}

/// Combined server INI configuration bundle (`GameUserSettings.ini` + `Game.ini` + `Engine.ini`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerConfig {
    pub user_settings: GameUserSettings,
    pub game: GameIniConfig,
    pub engine: EngineNetConfig,
}

impl ServerConfig {
    pub fn from_ini_texts(gus: &str, game: &str, engine: Option<&str>) -> Self {
        Self {
            user_settings: GameUserSettings::from_ini(gus),
            game: GameIniConfig::from_ini(game),
            engine: engine.map(EngineNetConfig::from_ini).unwrap_or_default(),
        }
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.user_settings.raw.estimated_heap_bytes()
            + self.game.raw.estimated_heap_bytes()
            + self.engine.raw.estimated_heap_bytes()
            + self.game.override_engram_entries.capacity() * size_of::<EngramOverride>()
            + self.game.crafting_cost_overrides.capacity() * size_of::<CraftingCostOverride>()
    }

    /// Applies `AShooterGameMode::SingleplayerSetupValues` (`0x140cc46f0`) in-place:
    /// - When `bUseSingleplayerSettings == false`: appends an `OverrideNamedEngramEntries` rule
    ///   hiding `EngramEntry_TekATV_C`.
    /// - When `bUseSingleplayerSettings == true`: applies exact stock singleplayer multipliers
    ///   (taming 2.5x, mating 0.15x, egg hatch 9x, baby mature 35x, cuddle interval 0.17x,
    ///   crop growth 4x, corpse lifespan 6x, unlimited respecs, raid dino feeding, and DinoTamed /
    ///   DinoTamed_Add / DinoTamed_Affinity Health[0] & Melee[8] scalers relative to constructor
    ///   defaults).
    pub fn apply_singleplayer_setup_values(&mut self) {
        if !self.game.use_singleplayer_settings {
            self.game.override_engram_entries.push(EngramOverride {
                engram_class_name: Some("EngramEntry_TekATV_C".into()),
                engram_index: None,
                engram_hidden: Some(true),
                engram_points_cost: None,
                engram_level_requirement: None,
                remove_engram_pre_req: None,
            });
            return;
        }
        self.game.use_corpse_life_span_multiplier = SINGLEPLAYER_CORPSE_LIFESPAN_MULTIPLIER;
        self.game.allow_unlimited_respecs = true;
        self.game.allow_raid_dino_feeding = true;
        self.user_settings.taming_speed_multiplier *= 2.5;
        self.game.mating_interval_multiplier *= 0.15;
        self.game.egg_hatch_speed_multiplier *= 9.0;
        self.game.baby_mature_speed_multiplier *= 35.0;
        self.game.baby_cuddle_interval_multiplier *= 0.17;
        self.game.crop_growth_speed_multiplier *= 4.0;

        let scale_stat = |slot: &mut Option<f32>, default_val: f32, factor: f32| {
            *slot = Some(slot.unwrap_or(default_val) * factor);
        };
        scale_stat(
            &mut self.game.per_level_stats_multiplier_dino_tamed[0],
            DEFAULT_DINO_TAMED_STAT_MULTIPLIERS[0],
            2.125,
        );
        scale_stat(
            &mut self.game.per_level_stats_multiplier_dino_tamed[8],
            DEFAULT_DINO_TAMED_STAT_MULTIPLIERS[8],
            2.3529413,
        );
        scale_stat(
            &mut self.game.per_level_stats_multiplier_dino_tamed_add[0],
            DEFAULT_DINO_TAMED_ADD_STAT_MULTIPLIERS[0],
            3.5714285,
        );
        scale_stat(
            &mut self.game.per_level_stats_multiplier_dino_tamed_add[8],
            DEFAULT_DINO_TAMED_ADD_STAT_MULTIPLIERS[8],
            3.5714285,
        );
        scale_stat(
            &mut self.game.per_level_stats_multiplier_dino_tamed_affinity[0],
            DEFAULT_DINO_TAMED_AFFINITY_STAT_MULTIPLIERS[0],
            2.2727273,
        );
        scale_stat(
            &mut self.game.per_level_stats_multiplier_dino_tamed_affinity[8],
            DEFAULT_DINO_TAMED_AFFINITY_STAT_MULTIPLIERS[8],
            2.2727273,
        );
    }

    /// Stock `UPrimalItem::GetMaxItemQuantity` (`0x1407a8750`):
    /// - If `ConfigOverrideItemMaxQuantity` matches `item_class`: returns `max_item_quantity.max(1)`
    ///   when `ignore_multiplier` is set, else `floor(max_item_quantity * ItemStackSizeMultiplier).max(1)`.
    /// - Otherwise: items with `base_max_quantity < 2` are returned UNMULTIPLIED (non-stackable
    ///   items do not scale with `ItemStackSizeMultiplier`), while stackable items return
    ///   `floor(base_max_quantity * ItemStackSizeMultiplier).max(1)`.
    pub fn effective_max_item_quantity(&self, item_class: &str, base_max_quantity: i32) -> i32 {
        let mult = self.user_settings.item_stack_size_multiplier;
        if let Some(ov) = self.game.item_max_quantity(item_class) {
            if ov.ignore_multiplier {
                ov.max_item_quantity.max(1)
            } else {
                ((ov.max_item_quantity as f32 * mult).floor() as i32).max(1)
            }
        } else if base_max_quantity < 2 {
            base_max_quantity
        } else {
            ((base_max_quantity as f32 * mult).floor() as i32).max(1)
        }
    }
}

/// Resolved per-engram override values matching `FEngramEntryOverride` in ASE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedEngramOverride {
    pub engram_index: i32,
    pub hidden: bool,
    pub points_cost: Option<i32>,
    pub level_requirement: Option<i32>,
    pub remove_prereq: bool,
}

/// O(1) engram override resolver preserving exact stock `UPrimalEngramEntry` &
/// `AShooterGameState::IsEngramClassHidden` branch order and first-match-wins semantics.
#[derive(Clone, Debug, Default)]
pub struct EngramOverrideIndex {
    only_allow_specified: bool,
    removed_classes: HashSet<String>,
    class_to_index: HashMap<String, i32>,
    dense: Vec<Option<ResolvedEngramOverride>>,
    sparse: HashMap<i32, ResolvedEngramOverride>,
    /// Ordered lowercased patterns matching `FPrimalPersistentCharacterStatsStruct::GiveEngramsToPlayerState`
    /// (`0x140877a40`): first case-insensitive substring match wins (`FString::Find(..., IgnoreCase) != -1`).
    auto_unlock_rules: Vec<(String, i32)>,
}

impl EngramOverrideIndex {
    /// Compiles `overrides` against `engram_entries` (`UPrimalGameData::EngramBlueprintEntries` in
    /// index order) and `removed_classes` (`UPrimalGameData::RemoveEngramBlueprintClasses`).
    pub fn build(
        engram_entries: &[&str],
        removed_classes: &[&str],
        overrides: &[EngramOverride],
        auto_unlocks: &[EngramAutoUnlock],
        only_allow_specified: bool,
    ) -> Self {
        let mut class_to_index = HashMap::with_capacity(engram_entries.len());
        for (i, cls) in engram_entries.iter().enumerate() {
            // Stock `IsEngramClassHidden` matches the first entry in `EngramBlueprintEntries`.
            class_to_index
                .entry(cls.to_ascii_lowercase())
                .or_insert(i as i32);
        }
        let removed_set: HashSet<String> = removed_classes
            .iter()
            .map(|c| c.to_ascii_lowercase())
            .collect();

        let mut dense: Vec<Option<ResolvedEngramOverride>> = Vec::new();
        let mut sparse: HashMap<i32, ResolvedEngramOverride> = HashMap::new();

        // Stock `InitGame` resolves named overrides into `OverrideEngramEntries` in INI order,
        // and stock lookup loops `for j in 0..num` so the FIRST matching entry wins.
        for ov in overrides {
            let idx = if let Some(ref name) = ov.engram_class_name {
                let Some(&resolved) = class_to_index.get(&name.to_ascii_lowercase()) else {
                    continue;
                };
                resolved
            } else if let Some(i) = ov.engram_index {
                i
            } else {
                continue;
            };
            let resolved = ResolvedEngramOverride {
                engram_index: idx,
                hidden: ov.engram_hidden.unwrap_or(false),
                points_cost: ov.engram_points_cost,
                level_requirement: ov.engram_level_requirement,
                remove_prereq: ov.remove_engram_pre_req.unwrap_or(false),
            };
            if let Ok(u) = usize::try_from(idx)
                && u < DENSE_ENGRAM_LIMIT
            {
                if dense.len() <= u {
                    dense.resize(u + 1, None);
                }
                if dense[u].is_none() {
                    dense[u] = Some(resolved);
                }
            } else {
                sparse.entry(idx).or_insert(resolved);
            }
        }

        let auto_unlock_rules: Vec<(String, i32)> = auto_unlocks
            .iter()
            .filter(|au| !au.engram_class_name.is_empty())
            .map(|au| (au.engram_class_name.to_ascii_lowercase(), au.level_to_auto_unlock))
            .collect();

        Self {
            only_allow_specified,
            removed_classes: removed_set,
            class_to_index,
            dense,
            sparse,
            auto_unlock_rules,
        }
    }

    #[inline]
    pub fn lookup_index(&self, engram_index: i32) -> Option<ResolvedEngramOverride> {
        if let Ok(u) = usize::try_from(engram_index)
            && let Some(&slot) = self.dense.get(u)
        {
            return slot;
        }
        self.sparse.get(&engram_index).copied()
    }

    #[inline]
    pub fn index_of_class(&self, engram_class: &str) -> Option<i32> {
        self.class_to_index.get(&engram_class.to_ascii_lowercase()).copied()
    }

    /// Stock `AShooterGameState::IsEngramClassHidden` in O(1):
    /// 1. `RemoveEngramBlueprintClasses` -> hidden immediately.
    /// 2. Lookup first matching `OverrideEngramEntries` entry by `EngramBlueprintEntries` index.
    /// 3. If absent and `bOnlyAllowSpecifiedEngrams` is true -> hidden.
    #[inline]
    pub fn is_class_hidden(&self, engram_class: &str) -> bool {
        let lower = engram_class.to_ascii_lowercase();
        if self.removed_classes.contains(&lower) {
            return true;
        }
        let Some(&idx) = self.class_to_index.get(&lower) else {
            return self.only_allow_specified;
        };
        match self.lookup_index(idx) {
            Some(ov) => ov.hidden,
            None => self.only_allow_specified,
        }
    }

    /// Stock `UPrimalEngramEntry::GetRequiredLevel` in O(1).
    #[inline]
    pub fn required_level(&self, engram_index: i32, default_level: i32) -> i32 {
        self.lookup_index(engram_index)
            .and_then(|ov| ov.level_requirement)
            .unwrap_or(default_level)
    }

    /// Stock `UPrimalEngramEntry::GetRequiredEngramPoints` in O(1).
    #[inline]
    pub fn required_points(&self, engram_index: i32, default_points: i32) -> i32 {
        self.lookup_index(engram_index)
            .and_then(|ov| ov.points_cost)
            .unwrap_or(default_points)
    }

    /// Stock `UPrimalEngramEntry::UseEngramRequirementSets` in O(1).
    #[inline]
    pub fn use_requirement_sets(&self, engram_index: i32) -> bool {
        self.lookup_index(engram_index).is_none_or(|ov| !ov.remove_prereq)
    }

    /// Returns auto-unlock level if configured in `EngramEntryAutoUnlocks`.
    /// Matches `FPrimalPersistentCharacterStatsStruct::GiveEngramsToPlayerState` (`0x140877a40`):
    /// scans rules in INI order and returns the FIRST case-insensitive substring match.
    #[inline]
    pub fn auto_unlock_level(&self, engram_class: &str) -> Option<i32> {
        let lower = engram_class.to_ascii_lowercase();
        self.auto_unlock_rules
            .iter()
            .find(|(pat, _)| lower.contains(pat.as_str()))
            .map(|&(_, lvl)| lvl)
    }

    /// Stock `FPrimalPersistentCharacterStatsStruct::GiveEngramsToPlayerState` (`0x140877a40`)
    /// condition: `LevelToAutoUnlock <= ExtraCharacterLevel + 1` (1-based survivor level).
    #[inline]
    pub fn should_auto_unlock(&self, engram_class: &str, extra_character_level: i32) -> bool {
        self.auto_unlock_level(engram_class)
            .is_some_and(|req| req <= extra_character_level + 1)
    }

    /// Mirrors `UPrimalEngramEntry::ClearHiddenEngramRequirements`: drops hidden engrams from
    /// each engram's prerequisite sets so mod engrams depending on a hidden vanilla engram stay unlockable.
    pub fn clear_hidden_requirements(&self, prereq_sets: &mut [Vec<String>]) -> usize {
        let mut cleared = 0usize;
        for set in prereq_sets {
            let before = set.len();
            set.retain(|cls| !self.is_class_hidden(cls));
            cleared += before - set.len();
        }
        cleared
    }

    /// Exact `UPrimalEngramEntry::ClearHiddenEngramRequirements` (`0x140726450`): drops hidden
    /// engrams from each requirement set AND prunes any requirement set that becomes empty.
    pub fn prune_hidden_requirements(&self, prereq_sets: &mut Vec<Vec<String>>) -> usize {
        let cleared = self.clear_hidden_requirements(prereq_sets.as_mut_slice());
        prereq_sets.retain(|set| !set.is_empty());
        cleared
    }

    pub fn override_count(&self) -> usize {
        self.dense.iter().filter(|x| x.is_some()).count() + self.sparse.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_parser_preserves_repeated_keys_and_ue4_array_ops() {
        let src = "\u{feff}; comment\n[/Script/ShooterGame.ShooterGameMode]\r\n\
            OverrideNamedEngramEntries=(EngramClassName=\"EngramEntry_Torch_C\",EngramHidden=true)\r\n\
            OverrideNamedEngramEntries=(EngramClassName=\"EngramEntry_Bola_C\",EngramHidden=true,EngramPointsCost=0)\n\
            +Tags=Alpha\n\
            +Tags=Alpha\n\
            .Tags=Alpha\n\
            -Tags=Alpha\n\
            +Tags=Beta\n";
        let doc = IniDocument::parse(src);
        let engrams = doc.get_all("/script/shootergame.shootergamemode", "OverrideNamedEngramEntries");
        assert_eq!(engrams.len(), 2);
        let tags = doc.get_all("/Script/ShooterGame.ShooterGameMode", "Tags");
        assert_eq!(tags, vec!["Beta"]);
    }

    #[test]
    fn parses_complex_game_ini_and_game_user_settings() {
        let gus = r#"
[ServerSettings]
ActiveMods=731604991,2016338122,1609138312,1404697612,1428596566,1967741708,569786012,761535755
ServerPVE=True
DifficultyOffset=1.0
OverrideOfficialDifficulty=5.0
TamingSpeedMultiplier=5.0
HarvestAmountMultiplier=3.0
XPMultiplier=2.0
ClusterId=openark_cluster_01
ClusterDirOverride=/srv/ark/cluster
PreventDownloadDinos=False
AutoSavePeriodMinutes=15.0

[SessionSettings]
SessionName=OpenARK - The Island

[/Script/Engine.GameSession]
MaxPlayers=20

[StructuresPlus]
PullResourceRadius=10000
DisableAbilityToHideStructures=False
"#;
        let game = r#"
[/Script/ShooterGame.ShooterGameMode]
OverrideNamedEngramEntries=(EngramClassName="EngramEntry_Torch_C",EngramHidden=true,EngramPointsCost=0,EngramLevelRequirement=1,RemoveEngramPreReq=true)
OverrideNamedEngramEntries=(EngramClassName="EngramEntry_Torch_C",EngramHidden=false,EngramPointsCost=99,EngramLevelRequirement=80,RemoveEngramPreReq=false)
OverrideEngramEntries=(EngramIndex=9000,EngramHidden=true,EngramPointsCost=5,EngramLevelRequirement=12,RemoveEngramPreReq=false)
EngramEntryAutoUnlocks=(EngramClassName="EngramEntry_StoneHatchet_C",LevelToAutoUnlock=1)
ConfigOverrideItemCraftingCosts=(ItemClassString="PrimalItemResource_Gunpowder_C",BaseCraftingResourceRequirements=((ResourceItemTypeString="PrimalItemResource_Sparkpowder_C",BaseResourceRequirement=1.0,bCraftingRequireExactResourceType=false),(ResourceItemTypeString="PrimalItemResource_Charcoal_C",BaseResourceRequirement=1.0,bCraftingRequireExactResourceType=false)))
NPCReplacements=(FromClassName="Ichthyornis_Character_BP_C",ToClassName="")
NPCReplacements=(FromClassName="Pego_Character_BP_C",ToClassName="Dodo_Character_BP_C")
DinoSpawnWeightMultipliers=(DinoNameTag="Rex",SpawnWeightMultiplier=2.5,OverrideSpawnLimitPercentage=true,SpawnLimitPercentage=0.25)
HarvestResourceItemAmountClassMultipliers=(ClassName="PrimalItemResource_Metal_C",Multiplier=4.0)
ConfigOverrideItemMaxQuantity=(ItemClassString="PrimalItemResource_Metal_C",Quantity=(MaxItemQuantity=1000,bIgnoreMultiplier=true))
BabyMatureSpeedMultiplier=20.0
PerLevelStatsMultiplier_DinoTamed[0]=1.5
PerLevelStatsMultiplier_DinoTamed[8]=2.0
"#;
        let engine = r#"
[/Script/OnlineSubsystemUtils.IpNetDriver]
InitialConnectTimeout=1800.0
ConnectionTimeout=1800.0
NetServerMaxTickRate=120
"#;
        let cfg = ServerConfig::from_ini_texts(gus, game, Some(engine));
        assert_eq!(cfg.user_settings.active_mods.len(), 8);
        assert_eq!(cfg.user_settings.active_mods[0], 731604991);
        assert!(cfg.user_settings.server_pve);
        assert_eq!(cfg.user_settings.override_official_difficulty, Some(5.0));
        assert_eq!(cfg.user_settings.cluster.cluster_id.as_deref(), Some("openark_cluster_01"));
        assert_eq!(
            cfg.user_settings.mod_section("StructuresPlus").unwrap().get_u32("PullResourceRadius"),
            Some(10000)
        );
        assert_eq!(cfg.engine.initial_connect_timeout, 1800.0);
        assert_eq!(cfg.engine.net_server_max_tick_rate, 120);

        assert!(cfg.game.parse_warnings.is_empty(), "{:?}", cfg.game.parse_warnings);
        let craft = cfg.game.crafting_cost("PrimalItemResource_Gunpowder_C").unwrap();
        assert_eq!(craft.requirements.len(), 2);
        assert_eq!(craft.requirements[0].resource_item_type_string, "PrimalItemResource_Sparkpowder_C");
        assert_eq!(cfg.game.resolve_npc_replacement("Ichthyornis_Character_BP_C"), None);
        assert_eq!(
            cfg.game.resolve_npc_replacement("Pego_Character_BP_C").as_deref(),
            Some("Dodo_Character_BP_C")
        );
        assert_eq!(cfg.game.harvest_multiplier("PrimalItemResource_Metal_C"), 4.0);
        assert_eq!(cfg.game.spawn_weight("rex").unwrap().spawn_weight_multiplier, 2.5);
        assert_eq!(cfg.game.item_max_quantity("PrimalItemResource_Metal_C").unwrap().max_item_quantity, 1000);
        assert_eq!(cfg.game.per_level_stats_multiplier_dino_tamed[0], Some(1.5));
        assert_eq!(cfg.game.per_level_stats_multiplier_dino_tamed[8], Some(2.0));

        // Exact stock first-match-wins engram override resolution + sparse index (> 8192).
        let entries = ["EngramEntry_StoneHatchet_C", "EngramEntry_Torch_C", "EngramEntry_Spear_C"];
        let idx = EngramOverrideIndex::build(
            &entries,
            &["EngramEntry_Spear_C"],
            &cfg.game.override_engram_entries,
            &cfg.game.engram_entry_auto_unlocks,
            false,
        );
        assert!(idx.is_class_hidden("EngramEntry_Torch_C"), "first override entry must win");
        assert_eq!(idx.required_points(1, 5), 0);
        assert_eq!(idx.required_level(1, 3), 1);
        assert!(!idx.use_requirement_sets(1));
        assert!(idx.is_class_hidden("EngramEntry_Spear_C"), "RemoveEngramBlueprintClasses hides it");
        assert!(!idx.is_class_hidden("EngramEntry_StoneHatchet_C"));
        assert_eq!(idx.auto_unlock_level("engramentry_stonehatchet_c"), Some(1));
        assert_eq!(idx.required_level(9000, 1), 12);

        let mut prereqs = vec![vec!["EngramEntry_Torch_C".into(), "EngramEntry_StoneHatchet_C".into()]];
        assert_eq!(idx.clear_hidden_requirements(&mut prereqs), 1);
        assert_eq!(prereqs[0], vec!["EngramEntry_StoneHatchet_C"]);
    }

    #[test]
    fn first_match_spawn_weight_limits_harvest_and_substring_auto_unlocks() {
        let game = r#"
[/Script/ShooterGame.ShooterGameMode]
DinoSpawnWeightMultipliers=(DinoNameTag="Rex",SpawnWeightMultiplier=3.0,OverrideSpawnLimitPercentage=false,SpawnLimitPercentage=0.05)
DinoSpawnWeightMultipliers=(DinoNameTag="Rex",SpawnWeightMultiplier=0.5,OverrideSpawnLimitPercentage=true,SpawnLimitPercentage=0.12)
DinoSpawnWeightMultipliers=(DinoNameTag="Rex",SpawnWeightMultiplier=9.0,OverrideSpawnLimitPercentage=true,SpawnLimitPercentage=0.99)
HarvestResourceItemAmountClassMultipliers=(ClassName="PrimalItemResource_Metal_C",Multiplier=4.5)
HarvestResourceItemAmountClassMultipliers=(ClassName="PrimalItemResource_Metal_C",Multiplier=1.0)
EngramEntryAutoUnlocks=(EngramClassName="StoneHatchet",LevelToAutoUnlock=5)
EngramEntryAutoUnlocks=(EngramClassName="EngramEntry_StoneHatchet_C",LevelToAutoUnlock=99)
"#;
        let cfg = GameIniConfig::from_ini(game);
        assert!(cfg.parse_warnings.is_empty(), "{:?}", cfg.parse_warnings);

        // `GetExtraDinoSpawnWeight` (0x140d24f20): FIRST entry wins (3.0, not 9.0).
        assert_eq!(cfg.extra_dino_spawn_weight("REX"), 3.0);
        assert_eq!(cfg.extra_dino_spawn_weight("UnknownTag"), 1.0);
        // `ModifyNPCSpawnLimits` (0x140d24d80): skips first entry (`OverrideSpawnLimitPercentage=false`)
        // and picks second entry (0.12, not 0.99).
        assert!((cfg.modify_npc_spawn_limit("rex", 0.5) - 0.12).abs() < 1e-6);
        assert!((cfg.modify_npc_spawn_limit("UnknownTag", 0.5) - 0.5).abs() < 1e-6);

        // `GetHarvestResourceItemAmountMultiplier` (0x140d25080): FIRST entry wins (4.5).
        assert_eq!(cfg.harvest_multiplier("primalitemresource_metal_c"), 4.5);

        // `GiveEngramsToPlayerState` (0x140877a40): first case-insensitive substring match wins,
        // checked against 1-based character level (`ExtraCharacterLevel + 1`).
        let entries = ["EngramEntry_StoneHatchet_C", "EngramEntry_Torch_C"];
        let idx = EngramOverrideIndex::build(
            &entries,
            &["EngramEntry_Torch_C"],
            &[],
            &cfg.engram_entry_auto_unlocks,
            false,
        );
        assert_eq!(idx.auto_unlock_level("EngramEntry_StoneHatchet_C"), Some(5));
        assert!(!idx.should_auto_unlock("EngramEntry_StoneHatchet_C", 3)); // level 4 < 5
        assert!(idx.should_auto_unlock("EngramEntry_StoneHatchet_C", 4));  // level 5 >= 5

        // `ClearHiddenEngramRequirements` (0x140726450) drops emptied requirement sets.
        let mut prereq_sets = vec![
            vec!["EngramEntry_Torch_C".into()],
            vec!["EngramEntry_Torch_C".into(), "EngramEntry_StoneHatchet_C".into()],
        ];
        assert_eq!(idx.prune_hidden_requirements(&mut prereq_sets), 2);
        assert_eq!(prereq_sets, vec![vec!["EngramEntry_StoneHatchet_C".to_string()]]);
    }

    #[test]
    fn npc_spawn_entries_container_override_add_subtract_precedence() {
        let game = r#"
[/Script/ShooterGame.ShooterGameMode]
ConfigOverrideNPCSpawnEntriesContainer=(NPCSpawnEntriesContainerClassString="DinoSpawnEntriesBeach",NPCSpawnEntries=((AnEntryName="BeachDodo",EntryWeight=1.0,NPCsToSpawnStrings=("Dodo_Character_BP_C"),NPCsToSpawnPercentageChance=(1.0)),(AnEntryName="BeachPego",EntryWeight=0.5,NPCsToSpawnStrings=("Pegomastax_Character_BP_C"),NPCsToSpawnPercentageChance=(1.0))),NPCSpawnLimits=((NPCClassString="Dodo_Character_BP_C",MaxPercentageOfDesiredNumToAllow=0.5),(NPCClassString="Pegomastax_Character_BP_C",MaxPercentageOfDesiredNumToAllow=0.2)))
ConfigOverrideNPCSpawnEntriesContainer=(NPCSpawnEntriesContainerClassString="DinoSpawnEntriesBeach",NPCSpawnEntries=((AnEntryName="IgnoredSecondOverride",EntryWeight=1.0,NPCsToSpawnStrings=("Rex_Character_BP_C"))),NPCSpawnLimits=())
ConfigSubtractNPCSpawnEntriesContainer=(NPCSpawnEntriesContainerClassString="Beach",NPCSpawnEntries=((AnEntryName="NoPego",NPCsToSpawnStrings=("Pegomastax_Character_BP_C"))),NPCSpawnLimits=((NPCClassString="Pegomastax_Character_BP_C")))
ConfigAddNPCSpawnEntriesContainer=(NPCSpawnEntriesContainerClassString="Beach",NPCSpawnEntries=((AnEntryName="BonusOtter",EntryWeight=0.25,NPCsToSpawnStrings=("Otter_Character_BP_C"),NPCsToSpawnPercentageChance=(1.0))),NPCSpawnLimits=((NPCClassString="Otter_Character_BP_C",MaxPercentageOfDesiredNumToAllow=0.1)))
ConfigAddNPCSpawnEntriesContainer=(NPCSpawnEntriesContainerClassString="Beach",NPCSpawnEntries=((AnEntryName="IgnoredSecondAdd",EntryWeight=0.25,NPCsToSpawnStrings=("Giga_Character_BP_C"))),NPCSpawnLimits=())
"#;
        let cfg = GameIniConfig::from_ini(game);
        assert!(cfg.parse_warnings.is_empty(), "{:?}", cfg.parse_warnings);
        assert_eq!(cfg.config_override_npc_spawn_entries_containers.len(), 2);
        assert_eq!(cfg.config_subtract_npc_spawn_entries_containers.len(), 1);
        assert_eq!(cfg.config_add_npc_spawn_entries_containers.len(), 2);

        let pgd_add = vec![NpcSpawnEntriesContainerConfig {
            container_class_string: "Beach".into(),
            npc_spawn_entries: vec![NpcSpawnEntryConfig {
                an_entry_name: "ModDodo".into(),
                entry_weight: 0.4,
                npcs_to_spawn_strings: vec!["ModDodo_C".into()],
                npcs_to_spawn_percentage_chance: vec![1.0],
            }],
            npc_spawn_limits: vec![],
        }];
        let base_entries = vec![NpcSpawnEntryConfig {
            an_entry_name: "BaseReplaced".into(),
            entry_weight: 1.0,
            npcs_to_spawn_strings: vec!["Dilo_Character_BP_C".into()],
            npcs_to_spawn_percentage_chance: vec![1.0],
        }];

        let (entries, limits) = cfg.resolve_npc_spawn_container(
            "DinoSpawnEntriesBeach_C",
            &base_entries,
            &[],
            &pgd_add,
        );
        let names: Vec<&str> = entries.iter().map(|e| e.an_entry_name.as_str()).collect();
        // First override replaces base -> PGD adds ModDodo -> Subtract drops BeachPego -> First add appends BonusOtter.
        assert_eq!(names, vec!["BeachDodo", "ModDodo", "BonusOtter"]);
        let lim_classes: Vec<&str> = limits.iter().map(|l| l.npc_class_string.as_str()).collect();
        assert_eq!(lim_classes, vec!["Dodo_Character_BP_C", "Otter_Character_BP_C"]);
    }

    #[test]
    fn singleplayer_setup_values_and_max_item_quantity_parity() {
        // Non-singleplayer appends EngramEntry_TekATV_C hidden override.
        let mut mp = ServerConfig::from_ini_texts(
            "[ServerSettings]\nItemStackSizeMultiplier=5.0\n",
            "[/Script/ShooterGame.ShooterGameMode]\n\
             ConfigOverrideItemMaxQuantity=(ItemClassString=\"PrimalItemResource_Metal_C\",Quantity=(MaxItemQuantity=300,bIgnoreMultiplier=true))\n\
             ConfigOverrideItemMaxQuantity=(ItemClassString=\"PrimalItemResource_Stone_C\",Quantity=(MaxItemQuantity=50,bIgnoreMultiplier=false))\n",
            None,
        );
        mp.apply_singleplayer_setup_values();
        assert!(mp.game.override_engram_entries.iter().any(|ov| {
            ov.engram_class_name.as_deref() == Some("EngramEntry_TekATV_C")
                && ov.engram_hidden == Some(true)
        }));
        assert_eq!(mp.user_settings.effective_game_state_max_structures_in_range(), 15750);

        // `UPrimalItem::GetMaxItemQuantity` (0x1407a8750):
        // - Non-stackable (base 1) stays 1 even when ItemStackSizeMultiplier=5.0.
        assert_eq!(mp.effective_max_item_quantity("PrimalItem_WeaponRifle_C", 1), 1);
        // - Stackable (base 100) scales by 5.0 -> 500.
        assert_eq!(mp.effective_max_item_quantity("PrimalItemResource_Wood_C", 100), 500);
        // - Override with bIgnoreMultiplier=true stays 300.
        assert_eq!(mp.effective_max_item_quantity("PrimalItemResource_Metal_C", 200), 300);
        // - Override with bIgnoreMultiplier=false scales 50 * 5.0 -> 250.
        assert_eq!(mp.effective_max_item_quantity("PrimalItemResource_Stone_C", 100), 250);

        // Singleplayer mode applies exact stock multipliers (`0x140cc46f0`).
        let mut sp = ServerConfig::from_ini_texts(
            "[ServerSettings]\nTamingSpeedMultiplier=2.0\n",
            "[/Script/ShooterGame.ShooterGameMode]\nbUseSingleplayerSettings=true\n",
            None,
        );
        sp.apply_singleplayer_setup_values();
        assert_eq!(sp.user_settings.taming_speed_multiplier, 5.0);
        assert_eq!(sp.game.use_corpse_life_span_multiplier, 6.0);
        assert!(sp.game.allow_unlimited_respecs);
        assert!(sp.game.allow_raid_dino_feeding);
        assert!((sp.game.mating_interval_multiplier - 0.15).abs() < 1e-6);
        assert!((sp.game.egg_hatch_speed_multiplier - 9.0).abs() < 1e-6);
        assert!((sp.game.baby_mature_speed_multiplier - 35.0).abs() < 1e-6);
        assert!((sp.game.baby_cuddle_interval_multiplier - 0.17).abs() < 1e-6);
        assert!((sp.game.crop_growth_speed_multiplier - 4.0).abs() < 1e-6);
        assert!((sp.game.per_level_stats_multiplier_dino_tamed[0].unwrap() - 0.425).abs() < 1e-5);
        assert!((sp.game.per_level_stats_multiplier_dino_tamed[8].unwrap() - 0.4).abs() < 1e-4);
        assert!((sp.game.per_level_stats_multiplier_dino_tamed_add[0].unwrap() - 0.5).abs() < 1e-4);
        assert!((sp.game.per_level_stats_multiplier_dino_tamed_affinity[0].unwrap() - 1.0).abs() < 1e-4);
    }
}
