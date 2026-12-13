//! Minimal Valve KeyValues (text VDF/ACF) reader for `config.vdf`,
//! `appmanifest_<app>.acf` and `libraryfolders.vdf`.
//! Values borrow from the source text unless they contain escapes, so the caller
//! can zeroize the source after pulling a secret out (see `SteamRoot::depot_key`).

use std::borrow::Cow;

use crate::{Error, Result};

#[derive(Debug)]
pub(crate) enum Value<'a> {
    Str(Cow<'a, str>),
    Obj(Vec<(Cow<'a, str>, Value<'a>)>),
}

impl<'a> Value<'a> {
    /// Case-insensitive child lookup (Steam writes both `Valve` and `valve`).
    pub(crate) fn get(&self, key: &str) -> Option<&Value<'a>> {
        match self {
            Value::Obj(kids) => kids.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Value::Str(_) => None,
        }
    }

    pub(crate) fn path(&self, keys: &[&str]) -> Option<&Value<'a>> {
        keys.iter().try_fold(self, |v, k| v.get(k))
    }

    pub(crate) fn str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            Value::Obj(_) => None,
        }
    }

    pub(crate) fn children(&self) -> &[(Cow<'a, str>, Value<'a>)] {
        match self {
            Value::Obj(kids) => kids,
            Value::Str(_) => &[],
        }
    }

    /// Depth-first search for the first object named `key` anywhere in the tree.
    pub(crate) fn find_obj(&self, key: &str) -> Option<&Value<'a>> {
        for (k, v) in self.children() {
            if let Value::Obj(_) = v {
                if k.eq_ignore_ascii_case(key) {
                    return Some(v);
                }
                if let Some(found) = v.find_obj(key) {
                    return Some(found);
                }
            }
        }
        None
    }
}

/// Parse a whole document into a root object.
pub(crate) fn parse(src: &str) -> Result<Value<'_>> {
    let mut p = Parser { s: src, pos: 0 };
    let kids = p.object(true)?;
    Ok(Value::Obj(kids))
}

struct Parser<'a> {
    s: &'a str,
    pos: usize,
}

enum Tok<'a> {
    Str(Cow<'a, str>),
    Open,
    Close,
    Eof,
}

impl<'a> Parser<'a> {
    fn object(&mut self, top: bool) -> Result<Vec<(Cow<'a, str>, Value<'a>)>> {
        let mut kids = Vec::new();
        loop {
            let key = match self.tok()? {
                Tok::Str(k) => k,
                Tok::Close if !top => return Ok(kids),
                Tok::Eof if top => return Ok(kids),
                _ => return Err(self.err("expected key")),
            };
            let val = match self.tok()? {
                Tok::Str(v) => Value::Str(v),
                Tok::Open => Value::Obj(self.object(false)?),
                _ => return Err(self.err("expected value or '{'")),
            };
            kids.push((key, val));
        }
    }

    fn err(&self, what: &str) -> Error {
        Error::Format(format!("VDF: {what} at byte {}", self.pos))
    }

    fn tok(&mut self) -> Result<Tok<'a>> {
        let b = self.s.as_bytes();
        loop {
            while self.pos < b.len() && b[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if b.get(self.pos) == Some(&b'/') && b.get(self.pos + 1) == Some(&b'/') {
                while self.pos < b.len() && b[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
        let Some(&c) = b.get(self.pos) else { return Ok(Tok::Eof) };
        match c {
            b'{' => {
                self.pos += 1;
                Ok(Tok::Open)
            }
            b'}' => {
                self.pos += 1;
                Ok(Tok::Close)
            }
            b'"' => self.quoted(),
            _ => {
                // Unquoted token (rare; ends at whitespace or brace).
                let start = self.pos;
                while self.pos < b.len()
                    && !b[self.pos].is_ascii_whitespace()
                    && !matches!(b[self.pos], b'{' | b'}' | b'"')
                {
                    self.pos += 1;
                }
                Ok(Tok::Str(Cow::Borrowed(&self.s[start..self.pos])))
            }
        }
    }

    fn quoted(&mut self) -> Result<Tok<'a>> {
        let b = self.s.as_bytes();
        self.pos += 1;
        let start = self.pos;
        let mut owned: Option<String> = None;
        let mut run = start;
        while self.pos < b.len() {
            match b[self.pos] {
                b'"' => {
                    let tok = match owned {
                        None => Cow::Borrowed(&self.s[start..self.pos]),
                        Some(mut o) => {
                            o.push_str(&self.s[run..self.pos]);
                            Cow::Owned(o)
                        }
                    };
                    self.pos += 1;
                    return Ok(Tok::Str(tok));
                }
                b'\\' if self.pos + 1 < b.len() && b[self.pos + 1].is_ascii() => {
                    let o = owned.get_or_insert_with(String::new);
                    o.push_str(&self.s[run..self.pos]);
                    o.push(match b[self.pos + 1] {
                        b'n' => '\n',
                        b't' => '\t',
                        other => other as char,
                    });
                    self.pos += 2;
                    run = self.pos;
                }
                _ => self.pos += 1,
            }
        }
        Err(self.err("unterminated string"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_escapes_and_case() {
        let src = r#"
"libraryfolders"
{
    // comment
    "0"
    {
        "path"      "C:\\Program Files (x86)\\Steam"
        "apps" { "346110" "123" }
    }
}"#;
        let v = parse(src).unwrap();
        let lib = v.path(&["LibraryFolders", "0"]).unwrap();
        assert_eq!(lib.get("path").unwrap().str().unwrap(), r"C:\Program Files (x86)\Steam");
        assert_eq!(lib.path(&["apps", "346110"]).unwrap().str(), Some("123"));
        assert!(v.find_obj("apps").is_some());
        assert!(parse("\"a\" {").is_err());
        assert!(parse("\"a\" \"b").is_err());
    }
}
