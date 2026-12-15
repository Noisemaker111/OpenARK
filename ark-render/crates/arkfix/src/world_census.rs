//! `world-census.req` in the map's state dir: writes `world-census.txt`, every live actor counted by
//! class, each supply crate's class and location, and where every creature and every actor the game
//! never saves stands. A request whose text is `handover` instead arms a census on both sides of the
//! next handover (`world-census.handover`): the old server takes one at its handover save
//! (`world-census-old.txt`, same game-thread call, so nothing moved in between) and the new server
//! right after its delta load, before its first tick (`world-census-new.txt`). Their difference is
//! exactly what the handover did not carry over (`tools/accept/handover-timeline.ts --census`).
//! Read-only, ~0.1-0.3 s for ~55k actors on a loaded box; between requests it costs one failed
//! `rename` every 2 s on the game thread.
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{HANDOVER_CENSUS_ARM, resolve_state_dir};
use ark_server_abi::reflect;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const WORLD_CENSUS_REQ: &str = "world-census.req";
pub const WORLD_CENSUS_TXT: &str = "world-census.txt";
const CHECK_EVERY: Duration = Duration::from_secs(2);
const SUPPLY_CRATE: &str = "PrimalStructureItemContainer_SupplyCrate";
const CRATE_VOLUME: &str = "SupplyCrateSpawningVolume";
/// `RF_Transient` (UE 4.5): a save never writes the object.
const RF_TRANSIENT: u32 = 0x40;
/// An armed handover census older than this belongs to a handover that never ran.
const ARM_MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// The actor classes the game's save writes (`GetActorSaveGameTypes`). An actor of any other class
/// is runtime: gone after any restart, stock too, and made again by the game or a mod (AI and
/// player controllers, PlayerStates, a mod's own `SPlusPersistentActor_C` and `CustomActorList`s:
/// none of them is in h106's 38.5 MB whole-world save, Dec 14 2026).
static SAVE_TYPES: OnceLock<std::collections::HashSet<usize>> = OnceLock::new();

/// Game thread, with the live game mode (every tick, and at a standby's gate before its first).
pub fn note_game_mode(gm: usize) {
    if SAVE_TYPES.get().is_none()
        && gm != 0
        && let Some(classes) = ark_server_abi::world::actor_save_game_types(gm)
    {
        eprintln!("arkfix: world census: the save writes {} actor classes", classes.len());
        let _ = SAVE_TYPES.set(classes.into_iter().collect());
    }
}

/// Whether the game's save writes actors of `a`'s class; `None` before the game mode was seen.
fn save_writes(a: usize) -> Option<bool> {
    let set = SAVE_TYPES.get()?;
    Some(reflect::class_chain(reflect::obj_class(a)).iter().any(|c| set.contains(c)))
}

/// Made per player connection or when a creature leaves stasis: AI and player controllers, the
/// player's PlayerState and structure placer.
const PER_CONNECTION: &[&str] = &["Controller", "PlayerState", "PrimalStructurePlacer"];

static START: OnceLock<Instant> = OnceLock::new();
static NEXT_CHECK_MS: AtomicU64 = AtomicU64::new(0);
static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// One supply crate: class, world location, object name (a save keeps it, so it names the same
/// crate on both servers of a handover), whether the save skips it, and its spawn volume.
#[derive(Clone, Debug, PartialEq)]
pub struct Crate {
    pub class: String,
    pub at: [f32; 3],
    pub name: String,
    pub unsaved: bool,
    pub volume: String,
}

/// One supply crate spawn volume: its crates and the most it keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub name: String,
    pub crates: i32,
    pub max: i32,
}

/// One actor a player could see move or go: a creature (wild, tamed or a player), or an actor the
/// save skips. Class, object name, world location, whether the save skips it (then the game may
/// make it again under another name, so a handover proof matches it by place).
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub class: String,
    pub name: String,
    pub at: [f32; 3],
    pub unsaved: bool,
    /// A creature's health and torpor.
    pub status: Option<[f32; 2]>,
}

/// Per class: actors, how many of them are `RF_Transient`, how many have `AActor::bPreventSaving`
/// (the save skips them; only the handover carry keeps them), and `runtime`: 0 the save writes
/// the class, 1 it never does ([`SAVE_TYPES`]; the game or a mod makes them again), 2 one per
/// connection or awake creature ([`PER_CONNECTION`]: their number follows who is on and where).
/// `C` lines in the census.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Count {
    pub actors: usize,
    pub transient: usize,
    pub unsaved: usize,
    pub runtime: u8,
}

