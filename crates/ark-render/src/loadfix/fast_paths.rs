//! PDB-verified load-path CPU speedups (all hot-swap-restorable via `LoaderHostV1`):
//! 1. Inline ASCII `FString::EndsWith` (both `const FString&` and `const wchar_t*` overloads),
//!    replacing per-character CRT `__imp_towupper` calls with inline ASCII folding + CRT fallback.
//! 2. `UMaterialFunction::GetDependentFunctions` O(2^N) -> O(V+E) diamond-DAG dedup preserving
//!    exact post-order and UE4's own `TArray::AddUniqueImpl` allocator.
//! 3. `FAsyncPackage::FinishObjects` O(K) incremental async-flag clear replacing the quadratic
//!    `O(N_packages * N_UObjects)` `GUObjectArray` full-scan loop (with 5 asserts/object) via
//!    paired detours on `FinishObjects` + `FUObjectArray::TIterator::TIterator`.

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::ue::{FString, TArray};

// ---------------------------------------------------------------------------
// PDB-verified symbols and RIP-independent Win64 prologues (`ShooterGame.exe`)
// ---------------------------------------------------------------------------

const SYM_ENDSWITH_FSTRING: &str = "?EndsWith@FString@@QEBA_NAEBV1@W4Type@ESearchCase@@@Z";
const SYM_ENDSWITH_WSTR: &str = "?EndsWith@FString@@QEBA_NPEB_WW4Type@ESearchCase@@@Z";

// 021df510 (16B, ZERO RIP-relative):
//   mov [rsp+10h],rbx; push rsi; push rdi; push r14; sub rsp,30h; mov eax,[rdx+8]
const PROLOGUE_ENDSWITH_FSTRING: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x10, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xec, 0x30, 0x8b, 0x42, 0x08,
];

// 021df410 (15B, ZERO RIP-relative):
//   push rbx; sub rsp,20h; mov rbx,rdx; mov r9,rcx; test rdx,rdx
const PROLOGUE_ENDSWITH_WSTR: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xda, 0x4c, 0x8b, 0xc9, 0x48, 0x85, 0xd2,
];

const SYM_GET_DEP_FUNCS: &str =
    "?GetDependentFunctions@UMaterialFunction@@QEBAXAEAV?$TArray@PEAVUMaterialFunction@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
const SYM_MAT_FUNC_CALL_CLASS_BODY: &str =
    "??$GetPrivateStaticClassBody@VUMaterialExpressionMaterialFunctionCall@@@@YAXPEB_W0AEAPEAVUClass@@P6AXXZ@Z";
const SYM_TARRAY_PTR_ADD_UNIQUE: &str =
    "??$AddUniqueImpl@AEBQEAVFOutputDevice@@@?$TArray@PEAVFOutputDevice@@V?$TSizedDefaultAllocator@$0CA@@@@@AEAAHAEBQEAVFOutputDevice@@@Z";

// 02f38d00 (15B, ZERO RIP-relative):
//   mov [rsp+20h],rbx; mov [rsp+10h],rdx; push rsi; sub rsp,30h
const PROLOGUE_GET_DEP_FUNCS: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x20, 0x48, 0x89, 0x54, 0x24, 0x10, 0x56, 0x48, 0x83, 0xec, 0x30,
];

const SYM_FINISH_OBJECTS: &str =
    "?FinishObjects@FAsyncPackage@@AEAA?AW4Type@EAsyncPackageState@@XZ";
const SYM_TITERATOR_CTOR: &str = "??0TIterator@FUObjectArray@@QEAA@AEBV1@_N@Z";
const SYM_GUOBJECT_ARRAY: &str = "?GUObjectArray@@3VFUObjectArray@@A";
const SYM_GOBJ_LOADED: &str =
    "?GObjLoaded@@3V?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@A";

// 022e4d80 (15B, ZERO RIP-relative):
//   mov rax,rsp; push rbp; push rbx; push rdi; push r13; mov rbp,rsp; sub rsp,58h
const PROLOGUE_FINISH_OBJECTS: &[u8] = &[
    0x48, 0x8b, 0xc4, 0x55, 0x53, 0x57, 0x41, 0x55, 0x48, 0x8b, 0xec, 0x48, 0x83, 0xec, 0x58,
];

// 00827930 (16B, ZERO RIP-relative):
//   push rbx; sub rsp,30h; mov rbx,rcx; mov dword ptr [rcx+8],0FFFFFFFFh
const PROLOGUE_TITERATOR: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8b, 0xd9, 0xc7, 0x41, 0x08, 0xff, 0xff, 0xff, 0xff,
];

// Exact mask from `022e4de3: and dword ptr [rax+8], 77FF7FFh`
// Clears `RF_AsyncLoading (0x800) | RF_AsyncLoadingRef (0x800000)` and bits 27..31.
pub(crate) const FINISH_KEEP_FLAGS_MASK: u32 = 0x077F_F7FF;
pub(crate) const FINISH_CLEAR_FLAGS_MASK: u32 = !FINISH_KEEP_FLAGS_MASK;

// ---------------------------------------------------------------------------
// 1. Inline ASCII `FString::EndsWith` (both overloads)
// ---------------------------------------------------------------------------

