//! Commands that run as an `ark` process (see `api::Exec::Shell`): the production gate
//! (stage, promote, release, rollback), testmaps, waits, Vigil, save tools. Their argument
//! parsers live next to their code; the table types the leading words and passes the rest.
use crate::config::Config;
use std::path::Path;

pub fn env(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::env::cmd_env(c, a)
}

pub fn wait(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::wait::cmd_wait(c, a)
}

fn with(word: &str, a: &[&str]) -> Vec<String> {
    std::iter::once(word).chain(a.iter().copied()).map(String::from).collect()
}

fn testmap(c: &Config, word: &str, a: &[&str]) -> Result<(), String> {
    let argv = with(word, a);
    crate::testmap::cmd(c, &argv.iter().map(String::as_str).collect::<Vec<_>>())
}

pub fn testmap_up(c: &Config, a: &[&str]) -> Result<(), String> {
    testmap(c, "up", a)
}
pub fn testmap_down(c: &Config, a: &[&str]) -> Result<(), String> {
    testmap(c, "down", a)
}
pub fn testmap_list(c: &Config, a: &[&str]) -> Result<(), String> {
    testmap(c, "list", a)
}
pub fn testmap_status(c: &Config, a: &[&str]) -> Result<(), String> {
    testmap(c, "status", a)
}
pub fn testmap_hold(c: &Config, a: &[&str]) -> Result<(), String> {
    testmap(c, "hold", a)
}

pub fn staging(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::testmap::cmd_staging(c, a)
}
pub fn stage(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::gate::cmd_stage(c, a)
}
pub fn promote(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::gate::cmd_promote(c, a)
}
pub fn reload_check(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::gate::cmd_reload_check(c, a)
}
pub fn release(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::gate::cmd_release(c, a)
}
pub fn rollback(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::gate::cmd_rollback(c, a)
}
pub fn gate(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::gate::cmd_gate(c, a)
}
pub fn diag_reports(c: &Config, a: &[&str]) -> Result<(), String> {
    crate::routes::diag_reports::cmd(c, a)
}

/// `ark vigil <subcommand...>`: Vigil's read-only anti-cheat CLI with its config filled in.
pub fn vigil(c: &Config, a: &[&str]) -> Result<(), String> {
    let (bin, argv) = build_vigilctl_command(&c.ark_dir, a);
    if !bin.exists() {
        return Err(format!("vigilctl not found at {}; is Vigil deployed?", bin.display()));
    }
    let status = std::process::Command::new(&bin).args(&argv).status().map_err(|e| format!("failed to launch {}: {e}", bin.display()))?;
    if status.success() { Ok(()) } else { Err(format!("vigilctl exited with {status}")) }
}

/// Resolves the `vigilctl` binary path and argument vector for `ark vigil <subcommand...>`.
/// Adds `--config <ark_dir>/vigil/vigil.json` unless the caller gave one.
pub fn build_vigilctl_command(ark_dir: &Path, args: &[&str]) -> (std::path::PathBuf, Vec<String>) {
    let bin = ark_dir.join("vigil/bin/vigilctl");
    let cfg = ark_dir.join("vigil/vigil.json");
    let has_config = args.iter().any(|&a| a == "--config" || a.starts_with("--config="));
    let mut argv = Vec::with_capacity(args.len() + 2);
    if !has_config {
        argv.push("--config".to_string());
        argv.push(cfg.to_string_lossy().into_owned());
    }
    if args.is_empty() {
        argv.push("--help".to_string());
    } else {
        argv.extend(args.iter().map(|s| (*s).to_string()));
    }
    (bin, argv)
}

fn run_async<F: std::future::Future<Output = Result<String, String>>>(fut: F) -> Result<String, String> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.block_on(fut)
    } else {
        tokio::runtime::Runtime::new().map_err(|e| format!("failed to create async runtime: {e}"))?.block_on(fut)
    }
}

/// `ark boot-mods [<map|testmap>...] [--watch [--until-handover]]` (`handover::boot_mods`).
pub fn boot_mods(c: &Config, a: &[&str]) -> Result<(), String> {
    let args: Vec<String> = a.iter().map(|s| s.to_string()).collect();
    run_async(async { crate::handover::boot_mods::cli(c, &args).await.map(|()| String::new()) }).map(drop)
}
pub fn restore_map(c: &Config, rest: &[&str]) -> Result<(), String> {
    let (map_arg, which) = match rest {
        [map] => (*map, "latest"),
        [map, backup] => (*map, *backup),
        _ => return Err("usage: ark restore-map <map> [latest|<backup.tar.gz>]".into()),
    };
    let info = c.resolve_map(map_arg)?;
    println!("restoring {} from {which} (other maps untouched)...", info.title);
    let restored = run_async(crate::server::restore_map_fast(c, &info.map, which))?;
    println!("restored {} from {restored} and started {}", info.title, info.map);
    Ok(())
}

