//! The server list, mod details and pictures behind the window. Worker threads
//! ask the servers and Steam's public pages, report over a channel and wake the
//! UI. Nothing about the player goes into any request.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use openark_ui::model::{ModItem, clean_summary, mod_art_key};
use rune::{Image, Waker};
use serde::{Deserialize, Serialize};

use crate::launcher::{self, Server};
use crate::server_info::{self, Facts, Info};

fn agent() -> ureq::Agent {
    crate::https::agent(std::time::Duration::from_secs(12))
}

/// Public servers to ask first; see the file's header.
const SEED: &str = include_str!("../../assets/servers.txt");
/// Switch for the complete Steam list: a URL serving one `address:query port`
/// per line. `None` until a service that holds the Steam key exists, and the
/// screens then say the list is partial.
const FULL_LIST_URL: Option<&str> = None;
const DETAILS_URL: &str = "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const AT_ADDRESS_URL: &str = "https://api.steampowered.com/ISteamApps/GetServersAtAddress/v0001/";
const QUERY_THREADS: usize = 24;
const MAX_SERVERS: usize = 3_000;
const MAX_PICTURE: u64 = 4 << 20;

pub fn full_list() -> bool {
    FULL_LIST_URL.is_some()
}

/// What the player chose to keep about servers.
#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    favorites: BTreeSet<String>,
    /// Steam favourites the player unstarred here.
    #[serde(default)]
    unstarred: BTreeSet<String>,
    #[serde(default)]
    added: Vec<String>,
    /// Server key to the time of the last join from this app.
    #[serde(default)]
    played: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct CachedMod {
    name: String,
    bytes: u64,
    subscribers: u64,
    summary: String,
    #[serde(default)]
    preview: String,
}

enum Report {
    Found(Vec<Server>),
    Answer(String, Option<SocketAddr>, Option<Info>, Option<Facts>),
    Refreshed,
    Mods(Vec<(u64, CachedMod)>),
    Popular(String, Vec<u64>),
    Installed(Vec<(u64, String, u64, bool)>),
    Picture(String, Image),
}

pub struct Directory {
    /// Featured first, then the player's own, then everything else.
    pub servers: Vec<Server>,
    keys: HashSet<String>,
    /// Which address each key answered from, to fold duplicates together.
    peers: HashMap<SocketAddr, String>,
    /// Kept key to the keys folded into it, so what was saved under them still counts.
    pub aliases: HashMap<String, Vec<String>>,
    pub info: HashMap<String, Info>,
    pub facts: HashMap<String, Facts>,
    pub silent: HashSet<String>,
    steam_favorites: HashSet<String>,
    saved: Saved,
    saved_path: Option<PathBuf>,
    pub refreshing: bool,

    mods: HashMap<u64, CachedMod>,
    mods_asked: HashSet<u64>,
    mods_path: Option<PathBuf>,
    pub installed: HashMap<u64, (String, u64, bool)>,
    pub popular: Vec<u64>,
    popular_query: Option<String>,

    pictures_asked: HashSet<String>,
    pictures: Arc<Mutex<VecDeque<(String, String)>>>,
    picture_workers: Arc<Mutex<usize>>,

    tx: Sender<Report>,
    rx: Receiver<Report>,
    waker: Option<Waker>,
    /// False in tests and `--screenshot`: nothing leaves this PC.
    live: bool,
}

/// Pictures that arrived since the last call.
#[derive(Default)]
pub struct Arrived {
    pub changed: bool,
    pub pictures: Vec<(String, Image)>,
}

fn data_file(name: &str) -> Option<PathBuf> {
    Some(crate::app_data_dir()?.join(name))
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: Option<&PathBuf>) -> T {
    path.and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_json<T: Serialize>(path: Option<&PathBuf>, value: &T) -> bool {
    let Some(path) = path else { return false };
    let Some(dir) = path.parent() else { return false };
    std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(path, serde_json::to_vec(value)?))
        .is_ok()
}

