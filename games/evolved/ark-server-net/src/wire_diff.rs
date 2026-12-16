//! Canonical semantic differential for `.wire.jsonl` golden traces (Stage 148-B).
//!
//! Compares a Stock C++ golden trace against an `ark-server` (Rust) trace and reports
//! *semantic* divergences only:
//!
//! - **Missing/extra spawns and subobjects** — dynamic NetGUIDs are normalized to canonical
//!   identities `(class#occurrence)` for actors and `(parent/subobject)` for components, so a
//!   renumbered GUID never reads as a divergence (`ShooterCharacter#0/MyCharacterStatusComponent`).
//! - **Missing or divergent `FRepLayout` properties** — compared on final replicated state per
//!   identity, with float epsilon (`1e-2` absolute / `1e-3` relative), e.g.
//!   `ReplicatedCurrentStatusValues[7]: stock=27.4 vs rust=0.0`.
//! - **Missing/extra/divergent `Client*`/`Multicast*` RPCs** (S2C) and unmatched C2S RPCs,
//!   matched per `(identity, function)` in occurrence order with epsilon arg comparison.
//!
//! Timestamps, peers, channel indices, raw datagram hex and NetGUID *values* are ignored.

use crate::wire_proxy::{WireDir, WireValue, push_json_escaped};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

/// Tunables for [`diff_traces`].
#[derive(Clone, Copy, Debug)]
pub struct WireDiffOptions {
    /// Absolute float epsilon for property/RPC-arg comparison (default `1e-2`).
    pub float_eps: f64,
}

impl Default for WireDiffOptions {
    fn default() -> Self {
        Self { float_eps: 1e-2 }
    }
}

/// One structured semantic divergence between the stock and rust traces.
#[derive(Clone, Debug, PartialEq)]
pub struct Divergence {
    pub kind: DivergenceKind,
    pub dir: Option<WireDir>,
    /// Canonical identity the divergence belongs to (actor or subobject).
    pub identity: String,
    /// Property name, RPC function name, or class name depending on `kind`.
    pub name: String,
    pub stock: Option<String>,
    pub rust: Option<String>,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DivergenceKind {
    MissingSpawn,
    MissingSubobject,
    ExtraSubobject,
    MissingProperty,
    DivergentProperty,
    MissingRpc,
    ExtraRpc,
    DivergentRpc,
    MissingC2sRpc,
    ExtraC2sRpc,
}

impl DivergenceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingSpawn => "missing_spawn",
            Self::MissingSubobject => "missing_subobject",
            Self::ExtraSubobject => "extra_subobject",
            Self::MissingProperty => "missing_property",
            Self::DivergentProperty => "divergent_property",
            Self::MissingRpc => "missing_rpc",
            Self::ExtraRpc => "extra_rpc",
            Self::DivergentRpc => "divergent_rpc",
            Self::MissingC2sRpc => "missing_c2s_rpc",
            Self::ExtraC2sRpc => "extra_c2s_rpc",
        }
    }
}

/// Full result of comparing one stock trace against one rust trace.
#[derive(Clone, Debug, Default)]
pub struct WireDiffReport {
    pub divergences: Vec<Divergence>,
    pub stock_events: usize,
    pub rust_events: usize,
    pub stock_spawns: usize,
    pub rust_spawns: usize,
    pub stock_subobjects: usize,
    pub rust_subobjects: usize,
}

impl WireDiffReport {
    pub fn is_identical(&self) -> bool {
        self.divergences.is_empty()
    }

