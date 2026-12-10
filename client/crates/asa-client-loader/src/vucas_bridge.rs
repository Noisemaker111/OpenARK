// vucas_bridge.rs — Persistent `KERNEL32.dll` IAT virtual `.ucas` handle table owned by `asa-client-loader` (`VERSION.dll`).
// Because open Win32 handles (e.g. `pakchunk99-Windows.ucas`), their 64-bit file cursors, and the IAT thunks
// live permanently inside `asa-client-loader`, hot-reloading `asa_client_payload.dll` NEVER breaks an open handle!
// In-flight `ReadFile` calls drain cleanly before v1 detaches and seamlessly resume on v2 once v2 attaches.

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::host_abi::{VucasProbeSizeFn, VucasReadAtFn};
use crate::local_cas::{LocalCasOutcome, LocalCasReader};
use crate::win32::{GetModuleHandleW, PAGE_READWRITE, SetEvent, SetLastError, VirtualProtect};

pub const DEFAULT_VIRTUAL_UCAS_FILE: &str = "pakchunk99-Windows.ucas";

const VHANDLE_TAG_MASK: usize = 0xFFFF_FFFF_0000_0000;
const VHANDLE_TAG: usize = 0x5655_4341_0000_0000;

const WIN32_GENERIC_WRITE: u32 = 0x4000_0000;
const WIN32_FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const WIN32_INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;
const WIN32_FILE_BEGIN: u32 = 0;
const WIN32_FILE_CURRENT: u32 = 1;
const WIN32_FILE_END: u32 = 2;
const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
const WIN32_ERROR_INVALID_HANDLE: u32 = 6;
const WIN32_ERROR_READ_FAULT: u32 = 30;
const WIN32_ERROR_HANDLE_EOF: u32 = 38;
const WIN32_ERROR_INVALID_PARAMETER: u32 = 87;
const WIN32_ERROR_NEGATIVE_SEEK: u32 = 131;
const WIN32_STATUS_END_OF_FILE: usize = 0xC000_0011;
const WIN32_STATUS_UNSUCCESSFUL: usize = 0xC000_0001;
const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;
const INVALID_SET_FILE_POINTER: u32 = 0xFFFF_FFFF;
const VIRTUAL_FILETIME_LOW: u32 = 0x22A6_0000;
const VIRTUAL_FILETIME_HIGH: u32 = 0x01DC_7B0C;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Win32FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Win32FileAttributeData {
    dw_file_attributes: u32,
    ft_creation_time: Win32FileTime,
    ft_last_access_time: Win32FileTime,
    ft_last_write_time: Win32FileTime,
    n_file_size_high: u32,
    n_file_size_low: u32,
}

#[repr(C)]
struct Win32Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: *mut c_void,
}

