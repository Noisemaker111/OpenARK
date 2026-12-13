//! Draws the chat into a `DrawList`: an ARK-style teal glass panel at the bottom left, the
//! history with smooth scrolling and edge fades, a scrollbar, the "N new" pill and the input box.
//! Closed, only recent lines show and fade out like ARK's chat. Pure apart from the measure.

use super::markup::SpanStyle;
use super::model::Channel;
use super::state::{ChatState, ENTRY_GAP_ROWS};
use super::wrap::{Measure, Row};
use crate::hud::canvas::{Color, FontKind, palette};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};

/// Seconds a line stays fully visible while the chat is closed, then its fade-out time.
pub const SHOW_S: f64 = 12.0;
pub const FADE_S: f64 = 1.5;
/// Rows of history shown while closed, and the open panel's height in rows.
const CLOSED_ROWS: usize = 8;
const OPEN_ROWS: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    pub scale: f32,
    pub x: f32,
    pub w: f32,
    /// History area (open size); rows are laid out to `text_w`.
    pub hist_top: f32,
    pub hist_bottom: f32,
    pub text_x: f32,
    pub text_w: f32,
    pub input_y: f32,
    pub input_h: f32,
    pub row_h: f32,
}

/// Panel geometry for a `clip_x` x `clip_y` HUD canvas (scales with height from 1080p).
pub fn panel(clip_x: f32, clip_y: f32) -> Panel {
    let scale = (clip_y / 1080.0).clamp(0.7, 2.5);
    let x = (18.0 * scale).round();
    let w = (540.0 * scale).min(clip_x * 0.46).round();
    let row_h = (22.0 * scale).round();
    let input_h = (30.0 * scale).round();
    let input_y = (clip_y - 140.0 * scale - input_h).round();
    let hist_bottom = input_y - (6.0 * scale).round();
    let hist_top = hist_bottom - OPEN_ROWS * row_h * (1.0 + ENTRY_GAP_ROWS * 0.5);
    let pad = (10.0 * scale).round();
    Panel {
        scale,
        x,
        w,
        hist_top,
        hist_bottom,
        text_x: x + pad,
        text_w: w - pad * 2.0 - 6.0 * scale,
        input_y,
        input_h,
        row_h,
    }
}

pub fn text_style(s: &SpanStyle) -> TextStyle {
    if s.bold {
        TextStyle::UiSemiBold
    } else {
        TextStyle::HudShadowed
    }
}

const LINK: Color = Color::hex(0x6CC4FF, 1.0);
const CODE_TEXT: Color = Color::hex(0xFFCF99, 1.0);

fn lerp(a: Color, b: Color, t: f32) -> Color {
    Color::rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

fn draw_row(list: &mut DrawList, row: &Row, x: f32, y: f32, p: &Panel, alpha: f32) {
    if alpha <= 0.01 {
        return;
    }
    let text_y = y + p.row_h * 0.08;
    for run in &row.runs {
        let s = run.style;
        let mut color = s.color.unwrap_or(Color::hex(0xFFFFFF, 1.0));
        if s.link {
            color = LINK;
        }
        if s.code {
            color = CODE_TEXT;
            let bg = Color::hex(0x000000, 0.45 * alpha);
            list.fill_rect(
                x + run.x - 2.0 * p.scale,
                y + 2.0 * p.scale,
                run.w + 4.0 * p.scale,
                p.row_h - 3.0 * p.scale,
                bg,
            );
        }
        if s.italic {
            color = lerp(color, palette::ARK_MUTED_TEXT.with_alpha(1.0), 0.35);
        }
        let color = color.with_alpha(color.a * alpha);
        list.draw_styled_text(
            x + run.x,
            text_y,
            &run.text,
            text_style(&s),
            FontKind::Normal,
            p.scale,
            color,
            TextAlign::Left,
            false,
        );
        let thick = (1.0 * p.scale).max(1.0);
        if s.link {
            let uy = y + p.row_h - 3.0 * p.scale;
            list.fill_rect(x + run.x, uy, run.w, thick, color.with_alpha(color.a * 0.8));
        }
        if s.strike {
            list.fill_rect(x + run.x, y + p.row_h * 0.55, run.w, thick, color);
        }
    }
}

/// One drawn row: which entry/row it is and its top y.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub entry: usize,
    pub row: usize,
    pub y: f32,
    pub alpha: f32,
}

