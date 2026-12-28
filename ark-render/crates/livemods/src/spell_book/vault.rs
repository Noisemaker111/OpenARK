//! The books on disk. A dino being carried has one record, `d/<dino id>.json`, with the engine's
//! save bytes beside it, and an empty `p<owner>/<dino id>` naming whose book to look in. One record
//! per dino, not per owner: a tribemate taking the same dino replaces the record instead of adding a
//! second. Every dino a survivor has discovered is remembered apart, `k<owner>/<dino id>.json`,
//! wherever it is now.
//!
//! A crash rolls a map's world back to its last save, but not these files. So a record stays marked
//! with the map and process that changed the world until a world save lands, and the next process
//! settles every marked record against the world it loaded. Each write replaces one whole file, in
//! an order where stopping between any two leaves every dino in exactly one place after that.

use ark_contracts::dino_books::Study;
use ark_contracts::spell_book::{DinoSnapshot, Paint, SpellState, StoredSpell};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub trait Disk {
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    /// Replaces `path` whole, and durably before returning.
    fn write(&self, path: &str, body: &[u8]) -> Result<(), String>;
    fn remove(&self, path: &str);
    /// Names directly inside `dir` (`""` = the root), sorted.
    fn list(&self, dir: &str) -> Vec<String>;
}

pub struct Folder(pub PathBuf);

impl Disk for Folder {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(self.0.join(path)).ok()
    }

    fn write(&self, path: &str, body: &[u8]) -> Result<(), String> {
        let to = self.0.join(path);
        let dir = to.parent().ok_or("no parent folder")?;
        let tmp = to.with_extension(format!("tmp{}", std::process::id()));
        let replace = || -> std::io::Result<()> {
            std::fs::create_dir_all(dir)?;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(body)?;
            file.sync_all()?;
            std::fs::rename(&tmp, &to)?;
            std::fs::File::open(dir)?.sync_all()
        };
        replace().map_err(|e| format!("write {}: {e}", to.display()))
    }

    fn remove(&self, path: &str) {
        let _ = std::fs::remove_file(self.0.join(path));
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.0.join(dir)) else { return Vec::new() };
        let mut names: Vec<String> = entries.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
        names.sort();
        names
    }
}

/// A dino this survivor has discovered, as it was last seen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Known {
    pub favorite: bool,
    pub discovered_unix_s: u64,
    pub dino: DinoSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    NoSuchSpell,
    /// Every slot of the book is taken.
    Full,
    AlreadyOut,
    /// Stored on this other map, which has not saved its world since.
    Settling(String),
    /// The world refused its half; the record is as it was.
    World(String),
    Disk(String),
}

impl Refusal {
    pub fn message(&self) -> String {
        match self {
            Self::NoSuchSpell => "That dino is not in your book".into(),
            Self::Full => "Clear a slot in your dino book".into(),
            Self::AlreadyOut => "That dino is already out".into(),
            Self::Settling(map) => format!("Still settling on {map}: it unlocks after that map's next save"),
            Self::World(why) => format!("Dino Book: {why}"),
            Self::Disk(why) => format!("Dino Book could not save: {why}"),
        }
    }
}

/// One server process's view of the books.
pub struct Vault<'a, D: Disk> {
    pub disk: &'a D,
    pub map: &'a str,
    /// Names this server process: a different one has reloaded the world from its last save.
    pub boot: &'a str,
}

fn record_path(id: u64) -> String {
    format!("d/{id}.json")
}

fn marker_path(owner: u64, id: u64) -> String {
    format!("p{owner}/{id}")
}

fn known_path(owner: u64, id: u64) -> String {
    format!("k{owner}/{id}.json")
}

/// That `who` (`p<survivor>` or `t<tribe>`) has learned or tamed a dino of this class.
fn kind_path(who: &str, class: &str) -> String {
    format!("kinds/{who}/{class}")
}

/// What is painted on a stored dino, as the map kept it.
fn painting_path(id: u64) -> String {
    format!("d/{id}.pnt")
}

/// What any of a tribe has learned.
fn tribe_path(team: i32, id: u64) -> String {
    format!("t{team}/{id}.json")
}

