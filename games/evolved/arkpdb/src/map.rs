//! `pdbscan <client|server> map --out <dir> [--crate <name>] [--linux-map <file>]`: the whole PDB as
//! a Rust crate to read and build against, written into the private openark-engine repo (it is game
//! data; this generator is the only part in the public repo):
//! - `types`: every class, struct and union with a full definition: `SIZE`, each own field's offset
//!   (`<field>`, plus `<field>_BIT`/`<field>_BITS` for a bitfield) with its C++ type, its bases, and
//!   `vt::<method>` vtable slots (inherited ones too).
//! - `enums`: every enumerator's value.
//! - `funcs` / `data`: every public function / global by qualified name, its RVA, and its full
//!   C++ signature in the doc comment (overloads get `_2`, `_3`, ... in RVA order).
//! - `linux` (server, with `--linux-map`, symxfer's `start size name` lines): the Linux server's
//!   address of every function symxfer named.
//! - `types::<class>::linux` (server, with `--linux-layout`, `openark map linux`): the Linux
//!   server's size and offsets for each class and struct it reflects, only where they are proven
//!   ([`crate::linux_layout`]); a bitfield's offset there is the byte holding its bit.
//!
//! Names become Rust identifiers (anything else -> `_`, a leading digit or keyword gets `_`); the
//! C++ name stays in each doc comment, so `rg` finds either. Types are split into one file per
//! leading letter to keep files small. `index/*.tsv` beside the crate holds the same facts by
//! their C++ names for tools (`openark map check`), one file per kind so each stays small:
//! `types.tsv`: `S class size base@offset,...|-`, `F class field offset bit|-`,
//!   `LS class linux-size reflected-path`, `LF class field linux-byte bit-in-byte|- r|b` (reflected
//!   or between); `vtables.tsv`: `V class method slot`; `enums.tsv`: `E enum name value`;
//! `symbols.tsv`: `R function rva`, `G global rva`, `L function linux-addr`.
use crate::linux_layout::{How, LinuxType};
use crate::types::Types;
use ark_contracts::type_layout::Struct;
use pdb::TypeData;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

/// `index/*.tsv`, one string per file.
#[derive(Default)]
struct Index {
    types: String,
    vtables: String,
    enums: String,
    symbols: String,
}

/// What was written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub types: usize,
    pub fields: usize,
    pub vslots: usize,
    pub enums: usize,
    pub funcs: usize,
    pub data: usize,
    pub linux: usize,
    /// Classes with a Linux layout, and their fields placed by reflection, placed between
    /// anchors, and left without a Linux offset.
    pub linux_types: usize,
    pub linux_reflected: usize,
    pub linux_between: usize,
    pub linux_unknown: usize,
    pub bytes: usize,
}

/// One public symbol: RVA, mangled name, demangled name with signature, whether it is code.
pub struct Public {
    pub rva: u32,
    pub mangled: String,
    pub demangled: String,
    pub function: bool,
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "try", "gen", "union",
];

/// Operators and special members by name (`operator==` -> `op_eq`).
const SPECIAL: &[(&str, &str)] = &[
    ("operator==", "op_eq"), ("operator!=", "op_ne"), ("operator<=", "op_le"), ("operator>=", "op_ge"), ("operator<<=", "op_shl_assign"), ("operator>>=", "op_shr_assign"),
    ("operator<<", "op_shl"), ("operator>>", "op_shr"), ("operator<", "op_lt"), ("operator>", "op_gt"), ("operator+=", "op_add_assign"), ("operator-=", "op_sub_assign"),
    ("operator*=", "op_mul_assign"), ("operator/=", "op_div_assign"), ("operator|=", "op_or_assign"), ("operator&=", "op_and_assign"), ("operator^=", "op_xor_assign"),
    ("operator()", "op_call"), ("operator[]", "op_index"), ("operator->", "op_arrow"), ("operator++", "op_inc"), ("operator--", "op_dec"), ("operator=", "op_assign"),
    ("operator+", "op_add"), ("operator-", "op_sub"), ("operator*", "op_mul"), ("operator/", "op_div"), ("operator%", "op_rem"), ("operator|", "op_or"), ("operator&", "op_and"),
    ("operator^", "op_xor"), ("operator!", "op_not"), ("operator~", "op_bitnot"), ("operator new[]", "op_new_array"), ("operator delete[]", "op_delete_array"),
    ("operator new", "op_new"), ("operator delete", "op_delete"),
];

