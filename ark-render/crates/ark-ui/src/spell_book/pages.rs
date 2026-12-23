//! The open Spell Book: ARK's own explorer-note leather and paper, a live portrait of the stored
//! dino standing on its carved glyph, and its stats laid out the way ARK lays out a stored dino.
//!
//! Three page layouts share the parts:
//! - `Spread`: the dino fills the left page, its ARK card the right. One dino per page turn.
//! - `Index`: a searchable list on the left, the chosen dino and its bars on the right.
//! - `Big`: the dino spans both pages, ARK's targeting bar above it, the least on screen.
//!
//! Everything is laid out on a 1920x1080 screen and scaled to fit. The portrait is whatever
//! `BookModel::portrait` binds: the game's preview render target, or the offline renderer's image.

use super::glyph_draw::draw_glyph_2d;
use super::rune::{DEFAULT_STAGE_LEVELS, Rune, draw_rune, stage_for_level};
use super::{BookModel, BookTab, SpellEntry};
use crate::color::{Color, palette};
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use crate::geom::{FontKind, quad_tris};
use crate::tex::{ArkUiTex, tex_ref};

pub const SCREEN_W: f32 = 1920.0;
pub const SCREEN_H: f32 = 1080.0;

/// Which of the three page structures the book uses (Jon picked `Index`: Layout B).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageLayout {
    Spread,
    #[default]
    Index,
    Big,
}

// ARK's own colours (the linear values in its widgets, as they appear on screen).
const INK: Color = Color::hex(0x2A1B10, 1.0);
const INK_SOFT: Color = Color::hex(0x5B4632, 1.0);
const STAT_CYAN: Color = Color::hex(0xBCF4FF, 1.0);
const LABEL_WHITE: Color = Color::rgba(1.0, 1.0, 1.0, 0.82);
const HEALTH_RED: Color = Color::hex(0xD01900, 1.0);
const FOOD_ORANGE: Color = Color::hex(0xD09F61, 1.0);
const STAMINA_TEAL: Color = Color::hex(0x009AC4, 1.0);
const TORPOR_PURPLE: Color = Color::hex(0x8B3AB8, 1.0);
const FEMALE: Color = Color::hex(0xFAC8FF, 1.0);
const MALE: Color = Color::hex(0x95DAFF, 1.0);

/// Regions of ARK's explorer-note atlas, in 1024ths.
mod atlas {
    pub const COVER_LEFT: [f32; 4] = [26.0, 8.0, 358.0, 552.0];
    pub const COVER_RIGHT: [f32; 4] = [384.0, 12.0, 718.0, 545.0];
    pub const PAGE_LEFT: [f32; 4] = [729.0, 5.0, 1015.0, 405.0];
    pub const PAGE_RIGHT: [f32; 4] = [727.0, 412.0, 972.0, 792.0];
    pub const STRIP: [f32; 4] = [13.0, 893.0, 246.0, 941.0];
}

/// Screen placement of the 1920x1080 design.
#[derive(Clone, Copy)]
struct Fit {
    k: f32,
    ox: f32,
    oy: f32,
}

impl Fit {
    fn new(clip_x: f32, clip_y: f32) -> Self {
        let k = (clip_x / SCREEN_W).min(clip_y / SCREEN_H);
        Self { k, ox: (clip_x - SCREEN_W * k) * 0.5, oy: (clip_y - SCREEN_H * k) * 0.5 }
    }

    fn rect(self, [x, y, w, h]: [f32; 4]) -> [f32; 4] {
        [self.ox + x * self.k, self.oy + y * self.k, w * self.k, h * self.k]
    }
}

/// Drawing in design coordinates.
struct Page<'a> {
    list: &'a mut DrawList,
    fit: Fit,
}

