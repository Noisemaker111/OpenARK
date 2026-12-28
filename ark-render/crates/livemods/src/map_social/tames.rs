//! Streams each map viewer's tribe tames (species, name, level, gender, status, position) over
//! `maptames` (wire contract: `ark_contracts::map_tames`). A client only has nearby dinos
//! replicated, so the server walks its actors in slices (a full pass every ~2 s) and sends each
//! viewer only what changed since the last pass. Cryo'd dinos are items, not actors, so they
//! never appear.
use ark_contracts::map_tames::{WireSpecies, WireTame, encode_deletes, encode_reset, encode_species, encode_upserts};
use std::collections::{HashMap, HashSet};

/// A tame moves on the map once it has gone this far (3 m); any other change sends at once.
pub const MOVE_EPSILON_UU: f32 = 300.0;

/// One live tame read on the server.
#[derive(Clone, Debug, PartialEq)]
pub struct TameSnap {
    pub id: u64,
    pub species_path: String,
    pub species_name: String,
    pub level: u16,
    pub flags: u8,
    pub pos: [f32; 3],
    pub name: String,
}

/// What one viewer's client already holds, so each pass sends only the difference.
#[derive(Default)]
pub struct ViewerTames {
    species: HashMap<String, u16>,
    sent: HashMap<u64, WireTame>,
}

impl ViewerTames {
    /// Wire messages that bring the client from what it holds to `cur`.
    /// `full` starts over with a `reset` (new viewer, rejoin, or a livemods reload).
    pub fn update(&mut self, cur: &[TameSnap], full: bool) -> Vec<String> {
        let mut out = Vec::new();
        if full {
            *self = Self::default();
            out.push(encode_reset());
        }
        let mut new_species = Vec::new();
        let mut ups = Vec::new();
        let mut seen = HashSet::with_capacity(cur.len());
        for t in cur {
            if !seen.insert(t.id) {
                continue;
            }
            let next_idx = u16::try_from(self.species.len()).unwrap_or(u16::MAX);
            let species = *self.species.entry(t.species_path.clone()).or_insert_with(|| {
                new_species.push(WireSpecies { idx: next_idx, path: t.species_path.clone(), name: t.species_name.clone() });
                next_idx
            });
            let wire = WireTame { id: t.id, species, level: t.level, flags: t.flags, pos: t.pos, name: t.name.clone() };
            if self.sent.get(&t.id).is_none_or(|prev| tame_changed(prev, &wire)) {
                self.sent.insert(t.id, wire.clone());
                ups.push(wire);
            }
        }
        let mut gone: Vec<u64> = self.sent.keys().filter(|id| !seen.contains(id)).copied().collect();
        gone.sort_unstable();
        for id in &gone {
            self.sent.remove(id);
        }
        out.extend(encode_species(&new_species));
        out.extend(encode_upserts(&ups));
        out.extend(encode_deletes(&gone));
        out
    }
}

fn tame_changed(prev: &WireTame, cur: &WireTame) -> bool {
    if prev.species != cur.species || prev.level != cur.level || prev.flags != cur.flags || prev.name != cur.name {
        return true;
    }
    let d2: f32 = prev.pos.iter().zip(cur.pos.iter()).map(|(a, b)| (a - b) * (a - b)).sum();
    d2 > MOVE_EPSILON_UU * MOVE_EPSILON_UU
}

/// A summoned tame always lands within this distance of the player (100 m).
pub const SUMMON_MAX_UU: f32 = 10_000.0;
/// One summon per player per two minutes (Jon, Dec 20: "has a 2 min cool down"). The phone and
/// the map's right-click share it: they are two ways to make the same call.
pub const SUMMON_COOLDOWN_MS: u64 = 120_000;
/// A Tracker (the radar tier) calls tames within this distance of itself (100 m). A Tek Tracker
/// has no limit.
pub const TRACKER_RANGE_UU: f32 = 10_000.0;
/// Landing rings around the player (uu), nearest first; every one stays inside `SUMMON_MAX_UU`.
const SUMMON_RINGS_UU: [f32; 9] = [500.0, 800.0, 1_200.0, 1_800.0, 2_700.0, 4_000.0, 6_000.0, 8_000.0, 9_500.0];
/// Directions tried on each ring, in degrees from where the player faces (in front first).
const SUMMON_ANGLES_DEG: [f32; 8] = [0.0, 45.0, -45.0, 90.0, -90.0, 135.0, -135.0, 180.0];

/// Why a summon was refused (wire codes for `tamesummon_res err|<code>` and `phone_res err|<code>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummonError {
    /// Seconds until the player may summon again.
    Cooldown(u64),
    SenderDead,
    NotFound,
    NotYours,
    Ridden,
    Carried,
    NoRoom,
    /// The tribe has no Tracker or Tek Tracker placed (never built, or destroyed).
    NoTracker,
    /// The tribe's trackers are all without power.
    Unpowered,
    /// Only Trackers have power, and the tame is more than 100 m from every one of them.
    OutOfRange,
}