/// A C++ name as a Rust identifier.
pub fn ident(name: &str) -> String {
    if let Some((_, id)) = SPECIAL.iter().find(|(op, _)| *op == name) {
        return (*id).to_string();
    }
    if let Some(rest) = name.strip_prefix('~') {
        return format!("dtor_{}", ident(rest).trim_start_matches('_'));
    }
    if name.starts_with("operator ") {
        return format!("op_cast_{}", ident(&name["operator ".len()..]).trim_start_matches('_'));
    }
    let mut s = String::with_capacity(name.len());
    let mut last_us = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
            last_us = false;
        } else if !last_us {
            s.push('_');
            last_us = true;
        }
    }
    let s = s.trim_matches('_').to_string();
    if s.is_empty() {
        return "unnamed".into();
    }
    if s.starts_with(|c: char| c.is_ascii_digit()) || KEYWORDS.contains(&s.as_str()) {
        format!("_{s}")
    } else {
        s
    }
}

/// Unique identifiers in order: the second `x` is `x_2`, and so on.
#[derive(Default)]
struct Names(HashMap<String, usize>);

impl Names {
    fn take(&mut self, base: String) -> String {
        let n = self.0.entry(base.clone()).or_insert(0);
        *n += 1;
        if *n == 1 { base } else { format!("{base}_{n}") }
    }
}

fn doc(s: &str) -> String {
    s.replace('\n', " ")
}

/// The file a type goes into: its identifier's first letter (UE prefixes kept: `U`, `A`, `F`...).
fn bucket(id: &str) -> String {
    match id.trim_start_matches('_').chars().next() {
        Some(c) if c.is_ascii_alphabetic() => c.to_ascii_lowercase().to_string(),
        _ => "other".into(),
    }
}

const USAGE: &str = "usage: pdbscan <client|server|pdb> map --out <dir> [--crate <name>] [--linux-map <file>] [--linux-layout <file>]";

/// `pdbscan <pdb> map --out <dir> [--crate <name>] [--linux-map <file>] [--linux-layout <file>]`:
/// reads the PDB and the Linux inputs, writes the crate, returns the summary to print.
pub fn command(pdb_path: &Path, args: &[String]) -> Result<String, String> {
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let read = |f: &str| std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"));
    let out_dir = flag("--out").ok_or(USAGE)?;
    let linux = flag("--linux-map").map(|f| read(&f).map(|text| crate::linux_bin_index::parse_linux_map_text(&text))).transpose()?;
    let layouts = flag("--linux-layout").map(|f| read(&f).and_then(|text| ark_contracts::type_layout::parse(&text).map_err(|e| format!("{f}: {e}")))).transpose()?;
    let t0 = std::time::Instant::now();
    let pdb_err = |e: pdb::Error| format!("{}: {e}", pdb_path.display());
    let file = std::fs::File::open(pdb_path).map_err(|e| format!("{}: {e}", pdb_path.display()))?;
    let mut pdb = pdb::PDB::open(file).map_err(pdb_err)?;
    let raw_tpi = crate::types::read_raw_tpi(&mut pdb).map_err(pdb_err)?;
    let publics = publics(&mut pdb)?;
    let info = pdb.type_information().map_err(pdb_err)?;
    let t = Types::new(&info, raw_tpi).map_err(pdb_err)?;
    let name = flag("--crate").unwrap_or_else(|| "ase-map".into());
    let source = pdb_path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let s = generate(&t, &publics, linux.as_deref(), layouts.as_deref(), Path::new(&out_dir), &name, &source)?;
    let mut out = format!(
        "{out_dir}: {} types ({} fields, {} vtable slots), {} enums, {} functions, {} globals, {} Linux addresses; {:.1} MB in {:.1} s",
        s.types,
        s.fields,
        s.vslots,
        s.enums,
        s.funcs,
        s.data,
        s.linux,
        s.bytes as f64 / 1e6,
        t0.elapsed().as_secs_f64()
    );
    if let Some(l) = &layouts {
        let _ = write!(
            out,
            "\n  Linux layouts: {} of {} reflected classes and structs matched a PDB type; their fields: {} reflected, {} between reflected ones, {} with no Linux offset",
            s.linux_types,
            l.len(),
            s.linux_reflected,
            s.linux_between,
            s.linux_unknown
        );
    }
    Ok(out)
}

