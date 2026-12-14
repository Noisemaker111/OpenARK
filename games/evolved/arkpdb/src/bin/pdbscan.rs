//! Reads ShooterGame.pdb / ShooterGameServer.pdb + exe + Linux ELF to answer binary, CVar provenance (`parity-cvar`), and world atlas (`atlas`) questions in seconds.
//! Run with no arguments for the list of commands.
use arkpdb::compact_symbols::{collect_referenced_symbols, extract_from_pdb};
use arkpdb::filter::{DisasmFilter, LineSpec};
use arkpdb::image::{self, resolve_pdb_arg};
use arkpdb::{atlas, linux_bin_index, linux_index, out, outln, parity, query, sdk, types, win_index};
use pdb::{FallibleIterator, PDB};
use std::fs::File;
use std::path::{Path, PathBuf};

const USAGE: &str = "pdbscan <pdb|client|server|payload> <command> [args...]   (payload = ark_payload.pdb + .dll beside this pdbscan)
  index [exe] [--rebuild] [--linux]             build/verify persistent hash-keyed index (+ SDK type index)
  sdk dump [--class <Filter>] [--json] [--out <file>] [--direct] [--rebuild]
                                                dump complete class layout(s) (fields, inheritance, vtable) from SDK index
  sdk diff <ClassName> [--other <pdb>] [--json] [--all] [--rebuild]
                                                compare client vs server PDB layouts side-by-side
  sdk search-field <pattern> [--class <Filter>] [--json] [--limit N] [--all] [--rebuild]
                                                instant cross-class field search across all indexed classes
  find <text> [--lines <N|a:b>] [--match <pat>] [--context N]
                                                symbols (RVA + mangled + demangled) matching text (indexed by default)
  class <Name> [--match <pat>] [--lines <N|a:b>] [--context N]
                                                class fields with offsets, sizes, virtuals (SDK-indexed by default)
  enum <Name> | sym <0xRVA...>                 enum values | owning function+offset per RVA (crash frames)
  vtable [exe] <ClassName|mangled> [--slot 0x3d8|123] [--lines <N|a:b>] [--match <pat>]
                                                each slot of a vtable (supports plain class names & multiple inheritance)
  field [exe] <Class::Field|Class+0xOff> [--all]  who reads/writes a class field, ranked by class
  calls [exe] <fn> [--depth N] [--all]          what function F calls (callees)
  callers [exe] <fn> [--depth N] [--all]        who calls function F (+ vtable slots)
  cg [exe] <fn> [--depth N] [--all]             call graph both ways (callers + callees)
  ini [exe] <key> [--all]                       where a config/ini string or property is read & stored
  summary [exe] <fn> [--class A,B] [--all]      readable summary: fields by name, calls, strings, consts, branches
  linux [exe] <fn|0xaddr> [--disasm [N]] [--annotate] [--sdk P] [--lines <N|a:b>] [--match <pat>] [--context N] [--map P] [--elf P] [--refresh]
                                                locate Windows fn in stripped Linux server (map + strings/calls/vtables/consts; --annotate names [reg+0xXX] fields)
  linux-index [--out <file>] [--map P] [--elf P] [--with-win|--no-win] [--refresh]
                                                dump all mapped Linux functions (addr, size, 16B prologue hex, strings, optional Win RVA) as JSON
  xref [exe] <text> [--lines <N|a:b>] [--match <pat>] [--context N]
                                                every function referencing a string containing text
  xrefs [exe] <sym|0xRVA> [--len N] [--all]     every call/jump/read/write/lea of a function or data global
  bytes [exe] <sym|0xRVA> [len]                 raw bytes at an address (+ a Rust &[u8] const), symbol or not
  disasm [exe] <symbol|0xRVA> [n] [--lines <N|a:b>] [--match <pat>] [--context N]
                                                disassembly of up to n functions with calls/strings/floats named
  modules [--size] [--funcs <tsv>]              object files grouped by engine module (--size: functions, code bytes;
                                                --funcs: every function as module, bytes, name)
  export-symbols [exe] <out.bin> [--src <dir>] [--json <out.json>]
                                                extract compact PE-keyed ark_symbols.bin from PDB
  parity-cvar [--ark-dir <dir>] [--out <file>] [--json] [--filter <pat>] [--class <Class>]
                                                classify shipped ASE CVars from PDB/EXE + BaseScalability.ini/DefaultEngine.ini into 6 provenance tiers
  atlas [--ark-dir <dir>] [--out <file>] [--json]
                                                scan Content/Maps/ & WorldSettingsOverrides/ offline into target/pdbscan-index/ase-world-atlas.json
  gen                                           (build use) generated bindings";

/// If `rest[0]` names an `.exe`/`.dll`, consume it; otherwise the image beside `pdb_path` (`.exe`, else `.dll`).
fn split_optional_exe<'a>(pdb_path: &Path, rest: &'a [String]) -> (PathBuf, &'a [String]) {
    if let Some(first) = rest.first() {
        if image::is_image_path(first) {
            return (PathBuf::from(first), &rest[1..]);
        }
    }
    (image::image_for_pdb(pdb_path), rest)
}