/// `ESearchCase::IgnoreCase == 1`, `ESearchCase::CaseSensitive == 0`.
#[inline]
unsafe fn wide_tail_equals(mut tail: *const u16, mut suffix: *const u16, ignore_case: bool) -> bool {
    if ignore_case {
        loop {
            let a = unsafe { *tail };
            let b = unsafe { *suffix };
            if a == 0 {
                return b == 0;
            }
            if b == 0 {
                return false;
            }
            if a != b && super::fold_upper_wide(a) != super::fold_upper_wide(b) {
                return false;
            }
            tail = unsafe { tail.add(1) };
            suffix = unsafe { suffix.add(1) };
        }
    } else {
        loop {
            let a = unsafe { *tail };
            let b = unsafe { *suffix };
            if a != b {
                return false;
            }
            if a == 0 {
                return true;
            }
            tail = unsafe { tail.add(1) };
            suffix = unsafe { suffix.add(1) };
        }
    }
}

unsafe extern "system" fn endswith_fstring(
    this: *const FString,
    in_suffix: *const FString,
    search_case: i32,
) -> bool {
    if this.is_null() || in_suffix.is_null() {
        return false;
    }
    let suf_num = unsafe { (*in_suffix).num };
    if suf_num <= 1 {
        return false;
    }
    let suf_len = (suf_num - 1) as usize;
    let str_num = unsafe { (*this).num };
    let str_len = if str_num > 0 { (str_num - 1) as usize } else { 0 };
    if str_len < suf_len {
        return false;
    }
    let str_data = unsafe { (*this).data };
    let suf_data = unsafe { (*in_suffix).data };
    if str_data.is_null() || suf_data.is_null() {
        return false;
    }
    let tail = unsafe { str_data.add(str_len - suf_len) };
    unsafe { wide_tail_equals(tail, suf_data, search_case == 1) }
}

unsafe extern "system" fn endswith_wstr(
    this: *const FString,
    in_suffix: *const u16,
    search_case: i32,
) -> bool {
    if this.is_null() || in_suffix.is_null() || unsafe { *in_suffix } == 0 {
        return false;
    }
    let str_num = unsafe { (*this).num };
    let str_len = if str_num > 0 { (str_num - 1) as usize } else { 0 };
    let mut suf_len = 0usize;
    while unsafe { *in_suffix.add(suf_len) } != 0 {
        suf_len += 1;
        if suf_len > str_len {
            return false;
        }
    }
    let str_data = unsafe { (*this).data };
    if str_data.is_null() {
        return false;
    }
    let tail = unsafe { str_data.add(str_len - suf_len) };
    unsafe { wide_tail_equals(tail, in_suffix, search_case == 1) }
}

fn install_endswith() {
    if !super::init_towupper() {
        crate::log("loadfix: EndsWith skipped (__imp_towupper not in PDB)");
        return;
    }
    let mut installed = 0usize;
    if let Some(addr) = crate::ue::sym(SYM_ENDSWITH_FSTRING) {
        match unsafe {
            crate::host::hook_replace(
                addr,
                PROLOGUE_ENDSWITH_FSTRING,
                endswith_fstring as *const () as usize,
            )
        } {
            Ok(()) => installed += 1,
            Err(e) => crate::log(&format!("loadfix: EndsWith(FString) skipped ({e})")),
        }
    }
    if let Some(addr) = crate::ue::sym(SYM_ENDSWITH_WSTR) {
        match unsafe {
            crate::host::hook_replace(
                addr,
                PROLOGUE_ENDSWITH_WSTR,
                endswith_wstr as *const () as usize,
            )
        } {
            Ok(()) => installed += 1,
            Err(e) => crate::log(&format!("loadfix: EndsWith(wchar_t*) skipped ({e})")),
        }
    }
    if installed > 0 {
        crate::log(&format!(
            "loadfix: FString::EndsWith inline ASCII active ({installed}/2 overloads)"
        ));
    }
}

// ---------------------------------------------------------------------------
// 2. `UMaterialFunction::GetDependentFunctions` O(2^N) -> O(V+E) DAG Fix
// ---------------------------------------------------------------------------

type GetDepFuncsFn = unsafe extern "system" fn(*const c_void, *mut TArray<*mut c_void>);
type AddUniquePtrFn = unsafe extern "system" fn(*mut TArray<*mut c_void>, *const *mut c_void) -> i32;

static ORIG_GET_DEP_FUNCS: AtomicUsize = AtomicUsize::new(0);
static MAT_FUNC_CALL_CLASS_SLOT: AtomicUsize = AtomicUsize::new(0);
static TARRAY_ADD_UNIQUE_FN: AtomicUsize = AtomicUsize::new(0);

// PDB-verified field offsets:
//   UMaterialFunction::FunctionExpressions (+0x70, TArray<UMaterialExpression*>)
//   UObjectBase::Class (+0x10, UClass*), UStruct::SuperStruct (+0x30, UStruct*)
//   UMaterialExpressionMaterialFunctionCall::MaterialFunction (+0x78, UMaterialFunction*)
const UMATFUNC_EXPRESSIONS_OFF: usize = 0x70;
const UOBJ_CLASS_OFF: usize = 0x10;
const USTRUCT_SUPER_OFF: usize = 0x30;
const UMATCALL_FUNCTION_OFF: usize = 0x78;

/// Zero-alloc visited/in-progress set for `<= 64` pointers, promoting cleanly to `HashSet` above 64.
pub(crate) struct SmallPtrSet {
    inline: [usize; 64],
    len: usize,
    overflow: Option<HashSet<usize>>,
}

impl SmallPtrSet {
    pub(crate) fn new() -> Self {
        Self { inline: [0; 64], len: 0, overflow: None }
    }

    #[inline]
    pub(crate) fn insert(&mut self, ptr: usize) -> bool {
        if let Some(ref mut set) = self.overflow {
            return set.insert(ptr);
        }
        if self.inline[..self.len].contains(&ptr) {
            return false;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = ptr;
            self.len += 1;
            return true;
        }
        let mut set = HashSet::with_capacity(128);
        for &p in &self.inline {
            set.insert(p);
        }
        let inserted = set.insert(ptr);
        self.overflow = Some(set);
        inserted
    }
}

