//! Advertises every active mod in Steam `A2S_RULES`, not just the first four.
//!
//! ARK's own `FOnlineSessionSteam::UpdatePublishedSettings` publishes only `MOD0_s..MOD3_s`.
//! Measured 2026-12-13 on all 6 cluster maps: maps booted with 6 `ActiveMods` and maps with 7
//! after a live add both answered exactly `MOD0_s..MOD3_s`. Clients (Tiny's modsync, the
//! installer's `mods status`) read that list to fetch mods before joining, so mod 5+ was never
//! fetched and the join sat in ARK's own "Installing 1 mod" until the 65 s connection timeout.
//!
//! This module writes `MOD4_s..MOD<n-1>_s` from `FPackageName::ActiveMods` with ARK's own value
//! format (`<id>:<GUID>`, the `.mod` file's GUID as 32 upper-case hex digits). It re-asserts them
//! every [`REFRESH_EVERY`] and for a burst of passes after any `UpdatePublishedSession`, because
//! that call runs `ClearAllKeyValues` and republishes only ARK's four.
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// How many `MOD<n>_s` keys ARK itself publishes (see module docs).
pub const ARK_PUBLISHED_MODS: usize = 4;
#[cfg(target_os = "linux")]
const REFRESH_EVERY: Duration = Duration::from_secs(5);
/// 100 ms passes to re-assert after an `UpdatePublishedSession` (its clear is asynchronous).
#[cfg(target_os = "linux")]
const FORCE_PASSES: u8 = 10;

/// ARK's `MOD<n>_s` value: `<id>:<GUID>`, or just `<id>` when the GUID is unknown (all zero);
/// clients read only the id before `:`.
pub fn rule_value(id: u64, guid: [u32; 4]) -> String {
    if guid == [0; 4] {
        id.to_string()
    } else {
        format!("{id}:{:08X}{:08X}{:08X}{:08X}", guid[0], guid[1], guid[2], guid[3])
    }
}

/// The `MOD<n>_s` keys ARK leaves out, for `active` in load order.
pub fn extra_rules(active: &[(u64, [u32; 4])]) -> Vec<(String, String)> {
    active
        .iter()
        .enumerate()
        .skip(ARK_PUBLISHED_MODS)
        .map(|(n, &(id, guid))| (format!("MOD{n}_s"), rule_value(id, guid)))
        .collect()
}

/// What a pass does with the extra keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing changed and no refresh is due.
    Idle,
    /// (Re)write every extra key.
    Write,
    /// Fewer extra keys than were published: Steam has no per-key delete, so republish the
    /// session (clears every key, ARK rewrites its own) and then write the extras.
    Republish,
}

/// Pure decision for one pass: `published` is how many extra keys the last write set.
pub fn decide(published: usize, now_extra: usize, changed: bool, refresh_due: bool) -> Step {
    if now_extra < published {
        Step::Republish
    } else if now_extra > 0 && (changed || refresh_due) {
        Step::Write
    } else {
        Step::Idle
    }
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use ark_server_abi::world::{active_mod_guids, update_published_session};
    use std::cell::RefCell;

    #[derive(Default)]
    struct State {
        last: Vec<(String, String)>,
        last_write: Option<Instant>,
        force: u8,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    /// Arms a burst of re-asserts; call right after anything that ran `UpdatePublishedSession`.
    pub fn force_refresh() {
        STATE.with(|s| s.borrow_mut().force = FORCE_PASSES);
    }

    /// One 100 ms pass on the game thread.
    pub fn tick(gm: usize, now: Instant) {
        let rules = extra_rules(&active_mod_guids());
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            let forced = st.force > 0;
            st.force = st.force.saturating_sub(1);
            let due = forced || st.last_write.is_none_or(|t| now.duration_since(t) >= REFRESH_EVERY);
            match decide(st.last.len(), rules.len(), rules != st.last, due) {
                Step::Idle => return,
                Step::Republish => {
                    match update_published_session(gm) {
                        Ok(()) => eprintln!(
                            "livemods: A2S mod list shrank to {} extra keys; republished the session",
                            rules.len()
                        ),
                        Err(why) => eprintln!("livemods: A2S mod list republish skipped ({why})"),
                    }
                    let _ = crate::payload_ver::force_refresh();
                    let _ = crate::stream_origin::force_refresh();
                    st.force = FORCE_PASSES;
                }
                Step::Write => {}
            }
            let mut ok = true;
            for (k, v) in &rules {
                ok &= unsafe { crate::payload_ver::set_steam_key_value(k, v) };
            }
            if rules != st.last {
                let keys: Vec<&str> = rules.iter().map(|(k, _)| k.as_str()).collect();
                eprintln!(
                    "livemods: advertising {} more mods in A2S_RULES [{}] (ok={ok})",
                    rules.len(),
                    keys.join(",")
                );
            }
            st.last = rules;
            st.last_write = Some(now);
        });
    }
}

