//! `@bob`: instant, zero-LLM in-game ARK encyclopedia & live-rate Dododex calculator.
//!
//! Reads the exact same Obelisk UE4 creature stats (184 species) and crafting recipes
//! (1,028 ASE engrams/items) as the web panel, combined with the live server's active
//! multipliers from the server file (including per-map overrides).

use std::sync::OnceLock;

use serde::Deserialize;

use crate::bob_kb::{
    ARTIFACTS, BOSSES, DINO_ALIASES, KIBBLES, KIBBLE_TIER_BY_DINO, RESOURCES, SPECIAL_TAMES,
    XP_MILESTONES, xp_for_level,
};
use crate::config::Config;

const CREATURES_JSON: &str = include_str!("../web/src/data/creatures.json");
const RECIPES_JSON: &str = include_str!("../static/recipes.json");

#[derive(Clone, Deserialize)]
pub struct Creature {
    pub name: String,
    #[serde(default)]
    pub icon: String,
    pub diet: String,
    pub flyer: bool,
    #[serde(default)]
    pub rideable: bool,
    #[serde(default, rename = "dragWeight")]
    pub drag_weight: f64,
    #[serde(default, rename = "baseDmg")]
    pub base_dmg: f64,
    #[serde(default, rename = "baseXP")]
    pub base_xp: f64,
    pub hp: f64,
    #[serde(rename = "hpWild")]
    pub hp_wild: f64,
    pub torpor: f64,
    #[serde(rename = "torporWild")]
    pub torpor_wild: f64,
    pub weight: f64,
    #[serde(rename = "headMult")]
    pub head_mult: f64,
    pub violent: bool,
    pub passive: bool,
    pub aff0: f64,
    #[serde(rename = "affPL")]
    pub aff_pl: f64,
    #[serde(rename = "foodPS")]
    pub food_ps: f64,
    #[serde(rename = "torporPS")]
    pub torpor_ps: f64,
    #[serde(rename = "hatchMin")]
    pub hatch_min: f64,
    #[serde(default)]
    pub gestation: bool,
    #[serde(rename = "matureMin")]
    pub mature_min: f64,
    #[serde(rename = "matingMin")]
    pub mating_min: f64,
    #[serde(default, rename = "eggTempMin")]
    pub egg_temp_min: Option<i32>,
    #[serde(default, rename = "eggTempMax")]
    pub egg_temp_max: Option<i32>,
    #[serde(default)]
    pub traps: Vec<String>,
}

#[derive(Clone, Deserialize)]
pub struct Recipe {
    pub name: String,
    pub level: u32,
    pub ep: u32,
    pub xp: f64,
    pub recipe: Vec<(u32, String)>,
}

pub(crate) fn creatures() -> &'static [Creature] {
    static C: OnceLock<Vec<Creature>> = OnceLock::new();
    C.get_or_init(|| serde_json::from_str(CREATURES_JSON).expect("embedded creatures.json"))
}

pub(crate) fn recipes() -> &'static [Recipe] {
    static R: OnceLock<Vec<Recipe>> = OnceLock::new();
    R.get_or_init(|| serde_json::from_str(RECIPES_JSON).expect("embedded recipes.json"))
}

/// Live server multipliers for a specific map (matches `RatesView.tsx` formulas).
#[derive(Clone, Debug)]
pub struct LiveRates {
    pub harvest: f64,
    pub xp: f64,
    pub taming: f64,
    pub dino_food: f64,
    pub hatch: f64,
    pub mature: f64,
    pub cuddle: f64,
    pub mating: f64,
    pub imprint_amt: f64,
    pub max_wild: u32,
    pub stack_mult: f64,
    pub singleplayer: bool,
}

impl LiveRates {
    pub fn from_config(cfg: &Config, map: &str) -> Self {
        let map_ov = cfg.map_settings.get(map);
        let read_raw = |setting_name: &str| -> Option<&str> {
            let needle = format!("|{}", setting_name.to_ascii_lowercase());
            if let Some(ov) = map_ov {
                for (k, v) in ov {
                    if k.to_ascii_lowercase().ends_with(&needle) && !v.is_empty() {
                        return Some(v.as_str());
                    }
                }
            }
            for (k, v) in &cfg.settings {
                if k.to_ascii_lowercase().ends_with(&needle) && !v.is_empty() {
                    return Some(v.as_str());
                }
            }
            None
        };
        let num = |name: &str, def: f64| -> f64 {
            read_raw(name).and_then(|s| s.parse::<f64>().ok()).filter(|x| x.is_finite()).unwrap_or(def)
        };
        let flag = |name: &str, def: bool| -> bool {
            read_raw(name).map_or(def, |s| s.eq_ignore_ascii_case("true"))
        };

        let sp = flag("bUseSingleplayerSettings", false);
        let over_diff = num("OverrideOfficialDifficulty", 0.0);
        let diff_off = num("DifficultyOffset", 1.0);
        let eff_diff = if over_diff > 0.0 { over_diff } else { (diff_off * 4.0).max(0.2) };
        let max_wild = (eff_diff * 30.0).round().max(30.0) as u32;

        Self {
            harvest: num("HarvestAmountMultiplier", 1.0),
            xp: num("XPMultiplier", 1.0) * if sp { 2.0 } else { 1.0 },
            taming: num("TamingSpeedMultiplier", 1.0) * if sp { 2.5 } else { 1.0 },
            dino_food: num("DinoCharacterFoodDrainMultiplier", 1.0),
            hatch: num("EggHatchSpeedMultiplier", 1.0) * if sp { 10.0 } else { 1.0 },
            mature: num("BabyMatureSpeedMultiplier", 1.0) * if sp { 36.799 } else { 1.0 },
            cuddle: num("BabyCuddleIntervalMultiplier", 1.0) * if sp { 0.167 } else { 1.0 },
            mating: num("MatingIntervalMultiplier", 1.0) * if sp { 0.125 } else { 1.0 },
            imprint_amt: num("BabyImprintAmountMultiplier", 1.0),
            max_wild,
            stack_mult: num("ItemStackSizeMultiplier", 1.0),
            singleplayer: sp,
        }
    }
}

