//! Game-thread Linux server half of Spell Book (`ark-render/crates/livemods/src/spell_book`).
//!
//! - Watches `spell-book.json` live via `DirWatch` (defaults to `enabled: false` on trunk).
//! - Stores a dino as the engine's own cryopod bytes (`ark_server_abi::dino_data`) in the cluster's
//!   shared folder, and settles those files against the loaded world after a restart (`vault.rs`).
//! - Handles `arkmods spellbook <take|cast|list|fav>` from capable clients. `take` discovers a dino
//!   the first time (a clock this side runs) and afterwards moves it into one of the book's slots.
//!   The book is always the sender's own.
//! - Broadcasts `spellbook fx ...` to every nearby capable player when a dino is taken or deployed.

use super::vault::{Folder, Refusal, Vault};
use super::{
    CaptureCandidate, Discovery, ReleaseCheck, authorize_capture, authorize_release, discover_secs, prepare_for_summon,
    to_wire_summary,
};
use crate::players::{self, Player};
use ark_contracts::spell_book::{
    BOOK_ITEM_CLASSES, DinoBehavior, DinoSnapshot, FLAG_FAVORITE, FLAG_IN_BOOK, ItemSlotKind, SETTINGS_FILE,
    SpellBookSettings, StoredItem, VAULT_DIR, VERB, WireCastFx, encode_config, encode_discover, encode_fx,
    encode_list_chunks, encode_list_del, encode_list_reset, encode_result,
};
use ark_server_abi::dino_data::{self, DinoData, SpawnError};
use ark_server_abi::engrams::set_engram_override;
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{ReflectValue, call_ufunc, get_prop_by_path};
use ark_server_abi::ue::{WeakPtr, is_canonical_ptr, is_valid_uobj, weak_get, write_ue_fstring};
use ark_server_abi::watch::Changed;
use ark_server_abi::world::{
    actor_location_arr, actor_location_yaw, class_cdo, for_each_actor_while, game_world, get_world_from_actor,
    load_class, object_asset_path,
};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const ENGRAM_INTERVAL: Duration = Duration::from_secs(5);
const FX_BROADCAST_RADIUS_UU: f32 = 25_000.0;

const DISCOVER_STEP: Duration = Duration::from_millis(200);
const DISCOVER_SEND: Duration = Duration::from_millis(500);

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

    fn open(dir: &Path, cfg: &SpellBookSettings, world: usize) -> Books {
        let shared = cfg.rules.share_across_cluster.then(|| command_line_value("ClusterDirOverride")).flatten();
        let root = shared.map_or_else(|| dir.join(VAULT_DIR), |cluster| Path::new(&cluster).join(VAULT_DIR));
        let saved = std::env::current_exe().ok().and_then(|exe| exe.ancestors().nth(3).map(|g| g.join("Saved")));
        let folder = command_line_value("AltSaveDirectoryName").unwrap_or_else(|| "SavedArks".into());
        let save_file = saved.unwrap_or_default().join(folder).join(format!("{}.ark", reflect::obj_name(world)));
        if !save_file.is_file() {
            eprintln!("spellbook: no world file at {} yet; books settle after a restart", save_file.display());
        }
        let map = ark_contracts::paths::map_name(Some(dir));
        let mut books = Books { disk: Folder(root), map, boot: boot_id(), save_file, waiting: Vec::new(), settled_at: Instant::now() };
        let alive = collect_live_dino_keys(world);
        books.waiting = books.vault().recover(|key| alive.contains(&key));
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
        self.waiting.retain(|&id| vault.settle(id, saved_after));
    }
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

/// This process, as distinct from an earlier or later run of the same map.
fn boot_id() -> String {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let started = stat.rsplit(')').next().and_then(|rest| rest.split_whitespace().nth(19)).unwrap_or("0");
    format!("{}-{started}", std::process::id())
}

/// A discovery in progress: the clock, and the dino it is watching.
struct Finding {
    clock: Discovery,
    dino: usize,
    paused: bool,
    stepped_at: Instant,
    sent_at: Instant,
}

