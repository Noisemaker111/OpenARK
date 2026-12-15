//! Tiny loading screen: a panel over the game window while Tiny streams a stage
//! (Starting ARK -> Main menu -> Loading <map> -> In the world).
//!
//! Started from payload activation whenever the streaming VFS is active (Tiny runs
//! `stream_only`, so the perf-hook engine-tick paths that start `join_overlay` are off).
//! The window lives on its own thread (`window.rs`) and keeps drawing while the game
//! thread is blocked in `LoadMap`. Off switch: `-notinyoverlay`.
//!
//! Where it draws (Jon, Dec 14 2026: "it should be small and minimal up top"): the big
//! centred panel only while the game is on a full-screen loading step (starting up, or a map
//! loading with no world on screen yet). Whenever the game thread is ticking a world with the
//! player in it, and for every finished step, it is a slim strip at the top edge
//! (`ministrip.rs`); in the world it never sits in front of the game.
//!
//! The step is the game's own state: a map step starts when the engine enters `LoadMap`
//! (`join_overlay`'s Browse/LoadMap hooks call `on_load_map`; a `.umap` open through the stream starts it
//! too, but a map unpacked on disk never goes through the stream) and ends when the context poll (`bench::probe`) sees that map with the player in it, or
//! with nothing left loading (the spawn screen is the world, not a loading screen).
//!
//! Progress unit is bytes the game read through the stream VFS (`raw_bytes_served`): it is
//! the same whether a block came from Steam or the local cache, so a stage's recorded size
//! (`<cache>/stage-sizes.json`) is a fair "expected" for the next run. Background readers
//! (the unpack-to-disk workers) are not the game and never count. The expected size is read
//! once when the step starts and never changes while it shows; past it the caption drops
//! the total ("N MB loaded, almost done") instead of growing it. With no record the bar is
//! indeterminate; it never shows an invented percentage.

mod ministrip;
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
/// Shown as "almost done" instead of 100% until the stage really finishes.
const MAX_ACTIVE_FRAC: f32 = 0.99;
/// A menu context this soon after a map load began is the old world still ticking.
pub const MENU_GRACE_MS: u64 = 10_000;
/// The game thread polls its context every 500 ms; a world seen this recently is on screen.
pub const WORLD_FRESH_MS: u64 = 1_500;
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

impl Counters {
    /// Panel counters from the stream's live counters: Steam bytes fetched for background
    /// readers (`open_read_background`) are not the game's and are left out.
    pub fn from_live(c: &ark_stream::origin::LiveStreamCounters, last: Counters) -> Self {
        let origin = c.raw_bytes_from_origin.map(|o| o.saturating_sub(c.background_from_origin));
        Self { served: c.raw_bytes_served, from_origin: origin.unwrap_or(last.from_origin), network: c.network_bytes.unwrap_or(last.network) }
    }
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

