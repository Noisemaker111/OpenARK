//! Layer 2 (`docs/EXACT_PARITY_ARCHITECTURE.md`): universal runtime conservation & liveness traps for
//! the ASE client, emitted as `kind:"invariant"` events on the `ark-render-diag.jsonl` telemetry bus
//! that `tools/parity-oracle.ts` (`parseLayer2Traps`) reads after every `tools/grind.ts --ab` arm.
//!
//! Every trap is gated by a precondition so stock play fires 0 false positives:
//! - `ASSET_FALLBACK_BOUND`: fallback texture/material, missing glyph or failed indexed read, only
//!   in-world after `WORLD_MIN_FRAMES` (menus and map loads legitimately bind defaults).
//! - `VISIBLE_SIM_FROZEN`: a visible sim (foliage wind, water, particles) ticked 0 times while world
//!   motion was active for `VISIBLE_SIM_MIN_FRAMES`.
//! - `STREAM_THRASH_OSCILLATION`: one chunk/mip refetched > 2x inside 10 s while the camera moved < 50 m.
//! - `VIS_ORACLE_WAKE_MISS`: an actor going `Unseen -> Visible` rendered before its bones/transform refreshed.
//! - `WORLD_CLOCK_OR_SAVE_DRIFT`: unpaused clock rate outside `1.000 ± 0.005` over >= 2 s, a failed
//!   save integrity check, or entity/species counts drifting across save -> reload.
//!
//! Producers publish into the process-global probes (`add_asset_fallbacks`, `publish_*`); each publish
//! re-evaluates at most once per `POLL_INTERVAL_MS`, and `lib.rs` flushes once more on deactivate so
//! every hot-swap A/B arm ends with its traps on disk.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// In-world frames before asset-fallback checks start (splash, menu and load screens excluded).
pub const WORLD_MIN_FRAMES: u64 = 100;
/// Active frames before a visible sim with 0 ticks counts as frozen.
pub const VISIBLE_SIM_MIN_FRAMES: u64 = 30;
/// Camera travel above which refetches are real streaming, not thrash (fast flight/teleport).
pub const STREAM_THRASH_MAX_CAMERA_TRAVEL_M: f32 = 50.0;
/// Longest window `STREAM_THRASH_OSCILLATION` considers (> 2 refetches inside ~10 s).
pub const STREAM_THRASH_WINDOW_SECS: f32 = 10.5;
/// Refetches of one chunk inside the window that count as oscillation.
pub const STREAM_THRASH_MIN_REFETCHES: u64 = 3;
/// World clock conservation tolerance (`1.000 ± 0.005`).
pub const WORLD_CLOCK_RATE_TOLERANCE: f64 = 0.005;
/// Shortest unpaused window a clock-rate sample is trusted over.
pub const WORLD_CLOCK_MIN_WINDOW_SECS: f64 = 2.0;
/// Minimum spacing between automatic re-evaluations triggered by producers.
pub const POLL_INTERVAL_MS: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InvariantCode {
    AssetFallbackBound,
    VisibleSimFrozen,
    StreamThrashOscillation,
    VisOracleWakeMiss,
    WorldClockOrSaveDrift,
}