/// Writes the crate.
pub fn generate(
    t: &Types,
    publics: &[Public],
    linux: Option<&[(u64, u32, String)]>,
    layouts: Option<&[Struct]>,
    out: &Path,
    crate_name: &str,
    source: &str,
) -> Result<Stats, String> {
    let mut st = Stats::default();
    let linux_types = layouts.map(|l| crate::linux_layout::lay(t, l)).unwrap_or_default();
    let src = out.join("src");
    let types_dir = src.join("types");
    std::fs::create_dir_all(&types_dir).map_err(|e| format!("{}: {e}", types_dir.display()))?;
    let write = |path: &Path, text: &str, st: &mut Stats| -> Result<(), String> {
        st.bytes += text.len();
        std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
    };

    // Types and enums, sorted by name for stable output.
    let defs: BTreeMap<&String, pdb::TypeIndex> = t.defs().iter().map(|(n, i)| (n, *i)).collect();
    let mut index = Index::default();
    let mut buckets: BTreeMap<String, String> = BTreeMap::new();
    let mut type_ids = Names::default();
    let mut enums = String::new();
    let mut enum_ids = Names::default();
    for (&name, &idx) in &defs {
        match t.get(idx) {
            Some(TypeData::Enumeration(_)) => {
                let id = enum_ids.take(ident(name));
                let _ = writeln!(enums, "/// `enum {}`\npub mod {id} {{", doc(name));
                let mut ids = Names::default();
                for (n, v) in t.enumerators(idx) {
                    let _ = writeln!(enums, "    /// `{}`\n    pub const {}: i64 = {v};", doc(&n), ids.take(ident(&n)));
                    let _ = writeln!(index.enums, "E\t{name}\t{n}\t{v}");
                }
                enums.push_str("}\n");
                st.enums += 1;
            }
            Some(TypeData::Class(_)) | Some(TypeData::Union(_)) => {
                let id = type_ids.take(ident(name));
                let text = buckets.entry(bucket(&id)).or_default();
                type_module(t, name, idx, &id, linux_types.get(name.as_str()), text, &mut index, &mut st);
                st.types += 1;
            }
            _ => {}
        }
    }
    let mut types_mod = String::from("//! Generated by `pdbscan map`: every class, struct and union of the PDB.\n");
    for (b, text) in &buckets {
        let _ = writeln!(types_mod, "mod {b};\npub use {b}::*;");
        write(&types_dir.join(format!("{b}.rs")), &format!("#![allow(non_snake_case, non_upper_case_globals, dead_code, clippy::all)]\n{text}"), &mut st)?;
    }
    write(&types_dir.join("mod.rs"), &types_mod, &mut st)?;
    write(&src.join("enums.rs"), &format!("//! Generated by `pdbscan map`: every enum of the PDB.\n#![allow(non_snake_case, non_upper_case_globals, dead_code, clippy::all)]\n{enums}"), &mut st)?;

    // Functions and globals by qualified name.
    let (mut funcs, mut data): (Vec<&Public>, Vec<&Public>) = publics.iter().partition(|p| p.function);
    funcs.sort_by_key(|p| p.rva);
    data.sort_by_key(|p| p.rva);
    for p in &funcs {
        let _ = writeln!(index.symbols, "R\t{}\t{:#x}", qualified_name(&p.demangled), p.rva);
    }
    for p in &data {
        let _ = writeln!(index.symbols, "G\t{}\t{:#x}", qualified_name(&p.demangled), p.rva);
    }
    let (ftext, n) = symbol_tree(&funcs, "RVA", |p| format!("{:#x}", p.rva));
    st.funcs = n;
    write(&src.join("funcs.rs"), &ftext, &mut st)?;
    let (dtext, n) = symbol_tree(&data, "RVA", |p| format!("{:#x}", p.rva));
    st.data = n;
    write(&src.join("data.rs"), &dtext, &mut st)?;

    let mut lib = format!(
        "//! `{crate_name}`: generated by `pdbscan map` from {source}. Do not edit; regenerate.\n#![allow(non_snake_case, non_upper_case_globals, dead_code, clippy::all)]\npub mod types;\npub mod enums;\npub mod funcs;\npub mod data;\n"
    );
    if let Some(l) = linux {
        let mut rows: Vec<Public> = l.iter().map(|(a, _, n)| Public { rva: *a as u32, mangled: n.clone(), demangled: n.clone(), function: true }).collect();
        rows.sort_by_key(|p| p.rva);
        for p in &rows {
            let _ = writeln!(index.symbols, "L\t{}\t{:#x}", p.demangled, p.rva);
        }
        let refs: Vec<&Public> = rows.iter().collect();
        let (ltext, n) = symbol_tree(&refs, "Linux address", |p| format!("{:#x}", p.rva));
        st.linux = n;
        write(&src.join("linux.rs"), &ltext, &mut st)?;
        lib.push_str("pub mod linux;\n");
    }
    write(&src.join("lib.rs"), &lib, &mut st)?;
    let dir = out.join("index");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (file, text) in [("types", &index.types), ("vtables", &index.vtables), ("enums", &index.enums), ("symbols", &index.symbols)] {
        write(&dir.join(format!("{file}.tsv")), text, &mut st)?;
    }
    let _ = std::fs::remove_file(out.join("index.tsv"));
    write(
        &out.join("Cargo.toml"),
        &format!("[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[lib]\ndoctest = false\ntest = false\n"),
        &mut st,
    )?;
    Ok(st)
}

