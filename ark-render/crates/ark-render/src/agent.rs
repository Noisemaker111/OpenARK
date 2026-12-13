//! In-game agent channel: serves `ark_contracts::agent` requests from OpenARK (CLI/MCP) on a
//! per-process named pipe and runs them on the game thread. Core (pipe, state, console,
//! settings, browser, join) lives here; player actions live in `play`.
// TEMP until Stage 24.1 wires the pipe dispatcher to `play`; remove with that commit.
#[allow(dead_code)]
pub mod play;
