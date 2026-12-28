//! Game-thread Linux server half of Spell Book (`ark-render/crates/livemods/src/spell_book`).
//!
//! - Watches `spell-book.json` live via `DirWatch` (defaults to `enabled: false` on trunk).
//! - Stores a dino as the engine's own cryopod bytes (`ark_server_abi::dino_data`) in the cluster's
//!   shared folder, and settles those files against the loaded world after a restart (`vault.rs`).
//! - Handles `arkmods spellbook <take|cast|list|fav>` from capable clients. `take` discovers a dino
//!   the first time (a clock this side runs) and afterwards moves it into one of the book's slots.
//!   The book is always the sender's own.
//! - Broadcasts `spellbook fx ...` to every nearby capable player when a dino is taken or deployed.

use super::kept;
use super::pack::{self, Pack};
use super::vault::{Folder, Refusal, Vault};
use super::{
    CaptureCandidate, Discovery, ReleaseCheck, authorize_capture, authorize_release, discover_secs, prepare_for_summon,
    facts_of, facts_with, KNOWN_KIND_SECS, mating_time, study, to_wire_summary,
};
use crate::players::{self, Player};
use ark_contracts::dino_books::{Study, discover_time, lines};
use ark_contracts::dino_motion::{CastAction, CastShowEvent, DEPLOY_APPEAR_MS, RECLAIM_VANISH_MS};
use ark_contracts::spell_book::{
    BOOK_DISPLAY_NAMES, BOOK_ENGRAM_CLASSES, BOOK_ITEM_CLASSES, DEPLOY_SEAL_RADIUS_UU, DinoBehavior, DinoSnapshot, FLAG_FAVORITE,
    FLAG_IN_BOOK, ItemSlotKind, Paint, SETTINGS_FILE, SpellBookSettings, StoredItem, VAULT_DIR, VERB, WireAimRune,
    encode_aim, encode_card, encode_held, encode_config, encode_discover_show, encode_list_chunks, encode_list_del, encode_list_reset_tier,
    encode_result, encode_show, is_shiny_markers, stage_for_level, variant_code_for_class,
};
use ark_server_abi::dino_data::{self, DinoData, SpawnError};
use ark_server_abi::dino_items;
use ark_server_abi::engrams::set_engram_override;
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{ReflectValue, call_ufunc, get_prop_by_path};
use ark_server_abi::ue::{WeakPtr, is_canonical_ptr, is_valid_uobj, weak_get, write_ue_fstring};
use ark_server_abi::watch::Changed;
use ark_server_abi::world::{
    world_time_seconds,
    actor_location_arr, actor_location_yaw, class_cdo, for_each_actor_while, game_world, get_world_from_actor,
    load_class, object_asset_path,
};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HELD_INTERVAL: Duration = Duration::from_secs(1);
const ENGRAM_INTERVAL: Duration = Duration::from_secs(5);
const FX_BROADCAST_RADIUS_UU: f32 = 25_000.0;

const DISCOVER_STEP: Duration = Duration::from_millis(200);
const DISCOVER_SEND: Duration = Duration::from_millis(500);
const AIM_RELAY_INTERVAL: Duration = Duration::from_millis(120);
const BOOK_ENGRAM_LEVELS: [i32; 3] = [25, 55, 85];
const BOOK_ENGRAM_POINTS: [i32; 3] = [12, 24, 40];

/// How often the world's tames are gone over for kinds newly tamed.
const KIND_SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const SETTLE_INTERVAL: Duration = Duration::from_secs(10);
/// A world file this much newer than a change holds it: a save already being written when the
/// change happened finishes within seconds.
const SAVE_MARGIN: Duration = Duration::from_secs(30);

/// The books of this map, open once the world is loaded.
struct Books {
    disk: Folder,
    map: String,
    boot: String,
    /// The map's `.ark`, whose timestamp says when the world was last saved.
    save_file: PathBuf,
    /// Records waiting for that save.
    waiting: Vec<u64>,
    settled_at: Instant,
}

impl Books {
    fn vault(&self) -> Vault<'_, Folder> {
        Vault { disk: &self.disk, map: &self.map, boot: &self.boot }
    }

    fn open(dir: &Path, cfg: &SpellBookSettings, world: usize, boot_done: bool) -> Books {
        let shared = cfg.rules.share_across_cluster.then(|| command_line_value("ClusterDirOverride")).flatten();
        let root = shared.map_or_else(|| dir.join(VAULT_DIR), |cluster| Path::new(&cluster).join(VAULT_DIR));
        let saved = std::env::current_exe().ok().and_then(|exe| exe.ancestors().nth(3).map(|g| g.join("Saved")));
        let folder = save_folder(&String::from_utf8_lossy(&std::fs::read("/proc/self/cmdline").unwrap_or_default()));
        let save_file = saved.unwrap_or_default().join(folder).join(format!("{}.ark", reflect::obj_name(world)));
        if !save_file.is_file() {
            eprintln!("spellbook: no world file at {} yet; books settle after a restart", save_file.display());
        }
        let map = ark_contracts::paths::map_name(Some(dir));
        let mut books = Books { disk: Folder(root), map, boot: boot_id(), save_file, waiting: Vec::new(), settled_at: Instant::now() };
        let alive = collect_live_dino_keys(world, boot_done);
        if !boot_done {
            books.waiting = books.vault().recover(|key| alive.contains(&key), |p| picture(&books.save_file, p));
        }
        books
    }

    fn settle(&mut self) {
        if self.waiting.is_empty() || self.settled_at.elapsed() < SETTLE_INTERVAL {
            return;
        }
        self.settled_at = Instant::now();
        let written = std::fs::metadata(&self.save_file).and_then(|m| m.modified()).ok();
        let saved_after = |at: u64| written.is_some_and(|w| w > UNIX_EPOCH + Duration::from_secs(at) + SAVE_MARGIN);
        let vault = Vault { disk: &self.disk, map: &self.map, boot: &self.boot };
        self.waiting.retain(|&id| {
            // The world's save wrote the dino's picture with it. Another map has no such file.
            vault.settle(id, saved_after, |p| picture(&self.save_file, p))
        });
    }

    /// What a dino just placed is to be painted with. On another map than the one it was stored on, its picture is
    /// first put among that map's own, under another number if that one is taken.
    fn bring_paint(&self, dino: u64, paint: Paint, same_map: bool) -> Result<Paint, String> {
        if same_map {
            return Ok(paint);
        }
        let Some(picture) = self.vault().painting(dino) else {
            // Never painted: the game numbers a painting before there is one.
            return Ok(paint);
        };
        put_picture(&self.save_file, &picture, paint)
    }
}

/// `UPaintingCache::GetNewSaveDir`: where the map that saves to `save_file` keeps the picture of that number.
fn painting_file(save_file: &Path, id: i32) -> PathBuf {
    let (folder, world) = (save_file.parent().unwrap_or(Path::new("")), save_file.file_stem().unwrap_or_default());
    folder.join("ServerPaintingsCache").join(world).join(format!("{id}.pnt"))
}

/// Puts `picture` among the map's own. The answer is the number it has there: another when that one is taken.
fn put_picture(save_file: &Path, picture: &[u8], mut paint: Paint) -> Result<Paint, String> {
    loop {
        let path = painting_file(save_file, paint.id);
        match std::fs::read(&path) {
            Ok(there) if there == picture => return Ok(paint),
            Ok(_) => paint.id = (i64::from(paint.id) * 48_271 % 2_147_483_647) as i32,
            Err(_) => {
                let dir = path.parent().ok_or("no folder for paintings")?;
                std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, picture)).map_err(|e| format!("{}: {e}", path.display()))?;
                return Ok(paint);
            }
        }
    }
}

fn picture(save_file: &Path, paint: Paint) -> Option<Vec<u8>> {
    std::fs::read(painting_file(save_file, paint.id)).ok()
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
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let started = stat.rsplit(')').next().and_then(|rest| rest.split_whitespace().nth(19)).unwrap_or("0");
    format!("{}-{started}", std::process::id())
}

/// A discovery in progress: the clock, the dino it is watching, and its motion show id.
struct Finding {
    clock: Discovery,
    dino: usize,
    paused: bool,
    stepped_at: Instant,
    sent_at: Instant,
    show_id: u64,
    seed: u64,
    species_class: String,
    level: u16,
    is_shiny: bool,
    radius_uu: f32,
    tier: u8,
    at: [f32; 3],
}

