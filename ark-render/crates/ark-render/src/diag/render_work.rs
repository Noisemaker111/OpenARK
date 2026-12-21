//! Opt-in (`ARK_BENCH_RENDER_WORK=1`) renderer submitted-work attribution.
//!
//! Root cause of the all-zero diagnostic draws: on normal D3D11 play the RHI
//! vtables are never swapped (`lib::rhi_hooks_requested`), so the `hooks::STATS`
//! counters behind `draws_pf` never move. This env opts into that existing,
//! PDB-validated swap; without it every interval below reports the counters as
//! unavailable (`null` plus a reason), never as measured zeros.
//!
//! Engine `gpu_ms` (`GGPUFrameTime`, the `stat unit` GPU number) is reported
//! only under `gpu_ms_engine_wait_inclusive`: it includes waits/presentation
//! pacing, not submitted GPU work. No in-stream GPU timestamp query is issued:
//! the generated wrappers carry no command-context pointer into `enter`/`leave`
//! and only the first draw argument, so inserting one safely would need new
//! unsafe RHI calls; `gpu_timestamp_available` says so explicitly.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::hooks::RenderWorkCumulative;

/// Frames between `render_work` intervals (~10 s at 60 fps, matching heartbeat cadence).
pub const EVERY_FRAMES: u64 = 600;

static ENABLED: OnceLock<bool> = OnceLock::new();

/// Strict opt-in: only the exact value `1` (trimmed) enables capture.
pub fn enabled_from_env(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

pub fn enabled() -> bool {
    *ENABLED.get_or_init(|| enabled_from_env(std::env::var("ARK_BENCH_RENDER_WORK").ok().as_deref()))
}

/// One measured frame interval `[frame_start, frame_end)` from cumulative deltas.
#[derive(Clone, Debug, PartialEq)]
pub struct IntervalSummary {
    pub frame_start: u64,
    pub frame_end: u64,
    pub frames: u64,
    pub interval_ms: f64,
    pub draws: u64,
    pub dispatches: u64,
    pub resolves: u64,
    pub render_query_polls: u64,
    pub mergeable: u64,
    pub repeat_candidates: u64,
    pub rhi_calls: u64,
    pub rhi_ns: u64,
    /// `(slot name, draws delta, ns delta)` for draw slots that fired, table order.
    pub draw_slots: Vec<(String, u64, u64)>,
}

impl IntervalSummary {
    fn per_frame(v: u64, frames: u64) -> f64 {
        if frames == 0 { 0.0 } else { v as f64 / frames as f64 }
    }
    pub fn draws_pf(&self) -> f64 {
        Self::per_frame(self.draws, self.frames)
    }
    pub fn mergeable_pf(&self) -> f64 {
        Self::per_frame(self.mergeable, self.frames)
    }
    pub fn repeat_candidates_pf(&self) -> f64 {
        Self::per_frame(self.repeat_candidates, self.frames)
    }
}

/// Why an interval carries no counters. Counters are `null` in JSON for every
/// unavailable outcome, so a missing hook can never read as zero submitted work.
#[derive(Clone, Debug, PartialEq)]
pub enum IntervalOutcome {
    /// First snapshot after enabling: establishes the baseline, measures nothing.
    Baseline {
        frame: u64,
    },
    Unavailable {
        reason: &'static str,
        frame_start: u64,
        frame_end: u64,
    },
    Available(Box<IntervalSummary>),
}

impl IntervalOutcome {
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            IntervalOutcome::Baseline { .. } => Some("interval_baseline"),
            IntervalOutcome::Unavailable { reason, .. } => Some(reason),
            IntervalOutcome::Available(_) => None,
        }
    }
    pub fn frame_start(&self) -> u64 {
        match self {
            IntervalOutcome::Baseline { frame } => *frame,
            IntervalOutcome::Unavailable { frame_start, .. } => *frame_start,
            IntervalOutcome::Available(s) => s.frame_start,
        }
    }
    pub fn frame_end(&self) -> u64 {
        match self {
            IntervalOutcome::Baseline { frame } => *frame,
            IntervalOutcome::Unavailable { frame_end, .. } => *frame_end,
            IntervalOutcome::Available(s) => s.frame_end,
        }
    }
}

