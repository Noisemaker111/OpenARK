//! Data-driven creature taming lookup and binary-verified ASE taming math.
//!
//! Reads the cooked `.uasset` creature and food tables (`creatures.json` / `foods.json`) once
//! on first use, normalizes any UE4 Blueprint class name (Tek `Bionic*`, Aberrant `*_AB`,
//! X-variants `*_Bog`/`*_Volcano`/`*_Snow`/`*_Ocean`/`*_Lunar`, R-variants `*_Eden`/`*_Rockwell`,
//! Wyvern/Crystal variants, or modded subclasses) to its canonical species entry, and falls back
//! cleanly to live runtime actor properties (`is_carnivore`, `max_torpor`) for any unlisted or
//! modded creature so no creature ever fails to produce a taming summary.

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Official ASE multiplier baked into `APrimalDinoCharacter::ServerSleepingTick` (`TamingSpeedMultiplier * 4.0`).
const OFFICIAL_TAMING_BASE_MULT: f32 = 4.0;
/// `UPrimalCharacterStatusComponent::GetStatusValueRecoveryRate(Torpidity)` wild level exponent.
const WILD_TORPOR_LEVEL_EXPONENT: f32 = 0.525;
/// Torpor added per Narcotic (`PrimalItemConsumable_Narcotic`).
const NARCOTIC_TORPOR: f32 = 40.0;

/// Live server taming rates (defaults to 1.0x stock when not yet synced from the server).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TamingRates {
    pub taming_speed: f32,
    pub dino_food_drain: f32,
    pub wild_food_drain: f32,
    pub wild_torpor_drain: f32,
}

impl Default for TamingRates {
    fn default() -> Self {
        Self {
            taming_speed: 1.0,
            dino_food_drain: 1.0,
            wild_food_drain: 1.0,
            wild_torpor_drain: 1.0,
        }
    }
}

impl TamingRates {
    pub fn sanitized(self) -> Self {
        let pos = |v: f32| if v.is_finite() && v > 0.0 { v } else { 1.0 };
        Self {
            taming_speed: pos(self.taming_speed),
            dino_food_drain: pos(self.dino_food_drain),
            wild_food_drain: pos(self.wild_food_drain),
            wild_torpor_drain: pos(self.wild_torpor_drain),
        }
    }
}

/// Compact taming estimate shown on the creature ping card.
#[derive(Clone, Debug, PartialEq)]
pub struct TamingSummary {
    /// Preferred food label (e.g. `"Exceptional Kibble"`, `"Raw Mutton"`, `"Mejoberry"`).
    pub food_name: String,
    /// Estimated bites of `food_name` needed at the dino's level and live server rates.
    pub bites: Option<u32>,
    /// Estimated tame duration in seconds (for KO tames with known food drain).
    pub tame_secs: Option<f32>,
    /// Minimum narcotics (40 torpor each) needed to prevent waking up (0 when none needed).
    pub narcotics: u32,
    /// True when matched from the cooked `creatures.json` table; false when synthesized from live
    /// actor properties (`is_carnivore`) for an unlisted or modded creature.
    pub from_table: bool,
}

impl TamingSummary {
    /// Compact single-line readout for the tame card (e.g. `"Exceptional Kibble x4 · 3m 20s · 12 Narc"`).
    pub fn format_line(&self, is_passive: bool) -> String {
        let mut out = if let Some(b) = self.bites {
            format!("{} x{b}", self.food_name)
        } else {
            self.food_name.clone()
        };
        if !is_passive
            && let Some(secs) = self.tame_secs
            && secs.is_finite()
            && secs > 0.0
        {
            out.push_str("  ");
            out.push_str(&format_duration(secs));
        }
        if !is_passive && self.narcotics > 0 {
            out.push_str(&format!("  {} Narc", self.narcotics));
        }
        out
    }
}

