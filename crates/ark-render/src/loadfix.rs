//! Map-load speedups for `ShooterGame.exe` (both PC and Wine on the VPS):
//!
//! 1. `ULinkerLoad::CreateExport`: swaps `GObjLoaded.AddUnique` -> `Emplace` (eliminates
//!    O(N²) 212 s first-join freeze; `-noarkloadfix` disables all load fixes).
//! 2. `TCString<wchar_t>::Stristr`: folds ASCII inline instead of calling CRT `towupper`
//!    through the IAT for every character (15–24% of game thread during map load;
//!    `-noarkstristrfix` disables).
//! 3. `FWindowsPlatformFile` directory index: indexes read-only game asset folders
//!    (`\seekfreecontent\`, `\content\`) via one `FindFirstFileW` per directory so the
//!    ~280,866 `FileExists` checks per map load (202,440 for missing files — especially
//!    brutal under Wine on Linux ext4 where every missing file triggers a case-insensitive
//!    `opendir`+`readdir` scan over `wineserver`) become ~40 ns hash lookups. Any write,
//!    delete, rename, or mkdir on `FWindowsPlatformFile`, plus mod installs/mounts,
//!    invalidates the index (`-noarkfileindex` disables).
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{OnceLock, RwLock};

use crate::call_sites::{Add, adds_to};

const SYM_CREATE_EXPORT: &str = "?CreateExport@ULinkerLoad@@AEAAPEAVUObject@@H@Z";
const SYM_OBJ_LOADED: &str = "?GObjLoaded@@3V?$TArray@PEAVUObject@@V?$TSizedDefaultAllocator@$0CA@@@@@A";

pub fn install() {
    if crate::has_switch("-noarkloadfix") {
        return;
    }
    if !crate::has_switch("-noarkstristrfix") {
        install_stristr();
    }
    if !crate::has_switch("-noarkfileindex") {
        install_file_index();
    }
    install_create_export();
}

fn install_create_export() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(f), Some(list)) = (s.rva(SYM_CREATE_EXPORT), s.rva(SYM_OBJ_LOADED)) else {
        crate::log("loadfix: CreateExport or GObjLoaded not in the PDB");
        return;
    };
    let start = base + f as usize;
    // The function's end: the next symbol after it.
    let len = s.iter().map(|(_, r)| r).filter(|&r| r > f).min().map_or(0x1000, |r| (r - f) as usize).min(0x4000);
    let code = unsafe { std::slice::from_raw_parts(start as *const u8, len) };
    let adds = adds_to(code, start, base + list as usize);
    let name = |target: usize| s.iter().find(|(_, r)| base + *r as usize == target).map(|(n, _)| n.to_string()).unwrap_or_default();
    let unique: Vec<&Add> = adds.iter().filter(|a| name(a.target).contains("AddUniqueImpl")).collect();
    let Some(emplace) = adds.iter().map(|a| a.target).find(|&t| name(t).contains("Emplace")) else {
        crate::log(&format!("loadfix: no plain add to GObjLoaded in CreateExport ({} adds); left as is", adds.len()));
        return;
    };
    let [site] = unique[..] else {
        crate::log(&format!("loadfix: {} AddUnique calls to GObjLoaded in CreateExport, expected 1; left as is", unique.len()));
        return;
    };
    let call = start + site.at;
    let rel = (emplace as isize - (call + 5) as isize) as i32;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old = 0;
    unsafe {
        if VirtualProtect((call + 1) as *const c_void, 4, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            crate::log("loadfix: VirtualProtect failed");
            return;
        }
        std::ptr::write_unaligned((call + 1) as *mut i32, rel);
        VirtualProtect((call + 1) as *const c_void, 4, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), (call + 1) as *const c_void, 4);
    }
    crate::log("loadfix: CreateExport adds to GObjLoaded without searching it");
}

// ---------------------------------------------------------------------------
// 2. Inline ASCII TCString<wchar_t>::Stristr
// ---------------------------------------------------------------------------

