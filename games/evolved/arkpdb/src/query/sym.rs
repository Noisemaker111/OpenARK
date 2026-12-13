//! `pdbscan <pdb> sym <0xRVA...>`: owning function + offset per RVA, for naming UE4 crash
//! frames (`.crashstack` addresses rebased to the exe). One line per RVA: `<rva>\t<name>`,
//! `?` when no function covers it. Uses the cached Win64 index (built once per exe).

use crate::win_index::{self, WinIndex};
use crate::outln;
use std::path::Path;

/// Name for one RVA: `Class::Fn+0xOFF`, `~Nearest+0xOFF` (past the PDB size, within 64 KiB) or `None`.
pub fn name_rva(idx: &WinIndex, rva: u32) -> Option<String> {
    if let Some(i) = idx.owner_of_rva(rva) {
        let f = &idx.funcs[i];
        return Some(format!("{}+{:#x}", pretty(&f.pretty), rva - f.rva));
    }
    let i = idx.funcs.partition_point(|f| f.rva <= rva).checked_sub(1)?;
    let f = &idx.funcs[i];
    (rva - f.rva < 0x1_0000).then(|| format!("~{}+{:#x}", pretty(&f.pretty), rva - f.rva))
}

/// Rust payload names come out of older index caches still mangled; demangle them on output.
fn pretty(name: &str) -> String {
    crate::scan::demangle_rust(name).unwrap_or_else(|| name.to_string())
}

pub fn cmd_sym(pdb_path: &Path, args: &[String]) {
    let exe = crate::image::image_for_pdb(pdb_path);
    let idx = match win_index::load_or_build(pdb_path, &exe, false) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("sym: cannot index {} + {}: {e}", pdb_path.display(), exe.display());
            std::process::exit(1);
        }
    };
    for a in args {
        let Ok(rva) = u32::from_str_radix(a.trim_start_matches("0x").trim_start_matches("0X"), 16) else {
            eprintln!("sym: {a:?} is not a hex RVA");
            continue;
        };
        outln!("{rva:#x}\t{}", name_rva(&idx, rva).unwrap_or_else(|| "?".into()));
    }
}
