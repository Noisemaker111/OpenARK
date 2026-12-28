//! Cluster simulator for the Spell Book: the real `vault.rs` over an in-memory disk, maps whose
//! live worlds roll back to their last save on a crash, and a fuse that kills the process between
//! any two writes or world changes. No ARK server is booted.
//!
//! It proves the file and ordering rules: no dino is ever in two places or in none. It does not
//! prove that the engine's save bytes carry a whole dino; that rests on `ark_server_abi::dino_data`, and
//! its saddle and inventory on `pack.rs`.

use super::vault::{Disk, Folder, Refusal, Vault};
use ark_contracts::spell_book::{DinoSnapshot, ItemSlotKind, Paint, RulesSettings, SavedDino, StoredItem};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

struct Rng(u64);
impl Rng {
    fn pick(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % n.max(1)
    }
}

/// Unwinds the running operation the moment its budget of writes and world changes is spent.
#[derive(Default)]
struct Fuse(Cell<Option<usize>>);
struct Crash;
impl Fuse {
    fn burn(&self) {
        match self.0.get() {
            Some(0) => {
                self.0.set(None);
                resume_unwind(Box::new(Crash));
            }
            Some(n) => self.0.set(Some(n - 1)),
            None => {}
        }
    }
}

#[derive(Default)]
struct MemDisk {
    files: RefCell<BTreeMap<String, Vec<u8>>>,
    fuse: Fuse,
}

impl Disk for MemDisk {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.files.borrow().get(path).cloned()
    }
    fn write(&self, path: &str, body: &[u8]) -> Result<(), String> {
        self.fuse.burn();
        self.files.borrow_mut().insert(path.to_string(), body.to_vec());
        Ok(())
    }
    fn remove(&self, path: &str) {
        self.fuse.burn();
        self.files.borrow_mut().remove(path);
    }
    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let files = self.files.borrow();
        let names: BTreeSet<String> = files
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix))
            .map(|rest| rest.split('/').next().unwrap_or(rest).to_string())
            .collect();
        names.into_iter().collect()
    }
}

const SLOTS: usize = 3;

/// A live world maps each dino ID to the bytes the engine would save for it.
type World = BTreeMap<u64, Vec<u8>>;

struct Map {
    name: &'static str,
    live: World,
    saved: World,
    saved_at: u64,
    boot: u32,
    waiting: Vec<u64>,
}

impl Map {
    fn new(name: &'static str) -> Self {
        Self { name, live: World::new(), saved: World::new(), saved_at: 0, boot: 0, waiting: Vec::new() }
    }

    fn vault<'a>(&self, disk: &'a MemDisk, boot: &'a str) -> Vault<'a, MemDisk> {
        Vault { disk, map: self.name, boot }
    }

    fn boot_name(&self) -> String {
        format!("{}-{}", self.name, self.boot)
    }

    fn save(&mut self, now: u64) {
        self.saved = self.live.clone();
        self.saved_at = now;
    }

    fn recover(&mut self, disk: &MemDisk) {
        let boot = self.boot_name();
        let live = &self.live;
        self.waiting = self.vault(disk, &boot).recover(|id| live.contains_key(&id), |_| None);
    }

    /// The process dies: the world goes back to its last save, the books stay as written.
    fn crash(&mut self, disk: &MemDisk) {
        disk.fuse.0.set(None);
        self.live = self.saved.clone();
        self.boot += 1;
        self.recover(disk);
    }

    fn settle(&mut self, disk: &MemDisk) {
        let (boot, saved_at) = (self.boot_name(), self.saved_at);
        let vault = self.vault(disk, &boot);
        let mut waiting = std::mem::take(&mut self.waiting);
        waiting.retain(|&id| vault.settle(id, |at| saved_at > at + 30, |_| None));
        self.waiting = waiting;
    }

    fn capture(&mut self, disk: &MemDisk, owner: u64, id: u64, now: u64) -> Result<(), Refusal> {
        let boot = self.boot_name();
        let bytes = self.live[&id].clone();
        let dino: DinoSnapshot = serde_json::from_slice(&bytes).unwrap();
        let live = &mut self.live;
        let vault = Vault { disk, map: self.name, boot: &boot };
        vault.store(owner, dino, &bytes, now, SLOTS, || {
            disk.fuse.burn();
            live.remove(&id).map(drop).ok_or_else(|| "gone".into())
        })?;
        self.waiting.push(id);
        Ok(())
    }

