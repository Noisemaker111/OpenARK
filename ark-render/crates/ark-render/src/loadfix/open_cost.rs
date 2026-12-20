//! Exact elapsed time inside the game's original Windows OpenRead calls. Only
//! the calling thread is counted: parallel worker stalls must not inflate GT time.
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

#[derive(Clone, Copy, Default)]
pub(crate) struct Snapshot {
    asset: u64,
    asset_us: u64,
    other: u64,
    other_us: u64,
    failed: u64,
    control: u64,
    control_us: u64,
    slow: u64,
    slow_us: u64,
}

thread_local! {
    static COUNTERS: Cell<Snapshot> = Cell::new(Snapshot::default());
    static RECENT: Cell<u16> = const { Cell::new(0) };
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SLOW: AtomicBool = AtomicBool::new(false);

pub(crate) fn start() {
    RECENT.set(0);
    SLOW.store(false, Relaxed);
    ACTIVE.store(true, Relaxed);
}

pub(crate) fn stop() {
    ACTIVE.store(false, Relaxed);
    SLOW.store(false, Relaxed);
    super::file_index::end_open_hints();
}

pub(super) fn in_load() -> bool {
    ACTIVE.load(Relaxed)
}

pub(super) fn slow_local_load() -> bool {
    in_load() && SLOW.load(Relaxed)
}

// One scheduling hiccup on a warm drive must not start workers. Keep only
// the last 16 observations on the loading thread, not a lifetime total.
fn update_recent(bits: u16, us: u64) -> u16 {
    (bits << 1) | u16::from(us >= 1_000)
}

pub(super) fn record(asset: bool, control: bool, failed: bool, elapsed: Duration) {
    let us = elapsed.as_micros() as u64;
    COUNTERS.with(|c| {
        let mut s = c.get();
        if asset {
            s.asset += 1;
            s.asset_us += us;
            if control {
                s.control += 1;
                s.control_us += us;
            }
            // Do not enqueue speculative opens during ordinary fast loads.
            if !failed && in_load() && !SLOW.load(Relaxed) {
                let bits = update_recent(RECENT.get(), us);
                RECENT.set(bits);
                if bits.count_ones() >= 4 {
                    SLOW.store(true, Relaxed);
                }
            }
        } else {
            s.other += 1;
            s.other_us += us;
        }
        s.failed += u64::from(failed);
        if us >= 1_000 {
            s.slow += 1;
            s.slow_us += us;
        }
        c.set(s);
    });
}

pub(crate) fn snapshot() -> Snapshot {
    COUNTERS.with(Cell::get)
}

fn fields(a: Snapshot, b: Snapshot) -> String {
    format!(
        r#"{{"asset":{},"asset_us":{},"other":{},"other_us":{},"failed":{},"over_1ms":{},"over_1ms_us":{},"control":{},"control_us":{}}}"#,
        b.asset.saturating_sub(a.asset), b.asset_us.saturating_sub(a.asset_us),
        b.other.saturating_sub(a.other), b.other_us.saturating_sub(a.other_us),
        b.failed.saturating_sub(a.failed), b.slow.saturating_sub(a.slow),
        b.slow_us.saturating_sub(a.slow_us),
        b.control.saturating_sub(a.control), b.control_us.saturating_sub(a.control_us)
    )
}

pub(crate) fn report(label: &str, before: Snapshot) {
    crate::log(&format!("diag: WINDOWS_OPEN {label} {}", fields(before, snapshot())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_stalls_do_not_start_speculative_opens() {
        let mut bits = 0;
        for _ in 0..8 {
            bits = update_recent(bits, 10_000);
            for _ in 0..16 { bits = update_recent(bits, 50); }
            assert_eq!(bits,0);
        }
        for _ in 0..4 { bits = update_recent(bits, 1_000); }
        assert_eq!(bits.count_ones(),4);
    }

    #[test]
    fn counts_only_this_threads_delta_and_includes_failures() {
        record(true, false, false, Duration::from_millis(8));
        let a = snapshot();
        std::thread::spawn(|| record(true, false, false, Duration::from_millis(7))).join().unwrap();
        record(true, true, false, Duration::from_micros(999));
        record(false, false, true, Duration::from_millis(1));
        assert_eq!(fields(a, snapshot()),
            r#"{"asset":1,"asset_us":999,"other":1,"other_us":1000,"failed":1,"over_1ms":1,"over_1ms_us":1000,"control":1,"control_us":999}"#);
    }
}