/// What one census holds.
#[derive(Debug, Default)]
pub struct Census {
    pub world_time: f64,
    /// The day count and time of day players see (`AShooterGameState` `DayNumber`, `DayTime`).
    pub day: Option<(i32, f32)>,
    pub counts: BTreeMap<String, Count>,
    pub crates: Vec<Crate>,
    pub volumes: Vec<Volume>,
    pub placed: Vec<Placed>,
}

/// `world-census.txt`: a header with the world time (and `day=` `day_time=` when there is a game state),
/// `C<TAB>count<TAB>class<TAB>transient<TAB>unsaved<TAB>runtime` per class (most first),
/// `S<TAB>class<TAB>x<TAB>y<TAB>z<TAB>name<TAB>unsaved<TAB>volume` per supply crate,
/// `V<TAB>name<TAB>crates<TAB>max` per crate spawn volume,
/// `A<TAB>class<TAB>name<TAB>x<TAB>y<TAB>z<TAB>unsaved<TAB>health<TAB>torpor` per creature or
/// unsaved actor (`-` for no status).
pub fn format(c: &Census) -> String {
    let mut by: Vec<(&String, &Count)> = c.counts.iter().collect();
    by.sort_by(|a, b| b.1.actors.cmp(&a.1.actors).then_with(|| a.0.cmp(b.0)));
    let mut out = String::with_capacity(64 * (by.len() + c.placed.len()));
    let day = c.day.map_or_else(String::new, |(d, t)| format!(" day={d} day_time={t:.1}"));
    out.push_str(&format!("world-census v1 world_time={:.1} actors={}{day}\n", c.world_time, c.counts.values().map(|n| n.actors).sum::<usize>()));
    for (cls, n) in by {
        out.push_str(&format!("C\t{}\t{cls}\t{}\t{}\t{}\n", n.actors, n.transient, n.unsaved, n.runtime));
    }
    for k in &c.crates {
        let vol = if k.volume.is_empty() { "-" } else { &k.volume };
        out.push_str(&format!("S\t{}\t{:.0}\t{:.0}\t{:.0}\t{}\t{}\t{vol}\n", k.class, k.at[0], k.at[1], k.at[2], k.name, u8::from(k.unsaved)));
    }
    for v in &c.volumes {
        out.push_str(&format!("V\t{}\t{}\t{}\n", v.name, v.crates, v.max));
    }
    for p in &c.placed {
        let s = p.status.map_or("-\t-".to_string(), |s| format!("{:.1}\t{:.1}", s[0], s[1]));
        out.push_str(&format!("A\t{}\t{}\t{:.1}\t{:.1}\t{:.1}\t{}\t{s}\n", p.class, p.name, p.at[0], p.at[1], p.at[2], u8::from(p.unsaved)));
    }
    out
}

/// A creature or a player's body: the census lists where each one stands and its health/torpor.
fn is_creature_class(class: &str) -> bool {
    class.contains("_Character_") || class.starts_with("PlayerPawn")
}

/// Non-creature world content whose exact placement also matters to players (bee hives and dropped
/// items, whether saved or `bPreventSaving`).
fn is_placed_world_item(class: &str) -> bool {
    class == "BeeHive_C" || class.starts_with("DroppedItem")
}

/// What the census needs to know about one class, worked out once per class.
struct ClassInfo {
    name: String,
    is_crate: bool,
    is_volume: bool,
    creature: bool,
    world_item: bool,
    runtime: u8,
    count: Count,
}

