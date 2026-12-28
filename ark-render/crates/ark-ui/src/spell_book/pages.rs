//! The two open pages of the held Dino Book: the dino on the left, its numbers on the right and a box
//! along the bottom for each dino the book carries, drawn onto the paper of the book in the survivor's
//! hands. All three books are old paper from ARK's explorer notes, written in ink.
//!
//! Each page is laid out on [`PAGE_W`] x [`PAGE_H`] and then mapped onto the four screen corners of
//! the real page, so it leans and turns with the book.

use super::{BookModel, Line, SpellEntry};
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use crate::geom::{FontKind, quad_tris};
use crate::tex::{ArkUiTex, tex_ref};

pub const PAGE_W: f32 = 600.0;
pub const PAGE_H: f32 = 800.0;

/// A page's corners on screen: top left, top right, bottom right, bottom left.
pub type Quad = [[f32; 2]; 4];

const INK: Color = Color::hex(0x2A1B10, 1.0);
const INK_SOFT: Color = Color::hex(0x55402A, 1.0);

/// The clean, aged part of the explorer note's paper, as `[u0, v0, u1, v1]`.
const PAPER_UV: [f32; 4] = [0.715, 0.56, 0.875, 0.91];

/// The wash a stat's bar is painted with: dull inks, light enough to write over.
fn wash(label: &str) -> Color {
    Color::hex(
        match label {
            "Health" => 0xA8523C,
            "Stamina" => 0x5F8079,
            "Food" => 0xB08444,
            "Torpor" => 0x7D5E7A,
            "Weight" => 0x8A6E4B,
            "Oxygen" => 0x66819A,
            "Melee" => 0x94452F,
            _ => 0x6F7F4E,
        },
        0.62,
    )
}

/// The least height a row reads at on its own, and the height of one of two to a row.
const ROW: f32 = 44.0;
const CELL: f32 = 52.0;
/// A stat bar and the gap under it.
const GAUGE: f32 = 36.0;

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
}

/// Drawing in page coordinates.
struct Page<'a> {
    list: &'a mut DrawList,
    /// Which book this is: the better books' paper is paler.
    tier: u8,
}

