//! Public SteamPipe CDN: host discovery, chunk GET with failover, range reads,
//! and whole-file download for the installer core. Chunk GETs are unauthenticated
//! (`{host}/depot/{depot}/chunk/{sha1hex}`, ~90 ms per 1 MiB chunk live).

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::{Chunk, DepotKey, Error, ManifestFile, Result, decrypt_chunk, io_err};

/// Public server directory (no auth). The player's Steam cell id (from Steam's config) gets the
/// same nearby caches the Steam client uses; `0` falls back to Valve's geo-IP pick.
const DIRECTORY_URL: &str = "https://api.steampowered.com/IContentServerDirectoryService/GetServersForSteamPipe/v1/?cell_id=";
/// Only the best few hosts are used, so keep-alive connections stay warm instead of a fresh
/// TLS handshake per chunk across ~25 hosts (measured in-game: ~150 KB/s with per-chunk rotation).
/// 8 hosts lets 32-48 parallel chunk workers hold 4-6 warm connections per edge cache.
const PREFERRED_HOSTS: usize = 8;

/// Used when the directory is unreachable or returns nothing usable.
pub const FALLBACK_HOSTS: [&str; 2] = [
    "https://fastly.cdn.steampipe.steamcontent.com",
    "https://google2.cdn.steampipe.steamcontent.com",
];

/// Hosts tried per chunk before giving up (any error, including a bad body from one host).
const MAX_ATTEMPTS: usize = 4;
/// Largest encrypted chunk body we accept (Steam chunks are <= 1 MiB plaintext).
const MAX_CHUNK_BYTES: u64 = 4 << 20;
/// Largest SteamPipe manifest response we accept (zipped manifests are a few hundred KiB to a few MiB).
const MAX_MANIFEST_BYTES: u64 = 64 << 20;

/// Per-host live latency & concurrency state for adaptive fastest-host selection.
struct HostState {
    /// EWMA latency in microseconds (`0` = not yet probed).
    ewma_us: AtomicU64,
    inflight: AtomicUsize,
    ok: AtomicU64,
    err: AtomicU64,
}

impl HostState {
    fn new() -> Self {
        Self {
            ewma_us: AtomicU64::new(0),
            inflight: AtomicUsize::new(0),
            ok: AtomicU64::new(0),
            err: AtomicU64::new(0),
        }
    }

    fn record_ok(&self, us: u64) {
        self.ok.fetch_add(1, Ordering::Relaxed);
        let us = us.max(1_000);
        let prev = self.ewma_us.load(Ordering::Relaxed);
        let next = if prev == 0 { us } else { (prev * 3 + us) / 4 };
        self.ewma_us.store(next, Ordering::Relaxed);
    }

    fn record_err(&self) {
        self.err.fetch_add(1, Ordering::Relaxed);
        let prev = self.ewma_us.load(Ordering::Relaxed);
        let next = prev.max(500_000).saturating_mul(2).min(30_000_000);
        self.ewma_us.store(next, Ordering::Relaxed);
    }
}

/// Snapshot of one CDN host's live traffic and EWMA latency.
#[derive(Clone, Debug)]
pub struct HostStat {
    pub host: String,
    pub ewma_ms: f64,
    pub ok: u64,
    pub err: u64,
}

/// A SteamPipe CDN client with adaptive fastest-host scheduling and failover. Cheap to share across threads.
pub struct Cdn {
    hosts: Vec<String>,
    states: Vec<HostState>,
    agent: ureq::Agent,
    next: AtomicUsize,
}

#[derive(Deserialize)]
struct Directory {
    response: Option<DirectoryResponse>,
}

#[derive(Deserialize)]
struct DirectoryResponse {
    #[serde(default)]
    servers: Vec<Server>,
}

#[derive(Deserialize)]
struct Server {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    https_support: String,
    #[serde(default)]
    usetokenauth: u32,
    #[serde(default)]
    priority_class: i64,
    #[serde(default)]
    weighted_load: f64,
}

/// Usable base URLs from a directory reply: CDN/SteamCache entries without token auth.
fn hosts_from_directory(json: &str) -> Vec<String> {
    let Ok(dir) = serde_json::from_str::<Directory>(json) else {
        return Vec::new();
    };
    let mut servers: Vec<Server> = dir
        .response
        .map(|r| r.servers)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| (s.kind == "CDN" || s.kind == "SteamCache") && s.usetokenauth != 1 && !s.host.is_empty())
        .collect();
    // Steam's own order of preference: highest priority class (local caches), then least loaded.
    servers.sort_by(|a, b| {
        b.priority_class
            .cmp(&a.priority_class)
            .then(a.weighted_load.partial_cmp(&b.weighted_load).unwrap_or(std::cmp::Ordering::Equal))
    });
    servers
        .into_iter()
        .map(|s| {
            let scheme = if matches!(s.https_support.as_str(), "mandatory" | "optional") {
                "https"
            } else {
                "http"
            };
            format!("{scheme}://{}", s.host)
        })
        .collect()
}

