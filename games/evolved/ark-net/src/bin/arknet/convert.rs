//! Raw JSONL consumed by tools/offline-suite.ts (recordedPackets) and ark-wire-tool redecode.
use ark_contracts::net_record::{self, Datagram, IN, OUT};
use std::fs;
use std::io::{self, BufWriter, Write};
use std::net::SocketAddrV4;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const USAGE: &str = "convert <recording.bin> <out.jsonl> [--peer <ip:port>|last]";

fn endpoint(d: &Datagram) -> SocketAddrV4 {
    SocketAddrV4::new(d.peer_ip.into(), d.peer_port)
}

fn select(bytes: &[u8], requested: Option<SocketAddrV4>) -> Result<Vec<Datagram>> {
    // Parse the entire file before filtering, including the last record of any other peer.
    let mut records = net_record::parse(bytes)?.datagrams;
    if records.windows(2).any(|pair| pair[1].t_ns < pair[0].t_ns) {
        return Err("recording time went backwards".into());
    }
    if let Some(peer) = requested {
        records.retain(|d| endpoint(d) == peer);
    }
    let first = records.first().ok_or("no datagrams for this selection")?;
    let peer = endpoint(first);
    if records.iter().any(|d| endpoint(d) != peer) {
        return Err("multiple peers, select one with --peer <ip:port>".into());
    }
    // netrec records an unspecified address for native IPv6 or an unknown sockaddr.
    if peer.ip().is_unspecified() || peer.port() == 0 {
        return Err("missing recorded IPv4 peer or port".into());
    }
    if records.iter().any(|d| d.data.is_empty()) {
        return Err("empty datagram".into());
    }
    if ![IN, OUT].iter().all(|dir| records.iter().any(|d| d.dir == *dir)) {
        return Err("need datagrams in both directions for the selected peer".into());
    }
    Ok(records)
}

