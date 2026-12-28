//! ARK-native Player + Ridden Dino (e.g. Pteranodon) & Shoulder Pet Inspect Screen styled
//! identically to `UUI_Inventory` / `UUI_DinoInventory` (`Big_Background`, `BorderBg`, `SplittingLine`,
//! `ItemNormalBox`, `Slot_Item_Quality_Overlay_BG`, real `UPrimalItem::ItemIcon`, all 11 white
//! `StatsIcons/*`, `#008CAB` stat bars, Saddle slot, and live animated 3D `UPreviewImage` viewport).

use crate::game::field::*;
use crate::hud::ark_ui::{
    ArkBtnState, ArkUiTex, draw_ark_box, draw_ark_button, draw_ark_divider, draw_ark_panel,
    draw_ark_stat_row, resolve_item_icon, resolve_quality_color, tex_ref,
};
use crate::hud::canvas::{Color, FontKind, palette};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle, TextureRef};
use crate::hud::modals::ModalRect;
use crate::ue::sym;
use game_toolkit::ptr::GamePtr;
use core::ffi::c_void;
use std::collections::BTreeMap;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Loadout, Stats & Dino Data Model + Exact ARK Quality Palette
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EquipSlot {
    Hat,
    Shirt,
    Pants,
    Boots,
    Gloves,
    Shield,
}

impl EquipSlot {
    #[allow(dead_code)]
    pub const ALL: [Self; 6] = [
        Self::Hat,
        Self::Shirt,
        Self::Pants,
        Self::Boots,
        Self::Gloves,
        Self::Shield,
    ];

    pub const LEFT_FLANK: [Self; 3] = [Self::Hat, Self::Shirt, Self::Pants];
    pub const RIGHT_FLANK: [Self; 3] = [Self::Gloves, Self::Boots, Self::Shield];

    pub fn from_ue_type(ty: u8) -> Option<Self> {
        match ty {
            0 => Some(Self::Hat),
            1 => Some(Self::Shirt),
            2 => Some(Self::Pants),
            3 => Some(Self::Boots),
            4 => Some(Self::Gloves),
            8 => Some(Self::Shield),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hat => "HEAD",
            Self::Shirt => "CHEST",
            Self::Pants => "LEGS",
            Self::Boots => "FEET",
            Self::Gloves => "HANDS",
            Self::Shield => "SHIELD",
        }
    }
}

/// Exact 6-tier `ItemQualityDefinitions` color (live from `UPrimalGameData` when in-game,
/// verified `COREMEDIA_PrimalGameData_BP` sRGB fallback offline).
pub fn quality_color(quality: u8) -> Color {
    resolve_quality_color(quality)
}

#[allow(dead_code)]
pub fn quality_name(quality: u8) -> &'static str {
    match quality {
        1 => "Ramshackle",
        2 => "Apprentice",
        3 => "Journeyman",
        4 => "Mastercraft",
        5.. => "Ascendant",
        _ => "Primitive",
    }
}

/// Complete 12-slot `EPrimalCharacterStatusValue` snapshot shared by Survivors, Ridden Mounts, and Shoulder Pets.
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterStats {
    pub current: [f32; 12],
    pub max: [f32; 12],
    pub wild_pts: [u8; 12],
    pub tamed_pts: [u8; 12],
    pub has_points: bool,
    pub hypo_insulation: f32,
    pub hyper_insulation: f32,
}

impl Default for CharacterStats {
    fn default() -> Self {
        Self {
            current: [100.0; 12],
            max: [100.0; 12],
            wild_pts: [0; 12],
            tamed_pts: [0; 12],
            has_points: false,
            hypo_insulation: 0.0,
            hyper_insulation: 0.0,
        }
    }
}

impl CharacterStats {
    /// Converts UE4 `MaxStatusValues[idx]` for percentage stats (Melee=8, Speed=9, Craft=11) into `%`.
    /// Handles both raw UE4 offsets (`0.35` -> `135.0%`) and pre-converted percentages (`412.5` -> `412.5%`).
    pub fn percent_stat(&self, idx: usize) -> f32 {
        let raw = self.max.get(idx).copied().unwrap_or(0.0);
        if raw > 15.0 { raw } else { (1.0 + raw) * 100.0 }
    }

    pub fn points_label(&self, idx: usize) -> Option<String> {
        if !self.has_points {
            return None;
        }
        let w = *self.wild_pts.get(idx)?;
        let t = *self.tamed_pts.get(idx)?;
        if w == 0 && t == 0 {
            None
        } else if t == 0 {
            Some(format!("({w})"))
        } else {
            Some(format!("({w}+{t})"))
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InspectItem {
    /// Equipment type (`0..8`) for armor/saddle or hotbar index (`0..9`) for hotbar slots.
    pub slot: u8,
    pub name: String,
    pub class_name: String,
    /// Full UE4 blueprint path (e.g. `/Game/PrimalEarth/CoreBlueprints/Items/.../PrimalItemArmor_PteroSaddle.PrimalItemArmor_PteroSaddle_C`)
    /// resolved live via `UClass` CDO `+ 0x05f0` -> real `UPrimalItem::ItemIcon` `UTexture2D*`!
    pub bp_path: String,
    pub quality: u8,
    pub rating: f32,
    pub durability: f32,
    pub max_durability: f32,
    pub stat_val: f32,
    pub quantity: i32,
    pub is_active: bool,
    pub is_bp: bool,
    pub is_tek: bool,
}

impl InspectItem {
    pub fn durability_frac(&self) -> Option<f32> {
        if self.max_durability > 0.0 {
            Some((self.durability / self.max_durability).clamp(0.0, 1.0))
        } else {
            None
        }
    }

    /// Maps known item classes/names to stable preview icon keys while binding live `UPrimalItem::ItemIcon` in-game.
    pub fn icon_texture_ref(&self) -> TextureRef {
        let native_res = if !self.bp_path.is_empty() {
            resolve_item_icon(&self.bp_path)
        } else {
            0
        };
        TextureRef::ItemIcon { key: infer_preview_icon_key(&self.class_name, &self.name), native_res }
    }
}

fn infer_preview_icon_key(class_name: &str, name: &str) -> &'static str {
    let hay = format!("{} {}", class_name, name).to_ascii_lowercase();
    if hay.contains("ptero") && hay.contains("saddle") {
        "item_ptera_saddle"
    } else if hay.contains("tekhelmet") || hay.contains("tek helmet") {
        "item_tek_helmet"
    } else if hay.contains("metalshirt") || hay.contains("flak chest") || hay.contains("tekshirt") {
        "item_flak_chest"
    } else if hay.contains("metalpants") || hay.contains("flak leg") || hay.contains("tekpants") {
        "item_flak_pants"
    } else if hay.contains("metalboots") || hay.contains("flak boot") || hay.contains("tekboots") {
        "item_flak_boots"
    } else if hay.contains("metalgloves") || hay.contains("flak gaunt") || hay.contains("tekgloves") {
        "item_flak_gloves"
    } else if hay.contains("shield") {
        "item_riot_shield"
    } else if hay.contains("sniper") {
        "item_fab_sniper"
    } else if hay.contains("shotgun") || hay.contains("pump shot") {
        "item_pump_shotgun"
    } else if hay.contains("tekrifle") || hay.contains("tek rifle") {
        "item_tek_rifle"
    } else if hay.contains("healsoup") || hay.contains("med brew") || hay.contains("medical brew") {
        "item_med_brew"
    } else if hay.contains("bola") {
        "item_bola"
    } else if hay.contains("cryo") {
        "item_cryopod"
    } else if hay.contains("spyglass") {
        "item_spyglass"
    } else if hay.contains("grapple") {
        "item_grapple"
    } else if hay.contains("chute") || hay.contains("parachute") {
        "item_parachute"
    } else if hay.contains("canteen") {
        "item_canteen"
    } else {
        "item_generic"
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InspectDino {
    pub species: String,
    pub class_name: String,
    pub custom_name: String,
    pub level: u32,
    pub hp: f32,
    pub max_hp: f32,
    pub saddle_armor: Option<f32>,
    pub saddle_quality: u8,
    pub saddle_item: Option<InspectItem>,
    pub stats: Option<CharacterStats>,
    pub is_female: Option<bool>,
    pub imprint_pct: Option<f32>,
    pub imprinter: String,
    pub color_regions: [u8; 6],
}

impl InspectDino {
    pub fn display_name(&self) -> &str {
        if !self.custom_name.is_empty() {
            &self.custom_name
        } else {
            &self.species
        }
    }

    pub fn effective_saddle(&self) -> Option<InspectItem> {
        if let Some(ref it) = self.saddle_item {
            return Some(it.clone());
        }
        let arm = self.saddle_armor?;
        Some(InspectItem {
            slot: 5,
            name: format!("{} Saddle", self.species),
            class_name: format!("PrimalItemArmor_{}Saddle_C", self.species),
            bp_path: String::new(),
            quality: self.saddle_quality,
            rating: 0.0,
            durability: 100.0,
            max_durability: 100.0,
            stat_val: arm,
            quantity: 1,
            is_active: false,
            is_bp: false,
            is_tek: false,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerLoadout {
    pub steam_id: u64,
    pub pid: i64,
    pub name: String,
    pub tribe: String,
    pub level: u32,
    pub hp: f32,
    pub max_hp: f32,
    pub is_live_rig: bool,
    pub is_female: Option<bool>,
    pub stats: Option<CharacterStats>,
    pub equipped: Vec<InspectItem>,
    pub hotbar: Vec<Option<InspectItem>>,
    pub shoulder_pet: Option<InspectDino>,
    pub mount: Option<InspectDino>,
}

impl Default for PlayerLoadout {
    fn default() -> Self {
        Self {
            steam_id: 0,
            pid: 0,
            name: String::new(),
            tribe: String::new(),
            level: 1,
            hp: 100.0,
            max_hp: 100.0,
            is_live_rig: false,
            is_female: None,
            stats: None,
            equipped: Vec::new(),
            hotbar: vec![None; 10],
            shoulder_pet: None,
            mount: None,
        }
    }
}

impl PlayerLoadout {
    pub fn total_armor(&self) -> f32 {
        self.equipped.iter().map(|it| it.stat_val.max(0.0)).sum()
    }
}

// ---------------------------------------------------------------------------
// Chunk Reassembler & Zero-Dependency Loadout JSON Parser (Backwards + Additive)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct InspectChunkAssembler {
    expected_total: usize,
    parts: BTreeMap<usize, String>,
}

impl InspectChunkAssembler {
    /// Accepts `inspect_part <seq>/<total> <payload>` (`1`-based `seq`) and returns the
    /// complete reassembled JSON string once all parts arrive.
    pub fn push_part(&mut self, arg: &str) -> Option<String> {
        let (hdr, payload) = arg.split_once(' ')?;
        let (seq_s, tot_s) = hdr.split_once('/')?;
        let seq: usize = seq_s.trim().parse().ok()?;
        let total: usize = tot_s.trim().parse().ok()?;
        if seq == 0 || total == 0 || total > 32 || seq > total {
            return None;
        }
        if seq == 1 || self.expected_total != total {
            self.parts.clear();
            self.expected_total = total;
        }
        self.parts.insert(seq, payload.to_string());
        if self.parts.len() == self.expected_total {
            let mut full = String::new();
            for i in 1..=self.expected_total {
                full.push_str(self.parts.get(&i)?);
            }
            self.parts.clear();
            self.expected_total = 0;
            Some(full)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

impl JVal {
    fn get(&self, key: &str) -> Option<&JVal> {
        if let Self::Obj(entries) = self {
            entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }
    fn as_str(&self) -> Option<&str> {
        if let Self::Str(s) = self { Some(s) } else { None }
    }
    fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Num(n) => Some(*n as f32),
            Self::Str(s) => s.parse().ok(),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) => Some((*n).max(0.0).round() as u64),
            Self::Str(s) => s.parse().ok(),
            _ => None,
        }
    }
    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Num(n) => Some(n.round() as i64),
            Self::Str(s) => s.parse().ok(),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Num(n) => Some(*n != 0.0),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[JVal]> {
        if let Self::Arr(a) = self { Some(a) } else { None }
    }
}

struct JParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { b: s.as_bytes(), i: 0 }
    }
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.b.get(self.i).copied()
    }
    fn eat(&mut self, lit: &[u8]) -> bool {
        self.skip_ws();
        if self.b[self.i..].starts_with(lit) {
            self.i += lit.len();
            true
        } else {
            false
        }
    }
    fn parse_val(&mut self, depth: u8) -> Option<JVal> {
        if depth > 12 {
            return None;
        }
        match self.peek()? {
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b'"' => self.parse_str().map(JVal::Str),
            b't' => self.eat(b"true").then_some(JVal::Bool(true)),
            b'f' => self.eat(b"false").then_some(JVal::Bool(false)),
            b'n' => self.eat(b"null").then_some(JVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(JVal::Num),
            _ => None,
        }
    }
    fn parse_str(&mut self) -> Option<String> {
        self.skip_ws();
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.b.get(self.i)?;
                    self.i += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        other => out.push(other as char),
                    }
                }
                other => out.push(other as char),
            }
        }
        None
    }
    fn parse_num(&mut self) -> Option<f64> {
        self.skip_ws();
        let start = self.i;
        while self.i < self.b.len()
            && (self.b[self.i].is_ascii_digit() || matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.i += 1;
        }
        std::str::from_utf8(&self.b[start..self.i]).ok()?.parse().ok()
    }
    fn parse_arr(&mut self, depth: u8) -> Option<JVal> {
        self.i += 1;
        let mut out = Vec::new();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Some(JVal::Arr(out));
        }
        loop {
            out.push(self.parse_val(depth)?);
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(JVal::Arr(out));
                }
                _ => return None,
            }
        }
    }
    fn parse_obj(&mut self, depth: u8) -> Option<JVal> {
        self.i += 1;
        let mut out = Vec::new();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Some(JVal::Obj(out));
        }
        loop {
            let k = self.parse_str()?;
            if self.peek() != Some(b':') {
                return None;
            }
            self.i += 1;
            let v = self.parse_val(depth)?;
            out.push((k, v));
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(JVal::Obj(out));
                }
                _ => return None,
            }
        }
    }
}

