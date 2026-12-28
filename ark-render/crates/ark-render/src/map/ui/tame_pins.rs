//! Tribe tames on the minimap, glance map and full map: ARK's dark species silhouette on a round
//! of paper with a small mark for its sex, pins that would overlap merged into one with a count, and on the
//! full map a hover card with name, level, species and status.

use ::ark_ui::paper_map::{self, INK, PAPER, RED_INK, marks};
use crate::hud::canvas::{Color, FontKind};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::map::species_icon;
use crate::map::tames::MapTame;
use ark_contracts::map_tames::FLAG_FOLLOWING;
use std::collections::HashMap;

const CARD_MAX_LINES: usize = 8;

#[derive(Clone, Copy, Debug)]
pub(super) struct TamePinStyle {
    /// Icon edge in pixels.
    pub icon_px: f32,
    /// Pins whose centers are closer than this (pixels) merge into one.
    pub cluster_px: f32,
    /// Cursor position for the hover card (interactive full map only).
    pub hover: Option<[f32; 2]>,
}

pub(super) const MINIMAP_PINS: TamePinStyle = TamePinStyle { icon_px: 15.0, cluster_px: 12.0, hover: None };
pub(super) const GLANCE_PINS: TamePinStyle = TamePinStyle { icon_px: 17.0, cluster_px: 14.0, hover: None };

#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    /// Screen position of the first member (stable while the others move around it).
    pub center: [f32; 2],
    /// Indexes into the projected list, first member first.
    pub members: Vec<usize>,
}

/// Greedy screen-space clustering in input order: a point joins the first cluster whose center
/// lies within `radius`, otherwise it starts a new one. Grid buckets keep it linear.
pub fn cluster_points(points: &[(usize, [f32; 2])], radius: f32) -> Vec<Cluster> {
    let r = radius.max(1.0);
    let cell = |p: [f32; 2]| ((p[0] / r).floor() as i32, (p[1] / r).floor() as i32);
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    let mut out: Vec<Cluster> = Vec::new();
    for &(idx, p) in points {
        let (cx, cy) = cell(p);
        let hit = (-1..=1)
            .flat_map(|dx| (-1..=1).map(move |dy| (cx + dx, cy + dy)))
            .filter_map(|k| grid.get(&k))
            .flatten()
            .copied()
            .filter(|&ci| dist2(out[ci].center, p) <= r * r)
            .min();
        match hit {
            Some(ci) => out[ci].members.push(idx),
            None => {
                grid.entry((cx, cy)).or_default().push(out.len());
                out.push(Cluster { center: p, members: vec![idx] });
            }
        }
    }
    out
}

fn dist2(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

/// Draws every tame `project` places on screen. Returns the hovered pin's screen center and the
/// indexes of every tame merged into it, if any.
pub(super) fn draw_tame_pins(
    ctx: &mut DrawList,
    tames: &[MapTame],
    project: impl Fn([f32; 3]) -> Option<[f32; 2]>,
    below: impl Fn([f32; 3]) -> bool,
    style: TamePinStyle,
) -> Option<([f32; 2], Vec<usize>)> {
    let points: Vec<(usize, [f32; 2])> = tames.iter().enumerate().filter_map(|(i, t)| project(t.world).map(|p| (i, p))).collect();
    let clusters = cluster_points(&points, style.cluster_px);
    let pick_r = style.icon_px * 0.5 + 4.0;
    let mut hovered: Option<(f32, &Cluster)> = None;
    for c in &clusters {
        let first = &tames[c.members[0]];
        draw_pin(ctx, c.center, first, style.icon_px, c.members.len(), below(first.world));
        if let Some(cur) = style.hover {
            let d = dist2(cur, c.center);
            if d <= pick_r * pick_r && hovered.is_none_or(|(best, _)| d < best) {
                hovered = Some((d, c));
            }
        }
    }
    let (_, c) = hovered?;
    ctx.stroke_circle(c.center[0], c.center[1], pick_r + 1.0, 1.5, 24, paper_map::RED_INK);
    draw_hover_card(ctx, c, tames, style.hover.unwrap_or(c.center));
    Some((c.center, c.members.clone()))
}

fn draw_pin(ctx: &mut DrawList, [x, y]: [f32; 2], t: &MapTame, px: f32, count: usize, below: bool) {
    let r = px * 0.5 + 2.0;
    let (paper, ink) = if below { (marks::buried(PAPER), INK.with_alpha(0.55)) } else { (PAPER, INK) };
    // A follower is ringed in red.
    let rim = if t.flags & FLAG_FOLLOWING != 0 { RED_INK } else { ink };
    ctx.fill_circle(x, y, r + 1.2, 28, rim);
    ctx.fill_circle(x, y, r, 28, paper);
    let tex = species_icon::texture(&t.species_path);
    if crate::hud::canvas::texture_ptr(tex).is_some() {
        ctx.draw_textured_rect(x - px * 0.5, y - px * 0.5, px, px, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, ink.a), tex);
    } else {
        let initial: String = t.species_name.chars().take(1).collect();
        paper_map::letter(ctx, x, y, &initial, TextStyle::UiSemiBold, 0.74, ink, TextAlign::Center);
    }
    draw_sex(ctx, x + r * 0.86, y + r * 0.86, (px * 0.17).max(2.6), t.female(), ink);
    if count > 1 {
        let (bx, by, br) = (x + r * 0.78, y - r * 0.78, (px * 0.34).max(6.0));
        ctx.fill_circle(bx, by, br, 18, ink);
        let label = if count > 99 { "99+".to_string() } else { count.to_string() };
        paper_map::letter(ctx, bx, by, &label, TextStyle::UiSemiBold, 0.56, PAPER, TextAlign::Center);
    }
}

