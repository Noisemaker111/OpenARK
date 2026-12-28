    use super::*;
    use crate::map::atlas::builtin_fallback_atlas;

    /// Middle of the mark drawn in the colour `rgb`.
    fn mark_at(list: &DrawList, rgb: u32) -> Option<[f32; 2]> {
        let want = Color::hex(rgb, 1.0);
        let same = |c: Color| (c.r - want.r).abs() + (c.g - want.g).abs() + (c.b - want.b).abs() < 0.01;
        let points: Vec<[f32; 2]> = list
            .cmds
            .iter()
            .filter_map(|c| match c {
                crate::hud::draw_cmd::DrawCmd::Triangle { tris, .. } => Some(tris.iter().flatten().filter(|v| same(v.color)).map(|v| [v.x, v.y])),
                _ => None,
            })
            .flatten()
            .collect();
        let n = points.len() as f32;
        (n > 0.0).then(|| points.iter().fold([0.0, 0.0], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n]))
    }

    #[test]
    fn right_click_on_full_map_creates_waypoint_and_emits_wire_msg() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_scope = ShareScope::Tribe;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 1.0,
        };
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50000, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        let actions = ui.handle_event(UiEvent::RightDown { x: 350.0, y: 350.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(wps.len(), 1);
        assert!(ui.selected_wp_id.is_some());
        assert!(actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapwp "))));
        assert!(actions.iter().any(|a| matches!(a, UiAction::PersistLocalData)));
    }

    #[test]
    fn draw_drag_creates_rdp_stroke_and_undo_removes_it() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_mode = true;
        ui.draw_scope = ShareScope::Friends;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 1.0,
        };
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50000, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        ui.handle_event(UiEvent::LeftDown { x: 150.0, y: 150.0, shift: false }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event(UiEvent::MouseMove { x: 250.0, y: 200.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event(UiEvent::MouseMove { x: 350.0, y: 250.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        let actions = ui.handle_event(UiEvent::LeftUp { x: 350.0, y: 250.0 }, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(strokes.len(), 1);
        assert!(actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw "))));

        let mut undo_actions = Vec::new();
        let mut cfg = MapSettings::default();
        ui.apply_hit(HitId::DrawUndo, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut undo_actions);
        assert!(strokes.is_empty());
        assert!(undo_actions.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw_del "))));
    }

    #[test]
    fn clicking_bed_opens_wakeup_modal_and_right_clicking_player_opens_context_menu() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let cfg = MapSettings::default();
        let beds = vec![MapBedPin {
            bed_id: 55,
            name: "Redwoods Outpost".into(),
            world: [0.0, 0.0, 100.0],
            cooldown_s: 0.0,
            is_sleeping_bag: false,
            allowed: true,
        }];
        let players = vec![LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 99,
            name: "Sam".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [80000.0, 0.0, 100.0],
            yaw_deg: 0.0,
            hp_pct: 90.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        }];
        let mut wps = Vec::new();
        let mut strokes = Vec::new();
        let extras = MapDrawExtras {
            beds: &beds,
            live_players: &players,
            server_policy: ServerPlayerVisibility::Tribe,
            is_admin: true,
            inspect_rt_res: 0,
            known_notes: &HashSet::new(),
            held: None,
            force_map_tile_tex: None,
        };

        // Render once so `last_viewport` is populated accurately.
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);

        // Left-click bed at (0, 0) -> UV (0.5, 0.5) -> center of viewport
        let bed_pt = uv_to_fullmap_screen(0.5, 0.5, ui.last_viewport);
        ui.handle_event(UiEvent::LeftDown { x: bed_pt[0], y: bed_pt[1], shift: false }, &snap, &atlas, &mut wps, &mut strokes, &beds, &players);
        assert!(ui.bed_modal.is_open());
        assert_eq!(ui.bed_modal.target.as_ref().unwrap().name, "Redwoods Outpost");
        ui.bed_modal.close();

        // Right-click Sam at (80000, 0) -> UV (0.6, 0.5) -> opens context menu instead of creating a pin
        let [pu, pv] = snap.gps.world_to_uv(80000.0, 0.0);
        let p_pt = uv_to_fullmap_screen(pu, pv, ui.last_viewport);
        ui.handle_event(UiEvent::RightDown { x: p_pt[0], y: p_pt[1] }, &snap, &atlas, &mut wps, &mut strokes, &beds, &players);
        assert!(ui.player_menu.open);
        assert_eq!(ui.player_menu.target.as_ref().unwrap().name, "Sam");
        assert!(wps.is_empty());
    }

    /// Held at an angle, the map is still used by what is seen: a click on a bed's mark on screen is
    /// a click on the bed, and the cursor is drawn where the mouse is.
    #[test]
    fn a_click_on_the_held_sheet_lands_on_the_bed_seen_there() {
        use ::ark_ui::paper_map::held::Held;
        let mut ui = MapUiState { full_open: true, interactive: true, ..Default::default() };
        let (snap, cfg, atlas) = (WorldHudSnapshot::default(), MapSettings::default(), crate::map::atlas::builtin_fallback_atlas("TheIsland"));
        let beds = [MapBedPin { bed_id: 1, name: "Base".into(), world: [220_000.0, -260_000.0, 100.0], cooldown_s: 0.0, is_sleeping_bag: false, allowed: true }];
        let flat = ui.sheet_rect([1920.0, 1080.0], &cfg);
        let held = Held::new([1920.0, 1080.0], flat, [[290.0, 120.0], [1630.0, 120.0], [1750.0, 1030.0], [170.0, 1030.0]], None, vec![]).unwrap();
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.cursor = held.to_paper(700.0, 300.0);
        let extras = MapDrawExtras { beds: &beds, held: Some(&held), ..Default::default() };
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        let Some(crate::hud::draw_cmd::DrawCmd::Triangle { tris, .. }) = list.cmds.last() else { panic!("the cursor is drawn last") };
        assert!((tris[1][0].x - 700.0).abs() < 1.5 && (tris[1][0].y - 300.0).abs() < 1.5, "{:?}", tris[1][0]);

        let [u, v] = snap.gps.world_to_uv(220_000.0, -260_000.0);
        let [x, y] = uv_to_fullmap_screen(u, v, ui.last_viewport);
        let seen = held.to_screen(x, y);
        assert!((seen[0] - x).hypot(seen[1] - y) > 5.0, "the held sheet is not where it was drawn");
        let mut ev = UiEvent::LeftDown { x: seen[0], y: seen[1], shift: false };
        let [ex, ey] = ev.position_mut().unwrap();
        [*ex, *ey] = held.to_paper(*ex, *ey);
        ui.handle_event(ev, &snap, &atlas, &mut Vec::new(), &mut Vec::new(), &beds, &[]);
        assert!(ui.bed_modal.is_open());
        ui.close_full_map();

        // Going down it is drawn, and takes no clicks.
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(list.cmds.len() > 20 && ui.hit_boxes.is_empty() && !ui.is_cursor_active());
        let mut away = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut away, &snap, &cfg, &atlas, &[], &[], &[], &[], &MapDrawExtras::default(), &|_| false);
        assert!(away.cmds.len() < list.cmds.len());
    }

    #[test]
    fn zoom_clamps_within_bounds_and_pan_stays_valid() {
        let mut ui = MapUiState::default();
        ui.zoom_fullmap(100.0);
        assert!((ui.zoom - 12.0).abs() < 1e-5);
        ui.pan_u = 2.0;
        ui.clamp_pan();
        assert!(ui.pan_u < 1.0);
        ui.zoom_fullmap(0.01);
        assert!((ui.zoom - 1.0).abs() < 1e-5);
        assert!((ui.pan_u - 0.5).abs() < 1e-5);
    }

    #[test]
    fn minimap_circle_vs_square_emits_correct_draw_cmds_and_clamps_circular_markers() {
        use crate::hud::draw_cmd::DrawCmd;

        let mut ui = MapUiState::default();
        assert!(!ui.minimap_unlocked, "minimap must start locked on launch");

        let snap = WorldHudSnapshot {
            lat: 50.0,
            lon: 50.0,
            biome_name: "Redwoods".into(),
            temp_c: Some(22.0),
            steam_id: 76561198000000001,
            tribe_id: 50001,
            ..Default::default()
        };
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras {
            force_map_tile_tex: Some(TextureRef::MapTile { native_res: 0x20000 }),
            ..Default::default()
        };

        // Place a waypoint right near the edge of the minimap (zoom = 3.0 -> uv_half = 0.1667).
        let (wx, wy) = snap.gps.uv_to_world(0.5 + 0.160, 0.5);
        let wps = vec![Waypoint {
            id: "wp_edge".into(),
            owner_steam_id: snap.steam_id,
            owner_name: "Jon".into(),
            tribe_id: snap.tribe_id,
            scope: ShareScope::Private,
            name: "Edge".into(),
            icon: WaypointIcon::Pin,
            color_hex: "FFB020".into(),
            world: [wx, wy, 0.0],
            show_3d: false,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        }];

        // Square mode: a square picture on ARK's note paper, and no edit words.
        let mut cfg = MapSettings::default();
        cfg.minimap.shape = MinimapShape::Square;
        let mut sq_list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut sq_list, &snap, &cfg, &atlas, &[], &wps, &[], &[], &extras, &|_| false);
        assert!(sq_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { circular: false, tex: TextureRef::MapTile { .. }, .. }
        )));
        assert!(sq_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::Triangle { tex: TextureRef::ArkUi { tex: ::ark_ui::tex::ArkUiTex::RockwellNote, .. }, .. }
        )));
        assert!(!sq_list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lock")));
        assert!(ui.hit_boxes.is_empty(), "locked minimap must be 100% click-through");

        // Circle mode: emits circular TexturedQuad + 64-seg circular compass ring + clamps the edge mark inside the rim.
        cfg.minimap.shape = MinimapShape::Circle;
        let mut ci_list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut ci_list, &snap, &cfg, &atlas, &[], &wps, &[], &[], &extras, &|_| false);
        assert!(ci_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::TexturedQuad { circular: true, tex: TextureRef::MapTile { .. }, .. }
        )));
        assert!(ci_list.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::Text { text, .. } if text.contains("50.0, 50.0") && text.contains("Redwoods")
        )));

        let [mx, my, msize, _] = ui.last_minimap_rect;
        let mcx = mx + msize * 0.5;
        let mcy = my + msize * 0.5;
        let radius = msize * 0.5;
        let marker = mark_at(&ci_list, 0xFFB020).expect("waypoint marker should be drawn on circular minimap");
        let dist = (marker[0] - mcx).hypot(marker[1] - mcy);
        assert!(dist <= radius - 8.9, "circular marker spilled past margin: {dist} > {}", radius - 9.0);
    }

    #[test]
    fn minimap_unlock_drag_move_resize_shape_toggle_and_lock_roundtrips_ini() {
        let mut ui = MapUiState::default();
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // Unlock minimap -> emits edit border, `SQUARE`/`CIRCLE` pill, `LOCK` pill, and resize grip.
        ui.unlock_minimap();
        assert!(ui.minimap_unlocked && ui.is_cursor_active());
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(ui.hit_boxes.iter().any(|b| b.id == HitId::MiniEditShape));
        assert!(ui.hit_boxes.iter().any(|b| b.id == HitId::MiniEditLock));

        // Click `SQUARE` corner pill -> switches to Circle and requests save.
        let shape_box = ui.hit_boxes.iter().find(|b| b.id == HitId::MiniEditShape).copied().unwrap();
        let acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: shape_box.x + 5.0, y: shape_box.y + 5.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.minimap.shape, MinimapShape::Circle);
        assert!(acts.contains(&UiAction::SaveMinimapSettings));

        // Drag minimap body to extreme top-left (-500, -500) -> clamped strictly to (margin, margin).
        let [mx, my, ms, _] = ui.last_minimap_rect;
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: mx + ms * 0.5, y: my + ms * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.dragging_minimap);
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: -500.0, y: -500.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((ui.last_minimap_rect[0] - cfg.minimap.margin_px).abs() < 1e-2);
        assert!((ui.last_minimap_rect[1] - cfg.minimap.margin_px).abs() < 1e-2);
        assert!((cfg.minimap.x_frac - 0.0).abs() < 1e-4 && (cfg.minimap.y_frac - 0.0).abs() < 1e-4);

        // Move to a mid-screen custom position and release drag.
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: 400.0 + ms * 0.5, y: 260.0 + ms * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        let up_acts = ui.handle_event_with_settings(
            UiEvent::LeftUp { x: 400.0 + ms * 0.5, y: 260.0 + ms * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.dragging_minimap);
        assert!(up_acts.contains(&UiAction::SaveMinimapSettings));

        // Re-render to refresh resize grip coordinates, then drag bottom-right corner past max (420px) and min (140px).
        let mut list2 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list2, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let [gx, gy, gw, gh] = ui.last_minimap_resize_hit;
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: gx + gw * 0.5, y: gy + gh * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.resizing_minimap);
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: gx + 500.0, y: gy + 500.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((cfg.minimap.size_px - MINIMAP_MAX_SIZE).abs() < 1e-3);
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: gx - 500.0, y: gy - 500.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((cfg.minimap.size_px - MINIMAP_MIN_SIZE).abs() < 1e-3);
        // Settle at +80px from 210px = 290px and release.
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: gx + gw * 0.5 + 80.0, y: gy + gh * 0.5 + 80.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        ui.handle_event_with_settings(
            UiEvent::LeftUp { x: gx + gw * 0.5 + 80.0, y: gy + gh * 0.5 + 80.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!((cfg.minimap.size_px - 290.0).abs() < 1e-2);

        // Re-render and click `LOCK` pill -> locks immediately and emits SaveMinimapSettings.
        let mut list3 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list3, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let lock_box = ui.hit_boxes.iter().find(|b| b.id == HitId::MiniEditLock).copied().unwrap();
        let lock_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: lock_box.x + 5.0, y: lock_box.y + 5.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.minimap_unlocked && !ui.is_cursor_active());
        assert!(lock_acts.contains(&UiAction::SaveMinimapSettings));

        // Persist to `ark-map-settings.ini` and prove round-trip of shape, size, x, y.
        let dir = std::env::temp_dir().join(format!("ark-minimap-lock-test-{}", std::process::id()));
        let ini_path = dir.join("ark-map-settings.ini");
        cfg.save_ini_to(&ini_path).unwrap();
        let reloaded = MapSettings::load_with_ini(&dir.join("none.json"), &ini_path);
        assert_eq!(reloaded.minimap.shape, MinimapShape::Circle);
        assert!((reloaded.minimap.size_px - 290.0).abs() < 0.1);
        assert!((reloaded.minimap.x_frac - cfg.minimap.x_frac).abs() < 1e-3);
        assert!((reloaded.minimap.y_frac - cfg.minimap.y_frac).abs() < 1e-3);
        let _ = std::fs::remove_dir_all(&dir);

        // Esc also locks an unlocked minimap, and Reset Minimap snaps back to top-right 210px.
        ui.unlock_minimap();
        assert!(ui.handle_escape());
        assert!(!ui.minimap_unlocked);
        let mut reset_acts = Vec::new();
        ui.apply_hit(HitId::SetMinimapReset, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut reset_acts);
        assert!((cfg.minimap.size_px - 210.0).abs() < 1e-3);
        assert!((cfg.minimap.x_frac - 1.0).abs() < 1e-5 && (cfg.minimap.y_frac - 0.0).abs() < 1e-5);
        assert!(reset_acts.contains(&UiAction::SaveMinimapSettings));
    }

    #[test]
    fn fullmap_and_minimap_toggle_region_labels_and_gps_grid_cleanly() {
        use crate::hud::draw_cmd::DrawCmd;

        let mut ui = MapUiState::default();
        ui.full_open = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot {
            map_name: "TheIsland".into(),
            lat: 63.0,
            lon: 40.5,
            ..Default::default()
        };
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();

        // Default full map: show_regions = true, show_grid = true -> emits Island regions + Lat/Lon + 10..90 ticks
        let mut list_on = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_on, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Whitesky Peak")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Redwood Forests")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lat")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lon")));
        assert!(list_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "50")));

        // Toggle both layers OFF on full map -> neither regions nor Lat/Lon grid ticks appear
        cfg.fullmap_layers.show_regions = false;
        cfg.fullmap_layers.show_grid = false;
        let mut list_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_off, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(!list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Whitesky Peak")));
        assert!(!list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lat")));
        assert!(!list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Lon")));

        // Minimap defaults show_regions = false; toggling ON displays local region around player
        ui.full_open = false;
        let mut mm_snap = snap.clone();
        let (rx, ry) = mm_snap.gps.lat_lon_to_world(63.0, 40.5);
        mm_snap.player_pos = [rx, ry, 100.0];
        let mut mm_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut mm_off, &mm_snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(!mm_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Redwood Forests")));

        cfg.minimap_layers.show_regions = true;
        let mut mm_on = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut mm_on, &mm_snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!(mm_on.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Redwood Forests")));
    }

    #[test]
    fn settings_and_spawns_drawers_do_not_shift_fullmap_viewport_or_toolbar() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();

        let mut list0 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list0, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        let vp_base = ui.last_viewport;
        let panel_base = ui.last_panel_rect;

        ui.settings_open = true;
        let mut list1 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list1, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!((ui.last_viewport.x - vp_base.x).abs() < 1e-3, "opening Settings shifted map X");
        assert!((ui.last_viewport.w - vp_base.w).abs() < 1e-3, "opening Settings changed map W");
        assert!((ui.last_panel_rect[0] - panel_base[0]).abs() < 1e-3, "opening Settings shifted toolbar X");

        ui.spawns_open = true;
        let mut list2 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list2, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
        assert!((ui.last_viewport.x - vp_base.x).abs() < 1e-3, "opening Spawns shifted map X");
        assert!((ui.last_viewport.w - vp_base.w).abs() < 1e-3, "opening Spawns changed map W");
        assert!(ui.last_spawns_rect[2] >= 200.0 && ui.last_spawns_rect[0] + ui.last_spawns_rect[2] <= vp_base.x);
    }

    #[test]
    fn modal_barrier_blocks_right_click_and_wheel_and_respects_layer_visibility() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let beds = vec![MapBedPin {
            bed_id: 12,
            name: "Hidden Bed".into(),
            world: [0.0, 0.0, 100.0],
            cooldown_s: 0.0,
            is_sleeping_bag: false,
            allowed: true,
        }];
        let extras = MapDrawExtras { beds: &beds, ..Default::default() };
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let center = uv_to_fullmap_screen(0.5, 0.5, ui.last_viewport);

        // Hide beds layer -> clicking center must NOT open the hidden bed modal!
        cfg.fullmap_layers.beds = false;
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: center[0], y: center[1], shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(!ui.bed_modal.is_open(), "hidden bed layer must not be pickable");

        // Open inspect panel -> RightDown, MiddleDown, Wheel outside panel must NOT bleed through!
        ui.inspect.open_for("123".into(), "Shane".into());
        let zoom_before = ui.zoom;
        let acts_r = ui.handle_event_with_settings(
            UiEvent::RightDown { x: center[0], y: center[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(wps.is_empty() && acts_r.is_empty(), "RightDown must not drop waypoints behind Inspect");
        let acts_m = ui.handle_event_with_settings(
            UiEvent::MiddleDown { x: center[0], y: center[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(acts_m.is_empty(), "MiddleDown must not queue pings behind Inspect");
        ui.handle_event_with_settings(
            UiEvent::Wheel { x: center[0], y: center[1], delta: 120 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!((ui.zoom - zoom_before).abs() < 1e-5, "Wheel must not zoom map behind Inspect");

        // Left-clicking outside Inspect closes Inspect cleanly and emits CloseInspect.
        let acts_close = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: 5.0, y: 5.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &beds,
            &[],
        );
        assert!(!ui.inspect.open);
        assert!(acts_close.contains(&UiAction::CloseInspect));
    }

    #[test]
    fn live_player_layer_filter_and_steam_friend_coloring() {
        let snap = WorldHudSnapshot { steam_id: 1, tribe_id: 50001, ..Default::default() };
        let tribe_mate = LivePlayerEntry {
            steam_id: 2,
            pid: 2,
            name: "Shane".into(),
            tribe: "Ours".into(),
            tribe_id: 50001,
            world: [0.0; 3],
            yaw_deg: 0.0,
            hp_pct: 100.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        };
        let steam_friend = LivePlayerEntry {
            steam_id: 3,
            pid: 3,
            name: "Buddy".into(),
            tribe: "Other".into(),
            tribe_id: 50002,
            is_tribe: false,
            ..tribe_mate.clone()
        };
        let stranger = LivePlayerEntry {
            steam_id: 4,
            pid: 4,
            name: "Bob".into(),
            tribe: "Other".into(),
            tribe_id: 50003,
            is_tribe: false,
            ..tribe_mate.clone()
        };
        let is_fr = |id: u64| id == 3;
        let all_on = LayerFilter::default_fullmap();
        assert_eq!(
            live_player_color_and_visible(&tribe_mate, &snap, ServerPlayerVisibility::All, all_on, &is_fr),
            Some(FRIEND_TRIBE_COLOR)
        );
        assert_eq!(
            live_player_color_and_visible(&steam_friend, &snap, ServerPlayerVisibility::All, all_on, &is_fr),
            Some(FRIEND_SKY_COLOR)
        );
        assert_eq!(
            live_player_color_and_visible(&stranger, &snap, ServerPlayerVisibility::All, all_on, &is_fr),
            Some(FRIEND_OTHER_COLOR)
        );

        // Turning off `players` hides non-tribe friends & strangers while keeping `tribe` visible.
        let mut tribe_only = all_on;
        tribe_only.players = false;
        assert!(live_player_color_and_visible(&tribe_mate, &snap, ServerPlayerVisibility::All, tribe_only, &is_fr).is_some());
        assert!(live_player_color_and_visible(&steam_friend, &snap, ServerPlayerVisibility::All, tribe_only, &is_fr).is_none());
        assert!(live_player_color_and_visible(&stranger, &snap, ServerPlayerVisibility::All, tribe_only, &is_fr).is_none());

        // Dead tribe friend with valid coordinates stays visible in muted stone instead of vanishing;
        // unspawned `(0,0,0)` dead entries and non-finite coordinates are skipped.
        let dead_valid = LivePlayerEntry {
            alive: false,
            world: [1200.0, -800.0, 150.0],
            ..tribe_mate.clone()
        };
        assert_eq!(
            live_player_color_and_visible(&dead_valid, &snap, ServerPlayerVisibility::Tribe, all_on, &is_fr),
            Some(FRIEND_DEAD_COLOR)
        );
        let dead_origin = LivePlayerEntry { alive: false, world: [0.0, 0.0, 0.0], ..tribe_mate.clone() };
        assert!(live_player_color_and_visible(&dead_origin, &snap, ServerPlayerVisibility::Tribe, all_on, &is_fr).is_none());
        let nan_pos = LivePlayerEntry { world: [f32::NAN, 0.0, 0.0], ..tribe_mate };
        assert!(live_player_color_and_visible(&nan_pos, &snap, ServerPlayerVisibility::Tribe, all_on, &is_fr).is_none());
    }

    #[test]
    fn turning_off_3d_friend_tags_never_hides_map_or_minimap_friends_or_blocks_right_click() {
        use crate::hud::draw_cmd::DrawCmd;
        use crate::hud::esp::ClientPlayerMode;

        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let players = vec![LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 99,
            name: "Shane".into(),
            tribe: "Ours".into(),
            tribe_id: 50001,
            world: [40_000.0, 0.0, 150.0],
            yaw_deg: 0.0,
            hp_pct: 100.0,
            alive: true,
            riding: true,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        }];
        let extras = MapDrawExtras {
            live_players: &players,
            server_policy: ServerPlayerVisibility::Tribe,
            ..Default::default()
        };
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // Click the 3D Friend Tags setting once: switches cleanly to MapOnly (NEVER Off!).
        let mut acts = Vec::new();
        ui.apply_hit(HitId::SetPlayerOverlayMode, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert_eq!(cfg.player_overlay_mode, ClientPlayerMode::MapOnly);

        // Full map and minimap STILL draw Shane, and right-clicking Shane still opens player menu!
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Shane")));

        let [pu, pv] = snap.gps.world_to_uv(40_000.0, 0.0);
        let pt = uv_to_fullmap_screen(pu, pv, ui.last_viewport);
        ui.handle_event_with_settings(
            UiEvent::RightDown { x: pt[0], y: pt[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &players,
        );
        assert!(ui.player_menu.open, "right-clicking a friend on full map must work when 3D ESP is Off");
        assert_eq!(ui.player_menu.target.as_ref().unwrap().name, "Shane");
        ui.player_menu.close();

        // Even with legacy `ClientPlayerMode::Off`, both full map and minimap keep friends visible,
        // and clicking toggles cleanly back to MapAndEsp!
        cfg.player_overlay_mode = ClientPlayerMode::Off;
        let mut list_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_off, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(list_off.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Shane")));
        ui.full_open = false;
        let mut mini_only = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut mini_only, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(mini_only.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Shane")));
        ui.apply_hit(HitId::SetPlayerOverlayMode, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert_eq!(cfg.player_overlay_mode, ClientPlayerMode::MapAndEsp);
    }

    #[test]
    fn condensed_glance_map_is_compact_and_non_interactive() {
        use crate::hud::draw_cmd::DrawCmd;

        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.glance_mode = true;
        ui.interactive = true; // Glance mode must still force cursor inactive!
        assert!(!ui.is_cursor_active(), "glance map must never capture cursor");
        assert!(!ui.wants_text_input());

        let cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);

        assert!(ui.last_viewport.h <= 1080.0 * 0.55, "glance map should be compact (~52% height)");
        assert!(ui.hit_boxes.is_empty(), "glance map must have zero toolbar hitboxes");
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Release M to close")));
        assert!(!list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Settings")));
    }

    #[test]
    fn admin_right_click_opens_map_menu_and_emits_maptp_xy() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.is_admin_session = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, is_admin: true, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras { is_admin: true, ..Default::default() };
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let center = uv_to_fullmap_screen(0.5, 0.5, ui.last_viewport);

        ui.handle_event_with_settings(
            UiEvent::RightDown { x: center[0], y: center[1] },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.map_menu.open, "admin right-click on empty map should open MapContextMenu");
        assert!(wps.is_empty());

        let mut list2 = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list2, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        let tp_row = ui
            .last_map_menu_hit
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|(_, a)| *a == MapContextAction::AdminTeleportHere)
            .map(|(r, _)| *r)
            .expect("AdminTeleportHere row must be present");

        let acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: tp_row.x + 10.0, y: tp_row.y + 8.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.map_menu.open);
        assert!(acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("maptp_xy "))));
        assert!(acts.contains(&UiAction::CloseFullMap));
    }

    #[test]
    fn right_click_on_tame_pin_offers_teleport_to_me_and_sends_tamesummon() {
        use crate::hud::draw_cmd::DrawCmd;
        use crate::map::tames::MapTame;
        use std::sync::Arc;
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut wps = Vec::new();
        let mut strokes = Vec::new();
        let (wx, wy) = snap.gps.uv_to_world(0.5, 0.5);
        let tames = vec![MapTame {
            id: (7u64 << 32) | 9,
            species_path: Arc::from(""),
            species_name: Arc::from("Raptor"),
            level: 150,
            flags: 1,
            world: [wx, wy, 0.0],
            name: "Blue".into(),
        }];

        // Hover the pin so the frame records it, then right-click it.
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &tames, &extras, &|_| false);
        let pin = uv_to_fullmap_screen(0.5, 0.5, ui.last_viewport);
        ui.handle_event_with_settings(UiEvent::MouseMove { x: pin[0], y: pin[1] }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &tames, &extras, &|_| false);
        ui.handle_event_with_settings(UiEvent::RightDown { x: pin[0] + 3.0, y: pin[1] - 2.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert!(ui.tame_menu.open, "right-click on a tame pin opens the tame menu");
        assert!(!ui.map_menu.open && wps.is_empty(), "and neither drops a waypoint nor opens the map menu");

        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &tames, &extras, &|_| false);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Teleport to me")));
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Blue - Lvl 150 Raptor")));
        let row = ui.last_tame_menu_hit.as_ref().unwrap().rows[0].0;
        let acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: row.x + 10.0, y: row.y + 8.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.tame_menu.open);
        assert!(acts.contains(&UiAction::SendWire("tamesummon 30064771081".into())), "{acts:?}");
        assert!(acts.contains(&UiAction::CloseFullMap));

        // Right-clicking empty map far from the pin still drops a waypoint for a non-admin.
        ui.full_open = true;
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &tames, &extras, &|_| false);
        ui.handle_event_with_settings(UiEvent::RightDown { x: pin[0] + 120.0, y: pin[1] }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert!(!ui.tame_menu.open);
        assert_eq!(wps.len(), 1);
    }

    #[test]
    fn multi_death_bags_render_and_dismiss_individually_and_creature_ping_labels_format() {
        use crate::hud::beacons::DeathWaypointState;

        let mut death = DeathWaypointState::default();
        let now = 1_700_000_000u64;
        death.on_death("bag_a".into(), [0.0, 0.0, 100.0], 10.0, 1, now + 840);
        death.on_death("bag_b".into(), [120_000.0, -80_000.0, 100.0], 20.0, 1, now + 45);
        let mut wps = death.as_waypoints_at(1, 50001, now);
        assert_eq!(wps.len(), 2);

        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.selected_wp_id = Some("bag_a".into());
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let extras = MapDrawExtras::default();
        let mut strokes = Vec::new();

        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);

        // Clicking 1-click Dismiss on bag_a removes ONLY bag_a and leaves bag_b intact!
        let dismiss_hb = ui
            .hit_boxes
            .iter()
            .find(|b| matches!(b.id, HitId::DismissDeathBag(_)))
            .copied()
            .expect("selected death bag should expose 1-click dismiss hitbox");
        let acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: dismiss_hb.x + 4.0, y: dismiss_hb.y + 4.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(acts.contains(&UiAction::DismissDeathWaypoint("bag_a".into())));
        assert_eq!(wps.len(), 1);
        assert_eq!(wps[0].id, "bag_b");

        // Creature ping label helper prefers creature species/level over plain sender name.
        let p = crate::pings::Ping {
            id: 7,
            pos: [0.0; 3],
            by: "Jon".into(),
            color_hex: "D9A441".into(),
            duration_s: 20.0,
        };
        assert_eq!(ping_map_label(&p, Some("Lv 145 Rex")), "Lv 145 Rex");
        assert_eq!(ping_map_label(&p, None), "Jon");
    }

    #[test]
    fn minimap_edge_pins_far_friend_and_respects_names_zoom_and_independent_layers() {
        use crate::hud::draw_cmd::DrawCmd;
        use crate::map::atlas::ResourceHotspot;

        let mut ui = MapUiState::default();
        let mut cfg = MapSettings::default();
        let snap = WorldHudSnapshot {
            steam_id: 76561198000000001,
            tribe_id: 50001,
            player_pos: [0.0, 0.0, 100.0], // UV (0.5, 0.5)
            ..Default::default()
        };
        // Shane (`Sismeel`) far across the island (outside 3x zoom crop!).
        let far_friend = LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 42,
            name: "Sismeel".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [300_000.0, -240_000.0, 100.0],
            yaw_deg: 90.0,
            hp_pct: 100.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        };
        let players = vec![far_friend];
        let mut atlas = builtin_fallback_atlas("TheIsland");
        atlas.loaded_from_server = true;
        atlas.resources[0].id = "rich_metal".into();
        atlas.resources[0].total_nodes = 1482;
        atlas.resources[0].hotspots = vec![ResourceHotspot { lat: 50.0, lon: 50.0, count: 25, radius_deg: 0.5, below: false, note: None }];

        let death_wp = Waypoint {
            id: "death_far".into(),
            owner_steam_id: snap.steam_id,
            owner_name: "You".into(),
            tribe_id: snap.tribe_id,
            scope: ShareScope::Private,
            name: "Death Bag".into(),
            icon: WaypointIcon::Skull,
            color_hex: "FF7979".into(),
            world: [-320_000.0, 280_000.0, 100.0],
            show_3d: true,
            show_minimap: true,
            display: WaypointDisplay::DEATH_DEFAULT,
            is_death: true,
        };
        let normal_wp = Waypoint {
            id: "wp_near".into(),
            owner_steam_id: snap.steam_id,
            owner_name: "You".into(),
            tribe_id: snap.tribe_id,
            scope: ShareScope::Private,
            name: "Base".into(),
            icon: WaypointIcon::Pin,
            color_hex: "FFB020".into(),
            world: [10_000.0, 0.0, 100.0],
            show_3d: false,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        let mut wps = vec![death_wp, normal_wp];
        let mut strokes = Vec::new();
        let extras = MapDrawExtras {
            live_players: &players,
            server_policy: ServerPlayerVisibility::Tribe,
            ..Default::default()
        };

        // 1. Default minimap (show_edge_pins=true, show_player_names=true):
        // Far friend `Sismeel` is rim-pinned with compact 6-char tag `"Sismee"`, and far death bag is rim-pinned too!
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Sismee")));
        assert!(mark_at(&list, 0xF1E6CC).is_some());

        // 2. Toggle Mini Names OFF -> name tag disappears while edge pin remains.
        let mut acts = Vec::new();
        ui.apply_hit(HitId::SetMinimapNamesToggle, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert!(!cfg.minimap.show_player_names);
        let mut list_no_names = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_no_names, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(!list_no_names.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Sismee")));

        // 3. Independent Death Bags vs Waypoints layer: turning waypoints OFF keeps death bag visible;
        // turning death_bags OFF hides death bag while keeping normal waypoint visible!
        cfg.minimap_layers.waypoints = false;
        cfg.minimap_layers.death_bags = true;
        let mut list_db_only = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_db_only, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &extras, &|_| false);
        assert!(mark_at(&list_db_only, 0xF1E6CC).is_some());
        assert!(!mark_at(&list_db_only, 0xFFB020).is_some());

        // 4. Independent Resources vs Spawns layer: with spawns=false and resources=true, active resource
        // hotspots render on minimap!
        cfg.minimap_layers.spawns = false;
        cfg.minimap_layers.resources = true;
        ui.active_resources.insert("rich_metal".into());
        let mut list_res_on = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_res_on, &snap, &cfg, &atlas, &[], &[], &[], &[], &MapDrawExtras::default(), &|_| false);
        cfg.minimap_layers.resources = false;
        let mut list_res_off = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_res_off, &snap, &cfg, &atlas, &[], &[], &[], &[], &MapDrawExtras::default(), &|_| false);
        assert!(list_res_on.cmds.len() > list_res_off.cmds.len(), "active resource hotspot should render independently of spawns layer");

        // 5. Minimap Zoom stepper + Customize Minimap Layers button.
        let zoom0 = cfg.minimap.zoom;
        ui.apply_hit(HitId::SetMinimapZoomPlus, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert!((cfg.minimap.zoom - (zoom0 + 0.5)).abs() < 1e-3);
        ui.apply_hit(HitId::SetMinimapZoomMinus, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert!((cfg.minimap.zoom - zoom0).abs() < 1e-3);
        ui.settings_tab = SettingsTab::Map;
        ui.apply_hit(HitId::SetOpenLayersTab, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut acts);
        assert_eq!(ui.settings_tab, SettingsTab::Layers);

        // 6. Settings Layers tab renders all 14 Mini + Full layer buttons cleanly.
        ui.full_open = true;
        ui.interactive = true;
        ui.settings_open = true;
        let mut list_layers = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list_layers, &snap, &cfg, &atlas, &[], &[], &[], &[], &MapDrawExtras::default(), &|_| false);
        let mini_btns = ui.hit_boxes.iter().filter(|b| matches!(b.id, HitId::SetLayerMini(_))).count();
        let full_btns = ui.hit_boxes.iter().filter(|b| matches!(b.id, HitId::SetLayerFull(_))).count();
        assert_eq!(mini_btns, 14);
        assert_eq!(full_btns, 14);
    }

    #[test]
    fn legacy_zero_steam64_strokes_support_undo_redo_clear_and_eraser() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_mode = true;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 1.0,
        };
        let snap = WorldHudSnapshot {
            steam_id: 76561198090749127,
            tribe_id: 100_001,
            ..Default::default()
        };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut cfg = MapSettings::default();
        let mut wps = Vec::new();
        let legacy_a = DrawStroke {
            id: "drw_49127_1".into(),
            owner_steam_id: 0,
            owner_name: "Jon".into(),
            tribe_id: 100_001,
            scope: ShareScope::Everyone,
            color_hex: "FFB020".into(),
            width_px: 3.0,
            points: vec![[2000, 2000], [8000, 2000]],
        };
        let legacy_b = DrawStroke {
            id: "drw_49127_2".into(),
            owner_steam_id: 0,
            owner_name: "Jon".into(),
            tribe_id: 100_001,
            scope: ShareScope::Everyone,
            color_hex: "3DA66B".into(),
            width_px: 3.0,
            points: vec![[2000, 5000], [8000, 5000]],
        };
        let rival_stroke = DrawStroke {
            id: "drw_99999_1".into(),
            owner_steam_id: 76561198000099999,
            owner_name: "Rival".into(),
            tribe_id: 200_002,
            scope: ShareScope::Everyone,
            color_hex: "D95848".into(),
            width_px: 3.0,
            points: vec![[2000, 8000], [8000, 8000]],
        };
        let mut strokes = vec![rival_stroke.clone(), legacy_a.clone(), legacy_b.clone()];

        // 1. Undo removes legacy_b (NOT rival), pushes onto redo_strokes, emits mapdraw_del!
        let mut undo_acts = Vec::new();
        ui.apply_hit(HitId::DrawUndo, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut undo_acts);
        assert_eq!(strokes.len(), 2);
        assert!(!strokes.iter().any(|s| s.id == "drw_49127_2"));
        assert_eq!(ui.redo_strokes.len(), 1);
        assert!(undo_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_2")));

        // 2. Redo restores legacy_b and re-syncs mapdraw!
        let mut redo_acts = Vec::new();
        ui.apply_hit(HitId::DrawRedo, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut redo_acts);
        assert_eq!(strokes.len(), 3);
        assert!(strokes.iter().any(|s| s.id == "drw_49127_2"));
        assert!(ui.redo_strokes.is_empty());
        assert!(redo_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw drw_49127_2|"))));

        // 3. Eraser hovers and erases legacy_a at midpoint UV (0.5, 0.2) -> screen (350, 200), pushing to redo_strokes!
        ui.draw_tool = DrawTool::Eraser;
        ui.handle_event_with_settings(
            UiEvent::MouseMove { x: 350.0, y: 200.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(ui.hovered_stroke_id.as_deref(), Some("drw_49127_1"));
        let erase_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: 350.0, y: 200.0, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        ui.handle_event_with_settings(
            UiEvent::LeftUp { x: 350.0, y: 200.0 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!strokes.iter().any(|s| s.id == "drw_49127_1"));
        assert_eq!(ui.redo_strokes.len(), 1);
        assert!(erase_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_1")));

        // 4. Ctrl+Y restores erased stroke, then Clear deletes BOTH legacy strokes while keeping rival's untouched!
        let ky_acts = ui.handle_event_with_settings(
            UiEvent::KeyRedo,
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(strokes.iter().any(|s| s.id == "drw_49127_1"));
        assert!(ky_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s.starts_with("mapdraw drw_49127_1|"))));

        let mut clear_acts = Vec::new();
        ui.apply_hit(HitId::DrawClear, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &mut clear_acts);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].id, "drw_99999_1");
        assert!(clear_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_1")));
        assert!(clear_acts.iter().any(|a| matches!(a, UiAction::SendWire(s) if s == "mapdraw_del drw_49127_2")));
        assert!(ui.toast.as_ref().is_some_and(|(m, _, _)| m == "Cleared 2 drawing(s)"));
    }

    #[test]
    fn line_tool_pen_full_length_and_right_drag_pan_in_draw_mode() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.draw_mode = true;
        ui.zoom = 2.0;
        ui.pan_u = 0.5;
        ui.pan_v = 0.5;
        ui.last_viewport = FullMapViewport {
            x: 100.0,
            y: 100.0,
            w: 500.0,
            h: 500.0,
            center_u: 0.5,
            center_v: 0.5,
            zoom: 2.0,
        };
        let snap = WorldHudSnapshot { steam_id: 76561198000000001, tribe_id: 50001, ..Default::default() };
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut cfg = MapSettings::default();
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // 1. Line tool commits a crisp 2-point straight stroke from start to end.
        ui.draw_tool = DrawTool::Line;
        ui.handle_event_with_settings(UiEvent::LeftDown { x: 150.0, y: 150.0, shift: false }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::MouseMove { x: 300.0, y: 250.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::MouseMove { x: 550.0, y: 450.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::LeftUp { x: 550.0, y: 450.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].points.len(), 2);

        // 2. Pen tool draws a long wavy curve (>150 sampled points) and preserves the tail without truncating!
        ui.draw_tool = DrawTool::Pen;
        ui.handle_event_with_settings(UiEvent::LeftDown { x: 120.0, y: 300.0, shift: false }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        for i in 1..=180 {
            let x = 120.0 + (i as f32) * 2.5;
            let y = 300.0 + ((i as f32) * 0.55).sin() * 40.0;
            ui.handle_event_with_settings(UiEvent::MouseMove { x, y }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        }
        let end_x = 120.0 + 180.0 * 2.5;
        let end_y = 300.0 + (180.0f32 * 0.55).sin() * 40.0;
        ui.handle_event_with_settings(UiEvent::LeftUp { x: end_x, y: end_y }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert_eq!(strokes.len(), 2);
        let pen_stroke = &strokes[1];
        assert!(pen_stroke.points.len() <= MAX_WIRE_DRAW_POINTS);
        let (exp_u, exp_v) = fullmap_screen_to_uv(end_x, end_y, ui.last_viewport).unwrap();
        let last = pen_stroke.points.last().unwrap();
        assert!((last[0] as f32 - exp_u * 10_000.0).abs() <= 5.0, "pen tail was truncated: {last:?}");
        assert!((last[1] as f32 - exp_v * 10_000.0).abs() <= 5.0, "pen tail was truncated: {last:?}");

        // 3. Right-drag in draw_mode pans cleanly without creating a stroke or waypoint!
        let pan_u_before = ui.pan_u;
        let pan_v_before = ui.pan_v;
        ui.handle_event_with_settings(UiEvent::RightDown { x: 350.0, y: 350.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert!(ui.right_dragging_pan);
        ui.handle_event_with_settings(UiEvent::MouseMove { x: 420.0, y: 390.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        ui.handle_event_with_settings(UiEvent::RightUp { x: 420.0, y: 390.0 }, &mut cfg, &snap, &atlas, &mut wps, &mut strokes, &[], &[]);
        assert!(!ui.right_dragging_pan);
        assert!(ui.pan_u < pan_u_before && ui.pan_v < pan_v_before, "right-drag should pan map");
        assert_eq!(strokes.len(), 2, "right-drag pan must not create a stroke");
        assert!(wps.is_empty(), "right-drag pan must not create a waypoint");

        // 4. Drawing toolbar fits cleanly inside a narrow map panel without clipping past its right edge!
        let mut narrow_list = DrawList::new(640.0, 480.0);
        ui.draw_to_list(&mut narrow_list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &MapDrawExtras::default(), &|_| false);
        let panel_right = ui.last_panel_rect[0] + ui.last_panel_rect[2];
        for hb in &ui.hit_boxes {
            if matches!(
                hb.id,
                HitId::DrawToolPen
                    | HitId::DrawToolLine
                    | HitId::DrawToolEraser
                    | HitId::DrawColor(_)
                    | HitId::DrawWidthMinus
                    | HitId::DrawWidthPlus
                    | HitId::DrawScope
                    | HitId::DrawUndo
                    | HitId::DrawRedo
                    | HitId::DrawClear
            ) {
                assert!(
                    hb.x + hb.w <= panel_right + 1.0,
                    "draw toolbar button {:?} overflowed panel right edge ({} > {panel_right})",
                    hb.id,
                    hb.x + hb.w
                );
            }
        }
    }

    #[test]
    fn fps_cap_slider_click_drag_release_presets_and_focus_cancel() {
        let mut ui = MapUiState::default();
        ui.full_open = true;
        ui.interactive = true;
        ui.settings_open = true;
        let snap = WorldHudSnapshot::default();
        let atlas = builtin_fallback_atlas("TheIsland");
        let mut cfg = MapSettings::default();
        let mut wps = Vec::new();
        let mut strokes = Vec::new();

        // Render Settings drawer at 1080p and verify slider + all 6 preset hit boxes exist cleanly.
        let mut list = DrawList::new(1920.0, 1080.0);
        ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &MapDrawExtras::default(), &|_| false);
        let [tx, ty, tw, th] = ui.last_fps_slider_rect;
        assert!(tw > 100.0 && th >= 16.0, "expected valid FPS slider track rect, got {:?}", ui.last_fps_slider_rect);
        let preset_hits: Vec<HitBox> = ui
            .hit_boxes
            .iter()
            .copied()
            .filter(|b| matches!(b.id, HitId::SetFpsPreset(_)))
            .collect();
        assert_eq!(preset_hits.len(), FPS_CAP_PRESETS.len());

        // 1. Clicking left edge of slider starts dragging, sets 30 FPS in-memory (no disk write yet),
        //    and does NOT pan the map.
        let pan_before = (ui.pan_u, ui.pan_v);
        let down_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: tx, y: ty + th * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(ui.dragging_fps_slider);
        assert!(!ui.dragging_pan);
        assert_eq!(cfg.fps_cap, Some(30));
        assert!(down_acts.contains(&UiAction::MinimapSettingsChanged));
        assert!(!down_acts.contains(&UiAction::SaveMinimapSettings));

        // 2. Dragging horizontally to exact fraction for 144 FPS updates live in-memory without saving disk.
        let x144 = tx + tw * fps_cap_to_slider_frac(Some(144));
        let move_acts = ui.handle_event_with_settings(
            UiEvent::MouseMove { x: x144, y: ty + th * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(144));
        assert!(move_acts.contains(&UiAction::MinimapSettingsChanged));
        assert!(!move_acts.contains(&UiAction::SaveMinimapSettings));
        assert_eq!((ui.pan_u, ui.pan_v), pan_before);

        // 3. Releasing mouse stops dragging and emits atomic disk save.
        let up_acts = ui.handle_event_with_settings(
            UiEvent::LeftUp { x: x144, y: ty + th * 0.5 },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.dragging_fps_slider);
        assert_eq!(cfg.fps_cap, Some(144));
        assert!(up_acts.contains(&UiAction::SaveMinimapSettings));

        // 4. Dragging to far right snaps cleanly to Unlimited (`Some(0)`).
        ui.handle_event_with_settings(
            UiEvent::LeftDown { x: tx + tw, y: ty + th * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(0));
        let cancel_acts = ui.handle_event_with_settings(
            UiEvent::CancelDrags,
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert!(!ui.dragging_fps_slider);
        assert!(cancel_acts.contains(&UiAction::SaveMinimapSettings));

        // 5. Clicking a preset button (`165`, then `Unl`) applies immediately and saves atomically.
        let hit_165 = preset_hits.iter().find(|b| b.id == HitId::SetFpsPreset(165)).unwrap();
        let p_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: hit_165.x + hit_165.w * 0.5, y: hit_165.y + hit_165.h * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(165));
        assert!(p_acts.contains(&UiAction::SaveMinimapSettings));

        let hit_unl = preset_hits.iter().find(|b| b.id == HitId::SetFpsPreset(0)).unwrap();
        let u_acts = ui.handle_event_with_settings(
            UiEvent::LeftDown { x: hit_unl.x + hit_unl.w * 0.5, y: hit_unl.y + hit_unl.h * 0.5, shift: false },
            &mut cfg,
            &snap,
            &atlas,
            &mut wps,
            &mut strokes,
            &[],
            &[],
        );
        assert_eq!(cfg.fps_cap, Some(0));
        assert!(u_acts.contains(&UiAction::SaveMinimapSettings));

        // 6. Verify Settings drawer fits cleanly inside 720p viewport without overlapping or clipping presets.
        let mut list_720 = DrawList::new(1280.0, 720.0);
        ui.draw_to_list(&mut list_720, &snap, &cfg, &atlas, &[], &wps, &strokes, &[], &MapDrawExtras::default(), &|_| false);
        assert!(ui.last_fps_slider_rect[2] > 100.0);
        let drawer_right = ui.last_panel_rect[0] + ui.last_panel_rect[2] + 4.0 + 244.0;
        for hb in &ui.hit_boxes {
            if matches!(hb.id, HitId::SetFpsSlider | HitId::SetFpsPreset(_)) {
                assert!(hb.x + hb.w <= drawer_right + 1.0, "FPS control {:?} overflowed drawer", hb.id);
            }
        }
    }

    #[test]
    fn what_is_under_ground_is_grey_and_a_note_the_player_has_is_faded() {
        use crate::map::atlas::ResourceHotspot;
        use ::ark_ui::paper_map::marks;
        let snap = WorldHudSnapshot::default();
        let mut atlas = builtin_fallback_atlas("TheIsland");
        // Flat ground at height 0 over the whole map.
        atlas.ground = Some(std::sync::Arc::new(ark_contracts::map_ground::Ground {
            origin: [-500_000.0, -500_000.0],
            step: [500_000.0, 500_000.0],
            cols: 3,
            heights: vec![0.0; 9],
            ..Default::default()
        }));
        let spot = |lat: f32, below: bool, note: Option<i32>| ResourceHotspot { lat, lon: 50.0, count: 1, radius_deg: 0.1, below, note };
        atlas.resources[0].id = "explorer_note".into();
        atlas.resources[0].hotspots = vec![spot(30.0, false, Some(1)), spot(50.0, false, Some(2)), spot(70.0, true, Some(3))];
        let known = HashSet::from([2]);
        let friend = |z: f32| LivePlayerEntry {
            steam_id: 5,
            pid: 5,
            name: "Shane".into(),
            tribe: String::new(),
            tribe_id: 50_001,
            world: [50_000.0, 0.0, z],
            yaw_deg: 0.0,
            hp_pct: 100.0,
            alive: true,
            riding: false,
            has_shoulder_pet: false,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        };
        let mut ui = MapUiState { full_open: true, active_resources: HashSet::from(["explorer_note".to_string()]), ..Default::default() };
        let mut cfg = MapSettings::default();
        cfg.minimap.enabled = false;
        let mut colours = |z: f32| {
            let players = [friend(z)];
            let extras = MapDrawExtras { known_notes: &known, live_players: &players, ..Default::default() };
            let mut list = DrawList::new(1920.0, 1080.0);
            ui.draw_to_list(&mut list, &snap, &cfg, &atlas, &[], &[], &[], &[], &extras, &|_| false);
            list.cmds
                .iter()
                .filter_map(|c| if let crate::hud::draw_cmd::DrawCmd::Triangle { tris, .. } = c { Some(tris.iter().flatten().map(|v| v.color)) } else { None })
                .flatten()
                .collect::<Vec<Color>>()
        };
        let has = |all: &[Color], want: Color| all.iter().any(|c| (c.r - want.r).abs() + (c.g - want.g).abs() + (c.b - want.b).abs() + (c.a - want.a).abs() < 0.01);
        let note = marks::color("explorer_note");
        let up = colours(100.0);
        assert!(has(&up, note), "a note not yet found");
        assert!(has(&up, marks::buried(note)), "a note under ground");
        assert!(up.iter().any(|c| (c.a - 0.42).abs() < 0.001), "a note the player has");
        assert!(has(&up, FRIEND_TRIBE_COLOR));
        let down = colours(-5_000.0);
        assert!(has(&down, marks::buried(FRIEND_TRIBE_COLOR)) && !has(&down, FRIEND_TRIBE_COLOR));
    }
