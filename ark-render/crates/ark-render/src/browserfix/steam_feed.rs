//! Dual pinned-host query (Fix 9) and scroll-paced Steam server query throttling (Fix 10).
use super::*;

pub(super) static FS_CREATE_QUERY_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static FS_PARSE_RESULT: AtomicUsize = AtomicUsize::new(0);
pub(super) static PINNED_HOST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
/// Ms (diag clock) when the current Join ARK search started; 0 once our first row is shown.
pub(super) static SEARCH_START_MS: AtomicU64 = AtomicU64::new(0);
/// Ms (diag clock) when the Steam query of the current search was sent.
pub(super) static SEARCH_QUERY_MS: AtomicU64 = AtomicU64::new(0);
/// The search box text when the current search started; Steam's master narrows by it.
pub(super) static SEARCH_NAME: Mutex<String> = Mutex::new(String::new());
/// The trimmed `name_match` term sent to Steam for the active internet query (empty if unfiltered).
pub(super) static QUERY_NAME_FILTER: Mutex<String> = Mutex::new(String::new());
/// Whether the search box currently has non-empty text (updated on the game thread).
pub(super) static SEARCH_HAS_TEXT: AtomicBool = AtomicBool::new(false);
/// Our servers' rules queries still in the task's PendingSearchResults.
pub(super) static PIN_PENDING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Servers already handed to `ParseSearchResult` for one search task, keyed by
/// `(ip, query_port)` from `gameserveritem_t.m_NetAdr` (`GSI_IP`/`GSI_QUERY_PORT`).
///
/// Stage 138 crash: stock `RequestInternetServerList` and our `PIN_QUERY` run
/// concurrently for the same task and both used to parse the same server, inserting
/// two `FPendingSearchResultSteam` with one `ServerId`. UE4 `RemoveSelf` frees the
/// first match by `ServerId` without `CancelServerQuery` on the other, so Steam's
/// later `RulesResponded` dereferenced freed memory (`steamclient64.dll+0x18a3d9`).
/// Claiming each endpoint exactly once per task keeps one pending object (and one
/// live rules query) per server.
#[derive(Default)]
pub(super) struct SeenServers {
    pub(super) task: usize,
    pub(super) endpoints: HashSet<(u32, u16)>,
    pub(super) deduped: u64,
}
pub(super) static SEEN_SERVERS: std::sync::LazyLock<Mutex<SeenServers>> =
    std::sync::LazyLock::new(|| Mutex::new(SeenServers::default()));

/// Pure dedup claim: `true` only the first time `(ip, query_port)` is seen for
/// `task`; `false` for any duplicate. A new task resets the set (callbacks for an
/// old task cannot poison the new search, and refresh starts clean). Task 0 is
/// untracked: always allow, never record.
pub(crate) fn claim_server_for_task(seen: &mut SeenServers, task: usize, ip: u32, query_port: u16) -> bool {
    if task == 0 {
        return true;
    }
    if seen.task != task {
        seen.task = task;
        seen.endpoints.clear();
        seen.deduped = 0;
    }
    if seen.endpoints.insert((ip, query_port)) {
        true
    } else {
        seen.deduped = seen.deduped.saturating_add(1);
        false
    }
}

/// Claims via the global set; returns `(claimed, deduped_count_for_this_task)`.
pub(super) fn claim_seen_server(task: usize, ip: u32, query_port: u16) -> (bool, u64) {
    let mut seen = SEEN_SERVERS.lock().unwrap_or_else(|e| e.into_inner());
    let claimed = claim_server_for_task(&mut seen, task, ip, query_port);
    (claimed, seen.deduped)
}

/// Starts dedup tracking for a new search task (called from `CreateQuery`).
pub(super) fn reset_seen_servers(task: usize) {
    let mut seen = SEEN_SERVERS.lock().unwrap_or_else(|e| e.into_inner());
    seen.task = task;
    seen.endpoints.clear();
    seen.deduped = 0;
}

/// Stops dedup tracking (session reset / non-internet query): nothing is tracked,
/// so stock callbacks for untracked tasks always fall through to the original.
pub(super) fn clear_seen_servers() {
    let mut seen = SEEN_SERVERS.lock().unwrap_or_else(|e| e.into_inner());
    *seen = SeenServers::default();
}

/// Maximum concurrent `RefreshServer` probes in flight at any moment (prevents router NAT/UDP flood).
pub(crate) const MAX_IN_FLIGHT: usize = 48;
/// Maximum `RefreshServer` probes queued in a single `Tick` wave.
pub(crate) const MAX_ASK_BATCH: usize = 24;
/// Pause Steam's unthrottled initial broadcast once this many servers answer, even on low/zero-match filters,
/// then continue via our strictly bounded `MAX_IN_FLIGHT` paced loop.
pub(crate) const INITIAL_PROBE_CAP: usize = 96;
/// Evict an `in_flight` server if Steam drops both `ServerResponded` and `ServerFailedToRespond`.
pub(crate) const IN_FLIGHT_TIMEOUT_MS: u64 = 10_000;
/// Minimum cooldown between paced single-host pinned retries when a map was mid-boot.
pub(crate) const PIN_RETRY_COOLDOWN_MS: u64 = 5_000;
/// Maximum automatic single-host pinned retries per search.
pub(crate) const MAX_PIN_RETRIES: u8 = 3;

pub(super) unsafe fn fs_pending(task: usize) -> &'static [usize] {
    let arr = unsafe { &*((task + FS_PENDING) as *const RawTArray) };
    if arr.data.is_null() || arr.num <= 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(arr.data as *const usize, arr.num as usize) }
}

/// Steam's `name_match` value for search box text: `*text*`, without the master's separators.
pub(crate) fn name_match_value(text: &str) -> Option<String> {
    let clean: String = text.trim().chars().filter(|&c| c != '\\' && c != '*' && !c.is_control()).collect();
    (!clean.is_empty()).then(|| format!("*{}*", clean.chars().take(MM_KV_LEN - 3).collect::<String>()))
}

