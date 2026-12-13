//! Tiny loading screen: a panel over the game window while Tiny streams a stage
//! (Starting ARK -> Main menu -> Loading <map> -> In the world).
//!
//! Started from payload activation whenever the streaming VFS is active (Tiny runs
//! `stream_only`, so the perf-hook engine-tick paths that start `join_overlay` are off).
//! The window lives on its own thread (`window.rs`) and keeps drawing while the game
//! thread is blocked in `LoadMap`. Off switch: `-notinyoverlay`.
//!
//! Progress unit is bytes the game read through the stream VFS (`raw_bytes_served`): it is
//! the same whether a block came from Steam or the local cache, so a stage's recorded size
//! (`<cache>/stage-sizes.json`) is a fair "expected" for the next run. With no record the
//! bar is indeterminate; it never shows an invented percentage.

pub(crate) mod modpaint;
mod sizes;
pub(crate) mod strip;
mod strippaint;
pub(crate) mod window;

#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Mutex;

pub use sizes::StageSizes;
pub use strip::JoinSnapshot;
#[cfg(test)]
pub use sizes::StageSize;

/// How long the finished panel stays fully visible, then how long it fades.
pub const HOLD_MS: u64 = 1_000;
pub const FADE_MS: u64 = 400;
/// Speed is measured over this trailing window.
pub const SPEED_WINDOW_MS: u64 = 3_000;
/// Stages that read less than this are not worth remembering.
pub const MIN_RECORD_BYTES: u64 = 1 << 20;
/// Shown as "almost done" instead of 100% until the stage really finishes.
const MAX_ACTIVE_FRAC: f32 = 0.99;
/// A menu context this soon after a map load began is the old world still ticking.
pub const MENU_GRACE_MS: u64 = 10_000;
/// Below this speed an ETA is noise.
const MIN_ETA_BPS: f64 = 64.0 * 1024.0;

/// One snapshot of the stream counters (see `ark_stream::origin::LiveStreamCounters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Bytes handed to the game (cache + network).
    pub served: u64,
    /// Bytes that came from Steam (decompressed).
    pub from_origin: u64,
    /// Bytes on the wire from Steam (compressed chunk bodies).
    pub network: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Boot,
    /// Menu reached; nothing streaming until a map starts.
    Menu,
    LoadingMap { key: String, name: String },
    World { key: String, name: String },
}

impl Stage {
    /// Index into [`STAGE_LABELS`].
    pub fn index(&self) -> usize {
        match self {
            Stage::Boot => 0,
            Stage::Menu => 1,
            Stage::LoadingMap { .. } => 2,
            Stage::World { .. } => 3,
        }
    }

    fn record_key(&self) -> Option<String> {
        match self {
            Stage::Boot => Some("boot".into()),
            Stage::LoadingMap { key, .. } => Some(format!("map:{key}")),
            _ => None,
        }
    }
}

pub const STAGE_LABELS: [&str; 4] = ["Starting ARK", "Main menu", "Loading map", "In the world"];

/// Trailing-window byte rate.
#[derive(Clone, Debug, Default)]
pub struct SpeedMeter {
    samples: std::collections::VecDeque<(u64, u64)>,
}

impl SpeedMeter {
    pub fn push(&mut self, now_ms: u64, bytes: u64) {
        if self.samples.back().is_some_and(|&(t, _)| t >= now_ms) {
            if let Some(last) = self.samples.back_mut() {
                last.1 = bytes;
            }
        } else {
            self.samples.push_back((now_ms, bytes));
        }
        while self.samples.len() > 2 && self.samples.front().is_some_and(|&(t, _)| now_ms - t > SPEED_WINDOW_MS) {
            self.samples.pop_front();
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// Bytes per second over the window (0 with fewer than two samples).
    pub fn bytes_per_sec(&self) -> f64 {
        match (self.samples.front(), self.samples.back()) {
            (Some(&(t0, b0)), Some(&(t1, b1))) if t1 > t0 => b1.saturating_sub(b0) as f64 * 1000.0 / (t1 - t0) as f64,
            _ => 0.0,
        }
    }
}

/// What the bar shows for the current stage.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub done: u64,
    pub expected: Option<u64>,
    /// `None` = indeterminate (first run of this stage).
    pub frac: Option<f32>,
    pub bytes_per_sec: f64,
    pub eta_s: Option<u64>,
    /// Share of this stage's bytes that came from Steam (rest from the local cache).
    pub steam_share: Option<f32>,
}

/// Bar math: fraction capped below 1 until the stage finishes, ETA from the current rate.
pub fn progress(done: u64, from_origin: u64, expected: Option<u64>, bytes_per_sec: f64, finished: bool) -> Progress {
    let expected = expected.filter(|&e| e > 0);
    let frac = match (finished, expected) {
        (true, _) => Some(1.0),
        (false, Some(e)) => Some((done as f64 / e as f64).min(MAX_ACTIVE_FRAC as f64) as f32),
        (false, None) => None,
    };
    let eta_s = match expected {
        Some(e) if !finished && done < e && bytes_per_sec >= MIN_ETA_BPS => {
            Some(((e - done) as f64 / bytes_per_sec).ceil() as u64)
        }
        _ => None,
    };
    let base = done.max(from_origin);
    let steam_share = (base > 0).then(|| (from_origin as f64 / base as f64) as f32);
    Progress { done, expected, frac, bytes_per_sec, eta_s, steam_share }
}

/// Stage machine fed by stream counters (overlay thread) and game context (game thread).
#[derive(Debug)]
pub struct TinyModel {
    pub stage: Stage,
    stage_start_ms: u64,
    base: Counters,
    last: Counters,
    /// When the current stage reached its ready point (menu interactive / in the world).
    done_at_ms: Option<u64>,
    /// Bytes the finished stage used (frozen at `done_at_ms`).
    done_bytes: Counters,
    speed: SpeedMeter,
    pub sizes: StageSizes,
    sizes_dirty: bool,
    pub now_path: Option<String>,
    umap_seq: u64,
    /// The top strip while joining a server.
    pub strip: strip::JoinTracker,
}

/// Everything the window needs for one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub stage_index: usize,
    pub map_name: Option<String>,
    pub title: String,
    pub progress: Progress,
    pub elapsed_s: u64,
    pub now_path: Option<String>,
    pub finished: bool,
    /// 0..=1 window opacity (fade-out).
    pub alpha: f32,
}

