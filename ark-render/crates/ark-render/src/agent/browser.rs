//! Pure helpers for the agent server-browser op (`BrowserList`): row filtering by search
//! text, the password-visibility rule, and merging the two browser searches (the game's
//! password checkbox is strict, so showing passworded servers takes a second search).
use ark_contracts::agent::ServerRow;

/// Browser rows matching `search` (case-insensitive substring of name or map; empty matches all). Pure.
pub fn filter_rows(rows: Vec<ServerRow>, search: &str) -> Vec<ServerRow> {
    let needle = search.trim().to_ascii_lowercase();
    rows.into_iter()
        .filter(|r| needle.is_empty() || r.name.to_ascii_lowercase().contains(&needle) || r.map.to_ascii_lowercase().contains(&needle))
        .collect()
}

/// Drops passworded rows when the caller asked to hide them (`show_password == false`). Pure.
pub fn drop_passworded(rows: Vec<ServerRow>, show_password: bool) -> Vec<ServerRow> {
    if show_password {
        rows
    } else {
        rows.into_iter().filter(|r| !r.password).collect()
    }
}

/// Whether the browser needs a second search for passworded servers: only the
/// unofficial types (checkbox is strict there — one search can return only
/// passworded or only non-passworded rows) and only when showing them. Pure.
pub fn needs_password_phase(search_type: i32, show_password: bool) -> bool {
    show_password && (search_type == 1 || search_type == 7)
}

/// Appends `extra` rows not already in `base`, deduped by address (name+map when the
/// address is empty — pinned servers show up in both browser searches). Order kept. Pure.
pub fn merge_rows(base: Vec<ServerRow>, extra: Vec<ServerRow>) -> Vec<ServerRow> {
    fn key(r: &ServerRow) -> String {
        if r.address.is_empty() {
            format!("{}\n{}", r.name, r.map)
        } else {
            r.address.clone()
        }
    }
    let mut seen: std::collections::HashSet<String> = base.iter().map(key).collect();
    let mut out = base;
    for r in extra {
        if seen.insert(key(&r)) {
            out.push(r);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_rows_filter_by_name_or_map_case_insensitively() {
        let rows = vec![
            ServerRow { name: "Noisemakerjon - TheIsland".into(), map: "TheIsland".into(), ..ServerRow::default() },
            ServerRow { name: "Other - Ragnarok".into(), map: "Ragnarok".into(), ..ServerRow::default() },
        ];
        assert_eq!(filter_rows(rows.clone(), "noisemakerjon").len(), 1);
        assert_eq!(filter_rows(rows.clone(), "RAGNAROK").len(), 1);
        assert_eq!(filter_rows(rows.clone(), "").len(), 2);
        assert_eq!(filter_rows(rows, "absent").len(), 0);
    }

    #[test]
    fn browser_password_phase_and_row_merge() {
        // Only unofficial types need the second (passworded) search, and only when showing them.
        assert!(needs_password_phase(1, true));
        assert!(needs_password_phase(7, true));
        assert!(!needs_password_phase(1, false));
        assert!(!needs_password_phase(3, true));
        assert!(!needs_password_phase(0, true));

        let open = ServerRow { name: "Open - TheIsland".into(), address: "1.2.3.4:7777".into(), password: false, ..ServerRow::default() };
        let locked = ServerRow { name: "Noisemakerjon - TheIsland".into(), address: "5.6.7.8:7777".into(), password: true, ..ServerRow::default() };
        let pinned = ServerRow { name: "Pinned - Ragnarok".into(), address: "9.9.9.9:7777".into(), password: true, ..ServerRow::default() };
        // Hiding passworded drops them whatever the search type.
        assert_eq!(drop_passworded(vec![open.clone(), locked.clone()], false), vec![open.clone()]);
        assert_eq!(drop_passworded(vec![open.clone(), locked.clone()], true).len(), 2);
        // Merge dedupes the pinned row that appears in both searches, keeps order.
        let merged = merge_rows(vec![open.clone(), pinned.clone()], vec![pinned.clone(), locked.clone()]);
        assert_eq!(merged, vec![open, pinned, locked]);
        // No address: fall back to name+map.
        let anon = ServerRow { name: "Anon".into(), map: "TheIsland".into(), ..ServerRow::default() };
        assert_eq!(merge_rows(vec![anon.clone()], vec![anon.clone()]).len(), 1);
    }
}
