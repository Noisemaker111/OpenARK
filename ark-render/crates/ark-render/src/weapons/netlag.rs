//! Bench-only network delay: `-arknetlag=<ms>[,<jitter_ms>]` holds every UDP packet this game
//! sends for that long (plus up to the jitter, never reordered) before it leaves.
//!
//! Reload desyncs only show with a real round trip, and the bench's Wine client sits on the
//! server's own machine (no root there for `tc netem`). Delaying the client's uplink by the whole
//! round trip puts the same gap between the player's game and the server's as a player that far
//! away has. Off unless the switch is given; the game's `sendto` import is swapped only then, and
//! never swapped back (a bench client never hot-swaps its payload).
use game_toolkit::call::{OrigSlot, fn_addr};
use game_toolkit::patch::patch_ptr_slot;
use game_toolkit::ptr::GamePtr;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

type SendTo = unsafe extern "system" fn(usize, *const u8, i32, i32, *const u8, i32) -> i32;

static REAL_SENDTO: OrigSlot<SendTo> = OrigSlot::new();

struct Packet {
    due: Instant,
    socket: usize,
    flags: i32,
    data: Vec<u8>,
    addr: Vec<u8>,
}

struct Queue {
    packets: VecDeque<Packet>,
    last_due: Option<Instant>,
    delay: Duration,
    jitter_ms: u64,
    seed: u64,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { packets: VecDeque::new(), last_due: None, delay: Duration::ZERO, jitter_ms: 0, seed: 0x9e37_79b9_7f4a_7c15 });
static WAKE: Condvar = Condvar::new();

/// `<ms>[,<jitter_ms>]`.
pub fn parse(v: &str) -> Option<(u64, u64)> {
    let mut it = v.split(',');
    let ms = it.next()?.trim().parse().ok()?;
    let jitter = it.next().map_or(Some(0), |j| j.trim().parse().ok())?;
    Some((ms, jitter))
}

/// When a packet sent at `now` leaves: `delay` plus `extra`, never before the one sent ahead of it.
pub fn due(now: Instant, delay: Duration, extra_ms: u64, last: Option<Instant>) -> Instant {
    let t = now + delay + Duration::from_millis(extra_ms);
    last.map_or(t, |l| t.max(l))
}

unsafe extern "system" fn delayed_sendto(s: usize, buf: *const u8, len: i32, flags: i32, to: *const u8, tolen: i32) -> i32 {
    let Some(real) = REAL_SENDTO.load() else { return -1 };
    if buf.is_null() || len < 0 || to.is_null() || tolen <= 0 {
        return unsafe { real(s, buf, len, flags, to, tolen) };
    }
    let data = unsafe { std::slice::from_raw_parts(buf, len as usize) }.to_vec();
    let addr = unsafe { std::slice::from_raw_parts(to, tolen as usize) }.to_vec();
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.seed ^= q.seed << 13;
    q.seed ^= q.seed >> 7;
    q.seed ^= q.seed << 17;
    let extra = if q.jitter_ms > 0 { q.seed % (q.jitter_ms + 1) } else { 0 };
    let d = due(Instant::now(), q.delay, extra, q.last_due);
    q.last_due = Some(d);
    q.packets.push_back(Packet { due: d, socket: s, flags, data, addr });
    WAKE.notify_one();
    len
}

fn sender(real: SendTo) {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let now = Instant::now();
        match q.packets.front().map(|p| p.due) {
            Some(d) if d <= now => {
                let p = q.packets.pop_front().unwrap();
                drop(q);
                unsafe { real(p.socket, p.data.as_ptr(), p.data.len() as i32, p.flags, p.addr.as_ptr(), p.addr.len() as i32) };
                q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            }
            Some(d) => q = WAKE.wait_timeout(q, d - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0),
            None => q = WAKE.wait(q).unwrap_or_else(|e| e.into_inner()),
        }
    }
}

/// The game's import slot holding `real` (`ws2_32!sendto`) in the module at `exe`.
fn import_slot(exe: usize, dll: &[u8], real: usize) -> Option<GamePtr<usize>> {
    let image = GamePtr::<u8>::new(exe)?;
    let nt: u32 = image.read_at(0x3c)?;
    let imports: u32 = image.read_at(nt as usize + 0x90)?;
    if imports == 0 {
        return None;
    }
    for d in 0..1024usize {
        let desc = imports as usize + d * 20;
        let (name, first): (u32, u32) = (image.read_at(desc + 12)?, image.read_at(desc + 16)?);
        if name == 0 || first == 0 {
            return None;
        }
        let label: [u8; 16] = image.read_at(name as usize)?;
        if !label.to_ascii_lowercase().starts_with(dll) {
            continue;
        }
        for i in 0..4096usize {
            let at = first as usize + i * 8;
            match image.read_at::<usize>(at)? {
                0 => break,
                v if v == real => return GamePtr::new(exe + at),
                _ => {}
            }
        }
    }
    None
}

pub fn install() {
    let Some(v) = crate::ue::win::switch_value("-arknetlag=") else { return };
    let Some((ms, jitter)) = parse(&v) else {
        crate::log(&format!("netlag: bad -arknetlag={v} (want <ms>[,<jitter_ms>])"));
        return;
    };
    let ws2 = unsafe { GetModuleHandleA(c"ws2_32.dll".as_ptr().cast()) };
    let real = if ws2.is_null() { None } else { unsafe { GetProcAddress(ws2, c"sendto".as_ptr().cast()) } };
    let Some(real) = real.map(fn_addr) else {
        crate::log("netlag: ws2_32!sendto not found");
        return;
    };
    let Some(slot) = import_slot(crate::exe_base(), b"ws2_32.dll\0", real) else {
        crate::log("netlag: ShooterGame.exe does not import sendto");
        return;
    };
    REAL_SENDTO.store(real);
    let Some(real_fn) = REAL_SENDTO.load() else { return };
    {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        q.delay = Duration::from_millis(ms);
        q.jitter_ms = jitter;
    }
    std::thread::spawn(move || sender(real_fn));
    if let Err(e) = unsafe { patch_ptr_slot(slot.as_mut_ptr(), fn_addr(delayed_sendto as SendTo)) } {
        crate::log(&format!("netlag: import slot not patched ({e:?})"));
        return;
    }
    crate::log(&format!("netlag: every packet this game sends waits {ms} ms (+0..{jitter} ms jitter)"));
    crate::diag::event("netlag", &format!("{ms} ms + {jitter} ms jitter"), &format!("\"ms\":{ms},\"jitter_ms\":{jitter}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_delay_and_jitter() {
        assert_eq!(parse("150"), Some((150, 0)));
        assert_eq!(parse("150,40"), Some((150, 40)));
        assert_eq!(parse("x"), None);
        assert_eq!(parse("150,x"), None);
    }

    #[test]
    fn jitter_never_reorders() {
        let t0 = Instant::now();
        let a = due(t0, Duration::from_millis(100), 40, None);
        let b = due(t0 + Duration::from_millis(5), Duration::from_millis(100), 0, Some(a));
        assert_eq!(b, a, "a packet sent later never leaves first");
    }
}