/// `host:query port` as a server entry. The game port is learned on join.
pub fn parse_address(line: &str) -> Option<Server> {
    let line = line.trim();
    let (host, port) = line.rsplit_once(':')?;
    let query: u16 = port.parse().ok().filter(|&p| p > 0)?;
    let ok = !host.is_empty()
        && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    ok.then(|| Server {
        name: line.to_string(),
        address: format!("{host}:0"),
        query,
        map: String::new(),
        last_played: 0,
    })
}

fn get(agent: &ureq::Agent, url: &str, limit: u64) -> Option<Vec<u8>> {
    let mut response = agent.get(url).call().ok()?;
    response.body_mut().with_config().limit(limit).read_to_vec().ok()
}

/// Ask Steam which ARK servers run at `ip`.
fn servers_at(agent: &ureq::Agent, ip: &str) -> Vec<Server> {
    let Some(body) = get(agent, &format!("{AT_ADDRESS_URL}?addr={ip}"), 1 << 20) else { return Vec::new() };
    parse_servers_at(&body)
}

fn parse_servers_at(body: &[u8]) -> Vec<Server> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else { return Vec::new() };
    v["response"]["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["appid"].as_u64() == Some(346_110))
        .filter_map(|s| parse_address(s["addr"].as_str()?))
        .collect()
}

fn ask(server: &Server) -> (Option<SocketAddr>, Option<Info>, Option<Facts>) {
    let host = server.address.rsplit_once(':').map_or(server.address.as_str(), |x| x.0);
    let peer = (host, server.query).to_socket_addrs().ok().and_then(|mut a| a.find(SocketAddr::is_ipv4));
    let Some(mut info) = server_info::query_info(server) else { return (peer, None, None) };
    let facts = server_info::query_world(server).map(|world| {
        info.origin = world.origin;
        info.friends_list = world.friends_list;
        server_info::remember_server_mods(server, &world.mods);
        info.mods = world.mods;
        world.facts
    });
    (peer, Some(info), facts)
}

fn ask_all(servers: Vec<Server>, tx: &Sender<Report>, waker: &Option<Waker>) {
    let queue = Mutex::new(VecDeque::from(servers));
    std::thread::scope(|scope| {
        for _ in 0..QUERY_THREADS {
            scope.spawn(|| {
                loop {
                    let Some(server) = queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front() else { break };
                    let (peer, info, facts) = ask(&server);
                    if tx.send(Report::Answer(server.key(), peer, info, facts)).is_err() {
                        break;
                    }
                    if let Some(w) = waker {
                        w();
                    }
                }
            });
        }
    });
}