    /// Concise grouped human-readable report.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "wire-diff: {} divergence(s) (stock events={}, rust events={}, spawns stock={} rust={}, subobjects stock={} rust={})",
            self.divergences.len(),
            self.stock_events,
            self.rust_events,
            self.stock_spawns,
            self.rust_spawns,
            self.stock_subobjects,
            self.rust_subobjects
        );
        if self.divergences.is_empty() {
            s.push_str("  identical: no semantic divergences\n");
            return s;
        }
        let mut by_kind: BTreeMap<&'static str, usize> = BTreeMap::new();
        for d in &self.divergences {
            *by_kind.entry(d.kind.as_str()).or_default() += 1;
        }
        for (kind, count) in &by_kind {
            let _ = writeln!(s, "  {kind}: {count}");
        }
        for d in &self.divergences {
            let dir = d.dir.map(|x| x.as_str()).unwrap_or("-");
            let _ = writeln!(
                s,
                "  [{}] ({dir}) {} :: {} stock={} rust={} {}",
                d.kind.as_str(),
                d.identity,
                d.name,
                d.stock.as_deref().unwrap_or("<missing>"),
                d.rust.as_deref().unwrap_or("<missing>"),
                d.detail
            );
        }
        s
    }

    /// Structured JSON report (one compact object).
    pub fn to_json(&self) -> String {
        let mut s = String::from("{\"identical\":");
        s.push_str(if self.is_identical() { "true" } else { "false" });
        let _ = write!(
            s,
            ",\"stock_events\":{},\"rust_events\":{},\"stock_spawns\":{},\"rust_spawns\":{},\"stock_subobjects\":{},\"rust_subobjects\":{},\"divergences\":[",
            self.stock_events,
            self.rust_events,
            self.stock_spawns,
            self.rust_spawns,
            self.stock_subobjects,
            self.rust_subobjects
        );
        for (i, d) in self.divergences.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str("{\"kind\":\"");
            push_json_escaped(&mut s, d.kind.as_str());
            s.push_str("\",\"dir\":");
            match d.dir {
                Some(dir) => {
                    s.push('"');
                    s.push_str(dir.as_str());
                    s.push('"');
                }
                None => s.push_str("null"),
            }
            s.push_str(",\"identity\":\"");
            push_json_escaped(&mut s, &d.identity);
            s.push_str("\",\"name\":\"");
            push_json_escaped(&mut s, &d.name);
            s.push_str("\",\"stock\":");
            json_opt(&mut s, &d.stock);
            s.push_str(",\"rust\":");
            json_opt(&mut s, &d.rust);
            s.push_str(",\"detail\":\"");
            push_json_escaped(&mut s, &d.detail);
            s.push_str("\"}");
        }
        s.push_str("]}");
        s
    }
}

fn json_opt(out: &mut String, v: &Option<String>) {
    match v {
        Some(s) => {
            out.push('"');
            push_json_escaped(out, s);
            out.push('"');
        }
        None => out.push_str("null"),
    }
}

// ---------------------------------------------------------------------------
// Trace event model (parsed JSONL)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedEvent {
    dir: Option<WireDir>,
    kind: String,
    guid: Option<u32>,
    actor_guid: Option<u32>,
    actor: Option<String>,
    target: Option<String>,
    class: Option<String>,
    name: Option<String>,
    props: BTreeMap<String, WireValue>,
    args: BTreeMap<String, WireValue>,
}

/// Canonicalized view of one trace.
#[derive(Default)]
struct CanonTrace {
    /// (identity, class) per spawn, in wire order.
    spawns: Vec<(String, String)>,
    /// (identity, class) per first-seen subobject attach, in wire order.
    subobjects: Vec<(String, String)>,
    /// Final replicated property state per canonical identity.
    final_props: BTreeMap<String, BTreeMap<String, WireValue>>,
    /// All RPCs in wire order: (dir, identity, name, args).
    rpcs: Vec<(WireDir, String, String, BTreeMap<String, WireValue>)>,
    identities: BTreeSet<String>,
}

