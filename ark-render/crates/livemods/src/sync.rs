//! Protocol state machine coordinating live mod downloads, mounts, and client payload updates across players.
//!
//! A `hello` is a fresh payload instance (a new connection answering `ping`, or a payload
//! hot-swapped in place) and says which mods that client has mounted (`mods=`). Two rules
//! keep every client's mods equal to the server's, so a live-added mod is usable at once:
//! a `hello` during an install restarts that player's download (the old payload's download
//! died with it), and a player whose mods lag the server's after an install (joined or
//! hot-swapped mid-install, or the server mounted while it was between connections) is
//! brought up on its own with `get` then `mount` (`catch_up`).
//!
//! Client version skew (Stage 93): every `hello` records the payload version and game folder.
//! A client behind the server's wanted payload is told `payload v<N>` once (its loader swaps
//! live when it can); one still behind [`UPDATE_GRACE`] later gets one stock HUD line saying
//! what to click ([`update_notice`]), which every client shows, OpenARK or not.
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::time::{Duration, Instant};

/// How long a client told `payload v<N>` has to come back on it before it gets the notice. An
/// old loader's live swap (fetch, verify, swap between frames, new `hello`) takes a few seconds.
pub const UPDATE_GRACE: Duration = Duration::from_secs(45);

#[derive(Debug, PartialEq)]
pub enum Reply {
    /// Payload version, the mods the client has mounted (`None` from payloads before Stage 48),
    /// and the game folder it runs from (`dir=`, always last; `None` before Stage 93).
    Hello { ver: Option<u64>, mods: Option<Vec<u64>>, dir: Option<String> },
    Have,
    Failed(String),
    Mounted(f64),
}

pub fn parse_reply(text: &str) -> Option<Reply> {
    let rest = text.trim().strip_prefix("arkmods ")?;
    let (verb, arg) = rest.split_once(' ').unwrap_or((rest, ""));
    match verb {
        "hello" => {
            let (arg, dir) = match arg.find("dir=") {
                Some(i) if i == 0 || arg.as_bytes()[i - 1] == b' ' => {
                    (&arg[..i], Some(arg[i + 4..].trim().to_string()).filter(|d| !d.is_empty()))
                }
                _ => (arg, None),
            };
            let mut ver = None;
            let mut mods = None;
            for word in arg.split_whitespace() {
                if let Some(list) = word.strip_prefix("mods=") {
                    mods = Some(list.split(',').filter_map(|x| x.trim().parse::<u64>().ok()).collect());
                } else if let Ok(v) = word.trim_start_matches('v').parse::<u64>() {
                    ver = Some(v).filter(|&v| v > 0);
                }
            }
            Some(Reply::Hello { ver, mods, dir })
        }
        "have" => Some(Reply::Have),
        "failed" => Some(Reply::Failed(arg.to_string())),
        "mounted" => arg.parse().ok().map(Reply::Mounted),
        _ => None,
    }
}

/// A payload version as players read it: `v0.1.14`, or `old v18` for pre-v0.1 numbering.
pub fn version_text(code: u64) -> String {
    match code {
        0 => "an old version".into(),
        1..=999 => format!("old v{code}"),
        _ => ark_contracts::release::version_label(code),
    }
}

/// The one HUD line a client still behind the server's payload sees: which versions, and the
/// OpenARK app buttons that fix it (`Update vX.Y.Z` when the app is old, `Install OpenARK` when
/// the game folder never got OpenARK, e.g. an old JonsPatch DLL; then `Launch ARK`).
pub fn update_notice(have: u64, wanted: u64) -> String {
    format!(
        "This server runs OpenARK {}; your game has {}. Close ARK, open the OpenARK app, click Update (or Install OpenARK), then Launch ARK.",
        version_text(wanted),
        version_text(have)
    )
}

