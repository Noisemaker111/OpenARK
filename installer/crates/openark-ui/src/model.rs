//! Everything the screens show and every action they can ask for. Pure data:
//! the Windows host fills it from Steam, the servers and the game; the
//! renderer fills it from a captured snapshot.

use std::collections::HashMap;

use rune::{Image, TextEdit};

use crate::maps;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Play,
    Servers,
    Mods,
    Host,
    Settings,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Server {
    /// `address|query port`.
    pub key: String,
    pub name: String,
    /// Map as the server reports it (`TheIsland`).
    pub map: String,
    pub players: Option<(u32, u32)>,
    pub ping_ms: Option<u32>,
    /// `Some(false)`: asked and got no answer.
    pub online: Option<bool>,
    pub pve: Option<bool>,
    /// In-game day.
    pub day: Option<u32>,
    pub password: Option<bool>,
    pub battleye: Option<bool>,
    /// Runs OpenARK's server features.
    pub openark: bool,
    pub official: bool,
    pub mods: Vec<u64>,
    /// Run by OpenARK's maker; always labelled "Featured".
    pub featured: bool,
    pub favorite: bool,
    /// Unix seconds, 0 when never played.
    pub last_played: u64,
}

impl Server {
    pub fn map_name(&self) -> String {
        maps::display(&self.map)
    }

    /// Server name without ARK's trailing version tag and map repetition.
    pub fn title(&self) -> String {
        clean_name(&self.name)
    }

    /// The title without the map it repeats, for lists already headed by map.
    pub fn short_title(&self) -> String {
        let title = self.title();
        match title.rsplit_once(" - ") {
            Some((head, tail)) if tail.starts_with(&self.map_name()) => head.to_string(),
            _ => title,
        }
    }

    pub fn players_label(&self) -> String {
        match (self.online, self.players) {
            (Some(false), _) => "Offline".into(),
            (_, Some((now, max))) => format!("{now} / {max}"),
            _ => "–".into(),
        }
    }

    pub fn ping_label(&self) -> String {
        match self.ping_ms {
            Some(ms) => format!("{ms} ms"),
            None => "–".into(),
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match self.pve {
            Some(true) => "PvE",
            Some(false) => "PvP",
            None => "",
        }
    }

    /// Gather/tame/breed multiplier the server's name advertises (`x5`, `10x`).
    pub fn rates(&self) -> Option<u32> {
        rates_from_name(&self.name)
    }
}

/// ASE names end in ` - (v361.7)`, sometimes cut off by the query's length
/// limit; players never want to read it.
pub fn clean_name(name: &str) -> String {
    let mut s = name.trim();
    if let Some(i) = s.rfind('(') {
        let tail = s[i + 1..].strip_suffix(')').unwrap_or(&s[i + 1..]);
        if tail.is_empty() || tail.strip_prefix('v').is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.')) {
            s = &s[..i];
        }
    }
    let s = s.trim_end();
    s.strip_suffix(" -").unwrap_or(s).trim().to_string()
}

/// A Workshop description as plain words: no BBCode, links or leading mod id.
pub fn clean_summary(raw: &str) -> String {
    let mut plain = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('[') {
        match rest[i..].find(']') {
            Some(j) if rest[i + 1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '*') => {
                plain.push_str(&rest[..i]);
                plain.push(' ');
                rest = &rest[i + j + 1..];
            }
            _ => {
                plain.push_str(&rest[..=i]);
                rest = &rest[i + 1..];
            }
        }
    }
    plain.push_str(rest);
    let words: Vec<&str> = plain.split_whitespace().filter(|w| !w.starts_with("http")).collect();
    let mut start = 0;
    for (i, word) in words.iter().take(5).enumerate() {
        let w = word.to_ascii_lowercase();
        let w = w.trim_start_matches("modid:").trim_start_matches("id:").trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if w.len() >= 7 && w.chars().all(|c| c.is_ascii_digit()) {
            start = i + 1;
            break;
        }
        if !matches!(w, "" | "mod" | "id" | "modid") {
            break;
        }
    }
    words[start..].join(" ")
}

