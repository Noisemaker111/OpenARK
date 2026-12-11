// metrics.rs — Per-frame GT/RT/GPU timing ring buffer, 1%/0.1% lows, hitch counters, and JSONL serialization.

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameSample {
    pub frame_idx: u64,
    pub total_ms: f32,
    pub game_thread_ms: f32,
    pub render_thread_ms: f32,
    pub gpu_ms: f32,
    pub present_wait_ms: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowSummary {
    pub frames: usize,
    pub mean_ms: f64,
    pub mean_fps: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub low_1pct_fps: f64,
    pub low_0_1pct_fps: f64,
    pub max_ms: f64,
    pub gt_mean_ms: f64,
    pub rt_mean_ms: f64,
    pub gpu_mean_ms: f64,
    pub hitches_25ms: usize,
    pub hitches_50ms: usize,
    pub hitches_100ms: usize,
    pub limiter: &'static str,
}

#[derive(Debug, Default)]
pub struct FrameWindow {
    samples: Vec<FrameSample>,
}

impl FrameWindow {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            samples: Vec::with_capacity(cap),
        }
    }

    pub fn push(&mut self, s: FrameSample) {
        self.samples.push(s);
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn summarize(&self) -> Option<WindowSummary> {
        let n = self.samples.len();
        if n == 0 {
            return None;
        }
        let mut totals: Vec<f64> = self.samples.iter().map(|s| s.total_ms as f64).collect();
        totals.sort_by(|a, b| a.total_cmp(b));

        let sum_total: f64 = totals.iter().sum();
        let mean_ms = sum_total / n as f64;
        let mean_fps = if mean_ms > 0.0 { 1000.0 / mean_ms } else { 0.0 };

        let gt_mean_ms = self.samples.iter().map(|s| s.game_thread_ms as f64).sum::<f64>() / n as f64;
        let rt_mean_ms = self.samples.iter().map(|s| s.render_thread_ms as f64).sum::<f64>() / n as f64;
        let gpu_mean_ms = self.samples.iter().map(|s| s.gpu_ms as f64).sum::<f64>() / n as f64;

        let pct = |p: f64| -> f64 {
            let idx = ((n as f64 - 1.0) * p).round() as usize;
            totals[idx.min(n - 1)]
        };
        let p50_ms = pct(0.50);
        let p95_ms = pct(0.95);
        let p99_ms = pct(0.99);
        let max_ms = *totals.last().unwrap();

        // Standard 1% low and 0.1% low FPS = 1000 / mean(worst 1% or 0.1% frame times).
        let worst_mean = |frac: f64| -> f64 {
            let k = ((n as f64 * frac).ceil() as usize).max(1).min(n);
            let slice = &totals[n - k..];
            let m = slice.iter().sum::<f64>() / k as f64;
            if m > 0.0 { 1000.0 / m } else { 0.0 }
        };

        let hitches_25ms = totals.iter().filter(|&&t| t > 25.0).count();
        let hitches_50ms = totals.iter().filter(|&&t| t > 50.0).count();
        let hitches_100ms = totals.iter().filter(|&&t| t > 100.0).count();

        let limiter = if gpu_mean_ms >= gt_mean_ms && gpu_mean_ms >= rt_mean_ms {
            "GPU"
        } else if rt_mean_ms >= gt_mean_ms {
            "RenderThread"
        } else {
            "GameThread"
        };

        Some(WindowSummary {
            frames: n,
            mean_ms,
            mean_fps,
            p50_ms,
            p95_ms,
            p99_ms,
            low_1pct_fps: worst_mean(0.01),
            low_0_1pct_fps: worst_mean(0.001),
            max_ms,
            gt_mean_ms,
            rt_mean_ms,
            gpu_mean_ms,
            hitches_25ms,
            hitches_50ms,
            hitches_100ms,
            limiter,
        })
    }
}

impl WindowSummary {
    /// Emit structured JSONL line matching the `speed` skill schema plus client frame telemetry.
    pub fn to_jsonl(
        &self,
        run_id: &str,
        stage: &str,
        vram_local_mb: f64,
        vram_budget_mb: f64,
        vram_spill_mb: f64,
    ) -> String {
        format!(
            "{{\"run\":\"{}\",\"stage\":\"{}\",\"ms\":{:.3},\"items\":{},\"mean_fps\":{:.2},\"p50_ms\":{:.3},\"p95_ms\":{:.3},\"p99_ms\":{:.3},\"low_1pct_fps\":{:.2},\"low_0_1pct_fps\":{:.2},\"max_ms\":{:.3},\"gt_ms\":{:.3},\"rt_ms\":{:.3},\"gpu_ms\":{:.3},\"hitches_25ms\":{},\"hitches_50ms\":{},\"hitches_100ms\":{},\"limiter\":\"{}\",\"vram_local_mb\":{:.1},\"vram_budget_mb\":{:.1},\"vram_spill_mb\":{:.1}}}",
            json_escape(run_id),
            json_escape(stage),
            self.mean_ms,
            self.frames,
            self.mean_fps,
            self.p50_ms,
            self.p95_ms,
            self.p99_ms,
            self.low_1pct_fps,
            self.low_0_1pct_fps,
            self.max_ms,
            self.gt_mean_ms,
            self.rt_mean_ms,
            self.gpu_mean_ms,
            self.hitches_25ms,
            self.hitches_50ms,
            self.hitches_100ms,
            self.limiter,
            vram_local_mb,
            vram_budget_mb,
            vram_spill_mb,
        )
    }
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_1pct_lows_hitches_and_limiter() {
        let mut w = FrameWindow::with_capacity(200);
        for i in 0..198 {
            w.push(FrameSample {
                frame_idx: i,
                total_ms: 16.0,
                game_thread_ms: 6.0,
                render_thread_ms: 9.0,
                gpu_ms: 15.5,
                present_wait_ms: 0.5,
            });
        }
        // 2 severe PCIe VRAM spill hitches (1% of 200 frames)
        w.push(FrameSample {
            frame_idx: 198,
            total_ms: 80.0,
            game_thread_ms: 6.0,
            render_thread_ms: 10.0,
            gpu_ms: 78.0,
            present_wait_ms: 2.0,
        });
        w.push(FrameSample {
            frame_idx: 199,
            total_ms: 120.0,
            game_thread_ms: 6.0,
            render_thread_ms: 10.0,
            gpu_ms: 118.0,
            present_wait_ms: 2.0,
        });
        let s = w.summarize().unwrap();
        assert_eq!(s.frames, 200);
        assert_eq!(s.limiter, "GPU");
        assert_eq!(s.hitches_25ms, 2);
        assert_eq!(s.hitches_50ms, 2);
        assert_eq!(s.hitches_100ms, 1);
        assert!((s.low_1pct_fps - 10.0).abs() < 0.01); // mean(80, 120) = 100ms -> 10 FPS
        assert!((s.low_0_1pct_fps - (1000.0 / 120.0)).abs() < 0.01);
        let line = s.to_jsonl("test-run", "present_window", 7420.0, 7250.0, 1180.0);
        assert!(line.contains("\"limiter\":\"GPU\""));
        assert!(line.contains("\"vram_spill_mb\":1180.0"));
    }
}
