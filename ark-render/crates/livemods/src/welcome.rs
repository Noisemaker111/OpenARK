//! Welcome back join greeting: sends each newly joined player a server chat message
//! (`ClientServerChatDirectMessage`) greeting them by character name once it is populated.
use std::collections::HashSet;
use std::hash::Hash;

/// Soft teal-green RGB(A) color for the server greeting line (matches `skin_wardrobe::send_hud_notice`).
pub const GREETING_COLOR: [f64; 4] = [0.45, 0.92, 0.72, 1.0];

/// Formats the join greeting for `character_name`, or returns `None` while the name is still empty.
pub fn format_greeting(character_name: &str) -> Option<String> {
    let name = character_name.trim();
    if name.is_empty() {
        return None;
    }
    Some(format!("Welcome back, {name}!"))
}

/// Pure join tracker shared by the Linux runtime and cross-platform unit tests.
///
/// The first [`Self::update_with`] call seeds already-connected players without greeting them so a
/// live hot-swap of `liblivemods.so` never spams players who are already online. A newly joined
/// player is greeted once their character name is non-empty, and forgotten on disconnect so a
/// later rejoin greets them again.
pub struct JoinTracker<K> {
    initialized: bool,
    greeted: HashSet<K>,
}

impl<K> Default for JoinTracker<K> {
    fn default() -> Self {
        Self { initialized: false, greeted: HashSet::new() }
    }
}

impl<K: Copy + Eq + Hash> JoinTracker<K> {
    /// Updates connection state and returns `(player, greeting_message)` pairs to send.
    /// `name_of` is only invoked for connected players that have not been greeted yet.
    pub fn update_with<F>(&mut self, connected: &[K], mut name_of: F) -> Vec<(K, String)>
    where
        F: FnMut(K) -> String,
    {
        if !self.initialized {
            self.initialized = true;
            self.greeted.clear();
            self.greeted.extend(connected.iter().copied());
            return Vec::new();
        }
        let online: HashSet<K> = connected.iter().copied().collect();
        self.greeted.retain(|k| online.contains(k));

        let mut to_send = Vec::new();
        for &player in connected {
            if self.greeted.contains(&player) {
                continue;
            }
            if let Some(msg) = format_greeting(&name_of(player)) {
                self.greeted.insert(player);
                to_send.push((player, msg));
            }
        }
        to_send
    }

    /// Convenience wrapper over `(player, name)` slices.
    #[cfg(test)]
    pub fn update(&mut self, connected: &[(K, &str)]) -> Vec<(K, String)> {
        let keys: Vec<K> = connected.iter().map(|(k, _)| *k).collect();
        self.update_with(&keys, |k| {
            connected
                .iter()
                .find(|(ck, _)| *ck == k)
                .map(|(_, n)| (*n).to_string())
                .unwrap_or_default()
        })
    }

    /// Clears tracked state on module unload.
    pub fn reset(&mut self) {
        self.initialized = false;
        self.greeted.clear();
    }
}

#[cfg(target_os = "linux")]
pub use live::{deactivate, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::{GREETING_COLOR, JoinTracker};
    use crate::players::{self, Player};
    use ark_server_abi::reflect_call::{ReflectValue, call_ufunc};
    use std::cell::RefCell;

    thread_local! {
        static TRACKER: RefCell<JoinTracker<Player>> = RefCell::new(JoinTracker::default());
    }

    /// Sends a direct server chat message to one player via `AShooterPlayerController::ClientServerChatDirectMessage`.
    fn send_server_chat(pc: usize, msg: &str) -> Result<(), String> {
        let [r, g, b, a] = GREETING_COLOR;
        let color = ReflectValue::Struct {
            type_name: "LinearColor".into(),
            fields: vec![
                ("R".into(), ReflectValue::Float(r)),
                ("G".into(), ReflectValue::Float(g)),
                ("B".into(), ReflectValue::Float(b)),
                ("A".into(), ReflectValue::Float(a)),
            ],
        };
        call_ufunc(
            pc,
            "ClientServerChatDirectMessage",
            &[
                ("MessageText".into(), ReflectValue::Str(msg.to_string())),
                ("MessageColor".into(), color),
                ("bIsBold".into(), ReflectValue::Bool(false)),
            ],
            &[],
        )
        .map(|_| ())
    }

    /// Called on the 100 ms `livemods` pass; greets each newly joined player once.
    pub fn tick(on: &[Player]) {
        let to_send = TRACKER.with(|t| t.borrow_mut().update_with(on, players::name));
        for (player, msg) in to_send {
            match send_server_chat(player.pc, &msg) {
                Ok(()) => eprintln!("livemods/welcome: sent '{msg}' to {:#x}", player.pc),
                Err(e) => eprintln!("livemods/welcome: failed to send '{msg}' to {:#x}: {e}", player.pc),
            }
        }
    }

    /// Resets join tracking before hot-swapping out `liblivemods.so`.
    pub fn deactivate() {
        TRACKER.with(|t| t.borrow_mut().reset());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_greeting_trims_and_skips_empty_names() {
        assert_eq!(format_greeting(""), None);
        assert_eq!(format_greeting("   \t "), None);
        assert_eq!(format_greeting("Bob"), Some("Welcome back, Bob!".into()));
        assert_eq!(format_greeting("  Survivor Joe  "), Some("Welcome back, Survivor Joe!".into()));
    }

    #[test]
    fn tracker_seeds_existing_players_and_greets_new_joins_once() {
        let mut tracker = JoinTracker::default();

        // First pass simulates a live hot-swap while player 1 is already online: no greeting sent.
        assert!(tracker.update(&[(1u64, "Alice")]).is_empty());
        assert!(tracker.update(&[(1u64, "Alice")]).is_empty());

        // Player 2 joins with an empty name (loading): wait until name populates.
        assert!(tracker.update(&[(1, "Alice"), (2, "")]).is_empty());

        // Next pass has player 2's character name: greet exactly once.
        assert_eq!(
            tracker.update(&[(1, "Alice"), (2, "Bob")]),
            vec![(2, "Welcome back, Bob!".into())]
        );
        assert!(tracker.update(&[(1, "Alice"), (2, "Bob")]).is_empty());

        // Player 2 disconnects and later rejoins: greeted again.
        assert!(tracker.update(&[(1, "Alice")]).is_empty());
        assert_eq!(
            tracker.update(&[(1, "Alice"), (2, "Bob")]),
            vec![(2, "Welcome back, Bob!".into())]
        );
    }

    #[test]
    fn tracker_greets_first_joiner_on_empty_boot() {
        let mut tracker = JoinTracker::default();

        // Fresh server boot with zero players online.
        assert!(tracker.update(&[] as &[(u64, &str)]).is_empty());

        // First player joins and is greeted.
        assert_eq!(
            tracker.update(&[(10u64, "Survivor")]),
            vec![(10, "Welcome back, Survivor!".into())]
        );
    }
}
