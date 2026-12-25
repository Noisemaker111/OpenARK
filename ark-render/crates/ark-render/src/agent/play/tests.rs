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

fn sample_item(owner_inv: usize, id1: u32, id2: u32, qty: i32, name: &str, class: &str) -> transfer::ItemSnapshot {
    transfer::ItemSnapshot {
        owner_inv,
        item_id1: id1,
        item_id2: id2,
        quantity: qty,
        display_name: name.into(),
        class_name: class.into(),
        object_name: format!("{class}_1"),
        is_engram: false,
        is_equipped: false,
        is_blueprint: false,
    }
}

fn sample_box(inv_addr: usize) -> transfer::ContainerMeta {
    transfer::ContainerMeta {
        inv_addr,
        actor_name: "StorageBox_Small_C_12".into(),
        actor_class: "StorageBox_Small_C".into(),
        comp_name: "PrimalInventoryBP_StorageBox_Small_C_12".into(),
        comp_class: "PrimalInventoryBP_StorageBox_Small_C".into(),
    }
}

#[test]
fn transfer_action_parsing_valid_and_invalid() {
    assert_eq!(parse_action("transfer:list"), ParsedAction::TransferList);
    assert_eq!(parse_action(" TRANSFER:LIST "), ParsedAction::TransferList);

    assert_eq!(
        parse_action("deposit:id=111:222,target=StorageBox_Small_C"),
        ParsedAction::Transfer(TransferSpec {
            dir: TransferDir::Deposit,
            selector: transfer::ItemSelector::Id(111, 222),
            target: "StorageBox_Small_C".into(),
            qty: None, equip: false,
        })
    );
    assert_eq!(
        parse_action("WITHDRAW:ID=333:444,TARGET=StorageBox_Small_C_12,QTY=5"),
        ParsedAction::Transfer(TransferSpec {
            dir: TransferDir::Withdraw,
            selector: transfer::ItemSelector::Id(333, 444),
            target: "StorageBox_Small_C_12".into(),
            qty: Some(5), equip: false,
        })
    );
    assert_eq!(
        parse_action("deposit:item=Stone Pick, target=StorageBox_Small_C, equip=1"),
        ParsedAction::Transfer(TransferSpec {
            dir: TransferDir::Deposit,
            selector: transfer::ItemSelector::Name("Stone Pick".into()),
            target: "StorageBox_Small_C".into(),
            qty: None, equip: true,
        })
    );

    // Negative parsing controls: every malformed form fails closed with Invalid.
    for bad in [
        "deposit",
        "withdraw",
        "deposit:",
        "transfer:drop",
        "deposit:id=1:2",
        "deposit:target=StorageBox_Small_C",
        "deposit:id=1:2,item=Stone,target=StorageBox_Small_C",
        "deposit:id=0:0,target=StorageBox_Small_C",
        "deposit:id=123,target=StorageBox_Small_C",
        "deposit:id=abc:2,target=StorageBox_Small_C",
        "deposit:id=1:2,target=StorageBox_Small_C,qty=0",
        "deposit:id=1:2,target=StorageBox_Small_C,qty=-3",
        "deposit:id=1:2,target=StorageBox_Small_C,qty=abc",
        "deposit:id=1:2,target=StorageBox_Small_C,foo=bar",
        "deposit:id=1:2,,target=StorageBox_Small_C",
        "withdraw:id=1:2,target=StorageBox_Small_C,target=Other_C",
    ] {
        assert!(matches!(parse_action(bad), ParsedAction::Invalid(_)), "expected Invalid for {bad:?}, got {:?}", parse_action(bad));
    }
}

#[test]
fn stack_wait_requires_one_complete_replicated_owner_and_the_original_container() {
    let mut meta = sample_box(2);
    let args = format!("remote:id=101:202,target={},qty=10", meta.actor_name);
    let wait = StackWait::parse(&args).unwrap();
    let stone = |addr, qty| sample_item(addr, 101, 202, qty, "Stone", "PrimalItemResource_Stone_C");
    assert!(!wait.matches(1, &[stone(1, 10)], &meta, &[]));
    assert!(!wait.matches(1, &[], &meta, &[]));
    assert!(!wait.matches(1, &[stone(1, 10)], &meta, &[stone(2, 10)]));
    assert!(!wait.matches(1, &[], &meta, &[stone(2, 11)]));
    assert!(wait.matches(1, &[], &meta, &[stone(2, 10)]));
    let back = StackWait::parse(&args.replace("remote:", "own:")).unwrap();
    assert!(back.matches(1, &[stone(1, 10)], &meta, &[]));
    meta.actor_name.push_str("_different");
    assert!(!back.matches(1, &[stone(1, 10)], &meta, &[]));
    assert!(StackWait::parse("own:item=Stone,target=Box,qty=10").is_err());
    assert!(StackWait::parse("remote:id=1:2,target=Box").is_err());
}

