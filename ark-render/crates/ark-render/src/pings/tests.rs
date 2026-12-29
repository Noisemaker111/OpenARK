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
        let ignores = collect_trace_ignore_list(&[0x20000, 0x30000, 0x20000]);
        assert_eq!(ignores, vec![0x20000, 0x30000]);
        assert!(collect_trace_ignore_list(&[0, 0x10, 0]).is_empty());
        // Passenger riding a multi-seat / platform-saddle dino + shoulder pet: all ignored and deduped.
        let passenger_ignores = collect_trace_ignore_list(&[0x30000, 0x30000, 0, 0x40000, 0x50000, 0x60000]);
        assert_eq!(passenger_ignores, vec![0x30000, 0x40000, 0x50000, 0x60000]);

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
    fn gate_blocks_ui_overlays_placing_aiming_spectating_and_game_bindings() {
        let world_ok = PingGateState {
            enabled: true,
            pawn_present: true,
            ..Default::default()
        };
        assert_eq!(is_ping_blocked(world_ok), None);
        assert!(is_ping_blocked(PingGateState { opened_inventory: true, ..world_ok }).is_some());
        // DEAD-END: AShooterHUD::bChatVisible is true whenever the chat box shows history, not only while typing;
        // gating on it dropped every middle-mouse ping live (Dec 13). Typing is caught by ui_consuming_input / chat_open.
        assert!(is_ping_blocked(PingGateState { map_interactive_open: true, ..world_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { radial_selector: true, ..world_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { ui_consuming_input: true, ..world_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { chat_open: true, ..world_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { phone_open: true, ..world_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { placing_structure: true, ..world_ok }).is_some());
        // Aiming/scoped (spyglass, scope, drawn bow/crossbow) allows pings just like on foot!
        assert_eq!(is_ping_blocked(PingGateState { aiming_or_scoped: true, ..world_ok }), None);
        assert!(is_ping_blocked(PingGateState { spectating: true, ..world_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { key_claimed_by_game: true, ..world_ok }).is_some());

        // Hold-R ammo wheel still works while aiming/scoped or riding, while blocking UI/placing/spectating.
        assert_eq!(is_ammo_wheel_blocked(PingGateState { aiming_or_scoped: true, ..world_ok }), None);
        assert_eq!(is_ammo_wheel_blocked(PingGateState { key_claimed_by_game: true, ..world_ok }), None);
        assert!(is_ammo_wheel_blocked(PingGateState { placing_structure: true, ..world_ok }).is_some());
        assert!(is_ammo_wheel_blocked(PingGateState { chat_open: true, ..world_ok }).is_some());
        assert!(is_ammo_wheel_blocked(PingGateState { opened_inventory: true, ..world_ok }).is_some());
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
                tame_method: TameMethod::Knockout,
                cur_health: 0.0,
                max_health: 0.0,
                capture: None,
                class_name: String::new(),
                is_carnivore: true,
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
                tame_method: TameMethod::Knockout,
                cur_health: 1100.0,
                max_health: 1100.0,
                capture: None,
                class_name: "Rex_Character_BP_C".into(),
                is_carnivore: true,
            }),
            bounds: CreatureBounds { radius_uu: 180.0, half_height_uu: 220.0 },
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let cfg = crate::map::settings::PingSettings::default();
        let bracket = project_creature_bracket(rp.active.ping.pos, rp.bounds, &vp, 1920.0, 1080.0).unwrap();
        let drawn = draw_render_pings_to_list(&mut list, &[rp], &vp, Some([0.0, 0.0, 0.0]), &cfg, &[], TamingRates::default());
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
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("Exceptional Kibble"))),
            "preferred food/kibble must be drawn on taming card"
        );
        // Live remaining tranq shots (14245 torpor left): 159 bow, 91 crossbow, 65 longneck, each after its weapon icon.
        for n in ["159", "91", "65"] {
            assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == n)), "shot count {n} drawn");
        }
        for icon in [ArkUiTex::ItemBow, ArkUiTex::ItemCrossbow, ArkUiTex::ItemLongneck] {
            assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::TexturedQuad { tex, .. } if tex.ark_tex() == Some(icon))), "{icon:?} drawn");
        }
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
    fn wire_gender_tameable_roundtrip() {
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
    fn quick_middle_click_pings_with_wheel_on_or_off_and_hold_wheel_offers_waypoint_and_ping() {
        // Wheel ON: quick middle click pings (never Waypoint); hold wheel offers both Waypoint and Ping.
        assert_eq!(resolve_middle_action(true, true, false, true, false, false), Some(MiddleAction::Ping));
        assert_eq!(resolve_middle_action(true, true, false, false, true, false), Some(MiddleAction::Ping));
        assert_eq!(resolve_middle_action(true, true, false, false, false, true), Some(MiddleAction::Waypoint));
        assert_eq!(resolve_middle_action(true, true, false, false, false, false), None);

        // Wheel OFF: direct middle click still pings (never Waypoint).
        assert_eq!(resolve_middle_action(true, false, true, false, false, false), Some(MiddleAction::Ping));
        assert_eq!(resolve_middle_action(true, false, false, false, false, false), None);

        // Pings disabled in settings: nothing fires in either mode.
        assert_eq!(resolve_middle_action(false, true, false, true, true, true), None);
        assert_eq!(resolve_middle_action(false, false, true, false, false, false), None);
    }

    #[test]
    fn quick_middle_click_dino_ping_highlights_the_dino_for_tribe_members() {
        use crate::hud::draw_cmd::{DrawCmd, DrawList};

        // 1. Quick click resolves to Ping (both wheel ON and wheel OFF), never Waypoint.
        for wheel_on in [true, false] {
            assert_eq!(
                resolve_middle_action(true, wheel_on, !wheel_on, wheel_on, false, false),
                Some(MiddleAction::Ping)
            );
        }

        // 2. Sender encodes creature ping with full knockout metadata (wild Lv 145 female Rex).
        let send_cmd = encode_creature_send_cmd_with_taming(
            [8000.0, 200.0, 100.0],
            CreatureKind::Hostile.accent_hex(),
            25,
            10,
            20,
            CreatureKind::Hostile,
            145,
            "Rex",
            DinoSex::Female,
            14_560.0,
            true,
        );
        assert_eq!(send_cmd, "ping 8000 200 100 e84d4d 25 dino=10:20:hostile:145:Rex:F:14560:1");

        // 3. Server relays `pinged ...` to every tribe member; receiver decodes full creature metadata.
        let tribe_wire = "901|8000|200|100|Jon|e84d4d|25|76561198000000001|creature|dino=10:20|Lv 145 Rex|hostile|F|14560|1";
        let decoded = decode_full(tribe_wire).expect("tribe member decodes creature ping");
        let tag = decoded.creature.clone().expect("creature tag preserved for tribe");
        assert_eq!(tag.label, "Lv 145 Rex");
        assert_eq!(tag.sex, DinoSex::Female);
        assert_eq!(tag.max_torpor, 14_560.0);
        assert!(tag.tameable);

        // 4. Receiver renders the ping: brackets and who pinged, nothing about the dino.
        let vp = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 16.0 / 9.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let rp = RenderPing {
            active: ActivePing { ping: decoded.ping, age_s: 0.5 },
            creature: Some(tag),
            bounds: CreatureBounds { radius_uu: 180.0, half_height_uu: 220.0 },
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let drawn = draw_render_pings_to_list(
            &mut list,
            &[rp],
            &vp,
            Some([0.0, 0.0, 0.0]),
            &crate::map::settings::PingSettings::default(),
            &[],
            TamingRates::default(),
        );
        assert_eq!(drawn.len(), 1);
        let said: Vec<&str> = list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect();
        assert!(said.iter().any(|t| t.contains("Rex")), "taming card title drawn: {said:?}");
        assert!(said.iter().any(|t| t.contains("Exceptional Kibble")), "taming food drawn: {said:?}");
        assert!(list.cmds.iter().any(|c| matches!(c, DrawCmd::TexturedQuad { .. })), "weapon icons drawn");

        // 5. Plain ground quick-click ping encodes & decodes cleanly without creature metadata.
        let ground_cmd = encode_send_cmd([1200.0, -3400.0, 50.0], "FFB020", 20);
        assert_eq!(ground_cmd, "ping 1200 -3400 50 ffb020 20");
        let ground = decode_full("902|1200|-3400|50|Jon|ffb020|20|76561198000000001|default").unwrap();
        assert!(ground.creature.is_none());
    }

    #[test]
    fn stock_and_custom_action_mappings_always_beat_openark_bindings() {
        let bind = |action: &str, key: &str| ActionBinding {
            action_name: action.into(),
            key_name: key.into(),
            shift: false,
            ctrl: false,
            alt: false,
            cmd: false,
        };
        // Stock ARK Input.ini ships these three MiddleMouseButton bindings.
        let stock = vec![
            bind("FireAbilityC", "MiddleMouseButton"),
            bind("ToggleRtsMode", "MiddleMouseButton"),
            bind("SpectatorResetBaseSpeed", "MiddleMouseButton"),
            bind("Reload", "R"),
        ];
        // On foot AND riding a mount/vehicle: stock FireAbilityC / ToggleRtsMode never block pings
        // (we poll without swallowing, so the dino's move still happens and the ping does too).
        assert_eq!(key_claimed_by_game_binding(0x04, false, false, &stock), None);
        assert_eq!(key_claimed_by_game_binding(0x04, true, false, &stock), None);
        // Spectating: SpectatorResetBaseSpeed claims MiddleMouseButton!
        assert_eq!(
            key_claimed_by_game_binding(0x04, false, true, &stock).as_deref(),
            Some("SpectatorResetBaseSpeed")
        );
        // Rebinding our ping key to ThumbMouseButton (Mouse4) is uncontested even while riding.
        assert_eq!(key_claimed_by_game_binding(0x05, true, false, &stock), None);

        // Any custom player rebind or mod action on MiddleMouseButton wins even on foot.
        let mut modded = stock.clone();
        modded.push(bind("ModQuickTransfer", "MiddleMouseButton"));
        assert_eq!(
            key_claimed_by_game_binding(0x04, false, false, &modded).as_deref(),
            Some("ModQuickTransfer")
        );

        // Reload key follows player rebinds and never hijacks R when Reload moved elsewhere.
        assert_eq!(resolve_reload_vk(&stock), 0x52);
        let rebound_reload = vec![bind("Reload", "T"), bind("Inventory", "R")];
        assert_eq!(resolve_reload_vk(&rebound_reload), b'T' as usize);
        let mouse_reload = vec![bind("Reload", "ThumbMouseButton")];
        assert_eq!(resolve_reload_vk(&mouse_reload), 0, "mouse-bound Reload does not hijack keyboard R");
    }

    #[test]
    fn optimistic_ping_reconciles_fifo_and_ignores_stale_echoes() {
        let base = Instant::now();
        let mut q = VecDeque::new();
        q.push_back(LocalPingCommit {
            local_id: LOCAL_PING_ID_BIT | 1,
            sent_at: base,
            pos: [100.0, 200.0, 300.0],
            dino_ids: None,
        });
        assert_eq!(
            reconcile_echo_in_flight(&mut q, [105.0, 200.0, 300.0], None, base),
            EchoAction::Promote { local_id: LOCAL_PING_ID_BIT | 1, rtt_ms: 0 }
        );
        assert!(q.is_empty());

        // Rapid double-click: click A then click B before A's echo arrives -> A is ignored, B promotes.
        q.push_back(LocalPingCommit {
            local_id: LOCAL_PING_ID_BIT | 2,
            sent_at: base,
            pos: [0.0, 0.0, 0.0],
            dino_ids: None,
        });
        q.push_back(LocalPingCommit {
            local_id: LOCAL_PING_ID_BIT | 3,
            sent_at: base,
            pos: [9000.0, 0.0, 0.0],
            dino_ids: Some((10, 20)),
        });
        assert_eq!(reconcile_echo_in_flight(&mut q, [0.0, 0.0, 0.0], None, base), EchoAction::IgnoreStale);
        assert_eq!(
            reconcile_echo_in_flight(&mut q, [9010.0, 0.0, 0.0], Some((10, 20)), base),
            EchoAction::Promote { local_id: LOCAL_PING_ID_BIT | 3, rtt_ms: 0 }
        );
        assert!(q.is_empty());

        // Own echo detection prefers Steam64 and falls back to case-insensitive name.
        assert!(is_own_ping_echo(76561198000000001, "Jon", 76561198000000001, "Different"));
        assert!(!is_own_ping_echo(76561198000000001, "Jon", 76561198000000002, "Jon"));
        assert!(is_own_ping_echo(0, "Jon", 0, "jon"));
        assert_eq!(
            extract_steam64("12|10|20|30|Jon|ffb020|20|76561198000000042|default"),
            76561198000000042
        );
        assert_eq!(extract_steam64("12|10|20|30|Jon"), 0);
        assert_eq!(next_resolve_backoff_ms(0), 500);
        assert_eq!(next_resolve_backoff_ms(1), 1000);
        assert_eq!(next_resolve_backoff_ms(2), 2000);
        assert_eq!(next_resolve_backoff_ms(10), 4000);
    }

    #[test]
    fn rough_ray_sphere_prefilter_keeps_cone_hits_and_rejects_far_off_axis_dinos() {
        let origin = [0.0, 0.0, 100.0];
        let dir = [1.0, 0.0, 0.0];
        assert!(rough_ray_sphere_hit(origin, dir, 10_000.0, [2500.0, 55.0, 95.0], 650.0, CROSSHAIR_CONE_DEG));
        assert!(rough_ray_sphere_hit(origin, dir, 2940.0, [3000.0, 0.0, 100.0], 650.0, CROSSHAIR_CONE_DEG));
        assert!(!rough_ray_sphere_hit(origin, dir, 10_000.0, [-1500.0, 0.0, 100.0], 650.0, CROSSHAIR_CONE_DEG));
        assert!(!rough_ray_sphere_hit(origin, dir, 10_000.0, [3000.0, 4000.0, 100.0], 650.0, CROSSHAIR_CONE_DEG));
        assert!(!rough_ray_sphere_hit(origin, dir, 1500.0, [5000.0, 0.0, 100.0], 650.0, CROSSHAIR_CONE_DEG));
    }

    #[test]
    fn crowded_pings_batch_into_one_geometry_draw_and_cap_cards() {
        use ark_ui::lower::{Lowered, lower};
        use crate::hud::draw_cmd::DrawList;

        let vp = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 16.0 / 9.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let mut pings: Vec<RenderPing> = (0..40)
            .map(|i| RenderPing {
                active: ActivePing {
                    ping: Ping {
                        id: if i == 39 { LOCAL_PING_ID_BIT | 1 } else { i + 1 },
                        pos: [2000.0 + i as f32 * 50.0, (i as f32 - 20.0) * 30.0, 0.0],
                        by: format!("P{i}"),
                        color_hex: "FFB020".into(),
                        duration_s: 20.0,
                    },
                    age_s: i as f32 * 0.1,
                },
                creature: None,
                bounds: CreatureBounds::default(),
            })
            .collect();
        select_visible_pings(&mut pings, MAX_VISIBLE_PINGS);
        assert_eq!(pings.len(), MAX_VISIBLE_PINGS);
        assert!(pings.iter().any(|p| is_local_ping_id(p.active.ping.id)), "local ping must survive cap");

        let mut list = DrawList::new(1920.0, 1080.0);
        let drawn = draw_render_pings_to_list(
            &mut list,
            &pings,
            &vp,
            Some([0.0, 0.0, 0.0]),
            &crate::map::settings::PingSettings::default(),
            &[],
            TamingRates::default(),
        );
        assert_eq!(drawn.len(), MAX_VISIBLE_PINGS);
        let lowered = lower(&list, |_| true);
        let tris_batches = lowered.iter().filter(|l| matches!(l, Lowered::Tris { .. })).count();
        assert_eq!(tris_batches, 1, "all 32 ground pings must batch into 1 single FCanvas Tris draw call (got {tris_batches})");
    }

    #[test]
    fn mega_prefix_tameable_species_are_not_misclassified_as_alphas() {
        for (desc, cls, carn) in [
            ("Megalodon", "Megalodon_Character_BP_C", true),
            ("Megatherium", "Megatherium_Character_BP_C", false),
            ("Megalosaurus", "Megalosaurus_Character_BP_C", true),
            ("Megaloceros", "Megaloceros_Character_BP_C", false),
            ("Megalania", "Megalania_Character_BP_C", true),
            ("Megachelon", "Megachelon_Character_BP_C", false),
        ] {
            let kind = classify_creature_status(DinoStatusInput {
                is_carnivore: carn,
                descriptive: desc,
                class_name: cls,
                ..Default::default()
            });
            assert_ne!(kind, CreatureKind::Alpha, "{cls} must NOT be classified as Alpha");
            assert_eq!(
                classify_tame_method(true, false, false, false, false, kind),
                TameMethod::Knockout,
                "{cls} must be Knockout-tameable"
            );
        }

        // Real Alphas (`Mega` + uppercase) still classify as Alpha and Untameable.
        for (desc, cls) in [
            ("Alpha Raptor", "MegaRaptor_Character_BP_C"),
            ("Alpha Rex", "MegaRex_Character_BP_C"),
            ("Alpha Megalodon", "MegaMegalodon_Character_BP_C"),
        ] {
            let kind = classify_creature_status(DinoStatusInput {
                is_carnivore: true,
                descriptive: desc,
                class_name: cls,
                ..Default::default()
            });
            assert_eq!(kind, CreatureKind::Alpha, "{cls} must be Alpha");
            assert_eq!(
                classify_tame_method(true, false, false, false, false, kind),
                TameMethod::Untameable
            );
        }
    }

    #[test]
    fn variant_species_names_and_passive_or_modded_creature_cards_work() {
        assert_eq!(clean_species_name("BionicRex_Character_BP_C"), "Tek Rex");
        assert_eq!(clean_species_name("Raptor_Character_BP_AB_C"), "Aberrant Raptor");
        assert_eq!(clean_species_name("Rex_Character_BP_Volcano_C"), "X-Rex");
        assert_eq!(clean_species_name("Para_Character_BP_Eden_C"), "R-Para");
        assert_eq!(clean_species_name("Wyvern_Character_BP_Fire_C"), "Fire Wyvern");

        // Passive tame (Basilosaurus): never labeled Untameable, shows Passive Tame + kibble!
        let passive_tag = CreatureTag {
            dino_id1: 1,
            dino_id2: 2,
            label: "Lv 150 Basilosaurus".into(),
            kind: CreatureKind::Passive,
            sex: DinoSex::Female,
            cur_torpor: 0.0,
            max_torpor: 0.0,
            tameable: false,
            tame_method: classify_tame_method(true, false, true, true, false, CreatureKind::Passive),
            cur_health: 2400.0,
            max_health: 2400.0,
            capture: None,
            class_name: "Basilosaurus_Character_BP_C".into(),
            is_carnivore: true,
        };
        assert_eq!(passive_tag.tame_method, TameMethod::Passive);
        let pcard = creature_card(&passive_tag, "20 m", Color::hex(0xF2B84B, 1.0), &[], TamingRates::default());
        assert!(matches!(pcard.row, Some(Row::Passive { .. })));
        assert!(pcard.tame_line.as_deref().is_some_and(|l| l.contains("Exceptional Kibble")));

        // Special tame (e.g. cannon KO / egg steal): labeled Special Tame, not Untameable.
        assert_eq!(
            classify_tame_method(true, false, true, false, false, CreatureKind::Hostile),
            TameMethod::Special
        );

        // Unlisted modded carnivore: KO card + Raw Meat fallback from live `is_carnivore`.
        let mod_tag = CreatureTag {
            dino_id1: 3,
            dino_id2: 4,
            label: "Lv 200 Apex Drake".into(),
            kind: CreatureKind::Hostile,
            sex: DinoSex::Male,
            cur_torpor: 0.0,
            max_torpor: 10_000.0,
            tameable: true,
            tame_method: TameMethod::Knockout,
            cur_health: 5000.0,
            max_health: 5000.0,
            capture: None,
            class_name: "PrimalFear_ApexDrake_Character_BP_C".into(),
            is_carnivore: true,
        };
        let mcard = creature_card(&mod_tag, "35 m", Color::hex(0xE84D4D, 1.0), &[], TamingRates::default());
        assert!(matches!(mcard.row, Some(Row::Tranq { .. })));
        assert_eq!(mcard.tame_line.as_deref(), Some("Raw Meat"));

        // Live server rate decoding (`ping_rates`) scales tame card output.
        let rates = decode_rates("15.000|1.000|1.300|0.800").expect("decode rates");
        assert!((rates.taming_speed - 15.0).abs() < 1e-3);
        assert!((rates.wild_food_drain - 1.3).abs() < 1e-3);
        assert!(decode_rates("0|1|1|1").is_none());
    }