/// Formats seconds into a compact human-readable duration (`45s`, `3m 20s`, `1h 12m`).
pub fn format_duration(secs: f32) -> String {
    let total = secs.max(0.0).round() as u32;
    if total >= 3600 {
        let h = total / 3600;
        let m = (total % 3600) / 60;
        if m == 0 { format!("{h}h") } else { format!("{h}h {m}m") }
    } else if total >= 60 {
        let m = total / 60;
        let s = total % 60;
        if s == 0 { format!("{m}m") } else { format!("{m}m {s}s") }
    } else {
        format!("{total}s")
    }
}

#[derive(Deserialize)]
struct RawFoodEntry {
    #[serde(rename = "foodClass")]
    food_class: String,
    #[serde(rename = "foodMult", default)]
    food_mult: f32,
    #[serde(rename = "affinityMult", default)]
    affinity_mult: f32,
    #[serde(rename = "affinityOverride", default)]
    affinity_override: f32,
}

#[derive(Deserialize)]
struct RawTaming {
    #[serde(rename = "eatIntervalSec", default = "default_eat_interval")]
    eat_interval_sec: f32,
    #[serde(rename = "baseFoodConsumptionRate", default)]
    base_food_consumption_rate: f32,
    #[serde(rename = "proneFoodMult", default)]
    prone_food_mult: f32,
    #[serde(rename = "baseMaxTorpor", default)]
    base_max_torpor: f32,
    #[serde(rename = "torporPerWildLevelFrac", default = "default_torpor_frac")]
    torpor_per_wild_level_frac: f32,
    #[serde(rename = "torporBaseRecovery", default = "default_torpor_rec")]
    torpor_base_recovery: f32,
    #[serde(rename = "koTorporRecoveryMult", default = "default_ko_torpor_mult")]
    ko_torpor_recovery_mult: f32,
    #[serde(default)]
    foods: Vec<RawFoodEntry>,
    #[serde(rename = "extraFoods", default)]
    extra_foods: Vec<RawFoodEntry>,
}

fn default_eat_interval() -> f32 {
    1.4
}
fn default_torpor_frac() -> f32 {
    0.06
}
fn default_torpor_rec() -> f32 {
    -0.1
}
fn default_ko_torpor_mult() -> f32 {
    3.0
}

#[derive(Deserialize)]
struct RawCreature {
    name: String,
    #[serde(rename = "blueprintPath")]
    blueprint_path: String,
    #[serde(default)]
    aff0: f32,
    #[serde(rename = "affPL", default)]
    aff_pl: f32,
    taming: RawTaming,
}

#[derive(Deserialize)]
struct RawFoodItem {
    name: String,
    #[serde(rename = "inheritanceChain", default)]
    inheritance_chain: Vec<String>,
    #[serde(rename = "baseFoodValue", default)]
    base_food_value: f32,
    #[serde(rename = "globalTameAffinityMult", default = "default_one")]
    global_tame_affinity_mult: f32,
    #[serde(default)]
    label: Option<String>,
}

fn default_one() -> f32 {
    1.0
}

struct FoodDbItem {
    label: String,
    class_name: String,
    inheritance: Vec<String>,
    base_food_value: f32,
    global_tame_affinity_mult: f32,
    is_kibble: bool,
}

struct CreatureDb {
    creatures: Vec<RawCreature>,
    foods: Vec<FoodDbItem>,
    by_bp_stem: HashMap<String, usize>,
    by_name: HashMap<String, usize>,
}

const CREATURES_JSON: &str = include_str!("../../panel/web/src/data/creatures.json");
const FOODS_JSON: &str = include_str!("../../panel/web/src/data/foods.json");

static DB: OnceLock<CreatureDb> = OnceLock::new();