#[test]
fn transfer_resolve_deposit_and_withdraw_happy_paths() {
    let own_addr = 0x1000;
    let rem_addr = 0x2000;
    let box_meta = sample_box(rem_addr);
    let stone = sample_item(own_addr, 101, 202, 10, "Stone", "PrimalItemResource_Stone_C");
    let mut pick_engram = sample_item(own_addr, 301, 302, 1, "Stone Pick", "PrimalItem_WeaponStonePick_C");
    pick_engram.is_engram = true;
    let real_pick = sample_item(own_addr, 401, 402, 1, "Stone Pick", "PrimalItem_WeaponStonePick_C");
    let remote_wood = sample_item(rem_addr, 501, 502, 7, "Wood", "PrimalItemResource_Wood_C");

    // Deposit full stack by exact ID.
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=101:202,target=StorageBox_Small_C").unwrap();
    let res = transfer::resolve_transfer(&spec, own_addr, &[stone.clone()], Some(&box_meta), &[remote_wood.clone()]).unwrap();
    assert_eq!(res.dir, TransferDir::Deposit);
    assert_eq!(res.quantity, 10);
    assert_eq!(res.item.packed_id(), 101u64 | (202u64 << 32));
    assert_eq!(res.remote_inv_addr, rem_addr);
    let text = transfer::format_dispatch_text(&res);
    assert!(text.contains("ServerTransferToRemoteInventory"), "{text}");
    assert!(text.contains("asynchronous"), "{text}");
    assert!(!text.contains("confirmed"), "{text}");

    // Deposit by name ignores same-named engram and picks the unique real item.
    let spec = parse_transfer_spec(TransferDir::Deposit, "item=Stone Pick,target=StorageBox_Small_C_12").unwrap();
    let res = transfer::resolve_transfer(&spec, own_addr, &[pick_engram, real_pick], Some(&box_meta), &[]).unwrap();
    assert_eq!((res.item.item_id1, res.item.item_id2), (401, 402));

    // Withdraw partial stack by class name without _C.
    let spec = parse_transfer_spec(TransferDir::Withdraw, "item=PrimalItemResource_Wood,target=StorageBox_Small,qty=3").unwrap();
    let res = transfer::resolve_transfer(&spec, own_addr, &[stone], Some(&box_meta), &[remote_wood]).unwrap();
    assert_eq!(res.dir, TransferDir::Withdraw);
    assert_eq!(res.quantity, 3);
    assert_eq!((res.item.item_id1, res.item.item_id2), (501, 502));
    let text = transfer::format_dispatch_text(&res);
    assert!(text.contains("ServerTransferFromRemoteInventory"), "{text}");
    assert!(text.contains("asynchronous"), "{text}");
}