#[inline]
unsafe fn is_subclass_of(expr: *const u8, target_class: *const u8) -> bool {
    let mut cls = unsafe { *(expr.add(UOBJ_CLASS_OFF) as *const *const u8) };
    while !cls.is_null() {
        if cls == target_class {
            return true;
        }
        cls = unsafe { *(cls.add(USTRUCT_SUPER_OFF) as *const *const u8) };
    }
    false
}

/// Core DAG traversal parameterized over the output-append closure so offline unit tests can
/// prove O(V+E) complexity and exact post-order parity without `GMalloc`.
pub(crate) unsafe fn collect_dependent_functions_dag<F>(
    root: *const c_void,
    target_class: *const u8,
    visited: &mut SmallPtrSet,
    mut emit_unique: F,
) where
    F: FnMut(*mut c_void),
{
    // Mark root as seen-in-progress so even a malformed self-cycle cannot recurse infinitely.
    visited.insert(root as usize);

    unsafe fn walk<F: FnMut(*mut c_void)>(
        node: *const c_void,
        target_class: *const u8,
        visited: &mut SmallPtrSet,
        emit_unique: &mut F,
    ) {
        let base = node as *const u8;
        let exprs_data = unsafe { *(base.add(UMATFUNC_EXPRESSIONS_OFF) as *const *const *const u8) };
        let exprs_num = unsafe { *(base.add(UMATFUNC_EXPRESSIONS_OFF + 8) as *const i32) };
        if exprs_data.is_null() || exprs_num <= 0 {
            return;
        }
        for i in 0..(exprs_num as usize) {
            let expr = unsafe { *exprs_data.add(i) };
            if expr.is_null() || !unsafe { is_subclass_of(expr, target_class) } {
                continue;
            }
            let child = unsafe { *(expr.add(UMATCALL_FUNCTION_OFF) as *const *mut c_void) };
            if child.is_null() {
                continue;
            }
            if !visited.insert(child as usize) {
                continue;
            }
            unsafe { walk(child as *const c_void, target_class, visited, emit_unique) };
            emit_unique(child);
        }
    }

    unsafe { walk(root, target_class, visited, &mut emit_unique) };
}

unsafe extern "system" fn get_dependent_functions_hook(
    this: *const c_void,
    dependent_functions: *mut TArray<*mut c_void>,
) {
    if this.is_null() || dependent_functions.is_null() {
        return;
    }
    let slot_addr = MAT_FUNC_CALL_CLASS_SLOT.load(Ordering::Acquire);
    let add_unique_addr = TARRAY_ADD_UNIQUE_FN.load(Ordering::Acquire);
    let target_class = if slot_addr != 0 {
        unsafe { *(slot_addr as *const *const u8) }
    } else {
        std::ptr::null()
    };
    if target_class.is_null() || add_unique_addr == 0 {
        let orig_addr = ORIG_GET_DEP_FUNCS.load(Ordering::Acquire);
        if orig_addr != 0 {
            let orig: GetDepFuncsFn = unsafe { core::mem::transmute(orig_addr) };
            unsafe { orig(this, dependent_functions) };
        }
        return;
    }

    let add_unique: AddUniquePtrFn = unsafe { core::mem::transmute(add_unique_addr) };
    // Snapshot existing entries BEFORE calling `add_unique` so no borrow aliases reallocation.
    let mut visited = SmallPtrSet::new();
    unsafe {
        let arr = &*dependent_functions;
        if !arr.data.is_null() && arr.num > 0 {
            for i in 0..(arr.num as usize) {
                let p = *arr.data.add(i);
                if !p.is_null() {
                    visited.insert(p as usize);
                }
            }
        }
    }
    unsafe {
        collect_dependent_functions_dag(this, target_class, &mut visited, |mf| {
            let ptr = mf;
            add_unique(dependent_functions, &ptr);
        });
    }
}

fn install_get_dependent_functions() {
    let (Some(addr), Some(body_addr), Some(add_unique_addr)) = (
        crate::ue::sym(SYM_GET_DEP_FUNCS),
        crate::ue::sym(SYM_MAT_FUNC_CALL_CLASS_BODY),
        crate::ue::sym(SYM_TARRAY_PTR_ADD_UNIQUE),
    ) else {
        crate::log("loadfix: GetDependentFunctions skipped (required PDB symbols missing)");
        return;
    };
    let code = unsafe { std::slice::from_raw_parts(addr as *const u8, 0xe0) };
    // Verify `02f38d80: cmp qword ptr [rip + disp32], 0` (48 83 3d <i32> 00)
    if code[0x80..0x83] != [0x48, 0x83, 0x3d] || code[0x87] != 0x00 {
        crate::log("loadfix: GetDependentFunctions StaticClass check pattern mismatch; skipped");
        return;
    }
    let disp = i32::from_le_bytes(code[0x83..0x87].try_into().unwrap());
    let class_slot = (addr + 0x88).wrapping_add_signed(disp as isize);

    // Verify `02f38d91: call GetPrivateStaticClassBody<UMaterialExpressionMaterialFunctionCall>`
    if code[0x91] != 0xe8 {
        crate::log("loadfix: GetDependentFunctions StaticClass call opcode mismatch; skipped");
        return;
    }
    let rel_body = i32::from_le_bytes(code[0x92..0x96].try_into().unwrap());
    if (addr + 0x96).wrapping_add_signed(rel_body as isize) != body_addr {
        crate::log("loadfix: GetDependentFunctions StaticClass call target mismatch; skipped");
        return;
    }

    // Verify `02f38dd0: call TArray::AddUniqueImpl`
    if code[0xd0] != 0xe8 {
        crate::log("loadfix: GetDependentFunctions AddUniqueImpl opcode mismatch; skipped");
        return;
    }
    let rel_add = i32::from_le_bytes(code[0xd1..0xd5].try_into().unwrap());
    if (addr + 0xd5).wrapping_add_signed(rel_add as isize) != add_unique_addr {
        crate::log("loadfix: GetDependentFunctions AddUniqueImpl target mismatch; skipped");
        return;
    }

    MAT_FUNC_CALL_CLASS_SLOT.store(class_slot, Ordering::Release);
    TARRAY_ADD_UNIQUE_FN.store(add_unique_addr, Ordering::Release);
    match unsafe {
        crate::host::hook_detour(
            addr,
            PROLOGUE_GET_DEP_FUNCS,
            get_dependent_functions_hook as *const () as usize,
            &ORIG_GET_DEP_FUNCS,
        )
    } {
        Ok(_) => crate::log("loadfix: UMaterialFunction::GetDependentFunctions O(V+E) DAG fix active"),
        Err(e) => crate::log(&format!("loadfix: GetDependentFunctions detour skipped ({e})")),
    }
}

