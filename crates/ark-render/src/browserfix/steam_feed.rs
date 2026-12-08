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
/// Our servers' rules queries still in the task's PendingSearchResults.
pub(super) static PIN_PENDING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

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

pub(super) unsafe extern "system" fn pin_server_responded(_this: *const c_void, req: *mut c_void, server: i32) {
    let Some(q) = *PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    let parse = FS_PARSE_RESULT.load(Ordering::Acquire);
    if q.req != req as usize || q.done || parse == 0 || unsafe { *((q.task + FS_IS_COMPLETE) as *const u8) } != 0 {
        return;
    }
    let details: unsafe extern "system" fn(usize, *mut c_void, i32) -> *const u8 =
        unsafe { std::mem::transmute(mms_fn(q.mms, MMS_VT_DETAILS)) };
    let item = unsafe { details(q.mms, req, server) };
    // The same checks the stock ServerResponded makes before parsing.
    if item.is_null()
        || unsafe { *item.add(GSI_DO_NOT_REFRESH) } != 0
        || unsafe { *(item.add(GSI_APP_ID) as *const u32) } != q.app_id
    {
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
        cur.answered += 1;
    }
}

pub(super) unsafe extern "system" fn pin_server_failed(_this: *const c_void, _req: *mut c_void, _server: i32) {}

pub(super) unsafe extern "system" fn pin_refresh_complete(_this: *const c_void, req: *mut c_void, _response: i32) {
    if let Some(q) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        if q.req == req as usize {
            q.done = true;
            // Released from the task's next Tick, outside Steam's callback.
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

pub(super) unsafe extern "system" fn hook_fs_create_query(task: usize, out_filters: *mut *mut u8, out_num: *mut i32) {
    let orig: unsafe extern "system" fn(usize, *mut *mut u8, *mut i32) =
        unsafe { std::mem::transmute(FS_CREATE_QUERY_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(task, out_filters, out_num) };
    // Only the internet list; history, favorites, friends, LAN and direct-join queries stay stock.
    if !ENABLED.load(Ordering::Relaxed) || unsafe { *((task + FS_QUERY_FLAGS) as *const [u8; 5]) } != [0; 5] {
        return;
    }
    // Fed on demand only when a list is open to say what it shows.
    let fed = FS_RESPONDED_ORIG.load(Ordering::Acquire) != 0 && ACTIVE_UI.load(Ordering::Relaxed) != 0;
    *FEED.lock().unwrap_or_else(|e| e.into_inner()) = fed.then(|| Feed {
        task,
        mms: unsafe { *((task + FS_MM_SERVERS) as *const usize) },
        ..Feed::default()
    });
    PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
    SEARCH_QUERY_MS.store(crate::diag::elapsed_ms(), Ordering::Relaxed);
    // Enter in the search box asks the master for that name, so a server far down the
    // unqueried part of the list is found without scrolling to it.
    let name = name_match_value(&SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()));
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
            log_step("search_name", 0, &format!("name_match={name}"));
        }
    }
    let Some(host) = pinned_host() else {
        return;
    };
    if let Some(old) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).take() {
        unsafe { release_pin_query(&old) };
    }
    let mms = unsafe { *((task + FS_MM_SERVERS) as *const usize) };
    let oss = unsafe { *((task + FS_SUBSYSTEM) as *const usize) };
    if mms == 0 || oss == 0 {
        return;
    }
    let app_id = unsafe { *((oss + OSS_STEAM_APP_ID) as *const u32) };
    let n = unsafe { (*out_num).max(0) } as usize;
    let stock = unsafe { *out_filters };
    // [gameaddr=<host>] + the stock filters: the same servers the stock search wants, ours only.
    let mut filters = vec![0u8; (n + 1) * 2 * MM_KV_LEN];
    filters[..8].copy_from_slice(b"gameaddr");
    filters[MM_KV_LEN..MM_KV_LEN + host.len().min(MM_KV_LEN - 1)]
        .copy_from_slice(&host.as_bytes()[..host.len().min(MM_KV_LEN - 1)]);
    if n > 0 && !stock.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(stock, filters.as_mut_ptr().add(2 * MM_KV_LEN), n * 2 * MM_KV_LEN) };
    }
    let mut list = filters.as_mut_ptr();
    let request: unsafe extern "system" fn(usize, u32, *mut *mut u8, u32, *const ListResponse) -> usize =
        unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_REQUEST_INTERNET)) };
    let req = unsafe { request(mms, app_id, &mut list, (n + 1) as u32, &PIN_RESPONSE) };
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
    log_step("pinned_query_start", 0, &format!("host={host} filters={} req={}", n + 1, req != 0));
}