/// Every actor in `world`, counted, with crates, volumes and placed actors; `dump` lists the
/// properties of up to [`MAX_DUMPS`] objects with these names or classes.
pub fn take(world: usize, dump: &[String]) -> (Census, String) {
    let gs = game_toolkit::ptr::GamePtr::<u8>::new(world)
        .and_then(|w| w.read_at::<usize>(ark_server_abi::offsets::WORLD_GAME_STATE))
        .filter(|&g| unsafe { ark_server_abi::ue::is_valid_uobj(g) });
    let day = gs.and_then(|g| Some((reflect::get::<i32>(g, "DayNumber")?, reflect::get::<f32>(g, "DayTime")?)));
    let mut c = Census { world_time: ark_server_abi::world::world_time_seconds(world), day, ..Census::default() };
    let mut classes: HashMap<usize, ClassInfo> = HashMap::new();
    let mut dumped = String::new();
    let mut dumps = 0usize;
    ark_server_abi::world::for_each_actor(world, |a| {
        if unsafe { ark_server_abi::ue::is_pending_kill(a) } || crate::handover_carry::is_unsaved_wild_corpse(a) {
            return;
        }
        let cls = reflect::obj_class(a);
        let info = classes.entry(cls).or_insert_with(|| {
            let name = reflect::class_name(a);
            ClassInfo {
                is_crate: reflect::is_a(a, SUPPLY_CRATE),
                is_volume: reflect::is_a(a, CRATE_VOLUME),
                creature: is_creature_class(&name),
                world_item: is_placed_world_item(&name),
                runtime: if PER_CONNECTION.iter().any(|&b| reflect::is_a(a, b)) { 2 } else { u8::from(save_writes(a) == Some(false)) },
                name,
                count: Count::default(),
            }
        });
        if dumps < MAX_DUMPS && !dump.is_empty() && dump_props(a, &info.name, dump, &mut dumped) {
            dumps += 1;
        }
        if info.is_volume
            && let Some((n, max)) = crate::handover_carry::volume_crates(a)
        {
            c.volumes.push(Volume { name: reflect::obj_name(a), crates: n, max });
        }
        let unsaved = crate::handover_carry::unsaved(a);
        if info.is_crate {
            let vol = crate::handover_carry::crate_volume(a);
            c.crates.push(Crate {
                class: info.name.clone(),
                at: crate::handover_carry::world_location(a),
                name: reflect::obj_name(a),
                unsaved,
                volume: if vol == 0 { String::new() } else { reflect::obj_name(vol) },
            });
        }
        if (info.creature || info.world_item || unsaved) && info.runtime == 0 {
            let status = if info.creature { crate::handover_carry::status_values(a).map(|s| [s[0], s[2]]) } else { None };
            c.placed.push(Placed { class: info.name.clone(), name: reflect::obj_name(a), at: crate::handover_carry::world_location(a), unsaved, status });
        }
        let flags: u32 = game_toolkit::ptr::GamePtr::<u8>::new(a).and_then(|p| p.read_at(ark_server_abi::offsets::OBJ_FLAGS)).unwrap_or(0);
        info.count.actors += 1;
        info.count.transient += usize::from(flags & RF_TRANSIENT != 0);
        info.count.unsaved += usize::from(unsaved);
        info.count.runtime = info.runtime;
    });
    for info in classes.into_values() {
        let n = c.counts.entry(info.name).or_default();
        n.actors += info.count.actors;
        n.transient += info.count.transient;
        n.unsaved += info.count.unsaved;
        n.runtime = n.runtime.max(info.count.runtime);
    }
    (c, dumped)
}

fn state_dir() -> Option<&'static PathBuf> {
    match STATE_DIR.get() {
        Some(d) => Some(d),
        None => resolve_state_dir().map(|d| STATE_DIR.get_or_init(|| d)),
    }
}

fn write(dir: &std::path::Path, file: &str, world: usize, dump: &[String], why: &str) {
    let t0 = Instant::now();
    let (c, dumped) = take(world, dump);
    let take_ms = t0.elapsed().as_secs_f64() * 1e3;
    let text = format(&c) + &dumped;
    let out = dir.join(file);
    match atomic_write(&out, &text) {
        Ok(()) => eprintln!(
            "arkfix: world census ({why}): {} actors in {} classes, {} supply crates, {} placed in {take_ms:.1} ms (+{:.1} ms written) -> {}",
            c.counts.values().map(|n| n.actors).sum::<usize>(),
            c.counts.len(),
            c.crates.len(),
            c.placed.len(),
            t0.elapsed().as_secs_f64() * 1e3 - take_ms,
            out.display()
        ),
        Err(e) => eprintln!("arkfix: world census ({why}): not written: {e}"),
    }
}

/// Handover save (old server) or right after the delta load (new server): a census into `file`
/// when one was armed (`world-census.handover`). The new server's census disarms it.
pub fn at_handover(world: usize, file: &str, disarm: bool) {
    let Some(dir) = resolve_state_dir() else { return };
    let arm = dir.join(HANDOVER_CENSUS_ARM);
    let fresh = std::fs::metadata(&arm).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < ARM_MAX_AGE);
    if !fresh || world == 0 {
        return;
    }
    write(&dir, file, world, &[], "handover");
    if disarm {
        let _ = std::fs::remove_file(arm);
    }
}