impl<D: Disk> Vault<'_, D> {
    fn record(&self, id: u64) -> Option<StoredSpell> {
        let path = record_path(id);
        let body = self.disk.read(&path)?;
        match serde_json::from_slice(&body) {
            Ok(spell) => Some(spell),
            Err(e) => {
                // Left in place for an admin: an unreadable record is never deleted.
                eprintln!("spellbook: {path} unreadable: {e}");
                None
            }
        }
    }

    pub fn get(&self, owner: u64, id: u64) -> Option<StoredSpell> {
        self.record(id).filter(|s| s.owner == owner)
    }

    /// What the owner is carrying: every record of theirs whose dino is not out in a world.
    pub fn book(&self, owner: u64) -> Vec<StoredSpell> {
        self.disk
            .list(&format!("p{owner}"))
            .iter()
            .filter_map(|name| self.get(owner, name.parse().ok()?))
            .filter(|s| !matches!(s.state, SpellState::Summoned { .. }))
            .collect()
    }

    fn put(&self, spell: &StoredSpell) -> Result<(), Refusal> {
        let body = serde_json::to_vec(spell).map_err(|e| Refusal::Disk(e.to_string()))?;
        self.disk.write(&record_path(spell.spell_id), &body).map_err(Refusal::Disk)
    }

    fn mine(&self, at_unix_s: u64, captured: bool) -> SpellState {
        let (map, boot) = (self.map.to_string(), self.boot.to_string());
        if captured {
            SpellState::Captured { map, boot, at_unix_s }
        } else {
            SpellState::Summoned { map, boot, at_unix_s }
        }
    }

    pub fn known(&self, owner: u64, id: u64) -> Option<Known> {
        let path = known_path(owner, id);
        let body = self.disk.read(&path)?;
        serde_json::from_slice(&body).map_err(|e| eprintln!("spellbook: {path} unreadable: {e}")).ok()
    }

    pub fn known_all(&self, owner: u64) -> Vec<Known> {
        self.disk
            .list(&format!("k{owner}"))
            .iter()
            .filter_map(|name| self.known(owner, name.strip_suffix(".json")?.parse().ok()?))
            .collect()
    }

    /// What `owner`, or a tribe mate in `team`, has learned of dino `id`.
    pub fn learned(&self, owner: u64, team: i32, id: u64) -> Option<Known> {
        self.known(owner, id).or_else(|| {
            let path = tribe_path(team, id);
            let body = self.disk.read(&path)?;
            serde_json::from_slice(&body).map_err(|e| eprintln!("spellbook: {path} unreadable: {e}")).ok()
        })
    }

    /// Every dino `owner` or a tribe mate in `team` has learned, each once.
    pub fn learned_all(&self, owner: u64, team: i32) -> Vec<Known> {
        let mut all = self.known_all(owner);
        let mine: std::collections::HashSet<u64> = all.iter().map(|k| k.dino.dino_key()).collect();
        let tribe = self.disk.list(&format!("t{team}"));
        let theirs = tribe.iter().filter_map(|name| name.strip_suffix(".json")?.parse::<u64>().ok()).filter(|id| !mine.contains(id));
        all.extend(theirs.filter_map(|id| self.learned(owner, team, id)));
        all
    }

    /// Whether `owner` or their tribe `team` has learned or tamed any dino of `class`.
    pub fn kind_known(&self, owner: u64, team: i32, class: &str) -> bool {
        self.disk.read(&kind_path(&format!("p{owner}"), class)).is_some() || self.disk.read(&kind_path(&format!("t{team}"), class)).is_some()
    }

    /// Remembers that `who` knows `class`.
    pub fn keep_kind(&self, who: &str, class: &str) -> Result<(), Refusal> {
        let path = kind_path(who, class);
        if self.disk.read(&path).is_some() {
            return Ok(());
        }
        self.disk.write(&path, b"").map_err(Refusal::Disk)
    }

    /// Keeps what was read of the living dino `id`.
    pub fn keep_study(&self, id: u64, study: &Study) -> Result<(), Refusal> {
        let body = serde_json::to_vec(study).map_err(|e| Refusal::Disk(e.to_string()))?;
        self.disk.write(&format!("study/{id}.json"), &body).map_err(Refusal::Disk)
    }

    pub fn study(&self, id: u64) -> Option<Study> {
        let path = format!("study/{id}.json");
        let body = self.disk.read(&path)?;
        serde_json::from_slice(&body).map_err(|e| eprintln!("spellbook: {path} unreadable: {e}")).ok()
    }

    /// Learns `dino` for `owner` and, when they are in a tribe, for the tribe.
    pub fn learn(&self, owner: u64, team: i32, dino: &DinoSnapshot, now: u64) -> Result<(), Refusal> {
        self.discover(owner, dino, now)?;
        self.keep_kind(&format!("p{owner}"), &dino.species_class)?;
        if u32::try_from(team).is_ok_and(|t| t >= ark_server_abi::offsets::WILD_TEAM_MAX as u32) {
            let id = dino.dino_key();
            let known = self.known(owner, id).ok_or(Refusal::Disk("just written and not there".into()))?;
            let body = serde_json::to_vec(&known).map_err(|e| Refusal::Disk(e.to_string()))?;
            self.disk.write(&tribe_path(team, id), &body).map_err(Refusal::Disk)?;
            self.keep_kind(&format!("t{team}"), &dino.species_class)?;
        }
        Ok(())
    }

    /// Remembers `dino` as discovered by `owner`, or refreshes what is remembered of it.
    pub fn discover(&self, owner: u64, dino: &DinoSnapshot, now: u64) -> Result<(), Refusal> {
        let id = dino.dino_key();
        if id == 0 {
            return Err(Refusal::World("this dino cannot be discovered".into()));
        }
        let before = self.known(owner, id);
        let known = Known {
            favorite: before.as_ref().is_some_and(|k| k.favorite),
            discovered_unix_s: before.map_or(now, |k| k.discovered_unix_s),
            dino: DinoSnapshot { saved: None, ..dino.clone() },
        };
        let body = serde_json::to_vec(&known).map_err(|e| Refusal::Disk(e.to_string()))?;
        self.disk.write(&known_path(owner, id), &body).map_err(Refusal::Disk)
    }

    /// Takes a live dino into one of the `slots` of `owner`'s book. The record is on disk before
    /// `destroy` removes the actor; a `destroy` that fails puts the book back as it was, and leaves
    /// the record it was writing, items and all, as `refused/<dino id>.json`.
    pub fn store(
        &self,
        owner: u64,
        dino: DinoSnapshot,
        data: &[u8],
        now: u64,
        slots: usize,
        destroy: impl FnOnce() -> Result<(), String>,
    ) -> Result<u64, Refusal> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = dino.dino_key();
        if id == 0 || data.is_empty() {
            return Err(Refusal::World("this dino cannot be stored".into()));
        }
        if self.book(owner).iter().filter(|s| s.spell_id != id).count() >= slots {
            return Err(Refusal::Full);
        }
        self.discover(owner, &dino, now)?;
        let before = self.disk.read(&record_path(id));
        let data_file = format!("{id}-{now}-{}-{}.bin", self.map, SEQ.fetch_add(1, Ordering::Relaxed));
        let data_path = format!("d/{data_file}");
        self.disk.write(&data_path, data).map_err(Refusal::Disk)?;
        self.disk.write(&marker_path(owner, id), &[]).map_err(Refusal::Disk)?;
        self.put(&StoredSpell { spell_id: id, owner, state: self.mine(now, true), data_file, dino })?;
        if let Err(why) = destroy() {
            if let Some(attempt) = self.disk.read(&record_path(id))
                && let Err(e) = self.disk.write(&format!("refused/{id}.json"), &attempt)
            {
                eprintln!("spellbook: {e}");
            }
            self.restore(id, before);
            self.disk.remove(&data_path);
            return Err(Refusal::World(why));
        }
        Ok(id)
    }

    /// Puts a stored dino back into the world. The record says so before `spawn` runs; a `spawn`
    /// that fails puts the book back as it was.
    pub fn summon(
        &self,
        owner: u64,
        id: u64,
        now: u64,
        spawn: impl FnOnce(&StoredSpell, &[u8]) -> Result<(), String>,
    ) -> Result<StoredSpell, Refusal> {
        let before = self.disk.read(&record_path(id));
        let spell = self.get(owner, id).ok_or(Refusal::NoSuchSpell)?;
        match &spell.state {
            SpellState::Summoned { .. } => return Err(Refusal::AlreadyOut),
            SpellState::Captured { map, .. } if map != self.map => return Err(Refusal::Settling(map.clone())),
            _ => {}
        }
        let data = self.disk.read(&format!("d/{}", spell.data_file)).ok_or_else(|| Refusal::Disk("saved dino is missing".into()))?;
        self.put(&StoredSpell { state: self.mine(now, false), ..spell.clone() })?;
        if let Err(why) = spawn(&spell, &data) {
            self.restore(id, before);
            return Err(Refusal::World(why));
        }
        Ok(spell)
    }

    fn keep_painting(&self, spell: &StoredSpell, picture_of: impl Fn(Paint) -> Option<Vec<u8>>) {
        if let Some(picture) = spell.dino.saved.as_ref().and_then(|s| s.paint).and_then(picture_of)
            && let Err(e) = self.disk.write(&painting_path(spell.spell_id), &picture)
        {
            eprintln!("spellbook: what is painted on {} is not in the book: {e}", spell.spell_id);
        }
    }

    /// The picture of stored dino `id`.
    pub fn painting(&self, id: u64) -> Option<Vec<u8>> {
        self.disk.read(&painting_path(id))
    }

    /// `follower` was following `leader`, which is in a book itself: it will again once that one is placed.
    pub fn will_follow(&self, leader: u64, follower: u64) {
        let Some(mut spell) = self.record(leader).filter(|s| !matches!(s.state, SpellState::Summoned { .. })) else { return };
        let Some(saved) = &mut spell.dino.saved else { return };
        if !saved.followers.contains(&follower) {
            saved.followers.push(follower);
            if let Err(e) = self.put(&spell) {
                eprintln!("spellbook: {}", e.message());
            }
        }
    }

    fn restore(&self, id: u64, before: Option<Vec<u8>>) {
        let path = record_path(id);
        match before {
            Some(body) => {
                if let Err(e) = self.disk.write(&path, &body) {
                    eprintln!("spellbook: {e}");
                }
            }
            None => self.disk.remove(&path),
        }
    }

    pub fn toggle_favorite(&self, owner: u64, id: u64) -> Result<(), Refusal> {
        let mut known = self.known(owner, id).ok_or(Refusal::NoSuchSpell)?;
        known.favorite = !known.favorite;
        let body = serde_json::to_vec(&known).map_err(|e| Refusal::Disk(e.to_string()))?;
        self.disk.write(&known_path(owner, id), &body).map_err(Refusal::Disk)
    }

    /// The world durably holds the dino: the record leaves the book, kept as the admin's copy.
    fn retire(&self, spell: &StoredSpell) {
        let id = spell.spell_id;
        if let Some(data) = self.disk.read(&format!("d/{}", spell.data_file))
            && let Ok(record) = serde_json::to_vec(spell)
        {
            let copy = self
                .disk
                .write(&format!("released/{id}.bin"), &data)
                .and_then(|()| self.disk.write(&format!("released/{id}.json"), &record));
            if let Err(e) = copy {
                eprintln!("spellbook: {e}");
                return;
            }
        }
        self.disk.remove(&record_path(id));
        self.disk.remove(&painting_path(id));
        self.disk.remove(&marker_path(spell.owner, id));
        for name in self.disk.list("d") {
            if name.ends_with(".bin") && name.starts_with(&format!("{id}-")) {
                self.disk.remove(&format!("d/{name}"));
            }
        }
    }

    /// Settles one record of this process once `saved_after(at)` says the world has been saved
    /// since the change. `true` while it still waits.
    /// Its picture, which `picture_of` finds among the map's, goes in the book with it then.
    pub fn settle(&self, id: u64, saved_after: impl Fn(u64) -> bool, picture_of: impl Fn(Paint) -> Option<Vec<u8>>) -> bool {
        let Some(mut spell) = self.record(id) else { return false };
        match &spell.state {
            SpellState::Captured { map, boot, at_unix_s } if map == self.map && boot == self.boot => {
                if !saved_after(*at_unix_s) {
                    return true;
                }
                self.keep_painting(&spell, picture_of);
                spell.state = SpellState::Stored;
                self.put(&spell).is_err()
            }
            SpellState::Summoned { map, boot, at_unix_s } if map == self.map && boot == self.boot => {
                if !saved_after(*at_unix_s) {
                    return true;
                }
                self.retire(&spell);
                false
            }
            _ => false,
        }
    }

    /// Run once the world is loaded. Records an earlier process of this map left marked are settled
    /// against that world: a dino in it wins over its record, a dino missing from it stays in the
    /// book. Returns this process's own marked records (a live code reload keeps the world).
    pub fn recover(&self, world_has: impl Fn(u64) -> bool, picture_of: impl Fn(Paint) -> Option<Vec<u8>>) -> Vec<u64> {
        let mut waiting = Vec::new();
        for name in self.disk.list("d") {
            let Some(mut spell) = name.strip_suffix(".json").and_then(|id| self.record(id.parse().ok()?)) else { continue };
            let (SpellState::Captured { map, boot, .. } | SpellState::Summoned { map, boot, .. }) = &spell.state else {
                continue;
            };
            if map != self.map {
                continue;
            }
            if boot == self.boot {
                waiting.push(spell.spell_id);
            } else if world_has(spell.spell_id) {
                eprintln!("spellbook: {} is in the loaded world; taken out of p{}'s book", spell.spell_id, spell.owner);
                self.retire(&spell);
            } else {
                self.keep_painting(&spell, &picture_of);
                spell.state = SpellState::Stored;
                if let Err(e) = self.put(&spell) {
                    eprintln!("spellbook: {}", e.message());
                }
            }
        }
        waiting
    }
}
