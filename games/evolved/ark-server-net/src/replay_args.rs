//! Lossless `WireValue` -> `PropValue` conversion for gameplay replay of decoded RPCs.
//!
//! Recorded `.wire.jsonl` traces store RPC arguments as named `WireValue`s
//! ([`crate::wire_proxy::WireValue::from_prop`]): scalars keep their kind, but
//! structs/vectors/rotators all become positional arrays, objects become
//! `Guid(n)`, `FName`s become `"#<hardcoded index>"` or `"<name>_<number>"`
//! strings, and `ItemNetInfo`/`RepMovement`/`UniqueNetIdRepl` collapse to their
//! Rust `Debug` strings. This module inverts that encoding against the verified
//! stock (+ generated inherited) `ClassNetCache` parameter schema for the RPC,
//! so the returned `Vec<PropValue>` is exactly what `ClassNetCache::encode_rpc`
//! expects, in schema order:
//!
//! - Arguments are matched by parameter name (an `arg<i>` positional alias is
//!   also accepted). A parameter absent from the recording is filled with its
//!   stock default (`PropType::default_value()`), mirroring UE 4.5's
//!   default-elision on the wire (`SendPropertiesForRPC`). Unknown or duplicate
//!   argument names are errors — silently dropping recorded data would not be
//!   lossless.
//! - Numeric kinds are interchangeable within range: a recording round-trips
//!   integral floats as JSON integers (`1`, `0`), so `Int`/`UInt`/`Float`
//!   wire values convert to any numeric property kind with range/integrality
//!   checks. Out-of-range or fractional-to-integer conversions are errors.
//! - Every `Guid` reference — object parameters, `NetworkGuid` values, and
//!   GUIDs nested inside structs, arrays, and `ItemNetInfo.item_archetype` —
//!   is passed through the `remap` callback. `None` means "unresolved" and is
//!   an error, except for the session-independent sentinels `0` (invalid) and
//!   `1` (default object), which pass through unchanged when unmapped.
//! - The `Debug`-string forms of `ItemNetInfo`, `RepMovement`, and
//!   `UniqueNetIdRepl` produced by `WireValue::from_prop` are parsed back
//!   field-by-field (including Rust string unescaping).
//!
//! Class resolution mirrors the passive decoder (`wire_proxy::resolve_class`
//! plus its generated-cache retry): exact stock class first, then the
//! generated inherited cache for the class, then the Blueprint fallback
//! parent's stock and generated caches. When several candidate schemas define
//! the same RPC name, the candidate whose parameter names match the recorded
//! arguments wins, so a stock/generated parameter-list divergence can never
//! silently misalign the conversion.

use crate::bitstream::{NetName, RepMovement, Rotator, UniqueNetIdRepl, Vec3};
use crate::gen_layouts::find_gen_class;
use crate::netguid::NetworkGuid;
use crate::replayout::{ItemNetInfo, PropType, PropValue, RpcFunctionDef};
use crate::stock_layouts::find_stock_class;
use crate::wire_proxy::WireValue;
use std::collections::HashSet;