impl Page<'_> {
    fn fill(&mut self, r: [f32; 4], c: Color) {
        let [x, y, w, h] = self.fit.rect(r);
        self.list.fill_rect(x, y, w, h, c);
    }

    /// A vertical gradient from `top` to `bottom`.
    fn fade(&mut self, r: [f32; 4], top: Color, bottom: Color) {
        let [x, y, w, h] = self.fit.rect(r);
        let mut tris = quad_tris(x, y, w, h, 0.0, 0.0, 1.0, 1.0, top);
        for t in &mut tris {
            for (pos, col) in [(t.v0_pos, &mut t.v0_color), (t.v1_pos, &mut t.v1_color), (t.v2_pos, &mut t.v2_color)] {
                if pos[1] > y + h * 0.5 {
                    *col = bottom.to_linear();
                }
            }
        }
        self.list.draw_fcanvas_tris(tris.to_vec(), TextureRef::White, BlendMode::Translucent);
    }

    /// A horizontal gradient from `left` to `right`.
    fn fade_x(&mut self, r: [f32; 4], left: Color, right: Color) {
        let [x, y, w, h] = self.fit.rect(r);
        let mut tris = quad_tris(x, y, w, h, 0.0, 0.0, 1.0, 1.0, left);
        for t in &mut tris {
            for (pos, col) in [(t.v0_pos, &mut t.v0_color), (t.v1_pos, &mut t.v1_color), (t.v2_pos, &mut t.v2_color)] {
                if pos[0] > x + w * 0.5 {
                    *col = right.to_linear();
                }
            }
        }
        self.list.draw_fcanvas_tris(tris.to_vec(), TextureRef::White, BlendMode::Translucent);
    }

    fn atlas(&mut self, r: [f32; 4], [u0, v0, u1, v1]: [f32; 4], tint: Color) {
        let [x, y, w, h] = self.fit.rect(r);
        let s = 1.0 / 1024.0;
        self.list.draw_textured_rect(x, y, w, h, (u0 + u1) * 0.5 * s, (v0 + v1) * 0.5 * s, (u1 - u0) * 0.5 * s, (v1 - v0) * 0.5 * s, 0.0, tint, tex_ref(ArkUiTex::ExplorerNote));
    }

    fn slice(&mut self, r: [f32; 4], border: f32, tint: Color, tex: ArkUiTex) {
        let [x, y, w, h] = self.fit.rect(r);
        self.list.draw_nine_slice(x, y, w, h, border * self.fit.k, tint, tex_ref(tex));
    }

    fn icon(&mut self, r: [f32; 4], tint: Color, tex: ArkUiTex) {
        let [x, y, w, h] = self.fit.rect(r);
        self.list.draw_ui_icon(x, y, w, h, tint, tex);
    }

    /// One line of ARK lettering. `size` is the cap height the line is meant to read at, in
    /// design pixels; `ink` drops the drop shadow that only suits light text on dark glass.
    fn text(&mut self, x: f32, y: f32, text: &str, style: TextStyle, size: f32, color: Color, align: TextAlign, ink: bool) {
        if text.is_empty() {
            return;
        }
        // ARK's fonts are ~30 px tall before `ue4_font_scalar`.
        let scale = size * self.fit.k / (30.0 * style.ue4_font_scalar());
        let [x, y, ..] = self.fit.rect([x, y, 0.0, 0.0]);
        let font = if style == TextStyle::HeaderGoBold { FontKind::Big } else { FontKind::Small };
        self.list.cmds.push(DrawCmd::Text { x, y, text: text.to_string(), font, style, scale, color, align, center_y: true, shadow: !ink });
    }

    fn glyph(&mut self, e: &SpellEntry, m: &BookModel, cx: f32, cy: f32, radius: f32) {
        let [x, y, ..] = self.fit.rect([cx, cy, 0.0, 0.0]);
        draw_glyph_2d(self.list, &e.glyph_spec(), m.direction, x, y, radius * self.fit.k, m.anim_time_s, false);
    }

    /// The ground rune the dino stands on, matched to its level stage and shiny mark.
    fn ground_glyph(&mut self, e: &SpellEntry, m: &BookModel, cx: f32, cy: f32, radius: f32) {
        let [x, y, ..] = self.fit.rect([cx, cy, 0.0, 0.0]);
        let proj = super::glyph_draw::GroundPreviewProjector { cx: x, cy: y, radius: radius * self.fit.k, cam_pitch_deg: 17.0, slope_pitch_deg: 0.0, slope_roll_deg: 0.0 };
        let stage = stage_for_level(e.level, DEFAULT_STAGE_LEVELS);
        let spec = e.glyph_spec();
        draw_rune(self.list, Rune::Dino { spec: &spec, stage, shiny: e.is_shiny }, &proj, radius * self.fit.k, m.anim_time_s, 1.0);
    }

    fn portrait(&mut self, r: [f32; 4], m: &BookModel) {
        let Some(tex) = m.portrait else { return };
        let [x, y, w, h] = self.fit.rect(r);
        match tex {
            TextureRef::ItemIcon { .. } => {
                // Real game dino icons are square textures; keep 1:1 aspect ratio inside a crisp
                // medallion halo floating directly above the ground rune instead of stretching.
                let size = w.min(h) * 0.66;
                let cx = x + w * 0.5;
                let cy = y + h * 0.44;
                let half = size * 0.5;
                self.list.fill_rect(cx - half - 6.0 * self.fit.k, cy - half - 6.0 * self.fit.k, size + 12.0 * self.fit.k, size + 12.0 * self.fit.k, Color::rgba(0.05, 0.08, 0.11, 0.46));
                self.list.draw_nine_slice(cx - half - 8.0 * self.fit.k, cy - half - 8.0 * self.fit.k, size + 16.0 * self.fit.k, size + 16.0 * self.fit.k, 6.0 * self.fit.k, Color::rgba(0.74, 0.96, 1.0, 0.82), tex_ref(ArkUiTex::BaseBorderNormal));
                self.list.draw_textured_rect(cx - half, cy - half, size, size, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), tex);
            }
            _ => {
                self.list.draw_textured_rect(x, y, w, h, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), tex);
            }
        }
    }

    /// ARK's targeting-info bar: black border, tinted back, solid fill, name left, value right.
    fn bar(&mut self, r: [f32; 4], label: &str, cur: f32, max: f32, fill: Color) {
        let [x, y, w, h] = r;
        self.fill(r, Color::rgba(0.0, 0.0, 0.0, 0.92));
        let inner = [x + 2.0, y + 2.0, w - 4.0, h - 4.0];
        self.fill(inner, Color::rgba(fill.r * 0.26, fill.g * 0.26, fill.b * 0.26, 0.95));
        let frac = if max > 0.0 { (cur / max).clamp(0.0, 1.0) } else { 0.0 };
        if frac > 0.0 {
            let top = Color::rgba((fill.r * 1.18).min(1.0), (fill.g * 1.18).min(1.0), (fill.b * 1.18).min(1.0), 1.0);
            let low = Color::rgba(fill.r * 0.72, fill.g * 0.72, fill.b * 0.72, 1.0);
            self.fade([inner[0], inner[1], inner[2] * frac, inner[3]], top, low);
        }
        let size = h * 0.66;
        self.text(x + 10.0, y + h * 0.5, label, TextStyle::UiSemiBold, size, LABEL_WHITE, TextAlign::Left, false);
        let value = if max > 0.0 { format!("{} / {}", whole(cur), whole(max)) } else { "?".into() };
        self.text(x + w - 10.0, y + h * 0.5, &value, TextStyle::StatValue, size, Color::rgba(1.0, 1.0, 1.0, 0.95), TextAlign::Right, false);
    }

    /// One row of ARK's stored-dino stat grid: cyan icon, then the value.
    fn stat(&mut self, x: f32, y: f32, icon: ArkUiTex, label: &str, value: &str) {
        self.icon([x, y, 30.0, 30.0], Color::hex(0xBCF4FF, 1.0), icon);
        self.text(x + 40.0, y + 15.0, label, TextStyle::UiSemiBold, 19.0, LABEL_WHITE, TextAlign::Left, false);
        self.text(x + 278.0, y + 15.0, value, TextStyle::StatValue, 19.0, STAT_CYAN, TextAlign::Right, false);
    }

    fn button(&mut self, r: [f32; 4], label: &str, key: &str, primary: bool) {
        let [x, y, w, h] = r;
        let tex = if primary { ArkUiTex::StatsBtnHover } else { ArkUiTex::StatsBtnNormal };
        self.slice(r, 6.0, Color::rgba(1.0, 1.0, 1.0, 0.98), tex);
        self.text(x + w * 0.5 + 12.0, y + h * 0.5, label, TextStyle::UiSemiBold, h * 0.46, Color::hex(0xE6FBFF, 1.0), TextAlign::Center, false);
        self.keycap(x + 10.0, y + h * 0.5 - 14.0, key);
    }

    fn keycap(&mut self, x: f32, y: f32, key: &str) -> f32 {
        let w = 22.0 + key.len() as f32 * 11.0;
        self.slice([x, y, w, 28.0], 4.0, Color::rgba(1.0, 1.0, 1.0, 0.95), ArkUiTex::BaseBorderNormal);
        self.text(x + w * 0.5, y + 14.0, key, TextStyle::UiSemiBold, 17.0, STAT_CYAN, TextAlign::Center, false);
        w
    }

    /// The six colour regions with their ARK colour IDs.
    fn swatches(&mut self, r: [f32; 4], e: &SpellEntry) {
        let [x, y, w, h] = r;
        let cell = (w - 5.0 * 6.0) / 6.0;
        for (i, swatch) in e.color_regions.iter().enumerate() {
            let cx = x + i as f32 * (cell + 6.0);
            self.slice([cx, y, cell, h], 4.0, Color::rgba(1.0, 1.0, 1.0, 0.95), ArkUiTex::BaseBorderNormal);
            let Some(s) = swatch else { continue };
            if let Some(c) = s.color {
                self.fill([cx + 3.0, y + 3.0, cell - 6.0, h - 6.0], c);
            }
            self.text(cx + cell * 0.5, y + h * 0.5, &format!("{:03}", s.id), TextStyle::StatValue, 15.0, Color::rgba(1.0, 1.0, 1.0, 0.95), TextAlign::Center, false);
        }
    }

    /// Leather covers, the two pages and the gutter between them.
    fn book(&mut self, gutter: f32) {
        let white = Color::rgba(1.0, 1.0, 1.0, 1.0);
        self.fill([150.0, 84.0, 1640.0, 958.0], Color::rgba(0.0, 0.0, 0.0, 0.35));
        self.atlas([136.0, 64.0, 824.0, 968.0], atlas::COVER_LEFT, white);
        self.atlas([960.0, 64.0, 824.0, 968.0], atlas::COVER_RIGHT, white);
        let paper = Color::hex(0xEBDDBF, 1.0);
        self.atlas([170.0, 92.0, 790.0, 912.0], atlas::PAGE_LEFT, paper);
        self.atlas([960.0, 92.0, 790.0, 912.0], atlas::PAGE_RIGHT, paper);
        // The pages curve down into the spine.
        let clear = Color::rgba(0.12, 0.07, 0.03, 0.0);
        let shade = Color::rgba(0.12, 0.07, 0.03, gutter);
        self.fade_x([890.0, 94.0, 70.0, 908.0], clear, shade);
        self.fade_x([960.0, 94.0, 70.0, 908.0], shade, clear);
    }

    /// Ribbon tabs standing out of the top edge (Slots, Discovered, filters).
    fn tabs(&mut self, m: &BookModel) {
        for (i, tab) in BookTab::ALL.iter().enumerate() {
            let on = *tab == m.tab;
            let [x, y, w, h] = tab_rect(i, on);
            let tint = if on { Color::hex(0xE9D7B0, 1.0) } else { Color::hex(0x9C8564, 1.0) };
            self.atlas([x, y, w, h], atlas::STRIP, tint);
            self.text(x + w * 0.5, y + 22.0, tab.label(), TextStyle::UiSemiBold, 16.0, INK, TextAlign::Center, true);
        }
    }

    /// The strip of controls under the book.
    fn hints(&mut self, keys: &[(&str, &str)]) {
        let widths: Vec<f32> = keys.iter().map(|(k, l)| 22.0 + k.len() as f32 * 11.0 + 12.0 + l.len() as f32 * 9.6 + 34.0).collect();
        let total: f32 = widths.iter().sum();
        let mut x = (SCREEN_W - total) * 0.5 + 16.0;
        self.slice([x - 22.0, 1033.0, total + 10.0, 40.0], 6.0, Color::rgba(1.0, 1.0, 1.0, 0.85), ArkUiTex::ToolTipBg);
        for ((key, label), w) in keys.iter().zip(widths) {
            let kw = self.keycap(x, 1039.0, key);
            self.text(x + kw + 10.0, 1053.0, label, TextStyle::UiSemiBold, 18.0, palette::ARK_UI_TEXT, TextAlign::Left, false);
            x += w;
        }
    }
}

