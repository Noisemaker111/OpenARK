//! Instant post-crash rejoin: cleans up a rejoining Steam account's dead UNetConnection in PreLogin.
use ark_server_abi::reflect::uprop_offset_ascii;
use std::sync::atomic::{AtomicUsize, Ordering};

// PreLogin refuses a login whose Steam ID still has a half-open connection (until 300 s
// ConnectionTimeout). Steam permits one session per account, so closing the old connection
// via UNetConnection::CleanUp lets the player rejoin immediately after a client crash.
pub(crate) static PRE_LOGIN_ORIG: AtomicUsize = AtomicUsize::new(0);

/// `UNetConnection::CleanUp` Linux vtable slot (Windows 87 + two Itanium destructors) and the
/// two verified implementations: `UNetConnection::CleanUp` and `USteamNetConnection::CleanUp`.
const CLEANUP_SLOT: usize = 89;
const CLEANUP_FNS: [usize; 2] = [0x272e5a0, 0x3524cf0];

pub(crate) extern "C" fn pre_login(
    gm: usize,
    options: usize,
    address: usize,
    unique_id: usize,
    arg4: usize,
    error: usize,
    conn: usize,
) {
    unsafe { drop_earlier_connections(unique_id, conn) };
    let original: extern "C" fn(usize, usize, usize, usize, usize, usize, usize) =
        unsafe { std::mem::transmute(PRE_LOGIN_ORIG.load(Ordering::Relaxed)) };
    original(gm, options, address, unique_id, arg4, error, conn);
}

unsafe fn drop_earlier_connections(unique_id: usize, conn: usize) {
    if conn == 0 || unique_id <= conn || unique_id - conn > 0x1000 {
        return;
    }
    let id_at = unique_id - conn;
    let id = unsafe { *(unique_id as *const usize) };
    if id == 0 {
        return;
    }
    let Some(driver) = uprop_offset_ascii(conn, b"Driver")
        .map(|o| unsafe { *((conn + o) as *const usize) })
        .filter(|&d| d != 0)
    else {
        eprintln!("arkfix: rejoin: no UNetConnection::Driver property");
        return;
    };
    let Some(list) = uprop_offset_ascii(driver, b"ClientConnections") else {
        eprintln!("arkfix: rejoin: no UNetDriver::ClientConnections property");
        return;
    };
    let data = unsafe { *((driver + list) as *const *const usize) };
    let num = unsafe { *((driver + list + 8) as *const i32) }.max(0) as usize;
    // IOnlinePlatformData::Compare is vtable slot 0.
    let compare: extern "C" fn(usize, usize) -> u8 = unsafe { std::mem::transmute(**(id as *const *const usize)) };
    // Collect first because CleanUp removes entries from ClientConnections.
    let earlier: Vec<usize> = (0..num)
        .map(|i| unsafe { *data.add(i) })
        .filter(|&c| c != 0 && c != conn)
        .filter(|&c| {
            let other = unsafe { *((c + id_at) as *const usize) };
            other != 0 && compare(id, other) != 0
        })
        .collect();
    for c in earlier {
        let cleanup = unsafe { *(*(c as *const *const usize)).add(CLEANUP_SLOT) };
        if !CLEANUP_FNS.contains(&cleanup) {
            eprintln!("arkfix: rejoin: left connection {c:#x} alone, unexpected CleanUp {cleanup:#x}");
            continue;
        }
        eprintln!("arkfix: rejoin: account logged in again; closing earlier connection {c:#x}");
        let cleanup: extern "C" fn(usize) = unsafe { std::mem::transmute(cleanup) };
        cleanup(c);
    }
}
