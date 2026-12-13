//! Player actions for the agent channel: movement, look, level-up, engrams, named actions,
//! and the player stats shown in `State`. Called on the game thread only.
use ark_contracts::agent::{AgentRequest, AgentResponse, PlayerStats};

/// Handles `Move`, `Look`, `LevelUp`, `Engrams`, `LearnEngram` and `Action`.
/// `pc` is the local `AShooterPlayerController*` (null when there is none).
pub fn handle(_pc: *mut core::ffi::c_void, req: &AgentRequest) -> AgentResponse {
    AgentResponse::err(format!("{req:?}: not built yet"))
}

/// Level, XP, points and per-stat current/max for the local player's character, if any.
pub fn player_stats(_pc: *mut core::ffi::c_void) -> Option<PlayerStats> {
    None
}
