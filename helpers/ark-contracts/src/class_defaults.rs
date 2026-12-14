//! The class-defaults dump: what a server writes on `class-defaults.req` (`ark_server_abi::defaults`,
//! on the game thread) and what `arkpkg defaults` checks the packages' decoded class defaults
//! against (module 2 step 3 of the native server).
//!
//! Lines, tab-separated: first `K <class>` for each native class the server has
//! (`/Script/Engine.Actor`, ...: an object of any other native class cannot load there; classes, not
//! script packages, because a package can be there without its classes: the Linux server holds a
//! `/Script/TrueSkyPlugin` package after loading TheIsland, though its binary has no TrueSky
//! classes), then per default object
//! `C <default object path>`, then `V <key> <property class> <flags> <value>`
//! for each value the server writes of that object: every value of a property the request names
//! for it, and of any other property whose value differs from the parent class's default object
//! (or from zero, for a property the class adds). Paths have `.` between every level. Keys: `Name`, `Name#i` (static
//! array element i > 0), `<key>.Member`, `<key>[i]` (dynamic array element). Values: bools `true` or
//! `false`; bytes and integers in decimal, enum bytes the enumerator's name; floats `0x` and their
//! bits; names their text (`_N` for numbered ones); strings and asset paths [`quote`]d; objects their
//! path or `None`; arrays `n=<count>`, then their elements; structs `struct <Name>`, plus
//! ` bin=<hex>` when every member is a plain number (the bytes `SerializeBin` saves an immutable
//! struct as), then their members; `?` for what is not compared (text, lazy and weak pointers,
//! delegates).

use std::collections::{HashMap, HashSet};

/// Request file in the map's state dir, renamed into place whole. One line per default object the
/// packages hold, `W <path> <property>...` (tab-separated): the properties its package sets. The
/// server writes those whatever their value, so every package value has the server's to compare
/// against ([`request_line`], [`parse_request`]); other lines are ignored.
pub const CLASS_DEFAULTS_REQ: &str = "class-defaults.req";
/// The dump, written atomically next to it.
pub const CLASS_DEFAULTS_TXT: &str = "class-defaults.txt";

/// The property flag (bit 58) whose string values ARK's dedicated server empties on load:
/// `UStrProperty::SerializeItem` (server `0x1fbcff0`) reads the string, then empties it while
/// `GIsDoingDedicatedZeroOnLoad` is set and the property has this flag (UI text such as
/// `ItemDescription` and `BuffDescription.HUDMessage`). `UTextProperty::SerializeItem` does the same
/// for text, which the dump does not compare; no other property type checks the flag.
pub const CPF_ZERO_ON_DEDICATED_LOAD: u64 = 1 << 58;

/// One request line: a default object's path and the properties its package sets.
pub fn request_line(path: &str, names: &[String]) -> String {
    let mut s = format!("W\t{path}");
    for n in names {
        s.push('\t');
        s.push_str(n);
    }
    s.push('\n');
    s
}

/// The request: lowercased default-object path -> lowercased property names (`FName`s compare
/// without case).
pub fn parse_request(text: &str) -> HashMap<String, HashSet<String>> {
    let mut out: HashMap<String, HashSet<String>> = HashMap::new();
    for l in text.lines() {
        let mut f = l.split('\t');
        if f.next() != Some("W") {
            continue;
        }
        let Some(path) = f.next() else { continue };
        out.entry(path.to_ascii_lowercase()).or_default().extend(f.map(str::to_ascii_lowercase));
    }
    out
}

/// A string value: quoted, with `\`, tab, newline, carriage return and `"` escaped.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Bytes as lowercase hex.
pub fn hex(b: &[u8]) -> String {
    const D: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(char::from(D[usize::from(x >> 4)]));
        s.push(char::from(D[usize::from(x & 15)]));
    }
    s
}

/// One value of a default object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    pub key: String,
    pub kind: String,
    pub flags: u64,
    pub value: String,
}

