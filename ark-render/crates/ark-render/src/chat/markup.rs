//! Chat text markup: ARK's `<RichColor Color="r, g, b, a">text</>` tags plus inline markdown
//! (`**bold**`, `__bold__`, `*italic*`, `_italic_`, `` `code` ``, `~~strike~~`, `[text](url)`,
//! bare `http(s)://` links, `\` escapes) parsed into styled spans. Pure, no game access.

use crate::hud::canvas::Color;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpanStyle {
    /// Explicit colour from a `<RichColor>` tag; `None` uses the line's body colour.
    pub color: Option<Color>,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: SpanStyle,
}

impl Span {
    pub fn new(text: impl Into<String>, style: SpanStyle) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

/// Parses `<RichColor Color="1, 0.5, 0, 1">` colour values: 3 or 4 comma-separated numbers,
/// 0..1 floats or (when any value is above 1) 0..255 bytes.
pub fn parse_rich_color(value: &str) -> Option<Color> {
    let parts: Vec<f32> = value
        .split(',')
        .map(|p| p.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .ok()?;
    if !(3..=4).contains(&parts.len()) || parts.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return None;
    }
    let div = if parts.iter().any(|v| *v > 1.0) { 255.0 } else { 1.0 };
    let c = |i: usize| (parts[i] / div).clamp(0.0, 1.0);
    let a = if parts.len() == 4 { c(3) } else { 1.0 };
    // A fully transparent tag would hide the text: ARK servers send alpha 0 by mistake.
    Some(Color::rgba(c(0), c(1), c(2), if a <= 0.01 { 1.0 } else { a }))
}

/// `<RichColor Color="...">` at the start of `s`: the colour and the tag's byte length.
fn open_rich_color(s: &str) -> Option<(Option<Color>, usize)> {
    let lower = s.get(..10)?.to_ascii_lowercase();
    if lower != "<richcolor" {
        return None;
    }
    let end = s.find('>')?;
    let tag = &s[..end];
    let color = tag.find('"').and_then(|q| {
        let rest = &tag[q + 1..];
        rest.find('"').and_then(|q2| parse_rich_color(&rest[..q2]))
    });
    Some((color, end + 1))
}

/// `</>` or `</RichColor>` at the start of `s`: the tag's byte length.
fn close_rich_color(s: &str) -> Option<usize> {
    if s.starts_with("</>") {
        return Some(3);
    }
    let lower = s.get(..12)?.to_ascii_lowercase();
    (lower == "</richcolor>").then_some(12)
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

struct Builder {
    spans: Vec<Span>,
    cur: String,
    style: SpanStyle,
}

impl Builder {
    fn flush(&mut self) {
        if self.cur.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.cur);
        match self.spans.last_mut() {
            Some(last) if last.style == self.style => last.text.push_str(&text),
            _ => self.spans.push(Span::new(text, self.style)),
        }
    }

    fn set(&mut self, f: impl FnOnce(&mut SpanStyle)) {
        self.flush();
        f(&mut self.style);
    }

    fn push_styled(&mut self, text: &str, f: impl FnOnce(&mut SpanStyle)) {
        self.flush();
        let saved = self.style;
        f(&mut self.style);
        self.cur.push_str(text);
        self.flush();
        self.style = saved;
    }
}

/// Parses one chat message into styled spans. Control characters are dropped; unmatched
/// markers stay literal so `2*3*4` or `snake_case_name` read as typed.
pub fn parse(input: &str) -> Vec<Span> {
    let mut b = Builder {
        spans: Vec::new(),
        cur: String::new(),
        style: SpanStyle::default(),
    };
    let mut colors: Vec<Option<Color>> = Vec::new();
    let mut i = 0usize;
    let mut prev: Option<char> = None;
    while i < input.len() {
        let rest = &input[i..];
        let c = rest.chars().next().unwrap_or(' ');
        let next = rest[c.len_utf8()..].chars().next();

        if c == '<' {
            if let Some((color, n)) = open_rich_color(rest) {
                colors.push(b.style.color);
                b.set(|s| s.color = color.or(s.color));
                i += n;
                continue;
            }
            if let Some(n) = close_rich_color(rest) {
                let back = colors.pop().unwrap_or(None);
                b.set(|s| s.color = back);
                i += n;
                continue;
            }
        }
        if c == '\\' && next.is_some_and(|n| n.is_ascii_punctuation()) {
            let n = next.unwrap_or('\\');
            b.cur.push(n);
            prev = Some(n);
            i += 1 + n.len_utf8();
            continue;
        }
        if c == '`'
            && let Some(end) = rest[1..].find('`').filter(|&e| e > 0)
        {
            b.push_styled(&rest[1..1 + end], |s| s.code = true);
            i += end + 2;
            prev = Some('`');
            continue;
        }
        if c == '['
            && let Some((text, url_len)) = markdown_link(rest)
        {
            b.push_styled(text, |s| s.link = true);
            i += url_len;
            prev = Some(')');
            continue;
        }
        if (rest.starts_with("http://") || rest.starts_with("https://")) && !is_word(prev) {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let url = rest[..end].trim_end_matches(['.', ',', ')', '!', '?', ';', ':']);
            b.push_styled(url, |s| s.link = true);
            i += url.len();
            prev = Some('/');
            continue;
        }
        // Two-character toggles: bold (`**`, `__`) and strike (`~~`).
        if let Some(marker) = ["**", "__", "~~"].into_iter().find(|m| rest.starts_with(*m)) {
            let after = &rest[2..];
            let opening = match marker {
                "~~" => !b.style.strike,
                _ => !b.style.bold,
            };
            let ok = if opening {
                !after.starts_with(char::is_whitespace) && !after.is_empty() && after.contains(marker)
            } else {
                !prev.is_some_and(char::is_whitespace)
            };
            if ok && !(marker == "__" && opening && is_word(prev)) {
                b.set(|s| match marker {
                    "~~" => s.strike = !s.strike,
                    _ => s.bold = !s.bold,
                });
                i += 2;
                continue;
            }
        }
        // Single-character italic: `*` anywhere, `_` only at word boundaries.
        if c == '*' || c == '_' {
            let after = &rest[1..];
            let ok = if !b.style.italic {
                let boundary = c == '*' || !is_word(prev);
                boundary && !after.starts_with(char::is_whitespace) && !after.is_empty() && has_closer(after, c)
            } else {
                !prev.is_some_and(char::is_whitespace) && (c == '*' || !is_word(next))
            };
            if ok {
                b.set(|s| s.italic = !s.italic);
                i += 1;
                continue;
            }
        }
        if !c.is_control() {
            b.cur.push(c);
        } else if c == '\t' {
            b.cur.push(' ');
        }
        prev = Some(c);
        i += c.len_utf8();
    }
    b.flush();
    b.spans
}

/// Whether `after` has a closing single `marker` that ends a word (`_` must not be followed by a
/// letter, so `snake_case` never italicises).
fn has_closer(after: &str, marker: char) -> bool {
    let chars: Vec<char> = after.chars().collect();
    (1..chars.len()).any(|k| {
        chars[k] == marker
            && !chars[k - 1].is_whitespace()
            && (marker == '*' || !is_word(chars.get(k + 1).copied()))
            && !(marker == '*' && chars.get(k + 1) == Some(&'*'))
    })
}

/// `[text](url)` at the start of `s`: the link text and the full byte length.
fn markdown_link(s: &str) -> Option<(&str, usize)> {
    let close = s.find("](")?;
    let text = &s[1..close];
    if text.is_empty() || text.contains(['[', ']', '\n']) {
        return None;
    }
    let url_start = close + 2;
    let url_end = s[url_start..].find(')')? + url_start;
    let url = &s[url_start..url_end];
    if url.is_empty() || url.contains(char::is_whitespace) {
        return None;
    }
    Some((text, url_end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text with every tag and marker removed.
    fn plain_text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    fn styles(input: &str) -> Vec<(String, SpanStyle)> {
        parse(input).into_iter().map(|s| (s.text, s.style)).collect()
    }

    #[test]
    fn plain_text_is_one_span() {
        assert_eq!(
            parse("hello world"),
            vec![Span::new("hello world", SpanStyle::default())]
        );
        assert!(parse("").is_empty());
    }

    #[test]
    fn rich_color_tags_set_and_restore_colour() {
        let s = styles(r#"a <RichColor Color="1, 0, 0, 1">red</> b"#);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].0, "a ");
        assert_eq!(s[1].0, "red");
        assert_eq!(s[1].1.color, Some(Color::rgba(1.0, 0.0, 0.0, 1.0)));
        assert_eq!(s[2].0, " b");
        assert_eq!(s[2].1.color, None);
        // Long close tag, case-insensitive open tag, 0..255 values, nested restore.
        let s = styles(r#"<richcolor Color="0,255,0">g <RichColor Color="0,0,1,1">b</RichColor> g</>"#);
        assert_eq!(plain_text(&parse(r#"<richcolor Color="0,255,0">g</>"#)), "g");
        assert_eq!(s[0].1.color, Some(Color::rgba(0.0, 1.0, 0.0, 1.0)));
        assert_eq!(s[1].1.color, Some(Color::rgba(0.0, 0.0, 1.0, 1.0)));
        assert_eq!(s[2].1.color, Some(Color::rgba(0.0, 1.0, 0.0, 1.0)));
    }

    #[test]
    fn rich_color_values_parse_and_reject() {
        assert_eq!(parse_rich_color("1, 0.5, 0"), Some(Color::rgba(1.0, 0.5, 0.0, 1.0)));
        assert_eq!(
            parse_rich_color("1,1,1,0"),
            Some(Color::rgba(1.0, 1.0, 1.0, 1.0)),
            "alpha 0 stays visible"
        );
        assert_eq!(parse_rich_color("1,2"), None);
        assert_eq!(parse_rich_color("a,b,c"), None);
        assert_eq!(parse_rich_color("-1,0,0"), None);
        // A broken tag keeps its text and drops the colour.
        let s = styles(r#"<RichColor Color="x">t</>"#);
        assert_eq!(s, vec![("t".to_string(), SpanStyle::default())]);
        // Other angle brackets are literal.
        assert_eq!(plain_text(&parse("a < b > c <3")), "a < b > c <3");
    }

    #[test]
    fn markdown_bold_italic_code_strike() {
        let s = styles("**bold** *it* `co*de*` ~~gone~~ __b2__ _i2_");
        let find = |t: &str| {
            s.iter()
                .find(|(x, _)| x == t)
                .map(|(_, st)| *st)
                .unwrap_or_else(|| panic!("{t} in {s:?}"))
        };
        assert!(find("bold").bold);
        assert!(find("it").italic);
        assert!(find("co*de*").code, "no markdown inside code");
        assert!(find("gone").strike);
        assert!(find("b2").bold);
        assert!(find("i2").italic);
        assert_eq!(plain_text(&parse("**bold** *it*")), "bold it");
    }

    #[test]
    fn unmatched_markers_stay_literal() {
        assert_eq!(plain_text(&parse("2*3*4")), "234", "paired * is italic like markdown");
        assert_eq!(plain_text(&parse("2 * 3")), "2 * 3");
        assert_eq!(plain_text(&parse("snake_case_name")), "snake_case_name");
        assert_eq!(styles("snake_case_name").len(), 1);
        assert_eq!(plain_text(&parse("**open")), "**open");
        assert_eq!(plain_text(&parse("a ` b")), "a ` b");
        assert_eq!(plain_text(&parse("~ ~~ x")), "~ ~~ x");
        assert_eq!(plain_text(&parse(r"\*not\* \_it\_")), "*not* _it_");
    }

    #[test]
    fn links_markdown_and_bare() {
        let s = styles("see [the wiki](https://ark.wiki.gg) or https://example.com/a?b=1.");
        assert_eq!(
            s[1],
            (
                "the wiki".to_string(),
                SpanStyle {
                    link: true,
                    ..Default::default()
                }
            )
        );
        assert!(s.iter().any(|(t, st)| t == "https://example.com/a?b=1" && st.link));
        assert_eq!(
            s.last().map(|x| x.0.as_str()),
            Some("."),
            "trailing period is not part of the URL"
        );
        assert_eq!(plain_text(&parse("[x](no url)")), "[x](no url)");
    }

    #[test]
    fn styles_combine_with_rich_color_and_drop_control_chars() {
        let s = styles("<RichColor Color=\"1,0,0,1\">**hot**</>\u{7}\tx");
        assert_eq!(s[0].0, "hot");
        assert!(s[0].1.bold && s[0].1.color.is_some());
        assert_eq!(s[1].0, " x");
    }
}