#[test]
fn transfer_resolve_rejects_ambiguous_wrong_owner_target_and_bounds() {
    let own_addr = 0x1000;
    let rem_addr = 0x2000;
    let box_meta = sample_box(rem_addr);
    let stone_a = sample_item(own_addr, 10, 20, 5, "Stone", "PrimalItemResource_Stone_C");
    let stone_b = sample_item(own_addr, 30, 40, 8, "Stone", "PrimalItemResource_Stone_C");
    let rem_item = sample_item(rem_addr, 50, 60, 4, "Flint", "PrimalItemResource_Flint_C");

    // 1. Ambiguous item name in source inventory.
    let spec = parse_transfer_spec(TransferDir::Deposit, "item=Stone,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a.clone(), stone_b.clone()], Some(&box_meta), &[]).unwrap_err();
    assert!(err.contains("ambiguous") && err.contains("10:20") && err.contains("30:40"), "{err}");

    // 2. Ambiguous duplicate ID present in both inventories.
    let dup = sample_item(rem_addr, 10, 20, 5, "Stone", "PrimalItemResource_Stone_C");
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=10:20,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a.clone()], Some(&box_meta), &[dup]).unwrap_err();
    assert!(err.contains("ambiguous"), "{err}");

    // 3. Wrong owner: deposit requested for item that belongs to remote inventory.
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=50:60,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a.clone()], Some(&box_meta), &[rem_item.clone()]).unwrap_err();
    assert!(err.contains("wrong owner"), "{err}");

    // 4. Wrong owner: withdraw requested for item that belongs to own inventory (by name).
    let spec = parse_transfer_spec(TransferDir::Withdraw, "item=Stone,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a.clone()], Some(&box_meta), &[rem_item.clone()]).unwrap_err();
    assert!(err.contains("wrong owner"), "{err}");

    // 5. Wrong owner: item snapshot's owner_inv does not match source inventory.
    let bad_owner = sample_item(0x9999, 77, 88, 1, "Thatch", "PrimalItemResource_Thatch_C");
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=77:88,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[bad_owner], Some(&box_meta), &[]).unwrap_err();
    assert!(err.contains("wrong owner"), "{err}");

    // 6. Wrong target container open.
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=10:20,target=Campfire_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a.clone()], Some(&box_meta), &[]).unwrap_err();
    assert!(err.contains("target mismatch"), "{err}");

    // 7. No open remote inventory.
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=10:20,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a.clone()], None, &[]).unwrap_err();
    assert!(err.contains("no remote container"), "{err}");

    // 8. Remote inventory aliases own inventory.
    let aliased = sample_box(own_addr);
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a.clone()], Some(&aliased), &[]).unwrap_err();
    assert!(err.contains("aliases"), "{err}");

    // 9. Non-transferable items (engram, equipped) rejected by ID.
    let mut engram = sample_item(own_addr, 70, 71, 1, "Torch", "PrimalItem_WeaponTorch_C");
    engram.is_engram = true;
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=70:71,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[engram], Some(&box_meta), &[]).unwrap_err();
    assert!(err.contains("not transferable") && err.contains("engram"), "{err}");

    let mut equipped = sample_item(own_addr, 72, 73, 1, "Cloth Shirt", "PrimalItemArmor_ClothShirt_C");
    equipped.is_equipped = true;
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=72:73,target=StorageBox_Small_C").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[equipped], Some(&box_meta), &[]).unwrap_err();
    assert!(err.contains("not transferable") && err.contains("equipped"), "{err}");

    // 10. Requested quantity exceeds available stack size.
    let spec = parse_transfer_spec(TransferDir::Deposit, "id=10:20,target=StorageBox_Small_C,qty=6").unwrap();
    let err = transfer::resolve_transfer(&spec, own_addr, &[stone_a], Some(&box_meta), &[]).unwrap_err();
    assert!(err.contains("invalid quantity"), "{err}");
}

#[test]
fn transfer_list_hides_engrams_and_reports_closed_remote() {
    let own_addr = 0x1000;
    let stone = sample_item(own_addr, 10, 20, 5, "Stone", "PrimalItemResource_Stone_C");
    let mut engram = sample_item(own_addr, 30, 40, 1, "Torch", "PrimalItem_WeaponTorch_C");
    engram.is_engram = true;
    let text = transfer::format_transfer_list(&[stone, engram], None, &[]);
    assert!(text.contains("own: 1 transferable (2 total)"), "{text}");
    assert!(text.contains("id=10:20"), "{text}");
    assert!(!text.contains("id=30:40"), "{text}");
    assert!(text.contains("remote: none"), "{text}");
}


// --- Craft & place action parsing and validation ---

fn sample_placeable(
    owner_inv: usize,
    id1: u32,
    id2: u32,
    display_name: &str,
    class_name: &str,
    is_engram: bool,
    is_blueprint: bool,
    is_equipped: bool,
    is_placeable: bool,
) -> craft::PlaceableSnapshot {
    craft::PlaceableSnapshot {
        item: transfer::ItemSnapshot {
            owner_inv,
            item_id1: id1,
            item_id2: id2,
            quantity: if is_engram { 0 } else { 1 },
            display_name: display_name.into(),
            class_name: class_name.into(),
            object_name: format!("{class_name}_0"),
            is_engram,
            is_equipped,
            is_blueprint,
        },
        is_placeable,
        item_ptr: 0x1000_0000 + (id1 as usize),
    }
}

