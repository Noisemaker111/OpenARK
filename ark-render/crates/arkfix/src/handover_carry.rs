//! Handover carry-over for world content the game never saves, and what the handover's save
//! leaves out. Supply crates (and their beams) carry `AActor::bPreventSaving`, so
//! `UWorld::SaveToFile` skips them and a handover's new server had none of the old server's crates
//! and spawned its own somewhere else (wd1 census, Dec 14 2026: 45 crates -> 14 kept in place, 31
//! lost, 9 new).
//!
//! Old server, around the handover's save (`save.rs`): [`before_save`] clears the flag on every
//! carried actor so the save writes it (with its inventory), sets it on exactly the actors the
//! standby already has from warm.ark (the panel's `handover-warm-actors.txt`, from its warm-up
//! split) and lists where each of those stands now with its status values, lists each crate's
//! spawn volume and drop, and the warm.ark actors it saved whole instead (something the save
//! writes points at them: a buff, a rider, an item; or a player knocked them out) or that are gone,
//! all in `handover-carry.txt`; [`after_save`] puts every flag back. An arkfix that held back only
//! its own guess at warm.ark lost shiny wild dinos (their buff pulled them out of warm.ark, the
//! guess left them out of the save) and put every wild creature back where it was ~80 s earlier
//! (wd1, Dec 14 2026).
//!
//! New server, around the delta load (`handover.rs`): [`before_delta_load`] destroys the standby's
//! own carried-class actors (a crate's `Destroyed` takes it out of its volume) and its copies of
//! warm.ark actors saved whole or gone, and moves every other warm.ark actor to where it stands on
//! the old server with its status values;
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
use ark_contracts::paths::{HANDOVER_CENSUS_OLD, HANDOVER_WARM_ACTORS, HANDOVER_WARM_STATE, resolve_state_dir};
use ark_server_abi::reflect_call::{ReflectValue, call_ufunc, get_prop_by_path};
use ark_server_abi::ue::{FRotator, FVector, WeakPtr, is_pending_kill, is_valid_uobj, tarray_push_obj, weak_get, weak_of};
use ark_server_abi::{reflect, world};
use game_toolkit::ptr::GamePtr;
use std::collections::{HashMap, HashSet};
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
/// Unsaved actors the handover carries, by base class: supply crates, wild bee hives and their
/// queens (h106 census, Dec 14 2026: 42 -> 0 right after the delta load, the standby later made
/// 10-26 of its own elsewhere), and low-quality dropped items (10 -> 0).
const CARRIED: &[&str] = &[SUPPLY_CRATE, "BeeHive_C", "Bee_Queen_Character_BP_C", "DroppedItemGenericLowQuality_C"];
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

/// One actor the standby already has from warm.ark, as it is on the old server now: where it stands
/// (root world location and rotation), a creature's current status values, and whether a burrowing
/// creature (`Purlovia`: `isBuried`) is buried.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub name: String,
    pub at: [f32; 3],
    pub rot: [f32; 3],
    pub status: Option<[f32; STATUS_VALUES]>,
    pub buried: Option<bool>,
}

/// `UPrimalCharacterStatusComponent::CurrentStatusValues`: health, stamina, torpor, oxygen, food,
/// water, temperature, weight, melee, speed, fortitude, crafting.
pub const STATUS_VALUES: usize = 12;

/// Everything one handover carries besides its save.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Carry {
    /// Unsaved carried-class actors the save wrote.
    pub actors: usize,
    /// The old server held back exactly warm.ark's actors (the panel's list), so the save is the
    /// whole delta and `placed`, `replaced` and `gone` are complete.
    pub warm: bool,
    pub crates: Vec<CarriedCrate>,
    /// Non-crate carried actors whose `bPreventSaving` was cleared for the handover save and must
    /// be restored to `true` after the delta load (e.g. `DroppedItemGenericLowQuality_C`).
    pub restore_unsaved: Vec<String>,
    /// Wild creatures saved into `delta.ark` (not in `warm.ark`) with `bUseWildRandomScale` (e.g.
    /// newly spawned Coelacanths): stock `UWorld::LoadFromFile` clamps their health to unscaled
    /// max health, so `after_delta_load` restores their exact `CurrentStatusValues`.
    pub delta_status: Vec<(String, [f32; STATUS_VALUES])>,
    /// Warm.ark actors that had `Buff_Bloodrage_C` on the old server (usually empty; Carcharos
    /// spawn a transient `Buff_Bloodrage_C` on warm.ark `BeginPlay` that expires after ~30 s).
    pub bloodrage: Vec<String>,
    pub placed: Vec<Placed>,
    /// In warm.ark, but the save has them whole (something now points at them, or a player changed
    /// more than where they stand): the standby's copy goes before the delta load.
    pub replaced: Vec<String>,
    /// In warm.ark, no longer on the old server (killed, despawned): the standby's copy goes too.
    pub gone: Vec<String>,
}

/// An object name as UE keeps it: `Raptor_C_12` is base `Raptor_C`, number 13; a name without a
/// `_N` tail (or with a leading zero in it) has number 0.
pub fn split_name(s: &str) -> (&str, i32) {
    if let Some((base, tail)) = s.rsplit_once('_')
        && !base.is_empty()
        && !tail.is_empty()
        && tail.bytes().all(|b| b.is_ascii_digit())
        && (tail == "0" || !tail.starts_with('0'))
        && let Ok(n) = tail.parse::<i32>()
        && n < i32::MAX
    {
        return (base, n + 1);
    }
    (s, 0)
}

/// Object names matched against live actors by FName (name index + number), so a scan of ~53k
/// actors builds no strings: each name index is resolved to a base once. Building every actor's
/// name string cost ~0.5 s per handover side on a loaded box (h106, Dec 14 2026).
pub struct NameSet {
    bases: Vec<String>,
    base_id: HashMap<String, usize>,
    /// Per base: name number -> where the name was in the list.
    nums: Vec<HashMap<i32, usize>>,
    by_idx: HashMap<i32, Option<usize>>,
    len: usize,
}

impl NameSet {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut s = NameSet { bases: Vec::new(), base_id: HashMap::new(), nums: Vec::new(), by_idx: HashMap::new(), len: 0 };
        for (i, n) in names.into_iter().enumerate() {
            let (base, num) = split_name(n);
            let id = match s.base_id.get(base) {
                Some(&id) => id,
                None => {
                    s.bases.push(base.to_string());
                    s.nums.push(Default::default());
                    s.base_id.insert(base.to_string(), s.bases.len() - 1);
                    s.bases.len() - 1
                }
            };
            if s.nums[id].insert(num, i).is_none() {
                s.len += 1;
            }
        }
        s
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// The key of `name` when it is in the set.
    pub fn key_of(&self, name: &str) -> Option<(usize, i32)> {
        let (base, num) = split_name(name);
        let id = *self.base_id.get(base)?;
        self.nums[id].contains_key(&num).then_some((id, num))
    }

