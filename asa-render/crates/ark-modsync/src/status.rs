// status.rs — `ark-modsync status` / `--health`: one JSON health report of a synced client dir (last-known-good, mounted files, rollbacks, quarantine, optional server drift), stat-only so it answers in well under 20 ms.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, Instant};

use ark_hotreload::sha256_file;
use serde::{Deserialize, Serialize};

use crate::http::{join_url, parse_http_url};
use crate::manifest::validate_safe_rel_path;
use crate::state::{load_snapshot, QuarantineEntry, RollbackRecord, SyncState};

const SERVER_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStatus {
    pub url: String,
    pub reachable: bool,
    pub generation: Option<u64>,
    pub manifest_sha256: Option<String>,
    pub signed: Option<bool>,
    /// The server's current manifest is exactly the one mounted here.
    pub in_sync: bool,
    pub error: Option<String>,
    pub rtt_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusReport {
    /// A verified generation is mounted intact (and, with `--server`, it is the server's current one).
    pub ready: bool,
    pub out_dir: String,
    pub game: String,
    pub generation: Option<u64>,
    pub manifest_sha256: Option<String>,
    pub mods: usize,
    pub files: usize,
    pub bytes: u64,
    /// Every file of the last-known-good generation is present in `active/` at its manifest size
    /// (and, with `deep`, its manifest SHA-256).
    pub active_ok: bool,
    pub deep: bool,
    pub problems: Vec<String>,
    pub signed: bool,
    pub signer_public_key: Option<String>,
    pub last_sync_unix_ms: u64,
    pub last_error: Option<String>,
    pub last_rollback: Option<RollbackRecord>,
    pub quarantined: Vec<QuarantineEntry>,
    pub server: Option<ServerStatus>,
    pub elapsed_us: u64,
}

/// Build the health report for a client `--out` dir. Stat-only unless `deep` (which re-hashes every file).
pub fn status(out_dir: &Path, server: Option<&str>, deep: bool) -> StatusReport {
    let t0 = Instant::now();
    let st = SyncState::load(out_dir);
    let mut problems = Vec::new();
    let mut active_ok = false;
    let (mut mods, mut files, mut bytes) = (0usize, 0usize, 0u64);

    match &st.last_good {
        None => problems.push("no verified generation has been synced yet".to_string()),
        Some(lg) => match load_snapshot(out_dir, lg) {
            None => problems.push(format!("manifest snapshot for gen {} is missing", lg.generation)),
            Some(m) => {
                active_ok = true;
                let active = out_dir.join("active");
                for e in &m.mods {
                    mods += 1;
                    for f in &e.files {
                        files += 1;
                        bytes += f.size;
                        let Ok(rel) = validate_safe_rel_path(&f.path) else {
                            active_ok = false;
                            problems.push(format!("{}/{}: unsafe path", e.id, f.path));
                            continue;
                        };
                        let p = active.join(&e.id).join(rel);
                        match p.metadata() {
                            Err(_) => {
                                active_ok = false;
                                problems.push(format!("{}/{} missing", e.id, f.path));
                            }
                            Ok(md) if md.len() != f.size => {
                                active_ok = false;
                                problems.push(format!(
                                    "{}/{} is {} B, expected {}",
                                    e.id,
                                    f.path,
                                    md.len(),
                                    f.size
                                ));
                            }
                            Ok(_) if deep => {
                                if sha256_file(&p).ok().as_deref() != Some(f.sha256.as_str()) {
                                    active_ok = false;
                                    problems.push(format!("{}/{} content changed", e.id, f.path));
                                }
                            }
                            Ok(_) => {}
                        }
                    }
                }
            }
        },
    }

    let server = server.map(|url| {
        let s = probe_server(url, st.last_good.as_ref().map(|g| g.manifest_sha256.as_str()));
        if !s.reachable {
            problems.push(format!("server unreachable: {}", s.error.clone().unwrap_or_default()));
        } else if !s.in_sync {
            problems.push(format!(
                "server is on gen {} but gen {} is mounted",
                s.generation.unwrap_or(0),
                st.last_good.as_ref().map(|g| g.generation).unwrap_or(0)
            ));
        }
        s
    });

    let ready = active_ok && server.as_ref().map(|s| s.in_sync).unwrap_or(true);
    StatusReport {
        ready,
        out_dir: out_dir.display().to_string(),
        game: st.game.clone(),
        generation: st.last_good.as_ref().map(|g| g.generation),
        manifest_sha256: st.last_good.as_ref().map(|g| g.manifest_sha256.clone()),
        mods,
        files,
        bytes,
        active_ok,
        deep,
        problems,
        signed: st.last_good.as_ref().map(|g| g.signed).unwrap_or(false),
        signer_public_key: st.signer_public_key.clone(),
        last_sync_unix_ms: st.last_sync_unix_ms,
        last_error: st.last_error.clone(),
        last_rollback: st.last_rollback.clone(),
        quarantined: st.quarantined.clone(),
        server,
        elapsed_us: t0.elapsed().as_micros() as u64,
    }
}

fn probe_server(url: &str, mounted_sha: Option<&str>) -> ServerStatus {
    let t0 = Instant::now();
    let mut s = ServerStatus {
        url: url.to_string(),
        reachable: false,
        generation: None,
        manifest_sha256: None,
        signed: None,
        in_sync: false,
        error: None,
        rtt_us: 0,
    };
    match get_health(url) {
        Ok(v) => {
            s.reachable = true;
            s.generation = v.get("generation").and_then(|g| g.as_u64());
            s.manifest_sha256 = v
                .get("manifest_sha256")
                .and_then(|g| g.as_str())
                .map(str::to_string);
            s.signed = v.get("signed").and_then(|g| g.as_bool());
            s.in_sync = mounted_sha.is_some() && s.manifest_sha256.as_deref() == mounted_sha;
        }
        Err(e) => s.error = Some(e),
    }
    s.rtt_us = t0.elapsed().as_micros() as u64;
    s
}

/// `GET /v1/health` with a hard connect/read deadline, so a dead server can't hang a health check.
fn get_health(base: &str) -> Result<serde_json::Value, String> {
    let url = join_url(base, "/v1/health");
    let p = parse_http_url(&url).map_err(|e| e.to_string())?;
    let addr = p
        .connect_addr
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or_else(|| format!("{} did not resolve", p.connect_addr))?;
    let mut stream = TcpStream::connect_timeout(&addr, SERVER_TIMEOUT).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(SERVER_TIMEOUT)).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(SERVER_TIMEOUT)).map_err(|e| e.to_string())?;
    write!(
        stream,
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ark-modsync/0.1\r\nConnection: close\r\n\r\n",
        p.path, p.host_header
    )
    .map_err(|e| e.to_string())?;
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line).map_err(|e| e.to_string())?;
    if line.split_whitespace().nth(1) != Some("200") {
        return Err(format!("health returned {:?}", line.trim()));
    }
    loop {
        line.clear();
        if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 || line.trim().is_empty() {
            break;
        }
    }
    let mut body = Vec::new();
    r.read_to_end(&mut body).map_err(|e| e.to_string())?;
    serde_json::from_slice(&body).map_err(|e| format!("bad health JSON: {e}"))
}