/// Builds `[gameaddr=<host>, ...base_filters]` in Steam's `MatchMakingKeyValuePair_t` wire layout.
pub(crate) fn build_pin_filters(host: &str, base_filters: &[u8]) -> (Vec<u8>, u32) {
    let kv_bytes = 2 * MM_KV_LEN;
    let base_pairs = base_filters.len() / kv_bytes;
    let total_pairs = base_pairs + 1;
    let mut filters = vec![0u8; total_pairs * kv_bytes];
    filters[..8].copy_from_slice(b"gameaddr");
    let host_bytes = host.as_bytes();
    let copy_len = host_bytes.len().min(MM_KV_LEN - 1);
    filters[MM_KV_LEN..MM_KV_LEN + copy_len].copy_from_slice(&host_bytes[..copy_len]);
    if base_pairs > 0 {
        filters[kv_bytes..].copy_from_slice(&base_filters[..base_pairs * kv_bytes]);
    }
    (filters, total_pairs as u32)
}

pub(super) fn pinned_host() -> Option<&'static str> {
    PINNED_HOST.get().and_then(|h| h.as_deref())
}

#[derive(Clone, Copy)]
pub(super) struct PinQuery {
    pub(super) task: usize,
    pub(super) mms: usize,
    pub(super) req: usize,
    pub(super) app_id: u32,
    pub(super) started_ms: u64,
    pub(super) answered: u32,
    pub(super) done: bool,
}
pub(super) static PIN_QUERY: Mutex<Option<PinQuery>> = Mutex::new(None);

pub(super) type ListCallback = unsafe extern "system" fn(*const c_void, *mut c_void, i32);
/// An `ISteamMatchmakingServerListResponse`: ServerResponded, ServerFailedToRespond, RefreshComplete.
#[repr(C)]
pub(super) struct ListResponse {
    pub(super) vt: &'static [ListCallback; 3],
}
pub(super) static PIN_RESPONSE_VT: [ListCallback; 3] = [pin_server_responded, pin_server_failed, pin_refresh_complete];
pub(super) static PIN_RESPONSE: ListResponse = ListResponse { vt: &PIN_RESPONSE_VT };

pub(super) unsafe fn mms_fn(mms: usize, slot: usize) -> usize {
    unsafe { *((*(mms as *const usize)) as *const usize).byte_add(slot) }
}

/// `ISteamMatchmakingServers::GetServerDetails` (shared by pinned + stock dedup;
/// one transmute serves both callers so the file's transmute budget does not grow).
pub(super) unsafe fn server_details_item(mms: usize, req: usize, server: i32) -> *const u8 {
    let details: unsafe extern "system" fn(usize, usize, i32) -> *const u8 =
        unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_DETAILS)) };
    unsafe { details(mms, req, server) }
}

/// `(ip, query_port)` of a `gameserveritem_t` (`m_NetAdr` at its head).
pub(super) unsafe fn server_endpoint(item: *const u8) -> (u32, u16) {
    unsafe { (*item.add(GSI_IP).cast::<u32>(), *item.add(GSI_QUERY_PORT).cast::<u16>()) }
}

/// The task's `ISteamMatchmakingServers` (`task + FS_MM_SERVERS`).
pub(super) unsafe fn task_mms(task: usize) -> usize {
    unsafe { *((task + FS_MM_SERVERS) as *const usize) }
}

pub(super) unsafe extern "system" fn pin_server_responded(_this: *const c_void, req: *mut c_void, server: i32) {
    let Some(q) = *PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    let parse = FS_PARSE_RESULT.load(Ordering::Acquire);
    if q.req != req as usize || q.done || parse == 0 || unsafe { *((q.task + FS_IS_COMPLETE) as *const u8) } != 0 {
        return;
    }
    let item = unsafe { server_details_item(q.mms, req.expose_provenance(), server) };
    // The same checks the stock ServerResponded makes before parsing.
    if item.is_null()
        || unsafe { *item.add(GSI_DO_NOT_REFRESH) } != 0
        || unsafe { *(item.add(GSI_APP_ID) as *const u32) } != q.app_id
    {
        return;
    }
    // Dedup against the stock query (Stage 138): if stock already parsed this
    // server for this task, parsing again would insert a second
    // `FPendingSearchResultSteam` with the same ServerId and orphan its rules
    // query (freed without CancelServerQuery -> use-after-free in Steam).
    let (ip, query_port) = unsafe { server_endpoint(item) };
    let (claimed, deduped) = claim_seen_server(q.task, ip, query_port);
    if !claimed {
        if deduped == 1 {
            log_step("server_deduped", 0, &format!("task={:#x} pinned duplicate skipped", q.task));
        }
        return;
    }
    let parse: unsafe extern "system" fn(usize, *const u8) = unsafe { std::mem::transmute(parse) };
    let before = unsafe { fs_pending(q.task) }.len();
    unsafe { parse(q.task, item) };
    let after = unsafe { fs_pending(q.task) };
    if after.len() > before {
        PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(after[after.len() - 1]);
    }
    if let Some(cur) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        if cur.req == req as usize {
            cur.answered += 1;
        }
    }
    if let Some(f) = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_mut().filter(|f| f.task == q.task) {
        f.pin_answered_total = f.pin_answered_total.saturating_add(1);
    }
}

pub(super) unsafe extern "system" fn pin_server_failed(_this: *const c_void, _req: *mut c_void, _server: i32) {}

pub(super) unsafe extern "system" fn pin_refresh_complete(_this: *const c_void, req: *mut c_void, _response: i32) {
    let mut completed_task = 0usize;
    let mut answered = 0u32;
    if let Some(q) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        if q.req == req as usize {
            q.done = true;
            completed_task = q.task;
            answered = q.answered;
            // Released from the task's next Tick, outside Steam's callback.
        }
    }
    if completed_task != 0 {
        let now_ms = crate::diag::elapsed_ms();
        if let Some(f) = FEED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .filter(|f| f.task == completed_task)
        {
            f.pin_answered_total = f.pin_answered_total.max(answered);
            f.last_pin_done_ms = now_ms;
        }
    }
}

