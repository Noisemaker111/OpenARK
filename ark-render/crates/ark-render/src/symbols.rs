//! Runtime symbol resolution: full PDB (`ShooterGame.pdb`) when present, with automatic
//! fallback to the PE-validated compact table (`ark_symbols.bin`, ~20–50 KB vs 336 MB PDB).

pub use arkpdb::compact_symbols::{CompactSymbolTable, PeIdentity};

use pdb::FallibleIterator;
use std::collections::HashMap;
use std::path::Path;

/// Which backing source provided the loaded symbol table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolSource {
    Pdb,
    CompactTable(PeIdentity),
}

/// Public symbol name -> RVA, read from the PDB or compact `ark_symbols.bin` next to the exe.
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

    /// Loads a compact pre-extracted `ark_symbols.bin` table, validating CRC32 and `expected_pe`.
    pub fn load_compact(
        path: &Path,
        expected_pe: Option<PeIdentity>,
    ) -> Result<(Self, PeIdentity), String> {
        let tbl = CompactSymbolTable::load_from_file(path, expected_pe)?;
        let pe = tbl.pe;
        let map: HashMap<String, u32> = tbl.symbols.into_iter().collect();
        Ok((Self(map), pe))
    }

    /// Priority-ordered loader:
    /// 1. Full `.pdb` whenever present and readable (keeps complete stack-sampler coverage).
    /// 2. Compact PE-keyed `ark_symbols.bin` fallback when `.pdb` is absent (saves `336 MB` in thin core).
    pub fn load_with_fallback(
        pdb_path: Option<&Path>,
        compact_path: Option<&Path>,
        expected_pe: Option<PeIdentity>,
    ) -> Result<(Self, SymbolSource), String> {
        let mut pdb_err: Option<String> = None;
        if let Some(p) = pdb_path {
            if p.exists() {
                match Self::load(p) {
                    Ok(s) => return Ok((s, SymbolSource::Pdb)),
                    Err(e) => pdb_err = Some(format!("pdb {}: {e}", p.display())),
                }
            }
        }
        if let Some(c) = compact_path {
            if c.exists() {
                match Self::load_compact(c, expected_pe) {
                    Ok((s, pe)) => return Ok((s, SymbolSource::CompactTable(pe))),
                    Err(e) => {
                        return Err(match pdb_err {
                            Some(pe_err) => format!("{pe_err}; compact fallback failed: {e}"),
                            None => format!("compact symbols failed: {e}"),
                        });
                    }
                }
            }
        }
        Err(pdb_err.unwrap_or_else(|| "neither ShooterGame.pdb nor ark_symbols.bin found".into()))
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
    let raw_tpi = arkpdb::types::read_raw_tpi(&mut pdb).map_err(|e| e.to_string())?;
    let info = pdb.type_information().map_err(|e| e.to_string())?;
    let types = arkpdb::types::Types::new(&info, raw_tpi).map_err(|e| e.to_string())?;
    wanted
        .iter()
        .map(|(class, field)| {
            let c = types.def(class).ok_or_else(|| format!("no class {class}"))?;
            types.fields(c).into_iter().find(|f| f.name == *field).map(|f| f.offset as usize).ok_or_else(|| format!("no field {class}::{field}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn compact_symbols_round_trip_pe_validation_and_fallback_when_pdb_absent() {
        let dir = std::env::temp_dir().join(format!(
            "ark-render-compact-syms-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Validate live module PE identity parsing on the test binary itself.
        let live_pe = unsafe { PeIdentity::from_module_base(crate::exe_base()) }
            .expect("live test binary must have a valid MZ/PE64 header");
        assert!(live_pe.size_of_image > 0);

        let pe = PeIdentity {
            time_date_stamp: 0x67a1_beef,
            size_of_image: 0x05c4_0000,
        };
        let mut syms_map = BTreeMap::new();
        syms_map.insert("??_7FWindowsPlatformFile@@6B@".into(), 0x0482_5d00);
        syms_map.insert("??_7UGameEngine@@6BUObject@@@".into(), 0x0490_1200);
        syms_map.insert("?GWorld@@3VUWorldProxy@@A".into(), 0x0501_2340);
        syms_map.insert("?Tick@UGameEngine@@UEAAXM_N@Z".into(), 0x0214_8800);
        syms_map.insert("__imp_towupper".into(), 0x0399_0010);

        let compact_path = dir.join("ark_symbols.bin");
        let missing_pdb = dir.join("ShooterGame.pdb");
        let table = CompactSymbolTable::new(pe, syms_map);
        let written = table.save_to_file(&compact_path).unwrap();
        assert!(written < 1024, "5 symbols should encode well under 1 KiB, got {written} B");

        // 1) When PDB is absent, fallback loads compact table cleanly and resolves every RVA/address.
        let (loaded, src) =
            Symbols::load_with_fallback(Some(&missing_pdb), Some(&compact_path), Some(pe)).unwrap();
        assert_eq!(src, SymbolSource::CompactTable(pe));
        assert_eq!(loaded.len(), 5);
        assert_eq!(loaded.rva("??_7FWindowsPlatformFile@@6B@"), Some(0x0482_5d00));
        assert_eq!(loaded.rva("__imp_towupper"), Some(0x0399_0010));
        assert_eq!(
            loaded.addr_of(0x1_4000_0000, "?GWorld@@3VUWorldProxy@@A"),
            Some(0x1_4501_2340)
        );
        assert_eq!(loaded.rva("?DoesNotExist@@YAXXZ"), None); // not-a-symbol

        // 2) Mismatched PE TimeDateStamp is rejected cleanly (never returns stale RVAs).
        let bad_ts = PeIdentity {
            time_date_stamp: pe.time_date_stamp.wrapping_add(1),
            ..pe
        };
        let err_ts = Symbols::load_with_fallback(Some(&missing_pdb), Some(&compact_path), Some(bad_ts))
            .err()
            .expect("PE timestamp mismatch must be rejected");
        assert!(err_ts.contains("PE mismatch"), "unexpected error: {err_ts}");

        // 3) Mismatched PE SizeOfImage is rejected cleanly.
        let bad_size = PeIdentity {
            size_of_image: pe.size_of_image + 0x1000,
            ..pe
        };
        let err_sz = Symbols::load_with_fallback(Some(&missing_pdb), Some(&compact_path), Some(bad_size))
            .err()
            .expect("PE SizeOfImage mismatch must be rejected");
        assert!(err_sz.contains("PE mismatch"), "unexpected error: {err_sz}");

        // 4) Corrupted compact file (single-bit flip) fails CRC32 cleanly.
        let mut raw = std::fs::read(&compact_path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x80;
        let bad_path = dir.join("ark_symbols_corrupt.bin");
        std::fs::write(&bad_path, &raw).unwrap();
        let err_crc = Symbols::load_with_fallback(Some(&missing_pdb), Some(&bad_path), Some(pe))
            .err()
            .expect("corrupt CRC32 must be rejected");
        assert!(err_crc.contains("CRC32"), "unexpected error: {err_crc}");

        // 5) When PDB exists but is unreadable, fallback still recovers via compact table.
        std::fs::write(&missing_pdb, b"not-a-real-pdb").unwrap();
        let (recovered, rec_src) =
            Symbols::load_with_fallback(Some(&missing_pdb), Some(&compact_path), Some(pe)).unwrap();
        assert_eq!(rec_src, SymbolSource::CompactTable(pe));
        assert_eq!(recovered.len(), 5);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