/// `38420.0` -> `38420`, the way ARK prints a stat.
fn whole(v: f32) -> String {
    format!("{:.0}", v.max(0.0))
}

fn or_unknown(v: f32, text: impl FnOnce(f32) -> String) -> String {
    if v > 0.0 { text(v) } else { "?".into() }
}

fn species_line(e: &SpellEntry) -> String {
    let mut s = format!("{}  -  Level {}", e.species_name, e.level);
    if e.is_baby {
        s.push_str(&format!("  -  {:.0}% grown", e.baby_age * 100.0));
    }
    s
}

/// Name, sex and species over a page, inked onto the paper.
fn heading(p: &mut Page, e: &SpellEntry, cx: f32, y: f32, size: f32) {
    let title = e.display_title().to_uppercase();
    p.text(cx, y, &title, TextStyle::HeaderGoBold, size, INK, TextAlign::Center, true);
    let line = species_line(e);
    p.text(cx, y + size * 0.86, &line, TextStyle::UiSemiBold, size * 0.46, INK_SOFT, TextAlign::Center, true);
    let half = line.len() as f32 * size * 0.46 * 0.25;
    let (icon, tint) = if e.is_female { (ArkUiTex::GenderFemale, Color::hex(0x9A3FA8, 1.0)) } else { (ArkUiTex::GenderMale, Color::hex(0x1F6FA8, 1.0)) };
    let s = size * 0.5;
    p.icon([cx - half - s - 14.0, y + size * 0.86 - s * 0.5, s, s], tint, icon);
    p.fill([cx - 200.0, y + size * 1.36, 400.0, 2.0], Color::rgba(0.16, 0.10, 0.05, 0.5));
}

/// The stat grid of ARK's stored-dino card, two columns.
fn stat_grid(p: &mut Page, e: &SpellEntry, x: f32, y: f32) {
    let s = &e.stats;
    let left = [
        (ArkUiTex::StatWeight, "Weight", or_unknown(e.weight_max, |m| format!("{} / {}", whole(s.weight_cur), whole(m)))),
        (ArkUiTex::StatOxygen, "Oxygen", or_unknown(s.oxygen_max, whole)),
        (ArkUiTex::StatMelee, "Melee", or_unknown(e.melee_pct, |v| format!("{v:.1} %"))),
    ];
    let right = [
        (ArkUiTex::StatSpeed, "Speed", or_unknown(s.speed_pct, |v| format!("{v:.1} %"))),
        (ArkUiTex::HubTame, "Imprint", format!("{} %", e.imprint_pct)),
        (ArkUiTex::HubInventory, "Items", format!("{}", e.inventory_count)),
    ];
    for (col, rows) in [left, right].into_iter().enumerate() {
        for (i, (icon, label, value)) in rows.into_iter().enumerate() {
            p.stat(x + col as f32 * 318.0, y + i as f32 * 42.0, icon, label, &value);
        }
    }
}