// ---------------------------------------------------------------------------
// Fix 10: ask Steam only about the servers the list shows. Stock, the master's whole list
// (~5,000 ARK servers) is pinged at once and every answer becomes a row. Here the query is
// paused (`CancelQuery`, the request and its list kept) once a screen more than the player
// sees is in, and `RefreshServer` asks the next unasked servers on that same list as they
// scroll, so the list ends up with the same servers, fetched as they are wanted. The search
// ends, as stock, once every server on the master's list has been asked.
// ---------------------------------------------------------------------------
/// The list the player has open (set by its search, cleared when it closes).
pub(super) static ACTIVE_UI: AtomicUsize = AtomicUsize::new(0);
/// Raw search results the list has taken in, servers it lists, and servers it wants
/// (built rows and a screen more); written on the game thread, read by the search.
pub(super) static LIST_SEEN: AtomicUsize = AtomicUsize::new(0);
pub(super) static LIST_SHOWN: AtomicUsize = AtomicUsize::new(0);
pub(super) static LIST_WANT: AtomicUsize = AtomicUsize::new(3 * FIRST_SCREEN_ROWS);
/// Times the search paused; the game thread sorts the list once per pause.
pub(super) static LIST_PAUSES: AtomicU32 = AtomicU32::new(0);
pub(super) static LIST_PAUSES_SORTED: AtomicU32 = AtomicU32::new(0);
pub(super) static FS_RESPONDED_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static FS_FAILED_ORIG: AtomicUsize = AtomicUsize::new(0);

