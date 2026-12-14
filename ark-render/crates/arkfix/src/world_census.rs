//! `world-census.req` in the map's state dir: writes `world-census.txt`, every live actor counted by
//! class plus each supply crate's class and location. A handover proof takes one on the old server
//! and one on the new (`tools/accept/handover-timeline.ts --census`): a class the new server lacks
//! is world state the handover did not carry over, which a save diff cannot show for actors the
//! game never saves (supply crates, Dec 14 2026). Read-only, a few ms for ~60k actors, allowed with
//! players on; between requests it costs one failed `rename` every 2 s on the game thread.
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::resolve_state_dir;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const WORLD_CENSUS_REQ: &str = "world-census.req";
pub const WORLD_CENSUS_TXT: &str = "world-census.txt";
const CHECK_EVERY: Duration = Duration::from_secs(2);
const SUPPLY_CRATE: &str = "PrimalStructureItemContainer_SupplyCrate";
/// `RF_Transient` (UE 4.5): a save never writes the object.
const RF_TRANSIENT: u32 = 0x40;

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

/// Per class: actors, how many of them are `RF_Transient`, and how many have
/// `AActor::bPreventSaving` (the save skips them; only the handover carry keeps them).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Count {
    pub actors: usize,
    pub transient: usize,
    pub unsaved: usize,
}

/// `world-census.txt`: a header with the world time, `C<TAB>count<TAB>class<TAB>transient<TAB>unsaved`
/// per class (most first), `S<TAB>class<TAB>x<TAB>y<TAB>z<TAB>name<TAB>unsaved<TAB>volume` per supply
/// crate, `V<TAB>name<TAB>crates<TAB>max` per crate spawn volume.
pub fn format(world_time: f64, counts: &BTreeMap<String, Count>, crates: &[Crate], volumes: &[Volume]) -> String {
    let mut by: Vec<(&String, &Count)> = counts.iter().collect();
    by.sort_by(|a, b| b.1.actors.cmp(&a.1.actors).then_with(|| a.0.cmp(b.0)));
    let mut out = format!("world-census v1 world_time={world_time:.1} actors={}\n", counts.values().map(|c| c.actors).sum::<usize>());
    for (c, n) in by {
        out.push_str(&format!("C\t{}\t{c}\t{}\t{}\n", n.actors, n.transient, n.unsaved));
    }
    for k in crates {
        let vol = if k.volume.is_empty() { "-" } else { &k.volume };
        out.push_str(&format!("S\t{}\t{:.0}\t{:.0}\t{:.0}\t{}\t{}\t{vol}\n", k.class, k.at[0], k.at[1], k.at[2], k.name, u8::from(k.unsaved)));
    }
    for v in volumes {
        out.push_str(&format!("V\t{}\t{}\t{}\n", v.name, v.crates, v.max));
    }
    out
}

