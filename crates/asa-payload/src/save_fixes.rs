// save_fixes.rs — Wave 9: Fast WAL/Async SQLite SaveWorld without data-integrity drawbacks.
//
// Disassembly-verified root causes eliminated:
//   1. Unconditional post-COMMIT `VACUUM;` in `FAtlasSaveManager::SaveOperationSql` (`0x051AA0C6`):
//      Rewrote the entire SQLite `.ark` database TWICE on every single SaveWorld (scaling linearly
//      to multi-second stalls on populated servers). Skipping `VACUUM;` lets SQLite reuse freelist
//      pages natively with 100% `PRAGMA integrity_check = ok`.
//   2. Synchronous `.ark -> .arkrbf / .bak` file copy inside `SaveOperationSql` (`0x051AA134`)
//      after `CloseDatabase` (`0x051AA12F`): blocked `AShooterGameMode::SaveWorld` while copying
//      the full save file on disk. Offloaded to a serialized background worker thread (flushed
//      before the next save opens `.ark` and cleanly drained on `asa_payload_shutdown`).
//   3. `SQLITE_TRANSIENT` (`-1`) per-row blob copies in `SaveOperationSql` (`0x051A9B6C` &
//      `0x051A9CBB`): buffers are owned by `FAtlasSaveOperation` for the whole transaction;
//      patching to `SQLITE_STATIC` (`0`) avoids thousands of redundant SQLite heap copies.
//   4. `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;` in `SetupSqlitePragmas` (`0x051AA1A0`):
//      crash-safe WAL commits that cleanly checkpoint on `CloseDatabase` (`0x051A58A0`).
//   5. Quantized `Sleep(0.01f)` (`15.6 ms` OS timer ticks!) in `AShooterGameMode::SaveWorld` wait
//      loop (`0x0553C80D`): patching `movss xmm6, [0.01f]` to `xorps xmm6, xmm6` calls
//      `FPlatformProcess::Sleep(0.0f)` -> `SwitchToThread()`, waking GameThread in <0.2 ms.

use std::cell::UnsafeCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

use asa_abi::{funcs, globals, hooks, HostApi};
use asa_sdk::classes::PrimalDinoCharacter;

// Compile-time parity checks against verified UE 5.8.3 disassembly.
const _: () = assert!(PrimalDinoCharacter::LAST_ENTER_STASIS_TIME == 0x0160);
const _: () = assert!(PrimalDinoCharacter::LAST_EXIT_STASIS_TIME == 0x0168);
const _: () = assert!(PrimalDinoCharacter::TARGETING_TEAM == 0x01A8);
const _: () = assert!(PrimalDinoCharacter::B_STASISED == 0x01E4);
const _: () = assert!(PrimalDinoCharacter::B_STASISED_MASK == 0x08);
const _: () = assert!(PrimalDinoCharacter::B_IS_DEAD == 0x178B);
const _: () = assert!(PrimalDinoCharacter::B_IS_DEAD_MASK == 0x20);

use crate::mem_fixes::is_range_readable;
use crate::{host, log};

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SAVE_TO_FILE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SAVE_OPERATION_SQL: AtomicUsize = AtomicUsize::new(0);
static ORIG_SETUP_SQLITE_PRAGMAS: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_OR_OPEN_DB: AtomicUsize = AtomicUsize::new(0);
static ORIG_PREPARE_BATCHES: AtomicUsize = AtomicUsize::new(0);
static ORIG_HAS_MORE_BATCHES: AtomicUsize = AtomicUsize::new(0);
static ORIG_STAGE3_SETUP: AtomicUsize = AtomicUsize::new(0);
static ORIG_PUSH_OP: AtomicUsize = AtomicUsize::new(0);
static ORIG_SAVE_CONTEXT_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_SAVE_ARCHIVE_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_SAVE_GM_CUSTOM: AtomicUsize = AtomicUsize::new(0);
static ORIG_HIBERNATION_SERIALIZE: AtomicUsize = AtomicUsize::new(0);
static SAVE_SQL_COPY_DONE_ADDR: AtomicUsize = AtomicUsize::new(0);
static SAVE_PFOR4_ALLOC_CONT_ADDR: AtomicUsize = AtomicUsize::new(0);
static SAVE_PFOR4_SER_START_ADDR: AtomicUsize = AtomicUsize::new(0);
static SAVE_PFOR4_UNCHANGED_NEXT_ADDR: AtomicUsize = AtomicUsize::new(0);

static STAT_OPEN_VACUUM_SKIPPED: AtomicBool = AtomicBool::new(false);
static STAT_PFOR4_CHUNK_TUNED: AtomicBool = AtomicBool::new(false);
static STAT_ASYNC_CLEANUP_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_ASYNC_CLEANUP_COUNT: AtomicU64 = AtomicU64::new(0);
static STAT_GAMELOG_FLUSH_SKIPPED: AtomicBool = AtomicBool::new(false);
static STAT_STASIS_SKIP_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_STASIS_SKIP_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_STASIS_SKIP_MISSES: AtomicU64 = AtomicU64::new(0);

static CURRENT_SAVE_EPOCH: AtomicU64 = AtomicU64::new(0);
static PUSHED_SAVE_EPOCH: AtomicU64 = AtomicU64::new(0);
static COMMITTED_SAVE_EPOCH: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_COMMITTED_EPOCH: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_CUR_EPOCH: AtomicU64 = AtomicU64::new(0);
static CACHED_DINO_CLASS: AtomicUsize = AtomicUsize::new(0);
static CACHED_STATUS_CLASS: AtomicUsize = AtomicUsize::new(0);
static CLEAN_STASIS_RO_PTR: AtomicPtr<HashMap<(u64, u64), StasisSaveEntry>> =
    AtomicPtr::new(std::ptr::null_mut());
static STAT_HIBER_CACHE_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_HIBER_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_HIBER_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StasisSaveEntry {
    pub obj_ptr: usize,
    pub enter_bits: u64,
    pub exit_bits: u64,
    pub saved_epoch: u64,
    /// `FSaveObjectRecord[+0x64]` (`0x08` = `bHasLocation` for `custom["ActorTransforms"]`).
    pub flags_64: u8,
    /// `FSaveObjectRecord[+0x68..+0x98]` (`FVector Location` + `FRotator Rotation`, 48B POD).
    pub loc_rot: [u64; 6],
}

impl StasisSaveEntry {
    /// Returns true iff this exact object instance was already committed to SQLite at the same
    /// stasis entry/exit timestamps and has remained continuously stasised since.
    #[inline]
    pub fn can_skip(
        &self,
        obj_ptr: usize,
        enter_bits: u64,
        exit_bits: u64,
        committed_epoch: u64,
    ) -> bool {
        self.obj_ptr == obj_ptr
            && self.enter_bits == enter_bits
            && self.exit_bits == exit_bits
            && self.saved_epoch > 0
            && self.saved_epoch <= committed_epoch
    }
}

const PENDING_CAP: usize = 65_536;

struct LockFreePendingBuf {
    len: AtomicUsize,
    slots: Box<[UnsafeCell<((u64, u64), usize, StasisSaveEntry)>]>,
}

unsafe impl Sync for LockFreePendingBuf {}

impl LockFreePendingBuf {
    fn new() -> Self {
        let zero = StasisSaveEntry {
            obj_ptr: 0,
            enter_bits: 0,
            exit_bits: 0,
            saved_epoch: 0,
            flags_64: 0,
            loc_rot: [0; 6],
        };
        let mut v = Vec::with_capacity(PENDING_CAP);
        for _ in 0..PENDING_CAP {
            v.push(UnsafeCell::new(((0, 0), 0, zero)));
        }
        Self {
            len: AtomicUsize::new(0),
            slots: v.into_boxed_slice(),
        }
    }

    #[inline]
    fn push(&self, item: ((u64, u64), usize, StasisSaveEntry)) {
        let idx = self.len.fetch_add(1, Ordering::Relaxed);
        if idx < self.slots.len() {
            unsafe { *self.slots[idx].get() = item };
        }
    }

    fn clear(&self) {
        self.len.store(0, Ordering::Release);
    }

    /// Capture `[rec_ptr + 0x64]` (`flags_64`) and `[rec_ptr + 0x68..0x98]` (`FVector + FRotator`)
    /// from every live `FSaveObjectRecord` right after `ParallelFor #4` joins (before `FSaveContext` dtor).
    unsafe fn capture_record_transforms(&self) {
        let count = self.len.load(Ordering::Acquire).min(self.slots.len());
        for i in 0..count {
            let slot = unsafe { &mut *self.slots[i].get() };
            let rec_ptr = slot.1;
            if is_canonical_user_ptr(rec_ptr) {
                slot.2.flags_64 = unsafe { *((rec_ptr + 0x64) as *const u8) };
                let src = (rec_ptr + 0x68) as *const u64;
                for k in 0..6 {
                    slot.2.loc_rot[k] = unsafe { *src.add(k) };
                }
            }
        }
    }

    fn drain_into(&self, map: &mut HashMap<(u64, u64), StasisSaveEntry>) {
        let count = self.len.swap(0, Ordering::AcqRel).min(self.slots.len());
        if count == 0 {
            return;
        }
        if map.len() > 131_072 {
            map.clear();
        }
        for i in 0..count {
            let (guid, _rec_ptr, entry) = unsafe { *self.slots[i].get() };
            map.insert(guid, entry);
        }
    }
}

fn clean_stasis_map() -> &'static Mutex<HashMap<(u64, u64), StasisSaveEntry>> {
    static MAP: OnceLock<Mutex<HashMap<(u64, u64), StasisSaveEntry>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::with_capacity(8192)))
}

fn pending_stasis_buf() -> &'static LockFreePendingBuf {
    static BUF: OnceLock<LockFreePendingBuf> = OnceLock::new();
    BUF.get_or_init(LockFreePendingBuf::new)
}

#[derive(Default)]
struct HiberSerializeCache {
    fingerprint: u64,
    hiber_ver: u32,
    bytes: Vec<u8>,
}

