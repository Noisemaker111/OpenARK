//! Handover carry-over for world content the game never saves, and what the handover's save
//! leaves out. Supply crates (and their beams) carry `AActor::bPreventSaving`, so
//! `UWorld::SaveToFile` skips them and a handover's new server had none of the old server's crates
//! and spawned its own somewhere else (wd1 census, Dec 14 2026: 45 crates -> 14 kept in place, 31
//! lost, 9 new).
//!
//! Old server, around the handover's save (`save.rs`): [`before_save`] clears the flag on every
//! carried actor so the save writes it (with its inventory), sets it on what the standby already
//! has from warm.ark (wild creatures, NPC zone managers), and lists each crate's spawn volume and
//! drop in `handover-carry.txt`; [`after_save`] puts every flag back.
//!
//! New server, around the delta load (`handover.rs`): [`before_delta_load`] destroys the standby's
//! own carried-class actors (a crate's `Destroyed` takes it out of its volume);
//! [`after_delta_read`] marks each landed crate landed before its `BeginPlay` (the blueprint's
//! `bFinishedSpawn` is not saved); [`after_delta_load`] hands each crate back to its volume
//! (`LinkedToCrateSpawnVolume` and the volume's `MyCrates`, so the volume counts it and does not
//! refill around it) and puts a crate that was still dropping on its landing spot. The crate
//! blueprint starts its 148 s sky drop on `BeginPlay` whatever `bFinishedSpawn` says, so
//! [`on_tick`] finds that drop matinee (the crate's `ControllingMatineeActors`) and sets it where the old
//! server's was: the end for a landed crate (it lands through the blueprint's own
//! `OnCompletedSpawning`), the same point for one still dropping. It runs before any player is
//! back.
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::resolve_state_dir;
use ark_server_abi::reflect_call::{ReflectValue, call_ufunc, get_prop_by_path};
use ark_server_abi::ue::{FRotator, FVector, WeakPtr, is_pending_kill, is_valid_uobj, tarray_push_obj, weak_get, weak_of};
use ark_server_abi::{reflect, world};
use game_toolkit::ptr::GamePtr;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

pub const CARRY_TXT: &str = "handover-carry.txt";
/// The game's "never save me" actor flag.
const PREVENT_SAVING: &str = "bPreventSaving";
const SUPPLY_CRATE: &str = "PrimalStructureItemContainer_SupplyCrate";
const CRATE_VOLUME: &str = "SupplyCrateSpawningVolume";
/// Weak pointer on a crate to the volume that spawned it.
const CRATE_LINK: &str = "LinkedToCrateSpawnVolume";
/// The volume's own crates: `CheckCrateSpawn` spawns while this is under `MaxNumCrates`.
const VOLUME_CRATES: &str = "MyCrates";
const CRATE_ITEMS_MADE: &str = "bGeneratedCrateItems";
/// Supply crate blueprint: the sky drop is over (not saved).
const CRATE_LANDED: &str = "bFinishedSpawn";
/// Supply crate blueprint: the matinee class its `BeginPlay` spawns to drop it. Cleared on a landed
/// crate before `BeginPlay`, so nothing drops: a server-side jump to the drop's end still let
/// reconnecting clients play the replicated drop from the top (a sky streak in the after shot).
const CRATE_DROP_CLASS: &str = "SpawnInMatinee";
/// Unsaved actors the handover carries, by base class.
const CARRIED: &[&str] = &[SUPPLY_CRATE];
/// How long after the delta load a carried crate's replayed drop is looked for.
const DROP_WATCH: Duration = Duration::from_secs(60);
/// A carry file older than its delta by more than this belongs to an earlier, failed handover.
const MAX_CARRY_AGE: Duration = Duration::from_secs(120);

static DROPS_PENDING: AtomicBool = AtomicBool::new(false);
/// Carried crates whose replayed drop is still to set: crate, name, where its drop should be
/// (`None`: the end).
static DROPS: Mutex<Option<(Instant, Vec<(usize, String, Option<f32>)>)>> = Mutex::new(None);

/// A crate's drop on the old server: the drop matinee's place (the landing spot) and position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drop {
    pub landing: [f32; 3],
    pub at: f32,
}

