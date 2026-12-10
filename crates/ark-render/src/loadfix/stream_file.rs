//! Opt-in live asset-streaming `IFileHandle` (`FStreamFileHandle`) backed by `ark_stream::origin`.
//!
//! Activated ONLY when `-arkstream=<host:port>` or `ARK_STREAM_URL=<host:port>` is set, so
//! standard local installs pay a single predicted-not-taken `AtomicBool::load(Relaxed)` (0 overhead).
//!
//! When active, any asset missing from the local thin install (under `ShooterGame/Content`,
//! `ShooterGame/SeekFreeContent`, `Engine/Content`, etc.) is served transparently via the
//! verified 7-slot MSVC x64 `IFileHandle` vtable (`??_7FFileHandleWindows@@6B@`), backed by
//! a bounded L1 RAM + L2 Zstd sparse disk LRU cache and `[!CanSee]`-prioritized predictive
//! spatial prefetch fed from `crate::vis_oracle`.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ark_stream::http_origin::{HttpOriginUrl, HttpRangeResponse, HttpRangeTransport};
use ark_stream::origin::{
    resolve_l2_disk_mb_from, DirChild, OriginClient, OriginClientConfig, OriginClientMetrics,
    OriginFileHandle, ORIGIN_BLOCK_SIZE,
};
use ark_stream::texwire_meta::{TexWireMeta, WireCodec};

use crate::vis_oracle::VisibilitySnapshot;

// ---------------------------------------------------------------------------
// Exact 7-slot MSVC x64 `IFileHandle` vtable (verified via `pdbscan client vtable`)
//
// `??_7FFileHandleWindows@@6B@` (`0x04825d50`, 56 bytes = 7 slots):
//   [0] void*   __vecDelDtor(unsigned int flags)
//   [1] int64   Tell()
//   [2] bool    Seek(int64 new_position)
//   [3] bool    SeekFromEnd(int64 new_position_relative_to_end)
//   [4] bool    Read(uint8* destination, int64 bytes_to_read)
//   [5] bool    Write(const uint8* source, int64 bytes_to_write)
//   [6] int64   Size()
// ---------------------------------------------------------------------------

#[repr(C)]
struct IFileHandleVtable {
    scalar_deleting_dtor: unsafe extern "system" fn(*mut FStreamFileHandle, u32) -> *mut c_void,
    tell: unsafe extern "system" fn(*mut FStreamFileHandle) -> i64,
    seek: unsafe extern "system" fn(*mut FStreamFileHandle, i64) -> bool,
    seek_from_end: unsafe extern "system" fn(*mut FStreamFileHandle, i64) -> bool,
    read: unsafe extern "system" fn(*mut FStreamFileHandle, *mut u8, i64) -> bool,
    write: unsafe extern "system" fn(*mut FStreamFileHandle, *const u8, i64) -> bool,
    size: unsafe extern "system" fn(*mut FStreamFileHandle) -> i64,
}

const _: () =
    assert!(core::mem::size_of::<IFileHandleVtable>() == 7 * core::mem::size_of::<usize>());

static STREAM_FILE_VTABLE: IFileHandleVtable = IFileHandleVtable {
    scalar_deleting_dtor: stream_file_dtor,
    tell: stream_file_tell,
    seek: stream_file_seek,
    seek_from_end: stream_file_seek_from_end,
    read: stream_file_read,
    write: stream_file_write,
    size: stream_file_size,
};

static LIVE_STREAM_HANDLES: AtomicUsize = AtomicUsize::new(0);

/// Rust-owned UE4 `IFileHandle` backed by `ark_stream::origin::OriginFileHandle`.
///
/// Matches the exact 7-slot MSVC x64 `FFileHandleWindows` ABI (`vtable` at offset 0).
/// Live handles hold an `Arc<OriginClient>` inside `OriginFileHandle` so cache evictions
/// or hot-swap deactivation never invalidate an in-flight UE4 reader.
#[repr(C)]
pub(crate) struct FStreamFileHandle {
    vtable: *const IFileHandleVtable,
    inner: Option<OriginFileHandle>,
    file_hash: u64,
    last_tracked_blk: u32,
    counted: bool,
}

const _: () = assert!(core::mem::offset_of!(FStreamFileHandle, vtable) == 0);