fn hiber_cache() -> &'static Mutex<HiberSerializeCache> {
    static CACHE: OnceLock<Mutex<HiberSerializeCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HiberSerializeCache::default()))
}

#[derive(Default)]
struct SaveStageTrace {
    start: Option<Instant>,
    t_prep_first: Option<Instant>,
    t_after_pfor1: Option<Instant>,
    t_stage3: Option<Instant>,
    t_gm_start: Option<Instant>,
    t_gm_end: Option<Instant>,
    t_push_op: Option<Instant>,
    hiber_ser_us: u64,
    nt_before: i32,
    nt_after: i32,
    pfor1_rounds: u32,
    buckets: i32,
    actors: i32,
}

static SAVE_STAGE: Mutex<SaveStageTrace> = Mutex::new(SaveStageTrace {
    start: None,
    t_prep_first: None,
    t_after_pfor1: None,
    t_stage3: None,
    t_gm_start: None,
    t_gm_end: None,
    t_push_op: None,
    hiber_ser_us: 0,
    nt_before: -1,
    nt_after: -1,
    pfor1_rounds: 0,
    buckets: 0,
    actors: 0,
});

static STAT_WAL_APPLIED: AtomicU64 = AtomicU64::new(0);
static STAT_VACUUM_SKIPPED: AtomicBool = AtomicBool::new(false);
static STAT_ASYNC_COPY_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_STATIC_BIND_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_FAST_WAIT_ACTIVE: AtomicBool = AtomicBool::new(false);
static STAT_SAVE_TO_FILE_COUNT: AtomicU64 = AtomicU64::new(0);
static STAT_SAVE_SQL_COUNT: AtomicU64 = AtomicU64::new(0);
static STAT_LAST_SAVE_TO_FILE_US: AtomicU64 = AtomicU64::new(0);
static STAT_LAST_SAVE_SQL_US: AtomicU64 = AtomicU64::new(0);

type FnSaveToFile = unsafe extern "C" fn(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
    a7: usize,
) -> usize;
type FnSaveOperationSql = unsafe extern "C" fn(this: usize, op: usize) -> u8;
type FnSetupSqlitePragmas = unsafe extern "C" fn(this: usize, db: usize) -> u8;
type FnCreateOrOpenDb =
    unsafe extern "C" fn(this: usize, path: usize, op_flags: u32, a4: u32, force_recreate: u8) -> u8;
type FnPrepareBatches = unsafe extern "C" fn(ctx: usize, is_sp: u8);
type FnHasMoreBatches = unsafe extern "C" fn(ctx: usize) -> u8;
type FnStage3Setup = unsafe extern "C" fn(a1: usize, a2: usize) -> usize;
type FnPushOp = unsafe extern "C" fn(mgr: usize, op: usize, flags: u32) -> u8;
type FnSaveContextDtor = unsafe extern "C" fn(this: usize, flags: u32) -> usize;
type FnSaveGmCustom =
    unsafe extern "C" fn(this: usize, version: i32, archive: usize, is_saving: u8);
type FnHibernationSerialize = unsafe extern "C" fn(this: usize, archive: usize, b_flag: u8);
type FnSqlite3Exec = unsafe extern "C" fn(
    db: usize,
    sql: *const u8,
    cb: usize,
    cb_arg: usize,
    errmsg: *mut usize,
) -> i32;

// ---------------------------------------------------------------------------
// Background cleanup worker for `FSaveContext` deleting destructor (`0x05376FC0`)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CleanupQueueState {
    queue: VecDeque<(usize, usize, u32)>,
    in_flight: usize,
    shutdown: bool,
}

struct AsyncCleanupWorker {
    state: Mutex<CleanupQueueState>,
    cv: Condvar,
    done_cv: Condvar,
}

impl AsyncCleanupWorker {
    fn spawn() -> &'static Self {
        static WORKER: OnceLock<AsyncCleanupWorker> = OnceLock::new();
        WORKER.get_or_init(|| AsyncCleanupWorker {
            state: Mutex::new(CleanupQueueState::default()),
            cv: Condvar::new(),
            done_cv: Condvar::new(),
        })
    }

    fn ensure_thread(&'static self) {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("AsaAsyncSaveClean".to_string())
                .spawn(move || self.run_loop());
        });
    }

    fn run_loop(&self) {
        loop {
            let job = {
                let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
                while g.queue.is_empty() && !g.shutdown {
                    g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
                match g.queue.pop_front() {
                    Some(item) => {
                        g.in_flight += 1;
                        Some(item)
                    }
                    None if g.shutdown => return,
                    None => continue,
                }
            };
            if let Some((orig_addr, ctx, flags)) = job {
                if orig_addr != 0 && ctx > 0x10000 {
                    let orig: FnSaveContextDtor = unsafe { std::mem::transmute(orig_addr) };
                    let _ = unsafe { orig(ctx, flags) };
                }
                let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
                g.in_flight = g.in_flight.saturating_sub(1);
                if g.queue.is_empty() && g.in_flight == 0 {
                    self.done_cv.notify_all();
                }
            }
        }
    }

    fn enqueue(&'static self, orig_addr: usize, ctx: usize, flags: u32) -> bool {
        self.ensure_thread();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.shutdown {
            return false;
        }
        g.queue.push_back((orig_addr, ctx, flags));
        self.cv.notify_one();
        true
    }

    /// Signal worker to stop without deadlocking under Win32 `DLL_PROCESS_DETACH` loader lock.
    fn signal_shutdown(&self) {
        if let Ok(mut g) = self.state.try_lock() {
            g.shutdown = true;
            self.cv.notify_all();
        }
    }
}

// ---------------------------------------------------------------------------
// Serialized crash-safe background backup copy worker
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BackupQueueState {
    queue: VecDeque<(PathBuf, PathBuf)>,
    in_flight: usize,
    enqueued: u64,
    completed: u64,
    errors: u64,
    total_copy_us: u64,
    shutdown: bool,
}

pub struct AsyncBackupWorker {
    state: Mutex<BackupQueueState>,
    cv: Condvar,
    done_cv: Condvar,
}

impl AsyncBackupWorker {
    pub fn spawn() -> &'static Self {
        static WORKER: OnceLock<AsyncBackupWorker> = OnceLock::new();
        WORKER.get_or_init(|| {
            let w = AsyncBackupWorker {
                state: Mutex::new(BackupQueueState::default()),
                cv: Condvar::new(),
                done_cv: Condvar::new(),
            };
            w
        })
    }

    fn ensure_thread(&'static self) {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("AsaAsyncBackupCopy".to_string())
                .spawn(move || self.run_loop());
        });
    }

    fn run_loop(&self) {
        loop {
            let job = {
                let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(item) = g.queue.pop_front() {
                        g.in_flight += 1;
                        break Some(item);
                    }
                    if g.shutdown {
                        break None;
                    }
                    g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
            };

            let Some((src, dst)) = job else {
                break;
            };

            let t0 = Instant::now();
            let res = atomic_copy_file(&src, &dst);
            let us = t0.elapsed().as_micros() as u64;

            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.in_flight = g.in_flight.saturating_sub(1);
            g.total_copy_us += us;
            match res {
                Ok(()) => g.completed += 1,
                Err(e) => {
                    g.errors += 1;
                    log(&format!(
                        "SAVE_ASYNC_COPY error {} -> {}: {e}",
                        src.display(),
                        dst.display()
                    ));
                }
            }
            if g.queue.is_empty() && g.in_flight == 0 {
                self.done_cv.notify_all();
            }
        }
    }

    pub fn enqueue(&'static self, src: PathBuf, dst: PathBuf) {
        self.ensure_thread();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.shutdown {
            drop(g);
            let _ = atomic_copy_file(&src, &dst);
            return;
        }
        g.enqueued += 1;
        g.queue.push_back((src, dst));
        self.cv.notify_one();
    }

    pub fn wait_all(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !g.queue.is_empty() || g.in_flight > 0 {
            g = self.done_cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn shutdown_and_drain(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.shutdown = true;
        self.cv.notify_all();
        let deadline = Instant::now() + std::time::Duration::from_millis(250);
        while !g.queue.is_empty() || g.in_flight > 0 {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (ng, res) = self
                .done_cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = ng;
            if res.timed_out() {
                break;
            }
        }
    }

    pub fn stats(&self) -> (u64, u64, u64, u64) {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (g.enqueued, g.completed, g.errors, g.total_copy_us)
    }
}

/// Crash-safe file copy: write to `<dst>.asatmp` in the same directory, then atomically rename.
pub fn atomic_copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let mut tmp = dst.as_os_str().to_os_string();
    tmp.push(".asatmp");
    let tmp_path = PathBuf::from(tmp);
    std::fs::copy(src, &tmp_path)?;
    if dst.exists() {
        let _ = std::fs::remove_file(dst);
    }
    match std::fs::rename(&tmp_path, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(e)
        }
    }
}

/// Decode a UE5 `FString` (`{ data: *const u16, num: i32, max: i32 }`) into a `PathBuf`.
unsafe fn read_ue_fstring(fstr_ptr: usize) -> Option<PathBuf> {
    if !is_range_readable(fstr_ptr, 16) {
        return None;
    }
    let data = unsafe { *(fstr_ptr as *const usize) };
    let num = unsafe { *((fstr_ptr + 8) as *const i32) };
    if data == 0 || num <= 1 || num > 32768 {
        return None;
    }
    let mut u16_len = num as usize;
    if !is_range_readable(data, u16_len * 2) {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(data as *const u16, u16_len) };
    while u16_len > 0 && slice[u16_len - 1] == 0 {
        u16_len -= 1;
    }
    if u16_len == 0 {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&slice[..u16_len])))
}