/// Cancels (if still running) and frees our host query.
pub(super) unsafe fn release_pin_query(q: &PinQuery) {
    let release: unsafe extern "system" fn(usize, usize) = unsafe { std::mem::transmute(mms_fn(q.mms, MMS_VT_RELEASE)) };
    if !q.done {
        let cancel: unsafe extern "system" fn(usize, usize) = unsafe { std::mem::transmute(mms_fn(q.mms, MMS_VT_CANCEL)) };
        unsafe { cancel(q.mms, q.req) };
    }
    unsafe { release(q.mms, q.req) };
    let ms = crate::diag::elapsed_ms().saturating_sub(q.started_ms);
    let state = if q.done { "answered" } else { "cancelled" };
    log_step("pinned_query", ms * 1000, &format!("{state}: {} servers", q.answered));
}

/// Starts a single-host Steam master query for `PINNED_HOST` using `filters` (`filter_count` pairs).
pub(super) unsafe fn start_pin_query(
    task: usize,
    mms: usize,
    app_id: u32,
    mut filters: Vec<u8>,
    filter_count: u32,
    reason: &str,
) -> bool {
    if mms == 0 || filters.is_empty() || filter_count == 0 {
        return false;
    }
    if let Some(old) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).take() {
        unsafe { release_pin_query(&old) };
    }
    let mut list = filters.as_mut_ptr();
    let request: unsafe extern "system" fn(usize, u32, *mut *mut u8, u32, *const ListResponse) -> usize =
        unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_REQUEST_INTERNET)) };
    let req = unsafe { request(mms, app_id, &mut list, filter_count, &PIN_RESPONSE) };
    if req != 0 {
        *PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()) = Some(PinQuery {
            task,
            mms,
            req,
            app_id,
            started_ms: crate::diag::elapsed_ms(),
            answered: 0,
            done: false,
        });
    }
    let host = pinned_host().unwrap_or("none");
    log_step(reason, 0, &format!("host={host} filters={filter_count} req={}", req != 0));
    req != 0
}

pub(super) unsafe extern "system" fn hook_fs_create_query(task: usize, out_filters: *mut *mut u8, out_num: *mut i32) {
    let orig: unsafe extern "system" fn(usize, *mut *mut u8, *mut i32) =
        unsafe { std::mem::transmute(FS_CREATE_QUERY_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(task, out_filters, out_num) };
    PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
    // Every new search starts with an empty dedup set for its task (Stage 138).
    reset_seen_servers(task);
    // Only the internet list; history, favorites, friends, LAN and direct-join queries stay stock.
    if !ENABLED.load(Ordering::Relaxed) || unsafe { *((task + FS_QUERY_FLAGS) as *const [u8; 5]) } != [0; 5] {
        // Untracked query type: stock callbacks must not dedup against a stale set.
        clear_seen_servers();
        *FEED.lock().unwrap_or_else(|e| e.into_inner()) = None;
        QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(old) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).take() {
            unsafe { release_pin_query(&old) };
        }
        return;
    }
    let now_ms = crate::diag::elapsed_ms();
    SEARCH_QUERY_MS.store(now_ms, Ordering::Relaxed);

    // Snapshot the stock filter buffer BEFORE adding `name_match`, so our single-host pinned
    // query always fetches our cluster's ~6 servers (local filtering handles search_text, and
    // editing/clearing the search box finds other cluster maps instantaneously).
    let base_n = unsafe { (*out_num).max(0) } as usize;
    let base_ptr = unsafe { *out_filters };
    let base_filters: Vec<u8> = if base_n > 0 && !base_ptr.is_null() {
        unsafe { std::slice::from_raw_parts(base_ptr, base_n * 2 * MM_KV_LEN) }.to_vec()
    } else {
        Vec::new()
    };

    // Enter in the search box asks the master for that name, so a server far down the
    // unqueried part of the list is found without scrolling to it.
    let raw_search = SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
    let name = name_match_value(&raw_search);
    if let Some(name) = name.as_deref() {
        let n = unsafe { (*out_num).max(0) } as usize;
        let grown = unsafe { fmemory_malloc((n + 1) * 2 * MM_KV_LEN) } as *mut u8;
        if !grown.is_null() {
            unsafe {
                std::ptr::write_bytes(grown, 0, 2 * MM_KV_LEN);
                std::ptr::copy_nonoverlapping(b"name_match".as_ptr(), grown, 10);
                std::ptr::copy_nonoverlapping(name.as_ptr(), grown.add(MM_KV_LEN), name.len());
                let old = *out_filters;
                if n > 0 && !old.is_null() {
                    std::ptr::copy_nonoverlapping(old, grown.add(2 * MM_KV_LEN), n * 2 * MM_KV_LEN);
                }
                if !old.is_null() {
                    fmemory_free(old.cast());
                }
                *out_filters = grown;
                *out_num = (n + 1) as i32;
            }
            *QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()) = raw_search;
            log_step("search_name", 0, &format!("name_match={name}"));
        } else {
            QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    } else {
        QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    let mms = unsafe { task_mms(task) };
    let oss = unsafe { *((task + FS_SUBSYSTEM) as *const usize) };
    let app_id = if oss != 0 {
        unsafe { *((oss + OSS_STEAM_APP_ID) as *const u32) }
    } else {
        0
    };
    let (pin_filters, pin_filter_count) = match pinned_host() {
        Some(host) if mms != 0 && oss != 0 => build_pin_filters(host, &base_filters),
        _ => (Vec::new(), 0),
    };

    // Fed on demand only when a list is open to say what it shows.
    let fed = FS_RESPONDED_ORIG.load(Ordering::Acquire) != 0 && ACTIVE_UI.load(Ordering::Acquire) != 0;
    *FEED.lock().unwrap_or_else(|e| e.into_inner()) = fed.then(|| Feed {
        task,
        mms,
        app_id,
        pin_filters: pin_filters.clone(),
        pin_filter_count,
        last_pin_done_ms: now_ms,
        ..Feed::default()
    });

    if !pin_filters.is_empty() && pin_filter_count > 0 {
        unsafe { start_pin_query(task, mms, app_id, pin_filters, pin_filter_count, "pinned_query_start") };
    }
}

// ---------------------------------------------------------------------------
// Fix 10: ask Steam only about the servers the list shows. Stock, the master's whole list
// (~5,000 ARK servers) is pinged at once and every answer becomes a row. Here the query is
// paused (`CancelQuery`, the request and its list kept) once a screen more than the player
// sees is in (or after `INITIAL_PROBE_CAP` servers answer on filtered searches), and
// `RefreshServer` asks the next unasked servers in strictly bounded batches (`MAX_ASK_BATCH`,
// `MAX_IN_FLIGHT`) so a zero-match search never floods thousands of UDP packets at once.
// ---------------------------------------------------------------------------
/// The list the player has open (set by its search, cleared when it closes).
pub(super) static ACTIVE_UI: AtomicUsize = AtomicUsize::new(0);
/// Raw search results the list has taken in, servers it lists, and servers it wants
/// (built rows and a screen more); written on the game thread, read by the search.
pub(super) static LIST_SEEN: AtomicUsize = AtomicUsize::new(0);
pub(super) static LIST_SHOWN: AtomicUsize = AtomicUsize::new(0);
pub(super) static LIST_WANT: AtomicUsize = AtomicUsize::new(3 * FIRST_SCREEN_ROWS);
/// Times the search paused; the game thread sorts the list and unlocks Refresh once per pause.
pub(super) static LIST_PAUSES: AtomicU32 = AtomicU32::new(0);
pub(super) static LIST_PAUSES_SORTED: AtomicU32 = AtomicU32::new(0);
pub(super) static FS_RESPONDED_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static FS_FAILED_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Whether the active internet Steam feed is paused and waiting on scroll/filter demand.
pub(crate) fn feed_is_paused() -> bool {
    FEED.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|f| f.paused)
}

