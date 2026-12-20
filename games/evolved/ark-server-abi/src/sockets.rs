//! This process's own UDP sockets by port: find them via `/proc` and pause or resume what they receive.
//!
//! A seamless handover pauses the old server's inbound traffic so nothing a player does after the
//! handover save can land on a process that is about to exit: first the Steam query port (a client
//! told to reconnect can no longer read the old server's Steam ID), then the game port (player input
//! stops reaching the old world before it is saved). A classic BPF "drop everything" filter keeps the
//! socket bound and writable, so reliable RPCs already queued (the reconnect order) still go out.
//!
//! How ASE's game traffic reaches these sockets (measured on the box, Dec 2026: four UDP recordings
//! at the `recvfrom`/`sendto` GOT slots, ~30 min lost before this was written down):
//! - the net driver is `USteamNetDriver`, carried over Valve GameNetworkingSockets (SNS): every
//!   datagram on the game port is an encrypted SNS frame, so UE packets are never visible at the UDP
//!   layer (no pcap, no GOT hook on `recvfrom`/`sendto` sees them);
//! - the sockets are `AF_INET6` (dual-stack), so a recorder that keeps `AF_INET` only misses sends;
//! - plaintext UE packets exist only inside `FSocketSteamOpenSource::SendTo` / `RecvFrom` (hook
//!   those, not libc). See [`NET_DRIVER_CLASS`], [`GAME_SOCKET_FAMILY`], [`PLAINTEXT_AT`].
//! - the host has no packet capture for the `ark` user: `tcpdump` has no capabilities and `sudo`
//!   asks for a password (record in-process instead).

/// The game net driver class on the ASE server (`NetDriverDefinitions` -> `GameNetDriver`).
pub const NET_DRIVER_CLASS: &str = "USteamNetDriver";
/// Address family of the server's game and query sockets (Linux `AF_INET6` = 10).
pub const GAME_SOCKET_FAMILY: i32 = 10;
/// The only functions that see unencrypted UE packets (Valve SNS encrypts below them).
pub const PLAINTEXT_AT: [&str; 2] = ["FSocketSteamOpenSource::SendTo", "FSocketSteamOpenSource::RecvFrom"];

/// Socket inodes bound to local `port` in one `/proc/net/udp` (or `udp6`) table.
pub fn udp_inodes_for_port(table: &str, port: u16) -> Vec<u64> {
    let mut out = Vec::new();
    for line in table.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(local), Some(inode)) = (f.get(1), f.get(9)) else { continue };
        let Some((_, hex_port)) = local.rsplit_once(':') else { continue };
        if u16::from_str_radix(hex_port, 16).ok() != Some(port) {
            continue;
        }
        if let Ok(i) = inode.parse::<u64>()
            && i != 0
            && !out.contains(&i)
        {
            out.push(i);
        }
    }
    out
}

/// The inode in a `/proc/<pid>/fd/<n>` link target such as `socket:[12345]`.
pub fn socket_inode(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
}

#[cfg(target_os = "linux")]
fn own_udp_fds(port: u16) -> Vec<i32> {
    let mut inodes = Vec::new();
    for t in ["/proc/self/net/udp", "/proc/self/net/udp6"] {
        if let Ok(raw) = std::fs::read_to_string(t) {
            inodes.extend(udp_inodes_for_port(&raw, port));
        }
    }
    let mut fds = Vec::new();
    if inodes.is_empty() {
        return fds;
    }
    let Ok(rd) = std::fs::read_dir("/proc/self/fd") else { return fds };
    for e in rd.flatten() {
        let Some(fd) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
        let Ok(link) = std::fs::read_link(e.path()) else { continue };
        if socket_inode(&link.to_string_lossy()).is_some_and(|i| inodes.contains(&i)) {
            fds.push(fd);
        }
    }
    fds
}

/// Drops every packet that arrives on this process's UDP sockets bound to `port` from now on
/// (sending still works). Returns how many sockets were paused.
#[cfg(target_os = "linux")]
pub fn pause_inbound_udp(port: u16) -> Result<usize, String> {
    let fds = own_udp_fds(port);
    if fds.is_empty() {
        return Err(format!("no UDP socket of this process is bound to port {port}"));
    }
    let mut drop_all = [libc::sock_filter { code: 0x06, jt: 0, jf: 0, k: 0 }]; // BPF_RET | BPF_K, accept 0 bytes
    let prog = libc::sock_fprog { len: 1, filter: drop_all.as_mut_ptr() };
    let mut n = 0;
    for fd in fds {
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ATTACH_FILTER,
                std::ptr::from_ref(&prog).cast(),
                std::mem::size_of::<libc::sock_fprog>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(format!("pause port {port} fd {fd}: {}", std::io::Error::last_os_error()));
        }
        n += 1;
    }
    Ok(n)
}

/// Undoes [`pause_inbound_udp`] (a handover that failed before the swap). Returns sockets resumed.
#[cfg(target_os = "linux")]
pub fn resume_inbound_udp(port: u16) -> usize {
    let zero: libc::c_int = 0;
    own_udp_fds(port)
        .into_iter()
        .filter(|&fd| unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_DETACH_FILTER,
                std::ptr::from_ref(&zero).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            ) == 0
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops
  412: 00000000:1E61 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 5551 2 0000000000000000 0
  413: 00000000:6987 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 5552 2 0000000000000000 0
  414: 0100007F:1E61 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 5553 2 0000000000000000 0
  415: 00000000:1E62 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 0 2 0000000000000000 0
";

    #[test]
    fn finds_every_socket_on_a_port_and_skips_other_ports_and_zero_inodes() {
        assert_eq!(udp_inodes_for_port(TABLE, 7777), vec![5551, 5553]);
        assert_eq!(udp_inodes_for_port(TABLE, 27015), vec![5552]);
        assert!(udp_inodes_for_port(TABLE, 7778).is_empty());
        assert!(udp_inodes_for_port("", 7777).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn game_socket_family_is_linux_af_inet6() {
        assert_eq!(GAME_SOCKET_FAMILY, libc::AF_INET6);
    }

    #[test]
    fn game_sockets_show_up_in_the_udp6_table_too() {
        // Dual-stack AF_INET6 socket on 7777 as `/proc/net/udp6` lists it.
        let udp6 = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops
  100: 00000000000000000000000000000000:1E61 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 7001 2 0000000000000000 0
";
        assert_eq!(udp_inodes_for_port(udp6, 7777), vec![7001]);
        assert!(PLAINTEXT_AT.iter().all(|f| f.starts_with("FSocketSteamOpenSource::")));
    }

    #[test]
    fn reads_socket_inodes_from_fd_links_only() {
        assert_eq!(socket_inode("socket:[5551]"), Some(5551));
        assert_eq!(socket_inode("pipe:[5551]"), None);
        assert_eq!(socket_inode("/dev/null"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pausing_a_bound_socket_drops_what_arrives_and_resuming_lets_it_through() {
        use std::net::UdpSocket;
        use std::time::Duration;
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = rx.local_addr().unwrap().port();
        rx.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        assert_eq!(pause_inbound_udp(port).unwrap(), 1);
        tx.send_to(b"lost", ("127.0.0.1", port)).unwrap();
        let mut buf = [0u8; 16];
        assert!(rx.recv_from(&mut buf).is_err(), "paused socket must not receive");
        assert_eq!(resume_inbound_udp(port), 1);
        tx.send_to(b"kept", ("127.0.0.1", port)).unwrap();
        let (n, _) = rx.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"kept");
    }
}