/// From `AGameMode::Tick`, on the game thread.
pub fn on_tick() {
    let now_ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if now_ms < NEXT_CHECK_MS.load(Ordering::Relaxed) {
        return;
    }
    NEXT_CHECK_MS.store(now_ms + CHECK_EVERY.as_millis() as u64, Ordering::Relaxed);
    let dir = match STATE_DIR.get() {
        Some(d) => d,
        None => match resolve_state_dir() {
            Some(d) => STATE_DIR.get_or_init(|| d),
            None => return,
        },
    };
    let (req, taken) = (dir.join(WORLD_CENSUS_REQ), dir.join(format!("{WORLD_CENSUS_REQ}.taken")));
    if std::fs::rename(&req, &taken).is_err() {
        return;
    }
    // A request naming objects (`dump <object name or class name> ...`) also lists their properties.
    let dump: Vec<String> = std::fs::read_to_string(&taken)
        .unwrap_or_default()
        .strip_prefix("dump ")
        .map(|w| w.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    let world = ark_server_abi::world::game_world();
    if world == 0 {
        return;
    }
    let t0 = Instant::now();
    let mut names: HashMap<usize, (String, bool)> = HashMap::new();
    let mut counts: BTreeMap<String, Count> = BTreeMap::new();
    let mut crates = Vec::new();
    let mut volumes = Vec::new();
    let mut dumped = String::new();
    ark_server_abi::world::for_each_actor(world, |a| {
        if !dump.is_empty() {
            dump_props(a, &dump, &mut dumped);
        }
        if let Some((n, max)) = crate::handover_carry::volume_crates(a) {
            volumes.push(Volume { name: ark_server_abi::reflect::obj_name(a), crates: n, max });
        }
        let cls = ark_server_abi::reflect::obj_class(a);
        let (name, is_crate) = names
            .entry(cls)
            .or_insert_with(|| (ark_server_abi::reflect::class_name(a), ark_server_abi::reflect::is_a(a, SUPPLY_CRATE)))
            .clone();
        if is_crate {
            let at = crate::handover_carry::world_location(a);
            let vol = crate::handover_carry::crate_volume(a);
            crates.push(Crate {
                class: name.clone(),
                at,
                name: ark_server_abi::reflect::obj_name(a),
                unsaved: crate::handover_carry::unsaved(a),
                volume: if vol == 0 { String::new() } else { ark_server_abi::reflect::obj_name(vol) },
            });
        }
        let flags: u32 = game_toolkit::ptr::GamePtr::<u8>::new(a).and_then(|p| p.read_at(ark_server_abi::offsets::OBJ_FLAGS)).unwrap_or(0);
        let n = counts.entry(name).or_default();
        n.actors += 1;
        n.transient += usize::from(flags & RF_TRANSIENT != 0);
        n.unsaved += usize::from(crate::handover_carry::unsaved(a));
    });
    let text = format(ark_server_abi::world::world_time_seconds(world), &counts, &crates, &volumes) + &dumped;
    let out = dir.join(WORLD_CENSUS_TXT);
    match atomic_write(&out, &text) {
        Ok(()) => eprintln!(
            "arkfix: world census: {} actors in {} classes, {} supply crates in {} ms -> {}",
            counts.values().map(|c| c.actors).sum::<usize>(),
            counts.len(),
            crates.len(),
            t0.elapsed().as_millis(),
            out.display()
        ),
        Err(e) => eprintln!("arkfix: world census: not written: {e}"),
    }
}

/// At most this many objects per dump request.
const MAX_DUMPS: usize = 8;

/// `P<TAB>object<TAB>property<TAB>flags<TAB>value` for every reflected property of `a` when its
/// object name or class name is one of `want` (`CPF_SaveGame` is flag 0x1000000).
fn dump_props(a: usize, want: &[String], out: &mut String) {
    use ark_server_abi::reflect;
    if usize::from(out.starts_with("O\t")) + out.matches("\nO\t").count() >= MAX_DUMPS {
        return;
    }
    let (obj, cls) = (reflect::obj_name(a), reflect::class_name(a));
    if !want.iter().any(|w| *w == obj || *w == cls) {
        return;
    }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn census_lists_classes_most_first_then_crates() {
        let counts = BTreeMap::from([
            ("Dodo_Character_BP_C".to_string(), Count { actors: 3, transient: 0, unsaved: 0 }),
            ("SupplyCrate_Level03_C".to_string(), Count { actors: 1, transient: 1, unsaved: 1 }),
        ]);
        let crates = [Crate {
            class: "SupplyCrate_Level03_C".into(),
            at: [1.4, -2.6, 300.0],
            name: "SupplyCrate_Level03_C_4".into(),
            unsaved: true,
            volume: String::new(),
        }];
        let volumes = [Volume { name: "SupplyCrateSpawningVolume_2".into(), crates: 1, max: 3 }];
        assert_eq!(
            format(1234.56, &counts, &crates, &volumes),
            "world-census v1 world_time=1234.6 actors=4\nC\t3\tDodo_Character_BP_C\t0\t0\nC\t1\tSupplyCrate_Level03_C\t1\t1\nS\tSupplyCrate_Level03_C\t1\t-3\t300\tSupplyCrate_Level03_C_4\t1\t-\nV\tSupplyCrateSpawningVolume_2\t1\t3\n"
        );
    }
}
