//! Resolve `OPENARK_APP_VERSION` from a real Git release tag (`vX.Y.Z`).
//!
//! Resolution order:
//! 1. `OPENARK_RELEASE_TAG` env var (validated strict tag, panics if malformed).
//! 2. Exact Git tag on `HEAD`.
//! 3. Nearest reachable Git tag plus commit distance (`<tag>+dev.<dist>.g<sha>`).
//! 4. Highest canonical `v*` tag anywhere (`<tag>+dev.g<sha>`).
//! 5. `v0.0.0-dev+g<sha>` when `HEAD` exists, else `v0.0.0-preview`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn is_strict_tag(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('v') else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    parts.iter().all(|part| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part.len() == 1 || !part.starts_with('0'))
    })
}

fn parse_tag(s: &str) -> Option<(u64, u64, u64)> {
    if !is_strict_tag(s) {
        return None;
    }
    let mut nums = s[1..].split('.').map(|p| p.parse::<u64>().ok());
    let major = nums.next()??;
    let minor = nums.next()??;
    let patch = nums.next()??;
    Some((major, minor, patch))
}

fn git_output(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).current_dir(repo_root).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

fn short_sha(repo_root: &Path) -> Option<String> {
    git_output(repo_root, &["rev-parse", "--short=7", "HEAD"])
}

fn resolve_version(repo_root: &Path) -> String {
    if let Ok(raw) = std::env::var("OPENARK_RELEASE_TAG") {
        let tag = raw.trim();
        if !tag.is_empty() {
            if !is_strict_tag(tag) {
                panic!(
                    "OPENARK_RELEASE_TAG={raw:?} is not a strict vX.Y.Z release tag \
                     (expected e.g. v0.2.3: leading v, three numeric parts, no leading zeros)"
                );
            }
            return tag.to_string();
        }
    }

    if let Some(out) = git_output(
        repo_root,
        &[
            "describe",
            "--tags",
            "--exact-match",
            "--match",
            "v[0-9]*.[0-9]*.[0-9]*",
            "HEAD",
        ],
    ) {
        let tag = out.trim();
        if is_strict_tag(tag) {
            return tag.to_string();
        }
    }

    if let Some(out) = git_output(
        repo_root,
        &[
            "describe",
            "--tags",
            "--match",
            "v[0-9]*.[0-9]*.[0-9]*",
            "--long",
            "HEAD",
        ],
    ) {
        // `<tag>-<dist>-g<sha>`
        if let Some((head, sha_part)) = out.trim().rsplit_once('-') {
            if let Some((tag, dist)) = head.rsplit_once('-') {
                let sha = sha_part.strip_prefix('g').unwrap_or(sha_part);
                if is_strict_tag(tag) && !sha.is_empty() {
                    if dist == "0" {
                        return tag.to_string();
                    }
                    if !dist.is_empty() && dist.bytes().all(|b| b.is_ascii_digit()) {
                        return format!("{tag}+dev.{dist}.g{sha}");
                    }
                }
            }
        }
    }

    let sha = short_sha(repo_root).unwrap_or_default();
    if let Some(tags) = git_output(
        repo_root,
        &["tag", "--list", "v[0-9]*.[0-9]*.[0-9]*", "--sort=-v:refname"],
    ) {
        let best = tags
            .lines()
            .filter_map(|line| {
                let tag = line.trim();
                parse_tag(tag).map(|version| (version, tag.to_string()))
            })
            .max_by_key(|(version, _)| *version)
            .map(|(_, tag)| tag);
        if let Some(tag) = best {
            if sha.is_empty() {
                return tag;
            }
            return format!("{tag}+dev.g{sha}");
        }
    }
    if !sha.is_empty() {
        return format!("v0.0.0-dev+g{sha}");
    }

    "v0.0.0-preview".to_string()
}

/// Rerun when HEAD moves (new commit, checkout) or tags change. Works in plain
/// checkouts and linked worktrees: HEAD and the branch ref are resolved through
/// `git rev-parse`, tags live in the common dir shared by every worktree.
fn emit_rerun_if_changed(repo_root: &Path) {
    let abs = |p: String| {
        let p = PathBuf::from(p);
        if p.is_absolute() { p } else { repo_root.join(p) }
    };
    let Some(git_dir) = git_output(repo_root, &["rev-parse", "--git-dir"]).map(abs) else {
        return;
    };
    let common_dir = git_output(repo_root, &["rev-parse", "--git-common-dir"])
        .map(abs)
        .unwrap_or_else(|| git_dir.clone());
    // `logs/HEAD` also moves on every commit when the branch ref is packed.
    let mut watch = vec![
        git_dir.join("HEAD"),
        git_dir.join("logs/HEAD"),
        common_dir.join("packed-refs"),
        common_dir.join("refs/tags"),
    ];
    if let Some(branch_ref) = git_output(repo_root, &["symbolic-ref", "-q", "HEAD"]) {
        watch.push(common_dir.join(branch_ref));
    }
    for path in watch {
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=OPENARK_RELEASE_TAG");

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()));
    let repo_root = manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_dir.clone());
    emit_rerun_if_changed(&repo_root);
    let app_version = resolve_version(&repo_root);
    println!("cargo:rustc-env=OPENARK_APP_VERSION={app_version}");
}