    /// Where the name of `key` was in the list the set was made from.
    pub fn index_of(&self, key: (usize, i32)) -> Option<usize> {
        self.nums[key.0].get(&key.1).copied()
    }

    /// The key of live actor `obj`'s name when it is in the set.
    pub fn find(&mut self, obj: usize) -> Option<(usize, i32)> {
        let (idx, num) = reflect::obj_fname(obj)?;
        let base_id = &self.base_id;
        let id = (*self.by_idx.entry(idx).or_insert_with(|| reflect::name(idx).and_then(|s| base_id.get(&s).copied())))?;
        self.nums[id].contains_key(&num).then_some((id, num))
    }

    pub fn remove(&mut self, key: (usize, i32)) -> bool {
        let gone = self.nums[key.0].remove(&key.1).is_some();
        self.len -= usize::from(gone);
        gone
    }

    pub fn name_of(&self, key: (usize, i32)) -> String {
        let base = &self.bases[key.0];
        if key.1 > 0 { format!("{base}_{}", key.1 - 1) } else { base.clone() }
    }

    /// Every name still in the set, sorted.
    pub fn remaining(&self) -> Vec<String> {
        let mut out: Vec<String> = self.nums.iter().enumerate().flat_map(|(id, ns)| ns.keys().map(move |&n| (id, n))).map(|k| self.name_of(k)).collect();
        out.sort();
        out
    }
}

fn floats<const N: usize>(s: &str) -> Option<[f32; N]> {
    let v: Vec<f32> = s.split(',').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}

fn join(v: &[f32], decimals: usize) -> String {
    v.iter().map(|x| format!("{x:.decimals$}")).collect::<Vec<_>>().join(",")
}

/// `handover-carry.txt`: `carry v4 actors=N warm=0|1`, then per crate
/// `K<TAB>name<TAB>class<TAB>volume<TAB>x<TAB>y<TAB>z<TAB>drop` (`drop`: `-` when it has landed,
/// else `x,y,z,position` of its landing spot and drop matinee), per non-crate unsaved carried actor
/// `U<TAB>name`, per held-back actor
/// `W<TAB>name<TAB>x,y,z<TAB>pitch,yaw,roll<TAB>status[<TAB>buried]` (`status`: 12 values or `-`,
/// `buried`: `0` / `1` when the actor has `isBuried`), and
/// `R<TAB>name` / `G<TAB>name` per replaced / gone warm.ark actor.
pub fn format(c: &Carry) -> String {
    let mut out = String::with_capacity(64 + 96 * c.placed.len() + 48 * c.restore_unsaved.len());
    out.push_str(&format!("carry v4 actors={} warm={}\n", c.actors, u8::from(c.warm)));
    for k in &c.crates {
        let drop = k.drop.map_or("-".to_string(), |d| format!("{:.0},{:.0},{:.0},{:.4}", d.landing[0], d.landing[1], d.landing[2], d.at));
        out.push_str(&format!("K\t{}\t{}\t{}\t{:.0}\t{:.0}\t{:.0}\t{drop}\n", k.name, k.class, k.volume, k.at[0], k.at[1], k.at[2]));
    }
    for n in &c.restore_unsaved {
        out.push_str(&format!("U\t{n}\n"));
    }
    for (n, s) in &c.delta_status {
        out.push_str(&format!("D\t{n}\t{}\n", join(s, 3)));
    }
    for n in &c.bloodrage {
        out.push_str(&format!("B\t{n}\n"));
    }
    for p in &c.placed {
        let status = p.status.map_or("-".to_string(), |s| join(&s, 3));
        match p.buried {
            Some(b) => out.push_str(&format!("W\t{}\t{}\t{}\t{status}\t{}\n", p.name, join(&p.at, 2), join(&p.rot, 3), u8::from(b))),
            None => out.push_str(&format!("W\t{}\t{}\t{}\t{status}\n", p.name, join(&p.at, 2), join(&p.rot, 3))),
        }
    }
    for n in &c.replaced {
        out.push_str(&format!("R\t{n}\n"));
    }
    for n in &c.gone {
        out.push_str(&format!("G\t{n}\n"));
    }
    out
}

pub fn parse(text: &str) -> Option<Carry> {
    let mut lines = text.lines();
    let head = lines.next()?.strip_prefix("carry v4 ")?;
    let kv = |k: &str| head.split(' ').find_map(|w| w.strip_prefix(k)?.strip_prefix('='));
    let mut c = Carry { actors: kv("actors")?.parse().ok()?, warm: kv("warm")? == "1", ..Carry::default() };
    let drop = |s: &str| floats::<4>(s).map(|v| Drop { landing: [v[0], v[1], v[2]], at: v[3] });
    for l in lines {
        let f: Vec<&str> = l.split('\t').collect();
        match (f[0], f.len()) {
            ("K", 8) => {
                let at = [f[4].parse().ok(), f[5].parse().ok(), f[6].parse().ok()];
                let (Some(x), Some(y), Some(z)) = (at[0], at[1], at[2]) else { continue };
                let d = if f[7] == "-" { None } else { drop(f[7]) };
                if f[7] != "-" && d.is_none() {
                    continue;
                }
                c.crates.push(CarriedCrate { name: f[1].into(), class: f[2].into(), volume: f[3].into(), at: [x, y, z], drop: d });
            }
            ("U", 2) => c.restore_unsaved.push(f[1].into()),
            ("D", 3) => {
                if let Some(s) = floats(f[2]) {
                    c.delta_status.push((f[1].into(), s));
                }
            }
            ("B", 2) => c.bloodrage.push(f[1].into()),
            ("W", 5 | 6) => {
                let (Some(at), Some(rot)) = (floats(f[2]), floats(f[3])) else { continue };
                let status = if f[4] == "-" { None } else { floats(f[4]) };
                let buried = f.get(5).and_then(|&v| match v {
                    "0" => Some(false),
                    "1" => Some(true),
                    _ => None,
                });
                c.placed.push(Placed { name: f[1].into(), at, rot, status, buried });
            }
            ("R", 2) => c.replaced.push(f[1].into()),
            ("G", 2) => c.gone.push(f[1].into()),
            _ => {}
        }
    }
    Some(c)
}

fn carried(actor: usize) -> bool {
    CARRIED.iter().any(|c| reflect::is_a(actor, c))
}

pub(crate) fn unsaved(actor: usize) -> bool {
    reflect::get_bool(actor, PREVENT_SAVING) == Some(true)
}