/// `x5` / `5x` / `5X` standing on its own in a name; 1..=1000.
pub fn rates_from_name(name: &str) -> Option<u32> {
    let lower = name.to_lowercase();
    lower
        .split(|c: char| !(c.is_ascii_alphanumeric()))
        .find_map(|word| {
            let digits = word.strip_prefix('x').or_else(|| word.strip_suffix('x'))?;
            let n: u32 = digits.parse().ok()?;
            (1..=1000).contains(&n).then_some(n)
        })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModItem {
    pub id: u64,
    pub name: String,
    pub bytes: u64,
    pub subscribers: u64,
    pub summary: String,
    /// Already on this PC.
    pub installed: bool,
    pub needs_update: bool,
}

impl ModItem {
    pub fn art_key(&self) -> String {
        mod_art_key(self.id)
    }
}

pub fn mod_art_key(id: u64) -> String {
    format!("mod-{id}")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModList {
    /// Every mod the featured (OpenARK) servers run.
    #[default]
    Ours,
    /// Mods the selected server runs.
    Server,
    Popular,
    Installed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Any,
    Pve,
    Pvp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Players,
    Ping,
    Name,
    Day,
}

impl Sort {
    pub fn label(self) -> &'static str {
        match self {
            Sort::Players => "Most players",
            Sort::Ping => "Lowest ping",
            Sort::Name => "Name",
            Sort::Day => "Youngest world",
        }
    }

    pub fn next(self) -> Sort {
        match self {
            Sort::Players => Sort::Ping,
            Sort::Ping => Sort::Day,
            Sort::Day => Sort::Name,
            Sort::Name => Sort::Players,
        }
    }
}

#[derive(Default)]
pub struct Filter {
    pub search: TextEdit,
    /// Map id, `None` = every map.
    pub map: Option<String>,
    pub mode: Mode,
    pub no_password: bool,
    pub has_players: bool,
    pub favorites: bool,
    pub openark: bool,
}

impl Filter {
    pub fn matches(&self, s: &Server) -> bool {
        let q = self.search.text.trim().to_lowercase();
        if !q.is_empty()
            && !s.name.to_lowercase().contains(&q)
            && !s.map_name().to_lowercase().contains(&q)
        {
            return false;
        }
        if let Some(map) = &self.map {
            if maps::display(map) != s.map_name() {
                return false;
            }
        }
        match self.mode {
            Mode::Pve if s.pve != Some(true) => return false,
            Mode::Pvp if s.pve != Some(false) => return false,
            _ => {}
        }
        (!self.no_password || s.password == Some(false))
            && (!self.has_players || s.players.is_some_and(|(n, _)| n > 0))
            && (!self.favorites || s.favorite)
            && (!self.openark || s.openark)
    }

    pub fn is_narrowed(&self) -> bool {
        !self.search.text.trim().is_empty()
            || self.map.is_some()
            || self.mode != Mode::Any
            || self.no_password
            || self.has_players
            || self.favorites
            || self.openark
    }
}

/// How much of the public server list we have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Directory {
    #[default]
    Loading,
    Ready,
    /// No full list: a partial set (seeded, played, favourites, added).
    Partial,
    /// Offline: only servers already known show.
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub title: String,
    pub detail: String,
    pub done: u64,
    pub total: u64,
    pub bytes_per_sec: u64,
    pub eta_secs: Option<u64>,
    pub cancellable: bool,
}

impl Progress {
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn metrics(&self) -> String {
        let mut parts = Vec::new();
        if self.total > 0 {
            parts.push(format!("{} of {}", format_bytes(self.done.min(self.total)), format_bytes(self.total)));
        } else if self.done > 0 {
            parts.push(format_bytes(self.done));
        }
        if self.bytes_per_sec > 0 {
            parts.push(format!("{}/s", format_bytes(self.bytes_per_sec)));
        }
        if let Some(eta) = self.eta_secs {
            parts.push(format!("about {} left", format_duration(eta)));
        }
        parts.join(" · ")
    }
}

/// What a button that fixes a problem does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    Retry,
    OpenSteam,
    OpenSteamStore,
    PickFolder,
    PickDrive,
    RepairFiles,
    Password,
    CheckAgain,
}

/// What stands between the player and the game, and the one next step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PlayState {
    #[default]
    Ready,
    /// First run: ARK is not installed anywhere we can use.
    NoArk { owns_hint: bool },
    Working(Progress),
    /// A step the player does themselves (in Steam), with what we wait for.
    /// `dismiss` labels the way out ("Cancel", "Keep both").
    Step { title: String, body: String, button: Option<String>, waiting: bool, dismiss: String },
    Problem { title: String, body: String, fix: Fix, fix_label: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub size: String,
    pub installing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toggle {
    pub label: String,
    pub hint: String,
    pub on: bool,
}

/// Something OpenARK put on this PC that it can take away again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// The fixes added to the Steam copy of ARK.
    Patch,
    /// The small install's own folder.
    Small,
}

