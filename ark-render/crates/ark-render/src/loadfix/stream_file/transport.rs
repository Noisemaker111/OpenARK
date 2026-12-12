//! Pooled zero-dependency WinHTTP Range transport (for `https://*.r2.dev` and plain
//! loopback HTTP in tests).
//!
//! The previous transport opened a fresh WinHTTP session + connection on every `get`,
//! forcing a TCP (and for HTTPS, TLS) handshake plus full handle teardown per range
//! request. This transport instead:
//! - opens ONE WinHTTP session per transport instance (redirect policy `NEVER`, so a
//!   hostile/buggy origin can never bounce the client to a different server),
//! - pools up to [`MAX_POOLED_CONNS`] connection handles keyed by `(host, port, https)`;
//!   a connection is checked out exclusively per request through a [`PooledConnGuard`],
//!   so the pool mutex is only held for checkout/return, never across network I/O,
//! - closes (evicts) a pooled connection on any transport-level failure instead of
//!   returning a possibly-stale handle, and retries once on a fresh connection,
//! - bounds every response body (see [`response_cap`]) and never allocates based on a
//!   server-supplied availability count: reads go through a fixed scratch buffer,
//! - RAII-closes every handle: session on transport drop, idle connections on pool
//!   close, request handles per request.
//!
//! Dynamically loaded outside DllMain; all entry points are thread-safe.

use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ark_stream::http_origin::{HttpOriginUrl, HttpRangeResponse, HttpRangeTransport};
use ark_stream::texwire_meta::{TexWireMeta, WireCodec};

// ---------------------------------------------------------------------------
// WinHTTP dynamic API (winhttp.dll loaded at runtime, as before)
// ---------------------------------------------------------------------------

pub(super) type HInternet = *mut c_void;
type WinHttpOpenFn = unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> HInternet;
type WinHttpSetTimeoutsFn = unsafe extern "system" fn(HInternet, i32, i32, i32, i32) -> i32;
type WinHttpSetOptionFn = unsafe extern "system" fn(HInternet, u32, *mut c_void, u32) -> i32;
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

pub(super) const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
pub(super) const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_RAW_HEADERS_CRLF: u32 = 22;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
// winhttp.h: WINHTTP_OPTION_REDIRECT_POLICY = 88, ..._NEVER = 0,
// WINHTTP_OPTION_MAX_CONNS_PER_SERVER = 73.
const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
const WINHTTP_OPTION_REDIRECT_POLICY_NEVER: u32 = 0;
const WINHTTP_OPTION_MAX_CONNS_PER_SERVER: u32 = 73;

/// Idle pooled connection handles retained per transport. Concurrent demand beyond
/// this cap uses a transient (unpooled, closed after the request) connection instead
/// of blocking, so checkout never waits on the pool mutex.
pub(crate) const MAX_POOLED_CONNS: usize = 4;
/// Absolute ceiling for any single response body. Legitimate bodies are a catalog
/// (a few MiB), `/healthz`, or `/v1/blocks` (server-advertised <= 1024 blocks of
/// 64 KiB raw, wire <= ~68 MiB); 128 MiB covers all of those with headroom while
/// still bounding a bad server that streams forever.
pub(crate) const MAX_RESPONSE_BYTES: u64 = 128 << 20;
/// Slack over the exact requested range length for envelope framing.
const RANGE_SLACK_BYTES: u64 = 1 << 20;
/// Fixed read scratch: the server's claimed availability is never trusted for sizing.
const READ_SCRATCH_BYTES: usize = 128 * 1024;
const MAX_RAW_HEADERS_BYTES: u32 = 65536;

/// Body-size cap for one request. A `Range` response must not exceed the requested
/// length (plus framing slack); everything else is bounded by the absolute ceiling.
pub(crate) fn response_cap(range: Option<(u64, u64)>, absolute: u64) -> u64 {
    match range {
        Some((start, end)) if end >= start => (end - start + 1)
            .saturating_add(RANGE_SLACK_BYTES)
            .min(absolute),
        _ => absolute,
    }
}

