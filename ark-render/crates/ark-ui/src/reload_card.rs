//! The "what changed" card: after `openark reload` puts landed changes into the game and the maps, the six that matter
//! most to players, each live (green), arriving (amber: its side is still reloading) or failed (red), and how many more changed. `tools/reload.ts` picks the
//! lines and writes `<Win64>/ark-payload/reload-notice.json`; the payload (`hud/reload_card.rs`) reads it into a
//! `Card` and calls `draw` top-right on the HUD. `openark mod ui reload-card` renders it.

use crate::color::{Color, palette};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::widgets::{draw_ark_divider, draw_ark_tooltip_frame};

/// Lines the card holds (`CARD_LINES` in tools/reload.ts writes no more).
pub const MAX_LINES: usize = 6;
/// Rows one line may wrap onto (`WHAT_MAX` in tools/reload.ts keeps a line within two).
pub const ROWS_PER_LINE: usize = 2;
/// How long the card stays once nothing on it is still on its way, then how long it fades.
pub const SHOW_MS: u64 = 15_000;
pub const FADE_MS: u64 = 1_200;
/// Fade-in when it appears.
pub const APPEAR_MS: u64 = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineState {
    Live,
    /// Its side has not gone live yet (the maps reload after the game).
    Waiting,
    Failed,
}

impl LineState {
    /// The notice file's `state` ("live", "waiting", "failed"); anything else reads as waiting.
    pub fn parse(s: &str) -> Self {
        match s {
            "live" => Self::Live,
            "failed" => Self::Failed,
            _ => Self::Waiting,
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Live => palette::ARK_STATUS_GOOD,
            Self::Waiting => Color::hex(0xF2B84B, 1.0),
            Self::Failed => Color::hex(0xFF5A5A, 1.0),
        }
    }

