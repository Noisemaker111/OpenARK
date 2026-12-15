//! UE 4.5 `UKismetStringLibrary` native thunks.

use crate::host::VmError;
use crate::value::{Value, parse_c_f32, parse_c_i32};

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "concat_strstr"
            | "len"
            | "getsubstring"
            | "left"
            | "right"
            | "mid"
            | "leftchop"
            | "rightchop"
            | "toupper"
            | "tolower"
            | "equalequal_strstr"
            | "equalequal_stristri"
            | "notequal_strstr"
            | "notequal_stristri"
            | "contains"
            | "findsubstring"
            | "startswith"
            | "endswith"
            | "replace"
            | "replaceinline"
            | "split"
            | "parseintoarray"
            | "joinstringarray"
            | "trim"
            | "trimtrailing"
            | "isnumeric"
            | "conv_inttostring"
            | "conv_floattostring"
            | "conv_bytetostring"
            | "conv_booltostring"
            | "conv_nametostring"
            | "conv_vectortostring"
            | "conv_rotatortostring"
            | "conv_objecttostring"
            | "conv_stringtoint"
            | "conv_stringtofloat"
            | "conv_stringtoname"
            | "buildstring_int"
            | "buildstring_float"
            | "buildstring_bool"
            | "buildstring_vector"
            | "buildstring_name"
            | "buildstring_object"
    )
}