// ---------------------------------------------------------------------------
// 3. `FAsyncPackage::FinishObjects` O(K) Incremental Async-Flag Clear
// ---------------------------------------------------------------------------

type FinishObjectsFn = unsafe extern "system" fn(*mut c_void) -> i32;
type TIteratorCtorFn = unsafe extern "system" fn(*mut c_void, *const c_void, bool) -> *mut c_void;

static ORIG_FINISH_OBJECTS: AtomicUsize = AtomicUsize::new(0);
static ORIG_TITERATOR: AtomicUsize = AtomicUsize::new(0);
static GUOBJECT_ARRAY_ADDR: AtomicUsize = AtomicUsize::new(0);
static GOBJ_LOADED_ADDR: AtomicUsize = AtomicUsize::new(0);
static FINISH_INCREMENTAL_COUNT: AtomicU64 = AtomicU64::new(0);
static FINISH_FULL_SWEEP_COUNT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn finish_sweep_counts() -> (u64, u64) {
    (
        FINISH_INCREMENTAL_COUNT.load(Ordering::Relaxed),
        FINISH_FULL_SWEEP_COUNT.load(Ordering::Relaxed),
    )
}

thread_local! {
    static SKIP_NEXT_TITERATOR: Cell<bool> = const { Cell::new(false) };
}

struct SkipGuard;

impl Drop for SkipGuard {
    fn drop(&mut self) {
        SKIP_NEXT_TITERATOR.with(|c| c.set(false));
    }
}

#[derive(Default)]
pub(crate) struct FinishSweepState {
    pub initialized: bool,
    pub last_num_elements: i32,
    pub last_avail_head: usize,
}

static FINISH_STATE: Mutex<FinishSweepState> = Mutex::new(FinishSweepState {
    initialized: false,
    last_num_elements: 0,
    last_avail_head: 0,
});

#[inline]
unsafe fn clear_async_flags_obj(obj: *mut u8) {
    if (obj as usize) < 0x10000 {
        return;
    }
    let flags_ptr = unsafe { obj.add(0x08) as *mut u32 };
    let flags = unsafe { *flags_ptr };
    if (flags & FINISH_CLEAR_FLAGS_MASK) != 0 {
        unsafe { *flags_ptr = flags & FINISH_KEEP_FLAGS_MASK };
    }
}

#[inline]
unsafe fn clear_async_flags_obj_tarray(tarray_ptr: *const u8) {
    if (tarray_ptr as usize) < 0x10000 {
        return;
    }
    let data = unsafe { *(tarray_ptr as *const *const *mut u8) };
    let num = unsafe { *(tarray_ptr.add(8) as *const i32) };
    if (data as usize) < 0x10000 || num <= 0 {
        return;
    }
    for i in 0..(num as usize) {
        let obj = unsafe { *data.add(i) };
        unsafe { clear_async_flags_obj(obj) };
    }
}

#[inline]
unsafe fn clear_async_flags_package_linker(pkg: *const u8) {
    if (pkg as usize) < 0x10000 {
        return;
    }
    // `FAsyncPackage::Linker` at `+0x50`; `ULinker::LinkerRoot` (`UPackage*`) at `+0x68`.
    let linker = unsafe { *(pkg.add(0x50) as *const *mut u8) };
    if (linker as usize) >= 0x10000 {
        unsafe { clear_async_flags_obj(linker) };
        let root = unsafe { *(linker.add(0x68) as *const *mut u8) };
        unsafe { clear_async_flags_obj(root) };
    }
}

/// Assert-free, read-before-write sweep of `GUObjectArray` indices `[start_idx, end_idx)`.
unsafe fn sweep_guobject_range(guobj_base: usize, start_idx: i32, end_idx: i32) {
    if guobj_base == 0 || end_idx <= start_idx {
        return;
    }
    let num_chunks = unsafe { *((guobj_base + 0x2C) as *const i32) };
    let objects = unsafe { *((guobj_base + 0x10) as *const *const *const u8) };
    if (objects as usize) < 0x10000 || num_chunks <= 0 {
        return;
    }
    let mut idx = start_idx.max(0);
    while idx < end_idx {
        let chunk_idx = (idx >> 16) as usize;
        if (chunk_idx as i32) >= num_chunks {
            break;
        }
        let chunk = unsafe { *objects.add(chunk_idx) };
        let chunk_end = (((chunk_idx + 1) << 16) as i32).min(end_idx);
        if (chunk as usize) >= 0x10000 {
            let mut slot = (idx & 0xFFFF) as usize;
            let slot_end = ((chunk_end - ((chunk_idx << 16) as i32)) as usize).min(0x10000);
            while slot < slot_end {
                // `FUObjectItem` stride is 16 bytes (`+0x00: UObject*`).
                let obj = unsafe { *(chunk.add(slot * 16) as *const *mut u8) };
                if !obj.is_null() {
                    unsafe { clear_async_flags_obj(obj) };
                }
                slot += 1;
            }
        }
        idx = chunk_end;
    }
}