/// The text of a string literal at this RVA, UTF-16 or ANSI, if it looks like one.
fn string_at(pe: &object::read::pe::PeFile64, base: u64, rva: u32) -> Option<String> {
    use object::{Object, ObjectSection};
    let sec = pe.sections().find(|s| {
        let a = (s.address() - base) as u32;
        rva >= a && rva < a + s.size() as u32
    })?;
    let d = sec.data().ok()?;
    let b = d.get((rva - (sec.address() - base) as u32) as usize..)?;
    if let Some(w) = arkpdb::scan::read_text_unit(b, 2, 3, 200) {
        return Some(format!("L\"{w}\""));
    }
    arkpdb::scan::read_text_unit(b, 1, 3, 200).map(|s| format!("\"{s}\""))
}

fn load_types_from_pdb(pdb_path: &Path) -> pdb::Result<(pdb::PDB<'static, File>, Vec<u8>)> {
    let mut pdb = PDB::open(File::open(pdb_path)?)?;
    let raw_tpi = types::read_raw_tpi(&mut pdb)?;
    Ok((pdb, raw_tpi))
}

fn build_types<'s>(info: &'s pdb::TypeInformation<'_>, raw_tpi: Vec<u8>) -> pdb::Result<types::Types<'s>> {
    types::Types::new(info, raw_tpi)
}