fn db() -> &'static CreatureDb {
    DB.get_or_init(|| {
        let creatures: Vec<RawCreature> = serde_json::from_str(CREATURES_JSON).unwrap_or_default();
        let raw_foods: Vec<RawFoodItem> = serde_json::from_str(FOODS_JSON).unwrap_or_default();
        let foods = raw_foods
            .into_iter()
            .map(|f| {
                let class_name = f
                    .inheritance_chain
                    .last()
                    .cloned()
                    .unwrap_or_else(|| format!("PrimalItemConsumable_{}_C", f.name));
                let is_kibble = class_name.contains("Kibble_Base_")
                    || f.inheritance_chain.iter().any(|c| c == "PrimalItemConsumable_Kibble_Base_C");
                let label = f.label.unwrap_or(f.name);
                FoodDbItem {
                    label,
                    class_name,
                    inheritance: f.inheritance_chain,
                    base_food_value: f.base_food_value,
                    global_tame_affinity_mult: f.global_tame_affinity_mult,
                    is_kibble,
                }
            })
            .collect();

        let mut by_bp_stem = HashMap::with_capacity(creatures.len() * 2);
        let mut by_name = HashMap::with_capacity(creatures.len() * 2);
        for (idx, c) in creatures.iter().enumerate() {
            let stem = bp_stem(&c.blueprint_path);
            if !stem.is_empty() {
                by_bp_stem.entry(stem.to_ascii_lowercase()).or_insert(idx);
                let base = strip_bp_markers(&stem).to_ascii_lowercase();
                if !base.is_empty() {
                    by_bp_stem.entry(base).or_insert(idx);
                }
            }
            let norm_name = normalize_label_key(&c.name);
            if !norm_name.is_empty() {
                by_name.entry(norm_name).or_insert(idx);
            }
        }
        CreatureDb { creatures, foods, by_bp_stem, by_name }
    })
}

fn bp_stem(path_or_class: &str) -> String {
    let s = path_or_class.trim();
    let after_slash = s.rsplit('/').next().unwrap_or(s);
    let after_dot = after_slash.rsplit('.').next().unwrap_or(after_slash);
    after_dot.strip_suffix("_C").unwrap_or(after_dot).to_string()
}

/// Strips `_Character_BP`, `_BP`, `_C` and trailing variant suffixes (`_AB`, `_Bog`, `_Volcano`,
/// `_Snow`, `_Ocean`, `_Lunar`, `_Eden`, `_Rockwell`, `_Gen2`, `_Corrupt`, `_Chalk`, `_VR`, etc.)
/// so variant classes map cleanly onto their base species key.
pub fn strip_bp_markers(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(after_slash) = s.rsplit('/').next() {
        s = after_slash;
    }
    if let Some(after_dot) = s.rsplit('.').next() {
        s = after_dot;
    }
    s = s.strip_suffix("_C").unwrap_or(s);
    if let Some(idx) = s.find("_Character_BP") {
        s = &s[..idx];
    } else if let Some(idx) = s.find("Character_BP") {
        s = &s[..idx];
    } else if let Some(stripped) = s.strip_suffix("_BP") {
        s = stripped;
    }
    s.trim_matches('_').to_string()
}

fn normalize_label_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Variant prefixes stripped when falling back from a variant name (Tek/Aberrant/X/R/Corrupted)
/// to its base species in `creatures.json`.
const VARIANT_NAME_PREFIXES: &[&str] = &[
    "tek ",
    "aberrant ",
    "corrupted ",
    "x-",
    "r-",
    "x ",
    "r ",
    "vr ",
    "brute ",
    "skeletal ",
    "ghost ",
    "malfunctioned ",
    "summoned ",
    "chalk ",
    "ice ",
    "fire ",
    "poison ",
    "lightning ",
];

const VARIANT_BP_PREFIXES: &[&str] = &[
    "Bionic",
    "Tek",
    "Bog",
    "Ocean",
    "Volcano",
    "Snow",
    "Lunar",
    "Eden",
    "Rockwell",
    "Corrupt",
    "Aberrant",
    "Chalk",
    "Skeletal",
    "Bone",
];

