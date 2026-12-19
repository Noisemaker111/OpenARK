//! `arknet roundtrip <recording>`: every datagram of a recorded session (`openark net record`)
//! decoded through packets, channels, control messages and actor channels, then written back; prints
//! what matched, what did not, and how many bits each layer read. The session's layout dump next to
//! it (`<name>.layout.txt`) reads the content block payloads too.
//! `arknet convert` exports one peer's raw datagrams for offline comparison.
#[path = "arknet/convert.rs"]
mod convert;

use ark_contracts::{net_layout, net_record};
use ark_net::layout::Index;
use ark_net::session;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ok = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["roundtrip", file] => roundtrip(file),
        ["convert", rest @ ..] => match convert::run(rest) {
            Ok(count) => {
                println!("Wrote {count} datagrams with elapsed milliseconds. Keep the recording and JSONL private.");
                true
            }
            Err(e) => {
                eprintln!("net convert: {e}");
                std::process::exit(2);
            }
        },
        _ => {
            eprintln!("usage: arknet roundtrip <recording> | {}", convert::USAGE);
            false
        }
    };
    std::process::exit(if ok { 0 } else { 1 });
}

fn roundtrip(file: &str) -> bool {
    let t0 = std::time::Instant::now();
    let rec = match std::fs::read(file).map_err(|e| e.to_string()).and_then(|b| net_record::parse(&b)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{file}: {e}");
            return false;
        }
    };
    let bytes: [u64; 2] = [net_record::IN, net_record::OUT].map(|dir| rec.datagrams.iter().filter(|d| d.dir == dir).map(|d| d.data.len() as u64).sum());
    let peers = rec.datagrams.iter().map(|d| (d.peer_ip, d.peer_port)).collect::<std::collections::HashSet<_>>().len();
    let span = rec.datagrams.last().map_or(0.0, |d| d.t_ns as f64 / 1e9);
    let layout_file = file.strip_suffix(".bin").map(|s| format!("{s}.layout.txt"));
    let ix = match layout_file.as_deref().map(|f| (f, std::fs::read_to_string(f))) {
        Some((f, Ok(text))) => match net_layout::parse(&text) {
            Ok(d) => {
                println!("{f}: {} NetGUIDs, {} class net caches, {} rep layouts", d.guids.len(), d.classes.len(), d.layouts.len());
                Some(Index::new(d))
            }
            Err(e) => {
                eprintln!("{f}: {e}");
                return false;
            }
        },
        _ => None,
    };
    let r = session::roundtrip(&rec, ix.as_ref());
    let mb = |b: u64| b as f64 / 1e6;
    println!(
        "{file}: port {}, {} peer(s), {:.0} s of session: in {} datagrams ({:.2} MB), out {} ({:.2} MB); decoded and written back in {:.2} s",
        rec.port,
        peers,
        span,
        r.datagrams[0],
        mb(bytes[0]),
        r.datagrams[1],
        mb(bytes[1]),
        t0.elapsed().as_secs_f64()
    );
    if r.sns_peers > 0 {
        println!(
            "  {} peer(s) on SteamNetworkingSockets: {} datagrams are encrypted SNS frames with UE packets inside, not decoded here (record above the transport: FSocketSteamOpenSource::SendTo/RecvFrom)",
            r.sns_peers, r.sns_datagrams
        );
    }
    println!("  written back identical: in {} of {}, out {} of {}", r.identical[0], r.datagrams[0], r.identical[1], r.datagrams[1]);
    println!(
        "  {} connect datagrams, {} packets: {} acks, {} bunches ({} reliable resends, {} differing from their first copy; {} merged from partials, {} partial runs dropped)",
        r.init, r.packets, r.acks, r.bunches, r.resent, r.resent_differ, r.merged, r.partials_dropped
    );
    let msgs: Vec<String> = r.control_messages.iter().map(|(k, n)| format!("{k} {n}")).collect();
    println!("  control messages: {}", msgs.join(", "));
    println!("  actor channel bunches: {}, {} spawns, {} content blocks, {} exported NetGUIDs", r.actor_bunches, r.spawns, r.blocks, r.exports);
    let c = &r.cover;
    let total = c.framing + c.exports + c.control + c.spawn + c.must_be_mapped + c.block_headers + c.payload_decoded + c.payloads + c.raw;
    let pct = |b: u64| 100.0 * b as f64 / total.max(1) as f64;
    println!(
        "  bits ({:.2} MB): packets and bunch headers {:.1}%, exports {:.1}%, control {:.1}%, spawns {:.1}%, must-be-mapped {:.1}%, content block headers {:.1}%, payloads read {:.1}%, payloads delimited only {:.1}%, raw {:.1}%",
        total as f64 / 8e6,
        pct(c.framing),
        pct(c.exports),
        pct(c.control),
        pct(c.spawn),
        pct(c.must_be_mapped),
        pct(c.block_headers),
        pct(c.payload_decoded),
        pct(c.payloads),
        pct(c.raw)
    );
    if ix.is_some() {
        println!(
            "  payloads read to their end: {} of {}; {} property values, {} RPCs, {} custom delta fields kept raw",
            r.payloads_whole[0], r.payloads_whole[1], r.properties, r.rpcs, r.delta_fields
        );
        let mut stops: Vec<_> = r.payload_stops.iter().collect();
        stops.sort_by_key(|a| std::cmp::Reverse(a.1.0));
        for (k, (n, ex)) in stops.iter().take(12) {
            println!("    stopped ({n}): {k}, e.g. {ex}");
        }
    }
    for (k, (n, ex)) in &r.decode_errors {
        println!("  {k}: {n}, e.g. {ex}");
    }
    r.sns_datagrams == 0 && r.identical[0] == r.datagrams[0] && r.identical[1] == r.datagrams[1] && r.decode_errors.is_empty()
}