impl SummonError {
    /// The wire code; a cooldown carries its seconds (`cooldown:87`).
    pub fn code(self) -> String {
        match self {
            Self::Cooldown(s) => format!("cooldown:{s}"),
            Self::SenderDead => "sender_dead".into(),
            Self::NotFound => "not_found".into(),
            Self::NotYours => "not_yours".into(),
            Self::Ridden => "ridden".into(),
            Self::Carried => "carried".into(),
            Self::NoRoom => "no_room".into(),
            Self::NoTracker => "no_tracker".into(),
            Self::Unpowered => "unpowered".into(),
            Self::OutOfRange => "out_of_range".into(),
        }
    }
}

/// The two tracker tiers. ASE has no tracker structure and new items need a Workshop mod every
/// player downloads, so vanilla powered structures stand in, each with its own engram: a running
/// Electrical Generator is the Tracker (radar, 100 m), a powered Tek Transmitter the Tek Tracker
/// (no limit). Structures Plus versions count too (the cluster runs S+).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrackerTier {
    Radar,
    Tek,
}

impl TrackerTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Radar => "radar",
            Self::Tek => "tek",
        }
    }
}

/// The tier a placed structure's class gives, if it is a tracker.
pub fn tracker_tier(class_name: &str) -> Option<TrackerTier> {
    match class_name {
        "ElectricGenerator_C" | "BP_Generator_C" => Some(TrackerTier::Radar),
        "StorageBox_TekTransmitter_C" | "BP_TransmitterPlus_C" => Some(TrackerTier::Tek),
        _ => None,
    }
}

/// One of a tribe's trackers as the server reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackerState {
    pub tier: TrackerTier,
    pub pos: [f32; 3],
    pub powered: bool,
}

/// Whether the tribe's trackers can call a tame standing at `dino`: any powered Tek Tracker can,
/// a powered Tracker only within `TRACKER_RANGE_UU` of itself.
pub fn tracker_reach(trackers: &[TrackerState], dino: [f32; 3]) -> Result<(), SummonError> {
    if trackers.is_empty() {
        return Err(SummonError::NoTracker);
    }
    let powered: Vec<&TrackerState> = trackers.iter().filter(|t| t.powered).collect();
    if powered.is_empty() {
        return Err(SummonError::Unpowered);
    }
    let in_range = |t: &&TrackerState| {
        let d2: f32 = t.pos.iter().zip(dino.iter()).map(|(a, b)| (a - b) * (a - b)).sum();
        d2 <= TRACKER_RANGE_UU * TRACKER_RANGE_UU
    };
    if powered.iter().any(|t| t.tier == TrackerTier::Tek) || powered.iter().any(in_range) {
        Ok(())
    } else {
        Err(SummonError::OutOfRange)
    }
}

/// `phone_res state|<tier>|<cooldown s>|<x,y,z;...>`: the best powered tier (`tek`, `radar`,
/// `unpowered` when trackers exist but none has power, `none`), the seconds until the next call,
/// and every powered Tracker's position so the phone can grey out tames beyond 100 m of all of them.
pub fn encode_phone_state(trackers: &[TrackerState], cooldown_s: u64) -> String {
    let best = trackers.iter().filter(|t| t.powered).map(|t| t.tier).max();
    let tier = match best {
        Some(t) => t.as_str(),
        None if trackers.is_empty() => "none",
        None => "unpowered",
    };
    let radars: Vec<String> = trackers
        .iter()
        .filter(|t| t.powered && t.tier == TrackerTier::Radar)
        .map(|t| format!("{:.0},{:.0},{:.0}", t.pos[0], t.pos[1], t.pos[2]))
        .collect();
    format!("phone_res state|{tier}|{cooldown_s}|{}", radars.join(";"))
}

/// What the server read off the dino a player asked to summon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SummonTarget {
    pub team: i32,
    pub dead: bool,
    pub ridden: bool,
    /// Carried by something, or carrying something itself.
    pub carried: bool,
}

/// A player may summon a live, unridden, uncarried tame of their own tribe, which is exactly
/// the set the map shows them.
pub fn authorize_summon(sender_alive: bool, sender_team: i32, target: Option<SummonTarget>) -> Result<(), SummonError> {
    if !sender_alive {
        return Err(SummonError::SenderDead);
    }
    let t = target.filter(|t| !t.dead).ok_or(SummonError::NotFound)?;
    if sender_team < ark_server_abi::offsets::WILD_TEAM_MAX || t.team != sender_team {
        return Err(SummonError::NotYours);
    }
    if t.ridden {
        return Err(SummonError::Ridden);
    }
    if t.carried {
        return Err(SummonError::Carried);
    }
    Ok(())
}