fn lookup_creature<'a>(db: &'a CreatureDb, class_name: &str, display_name: &str) -> Option<&'a RawCreature> {
    // 1. Exact Blueprint stem match (covers Tek Rex -> BionicRex_Character_BP, Wyverns, etc.).
    let stem = bp_stem(class_name);
    if !stem.is_empty() {
        if let Some(&idx) = db.by_bp_stem.get(&stem.to_ascii_lowercase()) {
            return Some(&db.creatures[idx]);
        }
        // 2. Strip `_Character_BP*` suffix (covers `_AB_C`, `_Volcano_C`, `_Eden_C`, `_Rockwell_C`,
        //    `_Bog_C`, `_Snow_C`, `_Ocean_C`, `_Lunar_C`, `_Corrupt_C`, modded subclasses, etc.).
        let base = strip_bp_markers(&stem);
        if !base.is_empty() {
            if let Some(&idx) = db.by_bp_stem.get(&base.to_ascii_lowercase()) {
                return Some(&db.creatures[idx]);
            }
            if let Some(&idx) = db.by_name.get(&normalize_label_key(&base)) {
                return Some(&db.creatures[idx]);
            }
            // 3. Strip Tek/variant prefix on BP stem (e.g. `BionicAnkylo` -> `Ankylo`).
            for prefix in VARIANT_BP_PREFIXES {
                if let Some(rest) = base.strip_prefix(prefix)
                    && rest.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                {
                    if let Some(&idx) = db.by_bp_stem.get(&rest.to_ascii_lowercase()) {
                        return Some(&db.creatures[idx]);
                    }
                    if let Some(&idx) = db.by_name.get(&normalize_label_key(rest)) {
                        return Some(&db.creatures[idx]);
                    }
                }
            }
        }
    }

    // 4. Display name match (exact, then stripping variant prefix like "Aberrant ", "X-", "R-", "Tek ").
    let trimmed = display_name.trim();
    if !trimmed.is_empty() {
        let key = normalize_label_key(trimmed);
        if let Some(&idx) = db.by_name.get(&key) {
            return Some(&db.creatures[idx]);
        }
        let lower = trimmed.to_ascii_lowercase();
        for prefix in VARIANT_NAME_PREFIXES {
            if let Some(rest) = lower.strip_prefix(prefix) {
                let rk = normalize_label_key(rest);
                if let Some(&idx) = db.by_name.get(&rk) {
                    return Some(&db.creatures[idx]);
                }
            }
        }
    }

    None
}

/// Evaluates the cooked food effectiveness rule (`foods` + `extraFoods`, matching `taming-core.ts`)
/// for a candidate `FoodDbItem` against a creature's taming spec.
fn resolve_food_rule<'a>(c: &'a RawCreature, item: &FoodDbItem) -> Option<&'a RawFoodEntry> {
    // Check `extraFoods` first (most specific kibble tier / special food overrides), then `foods`,
    // matching from most-derived class in `inheritance` down to base class.
    let mut best: Option<(usize, &'a RawFoodEntry)> = None;
    for (chain_idx, cls) in item.inheritance.iter().enumerate() {
        for entry in c.taming.extra_foods.iter().chain(c.taming.foods.iter()) {
            if entry.food_class.eq_ignore_ascii_case(cls) {
                match best {
                    Some((prev_idx, _)) if prev_idx > chain_idx => {}
                    _ => best = Some((chain_idx, entry)),
                }
            }
        }
    }
    if best.is_none() {
        for entry in c.taming.extra_foods.iter().chain(c.taming.foods.iter()) {
            if entry.food_class.eq_ignore_ascii_case(&item.class_name) {
                best = Some((usize::MAX, entry));
                break;
            }
        }
    }
    best.map(|(_, e)| e)
}

