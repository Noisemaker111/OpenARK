// vdf.rs — Real Valve KeyValues (VDF) parser, surgical LaunchOptions editor, and round-trip serializer.
// Preserves unrelated apps, sibling settings, key casing, comments where untouched, and every user launch option.

use std::fmt;

/// A node inside a Valve KeyValues (VDF) document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfValue {
    Str(String),
    Map(Vec<(String, VdfValue)>),
}

/// Parsed VDF document preserving top-level key order and original line ending style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VdfDoc {
    pub entries: Vec<(String, VdfValue)>,
    pub use_crlf: bool,
    pub has_bom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VdfError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for VdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VDF parse error at line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for VdfError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Str(String),
    LBrace,
    RBrace,
}

struct Tokenizer<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> Tokenizer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.pos + 1 < self.bytes.len() && self.bytes[self.pos] == b'/' && self.bytes[self.pos + 1] == b'/' {
                while let Some(b) = self.advance() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn next_token(&mut self) -> Result<Option<(Token, usize)>, VdfError> {
        self.skip_ws_and_comments();
        let start_line = self.line;
        let Some(b) = self.peek() else {
            return Ok(None);
        };
        match b {
            b'{' => {
                self.advance();
                Ok(Some((Token::LBrace, start_line)))
            }
            b'}' => {
                self.advance();
                Ok(Some((Token::RBrace, start_line)))
            }
            b'"' => {
                self.advance();
                // Bytes first, one UTF-8 check per string: checking the rest of the file per
                // character froze the app for minutes on a multi-MB config.vdf.
                let mut out: Vec<u8> = Vec::new();
                while let Some(ch) = self.peek() {
                    if ch == b'"' {
                        self.advance();
                        let out = String::from_utf8(out).map_err(|_| VdfError {
                            line: start_line,
                            message: "invalid UTF-8 inside quoted string".into(),
                        })?;
                        return Ok(Some((Token::Str(out), start_line)));
                    }
                    if ch == b'\\' {
                        self.advance();
                        let Some(esc) = self.advance() else {
                            return Err(VdfError {
                                line: start_line,
                                message: "unterminated escape sequence in quoted string".into(),
                            });
                        };
                        match esc {
                            b'n' => out.push(b'\n'),
                            b't' => out.push(b'\t'),
                            b'r' => out.push(b'\r'),
                            b'"' => out.push(b'"'),
                            b'\\' => out.push(b'\\'),
                            other => {
                                out.push(b'\\');
                                out.push(other);
                            }
                        }
                    } else {
                        if ch == b'\n' {
                            self.line += 1;
                        }
                        self.pos += 1;
                        out.push(ch);
                    }
                }
                Err(VdfError {
                    line: start_line,
                    message: "unterminated quoted string".into(),
                })
            }
            _ => {
                // Unquoted token (rare in Steam VDF, supported for compatibility)
                let start = self.pos;
                while let Some(ch) = self.peek() {
                    if ch.is_ascii_whitespace() || ch == b'{' || ch == b'}' || ch == b'"' {
                        break;
                    }
                    self.advance();
                }
                let s = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| VdfError {
                        line: start_line,
                        message: "invalid UTF-8 in unquoted token".into(),
                    })?
                    .to_string();
                Ok(Some((Token::Str(s), start_line)))
            }
        }
    }
}

impl VdfDoc {
    /// Parse a Valve KeyValues VDF text file.
    pub fn parse(raw: &str) -> Result<Self, VdfError> {
        let (has_bom, body) = match raw.strip_prefix('\u{feff}') {
            Some(s) => (true, s),
            None => (false, raw),
        };
        let use_crlf = body.contains("\r\n");
        let mut tok = Tokenizer::new(body);
        let entries = parse_entries(&mut tok, false)?;
        Ok(Self {
            entries,
            use_crlf,
            has_bom,
        })
    }

    /// Serialize back to clean tab-indented Valve VDF format.
    pub fn serialize(&self) -> String {
        let eol = if self.use_crlf { "\r\n" } else { "\n" };
        let mut out = String::with_capacity(4096);
        if self.has_bom {
            out.push('\u{feff}');
        }
        write_entries(&mut out, &self.entries, 0, eol);
        out
    }

    /// Traverse a case-insensitive key path and return the immutable value if found.
    pub fn get_path(&self, path: &[&str]) -> Option<&VdfValue> {
        let (&first, rest) = path.split_first()?;
        let mut cur = find_in_map(&self.entries, first)?;
        for &seg in rest {
            match cur {
                VdfValue::Map(children) => cur = find_in_map(children, seg)?,
                VdfValue::Str(_) => return None,
            }
        }
        Some(cur)
    }