impl Removal {
    pub fn title(self) -> &'static str {
        match self {
            Removal::Patch => "Remove OpenARK from ARK",
            Removal::Small => "Delete the small install",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Removal::Patch => "Puts your Steam copy of ARK back the way it was.",
            Removal::Small => "Frees its space. Your Steam copy is not touched.",
        }
    }
}

#[derive(Default)]
pub struct PasswordPrompt {
    pub open: bool,
    pub server: String,
    pub edit: TextEdit,
    pub visible: bool,
    pub remember: bool,
    pub saved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Open(Page),
    Select(String),
    /// Join the given server (or the selected one).
    Join(Option<String>),
    PlaySolo,
    Invite(String),
    Favorite(String),
    /// Open the add-by-address field; a second one submits it.
    AddServer,
    CancelAdd,
    Refresh,
    SubmitPassword,
    CancelPassword,
    TogglePasswordVisible,
    ToggleRemember,
    ForgetPassword,
    InstallSmall,
    InstallFullInSteam,
    Fix(Fix),
    StepButton,
    Cancel,
    InstallUpdate,
    DismissUpdate,
    GetMod(u64),
    OpenWorkshop(u64),
    ToggleSetting(usize),
    CheckUpdates,
    ChooseFolder,
    Remove(Removal),
    ConfirmRemove,
    CancelRemove,
    /// Open the hosting page on the web (buying happens there).
    OpenHosting,
    Link(&'static str),
    MapFilter(Option<String>),
    ModeFilter(Mode),
    Flag(Flag),
    CycleSort,
    ModTab(ModList),
    SelectMod(u64),
    CloseMod,
    ClearFilters,
    /// Open one of OpenARK's feature cards (an index into `content::FEATURES`).
    OpenFeature(usize),
    CloseFeature,
    /// A controller press; the host reads the pad.
    Pad(Pad),
}

/// The controller buttons the app answers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pad {
    Left,
    Right,
    /// A.
    Open,
    /// B.
    Back,
}

/// Yes/no server filters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    NoPassword,
    HasPlayers,
    Favorites,
    OpenArk,
}

/// Decoded pictures by key; missing pictures simply are not there.
#[derive(Default)]
pub struct Art(pub HashMap<String, Image>);

impl Art {
    pub fn get(&self, key: &str) -> Option<&Image> {
        self.0.get(key).filter(|i| i.size().is_some())
    }

    pub fn map_wide(&self, map: &str) -> Option<&Image> {
        self.get(&maps::art_key(map, true)).or_else(|| self.get(&maps::art_key(map, false)))
    }

    pub fn map_thumb(&self, map: &str) -> Option<&Image> {
        self.get(&maps::art_key(map, false)).or_else(|| self.get(&maps::art_key(map, true)))
    }
}

/// The hosting entry (see `content::hosting`). With no `url` it is shown as
/// not open yet; `hidden` removes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hosting {
    pub hidden: bool,
    pub url: String,
    /// Plan lines exactly as sold (name, price).
    pub plans: Vec<(String, String)>,
}

#[derive(Default)]
pub struct UiModel {
    pub page: Page,
    /// Every server we know about, featured and not.
    pub servers: Vec<Server>,
    pub selected: Option<String>,
    pub directory: Directory,
    pub filter: Filter,
    /// The "add a server by address" field, when open.
    pub adding: Option<TextEdit>,
    pub sort: Sort,
    /// Mods known by id, for every list.
    pub mods: HashMap<u64, ModItem>,
    /// Ids of the most subscribed ARK mods, in order.
    pub popular_mods: Vec<u64>,
    pub mod_list: ModList,
    pub mod_search: TextEdit,
    pub selected_mod: Option<u64>,
    pub play: PlayState,
    pub password: PasswordPrompt,
    pub notice: Option<String>,
    pub update: Option<Update>,
    pub settings: Vec<Toggle>,
    pub game_folder: String,
    pub small_install: bool,
    /// What can be removed here, and which removal is waiting for a yes.
    pub removable: Vec<Removal>,
    pub confirm_remove: Option<Removal>,
    pub version: String,
    /// Now, unix seconds, for "last played" words.
    pub now: u64,
    pub offline: bool,
    pub hosting: Hosting,
    /// The feature card the controller or arrow keys are on.
    pub feature_focus: usize,
    /// The feature card opened for more.
    pub feature_open: Option<usize>,
    /// Where the card strip was when a mouse drag on it began.
    pub strip_grab: Option<f32>,
    pub art: Art,
    pub actions: Vec<Action>,
    /// The live host's state; absent in renders and tests.
    pub host: Option<Box<dyn std::any::Any>>,
}

