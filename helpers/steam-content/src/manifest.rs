//! SteamPipe depot manifest (`depotcache/<depot>_<gid>.manifest`, or the CDN
//! manifest after unzip). Layout: sections of `u32 magic, u32 len, bytes`,
//! terminated by a bare `u32` END magic (no length; learned live 2026-12-12).
//! Protobuf field numbers follow SteamKit2 `ContentManifestPayload` / `ContentManifestMetadata`.

use std::collections::HashMap;

use crate::{DepotKey, Error, Result};

const PAYLOAD_MAGIC: u32 = 0x71F6_17D0;
const METADATA_MAGIC: u32 = 0x1F48_12BE;
const SIGNATURE_MAGIC: u32 = 0x1B81_B817;
const END_MAGIC: u32 = 0x32C4_15AB;

/// One content chunk. `id` is the SHA-1 of the *decompressed* plaintext and is
/// also the CDN object name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub id: [u8; 20],
    /// Adler-32 with seed 0 of the plaintext.
    pub checksum: u32,
    /// Byte offset of this chunk inside its file.
    pub offset: u64,
    /// Encrypted (on-the-wire) length.
    pub compressed_len: u32,
    /// Plaintext length.
    pub uncompressed_len: u32,
}

impl Chunk {
    /// Lowercase hex chunk id, as used in `{host}/depot/{depot}/chunk/{id}`.
    pub fn id_hex(&self) -> String {
        self.id.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn end(&self) -> u64 {
        self.offset + self.uncompressed_len as u64
    }
}

/// One manifest entry. Paths use `/`. Chunks are sorted by offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile {
    pub name: String,
    pub size: u64,
    /// `EDepotFileFlag` bits (`0x40` = directory).
    pub flags: u32,
    /// SHA-1 of the whole file (empty for directories).
    pub sha_content: Vec<u8>,
    pub chunks: Vec<Chunk>,
}

impl ManifestFile {
    pub fn is_dir(&self) -> bool {
        self.flags & 0x40 != 0
    }

    /// The chunks overlapping `[offset, offset + len)`; see [`chunks_for_range`].
    pub fn chunks_for_range(&self, offset: u64, len: u64) -> &[Chunk] {
        chunks_for_range(self, offset, len)
    }
}

/// Chunks of `file` that overlap `[offset, offset + len)`, by binary search.
/// Empty for `len == 0` or a range past the end.
pub fn chunks_for_range(file: &ManifestFile, offset: u64, len: u64) -> &[Chunk] {
    if len == 0 {
        return &[];
    }
    let end = offset.saturating_add(len);
    let c = &file.chunks;
    let first = c.partition_point(|ch| ch.end() <= offset);
    let last = c.partition_point(|ch| ch.offset < end);
    if first >= last { &[] } else { &c[first..last] }
}

/// A parsed depot manifest with case-insensitive path lookup.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub depot_id: u32,
    pub gid: u64,
    pub filenames_encrypted: bool,
    pub files: Vec<ManifestFile>,
    index: HashMap<String, usize>,
}

impl Manifest {
    /// Parse manifest bytes. `key` is required only when filenames are encrypted
    /// (true for CDN manifests; Steam's depotcache copies are usually decrypted).
    pub fn parse(bytes: &[u8], key: Option<&DepotKey>) -> Result<Manifest> {
        let mut files = None;
        let mut meta = None;
        let mut pos = 0usize;
        loop {
            let magic = read_u32(bytes, pos).ok_or_else(|| fmt("truncated section header (no END marker)"))?;
            if magic == END_MAGIC {
                break;
            }
            let len = read_u32(bytes, pos + 4).ok_or_else(|| fmt("truncated section header"))? as usize;
            pos += 8;
            let section = bytes.get(pos..pos + len).ok_or_else(|| fmt("truncated section"))?;
            match magic {
                PAYLOAD_MAGIC => files = Some(parse_payload(section)?),
                METADATA_MAGIC => meta = Some(parse_metadata(section)?),
                SIGNATURE_MAGIC => {}
                other => return Err(fmt(&format!("unknown section magic {other:#010x}"))),
            }
            pos += len;
        }
        let (mut files, (depot_id, gid, filenames_encrypted)) = match (files, meta) {
            (Some(f), Some(m)) => (f, m),
            _ => return Err(fmt("missing payload or metadata section")),
        };
        if filenames_encrypted {
            let key = key.ok_or_else(|| Error::NotFound("depot key (manifest filenames are encrypted)".into()))?;
            for f in &mut files {
                f.name = decrypt_filename(&f.name, key)?;
            }
        }
        for f in &mut files {
            if f.name.contains('\\') {
                f.name = f.name.replace('\\', "/");
            }
        }
        let index = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.to_lowercase(), i))
            .collect();
        Ok(Manifest {
            depot_id,
            gid,
            filenames_encrypted,
            files,
            index,
        })
    }

    /// Case-insensitive lookup by depot-relative path (`/` or `\` separators).
    pub fn file(&self, path: &str) -> Option<&ManifestFile> {
        let key = path.replace('\\', "/").trim_start_matches('/').to_lowercase();
        self.index.get(&key).map(|&i| &self.files[i])
    }

    pub fn chunk_count(&self) -> usize {
        self.files.iter().map(|f| f.chunks.len()).sum()
    }
}