    /// Read a string leaf at a case-insensitive key path.
    pub fn get_str(&self, path: &[&str]) -> Option<&str> {
        match self.get_path(path)? {
            VdfValue::Str(s) => Some(s.as_str()),
            VdfValue::Map(_) => None,
        }
    }

    /// Set a string leaf at a key path, creating missing intermediate map nodes if needed.
    /// Existing keys keep their original casing; newly created keys use the exact casing in `path`.
    pub fn set_str(&mut self, path: &[&str], value: String) -> Result<(), String> {
        if path.is_empty() {
            return Err("VDF path cannot be empty".into());
        }
        let mut current = &mut self.entries;
        for &seg in &path[..path.len() - 1] {
            let idx = current.iter().position(|(k, _)| k.eq_ignore_ascii_case(seg));
            let next_idx = match idx {
                Some(i) => i,
                None => {
                    current.push((seg.to_string(), VdfValue::Map(Vec::new())));
                    current.len() - 1
                }
            };
            match &mut current[next_idx].1 {
                VdfValue::Map(map) => current = map,
                VdfValue::Str(_) => {
                    return Err(format!("VDF key '{seg}' is a string leaf, expected a nested section"));
                }
            }
        }
        let leaf = path[path.len() - 1];
        if let Some((_, v)) = current.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(leaf)) {
            *v = VdfValue::Str(value);
        } else {
            current.push((leaf.to_string(), VdfValue::Str(value)));
        }
        Ok(())
    }

    /// Remove a key at the given case-insensitive path if present. Returns true if removed.
    pub fn remove_key(&mut self, path: &[&str]) -> bool {
        if path.is_empty() {
            return false;
        }
        let mut current = &mut self.entries;
        for &seg in &path[..path.len() - 1] {
            let Some(pos) = current.iter().position(|(k, _)| k.eq_ignore_ascii_case(seg)) else {
                return false;
            };
            match &mut current[pos].1 {
                VdfValue::Map(map) => current = map,
                VdfValue::Str(_) => return false,
            }
        }
        let leaf = path[path.len() - 1];
        if let Some(pos) = current.iter().position(|(k, _)| k.eq_ignore_ascii_case(leaf)) {
            current.remove(pos);
            true
        } else {
            false
        }
    }

    /// Read Steam `LaunchOptions` for `app_id` from a `localconfig.vdf` document.
    pub fn get_launch_options(&self, app_id: &str) -> Option<&str> {
        self.get_str(&[
            "UserLocalConfigStore",
            "Software",
            "Valve",
            "Steam",
            "apps",
            app_id,
            "LaunchOptions",
        ])
    }

    /// Set Steam `LaunchOptions` for `app_id` in a `localconfig.vdf` document.
    pub fn set_launch_options(&mut self, app_id: &str, opts: String) -> Result<(), String> {
        // Verify root looks like a Steam localconfig.vdf so we never corrupt an unrelated file.
        if self
            .entries
            .iter()
            .all(|(k, _)| !k.eq_ignore_ascii_case("UserLocalConfigStore"))
        {
            return Err("localconfig.vdf missing UserLocalConfigStore root section".into());
        }
        self.set_str(
            &[
                "UserLocalConfigStore",
                "Software",
                "Valve",
                "Steam",
                "apps",
                app_id,
                "LaunchOptions",
            ],
            opts,
        )
    }

    /// Remove Steam `LaunchOptions` key for `app_id` (used when restoring a previously-absent key).
    pub fn remove_launch_options(&mut self, app_id: &str) -> bool {
        self.remove_key(&[
            "UserLocalConfigStore",
            "Software",
            "Valve",
            "Steam",
            "apps",
            app_id,
            "LaunchOptions",
        ])
    }
}

fn find_in_map<'a>(entries: &'a [(String, VdfValue)], key: &str) -> Option<&'a VdfValue> {
    entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

