//! Sends one admin command to the server's own RCON listener on this machine, the
//! way a server admin's tool does: Source RCON over TCP (authenticate with
//! ServerAdminPassword, then execute). The server runs the command on its game thread
//! with an admin cheat manager, so a benchmark script gets every admin command.
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const AUTH: i32 = 3;
const EXEC: i32 = 2;

fn send(s: &mut TcpStream, id: i32, kind: i32, body: &str) -> std::io::Result<()> {
    let mut p = Vec::with_capacity(body.len() + 14);
    p.extend_from_slice(&((body.len() + 10) as i32).to_le_bytes());
    p.extend_from_slice(&id.to_le_bytes());
    p.extend_from_slice(&kind.to_le_bytes());
    p.extend_from_slice(body.as_bytes());
    p.extend_from_slice(&[0, 0]);
    s.write_all(&p)
}

/// One packet: (id, body).
fn recv(s: &mut TcpStream) -> std::io::Result<(i32, String)> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = i32::from_le_bytes(len).clamp(10, 1 << 20) as usize;
    let mut p = vec![0u8; len];
    s.read_exact(&mut p)?;
    let id = i32::from_le_bytes(p[0..4].try_into().unwrap());
    Ok((id, String::from_utf8_lossy(&p[8..len - 2]).into_owned()))
}

pub fn command(port: u16, password: &str, cmd: &str) -> Result<String, String> {
    let e = |e: std::io::Error| e.to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(e)?;
    s.set_read_timeout(Some(Duration::from_secs(120))).map_err(e)?;
    send(&mut s, 1, AUTH, password).map_err(e)?;
    // Some servers send an empty response before the auth answer; the answer carries
    // our id, or -1 when the password is wrong.
    loop {
        let (id, _) = recv(&mut s).map_err(e)?;
        if id == -1 {
            return Err("RCON password refused".into());
        }
        if id == 1 {
            break;
        }
    }
    send(&mut s, 2, EXEC, cmd).map_err(e)?;
    let (_, body) = recv(&mut s).map_err(e)?;
    Ok(body.trim().to_string())
}

/// `RCONPort` and `ServerAdminPassword` from the server's map URL on the command line.
pub fn from_command_line(cmdline: &str) -> Option<(u16, String)> {
    let url = cmdline.split_whitespace().find(|a| a.contains('?'))?;
    let get = |key: &str| {
        url.split('?').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            k.eq_ignore_ascii_case(key).then(|| v.trim_matches('"').to_string())
        })
    };
    Some((get("RCONPort")?.parse().ok()?, get("ServerAdminPassword")?))
}
