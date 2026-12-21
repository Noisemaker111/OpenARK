//! Text scrubbing for diagnostics reports. Removes, in this order:
//! - user-folder paths (`C:\Users\<name>\…`, `/home/<name>/…`, JSON-escaped too) -> `<user>`,
//! - secret values (`password=…`, `?Password=…`, `token: …`, `ticket=…`) -> `<redacted>`,
//! - player names in key/value form (`?Name=…`, `player_name=…`, `PersonaName: …`) -> `<player>`,
//! - known names given by the caller (Windows user, PC name, Steam persona), whole words -> `<name>`,
//! - e-mail addresses -> `<email>`, IPv4/IPv6 addresses -> `<ip>`, SteamID64s (`7656119…`, 17 digits) -> `<steamid>`.
//!
//! Plain std, no regex: the same code runs in the Windows app and on the panel.

/// Names that must never appear in a report, compared case-insensitively as whole words.
#[derive(Debug, Clone, Default)]
pub struct Scrubber {
    names: Vec<String>,
}

const SECRET_KEYS: &[&str] = &["password", "passwd", "pwd", "secret", "token", "ticket", "apikey", "api_key", "auth"];
const PLAYER_KEYS: &[&str] = &[
    "name", "playername", "player_name", "player", "nick", "nickname", "persona", "personaname", "persona_name",
    "steamname", "steam_name", "accountname", "account_name", "username", "user_name", "survivor", "tribe", "tribename",
];

impl Scrubber {
    /// Names shorter than 3 characters are ignored (they would erase ordinary words).
    pub fn new<I: IntoIterator<Item = S>, S: AsRef<str>>(names: I) -> Self {
        let mut names: Vec<String> = names
            .into_iter()
            .map(|n| n.as_ref().trim().to_lowercase())
            .filter(|n| n.chars().count() >= 3)
            .collect();
        names.sort_by_key(|n| std::cmp::Reverse(n.len()));
        names.dedup();
        Scrubber { names }
    }

    pub fn scrub(&self, text: &str) -> String {
        let s = user_paths(text);
        let s = key_values(&s);
        let s = self.known_names(&s);
        let s = emails(&s);
        let s = numbers(&s);
        ipv6(&s)
    }

    fn known_names(&self, text: &str) -> String {
        let mut out = text.to_string();
        for name in &self.names {
            out = replace_word_ci(&out, name, "<name>");
        }
        out
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Case-insensitive whole-word replace (char-based, so non-ASCII names work).
fn replace_word_ci(text: &str, needle_lower: &str, with: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let needle: Vec<char> = needle_lower.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let fits = i + needle.len() <= chars.len()
            && chars[i..i + needle.len()].iter().zip(&needle).all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()));
        let left_ok = i == 0 || !is_word(chars[i - 1]);
        let right_ok = fits && (i + needle.len() == chars.len() || !is_word(chars[i + needle.len()]));
        if fits && left_ok && right_ok {
            out.push_str(with);
            i += needle.len();
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// `C:\Users\<name>\AppData` -> `<user>\AppData`; also `/home/<name>/...`, `/Users/<name>/...`, `C:\\Users\\<name>`.
fn user_paths(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        let pat = ["\\users\\", "/users/", "/home/"].into_iter().find(|p| lower.as_bytes()[i..].starts_with(p.as_bytes()));
        let Some(p) = pat else {
            i += 1;
            continue;
        };
        let mut start = i;
        while start > copied && b[start - 1] == b'\\' {
            start -= 1;
        }
        if start >= copied + 2 && b[start - 1] == b':' && b[start - 2].is_ascii_alphabetic() {
            start -= 2;
        }
        let mut j = i + p.len();
        while j < b.len() && (b[j] == b'\\' || b[j] == b'/') {
            j += 1;
        }
        let mut k = j;
        while k < b.len() && !matches!(b[k], b'\\' | b'/' | b'"' | b'\'' | b'\n' | b'\r' | b';' | b',' | b')' | b']' | b'}' | b'|') {
            k += 1;
        }
        if k == j {
            i += p.len();
            continue;
        }
        out.push_str(&text[copied..start]);
        out.push_str("<user>");
        copied = k;
        i = k;
    }
    out.push_str(&text[copied..]);
    out
}

enum KeyKind {
    Secret,
    Player,
}

fn key_kind(key: &str) -> Option<KeyKind> {
    let k = key.trim_start_matches(['-', '?', '&']).to_ascii_lowercase();
    if k.is_empty() {
        return None;
    }
    if SECRET_KEYS.iter().any(|s| k.contains(s)) {
        return Some(KeyKind::Secret);
    }
    PLAYER_KEYS.contains(&k.as_str()).then_some(KeyKind::Player)
}

/// `key=value` / `key: value` / `"key":"value"` where the key names a secret or a player.
fn key_values(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'=' && b[i] != b':' {
            i += 1;
            continue;
        }
        // Key: identifier just before the separator, allowing a closing quote (`"password":`).
        let mut ke = i;
        if ke > 0 && (b[ke - 1] == b'"' || b[ke - 1] == b'\'') {
            ke -= 1;
            if ke > 0 && b[ke - 1] == b'\\' {
                ke -= 1;
            }
        }
        let mut ks = ke;
        while ks > copied && (b[ks - 1].is_ascii_alphanumeric() || b[ks - 1] == b'_' || b[ks - 1] == b'-') {
            ks -= 1;
        }
        let url_opt = ks > 0 && b[ks - 1] == b'?';
        let Some(kind) = key_kind(&text[ks..ke]) else {
            i += 1;
            continue;
        };
        // Value: skip spaces and an opening quote (plain or JSON-escaped).
        let mut vs = i + 1;
        while vs < b.len() && b[vs] == b' ' {
            vs += 1;
        }
        let mut quote = None;
        if vs < b.len() && b[vs] == b'\\' && vs + 1 < b.len() && b[vs + 1] == b'"' {
            vs += 2;
            quote = Some(b'"');
        } else if vs < b.len() && (b[vs] == b'"' || b[vs] == b'\'') {
            quote = Some(b[vs]);
            vs += 1;
        }
        let mut ve = vs;
        while ve < b.len() {
            let c = b[ve];
            let stop = match quote {
                Some(q) => c == q || c == b'\\' || c == b'\n',
                // UE4 URL options (`?Name=Jon Smith?listen`) end at the next `?`; names may have spaces.
                None if url_opt => matches!(c, b'?' | b'&' | b'"' | b'\'' | b'\n' | b'\r' | b'\t'),
                None => c.is_ascii_whitespace() || matches!(c, b'?' | b'&' | b'"' | b'\'' | b',' | b';' | b')' | b'}' | b']'),
            };
            if stop {
                break;
            }
            ve += 1;
        }
        let value = &text[vs..ve];
        if value.is_empty() || (value.starts_with('<') && value.ends_with('>')) {
            i += 1;
            continue;
        }
        out.push_str(&text[copied..vs]);
        out.push_str(match kind {
            KeyKind::Secret => "<redacted>",
            KeyKind::Player => "<player>",
        });
        copied = ve;
        i = ve.max(i + 1);
    }
    out.push_str(&text[copied..]);
    out
}

