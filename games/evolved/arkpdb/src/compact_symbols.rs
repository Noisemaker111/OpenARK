//! Compact pre-extracted symbol table (`ark_symbols.bin`) keyed by PE `TimeDateStamp` + `SizeOfImage`.
//!
//! Replaces the `336 MB` `ShooterGame.pdb` in thin-client installs with a ~20–50 KB binary
//! table containing every runtime-resolved public symbol RVA, protected by an IEEE CRC32
//! checksum and validated against the loaded executable's PE header.

use pdb::FallibleIterator;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

pub const COMPACT_SYMBOLS_MAGIC: [u8; 8] = *b"ARKSYMV1";
pub const COMPACT_SYMBOLS_VERSION: u32 = 1;
pub const COMPACT_SYMBOLS_FLAG_PREFIX_DELTA: u32 = 1;
const HEADER_LEN: usize = 32;

/// Unique PE executable identity used to guarantee `ark_symbols.bin` matches the exact game build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PeIdentity {
    pub time_date_stamp: u32,
    pub size_of_image: u32,
}

impl PeIdentity {
    /// Parses `TimeDateStamp` and `SizeOfImage` from raw PE header bytes (on disk or mapped).
    pub fn from_bytes(header: &[u8]) -> Option<Self> {
        if header.len() < 0x40 || &header[0..2] != b"MZ" {
            return None;
        }
        let e_lfanew = u32::from_le_bytes(header[0x3c..0x40].try_into().ok()?) as usize;
        // NT signature (4) + COFF FileHeader (20) + OptionalHeader up to SizeOfImage (60) = 84 bytes
        let need = e_lfanew.checked_add(24 + 60)?;
        if header.len() < need || &header[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
            return None;
        }
        let time_date_stamp =
            u32::from_le_bytes(header[e_lfanew + 8..e_lfanew + 12].try_into().ok()?);
        let opt_magic =
            u16::from_le_bytes(header[e_lfanew + 24..e_lfanew + 26].try_into().ok()?);
        if opt_magic != 0x020b && opt_magic != 0x010b {
            return None;
        }
        let size_of_image =
            u32::from_le_bytes(header[e_lfanew + 24 + 56..e_lfanew + 24 + 60].try_into().ok()?);
        if size_of_image == 0 {
            return None;
        }
        Some(Self {
            time_date_stamp,
            size_of_image,
        })
    }

    /// Reads `PeIdentity` from an `.exe` / `.dll` file on disk (reads at most 4 KiB).
    pub fn from_file(path: &Path) -> io::Result<Self> {
        let mut f = File::open(path)?;
        let mut buf = [0u8; 4096];
        let mut total = 0usize;
        while total < buf.len() {
            let n = f.read(&mut buf[total..])?;
            if n == 0 {
                break;
            }
            total += n;
        }
        Self::from_bytes(&buf[..total]).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("not a valid PE image: {}", path.display()),
            )
        })
    }

    /// Reads `PeIdentity` from an in-memory mapped PE image at `base`.
    ///
    /// # Safety
    /// `base` must be 0 or point to the mapped MZ/PE header of a loaded Windows module.
    pub unsafe fn from_module_base(base: usize) -> Option<Self> {
        if base == 0 {
            return None;
        }
        let dos = unsafe { std::slice::from_raw_parts(base as *const u8, 0x40) };
        if &dos[0..2] != b"MZ" {
            return None;
        }
        let e_lfanew = u32::from_le_bytes(dos[0x3c..0x40].try_into().ok()?) as usize;
        if e_lfanew > 0x4000 {
            return None;
        }
        let need = e_lfanew.checked_add(24 + 60)?;
        let header = unsafe { std::slice::from_raw_parts(base as *const u8, need) };
        Self::from_bytes(header)
    }
}

/// Standard IEEE 802.3 CRC32 (zero external crate dependencies).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Compact pre-extracted public symbol RVA table validated by `PeIdentity` + CRC32.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactSymbolTable {
    pub pe: PeIdentity,
    pub symbols: BTreeMap<String, u32>,
}

impl CompactSymbolTable {
    pub fn new(pe: PeIdentity, symbols: BTreeMap<String, u32>) -> Self {
        Self { pe, symbols }
    }