/// One carried crate: its object name, class, the volume that owns it, where it stands, and its
/// drop when it was still dropping.
#[derive(Clone, Debug, PartialEq)]
pub struct CarriedCrate {
    pub name: String,
    pub class: String,
    pub volume: String,
    pub at: [f32; 3],
    pub drop: Option<Drop>,
}

/// `handover-carry.txt`: `carry v3 actors=N`, then per crate
/// `K<TAB>name<TAB>class<TAB>volume<TAB>x<TAB>y<TAB>z<TAB>drop` (`drop`: `-` when it has landed,
/// else `x,y,z,position` of its drop matinee).
pub fn format(actors: usize, crates: &[CarriedCrate]) -> String {
    let mut out = format!("carry v3 actors={actors}\n");
    for k in crates {
        let drop = k.drop.map_or("-".to_string(), |d| format!("{:.0},{:.0},{:.0},{:.4}", d.landing[0], d.landing[1], d.landing[2], d.at));
        out.push_str(&format!("K\t{}\t{}\t{}\t{:.0}\t{:.0}\t{:.0}\t{drop}\n", k.name, k.class, k.volume, k.at[0], k.at[1], k.at[2]));
    }
    out
}

pub fn parse(text: &str) -> Option<Vec<CarriedCrate>> {
    let mut lines = text.lines();
    if !lines.next()?.starts_with("carry v3 ") {
        return None;
    }
    let drop = |s: &str| -> Option<Drop> {
        let v: Vec<f32> = s.split(',').map(|n| n.parse().ok()).collect::<Option<_>>()?;
        (v.len() == 4).then(|| Drop { landing: [v[0], v[1], v[2]], at: v[3] })
    };
    Some(
        lines
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                if f.len() != 8 || f[0] != "K" {
                    return None;
                }
                Some(CarriedCrate {
                    name: f[1].into(),
                    class: f[2].into(),
                    volume: f[3].into(),
                    at: [f[4].parse().ok()?, f[5].parse().ok()?, f[6].parse().ok()?],
                    drop: if f[7] == "-" { None } else { Some(drop(f[7])?) },
                })
            })
            .collect(),
    )
}

fn carried(actor: usize) -> bool {
    CARRIED.iter().any(|c| reflect::is_a(actor, c))
}

pub(crate) fn unsaved(actor: usize) -> bool {
    reflect::get_bool(actor, PREVENT_SAVING) == Some(true)
}

/// Where an actor stands in the world (its root's world location; a dropping crate's relative
/// location is relative to its drop).
pub(crate) fn world_location(a: usize) -> [f32; 3] {
    world::actor_root_location(a).map(|v| [v.x, v.y, v.z]).or_else(|| world::actor_location_arr(a)).unwrap_or_default()
}

/// A crate's spawn volume (0: none, or not a crate).
pub(crate) fn crate_volume(c: usize) -> usize {
    if reflect::is_a(c, SUPPLY_CRATE) { read_weak(c, CRATE_LINK) } else { 0 }
}

/// For a crate spawn volume: how many crates it counts as its own, and its `MaxNumCrates`.
pub(crate) fn volume_crates(v: usize) -> Option<(i32, i32)> {
    if !reflect::is_a(v, CRATE_VOLUME) {
        return None;
    }
    let list = reflect::offset(v, VOLUME_CRATES)?;
    let p = GamePtr::<u8>::new(v)?;
    Some((p.read_at::<i32>(list + 8)?, reflect::get::<i32>(v, "MaxNumCrates").unwrap_or(-1)))
}

fn read_weak(obj: usize, field: &'static str) -> usize {
    let Some(off) = reflect::offset(obj, field) else { return 0 };
    GamePtr::<u8>::new(obj).and_then(|p| p.read_at::<WeakPtr>(off)).map_or(0, |w| weak_get(&w))
}

/// The matinee that drives a crate's drop (`AActor::ControllingMatineeActors`), while it drops.
fn drop_matinee(c: usize) -> Option<usize> {
    match get_prop_by_path(c, "ControllingMatineeActors[0]") {
        Ok(ReflectValue::Object { ptr, .. }) if ptr != 0 && unsafe { is_valid_uobj(ptr) } => Some(ptr),
        _ => None,
    }
}

fn carry_path() -> Option<PathBuf> {
    resolve_state_dir().map(|d| d.join(CARRY_TXT))
}

