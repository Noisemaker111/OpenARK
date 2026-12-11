//! Connected player discovery, tribe/Steam64/admin identity, survivor resolution, and client console/travel RPC wrappers.
use ark_server_abi::offsets::{FIELD_NAME, FMEMORY_FREE, FMEMORY_FREE_PROLOGUE, PROP_LINK_NEXT, PROP_OFFSET, SLOT_PROCESS_EVENT, STRUCT_PROPERTY_LINK, STRUCT_SUPER, WILD_TEAM_MAX, prologue_ok};
use ark_server_abi::reflect;
use ark_server_abi::ue::{FString, WeakPtr, is_valid_uobj, make_fstring, read_fstring, weak_get};
use ark_server_abi::world::{call_by_name, find_function};
use std::sync::OnceLock;

/// Verified Linux offset of `FUniqueNetIdSteamOrEOS::UniqueIdAsUint64` (`GetBytes` at 0x354c400).
const UNIQUE_NET_ID_UINT64_OFF: usize = 0x50;
/// Verified offset of `FTribeData::TribeID` inside `AShooterPlayerState::MyTribeData`.
const TRIBE_DATA_ID_OFF: usize = 0x1c;
/// Verified Linux offset of `AShooterPlayerController::LastControlledPlayerCharacter`
/// (`TWeakObjectPtr<AShooterCharacter>`, `ServerRequestFastTravelToPoint` at `0xf6d949`).
const LINUX_PC_LAST_CONTROLLED_CHAR_OFF: usize = 0x0a54;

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

