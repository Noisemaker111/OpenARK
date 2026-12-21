//! Bakes the cluster's public IPv4 into `DEFAULT_CLUSTER_HOST`/`DEFAULT_CLUSTER_OCTETS` without
//! committing the address: `OPENARK_CLUSTER_HOST=<ipv4>` wins; otherwise the public game hostname is
//! resolved at build time. With neither (an offline build) the server-browser pin is off (`none`).
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};

const GAME_HOSTNAME: &str = "play.ark.noisemakerjon.com";

fn main() {
    println!("cargo:rerun-if-env-changed=OPENARK_CLUSTER_HOST");
    println!("cargo:rerun-if-changed=build.rs");
    let ip = match std::env::var("OPENARK_CLUSTER_HOST") {
        Ok(v) if !v.trim().is_empty() => {
            Some(v.trim().parse::<Ipv4Addr>().expect("OPENARK_CLUSTER_HOST must be an IPv4 address"))
        }
        _ => (GAME_HOSTNAME, 0).to_socket_addrs().ok().and_then(|mut addrs| {
            addrs.find_map(|a| match a {
                SocketAddr::V4(v4) => Some(*v4.ip()),
                SocketAddr::V6(_) => None,
            })
        }),
    };
    let (host, octets) = match ip {
        Some(ip) => (ip.to_string(), ip.octets()),
        None => {
            println!("cargo:warning=ark-loader-abi: {GAME_HOSTNAME} did not resolve and OPENARK_CLUSTER_HOST is unset; the server-browser pin is off in this build");
            ("none".to_string(), [0; 4])
        }
    };
    let out = std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("cluster.rs");
    let src = format!(
        "pub const DEFAULT_CLUSTER_HOST: &str = {host:?};\npub const DEFAULT_CLUSTER_OCTETS: [u8; 4] = {octets:?};\n"
    );
    std::fs::write(out, src).expect("write cluster.rs");
}
