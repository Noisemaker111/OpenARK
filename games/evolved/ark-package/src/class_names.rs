/// Splits a class/object name into lowercase words on separators and CamelCase boundaries.
pub fn name_tokens(name: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower_or_digit = false;
    for ch in name.chars() {
        if !ch.is_alphanumeric() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            prev_lower_or_digit = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower_or_digit && !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
        cur.push(ch.to_ascii_lowercase());
        prev_lower_or_digit = ch.is_lowercase() || ch.is_ascii_digit();
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn token_slice_contains(haystack: &[String], needle: &[String]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Exact word-token match (never a raw substring scan): true when `needle` occurs as contiguous
/// word tokens in `name`, or as an exact/prefix/suffix single word token, or as a 2..=4-word
/// concatenation (e.g. `SupplyCrate_Level03_C` matches `supplycrate`).
pub fn name_has_token(name: &str, needle: &str) -> bool {
    let hay = name_tokens(name);
    let words = name_tokens(needle);
    if hay.is_empty() || words.is_empty() {
        return false;
    }
    if words.len() > 1 {
        return token_slice_contains(&hay, &words);
    }
    let k = &words[0];
    for t in &hay {
        if t == k || t.starts_with(k) || t.ends_with(k) {
            return true;
        }
    }
    for size in 2..=4.min(hay.len()) {
        for win in hay.windows(size) {
            let joined = win.concat();
            if joined == *k || joined.starts_with(k) || joined.ends_with(k) {
                return true;
            }
        }
    }
    false
}

/// Exact word-token equality (no prefix/suffix allowance).
pub fn name_has_exact_token(name: &str, needle: &str) -> bool {
    let hay = name_tokens(name);
    let words = name_tokens(needle);
    if hay.is_empty() || words.is_empty() {
        return false;
    }
    if words.len() > 1 {
        return token_slice_contains(&hay, &words);
    }
    let k = &words[0];
    if hay.iter().any(|t| t == k) {
        return true;
    }
    for size in 2..=4.min(hay.len()) {
        if hay.windows(size).any(|win| win.concat() == *k) {
            return true;
        }
    }
    false
}

pub fn name_has_any_token(name: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| name_has_token(name, n))
}
