//! Arg specs shared by the `ark` CLI parser, the HTTP/MCP input schema, the PC client
//! (`tools/server-mcp.ts` reads them from `GET /api/v1`), and the generic text renderer.
//! Same shape as the installer's `installer/src/api/args.rs`, plus words and pass-through.

use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    /// `--name` -> `true`.
    Flag,
    /// `--name <text>` -> string.
    Text,
    /// `--name <n>` -> unsigned integer.
    Number,
    /// `--name <json>` -> any JSON value (the CLI parses the text as JSON).
    Json,
    /// Bare required word -> string.
    Positional,
    /// Bare optional word -> string.
    Optional,
    /// Every remaining word joined by spaces -> one required string (`say hello all`,
    /// `save The Island`). The command's own flags still parse anywhere after it.
    Words,
    /// Every remaining token, flags included, passed through untouched -> array of strings.
    /// The command's own parser checks them (`stage`, `promote`, `testmap up` ...).
    Rest,
}

#[derive(Debug, Clone, Copy)]
pub struct Arg {
    /// CLI spelling without dashes (`dry-run`); the JSON key is `key()` (`dry_run`).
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
    pub const fn json(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Json, help }
    }
    pub const fn positional(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Positional, help }
    }
    pub const fn optional(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Optional, help }
    }
    pub const fn words(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Words, help }
    }
    pub const fn rest(name: &'static str, help: &'static str) -> Self {
        Arg { name, kind: ArgKind::Rest, help }
    }
    pub fn key(&self) -> String {
        self.name.replace('-', "_")
    }
    fn bare(&self) -> bool {
        matches!(self.kind, ArgKind::Positional | ArgKind::Optional | ArgKind::Words | ArgKind::Rest)
    }
    pub fn cli_form(&self) -> String {
        match self.kind {
            ArgKind::Flag => format!("[--{}]", self.name),
            ArgKind::Text | ArgKind::Json => format!("[--{} <{}>]", self.name, self.name),
            ArgKind::Number => format!("[--{} <N>]", self.name),
            ArgKind::Positional => format!("<{}>", self.name),
            ArgKind::Optional => format!("[<{}>]", self.name),
            ArgKind::Words => format!("<{}...>", self.name),
            ArgKind::Rest => format!("[{}...]", self.name),
        }
    }
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            ArgKind::Flag => "flag",
            ArgKind::Text => "text",
            ArgKind::Number => "number",
            ArgKind::Json => "json",
            ArgKind::Positional => "positional",
            ArgKind::Optional => "optional",
            ArgKind::Words => "words",
            ArgKind::Rest => "rest",
        }
    }
}

/// Parse the tokens after the command words into the JSON object the typed args deserialize from.
pub fn parse_command_args(specs: &[Arg], tokens: &[&str]) -> Result<Value, String> {
    let mut out = Map::new();
    let mut bare = specs.iter().filter(|a| a.bare()).peekable();
    // A words arg collects every later token that is not one of the command's flags.
    let mut words: Option<(&Arg, Vec<&str>)> = None;
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let flag = tok.strip_prefix("--").filter(|f| !f.is_empty());
        let spec = flag.and_then(|f| {
            let name = f.split_once('=').map_or(f, |(n, _)| n);
            specs.iter().find(|a| a.name == name && !a.bare())
        });
        match (flag, spec) {
            (Some(f), Some(spec)) => {
                let inline = f.split_once('=').map(|(_, v)| v.to_string());
                let value = match spec.kind {
                    ArgKind::Flag if inline.is_none() => Value::Bool(true),
                    ArgKind::Flag => return Err(format!("--{} takes no value", spec.name)),
                    _ => {
                        let raw = match inline {
                            Some(v) => v,
                            None => {
                                i += 1;
                                tokens.get(i).map(|t| t.to_string()).ok_or_else(|| format!("Missing value for --{}", spec.name))?
                            }
                        };
                        match spec.kind {
                            ArgKind::Number => Value::from(raw.parse::<u64>().map_err(|_| format!("--{} needs a number, got '{raw}'", spec.name))?),
                            ArgKind::Json => serde_json::from_str(&raw).map_err(|e| format!("--{} needs JSON ({e})", spec.name))?,
                            _ => Value::String(raw),
                        }
                    }
                };
                out.insert(spec.key(), value);
            }
            _ if words.is_some() => {
                // Inside the words: everything that is not one of this command's flags.
                if let Some((_, buf)) = words.as_mut() {
                    buf.push(tok);
                }
            }
            _ => {
                // An unknown `--flag` is an error unless a pass-through arg is next.
                if flag.is_some() && bare.peek().is_none_or(|a| a.kind != ArgKind::Rest) {
                    return Err(format!("Unknown argument: {tok}"));
                }
                let spec = match bare.next() {
                    Some(s) => s,
                    None if flag.is_some() => return Err(format!("Unknown argument: {tok}")),
                    None => return Err(format!("Unexpected argument: {tok}")),
                };
                match spec.kind {
                    ArgKind::Words => words = Some((spec, vec![tok])),
                    ArgKind::Rest => {
                        out.insert(spec.key(), Value::from(tokens[i..].iter().map(|t| t.to_string()).collect::<Vec<_>>()));
                        i = tokens.len();
                        continue;
                    }
                    _ => {
                        out.insert(spec.key(), Value::String(tok.to_string()));
                    }
                }
            }
        }
        i += 1;
    }
    if let Some((spec, buf)) = words {
        out.insert(spec.key(), Value::String(buf.join(" ")));
    }
    if let Some(missing) = bare.find(|a| matches!(a.kind, ArgKind::Positional | ArgKind::Words)) {
        return Err(format!("Missing <{}>", missing.name));
    }
    Ok(Value::Object(out))
}