enum PendingKind {
    /// A ping's quick reading of a dino.
    Scan {
        dino: usize,
        dk: u64,
    },
    Reclaim {
        dino: usize,
        dk: u64,
        slots: usize,
        tier: u8,
    },
    Deploy {
        spell_id: u64,
        pos: [f32; 3],
        yaw: f32,
    },
}

struct PendingCast {
    due: Instant,
    show_id: u64,
    base_show: CastShowEvent,
    kind: PendingKind,
}

#[derive(Default)]
struct Live {
    loaded: bool,
    boot_done: bool,
    cfg: SpellBookSettings,
    books: Option<Books>,
    next_cast_id: u64,
    last_cast: HashMap<Player, Instant>,
    last_aim: HashMap<Player, Instant>,
    engram_at: Option<Instant>,
    held_at: Option<Instant>,
    kinds_at: Option<Instant>,
    discovering: HashMap<Player, Finding>,
    pending_casts: HashMap<Player, PendingCast>,
    reserved_deploy: HashSet<u64>,
}

thread_local! {
    static LIVE: RefCell<Live> = RefCell::new(Live::default());
}

fn now_unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn load_settings(dir: &Path) -> SpellBookSettings {
    match std::fs::read_to_string(dir.join(SETTINGS_FILE)) {
        Ok(s) => serde_json::from_str::<SpellBookSettings>(&s).unwrap_or_else(|e| {
            eprintln!("spellbook: {SETTINGS_FILE}: {e}; using defaults (off)");
            SpellBookSettings::default()
        }),
        Err(_) => SpellBookSettings::default(),
    }
}

pub(super) fn dino_key(a: usize) -> u64 {
    let id1 = u64::from(reflect::get::<u32>(a, "DinoID1").unwrap_or(0));
    let id2 = u64::from(reflect::get::<u32>(a, "DinoID2").unwrap_or(0));
    (id1 << 32) | id2
}

fn weak_valid(obj: usize, field: &'static str) -> bool {
    reflect::get::<WeakPtr>(obj, field).is_some_and(|w| unsafe { is_valid_uobj(weak_get(&w)) })
}

fn find_dino_by_key(world: usize, key: u64) -> Option<usize> {
    let mut found = None;
    for_each_actor_while(world, |a| {
        if unsafe { is_valid_uobj(a) } && reflect::is_a(a, "PrimalDinoCharacter") && dino_key(a) == key {
            found = Some(a);
            return false;
        }
        true
    });
    found
}

fn collect_live_dino_keys(world: usize, boot_done: bool) -> BTreeSet<u64> {
    let mut keys = BTreeSet::new();
    if !boot_done {
        for_each_actor_while(world, |a| {
            if unsafe { is_valid_uobj(a) }
                && reflect::is_a(a, "PrimalDinoCharacter")
                && reflect::get_bool(a, "bIsDead") != Some(true)
                && reflect::get_bool(a, "bPendingKillPending") != Some(true)
            {
                let k = dino_key(a);
                if k != 0 {
                    keys.insert(k);
                }
            }
            true
        });
    }
    keys
}

fn apply_engram_and_name(gm: usize, cfg: &SpellBookSettings) {
    if !cfg.enabled {
        return;
    }
    let gs = reflect::get::<usize>(gm, "GameState").filter(|&g| unsafe { is_valid_uobj(g) });
    for i in 0..3 {
        let eng = BOOK_ENGRAM_CLASSES[i];
        let lvl = BOOK_ENGRAM_LEVELS[i];
        let pts = BOOK_ENGRAM_POINTS[i];
        let _ = unsafe { set_engram_override(gm, eng, false, pts, lvl) };
        if let Some(gs) = gs {
            let _ = unsafe { set_engram_override(gs, eng, false, pts, lvl) };
        }
        let stem = BOOK_ITEM_CLASSES[i].trim_end_matches("_C");
        let item_cls = load_class(&format!("/Game/Mods/OpenARKSpellBook/{stem}.{}", BOOK_ITEM_CLASSES[i]))
            .or_else(|_| load_class(&format!("/Game/Mods/999000095/{stem}.{}", BOOK_ITEM_CLASSES[i])));
        if let Ok(item_cls) = item_cls {
            let cdo = class_cdo(item_cls);
            if is_canonical_ptr(cdo) {
                if let Some(off) = reflect::offset(cdo, "DescriptiveNameBase") {
                    if reflect::get_fstring(cdo, "DescriptiveNameBase").as_deref() != Some(BOOK_DISPLAY_NAMES[i]) {
                        let _ = unsafe { write_ue_fstring(cdo + off, BOOK_DISPLAY_NAMES[i]) };
                    }
                }
            }
        }
    }
    if let Some(gs) = gs {
        let _ = unsafe { set_engram_override(gm, &cfg.engram_class, false, cfg.engram_points, cfg.engram_level) };
        let _ = unsafe { set_engram_override(gs, &cfg.engram_class, false, cfg.engram_points, cfg.engram_level) };
    }
}

fn read_tarray_ptrs(obj: usize, field: &'static str) -> Vec<usize> {
    reflect::object_array(obj, field, 2048)
        .unwrap_or_default()
        .into_iter()
        .filter(|&p| unsafe { is_valid_uobj(p) })
        .collect()
}

/// A live dino's inventory. `destroy_at` is when a bag dropped from it goes.
struct Items {
    /// 0 for a creature without one: it has nothing to lose.
    inv: usize,
    /// `None` when the game mode says a bag would not last.
    destroy_at: Option<f64>,
}

impl Pack for Items {
    type Item = usize;
    fn worn(&self) -> Vec<usize> {
        dino_items::worn(self.inv)
    }
    fn carried(&self) -> Vec<usize> {
        dino_items::carried(self.inv)
    }
    fn can_drop(&self, item: usize) -> Result<bool, String> {
        dino_items::can_drop(item)
    }
    fn describe(&self, item: usize, worn: bool) -> StoredItem {
        let slot_kind = match reflect::get::<u8>(item, "MyEquipmentType").unwrap_or(0) {
            _ if !worn => ItemSlotKind::Inventory,
            8 => ItemSlotKind::Saddle,
            0 => ItemSlotKind::Helmet,
            9 => ItemSlotKind::Costume,
            _ => ItemSlotKind::Weapon,
        };
        StoredItem {
            class_path: object_asset_path(reflect::obj_class(item)).unwrap_or_else(|| reflect::class_name(item)),
            custom_name: reflect::get_fstring(item, "CustomItemName").unwrap_or_default(),
            quantity: reflect::get::<i32>(item, "ItemQuantity").unwrap_or(1).max(1) as u32,
            quality: reflect::get::<u8>(item, "ItemQualityIndex").unwrap_or(0),
            durability: reflect::get::<f32>(item, "ItemDurability").unwrap_or(0.0),
            armor: 0.0,
            damage: 0.0,
            slot_kind,
            skin_class: reflect::get::<usize>(item, "ItemSkinTemplate")
                .filter(|&p| unsafe { is_valid_uobj(p) })
                .and_then(object_asset_path),
            color_ids: reflect::get::<[i16; 6]>(item, "ItemColorID").unwrap_or([0; 6]).map(|c| c.clamp(0, 255) as u8),
            raw_b64: String::new(),
        }
    }
    fn bytes(&self, item: usize) -> Result<Vec<u8>, String> {
        dino_items::bytes(item)
    }
    fn take(&mut self, item: usize) -> bool {
        dino_items::take(self.inv, item)
    }
    fn drop_bag(&mut self) -> Result<(), String> {
        dino_items::drop_bag(self.inv, self.destroy_at.ok_or("this server's bags do not last; take its items out first")?)
    }
    fn give(&mut self, data: &[u8], worn: bool) -> Result<(), String> {
        dino_items::give(self.inv, data, worn)
    }
}

/// The dino's inventory, with a bag from it lasting as long as the one stock drops when a dino is
/// uploaded: 1800 s times the game mode's `UseCorpseLifeSpanMultiplier`.
fn items_of(gm: usize, world: usize, dino: usize) -> Items {
    let destroy_at = reflect::get::<f32>(gm, "UseCorpseLifeSpanMultiplier")
        .filter(|m| *m > 0.0)
        .map(|m| world_time_seconds(world) + 1800.0 * f64::from(m));
    Items { inv: dino_items::inventory(dino), destroy_at }
}

