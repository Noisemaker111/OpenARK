//! Spell Book UI rendering across 3 genuinely distinct visual & structural directions:
//! - Direction A (`RunicGrimoire`): Leather-bound two-page vellum grimoire with stitched spine,
//!   chapter tabs, illuminated spell rows, and wax-seal CAST SPELL button.
//! - Direction B (`AstralStarMap`): Midnight celestial star-atlas with 2-column constellation card
//!   gallery and circular gilded astrolabe detail dial.
//! - Direction C (`PrimalTekRelic`): ARK-native cyan-teal glass Obelisk Command Slate with vertical
//!   left category rail, compact telemetry table, and holographic specimen chamber.

use super::glyph_draw::{draw_glyph_2d, draw_glyph_ground_preview};
use super::page_designs::{self, BookArt};
use super::{BookModel, BookTab, CastAnimation, CastSurface, GlyphDirection, SpellEntry, showcase_five_entries};
use crate::color::{Color, palette};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::tex::ArkUiTex;
use crate::widgets::{ArkBtnState, draw_ark_button, draw_ark_divider, draw_ark_panel};

/// Layout geometry for the open Spell Book centered on the viewport.
pub struct BookRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl BookRect {
    /// The largest 16:10 book that leaves a rim of world around it.
    pub fn centered(clip_x: f32, clip_y: f32) -> Self {
        let w = (clip_x * 0.95).min(clip_y * 0.97 * 1.6);
        let h = w / 1.6;
        Self { x: (clip_x - w) * 0.5, y: (clip_y - h) * 0.5, w, h }
    }
}

struct BookTheme {
    cover: Color,
    cover_rim: Color,
    page_bg: Color,
    page_alt: Color,
    spine: Color,
    ink_title: Color,
    ink_body: Color,
    ink_muted: Color,
    accent: Color,
    row_bg: Color,
    row_sel_bg: Color,
    row_sel_rim: Color,
    cast_btn_bg: Color,
    cast_btn_rim: Color,
    cast_btn_text: Color,
    is_ark_glass: bool,
}

fn theme_for(dir: GlyphDirection) -> BookTheme {
    match dir {
        GlyphDirection::RunicGrimoire => BookTheme {
            cover: Color::hex(0x2D1B12, 0.98),
            cover_rim: Color::hex(0xC99A49, 0.95),
            page_bg: Color::hex(0x1D1611, 0.96),
            page_alt: Color::hex(0x261D15, 0.96),
            spine: Color::hex(0x110B08, 0.98),
            ink_title: Color::hex(0xF6DFB0, 1.0),
            ink_body: Color::hex(0xDFCBB0, 0.95),
            ink_muted: Color::hex(0x9E876C, 0.90),
            accent: Color::hex(0xE6A23C, 1.0),
            row_bg: Color::hex(0x2A2018, 0.92),
            row_sel_bg: Color::hex(0x3F2C1B, 0.98),
            row_sel_rim: Color::hex(0xF2B84B, 1.0),
            cast_btn_bg: Color::hex(0x8C2318, 0.98),
            cast_btn_rim: Color::hex(0xF5C26B, 1.0),
            cast_btn_text: Color::hex(0xFFF3D6, 1.0),
            is_ark_glass: false,
        },
        GlyphDirection::AstralStarMap => BookTheme {
            cover: Color::hex(0x0A1024, 0.98),
            cover_rim: Color::hex(0xD8B464, 0.92),
            page_bg: Color::hex(0x0E1630, 0.96),
            page_alt: Color::hex(0x131E3E, 0.96),
            spine: Color::hex(0x060A18, 0.98),
            ink_title: Color::hex(0xF4E7C3, 1.0),
            ink_body: Color::hex(0xC5D4F0, 0.95),
            ink_muted: Color::hex(0x788DB8, 0.90),
            accent: Color::hex(0x70D6FF, 1.0),
            row_bg: Color::hex(0x162244, 0.90),
            row_sel_bg: Color::hex(0x203464, 0.98),
            row_sel_rim: Color::hex(0x70D6FF, 1.0),
            cast_btn_bg: Color::hex(0x1C3B6E, 0.98),
            cast_btn_rim: Color::hex(0xE8C87A, 1.0),
            cast_btn_text: Color::hex(0xF6F0DC, 1.0),
            is_ark_glass: false,
        },
        GlyphDirection::PrimalTekRelic => BookTheme {
            cover: Color::hex(0x051822, 0.95),
            cover_rim: Color::hex(0x36D7FF, 0.95),
            page_bg: Color::hex(0x072330, 0.92),
            page_alt: Color::hex(0x0A2D3D, 0.92),
            spine: Color::hex(0x04141C, 0.98),
            ink_title: palette::ARK_HEADER_TEXT,
            ink_body: palette::ARK_UI_TEXT,
            ink_muted: palette::ARK_MUTED_TEXT,
            accent: Color::hex(0x36D7FF, 1.0),
            row_bg: Color::hex(0x0B3345, 0.88),
            row_sel_bg: Color::hex(0x114B63, 0.96),
            row_sel_rim: Color::hex(0x6CE5FF, 1.0),
            cast_btn_bg: Color::hex(0x0F5570, 0.96),
            cast_btn_rim: Color::hex(0x6CE5FF, 1.0),
            cast_btn_text: Color::hex(0xE8FAFF, 1.0),
            is_ark_glass: true,
        },
    }
}