#[test]
fn parse_craft_and_place_actions() {
    assert_eq!(
        parse_action("craft:id=432166688:572622080"),
        ParsedAction::Craft(CraftSpec {
            selector: transfer::ItemSelector::Id(432_166_688, 572_622_080),
        })
    );
    assert_eq!(
        parse_action("CRAFT:item=PrimalItemStructure_Door_Thatch_C"),
        ParsedAction::Craft(CraftSpec {
            selector: transfer::ItemSelector::Name("PrimalItemStructure_Door_Thatch_C".into()),
        })
    );
    assert_eq!(parse_action("place:status"), ParsedAction::Place(PlaceSpec::Status));
    assert_eq!(
        parse_action("place:equip:item=PrimalItemStructure_ThatchFloor_C"),
        ParsedAction::Place(PlaceSpec::Action {
            op: craft::PlaceOp::Equip,
            selector: transfer::ItemSelector::Name("PrimalItemStructure_ThatchFloor_C".into()),
        })
    );
    assert_eq!(
        parse_action("place:confirm:id=111:222"),
        ParsedAction::Place(PlaceSpec::Action {
            op: craft::PlaceOp::Confirm,
            selector: transfer::ItemSelector::Id(111, 222),
        })
    );

    // Rejection controls
    for bad in [
        "craft",
        "craft:",
        "craft:id=0:0",
        "craft:id=1:2,item=Wood",
        "craft:foo=bar",
        "place",
        "place:",
        "place:bogus",
        "place:equip:",
        "place:confirm:id=0:0",
    ] {
        assert!(
            matches!(parse_action(bad), ParsedAction::Invalid(_)),
            "expected Invalid for {bad:?}, got {:?}",
            parse_action(bad)
        );
    }
}

#[test]
fn resolve_craft_validates_engram_identity_and_rejects_bad_targets() {
    let inv = 0x2000usize;
    let engram = sample_placeable(
        inv,
        432_166_688,
        572_622_080,
        "S+ Thatch Door",
        "PrimalItemStructure_Door_Thatch_C",
        true,
        false,
        false,
        false,
    );
    let regular_item = sample_placeable(
        inv,
        100,
        200,
        "Wood",
        "PrimalItemResource_Wood_US_C",
        false,
        false,
        false,
        false,
    );
    let dup_bp = sample_placeable(
        inv,
        300,
        400,
        "S+ Thatch Door",
        "PrimalItemStructure_Door_Thatch_C",
        false,
        true,
        false,
        false,
    );
    let foreign_engram = sample_placeable(
        0x9999,
        500,
        600,
        "Foreign Engram",
        "PrimalItem_Note_C",
        true,
        false,
        false,
        false,
    );

    // Exact ID match succeeds
    let spec_id = parse_craft_spec("id=432166688:572622080").unwrap();
    let ok = craft::resolve_craft(&spec_id, inv, &[engram.clone(), regular_item.clone()]).unwrap();
    assert_eq!(ok.item.id_str(), "432166688:572622080");

    // Exact class name without _C succeeds
    let spec_name = parse_craft_spec("item=PrimalItemStructure_Door_Thatch").unwrap();
    let ok = craft::resolve_craft(&spec_name, inv, &[engram.clone(), regular_item.clone()]).unwrap();
    assert_eq!(ok.item.id_str(), "432166688:572622080");

    // Rejects non-engram/non-blueprint inventory item
    let spec_wood = parse_craft_spec("id=100:200").unwrap();
    let err = craft::resolve_craft(&spec_wood, inv, &[engram.clone(), regular_item.clone()]).unwrap_err();
    assert!(err.contains("neither an engram nor a blueprint"), "err={err}");

    // Rejects ambiguous name match across engram + blueprint
    let err = craft::resolve_craft(&spec_name, inv, &[engram.clone(), dup_bp.clone()]).unwrap_err();
    assert!(err.contains("ambiguous"), "err={err}");

    // Rejects foreign inventory owner
    let spec_foreign = parse_craft_spec("id=500:600").unwrap();
    let err = craft::resolve_craft(&spec_foreign, inv, &[foreign_engram]).unwrap_err();
    assert!(err.contains("does not belong"), "err={err}");
}