fn is_shiny_dino(dino: usize) -> bool {
    let class_name = reflect::class_name(dino);
    let buff_classes: Vec<String> = read_tarray_ptrs(dino, "Buffs").into_iter().map(reflect::class_name).collect();
    let buff_refs: Vec<&str> = buff_classes.iter().map(String::as_str).collect();
    let desc = reflect::get_fstring(dino, "DescriptiveName").unwrap_or_default();
    let tags = [desc.as_str()];
    is_shiny_markers(&buff_refs, &tags, &class_name)
}

fn snapshot_dino(dino: usize, gm: usize) -> DinoSnapshot {
    // Mating, taming and cuddles run on the world's clock, not the game state's.
    let world_now = world_time_seconds(world_of(gm));
    let cls = reflect::obj_class(dino);
    let species_class = reflect::class_name(dino);
    let species_path = object_asset_path(cls).unwrap_or_else(|| species_class.clone());
    let species_name = reflect::get_fstring(dino, "DescriptiveName")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::map_social::tames::short_species_name(&species_class));
    let tamed_name = reflect::get_fstring(dino, "TamedName").unwrap_or_default();
    let is_shiny = is_shiny_dino(dino);
    let sc = reflect::get::<usize>(dino, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) });
    let base_level = sc.and_then(|s| reflect::get::<i32>(s, "BaseCharacterLevel")).unwrap_or(1).max(1) as u16;
    let extra_level = sc.and_then(|s| reflect::get::<u16>(s, "ExtraCharacterLevel")).unwrap_or(0);
    let xp = sc.and_then(|s| reflect::get::<f32>(s, "ExperiencePoints")).unwrap_or(0.0);
    let imprint_quality = sc.and_then(|s| reflect::get::<f32>(s, "DinoImprintingQuality")).unwrap_or(0.0);
    let wild_u8 = sc.and_then(|s| reflect::get::<[u8; 12]>(s, "NumberOfLevelUpPointsApplied")).unwrap_or([0; 12]);
    let tamed_u8 = sc.and_then(|s| reflect::get::<[u8; 12]>(s, "NumberOfLevelUpPointsAppliedTamed")).unwrap_or([0; 12]);
    let current_stats = sc.and_then(|s| reflect::get::<[f32; 12]>(s, "CurrentStatusValues")).unwrap_or([0.0; 12]);
    let max_stats = sc.and_then(|s| reflect::get::<[f32; 12]>(s, "MaxStatusValues")).unwrap_or([0.0; 12]);
    let now_u = now_unix_s();
    let next_cuddle_secs = reflect::get::<f64>(dino, "BabyNextCuddleTime")
        .filter(|t| t.is_finite() && *t > 0.0)
        .map_or(0.0, |t| (t - world_now) as f32);
    let mating_ready_unix_s = reflect::get::<f64>(dino, "NextAllowedMatingTime")
        .filter(|t| t.is_finite() && *t > world_now)
        .map_or(0, |t| now_u.saturating_add((t - world_now).ceil() as u64));
    let tamed_unix_s = reflect::get::<f64>(dino, "TamedAtTime")
        .filter(|t| t.is_finite() && *t > 0.0 && *t <= world_now)
        .map_or(0, |t| now_u.saturating_sub((world_now - t) as u64));

    DinoSnapshot {
        dino_id1: reflect::get::<u32>(dino, "DinoID1").unwrap_or(0),
        dino_id2: reflect::get::<u32>(dino, "DinoID2").unwrap_or(0),
        species_class,
        species_path,
        species_name,
        tamed_name,
        owner_name: reflect::get_fstring(dino, "OwningPlayerName").unwrap_or_default(),
        tribe_id: reflect::get::<i32>(dino, "TargetingTeam").unwrap_or(0),
        tribe_name: reflect::get_fstring(dino, "TribeName").unwrap_or_default(),
        imprinter_name: reflect::get_fstring(dino, "ImprinterName").unwrap_or_default(),
        imprinter_id: reflect::get::<u64>(dino, "ImprinterPlayerDataID").unwrap_or(0),
        is_female: reflect::get_bool(dino, "bIsFemale") == Some(true),
        is_neutered: reflect::get_bool(dino, "bNeutered") == Some(true),
        is_baby: reflect::get_bool(dino, "bIsBaby") == Some(true),
        is_shiny,
        baby_age: reflect::get::<f32>(dino, "BabyAge").unwrap_or(1.0),
        next_cuddle_secs,
        imprint_quality,
        base_level,
        extra_level,
        xp,
        wild_points: wild_u8.map(u16::from),
        tamed_points: tamed_u8.map(u16::from),
        current_stats,
        max_stats,
        color_ids: reflect::get::<[u8; 6]>(dino, "ColorSetIndices").unwrap_or([0; 6]),
        mating_ready_unix_s,
        tamed_unix_s,
        uploaded_from: reflect::get_fstring(dino, "UploadedFromServerName").unwrap_or_default(),
        behavior: DinoBehavior::default(),
        cuddle_food_class: String::new(),
        light_pet_charge: 0.0,
        sheep_wool: 0.0,
        saved: None,
        buffs: Vec::new(),
        items: Vec::new(),
        dino_name: String::new(),
        name_in_map: String::new(),
        captured_unix_s: now_u,
    }
}

/// Puts back what the game changes on a dino as it spawns one, then the rules' extras. The answer is
/// the dino it was following, when that one is not in this world.
fn apply_after_spawn(actor: usize, stored: &DinoSnapshot, now_u: u64, gm: usize, map: &str, cfg: &SpellBookSettings) -> Option<u64> {
    let world = world_of(gm);
    let world_now = world_time_seconds(world);
    let mut rested = stored.clone();
    prepare_for_summon(&mut rested, now_u, &cfg.rules);
    let mut leader = None;
    if let Some(saved) = &stored.saved {
        // A pregnancy goes on in the book as the mating wait does, or stands still with it.
        let in_book = now_u.saturating_sub(stored.captured_unix_s) as f64;
        let same_tribe = reflect::get::<i32>(actor, "TargetingTeam") == Some(stored.tribe_id);
        leader = kept::put_back(actor, saved, kept::Here { world, map, now: world_now }, in_book, cfg.rules.mating_cooldown_ticks_in_book, same_tribe);
    } else {
        before_saved(actor, stored, &rested, now_u, world_now);
    }
    let Some(sc) = reflect::get::<usize>(actor, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) }) else {
        return leader;
    };
    if rested.xp != stored.xp {
        let _ = reflect::set(sc, "ExperiencePoints", rested.xp);
    }
    if let Some(mut values) = reflect::get::<[f32; 12]>(sc, "CurrentStatusValues") {
        // Health, stamina, torpor.
        for stat in 0..3 {
            values[stat] += rested.current_stats[stat] - stored.current_stats[stat];
        }
        let _ = reflect::set(sc, "CurrentStatusValues", values);
    }
    leader
}

/// The same for a record from before `DinoSnapshot::saved`, which holds these few alone.
fn before_saved(actor: usize, stored: &DinoSnapshot, rested: &DinoSnapshot, now_u: u64, world_now: f64) {
    kept::put_back_orders(actor, &stored.behavior, world_now);
    if !reflect::set(actor, "NextAllowedMatingTime", mating_time(rested.mating_ready_unix_s, now_u, world_now)) {
        eprintln!("spellbook: {} was placed with a new mating wait", title(stored));
    }
    if stored.tamed_unix_s != 0 {
        // A world younger than the taming has it tamed as it began.
        let _ = reflect::set(actor, "TamedAtTime", (world_now - now_u.saturating_sub(stored.tamed_unix_s) as f64).max(1.0));
    }
    // A baby does not grow in the book, so it does not come to miss a cuddle there either.
    if stored.is_baby && stored.next_cuddle_secs != 0.0 {
        let _ = reflect::set(actor, "BabyNextCuddleTime", world_now + f64::from(stored.next_cuddle_secs));
    }
    // Text the game wrote itself, on arriving from another server, stands.
    if !stored.uploaded_from.trim().is_empty()
        && reflect::get_fstring(actor, "UploadedFromServerName").is_some_and(|now| now.trim().is_empty())
        && let Some(at) = reflect::offset(actor, "UploadedFromServerName")
        && let Err(e) = unsafe { write_ue_fstring(actor + at, &stored.uploaded_from) }
    {
        eprintln!("spellbook: {}: {e}", title(stored));
    }
}

