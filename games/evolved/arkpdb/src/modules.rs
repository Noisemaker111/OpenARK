//! `pdbscan modules`: the PDB's object files grouped by engine module, and with `--size` each
//! module's functions (S_*PROC32 in its symbols) and code bytes (executable section
//! contributions): the sizing a rewrite plan quotes (Stage 88). `--funcs <file>` writes every
//! procedure as `module<TAB>code bytes<TAB>name` for grouping by name.
use crate::outln;
use pdb::{FallibleIterator, PDB};
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

pub fn print_modules(pdb_path: &Path, size: bool, funcs_out: Option<&Path>) -> pdb::Result<()> {
    // `--size`: also each module's functions (S_*PROC32 in its symbols) and code bytes
    // (executable section contributions), the sizing a rewrite plan quotes (Stage 88).
    let size = size || funcs_out.is_some();
    let mut funcs_tsv = String::new();
    let mut pdb = PDB::open(File::open(pdb_path)?)?;
    let dbi = pdb.debug_information()?;
    let mut by_dir: BTreeMap<String, [u64; 3]> = BTreeMap::new();
    let mut keys: Vec<String> = Vec::new();
    let mut mods = Vec::new();
    let mut it = dbi.modules()?;
    while let Some(m) = it.next()? {
        let name = m.object_file_name().to_string().replace('\\', "/");
        let key = name
            .split("/Shipping/")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .unwrap_or_else(|| name.rsplit('/').next().unwrap_or(&name))
            .to_string();
        by_dir.entry(key.clone()).or_default()[0] += 1;
        keys.push(key);
        if size {
            mods.push(m);
        }
    }
    if size {
        let mut contrib = dbi.section_contributions()?;
        while let Some(c) = contrib.next()? {
            if c.characteristics.executable()
                && let Some(k) = keys.get(c.module)
            {
                by_dir.get_mut(k).expect("module key")[2] += u64::from(c.size);
            }
        }
        for (i, m) in mods.iter().enumerate() {
            let Some(info) = pdb.module_info(m)? else { continue };
            let mut syms = info.symbols()?;
            let mut n = 0u64;
            while let Some(sym) = syms.next()? {
                if let Ok(pdb::SymbolData::Procedure(p)) = sym.parse() {
                    n += 1;
                    if funcs_out.is_some() {
                        funcs_tsv.push_str(&format!("{}\t{}\t{}\n", keys[i], p.len, p.name));
                    }
                }
            }
            by_dir.get_mut(&keys[i]).expect("module key")[1] += n;
        }
        let mut rows: Vec<_> = by_dir.into_iter().collect();
        rows.sort_by(|a, b| b.1[2].cmp(&a.1[2]));
        let (f, b): (u64, u64) = rows.iter().fold((0, 0), |(f, b), (_, v)| (f + v[1], b + v[2]));
        outln!("{:>6} {:>8} {:>10}  module (objects, functions, code KiB)", "objs", "funcs", "code KiB");
        for (k, v) in rows {
            outln!("{:6} {:8} {:10}  {k}", v[0], v[1], v[2] / 1024);
        }
        outln!("{:6} {f:8} {:10}  total", "", b / 1024);
        if let Some(path) = funcs_out {
            std::fs::write(path, &funcs_tsv)?;
            outln!("functions written to {}", path.display());
        }
    } else {
        for (k, v) in by_dir {
            outln!("{:6} {k}", v[0]);
        }
    }

    Ok(())
}
