//! Mods written in Blood, inside the real server: each one library beside this one, told of every tick and of every line
//! a survivor's game sends it, asking back by ARK's own names (docs/blood-mods.md). The same library runs in our own
//! server and in Mod Studio's local world, so nothing of a mod is written twice.

mod saved;

use crate::map_inspect::live::{read_fixed_array, read_item_stat_infos};
use crate::map_inspect::{ITEM_STAT_WEAPON_DAMAGE, compute_item_stat};
use crate::players::{self, Player};
use ark_server_abi::offsets::WILD_TEAM_MAX;
use ark_server_abi::reflect_call::{ReflectValue, call_ufunc, get_prop_by_path, set_prop_by_path};
use ark_server_abi::ue::{is_canonical_ptr, is_valid_uobj, write_ue_fstring};
use ark_server_abi::world::{
    active_primal_game_data, actor_location_yaw, class_cdo, for_each_actor_while, game_world, get_world_from_actor, item_id_of, load_class,
    object_asset_path, world_time_seconds,
};
use ark_server_abi::{dino_data, dino_items, engrams::set_engram_override, reflect};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const STATUS: &str = "MyCharacterStatusComponent.";
const GAME_DATA_CLASS: &str = "PrimalGameData_BP_C";

type Ask = extern "C" fn(*mut c_void, *const u8, usize, *mut u8, usize) -> u64;
type Tell = extern "C" fn(u64, Ask, *mut c_void, *const u8, usize);

/// What a question is answered from, for as long as a mod runs.
struct Host<'a> {
    gm: usize,
    dir: &'a Path,
    on: &'a [Player],
    answer: Vec<u8>,
    /// Creatures this event has already named: finding one is a look at the whole map.
    known: HashMap<u64, usize>,
    classes: saved::Classes,
}

struct Loaded {
    name: &'static str,
    hears: &'static str,
    me: u64,
    open: extern "C" fn(*const u8, usize) -> u64,
    tell: Tell,
    /// Why the last call went wrong, 0 when it did not. Such a call has stopped where it was and changed nothing here.
    fault: extern "C" fn() -> c_int,
    why: extern "C" fn() -> *const c_char,
    faults: u32,
}

/// So many events in a row that go wrong, and the mod is left alone until this library is loaded again.
const MOST_FAULTS: u32 = 5;

thread_local! {
    static MODS: RefCell<Option<Vec<Loaded>>> = const { RefCell::new(None) };
}

/// A list of texts as bytes, as `blood-mods/mod/words.blood` reads and writes them.
fn pack_words<S: AsRef<str>>(words: &[S]) -> Vec<u8> {
    let count = |n: usize| (n as u32).to_le_bytes();
    let mut out = count(words.len()).to_vec();
    for w in words {
        out.extend(count(w.as_ref().len()));
        out.extend(w.as_ref().as_bytes());
    }
    out
}

fn unpack_words(raw: &[u8]) -> Option<Vec<&str>> {
    let (count, mut rest) = raw.split_first_chunk::<4>()?;
    let mut out = Vec::new();
    for _ in 0..u32::from_le_bytes(*count) {
        let (size, after) = rest.split_first_chunk::<4>()?;
        let (word, after) = after.split_at_checked(u32::from_le_bytes(*size) as usize)?;
        out.push(std::str::from_utf8(word).ok()?);
        rest = after;
    }
    rest.is_empty().then_some(out)
}

/// An empty question asks for the last answer again: the first one did not fit.
extern "C" fn ask(host: *mut c_void, question: *const u8, question_len: usize, answer: *mut u8, room: usize) -> u64 {
    // Safety: `host` is the one `tell` was given, alive until it returns, and both ranges are the caller's own.
    let host = unsafe { &mut *host.cast::<Host>() };
    if question_len > 0 {
        let words = unpack_words(unsafe { std::slice::from_raw_parts(question, question_len) }).unwrap_or_default();
        let said = match host.answer(&words) {
            Ok(said) => std::iter::once("ok".to_string()).chain(said).collect::<Vec<_>>(),
            Err(why) => vec!["no".into(), why],
        };
        host.answer = pack_words(&said);
    }
    if host.answer.len() <= room {
        unsafe { std::ptr::copy_nonoverlapping(host.answer.as_ptr(), answer, host.answer.len()) };
    }
    host.answer.len() as u64
}