#[inline]
fn fnv1a_path_hash(path: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in path.as_bytes() {
        h ^= b.to_ascii_lowercase() as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl FStreamFileHandle {
    #[cfg(test)]
    pub(crate) fn into_raw(handle: OriginFileHandle) -> *mut c_void {
        Self::into_raw_with_hash(handle, 0)
    }

    pub(crate) fn into_raw_with_hash(handle: OriginFileHandle, file_hash: u64) -> *mut c_void {
        LIVE_STREAM_HANDLES.fetch_add(1, Ordering::Relaxed);
        let boxed = Box::new(Self {
            vtable: &STREAM_FILE_VTABLE,
            inner: Some(handle),
            file_hash,
            last_tracked_blk: u32::MAX,
            counted: true,
        });
        Box::into_raw(boxed).cast::<c_void>()
    }

    #[inline]
    fn release_accounting(&mut self) {
        if self.counted {
            self.counted = false;
            LIVE_STREAM_HANDLES.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for FStreamFileHandle {
    fn drop(&mut self) {
        self.release_accounting();
    }
}

pub(crate) fn live_handle_count() -> usize {
    LIVE_STREAM_HANDLES.load(Ordering::Relaxed)
}

unsafe extern "system" fn stream_file_dtor(this: *mut FStreamFileHandle, flags: u32) -> *mut c_void {
    if this.is_null() {
        return std::ptr::null_mut();
    }
    if (flags & 1) != 0 {
        let boxed = unsafe { Box::from_raw(this) };
        drop(boxed);
    } else {
        let h = unsafe { &mut *this };
        h.inner = None;
        h.release_accounting();
    }
    this.cast::<c_void>()
}

unsafe extern "system" fn stream_file_tell(this: *mut FStreamFileHandle) -> i64 {
    if this.is_null() {
        return -1;
    }
    unsafe { (*this).inner.as_ref().map_or(-1, OriginFileHandle::tell) }
}

unsafe extern "system" fn stream_file_seek(this: *mut FStreamFileHandle, new_pos: i64) -> bool {
    if this.is_null() {
        return false;
    }
    unsafe { (*this).inner.as_mut().is_some_and(|h| h.seek(new_pos)) }
}

unsafe extern "system" fn stream_file_seek_from_end(
    this: *mut FStreamFileHandle,
    rel_end: i64,
) -> bool {
    if this.is_null() {
        return false;
    }
    unsafe { (*this).inner.as_mut().is_some_and(|h| h.seek_from_end(rel_end)) }
}

unsafe extern "system" fn stream_file_read(
    this: *mut FStreamFileHandle,
    dst: *mut u8,
    bytes_to_read: i64,
) -> bool {
    if this.is_null() {
        return false;
    }
    // Exact `FFileHandleWindows::Read` semantics: 0-byte read succeeds even with null dst.
    if bytes_to_read == 0 {
        return true;
    }
    if bytes_to_read < 0 || dst.is_null() {
        return false;
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(dst, bytes_to_read as usize) };
    let file_hash = unsafe { (*this).file_hash };
    let prev_tracked_blk = unsafe { (*this).last_tracked_blk };
    let (in_bounds, ok, block_idx) = unsafe {
        match (*this).inner.as_mut() {
            Some(h) => {
                let pos = h.tell();
                let size = h.size();
                let in_bounds = pos >= 0
                    && size >= 0
                    && (pos as u64).saturating_add(bytes_to_read as u64) <= size as u64;
                let blk = (pos.max(0) as u64 / ORIGIN_BLOCK_SIZE as u64) as u32;
                let ok = h.read(slice);
                (in_bounds, ok, blk)
            }
            None => (false, false, u32::MAX),
        }
    };
    if in_bounds && !ok {
        let (in_world, world_frames) = crate::diag::world_frame_state();
        record_stream_read_outcome(in_bounds, ok, in_world, world_frames);
    } else if ok && block_idx != prev_tracked_blk {
        unsafe { (*this).last_tracked_blk = block_idx };
        if EVICTION_GEN.load(Ordering::Relaxed) > 0 {
            if let Some(c) = client() {
                let net_misses = c.metrics().net_misses;
                if let Some(tracker) = THRASH_TRACKER.get() {
                    if let Ok(mut g) = tracker.try_lock() {
                        g.record_chunk_fetch(
                            crate::diag::elapsed_ms(),
                            file_hash,
                            block_idx,
                            ORIGIN_BLOCK_SIZE as u32,
                            net_misses,
                        );
                    }
                }
            }
        }
    }
    ok
}

unsafe extern "system" fn stream_file_write(
    _this: *mut FStreamFileHandle,
    _src: *const u8,
    _bytes_to_write: i64,
) -> bool {
    false
}

unsafe extern "system" fn stream_file_size(this: *mut FStreamFileHandle) -> i64 {
    if this.is_null() {
        return -1;
    }
    unsafe { (*this).inner.as_ref().map_or(-1, OriginFileHandle::size) }
}

// ---------------------------------------------------------------------------
// Opt-in global streaming client lifecycle (0 overhead when disabled)
// ---------------------------------------------------------------------------

static STREAM_ACTIVE: AtomicBool = AtomicBool::new(false);
static STREAM_CLIENT: OnceLock<Arc<OriginClient>> = OnceLock::new();
static LAST_MILESTONE_MAP: OnceLock<Mutex<String>> = OnceLock::new();
static LOGGED_MENU: AtomicBool = AtomicBool::new(false);
static LOGGED_SPAWN: AtomicBool = AtomicBool::new(false);

struct SpatialTracker {
    last_pos: Option<[f32; 3]>,
    last_ms: u64,
}

static SPATIAL_TRACKER: OnceLock<Mutex<SpatialTracker>> = OnceLock::new();
static SPATIAL_HINTS_SENT: AtomicU64 = AtomicU64::new(0);
static FAILED_INDEXED_READS: AtomicU64 = AtomicU64::new(0);
static EVICTION_GEN: AtomicU64 = AtomicU64::new(0);
static THRASH_TRACKER: OnceLock<Mutex<StreamThrashTracker>> = OnceLock::new();

const THRASH_WINDOW_MS: u64 = 10_000;
const MAX_TRACKED_FETCHES: usize = 256;

/// Rolling 10-second window tracking per-chunk network refetches vs camera travel (meters)
/// for Layer-2 `STREAM_THRASH_OSCILLATION`. Only counts fetches backed by real `net_misses`
/// increments (L1/L2 cache hits never count as refetches).
#[derive(Debug, Default)]
pub struct StreamThrashTracker {
    window_start_ms: u64,
    anchor_pos: Option<[f32; 3]>,
    max_travel_m: f32,
    last_net_misses: u64,
    /// `(ts_ms, chunk_key, chunk_offset, chunk_len)`
    fetches: VecDeque<(u64, u64, u64, u32)>,
}

impl StreamThrashTracker {
    pub fn reset(&mut self) {
        self.window_start_ms = 0;
        self.anchor_pos = None;
        self.max_travel_m = 0.0;
        self.fetches.clear();
    }

    fn prune(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(THRASH_WINDOW_MS);
        while self.fetches.front().is_some_and(|&(ts, _, _, _)| ts < cutoff) {
            self.fetches.pop_front();
        }
    }

    pub fn on_camera_sample(&mut self, now_ms: u64, pos: [f32; 3]) {
        self.prune(now_ms);
        if self.anchor_pos.is_none() || now_ms.saturating_sub(self.window_start_ms) > THRASH_WINDOW_MS {
            self.window_start_ms = now_ms;
            self.anchor_pos = Some(pos);
            self.max_travel_m = 0.0;
            return;
        }
        if let Some(anchor) = self.anchor_pos {
            let dx = pos[0] - anchor[0];
            let dy = pos[1] - anchor[1];
            let dz = pos[2] - anchor[2];
            let dist_m = (dx * dx + dy * dy + dz * dz).sqrt() / 100.0;
            if dist_m.is_finite() {
                self.max_travel_m = self.max_travel_m.max(dist_m);
            }
        }
    }

    pub fn record_chunk_fetch(
        &mut self,
        now_ms: u64,
        file_hash: u64,
        block_idx: u32,
        block_len: u32,
        cur_net_misses: u64,
    ) {
        if cur_net_misses <= self.last_net_misses {
            return;
        }
        self.last_net_misses = cur_net_misses;
        self.prune(now_ms);
        if self.fetches.len() >= MAX_TRACKED_FETCHES {
            self.fetches.pop_front();
        }
        let key = file_hash ^ ((block_idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let offset = (block_idx as u64).saturating_mul(ORIGIN_BLOCK_SIZE as u64);
        self.fetches.push_back((now_ms, key, offset, block_len));
    }

    pub fn build_probe(&self, active: bool, now_ms: u64) -> crate::invariants::StreamThrashProbe {
        if !active {
            return crate::invariants::StreamThrashProbe::default();
        }
        let cutoff = now_ms.saturating_sub(THRASH_WINDOW_MS);
        let mut counts: HashMap<u64, (u64, u64, u64, u64, u32)> = HashMap::new();
        for &(ts, key, off, len) in &self.fetches {
            if ts < cutoff {
                continue;
            }
            let e = counts.entry(key).or_insert((0, ts, ts, off, len));
            e.0 += 1;
            e.1 = e.1.min(ts);
            e.2 = e.2.max(ts);
        }
        let mut best = (0u64, 0u64, 0u64, 0u64, 0u32);
        for &v in counts.values() {
            if v.0 > best.0 {
                best = v;
            }
        }
        let window_secs = if best.0 >= 2 {
            ((best.2.saturating_sub(best.1)) as f32 / 1000.0).max(0.001)
        } else {
            (now_ms.saturating_sub(self.window_start_ms) as f32 / 1000.0).max(0.0)
        };
        crate::invariants::StreamThrashProbe {
            active: true,
            window_secs,
            camera_travel_m: self.max_travel_m,
            max_chunk_refetches: best.0,
            hot_chunk_offset: best.3,
            hot_chunk_len: best.4,
        }
    }
}

/// Records an in-bounds `FStreamFileHandle::read` failure into Layer-2 `ASSET_FALLBACK_BOUND`
/// once in-world past `WORLD_MIN_FRAMES`. Returns `true` iff forwarded to `invariants`.
pub(crate) fn record_stream_read_outcome(
    in_bounds: bool,
    ok: bool,
    in_world: bool,
    world_frames: u64,
) -> bool {
    if !in_bounds || ok {
        return false;
    }
    FAILED_INDEXED_READS.fetch_add(1, Ordering::Relaxed);
    if in_world && world_frames >= crate::invariants::WORLD_MIN_FRAMES {
        crate::invariants::add_asset_fallbacks(in_world, world_frames, 0, 0, 0, 1);
        return true;
    }
    false
}

/// Whether `loadfix.stream_file` is enabled in Layer-4 `opt_registry` (including transitive
/// `loadfix` dependency).
#[inline]
pub(crate) fn opt_enabled() -> bool {
    crate::opt_registry::is_enabled(crate::opt_registry::ids::LOADFIX_STREAM_FILE)
}

#[inline]
pub fn is_active() -> bool {
    STREAM_ACTIVE.load(Ordering::Relaxed)
}

fn resolve_stream_url_from(cmd_switch: Option<String>, env_val: Option<String>) -> Option<String> {
    for candidate in [cmd_switch, env_val].into_iter().flatten() {
        let t = candidate.trim();
        if !t.is_empty() && !t.eq_ignore_ascii_case("off") && !t.eq_ignore_ascii_case("0") {
            return Some(t.to_string());
        }
    }
    None
}

fn resolve_stream_url() -> Option<String> {
    if crate::has_switch("-noarkstream") {
        return None;
    }
    resolve_stream_url_from(
        crate::ue::switch_value("-arkstream="),
        std::env::var("ARK_STREAM_URL").ok(),
    )
}

fn parse_mb_opt(switch_prefix: &str, env_key: &str, default_mb: usize) -> usize {
    if let Some(v) = crate::ue::switch_value(switch_prefix) {
        if let Ok(n) = v.trim().parse::<usize>() {
            return n;
        }
    }
    if let Ok(v) = std::env::var(env_key) {
        if let Ok(n) = v.trim().parse::<usize>() {
            return n;
        }
    }
    default_mb
}

// ---------------------------------------------------------------------------
// Zero-dependency Windows WinHTTP HTTPS Range transport (for `https://*.r2.dev`)
// Dynamically loaded outside DllMain; RAII handle guard ensures zero handle leaks.
// ---------------------------------------------------------------------------

type HInternet = *mut c_void;
type WinHttpOpenFn = unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> HInternet;
type WinHttpSetTimeoutsFn = unsafe extern "system" fn(HInternet, i32, i32, i32, i32) -> i32;
type WinHttpConnectFn = unsafe extern "system" fn(HInternet, *const u16, u16, u32) -> HInternet;
type WinHttpOpenRequestFn = unsafe extern "system" fn(
    HInternet,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    *const *const u16,
    u32,
) -> HInternet;
type WinHttpSendRequestFn = unsafe extern "system" fn(HInternet, *const u16, u32, *const c_void, u32, u32, usize) -> i32;
type WinHttpReceiveResponseFn = unsafe extern "system" fn(HInternet, *mut c_void) -> i32;
type WinHttpQueryHeadersFn = unsafe extern "system" fn(HInternet, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32;
type WinHttpQueryDataAvailableFn = unsafe extern "system" fn(HInternet, *mut u32) -> i32;
type WinHttpReadDataFn = unsafe extern "system" fn(HInternet, *mut c_void, u32, *mut u32) -> i32;
type WinHttpCloseHandleFn = unsafe extern "system" fn(HInternet) -> i32;

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_RAW_HEADERS_CRLF: u32 = 22;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

struct WinHttpApi {
    open: WinHttpOpenFn,
    set_timeouts: WinHttpSetTimeoutsFn,
    connect: WinHttpConnectFn,
    open_req: WinHttpOpenRequestFn,
    send_req: WinHttpSendRequestFn,
    recv_resp: WinHttpReceiveResponseFn,
    query_headers: WinHttpQueryHeadersFn,
    query_avail: WinHttpQueryDataAvailableFn,
    read_data: WinHttpReadDataFn,
    close: WinHttpCloseHandleFn,
}

struct WinHttpGuard<'a>(&'a WinHttpApi, HInternet);
impl Drop for WinHttpGuard<'_> {
    fn drop(&mut self) {
        if !self.1.is_null() {
            unsafe { (self.0.close)(self.1) };
        }
    }
}

fn load_winhttp_api() -> std::io::Result<&'static WinHttpApi> {
    static API: OnceLock<Result<WinHttpApi, String>> = OnceLock::new();
    let res = API.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let dll = crate::ue::wide("winhttp.dll");
        let hmod = unsafe { LoadLibraryW(dll.as_ptr()) };
        if hmod.is_null() {
            return Err("LoadLibraryW(winhttp.dll) failed".into());
        }
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let p = unsafe { GetProcAddress(hmod, concat!($name, "\0").as_ptr()) }
                    .ok_or_else(|| format!("missing winhttp symbol {}", $name))?;
                unsafe { std::mem::transmute::<_, $ty>(p) }
            }};
        }
        Ok(WinHttpApi {
            open: sym!("WinHttpOpen", WinHttpOpenFn),
            set_timeouts: sym!("WinHttpSetTimeouts", WinHttpSetTimeoutsFn),
            connect: sym!("WinHttpConnect", WinHttpConnectFn),
            open_req: sym!("WinHttpOpenRequest", WinHttpOpenRequestFn),
            send_req: sym!("WinHttpSendRequest", WinHttpSendRequestFn),
            recv_resp: sym!("WinHttpReceiveResponse", WinHttpReceiveResponseFn),
            query_headers: sym!("WinHttpQueryHeaders", WinHttpQueryHeadersFn),
            query_avail: sym!("WinHttpQueryDataAvailable", WinHttpQueryDataAvailableFn),
            read_data: sym!("WinHttpReadData", WinHttpReadDataFn),
            close: sym!("WinHttpCloseHandle", WinHttpCloseHandleFn),
        })
    });
    res.as_ref()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.clone()))
}

