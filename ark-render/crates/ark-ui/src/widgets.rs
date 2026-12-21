//! ARK-native widget helpers (glass panel, 9-slice box, tooltip, divider, header, button,
//! stat row), written once against `DrawList` so the game and the preview draw them alike.

use crate::color::{Color, palette};
use crate::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::tex::{ArkUiTex, tex_ref};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArkBtnState {
    Normal,
    Hover,
    Pressed,
    Disabled,
}

/// Draws a full ARK glass panel (`Big_Background` + `BorderBg` 9-slice + optional `PanelBorderHighlight`).
pub fn draw_ark_panel(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, alpha: f32, highlight: bool) {
    let a = alpha.clamp(0.25, 1.0);
    // 1. Translucent cyan-teal glass backdrop (`Big_Background`)
    list.draw_nine_slice(
        x,
        y,
        w,
        h,
        12.0,
        Color::rgba(1.0, 1.0, 1.0, a),
        tex_ref(ArkUiTex::BigBackground),
    );
    // 2. Crisp chamfered bevel frame (`BorderBg`)
    list.draw_nine_slice(
        x,
        y,
        w,
        h,
        4.0,
        Color::rgba(1.0, 1.0, 1.0, (a + 0.08).min(1.0)),
        tex_ref(ArkUiTex::BorderBg),
    );
    // 3. Signature ice-cyan highlight rim (`PanelBorderHighlight`)
    if highlight {
        list.draw_nine_slice(
            x,
            y,
            w,
            h,
            4.0,
            Color::rgba(1.0, 1.0, 1.0, 0.78 * a),
            tex_ref(ArkUiTex::PanelBorderHighlight),
        );
    }
}

/// Draws an inner ARK sub-panel / frame (`BaseBorderNormal` or `BaseBorderHighlight` 9-slice).
pub fn draw_ark_box(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32, highlighted: bool) {
    let tex = if highlighted { ArkUiTex::BaseBorderHighlight } else { ArkUiTex::BaseBorderNormal };
    list.draw_nine_slice(x, y, w, h, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.96), tex_ref(tex));
}

/// Draws an ARK tooltip / context-menu glass frame (`ToolTipBg` + `BaseBorderNormal`).
pub fn draw_ark_tooltip_frame(list: &mut DrawList, x: f32, y: f32, w: f32, h: f32) {
    list.draw_nine_slice(x, y, w, h, 10.0, Color::rgba(1.0, 1.0, 1.0, 0.96), tex_ref(ArkUiTex::ToolTipBg));
    list.draw_nine_slice(x, y, w, h, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.92), tex_ref(ArkUiTex::BaseBorderNormal));
}

/// Draws ARK's horizontal tapered cyan divider (`SplittingLine`).
pub fn draw_ark_divider(list: &mut DrawList, x: f32, y: f32, w: f32) {
    list.draw_ui_icon(x, y, w, 2.0, Color::rgba(1.0, 1.0, 1.0, 0.85), ArkUiTex::SplittingLine);
}

/// Draws ARK's centered uppercase `GoBoldRegular30` header with soft `PanelTabTextGlow` halo.
pub fn draw_ark_header_centered(list: &mut DrawList, cx: f32, cy: f32, title: &str, scale: f32) {
    let glow_w = (title.len() as f32 * 14.0 * scale).clamp(110.0, 360.0);
    let glow_h = 34.0 * scale;
    list.draw_ui_icon_blend(
        cx - glow_w * 0.5,
        cy - glow_h * 0.5,
        glow_w,
        glow_h,
        Color::rgba(0.65, 0.95, 1.0, 0.36),
        ArkUiTex::PanelTabTextGlow,
        BlendMode::Additive,
    );
    list.draw_styled_text(
        cx,
        cy,
        title,
        TextStyle::HeaderGoBold,
        FontKind::Big,
        scale,
        palette::ARK_HEADER_TEXT,
        TextAlign::Center,
        true,
    );
}