impl Page<'_> {
    fn fill(&mut self, [x, y, w, h]: [f32; 4], c: Color) {
        self.list.fill_rect(x, y, w, h, c);
    }

    /// One line of ARK lettering, `size` the cap height it reads at.
    fn text(&mut self, x: f32, y: f32, text: &str, style: TextStyle, size: f32, color: Color, align: TextAlign) {
        if text.is_empty() {
            return;
        }
        // ARK's fonts are ~30 px tall before `ue4_font_scalar`.
        let scale = size / (30.0 * style.ue4_font_scalar());
        let font = if style == TextStyle::HeaderGoBold { FontKind::Big } else { FontKind::Small };
        // Ink has no drop shadow.
        self.list.cmds.push(DrawCmd::Text { x, y, text: text.to_string(), font, style, scale, color, align, center_y: true, shadow: false });
    }

    /// The paper itself, in strips so it bends into the page's shape without creasing.
    fn sheet(&mut self, side: Side) {
        const COLS: usize = 6;
        const ROWS: usize = 8;
        let [u0, v0, u1, v1] = PAPER_UV;
        // The left page is the same paper turned over, so the two do not repeat each other.
        let (u0, u1) = if side == Side::Left { (u1, u0) } else { (u0, u1) };
        let tex = tex_ref(ArkUiTex::OldPaper);
        let tint = Color::hex(match self.tier { 0 | 1 => 0xE4D2AE, 2 => 0xEAE0C4, _ => 0xF2EADA }, 1.0);
        let mut tris = Vec::with_capacity(COLS * ROWS * 2);
        for row in 0..ROWS {
            for col in 0..COLS {
                let at = |i: usize, n: usize| i as f32 / n as f32;
                let (a, b, c, d) = (at(col, COLS), at(row, ROWS), at(col + 1, COLS), at(row + 1, ROWS));
                let lerp = |from: f32, to: f32, k: f32| from + (to - from) * k;
                tris.extend(quad_tris(
                    a * PAGE_W,
                    b * PAGE_H,
                    (c - a) * PAGE_W,
                    (d - b) * PAGE_H,
                    lerp(u0, u1, a),
                    lerp(v0, v1, b),
                    lerp(u0, u1, c),
                    lerp(v0, v1, d),
                    tint,
                ));
            }
        }
        self.list.draw_fcanvas_tris(tris, tex, BlendMode::Translucent);
        // Years of thumbs: the edges have browned.
        for (x, y, w, h, along_x, outer_first) in [(0.0, 0.0, PAGE_W, 34.0, false, true), (0.0, PAGE_H - 34.0, PAGE_W, 34.0, false, false), (if side == Side::Left { 0.0 } else { PAGE_W - 34.0 }, 0.0, 34.0, PAGE_H, true, side == Side::Left)] {
            let dark = Color::hex(0x5A3B1C, 0.3);
            let clear = Color::hex(0x5A3B1C, 0.0);
            let mut edge = quad_tris(x, y, w, h, 0.0, 0.0, 1.0, 1.0, clear);
            for t in &mut edge {
                for (pos, col) in [(t.v0_pos, &mut t.v0_color), (t.v1_pos, &mut t.v1_color), (t.v2_pos, &mut t.v2_color)] {
                    let (at, lo, hi) = if along_x { (pos[0], x, x + w) } else { (pos[1], y, y + h) };
                    if (at - if outer_first { lo } else { hi }).abs() < 0.5 {
                        *col = dark.to_linear();
                    }
                }
            }
            self.list.draw_fcanvas_tris(edge.to_vec(), TextureRef::White, BlendMode::Translucent);
        }
        // The page dips into the spine.
        let (near, far) = (Color::rgba(0.0, 0.0, 0.0, 0.38), Color::rgba(0.0, 0.0, 0.0, 0.0));
        let (x, left, right) = if side == Side::Left { (PAGE_W - 60.0, far, near) } else { (0.0, near, far) };
        let mut shade = quad_tris(x, 0.0, 60.0, PAGE_H, 0.0, 0.0, 1.0, 1.0, left);
        for t in &mut shade {
            for (pos, col) in [(t.v0_pos, &mut t.v0_color), (t.v1_pos, &mut t.v1_color), (t.v2_pos, &mut t.v2_color)] {
                if pos[0] > x + 30.0 {
                    *col = right.to_linear();
                }
            }
        }
        self.list.draw_fcanvas_tris(shade.to_vec(), TextureRef::White, BlendMode::Translucent);
    }

    /// An inked frame.
    fn frame(&mut self, [x, y, w, h]: [f32; 4], t: f32, c: Color) {
        self.fill([x, y, w, t], c);
        self.fill([x, y + h - t, w, t], c);
        self.fill([x, y, t, h], c);
        self.fill([x + w - t, y, t, h], c);
    }

    /// A stat as a bar ruled in ink and washed with colour, its name and number written on it.
    fn bar(&mut self, r: [f32; 4], label: &str, value: &str, (cur, max): (f32, f32)) {
        let [x, y, w, h] = r;
        self.fill(r, Color::hex(0x6B5236, 0.14));
        let frac = if max > 0.0 { (cur / max).clamp(0.0, 1.0) } else { 0.0 };
        if frac > 0.0 {
            self.fill([x, y, w * frac, h], wash(label));
        }
        self.frame(r, 2.0, Color::hex(0x2A1B10, 0.8));
        let size = h * 0.64;
        self.text(x + 10.0, y + h * 0.5, label, TextStyle::UiSemiBold, size, INK, TextAlign::Left);
        self.text(x + w - 10.0, y + h * 0.5, value, TextStyle::StatValue, size, INK, TextAlign::Right);
    }

    /// One written row: name, value, and a ruled line under them. `h` is its height.
    fn stat(&mut self, y: f32, h: f32, label: &str, value: &str) {
        let size = (h * 0.55).min(26.0);
        let mid = y + h * 0.45;
        self.text(48.0, mid, label, TextStyle::UiSemiBold, size, INK_SOFT, TextAlign::Left);
        self.text(PAGE_W - 48.0, mid, value, TextStyle::StatValue, size, INK, TextAlign::Right);
        self.fill([48.0, y + h - 3.0, PAGE_W - 96.0, 1.5], Color::hex(0x2A1B10, 0.25));
    }

    /// Bars from `y` down, then the rest written as rows in the height down to `end`; a book that
    /// says more than fits a row each writes them two to a row.
    fn lines(&mut self, mut y: f32, end: f32, lines: &[Line]) {
        for line in lines {
            let Some(gauge) = line.gauge else { continue };
            self.bar([48.0, y, PAGE_W - 96.0, GAUGE - 6.0], &line.label, &line.value, gauge);
            y += GAUGE;
        }
        y += 6.0;
        let rows: Vec<_> = lines.iter().filter(|l| l.gauge.is_none()).collect();
        let room = end - y;
        if room / rows.len().max(1) as f32 >= ROW {
            let step = (room / rows.len().max(1) as f32).min(54.0);
            for line in rows {
                self.stat(y, step, &line.label, &line.value);
                y += step;
            }
            return;
        }
        let down = rows.len().div_ceil(2);
        let step = (room / down as f32).min(CELL);
        for (i, line) in rows.iter().enumerate() {
            let (x, top) = (48.0 + (i / down) as f32 * 260.0, y + (i % down) as f32 * step);
            self.text(x, top + step * 0.27, &line.label, TextStyle::UiSemiBold, step * 0.38, INK_SOFT, TextAlign::Left);
            self.text(x, top + step * 0.68, &line.value, TextStyle::StatValue, step * 0.46, INK, TextAlign::Left);
            self.fill([x, top + step - 3.0, 244.0, 1.5], Color::hex(0x2A1B10, 0.25));
        }
    }

    fn keycap(&mut self, x: f32, y: f32, key: &str) -> f32 {
        let w = 26.0 + key.len() as f32 * 13.0;
        self.frame([x, y, w, 34.0], 3.0, INK);
        self.text(x + w * 0.5, y + 17.0, key, TextStyle::UiSemiBold, 22.0, INK, TextAlign::Center);
        w
    }

    /// The species' own picture, inked: its symbol.
    fn inked(&mut self, [x, y, w, h]: [f32; 4], tex: TextureRef, strength: f32) {
        self.list.draw_textured_rect(x, y, w, h, 0.5, 0.5, 0.5, 0.5, 0.0, Color::hex(0x2A1B10, strength), tex);
    }

    /// One box for each dino the book carries, with its picture, the shown one in the middle; above
    /// them the key that moves the row on, and how to set the middle one down.
    fn boxes(&mut self, m: &BookModel, at: usize) {
        let cap = m.max_capacity.max(1);
        let carried: Vec<&SpellEntry> = m.entries.iter().filter(|e| e.in_book).collect();
        let shown = m.entries.get(at);
        // The shown dino's own box, or for one the book does not carry the box it would go in.
        let held = shown.and_then(|e| carried.iter().position(|c| c.spell_id == e.spell_id));
        let focus = held.unwrap_or_else(|| carried.len().min(cap - 1));
        let mid = cap / 2;
        let step = (PAGE_W - 56.0) / cap as f32;
        let side = step - 8.0;
        let top = 612.0;
        for slot in 0..cap {
            let which = (focus + slot + cap - mid) % cap;
            let x = 28.0 + slot as f32 * step + 4.0;
            let selected = slot == mid;
            let grow = if selected { 6.0 } else { 0.0 };
            let r = [x - grow * 0.5, top - grow, side + grow, side + grow];
            self.fill(r, Color::hex(0x6B5236, if selected { 0.26 } else { 0.12 }));
            self.frame(r, if selected { 4.0 } else { 2.0 }, Color::hex(0x2A1B10, if selected { 1.0 } else { 0.65 }));
            let Some(e) = carried.get(which) else { continue };
            let picture = [r[0] + 6.0, r[1] + 6.0, r[2] - 12.0, r[3] - 12.0];
            match m.icons.get(&e.spell_id) {
                Some(&tex) => self.inked(picture, tex, 0.95),
                // Until ARK has the picture loaded the box is named.
                None => self.text(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5, &e.species_name, TextStyle::UiSemiBold, side * 0.16, INK, TextAlign::Center),
            }
        }
        if m.entries.len() > 1 {
            // R, and an arrow to the right of it.
            let y = top - 50.0;
            let w = self.keycap(PAGE_W * 0.5 - 46.0, y, "R");
            let x = PAGE_W * 0.5 - 46.0 + w + 8.0;
            self.fill([x, y + 14.0, 38.0, 6.0], INK);
            for i in 0..12 {
                let half = 13.0 - i as f32;
                self.fill([x + 38.0 + i as f32 * 1.5, y + 17.0 - half, 1.5, half * 2.0], INK);
            }
        }
        let say = match shown {
            Some(e) if e.in_book => "Right Click to Place",
            Some(_) if carried.len() >= cap => "Clear a slot in your dino book",
            _ => "Left Click a tame to take it in",
        };
        let size = if held.is_some() { 40.0 } else { 30.0 };
        self.text(PAGE_W * 0.5, top + side + 46.0, say, TextStyle::HeaderGoBold, size, INK, TextAlign::Center);
    }

    /// The six colour regions with their ARK colour IDs.
    fn swatches(&mut self, y: f32, e: &SpellEntry) {
        for (i, swatch) in e.color_regions.iter().enumerate() {
            let x = 48.0 + i as f32 * 85.0;
            self.fill([x, y, 79.0, 40.0], Color::hex(0x2A1B10, 0.5));
            let Some(s) = swatch else { continue };
            if let Some(c) = s.color {
                self.fill([x + 4.0, y + 4.0, 71.0, 32.0], c);
            }
            self.text(x + 39.5, y + 20.0, &format!("{:03}", s.id), TextStyle::StatValue, 20.0, Color::hex(0xFFFFFF, 1.0), TextAlign::Center);
        }
    }

    /// Markers stuck in the top of the book. Only the dinos one has anything behind it yet.
    fn tabs(&mut self) {
        let r = [44.0, -34.0, 132.0, 50.0];
        self.fill(r, Color::hex(0xB8925C, 1.0));
        self.frame(r, 2.0, Color::hex(0x2A1B10, 0.8));
        self.text(110.0, -12.0, "DINOS", TextStyle::HeaderGoBold, 27.0, INK, TextAlign::Center);
    }

    fn left(&mut self, m: &BookModel, at: usize) {
        self.sheet(Side::Left);
        self.tabs();
        let Some(e) = m.entries.get(at) else {
            self.text(300.0, 340.0, "NO DINOS YET", TextStyle::HeaderGoBold, 44.0, INK, TextAlign::Center);
            return;
        };
        self.text(300.0, 66.0, &e.display_title().to_uppercase(), TextStyle::HeaderGoBold, 52.0, INK, TextAlign::Center);
        let sex = if e.is_female { "Female" } else { "Male" };
        let grown = if e.is_baby { format!("  -  {:.0}% grown", e.baby_age * 100.0) } else { String::new() };
        self.text(300.0, 116.0, &format!("{}  -  {sex}  -  Level {}{grown}", e.species_name, e.level), TextStyle::UiSemiBold, 26.0, INK_SOFT, TextAlign::Center);
        self.fill([60.0, 142.0, 480.0, 2.0], Color::hex(0x2A1B10, 0.5));
        let icon = m.icons.get(&e.spell_id).copied();
        match m.stand.filter(|_| at == m.selected) {
            // The dino stands up off the page, its symbol on the paper beneath it.
            Some(model) => {
                self.list.draw_textured_rect(100.0, 120.0, 400.0, 400.0, 0.5, 0.5, 0.5, 0.5, 0.0, Color::hex(0xFFFFFF, 1.0), model);
                if let Some(tex) = icon {
                    self.inked([258.0, 492.0, 84.0, 84.0], tex, 0.9);
                }
            }
            None => match icon {
                Some(tex) => self.inked([120.0, 180.0, 360.0, 360.0], tex, 0.92),
                None => self.text(300.0, 362.0, &e.species_name, TextStyle::HeaderGoBold, 44.0, INK_SOFT, TextAlign::Center),
            },
        }
        self.swatches(584.0, e);
        let carried = if e.in_book { "Carried in this book" } else { "Learned" };
        self.text(300.0, 668.0, carried, TextStyle::UiSemiBold, 27.0, INK, TextAlign::Center);
        self.text(52.0, 748.0, &format!("{} / {}", at + 1, m.entries.len()), TextStyle::StatValue, 24.0, INK_SOFT, TextAlign::Left);
    }

    fn right(&mut self, m: &BookModel, at: usize) {
        self.sheet(Side::Right);
        match m.entries.get(at) {
            Some(e) => self.lines(26.0, 556.0, &e.lines),
            None => {
                self.text(300.0, 250.0, "Ping a creature with the book", TextStyle::UiSemiBold, 30.0, INK, TextAlign::Center);
                self.text(300.0, 296.0, "to learn it. Your tames", TextStyle::UiSemiBold, 27.0, INK_SOFT, TextAlign::Center);
                self.text(300.0, 334.0, "are known already.", TextStyle::UiSemiBold, 27.0, INK_SOFT, TextAlign::Center);
            }
        }
        self.boxes(m, at);
    }
}

