//! `symxfer <win exe> <win pdb> <linux elf> <out map>`: names the functions of ARK's
//! stripped Linux server from the Windows server's PDB.
//!
//! Both builds come from the same source, so the same functions use the same text
//! (log messages, FName literals, asserts) and call each other the same way, even
//! though MSVC and clang compiled them differently. The steps:
//!
//! 1. Every function on both sides, with the strings it references and the functions
//!    it calls directly. Windows: .pdata for bounds, PDB publics for names. Linux:
//!    .eh_frame_hdr for bounds (the binary is stripped, but unwinding needs these).
//! 2. A string referenced by exactly one function on each side pairs those two.
//!    Functions whose strings point at different partners are left alone.
//! 3. From each pair, unmatched callees and callers that are the only unmatched ones on
//!    both sides pair up; repeat until nothing changes.
//!
//! The Linux binary still exports its third-party libraries (PhysX, OpenSSL, ICU,
//! protobuf) by name, so every pair that lands on one of those is checked against the
//! real name: that is the accuracy figure printed at the end.
//!
//! Output: one line per named Linux function, `start size name`, the perf map format,
//! so `perf` can name the live server's functions.
use iced_x86::{Decoder, DecoderOptions, Instruction, OpKind};
use object::{Object, ObjectSection, ObjectSymbol};
use pdb::FallibleIterator;
use std::collections::{HashMap, HashSet};

struct Func {
    start: u64,
    end: u64,
    strings: Vec<u32>,
    calls: Vec<usize>,
    callers: Vec<usize>,
}

/// Interned strings, shared by both sides.
#[derive(Default)]
struct Strings {
    ids: HashMap<String, u32>,
}

impl Strings {
    fn id(&mut self, s: String) -> u32 {
        let n = self.ids.len() as u32;
        *self.ids.entry(s).or_insert(n)
    }
}

/// Text at `bytes`: wide (2- or 4-byte units) or ASCII, at least 4 printable characters.
fn read_text(bytes: &[u8], unit: usize) -> Option<String> {
    let printable = |c: u32| (0x20..0x7f).contains(&c) || c == 9 || c == 10;
    let mut out = String::new();
    for ch in bytes.chunks(unit).take(400) {
        if ch.len() < unit {
            return None;
        }
        let c = match unit {
            1 => ch[0] as u32,
            2 => u16::from_le_bytes([ch[0], ch[1]]) as u32,
            _ => u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]),
        };
        if c == 0 {
            return (out.len() >= 4).then_some(out);
        }
        if !printable(c) {
            return None;
        }
        out.push(c as u8 as char);
    }
    None
}

struct Image<'a> {
    /// (address, bytes) of sections strings can live in.
    data: Vec<(u64, &'a [u8])>,
    wide: usize,
}

impl Image<'_> {
    fn string_at(&self, addr: u64) -> Option<String> {
        let (base, bytes) = self.data.iter().find(|(a, b)| addr >= *a && addr < a + b.len() as u64)?;
        let rest = &bytes[(addr - base) as usize..];
        read_text(rest, self.wide).or_else(|| read_text(rest, 1))
    }
}

/// Strings referenced and direct calls made by one function.
fn scan(code: &[u8], start: u64, img: &Image, strings: &mut Strings, starts: &HashMap<u64, usize>, out: &mut Func) {
    let mut dec = Decoder::with_ip(64, code, start, DecoderOptions::NONE);
    let mut ins = Instruction::default();
    let mut seen = HashSet::new();
    while dec.can_decode() {
        dec.decode_out(&mut ins);
        let mut addrs = vec![];
        if ins.is_ip_rel_memory_operand() {
            addrs.push(ins.ip_rel_memory_address());
        }
        for i in 0..ins.op_count() {
            match ins.op_kind(i) {
                OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64 => addrs.push(ins.immediate(i)),
                _ => {}
            }
        }
        for a in addrs {
            if a > 0x10000 {
                if let Some(s) = img.string_at(a) {
                    let id = strings.id(s);
                    if seen.insert(id) {
                        out.strings.push(id);
                    }
                }
            }
        }
        if ins.is_call_near() || ins.is_jmp_near() {
            let t = ins.near_branch_target();
            if let Some(&f) = starts.get(&t) {
                if t != start && !out.calls.contains(&f) {
                    out.calls.push(f);
                }
            }
        }
    }
}

fn link_callers(funcs: &mut [Func]) {
    for i in 0..funcs.len() {
        for c in funcs[i].calls.clone() {
            funcs[c].callers.push(i);
        }
    }
}