impl UiModel {
    pub fn push(&mut self, action: Action) {
        match &action {
            // Pure navigation is applied here so it works with no host.
            Action::Open(page) => {
                self.page = *page;
                self.selected_mod = None;
            }
            Action::Select(key) => {
                self.selected = Some(key.clone());
                self.selected_mod = None;
            }
            Action::MapFilter(map) => self.filter.map = map.clone(),
            Action::ModeFilter(mode) => self.filter.mode = *mode,
            Action::Flag(flag) => {
                let f = &mut self.filter;
                let v = match flag {
                    Flag::NoPassword => &mut f.no_password,
                    Flag::HasPlayers => &mut f.has_players,
                    Flag::Favorites => &mut f.favorites,
                    Flag::OpenArk => &mut f.openark,
                };
                *v = !*v;
            }
            Action::CycleSort => self.sort = self.sort.next(),
            Action::ClearFilters => self.filter = Filter::default(),
            Action::ModTab(list) => {
                self.mod_list = *list;
                self.selected_mod = None;
            }
            Action::SelectMod(id) => self.selected_mod = Some(*id),
            Action::CloseMod => self.selected_mod = None,
            Action::CancelAdd => self.adding = None,
            Action::OpenFeature(i) => {
                self.feature_focus = *i;
                self.feature_open = Some(*i);
            }
            Action::CloseFeature => self.feature_open = None,
            Action::Pad(pad) => self.pad(*pad),
            _ => {}
        }
        self.actions.push(action);
    }

    /// Left and right move along the cards (or turn the opened one), A opens, B closes.
    fn pad(&mut self, pad: Pad) {
        let last = crate::content::FEATURES.len() - 1;
        let step = |i: usize, right: bool| if right { (i + 1).min(last) } else { i.saturating_sub(1) };
        match pad {
            Pad::Left | Pad::Right => {
                self.feature_focus = step(self.feature_focus, pad == Pad::Right);
                if self.feature_open.is_some() {
                    self.feature_open = Some(self.feature_focus);
                }
            }
            Pad::Open if self.page == Page::Play => self.feature_open = Some(self.feature_focus),
            Pad::Open => {}
            Pad::Back => self.feature_open = None,
        }
    }

    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.actions)
    }

    pub fn server(&self, key: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.key == key)
    }

    /// The selected server, else where the player last played, else featured.
    pub fn current(&self) -> Option<&Server> {
        self.selected
            .as_deref()
            .and_then(|k| self.server(k))
            .or_else(|| self.servers.iter().filter(|s| s.last_played > 0).max_by_key(|s| s.last_played))
            .or_else(|| self.servers.iter().find(|s| s.featured))
            .or_else(|| self.servers.first())
    }

    /// The player's own short list: played and favorites first, then featured.
    pub fn yours(&self) -> Vec<&Server> {
        let mut rows: Vec<&Server> =
            self.servers.iter().filter(|s| s.last_played > 0 || s.favorite || s.featured).collect();
        rows.sort_by_key(|s| (std::cmp::Reverse(s.favorite), std::cmp::Reverse(s.last_played), s.featured_order()));
        rows
    }

    /// Servers after the filter, in the chosen order. Featured servers are not
    /// moved above others here: they have their own labelled block.
    pub fn listed(&self) -> Vec<&Server> {
        let mut rows: Vec<&Server> = self.servers.iter().filter(|s| self.filter.matches(s)).collect();
        rows.sort_by(|a, b| {
            let offline = |s: &Server| s.online == Some(false);
            offline(a).cmp(&offline(b)).then_with(|| match self.sort {
                Sort::Players => {
                    let n = |s: &Server| s.players.map_or(0, |p| p.0);
                    n(b).cmp(&n(a))
                }
                Sort::Ping => a.ping_ms.unwrap_or(u32::MAX).cmp(&b.ping_ms.unwrap_or(u32::MAX)),
                Sort::Name => a.title().to_lowercase().cmp(&b.title().to_lowercase()),
                Sort::Day => a.day.unwrap_or(u32::MAX).cmp(&b.day.unwrap_or(u32::MAX)),
            })
        });
        rows
    }

    /// Maps present in the list, most common first, for the map filter.
    pub fn map_choices(&self) -> Vec<String> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for s in &self.servers {
            if !s.map.is_empty() {
                *counts.entry(s.map.clone()).or_default() += 1;
            }
        }
        let mut maps: Vec<(String, usize)> = counts.into_iter().collect();
        maps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        maps.into_iter().map(|(m, _)| m).collect()
    }

    /// The selected server's mods, in load order.
    pub fn server_mods(&self, server: &Server) -> Vec<&ModItem> {
        server.mods.iter().filter_map(|id| self.mods.get(id)).collect()
    }

    /// Bytes still to download before this server can be joined.
    pub fn missing_bytes(&self, server: &Server) -> (usize, u64) {
        let missing: Vec<&ModItem> =
            self.server_mods(server).into_iter().filter(|m| !m.installed || m.needs_update).collect();
        (missing.len(), missing.iter().map(|m| m.bytes).sum())
    }

    pub fn last_played_words(&self, server: &Server) -> Option<String> {
        (server.last_played > 0 && self.now >= server.last_played)
            .then(|| ago(self.now - server.last_played))
    }

    /// Mods shown by the current list and search.
    pub fn mod_rows(&self) -> Vec<&ModItem> {
        let q = self.mod_search.text.trim().to_lowercase();
        let rows: Vec<&ModItem> = match self.mod_list {
            ModList::Ours => self.our_mods(),
            ModList::Server => self.current().map(|s| self.server_mods(s)).unwrap_or_default(),
            ModList::Popular => self.popular_mods.iter().filter_map(|id| self.mods.get(id)).collect(),
            ModList::Installed => {
                let mut v: Vec<&ModItem> = self.mods.values().filter(|m| m.installed).collect();
                v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                v
            }
        };
        // Popular is what Steam answered for the search, matched by more than the name.
        let q = if self.mod_list == ModList::Popular { String::new() } else { q };
        rows.into_iter().filter(|m| q.is_empty() || m.name.to_lowercase().contains(&q)).collect()
    }

    /// The Workshop mods on the featured servers as they report them, most
    /// widely run first.
    pub fn our_mods(&self) -> Vec<&ModItem> {
        let mut runs: Vec<(usize, &ModItem)> = Vec::new();
        for id in self.servers.iter().filter(|s| s.featured).flat_map(|s| &s.mods) {
            match runs.iter_mut().find(|(_, m)| m.id == *id) {
                Some(found) => found.0 += 1,
                None => runs.extend(self.mods.get(id).map(|m| (1, m))),
            }
        }
        runs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
        runs.into_iter().map(|(_, m)| m).collect()
    }

    /// Names of your servers that run a mod.
    pub fn used_by(&self, mod_id: u64) -> Vec<&Server> {
        self.yours().into_iter().filter(|s| s.mods.contains(&mod_id)).collect()
    }
}