/// Where the dino's centre goes for a ground point the player picked: lifted by its own height, and
/// pushed out far enough that a big one does not appear on top of them.
fn spawn_spot(class: usize, ground: [f32; 3], sender: [f32; 3]) -> [f32; 3] {
    let half_height = capsule(class, "CapsuleHalfHeight");
    let clear = capsule(class, "CapsuleRadius") + 150.0;
    let (dx, dy) = (ground[0] - sender[0], ground[1] - sender[1]);
    let away = dx.hypot(dy);
    let out = if away > 1.0 && away < clear { clear / away } else { 1.0 };
    [sender[0] + dx * out, sender[1] + dy * out, ground[2] + half_height + 20.0]
}

/// Whether the object property `field` of `obj` (or any entry of an object array) is set.
fn refers(obj: usize, field: &str) -> bool {
    match get_prop_by_path(obj, field) {
        Ok(ReflectValue::Object { .. }) => true,
        Ok(ReflectValue::Array(items)) => items.iter().any(|i| matches!(i, ReflectValue::Object { .. })),
        _ => false,
    }
}

/// The tier (1=Metal, 2=Fab, 3=Tek) and slots of the best dino book the survivor has on them.
/// The tier of the book in the survivor's hand, 0 when it is something else.
fn held_tier(body: usize) -> u8 {
    reflect::get::<usize>(body, "CurrentWeapon")
        .filter(|&w| unsafe { is_valid_uobj(w) })
        .and_then(|w| reflect::get::<usize>(w, "AssociatedPrimalItem"))
        .filter(|&i| unsafe { is_valid_uobj(i) })
        .and_then(|item| {
            let class = reflect::class_name(item);
            BOOK_ITEM_CLASSES.iter().position(|&c| c == class)
        })
        .map_or(0, |i| i as u8 + 1)
}

/// Tells everyone nearby who holds which book, so their client can show it in that survivor's hand.
fn relay_held(capable: &HashSet<Player>) {
    let survivors: Vec<(Player, u64, u8, Option<[f32; 3]>)> = capable
        .iter()
        .map(|&p| {
            let (body, _) = ark_server_abi::survivor::resolve_survivor(p.pc);
            let id = u64::try_from(players::player_data_id(p)).unwrap_or(0);
            let (tier, at) = if body == 0 { (0, None) } else { (held_tier(body), actor_location_yaw(body).map(|(at, _)| at)) };
            (p, id, tier, at)
        })
        .collect();
    for &(holder, id, tier, at) in &survivors {
        let (Some(at), true) = (at, id != 0) else { continue };
        let msg = encode_held(id, tier);
        for &(viewer, _, _, from) in &survivors {
            let near = from.is_some_and(|from| (0..3).map(|i| (from[i] - at[i]).powi(2)).sum::<f32>() <= FX_BROADCAST_RADIUS_UU * FX_BROADCAST_RADIUS_UU);
            if viewer != holder && near {
                players::send(viewer, &msg);
            }
        }
    }
}

fn book_tier_and_slots(body: usize, cfg: &SpellBookSettings) -> Option<(u8, usize)> {
    let inventory = reflect::get::<usize>(body, "MyInventoryComponent").filter(|&i| unsafe { is_valid_uobj(i) })?;
    let tier = read_tarray_ptrs(inventory, "EquippedItems")
        .into_iter()
        .chain(read_tarray_ptrs(inventory, "InventoryItems"))
        .filter(|&item| reflect::get_bool(item, "bIsBlueprint") != Some(true))
        .filter_map(|item| {
            let class = reflect::class_name(item);
            BOOK_ITEM_CLASSES.iter().position(|&c| c == class).or_else(|| (class == cfg.item_class).then_some(0))
        })
        .max()?;
    Some(((tier + 1) as u8, cfg.rules.book_slots[tier]))
}

/// Every page: what is carried, then every other dino discovered.
fn send_book_list(p: Player, books: &Books, who: &Sender, slots: usize, tier: u8) {
    let owner = who.owner;
    let own_shot = study::best_shot(who.body);
    let vault = books.vault();
    let carried = vault.book(owner);
    let known = vault.learned_all(owner, who.team);
    let held = |id: u64| carried.iter().any(|s| s.spell_id == id);
    let mut pages: Vec<_> = carried
        .iter()
        .map(|s| {
            let favorite = known.iter().any(|k| k.favorite && k.dino.dino_key() == s.spell_id);
            to_wire_summary(&s.dino, favorite, true, tier, vault.study(s.spell_id).as_ref(), own_shot)
        })
        .chain(
            known
                .iter()
                .filter(|k| !held(k.dino.dino_key()))
                .map(|k| to_wire_summary(&k.dino, k.favorite, false, tier, vault.study(k.dino.dino_key()).as_ref(), own_shot)),
        )
        .collect();
    pages.sort_by_key(|w| (w.flags & FLAG_IN_BOOK == 0, w.flags & FLAG_FAVORITE == 0, u16::MAX - w.level));
    players::send(p, &encode_list_reset_tier(slots, tier));
    for m in encode_list_chunks(&pages) {
        players::send(p, &m);
    }
}

fn send_show(capable: &HashSet<Player>, caster: Player, ev: &CastShowEvent) {
    for &viewer in capable {
        let (body, _) = ark_server_abi::survivor::resolve_survivor(viewer.pc);
        let near = actor_location_yaw(body).is_none_or(|(at, _)| {
            (0..3).map(|i| (at[i] - ev.target_pos[i]).powi(2)).sum::<f32>() <= FX_BROADCAST_RADIUS_UU * FX_BROADCAST_RADIUS_UU
        });
        // The caster watches their own cast however far it lands, as the Tek book's ping can.
        if near || viewer == caster {
            let mut msg_ev = ev.clone();
            msg_ev.is_local_player = viewer == caster;
            players::send(viewer, &encode_show(&msg_ev));
        }
    }
}

fn cast_seed(show_id: u64, dk: u64) -> u64 {
    show_id.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ dk.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ now_unix_s()
}

fn relay_aim(capable: &HashSet<Player>, caster: Player, aim: &WireAimRune) {
    let msg = encode_aim(aim);
    for &viewer in capable {
        if viewer == caster {
            continue;
        }
        let (body, _) = ark_server_abi::survivor::resolve_survivor(viewer.pc);
        let near = actor_location_yaw(body).is_none_or(|(at, _)| {
            (0..3).map(|i| (at[i] - aim.pos[i]).powi(2)).sum::<f32>() <= FX_BROADCAST_RADIUS_UU * FX_BROADCAST_RADIUS_UU
        });
        if near {
            players::send(viewer, &msg);
        }
    }
}

pub fn is_spellbook_command(text: &str) -> bool {
    text.starts_with(&format!("arkmods {VERB} ")) || text == format!("arkmods {VERB}")
}

pub fn sync_player(p: Player) {
    LIVE.with(|cell| {
        let l = cell.borrow();
        if !l.loaded {
            return;
        }
        players::send(p, &encode_config(&l.cfg));
    });
}

pub fn tick(dir: &Path, gm: usize, capable: &HashSet<Player>, ch: &Changed) {
    LIVE.with(|cell| {
        let mut l = cell.borrow_mut();
        let now = Instant::now();
        if !l.loaded {
            l.cfg = load_settings(dir);
            l.loaded = true;
            eprintln!("spellbook: loaded (enabled={}, book_name='{}')", l.cfg.enabled, l.cfg.book_name);
            for &p in capable {
                players::send(p, &encode_config(&l.cfg));
            }
        }
        if ch.has(SETTINGS_FILE) {
            let next = load_settings(dir);
            if next != l.cfg {
                if next.rules.share_across_cluster != l.cfg.rules.share_across_cluster {
                    l.books = None;
                    l.boot_done = false;
                }
                l.cfg = next;
                eprintln!("spellbook: live-reloaded {SETTINGS_FILE} (enabled={}, dir={:?}, name='{}')", l.cfg.enabled, l.cfg.glyph.direction, l.cfg.book_name);
                for &p in capable {
                    players::send(p, &encode_config(&l.cfg));
                }
            }
        }
        if !l.cfg.enabled {
            l.discovering.clear();
            l.pending_casts.clear();
            l.reserved_deploy.clear();
            return;
        }
        let world = world_of(gm);
        if world != 0 {
            let Live { books, cfg, boot_done, .. } = &mut *l;
            match books {
                Some(books) => books.settle(),
                None => {
                    *books = Some(Books::open(dir, cfg, world, *boot_done));
                    *boot_done = true;
                }
            }
        }
        if l.books.is_some() {
            step_discoveries(&mut l, gm, capable);
            step_pending_casts(&mut l, gm, capable);
        }
        if l.kinds_at.is_none_or(|t| now.duration_since(t) >= KIND_SWEEP_INTERVAL)
            && !capable.is_empty()
            && let Some(books) = &l.books
        {
            learn_tamed_kinds(books, world);
            l.kinds_at = Some(now);
        }
        if l.held_at.is_none_or(|t| now.duration_since(t) >= HELD_INTERVAL) {
            l.held_at = Some(now);
            relay_held(capable);
        }
        if l.engram_at.is_none_or(|t| now.duration_since(t) >= ENGRAM_INTERVAL) {
            l.engram_at = Some(now);
            apply_engram_and_name(gm, &l.cfg);
        }
    });
}