/// Parses one line of RCON `GetChat` output. Returns `(speaker, question)` if it invokes `@bob`.
/// Always ignores `SERVER:` lines so Bob never responds to its own messages.
pub fn parse_chat_trigger(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("server:") || low.starts_with("admincmd:") || low.contains("server received, but no response") {
        return None;
    }
    let (speaker, body) = match trimmed.split_once(':') {
        Some((who, msg)) => (who.trim().to_string(), msg.trim()),
        None => (String::new(), trimmed),
    };
    let body_low = body.to_ascii_lowercase();
    let idx = body_low.find("@bob")?;
    let after = &body[idx + 4..];
    if let Some(first) = after.chars().next() {
        if first.is_ascii_alphanumeric() {
            return None; // e.g. "@bobby"
        }
    }
    let q = after.trim_start_matches(|c: char| matches!(c, ' ' | ',' | ':' | ';' | '!' | '?')).trim();
    Some((speaker, q.to_string()))
}

fn fmt_dur_min(mins: f64) -> String {
    if !mins.is_finite() || mins <= 0.0 {
        return "<1m".into();
    }
    let secs = (mins * 60.0).round() as u64;
    if secs < 60 {
        return format!("{secs}s");
    }
    let m = (secs + 30) / 60;
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    let rm = m % 60;
    if h < 48 {
        if rm == 0 { format!("{h}h") } else { format!("{h}h {rm}m") }
    } else {
        let d = h / 24;
        let rh = h % 24;
        if rh == 0 { format!("{d}d") } else { format!("{d}d {rh}h") }
    }
}

fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 0.01 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn clean_words(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

fn extract_level(q: &str, default_lvl: u32) -> (u32, String) {
    let mut found: Option<u32> = None;
    let mut keep = Vec::new();
    let tokens: Vec<&str> = q.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i].trim_matches(|c: char| matches!(c, '?' | '!' | ',' | '.'));
        let tl = t.to_ascii_lowercase();
        if (tl == "lvl" || tl == "lv" || tl == "level") && i + 1 < tokens.len() {
            if let Ok(n) = tokens[i + 1].trim_matches(|c: char| !c.is_ascii_digit()).parse::<u32>() {
                if (1..=1000).contains(&n) {
                    found = Some(n);
                    i += 2;
                    continue;
                }
            }
        }
        if let Some(rest) = tl.strip_prefix("lvl").or_else(|| tl.strip_prefix("lv")) {
            if let Ok(n) = rest.parse::<u32>() {
                if (1..=1000).contains(&n) {
                    found = Some(n);
                    i += 1;
                    continue;
                }
            }
        }
        if found.is_none() && t.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(n) = t.parse::<u32>() {
                if (1..=1000).contains(&n) {
                    found = Some(n);
                    i += 1;
                    continue;
                }
            }
        }
        keep.push(tokens[i]);
        i += 1;
    }
    (found.unwrap_or(default_lvl), keep.join(" "))
}

