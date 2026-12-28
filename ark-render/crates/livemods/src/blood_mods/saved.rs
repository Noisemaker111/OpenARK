//! All a world save writes of a creature, read and put back field by field. `GetDinoData` holds only the fields marked
//! for it (`UProperty::ShouldSerializeValue`), and the game writes on a creature as it spawns one from those bytes, so a
//! mod that takes one out of the world and puts it back asks for the rest. What is to stay as the game has it is the
//! mod's to say: nothing is left out here.

use ark_server_abi::offsets::{CPF_SAVE_DATA, CPF_SAVE_GAME, CPF_TRANSIENT, OBJ_OUTER};
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{PropInfo, ReflectValue, list_props, read_prop, write_prop};
use ark_server_abi::ue::{is_valid_uobj, read};
use ark_server_abi::world::{class_cdo, find_object, for_each_actor_while, object_asset_path};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::rc::Rc;

/// `get_prop_by_path` stops a list inside another value here.
const LIST_CUT: usize = 64;

/// One field as a mod is told it, and keeps it on disk (docs/blood-mods.md).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SavedValue {
    Nothing,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Real(f64),
    Text(String),
    /// A class, by its asset path.
    Class(String),
    /// A time on this map's clock.
    Moment(f64),
    List(Vec<SavedValue>),
    Fields(Vec<(String, SavedValue)>),
    /// A link to a creature, by its id.
    Dino(u64),
    /// A link to a survivor's body, by its player data ID.
    Survivor(u64),
    /// A link to anything else that stands on this map.
    Placed { name: String, class: String },
    /// Not read, and why it is left as the game has it.
    Left(String),
}

/// The fields of each class asked about, listed once: a creature has two thousand.
#[derive(Default)]
pub struct Classes(HashMap<usize, Rc<Vec<PropInfo>>>);

impl Classes {
    fn fields(&mut self, obj: usize) -> Result<Rc<Vec<PropInfo>>, String> {
        let class = reflect::obj_class(obj);
        if let Some(known) = self.0.get(&class) {
            return Ok(known.clone());
        }
        let all = Rc::new(list_props(obj)?);
        self.0.insert(class, all.clone());
        Ok(all)
    }
}

fn live(obj: usize) -> bool {
    unsafe { is_valid_uobj(obj) }
}

fn is_saved(field: &PropInfo) -> bool {
    field.flags & (CPF_SAVE_GAME | CPF_SAVE_DATA) != 0 && field.flags & CPF_TRANSIENT == 0
}

/// Every saved double of a creature's is a time on the world's clock.
fn is_time(field: &PropInfo) -> bool {
    field.prop_class == "DoubleProperty" || field.detail == "DoubleProperty"
}

fn is_part(creature: usize, obj: usize) -> bool {
    live(obj) && unsafe { read::<usize>(obj + OBJ_OUTER) } == creature
}

/// The object `part` names: the creature itself for `""`, or one of its own that it links to.
pub fn part(classes: &mut Classes, creature: usize, part: &str) -> Result<usize, String> {
    if part.is_empty() {
        return Ok(creature);
    }
    let gone = || format!("it has no {part}");
    let all = classes.fields(creature)?;
    let field = all.iter().find(|f| f.name == part && f.prop_class == "ObjectProperty").ok_or_else(gone)?;
    match read_prop(creature, field) {
        ReflectValue::Object { ptr, .. } if is_part(creature, ptr) => Ok(ptr),
        _ => Err(gone()),
    }
}

/// Every saved field of the creature and of its own parts: the part, the field, what it holds, and what its class starts
/// it as.
pub fn fields(classes: &mut Classes, creature: usize) -> Result<Vec<String>, String> {
    let mut parts = vec![(String::new(), creature)];
    for f in classes.fields(creature)?.iter().filter(|f| is_saved(f) && f.prop_class == "ObjectProperty") {
        if let ReflectValue::Object { ptr, .. } = read_prop(creature, f)
            && is_part(creature, ptr)
        {
            parts.push((f.name.clone(), ptr));
        }
    }
    let mut out = Vec::new();
    for (part, obj) in parts {
        let start = class_cdo(reflect::obj_class(obj));
        for f in classes.fields(obj)?.iter().filter(|f| is_saved(f)) {
            let said = |of: usize| serde_json::to_string(&told(&read_prop(of, f), is_time(f), creature)).unwrap_or_default();
            let (now, begins) = (said(obj), if start == 0 { String::new() } else { said(start) });
            out.extend([part.clone(), f.name.clone(), now, begins]);
        }
    }
    Ok(out)
}

