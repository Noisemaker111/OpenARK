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
    NeedsRestart(String),
}

pub fn plan(active: &[u64], wanted: &[u64]) -> Plan {
    if let Some(gone) = active.iter().find(|id| !wanted.contains(id)) {
        return Plan::NeedsRestart(format!("mod {gone} would be removed"));
    }
    let kept: Vec<u64> = wanted.iter().copied().filter(|id| active.contains(id)).collect();
    if kept != active {
        return Plan::NeedsRestart("loaded mods would change order".into());
    }
    let new: Vec<u64> = wanted.iter().copied().filter(|id| !active.contains(id)).collect();
    if new.is_empty() { Plan::Nothing } else { Plan::Add(new) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_additions_at_the_end_or_between_are_live() {
        assert_eq!(plan(&[1, 2], &[1, 2]), Plan::Nothing);
        assert_eq!(plan(&[], &[5]), Plan::Add(vec![5]));
        assert_eq!(plan(&[1, 2], &[1, 3, 2]), Plan::Add(vec![3]));
        assert!(matches!(plan(&[1, 2], &[2, 1]), Plan::NeedsRestart(_)));
        assert!(matches!(plan(&[1, 2], &[1]), Plan::NeedsRestart(_)));
        assert_eq!(parse("1404697612\n731604991, 1404697612\n#x"), vec![1404697612, 731604991]);
    }
}
