//! Shared thread-safe log sink: bounded in-memory ring plus optional append-only file.
//!
//! Replaces the copy-pasted `log()` sinks in the loaders/payloads. The hot path
//! uses `try_lock`: when the lock is contended the line is dropped (counted via
//! [`LogSink::dropped`]) with zero heap allocation, so an injected DLL can never
//! deadlock on logger contention.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Formats one log line as `[+{ms:>7}ms] [{level}] {target}: {msg}` (target omitted when empty).
pub fn format_line(ms: u64, level: &str, target: &str, msg: &str) -> String {
    if target.is_empty() {
        format!("[+{ms:>7}ms] [{level}] {msg}")
    } else {
        format!("[+{ms:>7}ms] [{level}] {target}: {msg}")
    }
}

struct Inner {
    ring: VecDeque<String>,
    ring_cap: usize,
    file: Option<File>,
}

/// Thread-safe bounded ring-buffer logger with an optional file sink.
pub struct LogSink {
    inner: Mutex<Inner>,
    start: Instant,
    dropped: AtomicU64,
}

impl Default for LogSink {
    fn default() -> Self {
        Self::new(256)
    }
}

impl LogSink {
    /// Creates a sink keeping at most `ring_cap` formatted lines in memory (0 disables the ring).
    pub fn new(ring_cap: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                ring: VecDeque::new(),
                ring_cap,
                file: None,
            }),
            start: Instant::now(),
            dropped: AtomicU64::new(0),
        }
    }

    /// Milliseconds since this sink was created (monotonic).
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Attaches (or replaces) the append-only file sink. Cold path: blocking lock is fine here.
    pub fn attach_file(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        self.inner
            .lock()
            .map_err(|_| io::Error::new(io::ErrorKind::Other, "log sink lock poisoned"))?
            .file = Some(file);
        Ok(())
    }

    /// Hot path: formats `[+{ms:>7}ms] [{level}] {msg}` and appends to ring/file.
    /// Returns `false` (and allocates nothing) when the lock is contended.
    pub fn log(&self, level: &str, target: &str, msg: &str) -> bool {
        let ms = self.elapsed_ms();
        let Ok(mut inner) = self.inner.try_lock() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        let line = format_line(ms, level, target, msg);
        if inner.ring_cap > 0 {
            if inner.ring.len() >= inner.ring_cap {
                inner.ring.pop_front();
            }
            inner.ring.push_back(line.clone());
        }
        if let Some(file) = inner.file.as_mut() {
            let _ = writeln!(file, "{line}");
        }
        true
    }

    /// Lines dropped because the lock was contended on the hot path.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Snapshot of the ring, oldest line first.
    pub fn snapshot_ring(&self) -> Vec<String> {
        match self.inner.lock() {
            Ok(inner) => inner.ring.iter().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().ring.iter().cloned().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ms(line: &str) -> u64 {
        // `[+{ms:>7}ms] ...` (width is a minimum, so parse up to `ms]`)
        let rest = line.strip_prefix("[+").expect("prefix");
        let num = rest.split("ms]").next().expect("ms suffix");
        num.trim().parse().expect("ms field")
    }

    #[test]
    fn format_matches_loader_shape() {
        assert_eq!(format_line(42, "INFO", "", "hello"), "[+     42ms] [INFO] hello");
        assert_eq!(
            format_line(42, "INFO", "ark-loader", "hello"),
            "[+     42ms] [INFO] ark-loader: hello"
        );
        assert_eq!(format_line(0, "WARN", "", "x"), "[+      0ms] [WARN] x");
    }

    #[test]
    fn timestamp_formatting_is_monotonic() {
        let mut prev = None;
        for ms in [0u64, 1, 7, 42, 999, 1_000_000, u64::MAX] {
            let line = format_line(ms, "INFO", "t", "m");
            let parsed = parse_ms(&line);
            assert_eq!(parsed, ms);
            if let Some(p) = prev {
                assert!(parsed >= p);
            }
            prev = Some(parsed);
        }
    }

    #[test]
    fn ring_wraps_around() {
        let sink = LogSink::new(3);
        for i in 0..5 {
            assert!(sink.log("INFO", "test", &format!("msg{i}")));
        }
        let snap = sink.snapshot_ring();
        assert_eq!(snap.len(), 3);
        assert!(snap[0].contains("msg2"), "{snap:?}");
        assert!(snap[1].contains("msg3"));
        assert!(snap[2].contains("msg4"));
        assert_eq!(sink.dropped(), 0);
    }

    #[test]
    fn ring_cap_zero_keeps_nothing_but_logs() {
        let sink = LogSink::new(0);
        assert!(sink.log("INFO", "", "nope"));
        assert!(sink.snapshot_ring().is_empty());
    }

    #[test]
    fn sink_timestamps_are_monotonic() {
        let sink = LogSink::new(16);
        for i in 0..4 {
            assert!(sink.log("INFO", "t", &format!("m{i}")));
        }
        let snap = sink.snapshot_ring();
        let ms: Vec<u64> = snap.iter().map(|l| parse_ms(l)).collect();
        assert!(ms.windows(2).all(|w| w[0] <= w[1]), "{ms:?}");
    }

    #[test]
    fn file_sink_appends() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("ark_contracts_log_sink_{}_{nanos}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let sink = LogSink::new(8);
        sink.attach_file(&path).expect("attach");
        assert!(sink.log("INFO", "test", "first"));
        assert!(sink.log("WARN", "test", "second"));
        let content = std::fs::read_to_string(&path).expect("read back");
        let _ = std::fs::remove_file(&path);
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2, "{content:?}");
        assert!(lines[0].contains("[INFO] test: first"), "{content}");
        assert!(lines[1].contains("[WARN] test: second"), "{content}");
        assert!(parse_ms(lines[0]) <= parse_ms(lines[1]));
    }

    #[test]
    fn concurrent_logging_is_safe() {
        let sink = std::sync::Arc::new(LogSink::new(64));
        let mut handles = Vec::new();
        for t in 0..4 {
            let s = sink.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..50 {
                    s.log("DEBUG", &format!("t{t}"), &format!("m{i}"));
                }
            }));
        }
        for h in handles {
            h.join().expect("thread");
        }
        let snap = sink.snapshot_ring();
        assert_eq!(snap.len(), 64);
        assert!(snap.iter().all(|l| l.contains("[DEBUG]")));
    }
}
