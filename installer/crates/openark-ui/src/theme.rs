//! OpenARK's look: Barlow type (the same as openark.noisemakerjon.com), slate
//! surfaces, one amber for "get in the game", cyan for what OpenARK itself adds.
//! Square corners, no glows, no drop shadows.

use rune::tok::TextStyle;
use rune::{Color, Cursor, El, Family, Icon, col, el, hex, icon, row, text};

use crate::model::{Action, UiModel};

pub const FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Barlow-Regular.ttf"),
    include_bytes!("../assets/fonts/Barlow-Medium.ttf"),
    include_bytes!("../assets/fonts/Barlow-SemiBold.ttf"),
    include_bytes!("../assets/fonts/BarlowCondensed-SemiBold.ttf"),
    include_bytes!("../assets/fonts/BarlowCondensed-Bold.ttf"),
];
pub const SANS: &str = "Barlow";
pub const DISPLAY: &str = "Barlow Condensed";

/// sRGB `#rrggbb` / `#rrggbbaa`.
pub fn c(s: &str) -> Color {
    hex(s).unwrap_or(Color::BLACK)
}

pub fn bg() -> Color {
    c("#0b0f12")
}
pub fn panel() -> Color {
    c("#11171b")
}
pub fn raised() -> Color {
    c("#1a2328")
}
pub fn line() -> Color {
    c("#242f36")
}
pub fn ink() -> Color {
    c("#eef2f3")
}
pub fn ink2() -> Color {
    c("#b3c0c5")
}
pub fn ink3() -> Color {
    c("#7a8a92")
}
pub fn amber() -> Color {
    c("#eaa23a")
}
pub fn amber_ink() -> Color {
    c("#181004")
}
pub fn cyan() -> Color {
    c("#74d6e6")
}
pub fn good() -> Color {
    c("#8fc97a")
}
pub fn warn() -> Color {
    c("#e8c15a")
}
pub fn bad() -> Color {
    c("#e8806b")
}

/// Body text.
pub fn t(s: impl Into<String>, size: f32, color: Color) -> El {
    text(s.into()).font(TextStyle::new(size, 400.0)).color(color)
}

/// Medium (500) body text.
pub fn tm(s: impl Into<String>, size: f32, color: Color) -> El {
    text(s.into()).font(TextStyle::new(size, 500.0)).color(color)
}

/// Semibold body text.
pub fn tb(s: impl Into<String>, size: f32, color: Color) -> El {
    text(s.into()).font(TextStyle::new(size, 600.0)).color(color)
}

/// Condensed headline type.
pub fn head(s: impl Into<String>, size: f32, color: Color) -> El {
    text(s.into())
        .font(TextStyle::new(size, 700.0).family(Family::Named(DISPLAY)))
        .color(color)
}

/// Condensed semibold, for list names and buttons.
pub fn name(s: impl Into<String>, size: f32, color: Color) -> El {
    text(s.into())
        .font(TextStyle::new(size, 600.0).family(Family::Named(DISPLAY)))
        .color(color)
}

/// Paragraph that wraps inside its parent.
pub fn para(s: impl Into<String>, size: f32, color: Color) -> El {
    t(s, size, color).wrap().w_full().min_w(0.0)
}

/// Ping colour: what a player would call good, playable, or bad.
pub fn ping_color(ms: Option<u32>) -> Color {
    match ms {
        Some(0..=80) => good(),
        Some(81..=160) => warn(),
        Some(_) => bad(),
        None => ink3(),
    }
}

fn pressable(el: El, key: &str, label: &str, action: Action) -> El {
    el.key(key.to_string())
        .role("button")
        .label(label.to_string())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .press(Color::BLACK.alpha(0.18))
        .on_press(move |m: &mut UiModel| m.push(action.clone()))
}

/// Any element made clickable.
pub fn clickable(el: El, key: &str, label: &str, action: Action) -> El {
    pressable(el, key, label, action).hover(Color::WHITE.alpha(0.05))
}

/// The one amber button on a screen.
pub fn primary(key: &str, label: &str, ic: Option<&'static Icon>, h: f32, action: Action) -> El {
    let mut b = row()
        .h(h)
        .px((h * 0.55).round())
        .radius(2.0)
        .fill(amber())
        .center()
        .gap(10.0);
    if let Some(i) = ic {
        b = b.child(icon(i, h * 0.34).color(amber_ink()));
    }
    let b = b.child(head(label.to_uppercase(), (h * 0.44).round(), amber_ink()));
    pressable(b, key, label, action).hover(Color::WHITE.alpha(0.18))
}