/// Pure delta over one interval. Unavailable when the hooks were not installed
/// for the whole interval, no frame elapsed, or any counter went backwards
/// (new payload generation / reset) instead of clamping to a fake zero.
pub fn interval(prev: &RenderWorkCumulative, cur: &RenderWorkCumulative) -> IntervalOutcome {
    let unavailable = |reason| IntervalOutcome::Unavailable {
        reason,
        frame_start: prev.frames,
        frame_end: cur.frames,
    };
    if !cur.hooks_installed {
        return unavailable("rhi_hooks_not_installed");
    }
    if !prev.hooks_installed {
        return unavailable("rhi_hooks_not_installed_at_interval_start");
    }
    let decreased = cur.frames < prev.frames
        || cur.draws < prev.draws
        || cur.dispatches < prev.dispatches
        || cur.resolves < prev.resolves
        || cur.render_query_polls < prev.render_query_polls
        || cur.mergeable < prev.mergeable
        || cur.repeat_candidates < prev.repeat_candidates
        || cur.rhi_calls < prev.rhi_calls
        || cur.rhi_ns < prev.rhi_ns;
    if decreased {
        return unavailable("counter_reset");
    }
    let frames = cur.frames - prev.frames;
    if frames == 0 {
        return unavailable("no_frames_in_interval");
    }
    let prev_slots: HashMap<&str, (u64, u64)> = prev
        .draw_slots
        .iter()
        .map(|(n, c, ns)| (n.as_str(), (*c, *ns)))
        .collect();
    let draw_slots = cur
        .draw_slots
        .iter()
        .filter_map(|(name, calls, ns)| {
            let (pc, pns) = prev_slots.get(name.as_str()).copied().unwrap_or((0, 0));
            if calls < &pc || ns < &pns {
                return None;
            }
            let d = (calls - pc, ns - pns);
            (d.0 > 0 || d.1 > 0).then(|| (name.clone(), d.0, d.1))
        })
        .collect();
    IntervalOutcome::Available(Box::new(IntervalSummary {
        frame_start: prev.frames,
        frame_end: cur.frames,
        frames,
        interval_ms: cur.at_ns.saturating_sub(prev.at_ns) as f64 / 1e6,
        draws: cur.draws - prev.draws,
        dispatches: cur.dispatches - prev.dispatches,
        resolves: cur.resolves - prev.resolves,
        render_query_polls: cur.render_query_polls - prev.render_query_polls,
        mergeable: cur.mergeable - prev.mergeable,
        repeat_candidates: cur.repeat_candidates - prev.repeat_candidates,
        rhi_calls: cur.rhi_calls - prev.rhi_calls,
        rhi_ns: cur.rhi_ns - prev.rhi_ns,
        draw_slots,
    }))
}

/// Stateful baseline/delta tracker; the background diag thread owns the one instance.
#[derive(Default)]
pub struct IntervalTracker {
    prev: Option<RenderWorkCumulative>,
}

impl IntervalTracker {
    pub const fn new() -> Self {
        Self { prev: None }
    }

    pub fn advance(&mut self, cur: RenderWorkCumulative) -> IntervalOutcome {
        match self.prev.replace(cur.clone()) {
            None => IntervalOutcome::Baseline { frame: cur.frames },
            Some(prev) => interval(&prev, &cur),
        }
    }
}

/// Offline conservative reuse probe over a recorded draw sequence.
///
/// A draw is a repeat candidate only when it repeats the previous draw's slot
/// and nonzero first (buffer) argument with nothing but per-object-constant
/// updates in between. Candidates are not proof of avoidable work: the live
/// `enter` contract has no vertex/index counts, start offsets or instance
/// counts, so identical buffers at different ranges stay candidates here and
/// must be confirmed against a full signature before any reuse is attempted.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawSig {
    pub slot: u16,
    /// First draw argument (buffer pointer) as an integer; 0 = unavailable.
    pub first_arg: usize,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BetweenDraws {
    OnlyPerObjectConstants,
    OtherStateChanged,
}

