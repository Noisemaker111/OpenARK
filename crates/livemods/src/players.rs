//! Connected player discovery, tribe/Steam64 identity lookup, and client console/travel RPC wrappers.
use ark_server_abi::offsets::WILD_TEAM_MAX;
use ark_server_abi::reflect;
use ark_server_abi::ue::read_fstring;
use ark_server_abi::world::call_by_name;

/// Verified Linux offset of `FUniqueNetIdSteamOrEOS::UniqueIdAsUint64` (`GetBytes` at 0x354c400).
const UNIQUE_NET_ID_UINT64_OFF: usize = 0x50;
/// Verified offset of `FTribeData::TribeID` inside `AShooterPlayerState::MyTribeData`.
const TRIBE_DATA_ID_OFF: usize = 0x1c;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Player {
    pub state: usize,
    pub pc: usize,
}

pub fn connected(game_mode: usize) -> Vec<Player> {
    let Some(gs) = reflect::get::<usize>(game_mode, "GameState").filter(|&g| g != 0) else { return vec![] };
    let Some(at) = reflect::offset(gs, "PlayerArray") else { return vec![] };
    let data = unsafe { *((gs + at) as *const *const usize) };
    let num = unsafe { *((gs + at + 8) as *const i32) };
    (0..num.max(0) as usize)
        .filter_map(|i| {
            let state = unsafe { *data.add(i) };
            let pc = reflect::get::<usize>(state, "Owner").unwrap_or(0);
            (pc != 0).then_some(Player { state, pc })
        })
        .collect()
}

pub fn name(p: Player) -> String {
    reflect::offset(p.state, "PlayerName")
        .map(|o| fstring((p.state + o) as *const u8))
        .unwrap_or_default()
}

/// Resolves the player's `TargetingTeam` (shared tribe ID when in a tribe, personal team ID >= 50000 solo).
pub fn tribe_id(p: Player) -> i32 {
    if let Some(t) = reflect::get::<i32>(p.state, "TargetingTeam").filter(|&t| t >= WILD_TEAM_MAX) {
        return t;
    }
    if let Some(pawn) = reflect::get::<usize>(p.pc, "Pawn").filter(|&a| a >= 0x10000)
        && let Some(t) = reflect::get::<i32>(pawn, "TargetingTeam").filter(|&t| t >= WILD_TEAM_MAX)
    {
        return t;
    }
    if let Some(t) = reflect::get::<i32>(p.pc, "TargetingTeam").filter(|&t| t >= WILD_TEAM_MAX) {
        return t;
    }
    if let Some(off) = reflect::offset(p.state, "MyTribeData") {
        let tid = unsafe { *((p.state + off + TRIBE_DATA_ID_OFF) as *const i32) };
        if tid >= WILD_TEAM_MAX {
            return tid;
        }
    }
    0
}

/// Resolves the player's 64-bit SteamID from `APlayerState::UniqueId` (`FUniqueNetIdSteamOrEOS`).
pub fn steam_id(p: Player) -> u64 {
    let Some(off) = reflect::offset(p.state, "UniqueId") else { return 0 };
    let net_id = unsafe { *((p.state + off) as *const usize) };
    if net_id < 0x10000 {
        return 0;
    }
    unsafe { *((net_id + UNIQUE_NET_ID_UINT64_OFF) as *const u64) }
}

pub fn send(p: Player, text: &str) -> bool {
    call_on(p.pc, &format!("ClientRunLocalConsoleCommand \"arkmods {text}\" 0"))
}

pub fn client_travel(p: Player, url: &str) -> bool {
    call_on(p.pc, &format!("ClientTravel \"{url}\" 0 0"))
}

pub fn call_on(obj: usize, cmd: &str) -> bool {
    call_by_name(obj, cmd)
}

pub fn fstring(s: *const u8) -> String {
    unsafe { read_fstring(s as usize) }
}