/// Health, stamina, food and torpor as ARK's bars.
fn vitals(p: &mut Page, e: &SpellEntry, x: f32, y: f32, w: f32, h: f32, gap: f32) {
    let s = &e.stats;
    p.bar([x, y, w, h], "Health", e.health_cur, e.health_max, HEALTH_RED);
    p.bar([x, y + (h + gap), w, h], "Stamina", s.stamina_cur, e.stamina_max, STAMINA_TEAL);
    p.bar([x, y + (h + gap) * 2.0, w, h], "Food", s.food_cur, s.food_max, FOOD_ORANGE);
    p.bar([x, y + (h + gap) * 3.0, w, h], "Torpor", s.torpor_cur, s.torpor_max, TORPOR_PURPLE);
}

fn shown(m: &BookModel) -> (Option<&SpellEntry>, usize, usize) {
    let filtered = m.filtered_indices();
    let at = m.selected.min(filtered.len().saturating_sub(1));
    (filtered.get(at).map(|&i| &m.entries[i]), at, filtered.len())
}

/// How far to turn a dino from head-on for its portrait: a long one is shown more from the front,
/// so it still stands tall on the page.
pub fn portrait_yaw(tall: f32, long: f32) -> f32 {
    if long > tall * 2.2 { 28.0 } else { 40.0 }
}

/// Where the portrait goes, in screen pixels, so the caller can render it 1:1.
pub fn portrait_rect(layout: PageLayout, clip_x: f32, clip_y: f32) -> [f32; 4] {
    Fit::new(clip_x, clip_y).rect(portrait_design_rect(layout))
}

fn portrait_design_rect(layout: PageLayout) -> [f32; 4] {
    match layout {
        PageLayout::Spread => [186.0, 262.0, 760.0, 628.0],
        PageLayout::Index => [990.0, 196.0, 730.0, 500.0],
        PageLayout::Big => [230.0, 244.0, 1460.0, 592.0],
    }
}

fn tab_rect(i: usize, active: bool) -> [f32; 4] {
    [980.0 + i as f32 * 107.0, if active { 40.0 } else { 52.0 }, 102.0, 58.0]
}

fn index_first_row(at: usize, count: usize) -> usize {
    at.saturating_sub(INDEX_ROWS / 2).min(count.saturating_sub(INDEX_ROWS))
}

fn index_row_rect(row: usize) -> [f32; 4] {
    [206.0, 200.0 + row as f32 * 108.0, 720.0, 100.0]
}

const INDEX_SUMMON_RECT: [f32; 4] = [1020.0, 898.0, 670.0, 64.0];
const SPREAD_SUMMON_RECT: [f32; 4] = [1034.0, 800.0, 642.0, 84.0];
const BIG_SUMMON_RECT: [f32; 4] = [1270.0, 868.0, 430.0, 96.0];

fn in_rect([dx, dy]: [f32; 2], [x, y, w, h]: [f32; 4]) -> bool {
    dx >= x && dx <= x + w && dy >= y && dy <= y + h
}

/// Result of clicking inside the open Dino Book at screen pixel `(px, py)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookAction {
    None,
    SelectTab(BookTab),
    /// Index inside `m.filtered_indices()`.
    SelectRow(usize),
    /// Deploy the currently selected carried dino.
    Summon,
    /// Step forward/backward in `Spread` / `Big` layouts.
    Step(isize),
}

/// Pure hit-testing for the open Dino Book, sharing exact design coordinates with `draw_book`.
pub fn hit_test(m: &BookModel, clip_x: f32, clip_y: f32, px: f32, py: f32) -> BookAction {
    let fit = Fit::new(clip_x, clip_y);
    if fit.k <= 0.0 || !px.is_finite() || !py.is_finite() {
        return BookAction::None;
    }
    let pt = [(px - fit.ox) / fit.k, (py - fit.oy) / fit.k];

    // Ribbon tabs are always clickable (even on an empty tab).
    for (i, tab) in BookTab::ALL.iter().enumerate() {
        let on = *tab == m.tab;
        let [x, y, w, _] = tab_rect(i, on);
        if in_rect(pt, [x, y, w, if on { 66.0 } else { 58.0 }]) {
            return BookAction::SelectTab(*tab);
        }
    }

    let (entry, at, count) = shown(m);
    let Some(e) = entry else {
        return BookAction::None;
    };

    match m.layout {
        PageLayout::Index => {
            let first = index_first_row(at, count);
            let visible = count.saturating_sub(first).min(INDEX_ROWS);
            for row in 0..visible {
                if in_rect(pt, index_row_rect(row)) {
                    return BookAction::SelectRow(first + row);
                }
            }
            if e.in_book && in_rect(pt, INDEX_SUMMON_RECT) {
                return BookAction::Summon;
            }
        }
        PageLayout::Spread => {
            if e.in_book && in_rect(pt, SPREAD_SUMMON_RECT) {
                return BookAction::Summon;
            }
        }
        PageLayout::Big => {
            if e.in_book && in_rect(pt, BIG_SUMMON_RECT) {
                return BookAction::Summon;
            }
            if at > 0 && in_rect(pt, [190.0, 460.0, 120.0, 190.0]) {
                return BookAction::Step(-1);
            }
            if at + 1 < count && in_rect(pt, [1610.0, 460.0, 120.0, 190.0]) {
                return BookAction::Step(1);
            }
        }
    }
    BookAction::None
}

/// Draws a crisp small pointer cursor for the open Dino Book in case UE4 hides the OS cursor.
pub fn draw_cursor(list: &mut DrawList, px: f32, py: f32) {
    let tip = [px, py];
    let body = Color::hex(0xE8FAFF, 0.96);
    let edge = Color::rgba(0.05, 0.08, 0.12, 0.92);
    let outer = vec![[
        TriVert::new(tip[0], tip[1], 0.0, 0.0, edge),
        TriVert::new(tip[0] + 18.0, tip[1] + 12.0, 0.0, 0.0, edge),
        TriVert::new(tip[0] + 2.0, tip[1] + 22.0, 0.0, 0.0, edge),
    ]];
    let inner = vec![[
        TriVert::new(tip[0] + 2.0, tip[1] + 3.0, 0.0, 0.0, body),
        TriVert::new(tip[0] + 14.0, tip[1] + 11.5, 0.0, 0.0, body),
        TriVert::new(tip[0] + 3.5, tip[1] + 18.5, 0.0, 0.0, body),
    ]];
    list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend: BlendMode::Translucent, tris: outer });
    list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend: BlendMode::Translucent, tris: inner });
}