/// What a mod's name for a thing stands for.
enum Thing {
    Object(usize),
    Class { class: usize, cdo: usize },
    Player(Player),
}

type Said = Result<Vec<String>, String>;

fn live(p: usize) -> bool {
    unsafe { is_valid_uobj(p) }
}

pub(crate) fn creature_id(dino: usize) -> u64 {
    let half = |field| u64::from(reflect::get::<u32>(dino, field).unwrap_or(0));
    (half("DinoID1") << 32) | half("DinoID2")
}

fn is_creature(a: usize) -> bool {
    live(a) && reflect::is_a(a, "PrimalDinoCharacter") && creature_id(a) != 0 && reflect::get_bool(a, "bPendingKillPending") != Some(true)
}

fn creatures(world: usize, mut each: impl FnMut(usize) -> bool) {
    for_each_actor_while(world, |a| !is_creature(a) || each(a));
}

fn asset_path(obj: usize) -> Value {
    object_asset_path(obj).map_or(Value::Null, Value::from)
}

fn number(v: f64) -> Value {
    // Every float the game keeps is a 32-bit one or a time; the shortest text that reads back the same.
    serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
}

/// A value as JSON. A class or an asset is its path; any other object only that it is there.
fn to_json(v: &ReflectValue) -> Value {
    match v {
        ReflectValue::Null => Value::Null,
        ReflectValue::Bool(b) => json!(b),
        ReflectValue::Int(n) => json!(n),
        ReflectValue::UInt(n) => json!(n),
        ReflectValue::Float(f) => number(*f),
        ReflectValue::Str(s) => json!(s),
        ReflectValue::Object { ptr, .. } => object_asset_path(*ptr).map_or(json!(true), Value::from),
        ReflectValue::Array(all) => all.iter().map(to_json).collect(),
        ReflectValue::Struct { fields, .. } => Value::Object(fields.iter().map(|(k, v)| (k.clone(), to_json(v))).collect()),
    }
}

