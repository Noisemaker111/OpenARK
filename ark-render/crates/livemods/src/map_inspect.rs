//! Policy-gated live player survivor stats, loadout, hotbar, shoulder pet, and ridden mount inspection with UE4 reflection and JSON chunking.
use crate::map_social::{Identity, PlayersVisible, can_inspect};
use ark_contracts::kv::json_quote;

pub const INSPECT_COOLDOWN_MS: u64 = 250;
pub const MAX_HOTBAR_SLOTS: usize = 10;
pub const EQUIP_TYPE_DINO_SADDLE: u8 = 5;

/// `EPrimalCharacterStatusValue::Type` count and indices (verified in `ShooterGameServer.pdb`).
pub const STATUS_COUNT: usize = 12;
pub const DINO_STAT_PTS_COUNT: usize = 10;
pub const DINO_COLOR_REGIONS: usize = 6;

pub const STAT_HEALTH: usize = 0;
pub const STAT_STAMINA: usize = 1;
pub const STAT_TORPIDITY: usize = 2;
pub const STAT_OXYGEN: usize = 3;
pub const STAT_FOOD: usize = 4;
pub const STAT_WATER: usize = 5;
pub const STAT_WEIGHT: usize = 7;
pub const STAT_MELEE: usize = 8;
pub const STAT_SPEED: usize = 9;
pub const STAT_FORTITUDE: usize = 10;
pub const STAT_CRAFTING: usize = 11;

/// `EPrimalItemStat::Type` count and indices (verified in `ShooterGameServer.pdb`).
pub const ITEM_STAT_COUNT: usize = 8;
pub const ITEM_STAT_ARMOR: usize = 1;
pub const ITEM_STAT_MAX_DURABILITY: usize = 2;
pub const ITEM_STAT_WEAPON_DAMAGE: usize = 3;

/// Pure mirror of UE4 `FItemStatInfo` fields needed for `GetItemStatModifier`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ItemStatInfo {
    pub used: bool,
    pub calc_as_percent: bool,
    pub display_as_percent: bool,
    pub randomizer_range_mult: f32,
    pub state_modifier_scale: f32,
    pub initial_value_constant: f32,
    pub absolute_max_value: f32,
}

/// Pure mirror of `UPrimalCharacterStatusComponent` arrays/fields for offline testing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawStatusComponent {
    pub base_level: i32,
    pub extra_level: u16,
    pub max_values: [f32; STATUS_COUNT],
    pub current_values: [f32; STATUS_COUNT],
    pub wild_pts: [u8; STATUS_COUNT],
    pub tamed_pts: [u8; STATUS_COUNT],
    pub imprint_quality: f32,
    pub hypo_insulation: f32,
    pub hyper_insulation: f32,
}

/// Normalized ARK survivor or dino status snapshot derived from `UPrimalCharacterStatusComponent`.
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterStats {
    pub level: i32,
    pub hp: f32,
    pub max_hp: f32,
    pub stam: f32,
    pub max_stam: f32,
    pub oxy: f32,
    pub max_oxy: f32,
    pub food: f32,
    pub max_food: f32,
    pub water: f32,
    pub max_water: f32,
    pub weight: f32,
    pub max_weight: f32,
    pub melee_pct: f32,
    pub speed_pct: f32,
    pub fort: f32,
    pub craft_pct: f32,
    pub torpor: f32,
    pub max_torpor: f32,
    pub imprint_pct: f32,
    pub hypo: f32,
    pub hyper: f32,
    pub wild_pts: [u8; DINO_STAT_PTS_COUNT],
    pub tamed_pts: [u8; DINO_STAT_PTS_COUNT],
}

impl Default for CharacterStats {
    fn default() -> Self {
        Self {
            level: 0,
            hp: 0.0,
            max_hp: 0.0,
            stam: 0.0,
            max_stam: 0.0,
            oxy: 0.0,
            max_oxy: 0.0,
            food: 0.0,
            max_food: 0.0,
            water: 0.0,
            max_water: 0.0,
            weight: 0.0,
            max_weight: 0.0,
            melee_pct: 100.0,
            speed_pct: 100.0,
            fort: 0.0,
            craft_pct: 100.0,
            torpor: 0.0,
            max_torpor: 0.0,
            imprint_pct: 0.0,
            hypo: 0.0,
            hyper: 0.0,
            wild_pts: [0; DINO_STAT_PTS_COUNT],
            tamed_pts: [0; DINO_STAT_PTS_COUNT],
        }
    }
}

#[inline]
fn sanitize_finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn sanitize_nonneg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Converts ARK's offset-from-1.0 status multiplier (`MaxStatusValues[8|9|11]`) into a display
/// percentage matching `UPrimalCharacterStatusComponent::GetStatusMaxValueString`:
/// `(1.0 + raw) * 100.0`. Non-finite inputs default to `100.0`%.
pub fn status_multiplier_pct(raw: f32) -> f32 {
    if raw.is_finite() { ((1.0 + raw) * 100.0).max(0.0) } else { 100.0 }
}

/// Maps ARK `ItemQualityIndex` (`0..=5`) to its canonical quality tier label.
pub fn quality_label(quality: u8) -> &'static str {
    match quality {
        0 => "Primitive",
        1 => "Ramshackle",
        2 => "Apprentice",
        3 => "Journeyman",
        4 => "Mastercraft",
        _ => "Ascendant",
    }
}

/// Formats an outer-to-inner UE4 object name chain into a canonical `UObject::GetPathName` string
/// (e.g. `["/Game/.../PrimalItemArmor_MetalShirt", "PrimalItemArmor_MetalShirt_C"]` ->
/// `"/Game/.../PrimalItemArmor_MetalShirt.PrimalItemArmor_MetalShirt_C"`).
pub fn format_ue_path(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [only] => only.clone(),
        [pkg, obj] => format!("{pkg}.{obj}"),
        [pkg, obj, rest @ ..] => format!("{pkg}.{obj}:{}", rest.join(".")),
    }
}