#[cfg(target_os = "linux")]
pub use live::{force_refresh, tick};

#[cfg(test)]
mod tests {
    use super::*;

    const S_PLUS: (u64, [u32; 4]) = (731604991, [0xE3E2E416, 0x44CFFFCC, 0x8E42AA8B, 0x8D748948]);

    fn island() -> Vec<(u64, [u32; 4])> {
        // The Island's ActiveMods on 2026-12-13 after the live add of Structures Plus.
        vec![
            (1404697612, [0x87CB9E1D, 0x490C5FA6, 0xD4F255B2, 0x952F8302]),
            (1967741708, [1; 4]),
            (1428596566, [2; 4]),
            (569786012, [3; 4]),
            (761535755, [0xAD6DBD15, 0x49217D31, 0xD820AD8F, 0x8E7E6F14]),
            (562231559, [0xC8BD5725, 0x43FF18AE, 0x042354AA, 0x1F5E852F]),
            S_PLUS,
        ]
    }

    #[test]
    fn formats_values_like_arks_own_mod0() {
        // ARK's live MOD0_s on The Island: 1404697612:87CB9E1D490C5FA6D4F255B2952F8302.
        assert_eq!(
            rule_value(1404697612, [0x87CB9E1D, 0x490C5FA6, 0xD4F255B2, 0x952F8302]),
            "1404697612:87CB9E1D490C5FA6D4F255B2952F8302"
        );
        assert_eq!(rule_value(S_PLUS.0, S_PLUS.1), "731604991:E3E2E41644CFFFCC8E42AA8B8D748948");
        assert_eq!(rule_value(42, [0; 4]), "42", "unknown GUID still advertises the id");
    }

    #[test]
    fn island_with_seven_mods_advertises_the_three_ark_leaves_out() {
        let extra = extra_rules(&island());
        let keys: Vec<&str> = extra.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["MOD4_s", "MOD5_s", "MOD6_s"]);
        assert_eq!(extra[2].1, "731604991:E3E2E41644CFFFCC8E42AA8B8D748948");
        assert!(extra_rules(&island()[..4]).is_empty(), "four or fewer: ARK covers them");
        assert!(extra_rules(&[]).is_empty());
    }

    #[test]
    fn decide_writes_on_change_or_refresh_and_republishes_on_shrink() {
        assert_eq!(decide(0, 0, false, true), Step::Idle, "nothing extra to publish");
        assert_eq!(decide(0, 3, true, false), Step::Write, "live add of mods 5-7");
        assert_eq!(decide(3, 3, false, false), Step::Idle);
        assert_eq!(decide(3, 3, false, true), Step::Write, "periodic re-assert after ClearAllKeyValues");
        assert_eq!(decide(3, 2, true, false), Step::Republish, "removal leaves a stale MOD6_s");
        assert_eq!(decide(1, 0, true, false), Step::Republish, "back to four mods");
    }
}