impl Cdn {
    /// Query the public server directory; fall back to [`FALLBACK_HOSTS`] if it fails.
    pub fn discover() -> Result<Cdn> {
        let cell = crate::SteamRoot::discover().ok().and_then(|s| s.cell_id()).unwrap_or(0);
        Self::discover_cell(cell)
    }

    /// Like [`Cdn::discover`] for an explicit Steam cell id.
    pub fn discover_cell(cell: u32) -> Result<Cdn> {
        let agent = agent();
        let hosts = agent
            .get(&format!("{DIRECTORY_URL}{cell}"))
            .call()
            .ok()
            .and_then(|mut r| r.body_mut().with_config().limit(1 << 20).read_to_string().ok())
            .map(|s| hosts_from_directory(&s))
            .unwrap_or_default();
        let hosts = if hosts.is_empty() {
            FALLBACK_HOSTS.iter().map(|s| s.to_string()).collect()
        } else {
            hosts
        };
        let states = (0..hosts.len()).map(|_| HostState::new()).collect();
        Ok(Cdn {
            hosts,
            states,
            agent,
            next: AtomicUsize::new(0),
        })
    }

    /// Use explicit base URLs (e.g. `https://cache1.example.com`).
    pub fn with_hosts(hosts: Vec<String>) -> Result<Cdn> {
        if hosts.is_empty() {
            return Err(Error::Network("no CDN hosts given".into()));
        }
        let states = (0..hosts.len()).map(|_| HostState::new()).collect();
        Ok(Cdn {
            hosts,
            states,
            agent: agent(),
            next: AtomicUsize::new(0),
        })
    }

    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    /// Per-host traffic and EWMA latency snapshot for diagnostics/benchmarks.
    pub fn host_stats(&self) -> Vec<HostStat> {
        self.hosts
            .iter()
            .zip(&self.states)
            .filter(|(_, s)| s.ok.load(Ordering::Relaxed) > 0 || s.err.load(Ordering::Relaxed) > 0)
            .map(|(h, s)| HostStat {
                host: h.clone(),
                ewma_ms: s.ewma_us.load(Ordering::Relaxed) as f64 / 1000.0,
                ok: s.ok.load(Ordering::Relaxed),
                err: s.err.load(Ordering::Relaxed),
            })
            .collect()
    }

