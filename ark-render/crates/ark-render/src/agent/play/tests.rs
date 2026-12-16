use super::*;

#[test]
fn hold_spreads_yaw_and_stops_at_ms() {
    let mut h = Hold::new(MoveInput { forward: 1.0, yaw: 90.0, ms: 320, ..MoveInput::default() });
    let mut frames = 0;
    let mut yaw_sum = 0.0f32;
    while let Some(fr) = h.advance(16.0) {
        frames += 1;
        assert_eq!(fr.forward, 1.0);
        yaw_sum += fr.yaw;
        assert!(frames <= 20, "hold must end at 320 ms");
    }
    assert_eq!(frames, 20);
    assert!((yaw_sum - 90.0).abs() < 0.01, "yaw {yaw_sum}");
    assert!(h.finished());
    assert!(h.advance(16.0).is_none());
}

#[test]
fn hold_partial_last_frame() {
    let mut h = Hold::new(MoveInput { ms: 50, yaw: 50.0, ..MoveInput::default() });
    let a = h.advance(30.0).unwrap();
    let b = h.advance(30.0).unwrap();
    assert!((a.yaw - 30.0).abs() < 0.01);
    assert!((b.yaw - 20.0).abs() < 0.01, "last slice is capped at the remaining 20 ms");
    assert!(h.advance(30.0).is_none());
}

#[test]
fn hold_pulse_and_edges() {
    let mut h = Hold::new(MoveInput { ms: 0, yaw: 45.0, jump: true, crouch: true, ..MoveInput::default() });
    let fr = h.advance(16.0).unwrap();
    assert_eq!(fr.yaw, 45.0);
    assert!(fr.jump_edge && fr.crouch);
    assert!(h.advance(16.0).is_none());

    let mut h = Hold::new(MoveInput { ms: 100, jump: true, ..MoveInput::default() });
    assert!(h.advance(16.0).unwrap().jump_edge);
    assert!(!h.advance(16.0).unwrap().jump_edge, "jump is edge-triggered");
}

#[test]
fn hold_sanitizes_input() {
    let h = Hold::new(MoveInput { forward: 5.0, right: f32::NAN, yaw: f32::INFINITY, ms: 10, ..MoveInput::default() });
    assert_eq!(h.input.forward, 1.0);
    assert_eq!(h.input.right, 0.0);
    assert_eq!(h.input.yaw, 0.0);
}

#[test]
fn stat_mapping_and_aliases() {
    assert_eq!(stat_index("health"), Some(0));
    assert_eq!(stat_index(" Torpidity "), Some(2));
    assert_eq!(stat_index("torpor"), Some(2));
    assert_eq!(stat_index("melee damage"), Some(8));
    assert_eq!(stat_index("Movement Speed"), Some(9));
    assert_eq!(stat_index("crafting speed"), Some(11));
    assert_eq!(stat_index("weight"), Some(7));
    assert_eq!(stat_index("luck"), None);
    assert!(stat_names().contains("health"));
}

#[test]
fn stats_build_and_pick() {
    let mut current = [0f32; 12];
    let mut max = [0f32; 12];
    current[0] = 80.0;
    max[0] = 100.0;
    current[6] = 999.0;
    let rows = build_stats(&current, &max);
    assert_eq!(rows.len(), 11);
    assert_eq!(rows[0], ("health".to_string(), 80.0, 100.0));
    assert!(rows.iter().all(|(n, _, _)| n != "temperature"));
    assert_eq!(pick_current(&current, &[1.0; 12]), current);
    assert_eq!(pick_current(&[0.0; 12], &[1.0; 12]), [1.0; 12]);
}

#[test]
fn level_combines_base_and_extra() {
    assert_eq!(level_of(54, 3), 57);
    assert_eq!(level_of(-1, 0), 0);
}

fn row(name: &str, bp: &str, learnable: bool) -> EngramRow {
    EngramRow { name: name.into(), blueprint: bp.into(), level: 1, cost: 1, learned: false, learnable }
}

#[test]
fn engram_filter_and_find() {
    let rows = vec![row("Stone Pick", "PrimalItem_StonePick_C", true), row("Metal Pick", "PrimalItem_MetalPick_C", false)];
    assert_eq!(filter_engrams(&rows, true).len(), 1);
    assert_eq!(filter_engrams(&rows, false).len(), 2);
    assert_eq!(find_engram(&rows, "stone pick").unwrap().blueprint, "PrimalItem_StonePick_C");
    assert_eq!(find_engram(&rows, "PRIMALITEM_METALPICK_C").unwrap().name, "Metal Pick");
    assert_eq!(find_engram(&rows, "metal").unwrap().name, "Metal Pick", "substring fallback");
    assert!(find_engram(&rows, "rocket").is_none());
}

#[test]
fn action_parsing() {
    assert_eq!(parse_action("fire"), ParsedAction::Fire);
    assert_eq!(parse_action(" RELOAD "), ParsedAction::Reload);
    assert_eq!(parse_action("hotbar:0"), ParsedAction::Hotbar(0));
    assert_eq!(parse_action("hotbar:9"), ParsedAction::Hotbar(9));
    assert_eq!(parse_action("hotbar:10"), ParsedAction::Unknown);
    assert_eq!(parse_action("emote:3"), ParsedAction::Emote(3));
    assert_eq!(parse_action("eat"), ParsedAction::Eat);
    assert_eq!(parse_action("suicide"), ParsedAction::Suicide);
    assert_eq!(parse_action("use"), ParsedAction::Use);
    assert_eq!(parse_action("pickup"), ParsedAction::Use);
    assert_eq!(parse_action(" jump "), ParsedAction::Jump);
    assert_eq!(parse_action("access-inventory"), ParsedAction::AccessInventory);
    assert_eq!(parse_action("access_inventory"), ParsedAction::AccessInventory);
    assert_eq!(parse_action("Inventory"), ParsedAction::Inventory);
    assert_eq!(parse_action("dance"), ParsedAction::Unknown);
}