fn from_json(v: &Value) -> ReflectValue {
    match v {
        Value::Null => ReflectValue::Null,
        Value::Bool(b) => ReflectValue::Bool(*b),
        Value::Number(n) => n.as_i64().map(ReflectValue::Int).or_else(|| n.as_u64().map(ReflectValue::UInt)).unwrap_or_else(|| ReflectValue::Float(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => ReflectValue::Str(s.clone()),
        Value::Array(all) => ReflectValue::Array(all.iter().map(from_json).collect()),
        Value::Object(o) => ReflectValue::Struct { type_name: String::new(), fields: o.iter().map(|(k, v)| (k.clone(), from_json(v))).collect() },
    }
}

/// `path` of `obj`. `@class`, `@path` and `@id` at its end are about what it leads to, or each of a list; `#` counts one.
fn read(obj: usize, path: &str) -> Value {
    let about: [(&str, fn(usize) -> Value); 3] = [
        (".@class", |p| json!(if reflect::is_a(p, "Class") { reflect::obj_name(p) } else { reflect::class_name(p) })),
        (".@path", |p| asset_path(if reflect::is_a(p, "Class") { p } else { reflect::obj_class(p) })),
        (".@id", |p| if reflect::is_a(p, "PrimalDinoCharacter") { json!(creature_id(p)) } else { Value::Null }),
    ];
    for (tail, about) in about {
        let Some(lead) = path.strip_suffix(tail) else { continue };
        let one = |v: &ReflectValue| match v {
            ReflectValue::Object { ptr, .. } => about(*ptr),
            _ => Value::Null,
        };
        return match get_prop_by_path(obj, lead) {
            Ok(ReflectValue::Array(all)) => all.iter().map(one).collect(),
            Ok(v) => one(&v),
            Err(_) => Value::Null,
        };
    }
    // `.length` counts all of a list; reading one stops at a thousand or so.
    let counted = path.strip_suffix('#').map(|list| format!("{list}.length"));
    get_prop_by_path(obj, counted.as_deref().unwrap_or(path)).map_or(Value::Null, |v| to_json(&v))
}

fn standing(actor: usize, what: &str) -> Value {
    let Some((at, yaw)) = actor_location_yaw(actor) else { return Value::Null };
    if what == "@at" { json!(at) } else { json!(yaw) }
}

/// A status component of a living creature of `class`: the class's own defaults keep none, for a Blueprint adds it.
fn living_status(world: usize, class: usize) -> Option<usize> {
    let mut found = None;
    creatures(world, |a| {
        if reflect::obj_class(a) == class {
            found = reflect::get::<usize>(a, "MyCharacterStatusComponent").filter(|&s| live(s));
        }
        found.is_none()
    });
    found
}

impl Host<'_> {
    fn world(&self) -> usize {
        if live(self.gm) { unsafe { get_world_from_actor(self.gm) } } else { game_world() }
    }

    fn player(&self, id: &str) -> Option<Player> {
        let id = id.parse::<i64>().ok()?;
        self.on.iter().copied().find(|&p| players::player_data_id(p) == id)
    }

    fn thing(&mut self, name: &str) -> Result<Thing, String> {
        let gone = || format!("{name} is not in the world");
        if name == "rules" {
            return Ok(Thing::Object(self.gm));
        }
        let (kind, rest) = name.split_once(':').ok_or_else(|| format!("{name} is nothing in the game"))?;
        match kind {
            "class" => {
                // The game's own data may be a mod's: the one it runs with answers for the stock class.
                if rest.ends_with(GAME_DATA_CLASS) {
                    return Ok(Thing::Object(active_primal_game_data()));
                }
                let class = load_class(rest)?;
                Ok(Thing::Class { class, cdo: class_cdo(class) })
            }
            "creature" => {
                let key = rest.parse::<u64>().map_err(|_| gone())?;
                if let Some(&at) = self.known.get(&key)
                    && is_creature(at)
                    && creature_id(at) == key
                {
                    return Ok(Thing::Object(at));
                }
                let mut found = 0;
                creatures(self.world(), |a| {
                    if creature_id(a) == key {
                        found = a;
                    }
                    found == 0
                });
                if found == 0 {
                    return Err(gone());
                }
                self.known.insert(key, found);
                Ok(Thing::Object(found))
            }
            "player" => self.player(rest).map(Thing::Player).ok_or_else(gone),
            "item" => {
                let (owner, id) = rest.rsplit_once(':').ok_or_else(gone)?;
                let inv = self.inventory(owner)?;
                let item = dino_items::worn(inv).into_iter().chain(dino_items::carried(inv)).find(|&i| item_name(i).as_deref() == Some(id));
                item.map(Thing::Object).ok_or_else(gone)
            }
            _ => Err(format!("{name} is nothing in the game")),
        }
    }

    fn creature(&mut self, name: &str) -> Result<usize, String> {
        match self.thing(name)? {
            Thing::Object(o) if name.starts_with("creature:") => Ok(o),
            _ => Err(format!("{name} is no creature")),
        }
    }

    fn body(p: Player) -> usize {
        ark_server_abi::survivor::resolve_survivor(p.pc).0
    }

    /// The inventory of a creature or a survivor, 0 for a creature without one.
    fn inventory(&mut self, owner: &str) -> Result<usize, String> {
        match self.thing(owner)? {
            Thing::Object(o) => Ok(dino_items::inventory(o)),
            Thing::Player(p) => Ok(match Self::body(p) {
                0 => 0,
                body => dino_items::inventory(body),
            }),
            Thing::Class { .. } => Err(format!("{owner} has no inventory")),
        }
    }

    fn value(&mut self, it: &Thing, owner: &str, name: &str) -> Value {
        let world = self.world();
        match *it {
            Thing::Class { class, cdo } => match name {
                "@parents" => reflect::class_chain(class).into_iter().map(asset_path).filter(|p| !p.is_null()).map(|p| json!(p.as_str().unwrap_or("").split('.').next())).collect(),
                _ if name.starts_with(STATUS) => living_status(world, class).map_or(Value::Null, |s| {
                    let field = &name[STATUS.len()..];
                    // A living one's most is its own by now; the class's is what it started from.
                    if field.starts_with("MaxStatusValues") { read(class_cdo(reflect::obj_class(s)), field) } else { read(s, field) }
                }),
                _ => read(cdo, name),
            },
            Thing::Player(p) => {
                let body = Self::body(p);
                match name {
                    "@id" => json!(players::player_data_id(p)),
                    "@team" => json!(players::tribe_id(p)),
                    "PlayerName" => json!(players::name(p)),
                    _ if body == 0 => Value::Null,
                    "@at" | "@yaw" => standing(body, name),
                    _ => read(body, name),
                }
            }
            Thing::Object(o) => match name {
                "@id" => json!(creature_id(o)),
                "@team" => read(o, "TargetingTeam"),
                "@class" => json!(reflect::class_name(o)),
                "@path" => asset_path(reflect::obj_class(o)),
                "@at" | "@yaw" => standing(o, name),
                "@built_on" => json!(dino_items::has_platform_structures(world, o)),
                "@worn" => json!(self.inventory(owner).is_ok_and(|inv| dino_items::worn(inv).contains(&o))),
                "@can_drop" => dino_items::can_drop(o).map_or(Value::Null, Value::from),
                "@weapon_damage" => read_fixed_array::<u16, 8>(o, "ItemStatValues")
                    .and_then(|v| compute_item_stat(&read_item_stat_infos(o)[ITEM_STAT_WEAPON_DAMAGE], v[ITEM_STAT_WEAPON_DAMAGE]))
                    .map_or(Value::Null, |d| number(f64::from(d))),
                _ => read(o, name),
            },
        }
    }

    fn values(&mut self, it: &Thing, owner: &str, names: &[&str]) -> Vec<String> {
        names.iter().map(|n| self.value(it, owner, n).to_string()).collect()
    }

    fn answer(&mut self, words: &[&str]) -> Said {
        let world = self.world();
        let none = Ok(Vec::new());
        let decoded = |b64: &str| STANDARD.decode(b64).map_err(|e| e.to_string());
        match words {
            ["clock"] => {
                let network = reflect::get::<usize>(self.gm, "GameState").filter(|&g| live(g)).and_then(|g| reflect::get::<f64>(g, "NetworkTime")).unwrap_or(0.0);
                let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                Ok(vec![since.as_secs().to_string(), world_time_seconds(world).to_string(), network.to_string(), monotonic_ms().to_string()])
            }
            ["place"] => Ok(vec![
                ark_contracts::paths::map_name(Some(self.dir)),
                boot_id(),
                self.dir.to_string_lossy().into_owned(),
                cluster_folder(),
            ]),
            ["saved"] => {
                let at = std::fs::metadata(world_file(world)).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
                Ok(vec![at.map_or(0, |d| d.as_secs()).to_string()])
            }
            ["get", object, names @ ..] => {
                let owner = object.strip_prefix("item:").and_then(|r| r.rsplit_once(':')).map_or(*object, |(owner, _)| owner);
                let it = self.thing(object)?;
                Ok(self.values(&it, owner, names))
            }
            ["each", what @ ("creatures" | "tames"), names @ ..] => {
                let mut out = Vec::new();
                creatures(world, |a| {
                    if *what == "tames" && reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) < WILD_TEAM_MAX {
                        return true;
                    }
                    out.push(format!("creature:{}", creature_id(a)));
                    out.extend(self.values(&Thing::Object(a), "", names));
                    true
                });
                Ok(out)
            }
            ["each", "players", names @ ..] => {
                let mut out = Vec::new();
                for &p in self.on {
                    out.push(format!("player:{}", players::player_data_id(p)));
                    out.extend(self.values(&Thing::Player(p), "", names));
                }
                Ok(out)
            }
            ["each", what, names @ ..] => {
                let owner = what.strip_prefix("items ").ok_or_else(|| format!("there is no list of {what}"))?;
                let inv = self.inventory(owner)?;
                let mut out = Vec::new();
                for item in dino_items::worn(inv).into_iter().chain(dino_items::carried(inv)) {
                    let Some(id) = item_name(item) else { continue };
                    out.push(format!("item:{owner}:{id}"));
                    out.extend(self.values(&Thing::Object(item), owner, names));
                }
                Ok(out)
            }
            ["set", object, name, value] => {
                let Thing::Object(o) = self.thing(object)? else { return Err(format!("{object} cannot be changed")) };
                let value: Value = serde_json::from_str(value).map_err(|e| e.to_string())?;
                match &value {
                    // A list of the game's is set one by one.
                    Value::Array(all) => all.iter().enumerate().try_for_each(|(i, v)| set_prop_by_path(o, &format!("{name}[{i}]"), &from_json(v)))?,
                    v => set_prop_by_path(o, name, &from_json(v))?,
                }
                none
            }
            ["tell", player, text] => {
                let p = self.player(player).ok_or("that survivor is not here")?;
                let text = text.strip_prefix("arkmods ").ok_or("a line to a survivor's game starts with arkmods")?;
                if players::send(p, text) { none } else { Err("the line could not be sent".into()) }
            }
            ["item_bytes", item] => match self.thing(item)? {
                Thing::Object(i) => Ok(vec![STANDARD.encode(dino_items::bytes(i)?)]),
                _ => Err(format!("{item} is no item")),
            },
            ["item_take", item] => {
                let owner = item.strip_prefix("item:").and_then(|r| r.rsplit_once(':')).ok_or("that is no item")?.0;
                let inv = self.inventory(owner)?;
                let Thing::Object(i) = self.thing(item)? else { return Err(format!("{item} is no item")) };
                if dino_items::take(inv, i) { none } else { Err("the item could not be taken".into()) }
            }
            ["item_give", object, data, how] => dino_items::give(self.inventory(object)?, &decoded(data)?, *how == "worn").map(|()| Vec::new()),
            ["drop_bag", object, lasts] => {
                let lasts = lasts.parse::<f64>().map_err(|e| e.to_string())?;
                dino_items::drop_bag(self.inventory(object)?, world_time_seconds(world) + lasts).map(|()| Vec::new())
            }
            ["capture", creature] => {
                let dino = self.creature(creature)?;
                // Safety: a live dino found this moment, on the game thread.
                let data = unsafe { dino_data::capture(dino) }?;
                Ok(vec![STANDARD.encode(&data.bytes), data.name, data.name_in_map])
            }
            ["destroy", creature] => {
                let dino = self.creature(creature)?;
                self.known.clear();
                call_ufunc(dino, "K2_DestroyActor", &[], &[]).map(|_| Vec::new())
            }
            ["spawn", path, at, yaw, player, bytes, name, name_in_map] => {
                let class = load_class(path).map_err(|_| "that dino's mod is not loaded on this map")?;
                let p = self.player(player).ok_or("that survivor is not here")?;
                let at: Vec<f32> = at.split(',').filter_map(|v| v.trim().parse().ok()).collect();
                let at = <[f32; 3]>::try_from(at).map_err(|_| "that is no place")?;
                let data = dino_data::DinoData { bytes: decoded(bytes)?, name_in_map: (*name_in_map).into(), name: (*name).into() };
                let yaw = yaw.parse::<f32>().map_err(|e| e.to_string())?;
                // Safety: the class, the world and the controller are live, on the game thread.
                let dino = unsafe { dino_data::spawn(&data, class, world, at, yaw, players::tribe_id(p), p.pc) }.map_err(|e| match e {
                    dino_data::SpawnError::Duplicate => "that dino is already out in this world".to_string(),
                    dino_data::SpawnError::Failed(why) => why,
                })?;
                Ok(vec![format!("creature:{}", creature_id(dino))])
            }
            ["saved_fields", creature] => {
                let creature = self.creature(creature)?;
                saved::fields(&mut self.classes, creature)
            }
            ["put", creature, part, field, value] => {
                let creature = self.creature(creature)?;
                let obj = saved::part(&mut self.classes, creature, part)?;
                saved::put(&mut self.classes, world, obj, field, value).map(|()| Vec::new())
            }
            ["call", creature, part, function, args @ ..] => {
                let args: Vec<(String, ReflectValue)> = args
                    .iter()
                    .filter_map(|a| a.split_once('='))
                    .map(|(name, v)| (name.into(), serde_json::from_str::<Value>(v).map_or_else(|_| ReflectValue::Str(v.into()), |v| from_json(&v))))
                    .collect();
                let creature = self.creature(creature)?;
                call_ufunc(saved::part(&mut self.classes, creature, part)?, function, &args, &[]).map(|_| Vec::new())
            }
            ["painting", creature] => {
                let painting = painting(self.creature(creature)?);
                let of = |field| painting.and_then(|p| reflect::get::<i32>(p, field)).map(|n| n.to_string());
                Ok(of("UniquePaintingId").into_iter().zip(of("PaintingRevision")).flat_map(|(id, revision)| [id, revision]).collect())
            }
            ["picture", id] => {
                let id = id.parse().map_err(|_| "that is no number of a picture")?;
                Ok(vec![std::fs::read(painting_file(&world_file(world), id)).map_or_else(|_| String::new(), |p| STANDARD.encode(p))])
            }
            ["paint", creature, id, revision, picture] => {
                let numbers = id.parse::<i32>().ok().zip(revision.parse::<i32>().ok()).ok_or("that is no number of a picture")?;
                let (creature, picture) = (self.creature(creature)?, decoded(picture)?);
                let id = if picture.is_empty() { numbers.0 } else { put_picture(&world_file(world), &picture, numbers.0)? };
                paint(creature, id, numbers.1).map(|()| Vec::new())
            }
            ["engram", class, level, points, item, title] => {
                let (level, points) = (level.parse().unwrap_or(0), points.parse().unwrap_or(0));
                for obj in [Some(self.gm), reflect::get::<usize>(self.gm, "GameState")].into_iter().flatten().filter(|&o| live(o)) {
                    // Safety: a live game mode or game state on the game thread.
                    unsafe { set_engram_override(obj, class, false, points, level) }?;
                }
                if !item.is_empty() {
                    let cdo = class_cdo(load_class(item)?);
                    let at = reflect::offset(cdo, "DescriptiveNameBase").filter(|_| is_canonical_ptr(cdo)).ok_or("that item has no name to change")?;
                    if reflect::get_fstring(cdo, "DescriptiveNameBase").as_deref() != Some(title) {
                        unsafe { write_ue_fstring(cdo + at, title) }?;
                    }
                }
                none
            }
            _ => Err(format!("this server cannot {}", words.first().copied().unwrap_or("answer nothing"))),
        }
    }
}