fn fmt(m: &str) -> Error {
    Error::Format(format!("manifest: {m}"))
}

fn read_u32(b: &[u8], pos: usize) -> Option<u32> {
    b.get(pos..pos + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Minimal protobuf reader: yields `(field, wire, value)` where value is the
/// varint / fixed integer or the length-delimited byte slice.
struct Pb<'a> {
    b: &'a [u8],
    pos: usize,
}

enum PbVal<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

impl<'a> Pb<'a> {
    fn new(b: &'a [u8]) -> Self {
        Pb { b, pos: 0 }
    }

    fn varint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *self.b.get(self.pos).ok_or_else(|| fmt("truncated varint"))?;
            self.pos += 1;
            v |= ((byte & 0x7F) as u64).checked_shl(shift).unwrap_or(0);
            if byte & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(fmt("varint too long"))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self
            .b
            .get(self.pos..self.pos.checked_add(n).ok_or_else(|| fmt("length overflow"))?)
            .ok_or_else(|| fmt("truncated field"))?;
        self.pos += n;
        Ok(s)
    }

    fn next(&mut self) -> Result<Option<(u32, PbVal<'a>)>> {
        if self.pos >= self.b.len() {
            return Ok(None);
        }
        let tag = self.varint()?;
        let field = (tag >> 3) as u32;
        let val = match tag & 7 {
            0 => PbVal::Int(self.varint()?),
            1 => {
                let s = self.take(8)?;
                PbVal::Int(u64::from_le_bytes(s.try_into().unwrap_or_default()))
            }
            2 => {
                let n = self.varint()? as usize;
                PbVal::Bytes(self.take(n)?)
            }
            5 => {
                let s = self.take(4)?;
                PbVal::Int(u32::from_le_bytes(s.try_into().unwrap_or_default()) as u64)
            }
            w => return Err(fmt(&format!("unsupported wire type {w}"))),
        };
        Ok(Some((field, val)))
    }
}

fn parse_payload(b: &[u8]) -> Result<Vec<ManifestFile>> {
    let mut files = Vec::new();
    let mut pb = Pb::new(b);
    while let Some((field, val)) = pb.next()? {
        if let (1, PbVal::Bytes(f)) = (field, val) {
            files.push(parse_file(f)?);
        }
    }
    Ok(files)
}

fn parse_file(b: &[u8]) -> Result<ManifestFile> {
    let mut f = ManifestFile {
        name: String::new(),
        size: 0,
        flags: 0,
        sha_content: Vec::new(),
        chunks: Vec::new(),
    };
    let mut pb = Pb::new(b);
    while let Some((field, val)) = pb.next()? {
        match (field, val) {
            (1, PbVal::Bytes(s)) => f.name = String::from_utf8_lossy(s).into_owned(),
            (2, PbVal::Int(v)) => f.size = v,
            (3, PbVal::Int(v)) => f.flags = v as u32,
            (5, PbVal::Bytes(s)) => f.sha_content = s.to_vec(),
            (6, PbVal::Bytes(s)) => f.chunks.push(parse_chunk(s)?),
            _ => {}
        }
    }
    f.chunks.sort_by_key(|c| c.offset);
    Ok(f)
}