    fn cast(&mut self, disk: &MemDisk, owner: u64, id: u64, now: u64, refuse: bool) -> Result<(), Refusal> {
        let boot = self.boot_name();
        let live = &mut self.live;
        let vault = Vault { disk, map: self.name, boot: &boot };
        vault.summon(owner, id, now, |_, bytes| {
            disk.fuse.burn();
            if refuse {
                return Err("no room".into());
            }
            if live.contains_key(&id) {
                return Err("already in this world".into());
            }
            live.insert(id, bytes.to_vec());
            Ok(())
        })?;
        self.waiting.push(id);
        Ok(())
    }
}

/// Sixteen different creatures: tiny to huge, flyer, swimmer, baby, variants, a mod and two species
/// no table knows.
fn creatures() -> Vec<DinoSnapshot> {
    let species = [
        ("Dodo", "Sir Waddles"),
        ("Gigant", "Worldbreaker"),
        ("Sauropod", "Skywalker"),
        ("Argent", "Zephyr"),
        ("Wyvern_Fire", "Ignis"),
        ("Megalodon", "Riptide"),
        ("Tusoteuthis", "Kraken"),
        ("RockDrake", "Glimmer"),
        ("Rex", "Cinderjaw"),
        ("Ankylo", "Ironclad"),
        ("BionicRex", "Voltjaw"),
        ("Ankylo_AB", "Glowcrush"),
        ("Volcano_Rex", "Magmafang"),
        ("ModdedCrystalGriffin", "Prismwing"),
        ("Amargasaurus", "Frostspine"),
        ("Desmodus", "Nightwing"),
    ];
    species
        .iter()
        .enumerate()
        .map(|(i, &(class, name))| {
            let id = i as u32 + 1;
            let baby = class == "RockDrake";
            DinoSnapshot {
                dino_id1: 10_000 + id,
                dino_id2: 90_000 + id * 7,
                species_class: format!("{class}_Character_BP_C"),
                species_path: format!("/Game/Dinos/{class}_Character_BP.{class}_Character_BP_C"),
                species_name: class.into(),
                tamed_name: name.into(),
                owner_name: "Jon".into(),
                tribe_id: 50_000_001,
                tribe_name: "Arcane".into(),
                imprinter_name: "Jon".into(),
                imprinter_id: 777,
                is_female: id % 2 == 0,
                is_neutered: id % 7 == 0,
                is_baby: baby,
                is_shiny: false,
                baby_age: if baby { 0.42 } else { 1.0 },
                next_cuddle_secs: if baby { 1_420.0 } else { 0.0 },
                imprint_quality: 0.5 + id as f32 / 40.0,
                base_level: 150 + id as u16 * 5,
                extra_level: id as u16 * 3,
                xp: 5_000.0 * id as f32,
                wild_points: [20 + id as u16, 18, 12, 15, 22, 25, 0, 0, 0, 0, 0, 0],
                tamed_points: [10, 5, 0, 0, 8, 12, 0, 0, 0, 0, 0, 0],
                current_stats: [1500.0 * id as f32, 800.0, 0.0, 400.0, 2000.0, 0.0, 0.0, 600.0, 4.5, 1.0, 0.0, 0.0],
                max_stats: [1500.0 * id as f32, 800.0, 1000.0, 400.0, 2000.0, 0.0, 0.0, 600.0, 4.5, 1.0, 0.0, 0.0],
                color_ids: [id as u8, 3 * id as u8, 0, 14, 36, 79],
                mating_ready_unix_s: 0,
                tamed_unix_s: 0,
                uploaded_from: String::new(),
                behavior: ark_contracts::spell_book::DinoBehavior::default(),
                cuddle_food_class: String::new(),
                light_pet_charge: 0.0,
                sheep_wool: 0.0,
                saved: None,
                buffs: Vec::new(),
                items: vec![StoredItem {
                    class_path: format!("Saddle_{id}"),
                    custom_name: String::new(),
                    quantity: 1,
                    quality: (id % 6) as u8,
                    durability: 80.0,
                    armor: 45.0,
                    damage: 0.0,
                    slot_kind: ItemSlotKind::Saddle,
                    skin_class: None,
                    color_ids: [0; 6],
                    raw_b64: String::new(),
                }],
                dino_name: name.into(),
                name_in_map: format!("{class}_Character_BP_C_{id}"),
                captured_unix_s: 0,
            }
        })
        .collect()
}

