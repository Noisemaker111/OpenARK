//! Draws the phone in the lower right of the HUD: a handset that slides up, a "calling" screen
//! with pulsing rings, then the contact list of tames (the ones the tracker reaches first), the
//! tracker tier and the cooldown in its status bar.

use super::model::{Phone, Stage, Tier, VISIBLE_ROWS};
use crate::hud::canvas::{Color, FontKind};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};

const W: f32 = 270.0;
const H: f32 = 470.0;
const SLIDE_MS: f32 = 180.0;

const BODY: u32 = 0x15181D;
const BEZEL: u32 = 0x2A2F37;
const SCREEN_TOP: u32 = 0x0E2A3A;
const SCREEN_BOTTOM: u32 = 0x08141C;
const ACCENT: u32 = 0x45D6FF;
const TEXT: u32 = 0xE8F4FA;
const DIM: u32 = 0x7F95A3;
const GOOD: u32 = 0x6EE27A;
const BAD: u32 = 0xFF7A6B;

/// The canvas takes vertex colors as linear and the engine converts them to sRGB on output, so a hex
/// color meant for the screen is decoded first (a plain `Color::hex` dark grey shows as light grey).
fn c(hex: u32, a: f32) -> Color {
    let lin = |v: u32| ((v & 0xFF) as f32 / 255.0).powf(2.2);
    Color::rgba(lin(hex >> 16), lin(hex >> 8), lin(hex), a)
}

#[allow(clippy::too_many_arguments)]
fn text(l: &mut DrawList, x: f32, y: f32, s: &str, scale: f32, color: Color, align: TextAlign, style: TextStyle) {
    l.draw_styled_text(x, y, s, style, FontKind::Small, scale, color, align, true);
}

