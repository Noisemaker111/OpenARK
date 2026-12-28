//! Zero-Workshop-Mod Spawn Skin Stripper & Free Virtual "Owned Skins" Wardrobe (Phase 1).
//!
//! Intercepts `AShooterPlayerController::ServerSetSubscribedApp` and `ServerAddAchievementID` via
//! hot-reload-safe `rpc::wrap` to:
//! 1. Capture every owned DLC/achievement skin into `/srv/ark/cluster/owned-skins/<steam64>.json`
//!    (cluster-wide, union-merge only).
//! 2. Force `bPreventDefaultCharacterItems = 1` so emotes, hairstyles, badges, Specimen Implant,
//!    and Gen 2 Federation Exo-Suit still grant cleanly while default spawn skins never clutter pockets.
//! 3. Strip any `bForceNewDefaultCosmetic` stragglers via the verified Hard-DENY / Hard-ALLOW filter.
//! 4. Inject a per-viewer virtual `"Owned Skins"` folder into Cooking Pots, Industrial Cookers, and
//!    Smithies (`FItemNetID { 0x534B_494E, idx }`) so vanilla clients claim any owned skin for 0
//!    resources with zero save pollution and zero interference with "Transfer All".

use ark_contracts::kv::atomic_write_logged;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Magic `ItemID1` (`"SKIN"`) identifying virtual wardrobe items sent to remote stations.
pub const VIRTUAL_SKIN_MAGIC: u32 = 0x534B_494E;
/// Folder name displayed inside Cooking Pot, Industrial Cooker, and Smithy remote inventories.
pub const WARDROBE_FOLDER_NAME: &str = "Owned Skins";
/// Cluster-wide owned-skins persistence directory.
pub const DEFAULT_OWNED_SKINS_DIR: &str = "/srv/ark/cluster/owned-skins";
/// Per-player minimum interval between free skin claims (anti-spam).
pub const CLAIM_COOLDOWN_MS: u64 = 250;
/// Current automatic pocket-sweep version (v2 adds Fireworks & Mini-HLNA unremovable skins).
pub const POCKET_SWEEP_VERSION: u32 = 2;

// `EPrimalItemType::Type` discriminants (verified against ShooterGameServer.pdb).
pub const ITEM_TYPE_MISC_CONSUMABLE: u8 = 0;
pub const ITEM_TYPE_EQUIPMENT: u8 = 1;
pub const ITEM_TYPE_WEAPON: u8 = 2;
pub const ITEM_TYPE_AMMO: u8 = 3;
pub const ITEM_TYPE_STRUCTURE: u8 = 4;
pub const ITEM_TYPE_RESOURCE: u8 = 5;
pub const ITEM_TYPE_SKIN: u8 = 6;
pub const ITEM_TYPE_WEAPON_ATTACHMENT: u8 = 7;
pub const ITEM_TYPE_ARTIFACT: u8 = 8;

// `EPrimalEquipmentType::Type` discriminants (verified against ShooterGameServer.pdb).
pub const EQUIP_TYPE_HAT: u8 = 0;
pub const EQUIP_TYPE_SHIRT: u8 = 1;
pub const EQUIP_TYPE_PANTS: u8 = 2;
pub const EQUIP_TYPE_BOOTS: u8 = 3;
pub const EQUIP_TYPE_GLOVES: u8 = 4;
pub const EQUIP_TYPE_DINO_SADDLE: u8 = 5;
pub const EQUIP_TYPE_TROPHY: u8 = 6;
pub const EQUIP_TYPE_COSTUME: u8 = 7;
pub const EQUIP_TYPE_SHIELD: u8 = 8;
pub const EQUIP_TYPE_WEAPON: u8 = 9;

/// Encodes an owned-skin index into a synthetic `FItemNetID` (`[ItemID1, ItemID2]`).
#[inline]
pub fn encode_virtual_skin_id(idx: usize) -> Option<[u32; 2]> {
    let idx_u32 = u32::try_from(idx).ok()?;
    Some([VIRTUAL_SKIN_MAGIC, idx_u32])
}

/// Decodes a synthetic wardrobe `FItemNetID` back to its `skins` index (or `None` for real items).
#[inline]
pub fn decode_virtual_skin_id(item_id: [u32; 2]) -> Option<usize> {
    (item_id[0] == VIRTUAL_SKIN_MAGIC).then_some(item_id[1] as usize)
}

/// CDO metadata evaluated by the Safe Cosmetic Filter.
#[derive(Debug, Clone)]
pub struct CosmeticCandidate {
    pub class_name: String,
    pub b_allow_removal: bool,
    pub b_is_blueprint: bool,
    pub b_is_engram: bool,
    pub b_is_mission_item: bool,
    pub b_is_item_skin: bool,
    pub item_type: u8,
    pub equip_type: u8,
}

/// Exact Safe Cosmetic Filter verified against ARK's cooked `.uasset` blueprints:
/// - Hard DENY protects Specimen Implant (`PrimalItem_StartingNote*`), blueprints, engrams,
///   mission items, real armor (including Gen 2 Federation Exo-Suit `PrimalItemArmor_Tek*_Gen2`,
///   whose cooked CDO sets `bIsItemSkin = true`!), saddles, real shields (`PrimalItemArmor_*Shield`),
///   real weapons, ammo, structures, resources, consumables, and artifacts.
/// - Hard ALLOW accepts all `PrimalItemSkin_*` and `PrimalItemCostume_*` classes (including
///   `PrimalItemSkin_MiniHLNA` which sets `bAllowRemovalFromInventory = false` + `Equipment/Shield`,
///   `PrimalItemSkin_FlaregunFireworks`, `PrimalItemSkin_RocketLauncherFireworks`, Chibis, masks,
///   and weapon skins) regardless of `MyItemType`/`MyEquipmentType`.
pub fn is_safe_cosmetic(c: &CosmeticCandidate) -> bool {
    // Hard DENY — never strip blueprints, engrams, mission items, Specimen Implant, or real armor.
    if c.b_is_blueprint || c.b_is_engram || c.b_is_mission_item {
        return false;
    }
    if c.class_name.starts_with("PrimalItem_StartingNote")
        || c.class_name.starts_with("PrimalItemArmor_")
    {
        return false;
    }

    let is_skin_or_costume_class = c.class_name.starts_with("PrimalItemSkin_")
        || c.class_name.starts_with("PrimalItemCostume_");
    // Vanilla ARK cooks PrimalItemSkin_MiniHLNA with bAllowRemovalFromInventory = false
    // (and Fireworks skins may override removal/type flags); RemoveItem(..., force_remove = true)
    // cleanly removes them while keeping arbitrary bound/mission items hard-blocked.
    let is_known_unremovable_skin = c.class_name.starts_with("PrimalItemSkin_MiniHLNA")
        || c.class_name.starts_with("PrimalItemSkin_FlaregunFireworks")
        || c.class_name.starts_with("PrimalItemSkin_RocketLauncherFireworks");

    if !c.b_allow_removal && !is_known_unremovable_skin {
        return false;
    }

    // All genuine PrimalItemSkin_* and PrimalItemCostume_* classes are safe cosmetics even when
    // ARK tags their MyItemType as Equipment, MiscConsumable, or Weapon.
    if is_skin_or_costume_class {
        return true;
    }

    // Non-standard (modded) classes still pass strict item-type guards.
    if matches!(
        c.item_type,
        ITEM_TYPE_MISC_CONSUMABLE
            | ITEM_TYPE_WEAPON
            | ITEM_TYPE_AMMO
            | ITEM_TYPE_STRUCTURE
            | ITEM_TYPE_RESOURCE
            | ITEM_TYPE_ARTIFACT
    ) {
        return false;
    }
    if c.item_type == ITEM_TYPE_EQUIPMENT
        && c.equip_type != EQUIP_TYPE_COSTUME
        && !c.b_is_item_skin
    {
        return false;
    }

    // Hard ALLOW
    c.b_is_item_skin
        || c.item_type == ITEM_TYPE_SKIN
        || c.equip_type == EQUIP_TYPE_COSTUME
}