fn parse_chunk(b: &[u8]) -> Result<Chunk> {
    let mut c = Chunk {
        id: [0; 20],
        checksum: 0,
        offset: 0,
        compressed_len: 0,
        uncompressed_len: 0,
    };
    let mut pb = Pb::new(b);
    while let Some((field, val)) = pb.next()? {
        match (field, val) {
            (1, PbVal::Bytes(s)) => c.id = s.try_into().map_err(|_| fmt("chunk sha is not 20 bytes"))?,
            (2, PbVal::Int(v)) => c.checksum = v as u32,
            (3, PbVal::Int(v)) => c.offset = v,
            (4, PbVal::Int(v)) => c.uncompressed_len = v as u32,
            (5, PbVal::Int(v)) => c.compressed_len = v as u32,
            _ => {}
        }
    }
    Ok(c)
}

fn parse_metadata(b: &[u8]) -> Result<(u32, u64, bool)> {
    let (mut depot, mut gid, mut enc) = (0u32, 0u64, false);
    let mut pb = Pb::new(b);
    while let Some((field, val)) = pb.next()? {
        match (field, val) {
            (1, PbVal::Int(v)) => depot = v as u32,
            (2, PbVal::Int(v)) => gid = v,
            (4, PbVal::Int(v)) => enc = v != 0,
            _ => {}
        }
    }
    Ok((depot, gid, enc))
}

