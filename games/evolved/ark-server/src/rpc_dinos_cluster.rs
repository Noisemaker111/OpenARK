//! Typed server RPC handlers for dino/whistle/breeding/cryopod/boss/cluster
//! (Stage 88.45, Track 5).
//!
//! Mirrors the stock `AShooterPlayerController` / `APrimalDinoCharacter`
//! `Server*` -> `Client*` surface verified in the decompile index:
//! `ServerUploadDino`, `ServerDownloadDino`/`ServerRequestDownloadDino`,
//! `ServerLoadUploadedDinos`, `ServerUploadCurrentCharacterAndItems`,
//! `ServerRequestDownloadPlayerCharacter`, `ServerDownloadTransferredPlayer`,
//! `ClientSetArkTributeLimits`, `ClientUploadedDinosLoaded`,
//! `ClientDownloadDinoRequestFinished`, plus whistle (`OnWhistlePress` /
//! `StartWhistleSelection` / `EndWhistleSelection`) and imprint
//! (`ImprintOnPlayerTarget`) flows. All state lives in
//! [`ark_gameplay::dinos_breeding_cluster`]; this module only translates RPCs
//! into typed client events (no wire encoding).

use ark_gameplay::dinos_breeding_cluster::*;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum DinoClusterRequest {
    Whistle { commander: u64, tribe_id: u64, group: Option<u8>, whistle: Whistle, single_target: Option<u64> },
    SetOrderGroup { dino_id: u64, group: u8 },
    Rename { dino_id: u64, name: String },
    Claim { dino_id: u64, player_id: u64, tribe_id: u64 },
    Unclaim { dino_id: u64 },
    Neuter { dino_id: u64, neutered: bool },
    ToggleMating { dino_id: u64, enabled: bool },
    Imprint { dino_id: u64, player_id: u64, care: ImprintCare, now: f64 },
    CryopodCapture { dino_id: u64, pod_id: u64, now: f64 },
    /// `release_location`/`release_rotation`: explicit thrown impact point.
    /// Legacy call shape without coords is `None`/`None`; the dispatcher /
    /// `live_world_sync` resolves a grounded 250 cm player-forward fallback
    /// (never `[0, 0, 0]`). Use [`DinoClusterRequest::cryopod_release_at`] to
    /// build the explicit form directly.
    CryopodRelease { pod_id: u64, player_id: u64, now: f64, release_location: Option<[f32; 3]>, release_rotation: Option<[f32; 3]> },
    BossTeleport { now: f64 },
    UploadSurvivor { player_id: u64, profile: Vec<u8>, now: f64 },
    UploadDino { key: String, dino_id: u64, now: f64 },
    UploadItem { player_id: u64, item: ItemUpload },
    /// Extended item upload carrying stock `PrimalItemData` fidelity fields
    /// (rating / quality / stat values / durability / blueprint / custom name)
    /// that the legacy [`ItemUpload`] wire shape cannot express.
    UploadItemExtended { player_id: u64, item: ExtendedItemUpload },
    DownloadSurvivor { player_id: u64, now: f64 },
    DownloadDino { key: String, now: f64 },
    DownloadItems { player_id: u64, now: f64 },
    DownloadTransferredPlayer { player_id: u64, now: f64 },
    LoadUploadedDinos,
    LoadUploadedCharacters,
    SetArkTributeLimits { no_tribute_downloads: bool, allow_element_transfer: bool },
    /// `ServerRequestAttack(AttackIndex)` on the mounted/owned dino.
    DinoAttack { player_id: u64, dino_id: u64, attack_index: i32 },
    /// `ServerToClientsPlayAttackAnimation(...)`.
    PlayAttackAnimation {
        player_id: u64,
        dino_id: u64,
        attack_info_index: u8,
        animation_index: u8,
        play_rate: f32,
    },
    /// `ServerUpdateAttackTargets(attackTarget, AttackLocation)`.
    UpdateAttackTargets {
        player_id: u64,
        dino_id: u64,
        target_id: Option<u64>,
        location: Option<[f32; 3]>,
    },
    /// `ServerDinoOrder(aDino, OrderType, Target)`.
    DinoOrder { player_id: u64, tribe_id: u64, dino_id: u64, order_type: u8, target_id: Option<u64> },
    /// `ServerRequestToggleFlight`.
    ToggleFlight { player_id: u64, dino_id: u64 },
    /// `ServerInterruptLanding`.
    InterruptLanding { player_id: u64, dino_id: u64 },
    /// `ServerFinishedLanding`.
    FinishedLanding { player_id: u64, dino_id: u64 },
    /// `ServerRequestWaterSurfaceJump`.
    WaterSurfaceJump { player_id: u64, dino_id: u64 },
    /// `ServerTryPoop`.
    TryPoop { player_id: u64, dino_id: u64, now: f64 },
    /// `ServerToggleCharging`.
    ToggleDinoCharging { player_id: u64, dino_id: u64 },
    /// `ServerRequestBraking(bWantsToBrake)`.
    RequestBraking { player_id: u64, dino_id: u64, wants_to_brake: bool },
    /// `ServerLaunchMountedDino`.
    LaunchMountedDino { player_id: u64, dino_id: u64 },
    /// `ServerPrepareMountedDinoForLaunch(viewLoc, viewDir)`.
    PrepareMountedDinoForLaunch {
        player_id: u64,
        dino_id: u64,
        view_loc: [f32; 3],
        view_dir: [f32; 3],
    },
    /// `ServerRemovePassenger` (disembark).
    RemovePassenger { player_id: u64, dino_id: u64 },
    /// `ServerSetRiderMountedWeaponRotation(InVal)`.
    SetRiderMountedWeaponRotation { player_id: u64, dino_id: u64, rotation: [f32; 3] },
    /// `ServerRequestDinoCharStats(theDinoChar)`.
    RequestDinoCharStats { player_id: u64, dino_id: u64 },
    /// `ServerRequestDinoAncestors(ForDino)`.
    RequestDinoAncestors { player_id: u64, dino_id: u64 },
    /// `ServerRequestTamingInfoList`.
    RequestTamingInfoList { player_id: u64 },
    /// `ServerRequestRemoveDinoFromTamingListByID(InID1, InID2)`.
    RemoveDinoFromTamingListByID { player_id: u64, id1: u32, id2: u32 },
    /// `ServerCaptureDermis(Target)`.
    CaptureDermis { player_id: u64, dino_id: u64 },
    /// `ServerRequestDrag`.
    RequestDrag { player_id: u64, dino_id: u64 },
    /// `ServerClearRider(OverrideUnboardDirection)`.
    ClearRider { player_id: u64, dino_id: u64, override_unboard_dir: i32 },
}

/// Extended per-dino contract state (mounted flight, attack, launch, dermis).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DinoContractState {
    pub last_attack_index: Option<i32>,
    pub attack_animation: Option<(u8, u8, f32)>,
    pub attack_location: Option<[f32; 3]>,
    pub last_order_type: Option<u8>,
    pub flying: bool,
    pub landing: bool,
    pub wants_to_brake: bool,
    pub charging: bool,
    pub water_jumps: u32,
    pub poop_count: u32,
    pub last_poop_at: f64,
    pub launch_prepared: bool,
    pub launch_view_loc: Option<[f32; 3]>,
    pub launch_view_dir: Option<[f32; 3]>,
    pub launch_count: u32,
    pub rider_weapon_rotation: [f32; 3],
    pub clear_rider_count: u32,
    pub dermis_captures: u32,
    pub drag_requests: u32,
    pub char_stats_requests: u32,
    pub ancestor_requests: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DinoClusterClientEvent {
    Whistled { dino_id: u64, kind: &'static str },
    OrderGroupSet { dino_id: u64, group: u8 },
    Renamed { dino_id: u64, name: String },
    Claimed { dino_id: u64, player_id: u64, tribe_id: u64 },
    Unclaimed { dino_id: u64 },
    Neutered { dino_id: u64, neutered: bool },
    MatingToggled { dino_id: u64, enabled: bool },
    Imprinted { dino_id: u64, quality: f32 },
    CryopodCaptured { pod_id: u64, dropped_saddle: String },
    CryopodReleased { pod_id: u64, dino_id: u64, spawned_unconscious: bool, release_location: [f32; 3], release_rotation: [f32; 3] },
    BossTeleportStarted { at: f64 },
    UploadedSurvivor { player_id: u64 },
    UploadedDino { key: String },
    UploadedItem { player_id: u64, item_class: String },
    DownloadedSurvivor { player_id: u64, bytes: usize },
    DownloadedDino { key: String, dino_id: u64 },
    DownloadedItems { player_id: u64, count: usize },
    TransferredPlayerDownloaded { player_id: u64 },
    UploadedDinosListing { keys: Vec<String> },
    UploadedCharactersListing { player_ids: Vec<u64> },
    ArkTributeLimits { no_tribute_downloads: bool, allow_element_transfer: bool },
    /// Stage 150-B: mating completed this tick and laid a fertilized egg.
    EggLaid { species: String },
    /// Stage 150-B: an egg finished incubating and hatched into `dino_id`.
    EggHatched { dino_id: u64, species: String },
    /// Stage 150-B: live-bearing mating completed; gestation started.
    GestationStarted { species: String, duration_secs: f32 },
    /// Stage 150-B: gestation completed and a baby was born.
    BabyBorn { dino_id: u64, species: String },
    /// Stage 150-B: a baby reached adulthood (`BabyAge >= 1.0`).
    BabyGrown { dino_id: u64 },
    Rejected { reason: String },
}

/// Incubation period all eggs tick against in [`DinoClusterRpcDispatcher::tick_breeding`].
pub const EGG_INCUBATION_SECS: f32 = 3_600.0;
/// Gestation period for live-bearing species in `tick_breeding`.
pub const GESTATION_SECS: f32 = 3_600.0;
/// Default incubator temperature (inside every stock egg's comfort band).
pub const DEFAULT_INCUBATION_TEMP_C: f32 = 25.0;

fn is_live_bearing(species_lower: &str) -> bool {
    // Live-born mammals ride the gestation path; everything else lays eggs.
    ["equus", "ovis", "megaloceros", "direbear", "dinopithecus", "thylacoleo"]
        .iter()
        .any(|m| species_lower.contains(m))
}

// ---------------------------------------------------------------------------
// Persistent cluster transfers (Item #7): disk-backed obelisk/transmitter.
//
// Stock ASE shares uploaded survivors/items/dinos across a cluster through
// `ClusterDirOverride` — every map server reads/writes the same directory.
// The in-memory [`ClusterTransferService`] above can only serve one process,
// so when [`DinoClusterRpcDispatcher::cluster_dir`] is `Some` every upload
// atomically rewrites `<cluster_dir>/<steam_id>.openark-cluster` (temp file +
// rename) and every download first re-syncs that owner's slice from disk and
// atomically removes the consumed entry before reporting success. That makes
// double-download / item duplication across two server instances impossible:
// the second instance's sync sees the entry already gone. When `cluster_dir`
// is `None` behavior is exactly the historical in-memory one.
// ---------------------------------------------------------------------------

/// Stock per-player uploaded-dino cap (`ClientSetArkTributeLimits` dinos).
pub const CLUSTER_MAX_UPLOADED_DINOS: usize = 20;
/// Suffix of every per-player cluster file in the shared cluster directory.
pub const CLUSTER_FILE_SUFFIX: &str = ".openark-cluster";
const CLUSTER_FILE_MAGIC: &[u8] = b"OPENARKCL1";
const CLUSTER_FILE_VERSION: u32 = 1;

/// Canonical name for a cluster map. Accepts the stock map name, a `.umap`
/// file name, or a full virtual path (`/Game/Maps/Genesis/Genesis.umap`),
/// case-insensitively; aliases `Aberration` -> `Aberration_P` and
/// `Genesis2` -> `Gen2` resolve to the live-cluster canonical names.
pub fn normalize_cluster_map_name(input: &str) -> Option<&'static str> {
    let trimmed = input.trim();
    let tail = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let stem = match tail.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("umap") => stem,
        _ => tail,
    };
    match stem.to_ascii_lowercase().as_str() {
        "theisland" => Some("TheIsland"),
        "ragnarok" => Some("Ragnarok"),
        "aberration_p" | "aberration" => Some("Aberration_P"),
        "extinction" => Some("Extinction"),
        "genesis" => Some("Genesis"),
        "gen2" | "genesis2" => Some("Gen2"),
        _ => None,
    }
}

