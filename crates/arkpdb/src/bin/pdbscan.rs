//! Reads ShooterGame.pdb / ShooterGameServer.pdb + exe + Linux ELF to answer binary questions in seconds.
//! Run with no arguments for the list of commands.
use arkpdb::{linux_index, query, sdk, types, win_index};
use pdb::{FallibleIterator, PDB};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

const USAGE: &str = "pdbscan <pdb|client|server> <command> [args...]
  index [exe] [--rebuild] [--linux]             build/verify persistent hash-keyed index (+ SDK type index)
  sdk dump [--class <Filter>] [--json] [--out <file>] [--direct] [--rebuild]
                                                dump complete class layout(s) (fields, inheritance, vtable) from SDK index
  sdk diff <ClassName> [--other <pdb>] [--json] [--all] [--rebuild]
                                                compare client vs server PDB layouts side-by-side
  sdk search-field <pattern> [--class <Filter>] [--json] [--limit N] [--all] [--rebuild]
                                                instant cross-class field search across all indexed classes
  find <text>                                   symbols (RVA + mangled + demangled) matching text
  class <Name>                                  class fields with offsets, sizes, virtuals
  enum <Name>                                   enum values
  vtable [exe] <vtable symbol>                  each slot of a vtable and the method in it
  field [exe] <Class::Field|Class+0xOff> [--all]  who reads/writes a class field, ranked by class
  calls [exe] <fn> [--depth N] [--all]          what function F calls (callees)
  callers [exe] <fn> [--depth N] [--all]        who calls function F (+ vtable slots)
  cg [exe] <fn> [--depth N] [--all]             call graph both ways (callers + callees)
  ini [exe] <key> [--all]                       where a config/ini string or property is read & stored
  summary [exe] <fn> [--class A,B] [--all]      readable summary: fields by name, calls, strings, consts, branches
  linux [exe] <fn|0xaddr> [--disasm [N]] [--map P] [--elf P] [--refresh]
                                                locate Windows fn in stripped Linux server (map + strings/calls/vtables/consts)
  xref [exe] <text>                             every function referencing a string containing text
  disasm [exe] <symbol|0xRVA> [n]               disassembly of up to n functions with calls/strings/floats named
  modules                                       object files grouped by engine module
  gen                                           (build use) generated bindings";

fn resolve_named_pdb(pdb_filename: &str, prefer_dir: &str) -> PathBuf {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("ARK_DIR") {
        if !d.is_empty() {
            dirs.push(PathBuf::from(d));
        }
    }
    for cand in [
        prefer_dir,
        "/srv/ark/winclient/game",
        "/srv/ark/server",
        r"C:\Program Files (x86)\Steam\steamapps\common\ARK",
        r"D:\SteamLibrary\steamapps\common\ARK",
        r"E:\SteamLibrary\steamapps\common\ARK",
    ] {
        dirs.push(PathBuf::from(cand));
    }
    for dir in &dirs {
        let p = dir.join("ShooterGame").join("Binaries").join("Win64").join(pdb_filename);
        if p.exists() {
            return p;
        }
    }
    dirs[0].join("ShooterGame").join("Binaries").join("Win64").join(pdb_filename)
}

fn resolve_pdb_arg(arg: &str) -> PathBuf {
    match arg {
        "client" => resolve_named_pdb("ShooterGame.pdb", "/srv/ark/winclient/game"),
        "server" => resolve_named_pdb("ShooterGameServer.pdb", "/srv/ark/server"),
        other => PathBuf::from(other),
    }
}

