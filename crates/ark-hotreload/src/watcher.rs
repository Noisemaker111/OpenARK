// watcher.rs — Background reload watcher polling payload/manifest or explicit `.reload` trigger file.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::manager::{HotReloadManager, ReloadError, ReloadOutcome};
use crate::platform::PayloadBackend;

/// Event delivered by [`ReloadWatcher`] whenever a reload check finishes with a change or error.
#[derive(Debug, Clone)]
pub enum WatchEvent {
    Reloaded(ReloadOutcome),
    Error(ReloadError),
}

/// Background thread polling a [`HotReloadManager`] at `poll_interval` (default 500 ms)
/// until [`ReloadWatcher::stop`] or `Drop`.
pub struct ReloadWatcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ReloadWatcher {
    /// Spawns a background watcher thread calling `reload_if_changed()` every `poll_interval`.
    pub fn spawn<B, F>(
        manager: Arc<Mutex<HotReloadManager<B>>>,
        poll_interval: Duration,
        mut on_event: F,
    ) -> Self
    where
        B: PayloadBackend + 'static,
        F: FnMut(WatchEvent) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let sleep_step = poll_interval.min(Duration::from_millis(25)).max(Duration::from_millis(5));

        let handle = thread::Builder::new()
            .name("ark-hotreload-watcher".to_string())
            .spawn(move || {
                let mut elapsed = Duration::ZERO;
                while !stop_bg.load(Ordering::Relaxed) {
                    if elapsed >= poll_interval {
                        elapsed = Duration::ZERO;
                        let result = {
                            let mut guard = manager.lock().unwrap_or_else(|e| e.into_inner());
                            guard.reload_if_changed()
                        };
                        match result {
                            Ok(ReloadOutcome::Unchanged) => {}
                            Ok(outcome) => on_event(WatchEvent::Reloaded(outcome)),
                            Err(err) => on_event(WatchEvent::Error(err)),
                        }
                    }
                    thread::sleep(sleep_step);
                    elapsed += sleep_step;
                }
            })
            .expect("spawn ark-hotreload watcher thread");

        Self {
            stop,
            handle: Some(handle),
        }
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ReloadWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}