/// One type's module: size, bases, own fields, vtable slots.
#[allow(clippy::too_many_arguments)]
fn type_module(t: &Types, name: &str, idx: pdb::TypeIndex, id: &str, lin: Option<&LinuxType>, out: &mut String, index: &mut Index, st: &mut Stats) {
    let size = t.size(idx).unwrap_or(0);
    let base_list = t.bases(idx);
    let at: Vec<String> = base_list.iter().map(|(off, b)| format!("{}@{off:#x}", t.name(*b))).collect();
    let _ = writeln!(index.types, "S\t{name}\t{size:#x}\t{}", if at.is_empty() { "-".to_string() } else { at.join(",") });
    let bases: Vec<String> = base_list.into_iter().map(|(off, b)| format!("{} at {off:#x}", t.name(b))).collect();
    let _ = writeln!(out, "/// `{}` ({size:#x} bytes){}", doc(name), if bases.is_empty() { String::new() } else { format!(": {}", bases.join(", ")) });
    let _ = writeln!(out, "pub mod {id} {{\n    pub const SIZE: usize = {size:#x};");
    let mut ids = Names::default();
    ids.take("SIZE".into());
    ids.take("vt".into());
    ids.take("linux".into());
    let fields = t.fields(idx);
    for f in &fields {
        let fid = ids.take(ident(&f.name));
        let ty = t.name(f.ty);
        match t.bitfield_info(f.ty) {
            Some((pos, len)) => {
                let _ = writeln!(index.types, "F\t{name}\t{}\t{:#x}\t{pos}", f.name, f.offset);
                let _ = writeln!(out, "    /// `{} {}` bit {pos} ({len} bits) of the field at +{:#x}", doc(&ty), doc(&f.name), f.offset);
                let _ = writeln!(out, "    pub const {fid}: usize = {:#x};\n    pub const {fid}_BIT: u8 = {pos};\n    pub const {fid}_BITS: u8 = {len};", f.offset);
            }
            None => {
                let _ = writeln!(index.types, "F\t{name}\t{}\t{:#x}\t-", f.name, f.offset);
                let sz = t.size(f.ty).map(|s| format!(", {s} bytes")).unwrap_or_default();
                let _ = writeln!(out, "    /// `{} {}` at +{:#x}{sz}", doc(&ty), doc(&f.name), f.offset);
                let _ = writeln!(out, "    pub const {fid}: usize = {:#x};", f.offset);
            }
        }
        st.fields += 1;
    }
    if let Some(l) = lin {
        linux_module(t, name, &fields, l, out, &mut index.types, st);
    }
    let mut slots: Vec<(u32, String)> = t.all_virtuals(idx).into_iter().collect();
    if !slots.is_empty() {
        slots.sort();
        out.push_str("    /// Vtable slots (index, not byte offset).\n    pub mod vt {\n");
        let mut vids = Names::default();
        for (slot, qualified) in slots {
            let method = qualified.rsplit("::").next().unwrap_or(&qualified);
            let _ = writeln!(out, "        /// `{}`\n        pub const {}: usize = {slot};", doc(&qualified), vids.take(ident(method)));
            let _ = writeln!(index.vtables, "V\t{name}\t{method}\t{slot}");
            st.vslots += 1;
        }
        out.push_str("    }\n");
    }
    out.push_str("}\n");
}

