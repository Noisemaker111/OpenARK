//! O(1) bed enumeration from APrimalWorldSettings::ActorLists[9] (AL_BEDS), diff streaming, and safe bed wake-up / fast travel.
use crate::map_social::{BedRemoteWake, clean_wire_name};
use ark_server_abi::offsets::WILD_TEAM_MAX;
use ark_server_abi::ue::to_world;

/// `EActorListsBP::AL_BEDS` index inside `AWorldSettings::ActorLists[34]`.
pub const AL_BEDS_INDEX: usize = 9;
/// Vanilla ARK `ServerRequestFastTravelToPoint` source-bed proximity requirement (20 m).
pub const FAST_TRAVEL_SOURCE_RADIUS_UU: f32 = 2000.0;
/// Minimum vertical clearance above a bed's origin when remote-teleporting onto it.
pub const MIN_BED_SPAWN_Z_OFFSET: f32 = 60.0;

#[derive(Clone, Debug, PartialEq)]
pub struct BedEntry {
    pub bed_id: i32,
    pub team: i32,
    pub name: String,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub spawn_offset: [f32; 3],
    pub next_allowed_use_time: f64,
    pub use_cooldown_time: f32,
    pub is_bag: bool,
    pub cooldown_s: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BedCmd {
    ListReq,
    Wake { bed_id: i32 },
}

pub fn is_bed_command(text: &str) -> bool {
    let t = text.trim();
    t == "arkmods beds_req"
        || t == "arkmods beds"
        || t.starts_with("arkmods bedwake ")
        || t.starts_with("arkmods bed_travel ")
        || t.starts_with("arkmods bed_respawn ")
}

pub fn parse_bed_command(text: &str) -> Option<BedCmd> {
    let rest = text.trim().strip_prefix("arkmods ")?.trim();
    if rest == "beds_req" || rest == "beds" {
        return Some(BedCmd::ListReq);
    }
    let (verb, arg) = rest.split_once(' ')?;
    let arg = arg.trim();
    if arg.is_empty() || arg.contains(char::is_whitespace) {
        return None;
    }
    match verb {
        "bedwake" | "bed_travel" | "bed_respawn" => {
            let bed_id = arg.parse::<i32>().ok().filter(|&id| id > 0)?;
            Some(BedCmd::Wake { bed_id })
        }
        _ => None,
    }
}

/// True when `bed_team` belongs to `player_team` (both must be valid player/tribe teams >= `WILD_TEAM_MAX`).
pub fn bed_belongs_to(bed_team: i32, player_team: i32) -> bool {
    bed_team >= WILD_TEAM_MAX && player_team >= WILD_TEAM_MAX && bed_team == player_team
}

/// Remaining cooldown seconds on a bed (`0.0` when ready).
pub fn bed_cooldown_remaining(next_allowed_use_time: f64, net_time: f64) -> f64 {
    if !next_allowed_use_time.is_finite() || !net_time.is_finite() {
        return 0.0;
    }
    (next_allowed_use_time - net_time).max(0.0)
}

pub fn encode_bed_entry(b: &BedEntry) -> String {
    let fallback = if b.is_bag { "Sleeping Bag" } else { "Bed" };
    let clean = clean_wire_name(&b.name, 40);
    let label = if clean.is_empty() { fallback } else { clean.as_str() };
    format!(
        "{}|{:.0}|{:.0}|{:.0}|{}|{}|{label}",
        b.bed_id,
        b.pos[0].round(),
        b.pos[1].round(),
        b.pos[2].round(),
        b.cooldown_s,
        u8::from(b.is_bag),
    )
}

/// Encodes a player's owned beds into one or more `mapbeds <seq>/<total> <entries>` messages.
pub fn encode_beds_chunks(beds: &[BedEntry], max_len: usize) -> Vec<String> {
    if beds.is_empty() {
        return vec!["mapbeds 1/1 ".to_string()];
    }
    let budget = max_len.saturating_sub(20).max(120);
    let mut groups: Vec<String> = Vec::new();
    let mut cur = String::new();
    for b in beds {
        let encoded = encode_bed_entry(b);
        if !cur.is_empty() && cur.len() + 1 + encoded.len() > budget {
            groups.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(';');
        }
        cur.push_str(&encoded);
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    let total = groups.len();
    groups
        .into_iter()
        .enumerate()
        .map(|(i, body)| format!("mapbeds {}/{total} {body}", i + 1))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BedWakeAction {
    /// Player is dead: invoke `AShooterPlayerController::ServerRequestRespawnAtPoint(bed_id, -1)`.
    RespawnAtPoint { bed_id: i32 },
    /// Player is alive near a source bed: invoke vanilla `ServerRequestFastTravelToPoint(from, dest)`.
    VanillaFastTravel { from_bed_id: i32, dest_bed_id: i32 },
    /// Player is alive and `bed_remote_wake` teleport policy is enabled: safe teleport to bed spawn offset.
    RemoteTeleport { bed_id: i32, dest: [f32; 3], yaw: f32, cooldown_time: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BedWakeError {
    NotFound,
    NotOwned,
    OnCooldown(u32),
    TooFarFromSourceBed,
    MustDismount,
    InvalidDestination,
}

impl BedWakeError {
    pub fn wire_code(self) -> String {
        match self {
            Self::NotFound => "not_found".into(),
            Self::NotOwned => "not_owned".into(),
            Self::OnCooldown(s) => format!("cooldown_{s}s"),
            Self::TooFarFromSourceBed => "need_nearby_bed".into(),
            Self::MustDismount => "must_dismount".into(),
            Self::InvalidDestination => "invalid_dest".into(),
        }
    }
}

fn dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// Resolves effective bed remote-wake mode: admins default to keep-inventory `Teleport`
/// so they can click any bed on the map to fast-travel there without losing gear.
#[inline]
pub fn effective_bed_remote_wake(policy: BedRemoteWake, is_admin: bool) -> BedRemoteWake {
    if is_admin { BedRemoteWake::Teleport } else { policy }
}

/// Validates ownership, cooldown, life state, and source-bed proximity / remote-wake policy
/// to decide the exact safe server action for `arkmods bedwake <bed_id>`.
#[allow(clippy::too_many_arguments)]
pub fn plan_bed_wake(
    all_beds: &[BedEntry],
    bed_id: i32,
    player_team: i32,
    net_time: f64,
    alive: bool,
    is_riding: bool,
    player_pos: Option<[f32; 3]>,
    remote_wake: BedRemoteWake,
) -> Result<BedWakeAction, BedWakeError> {
    let Some(target) = all_beds.iter().find(|b| b.bed_id == bed_id) else {
        return Err(BedWakeError::NotFound);
    };
    if !bed_belongs_to(target.team, player_team) {
        return Err(BedWakeError::NotOwned);
    }
    let rem = bed_cooldown_remaining(target.next_allowed_use_time, net_time);
    if rem > 0.0 {
        return Err(BedWakeError::OnCooldown(rem.ceil() as u32));
    }
    if !alive {
        return Ok(BedWakeAction::RespawnAtPoint { bed_id });
    }
    if remote_wake == BedRemoteWake::Teleport {
        if is_riding {
            return Err(BedWakeError::MustDismount);
        }
        if !target.pos.iter().all(|v| v.is_finite() && v.abs() < 1e7) || !target.yaw.is_finite() {
            return Err(BedWakeError::InvalidDestination);
        }
        let off = [
            if target.spawn_offset[0].is_finite() { target.spawn_offset[0] } else { 0.0 },
            if target.spawn_offset[1].is_finite() { target.spawn_offset[1] } else { 0.0 },
            if target.spawn_offset[2].is_finite() {
                target.spawn_offset[2].max(MIN_BED_SPAWN_Z_OFFSET)
            } else {
                MIN_BED_SPAWN_Z_OFFSET
            },
        ];
        let dest = to_world(target.pos, target.yaw, off);
        return Ok(BedWakeAction::RemoteTeleport {
            bed_id,
            dest,
            yaw: target.yaw,
            cooldown_time: target.use_cooldown_time.max(0.0),
        });
    }
    // Vanilla alive fast travel: require an owned source bed within 20 m (2000 uu).
    let Some(ppos) = player_pos else {
        return Err(BedWakeError::TooFarFromSourceBed);
    };
    let max_d2 = FAST_TRAVEL_SOURCE_RADIUS_UU * FAST_TRAVEL_SOURCE_RADIUS_UU;
    let nearest_source = all_beds
        .iter()
        .filter(|b| b.bed_id != bed_id && bed_belongs_to(b.team, player_team))
        .filter_map(|b| {
            let d2 = dist_sq(b.pos, ppos);
            (d2 <= max_d2).then_some((b.bed_id, d2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1));
    match nearest_source {
        Some((from_bed_id, _)) => Ok(BedWakeAction::VanillaFastTravel { from_bed_id, dest_bed_id: bed_id }),
        None => Err(BedWakeError::TooFarFromSourceBed),
    }
}

#[cfg(target_os = "linux")]
pub use live::{bed_count, client_command, sync_player, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::map_social;
    use crate::players::{self, Player};
    use ark_server_abi::offsets::{TELEPORT_TO, WORLD_GAME_STATE, WORLD_TIME_SECONDS, prologue_ok};
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{FRotator, FVector, is_valid_uobj, read_tarray};
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{
        actor_location_yaw, actor_root_location, game_world, get_world_from_actor, persistent_world_settings,
    };
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Verified Linux `APrimalStructureBed::FindBedWithID` (`0xc6a050`), reading `ActorLists[9]` at `ws + 0x600`.
    const LINUX_FIND_BED_WITH_ID: usize = 0xc6a050;
    const LINUX_FIND_BED_WITH_ID_PROLOGUE: &[u8] =
        &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50];
    const LINUX_WS_ACTOR_LISTS_9_OFF: usize = 0x600;

    /// Verified Linux `AShooterPlayerController::ServerRequestRespawnAtPoint_Implementation(this, bed_id, region)`.
    const LINUX_SERVER_RESPAWN_AT_POINT: usize = 0xf6d800;
    const LINUX_SERVER_RESPAWN_PROLOGUE: &[u8] =
        &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53];

    /// Verified Linux `AShooterPlayerController::ServerRequestFastTravelToPoint_Implementation(this, from, dest)`.
    const LINUX_SERVER_FAST_TRAVEL_TO_POINT: usize = 0xf6d920;
    const LINUX_SERVER_FAST_TRAVEL_PROLOGUE: &[u8] =
        &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];

    const DIFF_INTERVAL: Duration = Duration::from_secs(2);

    struct Live {
        last_poll: Option<Instant>,
        last_sent: HashMap<Player, Vec<String>>,
    }

    impl Default for Live {
        fn default() -> Self {
            Self { last_poll: None, last_sent: HashMap::new() }
        }
    }

    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }

    fn resolve_world_and_net_time(gm: usize) -> (usize, f64) {
        let world = if gm >= 0x10000 { unsafe { get_world_from_actor(gm) } } else { game_world() };
        if world < 0x10000 {
            return (0, 0.0);
        }
        let gs = reflect::get::<usize>(gm, "GameState")
            .filter(|&p| p >= 0x10000)
            .unwrap_or_else(|| unsafe { *((world + WORLD_GAME_STATE) as *const usize) });
        let net_time = (gs >= 0x10000)
            .then(|| reflect::get::<f64>(gs, "NetworkTime"))
            .flatten()
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or_else(|| unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) });
        (world, net_time)
    }

    /// O(1) count of registered beds in `APrimalWorldSettings::ActorLists[9]` (`AL_BEDS`).
    pub fn bed_count(gm: usize) -> Option<u32> {
        let (world, _) = resolve_world_and_net_time(gm);
        if world < 0x10000 {
            return None;
        }
        let (ws, _) = unsafe { persistent_world_settings(world) };
        if !unsafe { is_valid_uobj(ws) } {
            return None;
        }
        let list_off = reflect::offset(ws, "ActorLists")
            .map(|o| o + AL_BEDS_INDEX * 16)
            .or_else(|| {
                unsafe { prologue_ok(LINUX_FIND_BED_WITH_ID, LINUX_FIND_BED_WITH_ID_PROLOGUE) }
                    .then_some(LINUX_WS_ACTOR_LISTS_9_OFF)
            })?;
        let (_, num) = unsafe { read_tarray(ws + list_off) };
        Some(num as u32)
    }

    /// Reads all valid beds in O(1) from `APrimalWorldSettings::ActorLists[9]` (`AL_BEDS`),
    /// returning `(actor_ptr, BedEntry)` sorted by `bed_id`.
    fn read_world_beds(world: usize, net_time: f64) -> Vec<(usize, BedEntry)> {
        if world < 0x10000 {
            return Vec::new();
        }
        let (ws, _) = unsafe { persistent_world_settings(world) };
        if !unsafe { is_valid_uobj(ws) } {
            return Vec::new();
        }
        let list_off = reflect::offset(ws, "ActorLists")
            .map(|o| o + AL_BEDS_INDEX * 16)
            .or_else(|| {
                unsafe { prologue_ok(LINUX_FIND_BED_WITH_ID, LINUX_FIND_BED_WITH_ID_PROLOGUE) }
                    .then_some(LINUX_WS_ACTOR_LISTS_9_OFF)
            });
        let Some(list_off) = list_off else { return Vec::new() };
        let (data_raw, num) = unsafe { read_tarray(ws + list_off) };
        if data_raw.is_null() || num == 0 {
            return Vec::new();
        }
        let actors = data_raw as *const usize;
        let mut out = Vec::with_capacity(num.min(512));
        for i in 0..num {
            let bed = unsafe { *actors.add(i) };
            if !unsafe { is_valid_uobj(bed) } {
                continue;
            }
            let Some(bed_id) = reflect::get::<i32>(bed, "BedID").filter(|&id| id > 0) else {
                continue;
            };
            let team = reflect::get::<i32>(bed, "TargetingTeam").unwrap_or(0);
            let rel = actor_location_yaw(bed);
            let yaw = rel.map_or(0.0, |(_, y)| if y.is_finite() { y } else { 0.0 });
            let pos = actor_root_location(bed)
                .map(|v| [v.x, v.y, v.z])
                .filter(|p| p.iter().all(|c| c.is_finite()) && (p[0] != 0.0 || p[1] != 0.0 || p[2] != 0.0))
                .or_else(|| rel.map(|(p, _)| p))
                .unwrap_or([0.0; 3]);
            let name = reflect::get_fstring(bed, "BedName").unwrap_or_default();
            let next_use = reflect::get::<f64>(bed, "NextAllowedUseTime").unwrap_or(0.0);
            let cooldown_time = reflect::get::<f32>(bed, "UseCooldownTime").unwrap_or(300.0);
            let is_bag = reflect::get_bool(bed, "bDestroyAfterRespawnUse").unwrap_or(false);
            let spawn_offset = reflect::get::<[f32; 3]>(bed, "PlayerSpawnLocOffset")
                .unwrap_or([0.0, 0.0, MIN_BED_SPAWN_Z_OFFSET]);
            let rem = bed_cooldown_remaining(next_use, net_time);
            out.push((
                bed,
                BedEntry {
                    bed_id,
                    team,
                    name,
                    pos,
                    yaw,
                    spawn_offset,
                    next_allowed_use_time: next_use,
                    use_cooldown_time: cooldown_time,
                    is_bag,
                    cooldown_s: rem.ceil() as u32,
                },
            ));
        }
        out.sort_by_key(|(_, b)| b.bed_id);
        out
    }

    fn owned_beds_for(all: &[(usize, BedEntry)], team: i32) -> Vec<BedEntry> {
        all.iter()
            .filter(|(_, b)| bed_belongs_to(b.team, team))
            .map(|(_, b)| b.clone())
            .collect()
    }

    fn send_beds_if_changed(l: &mut Live, p: Player, all: &[(usize, BedEntry)], force: bool) {
        let team = players::tribe_id(p);
        let owned = owned_beds_for(all, team);
        let msgs = encode_beds_chunks(&owned, crate::map_social::MAX_WIRE_LEN);
        if !force && l.last_sent.get(&p) == Some(&msgs) {
            return;
        }
        for m in &msgs {
            players::send(p, m);
        }
        l.last_sent.insert(p, msgs);
    }

    fn call_respawn_at_point(pc: usize, bed_id: i32) -> bool {
        if !unsafe { is_valid_uobj(pc) }
            || !unsafe { prologue_ok(LINUX_SERVER_RESPAWN_AT_POINT, LINUX_SERVER_RESPAWN_PROLOGUE) }
        {
            return false;
        }
        let f: extern "C" fn(usize, i32, i32) = unsafe { std::mem::transmute(LINUX_SERVER_RESPAWN_AT_POINT) };
        f(pc, bed_id, -1);
        true
    }

    fn call_fast_travel_to_point(pc: usize, from_bed_id: i32, dest_bed_id: i32) -> bool {
        if !unsafe { is_valid_uobj(pc) }
            || !unsafe { prologue_ok(LINUX_SERVER_FAST_TRAVEL_TO_POINT, LINUX_SERVER_FAST_TRAVEL_PROLOGUE) }
        {
            return false;
        }
        let f: extern "C" fn(usize, i32, i32) = unsafe { std::mem::transmute(LINUX_SERVER_FAST_TRAVEL_TO_POINT) };
        f(pc, from_bed_id, dest_bed_id);
        true
    }

    fn handle_bed_wake(dir: &Path, gm: usize, p: Player, bed_id: i32) {
        let (world, net_time) = resolve_world_and_net_time(gm);
        let all = read_world_beds(world, net_time);
        let entries: Vec<BedEntry> = all.iter().map(|(_, b)| b.clone()).collect();
        let team = players::tribe_id(p);
        let (survivor, dino) = p.resolve();
        let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
        let alive = survivor != 0 && !reflect::get_bool(survivor, "bIsDead").unwrap_or(false);
        let is_riding = alive && dino != 0;
        let player_pos = if alive {
            actor_root_location(if dino != 0 { dino } else { survivor }).map(|v| [v.x, v.y, v.z])
        } else {
            None
        };
        let policy = map_social::current_policy(dir);
        let is_admin = players::is_admin(p) == Some(true);
        let remote_wake = effective_bed_remote_wake(policy.bed_remote_wake, is_admin);
        let action = match plan_bed_wake(
            &entries,
            bed_id,
            team,
            net_time,
            alive,
            is_riding,
            player_pos,
            remote_wake,
        ) {
            Ok(a) => a,
            Err(why) => {
                players::send(p, &format!("bedwake_res err|{bed_id}|{}", why.wire_code()));
                return;
            }
        };
        match action {
            BedWakeAction::RespawnAtPoint { bed_id } => {
                if call_respawn_at_point(p.pc, bed_id) {
                    crate::vigil::on_teleport(p);
                    eprintln!("livemods: map_beds: respawn {} at bed {bed_id}", players::name(p));
                    players::send(p, &format!("bedwake_res ok|{bed_id}|respawn"));
                } else {
                    players::send(p, &format!("bedwake_res err|{bed_id}|rpc_unavailable"));
                }
            }
            BedWakeAction::VanillaFastTravel { from_bed_id, dest_bed_id } => {
                if call_fast_travel_to_point(p.pc, from_bed_id, dest_bed_id) {
                    crate::vigil::on_teleport(p);
                    eprintln!(
                        "livemods: map_beds: fast-travel {} from bed {from_bed_id} -> {dest_bed_id}",
                        players::name(p)
                    );
                    players::send(p, &format!("bedwake_res ok|{dest_bed_id}|fast_travel"));
                } else {
                    players::send(p, &format!("bedwake_res err|{dest_bed_id}|rpc_unavailable"));
                }
            }
            BedWakeAction::RemoteTeleport { bed_id, dest, yaw, cooldown_time } => {
                if !unsafe { is_valid_uobj(survivor) } {
                    players::send(p, &format!("bedwake_res err|{bed_id}|no_survivor"));
                    return;
                }
                let f: extern "C" fn(usize, *const FVector, *const FRotator, bool, bool) -> bool =
                    unsafe { std::mem::transmute(TELEPORT_TO) };
                let loc = FVector { x: dest[0], y: dest[1], z: dest[2] };
                let rot = FRotator { pitch: 0.0, yaw, roll: 0.0 };
                if f(survivor, &loc, &rot, false, true) {
                    crate::vigil::on_teleport(p);
                    if cooldown_time > 0.0
                        && let Some(&(bed_ptr, _)) = all.iter().find(|(_, b)| b.bed_id == bed_id)
                        && unsafe { is_valid_uobj(bed_ptr) }
                    {
                        let _ = reflect::set::<f64>(bed_ptr, "NextAllowedUseTime", net_time + f64::from(cooldown_time));
                    }
                    eprintln!("livemods: map_beds: remote-wake {} -> bed {bed_id}", players::name(p));
                    players::send(p, &format!("bedwake_res ok|{bed_id}|teleport"));
                } else {
                    players::send(p, &format!("bedwake_res err|{bed_id}|teleport_failed"));
                }
            }
        }
    }

    /// Handles `arkmods beds_req` / `beds` and `arkmods bedwake <bed_id>`.
    pub fn client_command(dir: &Path, gm: usize, p: Player, text: &str) {
        let Some(cmd) = parse_bed_command(text) else {
            eprintln!("livemods: map_beds: ignored malformed command: {text}");
            return;
        };
        match cmd {
            BedCmd::ListReq => sync_player(gm, p),
            BedCmd::Wake { bed_id } => handle_bed_wake(dir, gm, p, bed_id),
        }
    }

    /// Immediately pushes the player's owned beds on `hello` or `beds_req`.
    pub fn sync_player(gm: usize, p: Player) {
        let (world, net_time) = resolve_world_and_net_time(gm);
        let all = read_world_beds(world, net_time);
        LIVE.with(|cell| {
            send_beds_if_changed(&mut cell.borrow_mut(), p, &all, true);
        });
    }

    /// Periodic 2 s O(1) bed list diff broadcast; zero overhead when no capable clients are online.
    pub fn tick(_dir: &Path, gm: usize, capable: &HashSet<Player>, _ch: &Changed) {
        if capable.is_empty() {
            LIVE.with(|cell| {
                let mut l = cell.borrow_mut();
                if !l.last_sent.is_empty() {
                    l.last_sent.clear();
                }
            });
            return;
        }
        let now = Instant::now();
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            l.last_sent.retain(|p, _| capable.contains(p));
            if l.last_poll.is_some_and(|t| now.duration_since(t) < DIFF_INTERVAL) {
                return;
            }
            l.last_poll = Some(now);
            let (world, net_time) = resolve_world_and_net_time(gm);
            let all = read_world_beds(world, net_time);
            for &p in capable {
                send_beds_if_changed(&mut l, p, &all, false);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bed(id: i32, team: i32, pos: [f32; 3], next_use: f64, is_bag: bool, name: &str) -> BedEntry {
        BedEntry {
            bed_id: id,
            team,
            name: name.into(),
            pos,
            yaw: 0.0,
            spawn_offset: [0.0, 0.0, 80.0],
            next_allowed_use_time: next_use,
            use_cooldown_time: 300.0,
            is_bag,
            cooldown_s: 0,
        }
    }

    #[test]
    fn parses_bed_commands_and_rejects_bad_ids() {
        assert_eq!(parse_bed_command("arkmods beds_req"), Some(BedCmd::ListReq));
        assert_eq!(parse_bed_command("arkmods beds"), Some(BedCmd::ListReq));
        assert_eq!(parse_bed_command("arkmods bedwake 42"), Some(BedCmd::Wake { bed_id: 42 }));
        assert_eq!(parse_bed_command("arkmods bed_travel 99"), Some(BedCmd::Wake { bed_id: 99 }));
        assert_eq!(parse_bed_command("arkmods bed_respawn 7"), Some(BedCmd::Wake { bed_id: 7 }));
        assert!(parse_bed_command("arkmods bedwake 0").is_none());
        assert!(parse_bed_command("arkmods bedwake -5").is_none());
        assert!(parse_bed_command("arkmods bedwake 42 extra").is_none());
        assert!(parse_bed_command("arkmods bedwake abc").is_none());
    }

    #[test]
    fn validates_bed_ownership_and_cooldowns() {
        assert!(bed_belongs_to(100_001, 100_001));
        assert!(!bed_belongs_to(100_001, 200_002));
        assert!(!bed_belongs_to(0, 0));
        assert!(!bed_belongs_to(49_999, 49_999));

        assert_eq!(bed_cooldown_remaining(100.0, 150.0), 0.0);
        assert_eq!(bed_cooldown_remaining(150.0, 150.0), 0.0);
        assert!((bed_cooldown_remaining(195.5, 150.0) - 45.5).abs() < 1e-6);
        assert_eq!(bed_cooldown_remaining(f64::NAN, 150.0), 0.0);
    }

    #[test]
    fn bed_wake_handles_dead_respawn_vanilla_fast_travel_and_remote_teleport_safely() {
        let beds = vec![
            bed(10, 100_001, [0.0, 0.0, 100.0], 0.0, false, "Main Base"),
            bed(20, 100_001, [50_000.0, 10_000.0, 200.0], 50.0, false, "Volcano FOB"),
            bed(30, 100_001, [60_000.0, 0.0, 200.0], 180.0, true, "Boss Bag"),
            bed(40, 200_002, [100.0, 0.0, 100.0], 0.0, false, "Enemy Bed"),
        ];
        let net_time = 100.0;

        // Non-owned bed rejected even if dead.
        assert_eq!(
            plan_bed_wake(&beds, 40, 100_001, net_time, false, false, None, BedRemoteWake::Off),
            Err(BedWakeError::NotOwned)
        );
        // Unknown bed rejected.
        assert_eq!(
            plan_bed_wake(&beds, 999, 100_001, net_time, false, false, None, BedRemoteWake::Off),
            Err(BedWakeError::NotFound)
        );
        // Cooldown bed rejected with exact seconds remaining.
        assert_eq!(
            plan_bed_wake(&beds, 30, 100_001, net_time, false, false, None, BedRemoteWake::Off),
            Err(BedWakeError::OnCooldown(80))
        );

        // Dead player respawns at owned off-cooldown bed from anywhere.
        assert_eq!(
            plan_bed_wake(&beds, 20, 100_001, net_time, false, false, None, BedRemoteWake::Off),
            Ok(BedWakeAction::RespawnAtPoint { bed_id: 20 })
        );

        // Alive player in vanilla mode within 20 m of bed 10 -> fast-travel from 10 to 20.
        assert_eq!(
            plan_bed_wake(&beds, 20, 100_001, net_time, true, false, Some([800.0, 0.0, 100.0]), BedRemoteWake::Off),
            Ok(BedWakeAction::VanillaFastTravel { from_bed_id: 10, dest_bed_id: 20 })
        );
        // Alive player in vanilla mode > 20 m from any owned bed -> rejected.
        assert_eq!(
            plan_bed_wake(&beds, 20, 100_001, net_time, true, false, Some([5000.0, 0.0, 100.0]), BedRemoteWake::Off),
            Err(BedWakeError::TooFarFromSourceBed)
        );

        // Alive player with remote_wake enabled while riding -> must dismount first!
        assert_eq!(
            plan_bed_wake(&beds, 20, 100_001, net_time, true, true, Some([5000.0, 0.0, 100.0]), BedRemoteWake::Teleport),
            Err(BedWakeError::MustDismount)
        );
        // Alive player on foot with remote_wake enabled -> safe teleport to bed + PlayerSpawnLocOffset.
        assert_eq!(
            plan_bed_wake(&beds, 20, 100_001, net_time, true, false, Some([5000.0, 0.0, 100.0]), BedRemoteWake::Teleport),
            Ok(BedWakeAction::RemoteTeleport {
                bed_id: 20,
                dest: [50_000.0, 10_000.0, 280.0],
                yaw: 0.0,
                cooldown_time: 300.0,
            })
        );
    }

    #[test]
    fn encodes_and_chunks_beds_cleanly() {
        assert_eq!(encode_beds_chunks(&[], crate::map_social::MAX_WIRE_LEN), vec!["mapbeds 1/1 "]);

        let mut b = bed(12, 100_001, [1234.4, -5678.6, 200.0], 0.0, true, "Metal|\"Bag");
        b.cooldown_s = 45;
        assert_eq!(encode_bed_entry(&b), "12|1234|-5679|200|45|1|MetalBag");

        let many: Vec<BedEntry> = (1..=18)
            .map(|i| bed(i, 100_001, [i as f32 * 500.0, -100.0, 50.0], 0.0, false, &format!("Outpost Bed #{i}")))
            .collect();
        let chunks = encode_beds_chunks(&many, 240);
        assert!(chunks.len() >= 3);
        for (idx, c) in chunks.iter().enumerate() {
            assert!(c.len() <= 240, "chunk {idx} exceeded budget: {}", c.len());
            assert!(c.starts_with(&format!("mapbeds {}/{} ", idx + 1, chunks.len())));
        }
        assert_eq!(effective_bed_remote_wake(BedRemoteWake::Off, false), BedRemoteWake::Off);
        assert_eq!(effective_bed_remote_wake(BedRemoteWake::Off, true), BedRemoteWake::Teleport);
        assert_eq!(effective_bed_remote_wake(BedRemoteWake::Teleport, false), BedRemoteWake::Teleport);
    }
}
