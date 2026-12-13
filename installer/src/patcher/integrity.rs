//! Per-file integrity of what OpenARK installed: the receipts record a SHA-256 (or a size for
//! hydrated Tiny core files) for every managed file. `inspect_status` turns each mismatch into an
//! `IntegrityIssue`; the GUI refuses Join on any issue ("Patch files changed") and
//! `OpenARK.exe verify` lists them with expected/actual hashes.

use crate::manifest::sha256_file;
use crate::payloads::{is_loader_state_rel_path, validate_installed_loader_state};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Which install a managed file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntegrityScope {
    /// Performance patch inside the Steam game folder (`Win64/`).
    Perf,
    /// Tiny Install folder.
    Tiny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityKind {
    Missing,
    Modified,
    /// `ark-payload/state.json` does not point at a valid signed payload bundle.
    InvalidLoaderState,
    /// The install receipt itself could not be read.
    BadReceipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityIssue {
    pub scope: IntegrityScope,
    pub kind: IntegrityKind,
    /// Receipt-relative path (empty for `BadReceipt`).
    pub rel_path: String,
    pub path: Option<PathBuf>,
    pub expected_sha256: Option<String>,
    pub actual_sha256: Option<String>,
    /// The human line shown by the GUI and in `integrity_warnings`.
    pub message: String,
}

impl IntegrityIssue {
    pub(super) fn receipt(scope: IntegrityScope, message: String) -> Self {
        IntegrityIssue {
            scope,
            kind: IntegrityKind::BadReceipt,
            rel_path: String::new(),
            path: None,
            expected_sha256: None,
            actual_sha256: None,
            message,
        }
    }
}

/// Win64 files ShooterGame.exe itself rewrites on every start (official server list download):
/// only their presence is checked. Measured 2026-12-12 on the live Tiny folder: both differed from
/// the receipt after one game run, so every Join afterwards was refused with "Patch files changed".
const GAME_REWRITES: [&str; 2] = ["officialservers.ini", "officialserverstatus.ini"];

fn rewritten_by_game(rel_path: &str) -> bool {
    let name = rel_path.rsplit(['/', '\\']).next().unwrap_or(rel_path);
    GAME_REWRITES.iter().any(|g| g.eq_ignore_ascii_case(name))
}

/// One receipt entry to check against the disk.
pub(super) struct ManagedCheck<'a> {
    pub scope: IntegrityScope,
    pub rel_path: &'a str,
    pub full: PathBuf,
    pub sha256: &'a str,
    /// `Some(bytes)`: a hydrated Tiny core file. Those are ARK's own files, which the game may
    /// rewrite while it runs, so only their presence is checked (OpenARK's own files get the hash).
    pub size_only: Option<u64>,
}

impl ManagedCheck<'_> {
    pub(super) fn run(self) -> Option<IntegrityIssue> {
        let (missing, modified) = match self.scope {
            IntegrityScope::Perf => ("Missing managed file", "Modified on disk since install"),
            IntegrityScope::Tiny => ("Missing stream file", "Modified stream file on disk"),
        };
        let issue = |kind, actual: Option<String>, message: String| IntegrityIssue {
            scope: self.scope,
            kind,
            rel_path: self.rel_path.to_string(),
            path: Some(self.full.clone()),
            expected_sha256: Some(self.sha256.to_string()).filter(|_| kind == IntegrityKind::Modified),
            actual_sha256: actual,
            message,
        };
        if !self.full.exists() {
            return Some(issue(IntegrityKind::Missing, None, format!("{missing}: {}", self.rel_path)));
        }
        if rewritten_by_game(self.rel_path) {
            return None;
        }
        if is_loader_state_rel_path(self.rel_path) {
            // `ark-loader` legitimately rewrites state.json on payload update/rollback, so its
            // install-time receipt hash is not immutable. Require instead valid loader state whose
            // active signed bundle verifies (size/hash/ABI).
            let err = validate_installed_loader_state(self.full.parent()?).err()?;
            return Some(issue(
                IntegrityKind::InvalidLoaderState,
                None,
                format!("Invalid loader state {}: {err}", self.rel_path),
            ));
        }
        if self.size_only.is_some() {
            return None;
        }
        let (actual, _) = sha256_file(&self.full).ok()?;
        (actual != self.sha256).then(|| {
            let message = format!("{modified}: {}", self.rel_path);
            issue(IntegrityKind::Modified, Some(actual), message)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_and_modified_files_keep_their_gui_messages() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("d3d11.dll");
        fn check<'a>(file: &std::path::Path, sha256: &'a str, size_only: Option<u64>) -> ManagedCheck<'a> {
            ManagedCheck {
                scope: IntegrityScope::Perf,
                rel_path: "d3d11.dll",
                full: file.to_path_buf(),
                sha256,
                size_only,
            }
        }
        let check = |sha256, size_only| check(&file, sha256, size_only);
        let missing = check("00", None).run().unwrap();
        assert_eq!((missing.kind, missing.message.as_str()), (IntegrityKind::Missing, "Missing managed file: d3d11.dll"));
        fs::write(&file, b"dev build").unwrap();
        let modified = check("00", None).run().unwrap();
        assert_eq!(modified.kind, IntegrityKind::Modified);
        assert_eq!(modified.message, "Modified on disk since install: d3d11.dll");
        assert_eq!(modified.expected_sha256.as_deref(), Some("00"));
        let actual = modified.actual_sha256.clone().unwrap();
        assert!(check(&actual, None).run().is_none());
        // Game-owned core file: present is enough, whatever its size.
        assert!(check("00", Some(9)).run().is_none());
        assert!(check("00", Some(10)).run().is_none());
    }

    #[test]
    fn files_the_game_rewrites_only_need_to_exist() {
        let dir = tempfile::tempdir().unwrap();
        let full = dir.path().join("officialservers.ini");
        let check = |size_only| ManagedCheck {
            scope: IntegrityScope::Tiny,
            rel_path: "ShooterGame/Binaries/Win64/OfficialServers.ini",
            full: full.clone(),
            sha256: "00",
            size_only,
        };
        assert_eq!(check(Some(1)).run().unwrap().kind, IntegrityKind::Missing);
        fs::write(&full, b"rewritten by ARK").unwrap();
        assert!(check(Some(1)).run().is_none());
        assert!(check(None).run().is_none());
    }
}
