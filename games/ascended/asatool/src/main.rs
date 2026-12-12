// main.rs — asatool CLI: persistent PE64 index (functions, strings, xrefs, call graph, CVars, crash triage, abi-match),
// recon, global finder, x64 disassembler/verify, single-process `--batch` multi-query mode, and live Win32 profiler for ASA.
mod atlas;
mod client_render;
mod disasm;
mod globals;
mod index;
mod lint;
mod mmap;
mod pak;
mod pe;
mod prof;
mod query;
mod recon;
mod sdk;
mod utoc;

use std::collections::HashMap;
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process;
use std::time::Instant;

use index::{load_or_build_index, resolve_target, AsaIndex};
use mmap::MmapFile;
use sdk::SdkDb;

fn print_usage() {
    eprintln!("Usage (target = server | client | <path-to-exe>):");
    eprintln!("  Multi-query batch mode (opens .asaindex / sdk-*.json ONCE across all queries):");
    eprintln!("    asatool --batch <file|->");
    eprintln!("  Indexed (<50 ms warm; auto-builds index on first query):");
    eprintln!("    asatool index <target> [--force]");
    eprintln!("    asatool find <target> <pattern...> [--limit N]");
    eprintln!("    asatool fn <target> <rva_hex> [--disasm [N]]");
    eprintln!("    asatool crash <target> <rva_hex>");
    eprintln!("    asatool calls <target> <rva_hex> [--depth 1|2]");
    eprintln!("    asatool callers <target> <rva_hex> [--depth 1|2]");
    eprintln!("    asatool cvar <target> <pattern> [--limit N]");
    eprintln!("    asatool abi-match <src_target> <dst_target> <src_rva_hex> [--top N]");
    eprintln!("  IoStore (.utoc v8, <100 ms):");
    eprintln!("    asatool utoc <server|client|path> [summary]");
    eprintln!("    asatool utoc <server|client|path> find <pattern...> [--limit N]");
    eprintln!("  UE 5.8.3 Runtime Reflection SDK (<20 ms; target/asatool-index/sdk-{{server,client}}.json):");
    eprintln!("    asatool class <server|client|path> <pattern> [--limit N]");
    eprintln!("    asatool field <server|client|path> <Class::Field|pattern> [--limit N]");
    eprintln!("    asatool ufunc <server|client|path> <Class::Func|pattern> [--limit N]");
    eprintln!("  Static Contract Linter & Offline Atlas (<200 ms - <2 s):");
    eprintln!("    asatool lint cvar [client|server|<exe>] [--table <hooks.rs>] [--ini-dir <dir>] [--json]");
    eprintln!("    asatool lint stream [--pak0 <utoc>] [--pak99 <utoc>] [--orig-pak0 <utoc>] [--overlay <json>] [--cold-blocks <jsonl[.gz]>] [--json]");
    eprintln!("    asatool atlas <server|client|paks-dir> [--out target/asatool-index/world-atlas.json]");
    eprintln!("  Direct / live:");
    eprintln!("    asatool recon <target>");
    eprintln!("    asatool globals <target>");
    eprintln!("    asatool strings <target> <pat...>");
    eprintln!("    asatool verify <server|client|client-render> [--json] [--emit-rust [path]]");
    eprintln!("    asatool disasm <target> <rva_hex> [--count N]");
    eprintln!("    asatool fn-info <target> [--callers] <rva_hex...>");
    eprintln!("    asatool annotate <target> <stack-profile.json>");
    eprintln!("    asatool ptr-xref <target> <rva_hex...>");
    eprintln!("    asatool rip-xref <target> <rva_hex...>");
    eprintln!("    asatool profile --pid <pid> [--duration <sec>] [--interval-ms <ms>] [--out <file.json>]");
}

fn usage() -> ! {
    print_usage();
    process::exit(2);
}