/// The internet search being fed on demand.
#[derive(Default)]
pub(super) struct Feed {
    pub(super) task: usize,
    pub(super) mms: usize,
    pub(super) req: usize,
    pub(super) app_id: u32,
    pub(super) paused: bool,
    /// Every server on the master's list has been asked.
    pub(super) exhausted: bool,
    /// Servers (by list index) that answered or failed to.
    pub(super) answered: Vec<bool>,
    /// Servers currently queried via `RefreshServer` -> timestamp (`diag::elapsed_ms`) asked.
    pub(super) in_flight: HashMap<i32, u64>,
    pub(super) answered_n: usize,
    /// First list index not yet looked at for asking.
    pub(super) cursor: usize,
    pub(super) asked: usize,
    /// Cached `[gameaddr=<host>, ...stock]` filters for clean paced pinned retries.
    pub(super) pin_filters: Vec<u8>,
    pub(super) pin_filter_count: u32,
    pub(super) pin_answered_total: u32,
    pub(super) pin_retries: u8,
    pub(super) last_pin_done_ms: u64,
}
pub(super) static FEED: Mutex<Option<Feed>> = Mutex::new(None);

/// Servers the list will show once what is in flight lands: `raw` results (and `pending`
/// rules queries) at the rate results have been shown, `asking` servers at the rate asked
/// servers have been (dead servers included, which take ~2 s to time out).
pub(crate) fn expected_shown(shown: usize, seen: usize, raw: usize, pending: usize, asking: usize, answered: usize) -> f64 {
    shown as f64
        + (raw.saturating_sub(seen) + pending) as f64 * pass_rate(shown, seen)
        + asking as f64 * pass_rate(shown, answered)
}

/// Share of results the list shows (filters, duplicates); never 0, so asking goes on.
pub(crate) fn pass_rate(shown: usize, seen: usize) -> f64 {
    (shown as f64 + 1.0) / (seen as f64 + 1.0)
}

/// Pure-Rust inputs for one tick of the paced feed state machine.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FeedInputs {
    pub shown: usize,
    pub seen: usize,
    pub want: usize,
    pub raw: usize,
    pub pending: usize,
    pub listed: usize,
    pub ours_waiting: bool,
    pub stock_done: bool,
    pub pin_query_active: bool,
    pub has_pinned_host: bool,
    pub search_has_text: bool,
    pub now_ms: u64,
}

/// Pure-Rust decision emitted by [`Feed::plan_action`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FeedAction {
    Wait,
    Pause,
    Ask(Vec<i32>),
    RetryPinned,
    Exhausted,
}

impl Feed {
    pub(crate) fn note_server_answer(&mut self, server: i32) {
        if server < 0 {
            return;
        }
        let i = server as usize;
        if self.answered.len() <= i {
            self.answered.resize(i + 1, false);
        }
        if !self.answered[i] {
            self.answered[i] = true;
            self.answered_n += 1;
        }
        self.in_flight.remove(&server);
    }

    pub(crate) fn evict_timed_out_in_flight(&mut self, now_ms: u64) -> usize {
        let mut expired = Vec::new();
        for (&srv, &asked_ms) in &self.in_flight {
            if now_ms.saturating_sub(asked_ms) >= IN_FLIGHT_TIMEOUT_MS {
                expired.push(srv);
            }
        }
        let count = expired.len();
        for srv in expired {
            self.note_server_answer(srv);
        }
        count
    }