impl CanonTrace {
    fn canonicalize(events: &[ParsedEvent]) -> Self {
        let mut out = Self::default();
        let mut guid_map: HashMap<u32, String> = HashMap::new();
        let mut class_counts: HashMap<String, usize> = HashMap::new();
        let mut seen_sub_guids: HashMap<u32, String> = HashMap::new();

        for ev in events {
            match ev.kind.as_str() {
                "spawn" => {
                    let class = ev
                        .class
                        .clone()
                        .or_else(|| ev.actor.clone())
                        .or_else(|| ev.target.clone())
                        .unwrap_or_else(|| "UnknownActor".to_string());
                    let n = class_counts.entry(class.clone()).or_default();
                    let identity = format!("{class}#{n}");
                    *n += 1;
                    if let Some(g) = ev.guid {
                        guid_map.insert(g, identity.clone());
                    }
                    if let Some(g) = ev.actor_guid {
                        guid_map.insert(g, identity.clone());
                    }
                    out.identities.insert(identity.clone());
                    out.spawns.push((identity, class));
                }
                "subobject" => {
                    if ev.name.as_deref() == Some("deleted") {
                        continue;
                    }
                    let parent = ev
                        .actor_guid
                        .and_then(|g| guid_map.get(&g))
                        .cloned()
                        .or_else(|| ev.actor.clone())
                        .unwrap_or_else(|| "UnknownActor".to_string());
                    let sub_name = ev
                        .name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .or_else(|| ev.target.as_ref().and_then(|t| t.rsplit('/').next().map(str::to_string)))
                        .or_else(|| ev.class.clone())
                        .unwrap_or_else(|| "subobject".to_string());
                    let identity = format!("{parent}/{sub_name}");
                    if let Some(g) = ev.guid {
                        guid_map.entry(g).or_insert_with(|| identity.clone());
                        seen_sub_guids.insert(g, identity.clone());
                    }
                    let _ = &seen_sub_guids;
                    let class = ev.class.clone().unwrap_or_else(|| sub_name.clone());
                    if !out.subobjects.iter().any(|(i, _)| *i == identity) {
                        out.subobjects.push((identity.clone(), class));
                    }
                    out.identities.insert(identity);
                }
                "props" => {
                    let identity = resolve_identity(ev, &guid_map);
                    out.identities.insert(identity.clone());
                    let entry = out.final_props.entry(identity).or_default();
                    for (k, v) in &ev.props {
                        entry.insert(k.clone(), v.clone());
                    }
                }
                "rpc" => {
                    let Some(dir) = ev.dir else { continue };
                    let identity = resolve_identity(ev, &guid_map);
                    out.identities.insert(identity.clone());
                    let name = ev.name.clone().unwrap_or_default();
                    out.rpcs.push((dir, identity, name, ev.args.clone()));
                }
                _ => {}
            }
        }
        out
    }
}

/// Resolves the canonical identity for a props/rpc event from NetGUID maps built during this
/// trace, falling back to the recorder's canonical strings when GUIDs were never spawned here.
fn resolve_identity(ev: &ParsedEvent, guid_map: &HashMap<u32, String>) -> String {
    if let Some(g) = ev.guid
        && let Some(id) = guid_map.get(&g)
    {
        return id.clone();
    }
    let parent = ev
        .actor_guid
        .and_then(|g| guid_map.get(&g))
        .cloned()
        .or_else(|| ev.actor.clone());
    if let (Some(parent), Some(target)) = (&parent, &ev.target)
        && let Some(suffix) = target.rsplit_once('/')
    {
        // Recorder-side target is `ActorClass/Subobject`; re-root it under the canonical parent.
        return format!("{parent}/{}", suffix.1);
    }
    if let Some(parent) = parent {
        return parent;
    }
    ev.target
        .clone()
        .or_else(|| ev.actor.clone())
        .or_else(|| ev.class.clone())
        .unwrap_or_else(|| "Unknown".to_string())
}