    fn get(&self, host: &str, depot: u32, chunk: &Chunk) -> std::result::Result<Vec<u8>, String> {
        let url = format!("{host}/depot/{depot}/chunk/{}", chunk.id_hex());
        let mut resp = self.agent.get(&url).call().map_err(|e| format!("{host}: {e}"))?;
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_CHUNK_BYTES)
            .read_to_vec()
            .map_err(|e| format!("{host}: {e}"))?;
        if body.len() != chunk.compressed_len as usize {
            return Err(format!(
                "{host}: {} B, manifest says {}",
                body.len(),
                chunk.compressed_len
            ));
        }
        Ok(body)
    }

    /// Picks the preferred host with the lowest expected completion time (`ewma_us * (1 + inflight)`),
    /// so slow or rate-limited CDN nodes are automatically routed around while fast nodes share
    /// load proportional to their live speed and keep warm TLS connections in `ureq`'s pool.
    fn pick_host(&self) -> usize {
        let preferred = self.hosts.len().min(PREFERRED_HOSTS).max(1);
        if preferred == 1 {
            return 0;
        }
        let rr = self.next.fetch_add(1, Ordering::Relaxed) % preferred;
        let mut best_idx = rr;
        let mut best_score = u64::MAX;
        for off in 0..preferred {
            let idx = (rr + off) % preferred;
            let st = &self.states[idx];
            let ewma = st.ewma_us.load(Ordering::Relaxed);
            // Unprobed hosts get a low nominal cost (20 ms) so each preferred cache is probed once early.
            let base = if ewma == 0 { 20_000 } else { ewma };
            let inflight = st.inflight.load(Ordering::Relaxed) as u64;
            let score = base.saturating_mul(inflight + 1);
            if score < best_score {
                best_score = score;
                best_idx = idx;
            }
        }
        best_idx
    }

    /// Run `f` against up to [`MAX_ATTEMPTS`] hosts, starting with the fastest least-loaded
    /// preferred host and failing over on any error.
    fn with_failover_label<T>(
        &self,
        label: &str,
        mut f: impl FnMut(&str) -> std::result::Result<T, String>,
    ) -> Result<T> {
        let start = self.pick_host();
        let mut errors = Vec::new();
        for i in 0..self.hosts.len().min(MAX_ATTEMPTS) {
            let host = (start + i) % self.hosts.len();
            let st = &self.states[host];
            st.inflight.fetch_add(1, Ordering::Relaxed);
            let t0 = Instant::now();
            let res = f(&self.hosts[host]);
            let us = t0.elapsed().as_micros() as u64;
            st.inflight.fetch_sub(1, Ordering::Relaxed);
            match res {
                Ok(v) => {
                    st.record_ok(us);
                    return Ok(v);
                }
                Err(e) => {
                    st.record_err();
                    errors.push(e);
                }
            }
        }
        Err(Error::Network(format!("{label}: {}", errors.join("; "))))
    }

    fn with_failover<T>(&self, chunk: &Chunk, f: impl FnMut(&str) -> std::result::Result<T, String>) -> Result<T> {
        self.with_failover_label(&format!("chunk {}", chunk.id_hex()), f)
    }

    /// Fetch one SteamPipe v5 manifest (`{host}/depot/{depot}/manifest/{gid}/5/{request_code}`),
    /// unzipping the single-entry PK archive if wrapped, and returning raw manifest bytes ready
    /// for [`crate::Manifest::parse`].
    pub fn fetch_manifest(&self, depot: u32, gid: u64, request_code: u64) -> Result<Vec<u8>> {
        let label = format!("manifest {depot}_{gid}");
        self.with_failover_label(&label, |host| {
            let url = format!("{host}/depot/{depot}/manifest/{gid}/5/{request_code}");
            let mut resp = self.agent.get(&url).call().map_err(|e| format!("{host}: {e}"))?;
            let body = resp
                .body_mut()
                .with_config()
                .limit(MAX_MANIFEST_BYTES)
                .read_to_vec()
                .map_err(|e| format!("{host}: {e}"))?;
            if body.starts_with(b"PK\x03\x04") {
                unzip_manifest_body(&body).map_err(|e| format!("{host}: {e}"))
            } else {
                Ok(body)
            }
        })
    }

    /// Fetch one chunk's encrypted bytes (length-checked), failing over across hosts.
    pub fn fetch_chunk(&self, depot: u32, chunk: &Chunk) -> Result<Vec<u8>> {
        self.with_failover(chunk, |host| self.get(host, depot, chunk))
    }

    /// Fetch, decrypt and verify one chunk; a host that serves bad bytes is skipped.
    pub fn fetch_plain_chunk(&self, depot: u32, key: &DepotKey, chunk: &Chunk) -> Result<Vec<u8>> {
        let mut verify_fails = 0;
        let r = self.with_failover(chunk, |host| {
            let enc = self.get(host, depot, chunk)?;
            decrypt_chunk(&enc, key, chunk).map_err(|e| {
                verify_fails += 1;
                format!("{host}: {e}")
            })
        });
        // Bytes arrived but never verified: most likely the key (not the network) is wrong.
        match r {
            Err(Error::Network(m)) if verify_fails > 0 => Err(Error::Verify(m)),
            r => r,
        }
    }

    /// Plaintext bytes `[offset, offset + len)` of `file`, clamped to its size.
    pub fn read_range(
        &self,
        depot: u32,
        key: &DepotKey,
        file: &ManifestFile,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>> {
        let end = offset.saturating_add(len).min(file.size);
        if offset >= end {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity((end - offset) as usize);
        for chunk in file.chunks_for_range(offset, end - offset) {
            let plain = self.fetch_plain_chunk(depot, key, chunk)?;
            let lo = offset.max(chunk.offset) - chunk.offset;
            let hi = end.min(chunk.end()) - chunk.offset;
            out.extend_from_slice(&plain[lo as usize..hi as usize]);
        }
        if out.len() as u64 != end - offset {
            return Err(Error::Format(format!(
                "{}: chunks do not cover [{offset}, {end})",
                file.name
            )));
        }
        Ok(out)
    }

    /// Download `file` to `dest` with `threads` parallel chunk fetches. Every chunk is
    /// verified; bytes land in `dest.part`, which is renamed to `dest` only on success.
    /// Returns the plaintext bytes written.
    pub fn download_file(
        &self,
        depot: u32,
        key: &DepotKey,
        file: &ManifestFile,
        dest: &Path,
        threads: usize,
    ) -> Result<u64> {
        check_coverage(file)?;
        let part = dest.with_extension(match dest.extension() {
            Some(e) => format!("{}.part", e.to_string_lossy()),
            None => "part".into(),
        });
        if let Some(dir) = dest.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
        }
        let out = File::create(&part).map_err(|e| io_err(&part, e))?;
        out.set_len(file.size).map_err(|e| io_err(&part, e))?;
        let next = AtomicUsize::new(0);
        let first_err: std::sync::Mutex<Option<Error>> = std::sync::Mutex::new(None);
        let failed = || first_err.lock().map(|g| g.is_some()).unwrap_or(true);
        std::thread::scope(|s| {
            for _ in 0..threads.clamp(1, 64).min(file.chunks.len().max(1)) {
                s.spawn(|| {
                    while !failed() {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(chunk) = file.chunks.get(i) else { break };
                        let r = self
                            .fetch_plain_chunk(depot, key, chunk)
                            .and_then(|plain| write_at(&out, &plain, chunk.offset).map_err(|e| io_err(&part, e)));
                        if let Err(e) = r {
                            if let Ok(mut g) = first_err.lock() {
                                g.get_or_insert(e);
                            }
                            break;
                        }
                    }
                });
            }
        });
        if let Some(e) = first_err.into_inner().unwrap_or(None) {
            drop(out);
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        out.sync_all().map_err(|e| io_err(&part, e))?;
        drop(out);
        std::fs::rename(&part, dest).map_err(|e| io_err(dest, e))?;
        Ok(file.size)
    }
}

/// Chunks must tile `[0, size)` exactly, or a download would leave holes.
fn check_coverage(file: &ManifestFile) -> Result<()> {
    let mut at = 0u64;
    for c in &file.chunks {
        if c.offset != at {
            return Err(Error::Format(format!(
                "{}: chunk gap/overlap at {at} (next chunk at {})",
                file.name, c.offset
            )));
        }
        at = c.end();
    }
    if at != file.size {
        return Err(Error::Format(format!(
            "{}: chunks cover {at} of {} B",
            file.name, file.size
        )));
    }
    Ok(())
}

pub(crate) fn http_agent() -> ureq::Agent {
    agent()
}

/// Extracts the single manifest entry from a SteamPipe CDN ZIP response (`PK\x03\x04`).
/// Handles both local-header lengths and data-descriptor (`comp_len == 0`) archives.
fn unzip_manifest_body(zip: &[u8]) -> std::result::Result<Vec<u8>, String> {
    if zip.len() < 30 || !zip.starts_with(b"PK\x03\x04") {
        return Err("not a PK zip archive".into());
    }
    let u16le = |o: usize| u16::from_le_bytes([zip[o], zip[o + 1]]) as usize;
    let u32le = |o: usize| u32::from_le_bytes([zip[o], zip[o + 1], zip[o + 2], zip[o + 3]]) as usize;
    let method = u16le(8);
    let mut comp_len = u32le(18);
    let uncomp_len = u32le(22);
    let start = 30 + u16le(26) + u16le(28);
    if start > zip.len() {
        return Err("zip entry header out of bounds".into());
    }
    // Data descriptor flag (bit 3): local header sizes are 0; read real comp_len from CD header.
    if comp_len == 0 && (u16le(6) & 0x08) != 0 {
        if let Some(cd) = zip.windows(4).rposition(|w| w == b"PK\x01\x02") {
            if cd + 28 <= zip.len() {
                comp_len = u32le(cd + 20);
            }
        }
    }
    let data = if comp_len > 0 {
        zip.get(start..start + comp_len)
            .ok_or("zip compressed entry out of bounds")?
    } else {
        &zip[start..]
    };
    match method {
        0 => Ok(data.to_vec()),
        8 => {
            let limit = (uncomp_len.max(MAX_MANIFEST_BYTES as usize)).min(128 << 20);
            miniz_oxide::inflate::decompress_to_vec_with_limit(data, limit)
                .map_err(|e| format!("manifest deflate: {e:?}"))
        }
        m => Err(format!("manifest zip method {m} unsupported")),
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(20)))
        .max_idle_connections(128)
        .max_idle_connections_per_host(32)
        .user_agent("steam-content/0.1")
        .build()
        .into()
}