impl Directory {
    pub fn new(live: bool, waker: Option<Waker>) -> Self {
        let (tx, rx) = channel();
        let saved_path = data_file("servers.json");
        let mods_path = data_file("mod-details.json");
        let mut dir = Self {
            servers: Vec::new(),
            keys: HashSet::new(),
            peers: HashMap::new(),
            aliases: HashMap::new(),
            info: HashMap::new(),
            facts: HashMap::new(),
            silent: HashSet::new(),
            steam_favorites: HashSet::new(),
            saved: read_json(saved_path.as_ref()),
            saved_path,
            refreshing: false,
            mods: read_json(mods_path.as_ref()),
            mods_asked: HashSet::new(),
            mods_path,
            installed: HashMap::new(),
            popular: Vec::new(),
            popular_query: None,
            pictures_asked: HashSet::new(),
            pictures: Arc::default(),
            picture_workers: Arc::default(),
            tx,
            rx,
            waker,
            live,
        };
        for server in launcher::cluster() {
            dir.add(server);
        }
        for line in dir.saved.added.clone() {
            if let Some(server) = parse_address(&line) {
                dir.add(server);
            }
        }
        for line in SEED.lines().filter(|l| !l.starts_with('#')) {
            if let Some(server) = parse_address(line) {
                dir.add(server);
            }
        }
        dir
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    fn add(&mut self, server: Server) -> bool {
        if self.servers.len() >= MAX_SERVERS || !self.keys.insert(server.key()) {
            return false;
        }
        self.servers.push(server);
        true
    }

    /// The player's Steam history and favourites, kept ahead of strangers.
    pub fn set_history(&mut self, recent: &[Server], favorites: Vec<String>) {
        self.steam_favorites = favorites.into_iter().collect();
        for server in recent {
            match self.servers.iter_mut().find(|s| s.key() == server.key()) {
                Some(known) => known.last_played = known.last_played.max(server.last_played),
                None => {
                    self.keys.insert(server.key());
                    let at = self.servers.iter().take_while(|s| s.is_cluster()).count();
                    self.servers.insert(at, server.clone());
                }
            }
        }
    }

    pub fn last_played(&self, server: &Server) -> u64 {
        server.last_played.max(self.saved.played.get(&server.key()).copied().unwrap_or(0))
    }

    pub fn mark_played(&mut self, key: &str, now: u64) {
        self.saved.played.insert(key.to_string(), now);
        write_json(self.saved_path.as_ref(), &self.saved);
    }

    pub fn is_favorite(&self, key: &str) -> bool {
        self.saved.favorites.contains(key) || (self.steam_favorites.contains(key) && !self.saved.unstarred.contains(key))
    }

    /// Returns false when the choice could not be saved.
    pub fn toggle_favorite(&mut self, key: &str) -> bool {
        if self.is_favorite(key) {
            self.saved.favorites.remove(key);
            self.saved.unstarred.insert(key.to_string());
        } else {
            self.saved.unstarred.remove(key);
            self.saved.favorites.insert(key.to_string());
        }
        write_json(self.saved_path.as_ref(), &self.saved)
    }

    /// Add a server the player typed; its key, or why it cannot be one.
    pub fn add_typed(&mut self, typed: &str) -> Result<String, String> {
        let server = parse_address(typed)
            .ok_or_else(|| "Type it as address:query port, for example 203.0.113.7:27015.".to_string())?;
        let key = server.key();
        let line = typed.trim().to_string();
        if !self.saved.added.contains(&line) {
            self.saved.added.push(line);
            write_json(self.saved_path.as_ref(), &self.saved);
        }
        self.keys.remove(&key);
        self.servers.retain(|s| s.key() != key);
        self.keys.insert(key.clone());
        let at = self.servers.iter().take_while(|s| s.is_cluster()).count();
        self.servers.insert(at, server.clone());
        self.silent.remove(&key);
        if self.live {
            let (tx, waker) = (self.tx.clone(), self.waker.clone());
            std::thread::spawn(move || ask_all(vec![server], &tx, &waker));
        }
        Ok(key)
    }

    /// Ask every known server, then the ones Steam knows at the same addresses.
    pub fn refresh(&mut self) {
        if !self.live || self.refreshing {
            return;
        }
        self.refreshing = true;
        self.silent.clear();
        self.ask_again();
        let servers = self.servers.clone();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let wake = || {
                if let Some(w) = &waker {
                    w();
                }
            };
            let known: HashSet<String> = servers.iter().map(Server::key).collect();
            let ips: BTreeSet<String> = servers
                .iter()
                .filter(|s| !s.is_cluster())
                .filter_map(|s| s.address.rsplit_once(':'))
                .map(|x| x.0.to_string())
                .collect();
            ask_all(servers, &tx, &waker);
            let agent = agent();
            let mut found: Vec<Server> = FULL_LIST_URL
                .and_then(|url| get(&agent, url, 8 << 20))
                .map(|b| String::from_utf8_lossy(&b).lines().filter_map(parse_address).collect())
                .unwrap_or_default();
            for ip in ips.into_iter().take(200) {
                found.extend(servers_at(&agent, &ip));
            }
            let mut seen = known;
            found.retain(|s| seen.insert(s.key()));
            found.truncate(MAX_SERVERS);
            let _ = tx.send(Report::Found(found.clone()));
            wake();
            ask_all(found, &tx, &waker);
            let _ = tx.send(Report::Refreshed);
            wake();
        });
    }

    pub fn item(&self, id: u64) -> Option<ModItem> {
        let local = self.installed.get(&id);
        let remote = self.mods.get(&id);
        if local.is_none() && remote.is_none() {
            return None;
        }
        let name = remote
            .map(|m| m.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| local.map(|l| l.0.clone()))
            .unwrap_or_else(|| format!("Mod {id}"));
        Some(ModItem {
            id,
            name,
            bytes: remote.map(|m| m.bytes).filter(|&b| b > 0).or_else(|| local.map(|l| l.1)).unwrap_or(0),
            subscribers: remote.map_or(0, |m| m.subscribers),
            summary: remote.map(|m| m.summary.clone()).unwrap_or_default(),
            installed: local.is_some(),
            needs_update: local.is_some_and(|l| l.2),
        })
    }

    /// Forget what was asked for and never arrived (offline, a slow connection,
    /// Steam being down), so a refresh tries it again.
    fn ask_again(&mut self) {
        self.mods_asked.retain(|id| self.mods.contains_key(id));
        self.pictures_asked.clear();
        if self.popular.is_empty() {
            self.popular_query = None;
        }
    }

    /// Fetch names, sizes and pictures for mods not looked up yet.
    pub fn want_mods(&mut self, ids: &[u64]) {
        for &id in ids {
            if let Some(url) = self.mods.get(&id).map(|m| m.preview.clone()).filter(|u| !u.is_empty()) {
                self.want_picture(mod_art_key(id), url);
            }
        }
        if !self.live {
            return;
        }
        let ask: Vec<u64> = ids.iter().copied().filter(|id| self.mods_asked.insert(*id)).collect();
        if ask.is_empty() {
            return;
        }
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let agent = agent();
            for batch in ask.chunks(100) {
                let found = details(&agent, batch);
                if tx.send(Report::Mods(found)).is_err() {
                    return;
                }
                if let Some(w) = &waker {
                    w();
                }
            }
        });
    }

    /// The most subscribed Workshop mods, or Steam's matches for `query`.
    pub fn want_popular(&mut self, query: &str) {
        if !self.live || self.popular_query.as_deref() == Some(query) {
            return;
        }
        self.popular_query = Some(query.to_string());
        let query = query.to_string();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let ids = crate::workshop::browse_steam(Vec::new(), &query, 1)
                .map(|(mods, _)| mods.into_iter().map(|m| m.id).collect())
                .unwrap_or_default();
            let _ = tx.send(Report::Popular(query, ids));
            if let Some(w) = &waker {
                w();
            }
        });
    }

    /// Mods already on this PC.
    pub fn scan_installed(&mut self, game: Option<PathBuf>, steam: Option<PathBuf>) {
        if !self.live {
            return;
        }
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let found = crate::workshop::inventory(game.as_deref(), steam.as_deref())
                .into_iter()
                .filter(|m| m.installed || m.downloaded)
                .map(|m| (m.id, m.name, m.bytes, m.outdated))
                .collect();
            let _ = tx.send(Report::Installed(found));
            if let Some(w) = &waker {
                w();
            }
        });
    }

    /// Fetch a picture once: from the disk cache, else from `url`.
    pub fn want_picture(&mut self, key: String, url: String) {
        if !url.starts_with("https://") || !self.pictures_asked.insert(key.clone()) {
            return;
        }
        self.pictures.lock().unwrap_or_else(|p| p.into_inner()).push_back((key, url));
        let mut workers = self.picture_workers.lock().unwrap_or_else(|p| p.into_inner());
        if *workers >= 4 {
            return;
        }
        *workers += 1;
        let (queue, count) = (self.pictures.clone(), self.picture_workers.clone());
        let (tx, waker, live) = (self.tx.clone(), self.waker.clone(), self.live);
        std::thread::spawn(move || {
            let agent = agent();
            loop {
                let next = queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
                let Some((key, url)) = next else { break };
                let file = data_file("art-cache").map(|d| d.join(&key));
                let mut bytes = file.as_ref().and_then(|f| std::fs::read(f).ok());
                if bytes.is_none() && live {
                    bytes = get(&agent, &url, MAX_PICTURE);
                    if let (Some(f), Some(b)) = (&file, &bytes) {
                        if let Some(parent) = f.parent() {
                            let _ = std::fs::create_dir_all(parent).and_then(|_| std::fs::write(f, b));
                        }
                    }
                }
                if let Some(image) = bytes.and_then(openark_ui::decode) {
                    let _ = tx.send(Report::Picture(key, image));
                    if let Some(w) = &waker {
                        w();
                    }
                }
            }
            *count.lock().unwrap_or_else(|p| p.into_inner()) -= 1;
        });
    }

    /// Take in everything the workers reported.
    pub fn poll(&mut self) -> Arrived {
        let mut out = Arrived::default();
        let mut save_mods = false;
        while let Ok(report) = self.rx.try_recv() {
            out.changed = true;
            match report {
                Report::Found(found) => {
                    for server in found {
                        self.add(server);
                    }
                }
                Report::Answer(key, peer, info, facts) => self.answer(key, peer, info, facts),
                Report::Refreshed => self.refreshing = false,
                Report::Mods(found) => {
                    for (id, cached) in found {
                        if !cached.preview.is_empty() {
                            let url = cached.preview.clone();
                            self.want_picture(mod_art_key(id), url);
                        }
                        self.mods.insert(id, cached);
                        save_mods = true;
                    }
                }
                Report::Popular(query, ids) => {
                    if self.popular_query.as_deref() == Some(query.as_str()) {
                        self.popular = ids.clone();
                        self.want_mods(&ids);
                    }
                }
                Report::Installed(found) => {
                    self.installed = found.into_iter().map(|(id, name, bytes, old)| (id, (name, bytes, old))).collect();
                }
                Report::Picture(key, image) => out.pictures.push((key, image)),
            }
        }
        if save_mods {
            write_json(self.mods_path.as_ref(), &self.mods);
        }
        out
    }

    fn answer(&mut self, key: String, peer: Option<SocketAddr>, info: Option<Info>, facts: Option<Facts>) {
        let Some(info) = info else {
            self.silent.insert(key);
            return;
        };
        if let Some(peer) = peer {
            let first = self.peers.entry(peer).or_insert_with(|| key.clone()).clone();
            if first != key {
                // The same server under two names: keep the one that matters
                // to the player (featured, played) and drop the other.
                let weight = |k: &str| {
                    self.servers
                        .iter()
                        .find(|s| s.key() == k)
                        .map_or((false, 0), |s| (s.is_cluster(), self.last_played(s)))
                };
                let (keep, drop) = if weight(&key) > weight(&first) { (key.clone(), first) } else { (first, key.clone()) };
                if let Some(played) = self.servers.iter().find(|s| s.key() == drop).map(|s| self.last_played(s)) {
                    if let Some(kept) = self.servers.iter_mut().find(|s| s.key() == keep) {
                        kept.last_played = kept.last_played.max(played);
                    }
                }
                self.servers.retain(|s| s.key() != drop);
                let mut merged = self.aliases.remove(&drop).unwrap_or_default();
                merged.push(drop.clone());
                let kept = self.aliases.entry(keep.clone()).or_default();
                merged.retain(|k| *k != keep && !kept.contains(k));
                kept.extend(merged);
                self.info.remove(&drop);
                self.facts.remove(&drop);
                self.peers.insert(peer, keep.clone());
                if keep != key {
                    return;
                }
            }
        }
        self.silent.remove(&key);
        self.info.insert(key.clone(), info);
        if let Some(facts) = facts {
            self.facts.insert(key, facts);
        }
    }
}