/// Draws the open book for `m` over the whole clip rect of `list`.
pub fn draw_book(list: &mut DrawList, m: &BookModel) {
    if m.layout == PageLayout::Spread && m.page_turn_t != 0.0 {
        // `page_turn_t` > 0 sweeps forward from the previous page, < 0 back from the next one.
        let forward = m.page_turn_t > 0.0;
        let other = if forward { m.selected.checked_sub(1) } else { Some(m.selected + 1).filter(|&n| n < m.filtered_indices().len()) };
        if let Some(other) = other {
            let mut left = m.clone();
            (left.selected, left.page_turn_t, left.portrait) = (other, 0.0, m.turn_portrait);
            let mut arrive = m.clone();
            arrive.page_turn_t = 0.0;
            let t = if forward { m.page_turn_t } else { 1.0 + m.page_turn_t };
            draw_turn(list, &left, &arrive, t, forward);
            return;
        }
    }
    let fit = Fit::new(list.clip_x, list.clip_y);
    let (clip_x, clip_y) = (list.clip_x, list.clip_y);
    list.fill_rect(0.0, 0.0, clip_x, clip_y, Color::rgba(0.0, 0.0, 0.0, 0.42));
    let mut p = Page { list, fit };
    // A spread across both pages shades the spine less, so what lies over it stays readable.
    p.book(if m.layout == PageLayout::Big { 0.22 } else { 0.55 });
    p.tabs(m);
    let (entry, at, count) = shown(m);
    p.text(214.0, 40.0, &m.book_name.to_uppercase(), TextStyle::HeaderGoBold, 34.0, palette::ARK_HEADER_TEXT, TextAlign::Left, false);
    let Some(e) = entry else {
        let empty = if !m.search.is_empty() {
            "No dino matches that search"
        } else if m.tab == BookTab::Slots {
            "No dinos in your slots yet"
        } else {
            "No dinos discovered yet"
        };
        p.text(565.0, 500.0, empty, TextStyle::UiSemiBold, 30.0, INK_SOFT, TextAlign::Center, true);
        if m.tab == BookTab::Slots && m.max_capacity > 0 {
            p.text(565.0, 548.0, &format!("0 / {} slots carried  -  Left click a tame to discover", m.max_capacity), TextStyle::UiSemiBold, 20.0, INK_SOFT, TextAlign::Center, true);
        }
        p.hints(&[("Tab", "Tabs"), ("Esc", "Close")]);
        return;
    };
    match m.layout {
        PageLayout::Spread => spread(&mut p, m, e, at, count),
        PageLayout::Index => index(&mut p, m, e, at, count),
        PageLayout::Big => big(&mut p, m, e, at, count),
    }
}

fn spread(p: &mut Page, m: &BookModel, e: &SpellEntry, at: usize, count: usize) {
    spread_left(p, m, e, at, count);
    spread_right(p, m, e);
    p.hints(&[("Left/Right", "Turn page"), ("Enter", "Summon"), ("Tab", "Tabs"), ("Type", "Search"), ("Esc", "Close")]);
}

fn spread_left(p: &mut Page, m: &BookModel, e: &SpellEntry, at: usize, count: usize) {
    let art = portrait_design_rect(PageLayout::Spread);
    heading(p, e, 565.0, 154.0, 50.0);
    p.ground_glyph(e, m, art[0] + art[2] * 0.5, art[1] + art[3] * 0.87, 252.0);
    p.portrait(art, m);
    p.text(565.0, 966.0, &format!("{} / {count}", at + 1), TextStyle::UiSemiBold, 20.0, INK_SOFT, TextAlign::Center, true);
}

fn spread_right(p: &mut Page, m: &BookModel, e: &SpellEntry) {
    // Right page: the stored dino's card, on ARK's glass.
    let card = [1010.0, 130.0, 690.0, 790.0];
    p.slice(card, 12.0, Color::rgba(1.0, 1.0, 1.0, 0.97), ArkUiTex::ToolTipBg);
    p.slice(card, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.9), ArkUiTex::BaseBorderNormal);
    let x = card[0] + 24.0;
    p.slice([x, 154.0, 148.0, 148.0], 5.0, Color::rgba(1.0, 1.0, 1.0, 0.98), ArkUiTex::BaseBorderNormal);
    p.glyph(e, m, x + 74.0, 228.0, 64.0);
    let title = format!("{} - Lvl {}", e.display_title(), e.level);
    p.text(x + 168.0, 172.0, &title, TextStyle::HeaderGoBold, 36.0, palette::ARK_HEADER_TEXT, TextAlign::Left, false);
    let (sex, tint) = if e.is_female { ("Female", FEMALE) } else { ("Male", MALE) };
    p.text(x + 168.0, 214.0, &format!("{}  -  {sex}", e.species_name), TextStyle::UiSemiBold, 22.0, tint, TextAlign::Left, false);
    p.swatches([x + 168.0, 252.0, 474.0, 42.0], e);
    vitals(p, e, x, 330.0, 642.0, 40.0, 12.0);
    p.slice([x, 548.0, 642.0, 160.0], 5.0, Color::rgba(1.0, 1.0, 1.0, 0.98), ArkUiTex::BaseBorderNormal);
    stat_grid(p, e, x + 16.0, 566.0);
    if let Some(saddle) = &e.saddle_label {
        p.text(x + 321.0, 736.0, saddle, TextStyle::UiSemiBold, 20.0, Color::hex(0xBCF4FF, 1.0), TextAlign::Center, false);
    }
    p.button([x, 800.0, 642.0, 84.0], "Summon", "Enter", true);
}