/// Diffs two `.wire.jsonl` traces (stock vs rust) into a canonical semantic report.
pub fn diff_traces(stock_text: &str, rust_text: &str, opts: &WireDiffOptions) -> Result<WireDiffReport, String> {
    let stock_events = parse_trace(stock_text)?;
    let rust_events = parse_trace(rust_text)?;
    let stock = CanonTrace::canonicalize(&stock_events);
    let rust = CanonTrace::canonicalize(&rust_events);
    let mut report = WireDiffReport {
        stock_events: stock_events.len(),
        rust_events: rust_events.len(),
        stock_spawns: stock.spawns.len(),
        rust_spawns: rust.spawns.len(),
        stock_subobjects: stock.subobjects.len(),
        rust_subobjects: rust.subobjects.len(),
        divergences: Vec::new(),
    };
    let mut divs: Vec<Divergence> = Vec::new();

    // Spawns: per-class count comparison (occurrence identity tolerates guid renumbering only
    // when both traces spawn the same classes the same number of times).
    let mut stock_class_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, c) in &stock.spawns {
        *stock_class_counts.entry(c.as_str()).or_default() += 1;
    }
    let mut rust_class_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, c) in &rust.spawns {
        *rust_class_counts.entry(c.as_str()).or_default() += 1;
    }
    for (class, scount) in &stock_class_counts {
        let rcount = rust_class_counts.get(class).copied().unwrap_or(0);
        for i in rcount..*scount {
            divs.push(Divergence {
                kind: DivergenceKind::MissingSpawn,
                dir: Some(WireDir::S2C),
                identity: format!("{class}#{i}"),
                name: (*class).to_string(),
                stock: Some("spawned".to_string()),
                rust: None,
                detail: format!("stock spawned {scount} x {class}, rust spawned {rcount}"),
            });
        }
    }

    // Subobjects present in stock but never attached by rust (and vice versa).
    let rust_sub_ids: BTreeSet<&str> = rust.subobjects.iter().map(|(i, _)| i.as_str()).collect();
    let stock_sub_ids: BTreeSet<&str> = stock.subobjects.iter().map(|(i, _)| i.as_str()).collect();
    for (identity, class) in &stock.subobjects {
        if !rust_sub_ids.contains(identity.as_str()) {
            divs.push(Divergence {
                kind: DivergenceKind::MissingSubobject,
                dir: Some(WireDir::S2C),
                identity: identity.clone(),
                name: class.clone(),
                stock: Some("attached".to_string()),
                rust: None,
                detail: "stock attached this subobject, rust never did".to_string(),
            });
        }
    }
    for (identity, class) in &rust.subobjects {
        if !stock_sub_ids.contains(identity.as_str()) {
            divs.push(Divergence {
                kind: DivergenceKind::ExtraSubobject,
                dir: Some(WireDir::S2C),
                identity: identity.clone(),
                name: class.clone(),
                stock: None,
                rust: Some("attached".to_string()),
                detail: "rust attached this subobject, stock never did".to_string(),
            });
        }
    }

    // Final-state RepLayout properties per identity present on both sides. Identities missing
    // entirely on the rust side are already covered by missing spawn/subobject divergences.
    for (identity, stock_props) in &stock.final_props {
        if !rust.identities.contains(identity) {
            continue;
        }
        let Some(rust_props) = rust.final_props.get(identity) else {
            for (prop, sval) in stock_props {
                divs.push(Divergence {
                    kind: DivergenceKind::MissingProperty,
                    dir: Some(WireDir::S2C),
                    identity: identity.clone(),
                    name: prop.clone(),
                    stock: Some(sval.display_short()),
                    rust: None,
                    detail: "stock replicated this property, rust never sent it".to_string(),
                });
            }
            continue;
        };
        for (prop, sval) in stock_props {
            match rust_props.get(prop) {
                None => divs.push(Divergence {
                    kind: DivergenceKind::MissingProperty,
                    dir: Some(WireDir::S2C),
                    identity: identity.clone(),
                    name: prop.clone(),
                    stock: Some(sval.display_short()),
                    rust: None,
                    detail: "stock replicated this property, rust never sent it".to_string(),
                }),
                Some(rval) => {
                    if !sval.approx_eq(rval, opts.float_eps) {
                        divs.push(Divergence {
                            kind: DivergenceKind::DivergentProperty,
                            dir: Some(WireDir::S2C),
                            identity: identity.clone(),
                            name: prop.clone(),
                            stock: Some(sval.display_short()),
                            rust: Some(rval.display_short()),
                            detail: "final replicated value diverges".to_string(),
                        });
                    }
                }
            }
        }
    }

    // RPCs: S2C compares Client*/Multicast* calls; C2S compares every client->server call.
    let group = |trace: &CanonTrace, dir: WireDir, s2c_client_only: bool| -> BTreeMap<(String, String), Vec<BTreeMap<String, WireValue>>> {
        let mut map: BTreeMap<(String, String), Vec<BTreeMap<String, WireValue>>> = BTreeMap::new();
        for (d, identity, name, args) in &trace.rpcs {
            if *d != dir {
                continue;
            }
            if s2c_client_only
                && !(name.starts_with("Client") || name.starts_with("Multi") || name.starts_with("NetMulticast"))
            {
                continue;
            }
            map.entry((identity.clone(), name.clone())).or_default().push(args.clone());
        }
        map
    };
    for (dir, s2c_only, missing_kind, extra_kind) in [
        (WireDir::S2C, true, DivergenceKind::MissingRpc, DivergenceKind::ExtraRpc),
        (WireDir::C2S, false, DivergenceKind::MissingC2sRpc, DivergenceKind::ExtraC2sRpc),
    ] {
        let stock_rpcs = group(&stock, dir, s2c_only);
        let rust_rpcs = group(&rust, dir, s2c_only);
        let keys: BTreeSet<&(String, String)> = stock_rpcs.keys().chain(rust_rpcs.keys()).collect();
        for (identity, name) in keys {
            let sargs = stock_rpcs.get(&(identity.clone(), name.clone())).cloned().unwrap_or_default();
            let rargs = rust_rpcs.get(&(identity.clone(), name.clone())).cloned().unwrap_or_default();
            let paired = sargs.len().min(rargs.len());
            for i in 0..paired {
                if let Some(detail) = args_divergence(&sargs[i], &rargs[i], opts.float_eps) {
                    divs.push(Divergence {
                        kind: DivergenceKind::DivergentRpc,
                        dir: Some(dir),
                        identity: identity.clone(),
                        name: name.clone(),
                        stock: Some(format_args(&sargs[i])),
                        rust: Some(format_args(&rargs[i])),
                        detail: format!("occurrence {i}: {detail}"),
                    });
                }
            }
            for _ in paired..sargs.len() {
                divs.push(Divergence {
                    kind: missing_kind,
                    dir: Some(dir),
                    identity: identity.clone(),
                    name: name.clone(),
                    stock: Some(format_args(&sargs[paired])),
                    rust: None,
                    detail: format!("stock sent {}x, rust sent {}x", sargs.len(), rargs.len()),
                });
            }
            for _ in paired..rargs.len() {
                divs.push(Divergence {
                    kind: extra_kind,
                    dir: Some(dir),
                    identity: identity.clone(),
                    name: name.clone(),
                    stock: None,
                    rust: Some(format_args(&rargs[paired])),
                    detail: format!("stock sent {}x, rust sent {}x", sargs.len(), rargs.len()),
                });
            }
        }
    }

    divs.sort_by(|a, b| {
        (a.kind, &a.identity, &a.name, &a.detail).cmp(&(b.kind, &b.identity, &b.name, &b.detail))
    });
    report.divergences = divs;
    Ok(report)
}