    /// Computes the next bounded action for this feed without touching Steam or UE4 memory.
    pub(crate) fn plan_action(&mut self, inp: FeedInputs) -> FeedAction {
        self.evict_timed_out_in_flight(inp.now_ms);

        let expect = expected_shown(
            inp.shown,
            inp.seen,
            inp.raw,
            inp.pending,
            self.in_flight.len(),
            self.answered_n,
        );

        if !self.paused {
            // Steam finished on its own (a short list, or a name search): nothing to pause.
            if inp.ours_waiting || inp.stock_done {
                return FeedAction::Wait;
            }
            if expect >= inp.want as f64 || self.answered_n >= INITIAL_PROBE_CAP {
                self.paused = true;
                return FeedAction::Pause;
            }
            return FeedAction::Wait;
        }

        // If the user is searching by text and our pinned cluster hasn't answered yet
        // (e.g. a map was mid-boot when the browser opened), cleanly re-query ONLY our host
        // on a cooldown instead of flooding thousands of random internet servers.
        if inp.has_pinned_host
            && inp.search_has_text
            && self.pin_answered_total == 0
            && !inp.pin_query_active
            && self.pin_retries < MAX_PIN_RETRIES
            && !self.pin_filters.is_empty()
            && self.pin_filter_count > 0
            && inp.now_ms.saturating_sub(self.last_pin_done_ms) >= PIN_RETRY_COOLDOWN_MS
        {
            self.pin_retries += 1;
            self.last_pin_done_ms = inp.now_ms;
            return FeedAction::RetryPinned;
        }

        if self.exhausted {
            return FeedAction::Wait;
        }

        // Servers still being asked count for what they are likely to add, so a scroll never
        // waits on the dead ones timing out.
        if expect >= inp.want as f64 {
            return FeedAction::Wait;
        }

        // Strictly cap both total concurrent probes and single-tick burst size so a low-match
        // or zero-match search can NEVER queue thousands of `RefreshServer` UDP probes at once.
        let room = MAX_IN_FLIGHT.saturating_sub(self.in_flight.len());
        if room == 0 {
            return FeedAction::Wait;
        }
        let raw_need = ((inp.want as f64 - expect) / pass_rate(inp.shown, self.answered_n)).ceil();
        let need = if raw_need.is_finite() && raw_need > 0.0 {
            (raw_need as usize).clamp(1, MAX_ASK_BATCH).min(room)
        } else {
            return FeedAction::Wait;
        };

        let mut servers = Vec::with_capacity(need.min(inp.listed));
        while servers.len() < need && self.cursor < inp.listed {
            let i = self.cursor;
            self.cursor += 1;
            let srv = i as i32;
            if !self.answered.get(i).copied().unwrap_or(false) && !self.in_flight.contains_key(&srv) {
                servers.push(srv);
            }
        }
        if servers.is_empty() {
            if !self.in_flight.is_empty() {
                return FeedAction::Wait;
            }
            self.exhausted = true;
            return FeedAction::Exhausted;
        }
        self.asked += servers.len();
        for &srv in &servers {
            self.in_flight.insert(srv, inp.now_ms);
        }
        FeedAction::Ask(servers)
    }
}

pub(super) fn note_answer(iface: usize, req: usize, server: i32) {
    let mut g = FEED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = g.as_mut().filter(|f| f.task + FS_RESPONSE == iface && (f.req == 0 || f.req == req)) {
        f.note_server_answer(server);
    }
}