/// Derives a wardrobe UI category (`chibi`, `hat`, `armor`, `weapon`, `saddle`, `other`).
pub fn classify_skin_category(c: &CosmeticCandidate, target_hint: Option<&str>) -> &'static str {
    let lower = c.class_name.to_ascii_lowercase();
    if lower.starts_with("primalitemskin_chibidino_")
        || lower.starts_with("primalitemskin_minihlna")
        || lower.contains("chibi")
    {
        return "chibi";
    }
    if c.equip_type == EQUIP_TYPE_COSTUME || lower.starts_with("primalitemcostume_") {
        return "saddle";
    }
    if let Some(hint) = target_hint {
        let hl = hint.to_ascii_lowercase();
        if hl.contains("helmet") || hl.contains("hat") || hl.contains("glasses") || hl.contains("mask") {
            return "hat";
        }
        if hl.contains("saddle") {
            return "saddle";
        }
        if hl.contains("weapon") || hl.contains("sword") || hl.contains("pike") || hl.contains("torch") || hl.contains("bow") {
            return "weapon";
        }
        if hl.contains("armor") || hl.contains("shirt") || hl.contains("pants") || hl.contains("boots") || hl.contains("gloves") || hl.contains("shield") {
            return "armor";
        }
    }
    if lower.contains("sword")
        || lower.contains("spear")
        || lower.contains("pike")
        || lower.contains("club")
        || lower.contains("torch")
        || lower.contains("weapon")
        || lower.contains("flaregun")
        || lower.contains("rocketlauncher")
        || lower.contains("fireworks")
        || lower.contains("sparkler")
    {
        return "weapon";
    }
    match c.equip_type {
        EQUIP_TYPE_HAT => "hat",
        EQUIP_TYPE_SHIRT | EQUIP_TYPE_PANTS | EQUIP_TYPE_BOOTS | EQUIP_TYPE_GLOVES | EQUIP_TYPE_SHIELD => "armor",
        EQUIP_TYPE_WEAPON => "weapon",
        EQUIP_TYPE_DINO_SADDLE | EQUIP_TYPE_COSTUME => "saddle",
        _ => {
            if lower.contains("hat") || lower.contains("helmet") || lower.contains("glasses") || lower.contains("mask") {
                "hat"
            } else if lower.contains("saddle") || lower.contains("dino") {
                "saddle"
            } else {
                "other"
            }
        }
    }
}

/// True when a remote inventory belongs to a Cooking Pot, Industrial Cooker, or Smithy
/// (including S+ variants), strictly excluding dinos with smithy saddles (Argy, Beaver, etc.).
pub fn is_wardrobe_station(inv_class_name: &str, owner_class_name: &str) -> bool {
    let inv_l = inv_class_name.to_ascii_lowercase();
    let own_l = owner_class_name.to_ascii_lowercase();
    if inv_l.starts_with("dinotamedinventorycomponent")
        || inv_l.contains("dino")
        || own_l.contains("character_bp")
    {
        return false;
    }
    for needle in ["cookingpot", "industrialcooker", "anvilbench", "smithy"] {
        if inv_l.contains(needle) || own_l.contains(needle) {
            return true;
        }
    }
    false
}

/// One persisted owned skin entry inside `/srv/ark/cluster/owned-skins/<steam64>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedSkin {
    pub bp: String,
    pub name: String,
    pub cat: String,
    pub icon: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedSkinsRecord {
    pub steam64: String,
    pub updated_s: u64,
    pub pocket_sweep_version: u32,
    pub skins: Vec<OwnedSkin>,
}

impl OwnedSkinsRecord {
    pub fn empty(steam64: u64, updated_s: u64) -> Self {
        Self {
            steam64: steam64.to_string(),
            updated_s,
            pocket_sweep_version: 0,
            skins: Vec::new(),
        }
    }

    /// True when this player has not yet completed the current `POCKET_SWEEP_VERSION` pass.
    pub fn needs_pocket_sweep(&self) -> bool {
        self.pocket_sweep_version < POCKET_SWEEP_VERSION
    }

    pub fn to_json_pretty(&self) -> String {
        let skins: Vec<Value> = self
            .skins
            .iter()
            .map(|s| {
                json!({
                    "bp": s.bp,
                    "name": s.name,
                    "cat": s.cat,
                    "icon": s.icon,
                })
            })
            .collect();
        let doc = json!({
            "steam64": self.steam64,
            "updated_s": self.updated_s,
            "pocket_sweep_version": self.pocket_sweep_version,
            "initial_pocket_swept": self.pocket_sweep_version > 0,
            "skins": skins,
        });
        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
    }

    pub fn from_json(raw: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(raw).ok()?;
        let steam64 = v.get("steam64")?.as_str()?.to_string();
        let updated_s = v.get("updated_s").and_then(Value::as_u64).unwrap_or(0);
        let pocket_sweep_version = if let Some(ver) = v.get("pocket_sweep_version").and_then(Value::as_u64) {
            u32::try_from(ver).unwrap_or(u32::MAX)
        } else if v.get("initial_pocket_swept").and_then(Value::as_bool).unwrap_or(false) {
            1
        } else {
            0
        };
        let mut skins = Vec::new();
        if let Some(arr) = v.get("skins").and_then(Value::as_array) {
            for item in arr {
                let Some(bp) = item.get("bp").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let name = item.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let cat = item.get("cat").and_then(Value::as_str).unwrap_or("other").to_string();
                let icon = item.get("icon").and_then(Value::as_str).unwrap_or("").to_string();
                skins.push(OwnedSkin { bp: bp.to_string(), name, cat, icon });
            }
        }
        Some(Self { steam64, updated_s, pocket_sweep_version, skins })
    }
}

/// Union-merges `incoming` into `existing` in append-only order so existing virtual indices
/// remain stable for players currently viewing a Wardrobe station. Never removes entries.
/// Returns the number of newly added or metadata-enriched entries.
pub fn union_merge_skins(existing: &mut Vec<OwnedSkin>, incoming: &[OwnedSkin]) -> usize {
    let mut changes = 0usize;
    for skin in incoming {
        if skin.bp.trim().is_empty() {
            continue;
        }
        if let Some(cur) = existing.iter_mut().find(|e| e.bp.eq_ignore_ascii_case(&skin.bp)) {
            if cur.name.is_empty() && !skin.name.is_empty() {
                cur.name = skin.name.clone();
                changes += 1;
            }
            if cur.icon.is_empty() && !skin.icon.is_empty() {
                cur.icon = skin.icon.clone();
                changes += 1;
            }
            if (cur.cat.is_empty() || cur.cat == "other") && !skin.cat.is_empty() && skin.cat != "other" {
                cur.cat = skin.cat.clone();
                changes += 1;
            }
        } else {
            existing.push(skin.clone());
            changes += 1;
        }
    }
    changes
}

pub fn owned_skins_path(dir: &Path, steam64: u64) -> PathBuf {
    dir.join(format!("{steam64}.json"))
}

pub fn load_owned_skins(dir: &Path, steam64: u64) -> OwnedSkinsRecord {
    let path = owned_skins_path(dir, steam64);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| OwnedSkinsRecord::from_json(&raw))
        .unwrap_or_else(|| OwnedSkinsRecord::empty(steam64, 0))
}

/// Union-merges `incoming` skins into `<dir>/<steam64>.json` atomically.
/// Returns `(added_or_updated_count, total_owned_count)`.
pub fn persist_owned_skins_union(
    dir: &Path,
    steam64: u64,
    incoming: &[OwnedSkin],
    now_s: u64,
) -> (usize, usize) {
    let path = owned_skins_path(dir, steam64);
    let existed = path.exists();
    let mut rec = load_owned_skins(dir, steam64);
    let delta = union_merge_skins(&mut rec.skins, incoming);
    if delta > 0 || !existed {
        rec.updated_s = now_s;
        let body = format!("{}\n", rec.to_json_pretty());
        atomic_write_logged("skin_wardrobe", &path, &body);
    }
    (delta, rec.skins.len())
}

/// Records `pocket_sweep_version = POCKET_SWEEP_VERSION` and union-merges any skins captured from
/// the player's existing pocket into `<dir>/<steam64>.json` atomically BEFORE removing them.
pub fn mark_initial_pocket_swept(
    dir: &Path,
    steam64: u64,
    captured: &[OwnedSkin],
    now_s: u64,
) -> (usize, usize) {
    let path = owned_skins_path(dir, steam64);
    let mut rec = load_owned_skins(dir, steam64);
    let delta = union_merge_skins(&mut rec.skins, captured);
    rec.pocket_sweep_version = rec.pocket_sweep_version.max(POCKET_SWEEP_VERSION);
    rec.updated_s = now_s;
    let body = format!("{}\n", rec.to_json_pretty());
    atomic_write_logged("skin_wardrobe", &path, &body);
    (delta, rec.skins.len())
}

/// Per-player cooldown rate limiter for free wardrobe claims.
#[derive(Default)]
pub struct ClaimRateLimiter {
    last_claim_ms: HashMap<u64, u64>,
    cooldown_ms: u64,
}

impl ClaimRateLimiter {
    pub fn new(cooldown_ms: u64) -> Self {
        Self { last_claim_ms: HashMap::new(), cooldown_ms }
    }

