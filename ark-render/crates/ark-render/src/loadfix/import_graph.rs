//! Which packages a cooked package loads: the package imports in its header, as local paths.
//!
//! The game opens a package's imports one at a time on its own thread, and the first open of a
//! file costs milliseconds under a virus scanner. Reading the same headers here lets the
//! open-ahead workers (`file_index`) reach those files first, along the game's own dependencies.

use std::io::{Read, Seek, SeekFrom};

const PACKAGE_TAG: u32 = 0x9e2a_83c1;
/// Header bytes read with the open itself. Most ARK packages fit; larger ones are read once more.
const FIRST_READ: usize = 64 * 1024;
/// Larger than any cooked ARK header; a bigger size is a damaged file.
const MAX_HEADER: usize = 64 * 1024 * 1024;
const IMPORT_BYTES: usize = 28;

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }

    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }

    fn size(&mut self) -> Option<usize> {
        usize::try_from(self.i32()?).ok()
    }

    /// The raw characters of an `FString` without its terminator; `true` when they are UTF-16.
    fn fstring(&mut self) -> Option<(&'a [u8], bool)> {
        let n = self.i32()?;
        let (unit, wide) = if n < 0 { (2, true) } else { (1, false) };
        let raw = self.bytes((n.unsigned_abs() as usize).checked_mul(unit)?)?;
        Some((&raw[..raw.len().saturating_sub(unit)], wide))
    }
}

/// Reads up to the stated header size; the cursor is left just after it.
fn header_start(buf: &[u8]) -> Option<(Cursor<'_>, usize)> {
    let mut c = Cursor { buf, pos: 0 };
    if c.i32()? as u32 != PACKAGE_TAG {
        return None;
    }
    c.bytes(16)?; // legacy, UE3, UE4 and licensee versions
    let custom = c.size()?;
    c.bytes(custom.checked_mul(20)?)?;
    let size = c.size().filter(|&n| n <= MAX_HEADER)?;
    Some((c, size))
}

/// Every `/Game/...` and `/Engine/...` package this header imports, in import order.
pub(super) fn imported_packages(header: &[u8]) -> Option<Vec<String>> {
    let (mut c, _) = header_start(header)?;
    c.fstring()?; // folder name
    c.bytes(4)?; // package flags
    let (name_count, name_at) = (c.size()?, c.size()?);
    c.bytes(8)?; // exports
    let (import_count, import_at) = (c.size()?, c.size()?);

    let mut n = Cursor { buf: header, pos: name_at };
    let mut names = Vec::with_capacity(name_count.min(header.len() / 5));
    for _ in 0..name_count {
        names.push(n.fstring()?);
    }
    let name_at_index = |i: i32| usize::try_from(i).ok().and_then(|i| names.get(i).copied());

    let mut im = Cursor { buf: header, pos: import_at };
    let mut out = Vec::new();
    for _ in 0..import_count {
        im.bytes(8)?; // class package
        let class = im.i32()?;
        im.bytes(4)?; // class name number
        let outer = im.i32()?;
        let (object, number) = (im.i32()?, im.i32()?);
        if outer != 0 || name_at_index(class)?.0 != b"Package" {
            continue;
        }
        let (raw, wide) = name_at_index(object)?;
        let mut name = if wide {
            let units: Vec<u16> = raw.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(raw).into_owned()
        };
        if number > 0 {
            name.push_str(&format!("_{}", number - 1));
        }
        if name.starts_with("/Game/") || name.starts_with("/Engine/") {
            out.push(name);
        }
    }
    debug_assert_eq!(im.pos, import_at + import_count * IMPORT_BYTES);
    Some(out)
}