/// Rows of the open panel at the current scroll offset, with top/bottom edge fades.
pub fn place_open(st: &ChatState, p: &Panel) -> Vec<Placed> {
    let mut out = Vec::new();
    let mut bottom = p.hist_bottom + st.scroll.shown;
    for (ei, e) in st.entries.iter().enumerate().rev() {
        let h = st.entry_height(e);
        let top = bottom - h;
        if top > p.hist_bottom + p.row_h {
            bottom = top;
            continue;
        }
        if bottom < p.hist_top - p.row_h {
            break;
        }
        for (ri, _) in e.rows.iter().enumerate() {
            let y = top + ri as f32 * p.row_h;
            let a_top = ((y - p.hist_top) / p.row_h + 1.0).clamp(0.0, 1.0);
            let a_bot = ((p.hist_bottom - (y + p.row_h)) / p.row_h + 1.0).clamp(0.0, 1.0);
            let alpha = a_top.min(a_bot);
            if alpha > 0.01 {
                out.push(Placed {
                    entry: ei,
                    row: ri,
                    y,
                    alpha,
                });
            }
        }
        bottom = top;
    }
    out
}

/// Recent rows while closed: newest at the bottom, fading by age, at most `CLOSED_ROWS`.
pub fn place_closed(st: &ChatState, p: &Panel, now: f64) -> Vec<Placed> {
    let mut out = Vec::new();
    let mut bottom = p.hist_bottom + st.scroll.shown.min(p.row_h * 2.0);
    for (ei, e) in st.entries.iter().enumerate().rev() {
        let age = now - e.at;
        let alpha = if age <= SHOW_S {
            1.0
        } else {
            (1.0 - (age - SHOW_S) / FADE_S).clamp(0.0, 1.0) as f32
        };
        if alpha <= 0.01 || out.len() >= CLOSED_ROWS {
            break;
        }
        let top = bottom - st.entry_height(e);
        for ri in (0..e.rows.len()).rev() {
            if out.len() >= CLOSED_ROWS {
                break;
            }
            let y = top + ri as f32 * p.row_h;
            let a_bot = ((p.hist_bottom - (y + p.row_h)) / p.row_h + 1.0).clamp(0.0, 1.0);
            out.push(Placed {
                entry: ei,
                row: ri,
                y,
                alpha: alpha * a_bot,
            });
        }
        bottom = top;
    }
    out
}

/// Visible window `[start, end)` of the input text that keeps the caret on screen.
pub fn input_window(chars: &[char], cursor: usize, avail: f32, measure: Measure) -> (usize, usize) {
    let plain = SpanStyle::default();
    let width = |a: usize, b: usize| -> f32 {
        let s: String = chars[a..b].iter().collect();
        if s.is_empty() { 0.0 } else { measure(&s, &plain) }
    };
    let cursor = cursor.min(chars.len());
    // Smallest start whose text up to the caret fits (binary search: width shrinks as start grows).
    let (mut lo, mut hi) = (0usize, cursor);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if width(mid, cursor) <= avail {
            hi = mid
        } else {
            lo = mid + 1
        }
    }
    let start = lo;
    // Largest end that still fits from `start`.
    let (mut lo, mut hi) = (cursor, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(start, mid) <= avail {
            lo = mid
        } else {
            hi = mid - 1
        }
    }
    (start, lo)
}

pub fn draw(list: &mut DrawList, st: &ChatState, p: &Panel, now: f64, measure: Measure) {
    let s = p.scale;
    let rows = if st.open {
        place_open(st, p)
    } else {
        place_closed(st, p, now)
    };
    if st.open {
        let top = p.hist_top - 4.0 * s;
        let h = p.input_y + p.input_h + 4.0 * s - top;
        list.fill_rect(p.x, top, p.w, h, palette::ARK_PANEL_GLASS.with_alpha(0.74));
        list.stroke_rect(p.x, top, p.w, h, 1.0, palette::ARK_RIM.with_alpha(0.55));
    } else if let Some(first) = rows.iter().map(|r| r.y).reduce(f32::min) {
        let a = rows.iter().map(|r| r.alpha).fold(0.0, f32::max);
        let top = first - 4.0 * s;
        list.fill_rect(
            p.x,
            top,
            p.w,
            p.hist_bottom + 4.0 * s - top,
            palette::ARK_PANEL_GLASS.with_alpha(0.34 * a),
        );
    }
    for r in &rows {
        if let Some(row) = st.entries.get(r.entry).and_then(|e| e.rows.get(r.row)) {
            draw_row(list, row, p.text_x, r.y, p, r.alpha);
        }
    }
    if !st.open {
        return;
    }
    draw_scrollbar(list, st, p);
    draw_new_pill(list, st, p, measure);
    draw_input(list, st, p, now, measure);
}