/// Draws the open Spell Book inside `rect`, using a layout native to each direction!
pub fn draw_book(list: &mut DrawList, m: &BookModel, rect: BookRect) {
    let BookRect { x, y, w, h } = rect;
    if page_designs::is_real_book(m.direction) {
        // The game fills `BookArt::Capture` in once it renders the stored creature's portrait.
        page_designs::draw_open_book(list, m, BookArt::Glyph, x, y, w, h);
        return;
    }
    let t = theme_for(m.direction);
    let pad = 16.0;

    // Outer binding / celestial folio / ARK glass command slate
    if t.is_ark_glass {
        draw_ark_panel(list, x, y, w, h, 0.96, true);
    } else {
        list.fill_rect(x + 8.0, y + 10.0, w, h, Color::rgba(0.0, 0.0, 0.0, 0.55));
        list.fill_rect(x, y, w, h, t.cover);
        list.stroke_rect(x, y, w, h, 2.5, t.cover_rim);
        let csz = 16.0;
        for (cx, cy) in [(x + 4.0, y + 4.0), (x + w - csz - 4.0, y + 4.0), (x + 4.0, y + h - csz - 4.0), (x + w - csz - 4.0, y + h - csz - 4.0)] {
            list.fill_rect(cx, cy, csz, csz, t.cover_rim.with_alpha(0.24));
            list.stroke_rect(cx, cy, csz, csz, 1.5, t.cover_rim);
        }
    }

    let inner_x = x + pad;
    let inner_y = y + 48.0;
    let inner_w = w - pad * 2.0;
    let inner_h = h - 64.0;

    // Header bar
    let title = format!("{}  —  {}", m.book_name.to_uppercase(), m.direction.short_label().to_uppercase());
    let title_x = inner_x + if t.is_ark_glass { 4.0 } else { 14.0 };
    list.draw_styled_text(title_x, y + 25.0, &title, TextStyle::HeaderGoBold, FontKind::Normal, 0.96, t.ink_title, TextAlign::Left, true);
    let cap_label = format!("{} / {} STORED", m.total_stored, m.max_capacity);
    let cap_x = x + w - pad - if t.is_ark_glass { 4.0 } else { 14.0 };
    list.draw_styled_text(cap_x, y + 25.0, &cap_label, TextStyle::StatValue, FontKind::Small, 0.86, t.accent, TextAlign::Right, true);

    let filtered = m.filtered_indices();
    let sel_entry = filtered
        .get(m.selected.min(filtered.len().saturating_sub(1)))
        .and_then(|&idx| m.entries.get(idx))
        .or_else(|| m.entries.first());

    if m.direction == GlyphDirection::PrimalTekRelic {
        // Direction C unique layout: vertical left category rail + compact telemetry table + holo specimen chamber!
        let rail_w = 78.0;
        let gap = 10.0;
        let mid_x = inner_x + rail_w + gap;
        let mid_w = (inner_w - rail_w - gap * 2.0) * 0.48;
        let right_x = mid_x + mid_w + gap;
        let right_w = inner_w - rail_w - gap * 2.0 - mid_w;

        // Vertical category rail
        let btn_h = 44.0;
        for (i, tab) in BookTab::ALL.iter().enumerate() {
            let ty = inner_y + i as f32 * (btn_h + 6.0);
            let active = *tab == m.tab;
            list.fill_rect(inner_x, ty, rail_w, btn_h, if active { t.row_sel_bg } else { t.row_bg });
            list.stroke_rect(inner_x, ty, rail_w, btn_h, if active { 2.0 } else { 1.0 }, if active { t.row_sel_rim } else { t.cover_rim.with_alpha(0.35) });
            list.draw_styled_text(inner_x + rail_w * 0.5, ty + btn_h * 0.5, tab.label(), TextStyle::UiSemiBold, FontKind::Small, 0.74, if active { t.ink_title } else { t.ink_muted }, TextAlign::Center, true);
        }

        // Middle compact specimen list
        list.fill_rect(mid_x, inner_y, mid_w, inner_h, t.page_bg);
        list.stroke_rect(mid_x, inner_y, mid_w, inner_h, 1.2, t.cover_rim.with_alpha(0.45));
        draw_search_bar(list, &m.search, &t, mid_x + 10.0, inner_y + 10.0, mid_w - 20.0, 28.0);
        draw_spell_rows(list, m, &filtered, &t, mid_x + 10.0, inner_y + 46.0, mid_w - 20.0, inner_h - 56.0);

        // Right holographic chamber
        list.fill_rect(right_x, inner_y, right_w, inner_h, t.page_alt);
        list.stroke_rect(right_x, inner_y, right_w, inner_h, 1.4, t.cover_rim.with_alpha(0.65));
        if let Some(entry) = sel_entry {
            draw_detail_page(list, m, entry, &t, right_x, inner_y, right_w, inner_h);
        }
        return;
    }

    // Directions A (Leather Grimoire) and B (Celestial Star-Atlas): two-page spread with center spine
    let spine_w = 18.0;
    let left_w = (inner_w - spine_w) * if m.direction == GlyphDirection::AstralStarMap { 0.52 } else { 0.46 };
    let right_x = inner_x + left_w + spine_w;
    let right_w = inner_w - left_w - spine_w;

    // Top chapter tabs
    let tab_h = 26.0;
    let tab_gap = 4.0;
    let tab_w = (left_w - tab_gap * (BookTab::ALL.len() as f32 - 1.0)) / BookTab::ALL.len() as f32;
    for (i, tab) in BookTab::ALL.iter().enumerate() {
        let tx = inner_x + i as f32 * (tab_w + tab_gap);
        let active = *tab == m.tab;
        list.fill_rect(tx, inner_y, tab_w, tab_h, if active { t.row_sel_bg } else { t.row_bg });
        list.stroke_rect(tx, inner_y, tab_w, tab_h, if active { 1.8 } else { 1.0 }, if active { t.row_sel_rim } else { t.cover_rim.with_alpha(0.35) });
        list.draw_styled_text(tx + tab_w * 0.5, inner_y + tab_h * 0.5, tab.label(), TextStyle::UiSemiBold, FontKind::Small, 0.72, if active { t.ink_title } else { t.ink_muted }, TextAlign::Center, true);
    }

    let page_y = inner_y + tab_h + 6.0;
    let page_h = inner_h - tab_h - 6.0;
    list.fill_rect(inner_x, page_y, left_w, page_h, t.page_bg);
    list.stroke_rect(inner_x, page_y, left_w, page_h, 1.2, t.cover_rim.with_alpha(0.45));

    // Spine groove + leather stitching
    list.fill_rect(inner_x + left_w, inner_y, spine_w, inner_h, t.spine);
    for k in 0..6 {
        let sy = inner_y + 28.0 + k as f32 * ((inner_h - 56.0) / 5.0);
        list.fill_rect(inner_x + left_w + 3.0, sy, spine_w - 6.0, 4.0, t.cover_rim.with_alpha(0.45));
    }

    list.fill_rect(right_x, inner_y, right_w, inner_h, t.page_alt);
    list.stroke_rect(right_x, inner_y, right_w, inner_h, 1.2, t.cover_rim.with_alpha(0.50));

    let sb_x = inner_x + 10.0;
    let sb_y = page_y + 10.0;
    let sb_w = left_w - 20.0;
    draw_search_bar(list, &m.search, &t, sb_x, sb_y, sb_w, 28.0);

    let list_y = sb_y + 38.0;
    let list_h = page_h - 54.0;
    if m.direction == GlyphDirection::AstralStarMap {
        draw_astral_card_grid(list, m, &filtered, &t, sb_x, list_y, sb_w, list_h);
    } else {
        draw_spell_rows(list, m, &filtered, &t, sb_x, list_y, sb_w, list_h);
    }

    if let Some(entry) = sel_entry {
        draw_detail_page(list, m, entry, &t, right_x, inner_y, right_w, inner_h);
    }
}

