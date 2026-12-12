// tiny_speed.rs — Hydration speed/correctness harness for `StreamBootstrap`.
//
// Correctness: `plan_hydration` must match a brute-force oracle (full recursive walk +
// `classify_file` + patcher-owned counter suppression) exactly on a synthetic tree that
// exercises every classification branch, including pruned/heavy subtrees.
//
// Bench (opt-in, read-only against a real ASE install):
//   OPENARK_BENCH_REAL_ASE=C:\...\ARK  cargo test --test tiny_speed real_ase -- --nocapture
// Times plan (x2) and a fresh hydrate into a temp folder, verifies byte totals and that no
// `.pak`/`.pdb`/`.sm4`/`.ucas` leaked, times the idempotent second hydrate, then cleans up.

use ark_patcher::bootstrap::{HydrationPlan, StreamBootstrap, StreamCoreDecision};
use ark_patcher::game::Game;
use ark_patcher::manifest::StreamInstallReceipt;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn uniq_temp(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("ark-tiny-speed-{tag}-{}-{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn join_rel(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(root.to_path_buf(), |b, seg| b.join(seg))
}

fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
    let p = join_rel(root, rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

/// Replicates the historical full-walk audit semantics: patcher-owned source files are
/// classified SkipExcluded but are NOT counted in skipped_excluded_*.
fn oracle_patch_owned(lower: &str) -> bool {
    fn dir_prefix(lower: &str, prefix: &str) -> bool {
        lower == prefix || lower.starts_with(&format!("{prefix}/"))
    }
    if lower.ends_with(".arktmp")
        || lower.ends_with(".ark-patcher.bak")
        || lower.ends_with("/.ark-patcher-state.json")
        || lower == ".ark-patcher-state.json"
        || lower.ends_with("/.ark-patcher-stream.json")
        || lower == ".ark-patcher-stream.json"
    {
        return true;
    }
    if dir_prefix(lower, "shootergame/binaries/win64/ark-payload") {
        return true;
    }
    if let Some(leaf) = lower.strip_prefix("shootergame/binaries/win64/") {
        if !leaf.contains('/')
            && (matches!(
                leaf,
                "d3d11.dll"
                    | "ark_payload.dll"
                    | "ark_symbols.bin"
                    | "ark-perf.json"
                    | "ark-stream.json"
                    | "ark-stream-manifest.json"
                    | "ark-stream.exe"
                    | "ark-render.log"
                    | "ark-render-diag.jsonl"
            ) || (leaf.starts_with("payload-v") || leaf.starts_with("run-v"))
                && leaf
                    .strip_suffix(".dll")
                    .and_then(|s| s.rsplit('v').next())
                    .is_some_and(|r| r.chars().next().is_some_and(|c| c.is_ascii_digit())))
        {
            return true;
        }
    }
    false
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Oracle {
    core: BTreeMap<String, u64>,
    stream_files: usize,
    stream_bytes: u64,
    excluded_files: usize,
    excluded_bytes: u64,
}

fn oracle_walk(base: &Path, dir: &Path, out: &mut Oracle) {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for ent in rd.flatten() {
        let ft = match ent.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue;
        }
        let full = ent.path();
        let rel_raw = full.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
        if ft.is_dir() {
            if rel_raw.to_ascii_lowercase() == ".depotdownloader" {
                continue;
            }
            oracle_walk(base, &full, out);
        } else if ft.is_file() {
            let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
            match StreamBootstrap::classify_file(Game::Ase, &rel_raw) {
                StreamCoreDecision::CopyCore => {
                    out.core.insert(rel_raw, bytes);
                }
                StreamCoreDecision::StreamOnDemand => {
                    out.stream_files += 1;
                    out.stream_bytes += bytes;
                }
                StreamCoreDecision::SkipExcluded => {
                    if !oracle_patch_owned(&rel_raw.to_ascii_lowercase()) {
                        out.excluded_files += 1;
                        out.excluded_bytes += bytes;
                    }
                }
            }
        }
    }
}

fn synthetic_tree() -> PathBuf {
    let root = uniq_temp("synthetic");
    // Core (expect CopyCore)
    write_file(&root, "ShooterGame/Binaries/Win64/ShooterGame.exe", b"exe");
    write_file(&root, "ShooterGame/Binaries/Win64/steam_api64.dll", b"dll!");
    write_file(&root, "ShooterGame/Binaries/Win64/Sub/Thing.dll", b"subdll");
    write_file(&root, "Engine/Config/BaseEngine.ini", b"ini!");
    write_file(&root, "Engine/Content/Fonts/x.ttf", b"font");
    write_file(&root, "ShooterGame/Config/DefaultEngine.ini", b"cfg!");
    write_file(&root, "PackageInfo.bin", b"pkg!");
    write_file(&root, "ShooterGame/AssetRegistry.bin", b"reg!");
    write_file(&root, "ShooterGame/ShooterGame.uproject", b"proj");
    write_file(&root, "ShooterGame/Content/Cookinfo.bin", b"cook");
    write_file(&root, "ShooterGame/Content/Splash/Splash.bmp", b"spl!");
    write_file(&root, "ShooterGame/Content/Shaders/Old.sm4", b"sm4-in-shaders");
    write_file(&root, "ShooterGame/Content/Shaders/Good.bin", b"shdr");
    // StreamOnDemand
    write_file(&root, "ShooterGame/Content/Paks/Game.pak", b"pak!!");
    write_file(&root, "ShooterGame/Content/Maps/M.umap", b"map!");
    write_file(&root, "ShooterGame/SeekFreeContent/Maps/M.umap", b"map2");
    write_file(&root, "ShooterGame/Plugins/P.pak", b"plg!");
    write_file(&root, "Engine/Binaries/X.ucas", b"ucas");
    // SkipExcluded (counted)
    write_file(&root, "ShooterGame/Binaries/Win64/ShooterGame.pdb", b"pdb!");
    write_file(&root, "ShooterGame/Binaries/Win64/ShooterGameServer.exe", b"srv!");
    write_file(&root, "ShooterGame/Binaries/Win64/BattlEye/BEService_x64.exe", b"be!!");
    write_file(&root, "ShooterGame/Saved/LocalPlayer.arkprofile", b"sav!");
    write_file(&root, "ShooterGame/Content/Movies/Intro.bk2", b"mov!");
    write_file(&root, "Manifest_UFSFiles.txt", b"man!");
    write_file(&root, "Engine/Extras/E.txt", b"ext!");
    write_file(&root, "Engine/Programs/CrashReportClient/C.txt", b"crp!");
    write_file(&root, "RandomRootFile.txt", b"rnd!");
    write_file(&root, ".depotdownloader/secret.bin", b"dep!");
    write_file(&root, "ShooterGame/Content/Paks/Thing.sm4", b"sm4pak");
    // Patcher-owned in source (SkipExcluded but NOT counted)
    write_file(&root, "ShooterGame/Binaries/Win64/d3d11.dll", b"loader");
    write_file(&root, "ShooterGame/Binaries/Win64/ark-payload/payload-v3.dll", b"payl");
    write_file(&root, "ShooterGame/Binaries/Win64/payload-v9.dll.arktmp", b"tmp!");
    root
}

#[test]
fn plan_matches_bruteforce_oracle_exactly() {
    let root = synthetic_tree();
    let mut oracle = Oracle::default();
    oracle_walk(&root, &root, &mut oracle);

    let plan: HydrationPlan = StreamBootstrap::plan_hydration(Game::Ase, &root).unwrap();
    let got: BTreeMap<String, u64> = plan.core_files.iter().map(|f| (f.rel_path.clone(), f.bytes)).collect();
    assert_eq!(got, oracle.core, "core file set/bytes diverged from oracle");
    assert_eq!(plan.core_bytes, oracle.core.values().sum::<u64>());
    assert_eq!(
        plan.skipped_streamable_files, oracle.stream_files,
        "streamable file count"
    );
    assert_eq!(plan.skipped_streamable_bytes, oracle.stream_bytes, "streamable bytes");
    assert_eq!(
        plan.skipped_excluded_files, oracle.excluded_files,
        "excluded file count"
    );
    assert_eq!(plan.skipped_excluded_bytes, oracle.excluded_bytes, "excluded bytes");

    // Hydrate: dest must contain exactly the core set, byte-identical, nothing else.
    let dest_root = uniq_temp("synthetic-dest");
    let mut receipt = StreamInstallReceipt::new(
        Game::Ase,
        1,
        "test".into(),
        "http://127.0.0.1:1".into(),
        0,
        0,
        "Launch ARK (Stream).cmd".into(),
    );
    let outcome = StreamBootstrap::hydrate_from_plan(&plan, &dest_root, &mut receipt).unwrap();
    assert_eq!(outcome.files_written.len(), oracle.core.len());
    assert_eq!(receipt.hydrated_core_files, oracle.core.len());
    assert_eq!(receipt.hydrated_core_bytes, plan.core_bytes);
    assert_eq!(
        receipt.skipped_source_bytes,
        plan.skipped_streamable_bytes + plan.skipped_excluded_bytes
    );
    for (rel, bytes) in &oracle.core {
        let p = join_rel(&dest_root, rel);
        let data = fs::read(&p).unwrap_or_else(|e| panic!("missing hydrated {rel}: {e}"));
        assert_eq!(data.len() as u64, *bytes, "size mismatch for {rel}");
        let src = fs::read(join_rel(&root, rel)).unwrap();
        assert_eq!(data, src, "content mismatch for {rel}");
    }
    // No excluded/streamed file may leak.
    for leak in [
        "ShooterGame/Content/Paks/Game.pak",
        "ShooterGame/Binaries/Win64/ShooterGame.pdb",
        "ShooterGame/Saved/LocalPlayer.arkprofile",
        "ShooterGame/Content/Shaders/Old.sm4",
    ] {
        assert!(
            !join_rel(&dest_root, leak).exists(),
            "leaked non-core file {leak} into Tiny Install"
        );
    }

    // Idempotent second hydrate: nothing rewritten, receipt unchanged.
    let before: Vec<String> = outcome.files_written.clone();
    let t = Instant::now();
    let outcome2 = StreamBootstrap::hydrate_from_plan(&plan, &dest_root, &mut receipt).unwrap();
    assert!(
        outcome2.files_written.is_empty(),
        "second hydrate rewrote: {:?}",
        outcome2.files_written
    );
    eprintln!("[tiny_speed] synthetic idempotent re-hydrate: {:?}", t.elapsed());
    let _ = before;

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&dest_root);
}

fn disk_total(root: &Path) -> (usize, u64) {
    fn walk(dir: &Path, n: &mut usize, b: &mut u64) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            match ent.file_type() {
                Ok(ft) if ft.is_dir() => walk(&p, n, b),
                Ok(ft) if ft.is_file() => {
                    *n += 1;
                    if let Ok(m) = ent.metadata() {
                        *b += m.len();
                    }
                }
                _ => {}
            }
        }
    }
    let (mut n, mut b) = (0usize, 0u64);
    walk(root, &mut n, &mut b);
    (n, b)
}