/// Maps page coordinates onto `quad` with the perspective of a flat sheet seen at an angle.
pub fn onto(quad: Quad) -> impl Fn(f32, f32) -> (f32, f32) {
    let [p0, p1, p2, p3] = quad;
    let (d1, d2) = ([p1[0] - p2[0], p1[1] - p2[1]], [p3[0] - p2[0], p3[1] - p2[1]]);
    let s = [p0[0] - p1[0] + p2[0] - p3[0], p0[1] - p1[1] + p2[1] - p3[1]];
    let det = d1[0] * d2[1] - d2[0] * d1[1];
    let (g, h) = if det.abs() < 1e-6 { (0.0, 0.0) } else { ((s[0] * d2[1] - d2[0] * s[1]) / det, (d1[0] * s[1] - s[0] * d1[1]) / det) };
    let x = [p1[0] - p0[0] + g * p1[0], p3[0] - p0[0] + h * p3[0], p0[0]];
    let y = [p1[1] - p0[1] + g * p1[1], p3[1] - p0[1] + h * p3[1], p0[1]];
    move |px, py| {
        let (u, v) = (px / PAGE_W, py / PAGE_H);
        let w = g * u + h * v + 1.0;
        ((x[0] * u + x[1] * v + x[2]) / w, (y[0] * u + y[1] * v + y[2]) / w)
    }
}

