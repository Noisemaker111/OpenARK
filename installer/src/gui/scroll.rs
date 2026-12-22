// scroll.rs — the one long list: pixel scroll offset, instant filters,
// debounced Workshop search, and Steam batch appends. Painting lives in
// paint/browser.rs; job spawning and result merging live in library.rs.
use super::library::Event;
use super::*;
use crate::workshop::Mod;

/// (local_only, search text, Steam page) identifying one Workshop batch.
/// Local-only loads are a single unfiltered list (filtering is instant in
/// the paint), keyed (true, "", 0); Steam batches are 30 requested rows.
pub(super) type ModPageKey = (bool, String, usize);

/// Rows intersecting the viewport for a pixel scroll offset, widened by one
/// row above and below. Painting and hit-testing use only this range, so a
/// 10,000-row list paints the same ~8 rows as a 5-row one.
/// Viewport-aware variant: `view_h` is the logical list height for the
/// current window size, so taller windows paint more rows.
pub(super) fn visible_range_vh(scroll_px: i32, total: usize, view_h: i32) -> (usize, usize) {
    if total == 0 {
        return (0, 0);
    }
    let vh = view_h.max(ROW_H);
    let first = (scroll_px.max(0) / ROW_H) as usize;
    let last = ((scroll_px.max(0) + vh - 1) / ROW_H) as usize;
    (first.saturating_sub(1).min(total), (last + 2).min(total))
}

/// Whether another Steam batch may exist: Steam's total_count decides when
/// present; without it, only a full 30-row batch suggests a next one. An
/// empty batch always ends the list (no fetch loop at the tail).
pub(super) fn mods_more(loaded: usize, total: Option<u64>, last_batch: usize) -> bool {
    if last_batch == 0 {
        return false;
    }
    match total {
        Some(t) => (loaded as u64) < t,
        None => last_batch >= crate::workshop::STEAM_PAGE_SIZE,
    }
}

/// Server indices shown after the instant search filter, Tiny-only filter,
/// and sort. Original indices are kept so Join/hit-testing stay aligned.
pub(super) fn filtered_servers(lib: &Library, rows: &[Server]) -> Vec<usize> {
    let q = lib.search.trim().to_lowercase();
    let mut indices: Vec<_> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let v = lib.info.get(&r.key());
            let supports = v
                .and_then(|s| s.origin.as_ref())
                .is_some_and(|a| a.url.starts_with("https://"));
            let tiny_wanted = lib.tiny_only || lib.server_filter == 1;
            if tiny_wanted && !supports {
                return None;
            }
            if lib.server_filter == 2 && !r.is_cluster() {
                return None;
            }
            if q.is_empty() {
                return Some(i);
            }
            let map = v
                .map(|s| s.map.as_str())
                .filter(|name| !name.is_empty())
                .unwrap_or(&r.map);
            (r.name.to_lowercase().contains(&q) || map.to_lowercase().contains(&q)).then_some(i)
        })
        .collect();
    if lib.server_sort != 0 {
        indices.sort_by_key(|&i| {
            lib.info
                .get(&rows[i].key())
                .map(|v| {
                    if lib.server_sort == 1 {
                        v.ping
                    } else {
                        255 - v.players as u128
                    }
                })
                .unwrap_or(u128::MAX)
        });
    }
    indices
}

impl Library {
    /// Mod row indices shown: segmented filter (All/Installed/Updates),
    /// instant name filter for My mods (Workshop search runs on Steam,
    /// debounced), then the sort cycle (Popular keeps load order).
    pub(super) fn filtered_mods(&self) -> Vec<usize> {
        let q = if self.local_only {
            self.search.trim().to_lowercase()
        } else {
            String::new()
        };
        let mut indices: Vec<usize> = self
            .mods
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                let filtered = match self.mod_filter {
                    1 => m.installed || m.downloaded,
                    2 => m.outdated,
                    _ => true,
                };
                let named = q.is_empty() || m.name.to_lowercase().contains(&q);
                (filtered && named).then_some(i)
            })
            .collect();
        match self.mod_sort {
            1 => indices.sort_by(|&a, &b| {
                self.mods[a]
                    .name
                    .to_lowercase()
                    .cmp(&self.mods[b].name.to_lowercase())
                    .then_with(|| a.cmp(&b))
            }),
            2 => indices.sort_by(|&a, &b| {
                self.mods[b]
                    .updated
                    .cmp(&self.mods[a].updated)
                    .then_with(|| self.mods[a].name.to_lowercase().cmp(&self.mods[b].name.to_lowercase()))
                    .then_with(|| a.cmp(&b))
            }),
            _ => {}
        }
        indices
    }

    /// Total list rows including the trailing "Loading more…" row.
    pub(super) fn list_rows(&self) -> usize {
        let n = if self.tab == 2 {
            self.filtered_mods().len()
        } else {
            0
        };
        n + usize::from(self.tab == 2 && self.loading_more)
    }

    pub(super) fn max_scroll(&self, total: usize, view_h: i32) -> i32 {
        (total as i32 * ROW_H - view_h.max(0)).max(0)
    }

    pub(super) fn clamp_scroll(&mut self, total: usize, view_h: i32) {
        // An empty list mid-load must not wipe a queued scroll offset
        // (e.g. the screenshot proof starts scrolled before rows arrive);
        // the next non-empty paint clamps again.
        if total == 0 {
            return;
        }
        self.scroll_px = self.scroll_px.clamp(0, self.max_scroll(total, view_h));
    }
}