impl Server {
    /// Keeps featured maps in their own fixed order (Island first).
    fn featured_order(&self) -> usize {
        maps::MAPS.iter().position(|m| m.id == self.map).unwrap_or(maps::MAPS.len())
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else if bytes >= 10_000_000 {
        format!("{} MB", bytes / 1_000_000)
    } else if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{} KB", bytes / 1_000)
    }
}

pub fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn format_duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs.div_ceil(60)),
        _ => format!("{} h {} min", secs / 3600, (secs % 3600) / 60),
    }
}

pub fn ago(secs: u64) -> String {
    match secs {
        0..120 => "just now".into(),
        120..3600 => format!("{} minutes ago", secs / 60),
        3600..7200 => "an hour ago".into(),
        7200..86_400 => format!("{} hours ago", secs / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_lose_the_version_even_when_cut_off() {
        for raw in ["Home - (v361.7)", "Home - (v36", "Home - (v", "Home - (", "Home -", "Home (v358.24)"] {
            assert_eq!(clean_name(raw), "Home", "{raw}");
        }
        assert_eq!(clean_name("Home (vanilla)"), "Home (vanilla)");
        assert_eq!(clean_name("Home [x5] (PvE)"), "Home [x5] (PvE)");
    }

    #[test]
    fn summaries_start_with_what_the_mod_does() {
        assert_eq!(clean_summary("1404697612 Like a [b]SpyGlass[/b]"), "Like a SpyGlass");
        assert_eq!(clean_summary("MOD ID: 1967741708 This mod"), "This mod");
        assert_eq!(clean_summary("ModID:2016338122 Colours http://x.y"), "Colours");
        assert_eq!(clean_summary("Mod that adds [1] torch"), "Mod that adds [1] torch");
    }
}