/// Hands over to `ark-restore` (`blood-ark-restore`), which stands beside this program.
pub fn restore_creature(c: &Config, a: &[&str]) -> Result<(), String> {
    let argv = restore_argv(c, a)?;
    let tool = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("ark-restore");
    let done = std::process::Command::new(&tool).args(argv).status().map_err(|e| format!("{}: {e}", tool.display()))?;
    if done.success() { Ok(()) } else { Err("nothing was brought back".into()) }
}

/// `<name> [map] [options]` as `ark-restore` takes it; without a map it is the cluster's first.
pub fn restore_argv(c: &Config, a: &[&str]) -> Result<Vec<String>, String> {
    let (name, rest) = a.split_first().ok_or("usage: ark restore creature <name|id> [map] [--from <save file>] [--list]")?;
    let (map, rest) = match rest.split_first() {
        Some((m, more)) if !m.starts_with("--") => (c.resolve_map(m)?.map, more),
        _ => (c.cluster_maps().first().ok_or("this cluster has no maps")?.map.clone(), rest),
    };
    let save = c.map_save_file(&map).ok_or_else(|| format!("{map} has no save yet"))?;
    let saves = save.parent().ok_or("the map's save has no folder")?;
    let mut argv: Vec<String> = ["creature", name, "--map", &map, "--saves", &saves.display().to_string()].map(String::from).to_vec();
    argv.extend(["--map-dir".into(), c.map_dir(&map).display().to_string(), "--cluster".into(), c.cluster_dir().display().to_string()]);
    argv.extend(rest.iter().map(|s| s.to_string()));
    Ok(argv)
}

pub fn save_census(_: &Config, files: &[&str]) -> Result<(), String> {
    if !(1..=2).contains(&files.len()) {
        return Err("usage: ark save-census <a.ark> [<b.ark>]".into());
    }
    let cs = files.iter().map(|f| crate::arksplit::census(Path::new(f))).collect::<Result<Vec<_>, _>>()?;
    let row = |label: &str, f: &dyn Fn(&crate::arksplit::Census) -> usize| {
        let vals: Vec<String> = cs.iter().map(|c| format!("{:>9}", f(c))).collect();
        println!("{label:<16}{}", vals.join(" "));
    };
    println!("{:<16}{}", "", files.iter().map(|f| format!("{:>9}", Path::new(f).file_name().and_then(|n| n.to_str()).unwrap_or(f).chars().take(9).collect::<String>())).collect::<Vec<_>>().join(" "));
    row("objects", &|c| c.objects);
    row("wild creatures", &|c| c.wild_creatures);
    row("tamed creatures", &|c| c.tamed_creatures);
    row("player pawns", &|c| c.player_pawns);
    row("items", &|c| c.items);
    row("owned other", &|c| c.owned_other);
    if let [a, b] = &cs[..] {
        let classes: std::collections::BTreeSet<&String> = a.by_class.keys().chain(b.by_class.keys()).collect();
        let diffs: Vec<_> = classes
            .into_iter()
            .filter_map(|k| {
                let (x, y) = (a.by_class.get(k).copied().unwrap_or(0), b.by_class.get(k).copied().unwrap_or(0));
                (x != y).then_some((k, x, y))
            })
            .collect();
        println!("{} of {} classes differ in count", diffs.len(), a.by_class.len().max(b.by_class.len()));
        for (k, x, y) in diffs {
            println!("  {k:<60} {x:>7} {y:>7}");
        }
        let tamed: std::collections::BTreeSet<&String> = a.tamed_by_class.keys().chain(b.tamed_by_class.keys()).collect();
        for k in tamed {
            let (x, y) = (a.tamed_by_class.get(k).copied().unwrap_or(0), b.tamed_by_class.get(k).copied().unwrap_or(0));
            if x != y {
                println!("  tamed {k:<54} {x:>7} {y:>7}");
            }
        }
    }
    Ok(())
}

/// `ark logs follow <map>`: follow a map's or testmap's server log (rotated siblings too).
pub fn logs_follow(c: &Config, a: &[&str]) -> Result<(), String> {
    let name = a.iter().filter(|t| !t.starts_with("--")).copied().collect::<Vec<_>>().join(" ");
    let (_, base_log) = super::cluster::map_log(c, &name)?;
    let siblings = crate::wait::log_sibling_paths(&base_log);
    let status = std::process::Command::new("tail").args(["-q", "-n", "40", "-F"]).args(&siblings).status().map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err(format!("tail exited with {status}")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn builds_vigilctl_command_with_default_and_explicit_config() {
        let root = Path::new("/srv/ark");
        let cfg = root.join("vigil/vigil.json").to_string_lossy().into_owned();
        let (bin, argv) = build_vigilctl_command(root, &["status"]);
        assert_eq!(bin, PathBuf::from("/srv/ark/vigil/bin/vigilctl"));
        assert_eq!(argv, vec!["--config", cfg.as_str(), "status"]);
        let (_, argv_help) = build_vigilctl_command(root, &[]);
        assert_eq!(argv_help, vec!["--config", cfg.as_str(), "--help"]);
        let (_, argv_custom) = build_vigilctl_command(root, &["--config", "/tmp/other.json", "status"]);
        assert_eq!(argv_custom, vec!["--config", "/tmp/other.json", "status"]);
    }
}