fn parse_stats_jval(v: &JVal) -> Option<CharacterStats> {
    let mut st = CharacterStats::default();
    let mut any = false;
    // 1. Nested array layout (`cur`, `max`, `wpts`, `tpts`, `ins`)
    if let Some(arr) = v.get("cur").or_else(|| v.get("current")).and_then(JVal::as_arr) {
        for (i, x) in arr.iter().take(12).enumerate() {
            if let Some(val) = x.as_f32() {
                st.current[i] = val;
                any = true;
            }
        }
    }
    if let Some(arr) = v.get("max").and_then(JVal::as_arr) {
        for (i, x) in arr.iter().take(12).enumerate() {
            if let Some(val) = x.as_f32() {
                st.max[i] = val;
                any = true;
            }
        }
    }
    if let Some(arr) = v
        .get("wpts")
        .or_else(|| v.get("wild_pts"))
        .or_else(|| v.get("wild"))
        .and_then(JVal::as_arr)
    {
        for (i, x) in arr.iter().take(12).enumerate() {
            if let Some(val) = x.as_u64() {
                st.wild_pts[i] = val.min(255) as u8;
                st.has_points = true;
                any = true;
            }
        }
    }
    if let Some(arr) = v
        .get("tpts")
        .or_else(|| v.get("tamed_pts"))
        .or_else(|| v.get("tamed"))
        .and_then(JVal::as_arr)
    {
        for (i, x) in arr.iter().take(12).enumerate() {
            if let Some(val) = x.as_u64() {
                st.tamed_pts[i] = val.min(255) as u8;
                st.has_points = true;
                any = true;
            }
        }
    }
    if let Some(arr) = v.get("ins").and_then(JVal::as_arr) {
        st.hypo_insulation = arr.first().and_then(JVal::as_f32).unwrap_or(0.0);
        st.hyper_insulation = arr.get(1).and_then(JVal::as_f32).unwrap_or(0.0);
        any = true;
    }

    // 2. Flat `livemods/src/map_inspect.rs` fields (`survivor` / `mount` / `pet` objects)
    let flat_pairs: [(&str, &str, usize); 7] = [
        ("hp", "max_hp", 0),
        ("stam", "max_stam", 1),
        ("torpor", "max_torpor", 2),
        ("oxy", "max_oxy", 3),
        ("food", "max_food", 4),
        ("water", "max_water", 5),
        ("weight", "max_weight", 7),
    ];
    for (cur_k, max_k, idx) in flat_pairs {
        if let Some(cur) = v.get(cur_k).and_then(JVal::as_f32) {
            st.current[idx] = cur;
            any = true;
        }
        if let Some(mx) = v.get(max_k).and_then(JVal::as_f32) {
            st.max[idx] = mx;
            any = true;
        }
    }
    if let Some(m) = v.get("melee_pct").and_then(JVal::as_f32) {
        st.current[8] = m;
        st.max[8] = m;
        any = true;
    }
    if let Some(sp) = v.get("speed_pct").and_then(JVal::as_f32) {
        st.current[9] = sp;
        st.max[9] = sp;
        any = true;
    }
    if let Some(ft) = v.get("fort").and_then(JVal::as_f32) {
        st.current[10] = ft;
        st.max[10] = ft;
        any = true;
    }
    if let Some(cr) = v.get("craft_pct").and_then(JVal::as_f32) {
        st.current[11] = cr;
        st.max[11] = cr;
        any = true;
    }
    if let Some(hypo) = v.get("hypo").and_then(JVal::as_f32) {
        st.hypo_insulation = hypo;
        any = true;
    }
    if let Some(hyper) = v.get("hyper").and_then(JVal::as_f32) {
        st.hyper_insulation = hyper;
        any = true;
    }
    any.then_some(st)
}

fn parse_item_jval(v: &JVal, default_slot: u8) -> Option<InspectItem> {
    if matches!(v, JVal::Null) {
        return None;
    }
    let name = v.get("name").or_else(|| v.get("n")).and_then(JVal::as_str)?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let slot = v
        .get("slot")
        .or_else(|| v.get("eq"))
        .or_else(|| v.get("s"))
        .and_then(JVal::as_u64)
        .map_or(default_slot, |n| n as u8);
    let class_name = v
        .get("cls")
        .or_else(|| v.get("class"))
        .and_then(JVal::as_str)
        .unwrap_or("")
        .to_string();
    // `"bp"` can be either a full blueprint path string (new server) or a bool `bIsBlueprint` (older server).
    let (bp_path, is_bp) = match v.get("bp") {
        Some(JVal::Str(s)) => (s.clone(), v.get("is_bp").and_then(JVal::as_bool).unwrap_or(false)),
        Some(JVal::Bool(b)) => (
            v.get("bp_path").and_then(JVal::as_str).unwrap_or("").to_string(),
            *b,
        ),
        _ => (
            v.get("bp_path").and_then(JVal::as_str).unwrap_or("").to_string(),
            v.get("is_bp").and_then(JVal::as_bool).unwrap_or(false),
        ),
    };
    let quality = v.get("q").or_else(|| v.get("quality")).and_then(JVal::as_u64).unwrap_or(0) as u8;
    let rating = v.get("r").or_else(|| v.get("rating")).and_then(JVal::as_f32).unwrap_or(0.0);
    let durability = v.get("dur").or_else(|| v.get("d")).and_then(JVal::as_f32).unwrap_or(0.0);
    let max_durability = v
        .get("max_dur")
        .or_else(|| v.get("mdur"))
        .or_else(|| v.get("md"))
        .and_then(JVal::as_f32)
        .unwrap_or(0.0);
    let stat_val = v
        .get("stat")
        .or_else(|| v.get("armor"))
        .or_else(|| v.get("arm"))
        .or_else(|| v.get("dmg"))
        .and_then(JVal::as_f32)
        .unwrap_or(0.0);
    let quantity = v.get("qty").and_then(JVal::as_i64).unwrap_or(1) as i32;
    let is_active = v.get("active").or_else(|| v.get("act")).and_then(JVal::as_bool).unwrap_or(false);
    let is_tek = v.get("tek").and_then(JVal::as_bool).unwrap_or(false);
    Some(InspectItem {
        slot,
        name,
        class_name,
        bp_path,
        quality,
        rating,
        durability,
        max_durability,
        stat_val,
        quantity,
        is_active,
        is_bp,
        is_tek,
    })
}

