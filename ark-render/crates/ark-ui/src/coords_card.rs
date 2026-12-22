//! Compact GPS coordinates, compass heading, biome, temperature, and day card.
//! Plain data in, `DrawList` out: `ark-render` (`hud/widgets.rs` `WorldHudSnapshot`) fills `Model`
//! and calls `draw`; `openark mod ui coords-card` renders its preview scene without launching ARK.

use crate::color::{Color, palette};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::widgets::{draw_ark_divider, draw_ark_tooltip_frame};

/// Pure view model for the compact GPS / biome readout card.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub lat: f32,
    pub lon: f32,
    /// Heading in degrees (0 = N, 90 = E, 180 = S, 270 = W), if known.
    pub heading_deg: Option<f32>,
    pub biome: String,
    pub temp_c: Option<f32>,
    pub day_label: String,
}

const CARD_MIN_W: f32 = 250.0;
const CARD_MAX_W: f32 = 340.0;
const PAD: f32 = 12.0;
const HEADER_H: f32 = 30.0;
const ROW_H: f32 = 18.0;

const CARDINALS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];

/// Wraps any finite angle in degrees to `[0, 360)`.
pub fn wrap_deg(deg: f32) -> Option<f32> {
    if !deg.is_finite() {
        return None;
    }
    let m = deg.rem_euclid(360.0);
    Some(if m >= 360.0 { 0.0 } else { m })
}

/// 8-point cardinal direction for a heading in degrees (`None` when non-finite).
pub fn cardinal(heading_deg: f32) -> Option<&'static str> {
    let wrapped = wrap_deg(heading_deg)?;
    let idx = (((wrapped + 22.5) / 45.0).floor() as usize) % CARDINALS.len();
    Some(CARDINALS[idx])
}

/// Formats coordinates to one decimal place, falling back to `--.-, --.-` on non-finite values.
pub fn format_lat_lon(lat: f32, lon: f32) -> String {
    if lat.is_finite() && lon.is_finite() {
        format!("{lat:04.1}, {lon:04.1}")
    } else {
        "--.-, --.-".into()
    }
}

/// Formats a heading such as `NE 047°` (`--` when absent or non-finite).
pub fn format_heading(heading_deg: Option<f32>) -> String {
    let Some(deg) = heading_deg.and_then(wrap_deg) else {
        return "--".into();
    };
    let dir = cardinal(deg).unwrap_or("N");
    let rounded = deg.round() as u32 % 360;
    format!("{dir} {rounded:03}°")
}

/// Formats ambient temperature in Celsius (`--` when absent or non-finite).
pub fn format_temp(temp_c: Option<f32>) -> String {
    match temp_c {
        Some(t) if t.is_finite() => format!("{:.0}°C", t),
        _ => "--".into(),
    }
}

fn temp_color(temp_c: Option<f32>) -> Color {
    match temp_c {
        Some(t) if t.is_finite() && t <= 0.0 => Color::hex(0x7FD6FF, 1.0),
        Some(t) if t.is_finite() && t >= 35.0 => Color::hex(0xFF9159, 1.0),
        _ => palette::ARK_UI_TEXT,
    }
}

/// Width and height of `m` at `scale`.
pub fn size(list: &DrawList, m: &Model, scale: f32) -> (f32, f32) {
    let coords = format_lat_lon(m.lat, m.lon);
    let heading = format_heading(m.heading_deg);
    let top_w = list.measure_text(&coords, FontKind::Normal, 0.88 * scale).0
        + list.measure_text(&heading, FontKind::Small, 0.80 * scale).0
        + 36.0 * scale;
    let meta = format!("{}  {}  {}", m.biome, format_temp(m.temp_c), m.day_label);
    let row_w = list.measure_text(&meta, FontKind::Small, 0.76 * scale).0 + 28.0 * scale;
    let cap = (CARD_MAX_W * scale).min((list.clip_x * 0.45).max(180.0));
    let w = (top_w.max(row_w) + PAD * 2.0 * scale).clamp(CARD_MIN_W * scale, cap.max(CARD_MIN_W * scale));
    let h = (HEADER_H + ROW_H + PAD * 0.8) * scale;
    (w, h)
}

/// Default placement: top-right, clear of the viewport edge.
pub fn place(list: &DrawList, w: f32, scale: f32) -> (f32, f32) {
    ((list.clip_x - w - 24.0 * scale).max(8.0), 18.0 * scale)
}