#[cfg(windows)]
fn write_at(f: &File, buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut rest = buf;
    while !rest.is_empty() {
        let n = f.seek_write(rest, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        rest = &rest[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(f: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::tests::chunk_at;

    #[test]
    fn directory_filters_token_auth_and_picks_scheme() {
        let json = r#"{"response":{"servers":[
            {"type":"CDN","host":"a.example","https_support":"mandatory","usetokenauth":0},
            {"type":"CDN","host":"b.example","https_support":"none"},
            {"type":"SteamCache","host":"c.example","https_support":"optional","usetokenauth":1},
            {"type":"OpenCache","host":"d.example"}
        ]}}"#;
        assert_eq!(hosts_from_directory(json), ["https://a.example", "http://b.example"]);
        assert!(hosts_from_directory("not json").is_empty());
        assert!(Cdn::with_hosts(vec![]).is_err());
    }

    #[test]
    fn coverage_rejects_gaps_and_short_files() {
        let mut f = ManifestFile {
            name: "f".into(),
            size: 2000,
            flags: 0,
            sha_content: vec![],
            chunks: vec![chunk_at(0, 1000), chunk_at(1000, 1000)],
        };
        assert!(check_coverage(&f).is_ok());
        f.size = 2001;
        assert!(check_coverage(&f).is_err());
        f.size = 2000;
        f.chunks[1].offset = 1001;
        assert!(check_coverage(&f).is_err());
    }

    /// Serve `{path -> body}` over plain HTTP on 127.0.0.1; 404 for anything else.
    fn serve(bodies: std::collections::HashMap<String, Vec<u8>>) -> String {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).map(|n| n == 0).unwrap_or(true) || h == "\r\n" {
                        break;
                    }
                }
                let mut s = stream;
                match bodies.get(&path) {
                    Some(b) => {
                        let _ = write!(
                            s,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            b.len()
                        );
                        let _ = s.write_all(b);
                    }
                    None => {
                        let _ = write!(
                            s,
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                }
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn range_read_and_download_with_failover() {
        use crate::chunk::tests::{KEY, make, plain, vsza};
        let raw = plain();
        let parts = [&raw[..100_000], &raw[100_000..250_000], &raw[250_000..]];
        let mut bodies = std::collections::HashMap::new();
        let mut chunks = Vec::new();
        let mut off = 0u64;
        for (i, p) in parts.iter().enumerate() {
            let framed = if i == 1 { vsza(p) } else { p.to_vec() };
            let (enc, c) = make(p, &framed, off);
            bodies.insert(format!("/depot/7/chunk/{}", c.id_hex()), enc);
            off += p.len() as u64;
            chunks.push(c);
        }
        let file = ManifestFile {
            name: "a/b.bin".into(),
            size: raw.len() as u64,
            flags: 0,
            sha_content: vec![],
            chunks,
        };
        // First host 404s everything; failover must reach the live one.
        let cdn = Cdn::with_hosts(vec![serve(Default::default()), serve(bodies)]).unwrap();
        let key = DepotKey::from_bytes(KEY);

        assert_eq!(
            cdn.read_range(7, &key, &file, 99_990, 20).unwrap(),
            &raw[99_990..100_010]
        );
        assert_eq!(cdn.read_range(7, &key, &file, 0, u64::MAX).unwrap(), raw);
        assert_eq!(cdn.read_range(7, &key, &file, 299_999, 50).unwrap(), &raw[299_999..]);
        assert!(cdn.read_range(7, &key, &file, 300_000, 5).unwrap().is_empty());

        let dest = std::env::temp_dir()
            .join(format!("steam-content-dl-{}", std::process::id()))
            .join("b.bin");
        assert_eq!(cdn.download_file(7, &key, &file, &dest, 3).unwrap(), raw.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), raw);

        let wrong = DepotKey::from_bytes([2; 32]);
        assert!(matches!(cdn.read_range(7, &wrong, &file, 0, 10), Err(Error::Verify(_))));
        let dest2 = dest.with_file_name("c.bin");
        assert!(cdn.download_file(7, &wrong, &file, &dest2, 2).is_err());
        assert!(!dest2.exists() && !dest2.with_extension("bin.part").exists());
        assert!(matches!(cdn.fetch_chunk(8, &file.chunks[0]), Err(Error::Network(_))));
        let _ = std::fs::remove_dir_all(dest.parent().unwrap());
    }

    #[test]
    fn write_at_lands_at_offsets() {
        let p = std::env::temp_dir().join(format!("steam-content-writeat-{}", std::process::id()));
        let f = File::create(&p).unwrap();
        f.set_len(6).unwrap();
        write_at(&f, b"def", 3).unwrap();
        write_at(&f, b"abc", 0).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), b"abcdef");
        let _ = std::fs::remove_file(p);
    }
}