fn find_creature(q: &str) -> Option<&'static Creature> {
    let low = q.to_ascii_lowercase();
    let words = clean_words(q);

    // 1. Exact full-name or alias match inside the query (longest first so "fire wyvern" beats "wyvern").
    let mut best_exact: Option<(usize, &'static Creature)> = None;
    for c in creatures() {
        let cn = c.name.to_ascii_lowercase();
        if contains_phrase(&low, &cn) && best_exact.map_or(true, |(len, _)| cn.len() > len) {
            best_exact = Some((cn.len(), c));
        }
    }
    if let Some((_, c)) = best_exact {
        return Some(c);
    }

    let mut best_alias: Option<(usize, &'static Creature)> = None;
    for &(alias, canonical) in DINO_ALIASES {
        if contains_phrase(&low, alias) {
            if let Some(c) = creatures().iter().find(|x| x.name.eq_ignore_ascii_case(canonical)) {
                if best_alias.map_or(true, |(len, _)| alias.len() > len) {
                    best_alias = Some((alias.len(), c));
                }
            }
        }
    }
    if let Some((_, c)) = best_alias {
        return Some(c);
    }

    // 2. Prefix / edit-distance match on non-stopword tokens (>=4 chars).
    const STOP: &[&str] = &[
        "tame", "taming", "breed", "breeding", "raise", "raising", "hatch", "egg", "imprint",
        "stats", "stat", "base", "tranq", "dart", "darts", "arrow", "arrows", "knock", "knockout",
        "kibble", "carry", "grab", "pick", "saddle", "level", "where", "what", "does", "need",
        "long", "take", "much", "many", "best", "good", "with", "from", "into", "that", "this",
        "have", "does", "make", "craft", "recipe", "find", "farm",
    ];
    let mut best_fuzzy: Option<(i32, &'static Creature)> = None;
    for w in &words {
        if w.len() < 4 || STOP.contains(&w.as_str()) {
            continue;
        }
        for c in creatures() {
            let cn = c.name.to_ascii_lowercase();
            let score = if cn.starts_with(w.as_str()) {
                100 - (cn.len() as i32 - w.len() as i32).abs()
            } else if cn.split_whitespace().any(|part| part.starts_with(w.as_str())) {
                80
            } else if w.len() >= 5 && edit_distance_le1(w, &cn) {
                70
            } else {
                0
            };
            if score > 0 && best_fuzzy.map_or(true, |(s, _)| score > s) {
                best_fuzzy = Some((score, c));
            }
        }
    }
    best_fuzzy.map(|(_, c)| c)
}

fn contains_phrase(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(i) = haystack[start..].find(needle) {
        let abs = start + i;
        let before_ok = abs == 0 || !haystack[..abs].chars().next_back().unwrap().is_ascii_alphanumeric();
        let end = abs + needle.len();
        let after_ok = end == haystack.len() || !haystack[end..].chars().next().unwrap().is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn edit_distance_le1(a: &str, b: &str) -> bool {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    if ab.len().abs_diff(bb.len()) > 1 {
        return false;
    }
    let (mut i, mut j, mut diffs) = (0, 0, 0);
    while i < ab.len() && j < bb.len() {
        if ab[i] == bb[j] {
            i += 1;
            j += 1;
        } else {
            diffs += 1;
            if diffs > 1 {
                return false;
            }
            if ab.len() > bb.len() {
                i += 1;
            } else if bb.len() > ab.len() {
                j += 1;
            } else {
                i += 1;
                j += 1;
            }
        }
    }
    diffs + (ab.len() - i) + (bb.len() - j) <= 1
}

fn kibble_tier_for(c: &Creature) -> &'static str {
    for &(name, tier) in KIBBLE_TIER_BY_DINO {
        if c.name.eq_ignore_ascii_case(name) {
            return tier;
        }
    }
    if c.drag_weight >= 500.0 {
        "Exceptional"
    } else if c.drag_weight >= 250.0 {
        "Superior"
    } else if c.drag_weight >= 100.0 {
        "Regular"
    } else if c.drag_weight >= 50.0 {
        "Simple"
    } else {
        "Basic"
    }
}

fn special_tame_note(name: &str) -> Option<&'static str> {
    SPECIAL_TAMES
        .iter()
        .find(|&&(n, _)| n.eq_ignore_ascii_case(name))
        .map(|&(_, note)| note)
}

fn calc_taming(c: &Creature, lvl: u32, rates: &LiveRates) -> (u32, f64, u32, f64, u32, u32) {
    // ASE 1x Official permanently includes 4x baseline taming speed (matches Dododex: Lv150 Rex @ 1x = 17 kibble, ~54m).
    let eff = rates.taming.max(0.05) * 4.0;
    let aff = c.aff0 + c.aff_pl * lvl as f64;
    let (kibble_aff, second_aff, kibble_food, second_food) = if c.diet == "herbivore" {
        (400.0, 40.0, 80.0, 40.0)
    } else {
        (400.0, 187.5, 80.0, 50.0)
    };
    let kibble_cnt = (aff / (kibble_aff * eff)).ceil().max(1.0) as u32;
    let second_cnt = (aff / (second_aff * eff)).ceil().max(1.0) as u32;
    let food_ps = (c.food_ps * rates.dino_food.max(0.05)).max(0.02);
    let kibble_min = (kibble_cnt as f64 * kibble_food) / (food_ps * 60.0);
    let second_min = (second_cnt as f64 * second_food) / (food_ps * 60.0);

    let torp = c.torpor + c.torpor_wild * lvl.saturating_sub(1) as f64;
    let torp_ps = c.torpor_ps.max(0.2);
    let narc_for = |mins: f64| -> u32 {
        let drain = mins * 60.0 * torp_ps;
        let need = (drain - torp * 0.75).max(0.0);
        (need / 40.0).ceil() as u32
    };
    (kibble_cnt, kibble_min, second_cnt, second_min, narc_for(kibble_min), narc_for(second_min))
}

fn calc_ko(c: &Creature, lvl: u32) -> (u32, u32, u32, u32, u32, bool) {
    let torp = (c.torpor + c.torpor_wild * lvl.saturating_sub(1) as f64).round() as u32;
    let avg_hp = (c.hp + c.hp_wild * (lvl as f64 - 1.0) / 7.0).round() as u32;
    let darts = (torp as f64 / 221.0).ceil().max(1.0) as u32;
    let shock = (torp as f64 / 442.0).ceil().max(1.0) as u32;
    let arrows = (torp as f64 / 157.5).ceil().max(1.0) as u32;
    let kill_risk = (arrows as f64 * 35.0) >= (avg_hp as f64 * 0.85);
    (torp, avg_hp, darts, shock, arrows, kill_risk)
}

fn find_recipe(q: &str) -> Option<&'static Recipe> {
    let low = q.to_ascii_lowercase();
    let stripped = low
        .replace("how to make", "")
        .replace("how to craft", "")
        .replace("recipe for", "")
        .replace("recipe", "")
        .replace("craft", "")
        .replace("make", "")
        .replace("cost of", "")
        .replace("ingredients for", "")
        .replace("ingredients", "");
    let norm = stripped.trim();

    // Common short names -> exact Obelisk recipe names
    const RECIPE_ALIASES: &[(&str, &str)] = &[
        ("veggie cake", "Sweet Vegetable Cake"),
        ("cake", "Sweet Vegetable Cake"),
        ("mindwipe", "Mindwipe Tonic"),
        ("tranq dart", "Tranquilizer Dart"),
        ("tranq darts", "Tranquilizer Dart"),
        ("shocking dart", "Shocking Tranquilizer Dart"),
        ("shock dart", "Shocking Tranquilizer Dart"),
        ("tranq arrow", "Tranq Arrow"),
        ("chem bench", "Chemistry Bench"),
        ("indy forge", "Industrial Forge"),
        ("ind forge", "Industrial Forge"),
        ("indy cooker", "Industrial Cooker"),
        ("indy grill", "Industrial Grill"),
        ("cryo", "Empty Cryopod"),
        ("cryopod", "Empty Cryopod"),
        ("cryofridge", "Cryofridge"),
        ("med brew", "Medical Brew"),
        ("medical brew", "Medical Brew"),
        ("enduro", "Enduro Stew"),
        ("fria", "Fria Curry"),
        ("calien", "Calien Soup"),
        ("lazarus", "Lazarus Chowder"),
        ("focal", "Focal Chili"),
        ("shadow steak", "Shadow Steak Saute"),
        ("battle tartare", "Battle Tartare"),
        ("broth", "Broth of Enlightenment"),
        ("bug repellant", "Bug Repellant"),
        ("bug repellent", "Bug Repellant"),
        ("c4", "C4 Charge"),
        ("fabricator", "Fabricator"),
        ("tek rep", "Tek Replicator"),
        ("replicator", "Tek Replicator"),
        ("transmitter", "Tek Transmitter"),
        ("dedi", "Tek Dedicated Storage"),
        ("narcotic", "Narcotic"),
        ("narcotics", "Narcotic"),
        ("stimulant", "Stimulant"),
        ("kibble", "Exceptional Kibble"),
        ("air con", "Air Conditioner"),
        ("ac", "Air Conditioner"),
        ("egg incubator", "Egg Incubator"),
        ("incubator", "Egg Incubator"),
        ("harpoons", "Net Projectile"),
        ("net gun", "Net Projectile"),
        ("net projectile", "Net Projectile"),
    ];
    for &(alias, target) in RECIPE_ALIASES {
        if contains_phrase(&low, alias) {
            if let Some(r) = recipes().iter().find(|x| x.name.eq_ignore_ascii_case(target)) {
                return Some(r);
            }
        }
    }

    // Exact phrase match inside query (longest wins)
    let mut best: Option<(usize, &'static Recipe)> = None;
    for r in recipes() {
        let rn = r.name.to_ascii_lowercase();
        if contains_phrase(&low, &rn) && best.map_or(true, |(l, _)| rn.len() > l) {
            best = Some((rn.len(), r));
        }
    }
    if let Some((_, r)) = best {
        return Some(r);
    }

    // Token overlap against cleaned query
    let qwords = clean_words(norm);
    if qwords.is_empty() {
        return None;
    }
    let mut best_tok: Option<(usize, usize, &'static Recipe)> = None;
    for r in recipes() {
        let rwords = clean_words(&r.name);
        let hits = qwords.iter().filter(|qw| rwords.iter().any(|rw| rw == *qw || (qw.len() >= 4 && rw.starts_with(qw.as_str())))).count();
        if hits == qwords.len() {
            let extra = rwords.len().saturating_sub(hits);
            if best_tok.map_or(true, |(bh, be, _)| hits > bh || (hits == bh && extra < be)) {
                best_tok = Some((hits, extra, r));
            }
        }
    }
    best_tok.map(|(_, _, r)| r)
}

fn find_resource(q: &str) -> Option<&'static crate::bob_kb::ResourceDef> {
    let low = q.to_ascii_lowercase();
    let mut best: Option<(usize, &'static crate::bob_kb::ResourceDef)> = None;
    for res in RESOURCES {
        for &a in res.aliases {
            if contains_phrase(&low, a) && best.map_or(true, |(l, _)| a.len() > l) {
                best = Some((a.len(), res));
            }
        }
    }
    best.map(|(_, r)| r)
}

fn find_boss(q: &str) -> Option<&'static crate::bob_kb::BossDef> {
    let low = q.to_ascii_lowercase();
    for b in BOSSES {
        if contains_phrase(&low, &b.name.to_ascii_lowercase())
            || b.aliases.iter().any(|a| contains_phrase(&low, a))
        {
            return Some(b);
        }
    }
    None
}

fn find_artifact(q: &str) -> Option<&'static crate::bob_kb::ArtifactDef> {
    let low = q.to_ascii_lowercase();
    for a in ARTIFACTS {
        if contains_phrase(&low, &a.name.to_ascii_lowercase())
            || contains_phrase(&low, &a.cave.to_ascii_lowercase())
        {
            return Some(a);
        }
    }
    None
}

fn format_recipe(r: &Recipe, rates: &LiveRates) -> Vec<String> {
    let ing: Vec<String> = r.recipe.iter().map(|(q, n)| format!("{q}x {n}")).collect();
    let lvl = if r.level > 0 { format!("Lv{} ({} EP)", r.level, r.ep) } else { "Cooking Pot / no engram".into() };
    let xp_part = if r.xp > 0.0 {
        format!(" | XP: {}", fmt_num(r.xp * rates.xp))
    } else {
        String::new()
    };
    vec![format!("{} [{}]: {}{}", r.name, lvl, ing.join(", "), xp_part)]
}

fn format_tame(c: &Creature, lvl: u32, rates: &LiveRates) -> Vec<String> {
    let tier = kibble_tier_for(c);
    let mut out = Vec::new();
    if let Some(note) = special_tame_note(&c.name) {
        out.push(format!("{} (Lv{}): {note}", c.name, lvl));
    }
    if c.aff0 > 0.0 {
        let (k_cnt, k_min, s_cnt, s_min, k_narc, s_narc) = calc_taming(c, lvl, rates);
        let second_name = if c.diet == "herbivore" { "Crops" } else { "Mutton/Prime" };
        let mode = if c.passive && !c.violent { "Passive" } else { "KO" };
        out.push(format!(
            "{} Lv{} ({mode}, {}x tame): {k_cnt}x {tier} Kibble ({}, {k_narc} narc) | {s_cnt}x {second_name} ({}, {s_narc} narc)",
            c.name,
            lvl,
            fmt_num(rates.taming),
            fmt_dur_min(k_min),
            fmt_dur_min(s_min),
        ));
    }
    if c.violent {
        let (torp, hp, darts, shock, arrows, kill_risk) = calc_ko(c, lvl);
        let traps = if c.traps.is_empty() { String::new() } else { format!(" | Traps: {}", c.traps.join(", ")) };
        let head = if c.head_mult > 1.0 { format!(" ({}x head)", fmt_num(c.head_mult)) } else { String::new() };
        let warn = if kill_risk { " (may kill!)" } else { "" };
        out.push(format!(
            "KO ({torp} torpor, ~{hp} HP{head}): {darts} Darts | {shock} Shocking | {arrows} Crossbow{warn}{traps}"
        ));
    }
    if out.is_empty() {
        out.push(format!("{} is not normally tameable in vanilla ASE.", c.name));
    }
    out
}

fn format_ko(c: &Creature, lvl: u32) -> Vec<String> {
    let (torp, hp, darts, shock, arrows, kill_risk) = calc_ko(c, lvl);
    let traps = if c.traps.is_empty() { "none".into() } else { c.traps.join(", ") };
    let head = if c.head_mult > 1.0 { format!(" | Headshot: {}x", fmt_num(c.head_mult)) } else { String::new() };
    let warn = if kill_risk { " (kill risk!)" } else { "" };
    let mut out = vec![format!(
        "{} Lv{} KO: {torp} torpor (~{hp} HP) -> {darts} Tranq Darts | {shock} Shocking | {arrows} Crossbow Arrows{warn}{head} | Traps: {traps}",
        c.name, lvl
    )];
    if let Some(note) = special_tame_note(&c.name) {
        out.push(note.to_string());
    }
    out
}

fn format_breed(c: &Creature, rates: &LiveRates) -> Vec<String> {
    if c.mature_min <= 0.0 {
        return vec![format!("{} cannot be bred in vanilla ASE.", c.name)];
    }
    let hatch_m = c.hatch_min / rates.hatch.max(0.01);
    let mature_m = c.mature_min / rates.mature.max(0.01);
    let cuddle_m = 480.0 * rates.cuddle.max(0.001);
    let cuddles = (mature_m / cuddle_m).floor() as u32;
    let imprint_note = if cuddles == 0 {
        "0 cuddles (matures before first cuddle!)".into()
    } else {
        let per = (100.0 / cuddles as f64) * rates.imprint_amt;
        if per >= 99.9 {
            format!("100% in 1 cuddle (every {})", fmt_dur_min(cuddle_m))
        } else {
            format!("100% in {cuddles} cuddles (every {})", fmt_dur_min(cuddle_m))
        }
    };
    let mate_m = c.mating_min * rates.mating.max(0.001);
    let temp = match (c.egg_temp_min, c.egg_temp_max) {
        (Some(lo), Some(hi)) if !c.gestation => format!(" | Temp: {lo}-{hi}C"),
        _ => String::new(),
    };
    let phase = if c.gestation { "Gestation" } else { "Hatch" };
    vec![format!(
        "{} Breeding ({}x hatch, {}x mature): {phase} {} | Mature {} | {imprint_note} | Mate CD {}{temp}",
        c.name,
        fmt_num(rates.hatch),
        fmt_num(rates.mature),
        fmt_dur_min(hatch_m),
        fmt_dur_min(mature_m),
        fmt_dur_min(mate_m),
    )]
}

fn format_carry(c: &Creature) -> Vec<String> {
    if c.drag_weight <= 0.0 {
        return vec![format!("{}: drag weight unknown in UE4 data.", c.name)];
    }
    let dw = c.drag_weight;
    let carriers: Vec<&str> = [
        ("Pteranodon", 35.0),
        ("Tapejara", 45.0),
        ("Argentavis", 200.0),
        ("Karkinos", 250.0),
        ("Quetzal/Wyvern", 400.0),
        ("Tusoteuthis", 550.0),
        ("Rhyniognatha", 750.0),
    ]
    .into_iter()
    .filter(|&(_, cap)| dw <= cap)
    .map(|(n, _)| n)
    .collect();
    if carriers.is_empty() {
        vec![format!("{} (drag weight {:.0}): too heavy for any flyer to carry.", c.name, dw)]
    } else {
        vec![format!("{} (drag weight {:.0}) can be carried by: {}.", c.name, dw, carriers.join(", "))]
    }
}

fn format_stats(c: &Creature, rates: &LiveRates) -> Vec<String> {
    let saddle = recipes()
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(&format!("{} Saddle", c.name)));
    let sad_txt = saddle
        .map(|s| format!(" | Saddle Lv{}", s.level))
        .unwrap_or_default();
    let dmg = if c.base_dmg > 0.0 { format!(" | Bite {}", fmt_num(c.base_dmg)) } else { String::new() };
    let xp = if c.base_xp > 0.0 {
        // Official ASE applies 4x permanent baseline XP on top of raw UE4 death.baseXP (e.g. Rex 30*4 = 120), +10% per wild level.
        let kill_xp = (c.base_xp * 4.0 * (1.0 + 0.1 * rates.max_wild.saturating_sub(1) as f64) * rates.xp).round() as u64;
        format!(" | Kill XP(Lv{}): ~{kill_xp}", rates.max_wild)
    } else {
        String::new()
    };
    let tags = match (c.flyer, c.rideable) {
        (true, true) => ", flyer, rideable",
        (true, false) => ", flyer",
        (false, true) => ", rideable",
        (false, false) => "",
    };
    vec![format!(
        "{} ({}{tags}, drag {:.0}): Base HP {} (+{}/lv) | Torpor {} (+{}/lv) | Weight {}{dmg}{sad_txt}{xp}",
        c.name,
        c.diet,
        c.drag_weight,
        fmt_num(c.hp),
        fmt_num(c.hp_wild),
        fmt_num(c.torpor),
        fmt_num(c.torpor_wild),
        fmt_num(c.weight),
    )]
}

