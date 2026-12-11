//! Line/pattern filtering for disassembly/table output and identifier fuzzy suggestion scoring.
use std::collections::HashSet;

/// Parsed `--lines` selector: either a max line count (`--lines 15`) or a range (`--lines 20:50`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineSpec {
    /// Emit at most `n` output lines (after `--match` filtering if a pattern is set).
    Count(usize),
    /// 0-based `[start, end)` slice of source lines before `--match` filtering.
    Range { start: usize, end: Option<usize> },
}

/// Combined `--lines`, `--match`, and `--context` filter for disassembly and table listings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisasmFilter {
    pub lines: Option<LineSpec>,
    pub pattern: Option<String>,
    pub context: usize,
}

/// Output of applying [`DisasmFilter`] to a sequence of formatted lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilteredLines {
    pub lines: Vec<String>,
    pub total_lines: usize,
    pub total_matches: usize,
    pub truncated: bool,
}

impl LineSpec {
    /// Parse `--lines` argument: `N`, `start:end`, `start..end`, `start..=end`, `start-end`, `:end`, `start:`.
    /// Numeric ranges with `start >= 1` are 1-based inclusive (matching `sed`/`nl` conventions);
    /// `0:N` is treated as 0-based `[0, N)`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("empty --lines value".into());
        }
        if let Ok(n) = s.parse::<usize>() {
            return Ok(LineSpec::Count(n));
        }
        let (left, right, inclusive_default) = if let Some((a, b)) = s.split_once("..=") {
            (a, b, true)
        } else if let Some((a, b)) = s.split_once("..") {
            (a, b, false)
        } else if let Some((a, b)) = s.split_once(':') {
            (a, b, true)
        } else if let Some((a, b)) = s.split_once('-') {
            (a, b, true)
        } else {
            return Err(format!("invalid --lines value {raw:?} (expected N or start:end)"));
        };

        let left = left.trim();
        let right = right.trim();
        let start_raw = if left.is_empty() {
            1usize
        } else {
            left.parse::<usize>()
                .map_err(|_| format!("invalid --lines start in {raw:?}"))?
        };
        let end_raw = if right.is_empty() {
            None
        } else {
            Some(
                right
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --lines end in {raw:?}"))?,
            )
        };

        if start_raw == 0 {
            let end = end_raw.map(|e| if inclusive_default && s.contains("..=") { e.saturating_add(1) } else { e });
            if let Some(e) = end {
                if e < start_raw {
                    return Err(format!("invalid --lines range {raw:?}: end < start"));
                }
            }
            return Ok(LineSpec::Range { start: 0, end });
        }

        // 1-based range: `10:20` -> 0-based `9..20`, `10..20` -> 0-based `9..19`.
        let start = start_raw - 1;
        let end = match end_raw {
            None => None,
            Some(e) => {
                if e < start_raw {
                    return Err(format!("invalid --lines range {raw:?}: end < start"));
                }
                Some(if inclusive_default { e } else { e.saturating_sub(1) })
            }
        };
        Ok(LineSpec::Range { start, end })
    }
}