/// The old signs: a ring with a cross below it, or an arrow out of it.
fn draw_sex(ctx: &mut DrawList, x: f32, y: f32, r: f32, female: bool, ink: Color) {
    ctx.fill_circle(x, y, r + 1.6, 16, PAPER);
    ctx.stroke_circle(x, y, r, 1.3, 16, ink);
    if female {
        ctx.draw_line(x, y + r, x, y + r * 2.7, 1.3, ink);
        ctx.draw_line(x - r * 0.8, y + r * 1.9, x + r * 0.8, y + r * 1.9, 1.3, ink);
    } else {
        let (ax, ay) = (x + r * 1.9, y - r * 1.9);
        ctx.draw_line(x + r * 0.7, y - r * 0.7, ax, ay, 1.3, ink);
        ctx.draw_line(ax - r * 1.1, ay, ax, ay, 1.3, ink);
        ctx.draw_line(ax, ay, ax, ay + r * 1.1, 1.3, ink);
    }
}

/// Text lines for a hovered pin: name/level/species, then status; a cluster lists its tames.
pub fn hover_lines(c: &Cluster, tames: &[MapTame]) -> Vec<String> {
    if let [only] = c.members.as_slice() {
        let t = &tames[*only];
        let gender = if t.female() { "Female" } else { "Male" };
        return vec![t.title(), format!("{gender} · {}", t.status())];
    }
    let mut lines = vec![format!("{} tames here", c.members.len())];
    lines.extend(c.members.iter().take(CARD_MAX_LINES).map(|&i| tames[i].title()));
    if c.members.len() > CARD_MAX_LINES {
        lines.push(format!("+{} more", c.members.len() - CARD_MAX_LINES));
    }
    lines
}

fn draw_hover_card(ctx: &mut DrawList, c: &Cluster, tames: &[MapTame], cursor: [f32; 2]) {
    let lines = hover_lines(c, tames);
    let scale = 0.74;
    let line_h = 16.0;
    let w = lines.iter().map(|l| ctx.measure_text(l, FontKind::Small, scale).0).fold(120.0_f32, f32::max) + 18.0;
    let h = lines.len() as f32 * line_h + 12.0;
    let x = (cursor[0] + 16.0).min(ctx.clip_x - w - 4.0).max(4.0);
    let y = (cursor[1] - h * 0.5).clamp(4.0, (ctx.clip_y - h - 4.0).max(4.0));
    paper_map::slip(ctx, [x, y, w, h], 1.0);
    for (i, l) in lines.iter().enumerate() {
        let col = if i == 0 { INK } else { paper_map::INK_SOFT };
        let ly = y + 6.0 + i as f32 * line_h + line_h * 0.5;
        paper_map::letter(ctx, x + 9.0, ly, l, TextStyle::UiSemiBold, scale, col, TextAlign::Left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn tame(id: u64, name: &str, flags: u8) -> MapTame {
        MapTame {
            id,
            species_path: Arc::from(""),
            species_name: Arc::from("Raptor"),
            level: 30,
            flags,
            world: [id as f32 * 1000.0, 0.0, 0.0],
            name: name.into(),
        }
    }

    #[test]
    fn overlapping_pins_merge_and_spread_pins_stay_apart() {
        let pts = vec![(0, [100.0, 100.0]), (1, [105.0, 103.0]), (2, [140.0, 100.0]), (3, [111.0, 100.0]), (4, [100.0, 113.0])];
        let c = cluster_points(&pts, 12.0);
        assert_eq!(c.len(), 3);
        assert_eq!(c[0], Cluster { center: [100.0, 100.0], members: vec![0, 1, 3] });
        assert_eq!(c[1].members, vec![2]);
        assert_eq!(c[2].members, vec![4], "13 px away is its own pin");
        assert!(cluster_points(&[], 12.0).is_empty());
        // Points far apart across many grid cells never merge.
        let spread: Vec<(usize, [f32; 2])> = (0..200).map(|i| (i, [i as f32 * 20.0, 0.0])).collect();
        assert_eq!(cluster_points(&spread, 12.0).len(), 200);
    }

    #[test]
    fn hover_card_names_one_tame_or_lists_a_cluster() {
        let tames: Vec<MapTame> = (0..11).map(|i| tame(i, &format!("T{i}"), 1 | FLAG_FOLLOWING)).collect();
        let one = hover_lines(&Cluster { center: [0.0; 2], members: vec![3] }, &tames);
        assert_eq!(one, vec!["T3 - Lvl 30 Raptor".to_string(), "Female · Following · Passive".to_string()]);
        let many = hover_lines(&Cluster { center: [0.0; 2], members: (0..11).collect() }, &tames);
        assert_eq!(many.first().map(String::as_str), Some("11 tames here"));
        assert_eq!(many.len(), 1 + CARD_MAX_LINES + 1);
        assert_eq!(many.last().map(String::as_str), Some("+3 more"));
    }

    #[test]
    fn draws_pins_and_reports_the_hovered_one() {
        let tames = vec![tame(1, "A", 0), tame(2, "B", 1), tame(3, "C", 0)];
        let mut list = DrawList::new(1920.0, 1080.0);
        let project = |w: [f32; 3]| (w[0] < 2500.0).then_some([w[0] / 10.0, 50.0]);
        let style = TamePinStyle { icon_px: 20.0, cluster_px: 14.0, hover: Some([201.0, 52.0]) };
        assert_eq!(draw_tame_pins(&mut list, &tames, project, |_| false, style), Some(([200.0, 50.0], vec![1])));
        assert!(!list.cmds.is_empty());
        let none = TamePinStyle { hover: Some([900.0, 900.0]), ..style };
        assert_eq!(draw_tame_pins(&mut DrawList::new(1920.0, 1080.0), &tames, project, |_| false, none), None);
    }
}