fn count_leaks(root: &Path) -> usize {
    fn walk(dir: &Path, bad: &mut usize) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            match ent.file_type() {
                Ok(ft) if ft.is_dir() => walk(&p, bad),
                Ok(ft) if ft.is_file() => {
                    let name = ent.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.ends_with(".pak")
                        || name.ends_with(".pdb")
                        || name.ends_with(".sm4")
                        || name.ends_with(".ucas")
                        || name.ends_with(".arktmp")
                    {
                        *bad += 1;
                    }
                }
                _ => {}
            }
        }
    }
    let mut bad = 0;
    walk(root, &mut bad);
    bad
}

#[test]
fn real_ase_hydration_bench() {
    let Ok(src) = std::env::var("OPENARK_BENCH_REAL_ASE") else {
        eprintln!("[tiny_speed] OPENARK_BENCH_REAL_ASE unset — skipping real-game bench");
        return;
    };
    let src = PathBuf::from(&src);
    assert!(src.is_dir(), "bench source missing: {}", src.display());

    let t = Instant::now();
    let plan = StreamBootstrap::plan_hydration(Game::Ase, &src).unwrap();
    let plan1 = t.elapsed();
    let t = Instant::now();
    let plan2 = StreamBootstrap::plan_hydration(Game::Ase, &src).unwrap();
    let plan2d = t.elapsed();
    assert_eq!(plan.core_files.len(), plan2.core_files.len());
    assert_eq!(plan.core_bytes, plan2.core_bytes);
    assert_eq!(plan.skipped_streamable_bytes, plan2.skipped_streamable_bytes);
    assert_eq!(plan.skipped_excluded_bytes, plan2.skipped_excluded_bytes);
    eprintln!(
        "[tiny_speed] REAL plan: run1={plan1:?} run2={plan2d:?} core_files={} core_bytes={} ({:.2} MiB) streamable={}f/{}B excluded={}f/{}B",
        plan.core_files.len(),
        plan.core_bytes,
        plan.core_bytes as f64 / 1048576.0,
        plan.skipped_streamable_files,
        plan.skipped_streamable_bytes,
        plan.skipped_excluded_files,
        plan.skipped_excluded_bytes,
    );

    let dest_root = uniq_temp("real-dest");
    let mut receipt = StreamInstallReceipt::new(
        Game::Ase,
        1,
        "bench".into(),
        "http://127.0.0.1:1".into(),
        0,
        0,
        "Launch ARK (Stream).cmd".into(),
    );
    let t = Instant::now();
    let outcome = StreamBootstrap::hydrate_from_plan(&plan, &dest_root, &mut receipt).unwrap();
    let hyd1 = t.elapsed();
    let (n, b) = disk_total(&dest_root);
    let leaks = count_leaks(&dest_root);
    eprintln!(
        "[tiny_speed] REAL hydrate(fresh): {hyd1:?} written={} dest_files={n} dest_bytes={b} leaks={leaks} tmp_leftovers={}",
        outcome.files_written.len(),
        tmp_count(&dest_root),
    );
    assert_eq!(b, plan.core_bytes, "dest bytes must equal plan core bytes");
    assert_eq!(n, plan.core_files.len());
    assert_eq!(leaks, 0, "streamed/excluded files leaked into Tiny Install");

    let t = Instant::now();
    let outcome2 = StreamBootstrap::hydrate_from_plan(&plan, &dest_root, &mut receipt).unwrap();
    eprintln!(
        "[tiny_speed] REAL hydrate(idempotent): {:?} rewritten={}",
        t.elapsed(),
        outcome2.files_written.len()
    );
    assert!(outcome2.files_written.is_empty());

    let _ = fs::remove_dir_all(&dest_root);
}

fn tmp_count(root: &Path) -> usize {
    fn walk(dir: &Path, n: &mut usize) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            match ent.file_type() {
                Ok(ft) if ft.is_dir() => walk(&p, n),
                Ok(ft) if ft.is_file() && ent.file_name().to_string_lossy().ends_with(".arktmp") => *n += 1,
                _ => {}
            }
        }
    }
    let mut n = 0;
    walk(root, &mut n);
    n
}
