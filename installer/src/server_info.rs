//! Steam A2S_INFO from a server selected from ARK history or the configured cluster.
use crate::launcher::Server;
use std::{
    net::UdpSocket,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[derive(Debug, Clone)]
pub struct Info {
    pub map: String,
    pub players: u8,
    pub max: u8,
    pub ping: u128,
    pub locked: bool,
}

fn take_string<'a>(data: &mut &'a [u8]) -> Option<&'a str> {
    let end = data.iter().position(|&b| b == 0)?;
    let name = std::str::from_utf8(&data[..end]).ok()?;
    *data = &data[end + 1..];
    Some(name)
}
fn parse(packet: &[u8], ping: u128) -> Option<Info> {
    let mut data = packet.strip_prefix(b"\xff\xff\xff\xffI")?.get(1..)?;
    take_string(&mut data)?;
    let map = take_string(&mut data)?;
    take_string(&mut data)?;
    take_string(&mut data)?;
    let fixed = data.get(..8)?;
    Some(Info {
        map: match map {
            "TheIsland" => "The Island",
            "Aberration_P" => "Aberration",
            "Genesis" => "Genesis",
            "Gen2" => "Genesis 2",
            "ScorchedEarth_P" => "Scorched Earth",
            "TheCenter" => "The Center",
            other => other,
        }
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect(),
        players: fixed[2],
        max: fixed[3],
        locked: fixed[7] != 0,
        ping,
    })
}
pub fn query(server: &Server) -> Option<Info> {
    let (host, _) = server.address.rsplit_once(':')?;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(1600))).ok()?;
    sock.connect((host, server.query)).ok()?;
    let mut request = b"\xff\xff\xff\xffTSource Engine Query\0".to_vec();
    let mut buf = [0u8; 4096];
    for round in 0..2 {
        let start = Instant::now();
        sock.send(&request).ok()?;
        let n = sock.recv(&mut buf).ok()?;
        if round == 0 && n == 9 && buf[..5] == *b"\xff\xff\xff\xffA" {
            request.extend_from_slice(&buf[5..9]);
            continue;
        }
        return parse(&buf[..n], start.elapsed().as_millis());
    }
    None
}
pub fn age(when: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if when == 0 || when > now + 60 {
        return "Unknown".into();
    }
    let t = now.saturating_sub(when);
    match t {
        0..=59 => "Just now".into(),
        60..=3599 => format!("{}m ago", t / 60),
        3600..=86399 => format!("{}h ago", t / 3600),
        _ => format!("{}d ago", t / 86400),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extracts_map_counts_and_password() {
        let p = b"\xff\xff\xff\xffI\x11Test\0TheIsland\0dir\0ARK\0\0\0\x03\x32\0dw\x01";
        for end in 0..p.len() {
            assert!(parse(&p[..end], 30).is_none());
        }
        let info = parse(p, 30).unwrap();
        assert_eq!(
            (info.players, info.max, info.map.as_str(), info.locked),
            (3, 50, "The Island", true)
        );
        assert_eq!(age(0), "Unknown");
    }
}