fn parse_filter_flag(args: &[String], i: &mut usize, filter: &mut DisasmFilter) -> Result<bool, String> {
    let a = args[*i].as_str();
    if let Some(val) = a.strip_prefix("--lines=") {
        filter.lines = Some(LineSpec::parse(val)?);
        return Ok(true);
    }
    if let Some(val) = a.strip_prefix("--match=") {
        filter.pattern = Some(val.to_string());
        return Ok(true);
    }
    if let Some(val) = a.strip_prefix("--context=") {
        filter.context = val
            .parse::<usize>()
            .map_err(|_| format!("invalid --context value {val:?}"))?;
        return Ok(true);
    }
    match a {
        "--lines" | "-n" => {
            *i += 1;
            let val = args
                .get(*i)
                .ok_or_else(|| "missing value for --lines".to_string())?;
            filter.lines = Some(LineSpec::parse(val)?);
            Ok(true)
        }
        "--match" | "-m" => {
            *i += 1;
            let val = args
                .get(*i)
                .ok_or_else(|| "missing value for --match".to_string())?;
            filter.pattern = Some(val.clone());
            Ok(true)
        }
        "--context" | "-C" => {
            *i += 1;
            let val = args
                .get(*i)
                .ok_or_else(|| "missing value for --context".to_string())?;
            filter.context = val
                .parse::<usize>()
                .map_err(|_| format!("invalid --context value {val:?}"))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn emit_filtered_lines(body: &[String], filter: &DisasmFilter, empty_unit: &str) {
    if filter.is_empty() {
        for line in body {
            outln!("{line}");
        }
        return;
    }
    let applied = filter.apply(body);
    for line in &applied.lines {
        outln!("{line}");
    }
    if filter.pattern.is_some() && applied.total_matches == 0 {
        outln!(
            "  (no {empty_unit} matched {:?} out of {} total)",
            filter.pattern.as_deref().unwrap_or(""),
            applied.total_lines
        );
    } else if applied.truncated {
        outln!("  ... (truncated at {} lines)", applied.lines.len());
    }
}

fn format_indexed_class_lines(cls: &sdk::ResolvedClass) -> Vec<String> {
    let mut body = Vec::new();
    for (off, b) in &cls.bases {
        body.push(format!("  base +{off:#x} {b}"));
    }
    for f in &cls.fields {
        let bf = f
            .bitfield
            .map(|(pos, len)| format!(" : bit {pos}..{}", pos + len))
            .unwrap_or_default();
        body.push(format!(
            "  +{:#06x} {} {}{}  (Some({}) bytes)",
            f.offset, f.ty_name, f.name, bf, f.size
        ));
    }
    for m in &cls.virtuals {
        body.push(format!("  [{:3}] {}", m.slot, m.signature));
    }
    body
}

fn main() -> pdb::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 && (args[1] == "parity-cvar" || args[1] == "atlas") {
        let pdb_path = resolve_pdb_arg("client");
        let cmd = args[1].as_str();
        let rest = &args[2..];
        match cmd {
            "parity-cvar" => {
                let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
                parity::cmd_parity_cvar(&pdb_path, &exe_path, "client", rem);
            }
            "atlas" => {
                atlas::cmd_atlas(&pdb_path, rest);
            }
            _ => unreachable!(),
        }
        return Ok(());
    }
    if args.len() < 3 {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let pdb_path = resolve_pdb_arg(args[1].as_str());
    let cmd = args[2].as_str();
    let rest = &args[3..];

    match cmd {
        "parity-cvar" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            parity::cmd_parity_cvar(&pdb_path, &exe_path, args[1].as_str(), rem);
        }
        "atlas" => {
            atlas::cmd_atlas(&pdb_path, rest);
        }
        "sdk" => {
            sdk::cmd_sdk(&pdb_path, rest, resolve_pdb_arg);
        }
        "linux-index" => {
            linux_bin_index::cmd_linux_index(&pdb_path, rest);
        }
        "index" => {
            let (exe_path, flags) = split_optional_exe(&pdb_path, rest);
            let rebuild = flags.iter().any(|a| a == "--rebuild" || a == "--refresh");
            let want_linux = flags.iter().any(|a| a == "--linux");
            let widx = win_index::load_or_build(&pdb_path, &exe_path, rebuild).unwrap_or_else(|e| {
                eprintln!("index failed: {e}");
                std::process::exit(1);
            });
            outln!(
                "win index ready: {} funcs, {} strings, {} field offsets, {} vtables (hash {})",
                widx.funcs.len(),
                widx.literals.len(),
                widx.field_buckets.len(),
                widx.vtables.len(),
                win_index::hex_short(&widx.exe_hash)
            );
            let sidx = sdk::load_or_build(&pdb_path, rebuild).unwrap_or_else(|e| {
                eprintln!("sdk index failed: {e}");
                std::process::exit(1);
            });
            outln!(
                "sdk index ready: {} classes, {} fields, {} virtuals (fp {})",
                sidx.classes.len(),
                sidx.fields.len(),
                sidx.virtuals.len(),
                win_index::hex_short(&sidx.pdb_fp)
            );
            if want_linux {
                let map_p = linux_index::ensure_map(None, rebuild).expect("linux map");
                let lmap = linux_index::LinuxMap::load(&map_p).expect("parse map");
                let elf_p = linux_index::ensure_elf(None, rebuild).expect("linux elf");
                let lidx = linux_index::load_or_build_linux(&elf_p, rebuild).expect("linux index");
                outln!(
                    "linux index ready: {} funcs, {} strings, {} vtables, {} map entries (hash {})",
                    lidx.funcs.len(),
                    lidx.literals.len(),
                    lidx.vtables.len(),
                    lmap.by_addr.len(),
                    win_index::hex_short(&lidx.elf_hash)
                );
            }
        }
        "field" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut show_all = false;
            let mut pos: Vec<&str> = Vec::new();
            for a in rem {
                if a == "--all" {
                    show_all = true;
                } else {
                    pos.push(a.as_str());
                }
            }
            if pos.is_empty() {
                eprintln!("usage: pdbscan <pdb|server|client> field [exe] <Class::Field|Class+0xOff> [--all]");
                std::process::exit(2);
            }
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            query::cmd_field(&widx, &t, &exe_path, pos[0], pos.get(1).copied(), show_all);
        }
        "calls" | "callers" | "cg" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut depth = 1usize;
            let mut show_all = false;
            let mut query: Option<&str> = None;
            let mut i = 0;
            while i < rem.len() {
                match rem[i].as_str() {
                    "--depth" | "-d" => {
                        i += 1;
                        if let Some(v) = rem.get(i).and_then(|s| s.parse().ok()) {
                            depth = v;
                        }
                    }
                    "--all" => show_all = true,
                    s if query.is_none() => query = Some(s),
                    _ => {}
                }
                i += 1;
            }
            let Some(q) = query else {
                eprintln!("usage: pdbscan <pdb|server|client> {cmd} [exe] <fn> [--depth N] [--all]");
                std::process::exit(2);
            };
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let want_callers = cmd == "callers" || cmd == "cg";
            let want_callees = cmd == "calls" || cmd == "cg";
            query::cmd_callgraph(&widx, q, want_callers, want_callees, depth, show_all);
        }
        "ini" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut show_all = false;
            let mut query: Option<&str> = None;
            for a in rem {
                if a == "--all" {
                    show_all = true;
                } else if query.is_none() {
                    query = Some(a.as_str());
                }
            }
            let Some(q) = query else {
                eprintln!("usage: pdbscan <pdb|server|client> ini [exe] <key> [--all]");
                std::process::exit(2);
            };
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            query::cmd_ini(&widx, &t, q, show_all);
        }
        "sym" => query::cmd_sym(&pdb_path, rest),
        "xrefs" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            query::cmd_xrefs(&pdb_path, &exe_path, rem);
        }
        "bytes" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            query::cmd_bytes(&pdb_path, &exe_path, rem);
        }
        "summary" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut show_all = false;
            let mut extra_classes: Vec<String> = Vec::new();
            let mut query: Option<&str> = None;
            let mut i = 0;
            while i < rem.len() {
                match rem[i].as_str() {
                    "--all" => show_all = true,
                    "--class" | "-c" => {
                        i += 1;
                        if let Some(cs) = rem.get(i) {
                            for c in cs.split(',') {
                                let c = c.trim();
                                if !c.is_empty() {
                                    extra_classes.push(c.to_string());
                                }
                            }
                        }
                    }
                    s if query.is_none() => query = Some(s),
                    _ => {}
                }
                i += 1;
            }
            let Some(q) = query else {
                eprintln!("usage: pdbscan <pdb|server|client> summary [exe] <fn> [--class A,B] [--all]");
                std::process::exit(2);
            };
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            query::cmd_summary(&widx, &t, &exe_path, q, &extra_classes, show_all);
        }
        "linux" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut map_ov: Option<PathBuf> = None;
            let mut elf_ov: Option<PathBuf> = None;
            let mut sdk_ov: Option<PathBuf> = None;
            let mut want_disasm = false;
            let mut want_annotate = false;
            let mut disasm_pos_lines: Option<usize> = None;
            let mut filter = DisasmFilter::default();
            let mut refresh = false;
            let mut query: Option<&str> = None;
            let mut i = 0;
            while i < rem.len() {
                match parse_filter_flag(rem, &mut i, &mut filter) {
                    Ok(true) => {
                        i += 1;
                        continue;
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(2);
                    }
                    Ok(false) => {}
                }
                match rem[i].as_str() {
                    "--map" => {
                        i += 1;
                        if let Some(p) = rem.get(i) {
                            map_ov = Some(PathBuf::from(p));
                        }
                    }
                    "--elf" => {
                        i += 1;
                        if let Some(p) = rem.get(i) {
                            elf_ov = Some(PathBuf::from(p));
                        }
                    }
                    "--sdk" => {
                        i += 1;
                        if let Some(p) = rem.get(i) {
                            sdk_ov = Some(PathBuf::from(p));
                            want_annotate = true;
                        }
                    }
                    "--annotate" => want_annotate = true,
                    "--refresh" => refresh = true,
                    "--disasm" => {
                        want_disasm = true;
                        if let Some(v) = rem.get(i + 1).and_then(|s| s.parse::<usize>().ok()) {
                            i += 1;
                            disasm_pos_lines = Some(v);
                        }
                    }
                    s if !s.starts_with('-') && query.is_none() => query = Some(s),
                    other => {
                        eprintln!("unknown option {other:?}\nusage: pdbscan <pdb|server> linux [exe] <fn|0xaddr> [--disasm [N]] [--annotate] [--sdk P] [--lines <N|a:b>] [--match <pat>] [--context N] [--map P] [--elf P] [--refresh]");
                        std::process::exit(2);
                    }
                }
                i += 1;
            }
            let Some(q) = query else {
                eprintln!("usage: pdbscan <pdb|server> linux [exe] <fn|0xaddr> [--disasm [N]] [--annotate] [--sdk P] [--lines <N|a:b>] [--match <pat>] [--context N] [--map P] [--elf P] [--refresh]");
                std::process::exit(2);
            };
            let disasm_filter = if want_disasm {
                if filter.lines.is_none() {
                    if let Some(n) = disasm_pos_lines {
                        filter.lines = Some(LineSpec::Count(n));
                    } else if filter.pattern.is_none() {
                        filter.lines = Some(LineSpec::Count(120));
                    }
                }
                Some(filter)
            } else {
                None
            };
            let annotator = if want_annotate {
                let loaded = linux_bin_index::ReflectAnnotator::load_default(sdk_ov.as_deref());
                if loaded.is_none() {
                    eprintln!("[pdbscan] --annotate: linux-reflect-sdk.json not found (run `bun tools/ark-sdk.ts dump-linux`)");
                }
                loaded
            } else {
                None
            };
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            query::cmd_linux(
                &widx,
                q,
                map_ov.as_deref(),
                elf_ov.as_deref(),
                disasm_filter.as_ref(),
                annotator.as_ref(),
                refresh,
            );
        }
        "modules" => {
            let funcs_out = rest.iter().position(|a| a == "--funcs").and_then(|i| rest.get(i + 1)).map(PathBuf::from);
            arkpdb::modules::print_modules(&pdb_path, rest.iter().any(|a| a == "--size"), funcs_out.as_deref())?;
        }
        "find" => {
            let mut needle: Option<&str> = None;
            let mut filter = DisasmFilter::default();
            let mut i = 0;
            while i < rest.len() {
                match parse_filter_flag(rest, &mut i, &mut filter) {
                    Ok(true) => {
                        i += 1;
                        continue;
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(2);
                    }
                    Ok(false) => {}
                }
                if !rest[i].starts_with('-') && needle.is_none() {
                    needle = Some(rest[i].as_str());
                } else {
                    eprintln!("unknown option {:?}\n{USAGE}", rest[i]);
                    std::process::exit(2);
                }
                i += 1;
            }
            let Some(needle) = needle else {
                eprintln!("{USAGE}");
                std::process::exit(2);
            };
            let exe_path = image::image_for_pdb(&pdb_path);
            // Indexed mode is always the default when the sibling exe exists (auto-builds once if missing).
            if exe_path.exists() {
                if let Ok(widx) = win_index::load_or_build(&pdb_path, &exe_path, false) {
                    let nl = needle.to_ascii_lowercase();
                    let mut matches: Vec<String> = Vec::new();
                    for f in &widx.funcs {
                        if f.mangled.contains(needle)
                            || f.pretty.contains(needle)
                            || f.pretty.to_ascii_lowercase().contains(&nl)
                        {
                            matches.push(format!("{:08x} {}  ; {}", f.rva, f.mangled, f.pretty));
                        }
                    }
                    if !matches.is_empty() || needle.contains("::") {
                        emit_filtered_lines(&matches, &filter, "symbols");
                        return Ok(());
                    }
                }
            }
            // Fallback raw PDB public scan (also catches data/vtable symbols like ??_7)
            let mut pdb = PDB::open(File::open(&pdb_path)?)?;
            let map = pdb.address_map()?;
            let syms = pdb.global_symbols()?;
            let mut it = syms.iter();
            let mut raw_matches: Vec<String> = Vec::new();
            while let Some(s) = it.next()? {
                if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                    let n = p.name.to_string();
                    if n.contains(needle) {
                        let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
                        raw_matches.push(format!("{rva:08x} {n}"));
                    }
                }
            }
            emit_filtered_lines(&raw_matches, &filter, "symbols");
        }
        "vtable" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut target_sym: Option<&str> = None;
            let mut filter = DisasmFilter::default();
            // `--slot 0x3d8` (byte offset, as in `call [rax+3D8h]`) or `--slot 123` (index).
            let mut only_slot: Option<usize> = None;
            let mut i = 0;
            while i < rem.len() {
                match parse_filter_flag(rem, &mut i, &mut filter) {
                    Ok(true) => {
                        i += 1;
                        continue;
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(2);
                    }
                    Ok(false) => {}
                }
                if rem[i] == "--slot" {
                    i += 1;
                    only_slot = rem.get(i).and_then(|v| {
                        let hex = v.strip_prefix("0x").or_else(|| v.strip_suffix('h'));
                        match hex {
                            Some(h) => usize::from_str_radix(h, 16).ok().map(|b| b / 8),
                            None => v.parse().ok(),
                        }
                    });
                    if only_slot.is_none() {
                        eprintln!("--slot takes a byte offset (0x3d8) or a slot index (123)");
                        std::process::exit(2);
                    }
                } else if !rem[i].starts_with('-') && target_sym.is_none() {
                    target_sym = Some(rem[i].as_str());
                } else {
                    eprintln!("unknown option {:?}\nusage: pdbscan <pdb|client|server> vtable [exe] <ClassName|mangled> [--lines <N|a:b>] [--match <pat>]", rem[i]);
                    std::process::exit(2);
                }
                i += 1;
            }
            let Some(target_sym) = target_sym else {
                eprintln!("usage: pdbscan <pdb|client|server> vtable [exe] <ClassName|mangled> [--lines <N|a:b>] [--match <pat>]");
                std::process::exit(2);
            };
            let res = win_index::query_vtables_fast(&pdb_path, &exe_path, target_sym).unwrap_or_else(|e| {
                eprintln!("vtable query failed: {e}");
                std::process::exit(1);
            });
            match res {
                win_index::FastVtableResult::Matched(vts) => {
                    for (vi, vt) in vts.iter().enumerate() {
                        if vi > 0 {
                            outln!();
                        }
                        let dem_vt = win_index::demangle_full(&vt.name);
                        outln!(
                            "{dem_vt}  ({}, rva {:08x}, {} slots)",
                            vt.name,
                            vt.rva,
                            vt.slot_mangled.len()
                        );
                        if let Some(s) = only_slot {
                            match vt.slot_mangled.get(s) {
                                Some(m) => outln!("{s:4} (+{:#x}) {}", s * 8, win_index::demangle_full(m)),
                                None => outln!("  (slot {s} is past this vtable's {} slots)", vt.slot_mangled.len()),
                            }
                        } else if filter.is_empty() {
                            for (slot, mangled) in vt.slot_mangled.iter().enumerate() {
                                let pretty = win_index::demangle_full(mangled);
                                outln!("{slot:4} {pretty}");
                            }
                        } else {
                            let all_lines: Vec<String> = vt
                                .slot_mangled
                                .iter()
                                .enumerate()
                                .map(|(slot, mangled)| {
                                    format!("{slot:4} {}", win_index::demangle_full(mangled))
                                })
                                .collect();
                            let applied = filter.apply(&all_lines);
                            for line in &applied.lines {
                                outln!("{line}");
                            }
                            if filter.pattern.is_some() && applied.total_matches == 0 {
                                outln!(
                                    "  (no slots matched {:?} out of {} slots)",
                                    filter.pattern.as_deref().unwrap_or(""),
                                    applied.total_lines
                                );
                            } else if applied.truncated {
                                outln!("  ... (truncated at {} lines)", applied.lines.len());
                            }
                        }
                    }
                }
                win_index::FastVtableResult::Ambiguous(cands) => {
                    outln!("Multiple classes match {target_sym:?} ({} vtables):", cands.len());
                    for v in cands.iter().take(30) {
                        outln!(
                            "  {}  ({}, rva {:08x}, {} slots)",
                            v.class_name,
                            v.name,
                            v.rva,
                            v.slots_len
                        );
                    }
                    if cands.len() > 30 {
                        outln!("  ... (+{} more; pass a more specific class name)", cands.len() - 30);
                    }
                }
                win_index::FastVtableResult::NotFound(sugg) => {
                    if sugg.is_empty() {
                        eprintln!("vtable {target_sym:?} not found");
                    } else {
                        eprintln!(
                            "vtable {target_sym:?} not found (did you mean: {}?)",
                            sugg.join(", ")
                        );
                    }
                    std::process::exit(1);
                }
            }
        }
        "class" => {
            let mut class_name: Option<&str> = None;
            let mut filter = DisasmFilter::default();
            let mut i = 0;
            while i < rest.len() {
                match parse_filter_flag(rest, &mut i, &mut filter) {
                    Ok(true) => {
                        i += 1;
                        continue;
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(2);
                    }
                    Ok(false) => {}
                }
                if !rest[i].starts_with('-') && class_name.is_none() {
                    class_name = Some(rest[i].as_str());
                } else {
                    eprintln!("unknown option {:?}\n{USAGE}", rest[i]);
                    std::process::exit(2);
                }
                i += 1;
            }
            let Some(class_name) = class_name else {
                eprintln!("{USAGE}");
                std::process::exit(2);
            };
            // Fast indexed path via cached `.sdkidx` (sub-100ms); falls back to raw PDB only on miss/non-class types.
            if let Ok(sidx) = sdk::load_or_build(&pdb_path, false) {
                if let Some(cid) = sidx.class_by_name(class_name) {
                    let resolved = sidx.resolve_class(cid, true);
                    outln!("{} size=Some({})", resolved.name, resolved.size);
                    let body = format_indexed_class_lines(&resolved);
                    emit_filtered_lines(&body, &filter, "members");
                    return Ok(());
                }
            }
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            let Some(c) = t.def(class_name) else {
                eprintln!("no class {class_name}");
                return Ok(());
            };
            outln!("{class_name} size={:?}", t.size(c));
            let mut body: Vec<String> = Vec::new();
            for (off, b) in t.bases(c) {
                body.push(format!("  base +{off:#x} {}", t.name(b)));
            }
            for f in t.fields(c) {
                body.push(format!(
                    "  +{:#06x} {} {}  ({:?} bytes)",
                    f.offset,
                    t.name(f.ty),
                    f.name,
                    t.size(f.ty)
                ));
            }
            for m in t.introduced_virtuals(c) {
                let a: Vec<String> = m.args.iter().map(|&a| t.name(a)).collect();
                body.push(format!("  [{:3}] {} {}({})", m.slot, t.name(m.ret), m.name, a.join(", ")));
            }
            emit_filtered_lines(&body, &filter, "members");
        }
        "enum" => {
            if rest.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            match t.def(&rest[0]) {
                Some(e) => t.enumerators(e).iter().for_each(|(n, v)| outln!("{v:6} {n}")),
                None => eprintln!("no enum {}", rest[0]),
            }
        }
        "map" | "prologue" => match if cmd == "map" { arkpdb::map::command(&pdb_path, rest) } else { arkpdb::prologue::command(rest) } {
            Ok(summary) => outln!("{summary}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(if e.starts_with("usage") { 2 } else { 1 });
            }
        },
        "gen" => {
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            match arkpdb::bindings::generate(&t) {
                Ok(s) => out!("{s}"),
                Err(e) => eprintln!("{e}"),
            }
        }
        "disasm" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut target: Option<&str> = None;
            let mut max: usize = 4;
            let mut max_set = false;
            let mut filter = DisasmFilter::default();
            let mut i = 0;
            while i < rem.len() {
                match parse_filter_flag(rem, &mut i, &mut filter) {
                    Ok(true) => {
                        i += 1;
                        continue;
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(2);
                    }
                    Ok(false) => {}
                }
                let a = rem[i].as_str();
                if a.starts_with('-') {
                    eprintln!("unknown option {a:?}\nusage: pdbscan <pdb|client|server> disasm [exe] <symbol|0xRVA> [n] [--lines <N|a:b>] [--match <pat>] [--context N]");
                    std::process::exit(2);
                } else if target.is_none() {
                    target = Some(a);
                } else if !max_set {
                    if let Ok(m) = a.parse::<usize>() {
                        max = m;
                        max_set = true;
                    } else {
                        eprintln!("unexpected argument {a:?}");
                        std::process::exit(2);
                    }
                } else {
                    eprintln!("unexpected argument {a:?}");
                    std::process::exit(2);
                }
                i += 1;
            }
            let Some(target) = target else {
                eprintln!("usage: pdbscan <pdb|client|server> disasm [exe] <symbol|0xRVA> [n] [--lines <N|a:b>] [--match <pat>] [--context N]");
                std::process::exit(2);
            };
            use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, IntelFormatter};
            use object::{Object, ObjectSection};
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let exe = std::fs::read(&exe_path).expect("read exe");
            let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse pe");
            let base = pe.relative_address_base();

            let hits = widx.resolve_funcs(target, max);
            if hits.is_empty() {
                eprintln!("no function matches {target:?}");
                return Ok(());
            }
            let decode_cap = filter.decode_limit();
            for fid in hits {
                let f = &widx.funcs[fid];
                let rva = f.rva;
                let Some(sec) = pe.sections().find(|s| {
                    let a = (s.address() - base) as u32;
                    rva >= a && rva < a + s.size() as u32
                }) else { continue };
                let d = sec.data().expect("section");
                let off = (rva - (sec.address() - base) as u32) as usize;
                let len = (f.size as usize).min(d.len().saturating_sub(off));
                outln!("\n{rva:08x} {}  (size {:#x})", win_index::demangle_full(&f.mangled), f.size);
                let mut dec = Decoder::with_ip(64, &d[off..off + len], base + rva as u64, DecoderOptions::NONE);
                let mut fmt = IntelFormatter::new();
                let mut text = String::new();
                let mut ins = Instruction::default();
                let mut decoded_lines: Vec<String> = Vec::new();
                let mut stopped_early = false;
                while dec.can_decode() {
                    if let Some(cap) = decode_cap {
                        if decoded_lines.len() >= cap {
                            stopped_early = true;
                            break;
                        }
                    }
                    dec.decode_out(&mut ins);
                    text.clear();
                    fmt.format(&ins, &mut text);
                    let mut note = String::new();
                    let target_addr = if ins.is_call_near() || ins.is_jmp_near() {
                        Some(ins.near_branch_target())
                    } else if ins.is_ip_rel_memory_operand() {
                        Some(ins.ip_rel_memory_address())
                    } else {
                        None
                    };
                    if let Some(t) = target_addr {
                        let tr = t.wrapping_sub(base) as u32;
                        if let Some(s) = ins.is_ip_rel_memory_operand().then(|| string_at(&pe, base, tr)).flatten() {
                            note = format!("  ; {s}");
                        } else if let Some(tfid) = widx.func_by_rva(tr) {
                            note = format!("  ; {}", widx.funcs[tfid].pretty);
                        } else if ins.is_ip_rel_memory_operand() {
                            if let Some(ptr) = pe.sections().find_map(|s| {
                                let a = (s.address() - base) as u32;
                                (tr >= a && tr + 8 <= a + s.size() as u32).then(|| {
                                    let sd = s.data().ok()?;
                                    let o = (tr - a) as usize;
                                    sd.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                                })?
                            }) {
                                if let Some(tfid) = widx.func_by_rva(ptr.wrapping_sub(base) as u32) {
                                    note = format!("  ; -> {}", widx.funcs[tfid].pretty);
                                }
                            }
                        }
                    }
                    let line = format!("  {:08x} {text}{note}", ins.ip().wrapping_sub(base));
                    if filter.is_empty() {
                        outln!("{line}");
                    } else {
                        decoded_lines.push(line);
                    }
                    if ins.mnemonic() == iced_x86::Mnemonic::Int3 {
                        break;
                    }
                }
                if !filter.is_empty() {
                    let applied = filter.apply(&decoded_lines);
                    for line in &applied.lines {
                        outln!("{line}");
                    }
                    if filter.pattern.is_some() && applied.total_matches == 0 {
                        outln!(
                            "  (no instructions matched {:?} out of {} decoded)",
                            filter.pattern.as_deref().unwrap_or(""),
                            applied.total_lines
                        );
                    } else if stopped_early || applied.truncated {
                        outln!("  ... (truncated at {} lines)", applied.lines.len());
                    }
                }
            }
        }
        "xref" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            let mut needle: Option<&str> = None;
            let mut filter = DisasmFilter::default();
            let mut i = 0;
            while i < rem.len() {
                match parse_filter_flag(rem, &mut i, &mut filter) {
                    Ok(true) => {
                        i += 1;
                        continue;
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(2);
                    }
                    Ok(false) => {}
                }
                if !rem[i].starts_with('-') && needle.is_none() {
                    needle = Some(rem[i].as_str());
                } else {
                    eprintln!("unknown option {:?}\n{USAGE}", rem[i]);
                    std::process::exit(2);
                }
                i += 1;
            }
            let Some(needle) = needle else {
                eprintln!("{USAGE}");
                std::process::exit(2);
            };
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let mut matched = 0usize;
            let mut lines: Vec<String> = Vec::new();
            for (lid, lit) in widx.literals.iter().enumerate() {
                if lit.text.contains(needle) {
                    matched += 1;
                    let prefix = if lit.is_wide { "L" } else { "" };
                    lines.push(format!("{:08x} {prefix}{:?}", lit.rva, lit.text));
                    for &(fid, ins_rva) in widx.lit_xrefs(lid) {
                        let f = &widx.funcs[fid as usize];
                        lines.push(format!("  {ins_rva:08x} {}+{:#x}", f.pretty, ins_rva.saturating_sub(f.rva)));
                    }
                }
            }
            if matched == 0 {
                outln!("no string contains {needle:?}");
            } else {
                emit_filtered_lines(&lines, &filter, "xrefs");
            }
        }
        "export-symbols" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            if rem.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            let out_bin = PathBuf::from(&rem[0]);
            let mut src_dirs: Vec<PathBuf> = Vec::new();
            let mut out_json: Option<PathBuf> = None;
            let mut i = 1usize;
            while i < rem.len() {
                match rem[i].as_str() {
                    "--src" if i + 1 < rem.len() => {
                        src_dirs.push(PathBuf::from(&rem[i + 1]));
                        i += 2;
                    }
                    "--json" if i + 1 < rem.len() => {
                        out_json = Some(PathBuf::from(&rem[i + 1]));
                        i += 2;
                    }
                    other => {
                        eprintln!("unknown export-symbols flag {other}");
                        std::process::exit(2);
                    }
                }
            }
            if src_dirs.is_empty() {
                src_dirs.push(PathBuf::from("crates/ark-render/src"));
                src_dirs.push(PathBuf::from("crates/ark-render/examples/benchcheck.rs"));
            }
            let src_refs: Vec<&Path> = src_dirs.iter().map(PathBuf::as_path).collect();
            let (exact, prefixes) = collect_referenced_symbols(&src_refs).unwrap_or_else(|e| {
                eprintln!("scan sources failed: {e}");
                std::process::exit(1);
            });
            let t0 = std::time::Instant::now();
            let table = extract_from_pdb(&exe_path, &pdb_path, &exact, &prefixes).unwrap_or_else(|e| {
                eprintln!("extract symbols failed: {e}");
                std::process::exit(1);
            });
            let bin_bytes = table.save_to_file(&out_bin).unwrap_or_else(|e| {
                eprintln!("write {} failed: {e}", out_bin.display());
                std::process::exit(1);
            });
            if let Some(jp) = out_json {
                std::fs::write(&jp, table.to_json()).unwrap_or_else(|e| {
                    eprintln!("write {} failed: {e}", jp.display());
                    std::process::exit(1);
                });
            }
            let pdb_bytes = std::fs::metadata(&pdb_path).map(|m| m.len()).unwrap_or(0);
            let ratio = if bin_bytes > 0 { pdb_bytes as f64 / bin_bytes as f64 } else { 0.0 };
            outln!(
                "exported {} symbols (scanned {} exact + {} prefixes) -> {} ({} bytes / {:.2} KB vs {:.2} MB PDB = {:.0}x smaller, PE ts={:#010x} img={:#010x}) in {:?}",
                table.symbols.len(),
                exact.len(),
                prefixes.len(),
                out_bin.display(),
                bin_bytes,
                bin_bytes as f64 / 1024.0,
                pdb_bytes as f64 / 1_048_576.0,
                ratio,
                table.pe.time_date_stamp,
                table.pe.size_of_image,
                t0.elapsed(),
            );
        }
        other => {
            eprintln!("unknown command {other}\n{USAGE}");
            std::process::exit(2);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_filter_flags_handles_inline_and_separate_forms() {
        let args: Vec<String> = vec![
            "--lines=10:25".into(),
            "--match".into(),
            "Tick|BeginPlay".into(),
            "-C".into(),
            "2".into(),
        ];
        let mut filter = DisasmFilter::default();
        let mut i = 0;
        while i < args.len() {
            assert!(parse_filter_flag(&args, &mut i, &mut filter).unwrap());
            i += 1;
        }
        assert_eq!(filter.lines, Some(LineSpec::Range { start: 9, end: Some(25) }));
        assert_eq!(filter.pattern.as_deref(), Some("Tick|BeginPlay"));
        assert_eq!(filter.context, 2);
    }

    #[test]
    fn format_indexed_class_lines_includes_bases_bitfields_and_virtuals() {
        let cls = sdk::ResolvedClass {
            name: "AActor".into(),
            size: 0x3b8,
            inheritance: vec!["AActor".into(), "UObject".into()],
            bases: vec![(0, "UObject".into())],
            fields: vec![
                sdk::ResolvedField {
                    owner: "AActor".into(),
                    name: "bHidden".into(),
                    offset: 0x84,
                    size: 1,
                    ty_name: "uint8".into(),
                    bitfield: Some((3, 1)),
                },
                sdk::ResolvedField {
                    owner: "AActor".into(),
                    name: "RootComponent".into(),
                    offset: 0x130,
                    size: 8,
                    ty_name: "USceneComponent*".into(),
                    bitfield: None,
                },
            ],
            virtuals: vec![sdk::ResolvedVMethod {
                slot: 42,
                owner: "AActor".into(),
                name: "Tick".into(),
                signature: "void Tick(float)".into(),
            }],
        };
        let lines = format_indexed_class_lines(&cls);
        assert_eq!(lines[0], "  base +0x0 UObject");
        assert!(lines[1].contains("+0x0084 uint8 bHidden : bit 3..4"));
        assert!(lines[2].contains("+0x0130 USceneComponent* RootComponent"));
        assert_eq!(lines[3], "  [ 42] void Tick(float)");
    }
}
