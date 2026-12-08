//! Connected player discovery and client console/travel RPC wrappers via UObject::CallFunctionByNameWithArguments.
use ark_server_abi::reflect;
use ark_server_abi::ue::read_fstring;
use ark_server_abi::world::call_by_name;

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