/// One leaf half way over: `t` runs 0..1 from `from`'s spread to `to`'s, the leaf sweeping right
/// to left (`forward`) or back. Under it lie the two pages it leaves and uncovers.
pub fn draw_turn(list: &mut DrawList, from: &BookModel, to: &BookModel, t: f32, forward: bool) {
    let (t, from, to) = if forward { (t, from, to) } else { (1.0 - t, to, from) };
    let fit = Fit::new(list.clip_x, list.clip_y);
    let (clip_x, clip_y) = (list.clip_x, list.clip_y);
    list.fill_rect(0.0, 0.0, clip_x, clip_y, Color::rgba(0.0, 0.0, 0.0, 0.42));
    let mut p = Page { list: &mut *list, fit };
    p.book(0.55);
    p.tabs(to);
    p.text(214.0, 40.0, &to.book_name.to_uppercase(), TextStyle::HeaderGoBold, 34.0, palette::ARK_HEADER_TEXT, TextAlign::Left, false);
    let ((Some(a), at, count), (Some(b), bt, _)) = (shown(from), shown(to)) else { return };
    spread_left(&mut p, from, a, at, count);
    spread_right(&mut p, to, b);
    p.hints(&[("Left/Right", "Turn page"), ("Enter", "Summon"), ("Tab", "Tabs"), ("Type", "Search"), ("Esc", "Close")]);

    // The leaf: its front is the old right page, its back the new left one.
    let angle = t.clamp(0.0, 1.0) * std::f32::consts::PI;
    let mut leaf = DrawList::new(clip_x, clip_y);
    let mut q = Page { list: &mut leaf, fit };
    let paper = Color::hex(0xEBDDBF, 1.0);
    if angle < std::f32::consts::FRAC_PI_2 {
        q.atlas([960.0, 92.0, 790.0, 912.0], atlas::PAGE_RIGHT, paper);
        spread_right(&mut q, from, a);
    } else {
        q.atlas([170.0, 92.0, 790.0, 912.0], atlas::PAGE_LEFT, paper);
        spread_left(&mut q, to, b, bt, count);
    }
    let width = angle.cos().abs();
    let spine = fit.ox + 960.0 * fit.k;
    let middle = fit.oy + 548.0 * fit.k;
    let lift = angle.sin() * 0.07;
    let outer = 790.0 * fit.k;
    // Squash toward the spine and let the free edge rise: affine, so straight art stays exact.
    transform(&mut leaf, |x, y| {
        let d = (x - spine) * width;
        let rise = (d.abs() / outer) * lift;
        (spine + d, middle + (y - middle) * (1.0 + rise))
    });
    list.cmds.extend(leaf.cmds);
    // The shade the leaf carries and throws.
    let side = if angle < std::f32::consts::FRAC_PI_2 { 1.0 } else { -1.0 };
    let edge = spine + side * outer * width;
    let mut p = Page { list, fit };
    let dark = Color::rgba(0.05, 0.03, 0.02, 0.45 * angle.sin());
    let clear = Color::rgba(0.05, 0.03, 0.02, 0.0);
    let ex = (edge - fit.ox) / fit.k;
    let x0 = ex.min(960.0);
    let w = (ex - 960.0).abs();
    let (near, far) = if side > 0.0 { (clear, dark) } else { (dark, clear) };
    p.fade_x([x0, 92.0, w, 912.0], near, far);
    let (fall_near, fall_far) = if side > 0.0 { (dark, clear) } else { (clear, dark) };
    p.fade_x([if side > 0.0 { ex } else { ex - 60.0 }, 92.0, 60.0, 912.0], fall_near, fall_far);
}

/// Moves every vertex of `list` through `map`. Lettering cannot be squashed, so a line of text is
/// kept only where the map leaves its page at (nearly) full width.
pub fn transform(list: &mut DrawList, map: impl Fn(f32, f32) -> (f32, f32)) {
    for cmd in std::mem::take(&mut list.cmds) {
        match cmd {
            DrawCmd::Text { x, y, text, font, style, scale, color, align, center_y, shadow } => {
                let (ax, ay) = map(x, y);
                let stretch = (map(x + 10.0, y).0 - ax) / 10.0;
                if stretch > 0.86 {
                    list.cmds.push(DrawCmd::Text { x: ax, y: ay, text, font, style, scale: scale * stretch.min(1.15), color, align, center_y, shadow });
                }
            }
            other => {
                let mut flat = DrawList::new(list.clip_x, list.clip_y);
                flat.cmds.push(other);
                for item in crate::lower::lower(&flat, |_| true) {
                    let crate::lower::Lowered::Tris { tex, blend, tris } = item else { continue };
                    let moved = |pos: [f32; 2], uv: [f32; 2], c: [f32; 4]| {
                        let (x, y) = map(pos[0], pos[1]);
                        TriVert::new(x, y, uv[0], uv[1], Color::rgba(c[0], c[1], c[2], c[3]))
                    };
                    let tris = tris.iter().map(|t| [moved(t.v0_pos, t.v0_uv, t.v0_color), moved(t.v1_pos, t.v1_uv, t.v1_color), moved(t.v2_pos, t.v2_uv, t.v2_color)]).collect();
                    list.cmds.push(DrawCmd::Triangle { tex, blend, tris });
                }
            }
        }
    }
}

/// Rows the index page holds.
pub const INDEX_ROWS: usize = 7;

fn tier_label(tier: u8) -> &'static str {
    match tier {
        2 => "Fabricator",
        3 => "Tek",
        _ => "Metal",
    }
}