/// Wild creature corpses (`APrimalCharacter::AllowSaving`: `IsDead() && TargetingTeam <= 50000`)
/// are never written by `UWorld::SaveToFile`; tames and players (`TargetingTeam > 50000`) are.
pub(crate) fn is_unsaved_wild_corpse(actor: usize) -> bool {
    reflect::get_bool(actor, "bIsDead") == Some(true)
        && reflect::get::<i32>(actor, "TargetingTeam").unwrap_or(0) <= 50_000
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

/// Reads or updates `UInterpTrackInstMove::ResetLocation` on every move track bound by `matinee`.
/// `AMatineeActor` evaluates `ResetLocation + curve(InterpPosition)` on every tick and `SetPosition`.
fn matinee_move_tracks(matinee: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let Some(gi_off) = reflect::offset(matinee, "GroupInst") else { return out };
    let Some(mp) = GamePtr::<u8>::new(matinee) else { return out };
    let (Some(gi_data), Some(gi_num)) = (mp.read_at::<usize>(gi_off), mp.read_at::<i32>(gi_off + 8)) else { return out };
    let Some(gi_arr) = GamePtr::<u8>::new(gi_data) else { return out };
    for i in 0..gi_num.clamp(0, 64) as usize {
        let Some(gi) = gi_arr.read_at::<usize>(i * 8).filter(|&p| unsafe { is_valid_uobj(p) }) else { continue };
        let Some(ti_off) = reflect::offset(gi, "TrackInst") else { continue };
        let Some(gip) = GamePtr::<u8>::new(gi) else { continue };
        let (Some(ti_data), Some(ti_num)) = (gip.read_at::<usize>(ti_off), gip.read_at::<i32>(ti_off + 8)) else { continue };
        let Some(ti_arr) = GamePtr::<u8>::new(ti_data) else { continue };
        for j in 0..ti_num.clamp(0, 64) as usize {
            if let Some(ti) = ti_arr.read_at::<usize>(j * 8).filter(|&p| unsafe { is_valid_uobj(p) })
                && reflect::is_a(ti, "InterpTrackInstMove")
            {
                out.push(ti);
            }
        }
    }
    out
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
/// actors it cleared the flag on, and warm.ark actors it set the flag on. `whole`: it held back
/// exactly warm.ark's actors, so the save is the delta as it is (`delta=whole` in the receipt).
pub struct Cleared {
    carried: Vec<usize>,
    held_back: Vec<usize>,
    pub whole: bool,
}

/// A panel list older than this is from a warm-up that never reached its save.
const MAX_WARM_LIST_AGE: Duration = Duration::from_secs(20 * 60);

/// The actors in this handover's warm.ark (`handover-warm-actors.txt`, panel), in list order.
/// `take`: the old server reads it once and removes it. `None`: no list, so nothing is held back
/// and the panel splits the save itself.
fn read_warm_list(take: bool) -> Option<NameSet> {
    let p = resolve_state_dir()?.join(HANDOVER_WARM_ACTORS);
    let age = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?.elapsed().unwrap_or_default();
    let text = std::fs::read_to_string(&p).ok();
    if take {
        let _ = std::fs::remove_file(&p);
    }
    if age > MAX_WARM_LIST_AGE {
        eprintln!("arkfix: handover carry: {} is {} s old, ignored", p.display(), age.as_secs());
        return None;
    }
    parse_warm_list(&text?).map(|w| NameSet::new(w.iter().map(String::as_str)))
}

pub fn parse_warm_list(text: &str) -> Option<Vec<String>> {
    let mut lines = text.lines();
    (lines.next()? == "warm-actors v1").then(|| lines.filter(|l| !l.is_empty()).map(str::to_string).collect())
}

const WARM_STATE_MAGIC: &[u8; 4] = b"WS2\n";
/// Location, rotation, status values and buried state (`isBuried`: 0.0 / 1.0 / NaN) per actor.
const SNAP_FLOATS: usize = 6 + STATUS_VALUES + 1;

/// One warm.ark actor's place, status and buried state as `[x, y, z, pitch, yaw, roll, status..., buried]`.
fn snapshot_of(p: &Placed) -> [f32; SNAP_FLOATS] {
    let mut s = [f32::NAN; SNAP_FLOATS];
    s[..3].copy_from_slice(&p.at);
    s[3..6].copy_from_slice(&p.rot);
    if let Some(v) = p.status {
        s[6..6 + STATUS_VALUES].copy_from_slice(&v);
    }
    if let Some(b) = p.buried {
        s[6 + STATUS_VALUES] = if b { 1.0 } else { 0.0 };
    }
    s
}

/// `WS1\n`, the count (u32 LE), then per warm-list entry a found byte and [`SNAP_FLOATS`] f32 LE.
pub fn format_warm_state(snaps: &[Option<[f32; SNAP_FLOATS]>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + snaps.len() * (1 + 4 * SNAP_FLOATS));
    out.extend_from_slice(WARM_STATE_MAGIC);
    out.extend_from_slice(&(snaps.len() as u32).to_le_bytes());
    for s in snaps {
        out.push(u8::from(s.is_some()));
        for f in s.unwrap_or([0.0; SNAP_FLOATS]) {
            out.extend_from_slice(&f.to_le_bytes());
        }
    }
    out
}

pub fn parse_warm_state(b: &[u8]) -> Option<Vec<Option<[f32; SNAP_FLOATS]>>> {
    let n = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize;
    if b.get(..4)? != WARM_STATE_MAGIC || b.len() != 8 + n * (1 + 4 * SNAP_FLOATS) {
        return None;
    }
    Some(
        b[8..]
            .chunks_exact(1 + 4 * SNAP_FLOATS)
            .map(|r| (r[0] == 1).then(|| std::array::from_fn(|i| f32::from_le_bytes(r[1 + 4 * i..5 + 4 * i].try_into().unwrap_or_default()))))
            .collect(),
    )
}

/// Whether two snapshots are the same place and status (NaN status equals NaN).
fn same_snapshot(a: &[f32; SNAP_FLOATS], b: &[f32; SNAP_FLOATS]) -> bool {
    let far = (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt() > SAME_PLACE_CM;
    let turned = (3..6).any(|i| angle_diff(a[i], b[i]) > SAME_ROT_DEG);
    let status = (6..SNAP_FLOATS).any(|i| !(a[i].is_nan() && b[i].is_nan()) && !((a[i] - b[i]).abs() <= 1e-3));
    !far && !turned && !status
}

/// Standby, parked at its gate before it says `ready` (no player waits on it): every warm.ark
/// actor as it loaded, for the old server to compare its own against at the handover save. A wild
/// creature changes while it sits in stasis (h106, Dec 14 2026: 5 Kairuku hit in stasis stayed
/// in stasis; Pteros healed ~700 in stasis), so nothing short of comparing says what changed.
pub fn standby_snapshot(world: usize) {
    let Some(dir) = resolve_state_dir() else { return };
    let Some(mut warm) = read_warm_list(false) else { return };
    let t0 = Instant::now();
    let mut snaps: Vec<Option<[f32; SNAP_FLOATS]>> = vec![None; warm.len()];
    world::for_each_actor(world, |a| {
        if let Some(i) = warm.find(a).and_then(|k| warm.index_of(k))
            && let Some(s) = snaps.get_mut(i)
        {
            *s = Some(snapshot_of(&placed_now(a, String::new())));
        }
    });
    let found = snaps.iter().filter(|s| s.is_some()).count();
    match std::fs::write(dir.join(format!("{HANDOVER_WARM_STATE}.tmp")), format_warm_state(&snaps)).and_then(|()| std::fs::rename(dir.join(format!("{HANDOVER_WARM_STATE}.tmp")), dir.join(HANDOVER_WARM_STATE))) {
        Ok(()) => eprintln!("arkfix: handover carry: standby snapshot of {found} of {} warm.ark actors in {:.1} ms", snaps.len(), t0.elapsed().as_secs_f64() * 1e3),
        Err(e) => eprintln!("arkfix: handover carry: standby snapshot not written: {e}"),
    }
}

/// The standby's snapshot, when it is this warm-up's (as many entries as the warm list).
fn take_warm_state(n: usize) -> Option<Vec<Option<[f32; SNAP_FLOATS]>>> {
    let p = resolve_state_dir()?.join(HANDOVER_WARM_STATE);
    let b = std::fs::read(&p).ok();
    let _ = std::fs::remove_file(&p);
    parse_warm_state(&b?).filter(|s| s.len() == n)
}

fn root_of(a: usize) -> Option<usize> {
    reflect::get::<usize>(a, "RootComponent").filter(|&r| unsafe { is_valid_uobj(r) })
}

fn status_component(a: usize) -> Option<usize> {
    reflect::get::<usize>(a, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) })
}

pub(crate) fn status_values(a: usize) -> Option<[f32; STATUS_VALUES]> {
    reflect::get::<[f32; STATUS_VALUES]>(status_component(a)?, "CurrentStatusValues")
}

/// Number of elements in the `TArray` field `field` of `obj` (0 when it has none).
fn array_len(obj: usize, field: &'static str) -> i32 {
    let Some(off) = reflect::offset(obj, field) else { return 0 };
    GamePtr::<u8>::new(obj).and_then(|p| p.read_at::<i32>(off + 8)).unwrap_or(0)
}

// DEAD-END: skipping warm.ark actors in stasis since the warm-up save (bStasised, LastEnterStasisTime)
// missed changes: 5 Kairuku damaged in stasis stayed in stasis (health 169 old, 209 new), Pteros healed
// ~700 in stasis (h106 r4, Dec 14 2026). The standby's own snapshot (standby_snapshot) replaced it.

/// Why a warm.ark actor cannot stay the standby's copy plus where it stands: something the save
/// writes now points at it (a saved buff, a rider, an item in its inventory), or a player changed
/// more than its place and status (knocked out, taming). `None`: it can. Torpor alone is a status
/// value the carry restores (124 wild dinos on h106 had some, Dec 14 2026).
fn needs_whole(a: usize, saved_buff_hosts: &HashSet<usize>) -> Option<&'static str> {
    if root_of(a).and_then(|r| reflect::get::<usize>(r, "AttachParent")).is_some_and(|p| p != 0) {
        return Some("attached");
    }
    if saved_buff_hosts.contains(&a) {
        return Some("buffs");
    }
    if read_weak(a, "CarriedCharacter") != 0 {
        return Some("carrying");
    }
    if reflect::get::<usize>(a, "MyInventoryComponent").filter(|&i| unsafe { is_valid_uobj(i) }).is_some_and(|i| array_len(i, "InventoryItems") > 0) {
        return Some("inventory");
    }
    if reflect::get_bool(a, "bIsSleeping") == Some(true) {
        return Some("knocked out");
    }
    if reflect::get::<f32>(a, "CurrentTameAffinity").is_some_and(|t| t > 0.0) {
        return Some("taming");
    }
    None
}

