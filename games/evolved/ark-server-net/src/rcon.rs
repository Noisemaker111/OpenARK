//! Source RCON TCP server matching ARK: Survival Evolved's wire protocol (`arkrcon/src/lib.rs`).
//!
//! Frame format (little-endian):
//! - `size: i32` = `10 + body.len()` (bytes remaining after `size`)
//! - `id: i32` (client request ID; `-1` in `SERVERDATA_AUTH_RESPONSE` indicates auth failure)
//! - `kind: i32`:
//!   - `SERVERDATA_RESPONSE_VALUE = 0`
//!   - `SERVERDATA_EXECCOMMAND = 2` (client -> server)
//!   - `SERVERDATA_AUTH_RESPONSE = 2` (server -> client)
//!   - `SERVERDATA_AUTH = 3` (client -> server)
//! - `body: UTF-8 bytes` + `\0\0` (two NUL terminators)

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const SERVERDATA_RESPONSE_VALUE: i32 = 0;
pub const SERVERDATA_EXECCOMMAND: i32 = 2;
pub const SERVERDATA_AUTH_RESPONSE: i32 = 2;
pub const SERVERDATA_AUTH: i32 = 3;

/// Maximum body bytes per RCON response packet (Source RCON 4096-byte packet limit minus header).
const MAX_RESPONSE_CHUNK: usize = 3900;
const MAX_INCOMING_SIZE: usize = 64 * 1024;

/// Decoded Source RCON packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RconPacket {
    pub id: i32,
    pub kind: i32,
    pub body: String,
}

impl RconPacket {
    pub fn new(id: i32, kind: i32, body: impl Into<String>) -> Self {
        Self { id, kind, body: body.into() }
    }

    pub fn encode(&self) -> Vec<u8> {
        let body_bytes = self.body.as_bytes();
        let size = (body_bytes.len() + 10) as i32;
        let mut out = Vec::with_capacity(body_bytes.len() + 14);
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(body_bytes);
        out.extend_from_slice(&[0, 0]);
        out
    }

    pub fn write_to<W: Write>(&self, w: &mut W) -> std::io::Result<()> {
        w.write_all(&self.encode())?;
        w.flush()
    }

    pub fn read_from<R: Read>(r: &mut R) -> std::io::Result<Self> {
        let mut len_buf = [0u8; 4];
        r.read_exact(&mut len_buf)?;
        let size = i32::from_le_bytes(len_buf);
        if size < 10 || (size as usize) > MAX_INCOMING_SIZE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid RCON packet size {size}"),
            ));
        }
        let mut payload = vec![0u8; size as usize];
        r.read_exact(&mut payload)?;
        let id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
        let kind = i32::from_le_bytes(payload[4..8].try_into().unwrap());
        let body_end = payload.len() - 2;
        let body = String::from_utf8_lossy(&payload[8..body_end])
            .trim_end_matches('\0')
            .to_string();
        Ok(Self { id, kind, body })
    }
}

/// Callback invoked for each authenticated RCON command.
pub type RconCommandHandler = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Live multi-client Source RCON TCP server.
pub struct RconServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RconServer {
    pub fn bind<F>(bind_addr: &str, password: impl Into<String>, handler: F) -> std::io::Result<Self>
    where
        F: Fn(&str) -> String + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let password = Arc::new(password.into());
        let handler: RconCommandHandler = Arc::new(handler);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let pw = Arc::clone(&password);
                        let h = Arc::clone(&handler);
                        let s = Arc::clone(&stop_bg);
                        thread::spawn(move || serve_client(stream, &pw, &h, &s));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self { addr, stop, handle: Some(handle) })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for RconServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_client(mut stream: TcpStream, password: &str, handler: &RconCommandHandler, stop: &AtomicBool) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut authed = false;
    while !stop.load(Ordering::Relaxed) {
        let pkt = match RconPacket::read_from(&mut stream) {
            Ok(p) => p,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        };

        match pkt.kind {
            SERVERDATA_AUTH => {
                // Stock ARK `ShooterGameServer` replies with a single `SERVERDATA_AUTH_RESPONSE`
                // frame (`size = 10, kind = 2, body = ""`, `id = pkt.id` or `-1` on failure) and
                // does NOT send a leading empty `SERVERDATA_RESPONSE_VALUE`.
                if !password.is_empty() && pkt.body == password {
                    authed = true;
                    if RconPacket::new(pkt.id, SERVERDATA_AUTH_RESPONSE, "").write_to(&mut stream).is_err() {
                        break;
                    }
                } else {
                    let _ = RconPacket::new(-1, SERVERDATA_AUTH_RESPONSE, "").write_to(&mut stream);
                    break;
                }
            }
            SERVERDATA_EXECCOMMAND => {
                if !authed {
                    let _ = RconPacket::new(-1, SERVERDATA_AUTH_RESPONSE, "").write_to(&mut stream);
                    break;
                }
                let reply = handler(pkt.body.trim());
                if write_chunked_response(&mut stream, pkt.id, &reply).is_err() {
                    break;
                }
            }
            _ => {
                let _ = RconPacket::new(pkt.id, SERVERDATA_RESPONSE_VALUE, "").write_to(&mut stream);
            }
        }
    }
}

fn write_chunked_response<W: Write>(w: &mut W, id: i32, body: &str) -> std::io::Result<()> {
    if body.len() <= MAX_RESPONSE_CHUNK {
        return RconPacket::new(id, SERVERDATA_RESPONSE_VALUE, body).write_to(w);
    }
    let bytes = body.as_bytes();
    let mut offset = 0usize;
    while offset < bytes.len() {
        let mut end = (offset + MAX_RESPONSE_CHUNK).min(bytes.len());
        while end > offset && !body.is_char_boundary(end) {
            end -= 1;
        }
        RconPacket::new(id, SERVERDATA_RESPONSE_VALUE, &body[offset..end]).write_to(w)?;
        offset = end;
    }
    Ok(())
}

/// Formats ARK's `ListPlayers` RCON output matching stock `ShooterGameServer` wire format:
/// `"No Players Connected \n "` when empty, or `"0. Name, 76561198000000000\n \n "` when populated.
pub fn format_ark_list_players(players: &[(String, u64)]) -> String {
    if players.is_empty() {
        return "No Players Connected \n ".into();
    }
    let mut out = players
        .iter()
        .enumerate()
        .map(|(i, (name, steam_id))| format!("{i}. {name}, {steam_id}"))
        .collect::<Vec<_>>()
        .join("\n");
    out.push_str("\n \n ");
    out
}

/// Minimal RCON client helper matching `arkrcon::command_at` (used for end-to-end tests).
pub fn rcon_client_command(
    addr: SocketAddr,
    password: &str,
    cmd: &str,
    timeout: Duration,
) -> Result<String, String> {
    let e = |err: std::io::Error| err.to_string();
    let mut s = TcpStream::connect_timeout(&addr, timeout).map_err(e)?;
    s.set_read_timeout(Some(timeout)).map_err(e)?;
    RconPacket::new(1, SERVERDATA_AUTH, password).write_to(&mut s).map_err(e)?;
    loop {
        let p = RconPacket::read_from(&mut s).map_err(e)?;
        if p.id == -1 {
            return Err("RCON password refused".into());
        }
        if p.id == 1 && p.kind == SERVERDATA_AUTH_RESPONSE {
            break;
        }
    }
    RconPacket::new(2, SERVERDATA_EXECCOMMAND, cmd).write_to(&mut s).map_err(e)?;
    let p = RconPacket::read_from(&mut s).map_err(e)?;
    Ok(p.body)
}