/// From `AGameMode::Tick`, on the game thread.
pub fn on_tick() {
    let now_ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if now_ms < NEXT_CHECK_MS.load(Ordering::Relaxed) {
        return;
    }
    NEXT_CHECK_MS.store(now_ms + CHECK_EVERY.as_millis() as u64, Ordering::Relaxed);
    let Some(dir) = state_dir() else { return };
    let (req, taken) = (dir.join(WORLD_CENSUS_REQ), dir.join(format!("{WORLD_CENSUS_REQ}.taken")));
    if std::fs::rename(&req, &taken).is_err() {
        return;
    }
    let text = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    if text.trim() == "handover" {
        match atomic_write(&dir.join(HANDOVER_CENSUS_ARM), "armed\n") {
            Ok(()) => eprintln!("arkfix: world census armed for the next handover"),
            Err(e) => eprintln!("arkfix: world census: not armed: {e}"),
        }
        return;
    }
    if let Some(args) = text.trim().strip_prefix("damage-stasised ") {
        let mut a = args.split_whitespace().map(str::parse::<f32>);
        if let (Some(Ok(n)), Some(Ok(hp))) = (a.next(), a.next()) {
            damage_stasised(dir, ark_server_abi::world::game_world(), n as usize, hp);
        }
        return;
    }
    // A request naming objects (`dump <object name or class name> ...`) also lists their properties.
    let dump: Vec<String> = text.strip_prefix("dump ").map(|w| w.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
    let world = ark_server_abi::world::game_world();
    if world != 0 {
        write(dir, WORLD_CENSUS_TXT, world, &dump, "request");
    }
}

pub const WORLD_CENSUS_DAMAGE: &str = "world-census-damage.txt";
/// Below this `TargetingTeam` a creature is wild.
const FIRST_OWNED_TEAM: i32 = 50_000;

/// Testmaps only (a state dir under `/testmaps/`): `damage-stasised <n> <hp>` hits up to `n` wild
/// creatures that sit in stasis with `hp` through the game's own `UGameplayStatics::ApplyDamage`,
/// and lists each one's health and stasis before and after in `world-census-damage.txt`. A handover
/// proof sends it between the warm-up save and the handover save: the handover holds back a wild
/// creature in stasis since the warm-up save without reading it, so the census pair shows whether
/// a change to one is still carried (`handover-timeline.ts --damage-stasised`).
fn damage_stasised(dir: &std::path::Path, world: usize, n: usize, hp: f32) {
    if !dir.to_string_lossy().contains("/testmaps/") || world == 0 {
        eprintln!("arkfix: world census: damage-stasised is for testmaps only");
        return;
    }
    let statics = ark_server_abi::world::find_object("/Script/Engine.Default__GameplayStatics");
    let obj = |ptr: usize| ark_server_abi::reflect_call::ReflectValue::Object { ptr, name: String::new(), class: String::new() };
    let mut out = String::from("damage v1\n");
    let mut done = 0usize;
    ark_server_abi::world::for_each_actor_while(world, |a| {
        if done >= n {
            return false;
        }
        let creature = is_creature_class(&reflect::class_name(a)) && !reflect::class_name(a).starts_with("PlayerPawn");
        let wild = reflect::get::<i32>(a, "TargetingTeam").is_some_and(|t| t < FIRST_OWNED_TEAM);
        let stasised = || reflect::get_bool(a, "bStasised") == Some(true);
        let health = || crate::handover_carry::status_values(a).map_or(0.0, |s| s[0]);
        if !creature || !wild || !stasised() || health() <= hp * 2.0 {
            return true;
        }
        let before = health();
        let r = ark_server_abi::reflect_call::call_ufunc(statics, "ApplyDamage", &[], &[obj(a), ark_server_abi::reflect_call::ReflectValue::Float(f64::from(hp)), obj(0), obj(0), obj(0)]);
        out.push_str(&format!("D\t{}\t{before:.1}\t{:.1}\t{}\t{}\n", reflect::obj_name(a), health(), u8::from(stasised()), r.map_or_else(|e| e, |_| "ok".into())));
        done += 1;
        true
    });
    match atomic_write(&dir.join(WORLD_CENSUS_DAMAGE), &out) {
        Ok(()) => eprintln!("arkfix: world census: damaged {done} wild creatures in stasis by {hp}"),
        Err(e) => eprintln!("arkfix: world census: damage list not written: {e}"),
    }
}

/// At most this many objects per dump request.
const MAX_DUMPS: usize = 8;

/// `P<TAB>object<TAB>property<TAB>flags<TAB>value` for every reflected property of `a` when its
/// object name or class name `cls` is one of `want` (`CPF_SaveGame` is flag 0x1000000). Whether it
/// dumped `a`. A dump once counted its objects by searching its whole output for every actor:
/// 39 s on the game thread for ~53k actors (h106, Dec 14 2026); the caller counts now.
fn dump_props(a: usize, cls: &str, want: &[String], out: &mut String) -> bool {
    if !want.iter().any(|w| w == cls) {
        let obj = reflect::obj_name(a);
        if !want.iter().any(|w| *w == obj) {
            return false;
        }
    }
    let obj = reflect::obj_name(a);
    out.push_str(&format!("O\t{obj}\t{cls}\n"));
    // `F<TAB>object<TAB>class<TAB>function` for its blueprint classes' own functions (events too).
    for c in reflect::class_chain(reflect::obj_class(a)) {
        let cname = reflect::obj_name(c);
        if !cname.ends_with("_C") {
            break;
        }
        for f in reflect::own_functions(c) {
            out.push_str(&format!("F\t{obj}\t{cname}\t{}\n", reflect::obj_name(f)));
        }
    }
    for (prop, flags) in reflect::prop_names(a) {
        let v = reflect::read_prop_string(a, &prop).unwrap_or_default().replace(['\t', '\n'], " ");
        out.push_str(&format!("P\t{obj}\t{prop}\t{flags:#x}\t{v}\n"));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn census_lists_classes_most_first_then_crates_volumes_and_placed_actors() {
        let c = Census {
            world_time: 1234.56,
            day: Some((12, 43200.5)),
            counts: BTreeMap::from([
                ("Dodo_Character_BP_C".to_string(), Count { actors: 3, transient: 0, unsaved: 0, runtime: 0 }),
                ("Dodo_AIController_BP_C".to_string(), Count { actors: 1, transient: 0, unsaved: 0, runtime: 2 }),
                ("SupplyCrate_Level03_C".to_string(), Count { actors: 1, transient: 1, unsaved: 1, runtime: 0 }),
            ]),
            crates: vec![Crate {
                class: "SupplyCrate_Level03_C".into(),
                at: [1.4, -2.6, 300.0],
                name: "SupplyCrate_Level03_C_4".into(),
                unsaved: true,
                volume: String::new(),
            }],
            volumes: vec![Volume { name: "SupplyCrateSpawningVolume_2".into(), crates: 1, max: 3 }],
            placed: vec![
                Placed { class: "Dodo_Character_BP_C".into(), name: "Dodo_Character_BP_C_17".into(), at: [10.04, -20.0, 5.54], unsaved: false, status: Some([40.0, 0.0]) },
                Placed { class: "Buff_StegoBackplate_C".into(), name: "Buff_StegoBackplate_C_3".into(), at: [1.0, 2.0, 3.0], unsaved: true, status: None },
            ],
        };
        assert_eq!(
            format(&c),
            "world-census v1 world_time=1234.6 actors=5 day=12 day_time=43200.5\nC\t3\tDodo_Character_BP_C\t0\t0\t0\nC\t1\tDodo_AIController_BP_C\t0\t0\t2\nC\t1\tSupplyCrate_Level03_C\t1\t1\t0\nS\tSupplyCrate_Level03_C\t1\t-3\t300\tSupplyCrate_Level03_C_4\t1\t-\nV\tSupplyCrateSpawningVolume_2\t1\t3\nA\tDodo_Character_BP_C\tDodo_Character_BP_C_17\t10.0\t-20.0\t5.5\t0\t40.0\t0.0\nA\tBuff_StegoBackplate_C\tBuff_StegoBackplate_C_3\t1.0\t2.0\t3.0\t1\t-\t-\n"
        );
        assert!(is_creature_class("PlayerPawnTest_Male_C") && is_creature_class("Raptor_Character_BP_C"));
        assert!(!is_creature_class("StaticMeshActor") && !is_creature_class("Buff_Bloodrage_C"));
    }
}
