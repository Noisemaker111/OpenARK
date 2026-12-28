//! All a world save would hold of a dino. `GetDinoData` writes only the fields marked for it
//! (`UProperty::ShouldSerializeValue`), and the game writes on a dino as it spawns one from those
//! bytes: it starts waits over, takes away stat points and forgets whom it followed. The book reads
//! every saved field of the dino and of its own parts before the dino goes, and after the game has
//! made it again puts right each one that is not as it was. No field is named here but those the
//! game must write anew, so a class nobody thought of keeps its own fields too.

use ark_contracts::spell_book::{DinoBehavior, KeptValue, Paint, SavedDino, SavedPart};
use ark_server_abi::offsets::{CPF_SAVE_DATA, CPF_SAVE_GAME, CPF_TRANSIENT, OBJ_OUTER};
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{PropInfo, ReflectValue, call_ufunc, list_props, read_prop, write_prop};
use ark_server_abi::ue::{WeakPtr, is_valid_uobj, weak_get, weak_of};
use ark_server_abi::world::{actor_location_arr, class_cdo, find_object, for_each_actor_while, object_asset_path};

/// Fields of the dino that are not as they were.
const NOT_THE_SAME: [&str; 11] = [
    // Its own parts and its own body: a new one has its own.
    "Owner",
    "Instigator",
    PAINTING,
    "MyDeathHarvestingComponent",
    // Whose it is now, as the game has just written.
    "TargetingTeam",
    "TamingTeamID",
    "TribeName",
    // The wall it held on to: it would hang in the air where it is set down.
    "bIsLatched",
    "bIsLatchedDownward",
    // `Tick` works this out from the floor under it.
    "bHadStaticBase",
    // The game removes a dino that has this and no crate.
    "bHadLinkedSupplyCrate",
];
/// Times that stand still in the book: no hunger to catch up on, no growing, no cuddle or egg missed, no mating
/// over at once, not up for claiming for having been away.
const STANDS_STILL: [&str; 6] =
    ["LastEnterStasisTime", "LastUpdatedBabyAgeAtTime", "BabyNextCuddleTime", MATING_COUNTED, "LastEggSpawnChanceTime", "LastInAllyRangeTime"];
const MATING_COUNTED: &str = "LastUpdatedMatingAtTime";
const PAINTING: &str = "PaintingComponent";
/// Its owner within the tribe, as long as it is the same tribe's.
const OWNER: [&str; 2] = ["OwningPlayerID", "OwningPlayerName"];
/// True of a dino that came from another server, as the game has just written.
const ARRIVED: [&str; 4] = ["DinoDownloadedAtTime", "UploadedFromServerName", "PreviousUploadedFromServerName", "LatestUploadedFromServerName"];
/// These go on whatever the book's rules say of waits.
const ALWAYS_COUNTED: [&str; 3] = ["TamedAtTime", "OriginalCreationTime", "DinoDownloadedAtTime"];
/// Where the walk a baby asks for began: as far from it as it was.
const WALK_START: &str = "BabyCuddleWalkStartingLocation";
/// Put right by a call: a body that flies also moves as one.
const FLYING: &str = "bIsFlying";
const FOLLOWS: &str = "TamedFollowTarget";
/// Of its parts: what it carries is in a bag, and with it what it was making (`pack`). How much of
/// each stat it can have is worked out from its levels, and what it has goes on in the book.
const NOT_THE_SAME_OF_PARTS: [&str; 8] = [
    "InventoryItems",
    "EquippedItems",
    "ItemSlots",
    "CraftingItems",
    "ItemCraftQueueEntries",
    "MaxStatusValues",
    "BaseLevelMaxStatusValues",
    "CurrentStatusValues",
];
/// Fields of the status that its stats are worked out from.
const POINTS: [&str; 2] = ["NumberOfLevelUpPointsApplied", "NumberOfLevelUpPointsAppliedTamed"];
/// `get_prop_by_path` stops a list inside another value here.
const LIST_CUT: usize = 64;