/// Process-lifetime cache shared across all queries inside `asatool --batch <file|->`
/// so `.asaindex` mmaps, PE mmaps, and `sdk-*.json` parses happen at most ONCE per target.
#[derive(Default)]
pub struct BatchCache {
    indices: HashMap<PathBuf, AsaIndex>,
    sdks: HashMap<PathBuf, SdkDb>,
    pe_mmaps: HashMap<PathBuf, MmapFile>,
    pub index_loads: usize,
    pub index_hits: usize,
    pub sdk_loads: usize,
    pub sdk_hits: usize,
    pub pe_loads: usize,
    pub pe_hits: usize,
}

impl BatchCache {
    fn get_index(&mut self, exe_path: &Path) -> Result<&AsaIndex, String> {
        let key = exe_path.to_path_buf();
        if self.indices.contains_key(&key) {
            self.index_hits += 1;
        } else {
            let idx = load_or_build_index(exe_path)?;
            self.indices.insert(key.clone(), idx);
            self.index_loads += 1;
        }
        Ok(&self.indices[&key])
    }

    fn get_sdk(&mut self, sdk_path: &Path) -> Result<&SdkDb, String> {
        let key = sdk_path.to_path_buf();
        if self.sdks.contains_key(&key) {
            self.sdk_hits += 1;
        } else {
            let db = SdkDb::load(sdk_path)?;
            self.sdks.insert(key.clone(), db);
            self.sdk_loads += 1;
        }
        Ok(&self.sdks[&key])
    }

    fn get_index_and_pe(&mut self, exe_path: &Path) -> Result<(&AsaIndex, &MmapFile), String> {
        let key = exe_path.to_path_buf();
        if self.indices.contains_key(&key) {
            self.index_hits += 1;
        } else {
            let idx = load_or_build_index(exe_path)?;
            self.indices.insert(key.clone(), idx);
            self.index_loads += 1;
        }
        if self.pe_mmaps.contains_key(&key) {
            self.pe_hits += 1;
        } else {
            let mmap = MmapFile::open(exe_path)?;
            self.pe_mmaps.insert(key.clone(), mmap);
            self.pe_loads += 1;
        }
        Ok((&self.indices[&key], &self.pe_mmaps[&key]))
    }

    fn get_two_indices(&mut self, src_path: &Path, dst_path: &Path) -> Result<(&AsaIndex, &AsaIndex), String> {
        let src_key = src_path.to_path_buf();
        let dst_key = dst_path.to_path_buf();
        if self.indices.contains_key(&src_key) {
            self.index_hits += 1;
        } else {
            let idx = load_or_build_index(src_path)?;
            self.indices.insert(src_key.clone(), idx);
            self.index_loads += 1;
        }
        if self.indices.contains_key(&dst_key) {
            self.index_hits += 1;
        } else {
            let idx = load_or_build_index(dst_path)?;
            self.indices.insert(dst_key.clone(), idx);
            self.index_loads += 1;
        }
        Ok((&self.indices[&src_key], &self.indices[&dst_key]))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DispatchErr {
    Usage(String),
    Runtime(String),
}

impl From<String> for DispatchErr {
    fn from(s: String) -> Self {
        Self::Runtime(s)
    }
}

fn parse_rva(s: &str) -> Result<u32, DispatchErr> {
    disasm::parse_hex_rva(s).map_err(DispatchErr::Usage)
}

/// Tokenize one `--batch` line, respecting single/double quotes and `#` comments outside quotes.
pub fn parse_batch_line(line: &str) -> Option<Vec<String>> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if c == q {
                quote = None;
            } else {
                cur.push(c);
            }
            continue;
        }

        match c {
            '#' if !in_token => break,
            '"' | '\'' => {
                quote = Some(c);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            _ => {
                cur.push(c);
                in_token = true;
            }
        }
    }

    if in_token {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        None
    } else {
        Some(tokens)
    }
}