#[test]
fn resolve_place_equip_and_confirm_guardrails() {
    let inv = 0x3000usize;
    let thatch_floor = sample_placeable(
        inv,
        11,
        22,
        "Thatch Foundation",
        "PrimalItemStructure_ThatchFloor_C",
        false,
        false,
        false,
        true,
    );
    let thatch_engram = sample_placeable(
        inv,
        33,
        44,
        "Thatch Foundation",
        "PrimalItemStructure_ThatchFloor_C",
        true,
        false,
        false,
        true,
    );
    let wood = sample_placeable(
        inv,
        55,
        66,
        "Wood",
        "PrimalItemResource_Wood_US_C",
        false,
        false,
        false,
        false,
    );
    let equipped_floor = sample_placeable(
        inv,
        77,
        88,
        "Thatch Foundation",
        "PrimalItemStructure_ThatchFloor_C",
        false,
        false,
        true,
        true,
    );

    // Equip succeeds for non-engram, non-equipped placeable item (ignores engram with same name)
    let sel = transfer::ItemSelector::Name("PrimalItemStructure_ThatchFloor_C".into());
    let ok = craft::resolve_place_equip(&sel, inv, &[thatch_engram, thatch_floor.clone(), wood.clone()]).unwrap();
    assert_eq!(ok.item.id_str(), "11:22");

    // Equip rejects non-placeable resource
    let err = craft::resolve_place_equip(&transfer::ItemSelector::Id(55, 66), inv, &[wood]).unwrap_err();
    assert!(err.contains("not a placeable structure"), "err={err}");

    // Equip rejects already-equipped item
    let err = craft::resolve_place_equip(&transfer::ItemSelector::Id(77, 88), inv, &[equipped_floor]).unwrap_err();
    assert!(err.contains("already equipped"), "err={err}");

    // Confirm rejects when no weapon held
    let err = craft::resolve_place_confirm(&transfer::ItemSelector::Id(11, 22), None).unwrap_err();
    assert!(err.contains("no weapon/placer currently held"), "err={err}");

    // Confirm rejects non-placer weapon
    let non_placer = craft::PlacerState {
        weapon_class: "WeapMetalPick_C".into(),
        has_structure_to_place: false,
        can_be_placed: false,
        associated_item: Some(thatch_floor.item.clone()),
    };
    let err = craft::resolve_place_confirm(&transfer::ItemSelector::Id(11, 22), Some(&non_placer)).unwrap_err();
    assert!(err.contains("not an active structure placer"), "err={err}");

    // Confirm rejects mismatched held item identity
    let wrong_item = craft::PlacerState {
        weapon_class: "WeapStructurePlacer_C".into(),
        has_structure_to_place: true,
        can_be_placed: true,
        associated_item: Some(thatch_floor.item.clone()),
    };
    let err = craft::resolve_place_confirm(&transfer::ItemSelector::Id(99, 99), Some(&wrong_item)).unwrap_err();
    assert!(err.contains("does not match"), "err={err}");

    // Confirm rejects when engine says bStructureCanBePlaced=false
    let blocked = craft::PlacerState {
        weapon_class: "WeapStructurePlacer_C".into(),
        has_structure_to_place: true,
        can_be_placed: false,
        associated_item: Some(thatch_floor.item.clone()),
    };
    let err = craft::resolve_place_confirm(&transfer::ItemSelector::Id(11, 22), Some(&blocked)).unwrap_err();
    assert!(err.contains("bStructureCanBePlaced=false"), "err={err}");

    // Confirm succeeds when held placer matches item and can_be_placed=true
    let ready = craft::PlacerState {
        weapon_class: "WeapStructurePlacer_C".into(),
        has_structure_to_place: true,
        can_be_placed: true,
        associated_item: Some(thatch_floor.item.clone()),
    };
    let confirmed = craft::resolve_place_confirm(&transfer::ItemSelector::Id(11, 22), Some(&ready)).unwrap();
    assert_eq!(confirmed.id_str(), "11:22");
}

#[test]
fn a_test_can_press_keys_and_drag_items_to_the_hotbar() {
    use super::drive::{Press, aim_angles, parse_assign, parse_key};
    use super::transfer::ItemSelector;
    assert_eq!(parse_action("key:F"), ParsedAction::Key("F".into(), Press::Tap));
    assert_eq!(parse_action("key:LeftMouseButton:press"), ParsedAction::Key("LeftMouseButton".into(), Press::Down));
    assert_eq!(parse_key("E:release"), Ok(("E".into(), Press::Up)));
    assert!(parse_key("F:hold").is_err() && parse_key("").is_err());
    assert_eq!(
        parse_action("hotbar-assign:item=Campfire,slot=1"),
        ParsedAction::HotbarAssign(ItemSelector::Name("Campfire".into()), 1)
    );
    assert_eq!(parse_assign("id=5:9,slot=0"), Ok((ItemSelector::Id(5, 9), 0)));
    assert!(parse_assign("item=Campfire,slot=10").is_err() && parse_assign("item=Campfire").is_err());
    assert_eq!(parse_action("tree"), ParsedAction::Tree);
    assert_eq!(parse_action("target"), ParsedAction::Target);
    assert_eq!(parse_action("look-at:Dodo"), ParsedAction::LookAt("Dodo".into()));
    // Due +Y and level is yaw 90; straight below is pitch -90.
    assert_eq!(aim_angles([0.0; 3], [0.0, 100.0, 0.0]), (90.0, 0.0));
    assert_eq!(aim_angles([0.0, 0.0, 100.0], [0.0; 3]).1, -90.0);
}