fn told(value: &ReflectValue, is_time: bool, creature: usize) -> SavedValue {
    match value {
        ReflectValue::Null => SavedValue::Nothing,
        ReflectValue::Bool(b) => SavedValue::Bool(*b),
        ReflectValue::Int(n) => SavedValue::Int(*n),
        ReflectValue::UInt(n) => SavedValue::UInt(*n),
        ReflectValue::Float(x) if !x.is_finite() => SavedValue::Left(format!("it is {x}")),
        // 0 is a time that was never set.
        ReflectValue::Float(x) if is_time && *x != 0.0 => SavedValue::Moment(*x),
        ReflectValue::Float(x) => SavedValue::Real(*x),
        ReflectValue::Str(s) if s.starts_with('<') && s.ends_with("Property>") => SavedValue::Left(format!("no way to read a {s}")),
        ReflectValue::Str(s) => SavedValue::Text(s.clone()),
        ReflectValue::Object { ptr, .. } => link_to(*ptr, creature),
        ReflectValue::Array(items) => {
            let all: Vec<_> = items.iter().map(|v| told(v, is_time, creature)).collect();
            // One that cannot be kept takes the list with it.
            all.iter().find(|v| matches!(v, SavedValue::Left(_))).cloned().unwrap_or(SavedValue::List(all))
        }
        ReflectValue::Struct { type_name, fields } if fields.is_empty() => SavedValue::Left(format!("a {type_name} too deep to read")),
        ReflectValue::Struct { fields, .. } => {
            let mut out = Vec::with_capacity(fields.len());
            for (name, v) in fields {
                if matches!(v, ReflectValue::Array(items) if items.len() >= LIST_CUT) {
                    return SavedValue::Left("a list too long to read".into());
                }
                match told(v, false, creature) {
                    SavedValue::Left(why) => return SavedValue::Left(why),
                    v => out.push((name.clone(), v)),
                }
            }
            SavedValue::Fields(out)
        }
    }
}

fn link_to(obj: usize, creature: usize) -> SavedValue {
    if !live(obj) {
        return SavedValue::Nothing;
    }
    if obj == creature || is_part(creature, obj) {
        return SavedValue::Left("its own part".into());
    }
    if reflect::is_a(obj, "PrimalDinoCharacter") {
        return SavedValue::Dino(super::creature_id(obj));
    }
    if reflect::is_a(obj, "ShooterCharacter") {
        return reflect::get::<u64>(obj, "LinkedPlayerDataID").map_or(SavedValue::Nothing, SavedValue::Survivor);
    }
    let path = |o: usize| object_asset_path(o).unwrap_or_default();
    if reflect::is_a(obj, "Actor") {
        return SavedValue::Placed { name: reflect::obj_name(obj), class: path(reflect::obj_class(obj)) };
    }
    // Part of the game's files: a class, a picture, a sound.
    match path(obj) {
        path if path.starts_with("/Game/") || path.starts_with("/Script/") => SavedValue::Class(path),
        _ => SavedValue::Left(format!("a link to a {}", reflect::class_name(obj))),
    }
}

/// The things in the world that a value links to, all found in one look at it.
#[derive(Default)]
struct Found(Vec<(SavedValue, usize)>);

impl Found {
    fn wanted(&mut self, value: &SavedValue) {
        match value {
            SavedValue::Dino(_) | SavedValue::Survivor(_) | SavedValue::Placed { .. } if self.0.iter().all(|(v, _)| v != value) => {
                self.0.push((value.clone(), 0));
            }
            SavedValue::List(items) => items.iter().for_each(|v| self.wanted(v)),
            SavedValue::Fields(fields) => fields.iter().for_each(|(_, v)| self.wanted(v)),
            _ => {}
        }
    }

    fn look(&mut self, world: usize) {
        if self.0.is_empty() {
            return;
        }
        for_each_actor_while(world, |a| {
            if !live(a) {
                return true;
            }
            for (want, at) in self.0.iter_mut().filter(|(_, at)| *at == 0) {
                let is_it = match want {
                    SavedValue::Dino(id) => reflect::is_a(a, "PrimalDinoCharacter") && super::creature_id(a) == *id,
                    SavedValue::Survivor(id) => reflect::is_a(a, "ShooterCharacter") && reflect::get::<u64>(a, "LinkedPlayerDataID") == Some(*id),
                    SavedValue::Placed { name, class } => {
                        reflect::obj_name(a) == *name && object_asset_path(reflect::obj_class(a)).as_ref() == Some(class)
                    }
                    _ => false,
                };
                if is_it {
                    *at = a;
                }
            }
            self.0.iter().any(|(_, at)| *at == 0)
        });
    }

