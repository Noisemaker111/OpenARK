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
    /// Server's desired client payload version (from `wanted-payload.txt` or `payload-latest.json`).
    pub wanted_payload: Option<u64>,
    /// Highest payload version already broadcast (`payload v<N>`) to each connected player, so we
    /// never spam the same update twice per `(player, wanted)`.
    payload_notified: HashMap<P, u64>,
}

impl<P: Copy + Eq + Hash> Default for Sync<P> {
    fn default() -> Self {
        Sync {
            capable: HashSet::new(),
            pinged: HashSet::new(),
            pending: None,
            mounted: HashMap::new(),
            payload_versions: HashMap::new(),
            wanted_payload: None,
            payload_notified: HashMap::new(),
        }
    }
}

impl<P: Copy + Eq + Hash> Sync<P> {
    fn payload_push_for(&mut self, p: P) -> Option<Out<P>> {
        let wanted = self.wanted_payload?;
        if !self.capable.contains(&p) {
            return None;
        }
        let have = self.payload_versions.get(&p).copied().unwrap_or(0);
        if have >= wanted {
            return None;
        }
        let notified = self.payload_notified.get(&p).copied().unwrap_or(0);
        if notified >= wanted {
            return None;
        }
        self.payload_notified.insert(p, wanted);
        Some(Out::Send(p, format!("payload v{wanted}")))
    }

    /// Updates the server's desired client payload version and returns `payload v<N>` messages
    /// for every connected capable player running an older (or unreported) version — at most
    /// once per `(player, wanted)`.
    pub fn set_wanted_payload(&mut self, wanted: Option<u64>) -> Vec<Out<P>> {
        let norm = wanted.filter(|&v| v > 0);
        self.wanted_payload = norm;
        match norm {
            None => {
                self.payload_notified.clear();
                vec![]
            }
            Some(w) => {
                self.payload_notified.retain(|_, v| *v <= w);
                let capable: Vec<P> = self.capable.iter().copied().collect();
                capable.into_iter().filter_map(|p| self.payload_push_for(p)).collect()
            }
        }
    }

    /// The players on now; pings the new ones and forgets those who left.
    pub fn players(&mut self, on: &[P]) -> Vec<Out<P>> {
        self.players_with_payload(on, self.wanted_payload)
    }

