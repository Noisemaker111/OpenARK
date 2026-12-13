//! Arg specs shared by the CLI parser and the MCP input schema, plus the generic text renderer.

use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    /// `--name` -> `true`.
    Flag,
    /// `--name <text>` -> string.
    Text,
    /// `--name <n>` -> unsigned integer.
    Number,
    /// Bare required word (first unflagged token) -> string.
    Positional,
}

#[derive(Debug, Clone, Copy)]
pub struct Arg {
    /// CLI spelling without dashes (`password-stdin`); the JSON key is `key()` (`password_stdin`).
    pub name: &'static str,
    pub kind: ArgKind,
    pub help: &'static str,
}

impl Arg {
    pub const fn flag(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Flag, help }
    }
    pub const fn text(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Text, help }
    }
    pub const fn number(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Number, help }
    }
    pub const fn positional(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Positional, help }
    }
    pub fn key(&self) -> String {
        self.name.replace('-', "_")
    }
    pub fn cli_form(&self) -> String {
        match self.kind {
            ArgKind::Flag => format!("[--{}]", self.name),
            ArgKind::Text => format!("[--{} <{}>]", self.name, self.name),
            ArgKind::Number => format!("[--{} <N>]", self.name),
            ArgKind::Positional => format!("<{}>", self.name),
        }
    }
}

/// Parse the tokens after the command words into the JSON object the typed args deserialize from.
pub fn parse_command_args(specs: &[Arg], tokens: &[String]) -> Result<Value, String> {
    let mut out = Map::new();
    let mut positional = specs.iter().filter(|a| a.kind == ArgKind::Positional);
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if let Some(flag) = tok.strip_prefix("--") {
            let (name, inline) = match flag.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (flag, None),
            };
            let spec = specs
                .iter()
                .find(|a| a.name == name && a.kind != ArgKind::Positional)
                .ok_or_else(|| format!("Unknown argument: --{name}"))?;
            let value = match spec.kind {
                ArgKind::Flag if inline.is_none() => Value::Bool(true),
                ArgKind::Flag => return Err(format!("--{name} takes no value")),
                _ => {
                    let raw = match inline {
                        Some(v) => v,
                        None => {
                            i += 1;
                            tokens.get(i).cloned().ok_or_else(|| format!("Missing value for --{name}"))?
                        }
                    };
                    if spec.kind == ArgKind::Number {
                        Value::from(raw.parse::<u64>().map_err(|_| format!("--{name} needs a number, got '{raw}'"))?)
                    } else {
                        Value::String(raw)
                    }
                }
            };
            out.insert(spec.key(), value);
        } else {
            let spec = positional.next().ok_or_else(|| format!("Unexpected argument: {tok}"))?;
            out.insert(spec.key(), Value::String(tok.to_string()));
        }
        i += 1;
    }
    if let Some(missing) = positional.next() {
        return Err(format!("Missing <{}>", missing.name));
    }
    Ok(Value::Object(out))
}

/// JSON Schema for MCP `inputSchema`.
pub fn input_schema(specs: &[Arg]) -> Value {
    let mut props = Map::new();
    let mut required = Vec::new();
    for a in specs {
        let ty = match a.kind {
            ArgKind::Flag => "boolean",
            ArgKind::Number => "integer",
            ArgKind::Text | ArgKind::Positional => "string",
        };
        let mut p = json!({ "type": ty, "description": a.help });
        if a.kind == ArgKind::Number {
            p["minimum"] = json!(0);
        }
        props.insert(a.key(), p);
        if a.kind == ArgKind::Positional {
            required.push(Value::String(a.key()));
        }
    }
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

/// Generic human rendering: `key: value` lines, nested objects indented, arrays as `- item`.
pub fn render_text(v: &Value) -> String {
    let mut out = String::new();
    render(v, 0, &mut out);
    out.trim_end().to_string()
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::Null => Some("-".into()),
        Value::Bool(b) => Some(if *b { "yes" } else { "no" }.into()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Array(a) if a.is_empty() => Some("(none)".into()),
        _ => None,
    }
}

fn render(v: &Value, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                match scalar(val) {
                    Some(s) => out.push_str(&format!("{pad}{k}: {s}\n")),
                    None => {
                        out.push_str(&format!("{pad}{k}:\n"));
                        render(val, depth + 1, out);
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                match scalar(item) {
                    Some(s) => out.push_str(&format!("{pad}- {s}\n")),
                    None => {
                        out.push_str(&format!("{pad}-\n"));
                        render(item, depth + 1, out);
                    }
                }
            }
        }
        other => out.push_str(&format!("{pad}{}\n", scalar(other).unwrap_or_default())),
    }
}