/// Moves every vertex of `list` through `map`. Lines of text stay level and take the map's width.
pub fn transform(list: &mut DrawList, map: impl Fn(f32, f32) -> (f32, f32)) {
    for cmd in std::mem::take(&mut list.cmds) {
        match cmd {
            DrawCmd::Text { x, y, text, font, style, scale, color, align, center_y, shadow } => {
                let (ax, ay) = map(x, y);
                let stretch = (map(x + 10.0, y).0 - ax) / 10.0;
                // A leaf standing near on edge has no room for its lettering.
                if stretch > 0.3 {
                    list.cmds.push(DrawCmd::Text { x: ax, y: ay, text, font, style, scale: scale * stretch.min(2.0), color, align, center_y, shadow });
                }
            }
            other => {
                let mut flat = DrawList::new(list.clip_x, list.clip_y);
                flat.cmds.push(other);
                for item in crate::lower::lower(&flat, |_| true) {
                    let crate::lower::Lowered::Tris { tex, blend, tris } = item else { continue };
                    let moved = |pos: [f32; 2], uv: [f32; 2], c: [f32; 4]| {
                        let (x, y) = map(pos[0], pos[1]);
                        let mut v = TriVert::new(x, y, uv[0], uv[1], Color::hex(0xFFFFFF, 1.0));
                        v.color = Color::rgba(c[0], c[1], c[2], c[3]);
                        v
                    };
                    let tris = tris.iter().map(|t| [moved(t.v0_pos, t.v0_uv, t.v0_color), moved(t.v1_pos, t.v1_uv, t.v1_color), moved(t.v2_pos, t.v2_uv, t.v2_color)]).collect();
                    list.cmds.push(DrawCmd::Triangle { tex, blend, tris });
                }
            }
        }
    }
}

