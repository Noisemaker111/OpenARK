//! Settings drawer (tabs incl. Performance) extracted from `map/ui.rs`.
//! Performance options are cached on `MapUiState` and loaded from disk at most
//! once (lazily, when the Performance tab first draws or toggles); rendering
//! never reads the options file, and toggling persists the cached copy.

use super::{HitBox, HitId, MapUiState, SettingsTab, point_in_rect, truncate_chars};
use crate::hud::ark_ui::{draw_ark_box, draw_ark_divider};
use crate::hud::canvas::{FontKind, palette};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::map::settings::{
    FPS_CAP_PRESETS, FPS_SLIDER_CAP_MAX_FRAC, LayerFilter, MapImageryMode, MapSettings, MinimapAnchor, MinimapShape,
    fps_cap_label, fps_cap_to_slider_frac, vk_label,
};
use ark_contracts::client_options::{OPTIONS, Options};
use std::io;

/// Cached Performance-tab choices. Loaded once from `options.txt`; afterwards
/// toggles flip this copy and persist it without re-reading the file.
pub(in crate::map::ui) struct PerformanceCache {
    pub(in crate::map::ui) options: Options,
    pub(in crate::map::ui) save_failed: bool,
}

/// Pure flip of one cached choice; `None` for an out-of-range index. No disk I/O.
fn flip_cached(options: &mut Options, index: usize) -> Option<()> {
    let value = options.0.get_mut(index)?;
    *value = !*value;
    Some(())
}

/// Serialized `options.txt` body: one line per disabled label (contracts format).
fn options_file_text(options: &Options) -> String {
    OPTIONS
        .iter()
        .enumerate()
        .filter_map(|(i, (name, _))| (!options.0[i]).then_some(*name))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Persist cached choices without re-reading the file first (mirrors the
/// contracts tmp+rename write so a crash cannot leave a torn file).
fn save_options(options: &Options) -> io::Result<()> {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Local application data unavailable"))?
        .join("OpenARK");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("options.txt");
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, options_file_text(options))?;
    std::fs::rename(&tmp, &file)?;
    Ok(())
}

/// Drawer rectangle in viewport (clip) coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DrawerRect {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) w: f32,
    pub(super) h: f32,
    /// `true` when drawn over the map's right edge because no side slot fits.
    pub(super) overlay: bool,
}

/// Minimum drawer height (px) that fits the FPS section, tab row, and tab body.
pub(super) fn settings_content_min_height(tab: SettingsTab) -> f32 {
    let header = 8.0 + 64.0 + 28.0; // top pad + FPS cap section + tab buttons
    match tab {
        SettingsTab::Performance => header + 20.0 + OPTIONS.len() as f32 * 21.0 + 8.0,
        SettingsTab::Map => header + 15.0 * 21.0 + 24.0 + 8.0,
        SettingsTab::Layers => header + 16.0 + LayerFilter::layer_names().len() as f32 * 20.0 + 8.0,
        SettingsTab::Pings => header + 6.0 * 21.0 + 8.0,
        SettingsTab::Hud => header + 5.0 * 21.0 + 8.0,
    }
}

/// Pure drawer layout: side slot beside the map when it fits (>=160px), else a
/// right-edge overlay. The result is always inside the viewport when
/// `Some` is returned (guaranteed `x + w <= clip_w - 4`, `y + h <= clip_h - 4`,
/// `x, y >= 4`), at any resolution / DPI-scaled logical size. `None` only for
/// viewports too small to hold even a truncated toggle row.
pub(super) fn layout_settings_drawer(
    clip_w: f32,
    clip_h: f32,
    map_x: f32,
    map_w: f32,
    map_y: f32,
    map_h: f32,
    content_min_h: f32,
) -> Option<DrawerRect> {
    if ![clip_w, clip_h, map_x, map_w, map_y, map_h, content_min_h]
        .iter()
        .all(|v| v.is_finite())
    {
        return None;
    }
    if clip_w < 136.0 || clip_h < 80.0 {
        return None;
    }
    let overlay_w = 244.0f32.min(clip_w - 16.0);
    let side_x = map_x + map_w + 4.0;
    let side_avail = clip_w - side_x - 4.0;
    let (x, w, overlay) = if side_avail >= 160.0 {
        (side_x, 244.0f32.min(side_avail), false)
    } else {
        (clip_w - overlay_w - 8.0, overlay_w, true)
    };
    let h = map_h.max(content_min_h).min(clip_h - 8.0).max(0.0);
    let mut y = map_y;
    if y + h > clip_h - 4.0 {
        y = (clip_h - 4.0 - h).max(4.0);
    }
    if y < 4.0 {
        y = 4.0;
    }
    Some(DrawerRect { x, y, w, h, overlay })
}