    /// Encodes the table into the compact `ARKSYMV1` prefix-delta binary format.
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(self.symbols.len() * 40);
        let mut prev: &[u8] = &[];
        for (name, &rva) in &self.symbols {
            let nb = name.as_bytes();
            let shared = prev
                .iter()
                .zip(nb.iter())
                .take_while(|(a, b)| a == b)
                .count()
                .min(u8::MAX as usize);
            let suffix = &nb[shared..];
            assert!(
                suffix.len() <= u16::MAX as usize,
                "symbol name exceeds 65535 bytes"
            );
            payload.extend_from_slice(&rva.to_le_bytes());
            payload.push(shared as u8);
            payload.extend_from_slice(&(suffix.len() as u16).to_le_bytes());
            payload.extend_from_slice(suffix);
            prev = nb;
        }

        let crc = crc32_ieee(&payload);
        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(&COMPACT_SYMBOLS_MAGIC);
        out.extend_from_slice(&COMPACT_SYMBOLS_VERSION.to_le_bytes());
        out.extend_from_slice(&COMPACT_SYMBOLS_FLAG_PREFIX_DELTA.to_le_bytes());
        out.extend_from_slice(&self.pe.time_date_stamp.to_le_bytes());
        out.extend_from_slice(&self.pe.size_of_image.to_le_bytes());
        out.extend_from_slice(&(self.symbols.len() as u32).to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        debug_assert_eq!(out.len(), HEADER_LEN);
        out.extend_from_slice(&payload);
        out
    }

    /// Decodes an `ARKSYMV1` binary buffer, verifying magic, version, CRC32, and optional PE identity.
    pub fn decode(bytes: &[u8], expected_pe: Option<PeIdentity>) -> Result<Self, String> {
        if bytes.len() < HEADER_LEN {
            return Err(format!(
                "ark_symbols truncated header: {} < {HEADER_LEN} bytes",
                bytes.len()
            ));
        }
        if bytes[0..8] != COMPACT_SYMBOLS_MAGIC {
            return Err("ark_symbols invalid magic".into());
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if version != COMPACT_SYMBOLS_VERSION {
            return Err(format!("ark_symbols unsupported version {version}"));
        }
        let flags = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        if flags != COMPACT_SYMBOLS_FLAG_PREFIX_DELTA {
            return Err(format!("ark_symbols unsupported flags {flags:#x}"));
        }
        let pe = PeIdentity {
            time_date_stamp: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            size_of_image: u32::from_le_bytes(bytes[20..24].try_into().unwrap()),
        };
        let count = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
        let expected_crc = u32::from_le_bytes(bytes[28..32].try_into().unwrap());

        let payload = &bytes[HEADER_LEN..];
        let actual_crc = crc32_ieee(payload);
        if actual_crc != expected_crc {
            return Err(format!(
                "ark_symbols CRC32 mismatch: expected {expected_crc:#010x}, got {actual_crc:#010x}"
            ));
        }

        if let Some(want) = expected_pe
            && pe != want {
                return Err(format!(
                    "ark_symbols PE mismatch: table has ts={:#x} size={:#x}, exe has ts={:#x} size={:#x}",
                    pe.time_date_stamp, pe.size_of_image, want.time_date_stamp, want.size_of_image
                ));
            }

        let mut pos = 0usize;
        let mut prev = String::new();
        let mut symbols = BTreeMap::new();
        for idx in 0..count {
            if pos + 7 > payload.len() {
                return Err(format!("ark_symbols truncated at entry {idx}/{count}"));
            }
            let rva = u32::from_le_bytes(payload[pos..pos + 4].try_into().unwrap());
            let shared = payload[pos + 4] as usize;
            let suffix_len = u16::from_le_bytes(payload[pos + 5..pos + 7].try_into().unwrap()) as usize;
            pos += 7;
            if pos + suffix_len > payload.len() {
                return Err(format!("ark_symbols truncated string at entry {idx}/{count}"));
            }
            if shared > prev.len() {
                return Err(format!("ark_symbols invalid prefix len {shared} > {}", prev.len()));
            }
            let mut full = Vec::with_capacity(shared + suffix_len);
            full.extend_from_slice(&prev.as_bytes()[..shared]);
            full.extend_from_slice(&payload[pos..pos + suffix_len]);
            pos += suffix_len;
            let name = String::from_utf8(full)
                .map_err(|e| format!("ark_symbols invalid UTF-8 at entry {idx}: {e}"))?;
            prev = name.clone();
            symbols.insert(name, rva);
        }
        if pos != payload.len() {
            return Err(format!(
                "ark_symbols trailing bytes: consumed {pos} of {}",
                payload.len()
            ));
        }
        Ok(Self { pe, symbols })
    }

    pub fn save_to_file(&self, path: &Path) -> io::Result<usize> {
        let encoded = self.encode();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        fs::write(path, &encoded)?;
        Ok(encoded.len())
    }

    pub fn load_from_file(path: &Path, expected_pe: Option<PeIdentity>) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::decode(&bytes, expected_pe)
    }

