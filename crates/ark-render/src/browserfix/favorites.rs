//! Async Steam favorites cache and FOnlineSessionSteam favorite-list vtable hooks.
use super::*;

// ---------------------------------------------------------------------------
// Fix 1: O(1) Steam Favorites set (`FOnlineSessionSteam` vtable)
// All `ISteamMatchmaking::GetFavoriteGame` IPC runs strictly OFF the game thread.
// ---------------------------------------------------------------------------
pub(super) fn read_favorites_from_steam_bg() {
    let imp = IMP_STEAM_MATCHMAKING_ADDR.load(Ordering::Relaxed);
    if imp == 0 {
        return;
    }
    let get_mm_ptr = unsafe { *(imp as *const usize) };
    if get_mm_ptr == 0 {
        return;
    }
    let get_mm: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(get_mm_ptr) };
    let mm = unsafe { get_mm() };
    if mm.is_null() {
        return;
    }
    let vt = unsafe { *(mm as *const *const usize) };
    if vt.is_null() {
        return;
    }
    type GetFavCountFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type GetFavGameFn = unsafe extern "C" fn(
        *mut c_void,
        i32,
        *mut u32,
        *mut u32,
        *mut u16,
        *mut u16,
        *mut u32,
        *mut u32,
    ) -> bool;
    let get_count: GetFavCountFn = unsafe { std::mem::transmute(*vt.add(0)) };
    let get_game: GetFavGameFn = unsafe { std::mem::transmute(*vt.add(1)) };

    let t0 = Instant::now();
    let count = unsafe { get_count(mm) }.max(0);
    let mut set = HashSet::with_capacity((count as usize).min(256));
    for i in 0..count {
        let mut app_id = 0u32;
        let mut ip = 0u32;
        let mut conn_port = 0u16;
        let mut query_port = 0u16;
        let mut flags = 0u32;
        let mut last_played = 0u32;
        if unsafe {
            get_game(
                mm,
                i,
                &mut app_id,
                &mut ip,
                &mut conn_port,
                &mut query_port,
                &mut flags,
                &mut last_played,
            )
        } && (flags & STEAM_FAV_FLAG_FAVORITE) != 0
        {
            set.insert((ip, conn_port, query_port));
        }
    }
    let fav_len = set.len();
    let arc = Arc::new(set);
    if let Ok(mut g) = FAV_CACHE.lock() {
        *g = Some(arc);
    }
    FAV_STAR_SYNC_NEEDED.store(true, Ordering::Release);
    log_step(
        "fav_sync_bg",
        t0.elapsed().as_micros() as u64,
        &format!("steam_total={count} favorites={fav_len}"),
    );
}

/// Triggers ONE off-thread read of Steam's favorites/history list if one is not
/// already running. Never blocks the game thread or calls `steamclient64` on it.
pub(super) fn trigger_favorites_refresh_async() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if IMP_STEAM_MATCHMAKING_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    if FAV_REFRESH_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    if std::thread::Builder::new()
        .name("ark-fav-sync".into())
        .spawn(|| {
            read_favorites_from_steam_bg();
            FAV_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
        })
        .is_err()
    {
        FAV_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Called from `bench::engine_tick` on the client: kicks off a single background
/// favorites read once Steam is up so the set is already warm before Join ARK opens.
pub(crate) fn on_game_tick() {
    GAME_TID.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Ordering::Relaxed);
    let enabled = ENABLED.load(Ordering::Relaxed);
    let live = LIVE_UI.load(Ordering::Acquire);
    let pending = PENDING_UI.swap(0, Ordering::AcqRel) as *mut c_void;
    if !pending.is_null() && enabled && live != 0 && pending as usize == live {
        unsafe { ui_on_found_impl(pending) };
    }
    let active = ACTIVE_UI.load(Ordering::Acquire) as *mut c_void;
    if let (false, true, Some(h)) = (active.is_null() || live == 0 || active as usize != live, enabled, HELPERS.get()) {
        // Apply background Steam favorites snapshot to already-rendered rows even if the
        // feed is paused and no further OnFoundSession callbacks are arriving.
        if FAV_STAR_SYNC_NEEDED.swap(false, Ordering::AcqRel) {
            unsafe { sync_existing_row_fav_stars(h, active) };
        }
        // The Steam search paused with a screen to spare: sort what is in, unlock Refresh
        // ("REFRESH" instead of "SEARCHING..."), and ensure all filter/nav controls are clickable.
        let paused = LIST_PAUSES.load(Ordering::Acquire);
        if LIST_PAUSES_SORTED.swap(paused, Ordering::AcqRel) != paused {
            unsafe {
                hook_ui_refresh_slots(active);
                enable_navigation_controls(h, active, true);
            }
        }
        unsafe { grow_rows(h, active) };
    }
    if !enabled || FAV_BOOT_WARMED.load(Ordering::Relaxed) {
        return;
    }
    let imp = IMP_STEAM_MATCHMAKING_ADDR.load(Ordering::Relaxed);
    if imp == 0 {
        return;
    }
    let get_mm_ptr = unsafe { *(imp as *const usize) };
    if get_mm_ptr == 0 {
        return;
    }
    let get_mm: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(get_mm_ptr) };
    if unsafe { get_mm() }.is_null() {
        return;
    }
    if !FAV_BOOT_WARMED.swap(true, Ordering::AcqRel) {
        trigger_favorites_refresh_async();
    }
}