/// Resolves the player's tribe name if set on `AShooterPlayerState::MyTribeData`.
pub fn tribe_name(p: Player) -> String {
    if let Some(s) = reflect::get_fstring(p.state, "TribeName").filter(|s| !s.is_empty()) {
        return s;
    }
    if let Some(off) = reflect::offset(p.state, "MyTribeData") {
        let s = unsafe { read_fstring(p.state + off) };
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

/// Steam64 individual account high-32 prefix (`k_EUniversePublic | k_EAccountTypeIndividual | instance 1`).
const STEAM64_HI: u64 = 0x0110_0001;

#[inline]
fn is_steam64(v: u64) -> bool {
    (v >> 32) == STEAM64_HI
}

#[inline]
fn is_valid_ptr(p: usize) -> bool {
    p >= 0x10000 && p < 0x0000_8000_0000_0000 && (p & 7) == 0
}

/// Calls Linux `FUniqueNetId::ToString()` (vtable slot 6 `+0x30`, verified in `UShooterCheatManager::ListPlayers`
/// `0xda3d8f..0xda3dd6`) and parses the resulting Steam64 decimal string.
unsafe fn funique_net_id_to_steam64(net_id: usize) -> u64 {
    if !is_valid_ptr(net_id) || !unsafe { prologue_ok(FMEMORY_FREE, FMEMORY_FREE_PROLOGUE) } {
        return 0;
    }
    let vt = unsafe { *(net_id as *const usize) };
    if !is_valid_ptr(vt) {
        return 0;
    }
    let to_string_fn = unsafe { *((vt + 0x30) as *const usize) };
    if to_string_fn < 0x0040_0000 || to_string_fn >= 0x0000_8000_0000_0000 {
        return 0;
    }
    let to_string: extern "C" fn(*mut FString, usize) = unsafe { std::mem::transmute(to_string_fn) };
    let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let mut out = FString { data: std::ptr::null(), num: 0, max: 0 };
    to_string(&mut out, net_id);
    let s = if !out.data.is_null() && out.num > 1 && out.num <= 64 {
        unsafe { read_fstring((&out as *const FString) as usize) }
    } else {
        String::new()
    };
    if !out.data.is_null() {
        free(out.data as usize);
    }
    s.trim().parse::<u64>().ok().filter(|&v| is_steam64(v)).unwrap_or(0)
}

/// Resolves the player's 64-bit SteamID from `APlayerState::UniqueId` (`FUniqueNetIdRepl`).
/// Calls `FUniqueNetId::ToString()` (vtable `+0x30`, exact `ListPlayers` path) with u64 layout fallback.
pub fn steam_id(p: Player) -> u64 {
    if let Some(off) = reflect::offset(p.state, "UniqueId") {
        let net_id = unsafe { *((p.state + off) as *const usize) };
        if is_valid_ptr(net_id) {
            let s = unsafe { funique_net_id_to_steam64(net_id) };
            if s != 0 {
                return s;
            }
            for field_off in [0x08usize, UNIQUE_NET_ID_UINT64_OFF] {
                let v = unsafe { *((net_id + field_off) as *const u64) };
                if is_steam64(v) {
                    return v;
                }
            }
        }
    }
    0
}

/// Resolves a player's Steam64 via `steam_id(p)`, falling back to `AShooterGameMode`'s `ListPlayers`
/// connected-player table (`gm + 0xC00`, count `+0xC08`, entry name `+0x50`, `FUniqueNetId*` `+0x30`,
/// verified in `UShooterCheatManager::ListPlayers` `0xda3d42..0xda3d9a`).
pub fn steam_id_with_gm(gm: usize, p: Player) -> u64 {
    let direct = steam_id(p);
    if direct != 0 {
        return direct;
    }
    if !unsafe { is_valid_uobj(gm) } {
        return 0;
    }
    let want_name = name(p);
    if want_name.is_empty() {
        return 0;
    }
    let count = unsafe { *((gm + 0x0c08) as *const i32) };
    let data = unsafe { *((gm + 0x0c00) as *const usize) };
    if count <= 0 || count > 256 || !is_valid_ptr(data) {
        return 0;
    }
    for i in 0..(count as usize) {
        let entry = unsafe { *((data + i * 8) as *const usize) };
        if !is_valid_ptr(entry) {
            continue;
        }
        let ename = unsafe { read_fstring(entry + 0x50) };
        if ename == want_name {
            let net_id = unsafe { *((entry + 0x30) as *const usize) };
            let sid = unsafe { funique_net_id_to_steam64(net_id) };
            if sid != 0 {
                return sid;
            }
        }
    }
    0
}

/// Resolves the player's ARK `LinkedPlayerID` / `PlayerDataID` (non-zero once character is created).
pub fn player_data_id(p: Player) -> i64 {
    if let Some(id) = reflect::get::<i64>(p.pc, "LinkedPlayerID").filter(|&v| v > 0) {
        return id;
    }
    let (survivor, _) = resolve_survivor(p.pc);
    if survivor != 0
        && let Some(id) = reflect::get::<u64>(survivor, "LinkedPlayerDataID").filter(|&v| v > 0)
    {
        return id as i64;
    }
    reflect::get::<i32>(p.state, "PlayerId").map(i64::from).unwrap_or(0)
}

/// Verified from Linux `AShooterPlayerController::CheckCheatsPassword_Implementation` (`0xf39017`):
/// `or byte ptr [rbx+85Ch], 1` (`ABasePlayerController::bCheatEnabled`, not a reflected UPROPERTY on Linux)
/// and `0xf3901e`: `or byte ptr [rbx+5D0h], 10h` (`APlayerController::bIsAdmin`).
const LINUX_PC_CHEAT_ENABLED_OFF: usize = 0x85c;
const LINUX_PC_CHEAT_ENABLED_MASK: u8 = 0x01;
const LINUX_PC_IS_ADMIN_BYTE_OFF: usize = 0x5d0;
const LINUX_PC_IS_ADMIN_MASK: u8 = 0x10;

/// Strict server-side admin check (`ABasePlayerController::bCheatEnabled`).
pub fn is_admin(p: Player) -> Option<bool> {
    if !unsafe { is_valid_uobj(p.pc) } {
        return None;
    }
    reflect::get_bool(p.pc, "bCheatEnabled").or_else(|| {
        Some((unsafe { *((p.pc + LINUX_PC_CHEAT_ENABLED_OFF) as *const u8) } & LINUX_PC_CHEAT_ENABLED_MASK) != 0)
    })
}

/// Parses Steam64 IDs from `AllowedCheaterSteamIDs.txt` (one ID per line, ignores blanks/comments).
pub fn parse_allowed_cheaters(raw: &str) -> Vec<u64> {
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            trimmed.parse::<u64>().ok().filter(|&id| id > 0)
        })
        .collect()
}