    /// Emits a compact deterministic JSON representation for human inspection or tooling.
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(self.symbols.len() * 72 + 128);
        out.push_str(&format!(
            "{{\n  \"version\": {},\n  \"pe_time_date_stamp\": {},\n  \"pe_size_of_image\": {},\n  \"symbol_count\": {},\n  \"symbols\": {{\n",
            COMPACT_SYMBOLS_VERSION,
            self.pe.time_date_stamp,
            self.pe.size_of_image,
            self.symbols.len()
        ));
        let total = self.symbols.len();
        for (i, (name, rva)) in self.symbols.iter().enumerate() {
            out.push_str("    \"");
            for ch in name.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    c => out.push(c),
                }
            }
            out.push_str(&format!("\": {rva}"));
            if i + 1 < total {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  }\n}\n");
        out
    }
}

/// Scans Rust source directories for every MSVC-mangled (`?...`) and IAT (`__imp_...`)
/// runtime symbol literal plus vtable prefix filters used by `ark-render`.
pub fn collect_referenced_symbols(src_dirs: &[&Path]) -> io::Result<(BTreeSet<String>, Vec<String>)> {
    let mut exact = BTreeSet::new();
    let mut prefix_set = BTreeSet::new();
    // Always preserve viewport client vtable prefix scans used by `headless.rs`.
    prefix_set.insert("??_7UGameViewportClient@@".to_string());
    prefix_set.insert("??_7UShooterGameViewportClient@@".to_string());

    fn walk(dir: &Path, exact: &mut BTreeSet<String>, prefixes: &mut BTreeSet<String>) -> io::Result<()> {
        if !dir.exists() {
            return Ok(());
        }
        if dir.is_file() {
            if dir.extension().and_then(|e| e.to_str()) == Some("rs") {
                scan_rust_source(&fs::read_to_string(dir)?, exact, prefixes);
            }
            return Ok(());
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                walk(&path, exact, prefixes)?;
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                scan_rust_source(&fs::read_to_string(&path)?, exact, prefixes);
            }
        }
        Ok(())
    }

    for &d in src_dirs {
        walk(d, &mut exact, &mut prefix_set)?;
    }
    Ok((exact, prefix_set.into_iter().collect()))
}

/// Every string literal in `src` that names an engine symbol. A real Rust lexer, not a quote
/// matcher: it skips comments, char and byte literals (`'"'`, `b'"'`) and lifetimes, and reads
/// raw strings (`r"..."`, `r#"..."#`) without escapes. A quote matcher loses sync at the first
/// `'"'` or raw string ending in `\`, and every symbol after it silently misses ark_symbols.bin
/// (Dec 2026: the inspect preview's `UPreviewImage` and 13 `FWindowsPlatformFile` hooks).
fn scan_rust_source(src: &str, exact: &mut BTreeSet<String>, prefixes: &mut BTreeSet<String>) {
    for lit in rust_string_literals(src) {
        if lit.len() >= 4
            && (lit.starts_with('?') || lit.starts_with("__imp_"))
            && lit.is_ascii()
            && !lit.bytes().any(|b| b.is_ascii_whitespace() || b == b'\\')
        {
            if lit.starts_with("??_7") && lit.ends_with("@@") {
                prefixes.insert(lit.to_string());
            } else {
                exact.insert(lit.to_string());
            }
        }
    }
}

