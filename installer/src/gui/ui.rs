// ui.rs — Frozen UI primitives for Stage 136/137: theme, Rect layout, styled
// buttons/badges/cards drawn with GDI+. Home + banner use UiCtx; the legacy
// Servers/Mods browser still uses paint.rs's button closure in Stage 136 and
// migrates onto this API in Stage 137 without API changes.
#![cfg(windows)]

use super::{sc, ControlId, HitRect};
use windows_sys::Win32::Graphics::Gdi::{GetTextExtentPoint32W, HDC, HFONT};
use windows_sys::Win32::Graphics::GdiPlus::GpGraphics;

// ---- Theme -----------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct UiTheme {
    pub bg: u32,
    pub surface: u32,
    pub surface_alt: u32,
    pub border: u32,
    pub ink: u32,
    pub muted: u32,
    pub accent: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
    pub primary_fill: u32,
    pub primary_hover: u32,
    pub primary_pressed: u32,
    pub primary_fg: u32,
    pub secondary_fill: u32,
    pub secondary_hover: u32,
    pub secondary_pressed: u32,
    pub secondary_border: u32,
    pub secondary_fg: u32,
    pub ghost_hover: u32,
    pub ghost_fg: u32,
    pub danger_fill: u32,
    pub danger_hover: u32,
    pub danger_pressed: u32,
    pub danger_fg: u32,
    pub disabled_fill: u32,
    pub disabled_fg: u32,
    pub radius: i32,
    pub radius_pill: i32,
}

impl Default for UiTheme {
    fn default() -> Self {
        Self {
            bg: 0xff09_171e,
            surface: 0xff11_2b35,
            surface_alt: 0xff15_313b,
            border: 0xff2a_4d59,
            ink: 0xffed_f8fa,
            muted: 0xffa7_bfc7,
            accent: 0xff61_ecf3,
            success: 0xff4e_c38a,
            warning: 0xffff_cc87,
            danger: 0xffff_7a6e,
            primary_fill: 0xff61_ecf3,
            primary_hover: 0xffae_ffff,
            primary_pressed: 0xff3f_b8c4,
            primary_fg: 0xff09_171e,
            secondary_fill: 0xff15_313b,
            secondary_hover: 0xff25_515e,
            secondary_pressed: 0xff1d_414d,
            secondary_border: 0xff2b_4d59,
            secondary_fg: 0xffbc_ebf0,
            ghost_hover: 0xff17_3640,
            ghost_fg: 0xffa7_bfc7,
            danger_fill: 0xffc0_4638,
            danger_hover: 0xffd9_5a4a,
            danger_pressed: 0xffa5_3a2e,
            danger_fg: 0xffff_f4f1,
            disabled_fill: 0xff16_262c,
            disabled_fg: 0xff81_949b,
            radius: 8,
            radius_pill: 999,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
    Primary,
    Secondary,
    Ghost,
    Danger,
    Pill { active: bool },
    Switch { on: bool },
    Tab { active: bool },
    Checkbox { checked: bool },
    Link,
    HitOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Accent,
    Success,
    Warning,
    Danger,
    Muted,
}

impl BadgeTone {
    pub fn color(self, t: &UiTheme) -> (u32, u32) {
        match self {
            BadgeTone::Accent => (t.accent, t.bg),
            BadgeTone::Success => (t.success, t.bg),
            BadgeTone::Warning => (t.warning, t.bg),
            BadgeTone::Danger => (t.danger, t.bg),
            BadgeTone::Muted => (t.surface_alt, t.muted),
        }
    }
}

// ---- Rect layout -----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn inset(&self, n: i32) -> Rect {
        Rect { x: self.x + n, y: self.y + n, w: (self.w - 2 * n).max(0), h: (self.h - 2 * n).max(0) }
    }
    pub fn inset_xy(&self, dx: i32, dy: i32) -> Rect {
        Rect { x: self.x + dx, y: self.y + dy, w: (self.w - 2 * dx).max(0), h: (self.h - 2 * dy).max(0) }
    }
    pub fn with_w(&self, w: i32) -> Rect {
        Rect { w, ..*self }
    }
    pub fn with_h(&self, h: i32) -> Rect {
        Rect { h, ..*self }
    }
    /// Split into (top slice, remainder below it + gap).
    pub fn take_top(&self, h: i32, gap: i32) -> (Rect, Rect) {
        let top = Rect { h: h.min(self.h), ..*self };
        (top, Rect { y: self.y + h + gap, h: (self.h - h - gap).max(0), ..*self })
    }
    /// Split into (remainder above, bottom slice).
    pub fn take_bottom(&self, h: i32, gap: i32) -> (Rect, Rect) {
        let hh = h.min(self.h);
        (
            Rect { h: (self.h - h - gap).max(0), ..*self },
            Rect { y: self.bottom() - hh, h: hh, ..*self },
        )
    }
    /// Split into (left slice, remainder right of it + gap).
    pub fn take_left(&self, w: i32, gap: i32) -> (Rect, Rect) {
        let left = Rect { w: w.min(self.w), ..*self };
        (left, Rect { x: self.x + w + gap, w: (self.w - w - gap).max(0), ..*self })
    }
    /// Split into (remainder left, right slice).
    pub fn take_right(&self, w: i32, gap: i32) -> (Rect, Rect) {
        let ww = w.min(self.w);
        (
            Rect { w: (self.w - w - gap).max(0), ..*self },
            Rect { x: self.right() - ww, w: ww, ..*self },
        )
    }
    pub fn scaled(&self, dpi: u32) -> (i32, i32, i32, i32) {
        (sc(self.x, dpi), sc(self.y, dpi), sc(self.w, dpi), sc(self.h, dpi))
    }
    pub fn hit_rect(&self, id: ControlId, dpi: u32, enabled: bool) -> HitRect {
        let (x, y, w, h) = self.scaled(dpi);
        HitRect { id, x, y, w: w.max(1), h: h.max(1), enabled }
    }
}