#[cfg(test)]
pub fn repeat_candidates(draws: &[(DrawSig, BetweenDraws)]) -> u64 {
    let mut prev: Option<DrawSig> = None;
    let mut count = 0u64;
    for (sig, between) in draws {
        let candidate = is_repeat(
            prev.map(|d| (usize::from(d.slot), d.first_arg)),
            (usize::from(sig.slot), sig.first_arg),
            *between == BetweenDraws::OtherStateChanged,
        );
        if candidate {
            count += 1;
        }
        prev = if sig.first_arg != 0 { Some(*sig) } else { None };
    }
    count
}

#[inline]
pub fn is_repeat(previous: Option<(usize, usize)>, current: (usize, usize), state_changed: bool) -> bool {
    !state_changed && current.1 != 0 && previous == Some(current)
}

pub struct EventCtx<'a> {
    pub map: &'a str,
    pub mode: &'a str,
    pub loading: bool,
    pub in_body: bool,
    pub renderer: &'a str,
    /// Last frame's engine GPU ms (wait-inclusive), carried for context only.
    pub engine_gpu_ms: f64,
    pub hooks_installed: bool,
}

const GPU_NOTE: &str =
    "GGPUFrameTime stat-unit engine time (includes waits/presentation pacing; not submitted GPU work)";
const GPU_TS_REASON: &str = "no in-stream GPU timestamp query: generated RHI wrappers pass no command-context pointer and only the first draw argument into enter/leave, so inserting a query would need new unsafe RHI calls";
const REPEAT_DEF: &str = "same RHIDraw slot and same nonzero first buffer argument as the previous draw on the same thread, with no intervening RHI call other than per-object-constant updates; candidate only - counts/start/instances are not carried by enter";

/// Extra JSON fields (no braces, no leading comma) for one `render_work` event.
pub fn event_fields(outcome: &IntervalOutcome, ctx: &EventCtx<'_>) -> String {
    use crate::diag::json_escape;
    let common = format!(
        ",\"small_heap\":\"{}\",\"map\":\"{}\",\"mode\":\"{}\",\"loading\":{},\"in_body\":{},\"renderer\":\"{}\",\
         \"rhi_hooks_installed\":{},\"gpu_timestamp_available\":false,\"gpu_timestamp_reason\":\"{}\",\
         \"gpu_ms_engine_wait_inclusive\":{:.2},\"gpu_ms_source\":\"{}\",\"repeat_candidate_definition\":\"{}\"",
        crate::mallocfix::small::state(),
        json_escape(ctx.map),
        json_escape(ctx.mode),
        ctx.loading,
        ctx.in_body,
        json_escape(ctx.renderer),
        ctx.hooks_installed,
        json_escape(GPU_TS_REASON),
        ctx.engine_gpu_ms,
        json_escape(GPU_NOTE),
        json_escape(REPEAT_DEF),
    );
    let frames = format!(
        "\"frame_start\":{},\"frame_end\":{},\"interval_frames\":{}",
        outcome.frame_start(),
        outcome.frame_end(),
        outcome.frame_end().saturating_sub(outcome.frame_start()),
    );
    match outcome {
        IntervalOutcome::Available(s) => {
            let slots: Vec<String> = s
                .draw_slots
                .iter()
                .map(|(n, c, ns)| format!("[\"{}\",{c},{ns}]", json_escape(n)))
                .collect();
            format!(
                "\"render_work_available\":true,{frames},\"interval_ms\":{:.2},\
                 \"draws\":{},\"dispatches\":{},\"resolves\":{},\"render_query_polls\":{},\
                 \"mergeable\":{},\"repeat_same_buffer_candidates\":{},\"rhi_calls\":{},\"rhi_ns\":{},\
                 \"draws_pf\":{:.2},\"dispatches_pf\":{:.2},\"mergeable_pf\":{:.2},\"repeat_candidates_pf\":{:.2},\
                 \"draws_by_slot\":[{}]{common}",
                s.interval_ms,
                s.draws,
                s.dispatches,
                s.resolves,
                s.render_query_polls,
                s.mergeable,
                s.repeat_candidates,
                s.rhi_calls,
                s.rhi_ns,
                s.draws_pf(),
                s.dispatches as f64 / s.frames.max(1) as f64,
                s.mergeable_pf(),
                s.repeat_candidates_pf(),
                slots.join(","),
            )
        }
        IntervalOutcome::Unavailable { .. } | IntervalOutcome::Baseline { .. } => {
            let reason = outcome.reason().unwrap_or("unavailable");
            format!(
                "\"render_work_available\":false,\"unavailable_reason\":\"{reason}\",{frames},\
                 \"draws\":null,\"dispatches\":null,\"resolves\":null,\"render_query_polls\":null,\
                 \"mergeable\":null,\"repeat_same_buffer_candidates\":null,\"rhi_calls\":null,\"rhi_ns\":null,\
                 \"draws_pf\":null,\"mergeable_pf\":null,\"repeat_candidates_pf\":null{common}",
            )
        }
    }
}