/// A type's `linux` module: its Linux size and each field with a proven Linux offset.
fn linux_module(t: &Types, name: &str, fields: &[crate::types::Field], l: &LinuxType, out: &mut String, index: &mut String, st: &mut Stats) {
    st.linux_types += 1;
    let _ = writeln!(index, "LS\t{name}\t{:#x}\t{}", l.size, l.path);
    let _ = writeln!(
        out,
        "    /// Linux server (`{}`, `openark map linux`): size and the offsets proven by its reflection data;\n    /// a bitfield's offset is the byte holding its bit, `_BIT` the bit in that byte.\n    pub mod linux {{\n        pub const SIZE: usize = {:#x};",
        l.path, l.size
    );
    let mut ids = Names::default();
    ids.take("SIZE".into());
    for (f, placed) in fields.iter().zip(&l.fields) {
        let Some(p) = placed else {
            st.linux_unknown += 1;
            continue;
        };
        let how = match p.how {
            How::Reflected => {
                st.linux_reflected += 1;
                "reflected"
            }
            How::Between => {
                st.linux_between += 1;
                "between reflected fields that moved alike"
            }
        };
        let fid = ids.take(ident(&f.name));
        let bit = p.bit.map_or("-".to_string(), |b| b.to_string());
        let _ = writeln!(index, "LF\t{name}\t{}\t{:#x}\t{bit}\t{}", f.name, p.byte, if p.how == How::Reflected { "r" } else { "b" });
        let _ = writeln!(out, "        /// `{} {}` ({how})", doc(&t.name(f.ty)), doc(&f.name));
        let _ = writeln!(out, "        pub const {fid}: usize = {:#x};", p.byte);
        if let Some(b) = p.bit {
            let _ = writeln!(out, "        pub const {fid}_BIT: u8 = {b};");
        }
    }
    out.push_str("    }\n");
}

/// Symbols as nested modules by their qualified name (`A::B::f` -> `A::B::f`); returns the text
/// and how many constants it holds.
fn symbol_tree(rows: &[&Public], what: &str, value: impl Fn(&Public) -> String) -> (String, usize) {
    #[derive(Default)]
    struct Node {
        kids: BTreeMap<String, Node>,
        consts: Vec<(String, String, String)>,
        ids: Names,
    }
    let mut root = Node::default();
    let mut n = 0;
    for p in rows {
        let qualified = qualified_name(&p.demangled);
        let parts = split_qualified(&qualified);
        let Some((last, path)) = parts.split_last() else { continue };
        let mut node = &mut root;
        for part in path {
            node = node.kids.entry(ident(part)).or_default();
        }
        let id = node.ids.take(ident(last));
        node.consts.push((id, value(p), p.demangled.clone()));
        n += 1;
    }
    fn emit(node: &Node, depth: usize, what: &str, out: &mut String) {
        let pad = "    ".repeat(depth);
        for (id, v, sig) in &node.consts {
            let _ = writeln!(out, "{pad}/// {what} of `{}`\n{pad}pub const {id}: usize = {v};", doc(sig));
        }
        for (k, kid) in &node.kids {
            // A module may share a constant's name (a function and a class of the same name).
            let name = if node.consts.iter().any(|c| c.0 == *k) { format!("{k}_") } else { k.clone() };
            let _ = writeln!(out, "{pad}pub mod {name} {{");
            emit(kid, depth + 1, what, out);
            let _ = writeln!(out, "{pad}}}");
        }
    }
    let mut out = String::from("//! Generated by `pdbscan map`.\n#![allow(non_snake_case, non_upper_case_globals, dead_code, clippy::all)]\n");
    emit(&root, 0, what, &mut out);
    (out, n)
}