const SYM_STRISTR: &str = "?Stristr@?$TCString@_W@@SAPEB_WPEB_W0@Z";
static TOWUPPER: AtomicUsize = AtomicUsize::new(0);
static WCSNICMP: AtomicUsize = AtomicUsize::new(0);

type Towupper = unsafe extern "C" fn(u16) -> u16;
type Wcsnicmp = unsafe extern "C" fn(*const u16, *const u16, usize) -> i32;

#[inline]
fn upper(c: u16) -> u16 {
    if c < 128 {
        if (b'a' as u16..=b'z' as u16).contains(&c) { c - 32 } else { c }
    } else {
        unsafe { std::mem::transmute::<usize, Towupper>(TOWUPPER.load(Relaxed))(c) }
    }
}

unsafe fn nicmp(a: *const u16, b: *const u16, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
        if x >= 128 || y >= 128 {
            return unsafe { std::mem::transmute::<usize, Wcsnicmp>(WCSNICMP.load(Relaxed))(a.add(i), b.add(i), n - i) };
        }
        if upper(x) != upper(y) {
            return 1;
        }
        if x == 0 {
            return 0;
        }
    }
    0
}

unsafe extern "system" fn stristr(s: *const u16, find: *const u16) -> *const u16 {
    if s.is_null() {
        return std::ptr::null();
    }
    let first = upper(unsafe { *find });
    if first == 0 {
        return std::ptr::null();
    }
    let mut rest = 0;
    while unsafe { *find.add(rest + 1) } != 0 {
        rest += 1;
    }
    let mut p = s;
    loop {
        let c = unsafe { *p };
        if c == 0 {
            return std::ptr::null();
        }
        if upper(c) == first && unsafe { nicmp(p.add(1), find.add(1), rest) } == 0 {
            return p;
        }
        p = unsafe { p.add(1) };
    }
}

fn install_stristr() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |n: &str| s.rva(n).map(|r| base + r as usize);
    let (Some(f), Some(iat_up), Some(iat_cmp)) = (at(SYM_STRISTR), at("__imp_towupper"), at("__imp__wcsnicmp")) else {
        crate::log("loadfix: Stristr or its CRT imports not in the PDB");
        return;
    };
    let rva = (f - base) as u32;
    let len = s.iter().map(|(_, r)| r).filter(|&r| r > rva).min().map_or(0, |r| (r - rva) as usize).min(0x400);
    let code = unsafe { std::slice::from_raw_parts(f as *const u8, len) };
    let calls: Vec<usize> = (0..len.saturating_sub(6))
        .filter(|&i| code[i] == 0xFF && code[i + 1] == 0x15)
        .map(|i| (f + i + 6).wrapping_add_signed(i32::from_le_bytes(code[i + 2..i + 6].try_into().unwrap()) as isize))
        .collect();
    let (ups, cmps) = (calls.iter().filter(|&&a| a == iat_up).count(), calls.iter().filter(|&&a| a == iat_cmp).count());
    if len < 14 || ups != 2 || cmps != 1 || calls.len() != 3 {
        crate::log(&format!("loadfix: Stristr is not the expected code ({} import calls: {ups} towupper, {cmps} _wcsnicmp); left as is", calls.len()));
        return;
    }
    TOWUPPER.store(unsafe { *(iat_up as *const usize) }, Relaxed);
    WCSNICMP.store(unsafe { *(iat_cmp as *const usize) }, Relaxed);
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old = 0;
    unsafe {
        if VirtualProtect(f as *const c_void, 14, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            crate::log("loadfix: VirtualProtect failed on Stristr");
            return;
        }
        let dst = f as *mut u8;
        *dst = 0xFF;
        *dst.add(1) = 0x25;
        std::ptr::write_unaligned(dst.add(2) as *mut u32, 0);
        std::ptr::write_unaligned(dst.add(6) as *mut u64, stristr as *const () as u64);
        VirtualProtect(f as *const c_void, 14, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), f as *const c_void, 14);
    }
    crate::log("loadfix: Stristr folds ASCII itself instead of calling towupper per character");
}