const ITS_OWN: &str = "its own part";

/// A map's name and its clock.
#[derive(Clone, Copy)]
pub struct Here<'a> {
    pub world: usize,
    pub map: &'a str,
    pub now: f64,
}

fn is_saved(field: &PropInfo) -> bool {
    field.flags & (CPF_SAVE_GAME | CPF_SAVE_DATA) != 0 && field.flags & CPF_TRANSIENT == 0
}

fn is_named(part: &str, field: &str) -> bool {
    if part.is_empty() { NOT_THE_SAME.contains(&field) } else { NOT_THE_SAME_OF_PARTS.contains(&field) }
}

/// The saved fields of an object, but for those that are not the same.
fn fields_of(obj: usize, part: &str) -> Vec<PropInfo> {
    match list_props(obj) {
        Ok(all) => all.into_iter().filter(|f| is_saved(f) && !is_named(part, &f.name)).collect(),
        Err(e) => {
            eprintln!("spellbook: the saved fields of a {} could not be read: {e}", reflect::class_name(obj));
            Vec::new()
        }
    }
}

fn is_part(dino: usize, obj: usize) -> bool {
    unsafe { is_valid_uobj(obj) && *((obj + OBJ_OUTER) as *const usize) == dino }
}

/// The dino and the objects of its own that its saved fields link to.
fn parts_of(dino: usize) -> Vec<(String, usize)> {
    let own = fields_of(dino, "").into_iter().filter(|f| f.prop_class == "ObjectProperty").filter_map(|f| match read_prop(dino, &f) {
        ReflectValue::Object { ptr, .. } if is_part(dino, ptr) => Some((f.name, ptr)),
        _ => None,
    });
    std::iter::once((String::new(), dino)).chain(own).collect()
}

/// Reads all there is to keep.
pub fn keep(dino: usize, here: Here) -> SavedDino {
    let parts = parts_of(dino)
        .into_iter()
        .map(|(part, obj)| {
            let start = class_cdo(reflect::obj_class(obj));
            let values = fields_of(obj, &part)
                .into_iter()
                .filter_map(|f| {
                    let value = read_prop(obj, &f);
                    (start == 0 || value != read_prop(start, &f)).then(|| {
                        let kept = to_kept(&value, f.is_time(), dino);
                        if let KeptValue::Left(why) = &kept
                            && why != ITS_OWN
                        {
                            eprintln!("spellbook: {} goes with the dino's own bytes alone: {why}", f.name);
                        }
                        (f.name, kept)
                    })
                })
                .collect();
            SavedPart { field: part, values }
        })
        .collect();
    let mut followers = Vec::new();
    for_each_actor_while(here.world, |a| {
        if a != dino && unsafe { is_valid_uobj(a) } && reflect::is_a(a, "PrimalDinoCharacter") && follows(a) == dino {
            followers.push(super::live::dino_key(a));
        }
        true
    });
    let painting = reflect::get::<usize>(dino, PAINTING).filter(|&p| unsafe { is_valid_uobj(p) });
    let paint = painting.and_then(|p| Some(Paint { id: reflect::get::<i32>(p, "UniquePaintingId")?, revision: reflect::get::<i32>(p, "PaintingRevision")? }));
    let at = actor_location_arr(dino).unwrap_or_default();
    SavedDino { map: here.map.to_string(), world_time: here.now, at, parts, followers, paint }
}

trait IsTime {
    fn is_time(&self) -> bool;
}

impl IsTime for PropInfo {
    /// Every saved double of a dino's is a time on the world's clock.
    fn is_time(&self) -> bool {
        self.prop_class == "DoubleProperty" || self.detail == "DoubleProperty"
    }
}

fn follows(dino: usize) -> usize {
    reflect::get::<WeakPtr>(dino, FOLLOWS).map_or(0, |w| weak_get(&w))
}