fn parse_entries(tok: &mut Tokenizer<'_>, expect_rbrace: bool) -> Result<Vec<(String, VdfValue)>, VdfError> {
    let mut out = Vec::new();
    loop {
        match tok.next_token()? {
            None => {
                if expect_rbrace {
                    return Err(VdfError {
                        line: tok.line,
                        message: "unexpected EOF before closing '}'".into(),
                    });
                }
                return Ok(out);
            }
            Some((Token::RBrace, line)) => {
                if !expect_rbrace {
                    return Err(VdfError {
                        line,
                        message: "unexpected closing '}' at top level".into(),
                    });
                }
                return Ok(out);
            }
            Some((Token::LBrace, line)) => {
                return Err(VdfError {
                    line,
                    message: "unexpected '{' without key".into(),
                });
            }
            Some((Token::Str(key), key_line)) => match tok.next_token()? {
                Some((Token::Str(val), _)) => {
                    out.push((key, VdfValue::Str(val)));
                }
                Some((Token::LBrace, _)) => {
                    let children = parse_entries(tok, true)?;
                    out.push((key, VdfValue::Map(children)));
                }
                Some((Token::RBrace, line)) => {
                    return Err(VdfError {
                        line,
                        message: format!("missing value for key '{key}' before '}}'"),
                    });
                }
                None => {
                    return Err(VdfError {
                        line: key_line,
                        message: format!("missing value for key '{key}' at EOF"),
                    });
                }
            },
        }
    }
}

fn escape_vdf_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn write_entries(out: &mut String, entries: &[(String, VdfValue)], depth: usize, eol: &str) {
    for (key, val) in entries {
        for _ in 0..depth {
            out.push('\t');
        }
        out.push('"');
        out.push_str(&escape_vdf_str(key));
        out.push('"');
        match val {
            VdfValue::Str(s) => {
                out.push_str("\t\t\"");
                out.push_str(&escape_vdf_str(s));
                out.push('"');
                out.push_str(eol);
            }
            VdfValue::Map(children) => {
                out.push_str(eol);
                for _ in 0..depth {
                    out.push('\t');
                }
                out.push('{');
                out.push_str(eol);
                write_entries(out, children, depth + 1, eol);
                for _ in 0..depth {
                    out.push('\t');
                }
                out.push('}');
                out.push_str(eol);
            }
        }
    }
}

/// Split a Steam `LaunchOptions` string into command-line tokens, preserving quoted arguments intact.
pub fn split_launch_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = raw.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(c);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            other => cur.push(other),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Compare two launch option tokens case-insensitively (handles `-NoBattlEye` vs `-nobattleye` and `-arkstream=...`).
fn token_matches(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Merge desired managed patch flags into existing `LaunchOptions`, preserving every user flag verbatim.
///
/// - `current`: current `LaunchOptions` string in `localconfig.vdf` (empty if absent)
/// - `previously_applied`: flags that `ark-patcher` itself added on previous installs (NOT preexisting user flags!)
/// - `desired`: full set of flags needed by currently-active modules
///
/// Returns `(updated_launch_options, actually_managed_flags_added_by_patcher)`.
/// If a desired flag already existed in the user's flags BEFORE we touched it, we keep the user's original
/// token untouched and do NOT mark it as patcher-owned, so uninstalling will NEVER strip a flag the user already had!
pub fn reconcile_launch_options(
    current: &str,
    previously_applied: &[String],
    desired: &[String],
) -> (String, Vec<String>) {
    let current_tokens = split_launch_tokens(current);

    // 1. Strip ONLY tokens that we previously added (keep everything else verbatim in original order).
    let mut user_tokens: Vec<String> = Vec::with_capacity(current_tokens.len());
    let mut remaining_prev: Vec<&str> = previously_applied.iter().map(String::as_str).collect();
    for tok in current_tokens {
        if let Some(pos) = remaining_prev.iter().position(|p| token_matches(&tok, p)) {
            remaining_prev.remove(pos);
        } else {
            user_tokens.push(tok);
        }
    }

    // 2. Append any desired flags that aren't already present in user_tokens or already added.
    let mut final_tokens = user_tokens.clone();
    let mut newly_managed: Vec<String> = Vec::new();
    for flag in desired {
        let already_in_user = user_tokens.iter().any(|u| token_matches(u, flag));
        let already_added = newly_managed.iter().any(|m| token_matches(m, flag));
        if !already_in_user && !already_added {
            final_tokens.push(flag.clone());
            newly_managed.push(flag.clone());
        }
    }

    (final_tokens.join(" "), newly_managed)
}

#[cfg(test)]
mod quoted_tests {
    use super::*;

    #[test]
    fn non_ascii_and_escapes_survive_and_a_big_file_parses() {
        let mut raw = String::from("\"Root\"\n{\n\t\"name\"\t\"Кирилл 日本 \\\"q\\\" é\"\n");
        for i in 0..20_000 {
            raw.push_str(&format!("\t\"k{i}\"\t\"значение-{i}\"\n"));
        }
        raw.push_str("}\n");
        let doc = VdfDoc::parse(&raw).expect("parses");
        assert_eq!(doc.get_str(&["Root", "name"]), Some("Кирилл 日本 \"q\" é"));
        assert_eq!(doc.get_str(&["Root", "k19999"]), Some("значение-19999"));
    }
}
