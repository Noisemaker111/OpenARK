// virtual_ucas.rs — Opt-in Win32 IAT Range bridge for virtual `.ucas` streaming (UE 5.8.3 FWindowsPlatformIoDispatcher -> local HTTP/1.1 Range proxy).
// Activated ONLY when `ASA_VIRTUAL_UCAS_URL` is set AND the strict `-NoBattlEye` + `BEClient_x64.dll`-absent client gate passes. Zero overhead when unset.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

/// Default virtual container filename intercepted when `ASA_VIRTUAL_UCAS_FILE` is not overridden.
pub const DEFAULT_VIRTUAL_UCAS_FILE: &str = "pakchunk99-Windows.ucas";

/// Synthetic tagged pseudo-handle layout: high 32 bits carry `"VUCA"` (`0x5655_4341`), low 32 bits
/// carry `(generation << 16) | slot_idx` (`slot_idx >= 1`). Real Win64 kernel handles have upper
/// 32 bits == 0 (and `INVALID_HANDLE_VALUE == usize::MAX`), so `is_virtual_handle` is a lock-free
/// single bitwise-AND check that never collides with kernel handles.
const VHANDLE_TAG_MASK: usize = 0xFFFF_FFFF_0000_0000;
const VHANDLE_TAG: usize = 0x5655_4341_0000_0000;

/// Win32 constants used across both pure engine logic and Windows hook thunks.
pub const WIN32_GENERIC_WRITE: u32 = 0x4000_0000;
pub const WIN32_FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
pub const WIN32_INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;
pub const WIN32_FILE_BEGIN: u32 = 0;
pub const WIN32_FILE_CURRENT: u32 = 1;
pub const WIN32_FILE_END: u32 = 2;
pub const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
pub const WIN32_ERROR_INVALID_HANDLE: u32 = 6;
pub const WIN32_ERROR_READ_FAULT: u32 = 30;
pub const WIN32_ERROR_HANDLE_EOF: u32 = 38;
pub const WIN32_ERROR_INVALID_PARAMETER: u32 = 87;
pub const WIN32_ERROR_NEGATIVE_SEEK: u32 = 131;
pub const WIN32_STATUS_END_OF_FILE: usize = 0xC000_0011;
pub const WIN32_STATUS_UNSUCCESSFUL: usize = 0xC000_0001;

/// Valid non-zero Windows FILETIME (`2026-01-01T00:00:00Z`) reported for virtual `.ucas` metadata.
const VIRTUAL_FILETIME_LOW: u32 = 0x22A6_0000;
const VIRTUAL_FILETIME_HIGH: u32 = 0x01DC_7B0C;

/// Verified `KERNEL32.dll` IAT slot RVAs in `ArkAscended.exe` (Steam BuildID `26821536`, ARK `98.15`, UE `5.8.3`).
/// Note: runtime hooking walks the PE64 Import Directory dynamically by name (so game patches shift
/// seamlessly), and offline tests assert these exact RVAs against the shipped `ArkAscended.exe`.
pub mod iat_rvas {
    pub const CREATE_FILE_W: u32 = 0x0A88_3B00;
    pub const READ_FILE: u32 = 0x0A88_3608;
    pub const GET_OVERLAPPED_RESULT: u32 = 0x0A88_35F8;
    pub const GET_FILE_SIZE_EX: u32 = 0x0A88_3410;
    pub const GET_FILE_SIZE: u32 = 0x0A88_3840;
    pub const GET_FILE_ATTRIBUTES_EX_W: u32 = 0x0A88_3458;
    pub const GET_FILE_ATTRIBUTES_W: u32 = 0x0A88_3AE8;
    pub const SET_FILE_POINTER_EX: u32 = 0x0A88_3A30;
    pub const SET_FILE_POINTER: u32 = 0x0A88_3408;
    pub const CLOSE_HANDLE: u32 = 0x0A88_3AF0;
}

/// Verified `FWindowsPlatformIoDispatcher` + `FWindowsPlatformFile` / `FFileHandleWindows` RVAs in `ArkAscended.exe` (`98.15`).
/// `ArkAscended.exe` does NOT import `DeviceIoControl`, `CreateIoCompletionPort`, `ReadFileEx`, or `dstorage.dll`;
/// UE 5.8.3 `FWindowsPlatformIoDispatcher` (`0x01A66810` -> `0x01A5A4B0`) runs 100% over these `KERNEL32.dll` APIs.
pub mod io_callsites {
    pub const WINDOWS_PLATFORM_IO_DISPATCHER_FN: u32 = 0x01A6_6810;
    pub const IO_DISPATCHER_MOUNT_UCAS_FN: u32 = 0x01A5_A4B0;

    /// Verified `FF 15 <disp32>` (`call qword ptr [rip + disp32]`) call sites targeting `KERNEL32.dll` IAT slots.
    pub const VERIFIED_CALLSITES: &[(&str, u32, u32)] = &[
        ("FWindowsPlatformFile::OpenRead(buffered) -> CreateFileW", 0x0173_B4AA, super::iat_rvas::CREATE_FILE_W),
        ("FWindowsPlatformFile::OpenRead(unbuffered) -> CreateFileW", 0x0173_B8EF, super::iat_rvas::CREATE_FILE_W),
        ("FBufferedFileHandleWindows::ctor -> GetFileSizeEx", 0x0173_B529, super::iat_rvas::GET_FILE_SIZE_EX),
        ("FFileHandleWindows::ctor -> GetFileSizeEx", 0x0173_7BC5, super::iat_rvas::GET_FILE_SIZE_EX),
        ("FBufferedFileHandleWindows::StartRead -> ReadFile", 0x0173_75CC, super::iat_rvas::READ_FILE),
        ("FFileHandleWindows::ReadAt(async) -> ReadFile", 0x0173_7A21, super::iat_rvas::READ_FILE),
        ("FFileHandleWindows::Read -> ReadFile", 0x0173_7CC3, super::iat_rvas::READ_FILE),
        ("FFileHandleWindows::ReadAt(sync) -> ReadFile", 0x0173_7E14, super::iat_rvas::READ_FILE),
        ("FBufferedFileHandleWindows::WaitForRead -> GetOverlappedResult", 0x0173_7540, super::iat_rvas::GET_OVERLAPPED_RESULT),
        ("FFileHandleWindows::ReadAt(async) -> GetOverlappedResult", 0x0173_7A4F, super::iat_rvas::GET_OVERLAPPED_RESULT),
        ("FFileHandleWindows::Read -> GetOverlappedResult", 0x0173_7CF7, super::iat_rvas::GET_OVERLAPPED_RESULT),
        ("FWindowsPlatformFile::GetStatData -> GetFileAttributesExW", 0x0173_8C9D, super::iat_rvas::GET_FILE_ATTRIBUTES_EX_W),
        ("FWindowsPlatformFile::FileExists -> GetFileAttributesW", 0x0173_8A79, super::iat_rvas::GET_FILE_ATTRIBUTES_W),
    ];
}

