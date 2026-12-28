//! The map's wild dino heatmap: what the server counted (`ark_contracts::map_heat`), turned into
//! "how many are within about 250 m of here" and drawn as colour over the map, with its legend.
//! Nothing here is guessed: no counts from the server, no heat.

use crate::hud::ark_ui::{draw_ark_box, ArkUiTex, tex_ref};
use crate::hud::canvas::{Color, FontKind, palette};
use crate::hud::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, TriVert};
use ark_contracts::map_heat::{ALL, Assembler, CELL_CM, HeatCell, HeatData, SpeciesCount, encode_request};
use std::time::{Duration, Instant};

/// A dino counts fully this close to a point, and fades out to nothing at `REACH_CM`.
const NEAR_CM: f32 = 20_000.0;
const REACH_CM: f32 = 30_000.0;
/// What the legend and the hover card call that distance.
const WITHIN_CM: f32 = 25_000.0;
pub const WITHIN_LABEL: &str = "250 m";
const SAMPLE_CM: f32 = 5_000.0;
const REFRESH: Duration = Duration::from_secs(10);
/// No answer this long after asking means the server does not count.
const GIVE_UP: Duration = Duration::from_secs(8);

/// Cold to hot: one dino is always the first colour, the busiest spot the last.
const RAMP: [(f32, f32, f32); 5] =
    [(0.16, 0.66, 1.00), (0.20, 0.90, 0.45), (1.00, 0.88, 0.18), (1.00, 0.52, 0.08), (0.95, 0.12, 0.10)];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HeatStatus {
    Counting,
    /// The server never answered: it does not send counts.
    NoCounts,
    Live { age_s: u64 },
}

/// Dino density on a lattice over the counted squares.
#[derive(Clone, Debug, Default)]
pub struct Field {
    origin: [f32; 2],
    cols: usize,
    rows: usize,
    values: Vec<f32>,
    cells: Vec<HeatCell>,
    /// The busiest spot's value, at least 1 when anything is alive.
    pub peak: f32,
}

fn weight(d: f32) -> f32 {
    if d <= NEAR_CM {
        1.0
    } else if d >= REACH_CM {
        0.0
    } else {
        let t = (REACH_CM - d) / (REACH_CM - NEAR_CM);
        t * t * (3.0 - 2.0 * t)
    }
}

fn centre(c: &HeatCell) -> [f32; 2] {
    [(f32::from(c.ix) + 0.5) * CELL_CM, (f32::from(c.iy) + 0.5) * CELL_CM]
}

