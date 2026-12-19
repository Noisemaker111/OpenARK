//! Canonical semantic differential for `.wire.jsonl` golden traces (Stage 148-B).
//!
//! Compares a Stock C++ golden trace against an `ark-server` (Rust) trace and reports
//! *semantic* divergences only:
//!
//! - **Missing/extra spawns and subobjects** — dynamic NetGUIDs are normalized to canonical
//!   shared unique persistent IDs, then class occurrence for remaining actors, and parent/name for components, so a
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
    /// Keep only core player/world-protocol divergences (Stage 150-C): the local
    /// player pawn + controller + player/game state, weapons, inventory and
    /// status subobjects, day-cycle/world settings, and ONE canonical
    /// dino-status-attachment check. Wild-dino / `MatineeActor` / `SupplyCrate` /
    /// `UnknownActor` world-population placement noise (two separate fresh maps
    /// spawn wild creatures at different random positions) is filtered out, as
    /// are high-frequency movement-stream RPCs (`ServerMove*` /
    /// `ClientAckGoodMove` / `ClientAdjustPosition`) whose args encode live
    /// per-session input streams rather than protocol-schema divergences.
    pub core_only: bool,
}

impl Default for WireDiffOptions {
    fn default() -> Self {
        Self {
            float_eps: 1e-2,
            core_only: false,
        }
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
    ExtraSpawn,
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
            Self::ExtraSpawn => "extra_spawn",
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
    /// Additional field-level evidence; never substitutes for ordered RPC checks.
    pub item_evidence: BTreeMap<String, usize>,
    pub divergences: Vec<Divergence>,
    pub stock_events: usize,
    pub rust_events: usize,
    pub stock_spawns: usize,
    pub rust_spawns: usize,
    pub stock_subobjects: usize,
    pub rust_subobjects: usize,
    /// True when [`WireDiffOptions::core_only`] filtered `divergences`.
    pub core_only: bool,
    /// Divergence count before `--core-only` filtering (equals
    /// `divergences.len()` in unfiltered mode).
    pub unfiltered_divergences: usize,
}

impl WireDiffReport {
    pub fn is_identical(&self) -> bool {
        self.divergences.is_empty()
    }

    /// Concise grouped human-readable report.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        if self.core_only {
            let _ = writeln!(
                s,
                "wire-diff: core_divergences={} (unfiltered {} divergence(s); stock events={}, rust events={}, spawns stock={} rust={}, subobjects stock={} rust={})",
                self.divergences.len(),
                self.unfiltered_divergences,
                self.stock_events,
                self.rust_events,
                self.stock_spawns,
                self.rust_spawns,
                self.stock_subobjects,
                self.rust_subobjects
            );
        } else {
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
        }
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
            ",\"stock_events\":{},\"rust_events\":{},\"stock_spawns\":{},\"rust_spawns\":{},\"stock_subobjects\":{},\"rust_subobjects\":{},\"core_only\":{}",
            self.stock_events,
            self.rust_events,
            self.stock_spawns,
            self.rust_spawns,
            self.stock_subobjects,
            self.rust_subobjects,
            self.core_only
        );
        if self.core_only {
            let _ = write!(
                s,
                ",\"core_divergences\":{},\"unfiltered_divergences\":{}",
                self.divergences.len(),
                self.unfiltered_divergences
            );
        }
        s.push_str(",\"itemEvidence\":{");
        for (i,(field,count)) in self.item_evidence.iter().enumerate() {
            if i > 0 { s.push(','); }
            s.push('"');
            push_json_escaped(&mut s,field);
            let _ = write!(s,"\":{count}");
        }
        s.push_str("},\"divergences\":[");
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
    pub(crate) t_ms: Option<u64>,
    pub(crate) detail: Option<String>,
    pub(crate) dir: Option<WireDir>,
    pub(crate) kind: String,
    pub(crate) guid: Option<u32>,
    pub(crate) actor_guid: Option<u32>,
    pub(crate) actor: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) class: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) props: BTreeMap<String, WireValue>,
    pub(crate) args: BTreeMap<String, WireValue>,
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
    /// A self-reference survives GUID renumbering. Track it at observation time
    /// so later channel reuse cannot change the meaning of the property.
    self_refs: BTreeMap<String, BTreeSet<String>>,
    /// All RPCs in wire order: (dir, identity, name, args).
    rpcs: Vec<(WireDir, String, String, BTreeMap<String, WireValue>)>,
    identities: BTreeSet<String>,
}

/// A static export is rooted in the level package. Its leaf alone is
/// ambiguous because every streamed sublevel can have the same component.
fn exported_level_path(ev: &ParsedEvent) -> Option<String> {
    ev.detail.as_deref()?.split(';').find_map(|v| v.strip_prefix("object_path="))
        .map(str::to_ascii_lowercase)
        .filter(|p| p.starts_with("/game/") && p.contains(".persistentlevel."))
}