/// Per-map cluster-transfer rules for the 6 live cluster maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapClusterProfile {
    /// Canonical map name (`TheIsland`, `Aberration_P`, `Gen2`, ...).
    pub canonical_name: &'static str,
    /// Primary VFS content prefix (trailing `/` enforces a directory
    /// boundary, so `Genesis` never matches `Gen2` content).
    pub content_prefix: &'static str,
    /// Whether non-native flyers may be downloaded on this map.
    /// Aberration_P forbids them (stock no-flyer rule) except its native
    /// cave flyers (gliders such as the Rock Drake / Seeker).
    pub flyer_downloads_allowed: bool,
    /// Whether foreign (non-native) dinos may be downloaded on this map.
    pub foreign_dino_downloads_allowed: bool,
    /// Genesis-family mission terminals.
    pub supports_missions: bool,
    /// Genesis-family hexagon currency / shop.
    pub supports_hexagons: bool,
    /// Extinction orbital supply drops.
    pub supports_osd: bool,
    /// Boss-arena keys launchable from this map's obelisks/transmitters.
    pub boss_arenas: &'static [&'static str],
}

impl MapClusterProfile {
    /// The 6 live cluster maps, in cluster order.
    pub const fn all() -> [Self; 6] {
        [
            Self { canonical_name: "TheIsland", content_prefix: "/Game/Maps/TheIslandSubMaps/", flyer_downloads_allowed: true, foreign_dino_downloads_allowed: true, supports_missions: false, supports_hexagons: false, supports_osd: false, boss_arenas: &["BroodmotherLysrix", "Megapithecus", "Dragon"] },
            Self { canonical_name: "Ragnarok", content_prefix: "/Game/Mods/Ragnarok/", flyer_downloads_allowed: true, foreign_dino_downloads_allowed: true, supports_missions: false, supports_hexagons: false, supports_osd: false, boss_arenas: &["Ragnarok_Dragon", "IceWyvernQueen"] },
            Self { canonical_name: "Aberration_P", content_prefix: "/Game/Maps/Aberration/", flyer_downloads_allowed: false, foreign_dino_downloads_allowed: false, supports_missions: false, supports_hexagons: false, supports_osd: false, boss_arenas: &["RockwellPrime"] },
            Self { canonical_name: "Extinction", content_prefix: "/Game/Maps/Extinction/", flyer_downloads_allowed: true, foreign_dino_downloads_allowed: true, supports_missions: false, supports_hexagons: false, supports_osd: true, boss_arenas: &["DesertTitan", "ForestTitan", "IceTitan", "KingTitan"] },
            Self { canonical_name: "Genesis", content_prefix: "/Game/Maps/Genesis/", flyer_downloads_allowed: true, foreign_dino_downloads_allowed: true, supports_missions: true, supports_hexagons: true, supports_osd: false, boss_arenas: &["VR_Broodmother", "VR_Megapithecus", "VR_Dragon", "VR_Gaia"] },
            Self { canonical_name: "Gen2", content_prefix: "/Game/Maps/Genesis2/", flyer_downloads_allowed: true, foreign_dino_downloads_allowed: true, supports_missions: true, supports_hexagons: true, supports_osd: false, boss_arenas: &["Gen2_CorruptMaster", "Gen2_Overseer"] },
        ]
    }

    /// Profile for `name` (any accepted spelling, see
    /// [`normalize_cluster_map_name`]); `None` for non-cluster maps.
    pub fn for_map(name: &str) -> Option<Self> {
        let canonical = normalize_cluster_map_name(name)?;
        Self::all().into_iter().find(|p| p.canonical_name == canonical)
    }

    pub fn is_aberration(&self) -> bool { self.canonical_name == "Aberration_P" }

    /// VFS prefixes for this map, straight from
    /// `physics_bridge::map_content_prefixes` so cluster and physics agree.
    pub fn content_prefixes(&self) -> Vec<String> {
        crate::physics_bridge::map_content_prefixes(self.canonical_name)
    }

    /// True when `virtual_path` lives under one of this map's content
    /// prefixes. Prefixes end in `/`, so `/Game/Maps/Genesis2/...` never
    /// belongs to `Genesis` (and vice versa).
    pub fn path_belongs_to_map(&self, virtual_path: &str) -> bool {
        let lower = virtual_path.to_ascii_lowercase();
        self.content_prefixes().iter().any(|p| lower.starts_with(&p.to_ascii_lowercase()))
    }

    pub fn supports_boss_arena(&self, arena: &str) -> bool {
        self.boss_arenas.iter().any(|a| *a == arena)
    }

    /// Download-side transfer restriction for `dino` on this map.
    /// `Some(reason)` rejects the download (entry stays stored); `None`
    /// allows it subject to the tribute/species gates in `ark-gameplay`.
    pub fn download_rejection(&self, dino: &DinoRecord) -> Option<String> {
        if !self.flyer_downloads_allowed && is_flyer_species(&dino.species) && !is_aberration_native_flyer(&dino.species) {
            return Some(format!("flyer transfer blocked on {}: {}", self.canonical_name, dino.species));
        }
        if !self.foreign_dino_downloads_allowed && !is_native_species(self.canonical_name, &dino.species) {
            return Some(format!("foreign dino transfer blocked on {}: {}", self.canonical_name, dino.species));
        }
        None
    }
}

/// Lowercase species token: class path stripped to the first `_` segment
/// (`Rex_Character_BP_C` -> `rex`, `CrystalWyvern_Character_BP_C` ->
/// `crystalwyvern`).
fn species_token(species: &str) -> String {
    let lower = species.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    tail.split('_').next().unwrap_or(tail).to_string()
}

/// Exact-token flyer classification (no substring heuristics): known ASE
/// flyer/glider species tokens, plus every `*wyvern` token.
pub fn is_flyer_species(species: &str) -> bool {
    let token = species_token(species);
    token.ends_with("wyvern")
        || matches!(
            token.as_str(),
            "pteranodon" | "argentavis" | "quetzal" | "tapajara" | "tapejara"
                | "pelagornis" | "ichthyornis" | "tropeognathus" | "snowowl"
                | "griffin" | "desmodus" | "sinomacrops" | "maewing"
                | "astrocetus" | "spacewhale" | "phoenix" | "managarmr"
                | "rockdrake" | "seeker" | "pteranodon_bp"
        )
}

/// Flyers native to Aberration_P, exempt from its no-flyer transfer rule.
pub fn is_aberration_native_flyer(species: &str) -> bool {
    matches!(species_token(species).as_str(), "rockdrake" | "seeker")
}

/// Whether `species` is native wildlife of the canonical cluster map.
/// Only Aberration_P restricts foreign downloads; other maps accept all.
pub fn is_native_species(canonical_map: &str, species: &str) -> bool {
    if canonical_map != "Aberration_P" {
        return true;
    }
    matches!(
        species_token(species).as_str(),
        "rockdrake" | "ravager" | "basilisk" | "bulbdog" | "karkinos"
            | "reaper" | "molrat" | "rollrat" | "shinehorn" | "featherlight"
            | "glowtail" | "lanternpug" | "seeker" | "nameless" | "crab"
            | "lamprey" | "angler" | "diplocaulus" | "siderochelys"
    )
}

/// Full-fidelity uploaded item: the legacy [`ItemUpload`] wire fields plus
/// the stock `PrimalItemData` fields a cross-map transfer must preserve
/// (`ItemRating`, `ItemQualityIndex`, `ItemStatValues`, `ItemDurability`,
/// `bIsBlueprint`, `CustomItemName`).
#[derive(Clone, Debug, PartialEq)]
pub struct ExtendedItemUpload {
    pub item_class: String,
    pub quantity: u32,
    pub is_element_or_tek: bool,
    pub uploaded_at: f64,
    /// `ItemRating` (e.g. Apprentice 1.554 == 155.4% damage).
    pub item_rating: f32,
    /// `ItemQualityIndex` (0 primitive .. 6 ascendant).
    pub item_quality_index: i32,
    /// `ItemStatValues` (per-stat value floats, stock order).
    pub item_stat_values: Vec<f32>,
    /// `ItemDurability` (remaining durability; `<= 0` means pristine/full).
    pub item_durability: f32,
    /// `bIsBlueprint`.
    pub is_blueprint: bool,
    /// `CustomItemName` (empty = stock name).
    pub custom_item_name: String,
}