fn to_kept(value: &ReflectValue, is_time: bool, dino: usize) -> KeptValue {
    let same = |v: &ReflectValue| to_kept(v, is_time, dino);
    let gather = |items: Vec<KeptValue>, all: fn(Vec<KeptValue>) -> KeptValue| match items.iter().find(|v| matches!(v, KeptValue::Left(_))) {
        Some(left) => left.clone(),
        None => all(items),
    };
    match value {
        ReflectValue::Null => KeptValue::Nothing,
        ReflectValue::Bool(b) => KeptValue::Bool(*b),
        ReflectValue::Int(n) => KeptValue::Int(*n),
        ReflectValue::UInt(n) => KeptValue::UInt(*n),
        ReflectValue::Float(x) if !x.is_finite() => KeptValue::Left(format!("it is {x}")),
        // 0 is a time that was never set.
        ReflectValue::Float(x) if is_time && *x != 0.0 => KeptValue::Moment(*x),
        ReflectValue::Float(x) => KeptValue::Real(*x),
        ReflectValue::Str(s) if s.starts_with('<') && s.ends_with("Property>") => KeptValue::Left(format!("no way to read a {s}")),
        ReflectValue::Str(s) => KeptValue::Text(s.clone()),
        ReflectValue::Object { ptr, .. } => link_to(*ptr, dino),
        ReflectValue::Array(items) => gather(items.iter().map(same).collect(), KeptValue::List),
        ReflectValue::Struct { type_name, fields } if fields.is_empty() => KeptValue::Left(format!("a {type_name} too deep to read")),
        ReflectValue::Struct { fields, .. } => {
            let mut out = Vec::with_capacity(fields.len());
            for (name, v) in fields {
                if matches!(v, ReflectValue::Array(items) if items.len() >= LIST_CUT) {
                    return KeptValue::Left("a list too long to read".into());
                }
                match to_kept(v, false, dino) {
                    KeptValue::Left(why) => return KeptValue::Left(why),
                    v => out.push((name.clone(), v)),
                }
            }
            KeptValue::Fields(out)
        }
    }
}

fn link_to(obj: usize, dino: usize) -> KeptValue {
    if !unsafe { is_valid_uobj(obj) } {
        return KeptValue::Nothing;
    }
    if obj == dino || is_part(dino, obj) {
        return KeptValue::Left(ITS_OWN.into());
    }
    if reflect::is_a(obj, "PrimalDinoCharacter") {
        return KeptValue::Dino(super::live::dino_key(obj));
    }
    if reflect::is_a(obj, "ShooterCharacter") {
        return reflect::get::<u64>(obj, "LinkedPlayerDataID").map_or(KeptValue::Nothing, KeptValue::Survivor);
    }
    let path = |o: usize| object_asset_path(o).unwrap_or_default();
    if reflect::is_a(obj, "Actor") {
        return KeptValue::Placed { name: reflect::obj_name(obj), class: path(reflect::obj_class(obj)) };
    }
    // Part of the game's files: a class, a picture, a sound.
    match path(obj) {
        path if path.starts_with("/Game/") || path.starts_with("/Script/") => KeptValue::Class(path),
        _ => KeptValue::Left(format!("a link to a {}", reflect::class_name(obj))),
    }
}

/// The things in the world that are linked to, all found in one look at it.
#[derive(Default)]
struct Found(Vec<(KeptValue, usize)>);

impl Found {
    fn wanted(&mut self, value: &KeptValue) {
        match value {
            KeptValue::Dino(_) | KeptValue::Survivor(_) | KeptValue::Placed { .. } if self.0.iter().all(|(v, _)| v != value) => self.0.push((value.clone(), 0)),
            KeptValue::List(items) => items.iter().for_each(|v| self.wanted(v)),
            KeptValue::Fields(fields) => fields.iter().for_each(|(_, v)| self.wanted(v)),
            _ => {}
        }
    }