/// `public: virtual bool __cdecl A::B::f(int) const` -> `A::B::f`.
pub fn qualified_name(demangled: &str) -> String {
    // The name ends where its argument list starts: the last top-level `(` that follows the name.
    let mut depth = 0i32;
    let mut cut = demangled.len();
    for (i, c) in demangled.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            '(' if depth == 0 => {
                cut = i;
                break;
            }
            _ => {}
        }
    }
    let head = &demangled[..cut];
    // The name is the last top-level space-separated token.
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in head.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ' ' if depth == 0 => start = i + 1,
            _ => {}
        }
    }
    head[start..].to_string()
}

/// `A<B::C>::f` -> [`A<B::C>`, `f`]: splits at top-level `::`.
pub fn split_qualified(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let b = q.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if c == '<' || c == '(' {
            depth += 1;
        } else if c == '>' || c == ')' {
            depth -= 1;
        }
        if depth == 0 && c == ':' && b.get(i + 1) == Some(&b':') {
            out.push(std::mem::take(&mut cur));
            i += 2;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    out.push(cur);
    out.retain(|s| !s.is_empty());
    out
}

/// Every public symbol of a PDB with its RVA and demangled signature.
pub fn publics<'s, S: pdb::Source<'s> + 's>(pdb: &mut pdb::PDB<'s, S>) -> Result<Vec<Public>, String> {
    use pdb::FallibleIterator;
    let map = pdb.address_map().map_err(|e| format!("address map: {e}"))?;
    let syms = pdb.global_symbols().map_err(|e| format!("global symbols: {e}"))?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut it = syms.iter();
    while let Some(s) = it.next().map_err(|e| format!("symbols: {e}"))? {
        if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
            let Some(rva) = p.offset.to_rva(&map) else { continue };
            let mangled = p.name.to_string().into_owned();
            if !seen.insert((rva.0, mangled.clone())) {
                continue;
            }
            let demangled = crate::scan::demangle_full(&mangled);
            out.push(Public { rva: rva.0, mangled, demangled, function: p.function });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_identifiers_and_qualified_names_split_at_top_level() {
        assert_eq!(ident("TArray<FVector,TSizedDefaultAllocator<32> >"), "TArray_FVector_TSizedDefaultAllocator_32");
        assert_eq!(ident("type"), "_type");
        assert_eq!(ident("2D"), "_2D");
        assert_eq!(ident("operator<<"), "op_shl");
        assert_eq!(ident("~UObject"), "dtor_UObject");
        assert_eq!(ident("operator unsigned int"), "op_cast_unsigned_int");
        assert_eq!(ident("_"), "unnamed");
        assert_eq!(qualified_name("public: virtual bool __cdecl UProperty::NetSerializeItem(class FArchive &, void *) const"), "UProperty::NetSerializeItem");
        assert_eq!(qualified_name("bool __cdecl ReadPackedVector<1000, 31>(class FVector &, class FArchive &)"), "ReadPackedVector<1000, 31>");
        assert_eq!(split_qualified("UScriptStruct::TCppStructOps<FVector::Inner>::NetSerialize"), ["UScriptStruct", "TCppStructOps<FVector::Inner>", "NetSerialize"]);
        let mut n = Names::default();
        assert_eq!([n.take("f".into()), n.take("f".into()), n.take("g".into())], ["f", "f_2", "g"]);
    }

    #[test]
    fn symbols_nest_by_qualified_name_and_overloads_number_in_rva_order() {
        let p = |rva: u32, d: &str| Public { rva, mangled: d.into(), demangled: d.into(), function: true };
        let rows = [p(0x10, "void __cdecl A::f(int)"), p(0x20, "void __cdecl A::f(float)"), p(0x30, "int __cdecl g(void)")];
        let refs: Vec<&Public> = rows.iter().collect();
        let (text, n) = symbol_tree(&refs, "RVA", |p| format!("{:#x}", p.rva));
        assert_eq!(n, 3);
        assert!(text.contains("pub const g: usize = 0x30;"));
        assert!(text.contains("pub mod A {\n    /// RVA of `void __cdecl A::f(int)`\n    pub const f: usize = 0x10;\n    /// RVA of `void __cdecl A::f(float)`\n    pub const f_2: usize = 0x20;"));
    }
}