/// The CLI tokens a JSON argument object stands for (HTTP/MCP calls to commands that run as
/// an `ark` process). Inverse of `parse_command_args`.
pub fn render_argv(specs: &[Arg], args: &Value) -> Result<Vec<String>, String> {
    let obj = match args {
        Value::Null => Map::new(),
        Value::Object(o) => o.clone(),
        _ => return Err("arguments must be a JSON object".into()),
    };
    for k in obj.keys() {
        if !specs.iter().any(|a| a.key() == *k) {
            return Err(format!("Unknown argument: {k}"));
        }
    }
    // Order: bare words first (legacy parsers read `<kind> <artifact>` positionally), then
    // flags, then the words/rest tail that swallows everything after it.
    let mut words = Vec::new();
    let mut flags = Vec::new();
    let mut bare = Vec::new();
    for a in specs {
        let Some(v) = obj.get(&a.key()).filter(|v| !v.is_null()) else {
            if matches!(a.kind, ArgKind::Positional | ArgKind::Words) {
                return Err(format!("Missing <{}>", a.name));
            }
            continue;
        };
        let s = |v: &Value| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        match a.kind {
            ArgKind::Flag => {
                if v.as_bool().ok_or_else(|| format!("{} must be true or false", a.key()))? {
                    flags.push(format!("--{}", a.name));
                }
            }
            ArgKind::Text | ArgKind::Number | ArgKind::Json => {
                flags.push(format!("--{}", a.name));
                flags.push(if a.kind == ArgKind::Json { v.to_string() } else { s(v) });
            }
            ArgKind::Positional | ArgKind::Optional => words.push(s(v)),
            ArgKind::Words => bare.extend(s(v).split_whitespace().map(String::from)),
            ArgKind::Rest => match v {
                Value::Array(items) => bare.extend(items.iter().map(s)),
                Value::String(t) => bare.extend(t.split_whitespace().map(String::from)),
                _ => return Err(format!("{} must be a list of words", a.key())),
            },
        }
    }
    words.extend(flags);
    words.extend(bare);
    Ok(words)
}

/// JSON Schema for the MCP `inputSchema`.
pub fn input_schema(specs: &[Arg]) -> Value {
    let mut props = Map::new();
    let mut required = Vec::new();
    for a in specs {
        let mut p = match a.kind {
            ArgKind::Flag => json!({ "type": "boolean" }),
            ArgKind::Number => json!({ "type": "integer", "minimum": 0 }),
            ArgKind::Json => json!({}),
            ArgKind::Rest => json!({ "type": "array", "items": { "type": "string" } }),
            _ => json!({ "type": "string" }),
        };
        p["description"] = json!(a.help);
        props.insert(a.key(), p);
        if matches!(a.kind, ArgKind::Positional | ArgKind::Words) {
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
        Value::Object(o) if o.is_empty() => Some("(none)".into()),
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

#[cfg(test)]
mod tests {
    use super::*;

    const SPECS: &[Arg] = &[
        Arg::positional("name", "setting"),
        Arg::optional("value", "value"),
        Arg::text("map", "map"),
        Arg::flag("dry-run", "preview"),
        Arg::number("lines", "lines"),
    ];

    #[test]
    fn parses_positionals_flags_and_round_trips_to_argv() {
        let v = parse_command_args(SPECS, &["TamingSpeedMultiplier", "3", "--map", "island", "--dry-run", "--lines=5"]).unwrap();
        assert_eq!(v, json!({ "name": "TamingSpeedMultiplier", "value": "3", "map": "island", "dry_run": true, "lines": 5 }));
        let argv = render_argv(SPECS, &v).unwrap();
        let toks: Vec<&str> = argv.iter().map(String::as_str).collect();
        assert_eq!(parse_command_args(SPECS, &toks).unwrap(), v);
        assert_eq!(parse_command_args(SPECS, &[]).unwrap_err(), "Missing <name>");
        assert!(parse_command_args(SPECS, &["a", "--nope"]).unwrap_err().contains("Unknown argument"));
        assert!(render_argv(SPECS, &json!({ "name": "x", "bogus": 1 })).unwrap_err().contains("bogus"));
    }

    #[test]
    fn words_join_and_rest_passes_flags_through() {
        let say = [Arg::words("message", "text")];
        assert_eq!(parse_command_args(&say, &["hello", "--all", "maps"]).unwrap(), json!({ "message": "hello --all maps" }));
        let dinos = [Arg::words("map", "m"), Arg::flag("all", "a")];
        assert_eq!(parse_command_args(&dinos, &["The", "Island", "--all"]).unwrap(), json!({ "map": "The Island", "all": true }));
        let stage = [Arg::positional("kind", "k"), Arg::flag("dry-run", "d"), Arg::rest("args", "a")];
        let v = parse_command_args(&stage, &["mod", "--dry-run", "123", "--map", "TheIsland"]).unwrap();
        assert_eq!(v, json!({ "kind": "mod", "dry_run": true, "args": ["123", "--map", "TheIsland"] }));
        assert_eq!(render_argv(&stage, &v).unwrap(), ["mod", "--dry-run", "123", "--map", "TheIsland"]);
        let schema = input_schema(&stage);
        assert_eq!(schema["required"], json!(["kind"]));
        assert_eq!(schema["properties"]["args"]["type"], "array");
    }
}
