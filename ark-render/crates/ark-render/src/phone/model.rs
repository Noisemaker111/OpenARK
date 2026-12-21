//! The phone's state, pure so the rules are tested: what each key does, when the "calling" moment
//! ends, which tames the tracker can reach, and what the screen says.

use crate::map::tames::MapTame;

/// The "calling…" moment lasts at least this long, even when the server answers sooner.
pub const CALL_MS: u64 = 1_600;
/// No answer from the server in this long: the phone says there is no signal.
pub const NO_SIGNAL_MS: u64 = 6_000;
/// A result stays on the phone this long, then the phone goes away.
pub const RESULT_MS: u64 = 2_600;
/// A Tracker reaches tames within this distance of itself (livemods `TRACKER_RANGE_UU`, 100 m).
pub const TRACKER_RANGE_UU: f32 = 10_000.0;
/// Rows the menu shows at once.
pub const VISIBLE_ROWS: usize = 7;


pub const VK_BACK: usize = 0x08;
pub const VK_RETURN: usize = 0x0D;
pub const VK_ESCAPE: usize = 0x1B;
pub const VK_SPACE: usize = 0x20;
pub const VK_UP: usize = 0x26;
pub const VK_DOWN: usize = 0x28;

/// The best tracker the tribe has with power, as the server reports it (`phone_res state|...`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    None,
    Unpowered,
    Radar,
    Tek,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub tier: Tier,
    /// When (phone clock, ms) the next call is allowed.
    pub ready_at_ms: u64,
    /// Powered Trackers (radar tier) and where they stand.
    pub radars: Vec<[f32; 3]>,
}

/// Parses `state|<tier>|<cooldown s>|<x,y,z;...>` (the `phone_res` argument).
pub fn parse_state(arg: &str, now_ms: u64) -> Option<Signal> {
    let mut it = arg.split('|');
    if it.next()? != "state" {
        return None;
    }
    let tier = match it.next()? {
        "none" => Tier::None,
        "unpowered" => Tier::Unpowered,
        "radar" => Tier::Radar,
        "tek" => Tier::Tek,
        _ => return None,
    };
    let cool_s: u64 = it.next()?.trim().parse().ok()?;
    let radars = it
        .next()
        .unwrap_or("")
        .split(';')
        .filter(|s| !s.is_empty())
        .filter_map(|p| {
            let v: Vec<f32> = p.split(',').filter_map(|c| c.trim().parse().ok()).collect();
            (v.len() == 3).then(|| [v[0], v[1], v[2]])
        })
        .collect();
    Some(Signal { tier, ready_at_ms: now_ms + cool_s * 1000, radars })
}

/// Whether the tribe's trackers reach a tame standing at `at` (the server checks again).
pub fn reachable(sig: &Signal, at: [f32; 3]) -> bool {
    match sig.tier {
        Tier::Tek => true,
        Tier::Radar => sig.radars.iter().any(|r| {
            let d2: f32 = r.iter().zip(at.iter()).map(|(a, b)| (a - b) * (a - b)).sum();
            d2 <= TRACKER_RANGE_UU * TRACKER_RANGE_UU
        }),
        Tier::None | Tier::Unpowered => false,
    }
}

/// One contact in the phone's list.
#[derive(Clone, Debug, PartialEq)]
pub struct Contact {
    pub id: u64,
    pub name: String,
    /// `Lvl 150 Rex`
    pub detail: String,
    pub reachable: bool,
}

/// The tribe's tames as contacts: the ones the tracker reaches first, each group by name.
pub fn contacts(tames: &[MapTame], sig: &Signal) -> Vec<Contact> {
    let mut out: Vec<Contact> = tames
        .iter()
        .map(|t| Contact {
            id: t.id,
            name: t.display_name().to_string(),
            detail: format!("Lvl {} {}", t.level, t.species_name),
            reachable: reachable(sig, t.world),
        })
        .collect();
    out.sort_by(|a, b| b.reachable.cmp(&a.reachable).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then(a.id.cmp(&b.id)));
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    Closed,
    /// Ringing the tracker; `signal` arrives from the server meanwhile.
    Calling { since_ms: u64 },
    Menu,
    /// A call went out for `name`; waiting for the server.
    Sending { since_ms: u64, name: String },
    Done { since_ms: u64, ok: bool, text: String },
}

