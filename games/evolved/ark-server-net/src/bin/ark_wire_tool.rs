//! `ark-wire-tool` — Stage 148-B passive UE 4.5 UDP sniffing proxy + semantic wire diff CLI.
//!
//! ```text
//! ark-wire-tool record --listen 0.0.0.0:7777 --upstream 127.0.0.1:27015 --out stock.wire.jsonl
//!                          [--a2s-listen 0.0.0.0:27016 --a2s-upstream 127.0.0.1:27017]
//!                          [--duration-secs 120]
//! ark-wire-tool diff   --stock stock.wire.jsonl --rust rust.wire.jsonl [--json] [--eps 0.01] [--core-only]
//! ark-wire-tool replay --trace stock.wire.jsonl --server 127.0.0.1:27015 --out replay.wire.jsonl
//! ark-wire-tool redecode --in stock.wire.jsonl --out decoded.wire.jsonl
//! ```
//!
//! `record` forwards every datagram byte-for-byte while decoding concurrently; it prints the
//! live decode coverage (`decoded_bunches / total_bunches`) on exit. `diff` exits 1 when the
//! traces diverge semantically. `replay` re-sends the recorded C2S datagram stream headlessly.

use ark_server_net::wire_diff::{WireDiffOptions, diff_files};
use ark_server_net::wire_proxy::{JsonlWireSink, WireProxy, WireProxyConfig};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

fn usage() -> ! {
    eprintln!(
        "usage:\n  \
         ark-wire-tool record --listen <addr> --upstream <addr> --out <file> [--a2s-listen <addr> --a2s-upstream <addr>] [--duration-secs <n>]\n  \
         ark-wire-tool diff --stock <file> --rust <file> [--json] [--eps <f>] [--core-only]\n  \
         ark-wire-tool replay --trace <file> --server <addr> --out <file> [--gameplay]\n  \
         ark-wire-tool redecode --in <trace> --out <decoded> [--packets] [--layout <net-layout.txt>]"
    );
    std::process::exit(2);
}

fn get_arg(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn require_arg(args: &[String], name: &str) -> String {
    get_arg(args, name).unwrap_or_else(|| {
        eprintln!("missing required {name}");
        usage()
    })
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn resolve(addr: &str, what: &str) -> SocketAddr {
    use std::net::ToSocketAddrs;
    addr.to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .unwrap_or_else(|| {
            eprintln!("cannot resolve {what} address {addr:?}");
            std::process::exit(2)
        })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        usage()
    };
    match command {
        "record" => record(&args[1..]),
        "diff" => diff(&args[1..]),
        "replay" => replay(&args[1..]),
        "redecode" => redecode(&args[1..]),
        _ => usage(),
    }
}

fn record(args: &[String]) {
    let listen = resolve(&require_arg(args, "--listen"), "listen");
    let upstream = resolve(&require_arg(args, "--upstream"), "upstream");
    let out = PathBuf::from(require_arg(args, "--out"));
    let a2s_listen = get_arg(args, "--a2s-listen").map(|a| resolve(&a, "a2s-listen"));
    let a2s_upstream = get_arg(args, "--a2s-upstream").map(|a| resolve(&a, "a2s-upstream"));
    if a2s_listen.is_some() != a2s_upstream.is_some() {
        eprintln!("--a2s-listen and --a2s-upstream must be given together");
        std::process::exit(2);
    }
    let duration_secs: Option<u64> = get_arg(args, "--duration-secs").and_then(|v| v.parse().ok());
    let sink = match JsonlWireSink::create(&out) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let proxy = match WireProxy::start(WireProxyConfig {
        listen,
        upstream,
        a2s_listen,
        a2s_upstream,
        sink,
        record_datagrams: true,
    }) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("start wire proxy: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "ark-wire-tool: recording {} -> {} (golden trace: {})",
        proxy.local_addr(),
        upstream,
        out.display()
    );
    match duration_secs {
        Some(secs) => std::thread::sleep(Duration::from_secs(secs)),
        // No duration bound: record until killed; park (not a poll loop) and let signals end us.
        None => loop {
            std::thread::park();
        },
    }
    let stats = proxy.stats();
    proxy.join();
    println!(
        "ark-wire-tool: datagrams={} bunches={} decoded={} undecoded={} decode_pct={:.2} sns_payloads={} raw={}",
        stats.total_datagrams,
        stats.total_bunches,
        stats.decoded_bunches,
        stats.undecoded_bunches,
        stats.decode_pct(),
        stats.sns_payloads,
        stats.raw_datagrams
    );
}

fn diff(args: &[String]) {
    let stock = PathBuf::from(require_arg(args, "--stock"));
    let rust = PathBuf::from(require_arg(args, "--rust"));
    let eps: f64 = get_arg(args, "--eps").and_then(|v| v.parse().ok()).unwrap_or(1e-2);
    let opts = WireDiffOptions {
        float_eps: eps,
        core_only: has_flag(args, "--core-only"),
    };
    match diff_files(&stock, &rust, &opts) {
        Ok(report) => {
            if has_flag(args, "--json") {
                println!("{}", report.to_json());
            } else {
                print!("{}", report.to_text());
            }
            if !report.is_identical() {
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("wire-diff: {e}");
            std::process::exit(2);
        }
    }
}

fn redecode(args: &[String]) {
    let input = PathBuf::from(require_arg(args, "--in"));
    let out = PathBuf::from(require_arg(args, "--out"));
    let trace_text = match std::fs::read_to_string(&input) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("read trace {}: {e}", input.display());
            std::process::exit(1);
        }
    };
    let layout = has_flag(args, "--layout").then(|| {
        std::fs::read_to_string(require_arg(args, "--layout")).unwrap_or_else(|e| {
            eprintln!("read layout: {e}");
            std::process::exit(1);
        })
    });
    let (stats, events) = match ark_server_net::wire_proxy::redecode_with_layout(&trace_text, has_flag(args, "--packets"), layout.as_deref()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("redecode: {e}");
            std::process::exit(1);
        }
    };
    let file_sink = match JsonlWireSink::create(&out) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    use ark_server_net::wire_proxy::WireEventSink as _;
    let mut kinds: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut actors: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut rpcs: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut props: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut errors: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for ev in &events {
        file_sink.record(ev);
        *kinds.entry(ev.kind.as_str()).or_default() += 1;
        if ev.kind == "spawn"
            && let Some(a) = &ev.actor
        {
            *actors.entry(a.as_str()).or_default() += 1;
        }
        if ev.kind == "rpc"
            && let Some(n) = &ev.name
        {
            *rpcs.entry(n.as_str()).or_default() += 1;
        }
        for (name, _) in &ev.props {
            *props.entry(name.as_str()).or_default() += 1;
        }
        if ev.kind == "raw_undecoded"
            && let Some(e) = &ev.error
        {
            *errors.entry(normalize_error(e)).or_default() += 1;
        }
    }
    println!(
        "ark-wire-tool: redecode datagrams={} sns_payloads={} bunches={} decoded={} undecoded={} decode_pct={:.2}",
        stats.total_datagrams,
        stats.sns_payloads,
        stats.total_bunches,
        stats.decoded_bunches,
        stats.undecoded_bunches,
        stats.decode_pct()
    );
    println!("event kinds: {}", fmt_counts(&kinds, kinds.len()));
    println!("top actors: {}", fmt_counts(&actors, 15));
    println!("top rpcs: {}", fmt_counts(&rpcs, 15));
    println!("top props: {}", fmt_counts(&props, 15));
    let top_errors: std::collections::BTreeMap<&str, usize> =
        errors.iter().map(|(k, &v)| (k.as_str(), v)).collect();
    println!("raw_undecoded (top 10): {}", fmt_counts(&top_errors, 10));
    println!("decoded trace written to {}", out.display());
}