fn draw_scrollbar(list: &mut DrawList, st: &ChatState, p: &Panel) {
    let max = st.scroll.max();
    if max <= 0.5 {
        return;
    }
    let s = p.scale;
    let track_h = p.hist_bottom - p.hist_top;
    let content = max + track_h;
    let thumb_h = (track_h * track_h / content).max(18.0 * s);
    let frac = 1.0 - (st.scroll.shown / max).clamp(0.0, 1.0);
    let y = p.hist_top + (track_h - thumb_h) * frac;
    let x = p.x + p.w - 6.0 * s;
    list.fill_rect(x, p.hist_top, 3.0 * s, track_h, palette::ARK_INNER_DARK.with_alpha(0.5));
    list.fill_rect(x, y, 3.0 * s, thumb_h, palette::ARK_HIGHLIGHT.with_alpha(0.7));
}

/// Pill text when new lines arrived below a scrolled-up view.
pub fn new_pill_text(unseen: u32) -> String {
    let what = if unseen == 1 { "new message" } else { "new messages" };
    format!("{unseen} {what}  \u{b7}  Ctrl+End")
}

fn draw_new_pill(list: &mut DrawList, st: &ChatState, p: &Panel, measure: Measure) {
    if st.scroll.stuck() || st.scroll.unseen == 0 {
        return;
    }
    let s = p.scale;
    let text = new_pill_text(st.scroll.unseen);
    let style = SpanStyle {
        bold: true,
        ..Default::default()
    };
    let tw = measure(&text, &style);
    let (w, h) = (tw + 20.0 * s, p.row_h + 2.0 * s);
    let x = p.x + (p.w - w) * 0.5;
    let y = p.hist_bottom - h - 4.0 * s;
    list.fill_rect(x, y, w, h, palette::ARK_BTN_NORMAL);
    list.stroke_rect(x, y, w, h, 1.0, palette::ARK_BTN_HOVER_RIM);
    list.draw_styled_text(
        x + 10.0 * s,
        y + 2.0 * s,
        &text,
        TextStyle::UiSemiBold,
        FontKind::Normal,
        s,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        false,
    );
}

fn draw_input(list: &mut DrawList, st: &ChatState, p: &Panel, now: f64, measure: Measure) {
    let s = p.scale;
    let (x, y, w, h) = (p.x + 4.0 * s, p.input_y, p.w - 8.0 * s, p.input_h);
    list.fill_rect(x, y, w, h, palette::ARK_INNER_DARK.with_alpha(0.8));
    list.stroke_rect(x, y, w, h, 1.0, palette::ARK_BEVEL);
    let label = st.channel.label();
    let label_style = SpanStyle {
        bold: true,
        ..Default::default()
    };
    let lx = x + 8.0 * s;
    let ty = y + (h - p.row_h) * 0.5 + p.row_h * 0.08;
    list.draw_styled_text(
        lx,
        ty,
        label,
        TextStyle::UiSemiBold,
        FontKind::Normal,
        s,
        st.channel.name_color(),
        TextAlign::Left,
        false,
    );
    let tx = lx + measure(label, &label_style) + 10.0 * s;
    let avail = (x + w - 8.0 * s - tx).max(10.0);
    let chars = st.editor.chars();
    if chars.is_empty() {
        let hint = hint_text(st.channel);
        list.draw_styled_text(
            tx,
            ty,
            hint,
            TextStyle::HudShadowed,
            FontKind::Normal,
            s,
            palette::ARK_MUTED_TEXT,
            TextAlign::Left,
            false,
        );
    }
    let (start, end) = input_window(chars, st.editor.cursor(), avail, measure);
    let shown: String = chars[start..end].iter().collect();
    list.draw_styled_text(
        tx,
        ty,
        &shown,
        TextStyle::HudShadowed,
        FontKind::Normal,
        s,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        false,
    );
    // Caret: solid while typing, then blinks at 1 Hz.
    let since = now - st.last_key_at;
    if since < 0.6 || since.fract() < 0.5 {
        let before: String = chars[start..st.editor.cursor().min(end).max(start)].iter().collect();
        let cx = tx
            + if before.is_empty() {
                0.0
            } else {
                measure(&before, &SpanStyle::default())
            };
        list.fill_rect(
            cx,
            y + 6.0 * s,
            (1.5 * s).max(1.0),
            h - 12.0 * s,
            palette::ARK_HIGHLIGHT,
        );
    }
}