    /// Like `players`, including the server's desired payload version in the `ping` hello and
    /// broadcasting `payload v<N>` to any already-connected capable player behind `wanted_payload`.
    pub fn players_with_payload(&mut self, on: &[P], wanted_payload: Option<u64>) -> Vec<Out<P>> {
        self.capable.retain(|p| on.contains(p));
        self.pinged.retain(|p| on.contains(p));
        self.payload_versions.retain(|p, _| on.contains(p));
        self.payload_notified.retain(|p, _| on.contains(p));
        if let Some(pd) = self.pending.as_mut() {
            pd.answers.retain(|p, _| on.contains(p));
        }
        let norm = wanted_payload.filter(|&v| v > 0);
        let msg = match norm {
            Some(v) => format!("ping v{v}"),
            None => "ping".into(),
        };
        let mut out: Vec<Out<P>> = on
            .iter()
            .filter(|p| self.pinged.insert(**p))
            .map(|&p| Out::Send(p, msg.clone()))
            .collect();
        out.extend(self.set_wanted_payload(norm));
        out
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
                let was_capable = !self.capable.insert(p);
                if let Some(v) = ver {
                    self.payload_versions.insert(p, v);
                }
                let mut out = Vec::new();
                if let Some(push) = self.payload_push_for(p) {
                    out.push(push);
                }
                if !was_capable {
                    if let Some(pd) = &self.pending {
                        if pd.mount_sent.is_none() {
                            out.push(Out::Send(p, format!("get {}", ids(&pd.new))));
                        }
                    }
                }
                out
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

    #[test]
    fn wanted_payload_broadcasts_once_to_outdated_connected_players_and_never_spams() {
        let mut s = Sync::<u32>::default();
        // Players 1 (v6), 2 (v7), 3 (no DLL), 4 (unknown/unversioned DLL) already connected.
        assert_eq!(
            s.players_with_payload(&[1, 2, 3, 4], Some(6)),
            vec![
                Out::Send(1, "ping v6".into()),
                Out::Send(2, "ping v6".into()),
                Out::Send(3, "ping v6".into()),
                Out::Send(4, "ping v6".into()),
            ]
        );
        assert!(s.reply(1, Reply::Hello(Some(6))).is_empty());
        assert!(s.reply(2, Reply::Hello(Some(7))).is_empty());
        assert_eq!(s.reply(4, Reply::Hello(None)), vec![Out::Send(4, "payload v6".into())]);

        // Bump wanted 6 -> 7: player 1 (on v6) and 4 (None) get `payload v7` once; player 2 (already v7) and 3 (no DLL) do not.
        let mut out = s.set_wanted_payload(Some(7));
        out.sort_by_key(|o| match o {
            Out::Send(p, _) => *p,
            Out::Mount(_) => u32::MAX,
        });
        assert_eq!(out, vec![Out::Send(1, "payload v7".into()), Out::Send(4, "payload v7".into())]);

        // Repeated calls at wanted=7 must NOT spam.
        assert!(s.set_wanted_payload(Some(7)).is_empty());
        assert!(s.players_with_payload(&[1, 2, 3, 4], Some(7)).is_empty());

        // Player 1 hot-swaps and replies `Hello(Some(7))`: payload_versions updates and no re-send occurs.
        assert!(s.reply(1, Reply::Hello(Some(7))).is_empty());
        assert_eq!(s.payload_versions.get(&1), Some(&7));
        assert!(s.set_wanted_payload(Some(7)).is_empty());

        // Bump wanted 7 -> 8: players 1, 2 (both on v7) and 4 (None) get `payload v8` exactly once.
        let mut out = s.set_wanted_payload(Some(8));
        out.sort_by_key(|o| match o {
            Out::Send(p, _) => *p,
            Out::Mount(_) => u32::MAX,
        });
        assert_eq!(
            out,
            vec![
                Out::Send(1, "payload v8".into()),
                Out::Send(2, "payload v8".into()),
                Out::Send(4, "payload v8".into()),
            ]
        );
        assert!(s.set_wanted_payload(Some(8)).is_empty());
    }

    #[test]
    fn newly_joining_or_racing_outdated_player_gets_payload_push_once_on_hello() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.set_wanted_payload(Some(7));

        // Player 10 joins while wanted is 7: gets `ping v7`.
        assert_eq!(s.players_with_payload(&[10], Some(7)), vec![Out::Send(10, "ping v7".into())]);
        // Player 10 replies `Hello(Some(6))` -> immediately gets `payload v7` once.
        assert_eq!(s.reply(10, Reply::Hello(Some(6))), vec![Out::Send(10, "payload v7".into())]);
        assert_eq!(s.payload_versions.get(&10), Some(&6));
        // Duplicate `Hello(Some(6))` does NOT spam `payload v7`.
        assert!(s.reply(10, Reply::Hello(Some(6))).is_empty());

        // Player 11 joined BEFORE wanted bumped (got bare `ping`), then wanted bumps to 7 before their `Hello(Some(6))` arrives.
        let mut s2 = Sync::<u32>::default();
        assert_eq!(s2.players_with_payload(&[11], None), vec![Out::Send(11, "ping".into())]);
        assert!(s2.set_wanted_payload(Some(7)).is_empty()); // 11 isn't capable yet
        assert_eq!(s2.reply(11, Reply::Hello(Some(6))), vec![Out::Send(11, "payload v7".into())]);

        // Player 11 updates via `Hello(Some(7))`: updates version, does NOT re-send `get` during a pending mod install.
        s2.want(vec![99], vec![99], t);
        assert!(s2.reply(11, Reply::Hello(Some(7))).is_empty());
        assert_eq!(s2.payload_versions.get(&11), Some(&7));

        // Player 10 leaves and later rejoins on v6: state was cleared on leave, so they get pushed cleanly again.
        assert!(s.players_with_payload(&[], Some(7)).is_empty());
        assert!(!s.payload_versions.contains_key(&10));
        assert_eq!(s.players_with_payload(&[10], Some(7)), vec![Out::Send(10, "ping v7".into())]);
        assert_eq!(s.reply(10, Reply::Hello(Some(6))), vec![Out::Send(10, "payload v7".into())]);
    }
}
