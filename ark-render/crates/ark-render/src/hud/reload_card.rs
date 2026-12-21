//! Draws the "what changed" card `openark reload` writes (`<Win64>/ark-payload/reload-notice.json`, tools/reload.ts):
//! top-right on the HUD from the moment the notice appears, held while a side is still on its way, gone 15 s after
//! the last line settles (ark-ui `reload_card`). A notice the player has seen to the end is remembered in
//! `reload-notice.seen`, so it does not come back on the next launch; one staged while ARK was closed shows on it.
//!
//! Game thread only (the `AShooterHUD::DrawHUD` hook): one `stat` a second, a read only when the file changed.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::reload_card::{self, Card, Line, LineState};
use serde::Deserialize;

use super::canvas::CanvasCtx;

const NOTICE: &str = "reload-notice.json";
const SEEN: &str = "reload-notice.seen";
const POLL_MS: u128 = 1_000;

#[derive(Debug, Deserialize)]
pub(crate) struct NoticeFile {
    pub id: String,
    #[serde(default)]
    pub items: Vec<NoticeItem>,
    #[serde(default)]
    pub more: u32,
}

#[derive(Debug, Deserialize)]
pub(crate) struct NoticeItem {
    pub what: String,
    #[serde(default)]
    pub state: String,
}

/// The card a notice file's text describes (None: not a notice, or nothing on it).
pub(crate) fn card_from_json(text: &str) -> Option<(String, Card)> {
    let n: NoticeFile = serde_json::from_str(text).ok()?;
    let lines: Vec<Line> = n.items.into_iter().filter(|i| !i.what.trim().is_empty()).map(|i| Line { what: i.what, state: LineState::parse(&i.state) }).collect();
    if lines.is_empty() {
        return None;
    }
    Some((n.id, Card { lines, more: n.more }))
}

/// What the card does when a notice is read: `seen` is the id last shown to the end.
#[derive(Debug, PartialEq)]
pub(crate) enum Show {
    /// Already shown to the end, nothing new on it.
    Skip,
    /// A new notice: appears now.
    New,
    /// The one on screen changed (a side went live or failed): stays up, no fade-in again.
    Update,
}

pub(crate) fn on_read(current: Option<&str>, seen: Option<&str>, id: &str, waiting: bool) -> Show {
    if current == Some(id) {
        return Show::Update;
    }
    if seen == Some(id) && !waiting {
        return Show::Skip;
    }
    Show::New
}

struct Shown {
    id: String,
    card: Card,
    since: Instant,
    settled: Option<Instant>,
}

#[derive(Default)]
struct State {
    polled: Option<Instant>,
    mtime: Option<SystemTime>,
    shown: Option<Shown>,
    done: bool,
}

static STATE: Mutex<State> = Mutex::new(State { polled: None, mtime: None, shown: None, done: false });

fn dir() -> PathBuf {
    crate::exe_dir().join("ark-payload")
}

fn read_seen(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(SEEN)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn poll(st: &mut State, now: Instant) {
    if st.polled.is_some_and(|p| now.duration_since(p).as_millis() < POLL_MS) {
        return;
    }
    st.polled = Some(now);
    let dir = dir();
    let path = dir.join(NOTICE);
    let Ok(mtime) = std::fs::metadata(&path).and_then(|m| m.modified()) else { return };
    if st.mtime == Some(mtime) {
        return;
    }
    st.mtime = Some(mtime);
    let Some((id, card)) = std::fs::read_to_string(&path).ok().as_deref().and_then(card_from_json) else { return };
    let waiting = card.waiting();
    match on_read(st.shown.as_ref().map(|s| s.id.as_str()), read_seen(&dir).as_deref(), &id, waiting) {
        Show::Skip => {}
        Show::New => {
            crate::log(&format!("reload card: showing {id} ({} line(s), +{} more)", card.lines.len(), card.more));
            st.shown = Some(Shown { id, card, since: now, settled: (!waiting).then_some(now) });
            st.done = false;
        }
        Show::Update => {
            if let Some(s) = st.shown.as_mut() {
                s.settled = if waiting { None } else { s.settled.or(Some(now)) };
                s.card = card;
                st.done = false;
            }
        }
    }
}

/// Called every HUD frame: reads the notice when it changed and draws the card while it is up.
pub fn draw_on_hud(ctx: &CanvasCtx) {
    let Ok(mut st) = STATE.lock() else { return };
    let now = Instant::now();
    poll(&mut st, now);
    let Some(s) = st.shown.as_ref() else { return };
    let ms = |t: Instant| now.duration_since(t).as_millis() as u64;
    let a = reload_card::alpha(ms(s.since), s.settled.map(ms));
    if a <= 0.0 {
        if !st.done {
            // Seen to the end: the next launch does not show it again.
            let _ = std::fs::write(dir().join(SEEN), &s.id);
            st.done = true;
        }
        return;
    }
    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
    let scale = (ctx.clip_y / 1080.0).clamp(0.75, 2.0);
    let (w, _) = reload_card::size(&list, &s.card, scale);
    let (x, y) = reload_card::place(&list, w, scale);
    reload_card::draw(&mut list, &s.card, x, y, a, scale);
    ctx.submit_draw_list(&list);
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTICE_JSON: &str = r#"{"id":"2026-12-21T15-00-00-000Z","at":"2026-12-21T15:00:00.000Z","items":[
        {"side":"client","feature":"phone","what":"Up arrow opens a phone listing their tames","sha":"0469429d","state":"live"},
        {"side":"server","feature":"crafting","what":"craft all makes every craft","sha":"1d3136cb","state":"waiting"}],"more":16}"#;

    #[test]
    fn reads_the_notice_tools_reload_writes() {
        let (id, card) = card_from_json(NOTICE_JSON).unwrap();
        assert_eq!(id, "2026-12-21T15-00-00-000Z");
        assert_eq!(card.lines.len(), 2);
        assert_eq!(card.lines[0].state, LineState::Live);
        assert_eq!(card.lines[1].state, LineState::Waiting);
        assert_eq!(card.more, 16);
        assert!(card.waiting());
        // An older notice (no `more`) still reads; an empty or broken one draws nothing.
        assert!(card_from_json(r#"{"id":"a","at":"t","items":[{"side":"client","feature":"x","what":"y","sha":"s","state":"live"}]}"#).is_some());
        assert!(card_from_json(r#"{"id":"a","at":"t","items":[]}"#).is_none());
        assert!(card_from_json("{not json").is_none());
    }

    #[test]
    fn a_notice_seen_to_the_end_is_not_shown_again_but_a_new_or_changed_one_is() {
        assert_eq!(on_read(None, Some("r1"), "r1", false), Show::Skip);
        assert_eq!(on_read(None, Some("r1"), "r2", false), Show::New);
        assert_eq!(on_read(None, None, "r1", false), Show::New);
        // Seen, but a side is still on its way: show it.
        assert_eq!(on_read(None, Some("r1"), "r1", true), Show::New);
        // The one on screen moved from waiting to live.
        assert_eq!(on_read(Some("r1"), None, "r1", false), Show::Update);
    }
}
