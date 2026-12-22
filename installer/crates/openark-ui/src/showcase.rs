//! What OpenARK adds, as a row of picture cards under the home page. The wheel, a mouse drag,
//! the arrows or a controller move along it, and a card opens for more.

use rune::{Drag, El, Phase, Tx, col, el, row, spacer};

use crate::content::{FEATURES, Feature};
use crate::model::{Action, UiModel};
use crate::theme::*;
use crate::widgets::picture;

/// Key of the scrolling strip.
pub const STRIP: &str = "showcase";

const GAP: f32 = 14.0;
/// Height of the heading row, and of the words under a card's picture.
const HEADING: f32 = 46.0;
pub const WORDS: f32 = 66.0;

/// Card width in a short window, or when the screen above has more to say.
pub const COMPACT: f32 = 232.0;

/// Card width for a window: bigger on big screens, smaller when the window is short.
pub fn card_width(w: f32, h: f32) -> f32 {
    if h < 700.0 { COMPACT } else { (w / 4.1).clamp(280.0, 440.0) }
}

/// Height the whole band takes for cards this wide.
fn height(card_w: f32) -> f32 {
    HEADING + card_w * 0.625 + WORDS + 14.0
}

/// The feature's picture. "Mods while you join" shows the art of the server's own mods.
fn art(s: &UiModel, f: &Feature, w: f32, h: f32) -> El {
    if f.id != "mods" {
        return picture(s.art.get(&format!("card-{}", f.id)), w, h, f.name);
    }
    let mut mods: Vec<_> = s.current().map(|server| s.server_mods(server)).unwrap_or_default();
    if mods.iter().filter(|m| s.art.get(&m.art_key()).is_some()).count() < 4 {
        mods = s.popular_mods.iter().filter_map(|id| s.mods.get(id)).collect();
    }
    let tiles: Vec<_> = mods.iter().filter_map(|m| s.art.get(&m.art_key())).take(4).collect();
    let (tile_w, tile_h) = (w / 2.0, h / 2.0);
    let mut grid = col().w(w).h(h).fill(c("#05080a"));
    for pair in tiles.chunks(2) {
        grid = grid.child(row().children(pair.iter().map(|art| picture(Some(art), tile_w, tile_h, f.name))));
    }
    if tiles.is_empty() {
        grid = grid.center().child(head(f.name.to_uppercase(), 24.0, ink3()));
    }
    grid
}

fn where_tag(f: &Feature) -> El {
    if f.needs_server { tag("OpenARK servers", cyan()) } else { tag("Any server", good()) }
}

fn card(s: &UiModel, i: usize, f: &Feature, w: f32) -> El {
    let focused = s.feature_focus == i;
    let pic_h = (w * 0.625).round();
    let card = col()
        .w(w)
        .radius(3.0)
        .clip_rounded(3.0)
        .fill(panel())
        .border(1.0, if focused { amber() } else { line() })
        .child(art(s, f, w, pic_h))
        .child(
            col()
                .w_full()
                .h(WORDS)
                .px(12.0)
                .pt(8.0)
                .gap(2.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(name(f.name, 20.0, ink()).truncate().min_w(0.0))
                        .child(spacer())
                        .child(t(if f.needs_server { "OpenARK servers" } else { "" }, 11.5, cyan())),
                )
                .child(para(f.line, 12.5, ink2()).max_lines(2).w_full()),
        );
    clickable(card, &format!("feature-{}", f.id), f.name, Action::OpenFeature(i))
}

/// A heading arrow: moves the strip most of a screen.
fn arrow(key: &str, label: &str, glyph: &str, direction: f32) -> El {
    row()
        .key(key.to_string())
        .role("button")
        .label(label.to_string())
        .focusable(true)
        .size(34.0, 30.0)
        .center()
        .radius(2.0)
        .border(1.0, line())
        .cursor(rune::Cursor::Pointer)
        .hover(c("#ffffff14"))
        .child(head(glyph, 22.0, ink()))
        .on_press(move |_: &mut UiModel, tx: &mut Tx| {
            tx.read_scroll_offset(STRIP, move |_: &mut UiModel, pos, tx| {
                if let Some(p) = pos {
                    tx.scroll_to(STRIP, p.offset[0] + direction * p.viewport[0] * 0.8, 0.0);
                }
            });
        })
}

/// The heading with its arrows, and the strip. `extra` is a card after the features.
pub fn band(s: &UiModel, card_w: f32, note: &str, extra: Option<El>) -> El {
    let cards = row()
        .gap(GAP)
        .px(20.0)
        .children(FEATURES.iter().enumerate().map(|(i, f)| card(s, i, f, card_w)))
        .children(extra);
    let strip = el()
        .key(STRIP)
        .w_full()
        .h(card_w * 0.625 + WORDS + 2.0)
        .scroll_x()
        .scroll_x_wheel(true)
        .claims_drag_axis(true)
        .on_drag(|m: &mut UiModel, d: &mut Drag, tx: &mut Tx| match d.phase {
            Phase::Down => {
                m.strip_grab = None;
                tx.read_scroll_offset(STRIP, |m: &mut UiModel, pos, _| m.strip_grab = pos.map(|p| p.offset[0]));
            }
            Phase::Move => {
                if let Some(from) = m.strip_grab {
                    tx.scroll_to_instant(STRIP, from - d.dx, 0.0);
                }
            }
            _ => m.strip_grab = None,
        })
        .child(cards);
    let heading = row()
        .w_full()
        .h(HEADING)
        .px(20.0)
        .gap(10.0)
        .center_y()
        .child(head("WHAT OPENARK ADDS", 22.0, ink()))
        .child(t(note.to_string(), 13.0, ink3()))
        .child(spacer())
        .child(arrow("showcase-back", "Earlier features", "‹", -1.0))
        .child(arrow("showcase-next", "More features", "›", 1.0));
    col()
        .key("features")
        .w_full()
        .h(height(card_w))
        .fill(c("#0a0d10"))
        .border_sides([1.0, 0.0, 0.0, 0.0], line())
        .child(heading)
        .child(strip)
}

/// The opened card, over a dimmed screen. Escape, B or a click outside closes it.
pub fn detail(s: &UiModel, i: usize, w: f32, h: f32) -> Option<El> {
    let f = FEATURES.get(i)?;
    let card_w = (w - 160.0).min((h - 250.0) * 1.6).clamp(360.0, 920.0).round();
    let step = |key: &str, label: &str, to: usize| button(key, label, None, 34.0, Action::OpenFeature(to));
    let mut foot = row().w_full().gap(10.0).center_y().child(where_tag(f)).child(spacer());
    if i > 0 {
        foot = foot.child(step("feature-previous", "Previous", i - 1));
    }
    if i + 1 < FEATURES.len() {
        foot = foot.child(step("feature-following", "Next", i + 1));
    }
    foot = foot.child(button("feature-close", "Close", None, 34.0, Action::CloseFeature));
    let panel_card = col()
        .w(card_w)
        .radius(3.0)
        .clip_rounded(3.0)
        .fill(panel())
        .border(1.0, line())
        .child(art(s, f, card_w, (card_w * 0.625).round()))
        .child(
            col()
                .w_full()
                .px(20.0)
                .py(14.0)
                .gap(8.0)
                .child(head(f.name.to_uppercase(), 30.0, ink()))
                .child(para(f.detail, 14.0, ink2()).w_full())
                .child(foot),
        );
    Some(
        col()
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .fill(c("#000000cc"))
            .modal(true, |m: &mut UiModel| m.push(Action::CloseFeature))
            .child(panel_card),
    )
}