// ---------------------------------------------------------------------------
// 3. FWindowsPlatformFile Directory Index for Content / SeekFreeContent
// ---------------------------------------------------------------------------

type PathBoolFn = unsafe extern "system" fn(*mut c_void, *const u16) -> bool;
type MoveFileFn = unsafe extern "system" fn(*mut c_void, *const u16, *const u16) -> bool;
type OpenWriteFn = unsafe extern "system" fn(*mut c_void, *const u16, bool, bool) -> *mut c_void;

static ORIG_FILE_EXISTS: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_DIR_EXISTS: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_DELETE_FILE: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_MOVE_FILE: OnceLock<MoveFileFn> = OnceLock::new();
static ORIG_OPEN_WRITE: OnceLock<OpenWriteFn> = OnceLock::new();
static ORIG_CREATE_DIR: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_DELETE_DIR: OnceLock<PathBoolFn> = OnceLock::new();

static BASE_DIR_LOWER: OnceLock<String> = OnceLock::new();

enum DirEntry {
    Missing,
    Present { files: HashSet<String>, dirs: HashSet<String> },
}

static DIR_INDEX: OnceLock<RwLock<HashMap<String, DirEntry>>> = OnceLock::new();
static IDX_HITS: AtomicU64 = AtomicU64::new(0);
static IDX_SCANS: AtomicU64 = AtomicU64::new(0);

fn dir_index() -> &'static RwLock<HashMap<String, DirEntry>> {
    DIR_INDEX.get_or_init(|| RwLock::new(HashMap::with_capacity(2048)))
}

/// Drops all cached directory entries (called on writes, deletes, mkdirs, and mod installs).
pub fn invalidate_file_index() {
    if let Some(lock) = DIR_INDEX.get() {
        if let Ok(mut g) = lock.write() {
            g.clear();
        }
    }
}

/// Normalizes a Windows/UE4 path (relative to `base_dir` if not drive-rooted) into
/// lowercase `\`-separated form with `.` and `..` collapsed. Returns `None` for UNC or
/// unusual paths we should pass straight through to Windows.
fn normalize_path(raw: &str, base_dir: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let is_abs = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let mut parts: Vec<String> = Vec::with_capacity(12);
    let drive: String;
    let rest: &str;
    if is_abs {
        drive = format!("{}:", (bytes[0] as char).to_ascii_lowercase());
        rest = trimmed[2..].trim_start_matches(['/', '\\']);
    } else {
        let base_bytes = base_dir.as_bytes();
        if base_bytes.len() < 2 || base_bytes[1] != b':' {
            return None;
        }
        drive = format!("{}:", (base_bytes[0] as char).to_ascii_lowercase());
        for seg in base_dir[2..].split(['/', '\\']) {
            if !seg.is_empty() && seg != "." {
                parts.push(seg.to_ascii_lowercase());
            }
        }
        rest = trimmed;
    }
    for seg in rest.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg.to_ascii_lowercase());
        }
    }
    if parts.is_empty() {
        return Some(drive);
    }
    let mut out = String::with_capacity(drive.len() + parts.iter().map(|s| s.len() + 1).sum::<usize>());
    out.push_str(&drive);
    for p in parts {
        out.push('\\');
        out.push_str(&p);
    }
    Some(out)
}

