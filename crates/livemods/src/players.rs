//! Talking to the connected players' game clients through RPCs the game already has.
//!
//! Server to client: `AShooterPlayerController::ClientRunLocalConsoleCommand("arkmods ...")`.
//! A client without the ark-render DLL runs it as an unknown console command, which shows
//! nothing; the DLL takes it. Client to server: `ServerGlobalCommand("arkmods ...")`,
//! which arkfix hands to `livemods_command` before the game sees it.
//! The server calls the client RPC by name through `UObject::CallFunctionByNameWithArguments`,
//! the engine's own exec path, so no RPC layout is built here.

const CALL_BY_NAME: usize = 0x1d33bc0;
const CALL_BY_NAME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];
const GWARN_PTR: usize = 0x59202c8;
use crate::reflect;

/// One connected player: their PlayerState (stable while they are on) and controller.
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
    reflect::offset(p.state, "PlayerName").map(|o| fstring((p.state + o) as *const u8)).unwrap_or_default()
}

/// Sends `arkmods <text>` to one player's client.
pub fn send(p: Player, text: &str) -> bool {
    call_exec(p, &format!("ClientRunLocalConsoleCommand \"arkmods {text}\" 0"))
}

/// Tells a client without our DLL to reconnect via UE4's built-in `ClientTravel` RPC.
pub fn client_travel(p: Player, url: &str) -> bool {
    call_exec(p, &format!("ClientTravel \"{url}\" 0 0"))
}

fn call_exec(p: Player, cmd: &str) -> bool {
    call_on(p.pc, cmd)
}

/// Runs `cmd` ("Function arg arg") as a call on `obj`; a client RPC goes to its owner.
pub fn call_on(obj: usize, cmd: &str) -> bool {
    if unsafe { std::slice::from_raw_parts(CALL_BY_NAME as *const u8, CALL_BY_NAME_PROLOGUE.len()) } != CALL_BY_NAME_PROLOGUE {
        return false;
    }
    let call: extern "C" fn(usize, *const u32, usize, usize, bool) -> bool = unsafe { std::mem::transmute(CALL_BY_NAME) };
    let wide: Vec<u32> = cmd.chars().map(|c| c as u32).chain([0]).collect();
    let gwarn = unsafe { *(GWARN_PTR as *const usize) };
    call(obj, wide.as_ptr(), gwarn, 0, true)
}

/// The text of an `FString` the game passed in (4-byte characters on Linux).
pub fn fstring(s: *const u8) -> String {
    if s.is_null() {
        return String::new();
    }
    let data = unsafe { *(s as *const *const u32) };
    let num = unsafe { *((s as usize + 8) as *const i32) };
    if data.is_null() || num <= 1 {
        return String::new();
    }
    (0..(num - 1) as usize).filter_map(|i| char::from_u32(unsafe { *data.add(i) })).collect()
}
