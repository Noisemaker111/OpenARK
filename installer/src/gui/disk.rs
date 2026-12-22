//! Free disk-space checks and plain-English download error classification for OpenARK.

use std::path::Path;

/// Free bytes required before starting Small ARK (324 MB core + staging + decompression headroom).
pub const SMALL_ARK_REQUIRED_BYTES: u64 = 1_500_000_000;

/// Result of checking whether a destination drive has enough free space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LowDiskSpace {
    pub drive: String,
    pub free_bytes: u64,
    pub needed_bytes: u64,
}

/// Pure comparison against `needed_bytes` so unit tests can exercise low-space paths without filling a disk.
pub fn check_free_space_bytes(path: &Path, free_bytes: u64, needed_bytes: u64) -> Result<(), LowDiskSpace> {
    if free_bytes < needed_bytes {
        Err(LowDiskSpace {
            drive: drive_label(path),
            free_bytes,
            needed_bytes,
        })
    } else {
        Ok(())
    }
}

/// Human-readable drive label (e.g. `"C:\\"` or the folder name on non-drive paths).
pub fn drive_label(path: &Path) -> String {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        return format!("{letter}:\\");
    }
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("this drive")
        .to_string()
}

/// Query free bytes available to the current user on the volume containing `path`
/// (walking up to the nearest existing ancestor if `path` hasn't been created yet).
#[cfg(windows)]
pub fn free_bytes_at(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut cur = path;
    while !cur.exists() {
        cur = cur.parent()?;
    }
    let wide: Vec<u16> = cur.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free_avail: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_avail, &mut total, &mut total_free) };
    (ok != 0).then_some(free_avail)
}

#[cfg(not(windows))]
pub fn free_bytes_at(_path: &Path) -> Option<u64> {
    None
}

/// Check real disk space at `path` against `needed_bytes`. Returns `Ok(())` if the OS query
/// fails (never falsely blocks an install when the filesystem doesn't report free bytes).
pub fn check_free_space(path: &Path, needed_bytes: u64) -> Result<(), LowDiskSpace> {
    let Some(free) = free_bytes_at(path) else {
        return Ok(());
    };
    check_free_space_bytes(path, free, needed_bytes)
}

/// Classified reason a Small ARK download or Steam step failed, so the UI offers the exact right fix button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadFailureKind {
    NotOwned,
    NetworkLost,
    DiskFull,
    Other,
}

/// Classify a raw download / setup error string into a user-actionable failure kind.
pub fn classify_download_error(raw: &str) -> DownloadFailureKind {
    let low = raw.to_ascii_lowercase();
    if low.contains("doesn't own ark") || low.contains("does not own ark") {
        DownloadFailureKind::NotOwned
    } else if low.contains("not enough space")
        || low.contains("disk full")
        || low.contains("no space left")
        || low.contains("os error 112")
        || low.contains("there is not enough space on the disk")
    {
        DownloadFailureKind::DiskFull
    } else if low.contains("unreachable")
        || low.contains("timed out")
        || low.contains("timeout")
        || low.contains("connection reset")
        || low.contains("connection aborted")
        || low.contains("connection refused")
        || low.contains("dns")
        || low.contains("failed to lookup")
        || low.contains("no such host")
        || low.contains("network")
        || low.contains("tls")
        || low.contains("unexpected eof")
        || low.contains("broken pipe")
        || low.contains("download from steam failed")
        || low.contains("offline")
    {
        DownloadFailureKind::NetworkLost
    } else {
        DownloadFailureKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn low_disk_space_detected_with_drive_letter() {
        let p = PathBuf::from(r"C:\Users\Player\AppData\Local\OpenARK\Tiny");
        let err = check_free_space_bytes(&p, 420_000_000, SMALL_ARK_REQUIRED_BYTES).unwrap_err();
        assert_eq!(err.drive, "C:\\");
        assert_eq!(err.free_bytes, 420_000_000);
        assert_eq!(err.needed_bytes, SMALL_ARK_REQUIRED_BYTES);
        assert!(check_free_space_bytes(&p, 4_000_000_000, SMALL_ARK_REQUIRED_BYTES).is_ok());
    }

    #[test]
    fn download_errors_classify_to_right_fix_action() {
        assert_eq!(
            classify_download_error("Steam's download servers are unreachable (dns error: no such host)."),
            DownloadFailureKind::NetworkLost
        );
        assert_eq!(
            classify_download_error("Download from Steam failed: connection reset by peer"),
            DownloadFailureKind::NetworkLost
        );
        assert_eq!(
            classify_download_error("There is not enough space on the disk. (os error 112)"),
            DownloadFailureKind::DiskFull
        );
        assert_eq!(
            classify_download_error("This Steam account doesn't own ARK."),
            DownloadFailureKind::NotOwned
        );
    }

    #[test]
    fn free_bytes_at_reads_real_temp_volume() {
        let free = free_bytes_at(&std::env::temp_dir()).expect("temp volume reports free bytes");
        assert!(free > 0);
    }
}
