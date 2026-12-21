//! The stream client of one payload generation, connected off the game thread on hot-swap.
//!
//! `OriginClient::connect` on Tiny costs ~1.4 s (manifest parse, 135k-file catalog maps, L2
//! index restore). Before Dec 20 2026 it ran inside activation, so every payload hot-swap froze
//! the game for that long. Now activation claims the VFS hooks at once and connects on a
//! background thread; a hook that needs the stream before the client is ready waits for it
//! ([`ReadyCell::wait`]), telemetry never waits ([`ReadyCell::get`]). A failed connect leaves
//! no client and clears the active flag, exactly like the old synchronous failure: the hooks
//! answer from the local disk.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Idle,
    Pending,
    Done,
}

pub(super) struct ReadyCell<T> {
    value: OnceLock<T>,
    state: Mutex<State>,
    cv: Condvar,
}

impl<T> ReadyCell<T> {
    pub(super) const fn new() -> Self {
        Self { value: OnceLock::new(), state: Mutex::new(State::Idle), cv: Condvar::new() }
    }

    /// The value if ready; never blocks.
    #[inline]
    pub(super) fn get(&self) -> Option<&T> {
        self.value.get()
    }

    /// Whether a connect started and has not finished.
    pub(super) fn is_pending(&self) -> bool {
        self.value.get().is_none() && self.state.lock().is_ok_and(|s| *s == State::Pending)
    }

    /// Idle -> Pending. False when a connect already started or finished.
    fn begin(&self) -> bool {
        let Ok(mut s) = self.state.lock() else { return false };
        if *s != State::Idle {
            return false;
        }
        *s = State::Pending;
        true
    }

    /// Pending -> Done with `value` (None = failed), waking every waiter.
    fn finish(&self, value: Option<T>) {
        if let Some(v) = value {
            let _ = self.value.set(v);
        }
        if let Ok(mut s) = self.state.lock() {
            *s = State::Done;
        }
        self.cv.notify_all();
    }

    /// The value, waiting up to `timeout` while a connect is pending. None when the connect
    /// failed, never started, or is still running after `timeout`.
    pub(super) fn wait(&self, timeout: Duration) -> Option<&T> {
        if let Some(v) = self.value.get() {
            return Some(v);
        }
        if let Ok(g) = self.state.lock() {
            let _ = self.cv.wait_timeout_while(g, timeout, |s| *s == State::Pending);
        }
        self.value.get()
    }
}

impl<T: Send + Sync + 'static> ReadyCell<T> {
    /// Runs `connect` once and publishes its result. `active` is set while the connect runs (so
    /// the VFS hooks route to the stream and wait) and cleared again when it fails. With
    /// `background`, `connect` runs on a named thread and this returns at once; if that thread
    /// cannot start, it runs here. Returns false when a connect had already started.
    pub(super) fn start(
        &'static self,
        active: &'static AtomicBool,
        background: bool,
        connect: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> bool {
        if !self.begin() {
            return false;
        }
        active.store(true, Ordering::Release);
        let run = move || {
            let v = connect();
            if v.is_none() {
                active.store(false, Ordering::Release);
            }
            self.finish(v);
        };
        if !background {
            run();
            return true;
        }
        // The closure moves into the thread only on success; keep a fallback by boxing it.
        let job = std::sync::Arc::new(Mutex::new(Some(Box::new(run) as Box<dyn FnOnce() + Send>)));
        let job2 = std::sync::Arc::clone(&job);
        let spawned = std::thread::Builder::new()
            .name("ark-stream-connect".into())
            .spawn(move || {
                if let Some(f) = job2.lock().ok().and_then(|mut g| g.take()) {
                    f();
                }
            });
        if spawned.is_err() {
            if let Some(f) = job.lock().ok().and_then(|mut g| g.take()) {
                f();
            }
        }
        true
    }
}

/// Milliseconds since `t0`.
pub(super) fn ms_since(t0: Instant) -> f64 {
    t0.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn leak<T>(v: T) -> &'static T {
        Box::leak(Box::new(v))
    }

    #[test]
    fn hook_called_before_ready_waits_then_answers() {
        let cell: &'static ReadyCell<u32> = leak(ReadyCell::new());
        let active: &'static AtomicBool = leak(AtomicBool::new(false));
        let (go_tx, go_rx) = mpsc::channel::<()>();
        assert!(cell.start(active, true, move || {
            go_rx.recv().unwrap();
            Some(42)
        }));
        assert!(active.load(Ordering::Acquire), "hooks route to the stream while connecting");
        assert!(cell.is_pending());
        assert_eq!(cell.get(), None, "telemetry never waits");

        let waiter = std::thread::spawn(move || cell.wait(Duration::from_secs(10)).copied());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiter.is_finished(), "a VFS call before readiness blocks");
        go_tx.send(()).unwrap();
        assert_eq!(waiter.join().unwrap(), Some(42), "then answers from the new client");
        assert!(!cell.is_pending());
        assert!(active.load(Ordering::Acquire));
        assert!(!cell.start(active, true, || Some(7)), "one connect per generation");
        assert_eq!(cell.get(), Some(&42));
    }

    #[test]
    fn failed_background_connect_falls_back_like_the_old_sync_failure() {
        let cell: &'static ReadyCell<u32> = leak(ReadyCell::new());
        let active: &'static AtomicBool = leak(AtomicBool::new(false));
        let (go_tx, go_rx) = mpsc::channel::<()>();
        cell.start(active, true, move || {
            go_rx.recv().unwrap();
            None
        });
        let waiter = std::thread::spawn(move || cell.wait(Duration::from_secs(10)).copied());
        go_tx.send(()).unwrap();
        assert_eq!(waiter.join().unwrap(), None, "waiters wake with no client");
        assert!(!active.load(Ordering::Acquire), "streaming off: hooks answer from local disk");
        assert!(!cell.is_pending());
        assert_eq!(cell.wait(Duration::from_secs(10)), None, "no wait after a failure");
    }

    #[test]
    fn sync_start_publishes_before_returning_and_wait_is_bounded() {
        let cell: &'static ReadyCell<u32> = leak(ReadyCell::new());
        let active: &'static AtomicBool = leak(AtomicBool::new(false));
        assert_eq!(cell.wait(Duration::from_secs(10)), None, "never started: no wait");
        cell.start(active, false, || Some(5));
        assert_eq!(cell.get(), Some(&5));

        let slow: &'static ReadyCell<u32> = leak(ReadyCell::new());
        let (_hold, rx) = mpsc::channel::<()>();
        slow.start(active, true, move || {
            let _ = rx.recv();
            Some(1)
        });
        let t = Instant::now();
        assert_eq!(slow.wait(Duration::from_millis(30)), None);
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
