//! `pdbscan <pdb> xrefs <sym|0xRVA> [--len N] [--all]`: every instruction that calls, jumps to,
//! reads, writes or takes the address of a function or a data global (`GIsServer`, a vtable, a
//! static table), with the owning function. Workers hand-wrote RIP-relative scanners (numpy, TS,
//! awk over disasm) three times for this before it existed (rows A85, B84, D95).
//!
//! `pdbscan <pdb> bytes <sym|0xRVA> [len]`: raw bytes at an address (jump tables, prologues for a
//! hook's `&[u8]` const), whether or not a PDB function covers it (rows A61, A122).

use super::{exact_mem_rw, format_rw, parse_hex_or_dec};
use crate::outln;
use crate::win_index::{self, WinIndex};
use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, InstructionInfoFactory, IntelFormatter};
use object::{Object, ObjectSection, SectionKind};
use pdb::FallibleIterator;
use std::fs::File;
use std::path::Path;

/// Every public symbol (functions and data) as `(rva, name)`, sorted by RVA.
pub fn public_symbols(pdb_path: &Path) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let Ok(f) = File::open(pdb_path) else { return out };
    let Ok(mut pdb) = pdb::PDB::open(f) else { return out };
    let (Ok(map), Ok(syms)) = (pdb.address_map(), pdb.global_symbols()) else { return out };
    let mut it = syms.iter();
    while let Ok(Some(s)) = it.next() {
        if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
            if let Some(rva) = p.offset.to_rva(&map) {
                out.push((rva.0, p.name.to_string().into_owned()));
            }
        }
    }
    out.sort();
    out
}

/// `name+0xOFF` of the public symbol at or below `rva` (within 64 KiB).
pub fn name_public(publics: &[(u32, String)], rva: u32) -> Option<String> {
    let i = publics.partition_point(|p| p.0 <= rva).checked_sub(1)?;
    let (at, name) = &publics[i];
    let pretty = win_index::demangle_full(name);
    (rva - at < 0x1_0000).then(|| if rva == *at { pretty } else { format!("{pretty}+{:#x}", rva - at) })
}

/// RVA for `0x...`, a function name, or a public symbol (exact mangled, exact demangled, or the
/// only public whose name contains the text).
pub fn resolve_target(idx: &WinIndex, publics: &dyn Fn() -> Vec<(u32, String)>, q: &str) -> Result<(u32, String), String> {
    if q.starts_with("0x") || q.starts_with("0X") {
        let rva = parse_hex_or_dec(q).ok_or_else(|| format!("{q:?} is not a hex RVA"))? as u32;
        return Ok((rva, q.to_string()));
    }
    let funcs = idx.resolve_funcs(q, 2);
    if let Some(&fid) = funcs.first() {
        let f = &idx.funcs[fid];
        if f.pretty == q || f.mangled == q || f.pretty.ends_with(&format!("::{q}")) || funcs.len() == 1 {
            return Ok((f.rva, f.pretty.clone()));
        }
    }
    let pubs = publics();
    // `GIsServer` is exactly `?GIsServer@@3_NA` (`bool GIsServer` demangled), not `GIsServerDelegate`.
    let mangled_global = format!("?{q}@@");
    let exact: Vec<_> = pubs
        .iter()
        .filter(|(_, n)| n == q || n.starts_with(&mangled_global) || win_index::demangle_full(n) == q)
        .collect();
    let pick = if exact.len() == 1 {
        exact
    } else {
        pubs.iter().filter(|(_, n)| n.contains(q)).collect()
    };
    match pick.as_slice() {
        [one] => Ok((one.0, win_index::demangle_full(&one.1))),
        [] => Err(format!("no function or public symbol matches {q:?}")),
        many => Err(format!(
            "{} symbols match {q:?}; pass one of:\n{}",
            many.len(),
            many.iter().take(12).map(|(r, n)| format!("  {r:08x} {n}")).collect::<Vec<_>>().join("\n")
        )),
    }
}

/// Instruction-level references into `[target, target + len)`.
pub struct Xref {
    pub rva: u32,
    pub func: usize,
    pub kind: &'static str,
    pub text: String,
}

pub fn find_xrefs(idx: &WinIndex, text_rva: u32, text: &[u8], target: u32, len: u32) -> Vec<Xref> {
    let base = idx.image_base;
    let (lo, hi) = (base + target as u64, base + target as u64 + len.max(1) as u64);
    let mut out = Vec::new();
    let mut ins = Instruction::default();
    let mut factory = InstructionInfoFactory::new();
    let mut fmt = IntelFormatter::new();
    for (fid, f) in idx.funcs.iter().enumerate() {
        if f.size == 0 || f.rva < text_rva {
            continue;
        }
        let off = (f.rva - text_rva) as usize;
        let end = (off + f.size as usize).min(text.len());
        if off >= end {
            continue;
        }
        let mut dec = Decoder::with_ip(64, &text[off..end], base + f.rva as u64, DecoderOptions::NONE);
        while dec.can_decode() {
            dec.decode_out(&mut ins);
            let kind = if (ins.is_call_near() || ins.is_jmp_near() || ins.is_jcc_short_or_near()) && (lo..hi).contains(&ins.near_branch_target()) {
                if ins.is_call_near() { "call" } else { "jmp " }
            } else if ins.is_ip_rel_memory_operand() && (lo..hi).contains(&ins.ip_rel_memory_address()) {
                format_rw(exact_mem_rw(&mut factory, &ins))
            } else {
                continue;
            };
            let mut s = String::new();
            fmt.format(&ins, &mut s);
            out.push(Xref { rva: (ins.ip() - base) as u32, func: fid, kind, text: s });
        }
    }
    out
}