fn args_divergence(
    stock: &BTreeMap<String, WireValue>,
    rust: &BTreeMap<String, WireValue>,
    eps: f64,
) -> Option<String> {
    for (k, sv) in stock {
        match rust.get(k) {
            None => return Some(format!("arg {k} missing in rust (stock={})", sv.display_short())),
            Some(rv) => {
                if !sv.approx_eq(rv, eps) {
                    return Some(format!("arg {k}: stock={} rust={}", sv.display_short(), rv.display_short()));
                }
            }
        }
    }
    None
}

fn format_args(args: &BTreeMap<String, WireValue>) -> String {
    if args.is_empty() {
        return "()".to_string();
    }
    let mut s = String::from("(");
    for (i, (k, v)) in args.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        let _ = write!(s, "{k}={}", v.display_short());
    }
    s.push(')');
    s
}

/// Diffs two trace files from disk.
pub fn diff_files(stock_path: &Path, rust_path: &Path, opts: &WireDiffOptions) -> Result<WireDiffReport, String> {
    let stock = std::fs::read_to_string(stock_path)
        .map_err(|e| format!("read stock trace {}: {e}", stock_path.display()))?;
    let rust = std::fs::read_to_string(rust_path)
        .map_err(|e| format!("read rust trace {}: {e}", rust_path.display()))?;
    diff_traces(&stock, &rust, opts)
}

