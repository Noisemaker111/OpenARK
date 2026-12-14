//! Live multiplexed persistent-TCP Zstd asset server with server-driven predictive spatial prefetch.

use std::collections::HashSet;
use std::io::{self, BufReader, BufWriter, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::chunker::{CasStore, DEFAULT_ZSTD_LEVEL};
use crate::protocol::{
    read_request, write_chunks_response, write_u32, Request, WireChunk, RESP_OK,
};

/// Optional network condition simulator for honest WAN benchmarking (LAN vs CDN Edge vs EU VPS).
#[derive(Clone, Copy, Debug, Default)]
pub struct NetProfile {
    pub rtt_ms: u64,
    pub bw_mbps: Option<f64>,
}

impl NetProfile {
    pub const LAN: Self = Self { rtt_ms: 0, bw_mbps: None };
    /// Cloudflare R2 / US-East Edge (~15 ms RTT from Detroit, 500 Mbps broadband).
    pub const US_EDGE: Self = Self { rtt_ms: 15, bw_mbps: Some(500.0) };
    /// Cloud-box EU VPS (measured 97-161 ms, avg 110 ms RTT from Detroit, 300 Mbps link).
    pub const EU_VPS: Self = Self { rtt_ms: 110, bw_mbps: Some(300.0) };

    fn simulate_delay(&self, wire_bytes: usize) {
        let mut delay_us: u64 = self.rtt_ms * 1000;
        if let Some(mbps) = self.bw_mbps {
            if mbps > 0.0 && wire_bytes > 0 {
                let bits = (wire_bytes as f64) * 8.0;
                let tx_us = (bits / (mbps * 1_000_000.0)) * 1_000_000.0;
                delay_us += tx_us as u64;
            }
        }
        if delay_us > 0 {
            thread::sleep(Duration::from_micros(delay_us));
        }
    }
}

#[derive(Default)]
pub struct ServerStats {
    pub rpcs_handled: AtomicU64,
    pub chunks_sent: AtomicU64,
    pub wire_bytes_sent: AtomicU64,
    pub spatial_hints_handled: AtomicU64,
}

pub struct AssetServerHandle {
    pub addr: SocketAddr,
    pub stats: Arc<ServerStats>,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl AssetServerHandle {
    pub fn start(cas: Arc<CasStore>, net: NetProfile) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        // Pre-compress catalog JSON once at startup (zero work per client connect).
        let catalog_json = serde_json::to_vec(&cas.catalog)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let catalog_zstd = Arc::new(crate::chunker::zstd_compress_bytes(
            &catalog_json,
            DEFAULT_ZSTD_LEVEL,
        )?);
        let catalog_raw_len = catalog_json.len() as u32;

        let shutdown = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(ServerStats::default());
        let sh = Arc::clone(&shutdown);
        let st = Arc::clone(&stats);

        let join = thread::spawn(move || {
            let mut workers: Vec<JoinHandle<()>> = Vec::new();
            while !sh.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        let cas_c = Arc::clone(&cas);
                        let cat_c = Arc::clone(&catalog_zstd);
                        let st_c = Arc::clone(&st);
                        let sh_c = Arc::clone(&sh);
                        workers.push(thread::spawn(move || {
                            let _ = handle_client(stream, &cas_c, &cat_c, catalog_raw_len, &st_c, &sh_c, net);
                        }));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        Ok(Self {
            addr,
            stats,
            shutdown,
            join: Some(join),
        })
    }

    pub fn stop(&mut self) {
        let Some(j) = self.join.take() else { return };
        self.shutdown.store(true, Ordering::Release);
        wake_listener(self.addr);
        let _ = j.join();
    }
}

/// Unblocks a thread parked in `accept()` on `addr` so it sees its shutdown flag.
/// Callers wake only a listener that is still running: on Windows a connect to a
/// closed loopback port waits ~2 s for the refusal (a second `stop()` from `Drop`
/// used to cost every test that stopped its server 2-5 s).
pub(crate) fn wake_listener(addr: SocketAddr) {
    let mut wake = addr;
    if wake.ip().is_unspecified() {
        wake.set_ip(if wake.is_ipv4() { [127, 0, 0, 1].into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
    }
    let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
}

impl Drop for AssetServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_client(
    stream: TcpStream,
    cas: &CasStore,
    catalog_zstd: &[u8],
    catalog_raw_len: u32,
    stats: &ServerStats,
    shutdown: &AtomicBool,
    net: NetProfile,
) -> io::Result<()> {
    let read_stream = stream.try_clone()?;
    let mut reader = BufReader::with_capacity(64 * 1024, read_stream);
    let mut writer = BufWriter::with_capacity(256 * 1024, stream);

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let req = match read_request(&mut reader) {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => return Err(e),
        };
        stats.rpcs_handled.fetch_add(1, Ordering::Relaxed);
        match req {
            Request::GetCatalog => {
                net.simulate_delay(catalog_zstd.len());
                writer.write_all(&[RESP_OK])?;
                write_u32(&mut writer, catalog_raw_len)?;
                write_u32(&mut writer, catalog_zstd.len() as u32)?;
                writer.write_all(catalog_zstd)?;
                writer.flush()?;
                stats
                    .wire_bytes_sent
                    .fetch_add(catalog_zstd.len() as u64, Ordering::Relaxed);
            }
            Request::FetchChunks(hashes) => {
                let mut out = Vec::with_capacity(hashes.len());
                let mut wire_sum = 0usize;
                for h in hashes {
                    if let Some(ch) = cas.get_chunk(&h) {
                        wire_sum += ch.wire_bytes.len();
                        out.push(WireChunk::standard(
                            h,
                            ch.raw_len,
                            ch.is_zstd,
                            ch.wire_bytes.clone(),
                        ));
                    }
                }
                net.simulate_delay(wire_sum);
                write_chunks_response(&mut writer, &out)?;
                stats.chunks_sent.fetch_add(out.len() as u64, Ordering::Relaxed);
                stats
                    .wire_bytes_sent
                    .fetch_add(wire_sum as u64, Ordering::Relaxed);
            }
            Request::SpatialHint {
                x_cm,
                y_cm,
                vx_cm_s,
                vy_cm_s,
                radius_cm,
                max_chunks,
            } => {
                stats.spatial_hints_handled.fetch_add(1, Ordering::Relaxed);
                // Predict player position 3 seconds ahead along velocity vector (just as
                // `liblivemods.so` already streams player pos/vel at 10-120 Hz!).
                let pred_x = x_cm as f64 + (vx_cm_s as f64) * 3.0;
                let pred_y = y_cm as f64 + (vy_cm_s as f64) * 3.0;
                let r2 = (radius_cm as f64) * (radius_cm as f64);

                let mut scored: Vec<(f64, &crate::chunker::FileManifest)> = cas
                    .catalog
                    .files
                    .values()
                    .filter_map(|mf| {
                        let (wx, wy) = mf.world_xy?;
                        let dx = wx as f64 - pred_x;
                        let dy = wy as f64 - pred_y;
                        let d2 = dx * dx + dy * dy;
                        (d2 <= r2).then_some((d2, mf))
                    })
                    .collect();
                scored.sort_by(|a, b| a.0.total_cmp(&b.0));

                let mut seen = HashSet::new();
                let mut out = Vec::new();
                let mut wire_sum = 0usize;
                'outer: for (_, mf) in scored {
                    for c in &mf.chunks {
                        if out.len() >= max_chunks as usize {
                            break 'outer;
                        }
                        if seen.insert(c.hash) {
                            if let Some(ch) = cas.get_chunk(&c.hash) {
                                wire_sum += ch.wire_bytes.len();
                                out.push(WireChunk::standard(
                                    c.hash,
                                    ch.raw_len,
                                    ch.is_zstd,
                                    ch.wire_bytes.clone(),
                                ));
                            }
                        }
                    }
                }
                net.simulate_delay(wire_sum);
                write_chunks_response(&mut writer, &out)?;
                stats.chunks_sent.fetch_add(out.len() as u64, Ordering::Relaxed);
                stats
                    .wire_bytes_sent
                    .fetch_add(wire_sum as u64, Ordering::Relaxed);
            }
        }
    }
    Ok(())
}