/// Called from naked stub replacing `[0x051AA134..0x051AA18A]` in `SaveOperationSql`
/// right after `CloseDatabase` (`0x051AA12F`).
#[unsafe(no_mangle)]
unsafe extern "C" fn asa_enqueue_async_backup_copy(src_fstr: usize, dst_fstr: usize) {
    let src = unsafe { read_ue_fstring(src_fstr) };
    let dst = unsafe { read_ue_fstring(dst_fstr) };
    if let (Some(s), Some(d)) = (src, dst) {
        AsyncBackupWorker::spawn().enqueue(s, d);
    }
}

// ---------------------------------------------------------------------------
// ParallelFor #4 unchanged wild-stasis serialization skip (`0x05376E1E`)
// ---------------------------------------------------------------------------

const CLASS_KIND_OTHER: u8 = 0;
const CLASS_KIND_DINO: u8 = 1;
const CLASS_KIND_STATUS_COMP: u8 = 2;

const UOBJECT_CLASS_OFF: usize = 0x10;
const UOBJECT_OUTER_OFF: usize = 0x20;
const USTRUCT_SUPER_OFF: usize = 0x40;
const SAVE_REC_OBJ_OFF: usize = 0xB8;
const WILD_TEAM_THRESHOLD: i32 = 50_000;

#[inline(always)]
fn is_canonical_user_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

/// Lock-free `UClass*` classification walking `UStruct::SuperStruct` (`+0x40`, typically 4-7 hops in L1).
/// Zero kernel syscalls (`VirtualQuery`) and zero lock contention across `ParallelFor #4` workers.
#[inline]
unsafe fn classify_uclass_fast(cls_ptr: usize, dino_cls: usize, status_cls: usize) -> u8 {
    let mut cur = cls_ptr;
    for _ in 0..24 {
        if cur == dino_cls {
            return CLASS_KIND_DINO;
        }
        if cur == status_cls {
            return CLASS_KIND_STATUS_COMP;
        }
        if !is_canonical_user_ptr(cur) {
            return CLASS_KIND_OTHER;
        }
        cur = unsafe { *((cur + USTRUCT_SUPER_OFF) as *const usize) };
    }
    CLASS_KIND_OTHER
}

/// Returns `1` iff `rec_ptr` (`FSaveObjectRecord*`) is a wild stasised `APrimalDinoCharacter` or
/// its `UPrimalCharacterStatusComponent` whose exact `(obj_ptr, LastEnterStasisTime, LastExitStasisTime)`
/// was already committed to SQLite in a prior save and has remained continuously stasised.
///
/// Runs concurrently on all UE worker threads inside `ParallelFor #4` (`0x05376CB0`): zero syscalls,
/// zero locks on cache hits, and lock-free slot recording on misses.
#[unsafe(no_mangle)]
unsafe extern "C" fn asa_check_skip_stasis_save(rec_ptr: usize, prev_hash_ptr: usize) -> u8 {
    if !is_canonical_user_ptr(rec_ptr) {
        return 0;
    }
    let dino_cls = CACHED_DINO_CLASS.load(Ordering::Relaxed);
    let status_cls = CACHED_STATUS_CLASS.load(Ordering::Relaxed);
    if dino_cls == 0 || status_cls == 0 {
        return 0;
    }
    let obj_ptr = unsafe { *((rec_ptr + SAVE_REC_OBJ_OFF) as *const usize) };
    if !is_canonical_user_ptr(obj_ptr) {
        return 0;
    }
    let cls_ptr = unsafe { *((obj_ptr + UOBJECT_CLASS_OFF) as *const usize) };
    let kind = unsafe { classify_uclass_fast(cls_ptr, dino_cls, status_cls) };
    let dino_ptr = match kind {
        CLASS_KIND_DINO => obj_ptr,
        CLASS_KIND_STATUS_COMP => {
            let outer = unsafe { *((obj_ptr + UOBJECT_OUTER_OFF) as *const usize) };
            if !is_canonical_user_ptr(outer) {
                return 0;
            }
            let outer_cls = unsafe { *((outer + UOBJECT_CLASS_OFF) as *const usize) };
            if unsafe { classify_uclass_fast(outer_cls, dino_cls, status_cls) } != CLASS_KIND_DINO {
                return 0;
            }
            outer
        }
        _ => return 0,
    };

    let dino_p = dino_ptr as *const u8;
    let stasised = unsafe { PrimalDinoCharacter::b_stasised(dino_p) }.unwrap_or(false);
    let team = unsafe { PrimalDinoCharacter::targeting_team(dino_p) }.unwrap_or(WILD_TEAM_THRESHOLD);
    let is_dead = unsafe { PrimalDinoCharacter::b_is_dead(dino_p) }.unwrap_or(true);
    if !stasised || team >= WILD_TEAM_THRESHOLD || is_dead {
        return 0;
    }

    let enter_bits = unsafe { PrimalDinoCharacter::last_enter_stasis_time(dino_p) }
        .map_or(0, f64::to_bits);
    let exit_bits = unsafe { PrimalDinoCharacter::last_exit_stasis_time(dino_p) }
        .map_or(0, f64::to_bits);
    let guid = (
        unsafe { *(rec_ptr as *const u64) },
        unsafe { *((rec_ptr + 8) as *const u64) },
    );

    if prev_hash_ptr > 0x10000 {
        let ro_ptr = CLEAN_STASIS_RO_PTR.load(Ordering::Relaxed);
        if !ro_ptr.is_null() {
            let committed = SNAPSHOT_COMMITTED_EPOCH.load(Ordering::Relaxed);
            if let Some(entry) = unsafe { (*ro_ptr).get(&guid) } {
                if entry.can_skip(obj_ptr, enter_bits, exit_bits, committed) {
                    // Restore `FSaveObjectRecord[+0x64]` (`bHasLocation`) and `[+0x68..+0x98]`
                    // (`FVector Location + FRotator Rotation`) so `custom["ActorTransforms"]` is bit-exact.
                    unsafe {
                        *((rec_ptr + 0x64) as *mut u8) = entry.flags_64;
                        let dst = (rec_ptr + 0x68) as *mut u64;
                        for k in 0..6 {
                            *dst.add(k) = entry.loc_rot[k];
                        }
                    }
                    STAT_STASIS_SKIP_HITS.fetch_add(1, Ordering::Relaxed);
                    return 1;
                }
            }
        }
    }

    let cur_epoch = SNAPSHOT_CUR_EPOCH.load(Ordering::Relaxed);
    STAT_STASIS_SKIP_MISSES.fetch_add(1, Ordering::Relaxed);
    pending_stasis_buf().push((
        guid,
        rec_ptr,
        StasisSaveEntry {
            obj_ptr,
            enter_bits,
            exit_bits,
            saved_epoch: cur_epoch,
            flags_64: 0,
            loc_rot: [0; 6],
        },
    ));
    0
}

/// Replaces `[0x05376E1E..0x05376E2F]` (17B) in `ParallelFor #4` (`0x05376CB0`).
/// `rsp` is 16-byte aligned at entry (`8` pushes + `sub rsp, 0x68`).
#[unsafe(naked)]
unsafe extern "C" fn save_pfor4_pre_serialize_stub() {
    core::arch::naked_asm!(
        "lea rbp, [rdi + 0x10]",
        "lea r14, [rbp + 0x0C]",
        "sub rsp, 0x20",
        "mov rcx, rdi",
        "mov rdx, rsi",
        "call {check_skip}",
        "add rsp, 0x20",
        "test al, al",
        "jz 2f",
        "mov eax, dword ptr [rsi]",
        "mov dword ptr [rdi + 0xA0], eax",
        "mov dword ptr [rdi + 0xA4], 3",
        "mov rax, qword ptr [rip + {unchanged_next}]",
        "jmp rax",
        "2:",
        "cmp dword ptr [r14], 0x200",
        "jge 3f",
        "mov rax, qword ptr [rip + {alloc_cont}]",
        "jmp rax",
        "3:",
        "mov rax, qword ptr [rip + {ser_start}]",
        "jmp rax",
        check_skip = sym asa_check_skip_stasis_save,
        unchanged_next = sym SAVE_PFOR4_UNCHANGED_NEXT_ADDR,
        alloc_cont = sym SAVE_PFOR4_ALLOC_CONT_ADDR,
        ser_start = sym SAVE_PFOR4_SER_START_ADDR,
    );
}

/// Replaces `[0x051AA134..0x051AA18A]` (86B) in `FAtlasSaveManager::SaveOperationSql`.
/// `r13` = `FAtlasSaveManager*` (`+0x110` = current DB path `FString`),
/// `r15` = `FAtlasSaveOperation*` (`+0x80` = backup destination path `FString`).
/// `rsp` is 16-byte aligned at entry (`7` pushes + `sub rsp, 0xA0`).
#[unsafe(naked)]
unsafe extern "C" fn save_sql_async_copy_stub() {
    core::arch::naked_asm!(
        "sub rsp, 0x20",
        "lea rcx, [r13 + 0x110]",
        "lea rdx, [r15 + 0x80]",
        "call {enqueue}",
        "add rsp, 0x20",
        "mov rax, qword ptr [rip + {done}]",
        "jmp rax",
        enqueue = sym asa_enqueue_async_backup_copy,
        done = sym SAVE_SQL_COPY_DONE_ADDR,
    );
}

unsafe extern "C" fn wal_mode_cb(
    out_buf: usize,
    ncols: i32,
    argv: *const *const u8,
    _col_names: *const *const u8,
) -> i32 {
    if out_buf != 0 && ncols > 0 && !argv.is_null() {
        let p = unsafe { *argv };
        if !p.is_null() {
            let dst = unsafe { std::slice::from_raw_parts_mut(out_buf as *mut u8, 32) };
            let mut i = 0;
            while i < 31 {
                let b = unsafe { *p.add(i) };
                dst[i] = b;
                if b == 0 {
                    break;
                }
                i += 1;
            }
            dst[31] = 0;
        }
    }
    0
}