impl Field {
    pub fn new(cells: &[HeatCell]) -> Self {
        // Every ARK map lies well inside this; a stray dino outside it is not worth a huge lattice.
        let cells: Vec<HeatCell> = cells.iter().copied().filter(|c| centre(c).iter().all(|v| v.abs() < 2e6)).collect();
        let Some(first) = cells.first().map(centre) else { return Self::default() };
        let (mut lo, mut hi) = (first, first);
        for c in &cells {
            let p = centre(c);
            for a in 0..2 {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
        }
        let origin = [lo[0] - REACH_CM, lo[1] - REACH_CM];
        let cols = ((hi[0] + REACH_CM - origin[0]) / SAMPLE_CM) as usize + 2;
        let rows = ((hi[1] + REACH_CM - origin[1]) / SAMPLE_CM) as usize + 2;
        let mut values = vec![0.0f32; cols * rows];
        let span = (REACH_CM / SAMPLE_CM) as usize + 1;
        for c in &cells {
            let p = centre(c);
            let cx = ((p[0] - origin[0]) / SAMPLE_CM) as usize;
            let cy = ((p[1] - origin[1]) / SAMPLE_CM) as usize;
            for y in cy.saturating_sub(span)..(cy + span + 1).min(rows) {
                for x in cx.saturating_sub(span)..(cx + span + 1).min(cols) {
                    let dx = origin[0] + x as f32 * SAMPLE_CM - p[0];
                    let dy = origin[1] + y as f32 * SAMPLE_CM - p[1];
                    values[y * cols + x] += weight(dx.hypot(dy)) * c.count as f32;
                }
            }
        }
        let peak = values.iter().fold(0.0f32, |a, &b| a.max(b)).round().max(1.0);
        Self { origin, cols, rows, values, cells, peak }
    }

    /// Dinos around a world position (a lone dino reads 1 within `NEAR_CM`).
    pub fn value_at(&self, x: f32, y: f32) -> f32 {
        let fx = (x - self.origin[0]) / SAMPLE_CM;
        let fy = (y - self.origin[1]) / SAMPLE_CM;
        if !(fx >= 0.0 && fy >= 0.0) || self.cols < 2 || self.rows < 2 {
            return 0.0;
        }
        let (ix, iy) = (fx as usize, fy as usize);
        if ix + 1 >= self.cols || iy + 1 >= self.rows {
            return 0.0;
        }
        let (tx, ty) = (fx - ix as f32, fy - iy as f32);
        let at = |x: usize, y: usize| self.values[y * self.cols + x];
        let top = at(ix, iy) * (1.0 - tx) + at(ix + 1, iy) * tx;
        let bottom = at(ix, iy + 1) * (1.0 - tx) + at(ix + 1, iy + 1) * tx;
        top * (1.0 - ty) + bottom * ty
    }

    /// The counted dinos whose square's centre is within `WITHIN_CM`.
    pub fn count_within(&self, x: f32, y: f32) -> u32 {
        self.cells
            .iter()
            .filter(|c| {
                let p = centre(c);
                (p[0] - x).hypot(p[1] - y) <= WITHIN_CM
            })
            .map(|c| c.count)
            .sum()
    }
}

/// The colour for `value` dinos when the busiest spot has `peak`.
pub fn color(value: f32, peak: f32) -> Color {
    let t = ((value - 1.0) / (peak.max(5.0) - 1.0)).clamp(0.0, 1.0) * (RAMP.len() - 1) as f32;
    let i = (t as usize).min(RAMP.len() - 2);
    let f = t - i as f32;
    let (a, b) = (RAMP[i], RAMP[i + 1]);
    let alpha = if value < 1.0 { 0.64 * value.max(0.0) } else { 0.64 + 0.2 * t / (RAMP.len() - 1) as f32 };
    Color::rgba(a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f, a.2 + (b.2 - a.2) * f, alpha)
}

fn quad(list: &mut Vec<[TriVert; 3]>, p: [[f32; 2]; 4], c: [Color; 4]) {
    let v = |i: usize| TriVert::new(p[i][0], p[i][1], 0.0, 0.0, c[i]);
    list.push([v(0), v(1), v(2)]);
    list.push([v(0), v(2), v(3)]);
}

fn submit(list: &mut DrawList, tris: Vec<[TriVert; 3]>) {
    if !tris.is_empty() {
        list.cmds.push(DrawCmd::Triangle { tex: TextureRef::White, blend: BlendMode::Translucent, tris });
    }
}

/// Paints the field over the screen rectangle `[x, y, w, h]` on a `step`-pixel lattice.
/// `to_world` gives the world position under a pixel, `None` outside the map's shape.
pub fn draw(list: &mut DrawList, field: &Field, rect: [f32; 4], step: f32, to_world: impl Fn(f32, f32) -> Option<(f32, f32)>) {
    let [x, y, w, h] = rect;
    if field.values.is_empty() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let cols = (w / step.max(1.0)).ceil() as usize;
    let rows = (h / step.max(1.0)).ceil() as usize;
    let at = |i: usize, j: usize| {
        let p = [x + w * i as f32 / cols as f32, y + h * j as f32 / rows as f32];
        to_world(p[0], p[1]).map(|(wx, wy)| (p, field.value_at(wx, wy)))
    };
    let mut tris = Vec::new();
    let mut above: Vec<_> = (0..=cols).map(|i| at(i, 0)).collect();
    for j in 1..=rows {
        let below: Vec<_> = (0..=cols).map(|i| at(i, j)).collect();
        for i in 0..cols {
            let (Some(a), Some(b), Some(c), Some(d)) = (above[i], above[i + 1], below[i + 1], below[i]) else { continue };
            if a.1.max(b.1).max(c.1).max(d.1) <= 0.0 {
                continue;
            }
            quad(&mut tris, [a.0, b.0, c.0, d.0], [a.1, b.1, c.1, d.1].map(|v| color(v, field.peak)));
        }
        above = below;
    }
    submit(list, tris);
}

pub const LEGEND_W: f32 = 232.0;
pub const LEGEND_H: f32 = 58.0;

/// The card that says what the colours mean: what is counted, how many, and the scale.
pub fn draw_legend(list: &mut DrawList, x: f32, y: f32, label: &str, total: u32, peak: f32) {
    draw_ark_box(list, x, y, LEGEND_W, LEGEND_H, false);
    let title = format!("{}  ({total})", label.to_ascii_uppercase());
    list.draw_styled_text(x + 9.0, y + 12.0, &title, TextStyle::HeaderGoBold, FontKind::Small, 0.76, palette::ARK_HEADER_TEXT, TextAlign::Left, true);
    let (bx, by, bw, bh) = (x + 10.0, y + 22.0, LEGEND_W - 20.0, 9.0);
    if total == 0 {
        list.draw_styled_text(bx, by + 8.0, "None alive right now", TextStyle::UiSemiBold, FontKind::Small, 0.72, palette::ARK_MUTED_TEXT, TextAlign::Left, true);
        return;
    }
    let top = peak.max(1.0);
    // The bar covers exactly the counts on this map: 1 up to the busiest spot.
    let steps = 32;
    let mut tris = Vec::new();
    for i in 0..steps {
        let (t0, t1) = (i as f32 / steps as f32, (i + 1) as f32 / steps as f32);
        let (c0, c1) = (color(1.0 + t0 * (top - 1.0), peak).with_alpha(1.0), color(1.0 + t1 * (top - 1.0), peak).with_alpha(1.0));
        let (x0, x1) = (bx + bw * t0, bx + bw * t1);
        quad(&mut tris, [[x0, by], [x1, by], [x1, by + bh], [x0, by + bh]], [c0, c1, c1, c0]);
    }
    submit(list, tris);
    list.draw_nine_slice(bx - 1.0, by - 1.0, bw + 2.0, bh + 2.0, 3.0, Color::rgba(1.0, 1.0, 1.0, 0.7), tex_ref(ArkUiTex::BaseBorderNormal));
    let n = top as u32;
    let mut tick = |at: f32, value: u32, align: TextAlign| {
        list.draw_styled_text(bx + bw * at, y + 39.0, &value.to_string(), TextStyle::StatValue, FontKind::Small, 0.72, palette::ARK_UI_TEXT, align, true);
    };
    tick(0.0, 1, TextAlign::Left);
    if n >= 4 {
        tick(0.5, (1 + n) / 2, TextAlign::Center);
    }
    if n >= 2 {
        tick(1.0, n, TextAlign::Right);
    }
    let caption = format!("Colour = wild dinos within {WITHIN_LABEL}");
    list.draw_styled_text(x + LEGEND_W * 0.5, y + 51.0, &caption, TextStyle::UiSemiBold, FontKind::Small, 0.62, palette::ARK_MUTED_TEXT, TextAlign::Center, true);
}

/// What the map knows about the live wild dinos and what it is showing.
#[derive(Clone, Debug, Default)]
pub struct HeatView {
    /// The species on the map (`ALL` for every one), `None` when the heatmap is off.
    pub selection: Option<String>,
    assembler: Assembler,
    data: Option<HeatData>,
    field: Field,
    received: Option<Instant>,
    asked: Option<(Instant, String)>,
    /// First ask since the last answer.
    unanswered: Option<Instant>,
}

/// The name a selection goes by on screen.
pub fn label(selected: &str) -> &str {
    if selected == ALL { "All wild dinos" } else { selected }
}

impl HeatView {
    pub fn on_message(&mut self, arg: &str, now: Instant) {
        if let Some(data) = self.assembler.push(arg) {
            self.field = Field::new(&data.cells);
            self.data = Some(data);
            self.received = Some(now);
            self.unanswered = None;
        }
    }