#[derive(Default)]
struct Live {
    loaded: bool,
    cfg: SpellBookSettings,
    books: Option<Books>,
    next_cast_id: u64,
    last_cast: HashMap<Player, Instant>,
    engram_at: Option<Instant>,
    discovering: HashMap<Player, Finding>,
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

fn dino_key(a: usize) -> u64 {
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

fn collect_live_dino_keys(world: usize) -> BTreeSet<u64> {
    let mut keys = BTreeSet::new();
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
    keys
}

fn apply_engram_and_name(gm: usize, cfg: &SpellBookSettings) {
    if !cfg.enabled {
        return;
    }
    if let Some(gs) = reflect::get::<usize>(gm, "GameState").filter(|&g| unsafe { is_valid_uobj(g) }) {
        let _ = unsafe { set_engram_override(gm, &cfg.engram_class, false, cfg.engram_points, cfg.engram_level) };
        let _ = unsafe { set_engram_override(gs, &cfg.engram_class, false, cfg.engram_points, cfg.engram_level) };
    }
    let item_path = format!("/Game/Mods/OpenARKSpellBook/PrimalItem_SpellBook.{}", cfg.item_class);
    if let Ok(item_cls) = load_class(&item_path) {
        let cdo = class_cdo(item_cls);
        if is_canonical_ptr(cdo) {
            if let Some(off) = reflect::offset(cdo, "DescriptiveNameBase") {
                if reflect::get_fstring(cdo, "DescriptiveNameBase").as_deref() != Some(cfg.book_name.as_str()) {
                    let _ = unsafe { write_ue_fstring(cdo + off, &cfg.book_name) };
                }
            }
        }
    }
}

fn read_tarray_ptrs(obj: usize, field: &'static str) -> Vec<usize> {
    reflect::object_array(obj, field, 2048)
        .unwrap_or_default()
        .into_iter()
        .filter(|&p| unsafe { is_valid_uobj(p) })
        .collect()
}

fn read_dino_items(dino: usize, keep_saddle: bool, keep_inventory: bool) -> Vec<StoredItem> {
    let Some(inv) = reflect::get::<usize>(dino, "MyInventoryComponent").filter(|&p| unsafe { is_valid_uobj(p) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push_item = |item: usize, equipped: bool| {
        if !equipped && !keep_inventory {
            return;
        }
        let eq_type = reflect::get::<u8>(item, "MyEquipmentType").unwrap_or(0);
        let slot_kind = if !equipped {
            ItemSlotKind::Inventory
        } else {
            match eq_type {
                8 => ItemSlotKind::Saddle,
                0 => ItemSlotKind::Helmet,
                9 => ItemSlotKind::Costume,
                _ => ItemSlotKind::Weapon,
            }
        };
        if slot_kind == ItemSlotKind::Saddle && !keep_saddle {
            return;
        }
        let cls = reflect::obj_class(item);
        let class_path = object_asset_path(cls).unwrap_or_else(|| reflect::class_name(item));
        let custom_name = reflect::get_fstring(item, "CustomItemName").unwrap_or_default();
        let quantity = reflect::get::<i32>(item, "ItemQuantity").unwrap_or(1).max(1) as u32;
        let quality = reflect::get::<u8>(item, "ItemQualityIndex").unwrap_or(0);
        let durability = reflect::get::<f32>(item, "ItemDurability").unwrap_or(0.0);
        let skin_class = reflect::get::<usize>(item, "ItemSkinTemplate")
            .filter(|&p| unsafe { is_valid_uobj(p) })
            .and_then(object_asset_path);
        let raw_cols = reflect::get::<[i16; 6]>(item, "ItemColorID").unwrap_or([0; 6]);
        let color_ids = raw_cols.map(|c| c.clamp(0, 255) as u8);
        out.push(StoredItem {
            class_path,
            custom_name,
            quantity,
            quality,
            durability,
            armor: 0.0,
            damage: 0.0,
            slot_kind,
            skin_class,
            color_ids,
            raw_b64: String::new(),
        });
    };
    for eq in read_tarray_ptrs(inv, "EquippedItems") {
        push_item(eq, true);
    }
    for it in read_tarray_ptrs(inv, "InventoryItems") {
        push_item(it, false);
    }
    out
}

fn game_state_network_time(gm: usize) -> f64 {
    if !unsafe { is_valid_uobj(gm) } {
        return 0.0;
    }
    reflect::get::<usize>(gm, "GameState")
        .filter(|&g| unsafe { is_valid_uobj(g) })
        .and_then(|gs| reflect::get::<f64>(gs, "NetworkTime"))
        .filter(|t| t.is_finite() && *t >= 0.0)
        .unwrap_or(0.0)
}

fn snapshot_dino(dino: usize, gs_net_time: f64, cfg: &SpellBookSettings) -> DinoSnapshot {
    let cls = reflect::obj_class(dino);
    let species_class = reflect::class_name(dino);
    let species_path = object_asset_path(cls).unwrap_or_else(|| species_class.clone());
    let species_name = reflect::get_fstring(dino, "DescriptiveName")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::map_social::tames::short_species_name(&species_class));
    let tamed_name = reflect::get_fstring(dino, "TamedName").unwrap_or_default();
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
        .filter(|t| t.is_finite() && *t > gs_net_time)
        .map_or(0.0, |t| (t - gs_net_time) as f32);
    let cuddle_food_class = reflect::get::<usize>(dino, "BabyCuddleFood")
        .filter(|&p| unsafe { is_valid_uobj(p) })
        .and_then(object_asset_path)
        .unwrap_or_default();
    let mating_ready_unix_s = reflect::get::<f64>(dino, "NextAllowedMatingTime")
        .filter(|t| t.is_finite() && *t > gs_net_time)
        .map_or(0, |t| now_u.saturating_add((t - gs_net_time).ceil() as u64));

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
        baby_age: reflect::get::<f32>(dino, "BabyAge").unwrap_or(1.0),
        next_cuddle_secs,
        cuddle_food_class,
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
        light_pet_charge: 0.0,
        sheep_wool: 0.0,
        behavior: DinoBehavior {
            aggression_level: reflect::get::<i32>(dino, "TamedAggressionLevel").unwrap_or(1),
            follow_distance: i32::from(reflect::get::<u8>(dino, "FollowStoppingDistance").unwrap_or(1)),
            target_range: i32::from(reflect::get::<u8>(dino, "TamedAITargetingRange").unwrap_or(1)),
            victim_item_collection: reflect::get_bool(dino, "bCollectVictimItems") == Some(true),
            harvest_resources: reflect::get_bool(dino, "bTamedWanderHarvest") == Some(true),
            enable_mating: reflect::get_bool(dino, "bEnableTamedMating") == Some(true),
            enable_wandering: reflect::get_bool(dino, "bEnableTamedWandering") == Some(true),
            turret_mode: reflect::get_bool(dino, "bIsInTurretMode") == Some(true),
            ignore_whistles: reflect::get_bool(dino, "bIgnoreAllWhistles") == Some(true),
            ally_looking: reflect::get_bool(dino, "bIgnoreAllyLook") != Some(true),
            ai_special_attacks: reflect::get_bool(dino, "bTamedAIAllowSpecialAttacks") == Some(true),
            tribe_rank_group: reflect::get::<u8>(dino, "TribeGroupInventoryRank").unwrap_or(0),
        },
        buffs: Vec::new(),
        items: read_dino_items(dino, cfg.rules.keep_saddle, cfg.rules.keep_inventory),
        dino_name: String::new(),
        name_in_map: String::new(),
        captured_unix_s: now_u,
    }
}

/// The rules' extras on a freshly summoned dino, which arrives exactly as it was stored.
fn apply_after_spawn(actor: usize, stored: &DinoSnapshot, now_u: u64, gs_net_time: f64, cfg: &SpellBookSettings) {
    let mut rested = stored.clone();
    prepare_for_summon(&mut rested, now_u, &cfg.rules);
    if stored.is_baby && stored.next_cuddle_secs > 0.0 {
        let _ = reflect::set(actor, "BabyNextCuddleTime", gs_net_time + f64::from(stored.next_cuddle_secs));
    }
    if rested.mating_ready_unix_s != stored.mating_ready_unix_s {
        let left = rested.mating_ready_unix_s.saturating_sub(now_u) as f64;
        let _ = reflect::set(actor, "NextAllowedMatingTime", gs_net_time + left);
    }
    let Some(sc) = reflect::get::<usize>(actor, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) }) else {
        return;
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

fn has_saddle_buildings(world: usize, dino: usize) -> bool {
    let id1 = reflect::get::<u32>(dino, "DinoID1").unwrap_or(0);
    let mut found = false;
    for_each_actor_while(world, |a| {
        if unsafe { is_valid_uobj(a) } && reflect::is_a(a, "PrimalStructure") {
            found = (id1 != 0 && reflect::get::<u32>(a, "AttachedToDinoID1") == Some(id1))
                || reflect::get::<WeakPtr>(a, "SaddleDino").is_some_and(|w| weak_get(&w) == dino);
        }
        !found
    });
    found
}

/// The slots of the best dino book the survivor has on them.
fn book_slots(body: usize, cfg: &SpellBookSettings) -> Option<usize> {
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
    Some(cfg.rules.book_slots[tier])
}

/// Every page: what is carried, then every other dino discovered.
fn send_book_list(p: Player, books: &Books, owner: u64, slots: usize) {
    let now = now_unix_s();
    let vault = books.vault();
    let carried = vault.book(owner);
    let known = vault.known_all(owner);
    let held = |id: u64| carried.iter().any(|s| s.spell_id == id);
    let mut pages: Vec<_> = carried
        .iter()
        .map(|s| to_wire_summary(&s.dino, known.iter().any(|k| k.favorite && k.dino.dino_key() == s.spell_id), true, now))
        .chain(known.iter().filter(|k| !held(k.dino.dino_key())).map(|k| to_wire_summary(&k.dino, k.favorite, false, now)))
        .collect();
    pages.sort_by_key(|w| (w.flags & FLAG_IN_BOOK == 0, w.flags & FLAG_FAVORITE == 0, u16::MAX - w.level));
    players::send(p, &encode_list_reset(slots));
    for m in encode_list_chunks(&pages) {
        players::send(p, &m);
    }
}

fn send_fx(capable: &HashSet<Player>, fx: &WireCastFx) {
    let msg = encode_fx(fx);
    for &viewer in capable {
        let (body, _) = ark_server_abi::survivor::resolve_survivor(viewer.pc);
        let near = actor_location_yaw(body).is_none_or(|(at, _)| {
            (0..3).map(|i| (at[i] - fx.pos[i]).powi(2)).sum::<f32>() <= FX_BROADCAST_RADIUS_UU * FX_BROADCAST_RADIUS_UU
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
                }
                l.cfg = next;
                eprintln!("spellbook: live-reloaded {SETTINGS_FILE} (enabled={}, dir={:?}, name='{}')", l.cfg.enabled, l.cfg.glyph.direction, l.cfg.book_name);
                for &p in capable {
                    players::send(p, &encode_config(&l.cfg));
                }
            }
        }
        let world = world_of(gm);
        if world != 0 {
            let Live { books, cfg, .. } = &mut *l;
            match books {
                Some(books) => books.settle(),
                None => *books = Some(Books::open(dir, cfg, world)),
            }
        }
        if l.books.is_some() {
            step_discoveries(&mut l, gm, capable);
        }
        if l.cfg.enabled && l.engram_at.is_none_or(|t| now.duration_since(t) >= ENGRAM_INTERVAL) {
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
        ridden: weak_valid(dino, "Rider") || refers(dino, "CarriedCharacter") || refers(dino, "PassengerPerSeat"),
        is_baby: reflect::get_bool(dino, "bIsBaby") == Some(true),
        cryo_sick: false,
        has_platform_structures: has_saddle_buildings(who.world, dino),
        dist_uu: distance(at, who.pos),
        own: u64::try_from(reflect::get::<i32>(dino, "OwningPlayerID").unwrap_or(0)).is_ok_and(|id| id == who.owner),
    };
    authorize_capture(cfg, who.alive, who.team, &cand).map_err(|e| e.message())?;
    Ok(at)
}

fn title(dino: &DinoSnapshot) -> String {
    if dino.tamed_name.trim().is_empty() { dino.species_name.clone() } else { dino.tamed_name.clone() }
}

/// Left click on a dino with a book: the first time starts discovering it, after that it goes into
/// a free slot.
fn take(l: &mut Live, gm: usize, who: &Sender, capable: &HashSet<Player>, rest: &str) -> Result<String, String> {
    let dk = rest.trim().parse::<u64>().map_err(|_| "usage: take <dino>")?;
    let slots = book_slots(who.body, &l.cfg).ok_or("You need a dino book")?;
    let dino = find_dino_by_key(who.world, dk).ok_or("dino not found")?;
    may_take(&l.cfg, who, dino, dk)?;
    let books = l.books.as_ref().ok_or("Your dino book is still waking up")?;
    if books.vault().known(who.owner, dk).is_some() {
        return put_in_book(l, gm, who, capable, dino, dk, slots);
    }
    if l.discovering.get(&who.p).is_some_and(|f| f.clock.dino == dk) {
        return Ok(String::new());
    }
    let need = discover_secs(dk, level_of(dino), capsule(reflect::obj_class(dino), "CapsuleRadius"), &l.cfg.rules);
    let now = Instant::now();
    let finding = Finding { clock: Discovery::new(dk, need, health(who.body)), dino, paused: false, stepped_at: now, sent_at: now };
    l.discovering.insert(who.p, finding);
    players::send(who.p, &encode_discover(dk, 0.0, false));
    Ok(String::new())
}

fn put_in_book(l: &mut Live, gm: usize, who: &Sender, capable: &HashSet<Player>, dino: usize, dk: u64, slots: usize) -> Result<String, String> {
    let at = may_take(&l.cfg, who, dino, dk)?;
    let books = l.books.as_mut().ok_or("Your dino book is still waking up")?;
    if books.vault().book(who.owner).len() >= slots {
        return Err(Refusal::Full.message());
    }
    let mut snap = snapshot_dino(dino, game_state_network_time(gm), &l.cfg);
    // Safety: a live dino found this tick, on the game thread.
    let data = unsafe { dino_data::capture(dino) }.map_err(|e| format!("could not read the dino: {e}"))?;
    snap.dino_name.clone_from(&data.name);
    snap.name_in_map.clone_from(&data.name_in_map);
    let (name, species_class) = (title(&snap), snap.species_class.clone());
    let id = books
        .vault()
        .store(who.owner, snap, &data.bytes, now_unix_s(), slots, || call_ufunc(dino, "K2_DestroyActor", &[], &[]).is_ok())
        .map_err(|e| e.message())?;
    books.waiting.push(id);
    send_book_list(who.p, books, who.owner, slots);
    l.next_cast_id += 1;
    let fx = WireCastFx {
        cast_id: l.next_cast_id,
        species_class,
        pos: at,
        normal: [0.0, 0.0, 1.0],
        yaw_deg: 0.0,
        radius_uu: 340.0 * l.cfg.glyph.scale.clamp(0.4, 3.0),
        duration_ms: (l.cfg.glyph.rise_secs * 900.0).round().max(600.0) as u32,
        direction: l.cfg.glyph.direction,
    };
    send_fx(capable, &fx);
    Ok(format!("{name} is in your dino book"))
}

/// The clock ran out: remember the dino, and take it if a slot is free.
fn finish_discovery(l: &mut Live, gm: usize, who: &Sender, capable: &HashSet<Player>, dino: usize, dk: u64) -> Result<String, String> {
    may_take(&l.cfg, who, dino, dk)?;
    let slots = book_slots(who.body, &l.cfg).ok_or("You need a dino book")?;
    let snap = snapshot_dino(dino, game_state_network_time(gm), &l.cfg);
    let books = l.books.as_ref().ok_or("Your dino book is still waking up")?;
    books.vault().discover(who.owner, &snap, now_unix_s()).map_err(|e| e.message())?;
    let outcome = put_in_book(l, gm, who, capable, dino, dk, slots);
    if outcome.is_err()
        && let Some(books) = &l.books
    {
        send_book_list(who.p, books, who.owner, slots);
    }
    outcome
}

fn step_discoveries(l: &mut Live, gm: usize, capable: &HashSet<Player>) {
    if !l.cfg.enabled {
        l.discovering.clear();
    }
    if l.discovering.is_empty() {
        return;
    }
    let now = Instant::now();
    let (range, hit_pause) = (l.cfg.rules.capture_range_uu, l.cfg.rules.discover_hit_pause_secs);
    let mut done = Vec::new();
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
            players::send(p, &encode_result(false, "Discovery lost"));
            return false;
        }
        let near = actor_location_arr(f.dino).is_some_and(|at| distance(at, who.pos) <= range);
        let paused = f.clock.step(step.as_secs_f32(), near, health(who.body), hit_pause);
        let finished = f.clock.finished();
        if finished || paused != f.paused || now.duration_since(f.sent_at) >= DISCOVER_SEND {
            players::send(p, &encode_discover(dk, f.clock.progress(), paused));
            (f.paused, f.sent_at) = (paused, now);
        }
        if finished {
            done.push((p, f.dino, dk));
        }
        !finished
    });
    for (p, dino, dk) in done {
        let Some(who) = sender(gm, p) else { continue };
        match finish_discovery(l, gm, &who, capable, dino, dk) {
            Ok(text) => players::send(p, &encode_result(true, &text)),
            Err(text) => players::send(p, &encode_result(false, &text)),
        };
    }
}

