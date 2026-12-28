//! Curated GPS-calibrated region & landmark labels for all 6 official cluster maps with
//! zoom-responsive scaling, greedy AABB decluttering, and crisp shadowed ARK typography.

use crate::hud::canvas::{Color, FontKind};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle, estimate_text_size};
use crate::map::coords::{self, GpsConfig};

/// Visual prominence tier controlling zoom decluttering & label sizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionTier {
    /// Iconic biomes, peaks, and major islands shown even at `1.0x` overview zoom.
    Major,
    /// Sub-regions, coves, passes, and landmarks revealed cleanly as space or zoom allows.
    Detail,
}

/// A single curated map region / landmark label anchored in exact ARK GPS `(lat, lon)` degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapRegionLabel {
    pub name: &'static str,
    pub lat: f32,
    pub lon: f32,
    pub tier: RegionTier,
}

/// Screen-space placed region label emitted by `layout_fullmap_regions` / `layout_minimap_regions`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedRegionLabel {
    pub name: &'static str,
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub alpha: f32,
    pub tier: RegionTier,
}

/// Complete curated region & landmark catalog for The Island (verified against the 10..90 GPS grid).
pub const THE_ISLAND_REGIONS: &[MapRegionLabel] = &[
    // Major peaks, biomes & islands (prioritized first during AABB decluttering)
    MapRegionLabel { name: "Whitesky Peak", lat: 20.5, lon: 21.5, tier: RegionTier::Major },
    MapRegionLabel { name: "Winter's Mouth", lat: 18.0, lon: 52.0, tier: RegionTier::Major },
    MapRegionLabel { name: "The Northern Shores", lat: 10.5, lon: 52.0, tier: RegionTier::Major },
    MapRegionLabel { name: "The Dead Island", lat: 14.5, lon: 84.5, tier: RegionTier::Major },
    MapRegionLabel { name: "Far's Peak", lat: 33.0, lon: 79.5, tier: RegionTier::Major },
    MapRegionLabel { name: "The Grand Hills", lat: 36.0, lon: 37.5, tier: RegionTier::Major },
    MapRegionLabel { name: "The Frozen Tooth", lat: 35.5, lon: 58.0, tier: RegionTier::Major },
    MapRegionLabel { name: "The Western Approach", lat: 53.5, lon: 17.5, tier: RegionTier::Major },
    MapRegionLabel { name: "The Eastern Forest", lat: 44.5, lon: 81.5, tier: RegionTier::Major },
    MapRegionLabel { name: "Redwood Forests", lat: 63.0, lon: 40.5, tier: RegionTier::Major },
    MapRegionLabel { name: "The Writhing Swamps", lat: 68.5, lon: 53.0, tier: RegionTier::Major },
    MapRegionLabel { name: "The Southern Jungle", lat: 77.5, lon: 15.0, tier: RegionTier::Major },
    MapRegionLabel { name: "The Southern Islets", lat: 78.0, lon: 60.5, tier: RegionTier::Major },
    MapRegionLabel { name: "Cragg's Island", lat: 88.5, lon: 21.5, tier: RegionTier::Major },
    MapRegionLabel { name: "Herbivore Island", lat: 85.0, lon: 83.5, tier: RegionTier::Major },
    // Detail plains, passes, peaks, coves & shores (revealed when viewport space / zoom allows)
    MapRegionLabel { name: "The Northern Plains", lat: 18.0, lon: 36.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Hidden Lake", lat: 21.5, lon: 69.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "Smuggler's Pass", lat: 28.0, lon: 68.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Northeast Shores", lat: 32.0, lon: 88.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Western Plains", lat: 37.5, lon: 21.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Western Coast", lat: 47.0, lon: 12.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Maw", lat: 43.5, lon: 55.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Eastern Plains", lat: 46.5, lon: 73.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Gulch of Lamentation", lat: 53.5, lon: 86.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "Red Peak", lat: 57.5, lon: 48.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Southern Shores", lat: 66.5, lon: 85.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "Weathertop", lat: 76.5, lon: 30.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Footpaw", lat: 82.0, lon: 29.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Drayo's Cove", lat: 76.5, lon: 82.5, tier: RegionTier::Detail },
];

pub const RAGNAROK_REGIONS: &[MapRegionLabel] = &[
    MapRegionLabel { name: "Viking Bay", lat: 21.0, lon: 35.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Volcano", lat: 22.0, lon: 56.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Highlands", lat: 20.0, lon: 77.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Canyon", lat: 40.0, lon: 34.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Murder Snow", lat: 42.0, lon: 46.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Redwoods", lat: 52.0, lon: 62.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Swamp", lat: 56.0, lon: 22.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Wyvern Trench", lat: 69.0, lon: 44.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Desert", lat: 75.0, lon: 72.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Southwest Islands", lat: 79.0, lon: 20.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Jungle", lat: 22.0, lon: 22.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Blue Obelisk", lat: 18.5, lon: 17.5, tier: RegionTier::Detail },
    MapRegionLabel { name: "Murdermurder Snow", lat: 34.0, lon: 52.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "White Shoals", lat: 42.0, lon: 17.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Green Obelisk", lat: 56.0, lon: 38.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Red Obelisk", lat: 35.0, lon: 86.0, tier: RegionTier::Detail },
];

pub const ABERRATION_REGIONS: &[MapRegionLabel] = &[
    MapRegionLabel { name: "Portal", lat: 22.0, lon: 44.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Fertile Lake", lat: 32.0, lon: 35.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Mushroom Forest", lat: 36.0, lon: 24.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Bioluminescent Zone", lat: 54.0, lon: 56.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Element Falls", lat: 62.0, lon: 40.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Rock Drake Trench", lat: 66.0, lon: 36.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Northwest Surface", lat: 15.0, lon: 18.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Northeast Surface", lat: 16.0, lon: 80.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Southwest Surface", lat: 78.0, lon: 18.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Fertile River", lat: 42.0, lon: 50.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Luminous Marshlands", lat: 47.0, lon: 68.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "The Spine", lat: 66.0, lon: 56.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Grave of the Lost", lat: 76.0, lon: 48.0, tier: RegionTier::Detail },
];

pub const EXTINCTION_REGIONS: &[MapRegionLabel] = &[
    MapRegionLabel { name: "Sanctuary", lat: 50.0, lon: 50.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Snow Dome", lat: 20.0, lon: 72.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Desert Dome", lat: 74.0, lon: 78.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Sunken Forest", lat: 20.0, lon: 22.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Forbidden Zone", lat: 14.0, lon: 48.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Sulfur Fields", lat: 74.0, lon: 38.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Wasteland", lat: 55.0, lon: 24.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Crater Forest", lat: 26.0, lon: 30.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "King Titan Arena", lat: 10.0, lon: 48.0, tier: RegionTier::Detail },
];

pub const GENESIS_REGIONS: &[MapRegionLabel] = &[
    MapRegionLabel { name: "Volcanic Biome", lat: 26.0, lon: 26.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Arctic Biome", lat: 24.0, lon: 72.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Ocean Biome", lat: 44.0, lon: 24.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Bog Biome", lat: 68.0, lon: 68.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Lunar Biome", lat: 76.0, lon: 28.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Snow Peak", lat: 18.0, lon: 78.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Magmasaur Cavern", lat: 30.0, lon: 22.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Deep Ocean Trench", lat: 52.0, lon: 18.0, tier: RegionTier::Detail },
];

pub const GEN2_REGIONS: &[MapRegionLabel] = &[
    MapRegionLabel { name: "Eden Ring", lat: 50.0, lon: 74.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Rockwell's Garden", lat: 50.0, lon: 26.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Space Corridor", lat: 50.0, lon: 49.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Rockwell's Innards", lat: 62.0, lon: 22.0, tier: RegionTier::Major },
    MapRegionLabel { name: "Eden River", lat: 36.0, lon: 72.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Eden Highlands", lat: 22.0, lon: 78.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Eden Lake", lat: 74.0, lon: 74.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Corrupted Gardens", lat: 26.0, lon: 24.0, tier: RegionTier::Detail },
    MapRegionLabel { name: "Tek Trench", lat: 76.0, lon: 28.0, tier: RegionTier::Detail },
];

/// Returns the curated region & landmark catalog for any of the 6 official cluster maps.
/// Returns an empty slice for unknown custom mod maps so unrelated names never leak.
pub fn regions_for_map(map_name: &str) -> &'static [MapRegionLabel] {
    let lower = map_name.trim().to_ascii_lowercase();
    if lower.contains("gen2") || lower.contains("genesis2") {
        GEN2_REGIONS
    } else if lower.contains("genesis") {
        GENESIS_REGIONS
    } else if lower.contains("ragnarok") {
        RAGNAROK_REGIONS
    } else if lower.contains("aberration") {
        ABERRATION_REGIONS
    } else if lower.contains("extinction") {
        EXTINCTION_REGIONS
    } else if lower.is_empty() || lower == "theisland" || lower.starts_with("theisland_") {
        THE_ISLAND_REGIONS
    } else {
        &[]
    }
}

#[derive(Clone, Copy)]
struct LabelBox {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl LabelBox {
    fn overlaps(&self, other: &Self) -> bool {
        self.x0 < other.x1 && self.x1 > other.x0 && self.y0 < other.y1 && self.y1 > other.y0
    }
}

/// Computes non-overlapping, zoom-scaled screen placements for Full Map region labels.
/// Prioritizes `RegionTier::Major` first and smoothly reveals `RegionTier::Detail` labels as zoom
/// or canvas size provides breathing room, keeping every label clear of the left/bottom GPS ticks.
#[allow(clippy::too_many_arguments)]
pub fn layout_fullmap_regions(
    map_name: &str,
    gps: GpsConfig,
    vp_x: f32,
    vp_y: f32,
    vp_w: f32,
    vp_h: f32,
    center_u: f32,
    center_v: f32,
    zoom: f32,
) -> Vec<PlacedRegionLabel> {
    let regions = regions_for_map(map_name);
    if regions.is_empty() || vp_w < 140.0 || vp_h < 140.0 {
        return Vec::new();
    }
    let z = zoom.max(1.0);
    let uv_half = (0.5 / z).min(0.5);
    // Detail landmarks appear immediately on spacious full-map canvases (>= 540px) or once zoomed >= 1.35x.
    let detail_min_zoom = if vp_w.min(vp_h) >= 540.0 { 1.0 } else { 1.35 };
    let zoom_boost = 1.0 + (z - 1.0).clamp(0.0, 3.0) * 0.08;

    // Leave breathing room on left & bottom edges so region names never collide with 10..90 axis ticks.
    let left_lim = vp_x + 30.0;
    let right_lim = vp_x + vp_w - 10.0;
    let top_lim = vp_y + 18.0;
    let bot_lim = vp_y + vp_h - 24.0;

    let mut placed: Vec<PlacedRegionLabel> = Vec::with_capacity(regions.len());
    let mut boxes: Vec<LabelBox> = Vec::with_capacity(regions.len());

    for tier_pass in [RegionTier::Major, RegionTier::Detail] {
        if tier_pass == RegionTier::Detail && z < detail_min_zoom {
            continue;
        }
        for reg in regions {
            if reg.tier != tier_pass {
                continue;
            }
            let [u, v] = gps.lat_lon_to_uv(reg.lat, reg.lon);
            let [sx, sy] = coords::uv_to_fullmap_screen(
                [u, v],
                [center_u, center_v],
                uv_half,
                uv_half,
                vp_x,
                vp_y,
                vp_w,
                vp_h,
            );
            let base_scale = if reg.tier == RegionTier::Major { 0.78 } else { 0.68 };
            let scale = (base_scale * zoom_boost).clamp(0.64, 0.98);
            let (tw, th) = estimate_text_size(reg.name, FontKind::Small, scale);
            let half_w = tw * 0.5;
            let half_h = th * 0.5;
            if sx - half_w < left_lim || sx + half_w > right_lim || sy - half_h < top_lim || sy + half_h > bot_lim {
                continue;
            }
            let pad_x = 6.0;
            let pad_y = 4.0;
            let cand = LabelBox {
                x0: sx - half_w - pad_x,
                y0: sy - half_h - pad_y,
                x1: sx + half_w + pad_x,
                y1: sy + half_h + pad_y,
            };
            if boxes.iter().any(|b| b.overlaps(&cand)) {
                continue;
            }
            boxes.push(cand);
            let alpha = if reg.tier == RegionTier::Major {
                0.96
            } else {
                let fade = ((z - detail_min_zoom) / 0.35).clamp(0.0, 1.0);
                if detail_min_zoom <= 1.0 { 0.86 } else { 0.72 + 0.18 * fade }
            };
            placed.push(PlacedRegionLabel {
                name: reg.name,
                x: sx,
                y: sy,
                scale,
                alpha,
                tier: reg.tier,
            });
        }
    }
    placed
}

/// Computes non-overlapping horizontal region placements inside the compact minimap when the user
/// explicitly opts into `minimap_layers.show_regions`.
#[allow(clippy::too_many_arguments)]
pub fn layout_minimap_regions(
    map_name: &str,
    gps: GpsConfig,
    pu: f32,
    pv: f32,
    zoom: f32,
    heading_up: bool,
    yaw_deg: f32,
    cx: f32,
    cy: f32,
    half_r: f32,
    circular: bool,
) -> Vec<PlacedRegionLabel> {
    let regions = regions_for_map(map_name);
    if regions.is_empty() || half_r < 50.0 {
        return Vec::new();
    }
    let z = zoom.max(1.0);
    let uv_half = (0.5 / z).min(0.5);
    let rot_rad = if heading_up { coords::heading_up_rot_rad(yaw_deg) } else { 0.0 };
    let show_detail = z >= 2.2;

    let mut placed: Vec<PlacedRegionLabel> = Vec::new();
    let mut boxes: Vec<LabelBox> = Vec::new();

    for tier_pass in [RegionTier::Major, RegionTier::Detail] {
        if tier_pass == RegionTier::Detail && !show_detail {
            continue;
        }
        for reg in regions {
            if reg.tier != tier_pass {
                continue;
            }
            let [u, v] = gps.lat_lon_to_uv(reg.lat, reg.lon);
            let Some([sx, sy]) = coords::project_to_minimap([u, v], [pu, pv], uv_half, cx, cy, half_r, rot_rad, circular) else {
                continue;
            };
            let scale = if reg.tier == RegionTier::Major { 0.64 } else { 0.58 };
            let (tw, th) = estimate_text_size(reg.name, FontKind::Small, scale);
            let half_w = tw * 0.5;
            let half_h = th * 0.5;
            // Keep label text completely inside the minimap frame (and clear of N/E/S/W compass ticks)
            let inset = 16.0;
            if circular {
                let r_ok = (half_r - inset).max(0.0);
                let corners = [
                    (sx - half_w - cx, sy - half_h - cy),
                    (sx + half_w - cx, sy - half_h - cy),
                    (sx - half_w - cx, sy + half_h - cy),
                    (sx + half_w - cx, sy + half_h - cy),
                ];
                if corners.iter().any(|(dx, dy)| dx * dx + dy * dy > r_ok * r_ok) {
                    continue;
                }
            } else if sx - half_w < cx - half_r + inset
                || sx + half_w > cx + half_r - inset
                || sy - half_h < cy - half_r + inset
                || sy + half_h > cy + half_r - inset
            {
                continue;
            }
            let cand = LabelBox {
                x0: sx - half_w - 4.0,
                y0: sy - half_h - 3.0,
                x1: sx + half_w + 4.0,
                y1: sy + half_h + 3.0,
            };
            if boxes.iter().any(|b| b.overlaps(&cand)) {
                continue;
            }
            boxes.push(cand);
            placed.push(PlacedRegionLabel {
                name: reg.name,
                x: sx,
                y: sy,
                scale,
                alpha: if reg.tier == RegionTier::Major { 0.90 } else { 0.78 },
                tier: reg.tier,
            });
        }
    }
    placed
}

/// Draws crisp horizontal ARK typography (`OpenSansSemiBold30-em34`) with a subtle 4-way
/// `#000000@0.85` halo outline so text stays razor-readable over snow, sand, jungle, and ocean.
#[allow(clippy::too_many_arguments)]
pub fn draw_outlined_label(
    ctx: &mut DrawList,
    x: f32,
    y: f32,
    text: &str,
    style: TextStyle,
    font: FontKind,
    scale: f32,
    fg: Color,
    outline: Color,
    align: TextAlign,
    center_y: bool,
) {
    if text.is_empty() || fg.a <= 0.001 {
        return;
    }
    for (ox, oy) in [(-1.1f32, 0.0f32), (1.1, 0.0), (0.0, -1.1), (0.0, 1.1)] {
        ctx.draw_styled_text(x + ox, y + oy, text, style, font, scale, outline, align, center_y);
    }
    ctx.draw_styled_text(x, y, text, style, font, scale, fg, align, center_y);
}

/// Renders all placed region labels onto `ctx` using crisp `#E8FAFF` `OpenSansSemiBold30-em34`
/// text with `#000000@0.85` outline.
/// Moves a region name off any landmark pin it would sit under; the pins keep their true places.
pub fn clear_of_pins(placed: &mut [PlacedRegionLabel], pins: &[[f32; 2]], radius: f32) {
    for lbl in placed {
        let (tw, th) = estimate_text_size(lbl.name, FontKind::Small, lbl.scale);
        let (half_w, gap) = (tw * 0.5 + radius, th * 0.5 + radius);
        if let Some(&[_, py]) = pins.iter().find(|[px, py]| (px - lbl.x).abs() < half_w && (py - lbl.y).abs() < gap) {
            lbl.y = if lbl.y < py { py - gap } else { py + gap };
        }
    }
}

pub fn draw_region_labels(ctx: &mut DrawList, placed: &[PlacedRegionLabel]) {
    for lbl in placed {
        let rgb = match lbl.tier {
            RegionTier::Major => 0xE8FAFF,
            RegionTier::Detail => 0xD2F2FF,
        };
        let fg = Color::hex(rgb, lbl.alpha);
        let outline = Color::hex(0x000000, 0.85 * lbl.alpha);
        draw_outlined_label(
            ctx,
            lbl.x,
            lbl.y,
            lbl.name,
            TextStyle::UiSemiBold,
            FontKind::Small,
            lbl.scale,
            fg,
            outline,
            TextAlign::Center,
            true,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_steps_off_the_pin_under_it_and_others_stay() {
        let lbl = |x: f32| PlacedRegionLabel { name: "Redwood Forests", x, y: 100.0, scale: 0.78, alpha: 1.0, tier: RegionTier::Major };
        let mut placed = [lbl(100.0), lbl(600.0)];
        clear_of_pins(&mut placed, &[[90.0, 101.0]], 10.0);
        assert!(placed[0].y < 101.0 - 10.0, "clear above the pin");
        assert_eq!(placed[1].y, 100.0);
    }

    #[test]
    fn all_six_official_maps_have_curated_regions_with_valid_gps_bounds() {
        for map in ["TheIsland", "Ragnarok", "Aberration_P", "Extinction", "Genesis", "Gen2"] {
            let regs = regions_for_map(map);
            assert!(regs.len() >= 8, "expected >= 8 curated regions for {map}, got {}", regs.len());
            for r in regs {
                assert!(!r.name.is_empty());
                assert!((0.0..=100.0).contains(&r.lat), "{map} {} invalid lat {}", r.name, r.lat);
                assert!((0.0..=100.0).contains(&r.lon), "{map} {} invalid lon {}", r.name, r.lon);
            }
        }
        assert!(regions_for_map("UnknownCustomMap").is_empty());

        // Verify all 28 named regions from Jon's Island reference are curated
        let island_names: Vec<&str> = regions_for_map("TheIsland").iter().map(|r| r.name).collect();
        for required in [
            "Whitesky Peak",
            "Winter's Mouth",
            "The Northern Plains",
            "The Northern Shores",
            "The Hidden Lake",
            "The Dead Island",
            "Smuggler's Pass",
            "Far's Peak",
            "The Northeast Shores",
            "The Grand Hills",
            "The Frozen Tooth",
            "The Maw",
            "The Western Plains",
            "The Western Approach",
            "The Eastern Plains",
            "The Eastern Forest",
            "The Gulch of Lamentation",
            "Red Peak",
            "Redwood Forests",
            "The Writhing Swamps",
            "The Southern Jungle",
            "Weathertop",
            "The Footpaw",
            "The Southern Islets",
            "Drayo's Cove",
            "The Southern Shores",
            "Cragg's Island",
            "Herbivore Island",
        ] {
            assert!(island_names.contains(&required), "missing Island region: {required}");
        }
    }

    #[test]
    fn fullmap_region_decluttering_prevents_overlaps_and_reveals_details_on_zoom() {
        let gps = GpsConfig::default();

        // Compact viewport at 1.0x hides Detail tier until zoomed in and keeps every Major label non-overlapping
        let compact_1x = layout_fullmap_regions("TheIsland", gps, 100.0, 50.0, 420.0, 420.0, 0.5, 0.5, 1.0);
        assert!(!compact_1x.is_empty());
        assert!(compact_1x.iter().all(|l| l.tier == RegionTier::Major));

        // Zooming in reveals Detail tier labels (e.g. Red Peak / The Maw) cleanly around center
        let compact_2x = layout_fullmap_regions("TheIsland", gps, 100.0, 50.0, 420.0, 420.0, 0.5, 0.5, 2.0);
        assert!(compact_2x.iter().any(|l| l.tier == RegionTier::Detail));

        // Large 1080p viewport shows Major + fitting Detail labels with zero bounding-box collisions
        let large_1x = layout_fullmap_regions("TheIsland", gps, 200.0, 60.0, 760.0, 760.0, 0.5, 0.5, 1.0);
        assert!(large_1x.len() >= 16, "expected >= 16 non-overlapping Island labels at 760px, got {}", large_1x.len());
        let boxes: Vec<LabelBox> = large_1x
            .iter()
            .map(|l| {
                let (tw, th) = estimate_text_size(l.name, FontKind::Small, l.scale);
                assert!(l.x - tw * 0.5 >= 200.0 + 29.5);
                assert!(l.x + tw * 0.5 <= 200.0 + 760.0 - 9.5);
                assert!(l.y - th * 0.5 >= 60.0 + 17.5);
                assert!(l.y + th * 0.5 <= 60.0 + 760.0 - 23.5);
                LabelBox {
                    x0: l.x - tw * 0.5,
                    y0: l.y - th * 0.5,
                    x1: l.x + tw * 0.5,
                    y1: l.y + th * 0.5,
                }
            })
            .collect();
        for i in 0..boxes.len() {
            for j in (i + 1)..boxes.len() {
                assert!(
                    !boxes[i].overlaps(&boxes[j]),
                    "region labels overlapped: '{}' vs '{}'",
                    large_1x[i].name,
                    large_1x[j].name
                );
            }
        }
    }

    #[test]
    fn minimap_region_layout_stays_inside_circle_and_avoids_overlaps() {
        let gps = GpsConfig::default();
        // Centered on Redwoods (Lat 60, Lon 45) at 3.0x zoom in a 220px circular minimap
        let placed = layout_minimap_regions("TheIsland", gps, 0.45, 0.60, 3.0, false, 0.0, 500.0, 200.0, 110.0, true);
        assert!(!placed.is_empty());
        for l in &placed {
            let dist = (l.x - 500.0).hypot(l.y - 200.0);
            assert!(dist < 110.0 - 15.0, "minimap region '{}' spilled near rim: {dist}", l.name);
        }
    }
}