    fn look(&mut self, here: Here, same_map: bool) {
        self.0.retain(|(v, _)| same_map || !matches!(v, KeptValue::Placed { .. }));
        if self.0.is_empty() {
            return;
        }
        for_each_actor_while(here.world, |a| {
            if !unsafe { is_valid_uobj(a) } {
                return true;
            }
            for (want, at) in self.0.iter_mut().filter(|(_, at)| *at == 0) {
                let is_it = match want {
                    KeptValue::Dino(key) => reflect::is_a(a, "PrimalDinoCharacter") && super::live::dino_key(a) == *key,
                    KeptValue::Survivor(id) => reflect::is_a(a, "ShooterCharacter") && reflect::get::<u64>(a, "LinkedPlayerDataID") == Some(*id),
                    KeptValue::Placed { name, class } => {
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

    fn at(&self, value: &KeptValue) -> Option<usize> {
        self.0.iter().find(|(v, at)| v == value && *at != 0).map(|(_, at)| *at)
    }
}

/// Its times `later` than they were. `None` for what cannot be put back here: a link to something that is not in this world.
fn from_kept(value: &KeptValue, later: f64, found: &Found) -> Option<ReflectValue> {
    Some(match value {
        KeptValue::Nothing => ReflectValue::Null,
        KeptValue::Bool(b) => ReflectValue::Bool(*b),
        KeptValue::Int(n) => ReflectValue::Int(*n),
        KeptValue::UInt(n) => ReflectValue::UInt(*n),
        KeptValue::Real(x) => ReflectValue::Float(*x),
        KeptValue::Moment(t) => ReflectValue::Float(t + later),
        KeptValue::Text(s) => ReflectValue::Str(s.clone()),
        KeptValue::Class(path) => match find_object(path) {
            0 => ReflectValue::Str(path.clone()),
            ptr => ReflectValue::Object { ptr, name: String::new(), class: String::new() },
        },
        KeptValue::Dino(_) | KeptValue::Survivor(_) | KeptValue::Placed { .. } => {
            ReflectValue::Object { ptr: found.at(value)?, name: String::new(), class: String::new() }
        }
        KeptValue::List(items) => {
            // A link that leads nowhere now is nothing, and the rest of the list is as it was.
            ReflectValue::Array(items.iter().map(|v| from_kept(v, later, found).unwrap_or(ReflectValue::Null)).collect())
        }
        KeptValue::Fields(fields) => ReflectValue::Struct {
            type_name: String::new(),
            fields: fields.iter().map(|(name, v)| (name.clone(), from_kept(v, later, found).unwrap_or(ReflectValue::Null))).collect(),
        },
        KeptValue::Left(_) => return None,
    })
}

/// How much later this map's clock has it than the clock the dino was stored by. A time may come out before the
/// world began.
fn clock_ahead(saved: &SavedDino, here: Here, wall_seconds: f64) -> f64 {
    // The same map's clock ran on, unless the map went back to an earlier save.
    if saved.map == here.map && saved.world_time <= here.now { 0.0 } else { here.now - wall_seconds - saved.world_time }
}

/// Puts right all that is not as it was. `wall_seconds` is how long the dino was in the book, and
/// `waits_go_on` whether its waits went on there. The answer is the dino it was following, when that one is not
/// in this world.
pub fn put_back(actor: usize, saved: &SavedDino, here: Here, wall_seconds: f64, waits_go_on: bool, same_tribe: bool) -> Option<u64> {
    let same_map = saved.map == here.map;
    let ahead = clock_ahead(saved, here, wall_seconds);
    let stood_still = here.now - saved.world_time;
    let moved = actor_location_arr(actor).map(|at| [0, 1, 2].map(|i| at[i] - saved.at[i]));
    let mut found = Found::default();
    saved.parts.iter().flat_map(|p| &p.values).for_each(|(_, v)| found.wanted(v));
    found.look(here, same_map);
    for (part, obj) in parts_of(actor) {
        let Some(kept) = saved.parts.iter().find(|p| p.field == part) else { continue };
        let start = class_cdo(reflect::obj_class(obj));
        let mut new_points = false;
        for field in fields_of(obj, &part) {
            let name = field.name.as_str();
            if part.is_empty() && (name == FLYING || (OWNER.contains(&name) && !same_tribe) || (ARRIVED.contains(&name) && !same_map)) {
                continue;
            }
            let value = match kept.values.iter().find(|(n, _)| n == name) {
                Some((_, value)) => {
                    let still = STANDS_STILL.contains(&name) || (!waits_go_on && !ALWAYS_COUNTED.contains(&name));
                    let value = from_kept(value, if still { stood_still } else { ahead }, &found);
                    if name == WALK_START { value.map(|v| shifted(v, moved.unwrap_or_default())) } else { value }
                }
                None if start != 0 => Some(read_prop(start, &field)),
                None => None,
            };
            let Some(value) = value else { continue };
            if is_same(&value, &read_prop(obj, &field)) {
                continue;
            }
            new_points |= POINTS.contains(&name);
            if let Err(e) = write_prop(obj, &field, &value) {
                eprintln!("spellbook: {name} could not be put back: {e}");
            }
        }
        if new_points && let Err(e) = call_ufunc(obj, "RescaleAllStats", &[], &[]) {
            eprintln!("spellbook: its stats could not be worked out again: {e}");
        }
    }
    let value_of = |name: &str| saved.parts.first().and_then(|p| p.values.iter().find(|(n, _)| n == name)).map(|(_, v)| v);
    if value_of(FLYING) == Some(&KeptValue::Bool(true)) {
        fly(actor);
    }
    stand_as_a_turret(actor);
    if !saved.followers.is_empty() {
        let team = reflect::get::<i32>(actor, "TargetingTeam");
        for_each_actor_while(here.world, |a| {
            if unsafe { is_valid_uobj(a) }
                && reflect::is_a(a, "PrimalDinoCharacter")
                && saved.followers.contains(&super::live::dino_key(a))
                && follows(a) == 0
                && reflect::get::<i32>(a, "TargetingTeam") == team
            {
                let _ = reflect::set(a, FOLLOWS, weak_of(actor));
            }
            true
        });
    }
    match value_of(FOLLOWS) {
        Some(value @ KeptValue::Dino(key)) if found.at(value).is_none() => Some(*key),
        _ => None,
    }
}

/// The same value, whatever either calls its struct and the thing it links to.
fn is_same(a: &ReflectValue, b: &ReflectValue) -> bool {
    match (a, b) {
        (ReflectValue::Object { ptr: a, .. }, ReflectValue::Object { ptr: b, .. }) => a == b,
        (ReflectValue::Array(a), ReflectValue::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| is_same(a, b)),
        (ReflectValue::Struct { fields: a, .. }, ReflectValue::Struct { fields: b, .. }) => {
            a.len() == b.len() && a.iter().zip(b).all(|((n, a), (m, b))| n == m && is_same(a, b))
        }
        _ => a == b,
    }
}

/// A spot as far from the dino as it was; all 0 is no spot at all.
fn shifted(spot: ReflectValue, by: [f32; 3]) -> ReflectValue {
    match spot {
        ReflectValue::Struct { type_name, fields } if fields.len() == 3 && fields.iter().any(|(_, v)| *v != ReflectValue::Float(0.0)) => {
            let add = |v: ReflectValue, by: f32| if let ReflectValue::Float(x) = v { ReflectValue::Float(x + f64::from(by)) } else { v };
            ReflectValue::Struct { type_name, fields: fields.into_iter().zip(by).map(|((name, v), by)| (name, add(v, by))).collect() }
        }
        other => other,
    }
}

/// `APrimalDinoCharacter::SetFlight`: it moves as a flyer again, not only is called one.
fn fly(actor: usize) {
    let yes = |name: &str, on: bool| (name.to_string(), ReflectValue::Bool(on));
    if let Err(e) = call_ufunc(actor, "SetFlight", &[yes("bFly", true), yes("bCancelForceLand", false), yes("SkipAnimsPreventInputCheck", true)], &[]) {
        eprintln!("spellbook: a flying dino was set down on the ground: {e}");
    }
}

/// Gives the dino the picture `paint` names. The game makes a dino's painting when it is first
/// asked for, and `CopyPaintingComponentFrom` asks for it before it looks at what to copy.
pub fn paint(actor: usize, paint: Paint) -> Result<(), String> {
    if reflect::get::<usize>(actor, PAINTING).is_none_or(|p| !unsafe { is_valid_uobj(p) }) {
        call_ufunc(actor, "CopyPaintingComponentFrom", &[("Other".to_string(), ReflectValue::Null)], &[])?;
    }
    let part = reflect::get::<usize>(actor, PAINTING).filter(|&p| unsafe { is_valid_uobj(p) }).ok_or("the game gave it no painting")?;
    let set = reflect::set(part, "UniquePaintingId", paint.id) && reflect::set(part, "PaintingRevision", paint.revision);
    set.then_some(()).ok_or_else(|| "its painting has no number".into())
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
        let kept = to_kept(value, is_time, 0);
        let read: KeptValue = serde_json::from_str(&serde_json::to_string(&kept).unwrap()).unwrap();
        assert_eq!(read, kept);
        from_kept(&read, 4_000.0, &Found::default()).unwrap()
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
    fn a_value_that_cannot_be_read_whole_is_left_as_the_game_has_it() {
        let deep = ReflectValue::Array(vec![ReflectValue::Struct { type_name: "CustomItemData".into(), fields: Vec::new() }]);
        let long = ReflectValue::Struct { type_name: "Crops".into(), fields: vec![("All".into(), ReflectValue::Array(vec![ReflectValue::Int(1); LIST_CUT]))] };
        for value in [deep, long, ReflectValue::Str("<AssetObjectProperty>".into())] {
            let kept = to_kept(&value, false, 0);
            assert!(matches!(kept, KeptValue::Left(_)), "{kept:?}");
            assert_eq!(from_kept(&kept, 0.0, &Found::default()), None);
        }
    }

    #[test]
    fn a_link_that_leads_nowhere_is_not_put_back_and_leaves_the_rest_of_its_list() {
        let none = Found::default();
        assert_eq!(from_kept(&KeptValue::Dino(7), 0.0, &none), None);
        assert_eq!(from_kept(&KeptValue::List(vec![KeptValue::Dino(7), KeptValue::Int(3)]), 0.0, &none), Some(ReflectValue::Array(vec![ReflectValue::Null, ReflectValue::Int(3)])));
    }

    #[test]
    fn the_same_maps_clock_counts_unless_it_went_back() {
        let saved = SavedDino { map: "TheIsland".into(), world_time: 500.25, at: [0.0; 3], parts: Vec::new(), followers: Vec::new(), paint: None };
        let here = |map, now| Here { world: 0, map, now };
        assert_eq!(clock_ahead(&saved, here("TheIsland", 900.0), 60.0), 0.0);
        assert_eq!(clock_ahead(&saved, here("TheIsland", 400.0), 60.0), -160.25);
        assert_eq!(clock_ahead(&saved, here("Ragnarok", 900.0), 60.0), 339.75);
    }

    #[test]
    fn a_babys_walk_is_as_long_as_it_was() {
        let spot = |at: [f64; 3]| ReflectValue::Struct { type_name: "Vector".into(), fields: ["X", "Y", "Z"].into_iter().zip(at).map(|(n, v)| (n.into(), ReflectValue::Float(v))).collect() };
        assert_eq!(shifted(spot([100.0, 0.0, 5.0]), [10.0, 20.0, 0.0]), spot([110.0, 20.0, 5.0]));
        assert_eq!(shifted(spot([0.0; 3]), [10.0, 20.0, 0.0]), spot([0.0; 3]), "no walk was asked for");
    }
}