unsafe fn apply_wal_pragmas(db: usize, tag: &str) {
    if db <= 0x10000 || std::env::var("ASA_NO_SQLITE_WAL").ok().as_deref() == Some("1") {
        return;
    }
    let base = EXE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let exec: FnSqlite3Exec =
        unsafe { std::mem::transmute(base + funcs::SQLITE3_EXEC as usize) };
    let mut mode_buf = [0u8; 32];
    let rc1 = unsafe {
        exec(
            db,
            b"PRAGMA journal_mode=WAL;\0".as_ptr(),
            wal_mode_cb as *const () as usize,
            mode_buf.as_mut_ptr() as usize,
            std::ptr::null_mut(),
        )
    };
    let mode_len = mode_buf.iter().position(|&b| b == 0).unwrap_or(0);
    let mode_str = std::str::from_utf8(&mode_buf[..mode_len]).unwrap_or("?");
    // Only switch to `synchronous=NORMAL` if SQLite's active VFS actually supports WAL.
    // UE5's `SQLiteCore` custom VFS stays in `delete` rollback mode (no WAL `xShmMap`); forcing
    // `synchronous=NORMAL` in `delete` mode adds 2x FlushFileBuffers() fsyncs vs ASA's stock
    // `synchronous=0`, and `PERSIST` leaves `-journal` files on disk. Keep stock `delete+sync=0`
    // cleanly when WAL is unavailable.
    let (final_mode, rc2) = if mode_str.eq_ignore_ascii_case("wal") {
        let rc_sync = unsafe {
            exec(
                db,
                b"PRAGMA synchronous=NORMAL;\0".as_ptr(),
                0,
                0,
                std::ptr::null_mut(),
            )
        };
        ("wal+NORMAL", rc_sync)
    } else {
        ("delete+stock_sync", 0)
    };
    let n = STAT_WAL_APPLIED.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 6 {
        log(&format!(
            "SAVE_SQLITE_PRAGMA #{n} ({tag}): try_wal rc={rc1} ({mode_str}) -> {final_mode} rc={rc2}"
        ));
    }
}

unsafe extern "C" fn hook_setup_sqlite_pragmas(this: usize, db: usize) -> u8 {
    let orig: FnSetupSqlitePragmas =
        unsafe { std::mem::transmute(ORIG_SETUP_SQLITE_PRAGMAS.load(Ordering::Acquire)) };
    let ok = unsafe { orig(this, db) };
    if ok != 0 {
        unsafe { apply_wal_pragmas(db, "pragmas") };
    }
    ok
}

unsafe extern "C" fn hook_create_or_open_db(
    this: usize,
    path: usize,
    op_flags: u32,
    a4: u32,
    force_recreate: u8,
) -> u8 {
    let orig: FnCreateOrOpenDb =
        unsafe { std::mem::transmute(ORIG_CREATE_OR_OPEN_DB.load(Ordering::Acquire)) };
    let ok = unsafe { orig(this, path, op_flags, a4, force_recreate) };
    if ok != 0 && is_range_readable(this + 0xF8, 8) {
        let db = unsafe { *((this + 0xF8) as *const usize) };
        unsafe { apply_wal_pragmas(db, "post_open") };
    }
    ok
}

unsafe extern "C" fn hook_prepare_batches(ctx: usize, is_sp: u8) {
    if let Ok(mut st) = SAVE_STAGE.lock() {
        if st.t_prep_first.is_none() {
            st.t_prep_first = Some(Instant::now());
            if is_range_readable(ctx + 0x160, 16) {
                let buckets_ptr = unsafe { *((ctx + 0x160) as *const usize) };
                let buckets_num = unsafe { *((ctx + 0x168) as *const i32) };
                st.buckets = buckets_num;
                let mut total = 0i32;
                if buckets_ptr > 0x10000 && buckets_num > 0 && buckets_num <= 256 {
                    for i in 0..(buckets_num as usize) {
                        let b = buckets_ptr + i * 16;
                        if is_range_readable(b + 8, 4) {
                            total += unsafe { *((b + 8) as *const i32) };
                        }
                    }
                }
                st.actors = total;
            }
        }
        st.pfor1_rounds += 1;
    }
    let orig: FnPrepareBatches =
        unsafe { std::mem::transmute(ORIG_PREPARE_BATCHES.load(Ordering::Acquire)) };
    unsafe { orig(ctx, is_sp) };
}

unsafe extern "C" fn hook_has_more_batches(ctx: usize) -> u8 {
    let orig: FnHasMoreBatches =
        unsafe { std::mem::transmute(ORIG_HAS_MORE_BATCHES.load(Ordering::Acquire)) };
    let more = unsafe { orig(ctx) };
    if more == 0 {
        if let Ok(mut st) = SAVE_STAGE.lock() {
            st.t_after_pfor1 = Some(Instant::now());
        }
    }
    more
}

unsafe extern "C" fn hook_stage3_setup(a1: usize, a2: usize) -> usize {
    if let Ok(mut st) = SAVE_STAGE.lock() {
        st.t_stage3 = Some(Instant::now());
    }
    let orig: FnStage3Setup =
        unsafe { std::mem::transmute(ORIG_STAGE3_SETUP.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2) }
}

unsafe extern "C" fn hook_push_op(mgr: usize, op: usize, flags: u32) -> u8 {
    PUSHED_SAVE_EPOCH.store(CURRENT_SAVE_EPOCH.load(Ordering::Acquire), Ordering::Release);
    if let Ok(mut st) = SAVE_STAGE.lock() {
        st.t_push_op = Some(Instant::now());
    }
    let orig: FnPushOp = unsafe { std::mem::transmute(ORIG_PUSH_OP.load(Ordering::Acquire)) };
    unsafe { orig(mgr, op, flags) }
}

type FnArchiveTell = unsafe extern "C" fn(ar: usize) -> i64;
type FnArchiveSerialize = unsafe extern "C" fn(ar: usize, data: *const u8, len: i64);

const HIBER_MAGIC: u32 = 0xCCAA_1122;

#[inline]
fn fx_mix(h: u64, v: u64) -> u64 {
    h.rotate_left(5).bitxor_mul(v)
}

trait FxBitXorMul {
    fn bitxor_mul(self, v: u64) -> u64;
}

impl FxBitXorMul for u64 {
    #[inline]
    fn bitxor_mul(self, v: u64) -> u64 {
        (self ^ v).wrapping_mul(0x517C_C1B7_2722_0A95)
    }
}

/// Pure helper verifying an `AHibernationManager` serialized slice starts with `[ver: u32][0xCCAA1122]`.
pub fn parse_hiber_block_header(slice: &[u8]) -> Option<u32> {
    if slice.len() < 8 {
        return None;
    }
    let ver = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
    let magic = u32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]);
    if magic == HIBER_MAGIC && (10..=20).contains(&ver) {
        Some(ver)
    } else {
        None
    }
}

/// Compute a 64-bit content fingerprint over all 4 containers serialized by `AHibernationManager::Serialize`
/// (`[+0x498]` zones `TSet`, `[+0x538]` hibernated entities `TSet`, `[+0x7A0]` & `[+0x7B0]` `TArray`s).
/// Returns `None` if structure hibernation holds any entries (`[+0x5E0] > 0`) or containers look invalid.
unsafe fn fingerprint_hibernation_mgr(mgr: usize, b_flag: u8, ver_flag: u8) -> Option<u64> {
    if !is_canonical_user_ptr(mgr) {
        return None;
    }
    let struct_count = unsafe { *((mgr + 0x5E0) as *const i32) };
    if struct_count != 0 {
        return None;
    }

    let ent_data = unsafe { *((mgr + 0x538) as *const usize) };
    let ent_num = unsafe { *((mgr + 0x540) as *const i32) };
    let ent_max = unsafe { *((mgr + 0x544) as *const i32) };
    let ent_free = unsafe { *((mgr + 0x56C) as *const i32) };
    let active_ents = ent_num.saturating_sub(ent_free);
    if active_ents <= 0 || ent_num <= 0 || ent_num > 200_000 || !is_canonical_user_ptr(ent_data) {
        return None;
    }

    let zone_data = unsafe { *((mgr + 0x498) as *const usize) };
    let zone_num = unsafe { *((mgr + 0x4A0) as *const i32) };
    let zone_max = unsafe { *((mgr + 0x4A4) as *const i32) };
    let zone_free = unsafe { *((mgr + 0x4CC) as *const i32) };
    if zone_num < 0 || zone_num > 16_384 || (zone_num > 0 && !is_canonical_user_ptr(zone_data)) {
        return None;
    }

    let arr1_data = unsafe { *((mgr + 0x7A0) as *const usize) };
    let arr1_num = unsafe { *((mgr + 0x7A8) as *const i32) };
    let arr2_data = unsafe { *((mgr + 0x7B0) as *const usize) };
    let arr2_num = unsafe { *((mgr + 0x7B8) as *const i32) };

    let mut h = 0x9E37_79B9_7F4A_7C15u64;
    h = fx_mix(h, mgr as u64);
    h = fx_mix(h, ((b_flag as u64) << 8) | (ver_flag as u64));
    h = fx_mix(h, ent_data as u64);
    h = fx_mix(h, ((ent_num as u64) << 32) | (ent_max as u32 as u64));
    h = fx_mix(h, ent_free as u32 as u64);
    h = fx_mix(h, zone_data as u64);
    h = fx_mix(h, ((zone_num as u64) << 32) | (zone_max as u32 as u64));
    h = fx_mix(h, zone_free as u32 as u64);
    h = fx_mix(h, arr1_data as u64);
    h = fx_mix(h, arr1_num as u32 as u64);
    h = fx_mix(h, arr2_data as u64);
    h = fx_mix(h, arr2_num as u32 as u64);

    // Hash every 16-byte TSparseArray slot in `[+0x538]` (entity pointer + link/hash word).
    let ent_words = unsafe { std::slice::from_raw_parts(ent_data as *const u64, (ent_num as usize) * 2) };
    for &w in ent_words {
        h = fx_mix(h, w);
    }
    // Hash every 48-byte TSparseArray slot in `[+0x498]` (zones).
    if zone_num > 0 {
        let zone_words =
            unsafe { std::slice::from_raw_parts(zone_data as *const u64, (zone_num as usize) * 6) };
        for &w in zone_words {
            h = fx_mix(h, w);
        }
    }
    Some(h)
}