/// What the wiring must do after a key or a tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    /// Ask the server for the tracker state (`arkmods phonestate`).
    AskState,
    /// Call this tame (`arkmods phonesummon <id>`).
    Summon(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Phone {
    pub stage: Stage,
    pub signal: Option<Signal>,
    pub contacts: Vec<Contact>,
    pub selected: usize,
    pub scroll: usize,
    /// Keys whose DOWN the phone took: their UP is taken too, even after it closed.
    held: Vec<usize>,
}

impl Default for Phone {
    fn default() -> Self {
        Self::new()
    }
}

impl Phone {
    pub const fn new() -> Self {
        Self { stage: Stage::Closed, signal: None, contacts: Vec::new(), selected: 0, scroll: 0, held: Vec::new() }
    }

    /// Forgets keys waiting for their UP (the agent pipe presses none).
    pub fn release_keys(&mut self) {
        self.held.clear();
    }

    pub fn is_open(&self) -> bool {
        self.stage != Stage::Closed
    }

    pub fn open(&mut self, now_ms: u64) -> Effect {
        let held = std::mem::take(&mut self.held);
        *self = Self { stage: Stage::Calling { since_ms: now_ms }, held, ..Self::default() };
        Effect::AskState
    }

    pub fn close(&mut self) {
        let held = std::mem::take(&mut self.held);
        *self = Self { held, ..Self::default() };
    }

    /// Seconds until the next call (0: ready).
    pub fn cooldown_s(&self, now_ms: u64) -> u64 {
        self.signal.as_ref().map_or(0, |s| s.ready_at_ms.saturating_sub(now_ms).div_ceil(1000))
    }

    /// Why nothing can be called right now, in plain words, or None.
    pub fn blocked(&self, now_ms: u64) -> Option<String> {
        let sig = self.signal.as_ref()?;
        match sig.tier {
            Tier::None => return Some("No tracker at your base. Build and power a Generator (Tracker) or a Tek Transmitter (Tek Tracker).".into()),
            Tier::Unpowered => return Some("Your tracker has no power.".into()),
            _ => {}
        }
        let s = self.cooldown_s(now_ms);
        (s > 0).then(|| format!("Tracker recharging: {}:{:02}", s / 60, s % 60))
    }

    /// The server's tracker state arrived (`phone_res state|...`).
    pub fn on_state(&mut self, sig: Signal, tames: &[MapTame]) {
        self.contacts = contacts(tames, &sig);
        self.signal = Some(sig);
        self.selected = 0;
        self.scroll = 0;
    }

    /// The server's answer to a call (`phone_res ok|<name>|<cooldown s>` or `err|<code>`).
    pub fn on_result(&mut self, arg: &str, now_ms: u64) {
        let mut it = arg.splitn(3, '|');
        let (status, detail, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
        let ok = status == "ok";
        let text = if ok {
            if let (Some(sig), Ok(s)) = (self.signal.as_mut(), rest.trim().parse::<u64>()) {
                sig.ready_at_ms = now_ms + s * 1000;
            }
            format!("{} is on the way", if detail.is_empty() { "Your tame" } else { detail })
        } else {
            if let (Some(sig), Some(s)) = (self.signal.as_mut(), detail.strip_prefix("cooldown:").and_then(|s| s.parse::<u64>().ok())) {
                sig.ready_at_ms = now_ms + s * 1000;
            }
            format!("Call failed: {}", error_text(detail))
        };
        self.stage = Stage::Done { since_ms: now_ms, ok, text };
    }

    /// Advances timers; returns true when the phone just closed by itself.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        match self.stage {
            Stage::Calling { since_ms } if self.signal.is_some() && now_ms >= since_ms + CALL_MS => self.stage = Stage::Menu,
            Stage::Calling { since_ms } if now_ms >= since_ms + NO_SIGNAL_MS => {
                self.stage = Stage::Done { since_ms: now_ms, ok: false, text: "No signal: this server has no tame calls.".into() };
            }
            Stage::Sending { since_ms, .. } if now_ms >= since_ms + NO_SIGNAL_MS => {
                self.stage = Stage::Done { since_ms: now_ms, ok: false, text: "No answer from the tracker.".into() };
            }
            Stage::Done { since_ms, .. } if now_ms >= since_ms + RESULT_MS => {
                self.close();
                return true;
            }
            _ => {}
        }
        false
    }

    fn move_selection(&mut self, delta: isize) {
        if self.contacts.is_empty() {
            return;
        }
        let n = self.contacts.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + VISIBLE_ROWS {
            self.scroll = self.selected + 1 - VISIBLE_ROWS;
        }
    }

    /// Calls the selected contact if it can be called now.
    pub fn pick(&mut self, now_ms: u64) -> Effect {
        if self.stage != Stage::Menu || self.blocked(now_ms).is_some() {
            return Effect::None;
        }
        let Some(c) = self.contacts.get(self.selected) else { return Effect::None };
        if !c.reachable {
            self.stage = Stage::Done { since_ms: now_ms, ok: false, text: format!("{} is out of your Tracker's 100 m range.", c.name) };
            return Effect::None;
        }
        self.stage = Stage::Sending { since_ms: now_ms, name: c.name.clone() };
        Effect::Summon(c.id)
    }

    pub fn select(&mut self, index: usize) {
        if index < self.contacts.len() {
            self.move_selection(index as isize - self.selected as isize);
        }
    }

    /// One key DOWN or UP. Returns (swallow from ARK, effect). `can_open`: in the world, nothing
    /// else has the keyboard (chat, inventory, map, a menu).
    pub fn on_key(&mut self, down: bool, vk: usize, can_open: bool, now_ms: u64) -> (bool, Effect) {
        if !down {
            if let Some(i) = self.held.iter().position(|&k| k == vk) {
                self.held.swap_remove(i);
                return (true, Effect::None);
            }
            return (false, Effect::None);
        }
        let take = |s: &mut Self| {
            if !s.held.contains(&vk) {
                s.held.push(vk);
            }
        };
        if !self.is_open() {
            if vk == VK_UP && can_open {
                take(self);
                return (true, self.open(now_ms));
            }
            return (false, Effect::None);
        }
        let effect = match vk {
            VK_ESCAPE | VK_BACK => {
                self.close();
                Effect::None
            }
            VK_UP if self.stage == Stage::Menu => {
                self.move_selection(-1);
                Effect::None
            }
            VK_DOWN if self.stage == Stage::Menu => {
                self.move_selection(1);
                Effect::None
            }
            VK_RETURN | VK_SPACE => self.pick(now_ms),
            k @ 0x31..=0x39 if self.stage == Stage::Menu => {
                self.select(self.scroll + (k - 0x31));
                self.pick(now_ms)
            }
            VK_UP | VK_DOWN => Effect::None,
            // Any other key (movement, chat, inventory...) goes to ARK as usual.
            _ => return (false, Effect::None),
        };
        take(self);
        (true, effect)
    }
}

/// Plain words for a `phone_res err|<code>` (codes from livemods `SummonError::code`).
pub fn error_text(code: &str) -> String {
    if let Some(s) = code.strip_prefix("cooldown:").and_then(|s| s.parse::<u64>().ok()) {
        return format!("tracker recharging ({}:{:02})", s / 60, s % 60);
    }
    match code {
        "sender_dead" => "you're dead",
        "not_found" => "it's gone (dead, cryo'd or on another map)",
        "not_yours" => "it isn't your tribe's",
        "ridden" => "someone is riding it",
        "carried" => "it's carrying or being carried",
        "no_room" => "no open ground within 100 m of you",
        "no_tracker" => "no tracker at your base",
        "unpowered" => "your tracker has no power",
        "out_of_range" => "it's more than 100 m from your Tracker",
        other => other,
    }
    .to_string()
}
