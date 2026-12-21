//! The "what just changed" card `openark reload` puts on Jon's HUD after a landed change goes live
//! in his game or on his map: which side changed (client or server), which feature, the commit's
//! one-line `Users see:` description, and whether it is live. The payload
//! (`ark-render/src/reload_notice.rs`) reads `Win64/ark-payload/reload-notice.json` into a
//! [`NoticeView`] and calls [`draw`]; `openark mod ui reload-notice` renders the same view offline.

use crate::color::{Color, palette};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::widgets::{draw_ark_divider, draw_ark_panel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Client,
    Server,
}

impl Side {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "client" => Some(Self::Client),
            "server" => Some(Self::Server),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Client => "YOUR GAME",
            Self::Server => "SERVER",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    Waiting,
    Live,
    Failed,
}

impl ItemState {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "waiting" => Some(Self::Waiting),
            "live" => Some(Self::Live),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NoticeItem {
    pub side: Side,
    pub feature: String,
    pub what: String,
    pub state: ItemState,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NoticeView {
    pub items: Vec<NoticeItem>,
    /// 0..1 fade (see [`alpha_at`]).
    pub alpha: f32,
}

/// Rows the card shows; more items collapse into a "+N more" line.
pub const MAX_ROWS: usize = 4;
/// How long a finished notice stays up, then fades over [`FADE_S`].
pub const SHOW_S: f32 = 12.0;
/// A notice still waiting on its reload stays this long (the build can take minutes; it should not sit on screen).
pub const WAITING_SHOW_S: f32 = 6.0;
pub const FADE_S: f32 = 0.8;
const FADE_IN_S: f32 = 0.25;

/// Card title: what happened as a whole.
pub fn title(items: &[NoticeItem]) -> &'static str {
    if items.iter().any(|i| i.state == ItemState::Waiting) {
        "UPDATING"
    } else if items.iter().any(|i| i.state == ItemState::Failed) {
        if items.iter().any(|i| i.state == ItemState::Live) { "UPDATE PARTLY LIVE" } else { "UPDATE FAILED" }
    } else {
        "UPDATE LIVE"
    }
}

/// Opacity `secs` after the card first showed; 0 once it is done.
pub fn alpha_at(items: &[NoticeItem], secs: f32) -> f32 {
    let hold = if items.iter().any(|i| i.state == ItemState::Waiting) { WAITING_SHOW_S } else { SHOW_S };
    if secs < 0.0 || secs >= hold + FADE_S {
        return 0.0;
    }
    let fade_in = (secs / FADE_IN_S).min(1.0);
    let fade_out = if secs > hold { 1.0 - (secs - hold) / FADE_S } else { 1.0 };
    (fade_in * fade_out).clamp(0.0, 1.0)
}

/// Card `(x, y, w, scale)`: top right, under the stock HUD's top-right status line (1080p reference scale).
pub fn layout(clip_x: f32, clip_y: f32) -> (f32, f32, f32, f32) {
    let scale = (clip_y / 1080.0).clamp(0.6, 2.0);
    let w = (640.0 * scale).min(clip_x - 32.0);
    (clip_x - w - 24.0 * scale, 56.0 * scale, w, scale)
}

fn state_chip(state: ItemState) -> (&'static str, Color) {
    match state {
        ItemState::Live => ("LIVE", palette::ARK_STATUS_GOOD),
        ItemState::Failed => ("FAILED", Color::hex(0xFF6A5C, 1.0)),
        ItemState::Waiting => ("...", palette::ARK_MUTED_TEXT),
    }
}

/// Shortens `text` with "..." so it fits `max_w` at this font and scale.
fn fit(list: &DrawList, text: &str, font: FontKind, scale: f32, max_w: f32) -> String {
    if list.measure_text(text, font, scale).0 <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect::<String>() + "...";
        if list.measure_text(&s, font, scale).0 <= max_w { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "..."
}

pub fn draw(view: &NoticeView, list: &mut DrawList) {
    if view.alpha <= 0.0 || view.items.is_empty() {
        return;
    }
    let a = view.alpha;
    let (x, y, w, s) = layout(list.clip_x, list.clip_y);
    let shown = view.items.len().min(MAX_ROWS);
    let more = view.items.len() - shown;
    let row_h = 56.0 * s;
    let head_h = 40.0 * s;
    let h = head_h + shown as f32 * row_h + if more > 0 { 24.0 * s } else { 0.0 } + 12.0 * s;
    draw_ark_panel(list, x, y, w, h, 0.92 * a, true);

    let ttl = title(&view.items);
    let ttl_color = match ttl {
        "UPDATE LIVE" => palette::ARK_HEADER_TEXT,
        "UPDATING" => palette::ARK_MUTED_TEXT,
        "UPDATE PARTLY LIVE" => Color::hex(0xFFC870, 1.0),
        _ => Color::hex(0xFF9A8C, 1.0),
    };
    list.draw_styled_text(x + 16.0 * s, y + 21.0 * s, ttl, TextStyle::HeaderGoBold, FontKind::Small, 0.95 * s, ttl_color.with_alpha(a), TextAlign::Left, true);
    list.draw_styled_text(x + w - 16.0 * s, y + 21.0 * s, "OpenARK", TextStyle::HudShadowed, FontKind::Small, 0.75 * s, palette::ARK_MUTED_TEXT.with_alpha(0.8 * a), TextAlign::Right, true);
    draw_ark_divider(list, x + 12.0 * s, y + head_h - 2.0 * s, w - 24.0 * s);

    for (i, item) in view.items.iter().take(shown).enumerate() {
        let ry = y + head_h + i as f32 * row_h;
        let side_c = match item.side {
            Side::Client => Color::hex(0x80E7FF, 1.0),
            Side::Server => Color::hex(0xFFC870, 1.0),
        };
        // Side badge: a tinted pill so client and server read apart at a glance.
        let bw = 96.0 * s;
        list.fill_rect(x + 14.0 * s, ry + 10.0 * s, bw, 20.0 * s, side_c.with_alpha(0.16 * a));
        list.stroke_rect(x + 14.0 * s, ry + 10.0 * s, bw, 20.0 * s, 1.0, side_c.with_alpha(0.75 * a));
        list.draw_styled_text(x + 14.0 * s + bw * 0.5, ry + 17.0 * s, item.side.label(), TextStyle::UiSemiBold, FontKind::Small, 0.7 * s, side_c.with_alpha(a), TextAlign::Center, false);

        let (chip, chip_c) = state_chip(item.state);
        list.draw_styled_text(x + w - 16.0 * s, ry + 20.0 * s, chip, TextStyle::UiSemiBold, FontKind::Small, 0.85 * s, chip_c.with_alpha(a), TextAlign::Right, true);

        let fx = x + 14.0 * s + bw + 12.0 * s;
        let feature = item.feature.to_uppercase();
        list.draw_styled_text(fx, ry + 20.0 * s, &feature, TextStyle::UiSemiBold, FontKind::Small, 0.85 * s, palette::ARK_HEADER_TEXT.with_alpha(a), TextAlign::Left, true);
        let what_w = w - (fx - x) - 16.0 * s;
        let what = fit(list, &item.what, FontKind::Small, 0.82 * s, what_w);
        list.draw_styled_text(fx, ry + 42.0 * s, &what, TextStyle::HudShadowed, FontKind::Small, 0.82 * s, palette::ARK_UI_TEXT.with_alpha(a), TextAlign::Left, true);
    }
    if more > 0 {
        let my = y + head_h + shown as f32 * row_h + 10.0 * s;
        let line = format!("+{more} more change{}", if more == 1 { "" } else { "s" });
        list.draw_styled_text(x + 16.0 * s, my, &line, TextStyle::HudShadowed, FontKind::Small, 0.7 * s, palette::ARK_MUTED_TEXT.with_alpha(a), TextAlign::Left, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(side: Side, state: ItemState) -> NoticeItem {
        NoticeItem { side, feature: "map".into(), what: "Right-click a tame's pin and pick Teleport to me".into(), state }
    }

    #[test]
    fn title_says_what_happened_as_a_whole() {
        assert_eq!(title(&[item(Side::Client, ItemState::Live), item(Side::Server, ItemState::Live)]), "UPDATE LIVE");
        assert_eq!(title(&[item(Side::Client, ItemState::Live), item(Side::Server, ItemState::Failed)]), "UPDATE PARTLY LIVE");
        assert_eq!(title(&[item(Side::Server, ItemState::Failed)]), "UPDATE FAILED");
        assert_eq!(title(&[item(Side::Client, ItemState::Waiting)]), "UPDATING");
    }

    #[test]
    fn card_fades_in_holds_and_goes_away() {
        let live = [item(Side::Client, ItemState::Live)];
        assert!(alpha_at(&live, 0.0) < 0.05);
        assert_eq!(alpha_at(&live, 1.0), 1.0);
        assert_eq!(alpha_at(&live, SHOW_S - 0.1), 1.0);
        assert!(alpha_at(&live, SHOW_S + FADE_S * 0.5) < 0.6);
        assert_eq!(alpha_at(&live, SHOW_S + FADE_S), 0.0);
        // A notice still waiting on its build leaves the screen sooner.
        assert_eq!(alpha_at(&[item(Side::Client, ItemState::Waiting)], WAITING_SHOW_S + FADE_S), 0.0);
    }

    #[test]
    fn long_lists_collapse_and_long_text_fits_the_card() {
        let mut list = DrawList::new(1920.0, 1080.0);
        let mut items: Vec<NoticeItem> = (0..7).map(|_| item(Side::Client, ItemState::Live)).collect();
        items[0].what = "x".repeat(400);
        draw(&NoticeView { items, alpha: 1.0 }, &mut list);
        assert!(!list.cmds.is_empty());
        let mut empty = DrawList::new(1920.0, 1080.0);
        draw(&NoticeView { items: vec![item(Side::Server, ItemState::Live)], alpha: 0.0 }, &mut empty);
        assert!(empty.cmds.is_empty(), "a faded-out card draws nothing");
    }
}