fn format_xp(lvl_opt: Option<u32>, rates: &LiveRates) -> Vec<String> {
    let x = rates.xp.max(0.05);
    let rex_xp = 120.0 * (1.0 + 0.1 * rates.max_wild.saturating_sub(1) as f64) * x;
    if let Some(lvl) = lvl_opt {
        let need = xp_for_level(lvl);
        let narc = (need as f64 / (8.0 * x)).ceil() as u64;
        let rafts = (need as f64 / (375.0 * x)).ceil() as u64;
        let rexes = (need as f64 / rex_xp.max(1.0)).ceil() as u64;
        let note = XP_MILESTONES.iter().find(|&&(l, _, _)| l == lvl).map(|&(_, _, u)| format!(" ({u})")).unwrap_or_default();
        vec![format!(
            "Lv{lvl}{note} = {need} XP at {}x XP: ~{narc} Narcotics, ~{rafts} Rafts, or ~{rexes} Lv{} Rex kills (half w/ Explorer Note!).",
            fmt_num(x),
            rates.max_wild,
        )]
    } else {
        let ptera_rafts = (7_030.0 / (375.0 * x)).ceil() as u64;
        let argy_rafts = (21_078.0 / (375.0 * x)).ceil() as u64;
        let rex_kills = (85_000.0 / rex_xp.max(1.0)).ceil() as u64;
        vec![format!(
            "XP ({}x): Lv38 Ptera = 7,030 (~{ptera_rafts} Rafts) | Lv62 Argy = 21,078 (~{argy_rafts} Rafts) | Lv74 Rex Saddle = 85k (~{rex_kills} Lv{} Rexes). Ask '@bob xp 80' for any level!",
            fmt_num(x),
            rates.max_wild,
        )]
    }
}