/// Picks the best taming food for `c` from `foods.json` and computes exact bites, duration, and narcotics.
fn compute_from_creature(
    db: &CreatureDb,
    c: &RawCreature,
    level: u32,
    live_max_torpor: f32,
    rates: TamingRates,
) -> Option<TamingSummary> {
    let lv = level.max(1) as f32;
    let required_aff = (c.aff0 + c.aff_pl * lv).max(1.0);
    let r = rates.sanitized();

    let mut best_food: Option<(&FoodDbItem, f32, f32)> = None; // (item, aff_per_bite, food_per_bite)
    for item in &db.foods {
        let Some(rule) = resolve_food_rule(c, item) else {
            continue;
        };
        if rule.food_mult <= 0.0 {
            continue;
        }
        let base_aff = if rule.affinity_override > 0.0 {
            rule.affinity_override
        } else if rule.affinity_mult > 0.0 {
            item.base_food_value * rule.affinity_mult
        } else {
            0.0
        };
        if base_aff <= 0.0 {
            continue;
        }
        let aff_per_bite = base_aff * item.global_tame_affinity_mult * r.taming_speed * OFFICIAL_TAMING_BASE_MULT;
        let food_per_bite = (item.base_food_value * rule.food_mult).max(0.0);
        // Prefer highest affinity per bite (tie-break: kibble first, then lower food_per_bite).
        let better = match best_food {
            None => true,
            Some((prev_item, prev_aff, prev_fpb)) => {
                if (aff_per_bite - prev_aff).abs() > 1e-3 {
                    aff_per_bite > prev_aff
                } else if item.is_kibble != prev_item.is_kibble {
                    item.is_kibble
                } else {
                    food_per_bite < prev_fpb
                }
            }
        };
        if better {
            best_food = Some((item, aff_per_bite, food_per_bite));
        }
    }

    let (item, aff_per_bite, food_per_bite) = best_food?;
    let bites = (required_aff / aff_per_bite).ceil().max(1.0) as u32;

    let food_drain = c.taming.base_food_consumption_rate.abs()
        * c.taming.prone_food_mult.abs()
        * r.dino_food_drain
        * r.wild_food_drain;
    let eat_interval = if c.taming.eat_interval_sec > 0.0 { c.taming.eat_interval_sec } else { 1.4 };

    let tame_secs = if food_drain > 1e-6 && food_per_bite > 0.0 {
        let drain_time = (bites as f32 * food_per_bite) / food_drain;
        let min_eat_time = bites as f32 * eat_interval;
        Some(drain_time.max(min_eat_time))
    } else {
        None
    };

    let base_torpor = c.taming.base_max_torpor.max(1.0);
    let max_torpor = if live_max_torpor.is_finite() && live_max_torpor > 0.5 {
        live_max_torpor
    } else {
        base_torpor * (1.0 + (lv - 1.0) * c.taming.torpor_per_wild_level_frac.max(0.0))
    };
    let torpor_drain = c.taming.torpor_base_recovery.abs()
        * c.taming.ko_torpor_recovery_mult.abs()
        * (max_torpor / base_torpor).max(1.0).powf(WILD_TORPOR_LEVEL_EXPONENT)
        * r.wild_torpor_drain;

    let narcotics = if let Some(t_secs) = tame_secs
        && torpor_drain > 1e-6
    {
        let torpor_window = max_torpor / torpor_drain;
        if t_secs > torpor_window {
            let deficit = (t_secs - torpor_window) * torpor_drain;
            (deficit / NARCOTIC_TORPOR).ceil().max(1.0) as u32
        } else {
            0
        }
    } else {
        0
    };

    Some(TamingSummary {
        food_name: item.label.clone(),
        bites: Some(bites),
        tame_secs,
        narcotics,
        from_table: true,
    })
}