/// Draws the open book's two pages onto their screen corners. While `m.turn` is below 1 a leaf is
/// sweeping from the right page to the left, taking the book from the dino before to the shown one.
pub fn draw_pages(list: &mut DrawList, m: &BookModel, [left, right]: [Quad; 2]) {
    let n = m.entries.len();
    let at = m.selected.min(n.saturating_sub(1));
    let turning = m.turn < 1.0 && n > 1;
    let from = if turning { (at + n - 1) % n } else { at };
    let mut sheet = |quad: Quad, lift: f32, width: f32, side: Side, entry: usize| {
        let mut flat = DrawList::new(list.clip_x, list.clip_y);
        let mut page = Page { list: &mut flat, tier: m.book_tier };
        match side {
            Side::Left => page.left(m, entry),
            Side::Right => page.right(m, entry),
        }
        let onto = onto(quad);
        // A turning leaf narrows towards the spine and its free edge rises.
        transform(&mut flat, |x, y| {
            let spine = if side == Side::Left { PAGE_W } else { 0.0 };
            let out = x - spine;
            let rise = lift * out.abs() / PAGE_W;
            onto(spine + out * width, PAGE_H * 0.5 + (y - PAGE_H * 0.5) * (1.0 + rise))
        });
        list.cmds.extend(flat.cmds);
    };
    let angle = m.turn.clamp(0.0, 1.0) * std::f32::consts::PI;
    let landed = angle >= std::f32::consts::FRAC_PI_2;
    // Under the leaf: the left page it has not reached yet, and the right page it has uncovered.
    sheet(left, 0.0, 1.0, Side::Left, if turning { from } else { at });
    sheet(right, 0.0, 1.0, Side::Right, at);
    if turning {
        let (width, lift) = (angle.cos().abs(), angle.sin() * 0.08);
        if landed {
            sheet(left, lift, width, Side::Left, at);
        } else {
            sheet(right, lift, width, Side::Right, from);
        }
    }
}