pub fn summary_line(outcome: &IntervalOutcome) -> String {
    match outcome {
        IntervalOutcome::Available(s) => format!(
            "renderer work frames {}..{} ({} frames): {:.1} draws/f, {:.1} mergeable/f, {:.1} repeat-candidates/f, {} dispatches",
            s.frame_start,
            s.frame_end,
            s.frames,
            s.draws_pf(),
            s.mergeable_pf(),
            s.repeat_candidates_pf(),
            s.dispatches,
        ),
        other => format!(
            "renderer work frames {}..{}: unavailable ({})",
            other.frame_start(),
            other.frame_end(),
            other.reason().unwrap_or("unavailable"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cum(frames: u64, draws: u64) -> RenderWorkCumulative {
        RenderWorkCumulative {
            at_ns: frames * 16_000_000,
            frames,
            hooks_installed: true,
            draws,
            dispatches: draws / 10,
            resolves: 2,
            render_query_polls: 3,
            mergeable: draws / 4,
            repeat_candidates: draws / 20,
            rhi_calls: draws * 3,
            rhi_ns: draws * 1_000,
            draw_slots: vec![
                ("RHIDrawIndexedPrimitive".into(), draws * 3 / 4, draws * 700),
                ("RHIDrawPrimitive".into(), draws / 4, draws * 300),
            ],
        }
    }

    fn ctx(hooks_installed: bool) -> EventCtx<'static> {
        EventCtx {
            map: "TheIsland",
            mode: "joined",
            loading: false,
            in_body: true,
            renderer: "d3d11",
            engine_gpu_ms: 12.5,
            hooks_installed,
        }
    }

    #[test]
    fn env_gate_is_strictly_one() {
        assert!(enabled_from_env(Some("1")));
        assert!(enabled_from_env(Some(" 1 ")));
        for v in [None, Some(""), Some("0"), Some("true"), Some("yes"), Some("2")] {
            assert!(!enabled_from_env(v), "{v:?} must not enable");
        }
    }

    #[test]
    fn interval_deltas_and_per_frame_rates_over_matched_frames() {
        let prev = cum(1_000, 10_000);
        let mut cur = cum(1_600, 130_000);
        cur.resolves = 12;
        cur.render_query_polls = 9;
        let IntervalOutcome::Available(s) = interval(&prev, &cur) else {
            panic!("expected available interval");
        };
        assert_eq!((s.frame_start, s.frame_end, s.frames), (1_000, 1_600, 600));
        assert_eq!(s.draws, 120_000);
        assert_eq!(s.draws_pf(), 200.0);
        assert_eq!(s.mergeable, 30_000);
        assert_eq!(s.repeat_candidates, 6_000);
        assert_eq!(s.resolves, 10);
        assert_eq!(s.render_query_polls, 6);
        assert_eq!(s.draw_slots[0], ("RHIDrawIndexedPrimitive".into(), 90_000, 84_000_000));
        let j = event_fields(&IntervalOutcome::Available(s), &ctx(true));
        assert!(j.contains("\"render_work_available\":true"), "{j}");
        assert!(
            j.contains("\"frame_start\":1000,\"frame_end\":1600,\"interval_frames\":600"),
            "{j}"
        );
        assert!(j.contains("\"draws\":120000"), "{j}");
        assert!(j.contains("\"gpu_timestamp_available\":false"), "{j}");
        assert!(j.contains("\"gpu_ms_engine_wait_inclusive\":12.50"), "{j}");
        assert!(j.contains("not submitted GPU work"), "{j}");
    }

    #[test]
    fn no_data_control_uninstalled_hooks_is_null_not_zero() {
        // The 917-record failure mode: frames advance via engine tick while the
        // RHI tables were never swapped, so every counter is a structural zero.
        let mut prev = cum(10_000, 0);
        let mut cur = cum(10_600, 0);
        prev.hooks_installed = false;
        cur.hooks_installed = false;
        let out = interval(&prev, &cur);
        assert_eq!(out.reason(), Some("rhi_hooks_not_installed"));
        let j = event_fields(&out, &ctx(false));
        assert!(j.contains("\"render_work_available\":false"), "{j}");
        assert!(j.contains("\"unavailable_reason\":\"rhi_hooks_not_installed\""), "{j}");
        assert!(j.contains("\"draws\":null"), "{j}");
        assert!(!j.contains("\"draws\":0"), "{j}");
        assert!(j.contains("\"interval_frames\":600"), "{j}");
    }

    #[test]
    fn no_frames_and_counter_reset_are_unavailable_not_clamped() {
        let a = cum(500, 5_000);
        assert_eq!(interval(&a, &a).reason(), Some("no_frames_in_interval"));
        let reset = cum(600, 4_999);
        assert_eq!(interval(&a, &reset).reason(), Some("counter_reset"));
        let mut uninstalled_at_start = cum(600, 9_000);
        let start = RenderWorkCumulative {
            hooks_installed: false,
            ..cum(500, 5_000)
        };
        assert_eq!(
            interval(&start, &uninstalled_at_start).reason(),
            Some("rhi_hooks_not_installed_at_interval_start")
        );
        uninstalled_at_start.hooks_installed = true;
        assert_eq!(
            interval(&start, &uninstalled_at_start).reason(),
            Some("rhi_hooks_not_installed_at_interval_start")
        );
    }

    #[test]
    fn tracker_baseline_then_available() {
        let mut t = IntervalTracker::default();
        let first = t.advance(cum(600, 60_000));
        assert_eq!(first.reason(), Some("interval_baseline"));
        let j = event_fields(&first, &ctx(true));
        assert!(j.contains("\"draws\":null"), "baseline must not claim counters: {j}");
        let second = t.advance(cum(1_200, 180_000));
        assert!(matches!(second, IntervalOutcome::Available(_)));
    }

    #[test]
    fn repeat_probe_only_counts_conservative_repeats() {
        use BetweenDraws::{OnlyPerObjectConstants as C, OtherStateChanged as X};
        let a = DrawSig {
            slot: 7,
            first_arg: 0x1000,
        };
        let b = DrawSig {
            slot: 7,
            first_arg: 0x2000,
        };
        let c_slot = DrawSig {
            slot: 9,
            first_arg: 0x1000,
        };
        let unknown = DrawSig { slot: 7, first_arg: 0 };
        // Empty and single-draw sequences have no candidates (and, paired with an
        // interval above, no data rather than a measured zero rate).
        assert_eq!(repeat_candidates(&[]), 0);
        assert_eq!(repeat_candidates(&[(a, C)]), 0);
        // Identical buffer+slot with only per-object constants between: candidate.
        assert_eq!(repeat_candidates(&[(a, C), (a, C), (a, C)]), 2);
        // An intervening other-state call breaks the repeat.
        assert_eq!(repeat_candidates(&[(a, C), (a, X), (a, C)]), 1);
        // Different buffer, then a repeat of the new buffer.
        assert_eq!(repeat_candidates(&[(a, C), (b, C), (b, C)]), 1);
        // Same buffer on a different draw slot is not the same draw.
        assert_eq!(repeat_candidates(&[(a, C), (c_slot, C)]), 0);
        // Unavailable signature (first arg not carried) never counts.
        assert_eq!(repeat_candidates(&[(unknown, C), (unknown, C)]), 0);
        assert_eq!(repeat_candidates(&[(a, C), (unknown, C), (a, C)]), 0);
    }
}