// ---------------------------------------------------------------------------
// Minimal JSON parser (zero-dependency, trace-shaped input)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

fn json_to_wire(j: &Json) -> WireValue {
    match j {
        Json::Bool(b) => WireValue::Bool(*b),
        Json::Num(raw) => {
            if raw.contains(['.', 'e', 'E']) {
                raw.parse::<f64>().map_or(WireValue::Str(raw.clone()), WireValue::Float)
            } else if let Ok(v) = raw.parse::<i64>() {
                WireValue::Int(v)
            } else if let Ok(v) = raw.parse::<u64>() {
                WireValue::UInt(v)
            } else {
                raw.parse::<f64>().map_or(WireValue::Str(raw.clone()), WireValue::Float)
            }
        }
        Json::Str(s) => match s.strip_prefix("guid:").and_then(|n| n.parse::<u32>().ok()) {
            Some(g) => WireValue::Guid(g),
            None => WireValue::Str(s.clone()),
        },
        Json::Arr(items) => WireValue::Array(items.iter().map(json_to_wire).collect()),
        Json::Obj(_) | Json::Null => WireValue::Str(match j {
            Json::Null => "null".to_string(),
            other => format!("{other:?}"),
        }),
    }
}

/// Parses `.wire.jsonl` text into events. Blank lines are skipped; malformed lines error with
/// their 1-based line number.
pub(crate) fn parse_trace(text: &str) -> Result<Vec<ParsedEvent>, String> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let json = JsonParser::parse(line).map_err(|e| format!("trace line {}: {e}", idx + 1))?;
        let Json::Obj(map) = json else {
            return Err(format!("trace line {}: not a JSON object", idx + 1));
        };
        let get_str = |k: &str| match map.get(k) {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let get_u32 = |k: &str| match map.get(k) {
            Some(Json::Num(raw)) => raw.parse::<u32>().ok(),
            _ => None,
        };
        let get_values = |k: &str| -> BTreeMap<String, WireValue> {
            match map.get(k) {
                Some(Json::Obj(inner)) => inner.iter().map(|(name, v)| (name.clone(), json_to_wire(v))).collect(),
                _ => BTreeMap::new(),
            }
        };
        out.push(ParsedEvent {
            dir: get_str("dir").and_then(|d| WireDir::from_str_tag(&d)),
            kind: get_str("kind").unwrap_or_default(),
            guid: get_u32("guid"),
            actor_guid: get_u32("actor_guid"),
            actor: get_str("actor"),
            target: get_str("target"),
            class: get_str("class"),
            name: get_str("name"),
            props: get_values("props"),
            args: get_values("args"),
        });
    }
    Ok(out)
}

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(text: &'a str) -> Result<Json, String> {
        let mut p = Self { b: text.as_bytes(), i: 0 };
        p.skip_ws();
        let v = p.value()?;
        p.skip_ws();
        if p.i != p.b.len() {
            return Err(format!("trailing characters at byte {}", p.i));
        }
        Ok(v)
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Result<u8, String> {
        self.b.get(self.i).copied().ok_or_else(|| "unexpected end of JSON".to_string())
    }

    fn value(&mut self) -> Result<Json, String> {
        match self.peek()? {
            b'{' => {
                self.i += 1;
                let mut map = BTreeMap::new();
                self.skip_ws();
                if self.peek()? == b'}' {
                    self.i += 1;
                    return Ok(Json::Obj(map));
                }
                loop {
                    self.skip_ws();
                    let key = match self.value()? {
                        Json::Str(s) => s,
                        _ => return Err("object key is not a string".to_string()),
                    };
                    self.skip_ws();
                    if self.peek()? != b':' {
                        return Err(format!("expected ':' at byte {}", self.i));
                    }
                    self.i += 1;
                    self.skip_ws();
                    let val = self.value()?;
                    map.insert(key, val);
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.i += 1,
                        b'}' => {
                            self.i += 1;
                            break;
                        }
                        c => return Err(format!("unexpected byte {:?} at {}", c as char, self.i)),
                    }
                }
                Ok(Json::Obj(map))
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek()? == b']' {
                    self.i += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    self.skip_ws();
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.i += 1,
                        b']' => {
                            self.i += 1;
                            break;
                        }
                        c => return Err(format!("unexpected byte {:?} at {}", c as char, self.i)),
                    }
                }
                Ok(Json::Arr(items))
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => {
                self.expect_lit("true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.expect_lit("false")?;
                Ok(Json::Bool(false))
            }
            b'n' => {
                self.expect_lit("null")?;
                Ok(Json::Null)
            }
            _ => self.number(),
        }
    }

    fn expect_lit(&mut self, lit: &str) -> Result<(), String> {
        if self.b[self.i..].starts_with(lit.as_bytes()) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(format!("invalid literal at byte {}", self.i))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        if self.peek()? == b'-' {
            self.i += 1;
        }
        while self.i < self.b.len()
            && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
        {
            self.i += 1;
        }
        if start == self.i {
            return Err(format!("invalid value at byte {start}"));
        }
        Ok(Json::Num(
            std::str::from_utf8(&self.b[start..self.i]).unwrap_or("").to_string(),
        ))
    }

    fn string(&mut self) -> Result<String, String> {
        // Caller positioned us at the opening quote.
        self.i += 1;
        let mut out = String::new();
        loop {
            let c = self.peek()?;
            self.i += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = self.peek()?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'u' => {
                            let mut cp: u32 = 0;
                            for _ in 0..4 {
                                let h = self.peek()?;
                                self.i += 1;
                                cp = cp * 16 + (h as char).to_digit(16).ok_or("bad \\u escape")?;
                            }
                            out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                        }
                        _ => return Err(format!("bad escape at byte {}", self.i)),
                    }
                }
                _ => {
                    // Re-decode one UTF-8 char starting at c (input is &str, always valid UTF-8).
                    let width = utf8_width(c);
                    let start = self.i - 1;
                    let end = (start + width).min(self.b.len());
                    if let Ok(s) = std::str::from_utf8(&self.b[start..end]) {
                        out.push_str(s);
                    }
                    self.i = end;
                }
            }
        }
    }
}