fn parse_dino_jval(v: &JVal) -> Option<InspectDino> {
    if matches!(v, JVal::Null) {
        return None;
    }
    let species = v
        .get("species")
        .or_else(|| v.get("sp"))
        .and_then(JVal::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let custom_name = v
        .get("name")
        .or_else(|| v.get("n"))
        .and_then(JVal::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if species.is_empty() && custom_name.is_empty() {
        return None;
    }
    let class_name = v.get("cls").or_else(|| v.get("class")).and_then(JVal::as_str).unwrap_or("").to_string();
    let level = v.get("lvl").or_else(|| v.get("level")).and_then(JVal::as_u64).unwrap_or(1) as u32;
    let (hp, max_hp) = if let Some(arr) = v.get("hp").and_then(JVal::as_arr) {
        (
            arr.first().and_then(JVal::as_f32).unwrap_or(100.0),
            arr.get(1).and_then(JVal::as_f32).unwrap_or(100.0),
        )
    } else {
        (
            v.get("hp").and_then(JVal::as_f32).unwrap_or(100.0),
            v.get("max_hp").and_then(JVal::as_f32).unwrap_or(100.0),
        )
    };
    let (saddle_item, saddle_armor, saddle_quality) = match v.get("saddle") {
        Some(obj @ JVal::Obj(_)) => {
            let parsed = parse_item_jval(obj, 5);
            let arm = parsed.as_ref().and_then(|s| (s.stat_val > 0.0).then_some(s.stat_val).or_else(|| (s.rating > 0.0).then_some(s.rating)));
            let q = parsed.as_ref().map_or(0, |s| s.quality);
            (parsed, arm, q)
        }
        other => (
            None,
            other.or_else(|| v.get("saddle_armor")).and_then(JVal::as_f32),
            v.get("saddle_q").and_then(JVal::as_u64).unwrap_or(0) as u8,
        ),
    };
    let stats = v.get("stats").and_then(parse_stats_jval).or_else(|| parse_stats_jval(v));
    let is_female = v.get("female").or_else(|| v.get("f")).and_then(JVal::as_bool);
    let imprint_pct = v
        .get("imprint_pct")
        .and_then(JVal::as_f32)
        .or_else(|| {
            v.get("imprint")
                .or_else(|| v.get("imp"))
                .and_then(JVal::as_f32)
                .map(|x| if x <= 1.01 { x * 100.0 } else { x })
        });
    let imprinter = v.get("imprinter").and_then(JVal::as_str).unwrap_or("").to_string();
    let mut color_regions = [0u8; 6];
    if let Some(arr) = v.get("colors").or_else(|| v.get("clr")).and_then(JVal::as_arr) {
        for (i, c) in arr.iter().take(6).enumerate() {
            color_regions[i] = c.as_u64().unwrap_or(0).min(255) as u8;
        }
    }
    Some(InspectDino {
        species: if species.is_empty() { custom_name.clone() } else { species },
        class_name,
        custom_name,
        level,
        hp,
        max_hp: max_hp.max(1.0),
        saddle_armor,
        saddle_quality,
        saddle_item,
        stats,
        is_female,
        imprint_pct,
        imprinter,
        color_regions,
    })
}

/// Parses server `inspect_res <json>` / `inspect_data <json>` payload into either a typed
/// `PlayerLoadout` or a human-readable error message when `"ok": false`.
pub fn parse_inspect_response(raw: &str) -> Result<PlayerLoadout, String> {
    let root = JParser::new(raw.trim())
        .parse_val(0)
        .ok_or_else(|| "Malformed inspect response".to_string())?;
    if root.get("ok").and_then(JVal::as_bool) == Some(false) {
        let code = root.get("err").and_then(JVal::as_str).unwrap_or("unavailable");
        let friendly = match code {
            "forbidden" => "Inspect blocked by server visibility policy",
            "not_found" => "Player is no longer online",
            "rate_limited" => "Inspect rate-limited — try again",
            other => other,
        };
        return Err(friendly.to_string());
    }
    let pid = root.get("pid").and_then(JVal::as_i64).unwrap_or(0);
    let steam_id = root
        .get("steam")
        .or_else(|| root.get("steam64"))
        .or_else(|| root.get("s64"))
        .and_then(JVal::as_u64)
        .unwrap_or_else(|| if pid > 76561190000000000 { pid as u64 } else { 0 });
    let name = root
        .get("name")
        .or_else(|| root.get("n"))
        .or_else(|| root.get("survivor").and_then(|s| s.get("name")))
        .and_then(JVal::as_str)
        .ok_or_else(|| "Missing player name in inspect response".to_string())?
        .trim()
        .to_string();
    let tribe = root
        .get("tribe")
        .or_else(|| root.get("tr"))
        .or_else(|| root.get("survivor").and_then(|s| s.get("tribe")))
        .and_then(JVal::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let level = root
        .get("lvl")
        .or_else(|| root.get("level"))
        .or_else(|| root.get("survivor").and_then(|s| s.get("level")))
        .and_then(JVal::as_u64)
        .unwrap_or(1) as u32;
    let (hp, max_hp) = if let Some(arr) = root.get("hp").and_then(JVal::as_arr) {
        (
            arr.first().and_then(JVal::as_f32).unwrap_or(100.0),
            arr.get(1).and_then(JVal::as_f32).unwrap_or(100.0).max(1.0),
        )
    } else if let Some(surv) = root.get("survivor") {
        (
            surv.get("hp").and_then(JVal::as_f32).unwrap_or(100.0),
            surv.get("max_hp").and_then(JVal::as_f32).unwrap_or(100.0).max(1.0),
        )
    } else {
        (100.0, 100.0)
    };
    let is_female = root.get("female").or_else(|| root.get("f")).and_then(JVal::as_bool);
    let stats = root
        .get("survivor")
        .and_then(parse_stats_jval)
        .or_else(|| root.get("stats").and_then(parse_stats_jval))
        .or_else(|| parse_stats_jval(&root));

    let mut equipped = Vec::new();
    if let Some(arr) = root.get("eq").and_then(JVal::as_arr) {
        for (i, item) in arr.iter().enumerate() {
            if let Some(parsed) = parse_item_jval(item, i as u8) {
                equipped.push(parsed);
            }
        }
    }

    let mut hotbar = vec![None; 10];
    if let Some(arr) = root.get("hb").and_then(JVal::as_arr) {
        for (i, item) in arr.iter().enumerate() {
            if let Some(parsed) = parse_item_jval(item, i as u8) {
                let idx = (parsed.slot as usize).min(9);
                hotbar[idx] = Some(parsed);
            }
        }
    }

    let shoulder_pet = root.get("pet").and_then(parse_dino_jval);
    let mount = root.get("mount").and_then(parse_dino_jval);

    Ok(PlayerLoadout {
        steam_id,
        pid,
        name,
        tribe,
        level,
        hp,
        max_hp,
        is_live_rig: false,
        is_female,
        stats,
        equipped,
        hotbar,
        shoulder_pet,
        mount,
    })
}

/// Parses server `inspect_res <json>` / `inspect_data <json>` payload into a typed `PlayerLoadout`.
#[allow(dead_code)]
pub fn parse_inspect_json(raw: &str) -> Option<PlayerLoadout> {
    parse_inspect_response(raw).ok()
}

// ---------------------------------------------------------------------------
// Live Animated 3D `UPreviewImage` Scene Manager (with safe teardown & fallback)
// ---------------------------------------------------------------------------

const SYM_PREVIEW_STATIC_CLASS: &str = "?StaticClass@UPreviewImage@@SAPEAVUClass@@XZ";
const SYM_STATIC_CONSTRUCT_OBJECT: &str =
    "?StaticConstructObject@@YAPEAVUObject@@PEAVUClass@@PEAV1@VFName@@W4EObjectFlags@@1_NPEAUFObjectInstancingGraph@@@Z";
const SYM_GET_TRANSIENT_PKG: &str = "?GetTransientPackage@@YAPEAVUPackage@@XZ";
const SYM_PREVIEW_INIT: &str = "?Init@UPreviewImage@@UEAAXPEAVUWorld@@@Z";
const SYM_PREVIEW_SET_MESH: &str = "?SetPreviewMesh@UPreviewImage@@UEAAXPEAVUMeshComponent@@@Z";
const SYM_PREVIEW_CLEANUP: &str = "?CleanUp@UPreviewImage@@UEAAXXZ";
const SYM_PREVIEW_ADD_COMP: &str = "?AddComponent@FPreviewScene@@QEAAXPEAVUActorComponent@@AEBVFTransform@@@Z";
const SYM_UWORLD_TICK: &str = "?Tick@UWorld@@QEAAXW4ELevelTick@@M@Z";
const SYM_SET_WORLD_LOC: &str = "?SetWorldLocation@USceneComponent@@QEAAXVFVector@@_N@Z";
const SYM_SET_WORLD_ROT: &str = "?SetWorldRotation@USceneComponent@@QEAAXAEBVFQuat@@_N@Z";

const RF_ROOT_SET: u32 = 0x0000_0080;
const LEVELTICK_ALL: i32 = 2;

type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type GetTransientPkgFn = unsafe extern "system" fn() -> *mut c_void;
type StaticConstructFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u64,
    u32,
    *mut c_void,
    bool,
    *mut c_void,
) -> *mut c_void;
type PreviewInitFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type PreviewSetMeshFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
type PreviewCleanUpFn = unsafe extern "system" fn(*mut c_void);
type AddComponentFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const FTransform);
type WorldTickFn = unsafe extern "system" fn(*mut c_void, i32, f32);
type SetWorldLocFn = unsafe extern "system" fn(*mut c_void, *const [f32; 3], bool);
type SetWorldRotFn = unsafe extern "system" fn(*mut c_void, *const [f32; 4], bool);

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct FTransform {
    rotation: [f32; 4],
    translation: [f32; 3],
    _pad0: f32,
    scale3d: [f32; 3],
    _pad1: f32,
}

impl FTransform {
    fn from_translation(t: [f32; 3], scale: f32) -> Self {
        Self {
            rotation: [0.0, 0.0, 0.0, 1.0],
            translation: t,
            _pad0: 0.0,
            scale3d: [scale, scale, scale],
            _pad1: 0.0,
        }
    }
}

struct Preview3DFns {
    static_class: StaticClassFn,
    construct_obj: StaticConstructFn,
    transient_pkg: GetTransientPkgFn,
    init: PreviewInitFn,
    set_mesh: PreviewSetMeshFn,
    cleanup: PreviewCleanUpFn,
    add_component: Option<AddComponentFn>,
    world_tick: WorldTickFn,
    set_world_loc: Option<SetWorldLocFn>,
    set_world_rot: Option<SetWorldRotFn>,
}

static PREVIEW_FNS: OnceLock<Option<Preview3DFns>> = OnceLock::new();

fn resolve_preview_fns() -> Option<&'static Preview3DFns> {
    PREVIEW_FNS
        .get_or_init(|| {
            let (Some(sc), Some(co), Some(tp), Some(init), Some(sm), Some(cu), Some(wt)) = (
                sym(SYM_PREVIEW_STATIC_CLASS),
                sym(SYM_STATIC_CONSTRUCT_OBJECT),
                sym(SYM_GET_TRANSIENT_PKG),
                sym(SYM_PREVIEW_INIT),
                sym(SYM_PREVIEW_SET_MESH),
                sym(SYM_PREVIEW_CLEANUP),
                sym(SYM_UWORLD_TICK),
            ) else {
                crate::log("inspect: UPreviewImage symbols incomplete; using ARK silhouette fallback");
                return None;
            };
            Some(unsafe {
                Preview3DFns {
                    static_class: std::mem::transmute(sc),
                    construct_obj: std::mem::transmute(co),
                    transient_pkg: std::mem::transmute(tp),
                    init: std::mem::transmute(init),
                    set_mesh: std::mem::transmute(sm),
                    cleanup: std::mem::transmute(cu),
                    add_component: sym(SYM_PREVIEW_ADD_COMP).map(|a| std::mem::transmute(a)),
                    world_tick: std::mem::transmute(wt),
                    set_world_loc: sym(SYM_SET_WORLD_LOC).map(|a| std::mem::transmute(a)),
                    set_world_rot: sym(SYM_SET_WORLD_ROT).map(|a| std::mem::transmute(a)),
                }
            })
        })
        .as_ref()
}

/// Manages one GC-rooted `UPreviewImage` instance for live animated 3D character/pet/mount rendering.
#[derive(Default)]
pub struct Preview3DHost {
    preview_obj: usize,
    bound_mesh: usize,
    bound_extra_mesh: usize,
}