#[test]
fn what_one_of_a_tribe_learns_all_of_it_knows_and_a_loner_keeps_to_themselves() {
    let disk = MemDisk::default();
    let vault = Vault { disk: &disk, map: "TheIsland", boot: "1" };
    let dino = creatures().remove(0);
    let id = dino.dino_key();
    vault.learn(1, 1_000_000, &dino, 5).unwrap();
    assert!(vault.learned(2, 1_000_000, id).is_some(), "a tribe mate");
    assert!(vault.learned(3, 2_000_000, id).is_none(), "another tribe");
    let class = &dino.species_class;
    assert!(vault.kind_known(2, 1_000_000, class) && !vault.kind_known(3, 2_000_000, class), "the kind is the tribe's");
    vault.keep_kind("t2000000", class).unwrap();
    assert!(vault.kind_known(3, 2_000_000, class), "a kind the tribe has tamed");
    assert!(!vault.kind_known(2, 1_000_000, "Unseen_Character_BP_C"));
    assert_eq!(vault.learned_all(2, 1_000_000).len(), 1);
    assert_eq!(vault.learned_all(1, 1_000_000).len(), 1, "their own is listed once");
    // Team 0 is no tribe at all.
    vault.learn(4, 0, &dino, 5).unwrap();
    assert!(vault.learned(5, 0, id).is_none());
}

#[test]
fn every_creature_comes_back_byte_for_byte() {
    let disk = MemDisk::default();
    let mut map = Map::new("island");
    for (n, dino) in creatures().into_iter().enumerate() {
        let id = dino.dino_key();
        let bytes = serde_json::to_vec(&dino).unwrap();
        map.live.insert(id, bytes.clone());
        map.capture(&disk, 1, id, 100 + n as u64).unwrap();
        assert!(!map.live.contains_key(&id));
        assert_eq!(map.vault(&disk, "island-0").book(1).len(), 1);
        map.cast(&disk, 1, id, 200, false).unwrap();
        assert_eq!(map.live[&id], bytes, "{} changed in the book", dino.species_name);
        assert!(map.vault(&disk, "island-0").book(1).is_empty());
    }
    map.save(10_000);
    map.settle(&disk);
    assert!(map.waiting.is_empty());
    assert_eq!(disk.list("d"), Vec::<String>::new(), "nothing left behind once the world holds them");
    assert_eq!(disk.list("released").len(), 32, "an admin copy of each");
}

#[test]
fn slots_are_what_you_carry_and_a_discovery_is_remembered_wherever_the_dino_is() {
    let disk = MemDisk::default();
    let mut map = Map::new("island");
    let ids: Vec<u64> = creatures()
        .iter()
        .take(5)
        .map(|d| {
            map.live.insert(d.dino_key(), serde_json::to_vec(d).unwrap());
            d.dino_key()
        })
        .collect();
    for &id in &ids[..SLOTS] {
        map.capture(&disk, 1, id, 100).unwrap();
    }
    assert_eq!(map.capture(&disk, 1, ids[3], 100), Err(Refusal::Full));
    assert!(map.live.contains_key(&ids[3]), "a refused dino stays in the world");
    // Deploying two frees two slots at once, for any other two.
    map.cast(&disk, 1, ids[0], 200, false).unwrap();
    map.cast(&disk, 1, ids[1], 200, false).unwrap();
    map.capture(&disk, 1, ids[3], 201).unwrap();
    map.capture(&disk, 1, ids[4], 201).unwrap();
    let vault = map.vault(&disk, "island-0");
    assert_eq!((vault.book(1).len(), vault.known_all(1).len()), (SLOTS, 5));
    vault.toggle_favorite(1, ids[0]).unwrap();
    drop(vault);
    // Taken again after being out, it keeps its star; a tribemate's memory is their own.
    map.cast(&disk, 1, ids[2], 202, false).unwrap();
    map.capture(&disk, 1, ids[0], 203).unwrap();
    let vault = map.vault(&disk, "island-0");
    assert!(vault.known(1, ids[0]).unwrap().favorite);
    assert!(vault.known(2, ids[0]).is_none());
}