/// Where the card goes beside a dino whose brackets are `[centre x, centre y, half width, half height]`:
/// to its right, or above or below it when the screen has no room there.
pub fn card_place([cx, cy, hw, hh]: [f32; 4], w: f32, h: f32, clip_x: f32, clip_y: f32) -> (f32, f32) {
    let margin = 12.0;
    let right = cx + hw + 10.0;
    if right + w + margin <= clip_x {
        return (right, (cy - h * 0.5).clamp(margin, (clip_y - h - margin).max(margin)));
    }
    let x = (cx - w * 0.5).clamp(margin, (clip_x - w - margin).max(margin));
    let above = cy - hh - h - 24.0;
    let y = if above >= margin { above } else { (cy + hh + 10.0).min((clip_y - h - margin).max(margin)) };
    (x, y)
}

/// The panel beside a pinged dino the viewer has learned: the same bars and rows as the right page,
/// saying whatever the server sent for the viewer's own book.
pub fn draw_card(list: &mut DrawList, title: &str, sub: &str, lines: &[Line], bracket: [f32; 4], fade: f32) {
    let gauges = lines.iter().filter(|l| l.gauge.is_some()).count();
    let rows = lines.len() - gauges;
    let room = if rows <= 9 { rows as f32 * ROW } else { rows.div_ceil(2) as f32 * CELL };
    let end = 126.0 + gauges as f32 * GAUGE + room;
    let height = end + 24.0;
    let mut flat = DrawList::new(list.clip_x, list.clip_y);
    let mut page = Page { list: &mut flat, tier: 1 };
    // A leaf torn from the book.
    let [u0, v0, u1, v1] = PAPER_UV;
    page.list.draw_fcanvas_tris(quad_tris(0.0, 0.0, PAGE_W, height, u0, v0, u1, v1, Color::hex(0xE4D2AE, 0.97)).to_vec(), tex_ref(ArkUiTex::OldPaper), BlendMode::Translucent);
    page.frame([0.0, 0.0, PAGE_W, height], 3.0, Color::hex(0x2A1B10, 0.8));
    page.text(PAGE_W * 0.5, 46.0, &title.to_uppercase(), TextStyle::HeaderGoBold, 44.0, INK, TextAlign::Center);
    page.text(PAGE_W * 0.5, 92.0, sub, TextStyle::UiSemiBold, 26.0, INK_SOFT, TextAlign::Center);
    page.lines(120.0, end, lines);
    let k = (300.0 * (list.clip_y / 1080.0).max(0.7)) / PAGE_W;
    let k = k.min((list.clip_y - 24.0) / height);
    let (x, y) = card_place(bracket, PAGE_W * k, height * k, list.clip_x, list.clip_y);
    transform(&mut flat, |px, py| (x + px * k, y + py * k));
    for cmd in &mut flat.cmds {
        match cmd {
            DrawCmd::Text { color, .. } => color.a *= fade,
            DrawCmd::Triangle { tris, .. } => {
                for v in tris.iter_mut().flatten() {
                    v.color.a *= fade;
                }
            }
            _ => {}
        }
    }
    list.cmds.extend(flat.cmds);
}