/// Performs the exact semantic equivalent of `FAsyncPackage::FinishObjects`'s `GUObjectArray`
/// flag-clearing loop (`022e4db6..022e4f1f`), returning `true` if the sweep ran incrementally
/// (`O(K)`) and `false` if a full assert-free read-before-write sweep was needed (first call or
/// after GC modified `ObjAvailableList`).
pub(crate) unsafe fn incremental_clear_finish_objects(
    pkg: *mut c_void,
    guobj_base: usize,
    gobj_loaded_addr: usize,
    state: &mut FinishSweepState,
) -> bool {
    // 1. Clear known package-local & async-loaded object lists (always O(K)).
    if (pkg as usize) >= 0x10000 {
        let pkg_bytes = pkg as *const u8;
        // `FAsyncPackage::ExportedObjects` at `+0x08`
        unsafe { clear_async_flags_obj_tarray(pkg_bytes.add(0x08)) };
        unsafe { clear_async_flags_package_linker(pkg_bytes) };
        // `PendingImportedPackages` (`+0x68`) & `ReferencedImports` (`+0xC8`)
        for off in [0x68usize, 0xC8usize] {
            let data = unsafe { *(pkg_bytes.add(off) as *const *const *const u8) };
            let num = unsafe { *(pkg_bytes.add(off + 8) as *const i32) };
            if (data as usize) >= 0x10000 && num > 0 {
                for i in 0..(num as usize) {
                    let dep_pkg = unsafe { *data.add(i) };
                    unsafe { clear_async_flags_package_linker(dep_pkg) };
                }
            }
        }
    }
    if gobj_loaded_addr >= 0x10000 {
        unsafe { clear_async_flags_obj_tarray(gobj_loaded_addr as *const u8) };
    }

    // 2. Sweep `GUObjectArray`: strictly `[last_num_elements, num_elements)` when no low-index
    //    slot could have been recycled via `ObjAvailableList` (`+0x30`), or a full assert-free
    //    read-before-write sweep otherwise.
    let num_elements = unsafe { *((guobj_base + 0x24) as *const i32) };
    let avail_head = unsafe { *((guobj_base + 0x30) as *const usize) };
    let can_incremental = state.initialized
        && avail_head == state.last_avail_head
        && num_elements >= state.last_num_elements;
    let start_idx = if can_incremental { state.last_num_elements } else { 0 };
    unsafe { sweep_guobject_range(guobj_base, start_idx, num_elements) };

    state.initialized = true;
    state.last_num_elements = num_elements;
    state.last_avail_head = avail_head;
    can_incremental
}

unsafe extern "system" fn finish_objects_hook(pkg: *mut c_void) -> i32 {
    let orig_addr = ORIG_FINISH_OBJECTS.load(Ordering::Acquire);
    let guobj = GUOBJECT_ARRAY_ADDR.load(Ordering::Acquire);
    let gobj_loaded = GOBJ_LOADED_ADDR.load(Ordering::Acquire);
    let titer_orig = ORIG_TITERATOR.load(Ordering::Acquire);

    let mut _guard: Option<SkipGuard> = None;
    if guobj != 0 && titer_orig != 0 {
        if let Ok(mut st) = FINISH_STATE.lock() {
            let inc = unsafe { incremental_clear_finish_objects(pkg, guobj, gobj_loaded, &mut st) };
            if inc {
                FINISH_INCREMENTAL_COUNT.fetch_add(1, Ordering::Relaxed);
            } else {
                FINISH_FULL_SWEEP_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            SKIP_NEXT_TITERATOR.with(|c| c.set(true));
            _guard = Some(SkipGuard);
        }
    }

    if orig_addr != 0 {
        let orig: FinishObjectsFn = unsafe { core::mem::transmute(orig_addr) };
        unsafe { orig(pkg) }
    } else {
        2
    }
}

unsafe extern "system" fn titerator_ctor_hook(
    it: *mut c_void,
    array: *const c_void,
    only_gc: bool,
) -> *mut c_void {
    let skip = SKIP_NEXT_TITERATOR.with(|c| c.replace(false));
    if skip && !it.is_null() {
        // Initialize `FUObjectArray::TIterator` to the exact empty/end state so
        // `FinishObjects` (`022e4dc2: mov rbx, [rbp-18h]; test rbx, rbx; je 022e4f1f`)
        // jumps cleanly past the O(N_UObjects) loop straight into `ExportedObjects.Empty()`.
        let guobj = GUOBJECT_ARRAY_ADDR.load(Ordering::Acquire);
        let base = it as *mut u8;
        unsafe {
            *(base as *mut *const c_void) = guobj as *const c_void;
            *(base.add(0x08) as *mut i32) = -1;
            *(base.add(0x10) as *mut *const c_void) = std::ptr::null();
        }
        return it;
    }
    let orig_addr = ORIG_TITERATOR.load(Ordering::Acquire);
    let orig: TIteratorCtorFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(it, array, only_gc) }
}