/// Where `package` can be on disk under the install folder `root` (lowercase, no trailing
/// separator), in the file index's key form: the seek-free copy, then the loose one.
pub(super) fn package_files(root: &str, package: &str) -> Vec<String> {
    let Some((folder, rest)) = package
        .strip_prefix("/Game/")
        .map(|r| ("shootergame", r))
        .or_else(|| package.strip_prefix("/Engine/").map(|r| ("engine", r)))
    else {
        return Vec::new();
    };
    if rest.contains(':') || rest.split(['/', '\\']).any(|p| p.is_empty() || p == "." || p == "..") {
        return Vec::new();
    }
    let rest = rest.replace('/', r"\").to_ascii_lowercase();
    let mut out = Vec::with_capacity(4);
    for tree in ["seekfreecontent", "content"] {
        for ext in ["uasset", "umap"] {
            out.push(format!(r"{root}\{folder}\{tree}\{rest}.{ext}"));
        }
    }
    out
}

/// Opens `path` and returns what it imports. The open is the point: Windows and the virus scanner
/// have then finished with this file. `None` when it could not be opened.
pub(super) fn open_and_list(path: &str) -> Option<Vec<String>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(FIRST_READ);
    if (&mut file).take(FIRST_READ as u64).read_to_end(&mut buf).is_err() {
        return Some(Vec::new());
    }
    let whole = header_start(&buf).map(|(_, size)| size).filter(|&n| n > buf.len());
    if let Some(size) = whole {
        buf.clear();
        if file.seek(SeekFrom::Start(0)).is_err() || file.take(size as u64).read_to_end(&mut buf).is_err() {
            return Some(Vec::new());
        }
    }
    Some(imported_packages(&buf).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(out: &mut Vec<u8>, s: &str) {
        out.extend((s.len() as i32 + 1).to_le_bytes());
        out.extend(s.as_bytes());
        out.push(0);
    }

    /// A cooked header with `packages` as (name, number) package imports and one class import.
    fn header(packages: &[(&str, i32)], pad: usize) -> Vec<u8> {
        let ints = |out: &mut Vec<u8>, v: &[i32]| v.iter().for_each(|i| out.extend(i.to_le_bytes()));
        let mut names = Vec::new();
        for n in ["Package", "Class", "Actor"].into_iter().chain(packages.iter().map(|p| p.0)) {
            string(&mut names, n);
        }
        names.extend(std::iter::repeat_n(0, pad));
        let mut imports = Vec::new();
        ints(&mut imports, &[0, 0, 1, 0, -1, 2, 0]); // a class inside the first package
        for (i, p) in packages.iter().enumerate() {
            ints(&mut imports, &[0, 0, 0, 0, 0, 3 + i as i32, p.1]);
        }
        let mut out = Vec::new();
        out.extend(PACKAGE_TAG.to_le_bytes());
        ints(&mut out, &[-3, 864, 405, 10, 0]);
        let start = out.len() + 4 + 9 + 4 + 24;
        let import_at = start + names.len();
        ints(&mut out, &[(import_at + imports.len()) as i32]);
        string(&mut out, "None");
        ints(&mut out, &[0, 3 + packages.len() as i32, start as i32, 0, 0, 1 + packages.len() as i32, import_at as i32]);
        assert_eq!(out.len(), start);
        out.extend(names);
        out.extend(imports);
        out
    }

    #[test]
    fn a_header_lists_its_content_packages_only() {
        let h = header(&[("/Game/A/Rex", 0), ("/Script/Engine", 0), ("/Engine/M/Mat", 0), ("/Game/A/Base", 3)], 0);
        assert_eq!(imported_packages(&h).unwrap(), ["/Game/A/Rex", "/Engine/M/Mat", "/Game/A/Base_2"]);
    }

    #[test]
    fn damaged_headers_are_refused_not_read_past() {
        let h = header(&[("/Game/A/Rex", 0)], 0);
        for cut in 0..h.len() {
            assert_eq!(imported_packages(&h[..cut]), None, "cut at {cut}");
        }
        assert_eq!(imported_packages(b"not a package at all, just text"), None);
    }

    #[test]
    fn packages_map_into_both_content_trees_of_this_install() {
        let files = package_files(r"c:\ark", "/Game/Mods/1/Bp_A");
        assert_eq!(files[0], r"c:\ark\shootergame\seekfreecontent\mods\1\bp_a.uasset");
        assert!(files.contains(&r"c:\ark\shootergame\content\mods\1\bp_a.uasset".to_string()));
        assert!(package_files(r"c:\ark", "/Engine/M/Mat").contains(&r"c:\ark\engine\content\m\mat.uasset".to_string()));
        for bad in ["/Script/Engine", "/Game/../x", "/Game/a:b", "/Game//x"] {
            assert!(package_files(r"c:\ark", bad).is_empty(), "{bad}");
        }
    }

    #[test]
    fn a_header_longer_than_the_first_read_is_read_whole() {
        let h = header(&[("/Game/A/Rex", 0)], FIRST_READ * 2);
        let path = std::env::temp_dir().join(format!("openark-import-graph-{}.uasset", std::process::id()));
        std::fs::write(&path, &h).unwrap();
        let got = open_and_list(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        assert_eq!(got.unwrap(), ["/Game/A/Rex"]);
        assert_eq!(open_and_list(path.to_str().unwrap()), None, "a missing file is not an empty package");
    }
}
