//! The order of a live mod install between the server and every player with the DLL:
//!
//! 1. Each player who joins gets `ping`; the DLL answers `hello` (a client without it
//!    never does and is left out of the wait).
//! 2. The moment the panel adds a mod, every `hello` client gets `get <new ids>` and
//!    starts downloading through Steam while it plays; it answers `have` or `failed`.
//!    The server downloads at the same time (the panel's SteamCMD).
//! 3. Once the server has the files and every such client still on has answered, they
//!    all get `mount <every id, in order>`; the server mounts on its next tick, after
//!    that message has gone out, so both stand still at about the same moment.
//!    Clients answer `mounted <ms>`.
//!
//! Generic over the player key so the order is tested without a server.
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::time::Instant;

#[derive(Debug, PartialEq)]
pub enum Reply {
    Hello(Option<u64>),
    Have,
    Failed(String),
    Mounted(f64),
}

/// A client's `arkmods ...` answer.
pub fn parse_reply(text: &str) -> Option<Reply> {
    let rest = text.trim().strip_prefix("arkmods ")?;
    let (verb, arg) = rest.split_once(' ').unwrap_or((rest, ""));
    match verb {
        "hello" => {
            let ver = arg.trim().trim_start_matches('v').parse::<u64>().ok().filter(|&v| v > 0);
            Some(Reply::Hello(ver))
        }
        "have" => Some(Reply::Have),
        "failed" => Some(Reply::Failed(arg.to_string())),
        "mounted" => arg.parse().ok().map(Reply::Mounted),
        _ => None,
    }
}