/// The part of a creature that names its picture.
fn painting(creature: usize) -> Option<usize> {
    reflect::get::<usize>(creature, "PaintingComponent").filter(|&p| live(p))
}

/// Gives the creature the picture of that number. The game makes a creature's painting when it is first asked for, and
/// `CopyPaintingComponentFrom` asks for it before it looks at what to copy.
fn paint(creature: usize, id: i32, revision: i32) -> Result<(), String> {
    if painting(creature).is_none() {
        call_ufunc(creature, "CopyPaintingComponentFrom", &[("Other".to_string(), ReflectValue::Null)], &[])?;
    }
    let part = painting(creature).ok_or("the game gave it no painting")?;
    let set = reflect::set(part, "UniquePaintingId", id) && reflect::set(part, "PaintingRevision", revision);
    set.then_some(()).ok_or_else(|| "its painting has no number".into())
}

/// `UPaintingCache::GetNewSaveDir`: where the map that saves to `save_file` keeps the picture of that number.
fn painting_file(save_file: &Path, id: i32) -> PathBuf {
    let (folder, world) = (save_file.parent().unwrap_or(Path::new("")), save_file.file_stem().unwrap_or_default());
    folder.join("ServerPaintingsCache").join(world).join(format!("{id}.pnt"))
}

/// Puts `picture` among the map's own. The answer is the number it has there: another when that one is taken.
fn put_picture(save_file: &Path, picture: &[u8], mut id: i32) -> Result<i32, String> {
    loop {
        let path = painting_file(save_file, id);
        match std::fs::read(&path) {
            Ok(there) if there == picture => return Ok(id),
            Ok(_) => id = (i64::from(id) * 48_271 % 2_147_483_647) as i32,
            Err(_) => {
                let dir = path.parent().ok_or("no folder for paintings")?;
                std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, picture)).map_err(|e| format!("{}: {e}", path.display()))?;
                return Ok(id);
            }
        }
    }
}

