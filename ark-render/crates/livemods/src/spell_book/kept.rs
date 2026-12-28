//! What a dino's own save bytes leave out. `GetDinoData` writes only the fields marked for them
//! (`UProperty::ShouldSerializeValue`); the pregnancy, the orders, the tribe's permissions and the
//! kind of cuddle a baby asks for are marked for world saves alone. The book keeps every such field,
//! whatever class of dino it is on, and puts it back after the game has made the dino again.
//! Links to other things in the world are not kept.

use ark_contracts::spell_book::{DinoBehavior, KeptValue};
use ark_server_abi::offsets::{CPF_SAVE_DATA, CPF_SAVE_GAME, CPF_TRANSIENT};
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{PropInfo, ReflectValue, call_ufunc, get_prop_by_path, list_props, set_prop_by_path};
use ark_server_abi::world::{actor_location_arr, object_asset_path};

/// Fields that are not carried over as they were.
const LEFT_OUT: [&str; 17] = [
    // The game starts these as the dino arrives. An old `LastInAllyRangeTime` would leave it up for
    // claiming, and an old `LastUpdatedBabyAgeAtTime` would grow a baby by its time in the book.
    "LastEnterStasisTime",
    "OriginalCreationTime",
    "NetworkCreationTime",
    "LastEggSpawnChanceTime",
    "UntamedPoopTimeCache",
    "LastInAllyRangeTime",
    "LastUpdatedBabyAgeAtTime",
    "TribeName",
    // How it stood, flew or clung where it was.
    "bIsFlying",
    "bIsLatched",
    "bIsLatchedDownward",
    "bHadStaticBase",
    // With the crate gone the game would take it for a leftover of one.
    "bHadLinkedSupplyCrate",
    // The record has these on their own (`apply_after_spawn`).
    "NextAllowedMatingTime",
    "TamedAtTime",
    "BabyNextCuddleTime",
    // Set to now: a mating counts from it, and one left behind would be over at once.
    MATING_COUNTED,
];
const MATING_COUNTED: &str = "LastUpdatedMatingAtTime";
/// Where the walk a baby asks for began: where it is set down.
const WALK_START: &str = "BabyCuddleWalkStartingLocation";

/// Whether a world save has the field and the dino's save bytes do not.
fn only_in_world_saves(flags: u64) -> bool {
    flags & (CPF_SAVE_GAME | CPF_SAVE_DATA | CPF_TRANSIENT) == CPF_SAVE_GAME
}

fn is_link(kind: &str) -> bool {
    kind.starts_with("ObjectProperty") || kind.starts_with("WeakObjectProperty")
}