/// Index by spawn event rather than by GUID: a channel may be reused later.
/// Only use unambiguous keys observed in both sessions. Leave changed IDs
/// in the occurrence pass so the differing properties still get reported.
fn unique_spawns(events: &[ParsedEvent]) -> HashMap<String, Vec<usize>> {
    let mut open = HashMap::new();
    let mut keys: HashMap<usize, BTreeSet<String>> = HashMap::new();
    for (i, ev) in events.iter().enumerate() {
        let Some(guid) = ev.guid.or(ev.actor_guid) else { continue };
        if ev.kind == "spawn" {
            open.insert(guid,i);
            if let Some(path) = exported_level_path(ev) {
                keys.entry(i).or_default().insert(format!("StaticActor#path({path})"));
            }
            continue;
        }
        if ev.kind != "props" || ev.actor_guid.is_some_and(|actor| actor != guid) { continue; }
        let Some(&spawn) = open.get(&guid) else { continue };
        let Some(class) = events[spawn].class.as_deref() else { continue };
        let positive = |name: &str| match ev.props.get(name) {
            Some(WireValue::Int(n)) if *n > 0 => u32::try_from(*n).ok(),
            _ => None,
        };
        if let (Some(a),Some(b)) = (positive("DinoID1"),positive("DinoID2")) {
            keys.entry(spawn).or_default().insert(format!("{class}#dino({a},{b})"));
        } else if positive("StructureID").is_some()
            && let Some(loc) = events[spawn].detail.as_deref().and_then(|d| d.strip_prefix("loc=[")).and_then(|d| d.split_once(']')).map(|p| p.0)
            && loc.split(',').count() == 3 && loc.split(',').all(|s| s.parse::<f64>().is_ok_and(f64::is_finite))
        {
            // Save clones can assign different structure IDs. Exact location
            // can align stationary actors, but never erase the ID difference.
            keys.entry(spawn).or_default().insert(format!("{class}#site({loc})"));
        }
    }
    let mut unique: HashMap<String,Vec<usize>> = HashMap::new();
    for (i, candidates) in keys {
        for key in &candidates {
            let indices = unique.entry(key.clone()).or_default();
            if candidates.len() == 1 { indices.push(i); } else { indices.push(usize::MAX); }
        }
    }
    unique.retain(|_,indices| {
        indices.sort_unstable();
        if indices.last() == Some(&usize::MAX) { return false; }
        // Multiple channels for one actor are distinct from two actors
        // sharing the same location or a corrupt duplicate persistent ID.
        let guid = events[indices[0]].guid;
        indices.len() == 1 || (guid.is_some() && indices.iter().all(|&i| events[i].guid == guid))
    });
    unique
}