fn index(p: &mut Page, m: &BookModel, e: &SpellEntry, at: usize, count: usize) {
    // Search box + live carried-slot counter.
    let glass = Color::rgba(1.0, 1.0, 1.0, 0.96);
    p.slice([206.0, 130.0, 720.0, 56.0], 6.0, glass, ArkUiTex::ToolTipBg);
    p.slice([206.0, 130.0, 720.0, 56.0], 4.0, glass, ArkUiTex::BaseBorderNormal);
    p.icon([222.0, 142.0, 32.0, 32.0], STAT_CYAN, ArkUiTex::IconSearch);
    let (query, tint) = if m.search.is_empty() { ("Type a name or species...", palette::ARK_MUTED_TEXT) } else { (m.search.as_str(), STAT_CYAN) };
    p.text(266.0, 158.0, query, TextStyle::UiSemiBold, 22.0, tint, TextAlign::Left, false);
    p.text(910.0, 158.0, &format!("{}/{} slots · {}", m.total_stored, m.max_capacity, tier_label(m.book_tier)), TextStyle::StatValue, 19.0, STAT_CYAN, TextAlign::Right, false);

    let filtered = m.filtered_indices();
    let first = index_first_row(at, count);
    let mut drawn_rows = 0usize;
    for (row, (n, &i)) in filtered.iter().enumerate().skip(first).take(INDEX_ROWS).enumerate() {
        let other = &m.entries[i];
        let r = index_row_rect(row);
        let y = r[1];
        let on = n == at;
        p.slice(r, 8.0, Color::rgba(1.0, 1.0, 1.0, if on { 0.98 } else { 0.9 }), ArkUiTex::ToolTipBg);
        p.slice(r, 5.0, glass, if on { ArkUiTex::ItemSelectedBox } else { ArkUiTex::BaseBorderNormal });
        p.glyph(other, m, 262.0, y + 50.0, 40.0);
        p.text(322.0, y + 30.0, other.display_title(), TextStyle::HeaderGoBold, 29.0, if on { Color::hex(0xFFFFFF, 1.0) } else { palette::ARK_HEADER_TEXT }, TextAlign::Left, false);
        let state_label = if other.is_shiny && other.in_book {
            "Shiny · In book"
        } else if other.is_shiny {
            "Shiny · Discovered"
        } else if other.in_book {
            "In book"
        } else {
            "Discovered"
        };
        let state_col = if other.is_shiny {
            Color::hex(0xE8D2FF, 1.0)
        } else if other.in_book {
            STAT_CYAN
        } else {
            palette::ARK_MUTED_TEXT
        };
        p.text(322.0, y + 68.0, &format!("{}  ·  {state_label}", other.species_name), TextStyle::UiSemiBold, 19.0, state_col, TextAlign::Left, false);
        p.text(908.0, y + 30.0, &format!("Lvl {}", other.level), TextStyle::StatValue, 24.0, STAT_CYAN, TextAlign::Right, false);
        p.bar([688.0, y + 58.0, 220.0, 24.0], "", other.health_cur, other.health_max, HEALTH_RED);
        if other.favorite {
            p.icon([642.0, y + 14.0, 30.0, 30.0], Color::hex(0xFFD36B, 1.0), ArkUiTex::IconMapMarker);
        }
        drawn_rows += 1;
    }
    // On the Slots tab, show open slots clearly so players see what their book holds right now.
    if m.tab == BookTab::Slots {
        let open_slots = m.max_capacity.saturating_sub(m.total_stored);
        for extra in 0..open_slots {
            if drawn_rows + extra >= INDEX_ROWS {
                break;
            }
            let y = 200.0 + (drawn_rows + extra) as f32 * 108.0;
            let r = [206.0, y, 720.0, 100.0];
            p.slice(r, 4.0, Color::rgba(0.65, 0.56, 0.44, 0.48), ArkUiTex::BaseBorderNormal);
            p.text(566.0, y + 50.0, &format!("Empty slot {}", m.total_stored + extra + 1), TextStyle::UiSemiBold, 21.0, INK_SOFT, TextAlign::Center, true);
        }
    }
    // Right page: the chosen dino.
    let art = portrait_design_rect(PageLayout::Index);
    heading(p, e, 1355.0, 144.0, 44.0);
    p.ground_glyph(e, m, art[0] + art[2] * 0.5, art[1] + art[3] * 0.85, 220.0);
    p.portrait(art, m);
    let panel = [1004.0, 704.0, 702.0, 272.0];
    p.slice(panel, 10.0, Color::rgba(1.0, 1.0, 1.0, 0.97), ArkUiTex::ToolTipBg);
    p.slice(panel, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.9), ArkUiTex::BaseBorderNormal);
    let s = &e.stats;
    p.bar([1020.0, 718.0, 332.0, 36.0], "Health", e.health_cur, e.health_max, HEALTH_RED);
    p.bar([1358.0, 718.0, 332.0, 36.0], "Stamina", s.stamina_cur, e.stamina_max, STAMINA_TEAL);
    p.bar([1020.0, 762.0, 332.0, 36.0], "Food", s.food_cur, s.food_max, FOOD_ORANGE);
    p.bar([1358.0, 762.0, 332.0, 36.0], "Torpor", s.torpor_cur, s.torpor_max, TORPOR_PURPLE);
    p.stat(1026.0, 812.0, ArkUiTex::StatWeight, "Weight", &or_unknown(e.weight_max, whole));
    p.stat(1372.0, 812.0, ArkUiTex::StatMelee, "Melee", &or_unknown(e.melee_pct, |v| format!("{v:.1} %")));
    p.stat(1026.0, 850.0, ArkUiTex::StatSpeed, "Speed", &or_unknown(s.speed_pct, |v| format!("{v:.1} %")));
    p.stat(1372.0, 850.0, ArkUiTex::HubTame, "Imprint", &format!("{} %", e.imprint_pct));
    if e.in_book {
        p.button(INDEX_SUMMON_RECT, "Summon", "Enter", true);
    } else if m.total_stored >= m.max_capacity {
        p.text(1355.0, 930.0, "Clear a slot in your dino book", TextStyle::UiSemiBold, 22.0, Color::hex(0xFFE08A, 1.0), TextAlign::Center, false);
    } else {
        p.button(INDEX_SUMMON_RECT, "Discovered - left click in world to reclaim", "LMB", false);
    }
    p.hints(&[("Click", "Select / Tabs"), ("Enter", "Summon"), ("Tab", "Tabs"), ("Type", "Search"), ("Esc", "Close")]);
}

