use pdb::FallibleIterator;
use std::collections::HashMap;
use std::path::Path;

/// Public symbol name -> RVA, read from the PDB the game ships next to its exe.
pub struct Symbols(HashMap<String, u32>);

impl Symbols {
    pub fn load(path: &Path) -> pdb::Result<Self> {
        let mut pdb = pdb::PDB::open(std::fs::File::open(path)?)?;
        let map = pdb.address_map()?;
        let syms = pdb.global_symbols()?;
        let mut out = HashMap::new();
        let mut it = syms.iter();
        while let Some(s) = it.next()? {
            if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                if let Some(rva) = p.offset.to_rva(&map) {
                    out.insert(p.name.to_string().into_owned(), rva.0);
                }
            }
        }
        Ok(Self(out))
    }

    pub fn rva(&self, name: &str) -> Option<u32> {
        self.0.get(name).copied()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, u32)> {
        self.0.iter().map(|(n, r)| (n.as_str(), *r))
    }
}