/// Only index read-only game asset trees (`\shootergame\content\`, `\shootergame\seekfreecontent\`,
/// `\engine\content\`) — never `\saved\`, `\config\`, or `\binaries\`.
fn is_indexable_asset_path(norm_lower: &str) -> bool {
    norm_lower.contains(r"\shootergame\content\")
        || norm_lower.contains(r"\shootergame\seekfreecontent\")
        || norm_lower.ends_with(r"\shootergame\seekfreecontent")
        || norm_lower.contains(r"\engine\content\")
}

/// Returns `(parent_dir, leaf_name)` for a normalized path.
fn split_parent_leaf(norm: &str) -> Option<(&str, &str)> {
    let idx = norm.rfind('\\')?;
    if idx < 2 || idx + 1 >= norm.len() {
        return None;
    }
    Some((&norm[..idx], &norm[idx + 1..]))
}

#[repr(C)]
struct Win32FindDataW {
    file_attributes: u32,
    creation_time: [u32; 2],
    last_access_time: [u32; 2],
    last_write_time: [u32; 2],
    file_size_high: u32,
    file_size_low: u32,
    reserved0: u32,
    reserved1: u32,
    file_name: [u16; 260],
    alternate_file_name: [u16; 14],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstFileW(file_name: *const u16, find_file_data: *mut Win32FindDataW) -> *mut c_void;
    fn FindNextFileW(find_file: *mut c_void, find_file_data: *mut Win32FindDataW) -> i32;
    fn FindClose(find_file: *mut c_void) -> i32;
}

/// Scans one directory with `FindFirstFileW("<dir>\\*")` to build its exact file + subdir sets.
fn scan_dir(dir: &str) -> DirEntry {
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;
    IDX_SCANS.fetch_add(1, Relaxed);
    let mut pattern: Vec<u16> = dir.encode_utf16().collect();
    pattern.push(b'\\' as u16);
    pattern.push(b'*' as u16);
    pattern.push(0);
    let mut data: Win32FindDataW = unsafe { std::mem::zeroed() };
    let h = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
    if h == INVALID_HANDLE || h.is_null() {
        return DirEntry::Missing;
    }
    let mut files = HashSet::new();
    let mut dirs = HashSet::new();
    loop {
        let len = data.file_name.iter().position(|&c| c == 0).unwrap_or(data.file_name.len());
        let name = String::from_utf16_lossy(&data.file_name[..len]).to_ascii_lowercase();
        if name != "." && name != ".." {
            if (data.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                dirs.insert(name);
            } else {
                files.insert(name);
            }
        }
        if unsafe { FindNextFileW(h, &mut data) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    DirEntry::Present { files, dirs }
}

fn wide_to_string(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let len = (0..1024).take_while(|&i| unsafe { *p.add(i) } != 0).count();
    if len == 0 || len == 1024 {
        return None;
    }
    Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) }))
}

/// Checks if `parent` or any indexable ancestor is already cached as `Missing`, or scans `parent` once.
fn lookup_indexed(norm: &str, want_dir: bool) -> Option<bool> {
    let (parent, leaf) = split_parent_leaf(norm)?;
    let map_lock = dir_index();
    {
        let map = map_lock.read().ok()?;
        if let Some(entry) = map.get(parent) {
            IDX_HITS.fetch_add(1, Relaxed);
            return Some(match entry {
                DirEntry::Missing => false,
                DirEntry::Present { files, dirs } => {
                    if want_dir { dirs.contains(leaf) } else { files.contains(leaf) }
                }
            });
        }
        // Check if an ancestor directory (e.g. `...\shootergame\seekfreecontent`) is already known missing!
        let mut cur = parent;
        while let Some((anc, _)) = split_parent_leaf(cur) {
            if !is_indexable_asset_path(cur) {
                break;
            }
            if let Some(DirEntry::Missing) = map.get(anc) {
                IDX_HITS.fetch_add(1, Relaxed);
                return Some(false);
            }
            cur = anc;
        }
    }
    // Check `...\shootergame\seekfreecontent` root once so all 100k+ missing SeekFree lookups
    // short-circuit in ~40 ns without scanning every nonexistent child path.
    if let Some(sf_pos) = parent.find(r"\shootergame\seekfreecontent") {
        let sf_root = &parent[..sf_pos + r"\shootergame\seekfreecontent".len()];
        let need_root = map_lock.read().ok().is_some_and(|m| !m.contains_key(sf_root));
        if need_root {
            let root_entry = scan_dir(sf_root);
            let is_missing = matches!(root_entry, DirEntry::Missing);
            if let Ok(mut map) = map_lock.write() {
                map.entry(sf_root.to_string()).or_insert(root_entry);
            }
            if is_missing {
                return Some(false);
            }
        }
    }
    let entry = scan_dir(parent);
    let ans = match &entry {
        DirEntry::Missing => false,
        DirEntry::Present { files, dirs } => {
            if want_dir { dirs.contains(leaf) } else { files.contains(leaf) }
        }
    };
    if let Ok(mut map) = map_lock.write() {
        map.insert(parent.to_string(), entry);
    }
    Some(ans)
}

unsafe extern "system" fn file_exists_hook(this: *mut c_void, path: *const u16) -> bool {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_to_string(path)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                if let Some(ans) = lookup_indexed(&norm, false) {
                    return ans;
                }
            }
        }
    }
    unsafe { ORIG_FILE_EXISTS.get().unwrap()(this, path) }
}