/// Names, sizes, descriptions and picture addresses from Steam's public API.
fn details(agent: &ureq::Agent, ids: &[u64]) -> Vec<(u64, CachedMod)> {
    let mut form = vec![("itemcount".to_string(), ids.len().to_string())];
    form.extend(ids.iter().enumerate().map(|(i, id)| (format!("publishedfileids[{i}]"), id.to_string())));
    let Ok(mut response) = agent.post(DETAILS_URL).send_form(form) else { return Vec::new() };
    let Ok(body) = response.body_mut().with_config().limit(8 << 20).read_to_vec() else { return Vec::new() };
    parse_details(&body)
}

fn parse_details(body: &[u8]) -> Vec<(u64, CachedMod)> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else { return Vec::new() };
    let number = |v: &serde_json::Value| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
    v["response"]["publishedfiledetails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["result"].as_u64() == Some(1))
        .filter_map(|d| {
            let id = d["publishedfileid"].as_str()?.parse().ok()?;
            let summary = clean_summary(d["description"].as_str().unwrap_or_default());
            let preview = d["preview_url"].as_str().unwrap_or_default();
            Some((
                id,
                CachedMod {
                    name: d["title"].as_str().unwrap_or_default().chars().take(120).collect(),
                    bytes: number(&d["file_size"]),
                    subscribers: number(&d["lifetime_subscriptions"]).max(number(&d["subscriptions"])),
                    summary: summary.chars().take(600).collect(),
                    preview: if preview.is_empty() {
                        String::new()
                    } else {
                        format!("{preview}?imw=512&imh=512&ima=fit&impolicy=Letterbox&imcolor=%23000000&letterbox=false")
                    },
                },
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refresh_asks_again_for_what_never_arrived() {
        let mut dir = Directory::new(false, None);
        dir.mods_asked.extend([1, 2]);
        dir.mods.insert(1, CachedMod::default());
        dir.popular_query = Some(String::new());
        dir.ask_again();
        assert_eq!(dir.mods_asked.iter().copied().collect::<Vec<_>>(), [1]);
        assert!(dir.popular_query.is_none());
    }


    #[test]
    fn typed_and_listed_addresses_are_checked() {
        assert_eq!(parse_address(" 203.0.113.7:27015 ").map(|s| s.key()).as_deref(), Some("203.0.113.7:0|27015"));
        for bad in ["", "203.0.113.7", "host:0", "host:70000", "a b:27015", "-x\"&:27015"] {
            assert!(parse_address(bad).is_none(), "{bad}");
        }
        assert!(SEED.lines().filter(|l| !l.starts_with('#')).all(|l| parse_address(l).is_some()));
    }

    #[test]
    fn only_ark_servers_are_taken_from_an_address() {
        let body = br#"{"response":{"servers":[{"addr":"203.0.113.7:27015","appid":346110},{"addr":"203.0.113.7:27016","appid":730}]}}"#;
        assert_eq!(parse_servers_at(body).len(), 1);
    }

    #[test]
    fn mod_details_keep_name_size_and_picture() {
        let body = br#"{"response":{"publishedfiledetails":[{"publishedfileid":"731604991","result":1,"title":"S+","file_size":"2048","lifetime_subscriptions":7,"description":"[b]Build[/b]","preview_url":"https://images.example/x/"},{"publishedfileid":"2","result":9}]}}"#;
        let found = parse_details(body);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].0, found[0].1.bytes, found[0].1.summary.as_str()), (731_604_991, 2048, "Build"));
        assert!(found[0].1.preview.starts_with("https://images.example/x/?"));
    }

    #[test]
    fn a_server_listed_twice_keeps_the_old_key_as_an_alias() {
        let mut dir = Directory::new(false, None);
        let featured = dir.servers[0].key();
        let peer: SocketAddr = "203.0.113.9:27015".parse().unwrap();
        let old = dir.add_typed("203.0.113.9:27015").unwrap();
        let info = Info { name: "x".into(), map: "TheIsland".into(), players: 0, max: 10, ping: 1, locked: true, origin: None, mods: Vec::new(), friends_list: None };
        dir.answer(old.clone(), Some(peer), Some(info.clone()), None);
        dir.answer(featured.clone(), Some(peer), Some(info), None);
        assert!(dir.servers.iter().all(|s| s.key() != old));
        assert_eq!(dir.aliases[&featured], vec![old]);
        let _ = std::fs::remove_file(data_file("servers.json").unwrap());
    }

    #[test]
    fn favourites_and_typed_servers_survive_a_restart() {
        let mut first = Directory::new(false, None);
        let key = first.add_typed("203.0.113.250:27015").unwrap();
        assert!(!first.is_favorite(&key));
        assert!(first.toggle_favorite(&key));
        first.mark_played(&key, 42);
        let again = Directory::new(false, None);
        assert!(again.is_favorite(&key));
        let server = again.servers.iter().find(|s| s.key() == key).expect("typed server kept");
        assert_eq!(again.last_played(server), 42);
        let _ = std::fs::remove_file(data_file("servers.json").unwrap());
    }
}
