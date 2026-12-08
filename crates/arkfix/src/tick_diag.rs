//! Server tick-phase timing heartbeats and >100 ms hitch logger (server-diag.jsonl).
use ark_contracts::paths::{SERVER_DIAG_JSONL, resolve_state_dir};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(crate) struct ServerTickDiag {
    boot: Instant,
    window_start: Instant,
    window_start_tsc: u64,
    tick_start: Option<Instant>,
    tick_us: Vec<u32>,
    phase_tsc: [u64; 5], // PrePhysics, DuringPhysics, PostPhysics, PostUpdateWork, Other
    cur_phase_tsc: [u64; 5],
    hitches: u64,
    diag_path: Option<PathBuf>,
    path_init: bool,
}

impl ServerTickDiag {
    pub(crate) fn new() -> Self {
        let now = Instant::now();
        Self {
            boot: now,
            window_start: now,
            window_start_tsc: crate::census::rdtsc(),
            tick_start: None,
            tick_us: Vec::with_capacity(512),
            phase_tsc: [0; 5],
            cur_phase_tsc: [0; 5],
            hitches: 0,
            diag_path: None,
            path_init: false,
        }
    }

    fn path(&mut self) -> Option<&Path> {
        if !self.path_init {
            self.path_init = true;
            self.diag_path = resolve_state_dir().map(|d| d.join(SERVER_DIAG_JSONL));
        }
        self.diag_path.as_deref()
    }

    fn append_line(&mut self, line: &str) {
        if let Some(p) = self.path()
            && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }

    pub(crate) fn on_start(&mut self) {
        self.tick_start = Some(Instant::now());
        self.cur_phase_tsc = [0; 5];
    }

    #[inline]
    pub(crate) fn on_group_tsc(&mut self, group: i32, dt_tsc: u64) {
        let idx = match group {
            0 => 0,
            2 => 1,
            4 => 2,
            5 => 3,
            _ => 4,
        };
        self.cur_phase_tsc[idx] += dt_tsc;
        self.phase_tsc[idx] += dt_tsc;
    }

    pub(crate) fn on_end(&mut self) {
        let Some(t0) = self.tick_start.take() else { return };
        let dt_ns = t0.elapsed().as_nanos() as u64;
        let dt_us = (dt_ns / 1_000).min(u32::MAX as u64) as u32;
        self.tick_us.push(dt_us);
        const PHASE_NAMES: [&str; 5] = ["PrePhysics", "DuringPhysics", "PostPhysics", "PostUpdateWork", "Other"];
        if dt_ns >= 100_000_000 && self.boot.elapsed().as_secs() >= 20 {
            self.hitches += 1;
            let hottest = (0..5).max_by_key(|&i| self.cur_phase_tsc[i]).unwrap_or(0);
            let sum_tsc = self.cur_phase_tsc.iter().sum::<u64>().max(1) as f64;
            let scale_ms = (dt_ns as f64 / 1e6) / sum_tsc;
            let line = format!(
                "{{\"t_s\":{},\"kind\":\"hitch\",\"tick_ms\":{:.2},\"hottest_phase\":\"{}\",\"pre_phys_ms\":{:.2},\"during_phys_ms\":{:.2},\"post_phys_ms\":{:.2},\"post_work_ms\":{:.2},\"hitches\":{}}}\n",
                self.boot.elapsed().as_secs(),
                dt_ns as f64 / 1e6,
                PHASE_NAMES[hottest],
                self.cur_phase_tsc[0] as f64 * scale_ms,
                self.cur_phase_tsc[1] as f64 * scale_ms,
                self.cur_phase_tsc[2] as f64 * scale_ms,
                self.cur_phase_tsc[3] as f64 * scale_ms,
                self.hitches,
            );
            self.append_line(&line);
        }
        let elapsed_s = self.window_start.elapsed().as_secs_f64();
        if elapsed_s >= 30.0 && !self.tick_us.is_empty() {
            let now_tsc = crate::census::rdtsc();
            let tsc_per_ms = (now_tsc.wrapping_sub(self.window_start_tsc).max(1) as f64) / (elapsed_s * 1000.0);
            let n = self.tick_us.len();
            let hz = n as f64 / elapsed_s;
            let mean_ms = self.tick_us.iter().map(|&u| u as f64).sum::<f64>() / (n as f64 * 1000.0);
            self.tick_us.sort_unstable();
            let p95_ms = self.tick_us[((n as f64 * 0.95) as usize).min(n - 1)] as f64 / 1000.0;
            let max_ms = *self.tick_us.last().unwrap_or(&0) as f64 / 1000.0;
            let hottest = (0..5).max_by_key(|&i| self.phase_tsc[i]).unwrap_or(0);
            let inv = 1.0 / (n as f64 * tsc_per_ms);
            let line = format!(
                "{{\"t_s\":{},\"kind\":\"heartbeat\",\"tick_hz\":{hz:.1},\"mean_ms\":{mean_ms:.2},\"p95_ms\":{p95_ms:.2},\"max_ms\":{max_ms:.2},\"hottest_phase\":\"{}\",\"pre_phys_ms\":{:.2},\"during_phys_ms\":{:.2},\"post_phys_ms\":{:.2},\"post_work_ms\":{:.2},\"hitches\":{}}}\n",
                self.boot.elapsed().as_secs(),
                PHASE_NAMES[hottest],
                self.phase_tsc[0] as f64 * inv,
                self.phase_tsc[1] as f64 * inv,
                self.phase_tsc[2] as f64 * inv,
                self.phase_tsc[3] as f64 * inv,
                self.hitches,
            );
            self.append_line(&line);
            self.tick_us.clear();
            self.phase_tsc = [0; 5];
            self.window_start = Instant::now();
            self.window_start_tsc = now_tsc;
        }
    }
}