#[test]
fn a_failed_world_change_leaves_the_book_as_it_was() {
    let disk = MemDisk::default();
    let mut map = Map::new("island");
    let dino = creatures().remove(8);
    let id = dino.dino_key();
    map.live.insert(id, serde_json::to_vec(&dino).unwrap());

    let vault = Vault { disk: &disk, map: "island", boot: "island-0" };
    assert!(vault.store(1, dino.clone(), b"bytes", 100, SLOTS, || Err("no".into())).is_err());
    assert!(vault.book(1).is_empty());

    map.capture(&disk, 1, id, 200).unwrap();
    assert!(matches!(map.cast(&disk, 1, id, 300, true), Err(Refusal::World(_))));
    assert_eq!(map.vault(&disk, "island-0").book(1).len(), 1);
    assert_eq!(map.cast(&disk, 2, id, 300, false), Err(Refusal::NoSuchSpell), "someone else's book");
    map.cast(&disk, 1, id, 300, false).unwrap();
    assert_eq!(map.cast(&disk, 1, id, 301, false), Err(Refusal::AlreadyOut), "a second click");
}

#[test]
fn a_book_is_not_usable_on_another_map_until_the_storing_map_has_saved() {
    let disk = MemDisk::default();
    let (mut island, mut gen2) = (Map::new("island"), Map::new("gen2"));
    let dino = creatures().remove(3);
    let id = dino.dino_key();
    island.live.insert(id, serde_json::to_vec(&dino).unwrap());
    island.save(10);
    island.capture(&disk, 1, id, 100).unwrap();
    assert_eq!(gen2.cast(&disk, 1, id, 110, false), Err(Refusal::Settling("island".into())));
    // A save that may have started before the capture does not count.
    island.save(120);
    island.settle(&disk);
    assert!(gen2.cast(&disk, 1, id, 130, false).is_err());
    island.save(200);
    island.settle(&disk);
    gen2.cast(&disk, 1, id, 210, false).unwrap();
    island.crash(&disk);
    assert!(island.live.is_empty() && gen2.live.contains_key(&id));
}

#[derive(Default, Debug)]
struct Seen {
    mid_operation_crashes: usize,
    crashes_while_recovering: usize,
    casts: usize,
    captures: usize,
    refused_settling: usize,
    deaths: usize,
    refused_full: usize,
}

/// Where every dino is: live in a world, or listed in somebody's book.
fn assert_one_place(disk: &MemDisk, maps: &[Map; 3], originals: &BTreeMap<u64, Vec<u8>>, died: &BTreeSet<u64>, when: &str) {
    let reader = Vault { disk, map: "reader", boot: "reader" };
    let listed: Vec<_> = [1, 2].iter().flat_map(|&o| reader.book(o)).collect();
    for (&id, bytes) in originals {
        let live: Vec<&Vec<u8>> = maps.iter().filter_map(|m| m.live.get(&id)).collect();
        assert!(live.iter().all(|&b| b == bytes), "{when}: dino {id} changed");
        let books = listed.iter().filter(|s| s.spell_id == id).count();
        let places = live.len() + books;
        // A dino that died may stay dead, or come back with a rolled-back world; never twice.
        let ok = if died.contains(&id) { places <= 1 } else { places == 1 };
        assert!(ok, "{when}: dino {id} is live {} times and booked {books} times", live.len());
        for spell in listed.iter().filter(|s| s.spell_id == id) {
            assert!(reader.known(spell.owner, id).is_some(), "{when}: dino {id} is carried but not remembered");
            assert_eq!(disk.read(&format!("d/{}", spell.data_file)).as_ref(), Some(bytes), "{when}: saved bytes of {id}");
        }
    }
}