fn s(args: &[Value], i: usize) -> String {
    args.get(i).map_or_else(String::new, Value::as_str_value)
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

pub fn call(lower_name: &str, args: &mut [Value]) -> Result<Option<Value>, VmError> {
    let v = match lower_name {
        "concat_strstr" => Value::Str(format!("{}{}", s(args, 0), s(args, 1))),
        "len" => Value::Int(s(args, 0).chars().count() as i32),
        "getsubstring" | "mid" => {
            let src = s(args, 0);
            let start = a(args, 1).as_i32().max(0) as usize;
            let count = a(args, 2).as_i32().max(0) as usize;
            Value::Str(src.chars().skip(start).take(count).collect())
        }
        "left" => {
            let src = s(args, 0);
            let count = a(args, 1).as_i32().max(0) as usize;
            Value::Str(src.chars().take(count).collect())
        }
        "right" => {
            let src = s(args, 0);
            let chars: Vec<char> = src.chars().collect();
            let count = (a(args, 1).as_i32().max(0) as usize).min(chars.len());
            Value::Str(chars[chars.len() - count..].iter().collect())
        }
        "leftchop" => {
            let src = s(args, 0);
            let chars: Vec<char> = src.chars().collect();
            let chop = (a(args, 1).as_i32().max(0) as usize).min(chars.len());
            Value::Str(chars[..chars.len() - chop].iter().collect())
        }
        "rightchop" => {
            let src = s(args, 0);
            let chop = a(args, 1).as_i32().max(0) as usize;
            Value::Str(src.chars().skip(chop).collect())
        }
        "toupper" => Value::Str(s(args, 0).to_uppercase()),
        "tolower" => Value::Str(s(args, 0).to_lowercase()),
        "equalequal_strstr" => Value::Bool(s(args, 0) == s(args, 1)),
        "equalequal_stristri" => Value::Bool(s(args, 0).eq_ignore_ascii_case(&s(args, 1))),
        "notequal_strstr" => Value::Bool(s(args, 0) != s(args, 1)),
        "notequal_stristri" => Value::Bool(!s(args, 0).eq_ignore_ascii_case(&s(args, 1))),
        "contains" => {
            let hay = s(args, 0);
            let needle = s(args, 1);
            let use_case = args.get(2).is_some_and(Value::as_bool);
            let found = if use_case { hay.contains(&needle) } else { hay.to_lowercase().contains(&needle.to_lowercase()) };
            Value::Bool(found)
        }
        "findsubstring" => {
            // Verified against UKismetStringLibrary::execFindSubstring (@ 0x1429d38b0) and
            // FString::Find (@ 0x141eab4b0): operates on character indices (UTF-8 safe) and
            // honors `StartPosition` for both `FromStart` and `FromEnd`.
            let hay: Vec<char> = s(args, 0).chars().collect();
            let needle: Vec<char> = s(args, 1).chars().collect();
            let use_case = args.get(2).is_some_and(Value::as_bool);
            let from_end = args.get(3).is_some_and(Value::as_bool);
            let start = args.get(4).map_or(-1, Value::as_i32);
            let pos = find_chars(&hay, &needle, use_case, from_end, start);
            Value::Int(pos.map_or(-1, |p| p as i32))
        }
        "startswith" => {
            // Verified against UKismetStringLibrary::execStartsWith (@ 0x1429d0e10): empty prefix returns false.
            let (src, pfx) = (s(args, 0), s(args, 1));
            if pfx.is_empty() {
                Value::Bool(false)
            } else {
                let case_sensitive = args.get(2).is_some_and(|v| v.as_u8() == 0);
                Value::Bool(if case_sensitive { src.starts_with(&pfx) } else { src.to_lowercase().starts_with(&pfx.to_lowercase()) })
            }
        }
        "endswith" => {
            // Verified against FString::EndsWith (@ 0x141eabc20): empty suffix returns false.
            let (src, sfx) = (s(args, 0), s(args, 1));
            if sfx.is_empty() {
                Value::Bool(false)
            } else {
                let case_sensitive = args.get(2).is_some_and(|v| v.as_u8() == 0);
                Value::Bool(if case_sensitive { src.ends_with(&sfx) } else { src.to_lowercase().ends_with(&sfx.to_lowercase()) })
            }
        }
        "replace" => {
            // Verified against UKismetStringLibrary::execReplace (@ 0x1429d1e10):
            // args[3] is `ESearchCase` (`0` = CaseSensitive, `1` = IgnoreCase).
            let (src, from, to) = (s(args, 0), s(args, 1), s(args, 2));
            let case_sensitive = args.get(3).is_none_or(|v| v.as_u8() == 0);
            let (replaced, _) = replace_with_case(&src, &from, &to, case_sensitive);
            Value::Str(replaced)
        }
        "replaceinline" => {
            // Verified against UKismetStringLibrary::execReplaceInline (@ 0x1429d1b30):
            // args[3] is `ESearchCase` (`0` = CaseSensitive, `1` = IgnoreCase).
            let (src, from, to) = (s(args, 0), s(args, 1), s(args, 2));
            let case_sensitive = args.get(3).is_none_or(|v| v.as_u8() == 0);
            let (replaced, count) = replace_with_case(&src, &from, &to, case_sensitive);
            if count > 0
                && let Some(slot) = args.first_mut()
            {
                *slot = Value::Str(replaced);
            }
            Value::Int(count)
        }
        "split" => {
            // Split(Source, InStr, LeftS out, RightS out, SearchCase, SearchDir) -> bool
            // Verified against UKismetStringLibrary::execSplit (@ 0x1429d10b0) & FString::Split (@ 0x1406f5e40):
            // `SearchCase`: 0 = CaseSensitive (default), 1 = IgnoreCase; `SearchDir`: 0 = FromStart, 1 = FromEnd.
            let hay: Vec<char> = s(args, 0).chars().collect();
            let delim: Vec<char> = s(args, 1).chars().collect();
            if delim.is_empty() {
                Value::Bool(false)
            } else {
                let case_sensitive = args.get(4).is_none_or(|v| v.as_u8() == 0);
                let from_end = args.get(5).is_some_and(|v| v.as_u8() != 0);
                if let Some(pos) = find_chars(&hay, &delim, case_sensitive, from_end, -1) {
                    if args.len() > 2 {
                        args[2] = Value::Str(hay[..pos].iter().collect());
                    }
                    if args.len() > 3 {
                        args[3] = Value::Str(hay[pos + delim.len()..].iter().collect());
                    }
                    Value::Bool(true)
                } else {
                    Value::Bool(false)
                }
            }
        }
        "parseintoarray" => {
            let src = s(args, 0);
            let delim = if args.len() > 1 { s(args, 1) } else { " ".into() };
            let cull_empty = args.get(2).is_none_or(Value::as_bool);
            let parts: Vec<Value> = src
                .split(&delim)
                .filter(|p| !cull_empty || !p.is_empty())
                .map(|p| Value::Str(p.to_string()))
                .collect();
            Value::Array(parts)
        }
        "joinstringarray" => {
            let sep = if args.len() > 1 { s(args, 1) } else { " ".into() };
            let joined = match args.first() {
                Some(Value::Array(items)) => items.iter().map(Value::as_str_value).collect::<Vec<_>>().join(&sep),
                _ => String::new(),
            };
            Value::Str(joined)
        }
        "trim" => Value::Str(s(args, 0).trim_start().to_string()),
        "trimtrailing" => Value::Str(s(args, 0).trim_end().to_string()),
        "isnumeric" => {
            let src = s(args, 0);
            Value::Bool(!src.is_empty() && src.trim().parse::<f64>().is_ok())
        }
        "conv_inttostring" => Value::Str(a(args, 0).as_i32().to_string()),
        "conv_floattostring" => Value::Str(format!("{}", a(args, 0).as_f32())),
        "conv_bytetostring" => Value::Str(a(args, 0).as_u8().to_string()),
        "conv_booltostring" => Value::Str(if a(args, 0).as_bool() { "true".into() } else { "false".into() }),
        "conv_nametostring" | "conv_vectortostring" | "conv_rotatortostring" | "conv_objecttostring" => {
            Value::Str(a(args, 0).as_str_value())
        }
        "conv_stringtoint" => Value::Int(parse_c_i32(&s(args, 0))),
        "conv_stringtofloat" => Value::Float(parse_c_f32(&s(args, 0))),
        "conv_stringtoname" => Value::Name(s(args, 0)),
        "buildstring_int"
        | "buildstring_float"
        | "buildstring_bool"
        | "buildstring_vector"
        | "buildstring_name"
        | "buildstring_object" => {
            // (AppendTo, Prefix, Value, Suffix)
            Value::Str(format!("{}{}{}{}", s(args, 0), s(args, 1), s(args, 2), s(args, 3)))
        }
        _ => return Ok(None),
    };
    Ok(Some(v))
}

#[inline]
fn char_eq(a: char, b: char, case_sensitive: bool) -> bool {
    if case_sensitive {
        a == b
    } else if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

/// Exact character-indexed `FString::Find` (@ `0x141eab4b0`) search supporting `SearchCase`,
/// `SearchDir` (`FromStart` / `FromEnd`), and `StartPosition` (`-1` = default start/end).
fn find_chars(hay: &[char], needle: &[char], case_sensitive: bool, from_end: bool, start_position: i32) -> Option<usize> {
    if !from_end {
        if hay.is_empty() {
            return needle.is_empty().then_some(0);
        }
        let start = if start_position < 0 {
            0
        } else {
            (start_position as usize).min(hay.len().saturating_sub(1))
        };
        if needle.is_empty() {
            return Some(start);
        }
        if needle.len() > hay.len() {
            return None;
        }
        let max_i = hay.len() - needle.len();
        for i in start..=max_i {
            if hay[i..i + needle.len()]
                .iter()
                .zip(needle.iter())
                .all(|(&a, &b)| char_eq(a, b, case_sensitive))
            {
                return Some(i);
            }
        }
        None
    } else {
        let min_sub = needle.len().max(1);
        let end_pos = if start_position < 0 {
            hay.len()
        } else {
            (start_position as usize).min(hay.len())
        };
        let first_idx = end_pos as isize - min_sub as isize;
        if first_idx < 0 {
            return None;
        }
        for i in (0..=first_idx as usize).rev() {
            if i + needle.len() <= hay.len()
                && hay[i..i + needle.len()]
                    .iter()
                    .zip(needle.iter())
                    .all(|(&a, &b)| char_eq(a, b, case_sensitive))
            {
                return Some(i);
            }
        }
        None
    }
}

fn replace_with_case(src: &str, from: &str, to: &str, case_sensitive: bool) -> (String, i32) {
    if from.is_empty() {
        return (src.to_string(), 0);
    }
    if case_sensitive {
        let count = src.matches(from).count() as i32;
        return (src.replace(from, to), count);
    }
    let hay: Vec<char> = src.chars().collect();
    let needle: Vec<char> = from.chars().collect();
    if needle.len() > hay.len() {
        return (src.to_string(), 0);
    }
    let mut out = String::with_capacity(src.len());
    let mut count = 0i32;
    let mut i = 0usize;
    while i < hay.len() {
        if i + needle.len() <= hay.len()
            && hay[i..i + needle.len()]
                .iter()
                .zip(needle.iter())
                .all(|(&a, &b)| char_eq(a, b, false))
        {
            out.push_str(to);
            i += needle.len();
            count += 1;
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    (out, count)
}