pub fn ids(v: &[u64]) -> String {
    v.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

#[derive(Debug, PartialEq)]
pub enum Out<P> {
    Send(P, String),
    Mount(Vec<u64>),
}

pub struct Pending<P> {
    pub wanted: Vec<u64>,
    pub new: Vec<u64>,
    pub since: Instant,
    pub answers: HashMap<P, Result<(), String>>,
    pub mount_sent: Option<Instant>,
}

pub struct Sync<P> {
    pub capable: HashSet<P>,
    pinged: HashSet<P>,
    pub pending: Option<Pending<P>>,
    /// Client mount times reported after the last mount.
    pub mounted: HashMap<P, f64>,
    /// Signed client payload version reported by each connected player (`arkmods hello v<N>`).
    pub payload_versions: HashMap<P, u64>,
}

impl<P: Copy + Eq + Hash> Default for Sync<P> {
    fn default() -> Self {
        Sync {
            capable: HashSet::new(),
            pinged: HashSet::new(),
            pending: None,
            mounted: HashMap::new(),
            payload_versions: HashMap::new(),
        }
    }
}

impl<P: Copy + Eq + Hash> Sync<P> {
    /// The players on now; pings the new ones and forgets those who left.
    pub fn players(&mut self, on: &[P]) -> Vec<Out<P>> {
        self.players_with_payload(on, None)
    }

    /// Like `players`, including the server's desired payload version in the `ping` hello.
    pub fn players_with_payload(&mut self, on: &[P], wanted_payload: Option<u64>) -> Vec<Out<P>> {
        self.capable.retain(|p| on.contains(p));
        self.pinged.retain(|p| on.contains(p));
        self.payload_versions.retain(|p, _| on.contains(p));
        if let Some(pd) = self.pending.as_mut() {
            pd.answers.retain(|p, _| on.contains(p));
        }
        let msg = match wanted_payload {
            Some(v) if v > 0 => format!("ping v{v}"),
            _ => "ping".into(),
        };
        on.iter().filter(|p| self.pinged.insert(**p)).map(|&p| Out::Send(p, msg.clone())).collect()
    }

    /// The panel's list gained `new`; `wanted` is the whole list in order.
    pub fn want(&mut self, wanted: Vec<u64>, new: Vec<u64>, now: Instant) -> Vec<Out<P>> {
        let get = format!("get {}", ids(&new));
        self.pending = Some(Pending { wanted, new, since: now, answers: HashMap::new(), mount_sent: None });
        self.capable.iter().map(|&p| Out::Send(p, get.clone())).collect()
    }

    pub fn reply(&mut self, p: P, r: Reply) -> Vec<Out<P>> {
        match r {
            Reply::Hello(ver) => {
                self.capable.insert(p);
                if let Some(v) = ver {
                    self.payload_versions.insert(p, v);
                }
                match &self.pending {
                    Some(pd) if pd.mount_sent.is_none() => vec![Out::Send(p, format!("get {}", ids(&pd.new)))],
                    _ => vec![],
                }
            }
            Reply::Have | Reply::Failed(_) => {
                if let Some(pd) = self.pending.as_mut() {
                    pd.answers.insert(p, if let Reply::Failed(why) = r { Err(why) } else { Ok(()) });
                }
                vec![]
            }
            Reply::Mounted(ms) => {
                self.mounted.insert(p, ms);
                vec![]
            }
        }
    }

    /// Clients still downloading.
    pub fn waiting_on(&self) -> Vec<P> {
        let Some(pd) = &self.pending else { return vec![] };
        self.capable.iter().copied().filter(|p| !pd.answers.contains_key(p)).collect()
    }

    /// Called every game tick: sends `mount` once everyone is ready, and mounts the
    /// server on the tick after.
    pub fn step(&mut self, server_ready: bool, now: Instant) -> Vec<Out<P>> {
        let waiting = self.waiting_on().is_empty();
        let capable: Vec<P> = self.capable.iter().copied().collect();
        let Some(pd) = self.pending.as_mut() else { return vec![] };
        if pd.mount_sent.is_some() {
            let wanted = std::mem::take(&mut pd.wanted);
            self.pending = None;
            return vec![Out::Mount(wanted)];
        }
        if !(server_ready && waiting) {
            return vec![];
        }
        pd.mount_sent = Some(now);
        self.mounted.clear();
        let msg = format!("mount {}", ids(&pd.wanted));
        capable.into_iter().map(|p| Out::Send(p, msg.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_waits_for_the_server_and_every_dll_client_then_follows_the_message() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        assert_eq!(s.players(&[1, 2, 3]).len(), 3);
        assert!(s.players(&[1, 2, 3]).is_empty());
        s.reply(1, Reply::Hello(Some(2)));
        s.reply(2, Reply::Hello(None)); // 3 has no DLL
        assert_eq!(s.payload_versions.get(&1), Some(&2));
        let out = s.want(vec![7, 9], vec![9], t);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|o| matches!(o, Out::Send(_, m) if m == "get 9")));
        s.reply(1, Reply::Have);
        assert!(s.step(true, t).is_empty(), "client 2 still downloading");
        s.reply(2, Reply::Failed("no space".into()));
        assert!(s.step(false, t).is_empty(), "server still downloading");
        let out = s.step(true, t);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|o| matches!(o, Out::Send(_, m) if m == "mount 7,9")));
        assert_eq!(s.step(true, t), vec![Out::Mount(vec![7, 9])]);
        assert!(s.pending.is_none());
    }

    #[test]
    fn a_client_that_leaves_or_joins_late_does_not_block() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players(&[1, 2]);
        s.reply(1, Reply::Hello(None));
        s.reply(2, Reply::Hello(None));
        s.want(vec![9], vec![9], t);
        s.reply(1, Reply::Have);
        s.players(&[1]);
        assert_eq!(s.step(true, t).len(), 1);
        let mut s = Sync::<u32>::default();
        s.want(vec![9], vec![9], t);
        s.players(&[4]);
        assert_eq!(s.reply(4, Reply::Hello(Some(3))), vec![Out::Send(4, "get 9".into())]);
        assert_eq!(parse_reply("arkmods hello"), Some(Reply::Hello(None)));
        assert_eq!(parse_reply("arkmods hello v4"), Some(Reply::Hello(Some(4))));
        assert!(s.step(true, t).is_empty());
        assert_eq!(parse_reply("arkmods mounted 812.5"), Some(Reply::Mounted(812.5)));
        assert_eq!(parse_reply("arkmods failed 9 Steam said no"), Some(Reply::Failed("9 Steam said no".into())));
        assert_eq!(parse_reply("say hi"), None);
    }
}