#[test]
fn crashes_anywhere_never_lose_or_duplicate_a_dino() {
    let originals: BTreeMap<u64, Vec<u8>> = creatures().iter().map(|d| (d.dino_key(), serde_json::to_vec(d).unwrap())).collect();
    let mut seen = Seen::default();
    for seed in 1..=100u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let disk = MemDisk::default();
        let mut maps = [Map::new("island"), Map::new("gen2"), Map::new("ragnarok")];
        maps[0].live = originals.clone();
        maps[0].save(1);
        // Two tribemates, each on some map.
        let mut at = [0usize, 0];
        let mut died = BTreeSet::new();
        let mut now = 1_000u64;
        for step in 0..400 {
            now += 1 + rng.pick(40) as u64;
            let who = rng.pick(2);
            let (owner, m) = (who as u64 + 1, at[who]);
            let arm = (rng.pick(3) == 0).then(|| rng.pick(8));
            let outcome = match rng.pick(16) {
                0..=3 => {
                    let ids: Vec<u64> = maps[m].live.keys().copied().collect();
                    ids.get(rng.pick(ids.len())).map(|&id| {
                        disk.fuse.0.set(arm);
                        catch_unwind(AssertUnwindSafe(|| match maps[m].capture(&disk, owner, id, now) {
                            Ok(()) => seen.captures += 1,
                            Err(Refusal::Full) => seen.refused_full += 1,
                            Err(e) => panic!("capture refused: {e:?}"),
                        }))
                    })
                }
                4..=7 => {
                    let book = Vault { disk: &disk, map: "reader", boot: "reader" }.book(owner);
                    book.get(rng.pick(book.len())).map(|spell| {
                        let refuse = rng.pick(10) == 0;
                        disk.fuse.0.set(arm);
                        catch_unwind(AssertUnwindSafe(|| match maps[m].cast(&disk, owner, spell.spell_id, now, refuse) {
                            Ok(()) => seen.casts += 1,
                            Err(Refusal::Settling(_)) => seen.refused_settling += 1,
                            Err(_) => {}
                        }))
                    })
                }
                8 => {
                    let map = rng.pick(3);
                    maps[map].save(now);
                    None
                }
                9 | 10 => {
                    let map = rng.pick(3);
                    disk.fuse.0.set(arm);
                    let run = catch_unwind(AssertUnwindSafe(|| maps[map].settle(&disk)));
                    disk.fuse.0.set(None);
                    if run.is_err() {
                        maps[map].crash(&disk);
                        seen.mid_operation_crashes += 1;
                    }
                    None
                }
                11 => {
                    let map = rng.pick(3);
                    // Sometimes the next boot dies too, halfway through settling the books.
                    disk.fuse.0.set(None);
                    maps[map].live = maps[map].saved.clone();
                    maps[map].boot += 1;
                    disk.fuse.0.set(arm);
                    if catch_unwind(AssertUnwindSafe(|| maps[map].recover(&disk))).is_err() {
                        seen.crashes_while_recovering += 1;
                        maps[map].crash(&disk);
                    }
                    disk.fuse.0.set(None);
                    None
                }
                12 => {
                    // A live code reload: same world, same process.
                    let map = rng.pick(3);
                    maps[map].recover(&disk);
                    None
                }
                13 => {
                    at[who] = rng.pick(3);
                    None
                }
                14 => {
                    let ids: Vec<u64> = maps[m].live.keys().copied().collect();
                    if rng.pick(4) == 0
                        && let Some(&id) = ids.get(rng.pick(ids.len()))
                    {
                        maps[m].live.remove(&id);
                        died.insert(id);
                        seen.deaths += 1;
                    }
                    None
                }
                _ => {
                    // Clean restart: the shutdown saves the world first.
                    let map = rng.pick(3);
                    maps[map].save(now);
                    maps[map].crash(&disk);
                    None
                }
            };
            disk.fuse.0.set(None);
            if matches!(outcome, Some(Err(_))) {
                seen.mid_operation_crashes += 1;
                maps[m].crash(&disk);
            }
            assert_one_place(&disk, &maps, &originals, &died, &format!("seed {seed} step {step}"));
        }
    }
    assert!(
        seen.mid_operation_crashes > 1_000 && seen.crashes_while_recovering > 10 && seen.casts > 1_000 && seen.captures > 1_000 && seen.refused_settling > 100 && seen.deaths > 100 && seen.refused_full > 100,
        "the run did not exercise the hard cases: {seen:?}"
    );
}