fn item_name(item: usize) -> Option<String> {
    item_id_of(item).map(|[a, b]| format!("{a}.{b}"))
}

fn monotonic_ms() -> u128 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis()
}

/// `Name=value` from the server's command line, as its own argument or a `?` option.
fn command_line_value(name: &str) -> Option<String> {
    let raw = std::fs::read("/proc/self/cmdline").ok()?;
    let text = String::from_utf8_lossy(&raw);
    text.split(['\0', '?']).find_map(|part| {
        let (key, value) = part.trim_start_matches('-').split_once('=')?;
        (key.eq_ignore_ascii_case(name) && !value.trim().is_empty()).then(|| value.trim().trim_matches('"').to_string())
    })
}

fn cluster_folder() -> String {
    static FOLDER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FOLDER.get_or_init(|| command_line_value("ClusterDirOverride").unwrap_or_default()).clone()
}

/// The map's `.ark`, whose time says when the world was last saved.
fn world_file(world: usize) -> PathBuf {
    let saved = std::env::current_exe().ok().and_then(|exe| exe.ancestors().nth(3).map(|g| g.join("Saved"))).unwrap_or_default();
    let folder = save_folder(&String::from_utf8_lossy(&std::fs::read("/proc/self/cmdline").unwrap_or_default()));
    saved.join(folder).join(format!("{}.ark", reflect::obj_name(world)))
}