fn emails(text: &str) -> String {
    let b = text.as_bytes();
    let local = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-');
    let domain = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-');
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, _) in text.match_indices('@') {
        if at < copied {
            continue;
        }
        let mut s = at;
        while s > copied && local(b[s - 1]) {
            s -= 1;
        }
        let mut e = at + 1;
        while e < b.len() && domain(b[e]) {
            e += 1;
        }
        let dom = text[at + 1..e].trim_end_matches('.');
        if s == at || !dom.contains('.') {
            continue;
        }
        e = at + 1 + dom.len();
        out.push_str(&text[copied..s]);
        out.push_str("<email>");
        copied = e;
    }
    out.push_str(&text[copied..]);
    out
}

/// IPv4 (`a.b.c.d`, each <= 255) -> `<ip>`; 17-digit SteamID64 (`7656119…`) -> `<steamid>`.
fn numbers(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() || (i > 0 && (b[i - 1].is_ascii_digit() || b[i - 1] == b'.')) {
            i += 1;
            continue;
        }
        let mut e = i;
        while e < b.len() && (b[e].is_ascii_digit() || b[e] == b'.') {
            e += 1;
        }
        let run = text[i..e].trim_end_matches('.');
        let end = i + run.len();
        let parts: Vec<&str> = run.split('.').collect();
        let ipv4 = parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.parse::<u16>().is_ok_and(|n| n <= 255));
        if ipv4 {
            out.push_str(&text[copied..i]);
            out.push_str("<ip>");
            copied = end;
        } else {
            let mut pos = i;
            for p in parts {
                if p.len() == 17 && p.starts_with("7656119") {
                    out.push_str(&text[copied..pos]);
                    out.push_str("<steamid>");
                    copied = pos + p.len();
                }
                pos += p.len() + 1;
            }
        }
        i = end.max(i + 1);
    }
    out.push_str(&text[copied..]);
    out
}

/// Hex/colon runs with `::` (or 7 colons) and no letters/underscore touching them -> `<ip>`.
/// `UWorld::Tick` survives (the run touches letters); `12:30:45` survives (no `::`).
fn ipv6(text: &str) -> String {
    let b = text.as_bytes();
    let hexish = |c: u8| c.is_ascii_hexdigit() || c == b':';
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        if !hexish(b[i]) || (i > 0 && hexish(b[i - 1])) {
            i += 1;
            continue;
        }
        let mut e = i;
        while e < b.len() && hexish(b[e]) {
            e += 1;
        }
        let run = &text[i..e];
        let colons = run.bytes().filter(|&c| c == b':').count();
        let touches = (i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'))
            || (e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'_'));
        let groups_ok = run.split(':').all(|g| g.len() <= 4);
        if !touches && groups_ok && colons >= 2 && run.bytes().any(|c| c.is_ascii_hexdigit()) && (run.contains("::") || colons >= 7) {
            out.push_str(&text[copied..i]);
            out.push_str("<ip>");
            copied = e;
        }
        i = e;
    }
    out.push_str(&text[copied..]);
    out
}