/// Resolves a creature's taming summary from cooked `creatures.json` / `foods.json`, with
/// automatic variant normalization (Tek, Aberrant, X, R, Corrupted, Wyvern) and a clean
/// live-property diet fallback (`is_carnivore`) for any unlisted or modded creature.
pub fn estimate_taming(
    class_name: &str,
    display_name: &str,
    level: u32,
    is_carnivore: bool,
    live_max_torpor: f32,
    rates: TamingRates,
) -> TamingSummary {
    let database = db();
    if let Some(c) = lookup_creature(database, class_name, display_name)
        && let Some(summary) = compute_from_creature(database, c, level, live_max_torpor, rates)
    {
        return summary;
    }
    // General fallback for unlisted or modded creatures using live `APrimalDinoCharacter::bIsCarnivore`.
    let food_name = if is_carnivore { "Raw Meat" } else { "Mejoberry" }.to_string();
    TamingSummary {
        food_name,
        bites: None,
        tame_secs: None,
        narcotics: 0,
        from_table: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_stock_and_variant_creatures_cleanly() {
        let rates = TamingRates::default();
        // Stock Rex
        let rex = estimate_taming("Rex_Character_BP_C", "Rex", 150, true, 15_407.0, rates);
        assert!(rex.from_table);
        assert_eq!(rex.food_name, "Exceptional Kibble");
        assert!(rex.bites.unwrap_or(0) > 0);
        assert!(rex.tame_secs.unwrap_or(0.0) > 0.0);

        // Tek Rex (`BionicRex_Character_BP_C`)
        let tek_rex = estimate_taming("BionicRex_Character_BP_C", "Tek Rex", 180, true, 18_197.0, rates);
        assert!(tek_rex.from_table);
        assert_eq!(tek_rex.food_name, "Exceptional Kibble");

        // Aberrant Raptor (`Raptor_Character_BP_AB_C`)
        let ab_raptor = estimate_taming("Raptor_Character_BP_AB_C", "Aberrant Raptor", 150, true, 1_789.0, rates);
        assert!(ab_raptor.from_table);
        assert_eq!(ab_raptor.food_name, "Simple Kibble");

        // X-Rex (`Rex_Character_BP_Volcano_C`)
        let x_rex = estimate_taming("Rex_Character_BP_Volcano_C", "X-Rex", 150, true, 15_407.0, rates);
        assert!(x_rex.from_table);
        assert_eq!(x_rex.food_name, "Exceptional Kibble");

        // R-Parasaur (`Para_Character_BP_Eden_C`)
        let r_para = estimate_taming("Para_Character_BP_Eden_C", "R-Parasaur", 150, false, 1_491.0, rates);
        assert!(r_para.from_table);
        assert_eq!(r_para.food_name, "Basic Kibble");

        // Passive tame: Basilosaurus & Otter
        let basi = estimate_taming("Basilosaurus_Character_BP_C", "Basilosaurus", 150, true, 0.0, rates);
        assert!(basi.from_table);
        assert_eq!(basi.food_name, "Exceptional Kibble");
        assert!(basi.bites.unwrap_or(0) > 0);
    }

    #[test]
    fn live_server_rates_scale_bites_and_time() {
        let stock = estimate_taming("Rex_Character_BP_C", "Rex", 150, true, 15_407.0, TamingRates::default());
        let boosted = estimate_taming(
            "Rex_Character_BP_C",
            "Rex",
            150,
            true,
            15_407.0,
            TamingRates {
                taming_speed: 15.0,
                dino_food_drain: 1.0,
                wild_food_drain: 1.3,
                wild_torpor_drain: 0.8,
            },
        );
        assert!(boosted.bites.unwrap() < stock.bites.unwrap(), "15x taming needs far fewer bites");
        assert!(boosted.tame_secs.unwrap() < stock.tame_secs.unwrap(), "15x taming is much faster");
        assert_eq!(boosted.narcotics, 0, "15x Rex finishes long before waking up");
    }

    #[test]
    fn unlisted_and_modded_creatures_fall_back_to_live_diet() {
        let modded_carn = estimate_taming("PrimalFear_ApexDragon_Character_BP_C", "Apex Dragon", 300, true, 50_000.0, TamingRates::default());
        assert!(!modded_carn.from_table);
        assert_eq!(modded_carn.food_name, "Raw Meat");
        assert_eq!(modded_carn.bites, None);

        let modded_herb = estimate_taming("Mod_CrystalDeer_Character_BP_C", "Crystal Deer", 120, false, 2_000.0, TamingRates::default());
        assert!(!modded_herb.from_table);
        assert_eq!(modded_herb.food_name, "Mejoberry");
        assert_eq!(modded_herb.bites, None);
    }

    #[test]
    fn strip_bp_markers_handles_paths_and_variants() {
        assert_eq!(strip_bp_markers("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.Rex_Character_BP_C"), "Rex");
        assert_eq!(strip_bp_markers("Raptor_Character_BP_AB_C"), "Raptor");
        assert_eq!(strip_bp_markers("Rex_Character_BP_Volcano_C"), "Rex");
        assert_eq!(strip_bp_markers("Para_Character_BP_Eden_C"), "Para");
        assert_eq!(strip_bp_markers("BionicRex_Character_BP_C"), "BionicRex");
    }
}
