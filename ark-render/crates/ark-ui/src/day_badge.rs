//! Compact Day / Clock / Sky-phase / Rain badge.
//! Plain data in, `DrawList` out: `ark-render` (`hud/widgets.rs` `WorldHudSnapshot`) fills `Model`
//! and calls `draw`; `openark mod ui day-badge` renders its preview scene without launching ARK.

use crate::color::{Color, palette};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::widgets::draw_ark_tooltip_frame;

/// Pure view model matching `WorldHudSnapshot`'s clock and weather fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Model {
    pub day_number: i32,
    /// In-game hour in `[0, 24)`.
    pub time_hours: f32,
    pub day_start: f32,
    pub day_end: f32,
    pub is_raining: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Day,
    Night,
}

impl Phase {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Day => "DAY",
            Self::Night => "NIGHT",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Self::Day => Color::hex(0xFFD56B, 1.0),
            Self::Night => Color::hex(0x8FB8FF, 1.0),
        }
    }
}

/// Determines whether `time_hours` falls between `day_start` and `day_end` (wrapping midnight cleanly).
pub fn phase_of(time_hours: f32, day_start: f32, day_end: f32) -> Phase {
    let h = if time_hours.is_finite() { time_hours.rem_euclid(24.0) } else { 12.0 };
    let start = if day_start.is_finite() { day_start.rem_euclid(24.0) } else { 6.0 };
    let end = if day_end.is_finite() { day_end.rem_euclid(24.0) } else { 18.0 };
    let is_day = if start <= end { h >= start && h < end } else { h >= start || h < end };
    if is_day { Phase::Day } else { Phase::Night }
}

/// Formats fractional hours as `HH:MM` (`--:--` when non-finite).
pub fn format_clock(time_hours: f32) -> String {
    if !time_hours.is_finite() {
        return "--:--".into();
    }
    let total_min = (time_hours.rem_euclid(24.0) * 60.0).floor() as u32 % (24 * 60);
    format!("{:02}:{:02}", total_min / 60, total_min % 60)
}

const PAD_X: f32 = 12.0;
const BADGE_H: f32 = 28.0;

/// Width and height of `m` at `scale`.
pub fn size(list: &DrawList, m: &Model, scale: f32) -> (f32, f32) {
    let left = format!("Day {}  {}", m.day_number.max(1), format_clock(m.time_hours));
    let phase = phase_of(m.time_hours, m.day_start, m.day_end);
    let right = if m.is_raining { format!("RAIN  {}", phase.label()) } else { phase.label().into() };
    let w = (list.measure_text(&left, FontKind::Small, 0.80 * scale).0
        + list.measure_text(&right, FontKind::Small, 0.72 * scale).0
        + 42.0 * scale
        + PAD_X * 2.0 * scale)
        .max(185.0 * scale);
    (w, BADGE_H * scale)
}

/// Default placement: top-left margin.
pub fn place(_list: &DrawList, _w: f32, scale: f32) -> (f32, f32) {
    (20.0 * scale, 18.0 * scale)
}

/// Draws `m` with its top-left at (`x`, `y`) at opacity `alpha`.
pub fn draw(list: &mut DrawList, m: &Model, x: f32, y: f32, alpha: f32, scale: f32) {
    if alpha <= 0.01 {
        return;
    }
    let (w, h) = size(list, m, scale);
    let mid_y = y + h * 0.5;
    let pad = PAD_X * scale;
    let start = list.cmds.len();

    draw_ark_tooltip_frame(list, x, y, w, h);
    let left = format!("Day {}  {}", m.day_number.max(1), format_clock(m.time_hours));
    let phase = phase_of(m.time_hours, m.day_start, m.day_end);
    let right = if m.is_raining { format!("RAIN  {}", phase.label()) } else { phase.label().into() };
    let right_color = if m.is_raining { Color::hex(0x6CE5FF, 1.0) } else { phase.color() };

    list.draw_styled_text(x + pad, mid_y, &left, TextStyle::HudShadowed, FontKind::Small, 0.80 * scale, palette::ARK_UI_TEXT, TextAlign::Left, true);
    list.draw_styled_text(x + w - pad, mid_y, &right, TextStyle::UiSemiBold, FontKind::Small, 0.72 * scale, right_color, TextAlign::Right, true);
    list.fade_from(start, alpha);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::DrawCmd;

    #[test]
    fn phase_and_clock_handle_day_night_and_invalid_hours() {
        assert_eq!(phase_of(12.5, 5.5, 21.0), Phase::Day);
        assert_eq!(phase_of(2.0, 5.5, 21.0), Phase::Night);
        assert_eq!(phase_of(23.5, 22.0, 4.0), Phase::Day);
        assert_eq!(format_clock(13.75), "13:45");
        assert_eq!(format_clock(24.5), "00:30");
        assert_eq!(format_clock(f32::NAN), "--:--");
    }

    #[test]
    fn draws_day_clock_and_weather_when_visible() {
        let mut list = DrawList::new(1280.0, 720.0);
        let m = Model { day_number: 14, time_hours: 13.75, day_start: 5.5, day_end: 21.0, is_raining: true };
        draw(&mut list, &m, 20.0, 18.0, 0.0, 1.0);
        assert!(list.cmds.is_empty());

        let (w, _) = size(&list, &m, 1.0);
        let (x, y) = place(&list, w, 1.0);
        draw(&mut list, &m, x, y, 1.0, 1.0);
        let texts: Vec<&str> = list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect();
        assert_eq!(texts, vec!["Day 14  13:45", "RAIN  DAY"]);
    }
}