pub(super) unsafe extern "system" fn hook_fs_responded(iface: usize, req: usize, server: i32) {
    // Accounting first, always, so feed pacing stays exact even for a deduped answer.
    note_answer(iface, req, server);
    // Dedup against our pinned query (Stage 138). Only for the internet task
    // tracked by `hook_fs_create_query` (`SEEN_SERVERS.task`): other query types
    // and untracked tasks fall through untouched. Any null (task/mms/item/skipped
    // details) fails safe to the original stock callback.
    let task = iface.wrapping_sub(FS_RESPONSE);
    let tracked = task != 0
        && SEEN_SERVERS.lock().unwrap_or_else(|e| e.into_inner()).task == task;
    if tracked {
        let mms = unsafe { task_mms(task) };
        if mms != 0 {
            let item = unsafe { server_details_item(mms, req, server) };
            if !item.is_null() {
                let (ip, query_port) = unsafe { server_endpoint(item) };
                let (claimed, deduped) = claim_seen_server(task, ip, query_port);
                if !claimed {
                    if deduped == 1 {
                        log_step("server_deduped", 0, &format!("task={task:#x} stock duplicate skipped"));
                    }
                    // Do NOT call orig: it would ParseSearchResult a second time,
                    // inserting a duplicate FPendingSearchResultSteam whose rules
                    // query Steam then answers into freed memory.
                    return;
                }
            }
        }
    }
    let orig: unsafe extern "system" fn(usize, usize, i32) = unsafe { std::mem::transmute(FS_RESPONDED_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(iface, req, server) };
}

pub(super) unsafe extern "system" fn hook_fs_failed(iface: usize, req: usize, server: i32) {
    note_answer(iface, req, server);
    let orig: unsafe extern "system" fn(usize, usize, i32) = unsafe { std::mem::transmute(FS_FAILED_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(iface, req, server) };
}

pub(super) enum FeedStep {
    Wait,
    Pause { mms: usize, req: usize },
    Ask { mms: usize, req: usize, servers: Vec<i32> },
    RetryPinned { task: usize, mms: usize, app_id: u32, filters: Vec<u8>, filter_count: u32, attempt: u8 },
}

/// What the fed search does after this Tick. Steam is called by the caller, outside the lock.
pub(super) unsafe fn feed_step(f: &mut Feed, task: usize, ours_waiting: bool, pin_query_active: bool) -> FeedStep {
    if f.req == 0 {
        f.req = unsafe { *((task + FS_REQUEST) as *const usize) };
    }
    let settings = unsafe { *((task + FS_SEARCH_SETTINGS) as *const usize) };
    if f.req == 0 || f.mms == 0 || settings == 0 {
        return FeedStep::Wait;
    }
    let raw = unsafe { (*((settings + SEARCH_SETTINGS_RESULTS_OFF) as *const RawTArray)).num.max(0) } as usize;
    let (shown, seen, want) = (
        LIST_SHOWN.load(Ordering::Relaxed),
        LIST_SEEN.load(Ordering::Relaxed),
        LIST_WANT.load(Ordering::Relaxed),
    );
    let pending = unsafe { fs_pending(task) }.len();
    let stock_done = unsafe { *((task + FS_REFRESH_DONE) as *const u8) } != 0;
    let listed = if f.paused && !f.exhausted {
        let count: unsafe extern "system" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(mms_fn(f.mms, MMS_VT_COUNT)) };
        unsafe { count(f.mms, f.req) }.max(0) as usize
    } else {
        0
    };
    let inp = FeedInputs {
        shown,
        seen,
        want,
        raw,
        pending,
        listed,
        ours_waiting,
        stock_done,
        pin_query_active,
        has_pinned_host: pinned_host().is_some(),
        search_has_text: SEARCH_HAS_TEXT.load(Ordering::Relaxed),
        now_ms: crate::diag::elapsed_ms(),
    };
    match f.plan_action(inp) {
        FeedAction::Wait => FeedStep::Wait,
        FeedAction::Pause => FeedStep::Pause { mms: f.mms, req: f.req },
        FeedAction::Ask(servers) => FeedStep::Ask { mms: f.mms, req: f.req, servers },
        FeedAction::RetryPinned => FeedStep::RetryPinned {
            task: f.task,
            mms: f.mms,
            app_id: f.app_id,
            filters: f.pin_filters.clone(),
            filter_count: f.pin_filter_count,
            attempt: f.pin_retries,
        },
        FeedAction::Exhausted => {
            log_step("list_all_asked", 0, &format!("listed={listed} asked_on_scroll={}", f.asked));
            FeedStep::Wait
        }
    }
}

pub(super) unsafe extern "system" fn hook_fs_tick(task: usize) {
    let orig: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(FS_TICK_ORIG.load(Ordering::Acquire)) };
    let ui_closed = ACTIVE_UI.load(Ordering::Acquire) == 0;
    let pin_active_pre = PIN_QUERY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|q| q.task == task && !q.done);

    // Stage 138 audit: nothing here frees an `FPendingSearchResultSteam` directly.
    // The only free path is stock Tick below: on completion/close it calls
    // `CancelServerQuery` on every remaining pending item (`0x3a82951` -> `0x3a82a65`)
    // before `RemoveSelf`. `FeedStep::Pause` only `CancelQuery`s the server-list
    // request (list kept for RefreshServer; pending rules queries stay owned by the
    // task), and `release_pin_query` only cancels/releases our Steam list request
    // handle. With dedup above there is exactly one pending object per endpoint,
    // so RemoveSelf-by-ServerId can no longer free the wrong one.
    if let Some(f) = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|f| f.task == task && f.paused) {
        unsafe {
            if ui_closed {
                // Browser closed while paused: let the task complete and free its Steam handle.
                *((task + FS_REFRESH_DONE) as *mut u8) = 1;
            } else {
                // A paused search is waiting for the player, not for Steam: it must not time out,
                // and the RefreshComplete that cancelling sends must not end it while servers are unasked.
                *((task + FS_ELAPSED) as *mut f32) = 0.0;
                *((task + FS_REFRESH_DONE) as *mut u8) = (f.exhausted && f.in_flight.is_empty() && !pin_active_pre) as u8;
            }
        }
    }
    unsafe { orig(task) };
    let complete = unsafe { *((task + FS_IS_COMPLETE) as *const u8) } != 0;
    let pin_query_active = !complete
        && !ui_closed
        && PIN_QUERY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|q| q.task == task && !q.done);
    // The task ends once complete (and then cancels Steam's queries); never pause it before
    // our own servers have come through.
    let ours_waiting = !complete
        && !ui_closed
        && (pin_query_active || {
            let pending = unsafe { fs_pending(task) };
            let mut ours = PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            ours.retain(|p| pending.contains(p));
            !ours.is_empty()
        });
    let step = {
        let mut g = FEED.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_mut().filter(|f| f.task == task) {
            Some(f) if complete => {
                let settings = unsafe { *((task + FS_SEARCH_SETTINGS) as *const usize) };
                let found = if settings != 0 {
                    unsafe { (*((settings + SEARCH_SETTINGS_RESULTS_OFF) as *const RawTArray)).num }
                } else {
                    0
                };
                let ms = crate::diag::elapsed_ms().saturating_sub(SEARCH_QUERY_MS.load(Ordering::Relaxed));
                log_step("search_done", ms * 1000, &format!("servers={found} paused={} asked_on_scroll={}", f.paused, f.asked));
                *g = None;
                FeedStep::Wait
            }
            Some(_) if ui_closed => FeedStep::Wait,
            Some(f) => unsafe { feed_step(f, task, ours_waiting, pin_query_active) },
            None => FeedStep::Wait,
        }
    };
    match step {
        FeedStep::Wait => {}
        FeedStep::Pause { mms, req } => {
            let cancel: unsafe extern "system" fn(usize, usize) = unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_CANCEL)) };
            let count: unsafe extern "system" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_COUNT)) };
            unsafe { cancel(mms, req) };
            let listed = unsafe { count(mms, req) };
            let answered = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |f| f.answered_n);
            let ms = crate::diag::elapsed_ms().saturating_sub(SEARCH_QUERY_MS.load(Ordering::Relaxed));
            log_step(
                "list_paused",
                ms * 1000,
                &format!(
                    "listed={listed} answered={answered} shown={} wanted={}",
                    LIST_SHOWN.load(Ordering::Relaxed),
                    LIST_WANT.load(Ordering::Relaxed)
                ),
            );
            LIST_PAUSES.fetch_add(1, Ordering::AcqRel);
        }
        FeedStep::Ask { mms, req, servers } => {
            let refresh: unsafe extern "system" fn(usize, usize, i32) =
                unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_REFRESH_SERVER)) };
            for &i in &servers {
                unsafe { refresh(mms, req, i) };
            }
            let in_flight = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |f| f.in_flight.len());
            log_step(
                "list_more",
                0,
                &format!("asked={} first={} in_flight={in_flight}", servers.len(), servers[0]),
            );
        }
        FeedStep::RetryPinned { task, mms, app_id, filters, filter_count, attempt } => {
            unsafe {
                start_pin_query(
                    task,
                    mms,
                    app_id,
                    filters,
                    filter_count,
                    &format!("pinned_query_retry_{attempt}"),
                )
            };
        }
    }
    let mut g = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(q) = *g {
        // Once the stock task is complete or the browser closed, release our pinned query.
        if q.task == task && (q.done || complete || ui_closed) {
            *g = None;
            drop(g);
            unsafe { release_pin_query(&q) };
        }
    }
}