    pub fn allow(&mut self, steam64: u64, now_ms: u64) -> bool {
        if let Some(&prev) = self.last_claim_ms.get(&steam64)
            && now_ms.saturating_sub(prev) < self.cooldown_ms
        {
            return false;
        }
        self.last_claim_ms.insert(steam64, now_ms);
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimTarget {
    Index(usize),
    Blueprint(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WardrobeCommand {
    StripSkins,
    SkinsList,
    ClaimSkin(ClaimTarget),
}

/// Parses `arkmods strip_skins`, `arkmods skins_list`, and `arkmods claim_skin <idx|bp>`.
pub fn parse_wardrobe_command(text: &str) -> Option<WardrobeCommand> {
    let rest = text.trim().strip_prefix("arkmods ")?;
    let mut parts = rest.split_whitespace();
    let verb = parts.next()?;
    match verb {
        "strip_skins" => Some(WardrobeCommand::StripSkins),
        "skins_list" => Some(WardrobeCommand::SkinsList),
        "claim_skin" => {
            let arg = parts.next()?.trim();
            if arg.is_empty() {
                return None;
            }
            if let Ok(idx) = arg.parse::<usize>() {
                Some(WardrobeCommand::ClaimSkin(ClaimTarget::Index(idx)))
            } else {
                Some(WardrobeCommand::ClaimSkin(ClaimTarget::Blueprint(arg.to_string())))
            }
        }
        _ => None,
    }
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use crate::rpc::{self, RetryInstall, Wrapped};
    use ark_contracts::kv::{now_unix_ms, now_unix_s};
    use ark_server_abi::offsets::{
        CLASS_CDO, COMP_CACHED_OWNER, FAPPID_ACHIEVEMENT_ID, FAPPID_ACHIEVEMENT_IDS, FAPPID_APP_ID,
        FAPPID_EMOTE_NAME, FAPPID_ITEM_CLASS, FAPPID_ITEM_CLASSES, FAPPID_ITEM_SIZE, FAPPID_PLAYER_ID_STRINGS,
        FRAME_CODE, FRAME_LOCALS, LINUX_CHAR_MY_INVENTORY, LINUX_INV_ITEMS, LINUX_PC_PLAYER_STATE,
        LINUX_PC_UNLOCKED_ACHIEVEMENTS, OBJ_OUTER, PGD_APP_ID_ITEMS, PGD_GENESIS_SEASON_PASS_ITEMS,
        PRIMAL_ITEM_EQUIP_TYPE, PRIMAL_ITEM_FLAGS_50, PRIMAL_ITEM_FLAGS_54, PRIMAL_ITEM_FLAGS_58,
        PRIMAL_ITEM_ID, PRIMAL_ITEM_SKIN_USE_ON, PRIMAL_ITEM_TYPE, PROP_OFFSET, SLOT_PROCESS_EVENT,
        STRUCT_SUPER, TSET_FSTRING_FIND_ID, TSET_FSTRING_FIND_ID_PROLOGUE, prologue_ok,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{
        FString, WeakPtr, is_canonical_ptr, is_valid_uobj, make_fstring, read_fstring, read_tarray,
    };
    use ark_server_abi::world::{
        active_primal_game_data, add_new_item, find_function, load_class, object_asset_path, remove_item,
    };
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicUsize;

    const GENESIS_SEASON_PASS_BIT: i32 = 0x200;

    static ORIG_SET_SUBSCRIBED_APP: AtomicUsize = AtomicUsize::new(0);
    static ORIG_ADD_ACHIEVEMENT_ID: AtomicUsize = AtomicUsize::new(0);
    static ORIG_REQUEST_ACTOR_ITEMS: AtomicUsize = AtomicUsize::new(0);
    static ORIG_TRANSFER_FROM_REMOTE: AtomicUsize = AtomicUsize::new(0);

    struct State {
        install: RetryInstall,
        cached_map_dir: PathBuf,
        skins_dir: PathBuf,
        gm: usize,
        class_cache: HashMap<String, usize>,
        limiter: ClaimRateLimiter,
        swept_checked: HashSet<u64>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State {
            install: RetryInstall::new(),
            cached_map_dir: PathBuf::new(),
            skins_dir: PathBuf::from(DEFAULT_OWNED_SKINS_DIR),
            gm: 0,
            class_cache: HashMap::new(),
            limiter: ClaimRateLimiter::new(CLAIM_COOLDOWN_MS),
            swept_checked: HashSet::new(),
        });
    }

    fn skins_dir_for_map(map_dir: &Path) -> PathBuf {
        // Prefer cluster dir next to /srv/ark/maps/<Map> -> /srv/ark/cluster/owned-skins.
        if let Some(root) = map_dir.parent().and_then(Path::parent) {
            let candidate = root.join("cluster/owned-skins");
            if root.join("cluster").exists() {
                return candidate;
            }
        }
        PathBuf::from(DEFAULT_OWNED_SKINS_DIR)
    }

    pub fn tick(dir: &Path, gm: usize) {
        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.gm = gm;
            if st.cached_map_dir != dir {
                st.cached_map_dir = dir.to_path_buf();
                st.skins_dir = skins_dir_for_map(dir);
            }
            st.install.try_step(|| {
                let hooks: [(&str, &str, &str, rpc::Thunk, &AtomicUsize); 4] = [
                    (
                        "ShooterPlayerController",
                        "ServerSetSubscribedApp",
                        "WARDROBE_ServerSetSubscribedApp",
                        w_set_subscribed_app,
                        &ORIG_SET_SUBSCRIBED_APP,
                    ),
                    (
                        "ShooterPlayerController",
                        "ServerAddAchievementID",
                        "WARDROBE_ServerAddAchievementID",
                        w_add_achievement_id,
                        &ORIG_ADD_ACHIEVEMENT_ID,
                    ),
                    (
                        "ShooterPlayerController",
                        "ServerRequestActorItems",
                        "WARDROBE_ServerRequestActorItems",
                        w_request_actor_items,
                        &ORIG_REQUEST_ACTOR_ITEMS,
                    ),
                    (
                        "ShooterPlayerController",
                        "ServerTransferFromRemoteInventory",
                        "WARDROBE_ServerTransferFromRemoteInventory",
                        w_transfer_from_remote,
                        &ORIG_TRANSFER_FROM_REMOTE,
                    ),
                ];
                let mut hooked = Vec::new();
                for (cls, func, key, wrapper, orig) in hooks {
                    match rpc::wrap(cls, func, key, wrapper, orig) {
                        Wrapped::NoClass => return false,
                        Wrapped::Failed(why) => eprintln!("livemods: skin_wardrobe: {why}; skipping"),
                        Wrapped::Ok => hooked.push(func),
                    }
                }
                eprintln!("livemods: skin_wardrobe active on: {}", hooked.join(", "));
                true
            });
        });
        sweep_existing_pockets_once(gm);
    }

    /// One-time automatic pocket cleanup per player per `POCKET_SWEEP_VERSION`:
    /// captures every safe unequipped cosmetic already sitting in a player's pocket into
    /// `owned-skins/<steam64>.json` FIRST, then removes them from the pocket so existing
    /// characters are cleaned up immediately when the feature or filter upgrades — without
    /// ever stripping skins the player intentionally claims from their wardrobe later.
    fn sweep_existing_pockets_once(gm: usize) {
        if !unsafe { is_valid_uobj(gm) } {
            return;
        }
        let skins_dir = STATE.with(|s| s.borrow().skins_dir.clone());
        let on = players::connected(gm);
        for p in on {
            let steam64 = players::steam_id_with_gm(gm, p);
            if steam64 == 0 {
                continue;
            }
            let already_checked = STATE.with(|s| s.borrow().swept_checked.contains(&steam64));
            if already_checked {
                continue;
            }
            let rec = load_owned_skins(&skins_dir, steam64);
            if !rec.needs_pocket_sweep() {
                STATE.with(|s| {
                    s.borrow_mut().swept_checked.insert(steam64);
                });
                continue;
            }
            let inv = resolve_player_inventory(p.pc);
            if inv == 0 {
                continue;
            }
            let off = reflect::offset(inv, "InventoryItems").unwrap_or(LINUX_INV_ITEMS);
            let (data, num) = unsafe { read_tarray(inv + off) };
            let mut candidates: Vec<([u32; 2], OwnedSkin)> = Vec::new();
            if !data.is_null() && num > 0 && num <= 10_000 {
                let ptrs = data as *const usize;
                for i in 0..num {
                    let item = unsafe { *ptrs.add(i) };
                    if !unsafe { is_valid_uobj(item) } {
                        continue;
                    }
                    // Never strip real blueprints, engrams, or equipped items on the instance.
                    if reflect::get_bool(item, "bIsBlueprint") == Some(true)
                        || reflect::get_bool(item, "bIsEngram") == Some(true)
                        || reflect::get_bool(item, "bEquippedItem") == Some(true)
                        || is_dyed_or_named(item)
                    {
                        continue;
                    }
                    let cls = reflect::obj_class(item);
                    let Some((_, skin)) = cosmetic_candidate_for_class(cls) else {
                        continue;
                    };
                    let id_off = reflect::offset(item, "ItemID").unwrap_or(PRIMAL_ITEM_ID);
                    let item_id = unsafe { std::ptr::read_unaligned((item + id_off) as *const [u32; 2]) };
                    if item_id != [0, 0] {
                        candidates.push((item_id, skin));
                    }
                }
            }
            let captured: Vec<OwnedSkin> = candidates.iter().map(|(_, s)| s.clone()).collect();
            let (_, total_owned) = mark_initial_pocket_swept(&skins_dir, steam64, &captured, now_unix_s());
            let mut stripped = 0usize;
            for (item_id, _) in candidates {
                if remove_item(inv, item_id, true, false) {
                    stripped += 1;
                }
            }
            STATE.with(|s| {
                s.borrow_mut().swept_checked.insert(steam64);
            });
            if stripped > 0 {
                let msg = format!("Moved {stripped} skin(s) out of your pocket — claim anytime free in a Cooking Pot or Smithy");
                send_hud_notice(p.pc, &msg, 5.0);
            }
            eprintln!(
                "livemods: skin_wardrobe: pocket sweep v{POCKET_SWEEP_VERSION} for {} ({steam64}): moved={stripped} total_owned={total_owned}",
                players::name(p)
            );
        }
    }

    fn resolve_pc_steam64(pc: usize) -> u64 {
        if !unsafe { is_valid_uobj(pc) } {
            return 0;
        }
        let ps = reflect::get::<usize>(pc, "PlayerState")
            .filter(|&p| is_canonical_ptr(p))
            .unwrap_or_else(|| unsafe { *((pc + LINUX_PC_PLAYER_STATE) as *const usize) });
        if !is_canonical_ptr(ps) {
            return 0;
        }
        let gm = STATE.with(|s| s.borrow().gm);
        players::steam_id_with_gm(gm, Player { state: ps, pc })
    }

    fn resolve_player_inventory(pc: usize) -> usize {
        let survivor = ark_server_abi::survivor::survivor(pc).map_or(0, ark_modkit::Survivor::ptr);
        if !unsafe { is_valid_uobj(survivor) } {
            return 0;
        }
        let inv = reflect::get::<usize>(survivor, "MyInventoryComponent")
            .filter(|&p| is_canonical_ptr(p))
            .unwrap_or_else(|| unsafe { *((survivor + LINUX_CHAR_MY_INVENTORY) as *const usize) });
        if unsafe { is_valid_uobj(inv) } { inv } else { 0 }
    }

    fn snapshot_inventory_ids(inv: usize) -> HashSet<[u32; 2]> {
        let mut ids = HashSet::new();
        if !unsafe { is_valid_uobj(inv) } {
            return ids;
        }
        let off = reflect::offset(inv, "InventoryItems").unwrap_or(LINUX_INV_ITEMS);
        let (data, num) = unsafe { read_tarray(inv + off) };
        if data.is_null() || num == 0 || num > 10_000 {
            return ids;
        }
        let ptrs = data as *const usize;
        for i in 0..num {
            let item = unsafe { *ptrs.add(i) };
            if unsafe { is_valid_uobj(item) } {
                let id_off = reflect::offset(item, "ItemID").unwrap_or(PRIMAL_ITEM_ID);
                let id = unsafe { std::ptr::read_unaligned((item + id_off) as *const [u32; 2]) };
                if id != [0, 0] {
                    ids.insert(id);
                }
            }
        }
        ids
    }

    /// The wardrobe gives a skin back new: one its owner dyed or named stays with them.
    fn is_dyed_or_named(item: usize) -> bool {
        reflect::get::<[i16; 6]>(item, "ItemColorID").is_some_and(|c| c != [0; 6])
            || reflect::get_fstring(item, "CustomItemName").is_some_and(|n| !n.trim().is_empty())
    }

    fn cosmetic_candidate_for_class(cls: usize) -> Option<(CosmeticCandidate, OwnedSkin)> {
        if !is_canonical_ptr(cls) {
            return None;
        }
        let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
        if !is_canonical_ptr(cdo) {
            return None;
        }
        let class_name = reflect::obj_name(cls);
        if class_name.is_empty() {
            return None;
        }
        let flags50 = unsafe { *((cdo + PRIMAL_ITEM_FLAGS_50) as *const u32) };
        let flags54 = unsafe { *((cdo + PRIMAL_ITEM_FLAGS_54) as *const u32) };
        let flags58 = unsafe { *((cdo + PRIMAL_ITEM_FLAGS_58) as *const u32) };

        let b_is_mission_item = reflect::get_bool(cdo, "bIsMisssionItem").unwrap_or((flags50 & (1 << 24)) != 0);
        let b_is_blueprint = reflect::get_bool(cdo, "bIsBlueprint").unwrap_or((flags50 & (1 << 26)) != 0);
        let b_is_engram = reflect::get_bool(cdo, "bIsEngram").unwrap_or((flags50 & (1 << 29)) != 0);
        let b_allow_removal = reflect::get_bool(cdo, "bAllowRemovalFromInventory").unwrap_or((flags54 & (1 << 18)) != 0);
        let b_is_item_skin = reflect::get_bool(cdo, "bIsItemSkin").unwrap_or((flags58 & (1 << 8)) != 0);
        let item_type = reflect::get::<u8>(cdo, "MyItemType")
            .unwrap_or_else(|| unsafe { *((cdo + PRIMAL_ITEM_TYPE) as *const u8) });
        let equip_type = reflect::get::<u8>(cdo, "MyEquipmentType")
            .unwrap_or_else(|| unsafe { *((cdo + PRIMAL_ITEM_EQUIP_TYPE) as *const u8) });

        let cand = CosmeticCandidate {
            class_name: class_name.clone(),
            b_allow_removal,
            b_is_blueprint,
            b_is_engram,
            b_is_mission_item,
            b_is_item_skin,
            item_type,
            equip_type,
        };
        if !is_safe_cosmetic(&cand) {
            return None;
        }
        let bp = object_asset_path(cls)?;
        let target_hint = first_skin_target_name(cdo);
        let cat = classify_skin_category(&cand, target_hint.as_deref()).to_string();
        let name = reflect::get_fstring(cdo, "DescriptiveNameBase")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| friendly_skin_name(&class_name));
        let icon = reflect::get::<usize>(cdo, "ItemIcon")
            .filter(|&p| is_canonical_ptr(p))
            .and_then(object_asset_path)
            .unwrap_or_default();
        Some((cand, OwnedSkin { bp, name, cat, icon }))
    }

    fn first_skin_target_name(cdo: usize) -> Option<String> {
        let off = reflect::offset(cdo, "ItemSkinUseOnItemClasses").unwrap_or(PRIMAL_ITEM_SKIN_USE_ON);
        let (data, num) = unsafe { read_tarray(cdo + off) };
        if data.is_null() || num == 0 || num > 256 {
            return None;
        }
        let first_cls = unsafe { *(data as *const usize) };
        if !is_canonical_ptr(first_cls) {
            return None;
        }
        Some(reflect::obj_name(first_cls))
    }

    fn friendly_skin_name(class_name: &str) -> String {
        let s = class_name
            .strip_prefix("PrimalItemSkin_")
            .or_else(|| class_name.strip_prefix("PrimalItemCostume_"))
            .unwrap_or(class_name);
        s.strip_suffix("_C").unwrap_or(s).replace('_', " ")
    }

    fn tset_contains_fstring(tset_addr: usize, fstring_addr: usize) -> bool {
        static OK: OnceLock<bool> = OnceLock::new();
        let ok = *OK.get_or_init(|| unsafe { prologue_ok(TSET_FSTRING_FIND_ID, TSET_FSTRING_FIND_ID_PROLOGUE) });
        if !ok || !is_canonical_ptr(tset_addr) || !is_canonical_ptr(fstring_addr) {
            return false;
        }
        let f: extern "C" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(TSET_FSTRING_FIND_ID) };
        f(tset_addr, fstring_addr) >= 0
    }