/// Pure implementation of `FItemStatInfo::GetItemStatModifier(u16)` (verified against
/// `ShooterGameServer.pdb` at `0x00837db0`). Returns `None` when `!info.used`.
pub(crate) fn compute_item_stat(info: &ItemStatInfo, stat_val: u16) -> Option<f32> {
    if !info.used {
        return None;
    }
    let init = sanitize_finite(info.initial_value_constant);
    let rrm = sanitize_finite(info.randomizer_range_mult);
    let sms = sanitize_finite(info.state_modifier_scale);
    let abs_max = sanitize_finite(info.absolute_max_value);
    let base = (if info.display_as_percent || info.calc_as_percent { 1.0 } else { 0.0 }) + init;
    let raw = base + base * rrm * sms * (stat_val as f32);
    let val = if abs_max != 0.0 { raw.min(abs_max) } else { raw };
    val.is_finite().then(|| val.max(0.0))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ComputedItemStats {
    pub armor: Option<f32>,
    pub dmg: Option<f32>,
    pub dur: f32,
    pub max_dur: f32,
}

/// Computes an item's effective armor, weapon damage %, current durability, and max durability
/// matching `UPrimalItem::GetItemStatModifier` and `UPrimalItem::GetDurabilityPercentage`.
pub fn resolve_item_stats(
    infos: &[ItemStatInfo; ITEM_STAT_COUNT],
    values: &[u16; ITEM_STAT_COUNT],
    raw_dur: f32,
    saved_dur: f32,
    max_dur_override: f32,
    uses_durability: bool,
) -> ComputedItemStats {
    let armor = compute_item_stat(&infos[ITEM_STAT_ARMOR], values[ITEM_STAT_ARMOR]).filter(|&v| v > 0.0);
    let dmg = compute_item_stat(&infos[ITEM_STAT_WEAPON_DAMAGE], values[ITEM_STAT_WEAPON_DAMAGE])
        .map(|v| {
            let info = &infos[ITEM_STAT_WEAPON_DAMAGE];
            if info.display_as_percent || info.calc_as_percent { v * 100.0 } else { v }
        })
        .filter(|&v| v > 0.0);
    let max_dur = if max_dur_override.is_finite() && max_dur_override > 0.0 {
        max_dur_override
    } else if let Some(v) =
        compute_item_stat(&infos[ITEM_STAT_MAX_DURABILITY], values[ITEM_STAT_MAX_DURABILITY]).filter(|&v| v > 0.0)
    {
        v
    } else if uses_durability && saved_dur.is_finite() && saved_dur > 0.0 {
        saved_dur
    } else {
        0.0
    };
    let dur = if (uses_durability || max_dur > 0.0) && raw_dur.is_finite() && raw_dur > 0.0 {
        raw_dur
    } else {
        0.0
    };
    ComputedItemStats { armor, dmg, dur, max_dur }
}

impl CharacterStats {
    /// Converts an optional `RawStatusComponent` plus character-level replicated health fallback
    /// into normalized `CharacterStats`. Gracefully handles a null/missing status component.
    pub fn from_raw(raw: Option<&RawStatusComponent>, fallback_hp: f32, fallback_max_hp: f32) -> Self {
        let fb_hp = sanitize_nonneg(fallback_hp);
        let fb_max_hp = sanitize_nonneg(fallback_max_hp);
        let Some(r) = raw else {
            return Self { hp: fb_hp, max_hp: fb_max_hp, ..Self::default() };
        };
        let level = r.base_level.max(0).saturating_add(i32::from(r.extra_level));
        let mut hp = sanitize_nonneg(r.current_values[STAT_HEALTH]);
        let mut max_hp = sanitize_nonneg(r.max_values[STAT_HEALTH]);
        if max_hp <= 0.01 && fb_max_hp > 0.01 {
            hp = fb_hp;
            max_hp = fb_max_hp;
        }
        let mut wild_pts = [0u8; DINO_STAT_PTS_COUNT];
        wild_pts.copy_from_slice(&r.wild_pts[..DINO_STAT_PTS_COUNT]);
        let mut tamed_pts = [0u8; DINO_STAT_PTS_COUNT];
        tamed_pts.copy_from_slice(&r.tamed_pts[..DINO_STAT_PTS_COUNT]);
        Self {
            level,
            hp,
            max_hp,
            stam: sanitize_nonneg(r.current_values[STAT_STAMINA]),
            max_stam: sanitize_nonneg(r.max_values[STAT_STAMINA]),
            oxy: sanitize_nonneg(r.current_values[STAT_OXYGEN]),
            max_oxy: sanitize_nonneg(r.max_values[STAT_OXYGEN]),
            food: sanitize_nonneg(r.current_values[STAT_FOOD]),
            max_food: sanitize_nonneg(r.max_values[STAT_FOOD]),
            water: sanitize_nonneg(r.current_values[STAT_WATER]),
            max_water: sanitize_nonneg(r.max_values[STAT_WATER]),
            weight: sanitize_nonneg(r.current_values[STAT_WEIGHT]),
            max_weight: sanitize_nonneg(r.max_values[STAT_WEIGHT]),
            melee_pct: status_multiplier_pct(r.max_values[STAT_MELEE]),
            speed_pct: status_multiplier_pct(r.max_values[STAT_SPEED]),
            fort: sanitize_finite(r.max_values[STAT_FORTITUDE]),
            craft_pct: status_multiplier_pct(r.max_values[STAT_CRAFTING]),
            torpor: sanitize_nonneg(r.current_values[STAT_TORPIDITY]),
            max_torpor: sanitize_nonneg(r.max_values[STAT_TORPIDITY]),
            imprint_pct: if r.imprint_quality.is_finite() { (r.imprint_quality * 100.0).max(0.0) } else { 0.0 },
            hypo: sanitize_finite(r.hypo_insulation),
            hyper: sanitize_finite(r.hyper_insulation),
            wild_pts,
            tamed_pts,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ItemInspect {
    pub eq: Option<u8>,
    pub slot: Option<u8>,
    pub cls: String,
    pub bp: String,
    pub name: String,
    pub quality: u8,
    pub rating: f32,
    pub armor: Option<f32>,
    pub dmg: Option<f32>,
    pub dur: f32,
    pub max_dur: f32,
    pub qty: i32,
    pub is_bp: bool,
    pub is_tek: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DinoInspect {
    pub cls: String,
    pub bp: String,
    pub name: String,
    pub species: String,
    pub name_tag: String,
    pub female: bool,
    pub colors: [u8; DINO_COLOR_REGIONS],
    pub stats: CharacterStats,
    pub saddle: Option<ItemInspect>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadoutInspect {
    pub steam64: u64,
    pub pid: i64,
    pub name: String,
    pub tribe: String,
    pub tribe_id: i32,
    pub alive: bool,
    pub stats: CharacterStats,
    pub eq: Vec<ItemInspect>,
    pub hb: Vec<ItemInspect>,
    pub pet: Option<DinoInspect>,
    pub mount: Option<DinoInspect>,
}

impl LoadoutInspect {
    pub fn total_armor(&self) -> f32 {
        self.eq.iter().filter_map(|it| it.armor).filter(|v| v.is_finite() && *v > 0.0).sum()
    }
}

pub fn is_inspect_command(text: &str) -> bool {
    text.trim_start().starts_with("arkmods inspect ")
}

/// Parses `arkmods inspect <target_steam64_or_id>`.
pub fn parse_inspect_command(text: &str) -> Option<u64> {
    let arg = text.trim().strip_prefix("arkmods inspect ")?.trim();
    if arg.is_empty() || arg.contains(char::is_whitespace) {
        return None;
    }
    arg.parse::<u64>().ok().filter(|&v| v > 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectError {
    NotFound,
    Forbidden,
    RateLimited,
}

impl InspectError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Forbidden => "forbidden",
            Self::RateLimited => "rate_limited",
        }
    }

    pub fn to_wire(self) -> String {
        format!("inspect_res {{\"ok\":false,\"err\":\"{}\"}}", self.as_str())
    }
}

/// Pure policy & cooldown gate for `arkmods inspect`.
pub fn authorize_inspect(
    policy: PlayersVisible,
    viewer: Identity,
    target: Option<Identity>,
    now_ms: u64,
    last_req_ms: Option<u64>,
) -> Result<(), InspectError> {
    if let Some(prev) = last_req_ms
        && now_ms.saturating_sub(prev) < INSPECT_COOLDOWN_MS
    {
        return Err(InspectError::RateLimited);
    }
    let Some(t) = target else {
        return Err(InspectError::NotFound);
    };
    if !can_inspect(policy, viewer, t) {
        return Err(InspectError::Forbidden);
    }
    Ok(())
}

fn clean_str(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

fn fmt_f32(v: f32) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let rounded = (v * 10.0).round() / 10.0;
    if (rounded - rounded.trunc()).abs() < 1e-4 {
        format!("{:.0}", rounded)
    } else {
        format!("{:.1}", rounded)
    }
}

fn write_u8_array(out: &mut String, vals: &[u8]) {
    out.push('[');
    for (i, v) in vals.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&v.to_string());
    }
    out.push(']');
}

fn write_item_json(out: &mut String, it: &ItemInspect) {
    let clean_name = clean_str(&it.name, 48);
    let quoted_name = json_quote(&clean_name);
    let dur_s = fmt_f32(sanitize_nonneg(it.dur));
    let max_dur_s = fmt_f32(sanitize_nonneg(it.max_dur));
    out.push('{');
    if let Some(eq) = it.eq {
        out.push_str(&format!("\"eq\":{eq},"));
    }
    if let Some(slot) = it.slot {
        out.push_str(&format!("\"slot\":{slot},"));
    }
    out.push_str(&format!("\"cls\":{},", json_quote(&clean_str(&it.cls, 64))));
    let clean_bp = clean_str(&it.bp, 256);
    if !clean_bp.is_empty() {
        out.push_str(&format!("\"bp\":{},", json_quote(&clean_bp)));
    }
    out.push_str(&format!(
        "\"n\":{quoted_name},\"name\":{quoted_name},\"q\":{},\"r\":{},\"d\":{dur_s},\"dur\":{dur_s},\"max_dur\":{max_dur_s}",
        it.quality,
        fmt_f32(it.rating),
    ));
    if it.max_dur.is_finite() && it.max_dur > 0.0 {
        out.push_str(&format!(",\"md\":{max_dur_s}"));
    }
    if let Some(armor) = it.armor.filter(|v| v.is_finite() && *v > 0.0) {
        out.push_str(&format!(",\"armor\":{}", fmt_f32(armor)));
    }
    if let Some(dmg) = it.dmg.filter(|v| v.is_finite() && *v > 0.0) {
        out.push_str(&format!(",\"dmg\":{}", fmt_f32(dmg)));
    }
    if it.qty > 1 {
        out.push_str(&format!(",\"qty\":{}", it.qty));
    }
    if it.is_bp {
        out.push_str(",\"is_bp\":true");
    }
    if it.is_tek {
        out.push_str(",\"tek\":true");
    }
    if it.active {
        out.push_str(",\"act\":true,\"active\":true");
    }
    out.push('}');
}

fn write_survivor_json(out: &mut String, data: &LoadoutInspect) {
    let s = &data.stats;
    out.push_str(&format!(
        "{{\"name\":{},\"tribe\":{},\"level\":{},\"hp\":{},\"max_hp\":{},\"stam\":{},\"max_stam\":{},\"oxy\":{},\"max_oxy\":{},\"food\":{},\"max_food\":{},\"water\":{},\"max_water\":{},\"weight\":{},\"max_weight\":{},\"melee_pct\":{},\"speed_pct\":{},\"fort\":{},\"craft_pct\":{},\"torpor\":{},\"max_torpor\":{},\"hypo\":{},\"hyper\":{},\"total_armor\":{}}}",
        json_quote(&clean_str(&data.name, 40)),
        json_quote(&clean_str(&data.tribe, 40)),
        s.level.max(0),
        fmt_f32(sanitize_nonneg(s.hp)),
        fmt_f32(sanitize_nonneg(s.max_hp)),
        fmt_f32(sanitize_nonneg(s.stam)),
        fmt_f32(sanitize_nonneg(s.max_stam)),
        fmt_f32(sanitize_nonneg(s.oxy)),
        fmt_f32(sanitize_nonneg(s.max_oxy)),
        fmt_f32(sanitize_nonneg(s.food)),
        fmt_f32(sanitize_nonneg(s.max_food)),
        fmt_f32(sanitize_nonneg(s.water)),
        fmt_f32(sanitize_nonneg(s.max_water)),
        fmt_f32(sanitize_nonneg(s.weight)),
        fmt_f32(sanitize_nonneg(s.max_weight)),
        fmt_f32(sanitize_nonneg(s.melee_pct)),
        fmt_f32(sanitize_nonneg(s.speed_pct)),
        fmt_f32(sanitize_finite(s.fort)),
        fmt_f32(sanitize_nonneg(s.craft_pct)),
        fmt_f32(sanitize_nonneg(s.torpor)),
        fmt_f32(sanitize_nonneg(s.max_torpor)),
        fmt_f32(sanitize_finite(s.hypo)),
        fmt_f32(sanitize_finite(s.hyper)),
        fmt_f32(sanitize_nonneg(data.total_armor())),
    ));
}

fn write_dino_json(out: &mut String, d: &DinoInspect, full_mount: bool) {
    let s = &d.stats;
    let quoted_name = json_quote(&clean_str(&d.name, 40));
    let quoted_species = json_quote(&clean_str(&d.species, 40));
    let lvl = s.level.max(0);
    out.push_str(&format!("{{\"cls\":{},", json_quote(&clean_str(&d.cls, 64))));
    let clean_bp = clean_str(&d.bp, 256);
    if !clean_bp.is_empty() {
        out.push_str(&format!("\"bp\":{},", json_quote(&clean_bp)));
    }
    out.push_str(&format!(
        "\"n\":{quoted_name},\"name\":{quoted_name},\"sp\":{quoted_species},\"species\":{quoted_species},",
    ));
    let clean_tag = clean_str(&d.name_tag, 48);
    if !clean_tag.is_empty() {
        out.push_str(&format!("\"tag\":{},", json_quote(&clean_tag)));
    }
    out.push_str(&format!(
        "\"lvl\":{lvl},\"level\":{lvl},\"female\":{},\"hp\":{},\"max_hp\":{},\"weight\":{},\"max_weight\":{},\"melee_pct\":{}",
        d.female,
        fmt_f32(sanitize_nonneg(s.hp)),
        fmt_f32(sanitize_nonneg(s.max_hp)),
        fmt_f32(sanitize_nonneg(s.weight)),
        fmt_f32(sanitize_nonneg(s.max_weight)),
        fmt_f32(sanitize_nonneg(s.melee_pct)),
    ));
    if full_mount {
        out.push_str(&format!(
            ",\"imprint_pct\":{},\"stam\":{},\"max_stam\":{},\"oxy\":{},\"max_oxy\":{},\"food\":{},\"max_food\":{},\"speed_pct\":{},\"torpor\":{},\"max_torpor\":{}",
            fmt_f32(sanitize_nonneg(s.imprint_pct)),
            fmt_f32(sanitize_nonneg(s.stam)),
            fmt_f32(sanitize_nonneg(s.max_stam)),
            fmt_f32(sanitize_nonneg(s.oxy)),
            fmt_f32(sanitize_nonneg(s.max_oxy)),
            fmt_f32(sanitize_nonneg(s.food)),
            fmt_f32(sanitize_nonneg(s.max_food)),
            fmt_f32(sanitize_nonneg(s.speed_pct)),
            fmt_f32(sanitize_nonneg(s.torpor)),
            fmt_f32(sanitize_nonneg(s.max_torpor)),
        ));
        out.push_str(",\"wild_pts\":");
        write_u8_array(out, &s.wild_pts);
        out.push_str(",\"tamed_pts\":");
        write_u8_array(out, &s.tamed_pts);
    }
    out.push_str(",\"colors\":");
    write_u8_array(out, &d.colors);
    if let Some(ref saddle) = d.saddle {
        out.push_str(",\"saddle\":");
        write_item_json(out, saddle);
    }
    out.push('}');
}

/// Serializes a full loadout inspection snapshot into compact, backward-compatible JSON.
pub fn encode_inspect_json(data: &LoadoutInspect) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "{{\"ok\":true,\"s64\":\"{}\",\"pid\":{},\"n\":{},\"tr\":{},\"tid\":{},\"alive\":{},\"lvl\":{},\"hp\":[{},{}],\"survivor\":",
        data.steam64,
        data.pid,
        json_quote(&clean_str(&data.name, 40)),
        json_quote(&clean_str(&data.tribe, 40)),
        data.tribe_id,
        data.alive,
        data.stats.level.max(0),
        fmt_f32(sanitize_nonneg(data.stats.hp)),
        fmt_f32(sanitize_nonneg(data.stats.max_hp)),
    ));
    write_survivor_json(&mut out, data);
    out.push_str(",\"eq\":[");
    for (i, it) in data.eq.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_item_json(&mut out, it);
    }
    out.push_str("],\"hb\":[");
    for (i, it) in data.hb.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_item_json(&mut out, it);
    }
    out.push_str("],\"pet\":");
    match &data.pet {
        Some(pet) => write_dino_json(&mut out, pet, false),
        None => out.push_str("null"),
    }
    out.push_str(",\"mount\":");
    match &data.mount {
        Some(mount) => write_dino_json(&mut out, mount, true),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// Wraps an inspect JSON string into either a single `inspect_res <json>` message (when it fits
/// inside `max_len`) or UTF-8-safe `inspect_part <seq>/<total> <chunk>` packets for UE4 bunch safety.
pub fn encode_inspect_messages(json: &str, max_len: usize) -> Vec<String> {
    const SINGLE_PREFIX: &str = "inspect_res ";
    if SINGLE_PREFIX.len() + json.len() <= max_len {
        return vec![format!("{SINGLE_PREFIX}{json}")];
    }
    let chunk_budget = max_len.saturating_sub(24).max(64);
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0usize;
    while start < json.len() {
        let mut end = (start + chunk_budget).min(json.len());
        while end > start && !json.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // Single character exceeds budget (unreachable with budget >= 64, kept for safety).
            end = json[start..].chars().next().map_or(json.len(), |c| start + c.len_utf8());
        }
        parts.push(&json[start..end]);
        start = end;
    }
    let total = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, p)| format!("inspect_part {}/{total} {p}", i + 1))
        .collect()
}