/// The folder under `Saved/` this process writes its world to. Only the `?AltSaveDirectoryName=` map URL option moves
/// saves (testmaps). The cluster maps pass the dash switch, which moves their ini files alone: they save in `SavedArks`.
fn save_folder(cmdline: &str) -> String {
    cmdline
        .split('\0')
        .filter(|arg| !arg.starts_with('-'))
        .flat_map(|arg| arg.split('?'))
        .filter_map(|part| part.split_once('='))
        .find(|(key, value)| key.eq_ignore_ascii_case("AltSaveDirectoryName") && !value.trim().is_empty())
        .map_or_else(|| "SavedArks".into(), |(_, value)| value.trim().trim_matches('"').to_string())
}

/// This process, as distinct from an earlier or later run of the same map.
fn boot_id() -> String {
    static BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let read = || {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let started = stat.rsplit(')').next().and_then(|rest| rest.split_whitespace().nth(19)).unwrap_or("0");
        format!("{}-{started}", std::process::id())
    };
    BOOT.get_or_init(read).clone()
}

/// The libraries this one carries, built from `blood-mods/` by `build.rs`, and the first words of the lines each one hears.
const CARRIED: [(&str, &str, &[u8]); 1] = [("dino-books", "arkmods spellbook", include_bytes!(concat!(env!("OUT_DIR"), "/dino-books.so")))];