pub(super) struct WinHttpApi {
    pub(super) open: WinHttpOpenFn,
    pub(super) set_timeouts: WinHttpSetTimeoutsFn,
    pub(super) set_option: WinHttpSetOptionFn,
    pub(super) connect: WinHttpConnectFn,
    pub(super) open_req: WinHttpOpenRequestFn,
    pub(super) send_req: WinHttpSendRequestFn,
    pub(super) recv_resp: WinHttpReceiveResponseFn,
    pub(super) query_headers: WinHttpQueryHeadersFn,
    pub(super) query_avail: WinHttpQueryDataAvailableFn,
    pub(super) read_data: WinHttpReadDataFn,
    pub(super) close: WinHttpCloseHandleFn,
}

pub(super) fn load_winhttp_api() -> io::Result<&'static WinHttpApi> {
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
            set_option: sym!("WinHttpSetOption", WinHttpSetOptionFn),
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
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.clone()))
}

/// RAII handle guard for per-request handles (closed on drop, including error paths).
pub(super) struct WinHttpGuard(pub(super) &'static WinHttpApi, pub(super) HInternet);
impl Drop for WinHttpGuard {
    fn drop(&mut self) {
        if !self.1.is_null() {
            unsafe { (self.0.close)(self.1) };
        }
    }
}

// ---------------------------------------------------------------------------
// Session (one per transport, RAII-closed on transport drop)
// ---------------------------------------------------------------------------

struct SessionSlot {
    api: &'static WinHttpApi,
    handle: HInternet,
}

// SAFETY: the handle is only dereferenced through WinHTTP calls. A session handle is
// used concurrently only to mint independent request/connection handles; each pooled
// connection handle itself is checked out to exactly one request at a time.
unsafe impl Send for SessionSlot {}
unsafe impl Sync for SessionSlot {}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.close)(self.handle) };
        }
    }
}

// ---------------------------------------------------------------------------
// Connection pool (short lock hold; never held across I/O)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
struct ConnKey {
    host: String,
    port: u16,
    https: bool,
}

struct PooledConn {
    key: ConnKey,
    handle: HInternet,
}

// SAFETY: a pooled connection handle is only ever used through WinHTTP calls while
// checked out to exactly one request (see PooledConnGuard); the pool mutex only
// transfers ownership between threads.
unsafe impl Send for PooledConn {}
unsafe impl Sync for PooledConn {}

struct PoolState {
    idle: Vec<PooledConn>,
    /// Idle + checked-out pooled connections owned by this pool.
    pooled_live: usize,
    closed: bool,
}

struct PoolInner {
    state: Mutex<PoolState>,
    /// Resolved on first successful `get` (checkout only happens after API load).
    close_fn: OnceLock<WinHttpCloseHandleFn>,
}

impl PoolInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close_conn(&self, handle: HInternet) {
        if handle.is_null() {
            return;
        }
        if let Some(close) = self.close_fn.get() {
            unsafe { close(handle) };
        }
    }

    /// Drains and closes every idle connection; called on transport drop.
    fn close_idle(&self) {
        let drained: Vec<PooledConn> = {
            let mut st = self.lock();
            st.closed = true;
            st.pooled_live -= st.idle.len();
            std::mem::take(&mut st.idle)
        };
        for conn in drained {
            self.close_conn(conn.handle);
        }
    }
}

/// Exclusive per-request checkout of one pooled (or transient-overflow) connection.
/// Dropping the guard returns a still-valid pooled connection to the pool, or closes
/// it (transient, invalidated, pool full/closed). The pool lock is held only inside
/// `Drop`, never across the request I/O this guard exists to scope.
struct PooledConnGuard {
    pool: Arc<PoolInner>,
    conn: Option<PooledConn>,
    pooled: bool,
    valid: bool,
    /// Set when a pooled connection is evicted instead of returned (stale/dead).
    evicted: Arc<AtomicU64>,
}

