//! In-process staging gate & crash blocklist check for `libarkfix.so` before `dlopen`ing
//! `liblivemods.so` on a production map. Zero external dependencies.
use std::io::Read;
use std::path::{Path, PathBuf};

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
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
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(Self::K[i]).wrapping_add(w[i]);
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

    fn update(&mut self, mut data: &[u8]) {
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

    fn finish_hex(mut self) -> String {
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
        let mut out = String::with_capacity(64);
        for word in self.h {
            for byte in word.to_be_bytes() {
                out.push_str(&format!("{byte:02x}"));
            }
        }
        out
    }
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

fn is_prod_map(map_dir: Option<&Path>) -> bool {
    if std::env::var("ARKFIX_TESTMAP").ok().is_some_and(|v| !v.trim().is_empty()) {
        return false;
    }
    if std::env::var("ARKFIX_PROD").ok().is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        return true;
    }
    map_dir.is_some_and(|d| {
        let s = d.to_string_lossy();
        s.contains("/maps/") && !s.contains("/testmaps/")
    })
}

fn map_name(map_dir: Option<&Path>) -> String {
    if let Ok(m) = std::env::var("ARKFIX_MAP") {
        if !m.trim().is_empty() {
            return m.trim().to_string();
        }
    }
    map_dir
        .and_then(|d| d.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string()
}

fn gate_dir(map_dir: Option<&Path>) -> PathBuf {
    if let Ok(g) = std::env::var("ARKFIX_GATE_DIR") {
        if !g.trim().is_empty() {
            return PathBuf::from(g.trim());
        }
    }
    map_dir
        .and_then(|d| d.parent())
        .and_then(|p| p.parent())
        .map(|p| p.join("gate"))
        .unwrap_or_else(|| PathBuf::from("/srv/ark/gate"))
}

fn kv_get<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    raw.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim())
    })
}

fn write_refusal(map_dir: Option<&Path>, kind: &str, hash: &str, reason: &str) {
    let Some(dir) = map_dir else { return };
    let clean = |s: &str| s.replace('\\', "\\\\").replace('"', "'").replace(['\r', '\n'], " ");
    let body = format!(
        "{{\"kind\":\"{}\",\"hash\":\"{}\",\"reason\":\"{}\"}}\n",
        clean(kind),
        clean(hash),
        clean(reason)
    );
    let tmp = dir.join("gate-refusal.json.tmp");
    if std::fs::write(&tmp, &body).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("gate-refusal.json"));
    }
}

fn has_valid_build_pass(gdir: &Path, kind: &str, map: &str, hash: &str) -> bool {
    let valid_pass = |p: &Path| {
        std::fs::read_to_string(p)
            .ok()
            .is_some_and(|raw| kv_get(&raw, "client_connected") == Some("true") && kv_get(&raw, "save_copied") == Some("true"))
    };
    let own = gdir.join("passes").join(format!("{kind}-{map}-{hash}.pass"));
    if valid_pass(&own) {
        return true;
    }
    // Library builds (livemods, arkfix) are identical bytes across every map: a staging pass
    // on any map's copy with a client covers all of them (matches crates/panel/src/gate.rs).
    let prefix = format!("{kind}-");
    let suffix = format!("-{hash}.pass");
    std::fs::read_dir(gdir.join("passes")).ok().is_some_and(|rd| {
        rd.flatten().any(|e| {
            let p = e.path();
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(&suffix))
                && valid_pass(&p)
        })
    })
}

fn verify_library_load(kind: &str, good_key: &str, lib_name: &str, lib_path: &Path, map_dir: Option<&Path>) -> Result<String, String> {
    let hash = sha256_file(lib_path)?;
    if !is_prod_map(map_dir) {
        return Ok(hash);
    }
    let gdir = gate_dir(map_dir);
    let map = map_name(map_dir);
    let short = &hash[..12];

    let blk = gdir.join("blocked").join(format!("{hash}.block"));
    if let Ok(raw) = std::fs::read_to_string(&blk) {
        let why = kv_get(&raw, "reason").unwrap_or("crashed earlier");
        let msg = format!("{lib_name} ({short}) is BLOCKED: {why}");
        write_refusal(map_dir, kind, &hash, &msg);
        return Err(msg);
    }

    let has_pass = has_valid_build_pass(&gdir, kind, &map, &hash);
    let is_good = std::fs::read_to_string(gdir.join("good").join(&map).join("manifest.kv"))
        .ok()
        .is_some_and(|raw| kv_get(&raw, good_key) == Some(hash.as_str()));

    if !has_pass && !is_good {
        let msg = format!(
            "{lib_name} ({short}) has no staging pass on {map} save with client connected; run: ark stage {kind} {} --map {map}",
            lib_path.display()
        );
        write_refusal(map_dir, kind, &hash, &msg);
        return Err(msg);
    }
    Ok(hash)
}

/// True when a `libarkfix.so` image exports both hot-swap entry points. A pre-hotswap build
/// lacks them, and `dlopen`ing one would run its `.init_array` (re-hooking every function and
/// logging a `skipped` warning per hook) before `dlsym` could refuse it, so the host checks
/// the file bytes first. Same test as `crates/panel/src/gate.rs::bytes_have_hotswap_symbols`.
pub fn bytes_have_hotswap_symbols(bytes: &[u8]) -> bool {
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    has(b"\0arkfix_activate_v1\0") && has(b"\0arkfix_deactivate_v1\0")
}

/// Checks whether `lib_path` (`liblivemods.so`) is allowed to be `dlopen()`ed into this server process.
pub fn verify_livemods_load(lib_path: &Path, map_dir: Option<&Path>) -> Result<String, String> {
    verify_library_load("livemods", "livemods_hash", "liblivemods.so", lib_path, map_dir)
}

/// Checks whether `lib_path` (`libarkfix.so`) is allowed to be hot-swapped into this server process.
pub fn verify_arkfix_load(lib_path: &Path, map_dir: Option<&Path>) -> Result<String, String> {
    verify_library_load("arkfix", "arkfix_hash", "libarkfix.so", lib_path, map_dir)
}
