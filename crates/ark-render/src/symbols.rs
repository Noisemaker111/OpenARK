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

    pub fn addr_of(&self, base: usize, name: &str) -> Option<usize> {
        self.rva(name).map(|r| base + r as usize)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, u32)> {
        self.0.iter().map(|(n, r)| (n.as_str(), *r))
    }
}

/// Byte offsets of the named fields, read from the PDB's type stream. For code that runs
/// in builds other than the one this DLL was built against (the SteamCMD server is not
/// the server exe the game install ships); takes a few seconds, so call it once.
pub fn field_offsets(path: &Path, wanted: &[(&str, &str)]) -> Result<Vec<usize>, String> {
    let mut pdb = pdb::PDB::open(std::fs::File::open(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let info = pdb.type_information().map_err(|e| e.to_string())?;
    let types = arkpdb::types::Types::new(&info).map_err(|e| e.to_string())?;
    wanted
        .iter()
        .map(|(class, field)| {
            let c = types.def(class).ok_or_else(|| format!("no class {class}"))?;
            types.fields(c).into_iter().find(|f| f.name == *field).map(|f| f.offset as usize).ok_or_else(|| format!("no field {class}::{field}"))
        })
        .collect()
}