fn install_finish_objects() {
    let (Some(finish_addr), Some(titer_addr), Some(guobj_addr), Some(gobj_loaded_addr)) = (
        crate::ue::sym(SYM_FINISH_OBJECTS),
        crate::ue::sym(SYM_TITERATOR_CTOR),
        crate::ue::sym(SYM_GUOBJECT_ARRAY),
        crate::ue::sym(SYM_GOBJ_LOADED),
    ) else {
        crate::log("loadfix: FinishObjects skipped (required PDB symbols missing)");
        return;
    };

    // Verify `FinishObjects` calls `FUObjectArray::TIterator::TIterator` at `+0x3d` (`022e4dbd`)
    // and branches on `[rbp-18h] == NULL` (`48 8b 5d e8 48 85 db 0f 84`) immediately after.
    let fcode = unsafe { std::slice::from_raw_parts(finish_addr as *const u8, 0x58) };
    if fcode[0x3d] != 0xe8 || fcode[0x42..0x4b] != [0x48, 0x8b, 0x5d, 0xe8, 0x48, 0x85, 0xdb, 0x0f, 0x84] {
        crate::log("loadfix: FinishObjects TIterator callsite pattern mismatch; skipped");
        return;
    }
    let rel_titer = i32::from_le_bytes(fcode[0x3e..0x42].try_into().unwrap());
    if (finish_addr + 0x42).wrapping_add_signed(rel_titer as isize) != titer_addr {
        crate::log("loadfix: FinishObjects TIterator call target mismatch; skipped");
        return;
    }

    GUOBJECT_ARRAY_ADDR.store(guobj_addr, Ordering::Release);
    GOBJ_LOADED_ADDR.store(gobj_loaded_addr, Ordering::Release);

    if let Err(e) = unsafe {
        crate::host::hook_detour(
            titer_addr,
            PROLOGUE_TITERATOR,
            titerator_ctor_hook as *const () as usize,
            &ORIG_TITERATOR,
        )
    } {
        crate::log(&format!("loadfix: FinishObjects TIterator detour skipped ({e})"));
        return;
    }
    match unsafe {
        crate::host::hook_detour(
            finish_addr,
            PROLOGUE_FINISH_OBJECTS,
            finish_objects_hook as *const () as usize,
            &ORIG_FINISH_OBJECTS,
        )
    } {
        Ok(_) => crate::log("loadfix: FAsyncPackage::FinishObjects O(K) incremental flag clear active"),
        Err(e) => crate::log(&format!("loadfix: FinishObjects detour skipped ({e})")),
    }
}

pub(super) fn install() {
    if !crate::in_shootergame() {
        return;
    }
    if !crate::has_switch("-noarkendswithfix") {
        install_endswith();
    }
    if !crate::has_switch("-noarkmatfuncfix") {
        install_get_dependent_functions();
    }
    if !crate::has_switch("-noarkfinishfix") {
        install_finish_objects();
    }
}