fn visible_diag() -> HudDiag {
    HudDiag {
        myhud: true,
        player_hud: true,
        player_hud_visible: true,
        slot_list_present: true,
        slot_list_visible: true,
        root_visible: true,
        slot_panel_visible: true,
        primary_bars_visible: true,
        show_hud: true,
        allow_game_actions: true,
        b_hud_hidden: false,
        b_force_hidden: false,
        b_extra_hide: false,
        b_extra_console_hide: false,
        initialized_ui_scenes: true,
        hub_visible: true,
    }
}

#[test]
fn hud_visible_needs_every_layer_and_no_hide_flag() {
    assert!(compute_hud_visible(&visible_diag()));
    // Any missing layer blinds the HUD.
    for clear in [
        |d: &mut HudDiag| d.myhud = false,
        |d: &mut HudDiag| d.show_hud = false,
        |d: &mut HudDiag| d.player_hud = false,
        |d: &mut HudDiag| d.player_hud_visible = false,
        |d: &mut HudDiag| d.root_visible = false,
        |d: &mut HudDiag| d.slot_panel_visible = false,
        |d: &mut HudDiag| d.slot_list_present = false,
        |d: &mut HudDiag| d.slot_list_visible = false,
    ] {
        let mut d = visible_diag();
        clear(&mut d);
        assert!(!compute_hud_visible(&d), "{d:?}");
    }
    // Any hide flag blinds it even with every layer up.
    for set in [
        |d: &mut HudDiag| d.b_hud_hidden = true,
        |d: &mut HudDiag| d.b_force_hidden = true,
        |d: &mut HudDiag| d.b_extra_hide = true,
        |d: &mut HudDiag| d.b_extra_console_hide = true,
    ] {
        let mut d = visible_diag();
        set(&mut d);
        assert!(!compute_hud_visible(&d), "{d:?}");
    }
    assert!(!compute_hud_visible(&HudDiag::default()));
}

#[test]
fn sane_inventory_counts_reject_garbage() {
    assert_eq!(sane_count(0), Some(0));
    assert_eq!(sane_count(2048), Some(2048));
    assert_eq!(sane_count(2049), None);
    assert_eq!(sane_count(-1), None);
}

#[test]
fn learn_outcome_reports_the_verified_reread() {
    let before = row("Stone Pick", "PrimalItem_StonePick_C", true);
    let mut learned_row = before.clone();
    learned_row.learned = true;

    // Re-read still shows not learned (points unchanged): honest learned=false.
    let rows = vec![before.clone()];
    assert!(!learned_now(&rows, "PrimalItem_StonePick_C"));
    assert!(!learned_now(&rows, "primalitem_stonepick_c"));
    let text = learn_outcome_text(&before, learned_now(&rows, &before.blueprint), 8, 8);
    assert!(text.contains("learned=false"), "{text}");
    assert!(text.contains("8 -> 8"), "{text}");

    // Re-read flipped to learned (points spent): learned=true with the delta.
    let rows = vec![learned_row];
    assert!(learned_now(&rows, "PrimalItem_StonePick_C"));
    let text = learn_outcome_text(&before, learned_now(&rows, &before.blueprint), 8, 5);
    assert!(text.contains("learned=true"), "{text}");
    assert!(text.contains("8 -> 5"), "{text}");

    // Row vanished / empty blueprint: never claim learned.
    assert!(!learned_now(&[], "PrimalItem_StonePick_C"));
    assert!(!learned_now(&rows, ""));
}

#[test]
fn learn_response_reports_only_the_reread_outcome() {
    let begin = LearnBegin { row: row("Stone Pick", "PrimalItem_StonePick_C", true), points_before: 8 };
    let mut learned_row = begin.row.clone();
    learned_row.learned = true;

    // Replication not landed yet: an error, never a claimed success.
    let r = learn_response(&begin, std::slice::from_ref(&begin.row), false, 8);
    assert!(!r.ok, "{r:?}");
    assert!(r.error.as_deref().unwrap_or("").contains("learned=false"), "{:?}", r.error);

    // The row flipped (points spent): ok with the verified delta and the row attached.
    let r = learn_response(&begin, std::slice::from_ref(&learned_row), true, 5);
    assert!(r.ok, "{r:?}");
    assert!(r.text.as_deref().unwrap_or("").contains("learned=true"), "{:?}", r.text);
    assert!(r.text.as_deref().unwrap_or("").contains("8 -> 5"), "{:?}", r.text);
    assert_eq!(r.engrams.as_ref().map(Vec::len), Some(1));
}

#[test]
fn null_pc_is_an_error_not_a_crash() {
    let r = handle(std::ptr::null_mut(), &AgentRequest::Move(MoveInput { ms: 100, ..MoveInput::default() }));
    assert!(!r.ok);
    assert!(player_stats(std::ptr::null_mut()).is_none());
    tick(std::ptr::null_mut(), 0.016);
}

#[test]
fn hotbar_names_follow_msvc_template_spelling() {
    // pdbscan find OnUseItemSlot: <0> is `$0A@`, <N> is `$0<N-1>` (one digit, no `@`).
    for (i, name) in SYMS_USE_SLOT.iter().enumerate() {
        let arg = if i == 0 { "A@".to_string() } else { (i - 1).to_string() };
        let want = ["??$OnUseItemSlot@$0", &arg, "@AShooterPlayerController@@QEAAXXZ"].concat(); // not-a-symbol
        assert_eq!(*name, want);
    }
}