fn draw_search_bar(list: &mut DrawList, search: &str, t: &BookTheme, x: f32, y: f32, w: f32, h: f32) {
    list.fill_rect(x, y, w, h, Color::rgba(0.0, 0.0, 0.0, 0.34));
    list.stroke_rect(x, y, w, h, 1.0, t.cover_rim.with_alpha(0.55));
    let txt = if search.is_empty() { "Search name, species, level, female, !baby..." } else { search };
    list.draw_styled_text(x + 10.0, y + h * 0.5, txt, TextStyle::HudShadowed, FontKind::Small, 0.76, if search.is_empty() { t.ink_muted } else { t.ink_title }, TextAlign::Left, true);
}

#[allow(clippy::too_many_arguments)]
fn draw_spell_rows(list: &mut DrawList, m: &BookModel, filtered: &[usize], t: &BookTheme, x: f32, y: f32, w: f32, h: f32) {
    let row_h = 52.0;
    let gap = 5.0;
    let visible = ((h + gap) / (row_h + gap)).floor().max(1.0) as usize;
    for (slot, &idx) in filtered.iter().skip(m.scroll_offset).take(visible).enumerate() {
        let entry = &m.entries[idx];
        let spec = entry.glyph_spec();
        let ry = y + slot as f32 * (row_h + gap);
        let is_sel = slot + m.scroll_offset == m.selected;
        list.fill_rect(x, ry, w, row_h, if is_sel { t.row_sel_bg } else { t.row_bg });
        list.stroke_rect(x, ry, w, row_h, if is_sel { 1.8 } else { 1.0 }, if is_sel { t.row_sel_rim } else { spec.primary.with_alpha(0.32) });

        draw_glyph_2d(list, &spec, m.direction, x + 26.0, ry + row_h * 0.5, 19.0, m.anim_time_s, false);

        let sex = if entry.is_female { "F" } else { "M" };
        let sex_col = if entry.is_female { Color::hex(0xFF8FC7, 1.0) } else { Color::hex(0x70C8FF, 1.0) };
        list.draw_styled_text(x + 54.0, ry + 16.0, entry.display_title(), TextStyle::UiSemiBold, FontKind::Small, 0.86, t.ink_title, TextAlign::Left, true);
        let sub = format!("{}  Level {}{}", entry.species_name, entry.level, if entry.is_baby { "  [BABY]" } else { "" });
        list.draw_styled_text(x + 54.0, ry + 35.0, &sub, TextStyle::HudShadowed, FontKind::Small, 0.72, t.ink_muted, TextAlign::Left, true);

        list.draw_styled_text(x + w - 12.0, ry + 16.0, sex, TextStyle::HeaderGoBold, FontKind::Small, 0.82, sex_col, TextAlign::Right, true);
        if let Some(hk) = entry.hotbar_slot {
            list.draw_styled_text(x + w - 12.0, ry + 35.0, &format!("[{hk}]"), TextStyle::StatValue, FontKind::Small, 0.72, t.accent, TextAlign::Right, true);
        } else if entry.imprint_pct > 0 {
            list.draw_styled_text(x + w - 12.0, ry + 35.0, &format!("{}% imprint", entry.imprint_pct), TextStyle::StatValue, FontKind::Small, 0.68, Color::hex(0x88E89A, 0.95), TextAlign::Right, true);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_astral_card_grid(list: &mut DrawList, m: &BookModel, filtered: &[usize], t: &BookTheme, x: f32, y: f32, w: f32, h: f32) {
    let cols = 2usize;
    let gap = 8.0;
    let cw = (w - gap) / cols as f32;
    let ch = 92.0;
    let rows = ((h + gap) / (ch + gap)).floor().max(1.0) as usize;
    for (slot, &idx) in filtered.iter().skip(m.scroll_offset).take(rows * cols).enumerate() {
        let entry = &m.entries[idx];
        let spec = entry.glyph_spec();
        let cx = x + (slot % cols) as f32 * (cw + gap);
        let cy = y + (slot / cols) as f32 * (ch + gap);
        let is_sel = slot + m.scroll_offset == m.selected;
        list.fill_rect(cx, cy, cw, ch, if is_sel { t.row_sel_bg } else { t.row_bg });
        list.stroke_rect(cx, cy, cw, ch, if is_sel { 1.8 } else { 1.0 }, if is_sel { t.row_sel_rim } else { t.cover_rim.with_alpha(0.32) });

        draw_glyph_2d(list, &spec, m.direction, cx + 38.0, cy + ch * 0.5, 29.0, m.anim_time_s, false);
        list.draw_styled_text(cx + 74.0, cy + 24.0, entry.display_title(), TextStyle::UiSemiBold, FontKind::Small, 0.80, t.ink_title, TextAlign::Left, true);
        list.draw_styled_text(cx + 74.0, cy + 44.0, &entry.species_name, TextStyle::HudShadowed, FontKind::Small, 0.68, t.ink_muted, TextAlign::Left, true);
        let lvl = format!("Level {}  {}", entry.level, if entry.is_female { "F" } else { "M" });
        list.draw_styled_text(cx + 74.0, cy + 66.0, &lvl, TextStyle::StatValue, FontKind::Small, 0.72, spec.primary, TextAlign::Left, true);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_detail_page(list: &mut DrawList, m: &BookModel, e: &SpellEntry, t: &BookTheme, x: f32, y: f32, w: f32, h: f32) {
    let spec = e.glyph_spec();
    let pad = 18.0;

    list.draw_styled_text(x + pad, y + 24.0, e.display_title(), TextStyle::HeaderGoBold, FontKind::Normal, 1.04, t.ink_title, TextAlign::Left, true);
    let sex_txt = if e.is_female { "Female" } else { "Male" };
    let subtitle = if spec.variant.tag().is_empty() {
        format!("{}  •  Level {} ({} wild)  •  {}", e.species_name, e.level, e.base_level, sex_txt)
    } else {
        format!("{} [{}]  •  Level {}  •  {}", e.species_name, spec.variant.tag(), e.level, sex_txt)
    };
    list.draw_styled_text(x + pad, y + 46.0, &subtitle, TextStyle::HudShadowed, FontKind::Small, 0.78, spec.primary, TextAlign::Left, true);

    if t.is_ark_glass {
        draw_ark_divider(list, x + pad, y + 60.0, w - pad * 2.0);
    } else {
        list.fill_rect(x + pad, y + 60.0, w - pad * 2.0, 1.5, t.cover_rim.with_alpha(0.45));
    }

    let glyph_r = (h * 0.21).clamp(72.0, 106.0);
    let glyph_cx = x + w * 0.5;
    let glyph_cy = y + 72.0 + glyph_r;
    draw_glyph_2d(list, &spec, m.direction, glyph_cx, glyph_cy, glyph_r, m.anim_time_s, true);

    // 6 Color Region Swatches
    let sw_y = glyph_cy + glyph_r + 14.0;
    let sw_sz = 18.0;
    let sw_gap = 8.0;
    let sw_x0 = glyph_cx - (6.0 * sw_sz + 5.0 * sw_gap) * 0.5;
    for (i, col_opt) in e.color_regions.iter().enumerate() {
        let sx = sw_x0 + i as f32 * (sw_sz + sw_gap);
        match col_opt {
            Some(c) => {
                list.fill_rect(sx, sw_y, sw_sz, sw_sz, *c);
                list.stroke_rect(sx, sw_y, sw_sz, sw_sz, 1.2, t.cover_rim.with_alpha(0.8));
            }
            None => {
                list.fill_rect(sx, sw_y, sw_sz, sw_sz, Color::rgba(0.0, 0.0, 0.0, 0.28));
                list.stroke_rect(sx, sw_y, sw_sz, sw_sz, 1.0, t.ink_muted.with_alpha(0.35));
            }
        }
    }

    // Stat summary grid
    let st_y = sw_y + sw_sz + 14.0;
    let st_w = (w - pad * 2.0 - 12.0) * 0.5;
    let stats = [
        ("Health", format!("{:.0}", e.health_max), e.stat_points[0], ArkUiTex::StatHealth),
        ("Stamina", format!("{:.0}", e.stamina_max), e.stat_points[1], ArkUiTex::StatStamina),
        ("Weight", format!("{:.0}", e.weight_max), e.stat_points[4], ArkUiTex::StatWeight),
        ("Melee", format!("{:.0}%", e.melee_pct), e.stat_points[5], ArkUiTex::StatMelee),
        ("Imprint", format!("{}%", e.imprint_pct), (0, 0), ArkUiTex::HubTame),
        ("Mating", if e.mating_ready_secs == 0 { "READY".into() } else { format!("{}m", e.mating_ready_secs / 60) }, (0, 0), ArkUiTex::IconExploration),
    ];
    for (i, (label, val, pts, icon)) in stats.iter().enumerate() {
        let sx = x + pad + (i % 2) as f32 * (st_w + 12.0);
        let sy = st_y + (i / 2) as f32 * 26.0;
        list.fill_rect(sx, sy, st_w, 22.0, Color::rgba(0.0, 0.0, 0.0, 0.26));
        list.draw_ui_icon(sx + 4.0, sy + 3.0, 16.0, 16.0, t.accent, *icon);
        list.draw_styled_text(sx + 24.0, sy + 11.0, label, TextStyle::HudShadowed, FontKind::Small, 0.70, t.ink_muted, TextAlign::Left, true);
        let right_txt = if pts.0 > 0 || pts.1 > 0 { format!("{val} ({}+{})", pts.0, pts.1) } else { val.clone() };
        list.draw_styled_text(sx + st_w - 6.0, sy + 11.0, &right_txt, TextStyle::StatValue, FontKind::Small, 0.72, t.ink_title, TextAlign::Right, true);
    }

    let gear_y = st_y + 84.0;
    let saddle = e.saddle_label.as_deref().unwrap_or("No Saddle");
    let gear_line = format!("{saddle}  •  {} items kept  •  {} buff(s)", e.inventory_count, e.buffs_count);
    list.draw_styled_text(x + pad, gear_y, &gear_line, TextStyle::HudShadowed, FontKind::Small, 0.72, t.ink_body, TextAlign::Left, true);

    let btn_h = 40.0;
    let btn_y = y + h - pad - btn_h;
    let btn_w = w - pad * 2.0;
    let cast_label = if m.cooldown_secs > 0 {
        format!("COOLDOWN ({}s)", m.cooldown_secs)
    } else {
        format!("CAST SPELL — SUMMON {}", e.display_title().to_uppercase())
    };
    if t.is_ark_glass {
        draw_ark_button(list, x + pad, btn_y, btn_w, btn_h, &cast_label, if m.cooldown_secs > 0 { ArkBtnState::Disabled } else { ArkBtnState::Hover }, false, 0.88);
    } else {
        list.fill_rect(x + pad, btn_y, btn_w, btn_h, t.cast_btn_bg);
        list.stroke_rect(x + pad, btn_y, btn_w, btn_h, 2.0, t.cast_btn_rim);
        list.draw_styled_text(x + pad + btn_w * 0.5, btn_y + btn_h * 0.5, &cast_label, TextStyle::HeaderGoBold, FontKind::Small, 0.90, t.cast_btn_text, TextAlign::Center, true);
    }
}

// ---------------------------------------------------------------------------
// Standalone Full-Size Showcase Board (ONE separate picture per direction, same dinos & angle!)
// ---------------------------------------------------------------------------

/// Renders ONE standalone full-size 1600x1120 showcase for a single direction (`A`, `B`, or `C`).
/// Same 5 dinos, same camera & terrain angles across all 3 directions so Jon can compare them
/// cleanly one image at a time — never stacked on one sheet!
pub fn draw_direction_showcase(list: &mut DrawList, dir: GlyphDirection, progress: f32, time_s: f32) {
    let w = list.clip_x;
    let h = list.clip_y;
    let entries = showcase_five_entries();
    let five = &entries[..5];

    let bg = match dir {
        GlyphDirection::RunicGrimoire => Color::hex(0x130E0B, 1.0),
        GlyphDirection::AstralStarMap => Color::hex(0x070B1A, 1.0),
        GlyphDirection::PrimalTekRelic => Color::hex(0x04121A, 1.0),
    };
    list.fill_rect(0.0, 0.0, w, h, bg);

    let subtitle = match dir {
        GlyphDirection::RunicGrimoire => "OUR PICK  •  Carved heraldic beast emblems + concentric habitat rune rings + ground-eruption pillars  |  Two-page leather grimoire",
        GlyphDirection::AstralStarMap => "Pure full-body star-node constellations + gimbaled brass astrolabe orbits + spiral star convergence  |  Celestial card atlas",
        GlyphDirection::PrimalTekRelic => "100% hard-edged faceted origami shards + ARK Obelisk diamond locks + laser scan-plane build  |  ARK glass command slate",
    };
    list.draw_styled_text(28.0, 26.0, dir.label(), TextStyle::HeaderGoBold, FontKind::Big, 0.92, Color::hex(0xFFF0D0, 1.0), TextAlign::Left, true);
    list.draw_styled_text(28.0, 52.0, subtitle, TextStyle::HudShadowed, FontKind::Small, 0.76, Color::hex(0xB8C4D4, 0.92), TextAlign::Left, true);

    let card_gap = 14.0;
    let card_w = (w - 56.0 - card_gap * 4.0) / 5.0;
    let card_y = 74.0;
    let card_h = 372.0;

    // Identical surface, slope pitch & roll across all 3 directions for fair comparison!
    let surfaces = [
        (CastSurface::Ground, 12.0, -7.0, Color::hex(0x281B14, 1.0), "SLOPED GROUND"),
        (CastSurface::Snow, 4.0, 5.0, Color::hex(0xDCE8F2, 1.0), "BRIGHT SNOW"),
        (CastSurface::Air, -8.0, 9.0, Color::hex(0x12263A, 1.0), "AIR HALO"),
        (CastSurface::Water, 6.0, -6.0, Color::hex(0x082230, 1.0), "WATER DEPTH"),
        (CastSurface::DarkCave, -10.0, 12.0, Color::hex(0x140812, 1.0), "DARK CAVE SLOPE"),
    ];

    for (i, entry) in five.iter().enumerate() {
        let spec = entry.glyph_spec();
        let cx = 28.0 + i as f32 * (card_w + card_gap);
        let (surf, spitch, sroll, env_bg, surf_lbl) = surfaces[i];

        list.fill_rect(cx, card_y, card_w, card_h, Color::rgba(0.06, 0.07, 0.10, 0.85));
        list.stroke_rect(cx, card_y, card_w, card_h, 1.5, spec.primary.with_alpha(0.55));

        list.draw_styled_text(cx + card_w * 0.5, card_y + 18.0, &entry.species_name, TextStyle::UiSemiBold, FontKind::Small, 0.86, Color::hex(0xFFF5E0, 1.0), TextAlign::Center, true);
        let ring_word = if spec.ring_count == 1 { "ring" } else { "rings" };
        let meta = format!("{:?}  •  {:?}  •  {} {ring_word}", spec.size, spec.locomotion, spec.ring_count);
        list.draw_styled_text(cx + card_w * 0.5, card_y + 36.0, &meta, TextStyle::HudShadowed, FontKind::Small, 0.66, spec.primary, TextAlign::Center, true);

        draw_glyph_2d(list, &spec, dir, cx + card_w * 0.5, card_y + 118.0, 66.0, time_s, true);

        let v_y = card_y + 194.0;
        let v_h = card_h - 202.0;
        list.fill_rect(cx + 8.0, v_y, card_w - 16.0, v_h, env_bg);
        list.stroke_rect(cx + 8.0, v_y, card_w - 16.0, v_h, 1.0, Color::rgba(1.0, 1.0, 1.0, 0.14));

        let anim = CastAnimation { progress, time_s, slope_pitch_deg: spitch, slope_roll_deg: sroll, surface: surf };
        draw_glyph_ground_preview(list, &spec, dir, cx + card_w * 0.5, v_y + v_h * 0.56, 78.0, anim);
        let lbl_col = if surf == CastSurface::Snow { Color::hex(0x162432, 0.92) } else { Color::rgba(0.85, 0.90, 0.95, 0.82) };
        list.draw_styled_text(cx + card_w * 0.5, v_y + v_h - 12.0, surf_lbl, TextStyle::HudShadowed, FontKind::Small, 0.62, lbl_col, TextAlign::Center, true);
    }

    let book_model = BookModel {
        book_name: "Spell Book".into(),
        direction: dir,
        search: String::new(),
        tab: BookTab::All,
        entries,
        selected: 0,
        scroll_offset: 0,
        total_stored: 248,
        max_capacity: 500,
        cooldown_secs: 0,
        status_hint: String::new(),
        anim_time_s: time_s,
        page_turn_t: 0.0,
    };
    draw_book(list, &book_model, BookRect { x: 140.0, y: 466.0, w: w - 280.0, h: h - 486.0 });
}

/// Renders one animated 1280x440 strip of the 5 dinos casting in a SINGLE direction (for that
/// direction's own standalone MP4 clip — never combining multiple directions on one screen!).
pub fn draw_direction_clip_frame(list: &mut DrawList, dir: GlyphDirection, progress: f32, time_s: f32) {
    let w = list.clip_x;
    let h = list.clip_y;
    let five = &showcase_five_entries()[..5];
    let bg = match dir {
        GlyphDirection::RunicGrimoire => Color::hex(0x130E0B, 1.0),
        GlyphDirection::AstralStarMap => Color::hex(0x070B1A, 1.0),
        GlyphDirection::PrimalTekRelic => Color::hex(0x04121A, 1.0),
    };
    list.fill_rect(0.0, 0.0, w, h, bg);
    list.draw_styled_text(24.0, 24.0, dir.label(), TextStyle::HeaderGoBold, FontKind::Big, 0.86, Color::hex(0xFFF0D0, 1.0), TextAlign::Left, true);
    let motion = match dir {
        GlyphDirection::RunicGrimoire => "Motion: Ground scorch -> concentric rune lock -> bold emblem erupts upward on energy pillars",
        GlyphDirection::AstralStarMap => "Motion: Stars spiral inward -> snap into full-body constellation -> brass astrolabe gimbals in 3D",
        GlyphDirection::PrimalTekRelic => "Motion: Horizontal hologram scan-plane sweeps upward -> faceted shards materialize + corner brackets lock",
    };
    list.draw_styled_text(24.0, 50.0, motion, TextStyle::HudShadowed, FontKind::Small, 0.74, Color::hex(0xB8C4D4, 0.92), TextAlign::Left, true);

    let gap = 12.0;
    let cw = (w - 48.0 - gap * 4.0) / 5.0;
    let cy = 72.0;
    let ch = h - 90.0;
    let surfaces = [
        (CastSurface::Ground, 12.0, -7.0, Color::hex(0x281B14, 1.0)),
        (CastSurface::Snow, 4.0, 5.0, Color::hex(0xDCE8F2, 1.0)),
        (CastSurface::Air, -8.0, 9.0, Color::hex(0x12263A, 1.0)),
        (CastSurface::Water, 6.0, -6.0, Color::hex(0x082230, 1.0)),
        (CastSurface::DarkCave, -10.0, 12.0, Color::hex(0x140812, 1.0)),
    ];
    for (i, entry) in five.iter().enumerate() {
        let spec = entry.glyph_spec();
        let cx = 24.0 + i as f32 * (cw + gap);
        let (surf, sp, sr, env_bg) = surfaces[i];
        list.fill_rect(cx, cy, cw, ch, env_bg);
        list.stroke_rect(cx, cy, cw, ch, 1.4, spec.primary.with_alpha(0.55));
        let lbl_col = if surf == CastSurface::Snow { Color::hex(0x162432, 0.95) } else { Color::hex(0xFFF5E0, 0.96) };
        list.draw_styled_text(cx + cw * 0.5, cy + 20.0, &entry.species_name, TextStyle::UiSemiBold, FontKind::Small, 0.80, lbl_col, TextAlign::Center, true);
        let anim = CastAnimation { progress, time_s, slope_pitch_deg: sp, slope_roll_deg: sr, surface: surf };
        draw_glyph_ground_preview(list, &spec, dir, cx + cw * 0.5, cy + ch * 0.62, 92.0, anim);
    }
}