#[cfg(target_os = "linux")]
pub use live::client_command;

#[cfg(target_os = "linux")]
pub(crate) mod live {
    use super::*;
    use crate::map_social;
    use crate::players::{self, Player};
    use ark_contracts::kv::now_unix_ms;
    use ark_server_abi::offsets::{
        FIELD_NAME, OBJ_OUTER, PROP_ARRAY_DIM, PROP_ELEM_SIZE, PROP_LINK_NEXT, PROP_OFFSET, STRUCT_PROP_STRUCT,
        STRUCT_PROPERTY_LINK,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, is_valid_uobj, read_tarray, weak_get};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::OnceLock;

    #[derive(Clone, Copy)]
    struct FixedPropMeta {
        offset: usize,
        array_dim: usize,
        elem_size: usize,
        inner_struct: usize,
    }

    #[derive(Clone, Copy)]
    struct ItemStatInfoLayout {
        used: (usize, u8),
        calc_as_pct: (usize, u8),
        display_as_pct: (usize, u8),
        rrm_off: usize,
        sms_off: usize,
        init_off: usize,
        abs_max_off: usize,
    }

    thread_local! {
        static LAST_REQ: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
        static FIXED_PROP_CACHE: RefCell<HashMap<(usize, &'static str), Option<FixedPropMeta>>> =
            RefCell::new(HashMap::new());
    }

    fn fixed_prop_meta(obj: usize, field: &'static str) -> Option<FixedPropMeta> {
        let class = reflect::obj_class(obj);
        if class < 0x10000 {
            return None;
        }
        FIXED_PROP_CACHE.with(|cache| {
            let mut map = cache.borrow_mut();
            *map.entry((class, field)).or_insert_with(|| {
                let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
                for _ in 0..8192 {
                    if p < 0x10000 {
                        return None;
                    }
                    if reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
                        let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                        let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) };
                        let elem = unsafe { *((p + PROP_ELEM_SIZE) as *const i32) };
                        if off < 0 || dim <= 0 || elem <= 0 {
                            return None;
                        }
                        let inner_struct = if reflect::class_name(p) == "StructProperty" {
                            unsafe { *((p + STRUCT_PROP_STRUCT) as *const usize) }
                        } else {
                            0
                        };
                        return Some(FixedPropMeta {
                            offset: off as usize,
                            array_dim: dim as usize,
                            elem_size: elem as usize,
                            inner_struct,
                        });
                    }
                    p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
                }
                None
            })
        })
    }

    pub(crate) fn read_fixed_array<T: Copy + Default, const N: usize>(obj: usize, field: &'static str) -> Option<[T; N]> {
        let meta = fixed_prop_meta(obj, field)?;
        if meta.elem_size != std::mem::size_of::<T>() {
            return None;
        }
        let mut out = [T::default(); N];
        let count = meta.array_dim.min(N);
        for (i, slot) in out.iter_mut().enumerate().take(count) {
            *slot = unsafe { *((obj + meta.offset + i * meta.elem_size) as *const T) };
        }
        Some(out)
    }

    fn item_stat_info_layout(ustruct: usize, elem_size: usize) -> Option<ItemStatInfoLayout> {
        static LAYOUT: OnceLock<Option<ItemStatInfoLayout>> = OnceLock::new();
        *LAYOUT.get_or_init(|| {
            if ustruct < 0x10000 || elem_size < 4 {
                return None;
            }
            let used = reflect::struct_bool_spec(ustruct, "bUsed")?;
            let calc_as_pct = reflect::struct_bool_spec(ustruct, "bCalculateAsPercent")?;
            let display_as_pct = reflect::struct_bool_spec(ustruct, "bDisplayAsPercent")?;
            let rrm_off = reflect::struct_field_offset(ustruct, "RandomizerRangeMultiplier")?;
            let sms_off = reflect::struct_field_offset(ustruct, "StateModifierScale")?;
            let init_off = reflect::struct_field_offset(ustruct, "InitialValueConstant")?;
            let abs_max_off = reflect::struct_field_offset(ustruct, "AbsoluteMaxValue")?;
            if used.0 >= elem_size
                || calc_as_pct.0 >= elem_size
                || display_as_pct.0 >= elem_size
                || rrm_off + 4 > elem_size
                || sms_off + 4 > elem_size
                || init_off + 4 > elem_size
                || abs_max_off + 4 > elem_size
            {
                return None;
            }
            Some(ItemStatInfoLayout { used, calc_as_pct, display_as_pct, rrm_off, sms_off, init_off, abs_max_off })
        })
    }

    pub(crate) fn read_item_stat_infos(item: usize) -> [ItemStatInfo; ITEM_STAT_COUNT] {
        let mut out = [ItemStatInfo::default(); ITEM_STAT_COUNT];
        let Some(meta) = fixed_prop_meta(item, "ItemStatInfos") else {
            return out;
        };
        let Some(layout) = item_stat_info_layout(meta.inner_struct, meta.elem_size) else {
            return out;
        };
        let count = meta.array_dim.min(ITEM_STAT_COUNT);
        for (i, dst) in out.iter_mut().enumerate().take(count) {
            let base = item + meta.offset + i * meta.elem_size;
            let read_bool = |(boff, mask): (usize, u8)| (unsafe { *((base + boff) as *const u8) } & mask) != 0;
            *dst = ItemStatInfo {
                used: read_bool(layout.used),
                calc_as_percent: read_bool(layout.calc_as_pct),
                display_as_percent: read_bool(layout.display_as_pct),
                randomizer_range_mult: unsafe { *((base + layout.rrm_off) as *const f32) },
                state_modifier_scale: unsafe { *((base + layout.sms_off) as *const f32) },
                initial_value_constant: unsafe { *((base + layout.init_off) as *const f32) },
                absolute_max_value: unsafe { *((base + layout.abs_max_off) as *const f32) },
            };
        }
        out
    }

    /// Walks `UObject::Outer` on `obj`'s `UClass*` to build the canonical Blueprint path
    /// (e.g. `/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalShirt.PrimalItemArmor_MetalShirt_C`).
    fn object_class_path(obj: usize) -> String {
        let cls = reflect::obj_class(obj);
        if cls < 0x10000 {
            return String::new();
        }
        let mut chain: Vec<String> = Vec::with_capacity(4);
        let mut cur = cls;
        for _ in 0..8 {
            if cur < 0x10000 {
                break;
            }
            let n = reflect::obj_name(cur);
            if n.is_empty() {
                break;
            }
            chain.push(n);
            let next = unsafe { *((cur + OBJ_OUTER) as *const usize) };
            if next == cur {
                break;
            }
            cur = next;
        }
        chain.reverse();
        format_ue_path(&chain)
    }

    fn identity_of(p: Player) -> Identity {
        Identity {
            steam64: players::steam_id(p),
            player_id: players::player_data_id(p),
            tribe_id: players::tribe_id(p),
        }
    }

    fn read_character_stats(character: usize) -> CharacterStats {
        if !unsafe { is_valid_uobj(character) } {
            return CharacterStats::default();
        }
        let fallback_hp = reflect::get::<f32>(character, "ReplicatedCurrentHealth").unwrap_or(0.0);
        let fallback_max_hp = reflect::get::<f32>(character, "ReplicatedMaxHealth").unwrap_or(0.0);
        let sc = reflect::get::<usize>(character, "MyCharacterStatusComponent").unwrap_or(0);
        if !unsafe { is_valid_uobj(sc) } {
            return CharacterStats::from_raw(None, fallback_hp, fallback_max_hp);
        }
        let raw = RawStatusComponent {
            base_level: reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(0),
            extra_level: reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0),
            max_values: read_fixed_array::<f32, STATUS_COUNT>(sc, "MaxStatusValues").unwrap_or([0.0; STATUS_COUNT]),
            current_values: read_fixed_array::<f32, STATUS_COUNT>(sc, "CurrentStatusValues")
                .unwrap_or([0.0; STATUS_COUNT]),
            wild_pts: read_fixed_array::<u8, STATUS_COUNT>(sc, "NumberOfLevelUpPointsApplied")
                .unwrap_or([0; STATUS_COUNT]),
            tamed_pts: read_fixed_array::<u8, STATUS_COUNT>(sc, "NumberOfLevelUpPointsAppliedTamed")
                .unwrap_or([0; STATUS_COUNT]),
            imprint_quality: reflect::get::<f32>(sc, "DinoImprintingQuality").unwrap_or(0.0),
            hypo_insulation: reflect::get::<f32>(sc, "HypoCharacterInsulationValue").unwrap_or(0.0),
            hyper_insulation: reflect::get::<f32>(sc, "HyperCharacterInsulationValue").unwrap_or(0.0),
        };
        CharacterStats::from_raw(Some(&raw), fallback_hp, fallback_max_hp)
    }

    fn read_item(item: usize, eq: Option<u8>, slot: Option<u8>, active_item: usize) -> Option<ItemInspect> {
        if !unsafe { is_valid_uobj(item) } {
            return None;
        }
        let cls = reflect::class_name(item);
        let bp = object_class_path(item);
        let custom = reflect::get_fstring(item, "CustomItemName").unwrap_or_default();
        let desc = reflect::get_fstring(item, "DescriptiveNameBase").unwrap_or_default();
        let name = if !custom.trim().is_empty() {
            custom
        } else if !desc.trim().is_empty() {
            desc
        } else {
            cls.clone()
        };
        let quality = reflect::get::<u8>(item, "ItemQualityIndex").unwrap_or(0);
        let rating = reflect::get::<f32>(item, "ItemRating").unwrap_or(0.0);
        let raw_dur = reflect::get::<f32>(item, "ItemDurability").unwrap_or(0.0);
        let saved_dur = reflect::get::<f32>(item, "SavedDurability").unwrap_or(0.0);
        let max_dur_override = reflect::get::<f32>(item, "MaxDurabiltiyOverride").unwrap_or(0.0);
        let uses_durability = reflect::get_bool(item, "bUseItemDurability").unwrap_or(false);
        let stat_infos = read_item_stat_infos(item);
        let stat_values = read_fixed_array::<u16, ITEM_STAT_COUNT>(item, "ItemStatValues").unwrap_or([0; ITEM_STAT_COUNT]);
        let computed = resolve_item_stats(&stat_infos, &stat_values, raw_dur, saved_dur, max_dur_override, uses_durability);
        let qty = reflect::get::<i32>(item, "ItemQuantity").unwrap_or(1).max(1);
        let is_bp = reflect::get_bool(item, "bIsBlueprint").unwrap_or(false);
        let is_tek = reflect::get_bool(item, "bTekItem").unwrap_or(false);
        Some(ItemInspect {
            eq,
            slot,
            cls,
            bp,
            name,
            quality,
            rating,
            armor: computed.armor,
            dmg: computed.dmg,
            dur: computed.dur,
            max_dur: computed.max_dur,
            qty,
            is_bp,
            is_tek,
            active: active_item != 0 && item == active_item,
        })
    }

    fn read_dino(dino: usize) -> Option<DinoInspect> {
        if !unsafe { is_valid_uobj(dino) } || !reflect::is_a(dino, "PrimalDinoCharacter") {
            return None;
        }
        let cls = reflect::class_name(dino);
        let bp = object_class_path(dino);
        let name_tag = reflect::get_fname(dino, "DinoNameTag")
            .filter(|s| !s.trim().is_empty() && s != "None")
            .unwrap_or_default();
        let species = reflect::get_fstring(dino, "DescriptiveName")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!name_tag.is_empty()).then(|| name_tag.clone()))
            .unwrap_or_else(|| cls.clone());
        let name = reflect::get_fstring(dino, "TamedName")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| species.clone());
        let female = reflect::get_bool(dino, "bIsFemale").unwrap_or(false);
        let colors = read_fixed_array::<u8, DINO_COLOR_REGIONS>(dino, "ColorSetIndices")
            .unwrap_or([0; DINO_COLOR_REGIONS]);
        let stats = read_character_stats(dino);
        let mut saddle = None;
        if let Some(inv) = reflect::get::<usize>(dino, "MyInventoryComponent").filter(|&i| i >= 0x10000)
            && let Some(eq_off) = reflect::offset(inv, "EquippedItems")
        {
            let (data_raw, num) = unsafe { read_tarray(inv + eq_off) };
            if !data_raw.is_null() {
                let items = data_raw as *const usize;
                for i in 0..num.min(32) {
                    let it = unsafe { *items.add(i) };
                    if unsafe { is_valid_uobj(it) }
                        && reflect::get::<u8>(it, "MyEquipmentType") == Some(EQUIP_TYPE_DINO_SADDLE)
                    {
                        saddle = read_item(it, Some(EQUIP_TYPE_DINO_SADDLE), None, 0);
                        break;
                    }
                }
            }
        }
        Some(DinoInspect { cls, bp, name, species, name_tag, female, colors, stats, saddle })
    }

    fn build_loadout(target: Player) -> LoadoutInspect {
        let id = identity_of(target);
        let name = players::name(target);
        let tribe = players::tribe_name(target);
        let (survivor, ridden_dino) = target.resolve();
        let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
        let alive = survivor != 0 && !reflect::get_bool(survivor, "bIsDead").unwrap_or(false);
        let stats = if survivor != 0 { read_character_stats(survivor) } else { CharacterStats::default() };

        let active_item = if alive {
            reflect::get::<usize>(survivor, "CurrentWeapon")
                .filter(|&w| w >= 0x10000)
                .and_then(|w| reflect::get::<usize>(w, "AssociatedPrimalItem"))
                .unwrap_or(0)
        } else {
            0
        };

        let mut eq = Vec::new();
        let mut hb = Vec::new();
        if survivor != 0
            && let Some(inv) = reflect::get::<usize>(survivor, "MyInventoryComponent").filter(|&i| i >= 0x10000)
        {
            if let Some(eq_off) = reflect::offset(inv, "EquippedItems") {
                let (data_raw, num) = unsafe { read_tarray(inv + eq_off) };
                if !data_raw.is_null() {
                    let items = data_raw as *const usize;
                    for i in 0..num.min(32) {
                        let it = unsafe { *items.add(i) };
                        if unsafe { is_valid_uobj(it) } {
                            let eq_type = reflect::get::<u8>(it, "MyEquipmentType").unwrap_or(255);
                            if let Some(entry) = read_item(it, Some(eq_type), None, active_item) {
                                eq.push(entry);
                            }
                        }
                    }
                }
            }
            if let Some(slots_off) = reflect::offset(inv, "ItemSlots") {
                let (data_raw, num) = unsafe { read_tarray(inv + slots_off) };
                if !data_raw.is_null() {
                    let items = data_raw as *const usize;
                    for slot in 0..num.min(MAX_HOTBAR_SLOTS) {
                        let it = unsafe { *items.add(slot) };
                        if let Some(entry) = read_item(it, None, Some(slot as u8), active_item) {
                            hb.push(entry);
                        }
                    }
                }
            }
            // Fallback: if ItemSlots was empty, scan InventoryItems for slotted items (SlotIndex 0..10).
            if hb.is_empty()
                && let Some(inv_off) = reflect::offset(inv, "InventoryItems")
            {
                let (data_raw, num) = unsafe { read_tarray(inv + inv_off) };
                if !data_raw.is_null() {
                    let items = data_raw as *const usize;
                    for i in 0..num.min(512) {
                        let it = unsafe { *items.add(i) };
                        if unsafe { is_valid_uobj(it) }
                            && let Some(s) = reflect::get::<i32>(it, "SlotIndex")
                            && (0..MAX_HOTBAR_SLOTS as i32).contains(&s)
                            && let Some(entry) = read_item(it, None, Some(s as u8), active_item)
                        {
                            hb.push(entry);
                        }
                    }
                    hb.sort_by_key(|it| it.slot.unwrap_or(255));
                }
            }
        }

        let pet_ptr = if survivor != 0 {
            reflect::get::<WeakPtr>(survivor, "MountedDino").map_or(0, |w| weak_get(&w))
        } else {
            0
        };
        let mount_ptr = if ridden_dino != 0 {
            ridden_dino
        } else if survivor != 0 {
            reflect::get::<WeakPtr>(survivor, "RidingDino").map_or(0, |w| weak_get(&w))
        } else {
            0
        };

        LoadoutInspect {
            steam64: id.steam64,
            pid: id.player_id,
            name,
            tribe,
            tribe_id: id.tribe_id,
            alive,
            stats,
            eq,
            hb,
            pet: read_dino(pet_ptr),
            mount: read_dino(mount_ptr),
        }
    }

    /// Handles `arkmods inspect <target_steam64_or_id>`, enforcing `map_players_visible` policy.
    pub fn client_command(dir: &Path, _gm: usize, p: Player, on: &[Player], text: &str) {
        let Some(query) = parse_inspect_command(text) else {
            players::send(p, &InspectError::NotFound.to_wire());
            return;
        };
        let now = now_unix_ms();
        let last = LAST_REQ.with(|m| m.borrow().get(&p.pc).copied());
        let viewer = identity_of(p);
        let target_player = on.iter().copied().find(|&cand| identity_of(cand).matches_query(query));
        let target_id = target_player.map(identity_of);
        let policy = map_social::current_policy(dir);

        if let Err(err) = authorize_inspect(policy.players_visible, viewer, target_id, now, last) {
            players::send(p, &err.to_wire());
            return;
        }
        LAST_REQ.with(|m| {
            let mut map = m.borrow_mut();
            map.retain(|pc, _| on.iter().any(|pl| pl.pc == *pc));
            map.insert(p.pc, now);
        });
        let loadout = build_loadout(target_player.unwrap());
        let json = encode_inspect_json(&loadout);
        for msg in encode_inspect_messages(&json, crate::map_social::MAX_WIRE_LEN) {
            players::send(p, &msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn id(steam64: u64, player_id: i64, tribe_id: i32) -> Identity {
        Identity { steam64, player_id, tribe_id }
    }

    fn sample_armor(eq: u8, cls: &str, bp: &str, name: &str, armor: f32) -> ItemInspect {
        ItemInspect {
            eq: Some(eq),
            slot: None,
            cls: cls.into(),
            bp: bp.into(),
            name: name.into(),
            quality: 5,
            rating: 12.75,
            armor: Some(armor),
            dmg: None,
            dur: 420.5,
            max_dur: 500.0,
            qty: 1,
            is_bp: false,
            is_tek: cls.contains("Tek"),
            active: false,
        }
    }

    fn sample_weapon(slot: u8, cls: &str, bp: &str, name: &str, dmg: f32) -> ItemInspect {
        ItemInspect {
            eq: None,
            slot: Some(slot),
            cls: cls.into(),
            bp: bp.into(),
            name: name.into(),
            quality: 5,
            rating: 10.4,
            armor: None,
            dmg: Some(dmg),
            dur: 215.0,
            max_dur: 300.0,
            qty: 1,
            is_bp: false,
            is_tek: false,
            active: slot == 0,
        }
    }

    fn sample_ptero_stats() -> CharacterStats {
        let mut raw = RawStatusComponent {
            base_level: 224,
            extra_level: 67,
            imprint_quality: 1.0,
            ..RawStatusComponent::default()
        };
        raw.current_values[STAT_HEALTH] = 2420.0;
        raw.max_values[STAT_HEALTH] = 2640.0;
        raw.current_values[STAT_STAMINA] = 780.0;
        raw.max_values[STAT_STAMINA] = 840.0;
        raw.current_values[STAT_TORPIDITY] = 0.0;
        raw.max_values[STAT_TORPIDITY] = 1480.0;
        raw.current_values[STAT_OXYGEN] = 390.0;
        raw.max_values[STAT_OXYGEN] = 390.0;
        raw.current_values[STAT_FOOD] = 4120.0;
        raw.max_values[STAT_FOOD] = 4800.0;
        raw.current_values[STAT_WEIGHT] = 192.4;
        raw.max_values[STAT_WEIGHT] = 420.0;
        raw.max_values[STAT_MELEE] = 2.845; // (1.0 + 2.845) * 100 = 384.5%
        raw.max_values[STAT_SPEED] = 0.365; // (1.0 + 0.365) * 100 = 136.5%
        raw.wild_pts = [42, 35, 0, 28, 31, 0, 0, 39, 46, 22, 0, 0];
        raw.tamed_pts = [18, 12, 0, 0, 0, 0, 0, 10, 25, 2, 0, 0];
        CharacterStats::from_raw(Some(&raw), 0.0, 0.0)
    }

    fn sample_survivor_stats() -> CharacterStats {
        let mut raw = RawStatusComponent {
            base_level: 1,
            extra_level: 104,
            hypo_insulation: 215.4,
            hyper_insulation: 110.2,
            ..RawStatusComponent::default()
        };
        raw.current_values[STAT_HEALTH] = 420.25;
        raw.max_values[STAT_HEALTH] = 500.0;
        raw.current_values[STAT_STAMINA] = 155.0;
        raw.max_values[STAT_STAMINA] = 160.0;
        raw.current_values[STAT_TORPIDITY] = 12.5;
        raw.max_values[STAT_TORPIDITY] = 200.0;
        raw.current_values[STAT_OXYGEN] = 100.0;
        raw.max_values[STAT_OXYGEN] = 100.0;
        raw.current_values[STAT_FOOD] = 94.5;
        raw.max_values[STAT_FOOD] = 100.0;
        raw.current_values[STAT_WATER] = 88.0;
        raw.max_values[STAT_WATER] = 100.0;
        raw.current_values[STAT_WEIGHT] = 184.2;
        raw.max_values[STAT_WEIGHT] = 450.0;
        raw.max_values[STAT_MELEE] = 0.0; // 100.0%
        raw.max_values[STAT_SPEED] = 0.24; // 124.0%
        raw.max_values[STAT_FORTITUDE] = 20.0;
        raw.max_values[STAT_CRAFTING] = 0.5; // 150.0%
        CharacterStats::from_raw(Some(&raw), 0.0, 0.0)
    }

    #[test]
    fn parses_inspect_command_and_enforces_policy_and_rate_limit() {
        assert_eq!(parse_inspect_command("arkmods inspect 76561198000000042"), Some(76561198000000042));
        assert_eq!(parse_inspect_command("arkmods inspect 123456"), Some(123456));
        assert!(parse_inspect_command("arkmods inspect 0").is_none());
        assert!(parse_inspect_command("arkmods inspect abc").is_none());
        assert!(parse_inspect_command("arkmods inspect 123 extra").is_none());

        let jon = id(76561198000000001, 10, 100_001);
        let ally = id(76561198000000002, 20, 100_001);
        let stranger = id(76561198000000003, 30, 200_002);

        // Off hides others but allows self.
        assert_eq!(authorize_inspect(PlayersVisible::Off, jon, Some(ally), 1000, None), Err(InspectError::Forbidden));
        assert_eq!(authorize_inspect(PlayersVisible::Off, jon, Some(jon), 1000, None), Ok(()));

        // Tribe allows tribemates, rejects other tribes.
        assert_eq!(authorize_inspect(PlayersVisible::Tribe, jon, Some(ally), 1000, None), Ok(()));
        assert_eq!(
            authorize_inspect(PlayersVisible::Tribe, jon, Some(stranger), 1000, None),
            Err(InspectError::Forbidden)
        );

        // All allows everyone connected; missing returns NotFound.
        assert_eq!(authorize_inspect(PlayersVisible::All, jon, Some(stranger), 1000, None), Ok(()));
        assert_eq!(authorize_inspect(PlayersVisible::All, jon, None, 1000, None), Err(InspectError::NotFound));

        // Rate limit enforced inside 250 ms window.
        assert_eq!(
            authorize_inspect(PlayersVisible::All, jon, Some(stranger), 1100, Some(1000)),
            Err(InspectError::RateLimited)
        );
        assert_eq!(authorize_inspect(PlayersVisible::All, jon, Some(stranger), 1250, Some(1000)), Ok(()));
    }

    #[test]
    fn melee_speed_and_crafting_multiplier_math() {
        assert!((status_multiplier_pct(0.0) - 100.0).abs() < 1e-4);
        assert!((status_multiplier_pct(0.24) - 124.0).abs() < 1e-4);
        assert!((status_multiplier_pct(2.845) - 384.5).abs() < 1e-3);
        assert!((status_multiplier_pct(0.365) - 136.5).abs() < 1e-3);
        assert!((status_multiplier_pct(-0.25) - 75.0).abs() < 1e-4);
        assert!((status_multiplier_pct(-2.0) - 0.0).abs() < 1e-4);
        assert!((status_multiplier_pct(f32::NAN) - 100.0).abs() < 1e-4);
        assert!((status_multiplier_pct(f32::INFINITY) - 100.0).abs() < 1e-4);
    }

    #[test]
    fn item_stat_modifier_and_quality_formatting() {
        assert_eq!(quality_label(0), "Primitive");
        assert_eq!(quality_label(1), "Ramshackle");
        assert_eq!(quality_label(2), "Apprentice");
        assert_eq!(quality_label(3), "Journeyman");
        assert_eq!(quality_label(4), "Mastercraft");
        assert_eq!(quality_label(5), "Ascendant");
        assert_eq!(quality_label(9), "Ascendant");

        // Armor: Flak Chestpiece (initial=100, rrm=1.0, sms=0.001, val=3960 -> 496.0).
        let mut infos = [ItemStatInfo::default(); ITEM_STAT_COUNT];
        let mut values = [0u16; ITEM_STAT_COUNT];
        infos[ITEM_STAT_ARMOR] = ItemStatInfo {
            used: true,
            calc_as_percent: false,
            display_as_percent: false,
            randomizer_range_mult: 1.0,
            state_modifier_scale: 0.001,
            initial_value_constant: 100.0,
            absolute_max_value: 0.0,
        };
        infos[ITEM_STAT_MAX_DURABILITY] = ItemStatInfo {
            used: true,
            calc_as_percent: false,
            display_as_percent: false,
            randomizer_range_mult: 1.0,
            state_modifier_scale: 0.001,
            initial_value_constant: 120.0,
            absolute_max_value: 0.0,
        };
        values[ITEM_STAT_ARMOR] = 3960;
        values[ITEM_STAT_MAX_DURABILITY] = 3167;
        let flak = resolve_item_stats(&infos, &values, 420.5, 420.5, 0.0, true);
        assert!((flak.armor.unwrap() - 496.0).abs() < 0.1);
        assert!(flak.dmg.is_none());
        assert!((flak.dur - 420.5).abs() < 0.01);
        assert!((flak.max_dur - 500.04).abs() < 0.1);

        // Saddle clamped by absolute_max_value (Ptero saddle cap 124.0).
        let mut saddle_infos = [ItemStatInfo::default(); ITEM_STAT_COUNT];
        let mut saddle_vals = [0u16; ITEM_STAT_COUNT];
        saddle_infos[ITEM_STAT_ARMOR] = ItemStatInfo {
            used: true,
            calc_as_percent: false,
            display_as_percent: false,
            randomizer_range_mult: 1.0,
            state_modifier_scale: 0.001,
            initial_value_constant: 25.0,
            absolute_max_value: 124.0,
        };
        saddle_vals[ITEM_STAT_ARMOR] = 10_000;
        let saddle = resolve_item_stats(&saddle_infos, &saddle_vals, 0.0, 0.0, 0.0, false);
        assert!((saddle.armor.unwrap() - 124.0).abs() < 1e-4);
        assert_eq!(saddle.dur, 0.0);
        assert_eq!(saddle.max_dur, 0.0);

        // Weapon damage percent: primitive (100%) and Ascendant (298%).
        let mut weap_infos = [ItemStatInfo::default(); ITEM_STAT_COUNT];
        let mut weap_vals = [0u16; ITEM_STAT_COUNT];
        weap_infos[ITEM_STAT_WEAPON_DAMAGE] = ItemStatInfo {
            used: true,
            calc_as_percent: true,
            display_as_percent: true,
            randomizer_range_mult: 1.0,
            state_modifier_scale: 0.0001,
            initial_value_constant: 0.0,
            absolute_max_value: 0.0,
        };
        let prim_weap = resolve_item_stats(&weap_infos, &weap_vals, 100.0, 100.0, 150.0, true);
        assert!((prim_weap.dmg.unwrap() - 100.0).abs() < 0.01);
        assert!((prim_weap.max_dur - 150.0).abs() < 0.01); // MaxDurabiltiyOverride wins.

        weap_vals[ITEM_STAT_WEAPON_DAMAGE] = 19_800;
        let asc_weap = resolve_item_stats(&weap_infos, &weap_vals, 210.0, 300.0, 0.0, true);
        assert!((asc_weap.dmg.unwrap() - 298.0).abs() < 0.1);
        assert!((asc_weap.max_dur - 300.0).abs() < 0.01); // SavedDurability fallback when stat 2 unused.

        // Consumable with no used stats and no durability.
        let empty = resolve_item_stats(&[ItemStatInfo::default(); ITEM_STAT_COUNT], &[0; ITEM_STAT_COUNT], 0.0, 0.0, 0.0, false);
        assert!(empty.armor.is_none());
        assert!(empty.dmg.is_none());
        assert_eq!(empty.dur, 0.0);
        assert_eq!(empty.max_dur, 0.0);
    }

    #[test]
    fn formats_ue4_blueprint_paths() {
        assert_eq!(format_ue_path(&[]), "");
        assert_eq!(format_ue_path(&["PrimalItem".into()]), "PrimalItem");
        assert_eq!(
            format_ue_path(&[
                "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalShirt".into(),
                "PrimalItemArmor_MetalShirt_C".into(),
            ]),
            "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalShirt.PrimalItemArmor_MetalShirt_C"
        );
        assert_eq!(
            format_ue_path(&["/Game/Map".into(), "PersistentLevel".into(), "Actor_0".into()]),
            "/Game/Map.PersistentLevel:Actor_0"
        );
    }

    #[test]
    fn gracefully_handles_missing_or_null_status_component() {
        // Null status component falls back to replicated health and safe defaults.
        let missing = CharacterStats::from_raw(None, 315.5, 400.0);
        assert_eq!(missing.level, 0);
        assert!((missing.hp - 315.5).abs() < 1e-4);
        assert!((missing.max_hp - 400.0).abs() < 1e-4);
        assert_eq!(missing.stam, 0.0);
        assert_eq!(missing.max_stam, 0.0);
        assert!((missing.melee_pct - 100.0).abs() < 1e-4);
        assert!((missing.speed_pct - 100.0).abs() < 1e-4);
        assert_eq!(missing.wild_pts, [0; DINO_STAT_PTS_COUNT]);
        assert_eq!(missing.tamed_pts, [0; DINO_STAT_PTS_COUNT]);

        // Non-finite / negative values are sanitized rather than producing invalid JSON.
        let bad = CharacterStats::from_raw(None, f32::NAN, -50.0);
        assert_eq!(bad.hp, 0.0);
        assert_eq!(bad.max_hp, 0.0);

        let loadout = LoadoutInspect {
            steam64: 76561198000000099,
            pid: 42,
            name: "Sleeper".into(),
            tribe: String::new(),
            tribe_id: 50_001,
            alive: false,
            stats: bad,
            eq: Vec::new(),
            hb: Vec::new(),
            pet: None,
            mount: None,
        };
        let json = encode_inspect_json(&loadout);
        let parsed: Value = serde_json::from_str(&json).expect("valid JSON with null status component");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["alive"], false);
        assert_eq!(parsed["survivor"]["hp"], 0);
        assert_eq!(parsed["survivor"]["max_hp"], 0);
        assert_eq!(parsed["survivor"]["melee_pct"], 100);
        assert!(parsed["pet"].is_null());
        assert!(parsed["mount"].is_null());
    }

    #[test]
    fn encodes_full_loadout_json_with_ptero_mount_pet_bp_paths_and_utf8_chunking() {
        let mut pet_raw = RawStatusComponent { base_level: 200, extra_level: 45, ..RawStatusComponent::default() };
        pet_raw.current_values[STAT_HEALTH] = 1200.0;
        pet_raw.max_values[STAT_HEALTH] = 1200.0;
        pet_raw.current_values[STAT_WEIGHT] = 14.5;
        pet_raw.max_values[STAT_WEIGHT] = 110.0;
        pet_raw.max_values[STAT_MELEE] = 4.15; // 515.0%

        let loadout = LoadoutInspect {
            steam64: 76561198000000042,
            pid: 987654,
            name: "Jon \"Ace\" \\ Rex".into(),
            tribe: "Alpha \"Squad\"".into(),
            tribe_id: 100_001,
            alive: true,
            stats: sample_survivor_stats(),
            eq: vec![
                sample_armor(
                    0,
                    "PrimalItemArmor_TekHelmet_C",
                    "/Game/PrimalEarth/CoreBlueprints/Items/Armor/TEK/PrimalItemArmor_TekHelmet.PrimalItemArmor_TekHelmet_C",
                    "Tek \"Boss\" Helmet",
                    496.0,
                ),
                sample_armor(
                    1,
                    "PrimalItemArmor_MetalShirt_C",
                    "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalShirt.PrimalItemArmor_MetalShirt_C",
                    "Flak Chestpiece",
                    496.0,
                ),
            ],
            hb: vec![
                sample_weapon(
                    0,
                    "PrimalItem_WeaponMachinedShotgun_C",
                    "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponMachinedShotgun.PrimalItem_WeaponMachinedShotgun_C",
                    "Pump Shotgun",
                    298.0,
                ),
                ItemInspect {
                    eq: None,
                    slot: Some(1),
                    cls: "PrimalItemConsumable_HealSoup_C".into(),
                    bp: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_HealSoup.PrimalItemConsumable_HealSoup_C".into(),
                    name: "Medical Brew".into(),
                    quality: 0,
                    rating: 1.0,
                    armor: None,
                    dmg: None,
                    dur: 0.0,
                    max_dur: 0.0,
                    qty: 45,
                    is_bp: false,
                    is_tek: false,
                    active: false,
                },
            ],
            pet: Some(DinoInspect {
                cls: "Otter_Character_BP_C".into(),
                bp: "/Game/PrimalEarth/Dinos/Otter/Otter_Character_BP.Otter_Character_BP_C".into(),
                name: "Noodles 🦦".into(),
                species: "Otter".into(),
                name_tag: "Otter".into(),
                female: true,
                colors: [14, 0, 0, 79, 0, 2],
                stats: CharacterStats::from_raw(Some(&pet_raw), 0.0, 0.0),
                saddle: None,
            }),
            mount: Some(DinoInspect {
                cls: "Ptero_Character_BP_C".into(),
                bp: "/Game/PrimalEarth/Dinos/Ptero/Ptero_Character_BP.Ptero_Character_BP_C".into(),
                name: "Skybolt".into(),
                species: "Pteranodon".into(),
                name_tag: "Ptero".into(),
                female: true,
                colors: [14, 36, 0, 79, 14, 2],
                stats: sample_ptero_stats(),
                saddle: Some(ItemInspect {
                    eq: Some(EQUIP_TYPE_DINO_SADDLE),
                    slot: None,
                    cls: "PrimalItemArmor_PteroSaddle_C".into(),
                    bp: "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Saddles/PrimalItemArmor_PteroSaddle.PrimalItemArmor_PteroSaddle_C".into(),
                    name: "Ascendant Pteranodon Saddle".into(),
                    quality: 5,
                    rating: 12.4,
                    armor: Some(124.0),
                    dmg: None,
                    dur: 0.0,
                    max_dur: 0.0,
                    qty: 1,
                    is_bp: false,
                    is_tek: false,
                    active: false,
                }),
            }),
        };

        let json = encode_inspect_json(&loadout);
        let parsed: Value = serde_json::from_str(&json).expect("encoded inspect JSON must be valid");

        // Backward-compatible top-level fields.
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["s64"], "76561198000000042");
        assert_eq!(parsed["pid"], 987654);
        assert_eq!(parsed["n"], "Jon \"Ace\" \\ Rex");
        assert_eq!(parsed["tr"], "Alpha \"Squad\"");
        assert_eq!(parsed["lvl"], 105);
        assert_eq!(parsed["hp"][0], 420.3);
        assert_eq!(parsed["hp"][1], 500);

        // Enriched survivor stats object.
        assert_eq!(parsed["survivor"]["name"], "Jon \"Ace\" \\ Rex");
        assert_eq!(parsed["survivor"]["tribe"], "Alpha \"Squad\"");
        assert_eq!(parsed["survivor"]["level"], 105);
        assert_eq!(parsed["survivor"]["hp"], 420.3);
        assert_eq!(parsed["survivor"]["max_hp"], 500);
        assert_eq!(parsed["survivor"]["stam"], 155);
        assert_eq!(parsed["survivor"]["max_stam"], 160);
        assert_eq!(parsed["survivor"]["oxy"], 100);
        assert_eq!(parsed["survivor"]["max_oxy"], 100);
        assert_eq!(parsed["survivor"]["food"], 94.5);
        assert_eq!(parsed["survivor"]["max_food"], 100);
        assert_eq!(parsed["survivor"]["water"], 88);
        assert_eq!(parsed["survivor"]["max_water"], 100);
        assert_eq!(parsed["survivor"]["weight"], 184.2);
        assert_eq!(parsed["survivor"]["max_weight"], 450);
        assert_eq!(parsed["survivor"]["melee_pct"], 100);
        assert_eq!(parsed["survivor"]["speed_pct"], 124);
        assert_eq!(parsed["survivor"]["fort"], 20);
        assert_eq!(parsed["survivor"]["craft_pct"], 150);
        assert_eq!(parsed["survivor"]["torpor"], 12.5);
        assert_eq!(parsed["survivor"]["max_torpor"], 200);
        assert_eq!(parsed["survivor"]["total_armor"], 992);

        // Equipped & hotbar items: blueprint path, quality, armor/dmg, dur/max_dur.
        assert_eq!(
            parsed["eq"][1]["bp"],
            "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Metal/PrimalItemArmor_MetalShirt.PrimalItemArmor_MetalShirt_C"
        );
        assert_eq!(parsed["eq"][1]["q"], 5);
        assert_eq!(parsed["eq"][1]["armor"], 496);
        assert_eq!(parsed["eq"][1]["dur"], 420.5);
        assert_eq!(parsed["eq"][1]["max_dur"], 500);
        assert_eq!(parsed["hb"][0]["dmg"], 298);
        assert_eq!(parsed["hb"][0]["act"], true);
        assert_eq!(parsed["hb"][0]["active"], true);
        assert_eq!(parsed["hb"][1]["qty"], 45);
        assert!(parsed["hb"][1]["armor"].is_null());
        assert!(parsed["hb"][1]["dmg"].is_null());

        // Ridden mount (Pteranodon) full stats + saddle.
        assert_eq!(parsed["mount"]["name"], "Skybolt");
        assert_eq!(parsed["mount"]["species"], "Pteranodon");
        assert_eq!(parsed["mount"]["bp"], "/Game/PrimalEarth/Dinos/Ptero/Ptero_Character_BP.Ptero_Character_BP_C");
        assert_eq!(parsed["mount"]["level"], 291);
        assert_eq!(parsed["mount"]["female"], true);
        assert_eq!(parsed["mount"]["imprint_pct"], 100);
        assert_eq!(parsed["mount"]["hp"], 2420);
        assert_eq!(parsed["mount"]["max_hp"], 2640);
        assert_eq!(parsed["mount"]["stam"], 780);
        assert_eq!(parsed["mount"]["max_stam"], 840);
        assert_eq!(parsed["mount"]["melee_pct"], 384.5);
        assert_eq!(parsed["mount"]["speed_pct"], 136.5);
        assert_eq!(parsed["mount"]["torpor"], 0);
        assert_eq!(parsed["mount"]["max_torpor"], 1480);
        assert_eq!(parsed["mount"]["wild_pts"].as_array().unwrap().len(), 10);
        assert_eq!(parsed["mount"]["wild_pts"][0], 42);
        assert_eq!(parsed["mount"]["tamed_pts"][0], 18);
        assert_eq!(parsed["mount"]["saddle"]["name"], "Ascendant Pteranodon Saddle");
        assert_eq!(
            parsed["mount"]["saddle"]["bp"],
            "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Saddles/PrimalItemArmor_PteroSaddle.PrimalItemArmor_PteroSaddle_C"
        );
        assert_eq!(parsed["mount"]["saddle"]["q"], 5);
        assert_eq!(parsed["mount"]["saddle"]["armor"], 124);
        assert_eq!(parsed["mount"]["saddle"]["dur"], 0);
        assert_eq!(parsed["mount"]["saddle"]["max_dur"], 0);

        // Shoulder pet stats.
        assert_eq!(parsed["pet"]["name"], "Noodles 🦦");
        assert_eq!(parsed["pet"]["species"], "Otter");
        assert_eq!(parsed["pet"]["bp"], "/Game/PrimalEarth/Dinos/Otter/Otter_Character_BP.Otter_Character_BP_C");
        assert_eq!(parsed["pet"]["level"], 245);
        assert_eq!(parsed["pet"]["female"], true);
        assert_eq!(parsed["pet"]["hp"], 1200);
        assert_eq!(parsed["pet"]["max_hp"], 1200);
        assert_eq!(parsed["pet"]["melee_pct"], 515);
        assert_eq!(parsed["pet"]["weight"], 14.5);
        assert_eq!(parsed["pet"]["max_weight"], 110);

        // Fits in one message when max_len is large enough.
        let single = encode_inspect_messages(&json, 8192);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0], format!("inspect_res {json}"));

        // Chunks cleanly at real wire limit (840 B) and at tight 220 B UTF-8 boundaries.
        for limit in [crate::map_social::MAX_WIRE_LEN, 220] {
            let chunks = encode_inspect_messages(&json, limit);
            assert!(chunks.len() >= 2, "expected chunking at limit {limit}");
            assert!(chunks.len() <= 32, "too many chunks at limit {limit}: {}", chunks.len());
            let mut reassembled = String::new();
            for (i, ch) in chunks.iter().enumerate() {
                assert!(ch.len() <= limit, "chunk {i} exceeded {limit} bytes: {}", ch.len());
                let prefix = format!("inspect_part {}/{} ", i + 1, chunks.len());
                assert!(ch.starts_with(&prefix));
                reassembled.push_str(&ch[prefix.len()..]);
            }
            assert_eq!(reassembled, json);
        }
    }
}
