//! The tame radial: hold the ping key while aiming at one of your own tames and its stock
//! commands open as a wheel. Pure (the reads and calls are in `game.rs`).
//!
//! The commands are exactly the ones ARK's own E-hold radial shows for that dino:
//! `AActor::GetMultiUseEntries(pc, entries)` fills them (labels, use index, sub-menu category),
//! and a pick runs ARK's own select path, `AShooterPlayerController::ActivateMultiUseSelection`
//! (pdbscan, 2026-12-14): `ClientDoMultiUse(target, UseIndex)` for client-only entries (sub-menu
//! openers), otherwise the `ServerMultiUse(target, UseIndex)` RPC, which the server checks with the
//! dino's own `TryMultiUse` as for a stock pick. Sub-menus are `WheelCategory` values: a client-only
//! pick changes `AShooterPlayerController::ViewingWheelCategory` and the wheel shows that category.
//! Entries ARK makes you hold to confirm (`DefaultEntryActivationTimer > 0`: release, demolish)
//! are left out, so a flick of the mouse can never do them.

/// Most slices a tame wheel shows (ARK orders entries by `Priority`).
pub const MAX_SLICES: usize = 12;

/// One stock command as read from an `FMultiUseEntry`.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub use_index: i32,
    pub label: String,
    pub priority: i32,
    pub category: i32,
    pub hidden: bool,
    pub disabled: bool,
    pub client_only: bool,
    /// Hold-to-confirm in ARK's radial (`DefaultEntryActivationTimer > 0`).
    pub hold_to_confirm: bool,
    /// `ForComponent` (the target the select path uses when set), 0 for the dino itself.
    pub component: usize,
}

/// What the wheel shows for `category`: visible, not hold-to-confirm, labelled, highest priority
/// first (ties keep ARK's order), at most [`MAX_SLICES`].
pub fn visible(cmds: &[Command], category: i32) -> Vec<Command> {
    let mut out: Vec<Command> = cmds
        .iter()
        .filter(|c| c.category == category && !c.hidden && !c.hold_to_confirm && !c.label.trim().is_empty())
        .cloned()
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.priority));
    out.truncate(MAX_SLICES);
    out
}

/// The tame's name for the wheel title: its given name, else the species.
pub fn title(tamed_name: &str, species: &str) -> String {
    let name = if tamed_name.trim().is_empty() { species.trim() } else { tamed_name.trim() };
    if name.is_empty() { "YOUR TAME".into() } else { name.to_uppercase() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(idx: i32, label: &str, prio: i32, cat: i32) -> Command {
        Command {
            use_index: idx,
            label: label.into(),
            priority: prio,
            category: cat,
            hidden: false,
            disabled: false,
            client_only: false,
            hold_to_confirm: false,
            component: 0,
        }
    }

    #[test]
    fn shows_the_current_category_by_priority_without_hold_to_confirm_entries() {
        let mut release = cmd(9, "Release Into Wild", 0, 0);
        release.hold_to_confirm = true;
        let mut hidden = cmd(8, "Debug", 5, 0);
        hidden.hidden = true;
        let cmds = vec![
            cmd(1, "Access Inventory", 1, 0),
            cmd(2, "Ride", 10, 0),
            release,
            hidden,
            cmd(3, "Aggressive", 0, 2),
            cmd(4, "Pet", 1, 0),
            cmd(5, "  ", 1, 0),
        ];
        let top: Vec<String> = visible(&cmds, 0).into_iter().map(|c| c.label).collect();
        assert_eq!(top, vec!["Ride", "Access Inventory", "Pet"]);
        let sub: Vec<i32> = visible(&cmds, 2).iter().map(|c| c.use_index).collect();
        assert_eq!(sub, vec![3]);
    }

    #[test]
    fn caps_the_slice_count_and_names_the_tame() {
        let many: Vec<Command> = (0..30).map(|i| cmd(i, "Cmd", i, 0)).collect();
        let v = visible(&many, 0);
        assert_eq!(v.len(), MAX_SLICES);
        assert_eq!(v[0].use_index, 29, "highest priority first");
        assert_eq!(title("Rexy", "Rex"), "REXY");
        assert_eq!(title(" ", "Raptor"), "RAPTOR");
        assert_eq!(title("", ""), "YOUR TAME");
    }
}
