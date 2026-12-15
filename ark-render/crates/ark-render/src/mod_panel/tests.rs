use super::model::*;

const MB: u64 = 1_000_000;

fn s(id: u64, status: u32, got: u64, total: u64) -> ModSample {
    ModSample { id, status, got, total }
}

#[test]
fn aggregates_ready_bytes_speed_and_eta() {
    let mut m = ModProgressModel::new(0);
    m.update(
        0,
        &[
            s(1, STATUS_READY, 100 * MB, 100 * MB),
            s(2, 5, 50 * MB, 200 * MB),
            s(3, 4, 0, 0),
        ],
    );
    m.update(
        1_000,
        &[
            s(1, STATUS_READY, 100 * MB, 100 * MB),
            s(2, 5, 70 * MB, 200 * MB),
            s(3, 4, 0, 0),
        ],
    );
    let v = m.view(1_000).unwrap();
    assert_eq!((v.ready, v.total_mods), (1, 3));
    assert_eq!(v.done_bytes, 170 * MB);
    // Not all totals known yet (mod 3): no invented fraction or ETA.
    assert_eq!(v.total_bytes, None);
    assert_eq!(v.frac, None);
    assert_eq!(v.eta_s, None);
    assert!(!v.finished && !v.stalled);
    let (left, right) = overall_captions(&v);
    assert!(left.starts_with("1 / 3 mods"), "{left}");
    assert!(right.starts_with("20.0 MB/s"), "{right}"); // 20 MB in the 1 s window
    // Active rows before ready rows; mod 2 shows its own percent.
    assert_eq!(v.rows[0].id, 2);
    assert_eq!(v.rows[0].status_text(), "Installing · 35%");
    assert_eq!(v.rows[2].status_text(), "Ready");
}

#[test]
fn known_totals_give_fraction_and_eta() {
    let mut m = ModProgressModel::new(0);
    m.update(0, &[s(7, 5, 0, 400 * MB)]);
    m.update(1_000, &[s(7, 5, 100 * MB, 400 * MB)]);
    let v = m.view(1_000).unwrap();
    assert_eq!(v.frac, Some(0.25));
    assert_eq!(v.eta_s, Some(3), "300 MB left at 100 MB/s");
    assert_eq!(overall_captions(&v).0, "0 / 1 mods · 100 MB / 400 MB · 25%");
    // Past the reported total: held below 100% with no ETA until really done.
    m.update(2_000, &[s(7, 5, 450 * MB, 400 * MB)]);
    let v = m.view(2_000).unwrap();
    assert_eq!(v.frac, Some(0.99));
    assert_eq!(v.eta_s, None);
}

#[test]
fn stall_flips_after_quiet_window_and_clears_on_progress() {
    let mut m = ModProgressModel::new(0);
    m.update(0, &[s(9, 5, 10 * MB, 100 * MB)]);
    m.update(5_000, &[s(9, 5, 10 * MB, 100 * MB)]);
    assert!(!m.view(5_000).unwrap().stalled);
    assert!(!m.view(STALL_MS - 1).unwrap().stalled, "grace period");
    let v = m.view(STALL_MS).unwrap();
    assert!(v.stalled);
    assert_eq!(v.title, "Mod download stalled");
    assert_eq!(v.rows[0].status_text(), "Stalled");
    assert!(overall_captions(&v).1.starts_with("Stalled"));

    m.update(STALL_MS + 1_000, &[s(9, 5, 11 * MB, 100 * MB)]);
    let v = m.view(STALL_MS + 1_000).unwrap();
    assert!(!v.stalled, "progress clears the stall");
    assert_eq!(v.rows[0].status_text(), "Installing · 11%");
}

#[test]
fn finished_holds_then_fades_out() {
    let mut m = ModProgressModel::new(0);
    m.update(0, &[s(1, 5, 0, 10 * MB)]);
    m.update(2_000, &[s(1, STATUS_READY, 10 * MB, 10 * MB)]);
    let v = m.view(2_000).unwrap();
    assert!(v.finished && v.alpha == 1.0 && v.title == "Mods ready");
    assert_eq!(overall_captions(&v).1, "Done");
    let fade_mid = 2_000 + crate::tiny_overlay::HOLD_MS + crate::tiny_overlay::FADE_MS / 2;
    assert!((m.view(fade_mid).unwrap().alpha - 0.5).abs() < 0.01);
    assert!(m.view(2_000 + crate::tiny_overlay::HOLD_MS + crate::tiny_overlay::FADE_MS).is_none());
}

#[test]
fn failed_only_batch_reports_failure() {
    let mut m = ModProgressModel::new(0);
    m.update(0, &[s(4, STATUS_FAILED, 0, 0)]);
    let v = m.view(0).unwrap();
    assert!(v.finished);
    assert_eq!(v.title, "Mod download failed");
    assert_eq!(v.rows[0].status_text(), "Failed");
}

#[test]
fn hide_decision_needs_panel_on_and_live_view() {
    assert!(should_hide_native(true, true));
    assert!(!should_hide_native(true, false));
    assert!(!should_hide_native(false, true));
    assert!(!should_hide_native(false, false));
}

#[test]
fn decimal_units_switch_at_thousand_mb() {
    assert_eq!(fmt_bytes(500), "500 B");
    assert_eq!(fmt_bytes(12_000), "12 KB");
    assert_eq!(fmt_bytes(12_340_000), "12.3 MB");
    assert_eq!(fmt_bytes(999_000_000), "999 MB");
    assert_eq!(fmt_bytes(1_500_000_000), "1.5 GB");
    assert_eq!(fmt_bytes(2_000_000_000), "2 GB");
    assert_eq!(fmt_speed(12_500_000.0), "12.5 MB/s");
}

#[test]
fn id_union_dedups_and_drops_zeroes() {
    assert_eq!(union_ids(&[1, 2, 0], &[2, 3, 1]), vec![1, 2, 3]);
    assert!(union_ids(&[], &[]).is_empty());
    assert_eq!(union_ids(&[], &[9]), vec![9]);
}

#[test]
fn tiny_suppresses_steam_workshop_panel_in_favor_of_join_strip() {
    assert!(super::use_tiny_strip_only(true, false));
    assert!(super::use_tiny_strip_only(true, true));
    assert!(super::use_tiny_strip_only(false, false));
    assert!(!super::use_tiny_strip_only(false, true), "full Steam install without Tiny keeps mod_panel");
}

#[test]
fn titles_fall_back_to_ids() {
    let mut m = ModProgressModel::new(0);
    m.set_title(42, "Some Mod".to_string());
    m.update(0, &[s(42, 4, 0, 0), s(43, 4, 0, 0)]);
    let v = m.view(0).unwrap();
    assert_eq!(v.rows[0].title, "Some Mod");
    assert_eq!(v.rows[1].title, "#43");
    assert_eq!(v.rows[1].status_text(), "Waiting…");
}