// ---- Fonts -----------------------------------------------------------------

#[derive(Clone, Copy)]
pub struct UiFonts {
    pub large: HFONT,
    pub section: HFONT,
    pub bold: HFONT,
    pub body: HFONT,
    pub small: HFONT,
}

// ---- GDI+ drawing helpers (physical px, mirrors paint.rs) -------------------

pub(super) unsafe fn fill_round_rect(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, r: f32, fill: u32) {
    super::paint::fill_round_rect(g, x, y, w, h, r, fill);
}

pub(super) unsafe fn stroke_round_rect(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, r: f32, stroke: u32, width: f32) {
    super::paint::stroke_round_rect(g, x, y, w, h, r, stroke, width);
}

pub(super) unsafe fn fill_ellipse(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, fill: u32) {
    super::paint::fill_round_rect(g, x, y, w, h, (w.min(h) / 2) as f32, fill);
}

pub(super) unsafe fn draw_text_line(
    hdc: HDC,
    font: HFONT,
    color_argb: u32,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    center_x: bool,
) {
    super::paint::draw_text_line(hdc, font, color_argb, text, x, y, w, h, center_x);
}

pub(super) unsafe fn draw_text_wrap(hdc: HDC, font: HFONT, color_argb: u32, text: &str, x: i32, y: i32, w: i32, h: i32) {
    super::paint::draw_text_wrapped(hdc, font, color_argb, text, x, y, w, h);
}

unsafe fn text_width_logical(hdc: HDC, font: HFONT, text: &str, dpi: u32) -> i32 {
    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::SelectObject;
    let enc: Vec<u16> = text.encode_utf16().collect();
    let mut bounds = SIZE { cx: 0, cy: 0 };
    let old = SelectObject(hdc, font);
    let ok = GetTextExtentPoint32W(hdc, enc.as_ptr(), enc.len() as i32, &mut bounds) != 0;
    SelectObject(hdc, old);
    if !ok || dpi == 0 {
        return text.chars().count() as i32 * 7;
    }
    (bounds.cx as i64 * 96 / dpi as i64) as i32
}