/// Splits `s` into lines that fit roughly `max_chars` characters (the screen is narrow).
fn wrap(s: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        if !cur.is_empty() && cur.len() + 1 + word.len() > max_chars {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `opened_ms`: when the phone came up (slide-in). `now_ms`: the phone clock.
pub fn draw_phone(l: &mut DrawList, p: &Phone, opened_ms: u64, now_ms: u64) {
    if !p.is_open() {
        return;
    }
    let t = ((now_ms.saturating_sub(opened_ms)) as f32 / SLIDE_MS).clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - t) * (1.0 - t);
    let x = l.clip_x - W - 48.0;
    let rest_y = l.clip_y - H - 64.0;
    let y = rest_y + (1.0 - ease) * (H + 80.0);

    // Handset: body, bezel, screen with a vertical gradient (two bands), earpiece and home bar.
    l.fill_rect(x - 4.0, y - 4.0, W + 8.0, H + 8.0, c(0x000000, 0.35));
    l.fill_rect(x, y, W, H, c(BODY, 0.97));
    l.stroke_rect(x, y, W, H, 2.0, c(BEZEL, 1.0));
    let (sx, sy, sw, sh) = (x + 12.0, y + 34.0, W - 24.0, H - 70.0);
    l.fill_rect(sx, sy, sw, sh * 0.5, c(SCREEN_TOP, 1.0));
    l.fill_rect(sx, sy + sh * 0.5, sw, sh * 0.5, c(SCREEN_BOTTOM, 1.0));
    l.fill_rect(x + W * 0.5 - 28.0, y + 15.0, 56.0, 5.0, c(BEZEL, 1.0));
    l.fill_rect(x + W * 0.5 - 40.0, y + H - 22.0, 80.0, 5.0, c(BEZEL, 1.0));

    // Status bar: tracker tier (signal bars) on the left, cooldown on the right.
    let (tier_label, bars, tier_col) = match p.signal.as_ref().map(|s| s.tier) {
        Some(Tier::Tek) => ("TEK TRACKER", 4, ACCENT),
        Some(Tier::Radar) => ("TRACKER 100 m", 3, ACCENT),
        Some(Tier::Unpowered) => ("NO POWER", 0, BAD),
        Some(Tier::None) => ("NO TRACKER", 0, BAD),
        None => ("SEARCHING", 1, DIM),
    };
    for i in 0..4 {
        let bh = 4.0 + i as f32 * 3.0;
        let col = if i < bars { c(tier_col, 1.0) } else { c(DIM, 0.35) };
        l.fill_rect(sx + 8.0 + i as f32 * 5.0, sy + 17.0 - bh, 3.0, bh, col);
    }
    text(l, sx + 32.0, sy + 11.0, tier_label, 0.62, c(tier_col, 1.0), TextAlign::Left, TextStyle::UiSemiBold);
    let cool = p.cooldown_s(now_ms);
    if cool > 0 {
        text(l, sx + sw - 8.0, sy + 11.0, &format!("{}:{:02}", cool / 60, cool % 60), 0.62, c(BAD, 1.0), TextAlign::Right, TextStyle::UiSemiBold);
    } else if p.signal.is_some() {
        text(l, sx + sw - 8.0, sy + 11.0, "READY", 0.62, c(GOOD, 1.0), TextAlign::Right, TextStyle::UiSemiBold);
    }
    l.fill_rect(sx, sy + 24.0, sw, 1.0, c(ACCENT, 0.25));

    let cx = sx + sw * 0.5;
    match &p.stage {
        Stage::Closed => {}
        Stage::Calling { since_ms } => {
            let elapsed = now_ms.saturating_sub(*since_ms) as f32;
            let cy = sy + sh * 0.42;
            for k in 0..3 {
                let phase = ((elapsed / 1100.0) + k as f32 / 3.0).fract();
                l.stroke_circle(cx, cy, 34.0 + phase * 60.0, 2.0, 40, c(ACCENT, (1.0 - phase) * 0.8));
            }
            l.fill_circle(cx, cy, 30.0, 32, c(ACCENT, 0.9));
            text(l, cx, cy, "T", 1.1, c(SCREEN_BOTTOM, 1.0), TextAlign::Center, TextStyle::HeaderGoBold);
            let dots = ".".repeat(1 + (elapsed / 400.0) as usize % 3);
            text(l, cx, cy + 110.0, &format!("Calling Tracker{dots}"), 0.85, c(TEXT, 1.0), TextAlign::Center, TextStyle::HeaderGoBold);
            text(l, cx, cy + 136.0, "your base", 0.62, c(DIM, 1.0), TextAlign::Center, TextStyle::UiSemiBold);
            // Red "hang up" button.
            l.fill_circle(cx, sy + sh - 44.0, 22.0, 28, c(0xE5484D, 1.0));
            text(l, cx, sy + sh - 44.0, "Esc", 0.55, c(TEXT, 1.0), TextAlign::Center, TextStyle::UiSemiBold);
        }
        Stage::Menu => {
            text(l, sx + 12.0, sy + 44.0, "CALL A TAME", 0.78, c(TEXT, 1.0), TextAlign::Left, TextStyle::HeaderGoBold);
            if let Some(why) = p.blocked(now_ms) {
                for (i, line) in wrap(&why, 30).iter().enumerate() {
                    text(l, sx + 12.0, sy + 66.0 + i as f32 * 18.0, line, 0.62, c(BAD, 1.0), TextAlign::Left, TextStyle::UiSemiBold);
                }
            }
            let reason_lines = p.blocked(now_ms).map_or(0, |w| wrap(&w, 30).len());
            let list_y = sy + 64.0 + reason_lines as f32 * 18.0;
            let row_h = 40.0;
            if p.contacts.is_empty() {
                text(l, cx, list_y + 60.0, "No tames on this map", 0.7, c(DIM, 1.0), TextAlign::Center, TextStyle::UiSemiBold);
            }
            let blocked = p.blocked(now_ms).is_some();
            for (row, contact) in p.contacts.iter().enumerate().skip(p.scroll).take(VISIBLE_ROWS) {
                let ry = list_y + (row - p.scroll) as f32 * row_h;
                // Rows stop above the key hints (a reason line or two pushes the list down).
                if ry + row_h > sy + sh - 44.0 {
                    break;
                }
                let selected = row == p.selected;
                if selected {
                    l.fill_rect(sx + 4.0, ry, sw - 8.0, row_h - 4.0, c(ACCENT, 0.22));
                    l.fill_rect(sx + 4.0, ry, 3.0, row_h - 4.0, c(ACCENT, 1.0));
                }
                let live = contact.reachable && !blocked;
                let name_col = if live { c(TEXT, 1.0) } else { c(DIM, 0.8) };
                let key = row - p.scroll + 1;
                text(l, sx + 16.0, ry + 11.0, &format!("{key}"), 0.58, c(DIM, 1.0), TextAlign::Left, TextStyle::UiSemiBold);
                text(l, sx + 32.0, ry + 11.0, &contact.name, 0.7, name_col, TextAlign::Left, TextStyle::UiSemiBold);
                let sub = if contact.reachable { contact.detail.clone() } else { format!("{}  ·  out of range", contact.detail) };
                text(l, sx + 32.0, ry + 26.0, &sub, 0.55, c(DIM, 1.0), TextAlign::Left, TextStyle::UiSemiBold);
            }
            if p.contacts.len() > VISIBLE_ROWS {
                text(l, cx, sy + sh - 34.0, &format!("{} / {}", p.selected + 1, p.contacts.len()), 0.55, c(DIM, 1.0), TextAlign::Center, TextStyle::UiSemiBold);
            }
            text(l, cx, sy + sh - 16.0, "Up/Down choose   Enter call   Esc hang up", 0.52, c(DIM, 1.0), TextAlign::Center, TextStyle::UiSemiBold);
        }
        Stage::Sending { name, since_ms } => {
            let elapsed = now_ms.saturating_sub(*since_ms) as f32;
            let cy = sy + sh * 0.42;
            let phase = (elapsed / 900.0).fract();
            l.stroke_circle(cx, cy, 30.0 + phase * 40.0, 2.0, 40, c(GOOD, 1.0 - phase));
            l.fill_circle(cx, cy, 26.0, 32, c(GOOD, 0.9));
            text(l, cx, cy + 90.0, &format!("Calling {name}..."), 0.8, c(TEXT, 1.0), TextAlign::Center, TextStyle::HeaderGoBold);
        }
        Stage::Done { ok, text: msg, .. } => {
            let cy = sy + sh * 0.38;
            let col = if *ok { GOOD } else { BAD };
            l.fill_circle(cx, cy, 30.0, 32, c(col, 0.95));
            text(l, cx, cy, if *ok { "OK" } else { "!" }, 0.9, c(SCREEN_BOTTOM, 1.0), TextAlign::Center, TextStyle::HeaderGoBold);
            for (i, line) in wrap(msg, 26).iter().enumerate() {
                text(l, cx, cy + 70.0 + i as f32 * 22.0, line, 0.72, c(TEXT, 1.0), TextAlign::Center, TextStyle::UiSemiBold);
            }
        }
    }
}
