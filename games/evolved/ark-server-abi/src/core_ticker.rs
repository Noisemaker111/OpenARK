//! `FTicker::GetCoreTicker().Tick(dt)`: the per-frame tick of the engine's core ticker, which
//! runs the online subsystems (EOS platform tick, Steam async-task completions), HTTP and other
//! `FTickerObjectBase`s. `FEngineLoop::Tick` calls it once a frame after the world tick
//! (Linux `0x8200eb`..`0x8200ff`: `GetCoreTicker()`, then `FTicker::Tick(ticker, FApp::DeltaTime)`).
//!
//! A handover standby parks its game thread at the first `GameMode::Tick`, so nothing ticks the
//! core ticker: the online login never completes, `AGameSession::OnLoginComplete` never calls
//! `RegisterServer`, and Steam `LogOnAnonymous` waits for the swap (standby on testmap hspeed,
//! Dec 14 2026: `BLoggedOn=false`, Steam ID 0 after 20 s of pumping Steam callbacks alone).
//! Ticking the core ticker from the parked gate lets that finish before the swap. The world
//! does not tick.

/// `FTicker::GetCoreTicker()` (returns the static ticker at `0x5949628`).
pub const GET_CORE_TICKER: usize = 0x1bd_7970;
pub const GET_CORE_TICKER_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x8a, 0x05, 0xc6, 0x1c, 0xd7, 0x03, 0x84, 0xc0, 0x75, 0x41];
/// `FTicker::Tick(FTicker*, float DeltaTime)`.
pub const FTICKER_TICK: usize = 0x82_4c80;
pub const FTICKER_TICK_PROLOGUE: &[u8] =
    &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x38];

/// Ticks the core ticker once with `dt` seconds. Game thread only. `false` when the binary's
/// functions don't match (another server build), and nothing ran.
#[cfg(target_os = "linux")]
pub fn tick(dt: f32) -> bool {
    use crate::offsets::prologue_ok;
    if !unsafe { prologue_ok(GET_CORE_TICKER, GET_CORE_TICKER_PROLOGUE) && prologue_ok(FTICKER_TICK, FTICKER_TICK_PROLOGUE) } {
        return false;
    }
    let get: extern "C" fn() -> usize = unsafe { std::mem::transmute(GET_CORE_TICKER) };
    let tick: extern "C" fn(usize, f32) = unsafe { std::mem::transmute(FTICKER_TICK) };
    let ticker = get();
    if ticker == 0 {
        return false;
    }
    tick(ticker, dt);
    true
}
