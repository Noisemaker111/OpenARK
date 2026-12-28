//! The two open pages of the held Dino Book: the dino on the left, its numbers on the right, drawn
//! onto the paper of the book in the survivor's hands. A metal book is inked on ARK's explorer-note
//! parchment; the fabricator and Tek books show ARK's dark glass.
//!
//! Each page is laid out on [`PAGE_W`] x [`PAGE_H`] and then mapped onto the four screen corners of
//! the real page, so it leans and turns with the book.

use super::glyph_draw::draw_glyph_2d;
use super::{BookModel, Line, SpellEntry};
use crate::color::{Color, palette};
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use crate::geom::{FontKind, quad_tris};
use crate::tex::{ArkUiTex, tex_ref};

pub const PAGE_W: f32 = 600.0;
pub const PAGE_H: f32 = 800.0;

/// A page's corners on screen: top left, top right, bottom right, bottom left.
pub type Quad = [[f32; 2]; 4];

const INK: Color = Color::hex(0x2A1B10, 1.0);
const INK_SOFT: Color = Color::hex(0x4A3624, 1.0);
const STAT_CYAN: Color = Color::hex(0xBCF4FF, 1.0);
const HEALTH_RED: Color = Color::hex(0xD01900, 1.0);
const FOOD_ORANGE: Color = Color::hex(0xD09F61, 1.0);
const STAMINA_TEAL: Color = Color::hex(0x009AC4, 1.0);
const TORPOR_PURPLE: Color = Color::hex(0x8B3AB8, 1.0);

/// Regions of ARK's explorer-note atlas, in 1024ths.
mod atlas {
    pub const PAGE_LEFT: [f32; 4] = [729.0, 5.0, 1015.0, 405.0];
    pub const PAGE_RIGHT: [f32; 4] = [727.0, 412.0, 972.0, 792.0];
}

/// The least height a row reads at on its own, and the height of one of two to a row.
const ROW: f32 = 44.0;
const CELL: f32 = 58.0;

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
}

/// Drawing in page coordinates.
struct Page<'a> {
    list: &'a mut DrawList,
    /// Ink on parchment, or light on glass.
    paper: bool,
}