/// Ground spots (x, y) to try around a player, nearest first. The first ring clears the tame's
/// own body (`dino_radius`) so big tames don't land on the player.
pub fn summon_spots(player: [f32; 3], yaw_deg: f32, dino_radius: f32) -> Vec<[f32; 2]> {
    let radius = if dino_radius.is_finite() { dino_radius.max(0.0) } else { 0.0 };
    let clearance = (radius * 2.0 + 200.0).min(SUMMON_MAX_UU * 0.5);
    let yaw = if yaw_deg.is_finite() { yaw_deg } else { 0.0 };
    let mut rings: Vec<f32> = SUMMON_RINGS_UU.iter().copied().filter(|&d| d > clearance).collect();
    rings.insert(0, clearance.max(SUMMON_RINGS_UU[0]));
    rings.dedup();
    let mut out = Vec::with_capacity(rings.len() * SUMMON_ANGLES_DEG.len());
    for d in rings {
        for a in SUMMON_ANGLES_DEG {
            let r = (yaw + a).to_radians();
            out.push([player[0] + d * r.cos(), player[1] + d * r.sin()]);
        }
    }
    out
}

/// Where the tame's center goes on top of `ground_z`, if that stays within reach of the player.
pub fn summon_dest(player: [f32; 3], spot: [f32; 2], ground_z: f32, half_height: f32) -> Option<[f32; 3]> {
    let dest = [spot[0], spot[1], ground_z + half_height.max(0.0) + 50.0];
    let d2: f32 = dest.iter().zip(player.iter()).map(|(a, b)| (a - b) * (a - b)).sum();
    (dest.iter().all(|c| c.is_finite()) && d2 <= SUMMON_MAX_UU * SUMMON_MAX_UU).then_some(dest)
}

/// `Raptor_Character_BP_C` -> `Raptor`, for species whose blueprint has no `DescriptiveName`.
pub fn short_species_name(class_name: &str) -> String {
    let base = class_name.trim_end_matches("_C");
    let base = base.split("_Character").next().unwrap_or(base);
    base.trim_end_matches("_BP").replace('_', " ")
}