/// Answers any `@bob` question deterministically in <1 ms using live server rates + current map.
pub fn answer(cfg: &Config, map: &str, raw_question: &str) -> Vec<String> {
    let q = raw_question.trim();
    let low = q.to_ascii_lowercase();
    let rates = LiveRates::from_config(cfg, map);

    if q.is_empty() || low == "help" || low == "?" || low == "commands" {
        return vec![
            "Ask @bob anything: 'rex 150', 'breed wyvern', 'ko giga', 'kibble exceptional', 'metal', 'black pearls', 'veggie cake', 'broodmother', 'swamp cave', 'carry anky', 'stats rex', 'xp 74', 'rates'.".into(),
        ];
    }

    // 1. Live server rates
    if low == "rates" || contains_phrase(&low, "server rates") || contains_phrase(&low, "multipliers") {
        let sp_tag = if rates.singleplayer { " [SP ON]" } else { "" };
        return vec![format!(
            "{map} live rates{sp_tag}: Harvest {}x | XP {}x | Taming {}x | Hatch {}x | Mature {}x | Cuddle {}x | Max Wild Lv{} | Stacks {}x",
            fmt_num(rates.harvest),
            fmt_num(rates.xp),
            fmt_num(rates.taming),
            fmt_num(rates.hatch),
            fmt_num(rates.mature),
            fmt_num(rates.cuddle),
            rates.max_wild,
            fmt_num(rates.stack_mult),
        )];
    }

    // 2. XP / Level milestones
    if contains_phrase(&low, "xp") || (contains_phrase(&low, "level") && find_creature(q).is_none()) {
        let (lvl, rest) = extract_level(q, 0);
        if rest.to_ascii_lowercase().contains("xp") || rest.to_ascii_lowercase().contains("level") || lvl > 0 {
            return format_xp((lvl > 0).then_some(lvl), &rates);
        }
    }

    // 3. Kibble lookup (by tier or by creature)
    if contains_phrase(&low, "kibble") {
        for k in KIBBLES {
            if contains_phrase(&low, &k.tier.to_ascii_lowercase()) {
                return vec![
                    format!("{} Kibble ({} Egg): {}", k.tier, k.egg_size, k.recipe),
                    format!("Eggs from: {}", k.layers),
                ];
            }
        }
        if let Some(c) = find_creature(q) {
            let tier = kibble_tier_for(c);
            if let Some(k) = KIBBLES.iter().find(|k| k.tier.eq_ignore_ascii_case(tier)) {
                return vec![
                    format!("{} eats {} Kibble ({} Egg): {}", c.name, k.tier, k.egg_size, k.recipe),
                    format!("Egg layers: {}", k.layers),
                ];
            }
        }
        return vec!["Kibble tiers: Basic, Simple, Regular, Superior, Exceptional, Extraordinary. Ask e.g. '@bob kibble exceptional' or '@bob kibble rex'.".into()];
    }

    // 4. Bosses & tributes
    if let Some(b) = find_boss(q) {
        let mut out = Vec::new();
        if contains_phrase(&low, "alpha") {
            out.push(format!("{} [{}] (Alpha): {}", b.name, b.map, b.alpha));
        } else if contains_phrase(&low, "beta") {
            out.push(format!("{} [{}] (Beta): {}", b.name, b.map, b.beta));
        } else if contains_phrase(&low, "gamma") {
            out.push(format!("{} [{}] (Gamma): {}", b.name, b.map, b.gamma));
        } else {
            out.push(format!("{} [{}] | Gamma: {} | Alpha: {}", b.name, b.map, b.gamma, b.alpha));
        }
        out.push(format!("Army: {}", b.army));
        return out;
    }

    // 5. Caves & Artifacts
    if contains_phrase(&low, "artifact") || contains_phrase(&low, "cave") || find_artifact(q).is_some() {
        if let Some(a) = find_artifact(q) {
            return vec![format!("Artifact of the {} ({} - {}, {}): {}", a.name, a.map, a.cave, a.coords, a.tip)];
        }
        let here: Vec<String> = ARTIFACTS
            .iter()
            .filter(|a| a.map.eq_ignore_ascii_case(map))
            .map(|a| format!("{} ({})", a.name, a.coords))
            .collect();
        if !here.is_empty() {
            return vec![format!("{map} Artifacts: {}. Ask '@bob swamp cave' or '@bob artifact strong' for details!", here.join(", "))];
        }
    }

    // 6. Saddle shortcut ("@bob rex saddle" or "@bob saddle argy")
    if contains_phrase(&low, "saddle") {
        if let Some(c) = find_creature(q) {
            let target = format!("{} Saddle", c.name);
            if let Some(r) = recipes().iter().find(|x| x.name.eq_ignore_ascii_case(&target)) {
                return format_recipe(r, &rates);
            }
        }
        if let Some(r) = find_recipe(q) {
            return format_recipe(r, &rates);
        }
    }

    // 7. Explicit crafting/recipe query
    let wants_craft = contains_phrase(&low, "craft")
        || contains_phrase(&low, "recipe")
        || contains_phrase(&low, "make")
        || contains_phrase(&low, "ingredients");
    if wants_craft {
        if let Some(r) = find_recipe(q) {
            return format_recipe(r, &rates);
        }
    }

    // 8. Resource / where-to-farm queries (prioritize before creature if explicit resource words appear)
    let wants_where = contains_phrase(&low, "where")
        || contains_phrase(&low, "farm")
        || contains_phrase(&low, "find")
        || contains_phrase(&low, "get")
        || contains_phrase(&low, "best");
    if let Some(res) = find_resource(q) {
        if wants_where || find_creature(q).is_none() {
            let map_spot = res
                .spots
                .iter()
                .find(|&&(m, _)| m.eq_ignore_ascii_case(map))
                .or_else(|| res.spots.first());
            let mut out = vec![format!("{} -> Best: {}", res.name, res.harvesters)];
            if let Some((m, spot)) = map_spot {
                out.push(format!("{m}: {spot}"));
            }
            if !res.craft_tip.is_empty() {
                out.push(res.craft_tip.to_string());
            }
            return out;
        }
    }

    // 9. Creature queries (tame / ko / breed / carry / stats)
    let (lvl, q_no_lvl) = extract_level(q, rates.max_wild);
    if let Some(c) = find_creature(&q_no_lvl) {
        if contains_phrase(&low, "carry") || contains_phrase(&low, "grab") || contains_phrase(&low, "pick up") {
            return format_carry(c);
        }
        if contains_phrase(&low, "breed")
            || contains_phrase(&low, "raise")
            || contains_phrase(&low, "hatch")
            || contains_phrase(&low, "egg")
            || contains_phrase(&low, "imprint")
            || contains_phrase(&low, "mature")
            || contains_phrase(&low, "temp")
        {
            return format_breed(c, &rates);
        }
        if contains_phrase(&low, "stats") || contains_phrase(&low, "stat") || contains_phrase(&low, "base") {
            return format_stats(c, &rates);
        }
        if contains_phrase(&low, "ko")
            || contains_phrase(&low, "knock")
            || contains_phrase(&low, "tranq")
            || contains_phrase(&low, "dart")
            || contains_phrase(&low, "torpor")
            || contains_phrase(&low, "trap")
        {
            return format_ko(c, lvl);
        }
        return format_tame(c, lvl, &rates);
    }

    // 10. Recipe fallback (e.g. "@bob veggie cake", "@bob cryopod", "@bob chem bench", "@bob narcotic")
    if let Some(r) = find_recipe(q) {
        return format_recipe(r, &rates);
    }

    vec![format!(
        "Not sure about '{q}'. Try a dino ('rex 150', 'breed argy', 'ko giga'), resource ('metal', 'black pearls'), item ('veggie cake', 'rex saddle'), boss ('broodmother'), or 'rates'."
    )]
}

