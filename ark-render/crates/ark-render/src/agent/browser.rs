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

/// Whether the browser's "Show Password Protected" box is checked for this request: only
/// the unofficial types (the box is strict there — one search returns only passworded or
/// only open rows) and only when showing passworded servers. Pure.
pub fn needs_password_phase(search_type: i32, show_password: bool) -> bool {
    show_password && (search_type == 1 || search_type == 7)
}

/// Whether a browser request can answer now with `found` matching rows: a name search
/// answers on its first match; a plain listing waits until it has `cap` rows (the
/// deadline answers with fewer). Pure.
pub fn enough_rows(found: usize, cap: usize, search: &str) -> bool {
    found > 0 && (!search.is_empty() || found >= cap)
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
    fn listing_waits_for_a_full_page_but_a_search_answers_on_its_first_match() {
        assert!(!enough_rows(0, 100, ""));
        assert!(!enough_rows(3, 100, ""));
        assert!(enough_rows(100, 100, ""));
        assert!(enough_rows(1, 100, "noisemakerjon"));
        assert!(!enough_rows(0, 100, "noisemakerjon"));
    }
}