impl DisasmFilter {
    pub fn count(n: usize) -> Self {
        Self { lines: Some(LineSpec::Count(n)), pattern: None, context: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_none() && self.pattern.is_none()
    }

    /// Maximum raw instructions that need to be decoded before filtering.
    /// Returns `None` when the full function should be decoded (e.g. when `--match` is active).
    pub fn decode_limit(&self) -> Option<usize> {
        if self.pattern.is_some() {
            return None;
        }
        match &self.lines {
            Some(LineSpec::Count(n)) => Some(*n),
            Some(LineSpec::Range { end: Some(e), .. }) => Some(*e),
            _ => None,
        }
    }

    /// Case-insensitive matcher supporting `|` alternation, `.*` wildcards, and `^`/`$` anchors.
    pub fn matches_line(line: &str, pattern: &str) -> bool {
        let ll = line.to_ascii_lowercase();
        pattern.split('|').any(|raw_alt| {
            if raw_alt.is_empty() {
                return false;
            }
            let alt = raw_alt.to_ascii_lowercase();
            let anchored_start = alt.starts_with('^');
            let anchored_end = alt.ends_with('$');
            let core = alt
                .strip_prefix('^')
                .unwrap_or(&alt);
            let core = core.strip_suffix('$').unwrap_or(core);

            let parts: Vec<&str> = core.split(".*").collect();
            if parts.len() == 1 {
                let p = parts[0];
                return match (anchored_start, anchored_end) {
                    (true, true) => ll == p,
                    (true, false) => ll.starts_with(p),
                    (false, true) => ll.ends_with(p),
                    (false, false) => ll.contains(p),
                };
            }

            let mut rest = ll.as_str();
            for (idx, part) in parts.iter().enumerate() {
                if part.is_empty() {
                    continue;
                }
                if idx == 0 && anchored_start {
                    if let Some(after) = rest.strip_prefix(part) {
                        rest = after;
                    } else {
                        return false;
                    }
                } else if idx + 1 == parts.len() && anchored_end {
                    return rest.ends_with(part);
                } else if let Some(pos) = rest.find(part) {
                    rest = &rest[pos + part.len()..];
                } else {
                    return false;
                }
            }
            true
        })
    }

    /// Apply `--lines`, `--match`, and `--context` to a list of formatted lines.
    pub fn apply(&self, source: &[String]) -> FilteredLines {
        let total_lines = source.len();

        // 1. Slice by explicit Range first (if given).
        let (slice_start, slice_end) = match &self.lines {
            Some(LineSpec::Range { start, end }) => {
                let s = (*start).min(total_lines);
                let e = end.unwrap_or(total_lines).min(total_lines).max(s);
                (s, e)
            }
            _ => (0, total_lines),
        };
        let window = &source[slice_start..slice_end];

        // 2. Filter by `--match` (with optional `--context`).
        let (selected, total_matches): (Vec<String>, usize) = if let Some(ref pat) = self.pattern {
            let match_indices: Vec<usize> = window
                .iter()
                .enumerate()
                .filter(|(_, line)| Self::matches_line(line, pat))
                .map(|(i, _)| i)
                .collect();
            let mcount = match_indices.len();
            if self.context == 0 {
                (match_indices.into_iter().map(|i| window[i].clone()).collect(), mcount)
            } else {
                let mut keep = vec![false; window.len()];
                for idx in match_indices {
                    let lo = idx.saturating_sub(self.context);
                    let hi = (idx + self.context + 1).min(window.len());
                    for flag in &mut keep[lo..hi] {
                        *flag = true;
                    }
                }
                let mut out = Vec::new();
                let mut prev_kept: Option<usize> = None;
                for (i, &k) in keep.iter().enumerate() {
                    if !k {
                        continue;
                    }
                    if let Some(p) = prev_kept {
                        if i > p + 1 {
                            out.push("  --".to_string());
                        }
                    }
                    out.push(window[i].clone());
                    prev_kept = Some(i);
                }
                (out, mcount)
            }
        } else {
            (window.to_vec(), window.len())
        };

        // 3. Apply Count limit last so `--match foo --lines 15` gives up to 15 matching lines.
        match &self.lines {
            Some(LineSpec::Count(n)) => {
                let truncated = selected.len() > *n;
                let lines = selected.into_iter().take(*n).collect();
                FilteredLines { lines, total_lines, total_matches, truncated }
            }
            Some(LineSpec::Range { .. }) => FilteredLines {
                lines: selected,
                total_lines,
                total_matches,
                truncated: slice_end < total_lines,
            },
            None => FilteredLines {
                lines: selected,
                total_lines,
                total_matches,
                truncated: false,
            },
        }
    }
}

/// Split an identifier (`bIsEquipped`, `MyCharacterStatusComponent`, `foo_bar`) into lowercase tokens.
fn split_ident_tokens(s: &str) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut tokens = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if !b.is_ascii_alphanumeric() {
            if i > start {
                tokens.push(s[start..i].to_ascii_lowercase());
            }
            i += 1;
            start = i;
            continue;
        }
        if i > start {
            let prev = bytes[i - 1];
            let next_lower = bytes.get(i + 1).is_some_and(|c| c.is_ascii_lowercase());
            let boundary = (prev.is_ascii_lowercase() && b.is_ascii_uppercase())
                || (prev.is_ascii_uppercase() && b.is_ascii_uppercase() && next_lower)
                || (prev.is_ascii_alphabetic() != b.is_ascii_alphabetic());
            if boundary {
                tokens.push(s[start..i].to_ascii_lowercase());
                start = i;
            }
        }
        i += 1;
    }
    if start < bytes.len() {
        tokens.push(s[start..].to_ascii_lowercase());
    }
    tokens
}

fn is_trivial_ue_token(tok: &str) -> bool {
    matches!(tok, "a" | "b" | "f" | "i" | "m" | "s" | "u" | "is" | "my" | "to" | "of" | "in" | "on")
}