unsafe extern "C" {
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
    fn memfd_create(name: *const c_char, flags: c_int) -> c_int;
}

/// Loads a carried library from memory, so no file of it lies about to be mistaken for another build's.
fn load(name: &'static str, hears: &'static str, bytes: &[u8]) -> Result<Loaded, String> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let label = CString::new(name).map_err(|e| e.to_string())?;
    // Safety: a new descriptor that nothing else owns.
    let fd = unsafe { memfd_create(label.as_ptr(), 1) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    std::io::Write::write_all(&mut file, bytes).map_err(|e| e.to_string())?;
    let path = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|e| e.to_string())?;
    // Safety: a mod's library, whose functions have the shapes docs/blood-mods.md gives them.
    unsafe {
        let library = dlopen(path.as_ptr(), 2);
        if library.is_null() {
            return Err(CStr::from_ptr(dlerror()).to_string_lossy().into_owned());
        }
        let find = |name: &CStr| {
            let at = dlsym(library, name.as_ptr());
            if at.is_null() { Err(format!("it has no {}", name.to_string_lossy())) } else { Ok(at) }
        };
        find(c"mod_v1")?;
        let open: extern "C" fn(*const u8, usize) -> u64 = std::mem::transmute(find(c"mod_open")?);
        Ok(Loaded {
            name,
            hears,
            me: open(std::ptr::null(), 0),
            open,
            tell: std::mem::transmute::<*mut c_void, Tell>(find(c"mod_tell")?),
            fault: std::mem::transmute::<*mut c_void, extern "C" fn() -> c_int>(find(c"blood_cdylib_last_trap")?),
            why: std::mem::transmute::<*mut c_void, extern "C" fn() -> *const c_char>(find(c"blood_last_trap_msg")?),
            faults: 0,
        })
    }
}