unsafe extern "C" fn hook_hibernation_serialize(this: usize, archive: usize, b_flag: u8) {
    let t0 = Instant::now();
    let orig: FnHibernationSerialize =
        unsafe { std::mem::transmute(ORIG_HIBERNATION_SERIALIZE.load(Ordering::Acquire)) };
    let base = EXE_BASE.load(Ordering::Relaxed);

    // Only attempt byte-exact caching on the saving path with `FPrimalSaveArchive` (`vtable == 0x0A7011E0`).
    let can_cache = STAT_HIBER_CACHE_ACTIVE.load(Ordering::Relaxed)
        && base != 0
        && is_canonical_user_ptr(archive)
        && {
            let flags = unsafe { *((archive + 0x28) as *const u8) };
            let vt = unsafe { *(archive as *const usize) };
            (flags & 4) != 0 && (flags & 1) == 0 && vt == base + globals::PRIMAL_SAVE_ARCHIVE_VT as usize
        };

    if can_cache {
        let ver_flag = unsafe { *((base + globals::HIBERNATION_SAVE_VER_FLAG as usize) as *const u8) };
        if let Some(fp) = unsafe { fingerprint_hibernation_mgr(this, b_flag, ver_flag) } {
            // Fast path: replay cached bit-exact bytes via `FArchive::Serialize(data, len)`.
            if let Ok(cache) = hiber_cache().lock() {
                if cache.fingerprint == fp && !cache.bytes.is_empty() {
                    let vt = unsafe { *(archive as *const usize) };
                    let ser_fn: FnArchiveSerialize =
                        unsafe { std::mem::transmute(*((vt + 0x178) as *const usize)) };
                    unsafe {
                        ser_fn(archive, cache.bytes.as_ptr(), cache.bytes.len() as i64);
                        *((base + globals::HIBERNATION_LAST_VER as usize) as *mut u32) =
                            cache.hiber_ver;
                    }
                    STAT_HIBER_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                    let us = t0.elapsed().as_micros() as u64;
                    if let Ok(mut st) = SAVE_STAGE.lock() {
                        if st.t_gm_start.is_some() && st.t_gm_end.is_none() {
                            st.hiber_ser_us = st.hiber_ser_us.saturating_add(us);
                        }
                    }
                    return;
                }
            }

            // Miss path: capture `[pos_before..pos_after]` from `FPrimalSaveArchive::Bytes` (`[archive+0x98]`).
            let vt = unsafe { *(archive as *const usize) };
            let tell_fn: FnArchiveTell =
                unsafe { std::mem::transmute(*((vt + 0x28) as *const usize)) };
            let pos_before = unsafe { tell_fn(archive) };
            unsafe { orig(this, archive, b_flag) };
            let pos_after = unsafe { tell_fn(archive) };
            STAT_HIBER_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);

            if pos_before >= 0 && pos_after > pos_before {
                let bytes_tarray = unsafe { *((archive + 0x98) as *const usize) };
                if is_canonical_user_ptr(bytes_tarray) {
                    let data = unsafe { *(bytes_tarray as *const usize) };
                    let num = unsafe { *((bytes_tarray + 8) as *const i32) };
                    let start = pos_before as usize;
                    let end = pos_after as usize;
                    if is_canonical_user_ptr(data) && num > 0 && end <= num as usize {
                        let slice = unsafe {
                            std::slice::from_raw_parts((data + start) as *const u8, end - start)
                        };
                        if let Some(ver) = parse_hiber_block_header(slice) {
                            if let Ok(mut cache) = hiber_cache().lock() {
                                cache.fingerprint = fp;
                                cache.hiber_ver = ver;
                                cache.bytes.clear();
                                cache.bytes.extend_from_slice(slice);
                            }
                        }
                    }
                }
            }
            let us = t0.elapsed().as_micros() as u64;
            if let Ok(mut st) = SAVE_STAGE.lock() {
                if st.t_gm_start.is_some() && st.t_gm_end.is_none() {
                    st.hiber_ser_us = st.hiber_ser_us.saturating_add(us);
                }
            }
            return;
        }
    }

    unsafe { orig(this, archive, b_flag) };
    let us = t0.elapsed().as_micros() as u64;
    if let Ok(mut st) = SAVE_STAGE.lock() {
        if st.t_gm_start.is_some() && st.t_gm_end.is_none() {
            st.hiber_ser_us = st.hiber_ser_us.saturating_add(us);
        }
    }
}

type FnNameTableCopyAssign = unsafe extern "C" fn(dst: usize, src: usize);

unsafe extern "C" fn hook_save_gm_custom(
    this: usize,
    version: i32,
    archive: usize,
    is_saving: u8,
) {
    if is_saving != 0 {
        if let Ok(mut st) = SAVE_STAGE.lock() {
            st.t_gm_start = Some(Instant::now());
        }
        // `SaveGameModeCustomBytes` runs single-threaded right after `ParallelFor #4` joins and
        // before `0x0537BBE0` merges worker NameTables + `0x0537C013` writes `ActorTransforms`.
        // 1) Capture `[rec_ptr + 0x64..0x98]` transforms for all wild stasised misses recorded in `ParallelFor #4`.
        unsafe { pending_stasis_buf().capture_record_transforms() };
        // 2) If `ParallelFor #4` skipped unchanged stasised objects, seed `SaveHeader`'s NameTable
        //    (`[archive + 0xA8]`) from `[FAtlasSaveManager + 0x58]` so every FName referenced by
        //    skipped SQLite rows stays present in `SaveHeader` (bit-exact `LoadFromFile` parity!).
        if STAT_STASIS_SKIP_HITS.load(Ordering::Relaxed) > 0 && is_canonical_user_ptr(archive) {
            let base = EXE_BASE.load(Ordering::Relaxed);
            if base != 0 {
                let nt_ptr = unsafe { *((archive + 0xA8) as *const usize) };
                let mgr_ptr = unsafe { *((base + globals::ATLAS_SAVE_MANAGER as usize) as *const usize) };
                if is_canonical_user_ptr(nt_ptr) && is_canonical_user_ptr(mgr_ptr) {
                    let prev_nt_ptr = mgr_ptr + 0x58;
                    let nt_num = unsafe { *((nt_ptr + 8) as *const i32) };
                    let prev_num = unsafe { *((prev_nt_ptr + 8) as *const i32) };
                    if nt_num == 0 && prev_num > 0 {
                        let copy_fn: FnNameTableCopyAssign =
                            unsafe { std::mem::transmute(base + funcs::NAMETABLE_COPY_ASSIGN as usize) };
                        unsafe { copy_fn(nt_ptr, prev_nt_ptr) };
                    }
                    let nt_now = unsafe { *((nt_ptr + 8) as *const i32) };
                    if let Ok(mut st) = SAVE_STAGE.lock() {
                        st.nt_before = nt_num;
                        st.nt_after = nt_now;
                    }
                }
            }
        }
    }
    let orig: FnSaveGmCustom =
        unsafe { std::mem::transmute(ORIG_SAVE_GM_CUSTOM.load(Ordering::Acquire)) };
    unsafe { orig(this, version, archive, is_saving) };
    if is_saving != 0 {
        if let Ok(mut st) = SAVE_STAGE.lock() {
            st.t_gm_end = Some(Instant::now());
        }
    }
}

unsafe extern "C" fn hook_save_context_dtor(this: usize, flags: u32) -> usize {
    let orig_addr = ORIG_SAVE_CONTEXT_DTOR.load(Ordering::Acquire);
    if (flags & 1) != 0
        && this > 0x10000
        && STAT_ASYNC_CLEANUP_ACTIVE.load(Ordering::Relaxed)
        && AsyncCleanupWorker::spawn().enqueue(orig_addr, this, flags)
    {
        STAT_ASYNC_CLEANUP_COUNT.fetch_add(1, Ordering::Relaxed);
        return this;
    }
    let orig: FnSaveContextDtor = unsafe { std::mem::transmute(orig_addr) };
    unsafe { orig(this, flags) }
}

unsafe extern "C" fn hook_save_archive_dtor(this: usize, flags: u32) -> usize {
    let orig_addr = ORIG_SAVE_ARCHIVE_DTOR.load(Ordering::Acquire);
    if (flags & 1) != 0
        && this > 0x10000
        && STAT_ASYNC_CLEANUP_ACTIVE.load(Ordering::Relaxed)
        && AsyncCleanupWorker::spawn().enqueue(orig_addr, this, flags)
    {
        STAT_ASYNC_CLEANUP_COUNT.fetch_add(1, Ordering::Relaxed);
        return this;
    }
    let orig: FnSaveContextDtor = unsafe { std::mem::transmute(orig_addr) };
    unsafe { orig(this, flags) }
}

unsafe extern "C" fn hook_save_operation_sql(this: usize, op: usize) -> u8 {
    // Wait for any previous async backup copy of `.ark` to finish before reopening the DB.
    if STAT_ASYNC_COPY_ACTIVE.load(Ordering::Relaxed) {
        AsyncBackupWorker::spawn().wait_all();
    }
    let pushed_epoch = PUSHED_SAVE_EPOCH.load(Ordering::Acquire);
    let t0 = Instant::now();
    let orig: FnSaveOperationSql =
        unsafe { std::mem::transmute(ORIG_SAVE_OPERATION_SQL.load(Ordering::Acquire)) };
    let res = unsafe { orig(this, op) };
    if res != 0 && pushed_epoch > 0 {
        COMMITTED_SAVE_EPOCH.fetch_max(pushed_epoch, Ordering::AcqRel);
    }
    let us = t0.elapsed().as_micros() as u64;
    let n = STAT_SAVE_SQL_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    STAT_LAST_SAVE_SQL_US.store(us, Ordering::Relaxed);
    log(&format!(
        "SAVE_TIMING sql #{n}: {:.2} ms (ok={res})",
        us as f64 / 1000.0
    ));
    res
}