/// If `rest[0]` looks like an `.exe` path, consume it; otherwise infer sibling `.exe` from `pdb_path`.
fn split_optional_exe<'a>(pdb_path: &Path, rest: &'a [String]) -> (PathBuf, &'a [String]) {
    if let Some(first) = rest.first() {
        if first.to_ascii_lowercase().ends_with(".exe") && Path::new(first).exists() {
            return (PathBuf::from(first), &rest[1..]);
        }
    }
    (pdb_path.with_extension("exe"), rest)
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

fn load_types_from_pdb(pdb_path: &Path) -> pdb::Result<(pdb::PDB<'static, File>, Option<Vec<u8>>)> {
    let mut pdb = PDB::open(File::open(pdb_path)?)?;
    let raw_tpi = types::read_raw_tpi(&mut pdb);
    Ok((pdb, raw_tpi))
}

fn build_types<'s>(info: &'s pdb::TypeInformation<'_>, raw_tpi: Option<Vec<u8>>) -> pdb::Result<types::Types<'s>> {
    match raw_tpi {
        Some(bytes) => types::Types::with_raw_tpi(info, bytes),
        None => types::Types::new(info),
    }
}

fn main() -> pdb::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let pdb_path = resolve_pdb_arg(&args[1]);
    let cmd = args[2].as_str();
    let rest = &args[3..];

    match cmd {
        "sdk" => {
            sdk::cmd_sdk(&pdb_path, rest, resolve_pdb_arg);
        }
        "index" => {
            let (exe_path, flags) = split_optional_exe(&pdb_path, rest);
            let rebuild = flags.iter().any(|a| a == "--rebuild" || a == "--refresh");
            let want_linux = flags.iter().any(|a| a == "--linux");
            let widx = win_index::load_or_build(&pdb_path, &exe_path, rebuild).unwrap_or_else(|e| {
                eprintln!("index failed: {e}");
                std::process::exit(1);
            });
            println!(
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
            println!(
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
                println!(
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
            let mut disasm_lines: Option<usize> = None;
            let mut refresh = false;
            let mut query: Option<&str> = None;
            let mut i = 0;
            while i < rem.len() {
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
                    "--refresh" => refresh = true,
                    "--disasm" => {
                        let n = rem
                            .get(i + 1)
                            .and_then(|s| s.parse::<usize>().ok())
                            .map(|v| {
                                i += 1;
                                v
                            })
                            .unwrap_or(120);
                        disasm_lines = Some(n);
                    }
                    s if query.is_none() => query = Some(s),
                    _ => {}
                }
                i += 1;
            }
            let Some(q) = query else {
                eprintln!("usage: pdbscan <pdb|server> linux [exe] <fn|0xaddr> [--disasm [N]] [--map P] [--elf P] [--refresh]");
                std::process::exit(2);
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
                disasm_lines,
                refresh,
            );
        }
        "modules" => {
            let mut pdb = PDB::open(File::open(&pdb_path)?)?;
            let dbi = pdb.debug_information()?;
            let mut by_dir: BTreeMap<String, usize> = BTreeMap::new();
            let mut it = dbi.modules()?;
            while let Some(m) = it.next()? {
                let name = m.object_file_name().to_string().replace('\\', "/");
                let key = name
                    .split("/Shipping/")
                    .nth(1)
                    .and_then(|r| r.split('/').next())
                    .unwrap_or_else(|| name.rsplit('/').next().unwrap_or(&name))
                    .to_string();
                *by_dir.entry(key).or_default() += 1;
            }
            for (k, v) in by_dir {
                println!("{v:6} {k}");
            }
        }
        "find" => {
            if rest.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            let needle = &rest[0];
            let exe_path = pdb_path.with_extension("exe");
            // Fast path: if matching index exists or query uses `::`, use the index so Class::Method works!
            let use_index = exe_path.exists()
                && (needle.contains("::") || {
                    let stem = exe_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                    win_index::index_dir()
                        .read_dir()
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .any(|e| {
                            e.file_name()
                                .to_str()
                                .is_some_and(|n| n.starts_with(&format!("{stem}-")) && n.ends_with(".winidx"))
                        })
                });
            if use_index {
                if let Ok(widx) = win_index::load_or_build(&pdb_path, &exe_path, false) {
                    let nl = needle.to_ascii_lowercase();
                    let mut count = 0usize;
                    for f in &widx.funcs {
                        if f.mangled.contains(needle.as_str())
                            || f.pretty.contains(needle.as_str())
                            || f.pretty.to_ascii_lowercase().contains(&nl)
                        {
                            println!("{:08x} {}  ; {}", f.rva, f.mangled, f.pretty);
                            count += 1;
                        }
                    }
                    if count > 0 || needle.contains("::") {
                        return Ok(());
                    }
                }
            }
            // Fallback raw PDB public scan (also catches data/vtable symbols like ??_7)
            let mut pdb = PDB::open(File::open(&pdb_path)?)?;
            let map = pdb.address_map()?;
            let syms = pdb.global_symbols()?;
            let mut it = syms.iter();
            while let Some(s) = it.next()? {
                if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                    let n = p.name.to_string();
                    if n.contains(needle.as_str()) {
                        let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
                        println!("{rva:08x} {n}");
                    }
                }
            }
        }
        "vtable" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            if rem.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            let target_sym = &rem[0];
            let mut pdb = PDB::open(File::open(&pdb_path)?)?;
            let exe = std::fs::read(&exe_path).expect("read exe");
            let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse pe");
            use object::{Object, ObjectSection};
            let base = pe.relative_address_base();
            let map = pdb.address_map()?;
            let mut names: std::collections::HashMap<u32, String> = Default::default();
            let mut vt_rva = None;
            let mut vt_rvas: Vec<u32> = Vec::new();
            let syms = pdb.global_symbols()?;
            let mut it = syms.iter();
            while let Some(s) = it.next()? {
                if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                    let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
                    let n = p.name.to_string().to_string();
                    if n.starts_with("??_7") {
                        vt_rvas.push(rva);
                        if &n == target_sym {
                            vt_rva = Some(rva);
                        }
                    }
                    if p.function {
                        names.entry(rva).or_insert(n);
                    }
                }
            }
            let vt = vt_rva.expect("vtable symbol not found") as u64;
            vt_rvas.sort_unstable();
            vt_rvas.dedup();
            let next_vt = vt_rvas
                .iter()
                .copied()
                .find(|&r| (r as u64) > vt)
                .map(|r| r as u64)
                .unwrap_or(u64::MAX);
            let read_u64 = |rva: u64| -> Option<u64> {
                for sec in pe.sections() {
                    let (a, sz) = (sec.address() - base, sec.size());
                    if rva >= a && rva + 8 <= a + sz {
                        let d = sec.data().ok()?;
                        let o = (rva - a) as usize;
                        return Some(u64::from_le_bytes(d[o..o + 8].try_into().ok()?));
                    }
                }
                None
            };
            for slot in 0.. {
                let cur = vt + slot * 8;
                if cur >= next_vt {
                    break;
                }
                let Some(ptr) = read_u64(cur) else { break };
                let Some(name) = names.get(&(ptr.wrapping_sub(base) as u32)) else {
                    break;
                };
                let pretty = msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::llvm())
                    .unwrap_or_else(|_| name.clone());
                println!("{slot:4} {pretty}");
            }
        }
        "class" => {
            if rest.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            let Some(c) = t.def(&rest[0]) else {
                eprintln!("no class {}", rest[0]);
                return Ok(());
            };
            println!("{} size={:?}", rest[0], t.size(c));
            for (off, b) in t.bases(c) {
                println!("  base +{off:#x} {}", t.name(b));
            }
            for f in t.fields(c) {
                println!(
                    "  +{:#06x} {} {}  ({:?} bytes)",
                    f.offset,
                    t.name(f.ty),
                    f.name,
                    t.size(f.ty)
                );
            }
            for m in t.introduced_virtuals(c) {
                let a: Vec<String> = m.args.iter().map(|&a| t.name(a)).collect();
                println!("  [{:3}] {} {}({})", m.slot, t.name(m.ret), m.name, a.join(", "));
            }
        }
        "enum" => {
            if rest.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            let mut pdb = PDB::open(File::open(&pdb_path)?)?;
            let info = pdb.type_information()?;
            let t = types::Types::new(&info)?;
            match t.def(&rest[0]) {
                Some(e) => t.enumerators(e).iter().for_each(|(n, v)| println!("{v:6} {n}")),
                None => eprintln!("no enum {}", rest[0]),
            }
        }
        "gen" => {
            let (mut pdb, raw_tpi) = load_types_from_pdb(&pdb_path)?;
            let info = pdb.type_information()?;
            let t = build_types(&info, raw_tpi)?;
            match arkpdb::bindings::generate(&t) {
                Ok(s) => print!("{s}"),
                Err(e) => eprintln!("{e}"),
            }
        }
        "disasm" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            if rem.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, IntelFormatter};
            use object::{Object, ObjectSection};
            let max: usize = rem.get(1).and_then(|m| m.parse().ok()).unwrap_or(4);
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let exe = std::fs::read(&exe_path).expect("read exe");
            let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse pe");
            let base = pe.relative_address_base();

            let hits = widx.resolve_funcs(&rem[0], max);
            if hits.is_empty() {
                eprintln!("no function matches {:?}", rem[0]);
                return Ok(());
            }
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
                println!("\n{rva:08x} {}  (size {:#x})", win_index::demangle_full(&f.mangled), f.size);
                let mut dec = Decoder::with_ip(64, &d[off..off + len], base + rva as u64, DecoderOptions::NONE);
                let mut fmt = IntelFormatter::new();
                let mut text = String::new();
                let mut ins = Instruction::default();
                while dec.can_decode() {
                    dec.decode_out(&mut ins);
                    text.clear();
                    fmt.format(&ins, &mut text);
                    let mut note = String::new();
                    let target = if ins.is_call_near() || ins.is_jmp_near() {
                        Some(ins.near_branch_target())
                    } else if ins.is_ip_rel_memory_operand() {
                        Some(ins.ip_rel_memory_address())
                    } else {
                        None
                    };
                    if let Some(t) = target {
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
                    println!("  {:08x} {text}{note}", ins.ip().wrapping_sub(base));
                    if ins.mnemonic() == iced_x86::Mnemonic::Int3 {
                        break;
                    }
                }
            }
        }
        "xref" => {
            let (exe_path, rem) = split_optional_exe(&pdb_path, rest);
            if rem.is_empty() {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            let needle = rem[0].as_str();
            let widx = win_index::load_or_build(&pdb_path, &exe_path, false).unwrap_or_else(|e| {
                eprintln!("index error: {e}");
                std::process::exit(1);
            });
            let mut matched = 0usize;
            for (lid, lit) in widx.literals.iter().enumerate() {
                if lit.text.contains(needle) {
                    matched += 1;
                    let prefix = if lit.is_wide { "L" } else { "" };
                    println!("{:08x} {prefix}{:?}", lit.rva, lit.text);
                    for &(fid, ins_rva) in widx.lit_xrefs(lid) {
                        let f = &widx.funcs[fid as usize];
                        println!("  {ins_rva:08x} {}+{:#x}", f.pretty, ins_rva.saturating_sub(f.rva));
                    }
                }
            }
            if matched == 0 {
                println!("no string contains {needle:?}");
            }
        }
        other => {
            eprintln!("unknown command {other}\n{USAGE}");
            std::process::exit(2);
        }
    }
    Ok(())
}