    fn collect_appid_entry_skins(entry_base: usize, out: &mut Vec<OwnedSkin>) {
        let single_cls = unsafe { *((entry_base + FAPPID_ITEM_CLASS) as *const usize) };
        if let Some((_, skin)) = cosmetic_candidate_for_class(single_cls) {
            out.push(skin);
        }
        let (cdata, cnum) = unsafe { read_tarray(entry_base + FAPPID_ITEM_CLASSES) };
        if !cdata.is_null() && cnum > 0 && cnum <= 256 {
            let ptrs = cdata as *const usize;
            for j in 0..cnum {
                let cls = unsafe { *ptrs.add(j) };
                if let Some((_, skin)) = cosmetic_candidate_for_class(cls) {
                    out.push(skin);
                }
            }
        }
    }

    fn appid_entry_matches_player(entry_base: usize, pc: usize, app_id_mask: i32, steam64_str: &str) -> bool {
        // 1. PlayerIDStrings match (exclusive/dev skins)
        let (pdata, pnum) = unsafe { read_tarray(entry_base + FAPPID_PLAYER_ID_STRINGS) };
        if !pdata.is_null() && pnum > 0 && pnum <= 1024 {
            let mut matched_id = false;
            for j in 0..pnum {
                let s = unsafe { read_fstring((pdata as usize) + j * 16) };
                if s == steam64_str {
                    matched_id = true;
                    break;
                }
            }
            if !matched_id {
                return false;
            }
        }

        // 2. AppID bitmask match
        let entry_app_id = unsafe { *((entry_base + FAPPID_APP_ID) as *const i32) };
        if entry_app_id > 0 && (app_id_mask & entry_app_id) != 0 {
            return true;
        }

        // 3. AchievementID or AchievementIDs match against PC->UnlockedAchievements
        let ach_set = pc + LINUX_PC_UNLOCKED_ACHIEVEMENTS;
        let single_ach_num = unsafe { *((entry_base + FAPPID_ACHIEVEMENT_ID + 8) as *const i32) };
        if single_ach_num > 1 && tset_contains_fstring(ach_set, entry_base + FAPPID_ACHIEVEMENT_ID) {
            return true;
        }
        let (adata, anum) = unsafe { read_tarray(entry_base + FAPPID_ACHIEVEMENT_IDS) };
        if !adata.is_null() && anum > 0 && anum <= 128 {
            for j in 0..anum {
                let elem = (adata as usize) + j * 16;
                let elem_num = unsafe { *((elem + 8) as *const i32) };
                if elem_num > 1 && tset_contains_fstring(ach_set, elem) {
                    return true;
                }
            }
        }

        // Entries with neither AppID, Achievement, nor Emote constraints (unconditional or PlayerID-matched cosmetics).
        let emote_idx = unsafe { *((entry_base + FAPPID_EMOTE_NAME) as *const i32) };
        entry_app_id == 0 && single_ach_num <= 1 && anum == 0 && emote_idx == 0
    }