fn dispatch_command(args: &[String], cache: &mut BatchCache) -> Result<(), DispatchErr> {
    if args.is_empty() {
        return Err(DispatchErr::Usage("empty command".into()));
    }
    match args[0].as_str() {
        "index" => {
            if args.len() < 2 {
                return Err(DispatchErr::Usage("index <target> [--force]".into()));
            }
            let path = resolve_target(&args[1]);
            let force = args[2..].iter().any(|a| a == "--force" || a == "-f");
            if force {
                cache.indices.remove(&path);
            }
            query::run_index(&path, force)?;
            Ok(())
        }
        "find" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("find <target> <pattern...> [--limit N]".into()));
            }
            let path = resolve_target(&args[1]);
            let mut limit = 30usize;
            let mut patterns = Vec::new();
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(30);
                } else {
                    patterns.push(args[i].clone());
                }
                i += 1;
            }
            if patterns.is_empty() {
                return Err(DispatchErr::Usage("find requires at least one pattern".into()));
            }
            let idx = cache.get_index(&path)?;
            query::run_find_with_index(idx, &patterns, limit)?;
            Ok(())
        }
        "fn" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("fn <target> <rva_hex> [--disasm [N]]".into()));
            }
            let path = resolve_target(&args[1]);
            let rva = parse_rva(&args[2])?;
            let mut disasm_n: Option<usize> = None;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--disasm" {
                    if let Some(next) = args.get(i + 1) {
                        if let Ok(n) = next.parse::<usize>() {
                            disasm_n = Some(n);
                            i += 2;
                            continue;
                        }
                    }
                    disasm_n = Some(60);
                }
                i += 1;
            }
            if disasm_n.is_some() {
                let (idx, pe_mmap) = cache.get_index_and_pe(&path)?;
                query::run_fn_with_index(idx, &path, rva, disasm_n, Some(pe_mmap))?;
            } else {
                let idx = cache.get_index(&path)?;
                query::run_fn_with_index(idx, &path, rva, None, None)?;
            }
            Ok(())
        }
        "crash" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("crash <target> <rva_hex>".into()));
            }
            let path = resolve_target(&args[1]);
            let rva = parse_rva(&args[2])?;
            let (idx, pe_mmap) = cache.get_index_and_pe(&path)?;
            query::run_crash_with_index(idx, &path, rva, Some(pe_mmap))?;
            Ok(())
        }
        "calls" | "callers" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage(format!(
                    "{} <target> <rva_hex> [--depth 1|2]",
                    args[0]
                )));
            }
            let reverse = args[0] == "callers";
            let path = resolve_target(&args[1]);
            let rva = parse_rva(&args[2])?;
            let mut depth = 1usize;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--depth" {
                    i += 1;
                    depth = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(1);
                }
                i += 1;
            }
            let idx = cache.get_index(&path)?;
            query::run_call_graph_with_index(idx, rva, depth, reverse)?;
            Ok(())
        }
        "cvar" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("cvar <target> <pattern> [--limit N]".into()));
            }
            let path = resolve_target(&args[1]);
            let mut limit = 50usize;
            let mut pat_parts = Vec::new();
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(50);
                } else {
                    pat_parts.push(args[i].as_str());
                }
                i += 1;
            }
            if pat_parts.is_empty() {
                return Err(DispatchErr::Usage("cvar requires a pattern".into()));
            }
            let idx = cache.get_index(&path)?;
            query::run_cvar_with_index(idx, &pat_parts.join(" "), limit)?;
            Ok(())
        }
        "abi-match" => {
            if args.len() < 4 {
                return Err(DispatchErr::Usage(
                    "abi-match <src_target> <dst_target> <src_rva_hex> [--top N]".into(),
                ));
            }
            let src_path = resolve_target(&args[1]);
            let dst_path = resolve_target(&args[2]);
            let src_rva = parse_rva(&args[3])?;
            let mut top_n = 10usize;
            let mut i = 4;
            while i < args.len() {
                if args[i] == "--top" || args[i] == "--limit" {
                    i += 1;
                    top_n = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(10);
                }
                i += 1;
            }
            let (src_idx, dst_idx) = cache.get_two_indices(&src_path, &dst_path)?;
            query::run_abi_match_with_indices(src_idx, dst_idx, &dst_path, src_rva, top_n)?;
            Ok(())
        }
        "utoc" => {
            if args.len() < 2 {
                return Err(DispatchErr::Usage(
                    "utoc <server|client|path> [summary|find <pat...>]".into(),
                ));
            }
            let path = utoc::resolve_utoc_target(&args[1]);
            let sub = args.get(2).map(|s| s.as_str()).unwrap_or("summary");
            match sub {
                "summary" => utoc::run_utoc_summary(&path)?,
                "find" => {
                    let mut limit = 50usize;
                    let mut patterns = Vec::new();
                    let mut i = 3;
                    while i < args.len() {
                        if args[i] == "--limit" {
                            i += 1;
                            limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(50);
                        } else {
                            patterns.push(args[i].clone());
                        }
                        i += 1;
                    }
                    if patterns.is_empty() {
                        return Err(DispatchErr::Usage("utoc find requires at least one pattern".into()));
                    }
                    utoc::run_utoc_find(&path, &patterns, limit)?;
                }
                _ => return Err(DispatchErr::Usage(format!("unknown utoc subcommand '{sub}'"))),
            }
            Ok(())
        }
        "class" | "field" | "ufunc" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage(format!(
                    "{} <server|client|path> <pattern> [--limit N]",
                    args[0]
                )));
            }
            let cmd = args[0].as_str();
            let sdk_path = sdk::resolve_sdk_target(&args[1]);
            let mut limit = 40usize;
            let mut pat_parts = Vec::new();
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(40);
                } else {
                    pat_parts.push(args[i].as_str());
                }
                i += 1;
            }
            if pat_parts.is_empty() {
                return Err(DispatchErr::Usage(format!("{cmd} requires a pattern")));
            }
            let pat = pat_parts.join(" ");
            let db = cache.get_sdk(&sdk_path)?;
            match cmd {
                "class" => sdk::run_sdk_class_with_db(db, &pat, limit)?,
                "field" => sdk::run_sdk_field_with_db(db, &pat, limit)?,
                "ufunc" => sdk::run_sdk_ufunc_with_db(db, &pat, limit)?,
                _ => unreachable!(),
            }
            Ok(())
        }
        "sdk" => {
            if args.len() < 4 {
                return Err(DispatchErr::Usage(
                    "sdk <class|field|ufunc> <server|client|path> <pattern> [--limit N]".into(),
                ));
            }
            let sub = args[1].as_str();
            let sdk_path = sdk::resolve_sdk_target(&args[2]);
            let mut limit = 40usize;
            let mut pat_parts = Vec::new();
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--limit" {
                    i += 1;
                    limit = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(40);
                } else {
                    pat_parts.push(args[i].as_str());
                }
                i += 1;
            }
            if pat_parts.is_empty() {
                return Err(DispatchErr::Usage("sdk query requires a pattern".into()));
            }
            let pat = pat_parts.join(" ");
            let db = cache.get_sdk(&sdk_path)?;
            match sub {
                "class" => sdk::run_sdk_class_with_db(db, &pat, limit)?,
                "field" => sdk::run_sdk_field_with_db(db, &pat, limit)?,
                "ufunc" => sdk::run_sdk_ufunc_with_db(db, &pat, limit)?,
                _ => return Err(DispatchErr::Usage(format!("unknown sdk subcommand '{sub}'"))),
            }
            Ok(())
        }
        "lint" => {
            if args.len() < 2 {
                return Err(DispatchErr::Usage("lint <cvar|stream> ...".into()));
            }
            match args[1].as_str() {
                "cvar" => {
                    let mut target_arg = "client".to_string();
                    let mut table_path = PathBuf::from(lint::DEFAULT_CVAR_TABLE_PATH);
                    let mut ini_dirs: Vec<PathBuf> = Vec::new();
                    let mut json_mode = false;
                    let mut i = 2;
                    let mut target_set = false;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--table" => {
                                i += 1;
                                if let Some(v) = args.get(i) {
                                    table_path = PathBuf::from(v);
                                } else {
                                    return Err(DispatchErr::Usage("--table requires a path".into()));
                                }
                            }
                            "--ini-dir" => {
                                i += 1;
                                if let Some(v) = args.get(i) {
                                    ini_dirs.push(PathBuf::from(v));
                                } else {
                                    return Err(DispatchErr::Usage("--ini-dir requires a path".into()));
                                }
                            }
                            "--json" => json_mode = true,
                            s if !s.starts_with('-') && !target_set => {
                                target_arg = s.to_string();
                                target_set = true;
                            }
                            other => return Err(DispatchErr::Usage(format!("unknown lint cvar arg '{other}'"))),
                        }
                        i += 1;
                    }
                    let exe_path = resolve_target(&target_arg);
                    lint::run_lint_cvar(&exe_path, &table_path, &ini_dirs, json_mode)?;
                    Ok(())
                }
                "stream" => {
                    let mut sargs = lint::StreamLintArgs::defaults();
                    let mut i = 2;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--pak0" => {
                                i += 1;
                                let v = args
                                    .get(i)
                                    .ok_or_else(|| DispatchErr::Usage("--pak0 requires a path".into()))?;
                                sargs.pak0 = PathBuf::from(v);
                            }
                            "--pak99" => {
                                i += 1;
                                let v = args
                                    .get(i)
                                    .ok_or_else(|| DispatchErr::Usage("--pak99 requires a path".into()))?;
                                sargs.pak99 = PathBuf::from(v);
                            }
                            "--orig-pak0" => {
                                i += 1;
                                let v = args
                                    .get(i)
                                    .ok_or_else(|| DispatchErr::Usage("--orig-pak0 requires a path".into()))?;
                                sargs.orig_pak0 = PathBuf::from(v);
                            }
                            "--overlay" => {
                                i += 1;
                                let v = args
                                    .get(i)
                                    .ok_or_else(|| DispatchErr::Usage("--overlay requires a path".into()))?;
                                sargs.overlay = Some(PathBuf::from(v));
                            }
                            "--cold-blocks" => {
                                i += 1;
                                let v = args
                                    .get(i)
                                    .ok_or_else(|| DispatchErr::Usage("--cold-blocks requires a path".into()))?;
                                sargs.cold_blocks = Some(PathBuf::from(v));
                            }
                            "--json" => sargs.json = true,
                            other => return Err(DispatchErr::Usage(format!("unknown lint stream arg '{other}'"))),
                        }
                        i += 1;
                    }
                    lint::run_lint_stream(&sargs)?;
                    Ok(())
                }
                sub => Err(DispatchErr::Usage(format!("unknown lint subcommand '{sub}'"))),
            }
        }
        "atlas" => {
            if args.len() < 2 {
                return Err(DispatchErr::Usage(
                    "atlas <server|client|paks-dir> [--out <path>]".into(),
                ));
            }
            let target = args[1].as_str();
            let mut out_path = PathBuf::from(atlas::DEFAULT_ATLAS_OUT_PATH);
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--out" {
                    i += 1;
                    let v = args
                        .get(i)
                        .ok_or_else(|| DispatchErr::Usage("--out requires a path".into()))?;
                    out_path = PathBuf::from(v);
                } else {
                    return Err(DispatchErr::Usage(format!("unknown atlas arg '{}'", args[i])));
                }
                i += 1;
            }
            atlas::run_atlas(target, &out_path)?;
            Ok(())
        }
        "recon" => {
            let arg = args.get(1).ok_or_else(|| DispatchErr::Usage("recon <target>".into()))?;
            recon::run_recon(&resolve_target(arg))?;
            Ok(())
        }
        "globals" => {
            let arg = args
                .get(1)
                .ok_or_else(|| DispatchErr::Usage("globals <target>".into()))?;
            globals::run_globals(&resolve_target(arg))?;
            Ok(())
        }
        "strings" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("strings <target> <pat...>".into()));
            }
            let path = resolve_target(&args[1]);
            globals::run_strings(&path, &args[2..])?;
            Ok(())
        }
        "verify" => {
            let target = args
                .get(1)
                .ok_or_else(|| {
                    DispatchErr::Usage("verify <server|client|client-render|path> [--json] [--emit-rust [path]]".into())
                })?
                .as_str();
            let mut json_mode = false;
            let mut emit_rust_path: Option<PathBuf> = None;
            let mut emit_rust_stdout = false;
            let mut exe_override: Option<String> = None;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--json" => json_mode = true,
                    "--emit-rust" => {
                        if let Some(next) = args.get(i + 1) {
                            if !next.starts_with('-') {
                                emit_rust_path = Some(PathBuf::from(next));
                                i += 2;
                                continue;
                            }
                        }
                        emit_rust_stdout = true;
                    }
                    s if !s.starts_with('-') && exe_override.is_none() => {
                        exe_override = Some(s.to_string());
                    }
                    other => {
                        return Err(DispatchErr::Usage(format!("unknown verify arg '{other}'")));
                    }
                }
                i += 1;
            }
            match target {
                "client-render" => {
                    let exe_path = resolve_target(exe_override.as_deref().unwrap_or("client"));
                    client_render::run_verify_client_render(
                        &exe_path,
                        json_mode,
                        emit_rust_path.as_deref(),
                        emit_rust_stdout,
                    )?;
                }
                "client" => {
                    let exe_path = resolve_target(exe_override.as_deref().unwrap_or("client"));
                    client_render::run_verify_client(&exe_path, json_mode)?;
                }
                "server" => {
                    disasm::run_verify(&resolve_target("server"))?;
                }
                other => {
                    let path = resolve_target(other);
                    if other.to_ascii_lowercase().contains("arkascended.exe") {
                        client_render::run_verify_client(&path, json_mode)?;
                    } else {
                        disasm::run_verify(&path)?;
                    }
                }
            }
            Ok(())
        }
        "disasm" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("disasm <target> <rva_hex> [--count N]".into()));
            }
            let path = resolve_target(&args[1]);
            let rva = parse_rva(&args[2])?;
            let mut count = 80usize;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--count" {
                    i += 1;
                    count = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(80);
                }
                i += 1;
            }
            disasm::run_disasm(&path, rva, count)?;
            Ok(())
        }
        "fn-info" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("fn-info <target> [--callers] <rva_hex...>".into()));
            }
            let path = resolve_target(&args[1]);
            let mut show_callers = false;
            let mut rvas = Vec::new();
            for a in &args[2..] {
                if a == "--callers" {
                    show_callers = true;
                } else {
                    rvas.push(parse_rva(a)?);
                }
            }
            if rvas.is_empty() {
                return Err(DispatchErr::Usage("fn-info requires at least one RVA".into()));
            }
            disasm::run_fn_info(&path, &rvas, show_callers)?;
            Ok(())
        }
        "annotate" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("annotate <target> <stack-profile.json>".into()));
            }
            disasm::run_annotate_profile(&resolve_target(&args[1]), &PathBuf::from(&args[2]))?;
            Ok(())
        }
        "ptr-xref" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("ptr-xref <target> <rva_hex...>".into()));
            }
            let path = resolve_target(&args[1]);
            let mut rvas = Vec::new();
            for a in &args[2..] {
                rvas.push(parse_rva(a)?);
            }
            disasm::run_ptr_xref(&path, &rvas)?;
            Ok(())
        }
        "rip-xref" => {
            if args.len() < 3 {
                return Err(DispatchErr::Usage("rip-xref <target> <rva_hex...>".into()));
            }
            let path = resolve_target(&args[1]);
            let mut rvas = Vec::new();
            for a in &args[2..] {
                rvas.push(parse_rva(a)?);
            }
            disasm::run_rip_xref(&path, &rvas)?;
            Ok(())
        }
        "profile" => {
            let mut pid: Option<u32> = None;
            let mut duration: u64 = 20;
            let mut interval_ms: u64 = 1000;
            let mut out: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--pid" => {
                        i += 1;
                        pid = args.get(i).and_then(|s| s.parse().ok());
                    }
                    "--duration" => {
                        i += 1;
                        duration = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(20);
                    }
                    "--interval-ms" => {
                        i += 1;
                        interval_ms = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(1000);
                    }
                    "--out" => {
                        i += 1;
                        out = args.get(i).map(PathBuf::from);
                    }
                    other => return Err(DispatchErr::Usage(format!("unknown profile arg '{other}'"))),
                }
                i += 1;
            }
            let Some(p) = pid else {
                return Err(DispatchErr::Usage("profile requires --pid <pid>".into()));
            };
            prof::run_profile(p, duration, interval_ms, out.as_deref())?;
            Ok(())
        }
        other => Err(DispatchErr::Usage(format!("unknown subcommand '{other}'"))),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatchSummary {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub elapsed_ms: f64,
}