    /// The request to send now, if the map is showing counts and they are due.
    pub fn poll(&mut self, now: Instant, showing: bool) -> Option<String> {
        if !showing {
            self.unanswered = None;
            return None;
        }
        let want = self.selection.clone().unwrap_or_else(|| ALL.to_string());
        if self.asked.as_ref().is_some_and(|(at, sel)| *sel == want && now.duration_since(*at) < REFRESH) {
            return None;
        }
        self.unanswered.get_or_insert(now);
        let request = encode_request(&want);
        self.asked = Some((now, want));
        Some(request)
    }

    pub fn status(&self, now: Instant) -> HeatStatus {
        match self.received {
            _ if self.unanswered.is_some_and(|t| now.duration_since(t) >= GIVE_UP) => HeatStatus::NoCounts,
            Some(at) => HeatStatus::Live { age_s: now.duration_since(at).as_secs() },
            None => HeatStatus::Counting,
        }
    }

    /// Every wild species alive, most numerous first; empty until the server has answered.
    pub fn species(&self) -> &[SpeciesCount] {
        self.data.as_ref().map_or(&[], |d| &d.species)
    }

    /// The selection's counts, once the answer for exactly that selection is here and the server
    /// is still answering.
    pub fn shown(&self, now: Instant) -> Option<(&str, u32, &Field)> {
        let data = self.data.as_ref()?;
        (self.selection.as_deref() == Some(data.selected.as_str()) && self.status(now) != HeatStatus::NoCounts)
            .then(|| (label(&data.selected), data.selected_total(), &self.field))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::map_heat::encode;

    fn cell(ix: i16, iy: i16, count: u32) -> HeatCell {
        HeatCell { ix, iy, count }
    }

    #[test]
    fn density_reads_as_the_real_number_of_dinos_there() {
        let f = Field::new(&[cell(0, 0, 1), cell(100, 0, 6), cell(101, 0, 3)]);
        assert!((f.value_at(5_000.0, 5_000.0) - 1.0).abs() < 1e-3, "a lone dino reads 1");
        assert!((f.value_at(1_010_000.0, 5_000.0) - 9.0).abs() < 1e-3, "a herd reads its size");
        assert_eq!(f.peak, 9.0);
        assert_eq!(f.value_at(500_000.0, 5_000.0), 0.0, "nothing where nothing lives");
        assert_eq!(f.count_within(1_010_000.0, 5_000.0), 9);
    }

    #[test]
    fn hotter_means_more_and_one_dino_is_never_red() {
        let lone = color(1.0, 1.0);
        let herd = color(9.0, 9.0);
        assert!(lone.b > lone.r && herd.r > herd.b && herd.a > lone.a);
        assert_eq!(color(1.0, 40.0), lone);
    }

    #[test]
    fn asks_while_showing_and_says_when_the_server_sends_no_counts() {
        let t0 = Instant::now();
        let mut v = HeatView::default();
        assert_eq!(v.poll(t0, false), None);
        assert_eq!(v.poll(t0, true), Some("mapheat *".into()));
        assert_eq!(v.poll(t0 + Duration::from_secs(1), true), None);
        assert_eq!(v.status(t0 + Duration::from_secs(1)), HeatStatus::Counting);
        assert_eq!(v.status(t0 + GIVE_UP), HeatStatus::NoCounts);
        v.selection = Some("Dire Bear".into());
        assert_eq!(v.poll(t0 + Duration::from_secs(1), true), Some("mapheat Dire~Bear".into()));
    }

    #[test]
    fn draws_only_the_selected_species_once_its_answer_is_here() {
        let t0 = Instant::now();
        let mut v = HeatView { selection: Some(ALL.into()), ..Default::default() };
        let data = HeatData { selected: ALL.into(), species: vec![SpeciesCount { name: "Dodo".into(), count: 2, path: String::new() }], cells: vec![cell(0, 0, 2)] };
        for m in encode(1, &data) {
            v.on_message(m.strip_prefix("mapheat ").unwrap(), t0);
        }
        let (name, total, field) = v.shown(t0).unwrap();
        assert_eq!((name, total), ("All wild dinos", 2));
        let mut list = DrawList::new(400.0, 400.0);
        draw(&mut list, field, [0.0, 0.0, 400.0, 400.0], 8.0, |sx, sy| Some(((sx - 200.0) * 500.0, (sy - 200.0) * 500.0)));
        assert!(matches!(&list.cmds[..], [DrawCmd::Triangle { tris, .. }] if !tris.is_empty()));
        v.selection = Some("Rex".into());
        assert!(v.shown(t0).is_none());
    }
}