/// Outlined button for everything else.
pub fn button(key: &str, label: &str, ic: Option<&'static Icon>, h: f32, action: Action) -> El {
    let mut b = row()
        .h(h)
        .px((h * 0.42).round())
        .radius(2.0)
        .border(1.0, c("#ffffff3d"))
        .fill(c("#0b0f1299"))
        .center()
        .gap(8.0);
    if let Some(i) = ic {
        b = b.child(icon(i, h * 0.40).color(ink()));
    }
    let b = b.child(tm(label, (h * 0.36).clamp(12.0, 15.0).round(), ink()));
    pressable(b, key, label, action).hover(Color::WHITE.alpha(0.09))
}

/// Text that acts.
pub fn link(key: &str, label: &str, size: f32, color: Color, action: Action) -> El {
    let b = row().h(size + 12.0).center_y().child(tm(label, size, color));
    pressable(b, key, label, action).hover(Color::WHITE.alpha(0.07))
}

/// Small square-cornered tag (Featured, BattlEye, PvE).
pub fn tag(label: &str, color: Color) -> El {
    row()
        .h(18.0)
        .px(6.0)
        .radius(2.0)
        .border(1.0, color.alpha(0.55))
        .center()
        .child(tb(label, 11.0, color))
}

/// An on/off chip used by filters.
pub fn chip(key: &str, label: &str, on: bool, action: Action) -> El {
    let b = row()
        .h(30.0)
        .px(11.0)
        .radius(2.0)
        .center()
        .border(1.0, if on { amber() } else { line() })
        .fill(if on { c("#eaa23a22") } else { panel() })
        .child(tm(label, 13.0, if on { amber() } else { ink2() }));
    pressable(b, key, label, action).hover(Color::WHITE.alpha(0.05))
}

/// Labelled value, stacked: the way a server browser shows facts.
pub fn fact(label: &str, value: impl Into<String>, value_color: Color) -> El {
    col()
        .gap(1.0)
        .child(t(label, 12.0, ink3()))
        .child(name(value, 21.0, value_color))
}

/// Thin progress bar; `None` draws an empty track (still counting).
pub fn bar(fraction: Option<f32>, w: f32, h: f32) -> El {
    let fill = (w * fraction.unwrap_or(0.0)).round();
    row()
        .w(w)
        .h(h)
        .fill(c("#ffffff1f"))
        .child(el().w(fill).h(h).fill(amber()))
}

pub fn hairline() -> El {
    el().w_full().h(1.0).fill(line())
}

pub fn vline(h: f32) -> El {
    el().w(1.0).h(h).fill(c("#ffffff24"))
}

/// The OpenARK implant mark.
pub static IMPLANT: Icon = Icon {
    name: "openark-implant",
    view: 100.0,
    body: r##"<g transform="translate(6,0)">
<path fill="#0b3846" stroke="#86e4eb" stroke-width="2" d="M44 2 84 50 44 98 4 50Z"/>
<path fill="#9bc0c7" fill-rule="evenodd" d="M44 2 84 50 44 98 4 50ZM44 19 68 50 44 81 20 50Z"/>
<path fill="#213b48" d="M44 2 75 50 68 50 44 19ZM4 50H20L44 81V98Z"/>
<path fill="#e4ffff" d="M4 50 44 2 13 50ZM84 50 44 98 75 50Z"/>
<path fill="#62ffff" d="M44 26 62 50 44 74 26 50Z"/>
<path fill="#05819d" d="M44 26V74L62 50Z"/>
<path fill="#00c9e1" d="M26 50H62L44 74Z"/>
<path fill="#efffff" d="M44 26V50H26Z"/>
</g>"##,
};

macro_rules! line_icon {
    ($id:ident, $d:literal) => {
        pub static $id: Icon = Icon {
            name: stringify!($id),
            view: 24.0,
            body: concat!(
                r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="square" d=""#,
                $d,
                r#""/>"#
            ),
        };
    };
}

pub static PLAY: Icon = Icon {
    name: "play",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M6 4l15 8-15 8Z"/>"#,
};
pub static STAR_ON: Icon = Icon {
    name: "star-on",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M12 2.5l2.9 6.2 6.6.8-4.9 4.6 1.3 6.6-5.9-3.3-5.9 3.3 1.3-6.6-4.9-4.6 6.6-.8Z"/>"#,
};
line_icon!(STAR, "M12 3.5l2.6 5.6 6 .7-4.4 4.2 1.2 6-5.4-3-5.4 3 1.2-6-4.4-4.2 6-.7Z");
line_icon!(GEAR, "M12 8.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7ZM12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9 7 7M17 17l2.1 2.1M4.9 19.1 7 17M17 7l2.1-2.1");
line_icon!(SEARCH, "M10.5 4a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13ZM15.5 15.5 21 21");
line_icon!(LOCK, "M6 11h12v10H6ZM8.5 11V7.5a3.5 3.5 0 0 1 7 0V11");
line_icon!(CHECK, "M4 12.5l5 5L20 6.5");
line_icon!(REFRESH, "M20 11a8 8 0 1 0-2 6M20 4v7h-7");
line_icon!(DOWN, "M12 3v12M7 11l5 5 5-5M4 21h16");