/// Converts recorded RPC arguments for `class::<name>` into schema-ordered
/// `PropValue`s ready for `ClassNetCache::encode_rpc`, applying `remap` to
/// every nested NetGUID reference. See the module docs for the exact rules.
pub fn rpc_args(
    class: &str,
    name: &str,
    args: &[(String, WireValue)],
    remap: &dyn Fn(u32) -> Option<u32>,
) -> Result<Vec<PropValue>, String> {
    let defs = candidate_defs(class, name)?;
    let def = pick_def(&defs, args);
    let ctx = format!("RPC {class}::{name}");

    // Map each provided (named) argument onto its schema slot.
    let mut slots: Vec<Option<&WireValue>> = vec![None; def.params.len()];
    for (arg_name, value) in args {
        let idx = def
            .params
            .iter()
            .position(|(pname, _)| pname == arg_name)
            .or_else(|| arg_alias_index(arg_name).filter(|&i| i < def.params.len()))
            .ok_or_else(|| {
                format!(
                    "{ctx}: unknown argument '{arg_name}' (params: {})",
                    def.params
                        .iter()
                        .map(|(p, _)| p.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
        if slots[idx].is_some() {
            return Err(format!("{ctx}: duplicate argument '{arg_name}'"));
        }
        slots[idx] = Some(value);
    }

    let mut out = Vec::with_capacity(def.params.len());
    for ((pname, pty), slot) in def.params.iter().zip(slots.iter()) {
        match slot {
            Some(value) => {
                out.push(convert_value(pty, value, remap).map_err(|e| format!("{ctx} {pname}: {e}"))?);
            }
            // Omitted on the wire/recorded as default: fill the stock default,
            // exactly as `decode_rpc` expands an elided non-default bit.
            None => out.push(pty.default_value()),
        }
    }
    Ok(out)
}

/// `arg<i>` positional alias used by the decoder when a parameter name is lost.
fn arg_alias_index(name: &str) -> Option<usize> {
    name.strip_prefix("arg")?.parse::<usize>().ok()
}

// ---------------------------------------------------------------------------
// Class / RPC schema resolution (mirrors wire_proxy::resolve_class + retry)
// ---------------------------------------------------------------------------

/// Short class name from a UE object path (`/Script/Engine.Actor` -> `Actor`,
/// `Default__ShooterCharacter` -> `ShooterCharacter`).
fn short_class_name(path: &str) -> String {
    let last = path.rsplit(['.', ':']).next().unwrap_or(path);
    last.strip_prefix("Default__").unwrap_or(last).to_string()
}

/// Heuristic component-class resolution for stably-named subobject instances
/// (same table as `wire_proxy::component_class_for_instance`).
fn component_class_for_instance(instance_name: &str) -> Option<&'static str> {
    if instance_name.contains("CharacterStatus") {
        Some("PrimalCharacterStatusComponent")
    } else if instance_name.contains("HierarchicalInstancedStaticMeshComponent") {
        Some("HierarchicalInstancedStaticMeshComponent")
    } else if instance_name.contains("InstancedStaticMeshComponent") {
        Some("InstancedStaticMeshComponent")
    } else if instance_name.contains("InventoryComponent")
        || instance_name.contains("PrimalInventory")
        || instance_name == "Digestion_Inventory"
        || instance_name == "BaseInventory"
        || instance_name.ends_with("_Inventory")
    {
        Some("PrimalInventoryComponent")
    } else if instance_name.contains("MovementComponent") || instance_name.contains("CharMoveComp") {
        Some("CharacterMovementComponent")
    } else {
        None
    }
}

use crate::wire_proxy::fallback_parent_class;

/// Ordered candidate class short names to try for an RPC schema: the class
/// itself, its component-class mapping, and its Blueprint fallback parent,
/// each expanded with one stock/generated superclass hop, deduplicated.
fn candidate_classes(class: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |name: &str, out: &mut Vec<String>| {
        if !name.is_empty() && !out.iter().any(|c| c == name) {
            out.push(name.to_string());
        }
    };
    let short = short_class_name(class);
    push(&short, &mut out);
    if let Some(c) = component_class_for_instance(&short) {
        push(c, &mut out);
    }
    if let Some(p) = fallback_parent_class(&short) {
        push(p, &mut out);
    }
    // One superclass hop per known candidate (stock spec or generated spec);
    // generated inherited caches already walk the full chain, this covers
    // stock-only parents whose RPCs live on a generated ancestor.
    let seeds = out.clone();
    for seed in &seeds {
        if let Some(spec) = find_stock_class(seed)
            && let Some(super_path) = spec.super_class
        {
            push(&short_class_name(super_path), &mut out);
        }
        if let Some(generated) = find_gen_class(seed)
            && let Some(super_path) = generated.super_class
        {
            push(&short_class_name(super_path), &mut out);
        }
    }
    out
}

/// Every distinct `RpcFunctionDef` named `name` offered by the candidate
/// classes, in decoder preference order (stock before generated per class).
fn candidate_defs(class: &str, name: &str) -> Result<Vec<RpcFunctionDef>, String> {
    let mut defs: Vec<RpcFunctionDef> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let candidates = candidate_classes(class);
    for cand in &candidates {
        let mut consider = |def: RpcFunctionDef, defs: &mut Vec<RpcFunctionDef>| {
            let sig = format!("{}:{:?}", def.name, def.params);
            if seen.insert(sig) {
                defs.push(def);
            }
        };
        if let Some(spec) = find_stock_class(cand) {
            let cache = spec.build_class_net_cache();
            if let Some(idx) = cache.index_of(name)
                && let Some(def) = cache.get_by_index(idx)
            {
                consider(def.clone(), &mut defs);
            }
        }
        if let Some(generated) = find_gen_class(cand) {
            let cache = generated.build_inherited_class_net_cache();
            if let Some(idx) = cache.index_of(name)
                && let Some(def) = cache.get_by_index(idx)
            {
                consider(def.clone(), &mut defs);
            }
        }
    }
    if defs.is_empty() {
        return Err(format!(
            "no stock/generated RPC '{name}' for class '{class}' (tried: {})",
            candidates.join(", ")
        ));
    }
    Ok(defs)
}

/// Picks the candidate schema whose parameter names match the recorded
/// arguments: exact name-set match first, then a schema covering every
/// provided name (omitted defaults allowed), then decoder preference order.
fn pick_def<'a>(defs: &'a [RpcFunctionDef], args: &[(String, WireValue)]) -> &'a RpcFunctionDef {
    let provided: HashSet<&str> = args.iter().map(|(n, _)| n.as_str()).collect();
    let is_alias = |n: &str| arg_alias_index(n).is_some();
    if let Some(def) = defs.iter().find(|d| {
        let names: HashSet<&str> = d.params.iter().map(|(p, _)| p.as_str()).collect();
        names.len() == provided.iter().filter(|n| !is_alias(n)).count()
            && provided.iter().filter(|n| !is_alias(n)).all(|n| names.contains(n))
    }) {
        return def;
    }
    if let Some(def) = defs.iter().find(|d| {
        provided
            .iter()
            .all(|n| is_alias(n) || d.params.iter().any(|(p, _)| p == n))
    }) {
        return def;
    }
    &defs[0]
}

// ---------------------------------------------------------------------------
// GUID remapping
// ---------------------------------------------------------------------------

fn remap_guid(g: u32, remap: &dyn Fn(u32) -> Option<u32>, path: &str) -> Result<NetworkGuid, String> {
    match remap(g) {
        Some(mapped) => Ok(NetworkGuid(mapped)),
        // 0 = invalid, 1 = default object: session-independent sentinels.
        None if g <= 1 => Ok(NetworkGuid(g)),
        None => Err(format!("{path}: unresolved GUID {g} (remap returned None)")),
    }
}

fn guid_of(value: &WireValue, remap: &dyn Fn(u32) -> Option<u32>, path: &str) -> Result<NetworkGuid, String> {
    let g = match value {
        WireValue::Guid(g) => *g,
        WireValue::UInt(g) => u32::try_from(*g).map_err(|_| format!("{path}: GUID {g} exceeds u32"))?,
        WireValue::Int(g) => u32::try_from(*g).map_err(|_| format!("{path}: GUID {g} is not a valid u32"))?,
        WireValue::Str(s) => s
            .strip_prefix("guid:")
            .and_then(|n| n.trim().parse::<u32>().ok())
            .ok_or_else(|| format!("{path}: expected a GUID reference, got string {s:?}"))?,
        other => return Err(format!("{path}: expected a GUID reference, got {other:?}")),
    };
    remap_guid(g, remap, path)
}

// ---------------------------------------------------------------------------
// Numeric coercion (recordings collapse integral floats to ints and back)
// ---------------------------------------------------------------------------

fn num_i64(value: &WireValue) -> Option<i64> {
    match value {
        WireValue::Int(v) => Some(*v),
        WireValue::UInt(v) => i64::try_from(*v).ok(),
        WireValue::Float(f) => {
            if f.is_finite() && f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
                Some(*f as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn num_u64(value: &WireValue) -> Option<u64> {
    match value {
        WireValue::UInt(v) => Some(*v),
        WireValue::Int(v) => u64::try_from(*v).ok(),
        WireValue::Float(f) => {
            if f.is_finite() && f.fract() == 0.0 && *f >= 0.0 && *f <= u64::MAX as f64 {
                Some(*f as u64)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn num_f64(value: &WireValue) -> Option<f64> {
    match value {
        WireValue::Float(f) => Some(*f),
        WireValue::Int(v) => Some(*v as f64),
        WireValue::UInt(v) => Some(*v as f64),
        _ => None,
    }
}

fn as_bool(value: &WireValue, path: &str) -> Result<bool, String> {
    match value {
        WireValue::Bool(b) => Ok(*b),
        WireValue::Int(0) | WireValue::UInt(0) => Ok(false),
        WireValue::Int(1) | WireValue::UInt(1) => Ok(true),
        other => Err(format!("{path}: expected a bool, got {other:?}")),
    }
}

fn as_byte(value: &WireValue, path: &str) -> Result<u8, String> {
    match num_u64(value) {
        Some(v) if v <= u64::from(u8::MAX) => Ok(v as u8),
        _ => Err(format!("{path}: expected a byte (0..=255), got {value:?}")),
    }
}

fn as_f32(value: &WireValue, path: &str) -> Result<f32, String> {
    num_f64(value)
        .map(|f| f as f32)
        .ok_or_else(|| format!("{path}: expected a number, got {value:?}"))
}

fn vec3_of(value: &WireValue, path: &str) -> Result<Vec3, String> {
    let WireValue::Array(items) = value else {
        return Err(format!("{path}: expected a [x, y, z] array, got {value:?}"));
    };
    if items.len() != 3 {
        return Err(format!(
            "{path}: expected a 3-element vector, got {} elements",
            items.len()
        ));
    }
    Ok(Vec3::new(
        as_f32(&items[0], &format!("{path}[0]"))?,
        as_f32(&items[1], &format!("{path}[1]"))?,
        as_f32(&items[2], &format!("{path}[2]"))?,
    ))
}

/// Inverts `WireValue::from_prop`'s `FName` insufficiency: `"#<index>"` is a
/// hardcoded name, `"<name>_<number>"` (last `_` followed by an integer) is a
/// dynamic name, and any other string is a dynamic name with number 0.
fn parse_net_name(s: &str) -> NetName {
    if let Some(idx) = s.strip_prefix('#')
        && !idx.is_empty()
        && idx.bytes().all(|b| b.is_ascii_digit())
        && let Ok(i) = idx.parse::<u32>()
    {
        return NetName::Hardcoded(i);
    }
    if let Some(pos) = s.rfind('_')
        && pos + 1 < s.len()
    {
        let suffix = &s[pos + 1..];
        let digits = suffix.strip_prefix('-').unwrap_or(suffix);
        if !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(number) = suffix.parse::<i32>()
        {
            return NetName::Dynamic {
                name: s[..pos].to_string(),
                number,
            };
        }
    }
    NetName::Dynamic {
        name: s.to_string(),
        number: 0,
    }
}

// ---------------------------------------------------------------------------
// Rust `Debug`-string recovery for the prop kinds from_prop cannot structure
// (ItemNetInfo / RepMovement / UniqueNetIdRepl fall back to Str(Debug)).
// ---------------------------------------------------------------------------

/// Splits `body` on top-level commas, respecting strings and `()[]{}` nesting.
fn split_top_level(body: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    let mut cur = String::new();
    for ch in body.chars() {
        if in_str {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                cur.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                parts.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    parts
}

/// Parses a Rust `Debug` struct body (`Name { f1: v1, f2: v2 }`, optionally
/// wrapped once by `from_prop`'s enum-variant shell) into `(field, token)` pairs.
pub(crate) fn debug_fields(token: &str, path: &str) -> Result<Vec<(String, String)>, String> {
    let mut body = token.trim();
    // Strip one `Variant(...)` wrapper layer if present.
    if let Some(rest) = body.split_once('(').map(|(_, r)| r)
        && body.ends_with(')')
    {
        let inner = rest[..rest.len() - 1].trim();
        if inner.contains('{') {
            body = inner;
        }
    }
    let open = body
        .find('{')
        .ok_or_else(|| format!("{path}: expected a Debug struct, got {token:.80}"))?;
    let close = body
        .rfind('}')
        .ok_or_else(|| format!("{path}: unterminated Debug struct in {token:.80}"))?;
    let inner = &body[open + 1..close];
    let mut fields = Vec::new();
    for segment in split_top_level(inner) {
        let Some((name, value)) = segment.split_once(':') else {
            return Err(format!("{path}: malformed Debug field {segment:.60}"));
        };
        fields.push((name.trim().to_string(), value.trim().to_string()));
    }
    Ok(fields)
}

fn debug_field<'a>(fields: &'a [(String, String)], name: &str, path: &str) -> Result<&'a str, String> {
    fields
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
        .ok_or_else(|| format!("{path}: Debug string is missing field '{name}'"))
}

/// Unescapes a Rust `Debug`-quoted string token (the inverse of `{:?}` on `String`).
fn parse_debug_string(token: &str, path: &str) -> Result<String, String> {
    let token = token.trim();
    let mut chars = token.chars();
    if chars.next() != Some('"') {
        return Err(format!("{path}: expected a quoted Debug string, got {token:.60}"));
    }
    let mut out = String::new();
    loop {
        match chars.next() {
            None => return Err(format!("{path}: unterminated Debug string {token:.60}")),
            Some('"') => return Ok(out),
            Some('\\') => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('0') => out.push('\0'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some('u') => {
                    if chars.next() != Some('{') {
                        return Err(format!("{path}: malformed unicode escape in {token:.60}"));
                    }
                    let mut hex = String::new();
                    loop {
                        match chars.next() {
                            Some('}') => break,
                            Some(c) if c.is_ascii_hexdigit() => hex.push(c),
                            _ => return Err(format!("{path}: malformed unicode escape in {token:.60}")),
                        }
                    }
                    let cp = u32::from_str_radix(&hex, 16)
                        .map_err(|_| format!("{path}: malformed unicode escape in {token:.60}"))?;
                    let ch =
                        char::from_u32(cp).ok_or_else(|| format!("{path}: invalid unicode scalar in {token:.60}"))?;
                    out.push(ch);
                }
                other => return Err(format!("{path}: unsupported escape {other:?} in {token:.60}")),
            },
            Some(c) => out.push(c),
        }
    }
}

fn debug_bool(token: &str, path: &str) -> Result<bool, String> {
    match token.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!("{path}: expected a Debug bool, got {other:.40}")),
    }
}

fn debug_f64(token: &str, path: &str) -> Result<f64, String> {
    token
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("{path}: expected a Debug float, got {token:.40}"))
}

fn debug_vec3(token: &str, path: &str) -> Result<Vec3, String> {
    let fields = debug_fields(token, path)?;
    Ok(Vec3::new(
        debug_f64(debug_field(&fields, "x", path)?, path)? as f32,
        debug_f64(debug_field(&fields, "y", path)?, path)? as f32,
        debug_f64(debug_field(&fields, "z", path)?, path)? as f32,
    ))
}

fn parse_item_fields(
    token: &str,
    remap: &dyn Fn(u32) -> Option<u32>,
    path: &str,
) -> Result<crate::item_data::CustomItemFields, String> {
    use crate::item_data::{CustomItemData, CustomItemFields, ResourceRequirement};
    let list = |fields: &[(String,String)], key: &str| -> Result<Vec<String>,String> {
        let body = debug_field(fields,key,path)?.strip_prefix('[')
            .and_then(|s| s.strip_suffix(']')).ok_or_else(|| format!("{path}: invalid {key} array"))?;
        Ok(split_top_level(body))
    };
    let guid = |s: &str| {
        let id = s.strip_prefix("NetworkGuid(").and_then(|s| s.strip_suffix(')'))
            .and_then(|s| s.parse().ok()).ok_or_else(|| format!("{path}: invalid item object"))?;
        remap_guid(id,remap,path)
    };
    let name = |s: &str| -> Result<NetName,String> {
        if let Some(n) = s.strip_prefix("Hardcoded(").and_then(|s|s.strip_suffix(')')) {
            return n.parse().map(NetName::Hardcoded).map_err(|_| format!("{path}: invalid name"));
        }
        let fields = debug_fields(s,path)?;
        Ok(NetName::Dynamic {
            name: parse_debug_string(debug_field(&fields,"name",path)?,path)?,
            number: debug_field(&fields,"number",path)?.parse().map_err(|_| format!("{path}: invalid number"))?,
        })
    };
    let fields = debug_fields(token,path)?;
    let mut data = CustomItemFields::default();
    for token in list(&fields,"records")? {
        let f = debug_fields(&token,path)?;
        let key = match debug_field(&f,"name",path)? {
            "None" => None,
            s => Some(name(s.strip_prefix("Some(").and_then(|s|s.strip_suffix(')'))
                .ok_or_else(|| format!("{path}: invalid custom data name"))?)?),
        };
        data.records.push(CustomItemData {
            name:key,
            strings:list(&f,"strings")?.iter().map(|s|parse_debug_string(s,path)).collect::<Result<_,_>>()?,
            floats:list(&f,"floats")?.iter().map(|s|s.parse().map_err(|_|format!("{path}: invalid float"))).collect::<Result<_,_>>()?,
            objects:list(&f,"objects")?.iter().map(|s|guid(s)).collect::<Result<_,_>>()?,
            classes:list(&f,"classes")?.iter().map(|s|guid(s)).collect::<Result<_,_>>()?,
            names:list(&f,"names")?.iter().map(|s|name(s)).collect::<Result<_,_>>()?,
            doubles:list(&f,"doubles")?.iter().map(|s|debug_f64(s,path)).collect::<Result<_,_>>()?,
        });
    }
    for color in list(&fields,"colors")? {
        data.colors.push(color.parse().map_err(|_| format!("{path}: invalid color"))?);
    }
    for token in list(&fields,"resources")? {
        let f = debug_fields(&token,path)?;
        data.resources.push(ResourceRequirement {
            amount:debug_field(&f,"amount",path)?.parse().map_err(|_| format!("{path}: invalid resource amount"))?,
            class:guid(debug_field(&f,"class",path)?)?,
            exact:debug_bool(debug_field(&f,"exact",path)?,path)?,
        });
    }
    Ok(data)
}

fn parse_item_net_info(s: &str, remap: &dyn Fn(u32) -> Option<u32>, path: &str) -> Result<ItemNetInfo, String> {
    let fields = debug_fields(s, path)?;
    let custom_item_data = fields.iter().find(|(key,_)| key == "custom_item_data")
        .map(|(_,value)| parse_item_fields(value,remap,path)).transpose()?.unwrap_or_default();
    let archetype_token = debug_field(&fields, "item_archetype", path)?;
    let archetype_raw: u32 = archetype_token
        .trim()
        .strip_prefix("NetworkGuid(")
        .and_then(|r| r.strip_suffix(')'))
        .and_then(|n| n.trim().parse::<u32>().ok())
        .ok_or_else(|| format!("{path}: malformed item_archetype {archetype_token:.40}"))?;
    let item_archetype = remap_guid(archetype_raw, remap, &format!("{path}.item_archetype"))?;
    let num = |name: &str| -> Result<String, String> { Ok(debug_field(&fields, name, path)?.trim().to_string()) };
    let u32_of = |name: &str| -> Result<u32, String> {
        num(name)?
            .parse::<u32>()
            .map_err(|_| format!("{path}: field '{name}' is not a u32"))
    };
    let i32_of = |name: &str| -> Result<i32, String> {
        num(name)?
            .parse::<i32>()
            .map_err(|_| format!("{path}: field '{name}' is not an i32"))
    };
    let stats_token = debug_field(&fields, "item_stat_values", path)?.trim();
    let stats_inner = stats_token
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .ok_or_else(|| format!("{path}: malformed item_stat_values {stats_token:.60}"))?;
    let mut item_stat_values = [0u16; 8];
    let stats: Vec<u16> = if stats_inner.trim().is_empty() {
        Vec::new()
    } else {
        stats_inner
            .split(',')
            .map(|p| {
                p.trim()
                    .parse::<u16>()
                    .map_err(|_| format!("{path}: malformed item_stat_values {stats_token:.60}"))
            })
            .collect::<Result<Vec<u16>, String>>()?
    };
    if stats.len() != item_stat_values.len() {
        return Err(format!(
            "{path}: item_stat_values has {} entries, expected 8",
            stats.len()
        ));
    }
    item_stat_values.copy_from_slice(&stats);
    Ok(ItemNetInfo {
        item_archetype,
        item_id1: u32_of("item_id1")?,
        item_id2: u32_of("item_id2")?,
        item_quantity: u32_of("item_quantity")?,
        custom_item_id: i32_of("custom_item_id")?,
        slot_index: i32_of("slot_index")?,
        creation_time: debug_f64(debug_field(&fields, "creation_time", path)?, path)?,
        custom_item_name: parse_debug_string(debug_field(&fields, "custom_item_name", path)?, path)?,
        custom_item_description: parse_debug_string(debug_field(&fields, "custom_item_description", path)?, path)?,
        is_blueprint: debug_bool(debug_field(&fields, "is_blueprint", path)?, path)?,
        is_engram: debug_bool(debug_field(&fields, "is_engram", path)?, path)?,
        allow_removal_from_inventory: debug_bool(debug_field(&fields, "allow_removal_from_inventory", path)?, path)?,
        hide_from_inventory_display: debug_bool(debug_field(&fields, "hide_from_inventory_display", path)?, path)?,
        durability: debug_f64(debug_field(&fields, "durability", path)?, path)? as f32,
        default_durability: debug_f64(debug_field(&fields, "default_durability", path)?, path)? as f32,
        item_rating: debug_f64(debug_field(&fields, "item_rating", path)?, path)? as f32,
        item_quality_index: debug_field(&fields, "item_quality_index", path)?
            .trim()
            .parse::<u8>()
            .map_err(|_| format!("{path}: field 'item_quality_index' is not a u8"))?,
        use_item_stats: debug_bool(debug_field(&fields, "use_item_stats", path)?, path)?,
        item_stat_values,
        custom_item_data,
    })
}

fn parse_rep_movement(s: &str, path: &str) -> Result<RepMovement, String> {
    let fields = debug_fields(s, path)?;
    let rotation_fields = debug_fields(debug_field(&fields, "rotation", path)?, path)?;
    Ok(RepMovement {
        simulated_physic_sleep: debug_bool(debug_field(&fields, "simulated_physic_sleep", path)?, path)?,
        rep_physics: debug_bool(debug_field(&fields, "rep_physics", path)?, path)?,
        compressed_rotation: debug_bool(debug_field(&fields, "compressed_rotation", path)?, path)?,
        compressed_rotation_pitch: debug_bool(debug_field(&fields, "compressed_rotation_pitch", path)?, path)?,
        linear_velocity_hq: debug_bool(debug_field(&fields, "linear_velocity_hq", path)?, path)?,
        location: debug_vec3(debug_field(&fields, "location", path)?, path)?,
        rotation: Rotator::new(
            debug_f64(debug_field(&rotation_fields, "pitch", path)?, path)? as f32,
            debug_f64(debug_field(&rotation_fields, "yaw", path)?, path)? as f32,
            debug_f64(debug_field(&rotation_fields, "roll", path)?, path)? as f32,
        ),
        linear_velocity: debug_vec3(debug_field(&fields, "linear_velocity", path)?, path)?,
        angular_velocity: debug_vec3(debug_field(&fields, "angular_velocity", path)?, path)?,
    })
}

fn parse_unique_net_id(value: &WireValue, path: &str) -> Result<UniqueNetIdRepl, String> {
    match value {
        WireValue::Str(s) => {
            let t = s.trim();
            if let Some(inner) = t.strip_prefix("UniqueNetId(") {
                if inner.contains("None") && !inner.contains("Some(") {
                    return Ok(UniqueNetIdRepl(None));
                }
                // `UniqueNetIdRepl(Some("7656..."))`: the payload is the first quoted string.
                let start = inner
                    .find('"')
                    .ok_or_else(|| format!("{path}: malformed UniqueNetId Debug {s:.60}"))?;
                return parse_debug_string(&inner[start..], path).map(|v| UniqueNetIdRepl(Some(v)));
            }
            if t.is_empty() {
                Ok(UniqueNetIdRepl(None))
            } else {
                Ok(UniqueNetIdRepl(Some(t.to_string())))
            }
        }
        WireValue::UInt(v) => Ok(UniqueNetIdRepl(Some(v.to_string()))),
        WireValue::Int(v) if *v >= 0 => Ok(UniqueNetIdRepl(Some(v.to_string()))),
        other => Err(format!("{path}: expected a UniqueNetId string, got {other:?}")),
    }
}

// ---------------------------------------------------------------------------
// Recursive value conversion
// ---------------------------------------------------------------------------

fn convert_value(ty: &PropType, value: &WireValue, remap: &dyn Fn(u32) -> Option<u32>) -> Result<PropValue, String> {
    convert_at(ty, value, remap, "value")
}

fn convert_at(
    ty: &PropType,
    value: &WireValue,
    remap: &dyn Fn(u32) -> Option<u32>,
    path: &str,
) -> Result<PropValue, String> {
    Ok(match ty {
        PropType::Bool => PropValue::Bool(as_bool(value, path)?),
        PropType::Byte | PropType::Enum { .. } => PropValue::Byte(as_byte(value, path)?),
        PropType::Int8 => PropValue::Int8(
            i8::try_from(num_i64(value).ok_or_else(|| format!("{path}: expected an integer, got {value:?}"))?)
                .map_err(|_| format!("{path}: integer out of i8 range: {value:?}"))?,
        ),
        PropType::Int16 => PropValue::Int16(
            i16::try_from(num_i64(value).ok_or_else(|| format!("{path}: expected an integer, got {value:?}"))?)
                .map_err(|_| format!("{path}: integer out of i16 range: {value:?}"))?,
        ),
        PropType::Int32 => PropValue::Int32(
            i32::try_from(num_i64(value).ok_or_else(|| format!("{path}: expected an integer, got {value:?}"))?)
                .map_err(|_| format!("{path}: integer out of i32 range: {value:?}"))?,
        ),
        PropType::Int64 => {
            PropValue::Int64(num_i64(value).ok_or_else(|| format!("{path}: expected an integer, got {value:?}"))?)
        }
        PropType::UInt16 => PropValue::UInt16(
            u16::try_from(
                num_u64(value).ok_or_else(|| format!("{path}: expected an unsigned integer, got {value:?}"))?,
            )
            .map_err(|_| format!("{path}: integer out of u16 range: {value:?}"))?,
        ),
        PropType::UInt32 => PropValue::UInt32(
            u32::try_from(
                num_u64(value).ok_or_else(|| format!("{path}: expected an unsigned integer, got {value:?}"))?,
            )
            .map_err(|_| format!("{path}: integer out of u32 range: {value:?}"))?,
        ),
        PropType::UInt64 => PropValue::UInt64(
            num_u64(value).ok_or_else(|| format!("{path}: expected an unsigned integer, got {value:?}"))?,
        ),
        PropType::Float => PropValue::Float(as_f32(value, path)?),
        PropType::Double => {
            PropValue::Double(num_f64(value).ok_or_else(|| format!("{path}: expected a number, got {value:?}"))?)
        }
        PropType::Name => {
            let WireValue::Str(s) = value else {
                return Err(format!("{path}: expected an FName string, got {value:?}"));
            };
            PropValue::Name(parse_net_name(s))
        }
        PropType::Str => {
            let WireValue::Str(s) = value else {
                return Err(format!("{path}: expected a string, got {value:?}"));
            };
            PropValue::Str(s.clone())
        }
        PropType::Object => PropValue::Object(guid_of(value, remap, path)?),
        PropType::NetworkGuid => PropValue::NetworkGuid(guid_of(value, remap, path)?),
        PropType::Vector | PropType::QuantizeVector(_) | PropType::NormalVector => {
            PropValue::Vector(vec3_of(value, path)?)
        }
        PropType::Vector2D => {
            let WireValue::Array(items) = value else {
                return Err(format!("{path}: expected a [x, y] array, got {value:?}"));
            };
            if items.len() != 2 {
                return Err(format!(
                    "{path}: expected a 2-element vector, got {} elements",
                    items.len()
                ));
            }
            PropValue::Vector2D(
                as_f32(&items[0], &format!("{path}[0]"))?,
                as_f32(&items[1], &format!("{path}[1]"))?,
            )
        }
        PropType::Rotator { .. } | PropType::RotatorSmartPitch | PropType::RotatorBytes => {
            let WireValue::Array(items) = value else {
                return Err(format!("{path}: expected a [pitch, yaw, roll] array, got {value:?}"));
            };
            if items.len() != 3 {
                return Err(format!(
                    "{path}: expected a 3-element rotator, got {} elements",
                    items.len()
                ));
            }
            PropValue::Rotator(Rotator::new(
                as_f32(&items[0], &format!("{path}[pitch]"))?,
                as_f32(&items[1], &format!("{path}[yaw]"))?,
                as_f32(&items[2], &format!("{path}[roll]"))?,
            ))
        }
        PropType::RepMovement => {
            let WireValue::Str(s) = value else {
                return Err(format!("{path}: expected a RepMovement Debug string, got {value:?}"));
            };
            PropValue::RepMovement(parse_rep_movement(s, path)?)
        }
        PropType::UniqueNetId => PropValue::UniqueNetId(parse_unique_net_id(value, path)?),
        PropType::ItemNetInfo => {
            let WireValue::Str(s) = value else {
                return Err(format!("{path}: expected an ItemNetInfo Debug string, got {value:?}"));
            };
            PropValue::ItemNetInfo(Box::new(parse_item_net_info(s, remap, path)?))
        }
        PropType::Struct { name, fields } => {
            if fields.is_empty() {
                return Err(format!(
                    "{path}: struct '{name}' has no schema fields (cannot convert losslessly)"
                ));
            }
            let WireValue::Array(items) = value else {
                return Err(format!("{path}: expected a {name} field array, got {value:?}"));
            };
            if items.len() != fields.len() {
                return Err(format!(
                    "{path}: struct '{name}' expects {} fields, got {} values",
                    fields.len(),
                    items.len()
                ));
            }
            let mut vals = Vec::with_capacity(fields.len());
            for ((fname, fty), item) in fields.iter().zip(items.iter()) {
                vals.push(convert_at(fty, item, remap, &format!("{path}.{fname}"))?);
            }
            PropValue::Struct(vals)
        }
        PropType::DynamicArray(inner) => {
            let WireValue::Array(items) = value else {
                return Err(format!("{path}: expected an array, got {value:?}"));
            };
            let mut vals = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                vals.push(convert_at(inner, item, remap, &format!("{path}[{i}]"))?);
            }
            PropValue::Array(vals)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wv_str(s: &str) -> WireValue {
        WireValue::Str(s.to_string())
    }
    fn wv_arr(items: Vec<WireValue>) -> WireValue {
        WireValue::Array(items)
    }
    fn args(pairs: Vec<(&str, WireValue)>) -> Vec<(String, WireValue)> {
        pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }
    /// Identity-plus-offset remap used by most cases: recorded 549 -> live 1549.
    fn shift(g: u32) -> Option<u32> {
        Some(g + 1000)
    }

    #[test]
    fn server_move_dual_from_stock_recording() {
        // Real shape from stock.verify149c.jsonl (ServerMoveDual, C2S): quantized
        // vectors arrive as integer triples, View as a wide UInt, the movement
        // base as a GUID, and the bone name as hardcoded "#0".
        let recorded = args(vec![
            ("TimeStamp0", WireValue::Float(0.557_225_64)),
            (
                "InAccel0",
                wv_arr(vec![WireValue::Int(0), WireValue::Int(0), WireValue::Int(0)]),
            ),
            ("PendingFlags", WireValue::Int(0)),
            ("View0", WireValue::UInt(3_875_012_608)),
            ("TimeStamp", WireValue::Float(0.566_306_77)),
            (
                "InAccel",
                wv_arr(vec![WireValue::Int(0), WireValue::Int(0), WireValue::Int(0)]),
            ),
            (
                "ClientLoc",
                wv_arr(vec![
                    WireValue::Float(-113_926.9),
                    WireValue::Float(234_912.9),
                    WireValue::Float(-14_341.5),
                ]),
            ),
            ("NewFlags", WireValue::Int(0)),
            ("ClientRoll", WireValue::Int(0)),
            ("View", WireValue::UInt(3_875_012_608)),
            ("ClientMovementBase", WireValue::Guid(549)),
            ("ClientBaseBoneName", wv_str("#0")),
            ("ClientMovementMode", WireValue::Int(1)),
        ]);
        let out = rpc_args("CharacterMovementComponent", "ServerMoveDual", &recorded, &shift).unwrap();
        assert_eq!(
            out,
            vec![
                PropValue::Float(0.557_225_64),
                PropValue::Vector(Vec3::ZERO),
                PropValue::Byte(0),
                PropValue::UInt32(3_875_012_608),
                PropValue::Float(0.566_306_77),
                PropValue::Vector(Vec3::ZERO),
                PropValue::Vector(Vec3::new(-113_926.9, 234_912.9, -14_341.5)),
                PropValue::Byte(0),
                PropValue::Byte(0),
                PropValue::UInt32(3_875_012_608),
                PropValue::Object(NetworkGuid(1549)),
                PropValue::Name(NetName::Hardcoded(0)),
                PropValue::Byte(1),
            ]
        );
    }

    #[test]
    fn blueprint_controller_fallback_struct_and_generated_only_rpc() {
        // PlayerControllerBlueprint_C is not a stock/gen class: resolution must
        // fall back to ShooterPlayerController. ClientSetViewTarget exercises a
        // named struct input whose floats arrived as JSON integers.
        let recorded = args(vec![
            ("A", WireValue::Guid(12)),
            (
                "TransitionParams",
                wv_arr(vec![
                    WireValue::Int(0),
                    WireValue::Int(0),
                    WireValue::Int(0),
                    WireValue::Bool(false),
                ]),
            ),
        ]);
        let out = rpc_args("PlayerControllerBlueprint_C", "ClientSetViewTarget", &recorded, &shift).unwrap();
        assert_eq!(
            out,
            vec![
                PropValue::Object(NetworkGuid(1012)),
                PropValue::Struct(vec![
                    PropValue::Float(0.0),
                    PropValue::Byte(0),
                    PropValue::Float(0.0),
                    PropValue::Bool(false),
                ]),
            ]
        );

        // ClientCapBandwidth (PlayerController idx 35) exists only in the
        // generated inherited cache, not the sparse stock table.
        let out = rpc_args(
            "PlayerControllerBlueprint_C",
            "ClientCapBandwidth",
            &args(vec![("Cap", WireValue::Int(1_000_000))]),
            &shift,
        )
        .unwrap();
        assert_eq!(out, vec![PropValue::Int32(1_000_000)]);
    }

    #[test]
    fn omitted_parameters_take_stock_defaults() {
        // spawnRegionIndex omitted: the recorded stream elided the default bit.
        let out = rpc_args(
            "PlayerControllerBlueprint_C",
            "ServerRequestRespawnAtPoint",
            &args(vec![("SpawnPointID", WireValue::Int(-1))]),
            &shift,
        )
        .unwrap();
        assert_eq!(out, vec![PropValue::Int32(-1), PropValue::Int32(0)]);

        // Zero-parameter RPCs convert from an empty argument list.
        let out = rpc_args("PlayerControllerBlueprint_C", "ServerShortTimeout", &[], &shift).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn nested_guids_inside_struct_and_array_are_remapped() {
        // ClientRefreshDinoOrderGroup (stock recording): groupData is the
        // DinoOrderGroup struct { name, TArray<Object>, TArray<DinoOrderID> }.
        let recorded = args(vec![
            ("groupIndex", WireValue::Int(3)),
            (
                "groupData",
                wv_arr(vec![
                    wv_str("Alpha"),
                    wv_arr(vec![WireValue::Guid(10), WireValue::Guid(11)]),
                    wv_arr(vec![wv_arr(vec![WireValue::Int(7), WireValue::Int(9), wv_str("Rex")])]),
                ]),
            ),
            ("UseCurrentlySelectedGroup", WireValue::Int(0)),
        ]);
        let out = rpc_args("ShooterPlayerState", "ClientRefreshDinoOrderGroup", &recorded, &shift).unwrap();
        assert_eq!(
            out,
            vec![
                PropValue::Int32(3),
                PropValue::Struct(vec![
                    PropValue::Str("Alpha".to_string()),
                    PropValue::Array(vec![
                        PropValue::Object(NetworkGuid(1010)),
                        PropValue::Object(NetworkGuid(1011))
                    ]),
                    PropValue::Array(vec![PropValue::Struct(vec![
                        PropValue::Int32(7),
                        PropValue::Int32(9),
                        PropValue::Str("Rex".to_string()),
                    ])]),
                ]),
                PropValue::Int32(0),
            ]
        );

        // The empty recording form ["", [], []] converts too.
        let recorded = args(vec![
            ("groupIndex", WireValue::Int(0)),
            ("groupData", wv_arr(vec![wv_str(""), wv_arr(vec![]), wv_arr(vec![])])),
            ("UseCurrentlySelectedGroup", WireValue::Int(0)),
        ]);
        let out = rpc_args("ShooterPlayerState", "ClientRefreshDinoOrderGroup", &recorded, &shift).unwrap();
        assert_eq!(
            out[1],
            PropValue::Struct(vec![
                PropValue::Str(String::new()),
                PropValue::Array(vec![]),
                PropValue::Array(vec![]),
            ])
        );
    }

    #[test]
    fn custom_item_debug_roundtrip_remaps_nested_references() {
        use crate::item_data::{CustomItemData, ResourceRequirement};
        let mut item = ItemNetInfo { item_archetype: NetworkGuid(51), ..Default::default() };
        item.custom_item_data.records.push(CustomItemData {
            name:Some(NetName::Dynamic {name:"key".into(),number:3}),
            strings:vec!["], \"[".into()], names:vec![NetName::Hardcoded(5)],
            classes:vec![NetworkGuid(7)], ..Default::default()
        });
        item.custom_item_data.resources.push(ResourceRequirement { amount:2.0,class:NetworkGuid(9),exact:true });
        let text = format!("ItemNetInfo({item:?})");
        let actual = parse_item_net_info(&text,&shift,"item").unwrap();
        item.item_archetype = NetworkGuid(1051);
        item.custom_item_data.records[0].classes[0] = NetworkGuid(1007);
        item.custom_item_data.resources[0].class = NetworkGuid(1009);
        assert_eq!(actual,item);
        assert!(parse_item_net_info(&text,&|n| (n!=7).then_some(n),"item").is_err());
    }

    #[test]
    fn item_net_info_debug_string_round_trips_with_remapped_archetype() {
        // Verbatim ItemInfo payload from stock.verify149c.jsonl ClientAddActorItem.
        let item_info = "ItemNetInfo(ItemNetInfo { item_archetype: NetworkGuid(591), item_id1: 26648992, item_id2: 103976552, item_quantity: 0, custom_item_id: 0, slot_index: 0, creation_time: 0.0, custom_item_name: \"\", custom_item_description: \"\", is_blueprint: true, is_engram: true, allow_removal_from_inventory: false, hide_from_inventory_display: false, durability: 0.0, default_durability: 0.0, item_rating: 0.0, item_quality_index: 0, use_item_stats: false, item_stat_values: [0, 0, 0, 0, 0, 0, 0, 0] })";
        let recorded = args(vec![
            ("forInventory", WireValue::Guid(730)),
            ("ItemInfo", wv_str(item_info)),
            ("bEquipItem", WireValue::Bool(false)),
            ("ShowHUDNotification", WireValue::Bool(false)),
        ]);
        let out = rpc_args("PlayerControllerBlueprint_C", "ClientAddActorItem", &recorded, &shift).unwrap();
        assert_eq!(out[0], PropValue::Object(NetworkGuid(1730)));
        let PropValue::ItemNetInfo(info) = &out[1] else {
            panic!("expected ItemNetInfo, got {:?}", out[1])
        };
        assert_eq!(info.item_archetype, NetworkGuid(1591));
        assert_eq!(info.item_id1, 26648992);
        assert_eq!(info.item_id2, 103976552);
        assert_eq!(info.item_quantity, 0);
        assert_eq!(info.slot_index, 0);
        assert!(info.is_blueprint && info.is_engram);
        assert!(!info.allow_removal_from_inventory);
        assert!(!info.use_item_stats);
        assert_eq!(info.item_stat_values, [0; 8]);
        assert_eq!(out[2], PropValue::Bool(false));
        assert_eq!(out[3], PropValue::Bool(false));
    }

    #[test]
    fn dynamic_names_and_named_vectors() {
        // ClientGotoState / ClientSetCameraMode record dynamic FNames as
        // "<name>_<number>"; ClientSetSpectatorCamera records Vector +
        // Rotator [pitch, yaw, roll] arrays (integral axes as ints).
        let out = rpc_args(
            "PlayerControllerBlueprint_C",
            "ClientSetCameraMode",
            &args(vec![("NewCamMode", wv_str("FirstPerson_0"))]),
            &shift,
        )
        .unwrap();
        assert_eq!(
            out,
            vec![PropValue::Name(NetName::Dynamic {
                name: "FirstPerson".to_string(),
                number: 0
            })]
        );

        let recorded = args(vec![
            (
                "CameraLocation",
                wv_arr(vec![
                    WireValue::Float(-112_729.305),
                    WireValue::Float(239_368.88),
                    WireValue::Float(-13_349.535),
                ]),
            ),
            (
                "CameraRotation",
                wv_arr(vec![
                    WireValue::Int(0),
                    WireValue::Float(127.96875),
                    WireValue::Float(137.8125),
                ]),
            ),
        ]);
        let out = rpc_args(
            "PlayerControllerBlueprint_C",
            "ClientSetSpectatorCamera",
            &recorded,
            &shift,
        )
        .unwrap();
        assert_eq!(
            out,
            vec![
                PropValue::Vector(Vec3::new(-112_729.305, 239_368.88, -13_349.535)),
                PropValue::Rotator(Rotator::new(0.0, 127.96875, 137.8125)),
            ]
        );
    }

    #[test]
    fn conversion_survives_encode_rpc_round_trip() {
        // The converted movement args must encode with the stock cache and
        // decode back bit-identical (modulo the GUID remap).
        use crate::bitstream::{BitReader, BitWriter};
        use crate::netguid::{NetGuidCache, PackageMapClient};

        let recorded = args(vec![
            ("TimeStamp0", WireValue::Float(1.5)),
            (
                "InAccel0",
                wv_arr(vec![WireValue::Int(0), WireValue::Int(0), WireValue::Int(0)]),
            ),
            ("PendingFlags", WireValue::Int(0)),
            ("View0", WireValue::UInt(0)),
            ("TimeStamp", WireValue::Float(1.75)),
            (
                "InAccel",
                wv_arr(vec![WireValue::Int(0), WireValue::Int(0), WireValue::Int(0)]),
            ),
            (
                "ClientLoc",
                wv_arr(vec![
                    WireValue::Float(10.5),
                    WireValue::Float(-20.25),
                    WireValue::Float(30.0),
                ]),
            ),
            ("NewFlags", WireValue::Int(0)),
            ("ClientRoll", WireValue::Int(0)),
            ("View", WireValue::UInt(0)),
            ("ClientMovementBase", WireValue::Guid(549)),
            ("ClientBaseBoneName", wv_str("#0")),
            ("ClientMovementMode", WireValue::Int(1)),
        ]);
        let converted = rpc_args("CharacterMovementComponent", "ServerMoveDual", &recorded, &shift).unwrap();

        let spec = find_stock_class("CharacterMovementComponent").unwrap();
        let cache = spec.build_class_net_cache();
        let guid_cache = NetGuidCache::new();
        let mut client_cache = NetGuidCache::new();
        let mut spm = PackageMapClient::new();
        let mut cpm = PackageMapClient::new();
        let (_reliable, bits): (bool, BitWriter) = cache
            .encode_rpc("ServerMoveDual", &converted, &mut spm, &guid_cache)
            .unwrap();
        let mut r = BitReader::new(bits.as_bytes(), bits.num_bits()).unwrap();
        let decoded = cache.decode_rpc(&mut r, &mut cpm, &mut client_cache).unwrap();
        assert!(r.at_end());
        assert_eq!(decoded.function_name, "ServerMoveDual");
        assert_eq!(decoded.args.len(), converted.len());
        for (want, got) in converted.iter().zip(decoded.args.iter()) {
            assert!(want.net_eq(got), "round trip mismatch: {want:?} vs {got:?}");
        }
    }

    #[test]
    fn errors_are_loud_for_unknown_unresolved_and_mistyped_args() {
        // Unknown RPC name for the class.
        let err = rpc_args("ShooterPlayerState", "ServerNope", &[], &shift).unwrap_err();
        assert!(err.contains("ServerNope"), "{err}");

        // Unknown argument name (would otherwise be silently dropped).
        let err = rpc_args(
            "PlayerControllerBlueprint_C",
            "ServerRequestRespawnAtPoint",
            &args(vec![("Bogus", WireValue::Int(1))]),
            &shift,
        )
        .unwrap_err();
        assert!(err.contains("unknown argument 'Bogus'"), "{err}");

        // Unresolved dynamic GUID (remap says None).
        let err = rpc_args(
            "PlayerControllerBlueprint_C",
            "ServerAcknowledgePossession",
            &args(vec![("P", WireValue::Guid(86))]),
            &|_| None,
        )
        .unwrap_err();
        assert!(err.contains("unresolved GUID 86"), "{err}");

        // Sentinel GUIDs pass through an all-None remap.
        let out = rpc_args(
            "PlayerControllerBlueprint_C",
            "ServerAcknowledgePossession",
            &args(vec![("P", WireValue::Guid(1))]),
            &|_| None,
        )
        .unwrap();
        assert_eq!(out, vec![PropValue::Object(NetworkGuid(1))]);

        // Type mismatch and out-of-range byte.
        let err = rpc_args(
            "PlayerControllerBlueprint_C",
            "ClientCapBandwidth",
            &args(vec![("Cap", wv_str("fast"))]),
            &shift,
        )
        .unwrap_err();
        assert!(err.contains("Cap"), "{err}");
        let err = rpc_args(
            "PlayerControllerBlueprint_C",
            "ServerSendChatMessage",
            &args(vec![("ChatMessage", wv_str("hi")), ("SendMode", WireValue::Int(300))]),
            &shift,
        )
        .unwrap_err();
        assert!(err.contains("SendMode"), "{err}");

        // Wrong struct field count.
        let err = rpc_args(
            "CharacterMovementComponent",
            "ServerMove",
            &args(vec![
                ("TimeStamp", WireValue::Float(0.0)),
                ("InAccel", wv_arr(vec![WireValue::Int(0), WireValue::Int(0)])),
                (
                    "ClientLoc",
                    wv_arr(vec![WireValue::Int(0), WireValue::Int(0), WireValue::Int(0)]),
                ),
                ("CompressedMoveFlags", WireValue::Int(0)),
                ("ClientRoll", WireValue::Int(0)),
                ("View", WireValue::UInt(0)),
                ("ClientMovementBase", WireValue::Guid(1)),
                ("ClientBaseBoneName", wv_str("#0")),
                ("ClientMovementMode", WireValue::Int(1)),
            ]),
            &shift,
        )
        .unwrap_err();
        assert!(err.contains("InAccel"), "{err}");
    }

    /// Sweep: every decoded RPC event in the local golden recordings
    /// (TEMP/stock.verify149c.jsonl, TEMP/rust.s151b.wire.jsonl when present)
    /// must convert losslessly under an identity remap. Skips silently when a
    /// recording is absent (other machines/CI without the golden traces).
    #[test]
    #[ignore = "requires private local golden captures"]
    fn every_recorded_rpc_event_converts() {
        let mut checked = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for file in ["stock.verify149c.jsonl", "rust.s151b.wire.jsonl"] {
            let path = std::env::temp_dir().join(file);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let events = crate::wire_diff::parse_trace(&text).expect("recording must parse");
            for event in &events {
                if event.kind != "rpc" {
                    continue;
                }
                let (Some(class), Some(name)) = (event.class.as_deref(), event.name.as_deref()) else {
                    continue;
                };
                if class.is_empty() {
                    continue;
                }
                let named: Vec<(String, WireValue)> = event.args.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                checked += 1;
                if let Err(e) = rpc_args(class, name, &named, &|g| Some(g))
                    && !failures.iter().any(|f| f.contains(&format!("{class}::{name}")))
                {
                    failures.push(format!("{file} {class}::{name}: {e}"));
                }
            }
        }
        assert!(checked > 0, "expected at least one local recording to sweep");
        assert!(
            failures.is_empty(),
            "{} recorded RPC(s) failed to convert:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