/// Itanium or MSVC name to `Namespace::Class::Function`, for comparing names.
fn base_name(n: &str) -> String {
    let s = if n.starts_with("_Z") {
        cpp_demangle::Symbol::new(n).ok().and_then(|s| s.demangle(&cpp_demangle::DemangleOptions::new().no_params().no_return_type()).ok()).unwrap_or_else(|| n.to_string())
    } else if n.starts_with('?') {
        msvc_demangler::demangle(n, msvc_demangler::DemangleFlags::NAME_ONLY).unwrap_or_else(|_| n.to_string())
    } else {
        n.to_string()
    };
    s.split('@').next().unwrap_or("").trim().to_string()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let [_, win_exe, win_pdb, elf_path, out_path] = &a[..] else {
        eprintln!("usage: symxfer <win exe> <win pdb> <linux elf> <out map>");
        std::process::exit(2);
    };
    let mut strings = Strings::default();

    // Windows side.
    let wbytes = std::fs::read(win_exe).expect("win exe");
    let pe = object::read::pe::PeFile64::parse(&*wbytes).expect("pe");
    let wbase = pe.relative_address_base();
    let mut pdb = pdb::PDB::open(std::fs::File::open(win_pdb).expect("pdb")).expect("pdb");
    let map = pdb.address_map().unwrap();
    let mut wnames: HashMap<u64, String> = HashMap::new();
    let syms = pdb.global_symbols().unwrap();
    let mut it = syms.iter();
    while let Some(s) = it.next().unwrap() {
        if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
            if p.function {
                if let Some(r) = p.offset.to_rva(&map) {
                    wnames.entry(wbase + r.0 as u64).or_insert_with(|| p.name.to_string().into_owned());
                }
            }
        }
    }
    let pdata = pe.section_by_name(".pdata").expect(".pdata").data().unwrap();
    let mut wb: Vec<(u64, u64)> = pdata
        .chunks_exact(12)
        .map(|c| (wbase + u32::from_le_bytes(c[0..4].try_into().unwrap()) as u64, wbase + u32::from_le_bytes(c[4..8].try_into().unwrap()) as u64))
        .filter(|(s, _)| wnames.contains_key(s))
        .collect();
    wb.sort();
    wb.dedup_by_key(|f| f.0);
    let wimg = Image { data: pe.sections().filter(|s| s.name() == Ok(".rdata") || s.name() == Ok(".data")).map(|s| (s.address(), s.data().unwrap())).collect(), wide: 2 };
    let wtext = pe.section_by_name(".text").expect(".text");
    let (wta, wtd) = (wtext.address(), wtext.data().unwrap());
    let wstarts: HashMap<u64, usize> = wb.iter().enumerate().map(|(i, f)| (f.0, i)).collect();
    let mut wf: Vec<Func> = wb.iter().map(|&(s, e)| Func { start: s, end: e, strings: vec![], calls: vec![], callers: vec![] }).collect();
    for f in wf.iter_mut() {
        if f.start >= wta && f.end <= wta + wtd.len() as u64 {
            let code = &wtd[(f.start - wta) as usize..(f.end - wta) as usize];
            scan(code, f.start, &wimg, &mut strings, &wstarts, f);
        }
    }
    link_callers(&mut wf);
    eprintln!("windows: {} named functions", wf.len());

    // Linux side.
    let lbytes = std::fs::read(elf_path).expect("elf");
    let elf = object::File::parse(&*lbytes).expect("elf");
    let mut lexported: HashMap<u64, String> = HashMap::new();
    for s in elf.dynamic_symbols() {
        if s.kind() == object::SymbolKind::Text && s.is_definition() {
            if let Ok(n) = s.name() {
                lexported.insert(s.address(), n.split('@').next().unwrap_or(n).to_string());
            }
        }
    }
    let hdr = elf.section_by_name(".eh_frame_hdr").expect(".eh_frame_hdr");
    let (ha, hd) = (hdr.address(), hdr.data().unwrap());
    // version, eh_frame_ptr_enc, fde_count_enc, table_enc; then eh_frame_ptr, fde_count, table.
    assert_eq!((hd[0], hd[2], hd[3]), (1, 0x03, 0x3b), "eh_frame_hdr encodings");
    let count = u32::from_le_bytes(hd[8..12].try_into().unwrap()) as usize;
    let mut lstarts_v: Vec<u64> = (0..count).map(|i| (ha as i64 + i32::from_le_bytes(hd[12 + i * 8..16 + i * 8].try_into().unwrap()) as i64) as u64).collect();
    lstarts_v.sort();
    lstarts_v.dedup();
    let ltext = elf.section_by_name(".text").expect(".text");
    let (lta, ltd) = (ltext.address(), ltext.data().unwrap());
    let lend = lta + ltd.len() as u64;
    let lb: Vec<(u64, u64)> = lstarts_v.iter().enumerate().filter(|(_, s)| **s >= lta && **s < lend).map(|(i, &s)| (s, lstarts_v.get(i + 1).copied().unwrap_or(lend).min(lend))).collect();
    let limg = Image { data: elf.sections().filter(|s| matches!(s.name(), Ok(".rodata") | Ok(".data") | Ok(".data.rel.ro"))).map(|s| (s.address(), s.data().unwrap())).collect(), wide: 4 };
    let lstarts: HashMap<u64, usize> = lb.iter().enumerate().map(|(i, f)| (f.0, i)).collect();
    let mut lf: Vec<Func> = lb.iter().map(|&(s, e)| Func { start: s, end: e, strings: vec![], calls: vec![], callers: vec![] }).collect();
    for f in lf.iter_mut() {
        let code = &ltd[(f.start - lta) as usize..(f.end - lta) as usize];
        scan(code, f.start, &limg, &mut strings, &lstarts, f);
    }
    link_callers(&mut lf);
    eprintln!("linux: {} functions, {} exported by name; {} distinct strings", lf.len(), lexported.len(), strings.ids.len());

    // Step 2: unique strings vote for pairs.
    let index = |fs: &[Func]| {
        let mut m: HashMap<u32, Vec<usize>> = HashMap::new();
        for (i, f) in fs.iter().enumerate() {
            for &s in &f.strings {
                m.entry(s).or_default().push(i);
            }
        }
        m
    };
    let (wi, li) = (index(&wf), index(&lf));
    let mut votes: HashMap<usize, HashMap<usize, u32>> = HashMap::new();
    for (s, ws) in &wi {
        if let (1, Some(ls)) = (ws.len(), li.get(s)) {
            if ls.len() == 1 {
                *votes.entry(ws[0]).or_default().entry(ls[0]).or_default() += 1;
            }
        }
    }
    let mut w2l: HashMap<usize, usize> = HashMap::new();
    let mut l2w: HashMap<usize, usize> = HashMap::new();
    let mut claimed: HashMap<usize, Vec<usize>> = HashMap::new();
    for (w, v) in &votes {
        if v.len() == 1 {
            claimed.entry(*v.keys().next().unwrap()).or_default().push(*w);
        }
    }
    for (l, ws) in claimed {
        if ws.len() == 1 {
            w2l.insert(ws[0], l);
            l2w.insert(l, ws[0]);
        }
    }
    eprintln!("pairs from strings: {}", w2l.len());

    // Step 3: grow through the call graph.
    loop {
        let mut add = vec![];
        for (&w, &l) in &w2l {
            for (wl, ll) in [(&wf[w].calls, &lf[l].calls), (&wf[w].callers, &lf[l].callers)] {
                let wu: Vec<usize> = wl.iter().copied().filter(|x| !w2l.contains_key(x)).collect();
                let lu: Vec<usize> = ll.iter().copied().filter(|x| !l2w.contains_key(x)).collect();
                if wu.len() == 1 && lu.len() == 1 {
                    add.push((wu[0], lu[0]));
                }
            }
        }
        let mut n = 0;
        let mut count: HashMap<usize, u32> = HashMap::new();
        for (_, l) in &add {
            *count.entry(*l).or_default() += 1;
        }
        for (w, l) in add {
            if !w2l.contains_key(&w) && !l2w.contains_key(&l) {
                w2l.insert(w, l);
                l2w.insert(l, w);
                n += 1;
            }
        }
        eprintln!("pairs from calls: +{n}");
        if n == 0 {
            break;
        }
    }

    // Accuracy on the functions the Linux binary names itself.
    let (mut checked, mut right) = (0, 0);
    let mut wrong_examples = vec![];
    for (&w, &l) in &w2l {
        if let Some(real) = lexported.get(&lf[l].start) {
            checked += 1;
            let (a, b) = (base_name(real), base_name(&wnames[&wf[w].start]));
            if a == b {
                right += 1;
            } else if wrong_examples.len() < 8 {
                wrong_examples.push(format!("{b}  ->  {a}"));
            }
        }
    }
    eprintln!("named {} of {} Linux functions; checked against exported names: {right}/{checked} right", w2l.len(), lf.len());
    for e in wrong_examples {
        eprintln!("  wrong: {e}");
    }

    let mut out = String::new();
    let mut rows: Vec<(u64, u64, String)> = w2l.iter().map(|(&w, &l)| (lf[l].start, lf[l].end - lf[l].start, base_name(&wnames[&wf[w].start]))).collect();
    for (&a, n) in &lexported {
        if let Some(&i) = lstarts.get(&a) {
            if !l2w.contains_key(&i) {
                rows.push((a, lf[i].end - a, base_name(n)));
            }
        }
    }
    rows.sort();
    for (s, sz, n) in rows {
        out += &format!("{s:x} {sz:x} {n}\n");
    }
    std::fs::write(out_path, out).expect("write map");
}