    fn capture_subscribed_app_skins(pc: usize, steam64: u64, app_id_mask: i32) -> Vec<OwnedSkin> {
        let mut out = Vec::new();
        let pgd = active_primal_game_data();
        if !is_canonical_ptr(pgd) {
            return out;
        }
        let steam64_str = steam64.to_string();
        let app_off = reflect::offset(pgd, "AppIDItems").unwrap_or(PGD_APP_ID_ITEMS);
        let (data, num) = unsafe { read_tarray(pgd + app_off) };
        if !data.is_null() && num > 0 && num <= 4096 {
            for i in 0..num {
                let entry_base = (data as usize) + i * FAPPID_ITEM_SIZE;
                if appid_entry_matches_player(entry_base, pc, app_id_mask, &steam64_str) {
                    collect_appid_entry_skins(entry_base, &mut out);
                }
            }
        }
        if (app_id_mask & GENESIS_SEASON_PASS_BIT) != 0 {
            let gen_off = reflect::offset(pgd, "GenesisSeasonPassItems").unwrap_or(PGD_GENESIS_SEASON_PASS_ITEMS);
            let (gdata, gnum) = unsafe { read_tarray(pgd + gen_off) };
            if !gdata.is_null() && gnum > 0 && gnum <= 256 {
                let ptrs = gdata as *const usize;
                for i in 0..gnum {
                    let cls = unsafe { *ptrs.add(i) };
                    if let Some((_, skin)) = cosmetic_candidate_for_class(cls) {
                        out.push(skin);
                    }
                }
            }
        }
        out
    }

    fn capture_achievement_skins(ach_id: &str) -> Vec<OwnedSkin> {
        let mut out = Vec::new();
        if ach_id.is_empty() {
            return out;
        }
        let pgd = active_primal_game_data();
        if !is_canonical_ptr(pgd) {
            return out;
        }
        let app_off = reflect::offset(pgd, "AppIDItems").unwrap_or(PGD_APP_ID_ITEMS);
        let (data, num) = unsafe { read_tarray(pgd + app_off) };
        if data.is_null() || num == 0 || num > 4096 {
            return out;
        }
        for i in 0..num {
            let entry_base = (data as usize) + i * FAPPID_ITEM_SIZE;
            let single = unsafe { read_fstring(entry_base + FAPPID_ACHIEVEMENT_ID) };
            let mut matched = !single.is_empty() && single.eq_ignore_ascii_case(ach_id);
            if !matched {
                let (adata, anum) = unsafe { read_tarray(entry_base + FAPPID_ACHIEVEMENT_IDS) };
                if !adata.is_null() && anum > 0 && anum <= 128 {
                    for j in 0..anum {
                        let s = unsafe { read_fstring((adata as usize) + j * 16) };
                        if !s.is_empty() && s.eq_ignore_ascii_case(ach_id) {
                            matched = true;
                            break;
                        }
                    }
                }
            }
            if matched {
                collect_appid_entry_skins(entry_base, &mut out);
            }
        }
        out
    }

    /// Strips any newly added safe-cosmetic items from `inv` whose `FItemNetID` was NOT in `before_ids`,
    /// returning the captured `OwnedSkin` records for persistence / notification.
    fn strip_new_cosmetic_stragglers(inv: usize, before_ids: &HashSet<[u32; 2]>) -> Vec<OwnedSkin> {
        let mut stripped = Vec::new();
        if !unsafe { is_valid_uobj(inv) } {
            return stripped;
        }
        let off = reflect::offset(inv, "InventoryItems").unwrap_or(LINUX_INV_ITEMS);
        let (data, num) = unsafe { read_tarray(inv + off) };
        if data.is_null() || num == 0 || num > 10_000 {
            return stripped;
        }
        let ptrs = data as *const usize;
        let snapshot: Vec<usize> = (0..num)
            .map(|i| unsafe { *ptrs.add(i) })
            .filter(|&it| unsafe { is_valid_uobj(it) })
            .collect();

        for item in snapshot {
            let id_off = reflect::offset(item, "ItemID").unwrap_or(PRIMAL_ITEM_ID);
            let item_id = unsafe { std::ptr::read_unaligned((item + id_off) as *const [u32; 2]) };
            if item_id == [0, 0] || before_ids.contains(&item_id) {
                continue;
            }
            let cls = reflect::obj_class(item);
            let Some((_, skin)) = cosmetic_candidate_for_class(cls) else {
                continue;
            };
            if remove_item(inv, item_id, true, false) {
                stripped.push(skin);
            }
        }
        stripped
    }

