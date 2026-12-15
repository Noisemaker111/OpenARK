//! UE 4.5 `UKismetStringLibrary` native thunks.

use crate::host::VmError;
use crate::value::Value;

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
            let hay = s(args, 0);
            let needle = s(args, 1);
            let use_case = args.get(2).is_some_and(Value::as_bool);
            let from_end = args.get(3).is_some_and(Value::as_bool);
            let start = args.get(4).map_or(0, Value::as_i32).max(0) as usize;
            let (h, n) = if use_case { (hay, needle) } else { (hay.to_lowercase(), needle.to_lowercase()) };
            let pos = if from_end {
                h.rfind(&n)
            } else if start < h.len() {
                h[start..].find(&n).map(|p| p + start)
            } else {
                None
            };
            Value::Int(pos.map_or(-1, |p| p as i32))
        }
        "startswith" => {
            let (src, pfx) = (s(args, 0), s(args, 1));
            let case_sensitive = args.get(2).is_some_and(|v| v.as_u8() == 0);
            Value::Bool(if case_sensitive { src.starts_with(&pfx) } else { src.to_lowercase().starts_with(&pfx.to_lowercase()) })
        }
        "endswith" => {
            let (src, sfx) = (s(args, 0), s(args, 1));
            let case_sensitive = args.get(2).is_some_and(|v| v.as_u8() == 0);
            Value::Bool(if case_sensitive { src.ends_with(&sfx) } else { src.to_lowercase().ends_with(&sfx.to_lowercase()) })
        }
        "replace" => {
            let (src, from, to) = (s(args, 0), s(args, 1), s(args, 2));
            if from.is_empty() { Value::Str(src) } else { Value::Str(src.replace(&from, &to)) }
        }
        "replaceinline" => {
            let (src, from, to) = (s(args, 0), s(args, 1), s(args, 2));
            if from.is_empty() {
                Value::Int(0)
            } else {
                let count = src.matches(&from).count() as i32;
                let replaced = src.replace(&from, &to);
                if let Some(slot) = args.first_mut() {
                    *slot = Value::Str(replaced);
                }
                Value::Int(count)
            }
        }
        "split" => {
            // Split(Source, InStr, LeftS out, RightS out, SearchCase, SearchDir) -> bool
            let (src, delim) = (s(args, 0), s(args, 1));
            if let Some(pos) = src.find(&delim) {
                if args.len() > 2 {
                    args[2] = Value::Str(src[..pos].to_string());
                }
                if args.len() > 3 {
                    args[3] = Value::Str(src[pos + delim.len()..].to_string());
                }
                Value::Bool(true)
            } else {
                Value::Bool(false)
            }
        }
        "parseintoarray" => {
            let src = s(args, 0);
            let delim = if args.len() > 1 { s(args, 1) } else { " ".into() };
            let cull_empty = args.get(2).map_or(true, Value::as_bool);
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
        "conv_stringtoint" => Value::Int(s(args, 0).trim().parse::<i32>().unwrap_or(0)),
        "conv_stringtofloat" => Value::Float(s(args, 0).trim().parse::<f32>().unwrap_or(0.0)),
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