fn export(mut out: impl Write, records: &[Datagram]) -> io::Result<()> {
    for d in records {
        // The server socket recorded the client peer on both recvfrom and sendto.
        // No server IP or wall clock is present. Keep ties in the original order.
        let dir = if d.dir == IN { "C2S" } else { "S2C" };
        let ms = d.t_ns / 1_000_000;
        let peer = endpoint(d);
        write!(out, r#"{{"kind":"datagram","t_ms":{ms},"dir":"{dir}","peer":"{peer}","hex":""#)?;
        for byte in &d.data {
            write!(out, "{byte:02x}")?;
        }
        writeln!(out, r#"","bytes":{}}}"#, d.data.len())?;
    }
    out.flush()
}

pub fn run(args: &[&str]) -> Result<usize> {
    let usage = || format!("usage: openark net {USAGE}");
    let [input, output, rest @ ..] = args else { return Err(usage().into()) };
    if input.starts_with("--") || output.starts_with("--") {
        return Err(usage().into());
    }
    let bytes = fs::read(input)?;
    let peer = match rest {
        [] => None,
        // Whoever the server heard from last: an earlier game that never got in leaves its packets too.
        ["--peer", "last"] => net_record::parse(&bytes)?.datagrams.iter().rfind(|d| d.dir == IN).map(endpoint),
        ["--peer", peer] => Some(peer.parse::<SocketAddrV4>()?),
        _ => return Err(usage().into()),
    };
    let records = select(&bytes, peer)?;
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.write(true).create_new(true).open(output)?;
    if let Err(e) = export(BufWriter::new(file), &records) {
        let _ = fs::remove_file(output);
        return Err(e.into());
    }
    Ok(records.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_record::{header, push_record};

    const IP: [u8; 4] = [192, 0, 2, 4];
    const PORT: u16 = 50123;
    const PEER: &str = "192.0.2.4:50123";

    fn capture() -> Vec<u8> {
        let mut b = header(7777);
        // Above f64's exact integer range. Rounding up by 1 ns would change the millisecond.
        push_record(&mut b, 9_999_999_999_999_999, IN, IP, PORT, &[0, 10, 255]);
        push_record(&mut b, 10_000_000_000_000_000, OUT, IP, PORT, &[128]);
        push_record(&mut b, 10_000_000_000_000_001, IN, IP, PORT, &[1, 0]);
        b
    }

    #[test]
    fn preserves_bytes_direction_elapsed_time_and_capture_order_within_a_millisecond() {
        let mut out = Vec::new();
        export(&mut out, &select(&capture(), None).unwrap()).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), concat!(
            r#"{"kind":"datagram","t_ms":9999999999,"dir":"C2S","peer":"192.0.2.4:50123","hex":"000aff","bytes":3}"#, "\n",
            r#"{"kind":"datagram","t_ms":10000000000,"dir":"S2C","peer":"192.0.2.4:50123","hex":"80","bytes":1}"#, "\n",
            r#"{"kind":"datagram","t_ms":10000000000,"dir":"C2S","peer":"192.0.2.4:50123","hex":"0100","bytes":2}"#, "\n",
        ));
    }

    #[test]
    fn requires_one_bidirectional_peer_and_checks_unselected_records_too() {
        let mut b = capture();
        push_record(&mut b, u64::MAX, IN, IP, PORT + 1, &[9]);
        push_record(&mut b, u64::MAX, OUT, [192, 0, 2, 5], PORT, &[8]);
        assert!(select(&b, None).unwrap_err().to_string().contains("--peer"));
        let chosen = Some(PEER.parse().unwrap());
        assert_eq!(select(&b, chosen).unwrap(), select(&capture(), None).unwrap());
        assert!(select(&b[..b.len() - 1], chosen).is_err());
        for peer in ["192.0.2.4:50124", "192.0.2.5:50123", "192.0.2.6:50123"] {
            assert!(select(&b, Some(peer.parse().unwrap())).is_err());
        }
        push_record(&mut b, u64::MAX, 7, IP, PORT + 1, &[0]);
        assert!(select(&b, chosen).unwrap_err().to_string().contains("direction"));
    }

    #[test]
    fn rejects_truncation_clock_reversal_empty_payloads_and_missing_peers() {
        let b = capture();
        for cut in [0, 9, 10, b.len() - 3, b.len() - 1] {
            assert!(select(&b[..cut], None).is_err());
        }
        let mut reversed = b.clone();
        push_record(&mut reversed, 10_000_000_000_000_000, OUT, IP, PORT, &[1]);
        assert!(select(&reversed, None).is_err());
        let mut empty = b;
        push_record(&mut empty, u64::MAX, IN, IP, PORT, &[]);
        assert!(select(&empty, None).is_err());
        for (ip, port) in [([0; 4], PORT), (IP, 0)] {
            let mut unknown = header(7777);
            for dir in [IN, OUT] {
                push_record(&mut unknown, 0, dir, ip, port, &[1]);
            }
            assert!(select(&unknown, None).is_err());
        }
    }

    #[test]
    fn refuses_bad_arguments_and_never_overwrites_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("arknet-convert-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let input = dir.join("in.bin");
        let output = dir.join("out.jsonl");
        let (src, dst) = (input.to_str().unwrap(), output.to_str().unwrap());
        fs::write(src, capture()).unwrap();
        assert!(run(&[src, "--peer"]).is_err());
        assert!(run(&[src, dst, "--peer"]).is_err());
        assert!(run(&[src, dst, "--peer", "bad"]).is_err());
        assert!(!output.exists());
        assert_eq!(run(&[src, dst, "--peer", PEER]).unwrap(), 3);
        fs::write(dst, b"keep").unwrap();
        assert!(run(&[src, dst]).is_err());
        assert_eq!(fs::read(dst).unwrap(), b"keep");
        fs::remove_file(input).unwrap();
        fs::remove_file(output).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