impl AppState {
    /// Spawn a background job that posts WM_JOB_DONE to the window the
    /// moment it finishes, so the UI thread polls it at once instead of on
    /// the next 250 ms timer tick (the timer stays as a backstop).
    pub(super) fn push_job(&mut self, kind: super::library::JobKind, fill: impl FnOnce() -> Event + Send + 'static) {
        let hwnd = self.lib.hwnd;
        self.lib.jobs.push((kind, std::thread::spawn(move || {
            // A panicking worker must never wedge the UI: convert the panic
            // into an event and always wake the window.
            let event = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(fill)) {
                Ok(ev) => ev,
                Err(payload) => {
                    let message = payload
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panic".into());
                    Event::JobPanicked { kind, message }
                }
            };
            if hwnd != 0 {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as HWND, WM_JOB_DONE, 0, 0);
                }
            }
            event
        })));
    }

    /// True when another job of `kind` is still queued/running.
    pub(super) fn has_pending_kind(&self, kind: super::library::JobKind) -> bool {
        self.lib.jobs.iter().any(|(k, _)| *k == kind)
    }

    /// Total rows in the current long list (for clamping a scroll request).
    pub(super) fn list_total(&self) -> usize {
        match self.lib.tab {
            1 => filtered_servers(&self.lib, &self.choices()).len(),
            2 => self.lib.list_rows(),
            _ => 0,
        }
    }

    /// One viewport of rows, for PageUp/PageDown.
    pub(super) fn page_step(&self) -> i32 {
        (self.list_view_h() / ROW_H) * ROW_H
    }

    /// Logical list height for the current window size.
    pub(super) fn list_view_h(&self) -> i32 {
        super::list_view_height(self.view_h)
    }

    /// Set the pixel scroll offset, clamped to the list, then load more
    /// Workshop rows / visible thumbnails if the new position needs them.
    /// Returns true when the offset actually moved.
    pub(super) fn scroll_to(&mut self, target: i32) -> bool {
        let total = self.list_total();
        let vh = self.list_view_h();
        let clamped = target.clamp(0, self.lib.max_scroll(total, vh));
        if clamped == self.lib.scroll_px && self.lib.tab != 2 {
            return false;
        }
        let moved = clamped != self.lib.scroll_px;
        self.lib.scroll_px = clamped;
        self.maybe_load_more();
        if self.lib.tab == 2 {
            self.queue_mod_extras();
        }
        moved
    }

    pub(super) fn scroll_by(&mut self, delta: i32) -> bool {
        self.scroll_to(self.lib.scroll_px + delta)
    }

    /// Search text changed: back to the top of the list at once. Workshop
    /// (Steam) search is debounced — one request in flight, newest wins.
    pub(super) fn note_search_typed(&mut self) {
        self.lib.scroll_px = 0;
        self.lib.search_due = None;
        if self.lib.tab == 2 && !self.lib.local_only {
            self.lib.search_due =
                Some(std::time::Instant::now() + std::time::Duration::from_millis(400));
        }
    }

    /// Fire a debounced Workshop search whose pause elapsed. While a
    /// request is in flight the search waits (workshop_pending) instead of
    /// overlapping it. Returns true when it started a load.
    pub(super) fn check_search_debounce(&mut self) -> bool {
        let Some(due) = self.lib.search_due else { return false };
        if std::time::Instant::now() < due || self.lib.tab != 2 || self.lib.local_only {
            return false;
        }
        self.lib.search_due = None;
        if self.lib.loading || self.lib.loading_more {
            self.lib.workshop_pending = true;
            return false;
        }
        self.lib.scroll_px = 0;
        self.load_browser();
        true
    }

    pub(super) fn append_mods(&mut self, batch: Vec<Mod>) {
        for m in batch {
            if !self.lib.mods.iter().any(|x| x.id == m.id) {
                self.lib.mods.push(m);
            }
        }
    }

    /// Fetch the next Steam batch when the viewport is within 8 rows of the
    /// loaded end. Appends never reset scroll. Returns true if a fetch (or a
    /// cache append) started.
    pub(super) fn maybe_load_more(&mut self) -> bool {
        if self.lib.tab != 2
            || self.lib.local_only
            || self.lib.loading
            || self.lib.loading_more
            || !self.lib.more
            || self.lib.mods.is_empty()
            || self.lib.mod_steam_page == 0
        {
            return false;
        }
        let last_visible = ((self.lib.scroll_px.max(0) + self.list_view_h()) / ROW_H) as usize;
        if last_visible + 8 < self.lib.mods.len() {
            return false;
        }
        let next = self.lib.mod_steam_page + 1;
        let query = self.lib.mod_query.clone();
        let key: ModPageKey = (false, query.clone(), next);
        if let Some((batch, total)) = self.lib.mod_cache.get(&key).cloned() {
            let batch_len = batch.len();
            self.append_mods(batch);
            self.lib.mod_steam_page = next;
            self.lib.mod_total = total;
            self.lib.more = mods_more(self.lib.mods.len(), total, batch_len);
            self.queue_mod_extras();
            // A cached short tail can still leave the end in view.
            return self.maybe_load_more();
        }
        let game = self.status.game_dir.clone();
        let steam = self.status.steam_root.clone();
        let generation = self.lib.generation;
        self.lib.loading_more = true;
        self.push_job(super::library::JobKind::ModSearch, move || {
            let local = crate::workshop::inventory(game.as_deref(), steam.as_deref());
            Event::Mods(generation, key, crate::workshop::browse_steam(local, &query, next as u32))
        });
        true
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn mod_row(id: u64, name: &str, subs: u64, updated: u64, installed: bool, downloaded: bool, outdated: bool) -> Mod {
        Mod {
            id,
            name: name.into(),
            subscribers: subs,
            updated,
            installed,
            downloaded,
            outdated,
            ..Default::default()
        }
    }

    fn sample_lib() -> Library {
        let mut lib = Library::default();
        lib.tab = 2;
        lib.local_only = true;
        lib.mods = vec![
            mod_row(1, "Zeta Towers", 900, 100, true, true, false),
            mod_row(2, "alpha tools", 50, 300, false, true, true),
            mod_row(3, "Mid Pack", 500, 200, false, false, false),
            mod_row(4, "Beta Build", 10, 50, true, false, true),
        ];
        lib
    }

    #[test]
    fn mod_filter_all_installed_updates() {
        let mut lib = sample_lib();
        lib.mod_filter = 0;
        assert_eq!(lib.filtered_mods(), vec![0, 1, 2, 3]);
        lib.mod_filter = 1; // Installed = installed || downloaded
        assert_eq!(lib.filtered_mods(), vec![0, 1, 3]);
        lib.mod_filter = 2; // Updates = outdated
        assert_eq!(lib.filtered_mods(), vec![1, 3]);
        // Filters compose with the instant My-mods search…
        lib.mod_filter = 0;
        lib.search = "beta".into();
        assert_eq!(lib.filtered_mods(), vec![3]);
        // …and with Workshop mode (pills still filter loaded rows).
        lib.local_only = false;
        lib.search.clear();
        lib.mod_filter = 2;
        assert_eq!(lib.filtered_mods(), vec![1, 3]);
    }

    #[test]
    fn mod_sort_popular_name_updated() {
        let mut lib = sample_lib();
        lib.mod_sort = 0; // Popular keeps load order (Steam/local already popular-ordered)
        assert_eq!(lib.filtered_mods(), vec![0, 1, 2, 3]);
        lib.mod_sort = 1; // Name ↑
        assert_eq!(lib.filtered_mods(), vec![1, 3, 2, 0]);
        lib.mod_sort = 2; // Updated ↓
        assert_eq!(lib.filtered_mods(), vec![1, 2, 0, 3]);
    }

    fn info(origin: bool) -> crate::server_info::Info {
        crate::server_info::Info {
            map: String::new(),
            players: 1,
            max: 10,
            ping: 42,
            locked: false,
            origin: origin.then(|| {
                ark_contracts::stream_origin::StreamOriginAdvertisement::new(
                    "https://origin.example.test",
                    7,
                    &["zstd"],
                    true,
                )
                .unwrap()
            }),
            mods: Vec::new(),
            friends_list: None,
        }
    }

    #[test]
    fn server_filter_all_tiny_openark() {
        let rows = launcher::cluster();
        let mut lib = Library::default();
        // Row 0: Tiny only. Row 1: OpenARK cluster. (cluster()[0..2] are cluster servers;
        // give only row 0 a Tiny origin so the filters differ.)
        lib.info.insert(rows[0].key(), info(true));
        lib.info.insert(rows[1].key(), info(false));
        lib.server_filter = 0;
        assert!(filtered_servers(&lib, &rows).contains(&1));
        lib.server_filter = 1; // Tiny
        assert_eq!(filtered_servers(&lib, &rows), vec![0]);
        lib.server_filter = 2; // OpenARK = cluster servers
        let openark = filtered_servers(&lib, &rows);
        assert!(openark.contains(&0) && openark.contains(&1));
        assert!(rows.iter().enumerate().all(|(i, r)| !openark.contains(&i) || r.is_cluster()));
        // Legacy tiny_only toggle still maps onto the Tiny pill.
        lib.server_filter = 0;
        lib.tiny_only = true;
        assert_eq!(filtered_servers(&lib, &rows), vec![0]);
    }
}