unsafe extern "system" fn dir_exists_hook(this: *mut c_void, path: *const u16) -> bool {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_to_string(path)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                if let Some(ans) = lookup_indexed(&norm, true) {
                    return ans;
                }
            }
        }
    }
    unsafe { ORIG_DIR_EXISTS.get().unwrap()(this, path) }
}

fn maybe_invalidate_path(path: *const u16) {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_to_string(path)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                invalidate_file_index();
            }
        }
    }
}

unsafe extern "system" fn delete_file_hook(this: *mut c_void, path: *const u16) -> bool {
    maybe_invalidate_path(path);
    unsafe { ORIG_DELETE_FILE.get().unwrap()(this, path) }
}

unsafe extern "system" fn move_file_hook(this: *mut c_void, to: *const u16, from: *const u16) -> bool {
    maybe_invalidate_path(to);
    maybe_invalidate_path(from);
    unsafe { ORIG_MOVE_FILE.get().unwrap()(this, to, from) }
}

unsafe extern "system" fn open_write_hook(this: *mut c_void, path: *const u16, append: bool, allow_read: bool) -> *mut c_void {
    maybe_invalidate_path(path);
    unsafe { ORIG_OPEN_WRITE.get().unwrap()(this, path, append, allow_read) }
}

unsafe extern "system" fn create_dir_hook(this: *mut c_void, path: *const u16) -> bool {
    maybe_invalidate_path(path);
    unsafe { ORIG_CREATE_DIR.get().unwrap()(this, path) }
}

unsafe extern "system" fn delete_dir_hook(this: *mut c_void, path: *const u16) -> bool {
    maybe_invalidate_path(path);
    unsafe { ORIG_DELETE_DIR.get().unwrap()(this, path) }
}