impl ExtendedItemUpload {
    pub fn new(item_class: impl Into<String>, quantity: u32, uploaded_at: f64) -> Self {
        Self { item_class: item_class.into(), quantity, is_element_or_tek: false, uploaded_at, item_rating: 0.0, item_quality_index: 0, item_stat_values: Vec::new(), item_durability: 0.0, is_blueprint: false, custom_item_name: String::new() }
    }
    pub fn from_legacy(item: &ItemUpload) -> Self {
        Self { item_class: item.item_class.clone(), quantity: item.quantity, is_element_or_tek: item.is_element_or_tek, uploaded_at: item.uploaded_at, item_rating: 0.0, item_quality_index: 0, item_stat_values: Vec::new(), item_durability: 0.0, is_blueprint: false, custom_item_name: String::new() }
    }
    pub fn to_legacy(&self) -> ItemUpload {
        ItemUpload { item_class: self.item_class.clone(), quantity: self.quantity, is_element_or_tek: self.is_element_or_tek, uploaded_at: self.uploaded_at }
    }
}

/// One player's slice of shared cluster storage (one `.openark-cluster` file).
#[derive(Clone, Debug, Default)]
struct ClusterFileData {
    survivor: Option<SurvivorUpload>,
    items: Vec<ExtendedItemUpload>,
    /// `(upload key, upload)` pairs, key-sorted for deterministic bytes.
    dinos: Vec<(String, DinoUpload)>,
}

impl ClusterFileData {
    fn is_empty(&self) -> bool { self.survivor.is_none() && self.items.is_empty() && self.dinos.is_empty() }
}

struct BinWriter { buf: Vec<u8> }
impl BinWriter {
    fn new() -> Self { Self { buf: Vec::new() } }
    fn u8(&mut self, v: u8) { self.buf.push(v); }
    fn boolean(&mut self, v: bool) { self.u8(u8::from(v)); }
    fn u32(&mut self, v: u32) { self.buf.extend_from_slice(&v.to_le_bytes()); }
    fn i32(&mut self, v: i32) { self.buf.extend_from_slice(&v.to_le_bytes()); }
    fn u64(&mut self, v: u64) { self.buf.extend_from_slice(&v.to_le_bytes()); }
    fn f32(&mut self, v: f32) { self.buf.extend_from_slice(&v.to_le_bytes()); }
    fn f64(&mut self, v: f64) { self.buf.extend_from_slice(&v.to_le_bytes()); }
    fn bytes(&mut self, v: &[u8]) { self.u32(v.len() as u32); self.buf.extend_from_slice(v); }
    fn string(&mut self, v: &str) { self.bytes(v.as_bytes()); }
    fn opt_string(&mut self, v: &Option<String>) {
        match v { None => self.u8(0), Some(s) => { self.u8(1); self.string(s); } }
    }
    fn opt_u64(&mut self, v: &Option<u64>) {
        match v { None => self.u8(0), Some(x) => { self.u8(1); self.u64(*x); } }
    }
    fn opt_vec3(&mut self, v: &Option<(f32, f32, f32)>) {
        match v { None => self.u8(0), Some((x, y, z)) => { self.u8(1); self.f32(*x); self.f32(*y); self.f32(*z); } }
    }
}

struct BinReader<'a> { buf: &'a [u8], pos: usize }
impl<'a> BinReader<'a> {
    fn new(buf: &'a [u8]) -> Self { Self { buf, pos: 0 } }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or("overflow")?;
        let slice = self.buf.get(self.pos..end).ok_or("truncated")?;
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, String> { Ok(self.take(1)?[0]) }
    fn boolean(&mut self) -> Result<bool, String> {
        match self.u8()? { 0 => Ok(false), 1 => Ok(true), other => Err(format!("bad bool {other}")) }
    }
    fn u32(&mut self) -> Result<u32, String> { Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| "u32")?)) }
    fn i32(&mut self) -> Result<i32, String> { Ok(i32::from_le_bytes(self.take(4)?.try_into().map_err(|_| "i32")?)) }
    fn u64(&mut self) -> Result<u64, String> { Ok(u64::from_le_bytes(self.take(8)?.try_into().map_err(|_| "u64")?)) }
    fn f32(&mut self) -> Result<f32, String> { Ok(f32::from_le_bytes(self.take(4)?.try_into().map_err(|_| "f32")?)) }
    fn f64(&mut self) -> Result<f64, String> { Ok(f64::from_le_bytes(self.take(8)?.try_into().map_err(|_| "f64")?)) }
    fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }
    fn string(&mut self) -> Result<String, String> { String::from_utf8(self.bytes()?).map_err(|_| "utf8".to_string()) }
    fn opt_string(&mut self) -> Result<Option<String>, String> {
        match self.u8()? { 0 => Ok(None), 1 => Ok(Some(self.string()?)), other => Err(format!("bad opt {other}")) }
    }
    fn opt_u64(&mut self) -> Result<Option<u64>, String> {
        match self.u8()? { 0 => Ok(None), 1 => Ok(Some(self.u64()?)), other => Err(format!("bad opt {other}")) }
    }
    fn opt_vec3(&mut self) -> Result<Option<(f32, f32, f32)>, String> {
        match self.u8()? { 0 => Ok(None), 1 => Ok(Some((self.f32()?, self.f32()?, self.f32()?))), other => Err(format!("bad opt {other}")) }
    }
    fn count(&mut self) -> Result<usize, String> {
        let n = self.u32()? as usize;
        if n > self.buf.len() { return Err("count exceeds file".to_string()); }
        Ok(n)
    }
    fn finish(&self) -> Result<(), String> {
        if self.pos == self.buf.len() { Ok(()) } else { Err("trailing bytes".to_string()) }
    }
}

fn write_sex(w: &mut BinWriter, v: Sex) { w.u8(match v { Sex::Female => 0, Sex::Male => 1, Sex::None => 2 }); }
fn read_sex(r: &mut BinReader<'_>) -> Result<Sex, String> {
    match r.u8()? { 0 => Ok(Sex::Female), 1 => Ok(Sex::Male), 2 => Ok(Sex::None), other => Err(format!("bad sex {other}")) }
}
fn write_aggression(w: &mut BinWriter, v: AggressionLevel) {
    w.u8(match v { AggressionLevel::Passive => 0, AggressionLevel::PassiveFlee => 1, AggressionLevel::Neutral => 2, AggressionLevel::Aggressive => 3 });
}
fn read_aggression(r: &mut BinReader<'_>) -> Result<AggressionLevel, String> {
    match r.u8()? { 0 => Ok(AggressionLevel::Passive), 1 => Ok(AggressionLevel::PassiveFlee), 2 => Ok(AggressionLevel::Neutral), 3 => Ok(AggressionLevel::Aggressive), other => Err(format!("bad aggression {other}")) }
}

fn write_dino(w: &mut BinWriter, d: &DinoRecord) {
    w.u64(d.id);
    w.string(&d.species);
    write_sex(w, d.sex);
    w.string(&d.name);
    w.u64(d.owner_player_id);
    w.u64(d.tribe_id);
    w.boolean(d.tamed);
    w.boolean(d.is_baby);
    w.f32(d.baby_age);
    for v in d.wild_points.iter() { w.u32(*v); }
    for v in d.tamed_points.iter() { w.u32(*v); }
    for v in d.colors.iter() { w.u8(*v); }
    w.f32(d.xp);
    w.u32(d.level);
    w.f32(d.imprint_quality);
    w.u64(d.imprint_player_id);
    w.f64(d.next_cuddle_time);
    w.boolean(d.neutered);
    w.boolean(d.has_rider);
    w.opt_string(&d.saddle_item);
    w.boolean(d.unconscious);
    write_aggression(w, d.aggression);
    w.boolean(d.following);
    w.opt_u64(&d.follow_target_id);
    w.opt_u64(&d.attack_target_id);
    w.opt_vec3(&d.move_to);
    w.boolean(d.landed);
    w.u8(d.ordering_group);
    w.boolean(d.ignore_group_whistles);
    w.boolean(d.ignore_all_whistles);
    w.u8(d.follow_preset as u8);
    w.u8(d.targeting_preset as u8);
    w.boolean(d.enable_wandering);
    w.boolean(d.enable_mating);
    w.boolean(d.turret_mode);
    w.boolean(d.harvesting);
    w.boolean(d.prevent_upload);
    w.f32(d.drag_weight);
    for v in d.location.iter() { w.f32(*v); }
    for v in d.rotation.iter() { w.f32(*v); }
    w.f32(d.mating_progress);
    w.f64(d.next_allowed_mating_time);
    w.boolean(d.cryo_unconscious_vulnerable);
}

fn read_dino(r: &mut BinReader<'_>) -> Result<DinoRecord, String> {
    let id = r.u64()?;
    let species = r.string()?;
    let mut d = DinoRecord::new(id, species, Sex::Female);
    d.sex = read_sex(r)?;
    d.name = r.string()?;
    d.owner_player_id = r.u64()?;
    d.tribe_id = r.u64()?;
    d.tamed = r.boolean()?;
    d.is_baby = r.boolean()?;
    d.baby_age = r.f32()?;
    for v in d.wild_points.iter_mut() { *v = r.u32()?; }
    for v in d.tamed_points.iter_mut() { *v = r.u32()?; }
    for v in d.colors.iter_mut() { *v = r.u8()?; }
    d.xp = r.f32()?;
    d.level = r.u32()?;
    d.imprint_quality = r.f32()?;
    d.imprint_player_id = r.u64()?;
    d.next_cuddle_time = r.f64()?;
    d.neutered = r.boolean()?;
    d.has_rider = r.boolean()?;
    d.saddle_item = r.opt_string()?;
    d.unconscious = r.boolean()?;
    d.aggression = read_aggression(r)?;
    d.following = r.boolean()?;
    d.follow_target_id = r.opt_u64()?;
    d.attack_target_id = r.opt_u64()?;
    d.move_to = r.opt_vec3()?;
    d.landed = r.boolean()?;
    d.ordering_group = r.u8()?;
    d.ignore_group_whistles = r.boolean()?;
    d.ignore_all_whistles = r.boolean()?;
    d.follow_preset = match r.u8()? { 0 => FollowDistancePreset::Medium, 1 => FollowDistancePreset::High, 2 => FollowDistancePreset::Highest, 3 => FollowDistancePreset::Low, 4 => FollowDistancePreset::Lowest, other => return Err(format!("bad follow preset {other}")) };
    d.targeting_preset = match r.u8()? { 0 => TamedTargetingRangePreset::High, 1 => TamedTargetingRangePreset::Medium, 2 => TamedTargetingRangePreset::Low, 3 => TamedTargetingRangePreset::Highest, other => return Err(format!("bad targeting preset {other}")) };
    d.enable_wandering = r.boolean()?;
    d.enable_mating = r.boolean()?;
    d.turret_mode = r.boolean()?;
    d.harvesting = r.boolean()?;
    d.prevent_upload = r.boolean()?;
    d.drag_weight = r.f32()?;
    for v in d.location.iter_mut() { *v = r.f32()?; }
    for v in d.rotation.iter_mut() { *v = r.f32()?; }
    d.mating_progress = r.f32()?;
    d.next_allowed_mating_time = r.f64()?;
    d.cryo_unconscious_vulnerable = r.boolean()?;
    Ok(d)
}