impl Preview3DHost {
    /// Initializes or updates the isolated `UPreviewImage` scene on the Game Thread.
    ///
    /// # Safety
    /// Must only be called on the Game Thread with valid UE4 pointers (`world`, `primary_mesh`, optional `extra_mesh`).
    pub unsafe fn update_and_tick(
        &mut self,
        world: *mut c_void,
        primary_mesh: *mut c_void,
        extra_mesh: Option<*mut c_void>,
        orbit_yaw_deg: f32,
        orbit_pitch_deg: f32,
        zoom_dist: f32,
        dt_s: f32,
    ) -> usize {
        let Some(f) = (unsafe { self.bind_and_tick(world, primary_mesh, extra_mesh, dt_s) }) else {
            return 0;
        };
        let cap = GamePtr::<u8>::new(self.preview_obj).and_then(|o| o.read_at::<usize>(UPreviewImage_CaptureComponent)).and_then(GamePtr::<u8>::new);
        if let Some(cap) = cap {
            let (loc, quat) = compute_orbit_camera(orbit_yaw_deg, orbit_pitch_deg, zoom_dist);
            if let Some(set_loc) = f.set_world_loc {
                unsafe { set_loc(cap.as_mut_ptr().cast(), &loc, false) };
            }
            if let Some(set_rot) = f.set_world_rot {
                unsafe { set_rot(cap.as_mut_ptr().cast(), &quat, false) };
            }
        }

        self.render_target_res()
    }

    /// Shows the whole of one mesh, however big its creature, and says where its picture is.
    pub fn portrait(&mut self, world: GamePtr<c_void>, mesh: GamePtr<c_void>, dt_s: f32) -> usize {
        /// A long lens, so a big animal is not bent out of shape.
        const FOV_DEG: f32 = 30.0;
        // SAFETY: a live world and mesh component, on the game thread's HUD draw.
        let Some(f) = (unsafe { self.bind_and_tick(world.as_mut_ptr(), mesh.as_mut_ptr(), None, dt_s) }) else {
            return 0;
        };
        let part = |off: usize| GamePtr::<u8>::new(self.preview_obj).and_then(|o| o.read_at::<usize>(off)).and_then(GamePtr::<u8>::new);
        if let (Some(shown), Some(cap)) = (part(UPreviewImage_PreviewMesh), part(UPreviewImage_CaptureComponent)) {
            // FBoxSphereBounds: origin, box extent, sphere radius.
            let bounds = shown.read_at::<[f32; 7]>(USceneComponent_Bounds).unwrap_or_default();
            let (origin, radius) = ([bounds[0], bounds[1], bounds[2]], bounds[6]);
            if radius.is_finite() && radius > 1.0 {
                let distance = radius / (FOV_DEG.to_radians() * 0.5).sin();
                let (orbit, quat) = compute_orbit_camera(35.0, 8.0, 100.0);
                let around = [orbit[0], orbit[1], orbit[2] - 70.0];
                let length = around.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
                let loc: [f32; 3] = core::array::from_fn(|i| origin[i] + around[i] / length * distance);
                cap.write_at(USceneCaptureComponent2D_FOVAngle, FOV_DEG);
                if let (Some(set_loc), Some(set_rot)) = (f.set_world_loc, f.set_world_rot) {
                    // SAFETY: the preview's own capture component.
                    unsafe {
                        set_loc(cap.as_mut_ptr().cast(), &loc, false);
                        set_rot(cap.as_mut_ptr().cast(), &quat, false);
                    }
                }
            }
        }
        self.render_target_res()
    }

    /// ARK's own copy of the mesh, the one its preview shows; never the mesh it was given.
    pub fn copy(&self) -> Option<GamePtr<c_void>> {
        let shown = GamePtr::<u8>::new(self.preview_obj)?.read_at::<usize>(UPreviewImage_PreviewMesh)?;
        GamePtr::new(shown).filter(|_| shown != self.bound_mesh)
    }

    /// Has the next [`Self::portrait`] copy its mesh afresh.
    pub fn copy_again(&mut self) {
        self.bound_mesh = 0;
    }

    /// The preview with these meshes in it, its own little world moved on by `dt_s`.
    unsafe fn bind_and_tick(&mut self, world: *mut c_void, primary_mesh: *mut c_void, extra_mesh: Option<*mut c_void>, dt_s: f32) -> Option<&'static Preview3DFns> {
        let Some(f) = resolve_preview_fns() else {
            return None;
        };
        if (world as usize) < 0x10000 || (primary_mesh as usize) < 0x10000 {
            return None;
        }
        if self.preview_obj < 0x10000 {
            let cls = unsafe { (f.static_class)() };
            let outer = unsafe { (f.transient_pkg)() };
            if (cls as usize) < 0x10000 || (outer as usize) < 0x10000 {
                return None;
            }
            let obj = unsafe {
                (f.construct_obj)(
                    cls,
                    outer,
                    0,
                    RF_ROOT_SET,
                    std::ptr::null_mut(),
                    false,
                    std::ptr::null_mut(),
                )
            };
            if (obj as usize) < 0x10000 {
                return None;
            }
            unsafe { (f.init)(obj, world) };
            self.preview_obj = obj as usize;
            self.bound_mesh = 0;
            self.bound_extra_mesh = 0;
        }

        let obj = self.preview_obj as *mut c_void;
        let extra_addr = extra_mesh.map_or(0, |p| p as usize);
        if self.bound_mesh != primary_mesh as usize || self.bound_extra_mesh != extra_addr {
            unsafe { (f.set_mesh)(obj, primary_mesh) };
            self.bound_mesh = primary_mesh as usize;
            self.bound_extra_mesh = extra_addr;
            if extra_addr >= 0x10000 {
                if let Some(add_comp) = f.add_component {
                    let preview_scene: *mut c_void = unsafe { crate::ue::read(obj, UPreviewImage_PreviewScene) };
                    if (preview_scene as usize) >= 0x10000 {
                        let xf = FTransform::from_translation([0.0, 58.0, 42.0], 0.85);
                        unsafe { add_comp(preview_scene, extra_addr as *mut c_void, &xf) };
                    }
                }
            }
        }

        let preview_world: *mut c_void = unsafe { crate::ue::read(obj, UPreviewImage_PreviewWorld) };
        if (preview_world as usize) >= 0x10000 {
            unsafe { (f.world_tick)(preview_world, LEVELTICK_ALL, dt_s.clamp(0.001, 0.05)) };
        }

        Some(f)
    }

    pub fn render_target_res(&self) -> usize {
        if self.preview_obj < 0x10000 {
            return 0;
        }
        let rt: *const c_void = unsafe { crate::ue::read(self.preview_obj as *const c_void, UPreviewImage_RenderTarget) };
        if (rt as usize) < 0x10000 {
            return 0;
        }
        let res: *const c_void = unsafe { crate::ue::read(rt, UTexture_Resource) };
        if (res as usize) >= 0x10000 { res as usize } else { 0 }
    }

    pub fn cleanup(&mut self) {
        if self.preview_obj < 0x10000 {
            self.bound_mesh = 0;
            self.bound_extra_mesh = 0;
            return;
        }
        let obj = self.preview_obj as *mut c_void;
        if let Some(f) = resolve_preview_fns() {
            unsafe { (f.cleanup)(obj) };
        }
        let flags_ptr = unsafe { (obj as *mut u8).add(UObjectBase_ObjectFlags) as *mut u32 };
        unsafe { *flags_ptr &= !RF_ROOT_SET };
        self.preview_obj = 0;
        self.bound_mesh = 0;
        self.bound_extra_mesh = 0;
    }
}

/// Computes orbit camera `(location, quaternion)` looking back at `(0, 0, 70)` on a clean turntable sphere.
pub fn compute_orbit_camera(yaw_deg: f32, pitch_deg: f32, dist: f32) -> ([f32; 3], [f32; 4]) {
    let r = dist.clamp(90.0, 420.0);
    let yaw = yaw_deg.to_radians();
    let pitch = pitch_deg.clamp(-45.0, 45.0).to_radians();
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let loc = [r * cp * cy, r * cp * sy, 70.0 + r * sp];
    let look_yaw = (yaw_deg + 180.0).to_radians() * 0.5;
    let look_pitch = (-pitch_deg).clamp(-45.0, 45.0).to_radians() * 0.5;
    let (sy2, cy2) = look_yaw.sin_cos();
    let (sp2, cp2) = look_pitch.sin_cos();
    let quat = [-sp2 * sy2, sp2 * cy2, cp2 * sy2, cp2 * cy2];
    (loc, quat)
}

// ---------------------------------------------------------------------------
// ARK-Native Inspect Panel State & Pure `DrawList` Renderer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectViewMode {
    Character,
    Mount,
    Pet,
}

#[derive(Clone, Debug)]
pub struct InspectPanelState {
    pub open: bool,
    pub target_name: String,
    pub target_query_id: String,
    pub loadout: Option<PlayerLoadout>,
    pub error_msg: Option<String>,
    pub view_mode: InspectViewMode,
    pub orbit_yaw_deg: f32,
    pub orbit_pitch_deg: f32,
    pub zoom_dist: f32,
    pub dragging_orbit: bool,
    pub last_orbit_cursor: [f32; 2],
}

impl Default for InspectPanelState {
    fn default() -> Self {
        Self {
            open: false,
            target_name: String::new(),
            target_query_id: String::new(),
            loadout: None,
            error_msg: None,
            view_mode: InspectViewMode::Character,
            orbit_yaw_deg: 28.0,
            orbit_pitch_deg: 8.0,
            zoom_dist: 195.0,
            dragging_orbit: false,
            last_orbit_cursor: [0.0, 0.0],
        }
    }
}

impl InspectPanelState {
    pub fn open_for(&mut self, query_id: String, name: String) {
        self.open = true;
        self.target_query_id = query_id;
        self.target_name = name;
        self.loadout = None;
        self.error_msg = None;
        self.view_mode = InspectViewMode::Character;
        self.dragging_orbit = false;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.error_msg = None;
        self.dragging_orbit = false;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InspectPanelHit {
    pub panel: ModalRect,
    pub close_btn: ModalRect,
    pub viewport: ModalRect,
    pub tab_char: Option<ModalRect>,
    pub tab_mount: Option<ModalRect>,
    pub tab_pet: Option<ModalRect>,
}

/// Formats numbers with ARK-style thousands commas (`1840.0` -> `"1,840"`, `345.2` -> `"345.2"`).
fn fmt_ark_num(v: f32, decimals: usize) -> String {
    let clamped = if v.is_finite() { v } else { 0.0 };
    let raw = if decimals == 0 {
        format!("{:.0}", clamped)
    } else {
        format!("{:.*}", decimals, clamped)
    };
    let (neg, body) = match raw.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", raw.as_str()),
    };
    let (int_part, frac_part) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let mut with_commas = String::with_capacity(int_part.len() + 4);
    let len = int_part.len();
    for (idx, ch) in int_part.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            with_commas.push(',');
        }
        with_commas.push(ch);
    }
    match frac_part {
        Some(f) => format!("{neg}{with_commas}.{f}"),
        None => format!("{neg}{with_commas}"),
    }
}

