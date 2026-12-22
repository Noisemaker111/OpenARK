//! What is written and drawn on the two pages: the four designs, the index, and their shared parts.

use super::creature::{self, Coat, Look, Mesh, View};
use super::paint::{self, CRIMSON, GOLD, GOLD_LIGHT, INK, INK_SOFT, LEAF_GREEN, P, mix, rnd, shade};
use super::quill::{self, Hand};
use super::shell::{self, Side};
use super::{BookArt, GREAT_WILD_POINTS, PageEmphasis, duration, saddle_parts, thousands};
use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextureRef};
use crate::spell_book::glyph_draw::draw_glyph_2d;
use crate::spell_book::{DinoGlyphSpec, GlyphDirection, SpellEntry};

/// One dino's page.
pub struct Ctx<'a> {
    pub e: &'a SpellEntry,
    pub spec: DinoGlyphSpec,
    pub art: BookArt,
    pub time_s: f32,
    /// Turntable angle of the creature.
    pub yaw: f32,
    pub cooldown_secs: u32,
}

impl<'a> Ctx<'a> {
    pub fn new(e: &'a SpellEntry, art: BookArt, time_s: f32, yaw: f32) -> Self {
        Self { e, spec: e.glyph_spec(), art, time_s, yaw, cooldown_secs: 0 }
    }
}

const TEAL_INK: Color = Color::hex(0x14646A, 1.0);

// ---------------------------------------------------------------------------
// Creature art
// ---------------------------------------------------------------------------

/// The stand-in model of this dino, if there is one.
pub fn mesh(c: &Ctx) -> Option<Mesh> {
    if c.art != BookArt::StandIn {
        return None;
    }
    let coat = Coat::from_regions(&c.e.color_regions);
    let breath = (c.time_s * 1.9).sin();
    let trim = c.e.saddle_label.as_deref().map(|s| if s.contains("Ascendant") { Color::hex(0x2E9C99, 1.0) } else if s.contains("Tek") { Color::hex(0x6CE5FF, 1.0) } else { GOLD });
    match c.spec.species_key.as_str() {
        "rex" => Some(creature::rex(coat, trim, breath)),
        "dodo" => Some(creature::dodo(coat, breath)),
        _ => None,
    }
}

/// Size the stand-in so a Rex and a Dodo both sit well on a page.
pub fn unit_for(c: &Ctx, rex_unit: f32) -> f32 {
    if c.spec.species_key == "dodo" { rex_unit * 1.95 } else { rex_unit }
}

/// The glyph's strokes, centred on the origin.
fn glyph(c: &Ctx, r: f32) -> DrawList {
    let mut g = DrawList::new(r * 3.0, r * 3.0);
    draw_glyph_2d(&mut g, &c.spec, GlyphDirection::RunicGrimoire, 0.0, 0.0, r, c.time_s, true);
    g
}

/// Lays flat glyph triangles onto the page at `at`, squashed like something seen on a floor.
pub fn lay(list: &mut DrawList, src: &DrawList, at: P, sy: f32) {
    for cmd in &src.cmds {
        if let DrawCmd::Triangle { tris, blend, .. } = cmd {
            paint::tris(list, *blend, tris.iter().map(|t| t.map(|v| ([at[0] + v.x, at[1] + v.y * sy], v.color))));
        }
    }
}

/// The carved, glowing summoning circle: burnt into the paper, its lines alight.
pub fn floor_glyph(list: &mut DrawList, c: &Ctx, at: P, r: f32, sy: f32) {
    let warm = c.spec.primary;
    paint::glow(list, at, r * 1.34, r * 1.34 * sy, warm.with_alpha(0.55), warm.with_alpha(0.0), BlendMode::Translucent);
    paint::glow(list, at, r * 1.12, r * 1.12 * sy, Color::hex(0x1E0C04, 0.95), Color::hex(0x3A1A08, 0.70), BlendMode::Translucent);
    lay(list, &glyph(c, r), at, sy);
}

/// Draws the portrait standing with its feet at `foot`; `unit` is pixels per metre for stand-ins.
pub fn portrait(list: &mut DrawList, c: &Ctx, foot: P, unit: f32, look: Look) -> bool {
    if let BookArt::Capture(tex @ TextureRef::InspectRenderTarget { .. }) = c.art {
        let side = unit * 11.0;
        list.draw_textured_rect(foot[0] - side * 0.5, foot[1] - side * 0.86, side, side, 0.5, 0.5, 0.5, 0.5, 0.0, Color::rgba(1.0, 1.0, 1.0, 1.0), tex);
        return true;
    }
    let Some(m) = mesh(c) else { return false };
    let pitch = if matches!(look, Look::Ink { .. }) { 3.0 } else { 10.0 };
    creature::draw(list, &m, View { foot, unit: unit_for(c, unit), yaw_deg: c.yaw, pitch_deg: pitch }, look);
    true
}

/// A survivor in silhouette, so the creature's size reads at a glance.
fn survivor(list: &mut DrawList, foot: P, h: f32, col: Color) {
    let at = |x: f32, y: f32| [foot[0] + x * h, foot[1] - y * h];
    paint::disc(list, at(0.0, 0.90), h * 0.085, col);
    paint::poly(list, &[at(-0.13, 0.79), at(0.13, 0.79), at(0.10, 0.45), at(-0.10, 0.45)], col);
    for s in [-1.0, 1.0] {
        paint::taper(list, &[at(s * 0.10, 0.77), at(s * 0.19, 0.58), at(s * 0.20, 0.42)], h * 0.075, h * 0.045, col);
        paint::taper(list, &[at(s * 0.06, 0.47), at(s * 0.09, 0.24), at(s * 0.10, 0.0)], h * 0.11, h * 0.06, col);
    }
}