impl PooledConnGuard {
    fn handle(&self) -> HInternet {
        self.conn.as_ref().map_or(std::ptr::null_mut(), |c| c.handle)
    }

    /// Marks the connection unusable (send/receive/read failure, oversize body):
    /// it will be closed on drop and counted as an eviction if it was pooled.
    fn invalidate(&mut self) {
        self.valid = false;
    }
}

impl Drop for PooledConnGuard {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else { return };
        let mut close_it = !self.valid || !self.pooled;
        if self.valid && self.pooled {
            let mut st = self.pool.lock();
            if !st.closed && st.idle.len() < MAX_POOLED_CONNS {
                st.idle.push(conn);
                return;
            }
            close_it = true;
        }
        if self.pooled && !self.valid {
            self.evicted.fetch_add(1, Ordering::Relaxed);
        }
        if self.pooled {
            self.pool.lock().pooled_live -= 1;
        }
        if close_it {
            self.pool.close_conn(conn.handle);
        }
    }
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WinHttpTransportStats {
    pub sessions_opened: u64,
    pub connections_opened: u64,
    pub pooled_reuses: u64,
    pub requests_completed: u64,
    pub conn_evictions: u64,
    pub body_bytes: u64,
}

pub(crate) struct WinHttpRangeTransport {
    session: OnceLock<Result<SessionSlot, String>>,
    pool: Arc<PoolInner>,
    max_response_bytes: u64,
    sessions_opened: AtomicU64,
    connections_opened: AtomicU64,
    pooled_reuses: AtomicU64,
    requests_completed: AtomicU64,
    /// Shared with every minted guard so evictions are counted from guard `Drop`.
    conn_evictions: Arc<AtomicU64>,
    body_bytes: AtomicU64,
}

impl WinHttpRangeTransport {
    pub(crate) fn new() -> Self {
        Self::with_max_response_bytes(MAX_RESPONSE_BYTES)
    }