fn encode_cluster_file(data: &ClusterFileData) -> Vec<u8> {
    let mut w = BinWriter::new();
    w.buf.extend_from_slice(CLUSTER_FILE_MAGIC);
    w.u32(CLUSTER_FILE_VERSION);
    match &data.survivor {
        None => w.u8(0),
        Some(s) => { w.u8(1); w.u64(s.player_id); w.f64(s.uploaded_at); w.bytes(&s.profile_bytes); }
    }
    w.u32(data.items.len() as u32);
    for it in &data.items {
        w.string(&it.item_class);
        w.u32(it.quantity);
        w.boolean(it.is_element_or_tek);
        w.f64(it.uploaded_at);
        w.f32(it.item_rating);
        w.i32(it.item_quality_index);
        w.u32(it.item_stat_values.len() as u32);
        for v in &it.item_stat_values { w.f32(*v); }
        w.f32(it.item_durability);
        w.boolean(it.is_blueprint);
        w.string(&it.custom_item_name);
    }
    w.u32(data.dinos.len() as u32);
    for (key, up) in &data.dinos {
        w.string(key);
        w.f64(up.uploaded_at);
        w.f64(up.snapshot.captured_at);
        write_dino(&mut w, &up.snapshot.dino);
    }
    w.buf
}

fn decode_cluster_file(bytes: &[u8]) -> Result<ClusterFileData, String> {
    let mut r = BinReader::new(bytes);
    if r.take(CLUSTER_FILE_MAGIC.len())? != CLUSTER_FILE_MAGIC { return Err("bad magic".to_string()); }
    if r.u32()? != CLUSTER_FILE_VERSION { return Err("bad version".to_string()); }
    let survivor = match r.u8()? {
        0 => None,
        1 => Some(SurvivorUpload { player_id: r.u64()?, uploaded_at: r.f64()?, profile_bytes: r.bytes()? }),
        other => return Err(format!("bad survivor tag {other}")),
    };
    let item_count = r.count()?;
    let mut items = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let item_class = r.string()?;
        let quantity = r.u32()?;
        let is_element_or_tek = r.boolean()?;
        let uploaded_at = r.f64()?;
        let item_rating = r.f32()?;
        let item_quality_index = r.i32()?;
        let stat_count = r.count()?;
        let mut item_stat_values = Vec::with_capacity(stat_count);
        for _ in 0..stat_count { item_stat_values.push(r.f32()?); }
        let item_durability = r.f32()?;
        let is_blueprint = r.boolean()?;
        let custom_item_name = r.string()?;
        items.push(ExtendedItemUpload { item_class, quantity, is_element_or_tek, uploaded_at, item_rating, item_quality_index, item_stat_values, item_durability, is_blueprint, custom_item_name });
    }
    let dino_count = r.count()?;
    let mut dinos = Vec::with_capacity(dino_count);
    for _ in 0..dino_count {
        let key = r.string()?;
        let uploaded_at = r.f64()?;
        let captured_at = r.f64()?;
        let dino = read_dino(&mut r)?;
        dinos.push((key, DinoUpload { snapshot: CryoDinoSnapshot { dino, captured_at }, uploaded_at }));
    }
    r.finish()?;
    Ok(ClusterFileData { survivor, items, dinos })
}

#[derive(Clone, Debug, Default)]
pub struct DinoClusterRpcDispatcher {
    pub dinos: Vec<DinoRecord>,
    pub pods: HashMap<u64, Cryopod>,
    pub cryo_sickness_until: HashMap<u64, f64>,
    pub cluster: ClusterTransferService,
    /// Shared cluster directory (`ClusterDirOverride` analogue). `None`
    /// keeps the historical purely in-memory transfer behavior.
    pub cluster_dir: Option<PathBuf>,
    /// This server's map profile (transfer restrictions on downloads).
    pub map_profile: Option<MapClusterProfile>,
    /// Extended items pending download, mirroring `cluster.store.items`
    /// (legacy shape) with full-fidelity fields.
    pub extended_items: HashMap<u64, Vec<ExtendedItemUpload>>,
    /// Items taken by the most recent successful download (fidelity proof
    /// for the `DownloadItems` RPC, whose event carries only a count).
    pub last_downloaded_items: Vec<ExtendedItemUpload>,
    pub arena: BossArena,
    pub imprint_params: ImprintParams,
    /// Stage 150-B: fertilized eggs laid by mating, ticked every breeding step.
    pub eggs: Vec<FertilizedEgg>,
    /// Stage 150-B: in-progress gestations `(female_id, male_id, gestation)`.
    pub gestations: Vec<(u64, u64, Gestation)>,
    /// Seconds accumulated toward the next 1 Hz breeding step.
    pub breeding_accum_secs: f32,
    /// Incubator temperature for egg ticks; `<= 0` means the default band.
    pub incubation_temp_c: f32,
    /// Extended mounted/combat contract state keyed by dino id.
    pub contract_states: HashMap<u64, DinoContractState>,
    /// Player IDs that requested a taming info list (and the last list snapshot).
    pub taming_list: Vec<u64>,
    pub taming_list_requests: Vec<u64>,
    pub removed_from_taming: Vec<u64>,
}

fn reject(reason: DinoClusterError) -> Vec<DinoClusterClientEvent> {
    vec![DinoClusterClientEvent::Rejected { reason: format!("{reason:?}") }]
}

impl DinoClusterRequest {
    /// Explicit-impact cryopod release (Stage 88.48): `Some` coords are the
    /// thrown impact point; the legacy [`Self::CryopodRelease`] with `None`s
    /// needs a fallback resolved by the caller before dispatch.
    pub const fn cryopod_release_at(pod_id: u64, player_id: u64, now: f64, release_location: [f32; 3], release_rotation: [f32; 3]) -> Self {
        Self::CryopodRelease { pod_id, player_id, now, release_location: Some(release_location), release_rotation: Some(release_rotation) }
    }
}

impl DinoClusterRpcDispatcher {
    pub fn new(cluster: ClusterTransferService) -> Self {
        Self {
            dinos: Vec::new(),
            pods: HashMap::new(),
            cryo_sickness_until: HashMap::new(),
            cluster,
            cluster_dir: None,
            map_profile: None,
            extended_items: HashMap::new(),
            last_downloaded_items: Vec::new(),
            arena: BossArena::default(),
            imprint_params: ImprintParams::default(),
            eggs: Vec::new(),
            gestations: Vec::new(),
            breeding_accum_secs: 0.0,
            incubation_temp_c: DEFAULT_INCUBATION_TEMP_C,
            contract_states: HashMap::new(),
            taming_list: Vec::new(),
            taming_list_requests: Vec::new(),
            removed_from_taming: Vec::new(),
        }
    }
    pub fn add_dino(&mut self, d: DinoRecord) { self.dinos.push(d); }
    pub fn add_pod(&mut self, p: Cryopod) { self.pods.insert(p.id, p); }
    pub fn dino(&self, id: u64) -> Option<&DinoRecord> { self.dinos.iter().find(|d| d.id == id) }
    pub fn dino_mut(&mut self, id: u64) -> Option<&mut DinoRecord> { self.dinos.iter_mut().find(|d| d.id == id) }

    /// Builder: share uploads through `dir` (stock `ClusterDirOverride`)
    /// and stamp this server's map profile for download restrictions.
    pub fn with_cluster_dir(mut self, dir: impl Into<PathBuf>, map_name: &str) -> Self {
        self.cluster_dir = Some(dir.into());
        self.map_profile = MapClusterProfile::for_map(map_name);
        self
    }

    /// Set this server's map profile by any accepted map spelling.
    pub fn set_cluster_map(&mut self, map_name: &str) -> Result<MapClusterProfile, String> {
        let profile = MapClusterProfile::for_map(map_name).ok_or_else(|| format!("unknown cluster map: {map_name}"))?;
        self.map_profile = Some(profile);
        Ok(profile)
    }

    fn cluster_path(&self, steam_id: u64) -> Option<PathBuf> {
        self.cluster_dir.as_ref().map(|d| d.join(format!("{steam_id}{CLUSTER_FILE_SUFFIX}")))
    }

    fn load_owner_file(&self, steam_id: u64) -> Result<Option<ClusterFileData>, String> {
        let Some(path) = self.cluster_path(steam_id) else { return Ok(None) };
        if !path.exists() {
            return Ok(None);
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("ClusterFileCorrupt({}): {e}", path.display()))?;
        let data = decode_cluster_file(&bytes).map_err(|e| format!("ClusterFileCorrupt({}): {e}", path.display()))?;
        Ok(Some(data))
    }