impl InvariantCode {
    pub const ALL: [InvariantCode; 5] = [
        Self::AssetFallbackBound,
        Self::VisibleSimFrozen,
        Self::StreamThrashOscillation,
        Self::VisOracleWakeMiss,
        Self::WorldClockOrSaveDrift,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AssetFallbackBound => "ASSET_FALLBACK_BOUND",
            Self::VisibleSimFrozen => "VISIBLE_SIM_FROZEN",
            Self::StreamThrashOscillation => "STREAM_THRASH_OSCILLATION",
            Self::VisOracleWakeMiss => "VIS_ORACLE_WAKE_MISS",
            Self::WorldClockOrSaveDrift => "WORLD_CLOCK_OR_SAVE_DRIFT",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AssetFallbackProbe {
    pub in_world: bool,
    pub world_frames: u64,
    pub fallback_textures_bound: u64,
    pub fallback_materials_bound: u64,
    pub missing_font_glyphs: u64,
    pub failed_indexed_reads: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VisibleSimProbe {
    pub world_motion_active: bool,
    pub observed_frames: u64,
    pub primary_visible_sims: u64,
    pub sims_with_zero_ticks: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StreamThrashProbe {
    pub active: bool,
    pub window_secs: f32,
    pub camera_travel_m: f32,
    pub max_chunk_refetches: u64,
    pub hot_chunk_offset: u64,
    pub hot_chunk_len: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VisOracleWakeProbe {
    pub wake_transitions: u64,
    pub rendered_before_bone_refresh: u64,
    pub rendered_before_transform_refresh: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WorldClockSaveProbe {
    pub active: bool,
    pub paused_or_loading: bool,
    pub sample_window_secs: f64,
    /// `delta_game_time / delta_wall_time` (expected `1.000 ± 0.005` while unpaused).
    pub clock_rate: f64,
    pub save_integrity_failed: bool,
    pub save_reload_entity_drift: i64,
    pub save_reload_species_drift: i64,
}

/// All universal Layer-2 probes for one evaluation.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UniversalConservationProbes {
    pub asset_fallback: AssetFallbackProbe,
    pub visible_sim: VisibleSimProbe,
    pub stream_thrash: StreamThrashProbe,
    pub vis_wake: VisOracleWakeProbe,
    pub clock_save: WorldClockSaveProbe,
}

impl UniversalConservationProbes {
    pub const EMPTY: Self = Self {
        asset_fallback: AssetFallbackProbe {
            in_world: false,
            world_frames: 0,
            fallback_textures_bound: 0,
            fallback_materials_bound: 0,
            missing_font_glyphs: 0,
            failed_indexed_reads: 0,
        },
        visible_sim: VisibleSimProbe {
            world_motion_active: false,
            observed_frames: 0,
            primary_visible_sims: 0,
            sims_with_zero_ticks: 0,
        },
        stream_thrash: StreamThrashProbe {
            active: false,
            window_secs: 0.0,
            camera_travel_m: 0.0,
            max_chunk_refetches: 0,
            hot_chunk_offset: 0,
            hot_chunk_len: 0,
        },
        vis_wake: VisOracleWakeProbe {
            wake_transitions: 0,
            rendered_before_bone_refresh: 0,
            rendered_before_transform_refresh: 0,
        },
        clock_save: WorldClockSaveProbe {
            active: false,
            paused_or_loading: false,
            sample_window_secs: 0.0,
            clock_rate: 1.0,
            save_integrity_failed: false,
            save_reload_entity_drift: 0,
            save_reload_species_drift: 0,
        },
    };
}

/// One violated invariant, before dedup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub code: InvariantCode,
    pub where_field: String,
    pub how: String,
    pub why: String,
    pub repro: String,
}

const REPRO: &str = "bun tools/vps.ts test ark-render (invariants::tests) then bun tools/grind.ts --ab --bisect";

fn finding(code: InvariantCode, how: &str, why: String) -> Finding {
    Finding {
        code,
        where_field: format!("ark-render :: {}", code.as_str()),
        how: how.to_string(),
        why,
        repro: REPRO.to_string(),
    }
}

/// Pure evaluator: every currently violated invariant. Each trap checks its precondition first.
pub fn evaluate_invariants(p: &UniversalConservationProbes) -> Vec<Finding> {
    let mut out = Vec::new();

    let af = p.asset_fallback;
    let fallbacks = af.fallback_textures_bound + af.fallback_materials_bound + af.missing_font_glyphs + af.failed_indexed_reads;
    if af.in_world && af.world_frames >= WORLD_MIN_FRAMES && fallbacks > 0 {
        out.push(finding(
            InvariantCode::AssetFallbackBound,
            "check the thin-install asset closure (ark_symbols/ark-stream manifest) and loadfix/stream_file reads",
            format!(
                "bound fallback/missing assets in-world after {} frames (textures={}, materials={}, font_glyphs={}, failed_reads={})",
                af.world_frames, af.fallback_textures_bound, af.fallback_materials_bound, af.missing_font_glyphs, af.failed_indexed_reads
            ),
        ));
    }

    let vs = p.visible_sim;
    if vs.world_motion_active
        && vs.primary_visible_sims > 0
        && vs.observed_frames >= VISIBLE_SIM_MIN_FRAMES
        && vs.sims_with_zero_ticks > 0
    {
        out.push(finding(
            InvariantCode::VisibleSimFrozen,
            "bisect vis_oracle domains (ARK_OPT_DISABLE=vis_oracle.*) and check the CanSee gate keeps visible sims ticking",
            format!(
                "{} of {} visible sims ticked 0 times across {} frames with world motion active",
                vs.sims_with_zero_ticks, vs.primary_visible_sims, vs.observed_frames
            ),
        ));
    }

    let st = p.stream_thrash;
    if st.active
        && st.window_secs > 0.0
        && st.window_secs <= STREAM_THRASH_WINDOW_SECS
        && st.camera_travel_m < STREAM_THRASH_MAX_CAMERA_TRAVEL_M
        && st.max_chunk_refetches >= STREAM_THRASH_MIN_REFETCHES
    {
        out.push(finding(
            InvariantCode::StreamThrashOscillation,
            "inspect the ark-stream L1/L2 ring eviction and the vis_oracle.data mip gate for evict/refetch ping-pong",
            format!(
                "chunk at 0x{:X} ({} B) refetched {}x within {:.1}s while the camera moved {:.1}m",
                st.hot_chunk_offset, st.hot_chunk_len, st.max_chunk_refetches, st.window_secs, st.camera_travel_m
            ),
        ));
    }

    let vw = p.vis_wake;
    if vw.wake_transitions > 0 && (vw.rendered_before_bone_refresh > 0 || vw.rendered_before_transform_refresh > 0) {
        out.push(finding(
            InvariantCode::VisOracleWakeMiss,
            "verify vis_oracle WakeTracker 0-frame wake ordering (bones/transform refresh before first visible draw)",
            format!(
                "Unseen->Visible actors drew stale state across {} wakes (bone_miss={}, transform_miss={})",
                vw.wake_transitions, vw.rendered_before_bone_refresh, vw.rendered_before_transform_refresh
            ),
        ));
    }

    let cs = p.clock_save;
    if cs.active && !cs.paused_or_loading {
        let clock_bad = cs.sample_window_secs >= WORLD_CLOCK_MIN_WINDOW_SECS
            && cs.clock_rate.is_finite()
            && (cs.clock_rate - 1.0).abs() > WORLD_CLOCK_RATE_TOLERANCE;
        let save_bad = cs.save_integrity_failed || cs.save_reload_entity_drift != 0 || cs.save_reload_species_drift != 0;
        if clock_bad || save_bad {
            out.push(finding(
                InvariantCode::WorldClockOrSaveDrift,
                "bisect tick/GC opts (ARK_OPT_DISABLE=cpufix*,boot.tickfix) and diff the save before/after reload",
                format!(
                    "clock or save conservation broken (clock_rate={:.4} over {:.1}s, save_fail={}, entity_drift={}, species_drift={})",
                    cs.clock_rate,
                    cs.sample_window_secs,
                    cs.save_integrity_failed,
                    cs.save_reload_entity_drift,
                    cs.save_reload_species_drift
                ),
            ));
        }
    }

    out
}

/// 64-bit FNV-1a over `code \0 where \0 why`, 16 lowercase hex chars.
pub fn compute_fingerprint(code: InvariantCode, where_field: &str, why: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [code.as_str().as_bytes(), b"\0", where_field.as_bytes(), b"\0", why.as_bytes()] {
        for &b in part {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
    format!("{h:016x}")
}

/// A deduplicated trap record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantIssue {
    pub id: String,
    pub fingerprint: String,
    pub code: InvariantCode,
    pub where_field: String,
    pub how: String,
    pub why: String,
    pub repro: String,
    pub count: u64,
    pub first_ms: u64,
    pub last_ms: u64,
}

impl InvariantIssue {
    /// JSON object fields (no braces) appended to a `diag::event("invariant", ..)` line.
    pub fn json_fields(&self) -> String {
        let e = ark_loader_abi::shared::json_escape;
        format!(
            "\"id\":\"{}\",\"fingerprint\":\"{}\",\"code\":\"{}\",\"where\":\"{}\",\"how\":\"{}\",\"why\":\"{}\",\"repro\":\"{}\",\"status\":\"open\",\"count\":{},\"first_ms\":{},\"last_ms\":{}",
            e(&self.id),
            e(&self.fingerprint),
            self.code.as_str(),
            e(&self.where_field),
            e(&self.how),
            e(&self.why),
            e(&self.repro),
            self.count,
            self.first_ms,
            self.last_ms,
        )
    }
}

/// Stateful dedup: identical findings bump `count` instead of re-emitting.
#[derive(Debug, Default)]
pub struct InvariantTrap {
    seen: HashMap<String, InvariantIssue>,
    seq: u64,
}

impl InvariantTrap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluate `probes`, emit each new issue through `sink`, and return the new issues.
    pub fn check(
        &mut self,
        probes: &UniversalConservationProbes,
        now_ms: u64,
        mut sink: impl FnMut(&InvariantIssue),
    ) -> Vec<InvariantIssue> {
        let mut fresh = Vec::new();
        for f in evaluate_invariants(probes) {
            let fp = compute_fingerprint(f.code, &f.where_field, &f.why);
            if let Some(existing) = self.seen.get_mut(&fp) {
                existing.count += 1;
                existing.last_ms = now_ms;
                continue;
            }
            self.seq += 1;
            let issue = InvariantIssue {
                id: format!("RT-{:03}", self.seq),
                fingerprint: fp.clone(),
                code: f.code,
                where_field: f.where_field,
                how: f.how,
                why: f.why,
                repro: f.repro,
                count: 1,
                first_ms: now_ms,
                last_ms: now_ms,
            };
            sink(&issue);
            self.seen.insert(fp, issue.clone());
            fresh.push(issue);
        }
        fresh
    }

    pub fn recorded_count(&self) -> usize {
        self.seen.len()
    }

    pub fn reset(&mut self) {
        self.seen.clear();
        self.seq = 0;
    }
}

// ---------------------------------------------------------------------------
// Process-global probes + trap (one payload generation)
// ---------------------------------------------------------------------------

struct LiveState {
    probes: UniversalConservationProbes,
    trap: Option<InvariantTrap>,
}

static LIVE: Mutex<LiveState> = Mutex::new(LiveState { probes: UniversalConservationProbes::EMPTY, trap: None });
static LAST_POLL_MS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

fn with_probes(f: impl FnOnce(&mut UniversalConservationProbes)) {
    if let Ok(mut g) = LIVE.lock() {
        f(&mut g.probes);
    }
    maybe_poll();
}

/// Count fallback/missing assets bound in-world (`in_world`/`world_frames` come from the caller's frame).
pub fn add_asset_fallbacks(in_world: bool, world_frames: u64, textures: u64, materials: u64, glyphs: u64, failed_reads: u64) {
    with_probes(|p| {
        let a = &mut p.asset_fallback;
        a.in_world = in_world;
        a.world_frames = world_frames;
        a.fallback_textures_bound += textures;
        a.fallback_materials_bound += materials;
        a.missing_font_glyphs += glyphs;
        a.failed_indexed_reads += failed_reads;
    });
}

pub fn publish_visible_sim(v: VisibleSimProbe) {
    with_probes(|p| p.visible_sim = v);
}

pub fn publish_stream_thrash(v: StreamThrashProbe) {
    with_probes(|p| p.stream_thrash = v);
}

pub fn publish_vis_wake(v: VisOracleWakeProbe) {
    with_probes(|p| p.vis_wake = v);
}

pub fn publish_clock_save(v: WorldClockSaveProbe) {
    with_probes(|p| p.clock_save = v);
}

/// Current global probe values.
pub fn snapshot() -> UniversalConservationProbes {
    LIVE.lock().map(|g| g.probes).unwrap_or_default()
}

/// Evaluate the global probes now and emit new traps onto the diag bus. Returns new trap count.
pub fn poll() -> usize {
    let now = crate::diag::elapsed_ms();
    LAST_POLL_MS.store(now, Ordering::Relaxed);
    let fresh = match LIVE.lock() {
        Ok(mut g) => {
            let probes = g.probes;
            g.trap.get_or_insert_with(InvariantTrap::new).check(&probes, now, |_| {})
        }
        Err(_) => return 0,
    };
    // Emit outside the lock: the diag writer does file I/O.
    for issue in &fresh {
        crate::diag::event("invariant", &issue.why, &issue.json_fields());
        crate::log(&format!("invariant {} {}: {}", issue.id, issue.code.as_str(), issue.why));
    }
    fresh.len()
}

fn maybe_poll() {
    let now = crate::diag::elapsed_ms();
    let last = LAST_POLL_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= POLL_INTERVAL_MS
        && LAST_POLL_MS.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        poll();
    }
}

/// Start of a payload generation: fresh probes and dedup state.
pub fn on_activate() {
    if let Ok(mut g) = LIVE.lock() {
        g.probes = UniversalConservationProbes::EMPTY;
        g.trap = Some(InvariantTrap::new());
    }
    LAST_POLL_MS.store(crate::diag::elapsed_ms(), Ordering::Relaxed);
}

/// End of a payload generation (hot-swap or A/B arm switch): flush pending traps, then reset.
pub fn on_deactivate() {
    poll();
    if let Ok(mut g) = LIVE.lock() {
        g.probes = UniversalConservationProbes::EMPTY;
        if let Some(t) = g.trap.as_mut() {
            t.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> UniversalConservationProbes {
        UniversalConservationProbes {
            asset_fallback: AssetFallbackProbe { in_world: true, world_frames: 600, ..Default::default() },
            visible_sim: VisibleSimProbe {
                world_motion_active: true,
                observed_frames: 300,
                primary_visible_sims: 48,
                sims_with_zero_ticks: 0,
            },
            stream_thrash: StreamThrashProbe {
                active: true,
                window_secs: 5.0,
                camera_travel_m: 12.0,
                max_chunk_refetches: 2,
                hot_chunk_offset: 0x10000,
                hot_chunk_len: 65536,
            },
            vis_wake: VisOracleWakeProbe { wake_transitions: 40, ..Default::default() },
            clock_save: WorldClockSaveProbe {
                active: true,
                paused_or_loading: false,
                sample_window_secs: 5.0,
                clock_rate: 1.004,
                ..Default::default()
            },
        }
    }

    fn codes(p: &UniversalConservationProbes) -> Vec<InvariantCode> {
        evaluate_invariants(p).into_iter().map(|f| f.code).collect()
    }

    #[test]
    fn healthy_and_stock_states_emit_zero_false_positives() {
        assert!(codes(&UniversalConservationProbes::EMPTY).is_empty(), "boot/menu (all probes idle)");
        assert!(codes(&UniversalConservationProbes::default()).is_empty());
        assert!(codes(&healthy()).is_empty(), "healthy patched play");

        // Stock situations that look alarming but are legitimate, one gate each.
        let mut p = healthy();
        p.asset_fallback = AssetFallbackProbe { in_world: false, world_frames: 0, fallback_textures_bound: 900, ..Default::default() };
        assert!(codes(&p).is_empty(), "map load binds default textures before streaming");
        p.asset_fallback = AssetFallbackProbe { in_world: true, world_frames: 99, fallback_materials_bound: 12, ..Default::default() };
        assert!(codes(&p).is_empty(), "first 99 in-world frames still settle shaders");

        let mut p = healthy();
        p.visible_sim.world_motion_active = false;
        p.visible_sim.sims_with_zero_ticks = 30;
        assert!(codes(&p).is_empty(), "still air: zero-tick sims are not frozen");
        p.visible_sim = VisibleSimProbe { world_motion_active: true, observed_frames: 29, primary_visible_sims: 4, sims_with_zero_ticks: 4 };
        assert!(codes(&p).is_empty(), "too few frames to judge");

        let mut p = healthy();
        p.stream_thrash.camera_travel_m = 250.0; // wyvern flight
        p.stream_thrash.max_chunk_refetches = 9;
        assert!(codes(&p).is_empty(), "fast flight refetches are real streaming");
        p.stream_thrash.camera_travel_m = 50.0;
        assert!(codes(&p).is_empty(), "50 m is the excluded boundary");
        p.stream_thrash = StreamThrashProbe { active: false, max_chunk_refetches: 9, window_secs: 5.0, ..Default::default() };
        assert!(codes(&p).is_empty(), "streaming off (full local install)");

        let mut p = healthy();
        p.clock_save.paused_or_loading = true;
        p.clock_save.clock_rate = 0.0;
        assert!(codes(&p).is_empty(), "paused/loading clock");
        p.clock_save = WorldClockSaveProbe { active: true, sample_window_secs: 1.9, clock_rate: 0.5, ..Default::default() };
        assert!(codes(&p).is_empty(), "window under 2 s is not a rate sample");
        p.clock_save = WorldClockSaveProbe { active: true, sample_window_secs: 5.0, clock_rate: 1.005, ..Default::default() };
        assert!(codes(&p).is_empty(), "exactly at tolerance");
        p.clock_save.clock_rate = f64::NAN;
        assert!(codes(&p).is_empty(), "NaN sample is ignored, not trapped");
    }

    #[test]
    fn each_injected_regression_trips_exactly_its_own_trap() {
        let cases: [(InvariantCode, fn(&mut UniversalConservationProbes)); 7] = [
            (InvariantCode::AssetFallbackBound, |p| p.asset_fallback.fallback_textures_bound = 1),
            (InvariantCode::AssetFallbackBound, |p| p.asset_fallback.failed_indexed_reads = 1),
            (InvariantCode::VisibleSimFrozen, |p| p.visible_sim.sims_with_zero_ticks = 1),
            (InvariantCode::StreamThrashOscillation, |p| p.stream_thrash.max_chunk_refetches = 3),
            (InvariantCode::VisOracleWakeMiss, |p| p.vis_wake.rendered_before_bone_refresh = 1),
            (InvariantCode::WorldClockOrSaveDrift, |p| p.clock_save.clock_rate = 1.0051),
            (InvariantCode::WorldClockOrSaveDrift, |p| p.clock_save.save_reload_species_drift = -1),
        ];
        for (want, inject) in cases {
            let mut p = healthy();
            inject(&mut p);
            assert_eq!(codes(&p), vec![want]);
        }

        let mut all = healthy();
        for (_, inject) in cases {
            inject(&mut all);
        }
        let got = codes(&all);
        for c in InvariantCode::ALL {
            assert!(got.contains(&c), "{} not trapped", c.as_str());
        }
        assert_eq!(got.len(), 5, "one finding per code: {got:?}");
    }

    #[test]
    fn trap_dedups_and_emits_parseable_diag_fields() {
        let mut p = healthy();
        p.vis_wake.rendered_before_transform_refresh = 2;
        p.stream_thrash.max_chunk_refetches = 5;

        let mut trap = InvariantTrap::new();
        let mut lines = Vec::new();
        let first = trap.check(&p, 1_000, |i| lines.push(format!("{{\"kind\":\"invariant\",{}}}", i.json_fields())));
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].id, "RT-001");
        assert!(trap.check(&p, 2_000, |_| panic!("duplicate emitted")).is_empty());
        assert_eq!(trap.recorded_count(), 2);

        for line in &lines {
            assert!(line.starts_with("{\"kind\":\"invariant\",\"id\":\"RT-00"));
            assert!(line.contains("\"code\":\"VIS_ORACLE_WAKE_MISS\"") || line.contains("\"code\":\"STREAM_THRASH_OSCILLATION\""));
            for key in ["\"where\":", "\"how\":", "\"why\":", "\"repro\":", "\"fingerprint\":", "\"count\":1"] {
                assert!(line.contains(key), "{key} missing in {line}");
            }
            assert_eq!(line.matches('{').count(), line.matches('}').count());
        }

        trap.reset();
        assert_eq!(trap.check(&p, 3_000, |_| {}).len(), 2, "reset re-arms every trap");
    }

    #[test]
    fn fingerprint_is_stable_16_hex_and_code_sensitive() {
        let a = compute_fingerprint(InvariantCode::VisibleSimFrozen, "w", "y");
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(a, compute_fingerprint(InvariantCode::VisibleSimFrozen, "w", "y"));
        assert_ne!(a, compute_fingerprint(InvariantCode::VisOracleWakeMiss, "w", "y"));
        assert_ne!(a, compute_fingerprint(InvariantCode::VisibleSimFrozen, "w", "z"));
    }
}
