//! What a wanted mod list means for a map that already has some loaded.

pub fn parse(text: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for id in text.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|s| s.trim().parse::<u64>().ok()) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// What a wanted list means for a map that has `active` loaded.
#[derive(Debug, PartialEq)]
pub enum Plan {
    Nothing,
    Add(Vec<u64>),
    Disable(Vec<u64>),
    NeedsRestart(String),
}

pub fn plan(active: &[u64], wanted: &[u64]) -> Plan {
    let kept_active: Vec<u64> = active.iter().copied().filter(|id| wanted.contains(id)).collect();
    let kept_wanted: Vec<u64> = wanted.iter().copied().filter(|id| active.contains(id)).collect();
    if kept_active != kept_wanted {
        return Plan::NeedsRestart("loaded mods would change order".into());
    }
    let removed: Vec<u64> = active.iter().copied().filter(|id| !wanted.contains(id)).collect();
    if !removed.is_empty() {
        return Plan::Disable(removed);
    }
    let new: Vec<u64> = wanted.iter().copied().filter(|id| !active.contains(id)).collect();
    if new.is_empty() { Plan::Nothing } else { Plan::Add(new) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_live_additions_removals_and_reorders() {
        assert_eq!(plan(&[1, 2], &[1, 2]), Plan::Nothing);
        assert_eq!(plan(&[], &[5]), Plan::Add(vec![5]));
        assert_eq!(plan(&[1, 2], &[1, 3, 2]), Plan::Add(vec![3]));
        assert_eq!(plan(&[1, 2], &[1]), Plan::Disable(vec![2]));
        assert_eq!(plan(&[1, 2863707757, 3], &[1, 3]), Plan::Disable(vec![2863707757]));
        assert_eq!(plan(&[2863707757], &[]), Plan::Disable(vec![2863707757]));
        // Simultaneous remove + add disables removed mods first, then adds on the next plan pass.
        assert_eq!(plan(&[1, 2], &[1, 3]), Plan::Disable(vec![2]));
        assert!(matches!(plan(&[1, 2], &[2, 1]), Plan::NeedsRestart(_)));
        assert!(matches!(plan(&[1, 2, 3], &[3, 1]), Plan::NeedsRestart(_)));
        assert_eq!(parse("1404697612\n731604991, 1404697612\n#x"), vec![1404697612, 731604991]);
    }
}