/// Draws an authentic ARK 9-slice beveled button (`StatsButtonNormal/Hover/Pressed` or `_Danger`).
#[allow(clippy::too_many_arguments)]
pub fn draw_ark_button(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    state: ArkBtnState,
    danger: bool,
    scale: f32,
) {
    let tex = match (danger, state) {
        (false, ArkBtnState::Pressed) => ArkUiTex::StatsBtnPressed,
        (false, ArkBtnState::Hover) => ArkUiTex::StatsBtnHover,
        (false, _) => ArkUiTex::StatsBtnNormal,
        (true, ArkBtnState::Pressed) => ArkUiTex::StatsBtnDangerPressed,
        (true, ArkBtnState::Hover) => ArkUiTex::StatsBtnDangerHover,
        (true, _) => ArkUiTex::StatsBtnDangerNormal,
    };
    let tint = if state == ArkBtnState::Disabled {
        Color::rgba(0.55, 0.62, 0.66, 0.62)
    } else {
        Color::rgba(1.0, 1.0, 1.0, 0.98)
    };
    list.draw_nine_slice(x, y, w, h, 4.0, tint, tex_ref(tex));
    let fg = if state == ArkBtnState::Disabled {
        palette::ARK_MUTED_TEXT.with_alpha(0.55)
    } else if danger {
        Color::hex(0xFFE5E5, 1.0)
    } else if state == ArkBtnState::Hover || state == ArkBtnState::Pressed {
        Color::hex(0xE6FBFF, 1.0)
    } else {
        palette::ARK_UI_TEXT
    };
    list.draw_styled_text(
        x + w * 0.5,
        y + h * 0.5,
        label,
        TextStyle::UiSemiBold,
        FontKind::Small,
        scale,
        fg,
        TextAlign::Center,
        true,
    );
}

/// Draws an authentic ARK `UStatWidget` row (`BaseBoxProgressbar` + `#008CAB@0.60` fill + white `StatsIcons/*` + value).
#[allow(clippy::too_many_arguments)]
pub fn draw_ark_stat_row(
    list: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    icon: ArkUiTex,
    label: &str,
    value_text: &str,
    fill_frac: f32,
    points_badge: Option<&str>,
) {
    // 1. Base progressbar frame (`BaseBoxProgressbar`)
    list.draw_nine_slice(x, y, w, h, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.94), tex_ref(ArkUiTex::BaseBoxProgressbar));
    // 2. ARK stat bar fill (`#008CAB` @ 0.60, exact `StatWidget.uasset` fill)
    let frac = fill_frac.clamp(0.0, 1.0);
    let inner_w = (w - 4.0).max(0.0);
    if frac > 0.005 && inner_w > 1.0 {
        list.fill_rect(x + 2.0, y + 2.0, inner_w * frac, (h - 4.0).max(1.0), palette::ARK_STAT_FILL);
    }
    // 3. Official white `StatsIcons/*` icon tinted ice-cyan `#80E7FF`
    let icon_sz = (h - 6.0).clamp(14.0, 22.0);
    let iy = y + (h - icon_sz) * 0.5;
    list.draw_ui_icon(x + 6.0, iy, icon_sz, icon_sz, palette::ARK_HIGHLIGHT, icon);

    // 4. Stat name on left
    let text_x = x + 6.0 + icon_sz + 7.0;
    let cy = y + h * 0.5;
    list.draw_styled_text(
        text_x,
        cy,
        label,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.78,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );

    // 5. Optional subtle wild+tamed points badge (e.g. "42+18")
    let val_right = x + w - 7.0;
    if let Some(pts) = points_badge {
        let (vw, _) = list.measure_text(value_text, FontKind::Small, 0.78);
        list.draw_styled_text(
            val_right - vw - 8.0,
            cy,
            pts,
            TextStyle::HudShadowed,
            FontKind::Small,
            0.66,
            palette::ARK_MUTED_TEXT,
            TextAlign::Right,
            true,
        );
    }

    // 6. Exact stat value on right (`1,840 / 1,840` or `412.5%`)
    list.draw_styled_text(
        val_right,
        cy,
        value_text,
        TextStyle::StatValue,
        FontKind::Small,
        0.78,
        palette::ARK_HEADER_TEXT,
        TextAlign::Right,
        true,
    );
}