    fn at(&self, value: &SavedValue) -> Option<usize> {
        self.0.iter().find(|(v, at)| v == value && *at != 0).map(|(_, at)| *at)
    }
}

fn object(ptr: usize) -> ReflectValue {
    ReflectValue::Object { ptr, name: String::new(), class: String::new() }
}

/// The value as the game holds it. A link in a list that leads nowhere is nothing, and the rest of the list stands.
fn meant(value: &SavedValue, found: &Found) -> Result<ReflectValue, String> {
    let inside = |v: &SavedValue| meant(v, found).unwrap_or(ReflectValue::Null);
    Ok(match value {
        SavedValue::Nothing => ReflectValue::Null,
        SavedValue::Bool(b) => ReflectValue::Bool(*b),
        SavedValue::Int(n) => ReflectValue::Int(*n),
        SavedValue::UInt(n) => ReflectValue::UInt(*n),
        SavedValue::Real(x) | SavedValue::Moment(x) => ReflectValue::Float(*x),
        SavedValue::Text(s) => ReflectValue::Str(s.clone()),
        SavedValue::Class(path) => match find_object(path) {
            0 => ReflectValue::Str(path.clone()),
            ptr => object(ptr),
        },
        SavedValue::Dino(_) | SavedValue::Survivor(_) | SavedValue::Placed { .. } => object(found.at(value).ok_or("what it links to is not in this world")?),
        SavedValue::List(items) => ReflectValue::Array(items.iter().map(inside).collect()),
        SavedValue::Fields(fields) => {
            ReflectValue::Struct { type_name: String::new(), fields: fields.iter().map(|(name, v)| (name.clone(), inside(v))).collect() }
        }
        SavedValue::Left(why) => return Err(why.clone()),
    })
}

/// Puts one saved value on `obj`.
pub fn put(classes: &mut Classes, world: usize, obj: usize, field: &str, value: &str) -> Result<(), String> {
    let value: SavedValue = serde_json::from_str(value).map_err(|e| e.to_string())?;
    let all = classes.fields(obj)?;
    let field = all.iter().find(|f| f.name == field).ok_or_else(|| format!("the game has no {field}"))?;
    let mut found = Found::default();
    found.wanted(&value);
    found.look(world);
    write_prop(obj, field, &meant(&value, &found)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn there_and_back(value: &ReflectValue, is_time: bool) -> ReflectValue {
        let text = serde_json::to_string(&told(value, is_time, 0)).unwrap();
        meant(&serde_json::from_str(&text).unwrap(), &Found::default()).unwrap()
    }

    #[test]
    fn values_come_back_as_they_were_and_a_time_is_called_one() {
        let float = ReflectValue::Float;
        let row = |k: &str, v| (k.to_string(), v);
        for v in [float(f64::from(0.1f32)), float(-7.0), ReflectValue::Int(-3), ReflectValue::UInt(u64::MAX), ReflectValue::Str("é \"\\\n".into()), ReflectValue::Null] {
            assert_eq!(there_and_back(&v, false), v);
        }
        assert_eq!(told(&float(5.0), true, 0), SavedValue::Moment(5.0));
        assert_eq!(told(&float(0.0), true, 0), SavedValue::Real(0.0));
        let parents = ReflectValue::Array(vec![ReflectValue::Struct { type_name: String::new(), fields: vec![row("MaleDinoID1", ReflectValue::Int(7)), row("Name", ReflectValue::Str("Pa".into()))] }]);
        assert_eq!(there_and_back(&parents, false), parents);
    }

    #[test]
    fn what_cannot_be_read_whole_is_left_as_the_game_has_it() {
        let long = ReflectValue::Struct { type_name: "Big".into(), fields: vec![("L".into(), ReflectValue::Array(vec![ReflectValue::Null; LIST_CUT]))] };
        assert!(matches!(told(&long, false, 0), SavedValue::Left(_)));
        assert!(matches!(told(&ReflectValue::Str("<MapProperty>".into()), false, 0), SavedValue::Left(_)));
        assert!(matches!(told(&ReflectValue::Array(vec![ReflectValue::Null, ReflectValue::Float(f64::NAN)]), false, 0), SavedValue::Left(_)));
    }

    #[test]
    fn a_link_that_leads_nowhere_is_refused_and_leaves_the_rest_of_its_list() {
        let gone = SavedValue::Dino(5);
        assert!(meant(&gone, &Found::default()).is_err());
        let list = SavedValue::List(vec![gone, SavedValue::Int(2)]);
        assert_eq!(meant(&list, &Found::default()), Ok(ReflectValue::Array(vec![ReflectValue::Null, ReflectValue::Int(2)])));
    }
}