pub const HOOKED_KERNEL32_APIS: &[(&str, u32)] = &[
    ("CreateFileW", iat_rvas::CREATE_FILE_W),
    ("ReadFile", iat_rvas::READ_FILE),
    ("GetOverlappedResult", iat_rvas::GET_OVERLAPPED_RESULT),
    ("GetFileSizeEx", iat_rvas::GET_FILE_SIZE_EX),
    ("GetFileSize", iat_rvas::GET_FILE_SIZE),
    ("GetFileAttributesExW", iat_rvas::GET_FILE_ATTRIBUTES_EX_W),
    ("GetFileAttributesW", iat_rvas::GET_FILE_ATTRIBUTES_W),
    ("SetFilePointerEx", iat_rvas::SET_FILE_POINTER_EX),
    ("SetFilePointer", iat_rvas::SET_FILE_POINTER),
    ("CloseHandle", iat_rvas::CLOSE_HANDLE),
];

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Win32FileTime {
    pub dw_low_date_time: u32,
    pub dw_high_date_time: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Win32FileAttributeData {
    pub dw_file_attributes: u32,
    pub ft_creation_time: Win32FileTime,
    pub ft_last_access_time: Win32FileTime,
    pub ft_last_write_time: Win32FileTime,
    pub n_file_size_high: u32,
    pub n_file_size_low: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Win32Overlapped {
    pub internal: usize,
    pub internal_high: usize,
    pub offset: u32,
    pub offset_high: u32,
    pub h_event: *mut c_void,
}

impl Default for Win32Overlapped {
    fn default() -> Self {
        Self {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        }
    }
}

impl Win32Overlapped {
    /// Reconstruct full 64-bit byte offset from `Offset` + `OffsetHigh` (critical for >4 GiB `.ucas` files).
    #[inline]
    pub fn byte_offset(&self) -> u64 {
        (self.offset as u64) | ((self.offset_high as u64) << 32)
    }

    #[inline]
    pub fn set_byte_offset(&mut self, off: u64) {
        self.offset = (off & 0xFFFF_FFFF) as u32;
        self.offset_high = (off >> 32) as u32;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpEndpoint {
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub path: String,
}

pub fn parse_http_url(raw: &str) -> Result<HttpEndpoint, String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| format!("ASA_VIRTUAL_UCAS_URL must start with http://, got '{trimmed}'"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err("empty host in ASA_VIRTUAL_UCAS_URL".into());
    }
    let (host, port) = if let Some(bracket_end) = authority.strip_prefix('[').and_then(|s| s.find(']')) {
        let h = &authority[1..1 + bracket_end];
        let after = &authority[2 + bracket_end..];
        let p = if let Some(ps) = after.strip_prefix(':') {
            ps.parse::<u16>().map_err(|e| format!("invalid port: {e}"))?
        } else {
            80
        };
        (h.to_string(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        let p = ps.parse::<u16>().map_err(|e| format!("invalid port '{ps}': {e}"))?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() {
        return Err("empty host in ASA_VIRTUAL_UCAS_URL".into());
    }
    let host_header = if port == 80 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    Ok(HttpEndpoint {
        host,
        port,
        host_header,
        path: path.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualUcasConfig {
    pub endpoint: HttpEndpoint,
    pub target_filename: String,
    pub explicit_size: Option<u64>,
    pub pool_size: usize,
    /// Optional synthetic container-metadata sidecar overlay (e.g. the 700 KiB repacked `FIoContainerHeader`
    /// tail that does not exist in original Steam Depot 2399831) served in-memory for `[offset, offset+len)`.
    pub overlay_path: Option<String>,
    pub overlay_offset: Option<u64>,
}

impl VirtualUcasConfig {
    pub fn from_env() -> Option<Self> {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }

    pub fn from_env_fn<F>(get: F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let raw_url = get("ASA_VIRTUAL_UCAS_URL")?;
        if raw_url.trim().is_empty() {
            return None;
        }
        let endpoint = parse_http_url(&raw_url).ok()?;
        let target_filename = get("ASA_VIRTUAL_UCAS_FILE")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_VIRTUAL_UCAS_FILE.to_string());
        let explicit_size = get("ASA_VIRTUAL_UCAS_SIZE")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&n| n > 0);
        let pool_size = get("ASA_VIRTUAL_UCAS_POOL")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 32))
            .unwrap_or(16);
        let overlay_path = get("ASA_VIRTUAL_UCAS_OVERLAY_PATH")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let overlay_offset = get("ASA_VIRTUAL_UCAS_OVERLAY_OFFSET")
            .and_then(|s| s.trim().parse::<u64>().ok());
        Some(Self {
            endpoint,
            target_filename,
            explicit_size,
            pool_size,
            overlay_path,
            overlay_offset,
        })
    }
}

/// Case-insensitive filename/suffix match supporting `\\?\` extended paths, forward/back slashes, and bare names.
pub fn matches_virtual_filename(path: &str, target_filename: &str) -> bool {
    let trimmed = path.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if trimmed.is_empty() || target_filename.is_empty() {
        return false;
    }
    let basename = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(trimmed);
    basename.eq_ignore_ascii_case(target_filename)
}

#[inline]
pub fn is_virtual_handle(handle: *mut c_void) -> bool {
    ((handle as usize) & VHANDLE_TAG_MASK) == VHANDLE_TAG
}

#[inline]
fn encode_virtual_handle(slot_idx: usize, generation: u16) -> usize {
    VHANDLE_TAG | ((generation as usize) << 16) | (slot_idx & 0xFFFF)
}

#[inline]
fn decode_virtual_handle(handle: usize) -> Option<(usize, u16)> {
    if (handle & VHANDLE_TAG_MASK) != VHANDLE_TAG {
        return None;
    }
    let slot_idx = handle & 0xFFFF;
    let generation = ((handle >> 16) & 0xFFFF) as u16;
    if slot_idx == 0 {
        return None;
    }
    Some((slot_idx, generation))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VirtualUcasStats {
    pub active: bool,
    pub reads: u64,
    pub bytes: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub errors: u64,
}

struct LatencyRing {
    samples: [u64; 1024],
    count: usize,
    cursor: usize,
}

impl Default for LatencyRing {
    fn default() -> Self {
        Self {
            samples: [0u64; 1024],
            count: 0,
            cursor: 0,
        }
    }
}

impl LatencyRing {
    fn push(&mut self, us: u64) {
        self.samples[self.cursor] = us;
        self.cursor = (self.cursor + 1) % self.samples.len();
        if self.count < self.samples.len() {
            self.count += 1;
        }
    }

    fn percentiles(&self) -> (u64, u64) {
        if self.count == 0 {
            return (0, 0);
        }
        let mut sorted = Vec::with_capacity(self.count);
        sorted.extend_from_slice(&self.samples[..self.count]);
        sorted.sort_unstable();
        let p50 = sorted[((self.count - 1) * 50) / 100];
        let p95 = sorted[((self.count - 1) * 95) / 100];
        (p50, p95)
    }
}

/// Default localhost HTTP proxy retry backoff schedule (3 retries: 50 ms, 150 ms, 400 ms)
/// so restarting `asa-client-stream.exe` or `on-demand-cdn.ts` never causes a `vucas_error` or disconnect.
pub const RETRY_BACKOFF_MS: [u64; 3] = [50, 150, 400];

/// Classify whether an HTTP/socket error from the local virtual `.ucas` proxy is transient
/// (e.g. proxy hot-restart: connection refused/reset/EOF or HTTP 502/503/504) and should retry with backoff.
pub fn is_retryable_http_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    if low.contains("http 400")
        || low.contains("http 403")
        || low.contains("http 404")
        || low.contains("http 416")
        || low.contains("exceeds buffer")
        || low.contains("byte range overflow")
    {
        return false;
    }
    low.contains("connect ")
        || low.contains("refused")
        || low.contains("reset")
        || low.contains("aborted")
        || low.contains("broken pipe")
        || low.contains("unexpected eof")
        || low.contains("timed out")
        || low.contains("http 502")
        || low.contains("http 503")
        || low.contains("http 504")
        || low.contains("write failed")
        || low.contains("flush failed")
        || low.contains("status read failed")
        || low.contains("header read failed")
        || low.contains("body read")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HotOffsetEntry {
    pub offset: u64,
    pub len: u32,
    pub count: u32,
}

/// Hard cap on tracked unique `(offset, len)` keys per 5-second telemetry window (bounded O(1) RAM).
const MAX_TRACKED_OFFSETS_PER_WINDOW: usize = 16_384;

pub struct VirtualUcasTelemetry {
    active: AtomicBool,
    reads: AtomicU64,
    bytes: AtomicU64,
    errors: AtomicU64,
    latencies: Mutex<LatencyRing>,
    last_error: Mutex<Option<String>>,
    window_offsets: Mutex<HashMap<(u64, u32), u32>>,
}

impl Default for VirtualUcasTelemetry {
    fn default() -> Self {
        Self {
            active: AtomicBool::new(false),
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            latencies: Mutex::new(LatencyRing::default()),
            last_error: Mutex::new(None),
            window_offsets: Mutex::new(HashMap::new()),
        }
    }
}

impl VirtualUcasTelemetry {
    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Release);
    }

    pub fn record_read(&self, bytes: usize, elapsed_us: u64) {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        if let Ok(mut ring) = self.latencies.try_lock() {
            ring.push(elapsed_us);
        }
    }

    pub fn record_read_at(&self, offset: u64, bytes: usize, elapsed_us: u64) {
        self.record_read(bytes, elapsed_us);
        if let Ok(mut map) = self.window_offsets.lock() {
            let key = (offset, bytes.min(u32::MAX as usize) as u32);
            if let Some(c) = map.get_mut(&key) {
                *c = c.saturating_add(1);
            } else if map.len() < MAX_TRACKED_OFFSETS_PER_WINDOW {
                map.insert(key, 1);
            }
        }
    }

    /// Atomically drain per-window `(offset, len) -> count` frequencies and return
    /// `(unique_offsets, top_k_by_count_desc)`.
    pub fn drain_hot_offsets(&self, max_top: usize) -> (usize, Vec<HotOffsetEntry>) {
        let map = match self.window_offsets.lock() {
            Ok(mut g) => std::mem::take(&mut *g),
            Err(_) => return (0, Vec::new()),
        };
        let unique = map.len();
        if unique == 0 || max_top == 0 {
            return (unique, Vec::new());
        }
        let mut entries: Vec<HotOffsetEntry> = map
            .into_iter()
            .map(|((offset, len), count)| HotOffsetEntry { offset, len, count })
            .collect();
        entries.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.offset.cmp(&b.offset)));
        entries.truncate(max_top);
        (unique, entries)
    }

    pub fn record_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_error_detail(&self, detail: &str) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut g) = self.last_error.lock() {
            *g = Some(detail.to_string());
        }
        crate::invariants::trap_vucas_read_error(detail);
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|g| g.clone())
    }

    pub fn snapshot(&self) -> VirtualUcasStats {
        let (p50_us, p95_us) = self
            .latencies
            .lock()
            .map(|r| r.percentiles())
            .unwrap_or((0, 0));
        VirtualUcasStats {
            active: self.active.load(Ordering::Acquire),
            reads: self.reads.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            p50_us,
            p95_us,
            errors: self.errors.load(Ordering::Relaxed),
        }
    }
}

struct PooledConn {
    reader: BufReader<TcpStream>,
}

/// Persistent keep-alive HTTP/1.1 Range client backed purely by `std::net::TcpStream` (zero extra deps).
pub struct HttpRangeClient {
    endpoint: HttpEndpoint,
    addr: SocketAddr,
    pool: Mutex<Vec<PooledConn>>,
    max_pool: usize,
    connect_timeout: Duration,
    io_timeout: Duration,
    retry_backoff_ms: [u64; 3],
}

impl HttpRangeClient {
    pub fn new(endpoint: HttpEndpoint, max_pool: usize) -> Result<Self, String> {
        let addr = (endpoint.host.as_str(), endpoint.port)
            .to_socket_addrs()
            .map_err(|e| format!("resolve {}:{} failed: {e}", endpoint.host, endpoint.port))?
            .next()
            .ok_or_else(|| format!("no address resolved for {}:{}", endpoint.host, endpoint.port))?;
        Ok(Self {
            endpoint,
            addr,
            pool: Mutex::new(Vec::with_capacity(max_pool)),
            max_pool: max_pool.max(1),
            connect_timeout: Duration::from_secs(5),
            io_timeout: Duration::from_secs(45),
            retry_backoff_ms: RETRY_BACKOFF_MS,
        })
    }

    pub fn with_retry_backoff_ms(mut self, backoff_ms: [u64; 3]) -> Self {
        self.retry_backoff_ms = backoff_ms;
        self
    }

    pub fn retry_backoff_ms(&self) -> [u64; 3] {
        self.retry_backoff_ms
    }

    fn take_or_connect(&self, force_fresh: bool) -> Result<(PooledConn, bool), String> {
        if !force_fresh {
            if let Ok(mut guard) = self.pool.lock() {
                if let Some(conn) = guard.pop() {
                    return Ok((conn, true));
                }
            }
        }
        let stream = TcpStream::connect_timeout(&self.addr, self.connect_timeout)
            .map_err(|e| format!("connect {} failed: {e}", self.addr))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(self.io_timeout));
        let _ = stream.set_write_timeout(Some(self.io_timeout));
        Ok((
            PooledConn {
                reader: BufReader::with_capacity(64 * 1024, stream),
            },
            false,
        ))
    }

    fn return_conn(&self, conn: PooledConn) {
        if let Ok(mut guard) = self.pool.lock() {
            if guard.len() < self.max_pool {
                guard.push(conn);
            }
        }
    }

    fn read_response_headers(
        reader: &mut BufReader<TcpStream>,
    ) -> Result<(u16, Option<u64>, Option<u64>, bool), String> {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("http status read failed: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF reading HTTP status line".into());
        }
        let status_code = line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| format!("malformed HTTP status line: {}", line.trim()))?;

        let mut content_length: Option<u64> = None;
        let mut total_size: Option<u64> = None;
        let mut close_conn = false;

        loop {
            line.clear();
            let hn = reader
                .read_line(&mut line)
                .map_err(|e| format!("http header read failed: {e}"))?;
            if hn == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim();
                let vt = v.trim();
                if kl.eq_ignore_ascii_case("content-length") {
                    content_length = vt.parse::<u64>().ok();
                } else if kl.eq_ignore_ascii_case("content-range") {
                    // Format: `bytes start-end/total`
                    if let Some((_, tot)) = vt.rsplit_once('/') {
                        if let Ok(parsed) = tot.trim().parse::<u64>() {
                            total_size = Some(parsed);
                        }
                    }
                } else if kl.eq_ignore_ascii_case("connection") {
                    if vt.eq_ignore_ascii_case("close") {
                        close_conn = true;
                    }
                }
            }
        }

        Ok((status_code, content_length, total_size, close_conn))
    }

    fn drain_body(reader: &mut BufReader<TcpStream>, len: u64) -> Result<(), String> {
        let mut rem = len;
        let mut sink = [0u8; 4096];
        while rem > 0 {
            let chunk = (rem as usize).min(sink.len());
            reader
                .read_exact(&mut sink[..chunk])
                .map_err(|e| format!("drain body failed: {e}"))?;
            rem -= chunk as u64;
        }
        Ok(())
    }

    /// Discover remote virtual `.ucas` size: tries `HEAD` (`Content-Length`), then falls back to
    /// `GET Range: bytes=0-0` (`Content-Range: bytes 0-0/<total>`, supported by `client-stream` & `on-demand-cdn.ts`).
    /// Retries transient proxy-restart errors with `[50 ms, 150 ms, 400 ms]` backoff.
    pub fn probe_size(&self) -> Result<u64, String> {
        let mut last_err = String::new();
        for retry_idx in 0..=self.retry_backoff_ms.len() {
            if retry_idx > 0 {
                std::thread::sleep(Duration::from_millis(self.retry_backoff_ms[retry_idx - 1]));
            }
            match self.probe_size_once() {
                Ok(sz) => return Ok(sz),
                Err(e) => {
                    let retryable = is_retryable_http_error(&e);
                    last_err = e;
                    if !retryable {
                        break;
                    }
                }
            }
        }
        Err(last_err)
    }

    fn probe_size_once(&self) -> Result<u64, String> {
        // 1. Standard HTTP HEAD
        if let Ok((mut conn, _)) = self.take_or_connect(false) {
            let req = format!(
                "HEAD {} HTTP/1.1\r\nHost: {}\r\nConnection: keep-alive\r\n\r\n",
                self.endpoint.path, self.endpoint.host_header
            );
            if conn.reader.get_mut().write_all(req.as_bytes()).is_ok()
                && conn.reader.get_mut().flush().is_ok()
            {
                if let Ok((status, cl, total, close_conn)) = Self::read_response_headers(&mut conn.reader) {
                    if !close_conn && (status == 200 || status == 206) {
                        self.return_conn(conn);
                    }
                    if status == 200 || status == 206 {
                        if let Some(sz) = total.or(cl) {
                            if sz > 0 {
                                return Ok(sz);
                            }
                        }
                    }
                }
            }
        }

        // 2. Fallback: GET Range: bytes=0-0 -> parse Content-Range total
        let (mut conn, _) = self.take_or_connect(true)?;
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nRange: bytes=0-0\r\nConnection: keep-alive\r\n\r\n",
            self.endpoint.path, self.endpoint.host_header
        );
        conn.reader
            .get_mut()
            .write_all(req.as_bytes())
            .map_err(|e| format!("range probe write failed: {e}"))?;
        conn.reader
            .get_mut()
            .flush()
            .map_err(|e| format!("range probe flush failed: {e}"))?;

        let (status, cl, total, close_conn) = Self::read_response_headers(&mut conn.reader)?;
        if let Some(body_len) = cl {
            let _ = Self::drain_body(&mut conn.reader, body_len);
        }
        if !close_conn && (status == 206 || status == 200) && cl.is_some() {
            self.return_conn(conn);
        }
        if status == 206 {
            if let Some(sz) = total {
                if sz > 0 {
                    return Ok(sz);
                }
            }
        }
        if status == 200 {
            if let Some(sz) = cl {
                if sz > 0 {
                    return Ok(sz);
                }
            }
        }
        Err(format!("failed to probe virtual .ucas size (HTTP {status})"))
    }

    /// Execute one HTTP/1.1 `Range: bytes=offset-end` read directly into `dst`.
    /// Reuses persistent keep-alive connections and performs automatic short retry-with-backoff
    /// (3 retries: 50 ms, 150 ms, 400 ms) on localhost proxy restart (connection refused / 502 / reset).
    pub fn read_range_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize, String> {
        if dst.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(dst.len() as u64 - 1)
            .ok_or_else(|| "byte range overflow".to_string())?;

        // Fast path: try a pooled keep-alive socket first; if stale EOF/reset, retry fresh immediately.
        let mut backoff_idx = 0usize;
        let mut force_fresh = false;

        loop {
            match self.take_or_connect(force_fresh) {
                Ok((mut conn, was_reused)) => {
                    match self.execute_range_on(&mut conn, offset, end, dst) {
                        Ok((n, keep_alive)) => {
                            if keep_alive {
                                self.return_conn(conn);
                            }
                            return Ok(n);
                        }
                        Err(e) => {
                            // Stale keep-alive connection closed by server: retry fresh immediately once.
                            if was_reused && !force_fresh {
                                force_fresh = true;
                                continue;
                            }
                            if !is_retryable_http_error(&e) || backoff_idx >= self.retry_backoff_ms.len() {
                                return Err(e);
                            }
                        }
                    }
                }
                Err(e) => {
                    if !is_retryable_http_error(&e) || backoff_idx >= self.retry_backoff_ms.len() {
                        return Err(e);
                    }
                }
            }

            // Clear stale pooled sockets on proxy restart before backing off.
            if let Ok(mut guard) = self.pool.lock() {
                guard.clear();
            }
            let delay_ms = self.retry_backoff_ms[backoff_idx];
            backoff_idx += 1;
            force_fresh = true;
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    }

    fn execute_range_on(
        &self,
        conn: &mut PooledConn,
        offset: u64,
        end: u64,
        dst: &mut [u8],
    ) -> Result<(usize, bool), String> {
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nRange: bytes={}-{}\r\nConnection: keep-alive\r\n\r\n",
            self.endpoint.path, self.endpoint.host_header, offset, end
        );
        conn.reader
            .get_mut()
            .write_all(req.as_bytes())
            .map_err(|e| format!("http range write failed: {e}"))?;
        conn.reader
            .get_mut()
            .flush()
            .map_err(|e| format!("http range flush failed: {e}"))?;

        let (status, cl, _total, close_conn) = Self::read_response_headers(&mut conn.reader)?;
        if status != 206 && status != 200 {
            if let Some(body_len) = cl {
                let _ = Self::drain_body(&mut conn.reader, body_len);
            }
            return Err(format!("HTTP {status} for Range bytes={offset}-{end}"));
        }

        let body_len = cl.ok_or_else(|| "missing Content-Length on HTTP Range response".to_string())?;
        if body_len as usize > dst.len() {
            return Err(format!(
                "HTTP Range response Content-Length {body_len} exceeds buffer {}",
                dst.len()
            ));
        }
        let n = body_len as usize;
        conn.reader
            .read_exact(&mut dst[..n])
            .map_err(|e| format!("http range body read ({n} B) failed: {e}"))?;

        Ok((n, !close_conn))
    }
}