/// Execute newline-delimited subcommands in a single process sharing `cache` across every query.
pub fn run_batch_reader<R: BufRead>(reader: R, cache: &mut BatchCache) -> Result<BatchSummary, String> {
    let t0 = Instant::now();
    let mut total = 0usize;
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    for (line_idx, raw_line) in reader.lines().enumerate() {
        let line = raw_line.map_err(|e| format!("read batch line {}: {e}", line_idx + 1))?;
        let Some(tokens) = parse_batch_line(&line) else {
            continue;
        };
        if matches!(tokens[0].as_str(), "--batch" | "batch") {
            failed += 1;
            total += 1;
            eprintln!("ERROR [batch line {}]: nested --batch is not supported", line_idx + 1);
            continue;
        }
        total += 1;
        match dispatch_command(&tokens, cache) {
            Ok(()) => succeeded += 1,
            Err(DispatchErr::Usage(msg)) => {
                failed += 1;
                eprintln!("ERROR [batch line {} usage]: {msg}", line_idx + 1);
            }
            Err(DispatchErr::Runtime(msg)) => {
                failed += 1;
                eprintln!("ERROR [batch line {}]: {msg}", line_idx + 1);
            }
        }
    }

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "=== BATCH DONE ({succeeded}/{total} ok, {failed} failed, {:.1} ms; cache: idx_loads={} idx_hits={} sdk_loads={} sdk_hits={}) ===",
        elapsed_ms,
        cache.index_loads,
        cache.index_hits,
        cache.sdk_loads,
        cache.sdk_hits
    );
    Ok(BatchSummary {
        total,
        succeeded,
        failed,
        elapsed_ms,
    })
}