struct WinHttpRangeTransport;

impl HttpRangeTransport for WinHttpRangeTransport {
    fn get(
        &self,
        url: &HttpOriginUrl,
        req_path: &str,
        range: Option<(u64, u64)>,
    ) -> std::io::Result<HttpRangeResponse> {
        let api = load_winhttp_api()?;
        let ua = crate::ue::wide("ark-stream/1.0");
        let h_sess = unsafe {
            (api.open)(
                ua.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if h_sess.is_null() {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "WinHttpOpen failed"));
        }
        let _sess_guard = WinHttpGuard(api, h_sess);
        unsafe { (api.set_timeouts)(h_sess, 5_000, 5_000, 30_000, 30_000) };

        let host_w = crate::ue::wide(&url.host);
        let h_conn = unsafe { (api.connect)(h_sess, host_w.as_ptr(), url.port, 0) };
        if h_conn.is_null() {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "WinHttpConnect failed"));
        }
        let _conn_guard = WinHttpGuard(api, h_conn);

        let verb_w = crate::ue::wide("GET");
        let path_w = crate::ue::wide(req_path);
        let flags = if url.https { WINHTTP_FLAG_SECURE } else { 0 };
        let h_req = unsafe {
            (api.open_req)(
                h_conn,
                verb_w.as_ptr(),
                path_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                flags,
            )
        };
        if h_req.is_null() {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "WinHttpOpenRequest failed"));
        }
        let _req_guard = WinHttpGuard(api, h_req);

        let extra_headers = range.map(|(s, e)| crate::ue::wide(&format!("Range: bytes={s}-{e}\r\n")));
        let (hdr_ptr, hdr_len) = match &extra_headers {
            Some(w) => (w.as_ptr(), (w.len() - 1) as u32),
            None => (std::ptr::null(), 0),
        };
        if unsafe { (api.send_req)(h_req, hdr_ptr, hdr_len, std::ptr::null(), 0, 0, 0) } == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "WinHttpSendRequest failed"));
        }
        if unsafe { (api.recv_resp)(h_req, std::ptr::null_mut()) } == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "WinHttpReceiveResponse failed"));
        }

        let mut status: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        unsafe {
            (api.query_headers)(
                h_req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status as *mut u32).cast(),
                &mut status_len,
                std::ptr::null_mut(),
            );
        }

        let mut raw_hdr_bytes: u32 = 0;
        unsafe {
            (api.query_headers)(
                h_req,
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                std::ptr::null(),
                std::ptr::null_mut(),
                &mut raw_hdr_bytes,
                std::ptr::null_mut(),
            );
        }
        let mut content_range = None;
        let mut codec_header = None;
        let mut texwire_header = None;
        let mut is_chunk_envelope = false;
        if raw_hdr_bytes > 0 && raw_hdr_bytes <= 65536 {
            let mut wbuf = vec![0u16; (raw_hdr_bytes as usize) / 2 + 1];
            let mut len = raw_hdr_bytes;
            if unsafe {
                (api.query_headers)(
                    h_req,
                    WINHTTP_QUERY_RAW_HEADERS_CRLF,
                    std::ptr::null(),
                    wbuf.as_mut_ptr().cast(),
                    &mut len,
                    std::ptr::null_mut(),
                )
            } != 0
            {
                let text = String::from_utf16_lossy(&wbuf[..(len as usize / 2)]);
                for line in text.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        let val = v.trim();
                        match k.trim().to_ascii_lowercase().as_str() {
                            "content-range" => content_range = Some(val.to_string()),
                            "x-ark-codec" => codec_header = WireCodec::from_str_tag(val),
                            "x-ark-texwire" => texwire_header = TexWireMeta::from_header_value(val).ok(),
                            "x-ark-chunk-envelope" => {
                                is_chunk_envelope = val == "1" || val.eq_ignore_ascii_case("true");
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        let mut body = Vec::new();
        loop {
            let mut avail: u32 = 0;
            if unsafe { (api.query_avail)(h_req, &mut avail) } == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, "WinHttpQueryDataAvailable failed"));
            }
            if avail == 0 {
                break;
            }
            let old_len = body.len();
            body.resize(old_len + avail as usize, 0);
            let mut got: u32 = 0;
            if unsafe {
                (api.read_data)(
                    h_req,
                    body[old_len..].as_mut_ptr().cast(),
                    avail,
                    &mut got,
                )
            } == 0
            {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, "WinHttpReadData failed"));
            }
            body.truncate(old_len + got as usize);
            if got == 0 {
                break;
            }
        }

        Ok(HttpRangeResponse {
            status: status as u16,
            body,
            content_range,
            codec_header,
            texwire_header,
            is_chunk_envelope,
        })
    }
}