/// Maps ARK color-set indices (`1..255`) to crisp representative dino region swatch colors.
fn dino_color_swatch(id: u8) -> Color {
    match id {
        0 => Color::hex(0x0A2530, 0.70),
        1 => Color::hex(0xD92B2B, 1.0),
        2 => Color::hex(0x2B68D9, 1.0),
        3 => Color::hex(0x2ECC71, 1.0),
        4 => Color::hex(0xF1C40F, 1.0),
        5 => Color::hex(0x00E5FF, 1.0),
        6 => Color::hex(0xD946EF, 1.0),
        14 => Color::hex(0x1B2028, 1.0),
        18 => Color::hex(0xEAF6FF, 1.0),
        36 => Color::hex(0xFF6B2B, 1.0),
        42 => Color::hex(0x16A394, 1.0),
        54 => Color::hex(0x38BDF8, 1.0),
        79 => Color::hex(0x0F172A, 1.0),
        other => {
            // Deterministic muted natural ARK dino palette hash for any other color region ID.
            let r = ((other as u32 * 53 + 41) % 180 + 45) as u8;
            let g = ((other as u32 * 97 + 67) % 180 + 45) as u8;
            let b = ((other as u32 * 131 + 83) % 180 + 45) as u8;
            Color::rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
        }
    }
}

/// Draws a single ARK inventory / hotbar / saddle slot in exact `UDataListEntryButton_PrimalItem` layer order:
/// 1. `ItemNormalBox` (or `ItemSelectedBox`)
/// 2. `Slot_Item_Quality_Overlay_BG` tinted with exact 6-tier `ItemQualityDefinitions` color
/// 3. Real `UPrimalItem::ItemIcon` (`UTexture2D*`)
/// 4. `SlotEquippedBgOverlay` ice-cyan corner vignette + optional `WeaponSelectionBox`
/// 5. Top-right armor/dmg %, bottom-left qty/slot label, bottom cyan durability bar (`#80E7FF` over `#164353`).
#[allow(clippy::too_many_arguments)]
fn draw_ark_item_slot(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    item: Option<&InspectItem>,
    empty_label: &str,
    key_badge: Option<&str>,
    is_active: bool,
    stat_suffix: &str,
) {
    // 1. Base ARK slot frame (`ItemNormalBox` / `ItemSelectedBox`)
    if is_active {
        list.draw_nine_slice(x, y, w, h, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.98), tex_ref(ArkUiTex::ItemSelectedBox));
    } else {
        list.draw_ui_icon(x, y, w, h, Color::rgba(1.0, 1.0, 1.0, 0.94), ArkUiTex::ItemNormalBox);
    }

    if let Some(it) = item {
        let qcol = quality_color(it.quality);
        // 2. Soft ARK radial rarity glow (`Slot_Item_Quality_Overlay_BG` tinted by exact quality color!)
        list.draw_ui_icon(
            x + 1.0,
            y + 1.0,
            w - 2.0,
            h - 2.0,
            qcol.with_alpha(0.62),
            ArkUiTex::ItemQualityOverlay,
        );
        // Subtle 1 px rarity edge matching ARK inventory slots
        list.stroke_rect(x + 0.5, y + 0.5, w - 1.0, h - 1.0, 1.0, qcol.with_alpha(0.75));

        // 3. Real cooked `UPrimalItem::ItemIcon` texture
        let icon_pad = (w.min(h) * 0.13).clamp(4.0, 10.0);
        let icon_sz = (w.min(h) - icon_pad * 2.0).max(16.0);
        let ix = x + (w - icon_sz) * 0.5;
        let iy = y + (h - icon_sz) * 0.5 - 1.0;
        list.draw_textured_rect(
            ix,
            iy,
            icon_sz,
            icon_sz,
            0.5,
            0.5,
            0.5,
            0.5,
            0.0,
            Color::rgba(1.0, 1.0, 1.0, 0.98),
            it.icon_texture_ref(),
        );

        // 4. `SlotEquippedBgOverlay` corner cyan vignette (+ `WeaponSelectionBox` if active weapon)
        list.draw_ui_icon(x, y, w, h, Color::rgba(1.0, 1.0, 1.0, 0.70), ArkUiTex::SlotEquippedOverlay);
        if is_active {
            list.draw_ui_icon(
                x - 2.0,
                y - 2.0,
                w + 4.0,
                h + 4.0,
                palette::ARK_HIGHLIGHT,
                ArkUiTex::WeaponSelectionBox,
            );
        }

        // 5. Top-right armor / weapon dmg % readout
        if it.stat_val > 0.0 {
            let stat_str = if stat_suffix == "%" {
                format!("{:.0}%", it.stat_val)
            } else {
                format!("{:.0}", it.stat_val)
            };
            list.draw_styled_text(
                x + w - 4.0,
                y + 3.0,
                &stat_str,
                TextStyle::StatValue,
                FontKind::Small,
                0.62,
                palette::ARK_HEADER_TEXT,
                TextAlign::Right,
                false,
            );
        }

        // Stack quantity or short label
        if it.quantity > 1 {
            list.draw_styled_text(
                x + 4.0,
                y + h - 16.0,
                &format!("x{}", it.quantity),
                TextStyle::StatValue,
                FontKind::Small,
                0.62,
                palette::ARK_UI_TEXT,
                TextAlign::Left,
                false,
            );
        } else if !empty_label.is_empty() && w >= 58.0 {
            list.draw_styled_text(
                x + 4.0,
                y + 3.0,
                empty_label,
                TextStyle::HudShadowed,
                FontKind::Small,
                0.52,
                palette::ARK_MUTED_TEXT,
                TextAlign::Left,
                false,
            );
        }

        // Bottom ARK cyan durability bar (`#80E7FF` over `#164353`)
        if let Some(frac) = it.durability_frac() {
            let bar_x = x + 3.0;
            let bar_y = y + h - 6.0;
            let bar_w = (w - 6.0).max(4.0);
            list.fill_rect(bar_x, bar_y, bar_w, 3.0, palette::ARK_DURA_BG);
            let fg = if frac < 0.22 { palette::DANGER } else { palette::ARK_DURA_FG };
            list.fill_rect(bar_x, bar_y, bar_w * frac, 3.0, fg);
        }
    } else if !empty_label.is_empty() {
        list.stroke_rect(x + 0.5, y + 0.5, w - 1.0, h - 1.0, 1.0, palette::ARK_BEVEL.with_alpha(0.45));
        list.draw_styled_text(
            x + w * 0.5,
            y + h * 0.5,
            empty_label,
            TextStyle::HudShadowed,
            FontKind::Small,
            0.58,
            palette::ARK_MUTED_TEXT.with_alpha(0.55),
            TextAlign::Center,
            true,
        );
    } else {
        list.stroke_rect(x + 0.5, y + 0.5, w - 1.0, h - 1.0, 1.0, palette::ARK_BEVEL.with_alpha(0.38));
    }

    if let Some(key) = key_badge {
        list.draw_styled_text(
            x + 4.0,
            y + 3.0,
            key,
            TextStyle::StatValue,
            FontKind::Small,
            0.60,
            palette::ARK_HIGHLIGHT.with_alpha(0.88),
            TextAlign::Left,
            false,
        );
    }
}