impl CanonTrace {
    fn canonicalize(events: &[ParsedEvent], aligned: &HashMap<usize,String>) -> Self {
        let mut out = Self::default();
        let mut guid_map: HashMap<u32, String> = HashMap::new();
        let mut class_counts: HashMap<String, usize> = HashMap::new();
        let mut seen_sub_guids: HashMap<u32, String> = HashMap::new();

        for (index, ev) in events.iter().enumerate() {
            match ev.kind.as_str() {
                "spawn" => {
                    let class = ev
                        .class
                        .clone()
                        .or_else(|| ev.actor.clone())
                        .or_else(|| ev.target.clone())
                        .unwrap_or_else(|| "UnknownActor".to_string());
                    let identity = aligned.get(&index).cloned().unwrap_or_else(|| {
                        // A known, unmatched level must never pair by occurrence
                        // with a different level or a spawn missing its export.
                        if let Some(path) = exported_level_path(ev) {
                            return format!("StaticActor#unpaired({path},{index})");
                        }
                        let n = class_counts.entry(class.clone()).or_default();
                        let id = format!("{class}#{n}");
                        *n += 1;
                        id
                    });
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
                    let identity = match exported_level_path(ev) {
                        Some(path) => format!("{parent}/path({path})"),
                        None => format!("{parent}/{sub_name}"),
                    };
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
                    let refs = out.self_refs.entry(identity.clone()).or_default();
                    let entry = out.final_props.entry(identity).or_default();
                    for (k, v) in &ev.props {
                        if matches!(v, WireValue::Guid(g) if *g > 1 && Some(*g) == ev.guid) {
                            refs.insert(k.clone());
                        } else {
                            refs.remove(k);
                        }
                        entry.insert(k.clone(), v.clone());
                    }
                }
                "rpc" => {
                    let Some(dir) = ev.dir else { continue };
                    let identity = resolve_identity(ev, &guid_map);
                    out.identities.insert(identity.clone());
                    let name = ev.name.clone().unwrap_or_default();
                    let mut args = ev.args.clone();
                    if dir == WireDir::S2C && name == "ClientAddActorItem"
                        && let Some(path) = ev.detail.as_deref().and_then(|detail| detail.split(';').find_map(|p| p.strip_prefix("item_path=")))
                        && path.starts_with('/')
                        && let Some(WireValue::Str(info)) = args.get_mut("ItemInfo")
                        && let Some(rest) = info.strip_prefix("ItemNetInfo(ItemNetInfo { item_archetype: NetworkGuid(")
                        && let Some((id,tail)) = rest.split_once("), ")
                        && id.parse::<u32>().is_ok()
                    {
                        *info = format!("ItemNetInfo(ItemNetInfo {{ item_archetype: {path:?}, {tail}");
                    }
                    out.rpcs.push((dir, identity, name, args));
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

type ItemKey = (u32, u32);
type ItemFields = BTreeMap<String, String>;

fn item_snapshot(args: &BTreeMap<String, WireValue>) -> Option<(ItemKey, ItemFields)> {
    let WireValue::Str(text) = args.get("ItemInfo")? else { return None };
    let fields: ItemFields = crate::replay_args::debug_fields(text, "ItemInfo").ok()?.into_iter().collect();
    let a = fields.get("item_id1")?.parse().ok()?;
    let b = fields.get("item_id2")?.parse().ok()?;
    ((a,b) != (0,0)).then_some(((a,b),fields))
}

fn inventory_index(rows: &[BTreeMap<String, WireValue>]) -> Option<BTreeMap<ItemKey, usize>> {
    let mut index = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        let (key, _) = item_snapshot(row)?;
        if index.insert(key, i).is_some() { return None; }
    }
    Some(index)
}

/// Do not compare inventories by slot or order. Pair repeated snapshots
/// of the same item in order and surface unkeyed events explicitly.
fn item_evidence(stock: &CanonTrace, rust: &CanonTrace) -> BTreeMap<String,usize> {
    type Fields = BTreeMap<String,String>;
    let mut counts = BTreeMap::new();
    let mut items: BTreeMap<(&str,u32,u32), [Vec<Fields>;2]> = BTreeMap::new();
    for (side,trace) in [stock,rust].into_iter().enumerate() {
        for (dir,actor,name,args) in &trace.rpcs {
            if *dir != WireDir::S2C || name != "ClientAddActorItem" { continue; }
            if let Some(((a,b),fields)) = item_snapshot(args) {
                let key = (actor.as_str(), a, b);
                items.entry(key).or_default()[side].push(fields);
            } else {
                *counts.entry(["stockUnkeyed","rustUnkeyed"][side].to_string()).or_default() += 1;
            }
        }
    }
    for [left,right] in items.values() {
        *counts.entry("stockOnly".into()).or_default() += left.len().saturating_sub(right.len());
        *counts.entry("rustOnly".into()).or_default() += right.len().saturating_sub(left.len());
        for (a,b) in left.iter().zip(right) {
            *counts.entry("paired".into()).or_default() += 1;
            for field in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                if a.get(field) != b.get(field) {
                    *counts.entry(format!("different.{field}")).or_default() += 1;
                }
            }
        }
    }
    counts
}

/// Diffs two `.wire.jsonl` traces (stock vs rust) into a canonical semantic report.
pub fn diff_traces(stock_text: &str, rust_text: &str, opts: &WireDiffOptions) -> Result<WireDiffReport, String> {
    let stock_events = parse_trace(stock_text)?;
    let rust_events = parse_trace(rust_text)?;
    let mut a = HashMap::new();
    let mut b = HashMap::new();
    let candidates = unique_spawns(&rust_events);
    for (key,indices) in unique_spawns(&stock_events) {
        if let Some(other) = candidates.get(&key) {
            for (map,spawns) in [(&mut a,&indices),(&mut b,other)] {
                for (n,&i) in spawns.iter().enumerate() {
                    map.insert(i,if n==0 { key.clone() } else { format!("{key}:reopen{n}") });
                }
            }
        }
    }
    let stock = CanonTrace::canonicalize(&stock_events,&a);
    let rust = CanonTrace::canonicalize(&rust_events,&b);
    let mut report = WireDiffReport {
        item_evidence: item_evidence(&stock,&rust),
        stock_events: stock_events.len(),
        rust_events: rust_events.len(),
        stock_spawns: stock.spawns.len(),
        rust_spawns: rust.spawns.len(),
        stock_subobjects: stock.subobjects.len(),
        rust_subobjects: rust.subobjects.len(),
        core_only: false,
        unfiltered_divergences: 0,
        divergences: Vec::new(),
    };
    let mut divs: Vec<Divergence> = Vec::new();

    // Compare actual residual identities. A matched actor may have appeared
    // anywhere in either stream, so a class count cannot identify the extra.
    for (source,other,missing) in [(&stock,&rust,true),(&rust,&stock,false)] {
        for (identity,class) in &source.spawns {
            if other.identities.contains(identity) { continue; }
            divs.push(Divergence {
                kind: if missing { DivergenceKind::MissingSpawn } else { DivergenceKind::ExtraSpawn },
                dir: Some(WireDir::S2C),
                identity: identity.clone(),
                name: class.clone(),
                stock: missing.then(|| "spawned".to_string()),
                rust: (!missing).then(|| "spawned".to_string()),
                detail: if missing { "only stock spawned this actor" } else { "only rust spawned this actor" }.to_string(),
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
                    let is_self = |trace: &CanonTrace| trace.self_refs.get(identity).is_some_and(|keys| keys.contains(prop));
                    if is_self(&stock) != is_self(&rust) || !sval.approx_eq(rval, opts.float_eps) {
                        divs.push(Divergence {
                            kind: DivergenceKind::DivergentProperty,
                            dir: Some(WireDir::S2C),
                            identity: identity.clone(),
                            name: prop.clone(),
                            stock: Some(full_value(sval)),
                            rust: Some(full_value(rval)),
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
            // Acknowledgements identify the move by its timestamp. Gaps can occur
            // on both sides. Require strict order and at least one exact anchor
            // before realigning, so resets, reorders and new payloads stay visible.
            if name == "ClientAckGoodMove" && dir == WireDir::S2C
                && let Some(gaps) = ack_gaps(&sargs, &rargs)
            {
                for (missing, i) in gaps {
                    divs.push(Divergence {
                        kind: if missing { missing_kind } else { extra_kind },
                        dir: Some(dir), identity: identity.clone(), name: name.clone(),
                        stock: missing.then(|| format_args(&sargs[i])),
                        rust: (!missing).then(|| format_args(&rargs[i])),
                        detail: format!("unmatched acknowledgement at occurrence {i}"),
                    });
                }
                continue;
            }
            // Unique IDs align item snapshots. Keep ordering as separate evidence,
            // and fall back to the full sequence for repeated or missing IDs.
            if dir == WireDir::S2C && name == "ClientAddActorItem"
                && let (Some(left), Some(right)) = (inventory_index(&sargs), inventory_index(&rargs))
                && left.keys().any(|key| right.contains_key(key))
            {
                let mut paired: Vec<_> = left.iter().filter_map(|(key, i)| Some((*i, *right.get(key)?))).collect();
                paired.sort_unstable();
                if let Some(w) = paired.windows(2).find(|w| w[0].1 > w[1].1) {
                    divs.push(Divergence {
                        kind: DivergenceKind::DivergentRpc, dir: Some(dir), identity: identity.clone(), name: name.clone(),
                        stock: Some(format_args(&sargs[w[0].0])), rust: Some(format_args(&rargs[w[1].1])),
                        detail: "relative order of shared inventory items changed".into(),
                    });
                }
                for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
                    let a = left.get(key).map(|&i| &sargs[i]);
                    let b = right.get(key).map(|&i| &rargs[i]);
                    let (kind, reason) = match (a,b) {
                        (Some(x), Some(y)) => match args_divergence(x,y,opts.float_eps) {
                            Some(reason) => (DivergenceKind::DivergentRpc, reason),
                            None => continue,
                        },
                        (Some(_), None) => (missing_kind, "missing item".into()),
                        (None, Some(_)) => (extra_kind, "extra item".into()),
                        _ => unreachable!(),
                    };
                    divs.push(Divergence {
                        kind, dir: Some(dir), identity: identity.clone(), name: name.clone(),
                        stock: a.map(format_args), rust: b.map(format_args),
                        detail: format!("item {key:?}: {reason}"),
                    });
                }
                continue;
            }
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
            for args in &sargs[paired..] {
                divs.push(Divergence {
                    kind: missing_kind,
                    dir: Some(dir),
                    identity: identity.clone(),
                    name: name.clone(),
                    stock: Some(format_args(args)),
                    rust: None,
                    detail: format!("stock sent {}x, rust sent {}x", sargs.len(), rargs.len()),
                });
            }
            for args in &rargs[paired..] {
                divs.push(Divergence {
                    kind: extra_kind,
                    dir: Some(dir),
                    identity: identity.clone(),
                    name: name.clone(),
                    stock: None,
                    rust: Some(format_args(args)),
                    detail: format!("stock sent {}x, rust sent {}x", sargs.len(), rargs.len()),
                });
            }
        }
    }

    divs.sort_by(|a, b| {
        (a.kind, &a.identity, &a.name, &a.detail).cmp(&(b.kind, &b.identity, &b.name, &b.detail))
    });
    report.unfiltered_divergences = divs.len();
    if opts.core_only {
        report.core_only = true;
        divs.retain_core_only();
    }
    report.divergences = divs;
    Ok(report)
}

/// Root actor class of a canonical identity (`ShooterCharacter#0/Sub` -> `ShooterCharacter`).
fn core_root_class(identity: &str) -> &str {
    let root = identity.split('/').next().unwrap_or(identity);
    root.split('#').next().unwrap_or(root)
}

/// Core player/world-protocol actor classes kept by `--core-only`: the local
/// player pawn, its controller and player state, game state, day-cycle and
/// world settings, and weapons. Everything rooted at these classes (including
/// their status/inventory/movement subobjects) is core signal.
fn is_core_root_class(class: &str) -> bool {
    class.contains("PlayerController")
        || class.contains("PlayerState")
        || class.contains("PlayerPawnTest")
        || class.contains("GameState")
        || class.contains("DayCycleManager")
        || class.contains("WorldSettings")
        || class.starts_with("Weap")
        || class.contains("Weapon")
}

/// High-frequency movement-stream RPCs encode live per-session input/position
/// streams, so in a two-separate-fresh-maps comparison they can never match
/// even when the protocol schema is identical. Excluded from `--core-only`.
fn is_movement_stream_rpc(name: &str) -> bool {
    name.starts_with("ServerMove") || name.starts_with("ClientAckGoodMove") || name.starts_with("ClientAdjustPosition")
}

fn is_rpc_kind(kind: DivergenceKind) -> bool {
    matches!(
        kind,
        DivergenceKind::MissingRpc
            | DivergenceKind::ExtraRpc
            | DivergenceKind::DivergentRpc
            | DivergenceKind::MissingC2sRpc
            | DivergenceKind::ExtraC2sRpc
    )
}

trait CoreOnlyFilter {
    fn retain_core_only(&mut self);
}

impl CoreOnlyFilter for Vec<Divergence> {
    /// `--core-only` retention (Stage 150-C): core-root divergences survive;
    /// wild-population noise is dropped; dino-status subobject attachment
    /// divergences on non-core roots collapse to ONE canonical check (the
    /// first after the deterministic sort); movement-stream RPCs are dropped.
    fn retain_core_only(&mut self) {
        let mut dino_status_canonical_kept = false;
        self.retain(|d| {
            if is_rpc_kind(d.kind) && is_movement_stream_rpc(&d.name) {
                return false;
            }
            let root = core_root_class(&d.identity);
            let core_root = is_core_root_class(root);
            let dino_status_attach = matches!(d.kind, DivergenceKind::MissingSubobject | DivergenceKind::ExtraSubobject)
                && (d.identity.contains("DinoCharacterStatus") || d.identity.contains("DinoStatus"));
            if dino_status_attach && !core_root {
                if dino_status_canonical_kept {
                    return false;
                }
                dino_status_canonical_kept = true;
                return true;
            }
            core_root
        });
    }
}

// Short display strings can have identical prefixes even when the values
// differ. Preserve the evidence in JSON and cap only the console summary.
fn full_value(value: &WireValue) -> String {
    let mut text = String::new();
    value.to_json(&mut text);
    text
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
                    return Some(format!("arg {k}: stock={} rust={}", full_value(sv), full_value(rv)));
                }
            }
        }
    }
    rust.keys().find(|k| !stock.contains_key(*k)).map(|k| format!("extra arg {k} in rust"))
}

fn ack_gaps(
    stock: &[BTreeMap<String, WireValue>],
    rust: &[BTreeMap<String, WireValue>],
) -> Option<Vec<(bool, usize)>> {
    let timestamps = |rows: &[BTreeMap<String, WireValue>]| {
        let mut times = Vec::with_capacity(rows.len());
        for args in rows {
            if args.len() != 1 { return None; }
            let t = match args.get("TimeStamp")? {
                WireValue::Float(v) if v.is_finite() => *v,
                WireValue::Int(v) => f64::from(i32::try_from(*v).ok()?),
                WireValue::UInt(v) => f64::from(u32::try_from(*v).ok()?),
                _ => return None,
            };
            if times.last().is_some_and(|prev| *prev >= t) { return None; }
            times.push(t);
        }
        Some(times)
    };
    let (a, b) = (timestamps(stock)?, timestamps(rust)?);
    let (mut i, mut j) = (0, 0);
    let mut gaps = Vec::new();
    let mut anchored = false;
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            anchored = true;
            i += 1;
            j += 1;
        } else if a[i] < b[j] {
            gaps.push((true, i));
            i += 1;
        } else {
            gaps.push((false, j));
            j += 1;
        }
    }
    gaps.extend((i..a.len()).map(|k| (true, k)));
    gaps.extend((j..b.len()).map(|k| (false, k)));
    anchored.then_some(gaps)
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
        let _ = write!(s, "{k}={}", full_value(v));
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
            detail: get_str("detail"),
            t_ms: match map.get("t_ms") { Some(Json::Num(n)) => n.parse().ok(), _ => None },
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
    fn item_archetype_requires_evidence_before_guid_normalization() {
        let item = |id:u32,path:&str| line("S2C","rpc",&format!(
            r#","target":"PC","name":"ClientAddActorItem","detail":";item_path={path}","args":{{"ItemInfo":"ItemNetInfo(ItemNetInfo {{ item_archetype: NetworkGuid({id}), item_id1: 2, item_id2: 3 }})"}}"#
        ));
        let stock = item(13,"/Game/A.A_C");
        let compare = |path| diff_traces(&stock,&item(31,path),&WireDiffOptions::default()).unwrap();
        assert!(compare("/Game/A.A_C").is_identical());
        assert!(!compare("").is_identical());
        assert_eq!(compare("/Game/B.B_C").item_evidence["different.item_archetype"],1);
    }

    #[test]
    fn inventory_evidence_pairs_by_both_ids_without_erasing_order() {
        let item = |id: u32,qty: u32| line("S2C","rpc",&format!(
            r#","target":"PC","name":"ClientAddActorItem","args":{{"ItemInfo":"ItemNetInfo(ItemNetInfo {{ item_id1: 2, item_id2: {id}, item_quantity: {qty} }})"}}"#
        ));
        let stock = [item(1,10),item(2,20),item(3,30)].join("\n");
        let rust = [item(2,20),item(4,40),item(1,11)].join("\n");
        let aligned = diff_traces(&stock,&rust,&WireDiffOptions::default()).unwrap();
        assert_eq!(aligned.divergences.len(),4);
        for reason in ["relative order", "missing item", "extra item", "item (2, 1)"] {
            assert!(aligned.divergences.iter().any(|d| d.detail.contains(reason)));
        }
        let stock = [item(1,10),item(2,20),item(1,30)].join("\n");
        let rust = [item(2,20),item(1,11)].join("\n");
        let report = diff_traces(&stock,&rust,&WireDiffOptions::default()).unwrap();
        assert!(!report.is_identical());
        assert_eq!(report.item_evidence["paired"],2);
        assert_eq!(report.item_evidence["stockOnly"],1);
        assert_eq!(report.item_evidence["different.item_quantity"],1);
    }

    #[test]
    fn persistent_actor_alignment_keeps_real_differences_and_extra_actors() {
        let animal = |guid: u32, id: u32, health: u32| [
            line("S2C","spawn",&format!(r#","guid":{guid},"class":"Animal""#)),
            line("S2C","subobject",&format!(r#","actor_guid":{guid},"guid":{},"name":"Status""#,guid+1)),
            line("S2C","props",&format!(r#","guid":{},"props":{{"Health":{health}}}"#,guid+1)),
            line("S2C","props",&format!(r#","guid":{guid},"props":{{"DinoID1":{id},"DinoID2":7}}"#)),
        ].join("\n");
        let stock = [animal(2,1,31),animal(4,2,52)].join("\n");
        let compare = |rust: String| diff_traces(&stock,&rust,&WireDiffOptions::default()).unwrap();
        assert!(compare([animal(8,2,52),animal(6,1,31)].join("\n")).is_identical());
        let report = compare([animal(10,3,42),animal(8,2,50),animal(6,1,31)].join("\n"));
        assert!(report.divergences.iter().any(|d| d.kind == DivergenceKind::ExtraSpawn));
        assert_eq!(report.divergences.iter().filter(|d| d.name == "Health").count(),1);
        assert!(report.divergences.iter().any(|d| d.identity == "Animal#dino(2,7)/Status" && d.name=="Health"));
        assert!(compare([animal(8,1,31),animal(6,1,52)].join("\n")).divergences.iter().any(|d| d.name=="DinoID1"));
        assert!(compare([animal(8,1,31),animal(6,9,52)].join("\n")).divergences.iter().any(|d| d.name=="DinoID1"));
        let reopened = compare([animal(8,1,31),animal(8,1,31),animal(12,7,90),animal(6,2,52)].join("\n"));
        assert_eq!(reopened.divergences.iter().filter(|d| d.kind == DivergenceKind::ExtraSpawn).count(),2);
        assert!(!reopened.divergences.iter().any(|d| d.name=="DinoID1"));
    }

    #[test]
    fn same_site_never_hides_changed_structure_id() {
        let wall = |x: u32,id: u32| format!(
            "{{\"kind\":\"spawn\",\"guid\":{id},\"class\":\"Wall\",\"detail\":\"loc=[{x},1,2]\"}}\n{{\"kind\":\"props\",\"guid\":{id},\"props\":{{\"StructureID\":{id},\"Health\":{x}}}}}"
        );
        let stock = [wall(1,2),wall(3,4)].join("\n");
        let rust = [wall(3,6),wall(1,8)].join("\n");
        let report = diff_traces(&stock,&rust,&WireDiffOptions::default()).unwrap();
        assert_eq!(report.divergences.len(),2);
        assert!(report.divergences.iter().all(|d| d.name=="StructureID"));
    }

    #[test]
    fn static_component_identity_uses_outer_chain_even_without_actor_class() {
        let component = |level: &str, g: u32, value: u32| {
            let path = format!("/Game/Maps/{level}.{level}.PersistentLevel.InstancedFoliageActor_0");
            let sub = g+2;
            [
                line("S2C","spawn",&format!(r#","guid":{g},"detail":";object_path={path}""#)),
                line("S2C","subobject",&format!(r#","actor_guid":{g},"guid":{sub},"name":"Mesh_1","detail":";object_path={path}.Mesh_1""#)),
                line("S2C","props",&format!(r#","guid":{sub},"props":{{"Visibility":{value}}}"#)),
            ].join("
")
        };
        let stock = [component("North",3,7),component("South",7,9)].join("
");
        let compare = |level, v| diff_traces(&stock,
            &[component("South",11,9),component(level,15,v)].join("
"), &WireDiffOptions::default()).unwrap();
        assert!(compare("north",7).is_identical());
        assert!(!compare("West",7).is_identical());
        let wrong = compare("North",9);
        assert_eq!(wrong.divergences.len(),1);
        assert!(wrong.divergences[0].identity.contains("north"));
    }

    #[test]
    fn self_references_survive_renumbering_but_not_retargeting() {
        let trace = |actor: u32, target: u32| [
            line("S2C","spawn",&format!(r#","guid":{actor},"class":"Animal""#)),
            line("S2C","props",&format!(r#","guid":{actor},"props":{{"Instigator":"guid:{target}"}}"#)),
        ].join("\n");
        let compare = |g| diff_traces(&trace(8,8), &trace(16,g), &WireDiffOptions::default()).unwrap();
        assert!(compare(16).is_identical());
        for g in [0, 1, 8, 22] {
            assert!(compare(g).divergences.iter().any(|d| d.name == "Instigator"));
        }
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
    fn extra_ack_does_not_shift_later_matches_or_hide_reorders() {
        let stream = |times: &[u32]| times.iter().map(|t| line("S2C", "rpc",
            &format!(r#","target":"Pawn/Move","name":"ClientAckGoodMove","args":{{"TimeStamp":{t}}}"#)))
            .collect::<Vec<_>>().join("\n");
        let stock = stream(&[1, 3, 4]);
        let report = diff_traces(&stock, &stream(&[1, 2, 3, 4]), &WireDiffOptions::default()).unwrap();
        assert_eq!(report.divergences.len(), 1);
        assert_eq!(report.divergences[0].kind, DivergenceKind::ExtraRpc);
        let mixed = diff_traces(&stream(&[1, 2, 4, 5, 6]), &stream(&[1, 3, 4, 5, 6]), &WireDiffOptions::default()).unwrap();
        assert_eq!(mixed.divergences.len(), 2);
        assert!(mixed.divergences.iter().any(|d| d.kind == DivergenceKind::MissingRpc));
        assert!(mixed.divergences.iter().any(|d| d.kind == DivergenceKind::ExtraRpc));
        assert!(!diff_traces(&stock, &stream(&[1, 4, 3]), &WireDiffOptions::default()).unwrap().is_identical());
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

    /// Stage 150-C `--core-only`: wild-population noise (extra wild dino spawns,
    /// supply crates, matinee actors, unknown actors) is filtered out, while
    /// player-controller / player-state / pawn / weapon divergences survive;
    /// dino-status subobject attaches on wild dinos collapse to ONE canonical
    /// check; movement-stream RPCs are dropped even on the core pawn.
    #[test]
    fn core_only_filters_population_noise_but_keeps_player_protocol() {
        let stock = format!(
            "{s1}\n{s2}\n{s3}\n{s4}\n{s5}\n{s6}\n{s7}\n{s8}\n{s9}\n{s10}\n",
            s1 = line("S2C", "spawn", ",\"guid\":10,\"actor_guid\":10,\"actor\":\"PlayerPawnTest_Male_C\",\"class\":\"PlayerPawnTest_Male_C\""),
            s2 = line("S2C", "spawn", ",\"guid\":20,\"actor_guid\":20,\"actor\":\"ShooterPlayerState\",\"class\":\"ShooterPlayerState\""),
            s3 = line("S2C", "spawn", ",\"guid\":30,\"actor_guid\":30,\"actor\":\"Coel_Character_BP_Ocean_C\",\"class\":\"Coel_Character_BP_Ocean_C\""),
            s4 = line("S2C", "spawn", ",\"guid\":31,\"actor_guid\":31,\"actor\":\"Coel_Character_BP_Ocean_C\",\"class\":\"Coel_Character_BP_Ocean_C\""),
            s5 = line("S2C", "spawn", ",\"guid\":40,\"actor_guid\":40,\"actor\":\"SupplyCrate_Level25_C\",\"class\":\"SupplyCrate_Level25_C\""),
            s6 = line("S2C", "subobject", ",\"guid\":32,\"actor_guid\":30,\"actor\":\"Coel_Character_BP_Ocean_C\",\"target\":\"Coel_Character_BP_Ocean_C/DinoCharacterStatus_BP_C1\",\"class\":\"PrimalDinoStatusComponent\",\"name\":\"DinoCharacterStatus_BP_C1\""),
            s7 = line("S2C", "subobject", ",\"guid\":33,\"actor_guid\":31,\"actor\":\"Coel_Character_BP_Ocean_C\",\"target\":\"Coel_Character_BP_Ocean_C/DinoCharacterStatus_BP_C1\",\"class\":\"PrimalDinoStatusComponent\",\"name\":\"DinoCharacterStatus_BP_C1\""),
            s8 = line("S2C", "props", ",\"guid\":20,\"actor_guid\":20,\"target\":\"ShooterPlayerState\",\"props\":{\"PlayerName\":\"Stock\"}"),
            s9 = line("C2S", "rpc", ",\"guid\":10,\"actor_guid\":10,\"target\":\"PlayerPawnTest_Male_C/CharMoveComp\",\"name\":\"ServerMoveDual\",\"args\":{\"X\":1.0}"),
            s10 = line("S2C", "rpc", ",\"guid\":10,\"actor_guid\":10,\"target\":\"PlayerPawnTest_Male_C\",\"name\":\"ClientPlayHarvestAnim\",\"args\":{}"),
        );
        let rust = format!(
            "{r1}\n{r2}\n{r3}\n",
            r1 = line("S2C", "spawn", ",\"guid\":70,\"actor_guid\":70,\"actor\":\"PlayerPawnTest_Male_C\",\"class\":\"PlayerPawnTest_Male_C\""),
            r2 = line("S2C", "spawn", ",\"guid\":80,\"actor_guid\":80,\"actor\":\"ShooterPlayerState\",\"class\":\"ShooterPlayerState\""),
            r3 = line("S2C", "props", ",\"guid\":80,\"actor_guid\":80,\"target\":\"ShooterPlayerState\",\"props\":{\"PlayerName\":\"Rust\"}"),
        );

        let full = diff_traces(&stock, &rust, &WireDiffOptions::default()).unwrap();
        assert!(!full.core_only);
        assert!(full.unfiltered_divergences > 5, "{}", full.to_text());
        assert_eq!(full.unfiltered_divergences, full.divergences.len());

        let opts = WireDiffOptions {
            core_only: true,
            ..WireDiffOptions::default()
        };
        let core = diff_traces(&stock, &rust, &opts).unwrap();
        assert!(core.core_only);
        // PlayerName divergent property (ShooterPlayerState) + missing
        // ClientPlayHarvestAnim (pawn) + ONE canonical dino-status attach.
        assert_eq!(core.divergences.len(), 3, "{}", core.to_text());
        assert_eq!(core.unfiltered_divergences, full.divergences.len());
        assert!(core.to_text().contains("core_divergences=3"), "{}", core.to_text());
        let json = core.to_json();
        assert!(json.contains("\"core_only\":true"), "{json}");
        assert!(json.contains("\"core_divergences\":3"), "{json}");
        assert!(
            core.divergences.iter().filter(|d| d.kind == DivergenceKind::MissingSubobject).count() == 1,
            "{}",
            core.to_text()
        );
        assert!(
            core.divergences.iter().all(|d| !d.name.starts_with("ServerMove")),
            "{}",
            core.to_text()
        );
        assert!(
            core.divergences.iter().all(|d| !d.identity.contains("Coel") || d.identity.contains("DinoCharacterStatus")),
            "{}",
            core.to_text()
        );
    }

    #[test]
    fn core_only_identical_when_only_population_noise_diverges() {
        let stock = line("S2C", "spawn", ",\"guid\":30,\"actor_guid\":30,\"actor\":\"Dodo_Character_BP_C\",\"class\":\"Dodo_Character_BP_C\"");
        let rust = String::new();
        let opts = WireDiffOptions {
            core_only: true,
            ..WireDiffOptions::default()
        };
        let core = diff_traces(&stock, &rust, &opts).unwrap();
        assert!(core.is_identical(), "{}", core.to_text());
        assert_eq!(core.unfiltered_divergences, 1);
        let full = diff_traces(&stock, &rust, &WireDiffOptions::default()).unwrap();
        assert!(!full.is_identical(), "{}", full.to_text());
    }
}