/// Logs once per search how long our first server took to reach the list.
pub(super) fn note_pinned_listed(rows: usize) {
    let start = SEARCH_START_MS.swap(0, Ordering::AcqRel);
    if start == 0 {
        return;
    }
    let ms = crate::diag::elapsed_ms().saturating_sub(start);
    crate::log(&format!("browserfix: our servers listed {ms} ms after the search started ({rows} rows)"));
    crate::diag::event(
        "browser_pinned",
        &format!("our servers listed {ms} ms after the search started"),
        &format!("\"ms\":{ms},\"rows\":{rows}"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_match_search_strictly_bounds_ask_batch_and_in_flight_over_100_ticks() {
        let mut feed = Feed {
            paused: true,
            answered_n: 200,
            answered: vec![true; 200],
            cursor: 0,
            ..Feed::default()
        };
        let mut total_asked = 0usize;
        let mut now_ms = 1_000u64;

        for tick in 0..100u64 {
            now_ms += 50;
            // Simulate partial replies arriving every 3rd tick so more waves fire.
            if tick % 3 == 0 {
                let to_reply: Vec<i32> = feed.in_flight.keys().copied().take(10).collect();
                for srv in to_reply {
                    feed.note_server_answer(srv);
                }
            }
            let act = feed.plan_action(FeedInputs {
                shown: 0,
                seen: 200,
                want: 60,
                raw: 200,
                pending: 0,
                listed: 6000,
                ours_waiting: false,
                stock_done: false,
                pin_query_active: false,
                has_pinned_host: false,
                search_has_text: true,
                now_ms,
            });
            match act {
                FeedAction::Ask(servers) => {
                    assert!(
                        servers.len() <= MAX_ASK_BATCH,
                        "tick {tick}: ask batch {} exceeded MAX_ASK_BATCH ({MAX_ASK_BATCH})",
                        servers.len()
                    );
                    assert!(
                        !servers.is_empty(),
                        "tick {tick}: Ask must be non-empty"
                    );
                    total_asked += servers.len();
                }
                FeedAction::Wait => {}
                other => panic!("tick {tick}: unexpected action {other:?}"),
            }
            assert!(
                feed.in_flight.len() <= MAX_IN_FLIGHT,
                "tick {tick}: in_flight {} exceeded MAX_IN_FLIGHT ({MAX_IN_FLIGHT})",
                feed.in_flight.len()
            );
        }
        assert!(total_asked > 0, "should make forward progress across 100 ticks");
        assert!(total_asked < 600, "must never burst thousands of servers (asked={total_asked})");
    }

    #[test]
    fn initial_low_match_broadcast_pauses_at_initial_probe_cap() {
        let mut feed = Feed::default();
        for i in 0..(INITIAL_PROBE_CAP as i32 - 1) {
            feed.note_server_answer(i);
        }
        assert_eq!(
            feed.plan_action(FeedInputs {
                shown: 0,
                seen: INITIAL_PROBE_CAP - 1,
                want: 60,
                raw: INITIAL_PROBE_CAP - 1,
                pending: 0,
                listed: 5000,
                ours_waiting: false,
                stock_done: false,
                pin_query_active: false,
                has_pinned_host: true,
                search_has_text: true,
                now_ms: 500,
            }),
            FeedAction::Wait
        );
        // Once INITIAL_PROBE_CAP servers have answered (and ours aren't waiting), pause the unthrottled flood.
        feed.note_server_answer((INITIAL_PROBE_CAP - 1) as i32);
        assert_eq!(
            feed.plan_action(FeedInputs {
                shown: 0,
                seen: INITIAL_PROBE_CAP,
                want: 60,
                raw: INITIAL_PROBE_CAP,
                pending: 0,
                listed: 5000,
                ours_waiting: false,
                stock_done: false,
                pin_query_active: false,
                has_pinned_host: true,
                search_has_text: true,
                now_ms: 600,
            }),
            FeedAction::Pause
        );
        assert!(feed.paused);
    }

    #[test]
    fn timed_out_in_flight_servers_are_evicted_so_feed_never_wedges() {
        let mut feed = Feed {
            paused: true,
            ..Feed::default()
        };
        // Fill in_flight to MAX_IN_FLIGHT across two waves.
        let mut asked = 0usize;
        for _ in 0..4 {
            if let FeedAction::Ask(v) = feed.plan_action(FeedInputs {
                shown: 0,
                seen: 0,
                want: 60,
                raw: 0,
                pending: 0,
                listed: 200,
                now_ms: 1_000,
                ..FeedInputs::default()
            }) {
                asked += v.len();
            }
        }
        assert_eq!(asked, MAX_IN_FLIGHT);
        assert_eq!(feed.in_flight.len(), MAX_IN_FLIGHT);

        // Before timeout: Wait.
        assert_eq!(
            feed.plan_action(FeedInputs {
                shown: 0,
                seen: 0,
                want: 60,
                raw: 0,
                pending: 0,
                listed: 200,
                now_ms: 1_000 + IN_FLIGHT_TIMEOUT_MS - 1,
                ..FeedInputs::default()
            }),
            FeedAction::Wait
        );

        // At timeout: stale in_flight evicted, feed resumes with bounded batch.
        match feed.plan_action(FeedInputs {
            shown: 0,
            seen: 0,
            want: 60,
            raw: 0,
            pending: 0,
            listed: 200,
            now_ms: 1_000 + IN_FLIGHT_TIMEOUT_MS,
            ..FeedInputs::default()
        }) {
            FeedAction::Ask(v) => {
                assert!(v.len() <= MAX_ASK_BATCH);
                assert!(feed.in_flight.len() <= MAX_IN_FLIGHT);
            }
            other => panic!("expected Ask after timeout eviction, got {other:?}"),
        }
    }

    #[test]
    fn pinned_query_retries_cleanly_after_zero_server_response_during_restart() {
        let (pin_filters, pin_filter_count) = build_pin_filters("147.135.6.166", &[]);
        assert_eq!(pin_filter_count, 1);
        assert_eq!(&pin_filters[..8], b"gameaddr");
        assert_eq!(&pin_filters[MM_KV_LEN..MM_KV_LEN + 13], b"147.135.6.166");

        let mut feed = Feed {
            paused: true,
            pin_filters,
            pin_filter_count,
            pin_answered_total: 0,
            last_pin_done_ms: 1_000,
            ..Feed::default()
        };

        // Before cooldown: does NOT spam pinned retries.
        let before = feed.plan_action(FeedInputs {
            shown: 0,
            seen: 50,
            want: 60,
            raw: 50,
            pending: 0,
            listed: 5000,
            pin_query_active: false,
            has_pinned_host: true,
            search_has_text: true,
            now_ms: 1_000 + PIN_RETRY_COOLDOWN_MS - 100,
            ..FeedInputs::default()
        });
        assert_ne!(before, FeedAction::RetryPinned);

        // After cooldown with search text and 0 pinned servers: issues single-host RetryPinned.
        for attempt in 1..=MAX_PIN_RETRIES {
            let now_ms = 1_000 + (attempt as u64) * PIN_RETRY_COOLDOWN_MS;
            let act = feed.plan_action(FeedInputs {
                shown: 0,
                seen: 50,
                want: 60,
                raw: 50,
                pending: 0,
                listed: 5000,
                pin_query_active: false,
                has_pinned_host: true,
                search_has_text: true,
                now_ms,
                ..FeedInputs::default()
            });
            assert_eq!(act, FeedAction::RetryPinned, "attempt {attempt} should retry pinned host");
            assert_eq!(feed.pin_retries, attempt);
        }

        // Beyond MAX_PIN_RETRIES: stops retrying automatically (Refresh starts a fresh Feed with 0 retries).
        let after_max = feed.plan_action(FeedInputs {
            shown: 0,
            seen: 50,
            want: 60,
            raw: 50,
            pending: 0,
            listed: 5000,
            pin_query_active: false,
            has_pinned_host: true,
            search_has_text: true,
            now_ms: 100_000,
            ..FeedInputs::default()
        });
        assert_ne!(after_max, FeedAction::RetryPinned);
    }

    #[test]
    fn feed_exhausts_cleanly_once_all_listed_servers_answered() {
        let mut feed = Feed {
            paused: true,
            ..Feed::default()
        };
        let act1 = feed.plan_action(FeedInputs {
            shown: 0,
            seen: 0,
            want: 60,
            raw: 0,
            pending: 0,
            listed: 10,
            now_ms: 100,
            ..FeedInputs::default()
        });
        let servers = match act1 {
            FeedAction::Ask(v) => v,
            other => panic!("expected Ask, got {other:?}"),
        };
        assert_eq!(servers.len(), 10);
        // While still in flight, must Wait (not Exhausted yet).
        assert_eq!(
            feed.plan_action(FeedInputs {
                shown: 0,
                seen: 0,
                want: 60,
                raw: 0,
                pending: 0,
                listed: 10,
                now_ms: 200,
                ..FeedInputs::default()
            }),
            FeedAction::Wait
        );
        for s in servers {
            feed.note_server_answer(s);
        }
        assert_eq!(
            feed.plan_action(FeedInputs {
                shown: 0,
                seen: 0,
                want: 60,
                raw: 0,
                pending: 0,
                listed: 10,
                now_ms: 300,
                ..FeedInputs::default()
            }),
            FeedAction::Exhausted
        );
        assert!(feed.exhausted);
    }

    /// 147.135.6.166 as the raw `m_unIP` word (byte order is irrelevant: both
    /// callbacks read the same words, so equality is what dedup keys on).
    const CLUSTER_IP: u32 = (147 << 24) | (135 << 16) | (6 << 8) | 166;

    #[test]
    fn claim_allows_first_arrival_and_rejects_duplicate_from_the_other_query() {
        // Pinned first, stock second: stock must be rejected.
        let mut seen = SeenServers::default();
        assert!(claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, 27015));
        assert!(!claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, 27015));

        // Stock first, pinned second: pinned must be rejected.
        let mut seen = SeenServers::default();
        assert!(claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, 27015));
        assert!(!claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, 27015));
        assert_eq!(seen.deduped, 1);
    }

    #[test]
    fn claim_treats_each_cluster_map_port_as_distinct() {
        let mut seen = SeenServers::default();
        // All 6 cluster maps share one IP; query port distinguishes them.
        for port in 27015u16..=27020 {
            assert!(
                claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, port),
                "first claim for port {port} must be allowed"
            );
        }
        // ...and every one of them rejects its duplicate from the other query.
        for port in 27015u16..=27020 {
            assert!(
                !claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, port),
                "duplicate for port {port} must be rejected"
            );
        }
        assert_eq!(seen.endpoints.len(), 6);
        // Same port on a different IP is a different server.
        assert!(claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP ^ 1, 27015));
    }

    #[test]
    fn claim_new_task_resets_seen_set_so_refresh_is_clean() {
        let mut seen = SeenServers::default();
        assert!(claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, 27015));
        assert!(!claim_server_for_task(&mut seen, 0x1000, CLUSTER_IP, 27015));
        // A new search (new task pointer) starts fresh: same endpoint allowed again.
        assert!(claim_server_for_task(&mut seen, 0x2000, CLUSTER_IP, 27015));
        assert_eq!(seen.task, 0x2000);
        assert_eq!(seen.endpoints.len(), 1);
        assert_eq!(seen.deduped, 0);
        // Untracked task 0 never records and never rejects.
        assert!(claim_server_for_task(&mut seen, 0, CLUSTER_IP, 27015));
        assert!(claim_server_for_task(&mut seen, 0, CLUSTER_IP, 27015));
    }

    #[test]
    fn reset_seen_and_session_reset_clear_the_global_set() {
        // The only test touching the global set, so parallel tests cannot race it.
        reset_seen_servers(0x3000);
        assert!(claim_seen_server(0x3000, CLUSTER_IP, 27018).0);
        assert!(!claim_seen_server(0x3000, CLUSTER_IP, 27018).0);

        // Starting a new search resets via the global helper too.
        reset_seen_servers(0x4000);
        assert!(claim_seen_server(0x4000, CLUSTER_IP, 27018).0);

        // Session reset (close / hot-swap teardown) clears tracking entirely.
        reset_browser_session_state();
        let seen = SEEN_SERVERS.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(seen.task, 0);
        assert!(seen.endpoints.is_empty());
        assert_eq!(seen.deduped, 0);
        drop(seen);
        // After the clear, the same endpoint is claimable again for a fresh task.
        assert!(claim_seen_server(0x5000, CLUSTER_IP, 27018).0);
        clear_seen_servers();
    }
}