pub fn hint_text(channel: Channel) -> &'static str {
    match channel {
        Channel::Global => "Enter send \u{b7} Tab channel \u{b7} Esc close \u{b7} **bold** *italic* `code`",
        _ => "Enter send \u{b7} Tab channel \u{b7} Esc close",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::input::KeyAction;
    use crate::chat::model::ChatLine;
    use crate::chat::wrap::fixed_measure;
    use crate::hud::draw_cmd::DrawCmd;

    fn st_with(n: usize, now: f64) -> (ChatState, Panel) {
        let p = panel(1920.0, 1080.0);
        let mut st = ChatState::default();
        for i in 0..n {
            st.push(
                ChatLine {
                    channel: if i % 2 == 0 { Channel::Global } else { Channel::Tribe },
                    sender: "Rex".into(),
                    steam_name: "Jon".into(),
                    body: format!("line {i} with **bold** and `code` and https://x.y"),
                    color: None,
                },
                now,
            );
        }
        st.layout(p.text_w, p.scale, p.row_h, p.hist_bottom - p.hist_top, &fixed_measure);
        while st.scroll.tick(0.1) {}
        (st, p)
    }

    fn texts(list: &DrawList) -> Vec<String> {
        list.cmds
            .iter()
            .filter_map(|c| {
                if let DrawCmd::Text { text, .. } = c {
                    Some(text.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn panel_fits_1080p_and_4k_on_screen() {
        for (w, h) in [(1280.0, 720.0), (1920.0, 1080.0), (3840.0, 2160.0)] {
            let p = panel(w, h);
            assert!(p.x > 0.0 && p.x + p.w < w * 0.5);
            assert!(p.hist_top > h * 0.2, "{h}: top {}", p.hist_top);
            assert!(p.input_y + p.input_h < h);
            assert!(p.hist_bottom < p.input_y);
        }
    }

    #[test]
    fn open_panel_shows_newest_rows_inside_the_history_area() {
        let (mut st, p) = st_with(60, 0.0);
        st.open(Channel::Global, 0.0);
        let placed = place_open(&st, &p);
        assert!(placed.iter().any(|r| r.entry == 59), "newest line visible");
        assert!(!placed.iter().any(|r| r.entry < 40), "old lines are scrolled away");
        for r in &placed {
            assert!(r.y >= p.hist_top - p.row_h && r.y + p.row_h <= p.hist_bottom + p.row_h);
        }
        let mut list = DrawList::new(1920.0, 1080.0);
        draw(&mut list, &st, &p, 0.0, &fixed_measure);
        let t = texts(&list);
        assert!(t.iter().any(|s| s == "GLOBAL"));
        assert!(t.iter().any(|s| s.starts_with("Enter send")), "hint when empty");
        assert!(t.iter().any(|s| s == "code"));
        // Scrolled up: older lines show and the pill appears after a new message.
        st.apply(KeyAction::PageUp, 0.0, None);
        while st.scroll.tick(0.1) {}
        assert!(place_open(&st, &p).iter().any(|r| r.entry < 50));
        st.push(st.entries[0].line.clone(), 1.0);
        st.layout(p.text_w, p.scale, p.row_h, p.hist_bottom - p.hist_top, &fixed_measure);
        let mut list = DrawList::new(1920.0, 1080.0);
        draw(&mut list, &st, &p, 1.0, &fixed_measure);
        assert!(texts(&list).iter().any(|s| s == &new_pill_text(1)));
    }

    #[test]
    fn closed_chat_shows_recent_lines_then_fades_away() {
        let (st, p) = st_with(20, 100.0);
        let fresh = place_closed(&st, &p, 101.0);
        assert_eq!(fresh.len(), CLOSED_ROWS);
        assert!(fresh.iter().all(|r| r.alpha > 0.99));
        let fading = place_closed(&st, &p, 100.0 + SHOW_S + FADE_S * 0.5);
        assert!(fading.iter().all(|r| (r.alpha - 0.5).abs() < 0.01));
        assert!(place_closed(&st, &p, 100.0 + SHOW_S + FADE_S + 0.1).is_empty());
        let mut list = DrawList::new(1920.0, 1080.0);
        draw(&mut list, &st, &p, 200.0, &fixed_measure);
        assert!(list.cmds.is_empty(), "idle chat draws nothing");
    }

    #[test]
    fn input_window_keeps_the_caret_visible() {
        let chars: Vec<char> = "abcdefghijklmnopqrstuvwxyz".chars().collect();
        assert_eq!(input_window(&chars, 3, 1000.0, &fixed_measure), (0, 26));
        assert_eq!(input_window(&chars, 26, 100.0, &fixed_measure), (16, 26));
        assert_eq!(input_window(&chars, 0, 100.0, &fixed_measure), (0, 10));
        let (a, b) = input_window(&chars, 13, 100.0, &fixed_measure);
        assert!(a <= 13 && 13 <= b && b - a == 10);
        assert_eq!(input_window(&[], 0, 100.0, &fixed_measure), (0, 0));
    }
}