/// Standalone styled-button painter (physical px rect) used by `UiCtx::button`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_button_styled(
    g: *mut GpGraphics,
    hdc: HDC,
    font: HFONT,
    dpi: u32,
    theme: &UiTheme,
    style: ButtonStyle,
    phys: (i32, i32, i32, i32),
    label: &str,
    enabled: bool,
    hovered: bool,
    pressed: bool,
) {
    let (x, y, w, h) = phys;
    let radius = sc(theme.radius, dpi) as f32;
    unsafe {
        match style {
            ButtonStyle::HitOnly => {}
            ButtonStyle::Switch { on } => {
                let tw = sc(40, dpi);
                let th = sc(22, dpi);
                let left = x + w - tw;
                let top = y + (h - th) / 2;
                let track = if !enabled {
                    theme.disabled_fill
                } else if on && hovered {
                    theme.primary_hover
                } else if on {
                    theme.accent
                } else if hovered {
                    0xff50_737c
                } else {
                    0xff33_4d58
                };
                fill_round_rect(g, left, top, tw, th, (th / 2) as f32, track);
                let knob = left + if on { tw - th + sc(3, dpi) } else { sc(3, dpi) };
                let ks = (th - sc(6, dpi)).max(1);
                fill_round_rect(g, knob, top + sc(3, dpi), ks, ks, ks as f32, if on { theme.bg } else { theme.ink });
            }
            ButtonStyle::Checkbox { checked } => {
                let size = sc(18, dpi).min(h).max(1);
                let top = y + (h - size) / 2;
                if checked && enabled {
                    fill_round_rect(g, x, top, size, size, sc(4, dpi) as f32, theme.accent);
                    draw_text_line(hdc, font, theme.bg, "✓", x, top, size, size, true);
                } else {
                    fill_round_rect(g, x, top, size, size, sc(4, dpi) as f32, theme.surface);
                    stroke_round_rect(g, x, top, size, size, sc(4, dpi) as f32, theme.border, (dpi as f32 / 96.0 * 1.5).max(1.5));
                }
                if !label.is_empty() {
                    draw_text_line(hdc, font, theme.ink, label, x + sc(28, dpi), y, w - sc(28, dpi), h, false);
                }
            }
            ButtonStyle::Tab { active } => {
                let fg = if active || hovered { theme.accent } else { theme.muted };
                draw_text_line(hdc, font, fg, label, x, y, w, h, true);
                if active {
                    fill_round_rect(g, x + sc(39, dpi), y + h - sc(3, dpi), (w - sc(78, dpi)).max(1), sc(3, dpi), sc(2, dpi) as f32, theme.accent);
                }
            }
            ButtonStyle::Link => {
                let fg = if enabled && hovered { theme.primary_hover } else if enabled { theme.accent } else { theme.disabled_fg };
                draw_text_line(hdc, font, fg, label, x, y, w, h, true);
            }
            ButtonStyle::Ghost => {
                if hovered && enabled {
                    let dy = if pressed { sc(1, dpi) } else { 0 };
                    fill_round_rect(g, x, y + dy, w, h, radius, theme.ghost_hover);
                }
                let fg = if enabled { theme.ghost_fg } else { theme.disabled_fg };
                draw_text_line(hdc, font, fg, label, x, y, w, h, true);
            }
            ButtonStyle::Primary | ButtonStyle::Secondary | ButtonStyle::Danger | ButtonStyle::Pill { .. } => {
                let dy = if pressed && enabled { sc(1, dpi) } else { 0 };
                let (fill, border, fg) = if !enabled {
                    (theme.disabled_fill, Some(theme.border), theme.disabled_fg)
                } else {
                    match style {
                        ButtonStyle::Primary => {
                            let f = if pressed { theme.primary_pressed } else if hovered { theme.primary_hover } else { theme.primary_fill };
                            (f, None, theme.primary_fg)
                        }
                        ButtonStyle::Danger => {
                            let f = if pressed { theme.danger_pressed } else if hovered { theme.danger_hover } else { theme.danger_fill };
                            (f, None, theme.danger_fg)
                        }
                        ButtonStyle::Pill { active } => {
                            if active {
                                (theme.accent, None, theme.bg)
                            } else if hovered {
                                (theme.secondary_hover, Some(theme.border), theme.ink)
                            } else {
                                (theme.secondary_fill, Some(theme.secondary_border), theme.secondary_fg)
                            }
                        }
                        _ => {
                            let f = if pressed { theme.secondary_pressed } else if hovered { theme.secondary_hover } else { theme.secondary_fill };
                            (f, Some(theme.secondary_border), theme.secondary_fg)
                        }
                    }
                };
                let r = if matches!(style, ButtonStyle::Pill { .. }) { (h / 2) as f32 } else { radius };
                if fill != 0 {
                    fill_round_rect(g, x, y + dy, w, h, r, fill);
                }
                if let Some(b) = border {
                    stroke_round_rect(g, x, y + dy, w, h, r, b, (dpi as f32 / 96.0).max(1.0));
                }
                draw_text_line(hdc, font, fg, label, x, y + dy, w, h, true);
            }
        }
    }
}

