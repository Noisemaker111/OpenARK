//! Pure rollout, canary-order, receipt-check, rollback-mode, and bounded-concurrency planning.
use serde_json::Value;
use std::time::Duration;

/// Handovers boot a second server beside each map; two at a time keeps the 47 GiB VPS out of swap.
pub const HANDOVER_CONCURRENCY: usize = 2;
pub const RCON_CHECK_ATTEMPTS: usize = 3;
pub const RCON_CHECK_GAP: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    InPlace,
    Handover,
}

#[derive(Debug, Clone)]
pub struct TargetState {
    pub label: String,
    pub players: usize,
    pub needed: Vec<String>,
    pub mode: ApplyMode,
    /// No live change of its own is still inside its crash window (no pending-change.json).
    pub settled: bool,
}

impl TargetState {
    /// Already runs every changing artifact, past its crash window, with nobody on: it has proven them.
    pub fn proves(&self) -> bool {
        self.needed.is_empty() && self.settled && self.players == 0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RolloutPlan {
    pub canaries: Vec<String>,
    pub in_place: Vec<String>,
    pub handover: Vec<String>,
    pub current: Vec<String>,
    /// The empty map that already runs these artifacts and stands in for a canary.
    pub proven_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackAction {
    NoRestartNeeded,
    TryHotSwapThenRestart,
    Restart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptCheck {
    Pending,
    Loaded { generation: u64 },
    Failed(String),
}

/// Orders target maps into canary candidates (empty maps, explicit canary first) and the rest.
/// With no empty map the least-populated map is the canary: a hot swap or a seamless handover
/// keeps its players on, so waiting for a map to empty is never the plan.
pub fn plan_canary_order(
    targets: &[(String, usize)],
    explicit_canary: Option<&str>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut first: Vec<String> = targets.iter().filter(|(_, p)| *p == 0).map(|(m, _)| m.clone()).collect();
    let mut populated: Vec<(String, usize)> = targets.iter().filter(|(_, p)| *p > 0).cloned().collect();
    if let Some(can) = explicit_canary {
        if let Some(pos) = first.iter().position(|m| m == can) {
            let chosen = first.remove(pos);
            first.insert(0, chosen);
        } else if let Some(pos) = populated.iter().position(|(m, _)| m == can) {
            first.insert(0, populated.remove(pos).0);
        } else {
            return Err(format!("REFUSED: canary map '{can}' is not among the running target maps"));
        }
    }
    if first.is_empty() {
        if let Some(pos) = populated.iter().enumerate().min_by_key(|(_, (_, p))| *p).map(|(i, _)| i) {
            first.push(populated.remove(pos).0);
        }
    }
    Ok((first, populated.into_iter().map(|(m, _)| m).collect()))
}

pub fn hotswap_receipt_matches(receipt: Option<&Value>, expected_hash: &str, pid: Option<u32>) -> bool {
    let Some(v) = receipt else { return false };
    if expected_hash.is_empty() {
        return false;
    }
    let same_pid = pid.is_none_or(|p| v["pid"].as_u64() == Some(p as u64));
    same_pid && v["ok"].as_bool() == Some(true) && v["sha256"].as_str() == Some(expected_hash)
}

pub fn hotswap_receipt_needs_reload(receipt: Option<&Value>, expected_hash: &str, pid: Option<u32>) -> bool {
    if expected_hash.is_empty() {
        return false;
    }
    receipt.is_some_and(|v| {
        pid.is_none_or(|p| v["pid"].as_u64() == Some(p as u64))
            && (v["ok"].as_bool() != Some(true) || v["sha256"].as_str() != Some(expected_hash))
    })
}

pub fn check_hotswap_receipt(
    receipt: &Value,
    prev_receipt: Option<&Value>,
    expected_hash: &str,
    pid: Option<u32>,
) -> ReceiptCheck {
    let same_pid = pid.is_none_or(|p| receipt["pid"].as_u64() == Some(p as u64));
    if !same_pid || receipt["sha256"].as_str() != Some(expected_hash) {
        return ReceiptCheck::Pending;
    }
    if receipt["ok"].as_bool() == Some(false) {
        if prev_receipt == Some(receipt) {
            return ReceiptCheck::Pending;
        }
        let why = receipt["error"].as_str().unwrap_or("hot-swap failed");
        return ReceiptCheck::Failed(why.to_string());
    }
    let prev_gen = prev_receipt.and_then(|v| v["gen"].as_u64()).unwrap_or(0);
    let already_loaded = hotswap_receipt_matches(prev_receipt, expected_hash, pid);
    let generation = receipt["gen"].as_u64().unwrap_or(0);
    // A rewritten receipt for the same generation counts (e.g. after a failed rollback left ok:false).
    let rewritten = prev_receipt != Some(receipt);
    if receipt["ok"].as_bool() == Some(true) && (generation > prev_gen || already_loaded || rewritten) {
        return ReceiptCheck::Loaded { generation };
    }
    ReceiptCheck::Pending
}

pub fn library_is_current(staged_hash: &str, on_disk_hash: Option<&str>, receipt: Option<&Value>, pid: Option<u32>) -> bool {
    on_disk_hash == Some(staged_hash) && hotswap_receipt_matches(receipt, staged_hash, pid)
}

pub fn plan_apply_mode(needed: &[&str], host_hotswap: bool, new_arkfix_hotswap: bool) -> ApplyMode {
    if needed.contains(&"arkfix") && !(host_hotswap && new_arkfix_hotswap) {
        ApplyMode::Handover
    } else {
        ApplyMode::InPlace
    }
}

pub fn plan_arkfix_rollback(
    server_running: bool,
    arkfix_needs_reload: bool,
    host_supports_hotswap: bool,
    restored_supports_hotswap: bool,
) -> RollbackAction {
    if !server_running {
        return RollbackAction::Restart;
    }
    if !arkfix_needs_reload {
        return RollbackAction::NoRestartNeeded;
    }
    if host_supports_hotswap && restored_supports_hotswap {
        RollbackAction::TryHotSwapThenRestart
    } else {
        RollbackAction::Restart
    }
}

/// Orders a rollout: skips current maps, picks the fewest empty canaries covering every
/// changing kind, and splits the rest into in-place and handover waves. `witnesses` are the
/// running maps outside `--maps`: they are never changed, but one of them can be the proven canary.
/// Final gate rule: a proven canary (empty, settled, already current, in targets or witnesses)
/// stands in only when every changing map is populated; otherwise empty maps canary first and
/// any kind they do not cover canaries on the least-populated map needing it, players on.
pub fn plan_rollout(
    targets: &[TargetState],
    witnesses: &[TargetState],
    explicit_canary: Option<&str>,
    require_canary: bool,
) -> Result<RolloutPlan, String> {
    let mut plan = RolloutPlan::default();
    let mut active: Vec<&TargetState> = Vec::new();
    for t in targets {
        if t.needed.is_empty() {
            plan.current.push(t.label.clone());
        } else {
            active.push(t);
        }
    }
    if active.is_empty() {
        return Ok(plan);
    }
    let counts: Vec<(String, usize)> = active.iter().map(|t| (t.label.clone(), t.players)).collect();
    // An empty map already running exactly these artifacts past its crash window has proven them; it
    // counts as the canary (otherwise updating every empty map first leaves populated maps unreachable,
    // Dec 13). It may sit outside `--maps` (`--maps TheIsland` alone was refused while 5 empty maps ran
    // the build). Applies only when no changing map is empty; otherwise the normal canary choice stands.
    let proven_by = if counts.iter().all(|(_, n)| *n > 0) {
        targets.iter().chain(witnesses).find(|t| t.proves()).map(|t| t.label.clone())
    } else {
        None
    };
    let proven_canary = proven_by.is_some();
    plan.proven_by = proven_by;
    let (empty, populated) = if require_canary && !proven_canary {
        plan_canary_order(&counts, explicit_canary)?
    } else {
        let (e, p): (Vec<_>, Vec<_>) = counts.into_iter().partition(|(_, n)| *n == 0);
        (e.into_iter().map(|(m, _)| m).collect(), p.into_iter().map(|(m, _)| m).collect())
    };
    let by_label = |l: &str| active.iter().find(|t| t.label == l).copied();
    let mut uncovered: Vec<&str> = Vec::new();
    for t in &active {
        for k in &t.needed {
            if !uncovered.contains(&k.as_str()) {
                uncovered.push(k);
            }
        }
    }
    let mut rest: Vec<String> = Vec::new();
    for label in &empty {
        let Some(t) = by_label(label) else { continue };
        if t.needed.iter().any(|k| uncovered.contains(&k.as_str())) {
            uncovered.retain(|k| !t.needed.iter().any(|n| n == k));
            plan.canaries.push(label.clone());
        } else {
            rest.push(label.clone());
        }
    }
    // A kind no empty canary covers goes first on the least-populated map that needs it (players stay on).
    let mut populated = populated;
    while require_canary && !proven_canary {
        let Some(pos) = populated
            .iter()
            .enumerate()
            .filter_map(|(i, l)| by_label(l).filter(|t| t.needed.iter().any(|k| uncovered.contains(&k.as_str()))).map(|t| (i, t.players)))
            .min_by_key(|(_, p)| *p)
            .map(|(i, _)| i)
        else {
            break;
        };
        let label = populated.remove(pos);
        if let Some(t) = by_label(&label) {
            uncovered.retain(|k| !t.needed.iter().any(|n| n == k));
        }
        plan.canaries.push(label);
    }
    rest.extend(populated);
    for label in rest {
        match by_label(&label).map(|t| t.mode) {
            Some(ApplyMode::Handover) => plan.handover.push(label),
            _ => plan.in_place.push(label),
        }
    }
    Ok(plan)
}

/// Runs `f` over `items` on at most `limit` threads at once, preserving item order.
pub fn run_bounded<T: Sync, R: Send>(items: &[T], limit: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out: std::sync::Mutex<Vec<Option<R>>> = std::sync::Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..limit.max(1).min(items.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    out.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    out.into_inner().unwrap().into_iter().map(|r| r.expect("every item ran")).collect()
}

pub fn retry_rcon<T>(
    attempts: usize,
    gap: Duration,
    mut sleep: impl FnMut(Duration),
    mut f: impl FnMut(usize) -> Result<T, String>,
) -> Result<T, String> {
    let attempts = attempts.max(1);
    let mut last = String::new();
    for i in 0..attempts {
        match f(i) {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
        if i + 1 < attempts {
            sleep(gap);
        }
    }
    Err(format!("{attempts} attempt(s) failed, last: {last}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::sha256::bytes_have_hotswap_symbols;
    use serde_json::json;

    fn st(label: &str, players: usize, needed: &[&str], mode: ApplyMode) -> TargetState {
        TargetState { label: label.into(), players, needed: needed.iter().map(|s| s.to_string()).collect(), mode, settled: true }
    }

    #[test]
    fn canary_planner_puts_empty_maps_first_and_never_waits_for_players_to_leave() {
        let targets = vec![("TheIsland".into(), 2), ("Ragnarok".into(), 0), ("Extinction".into(), 0)];
        let (empty, pop) = plan_canary_order(&targets, None).unwrap();
        assert_eq!(empty, vec!["Ragnarok", "Extinction"]);
        assert_eq!(pop, vec!["TheIsland"]);

        let (empty2, _) = plan_canary_order(&targets, Some("Extinction")).unwrap();
        assert_eq!(empty2, vec!["Extinction", "Ragnarok"]);

        let (first, rest) = plan_canary_order(&targets, Some("TheIsland")).unwrap();
        assert_eq!((first, rest), (vec!["TheIsland".to_string(), "Ragnarok".into(), "Extinction".into()], vec![]));
        let busy = vec![("TheIsland".into(), 3), ("Ragnarok".into(), 1), ("Gen2".into(), 2)];
        let (first, rest) = plan_canary_order(&busy, None).unwrap();
        assert_eq!(first, vec!["Ragnarok"], "least-populated map goes first");
        assert_eq!(rest, vec!["TheIsland", "Gen2"]);
        assert!(plan_canary_order(&targets, Some("Valguero")).is_err());
    }

    #[test]
    fn arkfix_rollback_decision_restarts_when_restored_binary_lacks_hotswap() {
        let hotswap_so = b"\x7fELF\0arkfix_host_v1\0arkfix_activate_v1\0arkfix_deactivate_v1\0";
        let pre_hotswap_so = b"\x7fELF\0arkfix_enabled\0arkfix_mask\0";
        assert!(bytes_have_hotswap_symbols(hotswap_so));
        assert!(!bytes_have_hotswap_symbols(pre_hotswap_so));
        assert!(!bytes_have_hotswap_symbols(b"\0arkfix_activate_v1\0"));

        assert_eq!(plan_arkfix_rollback(true, true, true, false), RollbackAction::Restart);
        assert_eq!(plan_arkfix_rollback(true, true, true, true), RollbackAction::TryHotSwapThenRestart);
        assert_eq!(plan_arkfix_rollback(true, true, false, true), RollbackAction::Restart);
        assert_eq!(plan_arkfix_rollback(false, false, true, true), RollbackAction::Restart);
        assert_eq!(plan_arkfix_rollback(true, false, true, false), RollbackAction::NoRestartNeeded);

        let prev = json!({"pid": 1234, "sha256": "94240a161a18", "gen": 1, "ok": true, "hot_swap": true});
        let failed = json!({
            "pid": 1234, "sha256": "1f219f89", "gen": 1, "ok": false, "hot_swap": true,
            "error": "missing arkfix_activate_v1 / arkfix_deactivate_v1"
        });
        assert!(hotswap_receipt_needs_reload(Some(&failed), "1f219f89", Some(1234)));
        assert!(!hotswap_receipt_matches(Some(&failed), "1f219f89", Some(1234)));
        assert_eq!(
            check_hotswap_receipt(&failed, Some(&prev), "1f219f89", Some(1234)),
            ReceiptCheck::Failed("missing arkfix_activate_v1 / arkfix_deactivate_v1".into())
        );
        assert_eq!(check_hotswap_receipt(&failed, Some(&failed), "1f219f89", Some(1234)), ReceiptCheck::Pending);
        let ok_gen2 = json!({"pid": 1234, "sha256": "abcdef012345", "gen": 2, "ok": true, "hot_swap": true});
        assert_eq!(check_hotswap_receipt(&ok_gen2, Some(&prev), "abcdef012345", Some(1234)), ReceiptCheck::Loaded { generation: 2 });
        assert!(hotswap_receipt_matches(Some(&ok_gen2), "abcdef012345", Some(1234)));
        assert!(!hotswap_receipt_needs_reload(Some(&ok_gen2), "abcdef012345", Some(1234)));
    }

    #[test]
    fn unchanged_libraries_are_skipped_only_when_the_running_process_confirmed_them() {
        let receipt = json!({"pid": 77, "sha256": "aaa", "gen": 3, "ok": true});
        assert!(library_is_current("aaa", Some("aaa"), Some(&receipt), Some(77)));
        assert!(!library_is_current("bbb", Some("aaa"), Some(&receipt), Some(77)));
        let failed = json!({"pid": 77, "sha256": "aaa", "gen": 3, "ok": false});
        assert!(!library_is_current("aaa", Some("aaa"), Some(&failed), Some(77)));
        assert!(!library_is_current("aaa", Some("aaa"), Some(&receipt), Some(78)));
        assert!(!library_is_current("aaa", Some("aaa"), None, Some(77)));
        assert!(!library_is_current("aaa", None, Some(&receipt), Some(77)));
    }

    #[test]
    fn only_arkfix_without_hotswap_on_both_sides_needs_a_handover() {
        assert_eq!(plan_apply_mode(&["livemods"], false, false), ApplyMode::InPlace);
        assert_eq!(plan_apply_mode(&["livemods", "arkfix"], true, true), ApplyMode::InPlace);
        assert_eq!(plan_apply_mode(&["arkfix"], false, true), ApplyMode::Handover);
        assert_eq!(plan_apply_mode(&["arkfix"], true, false), ApplyMode::Handover);
        assert_eq!(plan_apply_mode(&[], false, false), ApplyMode::InPlace);
    }

    #[test]
    fn unified_rollout_one_canary_then_everything_else_at_once() {
        let targets = vec![
            st("TheIsland", 0, &["livemods", "arkfix"], ApplyMode::InPlace),
            st("Ragnarok", 3, &["livemods", "arkfix"], ApplyMode::InPlace),
            st("Aberration", 0, &[], ApplyMode::InPlace),
            st("Extinction", 1, &["livemods"], ApplyMode::InPlace),
            st("Genesis", 0, &["arkfix"], ApplyMode::Handover),
            st("Gen2", 2, &["arkfix", "livemods"], ApplyMode::Handover),
        ];
        let p = plan_rollout(&targets, &[], None, true).unwrap();
        assert_eq!(p.canaries, vec!["TheIsland"]);
        assert_eq!(p.current, vec!["Aberration"]);
        assert_eq!(p.in_place, vec!["Ragnarok", "Extinction"]);
        assert_eq!(p.handover, vec!["Genesis", "Gen2"]);

        let p = plan_rollout(&targets, &[], Some("Genesis"), true).unwrap();
        assert_eq!(p.canaries, vec!["Genesis", "TheIsland"]);
        assert!(p.handover.iter().all(|m| m != "Genesis"));
    }

    #[test]
    fn canaries_cover_every_changing_kind_with_a_populated_map_when_no_empty_one_can() {
        let targets = vec![
            st("TheIsland", 0, &["livemods"], ApplyMode::InPlace),
            st("Genesis", 0, &["arkfix"], ApplyMode::InPlace),
            st("Ragnarok", 4, &["livemods", "arkfix"], ApplyMode::InPlace),
        ];
        let p = plan_rollout(&targets, &[], None, true).unwrap();
        assert_eq!(p.canaries, vec!["TheIsland", "Genesis"]);
        assert_eq!(p.in_place, vec!["Ragnarok"]);

        let targets = vec![
            st("TheIsland", 0, &["livemods"], ApplyMode::InPlace),
            st("Ragnarok", 4, &["livemods", "arkfix"], ApplyMode::InPlace),
        ];
        let p = plan_rollout(&targets, &[], None, true).unwrap();
        assert_eq!(p.canaries, vec!["TheIsland", "Ragnarok"], "Ragnarok canaries arkfix with its players on; no proven witness, so a populated map canaries through handover/hot swap");
        assert!(p.in_place.is_empty());

        let targets = vec![st("testmap:tm", 1, &["arkfix"], ApplyMode::InPlace)];
        let p = plan_rollout(&targets, &[], None, false).unwrap();
        assert!(p.canaries.is_empty());
        assert_eq!(p.in_place, vec!["testmap:tm"]);

        let targets = vec![st("Ragnarok", 4, &[], ApplyMode::InPlace)];
        assert_eq!(plan_rollout(&targets, &[], None, true).unwrap().current, vec!["Ragnarok"]);
        // Every empty map already runs these artifacts: one of them is the proven canary.
        let targets = vec![
            st("Extinction", 0, &[], ApplyMode::InPlace),
            st("TheIsland", 1, &["livemods", "arkfix"], ApplyMode::InPlace),
        ];
        let p = plan_rollout(&targets, &[], None, true).unwrap();
        assert_eq!(p.in_place, vec!["TheIsland"]);
        let busy_current = vec![
            st("Extinction", 2, &[], ApplyMode::InPlace),
            st("TheIsland", 1, &["arkfix"], ApplyMode::InPlace),
            st("Gen2", 3, &["arkfix"], ApplyMode::Handover),
        ];
        let p = plan_rollout(&busy_current, &[], None, true).unwrap();
        assert_eq!(p.canaries, vec!["TheIsland"], "a populated current map proves nothing; the least-populated changing map canaries with players on");
        assert_eq!(p.handover, vec!["Gen2"]);
        assert_eq!(p.proven_by, None);
    }

    #[test]
    fn a_proven_witness_is_the_canary_when_empty_and_settled_else_a_populated_map_canaries_through_handover() {
        let island = [st("TheIsland", 1, &["livemods", "arkfix"], ApplyMode::InPlace)];
        let p = plan_rollout(&island, &[], None, true).unwrap();
        assert_eq!(p.canaries, vec!["TheIsland"], "--maps TheIsland alone: no proven witness, so the populated map canaries itself");
        assert_eq!(p.proven_by, None);

        let witnesses = [st("Ragnarok", 2, &[], ApplyMode::InPlace), st("Extinction", 0, &[], ApplyMode::InPlace)];
        let p = plan_rollout(&island, &witnesses, None, true).unwrap();
        assert_eq!(p.in_place, vec!["TheIsland"]);
        assert_eq!(p.proven_by.as_deref(), Some("Extinction"), "an empty settled witness is the proven canary, ahead of any populated canary");
        assert!(p.current.is_empty(), "witnesses are never reported as targets");

        let mut fresh = st("Extinction", 0, &[], ApplyMode::InPlace);
        fresh.settled = false;
        let p = plan_rollout(&island, &[fresh], None, true).unwrap();
        assert_eq!(p.proven_by, None, "a map still in its crash window proves nothing");
        assert_eq!(p.canaries, vec!["TheIsland"]);

        let old_build = [st("Extinction", 0, &["arkfix"], ApplyMode::InPlace)];
        let p = plan_rollout(&island, &old_build, None, true).unwrap();
        assert_eq!(p.proven_by, None, "a witness without the artifacts proves nothing");
        assert_eq!(p.canaries, vec!["TheIsland"]);

        let with_empty = [st("TheIsland", 1, &["arkfix"], ApplyMode::InPlace), st("Gen2", 0, &["arkfix"], ApplyMode::InPlace)];
        let p = plan_rollout(&with_empty, &witnesses, None, true).unwrap();
        assert_eq!(p.canaries, vec!["Gen2"], "an empty changing map is still the canary");
        assert_eq!(p.proven_by, None);
    }

    #[test]
    fn run_bounded_enforces_exact_concurrency_limit_and_preserves_order() {
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Barrier(2) proves two workers actually run concurrently while peak never exceeds 2.
        let live = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let first_wave = Barrier::new(HANDOVER_CONCURRENCY);
        let items: Vec<usize> = (0..5).collect();
        let out = run_bounded(&items, HANDOVER_CONCURRENCY, |&i| {
            let now = live.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            if i < HANDOVER_CONCURRENCY {
                first_wave.wait();
            }
            live.fetch_sub(1, Ordering::SeqCst);
            i * 10
        });
        assert_eq!(out, vec![0, 10, 20, 30, 40]);
        assert_eq!(peak.load(Ordering::SeqCst), HANDOVER_CONCURRENCY);

        // Unbounded wave runs all 5 together.
        let all_wave = Barrier::new(5);
        let all_peak = AtomicUsize::new(0);
        let all_live = AtomicUsize::new(0);
        let out2 = run_bounded(&items, usize::MAX, |&i| {
            let now = all_live.fetch_add(1, Ordering::SeqCst) + 1;
            all_peak.fetch_max(now, Ordering::SeqCst);
            all_wave.wait();
            all_live.fetch_sub(1, Ordering::SeqCst);
            i
        });
        assert_eq!(out2, items);
        assert_eq!(all_peak.load(Ordering::SeqCst), 5);
        assert!(run_bounded::<usize, usize>(&[], 2, |&x| x).is_empty());
    }

    #[test]
    fn rcon_check_retries_a_slow_answer_before_calling_the_server_dead() {
        let mut slept = Vec::new();
        let mut calls = 0;
        let r = retry_rcon(RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, |d| slept.push(d), |_| {
            calls += 1;
            if calls < 3 { Err("timed out".to_string()) } else { Ok(2usize) }
        });
        assert_eq!(r, Ok(2));
        assert_eq!(slept, vec![RCON_CHECK_GAP, RCON_CHECK_GAP]);

        slept.clear();
        let r: Result<usize, String> = retry_rcon(RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, |d| slept.push(d), |i| Err(format!("refused {i}")));
        assert_eq!(r.unwrap_err(), "3 attempt(s) failed, last: refused 2");
        assert_eq!(slept.len(), 2);
    }

    #[test]
    fn rewritten_receipt_for_the_running_build_confirms_a_same_hash_promote() {
        let prev = json!({"pid": 9, "sha256": "94240a161a18", "gen": 4, "ok": false, "ticks": 100, "at": 1});
        let refreshed = json!({"pid": 9, "sha256": "94240a161a18", "gen": 4, "ok": true, "ticks": 180, "at": 2});
        assert_eq!(check_hotswap_receipt(&refreshed, Some(&prev), "94240a161a18", Some(9)), ReceiptCheck::Loaded { generation: 4 });
        assert_eq!(check_hotswap_receipt(&prev, Some(&prev), "94240a161a18", Some(9)), ReceiptCheck::Pending);
        assert_eq!(check_hotswap_receipt(&refreshed, Some(&prev), "94240a161a18", Some(10)), ReceiptCheck::Pending);
    }
}