/// The internet search being fed on demand.
#[derive(Default)]
pub(super) struct Feed {
    pub(super) task: usize,
    pub(super) mms: usize,
    pub(super) req: usize,
    pub(super) paused: bool,
    /// Every server on the master's list has been asked.
    pub(super) exhausted: bool,
    /// Servers (by list index) that answered or failed to.
    pub(super) answered: Vec<bool>,
    pub(super) in_flight: HashSet<i32>,
    pub(super) answered_n: usize,
    /// First list index not yet looked at for asking.
    pub(super) cursor: usize,
    pub(super) asked: usize,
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

pub(super) fn note_answer(iface: usize, req: usize, server: i32) {
    let mut g = FEED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = g.as_mut().filter(|f| f.task + FS_RESPONSE == iface && (f.req == 0 || f.req == req)) {
        let i = server.max(0) as usize;
        if f.answered.len() <= i {
            f.answered.resize(i + 1, false);
        }
        if !f.answered[i] {
            f.answered[i] = true;
            f.answered_n += 1;
        }
        f.in_flight.remove(&server);
    }
}

pub(super) unsafe extern "system" fn hook_fs_responded(iface: usize, req: usize, server: i32) {
    note_answer(iface, req, server);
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
}

/// What the fed search does after this Tick. Steam is called by the caller, outside the lock.
pub(super) unsafe fn feed_step(f: &mut Feed, task: usize, ours_waiting: bool) -> FeedStep {
    if f.req == 0 {
        f.req = unsafe { *((task + FS_REQUEST) as *const usize) };
    }
    let settings = unsafe { *((task + FS_SEARCH_SETTINGS) as *const usize) };
    if f.req == 0 || f.mms == 0 || settings == 0 || f.exhausted {
        return FeedStep::Wait;
    }
    let raw = unsafe { (*((settings + SEARCH_SETTINGS_RESULTS_OFF) as *const RawTArray)).num.max(0) } as usize;
    let (shown, seen, want) =
        (LIST_SHOWN.load(Ordering::Relaxed), LIST_SEEN.load(Ordering::Relaxed), LIST_WANT.load(Ordering::Relaxed));
    let pending = unsafe { fs_pending(task) }.len();
    let expect = expected_shown(shown, seen, raw, pending, f.in_flight.len(), f.answered_n);
    if !f.paused {
        // Steam finished on its own (a short list, or a name search): nothing to pause.
        let stock_done = unsafe { *((task + FS_REFRESH_DONE) as *const u8) } != 0;
        if ours_waiting || stock_done || expect < want as f64 {
            return FeedStep::Wait;
        }
        f.paused = true;
        return FeedStep::Pause { mms: f.mms, req: f.req };
    }
    // Servers still being asked count for what they are likely to add, so a scroll never
    // waits on the dead ones timing out.
    if expect >= want as f64 {
        return FeedStep::Wait;
    }
    let count: unsafe extern "system" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(mms_fn(f.mms, MMS_VT_COUNT)) };
    let listed = unsafe { count(f.mms, f.req) }.max(0) as usize;
    let need = ((want as f64 - expect) / pass_rate(shown, f.answered_n)).ceil() as usize;
    let mut servers = Vec::with_capacity(need.min(listed));
    while servers.len() < need && f.cursor < listed {
        let i = f.cursor;
        f.cursor += 1;
        if !f.answered.get(i).copied().unwrap_or(false) {
            servers.push(i as i32);
        }
    }
    if servers.is_empty() {
        if !f.in_flight.is_empty() {
            return FeedStep::Wait;
        }
        f.exhausted = true;
        log_step("list_all_asked", 0, &format!("listed={listed} asked_on_scroll={}", f.asked));
        return FeedStep::Wait;
    }
    f.asked += servers.len();
    f.in_flight.extend(servers.iter().copied());
    FeedStep::Ask { mms: f.mms, req: f.req, servers }
}

pub(super) unsafe extern "system" fn hook_fs_tick(task: usize) {
    let orig: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(FS_TICK_ORIG.load(Ordering::Acquire)) };
    if let Some(f) = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|f| f.task == task && f.paused) {
        // A paused search is waiting for the player, not for Steam: it must not time out,
        // and the RefreshComplete that cancelling sends must not end it while servers are unasked.
        unsafe {
            *((task + FS_ELAPSED) as *mut f32) = 0.0;
            *((task + FS_REFRESH_DONE) as *mut u8) = (f.exhausted && f.in_flight.is_empty()) as u8;
        }
    }
    unsafe { orig(task) };
    let complete = unsafe { *((task + FS_IS_COMPLETE) as *const u8) } != 0;
    // The task ends once complete (and then cancels Steam's queries); never pause it before
    // our own servers have come through.
    let ours_waiting = !complete
        && (PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|q| q.task == task && !q.done) || {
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
                let found = if settings != 0 { unsafe { (*((settings + SEARCH_SETTINGS_RESULTS_OFF) as *const RawTArray)).num } } else { 0 };
                let ms = crate::diag::elapsed_ms().saturating_sub(SEARCH_QUERY_MS.load(Ordering::Relaxed));
                log_step("search_done", ms * 1000, &format!("servers={found} paused={} asked_on_scroll={}", f.paused, f.asked));
                *g = None;
                FeedStep::Wait
            }
            Some(f) => unsafe { feed_step(f, task, ours_waiting) },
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
            log_step("list_more", 0, &format!("asked={} first={}", servers.len(), servers[0]));
        }
    }
    let mut g = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(q) = *g {
        // Once the stock task is complete it is never ticked again and may be freed.
        if q.task == task && (q.done || complete) {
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