/// Reads every field to keep. Times are kept as seconds from `world_now`.
pub fn keep(dino: usize, world_now: f64) -> Vec<(String, KeptValue)> {
    let fields = match list_props(dino) {
        Ok(fields) => fields,
        Err(e) => {
            eprintln!("spellbook: what a dino's save bytes leave out could not be read: {e}");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for field in fields.iter().filter(|f| only_in_world_saves(f.flags) && !LEFT_OUT.contains(&f.name.as_str())) {
        if is_link(&field.prop_class) || (field.prop_class == "ArrayProperty" && is_link(&field.detail)) {
            continue;
        }
        if field.prop_class.starts_with("Asset") || field.detail.starts_with("Asset") {
            eprintln!("spellbook: {} is not kept: no way to read a {}", field.name, field.prop_class);
            continue;
        }
        match read(dino, field).and_then(|value| to_kept(&value, field.prop_class == "DoubleProperty", world_now)) {
            Ok(Some(value)) => out.push((field.name.clone(), value)),
            Ok(None) => {}
            Err(why) => eprintln!("spellbook: {} is not kept: {why}", field.name),
        }
    }
    out
}

/// The whole field: `get_prop_by_path` alone stops a list at its first 64.
fn read(dino: usize, field: &PropInfo) -> Result<ReflectValue, String> {
    if field.prop_class != "ArrayProperty" {
        return get_prop_by_path(dino, &field.name);
    }
    let ReflectValue::Int(len) = get_prop_by_path(dino, &format!("{}.length", field.name))? else {
        return Err("a list without a length".into());
    };
    (0..len).map(|i| get_prop_by_path(dino, &format!("{}[{i}]", field.name))).collect::<Result<_, _>>().map(ReflectValue::Array)
}

/// `None` for anything with a link to another thing in it.
fn to_kept(value: &ReflectValue, is_time: bool, world_now: f64) -> Result<Option<KeptValue>, String> {
    let same = |v: &ReflectValue| to_kept(v, is_time, world_now);
    Ok(Some(match value {
        ReflectValue::Null => KeptValue::Nothing,
        ReflectValue::Bool(b) => KeptValue::Bool(*b),
        ReflectValue::Int(n) => KeptValue::Int(*n),
        ReflectValue::UInt(n) => KeptValue::UInt(*n),
        ReflectValue::Float(x) if !x.is_finite() => return Err(format!("it is {x}")),
        // 0 is a time that was never set.
        ReflectValue::Float(x) if is_time && *x != 0.0 => KeptValue::Moment(x - world_now),
        ReflectValue::Float(x) => KeptValue::Real(*x),
        ReflectValue::Str(s) if s.starts_with('<') && s.ends_with("Property>") => return Err(format!("no way to read a {s}")),
        ReflectValue::Str(s) => KeptValue::Text(s.clone()),
        ReflectValue::Object { ptr, class, .. } if class.ends_with("Class") => {
            KeptValue::Class(object_asset_path(*ptr).ok_or("a class without a path")?)
        }
        ReflectValue::Object { .. } => return Ok(None),
        ReflectValue::Array(items) => match items.iter().map(same).collect::<Result<Option<_>, _>>()? {
            Some(items) => KeptValue::List(items),
            None => return Ok(None),
        },
        ReflectValue::Struct { fields, .. } => {
            let mut out = Vec::with_capacity(fields.len());
            for (name, v) in fields {
                let Some(v) = to_kept(v, false, world_now)? else { return Ok(None) };
                out.push((name.clone(), v));
            }
            KeptValue::Fields(out)
        }
    }))
}

fn from_kept(value: &KeptValue, stored_at: f64) -> ReflectValue {
    match value {
        KeptValue::Nothing => ReflectValue::Null,
        KeptValue::Bool(b) => ReflectValue::Bool(*b),
        KeptValue::Int(n) => ReflectValue::Int(*n),
        KeptValue::UInt(n) => ReflectValue::UInt(*n),
        KeptValue::Real(x) => ReflectValue::Float(*x),
        KeptValue::Moment(from) => ReflectValue::Float(stored_at + from),
        KeptValue::Text(s) | KeptValue::Class(s) => ReflectValue::Str(s.clone()),
        KeptValue::List(items) => ReflectValue::Array(items.iter().map(|v| from_kept(v, stored_at)).collect()),
        KeptValue::Fields(fields) => ReflectValue::Struct {
            type_name: String::new(),
            fields: fields.iter().map(|(name, v)| (name.clone(), from_kept(v, stored_at))).collect(),
        },
    }
}

/// Puts everything back. `stored_at` is when the dino was stored on this world's clock, which may be
/// before the world began.
pub fn put_back(actor: usize, kept: &[(String, KeptValue)], stored_at: f64, world_now: f64) {
    for (name, value) in kept {
        let value = match (name.as_str(), actor_location_arr(actor)) {
            (WALK_START, Some(at)) if !is_nowhere(value) => ReflectValue::Array(at.map(|v| ReflectValue::Float(f64::from(v))).to_vec()),
            _ => from_kept(value, stored_at),
        };
        if let Err(e) = set_prop_by_path(actor, name, &value) {
            eprintln!("spellbook: {name} could not be put back: {e}");
        }
    }
    let _ = reflect::set(actor, MATING_COUNTED, world_now);
    stand_as_a_turret(actor);
}

/// Every part 0: no walk was asked for.
fn is_nowhere(value: &KeptValue) -> bool {
    matches!(value, KeptValue::Fields(parts) if parts.iter().all(|(_, v)| *v == KeptValue::Real(0.0)))
}

/// `APrimalDinoCharacter::BeginPlay` holds a dino saved in turret mode still. It ran before the field
/// was back, so the same call is made again.
fn stand_as_a_turret(actor: usize) {
    if reflect::get_bool(actor, "bIsInTurretMode") == Some(true)
        && let Err(e) = call_ufunc(actor, "SetTurretMode", &[("enabled".to_string(), ReflectValue::Bool(true))], &[])
    {
        eprintln!("spellbook: a dino in turret mode was not held still: {e}");
    }
}

/// The orders a record from before `keep` has. Its pregnancy is gone, so that starts over: from no
/// time at all the game would count it done at once.
pub fn put_back_orders(actor: usize, orders: &DinoBehavior, world_now: f64) {
    let byte = |v: i32| v.clamp(0, 255) as u8;
    let _ = reflect::set(actor, "FollowStoppingDistance", byte(orders.follow_distance));
    let _ = reflect::set(actor, "TamedAITargetingRange", byte(orders.target_range));
    let _ = reflect::set(actor, "TribeGroupInventoryRank", orders.tribe_rank_group);
    for (field, on) in [
        ("bCollectVictimItems", orders.victim_item_collection),
        ("bEnableTamedMating", orders.enable_mating),
        ("bEnableTamedWandering", orders.enable_wandering),
        ("bIsInTurretMode", orders.turret_mode),
        ("bIgnoreAllWhistles", orders.ignore_whistles),
        ("bTamedAIAllowSpecialAttacks", orders.ai_special_attacks),
    ] {
        let _ = reflect::set_bool(actor, field, on);
    }
    let _ = reflect::set(actor, "LastUpdatedGestationAtTime", world_now);
    let _ = reflect::set(actor, MATING_COUNTED, world_now);
    stand_as_a_turret(actor);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn there_and_back(value: &ReflectValue, is_time: bool) -> ReflectValue {
        let kept = to_kept(value, is_time, 1_000.0).unwrap().unwrap();
        let read: KeptValue = serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
        assert_eq!(read, kept);
        from_kept(&read, 5_000.0)
    }

    #[test]
    fn an_unborn_babys_parents_and_every_time_come_back() {
        let parents = ReflectValue::Array(vec![ReflectValue::Struct {
            type_name: String::new(),
            fields: vec![("MaleName".into(), ReflectValue::Str("Zephyr".into())), ("MaleDinoID1".into(), ReflectValue::UInt(4_000_000_000))],
        }]);
        assert_eq!(there_and_back(&parents, false), parents);
        assert_eq!(there_and_back(&ReflectValue::Float(990.0), true), ReflectValue::Float(4_990.0));
        assert_eq!(there_and_back(&ReflectValue::Float(0.0), true), ReflectValue::Float(0.0), "never set stays never set");
        assert_eq!(there_and_back(&ReflectValue::Float(990.0), false), ReflectValue::Float(990.0));
    }

    #[test]
    fn a_link_to_another_thing_is_not_kept_nor_is_a_field_the_save_bytes_have() {
        let link = ReflectValue::Object { ptr: 1, name: "Rex_1".into(), class: "Rex_Character_BP_C".into() };
        assert_eq!(to_kept(&ReflectValue::Array(vec![link]), false, 0.0), Ok(None));
        assert!(only_in_world_saves(CPF_SAVE_GAME));
        assert!(!only_in_world_saves(CPF_SAVE_GAME | CPF_SAVE_DATA));
        assert!(!only_in_world_saves(CPF_SAVE_GAME | CPF_TRANSIENT));
    }
}