    /// Short name for the log (`Loading The Island`).
    pub fn label(&self) -> String {
        match self {
            Stage::LoadingMap { name, .. } => format!("Loading {name}"),
            Stage::World { name, .. } => format!("In {name}"),
            s => STAGE_LABELS[s.index()].to_string(),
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
    /// This step's expected bytes, read once when it starts (never moves while shown).
    expected: Option<u64>,
    /// Last game-thread poll that had the player in a world (`on_game_poll`).
    world_tick_ms: Option<u64>,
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
    /// Draw as the slim top strip: the world is on screen or the step is finished.
    pub compact: bool,
}

impl TinyModel {
    pub fn new(now_ms: u64, sizes: StageSizes) -> Self {
        let expected = sizes.expected("boot");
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
            expected,
            world_tick_ms: None,
            strip: strip::JoinTracker::default(),
        }
    }

    fn begin(&mut self, stage: Stage, now_ms: u64) {
        self.stage = stage;
        self.stage_start_ms = now_ms;
        self.base = self.last;
        self.done_at_ms = None;
        self.speed.reset();
        self.expected = self.stage.record_key().and_then(|k| self.sizes.expected(&k));
    }

    fn finish(&mut self, next: Stage, now_ms: u64) {
        let used = self.delta();
        // Always: a run that read little (files now unpacked on disk) replaces a big old total.
        if let Some(key) = self.stage.record_key() {
            self.sizes.record(&key, used.served, now_ms.saturating_sub(self.stage_start_ms));
            self.sizes_dirty = true;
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

    /// The engine entered `LoadMap` for `map` (game thread, before it blocks): a map step, even
    /// for the map the player was just in (a reconnect reloads it behind a loading screen).
    pub fn on_load_map(&mut self, now_ms: u64, map: &str) {
        let key = map_key_of_name(map);
        if matches!(&self.stage, Stage::LoadingMap { key: k, .. } if *k == key) {
            return;
        }
        // From Boot too: a direct map launch has no menu, so boot is not recorded (`begin` never records).
        self.begin(Stage::LoadingMap { name: map_display_name(&key), key }, now_ms);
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
                    self.expected = None;
                } else {
                    self.begin(Stage::LoadingMap { key, name }, now_ms);
                }
                self.on_game_context(now_ms, map, loading, has_pawn);
            }
            // The map is up: the player is in it, or nothing is loading (spawn screen).
            Stage::LoadingMap { key, name } if !menu && (has_pawn || !loading) && map_key_of_name(map) == *key => {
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

    /// Every game-thread context poll (500 ms), changed or not: notes that the player is in a
    /// world (so the panel goes compact) and ends a map step the change edge missed. A `.umap`
    /// opened while the player stays in another map for `MENU_GRACE_MS` was not a travel: the
    /// step ends without a size record and nothing shows.
    pub fn on_game_poll(&mut self, now_ms: u64, map: &str, loading: bool, has_pawn: bool) {
        if !has_pawn || map.is_empty() || crate::join_overlay::is_menu_map(map) {
            return;
        }
        self.world_tick_ms = Some(now_ms);
        let Stage::LoadingMap { key, .. } = &self.stage else { return };
        if map_key_of_name(map) == *key {
            self.on_game_context(now_ms, map, loading, has_pawn);
        } else if now_ms.saturating_sub(self.stage_start_ms) >= MENU_GRACE_MS {
            let key = map_key_of_name(map);
            self.stage = Stage::World { name: map_display_name(&key), key };
            self.done_at_ms = None;
        }
    }

    /// The game thread is ticking a world with the player in it right now.
    pub fn world_on_screen(&self, now_ms: u64) -> bool {
        self.world_tick_ms.is_some_and(|t| now_ms.saturating_sub(t) <= WORLD_FRESH_MS)
    }

    /// This tick's frames: the join strip (in its slim form once the map is up: spawn screen
    /// or in the world, never the 4-step strip over the game), else the stage panel.
    #[cfg(test)]
    pub(crate) fn frames(&mut self, now_ms: u64, join: Option<&JoinSnapshot>) -> Frames {
        self.frames_with(now_ms, join, None, 0)
    }

    pub(crate) fn frames_with(
        &mut self,
        now_ms: u64,
        join: Option<&JoinSnapshot>,
        mod_dl: Option<crate::modsync::DownloadProgress>,
        assets_opened: u64,
    ) -> Frames {
        let last = self.last;
        if self.strip.update_with(now_ms, join, last, mod_dl, assets_opened, &mut self.sizes) {
            self.sizes_dirty = true;
        }
        let world_up = matches!(self.stage, Stage::World { .. }) || self.world_on_screen(now_ms);
        match self.strip.view(now_ms, join) {
            Some(sv) if world_up => Frames { panel: Some(sv.compact_view()), strip: None },
            Some(sv) => Frames { panel: None, strip: Some(sv) },
            None => Frames { panel: self.view(now_ms), strip: None },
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
        let (used, end_ms) = if finished { (self.done_bytes, self.done_at_ms.unwrap_or(now_ms)) } else { (self.delta(), now_ms) };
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
            progress: progress(used.served, used.from_origin, self.expected, bps, finished),
            elapsed_s: end_ms.saturating_sub(self.stage_start_ms) / 1000,
            now_path: if finished { None } else { self.now_path.as_deref().map(short_asset_path) },
            finished,
            alpha: alpha.clamp(0.0, 1.0),
            compact: finished || self.world_on_screen(now_ms),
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

/// `412 MB / 870 MB  ·  47%` while below the step's fixed expected size; past it, or once
/// finished, just `N MB <verb>`: the total shown never grows.
pub fn amount_caption(p: &Progress, finished: bool, verb: &str) -> String {
    match (p.expected, p.frac) {
        (Some(e), Some(f)) if !finished && p.done < e => format!("{} / {}  ·  {:.0}%", fmt_mb(p.done), fmt_mb(e), f * 100.0),
        _ => format!("{} {verb}", fmt_mb(p.done)),
    }
}

/// The left and right text lines under the bar.
pub fn bar_captions(p: &Progress, finished: bool) -> (String, String) {
    let left = amount_caption(p, finished, "loaded");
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
    with_model(|m| logged(m, now, |m| m.on_game_context(now, map, loading, has_pawn)));
    save_sizes_if_dirty();
}

/// From `join_overlay::on_loading_map` (its `Browse`/`LoadMap` hooks), for a real (non-menu) map.
pub fn on_load_map(map: &str) {
    let now = crate::diag::elapsed_ms();
    with_model(|m| logged(m, now, |m| m.on_load_map(now, map)));
}

/// From `bench::probe::poll_diag_context` on every 500 ms context poll.
pub fn on_game_poll(map: &str, loading: bool, has_pawn: bool) {
    let now = crate::diag::elapsed_ms();
    with_model(|m| logged(m, now, |m| m.on_game_poll(now, map, loading, has_pawn)));
    crate::mod_panel::on_game_tick(now);
}

/// Runs `f` and logs a step change with the bytes the old step read, so the log shows what
/// the panel said and when.
fn logged(m: &mut TinyModel, now_ms: u64, f: impl FnOnce(&mut TinyModel)) {
    let (before, from_ms, read) = (m.stage.clone(), m.stage_start_ms, m.delta().served);
    f(m);
    if m.stage != before {
        crate::log(&format!(
            "tiny_overlay: {} -> {} after {:.1} s ({} read)",
            before.label(),
            m.stage.label(),
            now_ms.saturating_sub(from_ms) as f64 / 1000.0,
            fmt_mb(read),
        ));
    }
}

/// True while the Tiny panel runs: it then draws joins as its top strip instead of `join_overlay`'s pill.
pub fn owns_join_strip() -> bool {
    MODEL.lock().is_ok_and(|g| g.is_some())
}

/// What the overlay thread draws this tick.
#[derive(Default)]
pub(crate) struct Frames {
    /// The stage panel: centred, or the slim top strip when `compact` (hidden while a join
    /// strip shows the same load).
    pub panel: Option<View>,
    pub strip: Option<strip::StripView>,
}

/// Overlay-thread tick: pull counters, return the frames to draw.
pub(crate) fn poll(now_ms: u64) -> Frames {
    let snap = crate::loadfix::stream_file::live_snapshot();
    let join = crate::join_overlay::snapshot(now_ms);
    let mod_dl = crate::modsync::download_progress();
    let assets_opened = crate::loadfix::file_index_stats().assets_opened;
    let frames = with_model(|m| {
        if let Some(s) = &snap {
            let c = Counters::from_live(&s.counters, m.last);
            m.now_path = s.last_path.clone().or(m.now_path.take());
            let umap = s.last_umap.as_deref().map(|p| (s.counters.umap_opens, p));
            logged(m, now_ms, |m| m.on_counters(now_ms, c, umap));
        }
        m.frames_with(now_ms, join.as_ref(), mod_dl, assets_opened)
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