/// Draws plain text centred with no background box (`"Clear a slot in your dino book"`).
pub fn draw_hud_notice(list: &mut DrawList, text: &str, y_frac: f32, color: Color) {
    if text.trim().is_empty() {
        return;
    }
    let k = (list.clip_x / 1920.0).min(list.clip_y / 1080.0).max(0.5);
    let scale = 24.0 * k / (30.0 * TextStyle::HudShadowed.ue4_font_scalar());
    list.cmds.push(DrawCmd::Text {
        x: list.clip_x * 0.5,
        y: list.clip_y * y_frac,
        text: text.to_string(),
        font: FontKind::Big,
        style: TextStyle::HudShadowed,
        scale,
        color,
        align: TextAlign::Center,
        center_y: true,
        shadow: true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spell_book::sample_book;

    const QUADS: [Quad; 2] = [[[420.0, 240.0], [940.0, 236.0], [950.0, 900.0], [390.0, 905.0]], [[980.0, 236.0], [1500.0, 240.0], [1530.0, 905.0], [970.0, 900.0]]];

    fn words(list: &DrawList) -> Vec<(String, f32)> {
        list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, x, .. } = c { Some((text.clone(), *x)) } else { None }).collect()
    }

    #[test]
    fn the_dino_is_on_the_left_page_and_its_numbers_on_the_right() {
        for tier in 1..=3 {
            let mut m = sample_book();
            m.book_tier = tier;
            let mut list = DrawList::new(1920.0, 1080.0);
            draw_pages(&mut list, &m, QUADS);
            let said = words(&list);
            let at = |needle: &str| said.iter().find(|(t, _)| t.contains(needle)).unwrap_or_else(|| panic!("{needle}: {said:?}")).1;
            assert!(at(&m.entries[0].display_title().to_uppercase()) < 960.0);
            for need in ["Health", "Stamina", "Food", "Torpor", "Weight", "Right Click to Place"] {
                assert!(at(need) > 960.0, "{need}");
            }
        }
    }

    #[test]
    fn a_pictured_dino_stands_over_its_symbol() {
        let mut m = sample_book();
        let id = m.entries[0].spell_id;
        m.icons.insert(id, TextureRef::InspectRenderTarget { native_res: 7 });
        m.stand = Some(TextureRef::InspectRenderTarget { native_res: 9 });
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_pages(&mut list, &m, QUADS);
        let drawn = |res| crate::lower::lower(&list, |_| true).iter().any(|l| matches!(l, crate::lower::Lowered::Tris { tex: TextureRef::InspectRenderTarget { native_res }, .. } if *native_res == res));
        assert!(drawn(9) && drawn(7));
    }

    #[test]
    fn page_corners_land_on_the_screen_corners_given() {
        let map = onto(QUADS[0]);
        for (i, (x, y)) in [(0.0, 0.0), (PAGE_W, 0.0), (PAGE_W, PAGE_H), (0.0, PAGE_H)].into_iter().enumerate() {
            let (sx, sy) = map(x, y);
            assert!((sx - QUADS[0][i][0]).abs() < 0.1 && (sy - QUADS[0][i][1]).abs() < 0.1, "{i}: {sx},{sy}");
        }
    }

    #[test]
    fn a_turning_leaf_carries_the_dino_before_until_it_lands() {
        let mut m = sample_book();
        m.selected = 1;
        let (before, after) = (m.entries[0].display_title().to_uppercase(), m.entries[1].display_title().to_uppercase());
        let said = |turn: f32| {
            let mut m = m.clone();
            m.turn = turn;
            let mut list = DrawList::new(1920.0, 1080.0);
            draw_pages(&mut list, &m, QUADS);
            words(&list).into_iter().map(|w| w.0).collect::<Vec<_>>()
        };
        assert!(said(0.05).contains(&before));
        assert!(said(1.0).contains(&after) && !said(1.0).contains(&before));
    }

    #[test]
    fn the_right_page_says_what_the_server_sent_and_nothing_else() {
        let mut m = sample_book();
        m.entries[0].lines = vec![Line { label: "Eats".into(), value: "Prime Meat".into(), gauge: None }];
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_pages(&mut list, &m, QUADS);
        let said: Vec<String> = words(&list).into_iter().map(|w| w.0).collect();
        assert!(said.contains(&"Prime Meat".to_string()), "{said:?}");
        assert!(!said.iter().any(|w| w == "Health" || w == "Weight"), "{said:?}");
    }

    #[test]
    fn the_card_beside_a_dino_stays_on_screen_and_says_every_line() {
        let lines = sample_book().entries[0].lines.clone();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_card(&mut list, "Cinderjaw", "Tyrannosaurus - Male - Level 284", &lines, [1860.0, 500.0, 40.0, 60.0], 0.5);
        let said = words(&list);
        for line in &lines {
            assert!(said.iter().any(|w| w.0 == line.label), "{}: {said:?}", line.label);
        }
        assert!(said.iter().all(|w| w.1 >= 0.0 && w.1 <= 1920.0), "{said:?}");
        assert!(list.cmds.iter().all(|c| !matches!(c, DrawCmd::Text { color, .. } if color.a > 0.5)));
    }

    #[test]
    fn an_empty_book_says_how_to_fill_it() {
        let mut m = sample_book();
        m.entries.clear();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_pages(&mut list, &m, QUADS);
        assert!(words(&list).iter().any(|w| w.0.contains("Left Click a tame")));
    }
}
