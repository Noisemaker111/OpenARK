//! Word wrapping of styled spans into rows of positioned runs. Pure: the caller passes the text
//! measure (the live game font in ARK, a fixed-width estimate in tests).

use super::markup::{Span, SpanStyle};

/// Measures the pixel width of `text` drawn in `style`.
pub type Measure<'a> = &'a dyn Fn(&str, &SpanStyle) -> f32;

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    pub style: SpanStyle,
    pub x: f32,
    pub w: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub runs: Vec<Run>,
    pub width: f32,
}

impl Row {
    fn push(&mut self, text: &str, style: SpanStyle, w: f32) {
        match self.runs.last_mut() {
            Some(last) if last.style == style => {
                last.text.push_str(text);
                last.w += w;
            }
            _ => self.runs.push(Run {
                text: text.to_string(),
                style,
                x: self.width,
                w,
            }),
        }
        self.width += w;
    }

    fn trim_trailing_space(&mut self, measure: Measure) {
        while let Some(last) = self.runs.last_mut() {
            let trimmed = last.text.trim_end().len();
            if trimmed == last.text.len() {
                break;
            }
            last.text.truncate(trimmed);
            let w = if last.text.is_empty() {
                0.0
            } else {
                measure(&last.text, &last.style)
            };
            self.width -= last.w - w;
            last.w = w;
            if last.text.is_empty() {
                self.runs.pop();
            } else {
                break;
            }
        }
    }
}

/// Splits text into alternating words and whitespace runs.
fn tokens(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let ws = first.is_whitespace();
        let end = rest.find(|c: char| c.is_whitespace() != ws).unwrap_or(rest.len());
        let (tok, tail) = rest.split_at(end);
        rest = tail;
        Some(tok)
    })
}

/// Wraps `spans` to `max_w` pixels. Words move to the next row whole; a word wider than a row is
/// broken by characters. Continuation rows start at `cont_indent`. Always returns at least one row.
pub fn wrap(spans: &[Span], max_w: f32, cont_indent: f32, measure: Measure) -> Vec<Row> {
    let max_w = max_w.max(8.0);
    let mut rows: Vec<Row> = vec![Row::default()];
    let new_row = |rows: &mut Vec<Row>, measure: Measure| {
        if let Some(r) = rows.last_mut() {
            r.trim_trailing_space(measure);
        }
        rows.push(Row {
            runs: Vec::new(),
            width: cont_indent,
        });
    };
    let row_is_empty = |r: &Row, first: bool| r.runs.is_empty() && (first || r.width <= cont_indent);
    for span in spans {
        for tok in tokens(&span.text) {
            let first = rows.len() == 1;
            let row = rows.last_mut().expect("at least one row");
            if tok.starts_with(char::is_whitespace) {
                if row_is_empty(row, first) {
                    continue;
                }
                let w = measure(tok, &span.style);
                row.push(tok, span.style, w);
                continue;
            }
            let w = measure(tok, &span.style);
            if row.width + w <= max_w {
                row.push(tok, span.style, w);
                continue;
            }
            if !row_is_empty(row, first) {
                new_row(&mut rows, measure);
                let row = rows.last_mut().expect("row");
                if row.width + w <= max_w {
                    row.push(tok, span.style, w);
                    continue;
                }
            }
            // Longer than a whole row: break by characters.
            let mut chunk = String::new();
            for ch in tok.chars() {
                let mut trial = chunk.clone();
                trial.push(ch);
                let row = rows.last_mut().expect("row");
                if !chunk.is_empty() && row.width + measure(&trial, &span.style) > max_w {
                    let cw = measure(&chunk, &span.style);
                    row.push(&chunk, span.style, cw);
                    new_row(&mut rows, measure);
                    chunk.clear();
                }
                chunk.push(ch);
            }
            if !chunk.is_empty() {
                let cw = measure(&chunk, &span.style);
                rows.last_mut().expect("row").push(&chunk, span.style, cw);
            }
        }
    }
    if let Some(r) = rows.last_mut() {
        r.trim_trailing_space(measure);
    }
    rows
}

#[cfg(test)]
pub(crate) fn fixed_measure(text: &str, style: &SpanStyle) -> f32 {
    text.chars().count() as f32 * if style.bold { 11.0 } else { 10.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> Span {
        Span::new(s, SpanStyle::default())
    }

    fn texts(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| r.runs.iter().map(|x| x.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn short_text_is_one_row_and_empty_is_one_row() {
        let rows = wrap(&[plain("hello world")], 500.0, 0.0, &fixed_measure);
        assert_eq!(texts(&rows), vec!["hello world"]);
        assert_eq!(rows[0].width, 110.0);
        assert_eq!(wrap(&[], 100.0, 0.0, &fixed_measure).len(), 1);
    }

    #[test]
    fn words_wrap_whole_and_trailing_spaces_trim() {
        // 10 px per char, 100 px rows: "aaaa bbbb " fits 10 chars.
        let rows = wrap(&[plain("aaaa bbbb cccc dddd")], 100.0, 0.0, &fixed_measure);
        assert_eq!(texts(&rows), vec!["aaaa bbbb", "cccc dddd"]);
        assert!(rows.iter().all(|r| r.width <= 100.0));
        assert_eq!(rows[0].width, 90.0, "trailing space is not counted");
    }

    #[test]
    fn long_words_break_by_character_and_indent_applies() {
        let rows = wrap(&[plain("x abcdefghijklmnopqrstuvwxy")], 100.0, 20.0, &fixed_measure);
        assert_eq!(texts(&rows), vec!["x", "abcdefgh", "ijklmnop", "qrstuvwx", "y"]);
        assert_eq!(rows[1].runs[0].x, 20.0);
        assert!(rows.iter().all(|r| r.width <= 100.0 + 0.01));
    }

    #[test]
    fn styled_runs_keep_positions_and_merge_same_style() {
        let bold = SpanStyle {
            bold: true,
            ..Default::default()
        };
        let rows = wrap(
            &[plain("ab "), Span::new("cd", bold), plain(" ef gh")],
            1000.0,
            0.0,
            &fixed_measure,
        );
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.runs.len(), 3);
        assert_eq!(r.runs[0].text, "ab ");
        assert_eq!((r.runs[1].x, r.runs[1].w), (30.0, 22.0));
        assert_eq!(r.runs[2].text, " ef gh", "same-style words merge into one draw call");
        assert_eq!(r.runs[2].x, 52.0);
    }

    #[test]
    fn leading_whitespace_on_wrapped_rows_is_skipped() {
        let rows = wrap(&[plain("aaaaaaaaa      bbb")], 100.0, 0.0, &fixed_measure);
        assert_eq!(texts(&rows), vec!["aaaaaaaaa", "bbb"]);
    }
}