fn run_batch_arg(src: &str) -> Result<BatchSummary, String> {
    let mut cache = BatchCache::default();
    if src == "-" {
        let stdin = io::stdin();
        run_batch_reader(stdin.lock(), &mut cache)
    } else {
        let file = File::open(src).map_err(|e| format!("open batch file '{src}': {e}"))?;
        run_batch_reader(BufReader::new(file), &mut cache)
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    if matches!(args[0].as_str(), "--batch" | "batch") {
        let Some(src) = args.get(1) else {
            usage();
        };
        match run_batch_arg(src) {
            Ok(summary) if summary.failed == 0 => return,
            Ok(_) => process::exit(1),
            Err(e) => {
                eprintln!("ERROR: {e}");
                process::exit(1);
            }
        }
    }

    let mut cache = BatchCache::default();
    match dispatch_command(&args, &mut cache) {
        Ok(()) => {}
        Err(DispatchErr::Usage(msg)) => {
            eprintln!("Usage error: {msg}");
            usage();
        }
        Err(DispatchErr::Runtime(e)) => {
            eprintln!("ERROR: {e}");
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parse_batch_line_handles_quotes_comments_and_blanks() {
        assert_eq!(parse_batch_line(""), None);
        assert_eq!(parse_batch_line("   # full-line comment"), None);
        assert_eq!(
            parse_batch_line("cvar client \"r.VolumetricCloud\" --limit 5 # inline comment"),
            Some(vec![
                "cvar".to_string(),
                "client".to_string(),
                "r.VolumetricCloud".to_string(),
                "--limit".to_string(),
                "5".to_string(),
            ])
        );
        assert_eq!(
            parse_batch_line("find server 'World Save Complete' --limit 3"),
            Some(vec![
                "find".to_string(),
                "server".to_string(),
                "World Save Complete".to_string(),
                "--limit".to_string(),
                "3".to_string(),
            ])
        );
    }

    #[test]
    fn batch_mode_runs_multiple_queries_in_one_process_with_single_sdk_load() {
        let tmp_path = std::env::temp_dir().join(format!("asatool-batch-sdk-test-{}.json", std::process::id()));
        let sample_sdk = r#"{
          "schema": 1,
          "target": "server",
          "exe_timestamp": "0x69AA0001",
          "exe_size": "0x100000",
          "ue_version": "5.8.3",
          "types": [
            {
              "name": "AActor",
              "kind": "class",
              "super": "",
              "size": 1024,
              "align": 8,
              "flags": 0,
              "fields": [
                {"name": "bHidden", "type": "BoolProperty", "sub": "", "off": 88, "sz": 1, "dim": 1, "flags": 0, "bmask": 1}
              ],
              "funcs": []
            },
            {
              "name": "APrimalDinoCharacter",
              "kind": "class",
              "super": "AActor",
              "size": 4096,
              "align": 16,
              "flags": 0,
              "fields": [
                {"name": "TargetingTeam", "type": "IntProperty", "sub": "", "off": 240, "sz": 4, "dim": 1, "flags": 0, "bmask": -1},
                {"name": "bIsSleeping", "type": "BoolProperty", "sub": "", "off": 244, "sz": 1, "dim": 1, "flags": 0, "bmask": 2}
              ],
              "funcs": [
                {"name": "AbortCurrentMoveTo", "rva": "0x00401000", "flags": 1024, "parms": 0}
              ]
            }
          ]
        }"#;
        std::fs::write(&tmp_path, sample_sdk).expect("write temp sdk json");

        let p = tmp_path.to_string_lossy().replace('\\', "/");
        let batch_script = format!(
            "# 5 SDK queries sharing 1 SdkDb parse\n\
             class \"{p}\" APrimalDinoCharacter\n\
             field \"{p}\" APrimalDinoCharacter::TargetingTeam\n\
             field \"{p}\" APrimalDinoCharacter::bHidden\n\
             ufunc \"{p}\" APrimalDinoCharacter::AbortCurrentMoveTo\n\
             sdk field \"{p}\" bIsSleeping\n\
             \n"
        );

        let mut cache = BatchCache::default();
        let summary =
            run_batch_reader(Cursor::new(batch_script.as_bytes()), &mut cache).expect("batch execution must succeed");

        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(summary.total, 5);
        assert_eq!(summary.succeeded, 5);
        assert_eq!(summary.failed, 0);
        assert_eq!(
            cache.sdk_loads, 1,
            "SDK JSON must be parsed ONCE across all 5 batch queries"
        );
        assert_eq!(cache.sdk_hits, 4, "4 subsequent queries must hit the cached SdkDb");
    }

    #[test]
    fn batch_mode_reports_bad_lines_without_stopping_valid_queries() {
        let tmp_path = std::env::temp_dir().join(format!("asatool-batch-err-test-{}.json", std::process::id()));
        let sample_sdk = r#"{"schema":1,"target":"server","exe_timestamp":"0x1","exe_size":"0x1","ue_version":"5.8.3","types":[{"name":"UObject","kind":"class","super":"","size":40,"align":8,"flags":0,"fields":[],"funcs":[]}]}"#;
        std::fs::write(&tmp_path, sample_sdk).expect("write temp sdk json");

        let p = tmp_path.to_string_lossy().replace('\\', "/");
        let script = format!("bogus_subcommand\nclass \"{p}\" UObject\n");
        let mut cache = BatchCache::default();
        let summary = run_batch_reader(Cursor::new(script.as_bytes()), &mut cache)
            .expect("batch runner returns summary even with line errors");

        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(summary.total, 2);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(cache.sdk_loads, 1);
    }
}