impl TinyModel {
    pub fn new(now_ms: u64, sizes: StageSizes) -> Self {
        Self {
            stage: Stage::Boot,
            stage_start_ms: now_ms,
            base: Counters::default(),
            last: Counters::default(),
            done_at_ms: None,
            done_bytes: Counters::default(),
            speed: SpeedMeter::default(),
            sizes,
            sizes_dirty: false,
            now_path: None,
            umap_seq: 0,
            strip: strip::JoinTracker::default(),
        }
    }

    fn begin(&mut self, stage: Stage, now_ms: u64) {
        self.stage = stage;
        self.stage_start_ms = now_ms;
        self.base = self.last;
        self.done_at_ms = None;
        self.speed.reset();
    }

    fn finish(&mut self, next: Stage, now_ms: u64) {
        let used = self.delta();
        if let Some(key) = self.stage.record_key() {
            if used.served >= MIN_RECORD_BYTES {
                self.sizes.record(&key, used.served, now_ms.saturating_sub(self.stage_start_ms));
                self.sizes_dirty = true;
            }
        }
        self.stage = next;
        self.done_at_ms = Some(now_ms);
        self.done_bytes = used;
    }

    fn delta(&self) -> Counters {
        Counters {
            served: self.last.served.saturating_sub(self.base.served),
            from_origin: self.last.from_origin.saturating_sub(self.base.from_origin),
            network: self.last.network.saturating_sub(self.base.network),
        }
    }

    /// Overlay-thread poll: new counters plus `(umap open count, newest .umap opened, lowercase)`.
    /// Only a new open of a map's `.umap` starts a map stage; sublevels of the current map don't.
    pub fn on_counters(&mut self, now_ms: u64, c: Counters, umap: Option<(u64, &str)>) {
        self.last = c;
        if let Some((seq, path)) = umap {
            let fresh = seq != self.umap_seq;
            self.umap_seq = seq;
            if let Some(key) = fresh.then(|| map_key_of_umap(path)).flatten() {
                let same = match &self.stage {
                    Stage::LoadingMap { key: k, .. } | Stage::World { key: k, .. } => *k == key,
                    _ => false,
                };
                if !same {
                    let name = map_display_name(&key);
                    self.begin(Stage::LoadingMap { key, name }, now_ms);
                }
            }
        }
        if self.is_streaming() {
            self.speed.push(now_ms, self.delta().served);
        }
    }