/// Non-blocking O(1) lookup against the off-thread favorites snapshot.
/// Never calls into `steamclient64` on the game thread.
pub(super) fn is_favorite_fast(host: &str, port: &str, query_port: i32) -> bool {
    let Some((ip, conn_port)) = parse_host_port(host, port) else {
        return false;
    };
    let qp = query_port.clamp(0, u16::MAX as i32) as u16;
    let snap = FAV_CACHE.try_lock().ok().and_then(|g| g.clone());
    match snap {
        Some(set) => set.contains(&(ip, conn_port, qp)),
        None => {
            trigger_favorites_refresh_async();
            false
        }
    }
}

pub(super) unsafe extern "system" fn hook_steam_add_fav(
    this: *mut c_void,
    host: *mut FString,
    port: *mut FString,
    query_port: i32,
) {
    let parsed = parse_host_port(&read_fstring(host), &read_fstring(port));
    let orig = STEAM_ADD_FAV_ORIG.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, *mut FString, *mut FString, i32) =
            unsafe { std::mem::transmute(orig) };
        unsafe { f(this, host, port, query_port) };
    }
    if let Some((ip, conn_port)) = parsed {
        if let Ok(mut g) = FAV_CACHE.lock() {
            if let Some(arc) = g.as_mut() {
                Arc::make_mut(arc).insert((ip, conn_port, query_port.clamp(0, u16::MAX as i32) as u16));
            }
        }
    }
}

pub(super) unsafe extern "system" fn hook_steam_rem_fav(
    this: *mut c_void,
    host: *mut FString,
    port: *mut FString,
    query_port: i32,
) {
    let parsed = parse_host_port(&read_fstring(host), &read_fstring(port));
    let orig = STEAM_REM_FAV_ORIG.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, *mut FString, *mut FString, i32) =
            unsafe { std::mem::transmute(orig) };
        unsafe { f(this, host, port, query_port) };
    }
    if let Some((ip, conn_port)) = parsed {
        if let Ok(mut g) = FAV_CACHE.lock() {
            if let Some(arc) = g.as_mut() {
                Arc::make_mut(arc).remove(&(ip, conn_port, query_port.clamp(0, u16::MAX as i32) as u16));
            }
        }
    }
}

pub(super) unsafe extern "system" fn hook_steam_is_fav(
    this: *mut c_void,
    host: *mut FString,
    port: *mut FString,
    query_port: i32,
) -> bool {
    let t0 = Instant::now();
    let res = if ENABLED.load(Ordering::Relaxed) {
        let h_str = read_fstring(host);
        let p_str = read_fstring(port);
        // MSVC x64 by-value FString parameters are caller-copied and callee-destroyed.
        unsafe {
            free_fstring_in_place(host);
            free_fstring_in_place(port);
        }
        is_favorite_fast(&h_str, &p_str, query_port)
    } else {
        let orig = STEAM_IS_FAV_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void, *mut FString, *mut FString, i32) -> bool =
                unsafe { std::mem::transmute(orig) };
            unsafe { f(this, host, port, query_port) }
        } else {
            false
        }
    };
    let us = t0.elapsed().as_micros() as u64;
    if let Ok(mut s) = STREAM_STATS.try_lock() {
        s.fav_calls += 1;
        s.fav_total_us += us;
    }
    res
}