impl Win32Overlapped {
    #[inline]
    fn byte_offset(&self) -> u64 {
        (self.offset as u64) | ((self.offset_high as u64) << 32)
    }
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

struct HandleSlot {
    active: bool,
    generation: u16,
    cursor: AtomicU64,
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

#[derive(Clone, Copy)]
struct RegisteredReader {
    ctx: usize,
    read_at: VucasReadAtFn,
    probe_size: Option<VucasProbeSizeFn>,
}

/// Lock-free 512-sample microsecond latency ring for direct CAS vs HTTP fallback telemetry.
struct LatencyRing {
    samples: [AtomicU64; 512],
    cursor: AtomicUsize,
}

impl LatencyRing {
    fn new() -> Self {
        Self {
            samples: std::array::from_fn(|_| AtomicU64::new(0)),
            cursor: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn record(&self, us: u64) {
        let idx = self.cursor.fetch_add(1, Ordering::Relaxed) & 511;
        self.samples[idx].store(us, Ordering::Relaxed);
    }

    fn reset(&self) {
        self.cursor.store(0, Ordering::Release);
        for s in &self.samples {
            s.store(0, Ordering::Relaxed);
        }
    }

    fn percentiles(&self) -> (u64, u64) {
        let count = self.cursor.load(Ordering::Acquire).min(512);
        if count == 0 {
            return (0, 0);
        }
        let mut buf = [0u64; 512];
        for (i, dst) in buf[..count].iter_mut().enumerate() {
            *dst = self.samples[i].load(Ordering::Relaxed);
        }
        buf[..count].sort_unstable();
        let p50 = buf[count / 2];
        let p95 = buf[((count * 95) / 100).min(count - 1)];
        (p50, p95)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalCasStats {
    pub cas_direct_hits: u64,
    pub cas_direct_bytes: u64,
    pub http_fallback_reads: u64,
    pub http_fallback_bytes: u64,
    pub cas_p50_us: u64,
    pub cas_p95_us: u64,
    pub http_p50_us: u64,
    pub http_p95_us: u64,
    pub cas_reloads: u64,
    pub cas_resident_blocks: u64,
}

/// Persistent handle table & reader bridge owned by `asa-client-loader` across payload reloads.
pub struct PersistentVucasBridge {
    target_filename: RwLock<String>,
    cached_size: AtomicU64,
    handles: RwLock<Vec<HandleSlot>>,
    reader: RwLock<Option<RegisteredReader>>,
    local_cas: RwLock<Option<Arc<LocalCasReader>>>,
    overlay_range: RwLock<Option<(u64, u64)>>,
    swapping: (Mutex<bool>, Condvar),
    cas_direct_hits: AtomicU64,
    cas_direct_bytes: AtomicU64,
    http_fallback_reads: AtomicU64,
    http_fallback_bytes: AtomicU64,
    cas_latency: LatencyRing,
    http_latency: LatencyRing,
}

impl Default for PersistentVucasBridge {
    fn default() -> Self {
        Self::new(DEFAULT_VIRTUAL_UCAS_FILE.to_string(), 0)
    }
}

impl PersistentVucasBridge {
    pub fn new(target_filename: String, explicit_size: u64) -> Self {
        Self {
            target_filename: RwLock::new(target_filename),
            cached_size: AtomicU64::new(explicit_size),
            handles: RwLock::new(vec![HandleSlot::inactive()]),
            reader: RwLock::new(None),
            local_cas: RwLock::new(None),
            overlay_range: RwLock::new(None),
            swapping: (Mutex::new(false), Condvar::new()),
            cas_direct_hits: AtomicU64::new(0),
            cas_direct_bytes: AtomicU64::new(0),
            http_fallback_reads: AtomicU64::new(0),
            http_fallback_bytes: AtomicU64::new(0),
            cas_latency: LatencyRing::new(),
            http_latency: LatencyRing::new(),
        }
    }

    pub fn configure(&self, target_filename: String, explicit_size: u64) {
        if let Ok(mut g) = self.target_filename.write() {
            *g = target_filename;
        }
        if explicit_size > 0 {
            self.cached_size.store(explicit_size, Ordering::Release);
        }
    }

    /// Attach an in-process read-only local CAS fast-path (`MapViewOfFile`) for zero-IPC streaming reads.
    /// Must be called strictly outside `DllMain` loader lock.
    pub fn configure_local_cas(
        &self,
        cache_dir: &Path,
        utoc_path: &Path,
        container_name: Option<&str>,
    ) -> Result<(), String> {
        let explicit_size = self.cached_size.load(Ordering::Acquire);
        let reader = LocalCasReader::open(cache_dir, utoc_path, container_name, explicit_size)?;
        let sz = reader.virtual_ucas_size();
        if explicit_size == 0 && sz > 0 {
            self.cached_size.store(sz, Ordering::Release);
        }
        if let Ok(mut g) = self.local_cas.write() {
            *g = Some(Arc::new(reader));
        }
        Ok(())
    }

    pub fn clear_local_cas(&self) {
        if let Ok(mut g) = self.local_cas.write() {
            *g = None;
        }
        if let Ok(mut g) = self.overlay_range.write() {
            *g = None;
        }
    }

    pub fn set_overlay_range(&self, start: u64, len: u64) {
        if let Ok(mut g) = self.overlay_range.write() {
            *g = if len > 0 {
                Some((start, start.saturating_add(len)))
            } else {
                None
            };
        }
    }

    /// Initialize local CAS fast-path + optional overlay bypass from env vars (strictly outside `DllMain`).
    pub fn init_local_cas_from_env(&self) -> bool {
        let cache_dir = std::env::var("ASA_VIRTUAL_UCAS_CACHE_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let utoc_path = std::env::var("ASA_VIRTUAL_UCAS_UTOC_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if let (Some(ov_path), Some(ov_off)) = (
            std::env::var("ASA_VIRTUAL_UCAS_OVERLAY_PATH")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            std::env::var("ASA_VIRTUAL_UCAS_OVERLAY_OFFSET")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok()),
        ) {
            if let Ok(meta) = std::fs::metadata(&ov_path) {
                self.set_overlay_range(ov_off, meta.len());
            } else {
                // Conservative bypass from `ov_off` onward if metadata unreadable.
                self.set_overlay_range(ov_off, u64::MAX.saturating_sub(ov_off));
            }
        }

        let (Some(cdir), Some(upath)) = (cache_dir, utoc_path) else {
            return false;
        };
        let target_stem = self
            .target_filename
            .read()
            .ok()
            .and_then(|f| f.strip_suffix(".ucas").or_else(|| f.strip_suffix(".UCAS")).map(str::to_string));
        match self.configure_local_cas(Path::new(&cdir), Path::new(&upath), target_stem.as_deref()) {
            Ok(()) => true,
            Err(e) => {
                crate::log(&format!("local CAS fast-path init skipped: {e}"));
                false
            }
        }
    }

    pub fn cas_stats(&self) -> LocalCasStats {
        let (cas_p50_us, cas_p95_us) = self.cas_latency.percentiles();
        let (http_p50_us, http_p95_us) = self.http_latency.percentiles();
        let (cas_reloads, cas_resident_blocks) = self
            .local_cas
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|c| (c.reload_count(), c.resident_blocks() as u64)))
            .unwrap_or((0, 0));
        LocalCasStats {
            cas_direct_hits: self.cas_direct_hits.load(Ordering::Acquire),
            cas_direct_bytes: self.cas_direct_bytes.load(Ordering::Acquire),
            http_fallback_reads: self.http_fallback_reads.load(Ordering::Acquire),
            http_fallback_bytes: self.http_fallback_bytes.load(Ordering::Acquire),
            cas_p50_us,
            cas_p95_us,
            http_p50_us,
            http_p95_us,
            cas_reloads,
            cas_resident_blocks,
        }
    }

    pub fn reset_cas_stats(&self) {
        self.cas_direct_hits.store(0, Ordering::Release);
        self.cas_direct_bytes.store(0, Ordering::Release);
        self.http_fallback_reads.store(0, Ordering::Release);
        self.http_fallback_bytes.store(0, Ordering::Release);
        self.cas_latency.reset();
        self.http_latency.reset();
    }

    #[inline]
    fn overlaps_overlay(&self, offset: u64, len: u64) -> bool {
        let Ok(g) = self.overlay_range.read() else {
            return false;
        };
        let Some((ov_start, ov_end)) = *g else {
            return false;
        };
        let req_end = offset.saturating_add(len);
        offset < ov_end && req_end > ov_start
    }

    pub fn matches_path(&self, path: &str) -> bool {
        let target = self
            .target_filename
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_VIRTUAL_UCAS_FILE.to_string());
        matches_virtual_filename(path, &target)
    }

    /// Enter swap barrier: pause incoming reads and drain ALL in-flight reads before unloading v1!
    pub fn begin_swap(&self) {
        if let Ok(mut s) = self.swapping.0.lock() {
            *s = true;
        }
        if let Ok(mut r) = self.reader.write() {
            *r = None;
        }
    }

    /// Exit swap barrier: wake any `ReadFile` threads paused during the ~5 ms hot-swap!
    pub fn end_swap(&self) {
        if let Ok(mut s) = self.swapping.0.lock() {
            *s = false;
            self.swapping.1.notify_all();
        }
    }

    pub fn set_reader(
        &self,
        ctx: *mut c_void,
        read_at: Option<VucasReadAtFn>,
        probe_size: Option<VucasProbeSizeFn>,
    ) {
        if let Ok(mut r) = self.reader.write() {
            *r = read_at.map(|f| RegisteredReader {
                ctx: ctx as usize,
                read_at: f,
                probe_size,
            });
        }
    }

    fn wait_while_swapping(&self) {
        if let Ok(mut guard) = self.swapping.0.lock() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while *guard {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let Ok((g, _)) = self
                    .swapping
                    .1
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                else {
                    break;
                };
                guard = g;
            }
        }
    }