/// Connects to the opt-in `ark-stream` origin server if `-arkstream=<url>` or `ARK_STREAM_URL` is set.
/// Returns immediately with zero allocations and zero network I/O when disabled.
pub(super) fn install() {
    if !opt_enabled() {
        return;
    }
    let Some(server_url) = resolve_stream_url() else {
        return;
    };
    if STREAM_CLIENT.get().is_some() {
        STREAM_ACTIVE.store(true, Ordering::Release);
        return;
    }

    let cache_dir = crate::ue::switch_value("-arkstreamcache=")
        .or_else(|| std::env::var("ARK_STREAM_CACHE_DIR").ok())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::exe_dir().join("ark-stream-cache"));

    let max_disk_mb = resolve_l2_disk_mb_from(
        crate::ue::switch_value("-arkstreamcachemb=").as_deref(),
        std::env::var("ARK_STREAM_L2_MB").ok().as_deref(),
        std::env::var("ARK_STREAM_CACHE_MB").ok().as_deref(),
    );
    let max_ram_mb = parse_mb_opt("-arkstreamrammb=", "ARK_STREAM_RAM_MB", 256);
    let base_dir = crate::exe_dir().to_string_lossy().replace('/', "\\");
    let http_transport: Option<Arc<dyn HttpRangeTransport>> =
        if server_url.trim().starts_with("https://") {
            Some(Arc::new(WinHttpRangeTransport))
        } else {
            None
        };

    let cfg = OriginClientConfig {
        server_addr: server_url.clone(),
        base_dir: Some(base_dir),
        disk_cache_dir: Some(cache_dir.clone()),
        max_ram_bytes: max_ram_mb.saturating_mul(1024 * 1024),
        max_disk_bytes: max_disk_mb.saturating_mul(1024 * 1024),
        read_ahead_blocks: 8,
        enable_bg_prefetch: true,
        http_transport,
        ..Default::default()
    };

    let t0 = std::time::Instant::now();
    match OriginClient::connect(cfg) {
        Ok(client) => {
            let m = client.metrics();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let _ = STREAM_CLIENT.set(client);
            STREAM_ACTIVE.store(true, Ordering::Release);
            crate::log(&format!(
                "ark-stream: connected to {server_url} in {ms:.1} ms ({} virtual files, catalog {:.1} KiB wire, L1={} MiB RAM, L2={} MiB disk [restored={} blks, recover={}] @ {})",
                m.catalog_files,
                m.catalog_wire_bytes as f64 / 1024.0,
                max_ram_mb,
                max_disk_mb,
                m.l2_restored_blocks,
                m.l2_corrupt_recoveries,
                cache_dir.display(),
            ));
            crate::diag::event(
                "stream_connected",
                "ark-stream connected",
                &format!(
                    "\"catalog_files\":{},\"catalog_wire_bytes\":{},\"connect_ms\":{:.1},\"disk_cap_mb\":{},\"ram_cap_mb\":{},\"l2_restored_blocks\":{},\"l2_corrupt_recoveries\":{}",
                    m.catalog_files, m.catalog_wire_bytes, ms, max_disk_mb, max_ram_mb, m.l2_restored_blocks, m.l2_corrupt_recoveries
                ),
            );
        }
        Err(e) => {
            crate::log(&format!(
                "ark-stream: failed to connect to {server_url}: {e} (falling back to local disk)"
            ));
        }
    }
}

#[inline]
fn client() -> Option<&'static Arc<OriginClient>> {
    if !is_active() {
        return None;
    }
    STREAM_CLIENT.get()
}

pub(crate) fn file_exists(norm_path: &str) -> bool {
    client().is_some_and(|c| c.file_exists(norm_path))
}

pub(crate) fn dir_exists(norm_path: &str) -> bool {
    client().is_some_and(|c| c.dir_exists(norm_path))
}

pub(crate) fn file_size(norm_path: &str) -> Option<i64> {
    let c = client()?;
    let sz = c.file_size(norm_path);
    (sz >= 0).then_some(sz)
}

pub(crate) fn get_timestamp(norm_path: &str) -> Option<i64> {
    client()?.get_timestamp(norm_path)
}

pub(crate) fn list_dir(norm_dir: &str) -> Option<&'static [DirChild]> {
    client()?.list_dir(norm_dir)
}

pub(crate) fn prefetch_mod_ids(mod_ids: &[u64]) {
    if let Some(c) = client() {
        let _ = c.prefetch_mod_ids(mod_ids);
    }
}

pub(crate) fn open_read(norm_path: &str) -> *mut c_void {
    let Some(c) = client() else {
        return std::ptr::null_mut();
    };
    match c.open_read(norm_path) {
        Some(fh) => FStreamFileHandle::into_raw_with_hash(fh, fnv1a_path_hash(norm_path)),
        None => std::ptr::null_mut(),
    }
}

#[allow(dead_code)]
pub fn metrics() -> Option<OriginClientMetrics> {
    client().map(|c| c.metrics())
}