    /// The word after a line that is not live yet.
    fn tag(self) -> Option<&'static str> {
        match self {
            Self::Live => None,
            Self::Waiting => Some("ARRIVING"),
            Self::Failed => Some("FAILED"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub what: String,
    pub state: LineState,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// At most `MAX_LINES` are drawn.
    pub lines: Vec<Line>,
    /// Changes that did not fit.
    pub more: u32,
}

impl Card {
    pub fn waiting(&self) -> bool {
        self.lines.iter().any(|l| l.state == LineState::Waiting)
    }
}

/// Opacity `age_ms` after the card (re)appeared, or after its last line stopped waiting: in over `APPEAR_MS`, held
/// while anything is on its way and for `SHOW_MS` after, then out over `FADE_MS`. 0 means not drawn.
pub fn alpha(since_shown_ms: u64, since_settled_ms: Option<u64>) -> f32 {
    let appear = (since_shown_ms as f32 / APPEAR_MS as f32).clamp(0.0, 1.0);
    let Some(settled) = since_settled_ms else { return appear };
    if settled <= SHOW_MS {
        return appear;
    }
    let out = 1.0 - (settled - SHOW_MS) as f32 / FADE_MS as f32;
    (appear * out).clamp(0.0, 1.0)
}

struct Metrics {
    s: f32,
    w: f32,
    pad: f32,
    text_scale: f32,
    row_h: f32,
    header_h: f32,
    gap: f32,
}

impl Metrics {
    fn new(list: &DrawList, scale: f32) -> Self {
        let s = scale;
        let w = (470.0 * s).min((list.clip_x * 0.46).max(240.0));
        Self { s, w, pad: 14.0 * s, text_scale: 0.80 * s, row_h: 15.0 * s, header_h: 34.0 * s, gap: 6.0 * s }
    }

    fn text_x(&self) -> f32 {
        self.pad + 14.0 * self.s
    }

    /// Text width: the estimate runs short of real glyphs by a few percent, so keep a margin.
    fn text_w(&self) -> f32 {
        (self.w - self.text_x() - self.pad) * 0.93
    }

    const TAG_SCALE: f32 = 0.66;
}

/// `text` broken at spaces into rows no wider than `max_w`, at most `rows` (the last one ends in "..." when cut).
pub fn wrap(list: &DrawList, text: &str, max_w: f32, font: FontKind, scale: f32, rows: usize) -> Vec<String> {
    let fits = |s: &str| list.measure_text(s, font, scale).0 <= max_w;
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut words = text.split_whitespace().peekable();
    while let Some(word) = words.next() {
        let next = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if fits(&next) || cur.is_empty() {
            cur = next;
            continue;
        }
        out.push(std::mem::take(&mut cur));
        cur = word.to_string();
        if out.len() == rows {
            break;
        }
    }
    let cut = out.len() == rows;
    if !cur.is_empty() && !cut {
        out.push(cur);
    }
    let rest = cut || words.peek().is_some();
    if rest && let Some(last) = out.last_mut() {
        while !last.is_empty() && !fits(&format!("{last}...")) {
            last.pop();
        }
        *last = format!("{}...", last.trim_end());
    }
    out.truncate(rows);
    out
}

/// Width a line's state tag takes at the right edge (0 when live).
fn tag_w(list: &DrawList, state: LineState, m: &Metrics) -> f32 {
    state.tag().map_or(0.0, |t| list.measure_text(t, FontKind::Small, Metrics::TAG_SCALE * m.s).0 + 10.0 * m.s)
}

/// Each drawn line's rows, in order (a line with a state tag wraps narrower to leave the tag its room).
fn rows(list: &DrawList, card: &Card, m: &Metrics) -> Vec<(LineState, Vec<String>)> {
    card.lines
        .iter()
        .take(MAX_LINES)
        .map(|l| (l.state, wrap(list, &l.what, m.text_w() - tag_w(list, l.state, m), FontKind::Small, m.text_scale, ROWS_PER_LINE)))
        .collect()
}

/// Width and height of the card at `scale`.
pub fn size(list: &DrawList, card: &Card, scale: f32) -> (f32, f32) {
    let m = Metrics::new(list, scale);
    let body: f32 = rows(list, card, &m).iter().map(|(_, r)| r.len() as f32 * m.row_h + m.gap).sum();
    let footer = if card.more > 0 { m.row_h + m.gap } else { 0.0 };
    (m.w, m.header_h + body + footer + m.pad)
}

/// Where it sits: top-right, under the update toast.
pub fn place(list: &DrawList, w: f32, scale: f32) -> (f32, f32) {
    ((list.clip_x - w - 24.0 * scale).max(8.0), 54.0 * scale)
}

/// Draws `card` with its top-left at (`x`, `y`) at opacity `alpha`.
pub fn draw(list: &mut DrawList, card: &Card, x: f32, y: f32, alpha: f32, scale: f32) {
    if alpha <= 0.01 || card.lines.is_empty() {
        return;
    }
    let m = Metrics::new(list, scale);
    let (w, h) = size(list, card, scale);
    let s = m.s;
    let start = list.cmds.len();

    draw_ark_tooltip_frame(list, x, y, w, h);
    let title_y = y + 17.0 * s;
    list.draw_styled_text(x + m.pad, title_y, "OPENARK UPDATED", TextStyle::HeaderGoBold, FontKind::Normal, 0.95 * s, palette::ARK_HEADER_TEXT, TextAlign::Left, true);
    let shown = card.lines.len().min(MAX_LINES) as u32;
    let count = format!("{} change{}", shown + card.more, if shown + card.more == 1 { "" } else { "s" });
    list.draw_styled_text(x + w - m.pad, title_y, &count, TextStyle::HudShadowed, FontKind::Small, 0.74 * s, palette::TEXT_MUTED, TextAlign::Right, true);
    draw_ark_divider(list, x + m.pad, y + m.header_h - 4.0 * s, w - m.pad * 2.0);

    let mut cy = y + m.header_h + 2.0 * s;
    for (state, lines) in rows(list, card, &m) {
        let col = state.color();
        let dot = 6.0 * s;
        list.fill_rect(x + m.pad + 1.0 * s, cy + m.row_h * 0.5 - dot * 0.5, dot, dot, col);
        let text_col = if state == LineState::Failed { col } else { palette::ARK_UI_TEXT };
        for (i, row) in lines.iter().enumerate() {
            list.draw_styled_text(x + m.text_x(), cy + m.row_h * (i as f32 + 0.5), row, TextStyle::HudShadowed, FontKind::Small, m.text_scale, text_col, TextAlign::Left, true);
        }
        if let Some(tag) = state.tag() {
            list.draw_styled_text(x + w - m.pad, cy + m.row_h * 0.5, tag, TextStyle::UiSemiBold, FontKind::Small, Metrics::TAG_SCALE * s, col, TextAlign::Right, true);
        }
        cy += lines.len() as f32 * m.row_h + m.gap;
    }
    if card.more > 0 {
        let more = format!("+ {} more change{}", card.more, if card.more == 1 { "" } else { "s" });
        list.draw_styled_text(x + m.text_x(), cy + m.row_h * 0.5, &more, TextStyle::HudShadowed, FontKind::Small, 0.74 * s, palette::TEXT_MUTED, TextAlign::Left, true);
    }
    list.fade_from(start, alpha);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(n: usize, more: u32) -> Card {
        Card {
            lines: (0..n).map(|i| Line { what: format!("Change {i} does a thing players will notice in play"), state: LineState::Live }).collect(),
            more,
        }
    }

    #[test]
    fn state_parses_the_notice_words() {
        assert_eq!(LineState::parse("live"), LineState::Live);
        assert_eq!(LineState::parse("failed"), LineState::Failed);
        assert_eq!(LineState::parse("waiting"), LineState::Waiting);
        assert_eq!(LineState::parse("??"), LineState::Waiting);
    }

    #[test]
    fn wrap_keeps_two_rows_and_ends_a_cut_line_in_dots() {
        let list = DrawList::new(1920.0, 1080.0);
        let long = "word ".repeat(80);
        let rows = wrap(&list, &long, 300.0, FontKind::Small, 0.8, 2);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].ends_with("..."));
        for r in &rows {
            assert!(list.measure_text(r, FontKind::Small, 0.8).0 <= 300.0, "{r}");
        }
        assert_eq!(wrap(&list, "short line", 300.0, FontKind::Small, 0.8, 2), vec!["short line".to_string()]);
    }