pub(super) fn draw_badge(g: *mut GpGraphics, hdc: HDC, font: HFONT, dpi: u32, theme: &UiTheme, phys: (i32, i32, i32, i32), text: &str, tone: BadgeTone) {
    let (x, y, w, h) = phys;
    let (fill, fg) = tone.color(theme);
    unsafe {
        fill_round_rect(g, x, y, w, h, (h / 2) as f32, fill);
        draw_text_line(hdc, font, fg, text, x, y, w, h, true);
    }
    let _ = dpi;
}

pub(super) fn draw_card(g: *mut GpGraphics, dpi: u32, theme: &UiTheme, phys: (i32, i32, i32, i32), accent: Option<u32>) {
    let (x, y, w, h) = phys;
    unsafe {
        fill_round_rect(g, x, y, w, h, sc(theme.radius, dpi) as f32, theme.surface);
        stroke_round_rect(g, x, y, w, h, sc(theme.radius, dpi) as f32, accent.unwrap_or(theme.border), (dpi as f32 / 96.0).max(1.0));
    }
}

pub(super) fn draw_status_dot(g: *mut GpGraphics, dpi: u32, cx: i32, cy: i32, r: i32, fill: u32) {
    let (px, py, pr) = (sc(cx, dpi), sc(cy, dpi), sc(r, dpi).max(1));
    unsafe { fill_ellipse(g, px - pr, py - pr, pr * 2, pr * 2, fill) };
}

// ---- UiCtx -----------------------------------------------------------------

pub struct UiCtx<'a> {
    pub g: *mut GpGraphics,
    pub hdc: HDC,
    pub dpi: u32,
    pub theme: &'a UiTheme,
    pub fonts: &'a UiFonts,
    pub hovered: Option<ControlId>,
    pub pressed: Option<ControlId>,
    pub busy: bool,
    pub hit_rects: &'a mut Vec<HitRect>,
}