/// Strips volatile numbers from an error string so the top-error histogram groups sensibly.
fn normalize_error(e: &str) -> String {
    let mut out = String::with_capacity(e.len());
    let mut chars = e.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            while chars.peek().is_some_and(|p| p.is_ascii_digit()) {
                chars.next();
            }
            out.push('N');
        } else {
            out.push(c);
        }
    }
    out
}

fn fmt_counts(map: &std::collections::BTreeMap<&str, usize>, limit: usize) -> String {
    let mut rows: Vec<(&str, usize)> = map.iter().map(|(k, &v)| (*k, v)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    rows.truncate(limit);
    if rows.is_empty() {
        return "(none)".to_string();
    }
    rows.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
}

fn replay(args: &[String]) {
    let trace = PathBuf::from(require_arg(args, "--trace"));
    let server = resolve(&require_arg(args, "--server"), "server");
    let out = PathBuf::from(require_arg(args, "--out"));
    let trace_text = match std::fs::read_to_string(&trace) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("read trace {}: {e}", trace.display());
            std::process::exit(1);
        }
    };
    let file_sink = match JsonlWireSink::create(&out) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if has_flag(args, "--gameplay") {
        match ark_server_net::wire_proxy::gameplay::replay_gameplay(&trace_text, None, server, &*file_sink, has_flag(args, "--rig3"), has_flag(args, "--diagnostic")) {
            Ok(count) => println!("gameplay: replayed {count} requests"),
            Err(e) => {
                eprintln!("gameplay: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    match ark_server_net::wire_proxy::replay_trace(&trace_text, server, &*file_sink) {
        Ok(stats) => {
            println!(
                "ark-wire-tool: replayed trace into {server}; bidirectional bunches={} decoded={} undecoded={} decode_pct={:.2}",
                stats.total_bunches,
                stats.decoded_bunches,
                stats.undecoded_bunches,
                stats.decode_pct()
            );
        }
        Err(e) => {
            eprintln!("replay: {e}");
            std::process::exit(1);
        }
    }
}