fn utf8_width(lead: u8) -> usize {
    if lead < 0x80 {
        1
    } else if lead >= 0xF0 {
        4
    } else if lead >= 0xE0 {
        3
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(dir: &str, kind: &str, extra: &str) -> String {
        format!("{{\"t_ms\":1,\"dir\":\"{dir}\",\"kind\":\"{kind}\"{extra}}}")
    }

    #[test]
    fn identical_traces_have_no_divergences() {
        let stock = format!(
            "{}\n{}\n",
            line("S2C", "spawn", ",\"guid\":10,\"actor_guid\":10,\"actor\":\"ShooterCharacter\",\"target\":\"ShooterCharacter\",\"class\":\"ShooterCharacter\""),
            line("S2C", "props", ",\"guid\":10,\"actor_guid\":10,\"target\":\"ShooterCharacter\",\"props\":{\"Health\":100.0}")
        );
        let report = diff_traces(&stock, &stock, &WireDiffOptions::default()).unwrap();
        assert!(report.is_identical(), "{}", report.to_text());
    }

    #[test]
    fn guid_renumbering_and_timestamps_are_normalized() {
        let stock = line("S2C", "spawn", ",\"t_ms\":5,\"guid\":10,\"actor_guid\":10,\"actor\":\"ShooterCharacter\",\"class\":\"ShooterCharacter\"");
        let rust = line("S2C", "spawn", ",\"t_ms\":999,\"guid\":4242,\"actor_guid\":4242,\"actor\":\"ShooterCharacter\",\"class\":\"ShooterCharacter\"");
        let report = diff_traces(&stock, &rust, &WireDiffOptions::default()).unwrap();
        assert!(report.is_identical(), "{}", report.to_text());
    }

    #[test]
    fn divergent_property_and_missing_rpc_are_pinned() {
        let stock = format!(
            "{}\n{}\n{}\n",
            line("S2C", "spawn", ",\"guid\":10,\"actor_guid\":10,\"actor\":\"ShooterCharacter\",\"class\":\"ShooterCharacter\""),
            line("S2C", "subobject", ",\"guid\":11,\"actor_guid\":10,\"actor\":\"ShooterCharacter\",\"target\":\"ShooterCharacter/MyCharacterStatusComponent\",\"class\":\"PrimalCharacterStatusComponent\",\"name\":\"MyCharacterStatusComponent\""),
            line("S2C", "props", ",\"guid\":11,\"actor_guid\":10,\"target\":\"ShooterCharacter/MyCharacterStatusComponent\",\"props\":{\"ReplicatedCurrentStatusValues[7]\":27.4}")
        );
        let stock_with_rpc = format!(
            "{stock}{}\n",
            line("S2C", "rpc", ",\"guid\":10,\"actor_guid\":10,\"target\":\"ShooterCharacter\",\"name\":\"ClientPlayHarvestAnim\",\"args\":{\"bOnlyIfDefaultWeapon\":false}")
        );
        let rust = format!(
            "{}\n{}\n",
            line("S2C", "spawn", ",\"guid\":77,\"actor_guid\":77,\"actor\":\"ShooterCharacter\",\"class\":\"ShooterCharacter\""),
            line("S2C", "props", ",\"guid\":78,\"actor_guid\":77,\"target\":\"ShooterCharacter/MyCharacterStatusComponent\",\"props\":{\"ReplicatedCurrentStatusValues[7]\":0.0}")
        );
        let report = diff_traces(&stock_with_rpc, &rust, &WireDiffOptions::default()).unwrap();
        let kinds: Vec<&str> = report.divergences.iter().map(|d| d.kind.as_str()).collect();
        assert!(kinds.contains(&"missing_subobject"), "{kinds:?}\n{}", report.to_text());
        assert!(kinds.contains(&"missing_rpc"), "{kinds:?}\n{}", report.to_text());
        // Weight divergence only surfaces when the subobject exists on both sides; here the
        // rust trace has no subobject attach event, so identity is missing and props are
        // covered by missing_subobject. Add the attach to rust to pin the value divergence:
        let rust2 = format!(
            "{}\n{}\n{}\n",
            line("S2C", "spawn", ",\"guid\":77,\"actor_guid\":77,\"actor\":\"ShooterCharacter\",\"class\":\"ShooterCharacter\""),
            line("S2C", "subobject", ",\"guid\":78,\"actor_guid\":77,\"actor\":\"ShooterCharacter\",\"target\":\"ShooterCharacter/MyCharacterStatusComponent\",\"class\":\"PrimalCharacterStatusComponent\",\"name\":\"MyCharacterStatusComponent\""),
            line("S2C", "props", ",\"guid\":78,\"actor_guid\":77,\"target\":\"ShooterCharacter/MyCharacterStatusComponent\",\"props\":{\"ReplicatedCurrentStatusValues[7]\":0.0}")
        );
        let report2 = diff_traces(&stock_with_rpc, &rust2, &WireDiffOptions::default()).unwrap();
        assert!(
            report2.divergences.iter().any(|d| d.kind == DivergenceKind::DivergentProperty
                && d.name == "ReplicatedCurrentStatusValues[7]"
                && d.stock.as_deref() == Some("27.4")
                && d.rust.as_deref() == Some("0")),
            "{}",
            report2.to_text()
        );
        let json = report2.to_json();
        assert!(json.contains("\"divergent_property\""), "{json}");
    }

    #[test]
    fn float_epsilon_tolerates_jitter() {
        let a = line("S2C", "props", ",\"target\":\"ShooterCharacter\",\"props\":{\"X\":27.4}");
        let b = line("S2C", "props", ",\"target\":\"ShooterCharacter\",\"props\":{\"X\":27.4001}");
        let report = diff_traces(&a, &b, &WireDiffOptions::default()).unwrap();
        assert!(report.is_identical(), "{}", report.to_text());
    }
}
