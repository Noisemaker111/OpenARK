//! The net recording: every UDP datagram a testmap server reads or writes on its game port, as the
//! socket calls saw it (arkfix `netrec`, which `openark net record` asks for), and what the native
//! server's net layer (`games/evolved/ark-net`, module 3) decodes and writes back byte for byte.
//!
//! File: [`MAGIC`], the game port (u16 LE), then one record per datagram, all little-endian:
//! nanoseconds since the recording started (u64), direction (u8: [`IN`] read by the server,
//! [`OUT`] sent by it), the peer's IPv4 address (4 bytes, network order) and port (u16), the
//! datagram's length (u16), then its bytes.

/// Request in the testmap's state dir (body: the game port); taken at the next game-mode tick.
pub const NET_RECORD_REQ: &str = "net-record.req";
/// Stop request; the recorder flushes, gives the socket calls back and logs its totals.
pub const NET_RECORD_STOP: &str = "net-record.stop";
/// The recording, appended to while it runs.
pub const NET_RECORD_BIN: &str = "net-record.bin";
/// The line arkfix logs when a recording ends (then the totals).
pub const NET_RECORD_DONE: &str = "arkfix: net record: stopped";

pub const MAGIC: &[u8; 8] = b"ARKNET01";
pub const IN: u8 = 0;
pub const OUT: u8 = 1;
/// Bytes before a record's data.
pub const RECORD_HEAD: usize = 8 + 1 + 4 + 2 + 2;

/// One datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Datagram {
    pub t_ns: u64,
    /// [`IN`] or [`OUT`].
    pub dir: u8,
    pub peer_ip: [u8; 4],
    pub peer_port: u16,
    pub data: Vec<u8>,
}

/// The file header for a game port.
pub fn header(port: u16) -> Vec<u8> {
    let mut h = MAGIC.to_vec();
    h.extend_from_slice(&port.to_le_bytes());
    h
}

/// Appends one record. Datagrams over 65,535 bytes do not exist on UDP.
pub fn push_record(out: &mut Vec<u8>, t_ns: u64, dir: u8, peer_ip: [u8; 4], peer_port: u16, data: &[u8]) {
    out.extend_from_slice(&t_ns.to_le_bytes());
    out.push(dir);
    out.extend_from_slice(&peer_ip);
    out.extend_from_slice(&peer_port.to_le_bytes());
    out.extend_from_slice(&(data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
}

/// A whole recording: the game port and every datagram, in the order the server handled them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recording {
    pub port: u16,
    pub datagrams: Vec<Datagram>,
}

/// Reads a recording. A record cut short at the end (the server stopped mid-write) is an error.
pub fn parse(b: &[u8]) -> Result<Recording, String> {
    if b.len() < 10 || &b[..8] != MAGIC {
        return Err("not a net recording (no ARKNET01 header)".into());
    }
    let port = u16::from_le_bytes([b[8], b[9]]);
    let mut at = 10;
    let mut datagrams = Vec::new();
    while at < b.len() {
        let head = b.get(at..at + RECORD_HEAD).ok_or_else(|| format!("record {} at byte {at}: header cut short", datagrams.len()))?;
        let t_ns = u64::from_le_bytes(head[..8].try_into().unwrap_or_default());
        let dir = head[8];
        if dir != IN && dir != OUT {
            return Err(format!("record {} at byte {at}: direction {dir}", datagrams.len()));
        }
        let peer_ip = [head[9], head[10], head[11], head[12]];
        let peer_port = u16::from_le_bytes([head[13], head[14]]);
        let len = usize::from(u16::from_le_bytes([head[15], head[16]]));
        at += RECORD_HEAD;
        let data = b.get(at..at + len).ok_or_else(|| format!("record {} at byte {at}: {len} bytes cut short", datagrams.len()))?.to_vec();
        at += len;
        datagrams.push(Datagram { t_ns, dir, peer_ip, peer_port, data });
    }
    Ok(Recording { port, datagrams })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_read_back_and_a_cut_record_is_refused() {
        let mut b = header(7777);
        push_record(&mut b, 5, IN, [10, 0, 0, 2], 50000, &[1, 2, 3]);
        push_record(&mut b, 9, OUT, [10, 0, 0, 2], 50000, &[]);
        let r = parse(&b).unwrap();
        assert_eq!(r.port, 7777);
        assert_eq!(
            r.datagrams,
            vec![
                Datagram { t_ns: 5, dir: IN, peer_ip: [10, 0, 0, 2], peer_port: 50000, data: vec![1, 2, 3] },
                Datagram { t_ns: 9, dir: OUT, peer_ip: [10, 0, 0, 2], peer_port: 50000, data: vec![] },
            ]
        );
        assert!(parse(&b[..b.len() - 1]).unwrap_err().contains("cut short"));
        push_record(&mut b, 1, 7, [0; 4], 0, &[]);
        assert!(parse(&b).unwrap_err().contains("direction 7"));
        assert!(parse(b"ARKSAVE1\0\0").is_err());
    }
}