    pub(super) fn with_max_response_bytes(max_response_bytes: u64) -> Self {
        Self {
            session: OnceLock::new(),
            pool: Arc::new(PoolInner {
                state: Mutex::new(PoolState {
                    idle: Vec::new(),
                    pooled_live: 0,
                    closed: false,
                }),
                close_fn: OnceLock::new(),
            }),
            max_response_bytes,
            sessions_opened: AtomicU64::new(0),
            connections_opened: AtomicU64::new(0),
            pooled_reuses: AtomicU64::new(0),
            requests_completed: AtomicU64::new(0),
            conn_evictions: Arc::new(AtomicU64::new(0)),
            body_bytes: AtomicU64::new(0),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn stats(&self) -> WinHttpTransportStats {
        WinHttpTransportStats {
            sessions_opened: self.sessions_opened.load(Ordering::Relaxed),
            connections_opened: self.connections_opened.load(Ordering::Relaxed),
            pooled_reuses: self.pooled_reuses.load(Ordering::Relaxed),
            requests_completed: self.requests_completed.load(Ordering::Relaxed),
            conn_evictions: self.conn_evictions.load(Ordering::Relaxed),
            body_bytes: self.body_bytes.load(Ordering::Relaxed),
        }
    }

    fn session(&self, api: &'static WinHttpApi) -> io::Result<HInternet> {
        let slot = self.session.get_or_init(|| {
            let ua = crate::ue::wide("ark-stream/1.0");
            let handle = unsafe {
                (api.open)(
                    ua.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                )
            };
            if handle.is_null() {
                return Err("WinHttpOpen failed".into());
            }
            unsafe { (api.set_timeouts)(handle, 5_000, 5_000, 30_000, 30_000) };
            // Fail closed: never follow redirects (a 3xx is returned to the caller as
            // a plain status, and it can never bounce the client to another server).
            let mut policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            if unsafe {
                (api.set_option)(
                    handle,
                    WINHTTP_OPTION_REDIRECT_POLICY,
                    std::ptr::from_mut(&mut policy).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
            } == 0
            {
                unsafe { (api.close)(handle) };
                return Err("WinHttpSetOption(REDIRECT_POLICY=NEVER) failed".into());
            }
            let mut max_conns = MAX_POOLED_CONNS as u32;
            unsafe {
                (api.set_option)(
                    handle,
                    WINHTTP_OPTION_MAX_CONNS_PER_SERVER,
                    std::ptr::from_mut(&mut max_conns).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
            self.sessions_opened.fetch_add(1, Ordering::Relaxed);
            Ok(SessionSlot { api, handle })
        });
        match slot {
            Ok(s) => Ok(s.handle),
            Err(e) => Err(io::Error::new(io::ErrorKind::Other, e.clone())),
        }
    }

    fn checkout(&self, api: &'static WinHttpApi, session: HInternet, key: &ConnKey) -> io::Result<PooledConnGuard> {
        let _ = self.pool.close_fn.set(api.close);
        let mut pooled = false;
        {
            let mut st = self.pool.lock();
            if let Some(pos) = st.idle.iter().position(|c| &c.key == key) {
                let conn = st.idle.swap_remove(pos);
                self.pooled_reuses.fetch_add(1, Ordering::Relaxed);
                return Ok(PooledConnGuard {
                    pool: Arc::clone(&self.pool),
                    conn: Some(conn),
                    pooled: true,
                    valid: true,
                    evicted: self.eviction_counter(),
                });
            }
            if st.pooled_live < MAX_POOLED_CONNS {
                st.pooled_live += 1;
                pooled = true;
            }
        }
        // Connect outside the pool lock.
        let host_w = crate::ue::wide(&key.host);
        let handle = unsafe { (api.connect)(session, host_w.as_ptr(), key.port, 0) };
        if handle.is_null() {
            if pooled {
                self.pool.lock().pooled_live -= 1;
            }
            return Err(io::Error::new(io::ErrorKind::Other, "WinHttpConnect failed"));
        }
        self.connections_opened.fetch_add(1, Ordering::Relaxed);
        Ok(PooledConnGuard {
            pool: Arc::clone(&self.pool),
            conn: Some(PooledConn {
                key: key.clone(),
                handle,
            }),
            pooled,
            valid: true,
            evicted: self.eviction_counter(),
        })
    }

    fn eviction_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.conn_evictions)
    }

    fn attempt(
        &self,
        api: &'static WinHttpApi,
        session: HInternet,
        url: &HttpOriginUrl,
        req_path: &str,
        range: Option<(u64, u64)>,
    ) -> io::Result<HttpRangeResponse> {
        let key = ConnKey {
            host: url.host.to_ascii_lowercase(),
            port: url.port,
            https: url.https,
        };
        let mut guard = self.checkout(api, session, &key)?;
        let h_conn = guard.handle();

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
            guard.invalidate();
            return Err(io::Error::new(io::ErrorKind::Other, "WinHttpOpenRequest failed"));
        }
        let _req_guard = WinHttpGuard(api, h_req);

        let extra_headers = range.map(|(s, e)| crate::ue::wide(&format!("Range: bytes={s}-{e}\r\n")));
        let (hdr_ptr, hdr_len) = match &extra_headers {
            Some(w) => (w.as_ptr(), (w.len() - 1) as u32),
            None => (std::ptr::null(), 0),
        };
        if unsafe { (api.send_req)(h_req, hdr_ptr, hdr_len, std::ptr::null(), 0, 0, 0) } == 0 {
            guard.invalidate();
            return Err(io::Error::new(io::ErrorKind::Other, "WinHttpSendRequest failed"));
        }
        if unsafe { (api.recv_resp)(h_req, std::ptr::null_mut()) } == 0 {
            guard.invalidate();
            return Err(io::Error::new(io::ErrorKind::Other, "WinHttpReceiveResponse failed"));
        }

        let mut status: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        unsafe {
            (api.query_headers)(
                h_req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                std::ptr::from_mut(&mut status).cast(),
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
        if raw_hdr_bytes > 0 && raw_hdr_bytes <= MAX_RAW_HEADERS_BYTES {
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

        // Bounded body read: never size an allocation from the server-claimed
        // availability, never exceed the per-request cap.
        let cap = response_cap(range, self.max_response_bytes);
        let mut body: Vec<u8> = Vec::new();
        let mut scratch = vec![0u8; READ_SCRATCH_BYTES];
        loop {
            let mut avail: u32 = 0;
            if unsafe { (api.query_avail)(h_req, &mut avail) } == 0 {
                guard.invalidate();
                return Err(io::Error::new(io::ErrorKind::Other, "WinHttpQueryDataAvailable failed"));
            }
            if avail == 0 {
                break;
            }
            let remaining = cap.saturating_sub(body.len() as u64);
            if remaining == 0 {
                guard.invalidate();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("WinHTTP response body exceeds {cap} byte cap"),
                ));
            }
            let want = (avail as usize).min(READ_SCRATCH_BYTES).min(remaining as usize);
            let mut got: u32 = 0;
            if unsafe { (api.read_data)(h_req, scratch.as_mut_ptr().cast(), want as u32, &mut got) } == 0 {
                guard.invalidate();
                return Err(io::Error::new(io::ErrorKind::Other, "WinHttpReadData failed"));
            }
            if got as usize > want {
                guard.invalidate();
                return Err(io::Error::new(io::ErrorKind::Other, "WinHttpReadData returned more than requested"));
            }
            body.extend_from_slice(&scratch[..got as usize]);
            if got == 0 {
                break;
            }
        }

        self.requests_completed.fetch_add(1, Ordering::Relaxed);
        self.body_bytes.fetch_add(body.len() as u64, Ordering::Relaxed);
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

impl Drop for WinHttpRangeTransport {
    fn drop(&mut self) {
        // Idle connections close now; the session slot drops right after (field
        // order), and any guard still outstanding holds its own pool Arc and will
        // close its handle instead of pooling it (`closed` is set).
        self.pool.close_idle();
    }
}

impl HttpRangeTransport for WinHttpRangeTransport {
    fn get(
        &self,
        url: &HttpOriginUrl,
        req_path: &str,
        range: Option<(u64, u64)>,
    ) -> io::Result<HttpRangeResponse> {
        let api = load_winhttp_api()?;
        let session = self.session(api)?;
        // GETs are idempotent: one retry on a fresh connection covers a pooled
        // connection the server silently dropped while idle. Oversize-body
        // rejections (InvalidData) are definitive and never retried.
        let mut last_err: Option<io::Error> = None;
        for _ in 0..2 {
            match self.attempt(api, session, url, req_path, range) {
                Ok(resp) => return Ok(resp),
                Err(e) => {
                    if e.kind() == io::ErrorKind::InvalidData {
                        return Err(e);
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "WinHTTP range request failed")))
    }

    fn reconnect_count(&self) -> u64 {
        // Pooled connections evicted after transport-level failures; each forces a
        // fresh connect on the next checkout.
        self.conn_evictions.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_cap_bounds_range_and_absolute_bodies() {
        assert_eq!(response_cap(None, 1024), 1024);
        // Exact range + 1 MiB framing slack, capped by the absolute ceiling.
        assert_eq!(response_cap(Some((0, 99)), 1 << 30), 100 + RANGE_SLACK_BYTES);
        assert_eq!(response_cap(Some((1000, 1999)), 1 << 30), 1000 + RANGE_SLACK_BYTES);
        assert_eq!(response_cap(Some((0, u64::MAX - 1)), 4096), 4096);
        // Malformed (inverted) range falls back to the absolute ceiling.
        assert_eq!(response_cap(Some((50, 10)), 777), 777);
    }

    #[test]
    fn transport_stats_start_at_zero_and_session_is_lazy() {
        let t = WinHttpRangeTransport::new();
        let s = t.stats();
        assert_eq!(s.sessions_opened, 0, "session must open lazily on first get");
        assert_eq!(s.connections_opened, 0);
        assert_eq!(t.reconnect_count(), 0);
    }
}