/// The dino's six colour regions as dabs of paint.
pub fn colour_dabs(list: &mut DrawList, c: &Ctx, x: f32, y: f32, r: f32, gap: f32) {
    for (i, region) in c.e.color_regions.iter().enumerate() {
        let at = [x + i as f32 * gap, y];
        let blob: Vec<P> = (0..18)
            .map(|k| {
                let a = k as f32 / 18.0 * std::f32::consts::TAU;
                let rr = r * (0.86 + rnd(i as u64 + 71, k) * 0.3);
                [at[0] + a.cos() * rr, at[1] + a.sin() * rr]
            })
            .collect();
        match region {
            Some(col) => {
                paint::poly(list, &blob, *col);
                paint::closed(list, &blob, 1.4, shade(*col, 0.5));
                paint::disc(list, [at[0] - r * 0.3, at[1] - r * 0.35], r * 0.2, Color::rgba(1.0, 1.0, 1.0, 0.25));
            }
            None => {
                paint::closed(list, &blob, 1.2, INK_SOFT.with_alpha(0.55));
                paint::line(list, [at[0] - r * 0.4, at[1] + r * 0.4], [at[0] + r * 0.4, at[1] - r * 0.4], 1.2, INK_SOFT.with_alpha(0.45));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Shared writing
// ---------------------------------------------------------------------------

fn sex(e: &SpellEntry) -> &'static str {
    if e.is_female { "Female" } else { "Male" }
}

/// `Level 284 · 224 wild`.
fn level_line(e: &SpellEntry) -> String {
    format!("Level {}  ·  {} wild", e.level, e.base_level)
}

/// A gilt level medallion.
fn medallion(list: &mut DrawList, c: &Ctx, at: P, r: f32) {
    paint::disc(list, [at[0] + 3.0, at[1] + 4.0], r + 2.0, Color::rgba(0.2, 0.1, 0.0, 0.32));
    paint::glow(list, at, r + 2.0, r + 2.0, GOLD_LIGHT, shade(GOLD, 0.8), BlendMode::Translucent);
    paint::closed(list, &paint::arc(at, r - 6.0, r - 6.0, 0.0, std::f32::consts::TAU, 40), 1.6, INK.with_alpha(0.8));
    for i in 0..24 {
        let a = i as f32 / 24.0 * std::f32::consts::TAU;
        paint::disc(list, [at[0] + a.cos() * (r - 2.0), at[1] + a.sin() * (r - 2.0)], 1.5, INK.with_alpha(0.6));
    }
    paint::bold(list, at[0], at[1] - r * 0.54, "Level", r * 0.27, INK, TextAlign::Center);
    quill::write_fit(list, at[0], at[1] + r * 0.25, &c.e.level.to_string(), Hand::new(r * 0.52, INK).weight(1.15), r * 1.4, TextAlign::Center);
    paint::bold(list, at[0], at[1] + r * 0.55, &format!("{} wild", c.e.base_level), r * 0.26, INK, TextAlign::Center);
}

/// A vitals line: name, gauge, numbers, and what that means.
fn vital(list: &mut DrawList, x: f32, y: f32, w: f32, name: &str, cur: f32, max: f32, col: Color, verdict: &str) {
    paint::bold(list, x, y, name, 19.0, INK, TextAlign::Left);
    paint::ink(list, x + w, y, verdict, 17.0, if cur < max * 0.999 { CRIMSON } else { LEAF_GREEN }, TextAlign::Right);
    paint::ink(list, x + 90.0, y, &format!("{} of {}", thousands(cur), thousands(max)), 17.0, INK_SOFT, TextAlign::Left);
    shell::gauge(list, x, y + 15.0, w, cur / max.max(1.0), col);
}

/// Current health and food, only as far as they are known.
fn vitals(list: &mut DrawList, c: &Ctx, x: f32, y: f32, w: f32, gap: f32) {
    let e = c.e;
    let n = &e.page;
    let mut y = y;
    if n.health_known {
        let verdict = if e.health_cur >= e.health_max * 0.999 { "Unhurt" } else if e.health_cur < e.health_max * 0.35 { "Badly hurt" } else { "Hurt" };
        vital(list, x, y, w, "Health", e.health_cur, e.health_max, Color::hex(0xA8301E, 1.0), verdict);
        y += gap;
    }
    if n.food_max > 0.0 {
        let f = n.food_cur / n.food_max;
        let verdict = if f > 0.9 { "Well fed" } else if f > 0.5 { "A little hungry" } else { "Hungry" };
        vital(list, x, y, w, "Food", n.food_cur, n.food_max, Color::hex(0xB97A1E, 1.0), verdict);
    }
}

/// Imprint, breeding and growth, as one line of small emblems.
fn bond_line(e: &SpellEntry) -> String {
    let mating = if e.is_baby {
        format!("{:.0}% grown", e.baby_age * 100.0)
    } else if e.mating_ready_secs > 0 {
        format!("Can mate in {}", duration(e.mating_ready_secs))
    } else {
        "Ready to mate".into()
    };
    format!("Imprint {}%  ·  {mating}", e.imprint_pct)
}

fn heart(list: &mut DrawList, at: P, r: f32, col: Color) {
    let pts: Vec<P> = (0..28)
        .map(|i| {
            let t = i as f32 / 28.0 * std::f32::consts::TAU;
            let x = 16.0 * t.sin().powi(3);
            let y = 13.0 * t.cos() - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
            [at[0] + x * r / 16.0, at[1] - y * r / 16.0]
        })
        .collect();
    paint::poly(list, &pts, col);
    paint::closed(list, &pts, 1.2, INK.with_alpha(0.8));
}

fn saddle_block(list: &mut DrawList, c: &Ctx, x: f32, y: f32, w: f32) {
    let e = c.e;
    let (name, armor) = saddle_parts(e.saddle_label.as_deref());
    // A little saddle.
    let at = |dx: f32, dy: f32| [x + dx, y + dy];
    let seat = paint::smooth(&[at(2.0, 8.0), at(10.0, 2.0), at(22.0, 12.0), at(36.0, 9.0), at(42.0, 0.0), at(46.0, 16.0), at(36.0, 24.0), at(12.0, 24.0), at(2.0, 8.0)], 5);
    paint::poly(list, &seat, Color::hex(0x7A4C26, 1.0));
    paint::closed(list, &seat, 1.6, INK);
    paint::line(list, at(20.0, 23.0), at(20.0, 40.0), 3.0, INK);
    paint::closed(list, &paint::arc(at(20.0, 44.0), 6.0, 5.0, 0.0, std::f32::consts::TAU, 14), 2.0, INK);
    let title = if name.is_empty() { "No saddle".to_string() } else { name };
    let ascendant = title.starts_with("Ascendant");
    paint::bold(list, x + 60.0, y + 6.0, &title, 20.0, if ascendant { TEAL_INK } else { INK }, TextAlign::Left);
    if let Some(a) = armor {
        paint::bold(list, x + w, y + 6.0, &format!("{a} armor"), 20.0, INK, TextAlign::Right);
    }
    let items = format!("Carrying {} item{}{}", e.inventory_count, if e.inventory_count == 1 { "" } else { "s" }, if e.page.carrying.is_empty() { "" } else { ":" });
    paint::ink(list, x + 60.0, y + 32.0, &items, 17.0, INK_SOFT, TextAlign::Left);
    if !e.page.carrying.is_empty() {
        paint::ink(list, x + 60.0, y + 54.0, &e.page.carrying, 17.0, INK, TextAlign::Left);
    }
}

fn stored_line(e: &SpellEntry) -> Option<String> {
    (!e.page.stored_at.is_empty()).then(|| format!("Stored {} ago  ·  {}", duration(e.page.stored_ago_secs), e.page.stored_at))
}

fn cast(list: &mut DrawList, c: &Ctx, x: f32, y: f32, w: f32) {
    let ready = c.cooldown_secs == 0;
    let title = if ready { format!("Cast — summon {}", c.e.display_title()) } else { format!("Resting — {} seconds", c.cooldown_secs) };
    shell::cast_seal(list, x, y, w, &title, "Press Enter or A, then aim at the ground", ready);
}

/// The stat ledger: value, wild and trained points, a star by the great ones.
fn ledger(list: &mut DrawList, c: &Ctx, x: f32, y: f32, w: f32, row: f32, stats: &[usize]) {
    let e = c.e;
    let (cw, ct) = (x + w * 0.70, x + w * 0.92);
    paint::ink(list, x + w * 0.46, y, "Now", 16.0, CRIMSON, TextAlign::Right);
    paint::ink(list, cw, y, "Wild points", 16.0, CRIMSON, TextAlign::Center);
    paint::ink(list, ct, y, "Trained", 16.0, CRIMSON, TextAlign::Center);
    paint::line(list, [x, y + 13.0], [x + w, y + 13.0], 1.4, CRIMSON.with_alpha(0.6));
    for (i, &k) in stats.iter().enumerate() {
        let ry = y + 30.0 + i as f32 * row;
        let (name, value) = match k {
            0 => ("Health", thousands(e.health_max)),
            1 => ("Stamina", thousands(e.stamina_max)),
            2 => ("Oxygen", thousands(e.page.oxygen_max)),
            3 => ("Food", thousands(e.page.food_max)),
            4 => ("Weight", thousands(e.weight_max)),
            _ => ("Melee", format!("{:.0}%", e.melee_pct)),
        };
        let (wild, tamed) = e.stat_points[k];
        let great = wild >= GREAT_WILD_POINTS;
        if great {
            paint::poly(list, &paint::round_rect(x - 8.0, ry - row * 0.48, w + 16.0, row * 0.96, 7.0), GOLD_LIGHT.with_alpha(0.55));
            paint::gold_star(list, [x + 112.0, ry], 10.0);
        }
        paint::bold(list, x, ry, name, 19.0, INK, TextAlign::Left);
        let known = !matches!(k, 2 | 3) || (if k == 2 { e.page.oxygen_max } else { e.page.food_max }) > 0.0;
        paint::bold(list, x + w * 0.46, ry, if known { &value } else { "—" }, 19.0, INK, TextAlign::Right);
        if wild > 0 {
            paint::bold(list, cw, ry, &wild.to_string(), 19.0, if great { CRIMSON } else { INK }, TextAlign::Center);
            paint::ink(list, ct, ry, &if tamed > 0 { format!("+{tamed}") } else { "—".into() }, 19.0, INK_SOFT, TextAlign::Center);
        }
        paint::line(list, [x, ry + row * 0.5], [x + w, ry + row * 0.5], 1.0, INK_SOFT.with_alpha(0.22));
    }
}

fn pages(list: &mut DrawList) {
    for side in [Side::Left, Side::Right] {
        shell::page(list, side);
        shell::ruled_frame(list, side);
    }
}

// ---------------------------------------------------------------------------
// Design 1 — the living creature over its glyph
// ---------------------------------------------------------------------------

pub fn living(list: &mut DrawList, c: &Ctx) {
    pages(list);
    shell::gutter(list);
    living_left(list, c, 1.0);
    living_right(list, c);
}

/// `risen` fades the living creature up out of its printed ink after a page lands.
pub fn living_left(list: &mut DrawList, c: &Ctx, risen: f32) {
    let e = c.e;
    quill::write_fit(list, 122.0, 160.0, e.display_title(), Hand::new(46.0, INK).weight(1.1), 500.0, TextAlign::Left);
    paint::ink(list, 122.0, 192.0, &format!("{}  ·  {}", e.species_name, sex(e)), 22.0, INK_SOFT, TextAlign::Left);
    medallion(list, c, [694.0, 160.0], 54.0);
    paint::bold(list, 122.0, 230.0, "Its colours", 17.0, CRIMSON, TextAlign::Left);
    colour_dabs(list, c, 240.0, 230.0, 13.0, 36.0);

    let has_art = c.art != BookArt::Glyph && (mesh(c).is_some() || matches!(c.art, BookArt::Capture(_)));
    if !has_art {
        floor_glyph(list, c, [430.0, 540.0], 246.0, 1.0);
        return;
    }
    // Turntable ring around the circle, with the stick's arrowheads.
    let ring = [430.0, 668.0];
    floor_glyph(list, c, ring, 252.0, 0.40);
    for (a0, a1) in [(0.16, 1.22), (1.92, 2.98)] {
        let arc = paint::arc(ring, 320.0, 132.0, a0, a1, 40);
        paint::stroke(list, &arc, 3.0, CRIMSON.with_alpha(0.85));
        for (tip, from) in [(arc[0], arc[3]), (arc[arc.len() - 1], arc[arc.len() - 4])] {
            let (dx, dy) = (tip[0] - from[0], tip[1] - from[1]);
            let l = (dx * dx + dy * dy).sqrt().max(1e-3);
            let (ux, uy) = (dx / l, dy / l);
            paint::tri(list, [tip[0] + ux * 9.0, tip[1] + uy * 9.0], [tip[0] - ux * 6.0 - uy * 8.0, tip[1] - uy * 6.0 + ux * 8.0], [tip[0] - ux * 6.0 + uy * 8.0, tip[1] - uy * 6.0 - ux * 8.0], CRIMSON);
        }
    }
    // Cast shadow on the paper.
    for (rx, a) in [(214.0, 0.20), (160.0, 0.26), (104.0, 0.30)] {
        paint::glow(list, [452.0, 694.0], rx, rx * 0.20, Color::rgba(0.04, 0.01, 0.0, a), Color::rgba(0.04, 0.01, 0.0, 0.0), BlendMode::Translucent);
    }
    survivor(list, [136.0, 626.0], if c.spec.species_key == "dodo" { 168.0 } else { 90.0 }, INK.with_alpha(0.50));
    paint::ink(list, 136.0, 642.0, "you", 15.0, INK_SOFT, TextAlign::Center);
    let under = mix(c.spec.primary, GOLD_LIGHT, 0.35);
    if risen < 0.999 {
        portrait(list, c, [430.0, 692.0], 50.0, Look::Ink { paper: paint::PARCHMENT });
    }
    portrait(list, c, [430.0, 692.0], 50.0, Look::Living { under, alpha: risen });
    // Embers rising off the circle.
    for i in 0..34u64 {
        let phase = (rnd(81, i) + c.time_s * (0.10 + rnd(82, i) * 0.14)) % 1.0;
        let p = [190.0 + rnd(83, i) * 500.0, 730.0 - phase * 300.0];
        let a = (1.0 - phase) * 0.85 * risen;
        paint::glow(list, p, 6.0, 6.0, under.with_alpha(a * 0.55), under.with_alpha(0.0), BlendMode::Translucent);
        paint::disc(list, p, 1.3 + rnd(84, i) * 1.3, Color::hex(0xFFF0B8, a));
    }
    paint::poly(list, &paint::round_rect(264.0, 812.0, 340.0, 30.0, 14.0), Color::hex(0xF4E6C0, 0.92));
    paint::closed(list, &paint::round_rect(264.0, 812.0, 340.0, 30.0, 14.0), 1.2, INK_SOFT.with_alpha(0.7));
    paint::ink(list, 434.0, 827.0, "Drag, or right stick, to turn", 17.0, INK, TextAlign::Center);
}

pub fn living_right(list: &mut DrawList, c: &Ctx) {
    let e = c.e;
    let (x, w) = (854.0, 634.0);
    let role = if e.page.role.is_empty() { e.species_name.as_str() } else { e.page.role.as_str() };
    quill::write_fit(list, x, 130.0, role, Hand::new(22.0, CRIMSON).weight(1.1), 430.0, TextAlign::Left);
    if !e.page.group.is_empty() {
        let gw = paint::text_w(&e.page.group, 17.0) + 40.0;
        let gx = x + w - gw;
        paint::poly(list, &[[gx, 106.0], [x + w, 106.0], [x + w - 10.0, 121.0], [x + w, 136.0], [gx, 136.0], [gx + 10.0, 121.0]], Color::hex(0x8E1B12, 1.0));
        paint::lit(list, gx + gw * 0.5, 121.0, &e.page.group, 17.0, Color::hex(0xFFF2D2, 1.0), TextAlign::Center);
    }

    // What this dino is stored for, big.
    let facts = PageEmphasis::of(e).lead_facts(e);
    let cw = (w - 24.0) / 3.0;
    for (i, f) in facts.iter().enumerate() {
        let fx = x + i as f32 * (cw + 12.0);
        let plate = paint::round_rect(fx, 152.0, cw, 112.0, 12.0);
        paint::poly(list, &plate, if f.great { GOLD_LIGHT.with_alpha(0.65) } else { Color::hex(0xB99A64, 0.22) });
        paint::closed(list, &plate, if f.great { 2.6 } else { 1.3 }, if f.great { Color::hex(0x9A6E18, 1.0) } else { INK_SOFT.with_alpha(0.65) });
        paint::bold(list, fx + cw * 0.5, 170.0, f.label, 18.0, CRIMSON, TextAlign::Center);
        quill::write_fit(list, fx + cw * 0.5, 228.0, &f.value, Hand::new(34.0, INK).weight(1.1), cw - 22.0, TextAlign::Center);
        paint::ink(list, fx + cw * 0.5, 248.0, &f.note, 16.0, INK, TextAlign::Center);
        if f.great {
            paint::gold_star(list, [fx + cw - 6.0, 154.0], 15.0);
        }
    }

    vitals(list, c, x, 294.0, w, 48.0);
    shell::rule(list, x, x + w, 394.0);

    // The rest of the ledger, without repeating the lead stats.
    if e.stat_points.iter().any(|p| p.0 > 0) {
        let lead: Vec<&str> = facts.iter().map(|f| f.label).collect();
        let rows: Vec<usize> = [(0, "Health"), (5, "Melee"), (1, "Stamina"), (4, "Weight"), (3, "Food"), (2, "Oxygen")]
            .into_iter()
            .filter(|(_, n)| !lead.contains(n))
            .map(|(k, _)| k)
            .take(4)
            .collect();
        ledger(list, c, x, 416.0, w, 30.0, &rows);
    } else {
        paint::ink(list, x, 430.0, &format!("Health {}  ·  Melee {:.0}%", thousands(e.health_max), e.melee_pct), 20.0, INK, TextAlign::Left);
    }

    heart(list, [x + 11.0, 578.0], 11.0, Color::hex(0xB32A1C, 1.0));
    paint::bold(list, x + 32.0, 578.0, &bond_line(e), 19.0, INK, TextAlign::Left);
    shell::rule(list, x, x + w, 604.0);
    saddle_block(list, c, x, 626.0, w);
    if let Some(s) = stored_line(e) {
        paint::ink(list, x + w * 0.5, 716.0, &s, 17.0, INK_SOFT, TextAlign::Center);
    }
    cast(list, c, x, 742.0, w - 6.0);
}

// ---------------------------------------------------------------------------
// Design 2 — the naturalist's ink and watercolour plate
// ---------------------------------------------------------------------------

/// The glyph scorched through from the back of the leaf: a browned halo, charred lines and a
/// little ember light still in them.
fn burnt_glyph(list: &mut DrawList, c: &Ctx, at: P, r: f32) {
    paint::glow(list, at, r * 1.30, r * 1.30, Color::hex(0xD9771A, 0.24), Color::hex(0xD9771A, 0.0), BlendMode::Translucent);
    let g = glyph(c, r);
    let core = |list: &mut DrawList, d: f32, col: Color| {
        for cmd in &g.cmds {
            let DrawCmd::Triangle { tris, blend: BlendMode::Translucent, .. } = cmd else { continue };
            paint::tris(
                list,
                BlendMode::Translucent,
                tris.iter().filter(|t| t.iter().map(|v| v.color.r + v.color.g).sum::<f32>() > 1.2).map(|t| t.map(|v| ([at[0] + v.x + d, at[1] + v.y + d], col.with_alpha(col.a * v.color.a)))),
            );
        }
    };
    core(list, 3.0, Color::hex(0x5A2606, 0.22));
    core(list, 0.0, Color::hex(0xC2560C, 0.40));
    // Ember points where the paper still glows.
    for i in 0..26u64 {
        let a = rnd(101, i) * std::f32::consts::TAU;
        let rr = r * [0.96, 0.78, 0.62][(i % 3) as usize];
        let p = [at[0] + a.cos() * rr, at[1] + a.sin() * rr];
        paint::glow(list, p, 9.0, 9.0, Color::hex(0xFF8A1E, 0.55), Color::hex(0xFF8A1E, 0.0), BlendMode::Translucent);
        paint::disc(list, p, 1.6, Color::hex(0xFFD884, 0.95));
    }
}

/// A handwritten note with its leader line to a spot on the drawing.
fn callout(list: &mut DrawList, at: P, to: P, title: &str, note: &str, align: TextAlign, great: bool) {
    let title_w = quill::width(title, 16.0);
    let w = title_w.max(paint::text_w(note, 17.0));
    let side = if align == TextAlign::Right { -1.0 } else { 1.0 };
    // The line leaves from the far end of the words, never through them.
    let elbow = [at[0] + side * (w + 10.0), at[1] + 4.0];
    paint::stroke(list, &paint::smooth(&[elbow, [(elbow[0] + to[0]) * 0.5, elbow[1] + (to[1] - elbow[1]) * 0.25], to], 10), 1.5, INK.with_alpha(0.8));
    paint::disc(list, to, 3.6, CRIMSON);
    quill::write(list, at[0], at[1] - 3.0, title, Hand::new(16.0, INK).italic(), align);
    paint::ink(list, at[0], at[1] + 14.0, note, 17.0, if great { CRIMSON } else { INK_SOFT }, align);
    if great {
        paint::gold_star(list, [at[0] + side * (title_w + 16.0), at[1] - 12.0], 9.0);
    }
}

/// The plate: scorched glyph, ink creature, scale figure and ground.
fn plate(list: &mut DrawList, c: &Ctx) -> Option<(Mesh, View)> {
    burnt_glyph(list, c, [440.0, 470.0], 262.0);
    for i in 0..110u64 {
        let x = 130.0 + rnd(91, i) * 600.0;
        let y = 668.0 + rnd(92, i).powi(2) * 30.0;
        paint::taper(list, &[[x, y], [x + 8.0 + rnd(93, i) * 26.0, y - 1.0 - rnd(94, i) * 4.0]], 1.8, 0.4, INK.with_alpha(0.5));
    }
    let foot = [468.0, 668.0];
    survivor(list, [150.0, 668.0], 92.0, INK.with_alpha(0.78));
    let m = mesh(c)?;
    let view = View { foot, unit: unit_for(c, 44.0), yaw_deg: 12.0, pitch_deg: 3.0 };
    creature::draw(list, &m, view, Look::Ink { paper: Color::hex(0xE9D5A8, 1.0) });
    Some((m, view))
}

pub fn naturalist(list: &mut DrawList, c: &Ctx) {
    pages(list);
    shell::gutter(list);
    let e = c.e;
    paint::ink(list, 436.0, 116.0, "Field notes of a survivor  ·  Plate 37", 16.0, INK_SOFT, TextAlign::Center);
    quill::write_fit(list, 436.0, 170.0, &e.species_name, Hand::new(31.0, INK).italic().weight(1.05), 600.0, TextAlign::Center);
    shell::rule(list, 190.0, 682.0, 196.0);
    if let Some((m, view)) = plate(list, c) {
        if c.spec.species_key == "rex" {
            let pt = |p| view.point(&m, p);
            callout(list, [752.0, 250.0], pt([5.5, 5.1, 0.45]), "Jaws", &format!("Melee {} wild", e.stat_points[5].0), TextAlign::Right, e.stat_points[5].0 >= GREAT_WILD_POINTS);
            callout(list, [124.0, 268.0], pt([0.35, 5.0, 1.0]), "Saddle", "124 armor", TextAlign::Left, false);
            callout(list, [752.0, 710.0], pt([1.9, 3.2, 1.0]), "Great chest", &format!("Health {} wild", e.stat_points[0].0), TextAlign::Right, e.stat_points[0].0 >= GREAT_WILD_POINTS);
            callout(list, [124.0, 710.0], pt([-3.0, 3.3, 0.6]), "Barred tail", "charcoal on rust", TextAlign::Left, false);
        }
    } else {
        floor_glyph(list, c, [440.0, 470.0], 200.0, 1.0);
    }
    paint::bold(list, 436.0, 762.0, "Painted in its own colours", 17.0, CRIMSON, TextAlign::Center);
    colour_dabs(list, c, 311.0, 806.0, 19.0, 50.0);

    let (x, w) = (854.0, 634.0);
    quill::write_fit(list, x, 152.0, e.display_title(), Hand::new(48.0, INK).italic().weight(1.1), 430.0, TextAlign::Left);
    medallion(list, c, [x + w - 52.0, 148.0], 50.0);
    paint::ink(list, x, 188.0, &format!("{}  ·  {}", sex(e), e.page.role), 20.0, CRIMSON, TextAlign::Left);
    // Journal entry on ruled lines.
    let mut entry = Vec::new();
    if !e.page.stored_at.is_empty() {
        entry.push(format!("Stored {} ago at {}.", duration(e.page.stored_ago_secs), e.page.stored_at));
    }
    entry.push(format!("{}.", bond_line(e).replace("  ·  ", ". ")));
    if e.page.food_max > 0.0 && e.page.food_cur < e.page.food_max * 0.9 {
        entry.push("A little hungry: feed before a long fight.".to_string());
    }
    for (i, text) in entry.iter().enumerate() {
        let y = 228.0 + i as f32 * 31.0;
        paint::ink(list, x, y, text, 19.0, INK, TextAlign::Left);
        paint::line(list, [x, y + 15.0], [x + w, y + 15.0], 1.0, INK_SOFT.with_alpha(0.28));
    }
    ledger(list, c, x, 340.0, w, 29.0, &[0, 1, 2, 3, 4, 5]);
    vitals(list, c, x, 552.0, w, 46.0);
    saddle_block(list, c, x, 660.0, w);
    cast(list, c, x, 742.0, w - 6.0);
}

// ---------------------------------------------------------------------------
// Design 3 — the carved glyph that wakes
// ---------------------------------------------------------------------------

/// A stat drawn as a margin diagram: fifty ticks, one lit per wild point.
fn dial(list: &mut DrawList, at: P, name: &str, value: &str, (wild, tamed): (u16, u16), to: P) {
    use std::f32::consts::{FRAC_PI_2, TAU};
    let great = wild >= GREAT_WILD_POINTS;
    let dir = [to[0] - at[0], to[1] - at[1]];
    let l = (dir[0] * dir[0] + dir[1] * dir[1]).sqrt();
    let from = [at[0] + dir[0] / l * 82.0, at[1] + dir[1] / l * 82.0];
    paint::dashed(list, from, to, 7.0, 1.4, INK_SOFT.with_alpha(0.7));
    paint::disc(list, to, 4.0, CRIMSON);
    if great {
        paint::glow(list, at, 104.0, 104.0, GOLD.with_alpha(0.55), GOLD.with_alpha(0.0), BlendMode::Translucent);
    }
    for r in [76.0, 54.0] {
        paint::closed(list, &paint::arc(at, r, r, 0.0, TAU, 48), 1.3, INK_SOFT.with_alpha(0.8));
    }
    for i in 0..50 {
        let a = -FRAC_PI_2 + i as f32 / 50.0 * TAU;
        let on = i < wild.min(50);
        paint::line(list, [at[0] + a.cos() * 58.0, at[1] + a.sin() * 58.0], [at[0] + a.cos() * 72.0, at[1] + a.sin() * 72.0], if on { 3.4 } else { 1.0 }, if on { if great { CRIMSON } else { INK } } else { INK_SOFT.with_alpha(0.4) });
    }
    paint::bold(list, at[0], at[1] - 21.0, name, 18.0, CRIMSON, TextAlign::Center);
    quill::write_fit(list, at[0], at[1] + 17.0, value, Hand::new(21.0, INK).weight(1.1), 90.0, TextAlign::Center);
    let note = if tamed > 0 { format!("{wild} wild + {tamed} trained") } else { format!("{wild} wild points") };
    paint::bold(list, at[0], at[1] + 94.0, &note, 17.0, if great { CRIMSON } else { INK }, TextAlign::Center);
    if great {
        paint::gold_star(list, [at[0] + 58.0, at[1] - 56.0], 15.0);
    }
}

pub fn awaken(list: &mut DrawList, c: &Ctx) {
    for side in [Side::Left, Side::Right] {
        shell::page(list, side);
    }
    shell::ruled_frame(list, Side::Left);
    shell::ruled_frame(list, Side::Right);
    let e = c.e;
    let mid = [800.0, 512.0];
    let r = 268.0;

    // Construction lines of the carving.
    for (rr, a) in [(r * 1.34, 0.30), (r * 1.22, 0.45)] {
        paint::closed(list, &paint::arc(mid, rr, rr, 0.0, std::f32::consts::TAU, 96), 1.1, INK_SOFT.with_alpha(a));
    }
    for i in 0..24 {
        let a = i as f32 / 24.0 * std::f32::consts::TAU;
        paint::line(list, [mid[0] + a.cos() * r * 1.22, mid[1] + a.sin() * r * 1.22], [mid[0] + a.cos() * r * 1.34, mid[1] + a.sin() * r * 1.34], 1.1, INK_SOFT.with_alpha(0.45));
    }
    // The pressed-in seal: raised lip of paper lit from the top left, burnt floor.
    paint::glow(list, mid, r * 1.30, r * 1.30, Color::hex(0x3A1C08, 0.60), Color::hex(0x3A1C08, 0.0), BlendMode::Translucent);
    paint::glow(list, mid, r * 1.19, r * 1.19, Color::hex(0x8A6436, 1.0), Color::hex(0xC9A66E, 1.0), BlendMode::Translucent);
    for i in 0..64 {
        let a = i as f32 / 64.0 * std::f32::consts::TAU;
        let lit = ((a - 0.8).cos() + 1.0) * 0.5;
        let arc = paint::arc(mid, r * 1.15, r * 1.15, a, a + 0.11, 3);
        paint::stroke(list, &arc, 9.0, mix(Color::hex(0x5A3A18, 1.0), Color::hex(0xFFF3CE, 1.0), lit));
    }
    paint::glow(list, mid, r * 1.11, r * 1.11, Color::hex(0x120602, 1.0), Color::hex(0x2E1406, 1.0), BlendMode::Translucent);
    let g = glyph(c, r);
    lay(list, &g, mid, 1.0);
    shell::gutter(list);

    // The spirit of the dino rising out of its sign, the carving dimmed behind it.
    let foot = [812.0, 530.0];
    paint::glow(list, mid, r * 1.10, r * 1.10, Color::hex(0x0C0402, 0.50), Color::hex(0x0C0402, 0.34), BlendMode::Translucent);
    paint::glow(list, [800.0, 400.0], 320.0, 230.0, Color::hex(0x0C0402, 0.80), Color::hex(0x0C0402, 0.0), BlendMode::Translucent);
    for i in 0..9 {
        let x = 610.0 + i as f32 * 47.0;
        list.draw_beam(x, 620.0 - (i % 3) as f32 * 26.0, x + (rnd(95, i as u64) - 0.5) * 60.0, 180.0 + rnd(96, i as u64) * 120.0, 13.0, 2.0, Color::hex(0xFFB048, 1.0), 0.20, 0.13);
    }
    portrait(list, c, [foot[0], foot[1] + 5.0], 50.0, Look::Ghost { tint: Color::hex(0x5A1E04, 1.0), alpha: 0.9, floor_y: 660.0 });
    portrait(list, c, foot, 50.0, Look::Ghost { tint: Color::hex(0xFFC056, 1.0), alpha: 1.0, floor_y: 610.0 });
    for i in 0..90u64 {
        let phase = (rnd(97, i) + c.time_s * 0.2) % 1.0;
        let p = [800.0 + (rnd(98, i) - 0.5) * 560.0 * (1.0 - phase * 0.3), 700.0 - phase * 520.0];
        let a = (1.0 - phase) * 0.9;
        paint::glow(list, p, 7.0, 7.0, Color::hex(0xFFB048, a * 0.45), Color::hex(0xFFB048, 0.0), BlendMode::Additive);
        paint::disc(list, p, 1.0 + rnd(99, i) * 1.8, Color::hex(0xFFF2C0, a));
    }

    // Touch: ripples under the hand.
    let touch = [926.0, 670.0];
    for (i, rr) in [18.0, 34.0, 52.0].into_iter().enumerate() {
        paint::closed(list, &paint::arc(touch, rr, rr, 0.0, std::f32::consts::TAU, 40), 3.0 - i as f32 * 0.6, Color::hex(0xFFE9A8, 0.95 - i as f32 * 0.26));
    }
    hand(list, touch, 1.0);
    let ribbon = [[566.0, 800.0], [1034.0, 800.0], [1012.0, 822.0], [1034.0, 844.0], [566.0, 844.0], [588.0, 822.0]];
    paint::poly(list, &ribbon, Color::hex(0x8E1B12, 1.0));
    paint::closed(list, &[[584.0, 805.0], [1016.0, 805.0], [1002.0, 822.0], [1016.0, 839.0], [584.0, 839.0], [598.0, 822.0]], 1.0, GOLD_LIGHT.with_alpha(0.7));
    paint::lit(list, 800.0, 822.0, "Touch or hover the sign to awaken it", 21.0, Color::hex(0xFFF2D2, 1.0), TextAlign::Center);

    // Margins: name, dials, vitals, kit.
    quill::write_fit(list, 122.0, 150.0, e.display_title(), Hand::new(42.0, INK).weight(1.1), 330.0, TextAlign::Left);
    paint::ink(list, 122.0, 180.0, &format!("{}  ·  {}", e.species_name, sex(e)), 19.0, INK_SOFT, TextAlign::Left);
    quill::write_fit(list, 1478.0, 140.0, &format!("Level {}", e.level), Hand::new(30.0, INK).weight(1.1), 330.0, TextAlign::Right);
    paint::ink(list, 1478.0, 168.0, &format!("{} wild  ·  {}", e.base_level, e.page.role), 18.0, CRIMSON, TextAlign::Right);
    let on_ring = |a: f32| [mid[0] + a.cos() * r * 1.34, mid[1] + a.sin() * r * 1.34];
    dial(list, [240.0, 296.0], "Health", &thousands(e.health_max), e.stat_points[0], on_ring(3.62));
    dial(list, [1360.0, 296.0], "Melee", &format!("{:.0}%", e.melee_pct), e.stat_points[5], on_ring(-0.48));
    dial(list, [240.0, 524.0], "Stamina", &thousands(e.stamina_max), e.stat_points[1], on_ring(2.98));
    dial(list, [1360.0, 524.0], "Weight", &thousands(e.weight_max), e.stat_points[4], on_ring(0.16));
    vitals(list, c, 114.0, 660.0, 326.0, 52.0);
    paint::bold(list, 114.0, 790.0, &bond_line(e), 17.0, INK, TextAlign::Left);
    if let Some(s) = stored_line(e) {
        paint::ink(list, 114.0, 816.0, &s, 16.0, INK_SOFT, TextAlign::Left);
    }
    saddle_block(list, c, 1110.0, 660.0, 378.0);
    cast(list, c, 1112.0, 742.0, 376.0);
}

/// A pointing hand in ink and paper.
fn hand(list: &mut DrawList, tip: P, s: f32) {
    let at = |x: f32, y: f32| [tip[0] + x * s, tip[1] + y * s];
    let shape = paint::smooth(&[at(0.0, 0.0), at(9.0, 3.0), at(20.0, 30.0), at(42.0, 36.0), at(52.0, 50.0), at(50.0, 76.0), at(34.0, 92.0), at(14.0, 90.0), at(-2.0, 66.0), at(-6.0, 50.0), at(4.0, 50.0), at(12.0, 58.0), at(-4.0, 12.0), at(0.0, 0.0)], 5);
    let shadow: Vec<P> = shape.iter().map(|p| [p[0] + 5.0, p[1] + 6.0]).collect();
    paint::poly(list, &shadow, Color::rgba(0.0, 0.0, 0.0, 0.35));
    paint::poly(list, &shape, Color::hex(0xFBF0D2, 1.0));
    paint::closed(list, &shape, 2.4, INK);
    for x in [24.0, 36.0] {
        paint::line(list, at(x, 38.0), at(x - 2.0, 54.0), 1.6, INK);
    }
}

// ---------------------------------------------------------------------------
// Design 4 — pop-up folio: two dinos face to face, weighed in the middle
// ---------------------------------------------------------------------------

/// A paper cut-out standing on its fold, its creature printed on the card.
fn pop_up(list: &mut DrawList, c: &Ctx, cx: f32, yaw: f32) {
    let fold = [[cx - 250.0, 446.0], [cx + 250.0, 446.0], [cx + 214.0, 496.0], [cx - 214.0, 496.0]];
    let back = [[cx - 232.0, 196.0], [cx + 232.0, 196.0], [cx + 250.0, 446.0], [cx - 250.0, 446.0]];
    paint::poly_with(list, &back, |p| mix(Color::hex(0xC7A972, 0.55), Color::hex(0x8E6E40, 0.40), (p[1] - 196.0) / 250.0));
    paint::closed(list, &back, 1.3, INK_SOFT.with_alpha(0.6));
    paint::shadow(list, cx - 170.0, 432.0, 340.0, 22.0, 16.0, 0.55);
    paint::poly_with(list, &fold, |p| mix(Color::hex(0xF8ECC8, 1.0), Color::hex(0xB8975E, 1.0), (p[1] - 446.0) / 50.0));
    paint::closed(list, &fold, 1.4, INK_SOFT.with_alpha(0.8));
    paint::dashed(list, [cx - 244.0, 447.0], [cx + 244.0, 447.0], 9.0, 2.0, INK_SOFT);
    floor_glyph(list, c, [cx, 462.0], 128.0, 0.20);

    let foot = [cx + 8.0, 456.0];
    let mut cut = DrawList::new(1600.0, 1000.0);
    let ctx = Ctx { yaw, spec: c.spec.clone(), ..*c };
    if !portrait(&mut cut, &ctx, foot, 31.0, Look::Living { under: c.spec.primary, alpha: 1.0 }) {
        floor_glyph(list, c, [cx, 320.0], 110.0, 1.0);
        return;
    }
    // The card around the print, its own shadow on the backdrop.
    for i in 0..10 {
        let a = i as f32 / 10.0 * std::f32::consts::TAU;
        let d = [a.cos() * 8.0, a.sin() * 8.0];
        paint::stamp(list, &cut, [d[0] + 11.0, d[1] + 6.0], BlendMode::Translucent, |col| Color::rgba(0.15, 0.08, 0.0, col.a * 0.05));
    }
    for i in 0..12 {
        let a = i as f32 / 12.0 * std::f32::consts::TAU;
        paint::stamp(list, &cut, [a.cos() * 7.0, a.sin() * 7.0], BlendMode::Translucent, |col| Color::hex(0xFFF8E4, if col.a > 0.4 { 1.0 } else { 0.0 }));
    }
    paint::place(list, &cut, 1.0, [0.0, 0.0]);
    // Paper tabs holding it to the page.
    for dx in [-120.0, 126.0] {
        paint::poly(list, &[[cx + dx - 18.0, 452.0], [cx + dx + 18.0, 452.0], [cx + dx + 12.0, 470.0], [cx + dx - 12.0, 470.0]], Color::hex(0xE9D7AA, 1.0));
        paint::closed(list, &[[cx + dx - 18.0, 452.0], [cx + dx + 18.0, 452.0], [cx + dx + 12.0, 470.0], [cx + dx - 12.0, 470.0]], 1.0, INK_SOFT);
    }
}

fn folio_page(list: &mut DrawList, c: &Ctx, x: f32, yaw: f32) {
    let e = c.e;
    let cx = x + 270.0;
    pop_up(list, c, cx, yaw);
    quill::write_fit(list, cx, 140.0, e.display_title(), Hand::new(38.0, INK).weight(1.1), 440.0, TextAlign::Center);
    paint::ink(list, cx, 170.0, &format!("{}  ·  {}  ·  {}", e.species_name, sex(e), level_line(e)), 18.0, INK_SOFT, TextAlign::Center);
    colour_dabs(list, c, cx - 80.0, 516.0, 11.0, 32.0);
    vitals(list, c, x, 552.0, 512.0, 48.0);
    paint::bold(list, x, 658.0, &bond_line(e), 18.0, INK, TextAlign::Left);
    saddle_block(list, c, x, 684.0, 512.0);
    if let Some(s) = stored_line(e) {
        paint::ink(list, x, 768.0, &s, 16.0, INK_SOFT, TextAlign::Left);
    }
    shell::cast_seal(list, x + 34.0, 784.0, 390.0, &format!("Cast {}", e.display_title()), &e.hotbar_slot.map_or_else(|| "Choose it, then aim".to_string(), |n| format!("Or press {n}")), true);
}

pub fn compare(list: &mut DrawList, c: &Ctx, other: &SpellEntry) {
    pages(list);
    shell::gutter(list);
    let o = Ctx::new(other, c.art, c.time_s, c.yaw);
    folio_page(list, c, 108.0, 16.0);
    folio_page(list, &o, 980.0, 164.0);

    // The reckoning: a vellum strip laid over the gutter.
    let (x, y, w, h) = (640.0, 196.0, 320.0, 650.0);
    paint::shadow(list, x + 4.0, y + 10.0, w, h, 18.0, 0.55);
    let strip = [[x, y], [x + w, y], [x + w, y + h - 26.0], [x + w * 0.5, y + h], [x, y + h - 26.0]];
    paint::poly_with(list, &strip, |p| mix(Color::hex(0xFCF2D6, 1.0), Color::hex(0xE2CB97, 1.0), ((p[0] - x) / w - 0.5).abs() * 1.6));
    paint::closed(list, &strip, 1.6, INK_SOFT);
    paint::closed(list, &[[x + 8.0, y + 8.0], [x + w - 8.0, y + 8.0], [x + w - 8.0, y + h - 32.0], [x + w * 0.5, y + h - 10.0], [x + 8.0, y + h - 32.0]], 1.0, CRIMSON.with_alpha(0.55));
    let mid = x + w * 0.5;
    quill::write(list, mid, y + 46.0, "Side by Side", Hand::new(23.0, CRIMSON).weight(1.1), TextAlign::Center);
    paint::ink(list, mid, y + 72.0, "wild points under each number", 15.0, INK_SOFT, TextAlign::Center);
    let (a, b) = (c.e, other);
    let rows: [(&str, f32, f32, usize, bool); 5] = [
        ("Health", a.health_max, b.health_max, 0, false),
        ("Stamina", a.stamina_max, b.stamina_max, 1, false),
        ("Weight", a.weight_max, b.weight_max, 4, false),
        ("Melee", a.melee_pct, b.melee_pct, 5, true),
        ("Food", a.page.food_max, b.page.food_max, 3, false),
    ];
    for (i, (name, va, vb, k, pct)) in rows.into_iter().enumerate() {
        let ry = y + 112.0 + i as f32 * 62.0;
        paint::line(list, [x + 20.0, ry - 22.0], [x + w - 20.0, ry - 22.0], 1.0, INK_SOFT.with_alpha(0.35));
        paint::bold(list, mid, ry + 6.0, name, 18.0, CRIMSON, TextAlign::Center);
        let fmt = |v: f32| if pct { format!("{v:.0}%") } else { thousands(v) };
        for (val, wild, won, vx) in [(va, a.stat_points[k].0, va > vb, x + 64.0), (vb, b.stat_points[k].0, vb > va, x + w - 64.0)] {
            if won {
                paint::poly(list, &paint::round_rect(vx - 48.0, ry - 14.0, 96.0, 46.0, 10.0), GOLD_LIGHT.with_alpha(0.75));
                paint::gold_star(list, [vx + if vx < mid { -44.0 } else { 44.0 }, ry - 13.0], 9.0);
            }
            paint::bold(list, vx, ry, &fmt(val), 20.0, INK, TextAlign::Center);
            paint::ink(list, vx, ry + 21.0, &format!("{wild} wild"), 15.0, INK_SOFT, TextAlign::Center);
        }
    }
    // Breeding forecast: a male and a female can pass on the better of each.
    if a.is_female != b.is_female && a.species_name.split(' ').next_back() == b.species_name.split(' ').next_back() {
        let by = y + 430.0;
        heart(list, [mid, by], 15.0, Color::hex(0xB32A1C, 1.0));
        quill::write(list, mid, by + 46.0, "Bred Together", Hand::new(19.0, INK).weight(1.05), TextAlign::Center);
        paint::ink(list, mid, by + 70.0, "best wild points of both", 15.0, INK_SOFT, TextAlign::Center);
        let best = |k: usize| a.stat_points[k].0.max(b.stat_points[k].0);
        for (i, (name, k)) in [("Health", 0), ("Stamina", 1), ("Weight", 4), ("Melee", 5)].into_iter().enumerate() {
            let p = [x + 40.0 + (i % 2) as f32 * 146.0, by + 100.0 + (i / 2) as f32 * 30.0];
            paint::bold(list, p[0], p[1], name, 18.0, INK, TextAlign::Left);
            paint::bold(list, p[0] + 94.0, p[1], &best(k).to_string(), 20.0, CRIMSON, TextAlign::Right);
        }
    }
    paint::bold(list, mid, y + h - 44.0, "C or X: pick another to compare", 15.0, CRIMSON, TextAlign::Center);
}

// ---------------------------------------------------------------------------
// Search index and the empty book
// ---------------------------------------------------------------------------

/// The index that lies over the left page while you type.
pub fn index_overlay(list: &mut DrawList, entries: &[SpellEntry], filtered: &[usize], selected: usize, search: &str) {
    let (x, y, w, h) = (112.0, 96.0, 648.0, 752.0);
    paint::shadow(list, x + 6.0, y + 10.0, w, h, 20.0, 0.5);
    let sheet = paint::round_rect(x, y, w, h, 6.0);
    paint::poly_with(list, &sheet, |p| mix(Color::hex(0xFBF1D3, 1.0), Color::hex(0xE4CD9A, 1.0), (p[1] - y) / h));
    paint::closed(list, &sheet, 1.6, INK_SOFT);
    quill::write(list, x + 34.0, y + 58.0, "Index", Hand::new(30.0, CRIMSON).weight(1.1), TextAlign::Left);
    paint::ink(list, x + w - 34.0, y + 46.0, &format!("“{search}” — {} found", filtered.len()), 20.0, INK_SOFT, TextAlign::Right);
    shell::rule(list, x + 34.0, x + w - 34.0, y + 80.0);
    const ROWS: usize = 13;
    let first = selected.saturating_sub(ROWS - 1);
    for (row, (i, &idx)) in filtered.iter().enumerate().skip(first).take(ROWS).enumerate() {
        let Some(e) = entries.get(idx) else { continue };
        let ry = y + 112.0 + row as f32 * 48.0;
        if i == selected {
            paint::poly(list, &paint::round_rect(x + 22.0, ry - 22.0, w - 44.0, 44.0, 8.0), GOLD_LIGHT.with_alpha(0.7));
            paint::closed(list, &paint::round_rect(x + 22.0, ry - 22.0, w - 44.0, 44.0, 8.0), 1.6, CRIMSON);
        }
        let spec = e.glyph_spec();
        paint::disc(list, [x + 52.0, ry], 18.0, Color::hex(0x241006, 1.0));
        draw_glyph_2d(list, &spec, GlyphDirection::RunicGrimoire, x + 52.0, ry, 15.0, 0.0, false);
        paint::bold(list, x + 82.0, ry, e.display_title(), 21.0, INK, TextAlign::Left);
        paint::ink(list, x + 270.0, ry, &format!("{}  ·  level {}", e.species_name, e.level), 18.0, INK_SOFT, TextAlign::Left);
        paint::dashed(list, [x + 516.0, ry + 8.0], [x + w - 76.0, ry + 8.0], 2.0, 2.0, INK_SOFT.with_alpha(0.6));
        paint::bold(list, x + w - 34.0, ry, &(i * 2 + 1).to_string(), 19.0, CRIMSON, TextAlign::Right);
    }
    if filtered.is_empty() {
        paint::ink(list, x + w * 0.5, y + 180.0, "Nothing in the book answers to that.", 21.0, INK_SOFT, TextAlign::Center);
    }
    paint::ink(list, x + w * 0.5, y + h - 26.0, "Up and down to choose  ·  Enter to cast", 16.0, INK_SOFT, TextAlign::Center);
}

/// Blank pages: nothing stored, or nothing matches.
pub fn empty(list: &mut DrawList, search: &str) {
    pages(list);
    shell::gutter(list);
    let (title, note) = if search.is_empty() { ("No Dinos Bound Yet", "Aim the book at a tame to store it here.") } else { ("No Match", "Backspace to clear the search.") };
    quill::write(list, 436.0, 430.0, title, Hand::new(30.0, INK_SOFT), TextAlign::Center);
    paint::ink(list, 436.0, 470.0, note, 20.0, INK_SOFT, TextAlign::Center);
}