    /// Game-thread context (500 ms poll in `bench::probe`).
    pub fn on_game_context(&mut self, now_ms: u64, map: &str, loading: bool, has_pawn: bool) {
        let menu = crate::join_overlay::is_menu_map(map);
        match &self.stage {
            Stage::Boot if menu && !loading && !map.is_empty() => self.finish(Stage::Menu, now_ms),
            Stage::Boot | Stage::Menu if !menu => {
                let key = map_key_of_name(map);
                let name = map_display_name(&key);
                if matches!(self.stage, Stage::Boot) {
                    // Launched straight into a map: the boot bytes include the map, so don't record them.
                    self.stage = Stage::LoadingMap { key, name };
                } else {
                    self.begin(Stage::LoadingMap { key, name }, now_ms);
                }
                self.on_game_context(now_ms, map, loading, has_pawn);
            }
            Stage::LoadingMap { key, name } if !menu && !loading && has_pawn => {
                let next = Stage::World { key: key.clone(), name: name.clone() };
                self.finish(next, now_ms);
            }
            Stage::LoadingMap { .. } if menu && !loading && !map.is_empty()
                && now_ms.saturating_sub(self.stage_start_ms) >= MENU_GRACE_MS =>
            {
                // The load failed or was cancelled: back in the menu, nothing to show.
                self.stage = Stage::Menu;
                self.done_at_ms = None;
            }
            Stage::World { .. } if menu && !loading && !map.is_empty() => {
                // Back in the menu (left the world or a failed load): nothing to show.
                self.stage = Stage::Menu;
                self.done_at_ms = None;
            }
            _ => {}
        }
    }

    pub fn is_streaming(&self) -> bool {
        matches!(self.stage, Stage::Boot | Stage::LoadingMap { .. })
    }

    /// Stage sizes to persist, once per change.
    pub fn take_dirty_sizes(&mut self) -> Option<&StageSizes> {
        std::mem::take(&mut self.sizes_dirty).then_some(&self.sizes)
    }

    pub fn view(&self, now_ms: u64) -> Option<View> {
        let alpha = match self.done_at_ms {
            None if self.is_streaming() => 1.0,
            None => return None,
            Some(t) => {
                let since = now_ms.saturating_sub(t);
                if since >= HOLD_MS + FADE_MS {
                    return None;
                }
                if since <= HOLD_MS { 1.0 } else { 1.0 - (since - HOLD_MS) as f32 / FADE_MS as f32 }
            }
        };
        let finished = self.done_at_ms.is_some();
        let (used, expected_key, end_ms) = if finished {
            let key = match &self.stage {
                Stage::Menu => Some("boot".to_string()),
                Stage::World { key, .. } => Some(format!("map:{key}")),
                _ => None,
            };
            (self.done_bytes, key, self.done_at_ms.unwrap_or(now_ms))
        } else {
            (self.delta(), self.stage.record_key(), now_ms)
        };
        let expected = expected_key.and_then(|k| self.sizes.get(&k)).map(|s| s.bytes);
        let bps = if finished { 0.0 } else { self.speed.bytes_per_sec() };
        let map_name = match &self.stage {
            Stage::LoadingMap { name, .. } | Stage::World { name, .. } => Some(name.clone()),
            _ => None,
        };
        let title = match &self.stage {
            Stage::Boot => "Starting ARK".to_string(),
            Stage::Menu => "Main menu ready".to_string(),
            Stage::LoadingMap { name, .. } => format!("Loading {name}"),
            Stage::World { name, .. } => format!("Welcome to {name}"),
        };
        Some(View {
            stage_index: self.stage.index(),
            map_name,
            title,
            progress: progress(used.served, used.from_origin, expected, bps, finished),
            elapsed_s: end_ms.saturating_sub(self.stage_start_ms) / 1000,
            now_path: if finished { None } else { self.now_path.as_deref().map(short_asset_path) },
            finished,
            alpha: alpha.clamp(0.0, 1.0),
        })
    }
}

/// Map key for a map's main `.umap` (lowercase virtual path); `None` for the menu and shared assets.
pub fn map_key_of_umap(lower: &str) -> Option<String> {
    if !lower.ends_with(".umap") {
        return None;
    }
    match ark_stream::maps::classify_virtual_path(lower) {
        ark_stream::maps::VirtualAssetBucket::Map(k) => Some(k.to_string()),
        _ => None,
    }
}

/// Map key for a map name or URL (`TheIsland`, `/Game/Maps/TheIsland?listen`) -> `theisland`.
pub fn map_key_of_name(map: &str) -> String {
    let clean = crate::join_overlay::clean_map_name(map);
    ark_stream::maps::canonical_map_key(&clean).map_or_else(|| clean.to_ascii_lowercase(), str::to_string)
}

pub fn map_display_name(key: &str) -> String {
    ark_stream::maps::find_map_spec(key).map_or_else(|| key.to_string(), |s| s.display_name.to_string())
}

/// `ShooterGame/Content/Maps/TheIslandSubMaps/Foo/Bar/Baz.umap` -> `Maps/TheIslandSubMaps/…/Baz.umap`.
pub fn short_asset_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    let mut rest = p.as_str();
    for prefix in ["ShooterGame/Content/", "ShooterGame/SeekFreeContent/", "Engine/Content/", "Engine/SeekFreeContent/"] {
        if rest.len() > prefix.len() && rest[..prefix.len()].eq_ignore_ascii_case(prefix) {
            rest = &rest[prefix.len()..];
            break;
        }
    }
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() <= 3 {
        return parts.join("/");
    }
    format!("{}/{}/…/{}", parts[0], parts[1], parts[parts.len() - 1])
}