    pub fn open(&self, path: &str, desired_access: u32, flags_and_attrs: u32) -> Result<Option<usize>, u32> {
        if !self.matches_path(path) {
            return Ok(None);
        }
        if (desired_access & WIN32_GENERIC_WRITE) != 0 {
            return Err(WIN32_ERROR_ACCESS_DENIED);
        }
        let is_overlapped = (flags_and_attrs & 0x4000_0000) != 0;
        let mut table = self.handles.write().map_err(|_| WIN32_ERROR_ACCESS_DENIED)?;
        for (idx, slot) in table.iter_mut().enumerate().skip(1) {
            if !slot.active {
                slot.active = true;
                slot.cursor.store(0, Ordering::Release);
                slot.overlapped = is_overlapped;
                return Ok(Some(encode_virtual_handle(idx, slot.generation)));
            }
        }
        let idx = table.len();
        if idx >= 0xFFFF {
            return Err(WIN32_ERROR_ACCESS_DENIED);
        }
        table.push(HandleSlot {
            active: true,
            generation: 1,
            cursor: AtomicU64::new(0),
            overlapped: is_overlapped,
        });
        Ok(Some(encode_virtual_handle(idx, 1)))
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

    pub fn open_handle_count(&self) -> usize {
        self.handles
            .read()
            .map(|t| t.iter().skip(1).filter(|s| s.active).count())
            .unwrap_or(0)
    }

    pub fn is_valid_open_handle(&self, handle: usize) -> bool {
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

    pub fn file_size(&self) -> Result<u64, u32> {
        let existing = self.cached_size.load(Ordering::Acquire);
        if existing > 0 {
            return Ok(existing);
        }
        if let Ok(g) = self.local_cas.read() {
            if let Some(ref cas) = *g {
                let sz = cas.virtual_ucas_size();
                if sz > 0 {
                    self.cached_size.store(sz, Ordering::Release);
                    return Ok(sz);
                }
            }
        }
        self.wait_while_swapping();
        let guard = self.reader.read().map_err(|_| WIN32_ERROR_READ_FAULT)?;
        let Some(rdr) = *guard else {
            return Err(WIN32_ERROR_READ_FAULT);
        };
        let Some(probe) = rdr.probe_size else {
            return Err(WIN32_ERROR_READ_FAULT);
        };
        let mut sz = 0u64;
        let rc = unsafe { probe(rdr.ctx as *mut c_void, &mut sz) };
        if rc == 0 && sz > 0 {
            self.cached_size.store(sz, Ordering::Release);
            Ok(sz)
        } else {
            Err(WIN32_ERROR_READ_FAULT)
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
                self.file_size()? as i64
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

    pub fn read_at(&self, handle: usize, offset: u64, dst: &mut [u8]) -> Result<Option<usize>, u32> {
        if !self.is_valid_open_handle(handle) {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        }
        if dst.is_empty() {
            return Ok(Some(0));
        }

        // Fast-path: zero-IPC in-process read-only `MapViewOfFile` local CAS read (bypasses localhost HTTP
        // AND stays uninterrupted even while payload v1 -> v2 is hot-swapping!).
        if !self.overlaps_overlay(offset, dst.len() as u64) {
            let cas_opt = self.local_cas.read().ok().and_then(|g| g.clone());
            if let Some(cas) = cas_opt {
                let t0 = Instant::now();
                match cas.try_read_range(offset, dst) {
                    LocalCasOutcome::Hit(n) => {
                        let us = t0.elapsed().as_micros() as u64;
                        self.cas_direct_hits.fetch_add(1, Ordering::Relaxed);
                        self.cas_direct_bytes.fetch_add(n as u64, Ordering::Relaxed);
                        self.cas_latency.record(us);
                        return Ok(Some(n));
                    }
                    LocalCasOutcome::Eof => return Ok(None),
                    LocalCasOutcome::Miss => {}
                }
            }
        }

        // Fallback: localhost HTTP/1.1 Range proxy (`127.0.0.1:8088`) for cold cache misses / overlays.
        let t0 = Instant::now();
        self.wait_while_swapping();
        let guard = self.reader.read().map_err(|_| WIN32_ERROR_READ_FAULT)?;
        let Some(rdr) = *guard else {
            return Err(WIN32_ERROR_READ_FAULT);
        };
        let mut bytes_read = 0usize;
        let rc = unsafe {
            (rdr.read_at)(
                rdr.ctx as *mut c_void,
                offset,
                dst.as_mut_ptr(),
                dst.len(),
                &mut bytes_read,
            )
        };
        if rc == 0 {
            let us = t0.elapsed().as_micros() as u64;
            self.http_fallback_reads.fetch_add(1, Ordering::Relaxed);
            self.http_fallback_bytes
                .fetch_add(bytes_read as u64, Ordering::Relaxed);
            self.http_latency.record(us);
            Ok(Some(bytes_read))
        } else if rc == 1 {
            Ok(None) // EOF
        } else {
            Err((-rc) as u32)
        }
    }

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
        match self.read_at(handle, offset, dst)? {
            Some(n) => {
                if let Ok(table) = self.handles.read() {
                    if let Some(slot) = table.get(slot_idx) {
                        if slot.active && slot.generation == generation {
                            slot.cursor
                                .store(offset.saturating_add(n as u64), Ordering::Release);
                        }
                    }
                }
                Ok(n)
            }
            None => Ok(0),
        }
    }
}

static GLOBAL_BRIDGE: std::sync::OnceLock<PersistentVucasBridge> = std::sync::OnceLock::new();
static IAT_INSTALLED: AtomicBool = AtomicBool::new(false);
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

pub fn bridge() -> &'static PersistentVucasBridge {
    GLOBAL_BRIDGE.get_or_init(PersistentVucasBridge::default)
}

pub fn hooked_slots() -> usize {
    HOOKED_SLOTS.load(Ordering::Acquire)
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
    if unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old_prot,
        )
    } == 0
    {
        return false;
    }
    let prev = unsafe { std::ptr::read_volatile(slot) };
    orig_out.store(prev, Ordering::Release);
    unsafe { std::ptr::write_volatile(slot, detour) };
    let mut _ign = 0u32;
    unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            old_prot,
            &mut _ign,
        )
    };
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
    if !lp_file_name.is_null() {
        let path = read_wide_z(lp_file_name);
        match bridge().open(&path, dw_desired_access, dw_flags_and_attributes) {
            Ok(Some(h)) => return h as *mut c_void,
            Err(e) => {
                unsafe { SetLastError(e) };
                return INVALID_HANDLE_VALUE;
            }
            Ok(None) => {}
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
    n_bytes: u32,
    lp_bytes_read: *mut u32,
    lp_overlapped: *mut Win32Overlapped,
) -> i32 {
    if is_virtual_handle(h_file) {
        if n_bytes > 0 && lp_buffer.is_null() {
            unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
            return 0;
        }
        let dst = if n_bytes == 0 {
            &mut [][..]
        } else {
            unsafe { std::slice::from_raw_parts_mut(lp_buffer.cast::<u8>(), n_bytes as usize) }
        };
        if !lp_overlapped.is_null() {
            let ov = unsafe { &mut *lp_overlapped };
            let offset = ov.byte_offset();
            return match bridge().read_at(h_file as usize, offset, dst) {
                Ok(Some(n)) => {
                    ov.internal = 0;
                    ov.internal_high = n;
                    if !lp_bytes_read.is_null() {
                        unsafe { *lp_bytes_read = n as u32 };
                    }
                    if !ov.h_event.is_null() {
                        unsafe { SetEvent(ov.h_event) };
                    }
                    1
                }
                Ok(None) => {
                    ov.internal = WIN32_STATUS_END_OF_FILE;
                    ov.internal_high = 0;
                    if !lp_bytes_read.is_null() {
                        unsafe { *lp_bytes_read = 0 };
                    }
                    if !ov.h_event.is_null() {
                        unsafe { SetEvent(ov.h_event) };
                    }
                    unsafe { SetLastError(WIN32_ERROR_HANDLE_EOF) };
                    0
                }
                Err(err) => {
                    ov.internal = WIN32_STATUS_UNSUCCESSFUL;
                    ov.internal_high = 0;
                    if !lp_bytes_read.is_null() {
                        unsafe { *lp_bytes_read = 0 };
                    }
                    unsafe { SetLastError(err) };
                    0
                }
            };
        }
        return match bridge().read_sync(h_file as usize, dst) {
            Ok(n) => {
                if !lp_bytes_read.is_null() {
                    unsafe { *lp_bytes_read = n as u32 };
                }
                1
            }
            Err(err) => {
                if !lp_bytes_read.is_null() {
                    unsafe { *lp_bytes_read = 0 };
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
    unsafe { orig(h_file, lp_buffer, n_bytes, lp_bytes_read, lp_overlapped) }
}

unsafe extern "system" fn hook_get_overlapped_result(
    h_file: *mut c_void,
    lp_overlapped: *mut Win32Overlapped,
    lp_bytes: *mut u32,
    b_wait: i32,
) -> i32 {
    if is_virtual_handle(h_file) {
        if lp_overlapped.is_null() || lp_bytes.is_null() {
            unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
            return 0;
        }
        let ov = unsafe { &*lp_overlapped };
        unsafe { *lp_bytes = ov.internal_high as u32 };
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
    unsafe { orig(h_file, lp_overlapped, lp_bytes, b_wait) }
}

unsafe extern "system" fn hook_get_file_size_ex(h_file: *mut c_void, lp_size: *mut i64) -> i32 {
    if is_virtual_handle(h_file) {
        if lp_size.is_null() {
            unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
            return 0;
        }
        if !bridge().is_valid_open_handle(h_file as usize) {
            unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
            return 0;
        }
        return match bridge().file_size() {
            Ok(sz) => {
                unsafe { *lp_size = sz as i64 };
                1
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                0
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32 =
        unsafe { std::mem::transmute(ORIG_GET_FILE_SIZE_EX.load(Ordering::Acquire)) };
    unsafe { orig(h_file, lp_size) }
}

unsafe extern "system" fn hook_get_file_size(h_file: *mut c_void, lp_high: *mut u32) -> u32 {
    if is_virtual_handle(h_file) {
        if !bridge().is_valid_open_handle(h_file as usize) {
            unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
            return u32::MAX;
        }
        return match bridge().file_size() {
            Ok(sz) => {
                if !lp_high.is_null() {
                    unsafe { *lp_high = (sz >> 32) as u32 };
                }
                unsafe { SetLastError(0) };
                (sz & 0xFFFF_FFFF) as u32
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                u32::MAX
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, *mut u32) -> u32 =
        unsafe { std::mem::transmute(ORIG_GET_FILE_SIZE.load(Ordering::Acquire)) };
    unsafe { orig(h_file, lp_high) }
}

unsafe extern "system" fn hook_get_file_attributes_ex_w(
    lp_file_name: *const u16,
    level: u32,
    lp_info: *mut c_void,
) -> i32 {
    if level == 0 && !lp_file_name.is_null() && !lp_info.is_null() {
        let path = read_wide_z(lp_file_name);
        if bridge().matches_path(&path) {
            return match bridge().file_size() {
                Ok(sz) => {
                    let ft = Win32FileTime {
                        dw_low_date_time: VIRTUAL_FILETIME_LOW,
                        dw_high_date_time: VIRTUAL_FILETIME_HIGH,
                    };
                    unsafe {
                        *(lp_info as *mut Win32FileAttributeData) = Win32FileAttributeData {
                            dw_file_attributes: WIN32_FILE_ATTRIBUTE_NORMAL,
                            ft_creation_time: ft,
                            ft_last_access_time: ft,
                            ft_last_write_time: ft,
                            n_file_size_high: (sz >> 32) as u32,
                            n_file_size_low: (sz & 0xFFFF_FFFF) as u32,
                        };
                    }
                    1
                }
                Err(e) => {
                    unsafe { SetLastError(e) };
                    0
                }
            };
        }
    }
    let orig: unsafe extern "system" fn(*const u16, u32, *mut c_void) -> i32 =
        unsafe { std::mem::transmute(ORIG_GET_FILE_ATTRIBUTES_EX_W.load(Ordering::Acquire)) };
    unsafe { orig(lp_file_name, level, lp_info) }
}

unsafe extern "system" fn hook_get_file_attributes_w(lp_file_name: *const u16) -> u32 {
    if !lp_file_name.is_null() {
        let path = read_wide_z(lp_file_name);
        if bridge().matches_path(&path) {
            return WIN32_FILE_ATTRIBUTE_NORMAL;
        }
    }
    let orig_addr = ORIG_GET_FILE_ATTRIBUTES_W.load(Ordering::Acquire);
    if orig_addr == 0 {
        return WIN32_INVALID_FILE_ATTRIBUTES;
    }
    let orig: unsafe extern "system" fn(*const u16) -> u32 = unsafe { std::mem::transmute(orig_addr) };
    unsafe { orig(lp_file_name) }
}

unsafe extern "system" fn hook_set_file_pointer_ex(
    h_file: *mut c_void,
    dist: i64,
    lp_new: *mut i64,
    method: u32,
) -> i32 {
    if is_virtual_handle(h_file) {
        return match bridge().seek(h_file as usize, dist, method) {
            Ok(pos) => {
                if !lp_new.is_null() {
                    unsafe { *lp_new = pos as i64 };
                }
                1
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                0
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, i64, *mut i64, u32) -> i32 =
        unsafe { std::mem::transmute(ORIG_SET_FILE_POINTER_EX.load(Ordering::Acquire)) };
    unsafe { orig(h_file, dist, lp_new, method) }
}

unsafe extern "system" fn hook_set_file_pointer(
    h_file: *mut c_void,
    dist_lo: i32,
    lp_dist_hi: *mut i32,
    method: u32,
) -> u32 {
    if is_virtual_handle(h_file) {
        let dist = if !lp_dist_hi.is_null() {
            let hi = unsafe { *lp_dist_hi } as i64;
            (hi << 32) | ((dist_lo as u32) as i64)
        } else {
            dist_lo as i64
        };
        return match bridge().seek(h_file as usize, dist, method) {
            Ok(pos) => {
                if !lp_dist_hi.is_null() {
                    unsafe { *lp_dist_hi = (pos >> 32) as i32 };
                }
                unsafe { SetLastError(0) };
                (pos & 0xFFFF_FFFF) as u32
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                INVALID_SET_FILE_POINTER
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, i32, *mut i32, u32) -> u32 =
        unsafe { std::mem::transmute(ORIG_SET_FILE_POINTER.load(Ordering::Acquire)) };
    unsafe { orig(h_file, dist_lo, lp_dist_hi, method) }
}

unsafe extern "system" fn hook_close_handle(h_object: *mut c_void) -> i32 {
    if is_virtual_handle(h_object) {
        if bridge().close(h_object as usize) {
            return 1;
        }
        unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
        return 0;
    }
    let orig: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(ORIG_CLOSE_HANDLE.load(Ordering::Acquire)) };
    unsafe { orig(h_object) }
}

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
        return 0;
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
                continue;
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

/// Loader-lock safe: installs the permanent `KERNEL32.dll` IAT hooks in `ArkAscended.exe`
/// when `ASA_VIRTUAL_UCAS_URL` is configured. Open handles then survive every payload hot-reload!
pub fn ensure_iat_installed_in_dllmain() {
    if std::env::var("ASA_VIRTUAL_UCAS_URL")
        .ok()
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return;
    }
    if IAT_INSTALLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let target_file = std::env::var("ASA_VIRTUAL_UCAS_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_VIRTUAL_UCAS_FILE.to_string());
    let explicit_size = std::env::var("ASA_VIRTUAL_UCAS_SIZE")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    bridge().configure(target_file, explicit_size);
    let exe_base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let count = unsafe { patch_exe_kernel32_iat(exe_base) };
    HOOKED_SLOTS.store(count, Ordering::Release);
}
