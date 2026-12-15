//! UE 4.5 world clock (`UWorld::TimeSeconds`, `RealTimeSeconds`, `GFrameCounter`, `TimeDilation`,
//! pause state, and stock 30 Hz / high-tick 120 Hz step helpers).

/// Stock ASE dedicated server tick rate (30 Hz).
pub const STOCK_TICK_HZ: f32 = 30.0;
/// High-frequency native server tick rate target (120 Hz).
pub const HIGH_TICK_HZ: f32 = 120.0;
/// Stock 30 Hz fixed delta in seconds.
pub const STOCK_DT: f32 = 1.0 / STOCK_TICK_HZ;
/// 120 Hz fixed delta in seconds.
pub const HIGH_DT: f32 = 1.0 / HIGH_TICK_HZ;

/// Deterministic world clock tracking both simulation time and wall-stepped frame count.
#[derive(Clone, Debug)]
pub struct WorldClock {
    /// Simulation time in seconds (`UWorld::TimeSeconds`), frozen while paused.
    world_time_seconds: f64,
    /// Exact `f32` bits loaded from `.ark` header `game_time`, preserved when the world has not ticked.
    loaded_game_time_bits: Option<u32>,
    /// Unpaused monotonic real simulation time (`UWorld::RealTimeSeconds`).
    real_time_seconds: f64,
    /// Last effective delta passed to the simulation tick.
    delta_seconds: f32,
    /// Global monotonic frame counter (`GFrameCounter`), incremented once per `World::tick`.
    frame_counter: u64,
    /// Global time dilation (`AWorldSettings::TimeDilation`), default 1.0.
    time_dilation: f32,
    /// When paused, `world_time_seconds` does not advance and non-pause-ticking actors/timers freeze.
    paused: bool,
}

impl Default for WorldClock {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldClock {
    pub fn new() -> Self {
        Self {
            world_time_seconds: 0.0,
            loaded_game_time_bits: None,
            real_time_seconds: 0.0,
            delta_seconds: 0.0,
            frame_counter: 0,
            time_dilation: 1.0,
            paused: false,
        }
    }

    /// Initializes the clock from a loaded `.ark` save's `game_time` header field.
    /// Until `advance` is called, `export_game_time_f32` returns the exact original `f32` bits.
    pub fn from_save_game_time(game_time: f32) -> Self {
        Self {
            world_time_seconds: f64::from(game_time),
            loaded_game_time_bits: Some(game_time.to_bits()),
            real_time_seconds: 0.0,
            delta_seconds: 0.0,
            frame_counter: 0,
            time_dilation: 1.0,
            paused: false,
        }
    }

    pub fn world_time_seconds(&self) -> f64 {
        self.world_time_seconds
    }

    pub fn real_time_seconds(&self) -> f64 {
        self.real_time_seconds
    }

    pub fn delta_seconds(&self) -> f32 {
        self.delta_seconds
    }

    pub fn frame_counter(&self) -> u64 {
        self.frame_counter
    }

    pub fn time_dilation(&self) -> f32 {
        self.time_dilation
    }

    pub fn set_time_dilation(&mut self, dilation: f32) {
        self.time_dilation = if dilation.is_finite() && dilation >= 0.0 { dilation } else { 1.0 };
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Value to write into `.ark` v9 `Save.game_time`.
    /// Preserves exact `f32` bit pattern when the clock has not been stepped since load.
    pub fn export_game_time_f32(&self) -> f32 {
        match self.loaded_game_time_bits {
            Some(bits) => f32::from_bits(bits),
            None => self.world_time_seconds as f32,
        }
    }

    /// Advances the clock by `raw_delta_seconds` and increments `frame_counter`.
    /// Returns the effective simulation delta (`0.0` when paused).
    pub fn advance(&mut self, raw_delta_seconds: f32) -> f32 {
        let clamped = if raw_delta_seconds.is_finite() && raw_delta_seconds > 0.0 {
            raw_delta_seconds
        } else {
            0.0
        };
        self.frame_counter += 1;
        self.real_time_seconds += f64::from(clamped);
        let sim_dt = if self.paused { 0.0 } else { clamped * self.time_dilation };
        self.delta_seconds = sim_dt;
        if sim_dt > 0.0 {
            self.world_time_seconds += f64::from(sim_dt);
            self.loaded_game_time_bits = None;
        }
        sim_dt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_preserves_loaded_bits_until_stepped_and_respects_pause() {
        let mut c = WorldClock::from_save_game_time(1234.5);
        assert_eq!(c.export_game_time_f32().to_bits(), 1234.5f32.to_bits());
        assert_eq!(c.frame_counter(), 0);

        c.set_paused(true);
        assert_eq!(c.advance(STOCK_DT), 0.0);
        assert_eq!(c.frame_counter(), 1);
        assert_eq!(c.export_game_time_f32().to_bits(), 1234.5f32.to_bits());

        c.set_paused(false);
        for _ in 0..30 {
            c.advance(STOCK_DT);
        }
        assert_eq!(c.frame_counter(), 31);
        assert!((c.world_time_seconds() - 1235.5).abs() < 1e-4);

        let mut fast = WorldClock::new();
        for _ in 0..120 {
            fast.advance(HIGH_DT);
        }
        assert!((fast.world_time_seconds() - 1.0).abs() < 1e-4);
        assert_eq!(fast.frame_counter(), 120);
    }
}