/// What [`before_save`] changed for the handover's save; [`after_save`] puts it back: carried
/// actors it cleared the flag on, and warm-only actors it set the flag on.
pub struct Cleared {
    carried: Vec<usize>,
    held_back: Vec<usize>,
}

/// The `TargetingTeam` of tamed creatures and players starts here; wild ones are below.
const FIRST_OWNED_TEAM: i32 = 50_000;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Other,
    Creature,
    ZoneManager,
}

/// arksplit's warm-only classes: creatures (`_Character_`, not a player pawn) and NPC zone managers.
fn kind_of(class: &str) -> Kind {
    if class.starts_with("NPCZoneManager") {
        Kind::ZoneManager
    } else if class.contains("_Character_") && !class.contains("PlayerPawn") {
        Kind::Creature
    } else {
        Kind::Other
    }
}

/// An actor the standby already has from warm.ark, so the handover's save leaves it out: an untamed
/// creature that is not carried or based on anything, or an NPC zone manager. The save then holds
/// what the delta needs (~2% of objects on The Island) instead of the whole world.
fn warm_only(a: usize, kinds: &mut HashMap<usize, Kind>) -> bool {
    let kind = *kinds.entry(reflect::obj_class(a)).or_insert_with(|| kind_of(&reflect::class_name(a)));
    match kind {
        Kind::Other => false,
        Kind::ZoneManager => true,
        Kind::Creature => {
            let wild = reflect::get::<i32>(a, "TargetingTeam").is_some_and(|t| t < FIRST_OWNED_TEAM);
            let root = reflect::get::<usize>(a, "RootComponent").filter(|&r| unsafe { is_valid_uobj(r) });
            let attached = root.and_then(|r| reflect::get::<usize>(r, "AttachParent")).is_some_and(|p| p != 0);
            wild && !attached
        }
    }
}

/// Old server, game thread, right before the handover's `SaveWorld`.
pub fn before_save() -> Cleared {
    let world = world::game_world();
    let mut cleared = Vec::new();
    let mut held_back = Vec::new();
    let mut kinds = HashMap::new();
    let mut found = Vec::new();
    let mut seen = 0usize;
    if world == 0 {
        return Cleared { carried: cleared, held_back };
    }
    world::for_each_actor(world, |a| {
        if !carried(a) {
            if warm_only(a, &mut kinds) && !unsaved(a) && reflect::set_bool(a, PREVENT_SAVING, true) {
                held_back.push(a);
            }
            return;
        }
        seen += 1;
        if unsaved(a) && reflect::set_bool(a, PREVENT_SAVING, false) {
            cleared.push(a);
        }
        // Every crate, saved or not: the new server links each one back to its volume.
        if reflect::is_a(a, SUPPLY_CRATE) {
            found.push(a);
        }
    });
    let crates: Vec<CarriedCrate> = found
        .iter()
        .map(|&a| {
            let vol = read_weak(a, CRATE_LINK);
            // A drop at its end has landed (its crate only waits for the matinee to let go).
            let drop = drop_matinee(a)
                .map(|m| (m, reflect::get::<f32>(m, "InterpPosition").unwrap_or(0.0)))
                .filter(|&(m, at)| !matches!(get_prop_by_path(m, "MatineeData.InterpLength"), Ok(ReflectValue::Float(len)) if f64::from(at) >= len - 0.01))
                .map(|(m, at)| Drop { landing: world_location(m), at });
            CarriedCrate {
                name: reflect::obj_name(a),
                class: reflect::class_name(a),
                volume: if vol == 0 { String::new() } else { reflect::obj_name(vol) },
                at: world_location(a),
                drop,
            }
        })
        .collect();
    let text = format(cleared.len(), &crates);
    match carry_path().map(|p| atomic_write(&p, &text)) {
        Some(Ok(())) => eprintln!(
            "arkfix: handover carry: {} of {seen} carried-class actors were unsaved and go into the save; {} supply crates listed ({} dropping); {} warm-only actors left out",
            cleared.len(),
            crates.len(),
            crates.iter().filter(|k| k.drop.is_some()).count(),
            held_back.len()
        ),
        Some(Err(e)) => eprintln!("arkfix: handover carry: {CARRY_TXT} not written: {e}"),
        None => eprintln!("arkfix: handover carry: no state dir, {CARRY_TXT} not written"),
    }
    Cleared { carried: cleared, held_back }
}