/// Draws `m` with its top-left at (`x`, `y`) at opacity `alpha`.
pub fn draw(list: &mut DrawList, m: &Model, x: f32, y: f32, alpha: f32, scale: f32) {
    if alpha <= 0.01 {
        return;
    }
    let (w, h) = size(list, m, scale);
    let pad = PAD * scale;
    let start = list.cmds.len();

    draw_ark_tooltip_frame(list, x, y, w, h);

    let top_y = y + HEADER_H * 0.52 * scale;
    let coords = format_lat_lon(m.lat, m.lon);
    let heading = format_heading(m.heading_deg);
    list.draw_styled_text(
        x + pad,
        top_y,
        &coords,
        TextStyle::HeaderGoBold,
        FontKind::Normal,
        0.88 * scale,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        x + w - pad,
        top_y,
        &heading,
        TextStyle::StatValue,
        FontKind::Small,
        0.80 * scale,
        Color::hex(0x6CE5FF, 1.0),
        TextAlign::Right,
        true,
    );

    draw_ark_divider(list, x + pad, y + (HEADER_H - 3.0) * scale, w - pad * 2.0);

    let row_y = y + (HEADER_H + ROW_H * 0.56) * scale;
    let biome = if m.biome.trim().is_empty() { "Wilderness" } else { m.biome.trim() };
    let temp = format_temp(m.temp_c);
    list.draw_styled_text(
        x + pad,
        row_y,
        biome,
        TextStyle::HudShadowed,
        FontKind::Small,
        0.76 * scale,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );
    let right_edge = x + w - pad;
    let day_w = if m.day_label.trim().is_empty() {
        0.0
    } else {
        list.draw_styled_text(
            right_edge,
            row_y,
            m.day_label.trim(),
            TextStyle::HudShadowed,
            FontKind::Small,
            0.74 * scale,
            palette::TEXT_MUTED,
            TextAlign::Right,
            true,
        );
        list.measure_text(m.day_label.trim(), FontKind::Small, 0.74 * scale).0 + 10.0 * scale
    };
    list.draw_styled_text(
        right_edge - day_w,
        row_y,
        &temp,
        TextStyle::StatValue,
        FontKind::Small,
        0.76 * scale,
        temp_color(m.temp_c),
        TextAlign::Right,
        true,
    );

    list.fade_from(start, alpha);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::DrawCmd;

    fn sample() -> Model {
        Model {
            lat: 42.5,
            lon: 68.2,
            heading_deg: Some(47.0),
            biome: "Redwood Forests".into(),
            temp_c: Some(21.0),
            day_label: "Day 14  13:40".into(),
        }
    }

    #[test]
    fn cardinal_wraps_across_north_and_rejects_non_finite() {
        assert_eq!(cardinal(0.0), Some("N"));
        assert_eq!(cardinal(359.0), Some("N"));
        assert_eq!(cardinal(-10.0), Some("N"));
        assert_eq!(cardinal(45.0), Some("NE"));
        assert_eq!(cardinal(90.0), Some("E"));
        assert_eq!(cardinal(225.0), Some("SW"));
        assert_eq!(cardinal(315.0), Some("NW"));
        assert_eq!(cardinal(f32::NAN), None);
        assert_eq!(format_heading(Some(359.6)), "N 000°");
        assert_eq!(format_heading(None), "--");
    }

    #[test]
    fn formats_coords_and_temp_with_safe_fallbacks() {
        assert_eq!(format_lat_lon(42.54, 68.21), "42.5, 68.2");
        assert_eq!(format_lat_lon(5.0, 9.2), "05.0, 09.2");
        assert_eq!(format_lat_lon(f32::NAN, 10.0), "--.-, --.-");
        assert_eq!(format_temp(Some(-8.4)), "-8°C");
        assert_eq!(format_temp(Some(f32::INFINITY)), "--");
        assert_eq!(format_temp(None), "--");
    }

    #[test]
    fn nothing_drawn_when_faded_and_populated_card_renders_all_fields() {
        let mut list = DrawList::new(1280.0, 720.0);
        draw(&mut list, &sample(), 10.0, 10.0, 0.0, 1.0);
        assert!(list.cmds.is_empty());

        let m = sample();
        let (w, _) = size(&list, &m, 1.0);
        let (x, y) = place(&list, w, 1.0);
        assert!(x >= 0.0 && x + w <= 1280.0 && y > 0.0);
        draw(&mut list, &m, x, y, 1.0, 1.0);
        let texts: Vec<&str> = list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect();
        assert_eq!(texts, vec!["42.5, 68.2", "NE 047°", "Redwood Forests", "Day 14  13:40", "21°C"]);
    }
}