fn world_of(gm: usize) -> usize {
    if unsafe { is_valid_uobj(gm) } { unsafe { get_world_from_actor(gm) } } else { game_world() }
}

fn parse_vec3(s: &str) -> Option<[f32; 3]> {
    let mut it = s.split(',');
    let x = it.next()?.trim().parse::<f32>().ok()?;
    let y = it.next()?.trim().parse::<f32>().ok()?;
    let z = it.next()?.trim().parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some([x, y, z])
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

/// The sender as the rules see them.
struct Sender {
    p: Player,
    world: usize,
    body: usize,
    owner: u64,
    alive: bool,
    pos: [f32; 3],
    team: i32,
}

fn sender(gm: usize, p: Player) -> Option<Sender> {
    let (body, _) = ark_server_abi::survivor::resolve_survivor(p.pc);
    let who = Sender {
        p,
        world: world_of(gm),
        body,
        owner: u64::try_from(players::player_data_id(p)).unwrap_or(0),
        alive: body != 0 && reflect::get_bool(body, "bIsDead") != Some(true),
        pos: if body != 0 { actor_location_arr(body) } else { None }.unwrap_or([0.0; 3]),
        team: players::tribe_id(p),
    };
    (who.owner != 0 && who.world != 0).then_some(who)
}

fn status(actor: usize) -> Option<usize> {
    reflect::get::<usize>(actor, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) })
}

fn health(actor: usize) -> f32 {
    status(actor).and_then(|s| reflect::get::<[f32; 12]>(s, "CurrentStatusValues")).map_or(0.0, |v| v[0])
}

fn level_of(dino: usize) -> u16 {
    let Some(sc) = status(dino) else { return 1 };
    let base = reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(1).clamp(1, i32::from(u16::MAX)) as u16;
    base.saturating_add(reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0))
}

/// A size of the class's body, from its default object.
fn capsule(class: usize, field: &str) -> f32 {
    match get_prop_by_path(class_cdo(class), &format!("CapsuleComponent.{field}")) {
        Ok(ReflectValue::Float(v)) if v.is_finite() && v > 0.0 => v as f32,
        _ => 0.0,
    }
}

/// Whether this dino may go into the sender's book right now, and where it stands.
fn may_take(cfg: &SpellBookSettings, who: &Sender, dino: usize, dk: u64) -> Result<[f32; 3], String> {
    let at = actor_location_arr(dino).unwrap_or([0.0; 3]);
    let cand = CaptureCandidate {
        dino_key: dk,
        species_class: reflect::class_name(dino),
        team: reflect::get::<i32>(dino, "TargetingTeam").unwrap_or(0),
        dead: reflect::get_bool(dino, "bIsDead") == Some(true),
        ridden: weak_valid(dino, "Rider")
            || weak_valid(dino, "MountedDino")
            || reflect::get_bool(dino, "bIsCarried") == Some(true)
            || refers(dino, "CarriedCharacter")
            || refers(dino, "PassengerPerSeat"),
        is_baby: reflect::get_bool(dino, "bIsBaby") == Some(true),
        cryo_sick: false,
        has_platform_structures: dino_items::has_platform_structures(who.world, dino),
        dist_uu: distance(at, who.pos),
        own: u64::try_from(reflect::get::<i32>(dino, "OwningPlayerID").unwrap_or(0)).is_ok_and(|id| id == who.owner),
    };
    authorize_capture(cfg, who.alive, who.team, &cand).map_err(|e| e.message())?;
    Ok(at)
}

fn title(dino: &DinoSnapshot) -> String {
    if dino.tamed_name.trim().is_empty() { dino.species_name.clone() } else { dino.tamed_name.clone() }
}

/// Reads the living dino and keeps what it says with what was learned.
fn read_dino(books: &Books, dino: usize, snap: &DinoSnapshot) -> Result<Option<Study>, String> {
    let Some(status) = status(dino) else { return Ok(None) };
    let read = study::study(dino, status, facts_of(snap).wild);
    books.vault().keep_study(snap.dino_key(), &read).map_err(|e| e.message())?;
    Ok(Some(read))
}

/// Sends `who` what the best book they carry shows about `dino`, and keeps what was seen.
fn send_card(l: &Live, gm: usize, who: &Sender, dino: usize, tier: u8) -> Result<(), String> {
    let snap = snapshot_dino(dino, gm);
    let books = l.books.as_ref().ok_or("Your dino book is still waking up")?;
    books.vault().learn(who.owner, who.team, &snap, now_unix_s()).map_err(|e| e.message())?;
    let read = read_dino(books, dino, &snap)?;
    let sex = if snap.is_female { "Female" } else { "Male" };
    let facts = facts_with(&snap, read.as_ref(), study::best_shot(who.body));
    let owner = if facts.wild { "Wild" } else { "Tamed" };
    let sub = format!("{}  -  {sex}  -  Level {}  -  {owner}", snap.species_name, snap.total_level());
    players::send(who.p, &encode_card(snap.dino_key(), &title(&snap), &sub, &lines(tier, &facts)));
    Ok(())
}

/// Whether `dino` is the survivor's own tame or their tribe's, hatched and claimed ones too.
fn ours(who: &Sender, dino: usize) -> bool {
    let team = reflect::get::<i32>(dino, "TargetingTeam").unwrap_or(0);
    let tamed = team >= ark_server_abi::offsets::WILD_TEAM_MAX as i32;
    tamed && (team == who.team || u64::try_from(reflect::get::<i32>(dino, "OwningPlayerID").unwrap_or(0)).is_ok_and(|id| id == who.owner))
}

/// Taming a dino is learning its kind: every tame in the world is remembered for its tribe.
fn learn_tamed_kinds(books: &Books, world: usize) {
    let vault = books.vault();
    for_each_actor_while(world, |a| {
        let team = reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0);
        if unsafe { is_valid_uobj(a) } && team >= ark_server_abi::offsets::WILD_TEAM_MAX as i32 && reflect::is_a(a, "PrimalDinoCharacter")
            && let Err(e) = vault.keep_kind(&format!("t{team}"), &reflect::class_name(a))
        {
            eprintln!("spellbook: {}", e.message());
        }
        true
    });
}