fn big(p: &mut Page, m: &BookModel, e: &SpellEntry, at: usize, count: usize) {
    // ARK's targeting info, centred over the dino.
    let title = format!("{}  -  Lvl {}", e.display_title(), e.level).to_uppercase();
    p.text(960.0, 140.0, &title, TextStyle::HeaderGoBold, 46.0, INK, TextAlign::Center, true);
    let sex = if e.is_female { "Female" } else { "Male" };
    let grown = if e.is_baby { format!("  -  {:.0}% grown", e.baby_age * 100.0) } else { String::new() };
    p.text(960.0, 178.0, &format!("{}  -  {sex}{grown}", e.species_name), TextStyle::UiSemiBold, 23.0, INK, TextAlign::Center, true);
    p.bar([760.0, 196.0, 400.0, 34.0], "Health", e.health_cur, e.health_max, HEALTH_RED);
    let art = portrait_design_rect(PageLayout::Big);
    p.ground_glyph(e, m, art[0] + art[2] * 0.5, art[1] + art[3] * 0.85, 350.0);
    p.portrait(art, m);

    // Bottom band: the other bars, the few numbers that matter, and the cast.
    let band = [196.0, 846.0, 1528.0, 140.0];
    p.slice(band, 10.0, Color::rgba(1.0, 1.0, 1.0, 0.97), ArkUiTex::ToolTipBg);
    p.slice(band, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.9), ArkUiTex::BaseBorderNormal);
    let s = &e.stats;
    p.bar([216.0, 862.0, 360.0, 32.0], "Stamina", s.stamina_cur, e.stamina_max, STAMINA_TEAL);
    p.bar([216.0, 900.0, 360.0, 32.0], "Food", s.food_cur, s.food_max, FOOD_ORANGE);
    p.bar([216.0, 938.0, 360.0, 32.0], "Torpor", s.torpor_cur, s.torpor_max, TORPOR_PURPLE);
    p.stat(606.0, 866.0, ArkUiTex::StatWeight, "Weight", &or_unknown(e.weight_max, whole));
    p.stat(606.0, 926.0, ArkUiTex::StatMelee, "Melee", &or_unknown(e.melee_pct, |v| format!("{v:.1} %")));
    p.stat(930.0, 866.0, ArkUiTex::StatSpeed, "Speed", &or_unknown(s.speed_pct, |v| format!("{v:.1} %")));
    p.stat(930.0, 926.0, ArkUiTex::HubTame, "Imprint", &format!("{} %", e.imprint_pct));
    p.button([1270.0, 868.0, 430.0, 96.0], "Summon", "Enter", true);

    // Neighbouring dinos as their glyphs, at the page edges.
    let filtered = m.filtered_indices();
    for (side, x, key) in [(-1isize, 250.0, "Left"), (1, 1670.0, "Right")] {
        let n = at as isize + side;
        if n < 0 || n as usize >= count {
            continue;
        }
        let other = &m.entries[filtered[n as usize]];
        p.glyph(other, m, x, 520.0, 56.0);
        p.text(x, 596.0, other.display_title(), TextStyle::UiSemiBold, 20.0, INK, TextAlign::Center, true);
        p.keycap(x - 11.0 - key.len() as f32 * 5.5, 620.0, key);
    }
    p.hints(&[("Left/Right", "Turn page"), ("Enter", "Summon"), ("Tab", "Tabs"), ("Type", "Search"), ("Esc", "Close")]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spell_book::sample_book;

    fn words(list: &DrawList) -> String {
        list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn every_layout_shows_the_chosen_dino_and_its_vitals_on_any_screen() {
        for layout in [PageLayout::Spread, PageLayout::Index, PageLayout::Big] {
            for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (2560.0, 1440.0), (3440.0, 1440.0), (1280.0, 1024.0)] {
                let mut m = sample_book();
                m.layout = layout;
                m.portrait = Some(TextureRef::InspectRenderTarget { native_res: 1 });
                let mut list = DrawList::new(w, h);
                draw_book(&mut list, &m);
                let said = words(&list);
                let name = m.entries[0].display_title();
                assert!(said.to_lowercase().contains(&name.to_lowercase()), "{layout:?} {w}x{h}: {said}");
                for need in ["Health", "Stamina", "Food", "Torpor", "Weight", "Imprint", "Summon"] {
                    assert!(said.contains(need), "{layout:?} is missing {need}");
                }
                let [x, y, pw, ph] = portrait_rect(layout, w, h);
                assert!(x >= 0.0 && y >= 0.0 && x + pw <= w + 0.5 && y + ph <= h + 0.5);
            }
        }
    }

    #[test]
    fn a_value_the_server_did_not_send_reads_as_unknown_not_zero() {
        let mut m = sample_book();
        m.entries[0].stats = Default::default();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_book(&mut list, &m);
        let said = words(&list);
        assert!(said.lines().any(|l| l == "?"), "{said}");
        assert!(!said.contains("0 / 0"), "{said}");
    }

    #[test]
    fn slots_and_discovered_tabs_separate_carried_dinos_from_memory() {
        let mut m = sample_book();
        m.tab = BookTab::Slots;
        assert_eq!(m.filtered_indices().len(), 3);
        m.tab = BookTab::Discovered;
        assert_eq!(m.filtered_indices().len(), 8);
        let mut list = DrawList::new(1920.0, 1080.0);
        m.tab = BookTab::Slots;
        draw_book(&mut list, &m);
        let said = words(&list);
        assert!(said.contains("Empty slot 4"), "{said}");
        assert!(said.contains("3/5 slots"), "{said}");
    }

    #[test]
    fn an_empty_search_says_so() {
        let mut m = sample_book();
        m.search = "zzzz".into();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_book(&mut list, &m);
        assert!(words(&list).contains("No dino matches"));
    }

    #[test]
    fn mouse_hit_test_matches_tabs_rows_and_summon_button() {
        let mut m = sample_book();
        m.layout = PageLayout::Index;
        m.tab = BookTab::Discovered;
        // Click Slots tab (index 0) and Discovered tab (index 1).
        assert_eq!(hit_test(&m, 1920.0, 1080.0, 1020.0, 72.0), BookAction::SelectTab(BookTab::Slots));
        assert_eq!(hit_test(&m, 1920.0, 1080.0, 1135.0, 68.0), BookAction::SelectTab(BookTab::Discovered));
        // Click row 2 in Index layout.
        assert_eq!(hit_test(&m, 1920.0, 1080.0, 450.0, 200.0 + 2.0 * 108.0 + 40.0), BookAction::SelectRow(2));
        // Click Summon on carried entry.
        assert_eq!(hit_test(&m, 1920.0, 1080.0, 1300.0, 930.0), BookAction::Summon);
        // Scaled 1280x720 viewport maps identically.
        let k = 1280.0 / 1920.0;
        assert_eq!(hit_test(&m, 1280.0, 720.0, 1300.0 * k, 930.0 * k), BookAction::Summon);
        // Discovered-only entry does not trigger Summon.
        m.selected = m.entries.iter().position(|e| !e.in_book).unwrap();
        assert_eq!(hit_test(&m, 1920.0, 1080.0, 1300.0, 930.0), BookAction::None);
        // Empty tab still allows clicking back to Slots.
        m.search = "zzzz".into();
        assert_eq!(hit_test(&m, 1920.0, 1080.0, 1020.0, 72.0), BookAction::SelectTab(BookTab::Slots));
    }

    #[test]
    fn item_icon_portrait_stays_square_above_ground_rune() {
        let mut m = sample_book();
        m.layout = PageLayout::Index;
        m.portrait = Some(TextureRef::ItemIcon { key: "dino_species", native_res: 0x2000_0000 });
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_book(&mut list, &m);
        let quad = list
            .cmds
            .iter()
            .find_map(|c| match c {
                DrawCmd::TexturedQuad { w, h, tex: TextureRef::ItemIcon { native_res: 0x2000_0000, .. }, .. } => Some((*w, *h)),
                _ => None,
            })
            .expect("item icon quad drawn");
        assert!((quad.0 - quad.1).abs() < 0.1, "dino icon should stay square, got {quad:?}");
    }
}
