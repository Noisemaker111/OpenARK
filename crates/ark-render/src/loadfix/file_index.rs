//! FWindowsPlatformFile read-only asset directory index, OpenRead fast-miss hook, and mutation invalidation.
//!
//! Indexes read-only game asset folders (`\shootergame\seekfreecontent\`, `\shootergame\content\`,
//! `\engine\content\`) via one `FindFirstFileW` per directory so missing-file probes in
//! `FileExists`, `DirectoryExists`, and `OpenRead` resolve in ~40 ns without calling `CreateFileW`
//! (eliminating multi-ten-second menu & map-load stalls). Any write, delete, rename, mkdir, or
//! live-mod mount invalidates the index.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{OnceLock, RwLock};

use crate::ue::wide_ptr_to_string;

type PathBoolFn = unsafe extern "system" fn(*mut c_void, *const u16) -> bool;
type MoveFileFn = unsafe extern "system" fn(*mut c_void, *const u16, *const u16) -> bool;
type OpenReadFn = unsafe extern "system" fn(*mut c_void, *const u16) -> *mut c_void;
type OpenWriteFn = unsafe extern "system" fn(*mut c_void, *const u16, bool, bool) -> *mut c_void;

static ORIG_FILE_EXISTS: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_DIR_EXISTS: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_OPEN_READ: OnceLock<OpenReadFn> = OnceLock::new();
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
/// unusual paths that should pass straight through to Windows.
pub(crate) fn normalize_path(raw: &str, base_dir: &str) -> Option<String> {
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
pub(crate) fn is_indexable_asset_path(norm_lower: &str) -> bool {
    norm_lower.contains(r"\shootergame\content\")
        || norm_lower.contains(r"\shootergame\seekfreecontent\")
        || norm_lower.ends_with(r"\shootergame\seekfreecontent")
        || norm_lower.contains(r"\engine\content\")
}

/// Returns `(parent_dir, leaf_name)` for a normalized path.
pub(crate) fn split_parent_leaf(norm: &str) -> Option<(&str, &str)> {
    let idx = norm.rfind('\\')?;
    if idx < 2 || idx + 1 >= norm.len() {
        return None;
    }
    Some((&norm[..idx], &norm[idx + 1..]))
}

/// Pure fast-miss decision for `FWindowsPlatformFile::OpenRead`: returns `true` only when
/// `raw_path` resolves inside a read-only asset folder and the directory index proves the
/// file does not exist (`Some(false)`), allowing `OpenRead` to return `null_mut()` without
/// invoking `CreateFileW`.
pub(crate) fn should_fast_miss_open_read(
    raw_path: &str,
    base_dir: &str,
    lookup: impl FnOnce(&str) -> Option<bool>,
) -> bool {
    let Some(norm) = normalize_path(raw_path, base_dir) else {
        return false;
    };
    if !is_indexable_asset_path(&norm) {
        return false;
    }
    lookup(&norm) == Some(false)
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

fn scan_dir(dir: &str) -> DirEntry {
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;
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

fn lookup_indexed(norm: &str, want_dir: bool) -> Option<bool> {
    let (parent, leaf) = split_parent_leaf(norm)?;
    let map_lock = dir_index();
    {
        let map = map_lock.read().ok()?;
        if let Some(entry) = map.get(parent) {
            return Some(match entry {
                DirEntry::Missing => false,
                DirEntry::Present { files, dirs } => {
                    if want_dir { dirs.contains(leaf) } else { files.contains(leaf) }
                }
            });
        }
        let mut cur = parent;
        while let Some((anc, _)) = split_parent_leaf(cur) {
            if !is_indexable_asset_path(cur) {
                break;
            }
            if let Some(DirEntry::Missing) = map.get(anc) {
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
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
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
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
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

unsafe extern "system" fn open_read_hook(this: *mut c_void, path: *const u16) -> *mut c_void {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
        if should_fast_miss_open_read(&raw, base, |norm| lookup_indexed(norm, false)) {
            return std::ptr::null_mut();
        }
    }
    unsafe { ORIG_OPEN_READ.get().unwrap()(this, path) }
}

fn maybe_invalidate_path(path: *const u16) {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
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

pub(super) fn install() {
    let Some(vt) = crate::ue::sym("??_7FWindowsPlatformFile@@6B@") else {
        crate::log("loadfix: no FWindowsPlatformFile vtable for file index");
        return;
    };
    let exe_dir = crate::exe_dir().to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let _ = BASE_DIR_LOWER.set(exe_dir);
    let _ = dir_index();

    let mut patched = 0usize;
    let mut patch = |sym_name: &str, hook: usize, keep: &dyn Fn(usize)| {
        let Some(f) = crate::ue::sym(sym_name) else { return };
        keep(f);
        if unsafe { crate::host::hook_vtable_cached(vt, 64, f, hook) }.is_ok() {
            patched += 1;
        }
    };

    unsafe {
        patch("?FileExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z", file_exists_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_FILE_EXISTS.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?DirectoryExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z", dir_exists_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_DIR_EXISTS.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?OpenRead@FWindowsPlatformFile@@UEAAPEAVIFileHandle@@PEB_W@Z", open_read_hook as OpenReadFn as usize, &|f| {
            let _ = ORIG_OPEN_READ.set(std::mem::transmute::<usize, OpenReadFn>(f));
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

    #[test]
    fn open_read_fast_miss_skips_only_definitely_missing_indexed_assets() {
        let base = r"c:\steam\ark\shootergame\binaries\win64";

        // Missing asset in SeekFreeContent or Content -> fast-miss (skip CreateFileW).
        assert!(should_fast_miss_open_read("../../../ShooterGame/SeekFreeContent/Mods/123/Missing.uasset", base, |_| Some(false)));
        assert!(should_fast_miss_open_read("../../../ShooterGame/Content/PrimalEarth/Missing.uasset", base, |_| Some(false)));

        // Present or uncertain asset -> never fast-miss, fall through to CreateFileW.
        assert!(!should_fast_miss_open_read("../../../ShooterGame/Content/PrimalEarth/Exists.uasset", base, |_| Some(true)));
        assert!(!should_fast_miss_open_read("../../../ShooterGame/Content/PrimalEarth/Unknown.uasset", base, |_| None));

        // Non-asset paths (Saved, Config, UNC) must never query the index or fast-miss.
        let mut called = false;
        assert!(!should_fast_miss_open_read("../../../ShooterGame/Saved/Config/GameUserSettings.ini", base, |_| {
            called = true;
            Some(false)
        }));
        assert!(!should_fast_miss_open_read(r"\\fileserver\share\ShooterGame\Content\x.uasset", base, |_| {
            called = true;
            Some(false)
        }));
        assert!(!called);
    }
}