/// A dino was pinged. A learned one, or one of the survivor's own tames, is answered with its card.
/// With a book in hand another of a known kind is learned at once, and a kind never seen is
/// discovered. Otherwise the ping only marks it.
fn cmd_ping(l: &mut Live, gm: usize, who: &Sender, capable: &HashSet<Player>, rest: &str) -> Result<(), String> {
    let dk = rest.trim().parse::<u64>().map_err(|_| "usage: ping <dino>")?;
    if !l.cfg.enabled || !who.alive {
        return Ok(());
    }
    let Some((tier, slots)) = book_tier_and_slots(who.body, &l.cfg) else { return Ok(()) };
    let dino = find_dino_by_key(who.world, dk).ok_or("dino not found")?;
    let books = l.books.as_ref().ok_or("Your dino book is still waking up")?;
    if books.vault().learned(who.owner, who.team, dk).is_some() || ours(who, dino) {
        send_card(l, gm, who, dino, tier)?;
        if let Some(books) = &l.books {
            send_book_list(who.p, books, who, slots, tier);
        }
        return Ok(());
    }
    let held = held_tier(who.body);
    if held == 0 || l.pending_casts.contains_key(&who.p) {
        return Ok(());
    }
    if !(l.cfg.rules.learn_by_kind && books.vault().kind_known(who.owner, who.team, &reflect::class_name(dino))) {
        start_discovery(l, who, capable, dino, dk, held);
        return Ok(());
    }
    let species_class = reflect::class_name(dino);
    let radius = capsule(reflect::obj_class(dino), "CapsuleRadius").max(45.0);
    let secs = KNOWN_KIND_SECS;
    l.next_cast_id += 1;
    let show_id = l.next_cast_id;
    let level = level_of(dino);
    let ev = CastShowEvent {
        show_id,
        seed: cast_seed(show_id, dk),
        action: CastAction::Scan,
        caster_id: who.owner,
        caster_pos: who.pos,
        caster_yaw_deg: actor_location_yaw(who.body).map_or(0.0, |(_, y)| y),
        is_local_player: false,
        dino_class: species_class.clone(),
        dino_id: dk,
        dino_radius_uu: radius,
        variant: variant_code_for_class(&species_class),
        level,
        rune_stage: stage_for_level(level),
        is_shiny: is_shiny_dino(dino),
        book_tier: held,
        target_pos: actor_location_arr(dino).unwrap_or([0.0; 3]),
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: radius * 1.45,
        duration_ms: (secs * 1000.0) as u32,
        appear_ms: 0,
    };
    send_show(capable, who.p, &ev);
    l.pending_casts.insert(
        who.p,
        PendingCast { due: Instant::now() + Duration::from_secs_f32(secs), show_id, base_show: ev, kind: PendingKind::Scan { dino, dk } },
    );
    Ok(())
}

/// Left click on a tame with a book: it is learned on the spot, the reclaim cast plays and it is
/// pulled into a free slot at `RECLAIM_VANISH_MS`.
fn cmd_take(l: &mut Live, gm: usize, who: &Sender, capable: &HashSet<Player>, rest: &str) -> Result<String, String> {
    let dk = rest.trim().parse::<u64>().map_err(|_| "usage: take <dino>")?;
    if l.pending_casts.contains_key(&who.p) {
        return Ok(String::new());
    }
    let (tier, slots) = book_tier_and_slots(who.body, &l.cfg).ok_or("You need a dino book")?;
    let dino = find_dino_by_key(who.world, dk).ok_or("dino not found")?;
    let at = may_take(&l.cfg, who, dino, dk)?;
    let books = l.books.as_ref().ok_or("Your dino book is still waking up")?;
    let species_class = reflect::class_name(dino);
    let level = level_of(dino);
    let is_shiny = is_shiny_dino(dino);
    let dino_radius = capsule(reflect::obj_class(dino), "CapsuleRadius").max(45.0);
    let rune_radius = (dino_radius * 1.45).clamp(110.0, 520.0) * l.cfg.glyph.scale.clamp(0.4, 3.0);
    let caster_yaw = actor_location_yaw(who.body).map_or(0.0, |(_, y)| y);
    if books.vault().book(who.owner).len() >= slots {
        return Err(Refusal::Full.message());
    }
    if books.vault().learned(who.owner, who.team, dk).is_none() {
        let snap = snapshot_dino(dino, gm);
        books.vault().learn(who.owner, who.team, &snap, now_unix_s()).map_err(|e| e.message())?;
        read_dino(books, dino, &snap)?;
    }
    l.next_cast_id += 1;
    let show_id = l.next_cast_id;
    let seed = cast_seed(show_id, dk);
    let ev = CastShowEvent {
        show_id,
        seed,
        action: CastAction::Reclaim,
        caster_id: who.owner,
        caster_pos: who.pos,
        caster_yaw_deg: caster_yaw,
        is_local_player: false,
        dino_class: species_class,
        dino_id: dk,
        dino_radius_uu: dino_radius,
        variant: variant_code_for_class(&reflect::class_name(dino)),
        level,
        rune_stage: stage_for_level(level),
        is_shiny,
        book_tier: tier,
        target_pos: at,
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: rune_radius,
        duration_ms: 1_500,
        appear_ms: RECLAIM_VANISH_MS,
    };
    send_show(capable, who.p, &ev);
    l.pending_casts.insert(
        who.p,
        PendingCast {
            due: Instant::now() + Duration::from_millis(u64::from(RECLAIM_VANISH_MS)),
            show_id,
            base_show: ev,
            kind: PendingKind::Reclaim { dino, dk, slots, tier },
        },
    );
    Ok(String::new())
}

/// The first discovery of a kind: its symbol gathers round the dino the longer it is read, less
/// long with a better book.
fn start_discovery(l: &mut Live, who: &Sender, capable: &HashSet<Player>, dino: usize, dk: u64, held: u8) {
    if l.discovering.get(&who.p).is_some_and(|f| f.clock.dino == dk) {
        return;
    }
    let species_class = reflect::class_name(dino);
    let level = level_of(dino);
    let is_shiny = is_shiny_dino(dino);
    let dino_radius = capsule(reflect::obj_class(dino), "CapsuleRadius").max(45.0);
    let rune_radius = (dino_radius * 1.45).clamp(110.0, 520.0) * l.cfg.glyph.scale.clamp(0.4, 3.0);
    let caster_yaw = actor_location_yaw(who.body).map_or(0.0, |(_, y)| y);
    let at = actor_location_arr(dino).unwrap_or([0.0; 3]);
    let need = discover_secs(dk, level, dino_radius, &l.cfg.rules) * discover_time(held);
    l.next_cast_id += 1;
    let show_id = l.next_cast_id;
    let seed = cast_seed(show_id, dk);
    let now = Instant::now();
    let ev = CastShowEvent {
        show_id,
        seed,
        action: CastAction::DiscoverStart,
        caster_id: who.owner,
        caster_pos: who.pos,
        caster_yaw_deg: caster_yaw,
        is_local_player: false,
        dino_class: species_class.clone(),
        dino_id: dk,
        dino_radius_uu: dino_radius,
        variant: variant_code_for_class(&species_class),
        level,
        rune_stage: stage_for_level(level),
        is_shiny,
        book_tier: held,
        target_pos: at,
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: rune_radius,
        duration_ms: (need * 1000.0).round() as u32,
        appear_ms: 0,
    };
    send_show(capable, who.p, &ev);
    let finding = Finding {
        clock: Discovery::new(dk, need, health(who.body)),
        dino,
        paused: false,
        stepped_at: now,
        sent_at: now,
        show_id,
        seed,
        species_class,
        level,
        is_shiny,
        radius_uu: rune_radius,
        tier: held,
        at,
    };
    if let Some(before) = l.discovering.insert(who.p, finding) {
        send_show(capable, who.p, &cancel_show(before.show_id));
    }
    players::send(who.p, &encode_discover_show(dk, 0.0, false, show_id));
}

fn put_in_book(l: &mut Live, gm: usize, who: &Sender, dino: usize, dk: u64, slots: usize, tier: u8) -> Result<String, String> {
    let _ = may_take(&l.cfg, who, dino, dk)?;
    let books = l.books.as_mut().ok_or("Your dino book is still waking up")?;
    if books.vault().book(who.owner).len() >= slots {
        return Err(Refusal::Full.message());
    }
    let mut snap = snapshot_dino(dino, gm);
    // Safety: a live dino found this tick, on the game thread.
    let data = unsafe { dino_data::capture(dino) }.map_err(|e| format!("could not read the dino: {e}"))?;
    let here = kept::Here { world: who.world, map: &books.map, now: world_time_seconds(who.world) };
    snap.saved = Some(kept::keep(dino, here));
    snap.dino_name.clone_from(&data.name);
    snap.name_in_map.clone_from(&data.name_in_map);
    let name = title(&snap);
    let mut items = items_of(gm, who.world, dino);
    let plan = pack::plan(&items)?;
    snap.items.clone_from(&plan.keep);
    let id = books
        .vault()
        .store(who.owner, snap, &data.bytes, now_unix_s(), slots, || {
            pack::strip(&mut items, &plan)?;
            match call_ufunc(dino, "K2_DestroyActor", &[], &[]) {
                Ok(_) => Ok(()),
                Err(e) => {
                    // Dress it again: it is staying.
                    if let Err(why) = pack::dress(&mut items, &plan.keep) {
                        eprintln!("spellbook: {why}");
                    }
                    Err(e)
                }
            }
        })
        .map_err(|e| e.message())?;
    books.waiting.push(id);
    send_book_list(who.p, books, who, slots, tier);
    let bag = if plan.makes_bag() { "; its inventory is in a bag where it stood" } else { "" };
    Ok(format!("{name} is in your dino book{bag}"))
}