#[test]
fn the_real_folder_keeps_a_book_across_processes() {
    let root = std::env::temp_dir().join(format!("spellbook-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dino = creatures().remove(0);
    let id = dino.dino_key();
    let disk = Folder(root.clone());
    let first = Vault { disk: &disk, map: "island", boot: "a" };
    first.store(7, dino, b"engine bytes", 100, SLOTS, || Ok(())).unwrap();
    let next = Vault { disk: &disk, map: "island", boot: "b" };
    assert!(next.recover(|_| false, |_| None).is_empty());
    let spell = next.get(7, id).unwrap();
    let mut got = Vec::new();
    next.summon(7, id, 200, |_, bytes| {
        got = bytes.to_vec();
        Ok(())
    })
    .unwrap();
    assert_eq!(got, b"engine bytes");
    assert!(next.settle(id, |_| false, |_| None), "still waits for a save");
    assert!(!next.settle(id, |_| true, |_| None));
    assert!(next.get(7, id).is_none() && disk.read(&format!("d/{}", spell.data_file)).is_none());
    assert_eq!(disk.read(&format!("released/{id}.bin")).as_deref(), Some(&b"engine bytes"[..]));
    let _ = std::fs::remove_dir_all(&root);
}

fn saved(paint: Option<Paint>) -> Option<SavedDino> {
    Some(SavedDino { map: "island".into(), world_time: 50.0, at: [0.0; 3], parts: Vec::new(), followers: Vec::new(), paint })
}

#[test]
fn a_painted_dinos_picture_is_in_the_book_once_the_map_has_saved_it() {
    let disk = MemDisk::default();
    let paint = Paint { id: 77, revision: 3 };
    let dino = DinoSnapshot { saved: saved(Some(paint)), ..creatures().remove(0) };
    let id = dino.dino_key();
    let island = Vault { disk: &disk, map: "island", boot: "a" };
    let picture = |p: Paint| (p == paint).then(|| b"stripes".to_vec());
    island.store(7, dino, b"engine bytes", 100, SLOTS, || Ok(())).unwrap();
    assert!(island.known(7, id).unwrap().dino.saved.is_none(), "what is learned of a dino does not need it");
    assert!(island.settle(id, |_| false, picture));
    assert!(island.painting(id).is_none());
    assert!(!island.settle(id, |_| true, picture));
    let ragnarok = Vault { disk: &disk, map: "ragnarok", boot: "b" };
    assert_eq!(ragnarok.painting(id).as_deref(), Some(&b"stripes"[..]));
    ragnarok.summon(7, id, 200, |_, _| Ok(())).unwrap();
    assert!(!ragnarok.settle(id, |_| true, |_| None));
    assert!(ragnarok.painting(id).is_none(), "it is the other map's now");
}

#[test]
fn a_dino_placed_before_the_one_it_followed_follows_it_later() {
    let disk = MemDisk::default();
    let leader = DinoSnapshot { saved: saved(None), ..creatures().remove(0) };
    let id = leader.dino_key();
    let island = Vault { disk: &disk, map: "island", boot: "a" };
    island.store(7, leader, b"engine bytes", 100, SLOTS, || Ok(())).unwrap();
    island.will_follow(id, 5);
    island.will_follow(id, 5);
    island.will_follow(12_345, 5);
    assert_eq!(island.get(7, id).unwrap().dino.saved.unwrap().followers, [5]);
}

#[test]
fn passive_progress_is_off_when_its_rates_are_zero() {
    let rules = RulesSettings { passive_xp_mult: 0.0, passive_hp_mult: 0.0, passive_stam_mult: 0.0, passive_torpor_mult: 0.0, ..RulesSettings::default() };
    let mut dino = creatures().remove(1);
    let before = dino.clone();
    super::prepare_for_summon(&mut dino, 10_000, &rules);
    assert!(super::diff_snapshots(&before, &dino).is_empty());
}

#[test]
fn a_placed_dino_waits_to_mate_only_as_long_as_it_had_left() {
    use super::{mating_time, prepare_for_summon};
    assert_eq!(mating_time(0, 1_000, 50.0), 0.0, "ready when stored");
    assert_eq!(mating_time(900, 1_000, 50.0), 0.0, "ready since");
    assert_eq!(mating_time(1_600, 1_000, 50.0), 650.0);
    // A wait that stands still in the book is all still there when the dino comes out.
    let mut rules = ark_contracts::spell_book::RulesSettings::default();
    rules.mating_cooldown_ticks_in_book = false;
    let mut dino = creatures().remove(0);
    (dino.captured_unix_s, dino.mating_ready_unix_s) = (1_000, 1_600);
    prepare_for_summon(&mut dino, 9_000, &rules);
    assert_eq!(mating_time(dino.mating_ready_unix_s, 9_000, 50.0), 650.0);
}