    /// All `(steam_id, data)` pairs in the shared dir; parses everything
    /// before the caller mutates anything (fail closed on any corrupt file).
    fn scan_cluster_files(&self) -> Result<Vec<(u64, ClusterFileData)>, String> {
        let Some(dir) = self.cluster_dir.clone() else { return Ok(Vec::new()) };
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("ClusterDirUnreadable({}): {e}", dir.display())),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| format!("ClusterDirUnreadable: {e}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(CLUSTER_FILE_SUFFIX) else { continue };
            let steam_id: u64 = stem.parse().map_err(|_| format!("ClusterFileCorrupt({name}): bad steam id"))?;
            let bytes = std::fs::read(entry.path()).map_err(|e| format!("ClusterFileCorrupt({name}): {e}"))?;
            let data = decode_cluster_file(&bytes).map_err(|e| format!("ClusterFileCorrupt({name}): {e}"))?;
            out.push((steam_id, data));
        }
        out.sort_by_key(|(steam, _)| *steam);
        Ok(out)
    }

    fn apply_owner_data(&mut self, steam_id: u64, data: &ClusterFileData) {
        match &data.survivor {
            Some(s) => { self.cluster.store.survivors.insert(steam_id, s.clone()); }
            None => { self.cluster.store.survivors.remove(&steam_id); }
        }
        if data.items.is_empty() {
            self.extended_items.remove(&steam_id);
            self.cluster.store.items.remove(&steam_id);
        } else {
            self.extended_items.insert(steam_id, data.items.clone());
            self.cluster.store.items.insert(steam_id, data.items.iter().map(ExtendedItemUpload::to_legacy).collect());
        }
        self.cluster.store.dinos.retain(|_, up| up.snapshot.dino.owner_player_id != steam_id);
        for (key, up) in &data.dinos {
            self.cluster.store.dinos.insert(key.clone(), up.clone());
        }
    }

    /// Replace one owner's in-memory slice with its on-disk state (a missing
    /// file means another instance consumed everything: clear the slice).
    fn sync_owner_from_disk(&mut self, steam_id: u64) -> Result<(), String> {
        if self.cluster_dir.is_none() {
            return Ok(());
        }
        let data = self.load_owner_file(steam_id)?.unwrap_or_default();
        self.apply_owner_data(steam_id, &data);
        Ok(())
    }

    /// Replace all in-memory cluster state with the shared directory.
    fn sync_all_from_disk(&mut self) -> Result<(), String> {
        if self.cluster_dir.is_none() {
            return Ok(());
        }
        let scanned = self.scan_cluster_files()?;
        self.cluster.store = ClusterStore::default();
        self.extended_items.clear();
        for (steam_id, data) in &scanned {
            self.apply_owner_data(*steam_id, data);
        }
        Ok(())
    }

    fn write_owner_file(&self, steam_id: u64, data: &ClusterFileData) -> Result<(), String> {
        let Some(path) = self.cluster_path(steam_id) else { return Ok(()) };
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        std::fs::create_dir_all(&dir).map_err(|e| format!("ClusterPersistFailed({}): {e}", path.display()))?;
        if data.is_empty() {
            if path.exists() {
                std::fs::remove_file(&path).map_err(|e| format!("ClusterPersistFailed({}): {e}", path.display()))?;
            }
            return Ok(());
        }
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let tmp = dir.join(format!("{steam_id}{CLUSTER_FILE_SUFFIX}.tmp-{}-{nanos}", std::process::id()));
        {
            let mut file = std::fs::File::create(&tmp).map_err(|e| format!("ClusterPersistFailed({}): {e}", path.display()))?;
            file.write_all(&encode_cluster_file(data)).map_err(|e| format!("ClusterPersistFailed({}): {e}", path.display()))?;
            file.sync_all().map_err(|e| format!("ClusterPersistFailed({}): {e}", path.display()))?;
        }
        // Windows cannot rename over an existing file: remove, then rename.
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("ClusterPersistFailed({}): {e}", path.display()))?;
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("ClusterPersistFailed({}): {e}", path.display()));
        }
        Ok(())
    }

    /// Atomically rewrite `steam_id`'s cluster file from in-memory state.
    fn flush_owner(&mut self, steam_id: u64) -> Result<(), String> {
        if self.cluster_dir.is_none() {
            return Ok(());
        }
        let survivor = self.cluster.store.survivors.get(&steam_id).cloned();
        let items = match self.extended_items.get(&steam_id) {
            Some(list) => list.clone(),
            None => self.cluster.store.items.get(&steam_id).map(|list| list.iter().map(ExtendedItemUpload::from_legacy).collect()).unwrap_or_default(),
        };
        let mut dinos: Vec<(String, DinoUpload)> = self.cluster.store.dinos.iter()
            .filter(|(_, up)| up.snapshot.dino.owner_player_id == steam_id)
            .map(|(k, up)| (k.clone(), up.clone()))
            .collect();
        dinos.sort_by(|a, b| a.0.cmp(&b.0));
        let data = ClusterFileData { survivor, items, dinos };
        self.write_owner_file(steam_id, &data)
    }

    /// Upload a survivor profile; persists to the shared dir when set.
    pub fn upload_survivor_record(&mut self, player_id: u64, profile: Vec<u8>, now: f64) -> Result<(), String> {
        self.sync_owner_from_disk(player_id)?;
        let prev = self.cluster.store.survivors.get(&player_id).cloned();
        self.cluster.upload_survivor(player_id, profile, now);
        if let Err(e) = self.flush_owner(player_id) {
            match prev { Some(p) => { self.cluster.store.survivors.insert(player_id, p); } None => { self.cluster.store.survivors.remove(&player_id); } }
            return Err(e);
        }
        Ok(())
    }

    /// Download (consume) a survivor; the shared entry is removed first.
    pub fn download_survivor_record(&mut self, player_id: u64, now: f64) -> Result<SurvivorUpload, String> {
        self.sync_owner_from_disk(player_id)?;
        let peek = self.cluster.store.survivors.get(&player_id).cloned();
        match self.cluster.download_survivor(player_id, now) {
            Ok(u) => match self.flush_owner(player_id) {
                Ok(()) => Ok(u),
                Err(e) => {
                    if let Some(p) = peek { self.cluster.store.survivors.insert(player_id, p); }
                    Err(e)
                }
            },
            Err(e) => {
                if matches!(e, DinoClusterError::UploadExpired) && peek.is_some() {
                    let _ = self.flush_owner(player_id);
                }
                Err(format!("{e:?}"))
            }
        }
    }

    /// Upload a dino under `key`; enforces the stock 20-dino cap, the
    /// species allowlist gate inputs, and persists when configured.
    pub fn upload_dino_record(&mut self, key: &str, dino: DinoRecord, now: f64) -> Result<(), String> {
        if dino.prevent_upload {
            return Err(format!("{:?}", DinoClusterError::PreventsUpload));
        }
        let owner = dino.owner_player_id;
        self.sync_owner_from_disk(owner)?;
        let owned = self.cluster.store.dinos.values().filter(|up| up.snapshot.dino.owner_player_id == owner).count();
        // Stock cap applies to the shared store; pure in-memory dispatchers
        // keep their historical uncapped upload behavior.
        if self.cluster_dir.is_some() && !self.cluster.store.dinos.contains_key(key) && owned >= CLUSTER_MAX_UPLOADED_DINOS {
            return Err("ClusterMaxDinosExceeded".to_string());
        }
        let prev = self.cluster.store.dinos.get(key).cloned();
        self.cluster.upload_dino(key, dino, now).map_err(|e| format!("{e:?}"))?;
        if let Err(e) = self.flush_owner(owner) {
            match prev { Some(p) => { self.cluster.store.dinos.insert(key.to_string(), p); } None => { self.cluster.store.dinos.remove(key); } }
            return Err(e);
        }
        Ok(())
    }

    /// Download (consume) a dino; map transfer restrictions and the
    /// species allowlist apply before consumption, so a rejected download
    /// leaves the shared entry downloadable elsewhere.
    pub fn download_dino_record(&mut self, key: &str, now: f64) -> Result<DinoRecord, String> {
        self.sync_all_from_disk()?;
        let peek = self.cluster.store.dinos.get(key).cloned();
        if let Some(up) = &peek {
            if let Some(profile) = self.map_profile {
                if let Some(reason) = profile.download_rejection(&up.snapshot.dino) {
                    return Err(reason);
                }
            }
        }
        match self.cluster.download_dino(key, now) {
            Ok(d) => {
                let owner = d.owner_player_id;
                match self.flush_owner(owner) {
                    Ok(()) => Ok(d),
                    Err(e) => {
                        if let Some(p) = peek { self.cluster.store.dinos.insert(key.to_string(), p); }
                        Err(e)
                    }
                }
            }
            Err(e) => {
                if matches!(e, DinoClusterError::UploadExpired) {
                    if let Some(p) = &peek { let _ = self.flush_owner(p.snapshot.dino.owner_player_id); }
                }
                Err(format!("{e:?}"))
            }
        }
    }

    /// Upload one full-fidelity item; stock element gate + 50-item cap.
    pub fn upload_item_extended_record(&mut self, player_id: u64, item: ExtendedItemUpload) -> Result<(), String> {
        self.sync_owner_from_disk(player_id)?;
        if item.is_element_or_tek && !self.cluster.config.allow_element_transfer {
            return Err(format!("{:?}", DinoClusterError::ElementTransferBlocked));
        }
        let stored = self.cluster.store.items.get(&player_id).map(|v| v.len()).unwrap_or(0);
        if stored >= CLUSTER_MAX_ITEM_SLOTS_PER_PLAYER {
            return Err(format!("{:?}", DinoClusterError::ItemSlotsFull));
        }
        self.extended_items.entry(player_id).or_default().push(item.clone());
        self.cluster.store.items.entry(player_id).or_default().push(item.to_legacy());
        if let Err(e) = self.flush_owner(player_id) {
            if let Some(v) = self.extended_items.get_mut(&player_id) { v.pop(); }
            if let Some(v) = self.cluster.store.items.get_mut(&player_id) { v.pop(); }
            return Err(e);
        }
        Ok(())
    }

    /// Download (consume) all live uploaded items for `player_id` with
    /// full fidelity; expired entries (stock 24 h) are dropped, not returned.
    pub fn download_items_extended_record(&mut self, player_id: u64, now: f64) -> Result<Vec<ExtendedItemUpload>, String> {
        self.sync_owner_from_disk(player_id)?;
        if self.cluster.config.no_tribute_downloads {
            return Err(format!("{:?}", DinoClusterError::NoTributeDownloads));
        }
        let peek_ext = self.extended_items.get(&player_id).cloned().unwrap_or_default();
        let peek_legacy = self.cluster.store.items.get(&player_id).cloned().unwrap_or_default();
        let legacy_live = self.cluster.download_items(player_id, now).map_err(|e| format!("{e:?}"))?;
        let expiry = self.cluster.config.upload_expiry_secs;
        let mut taken: Vec<ExtendedItemUpload> = peek_ext.clone().into_iter().filter(|it| now - it.uploaded_at <= expiry).collect();
        if taken.is_empty() && !legacy_live.is_empty() {
            taken = legacy_live.iter().map(ExtendedItemUpload::from_legacy).collect();
        }
        self.extended_items.remove(&player_id);
        if let Err(e) = self.flush_owner(player_id) {
            if !peek_ext.is_empty() { self.extended_items.insert(player_id, peek_ext); }
            if !peek_legacy.is_empty() { self.cluster.store.items.insert(player_id, peek_legacy); }
            return Err(e);
        }
        self.last_downloaded_items = taken.clone();
        Ok(taken)
    }

    /// This map's download verdict for `dino` (profile rules + allowlist).
    pub fn can_download_dino_here(&self, dino: &DinoRecord) -> Result<(), String> {
        if let Some(profile) = self.map_profile {
            if let Some(reason) = profile.download_rejection(dino) {
                return Err(reason);
            }
        }
        if !self.cluster.can_download_species(&dino.species) {
            return Err(format!("{:?}", DinoClusterError::SpeciesNotAllowed(dino.species.clone())));
        }
        Ok(())
    }

    fn next_baby_id(&self) -> u64 {
        self.dinos.iter().map(|d| d.id).max().unwrap_or(0).saturating_add(1).max(1)
    }

    /// Stage 150-B: one 1 Hz breeding step — mating progress for enabled pairs,
    /// egg incubation/gestation, baby maturation, cryopod charge decay, and
    /// cryo-sickness expiry. Accumulates `dt` internally and returns early
    /// (no events) until a full second has accumulated.
    pub fn tick_breeding(&mut self, dt: f32, now: f64) -> Vec<DinoClusterClientEvent> {
        if dt <= 0.0 {
            return Vec::new();
        }
        self.breeding_accum_secs += dt;
        if self.breeding_accum_secs < 1.0 {
            return Vec::new();
        }
        let step = self.breeding_accum_secs;
        self.breeding_accum_secs = 0.0;
        let mut events = Vec::new();
        let mut rng = ark_gameplay::DeterministicRng::new(now.to_bits() ^ (self.dinos.len() as u64).wrapping_mul(0x9E37_79B9));
        let cfg = MatingConfig::default();

        // --- Mating: enabled females advance with an enabled same-species male.
        let female_idxs: Vec<usize> = self
            .dinos
            .iter()
            .enumerate()
            .filter(|(_, d)| d.sex == Sex::Female && d.enable_mating && !d.neutered && !d.is_baby && d.tamed)
            .map(|(i, _)| i)
            .collect();
        for fi in female_idxs {
            let species = self.dinos[fi].species.clone();
            let male_idx = self.dinos.iter().position(|d| {
                d.sex == Sex::Male && d.species == species && d.enable_mating && !d.neutered && !d.is_baby && d.tamed
            });
            let Some(mi) = male_idx else { continue };
            if mi == fi {
                continue;
            }
            let (f_id, m_id) = (self.dinos[fi].id, self.dinos[mi].id);
            let oviparous = !is_live_bearing(&species.to_ascii_lowercase());
            let (a, b) = if fi < mi {
                let (l, r) = self.dinos.split_at_mut(mi);
                (&mut l[fi], &r[0])
            } else {
                let (l, r) = self.dinos.split_at_mut(fi);
                (&mut r[0], &l[mi])
            };
            let (female, male_ref) = (a, b);
            let male: &DinoRecord = male_ref;
            match tick_mating(female, male, step, now, &cfg, oviparous, GESTATION_SECS, &mut rng) {
                Ok(MatingOutcome::EggReady(egg)) => {
                    events.push(DinoClusterClientEvent::EggLaid { species: egg.species.clone() });
                    self.eggs.push(egg);
                }
                Ok(MatingOutcome::GestationStarted { duration_secs }) => {
                    events.push(DinoClusterClientEvent::GestationStarted { species, duration_secs });
                    self.gestations.push((f_id, m_id, Gestation::new(duration_secs)));
                }
                Ok(MatingOutcome::InProgress { .. }) | Err(_) => {}
            }
        }

        // --- Incubation: in-band eggs progress; out-of-band eggs decay/spoil.
        let temp = if self.incubation_temp_c > 0.0 { self.incubation_temp_c } else { DEFAULT_INCUBATION_TEMP_C };
        let mut i = 0;
        while i < self.eggs.len() {
            let hatched = self.eggs[i].tick_incubation(step, temp, EGG_INCUBATION_SECS, 1.0, 0.01);
            if self.eggs[i].spoiled {
                self.eggs.remove(i);
                continue;
            }
            if hatched {
                let egg = self.eggs.remove(i);
                let baby_id = self.next_baby_id();
                let mut baby = egg.hatch(baby_id, &mut rng);
                // Hatch at the mother's transform when she is still tracked.
                if let Some(mother) = self.dinos.iter().find(|d| d.species == egg.species && d.sex == Sex::Female && d.owner_player_id == egg.owner_player_id) {
                    baby.location = mother.location;
                    baby.rotation = mother.rotation;
                }
                events.push(DinoClusterClientEvent::EggHatched { dino_id: baby_id, species: baby.species.clone() });
                self.dinos.push(baby);
                continue;
            }
            i += 1;
        }

        // --- Gestation → BabyBorn.
        let mut g = 0;
        while g < self.gestations.len() {
            let (f_id, m_id, gest) = &mut self.gestations[g];
            if gest.tick(step, 1.0) {
                let (fid, mid) = (*f_id, *m_id);
                self.gestations.remove(g);
                if let (Some(mother), Some(father)) = (self.dino(fid).cloned(), self.dino(mid).cloned()) {
                    let baby_id = self.next_baby_id();
                    let mut baby = DinoRecord::baby(baby_id, mother.species.clone(), Sex::Female, &mother, &father, &mut rng);
                    baby.location = mother.location;
                    baby.rotation = mother.rotation;
                    events.push(DinoClusterClientEvent::BabyBorn { dino_id: baby_id, species: baby.species.clone() });
                    self.dinos.push(baby);
                }
                continue;
            }
            g += 1;
        }

        // --- Baby maturation.
        let mature_secs = self.imprint_params.total_maturation_time.max(1.0);
        for dino in &mut self.dinos {
            if dino.is_baby && tick_baby_age(dino, step, mature_secs, 1.0) {
                events.push(DinoClusterClientEvent::BabyGrown { dino_id: dino.id });
            }
        }

        // --- Cryopods: charge decays outside a cryofridge.
        for pod in self.pods.values_mut() {
            pod.tick_charge(f64::from(step), false);
        }

        // --- Cryo sickness lapses.
        self.cryo_sickness_until.retain(|_, until| *until > now);

        events
    }

    fn contract_state(&mut self, dino_id: u64) -> &mut DinoContractState {
        self.contract_states.entry(dino_id).or_default()
    }

    fn reject_request(reason: &str) -> Vec<DinoClusterClientEvent> {
        vec![DinoClusterClientEvent::Rejected { reason: reason.to_string() }]
    }

    fn require_owned_dino(&self, player_id: u64, dino_id: u64) -> Result<(), Vec<DinoClusterClientEvent>> {
        let Some(d) = self.dino(dino_id) else {
            return Err(Self::reject_request("unknown dino"));
        };
        if !d.tamed {
            return Err(Self::reject_request("dino is not tamed"));
        }
        if d.owner_player_id != 0 && d.owner_player_id != player_id && !d.has_rider {
            return Err(Self::reject_request("dino not owned by caller"));
        }
        Ok(())
    }

    fn ok_whistled(dino_id: u64, kind: &'static str) -> Vec<DinoClusterClientEvent> {
        vec![DinoClusterClientEvent::Whistled { dino_id, kind }]
    }

    fn handle_extended(&mut self, req: DinoClusterRequest) -> Option<Vec<DinoClusterClientEvent>> {
        match req {
            DinoClusterRequest::DinoAttack { player_id, dino_id, attack_index } => {
                if !(0..=255).contains(&attack_index) {
                    return Some(Self::reject_request("DinoAttack AttackIndex out of range 0..255"));
                }
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                self.contract_state(dino_id).last_attack_index = Some(attack_index);
                if let Some(d) = self.dino_mut(dino_id) {
                    d.attack_target_id = d.attack_target_id.or(Some(player_id));
                }
                Some(Self::ok_whistled(dino_id, "Attack"))
            }
            DinoClusterRequest::PlayAttackAnimation {
                player_id,
                dino_id,
                attack_info_index,
                animation_index,
                play_rate,
            } => {
                if !play_rate.is_finite() || play_rate <= 0.0 {
                    return Some(Self::reject_request("PlayAttackAnimation invalid InPlayRate"));
                }
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                self.contract_state(dino_id).attack_animation =
                    Some((attack_info_index, animation_index, play_rate));
                Some(Self::ok_whistled(dino_id, "PlayAttackAnimation"))
            }
            DinoClusterRequest::UpdateAttackTargets { player_id, dino_id, target_id, location } => {
                if let Some(loc) = location
                    && !loc.iter().all(|v| v.is_finite())
                {
                    return Some(Self::reject_request("UpdateAttackTargets non-finite AttackLocation"));
                }
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                {
                    let contract = self.contract_state(dino_id);
                    contract.attack_location = location;
                }
                if let Some(d) = self.dino_mut(dino_id) {
                    d.attack_target_id = target_id;
                }
                Some(Self::ok_whistled(dino_id, "UpdateAttackTargets"))
            }
            DinoClusterRequest::DinoOrder { player_id, tribe_id, dino_id, order_type, target_id } => {
                if order_type > 15 {
                    return Some(Self::reject_request("DinoOrder OrderType out of range"));
                }
                let Some(d) = self.dino(dino_id) else {
                    return Some(Self::reject_request("DinoOrder unknown dino"));
                };
                if !d.tamed
                    || !(d.owner_player_id == player_id
                        || d.has_rider
                        || (tribe_id != 0 && d.tribe_id == tribe_id))
                {
                    return Some(Self::reject_request("DinoOrder dino not owned by caller"));
                }
                if let Some(d) = self.dino_mut(dino_id) {
                    match order_type {
                        0 => {
                            d.aggression = AggressionLevel::Passive;
                            d.following = false;
                        }
                        1 => d.aggression = AggressionLevel::Neutral,
                        2 => d.aggression = AggressionLevel::Aggressive,
                        3 => {
                            d.following = true;
                            d.follow_target_id = target_id.or(Some(player_id));
                        }
                        4 => {
                            d.following = false;
                            d.follow_target_id = None;
                        }
                        5 => {
                            d.attack_target_id = target_id;
                        }
                        _ => {}
                    }
                    if let Some(t) = target_id {
                        d.attack_target_id = Some(t);
                    }
                }
                self.contract_state(dino_id).last_order_type = Some(order_type);
                Some(Self::ok_whistled(dino_id, "DinoOrder"))
            }
            DinoClusterRequest::ToggleFlight { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.flying = !contract.flying;
                let flying = contract.flying;
                if let Some(d) = self.dino_mut(dino_id) {
                    d.landed = !flying;
                }
                Some(Self::ok_whistled(dino_id, if flying { "ToggleFlightOn" } else { "ToggleFlightOff" }))
            }
            DinoClusterRequest::InterruptLanding { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                self.contract_state(dino_id).landing = false;
                Some(Self::ok_whistled(dino_id, "InterruptLanding"))
            }
            DinoClusterRequest::FinishedLanding { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.landing = false;
                contract.flying = false;
                if let Some(d) = self.dino_mut(dino_id) {
                    d.landed = true;
                }
                Some(Self::ok_whistled(dino_id, "FinishedLanding"))
            }
            DinoClusterRequest::WaterSurfaceJump { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.water_jumps = contract.water_jumps.saturating_add(1);
                contract.landing = false;
                Some(Self::ok_whistled(dino_id, "WaterSurfaceJump"))
            }
            DinoClusterRequest::TryPoop { player_id, dino_id, now } => {
                if !now.is_finite() {
                    return Some(Self::reject_request("TryPoop non-finite time"));
                }
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.poop_count = contract.poop_count.saturating_add(1);
                contract.last_poop_at = now;
                Some(Self::ok_whistled(dino_id, "TryPoop"))
            }
            DinoClusterRequest::ToggleDinoCharging { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.charging = !contract.charging;
                let charging = contract.charging;
                Some(Self::ok_whistled(dino_id, if charging { "ChargingOn" } else { "ChargingOff" }))
            }
            DinoClusterRequest::RequestBraking { player_id, dino_id, wants_to_brake } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                self.contract_state(dino_id).wants_to_brake = wants_to_brake;
                Some(Self::ok_whistled(dino_id, "RequestBraking"))
            }
            DinoClusterRequest::LaunchMountedDino { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                if !self.dino(dino_id).is_some_and(|d| d.has_rider) {
                    return Some(Self::reject_request("LaunchMountedDino: dino has no rider"));
                }
                let contract = self.contract_state(dino_id);
                contract.launch_count = contract.launch_count.saturating_add(1);
                contract.launch_prepared = false;
                Some(Self::ok_whistled(dino_id, "LaunchMountedDino"))
            }
            DinoClusterRequest::PrepareMountedDinoForLaunch { player_id, dino_id, view_loc, view_dir } => {
                if !view_loc.iter().all(|v| v.is_finite()) || !view_dir.iter().all(|v| v.is_finite()) {
                    return Some(Self::reject_request("PrepareMountedDinoForLaunch non-finite view vectors"));
                }
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                if !self.dino(dino_id).is_some_and(|d| d.has_rider) {
                    return Some(Self::reject_request("PrepareMountedDinoForLaunch: dino has no rider"));
                }
                let contract = self.contract_state(dino_id);
                contract.launch_prepared = true;
                contract.launch_view_loc = Some(view_loc);
                contract.launch_view_dir = Some(view_dir);
                Some(Self::ok_whistled(dino_id, "PrepareMountedDinoForLaunch"))
            }
            DinoClusterRequest::RemovePassenger { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                if let Some(d) = self.dino_mut(dino_id) {
                    d.has_rider = false;
                }
                let contract = self.contract_state(dino_id);
                contract.clear_rider_count = contract.clear_rider_count.saturating_add(1);
                Some(Self::ok_whistled(dino_id, "RemovePassenger"))
            }
            DinoClusterRequest::SetRiderMountedWeaponRotation { player_id, dino_id, rotation } => {
                if !rotation.iter().all(|v| v.is_finite()) {
                    return Some(Self::reject_request("SetRiderMountedWeaponRotation non-finite Rotator"));
                }
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                self.contract_state(dino_id).rider_weapon_rotation = rotation;
                Some(Self::ok_whistled(dino_id, "RiderWeaponRotation"))
            }
            DinoClusterRequest::RequestDinoCharStats { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.char_stats_requests = contract.char_stats_requests.saturating_add(1);
                Some(Self::ok_whistled(dino_id, "RequestDinoCharStats"))
            }
            DinoClusterRequest::RequestDinoAncestors { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.ancestor_requests = contract.ancestor_requests.saturating_add(1);
                Some(Self::ok_whistled(dino_id, "RequestDinoAncestors"))
            }
            DinoClusterRequest::RequestTamingInfoList { player_id } => {
                self.taming_list_requests.push(player_id);
                self.taming_list = self
                    .dinos
                    .iter()
                    .filter(|d| !d.tamed && d.unconscious)
                    .map(|d| d.id)
                    .collect();
                Some(Self::ok_whistled(0, "RequestTamingInfoList"))
            }
            DinoClusterRequest::RemoveDinoFromTamingListByID { player_id: _, id1, id2 } => {
                let combined = crate::net_bridge::combine_item_id(id1, id2);
                let id = if self.dinos.iter().any(|d| d.id == combined) {
                    combined
                } else {
                    u64::from(id1)
                };
                self.taming_list.retain(|x| *x != id);
                self.removed_from_taming.push(id);
                Some(Self::ok_whistled(id, "RemoveDinoFromTamingListByID"))
            }
            DinoClusterRequest::CaptureDermis { player_id: _, dino_id } => {
                if self.dino(dino_id).is_none() {
                    return Some(Self::reject_request("CaptureDermis target is not a live dino"));
                }
                let contract = self.contract_state(dino_id);
                contract.dermis_captures = contract.dermis_captures.saturating_add(1);
                Some(Self::ok_whistled(dino_id, "CaptureDermis"))
            }
            DinoClusterRequest::RequestDrag { player_id, dino_id } => {
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                let contract = self.contract_state(dino_id);
                contract.drag_requests = contract.drag_requests.saturating_add(1);
                Some(Self::ok_whistled(dino_id, "RequestDrag"))
            }
            DinoClusterRequest::UploadItemExtended { player_id, item } => {
                let class = item.item_class.clone();
                match self.upload_item_extended_record(player_id, item) {
                    Ok(()) => Some(vec![DinoClusterClientEvent::UploadedItem { player_id, item_class: class }]),
                    Err(reason) => Some(Self::reject_request(&reason)),
                }
            }
            DinoClusterRequest::ClearRider { player_id, dino_id, override_unboard_dir } => {
                if override_unboard_dir < -1 || override_unboard_dir > 3 {
                    return Some(Self::reject_request("ClearRider OverrideUnboardDirection out of range"));
                }
                if let Err(e) = self.require_owned_dino(player_id, dino_id) {
                    return Some(e);
                }
                if let Some(d) = self.dino_mut(dino_id) {
                    d.has_rider = false;
                }
                let contract = self.contract_state(dino_id);
                contract.clear_rider_count = contract.clear_rider_count.saturating_add(1);
                Some(Self::ok_whistled(dino_id, "ClearRider"))
            }
            _ => None,
        }
    }

    pub fn handle(&mut self, req: DinoClusterRequest) -> Vec<DinoClusterClientEvent> {
        if let Some(events) = self.handle_extended(req.clone()) {
            return events;
        }
        match req {
            DinoClusterRequest::Whistle { commander, tribe_id, group, whistle, single_target } => {
                let kind = whistle.kind_name();
                let hit = apply_whistle_to_group(&mut self.dinos, commander, tribe_id, group, whistle, single_target);
                if hit.is_empty() { return reject(DinoClusterError::NotOwned); }
                hit.into_iter().map(|dino_id| DinoClusterClientEvent::Whistled { dino_id, kind }).collect()
            }
            DinoClusterRequest::SetOrderGroup { dino_id, group } => match self.dino_mut(dino_id) {
                Some(d) => match d.set_ordering_group(group) {
                    Ok(()) => vec![DinoClusterClientEvent::OrderGroupSet { dino_id, group }],
                    Err(e) => reject(e),
                },
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Rename { dino_id, name } => match self.dino_mut(dino_id) {
                Some(d) => match d.rename(name.clone()) {
                    Ok(()) => vec![DinoClusterClientEvent::Renamed { dino_id, name }],
                    Err(e) => reject(e),
                },
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Claim { dino_id, player_id, tribe_id } => match self.dino_mut(dino_id) {
                Some(d) => { d.claim(player_id, tribe_id); vec![DinoClusterClientEvent::Claimed { dino_id, player_id, tribe_id }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Unclaim { dino_id } => match self.dino_mut(dino_id) {
                Some(d) => { d.unclaim(); vec![DinoClusterClientEvent::Unclaimed { dino_id }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Neuter { dino_id, neutered } => match self.dino_mut(dino_id) {
                Some(d) => { d.set_neutered(neutered); vec![DinoClusterClientEvent::Neutered { dino_id, neutered }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::ToggleMating { dino_id, enabled } => match self.dino_mut(dino_id) {
                Some(d) => { d.apply_whistle(Whistle::EnableMating(enabled), d.owner_player_id); vec![DinoClusterClientEvent::MatingToggled { dino_id, enabled: d.enable_mating }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Imprint { dino_id, player_id, care, now } => {
                let params = self.imprint_params;
                match self.dino_mut(dino_id) {
                    Some(d) => match apply_imprint_care(d, player_id, care, now, &params) {
                        Ok(q) => vec![DinoClusterClientEvent::Imprinted { dino_id, quality: q }],
                        Err(e) => reject(e),
                    },
                    None => reject(DinoClusterError::NotOwned),
                }
            }
            DinoClusterRequest::CryopodCapture { dino_id, pod_id, now } => {
                let idx = match self.dinos.iter().position(|d| d.id == dino_id) { Some(i) => i, None => return reject(DinoClusterError::NotOwned) };
                let pod = self.pods.entry(pod_id).or_insert_with(|| Cryopod::new(pod_id, 0));
                match capture_dino(&mut self.dinos[idx], pod, now) {
                    Ok(saddle) => vec![DinoClusterClientEvent::CryopodCaptured { pod_id, dropped_saddle: saddle }],
                    Err(e) => reject(e),
                }
            }
            DinoClusterRequest::CryopodRelease { pod_id, player_id, now, release_location, release_rotation } => {
                let until = self.cryo_sickness_until.get(&player_id).copied().unwrap_or(0.0);
                let pod = match self.pods.get_mut(&pod_id) { Some(p) => p, None => return reject(DinoClusterError::PodExpired) };
                // Missing wire coords (legacy path with no fallback resolved
                // upstream): fall back to the snapshot's captured transform
                // so the dino never respawns at `[0, 0, 0]` (Stage 88.48).
                let snap_loc = pod.snapshot.as_ref().map(|s| s.dino.location).unwrap_or([0.0; 3]);
                let snap_rot = pod.snapshot.as_ref().map(|s| s.dino.rotation).unwrap_or([0.0; 3]);
                let loc = release_location.unwrap_or(snap_loc);
                let rot = release_rotation.unwrap_or(snap_rot);
                match release_cryopod_at(pod, until, now, loc, rot) {
                    Ok(rel) => {
                        self.cryo_sickness_until.insert(player_id, rel.player_cryo_sickness_until);
                        let dino_id = rel.dino.id;
                        self.dinos.push(rel.dino);
                        vec![DinoClusterClientEvent::CryopodReleased { pod_id, dino_id, spawned_unconscious: rel.spawned_unconscious, release_location: loc, release_rotation: rot }]
                    }
                    Err(e) => reject(e),
                }
            }
            DinoClusterRequest::BossTeleport { now } => {
                self.arena.start_teleport_countdown(now);
                vec![DinoClusterClientEvent::BossTeleportStarted { at: now + BOSS_TELEPORT_COUNTDOWN_SECS }]
            }
            DinoClusterRequest::UploadSurvivor { player_id, profile, now } => match self.upload_survivor_record(player_id, profile, now) {
                Ok(()) => vec![DinoClusterClientEvent::UploadedSurvivor { player_id }],
                Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
            },
            DinoClusterRequest::UploadDino { key, dino_id, now } => match self.dino(dino_id).cloned() {
                Some(d) => match self.upload_dino_record(&key, d, now) {
                    Ok(()) => vec![DinoClusterClientEvent::UploadedDino { key }],
                    Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
                },
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::UploadItem { player_id, item } => {
                let class = item.item_class.clone();
                match self.upload_item_extended_record(player_id, ExtendedItemUpload::from_legacy(&item)) {
                    Ok(()) => vec![DinoClusterClientEvent::UploadedItem { player_id, item_class: class }],
                    Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
                }
            }
            DinoClusterRequest::DownloadSurvivor { player_id, now } => match self.download_survivor_record(player_id, now) {
                Ok(u) => vec![DinoClusterClientEvent::DownloadedSurvivor { player_id, bytes: u.profile_bytes.len() }],
                Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
            },
            DinoClusterRequest::DownloadDino { key, now } => match self.download_dino_record(&key, now) {
                Ok(d) => { let dino_id = d.id; self.dinos.push(d); vec![DinoClusterClientEvent::DownloadedDino { key, dino_id }] }
                Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
            },
            DinoClusterRequest::DownloadItems { player_id, now } => match self.download_items_extended_record(player_id, now) {
                Ok(items) => vec![DinoClusterClientEvent::DownloadedItems { player_id, count: items.len() }],
                Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
            },
            DinoClusterRequest::DownloadTransferredPlayer { player_id, now } => match self.download_survivor_record(player_id, now) {
                Ok(_) => vec![DinoClusterClientEvent::TransferredPlayerDownloaded { player_id }],
                Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
            },
            DinoClusterRequest::LoadUploadedDinos => match self.sync_all_from_disk() {
                Ok(()) => {
                    let mut keys: Vec<String> = self.cluster.store.dinos.keys().cloned().collect();
                    keys.sort();
                    vec![DinoClusterClientEvent::UploadedDinosListing { keys }]
                }
                Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
            },
            DinoClusterRequest::LoadUploadedCharacters => match self.sync_all_from_disk() {
                Ok(()) => {
                    let mut ids: Vec<u64> = self.cluster.store.survivors.keys().copied().collect();
                    ids.sort_unstable();
                    vec![DinoClusterClientEvent::UploadedCharactersListing { player_ids: ids }]
                }
                Err(reason) => vec![DinoClusterClientEvent::Rejected { reason }],
            },
            DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads, allow_element_transfer } => {
                self.cluster.config.no_tribute_downloads = no_tribute_downloads;
                self.cluster.config.allow_element_transfer = allow_element_transfer;
                vec![DinoClusterClientEvent::ArkTributeLimits { no_tribute_downloads, allow_element_transfer }]
            }
            // The extended Track 3 variants are handled by `handle_extended`
            // above; this fallback keeps the match exhaustive if a future
            // variant is added there without a base arm here.
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rex(id: u64) -> DinoRecord {
        let mut d = DinoRecord::new(id, "Rex", Sex::Female);
        d.tamed = true; d.owner_player_id = 7; d.tribe_id = 3; d
    }

    #[test]
    fn whistle_rpc_applies_to_group_only() {
        let mut svc = DinoClusterRpcDispatcher::default();
        let mut d1 = rex(1); d1.ordering_group = 1; svc.add_dino(d1); svc.add_dino(rex(2));
        svc.dino_mut(2).unwrap().ordering_group = 2;
        let ev = svc.handle(DinoClusterRequest::Whistle { commander: 7, tribe_id: 3, group: Some(1), whistle: Whistle::FollowAll, single_target: None });
        assert_eq!(ev, vec![DinoClusterClientEvent::Whistled { dino_id: 1, kind: "FollowAll" }]);
        assert!(svc.dino(1).unwrap().following);
        assert!(!svc.dino(2).unwrap().following);
    }

    #[test]
    fn cryopod_rpc_round_trip_and_sickness() {
        let mut svc = DinoClusterRpcDispatcher::default();
        let mut d = rex(1); d.saddle_item = Some("Saddle_Rex".into());
        svc.add_dino(d);
        svc.add_pod(Cryopod::new(9, 7));
        let ev = svc.handle(DinoClusterRequest::CryopodCapture { dino_id: 1, pod_id: 9, now: 0.0 });
        assert_eq!(ev, vec![DinoClusterClientEvent::CryopodCaptured { pod_id: 9, dropped_saddle: "Saddle_Rex".to_string() }]);
        let ev = svc.handle(DinoClusterRequest::cryopod_release_at(9, 7, 10.0, [150.0, 250.0, -50.0], [0.0, 90.0, 0.0]));
        assert_eq!(ev, vec![DinoClusterClientEvent::CryopodReleased { pod_id: 9, dino_id: 1, spawned_unconscious: false, release_location: [150.0, 250.0, -50.0], release_rotation: [0.0, 90.0, 0.0] }]);
        // `dino()` returns the first (captured) record; the released copy with
        // the exact transform is the last matching entry.
        assert_eq!(svc.dinos.iter().filter(|d| d.id == 1).map(|d| d.location).next_back(), Some([150.0, 250.0, -50.0]));
        // Non-finite impact coords are rejected before the pod is consumed.
        svc.add_pod(Cryopod::new(10, 7));
        let mut d2 = rex(2); d2.location = [10.0, 20.0, 30.0]; svc.add_dino(d2);
        let _ = svc.handle(DinoClusterRequest::CryopodCapture { dino_id: 2, pod_id: 10, now: 0.0 });
        let ev = svc.handle(DinoClusterRequest::cryopod_release_at(10, 7, 20.0, [f32::NAN, 0.0, 0.0], [0.0; 3]));
        assert!(matches!(ev[0], DinoClusterClientEvent::Rejected { .. }), "NaN release rejected: {ev:?}");
        assert!(svc.pods[&10].snapshot.is_some(), "pod not consumed on non-finite reject");
        assert!(approx_svc(svc.cryo_sickness_until[&7], 310.0));
    }
    fn approx_svc(a: f64, b: f64) -> bool { (a - b).abs() < 1e-9 }

    #[test]
    fn cluster_rpc_upload_download_and_limits() {
        let mut svc = DinoClusterRpcDispatcher::default();
        svc.add_dino(rex(1));
        assert!(matches!(svc.handle(DinoClusterRequest::UploadDino { key: "k".into(), dino_id: 1, now: 0.0 })[0], DinoClusterClientEvent::UploadedDino { .. }));
        let ev = svc.handle(DinoClusterRequest::LoadUploadedDinos);
        assert_eq!(ev, vec![DinoClusterClientEvent::UploadedDinosListing { keys: vec!["k".to_string()] }]);
        // Limits gate downloads.
        svc.handle(DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads: true, allow_element_transfer: false });
        let ev = svc.handle(DinoClusterRequest::DownloadDino { key: "k".into(), now: 1.0 });
        assert!(matches!(ev[0], DinoClusterClientEvent::Rejected { .. }));
        svc.handle(DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads: false, allow_element_transfer: true });
        let ev = svc.handle(DinoClusterRequest::DownloadDino { key: "k".into(), now: 1.0 });
        assert_eq!(ev, vec![DinoClusterClientEvent::DownloadedDino { key: "k".to_string(), dino_id: 1 }]);
    }

    #[test]
    fn tick_breeding_hatches_ages_and_drains_cryopod() {
        let mut svc = DinoClusterRpcDispatcher::new(ClusterTransferService::default());
        // Near-hatch egg incubates to a baby on the 1 Hz breeding step.
        svc.eggs.push(FertilizedEgg {
            species: "Rex_C".into(),
            sex: Sex::Female,
            incubation_progress: 0.9999,
            health: 1.0,
            temp_min: 20.0,
            temp_max: 30.0,
            mother_wild_points: [0; 12],
            father_wild_points: [0; 12],
            mother_colors: [0; 6],
            father_colors: [0; 6],
            owner_player_id: 7,
            tribe_id: 3,
            spoiled: false,
        });
        // Baby matures; cryopod charge drains outside a cryofridge.
        let mut baby = rex(9);
        baby.is_baby = true;
        baby.baby_age = 0.999;
        baby.sex = Sex::Male;
        svc.add_dino(baby);
        svc.imprint_params.total_maturation_time = 10.0;
        svc.add_pod(Cryopod::new(5, 7));
        let charge0 = svc.pods[&5].charge_remaining_secs;
        let ev = svc.tick_breeding(1.0, 10.0);
        assert!(ev.iter().any(|e| matches!(e, DinoClusterClientEvent::EggHatched { species, .. } if species == "Rex_C")), "{ev:?}");
        assert!(svc.dinos.iter().any(|d| d.species == "Rex_C" && d.is_baby), "hatched rex baby tracked");
        assert!(ev.iter().any(|e| matches!(e, DinoClusterClientEvent::BabyGrown { dino_id: 9 })), "baby reached adulthood: {ev:?}");
        assert!(!svc.dino(9).unwrap().is_baby);
        assert!(svc.pods[&5].charge_remaining_secs < charge0, "cryopod charge decayed");
        // Sub-second ticks accumulate instead of stepping every call.
        let ev = svc.tick_breeding(0.25, 11.0);
        assert!(ev.is_empty(), "no breeding step below 1 Hz: {ev:?}");
    }

    #[test]
    fn boss_and_imprint_rpc() {
        let mut svc = DinoClusterRpcDispatcher::default();
        let mut baby = rex(5); baby.is_baby = true; baby.baby_age = 0.1; baby.imprint_player_id = 7;
        svc.add_dino(baby);
        svc.imprint_params = ImprintParams { total_maturation_time: 28_800.0, max_cuddle_interval: 28_800.0, ..Default::default() };
        let ev = svc.handle(DinoClusterRequest::Imprint { dino_id: 5, player_id: 7, care: ImprintCare::Cuddle, now: 0.0 });
        assert!(matches!(ev[0], DinoClusterClientEvent::Imprinted { quality, .. } if (quality - 0.5).abs() < 1e-6));
        let ev = svc.handle(DinoClusterRequest::BossTeleport { now: 100.0 });
        assert_eq!(ev, vec![DinoClusterClientEvent::BossTeleportStarted { at: 130.0 }]);
    }
}
