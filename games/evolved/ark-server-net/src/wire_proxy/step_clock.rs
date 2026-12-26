//! The replay's clock. Real time by default; stepped, it only moves when the server under test runs a tick, so
//! minutes of recorded play take as long as the server needs to compute them.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// The server's 30 Hz tick.
const TICK: Duration = Duration::from_micros(33_333);
/// Unix time every stepped replay starts at, so two runs see the same clock.
const EPOCH_MS: u64 = 1_766_000_000_000;

/// Where one session of a stepped server listens.
#[derive(Clone, Copy)]
pub struct Session {
    pub game: u16,
    pub clock: u16,
}

/// One server start that plays several sessions, each in a world of its own.
pub struct Server(Child);

impl Server {
    /// Starts the server and waits until it has said where each of its `count` sessions listens.
    pub fn start(mut server: Command, count: usize, mut log: std::fs::File) -> Result<(Self, Vec<Session>), String> {
        let mut child = server.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("start the server: {e}"))?;
        let output = child.stdout.take().ok_or("no server output")?;
        let (tx, said) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Some(s) = line.strip_prefix("[session] ") {
                    let port = |n: &str| s.split(' ').find_map(|w| w.strip_prefix(n)?.parse().ok());
                    let k = s.split(' ').next().and_then(|k| k.parse::<usize>().ok());
                    if let (Some(k), Some(game), Some(clock)) = (k, port("game="), port("clock=")) {
                        let _ = tx.send((k, Session { game, clock }));
                    }
                }
                let _ = writeln!(log, "{line}");
            }
        });
        let me = Self(child);
        let mut sessions = vec![None; count];
        while sessions.iter().any(Option::is_none) {
            let (k, s) = said.recv_timeout(Duration::from_secs(60)).map_err(|_| "the server did not start")?;
            *sessions.get_mut(k).ok_or("a session nobody asked for")? = Some(s);
        }
        Ok((me, sessions.into_iter().flatten().collect()))
    }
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
    inbox: VecDeque<Vec<u8>>,
    start: Instant,
    elapsed: Duration,
    next: Duration,
    /// Real time spent waiting for the server's ticks.
    waited: Duration,
}

thread_local! { static STEP: RefCell<Option<Step>> = const { RefCell::new(None) }; }

/// Steps this session of the server from here on, on this thread, over `socket`, which has to hold all the server sends at once.
pub fn start(session: Session, socket: UdpSocket) -> Result<(), String> {
    let open = |s: UdpSocket| {
        // Long enough that a busy machine is not taken for a server that hangs.
        s.set_read_timeout(Some(Duration::from_secs(120)))?;
        Ok(s)
    };
    let socket = open(socket).map_err(|e: std::io::Error| e.to_string())?;
    let at = |port| SocketAddr::from(([127, 0, 0, 1], port));
    STEP.set(Some(Step { socket, clock: at(session.clock), game: at(session.game), inbox: VecDeque::new(), start: Instant::now(), elapsed: Duration::ZERO, next: TICK, waited: Duration::ZERO }));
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
    STEP.with_borrow(|s| s.as_ref().map_or_else(super::now_ms, |s| EPOCH_MS + s.elapsed.as_millis() as u64))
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
        let asked = Instant::now();
        let now = (EPOCH_MS + s.elapsed.as_millis() as u64).to_string();
        s.socket.send_to(now.as_bytes(), s.clock).map_err(|e| format!("the server is gone: {e}"))?;
        let mut buf = [0; 65536];
        loop {
            let (n, from) = s.socket.recv_from(&mut buf).map_err(|e| format!("the server stopped ticking: {e}"))?;
            if from == s.clock { break }
            if from == s.game { s.inbox.push_back(buf[..n].to_vec()) }
        }
        s.waited += asked.elapsed();
        Ok(())
    })
}