fn install_file_index() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |n: &str| s.rva(n).map(|r| base + r as usize);
    let Some(vt) = at("??_7FWindowsPlatformFile@@6B@") else {
        crate::log("loadfix: no FWindowsPlatformFile vtable for file index");
        return;
    };
    let exe_dir = crate::exe_dir().to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let _ = BASE_DIR_LOWER.set(exe_dir);
    let _ = dir_index();

    let mut patched = 0usize;
    let mut patch = |sym: &str, hook: usize, keep: &dyn Fn(usize)| {
        let Some(f) = at(sym) else { return };
        let Some(slot) = (0..64).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == f) else { return };
        keep(f);
        let entry = (vt + slot * 8) as *mut usize;
        use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
        let mut old = 0u32;
        if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } == 0 {
            return;
        }
        unsafe { *entry = hook };
        unsafe { VirtualProtect(entry as *const c_void, 8, old, &mut old) };
        patched += 1;
    };

    unsafe {
        patch("?FileExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z", file_exists_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_FILE_EXISTS.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?DirectoryExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z", dir_exists_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_DIR_EXISTS.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?DeleteFile@FWindowsPlatformFile@@UEAA_NPEB_W@Z", delete_file_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_DELETE_FILE.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?MoveFile@FWindowsPlatformFile@@UEAA_NPEB_W0@Z", move_file_hook as MoveFileFn as usize, &|f| {
            let _ = ORIG_MOVE_FILE.set(std::mem::transmute::<usize, MoveFileFn>(f));
        });
        patch("?OpenWrite@FWindowsPlatformFile@@UEAAPEAVIFileHandle@@PEB_W_N1@Z", open_write_hook as OpenWriteFn as usize, &|f| {
            let _ = ORIG_OPEN_WRITE.set(std::mem::transmute::<usize, OpenWriteFn>(f));
        });
        patch("?CreateDirectory@FWindowsPlatformFile@@UEAA_NPEB_W@Z", create_dir_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_CREATE_DIR.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?DeleteDirectory@FWindowsPlatformFile@@UEAA_NPEB_W@Z", delete_dir_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_DELETE_DIR.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
    }
    crate::log(&format!("loadfix: FWindowsPlatformFile directory index installed ({patched} vtable slots)"));
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn crt_upper(c: u16) -> u16 {
        char::from_u32(c as u32).map_or(c, |ch| {
            let mut u = ch.to_uppercase();
            match (u.next(), u.next()) {
                (Some(x), None) if (x as u32) < 0x10000 => x as u16,
                _ => c,
            }
        })
    }
    unsafe extern "C" fn crt_nicmp(a: *const u16, b: *const u16, n: usize) -> i32 {
        for i in 0..n {
            let (x, y) = unsafe { (crt_upper(*a.add(i)), crt_upper(*b.add(i))) };
            if x != y {
                return x as i32 - y as i32;
            }
            if x == 0 {
                return 0;
            }
        }
        0
    }

    fn reference(s: &[u16], find: &[u16]) -> Option<usize> {
        let first = unsafe { crt_upper(find[0]) };
        let rest = find.iter().position(|&c| c == 0).unwrap() as isize - 1;
        let mut i = 0;
        while s[i] != 0 {
            if unsafe { crt_upper(s[i]) } == first && unsafe { crt_nicmp(s[i + 1..].as_ptr(), find[1..].as_ptr(), rest as usize) } == 0 {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    #[test]
    fn stristr_matches_engine_reference() {
        TOWUPPER.store(crt_upper as Towupper as usize, Relaxed);
        WCSNICMP.store(crt_nicmp as Wcsnicmp as usize, Relaxed);
        let w = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let hay = ["/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.Rex_Character_BP_C", "Engine-INI:Foo", "ÄÖÜäöü/ünder", "", "aaab", ":"];
        let needles = [".", ":", "rex_c", "REX_CHARACTER_BP.", "engine-ini:", "äö", "ÜNDER", "aab", "b", "zz", "x"];
        for h in hay {
            for n in needles {
                let (hw, nw) = (w(h), w(n));
                let got = unsafe { stristr(hw.as_ptr(), nw.as_ptr()) };
                let got = (!got.is_null()).then(|| unsafe { got.offset_from(hw.as_ptr()) } as usize);
                assert_eq!(got, reference(&hw, &nw), "{h:?} / {n:?}");
            }
        }
        let empty = w("");
        assert!(unsafe { stristr(w("abc").as_ptr(), empty.as_ptr()) }.is_null());
    }

    #[test]
    fn normalize_path_and_indexable_filter() {
        let base = r"z:\srv\ark\winclient\slots\1\game\shootergame\binaries\win64";
        let rel = "../../../ShooterGame/SeekFreeContent/Maps/TheIsland.umap";
        let norm = normalize_path(rel, base).unwrap();
        assert_eq!(norm, r"z:\srv\ark\winclient\slots\1\game\shootergame\seekfreecontent\maps\theisland.umap");
        assert!(is_indexable_asset_path(&norm));

        let saved = normalize_path("../../../ShooterGame/Saved/Logs/ShooterGame.log", base).unwrap();
        assert!(!is_indexable_asset_path(&saved));

        let (p, l) = split_parent_leaf(&norm).unwrap();
        assert_eq!(p, r"z:\srv\ark\winclient\slots\1\game\shootergame\seekfreecontent\maps");
        assert_eq!(l, "theisland.umap");
    }
}