/// The raw text between the quotes of every string literal (escapes left as written; callers
/// reject any literal holding a backslash, which no mangled symbol has).
fn rust_string_literals(src: &str) -> Vec<&str> {
    let b = src.as_bytes();
    let n = b.len();
    let ident = |i: usize| i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_');
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut depth = 1;
                i += 2;
                while i < n && depth > 0 {
                    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            // Raw strings: r"..", r#".."#, br"..", cr".." (not the tail of an identifier).
            b'r' | b'b' | b'c' if i == 0 || !ident(i - 1) => {
                let mut j = i + 1;
                if b[i] != b'r' && b.get(j) == Some(&b'r') {
                    j += 1;
                } else if b[i] != b'r' {
                    // b"..", c"..": an ordinary string with a prefix; b'x': a byte literal.
                    i = j;
                    continue;
                }
                let hashes = b[j..].iter().take_while(|&&c| c == b'#').count();
                j += hashes;
                if b.get(j) != Some(&b'"') {
                    i += 1;
                    while ident(i) {
                        i += 1;
                    }
                    continue;
                }
                let start = j + 1;
                let mut k = start;
                let end = loop {
                    if k >= n {
                        break n;
                    }
                    if b[k] == b'"' && b[k + 1..].iter().take(hashes).filter(|&&c| c == b'#').count() == hashes {
                        break k;
                    }
                    k += 1;
                };
                out.push(&src[start..end]);
                i = (end + 1 + hashes).min(n);
            }
            b'\'' => {
                // Char literal ('x', '\'', '\u{..}', '"') or a lifetime ('a, 'static).
                if b.get(i + 1) == Some(&b'\\') {
                    let mut j = i + 3; // past the escaped char, so '\'' ends at its own quote
                    while j < n && b[j] != b'\'' {
                        j += 1;
                    }
                    i = j + 1;
                } else {
                    let ch_len = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                    i += if b.get(i + 1 + ch_len) == Some(&b'\'') { 2 + ch_len } else { 1 };
                }
            }
            b'"' => {
                let start = i + 1;
                let mut j = start;
                while j < n && b[j] != b'"' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                out.push(&src[start..j.min(n)]);
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// Extracts every matching public symbol RVA from `pdb_path`, bound to `exe_path`'s `PeIdentity`.
pub fn extract_from_pdb(
    exe_path: &Path,
    pdb_path: &Path,
    exact: &BTreeSet<String>,
    prefixes: &[String],
) -> Result<CompactSymbolTable, String> {
    let pe = PeIdentity::from_file(exe_path)
        .map_err(|e| format!("read PE identity from {}: {e}", exe_path.display()))?;
    let file = File::open(pdb_path).map_err(|e| format!("open {}: {e}", pdb_path.display()))?;
    let mut pdb = pdb::PDB::open(file).map_err(|e| format!("parse PDB: {e}"))?;
    let map = pdb.address_map().map_err(|e| format!("address map: {e}"))?;
    let syms = pdb.global_symbols().map_err(|e| format!("global symbols: {e}"))?;

    let mut out = BTreeMap::new();
    let mut it = syms.iter();
    while let Some(s) = it.next().map_err(|e| format!("iter symbols: {e}"))? {
        if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
            let name = p.name.to_string();
            let matched = exact.contains(name.as_ref())
                || prefixes.iter().any(|pref| name.starts_with(pref.as_str()));
            if matched
                && let Some(rva) = p.offset.to_rva(&map) {
                    out.insert(name.into_owned(), rva.0);
                }
        }
    }
    Ok(CompactSymbolTable::new(pe, out))
}

/// The source names `table` cannot resolve: exact names it lacks and vtable prefixes that matched
/// nothing. A payload that names one of these compiles but finds no address in the game
/// (`ark-render/tools/symbols.ts` fails `bun run check` on any).
pub fn unresolved(table: &CompactSymbolTable, exact: &BTreeSet<String>, prefixes: &[String]) -> Vec<String> {
    let mut out: Vec<String> = exact.iter().filter(|n| !table.symbols.contains_key(*n)).cloned().collect();
    for p in prefixes {
        if table.symbols.range(p.clone()..).next().is_none_or(|(n, _)| !n.starts_with(p.as_str())) {
            out.push(p.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_pe_header(time_date_stamp: u32, size_of_image: u32) -> Vec<u8> {
        let mut buf = vec![0u8; 512];
        buf[0..2].copy_from_slice(b"MZ");
        let lfanew: u32 = 0x80;
        buf[0x3c..0x40].copy_from_slice(&lfanew.to_le_bytes());
        let pe = lfanew as usize;
        buf[pe..pe + 4].copy_from_slice(b"PE\0\0");
        buf[pe + 8..pe + 12].copy_from_slice(&time_date_stamp.to_le_bytes());
        buf[pe + 24..pe + 26].copy_from_slice(&0x020bu16.to_le_bytes()); // PE32+
        buf[pe + 24 + 56..pe + 24 + 60].copy_from_slice(&size_of_image.to_le_bytes());
        buf
    }

    #[test]
    fn pe_identity_parses_valid_and_rejects_corrupt_headers() {
        let hdr = synthetic_pe_header(0x6543_210f, 0x05a0_0000);
        assert_eq!(
            PeIdentity::from_bytes(&hdr),
            Some(PeIdentity {
                time_date_stamp: 0x6543_210f,
                size_of_image: 0x05a0_0000,
            })
        );
        assert_eq!(PeIdentity::from_bytes(&hdr[..16]), None);
        let mut bad_mz = hdr.clone();
        bad_mz[0] = b'X';
        assert_eq!(PeIdentity::from_bytes(&bad_mz), None);
        let mut bad_pe = hdr.clone();
        bad_pe[0x80] = b'X';
        assert_eq!(PeIdentity::from_bytes(&bad_pe), None);
    }

    #[test]
    fn compact_table_round_trip_crc_and_pe_validation() {
        let pe = PeIdentity {
            time_date_stamp: 0x6789_abcd,
            size_of_image: 0x0512_3000,
        };
        let mut map = BTreeMap::new();
        map.insert("??_7FWindowsPlatformFile@@6B@".into(), 0x0482_5d00);
        map.insert("??_7UGameEngine@@6BUObject@@@".into(), 0x0490_1200);
        map.insert("?GWorld@@3VUWorldProxy@@A".into(), 0x0501_2340);
        map.insert("__imp_towupper".into(), 0x0399_0010);
        let tbl = CompactSymbolTable::new(pe, map);

        let encoded = tbl.encode();
        let decoded = CompactSymbolTable::decode(&encoded, Some(pe)).unwrap();
        assert_eq!(decoded, tbl);

        // Wrong TimeDateStamp must fail cleanly
        let wrong_ts = PeIdentity {
            time_date_stamp: pe.time_date_stamp ^ 1,
            ..pe
        };
        assert!(CompactSymbolTable::decode(&encoded, Some(wrong_ts)).is_err());

        // Wrong SizeOfImage must fail cleanly
        let wrong_sz = PeIdentity {
            size_of_image: pe.size_of_image + 0x1000,
            ..pe
        };
        assert!(CompactSymbolTable::decode(&encoded, Some(wrong_sz)).is_err());

        // Single-bit payload flip must fail CRC32 check
        let mut corrupted = encoded.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x01;
        assert!(CompactSymbolTable::decode(&corrupted, Some(pe)).is_err());
    }

    #[test]
    fn source_scanner_captures_mangled_iat_and_vtable_prefixes() {
        let sample = r#"
            const A: &str = "?GWorld@@3VUWorldProxy@@A";
            const B: &str = "__imp_towupper";
            const C: &str = "??_7UGameViewportClient@@";
            const NOT_A_SYM: &str = "?hello world";
        "#;
        let mut exact = BTreeSet::new();
        let mut prefixes = BTreeSet::new();
        scan_rust_source(sample, &mut exact, &mut prefixes);
        assert!(exact.contains("?GWorld@@3VUWorldProxy@@A"));
        assert!(exact.contains("__imp_towupper"));
        assert!(!exact.contains("?hello world"));
        assert!(prefixes.contains("??_7UGameViewportClient@@"));
    }

    #[test]
    fn source_scanner_stays_in_sync_past_char_and_raw_string_literals() {
        // Each of these lost a quote-matching scanner its sync, and every symbol after it
        // silently missed ark_symbols.bin (the inspect preview, the file_index hooks).
        let sample = r##"
            let q = '"'; let b = b'"'; let e = '\''; let u = '\u{22}';
            fn f<'a>(x: &'a str) -> &'a str { x }
            let p = r"C:\Program Files\"; let h = r#"say "hi""#;
            // "?InAComment@@" /* "?InABlock@@" */
            const S: &str = "?StaticClass@UPreviewImage@@SAPEAVUClass@@XZ";
            const T: &str = "?FileExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z";
        "##;
        let mut exact = BTreeSet::new();
        let mut prefixes = BTreeSet::new();
        scan_rust_source(sample, &mut exact, &mut prefixes);
        assert_eq!(
            exact.into_iter().collect::<Vec<_>>(),
            ["?FileExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z", "?StaticClass@UPreviewImage@@SAPEAVUClass@@XZ"]
        );
    }

    #[test]
    fn unresolved_lists_missing_names_and_empty_prefixes() {
        let pe = PeIdentity {
            time_date_stamp: 1,
            size_of_image: 0x1000,
        };
        let mut map = BTreeMap::new();
        map.insert("?HideChatBox@AShooterHUD@@QEAAXXZ".to_string(), 0x10b9_4d0);
        map.insert("??_7UGameViewportClient@@6B@".to_string(), 0x0400_0000);
        let table = CompactSymbolTable::new(pe, map);
        let exact: BTreeSet<String> = ["?HideChatBox@AShooterHUD@@QEAAXXZ", "?HideChatBox@AShooterHUD@@QEAAX_NXZ"]
            .into_iter()
            .map(String::from)
            .collect();
        let prefixes = vec!["??_7UGameViewportClient@@".to_string(), "??_7UNoSuchClass@@".to_string()];
        assert_eq!(
            unresolved(&table, &exact, &prefixes),
            vec!["?HideChatBox@AShooterHUD@@QEAAX_NXZ".to_string(), "??_7UNoSuchClass@@".to_string()]
        );
    }
}