impl<'a> UiCtx<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        g: *mut GpGraphics,
        hdc: HDC,
        dpi: u32,
        theme: &'a UiTheme,
        fonts: &'a UiFonts,
        hovered: Option<ControlId>,
        pressed: Option<ControlId>,
        busy: bool,
        hit_rects: &'a mut Vec<HitRect>,
    ) -> Self {
        Self { g, hdc, dpi, theme, fonts, hovered, pressed, busy, hit_rects }
    }

    fn font_for(&self, style: ButtonStyle, rect: Rect) -> HFONT {
        if matches!(style, ButtonStyle::Primary | ButtonStyle::Danger) && rect.h > 40 {
            self.fonts.section
        } else {
            self.fonts.bold
        }
    }

    pub fn button(&mut self, id: ControlId, style: ButtonStyle, rect: Rect, label: &str, enabled: bool) -> Rect {
        let enabled = enabled && !self.busy;
        let hovered = self.hovered == Some(id);
        let pressed = self.pressed == Some(id) && enabled;
        draw_button_styled(
            self.g, self.hdc, self.font_for(style, rect), self.dpi, self.theme, style, rect.scaled(self.dpi), label,
            enabled, hovered, pressed,
        );
        self.hit_rects.push(rect.hit_rect(id, self.dpi, enabled));
        rect
    }

    /// Draws a pill badge and returns the logical width consumed (text + padding).
    pub fn badge(&mut self, rect: Rect, text: &str, tone: BadgeTone) -> i32 {
        let consumed = (unsafe { text_width_logical(self.hdc, self.fonts.small, text, self.dpi) } + 24).max(1);
        let draw_w = if rect.w > 0 { rect.w.min(consumed) } else { consumed };
        draw_badge(self.g, self.hdc, self.fonts.small, self.dpi, self.theme, rect.with_w(draw_w).scaled(self.dpi), text, tone);
        draw_w
    }

    pub fn badge_auto(&mut self, x: i32, y: i32, h: i32, text: &str, tone: BadgeTone) -> i32 {
        let w = unsafe { text_width_logical(self.hdc, self.fonts.small, text, self.dpi) } + 24;
        self.badge(Rect::new(x, y, w, h), text, tone)
    }

    pub fn card(&mut self, rect: Rect) {
        draw_card(self.g, self.dpi, self.theme, rect.scaled(self.dpi), None);
    }

    pub fn card_accent(&mut self, rect: Rect, border_color: u32) {
        draw_card(self.g, self.dpi, self.theme, rect.scaled(self.dpi), Some(border_color));
    }

    pub fn status_dot(&mut self, cx: i32, cy: i32, r: i32, tone: BadgeTone) {
        let (fill, _) = tone.color(self.theme);
        draw_status_dot(self.g, self.dpi, cx, cy, r, fill);
    }

    pub fn text_line(&mut self, font: HFONT, color: u32, rect: Rect, text: &str, center: bool) {
        let (x, y, w, h) = rect.scaled(self.dpi);
        unsafe { draw_text_line(self.hdc, font, color, text, x, y, w, h, center) }
    }

    pub fn text_wrap(&mut self, font: HFONT, color: u32, rect: Rect, text: &str) {
        let (x, y, w, h) = rect.scaled(self.dpi);
        unsafe { draw_text_wrap(self.hdc, font, color, text, x, y, w, h) }
    }

    pub fn measure(&self, font: HFONT, text: &str) -> i32 {
        unsafe { text_width_logical(self.hdc, font, text, self.dpi) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_takes_and_insets() {
        let r = Rect::new(10, 20, 200, 100);
        assert_eq!(r.right(), 210);
        assert_eq!(r.bottom(), 120);
        assert_eq!(r.inset(5), Rect::new(15, 25, 190, 90));
        assert_eq!(r.inset_xy(3, 7), Rect::new(13, 27, 194, 86));
        let (top, rest) = r.take_top(30, 5);
        assert_eq!(top, Rect::new(10, 20, 200, 30));
        assert_eq!(rest, Rect::new(10, 55, 200, 65));
        let (above, bot) = r.take_bottom(25, 5);
        assert_eq!(bot, Rect::new(10, 95, 200, 25));
        assert_eq!(above.h, 70);
        let (l, rr) = r.take_left(50, 4);
        assert_eq!(l.w, 50);
        assert_eq!(rr.x, 64);
        assert_eq!(rr.w, 146);
        let (ll, right) = r.take_right(40, 4);
        assert_eq!(right.x, 170);
        assert_eq!(ll.w, 156);
        assert_eq!(r.with_w(9).w, 9);
        assert_eq!(r.with_h(9).h, 9);
        // Clamps never go negative.
        let (_, rest2) = r.take_top(500, 5);
        assert_eq!(rest2.h, 0);
    }
}