struct HandleSlot {
    active: bool,
    generation: u16,
    cursor: AtomicU64,
    #[allow(dead_code)]
    overlapped: bool,
}

impl HandleSlot {
    fn inactive() -> Self {
        Self {
            active: false,
            generation: 1,
            cursor: AtomicU64::new(0),
            overlapped: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOutcome {
    NotVirtual,
    AccessDenied,
    Opened(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadAtOutcome {
    Bytes(usize),
    Eof,
    Error(u32),
}

struct OverlaySpec {
    path: String,
    offset: u64,
}

struct LoadedOverlay {
    offset: u64,
    bytes: Vec<u8>,
}

/// Core virtual `.ucas` handle table + HTTP Range engine.
/// Thread-safe: concurrent overlapped `ReadFile` calls on the same handle execute HTTP requests in parallel.
pub struct VirtualUcasEngine {
    pub target_filename: String,
    client: HttpRangeClient,
    cached_size: AtomicU64,
    size_probe_lock: Mutex<()>,
    handles: RwLock<Vec<HandleSlot>>,
    overlay_spec: Option<OverlaySpec>,
    overlay_loaded: std::sync::OnceLock<Option<LoadedOverlay>>,
    pub telemetry: VirtualUcasTelemetry,
}

impl VirtualUcasEngine {
    pub fn new(config: VirtualUcasConfig) -> Result<Self, String> {
        let client = HttpRangeClient::new(config.endpoint, config.pool_size)?;
        let initial_size = config.explicit_size.unwrap_or(0);
        // Slot 0 is reserved so valid slot indices start at 1.
        let mut slots = Vec::with_capacity(16);
        slots.push(HandleSlot::inactive());
        let telemetry = VirtualUcasTelemetry::default();
        telemetry.set_active(true);
        let overlay_spec = match (config.overlay_path, config.overlay_offset) {
            (Some(path), Some(offset)) => Some(OverlaySpec { path, offset }),
            _ => None,
        };
        Ok(Self {
            target_filename: config.target_filename,
            client,
            cached_size: AtomicU64::new(initial_size),
            size_probe_lock: Mutex::new(()),
            handles: RwLock::new(slots),
            overlay_spec,
            overlay_loaded: std::sync::OnceLock::new(),
            telemetry,
        })
    }

    /// Lazily load optional synthetic overlay sidecar outside DllMain loader lock (once, cached in RAM).
    fn get_overlay(&self) -> Option<&LoadedOverlay> {
        let spec = self.overlay_spec.as_ref()?;
        self.overlay_loaded
            .get_or_init(|| {
                std::fs::read(&spec.path).ok().map(|bytes| LoadedOverlay {
                    offset: spec.offset,
                    bytes,
                })
            })
            .as_ref()
    }

    pub fn matches_path(&self, path: &str) -> bool {
        matches_virtual_filename(path, &self.target_filename)
    }

    pub fn file_size(&self) -> Result<u64, String> {
        let existing = self.cached_size.load(Ordering::Acquire);
        if existing > 0 {
            return Ok(existing);
        }
        let _guard = self.size_probe_lock.lock().map_err(|_| "size lock poisoned")?;
        let recheck = self.cached_size.load(Ordering::Acquire);
        if recheck > 0 {
            return Ok(recheck);
        }
        let probed = self.client.probe_size()?;
        self.cached_size.store(probed, Ordering::Release);
        Ok(probed)
    }

    pub fn open(&self, path: &str, desired_access: u32, flags_and_attrs: u32) -> OpenOutcome {
        if !self.matches_path(path) {
            return OpenOutcome::NotVirtual;
        }
        if (desired_access & WIN32_GENERIC_WRITE) != 0 {
            return OpenOutcome::AccessDenied;
        }
        let is_overlapped = (flags_and_attrs & 0x4000_0000) != 0; // FILE_FLAG_OVERLAPPED
        let mut table = match self.handles.write() {
            Ok(g) => g,
            Err(_) => return OpenOutcome::AccessDenied,
        };
        for (idx, slot) in table.iter_mut().enumerate().skip(1) {
            if !slot.active {
                slot.active = true;
                slot.cursor.store(0, Ordering::Release);
                slot.overlapped = is_overlapped;
                return OpenOutcome::Opened(encode_virtual_handle(idx, slot.generation));
            }
        }
        let idx = table.len();
        if idx >= 0xFFFF {
            return OpenOutcome::AccessDenied;
        }
        table.push(HandleSlot {
            active: true,
            generation: 1,
            cursor: AtomicU64::new(0),
            overlapped: is_overlapped,
        });
        OpenOutcome::Opened(encode_virtual_handle(idx, 1))
    }

    pub fn close(&self, handle: usize) -> bool {
        let Some((slot_idx, generation)) = decode_virtual_handle(handle) else {
            return false;
        };
        let Ok(mut table) = self.handles.write() else {
            return false;
        };
        let Some(slot) = table.get_mut(slot_idx) else {
            return false;
        };
        if !slot.active || slot.generation != generation {
            return false;
        }
        slot.active = false;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        slot.cursor.store(0, Ordering::Release);
        true
    }

    fn is_valid_open_handle(&self, handle: usize) -> bool {
        let Some((slot_idx, generation)) = decode_virtual_handle(handle) else {
            return false;
        };
        let Ok(table) = self.handles.read() else {
            return false;
        };
        table
            .get(slot_idx)
            .is_some_and(|s| s.active && s.generation == generation)
    }

    pub fn get_file_size(&self, handle: usize) -> Result<u64, u32> {
        if !self.is_valid_open_handle(handle) {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        }
        self.file_size().map_err(|_| {
            self.telemetry.record_error();
            WIN32_ERROR_READ_FAULT
        })
    }

    pub fn get_file_attributes(&self, path: &str) -> Option<u32> {
        if !self.matches_path(path) {
            return None;
        }
        Some(WIN32_FILE_ATTRIBUTE_NORMAL)
    }

    pub fn get_file_attributes_ex(&self, path: &str) -> Option<Result<Win32FileAttributeData, u32>> {
        if !self.matches_path(path) {
            return None;
        }
        match self.file_size() {
            Ok(sz) => {
                let ft = Win32FileTime {
                    dw_low_date_time: VIRTUAL_FILETIME_LOW,
                    dw_high_date_time: VIRTUAL_FILETIME_HIGH,
                };
                Some(Ok(Win32FileAttributeData {
                    dw_file_attributes: WIN32_FILE_ATTRIBUTE_NORMAL,
                    ft_creation_time: ft,
                    ft_last_access_time: ft,
                    ft_last_write_time: ft,
                    n_file_size_high: (sz >> 32) as u32,
                    n_file_size_low: (sz & 0xFFFF_FFFF) as u32,
                }))
            }
            Err(_) => {
                self.telemetry.record_error();
                Some(Err(WIN32_ERROR_READ_FAULT))
            }
        }
    }

    pub fn seek(&self, handle: usize, distance: i64, move_method: u32) -> Result<u64, u32> {
        let Some((slot_idx, generation)) = decode_virtual_handle(handle) else {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        };
        let base_pos: i64 = match move_method {
            WIN32_FILE_BEGIN => 0,
            WIN32_FILE_CURRENT => {
                let table = self.handles.read().map_err(|_| WIN32_ERROR_INVALID_HANDLE)?;
                let slot = table.get(slot_idx).ok_or(WIN32_ERROR_INVALID_HANDLE)?;
                if !slot.active || slot.generation != generation {
                    return Err(WIN32_ERROR_INVALID_HANDLE);
                }
                slot.cursor.load(Ordering::Acquire) as i64
            }
            WIN32_FILE_END => {
                if !self.is_valid_open_handle(handle) {
                    return Err(WIN32_ERROR_INVALID_HANDLE);
                }
                self.file_size().map_err(|_| WIN32_ERROR_READ_FAULT)? as i64
            }
            _ => return Err(WIN32_ERROR_INVALID_PARAMETER),
        };
        let target = base_pos
            .checked_add(distance)
            .ok_or(WIN32_ERROR_NEGATIVE_SEEK)?;
        if target < 0 {
            return Err(WIN32_ERROR_NEGATIVE_SEEK);
        }
        let table = self.handles.read().map_err(|_| WIN32_ERROR_INVALID_HANDLE)?;
        let slot = table.get(slot_idx).ok_or(WIN32_ERROR_INVALID_HANDLE)?;
        if !slot.active || slot.generation != generation {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        }
        slot.cursor.store(target as u64, Ordering::Release);
        Ok(target as u64)
    }

    /// Synchronous `ReadFile` (no `OVERLAPPED`): reads from handle's file pointer, clamps at EOF, advances pointer.
    pub fn read_sync(&self, handle: usize, dst: &mut [u8]) -> Result<usize, u32> {
        let Some((slot_idx, generation)) = decode_virtual_handle(handle) else {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        };
        let offset = {
            let table = self.handles.read().map_err(|_| WIN32_ERROR_INVALID_HANDLE)?;
            let slot = table.get(slot_idx).ok_or(WIN32_ERROR_INVALID_HANDLE)?;
            if !slot.active || slot.generation != generation {
                return Err(WIN32_ERROR_INVALID_HANDLE);
            }
            slot.cursor.load(Ordering::Acquire)
        };
        if dst.is_empty() {
            return Ok(0);
        }
        match self.read_at(handle, offset, dst) {
            ReadAtOutcome::Bytes(n) => {
                if let Ok(table) = self.handles.read() {
                    if let Some(slot) = table.get(slot_idx) {
                        if slot.active && slot.generation == generation {
                            slot.cursor.store(offset.saturating_add(n as u64), Ordering::Release);
                        }
                    }
                }
                Ok(n)
            }
            ReadAtOutcome::Eof => Ok(0),
            ReadAtOutcome::Error(e) => Err(e),
        }
    }

    /// Explicit 64-bit offset read (used by `OVERLAPPED` `ReadFile` and `read_sync`).
    /// Never holds the handle table lock across network I/O so concurrent UE5 I/O threads run in parallel.
    pub fn read_at(&self, handle: usize, offset: u64, dst: &mut [u8]) -> ReadAtOutcome {
        if !self.is_valid_open_handle(handle) {
            return ReadAtOutcome::Error(WIN32_ERROR_INVALID_HANDLE);
        }
        self.read_at_unchecked(offset, dst)
    }

    /// Read `[offset, offset + dst.len())` directly (used both by `read_at` and by `asa-client-loader`
    /// when the persistent handle table lives in `VERSION.dll` across client hot-reloads).
    pub fn read_at_unchecked(&self, offset: u64, dst: &mut [u8]) -> ReadAtOutcome {
        if dst.is_empty() {
            return ReadAtOutcome::Bytes(0);
        }
        let total_size = match self.file_size() {
            Ok(sz) => sz,
            Err(e) => {
                self.telemetry
                    .record_error_detail(&format!("probe_size failed at offset 0x{offset:x}: {e}"));
                return ReadAtOutcome::Error(WIN32_ERROR_READ_FAULT);
            }
        };
        if offset >= total_size {
            return ReadAtOutcome::Eof;
        }
        let avail = (total_size - offset).min(dst.len() as u64) as usize;
        let t0 = Instant::now();

        // Check optional synthetic container-header overlay (e.g. 700 KiB repacked FIoContainerHeader tail).
        // Handles full-overlay, prefix-HTTP + suffix-overlay straddle, and mid-overlay straddle cleanly.
        if let Some(ov) = self.get_overlay() {
            let ov_start = ov.offset;
            let ov_end = ov.offset.saturating_add(ov.bytes.len() as u64);
            let req_end = offset.saturating_add(avail as u64);
            if req_end > ov_start && offset < ov_end {
                let mut filled = 0usize;
                // 1. Prefix before overlay -> fetch via HTTP Range
                if offset < ov_start {
                    let pre_len = (ov_start - offset) as usize;
                    match self.client.read_range_into(offset, &mut dst[..pre_len]) {
                        Ok(n) => {
                            filled += n;
                            if n < pre_len {
                                let elapsed_us = t0.elapsed().as_micros() as u64;
                                self.telemetry.record_read_at(offset, filled, elapsed_us);
                                return ReadAtOutcome::Bytes(filled);
                            }
                        }
                        Err(e) => {
                            self.telemetry.record_error_detail(&format!(
                                "prefix read [0x{offset:x}..+0x{pre_len:x}] failed: {e}"
                            ));
                            return ReadAtOutcome::Error(WIN32_ERROR_READ_FAULT);
                        }
                    }
                }
                // 2. Overlap inside synthetic overlay -> copy from RAM
                let copy_start = offset.max(ov_start);
                let copy_end = req_end.min(ov_end);
                let copy_len = (copy_end - copy_start) as usize;
                let src_off = (copy_start - ov_start) as usize;
                let dst_off = (copy_start - offset) as usize;
                dst[dst_off..dst_off + copy_len].copy_from_slice(&ov.bytes[src_off..src_off + copy_len]);
                filled += copy_len;
                // 3. Suffix after overlay -> fetch via HTTP Range
                if req_end > ov_end {
                    let post_off = ov_end;
                    let post_dst = (ov_end - offset) as usize;
                    match self.client.read_range_into(post_off, &mut dst[post_dst..avail]) {
                        Ok(n) => filled += n,
                        Err(e) => {
                            self.telemetry.record_error_detail(&format!(
                                "suffix read [0x{post_off:x}..+0x{:x}] failed: {e}",
                                avail - post_dst
                            ));
                            return ReadAtOutcome::Error(WIN32_ERROR_READ_FAULT);
                        }
                    }
                }
                let elapsed_us = t0.elapsed().as_micros() as u64;
                self.telemetry.record_read_at(offset, filled, elapsed_us);
                return ReadAtOutcome::Bytes(filled);
            }
        }

        match self.client.read_range_into(offset, &mut dst[..avail]) {
            Ok(n) => {
                let elapsed_us = t0.elapsed().as_micros() as u64;
                self.telemetry.record_read_at(offset, n, elapsed_us);
                ReadAtOutcome::Bytes(n)
            }
            Err(e) => {
                self.telemetry
                    .record_error_detail(&format!("read [0x{offset:x}..+0x{avail:x}] failed: {e}"));
                ReadAtOutcome::Error(WIN32_ERROR_READ_FAULT)
            }
        }
    }
}

#[cfg(windows)]
mod win_hooks {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::{
        OpenOutcome, ReadAtOutcome, VirtualUcasConfig, VirtualUcasEngine, VirtualUcasStats,
        WIN32_ERROR_ACCESS_DENIED, WIN32_ERROR_HANDLE_EOF, WIN32_ERROR_INVALID_HANDLE,
        WIN32_ERROR_INVALID_PARAMETER, WIN32_INVALID_FILE_ATTRIBUTES, WIN32_STATUS_END_OF_FILE,
        WIN32_STATUS_UNSUCCESSFUL, Win32FileAttributeData, Win32Overlapped, is_virtual_handle,
    };

    const PAGE_READWRITE: u32 = 0x04;
    const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;
    const INVALID_SET_FILE_POINTER: u32 = 0xFFFF_FFFF;

    static INSTALL_ATTEMPTED: AtomicBool = AtomicBool::new(false);
    static ENGINE: OnceLock<VirtualUcasEngine> = OnceLock::new();
    static HOOKED_SLOTS: AtomicUsize = AtomicUsize::new(0);

    static ORIG_CREATE_FILE_W: AtomicUsize = AtomicUsize::new(0);
    static ORIG_READ_FILE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_GET_OVERLAPPED_RESULT: AtomicUsize = AtomicUsize::new(0);
    static ORIG_GET_FILE_SIZE_EX: AtomicUsize = AtomicUsize::new(0);
    static ORIG_GET_FILE_SIZE: AtomicUsize = AtomicUsize::new(0);
    static ORIG_GET_FILE_ATTRIBUTES_EX_W: AtomicUsize = AtomicUsize::new(0);
    static ORIG_GET_FILE_ATTRIBUTES_W: AtomicUsize = AtomicUsize::new(0);
    static ORIG_SET_FILE_POINTER_EX: AtomicUsize = AtomicUsize::new(0);
    static ORIG_SET_FILE_POINTER: AtomicUsize = AtomicUsize::new(0);
    static ORIG_CLOSE_HANDLE: AtomicUsize = AtomicUsize::new(0);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn VirtualProtect(
            lp_address: *const c_void,
            dw_size: usize,
            fl_new_protect: u32,
            lpfl_old_protect: *mut u32,
        ) -> i32;
        fn SetLastError(dw_err_code: u32);
        fn SetEvent(h_event: *mut c_void) -> i32;
    }

    fn read_wide_z(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        unsafe {
            while len < 4096 && *ptr.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
        }
    }

    unsafe fn read_cstr(ptr: *const u8) -> &'static str {
        if ptr.is_null() {
            return "";
        }
        let mut len = 0usize;
        unsafe {
            while len < 256 && *ptr.add(len) != 0 {
                len += 1;
            }
            std::str::from_utf8(std::slice::from_raw_parts(ptr, len)).unwrap_or("")
        }
    }

    unsafe fn patch_iat_slot(slot: *mut usize, detour: usize, orig_out: &AtomicUsize) -> bool {
        let mut old_prot = 0u32;
        if unsafe { VirtualProtect(slot.cast(), std::mem::size_of::<usize>(), PAGE_READWRITE, &mut old_prot) } == 0 {
            return false;
        }
        let prev = unsafe { std::ptr::read_volatile(slot) };
        orig_out.store(prev, Ordering::Release);
        unsafe { std::ptr::write_volatile(slot, detour) };
        let mut _ign = 0u32;
        unsafe { VirtualProtect(slot.cast(), std::mem::size_of::<usize>(), old_prot, &mut _ign) };
        true
    }

    unsafe extern "system" fn hook_create_file_w(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *mut c_void,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: *mut c_void,
    ) -> *mut c_void {
        if let Some(engine) = ENGINE.get() {
            if !lp_file_name.is_null() {
                let path = read_wide_z(lp_file_name);
                match engine.open(&path, dw_desired_access, dw_flags_and_attributes) {
                    OpenOutcome::Opened(h) => return h as *mut c_void,
                    OpenOutcome::AccessDenied => {
                        unsafe { SetLastError(WIN32_ERROR_ACCESS_DENIED) };
                        return INVALID_HANDLE_VALUE;
                    }
                    OpenOutcome::NotVirtual => {}
                }
            }
        }
        let orig: unsafe extern "system" fn(
            *const u16,
            u32,
            u32,
            *mut c_void,
            u32,
            u32,
            *mut c_void,
        ) -> *mut c_void = unsafe { std::mem::transmute(ORIG_CREATE_FILE_W.load(Ordering::Acquire)) };
        unsafe {
            orig(
                lp_file_name,
                dw_desired_access,
                dw_share_mode,
                lp_security_attributes,
                dw_creation_disposition,
                dw_flags_and_attributes,
                h_template_file,
            )
        }
    }

    unsafe extern "system" fn hook_read_file(
        h_file: *mut c_void,
        lp_buffer: *mut c_void,
        n_number_of_bytes_to_read: u32,
        lp_number_of_bytes_read: *mut u32,
        lp_overlapped: *mut Win32Overlapped,
    ) -> i32 {
        if is_virtual_handle(h_file) {
            let Some(engine) = ENGINE.get() else {
                unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
                return 0;
            };
            if n_number_of_bytes_to_read > 0 && lp_buffer.is_null() {
                unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
                return 0;
            }
            let dst = if n_number_of_bytes_to_read == 0 {
                &mut [][..]
            } else {
                unsafe { std::slice::from_raw_parts_mut(lp_buffer.cast::<u8>(), n_number_of_bytes_to_read as usize) }
            };

            if !lp_overlapped.is_null() {
                let ov = unsafe { &mut *lp_overlapped };
                let offset = ov.byte_offset();
                match engine.read_at(h_file as usize, offset, dst) {
                    ReadAtOutcome::Bytes(n) => {
                        ov.internal = 0;
                        ov.internal_high = n;
                        if !lp_number_of_bytes_read.is_null() {
                            unsafe { *lp_number_of_bytes_read = n as u32 };
                        }
                        if !ov.h_event.is_null() {
                            unsafe { SetEvent(ov.h_event) };
                        }
                        return 1;
                    }
                    ReadAtOutcome::Eof => {
                        ov.internal = WIN32_STATUS_END_OF_FILE;
                        ov.internal_high = 0;
                        if !lp_number_of_bytes_read.is_null() {
                            unsafe { *lp_number_of_bytes_read = 0 };
                        }
                        if !ov.h_event.is_null() {
                            unsafe { SetEvent(ov.h_event) };
                        }
                        unsafe { SetLastError(WIN32_ERROR_HANDLE_EOF) };
                        return 0;
                    }
                    ReadAtOutcome::Error(err) => {
                        ov.internal = WIN32_STATUS_UNSUCCESSFUL;
                        ov.internal_high = 0;
                        if !lp_number_of_bytes_read.is_null() {
                            unsafe { *lp_number_of_bytes_read = 0 };
                        }
                        unsafe { SetLastError(err) };
                        return 0;
                    }
                }
            }

            return match engine.read_sync(h_file as usize, dst) {
                Ok(n) => {
                    if !lp_number_of_bytes_read.is_null() {
                        unsafe { *lp_number_of_bytes_read = n as u32 };
                    }
                    1
                }
                Err(err) => {
                    if !lp_number_of_bytes_read.is_null() {
                        unsafe { *lp_number_of_bytes_read = 0 };
                    }
                    unsafe { SetLastError(err) };
                    0
                }
            };
        }

        let orig: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            u32,
            *mut u32,
            *mut Win32Overlapped,
        ) -> i32 = unsafe { std::mem::transmute(ORIG_READ_FILE.load(Ordering::Acquire)) };
        unsafe {
            orig(
                h_file,
                lp_buffer,
                n_number_of_bytes_to_read,
                lp_number_of_bytes_read,
                lp_overlapped,
            )
        }
    }

    unsafe extern "system" fn hook_get_overlapped_result(
        h_file: *mut c_void,
        lp_overlapped: *mut Win32Overlapped,
        lp_number_of_bytes_transferred: *mut u32,
        b_wait: i32,
    ) -> i32 {
        if is_virtual_handle(h_file) {
            if lp_overlapped.is_null() || lp_number_of_bytes_transferred.is_null() {
                unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
                return 0;
            }
            let ov = unsafe { &*lp_overlapped };
            unsafe { *lp_number_of_bytes_transferred = ov.internal_high as u32 };
            if ov.internal == WIN32_STATUS_END_OF_FILE {
                unsafe { SetLastError(WIN32_ERROR_HANDLE_EOF) };
                return 0;
            }
            if ov.internal != 0 {
                unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
                return 0;
            }
            return 1;
        }
        let orig: unsafe extern "system" fn(*mut c_void, *mut Win32Overlapped, *mut u32, i32) -> i32 =
            unsafe { std::mem::transmute(ORIG_GET_OVERLAPPED_RESULT.load(Ordering::Acquire)) };
        unsafe { orig(h_file, lp_overlapped, lp_number_of_bytes_transferred, b_wait) }
    }

    unsafe extern "system" fn hook_get_file_size_ex(h_file: *mut c_void, lp_file_size: *mut i64) -> i32 {
        if is_virtual_handle(h_file) {
            if lp_file_size.is_null() {
                unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
                return 0;
            }
            let Some(engine) = ENGINE.get() else {
                unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
                return 0;
            };
            return match engine.get_file_size(h_file as usize) {
                Ok(sz) => {
                    unsafe { *lp_file_size = sz as i64 };
                    1
                }
                Err(err) => {
                    unsafe { SetLastError(err) };
                    0
                }
            };
        }
        let orig: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32 =
            unsafe { std::mem::transmute(ORIG_GET_FILE_SIZE_EX.load(Ordering::Acquire)) };
        unsafe { orig(h_file, lp_file_size) }
    }

    unsafe extern "system" fn hook_get_file_size(h_file: *mut c_void, lp_file_size_high: *mut u32) -> u32 {
        if is_virtual_handle(h_file) {
            let Some(engine) = ENGINE.get() else {
                unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
                return u32::MAX;
            };
            return match engine.get_file_size(h_file as usize) {
                Ok(sz) => {
                    if !lp_file_size_high.is_null() {
                        unsafe { *lp_file_size_high = (sz >> 32) as u32 };
                    }
                    unsafe { SetLastError(0) };
                    (sz & 0xFFFF_FFFF) as u32
                }
                Err(err) => {
                    unsafe { SetLastError(err) };
                    u32::MAX
                }
            };
        }
        let orig: unsafe extern "system" fn(*mut c_void, *mut u32) -> u32 =
            unsafe { std::mem::transmute(ORIG_GET_FILE_SIZE.load(Ordering::Acquire)) };
        unsafe { orig(h_file, lp_file_size_high) }
    }

    unsafe extern "system" fn hook_get_file_attributes_ex_w(
        lp_file_name: *const u16,
        f_info_level_id: u32,
        lp_file_information: *mut c_void,
    ) -> i32 {
        if f_info_level_id == 0 && !lp_file_name.is_null() && !lp_file_information.is_null() {
            if let Some(engine) = ENGINE.get() {
                let path = read_wide_z(lp_file_name);
                if let Some(res) = engine.get_file_attributes_ex(&path) {
                    return match res {
                        Ok(data) => {
                            unsafe { *(lp_file_information as *mut Win32FileAttributeData) = data };
                            1
                        }
                        Err(err) => {
                            unsafe { SetLastError(err) };
                            0
                        }
                    };
                }
            }
        }
        let orig: unsafe extern "system" fn(*const u16, u32, *mut c_void) -> i32 =
            unsafe { std::mem::transmute(ORIG_GET_FILE_ATTRIBUTES_EX_W.load(Ordering::Acquire)) };
        unsafe { orig(lp_file_name, f_info_level_id, lp_file_information) }
    }

    unsafe extern "system" fn hook_get_file_attributes_w(lp_file_name: *const u16) -> u32 {
        if !lp_file_name.is_null() {
            if let Some(engine) = ENGINE.get() {
                let path = read_wide_z(lp_file_name);
                if let Some(attrs) = engine.get_file_attributes(&path) {
                    return attrs;
                }
            }
        }
        let orig: unsafe extern "system" fn(*const u16) -> u32 =
            unsafe { std::mem::transmute(ORIG_GET_FILE_ATTRIBUTES_W.load(Ordering::Acquire)) };
        if (orig as usize) == 0 {
            return WIN32_INVALID_FILE_ATTRIBUTES;
        }
        unsafe { orig(lp_file_name) }
    }

    unsafe extern "system" fn hook_set_file_pointer_ex(
        h_file: *mut c_void,
        li_distance_to_move: i64,
        lp_new_file_pointer: *mut i64,
        dw_move_method: u32,
    ) -> i32 {
        if is_virtual_handle(h_file) {
            let Some(engine) = ENGINE.get() else {
                unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
                return 0;
            };
            return match engine.seek(h_file as usize, li_distance_to_move, dw_move_method) {
                Ok(pos) => {
                    if !lp_new_file_pointer.is_null() {
                        unsafe { *lp_new_file_pointer = pos as i64 };
                    }
                    1
                }
                Err(err) => {
                    unsafe { SetLastError(err) };
                    0
                }
            };
        }
        let orig: unsafe extern "system" fn(*mut c_void, i64, *mut i64, u32) -> i32 =
            unsafe { std::mem::transmute(ORIG_SET_FILE_POINTER_EX.load(Ordering::Acquire)) };
        unsafe { orig(h_file, li_distance_to_move, lp_new_file_pointer, dw_move_method) }
    }

    unsafe extern "system" fn hook_set_file_pointer(
        h_file: *mut c_void,
        l_distance_to_move: i32,
        lp_distance_to_move_high: *mut i32,
        dw_move_method: u32,
    ) -> u32 {
        if is_virtual_handle(h_file) {
            let Some(engine) = ENGINE.get() else {
                unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
                return INVALID_SET_FILE_POINTER;
            };
            let dist = if !lp_distance_to_move_high.is_null() {
                let hi = unsafe { *lp_distance_to_move_high } as i64;
                (hi << 32) | ((l_distance_to_move as u32) as i64)
            } else {
                l_distance_to_move as i64
            };
            return match engine.seek(h_file as usize, dist, dw_move_method) {
                Ok(pos) => {
                    if !lp_distance_to_move_high.is_null() {
                        unsafe { *lp_distance_to_move_high = (pos >> 32) as i32 };
                    }
                    unsafe { SetLastError(0) };
                    (pos & 0xFFFF_FFFF) as u32
                }
                Err(err) => {
                    unsafe { SetLastError(err) };
                    INVALID_SET_FILE_POINTER
                }
            };
        }
        let orig: unsafe extern "system" fn(*mut c_void, i32, *mut i32, u32) -> u32 =
            unsafe { std::mem::transmute(ORIG_SET_FILE_POINTER.load(Ordering::Acquire)) };
        unsafe { orig(h_file, l_distance_to_move, lp_distance_to_move_high, dw_move_method) }
    }

    unsafe extern "system" fn hook_close_handle(h_object: *mut c_void) -> i32 {
        if is_virtual_handle(h_object) {
            let Some(engine) = ENGINE.get() else {
                unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
                return 0;
            };
            if engine.close(h_object as usize) {
                return 1;
            }
            unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
            return 0;
        }
        let orig: unsafe extern "system" fn(*mut c_void) -> i32 =
            unsafe { std::mem::transmute(ORIG_CLOSE_HANDLE.load(Ordering::Acquire)) };
        unsafe { orig(h_object) }
    }

    /// Walk `ArkAscended.exe`'s in-memory PE64 Import Directory and patch matching `KERNEL32.dll` IAT slots.
    /// Loader-lock safe: reads mapped PE headers & writes IAT pointers only (zero DLL loads, zero threads, zero I/O).
    unsafe fn patch_exe_kernel32_iat(base: usize) -> usize {
        if base == 0 {
            return 0;
        }
        let dos_sig = unsafe { std::ptr::read_unaligned(base as *const u16) };
        if dos_sig != 0x5A4D {
            return 0;
        }
        let pe_off = unsafe { std::ptr::read_unaligned((base + 0x3C) as *const u32) } as usize;
        if pe_off == 0 || pe_off > 0x1000 {
            return 0;
        }
        if unsafe { std::ptr::read_unaligned((base + pe_off) as *const u32) } != 0x0000_4550 {
            return 0;
        }
        let opt = base + pe_off + 24;
        if unsafe { std::ptr::read_unaligned(opt as *const u16) } != 0x020B {
            return 0; // PE32+ only
        }
        let imp_rva = unsafe { std::ptr::read_unaligned((opt + 112 + 8) as *const u32) } as usize;
        let imp_size = unsafe { std::ptr::read_unaligned((opt + 112 + 12) as *const u32) } as usize;
        if imp_rva == 0 || imp_size < 20 {
            return 0;
        }

        let mut patched = 0usize;
        let mut idx = 0usize;
        loop {
            let desc = base + imp_rva + idx * 20;
            let oft_rva = unsafe { std::ptr::read_unaligned(desc as *const u32) } as usize;
            let name_rva = unsafe { std::ptr::read_unaligned((desc + 12) as *const u32) } as usize;
            let ft_rva = unsafe { std::ptr::read_unaligned((desc + 16) as *const u32) } as usize;
            if oft_rva == 0 && name_rva == 0 && ft_rva == 0 {
                break;
            }
            idx += 1;

            let dll_name = unsafe { read_cstr((base + name_rva) as *const u8) };
            if !dll_name.eq_ignore_ascii_case("kernel32.dll") {
                continue;
            }

            let lookup_rva = if oft_rva != 0 { oft_rva } else { ft_rva };
            let mut j = 0usize;
            loop {
                let thunk = unsafe { std::ptr::read_unaligned((base + lookup_rva + j * 8) as *const u64) };
                if thunk == 0 {
                    break;
                }
                let iat_slot = (base + ft_rva + j * 8) as *mut usize;
                j += 1;
                if (thunk & (1u64 << 63)) != 0 {
                    continue; // ordinal import
                }
                let fn_name = unsafe { read_cstr((base + thunk as usize + 2) as *const u8) };
                let target: Option<(usize, &AtomicUsize)> = match fn_name {
                    "CreateFileW" => Some((hook_create_file_w as *const () as usize, &ORIG_CREATE_FILE_W)),
                    "ReadFile" => Some((hook_read_file as *const () as usize, &ORIG_READ_FILE)),
                    "GetOverlappedResult" => Some((
                        hook_get_overlapped_result as *const () as usize,
                        &ORIG_GET_OVERLAPPED_RESULT,
                    )),
                    "GetFileSizeEx" => Some((hook_get_file_size_ex as *const () as usize, &ORIG_GET_FILE_SIZE_EX)),
                    "GetFileSize" => Some((hook_get_file_size as *const () as usize, &ORIG_GET_FILE_SIZE)),
                    "GetFileAttributesExW" => Some((
                        hook_get_file_attributes_ex_w as *const () as usize,
                        &ORIG_GET_FILE_ATTRIBUTES_EX_W,
                    )),
                    "GetFileAttributesW" => Some((
                        hook_get_file_attributes_w as *const () as usize,
                        &ORIG_GET_FILE_ATTRIBUTES_W,
                    )),
                    "SetFilePointerEx" => Some((
                        hook_set_file_pointer_ex as *const () as usize,
                        &ORIG_SET_FILE_POINTER_EX,
                    )),
                    "SetFilePointer" => Some((
                        hook_set_file_pointer as *const () as usize,
                        &ORIG_SET_FILE_POINTER,
                    )),
                    "CloseHandle" => Some((hook_close_handle as *const () as usize, &ORIG_CLOSE_HANDLE)),
                    _ => None,
                };
                if let Some((detour, orig_slot)) = target {
                    if unsafe { patch_iat_slot(iat_slot, detour, orig_slot) } {
                        patched += 1;
                    }
                }
            }
        }
        patched
    }

    pub fn ensure_installed() {
        if !crate::asa_client_prof_is_active_internal() {
            return;
        }
        if INSTALL_ATTEMPTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Some(cfg) = VirtualUcasConfig::from_env() else {
            return; // Opt-in env var unset: zero IAT modifications, zero overhead.
        };
        let Ok(engine) = VirtualUcasEngine::new(cfg) else {
            return;
        };
        if ENGINE.set(engine).is_err() {
            return;
        }
        let exe_base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let count = unsafe { patch_exe_kernel32_iat(exe_base) };
        HOOKED_SLOTS.store(count, Ordering::Release);
    }

    static HOSTED_ENGINE: std::sync::RwLock<Option<Box<VirtualUcasEngine>>> =
        std::sync::RwLock::new(None);
    static HOSTED_SLOT_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn hosted_read_at_cb(
        ctx: *mut c_void,
        offset: u64,
        dst: *mut u8,
        len: usize,
        out_bytes_read: *mut usize,
    ) -> i32 {
        if ctx.is_null() {
            return -(crate::virtual_ucas::WIN32_ERROR_INVALID_HANDLE as i32);
        }
        let eng = unsafe { &*(ctx as *const VirtualUcasEngine) };
        let slice = if len == 0 || dst.is_null() {
            &mut [][..]
        } else {
            unsafe { std::slice::from_raw_parts_mut(dst, len) }
        };
        match eng.read_at_unchecked(offset, slice) {
            ReadAtOutcome::Bytes(n) => {
                if !out_bytes_read.is_null() {
                    unsafe { *out_bytes_read = n };
                }
                0
            }
            ReadAtOutcome::Eof => {
                if !out_bytes_read.is_null() {
                    unsafe { *out_bytes_read = 0 };
                }
                1
            }
            ReadAtOutcome::Error(err) => {
                if !out_bytes_read.is_null() {
                    unsafe { *out_bytes_read = 0 };
                }
                -(err as i32)
            }
        }
    }

    unsafe extern "C" fn hosted_probe_size_cb(ctx: *mut c_void, out_size: *mut u64) -> i32 {
        if ctx.is_null() || out_size.is_null() {
            return -1;
        }
        let eng = unsafe { &*(ctx as *const VirtualUcasEngine) };
        match eng.file_size() {
            Ok(sz) => {
                unsafe { *out_size = sz };
                0
            }
            Err(_) => -2,
        }
    }

    /// Attach payload's HTTP Range reader onto `asa-client-loader`'s persistent `KERNEL32.dll` IAT handle table.
    /// Open `pakchunk99-Windows.ucas` Win32 handles stay alive in `asa-client-loader` across hot-reloads!
    pub fn attach_hosted(host: &crate::host_abi::ClientHostApi) {
        let Some(cfg) = VirtualUcasConfig::from_env() else {
            return;
        };
        let Ok(engine) = VirtualUcasEngine::new(cfg) else {
            return;
        };
        let boxed = Box::new(engine);
        let ctx_ptr = (&*boxed as *const VirtualUcasEngine) as *mut c_void;
        if let Ok(mut g) = HOSTED_ENGINE.write() {
            *g = Some(boxed);
        }
        HOSTED_SLOT_COUNT.store((host.vucas_hooked_slots)(), Ordering::Release);
        unsafe {
            (host.set_vucas_reader)(ctx_ptr, Some(hosted_read_at_cb), Some(hosted_probe_size_cb));
        }
    }

    /// Unregister payload's reader callback from `asa-client-loader` and drop pooled TCP connections,
    /// leaving `asa-client-loader`'s open Win32 virtual `.ucas` handles completely intact for v2!
    pub fn detach_hosted(host: Option<&crate::host_abi::ClientHostApi>) {
        if let Some(h) = host {
            unsafe {
                (h.set_vucas_reader)(std::ptr::null_mut(), None, None);
            }
        }
        if let Ok(mut g) = HOSTED_ENGINE.write() {
            *g = None;
        }
        HOSTED_SLOT_COUNT.store(0, Ordering::Release);
    }

    pub fn read_stats_snapshot() -> VirtualUcasStats {
        if let Ok(g) = HOSTED_ENGINE.read() {
            if let Some(e) = g.as_deref() {
                return e.telemetry.snapshot();
            }
        }
        match ENGINE.get() {
            Some(e) => e.telemetry.snapshot(),
            None => VirtualUcasStats::default(),
        }
    }

    pub fn drain_hot_offsets(max_top: usize) -> (usize, Vec<super::HotOffsetEntry>) {
        if let Ok(g) = HOSTED_ENGINE.read() {
            if let Some(e) = g.as_deref() {
                return e.telemetry.drain_hot_offsets(max_top);
            }
        }
        match ENGINE.get() {
            Some(e) => e.telemetry.drain_hot_offsets(max_top),
            None => (0, Vec::new()),
        }
    }

    pub fn last_error_snapshot() -> Option<String> {
        if let Ok(g) = HOSTED_ENGINE.read() {
            if let Some(e) = g.as_deref() {
                return e.telemetry.last_error();
            }
        }
        ENGINE.get().and_then(|e| e.telemetry.last_error())
    }

    pub fn hooked_slot_count() -> usize {
        let hosted = HOSTED_SLOT_COUNT.load(Ordering::Acquire);
        if hosted > 0 {
            hosted
        } else {
            HOOKED_SLOTS.load(Ordering::Acquire)
        }
    }
}

pub fn ensure_installed() {
    #[cfg(windows)]
    win_hooks::ensure_installed();
}

pub fn attach_hosted(host: &crate::host_abi::ClientHostApi) {
    #[cfg(windows)]
    win_hooks::attach_hosted(host);
    #[cfg(not(windows))]
    let _ = host;
}

pub fn detach_hosted(host: Option<&crate::host_abi::ClientHostApi>) {
    #[cfg(windows)]
    win_hooks::detach_hosted(host);
    #[cfg(not(windows))]
    let _ = host;
}

pub fn read_stats_snapshot() -> VirtualUcasStats {
    #[cfg(windows)]
    {
        win_hooks::read_stats_snapshot()
    }
    #[cfg(not(windows))]
    {
        VirtualUcasStats::default()
    }
}

pub fn drain_hot_offsets(max_top: usize) -> (usize, Vec<HotOffsetEntry>) {
    #[cfg(windows)]
    {
        win_hooks::drain_hot_offsets(max_top)
    }
    #[cfg(not(windows))]
    {
        let _ = max_top;
        (0, Vec::new())
    }
}

pub fn last_error_snapshot() -> Option<String> {
    #[cfg(windows)]
    {
        win_hooks::last_error_snapshot()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn hooked_slot_count() -> usize {
    #[cfg(windows)]
    {
        win_hooks::hooked_slot_count()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{Seek, SeekFrom};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::thread;

    /// Deterministic byte generator for arbitrarily large virtual files (e.g. 60 GiB) without allocating 60 GiB RAM.
    #[inline]
    fn synthetic_byte_at(offset: u64) -> u8 {
        let mut x = offset.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        (x & 0xFF) as u8
    }

    fn expected_slice(offset: u64, len: usize) -> Vec<u8> {
        (0..len).map(|i| synthetic_byte_at(offset + i as u64)).collect()
    }

    struct MockRangeServer {
        url: String,
        stop: Arc<AtomicBool>,
        requests: Arc<AtomicU64>,
        addr: SocketAddr,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MockRangeServer {
        /// Starts a local keep-alive HTTP/1.1 Range server emulating a `virtual_size`-byte `.ucas` file
        /// (supports >4 GiB offsets, optional HEAD support to test BOTH HEAD and client-stream GET-0-0 fallback).
        fn start(virtual_size: u64, support_head: bool) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(AtomicU64::new(0));
            let stop_bg = stop.clone();
            let req_bg = requests.clone();

            let handle = thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let st = stop_bg.clone();
                            let rq = req_bg.clone();
                            thread::spawn(move || {
                                let mut writer = stream.try_clone().unwrap();
                                let mut reader = BufReader::new(stream);
                                let mut line = String::new();
                                while !st.load(Ordering::Relaxed) {
                                    line.clear();
                                    let Ok(n) = reader.read_line(&mut line) else {
                                        break;
                                    };
                                    if n == 0 {
                                        break;
                                    }
                                    let mut parts = line.trim().split_whitespace();
                                    let method = parts.next().unwrap_or("").to_string();
                                    let path = parts.next().unwrap_or("").to_string();
                                    let mut range: Option<(u64, u64)> = None;
                                    loop {
                                        line.clear();
                                        let Ok(hn) = reader.read_line(&mut line) else {
                                            return;
                                        };
                                        if hn == 0 || line == "\r\n" || line == "\n" {
                                            break;
                                        }
                                        if let Some((k, v)) = line.split_once(':') {
                                            if k.trim().eq_ignore_ascii_case("range") {
                                                if let Some(spec) = v.trim().strip_prefix("bytes=") {
                                                    if let Some((s, e)) = spec.split_once('-') {
                                                        if let (Ok(start), Ok(end)) =
                                                            (s.parse::<u64>(), e.parse::<u64>())
                                                        {
                                                            range = Some((start, end));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    rq.fetch_add(1, Ordering::Relaxed);
                                    if path != "/ucas/pakchunk99-Windows" {
                                        let _ = writer.write_all(
                                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                                        );
                                        let _ = writer.flush();
                                        continue;
                                    }
                                    if method == "HEAD" {
                                        if support_head {
                                            let hdr = format!(
                                                "HTTP/1.1 200 OK\r\nContent-Length: {virtual_size}\r\nAccept-Ranges: bytes\r\nConnection: keep-alive\r\n\r\n"
                                            );
                                            let _ = writer.write_all(hdr.as_bytes());
                                        } else {
                                            let _ = writer.write_all(
                                                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                                            );
                                        }
                                        let _ = writer.flush();
                                        continue;
                                    }
                                    if method == "GET" {
                                        if let Some((start, end)) = range {
                                            if start <= end && end < virtual_size {
                                                let len = (end - start + 1) as usize;
                                                let body = expected_slice(start, len);
                                                let hdr = format!(
                                                    "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {start}-{end}/{virtual_size}\r\nContent-Length: {len}\r\nConnection: keep-alive\r\n\r\n"
                                                );
                                                if writer.write_all(hdr.as_bytes()).is_err()
                                                    || writer.write_all(&body).is_err()
                                                    || writer.flush().is_err()
                                                {
                                                    break;
                                                }
                                                continue;
                                            }
                                        }
                                    }
                                    let _ = writer.write_all(
                                        b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                                    );
                                    let _ = writer.flush();
                                }
                            });
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                url: format!("http://{addr}/ucas/pakchunk99-Windows"),
                stop,
                requests,
                addr,
                handle: Some(handle),
            }
        }
    }

    impl Drop for MockRangeServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = TcpStream::connect(self.addr);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn env_config_and_filename_matching_are_strict_opt_in() {
        assert!(VirtualUcasConfig::from_env_fn(|_| None).is_none());

        let mut env = HashMap::new();
        env.insert(
            "ASA_VIRTUAL_UCAS_URL",
            "http://127.0.0.1:8088/ucas/pakchunk99-Windows".to_string(),
        );
        env.insert("ASA_VIRTUAL_UCAS_SIZE", "59049730288".to_string());
        let cfg = VirtualUcasConfig::from_env_fn(|k| env.get(k).cloned()).unwrap();
        assert_eq!(cfg.endpoint.host, "127.0.0.1");
        assert_eq!(cfg.endpoint.port, 8088);
        assert_eq!(cfg.endpoint.path, "/ucas/pakchunk99-Windows");
        assert_eq!(cfg.target_filename, "pakchunk99-Windows.ucas");
        assert_eq!(cfg.explicit_size, Some(59_049_730_288));

        assert!(matches_virtual_filename(
            r"\\?\C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk99-Windows.ucas",
            "pakchunk99-Windows.ucas"
        ));
        assert!(matches_virtual_filename(
            "../../../ShooterGame/Content/Paks/PakChunk99-Windows.UCAS",
            "pakchunk99-Windows.ucas"
        ));
        assert!(!matches_virtual_filename(
            r"C:\Paks\pakchunk99-Windows.utoc",
            "pakchunk99-Windows.ucas"
        ));
        assert!(!matches_virtual_filename(
            r"C:\Paks\other_pakchunk99-Windows.ucas",
            "pakchunk99-Windows.ucas"
        ));
    }

    #[test]
    fn loopback_http_range_bridge_proves_64bit_overlapped_sync_seek_eof_and_concurrency() {
        // Emulate the exact 59.05 GB (>4 GiB) pakchunk99-Windows.ucas size!
        let virtual_size: u64 = 59_049_730_288; // ~55.0 GiB (OffsetHigh = 13!)
        let srv = MockRangeServer::start(virtual_size, false); // Forces client-stream GET Range: bytes=0-0 probe!

        let cfg = VirtualUcasConfig {
            endpoint: parse_http_url(&srv.url).unwrap(),
            target_filename: DEFAULT_VIRTUAL_UCAS_FILE.to_string(),
            explicit_size: None, // Probe from server!
            pool_size: 8,
            overlay_path: None,
            overlay_offset: None,
        };
        let engine = Arc::new(VirtualUcasEngine::new(cfg).unwrap());

        // 1. GetFileAttributesW + GetFileAttributesExW (verifies 64-bit size split into High/Low)
        let path = r"\\?\C:\Steam\ARK Survival Ascended\ShooterGame\Content\Paks\pakchunk99-Windows.ucas";
        assert_eq!(engine.get_file_attributes(path), Some(WIN32_FILE_ATTRIBUTE_NORMAL));
        assert_eq!(engine.get_file_attributes(r"C:\Paks\pakchunk0-Windows.ucas"), None);
        let attr = engine.get_file_attributes_ex(path).unwrap().unwrap();
        let attr_size = ((attr.n_file_size_high as u64) << 32) | (attr.n_file_size_low as u64);
        assert_eq!(attr_size, virtual_size);
        assert!(attr.n_file_size_high >= 13, "must report >4 GiB high dword");

        // 2. Open + GetFileSizeEx + write-access rejection
        assert_eq!(
            engine.open(path, WIN32_GENERIC_WRITE, 0),
            OpenOutcome::AccessDenied
        );
        let OpenOutcome::Opened(h) = engine.open(path, 0x8000_0000, 0x4000_0080) else {
            panic!("expected virtual handle");
        };
        assert!(is_virtual_handle(h as *mut c_void));
        assert!(!is_virtual_handle(0x140 as *mut c_void));
        assert!(!is_virtual_handle(usize::MAX as *mut c_void));
        assert_eq!(engine.get_file_size(h).unwrap(), virtual_size);

        // 3. Overlapped >4 GiB 64-bit offsets (verifying Offset + OffsetHigh reconstruction)
        for &off in &[
            0u64,
            4096,
            (1u64 << 32) - 17,     // straddles 4 GiB boundary!
            (1u64 << 32) + 65_536, // >4 GiB (OffsetHigh = 1)
            42_949_672_960 + 1234, // 40 GiB (OffsetHigh = 10)
            virtual_size - 4096,   // final 4 KiB of 59 GB container
        ] {
            let mut ov = Win32Overlapped::default();
            ov.set_byte_offset(off);
            assert_eq!(ov.byte_offset(), off);
            if off >= (1u64 << 32) {
                assert!(ov.offset_high > 0, "OffsetHigh must be non-zero for >4 GiB offset");
            }
            let mut buf = vec![0u8; 4096];
            assert_eq!(engine.read_at(h, ov.byte_offset(), &mut buf), ReadAtOutcome::Bytes(4096));
            assert_eq!(buf, expected_slice(off, 4096), "bit-exact mismatch at offset {off}");
        }

        // 4. Synchronous ReadFile + SetFilePointerEx (FILE_BEGIN, FILE_CURRENT, FILE_END, negative seek error)
        let high_off = (5u64 << 32) + 8192; // >20 GiB
        assert_eq!(engine.seek(h, high_off as i64, WIN32_FILE_BEGIN).unwrap(), high_off);
        let mut sync1 = vec![0u8; 1024];
        assert_eq!(engine.read_sync(h, &mut sync1).unwrap(), 1024);
        assert_eq!(sync1, expected_slice(high_off, 1024));

        // FILE_CURRENT advances sequentially after sync read
        assert_eq!(engine.seek(h, 512, WIN32_FILE_CURRENT).unwrap(), high_off + 1536);
        let mut sync2 = vec![0u8; 256];
        assert_eq!(engine.read_sync(h, &mut sync2).unwrap(), 256);
        assert_eq!(sync2, expected_slice(high_off + 1536, 256));

        // Negative seek fails with ERROR_NEGATIVE_SEEK
        assert_eq!(
            engine.seek(h, -10, WIN32_FILE_BEGIN).unwrap_err(),
            WIN32_ERROR_NEGATIVE_SEEK
        );

        // 5. Partial EOF clamping & exact EOF
        assert_eq!(
            engine.seek(h, -100, WIN32_FILE_END).unwrap(),
            virtual_size - 100
        );
        let mut tail = vec![0xAAu8; 512];
        assert_eq!(engine.read_sync(h, &mut tail).unwrap(), 100);
        assert_eq!(&tail[..100], expected_slice(virtual_size - 100, 100).as_slice());

        // Reading at exact EOF: sync returns Ok(0), overlapped returns ReadAtOutcome::Eof
        let mut eof_buf = [0u8; 64];
        assert_eq!(engine.read_sync(h, &mut eof_buf).unwrap(), 0);
        assert_eq!(engine.read_at(h, virtual_size, &mut eof_buf), ReadAtOutcome::Eof);
        assert_eq!(engine.read_at(h, virtual_size + 4096, &mut eof_buf), ReadAtOutcome::Eof);

        // 6. Concurrent multi-thread overlapped reads (8 threads x 8 >4 GiB reads on same handle)
        let mut joins = Vec::new();
        for t in 0..8u64 {
            let eng = engine.clone();
            joins.push(thread::spawn(move || {
                for iter in 0..8u64 {
                    let off = ((t + 1) << 32) + iter * 131_072 + t * 37;
                    let len = 8192 + ((iter as usize) * 513);
                    let mut buf = vec![0u8; len];
                    assert_eq!(eng.read_at(h, off, &mut buf), ReadAtOutcome::Bytes(len));
                    assert_eq!(buf, expected_slice(off, len));
                }
            }));
        }
        for j in joins {
            j.join().unwrap();
        }

        // 7. CloseHandle invalidates generation so stale handle cannot be reused
        assert!(engine.close(h));
        assert!(!engine.close(h)); // double-close fails cleanly
        assert_eq!(
            engine.read_at(h, 0, &mut eof_buf),
            ReadAtOutcome::Error(WIN32_ERROR_INVALID_HANDLE)
        );

        // 8. Telemetry verification
        let snap = engine.telemetry.snapshot();
        assert!(snap.active);
        assert_eq!(snap.errors, 0);
        assert!(snap.reads >= 6 + 3 + 64, "expected >=73 reads, got {}", snap.reads);
        assert!(snap.bytes > 500_000);
        assert!(srv.requests.load(Ordering::Relaxed) >= snap.reads);
    }

    #[test]
    fn head_probe_works_for_standard_http_range_servers() {
        let srv = MockRangeServer::start(12_345_678_901, true);
        let cfg = VirtualUcasConfig {
            endpoint: parse_http_url(&srv.url).unwrap(),
            target_filename: DEFAULT_VIRTUAL_UCAS_FILE.to_string(),
            explicit_size: None,
            pool_size: 2,
            overlay_path: None,
            overlay_offset: None,
        };
        let engine = VirtualUcasEngine::new(cfg).unwrap();
        assert_eq!(engine.file_size().unwrap(), 12_345_678_901);
    }

    fn rva_to_file_offset(sections: &[(u32, u32, u32, u32)], rva: u32) -> Option<u64> {
        for &(va, vsz, raw_ptr, raw_sz) in sections {
            let span = vsz.max(raw_sz);
            if rva >= va && rva < va.saturating_add(span) {
                let off = rva - va;
                if off < raw_sz {
                    return Some((raw_ptr + off) as u64);
                }
            }
        }
        None
    }

    #[test]
    fn offline_verify_arkascended_exe_kernel32_iat_and_iodispatcher_callsites() {
        let candidate = std::env::var("ASA_CLIENT_EXE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(
                    r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe",
                )
            });
        if !candidate.is_file() {
            return;
        }
        let mut f = File::open(&candidate).expect("open ArkAscended.exe");
        let mut hdr = [0u8; 0x2000];
        f.read_exact(&mut hdr).expect("read PE headers");
        assert_eq!(u16::from_le_bytes(hdr[0..2].try_into().unwrap()), 0x5A4D);
        let pe = u32::from_le_bytes(hdr[0x3C..0x40].try_into().unwrap()) as usize;
        assert_eq!(&hdr[pe..pe + 4], b"PE\0\0");
        let nsec = u16::from_le_bytes(hdr[pe + 6..pe + 8].try_into().unwrap()) as usize;
        let opt_sz = u16::from_le_bytes(hdr[pe + 20..pe + 22].try_into().unwrap()) as usize;
        let opt = pe + 24;
        let imp_rva = u32::from_le_bytes(hdr[opt + 112 + 8..opt + 112 + 12].try_into().unwrap());

        let mut sections = Vec::with_capacity(nsec);
        for i in 0..nsec {
            let s = opt + opt_sz + i * 40;
            let vsz = u32::from_le_bytes(hdr[s + 8..s + 12].try_into().unwrap());
            let va = u32::from_le_bytes(hdr[s + 12..s + 16].try_into().unwrap());
            let rsz = u32::from_le_bytes(hdr[s + 16..s + 20].try_into().unwrap());
            let rptr = u32::from_le_bytes(hdr[s + 20..s + 24].try_into().unwrap());
            sections.push((va, vsz, rptr, rsz));
        }

        fn read_at(f: &mut File, sections: &[(u32, u32, u32, u32)], rva: u32, len: usize) -> Vec<u8> {
            let off = rva_to_file_offset(sections, rva)
                .unwrap_or_else(|| panic!("RVA 0x{rva:08X} unmapped"));
            f.seek(SeekFrom::Start(off)).unwrap();
            let mut b = vec![0u8; len];
            f.read_exact(&mut b).unwrap();
            b
        }
        fn read_cstr(f: &mut File, sections: &[(u32, u32, u32, u32)], rva: u32) -> String {
            let b = read_at(f, sections, rva, 128);
            let z = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            String::from_utf8_lossy(&b[..z]).into_owned()
        }

        // 1. Walk PE64 Import Directory and collect all KERNEL32.dll import IAT RVAs.
        let mut k32_iat: HashMap<String, u32> = HashMap::new();
        for i in 0u32..256 {
            let d = read_at(&mut f, &sections, imp_rva + i * 20, 20);
            let oft = u32::from_le_bytes(d[0..4].try_into().unwrap());
            let name_rva = u32::from_le_bytes(d[12..16].try_into().unwrap());
            let ft = u32::from_le_bytes(d[16..20].try_into().unwrap());
            if oft == 0 && name_rva == 0 && ft == 0 {
                break;
            }
            if !read_cstr(&mut f, &sections, name_rva).eq_ignore_ascii_case("kernel32.dll") {
                continue;
            }
            let lookup = if oft != 0 { oft } else { ft };
            for j in 0u32..4096 {
                let tb = read_at(&mut f, &sections, lookup + j * 8, 8);
                let thunk = u64::from_le_bytes(tb.try_into().unwrap());
                if thunk == 0 {
                    break;
                }
                if (thunk & (1u64 << 63)) != 0 {
                    continue;
                }
                let fn_name = read_cstr(&mut f, &sections, (thunk as u32) + 2);
                k32_iat.insert(fn_name, ft + j * 8);
            }
        }

        // Verify all 10 hooked KERNEL32.dll APIs exist at their exact expected IAT RVAs.
        for &(name, expected_rva) in HOOKED_KERNEL32_APIS {
            let actual = k32_iat
                .get(name)
                .copied()
                .unwrap_or_else(|| panic!("missing KERNEL32.dll import: {name}"));
            assert_eq!(
                actual, expected_rva,
                "IAT RVA mismatch for KERNEL32!{name}: expected 0x{expected_rva:08X}, got 0x{actual:08X}"
            );
        }

        // Confirm async IOCP / DeviceIoControl APIs are NOT imported by ArkAscended.exe.
        for absent in [
            "DeviceIoControl",
            "CreateIoCompletionPort",
            "GetQueuedCompletionStatus",
            "ReadFileEx",
            "ReadFileScatter",
        ] {
            assert!(
                !k32_iat.contains_key(absent),
                "unexpected KERNEL32 import {absent} present in ArkAscended.exe"
            );
        }

        // 2. Verify FWindowsPlatformIoDispatcher (0x01A66810) and .ucas mount (0x01A5A4B0) prologues are valid executable code.
        let disp_pro = read_at(&mut f, &sections, io_callsites::WINDOWS_PLATFORM_IO_DISPATCHER_FN, 8);
        assert_eq!(&disp_pro[0..4], &[0x40, 0x55, 0x53, 0x56]); // push rbp; push rbx; push rsi
        let mount_pro = read_at(&mut f, &sections, io_callsites::IO_DISPATCHER_MOUNT_UCAS_FN, 4);
        assert_ne!(mount_pro, [0, 0, 0, 0]);

        // 3. Verify EVERY FWindowsPlatformFile / FFileHandleWindows Win32 call site is an exact `FF 15 <disp32>` targeting its IAT slot!
        for &(label, call_rva, expected_iat_rva) in io_callsites::VERIFIED_CALLSITES {
            let insn = read_at(&mut f, &sections, call_rva, 6);
            assert_eq!(
                &insn[0..2],
                &[0xFF, 0x15],
                "{label} @ 0x{call_rva:08X} is not `call qword ptr [rip+disp32]`"
            );
            let disp = i32::from_le_bytes(insn[2..6].try_into().unwrap());
            let target = (call_rva as i64 + 6 + disp as i64) as u32;
            assert_eq!(
                target, expected_iat_rva,
                "{label} @ 0x{call_rva:08X} resolves to 0x{target:08X}, expected IAT 0x{expected_iat_rva:08X}"
            );
        }
    }

    #[test]
    fn synthetic_overlay_serves_repacked_container_header_and_straddles_cleanly() {
        let virtual_size: u64 = 59_049_790_432;
        let overlay_offset: u64 = 59_049_073_296;
        let overlay_bytes: Vec<u8> = (0..1024usize).map(|i| ((i * 37 + 11) & 0xFF) as u8).collect();
        let tmp_path = std::env::temp_dir().join(format!(
            "asa_vucas_overlay_test_{}.hdr",
            std::process::id()
        ));
        std::fs::write(&tmp_path, &overlay_bytes).expect("write temp overlay");

        // Loopback server refuses requests at >= overlay_offset (simulating unmapped synthetic FIoContainerHeader in Depot 2399831).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let srv = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut writer = stream.try_clone().unwrap();
                        let mut reader = BufReader::new(stream);
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                break;
                            }
                            let mut range: Option<(u64, u64)> = None;
                            loop {
                                line.clear();
                                let n = reader.read_line(&mut line).unwrap_or(0);
                                if n == 0 || line == "\r\n" || line == "\n" {
                                    break;
                                }
                                if let Some(rest) = line
                                    .trim()
                                    .strip_prefix("Range: bytes=")
                                    .or_else(|| line.trim().strip_prefix("range: bytes="))
                                {
                                    if let Some((s, e)) = rest.split_once('-') {
                                        if let (Ok(sv), Ok(ev)) = (s.parse::<u64>(), e.parse::<u64>()) {
                                            range = Some((sv, ev));
                                        }
                                    }
                                }
                            }
                            let Some((s, e)) = range else {
                                break;
                            };
                            if e >= overlay_offset {
                                let _ = writer.write_all(
                                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 8\r\nConnection: close\r\n\r\nunmapped",
                                );
                                break;
                            }
                            let len = (e - s + 1) as usize;
                            let body: Vec<u8> = (0..len)
                                .map(|i| (((s + i as u64) * 13 + 7) & 0xFF) as u8)
                                .collect();
                            let hdr = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{e}/{virtual_size}\r\nContent-Length: {len}\r\nConnection: keep-alive\r\n\r\n"
                            );
                            if writer.write_all(hdr.as_bytes()).is_err()
                                || writer.write_all(&body).is_err()
                                || writer.flush().is_err()
                            {
                                break;
                            }
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        let cfg = VirtualUcasConfig {
            endpoint: parse_http_url(&format!("http://{addr}/ucas/pakchunk99-Windows")).unwrap(),
            target_filename: DEFAULT_VIRTUAL_UCAS_FILE.into(),
            explicit_size: Some(virtual_size),
            pool_size: 4,
            overlay_path: Some(tmp_path.to_string_lossy().into_owned()),
            overlay_offset: Some(overlay_offset),
        };
        let eng = VirtualUcasEngine::new(cfg).expect("engine init");
        let OpenOutcome::Opened(h) = eng.open(r"C:\Game\pakchunk99-Windows.ucas", 0x8000_0000, 0x4000_0000) else {
            panic!("expected Opened");
        };

        // 1. Pure CDN read before overlay -> served over HTTP 206
        let mut buf_cdn = vec![0u8; 256];
        assert_eq!(eng.read_at(h, 4096, &mut buf_cdn), ReadAtOutcome::Bytes(256));
        for (i, &b) in buf_cdn.iter().enumerate() {
            assert_eq!(b, (((4096u64 + i as u64) * 13 + 7) & 0xFF) as u8);
        }

        // 2. Pure overlay read inside synthetic FIoContainerHeader -> served in-memory, never hits 500!
        let mut buf_ov = vec![0u8; 512];
        assert_eq!(
            eng.read_at(h, overlay_offset + 128, &mut buf_ov),
            ReadAtOutcome::Bytes(512)
        );
        assert_eq!(&buf_ov[..], &overlay_bytes[128..640]);

        // 3. Straddling read across [overlay_offset - 64 .. overlay_offset + 64) -> spliced HTTP + overlay bit-exact!
        let mut buf_straddle = vec![0u8; 128];
        assert_eq!(
            eng.read_at(h, overlay_offset - 64, &mut buf_straddle),
            ReadAtOutcome::Bytes(128)
        );
        for i in 0..64 {
            assert_eq!(
                buf_straddle[i],
                ((((overlay_offset - 64) + i as u64) * 13 + 7) & 0xFF) as u8
            );
        }
        assert_eq!(&buf_straddle[64..128], &overlay_bytes[0..64]);

        let stats = eng.telemetry.snapshot();
        assert_eq!(stats.reads, 3);
        assert_eq!(stats.bytes, 256 + 512 + 128);
        assert_eq!(stats.errors, 0);

        drop(eng);
        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        let _ = srv.join();
        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn retry_backoff_recovers_from_502_reset_and_proxy_hot_restart_with_zero_errors() {
        assert_eq!(RETRY_BACKOFF_MS, [50, 150, 400]);
        assert!(is_retryable_http_error("HTTP 502 for Range bytes=0-63"));
        assert!(is_retryable_http_error("connect 127.0.0.1:8088 failed: connection refused"));
        assert!(is_retryable_http_error("unexpected EOF reading HTTP status line"));
        assert!(!is_retryable_http_error("HTTP 404 for Range bytes=0-63"));
        assert!(!is_retryable_http_error("HTTP 416 for Range bytes=0-63"));

        // 1. Server returns 502 on attempt 1, drops socket (EOF) on attempt 2, succeeds 206 on attempt 3!
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind flaky proxy");
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicU64::new(0));
        let attempts_bg = attempts.clone();
        let srv = thread::spawn(move || {
            for _ in 0..3 {
                let Ok((stream, _)) = listener.accept() else {
                    break;
                };
                let n = attempts_bg.fetch_add(1, Ordering::AcqRel) + 1;
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                if n == 1 {
                    let _ = writer.write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    let _ = writer.flush();
                } else if n == 2 {
                    // Simulate abrupt connection drop / proxy kill mid-request
                    drop(writer);
                } else {
                    let body = expected_slice(4096, 128);
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4096-4223/1048576\r\nContent-Length: 128\r\nConnection: keep-alive\r\n\r\n"
                    );
                    let _ = writer.write_all(hdr.as_bytes());
                    let _ = writer.write_all(&body);
                    let _ = writer.flush();
                }
            }
        });

        let cfg = VirtualUcasConfig {
            endpoint: parse_http_url(&format!("http://{addr}/ucas/pakchunk99-Windows")).unwrap(),
            target_filename: DEFAULT_VIRTUAL_UCAS_FILE.into(),
            explicit_size: Some(1_048_576),
            pool_size: 2,
            overlay_path: None,
            overlay_offset: None,
        };
        let eng = VirtualUcasEngine::new(cfg).unwrap();
        let OpenOutcome::Opened(h) =
            eng.open(r"C:\Game\pakchunk99-Windows.ucas", 0x8000_0000, 0x4000_0000)
        else {
            panic!("expected Opened");
        };

        let t0 = Instant::now();
        let mut buf = vec![0u8; 128];
        assert_eq!(eng.read_at(h, 4096, &mut buf), ReadAtOutcome::Bytes(128));
        let elapsed_ms = t0.elapsed().as_millis();
        assert_eq!(buf, expected_slice(4096, 128));
        assert_eq!(attempts.load(Ordering::Acquire), 3);
        assert!(
            elapsed_ms >= 150,
            "expected >=150ms backoff across 2 retries (50ms + 150ms), got {elapsed_ms}ms"
        );
        let snap = eng.telemetry.snapshot();
        assert_eq!(snap.errors, 0, "transient proxy restart must recover with 0 vucas_errors");
        assert_eq!(snap.reads, 1);

        let _ = srv.join();
    }

    #[test]
    fn retry_exhaustion_records_error_detail_and_fails_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind dead proxy");
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicU64::new(0));
        let attempts_bg = attempts.clone();
        let srv = thread::spawn(move || {
            for _ in 0..4 {
                let Ok((stream, _)) = listener.accept() else {
                    break;
                };
                attempts_bg.fetch_add(1, Ordering::AcqRel);
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                let _ = writer.write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = writer.flush();
            }
        });

        let client = HttpRangeClient::new(
            parse_http_url(&format!("http://{addr}/ucas/pakchunk99-Windows")).unwrap(),
            2,
        )
        .unwrap()
        .with_retry_backoff_ms([5, 10, 15]);

        let mut buf = [0u8; 64];
        let err = client.read_range_into(0, &mut buf).unwrap_err();
        assert!(err.contains("HTTP 502"), "expected HTTP 502 error, got {err}");
        // 1 initial attempt + 3 retries = 4 total attempts
        assert_eq!(attempts.load(Ordering::Acquire), 4);
        let _ = srv.join();
    }

    #[test]
    fn telemetry_hot_offsets_ranks_drains_and_bounds_window_memory() {
        let tel = VirtualUcasTelemetry::default();
        tel.set_active(true);
        for _ in 0..5 {
            tel.record_read_at(0x4c68_0000, 262_144, 420);
        }
        for _ in 0..3 {
            tel.record_read_at(0x5904_0000, 262_144, 510);
        }
        tel.record_read_at(0x0001_0000, 65_536, 150);

        let stats = tel.snapshot();
        assert_eq!(stats.reads, 9);
        assert_eq!(stats.bytes, 8 * 262_144 + 65_536);

        let (unique, top) = tel.drain_hot_offsets(2);
        assert_eq!(unique, 3);
        assert_eq!(
            top,
            vec![
                HotOffsetEntry {
                    offset: 0x4c68_0000,
                    len: 262_144,
                    count: 5,
                },
                HotOffsetEntry {
                    offset: 0x5904_0000,
                    len: 262_144,
                    count: 3,
                },
            ]
        );

        // Drain resets per-window tracking without resetting cumulative read/byte counters.
        let (unique_after, top_after) = tel.drain_hot_offsets(8);
        assert_eq!(unique_after, 0);
        assert!(top_after.is_empty());
        assert_eq!(tel.snapshot().reads, 9);
    }
}