/// One default object and its values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Object {
    pub path: String,
    pub values: Vec<Value>,
}

/// The whole dump: the server's native classes and its default objects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dump {
    pub classes: Vec<String>,
    pub objects: Vec<Object>,
}

pub fn class_line(path: &str) -> String {
    format!("K\t{path}\n")
}

pub fn object_line(path: &str) -> String {
    format!("C\t{path}\n")
}

pub fn value_line(v: &Value) -> String {
    format!("V\t{}\t{}\t{:#x}\t{}\n", v.key, v.kind, v.flags, v.value)
}

/// Reads a dump back.
pub fn parse(text: &str) -> Result<Dump, String> {
    let mut classes = Vec::new();
    let mut out: Vec<Object> = Vec::new();
    for (i, l) in text.lines().enumerate() {
        let mut f = l.splitn(5, '\t');
        match f.next() {
            Some("K") => classes.push(f.next().unwrap_or_default().to_string()),
            Some("C") => out.push(Object { path: f.next().unwrap_or_default().to_string(), values: Vec::new() }),
            Some("V") => {
                let (key, kind, flags, value) = (f.next(), f.next(), f.next(), f.next());
                let (Some(key), Some(kind), Some(flags), Some(value)) = (key, kind, flags, value) else {
                    return Err(format!("line {}: a value needs key, class, flags and value", i + 1));
                };
                let flags = u64::from_str_radix(flags.trim_start_matches("0x"), 16).map_err(|e| format!("line {}: flags {flags}: {e}", i + 1))?;
                let o = out.last_mut().ok_or_else(|| format!("line {}: a value before any object", i + 1))?;
                o.values.push(Value { key: key.into(), kind: kind.into(), flags, value: value.into() });
            }
            _ if l.is_empty() => {}
            _ => return Err(format!("line {}: not a native class, object or value", i + 1)),
        }
    }
    Ok(Dump { classes, objects: out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_strings_keep_tabs_and_quotes() {
        let v = Value { key: "Loc.X".into(), kind: "FloatProperty".into(), flags: 0x4001, value: "0x3f800000".into() };
        let s = Value { key: "Title".into(), kind: "StrProperty".into(), flags: 0, value: quote("a\t\"b\"\\\n") };
        assert_eq!(s.value, "\"a\\t\\\"b\\\"\\\\\\n\"");
        let text = [class_line("/Script/Engine.Actor"), object_line("/Game/Dinos/Rex.Default__Rex_C"), value_line(&v), value_line(&s)].concat();
        let dump = parse(&text).unwrap();
        assert_eq!(dump.classes, ["/Script/Engine.Actor"]);
        assert!(parse("S\t/Script/Engine\n").unwrap_err().contains("not a native class"));
        assert_eq!(dump.objects, vec![Object { path: "/Game/Dinos/Rex.Default__Rex_C".into(), values: vec![v, s] }]);
        assert_eq!(hex(&[0, 0x80, 0xff]), "0080ff");
        assert!(parse("V\tX\tIntProperty\t0x0\t1\n").unwrap_err().contains("before any object"));
        assert!(parse("C\tx\nV\tX\tIntProperty\n").unwrap_err().contains("needs key"));
    }

    #[test]
    fn a_request_names_each_objects_properties_without_case() {
        let text = [
            request_line("/Game/Dinos/Rex.Default__Rex_C", &["Health".into(), "bAlive".into()]),
            "dump\n".into(),
            request_line("/Game/Dinos/Rex.Default__Rex_C", &["Loc".into()]),
            request_line("/Game/Items/Empty.Default__Empty_C", &[]),
        ]
        .concat();
        let r = parse_request(&text);
        assert_eq!(r.len(), 2);
        let rex = &r["/game/dinos/rex.default__rex_c"];
        assert_eq!(rex.len(), 3);
        assert!(rex.contains("health") && rex.contains("balive") && rex.contains("loc"));
        assert!(r["/game/items/empty.default__empty_c"].is_empty());
    }
}