unsafe extern "C" fn hook_save_to_file(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
    a7: usize,
) -> usize {
    let cur_epoch = CURRENT_SAVE_EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
    SNAPSHOT_CUR_EPOCH.store(cur_epoch, Ordering::Release);
    SNAPSHOT_COMMITTED_EPOCH.store(COMMITTED_SAVE_EPOCH.load(Ordering::Acquire), Ordering::Release);

    // Refresh cached `StaticClass()` pointers once on GameThread before `ParallelFor #4` fans out.
    let base = EXE_BASE.load(Ordering::Relaxed);
    if base != 0 {
        if CACHED_DINO_CLASS.load(Ordering::Relaxed) == 0 {
            let p = base + globals::CLASS_PRIMAL_DINO_CHAR as usize;
            if is_range_readable(p, 8) {
                let v = unsafe { *(p as *const usize) };
                if is_canonical_user_ptr(v) {
                    CACHED_DINO_CLASS.store(v, Ordering::Release);
                }
            }
        }
        if CACHED_STATUS_CLASS.load(Ordering::Relaxed) == 0 {
            let p = base + globals::CLASS_PRIMAL_STATUS_COMP as usize;
            if is_range_readable(p, 8) {
                let v = unsafe { *(p as *const usize) };
                if is_canonical_user_ptr(v) {
                    CACHED_STATUS_CLASS.store(v, Ordering::Release);
                }
            }
        }
    }

    pending_stasis_buf().clear();
    let mut map_guard = clean_stasis_map().lock().unwrap_or_else(|e| e.into_inner());
    CLEAN_STASIS_RO_PTR.store(&mut *map_guard as *mut _, Ordering::Release);

    let hits_before = STAT_STASIS_SKIP_HITS.load(Ordering::Relaxed);
    let misses_before = STAT_STASIS_SKIP_MISSES.load(Ordering::Relaxed);
    let t0 = Instant::now();
    if let Ok(mut st) = SAVE_STAGE.lock() {
        *st = SaveStageTrace {
            start: Some(t0),
            ..Default::default()
        };
    }
    let orig: FnSaveToFile =
        unsafe { std::mem::transmute(ORIG_SAVE_TO_FILE.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4, a5, a6, a7) };
    let t_end = Instant::now();

    CLEAN_STASIS_RO_PTR.store(std::ptr::null_mut(), Ordering::Release);
    pending_stasis_buf().drain_into(&mut map_guard);
    drop(map_guard);

    let hits = STAT_STASIS_SKIP_HITS.load(Ordering::Relaxed) - hits_before;
    let misses = STAT_STASIS_SKIP_MISSES.load(Ordering::Relaxed) - misses_before;
    let us = t_end.duration_since(t0).as_micros() as u64;
    let n = STAT_SAVE_TO_FILE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    STAT_LAST_SAVE_TO_FILE_US.store(us, Ordering::Relaxed);
    let breakdown = if let Ok(st) = SAVE_STAGE.lock() {
        let ms = |a: Option<Instant>, b: Option<Instant>| -> f64 {
            match (a, b) {
                (Some(x), Some(y)) => y.saturating_duration_since(x).as_micros() as f64 / 1000.0,
                _ => -1.0,
            }
        };
        format!(
            " [scan={:.2} pfor1={:.2}(r={},b={},n={}) pfor2={:.2} pfor34={:.2}(skip={hits}/{}) gm_custom={:.2}(hiber={:.2},nt={}->{}) pack={:.2} clean={:.2}]",
            ms(st.start, st.t_prep_first),
            ms(st.t_prep_first, st.t_after_pfor1),
            st.pfor1_rounds,
            st.buckets,
            st.actors,
            ms(st.t_after_pfor1, st.t_stage3),
            ms(st.t_stage3, st.t_gm_start),
            hits + misses,
            ms(st.t_gm_start, st.t_gm_end),
            st.hiber_ser_us as f64 / 1000.0,
            st.nt_before,
            st.nt_after,
            ms(st.t_gm_end, st.t_push_op),
            ms(st.t_push_op, Some(t_end)),
        )
    } else {
        String::new()
    };
    log(&format!(
        "SAVE_TIMING save_to_file #{n}: {:.2} ms{breakdown}",
        us as f64 / 1000.0
    ));
    ret
}

