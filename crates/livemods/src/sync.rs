//! Protocol state machine coordinating live mod downloads, mounts, and client payload updates across players.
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
    pub answers: HashMap<P, Result<(), String>>,
    pub mount_sent: Option<Instant>,
}

pub struct Sync<P> {
    pub capable: HashSet<P>,
    pinged: HashSet<P>,
    pub pending: Option<Pending<P>>,
    pub mounted: HashMap<P, f64>,
    pub payload_versions: HashMap<P, u64>,
    pub wanted_payload: Option<u64>,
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

    pub fn want(&mut self, wanted: Vec<u64>, new: Vec<u64>, _now: Instant) -> Vec<Out<P>> {
        let get = format!("get {}", ids(&new));
        self.pending = Some(Pending { wanted, new, answers: HashMap::new(), mount_sent: None });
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
                if !was_capable
                    && let Some(pd) = &self.pending
                    && pd.mount_sent.is_none()
                {
                    out.push(Out::Send(p, format!("get {}", ids(&pd.new))));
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

    pub fn waiting_on(&self) -> Vec<P> {
        let Some(pd) = &self.pending else { return vec![] };
        self.capable.iter().copied().filter(|p| !pd.answers.contains_key(p)).collect()
    }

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
        assert_eq!(s.players_with_payload(&[1, 2, 3], None).len(), 3);
        assert!(s.players_with_payload(&[1, 2, 3], None).is_empty());
        s.reply(1, Reply::Hello(Some(2)));
        s.reply(2, Reply::Hello(None));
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
        s.players_with_payload(&[1, 2], None);
        s.reply(1, Reply::Hello(None));
        s.reply(2, Reply::Hello(None));
        s.want(vec![9], vec![9], t);
        s.reply(1, Reply::Have);
        s.players_with_payload(&[1], None);
        assert_eq!(s.step(true, t).len(), 1);
        let mut s = Sync::<u32>::default();
        s.want(vec![9], vec![9], t);
        s.players_with_payload(&[4], None);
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

        let mut out = s.set_wanted_payload(Some(7));
        out.sort_by_key(|o| match o {
            Out::Send(p, _) => *p,
            Out::Mount(_) => u32::MAX,
        });
        assert_eq!(out, vec![Out::Send(1, "payload v7".into()), Out::Send(4, "payload v7".into())]);
        assert!(s.set_wanted_payload(Some(7)).is_empty());
        assert!(s.players_with_payload(&[1, 2, 3, 4], Some(7)).is_empty());

        assert!(s.reply(1, Reply::Hello(Some(7))).is_empty());
        assert_eq!(s.payload_versions.get(&1), Some(&7));
        assert!(s.set_wanted_payload(Some(7)).is_empty());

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

        assert_eq!(s.players_with_payload(&[10], Some(7)), vec![Out::Send(10, "ping v7".into())]);
        assert_eq!(s.reply(10, Reply::Hello(Some(6))), vec![Out::Send(10, "payload v7".into())]);
        assert_eq!(s.payload_versions.get(&10), Some(&6));
        assert!(s.reply(10, Reply::Hello(Some(6))).is_empty());

        let mut s2 = Sync::<u32>::default();
        assert_eq!(s2.players_with_payload(&[11], None), vec![Out::Send(11, "ping".into())]);
        assert!(s2.set_wanted_payload(Some(7)).is_empty());
        assert_eq!(s2.reply(11, Reply::Hello(Some(6))), vec![Out::Send(11, "payload v7".into())]);

        s2.want(vec![99], vec![99], t);
        assert!(s2.reply(11, Reply::Hello(Some(7))).is_empty());
        assert_eq!(s2.payload_versions.get(&11), Some(&7));

        assert!(s.players_with_payload(&[], Some(7)).is_empty());
        assert!(!s.payload_versions.contains_key(&10));
        assert_eq!(s.players_with_payload(&[10], Some(7)), vec![Out::Send(10, "ping v7".into())]);
        assert_eq!(s.reply(10, Reply::Hello(Some(6))), vec![Out::Send(10, "payload v7".into())]);
    }
}