fn text_section(pe: &object::read::pe::PeFile64, base: u64) -> Option<(u32, Vec<u8>)> {
    let s = pe.sections().find(|s| s.kind() == SectionKind::Text)?;
    Some(((s.address() - base) as u32, s.data().ok()?.to_vec()))
}

pub fn cmd_xrefs(pdb_path: &Path, exe_path: &Path, args: &[String]) {
    let mut q: Option<&str> = None;
    let mut len = 1u32;
    let mut all = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--len" => {
                i += 1;
                len = args.get(i).and_then(|v| parse_hex_or_dec(v)).unwrap_or(1) as u32;
            }
            "--all" => all = true,
            s if q.is_none() && !s.starts_with("--") => q = Some(s),
            other => {
                eprintln!("xrefs: unknown option {other:?}\nusage: pdbscan <pdb> xrefs <sym|0xRVA> [--len N] [--all]");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let Some(q) = q else {
        eprintln!("usage: pdbscan <pdb> xrefs <sym|0xRVA> [--len N] [--all]");
        std::process::exit(2);
    };
    let idx = win_index::load_or_build(pdb_path, exe_path, false).unwrap_or_else(|e| {
        eprintln!("index error: {e}");
        std::process::exit(1);
    });
    let publics = std::cell::OnceCell::new();
    let get_publics = || publics.get_or_init(|| public_symbols(pdb_path)).clone();
    let (rva, name) = resolve_target(&idx, &get_publics, q).unwrap_or_else(|e| {
        eprintln!("xrefs: {e}");
        std::process::exit(1);
    });
    let bytes = std::fs::read(exe_path).unwrap_or_else(|e| {
        eprintln!("xrefs: {}: {e}", exe_path.display());
        std::process::exit(1);
    });
    let pe = object::read::pe::PeFile64::parse(&*bytes).expect("parse PE");
    let Some((text_rva, text)) = text_section(&pe, idx.image_base) else {
        eprintln!("xrefs: no .text section in {}", exe_path.display());
        std::process::exit(1);
    };
    let refs = find_xrefs(&idx, text_rva, &text, rva, len);
    let funcs: std::collections::HashSet<usize> = refs.iter().map(|r| r.func).collect();
    let label = if name.starts_with("0x") { name_public(&get_publics(), rva).unwrap_or(name) } else { name };
    outln!("{} refs to {label} ({rva:08x}{}) from {} functions  (kind: call/jmp, R read, W write, & address taken)", refs.len(), if len > 1 { format!("..+{len:#x}") } else { String::new() }, funcs.len());
    let cap = if all { usize::MAX } else { 200 };
    for r in refs.iter().take(cap) {
        let f = &idx.funcs[r.func];
        outln!("  {:08x} {}  {}+{:#x}  {}", r.rva, r.kind, f.pretty, r.rva - f.rva, r.text);
    }
    if refs.len() > cap {
        outln!("  ... ({} more; --all prints every one)", refs.len() - cap);
    }
}

/// `bytes`: hex dump plus a Rust `&[u8]` const of `len` bytes at the address.
pub fn cmd_bytes(pdb_path: &Path, exe_path: &Path, args: &[String]) {
    let (Some(q), len) = (args.first(), args.get(1).and_then(|v| parse_hex_or_dec(v)).unwrap_or(16)) else {
        eprintln!("usage: pdbscan <pdb> bytes <sym|0xRVA> [len]");
        std::process::exit(2);
    };
    let idx = win_index::load_or_build(pdb_path, exe_path, false).unwrap_or_else(|e| {
        eprintln!("index error: {e}");
        std::process::exit(1);
    });
    let get_publics = || public_symbols(pdb_path);
    let (rva, name) = resolve_target(&idx, &get_publics, q).unwrap_or_else(|e| {
        eprintln!("bytes: {e}");
        std::process::exit(1);
    });
    let exe = std::fs::read(exe_path).expect("read exe");
    let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse PE");
    let Some(b) = super::pe_func_slice(&pe, idx.image_base, rva, len as u32) else {
        eprintln!("bytes: {rva:#x} is outside every section of {}", exe_path.display());
        std::process::exit(1);
    };
    outln!("{name} @ {rva:08x}, {} bytes", b.len());
    for (row, chunk) in b.chunks(16).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|x| format!("{x:02x}")).collect();
        outln!("  {:08x}  {}", rva as usize + row * 16, hex.join(" "));
    }
    let list: Vec<String> = b.iter().map(|x| format!("0x{x:02x}")).collect();
    outln!("const BYTES: &[u8] = &[{}];", list.join(", "));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_data_address_by_the_public_at_or_below_it() {
        let pubs = vec![(0x1000, "?GIsServer@@3_NA".to_string()), (0x2000, "?GWorld@@3PEAVUWorld@@EA".to_string())];
        assert_eq!(name_public(&pubs, 0x1000).as_deref(), Some(win_index::demangle_full("?GIsServer@@3_NA").as_str()));
        assert!(name_public(&pubs, 0x2004).unwrap().ends_with("+0x4"));
        assert_eq!(name_public(&pubs, 0x500), None);
    }
}