fn strip_ue_prefix(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && matches!(b[0], b'b' | b'A' | b'U' | b'F' | b'S' | b'I') && b[1].is_ascii_uppercase() {
        &s[1..]
    } else if let Some(rest) = s.strip_prefix("m_") {
        rest
    } else {
        s
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Rank top-`limit` fuzzy/case-insensitive candidate identifiers for a misspelled/mismatched `query`.
/// Combines case-insensitive exact/substring match, CamelCase token overlap (so e.g. `bIsEquipped`
/// ranks `bEquippedItem` above unrelated `bIsEngram`), and Levenshtein edit distance for typos.
pub fn suggest_similar<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    limit: usize,
) -> Vec<String> {
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let ql = query.to_ascii_lowercase();
    let q_stripped = strip_ue_prefix(query).to_ascii_lowercase();
    let q_tokens = split_ident_tokens(query);
    let q_sig_tokens: Vec<&str> = q_tokens
        .iter()
        .map(String::as_str)
        .filter(|t| !is_trivial_ue_token(t))
        .collect();

    let mut seen: HashSet<&'a str> = HashSet::new();
    let mut scored: Vec<(i64, usize, &'a str)> = Vec::new();

    for cand in candidates {
        if cand.is_empty() || !seen.insert(cand) {
            continue;
        }
        let cl = cand.to_ascii_lowercase();
        let c_stripped = strip_ue_prefix(cand).to_ascii_lowercase();
        let mut score: i64 = 0;

        // 1. Exact case-insensitive or UE-prefix-stripped match
        if cl == ql {
            score += 10_000;
        } else if !q_stripped.is_empty() && c_stripped == q_stripped {
            score += 8_000;
        }

        // 2. Substring / prefix / suffix match
        let mut has_substring = false;
        if cl.starts_with(&ql) || ql.starts_with(&cl) {
            score += 2_400;
            has_substring = true;
        } else if cl.contains(&ql) || (cl.len() >= 4 && ql.contains(&cl)) {
            score += 1_800;
            has_substring = true;
        } else if q_stripped.len() >= 4
            && (c_stripped.contains(&q_stripped) || (c_stripped.len() >= 4 && q_stripped.contains(&c_stripped)))
        {
            score += 1_500;
            has_substring = true;
        }

        // 3. CamelCase / underscore token overlap (heavy weight on non-trivial stems like "equipped")
        let c_tokens = split_ident_tokens(cand);
        let mut sig_token_hits = 0usize;
        let mut token_score: i64 = 0;
        for qt in &q_sig_tokens {
            let mut best_t: i64 = 0;
            for ct in &c_tokens {
                if is_trivial_ue_token(ct) {
                    continue;
                }
                if ct == qt {
                    best_t = best_t.max(300 * (qt.len() as i64).min(12));
                } else if qt.len() >= 3 && ct.len() >= 3 && (ct.starts_with(qt) || qt.starts_with(ct.as_str())) {
                    let shared = qt.len().min(ct.len()) as i64;
                    best_t = best_t.max(160 * shared);
                } else if qt.len() >= 4 && ct.len() >= 4 {
                    let d = levenshtein(qt, ct);
                    let max_d = if qt.len() >= 7 { 2 } else { 1 };
                    if d <= max_d {
                        best_t = best_t.max(200 * (qt.len().saturating_sub(d) as i64));
                    }
                }
            }
            if best_t > 0 {
                sig_token_hits += 1;
                token_score += best_t;
            }
        }
        // Small bonus for matching trivial prefix tokens (e.g. both start with `b`)
        if !q_tokens.is_empty() && !c_tokens.is_empty() && q_tokens[0] == c_tokens[0] {
            token_score += 40;
        }
        score += token_score;

        // 4. Whole-identifier Levenshtein distance (catches 1-3 char typos even across token boundaries)
        let dist = levenshtein(&ql, &cl).min(levenshtein(&q_stripped, &c_stripped));
        let max_len = ql.len().max(cl.len()).max(1);
        let max_allowed_dist = (ql.len() / 3).max(2).min(5);
        let edit_close = dist <= max_allowed_dist && dist * 2 <= max_len;
        if edit_close {
            let sim = ((max_len - dist) * 1000) / max_len;
            score += (sim as i64) * 3 - (dist as i64) * 180;
        } else {
            // Mild penalty for wildly different lengths when ranking token matches
            score -= (dist as i64) * 15;
        }

        // Keep only genuinely plausible suggestions
        if cl == ql || c_stripped == q_stripped || has_substring || sig_token_hits > 0 || edit_close {
            if score > 0 {
                scored.push((score, cand.len(), cand));
            }
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2)));
    scored.into_iter().take(limit).map(|(_, _, s)| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_spec_parses_counts_and_ranges() {
        assert_eq!(LineSpec::parse("15").unwrap(), LineSpec::Count(15));
        assert_eq!(LineSpec::parse("1:10").unwrap(), LineSpec::Range { start: 0, end: Some(10) });
        assert_eq!(LineSpec::parse("10:25").unwrap(), LineSpec::Range { start: 9, end: Some(25) });
        assert_eq!(LineSpec::parse("10..20").unwrap(), LineSpec::Range { start: 9, end: Some(19) });
        assert_eq!(LineSpec::parse("10..=20").unwrap(), LineSpec::Range { start: 9, end: Some(20) });
        assert_eq!(LineSpec::parse("50:").unwrap(), LineSpec::Range { start: 49, end: None });
        assert_eq!(LineSpec::parse(":12").unwrap(), LineSpec::Range { start: 0, end: Some(12) });
        assert_eq!(LineSpec::parse("0:15").unwrap(), LineSpec::Range { start: 0, end: Some(15) });
        assert!(LineSpec::parse("20:10").is_err());
        assert!(LineSpec::parse("abc").is_err());
    }

    #[test]
    fn disasm_filter_lines_and_match() {
        let lines: Vec<String> = vec![
            "  00001000 push rbp".into(),
            "  00001001 mov rbp, rsp".into(),
            "  00001004 mov rax, [rcx+3d0h]".into(),
            "  0000100b call 140002000h  ; AActor::Tick".into(),
            "  00001010 movss xmm0, [rax+3d0h]".into(),
            "  00001018 call 140003000h  ; UWorld::GetTimeSeconds".into(),
            "  0000101d ret".into(),
        ];

        // `--lines 3`
        let f = DisasmFilter::count(3);
        let r = f.apply(&lines);
        assert_eq!(r.lines.len(), 3);
        assert!(r.truncated);
        assert_eq!(r.total_lines, 7);

        // `--match 3d0` (case-insensitive)
        let f = DisasmFilter { lines: None, pattern: Some("3D0".into()), context: 0 };
        let r = f.apply(&lines);
        assert_eq!(r.lines.len(), 2);
        assert_eq!(r.total_matches, 2);
        assert!(!r.truncated);
        assert!(r.lines[0].contains("3d0h"));
        assert!(r.lines[1].contains("movss"));

        // `--match call|ret --lines 2` (alternation + count cap)
        let f = DisasmFilter {
            lines: Some(LineSpec::Count(2)),
            pattern: Some("call|ret".into()),
            context: 0,
        };
        let r = f.apply(&lines);
        assert_eq!(r.lines.len(), 2);
        assert_eq!(r.total_matches, 3);
        assert!(r.truncated);
        assert!(r.lines[0].contains("AActor::Tick"));
        assert!(r.lines[1].contains("UWorld::GetTimeSeconds"));

        // `--match call.*GetTime` (wildcard)
        let f = DisasmFilter {
            lines: None,
            pattern: Some("call.*gettime".into()),
            context: 0,
        };
        let r = f.apply(&lines);
        assert_eq!(r.lines.len(), 1);
        assert!(r.lines[0].contains("GetTimeSeconds"));

        // `--lines 3:5` (1-based inclusive range)
        let f = DisasmFilter {
            lines: Some(LineSpec::parse("3:5").unwrap()),
            pattern: None,
            context: 0,
        };
        let r = f.apply(&lines);
        assert_eq!(r.lines.len(), 3);
        assert!(r.lines[0].contains("00001004"));
        assert!(r.lines[2].contains("00001010"));
    }

    #[test]
    fn suggest_similar_handles_ark_pdb_spelling_differences() {
        let primal_item_fields = [
            "ItemID",
            "ItemIcon",
            "ItemQualityIndex",
            "ItemRating",
            "ItemDurability",
            "SlotIndex",
            "ItemQuantity",
            "bEquippedItem",
            "bIsBlueprint",
            "bIsEngram",
            "CustomItemName",
        ];
        let s = suggest_similar("bIsEquipped", primal_item_fields, 3);
        assert_eq!(s.first().map(String::as_str), Some("bEquippedItem"), "got {s:?}");

        let typo = suggest_similar("ItemDurabilty", primal_item_fields, 3);
        assert_eq!(typo.first().map(String::as_str), Some("ItemDurability"), "got {typo:?}");

        let case_mismatch = suggest_similar("itemicon", primal_item_fields, 3);
        assert_eq!(case_mismatch.first().map(String::as_str), Some("ItemIcon"), "got {case_mismatch:?}");

        let unrelated = suggest_similar("CompletelyZzzUnrelatedXyz", primal_item_fields, 3);
        assert!(unrelated.is_empty(), "expected no suggestions, got {unrelated:?}");
    }
}
