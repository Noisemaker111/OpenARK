//! The replay's clock. Real time by default; stepped, it only moves when the server under test runs a tick, so
//! minutes of recorded play take as long as the server needs to compute them.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// The server's 30 Hz tick.
const TICK: Duration = Duration::from_micros(33_333);
/// A tick takes milliseconds. After this long the server is asked for something else, to learn whether it is slow or the word that the
/// tick is done was lost.
const ASK_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 10_000 });

/// Why a session ends when its server's process has.
const DIED: &str = "the server died";

/// Where one session of a stepped server listens.
#[derive(Clone, Copy)]
pub struct Session {
    pub game: u16,
    pub clock: u16,
    /// Set once the server's process has ended: nothing it is asked is answered any more.
    pub gone: &'static AtomicBool,
}

/// One server start that plays several sessions, each in a world of its own.
pub struct Server(Child, &'static AtomicBool);

impl Server {
    /// Starts the server and waits until it has said where each of its `count` sessions listens.
    pub fn start(mut server: Command, count: usize, mut log: std::fs::File) -> Result<(Self, Vec<Session>), String> {
        ends_with_us(&mut server);
        let mut child = server.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("start the server: {e}"))?;
        let output = child.stdout.take().ok_or("no server output")?;
        let (tx, said) = channel();
        // One byte for each server start, kept as long as any thread may ask.
        let gone: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Some(s) = line.strip_prefix("[session] ") {
                    let port = |n: &str| s.split(' ').find_map(|w| w.strip_prefix(n)?.parse().ok());
                    let k = s.split(' ').next().and_then(|k| k.parse::<usize>().ok());
                    if let (Some(k), Some(game), Some(clock)) = (k, port("game="), port("clock=")) {
                        let _ = tx.send((k, Session { game, clock, gone }));
                    }
                }
                let _ = writeln!(log, "{line}");
            }
            // Its output closes when it ends, however it ends.
            gone.store(true, Ordering::Release);
        });
        let mut me = Self(child, gone);
        let mut sessions = vec![None; count];
        while sessions.iter().any(Option::is_none) {
            let (k, s) = said.recv_timeout(Duration::from_secs(60)).map_err(|_| me.died().map_or_else(|| "the server did not start".to_string(), |how| format!("the server did not start: {how}")))?;
            *sessions.get_mut(k).ok_or("a session nobody asked for")? = Some(s);
        }
        Ok((me, sessions.into_iter().flatten().collect()))
    }

    /// How the server ended, when it did so by itself.
    pub fn died(&mut self) -> Option<std::process::ExitStatus> {
        if !self.1.load(Ordering::Acquire) { return None }
        // Its output closes a moment before the process is over.
        for _ in 0..500 {
            if let Ok(Some(how)) = self.0.try_wait() { return Some(how) }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

/// Has the kernel end the server when the thread that starts it is gone, however that came about: a score that is killed says goodbye to
/// nobody, and a server left behind keeps its memory from the next one. That thread is the one that waits for the server's sessions.
fn ends_with_us(server: &mut Command) {
    #[cfg(target_os = "linux")]
    // SAFETY: prctl only sets a flag of the new process, and may be called between fork and exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        server.pre_exec(|| if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = server;
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Step {
    /// The server's packets and its word that a tick is done come to one socket, so they are taken as they come and in order.
    socket: UdpSocket,
    clock: SocketAddr,
    game: SocketAddr,
    gone: &'static AtomicBool,
    inbox: VecDeque<Vec<u8>>,
    start: Instant,
    /// Unix time the recording began at, ms: the server under test is given the date the real one had.
    began: u64,
    elapsed: Duration,
    next: Duration,
    /// Real time spent waiting for the server's ticks.
    waited: Duration,
    /// Saves asked for and not yet answered.
    saves: u32,
}

thread_local! { static STEP: RefCell<Option<Step>> = const { RefCell::new(None) }; }

/// Steps this session of the server from here on, on this thread, over `socket`, which has to hold all the server sends at once.
/// Its clock starts at `began`, Unix ms.
pub fn start(session: Session, socket: UdpSocket, began: u64) -> Result<(), String> {
    let open = |s: UdpSocket| {
        s.set_read_timeout(Some(Duration::from_secs(1)))?;
        Ok(s)
    };
    let socket = open(socket).map_err(|e: std::io::Error| e.to_string())?;
    let at = |port| SocketAddr::from(([127, 0, 0, 1], port));
    STEP.set(Some(Step { socket, clock: at(session.clock), game: at(session.game), gone: session.gone, inbox: VecDeque::new(), start: Instant::now(), began, elapsed: Duration::ZERO, next: TICK, waited: Duration::ZERO, saves: 0 }));
    Ok(())
}

/// Stops stepping and says how long the server's ticks took.
pub fn stop() -> Duration {
    STEP.take().map_or(Duration::ZERO, |s| s.waited)
}

pub fn stepped() -> bool {
    STEP.with_borrow(Option::is_some)
}

pub fn now() -> Instant {
    STEP.with_borrow(|s| s.as_ref().map_or_else(Instant::now, |s| s.start + s.elapsed))
}

pub fn ms() -> u64 {
    STEP.with_borrow(|s| s.as_ref().map_or_else(super::now_ms, |s| s.began + s.elapsed.as_millis() as u64))
}

/// The socket a stepped session plays over.
pub fn socket(server: SocketAddr) -> Result<Option<UdpSocket>, String> {
    STEP.with_borrow(|s| s.as_ref().map(|s| if s.game == server { s.socket.try_clone().map_err(|e| e.to_string()) } else { Err("another session's server".into()) }).transpose())
}

/// The next packet the server has sent.
pub fn received() -> Option<Vec<u8>> {
    STEP.with_borrow_mut(|s| s.as_mut()?.inbox.pop_front())
}

/// Whether the server has sent more than has been taken.
pub fn more() -> bool {
    STEP.with_borrow(|s| s.as_ref().is_some_and(|s| !s.inbox.is_empty()))
}

/// How many packets these ports' sockets had no room for. Only Linux says.
pub fn dropped(ports: &[u16]) -> u64 {
    let listed = std::fs::read_to_string("/proc/net/udp").unwrap_or_default();
    listed.lines().skip(1).filter_map(|l| {
        let l: Vec<&str> = l.split_whitespace().collect();
        let port = u16::from_str_radix(l.get(1)?.split_once(':')?.1, 16).ok()?;
        ports.contains(&port).then(|| l.last()?.parse::<u64>().ok())?
    }).sum()
}

/// Nothing is waiting: moves the clock by up to `wait`, running the server's tick when it is due.
pub fn advance(wait: Duration) -> Result<(), String> {
    STEP.with_borrow_mut(|s| {
        let Some(s) = s else { return Ok(()) };
        // A deadline that is exactly now must still pass.
        let until = s.elapsed + wait.max(Duration::from_micros(1));
        if until < s.next {
            s.elapsed = until;
            return Ok(());
        }
        s.elapsed = s.next;
        s.next += TICK;
        if s.gone.load(Ordering::Acquire) { return Err(DIED.into()) }
        let asked = Instant::now();
        let now = (s.began + s.elapsed.as_millis() as u64).to_string();
        s.socket.send_to(now.as_bytes(), s.clock).map_err(|e| format!("the server is gone: {e}"))?;
        let mut buf = [0; 65536];
        let mut again = false;
        loop {
            let (n, from) = match s.socket.recv_from(&mut buf) {
                Ok(got) => got,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if s.gone.load(Ordering::Acquire) { return Err(DIED.into()) }
                    // The word that the tick is done may be among what did not fit; then it never comes.
                    let full = dropped(&[s.socket.local_addr().map_or(0, |a| a.port()), s.clock.port()]);
                    if full > 0 { return Err(format!("{} {full} did not fit", super::LOST_PACKETS)) }
                    // It answers in order: a slow tick's word comes before the save's, and a lost one's never does.
                    if !again && asked.elapsed() > ASK_AGAIN {
                        s.socket.send_to(b"save", s.clock).map_err(|e| format!("the server is gone: {e}"))?;
                        (again, s.saves) = (true, s.saves + 1);
                    }
                    // Long enough that a busy machine is not taken for a server that hangs.
                    if asked.elapsed() > Duration::from_secs(120) { return Err(format!("the server stopped ticking: {e}")) }
                    continue;
                }
                Err(e) => return Err(format!("the server stopped ticking: {e}")),
            };
            if from == s.clock && &buf[..n] == b"[saved]" {
                s.saves = s.saves.saturating_sub(1);
                if again && s.saves == 0 { return Err(format!("{} the word that a tick is done never came, though the server answers", super::LOST_PACKETS)) }
                continue;
            }
            if from == s.clock { break }
            if from == s.game { s.inbox.push_back(buf[..n].to_vec()) }
        }
        s.waited += asked.elapsed();
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 25 December 2026, 21:00 UTC.
    const BEGAN: u64 = 1_798_232_400_000;
    static ALIVE: AtomicBool = AtomicBool::new(false);

    /// Ticks once on a server whose first word comes late or never, then once more.
    fn two_ticks(first: Option<Duration>) -> (Result<(), String>, Result<(), String>) {
        let bind = || UdpSocket::bind("127.0.0.1:0").unwrap();
        let (server, game, me) = (bind(), bind(), bind());
        let at = Session { game: game.local_addr().unwrap().port(), clock: server.local_addr().unwrap().port(), gone: &ALIVE };
        std::thread::spawn(move || {
            let mut buf = [0; 64];
            let mut first = Some(first);
            while let Ok((n, from)) = server.recv_from(&mut buf) {
                let said = std::str::from_utf8(&buf[..n]).unwrap();
                // The server is told the recording's own time, not this machine's.
                assert!(said == "save" || (BEGAN..BEGAN + 1000).contains(&said.parse().unwrap()), "{said}");
                let word: &[u8] = if said == "save" { b"[saved]" } else { b"[step]" };
                match first.take() {
                    Some(None) => continue,
                    Some(Some(late)) => std::thread::sleep(late),
                    None => {}
                }
                server.send_to(word, from).unwrap();
            }
        });
        start(at, me, BEGAN).unwrap();
        let said = (advance(TICK), advance(TICK));
        stop();
        said
    }

    #[test]
    fn a_slow_tick_is_waited_for() {
        assert_eq!(two_ticks(Some(Duration::from_millis(2500))), (Ok(()), Ok(())));
    }

    #[test]
    fn a_lost_word_is_the_machines_and_not_the_servers() {
        let (first, _) = two_ticks(None);
        assert!(first.unwrap_err().starts_with(super::super::LOST_PACKETS));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_server_does_not_outlive_who_started_it() {
        let pid = std::thread::spawn(|| {
            let mut sh = Command::new("sleep");
            sh.arg("60");
            ends_with_us(&mut sh);
            sh.spawn().unwrap().id()
        }).join().unwrap();
        // Nobody has waited for it, so a dead one is still listed, as a zombie.
        let dead = || std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.rsplit(") ").next().is_some_and(|s| s.starts_with('Z')));
        let from = Instant::now();
        while !dead() && from.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(10)); }
        assert!(dead());
    }

    #[cfg(unix)]
    #[test]
    fn a_server_that_is_killed_ends_its_sessions_and_says_how() {
        use std::os::unix::process::ExitStatusExt;
        let log = || std::fs::OpenOptions::new().write(true).open("/dev/null").unwrap();
        let mut sh = Command::new("sh");
        // Bound by nobody else while the test runs, and never answered on.
        let (game, clock) = (UdpSocket::bind("127.0.0.1:0").unwrap(), UdpSocket::bind("127.0.0.1:0").unwrap());
        let port = |s: &UdpSocket| s.local_addr().unwrap().port();
        sh.args(["-c", &format!("echo '[session] 0 game={} clock={}'; sleep 0.3; kill -9 $$", port(&game), port(&clock))]);
        let (mut up, at) = Server::start(sh, 1, log()).unwrap();
        start(at[0], UdpSocket::bind("127.0.0.1:0").unwrap(), BEGAN).unwrap();
        let asked = Instant::now();
        assert_eq!(advance(TICK), Err(DIED.into()));
        assert_eq!(advance(TICK), Err(DIED.into()), "and the next one does not wait at all");
        stop();
        assert!(asked.elapsed() < Duration::from_secs(20), "{:?}", asked.elapsed());
        assert_eq!(up.died().and_then(|how| how.signal()), Some(9));
    }
}
