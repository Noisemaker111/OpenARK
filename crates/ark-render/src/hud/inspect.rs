//! Player Character & Loadout Inspect Panel (equipped armor, hotbar 1–10, shoulder pet, mounted dino),
//! compact JSON + chunked wire parser, and live animated 3D `UPreviewImage` scene manager with
//! graceful silhouette fallback and clean `ark_payload_deactivate_v1` teardown.

use crate::game::field::*;
use crate::hud::canvas::{Color, FontKind, palette};
use crate::hud::draw_cmd::{DrawList, TextureRef};
use crate::hud::modals::ModalRect;
use crate::ue::sym;
use core::ffi::c_void;
use std::collections::BTreeMap;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Loadout Data Model & Quality Palette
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
    pub const ALL: [Self; 6] = [
        Self::Hat,
        Self::Shirt,
        Self::Pants,
        Self::Boots,
        Self::Gloves,
        Self::Shield,
    ];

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
            Self::Hat => "Head",
            Self::Shirt => "Chest",
            Self::Pants => "Legs",
            Self::Boots => "Feet",
            Self::Gloves => "Hands",
            Self::Shield => "Offhand",
        }
    }
}

pub fn quality_color(quality: u8) -> Color {
    match quality {
        1 => palette::QUALITY_RAMSHACKLE,
        2 => palette::QUALITY_APPRENTICE,
        3 => palette::QUALITY_JOURNEYMAN,
        4 => palette::QUALITY_MASTERCRAFT,
        5.. => palette::QUALITY_ASCENDANT,
        _ => palette::QUALITY_PRIMITIVE,
    }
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

#[derive(Clone, Debug, PartialEq)]
pub struct InspectItem {
    /// Equipment type (`0..8`) for armor or hotbar index (`0..9`) for hotbar slots.
    pub slot: u8,
    pub name: String,
    pub class_name: String,
    pub quality: u8,
    pub rating: f32,
    pub durability: f32,
    pub max_durability: f32,
    pub stat_val: f32,
    pub quantity: i32,
    pub is_active: bool,
}

impl InspectItem {
    pub fn durability_frac(&self) -> Option<f32> {
        if self.max_durability > 0.0 {
            Some((self.durability / self.max_durability).clamp(0.0, 1.0))
        } else {
            None
        }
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
}

impl InspectDino {
    pub fn display_name(&self) -> &str {
        if !self.custom_name.is_empty() {
            &self.custom_name
        } else {
            &self.species
        }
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
            equipped: Vec::new(),
            hotbar: vec![None; 10],
            shoulder_pet: None,
            mount: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Chunk Reassembler & Zero-Dependency Loadout JSON Parser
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
        .or_else(|| v.get("s"))
        .and_then(JVal::as_u64)
        .map_or(default_slot, |n| n as u8);
    let class_name = v
        .get("cls")
        .or_else(|| v.get("class"))
        .and_then(JVal::as_str)
        .unwrap_or("")
        .to_string();
    let quality = v.get("q").or_else(|| v.get("quality")).and_then(JVal::as_u64).unwrap_or(0) as u8;
    let rating = v.get("r").or_else(|| v.get("rating")).and_then(JVal::as_f32).unwrap_or(0.0);
    let durability = v.get("dur").and_then(JVal::as_f32).unwrap_or(0.0);
    let max_durability = v.get("max_dur").or_else(|| v.get("mdur")).and_then(JVal::as_f32).unwrap_or(0.0);
    let stat_val = v
        .get("stat")
        .or_else(|| v.get("armor"))
        .or_else(|| v.get("dmg"))
        .and_then(JVal::as_f32)
        .unwrap_or(0.0);
    let quantity = v.get("qty").and_then(JVal::as_i64).unwrap_or(1) as i32;
    let is_active = v.get("active").and_then(JVal::as_bool).unwrap_or(false);
    Some(InspectItem {
        slot,
        name,
        class_name,
        quality,
        rating,
        durability,
        max_durability,
        stat_val,
        quantity,
        is_active,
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
    let saddle_armor = v.get("saddle").or_else(|| v.get("saddle_armor")).and_then(JVal::as_f32);
    let saddle_quality = v.get("saddle_q").and_then(JVal::as_u64).unwrap_or(0) as u8;
    Some(InspectDino {
        species: if species.is_empty() { custom_name.clone() } else { species },
        class_name,
        custom_name,
        level,
        hp,
        max_hp: max_hp.max(1.0),
        saddle_armor,
        saddle_quality,
    })
}

/// Parses server `inspect_data <json>` payload into a typed `PlayerLoadout`.
pub fn parse_inspect_json(raw: &str) -> Option<PlayerLoadout> {
    let root = JParser::new(raw.trim()).parse_val(0)?;
    let pid = root.get("pid").and_then(JVal::as_i64).unwrap_or(0);
    let steam_id = root
        .get("steam")
        .or_else(|| root.get("steam64"))
        .and_then(JVal::as_u64)
        .unwrap_or_else(|| if pid > 76561190000000000 { pid as u64 } else { 0 });
    let name = root.get("name").and_then(JVal::as_str)?.trim().to_string();
    let tribe = root.get("tribe").and_then(JVal::as_str).unwrap_or("").trim().to_string();
    let level = root.get("lvl").or_else(|| root.get("level")).and_then(JVal::as_u64).unwrap_or(1) as u32;
    let (hp, max_hp) = if let Some(arr) = root.get("hp").and_then(JVal::as_arr) {
        (
            arr.first().and_then(JVal::as_f32).unwrap_or(100.0),
            arr.get(1).and_then(JVal::as_f32).unwrap_or(100.0).max(1.0),
        )
    } else {
        (100.0, 100.0)
    };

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

    Some(PlayerLoadout {
        steam_id,
        pid,
        name,
        tribe,
        level,
        hp,
        max_hp,
        is_live_rig: false,
        equipped,
        hotbar,
        shoulder_pet,
        mount,
    })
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

/// `EObjectFlags::RF_RootSet` so GC never collects our active `UPreviewImage` while open.
const RF_ROOT_SET: u32 = 0x0000_0080;
/// `ELevelTick::LEVELTICK_All = 2` (ticks skeletal animations & physics inside `PreviewWorld`).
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
                crate::log("inspect: UPreviewImage symbols incomplete; using clean silhouette fallback");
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
/// Always falls back gracefully (`render_target_res() == 0`) if any PDB symbol or live mesh is absent.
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
        let Some(f) = resolve_preview_fns() else {
            return 0;
        };
        if (world as usize) < 0x10000 || (primary_mesh as usize) < 0x10000 {
            return 0;
        }
        if self.preview_obj < 0x10000 {
            let cls = unsafe { (f.static_class)() };
            let outer = unsafe { (f.transient_pkg)() };
            if (cls as usize) < 0x10000 || (outer as usize) < 0x10000 {
                return 0;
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
                return 0;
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

        // Bypass `UPreviewImage::Update`'s IsPlayInEditor gate by ticking PreviewWorld directly!
        let preview_world: *mut c_void = unsafe { crate::ue::read(obj, UPreviewImage_PreviewWorld) };
        if (preview_world as usize) >= 0x10000 {
            unsafe { (f.world_tick)(preview_world, LEVELTICK_ALL, dt_s.clamp(0.001, 0.05)) };
        }

        // Orbit CaptureComponent around the preview target.
        let cap: *mut c_void = unsafe { crate::ue::read(obj, UPreviewImage_CaptureComponent) };
        if (cap as usize) >= 0x10000 {
            let (loc, quat) = compute_orbit_camera(orbit_yaw_deg, orbit_pitch_deg, zoom_dist);
            if let Some(set_loc) = f.set_world_loc {
                unsafe { set_loc(cap, &loc, false) };
            }
            if let Some(set_rot) = f.set_world_rot {
                unsafe { set_rot(cap, &quat, false) };
            }
        }

        self.render_target_res()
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

    /// Destroys the isolated `FPreviewScene` and releases `RF_RootSet` so GC cleans it up cleanly.
    /// Safe to call both on panel close and in `ark_payload_deactivate_v1`.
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
        // Clear RF_RootSet so UE4 GC reclaims the transient UPreviewImage cleanly.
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
    // Look-at yaw/pitch opposite the camera position vector
    let look_yaw = (yaw_deg + 180.0).to_radians() * 0.5;
    let look_pitch = (-pitch_deg).clamp(-45.0, 45.0).to_radians() * 0.5;
    let (sy2, cy2) = look_yaw.sin_cos();
    let (sp2, cp2) = look_pitch.sin_cos();
    // UE4 FQuat (x, y, z, w) from yaw + pitch
    let quat = [
        -sp2 * sy2,
        sp2 * cy2,
        cp2 * sy2,
        cp2 * cy2,
    ];
    (loc, quat)
}

// ---------------------------------------------------------------------------
// Inspect Panel State & Pure `DrawList` Renderer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectViewMode {
    Character,
    Mount,
}

#[derive(Clone, Debug)]
pub struct InspectPanelState {
    pub open: bool,
    pub target_name: String,
    pub target_query_id: String,
    pub loadout: Option<PlayerLoadout>,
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
        self.view_mode = InspectViewMode::Character;
        self.dragging_orbit = false;
    }

    pub fn close(&mut self) {
        self.open = false;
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
}

/// Renders the Character & Loadout Inspect Panel cleanly into `DrawList`.
pub fn draw_inspect_panel(
    list: &mut DrawList,
    state: &InspectPanelState,
    rt_native_res: usize,
    cursor: [f32; 2],
) -> Option<InspectPanelHit> {
    if !state.open {
        return None;
    }

    let w = 648.0;
    let h = 426.0;
    let x = ((list.clip_x - w) * 0.5).floor().max(12.0);
    let y = ((list.clip_y - h) * 0.5).floor().max(12.0);
    let pad = 10.0;

    list.fill_rect(x, y, w, h, palette::BG_PANEL.with_alpha(0.96));
    list.stroke_rect(x, y, w, h, 1.0, palette::BORDER);

    // Header bar
    let hdr_h = 34.0;
    list.fill_rect(x, y, w, hdr_h, palette::BG_SURFACE);
    list.draw_line(x, y + hdr_h, x + w, y + hdr_h, 1.0, palette::BORDER);

    let close_btn = ModalRect { x: x + w - 30.0, y: y + 6.0, w: 22.0, h: 22.0 };
    let close_bg = if close_btn.contains(cursor[0], cursor[1]) {
        palette::BG_HOVER
    } else {
        palette::BG_PANEL
    };
    list.fill_rect(close_btn.x, close_btn.y, close_btn.w, close_btn.h, close_bg);
    list.stroke_rect(close_btn.x, close_btn.y, close_btn.w, close_btn.h, 1.0, palette::BORDER);
    list.draw_text_centered(
        close_btn.x + close_btn.w * 0.5,
        close_btn.y + close_btn.h * 0.5,
        "X",
        FontKind::Small,
        0.78,
        palette::TEXT_PRIMARY,
        true,
        true,
    );

    let title_name = state
        .loadout
        .as_ref()
        .map_or(state.target_name.as_str(), |l| l.name.as_str());
    let title = if let Some(l) = &state.loadout {
        if l.tribe.is_empty() {
            format!("{}   Lv {}", title_name, l.level)
        } else {
            format!("{}   [{}]   Lv {}", title_name, l.tribe, l.level)
        }
    } else {
        format!("Inspecting {title_name}...")
    };
    list.draw_text(x + pad, y + 9.0, &title, FontKind::Normal, 0.88, palette::TEXT_PRIMARY);

    // Compact survivor HP bar in header right of title
    if let Some(l) = &state.loadout {
        let hp_w = 124.0;
        let hp_h = 12.0;
        let hp_x = close_btn.x - hp_w - 84.0;
        let hp_y = y + 11.0;
        let frac = (l.hp / l.max_hp.max(1.0)).clamp(0.0, 1.0);
        list.fill_rect(hp_x, hp_y, hp_w, hp_h, palette::BG_PANEL);
        list.fill_rect(hp_x + 1.0, hp_y + 1.0, (hp_w - 2.0) * frac, hp_h - 2.0, palette::TRIBE);
        list.stroke_rect(hp_x, hp_y, hp_w, hp_h, 1.0, palette::BORDER);
        list.draw_text_centered(
            hp_x + hp_w * 0.5,
            hp_y + hp_h * 0.5,
            &format!("{:.0}/{:.0} HP", l.hp, l.max_hp),
            FontKind::Small,
            0.66,
            palette::TEXT_PRIMARY,
            true,
            true,
        );

        // Live 3D / Remote badge (flat, subtle)
        let badge_x = close_btn.x - 74.0;
        let badge_lbl = if rt_native_res >= 0x10000 || l.is_live_rig { "Live 3D" } else { "Preview" };
        list.fill_rect(badge_x, y + 8.0, 64.0, 18.0, palette::BG_PANEL);
        list.stroke_rect(badge_x, y + 8.0, 64.0, 18.0, 1.0, palette::BORDER);
        list.draw_text_centered(
            badge_x + 32.0,
            y + 17.0,
            badge_lbl,
            FontKind::Small,
            0.70,
            palette::TEXT_MUTED,
            true,
            true,
        );
    }

    let body_y = y + hdr_h + pad;
    let body_h = 286.0;

    // 1. Left column: Equipped Armor (6 slots: Hat, Shirt, Pants, Boots, Gloves, Shield)
    let armor_x = x + pad;
    let armor_w = 208.0;
    list.draw_text(armor_x, body_y, "EQUIPPED ARMOR", FontKind::Small, 0.72, palette::TEXT_MUTED);
    let slot_y0 = body_y + 18.0;
    let slot_h = 41.0;
    let slot_gap = 4.0;

    for (i, slot) in EquipSlot::ALL.iter().enumerate() {
        let sy = slot_y0 + i as f32 * (slot_h + slot_gap);
        let item = state
            .loadout
            .as_ref()
            .and_then(|l| l.equipped.iter().find(|it| EquipSlot::from_ue_type(it.slot) == Some(*slot)));
        let qcol = item.map_or(palette::BORDER, |it| quality_color(it.quality));

        list.fill_rect(armor_x, sy, armor_w, slot_h, palette::BG_SURFACE);
        list.stroke_rect(armor_x, sy, armor_w, slot_h, 1.0, palette::BORDER);
        // 3 px quality indicator bar on left edge
        list.fill_rect(armor_x, sy, 3.0, slot_h, qcol);

        list.draw_text(armor_x + 8.0, sy + 4.0, slot.label(), FontKind::Small, 0.68, palette::TEXT_MUTED);
        if let Some(it) = item {
            let short_name: String = it.name.chars().take(24).collect();
            list.draw_text(armor_x + 8.0, sy + 17.0, &short_name, FontKind::Small, 0.76, palette::TEXT_PRIMARY);
            if it.stat_val > 0.0 {
                list.draw_text_right(
                    armor_x + armor_w - 6.0,
                    sy + 4.0,
                    &format!("{:.0} Arm", it.stat_val),
                    FontKind::Small,
                    0.68,
                    qcol,
                );
            }
            if let Some(frac) = it.durability_frac() {
                let bx = armor_x + 8.0;
                let by = sy + slot_h - 6.0;
                let bw = armor_w - 14.0;
                list.fill_rect(bx, by, bw, 3.0, palette::BG_PANEL);
                let dcol = if frac < 0.25 { palette::DANGER } else { qcol };
                list.fill_rect(bx, by, bw * frac, 3.0, dcol);
            }
        } else {
            list.draw_text(armor_x + 8.0, sy + 18.0, "Empty", FontKind::Small, 0.72, palette::TEXT_MUTED.with_alpha(0.55));
        }
    }

    // 2. Center column: Live 3D `UPreviewImage` viewport frame
    let vp_x = armor_x + armor_w + pad;
    let vp_w = 232.0;
    let vp_y = body_y + 18.0;
    let vp_h = body_h - 22.0;
    let viewport = ModalRect { x: vp_x, y: vp_y, w: vp_w, h: vp_h };

    list.draw_text(vp_x, body_y, "3D VIEW (DRAG TO ORBIT)", FontKind::Small, 0.72, palette::TEXT_MUTED);
    list.fill_rect(vp_x, vp_y, vp_w, vp_h, Color::hex(0x090D14, 0.96));
    list.stroke_rect(vp_x, vp_y, vp_w, vp_h, 1.0, palette::BORDER);

    // Emit the `InspectRenderTarget` TexturedQuad (UE4 binds `UPreviewImage->RenderTarget->Resource`,
    // HTML5 preview renders an interactive 3D turntable rig directly into this rect!).
    list.draw_textured_rect(
        vp_x + 1.0,
        vp_y + 1.0,
        vp_w - 2.0,
        vp_h - 2.0,
        0.5,
        0.5,
        0.5,
        0.5,
        0.0,
        Color::rgba(1.0, 1.0, 1.0, 1.0),
        TextureRef::InspectRenderTarget { native_res: rt_native_res },
    );

    // Clean UE4 fallback silhouette when live UPreviewImage render target is not attached yet.
    if rt_native_res < 0x10000 {
        draw_3d_studio_grid_and_silhouette(list, viewport, state);
    }

    // Optional [Character | Mount] toggle buttons inside top-left of viewport when riding
    let (mut tab_char, mut tab_mount) = (None, None);
    if state.loadout.as_ref().is_some_and(|l| l.mount.is_some()) {
        let tc = ModalRect { x: vp_x + 6.0, y: vp_y + 6.0, w: 68.0, h: 19.0 };
        let tm = ModalRect { x: vp_x + 78.0, y: vp_y + 6.0, w: 54.0, h: 19.0 };
        for (rect, lbl, active) in [
            (tc, "Character", state.view_mode == InspectViewMode::Character),
            (tm, "Mount", state.view_mode == InspectViewMode::Mount),
        ] {
            list.fill_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                if active { palette::BG_ACTIVE } else { palette::BG_SURFACE.with_alpha(0.86) },
            );
            list.stroke_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                1.0,
                if active { palette::ACCENT_AMBER } else { palette::BORDER },
            );
            list.draw_text_centered(
                rect.x + rect.w * 0.5,
                rect.y + rect.h * 0.5,
                lbl,
                FontKind::Small,
                0.70,
                palette::TEXT_PRIMARY,
                true,
                true,
            );
        }
        tab_char = Some(tc);
        tab_mount = Some(tm);
    }

    // 3. Right column: Shoulder Pet & Mounted Dino badges
    let comp_x = vp_x + vp_w + pad;
    let comp_w = x + w - pad - comp_x;
    list.draw_text(comp_x, body_y, "COMPANIONS", FontKind::Small, 0.72, palette::TEXT_MUTED);

    let pet_y = body_y + 18.0;
    let pet_h = 124.0;
    draw_companion_card(
        list,
        comp_x,
        pet_y,
        comp_w,
        pet_h,
        "SHOULDER PET",
        state.loadout.as_ref().and_then(|l| l.shoulder_pet.as_ref()),
        palette::ALLY,
    );

    let mount_y = pet_y + pet_h + 12.0;
    let mount_h = 128.0;
    draw_companion_card(
        list,
        comp_x,
        mount_y,
        comp_w,
        mount_h,
        "RIDDEN MOUNT",
        state.loadout.as_ref().and_then(|l| l.mount.as_ref()),
        palette::TAME,
    );

    // 4. Bottom strip: Hotbar 1–10
    let hb_y = y + h - 76.0;
    list.draw_text(x + pad, hb_y, "HOTBAR (1 - 0)", FontKind::Small, 0.72, palette::TEXT_MUTED);
    let slot_top = hb_y + 16.0;
    let hb_gap = 4.0;
    let hb_w = ((w - pad * 2.0) - hb_gap * 9.0) / 10.0;
    let hb_h = 50.0;

    for i in 0..10usize {
        let sx = x + pad + i as f32 * (hb_w + hb_gap);
        let item = state
            .loadout
            .as_ref()
            .and_then(|l| l.hotbar.get(i))
            .and_then(Option::as_ref);
        let is_active = item.is_some_and(|it| it.is_active);
        let qcol = item.map_or(palette::BORDER, |it| quality_color(it.quality));

        list.fill_rect(
            sx,
            slot_top,
            hb_w,
            hb_h,
            if is_active { palette::BG_ACTIVE } else { palette::BG_SURFACE },
        );
        list.stroke_rect(
            sx,
            slot_top,
            hb_w,
            hb_h,
            if is_active { 1.5 } else { 1.0 },
            if is_active { palette::ACCENT_AMBER } else { palette::BORDER },
        );
        // Quality top accent bar when slot is filled
        if item.is_some() {
            list.fill_rect(sx + 1.0, slot_top + 1.0, hb_w - 2.0, 2.5, qcol);
        }
        // Key number `1..9, 0`
        let key_lbl = if i == 9 { "0".to_string() } else { format!("{}", i + 1) };
        list.draw_text(sx + 4.0, slot_top + 5.0, &key_lbl, FontKind::Small, 0.64, palette::TEXT_MUTED);

        if let Some(it) = item {
            let short: String = it.name.chars().take(8).collect();
            list.draw_text_centered(
                sx + hb_w * 0.5,
                slot_top + 24.0,
                &short,
                FontKind::Small,
                0.64,
                palette::TEXT_PRIMARY,
                true,
                true,
            );
            if it.quantity > 1 {
                list.draw_text_right(
                    sx + hb_w - 3.0,
                    slot_top + 5.0,
                    &format!("x{}", it.quantity),
                    FontKind::Small,
                    0.60,
                    palette::TEXT_MUTED,
                );
            } else if it.stat_val > 0.0 {
                list.draw_text_centered(
                    sx + hb_w * 0.5,
                    slot_top + 36.0,
                    &format!("{:.0}%", it.stat_val),
                    FontKind::Small,
                    0.60,
                    qcol,
                    true,
                    true,
                );
            }
            if let Some(frac) = it.durability_frac() {
                list.fill_rect(sx + 3.0, slot_top + hb_h - 5.0, hb_w - 6.0, 2.5, palette::BG_PANEL);
                list.fill_rect(
                    sx + 3.0,
                    slot_top + hb_h - 5.0,
                    (hb_w - 6.0) * frac,
                    2.5,
                    if frac < 0.25 { palette::DANGER } else { qcol },
                );
            }
        }
    }

    Some(InspectPanelHit {
        panel: ModalRect { x, y, w, h },
        close_btn,
        viewport,
        tab_char,
        tab_mount,
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_companion_card(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    header: &str,
    dino: Option<&InspectDino>,
    accent: Color,
) {
    list.fill_rect(x, y, w, h, palette::BG_SURFACE);
    list.stroke_rect(x, y, w, h, 1.0, palette::BORDER);
    list.fill_rect(x, y, w, 2.0, if dino.is_some() { accent } else { palette::BORDER });

    list.draw_text(x + 8.0, y + 6.0, header, FontKind::Small, 0.66, palette::TEXT_MUTED);
    let Some(d) = dino else {
        list.draw_text(x + 8.0, y + 48.0, "None equipped", FontKind::Small, 0.74, palette::TEXT_MUTED.with_alpha(0.6));
        return;
    };

    let name: String = d.display_name().chars().take(18).collect();
    list.draw_text(x + 8.0, y + 24.0, &name, FontKind::Small, 0.84, palette::TEXT_PRIMARY);
    list.draw_text(
        x + 8.0,
        y + 42.0,
        &format!("{}  Lv {}", d.species, d.level),
        FontKind::Small,
        0.72,
        palette::TEXT_MUTED,
    );

    // Health bar
    let bx = x + 8.0;
    let by = y + 64.0;
    let bw = w - 16.0;
    let frac = (d.hp / d.max_hp.max(1.0)).clamp(0.0, 1.0);
    list.fill_rect(bx, by, bw, 12.0, palette::BG_PANEL);
    list.fill_rect(bx + 1.0, by + 1.0, (bw - 2.0) * frac, 10.0, accent);
    list.stroke_rect(bx, by, bw, 12.0, 1.0, palette::BORDER);
    list.draw_text_centered(
        bx + bw * 0.5,
        by + 6.0,
        &format!("{:.0}/{:.0}", d.hp, d.max_hp),
        FontKind::Small,
        0.64,
        palette::TEXT_PRIMARY,
        true,
        true,
    );

    if let Some(arm) = d.saddle_armor {
        let qcol = quality_color(d.saddle_quality);
        list.draw_text(
            x + 8.0,
            y + 88.0,
            &format!("Saddle: {:.1} Armor", arm),
            FontKind::Small,
            0.72,
            qcol,
        );
    }
}

/// Clean turntable floor ring + minimal silhouette fallback when live `UPreviewImage` RT isn't attached.
fn draw_3d_studio_grid_and_silhouette(list: &mut DrawList, vp: ModalRect, state: &InspectPanelState) {
    let cx = vp.x + vp.w * 0.5;
    let floor_y = vp.y + vp.h - 34.0;
    list.stroke_circle(cx, floor_y, 54.0, 1.0, 32, palette::BORDER.with_alpha(0.55));
    list.stroke_circle(cx, floor_y, 26.0, 1.0, 24, palette::BORDER.with_alpha(0.35));

    let sil = Color::hex(0x2B394D, 0.85);
    let hi = Color::hex(0x5A7394, 0.90);
    if state.view_mode == InspectViewMode::Mount {
        // Winged mount silhouette
        list.fill_circle(cx, floor_y - 96.0, 26.0, 18, sil);
        list.fill_rect(cx - 52.0, floor_y - 110.0, 104.0, 16.0, hi);
        list.fill_rect(cx - 10.0, floor_y - 72.0, 20.0, 56.0, sil);
    } else {
        // Survivor silhouette + shoulder pet dot
        list.fill_circle(cx, floor_y - 148.0, 15.0, 16, hi);
        list.fill_rect(cx - 20.0, floor_y - 130.0, 40.0, 62.0, sil);
        list.fill_rect(cx - 32.0, floor_y - 126.0, 10.0, 52.0, sil);
        list.fill_rect(cx + 22.0, floor_y - 126.0, 10.0, 52.0, sil);
        list.fill_rect(cx - 16.0, floor_y - 68.0, 13.0, 62.0, sil);
        list.fill_rect(cx + 3.0, floor_y - 68.0, 13.0, 62.0, sil);
        if state.loadout.as_ref().is_some_and(|l| l.shoulder_pet.is_some()) {
            list.fill_circle(cx + 24.0, floor_y - 136.0, 8.0, 12, palette::ALLY);
        }
    }
    list.draw_text_centered(
        cx,
        vp.y + vp.h - 14.0,
        &format!("Yaw {:.0} deg", state.orbit_yaw_deg.rem_euclid(360.0)),
        FontKind::Small,
        0.66,
        palette::TEXT_MUTED,
        true,
        true,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_loadout_json_and_reassembles_chunked_inspect_parts() {
        let json = r#"{
            "pid": 42,
            "steam": 76561198000000002,
            "name": "Sam",
            "tribe": "Apex",
            "lvl": 105,
            "hp": [420, 500],
            "eq": [
                {"slot":0,"name":"Tek Helmet","q":5,"dur":820,"max_dur":1000,"armor":496},
                {"slot":1,"name":"Flak Chestpiece","q":4,"dur":310,"max_dur":540,"armor":385}
            ],
            "hb": [
                {"slot":0,"name":"Fab Sniper","q":5,"dur":180,"max_dur":220,"stat":298,"active":true},
                {"slot":3,"name":"Med Brew","q":0,"qty":45}
            ],
            "pet": {"species":"Otter","name":"Pebble","lvl":248,"hp":[1420,1600]},
            "mount": {"species":"Argentavis","name":"Skystrike","lvl":291,"hp":[9800,11200],"saddle":124.0,"saddle_q":5}
        }"#;

        // Split across 3 chunks and reassemble
        let mut asm = InspectChunkAssembler::default();
        let c1 = &json[..120];
        let c2 = &json[120..300];
        let c3 = &json[300..];
        assert!(asm.push_part(&format!("1/3 {c1}")).is_none());
        assert!(asm.push_part(&format!("2/3 {c2}")).is_none());
        let joined = asm.push_part(&format!("3/3 {c3}")).expect("reassembled");
        let loadout = parse_inspect_json(&joined).expect("valid loadout");

        assert_eq!(loadout.name, "Sam");
        assert_eq!(loadout.level, 105);
        assert_eq!(loadout.equipped.len(), 2);
        assert_eq!(loadout.equipped[0].name, "Tek Helmet");
        assert_eq!(loadout.equipped[0].quality, 5);
        assert!(loadout.hotbar[0].as_ref().unwrap().is_active);
        assert_eq!(loadout.hotbar[3].as_ref().unwrap().quantity, 45);
        assert_eq!(loadout.shoulder_pet.as_ref().unwrap().display_name(), "Pebble");
        assert_eq!(loadout.mount.as_ref().unwrap().saddle_armor, Some(124.0));

        // Rendering produces valid non-empty DrawList and hit rects
        let mut st = InspectPanelState::default();
        st.open_for("76561198000000002".into(), "Sam".into());
        st.loadout = Some(loadout);
        let mut list = DrawList::new(1920.0, 1080.0);
        let hit = draw_inspect_panel(&mut list, &st, 0, [0.0, 0.0]).unwrap();
        assert!(hit.tab_mount.is_some());
        assert!(list.cmds.len() > 40);
    }

    #[test]
    fn orbit_camera_stays_finite_at_target_radius() {
        let (loc, quat) = compute_orbit_camera(45.0, 15.0, 200.0);
        assert!(loc.iter().all(|v| v.is_finite()));
        assert!(quat.iter().all(|v| v.is_finite()));
        let qlen = (quat[0].powi(2) + quat[1].powi(2) + quat[2].powi(2) + quat[3].powi(2)).sqrt();
        assert!((qlen - 1.0).abs() < 1e-4);
    }
}