/// Splits answers into chat-safe <=220-char lines (max 3 lines) so ARK never truncates them.
pub fn format_chat_lines(lines: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for line in lines {
        let clean = line.replace(['\r', '\n'], " ");
        if clean.len() <= 220 {
            out.push(format!("[Bob] {clean}"));
        } else {
            let mut cur = String::from("[Bob] ");
            for word in clean.split_whitespace() {
                if cur.len() + word.len() + 1 > 220 && cur.len() > 6 {
                    out.push(cur);
                    cur = String::from("[Bob] ");
                    if out.len() >= 3 {
                        break;
                    }
                }
                if cur.len() > 6 {
                    cur.push(' ');
                }
                cur.push_str(word);
            }
            if cur.len() > 6 && out.len() < 3 {
                out.push(cur);
            }
        }
        if out.len() >= 3 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_trigger_parses_player_and_ignores_server_echo() {
        assert_eq!(
            parse_chat_trigger("Jon (Bob): @bob tame rex 150"),
            Some(("Jon (Bob)".into(), "tame rex 150".into()))
        );
        assert_eq!(
            parse_chat_trigger("Alex: hey @BOB, where black pearls?"),
            Some(("Alex".into(), "where black pearls?".into()))
        );
        assert_eq!(parse_chat_trigger("SERVER: [Bob] Rex Lv150..."), None);
        assert_eq!(parse_chat_trigger("Jon: @bobby hi"), None);
        assert_eq!(parse_chat_trigger("Server received, But no response!!"), None);
    }

    #[test]
    fn bob_answers_taming_breeding_resources_recipes_bosses_with_live_rates() {
        let mut cfg = crate::config::tests::sample_config();
        cfg.settings.insert("GameUserSettings.ini|ServerSettings|TamingSpeedMultiplier".into(), "5".into());
        cfg.settings.insert("GameUserSettings.ini|ServerSettings|OverrideOfficialDifficulty".into(), "5".into());
        cfg.settings.insert("GameUserSettings.ini|ServerSettings|BabyMatureSpeedMultiplier".into(), "20".into());
        cfg.settings.insert("GameUserSettings.ini|ServerSettings|XPMultiplier".into(), "2".into());

        let rex = answer(&cfg, "TheIsland", "rex 150").join(" ");
        assert!(rex.contains("Rex Lv150"), "got: {rex}");
        assert!(rex.contains("Exceptional Kibble"), "got: {rex}");
        assert!(rex.contains("5x tame"), "got: {rex}");
        assert!(rex.contains("Darts"), "got: {rex}");

        let breed = answer(&cfg, "TheIsland", "breed wyvern").join(" ");
        assert!(breed.contains("Fire Wyvern Breeding"), "got: {breed}");
        assert!(breed.contains("80-90C"), "got: {breed}");

        let pearls = answer(&cfg, "TheIsland", "where black pearls").join(" ");
        assert!(pearls.contains("Black Pearls") && pearls.contains("Eurypterids"), "got: {pearls}");

        let cake = answer(&cfg, "TheIsland", "veggie cake").join(" ");
        assert!(cake.contains("Sweet Vegetable Cake") && cake.contains("Giant Bee Honey"), "got: {cake}");

        let saddle = answer(&cfg, "TheIsland", "rex saddle").join(" ");
        assert!(saddle.contains("Lv74") && saddle.contains("380x Hide"), "got: {saddle}");

        let carry = answer(&cfg, "TheIsland", "carry anky").join(" ");
        assert!(carry.contains("Argentavis"), "got: {carry}");

        let boss = answer(&cfg, "TheIsland", "alpha broodmother").join(" ");
        assert!(boss.contains("Broodmother") && boss.contains("Megatherium"), "got: {boss}");

        let xp = answer(&cfg, "TheIsland", "xp 74").join(" ");
        assert!(xp.contains("Lv74") && xp.contains("85000"), "got: {xp}");
    }
}
