// shadow.rs — Versioned atomic shadow copies (`<name>.active.<pid>.<gen>.<ext>`) and stale shadow cleanup.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Platform default shared library extension without leading dot.
pub fn default_lib_ext() -> &'static str {
    #[cfg(windows)]
    {
        "dll"
    }
    #[cfg(target_os = "macos")]
    {
        "dylib"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "so"
    }
}

/// Deterministic versioned shadow filename: `<stem>.active.<pid>.<gen>.<ext>`.
pub fn shadow_filename(stem: &str, pid: u32, generation: u64, ext: &str) -> String {
    format!("{stem}.active.{pid}.{generation}.{ext}")
}

/// Checks whether a filename matches `<stem>.active.<pid>.<gen>.<ext>` (or a leftover `.tmp` file for it).
pub fn is_shadow_for_stem(file_name: &str, stem: &str, ext: &str) -> bool {
    let prefix = format!("{stem}.active.");
    if !file_name.starts_with(&prefix) {
        return false;
    }
    let suffix = format!(".{ext}");
    let tmp_suffix = format!(".{ext}.tmp");
    let rest = if let Some(r) = file_name.strip_suffix(&suffix) {
        r
    } else if let Some(r) = file_name.strip_suffix(&tmp_suffix) {
        r
    } else {
        return false;
    };
    let tail = &rest[prefix.len()..];
    let mut parts = tail.split('.');
    let Some(pid_s) = parts.next() else {
        return false;
    };
    let Some(gen_s) = parts.next() else {
        return false;
    };
    parts.next().is_none() && pid_s.parse::<u32>().is_ok() && gen_s.parse::<u64>().is_ok()
}

/// Atomically writes already-verified payload bytes to `<shadow_dir>/<stem>.active.<pid>.<gen>.<ext>`.
pub fn write_atomic_shadow(
    shadow_dir: &Path,
    stem: &str,
    pid: u32,
    generation: u64,
    ext: &str,
    verified_bytes: &[u8],
) -> io::Result<PathBuf> {
    fs::create_dir_all(shadow_dir)?;
    let final_name = shadow_filename(stem, pid, generation, ext);
    let final_path = shadow_dir.join(&final_name);
    let tmp_path = shadow_dir.join(format!("{final_name}.tmp"));

    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(verified_bytes)?;
        f.sync_all()?;
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&tmp_path, &final_path)?;
    Ok(final_path)
}

/// Summary returned by [`cleanup_stale_shadows`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub removed: Vec<PathBuf>,
    pub skipped_locked: Vec<PathBuf>,
}

/// Deletes stale shadow files matching `<stem>.active.<pid>.<gen>.<ext>` (and `.tmp`)
/// except any paths explicitly listed in `keep_paths`.
///
/// Locked files (e.g. still mapped by another live process) are silently recorded in
/// `skipped_locked` instead of failing startup or reload.
pub fn cleanup_stale_shadows(
    shadow_dir: &Path,
    stem: &str,
    ext: &str,
    keep_paths: &[&Path],
) -> io::Result<CleanupReport> {
    let mut report = CleanupReport::default();
    if !shadow_dir.exists() {
        return Ok(report);
    }

    for entry in fs::read_dir(shadow_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_shadow_for_stem(name, stem, ext) {
            continue;
        }
        if keep_paths.iter().any(|k| *k == path.as_path()) {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => report.removed.push(path),
            Err(_) => report.skipped_locked.push(path),
        }
    }

    Ok(report)
}