/// Live-grants official ARK admin (`bCheatEnabled` + `bIsAdmin` + `ClientNotifyAdmin`) to any
/// connected player whose Steam64 is listed in `AllowedCheaterSteamIDs.txt` — no relog or
/// `enablecheats` password required. Cached by file mtime so steady-state cost is a single `stat`.
pub fn sync_allowed_admins(gm: usize, on: &[Player]) {
    use std::cell::RefCell;
    use std::path::Path;
    use std::time::SystemTime;

    if on.is_empty() {
        return;
    }
    struct AdminCache {
        mtime: Option<SystemTime>,
        len: u64,
        ids: Vec<u64>,
    }
    thread_local! {
        static CACHE: RefCell<AdminCache> = const { RefCell::new(AdminCache { mtime: None, len: 0, ids: Vec::new() }) };
    }
    const CANDIDATES: &[&str] = &[
        "../../Saved/AllowedCheaterSteamIDs.txt",
        "/srv/ark/server/ShooterGame/Saved/AllowedCheaterSteamIDs.txt",
    ];
    let path = CANDIDATES.iter().map(Path::new).find(|p| p.exists());
    let Some(path) = path else {
        return;
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    let mtime = meta.modified().ok();
    let len = meta.len();

    let ids: Vec<u64> = CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.mtime != mtime || cache.len != len {
            cache.mtime = mtime;
            cache.len = len;
            cache.ids = std::fs::read_to_string(path)
                .map(|s| parse_allowed_cheaters(&s))
                .unwrap_or_default();
        }
        cache.ids.clone()
    });
    if ids.is_empty() {
        return;
    }
    for &p in on {
        let sid = steam_id_with_gm(gm, p);
        if sid == 0 || !ids.contains(&sid) {
            continue;
        }
        if !unsafe { is_valid_uobj(p.pc) } {
            continue;
        }
        let has_cheat = is_admin(p) == Some(true);
        let has_is_admin = reflect::get_bool(p.pc, "bIsAdmin").unwrap_or_else(|| {
            (unsafe { *((p.pc + LINUX_PC_IS_ADMIN_BYTE_OFF) as *const u8) } & LINUX_PC_IS_ADMIN_MASK) != 0
        });
        if has_cheat && has_is_admin {
            continue;
        }
        let ok_cheat = if reflect::set_bool(p.pc, "bCheatEnabled", true) {
            true
        } else {
            unsafe {
                let ptr = (p.pc + LINUX_PC_CHEAT_ENABLED_OFF) as *mut u8;
                *ptr |= LINUX_PC_CHEAT_ENABLED_MASK;
            }
            true
        };
        let ok_admin = if reflect::set_bool(p.pc, "bIsAdmin", true) {
            true
        } else {
            unsafe {
                let ptr = (p.pc + LINUX_PC_IS_ADMIN_BYTE_OFF) as *mut u8;
                *ptr |= LINUX_PC_IS_ADMIN_MASK;
            }
            true
        };
        let ok_rpc = call_on(p.pc, "ClientNotifyAdmin");
        eprintln!(
            "livemods: auto-granted live admin to {} ({sid}) [bCheatEnabled={ok_cheat}, bIsAdmin={ok_admin}, ClientNotifyAdmin={ok_rpc}]",
            name(p)
        );
    }
}

/// Resolves `(survivor_shooter_character, ridden_dino)` for a player controller without ever
/// returning a dino/mount as the survivor pointer.
pub fn resolve_survivor(pc: usize) -> (usize, usize) {
    if !unsafe { is_valid_uobj(pc) } {
        return (0, 0);
    }
    let pawn = reflect::get::<usize>(pc, "Pawn").unwrap_or(0);
    if unsafe { is_valid_uobj(pawn) } {
        if reflect::is_a(pawn, "ShooterCharacter") {
            let dino = reflect::get::<WeakPtr>(pawn, "RidingDino")
                .map_or(0, |w| weak_get(&w));
            let dino = if unsafe { is_valid_uobj(dino) } && reflect::is_a(dino, "PrimalDinoCharacter") {
                dino
            } else {
                0
            };
            return (pawn, dino);
        }
        if reflect::is_a(pawn, "PrimalDinoCharacter") {
            let rider = reflect::get::<WeakPtr>(pawn, "Rider")
                .map_or(0, |w| weak_get(&w));
            if unsafe { is_valid_uobj(rider) } && reflect::is_a(rider, "ShooterCharacter") && rider != pawn {
                return (rider, pawn);
            }
            let last = last_controlled_character(pc);
            if last != 0 && last != pawn {
                return (last, pawn);
            }
            return (0, pawn);
        }
    }
    let last = last_controlled_character(pc);
    if last != 0 {
        let dino = reflect::get::<WeakPtr>(last, "RidingDino")
            .map_or(0, |w| weak_get(&w));
        let dino = if unsafe { is_valid_uobj(dino) } && reflect::is_a(dino, "PrimalDinoCharacter") {
            dino
        } else {
            0
        };
        return (last, dino);
    }
    (0, 0)
}