/// SteamKit2 filename decrypt: base64 -> symmetric decrypt -> UTF-8, trailing NUL dropped.
fn decrypt_filename(b64: &str, key: &DepotKey) -> Result<String> {
    let enc = base64_decode(b64).ok_or_else(|| fmt("encrypted filename is not base64"))?;
    let mut plain = key.symmetric_decrypt(&enc)?;
    while plain.last() == Some(&0) {
        plain.pop();
    }
    String::from_utf8(plain).map_err(|_| Error::Verify("decrypted filename is not UTF-8 (wrong depot key?)".into()))
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let bytes: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let trimmed = bytes
        .strip_suffix(b"==")
        .or_else(|| bytes.strip_suffix(b"="))
        .unwrap_or(&bytes);
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in trimmed {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let b = (v & 0x7F) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    fn field_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
        varint(out, ((field as u64) << 3) | 2);
        varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }

    fn field_int(out: &mut Vec<u8>, field: u32, v: u64) {
        varint(out, (field as u64) << 3);
        varint(out, v);
    }

    pub(crate) fn chunk_pb(c: &Chunk) -> Vec<u8> {
        let mut o = Vec::new();
        field_bytes(&mut o, 1, &c.id);
        varint(&mut o, (2 << 3) | 5);
        o.extend_from_slice(&c.checksum.to_le_bytes());
        field_int(&mut o, 3, c.offset);
        field_int(&mut o, 4, c.uncompressed_len as u64);
        field_int(&mut o, 5, c.compressed_len as u64);
        field_int(&mut o, 99, 7); // unknown field must be skipped
        o
    }

    /// Build a manifest: (name, size, flags, chunks in any order).
    pub(crate) fn build(depot: u32, gid: u64, files: &[(String, u64, u32, Vec<Chunk>)], encrypted: bool) -> Vec<u8> {
        let mut payload = Vec::new();
        for (name, size, flags, chunks) in files {
            let mut f = Vec::new();
            field_bytes(&mut f, 1, name.as_bytes());
            field_int(&mut f, 2, *size);
            field_int(&mut f, 3, *flags as u64);
            field_bytes(&mut f, 5, &[0xAA; 20]);
            for c in chunks {
                field_bytes(&mut f, 6, &chunk_pb(c));
            }
            field_bytes(&mut payload, 1, &f);
        }
        let mut meta = Vec::new();
        field_int(&mut meta, 1, depot as u64);
        field_int(&mut meta, 2, gid);
        field_int(&mut meta, 4, encrypted as u64);
        let mut out = Vec::new();
        for (magic, body) in [
            (PAYLOAD_MAGIC, payload),
            (METADATA_MAGIC, meta),
            (SIGNATURE_MAGIC, vec![1, 2, 3]),
        ] {
            out.extend_from_slice(&magic.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
        }
        out.extend_from_slice(&END_MAGIC.to_le_bytes()); // bare marker, no length
        out
    }

    pub(crate) fn chunk_at(offset: u64, len: u32) -> Chunk {
        Chunk {
            id: [offset as u8; 20],
            checksum: 1,
            offset,
            compressed_len: len + 32,
            uncompressed_len: len,
        }
    }

    fn base64_encode(b: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in b.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }

    #[test]
    fn parses_plain_manifest_with_bare_end_marker() {
        let chunks = vec![chunk_at(2048, 1024), chunk_at(0, 1024), chunk_at(1024, 1024)];
        let files = vec![
            (
                "ShooterGame\\Content\\Maps\\TheIsland.umap".to_string(),
                3072,
                0,
                chunks,
            ),
            ("ShooterGame/Content".to_string(), 0, 0x40, vec![]),
        ];
        let bytes = build(346_111, 6_154_025_194_991_279_746, &files, false);
        let m = Manifest::parse(&bytes, None).unwrap();
        assert_eq!(
            (m.depot_id, m.gid, m.filenames_encrypted),
            (346_111, 6_154_025_194_991_279_746, false)
        );
        assert_eq!(m.chunk_count(), 3);
        let f = m.file("shootergame/content/maps/THEISLAND.umap").unwrap();
        assert_eq!(f.name, "ShooterGame/Content/Maps/TheIsland.umap");
        assert_eq!(f.chunks.iter().map(|c| c.offset).collect::<Vec<_>>(), [0, 1024, 2048]);
        assert_eq!(f.chunks[2].id_hex(), "00".repeat(20)); // 2048 as u8 == 0
        assert_eq!(
            Chunk {
                id: [0xAB; 20],
                ..chunk_at(0, 1)
            }
            .id_hex(),
            "ab".repeat(20)
        );
        assert!(m.file("ShooterGame\\Content").unwrap().is_dir());
        assert!(m.file("missing").is_none());
        // Truncation and a missing END marker are errors, not silent partial parses.
        assert!(Manifest::parse(&bytes[..bytes.len() - 4], None).is_err());
        assert!(Manifest::parse(&bytes[..10], None).is_err());
    }

    #[test]
    fn parses_encrypted_filenames_with_key_only() {
        let key = DepotKey::from_bytes([9; 32]);
        let name = "ShooterGame/Content/Maps/TheIslandSubMaps/TheIsland.umap";
        let mut plain = name.as_bytes().to_vec();
        plain.push(0);
        let enc = base64_encode(&key.symmetric_encrypt(&plain, [3; 16]));
        let bytes = build(346_111, 5, &[(enc, 10, 0, vec![chunk_at(0, 10)])], true);
        assert!(matches!(Manifest::parse(&bytes, None), Err(Error::NotFound(_))));
        assert!(Manifest::parse(&bytes, Some(&DepotKey::from_bytes([8; 32]))).is_err());
        let m = Manifest::parse(&bytes, Some(&key)).unwrap();
        assert!(m.filenames_encrypted);
        assert_eq!(m.files[0].name, name);
        assert!(m.file(&name.to_uppercase()).is_some());
    }

    #[test]
    fn range_to_chunk_boundaries() {
        let f = ManifestFile {
            name: "f".into(),
            size: 3000,
            flags: 0,
            sha_content: vec![],
            chunks: vec![chunk_at(0, 1000), chunk_at(1000, 1000), chunk_at(2000, 1000)],
        };
        let offs = |o: u64, l: u64| chunks_for_range(&f, o, l).iter().map(|c| c.offset).collect::<Vec<_>>();
        assert_eq!(offs(0, 1), [0]);
        assert_eq!(offs(0, 1000), [0]);
        assert_eq!(offs(999, 2), [0, 1000]);
        assert_eq!(offs(1000, 1000), [1000]);
        assert_eq!(offs(1999, 1), [1000]);
        assert_eq!(offs(500, 2000), [0, 1000, 2000]);
        assert_eq!(offs(2999, 100), [2000]);
        assert!(offs(3000, 10).is_empty());
        assert!(offs(10, 0).is_empty());
        assert_eq!(offs(0, u64::MAX), [0, 1000, 2000]);
    }

    #[test]
    fn base64_round_trip() {
        for len in 0..40 {
            let b: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&b)).unwrap(), b);
        }
        assert!(base64_decode("@@@@").is_none());
    }
}