pub(super) fn on_deactivate() {
    SKIP_NEXT_TITERATOR.with(|c| c.set(false));
    if let Ok(mut st) = FINISH_STATE.lock() {
        st.initialized = false;
        st.last_num_elements = 0;
        st.last_avail_head = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    unsafe extern "C" fn mock_towupper(c: u16) -> u16 {
        char::from_u32(c as u32).map_or(c, |ch| {
            let mut u = ch.to_uppercase();
            match (u.next(), u.next()) {
                (Some(x), None) if (x as u32) < 0x10000 => x as u16,
                _ => c,
            }
        })
    }

    #[test]
    fn endswith_both_overloads_match_ue4_semantics_including_unicode_and_edges() {
        super::super::TOWUPPER.store(mock_towupper as super::super::Towupper as usize, Relaxed);
        let mk = |s: &str| {
            let v = crate::ue::wide(s);
            let f = FString { data: v.as_ptr() as *mut u16, num: v.len() as i32, max: v.len() as i32 };
            (v, f)
        };

        let (_h1, f_path) = mk("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.uasset");
        let (_s1, f_lower) = mk(".uasset");
        let (_s2, f_upper) = mk(".UASSET");
        let (_s3, f_mixed) = mk("Rex_Character_BP.UaSsEt");
        let (_s4, f_miss) = mk(".umap");
        let (_s5, f_longer) = mk("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.uasset.extra");
        let (_s6, f_empty) = mk("");
        let (_h2, f_uni) = mk("Primal/Äöü_Mesh");
        let (_su1, f_uni_lo) = mk("äöü_mesh");
        let (_su2, f_uni_up) = mk("ÄÖÜ_MESH");
        let f_empty_str = FString::empty();

        unsafe {
            // Case-sensitive (0)
            assert!(endswith_fstring(&f_path, &f_lower, 0));
            assert!(!endswith_fstring(&f_path, &f_upper, 0));
            assert!(!endswith_fstring(&f_path, &f_mixed, 0));
            assert!(!endswith_fstring(&f_path, &f_miss, 0));

            // Case-insensitive (1)
            assert!(endswith_fstring(&f_path, &f_lower, 1));
            assert!(endswith_fstring(&f_path, &f_upper, 1));
            assert!(endswith_fstring(&f_path, &f_mixed, 1));
            assert!(!endswith_fstring(&f_path, &f_miss, 1));

            // Non-ASCII Unicode fallback via CRT towupper
            assert!(endswith_fstring(&f_uni, &f_uni_lo, 1));
            assert!(endswith_fstring(&f_uni, &f_uni_up, 1));
            assert!(!endswith_fstring(&f_uni, &f_uni_up, 0));

            // UE4 edge cases: empty suffix returns false; suffix longer than haystack returns false.
            assert!(!endswith_fstring(&f_path, &f_empty, 1));
            assert!(!endswith_fstring(&f_path, &f_empty, 0));
            assert!(!endswith_fstring(&f_path, &f_empty_str, 1));
            assert!(!endswith_fstring(&f_empty_str, &f_lower, 1));
            assert!(!endswith_fstring(&f_path, &f_longer, 1));
            assert!(!endswith_fstring(std::ptr::null(), &f_lower, 1));
            assert!(!endswith_fstring(&f_path, std::ptr::null(), 1));

            // Exact match (str_len == suf_len)
            assert!(endswith_fstring(&f_path, &f_path, 0));
            assert!(endswith_fstring(&f_path, &f_path, 1));

            // `const wchar_t*` overload parity
            assert!(endswith_wstr(&f_path, _s1.as_ptr(), 0));
            assert!(!endswith_wstr(&f_path, _s2.as_ptr(), 0));
            assert!(endswith_wstr(&f_path, _s2.as_ptr(), 1));
            assert!(endswith_wstr(&f_path, _s3.as_ptr(), 1));
            assert!(endswith_wstr(&f_uni, _su1.as_ptr(), 1));
            assert!(endswith_wstr(&f_uni, _su2.as_ptr(), 1));
            assert!(!endswith_wstr(&f_uni, _su2.as_ptr(), 0));
            assert!(!endswith_wstr(&f_path, _s5.as_ptr(), 1));
            assert!(!endswith_wstr(&f_path, _s6.as_ptr(), 1));
            assert!(!endswith_wstr(&f_path, std::ptr::null(), 1));
        }
    }

    #[test]
    fn get_dependent_functions_turns_exponential_diamond_dag_into_linear_post_order() {
        // Build a 30-layer diamond DAG: root -> (L0_a, L0_b) -> (L1_a, L1_b) -> ... -> L29 -> leaf.
        // Stock UE4 recurses 2^30 (~1 billion) times! Our DAG fix visits each node exactly once.
        #[repr(C)]
        #[allow(dead_code)]
        struct FakeClass {
            _pad0: [u8; USTRUCT_SUPER_OFF],
            super_struct: *const u8,
        }
        #[repr(C)]
        #[allow(dead_code)]
        struct FakeExprCall {
            _pad0: [u8; UOBJ_CLASS_OFF],
            class_ptr: *const u8,
            _pad1: [u8; UMATCALL_FUNCTION_OFF - (UOBJ_CLASS_OFF + 8)],
            mat_fn: *mut c_void,
        }
        #[repr(C)]
        #[allow(dead_code)]
        struct FakeMatFunc {
            _pad0: [u8; UMATFUNC_EXPRESSIONS_OFF],
            exprs: TArray<*const u8>,
        }

        let target_cls = FakeClass { _pad0: [0; USTRUCT_SUPER_OFF], super_struct: std::ptr::null() };
        let target_ptr = &target_cls as *const FakeClass as *const u8;
        let sub_cls = FakeClass { _pad0: [0; USTRUCT_SUPER_OFF], super_struct: target_ptr };
        let other_cls = FakeClass { _pad0: [0; USTRUCT_SUPER_OFF], super_struct: std::ptr::null() };

        // 30 layers * 2 nodes + 1 leaf + 1 root = 62 functions.
        const LAYERS: usize = 30;
        let mut funcs: Vec<Box<FakeMatFunc>> = (0..(LAYERS * 2 + 2))
            .map(|_| Box::new(FakeMatFunc { _pad0: [0; UMATFUNC_EXPRESSIONS_OFF], exprs: TArray::empty() }))
            .collect();
        let mut expr_storage: Vec<Box<FakeExprCall>> = Vec::new();
        let mut ptr_arrays: Vec<Vec<*const u8>> = Vec::new();

        let make_call = |cls: *const u8, mf: *mut c_void, store: &mut Vec<Box<FakeExprCall>>| -> *const u8 {
            store.push(Box::new(FakeExprCall {
                _pad0: [0; UOBJ_CLASS_OFF],
                class_ptr: cls,
                _pad1: [0; UMATCALL_FUNCTION_OFF - (UOBJ_CLASS_OFF + 8)],
                mat_fn: mf,
            }));
            store.last().unwrap().as_ref() as *const FakeExprCall as *const u8
        };

        let leaf_idx = LAYERS * 2 + 1;
        let leaf_ptr = funcs[leaf_idx].as_mut() as *mut FakeMatFunc as *mut c_void;

        // Wire each layer i -> layer i+1 (two edges per node -> 2^30 paths from root to leaf!).
        for layer in (0..LAYERS).rev() {
            let (child_a, child_b) = if layer + 1 == LAYERS {
                (leaf_ptr, leaf_ptr)
            } else {
                let a = funcs[1 + (layer + 1) * 2].as_mut() as *mut FakeMatFunc as *mut c_void;
                let b = funcs[1 + (layer + 1) * 2 + 1].as_mut() as *mut FakeMatFunc as *mut c_void;
                (a, b)
            };
            for side in 0..2 {
                let idx = 1 + layer * 2 + side;
                let cls = if side == 0 { target_ptr } else { &sub_cls as *const FakeClass as *const u8 };
                let e1 = make_call(cls, child_a, &mut expr_storage);
                let e2 = make_call(cls, child_b, &mut expr_storage);
                let non_call = make_call(&other_cls as *const FakeClass as *const u8, leaf_ptr, &mut expr_storage);
                ptr_arrays.push(vec![e1, non_call, e2]);
                let arr = ptr_arrays.last_mut().unwrap();
                funcs[idx].exprs = TArray { data: arr.as_mut_ptr(), num: arr.len() as i32, max: arr.len() as i32 };
            }
        }
        // Root (index 0) calls both nodes of layer 0, plus a self-cycle back to root to verify cycle safety!
        let root_ptr = funcs[0].as_mut() as *mut FakeMatFunc as *mut c_void;
        let l0_a = funcs[1].as_mut() as *mut FakeMatFunc as *mut c_void;
        let l0_b = funcs[2].as_mut() as *mut FakeMatFunc as *mut c_void;
        let r1 = make_call(target_ptr, l0_a, &mut expr_storage);
        let r2 = make_call(target_ptr, l0_b, &mut expr_storage);
        let r_self = make_call(target_ptr, root_ptr, &mut expr_storage);
        ptr_arrays.push(vec![r1, r2, r_self]);
        let rarr = ptr_arrays.last_mut().unwrap();
        funcs[0].exprs = TArray { data: rarr.as_mut_ptr(), num: rarr.len() as i32, max: rarr.len() as i32 };

        let mut collected: Vec<*mut c_void> = Vec::new();
        let mut visited = SmallPtrSet::new();
        unsafe {
            collect_dependent_functions_dag(root_ptr as *const c_void, target_ptr, &mut visited, |mf| {
                collected.push(mf);
            });
        }
        // Must contain all 61 descendants (30*2 + 1 leaf), zero duplicates, leaf FIRST (post-order)!
        assert_eq!(collected.len(), LAYERS * 2 + 1);
        assert_eq!(collected[0], leaf_ptr, "deepest dependency must be emitted first (post-order)");
        let uniq: HashSet<usize> = collected.iter().map(|&p| p as usize).collect();
        assert_eq!(uniq.len(), collected.len());
        assert!(!uniq.contains(&(root_ptr as usize)));
    }

    #[test]
    fn finish_objects_incremental_clears_async_flags_and_handles_free_list_change() {
        #[repr(C)]
        #[allow(dead_code)]
        struct FakeUObject {
            _vt: usize,
            flags: u32,
            _pad: u32,
        }
        #[repr(C)]
        #[allow(dead_code)]
        struct FakeItem {
            object: *mut u8,
            serial: i32,
            _pad: i32,
        }

        let mut o0 = FakeUObject { _vt: 0, flags: 0x0080_0801, _pad: 0 }; // RF_Public | RF_AsyncLoading | RF_AsyncLoadingRef
        let mut o1 = FakeUObject { _vt: 0, flags: 0x0000_0083, _pad: 0 }; // RF_Public | RF_Standalone | RF_RootSet
        let mut o2 = FakeUObject { _vt: 0, flags: 0x0000_0805, _pad: 0 }; // RF_Public | RF_Native | RF_AsyncLoading
        let mut o3 = FakeUObject { _vt: 0, flags: 0x0080_0001, _pad: 0 }; // RF_Public | RF_AsyncLoadingRef

        let mut chunk = [
            FakeItem { object: &mut o0 as *mut FakeUObject as *mut u8, serial: 1, _pad: 0 },
            FakeItem { object: &mut o1 as *mut FakeUObject as *mut u8, serial: 2, _pad: 0 },
            FakeItem { object: std::ptr::null_mut(), serial: 0, _pad: 0 },
            FakeItem { object: std::ptr::null_mut(), serial: 0, _pad: 0 },
        ];
        let chunks = [chunk.as_ptr() as *const u8];
        let mut guobj = [0u64; 12];
        let gp = guobj.as_mut_ptr() as *mut u8;
        unsafe {
            *(gp.add(0x10) as *mut usize) = chunks.as_ptr() as usize;
            *(gp.add(0x24) as *mut i32) = 2; // NumElements = 2
            *(gp.add(0x2C) as *mut i32) = 1; // NumChunks = 1
            *(gp.add(0x30) as *mut usize) = 0; // ObjAvailableList = NULL
        }
        let mut state = FinishSweepState::default();

        // Call 1 (cold): runs full read-before-write sweep over 0..2.
        let inc1 = unsafe { incremental_clear_finish_objects(std::ptr::null_mut(), gp as usize, 0, &mut state) };
        assert!(!inc1);
        assert_eq!(o0.flags, 0x0000_0001);
        assert_eq!(o1.flags, 0x0000_0083);

        // Call 2: add o2 at index 2 with ObjAvailableList unchanged -> strict O(K) incremental sweep!
        chunk[2].object = &mut o2 as *mut FakeUObject as *mut u8;
        unsafe { *(gp.add(0x24) as *mut i32) = 3 };
        let inc2 = unsafe { incremental_clear_finish_objects(std::ptr::null_mut(), gp as usize, 0, &mut state) };
        assert!(inc2, "unchanged ObjAvailableList must take O(K) incremental path");
        assert_eq!(o2.flags, 0x0000_0005);

        // Call 3: simulate GC recycling slot 0 (ObjAvailableList head changes) and setting async flag on o0 + new o3.
        o0.flags |= 0x0000_0800;
        chunk[3].object = &mut o3 as *mut FakeUObject as *mut u8;
        unsafe {
            *(gp.add(0x24) as *mut i32) = 4;
            *(gp.add(0x30) as *mut usize) = 0xDEAD_BEEF;
        }
        let inc3 = unsafe { incremental_clear_finish_objects(std::ptr::null_mut(), gp as usize, 0, &mut state) };
        let _ = &chunk;
        assert!(!inc3, "changed ObjAvailableList must trigger full assert-free sweep");
        assert_eq!(o0.flags, 0x0000_0001);
        assert_eq!(o3.flags, 0x0000_0001);
    }
}
