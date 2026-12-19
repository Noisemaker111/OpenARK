//! Exact elapsed time inside the game's original Windows OpenRead calls. Only
//! the calling thread is counted: parallel worker stalls must not inflate GT time.
use std::cell::Cell;
use std::time::Duration;

#[derive(Clone, Copy, Default)]
pub(crate) struct Snapshot {
    asset: u64,
    asset_us: u64,
    other: u64,
    other_us: u64,
    failed: u64,
    slow: u64,
    slow_us: u64,
}

thread_local! {
    static COUNTERS: Cell<Snapshot> = Cell::new(Snapshot::default());
}

pub(super) fn record(asset: bool, failed: bool, elapsed: Duration) {
    let us = elapsed.as_micros() as u64;
    COUNTERS.with(|c| {
        let mut s = c.get();
        if asset {
            s.asset += 1;
            s.asset_us += us;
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
        r#"{{"asset":{},"asset_us":{},"other":{},"other_us":{},"failed":{},"over_1ms":{},"over_1ms_us":{}}}"#,
        b.asset.saturating_sub(a.asset), b.asset_us.saturating_sub(a.asset_us),
        b.other.saturating_sub(a.other), b.other_us.saturating_sub(a.other_us),
        b.failed.saturating_sub(a.failed), b.slow.saturating_sub(a.slow),
        b.slow_us.saturating_sub(a.slow_us)
    )
}

pub(crate) fn report(label: &str, before: Snapshot) {
    crate::log(&format!("diag: WINDOWS_OPEN {label} {}", fields(before, snapshot())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_this_threads_delta_and_includes_failures() {
        record(true, false, Duration::from_millis(8));
        let a = snapshot();
        std::thread::spawn(|| record(true, false, Duration::from_millis(7))).join().unwrap();
        record(true, false, Duration::from_micros(999));
        record(false, true, Duration::from_millis(1));
        assert_eq!(fields(a, snapshot()),
            r#"{"asset":1,"asset_us":999,"other":1,"other_us":1000,"failed":1,"over_1ms":1,"over_1ms_us":1000}"#);
    }
}