fn cast(l: &mut Live, gm: usize, who: &Sender, capable: &HashSet<Player>, rest: &str) -> Result<String, String> {
    let parts: Vec<&str> = rest.split('|').collect();
    let (Some(spell_id), Some(pos), Some(normal), Some(yaw)) = (
        parts.first().and_then(|s| s.trim().parse::<u64>().ok()),
        parts.get(1).and_then(|s| parse_vec3(s)),
        parts.get(2).and_then(|s| parse_vec3(s)),
        parts.get(3).and_then(|s| s.trim().parse::<f32>().ok()).filter(|y| y.is_finite()),
    ) else {
        return Err("usage: cast <dino>|<x,y,z>|<nx,ny,nz>|<yaw>".into());
    };
    let started = Instant::now();
    let cooldown_left_s = l.last_cast.get(&who.p).map_or(0, |&t| {
        let cooldown = Duration::from_secs_f32(l.cfg.rules.cast_cooldown_secs.max(0.0));
        cooldown.saturating_sub(started.duration_since(t)).as_secs_f32().ceil() as u32
    });
    if book_slots(who.body, &l.cfg).is_none() {
        return Err("You need a dino book".into());
    }
    let books = l.books.as_mut().ok_or("Your dino book is still waking up")?;
    let species_class = books.vault().get(who.owner, spell_id).ok_or("That dino is not in your book")?.dino.species_class;
    let check = ReleaseCheck {
        species_class,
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
    let (now_u, gs_net_time, cfg) = (now_unix_s(), game_state_network_time(gm), &l.cfg);
    let spell = books
        .vault()
        .summon(who.owner, spell_id, now_u, |spell, bytes| {
            let class = load_class(&spell.dino.species_path).map_err(|_| "that dino's mod is not loaded on this map")?;
            let data = DinoData { bytes: bytes.to_vec(), name_in_map: spell.dino.name_in_map.clone(), name: spell.dino.dino_name.clone() };
            // Safety: the class, world and controller were just resolved on the game thread.
            let spot = spawn_spot(class, pos, who.pos);
            let actor = unsafe { dino_data::spawn(&data, class, who.world, spot, yaw, who.team, who.p.pc) }.map_err(|e| match e {
                SpawnError::Duplicate => "that dino is already out in this world".to_string(),
                SpawnError::Failed(why) => why,
            })?;
            apply_after_spawn(actor, &spell.dino, now_u, gs_net_time, cfg);
            Ok(())
        })
        .map_err(|e| e.message())?;
    books.waiting.push(spell_id);
    l.last_cast.insert(who.p, started);
    players::send(who.p, &encode_list_del(spell_id));
    l.next_cast_id += 1;
    let fx = WireCastFx {
        cast_id: l.next_cast_id,
        species_class: spell.dino.species_class.clone(),
        pos,
        normal,
        yaw_deg: yaw,
        radius_uu: 380.0 * l.cfg.glyph.scale.clamp(0.4, 3.0),
        duration_ms: ((l.cfg.glyph.rise_secs + l.cfg.glyph.linger_secs) * 1000.0).round() as u32,
        direction: l.cfg.glyph.direction,
    };
    send_fx(capable, &fx);
    Ok(format!("Deployed {}", title(&spell.dino)))
}

pub fn client_command(_dir: &Path, gm: usize, p: Player, capable: &HashSet<Player>, text: &str) {
    let arg = text.strip_prefix(&format!("arkmods {VERB} ")).unwrap_or("").trim();
    let (sub, rest) = arg.split_once(' ').unwrap_or((arg, ""));
    let Some(who) = sender(gm, p) else { return };
    LIVE.with(|cell| {
        let mut l = cell.borrow_mut();
        let slots = book_slots(who.body, &l.cfg).unwrap_or(0);
        let outcome = match sub {
            "list" => {
                if let Some(books) = &l.books {
                    send_book_list(p, books, who.owner, slots);
                }
                return;
            }
            "take" => take(&mut l, gm, &who, capable, rest),
            "cast" => cast(&mut l, gm, &who, capable, rest),
            "fav" => {
                if let (Some(books), Ok(id)) = (&l.books, rest.trim().parse::<u64>()) {
                    match books.vault().toggle_favorite(who.owner, id) {
                        Ok(()) => send_book_list(p, books, who.owner, slots),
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
            // A discovery that just started says so itself.
            Ok(text) if text.is_empty() => return,
            Ok(text) => (true, text),
            Err(text) => (false, text),
        };
        players::send(p, &encode_result(ok, &text));
    });
}