impl Page<'_> {
    fn ink(&self) -> Color {
        if self.paper { INK } else { palette::ARK_HEADER_TEXT }
    }

    fn soft(&self) -> Color {
        if self.paper { INK_SOFT } else { palette::ARK_UI_TEXT }
    }

    fn fill(&mut self, [x, y, w, h]: [f32; 4], c: Color) {
        self.list.fill_rect(x, y, w, h, c);
    }

    fn slice(&mut self, [x, y, w, h]: [f32; 4], border: f32, tint: Color, tex: ArkUiTex) {
        self.list.draw_nine_slice(x, y, w, h, border, tint, tex_ref(tex));
    }

    fn icon(&mut self, [x, y, w, h]: [f32; 4], tint: Color, tex: ArkUiTex) {
        self.list.draw_ui_icon(x, y, w, h, tint, tex);
    }

    /// One line of ARK lettering, `size` the cap height it reads at.
    fn text(&mut self, x: f32, y: f32, text: &str, style: TextStyle, size: f32, color: Color, align: TextAlign) {
        if text.is_empty() {
            return;
        }
        // ARK's fonts are ~30 px tall before `ue4_font_scalar`.
        let scale = size / (30.0 * style.ue4_font_scalar());
        let font = if style == TextStyle::HeaderGoBold { FontKind::Big } else { FontKind::Small };
        // A drop shadow only suits light text on dark glass; on parchment it turns to mud.
        let shadow = !self.paper || color == Color::hex(0xFFFFFF, 1.0);
        self.list.cmds.push(DrawCmd::Text { x, y, text: text.to_string(), font, style, scale, color, align, center_y: true, shadow });
    }

    /// The paper itself, in strips so it bends into the page's shape without creasing.
    fn sheet(&mut self, side: Side) {
        const COLS: usize = 6;
        const ROWS: usize = 8;
        let (tex, [u0, v0, u1, v1], tint) = if self.paper {
            let region = if side == Side::Left { atlas::PAGE_LEFT } else { atlas::PAGE_RIGHT };
            (tex_ref(ArkUiTex::ExplorerNote), region.map(|v| v / 1024.0), Color::hex(0xEBDDBF, 1.0))
        } else {
            (TextureRef::White, [0.0, 0.0, 1.0, 1.0], Color::hex(0x08151F, 0.97))
        };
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
        if !self.paper {
            self.slice([8.0, 8.0, PAGE_W - 16.0, PAGE_H - 16.0], 6.0, Color::rgba(1.0, 1.0, 1.0, 0.85), ArkUiTex::BaseBorderNormal);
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

    /// ARK's targeting-info bar: black border, tinted back, solid fill, name left, value right.
    fn bar(&mut self, r: [f32; 4], label: &str, value: &str, (cur, max): (f32, f32), fill: Color) {
        let [x, y, w, h] = r;
        self.fill(r, Color::rgba(0.0, 0.0, 0.0, 0.92));
        let inner = [x + 3.0, y + 3.0, w - 6.0, h - 6.0];
        self.fill(inner, Color::rgba(fill.r * 0.26, fill.g * 0.26, fill.b * 0.26, 0.95));
        let frac = if max > 0.0 { (cur / max).clamp(0.0, 1.0) } else { 0.0 };
        if frac > 0.0 {
            self.fill([inner[0], inner[1], inner[2] * frac, inner[3]], fill);
        }
        let size = h * 0.56;
        self.text(x + 14.0, y + h * 0.5, label, TextStyle::UiSemiBold, size, Color::hex(0xFFFFFF, 1.0), TextAlign::Left);
        self.text(x + w - 14.0, y + h * 0.5, value, TextStyle::StatValue, size, Color::hex(0xFFFFFF, 1.0), TextAlign::Right);
    }

    /// One row of ARK's stored-dino card: cyan icon on a dark tile, name, value. `h` is its height.
    fn stat(&mut self, y: f32, h: f32, label: &str, value: &str) {
        let icon = match label {
            "Weight" => Some(ArkUiTex::StatWeight),
            "Oxygen" => Some(ArkUiTex::StatOxygen),
            "Melee" => Some(ArkUiTex::StatMelee),
            "Speed" => Some(ArkUiTex::StatSpeed),
            "Imprint" => Some(ArkUiTex::HubTame),
            _ => None,
        };
        let size = (h * 0.55).min(27.0);
        let mid = y + h * 0.45;
        if let Some(icon) = icon {
            let side = h * 0.8;
            self.fill([48.0, mid - side * 0.5, side, side], Color::rgba(0.02, 0.07, 0.1, 0.92));
            self.icon([48.0 + side * 0.11, mid - side * 0.39, side * 0.78, side * 0.78], STAT_CYAN, icon);
        }
        let (ink, soft) = (self.ink(), self.soft());
        self.text(108.0, mid, label, TextStyle::UiSemiBold, size, soft, TextAlign::Left);
        self.text(PAGE_W - 48.0, mid, value, TextStyle::StatValue, size, ink, TextAlign::Right);
        self.fill([48.0, y + h - 3.0, PAGE_W - 96.0, 2.0], Color::rgba(ink.r, ink.g, ink.b, 0.22));
    }

    /// Gauges as ARK's bars from `y` down, then the rest as rows in the height down to `end`; a
    /// book that says more than fits a row each gives them two to a row. Where they end.
    fn lines(&mut self, mut y: f32, end: f32, lines: &[Line]) -> f32 {
        for line in lines.iter().filter(|l| l.gauge.is_some()) {
            let colour = match line.label.as_str() {
                "Health" => HEALTH_RED,
                "Stamina" => STAMINA_TEAL,
                "Food" => FOOD_ORANGE,
                _ => TORPOR_PURPLE,
            };
            self.bar([48.0, y, PAGE_W - 96.0, 42.0], &line.label, &line.value, line.gauge.unwrap_or_default(), colour);
            y += 50.0;
        }
        y += 8.0;
        let rows: Vec<_> = lines.iter().filter(|l| l.gauge.is_none()).collect();
        let room = end - y;
        if room / rows.len().max(1) as f32 >= ROW {
            let step = (room / rows.len().max(1) as f32).min(62.0);
            for line in rows {
                self.stat(y, step, &line.label, &line.value);
                y += step;
            }
            return y;
        }
        let down = rows.len().div_ceil(2);
        let step = (room / down as f32).min(CELL);
        for (i, line) in rows.iter().enumerate() {
            let (x, top) = (48.0 + (i / down) as f32 * 260.0, y + (i % down) as f32 * step);
            let (ink, soft) = (self.ink(), self.soft());
            self.text(x, top + step * 0.27, &line.label, TextStyle::UiSemiBold, step * 0.36, soft, TextAlign::Left);
            self.text(x, top + step * 0.68, &line.value, TextStyle::StatValue, step * 0.46, ink, TextAlign::Left);
            self.fill([x, top + step - 3.0, 244.0, 2.0], Color::rgba(ink.r, ink.g, ink.b, 0.22));
        }
        y + down as f32 * step
    }

    fn keycap(&mut self, x: f32, y: f32, key: &str) -> f32 {
        let w = 26.0 + key.len() as f32 * 13.0;
        self.fill([x, y, w, 36.0], Color::rgba(0.02, 0.07, 0.1, 0.92));
        self.slice([x, y, w, 36.0], 4.0, Color::rgba(1.0, 1.0, 1.0, 0.95), ArkUiTex::BaseBorderNormal);
        self.text(x + w * 0.5, y + 18.0, key, TextStyle::UiSemiBold, 22.0, STAT_CYAN, TextAlign::Center);
        w
    }

    /// A key and what it does, centred on `cx`.
    fn hint(&mut self, cx: f32, y: f32, key: &str, does: &str) {
        let w = 26.0 + key.len() as f32 * 13.0 + 12.0 + does.len() as f32 * 11.5;
        let x = cx - w * 0.5;
        let kw = self.keycap(x, y, key);
        let soft = self.soft();
        self.text(x + kw + 12.0, y + 18.0, does, TextStyle::UiSemiBold, 23.0, soft, TextAlign::Left);
    }

    /// The six colour regions with their ARK colour IDs.
    fn swatches(&mut self, y: f32, e: &SpellEntry) {
        for (i, swatch) in e.color_regions.iter().enumerate() {
            let x = 48.0 + i as f32 * 85.0;
            self.fill([x, y, 79.0, 40.0], Color::rgba(0.02, 0.07, 0.1, 0.92));
            let Some(s) = swatch else { continue };
            if let Some(c) = s.color {
                self.fill([x + 4.0, y + 4.0, 71.0, 32.0], c);
            }
            self.text(x + 39.5, y + 20.0, &format!("{:03}", s.id), TextStyle::StatValue, 20.0, Color::hex(0xFFFFFF, 1.0), TextAlign::Center);
        }
    }

    fn left(&mut self, m: &BookModel, at: usize, portrait: Option<TextureRef>) {
        self.sheet(Side::Left);
        let (ink, soft) = (self.ink(), self.soft());
        let Some(e) = m.entries.get(at) else {
            self.text(300.0, 340.0, "NO DINOS YET", TextStyle::HeaderGoBold, 44.0, ink, TextAlign::Center);
            return;
        };
        self.text(300.0, 58.0, &e.display_title().to_uppercase(), TextStyle::HeaderGoBold, 48.0, ink, TextAlign::Center);
        let sex = if e.is_female { "Female" } else { "Male" };
        let grown = if e.is_baby { format!("  -  {:.0}% grown", e.baby_age * 100.0) } else { String::new() };
        self.text(300.0, 108.0, &format!("{}  -  {sex}  -  Level {}{grown}", e.species_name, e.level), TextStyle::UiSemiBold, 26.0, soft, TextAlign::Center);
        self.fill([60.0, 134.0, 480.0, 3.0], Color::rgba(ink.r, ink.g, ink.b, 0.5));
        match portrait {
            // ARK's own picture of the species, which is square.
            Some(tex) => {
                self.fill([100.0, 162.0, 400.0, 400.0], Color::rgba(0.02, 0.07, 0.1, 0.88));
                self.slice([100.0, 162.0, 400.0, 400.0], 8.0, Color::rgba(1.0, 1.0, 1.0, 0.95), ArkUiTex::BaseBorderNormal);
                self.list.draw_textured_rect(120.0, 182.0, 360.0, 360.0, 0.5, 0.5, 0.5, 0.5, 0.0, Color::hex(0xFFFFFF, 1.0), tex);
            }
            None => draw_glyph_2d(self.list, &e.glyph_spec(), m.direction, 300.0, 362.0, 180.0, m.anim_time_s, false),
        }
        self.swatches(584.0, e);
        let carried = if e.in_book { "Carried in this book" } else { "Learned" };
        self.text(300.0, 668.0, carried, TextStyle::UiSemiBold, 27.0, ink, TextAlign::Center);
        self.text(52.0, 748.0, &format!("{} / {}", at + 1, m.entries.len()), TextStyle::StatValue, 24.0, soft, TextAlign::Left);
        if m.entries.len() > 1 {
            self.hint(360.0, 730.0, "R", "Next dino");
        }
    }

    fn right(&mut self, m: &BookModel, at: usize) {
        self.sheet(Side::Right);
        let (ink, soft) = (self.ink(), self.soft());
        let carried = m.entries.iter().filter(|e| e.in_book).count();
        let slots = format!("{carried} / {} carried", m.max_capacity);
        let Some(e) = m.entries.get(at) else {
            self.text(300.0, 340.0, "Left click a tame", TextStyle::UiSemiBold, 34.0, ink, TextAlign::Center);
            self.text(300.0, 388.0, "to learn it into the book", TextStyle::UiSemiBold, 28.0, soft, TextAlign::Center);
            self.text(300.0, 748.0, &slots, TextStyle::StatValue, 24.0, soft, TextAlign::Center);
            return;
        };
        self.lines(36.0, 630.0, &e.lines);
        if e.in_book {
            self.hint(300.0, 648.0, "RMB", "Set it down");
        } else if carried >= m.max_capacity {
            self.text(300.0, 666.0, "Clear a slot in your dino book", TextStyle::UiSemiBold, 25.0, ink, TextAlign::Center);
        } else {
            self.hint(300.0, 648.0, "LMB", "On the tame: take it in");
        }
        self.text(300.0, 748.0, &slots, TextStyle::StatValue, 24.0, soft, TextAlign::Center);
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
    let picture = |i: usize| if i == at { m.portrait } else { m.turn_portrait };
    let paper = m.book_tier <= 1;
    let mut sheet = |quad: Quad, lift: f32, width: f32, side: Side, entry: usize| {
        let mut flat = DrawList::new(list.clip_x, list.clip_y);
        let mut page = Page { list: &mut flat, paper };
        match side {
            Side::Left => page.left(m, entry, picture(entry)),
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
    let end = 128.0 + gauges as f32 * 50.0 + room;
    let height = end + 24.0;
    let mut flat = DrawList::new(list.clip_x, list.clip_y);
    let mut page = Page { list: &mut flat, paper: false };
    page.fill([0.0, 0.0, PAGE_W, height], Color::hex(0x08151F, 0.9));
    page.slice([0.0, 0.0, PAGE_W, height], 6.0, Color::rgba(1.0, 1.0, 1.0, 0.85), ArkUiTex::BaseBorderNormal);
    let (ink, soft) = (page.ink(), page.soft());
    page.text(PAGE_W * 0.5, 46.0, &title.to_uppercase(), TextStyle::HeaderGoBold, 42.0, ink, TextAlign::Center);
    page.text(PAGE_W * 0.5, 92.0, sub, TextStyle::UiSemiBold, 26.0, soft, TextAlign::Center);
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
            for need in ["Health", "Stamina", "Food", "Torpor", "Weight", "carried"] {
                assert!(at(need) > 960.0, "{need}");
            }
        }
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
        assert!(words(&list).iter().any(|w| w.0.contains("Left click a tame")));
    }
}