impl MapUiState {
    /// Lazily load the cached choices exactly once for this state.
    fn performance_cache(&mut self) -> &mut PerformanceCache {
        self.perf_cache.get_or_insert_with(|| PerformanceCache {
            options: Options::load(),
            save_failed: false,
        })
    }

    /// Flip one Performance choice in the cache and persist it. Disk writes
    /// happen only here (on toggle), never while drawing a frame.
    pub(super) fn toggle_performance(&mut self, index: usize) {
        let cache = self.performance_cache();
        if flip_cached(&mut cache.options, index).is_none() {
            return;
        }
        cache.save_failed = save_options(&cache.options).is_err();
    }

    pub(super) fn draw_settings_drawer(
        &mut self,
        ctx: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        cfg: &MapSettings,
    ) {
        draw_ark_box(ctx, x + 2.0, y, w - 4.0, h, false);

        let pad = 8.0;
        let iw = w - pad * 2.0;
        let mut cy = y + 8.0;

        self.draw_fps_cap_section(ctx, x + pad, &mut cy, iw, cfg);

        let tabs = [
            ("Map", SettingsTab::Map),
            ("Layers", SettingsTab::Layers),
            ("Pings", SettingsTab::Pings),
            ("HUD", SettingsTab::Hud),
            ("Perf", SettingsTab::Performance),
        ];
        let tw = (iw - 12.0) / 5.0;
        for (i, (lbl, tab)) in tabs.iter().enumerate() {
            self.draw_btn(
                ctx,
                x + pad + i as f32 * (tw + 3.0),
                cy,
                tw,
                20.0,
                lbl,
                self.settings_tab == *tab,
                HitId::SetTab(*tab),
            );
        }
        cy += 28.0;

        match self.settings_tab {
            SettingsTab::Performance => {
                // Copy the cached choices out (no lock, no disk read while drawing).
                let (values, save_failed) = {
                    let cache = self.performance_cache();
                    (cache.options, cache.save_failed)
                };
                let note = if save_failed {
                    "Could not save changes"
                } else {
                    "Applies next launch"
                };
                ctx.draw_text(x + pad, cy, note, FontKind::Small, 0.74, palette::TEXT_MUTED);
                cy += 20.0;
                // Compact rows when the drawer is shorter than the full-height
                // layout (tiny logical viewport) so every toggle stays inside
                // the drawer and clickable instead of spilling past its bottom.
                let avail_h = (y + h - 8.0 - cy).max(0.0);
                let row_h = (avail_h / OPTIONS.len().max(1) as f32).clamp(12.0, 21.0);
                for (i, (label, _)) in OPTIONS.iter().enumerate() {
                    self.draw_perf_row(
                        ctx,
                        x + pad,
                        cy,
                        iw,
                        row_h,
                        label,
                        values.0[i],
                        HitId::PerformanceToggle(i),
                    );
                    cy += row_h;
                }
            }
            SettingsTab::Map => {
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Minimap",
                    cfg.minimap.enabled,
                    HitId::SetMinimapToggle,
                );
                let shape_val = if cfg.minimap.shape == MinimapShape::Circle {
                    "Circle"
                } else {
                    "Square"
                };
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Shape", shape_val, HitId::SetMinimapShape);
                let half_btn = (iw - 4.0) * 0.5;
                let unlock_lbl = if self.minimap_unlocked {
                    "Lock Minimap"
                } else {
                    "Unlock Minimap"
                };
                self.draw_btn(
                    ctx,
                    x + pad,
                    cy,
                    half_btn,
                    18.0,
                    unlock_lbl,
                    self.minimap_unlocked,
                    HitId::SetMinimapUnlock,
                );
                self.draw_btn(
                    ctx,
                    x + pad + half_btn + 4.0,
                    cy,
                    half_btn,
                    18.0,
                    "Reset Minimap",
                    false,
                    HitId::SetMinimapReset,
                );
                cy += 21.0;
                self.draw_stepper_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Mini Size",
                    &format!("{:.0}px", cfg.minimap.size_px),
                    HitId::SetMinimapSizeMinus,
                    HitId::SetMinimapSizePlus,
                );
                self.draw_stepper_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Mini Zoom",
                    &format!("{:.1}x", cfg.minimap.zoom),
                    HitId::SetMinimapZoomMinus,
                    HitId::SetMinimapZoomPlus,
                );
                self.draw_stepper_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Mini Opacity",
                    &format!("{:.0}%", cfg.minimap.opacity * 100.0),
                    HitId::SetMinimapOpacityMinus,
                    HitId::SetMinimapOpacityPlus,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Mini Names",
                    cfg.minimap.show_player_names,
                    HitId::SetMinimapNamesToggle,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Mini Edge Pins",
                    cfg.minimap.show_edge_pins,
                    HitId::SetMinimapEdgePinsToggle,
                );
                self.draw_cycle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Rotation",
                    if cfg.minimap.heading_up { "Heading" } else { "North-Up" },
                    HitId::SetMinimapRotation,
                );
                let anchor_lbl = match cfg.minimap.anchor {
                    MinimapAnchor::TopRight => "Top-R",
                    MinimapAnchor::TopLeft => "Top-L",
                    MinimapAnchor::BottomRight => "Bot-R",
                    MinimapAnchor::BottomLeft => "Bot-L",
                };
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Corner", anchor_lbl, HitId::SetMinimapAnchor);
                self.draw_cycle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Mini View",
                    if cfg.minimap.imagery == MapImageryMode::Terrain {
                        "Terrain"
                    } else {
                        "Stylized"
                    },
                    HitId::SetMinimapImagery,
                );
                self.draw_btn(
                    ctx,
                    x + pad,
                    cy,
                    iw,
                    19.0,
                    "Customize Minimap Layers ->",
                    false,
                    HitId::SetOpenLayersTab,
                );
                cy += 24.0;
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Custom M Map",
                    cfg.fullmap.enabled,
                    HitId::SetFullmapToggle,
                );
                self.draw_stepper_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Map Opacity",
                    &format!("{:.0}%", cfg.fullmap.opacity * 100.0),
                    HitId::SetFullmapOpacityMinus,
                    HitId::SetFullmapOpacityPlus,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Open Cursor",
                    cfg.fullmap.open_interactive,
                    HitId::SetFullmapInteractiveDefault,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "3D Friend Tags",
                    cfg.player_overlay_mode.esp_enabled(),
                    HitId::SetPlayerOverlayMode,
                );
            }
            SettingsTab::Layers => {
                ctx.draw_text(x + pad, cy, "Layer", FontKind::Small, 0.74, palette::TEXT_MUTED);
                ctx.draw_text(
                    x + pad + iw - 92.0,
                    cy,
                    "Mini",
                    FontKind::Small,
                    0.74,
                    palette::TEXT_MUTED,
                );
                ctx.draw_text(
                    x + pad + iw - 42.0,
                    cy,
                    "Full",
                    FontKind::Small,
                    0.74,
                    palette::TEXT_MUTED,
                );
                cy += 16.0;
                for (i, name) in LayerFilter::layer_names().iter().enumerate() {
                    ctx.draw_text(x + pad, cy + 2.0, name, FontKind::Small, 0.74, palette::TEXT_PRIMARY);
                    let m_on = cfg.minimap_layers.get(i);
                    let f_on = cfg.fullmap_layers.get(i);
                    self.draw_btn(
                        ctx,
                        x + pad + iw - 96.0,
                        cy,
                        42.0,
                        17.0,
                        if m_on { "On" } else { "Off" },
                        m_on,
                        HitId::SetLayerMini(i),
                    );
                    self.draw_btn(
                        ctx,
                        x + pad + iw - 48.0,
                        cy,
                        44.0,
                        17.0,
                        if f_on { "On" } else { "Off" },
                        f_on,
                        HitId::SetLayerFull(i),
                    );
                    cy += 20.0;
                }
            }
            SettingsTab::Pings => {
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "World Pings",
                    cfg.ping.enabled,
                    HitId::SetPingEnabled,
                );
                let pkey = vk_label(cfg.ping.key_vk);
                self.draw_cycle_row(ctx, x + pad, &mut cy, iw, "Ping Key", &pkey, HitId::SetPingKeyCycle);
                self.draw_cycle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Ping Color",
                    &cfg.ping.color_hex,
                    HitId::SetPingColorCycle,
                );
                self.draw_stepper_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Duration",
                    &format!("{}s", cfg.ping.duration_s),
                    HitId::SetPingDurMinus,
                    HitId::SetPingDurPlus,
                );
                self.draw_stepper_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Scale",
                    &format!("{:.1}x", cfg.ping.scale),
                    HitId::SetPingScaleMinus,
                    HitId::SetPingScalePlus,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Edge Arrows",
                    cfg.ping.show_offscreen_edge,
                    HitId::SetPingEdgeToggle,
                );
            }
            SettingsTab::Hud => {
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Coordinates",
                    cfg.widgets.show_coords,
                    HitId::SetHudCoords,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Day / Clock",
                    cfg.widgets.show_clock,
                    HitId::SetHudClock,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Biome Name",
                    cfg.widgets.show_biome,
                    HitId::SetHudBiome,
                );
                self.draw_toggle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Temperature",
                    cfg.widgets.show_temp,
                    HitId::SetHudTemp,
                );
                self.draw_cycle_row(
                    ctx,
                    x + pad,
                    &mut cy,
                    iw,
                    "Temp Unit",
                    if cfg.widgets.use_fahrenheit { "F" } else { "C" },
                    HitId::SetHudFahrenheit,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_perf_row(
        &mut self,
        ctx: &mut DrawList,
        x: f32,
        y: f32,
        w: f32,
        row_h: f32,
        label: &str,
        on: bool,
        id: HitId,
    ) {
        let label_avail = (w - 60.0).max(0.0);
        let mut shown = label.to_string();
        while shown.chars().count() > 3 && ctx.measure_text(&shown, FontKind::Small, 0.76).0 > label_avail {
            shown = truncate_chars(&shown, shown.chars().count() - 1);
        }
        ctx.draw_text(
            x,
            y + ((row_h - 11.0) * 0.5).max(0.0),
            &shown,
            FontKind::Small,
            0.76,
            palette::TEXT_PRIMARY,
        );
        let btn_h = (row_h - 3.0).clamp(10.0, 18.0);
        self.draw_btn(
            ctx,
            x + w - 54.0,
            y + ((row_h - btn_h) * 0.5).max(0.0),
            54.0,
            btn_h,
            if on { "On" } else { "Off" },
            on,
            id,
        );
    }

    fn draw_fps_cap_section(&mut self, ctx: &mut DrawList, x: f32, cy: &mut f32, w: f32, cfg: &MapSettings) {
        let val_text = fps_cap_label(cfg.fps_cap);
        let val_col = if cfg.fps_cap.is_some() {
            palette::ARK_HEADER_TEXT
        } else {
            palette::ARK_MUTED_TEXT
        };
        ctx.draw_styled_text(
            x,
            *cy + 7.0,
            "Frame Rate Cap",
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.76,
            palette::ARK_UI_TEXT,
            TextAlign::Left,
            true,
        );
        ctx.draw_styled_text(
            x + w,
            *cy + 7.0,
            &val_text,
            TextStyle::StatValue,
            FontKind::Small,
            0.76,
            val_col,
            TextAlign::Right,
            true,
        );
        *cy += 16.0;

        // Smooth ARK-native draggable slider (`30..=360` FPS + `Unlimited` at the right edge).
        let track_x = x + 4.0;
        let track_w = (w - 8.0).max(20.0);
        let track_h = 6.0;
        let hit_y = *cy;
        let hit_h = 18.0;
        let track_y = hit_y + (hit_h - track_h) * 0.5;
        self.last_fps_slider_rect = [track_x, hit_y, track_w, hit_h];

        let frac = fps_cap_to_slider_frac(cfg.fps_cap);
        ctx.fill_rect(track_x, track_y, track_w, track_h, palette::ARK_DURA_BG);
        if frac > 0.0 {
            let fill_w = ((track_w - 2.0) * frac).clamp(0.0, track_w - 2.0);
            if fill_w > 0.5 {
                ctx.fill_rect(
                    track_x + 1.0,
                    track_y + 1.0,
                    fill_w,
                    track_h - 2.0,
                    palette::ARK_HUD_FILL,
                );
            }
        }
        ctx.stroke_rect(track_x, track_y, track_w, track_h, 1.0, palette::ARK_RIM);

        // Subtle vertical tick at `360 FPS` marking the boundary to `Unlimited`.
        let cap_tick_x = track_x + track_w * FPS_SLIDER_CAP_MAX_FRAC;
        ctx.fill_rect(cap_tick_x, track_y - 1.0, 1.0, track_h + 2.0, palette::ARK_BEVEL);

        let hover = self.dragging_fps_slider
            || (self.is_cursor_active() && point_in_rect(self.cursor[0], self.cursor[1], x, hit_y, w, hit_h));
        let thumb_w = 8.0;
        let thumb_h = 14.0;
        let thumb_cx = (track_x + track_w * frac).clamp(track_x, track_x + track_w);
        let thumb_x = thumb_cx - thumb_w * 0.5;
        let thumb_y = hit_y + (hit_h - thumb_h) * 0.5;
        let thumb_col = if hover {
            palette::ARK_HIGHLIGHT
        } else {
            palette::ARK_UI_TEXT
        };
        ctx.fill_rect(thumb_x, thumb_y, thumb_w, thumb_h, thumb_col);
        ctx.stroke_rect(thumb_x, thumb_y, thumb_w, thumb_h, 1.0, palette::OUTLINE_DARK);
        self.hit_boxes.push(HitBox {
            x,
            y: hit_y,
            w,
            h: hit_h,
            id: HitId::SetFpsSlider,
        });
        *cy += 20.0;

        // Compact one-click ARK preset buttons: `60 / 120 / 144 / 165 / 240 / Unl`.
        let gap = 2.0;
        let n = FPS_CAP_PRESETS.len() as f32;
        let bw = ((w - gap * (n - 1.0)) / n).max(16.0);
        for (i, &(cap, lbl)) in FPS_CAP_PRESETS.iter().enumerate() {
            let active = cfg.fps_cap == Some(cap);
            self.draw_btn(
                ctx,
                x + i as f32 * (bw + gap),
                *cy,
                bw,
                18.0,
                lbl,
                active,
                HitId::SetFpsPreset(cap),
            );
        }
        *cy += 22.0;

        draw_ark_divider(ctx, x, *cy, w);
        *cy += 6.0;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MapDrawExtras, WorldHudSnapshot};
    use super::*;
    use crate::hud::draw_cmd::DrawCmd;
    use crate::map::atlas::builtin_fallback_atlas;

    fn assert_inside(r: DrawerRect, clip_w: f32, clip_h: f32) {
        assert!(r.x >= 4.0 && r.y >= 4.0, "origin outside viewport: {r:?}");
        assert!(
            r.x + r.w <= clip_w - 3.9,
            "right edge outside viewport: {r:?} vs {clip_w}"
        );
        assert!(
            r.y + r.h <= clip_h - 3.9,
            "bottom edge outside viewport: {r:?} vs {clip_h}"
        );
        assert!(r.w >= 120.0 && r.h > 0.0, "drawer too small: {r:?}");
    }

    #[test]
    fn layout_side_slot_on_wide_viewport() {
        let min_h = settings_content_min_height(SettingsTab::Performance);
        let r = layout_settings_drawer(3440.0, 1440.0, 1230.0, 979.0, 200.0, 979.0, min_h).unwrap();
        assert!(!r.overlay);
        assert_inside(r, 3440.0, 1440.0);
        assert!((r.w - 244.0).abs() < 1e-3);
    }

    #[test]
    fn layout_overlay_when_side_slot_too_narrow() {
        // Small logical viewport (e.g. high DPI): only ~130px beside the map.
        let min_h = settings_content_min_height(SettingsTab::Performance);
        let r = layout_settings_drawer(640.0, 480.0, 140.0, 360.0, 42.0, 360.0, min_h).unwrap();
        assert!(r.overlay, "expected overlay fallback, got {r:?}");
        assert_inside(r, 640.0, 480.0);
    }

    #[test]
    fn layout_stays_inside_across_sizes() {
        let min_h = settings_content_min_height(SettingsTab::Performance);
        let sizes: [(f32, f32); 6] = [
            (1920.0, 1080.0),
            (1280.0, 720.0),
            (960.0, 540.0),
            (800.0, 600.0),
            (640.0, 360.0),
            (1366.0, 768.0),
        ];
        for (cw, ch) in sizes {
            let map_w = (ch * 0.68).min(cw * 0.62).max(360.0).min((cw - 24.0).max(260.0));
            let map_x = ((cw - map_w) * 0.5).max(12.0);
            let r = layout_settings_drawer(cw, ch, map_x, map_w, 60.0, map_w, min_h)
                .unwrap_or_else(|| panic!("no drawer rect for {cw}x{ch}"));
            assert_inside(r, cw, ch);
            assert!(
                r.h >= (ch - 8.0).min(settings_content_min_height(SettingsTab::Performance)) - 1e-3,
                "drawer shorter than perf content at {cw}x{ch}: {r:?}"
            );
        }
    }

    #[test]
    fn layout_none_for_degenerate_viewports() {
        let min_h = settings_content_min_height(SettingsTab::Performance);
        assert!(layout_settings_drawer(100.0, 600.0, 0.0, 50.0, 0.0, 50.0, min_h).is_none());
        assert!(layout_settings_drawer(f32::NAN, 600.0, 0.0, 50.0, 0.0, 50.0, min_h).is_none());
    }

    #[test]
    fn flip_cached_toggles_one_and_rejects_bad_index() {
        let mut options = Options::default();
        assert!(flip_cached(&mut options, 0).is_some());
        assert!(!options.0[0] && options.0[1]);
        assert!(flip_cached(&mut options, 999).is_none());
        assert_eq!(options_file_text(&options), "FPS fixes");
    }

    #[test]
    fn perf_cache_loads_once_and_render_never_reloads() {
        // Preset cache with distinctive values; rendering must not overwrite
        // it (a reload would reset index 0 to the on-disk default).
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.settings_open = true;
        ui.settings_tab = SettingsTab::Performance;
        let mut preset = Options::default();
        preset.0[0] = false;
        ui.perf_cache = Some(PerformanceCache {
            options: preset,
            save_failed: true,
        });

        let snap = WorldHudSnapshot::default();
        let cfg = MapSettings::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);

        let cache = ui.perf_cache.as_ref().unwrap();
        assert!(!cache.options.0[0], "render reloaded options from disk");
        assert!(cache.save_failed);
        // Every perf toggle rendered with a hit box inside the viewport.
        let toggles: Vec<&HitBox> = ui
            .hit_boxes
            .iter()
            .filter(|b| matches!(b.id, HitId::PerformanceToggle(_)))
            .collect();
        assert_eq!(toggles.len(), OPTIONS.len());
        for b in &toggles {
            assert!(
                b.x >= 0.0 && b.y >= 0.0 && b.x + b.w <= 1920.0 && b.y + b.h <= 1080.0,
                "toggle hit box outside viewport: {b:?}"
            );
        }
        // Labels + note actually drawn.
        assert!(
            list.cmds
                .iter()
                .any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "FPS fixes"))
        );
        assert!(
            list.cmds
                .iter()
                .any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Could not save changes"))
        );
    }

    #[test]
    fn perf_toggles_visible_and_clickable_on_small_logical_viewport() {
        for (cw, ch) in [(640.0, 480.0), (960.0, 540.0)] {
            let mut ui = MapUiState::default();
            ui.full_open = true;
            ui.interactive = true;
            ui.settings_open = true;
            ui.settings_tab = SettingsTab::Performance;
            ui.perf_cache = Some(PerformanceCache {
                options: Options::default(),
                save_failed: false,
            });

            let snap = WorldHudSnapshot::default();
            let cfg = MapSettings::default();
            let atlas = builtin_fallback_atlas("TheIsland");
            let extras = MapDrawExtras::default();
            let mut list = DrawList::new(cw, ch);
            ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);

            let toggles: Vec<&HitBox> = ui
                .hit_boxes
                .iter()
                .filter(|b| matches!(b.id, HitId::PerformanceToggle(_)))
                .collect();
            assert_eq!(toggles.len(), OPTIONS.len(), "missing perf toggles at {cw}x{ch}");
            for b in &toggles {
                assert!(
                    b.x >= 0.0 && b.y >= 0.0 && b.x + b.w <= cw && b.y + b.h <= ch,
                    "toggle outside {cw}x{ch}: {b:?}"
                );
            }
        }
    }
}
