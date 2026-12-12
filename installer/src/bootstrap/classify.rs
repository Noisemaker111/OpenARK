use super::*;

pub(super) fn normalize_rel(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_start_matches('/').to_string()
}

pub(super) fn has_dir_prefix(lower: &str, prefix: &str) -> bool {
    lower == prefix || lower.starts_with(&format!("{prefix}/"))
}

pub(super) fn is_versioned_ase_dev_dll(leaf: &str) -> bool {
    let Some(stem) = leaf.strip_suffix(".dll") else {
        return false;
    };
    for prefix in ["payload-v", "run-v"] {
        if let Some(rest) = stem.strip_prefix(prefix) {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_patcher_or_temp_artifact(lower: &str) -> bool {
    lower.ends_with(".arktmp")
        || lower.ends_with(".ark-patcher.bak")
        || lower.ends_with("/.ark-patcher-state.json")
        || lower == ".ark-patcher-state.json"
        || lower.ends_with("/.ark-patcher-stream.json")
        || lower == ".ark-patcher-stream.json"
}

// NOTE: patcher-owned source files (temp artifacts, Win64 loader/payload leaves,
// `ark-payload/` subtree) are encoded directly in the zone walker's `FileAction::Uncounted`
// branch below; the historical `is_patcher_owned_source_file` helper was removed with the walk.

impl StreamBootstrap {
    /// Classify a relative path from an existing local Steam ASE install according to the
    /// minimal ~0.37 GiB ASE (`ark-render/tools/ase-thin-seed.ts`) core contract.
    pub fn classify_file(_game: Game, rel_path: &str) -> StreamCoreDecision {
        let norm = normalize_rel(rel_path);
        let lower = norm.to_ascii_lowercase();

        if lower.is_empty() || is_patcher_or_temp_artifact(&lower) {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(&lower, ".depotdownloader") {
            return StreamCoreDecision::SkipExcluded;
        }

        Self::classify_ase(&lower)
    }

    fn classify_ase(lower: &str) -> StreamCoreDecision {
        // 1. Dead weight & local dev/patcher artifacts (never copied).
        if lower.ends_with(".sm4") || lower.ends_with(".pdb") {
            return StreamCoreDecision::SkipExcluded;
        }
        if lower.starts_with("manifest_") && lower.ends_with(".txt") {
            return StreamCoreDecision::SkipExcluded;
        }
        if has_dir_prefix(lower, "shootergame/saved")
            || has_dir_prefix(lower, "shootergame/content/movies")
            || has_dir_prefix(lower, "shootergame/binaries/win64/battleye")
            || has_dir_prefix(lower, "shootergame/binaries/win64/ark-payload")
            || has_dir_prefix(lower, "engine/programs/crashreportclient")
            || has_dir_prefix(lower, "engine/extras")
            || lower.contains("crashreportclient")
        {
            return StreamCoreDecision::SkipExcluded;
        }
        if let Some(leaf) = lower.strip_prefix("shootergame/binaries/win64/") {
            if !leaf.contains('/')
                && (matches!(
                    leaf,
                    "shootergameserver.exe"
                        | "shootergame_be.exe"
                        | "d3d11.dll"
                        | "ark_payload.dll"
                        | "ark_symbols.bin"
                        | "ark-perf.json"
                        | "ark-stream.json"
                        | "ark-stream-manifest.json"
                        | "ark-stream.exe"
                        | "ark-render.log"
                        | "ark-render-diag.jsonl"
                ) || is_versioned_ase_dev_dll(leaf))
            {
                return StreamCoreDecision::SkipExcluded;
            }
        }

        // 2. Streamable game assets (NEVER copied — served on demand by `-arkstream`):
        //    All `.pak`s, `SeekFreeContent/`, `Content/Maps|PrimalEarth|Mods|Localization|Ogg`, `Plugins/`.
        if lower.ends_with(".pak") || lower.ends_with(".ucas") {
            return StreamCoreDecision::StreamOnDemand;
        }
        if has_dir_prefix(lower, "shootergame/seekfreecontent") || has_dir_prefix(lower, "shootergame/plugins") {
            return StreamCoreDecision::StreamOnDemand;
        }
        if has_dir_prefix(lower, "shootergame/content") {
            if lower == "shootergame/content/cookinfo.bin"
                || has_dir_prefix(lower, "shootergame/content/splash")
                || has_dir_prefix(lower, "shootergame/content/shaders")
            {
                return StreamCoreDecision::CopyCore;
            }
            return StreamCoreDecision::StreamOnDemand;
        }

        // 3. Minimal ASE core (~0.37–0.54 GiB):
        //    `ShooterGame/Binaries`, `Engine/`, `ShooterGame/Config/`, `PackageInfo.bin`,
        //    `ShooterGame/AssetRegistry.bin`, `ShooterGame/ShooterGame.uproject`.
        if has_dir_prefix(lower, "shootergame/binaries")
            || has_dir_prefix(lower, "engine")
            || has_dir_prefix(lower, "shootergame/config")
            || matches!(
                lower,
                "packageinfo.bin" | "shootergame/assetregistry.bin" | "shootergame/shootergame.uproject"
            )
        {
            return StreamCoreDecision::CopyCore;
        }

        StreamCoreDecision::SkipExcluded
    }
}

// ---------------------------------------------------------------------------
// Zone walker — the fast path used by `plan_hydration`.
//
// The historical planner recursively walked the entire install (~139k files /
// ~338 GiB ASE), building a lowercase relative-path string and re-stat-ing every
// entry, then sorting every directory. The zone walker below produces the exact
// same `HydrationPlan` (core set, core bytes, and both skipped counters) but:
// - descends only into semantically distinct zones and decides each directory
//   transition from its single component name (no full-rel-path strings),
// - never builds a rel path for non-core files,
// - streams directory entries (no collect + sort per directory; the core list
//   is sorted once at the end exactly as before),
// - prunes `.depotdownloader/` (root) and `ShooterGame/Binaries/Win64/ark-payload/`
//   without descending: the old walk descended into `ark-payload/` only to count
//   zero files (every file there is patcher-owned => uncounted), so pruning it
//   preserves the audit counters exactly.
// Equivalence is proven against a brute-force oracle in `tests/tiny_speed.rs`
// (synthetic tree) and against the historical real-install totals (see that
// test's bench output: same core/streamable/excluded counts and bytes).
// ---------------------------------------------------------------------------

/// Semantic zone of a directory during the hydration walk. Zones encode the
/// `classify_ase` directory-prefix rules so file decisions need only the
/// filename plus the zone. `Core` covers Engine/ShooterGame-Binaries(non-Win64)/
/// ShooterGame-Config/Content-Splash/Content-Shaders subtrees.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Zone {
    Root,
    Engine,
    Shooter,
    Binaries,
    Win64,
    Content,
    Core,
    Stream,
    Excluded,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileAction {
    Core,
    Stream,
    Excluded,
    /// Patcher-owned source file: SkipExcluded and NOT counted (historical walk semantics).
    Uncounted,
}

fn ends_with_ci(s: &str, suffix: &str) -> bool {
    let (s, suffix) = (s.as_bytes(), suffix.as_bytes());
    s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    let (s, prefix) = (s.as_bytes(), prefix.as_bytes());
    s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn contains_ci(s: &str, needle: &str) -> bool {
    let (s, needle) = (s.as_bytes(), needle.as_bytes());
    !needle.is_empty() && s.len() >= needle.len() && s.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Filename-level temp/patcher artifacts (uncounted), mirroring
/// `is_patcher_or_temp_artifact` applied to the full rel path.
fn is_temp_artifact_name(name: &str) -> bool {
    ends_with_ci(name, ".arktmp")
        || ends_with_ci(name, ".ark-patcher.bak")
        || name.eq_ignore_ascii_case(".ark-patcher-state.json")
        || name.eq_ignore_ascii_case(".ark-patcher-stream.json")
}

/// Directory transition for child dir `name` under `zone`; `None` = prune without descending.
fn zone_transition(zone: Zone, name: &str) -> Option<Zone> {
    // Root-level `.depotdownloader` was pruned uncounted by the historical walk.
    if zone == Zone::Root && name.eq_ignore_ascii_case(".depotdownloader") {
        return None;
    }
    // Any path component containing `crashreportclient` excludes its whole subtree
    // (files there classify SkipExcluded and are counted, except temp artifacts).
    if contains_ci(name, "crashreportclient") {
        return Some(Zone::Excluded);
    }
    Some(match zone {
        Zone::Root => {
            if name.eq_ignore_ascii_case("engine") {
                Zone::Engine
            } else if name.eq_ignore_ascii_case("shootergame") {
                Zone::Shooter
            } else {
                Zone::Other
            }
        }
        Zone::Engine => {
            if name.eq_ignore_ascii_case("extras") {
                Zone::Excluded
            } else {
                Zone::Core
            }
        }
        Zone::Shooter => {
            if name.eq_ignore_ascii_case("binaries") {
                Zone::Binaries
            } else if name.eq_ignore_ascii_case("config") {
                Zone::Core
            } else if name.eq_ignore_ascii_case("content") {
                Zone::Content
            } else if name.eq_ignore_ascii_case("seekfreecontent") || name.eq_ignore_ascii_case("plugins") {
                Zone::Stream
            } else if name.eq_ignore_ascii_case("saved") {
                Zone::Excluded
            } else {
                Zone::Other
            }
        }
        Zone::Binaries => {
            if name.eq_ignore_ascii_case("win64") {
                Zone::Win64
            } else {
                Zone::Core
            }
        }
        Zone::Win64 => {
            if name.eq_ignore_ascii_case("battleye") {
                Zone::Excluded
            } else if name.eq_ignore_ascii_case("ark-payload") {
                // Every file here is patcher-owned (uncounted): prune, count zero.
                return None;
            } else {
                Zone::Core
            }
        }
        Zone::Content => {
            if name.eq_ignore_ascii_case("splash") || name.eq_ignore_ascii_case("shaders") {
                Zone::Core
            } else if name.eq_ignore_ascii_case("movies") {
                Zone::Excluded
            } else {
                Zone::Stream
            }
        }
        Zone::Core => Zone::Core,
        Zone::Stream => Zone::Stream,
        Zone::Excluded => Zone::Excluded,
        Zone::Other => Zone::Other,
    })
}

fn is_core_zone(zone: Zone) -> bool {
    matches!(
        zone,
        Zone::Engine | Zone::Shooter | Zone::Binaries | Zone::Win64 | Zone::Content | Zone::Core
    )
}

/// Per-file decision mirroring `classify_ase` + the walk's patcher-owned counter
/// suppression. Only the filename is examined (zone carries the directory part).
fn file_action(zone: Zone, name: &str) -> FileAction {
    if is_temp_artifact_name(name) {
        return FileAction::Uncounted;
    }
    let crash = contains_ci(name, "crashreportclient");
    let pdb_sm4 = ends_with_ci(name, ".pdb") || ends_with_ci(name, ".sm4");
    let pak_ucas = ends_with_ci(name, ".pak") || ends_with_ci(name, ".ucas");
    match zone {
        Zone::Root => {
            if name.eq_ignore_ascii_case("packageinfo.bin") {
                FileAction::Core
            } else if crash || pdb_sm4 {
                FileAction::Excluded
            } else if starts_with_ci(name, "manifest_") && ends_with_ci(name, ".txt") {
                FileAction::Excluded
            } else if pak_ucas {
                FileAction::Stream
            } else {
                FileAction::Excluded
            }
        }
        Zone::Engine | Zone::Core | Zone::Binaries => {
            if crash || pdb_sm4 {
                FileAction::Excluded
            } else if pak_ucas {
                FileAction::Stream
            } else {
                FileAction::Core
            }
        }
        Zone::Shooter => {
            if name.eq_ignore_ascii_case("assetregistry.bin") || name.eq_ignore_ascii_case("shootergame.uproject") {
                FileAction::Core
            } else if crash || pdb_sm4 {
                FileAction::Excluded
            } else if pak_ucas {
                FileAction::Stream
            } else {
                FileAction::Excluded
            }
        }
        Zone::Win64 => {
            // Direct Win64 leaves only; subdirectories already transitioned away.
            let lower = name.to_ascii_lowercase();
            if matches!(lower.as_str(), "shootergameserver.exe" | "shootergame_be.exe") {
                FileAction::Excluded
            } else if matches!(
                lower.as_str(),
                "d3d11.dll"
                    | "ark_payload.dll"
                    | "ark_symbols.bin"
                    | "ark-perf.json"
                    | "ark-stream.json"
                    | "ark-stream-manifest.json"
                    | "ark-stream.exe"
                    | "ark-render.log"
                    | "ark-render-diag.jsonl"
            ) || is_versioned_ase_dev_dll(&lower)
            {
                FileAction::Uncounted
            } else if crash || pdb_sm4 {
                FileAction::Excluded
            } else if pak_ucas {
                FileAction::Stream
            } else {
                FileAction::Core
            }
        }
        Zone::Content => {
            if name.eq_ignore_ascii_case("cookinfo.bin") {
                FileAction::Core
            } else if crash || pdb_sm4 {
                FileAction::Excluded
            } else {
                FileAction::Stream
            }
        }
        Zone::Stream => {
            if crash || pdb_sm4 {
                FileAction::Excluded
            } else {
                FileAction::Stream
            }
        }
        Zone::Excluded => FileAction::Excluded,
        Zone::Other => {
            if crash || pdb_sm4 {
                FileAction::Excluded
            } else if pak_ucas {
                FileAction::Stream
            } else {
                FileAction::Excluded
            }
        }
    }
}

/// Recursive zone walk filling `plan`. `rel_prefix` is the forward-slash rel path
/// of `dir` (with trailing `/`) and is maintained only in core-capable zones.
///
/// When `deferred` is `Some`, transitions into the `Stream` zone from `Shooter`/
/// `Content` are not descended inline; instead `(Zone::Stream, path)` tasks are
/// appended for parallel accounting by the caller (see `plan_hydration`). This
/// keeps the expensive enumeration of multi-GiB streamed subtrees (ASE
/// `Content/Maps|Paks|...`, `SeekFreeContent/`, `Plugins/`) off the core walk
/// while still producing exact streamable/excluded counters.
pub(super) fn walk_zone(
    zone: Zone,
    dir: &Path,
    rel_prefix: &mut String,
    plan: &mut HydrationPlan,
    deferred: Option<&mut Vec<(Zone, PathBuf)>>,
) -> Result<(), String> {
    let mut deferred = deferred;
    let rd = fs::read_dir(dir).map_err(|e| format!("Failed scanning {}: {e}", dir.display()))?;
    for ent in rd.flatten() {
        let ft = match ent.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue;
        }
        let name_os = ent.file_name();
        let name = name_os.to_string_lossy();
        if ft.is_dir() {
            let Some(next) = zone_transition(zone, &name) else {
                continue;
            };
            let full = ent.path();
            if next == Zone::Stream && matches!(zone, Zone::Shooter | Zone::Content) {
                if let Some(tasks) = deferred.as_deref_mut() {
                    tasks.push((Zone::Stream, full));
                    continue;
                }
            }
            if is_core_zone(next) {
                let saved_len = rel_prefix.len();
                rel_prefix.push_str(&name);
                rel_prefix.push('/');
                let r = walk_zone(next, &full, rel_prefix, plan, deferred.as_deref_mut());
                rel_prefix.truncate(saved_len);
                r?;
            } else {
                let mut scratch = String::new();
                walk_zone(next, &full, &mut scratch, plan, deferred.as_deref_mut())?;
            }
        } else if ft.is_file() {
            match file_action(zone, &name) {
                FileAction::Uncounted => {}
                FileAction::Core => {
                    let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
                    plan.core_bytes = plan.core_bytes.saturating_add(bytes);
                    plan.core_files.push(PlannedCoreFile {
                        rel_path: format!("{rel_prefix}{name}"),
                        source_path: ent.path(),
                        bytes,
                    });
                }
                FileAction::Stream => {
                    let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
                    plan.skipped_streamable_files += 1;
                    plan.skipped_streamable_bytes = plan.skipped_streamable_bytes.saturating_add(bytes);
                }
                FileAction::Excluded => {
                    let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
                    plan.skipped_excluded_files += 1;
                    plan.skipped_excluded_bytes = plan.skipped_excluded_bytes.saturating_add(bytes);
                }
            }
        }
    }
    Ok(())
}