pub fn fmt_mb(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 100.0 { format!("{mb:.0} MB") } else { format!("{mb:.1} MB") }
}

pub fn fmt_duration(s: u64) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// The left and right text lines under the bar.
pub fn bar_captions(p: &Progress, finished: bool) -> (String, String) {
    let left = match (p.expected, p.frac) {
        (Some(e), Some(f)) => format!("{} / {}  ·  {:.0}%", fmt_mb(p.done), fmt_mb(e.max(p.done)), f * 100.0),
        _ => format!("{} loaded", fmt_mb(p.done)),
    };
    let right = if finished {
        "Done".to_string()
    } else {
        let speed = format!("{:.1} MB/s", p.bytes_per_sec / 1_048_576.0);
        match (p.eta_s, p.expected) {
            (Some(eta), _) => format!("{speed}  ·  {} left", fmt_duration(eta)),
            (None, Some(e)) if p.done >= e => format!("{speed}  ·  almost done"),
            _ => speed,
        }
    };
    (left, right)
}

// ---------------------------------------------------------------------------
// Process-wide state shared by the game thread and the overlay thread
// ---------------------------------------------------------------------------

static MODEL: Mutex<Option<TinyModel>> = Mutex::new(None);
static SIZES_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub(crate) fn with_model<R>(f: impl FnOnce(&mut TinyModel) -> R) -> Option<R> {
    MODEL.lock().ok()?.as_mut().map(f)
}

/// Starts the panel when Tiny streaming is live (payload activation, outside `DllMain`).
pub fn start(cache_dir: &std::path::Path) {
    if !crate::in_shootergame()
        || crate::has_switch("-notinyoverlay")
        || crate::headless::requested()
        || crate::bench::is_bench_mode()
        || !crate::loadfix::stream_file::is_active()
    {
        return;
    }
    let path = cache_dir.join(sizes::FILE_NAME);
    let sizes = StageSizes::load(&path);
    if let Ok(mut g) = SIZES_PATH.lock() {
        *g = Some(path);
    }
    if let Ok(mut g) = MODEL.lock() {
        if g.is_none() {
            *g = Some(TinyModel::new(crate::diag::elapsed_ms(), sizes));
        }
    }
    window::ensure_thread();
}

/// From `bench::probe::poll_diag_context` on every context change.
pub fn on_game_context(map: &str, loading: bool, has_pawn: bool) {
    let now = crate::diag::elapsed_ms();
    with_model(|m| m.on_game_context(now, map, loading, has_pawn));
    save_sizes_if_dirty();
    crate::mod_panel::on_game_tick(now);
}

/// True while the Tiny panel runs: it then draws joins as its top strip instead of `join_overlay`'s pill.
pub fn owns_join_strip() -> bool {
    MODEL.lock().is_ok_and(|g| g.is_some())
}

/// What the overlay thread draws this tick.
#[derive(Default)]
pub(crate) struct Frames {
    /// The centred stage panel (hidden while a join strip shows the same load).
    pub panel: Option<View>,
    pub strip: Option<strip::StripView>,
}

/// Overlay-thread tick: pull counters, return the frames to draw.
pub(crate) fn poll(now_ms: u64) -> Frames {
    let snap = crate::loadfix::stream_file::live_snapshot();
    let join = crate::join_overlay::snapshot(now_ms);
    let frames = with_model(|m| {
        if let Some(s) = &snap {
            let c = Counters {
                served: s.counters.raw_bytes_served,
                from_origin: s.counters.raw_bytes_from_origin.unwrap_or(m.last.from_origin),
                network: s.counters.network_bytes.unwrap_or(m.last.network),
            };
            m.now_path = s.last_path.clone().or(m.now_path.take());
            m.on_counters(now_ms, c, s.last_umap.as_deref().map(|p| (s.counters.umap_opens, p)));
        }
        let last = m.last;
        if m.strip.update(now_ms, join.as_ref(), last, &mut m.sizes) {
            m.sizes_dirty = true;
        }
        let strip = m.strip.view(now_ms, join.as_ref(), &m.sizes);
        Frames { panel: if strip.is_some() { None } else { m.view(now_ms) }, strip }
    })
    .unwrap_or_default();
    save_sizes_if_dirty();
    frames
}

fn save_sizes_if_dirty() {
    let Some(sizes) = with_model(|m| m.take_dirty_sizes().cloned()).flatten() else { return };
    let Some(path) = SIZES_PATH.lock().ok().and_then(|g| g.clone()) else { return };
    if let Err(e) = sizes.save(&path) {
        crate::log(&format!("tiny_overlay: could not save {}: {e}", path.display()));
    }
}

pub fn on_deactivate() {
    window::stop_thread();
    save_sizes_if_dirty();
}