pub fn ids(v: &[u64]) -> String {
    v.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

#[derive(Debug, PartialEq)]
pub enum Out<P> {
    Send(P, String),
    Mount(Vec<u64>),
    /// A stock HUD line for one player (`ClientServerNotificationSingle`).
    Notice(P, String),
    Abort {
        wanted: Vec<u64>,
        new: Vec<u64>,
        failed: Vec<(P, String)>,
    },
}

pub struct Pending<P> {
    pub wanted: Vec<u64>,
    pub new: Vec<u64>,
    pub answers: HashMap<P, Result<(), String>>,
    pub mount_sent: Option<Instant>,
}

/// One player being brought up to the server's mods on its own (see the module comment).
#[derive(Debug, Clone, PartialEq)]
pub enum CatchUp {
    /// `get` sent; `mount <all>` follows its `have`.
    Getting { all: Vec<u64> },
    /// `mount <all>` sent; done on `mounted`.
    Mounting { all: Vec<u64> },
    /// Its download or mount failed; tried again on its next `hello`.
    Failed(String),
}

impl CatchUp {
    /// The player's status line in `live-mods.json`.
    pub fn status(&self) -> String {
        match self {
            CatchUp::Getting { .. } => "catching up: downloading".into(),
            CatchUp::Mounting { .. } => "catching up: mounting".into(),
            CatchUp::Failed(why) => format!("failed: {why}"),
        }
    }
}

/// `name: message` for each `Send` in `out`, for the log.
pub fn describe<P>(out: &[Out<P>], name: impl Fn(&P) -> String) -> String {
    let lines: Vec<String> = out.iter().filter_map(|o| if let Out::Send(p, text) = o { Some(format!("{}: {text}", name(p))) } else { None }).collect();
    lines.join("; ")
}

pub struct Sync<P> {
    pub capable: HashSet<P>,
    pinged: HashSet<P>,
    pub pending: Option<Pending<P>>,
    pub mounted: HashMap<P, f64>,
    pub mount_failed: HashMap<P, String>,
    pub payload_versions: HashMap<P, u64>,
    pub wanted_payload: Option<u64>,
    payload_notified: HashMap<P, u64>,
    /// The mods each client has mounted, from its last `hello` and later mounts; absent
    /// for payloads that don't say (`hello` without `mods=`), which are never caught up.
    pub client_mods: HashMap<P, Vec<u64>>,
    pub catch_up: HashMap<P, CatchUp>,
    /// The list the last install's `mount` carried, which a `mounted` reply confirms.
    last_mount: Vec<u64>,
    /// The game folder each client said it runs from (`hello ... dir=`).
    pub client_dirs: HashMap<P, String>,
    /// When each client was told `payload v<N>`, and N.
    pushed: HashMap<P, (u64, Instant)>,
    /// The wanted version each client got the update notice for.
    pub noticed: HashMap<P, u64>,
}

impl<P: Copy + Eq + Hash> Default for Sync<P> {
    fn default() -> Self {
        Sync {
            capable: HashSet::new(),
            pinged: HashSet::new(),
            pending: None,
            mounted: HashMap::new(),
            mount_failed: HashMap::new(),
            payload_versions: HashMap::new(),
            wanted_payload: None,
            payload_notified: HashMap::new(),
            client_mods: HashMap::new(),
            catch_up: HashMap::new(),
            last_mount: Vec::new(),
            client_dirs: HashMap::new(),
            pushed: HashMap::new(),
            noticed: HashMap::new(),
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
        self.pushed.insert(p, (wanted, Instant::now()));
        Some(Out::Send(p, format!("payload v{wanted}")))
    }

    /// The update notice for each client told `payload v<N>` at least [`UPDATE_GRACE`] before
    /// `now` that still runs an older payload; once per connection and wanted version.
    pub fn notices(&mut self, now: Instant) -> Vec<Out<P>> {
        let Some(wanted) = self.wanted_payload else { return vec![] };
        let mut out = Vec::new();
        for (&p, &(told, at)) in &self.pushed {
            let have = self.payload_versions.get(&p).copied().unwrap_or(0);
            if told != wanted || have >= wanted || now.saturating_duration_since(at) < UPDATE_GRACE {
                continue;
            }
            if self.noticed.insert(p, wanted) != Some(wanted) {
                out.push(Out::Notice(p, update_notice(have, wanted)));
            }
        }
        out
    }

    /// `,"payload_version":N,"client_dir":"..."` for a player's `live-mods.json` entry (only
    /// what its client said), `"told_payload":N` once told `payload vN`, and `"update_notice":N`
    /// once it got the notice for version N.
    pub fn client_json(&self, p: &P) -> String {
        let mut s = String::new();
        if let Some(v) = self.payload_versions.get(p) {
            s.push_str(&format!(",\"payload_version\":{v}"));
        }
        if let Some(d) = self.client_dirs.get(p) {
            let d: String = d.chars().filter(|c| !c.is_control()).map(|c| if c == '\\' { '/' } else if c == '"' { '\'' } else { c }).collect();
            s.push_str(&format!(",\"client_dir\":\"{d}\""));
        }
        if let Some((n, _)) = self.pushed.get(p) {
            s.push_str(&format!(",\"told_payload\":{n}"));
        }
        if let Some(n) = self.noticed.get(p) {
            s.push_str(&format!(",\"update_notice\":{n}"));
        }
        s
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
        self.mounted.retain(|p, _| on.contains(p));
        self.mount_failed.retain(|p, _| on.contains(p));
        self.payload_versions.retain(|p, _| on.contains(p));
        self.payload_notified.retain(|p, _| on.contains(p));
        self.client_mods.retain(|p, _| on.contains(p));
        self.catch_up.retain(|p, _| on.contains(p));
        self.client_dirs.retain(|p, _| on.contains(p));
        self.pushed.retain(|p, _| on.contains(p));
        self.noticed.retain(|p, _| on.contains(p));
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

    /// What `p` must download for an install of `wanted` adding `new`: the new mods, plus
    /// any other wanted mod its client said it lacks.
    fn get_for(&self, p: P, wanted: &[u64], new: &[u64]) -> Vec<u64> {
        let have = self.client_mods.get(&p);
        wanted
            .iter()
            .copied()
            .filter(|id| new.contains(id) || have.is_some_and(|h| !h.contains(id)))
            .collect()
    }

    pub fn want(&mut self, wanted: Vec<u64>, new: Vec<u64>, _now: Instant) -> Vec<Out<P>> {
        // This install's `get` and `mount` reach every capable player, catching them up too.
        self.catch_up.clear();
        let out = self.capable.iter().map(|&p| Out::Send(p, format!("get {}", ids(&self.get_for(p, &wanted, &new))))).collect();
        self.pending = Some(Pending { wanted, new, answers: HashMap::new(), mount_sent: None });
        out
    }

    pub fn reply(&mut self, p: P, r: Reply) -> Vec<Out<P>> {
        match r {
            Reply::Hello { ver, mods, dir } => {
                self.capable.insert(p);
                if let Some(v) = ver {
                    self.payload_versions.insert(p, v);
                }
                if let Some(d) = dir {
                    self.client_dirs.insert(p, d);
                }
                // A fresh payload: whatever it was downloading or mounting died with the old one.
                self.catch_up.remove(&p);
                match mods {
                    Some(m) => self.client_mods.insert(p, m),
                    None => self.client_mods.remove(&p),
                };
                let mut out = Vec::new();
                if let Some(push) = self.payload_push_for(p) {
                    out.push(push);
                }
                if let Some(pd) = &self.pending
                    && pd.mount_sent.is_none()
                {
                    let get = self.get_for(p, &pd.wanted, &pd.new);
                    if let Some(pd) = self.pending.as_mut() {
                        pd.answers.remove(&p);
                    }
                    out.push(Out::Send(p, format!("get {}", ids(&get))));
                }
                out
            }
            Reply::Have => {
                if let Some(pd) = self.pending.as_mut() {
                    pd.answers.insert(p, Ok(()));
                    return vec![];
                }
                match self.catch_up.get(&p) {
                    Some(CatchUp::Getting { all }) => {
                        let all = all.clone();
                        let msg = format!("mount {}", ids(&all));
                        self.catch_up.insert(p, CatchUp::Mounting { all });
                        vec![Out::Send(p, msg)]
                    }
                    _ => vec![],
                }
            }
            Reply::Failed(why) => {
                if self.pending.is_none()
                    && let Some(c) = self.catch_up.get_mut(&p)
                {
                    *c = CatchUp::Failed(why.clone());
                }
                let is_mount_fail = why.starts_with("mount:")
                    && (self.pending.is_none()
                        || self.pending.as_ref().is_some_and(|pd| pd.mount_sent.is_some()));
                if is_mount_fail {
                    self.mounted.remove(&p);
                    self.mount_failed.insert(p, why);
                } else if let Some(pd) = self.pending.as_mut() {
                    pd.answers.insert(p, Err(why));
                }
                vec![]
            }
            Reply::Mounted(ms) => {
                self.mount_failed.remove(&p);
                self.mounted.insert(p, ms);
                let all = match self.catch_up.remove(&p) {
                    Some(CatchUp::Mounting { all }) => all,
                    _ => self.last_mount.clone(),
                };
                if let Some(have) = self.client_mods.get_mut(&p) {
                    *have = all;
                }
                vec![]
            }
        }
    }

    /// Brings every capable player whose mounted mods lag `active` (the server's mods, in
    /// load order) up to it: `get <missing>`, then `mount <active>` on its `have`. Waits
    /// while an install is in flight, which carries every player along itself.
    pub fn catch_up(&mut self, active: &[u64]) -> Vec<Out<P>> {
        if self.pending.is_some() || active.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        for &p in &self.capable {
            let Some(have) = self.client_mods.get(&p) else { continue };
            if self.catch_up.contains_key(&p) {
                continue;
            }
            let missing: Vec<u64> = active.iter().copied().filter(|id| !have.contains(id)).collect();
            if missing.is_empty() {
                continue;
            }
            self.catch_up.insert(p, CatchUp::Getting { all: active.to_vec() });
            out.push(Out::Send(p, format!("get {}", ids(&missing))));
        }
        out
    }

    pub fn waiting_on(&self) -> Vec<P> {
        let Some(pd) = &self.pending else { return vec![] };
        self.capable.iter().copied().filter(|p| !pd.answers.contains_key(p)).collect()
    }

    /// Returns `(mounted_count, total_capable, mount_failures)` across connected capable players.
    pub fn client_mount_status(&self) -> (usize, usize, Vec<(P, String)>) {
        let total = self.capable.len();
        let mounted = self.capable.iter().filter(|p| self.mounted.contains_key(p)).count();
        let failed: Vec<(P, String)> = self
            .capable
            .iter()
            .filter_map(|p| self.mount_failed.get(p).map(|why| (*p, why.clone())))
            .collect();
        (mounted, total, failed)
    }

    pub fn step(&mut self, server_ready: bool, now: Instant) -> Vec<Out<P>> {
        let waiting_empty = self.waiting_on().is_empty();
        let capable: Vec<P> = self.capable.iter().copied().collect();
        let Some(pd) = self.pending.as_mut() else { return vec![] };
        if pd.mount_sent.is_some() {
            let wanted = std::mem::take(&mut pd.wanted);
            self.pending = None;
            return vec![Out::Mount(wanted)];
        }
        if !waiting_empty {
            return vec![];
        }
        let failed: Vec<(P, String)> = capable
            .iter()
            .filter_map(|p| match pd.answers.get(p) {
                Some(Err(why)) => Some((*p, why.clone())),
                _ => None,
            })
            .collect();
        if !failed.is_empty() {
            let wanted = std::mem::take(&mut pd.wanted);
            let new = std::mem::take(&mut pd.new);
            self.pending = None;
            return vec![Out::Abort { wanted, new, failed }];
        }
        if !server_ready {
            return vec![];
        }
        if capable.is_empty() {
            let wanted = std::mem::take(&mut pd.wanted);
            self.pending = None;
            return vec![Out::Mount(wanted)];
        }
        pd.mount_sent = Some(now);
        self.mounted.clear();
        self.mount_failed.clear();
        self.last_mount = pd.wanted.clone();
        let msg = format!("mount {}", ids(&pd.wanted));
        // Each player told to mount is mounting until it answers, so `catch_up` (which runs once
        // the server's own mount clears `pending`) does not read its pre-install `hello` list
        // and `get` the same mod again (testmap lms81, Dec 14 2026: a second `get 731604991`
        // 0.1 s after the server mounted, 1 s before the client said `mounted`).
        for &p in &capable {
            self.catch_up.insert(p, CatchUp::Mounting { all: pd.wanted.clone() });
        }
        capable.into_iter().map(|p| Out::Send(p, msg.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(ver: Option<u64>) -> Reply {
        Reply::Hello { ver, mods: None, dir: None }
    }

    fn hello_with(ver: u64, mods: &[u64]) -> Reply {
        Reply::Hello { ver: Some(ver), mods: Some(mods.to_vec()), dir: None }
    }

    #[test]
    fn hello_reports_version_and_mounted_mods() {
        assert_eq!(parse_reply("arkmods hello v1014 mods=1,2,3"), Some(hello_with(1014, &[1, 2, 3])));
        assert_eq!(parse_reply("arkmods hello mods="), Some(Reply::Hello { ver: None, mods: Some(vec![]), dir: None }));
        assert_eq!(parse_reply("arkmods hello v7"), Some(hello(Some(7))));
        assert_eq!(parse_reply("arkmods hello v7 dir="), Some(hello(Some(7))));
        let steam = "C:/Program Files (x86)/Steam/steamapps/common/ARK/ShooterGame/Binaries/Win64";
        assert_eq!(
            parse_reply(&format!("arkmods hello v1015 mods=7 dir={steam}")),
            Some(Reply::Hello { ver: Some(1015), mods: Some(vec![7]), dir: Some(steam.into()) })
        );
    }

    /// Dec 14, The Island: Sismeel said `hello v18` (an old JonsPatch payload, no wheel) three
    /// times while the server advertised v18 from a client feed frozen since Dec 9, so nobody
    /// was told anything. With the feed on the current release he is told `payload v1014`; if
    /// his game is still on v18 after the grace, he gets one line saying what to click.
    #[test]
    fn a_client_still_behind_after_the_push_gets_one_notice_then_its_record_says_so() {
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1, 2], Some(1014));
        assert_eq!(s.reply(1, hello(Some(18))), vec![Out::Send(1, "payload v1014".into())]);
        assert!(s.reply(2, hello_with(1014, &[])).is_empty(), "a current client is never told");
        let t = Instant::now();
        assert!(s.notices(t).is_empty(), "the old loader gets the grace to swap live");
        let late = t + UPDATE_GRACE + Duration::from_secs(1);
        let notice = update_notice(18, 1014);
        assert_eq!(s.notices(late), vec![Out::Notice(1, notice.clone())]);
        assert!(notice.contains("v0.1.14") && notice.contains("old v18") && notice.contains("click Update"), "{notice}");
        assert!(s.notices(late).is_empty(), "once per connection");
        assert_eq!(s.client_json(&1), ",\"payload_version\":18,\"told_payload\":1014,\"update_notice\":1014");
        // A client whose live swap worked says hello on the new payload and is never noticed.
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[3], Some(1014));
        s.reply(3, hello(Some(18)));
        s.reply(3, Reply::Hello { ver: Some(1014), mods: Some(vec![]), dir: Some("D:\\ARK \"Tiny\"".into()) });
        assert!(s.notices(late).is_empty());
        assert_eq!(s.client_json(&3), ",\"payload_version\":1014,\"client_dir\":\"D:/ARK 'Tiny'\",\"told_payload\":1014");
        // Leaving forgets it all; the next connection is a fresh start.
        s.players_with_payload(&[], Some(1014));
        assert_eq!(s.client_json(&3), "");
        assert_eq!(version_text(0), "an old version");
    }

    /// Dec 13, The Island: `get 731604991` reached Jon, his payload hot-swapped 4 s later
    /// and said hello again; the old server sent nothing, waited 28 min on a `have` the new
    /// payload could never send, then mounted without him.
    #[test]
    fn a_hot_swapped_client_mid_install_downloads_again() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1], None);
        s.reply(1, hello_with(1014, &[10, 20]));
        assert_eq!(s.want(vec![10, 20, 30], vec![30], t), vec![Out::Send(1, "get 30".into())]);
        assert_eq!(s.reply(1, hello_with(1014, &[10, 20])), vec![Out::Send(1, "get 30".into())]);
        assert_eq!(s.waiting_on(), vec![1]);
        s.reply(1, Reply::Have);
        assert_eq!(s.step(true, t), vec![Out::Send(1, "mount 10,20,30".into())]);
    }

    /// Dec 13, The Island: Jon rejoined while S+ was installing; his old connection left, so
    /// nobody was waited on and the server mounted S+; the new connection said hello without
    /// it and was never told to mount it.
    #[test]
    fn a_client_behind_the_server_after_an_install_is_caught_up() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1], None);
        s.reply(1, hello_with(1014, &[10, 20]));
        s.want(vec![10, 20, 30], vec![30], t);
        s.players_with_payload(&[2], None);
        assert_eq!(s.step(true, t), vec![Out::Mount(vec![10, 20, 30])]);
        s.reply(2, hello_with(1014, &[10, 20]));
        assert_eq!(s.catch_up(&[10, 20, 30]), vec![Out::Send(2, "get 30".into())]);
        assert!(s.catch_up(&[10, 20, 30]).is_empty(), "one catch-up at a time");
        assert_eq!(s.reply(2, Reply::Have), vec![Out::Send(2, "mount 10,20,30".into())]);
        s.reply(2, Reply::Mounted(40.0));
        assert_eq!(s.client_mods.get(&2), Some(&vec![10, 20, 30]));
        assert!(s.catch_up(&[10, 20, 30]).is_empty());
    }

    #[test]
    fn catch_up_skips_old_payloads_waits_for_installs_and_retries_failures_on_hello() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1, 2], None);
        s.reply(1, hello(Some(18)));
        s.reply(2, hello_with(1014, &[]));
        assert_eq!(s.catch_up(&[5]), vec![Out::Send(2, "get 5".into())], "player 1 never said what it has");
        s.reply(2, Reply::Failed("no download progress for 180 s".into()));
        assert!(s.catch_up(&[5]).is_empty(), "a failed catch-up waits for the next hello");
        s.reply(2, hello_with(1014, &[]));
        assert_eq!(s.catch_up(&[5]), vec![Out::Send(2, "get 5".into())]);
        // An install in flight carries everyone: its `get` covers what each player lacks.
        let out = s.want(vec![5, 6], vec![6], t);
        assert!(out.contains(&Out::Send(2, "get 5,6".into())), "{out:?}");
        assert!(out.contains(&Out::Send(1, "get 6".into())), "{out:?}");
        assert!(s.catch_up(&[5]).is_empty());
    }

    #[test]
    fn mount_waits_for_the_server_and_every_dll_client_then_follows_the_message() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        assert_eq!(s.players_with_payload(&[1, 2, 3], None).len(), 3);
        assert!(s.players_with_payload(&[1, 2, 3], None).is_empty());
        s.reply(1, hello(Some(2)));
        s.reply(2, hello(None));
        assert_eq!(s.payload_versions.get(&1), Some(&2));
        let out = s.want(vec![7, 9], vec![9], t);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|o| matches!(o, Out::Send(_, m) if m == "get 9")));
        s.reply(1, Reply::Have);
        assert!(s.step(true, t).is_empty(), "client 2 still downloading");
        s.reply(2, Reply::Have);
        assert!(s.step(false, t).is_empty(), "server still downloading");
        let out = s.step(true, t);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|o| matches!(o, Out::Send(_, m) if m == "mount 7,9")));
        assert_eq!(s.step(true, t), vec![Out::Mount(vec![7, 9])]);
        assert!(s.pending.is_none());
    }

    /// The server's mount clears `pending` before the clients answer `mounted`: catch-up must
    /// not read a player's pre-install `hello` list and send `get` again.
    #[test]
    fn players_told_to_mount_are_not_caught_up_until_they_answer() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1], None);
        s.reply(1, hello_with(1014, &[]));
        s.want(vec![731604991], vec![731604991], t);
        s.reply(1, Reply::Have);
        assert_eq!(s.step(true, t), vec![Out::Send(1, "mount 731604991".into())]);
        assert_eq!(s.step(true, t), vec![Out::Mount(vec![731604991])]);
        assert!(s.catch_up(&[731604991]).is_empty(), "player 1 is mounting, not behind");
        s.reply(1, Reply::Mounted(6335.0));
        assert_eq!(s.client_mods.get(&1), Some(&vec![731604991]));
        assert!(s.catch_up(&[731604991]).is_empty());
        // A failed mount waits for the player's next hello, which then catches it up.
        s.reply(1, Reply::Failed("mount: boom".into()));
        s.reply(1, hello_with(1014, &[]));
        assert_eq!(s.catch_up(&[731604991]), vec![Out::Send(1, "get 731604991".into())]);
    }

    #[test]
    fn any_client_download_failure_aborts_live_mount_fail_closed() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1, 2], None);
        s.reply(1, hello(Some(5)));
        s.reply(2, hello(Some(5)));
        s.want(vec![7, 9], vec![9], t);

        s.reply(1, Reply::Have);
        assert!(s.step(true, t).is_empty(), "still waiting on client 2");

        s.reply(2, Reply::Failed("no download progress for 180 s (0/1 ready)".into()));
        // Aborts immediately even if server_ready is false, never sends `mount` or `Out::Mount`.
        let out = s.step(false, t);
        assert_eq!(
            out,
            vec![Out::Abort {
                wanted: vec![7, 9],
                new: vec![9],
                failed: vec![(2, "no download progress for 180 s (0/1 ready)".into())],
            }]
        );
        assert!(s.pending.is_none(), "pending cleared after abort");
        assert!(s.step(true, t).is_empty(), "no subsequent mount after abort");
    }

    #[test]
    fn client_mount_status_tracks_mounted_and_mount_failures() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1, 2], None);
        s.reply(1, hello(Some(5)));
        s.reply(2, hello(Some(5)));
        s.want(vec![7, 9], vec![9], t);
        s.reply(1, Reply::Have);
        s.reply(2, Reply::Have);
        let _ = s.step(true, t); // sends `mount`
        assert_eq!(s.step(true, t), vec![Out::Mount(vec![7, 9])]);
        assert!(s.pending.is_none());

        s.reply(1, Reply::Mounted(45.2));
        s.reply(2, Reply::Failed("mount: Steam lists only [7] of [7,9] as installed".into()));
        let (mounted, total, failed) = s.client_mount_status();
        assert_eq!(mounted, 1);
        assert_eq!(total, 2);
        assert_eq!(
            failed,
            vec![(2, "mount: Steam lists only [7] of [7,9] as installed".into())]
        );

        // Disconnecting player 2 prunes its mount_failed entry.
        s.players_with_payload(&[1], None);
        assert_eq!(s.client_mount_status(), (1, 1, vec![]));
    }

    #[test]
    fn a_client_that_leaves_or_joins_late_does_not_block() {
        let t = Instant::now();
        let mut s = Sync::<u32>::default();
        s.players_with_payload(&[1, 2], None);
        s.reply(1, hello(None));
        s.reply(2, hello(None));
        s.want(vec![9], vec![9], t);
        s.reply(1, Reply::Have);
        s.players_with_payload(&[1], None);
        assert_eq!(s.step(true, t).len(), 1);
        let mut s = Sync::<u32>::default();
        s.want(vec![9], vec![9], t);
        s.players_with_payload(&[4], None);
        assert_eq!(s.reply(4, hello(Some(3))), vec![Out::Send(4, "get 9".into())]);
        assert_eq!(parse_reply("arkmods hello"), Some(hello(None)));
        assert_eq!(parse_reply("arkmods hello v4"), Some(hello(Some(4))));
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
        assert!(s.reply(1, hello(Some(6))).is_empty());
        assert!(s.reply(2, hello(Some(7))).is_empty());
        assert_eq!(s.reply(4, hello(None)), vec![Out::Send(4, "payload v6".into())]);

        let mut out = s.set_wanted_payload(Some(7));
        out.sort_by_key(|o| match o {
            Out::Send(p, _) => *p,
            Out::Mount(_) | Out::Notice(..) | Out::Abort { .. } => u32::MAX,
        });
        assert_eq!(out, vec![Out::Send(1, "payload v7".into()), Out::Send(4, "payload v7".into())]);
        assert!(s.set_wanted_payload(Some(7)).is_empty());
        assert!(s.players_with_payload(&[1, 2, 3, 4], Some(7)).is_empty());

        assert!(s.reply(1, hello(Some(7))).is_empty());
        assert_eq!(s.payload_versions.get(&1), Some(&7));
        assert!(s.set_wanted_payload(Some(7)).is_empty());

        let mut out = s.set_wanted_payload(Some(8));
        out.sort_by_key(|o| match o {
            Out::Send(p, _) => *p,
            Out::Mount(_) | Out::Notice(..) | Out::Abort { .. } => u32::MAX,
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
        assert_eq!(s.reply(10, hello(Some(6))), vec![Out::Send(10, "payload v7".into())]);
        assert_eq!(s.payload_versions.get(&10), Some(&6));
        assert!(s.reply(10, hello(Some(6))).is_empty());

        let mut s2 = Sync::<u32>::default();
        assert_eq!(s2.players_with_payload(&[11], None), vec![Out::Send(11, "ping".into())]);
        assert!(s2.set_wanted_payload(Some(7)).is_empty());
        assert_eq!(s2.reply(11, hello(Some(6))), vec![Out::Send(11, "payload v7".into())]);

        s2.want(vec![99], vec![99], t);
        // A hello mid-install is a fresh payload, whose download restarts.
        assert_eq!(s2.reply(11, hello(Some(7))), vec![Out::Send(11, "get 99".into())]);
        assert_eq!(s2.payload_versions.get(&11), Some(&7));

        assert!(s.players_with_payload(&[], Some(7)).is_empty());
        assert!(!s.payload_versions.contains_key(&10));
        assert_eq!(s.players_with_payload(&[10], Some(7)), vec![Out::Send(10, "ping v7".into())]);
        assert_eq!(s.reply(10, hello(Some(6))), vec![Out::Send(10, "payload v7".into())]);
    }
}