#[cfg(target_os = "linux")]
pub use live::{phone_state, summon, sync_player, tick};
#[cfg(target_os = "linux")]
pub(crate) use live::{capsule, put_on_open_ground};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_contracts::map_tames::{Aggression, FLAG_BABY, FLAG_FEMALE, FLAG_FOLLOWING, FLAG_RIDDEN, FLAG_WANDERING, pack_flags};
    use ark_server_abi::offsets::WILD_TEAM_MAX;
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, is_valid_uobj, weak_get};
    use ark_server_abi::world::{
        actor_location_arr, actor_root_location, for_each_actor_slice, for_each_actor_while, game_world, object_asset_path,
    };
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    /// A new pass over the world's actors starts at most this often.
    const PASS_INTERVAL: Duration = Duration::from_secs(2);
    /// Actors visited per 100 ms livemods tick, so even a 100k-actor world finishes a pass in
    /// under a second without one long frame.
    const ACTORS_PER_TICK: usize = 16_384;

    #[derive(Default)]
    struct Live {
        viewers: HashMap<Player, ViewerTames>,
        cursor: Option<(usize, usize)>,
        pass_started: Option<Instant>,
        teams: HashSet<i32>,
        building: HashMap<i32, Vec<TameSnap>>,
        last_pass: HashMap<i32, Vec<TameSnap>>,
        /// `UClass*` -> (blueprint class path, species name); cleared every pass so unloaded mod classes never linger.
        classes: HashMap<usize, (String, String)>,
        /// `UClass*` -> tracker tier (None: not a tracker); cleared every pass like `classes`.
        tracker_classes: HashMap<usize, Option<TrackerTier>>,
        /// Per tribe: each tracker actor, its tier and where it stands (power is read when asked).
        trackers_building: HashMap<i32, Vec<(usize, TrackerTier, [f32; 3])>>,
        trackers: HashMap<i32, Vec<(usize, TrackerTier, [f32; 3])>>,
    }

    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }

    fn weak_valid(obj: usize, field: &'static str) -> bool {
        reflect::get::<WeakPtr>(obj, field).is_some_and(|w| unsafe { is_valid_uobj(weak_get(&w)) })
    }

    fn level_of(dino: usize) -> u16 {
        let Some(sc) = reflect::get::<usize>(dino, "MyCharacterStatusComponent").filter(|&s| unsafe { is_valid_uobj(s) }) else {
            return 1;
        };
        let base = reflect::get::<i32>(sc, "BaseCharacterLevel").unwrap_or(1);
        let extra = i32::from(reflect::get::<u16>(sc, "ExtraCharacterLevel").unwrap_or(0));
        u16::try_from((base + extra).max(1)).unwrap_or(u16::MAX)
    }

    /// The id the map shows for a tame: `DinoID1 << 32 | DinoID2`, or the actor address when both are 0.
    fn dino_id(a: usize) -> u64 {
        let id1 = u64::from(reflect::get::<u32>(a, "DinoID1").unwrap_or(0));
        let id2 = u64::from(reflect::get::<u32>(a, "DinoID2").unwrap_or(0));
        if id1 == 0 && id2 == 0 { a as u64 } else { (id1 << 32) | id2 }
    }

    fn snapshot(a: usize, team_wanted: &HashSet<i32>, classes: &mut HashMap<usize, (String, String)>) -> Option<(i32, TameSnap)> {
        if !unsafe { is_valid_uobj(a) } || !reflect::is_a(a, "PrimalDinoCharacter") {
            return None;
        }
        let team = reflect::get::<i32>(a, "TargetingTeam")?;
        if team < WILD_TEAM_MAX || !team_wanted.contains(&team) {
            return None;
        }
        if reflect::get_bool(a, "bIsDead") == Some(true) || reflect::get_bool(a, "bPendingKillPending") == Some(true) {
            return None;
        }
        let pos = actor_root_location(a)
            .map(|v| [v.x, v.y, v.z])
            .or_else(|| actor_location_arr(a))
            .filter(|p| p.iter().all(|c| c.is_finite()) && p.iter().any(|&c| c != 0.0))?;
        let cls = reflect::obj_class(a);
        let (species_path, species_name) = classes
            .entry(cls)
            .or_insert_with(|| {
                let name = reflect::get_fstring(a, "DescriptiveName")
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| short_species_name(&reflect::class_name(a)));
                (object_asset_path(cls).unwrap_or_default(), name)
            })
            .clone();
        let id = dino_id(a);
        let mut bits = 0u8;
        for (field, flag) in [("bIsFemale", FLAG_FEMALE), ("bEnableTamedWandering", FLAG_WANDERING), ("bIsBaby", FLAG_BABY)] {
            if reflect::get_bool(a, field) == Some(true) {
                bits |= flag;
            }
        }
        if weak_valid(a, "TamedFollowTarget") {
            bits |= FLAG_FOLLOWING;
        }
        if weak_valid(a, "Rider") {
            bits |= FLAG_RIDDEN;
        }
        let aggression = Aggression::from_level(reflect::get::<i32>(a, "TamedAggressionLevel").unwrap_or(1));
        let name = reflect::get_fstring(a, "TamedName").map(|s| s.trim().to_string()).unwrap_or_default();
        let flags = pack_flags(bits, aggression);
        Some((team, TameSnap { id, species_path, species_name, level: level_of(a), flags, pos, name }))
    }

    thread_local! {
        static SUMMON_LAST: RefCell<HashMap<Player, Instant>> = RefCell::new(HashMap::new());
    }

    /// A placed tracker of a wanted tribe: (team, actor, tier, position).
    fn tracker_of(a: usize, teams: &HashSet<i32>, classes: &mut HashMap<usize, Option<TrackerTier>>) -> Option<(i32, usize, TrackerTier, [f32; 3])> {
        if !unsafe { is_valid_uobj(a) } {
            return None;
        }
        let tier = (*classes.entry(reflect::obj_class(a)).or_insert_with(|| tracker_tier(&reflect::class_name(a))))?;
        let team = reflect::get::<i32>(a, "TargetingTeam")?;
        if !teams.contains(&team) || reflect::get_bool(a, "bPendingKillPending") == Some(true) {
            return None;
        }
        let pos = actor_root_location(a).map(|v| [v.x, v.y, v.z]).or_else(|| actor_location_arr(a))?;
        Some((team, a, tier, pos))
    }

    /// A generator runs (`bContainerActivated`); a Tek Transmitter has power (`bIsPowered`,
    /// what APrimalStructureItemContainer::IsPowered returns).
    fn powered(a: usize) -> bool {
        reflect::get_bool(a, "bIsPowered") == Some(true) || reflect::get_bool(a, "bContainerActivated") == Some(true)
    }

    /// The tribe's trackers from the last finished pass, still standing, with power read now.
    fn trackers_now(team: i32) -> Vec<TrackerState> {
        LIVE.with(|cell| {
            cell.borrow().trackers.get(&team).map_or_else(Vec::new, |v| {
                v.iter()
                    .filter(|(a, ..)| unsafe { is_valid_uobj(*a) } && reflect::get_bool(*a, "bPendingKillPending") != Some(true))
                    .map(|&(a, tier, pos)| TrackerState { tier, pos, powered: powered(a) })
                    .collect()
            })
        })
    }

    fn cooldown_left_s(p: Player, now: Instant) -> u64 {
        let cool = Duration::from_millis(SUMMON_COOLDOWN_MS);
        SUMMON_LAST.with(|m| m.borrow().get(&p).map_or(0, |&t| cool.saturating_sub(now.duration_since(t)).as_secs_f32().ceil() as u64))
    }

    /// `arkmods phonestate`: what the phone shows before its menu (tier, cooldown, Tracker spots).
    pub fn phone_state(p: Player) -> String {
        encode_phone_state(&trackers_now(players::tribe_id(p)), cooldown_left_s(p, Instant::now()))
    }

    /// Finds the live dino the map knows as `id`.
    fn find_dino(world: usize, id: u64) -> Option<usize> {
        let mut found = None;
        for_each_actor_while(world, |a| {
            if unsafe { is_valid_uobj(a) } && reflect::is_a(a, "PrimalDinoCharacter") && dino_id(a) == id {
                found = Some(a);
                return false;
            }
            true
        });
        found
    }

    fn summon_target(dino: usize) -> SummonTarget {
        SummonTarget {
            team: reflect::get::<i32>(dino, "TargetingTeam").unwrap_or(0),
            dead: reflect::get_bool(dino, "bIsDead") == Some(true) || reflect::get_bool(dino, "bPendingKillPending") == Some(true),
            ridden: weak_valid(dino, "Rider"),
            carried: reflect::get_bool(dino, "bIsCarried") == Some(true)
                || reflect::get_bool(dino, "bIsCarryingCharacter") == Some(true)
                || weak_valid(dino, "CarriedCharacter"),
        }
    }

    /// `(radius, half height)` of the dino's collision capsule.
    pub(crate) fn capsule(dino: usize) -> (f32, f32) {
        let root = reflect::get::<usize>(dino, "RootComponent").filter(|&r| unsafe { is_valid_uobj(r) });
        let read = |field: &'static str, default: f32| {
            root.and_then(|r| reflect::get::<f32>(r, field)).filter(|v| v.is_finite() && *v > 0.0 && *v < 5_000.0).unwrap_or(default)
        };
        (read("CapsuleRadius", 100.0), read("CapsuleHalfHeight", 150.0))
    }

    /// Moves `dino` onto the nearest open ground around the player at `at`, facing them.
    pub(crate) fn put_on_open_ground(world: usize, dino: usize, at: [f32; 3], yaw: f32) -> Option<[f32; 3]> {
        let (radius, half_height) = capsule(dino);
        // Look for ground from a little above the player down past their feet, so in a cave the
        // tame lands on the cave floor rather than on the mountain above it.
        let (top, bottom) = (at[2] + 1_000.0, at[2] - 4_000.0);
        summon_spots(at, yaw, radius).into_iter().find_map(|spot| {
            let ground = super::super::live::trace_ground_z(world, spot[0], spot[1], top, bottom)?;
            let dest = summon_dest(at, spot, ground, half_height)?;
            // The checked TeleportTo refuses (or nudges out of) spots where the tame's capsule
            // would sit inside rock or a wall.
            let face = (at[1] - dest[1]).atan2(at[0] - dest[0]).to_degrees();
            super::super::live::teleport_actor_checked(dino, dest, face).then_some(dest)
        })
    }

    /// `arkmods tamesummon <id>`: teleports one of the player's tribe tames onto open ground within
    /// `SUMMON_MAX_UU` of them. Returns the tame's display name.
    pub fn summon(gm: usize, p: Player, id: u64) -> Result<String, SummonError> {
        let now = Instant::now();
        let left = cooldown_left_s(p, now);
        if left > 0 {
            return Err(SummonError::Cooldown(left));
        }
        let (surv, mount) = p.resolve();
        let surv = surv.map_or(0, ark_modkit::Survivor::ptr);
        let alive = surv != 0 && reflect::get_bool(surv, "bIsDead") != Some(true);
        let anchor = if mount != 0 { mount } else { surv };
        let player_at = if alive { super::super::live::world_location_yaw(anchor) } else { None };
        let world = if unsafe { is_valid_uobj(gm) } { unsafe { ark_server_abi::world::get_world_from_actor(gm) } } else { game_world() };
        let dino = find_dino(world, id);
        authorize_summon(alive && player_at.is_some(), players::tribe_id(p), dino.map(summon_target))?;
        let (Some(dino), Some((at, yaw))) = (dino, player_at) else { return Err(SummonError::NotFound) };
        let dino_at = actor_root_location(dino).map(|v| [v.x, v.y, v.z]).or_else(|| actor_location_arr(dino)).ok_or(SummonError::NotFound)?;
        tracker_reach(&trackers_now(players::tribe_id(p)), dino_at)?;
        let name = reflect::get_fstring(dino, "TamedName")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| reflect::get_fstring(dino, "DescriptiveName").filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| short_species_name(&reflect::class_name(dino)));
        let dest = put_on_open_ground(world, dino, at, yaw).ok_or(SummonError::NoRoom)?;
        SUMMON_LAST.with(|m| m.borrow_mut().insert(p, now));
        eprintln!("livemods: map_social: {} summoned tame {id:#x} ({name}) to ({:.0}, {:.0}, {:.0})", players::name(p), dest[0], dest[1], dest[2]);
        Ok(name)
    }

    fn send_all(p: Player, msgs: Vec<String>) {
        for m in msgs {
            players::send(p, &m);
        }
    }

    /// Sends a newly capable client (`hello` / rejoin) its tribe's tames from the last finished pass.
    pub fn sync_player(p: Player) {
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            let team = players::tribe_id(p);
            let mut vt = ViewerTames::default();
            let msgs = vt.update(l.last_pass.get(&team).map_or(&[][..], Vec::as_slice), true);
            l.viewers.insert(p, vt);
            send_all(p, msgs);
        });
    }

    /// Runs on livemods' 100 ms pass: advances the sliced actor walk and, when a pass finishes,
    /// sends every map viewer the changes to their tribe's tames. Idle when nobody can view.
    pub fn tick(gm: usize, capable: &HashSet<Player>, now: Instant) {
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            if capable.is_empty() {
                *l = Live::default();
                return;
            }
            l.viewers.retain(|p, _| capable.contains(p));
            let cursor = match l.cursor {
                Some(c) => c,
                None if l.pass_started.is_some_and(|t| now.duration_since(t) < PASS_INTERVAL) => return,
                None => {
                    l.pass_started = Some(now);
                    l.teams = capable.iter().map(|&p| players::tribe_id(p)).filter(|&t| t >= WILD_TEAM_MAX).collect();
                    l.building.clear();
                    l.classes.clear();
                    l.tracker_classes.clear();
                    l.trackers_building.clear();
                    (0, 0)
                }
            };
            let world = if unsafe { is_valid_uobj(gm) } { unsafe { ark_server_abi::world::get_world_from_actor(gm) } } else { game_world() };
            let Live { teams, building, classes, tracker_classes, trackers_building, .. } = &mut *l;
            let next = for_each_actor_slice(world, cursor, ACTORS_PER_TICK, |a| {
                if let Some((team, snap)) = snapshot(a, teams, classes) {
                    building.entry(team).or_default().push(snap);
                } else if let Some((team, actor, tier, pos)) = tracker_of(a, teams, tracker_classes) {
                    trackers_building.entry(team).or_default().push((actor, tier, pos));
                }
            });
            l.cursor = next;
            if next.is_some() {
                return;
            }
            l.last_pass = std::mem::take(&mut l.building);
            l.trackers = std::mem::take(&mut l.trackers_building);
            for &p in capable {
                let team = players::tribe_id(p);
                let Live { viewers, last_pass, .. } = &mut *l;
                let full = !viewers.contains_key(&p);
                let msgs = viewers.entry(p).or_default().update(last_pass.get(&team).map_or(&[][..], Vec::as_slice), full);
                send_all(p, msgs);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::map_tames::{TamesMsg, decode};

    fn snap(id: u64, species: &str, x: f32) -> TameSnap {
        TameSnap {
            id,
            species_path: format!("/Game/Dinos/{species}/{species}_Character_BP.{species}_Character_BP_C"),
            species_name: species.to_string(),
            level: 120,
            flags: 1,
            pos: [x, 0.0, 0.0],
            name: format!("{species} {id}"),
        }
    }

    fn decoded(msgs: &[String]) -> Vec<TamesMsg> {
        msgs.iter().map(|m| decode(m.strip_prefix("maptames ").unwrap()).unwrap()).collect()
    }

    #[test]
    fn first_update_sends_species_then_every_tame_and_repeats_send_nothing() {
        let mut vt = ViewerTames::default();
        let cur = vec![snap(1, "Raptor", 0.0), snap(2, "Rex", 10.0), snap(3, "Raptor", 20.0)];
        let msgs = decoded(&vt.update(&cur, true));
        assert_eq!(msgs[0], TamesMsg::Reset);
        let TamesMsg::Species(sp) = &msgs[1] else { panic!("{msgs:?}") };
        assert_eq!(sp.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["Raptor", "Rex"]);
        let TamesMsg::Upsert(ups) = &msgs[2] else { panic!() };
        assert_eq!(ups.iter().map(|t| (t.id, t.species)).collect::<Vec<_>>(), vec![(1, 0), (2, 1), (3, 0)]);
        assert_eq!(msgs.len(), 3);
        assert!(vt.update(&cur, false).is_empty(), "nothing changed, nothing sent");
    }

    #[test]
    fn small_moves_wait_big_moves_renames_and_deaths_send_once() {
        let mut vt = ViewerTames::default();
        vt.update(&[snap(1, "Raptor", 0.0), snap(2, "Rex", 0.0)], true);
        // 2 m drift stays quiet; drift accumulates against what was sent, so 4 m total goes out.
        assert!(vt.update(&[snap(1, "Raptor", 200.0), snap(2, "Rex", 0.0)], false).is_empty());
        let msgs = decoded(&vt.update(&[snap(1, "Raptor", 400.0), snap(2, "Rex", 0.0)], false));
        let [TamesMsg::Upsert(ups)] = msgs.as_slice() else { panic!("{msgs:?}") };
        assert_eq!((ups[0].id, ups[0].pos[0]), (1, 400.0));
        let mut renamed = snap(2, "Rex", 0.0);
        renamed.name = "Big Red".into();
        let msgs = decoded(&vt.update(&[renamed.clone(), snap(1, "Raptor", 400.0)], false));
        let [TamesMsg::Upsert(ups)] = msgs.as_slice() else { panic!("{msgs:?}") };
        assert_eq!(ups[0].name, "Big Red");
        // Raptor 1 died (or was cryo'd): one delete, and a new species arrives with its table row first.
        let msgs = decoded(&vt.update(&[renamed, snap(9, "Argentavis", 5.0)], false));
        assert!(matches!(&msgs[0], TamesMsg::Species(sp) if sp[0].idx == 2 && sp[0].name == "Argentavis"));
        assert!(matches!(&msgs[1], TamesMsg::Upsert(u) if u.len() == 1 && u[0].id == 9 && u[0].species == 2));
        assert_eq!(msgs[2], TamesMsg::Delete(vec![1]));
    }

    #[test]
    fn full_resync_resets_and_duplicate_ids_count_once() {
        let mut vt = ViewerTames::default();
        vt.update(&[snap(1, "Raptor", 0.0)], true);
        let msgs = decoded(&vt.update(&[snap(1, "Raptor", 0.0), snap(1, "Raptor", 0.0)], true));
        assert_eq!(msgs[0], TamesMsg::Reset);
        assert!(matches!(&msgs[2], TamesMsg::Upsert(u) if u.len() == 1));
        assert_eq!(decoded(&vt.update(&[], true)), vec![TamesMsg::Reset]);
        assert_eq!(short_species_name("Raptor_Character_BP_C"), "Raptor");
        assert_eq!(short_species_name("Bigfoot_Character_BP_Aggressive_C"), "Bigfoot");
        assert_eq!(short_species_name("Dodo_Character_BP_C"), "Dodo");
        assert_eq!(short_species_name("Spino_Character_BP_C"), "Spino");
        assert_eq!(short_species_name("Pela_Ice_C"), "Pela Ice");
    }

    #[test]
    fn only_your_tribes_live_unridden_uncarried_tames_can_be_summoned() {
        let mine = SummonTarget { team: 50_000_001, dead: false, ridden: false, carried: false };
        assert_eq!(authorize_summon(true, 50_000_001, Some(mine)), Ok(()));
        assert_eq!(authorize_summon(false, 50_000_001, Some(mine)), Err(SummonError::SenderDead));
        assert_eq!(authorize_summon(true, 50_000_001, None), Err(SummonError::NotFound));
        assert_eq!(authorize_summon(true, 50_000_001, Some(SummonTarget { dead: true, ..mine })), Err(SummonError::NotFound));
        assert_eq!(authorize_summon(true, 50_000_002, Some(mine)), Err(SummonError::NotYours));
        // A wild dino and a tribeless sender never match, even on equal team numbers.
        let wild = SummonTarget { team: 0, ..mine };
        assert_eq!(authorize_summon(true, 0, Some(wild)), Err(SummonError::NotYours));
        assert_eq!(authorize_summon(true, 50_000_001, Some(SummonTarget { ridden: true, ..mine })), Err(SummonError::Ridden));
        assert_eq!(authorize_summon(true, 50_000_001, Some(SummonTarget { carried: true, ..mine })), Err(SummonError::Carried));
    }

    #[test]
    fn landing_spots_start_in_front_clear_the_body_and_stay_within_100_m() {
        let at = [1_000.0, -2_000.0, 300.0];
        let spots = summon_spots(at, 90.0, 40.0);
        let d = |s: &[f32; 2]| (s[0] - at[0]).hypot(s[1] - at[1]);
        // First spot: 5 m straight ahead (yaw 90 = +Y).
        assert!((spots[0][0] - at[0]).abs() < 0.01 && (spots[0][1] - (at[1] + 500.0)).abs() < 0.01, "{:?}", spots[0]);
        assert!(spots.windows(2).all(|w| d(&w[0]) <= d(&w[1]) + 0.01), "nearest rings first");
        assert!(spots.iter().all(|s| d(s) <= SUMMON_MAX_UU));
        // A huge tame (6 m radius) never gets a spot inside its own body's reach of the player.
        let big = summon_spots(at, 0.0, 600.0);
        assert!(big.iter().all(|s| d(s) >= 1_399.0), "{:?}", big[0]);
        assert!(big.iter().all(|s| d(s) <= SUMMON_MAX_UU));
        assert!(summon_spots(at, f32::NAN, f32::NAN).iter().all(|s| s.iter().all(|c| c.is_finite())));
        // Landing height sits the capsule on the ground; 105 m out, or down a 100 m cliff, is out of reach.
        assert_eq!(summon_dest(at, [1_500.0, -2_000.0], 250.0, 120.0), Some([1_500.0, -2_000.0, 420.0]));
        assert_eq!(summon_dest(at, [11_500.0, -2_000.0], 250.0, 120.0), None);
        assert_eq!(summon_dest(at, [1_500.0, -2_000.0], -10_000.0, 120.0), None);
    }

    fn tracker(tier: TrackerTier, x: f32, powered: bool) -> TrackerState {
        TrackerState { tier, pos: [x, 0.0, 0.0], powered }
    }

    #[test]
    fn a_tracker_calls_within_100_m_of_itself_and_a_tek_tracker_from_anywhere() {
        let radar = tracker(TrackerTier::Radar, 0.0, true);
        assert_eq!(tracker_reach(&[radar], [9_999.0, 0.0, 0.0]), Ok(()));
        assert_eq!(tracker_reach(&[radar], [10_001.0, 0.0, 0.0]), Err(SummonError::OutOfRange));
        // Two Trackers: in range of either one is enough.
        assert_eq!(tracker_reach(&[radar, tracker(TrackerTier::Radar, 50_000.0, true)], [45_000.0, 0.0, 0.0]), Ok(()));
        let tek = tracker(TrackerTier::Tek, 0.0, true);
        assert_eq!(tracker_reach(&[tek], [5_000_000.0, 0.0, 0.0]), Ok(()));
    }

    #[test]
    fn no_tracker_or_no_power_refuses_with_its_own_reason() {
        assert_eq!(tracker_reach(&[], [0.0; 3]), Err(SummonError::NoTracker));
        let off = [tracker(TrackerTier::Radar, 0.0, false), tracker(TrackerTier::Tek, 0.0, false)];
        assert_eq!(tracker_reach(&off, [0.0; 3]), Err(SummonError::Unpowered));
        // An unpowered Tek Tracker does not lift the powered Tracker's range.
        let mixed = [tracker(TrackerTier::Radar, 0.0, true), tracker(TrackerTier::Tek, 0.0, false)];
        assert_eq!(tracker_reach(&mixed, [20_000.0, 0.0, 0.0]), Err(SummonError::OutOfRange));
    }

    #[test]
    fn tracker_classes_and_wire_codes() {
        assert_eq!(tracker_tier("ElectricGenerator_C"), Some(TrackerTier::Radar));
        assert_eq!(tracker_tier("BP_Generator_C"), Some(TrackerTier::Radar));
        assert_eq!(tracker_tier("StorageBox_TekTransmitter_C"), Some(TrackerTier::Tek));
        assert_eq!(tracker_tier("BP_TransmitterPlus_C"), Some(TrackerTier::Tek));
        assert_eq!(tracker_tier("StorageBox_TekGenerator_C"), None);
        assert_eq!(SummonError::Cooldown(87).code(), "cooldown:87");
        assert_eq!(SummonError::OutOfRange.code(), "out_of_range");
        assert_eq!(SUMMON_COOLDOWN_MS, 120_000);
    }

    #[test]
    fn phone_state_names_the_best_powered_tier_and_the_tracker_spots() {
        assert_eq!(encode_phone_state(&[], 0), "phone_res state|none|0|");
        assert_eq!(encode_phone_state(&[tracker(TrackerTier::Radar, 0.0, false)], 0), "phone_res state|unpowered|0|");
        assert_eq!(encode_phone_state(&[tracker(TrackerTier::Radar, 1500.0, true)], 42), "phone_res state|radar|42|1500,0,0");
        let both = [tracker(TrackerTier::Radar, 1.0, true), tracker(TrackerTier::Tek, 2.0, true)];
        assert_eq!(encode_phone_state(&both, 0), "phone_res state|tek|0|1,0,0");
    }
}