/// Renders the ARK-Native Player + Ridden Dino (e.g. Pteranodon) Inspect Screen into `DrawList`.
pub fn draw_inspect_panel(
    list: &mut DrawList,
    state: &InspectPanelState,
    rt_native_res: usize,
    cursor: [f32; 2],
) -> Option<InspectPanelHit> {
    if !state.open {
        return None;
    }

    // Authentic ARK translucent glass inventory screen proportions (fits cleanly inside 1280x720 & 1920x1080)
    let w = (list.clip_x - 64.0).min(956.0).max(660.0);
    let h = (list.clip_y - 56.0).min(538.0).max(430.0);
    let x = ((list.clip_x - w) * 0.5).floor();
    let y = ((list.clip_y - h) * 0.5).floor();
    let pad = 14.0;

    // Soft scrim behind the inventory panel
    list.fill_rect(0.0, 0.0, list.clip_x, list.clip_y, Color::hex(0x00080D, 0.36));

    // Main ARK cyan-teal translucent glass frame (`Big_Background` + `BorderBg` + `PanelBorderHighlight`)
    draw_ark_panel(list, x, y, w, h, 0.90, true);

    // --- Header Bar (`GoBoldRegular30` title + ARK switcher tabs + `ExitIcon`) ---
    let hdr_h = 46.0;
    let close_btn = ModalRect { x: x + w - 36.0, y: y + 10.0, w: 26.0, h: 26.0 };
    let close_hover = close_btn.contains(cursor[0], cursor[1]);
    draw_ark_button(
        list,
        close_btn.x,
        close_btn.y,
        close_btn.w,
        close_btn.h,
        "",
        if close_hover { ArkBtnState::Hover } else { ArkBtnState::Normal },
        false,
        0.75,
    );
    list.draw_ui_icon(
        close_btn.x + 5.0,
        close_btn.y + 5.0,
        16.0,
        16.0,
        palette::ARK_HEADER_TEXT,
        ArkUiTex::ExitIcon,
    );

    let title_name = state
        .loadout
        .as_ref()
        .map_or(state.target_name.as_str(), |l| l.name.as_str());
    let header_title = if let Some(l) = &state.loadout {
        if l.tribe.is_empty() {
            format!("{}  •  LVL {}", title_name.to_ascii_uppercase(), l.level)
        } else {
            format!("{}  [{}]  •  LVL {}", title_name.to_ascii_uppercase(), l.tribe.to_ascii_uppercase(), l.level)
        }
    } else if state.error_msg.is_some() {
        format!("INSPECT UNAVAILABLE  •  {}", title_name.to_ascii_uppercase())
    } else {
        format!("INSPECTING {}...", title_name.to_ascii_uppercase())
    };
    list.draw_styled_text(
        x + pad,
        y + 15.0,
        &header_title,
        TextStyle::HeaderGoBold,
        FontKind::Big,
        0.92,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    if let Some(m) = state.loadout.as_ref().and_then(|l| l.mount.as_ref()) {
        let ride_sub = format!(
            "RIDING: {} ({} LVL {})",
            m.display_name().to_ascii_uppercase(),
            m.species.to_ascii_uppercase(),
            m.level
        );
        list.draw_styled_text(
            x + pad,
            y + 33.0,
            &ride_sub,
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.70,
            palette::TRIBE,
            TextAlign::Left,
            true,
        );
    }

    // Right-aligned ARK `StatsButton` tabs: SURVIVOR | MOUNT (PTERANODON) | SHOULDER PET
    let has_mount = state.loadout.as_ref().is_some_and(|l| l.mount.is_some());
    let has_pet = state.loadout.as_ref().is_some_and(|l| l.shoulder_pet.is_some());
    let mut tab_x = close_btn.x - 10.0;
    let tab_y = y + 10.0;
    let tab_h = 26.0;

    let tab_pet = if has_pet {
        let pet_lbl = state
            .loadout
            .as_ref()
            .and_then(|l| l.shoulder_pet.as_ref())
            .map_or("PET".to_string(), |p| format!("PET: {}", p.species.to_ascii_uppercase()));
        let tw = (pet_lbl.len() as f32 * 7.2 + 18.0).clamp(78.0, 124.0);
        tab_x -= tw;
        let r = ModalRect { x: tab_x, y: tab_y, w: tw, h: tab_h };
        let st = if state.view_mode == InspectViewMode::Pet {
            ArkBtnState::Pressed
        } else if r.contains(cursor[0], cursor[1]) {
            ArkBtnState::Hover
        } else {
            ArkBtnState::Normal
        };
        draw_ark_button(list, r.x, r.y, r.w, r.h, &pet_lbl, st, false, 0.72);
        tab_x -= 6.0;
        Some(r)
    } else {
        None
    };

    let tab_mount = if has_mount {
        let m_lbl = state
            .loadout
            .as_ref()
            .and_then(|l| l.mount.as_ref())
            .map_or("MOUNT".to_string(), |m| format!("MOUNT: {}", m.species.to_ascii_uppercase()));
        let tw = (m_lbl.len() as f32 * 7.2 + 20.0).clamp(96.0, 158.0);
        tab_x -= tw;
        let r = ModalRect { x: tab_x, y: tab_y, w: tw, h: tab_h };
        let st = if state.view_mode == InspectViewMode::Mount {
            ArkBtnState::Pressed
        } else if r.contains(cursor[0], cursor[1]) {
            ArkBtnState::Hover
        } else {
            ArkBtnState::Normal
        };
        draw_ark_button(list, r.x, r.y, r.w, r.h, &m_lbl, st, false, 0.72);
        tab_x -= 6.0;
        Some(r)
    } else {
        None
    };

    let tab_char = {
        let tw = 86.0;
        tab_x -= tw;
        let r = ModalRect { x: tab_x, y: tab_y, w: tw, h: tab_h };
        let st = if state.view_mode == InspectViewMode::Character {
            ArkBtnState::Pressed
        } else if r.contains(cursor[0], cursor[1]) {
            ArkBtnState::Hover
        } else {
            ArkBtnState::Normal
        };
        draw_ark_button(list, r.x, r.y, r.w, r.h, "SURVIVOR", st, false, 0.72);
        Some(r)
    };

    // ARK tapered cyan horizontal divider (`SplittingLine`)
    draw_ark_divider(list, x + pad, y + hdr_h, w - pad * 2.0);

    // --- Two-Column Body: Left = Survivor Paper-Doll + Live 3D + Hotbar; Right = ARK Stats Column (Mount/Survivor/Pet) ---
    let body_y = y + hdr_h + 10.0;
    let body_h = h - hdr_h - pad - 10.0;
    let left_w = ((w - pad * 3.0) * 0.52).floor();
    let right_x = x + pad + left_w + pad;
    let right_w = x + w - pad - right_x;

    // -----------------------------------------------------------------------
    // LEFT COLUMN: ARK Paper-Doll (6 Armor Slots flanking Live 3D) + Shoulder Pet + 10-Slot Hotbar
    // -----------------------------------------------------------------------
    let left_x = x + pad;
    let total_armor = state.loadout.as_ref().map_or(0.0, PlayerLoadout::total_armor);
    list.draw_styled_text(
        left_x,
        body_y + 7.0,
        "SURVIVOR EQUIPMENT & 3D VIEW",
        TextStyle::HeaderGoBold,
        FontKind::Normal,
        0.74,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        left_x + left_w,
        body_y + 7.0,
        &format!("ARMOR: {}", fmt_ark_num(total_armor, 1)),
        TextStyle::StatValue,
        FontKind::Small,
        0.74,
        palette::ARK_UI_TEXT,
        TextAlign::Right,
        true,
    );

    let doll_y = body_y + 20.0;
    let slot_sz = 68.0;
    let slot_gap = 8.0;
    let doll_h = slot_sz * 3.0 + slot_gap * 2.0; // 220 px

    // Left flank: Head, Chest, Legs
    for (i, slot) in EquipSlot::LEFT_FLANK.iter().enumerate() {
        let sy = doll_y + i as f32 * (slot_sz + slot_gap);
        let item = state
            .loadout
            .as_ref()
            .and_then(|l| l.equipped.iter().find(|it| EquipSlot::from_ue_type(it.slot) == Some(*slot)));
        draw_ark_item_slot(list, left_x, sy, slot_sz, slot_sz, item, slot.label(), None, false, "");
    }

    // Center: Live 3D `UPreviewImage` viewport inside ARK `BaseBorderNormal` translucent frame
    let vp_x = left_x + slot_sz + 8.0;
    let vp_w = (left_w - (slot_sz + 8.0) * 2.0).max(160.0);
    let viewport = ModalRect { x: vp_x, y: doll_y, w: vp_w, h: doll_h };
    draw_ark_box(list, vp_x, doll_y, vp_w, doll_h, false);

    list.draw_textured_rect(
        vp_x + 2.0,
        doll_y + 2.0,
        vp_w - 4.0,
        doll_h - 4.0,
        0.5,
        0.5,
        0.5,
        0.5,
        0.0,
        Color::rgba(1.0, 1.0, 1.0, 1.0),
        TextureRef::InspectRenderTarget { native_res: rt_native_res },
    );

    if rt_native_res < 0x10000 {
        draw_ark_3d_fallback(list, viewport, state);
    }

    let vp_caption = match state.view_mode {
        InspectViewMode::Mount => "MOUNT 3D  •  DRAG TO ORBIT",
        InspectViewMode::Pet => "PET 3D  •  DRAG TO ORBIT",
        InspectViewMode::Character => "SURVIVOR 3D  •  DRAG TO ORBIT",
    };
    list.draw_styled_text(
        vp_x + vp_w * 0.5,
        doll_y + doll_h - 11.0,
        vp_caption,
        TextStyle::HudShadowed,
        FontKind::Small,
        0.60,
        palette::ARK_MUTED_TEXT,
        TextAlign::Center,
        true,
    );

    // Right flank: Hands, Feet, Offhand Shield
    let right_flank_x = left_x + left_w - slot_sz;
    for (i, slot) in EquipSlot::RIGHT_FLANK.iter().enumerate() {
        let sy = doll_y + i as f32 * (slot_sz + slot_gap);
        let item = state
            .loadout
            .as_ref()
            .and_then(|l| l.equipped.iter().find(|it| EquipSlot::from_ue_type(it.slot) == Some(*slot)));
        draw_ark_item_slot(list, right_flank_x, sy, slot_sz, slot_sz, item, slot.label(), None, false, "");
    }

    // Compact ARK Shoulder Pet strip directly beneath paper-doll
    let pet_strip_y = doll_y + doll_h + 10.0;
    let pet_strip_h = 44.0;
    draw_ark_box(list, left_x, pet_strip_y, left_w, pet_strip_h, false);
    if let Some(pet) = state.loadout.as_ref().and_then(|l| l.shoulder_pet.as_ref()) {
        list.draw_ui_icon(
            left_x + 6.0,
            pet_strip_y + 4.0,
            36.0,
            36.0,
            palette::ARK_HIGHLIGHT,
            ArkUiTex::DinoOtterHead,
        );
        list.draw_styled_text(
            left_x + 48.0,
            pet_strip_y + 14.0,
            &format!("SHOULDER PET: {} ({} LVL {})", pet.display_name().to_ascii_uppercase(), pet.species, pet.level),
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.70,
            palette::ARK_HEADER_TEXT,
            TextAlign::Left,
            true,
        );
        let pbx = left_x + 48.0;
        let pby = pet_strip_y + 26.0;
        let pbw = left_w - 58.0;
        let pfrac = (pet.hp / pet.max_hp.max(1.0)).clamp(0.0, 1.0);
        list.draw_nine_slice(pbx, pby, pbw, 11.0, 2.0, Color::rgba(1.0, 1.0, 1.0, 0.90), tex_ref(ArkUiTex::BaseBoxProgressbar));
        list.fill_rect(pbx + 2.0, pby + 2.0, (pbw - 4.0) * pfrac, 7.0, palette::ARK_STAT_FILL);
        list.draw_styled_text(
            pbx + pbw - 4.0,
            pby + 5.5,
            &format!("{} / {} HP", fmt_ark_num(pet.hp, 0), fmt_ark_num(pet.max_hp, 0)),
            TextStyle::StatValue,
            FontKind::Small,
            0.58,
            palette::ARK_UI_TEXT,
            TextAlign::Right,
            true,
        );
    } else {
        list.draw_styled_text(
            left_x + 12.0,
            pet_strip_y + pet_strip_h * 0.5,
            "SHOULDER PET: NONE EQUIPPED",
            TextStyle::HudShadowed,
            FontKind::Small,
            0.70,
            palette::ARK_MUTED_TEXT,
            TextAlign::Left,
            true,
        );
    }

    // Bottom 10-slot ARK Hotbar (`1`–`0`)
    let hb_hdr_y = pet_strip_y + pet_strip_h + 14.0;
    list.draw_styled_text(
        left_x,
        hb_hdr_y,
        "HOTBAR (1 - 0)",
        TextStyle::HeaderGoBold,
        FontKind::Small,
        0.72,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    let hb_top = hb_hdr_y + 12.0;
    let hb_gap = 4.0;
    let hb_w = ((left_w - hb_gap * 9.0) / 10.0).floor();
    let hb_h = (body_y + body_h - hb_top).clamp(44.0, 62.0);
    for i in 0..10usize {
        let sx = left_x + i as f32 * (hb_w + hb_gap);
        let item = state
            .loadout
            .as_ref()
            .and_then(|l| l.hotbar.get(i))
            .and_then(Option::as_ref);
        let is_active = item.is_some_and(|it| it.is_active);
        let key_lbl = if i == 9 { "0".to_string() } else { format!("{}", i + 1) };
        draw_ark_item_slot(list, sx, hb_top, hb_w, hb_h, item, "", Some(&key_lbl), is_active, "%");
    }

    // Vertical ARK divider line between left equipment & right stats column
    list.fill_rect(right_x - pad * 0.5, body_y, 1.0, body_h, palette::ARK_RIM.with_alpha(0.45));

    // -----------------------------------------------------------------------
    // RIGHT COLUMN: Authentic ARK `UUI_DinoInventory` / `CharacterStatsPanel`
    // -----------------------------------------------------------------------
    if let Some(ref err) = state.error_msg {
        draw_ark_box(list, right_x, body_y + 12.0, right_w, 96.0, false);
        list.draw_styled_text(
            right_x + right_w * 0.5,
            body_y + 42.0,
            "INSPECT FAILED",
            TextStyle::HeaderGoBold,
            FontKind::Normal,
            0.84,
            palette::DANGER,
            TextAlign::Center,
            true,
        );
        list.draw_styled_text(
            right_x + right_w * 0.5,
            body_y + 72.0,
            err,
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.78,
            palette::ARK_UI_TEXT,
            TextAlign::Center,
            true,
        );
    } else {
        match state.view_mode {
            InspectViewMode::Mount => {
                if let Some(mount) = state.loadout.as_ref().and_then(|l| l.mount.as_ref()) {
                    draw_ark_dino_stats_column(list, right_x, body_y, right_w, body_h, mount, true);
                } else if let Some(l) = state.loadout.as_ref() {
                    draw_ark_survivor_stats_column(list, right_x, body_y, right_w, body_h, l);
                }
            }
            InspectViewMode::Pet => {
                if let Some(pet) = state.loadout.as_ref().and_then(|l| l.shoulder_pet.as_ref()) {
                    draw_ark_dino_stats_column(list, right_x, body_y, right_w, body_h, pet, false);
                } else if let Some(l) = state.loadout.as_ref() {
                    draw_ark_survivor_stats_column(list, right_x, body_y, right_w, body_h, l);
                }
            }
            InspectViewMode::Character => {
                if let Some(l) = state.loadout.as_ref() {
                    draw_ark_survivor_stats_column(list, right_x, body_y, right_w, body_h, l);
                }
            }
        }
    }

    Some(InspectPanelHit {
        panel: ModalRect { x, y, w, h },
        close_btn,
        viewport,
        tab_char,
        tab_mount,
        tab_pet,
    })
}

/// Renders ARK's authentic `UUI_DinoInventory` / `UStatsPanelWidget_Character` column for a ridden
/// Pteranodon (or other dino/pet): Species head icon, Gender icon, Level, Imprint %, 6 color regions,
/// real Saddle slot (with rarity glow + armor + durability bar), and all 8 white `StatsIcons/*` bars!
fn draw_ark_dino_stats_column(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    dino: &InspectDino,
    show_saddle: bool,
) {
    // 1. Dino identity + Saddle header box (`BaseBorderNormal`)
    let card_h = 84.0;
    draw_ark_box(list, x, y, w, card_h, false);

    let head_tex = if dino.species.to_ascii_lowercase().contains("otter") {
        ArkUiTex::DinoOtterHead
    } else {
        ArkUiTex::DinoPteroHead
    };
    list.draw_ui_icon(x + 8.0, y + 10.0, 56.0, 56.0, palette::ARK_HIGHLIGHT, head_tex);

    let info_x = x + 72.0;
    let name_upper = dino.display_name().to_ascii_uppercase();
    list.draw_styled_text(
        info_x,
        y + 18.0,
        &name_upper,
        TextStyle::HeaderGoBold,
        FontKind::Big,
        0.84,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );

    // Gender icon right next to dino name
    if let Some(is_female) = dino.is_female {
        let (nw, _) = list.measure_text(&name_upper, FontKind::Big, 0.84);
        let gx = (info_x + nw + 6.0).min(x + w - 96.0);
        let gtex = if is_female { ArkUiTex::GenderFemale } else { ArkUiTex::GenderMale };
        let gcol = if is_female { Color::hex(0xFF8EC7, 1.0) } else { palette::ARK_HIGHLIGHT };
        list.draw_ui_icon(gx, y + 10.0, 16.0, 16.0, gcol, gtex);
    }

    list.draw_styled_text(
        info_x,
        y + 37.0,
        &format!("{}  •  LVL {}", dino.species, dino.level),
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.74,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );

    if let Some(imp) = dino.imprint_pct {
        let imp_lbl = if dino.imprinter.is_empty() {
            format!("Imprinting: {:.0}%", imp)
        } else {
            format!("Imprinting: {:.0}% ({})", imp, dino.imprinter)
        };
        list.draw_styled_text(
            info_x,
            y + 53.0,
            &imp_lbl,
            TextStyle::HudShadowed,
            FontKind::Small,
            0.66,
            palette::TRIBE,
            TextAlign::Left,
            true,
        );
    }

    // 6 Dino Color Region swatches (`ColorSetIndices[0..5]`)
    for (ci, &cid) in dino.color_regions.iter().enumerate() {
        let sx = info_x + ci as f32 * 18.0;
        let sy = y + 66.0;
        list.fill_rect(sx, sy, 14.0, 10.0, dino_color_swatch(cid));
        list.stroke_rect(sx, sy, 14.0, 10.0, 1.0, palette::ARK_RIM.with_alpha(0.75));
    }

    // Real ARK Saddle Slot (`MyEquipmentType == 5`) on the right of the header card
    if show_saddle {
        let saddle_sz = 68.0;
        let sx = x + w - saddle_sz - 8.0;
        let sy = y + (card_h - saddle_sz) * 0.5;
        let saddle = dino.effective_saddle();
        draw_ark_item_slot(list, sx, sy, saddle_sz, saddle_sz, saddle.as_ref(), "SADDLE", None, false, "");
    }

    // 2. Section title + `SplittingLine`
    let mut cy = y + card_h + 12.0;
    list.draw_styled_text(
        x,
        cy,
        "DINO STATS",
        TextStyle::HeaderGoBold,
        FontKind::Normal,
        0.74,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    if let Some(s) = dino.effective_saddle() {
        let qcol = quality_color(s.quality);
        list.draw_styled_text(
            x + w,
            cy,
            &format!("SADDLE: {} ARM ({})", fmt_ark_num(s.stat_val, 1), quality_name(s.quality)),
            TextStyle::StatValue,
            FontKind::Small,
            0.68,
            qcol,
            TextAlign::Right,
            true,
        );
    }
    cy += 11.0;
    draw_ark_divider(list, x, cy, w);
    cy += 8.0;

    // 3. Exact 8 ARK Dino Stat rows (matching `UStatsPanelWidget_Character` dino layout!)
    let mut fallback_stats = CharacterStats::default();
    fallback_stats.current[0] = dino.hp;
    fallback_stats.max[0] = dino.max_hp.max(1.0);
    let st = dino.stats.as_ref().unwrap_or(&fallback_stats);

    let rows: [(ArkUiTex, &str, usize, bool); 8] = [
        (ArkUiTex::StatHealth, "Health", 0, false),
        (ArkUiTex::StatStamina, "Stamina", 1, false),
        (ArkUiTex::StatOxygen, "Oxygen", 3, false),
        (ArkUiTex::StatFood, "Food", 4, false),
        (ArkUiTex::StatWeight, "Weight", 7, false),
        (ArkUiTex::StatMelee, "Melee Damage", 8, true),
        (ArkUiTex::StatSpeed, "Movement Speed", 9, true),
        (ArkUiTex::StatTorpor, "Torpidity", 2, false),
    ];

    let row_gap = 5.0;
    let avail_h = (y + h - cy - 28.0).max(200.0);
    let row_h = ((avail_h - row_gap * 7.0) / 8.0).clamp(24.0, 34.0);

    for (icon, label, idx, is_pct) in rows {
        let (val_text, frac) = if is_pct {
            let pct = st.percent_stat(idx);
            (format!("{:.1}%", pct), (pct / 500.0).clamp(0.18, 1.0))
        } else {
            let cur = st.current[idx];
            let max = st.max[idx].max(1.0);
            let dec = if idx == 7 { 1 } else { 0 };
            let txt = format!("{} / {}", fmt_ark_num(cur, dec), fmt_ark_num(max, dec));
            (txt, (cur / max).clamp(0.0, 1.0))
        };
        let pts = st.points_label(idx);
        draw_ark_stat_row(list, x, cy, w, row_h, icon, label, &val_text, frac, pts.as_deref());
        cy += row_h + row_gap;
    }

    // 4. Bottom ARK Imprinting bar
    let bar_y = (y + h - 22.0).max(cy + 2.0);
    let imp_frac = dino.imprint_pct.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
    list.draw_nine_slice(x, bar_y, w, 20.0, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.94), tex_ref(ArkUiTex::BaseBoxProgressbar));
    if imp_frac > 0.005 {
        list.fill_rect(x + 2.0, bar_y + 2.0, (w - 4.0) * imp_frac, 16.0, palette::ARK_HUD_FILL.with_alpha(0.55));
    }
    list.draw_styled_text(
        x + w * 0.5,
        bar_y + 10.0,
        &format!("IMPRINTING: {:.0}%", imp_frac * 100.0),
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.70,
        palette::ARK_HEADER_TEXT,
        TextAlign::Center,
        true,
    );
}

/// Renders ARK's authentic 10-stat `CharacterStatsPanel` for a Survivor (`Health`, `Stamina`, `Oxygen`,
/// `Food`, `Water`, `Weight`, `Melee Damage`, `Movement Speed`, `Fortitude`, `Crafting Skill`) + Insulation footer.
fn draw_ark_survivor_stats_column(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    loadout: &PlayerLoadout,
) {
    list.draw_styled_text(
        x,
        y + 7.0,
        "SURVIVOR STATS",
        TextStyle::HeaderGoBold,
        FontKind::Normal,
        0.74,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        x + w,
        y + 7.0,
        &format!("LVL {}", loadout.level),
        TextStyle::StatValue,
        FontKind::Small,
        0.74,
        palette::ARK_UI_TEXT,
        TextAlign::Right,
        true,
    );
    let mut cy = y + 18.0;
    draw_ark_divider(list, x, cy, w);
    cy += 8.0;

    let mut fallback = CharacterStats::default();
    fallback.current[0] = loadout.hp;
    fallback.max[0] = loadout.max_hp.max(1.0);
    let st = loadout.stats.as_ref().unwrap_or(&fallback);

    let rows: [(ArkUiTex, &str, usize, bool, bool); 10] = [
        (ArkUiTex::StatHealth, "Health", 0, false, false),
        (ArkUiTex::StatStamina, "Stamina", 1, false, false),
        (ArkUiTex::StatOxygen, "Oxygen", 3, false, false),
        (ArkUiTex::StatFood, "Food", 4, false, false),
        (ArkUiTex::StatWater, "Water", 5, false, false),
        (ArkUiTex::StatWeight, "Weight", 7, false, false),
        (ArkUiTex::StatMelee, "Melee Damage", 8, true, false),
        (ArkUiTex::StatSpeed, "Movement Speed", 9, true, false),
        (ArkUiTex::StatFortitude, "Fortitude", 10, false, true),
        (ArkUiTex::StatCrafting, "Crafting Skill", 11, true, false),
    ];

    let row_gap = 5.0;
    let footer_h = 34.0;
    let avail_h = (y + h - cy - footer_h - 8.0).max(220.0);
    let row_h = ((avail_h - row_gap * 9.0) / 10.0).clamp(22.0, 32.0);

    for (icon, label, idx, is_pct, single_val) in rows {
        let (val_text, frac) = if is_pct {
            let pct = st.percent_stat(idx);
            (format!("{:.1}%", pct), (pct / 250.0).clamp(0.22, 1.0))
        } else if single_val {
            let v = st.max[idx];
            (fmt_ark_num(v, 1), (v / 100.0).clamp(0.10, 1.0))
        } else {
            let cur = st.current[idx];
            let max = st.max[idx].max(1.0);
            let dec = if idx == 7 { 1 } else { 0 };
            (format!("{} / {}", fmt_ark_num(cur, dec), fmt_ark_num(max, dec)), (cur / max).clamp(0.0, 1.0))
        };
        let pts = st.points_label(idx);
        draw_ark_stat_row(list, x, cy, w, row_h, icon, label, &val_text, frac, pts.as_deref());
        cy += row_h + row_gap;
    }

    // Footer summary matching `CharacterStatsPanel`: Total Armor + Hypo / Hyper Insulation
    let fy = y + h - footer_h;
    draw_ark_box(list, x, fy, w, footer_h, false);
    list.draw_styled_text(
        x + 10.0,
        fy + footer_h * 0.5,
        &format!("TOTAL ARMOR: {}", fmt_ark_num(loadout.total_armor(), 1)),
        TextStyle::StatValue,
        FontKind::Small,
        0.72,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        x + w - 10.0,
        fy + footer_h * 0.5,
        &format!("HYPO {:.0}  •  HYPER {:.0}", st.hypo_insulation, st.hyper_insulation),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.70,
        palette::ARK_UI_TEXT,
        TextAlign::Right,
        true,
    );
}

/// Clean ARK cyan-teal holographic silhouette fallback when live `UPreviewImage` RT isn't attached.
fn draw_ark_3d_fallback(list: &mut DrawList, vp: ModalRect, state: &InspectPanelState) {
    let cx = vp.x + vp.w * 0.5;
    let floor_y = vp.y + vp.h - 28.0;
    list.stroke_circle(cx, floor_y, 50.0, 1.0, 32, palette::ARK_RIM.with_alpha(0.55));
    list.stroke_circle(cx, floor_y, 24.0, 1.0, 24, palette::ARK_HIGHLIGHT.with_alpha(0.32));

    let sil = Color::hex(0x0E5268, 0.86);
    let hi = Color::hex(0x4FC3DF, 0.90);
    if state.view_mode == InspectViewMode::Mount {
        list.draw_ui_icon(cx - 56.0, vp.y + 32.0, 112.0, 112.0, palette::ARK_HIGHLIGHT.with_alpha(0.92), ArkUiTex::DinoPteroHead);
    } else if state.view_mode == InspectViewMode::Pet {
        list.draw_ui_icon(cx - 48.0, vp.y + 38.0, 96.0, 96.0, palette::ARK_HIGHLIGHT.with_alpha(0.92), ArkUiTex::DinoOtterHead);
    } else {
        list.fill_circle(cx, floor_y - 134.0, 13.0, 16, hi);
        list.fill_rect(cx - 18.0, floor_y - 118.0, 36.0, 56.0, sil);
        list.fill_rect(cx - 29.0, floor_y - 114.0, 9.0, 48.0, sil);
        list.fill_rect(cx + 20.0, floor_y - 114.0, 9.0, 48.0, sil);
        list.fill_rect(cx - 14.0, floor_y - 62.0, 11.0, 56.0, sil);
        list.fill_rect(cx + 3.0, floor_y - 62.0, 11.0, 56.0, sil);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_legacy_and_additive_livemods_loadout_json_with_pteranodon_stats() {
        let json = r#"{
            "ok": true,
            "s64": "76561198000000002",
            "pid": 42,
            "n": "Sam",
            "tr": "Apex",
            "lvl": 105,
            "hp": [420, 500],
            "eq": [
                {"eq":0,"cls":"PrimalItemArmor_TekHelmet_C","bp":"/Game/PrimalEarth/CoreBlueprints/Items/Armor/TEK/PrimalItemArmor_TekHelmet.PrimalItemArmor_TekHelmet_C","n":"Tek Helmet","q":5,"d":820,"md":1000,"armor":496},
                {"slot":1,"name":"Flak Chestpiece","q":4,"dur":310,"max_dur":540,"armor":385}
            ],
            "hb": [
                {"slot":0,"n":"Fab Sniper","q":5,"d":180,"md":220,"stat":298,"act":true},
                {"slot":3,"n":"Med Brew","q":0,"qty":45}
            ],
            "pet": {"sp":"Otter","n":"Pebble","lvl":248,"hp":[1420,1600]},
            "mount": {
                "sp":"Pteranodon",
                "n":"Skystrike",
                "lvl":291,
                "female":true,
                "imprint":1.0,
                "imprinter":"Sam",
                "colors":[54,14,5,18,79,42],
                "hp":[1840,1840],
                "stats":{
                    "cur":[1840,620,0,390,3420,100,0,184.2,3.125,0.35,0,0],
                    "max":[1840,620,1480,390,4200,100,0,345.0,3.125,0.35,0,0],
                    "wpts":[42,38,0,22,28,0,0,36,44,0,0,0],
                    "tpts":[18,12,0,0,0,0,0,8,16,0,0,0]
                },
                "saddle":{"eq":5,"cls":"PrimalItemArmor_PteroSaddle_C","n":"Pteranodon Saddle","q":5,"d":94,"md":100,"armor":124.0}
            }
        }"#;

        // Split across 3 chunks and reassemble
        let mut asm = InspectChunkAssembler::default();
        let c1 = &json[..200];
        let c2 = &json[200..520];
        let c3 = &json[520..];
        assert!(asm.push_part(&format!("1/3 {c1}")).is_none());
        assert!(asm.push_part(&format!("2/3 {c2}")).is_none());
        let joined = asm.push_part(&format!("3/3 {c3}")).expect("reassembled");
        let loadout = parse_inspect_json(&joined).expect("valid loadout");

        assert_eq!(loadout.name, "Sam");
        assert_eq!(loadout.tribe, "Apex");
        assert_eq!(loadout.level, 105);
        assert_eq!(loadout.equipped.len(), 2);
        assert!(loadout.equipped[0].bp_path.contains("PrimalItemArmor_TekHelmet"));
        assert!(loadout.hotbar[0].as_ref().unwrap().is_active);
        assert_eq!(loadout.hotbar[3].as_ref().unwrap().quantity, 45);
        assert_eq!(loadout.shoulder_pet.as_ref().unwrap().display_name(), "Pebble");

        let mount = loadout.mount.as_ref().unwrap();
        assert_eq!(mount.species, "Pteranodon");
        assert_eq!(mount.is_female, Some(true));
        assert_eq!(mount.imprint_pct, Some(100.0));
        assert_eq!(mount.saddle_armor, Some(124.0));
        assert_eq!(mount.saddle_quality, 5);
        let ms = mount.stats.as_ref().unwrap();
        assert!((ms.percent_stat(8) - 412.5).abs() < 0.05);
        assert!((ms.percent_stat(9) - 135.0).abs() < 0.05);
        assert_eq!(ms.points_label(0).as_deref(), Some("(42+18)"));

        // Rendering produces valid ARK-native DrawList & hit rects for Mount, Character, and Pet tabs
        let mut st = InspectPanelState::default();
        st.open_for("76561198000000002".into(), "Sam".into());
        st.loadout = Some(loadout);
        st.view_mode = InspectViewMode::Mount;
        let mut list = DrawList::new(1280.0, 720.0);
        let hit = draw_inspect_panel(&mut list, &st, 0, [0.0, 0.0]).unwrap();
        assert!(hit.tab_char.is_some());
        assert!(hit.tab_mount.is_some());
        assert!(hit.tab_pet.is_some());
        assert!(list.cmds.len() > 80);
    }

    #[test]
    fn orbit_camera_stays_finite_at_target_radius() {
        let (loc, quat) = compute_orbit_camera(45.0, 15.0, 200.0);
        assert!(loc.iter().all(|v| v.is_finite()));
        assert!(quat.iter().all(|v| v.is_finite()));
        let qlen = (quat[0].powi(2) + quat[1].powi(2) + quat[2].powi(2) + quat[3].powi(2)).sqrt();
        assert!((qlen - 1.0).abs() < 1e-4);
    }

    #[test]
    fn parses_live_server_flat_survivor_mount_schema_and_ok_false_errors() {
        let srv_json = r#"{
            "ok": true,
            "s64": "76561198000000042",
            "pid": 987654,
            "n": "Shane",
            "tr": "Alpha",
            "tid": 100001,
            "alive": true,
            "lvl": 105,
            "hp": [420.3, 500],
            "survivor": {
                "name": "Shane",
                "tribe": "Alpha",
                "level": 105,
                "hp": 420.3, "max_hp": 500,
                "stam": 155, "max_stam": 160,
                "oxy": 100, "max_oxy": 100,
                "food": 94.5, "max_food": 100,
                "water": 88, "max_water": 100,
                "weight": 184.2, "max_weight": 450,
                "melee_pct": 125, "speed_pct": 124,
                "fort": 20, "craft_pct": 150,
                "torpor": 12.5, "max_torpor": 200,
                "hypo": 45, "hyper": 60,
                "total_armor": 992
            },
            "eq": [],
            "hb": [],
            "pet": null,
            "mount": {
                "cls": "Ptero_Character_BP_C",
                "n": "Skybolt", "name": "Skybolt",
                "sp": "Pteranodon", "species": "Pteranodon",
                "lvl": 291, "level": 291,
                "female": true,
                "hp": 2420, "max_hp": 2640,
                "weight": 112, "max_weight": 345,
                "melee_pct": 384.5,
                "imprint_pct": 100,
                "stam": 780, "max_stam": 840,
                "oxy": 390, "max_oxy": 390,
                "food": 3420, "max_food": 4200,
                "speed_pct": 136.5,
                "torpor": 0, "max_torpor": 1480,
                "wild_pts": [42, 38, 0, 22, 28, 0, 0, 36, 44, 0],
                "tamed_pts": [18, 12, 0, 0, 0, 0, 0, 8, 16, 0],
                "colors": [14, 36, 0, 79, 14, 2]
            }
        }"#;
        let l = parse_inspect_response(srv_json).expect("server flat JSON must parse");
        let ss = l.stats.as_ref().expect("survivor stats parsed");
        assert!((ss.current[1] - 155.0).abs() < 0.1 && (ss.max[1] - 160.0).abs() < 0.1);
        assert!((ss.percent_stat(8) - 125.0).abs() < 0.1);
        assert!((ss.hypo_insulation - 45.0).abs() < 0.1 && (ss.hyper_insulation - 60.0).abs() < 0.1);

        let m = l.mount.as_ref().expect("mount parsed");
        assert_eq!(m.imprint_pct, Some(100.0));
        let ms = m.stats.as_ref().expect("mount stats parsed");
        assert!((ms.current[1] - 780.0).abs() < 0.1 && (ms.max[1] - 840.0).abs() < 0.1);
        assert_eq!(ms.wild_pts[0], 42);
        assert_eq!(ms.tamed_pts[0], 18);
        assert_eq!(ms.points_label(0).as_deref(), Some("(42+18)"));

        // `{"ok":false,"err":"forbidden"}` yields Err with clear user-facing error instead of silent None.
        let err = parse_inspect_response(r#"{"ok":false,"err":"forbidden"}"#).unwrap_err();
        assert!(err.contains("blocked"));
    }
}