/// Old server, right after the handover's save: every flag goes back (later autosaves save the
/// whole world again and skip what the game never saves).
pub fn after_save(c: Cleared) {
    for (list, prevent) in [(c.carried, true), (c.held_back, false)] {
        for a in list {
            if unsafe { is_valid_uobj(a) } {
                reflect::set_bool(a, PREVENT_SAVING, prevent);
            }
        }
    }
}

/// The carry file the old server wrote for this delta, if it is this handover's.
fn read_carry(delta: &str) -> Option<Vec<CarriedCrate>> {
    let p = carry_path()?;
    let carry_at = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
    let delta_at = std::fs::metadata(delta).and_then(|m| m.modified()).unwrap_or(SystemTime::now());
    if delta_at.duration_since(carry_at).unwrap_or_default() > MAX_CARRY_AGE {
        eprintln!("arkfix: handover carry: {} is older than the delta, ignored", p.display());
        return None;
    }
    parse(&std::fs::read_to_string(&p).ok()?)
}

/// New server, before the delta load: the standby's own crates and the like go, since the old
/// server's come in with the delta. Nothing happens without this handover's carry file (an old
/// server without the carry keeps what it had before: the standby's own).
pub fn before_delta_load(world: usize, delta: &str) -> bool {
    if read_carry(delta).is_none() {
        return false;
    }
    let mut own = Vec::new();
    world::for_each_actor(world, |a| {
        if carried(a) && unsaved(a) {
            own.push(a);
        }
    });
    let destroyed = own.iter().filter(|&&a| world::destroy_actor(world, a)).count();
    eprintln!("arkfix: handover carry: destroyed {destroyed} of the standby's own {} carried-class actors", own.len());
    true
}

/// The world's crates and crate volumes by object name.
fn crates_and_volumes(world: usize) -> (HashMap<String, usize>, HashMap<String, usize>) {
    let mut volumes: HashMap<String, usize> = HashMap::new();
    let mut crates: HashMap<String, usize> = HashMap::new();
    world::for_each_actor(world, |a| {
        if reflect::is_a(a, CRATE_VOLUME) {
            volumes.insert(reflect::obj_name(a), a);
        } else if reflect::is_a(a, SUPPLY_CRATE) {
            crates.insert(reflect::obj_name(a), a);
        }
    });
    (crates, volumes)
}

/// New server, after `LoadFromFile` and before the loaded actors' `BeginPlay`: a crate that had
/// landed on the old server is marked landed; every crate's replayed drop is watched for.
pub fn after_delta_read(world: usize, delta: &str) {
    let Some(want) = read_carry(delta) else { return };
    let (crates, _) = crates_and_volumes(world);
    let mut watch = Vec::new();
    for k in &want {
        let Some(&c) = crates.get(&k.name) else { continue };
        if k.drop.is_none() {
            reflect::set_bool(c, CRATE_LANDED, true);
            reflect::set::<usize>(c, CRATE_DROP_CLASS, 0);
        }
        watch.push((c, k.name.clone(), k.drop.map(|d| d.at)));
    }
    eprintln!("arkfix: handover carry: watching {} crates for a replayed drop", watch.len());
    *DROPS.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), watch));
    DROPS_PENDING.store(true, Ordering::Release);
}

/// Game thread, every tick while [`after_delta_read`]'s watch runs: a carried crate's replayed drop
/// matinee is set where the old server's drop was (`AMatineeActor::SetPosition(at, bJump)`; the
/// end, `InterpLength`, for a landed crate). A carried crate that goes is logged with its age.
pub fn on_tick() {
    if !DROPS_PENDING.load(Ordering::Acquire) {
        return;
    }
    let mut g = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    let Some((since, watch)) = g.as_mut() else { return };
    let ms = since.elapsed().as_millis();
    watch.retain(|(c, name, _)| {
        let gone = !unsafe { is_valid_uobj(*c) } || unsafe { is_pending_kill(*c) };
        if gone {
            eprintln!("arkfix: handover carry: {name} went {ms} ms after the load");
        }
        !gone
    });
    let mut set = (0, 0);
    watch.retain(|&(c, _, at)| {
        let Some(m) = drop_matinee(c) else { return true };
        let to = match at {
            Some(at) => f64::from(at),
            None => match get_prop_by_path(m, "MatineeData.InterpLength") {
                Ok(ReflectValue::Float(f)) => f,
                _ => return true,
            },
        };
        if call_ufunc(m, "SetPosition", &[], &[ReflectValue::Float(to), ReflectValue::Bool(true)]).is_err() {
            return true;
        }
        if at.is_some() { set.1 += 1 } else { set.0 += 1 }
        false
    });
    if set != (0, 0) {
        eprintln!("arkfix: handover carry: replayed drops set {ms} ms after the load: {} landed (to the end), {} still dropping (to the old point)", set.0, set.1);
    }
    if watch.is_empty() || since.elapsed() > DROP_WATCH {
        if !watch.is_empty() {
            eprintln!("arkfix: handover carry: {} carried crates replayed no drop", watch.len());
        }
        *g = None;
        DROPS_PENDING.store(false, Ordering::Release);
    }
}

