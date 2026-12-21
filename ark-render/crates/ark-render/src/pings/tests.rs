    use super::*;

    #[test]
    fn decodes_legacy_five_field_and_extended_seven_field_pings() {
        assert_eq!(
            decode("7|80000|-40000|100|Jon"),
            Some(Ping {
                id: 7,
                pos: [80000.0, -40000.0, 100.0],
                by: "Jon".into(),
                color_hex: "FFB020".into(),
                duration_s: 20.0,
            })
        );
        assert_eq!(
            decode("9|100|200|300|Sam|3da66b|45"),
            Some(Ping {
                id: 9,
                pos: [100.0, 200.0, 300.0],
                by: "Sam".into(),
                color_hex: "3DA66B".into(),
                duration_s: 45.0,
            })
        );
        assert!(decode("7|1|2").is_none());
        assert_eq!(encode_send_cmd([10.4, -20.6, 5.0], "#3DA66B", 30), "ping 10 -21 5 3da66b 30");
        assert_eq!(format_distance(48.2), "48 m");
        assert_eq!(format_distance(1420.0), "1.4 km");
    }

    #[test]
    fn raytrace_ignores_rider_and_mount_and_only_falls_back_on_sky_miss() {
        let ignores = collect_trace_ignore_actors(0x20000, 0x30000, 0x20000);
        assert_eq!(ignores, vec![0x20000, 0x30000]);
        assert!(collect_trace_ignore_actors(0, 0x10, 0).is_empty());

        let fwd = forward_from_rotator(0.0, 90.0);
        assert!(fwd[0].abs() < 1e-5 && (fwd[1] - 1.0).abs() < 1e-5 && fwd[2].abs() < 1e-5);
        let end = trace_end([10.0, 20.0, 30.0], 0.0, 0.0, 1000.0);
        assert!((end[0] - 1010.0).abs() < 1e-3 && (end[1] - 20.0).abs() < 1e-3);

        // Hit wins over player position; miss falls back to player position.
        assert_eq!(
            resolve_ping_position(Some([500.0, 600.0, 700.0]), Some([1.0, 2.0, 3.0])),
            Some(([500.0, 600.0, 700.0], true))
        );
        assert_eq!(
            resolve_ping_position(None, Some([1.0, 2.0, 3.0])),
            Some(([1.0, 2.0, 3.0], false))
        );
    }

    #[test]
    fn gate_allows_riding_and_blocks_open_ui_only() {
        let riding_ok = PingGateState {
            enabled: true,
            pawn_present: true,
            ..Default::default()
        };
        assert_eq!(is_ping_blocked(riding_ok), None);
        assert!(is_ping_blocked(PingGateState { opened_inventory: true, ..riding_ok }).is_some());
        // DEAD-END: AShooterHUD::bChatVisible is true whenever the chat box shows history, not only while typing;
        // gating on it dropped every middle-mouse ping live (Dec 13). Typing is caught by ui_consuming_input.
        assert!(is_ping_blocked(PingGateState { map_interactive_open: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { radial_selector: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { ui_consuming_input: true, ..riding_ok }).is_some());
    }

    #[test]
    fn ping_draw_emits_no_circle_glow_bloom_command() {
        use crate::hud::ark_ui::ArkUiTex;
        use crate::hud::draw_cmd::{DrawCmd, DrawList};

        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        let ping = ActivePing {
            ping: Ping {
                id: 1,
                pos: [0.0, 0.0, 500.0],
                by: "Jon".into(),
                color_hex: "FFB020".into(),
                duration_s: 20.0,
            },
            age_s: 1.0,
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let cfg = crate::map::settings::PingSettings::default();
        let drawn = draw_pings_to_list(&mut list, &[ping], &vp, Some([0.0, 0.0, 0.0]), &cfg);
        assert_eq!(drawn.len(), 1);
        assert!(!list.cmds.is_empty(), "ping should draw marker + label");
        for cmd in &list.cmds {
            match cmd {
                DrawCmd::TexturedQuad { tex, .. }
                | DrawCmd::NineSlice { tex, .. }
                | DrawCmd::Triangle { tex, .. } => {
                    assert_ne!(
                        tex.ark_tex(),
                        Some(ArkUiTex::CircleGlow),
                        "CircleGlow bloom texture must never be emitted for pings"
                    );
                }
                _ => {}
            }
        }
    }

    #[test]
    fn projection_clamps_near_plane_and_behind_camera_without_blowup() {
        // Simple perspective-like VP matrix: cx = x, cy = y, cw = z.
        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        // Center point in front of camera (z = 100) -> exact screen center.
        let on = project_world_point([0.0, 0.0, 100.0], &vp, 1920.0, 1080.0, 40.0).unwrap();
        assert_eq!(on, ProjectedPing::OnScreen { x: 960.0, y: 540.0 });

        // Grazing near-plane point (z = 0.005, x = 500) -> previously exploded to +155,000 px!
        let grazing = project_world_point([500.0, 0.0, 0.005], &vp, 1920.0, 1080.0, 40.0).unwrap();
        match grazing {
            ProjectedPing::OffScreenEdge { x, y, .. } => {
                assert!((40.0..=1880.0).contains(&x), "x={x} must clamp inside viewport");
                assert!((40.0..=1040.0).contains(&y), "y={y} must clamp inside viewport");
            }
            other => panic!("expected clamped edge, got {other:?}"),
        }

        // Behind-camera point to the right (x = +100, z = -50) -> clamps to left/right edge without NaN.
        let behind = project_world_point([100.0, 0.0, -50.0], &vp, 1920.0, 1080.0, 40.0).unwrap();
        match behind {
            ProjectedPing::OffScreenEdge { x, y, angle_rad } => {
                assert!((40.0..=1880.0).contains(&x));
                assert!((40.0..=1040.0).contains(&y));
                assert!(angle_rad.is_finite());
            }
            other => panic!("expected OffScreenEdge for behind-camera point, got {other:?}"),
        }
    }

    #[test]
    fn creature_ping_wire_codec_species_clean_and_live_follow_override() {
        // Backward-compatible plain ground ping still decodes with `creature: None`.
        let ground = decode_full("5|100|200|300|Jon|ffb020|20|76561198000000001|default").unwrap();
        assert_eq!(ground.ping.id, 5);
        assert!(ground.creature.is_none());

        // Creature ping decodes DinoID1/DinoID2, label, and status cleanly (including legacy `wild`).
        let wild_wire = "12|8400|-2100|310|Jon|f2b84b|25|76561198000000001|creature|dino=111222:333444|Lv 145 Rex|hostile";
        let decoded = decode_full(wild_wire).unwrap();
        assert_eq!(decoded.ping.id, 12);
        assert_eq!(decoded.ping.pos, [8400.0, -2100.0, 310.0]);
        assert_eq!(
            decoded.creature,
            Some(CreatureTag {
                dino_id1: 111222,
                dino_id2: 333444,
                label: "Lv 145 Rex".into(),
                kind: CreatureKind::Hostile,
                sex: DinoSex::None,
                cur_torpor: 0.0,
                max_torpor: 0.0,
                tameable: true,
            })
        );

        // Client -> server command encoding preserves spaces and strips unsafe delimiters.
        let cmd = encode_creature_send_cmd(
            [8400.4, -2100.6, 310.0],
            CreatureKind::Alpha.accent_hex(),
            25,
            111222,
            333444,
            CreatureKind::Alpha,
            150,
            "Alpha: Rex|\"bad",
        );
        assert_eq!(cmd, "ping 8400 -2101 310 ff7a26 25 dino=111222:333444:alpha:150:Alpha  Rexbad");

        // Species cleanup & legacy classification wrapper.
        assert_eq!(clean_species_name("Rex_Character_BP_C"), "Rex");
        assert_eq!(clean_species_name("MegaRaptor_Character_BP_C"), "Alpha Raptor");
        assert_eq!(clean_species_name("Direbear_Character_BP_C"), "Direbear");
        assert_eq!(classify_creature_kind(0, "Trike", "Trike_Character_BP_C"), CreatureKind::Passive);
        assert_eq!(classify_creature_kind(50_001, "Rex", "Rex_Character_BP_C"), CreatureKind::Tamed);
        assert_eq!(classify_creature_kind(0, "Alpha Raptor", "MegaRaptor_Character_BP_C"), CreatureKind::Alpha);
        assert_eq!(format_creature_display("Fluffy", "Rex", "Rex", "Rex_Character_BP_C"), "Fluffy (Rex)");
        assert_eq!(format_creature_display("", "Pteranodon", "Ptero", "Ptero_Character_BP_C"), "Pteranodon");

        // Live actor position follow override moves ping cleanly and rejects NaN.
        let mut live_ping = decoded.ping.clone();
        assert!(apply_live_creature_position(&mut live_ping, Some([9100.0, -1800.0, 420.0])));
        assert_eq!(live_ping.pos, [9100.0, -1800.0, 420.0]);
        assert!(!apply_live_creature_position(&mut live_ping, Some([f32::NAN, 0.0, 0.0])));
        assert_eq!(live_ping.pos, [9100.0, -1800.0, 420.0]);
    }

    #[test]
    fn all_seven_dino_statuses_classify_color_stencil_and_wire_roundtrip() {
        // 1. Tribe tame -> green (#48D67C)
        let tribe = classify_creature_status(DinoStatusInput {
            targeting_team: 1_000_042,
            local_tribe_id: 1_000_042,
            descriptive: "Rex",
            class_name: "Rex_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(tribe, CreatureKind::Tamed);
        assert_eq!(tribe.accent_hex(), "48D67C");
        assert_eq!(tribe.stencil_value() & 0x07, 1);

        // 2. Ally tame -> sky cyan (#46C8F5)
        let ally = classify_creature_status(DinoStatusInput {
            targeting_team: 1_000_099,
            local_tribe_id: 1_000_042,
            is_allied: true,
            descriptive: "Giganotosaurus",
            class_name: "Gigant_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(ally, CreatureKind::Ally);
        assert_eq!(ally.accent_hex(), "46C8F5");
        assert_eq!(ally.stencil_value() & 0x07, 5);

        // 3. Enemy tame -> hot magenta/red (#F04E5A)
        let enemy = classify_creature_status(DinoStatusInput {
            targeting_team: 1_000_777,
            local_tribe_id: 1_000_042,
            is_allied: false,
            descriptive: "Wyvern",
            class_name: "Wyvern_Character_BP_Fire_C",
            ..Default::default()
        });
        assert_eq!(enemy, CreatureKind::Enemy);
        assert_eq!(enemy.accent_hex(), "F04E5A");
        assert_eq!(enemy.stencil_value() & 0x07, 4);

        // 4. Unconscious / knocked out -> violet/purple (#B56BFF)
        let ko = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_sleeping: true,
            torpor_ratio: 0.85,
            is_carnivore: true,
            descriptive: "Rex",
            class_name: "Rex_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(ko, CreatureKind::Unconscious);
        assert_eq!(ko.accent_hex(), "B56BFF");
        assert_eq!(ko.stencil_value() & 0x07, 2);

        // 5. Wild Alpha / Boss -> fiery orange (#FF7A26)
        let alpha = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: true,
            descriptive: "Alpha Raptor",
            class_name: "MegaRaptor_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(alpha, CreatureKind::Alpha);
        assert_eq!(alpha.accent_hex(), "FF7A26");
        let boss = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_boss: true,
            descriptive: "Broodmother Lysrix",
            class_name: "SpiderL_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(boss, CreatureKind::Alpha);

        // 6. Wild Hostile / Carnivore (or aggroed herbivore) -> crimson red (#E84D4D)
        let hostile = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: true,
            descriptive: "Raptor",
            class_name: "Raptor_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(hostile, CreatureKind::Hostile);
        assert_eq!(hostile.accent_hex(), "E84D4D");
        let aggro_trike = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: false,
            is_aggroed: true,
            descriptive: "Trike",
            class_name: "Trike_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(aggro_trike, CreatureKind::Hostile);

        // 7. Wild Passive / Herbivore -> warm gold/amber (#F2B84B)
        let passive = classify_creature_status(DinoStatusInput {
            targeting_team: 0,
            is_carnivore: false,
            descriptive: "Trike",
            class_name: "Trike_Character_BP_C",
            ..Default::default()
        });
        assert_eq!(passive, CreatureKind::Passive);
        assert_eq!(passive.accent_hex(), "F2B84B");
        assert_eq!(passive.stencil_value() & 0x07, 3);

        // Full wire round-trip for every status (both bare and `status=` prefixed).
        for kind in [
            CreatureKind::Tamed,
            CreatureKind::Ally,
            CreatureKind::Enemy,
            CreatureKind::Unconscious,
            CreatureKind::Alpha,
            CreatureKind::Hostile,
            CreatureKind::Passive,
        ] {
            let wire = format!(
                "99|1000|2000|300|Jon|{}|25|76561198000000001|creature|dino=11:22|Lv 120 Dino|{}",
                kind.accent_hex().to_ascii_lowercase(),
                kind.wire()
            );
            let dp = decode_full(&wire).expect("decode status ping");
            assert_eq!(dp.creature.as_ref().unwrap().kind, kind);
            assert_eq!(CreatureKind::parse(&format!("status={}", kind.wire())), kind);
        }
        // Legacy `wild` wire tag maps cleanly to Passive.
        assert_eq!(CreatureKind::parse("wild"), CreatureKind::Passive);
    }

    #[test]
    fn crosshair_ray_vs_capsule_picks_tiny_dodos_flyers_and_respects_occlusion() {
        let origin = [0.0, 0.0, 100.0];
        let dir = [1.0, 0.0, 0.0]; // aiming straight +X

        // Tiny Dodo 25 m ahead slightly off-center (within 1.8° cone) -> picked!
        let tiny_dodo = DinoRayCandidate {
            index: 0,
            center: [2500.0, 55.0, 95.0],
            bounds: CreatureBounds { radius_uu: 30.0, half_height_uu: 35.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 5000.0, &[tiny_dodo], CROSSHAIR_CONE_DEG),
            Some(0)
        );

        // Dino hidden behind a cliff/ground hit at 15 m (dino is at 30 m) -> rejected!
        let behind_cliff = DinoRayCandidate {
            index: 1,
            center: [3000.0, 0.0, 100.0],
            bounds: CreatureBounds { radius_uu: 120.0, half_height_uu: 150.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 1500.0, &[behind_cliff], CROSSHAIR_CONE_DEG),
            None
        );

        // Dino standing right on ground where terrain trace hit 60 cm behind its center -> still picked!
        assert_eq!(
            pick_crosshair_dino(origin, dir, 2940.0, &[behind_cliff], CROSSHAIR_CONE_DEG),
            Some(1)
        );

        // Closer dino directly on crosshair beats farther dino behind it.
        let near_ptero = DinoRayCandidate {
            index: 2,
            center: [1200.0, 10.0, 110.0],
            bounds: CreatureBounds { radius_uu: 65.0, half_height_uu: 70.0 },
        };
        let far_rex = DinoRayCandidate {
            index: 3,
            center: [4500.0, 0.0, 100.0],
            bounds: CreatureBounds { radius_uu: 180.0, half_height_uu: 240.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 10_000.0, &[far_rex, near_ptero], CROSSHAIR_CONE_DEG),
            Some(2)
        );

        // Dino way off to the side (> 1.8° cone) -> rejected so ground ping wins!
        let far_side = DinoRayCandidate {
            index: 4,
            center: [2000.0, 600.0, 100.0],
            bounds: CreatureBounds { radius_uu: 80.0, half_height_uu: 100.0 },
        };
        assert_eq!(
            pick_crosshair_dino(origin, dir, 10_000.0, &[far_side], CROSSHAIR_CONE_DEG),
            None
        );
    }

    #[test]
    fn creature_corner_brackets_clamp_bounds_and_emit_zero_solid_boxes_or_circle_glow() {
        use crate::hud::ark_ui::ArkUiTex;
        use crate::hud::draw_cmd::{DrawCmd, DrawList};

        // Pinhole VP: +X forward, +Y right, +Z up (same convention as UE4 / beacons::tests::mock_vp).
        let f = 1.0f32;
        let fy = 16.0 / 9.0;
        let vp = [
            [0.0, 0.0, 0.0, 1.0],
            [f, 0.0, 0.0, 0.0],
            [0.0, fy, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];

        // Very close giant dino -> clamped strictly to <= BRACKET_MAX_PX (140 px).
        let huge = project_creature_bracket(
            [150.0, 0.0, 0.0],
            CreatureBounds { radius_uu: 400.0, half_height_uu: 500.0 },
            &vp,
            1920.0,
            1080.0,
        )
        .unwrap();
        assert!(huge.half_w * 2.0 <= BRACKET_MAX_PX + 1e-3);
        assert!(huge.half_h * 2.0 <= BRACKET_MAX_PX + 1e-3);
        assert!(huge.half_w * 2.0 >= BRACKET_MIN_PX - 1e-3);
        assert!(huge.half_h * 2.0 >= BRACKET_MIN_PX - 1e-3);

        // Very far tiny dino -> clamped strictly to >= BRACKET_MIN_PX (22 px).
        let tiny = project_creature_bracket(
            [80_000.0, 0.0, 0.0],
            CreatureBounds { radius_uu: 30.0, half_height_uu: 30.0 },
            &vp,
            1920.0,
            1080.0,
        )
        .unwrap();
        assert!((tiny.half_w * 2.0 - BRACKET_MIN_PX).abs() < 1e-3);
        assert!((tiny.half_h * 2.0 - BRACKET_MIN_PX).abs() < 1e-3);

        // Rendering a creature ping emits crisp corner bracket lines + chevron + side taming card
        // positioned strictly outside the dino's corner brackets, and ZERO CircleGlow textures!
        let rp = RenderPing {
            active: ActivePing {
                ping: Ping {
                    id: 42,
                    pos: [8000.0, 200.0, 100.0],
                    by: "Jon".into(),
                    color_hex: "E84D4D".into(),
                    duration_s: 25.0,
                },
                age_s: 1.0,
            },
            creature: Some(CreatureTag {
                dino_id1: 10,
                dino_id2: 20,
                label: "Lv 145 Rex".into(),
                kind: CreatureKind::Hostile,
                sex: DinoSex::Female,
                cur_torpor: 315.0,
                max_torpor: 14_560.0,
                tameable: true,
            }),
            bounds: CreatureBounds { radius_uu: 180.0, half_height_uu: 220.0 },
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let cfg = crate::map::settings::PingSettings::default();
        let bracket = project_creature_bracket(rp.active.ping.pos, rp.bounds, &vp, 1920.0, 1080.0).unwrap();
        let drawn = draw_render_pings_to_list(&mut list, &[rp], &vp, Some([0.0, 0.0, 0.0]), &cfg);
        assert_eq!(drawn.len(), 1);
        let line_count = list.cmds.iter().filter(|c| matches!(c, DrawCmd::Line { .. })).count();
        assert_eq!(line_count, 16, "4 corner brackets = 8 shadow lines + 8 crisp accent lines");
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Rex  Lv 145")),
            "creature title must be drawn in taming card"
        );
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "F")),
            "female sex badge must be drawn"
        );
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("Bow 159") && text.contains("Xbow 91") && text.contains("Dart 65"))),
            "live remaining tranq shots must be drawn in taming card"
        );
        for cmd in &list.cmds {
            if let DrawCmd::Rect { x, y, w, h, .. } = cmd {
                let outside_right = *x >= bracket.cx + bracket.half_w;
                let outside_above = *y + *h <= bracket.cy - bracket.half_h;
                assert!(
                    outside_right || outside_above,
                    "taming card rect ({x},{y},{w}x{h}) must NEVER overlap dino bracket"
                );
            }
            if let DrawCmd::TexturedQuad { tex, .. } | DrawCmd::NineSlice { tex, .. } | DrawCmd::Triangle { tex, .. } = cmd {
                assert_ne!(tex.ark_tex(), Some(ArkUiTex::CircleGlow), "CircleGlow must NEVER be emitted");
            }
        }
    }

    #[test]
    fn tranq_shots_math_live_countdown_and_wire_gender_tameable_roundtrip() {
        // Exact Dododex / 100% weapon torpor math: Bow=90, Xbow=157.5, Dart=221.
        // Full 1800 torpor: 1800/90=20, 1800/157.5=11.428->12, 1800/221=8.144->9.
        assert_eq!(compute_tranq_shots(0.0, 1800.0), TranqShots { bow: 20, xbow: 12, dart: 9 });

        // Partially tranqed live countdown (1000 / 1800 -> 800 remaining):
        // 800/90=8.88->9, 800/157.5=5.079->6, 800/221=3.619->4.
        assert_eq!(compute_tranq_shots(1000.0, 1800.0), TranqShots { bow: 9, xbow: 6, dart: 4 });

        // Tiny sliver remaining (0.5 torpor) -> always at least 1 shot.
        assert_eq!(compute_tranq_shots(1799.5, 1800.0), TranqShots { bow: 1, xbow: 1, dart: 1 });

        // Zero or negative remaining (already at max torpor or invalid inputs) -> 0 shots.
        assert_eq!(compute_tranq_shots(1800.0, 1800.0), TranqShots { bow: 0, xbow: 0, dart: 0 });
        assert_eq!(compute_tranq_shots(2200.0, 1800.0), TranqShots { bow: 0, xbow: 0, dart: 0 });
        assert_eq!(compute_tranq_shots(0.0, 0.0), TranqShots { bow: 0, xbow: 0, dart: 0 });
        assert_eq!(compute_tranq_shots(f32::NAN, 1800.0), TranqShots { bow: 20, xbow: 12, dart: 9 });
        assert_eq!(compute_tranq_shots(0.0, f32::NAN), TranqShots { bow: 0, xbow: 0, dart: 0 });

        // Gender classification respects bUsesGender (genderless Wyvern/Reaper -> DinoSex::None).
        assert_eq!(classify_dino_sex(false, true), DinoSex::None);
        assert_eq!(classify_dino_sex(false, false), DinoSex::None);
        assert_eq!(classify_dino_sex(true, false), DinoSex::Male);
        assert_eq!(classify_dino_sex(true, true), DinoSex::Female);

        // Knockout tameability excludes Alphas, Bosses, force-disabled, and passive-only tames.
        assert!(is_dino_knockout_tameable(true, false, false, false, CreatureKind::Hostile));
        assert!(!is_dino_knockout_tameable(true, false, false, true, CreatureKind::Hostile));
        assert!(!is_dino_knockout_tameable(true, false, false, false, CreatureKind::Alpha));
        assert!(!is_dino_knockout_tameable(false, false, false, false, CreatureKind::Passive));
        assert!(!is_dino_knockout_tameable(true, true, false, false, CreatureKind::Passive));
        assert!(!is_dino_knockout_tameable(true, false, true, false, CreatureKind::Passive));

        // Extended client -> server command and server -> client wire decoding round-trip cleanly.
        let cmd = encode_creature_send_cmd_with_taming(
            [1000.0, -2000.0, 300.0],
            CreatureKind::Hostile.accent_hex(),
            20,
            111,
            222,
            CreatureKind::Hostile,
            150,
            "Rex",
            DinoSex::Male,
            15_120.4,
            true,
        );
        assert_eq!(cmd, "ping 1000 -2000 300 e84d4d 20 dino=111:222:hostile:150:Rex:M:15120:1");

        let wire = "77|1000|-2000|300|Shane|e84d4d|20|76561198000000002|creature|dino=111:222|Lv 150 Rex|hostile|M|15120|1";
        let dp = decode_full(wire).expect("decode extended creature ping");
        let tag = dp.creature.expect("creature tag");
        assert_eq!(tag.sex, DinoSex::Male);
        assert_eq!(tag.max_torpor, 15_120.0);
        assert!(tag.tameable);

        // Genderless Alpha wire round-trip omits bogus gender & marks untameable.
        let alpha_wire = "78|1000|-2000|300|Shane|ff7a26|20|76561198000000002|creature|dino=333:444|Lv 120 Alpha Rex|alpha|-|0|0";
        let alpha_tag = decode_full(alpha_wire).unwrap().creature.unwrap();
        assert_eq!(alpha_tag.sex, DinoSex::None);
        assert_eq!(alpha_tag.max_torpor, 0.0);
        assert!(!alpha_tag.tameable);

        // Layout shifts card neatly above bracket when near the right viewport edge.
        let near_right = CreatureBracket { cx: 1860.0, cy: 500.0, half_w: 30.0, half_h: 40.0 };
        let (ax, ay) = layout_taming_card(near_right, 220.0, 44.0, 1920.0, 1080.0);
        assert!(ax + 220.0 <= 1908.5);
        assert!(ay + 44.0 <= near_right.cy - near_right.half_h);
    }

    #[test]
    fn multi_ping_draw_logs_each_ping_exactly_once_and_bounds_seen_ring() {
        let mut seen = Vec::new();
        let mut logged = 0usize;
        // Two simultaneous active pings rendered across 100 frames must log exactly once each (2 total, not 200!).
        for _frame in 0..100 {
            if mark_ping_logged_once(&mut seen, 10) {
                logged += 1;
            }
            if mark_ping_logged_once(&mut seen, 11) {
                logged += 1;
            }
        }
        assert_eq!(logged, 2);
        assert_eq!(seen, vec![10, 11]);

        // Ring stays bounded at MAX_LOGGED_DRAWN_IDS (64) and evicts oldest IDs cleanly.
        let mut ring = Vec::new();
        for id in 0..80u64 {
            assert!(mark_ping_logged_once(&mut ring, id));
        }
        assert_eq!(ring.len(), MAX_LOGGED_DRAWN_IDS);
        assert!(!mark_ping_logged_once(&mut ring, 79));
        assert!(!ring.contains(&0));
        assert!(ring.contains(&79));
    }

    #[test]
    fn one_middle_click_is_one_waypoint_and_the_wheel_ping_slice_pings() {
        assert_eq!(key_action(true, false, true), Some(KeyAction::Waypoint), "no second click needed");
        assert_eq!(key_action(false, true, true), Some(KeyAction::Ping));
        assert_eq!(key_action(false, false, true), None);
        assert_eq!(key_action(true, true, false), None, "pings off: the key does nothing");
    }