fn format_metrics_json(tag: &str, map: &str, m: &OriginClientMetrics, disk_fs_bytes: u64) -> String {
    format!(
        "\"milestone\":\"{}\",\"map\":\"{}\",\"files_opened\":{},\"unique_files\":{},\"read_calls\":{},\"raw_served_bytes\":{},\"raw_fetched_bytes\":{},\"wire_fetched_bytes\":{},\"compression_ratio\":{:.2},\"hit_rate_pct\":{:.2},\"l1_hits\":{},\"l2_hits\":{},\"net_misses\":{},\"prefetch_blocks\":{},\"prefetch_hits\":{},\"l1_bytes\":{},\"l2_bytes\":{},\"l2_peak_bytes\":{},\"l2_fs_bytes\":{},\"l2_evictions\":{},\"l2_restored_blocks\":{},\"l2_corrupt_recoveries\":{},\"tcp_reconnects\":{},\"http_range_requests\":{},\"texwire_decoded_blocks\":{},\"rpc_rtts\":{},\"p50_us\":{},\"p95_us\":{},\"p99_us\":{},\"max_us\":{},\"spatial_hints\":{}",
        tag,
        map,
        m.files_opened,
        m.unique_files_opened,
        m.read_calls,
        m.raw_bytes_served,
        m.raw_bytes_fetched,
        m.wire_bytes_fetched,
        m.compression_ratio(),
        m.hit_rate_pct(),
        m.l1_ram_hits,
        m.l2_disk_hits,
        m.net_misses,
        m.prefetch_blocks,
        m.prefetch_hits,
        m.l1_bytes,
        m.l2_bytes,
        m.l2_peak_bytes,
        disk_fs_bytes,
        m.l2_evictions,
        m.l2_restored_blocks,
        m.l2_corrupt_recoveries,
        m.tcp_reconnects,
        m.http_range_requests,
        m.texwire_decoded_blocks,
        m.rpc_round_trips,
        m.p50_us,
        m.p95_us,
        m.p99_us,
        m.max_us,
        SPATIAL_HINTS_SENT.load(Ordering::Relaxed),
    )
}

fn log_milestone(tag: &str, map: &str) {
    let Some(c) = client() else { return };
    let m = c.metrics();
    let fs_bytes = c.measure_disk_bytes_on_fs();
    crate::log(&format!(
        "ark-stream [{tag} map={map}]: opened={} ({} uniq) | served={:.2} MiB | fetched={:.2} MiB raw -> {:.2} MiB wire ({:.2}x) | hit={:.1}% (L1={}, L2={}, Net={}, Prefetch={}/{}) | L2={:.2} MiB (peak {:.2}, fs {:.2}, evict={}) | RTTs={} | lat p50={}us p95={}us p99={}us max={}us",
        m.files_opened,
        m.unique_files_opened,
        m.raw_bytes_served as f64 / 1_048_576.0,
        m.raw_bytes_fetched as f64 / 1_048_576.0,
        m.wire_bytes_fetched as f64 / 1_048_576.0,
        m.compression_ratio(),
        m.hit_rate_pct(),
        m.l1_ram_hits,
        m.l2_disk_hits,
        m.net_misses,
        m.prefetch_hits,
        m.prefetch_blocks,
        m.l2_bytes as f64 / 1_048_576.0,
        m.l2_peak_bytes as f64 / 1_048_576.0,
        fs_bytes as f64 / 1_048_576.0,
        m.l2_evictions,
        m.rpc_round_trips,
        m.p50_us,
        m.p95_us,
        m.p99_us,
        m.max_us,
    ));
    let extra = format_metrics_json(tag, map, &m, fs_bytes);
    crate::diag::event("stream_stats", &format!("stream milestone {tag}"), &extra);
}

/// Called from `bench/probe.rs` when map / loading / pawn state transitions.
/// Logs exact streamed bytes & latency milestones at MainMenu and world spawn, and resets
/// per-map spawn/velocity state on map travel (e.g. TheIsland -> Ragnarok -> Gen2 -> Fjordur).
pub fn on_game_context(map: &str, loading: bool, has_pawn: bool) {
    if !is_active() {
        return;
    }
    let last = LAST_MILESTONE_MAP.get_or_init(|| Mutex::new(String::new()));
    if let Ok(mut g) = last.lock() {
        if !map.is_empty() && !g.eq_ignore_ascii_case(map) {
            *g = map.to_string();
            if !map.eq_ignore_ascii_case("MainMenu") {
                LOGGED_SPAWN.store(false, Ordering::Release);
            }
            if let Some(tracker) = SPATIAL_TRACKER.get() {
                if let Ok(mut t) = tracker.lock() {
                    t.last_pos = None;
                    t.last_ms = 0;
                }
            }
            if let Some(thrash) = THRASH_TRACKER.get() {
                if let Ok(mut t) = thrash.lock() {
                    t.reset();
                }
            }
        }
    }
    if !loading && map.eq_ignore_ascii_case("MainMenu") {
        if !LOGGED_MENU.swap(true, Ordering::AcqRel) {
            log_milestone("main_menu", map);
        }
    }
    if !loading && has_pawn && !map.is_empty() && !map.eq_ignore_ascii_case("MainMenu") {
        if !LOGGED_SPAWN.swap(true, Ordering::AcqRel) {
            log_milestone("world_spawn", map);
        }
    }
}

/// Pure, unit-testable visibility-prioritized sublevel scorer combining `[!CanSee]` frustum
/// checks with distance & predicted velocity:
/// - Visible inside camera frustum (`in_camera_frustum`) receives a `4x` priority boost over
///   `[!CanSee]` behind-camera zones so streaming bandwidth focuses on what the player sees!
pub fn score_sublevel_for_prefetch(
    snap: &VisibilitySnapshot,
    sublevel_xy: (i32, i32),
    pred_xy: (f32, f32),
) -> (bool, f32) {
    let dx = sublevel_xy.0 as f32 - pred_xy.0;
    let dy = sublevel_xy.1 as f32 - pred_xy.1;
    let dist = (dx * dx + dy * dy).sqrt();
    // Sublevel tile half-extent ~100,000 cm (1 km tile)
    let tile_center = [sublevel_xy.0 as f32, sublevel_xy.1 as f32, snap.view_origin[2]];
    let in_view = snap.in_camera_frustum(tile_center, 141_421.0, [100_000.0, 100_000.0, 50_000.0]);
    let effective_score = if in_view { dist * 0.25 } else { dist };
    (in_view, effective_score)
}