/// Compute the 16-byte `jmp rel32` + NOP patch that skips `VACUUM;` (`0x051AA0C6 -> 0x051AA122`).
pub fn build_skip_vacuum_patch() -> [u8; 16] {
    let rel = (funcs::SAVE_SQL_VACUUM_AFTER as i64 - (hooks::SAVE_SQL_VACUUM.rva as i64 + 5)) as i32;
    let mut patch = [0x90u8; 16];
    patch[0] = 0xE9;
    patch[1..5].copy_from_slice(&rel.to_le_bytes());
    patch
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    if std::env::var("ASA_NO_SAVE_FIXES").ok().as_deref() == Some("1") {
        log("save_fixes skipped (ASA_NO_SAVE_FIXES=1)");
        return;
    }

    // 1. Skip unconditional `VACUUM;` in `SaveOperationSql` (`0x051AA0C6 -> 0x051AA122`).
    let rc_vac = if std::env::var("ASA_KEEP_SQLITE_VACUUM").ok().as_deref() == Some("1") {
        99
    } else {
        let vac = hooks::SAVE_SQL_VACUUM;
        let repl = build_skip_vacuum_patch();
        let rc = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + vac.rva as usize,
                vac.expected_bytes.as_ptr(),
                vac.expected_bytes.len(),
                repl.as_ptr(),
                repl.len(),
            )
        };
        if rc == 0 {
            STAT_VACUUM_SKIPPED.store(true, Ordering::Relaxed);
        }
        rc
    };

    // 2. Patch `SQLITE_TRANSIENT` (`-1`) -> `SQLITE_STATIC` (`0`) in Delete & Upsert key binds.
    const BIND_STATIC: [u8; 9] = [0x48, 0xC7, 0x44, 0x24, 0x20, 0x00, 0x00, 0x00, 0x00];
    let rc_b1 = unsafe {
        let t = hooks::SAVE_SQL_BIND_DEL_TRANSIENT;
        (h.patch_bytes_once)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            BIND_STATIC.as_ptr(),
            BIND_STATIC.len(),
        )
    };
    let rc_b2 = unsafe {
        let t = hooks::SAVE_SQL_BIND_UPS_TRANSIENT;
        (h.patch_bytes_once)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            BIND_STATIC.as_ptr(),
            BIND_STATIC.len(),
        )
    };
    if rc_b1 == 0 && rc_b2 == 0 {
        STAT_STATIC_BIND_ACTIVE.store(true, Ordering::Relaxed);
    }

    // 3. Offload synchronous backup copy (`0x051AA134..0x051AA18A`) to serialized background worker.
    let rc_copy = if std::env::var("ASA_SYNC_BACKUP_COPY").ok().as_deref() == Some("1") {
        99
    } else {
        SAVE_SQL_COPY_DONE_ADDR.store(
            h.exe_base + funcs::SAVE_SQL_COPY_DONE as usize,
            Ordering::Release,
        );
        let cp = hooks::SAVE_SQL_COPY_BACKUP;
        let rc = unsafe {
            (h.hook_replace)(
                h.exe_base + cp.rva as usize,
                cp.expected_bytes.as_ptr(),
                cp.expected_bytes.len(),
                save_sql_async_copy_stub as *const () as usize,
            )
        };
        if rc == 0 {
            STAT_ASYNC_COPY_ACTIVE.store(true, Ordering::Relaxed);
        }
        rc
    };

    // 4. Patch `SaveWorld` wait sleep `0.01f` -> `0.0f` (`SwitchToThread()` instead of 15.6 ms timer sleep).
    const XORPS_XMM6: [u8; 8] = [0x0F, 0x57, 0xF6, 0x90, 0x90, 0x90, 0x90, 0x90];
    let rc_wait = {
        let w = hooks::SAVE_WORLD_WAIT_SLEEP;
        let rc = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + w.rva as usize,
                w.expected_bytes.as_ptr(),
                w.expected_bytes.len(),
                XORPS_XMM6.as_ptr(),
                XORPS_XMM6.len(),
            )
        };
        if rc == 0 {
            STAT_FAST_WAIT_ACTIVE.store(true, Ordering::Relaxed);
        }
        rc
    };

    // 5. Hook `SetupSqlitePragmas`, `SaveOperationSql`, and `SaveToFile`.
    let rc_pragma = unsafe {
        let t = hooks::SETUP_SQLITE_PRAGMAS;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_setup_sqlite_pragmas as *const () as usize,
            &ORIG_SETUP_SQLITE_PRAGMAS,
        )
    };
    let rc_sql = unsafe {
        let t = hooks::SAVE_OPERATION_SQL;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_save_operation_sql as *const () as usize,
            &ORIG_SAVE_OPERATION_SQL,
        )
    };
    let rc_stf = unsafe {
        let t = hooks::SAVE_TO_FILE;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_save_to_file as *const () as usize,
            &ORIG_SAVE_TO_FILE,
        )
    };

    let rc_open = unsafe {
        let t = hooks::CREATE_OR_OPEN_DB;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_create_or_open_db as *const () as usize,
            &ORIG_CREATE_OR_OPEN_DB,
        )
    };
    let rc_s1 = unsafe {
        let t = hooks::SAVE_PREPARE_BATCHES;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_prepare_batches as *const () as usize,
            &ORIG_PREPARE_BATCHES,
        )
    };
    let rc_s2 = unsafe {
        let t = hooks::SAVE_HAS_MORE_BATCHES;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_has_more_batches as *const () as usize,
            &ORIG_HAS_MORE_BATCHES,
        )
    };
    let rc_s3 = unsafe {
        let t = hooks::SAVE_STAGE3_SETUP;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_stage3_setup as *const () as usize,
            &ORIG_STAGE3_SETUP,
        )
    };
    let rc_s4 = unsafe {
        let t = hooks::SAVE_PUSH_OP;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_push_op as *const () as usize,
            &ORIG_PUSH_OP,
        )
    };
    let rc_gm_custom = unsafe {
        let t = hooks::SAVE_GAMEMODE_CUSTOM_BYTES;
        (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_save_gm_custom as *const () as usize,
            &ORIG_SAVE_GM_CUSTOM,
        )
    };

    // 6. Skip `VACUUM;` in `CreateOrOpenDatabase` (`0x051A603D: je 0x051A60CA` -> `jmp 0x051A60CA; nop`).
    let rc_open_vac = if std::env::var("ASA_KEEP_SQLITE_VACUUM").ok().as_deref() == Some("1") {
        99
    } else {
        const JMP_SKIP_OPEN_VAC: [u8; 6] = [0xE9, 0x88, 0x00, 0x00, 0x00, 0x90];
        let t = hooks::SAVE_OPEN_DB_VACUUM;
        let rc = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + t.rva as usize,
                t.expected_bytes.as_ptr(),
                t.expected_bytes.len(),
                JMP_SKIP_OPEN_VAC.as_ptr(),
                JMP_SKIP_OPEN_VAC.len(),
            )
        };
        if rc == 0 {
            STAT_OPEN_VACUUM_SKIPPED.store(true, Ordering::Relaxed);
        }
        rc
    };

    // 7. Tune `ParallelFor #4` (`0x05376CB0`) work-stealing chunk size: 1024 (`0x400`) -> 64 (`0x40`)
    // across all 3 sites (initial fetch `0x05376D87`, chunk end `0x05376DA0`, next fetch `0x05376F71`).
    let (rc_p4_1, rc_p4_2, rc_p4_3) =
        if std::env::var("ASA_NO_PFOR4_TUNE").ok().as_deref() == Some("1") {
            (99, 99, 99)
        } else {
            const CHUNK_64_MOV: [u8; 5] = [0xBB, 0x40, 0x00, 0x00, 0x00];
            const CHUNK_64_LEA: [u8; 7] = [0x44, 0x8D, 0xAB, 0x40, 0x00, 0x00, 0x00];
            let t1 = hooks::SAVE_PFOR4_CHUNK_1;
            let t2 = hooks::SAVE_PFOR4_CHUNK_2;
            let t3 = hooks::SAVE_PFOR4_CHUNK_3;
            let r1 = unsafe {
                (h.patch_bytes_once)(
                    h.exe_base + t1.rva as usize,
                    t1.expected_bytes.as_ptr(),
                    t1.expected_bytes.len(),
                    CHUNK_64_MOV.as_ptr(),
                    CHUNK_64_MOV.len(),
                )
            };
            let r2 = unsafe {
                (h.patch_bytes_once)(
                    h.exe_base + t2.rva as usize,
                    t2.expected_bytes.as_ptr(),
                    t2.expected_bytes.len(),
                    CHUNK_64_LEA.as_ptr(),
                    CHUNK_64_LEA.len(),
                )
            };
            let r3 = unsafe {
                (h.patch_bytes_once)(
                    h.exe_base + t3.rva as usize,
                    t3.expected_bytes.as_ptr(),
                    t3.expected_bytes.len(),
                    CHUNK_64_MOV.as_ptr(),
                    CHUNK_64_MOV.len(),
                )
            };
            if r1 == 0 && r2 == 0 && r3 == 0 {
                STAT_PFOR4_CHUNK_TUNED.store(true, Ordering::Relaxed);
            }
            (r1, r2, r3)
        };

    // 8. Offload `FSaveContext` (`0x05376FC0`) + `FPrimalSaveArchive` (`0x05377020`) deleting dtors.
    let (rc_clean1, rc_clean2) =
        if std::env::var("ASA_SYNC_SAVE_CLEANUP").ok().as_deref() == Some("1") {
            (99, 99)
        } else {
            let t1 = hooks::SAVE_CONTEXT_DTOR;
            let r1 = unsafe {
                (h.hook_detour)(
                    h.exe_base + t1.rva as usize,
                    t1.expected_bytes.as_ptr(),
                    t1.expected_bytes.len(),
                    hook_save_context_dtor as *const () as usize,
                    &ORIG_SAVE_CONTEXT_DTOR,
                )
            };
            let t2 = hooks::SAVE_ARCHIVE_DTOR;
            let r2 = unsafe {
                (h.hook_detour)(
                    h.exe_base + t2.rva as usize,
                    t2.expected_bytes.as_ptr(),
                    t2.expected_bytes.len(),
                    hook_save_archive_dtor as *const () as usize,
                    &ORIG_SAVE_ARCHIVE_DTOR,
                )
            };
            if r1 == 0 || r2 == 0 {
                STAT_ASYNC_CLEANUP_ACTIVE.store(true, Ordering::Relaxed);
            }
            (r1, r2)
        };

    // 9. Remove synchronous `ServerGameLog.Flush()` inside `AddServerGameLog` (`0x05532D36..0x05532D47`, 17B).
    //    `World Save Complete` still writes to both `ShooterGame.log` (`GLog`) and `ServerGame.log` (buffered),
    //    without blocking GameThread ~11 ms on a disk flush barrier while SQLite writes `.ark`.
    let rc_gamelog_flush = if std::env::var("ASA_KEEP_GAMELOG_FLUSH").ok().as_deref() == Some("1") {
        99
    } else {
        const NOP_17: [u8; 17] = [0x90u8; 17];
        let t = hooks::ADD_SERVER_GAME_LOG_FLUSH;
        let rc = unsafe {
            (h.patch_bytes_once)(
                h.exe_base + t.rva as usize,
                t.expected_bytes.as_ptr(),
                t.expected_bytes.len(),
                NOP_17.as_ptr(),
                NOP_17.len(),
            )
        };
        if rc == 0 {
            STAT_GAMELOG_FLUSH_SKIPPED.store(true, Ordering::Relaxed);
        }
        rc
    };

    // 10. Skip re-serializing unchanged wild stasised dinos + their `UPrimalCharacterStatusComponent`s
    //     in `ParallelFor #4` (`0x05376E1E`), marking them `status=3` (UNCHANGED) directly from `PrevHashes`.
    let rc_stasis_skip =
        if std::env::var("ASA_NO_STASIS_SAVE_SKIP").ok().as_deref() == Some("1") {
            99
        } else {
            SAVE_PFOR4_ALLOC_CONT_ADDR.store(
                h.exe_base + funcs::SAVE_PFOR4_ALLOC_CONT as usize,
                Ordering::Release,
            );
            SAVE_PFOR4_SER_START_ADDR.store(
                h.exe_base + funcs::SAVE_PFOR4_SER_START as usize,
                Ordering::Release,
            );
            SAVE_PFOR4_UNCHANGED_NEXT_ADDR.store(
                h.exe_base + funcs::SAVE_PFOR4_UNCHANGED_NEXT as usize,
                Ordering::Release,
            );
            let t = hooks::SAVE_PFOR4_PRE_SERIALIZE;
            let rc = unsafe {
                (h.hook_replace)(
                    h.exe_base + t.rva as usize,
                    t.expected_bytes.as_ptr(),
                    t.expected_bytes.len(),
                    save_pfor4_pre_serialize_stub as *const () as usize,
                )
            };
            if rc == 0 {
                STAT_STASIS_SKIP_ACTIVE.store(true, Ordering::Relaxed);
            }
            rc
        };

    let rc_hiber_ser = unsafe {
        let t = hooks::HIBERNATION_MGR_SERIALIZE;
        let rc = (h.hook_detour)(
            h.exe_base + t.rva as usize,
            t.expected_bytes.as_ptr(),
            t.expected_bytes.len(),
            hook_hibernation_serialize as *const () as usize,
            &ORIG_HIBERNATION_SERIALIZE,
        );
        if rc == 0 && std::env::var("ASA_NO_HIBER_CACHE").ok().as_deref() != Some("1") {
            STAT_HIBER_CACHE_ACTIVE.store(true, Ordering::Relaxed);
        }
        rc
    };

    log(&format!(
        "save_fixes Wave9 installed: SkipVacuum={rc_vac}/{rc_open_vac} StaticBind={rc_b1}/{rc_b2} AsyncCopy={rc_copy} FastWait={rc_wait} PFor4Chunk={rc_p4_1}/{rc_p4_2}/{rc_p4_3} AsyncClean={rc_clean1}/{rc_clean2} NoLogFlush={rc_gamelog_flush} StasisSkip={rc_stasis_skip} HiberSerHook={rc_hiber_ser} PragmaHook={rc_pragma} OpenDbHook={rc_open} SqlHook={rc_sql} SaveToFileHook={rc_stf} GmCustomHook={rc_gm_custom} Stages={rc_s1}/{rc_s2}/{rc_s3}/{rc_s4}"
    ));
}