fn tell(gm: usize, dir: &Path, on: &[Player], event: &[&str], to: impl Fn(&&mut Loaded) -> bool) {
    MODS.with(|mods| {
        let mut mods = mods.borrow_mut();
        let mods = mods.get_or_insert_with(|| {
            CARRIED
                .iter()
                .filter_map(|&(name, hears, bytes)| load(name, hears, bytes).inspect_err(|why| eprintln!("mods: {name} does not load: {why}")).ok())
                .collect()
        });
        let event = pack_words(event);
        for m in mods.iter_mut().filter(|m| m.faults < MOST_FAULTS && to(m)) {
            let mut host = Host { gm, dir, on, answer: Vec::new(), known: HashMap::new(), classes: saved::Classes::default() };
            // The mod only hands `Host` back to `ask`, and is done with it before this returns.
            (m.tell)(m.me, ask, std::ptr::from_mut(&mut host).cast(), event.as_ptr(), event.len());
            if (m.fault)() == 0 {
                m.faults = 0;
                continue;
            }
            m.faults += 1;
            let why = (m.why)();
            let why = if why.is_null() { "no reason given".into() } else { unsafe { CStr::from_ptr(why) }.to_string_lossy() };
            eprintln!("mods: {} went wrong ({why}); it starts over{}", m.name, if m.faults == MOST_FAULTS { ", and is now off until the next build" } else { "" });
            // What it held in memory is in an unknown state; what matters is on disk.
            m.me = (m.open)(std::ptr::null(), 0);
        }
    });
}

pub fn tick(dir: &Path, gm: usize, capable: &HashSet<Player>) {
    let on: Vec<Player> = capable.iter().copied().collect();
    tell(gm, dir, &on, &["tick"], |_| true);
}

pub fn is_mod_line(text: &str) -> bool {
    CARRIED.iter().any(|(_, hears, _)| text.starts_with(hears))
}

/// A line one survivor's game sent.
pub fn said(dir: &Path, gm: usize, p: Player, capable: &HashSet<Player>, text: &str) {
    let on: Vec<Player> = capable.iter().copied().chain((!capable.contains(&p)).then_some(p)).collect();
    let id = players::player_data_id(p).to_string();
    tell(gm, dir, &on, &["say", &id, text], |m| text.starts_with(m.hears));
}

/// A survivor whose game has just said it has our files.
pub fn sync_player(dir: &Path, gm: usize, p: Player) {
    let id = players::player_data_id(p).to_string();
    tell(gm, dir, &[p], &["say", &id, "arkmods hello"], |_| true);
}

#[cfg(test)]
mod tests {
    #[test]
    fn texts_cross_as_the_mods_read_them() {
        let said = ["get", "", "\u{e9}"];
        let raw = super::pack_words(&said);
        assert_eq!(raw, [3, 0, 0, 0, 3, 0, 0, 0, 103, 101, 116, 0, 0, 0, 0, 2, 0, 0, 0, 195, 169]);
        assert_eq!(super::unpack_words(&raw).unwrap(), said);
        assert!(super::unpack_words(&raw[..raw.len() - 1]).is_none() && super::unpack_words(&[255; 4]).is_none());
    }

    #[test]
    fn a_picture_never_takes_the_place_of_another_on_the_map_it_is_brought_to() {
        let dir = std::env::temp_dir().join(format!("blood-mods-paint-{}", std::process::id()));
        let map = dir.join("TheIsland.ark");
        assert_eq!(super::put_picture(&map, b"mine", 7), Ok(7));
        assert_eq!(super::put_picture(&map, b"mine", 7), Ok(7));
        let other = super::put_picture(&map, b"theirs", 7).unwrap();
        assert!(other != 7 && std::fs::read(super::painting_file(&map, 7)).unwrap() == b"mine");
        assert_eq!(std::fs::read(super::painting_file(&map, other)).unwrap(), b"theirs");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_the_url_option_moves_the_world_save() {
        let cluster = "./ShooterGameServer\0Ragnarok?listen\0-server\0-AltSaveDirectoryName=Ragnarok\0";
        assert_eq!(super::save_folder(cluster), "SavedArks");
        let testmap = "./ShooterGameServer\0TheIsland?listen?AltSaveDirectoryName=TestMap_x\0-AltSaveDirectoryName=TestMap_x\0";
        assert_eq!(super::save_folder(testmap), "TestMap_x");
    }
}