/// Called periodically (~500 ms) from Game Thread (`bench/probe.rs`): combines player position
/// and `vis_oracle::latest_snapshot()` camera frustum to drive predictive spatial prefetch.
pub fn tick_spatial_prefetch(player_pos: Option<[f32; 3]>, active_map: &str) {
    let Some(c) = client() else { return };
    if active_map.is_empty() || active_map.eq_ignore_ascii_case("MainMenu") {
        return;
    }
    let vis_data_on = crate::opt_registry::is_enabled(crate::opt_registry::ids::VIS_ORACLE_DATA);
    let snap = if vis_data_on {
        crate::vis_oracle::latest_snapshot()
    } else {
        VisibilitySnapshot::EMPTY
    };
    let pos = if snap.valid {
        snap.view_origin
    } else if let Some(p) = player_pos {
        p
    } else {
        return;
    };
    if !pos[0].is_finite() || !pos[1].is_finite() {
        return;
    }

    let now_ms = crate::diag::elapsed_ms();
    let tracker = SPATIAL_TRACKER.get_or_init(|| {
        Mutex::new(SpatialTracker {
            last_pos: None,
            last_ms: 0,
        })
    });
    let (vx, vy) = {
        let Ok(mut t) = tracker.lock() else { return };
        let dt_ms = now_ms.saturating_sub(t.last_ms);
        if t.last_pos.is_some() && dt_ms < 2000 {
            return;
        }
        let vel = match t.last_pos {
            Some(prev) if dt_ms > 0 => {
                let dt_s = (dt_ms as f32) / 1000.0;
                ((pos[0] - prev[0]) / dt_s, (pos[1] - prev[1]) / dt_s)
            }
            _ => (0.0, 0.0),
        };
        t.last_pos = Some(pos);
        t.last_ms = now_ms;
        vel
    };

    // Feed Layer-2 `STREAM_THRASH_OSCILLATION` on the 2-second cadence (zero hot-path locks).
    let m = c.metrics();
    EVICTION_GEN.store(m.l1_evictions.saturating_add(m.l2_evictions), Ordering::Relaxed);
    let thrash_probe = {
        let tt = THRASH_TRACKER.get_or_init(|| Mutex::new(StreamThrashTracker::default()));
        tt.lock().ok().map(|mut g| {
            g.on_camera_sample(now_ms, pos);
            g.build_probe(true, now_ms)
        })
    };
    if let Some(p) = thrash_probe {
        crate::invariants::publish_stream_thrash(p);
    }

    // Rank active map sublevels using `vis_oracle` camera frustum (`[!CanSee]` deprioritization)
    // + 3-second velocity lookahead, resolving all 13 official map package aliases (`Gen2` ->
    // `genesis2`, `Aberration_P` -> `aberration`, `Aquatica` -> `abyss`, etc.).
    let map_filter = ark_stream::maps::canonical_map_key(active_map)
        .map(str::to_string)
        .unwrap_or_else(|| active_map.to_ascii_lowercase());
    let pred_xy = (pos[0] + vx * 3.0, pos[1] + vy * 3.0);
    let candidates = c.sublevel_candidates(&map_filter);
    if !candidates.is_empty() {
        let mut ranked: Vec<(bool, f32, u32, u32)> = candidates
            .into_iter()
            .filter_map(|(fid, xy, n_blk)| {
                let (in_view, score) = score_sublevel_for_prefetch(&snap, xy, pred_xy);
                // Prioritize visible in-frustum sublevels or near-camera (<3.5 km) tiles
                if in_view || score <= 350_000.0 {
                    Some((in_view, score, fid, n_blk))
                } else {
                    None
                }
            })
            .collect();
        ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut blocks = Vec::with_capacity(12);
        for (_, _, fid, n_blk) in ranked {
            for b in 0..n_blk {
                if blocks.len() >= 12 {
                    break;
                }
                blocks.push((fid, b));
            }
            if blocks.len() >= 12 {
                break;
            }
        }
        if !blocks.is_empty() {
            c.enqueue_prefetch_blocks(blocks);
            SPATIAL_HINTS_SENT.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }

    c.enqueue_spatial_hint(
        pos[0] as i32,
        pos[1] as i32,
        vx as i32,
        vy as i32,
        350_000,
        12,
        map_filter,
    );
    SPATIAL_HINTS_SENT.fetch_add(1, Ordering::Relaxed);
}

/// Logs final streaming telemetry and stops background prefetch threads on deactivation/exit.
pub(super) fn on_deactivate() {
    if !is_active() {
        return;
    }
    let map = LAST_MILESTONE_MAP
        .get()
        .and_then(|m| m.lock().ok().map(|s| s.clone()))
        .unwrap_or_default();
    log_milestone("final", &map);
    if let Some(tt) = THRASH_TRACKER.get() {
        if let Ok(mut g) = tt.lock() {
            let probe = g.build_probe(true, crate::diag::elapsed_ms());
            crate::invariants::publish_stream_thrash(probe);
            g.reset();
        }
    }
    EVICTION_GEN.store(0, Ordering::Relaxed);
    let live = live_handle_count();
    if live > 0 {
        crate::log(&format!("ark-stream: {live} live FStreamFileHandle(s) still held by UE4 across deactivate"));
    }
    if let Some(c) = STREAM_CLIENT.get() {
        c.shutdown();
    }
    STREAM_ACTIVE.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_stream::origin::{OriginIndex, OriginServerHandle, DEFAULT_L2_DISK_MB};
    use ark_stream::server::NetProfile;
    use crate::vis_oracle::math::PlaneGroup;
    use sha2::{Digest, Sha256};

    /// Serializes tests that construct `FStreamFileHandle` and assert exact `LIVE_STREAM_HANDLES`
    /// transitions so parallel `cargo test` runs never race on the process-wide handle counter.
    static HANDLE_TEST_LOCK: Mutex<()> = Mutex::new(());

    unsafe fn vtable_of(raw: *mut c_void) -> &'static IFileHandleVtable {
        let h = raw.cast::<FStreamFileHandle>();
        unsafe { &*(*h).vtable }
    }

    #[test]
    fn stream_file_handle_vtable_matches_ue4_ifilehandle_abi_and_sha256_parity() {
        let _handle_guard = HANDLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("ark-render-stream-vtable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("ARK");
        let cache_dir = base.join("L2Cache");
        let content_dir = root.join("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps");
        std::fs::create_dir_all(&content_dir).unwrap();

        let payload: Vec<u8> = (0usize..(512 * 1024 + 173))
            .map(|i| ((i.wrapping_mul(31) ^ (i >> 5)) & 0xff) as u8)
            .collect();
        let want_sha: [u8; 32] = Sha256::digest(&payload).into();
        std::fs::write(content_dir.join("A1_Near_WIP.umap"), &payload).unwrap();

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();

        let cap_bytes = 200 * 1024;
        let cli = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            base_dir: Some(format!(r"{}\ShooterGame\Binaries\Win64", root.display())),
            disk_cache_dir: Some(cache_dir.clone()),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: cap_bytes,
            read_ahead_blocks: 2,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();

        let rel = "../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap";
        let fh = cli.open_read(rel).unwrap();
        let before_live = live_handle_count();
        let raw = FStreamFileHandle::into_raw(fh);
        assert_eq!(live_handle_count(), before_live + 1);

        let h = raw.cast::<FStreamFileHandle>();
        let vt = unsafe { vtable_of(raw) };

        // Exact 7-slot MSVC x64 IFileHandle ABI verification
        assert_eq!(unsafe { (vt.size)(h) }, payload.len() as i64);
        assert_eq!(unsafe { (vt.tell)(h) }, 0);
        // Write always returns false
        let dummy = [1u8, 2, 3];
        assert!(!unsafe { (vt.write)(h, dummy.as_ptr(), 3) });
        // 0-byte read returns true even with null dst
        assert!(unsafe { (vt.read)(h, std::ptr::null_mut(), 0) });
        // Negative or null non-zero read fails
        let mut tmp = [0u8; 16];
        assert!(!unsafe { (vt.read)(h, tmp.as_mut_ptr(), -1) });
        assert!(!unsafe { (vt.read)(h, std::ptr::null_mut(), 8) });

        // Read entire 512+ KiB file in UE4 1 KiB InternalPrecache slices & verify SHA-256
        let mut full = Vec::with_capacity(payload.len());
        let mut chunk = [0u8; 1024];
        while (unsafe { (vt.tell)(h) } as usize) < payload.len() {
            let rem = payload.len() - unsafe { (vt.tell)(h) } as usize;
            let n = rem.min(chunk.len());
            assert!(unsafe { (vt.read)(h, chunk.as_mut_ptr(), n as i64) });
            full.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(Sha256::digest(&full).as_slice(), &want_sha);
        // EOF returns false
        assert!(!unsafe { (vt.read)(h, chunk.as_mut_ptr(), 1) });

        // Seek & SeekFromEnd edge cases + partial read near EOF
        assert!(!unsafe { (vt.seek)(h, -1) });
        assert!(!unsafe { (vt.seek_from_end)(h, 1) });
        assert!(!unsafe { (vt.seek_from_end)(h, -(payload.len() as i64) - 1) });
        assert!(unsafe { (vt.seek_from_end)(h, -12) });
        assert_eq!(unsafe { (vt.tell)(h) }, (payload.len() - 12) as i64);
        let mut tail = [0xEEu8; 20];
        assert!(!unsafe { (vt.read)(h, tail.as_mut_ptr(), 20) });
        assert_eq!(&tail[..12], &payload[payload.len() - 12..]);
        assert_eq!(&tail[12..], &[0xEEu8; 8]);
        assert_eq!(unsafe { (vt.tell)(h) }, payload.len() as i64);

        // Scalar deleting destructor (flags = 1) frees handle and decrements count
        let ret = unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        assert_eq!(ret, raw);
        assert_eq!(live_handle_count(), before_live);

        // Verify hard disk LRU cap on real filesystem
        let on_fs = cli.measure_disk_bytes_on_fs();
        assert!(on_fs <= cap_bytes as u64, "L2 disk cap exceeded: {on_fs} > {cap_bytes}");

        cli.shutdown();
        srv.stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn graceful_fallback_when_stream_url_unset() {
        assert_eq!(resolve_stream_url_from(None, None), None);
        assert_eq!(resolve_stream_url_from(Some("".into()), Some("  ".into())), None);
        assert_eq!(resolve_stream_url_from(Some("off".into()), None), None);
        assert_eq!(
            resolve_stream_url_from(Some("127.0.0.1:17780".into()), None).as_deref(),
            Some("127.0.0.1:17780")
        );
        assert_eq!(
            resolve_stream_url_from(None, Some("127.0.0.1:17780".into())).as_deref(),
            Some("127.0.0.1:17780")
        );
        assert!(!is_active());
        assert_eq!(DEFAULT_L2_DISK_MB, 3072);
        assert_eq!(resolve_l2_disk_mb_from(None, None, None), 3072);
        assert_eq!(resolve_l2_disk_mb_from(None, Some("4096"), Some("1024")), 4096);
        assert!(!file_exists(r"c:\ark\shootergame\content\missing.uasset"));
        assert_eq!(file_size(r"c:\ark\shootergame\content\missing.uasset"), None);
        assert!(open_read(r"c:\ark\shootergame\content\missing.uasset").is_null());
    }

    #[test]
    fn visibility_oracle_prioritizes_visible_sublevels_over_unseen_behind_camera() {
        // Camera at (0,0,0) looking along +X (outward-normal frustum planes: dot(n, p) - w > 0 = outside)
        let mut snap = VisibilitySnapshot::EMPTY;
        snap.valid = true;
        snap.view_origin = [0.0, 0.0, 0.0];
        snap.num_view_groups = 1;
        // Plane 0: near plane at x >= 10 (outward normal -X, w = -10)
        // Plane 1: far plane at x <= 500_000 (outward normal +X, w = 500_000)
        // Plane 2/3: |y| <= x (left/right 90 deg FOV)
        snap.view_groups[0] = PlaneGroup::from_permuted(
            [-1.0, 1.0, -0.7071, -0.7071],
            [0.0, 0.0, 0.7071, -0.7071],
            [0.0, 0.0, 0.0, 0.0],
            [-10.0, 500_000.0, 0.0, 0.0],
        );

        // Two equidistant sublevels: one in front (+X = +200k), one behind (-X = -200k = [!CanSee])
        let (vis_front, score_front) = score_sublevel_for_prefetch(&snap, (200_000, 0), (0.0, 0.0));
        let (vis_back, score_back) = score_sublevel_for_prefetch(&snap, (-200_000, 0), (0.0, 0.0));
        assert!(vis_front, "sublevel ahead of camera must be visible");
        assert!(!vis_back, "sublevel behind camera must be [!CanSee]");
        assert!(
            score_front < score_back,
            "visible sublevel ({score_front}) must strictly outrank behind-camera [!CanSee] sublevel ({score_back})"
        );
    }

    #[test]
    fn all_13_maps_and_workshop_mods_stream_via_ifilehandle_vtable_and_spatial_prefetch() {
        let _handle_guard = HANDLE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("ark-render-stream-all13-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("ARK");

        let maps: &[(&str, &str, &str)] = &[
            ("TheIsland", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap", "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap"),
            ("TheCenter", "ShooterGame/Content/Mods/TheCenter/TheCenter.umap", "ShooterGame/Content/Mods/TheCenter/TheCenter_A2_Near.umap"),
            ("ScorchedEarth_P", "ShooterGame/Content/Maps/ScorchedEarth/ScorchedEarth_P.umap", "ShooterGame/Content/Maps/ScorchedEarth/SE_A1_Near.umap"),
            ("Ragnarok", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap", "ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok_G5_UW_Near_1.umap"),
            ("Aberration_P", "ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap", "ShooterGame/SeekFreeContent/Maps/Aberration/AB_A1_Near.umap"),
            ("Extinction", "ShooterGame/SeekFreeContent/Maps/Extinction/Extinction.umap", "ShooterGame/SeekFreeContent/Maps/Extinction/A2_Near.umap"),
            ("Valguero_P", "ShooterGame/Content/Mods/Valguero/Valguero_P.umap", "ShooterGame/Content/Mods/Valguero/Valguero_B2_Near.umap"),
            ("Genesis", "ShooterGame/SeekFreeContent/Maps/Genesis/Genesis.umap", "ShooterGame/SeekFreeContent/Maps/Genesis/A1_Near_Lunar.umap"),
            ("CrystalIsles", "ShooterGame/Content/Mods/CrystalIsles/CrystalIsles.umap", "ShooterGame/Content/Mods/CrystalIsles/CI_A3_Near.umap"),
            ("Gen2", "ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap", "ShooterGame/SeekFreeContent/Maps/Genesis2/A10_Near_Eden_2.umap"),
            ("LostIsland", "ShooterGame/Content/Mods/LostIsland/LostIsland.umap", "ShooterGame/Content/Mods/LostIsland/LI_B1_Near.umap"),
            ("Fjordur", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/Fjordur.umap", "ShooterGame/SeekFreeContent/Mods/FjordurOfficial/FJ_A2_Near.umap"),
            ("Aquatica", "ShooterGame/SeekFreeContent/Maps/Abyss/Aquatica.umap", "ShooterGame/SeekFreeContent/Maps/Abyss/AQ_A5_Near.umap"),
        ];

        for (i, &(_, main_p, sub_p)) in maps.iter().enumerate() {
            for p in [main_p, sub_p] {
                let full = root.join(p);
                std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                let data: Vec<u8> = (0usize..4096).map(|k| ((k + i * 17) & 0xff) as u8).collect();
                std::fs::write(&full, &data).unwrap();
            }
            // Dead DX10 .sm4 companion that must be excluded from virtual catalog
            std::fs::write(root.join(format!("{main_p}.sm4")), b"SM4_DEAD").unwrap();
        }
        // Workshop mod descriptor + asset
        let mod_asset = "ShooterGame/Content/Mods/1404697612/PrimalGameData_BP.uasset";
        let mod_desc = "ShooterGame/Content/Mods/1404697612.mod";
        std::fs::create_dir_all(root.join("ShooterGame/Content/Mods/1404697612")).unwrap();
        std::fs::write(root.join(mod_desc), b"WORKSHOP_MOD_DESC").unwrap();
        std::fs::write(root.join(mod_asset), vec![0x7Au8; 2048]).unwrap();

        let idx = Arc::new(OriginIndex::scan(&root, true).unwrap());
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
        let cli = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            base_dir: Some(format!(r"{}\ShooterGame\Binaries\Win64", root.display())),
            disk_cache_dir: None,
            max_ram_bytes: 8 * 1024 * 1024,
            max_disk_bytes: 0,
            read_ahead_blocks: 0,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();

        // Stream every one of the 13 maps through FStreamFileHandle's 7-slot MSVC x64 vtable
        for (i, &(pkg, main_p, sub_p)) in maps.iter().enumerate() {
            let rel_mixed = format!("../../../{}", main_p.to_ascii_uppercase());
            assert!(cli.file_exists(&rel_mixed), "{pkg} case-insensitive exists failed");
            assert!(!cli.file_exists(&format!("../../../{main_p}.sm4")), "{pkg} .sm4 must be excluded");

            let fh = cli.open_read(&rel_mixed).unwrap();
            let raw = FStreamFileHandle::into_raw(fh);
            let h = raw.cast::<FStreamFileHandle>();
            let vt = unsafe { vtable_of(raw) };
            assert_eq!(unsafe { (vt.size)(h) }, 4096);
            let mut buf = vec![0u8; 4096];
            assert!(unsafe { (vt.read)(h, buf.as_mut_ptr(), 4096) });
            let want: Vec<u8> = (0usize..4096).map(|k| ((k + i * 17) & 0xff) as u8).collect();
            assert_eq!(buf, want, "payload parity mismatch on {pkg}");
            let _ = unsafe { (vt.scalar_deleting_dtor)(h, 1) };

            // Canonical map_filter resolves sublevel candidates for every one of the 13 UE4 map names
            let canon = ark_stream::maps::canonical_map_key(pkg).unwrap();
            let cands = cli.sublevel_candidates(canon);
            assert_eq!(cands.len(), 1, "expected 1 spatial sublevel for {pkg} ({sub_p})");
        }

        // Workshop mod descriptor (.mod) + mod asset open & read cleanly via vtable
        for &(p, expected_len) in &[(mod_desc, 17i64), (mod_asset, 2048i64)] {
            let fh = cli.open_read(&format!("../../../{p}")).unwrap();
            let raw = FStreamFileHandle::into_raw(fh);
            let h = raw.cast::<FStreamFileHandle>();
            let vt = unsafe { vtable_of(raw) };
            assert_eq!(unsafe { (vt.size)(h) }, expected_len);
            let _ = unsafe { (vt.scalar_deleting_dtor)(h, 1) };
        }

        cli.shutdown();
        srv.stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stream_file_opt_registry_gating_and_layer2_traps_work_without_false_positives() {
        use crate::invariants::{InvariantCode, UniversalConservationProbes, evaluate_invariants};
        use crate::opt_registry::{self, OptOverrideConfig, OPT_REGISTRY, ids};

        // 1. Per-domain opt_registry gating for loadfix.stream_file (BootOnly leaf under loadfix).
        assert!(opt_enabled(), "loadfix.stream_file must default to enabled");
        let idx_of = |id: &str| OPT_REGISTRY.iter().position(|d| d.id == id).unwrap();
        let disable_leaf = OptOverrideConfig::from_env_fn(|k| {
            (k == "ARK_OPT_DISABLE").then(|| ids::LOADFIX_STREAM_FILE.to_string())
        });
        let s_leaf = opt_registry::evaluate_opt_states(&OPT_REGISTRY, &disable_leaf);
        assert!(s_leaf[idx_of(ids::LOADFIX)], "disabling leaf must keep parent loadfix on");
        assert!(!s_leaf[idx_of(ids::LOADFIX_STREAM_FILE)]);

        let disable_parent = OptOverrideConfig::from_env_fn(|k| {
            (k == "ARK_OPT_DISABLE").then(|| ids::LOADFIX.to_string())
        });
        let s_parent = opt_registry::evaluate_opt_states(&OPT_REGISTRY, &disable_parent);
        assert!(!s_parent[idx_of(ids::LOADFIX)] && !s_parent[idx_of(ids::LOADFIX_STREAM_FILE)]);

        // 2. ASSET_FALLBACK_BOUND feed: EOF/partial/pre-world failures emit 0 traps; real in-world
        //    in-bounds failure trips ASSET_FALLBACK_BOUND.
        {
            let _inv_lock = crate::invariants::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            crate::invariants::on_activate();
            assert!(!record_stream_read_outcome(false, false, true, 500), "EOF/partial read is not a failure");
            assert!(!record_stream_read_outcome(true, true, true, 500), "successful read is not a failure");
            assert!(!record_stream_read_outcome(true, false, false, 0), "menu/load read must not trip");
            assert!(!record_stream_read_outcome(true, false, true, 50), "early frames (<100) must not trip");
            assert!(evaluate_invariants(&crate::invariants::snapshot()).is_empty());

            assert!(record_stream_read_outcome(true, false, true, 150));
            let codes: Vec<InvariantCode> = evaluate_invariants(&crate::invariants::snapshot())
                .into_iter()
                .map(|f| f.code)
                .collect();
            assert_eq!(codes, vec![InvariantCode::AssetFallbackBound]);
            crate::invariants::on_activate();
        }

        // 3. STREAM_THRASH_OSCILLATION tracker: L1/L2 hits & fast flight emit 0 traps; 3+ net
        //    refetches of the same chunk within 10 s while camera moves < 50 m trips the trap.
        let mut tt = StreamThrashTracker::default();
        let file_h = fnv1a_path_hash("shootergame/content/test.uasset");
        tt.on_camera_sample(1_000, [0.0, 0.0, 0.0]);
        // Repeated reads with unchanged net_misses (L1/L2 hits) -> 0 refetches.
        tt.record_chunk_fetch(1_500, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 0);
        tt.record_chunk_fetch(2_000, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 0);
        tt.record_chunk_fetch(2_500, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 0);
        let mut probes = UniversalConservationProbes::EMPTY;
        probes.stream_thrash = tt.build_probe(true, 2_500);
        assert_eq!(probes.stream_thrash.max_chunk_refetches, 0);
        assert!(evaluate_invariants(&probes).is_empty());

        // 3 confirmed network refetches of block 4 within 4 s while camera moves only 10 m (1000 UU) -> TRIPS!
        tt.on_camera_sample(4_000, [1000.0, 0.0, 0.0]);
        tt.record_chunk_fetch(3_000, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 1);
        tt.record_chunk_fetch(4_500, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 2);
        tt.record_chunk_fetch(6_000, file_h, 4, ORIGIN_BLOCK_SIZE as u32, 3);
        probes.stream_thrash = tt.build_probe(true, 6_000);
        assert_eq!(probes.stream_thrash.max_chunk_refetches, 3);
        assert_eq!(probes.stream_thrash.hot_chunk_offset, 4 * ORIGIN_BLOCK_SIZE as u64);
        let codes: Vec<InvariantCode> = evaluate_invariants(&probes).into_iter().map(|f| f.code).collect();
        assert_eq!(codes, vec![InvariantCode::StreamThrashOscillation]);

        // Fast camera flight (> 50 m = > 5000 UU) in the same window excludes thrash -> 0 traps.
        tt.on_camera_sample(6_500, [10_000.0, 0.0, 0.0]);
        probes.stream_thrash = tt.build_probe(true, 6_500);
        assert!(probes.stream_thrash.camera_travel_m >= 50.0);
        assert!(evaluate_invariants(&probes).is_empty(), "fast flight must not false-positive");
    }
}