/// The clock ran out: remember the dino, complete the discover show, and take it if a slot is free.
fn finish_discovery(l: &mut Live, gm: usize, who: &Sender, capable: &HashSet<Player>, f: &Finding) -> Result<String, String> {
    let (tier, slots) = book_tier_and_slots(who.body, &l.cfg).ok_or("You need a dino book")?;
    let snap = snapshot_dino(f.dino, gm);
    let title = title(&snap);
    let done_ev = CastShowEvent {
        show_id: f.show_id,
        seed: f.seed,
        action: CastAction::DiscoverComplete,
        caster_id: who.owner,
        caster_pos: who.pos,
        caster_yaw_deg: actor_location_yaw(who.body).map_or(0.0, |(_, y)| y),
        is_local_player: false,
        dino_class: f.species_class.clone(),
        dino_id: f.clock.dino,
        dino_radius_uu: capsule(reflect::obj_class(f.dino), "CapsuleRadius").max(45.0),
        variant: variant_code_for_class(&f.species_class),
        level: f.level,
        rune_stage: stage_for_level(f.level),
        is_shiny: f.is_shiny,
        book_tier: f.tier,
        target_pos: f.at,
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: f.radius_uu,
        duration_ms: 1_200,
        appear_ms: 0,
    };
    send_show(capable, who.p, &done_ev);
    send_card(l, gm, who, f.dino, tier)?;
    if let Some(books) = &l.books {
        send_book_list(who.p, books, who, slots, tier);
    }
    Ok(format!("Learned {title}"))
}

/// Takes a show off every screen that has it.
fn cancel_show(show_id: u64) -> CastShowEvent {
    CastShowEvent {
        show_id,
        seed: 0,
        action: CastAction::Cancel,
        caster_id: 0,
        caster_pos: [0.0; 3],
        caster_yaw_deg: 0.0,
        is_local_player: false,
        dino_class: String::new(),
        dino_id: 0,
        dino_radius_uu: 0.0,
        variant: 0,
        level: 1,
        rune_stage: 1,
        is_shiny: false,
        book_tier: 1,
        target_pos: [0.0; 3],
        target_normal: [0.0, 0.0, 1.0],
        radius_uu: 0.0,
        duration_ms: 0,
        appear_ms: 0,
    }
}

fn step_discoveries(l: &mut Live, gm: usize, capable: &HashSet<Player>) {
    if !l.cfg.enabled {
        l.discovering.clear();
    }
    if l.discovering.is_empty() {
        return;
    }
    let now = Instant::now();
    let hit_pause = l.cfg.rules.discover_hit_pause_secs;
    let mut done: Vec<(Player, Finding)> = Vec::new();
    let mut cancelled: Vec<(Player, u64)> = Vec::new();
    l.discovering.retain(|&p, f| {
        let step = now.duration_since(f.stepped_at);
        if step < DISCOVER_STEP {
            return true;
        }
        f.stepped_at = now;
        let Some(who) = capable.contains(&p).then(|| sender(gm, p)).flatten() else {
            return false;
        };
        let dk = f.clock.dino;
        let there = unsafe { is_valid_uobj(f.dino) } && dino_key(f.dino) == dk && reflect::get_bool(f.dino, "bIsDead") != Some(true);
        if !who.alive || !there {
            cancelled.push((p, f.show_id));
            players::send(p, &encode_result(false, "Discovery lost"));
            return false;
        }
        let paused = f.clock.step(step.as_secs_f32(), health(who.body), hit_pause);
        let finished = f.clock.finished();
        if finished || paused != f.paused || now.duration_since(f.sent_at) >= DISCOVER_SEND {
            players::send(p, &encode_discover_show(dk, f.clock.progress(), paused, f.show_id));
            (f.paused, f.sent_at) = (paused, now);
        }
        if finished {
            done.push((
                p,
                Finding {
                    clock: f.clock.clone(),
                    dino: f.dino,
                    paused: f.paused,
                    stepped_at: f.stepped_at,
                    sent_at: f.sent_at,
                    show_id: f.show_id,
                    seed: f.seed,
                    species_class: f.species_class.clone(),
                    level: f.level,
                    is_shiny: f.is_shiny,
                    radius_uu: f.radius_uu,
                    tier: f.tier,
                    at: f.at,
                },
            ));
        }
        !finished
    });
    for (p, show_id) in cancelled {
        send_show(capable, p, &cancel_show(show_id));
    }
    for (p, f) in done {
        let Some(who) = sender(gm, p) else { continue };
        match finish_discovery(l, gm, &who, capable, &f) {
            Ok(text) => players::send(p, &encode_result(true, &text)),
            Err(text) => players::send(p, &encode_result(false, &text)),
        };
    }
}

fn step_pending_casts(l: &mut Live, gm: usize, capable: &HashSet<Player>) {
    if l.pending_casts.is_empty() {
        return;
    }
    let now = Instant::now();
    let due_players: Vec<Player> = l.pending_casts.iter().filter(|(_, c)| now >= c.due).map(|(&p, _)| p).collect();
    for p in due_players {
        let Some(pending) = l.pending_casts.remove(&p) else { continue };
        if !capable.contains(&p) {
            if let PendingKind::Deploy { spell_id, .. } = pending.kind {
                l.reserved_deploy.remove(&spell_id);
            }
            continue;
        }
        let Some(who) = sender(gm, p) else {
            if let PendingKind::Deploy { spell_id, .. } = pending.kind {
                l.reserved_deploy.remove(&spell_id);
            }
            continue;
        };
        let outcome = match pending.kind {
            PendingKind::Scan { dino, dk } => {
                let there = unsafe { is_valid_uobj(dino) } && dino_key(dino) == dk;
                match book_tier_and_slots(who.body, &l.cfg).filter(|_| there) {
                    Some((tier, slots)) => send_card(l, gm, &who, dino, tier).map(|()| {
                        if let Some(books) = &l.books {
                            send_book_list(who.p, books, &who, slots, tier);
                        }
                        String::new()
                    }),
                    None => Err("dino not found".into()),
                }
            }
            PendingKind::Reclaim { dino, dk, slots, tier } => {
                if unsafe { is_valid_uobj(dino) } && dino_key(dino) == dk {
                    put_in_book(l, gm, &who, dino, dk, slots, tier)
                } else {
                    Err("dino not found".into())
                }
            }
            PendingKind::Deploy { spell_id, pos, yaw, .. } => {
                l.reserved_deploy.remove(&spell_id);
                if book_tier_and_slots(who.body, &l.cfg).is_none() {
                    Err("You need a dino book".into())
                } else if !who.alive {
                    Err("Cannot cast while dead".into())
                } else if let Some(books) = l.books.as_mut() {
                    let (now_u, cfg) = (now_unix_s(), &l.cfg);
                    let map = books.map.clone();
                    let mut leader = None;
                    let mut own_paint = None;
                    match books.vault().summon(who.owner, spell_id, now_u, |spell, bytes| {
                        let class = load_class(&spell.dino.species_path).map_err(|_| "that dino's mod is not loaded on this map")?;
                        let data = DinoData { bytes: bytes.to_vec(), name_in_map: spell.dino.name_in_map.clone(), name: spell.dino.dino_name.clone() };
                        let spot = spawn_spot(class, pos, who.pos);
                        let actor = unsafe { dino_data::spawn(&data, class, who.world, spot, yaw, who.team, who.p.pc) }.map_err(|e| match e {
                            SpawnError::Duplicate => "that dino is already out in this world".to_string(),
                            SpawnError::Failed(why) => why,
                        })?;
                        if let Err(why) = pack::dress(&mut items_of(gm, who.world, actor), &spell.dino.items) {
                            // The record still holds the dino and its items.
                            let _ = call_ufunc(actor, "K2_DestroyActor", &[], &[]);
                            return Err(why);
                        }
                        leader = apply_after_spawn(actor, &spell.dino, now_u, gm, &map, cfg);
                        own_paint = spell.dino.saved.as_ref().and_then(|s| s.paint).map(|p| (actor, p));
                        Ok(())
                    }) {
                        Ok(spell) => {
                            books.waiting.push(spell_id);
                            if let Some(leader) = leader {
                                books.vault().will_follow(leader, spell_id);
                            }
                            if let Some((actor, paint)) = own_paint
                                && let Err(why) = books.bring_paint(spell_id, paint, spell.dino.saved.as_ref().is_some_and(|s| s.map == map)).and_then(|p| kept::paint(actor, p))
                            {
                                eprintln!("spellbook: {} came back without its paint: {why}", title(&spell.dino));
                            }
                            l.last_cast.insert(who.p, now);
                            players::send(who.p, &encode_list_del(spell_id));
                            Ok(format!("Deployed {}", title(&spell.dino)))
                        }
                        Err(e) => Err(e.message()),
                    }
                } else {
                    Err("Your dino book is still waking up".into())
                }
            }
        };
        match outcome {
            Ok(text) => {
                players::send(p, &encode_result(true, &text));
            }
            Err(text) => {
                let mut cancel_ev = pending.base_show;
                cancel_ev.action = CastAction::Cancel;
                cancel_ev.show_id = pending.show_id;
                send_show(capable, p, &cancel_ev);
                players::send(p, &encode_result(false, &text));
            }
        }
    }
}