    /// One stock HUD line on `pc`'s screen (`ClientServerNotificationSingle`) for `secs` seconds;
    /// every client shows it, with or without OpenARK.
    pub fn send_hud_notice(pc: usize, msg: &str, secs: f32) {
        if !unsafe { is_valid_uobj(pc) } {
            return;
        }
        let mut cls = reflect::obj_class(pc);
        let mut func = 0usize;
        for _ in 0..32 {
            if !is_canonical_ptr(cls) || func != 0 {
                break;
            }
            func = find_function(cls, "ClientServerNotificationSingle");
            cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
        }
        if !is_canonical_ptr(func) {
            return;
        }
        // ShooterPlayerController_eventClientServerNotificationSingle_Parms (64 bytes):
        // +0x00 FString MessageText, +0x10 FLinearColor (rgba), +0x20 f32 DisplayScale, +0x24 f32 DisplayTime
        let (_wide, fs) = make_fstring(msg);
        let mut parms = [0u64; 10];
        let base = parms.as_mut_ptr() as usize;
        unsafe {
            std::ptr::write(base as *mut FString, fs);
            *((base + 0x10) as *mut [f32; 4]) = [0.45, 0.92, 0.72, 1.0];
            *((base + 0x20) as *mut f32) = 1.25;
            *((base + 0x24) as *mut f32) = secs;
            let vt = *(pc as *const *const usize);
            if !vt.is_null() {
                let process: extern "C" fn(usize, usize, usize) = std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT));
                process(pc, func, base);
            }
        }
    }

    extern "C" fn w_set_subscribed_app(this: usize, stack: usize, result: usize) {
        let native_locals = (stack != 0 && unsafe { *((stack + FRAME_CODE) as *const usize) } == 0)
            .then(|| unsafe { *((stack + FRAME_LOCALS) as *const usize) })
            .filter(|&l| is_canonical_ptr(l));
        let Some(locals) = native_locals.filter(|_| unsafe { is_valid_uobj(this) }) else {
            rpc::call_orig(&ORIG_SET_SUBSCRIBED_APP, this, stack, result);
            return;
        };

        let app_id_mask = unsafe { *(locals as *const i32) };
        let steam64 = resolve_pc_steam64(this);
        let skins_dir = STATE.with(|s| s.borrow().skins_dir.clone());
        let mut captured = if steam64 != 0 {
            capture_subscribed_app_skins(this, steam64, app_id_mask)
        } else {
            Vec::new()
        };

        let player_inv = resolve_player_inventory(this);
        let before_ids = snapshot_inventory_ids(player_inv);

        // Force bPreventDefaultItems = 1 so emotes/hairstyles/badges/Implant/Gen2 Exo-Suit still grant,
        // while default spawn skins never clutter the player's inventory.
        unsafe { *((locals + 0x04) as *mut u8) = 1 };
        rpc::call_orig(&ORIG_SET_SUBSCRIBED_APP, this, stack, result);

        // Catch & strip any bForceNewDefaultCosmetic == true stragglers that bypassed bPrevent.
        let post_inv = if player_inv != 0 { player_inv } else { resolve_player_inventory(this) };
        let stragglers = strip_new_cosmetic_stragglers(post_inv, &before_ids);
        let stripped_cnt = stragglers.len();
        captured.extend(stragglers);

        if steam64 != 0 && !captured.is_empty() {
            let (delta, total) = persist_owned_skins_union(&skins_dir, steam64, &captured, now_unix_s());
            if delta > 0 || stripped_cnt > 0 {
                eprintln!(
                    "livemods: skin_wardrobe: steam64={steam64} captured +{delta} skins (total={total}, stripped_stragglers={stripped_cnt})"
                );
            }
        }
    }

    extern "C" fn w_add_achievement_id(this: usize, stack: usize, result: usize) {
        let native_locals = (stack != 0 && unsafe { *((stack + FRAME_CODE) as *const usize) } == 0)
            .then(|| unsafe { *((stack + FRAME_LOCALS) as *const usize) })
            .filter(|&l| is_canonical_ptr(l));
        let Some(locals) = native_locals.filter(|_| unsafe { is_valid_uobj(this) }) else {
            rpc::call_orig(&ORIG_ADD_ACHIEVEMENT_ID, this, stack, result);
            return;
        };

        let ach_id = unsafe { read_fstring(locals) };
        let b_is_on_spawn = unsafe { *((locals + 0x10) as *const u8) };
        let steam64 = resolve_pc_steam64(this);
        let skins_dir = STATE.with(|s| s.borrow().skins_dir.clone());
        let mut captured = capture_achievement_skins(&ach_id);

        if b_is_on_spawn == 0 {
            let player_inv = resolve_player_inventory(this);
            let before_ids = snapshot_inventory_ids(player_inv);
            rpc::call_orig(&ORIG_ADD_ACHIEVEMENT_ID, this, stack, result);
            let post_inv = if player_inv != 0 { player_inv } else { resolve_player_inventory(this) };
            let stragglers = strip_new_cosmetic_stragglers(post_inv, &before_ids);
            for s in &stragglers {
                send_hud_notice(this, &format!("Unlocked {} — available free in your Wardrobe", s.name), 5.0);
            }
            captured.extend(stragglers);
        } else {
            rpc::call_orig(&ORIG_ADD_ACHIEVEMENT_ID, this, stack, result);
        }

        if steam64 != 0 && !captured.is_empty() {
            let (delta, total) = persist_owned_skins_union(&skins_dir, steam64, &captured, now_unix_s());
            if delta > 0 {
                eprintln!(
                    "livemods: skin_wardrobe: achievement '{ach_id}' for {steam64} recorded +{delta} skins (total={total})"
                );
            }
        }
    }

    struct AddToFolderLayout {
        func: usize,
        inv_off: usize,
        info_off: usize,
        equip_off: usize,
        hud_off: usize,
        folder_off: usize,
    }

    fn find_add_to_folder_func(pc: usize) -> Option<&'static AddToFolderLayout> {
        static CACHE: OnceLock<Option<AddToFolderLayout>> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                let mut cls = reflect::obj_class(pc);
                let mut func = 0usize;
                for _ in 0..32 {
                    if !is_canonical_ptr(cls) || func != 0 {
                        break;
                    }
                    func = find_function(cls, "ClientAddActorItemToFolder");
                    cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
                }
                if !is_canonical_ptr(func) {
                    return None;
                }
                let prop_off = |name: &str, fallback: usize| -> usize {
                    let p = reflect::property(func, name);
                    if is_canonical_ptr(p) {
                        let o = unsafe { *((p + PROP_OFFSET) as *const i32) };
                        if o >= 0 {
                            return o as usize;
                        }
                    }
                    fallback
                };
                // Verified against ShooterPlayerController_eventClientAddActorItemToFolder_Parms (464 B).
                let inv_off = prop_off("forInventory", 0x00);
                let info_off = prop_off("itemInfo", 0x08);
                let equip_off = prop_off("bEquipItem", 0x1b8);
                let hud_off = prop_off("ShowHUDNotification", 0x1b9);
                let folder_off = prop_off("ToFolder", 0x1c0);
                if folder_off + 16 > 512 || info_off + 432 > 512 {
                    return None;
                }
                Some(AddToFolderLayout { func, inv_off, info_off, equip_off, hud_off, folder_off })
            })
            .as_ref()
    }

    fn resolve_skin_class_cached(bp: &str) -> usize {
        if let Some(cls) = STATE.with(|s| s.borrow().class_cache.get(bp).copied())
            && is_canonical_ptr(cls)
        {
            return cls;
        }
        let Ok(cls) = load_class(bp) else {
            return 0;
        };
        if is_canonical_ptr(cls) {
            STATE.with(|s| {
                s.borrow_mut().class_cache.insert(bp.to_string(), cls);
            });
            cls
        } else {
            0
        }
    }

    fn send_virtual_skin_to_folder(pc: usize, remote_inv: usize, skin_cls: usize, idx: usize) -> bool {
        let Some(layout) = find_add_to_folder_func(pc) else {
            return false;
        };
        let Some(item_id) = encode_virtual_skin_id(idx) else {
            return false;
        };
        let (_desc_w, desc_fs) = make_fstring("Owned Skin — Double-click or press T to claim FREE (0 cost)");
        let (_folder_w, folder_fs) = make_fstring(WARDROBE_FOLDER_NAME);

        // 512-byte u64-aligned parameter buffer covering ShooterPlayerController_eventClientAddActorItemToFolder_Parms (464 B).
        let mut parms = [0u64; 64];
        let base = parms.as_mut_ptr() as usize;
        let info = base + layout.info_off;
        unsafe {
            *((base + layout.inv_off) as *mut usize) = remote_inv;
            // FItemNetInfo fields (verified against ShooterGameServer.pdb):
            // +0x00 ItemArchetype, +0x08 ItemID, +0x10 ItemQuantity, +0x38 CustomItemDescription,
            // +0x60 bit5 bAllowRemovalFromInventory, +0x128 LastOwnerPlayer (-1, 0)
            *(info as *mut usize) = skin_cls;
            std::ptr::write_unaligned((info + 0x08) as *mut [u32; 2], item_id);
            *((info + 0x10) as *mut u32) = 1;
            std::ptr::write((info + 0x38) as *mut FString, desc_fs);
            *((info + 0x60) as *mut u32) = 1 << 5;
            std::ptr::write((info + 0x128) as *mut WeakPtr, WeakPtr { object_index: -1, serial_number: 0 });
            *((base + layout.equip_off) as *mut u8) = 0;
            *((base + layout.hud_off) as *mut u8) = 0;
            std::ptr::write((base + layout.folder_off) as *mut FString, folder_fs);

            let vt = *(pc as *const *const usize);
            if vt.is_null() {
                return false;
            }
            let process: extern "C" fn(usize, usize, usize) = std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT));
            process(pc, layout.func, base);
        }
        true
    }

    fn inv_owner_class_name(inv: usize) -> String {
        let cached_owner = unsafe { *((inv + COMP_CACHED_OWNER) as *const usize) };
        if unsafe { is_valid_uobj(cached_owner) } {
            return reflect::class_name(cached_owner);
        }
        let outer = unsafe { *((inv + OBJ_OUTER) as *const usize) };
        if unsafe { is_valid_uobj(outer) } {
            return reflect::class_name(outer);
        }
        String::new()
    }

    extern "C" fn w_request_actor_items(this: usize, stack: usize, result: usize) {
        let native_locals = (stack != 0 && unsafe { *((stack + FRAME_CODE) as *const usize) } == 0)
            .then(|| unsafe { *((stack + FRAME_LOCALS) as *const usize) })
            .filter(|&l| is_canonical_ptr(l));
        let Some(locals) = native_locals.filter(|_| unsafe { is_valid_uobj(this) }) else {
            rpc::call_orig(&ORIG_REQUEST_ACTOR_ITEMS, this, stack, result);
            return;
        };

        let for_inv = unsafe { *(locals as *const usize) };
        let b_inventory_items = unsafe { *((locals + 0x08) as *const u8) };

        // Convert any pre-stacking-mod items in this inventory BEFORE vanilla replicates it to the viewer.
        if b_inventory_items != 0 && unsafe { is_valid_uobj(for_inv) } {
            crate::item_remap::convert_single_inventory(for_inv);
        }

        rpc::call_orig(&ORIG_REQUEST_ACTOR_ITEMS, this, stack, result);

        if b_inventory_items == 0 || !unsafe { is_valid_uobj(for_inv) } {
            return;
        }
        let inv_cls = reflect::class_name(for_inv);
        let owner_cls = inv_owner_class_name(for_inv);
        if !is_wardrobe_station(&inv_cls, &owner_cls) {
            return;
        }
        let steam64 = resolve_pc_steam64(this);
        if steam64 == 0 {
            return;
        }
        let skins_dir = STATE.with(|s| s.borrow().skins_dir.clone());
        let rec = load_owned_skins(&skins_dir, steam64);
        for (idx, skin) in rec.skins.iter().enumerate() {
            let cls = resolve_skin_class_cached(&skin.bp);
            if cls != 0 {
                let _ = send_virtual_skin_to_folder(this, for_inv, cls, idx);
            }
        }
    }

    fn grant_owned_skin(pc: usize, steam64: u64, target: &ClaimTarget) -> Result<String, String> {
        let allowed = STATE.with(|s| s.borrow_mut().limiter.allow(steam64, now_unix_ms()));
        if !allowed {
            return Err("claim rate-limited".into());
        }
        let skins_dir = STATE.with(|s| s.borrow().skins_dir.clone());
        let rec = load_owned_skins(&skins_dir, steam64);
        let skin = match target {
            ClaimTarget::Index(idx) => rec.skins.get(*idx),
            ClaimTarget::Blueprint(bp) => rec.skins.iter().find(|s| s.bp.eq_ignore_ascii_case(bp)),
        }
        .ok_or_else(|| "skin not owned".to_string())?;
        let cls = resolve_skin_class_cached(&skin.bp);
        if cls == 0 {
            return Err(format!("could not load skin class {}", skin.bp));
        }
        if cosmetic_candidate_for_class(cls).is_none() {
            return Err("refused non-cosmetic class".into());
        }
        let player_inv = resolve_player_inventory(pc);
        if player_inv == 0 {
            return Err("player inventory unavailable".into());
        }
        let item = add_new_item(cls, player_inv, 1, true, false);
        if item == 0 {
            return Err("AddNewItem returned null".into());
        }
        Ok(skin.name.clone())
    }

    extern "C" fn w_transfer_from_remote(this: usize, stack: usize, result: usize) {
        let native_locals = (stack != 0 && unsafe { *((stack + FRAME_CODE) as *const usize) } == 0)
            .then(|| unsafe { *((stack + FRAME_LOCALS) as *const usize) })
            .filter(|&l| is_canonical_ptr(l));
        if let Some(locals) = native_locals.filter(|_| unsafe { is_valid_uobj(this) }) {
            let item_id = unsafe { std::ptr::read_unaligned((locals + 0x08) as *const [u32; 2]) };
            if let Some(skin_idx) = decode_virtual_skin_id(item_id) {
                let steam64 = resolve_pc_steam64(this);
                if steam64 != 0 {
                    match grant_owned_skin(this, steam64, &ClaimTarget::Index(skin_idx)) {
                        Ok(name) => {
                            eprintln!("livemods: skin_wardrobe: {steam64} claimed free '{name}' (idx={skin_idx})");
                        }
                        Err(why) => {
                            eprintln!("livemods: skin_wardrobe: claim idx={skin_idx} for {steam64} skipped ({why})");
                        }
                    }
                }
                // Intercepted virtual item: do NOT forward to vanilla ServerTransferFromRemoteInventory.
                return;
            }
        }
        rpc::call_orig(&ORIG_TRANSFER_FROM_REMOTE, this, stack, result);
    }

    /// Handles `arkmods strip_skins`, `arkmods skins_list`, and `arkmods claim_skin <idx|bp>`.
    pub fn client_command(gm: usize, p: Player, text: &str) -> bool {
        let Some(cmd) = parse_wardrobe_command(text) else {
            return false;
        };
        let steam64 = players::steam_id_with_gm(gm, p);
        if steam64 == 0 {
            eprintln!("livemods: skin_wardrobe: no Steam64 for {}", players::name(p));
            return true;
        }
        let skins_dir = STATE.with(|s| s.borrow().skins_dir.clone());
        match cmd {
            WardrobeCommand::StripSkins => {
                let rec = load_owned_skins(&skins_dir, steam64);
                let inv = resolve_player_inventory(p.pc);
                if inv == 0 {
                    return true;
                }
                let off = reflect::offset(inv, "InventoryItems").unwrap_or(LINUX_INV_ITEMS);
                let (data, num) = unsafe { read_tarray(inv + off) };
                let mut stripped = 0usize;
                let mut newly_recorded = Vec::new();
                if !data.is_null() && num > 0 && num <= 10_000 {
                    let ptrs = data as *const usize;
                    let snapshot: Vec<usize> = (0..num)
                        .map(|i| unsafe { *ptrs.add(i) })
                        .filter(|&it| unsafe { is_valid_uobj(it) })
                        .collect();
                    for item in snapshot {
                        let cls = reflect::obj_class(item);
                        let Some((_, skin)) = cosmetic_candidate_for_class(cls) else {
                            continue;
                        };
                        let owned = rec.skins.iter().any(|s| s.bp.eq_ignore_ascii_case(&skin.bp));
                        let is_initial = reflect::get_bool(item, "bIsInitialItem").unwrap_or(false);
                        if (!owned && !is_initial) || is_dyed_or_named(item) {
                            continue;
                        }
                        let id_off = reflect::offset(item, "ItemID").unwrap_or(PRIMAL_ITEM_ID);
                        let item_id = unsafe { std::ptr::read_unaligned((item + id_off) as *const [u32; 2]) };
                        if item_id != [0, 0] && remove_item(inv, item_id, true, false) {
                            stripped += 1;
                            newly_recorded.push(skin);
                        }
                    }
                }
                if !newly_recorded.is_empty() {
                    let _ = persist_owned_skins_union(&skins_dir, steam64, &newly_recorded, now_unix_s());
                }
                let msg = format!("Stripped {stripped} default skin(s) — claim anytime free in a Cooking Pot or Smithy");
                send_hud_notice(p.pc, &msg, 5.0);
                eprintln!("livemods: skin_wardrobe: strip_skins for {} ({steam64}): stripped={stripped}", players::name(p));
            }
            WardrobeCommand::SkinsList => {
                let rec = load_owned_skins(&skins_dir, steam64);
                let chunks: Vec<&[OwnedSkin]> = if rec.skins.is_empty() {
                    vec![&[]]
                } else {
                    rec.skins.chunks(8).collect()
                };
                let total = chunks.len();
                for (ci, chunk) in chunks.iter().enumerate() {
                    let base_idx = ci * 8;
                    let arr: Vec<Value> = chunk
                        .iter()
                        .enumerate()
                        .map(|(j, s)| {
                            json!({
                                "idx": base_idx + j,
                                "bp": s.bp,
                                "name": s.name,
                                "cat": s.cat,
                                "icon": s.icon,
                            })
                        })
                        .collect();
                    let payload = serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into());
                    let _ = players::send(p, &format!("skins_part {}/{total} {payload}", ci + 1));
                }
            }
            WardrobeCommand::ClaimSkin(target) => match grant_owned_skin(p.pc, steam64, &target) {
                Ok(name) => {
                    eprintln!("livemods: skin_wardrobe: {} ({steam64}) claimed '{name}' via command", players::name(p));
                }
                Err(why) => {
                    eprintln!("livemods: skin_wardrobe: claim_skin for {} ({steam64}) failed: {why}", players::name(p));
                }
            },
        }
        true
    }
}