/// New server, after the delta load: each carried crate goes back to its volume, and one still
/// dropping onto its landing spot (its drop matinee then starts there).
pub fn after_delta_load(world: usize, delta: &str) {
    let Some(want) = read_carry(delta) else { return };
    let (crates, volumes) = crates_and_volumes(world);
    let (mut linked, mut missing, mut no_volume, mut regen, mut dropping) = (0, 0, 0, 0, 0);
    for k in &want {
        let Some(&c) = crates.get(&k.name) else {
            missing += 1;
            continue;
        };
        reflect::set_bool(c, PREVENT_SAVING, true);
        if let Some(d) = k.drop {
            let yaw = world::actor_location_yaw(c).map_or(0.0, |(_, y)| y);
            let l = FVector { x: d.landing[0], y: d.landing[1], z: d.landing[2] };
            dropping += usize::from(world::teleport_actor(c, l, FRotator { pitch: 0.0, yaw, roll: 0.0 }, true));
        }
        regen += usize::from(reflect::get_bool(c, CRATE_ITEMS_MADE) == Some(false));
        let Some(&v) = volumes.get(&k.volume) else {
            no_volume += 1;
            continue;
        };
        let link = reflect::offset(c, CRATE_LINK);
        let list = reflect::offset(v, VOLUME_CRATES);
        let (Some(link), Some(list), Some(cp)) = (link, list, GamePtr::<u8>::new(c)) else {
            no_volume += 1;
            continue;
        };
        if cp.write_at(link, weak_of(v)) && tarray_push_obj(v + list, c) {
            linked += 1;
        }
    }
    eprintln!(
        "arkfix: handover carry: {} crates carried, {linked} linked to their volume, {missing} missing after the load, {no_volume} without a volume, {regen} without generated items, {dropping} still dropping (on their landing spot)",
        want.len()
    );
    if let Some(p) = carry_path() {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_only_classes_match_arksplit() {
        assert!(kind_of("Raptor_Character_BP_C") == Kind::Creature);
        assert!(kind_of("PlayerPawnTest_Male_C") == Kind::Other);
        assert!(kind_of("NPCZoneManagerBlueprint_Land_C") == Kind::ZoneManager);
        assert!(kind_of("SupplyCrate_Level03_C") == Kind::Other);
    }

    #[test]
    fn carry_file_round_trips_crates() {
        let crates = vec![
            CarriedCrate {
                name: "SupplyCrate_Level03_C_12".into(),
                class: "SupplyCrate_Level03_C".into(),
                volume: "SupplyCrateSpawningVolume_7".into(),
                at: [-1200.0, 3400.0, 25.0],
                drop: None,
            },
            CarriedCrate {
                name: "SupplyCrate_Level15_C_2".into(),
                class: "SupplyCrate_Level15_C".into(),
                volume: String::new(),
                at: [0.0, 0.0, 2991.0],
                drop: Some(Drop { landing: [10.0, 20.0, 30.0], at: 4.75 }),
            },
        ];
        let text = format(3, &crates);
        assert_eq!(
            text,
            "carry v3 actors=3\nK\tSupplyCrate_Level03_C_12\tSupplyCrate_Level03_C\tSupplyCrateSpawningVolume_7\t-1200\t3400\t25\t-\nK\tSupplyCrate_Level15_C_2\tSupplyCrate_Level15_C\t\t0\t0\t2991\t10,20,30,4.7500\n"
        );
        assert_eq!(parse(&text), Some(crates));
        assert_eq!(parse("world-census v1\n"), None);
    }
}