fn cast(l: &mut Live, _gm: usize, who: &Sender, capable: &HashSet<Player>, rest: &str) -> Result<String, String> {
    let parts: Vec<&str> = rest.split('|').collect();
    let (Some(spell_id), Some(pos), Some(normal), Some(yaw)) = (
        parts.first().and_then(|s| s.trim().parse::<u64>().ok()),
        parts.get(1).and_then(|s| parse_vec3(s)),
        parts.get(2).and_then(|s| parse_vec3(s)),
        parts.get(3).and_then(|s| s.trim().parse::<f32>().ok()).filter(|y| y.is_finite()),
    ) else {
        return Err("usage: cast <dino>|<x,y,z>|<nx,ny,nz>|<yaw>".into());
    };
    if l.pending_casts.contains_key(&who.p) || l.reserved_deploy.contains(&spell_id) {
        return Ok(String::new());
    }
    let started = Instant::now();
    let cooldown_left_s = l.last_cast.get(&who.p).map_or(0, |&t| {
        let cooldown = Duration::from_secs_f32(l.cfg.rules.cast_cooldown_secs.max(0.0));
        cooldown.saturating_sub(started.duration_since(t)).as_secs_f32().ceil() as u32
    });
    let (tier, _) = book_tier_and_slots(who.body, &l.cfg).ok_or("You need a dino book")?;
    let books = l.books.as_ref().ok_or("Your dino book is still waking up")?;
    let stored = books.vault().get(who.owner, spell_id).ok_or("That dino is not in your book")?;
    let check = ReleaseCheck {
        species_class: stored.dino.species_class.clone(),
        requires_water: false,
        target_in_water: true,
        in_boss_arena: false,
        in_cave: false,
        near_enemy_base: false,
        has_room: true,
        dist_uu: distance(pos, who.pos),
        over_tame_limit: false,
        cooldown_left_s,
        missing_cost_item: None,
    };
    authorize_release(&l.cfg, who.alive, &check).map_err(|e| e.message())?;
    let level = stored.dino.total_level();
    let radius_uu = DEPLOY_SEAL_RADIUS_UU * l.cfg.glyph.scale.clamp(0.4, 3.0);
    l.next_cast_id += 1;
    let show_id = l.next_cast_id;
    let seed = cast_seed(show_id, spell_id);
    let ev = CastShowEvent {
        show_id,
        seed,
        action: CastAction::Deploy,
        caster_id: who.owner,
        caster_pos: who.pos,
        caster_yaw_deg: actor_location_yaw(who.body).map_or(yaw, |(_, y)| y),
        is_local_player: false,
        dino_class: stored.dino.species_class.clone(),
        dino_id: spell_id,
        dino_radius_uu: 0.0,
        variant: variant_code_for_class(&stored.dino.species_class),
        level,
        rune_stage: stage_for_level(level),
        is_shiny: stored.dino.is_shiny,
        book_tier: tier,
        target_pos: pos,
        target_normal: normal,
        radius_uu,
        duration_ms: ((l.cfg.glyph.rise_secs + l.cfg.glyph.linger_secs) * 1000.0).round().max(1_400.0) as u32,
        appear_ms: DEPLOY_APPEAR_MS,
    };
    l.reserved_deploy.insert(spell_id);
    send_show(capable, who.p, &ev);
    l.pending_casts.insert(
        who.p,
        PendingCast {
            due: started + Duration::from_millis(u64::from(DEPLOY_APPEAR_MS)),
            show_id,
            base_show: ev,
            kind: PendingKind::Deploy { spell_id, pos, yaw },
        },
    );
    Ok(String::new())
}

pub fn client_command(_dir: &Path, gm: usize, p: Player, capable: &HashSet<Player>, text: &str) {
    let arg = text.strip_prefix(&format!("arkmods {VERB} ")).unwrap_or("").trim();
    let (sub, rest) = arg.split_once(' ').unwrap_or((arg, ""));
    let Some(who) = sender(gm, p) else { return };
    LIVE.with(|cell| {
        let mut l = cell.borrow_mut();
        let (tier, slots) = book_tier_and_slots(who.body, &l.cfg).unwrap_or((1, 0));
        let outcome = match sub {
            "list" => {
                if let Some(books) = &l.books {
                    send_book_list(p, books, &who, slots, tier);
                }
                return;
            }
            "ping" => {
                if let Err(why) = cmd_ping(&mut l, gm, &who, capable, rest) {
                    players::send(p, &encode_result(false, &why));
                }
                return;
            }
            "take" => cmd_take(&mut l, gm, &who, capable, rest),
            "cast" => cast(&mut l, gm, &who, capable, rest),
            "aim" => {
                if !l.cfg.enabled {
                    return;
                }
                let now = Instant::now();
                if l.last_aim.get(&p).is_some_and(|t| now.duration_since(*t) < AIM_RELAY_INTERVAL) {
                    return;
                }
                l.last_aim.insert(p, now);
                if let Some(ark_contracts::spell_book::SpellBookMsg::Aim(mut aim)) =
                    ark_contracts::spell_book::decode_server_msg(arg)
                {
                    aim.caster_id = who.owner;
                    relay_aim(capable, p, &aim);
                }
                return;
            }
            "fav" => {
                if let (Some(books), Ok(id)) = (&l.books, rest.trim().parse::<u64>()) {
                    match books.vault().toggle_favorite(who.owner, id) {
                        Ok(()) => send_book_list(p, books, &who, slots, tier),
                        Err(e) => {
                            players::send(p, &encode_result(false, &e.message()));
                        }
                    }
                }
                return;
            }
            _ => Err(format!("unknown spellbook verb '{sub}'")),
        };
        let (ok, text) = match outcome {
            // A discovery or timed cast announces its own show and completion.
            Ok(text) if text.is_empty() => return,
            Ok(text) => (true, text),
            Err(text) => (false, text),
        };
        players::send(p, &encode_result(ok, &text));
    });
}

#[cfg(test)]
mod save_folder_tests {
    use super::*;

    #[test]
    fn only_the_url_option_moves_the_world_save() {
        let cluster = "./ShooterGameServer\0Ragnarok?listen\0-server\0-AltSaveDirectoryName=Ragnarok\0";
        assert_eq!(super::save_folder(cluster), "SavedArks");
        let testmap = "./ShooterGameServer\0TheIsland?listen?AltSaveDirectoryName=TestMap_x\0-AltSaveDirectoryName=TestMap_x\0";
        assert_eq!(super::save_folder(testmap), "TestMap_x");
    }

    #[test]
    fn a_picture_never_takes_the_place_of_another_on_the_map_it_is_brought_to() {
        let root = std::env::temp_dir().join(format!("spellbook-paint-{}", std::process::id()));
        let save_file = root.join("SavedArks/Ragnarok.ark");
        let paint = Paint { id: 77, revision: 3 };
        assert_eq!(put_picture(&save_file, b"stripes", paint), Ok(paint));
        assert_eq!(picture(&save_file, paint).as_deref(), Some(&b"stripes"[..]));
        assert_eq!(put_picture(&save_file, b"stripes", paint), Ok(paint), "it is there already");
        let other = put_picture(&save_file, b"spots", paint).unwrap();
        assert!(other.id > 0 && other.id != 77 && other.revision == 3);
        assert_eq!(picture(&save_file, other).as_deref(), Some(&b"spots"[..]));
        assert_eq!(picture(&save_file, paint).as_deref(), Some(&b"stripes"[..]));
        let _ = std::fs::remove_dir_all(&root);
    }
}