#[cfg(target_os = "linux")]
pub use live::{client_command, send_hud_notice, tick};

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(
        class_name: &str,
        item_type: u8,
        equip_type: u8,
        b_is_item_skin: bool,
        b_allow_removal: bool,
    ) -> CosmeticCandidate {
        CosmeticCandidate {
            class_name: class_name.into(),
            b_allow_removal,
            b_is_blueprint: false,
            b_is_engram: false,
            b_is_mission_item: false,
            b_is_item_skin,
            item_type,
            equip_type,
        }
    }

    #[test]
    fn safe_cosmetic_filter_allows_skins_costumes_chibis_and_hlna() {
        // Standard armor skin
        assert!(is_safe_cosmetic(&cand(
            "PrimalItemSkin_DinoGlasses_C",
            ITEM_TYPE_SKIN,
            EQUIP_TYPE_HAT,
            true,
            true
        )));
        // Dino costume
        assert!(is_safe_cosmetic(&cand(
            "PrimalItemCostume_BoneRex_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_COSTUME,
            false,
            true
        )));
        // Chibi (Equipment + Shield offhand slot, bIsItemSkin == false)
        assert!(is_safe_cosmetic(&cand(
            "PrimalItemSkin_ChibiDino_Noglin_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_SHIELD,
            false,
            true
        )));
        // Mini-HLNA (real cooked uasset: Equipment + Shield slot, bIsItemSkin == true, bAllowRemovalFromInventory == false!)
        assert!(is_safe_cosmetic(&cand(
            "PrimalItemSkin_MiniHLNA_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_SHIELD,
            true,
            false
        )));
        assert!(is_safe_cosmetic(&cand(
            "PrimalItemSkin_MiniHLNA_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_SHIELD,
            false,
            false
        )));
        // Fireworks Flaregun & Rocket Launcher skins even when MyItemType is MiscConsumable, Weapon, or Equipment
        for item_type in [
            ITEM_TYPE_SKIN,
            ITEM_TYPE_MISC_CONSUMABLE,
            ITEM_TYPE_WEAPON,
            ITEM_TYPE_EQUIPMENT,
        ] {
            for allow_removal in [true, false] {
                assert!(
                    is_safe_cosmetic(&cand(
                        "PrimalItemSkin_FlaregunFireworks_C",
                        item_type,
                        EQUIP_TYPE_WEAPON,
                        true,
                        allow_removal
                    )),
                    "FlaregunFireworks must pass for item_type={item_type}, allow_removal={allow_removal}"
                );
                assert!(
                    is_safe_cosmetic(&cand(
                        "PrimalItemSkin_RocketLauncherFireworks_C",
                        item_type,
                        EQUIP_TYPE_WEAPON,
                        false,
                        allow_removal
                    )),
                    "RocketLauncherFireworks must pass for item_type={item_type}, allow_removal={allow_removal}"
                );
            }
        }
        // Equipment-typed mask/shield skins (e.g. DodorexMask, ManticoreShield)
        assert!(is_safe_cosmetic(&cand(
            "PrimalItemSkin_DodorexMask_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_TROPHY,
            false,
            true
        )));
        assert_eq!(
            classify_skin_category(
                &cand("PrimalItemSkin_FlaregunFireworks_C", ITEM_TYPE_SKIN, 0, true, true),
                None
            ),
            "weapon"
        );
        assert_eq!(
            classify_skin_category(
                &cand("PrimalItemSkin_RocketLauncherFireworks_C", ITEM_TYPE_SKIN, 0, true, true),
                None
            ),
            "weapon"
        );
    }

    #[test]
    fn safe_cosmetic_filter_never_strips_implant_real_armor_shields_weapons_or_gen2_exosuit() {
        // Specimen Implant (bAllowRemovalFromInventory == false)
        assert!(!is_safe_cosmetic(&cand(
            "PrimalItem_StartingNote_C",
            ITEM_TYPE_MISC_CONSUMABLE,
            0,
            false,
            false
        )));
        // Even if someone flags a non-removable item as Skin, Hard DENY blocks it
        assert!(!is_safe_cosmetic(&cand(
            "PrimalItemSkin_BoundMission_C",
            ITEM_TYPE_SKIN,
            EQUIP_TYPE_HAT,
            true,
            false
        )));
        // Gen 2 Federation Exo-Suit (real cooked uasset actually sets bIsItemSkin = true! Must NEVER strip!)
        assert!(!is_safe_cosmetic(&cand(
            "PrimalItemArmor_TekShirt_Gen2_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_SHIRT,
            true,
            true
        )));
        assert!(!is_safe_cosmetic(&cand(
            "PrimalItemArmor_TekShirt_Gen2_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_SHIRT,
            false,
            true
        )));
        // Flak Armor
        assert!(!is_safe_cosmetic(&cand(
            "PrimalItemArmor_MetalShirt_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_SHIRT,
            false,
            true
        )));
        // Real Shield (Equipment + Shield slot, NOT a Chibi/Skin)
        assert!(!is_safe_cosmetic(&cand(
            "PrimalItemArmor_MetalShield_C",
            ITEM_TYPE_EQUIPMENT,
            EQUIP_TYPE_SHIELD,
            false,
            true
        )));
        // Real Weapon
        assert!(!is_safe_cosmetic(&cand(
            "PrimalItem_WeaponMetalPick_C",
            ITEM_TYPE_WEAPON,
            EQUIP_TYPE_WEAPON,
            false,
            true
        )));
        // Blueprint or mission version of Mini-HLNA or Fireworks must NEVER be stripped
        let mut hlna_mission = cand("PrimalItemSkin_MiniHLNA_C", ITEM_TYPE_EQUIPMENT, EQUIP_TYPE_SHIELD, true, false);
        hlna_mission.b_is_mission_item = true;
        assert!(!is_safe_cosmetic(&hlna_mission));
        let mut fw_bp = cand("PrimalItemSkin_FlaregunFireworks_C", ITEM_TYPE_SKIN, 0, true, true);
        fw_bp.b_is_blueprint = true;
        assert!(!is_safe_cosmetic(&fw_bp));
        // Blueprint of a skin must never be stripped
        let mut bp = cand("PrimalItemSkin_DinoGlasses_C", ITEM_TYPE_SKIN, EQUIP_TYPE_HAT, true, true);
        bp.b_is_blueprint = true;
        assert!(!is_safe_cosmetic(&bp));
    }

    #[test]
    fn pocket_sweep_version_upgrades_v1_records_once_to_v2() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ark-wardrobe-v2-test-{ns}"));
        std::fs::create_dir_all(&dir).unwrap();
        let steam64 = 76561198000000099u64;
        // Simulate legacy v1 record written before pocket_sweep_version existed (Jon & Shane on disk).
        let legacy_json = r#"{
  "steam64": "76561198000000099",
  "updated_s": 1000,
  "initial_pocket_swept": true,
  "skins": [
    { "bp": "/Game/Test/PrimalItemSkin_DinoGlasses.PrimalItemSkin_DinoGlasses_C", "name": "Dino Glasses", "cat": "hat", "icon": "" }
  ]
}"#;
        std::fs::write(owned_skins_path(&dir, steam64), legacy_json).unwrap();

        let loaded_v1 = load_owned_skins(&dir, steam64);
        assert_eq!(loaded_v1.pocket_sweep_version, 1);
        assert!(loaded_v1.needs_pocket_sweep(), "legacy v1 record must trigger v2 sweep pass");

        // Second pass captures Mini-HLNA + Fireworks and upgrades record to POCKET_SWEEP_VERSION (2).
        let extra = vec![
            OwnedSkin {
                bp: "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Skin/PrimalItemSkin_MiniHLNA.PrimalItemSkin_MiniHLNA_C".into(),
                name: "Mini-HLNA".into(),
                cat: "chibi".into(),
                icon: String::new(),
            },
            OwnedSkin {
                bp: "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Leather/PrimalItemSkin_FlaregunFireworks.PrimalItemSkin_FlaregunFireworks_C".into(),
                name: "Fireworks Flaregun".into(),
                cat: "weapon".into(),
                icon: String::new(),
            },
        ];
        let (delta, total) = mark_initial_pocket_swept(&dir, steam64, &extra, 2000);
        assert_eq!((delta, total), (2, 3));

        let loaded_v2 = load_owned_skins(&dir, steam64);
        assert_eq!(loaded_v2.pocket_sweep_version, POCKET_SWEEP_VERSION);
        assert!(!loaded_v2.needs_pocket_sweep(), "v2 record must NOT sweep again on later joins");
        assert_eq!(loaded_v2.skins.len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtual_skin_id_roundtrips_and_distinguishes_real_items() {
        let id = encode_virtual_skin_id(42).unwrap();
        assert_eq!(id, [VIRTUAL_SKIN_MAGIC, 42]);
        assert_eq!(decode_virtual_skin_id(id), Some(42));
        assert_eq!(decode_virtual_skin_id([0x1234_5678, 42]), None);
    }

    #[test]
    fn wardrobe_station_matches_cooking_pot_cooker_smithy_and_excludes_dinos() {
        assert!(is_wardrobe_station("PrimalInventoryBP_CookingPot_C", "CookingPot_C"));
        assert!(is_wardrobe_station("PrimalInventoryBP_CookingPot_Industrial_C", "IndustrialCookingPot_C"));
        assert!(is_wardrobe_station("PrimalInventoryBP_AnvilBench_C", "StorageBox_AnvilBench_C"));
        assert!(is_wardrobe_station("PrimalInventoryBP_SmithyPlus_C", "BP_SmithyPlus_C"));
        assert!(!is_wardrobe_station("DinoTamedInventoryComponent_SmithyCapable_C", "Argent_Character_BP_C"));
        assert!(!is_wardrobe_station("PrimalInventoryBP_StorageBox_Large_C", "StorageBox_Huge_C"));
    }

    #[test]
    fn owned_skins_json_union_merge_persists_without_dropping_or_reordering() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ark-wardrobe-test-{ns}"));
        let s1 = OwnedSkin {
            bp: "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Skin/PrimalItemSkin_DinoGlasses.PrimalItemSkin_DinoGlasses_C".into(),
            name: "Dino Glasses Skin".into(),
            cat: "saddle".into(),
            icon: String::new(),
        };
        let s2 = OwnedSkin {
            bp: "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Skin/PrimalItemSkin_ChibiDino_Noglin.PrimalItemSkin_ChibiDino_Noglin_C".into(),
            name: "Chibi-Noglin".into(),
            cat: "chibi".into(),
            icon: "/Game/Icons/Noglin.Noglin".into(),
        };

        let (d1, t1) = persist_owned_skins_union(&dir, 76561198000000001, &[s1.clone()], 100);
        assert_eq!((d1, t1), (1, 1));

        // Second union adds s2 and enriches s1's icon without losing s1 or changing its index (0).
        let mut s1_enriched = s1.clone();
        s1_enriched.icon = "/Game/Icons/Glasses.Glasses".into();
        let (d2, t2) = persist_owned_skins_union(&dir, 76561198000000001, &[s1_enriched.clone(), s2.clone()], 200);
        assert_eq!((d2, t2), (2, 2));

        let loaded = load_owned_skins(&dir, 76561198000000001);
        assert_eq!(loaded.steam64, "76561198000000001");
        assert_eq!(loaded.updated_s, 200);
        assert_eq!(loaded.skins, vec![s1_enriched, s2]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rate_limiter_and_command_parser_work() {
        let mut rl = ClaimRateLimiter::new(CLAIM_COOLDOWN_MS);
        assert!(rl.allow(123, 1000));
        assert!(!rl.allow(123, 1200));
        assert!(rl.allow(123, 1250));
        assert!(rl.allow(456, 1200));

        assert_eq!(parse_wardrobe_command("arkmods strip_skins"), Some(WardrobeCommand::StripSkins));
        assert_eq!(parse_wardrobe_command("arkmods skins_list"), Some(WardrobeCommand::SkinsList));
        assert_eq!(
            parse_wardrobe_command("arkmods claim_skin 7"),
            Some(WardrobeCommand::ClaimSkin(ClaimTarget::Index(7)))
        );
        assert_eq!(
            parse_wardrobe_command("arkmods claim_skin /Game/Foo.Foo_C"),
            Some(WardrobeCommand::ClaimSkin(ClaimTarget::Blueprint("/Game/Foo.Foo_C".into())))
        );
        assert_eq!(parse_wardrobe_command("arkmods convert_stacks"), None);
    }
}