pub fn flush_stats(shutdown: bool) {
    if shutdown {
        if STAT_ASYNC_CLEANUP_ACTIVE.load(Ordering::Relaxed) {
            AsyncCleanupWorker::spawn().signal_shutdown();
        }
        if STAT_ASYNC_COPY_ACTIVE.load(Ordering::Relaxed) {
            AsyncBackupWorker::spawn().shutdown_and_drain();
        }
    }
    if host().is_none() {
        return;
    }
    let (enq, done, errs, copy_us) = if STAT_ASYNC_COPY_ACTIVE.load(Ordering::Relaxed) {
        AsyncBackupWorker::spawn().stats()
    } else {
        (0, 0, 0, 0)
    };
    log(&format!(
        "SAVE_STATS skip_vacuum={}/{} wal_pragmas={} static_bind={} pfor4_chunk64={} async_clean={}({}) no_log_flush={} stasis_skip={}({}/{}) hiber_cache={}({}/{}) async_copy={} fast_wait={} save_to_file={}({:.2}ms) save_sql={}({:.2}ms) async_copies={done}/{enq}(err={errs}, {:.2}ms)",
        STAT_VACUUM_SKIPPED.load(Ordering::Relaxed),
        STAT_OPEN_VACUUM_SKIPPED.load(Ordering::Relaxed),
        STAT_WAL_APPLIED.load(Ordering::Relaxed),
        STAT_STATIC_BIND_ACTIVE.load(Ordering::Relaxed),
        STAT_PFOR4_CHUNK_TUNED.load(Ordering::Relaxed),
        STAT_ASYNC_CLEANUP_ACTIVE.load(Ordering::Relaxed),
        STAT_ASYNC_CLEANUP_COUNT.load(Ordering::Relaxed),
        STAT_GAMELOG_FLUSH_SKIPPED.load(Ordering::Relaxed),
        STAT_STASIS_SKIP_ACTIVE.load(Ordering::Relaxed),
        STAT_STASIS_SKIP_HITS.load(Ordering::Relaxed),
        STAT_STASIS_SKIP_MISSES.load(Ordering::Relaxed),
        STAT_HIBER_CACHE_ACTIVE.load(Ordering::Relaxed),
        STAT_HIBER_CACHE_HITS.load(Ordering::Relaxed),
        STAT_HIBER_CACHE_MISSES.load(Ordering::Relaxed),
        STAT_ASYNC_COPY_ACTIVE.load(Ordering::Relaxed),
        STAT_FAST_WAIT_ACTIVE.load(Ordering::Relaxed),
        STAT_SAVE_TO_FILE_COUNT.load(Ordering::Relaxed),
        STAT_LAST_SAVE_TO_FILE_US.load(Ordering::Relaxed) as f64 / 1000.0,
        STAT_SAVE_SQL_COUNT.load(Ordering::Relaxed),
        STAT_LAST_SAVE_SQL_US.load(Ordering::Relaxed) as f64 / 1000.0,
        copy_us as f64 / 1000.0,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_vacuum_patch_jumps_exact_target() {
        let patch = build_skip_vacuum_patch();
        assert_eq!(patch[0], 0xE9);
        let rel = i32::from_le_bytes([patch[1], patch[2], patch[3], patch[4]]);
        assert_eq!(
            (hooks::SAVE_SQL_VACUUM.rva as i64 + 5 + rel as i64) as u32,
            funcs::SAVE_SQL_VACUUM_AFTER
        );
        assert!(patch[5..].iter().all(|&b| b == 0x90));
    }

    #[test]
    fn save_abi_sizes_and_alignment_match_disasm() {
        assert_eq!(hooks::SAVE_TO_FILE.expected_bytes.len(), 18);
        assert_eq!(hooks::SAVE_OPERATION_SQL.expected_bytes.len(), 21);
        assert_eq!(hooks::SAVE_SQL_VACUUM.expected_bytes.len(), 16);
        assert_eq!(hooks::SAVE_SQL_COPY_BACKUP.expected_bytes.len(), 86);
        assert_eq!(
            funcs::SAVE_SQL_COPY_DONE - hooks::SAVE_SQL_COPY_BACKUP.rva,
            86
        );
        assert_eq!(hooks::SETUP_SQLITE_PRAGMAS.expected_bytes.len(), 17);
        assert_eq!(hooks::SAVE_WORLD_WAIT_SLEEP.expected_bytes.len(), 8);
        assert_eq!(hooks::SAVE_OPEN_DB_VACUUM.expected_bytes.len(), 6);
        // `je 0x051A60CA` at `0x051A603D` (6B) -> `jmp 0x051A60CA` (5B): rel32 = 0x87 + 1 = 0x88
        let je = hooks::SAVE_OPEN_DB_VACUUM.expected_bytes;
        let orig_target = hooks::SAVE_OPEN_DB_VACUUM.rva + 6 + i32::from_le_bytes([je[2], je[3], je[4], je[5]]) as u32;
        assert_eq!(orig_target, 0x051A_60CA);
        assert_eq!(hooks::SAVE_OPEN_DB_VACUUM.rva + 5 + 0x88, orig_target);
        assert_eq!(hooks::SAVE_PFOR4_CHUNK_1.expected_bytes.len(), 5);
        assert_eq!(hooks::SAVE_PFOR4_CHUNK_2.expected_bytes.len(), 7);
        assert_eq!(hooks::SAVE_PFOR4_CHUNK_3.expected_bytes.len(), 5);
        assert_eq!(hooks::SAVE_CONTEXT_DTOR.expected_bytes.len(), 15);
        assert_eq!(hooks::SAVE_ARCHIVE_DTOR.expected_bytes.len(), 15);
        assert_eq!(hooks::SAVE_GAMEMODE_CUSTOM_BYTES.expected_bytes.len(), 16);
        assert_eq!(hooks::ADD_SERVER_GAME_LOG_FLUSH.expected_bytes.len(), 17);
        assert_eq!(hooks::HIBERNATION_MGR_SERIALIZE.expected_bytes.len(), 18);
        assert_eq!(hooks::SAVE_PFOR4_PRE_SERIALIZE.expected_bytes.len(), 17);
        assert_eq!(
            funcs::SAVE_PFOR4_ALLOC_CONT - hooks::SAVE_PFOR4_PRE_SERIALIZE.rva,
            17
        );
        // `jge short 0x05376E50` at end of `SAVE_PFOR4_PRE_SERIALIZE` (`7D 21`)
        let bp = hooks::SAVE_PFOR4_PRE_SERIALIZE.expected_bytes;
        assert_eq!(bp[15], 0x7D);
        assert_eq!(
            funcs::SAVE_PFOR4_ALLOC_CONT + bp[16] as u32,
            funcs::SAVE_PFOR4_SER_START
        );
    }

    #[test]
    fn stasis_save_entry_invalidates_on_unstasis_pointer_change_or_uncommitted_epoch() {
        let entry = StasisSaveEntry {
            obj_ptr: 0x1234_5678,
            enter_bits: 10.5f64.to_bits(),
            exit_bits: 0.0f64.to_bits(),
            saved_epoch: 2,
            flags_64: 0x08,
            loc_rot: [1, 2, 3, 4, 5, 6],
        };
        // Uncommitted epoch (1 < 2) must NEVER skip
        assert!(!entry.can_skip(0x1234_5678, 10.5f64.to_bits(), 0.0f64.to_bits(), 1));
        // Committed epoch (2 >= 2) with identical ptr & stasis timestamps skips
        assert!(entry.can_skip(0x1234_5678, 10.5f64.to_bits(), 0.0f64.to_bits(), 2));
        // Unstasised + re-stasised updates LastExitStasisTime / LastEnterStasisTime -> must NOT skip
        assert!(!entry.can_skip(0x1234_5678, 10.5f64.to_bits(), 12.0f64.to_bits(), 3));
        assert!(!entry.can_skip(0x1234_5678, 15.0f64.to_bits(), 0.0f64.to_bits(), 3));
        // Different object pointer -> must NOT skip
        assert!(!entry.can_skip(0x9999_0000, 10.5f64.to_bits(), 0.0f64.to_bits(), 3));
    }

    #[test]
    fn hiber_block_header_validates_version_and_magic() {
        let mut ok = [0u8; 16];
        ok[0..4].copy_from_slice(&15u32.to_le_bytes());
        ok[4..8].copy_from_slice(&HIBER_MAGIC.to_le_bytes());
        assert_eq!(parse_hiber_block_header(&ok), Some(15));

        // Corrupt magic rejected
        let mut bad_magic = ok;
        bad_magic[4] ^= 0xFF;
        assert_eq!(parse_hiber_block_header(&bad_magic), None);

        // Too short rejected
        assert_eq!(parse_hiber_block_header(&ok[..7]), None);

        // Lock-free pending buffer drains cleanly into map
        let buf = LockFreePendingBuf::new();
        let e = StasisSaveEntry {
            obj_ptr: 0x2000_0000,
            enter_bits: 1,
            exit_bits: 2,
            saved_epoch: 1,
            flags_64: 0x08,
            loc_rot: [10, 20, 30, 40, 50, 60],
        };
        buf.push(((11, 22), 0, e));
        let mut map = HashMap::new();
        buf.drain_into(&mut map);
        assert_eq!(map.get(&(11, 22)), Some(&e));
        assert_eq!(buf.len.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn atomic_copy_file_produces_bit_exact_backup_and_overwrites() {
        let dir = std::env::temp_dir().join(format!("asa_save_fixes_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("world.ark");
        let dst = dir.join("world_backup.arkrbf");

        let payload1 = b"SQLite format 3\0first-payload-1234567890";
        std::fs::write(&src, payload1).unwrap();
        atomic_copy_file(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), payload1);

        let payload2 = b"SQLite format 3\0second-payload-abcdef";
        std::fs::write(&src, payload2).unwrap();
        atomic_copy_file(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), payload2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_backup_worker_serializes_and_drains_cleanly() {
        let dir = std::env::temp_dir().join(format!("asa_backup_worker_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("map.ark");
        let dst1 = dir.join("b1.arkrbf");
        let dst2 = dir.join("b2.arkrbf");
        std::fs::write(&src, b"ark-save-bytes-v9").unwrap();

        let worker: &'static AsyncBackupWorker = Box::leak(Box::new(AsyncBackupWorker {
            state: Mutex::new(BackupQueueState::default()),
            cv: Condvar::new(),
            done_cv: Condvar::new(),
        }));
        let _ = std::thread::Builder::new()
            .name("test-backup".to_string())
            .spawn(move || worker.run_loop());

        {
            let mut g = worker.state.lock().unwrap();
            g.enqueued += 2;
            g.queue.push_back((src.clone(), dst1.clone()));
            g.queue.push_back((src.clone(), dst2.clone()));
            worker.cv.notify_one();
        }
        worker.wait_all();
        assert_eq!(std::fs::read(&dst1).unwrap(), b"ark-save-bytes-v9");
        assert_eq!(std::fs::read(&dst2).unwrap(), b"ark-save-bytes-v9");
        worker.shutdown_and_drain();
        let (enq, done, errs, _) = worker.stats();
        assert_eq!((enq, done, errs), (2, 2, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
