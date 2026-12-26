//! Zero-dependency SHA-256 hasher, file hashing, Workshop mod/spawn-mode content hashes, and ELF hot-swap symbol check.
use std::io::Read;
use std::path::Path;

pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(&mut self, chunk: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = self.h;
        for (&word, &k) in w.iter().zip(Self::K.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(k).wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(hh);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let b = self.buf;
                self.compress(&b);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let b: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&b);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finish_bytes(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let b = self.buf;
            self.compress(&b);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let b = self.buf;
        self.compress(&b);
        let mut out = [0u8; 32];
        for (i, word) in self.h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finish_hex(self) -> String {
        hex_lower(&self.finish_bytes())
    }
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

pub fn short_hash(h: &str) -> &str {
    h.get(..12).unwrap_or(h)
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut s = Sha256::new();
    s.update(data);
    s.finish_hex()
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut s = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        s.update(&buf[..n]);
    }
    Ok(s.finish_hex())
}

/// Deterministic content SHA-256 of an unpacked Workshop mod (`<mods_dir>/<id>.mod` plus every
/// file under `<mods_dir>/<id>/` in sorted relative-path order).
pub fn hash_mod(mods_dir: &Path, mod_id: &str) -> Result<String, String> {
    let dot_mod = mods_dir.join(format!("{mod_id}.mod"));
    let dot_bytes = std::fs::read(&dot_mod).map_err(|e| format!("read {}: {e}", dot_mod.display()))?;
    let mut s = mod_hasher(mod_id, &dot_bytes);

    let root = mods_dir.join(mod_id);
    if !root.is_dir() {
        return Err(format!("mod folder {} missing", root.display()));
    }
    let mut rels = Vec::new();
    collect_mod_files(&root, &root, &mut rels)?;
    rels.sort();
    let mut buf = [0u8; 65536];
    for rel in rels {
        let full = root.join(&rel);
        let mut f = std::fs::File::open(&full).map_err(|e| format!("read {}: {e}", full.display()))?;
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        start_file(&mut s, &rel, len);
        loop {
            let n = f.read(&mut buf).map_err(|e| format!("read {}: {e}", full.display()))?;
            if n == 0 {
                break;
            }
            s.update(&buf[..n]);
        }
    }
    Ok(s.finish_hex())
}

fn mod_hasher(mod_id: &str, dot_mod: &[u8]) -> Sha256 {
    let mut s = Sha256::new();
    s.update(b"ark-mod-v1\0");
    s.update(mod_id.as_bytes());
    s.update(b"\0modfile\0");
    s.update(&(dot_mod.len() as u64).to_le_bytes());
    s.update(dot_mod);
    s
}

fn start_file(s: &mut Sha256, rel: &str, len: u64) {
    s.update(b"file\0");
    s.update(rel.as_bytes());
    s.update(b"\0");
    s.update(&len.to_le_bytes());
}

/// [`hash_mod`] of a mod held in memory: its `.mod` and the files of its folder.
pub fn hash_mod_files(mod_id: &str, dot_mod: &[u8], files: &[(&str, &[u8])]) -> String {
    let mut s = mod_hasher(mod_id, dot_mod);
    let mut files = files.to_vec();
    files.sort();
    for (rel, bytes) in files {
        start_file(&mut s, rel, bytes.len() as u64);
        s.update(bytes);
    }
    s.finish_hex()
}

pub fn hash_mod_u64(mods_dir: &Path, mod_id: u64) -> Result<String, String> {
    hash_mod(mods_dir, &mod_id.to_string())
}

fn collect_mod_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".tmp") || name.ends_with(".uncompressed_size") {
            continue;
        }
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            collect_mod_files(root, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
    Ok(())
}

pub fn normalize_spawns_mode(spec: &str) -> String {
    spec.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Deterministic content SHA-256 of `fast-spawns.mode` content (whitespace-normalized).
pub fn hash_spawns_mode(spec: &str) -> String {
    let norm = normalize_spawns_mode(spec);
    let mut s = Sha256::new();
    s.update(b"ark-spawns-v1\0");
    s.update(norm.as_bytes());
    s.finish_hex()
}

/// True when a `libarkfix.so` image exports both hot-swap entry points. A pre-hotswap build
/// lacks them, and `dlopen`ing one would run its `.init_array` before `dlsym` could refuse it.
pub fn bytes_have_hotswap_symbols(bytes: &[u8]) -> bool {
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    has(b"\0arkfix_activate_v1\0") && has(b"\0arkfix_deactivate_v1\0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 56 bytes exercises the padding-wraps-into-second-block boundary.
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn spawns_mode_hash_ignores_whitespace_differences() {
        assert_eq!(
            hash_spawns_mode("on   player_dist=8000\n"),
            hash_spawns_mode("  on player_dist=8000")
        );
        assert_ne!(hash_spawns_mode("on player_dist=8000"), hash_spawns_mode("off"));
    }

    #[test]
    fn hotswap_symbol_check_requires_both_entry_points() {
        assert!(bytes_have_hotswap_symbols(
            b"\x7fELF\0arkfix_activate_v1\0arkfix_deactivate_v1\0"
        ));
        assert!(!bytes_have_hotswap_symbols(b"\x7fELF\0arkfix_activate_v1\0"));
        assert!(!bytes_have_hotswap_symbols(b"\x7fELF\0arkfix_deactivate_v1\0"));
    }
}