/// Resolves `AShooterPlayerController::LastControlledPlayerCharacter` (reflected or Linux `+0x0a54`).
pub fn last_controlled_character(pc: usize) -> usize {
    if !unsafe { is_valid_uobj(pc) } {
        return 0;
    }
    let wp = reflect::get::<WeakPtr>(pc, "LastControlledPlayerCharacter").unwrap_or_else(|| unsafe {
        *((pc + LINUX_PC_LAST_CONTROLLED_CHAR_OFF) as *const WeakPtr)
    });
    let ch = weak_get(&wp);
    if unsafe { is_valid_uobj(ch) } && reflect::is_a(ch, "ShooterCharacter") {
        ch
    } else {
        0
    }
}

struct ClientCmdFunc {
    func: usize,
    str_off: usize,
    bool_off: usize,
}

fn find_client_cmd_func(pc: usize) -> Option<&'static ClientCmdFunc> {
    static CACHE: OnceLock<Option<ClientCmdFunc>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut cls = reflect::obj_class(pc);
            let mut func = 0usize;
            for _ in 0..32 {
                if cls < 0x10000 || func != 0 {
                    break;
                }
                func = find_function(cls, "ClientRunLocalConsoleCommand");
                cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
            }
            if func < 0x10000 {
                return None;
            }
            let mut str_off = None;
            let mut bool_off = None;
            let mut prop = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
            for _ in 0..16 {
                if prop < 0x10000 {
                    break;
                }
                let pcls = reflect::class_name(prop);
                let off = unsafe { *((prop + PROP_OFFSET) as *const i32) };
                if off >= 0 {
                    if pcls == "StrProperty" && str_off.is_none() {
                        str_off = Some(off as usize);
                    } else if pcls == "BoolProperty" && bool_off.is_none() {
                        bool_off = Some(off as usize);
                    }
                }
                let _ = unsafe { *((prop + FIELD_NAME) as *const i32) };
                prop = unsafe { *((prop + PROP_LINK_NEXT) as *const usize) };
            }
            let str_off = str_off?;
            let bool_off = bool_off.unwrap_or(str_off + std::mem::size_of::<FString>());
            if str_off + std::mem::size_of::<FString>() > 64 || bool_off >= 64 {
                return None;
            }
            Some(ClientCmdFunc { func, str_off, bool_off })
        })
        .as_ref()
}

fn send_via_process_event(pc: usize, full_cmd: &str) -> bool {
    if !unsafe { is_valid_uobj(pc) } {
        return false;
    }
    let Some(cf) = find_client_cmd_func(pc) else {
        return false;
    };
    let (_wide, fs) = make_fstring(full_cmd);
    let mut params = [0u64; 8];
    let base = params.as_mut_ptr() as usize;
    unsafe {
        std::ptr::write((base + cf.str_off) as *mut FString, fs);
        *((base + cf.bool_off) as *mut u8) = 0;
        let vt = *(pc as *const *const usize);
        if vt.is_null() {
            return false;
        }
        let process: extern "C" fn(usize, usize, usize) = std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT));
        process(pc, cf.func, base);
    }
    true
}

/// Sends an `arkmods <text>` message to a client via `ClientRunLocalConsoleCommand`.
/// Messages containing quotes or backslashes (such as JSON inspect payloads) bypass console
/// token parsing via direct `ProcessEvent` so JSON strings arrive verbatim without truncation.
pub fn send(p: Player, text: &str) -> bool {
    if text.contains('"') || text.contains('\\') {
        let full = format!("arkmods {text}");
        if send_via_process_event(p.pc, &full) {
            return true;
        }
        let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
        return call_on(p.pc, &format!("ClientRunLocalConsoleCommand \"arkmods {escaped}\" 0"));
    }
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