/// Where an actor stands now: root world location and rotation, a creature's status values, and
/// `isBuried` on burrowing creatures (Purlovia rolls `chanceToBuryOnUnstasis = 0.65` on boot).
fn placed_now(a: usize, name: String) -> Placed {
    let rot = root_of(a).and_then(|r| reflect::get::<[f32; 3]>(r, "RelativeRotation")).unwrap_or_default();
    let buried = reflect::get_bool(a, "isBuried");
    Placed { name, at: world_location(a), rot, status: status_values(a), buried }
}

/// Old server, game thread, right before the handover's `SaveWorld`.
pub fn before_save() -> Cleared {
    let world = world::game_world();
    let mut cleared = Vec::new();
    let mut held_back = Vec::new();
    let mut found = Vec::new();
    let mut seen = 0usize;
    if world == 0 {
        return Cleared { carried: cleared, held_back, whole: false };
    }
    // The census sees the world exactly as the save does (same game-thread call).
    crate::world_census::at_handover(world, HANDOVER_CENSUS_OLD, false);
    let t0 = Instant::now();
    let faults0 = ark_server_abi::faults::thread_faults();
    let mut warm = read_warm_list(true);
    let warm_total = warm.as_ref().map_or(0, |w| w.len());
    let standby = take_warm_state(warm_total);
    let t_list = t0.elapsed().as_secs_f64() * 1e3;
    // Actors referenced by a saved buff (`!bPreventSaving`, e.g. Shiny wild buffs): `APrimalCharacter::Buffs`
    // is not a UProperty, so discover them from live `APrimalBuff::Instigator` instead.
    // Also note any creature that genuinely carries `Buff_Bloodrage_C` on the old server.
    let mut saved_buff_hosts: HashSet<usize> = HashSet::new();
    let mut bloodrage_hosts: HashSet<usize> = HashSet::new();
    if warm.is_some() {
        world::for_each_actor(world, |a| {
            if reflect::is_a(a, "PrimalBuff")
                && let Some(host) = reflect::get::<usize>(a, "Instigator")
                && host != 0
            {
                if !unsaved(a) {
                    saved_buff_hosts.insert(host);
                } else if reflect::is_a(a, "Buff_Bloodrage_C") {
                    bloodrage_hosts.insert(host);
                }
            }
        });
    }
    let mut carry = Carry { warm: warm.is_some(), ..Carry::default() };
    let mut why: HashMap<&'static str, usize> = HashMap::new();
    let mut same = 0usize;
    world::for_each_actor(world, |a| {
        if !carried(a) {
            let Some(w) = warm.as_mut() else { return };
            let Some(key) = w.find(a) else {
                // Newly spawned scaled wild creature (e.g. Coelacanth): goes into delta.ark,
                // where stock LoadFromFile clamps health to unscaled max health. Skip wild corpses
                // that APrimalCharacter::AllowSaving refuses to write.
                if !is_unsaved_wild_corpse(a)
                    && reflect::get_bool(a, "bUseWildRandomScale") == Some(true)
                    && let Some(sv) = status_values(a)
                {
                    carry.delta_status.push((reflect::obj_name(a), sv));
                }
                return;
            };
            // A warm.ark wild creature that died during warm-up is now an unsaved corpse: leave it
            // in `warm` so `carry.gone` retires the standby's living copy instead of resurrecting it.
            if is_unsaved_wild_corpse(a) {
                return;
            }
            let at = w.index_of(key);
            w.remove(key);
            let name = || w.name_of(key);
            if bloodrage_hosts.contains(&a) {
                carry.bloodrage.push(name());
            }
            if let Some(reason) = needs_whole(a, &saved_buff_hosts) {
                *why.entry(reason).or_default() += 1;
                carry.replaced.push(name());
                return;
            }
            // after_save clears only the flags set here.
            let already = unsaved(a);
            if !already && !reflect::set_bool(a, PREVENT_SAVING, true) {
                carry.replaced.push(name());
                return;
            }
            if !already {
                held_back.push(a);
            }
            let now = placed_now(a, String::new());
            // The standby has it exactly so: nothing to carry.
            if let Some(Some(s)) = at.and_then(|i| standby.as_ref()?.get(i))
                && same_snapshot(s, &snapshot_of(&now))
            {
                same += 1;
            } else {
                carry.placed.push(Placed { name: name(), ..now });
            }
            return;
        }
        seen += 1;
        let is_crate = reflect::is_a(a, SUPPLY_CRATE);
        if unsaved(a) && reflect::set_bool(a, PREVENT_SAVING, false) {
            cleared.push(a);
            if !is_crate {
                carry.restore_unsaved.push(reflect::obj_name(a));
            }
        }
        // Every crate, saved or not: the new server links each one back to its volume.
        if is_crate {
            found.push(a);
        }
    });
    let t_scan = t0.elapsed().as_secs_f64() * 1e3;
    carry.gone = warm.map(|w| w.remaining()).unwrap_or_default();
    carry.actors = cleared.len();
    carry.crates = found
        .iter()
        .map(|&a| {
            let vol = read_weak(a, CRATE_LINK);
            // A drop at its end has landed (its crate only waits for the matinee to let go).
            // `UInterpTrackInstMove::ResetLocation` is the exact ground anchor `AMatineeActor`
            // evaluates relative to (`ResetLocation + curve(InterpPosition)`); `InitialLoc` is
            // the blueprint copy.
            let drop = drop_matinee(a)
                .map(|m| (m, reflect::get::<f32>(m, "InterpPosition").unwrap_or(0.0)))
                .filter(|&(m, at)| !matches!(get_prop_by_path(m, "MatineeData.InterpLength"), Ok(ReflectValue::Float(len)) if f64::from(at) >= len - 0.01))
                .map(|(m, at)| {
                    let track_reset = matinee_move_tracks(m)
                        .into_iter()
                        .find_map(|ti| reflect::get::<[f32; 3]>(ti, "ResetLocation"))
                        .filter(|l| l.iter().any(|&v| v.abs() > 1e-2));
                    let landing = track_reset
                        .or_else(|| reflect::get::<[f32; 3]>(a, "InitialLoc").filter(|l| l.iter().any(|&v| v.abs() > 1e-2)))
                        .unwrap_or_else(|| world_location(a));
                    Drop { landing, at }
                });
            CarriedCrate {
                name: reflect::obj_name(a),
                class: reflect::class_name(a),
                volume: if vol == 0 { String::new() } else { reflect::obj_name(vol) },
                at: world_location(a),
                drop,
            }
        })
        .collect();
    let text = format(&carry);
    let mut whys: Vec<String> = why.iter().map(|(k, n)| format!("{k} {n}")).collect();
    whys.sort();
    match carry_path().map(|p| atomic_write(&p, &text)) {
        Some(Ok(())) => eprintln!(
            "arkfix: handover carry: {} of {seen} carried-class actors were unsaved and go into the save; {} supply crates listed ({} dropping); warm.ark {} (standby snapshot {}): {same} as the standby has them, {} held back with their place, {} saved whole ({}), {} gone; {:.1} ms (list {t_list:.1}, scan {t_scan:.1}), {} KB, {}",
            cleared.len(),
            carry.crates.len(),
            carry.crates.iter().filter(|k| k.drop.is_some()).count(),
            if carry.warm { format!("{warm_total} actors") } else { "list missing, nothing held back".into() },
            if standby.is_some() { "read" } else { "missing, all placed" },
            carry.placed.len(),
            carry.replaced.len(),
            whys.join(", "),
            carry.gone.len(),
            t0.elapsed().as_secs_f64() * 1e3,
            text.len() / 1024,
            ark_server_abi::faults::faults_since(faults0)
        ),
        Some(Err(e)) => eprintln!("arkfix: handover carry: {CARRY_TXT} not written: {e}"),
        None => eprintln!("arkfix: handover carry: no state dir, {CARRY_TXT} not written"),
    }
    Cleared { carried: cleared, held_back, whole: carry.warm }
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
fn read_carry(delta: &str) -> Option<Carry> {
    let p = carry_path()?;
    let carry_at = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
    let delta_at = std::fs::metadata(delta).and_then(|m| m.modified()).unwrap_or(SystemTime::now());
    if delta_at.duration_since(carry_at).unwrap_or_default() > MAX_CARRY_AGE {
        eprintln!("arkfix: handover carry: {} is older than the delta, ignored", p.display());
        return None;
    }
    parse(&std::fs::read_to_string(&p).ok()?)
}

/// Takes an actor out of the world and frees its name first: the delta may bring in an actor of
/// that name, and a destroyed actor keeps its name until the next garbage collection.
fn retire(world: usize, a: usize, n: usize) -> bool {
    world::rename_object(a, &format!("HandoverRetired_{n}")) && world::destroy_actor(world, a)
}

/// Max distance (cm) and rotation (degrees) between a warm.ark actor and the old server's before it
/// is moved: below this it already stands where it stood.
const SAME_PLACE_CM: f32 = 1.0;
const SAME_ROT_DEG: f32 = 0.1;

fn angle_diff(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// New server, before the delta load: the standby's own crates and the like go, since the old
/// server's come in with the delta; so do warm.ark actors the old server saved whole or no longer
/// has; and every other warm.ark actor goes where it stands on the old server, with its status.
/// Nothing happens without this handover's carry file (an old server without the carry keeps what
/// it had before: the standby's own).
pub fn before_delta_load(world: usize, delta: &str) -> bool {
    let Some(carry) = read_carry(delta) else { return false };
    let t0 = Instant::now();
    let mut own = Vec::new();
    let mut wanted = NameSet::new(carry.placed.iter().map(|p| p.name.as_str()).chain(carry.replaced.iter().chain(&carry.gone).map(String::as_str)));
    let mut by_key: HashMap<(usize, i32), usize> = HashMap::new();
    let mut buffs_by_host: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut bloodrage_keep = NameSet::new(carry.bloodrage.iter().map(String::as_str));
    let mut extra_bloodrage = Vec::new();
    world::for_each_actor(world, |a| {
        if carried(a) && unsaved(a) {
            own.push(a);
        } else {
            if reflect::is_a(a, "PrimalBuff")
                && let Some(host) = reflect::get::<usize>(a, "Instigator")
                && host != 0
            {
                if reflect::is_a(a, "Buff_Bloodrage_C") && bloodrage_keep.find(host).is_none() {
                    extra_bloodrage.push(a);
                } else {
                    buffs_by_host.entry(host).or_default().push(a);
                }
            }
            if wanted.len() > 0
                && let Some(k) = wanted.find(a)
            {
                by_key.insert(k, a);
            }
        }
    });
    let actor_of = |n: &str| wanted.key_of(n).and_then(|k| by_key.get(&k).copied());
    let t_scan = t0.elapsed().as_secs_f64() * 1e3;
    let mut retired = 0usize;
    let destroyed = own.iter().filter(|&&a| retire(world, a, next_retired(&mut retired))).count();
    let (mut out, mut missing_out, mut retired_buffs) = (0usize, 0usize, 0usize);
    for b in extra_bloodrage {
        if unsafe { is_valid_uobj(b) } {
            world::deactivate_primal_buff(b);
            retired_buffs += usize::from(retire(world, b, next_retired(&mut retired)));
        }
    }
    for n in carry.replaced.iter().chain(&carry.gone) {
        match actor_of(n) {
            Some(a) => {
                if let Some(bs) = buffs_by_host.remove(&a) {
                    for b in bs {
                        if unsafe { is_valid_uobj(b) } {
                            world::deactivate_primal_buff(b);
                            retired_buffs += usize::from(retire(world, b, next_retired(&mut retired)));
                        }
                    }
                }
                if retire(world, a, next_retired(&mut retired)) {
                    out += 1;
                } else {
                    missing_out += 1;
                }
            }
            None => missing_out += 1,
        }
    }
    let (mut moved, mut restored, mut buried_on, mut buried_off, mut missing) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for p in &carry.placed {
        let Some(a) = actor_of(&p.name) else {
            missing += 1;
            continue;
        };
        let now = placed_now(a, String::new());
        let far = (0..3).map(|i| (now.at[i] - p.at[i]).powi(2)).sum::<f32>().sqrt() > SAME_PLACE_CM;
        let turned = (0..3).any(|i| angle_diff(now.rot[i], p.rot[i]) > SAME_ROT_DEG);
        if far || turned {
            let (l, r) = (FVector { x: p.at[0], y: p.at[1], z: p.at[2] }, FRotator { pitch: p.rot[0], yaw: p.rot[1], roll: p.rot[2] });
            moved += usize::from(world::teleport_actor(a, l, r, true));
        }
        if let (Some(want), Some(have), Some(sc)) = (p.status, now.status, status_component(a))
            && want.iter().zip(&have).any(|(w, h)| (w - h).abs() > 1e-3)
        {
            restored += usize::from(reflect::set::<[f32; STATUS_VALUES]>(sc, "CurrentStatusValues", want));
        }
        if let Some(want_buried) = p.buried
            && now.buried != Some(want_buried)
        {
            if want_buried {
                let was_stasised = reflect::get_bool(a, "bStasised") == Some(true);
                if was_stasised {
                    reflect::set_bool(a, "bStasised", false);
                }
                let _ = call_ufunc(a, "Bury", &[], &[ReflectValue::Bool(false)]);
                if reflect::get_bool(a, "isBuried") != Some(true) {
                    let _ = call_ufunc(a, "FastBury", &[], &[]);
                }
                if reflect::get_bool(a, "isBuried") != Some(true) {
                    let _ = call_ufunc(a, "OnBuried", &[], &[]);
                }
                if was_stasised {
                    reflect::set_bool(a, "bStasised", true);
                }
                if reflect::get_bool(a, "isBuried") == Some(true) {
                    buried_on += 1;
                }
            } else {
                let _ = call_ufunc(a, "ComeOut_Normal", &[], &[ReflectValue::Bool(false)]);
                reflect::set_bool(a, "isBuried", false);
                if let Some(bs) = buffs_by_host.remove(&a) {
                    for b in bs {
                        if unsafe { is_valid_uobj(b) } && reflect::is_a(b, "Buff_PurloviaBury_C") {
                            world::deactivate_primal_buff(b);
                            retired_buffs += usize::from(retire(world, b, next_retired(&mut retired)));
                        }
                    }
                }
                buried_off += 1;
            }
        }
    }
    eprintln!(
        "arkfix: handover carry: destroyed {destroyed} of the standby's own {} carried-class actors; warm.ark actors: {out} taken out ({} saved whole, {} gone, {missing_out} not found, {retired_buffs} buffs retired), {moved} moved, {restored} status restored, {buried_on} buried, {buried_off} unburied of {} ({missing} not found); {:.1} ms (scan {t_scan:.1})",
        own.len(),
        carry.replaced.len(),
        carry.gone.len(),
        carry.placed.len(),
        t0.elapsed().as_secs_f64() * 1e3
    );
    true
}

fn next_retired(n: &mut usize) -> usize {
    *n += 1;
    *n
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
/// landed on the old server is marked landed; a crate still dropping is placed on its ground
/// landing spot (`InitialLoc`) so `BeginPlay` anchors the drop matinee there instead of mid-air.
pub fn after_delta_read(world: usize, delta: &str) {
    let Some(carry) = read_carry(delta) else { return };
    let want = carry.crates;
    let (crates, _) = crates_and_volumes(world);
    let mut unsaved_seen = NameSet::new(carry.restore_unsaved.iter().map(String::as_str));
    if unsaved_seen.len() > 0 {
        world::for_each_actor(world, |a| {
            if let Some(k) = unsaved_seen.find(a) {
                unsaved_seen.remove(k);
            }
        });
        let missing_read = unsaved_seen.remaining();
        if !missing_read.is_empty() {
            eprintln!("arkfix: handover carry: {} unsaved carried actor(s) missing right after LoadFromFile: {}", missing_read.len(), missing_read.join(", "));
        }
    }
    let mut watch = Vec::new();
    let mut anchored = 0usize;
    for k in &want {
        let Some(&c) = crates.get(&k.name) else { continue };
        if let Some(d) = k.drop {
            if let Some(root) = root_of(c) {
                reflect::set::<[f32; 3]>(root, "RelativeLocation", d.landing);
            }
            let yaw = world::actor_location_yaw(c).map_or(0.0, |(_, y)| y);
            let l = FVector { x: d.landing[0], y: d.landing[1], z: d.landing[2] };
            anchored += usize::from(world::teleport_actor(c, l, FRotator { pitch: 0.0, yaw, roll: 0.0 }, true));
        } else {
            reflect::set_bool(c, CRATE_LANDED, true);
            reflect::set::<usize>(c, CRATE_DROP_CLASS, 0);
        }
        watch.push((c, k.name.clone(), k.drop.map(|d| d.at)));
    }
    eprintln!("arkfix: handover carry: watching {} crates for a replayed drop ({anchored} anchored at InitialLoc before BeginPlay)", watch.len());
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

/// New server, after the delta load: each carried crate goes back to its volume and any dropping
/// crate's matinee is immediately jumped to its old progress (so it is already at its mid-air spot
/// before the handover census or first tick); non-crate unsaved carried actors get `bPreventSaving`
/// restored.
pub fn after_delta_load(world: usize, delta: &str) {
    let Some(carry) = read_carry(delta) else { return };
    let want = carry.crates;
    let (crates, volumes) = crates_and_volumes(world);
    let mut restored_unsaved = 0usize;
    let mut restored_delta_status = 0usize;
    if !carry.restore_unsaved.is_empty() || !carry.delta_status.is_empty() {
        let mut names = NameSet::new(carry.restore_unsaved.iter().map(String::as_str));
        let mut status_names = NameSet::new(carry.delta_status.iter().map(|(n, _)| n.as_str()));
        world::for_each_actor(world, |a| {
            if names.len() > 0
                && let Some(k) = names.find(a)
            {
                names.remove(k);
                restored_unsaved += usize::from(reflect::set_bool(a, PREVENT_SAVING, true));
            }
            if status_names.len() > 0
                && let Some(k) = status_names.find(a)
                && let Some(idx) = status_names.index_of(k)
            {
                status_names.remove(k);
                if let Some(sc) = status_component(a) {
                    restored_delta_status += usize::from(reflect::set::<[f32; STATUS_VALUES]>(sc, "CurrentStatusValues", carry.delta_status[idx].1));
                }
            }
        });
        let missing_unsaved = names.remaining();
        if !missing_unsaved.is_empty() {
            eprintln!("arkfix: handover carry: {} unsaved carried actor(s) missing after RouteActorInitialize: {}", missing_unsaved.len(), missing_unsaved.join(", "));
        }
    }
    let (mut linked, mut missing, mut no_volume, mut regen, mut jumped, mut shifted, mut landed_cleaned) = (0, 0, 0, 0, 0, 0, 0);
    let mut retired = 1_000_000usize;
    let mut jumped_ptrs: HashSet<usize> = HashSet::new();
    for k in &want {
        let Some(&c) = crates.get(&k.name) else {
            missing += 1;
            continue;
        };
        reflect::set_bool(c, PREVENT_SAVING, true);
        if let Some(d) = k.drop {
            if let Some(m) = drop_matinee(c)
                && call_ufunc(m, "SetPosition", &[], &[ReflectValue::Float(f64::from(d.at)), ReflectValue::Bool(true)]).is_ok()
            {
                let cur = world_location(c);
                let err = [k.at[0] - cur[0], k.at[1] - cur[1], k.at[2] - cur[2]];
                if err[0] * err[0] + err[1] * err[1] + err[2] * err[2] > 1.0 {
                    // AMatineeActor evaluates `UInterpTrackInstMove::ResetLocation + curve(at)` on
                    // every tick/SetPosition. Shift ResetLocation (and Note if unattached) by `err`
                    // so both current mid-air position and final ground landing match `old`.
                    let mut track_shifted = false;
                    for ti in matinee_move_tracks(m) {
                        if let Some(rl) = reflect::get::<[f32; 3]>(ti, "ResetLocation") {
                            let new_rl = [rl[0] + err[0], rl[1] + err[1], rl[2] + err[2]];
                            track_shifted |= reflect::set::<[f32; 3]>(ti, "ResetLocation", new_rl);
                        }
                    }
                    if let Some(note) = reflect::get::<usize>(c, "CallFunc_FinishSpawningActor_ReturnValue2").filter(|&n| unsafe { is_valid_uobj(n) }) {
                        let nl = world_location(note);
                        let yaw = world::actor_location_yaw(note).map_or(0.0, |(_, y)| y);
                        let _ = world::teleport_actor(note, FVector { x: nl[0] + err[0], y: nl[1] + err[1], z: nl[2] + err[2] }, FRotator { pitch: 0.0, yaw, roll: 0.0 }, true);
                    }
                    reflect::set::<[f32; 3]>(c, "InitialLoc", d.landing);
                    let _ = call_ufunc(m, "SetPosition", &[], &[ReflectValue::Float(f64::from(d.at)), ReflectValue::Bool(true)]);
                    let after = world_location(c);
                    let rem = ((k.at[0] - after[0]).powi(2) + (k.at[1] - after[1]).powi(2) + (k.at[2] - after[2]).powi(2)).sqrt();
                    if rem > 1.0 {
                        eprintln!("arkfix: handover carry: dropping {} still off by {rem:.1} cm (track_shifted={track_shifted}, want={:?}, got={:?}, landing={:?})", k.name, k.at, after, d.landing);
                    }
                    shifted += 1;
                }
                jumped += 1;
                jumped_ptrs.insert(c);
            }
        } else {
            // SupplyCrateBaseBP::ReceiveBeginPlay hardcodes spawning MatineeActor1_Blueprint_C +
            // Note_Blueprint_MatineeTest_C even when bFinishedSpawn=true and SpawnInMatinee=None.
            // Finish and retire them here so landed crates keep their exact spot and leave 0 extra matinees.
            let mat = drop_matinee(c)
                .or_else(|| reflect::get::<usize>(c, "CallFunc_FinishSpawningActor_ReturnValue").filter(|&m| unsafe { is_valid_uobj(m) }));
            let note = reflect::get::<usize>(c, "CallFunc_FinishSpawningActor_ReturnValue2").filter(|&n| unsafe { is_valid_uobj(n) });
            if let Some(m) = mat {
                if let Ok(ReflectValue::Float(len)) = get_prop_by_path(m, "MatineeData.InterpLength") {
                    let _ = call_ufunc(m, "SetPosition", &[], &[ReflectValue::Float(len), ReflectValue::Bool(true)]);
                }
                if unsafe { is_valid_uobj(m) } {
                    let _ = retire(world, m, next_retired(&mut retired));
                }
                landed_cleaned += 1;
            }
            if let Some(n) = note
                && unsafe { is_valid_uobj(n) }
            {
                let _ = retire(world, n, next_retired(&mut retired));
            }
            reflect::set::<usize>(c, "MatineeRef", 0);
            reflect::set_bool(c, CRATE_LANDED, true);
            let yaw = world::actor_location_yaw(c).map_or(0.0, |(_, y)| y);
            let _ = world::teleport_actor(c, FVector { x: k.at[0], y: k.at[1], z: k.at[2] }, FRotator { pitch: 0.0, yaw, roll: 0.0 }, true);
            jumped_ptrs.insert(c);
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
    if !jumped_ptrs.is_empty() {
        let mut g = DROPS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, watch)) = g.as_mut() {
            watch.retain(|(c, _, _)| !jumped_ptrs.contains(c));
            if watch.is_empty() {
                *g = None;
                DROPS_PENDING.store(false, Ordering::Release);
            }
        }
    }
    eprintln!(
        "arkfix: handover carry: {} crates carried, {linked} linked to their volume, {missing} missing after the load, {no_volume} without a volume, {regen} without generated items, {jumped} dropping positioned immediately ({shifted} shifted), {landed_cleaned} landed drops retired, {restored_unsaved}/{} unsaved flags restored, {restored_delta_status}/{} scaled status restored",
        want.len(),
        carry.restore_unsaved.len(),
        carry.delta_status.len()
    );
    if let Some(p) = carry_path() {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_list_needs_its_header() {
        let w = parse_warm_list("warm-actors v1\nRaptor_Character_BP_C_7\n\nNPCZoneManagerBlueprint_Land_C_3\n").unwrap();
        assert_eq!(w, ["Raptor_Character_BP_C_7", "NPCZoneManagerBlueprint_Land_C_3"]);
        assert_eq!(parse_warm_list("Raptor_Character_BP_C_7\n"), None);
        let s = NameSet::new(w.iter().map(String::as_str));
        assert_eq!(s.key_of("NPCZoneManagerBlueprint_Land_C_3").and_then(|k| s.index_of(k)), Some(1));
        assert_eq!(s.key_of("Raptor_Character_BP_C_7").and_then(|k| s.index_of(k)), Some(0));
    }

    #[test]
    fn warm_state_round_trips_and_compares() {
        let mut a = [f32::NAN; SNAP_FLOATS];
        a[..6].copy_from_slice(&[1.0, 2.0, 3.0, 0.0, 359.99, 0.0]);
        let mut b = a;
        b[6] = 812.5;
        let snaps = vec![Some(a), None, Some(b)];
        let bytes = format_warm_state(&snaps);
        let back = parse_warm_state(&bytes).unwrap();
        assert_eq!(back.len(), 3);
        assert!(back[1].is_none());
        assert!(same_snapshot(back[0].as_ref().unwrap(), &a));
        assert!(same_snapshot(back[2].as_ref().unwrap(), &b));
        // Health differs: not the same, so it is carried.
        assert!(!same_snapshot(&a, &b));
        let mut moved = a;
        moved[0] += 2.0;
        assert!(!same_snapshot(&a, &moved));
        let mut wrapped = a;
        wrapped[4] = -0.005;
        assert!(same_snapshot(&a, &wrapped));
        assert_eq!(parse_warm_state(&bytes[..bytes.len() - 1]), None);
        assert_eq!(parse_warm_state(b"WS0\n\0\0\0\0"), None);
    }

    #[test]
    fn names_split_like_ue_and_the_set_gives_back_what_is_left() {
        assert_eq!(split_name("Raptor_Character_BP_C_12"), ("Raptor_Character_BP_C", 13));
        assert_eq!(split_name("Raptor_Character_BP_C_0"), ("Raptor_Character_BP_C", 1));
        assert_eq!(split_name("Raptor_Character_BP_C_012"), ("Raptor_Character_BP_C_012", 0));
        assert_eq!(split_name("ShooterGameState"), ("ShooterGameState", 0));
        assert_eq!(split_name("Foo_"), ("Foo_", 0));
        let mut s = NameSet::new(["Raptor_C_1", "Raptor_C_7", "Dodo_C_0", "WorldSettings"]);
        assert_eq!(s.len(), 4);
        let k = s.key_of("Raptor_C_7").unwrap();
        assert_eq!(s.name_of(k), "Raptor_C_7");
        assert!(s.remove(k) && !s.remove(k));
        assert_eq!(s.key_of("Raptor_C_7"), None);
        assert_eq!(s.key_of("Raptor_C_2"), None);
        assert_eq!(s.remaining(), vec!["Dodo_C_0", "Raptor_C_1", "WorldSettings"]);
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn angles_compare_across_the_wrap() {
        assert!((angle_diff(359.95, -0.05) - 0.0).abs() < 1e-3);
        assert!((angle_diff(10.0, 350.0) - 20.0).abs() < 1e-3);
    }

    #[test]
    fn carry_file_round_trips_places_replaced_and_gone() {
        let mut status = [0.0f32; STATUS_VALUES];
        status[0] = 812.5;
        let mut c = Carry {
            actors: 1,
            warm: true,
            crates: vec![],
            restore_unsaved: vec!["DroppedItemGenericLowQuality_C_33".into()],
            delta_status: vec![("Coel_Character_BP_Ocean_C_88".into(), status)],
            bloodrage: vec!["Carcha_Character_BP_C_0".into()],
            placed: vec![
                Placed { name: "Raptor_Character_BP_C_7".into(), at: [-1200.25, 3400.0, 25.5], rot: [0.0, 271.125, 0.0], status: Some(status), buried: None },
                Placed { name: "Purlovia_Character_BP_C_41".into(), at: [1.0, 2.0, 3.0], rot: [0.0; 3], status: None, buried: Some(true) },
            ],
            replaced: vec!["Dodo_Character_BP_C_9".into()],
            gone: vec!["Trike_Character_BP_C_1".into()],
        };
        let text = format(&c);
        assert!(text.starts_with("carry v4 actors=1 warm=1\nU\tDroppedItemGenericLowQuality_C_33\nD\tCoel_Character_BP_Ocean_C_88\t812.500,0.000,"));
        assert!(text.contains("\nB\tCarcha_Character_BP_C_0\nW\tRaptor_Character_BP_C_7\t-1200.25,3400.00,25.50\t0.000,271.125,0.000\t812.500,0.000,"));
        assert!(text.contains("W\tPurlovia_Character_BP_C_41\t1.00,2.00,3.00\t0.000,0.000,0.000\t-\t1\n"));
        assert!(text.ends_with("R\tDodo_Character_BP_C_9\nG\tTrike_Character_BP_C_1\n"));
        assert_eq!(parse(&text), Some(c.clone()));
        c.placed[1].buried = Some(false);
        assert_eq!(parse(&format(&c)), Some(c));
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
        let c = Carry { actors: 3, crates, ..Carry::default() };
        let text = format(&c);
        assert_eq!(
            text,
            "carry v4 actors=3 warm=0\nK\tSupplyCrate_Level03_C_12\tSupplyCrate_Level03_C\tSupplyCrateSpawningVolume_7\t-1200\t3400\t25\t-\nK\tSupplyCrate_Level15_C_2\tSupplyCrate_Level15_C\t\t0\t0\t2991\t10,20,30,4.7500\n"
        );
        assert_eq!(parse(&text), Some(c));
        assert_eq!(parse("world-census v1\n"), None);
        assert_eq!(parse("carry v3 actors=3\n"), None);
    }
}