    #[test]
    fn draws_at_most_six_lines_and_grows_with_them() {
        let list = DrawList::new(1920.0, 1080.0);
        let (_, h3) = size(&list, &card(3, 0), 1.0);
        let (_, h6) = size(&list, &card(6, 0), 1.0);
        let (_, h9) = size(&list, &card(9, 0), 1.0);
        assert!(h6 > h3);
        assert_eq!(h6, h9, "lines past MAX_LINES are not drawn");
        let (_, h6more) = size(&list, &card(6, 16), 1.0);
        assert!(h6more > h6, "the +N more row");
    }

    #[test]
    fn stays_on_screen_top_right() {
        let list = DrawList::new(1280.0, 720.0);
        let (w, _) = size(&list, &card(6, 0), 1.0);
        let (x, y) = place(&list, w, 1.0);
        assert!(x >= 0.0 && x + w <= 1280.0 && y > 0.0);
    }

    #[test]
    fn holds_while_anything_is_on_its_way_then_fades() {
        assert_eq!(alpha(0, None), 0.0);
        assert_eq!(alpha(APPEAR_MS, None), 1.0);
        assert_eq!(alpha(10 * 60_000, None), 1.0, "a waiting line keeps it up");
        assert_eq!(alpha(60_000, Some(SHOW_MS)), 1.0);
        assert!(alpha(60_000, Some(SHOW_MS + FADE_MS / 2)) < 1.0);
        assert_eq!(alpha(60_000, Some(SHOW_MS + FADE_MS)), 0.0);
    }

    #[test]
    fn nothing_drawn_when_empty_or_faded() {
        let mut list = DrawList::new(1920.0, 1080.0);
        draw(&mut list, &card(0, 0), 10.0, 10.0, 1.0, 1.0);
        draw(&mut list, &card(3, 0), 10.0, 10.0, 0.0, 1.0);
        assert!(list.cmds.is_empty());
        draw(&mut list, &card(3, 2), 10.0, 10.0, 1.0, 1.0);
        assert!(!list.cmds.is_empty());
    }
}
