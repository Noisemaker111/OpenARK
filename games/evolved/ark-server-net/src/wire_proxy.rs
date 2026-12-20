//! Passive UE 4.5 UDP MITM sniffing proxy + golden `.wire.jsonl` recorder (Stage 148-B).
//!
//! [`WireProxy`] sits transparently between a real `ShooterGame.exe` and a Stock C++
//! `ShooterGameServer` (or `ark-server`): it binds a local UDP port, forwards every datagram
//! **byte-for-byte unmodified** in both directions (one upstream socket per client peer), and
//! passively feeds a *copy* of each datagram into a per-session [`PassiveDecoder`] that unwraps
//! GameNetworkingSockets frames (`sns.rs`, when present), parses `NetConnection` packet/bunch
//! framing (`packet.rs`, including partial-bunch reassembly), maintains a passive `NetGuidCache`
//! from `ReceiveNetGUIDBunch` export blocks (`netguid.rs`), and semantically decodes control
//! messages (`control.rs`), actor spawns, subobject attaches, `FRepLayout` property deltas and
//! RPC invocations (`actor_channel.rs` + `replayout.rs`, layouts from `stock_layouts`/`gen_layouts`).
//!
//! Every decoded event is recorded as one compact JSONL line
//! (`{"t_ms":…,"dir":"C2S"|"S2C","kind":"control"|"spawn"|"subobject"|"props"|"rpc"|"raw_undecoded"|…}`),
//! alongside a live decode-coverage tally ([`DecodeStats`]: `decoded_bunches / total_bunches`).
//! A bunch that fails semantic decoding never stalls or corrupts the relay: it is recorded as a
//! single `"raw_undecoded"` event (reason + hex snippet) and forwarding continues untouched.
//!
//! The optional A2S query-port proxy rewrites **only** the 2-byte EDF `gamePort` field of
//! `A2S_INFO` replies to the proxy's game listen port, so a stock client that learns the game
//! port from `A2S_INFO` routes seamlessly through the proxy with zero client hacks.
//!
//! Recorded traces feed the canonical semantic differential in [`crate::wire_diff`] and the
//! headless loopback replay in [`replay_trace`] (C2S datagrams are recorded verbatim as
//! `"kind":"datagram"` events so a golden C2S stream can be re-sent to any server).

pub mod gameplay;
mod passive_decode;
mod recorded_rpc;

use crate::actor_channel::{ActorSpawnHeader, ContentBlockHeader};
use crate::bitstream::BitReader;
use crate::control::ControlMessage;
use crate::gen_layouts::find_gen_class;
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use crate::packet::{Bunch, ChannelType, NetConnection, parse_ark_preconnect};
use crate::replayout::{ClassNetCache, PropValue, RepLayout};
use crate::sns::{SnsInbound, SnsTransport, parse_challenge_reply, parse_connect_ok};
use crate::stock_layouts::find_stock_class;
use crate::trace::hex_prefix;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::{SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Direction of a sniffed datagram relative to the proxy (client -> server or server -> client).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WireDir {
    /// Client -> server (the direction stock `ShooterGame.exe` sends `Server*` RPCs).
    C2S,
    /// Server -> client (the direction stock/ark server sends spawns, props, `Client*` RPCs).
    S2C,
}

impl WireDir {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::C2S => "C2S",
            Self::S2C => "S2C",
        }
    }

    pub fn from_str_tag(s: &str) -> Option<Self> {
        match s {
            "C2S" => Some(Self::C2S),
            "S2C" => Some(Self::S2C),
            _ => None,
        }
    }
}

/// JSON-native scalar/container value used for recorded property and RPC-argument values.
#[derive(Clone, Debug, PartialEq)]
pub enum WireValue {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    /// A NetGUID (dynamic values differ per run; the semantic diff normalizes these away).
    Guid(u32),
    Array(Vec<WireValue>),
}

impl WireValue {
    /// Converts a decoded `FRepLayout`/RPC [`PropValue`] into its JSON recording form.
    pub fn from_prop(v: &PropValue) -> Self {
        match v {
            PropValue::Bool(b) => Self::Bool(*b),
            PropValue::Byte(b) => Self::Int(i64::from(*b)),
            PropValue::Int8(b) => Self::Int(i64::from(*b)),
            PropValue::Int16(b) => Self::Int(i64::from(*b)),
            PropValue::Int32(b) => Self::Int(i64::from(*b)),
            PropValue::Int64(b) => Self::Int(*b),
            PropValue::UInt16(b) => Self::UInt(u64::from(*b)),
            PropValue::UInt32(b) => Self::UInt(u64::from(*b)),
            PropValue::UInt64(b) => Self::UInt(*b),
            PropValue::Float(f) => Self::Float(f64::from(*f)),
            PropValue::Double(f) => Self::Float(*f),
            PropValue::Name(crate::bitstream::NetName::Hardcoded(i)) => Self::Str(format!("#{i}")),
            PropValue::Name(crate::bitstream::NetName::Dynamic { name, number }) => {
                Self::Str(format!("{name}_{number}"))
            }
            PropValue::Str(s) => Self::Str(s.clone()),
            PropValue::Object(g) | PropValue::NetworkGuid(g) => Self::Guid(g.0),
            PropValue::Vector(v) => Self::Array(vec![
                Self::Float(f64::from(v.x)),
                Self::Float(f64::from(v.y)),
                Self::Float(f64::from(v.z)),
            ]),
            PropValue::Vector2D(x, y) => {
                Self::Array(vec![Self::Float(f64::from(*x)), Self::Float(f64::from(*y))])
            }
            PropValue::Rotator(r) => Self::Array(vec![
                Self::Float(f64::from(r.pitch)),
                Self::Float(f64::from(r.yaw)),
                Self::Float(f64::from(r.roll)),
            ]),
            PropValue::Struct(vals) | PropValue::Array(vals) => {
                Self::Array(vals.iter().map(Self::from_prop).collect())
            }
            other => Self::Str(format!("{other:?}")),
        }
    }

    /// Serializes compactly (numbers keep full `f64` precision so the diff sees recorded values).
    pub fn to_json(&self, out: &mut String) {
        match self {
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Int(v) => {
                let _ = write!(out, "{v}");
            }
            Self::UInt(v) => {
                let _ = write!(out, "{v}");
            }
            Self::Float(f) => {
                if f.is_finite() {
                    // Wire floats originate as f32; render the f32 shortest form when the
                    // value is exactly an f32 (27.4, not 27.399999618530273), else f64 shortest.
                    let f32v = *f as f32;
                    if f64::from(f32v) == *f {
                        let _ = write!(out, "{f32v}");
                    } else {
                        let _ = write!(out, "{f}");
                    }
                } else {
                    out.push_str("null");
                }
            }
            Self::Str(s) => {
                out.push('"');
                push_json_escaped(out, s);
                out.push('"');
            }
            Self::Guid(g) => {
                let _ = write!(out, "\"guid:{g}\"");
            }
            Self::Array(vals) => {
                out.push('[');
                for (i, v) in vals.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.to_json(out);
                }
                out.push(']');
            }
        }
    }

    /// Short human-readable rendering for diff reports.
    pub fn display_short(&self) -> String {
        let mut s = String::new();
        self.to_json(&mut s);
        if s.chars().count() > 64 {
            s.truncate(64);
            s.push('~');
        }
        s
    }

    /// Approximate equality for the semantic diff: floats within `eps` (absolute) or `1e-3`
    /// relative, arrays element-wise, NetGUIDs always equal (normalized), else exact.
    pub fn approx_eq(&self, other: &Self, eps: f64) -> bool {
        match (self, other) {
            (Self::Float(a), Self::Float(b)) => {
                (a - b).abs() <= eps || (a - b).abs() <= 1e-3 * a.abs().max(b.abs())
            }
            (Self::Int(a), Self::Float(b)) | (Self::Float(b), Self::Int(a)) => {
                (*a as f64 - *b).abs() <= eps
            }
            (Self::UInt(a), Self::Float(b)) | (Self::Float(b), Self::UInt(a)) => {
                (*a as f64 - *b).abs() <= eps
            }
            (Self::Int(a), Self::UInt(b)) => *a >= 0 && (*a as u64) == *b,
            (Self::UInt(a), Self::Int(b)) => *b >= 0 && *a == (*b as u64),
            (Self::Array(a), Self::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.approx_eq(y, eps))
            }
            (Self::Guid(_), Self::Guid(_)) => true,
            _ => self == other,
        }
    }
}

/// One semantically decoded wire event (one JSONL line in a `.wire.jsonl` golden trace).
#[derive(Clone, Debug, PartialEq)]
pub struct WireEvent {
    pub t_ms: u64,
    pub dir: WireDir,
    /// `control` | `spawn` | `subobject` | `props` | `rpc` | `datagram` | `preconnect` | `a2s` |
    /// `sns` | `other` | `raw_undecoded`.
    pub kind: String,
    pub peer: Option<String>,
    pub ch_index: Option<u32>,
    pub ch_type: Option<String>,
    /// Target object NetGUID (actor for actor blocks, subobject for subobject blocks).
    pub guid: Option<u32>,
    /// Root actor NetGUID of the channel (for subobject blocks).
    pub actor_guid: Option<u32>,
    /// Canonical root-actor class short name (e.g. `ShooterCharacter`, `Ptero_Character_BP_C`).
    pub actor: Option<String>,
    /// Canonical target identity: actor class, or `ActorClass/SubobjectName` for subobjects.
    pub target: Option<String>,
    /// Spawn archetype class / subobject class short name, when known.
    pub class: Option<String>,
    /// Control opcode name, RPC function name, or subobject name.
    pub name: Option<String>,
    /// Decoded `FRepLayout` property deltas (`name -> value`, arrays expanded as `Name[i]`).
    pub props: Vec<(String, WireValue)>,
    /// Decoded RPC arguments (`param_name -> value`).
    pub args: Vec<(String, WireValue)>,
    /// Exact typed inputs retained only in memory when replaying original packets.
    pub(crate) typed_args: Option<Vec<PropValue>>,
    pub detail: Option<String>,
    pub error: Option<String>,
    /// Lowercase hex (verbatim datagram bytes for `datagram` events, snippet otherwise).
    pub hex: Option<String>,
    pub bytes: usize,
}

impl WireEvent {
    pub fn new(t_ms: u64, dir: WireDir, kind: impl Into<String>) -> Self {
        Self {
            t_ms,
            dir,
            kind: kind.into(),
            peer: None,
            ch_index: None,
            ch_type: None,
            guid: None,
            actor_guid: None,
            actor: None,
            target: None,
            class: None,
            name: None,
            props: Vec::new(),
            args: Vec::new(),
            typed_args: None,
            detail: None,
            error: None,
            hex: None,
            bytes: 0,
        }
    }

    /// Serializes this event as one compact single-line JSON object.
    pub fn to_json_line(&self) -> String {
        let mut s = String::with_capacity(256);
        let _ = write!(s, "{{\"t_ms\":{},\"dir\":\"{}\",\"kind\":\"", self.t_ms, self.dir.as_str());
        push_json_escaped(&mut s, &self.kind);
        s.push('"');
        if let Some(peer) = &self.peer {
            s.push_str(",\"peer\":\"");
            push_json_escaped(&mut s, peer);
            s.push('"');
        }
        if let Some(ch) = self.ch_index {
            let _ = write!(s, ",\"ch_index\":{ch}");
        }
        if let Some(ct) = &self.ch_type {
            s.push_str(",\"ch_type\":\"");
            push_json_escaped(&mut s, ct);
            s.push('"');
        }
        if let Some(g) = self.guid {
            let _ = write!(s, ",\"guid\":{g}");
        }
        if let Some(g) = self.actor_guid {
            let _ = write!(s, ",\"actor_guid\":{g}");
        }
        if let Some(a) = &self.actor {
            s.push_str(",\"actor\":\"");
            push_json_escaped(&mut s, a);
            s.push('"');
        }
        if let Some(t) = &self.target {
            s.push_str(",\"target\":\"");
            push_json_escaped(&mut s, t);
            s.push('"');
        }
        if let Some(c) = &self.class {
            s.push_str(",\"class\":\"");
            push_json_escaped(&mut s, c);
            s.push('"');
        }
        if let Some(n) = &self.name {
            s.push_str(",\"name\":\"");
            push_json_escaped(&mut s, n);
            s.push('"');
        }
        if !self.props.is_empty() {
            s.push_str(",\"props\":{");
            for (i, (k, v)) in self.props.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push('"');
                push_json_escaped(&mut s, k);
                s.push_str("\":");
                v.to_json(&mut s);
            }
            s.push('}');
        }
        if !self.args.is_empty() {
            s.push_str(",\"args\":{");
            for (i, (k, v)) in self.args.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push('"');
                push_json_escaped(&mut s, k);
                s.push_str("\":");
                v.to_json(&mut s);
            }
            s.push('}');
        }
        if let Some(d) = &self.detail {
            s.push_str(",\"detail\":\"");
            push_json_escaped(&mut s, d);
            s.push('"');
        }
        if let Some(e) = &self.error {
            s.push_str(",\"error\":\"");
            push_json_escaped(&mut s, e);
            s.push('"');
        }
        if let Some(h) = &self.hex {
            s.push_str(",\"hex\":\"");
            push_json_escaped(&mut s, h);
            s.push('"');
        }
        if self.bytes > 0 {
            let _ = write!(s, ",\"bytes\":{}", self.bytes);
        }
        s.push('}');
        s
    }
}

/// Live decode-coverage tally for a sniffing session.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DecodeStats {
    pub total_datagrams: u64,
    pub total_bunches: u64,
    pub decoded_bunches: u64,
    pub undecoded_bunches: u64,
    /// SNS-unwrapped inner UE4 payloads.
    pub sns_payloads: u64,
    /// Raw (non-SNS) UE4 datagrams fed to the packet decoder.
    pub raw_datagrams: u64,
}

impl DecodeStats {
    /// `decoded_bunches / total_bunches * 100` (100.0 when no bunches were seen yet).
    pub fn decode_pct(&self) -> f64 {
        if self.total_bunches == 0 {
            100.0
        } else {
            self.decoded_bunches as f64 * 100.0 / self.total_bunches as f64
        }
    }

    pub fn add(&mut self, other: &DecodeStats) {
        self.total_datagrams += other.total_datagrams;
        self.total_bunches += other.total_bunches;
        self.decoded_bunches += other.decoded_bunches;
        self.undecoded_bunches += other.undecoded_bunches;
        self.sns_payloads += other.sns_payloads;
        self.raw_datagrams += other.raw_datagrams;
    }
}

/// Sink for decoded [`WireEvent`]s (file JSONL, in-memory capture, or discard).
pub trait WireEventSink: Send + Sync {
    fn record(&self, event: &WireEvent);
}

/// Line-flushing JSONL file sink (`.wire.jsonl` golden traces).
pub struct JsonlWireSink {
    writer: Mutex<BufWriter<File>>,
}

impl JsonlWireSink {
    pub fn create(path: &Path) -> Result<Arc<Self>, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create wire trace dir {}: {e}", parent.display()))?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|e| format!("open wire trace {}: {e}", path.display()))?;
        Ok(Arc::new(Self {
            writer: Mutex::new(BufWriter::new(file)),
        }))
    }
}

impl WireEventSink for JsonlWireSink {
    fn record(&self, event: &WireEvent) {
        if let Ok(mut guard) = self.writer.lock() {
            let _ = writeln!(guard, "{}", event.to_json_line());
            let _ = guard.flush();
        }
    }
}

/// In-memory event capture (tests, replay).
#[derive(Default)]
pub struct VecWireSink {
    pub events: Mutex<Vec<WireEvent>>,
}

impl VecWireSink {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn snapshot(&self) -> Vec<WireEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn to_jsonl(&self) -> String {
        let mut s = String::new();
        if let Ok(guard) = self.events.lock() {
            for e in guard.iter() {
                s.push_str(&e.to_json_line());
                s.push('\n');
            }
        }
        s
    }
}

impl WireEventSink for VecWireSink {
    fn record(&self, event: &WireEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event.clone());
        }
    }
}

/// Discards every event (relay-only mode).
pub struct NullWireSink;

impl WireEventSink for NullWireSink {
    fn record(&self, _event: &WireEvent) {}
}

/// Appends `s` JSON-escaped (without surrounding quotes) to `out`.
pub(crate) fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// Last dotted segment of a UE4 object path, with any `Default__` archetype prefix stripped
/// (`/Script/ShooterGame.Default__ShooterCharacter` -> `ShooterCharacter`).
pub fn short_class_name(path: &str) -> String {
    let last = path.rsplit(['.', ':']).next().unwrap_or(path);
    last.strip_prefix("Default__").unwrap_or(last).to_string()
}

/// Heuristic component-class resolution for stably-named subobjects, whose wire header carries
/// only the component *instance* name (`MyCharacterStatusComponent`, `CharMoveComp`, ...).
fn component_class_for_instance(instance_name: &str) -> Option<&'static str> {
    if instance_name.contains("CharacterStatus") {
        Some("PrimalCharacterStatusComponent")
    } else if instance_name.contains("HierarchicalInstancedStaticMeshComponent") {
        Some("HierarchicalInstancedStaticMeshComponent")
    } else if instance_name.contains("InstancedStaticMeshComponent") {
        Some("InstancedStaticMeshComponent")
    } else if instance_name.contains("InventoryComponent") || instance_name.contains("PrimalInventory") {
        Some("PrimalInventoryComponent")
    } else if instance_name == "Digestion_Inventory"
        || instance_name == "BaseInventory"
        || instance_name.ends_with("_Inventory")
    {
        // Real Stock instance names on the v361.7 trace (`Digestion_Inventory`,
        // `BaseInventory`): PrimalInventoryComponent subobjects whose wire
        // header carries only the instance name.
        Some("PrimalInventoryComponent")
    } else if instance_name.contains("MovementComponent") || instance_name.contains("CharMoveComp") {
        Some("CharacterMovementComponent")
    } else {
        None
    }
}

#[derive(Clone, Debug)]
struct ChannelInfo {
    actor_guid: NetworkGuid,
    /// Canonical root-actor class short name (empty until the spawn bunch is decoded).
    actor_class: String,
    /// Spawn archetype NetGUID, kept so a class whose path was not yet exported
    /// at spawn time (empty `actor_class`) can be re-resolved once a later
    /// export block lands in the cache (Stage 149-C).
    archetype_guid: NetworkGuid,
}

fn channel_actor_class(
    cache: &NetGuidCache,
    level_classes: &mut ark_package::level::LevelClasses,
    actor: NetworkGuid,
    archetype: NetworkGuid,
) -> Option<String> {
    if archetype.is_valid() {
        return cache.full_path(archetype).map(|path| short_class_name(&path));
    }
    if !actor.is_static() {
        return None;
    }
    let mut outer = actor;
    for _ in 0..16 {
        let entry = cache.get(outer)?;
        if entry.outer.is_valid() {
            outer = entry.outer;
        } else {
            let path = cache.full_path(actor)?;
            return level_classes.class_for(&path, entry.package_guid?.to_bytes()).map(str::to_owned);
        }
    }
    None
}

/// Native stock parent for a Blueprint class absent from the generated table, by name pattern:
/// dino character BPs -> `PrimalDinoCharacter`, the player-controller BP ->
/// `ShooterPlayerController`, player pawns -> `ShooterCharacter`, weapons -> `ShooterWeapon`.
pub(crate) fn fallback_parent_class(class_name: &str) -> Option<&'static str> {
    if class_name.contains("PlayerController") {
        Some("ShooterPlayerController")
    } else if class_name.contains("PlayerPawn") {
        Some("ShooterCharacter")
    } else if class_name.starts_with("SupplyCrate") {
        Some("PrimalStructureItemContainer_SupplyCrate")
    } else if class_name.starts_with("MatineeActor") {
        Some("MatineeActor")
    } else if class_name.starts_with("DroppedItem") {
        Some("DroppedItem")
    } else if class_name.starts_with("SimpleBed_") {
        // Bed extends Seating, adding handles 80..83 including NextAllowedUseTime.
        Some("PrimalStructureBed")
    } else if matches!(class_name, "MortarAndPestle_C" | "BeaverDam_C" | "StandingTorch_C") {
        Some("PrimalStructureItemContainer")
    } else if let Some(parent) = crate::stock_layouts::door_piece_parent(class_name) {
        Some(parent)
    } else if class_name.starts_with("Wall_")
        || class_name.starts_with("Floor_")
        || class_name.starts_with("Ceiling_")
        // Cooked building pieces also use Material_Piece[_Variant]_C.
        // Match both tokens so items and mod classes don't acquire an
        // unrelated structure layout just because they contain "Floor".
        || class_name.strip_suffix("_C").is_some_and(|stem| {
            let mut tokens = stem.split('_');
            matches!(tokens.next(), Some("Thatch" | "Wood" | "Stone" | "Metal" | "Adobe" | "Tek"))
                && matches!(tokens.next(), Some("Floor" | "Wall" | "Ceiling"))
        })
    {
        // Structure Blueprint classes (`Wall_Stone_C`, `Floor_Stone_C`, ...)
        // inherit the native `APrimalStructure` layout (Stage 149-C).
        Some("PrimalStructure")
    } else if let Some(projectile) = crate::stock_projectile_class(class_name) {
        Some(projectile)
    } else if class_name.starts_with("Weap") {
        Some("ShooterWeapon")
    } else if class_name.contains("Character") && class_name.ends_with("_C") {
        Some("PrimalDinoCharacter")
    } else {
        None
    }
}

/// Generated inherited `ClassNetCache` for a class (or its fallback native parent), when the
/// generated table knows it — used as a retry when the stock cache lacks an RPC index.
fn gen_net_cache_for(class_name: &str) -> Option<crate::replayout::ClassNetCache> {
    let spec = find_gen_class(class_name)
        .or_else(|| fallback_parent_class(class_name).and_then(find_gen_class));
    spec.map(|s| s.build_inherited_class_net_cache())
}

/// Error reported when the stock cache lacks an RPC index and the generated-cache retry
/// resolves the index but fails on its parameters: both failures stay visible (the stock
/// "unknown index" alone would misdiagnose a resolved index as unresolved).
fn rpc_retry_error(stock_err: &str, gen_err: &str) -> String {
    format!("{stock_err}; generated-cache retry failed: {gen_err}")
}

/// Resolved `(RepLayout, ClassNetCache)` pair for one class short name.
type ResolvedClass = Arc<(Option<RepLayout>, Option<ClassNetCache>)>;

/// Resolves the stock `RepLayout` + inherited `ClassNetCache` for a class short name: exact
/// stock class first, then the generated-class superclass chain (Blueprint actors such as
/// `Ptero_Character_BP_C` inherit their native parent's layout and full RPC table).
fn resolve_class(class_cache: &mut HashMap<String, ResolvedClass>, class_name: &str) -> ResolvedClass {
    if let Some(hit) = class_cache.get(class_name) {
        return Arc::clone(hit);
    }
    if let Some(instance_class) = component_class_for_instance(class_name)
        && instance_class != class_name
    {
        let resolved = resolve_class(class_cache, instance_class);
        class_cache.insert(class_name.to_string(), Arc::clone(&resolved));
        return resolved;
    }
    let mut layout: Option<RepLayout> = None;
    let mut net_cache: Option<ClassNetCache> = None;
    if let Some(spec) = find_stock_class(class_name) {
        layout = Some(spec.build_rep_layout());
        net_cache = Some(spec.build_class_net_cache());
        // Note: do NOT prefer the generated cache here even when it has more RPCs — its
        // per-index param lists diverge from the stock spec (proven by the loopback wire
        // test), silently mis-decoding stock-indexed RPCs. The generated cache is only a
        // retry when the stock cache lacks the index entirely (see the RPC branch).
    } else if let Some(gen_spec) = find_gen_class(class_name) {
        net_cache = Some(gen_spec.build_inherited_class_net_cache());
        // Walk the superclass chain to the nearest stock class for the RepLayout.
        let mut cur = gen_spec.super_class;
        let mut guard = 0;
        while let Some(parent) = cur {
            guard += 1;
            if guard > 32 {
                break;
            }
            let parent_short = short_class_name(parent);
            if let Some(spec) = find_stock_class(&parent_short) {
                layout = Some(spec.build_rep_layout());
                break;
            }
            cur = find_gen_class(&parent_short).and_then(|g| g.super_class);
        }
    }
    // Real Stock C++ Blueprint classes missing from the generated table (most dino BPs, the
    // player-controller BP, ...): fall back to the known native parent layout/RPC table by
    // name pattern. `Dodo_Character_BP_C` (in the table) proves dino BPs inherit
    // `PrimalDinoCharacter`; a wrong guess would fail per-property decode rather than
    // silently mis-decode, and stays visible in the `raw_undecoded` histogram.
    if layout.is_none() && net_cache.is_none() {
        let parent = fallback_parent_class(class_name);
        if let Some(projectile) = crate::stock_projectile_class(class_name) {
            let resolved = resolve_class(class_cache, projectile);
            class_cache.insert(class_name.to_string(), Arc::clone(&resolved));
            return resolved;
        }
        if let Some(parent) = parent
            && let Some(spec) = find_stock_class(parent)
        {
            layout = Some(spec.build_rep_layout());
            net_cache = Some(spec.build_class_net_cache());
        }
    }
    let resolved: ResolvedClass = Arc::new((layout, net_cache));
    class_cache.insert(class_name.to_string(), Arc::clone(&resolved));
    resolved
}

/// Mutable decoder state kept disjoint from the per-direction sockets/connections so bunch
/// decoding can borrow the package map and the NetGUID cache simultaneously.
#[derive(Default)]
struct DecoderState {
    cache: NetGuidCache,
    class_cache: HashMap<String, ResolvedClass>,
    channels: HashMap<u32, ChannelInfo>,
    /// Latest decoded property values per target NetGUID (actor or subobject).
    values: HashMap<NetworkGuid, Vec<PropValue>>,
    seen_subobjects: HashSet<NetworkGuid>,
}

// The wire has no presence flag for item stats. Cache the class decision per
// connection by full export path, independently of the peer's numerical GUIDs.
#[derive(Default)]
struct ItemLayouts {
    cooked: ark_package::item_cdo::ItemCdoCache,
    decisions: HashMap<String, bool>,
    mods: HashMap<String, Option<std::path::PathBuf>>,
}

impl ItemLayouts {
    fn hint(&mut self, path: &str) -> Option<bool> {
        let (package, class) = path.split_once('.')?;
        let class = class.strip_prefix("Default__").unwrap_or(class);
        // Never turn arbitrary packet strings into filesystem paths.
        if !class.ends_with("_C") || !package.starts_with("/Game/")
            || !class.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || !package[6..].split('/').all(|part| !part.is_empty()
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b' ')))
        {
            return None;
        }
        let leaf = package.rsplit('/').next()?;
        if class.strip_suffix("_C")? != leaf { return None; }
        Some(*self.decisions.entry(path.to_owned()).or_insert_with(|| {
            self.cooked.mod_roots.clear();
            if let Some((folder,_)) = package.strip_prefix("/Game/Mods/").and_then(|p| p.split_once('/'))
                && let Some(Some(dir)) = self.mods.get(&folder.to_ascii_lowercase())
            {
                self.cooked.mod_roots.push(dir.clone());
            }
            self.cooked.exported_item_stats(package, class)
                .unwrap_or_else(|| ark_package::item_cdo::heuristic_use_item_stats_for_class(class))
        }))
    }
}

/// Passive per-connection UE 4.5 decoder: turns copied wire datagrams (either direction) into
/// semantic [`WireEvent`]s without ever touching the forwarded stream.
pub struct PassiveDecoder {
    recorded_rpcs: HashMap<String,ClassNetCache>,
    item_layouts: ItemLayouts,
    level_classes: ark_package::level::LevelClasses,
    state: DecoderState,
    pm_c2s: PackageMapClient,
    pm_s2c: PackageMapClient,
    conn_c2s: NetConnection,
    conn_s2c: NetConnection,
    sns_c2s: SnsTransport,
    sns_s2c: SnsTransport,
    /// Masked 31-bit `PerPacketTinyToken` learned from the C2S ARK preconnect packet.
    c2s_tiny_token: Option<u32>,
    /// True once a C2S SNS Challenge/Connect handshake was observed on this session; gates
    /// S2C `0x20..=0x25` classification so raw (non-SNS) UE packets whose first byte happens
    /// to fall in that range are never swallowed as SNS controls.
    sns_handshake_seen: bool,
    raw_session: bool,
    pub record_datagrams: bool,
    record_packets: bool,
}

impl PassiveDecoder {
    pub fn new() -> Self {
        Self {
            recorded_rpcs: HashMap::new(),
            item_layouts: {
                let mut layouts = ItemLayouts::default();
                if let Some(root) = std::env::var_os("OPENARK_CONTENT_DIR").filter(|r| !r.is_empty()) {
                    layouts.mods = ark_package::item_cdo::ItemCdoCache::recording_roots(std::path::Path::new(&root));
                    layouts.cooked.content_roots.push(root.into());
                }
                layouts
            },
            level_classes: Default::default(),
            state: DecoderState::default(),
            pm_c2s: PackageMapClient::new(),
            pm_s2c: PackageMapClient::new(),
            // Stock pairing: the proxy receives C2S exactly like a stock server
            // (`recv_ark_ack_hash = true`) and S2C exactly like a stock client
            // (`send_ark_ack_hash = true` on the peer, so the recv side is hash-free).
            conn_c2s: NetConnection::new_ark_server(),
            conn_s2c: NetConnection::new_ark_client(),
            sns_c2s: SnsTransport::new(0),
            sns_s2c: SnsTransport::new(0),
            c2s_tiny_token: None,
            sns_handshake_seen: false,
            raw_session: false,
            record_datagrams: true,
            record_packets: false,
        }
    }

    pub fn set_level_content(&mut self, content: &Path, supplement: Option<&Path>) {
        self.level_classes = ark_package::level::LevelClasses::new(content, supplement);
    }

    /// Observes one copied wire datagram. Never panics and never blocks the relay: every failure
    /// path degrades to a `raw_undecoded`/`sns` event plus a stats increment.
    pub fn observe(
        &mut self,
        dir: WireDir,
        raw: &[u8],
        sns_peer: SocketAddr,
        t_ms: u64,
        stats: &mut DecodeStats,
        events: &mut Vec<WireEvent>,
    ) {
        stats.total_datagrams += 1;
        let now_secs = t_ms as f64 / 1000.0;
        if self.record_datagrams && raw.len() <= 65_536 {
            let mut ev = WireEvent::new(t_ms, dir, "datagram");
            ev.peer = Some(sns_peer.to_string());
            ev.bytes = raw.len();
            ev.hex = Some(hex_prefix(raw, raw.len()));
            events.push(ev);
        }
        if let Some(pre) = parse_ark_preconnect(raw) {
            if dir == WireDir::C2S && !self.sns_handshake_seen { self.raw_session = true; }
            if dir == WireDir::C2S && pre.tiny_token != 0 {
                self.c2s_tiny_token = Some(pre.tiny_token & 0x7FFF_FFFF);
                self.conn_c2s.using_per_packet_tiny_token = true;
            }
            let mut ev = WireEvent::new(t_ms, dir, "preconnect");
            ev.bytes = raw.len();
            ev.hex = Some(hex_prefix(raw, 32));
            events.push(ev);
            return;
        }
        if raw.len() >= 4 && raw[..4] == [0xFF, 0xFF, 0xFF, 0xFF] {
            let mut ev = WireEvent::new(t_ms, dir, "a2s");
            ev.bytes = raw.len();
            ev.hex = Some(hex_prefix(raw, 32));
            events.push(ev);
            return;
        }
        // Once raw preconnect established framing, the low packet-id byte
        // cycles through every SNS opcode. Do not reinterpret it as transport.
        if self.raw_session {
            stats.raw_datagrams += 1;
            self.feed_ue(dir, raw, t_ms, stats, events);
            return;
        }
        // SNS control packets (`0x20..=0x25`) are NEVER fed to the UE4 packet decoder: a stray
        // control byte parsed as a UE packet would poison `in_packet_id` and silently drop every
        // subsequent real bunch. C2S `0x20`/`0x22` still go through `handle_inbound` below so the
        // mirror session is built from the client's own handshake.
        if !raw.is_empty() && (0x20..=0x25).contains(&raw[0]) {
            // Strong SNS evidence: a seen C2S handshake on this session, or a control packet
            // that fully parses as ChallengeReply/ConnectOK (protocol_version == 5). Raw UE
            // packets can start with bytes in this range and must fall through untouched.
            let strong_parse = match raw[0] {
                0x21 => parse_challenge_reply(raw).is_some(),
                0x23 => parse_connect_ok(raw).is_some(),
                _ => false,
            };
            let is_sns_control = self.sns_handshake_seen || strong_parse;
            let handled = match dir {
                WireDir::S2C if is_sns_control => {
                    self.sns_handshake_seen = true;
                    let (kind, detail) = sns_control_detail(raw);
                    let mut ev = WireEvent::new(t_ms, dir, "sns");
                    ev.name = Some(kind.to_string());
                    ev.detail = Some(detail);
                    ev.bytes = raw.len();
                    events.push(ev);
                    true
                }
                WireDir::C2S if matches!(raw[0], 0x21 | 0x23) && strong_parse => {
                    let (kind, detail) = sns_control_detail(raw);
                    let mut ev = WireEvent::new(t_ms, dir, "sns");
                    ev.name = Some(kind.to_string());
                    ev.detail = Some(detail);
                    ev.bytes = raw.len();
                    events.push(ev);
                    true
                }
                _ => false,
            };
            if handled {
                return;
            }
        }
        // SNS unwrap for data frames in BOTH directions via a primed mirror transport: the real
        // peer's `to_conn_id` (server-assigned on C2S, client-assigned on S2C) is patched on the
        // *sniffed copy only* to the mirror session id; forwarded bytes are never touched.
        let inbound = match dir {
            WireDir::C2S => self.sniff_sns_data(WireDir::C2S, sns_peer, raw, now_secs),
            WireDir::S2C => self.sniff_sns_data(WireDir::S2C, sns_peer, raw, now_secs),
        };
        match inbound {
            SnsInbound::PassThroughRaw => {
                // Repeated SNS close frames arrive after the transport removed the
                // session, so they pass through instead of returning Control. On an
                // established SNS session they are transport frames, not UE packets:
                // feeding one to the packet decoder misreports its zero padding as a
                // missing trailing termination bit.
                if let Some(kind) = passive_decode::repeated_sns_close_kind(raw, self.sns_handshake_seen) {
                    let mut ev = WireEvent::new(t_ms, dir, "sns");
                    ev.name = Some(kind.to_string());
                    ev.detail = Some(format!(
                        "peer={sns_peer} bytes={} (repeat; no live SNS session)",
                        raw.len()
                    ));
                    ev.bytes = raw.len();
                    events.push(ev);
                } else {
                    stats.raw_datagrams += 1;
                    self.feed_ue(dir, raw, t_ms, stats, events);
                }
            }
            SnsInbound::Control { kind, detail, .. } => {
                if dir == WireDir::C2S
                    && matches!(
                        kind,
                        "sns_challenge_request"
                            | "sns_connect_request"
                            | "sns_connection_closed"
                            | "sns_no_connection"
                    )
                {
                    self.sns_handshake_seen = true;
                }
                let mut ev = WireEvent::new(t_ms, dir, "sns");
                ev.name = Some(kind.to_string());
                ev.detail = Some(detail);
                ev.bytes = raw.len();
                events.push(ev);
            }
            SnsInbound::Data { payloads, warning, .. } => {
                if let Some(warning) = warning {
                    let mut ev = WireEvent::new(t_ms, dir, "sns");
                    ev.name = Some("sns_data_warning".to_string());
                    ev.error = Some(warning);
                    events.push(ev);
                }
                for payload in &payloads {
                    stats.sns_payloads += 1;
                    self.feed_ue(dir, payload, t_ms, stats, events);
                }
            }
        }
    }

    /// SNS sniffing via a primed mirror transport for one direction (see [`Self::observe`]).
    /// C2S `0x20`/`0x22` handshake packets are handed to the mirror so it builds the session from
    /// the client's own bytes; data frames get their `to_conn_id` patched on the sniffed copy.
    fn sniff_sns_data(&mut self, dir: WireDir, peer: SocketAddr, raw: &[u8], now_secs: f64) -> SnsInbound {
        if raw.is_empty() {
            return SnsInbound::PassThroughRaw;
        }
        let transport = match dir {
            WireDir::C2S => &mut self.sns_c2s,
            WireDir::S2C => &mut self.sns_s2c,
        };
        if (0x20..=0x25).contains(&raw[0]) {
            return transport.handle_inbound(peer, raw, now_secs);
        }
        if (raw[0] & 0x80) == 0 {
            return SnsInbound::PassThroughRaw;
        }
        if transport.session(&peer).is_none() {
            let _ = transport.handle_inbound(peer, &synthetic_connect_request(), now_secs);
        }
        let Some(sess) = transport.session(&peer) else {
            return SnsInbound::PassThroughRaw;
        };
        let want_conn = sess.server_conn_id;
        let mut patched = raw.to_vec();
        if patched.len() >= 5 {
            patched[1..5].copy_from_slice(&want_conn.to_le_bytes());
        }
        transport.handle_inbound(peer, &patched, now_secs)
    }

    fn feed_ue(
        &mut self,
        dir: WireDir,
        payload: &[u8],
        t_ms: u64,
        stats: &mut DecodeStats,
        events: &mut Vec<WireEvent>,
    ) {
        let now_secs = t_ms as f64 / 1000.0;
        // Stock C2S UE packets carry a 4-byte `PerPacketTinyToken` prefix, armed by the
        // 156-byte ARK preconnect packet (often SNS-wrapped, so check the unwrapped payload):
        // magic at `0x40`, token at `0x84` (high-bit copy at offset 0). Never guess-arm from a
        // bare payload prefix — that would mis-strip raw loopback packets.
        if dir == WireDir::C2S {
            if let Some(pre) = parse_ark_preconnect(payload) {
                let token = if pre.tiny_token != 0 {
                    pre.tiny_token & 0x7FFF_FFFF
                } else if payload.len() >= 4 {
                    u32::from_le_bytes(payload[0..4].try_into().unwrap()) & 0x7FFF_FFFF
                } else {
                    0
                };
                if token != 0 {
                    self.c2s_tiny_token = Some(token);
                    self.conn_c2s.using_per_packet_tiny_token = true;
                }
                let mut ev = WireEvent::new(t_ms, dir, "preconnect");
                ev.bytes = payload.len();
                ev.hex = Some(hex_prefix(payload, 32));
                events.push(ev);
                return;
            }
            if let Some(token) = self.c2s_tiny_token
                && payload.len() >= 4
                && (u32::from_le_bytes(payload[0..4].try_into().unwrap()) & 0x7FFF_FFFF) == token
            {
                self.conn_c2s.using_per_packet_tiny_token = true;
            }
        }
        // A failed parse must never poison `in_packet_id` (later packets would be dropped as
        // duplicates); restore it so one bad native datagram cannot stall the whole session.
        let saved_in_packet_id = match dir {
            WireDir::C2S => self.conn_c2s.in_packet_id,
            WireDir::S2C => self.conn_s2c.in_packet_id,
        };
        let result = match dir {
            WireDir::C2S => self.conn_c2s.received_packet(payload, now_secs),
            WireDir::S2C => self.conn_s2c.received_packet(payload, now_secs),
        };
        match result {
            Ok(res) => {
                // A transport datagram can contain several UE packets. Keep the
                // boundary even on ACK-only packets and before decoding bunches.
                if self.record_packets && res.packet_id > saved_in_packet_id {
                    let mut packet = WireEvent::new(t_ms, dir, "packet");
                    packet.bytes = payload.len();
                    packet.args.push(("id".into(), WireValue::Int(res.packet_id.into())));
                    let acks = res.acked_packets.iter().map(|&id| WireValue::Int(id.into())).collect();
                    packet.args.push(("acks".into(), WireValue::Array(acks)));
                    events.push(packet);
                }
                for bunch in &res.delivered_bunches {
                    stats.total_bunches += 1;
                    let (mut evs, full) = self.decode_bunch(dir, bunch, t_ms, payload);
                    if full {
                        stats.decoded_bunches += 1;
                    } else {
                        stats.undecoded_bunches += 1;
                    }
                    events.append(&mut evs);
                }
            }
            Err(e) => {
                match dir {
                    WireDir::C2S => self.conn_c2s.in_packet_id = saved_in_packet_id,
                    WireDir::S2C => self.conn_s2c.in_packet_id = saved_in_packet_id,
                }
                stats.total_bunches += 1;
                stats.undecoded_bunches += 1;
                let mut ev = WireEvent::new(t_ms, dir, "raw_undecoded");
                ev.error = Some(format!("packet decode failed: {e}"));
                ev.bytes = payload.len();
                ev.hex = Some(hex_prefix(payload, 32));
                events.push(ev);
            }
        }
    }

    /// Semantically decodes one delivered bunch. Returns `(events, fully_decoded)`; a partially
    /// decoded bunch still yields its good events plus a `raw_undecoded` event for the bad block.
    fn decode_bunch(
        &mut self,
        dir: WireDir,
        bunch: &Bunch,
        t_ms: u64,
        packet: &[u8],
    ) -> (Vec<WireEvent>, bool) {
        let mut events: Vec<WireEvent> = Vec::new();
        let mut full = true;
        let ch_type_name = match bunch.ch_type {
            ChannelType::Control => "Control",
            ChannelType::Actor => "Actor",
            ChannelType::File => "File",
            ChannelType::Voice => "Voice",
            ChannelType::None => "None",
        };

        if bunch.ch_type == ChannelType::Control {
            match ControlMessage::decode_bunch(bunch) {
                Ok(msgs) => {
                    for msg in &msgs {
                        let mut ev = WireEvent::new(t_ms, dir, "control");
                        ev.ch_index = Some(bunch.ch_index);
                        ev.ch_type = Some(ch_type_name.to_string());
                        ev.name = Some(msg.name().to_string());
                        ev.detail = Some(msg.trace_detail());
                        events.push(ev);
                    }
                    return (events, true);
                }
                Err(e) => {
                    events.push(raw_event(t_ms, dir, bunch, ch_type_name, &bunch.data, &format!("control decode failed: {e}")));
                    return (events, false);
                }
            }
        }

        if bunch.ch_type != ChannelType::Actor {
            let mut ev = WireEvent::new(t_ms, dir, "other");
            ev.ch_index = Some(bunch.ch_index);
            ev.ch_type = Some(ch_type_name.to_string());
            ev.bytes = bunch.data.len();
            ev.hex = Some(hex_prefix(&bunch.data, 32));
            events.push(ev);
            return (events, true);
        }

        // Actor channel: exports -> (spawn) -> content blocks. Split the borrows so the
        // package map, NetGUID cache and class-resolution cache can be used together.
        let Self {
            state,
            pm_c2s,
            pm_s2c,
            level_classes,
            ..
        } = self;
        let DecoderState {
            cache,
            class_cache,
            channels,
            values,
            seen_subobjects,
        } = state;
        let pm: &mut PackageMapClient = if dir == WireDir::C2S { pm_c2s } else { pm_s2c };

        let mut r = match bunch.reader() {
            Ok(r) => r,
            Err(e) => {
                events.push(raw_event(t_ms, dir, bunch, ch_type_name, packet, &e));
                return (events, false);
            }
        };
        if bunch.has_guids {
            let exports = match pm.read_export_block(&mut r, cache) {
                Ok(exports) => exports,
                Err(e) => {
                    events.push(raw_event(t_ms, dir, bunch, ch_type_name, &bunch.data,
                        &format!("NetGUID export block decode failed: {e}")));
                    return (events, false);
                }
            };
            if dir == WireDir::S2C {
                for guid in exports {
                    if let Some(path) = cache.full_path(guid)
                        && let Some(stats) = self.item_layouts.hint(&path)
                    {
                        pm.set_item_stats_hint(guid, stats);
                    }
                }
            }
        }
        if bunch.has_must_be_mapped_guids {
            match r.read_u16() {
                Ok(count) => {
                    for _ in 0..count {
                        let _ = r.read_u32();
                    }
                }
                Err(_) => full = false,
            }
        }

        let mut actor_guid = channels
            .get(&bunch.ch_index)
            .map(|c| c.actor_guid)
            .unwrap_or(NetworkGuid::INVALID);
        if bunch.open {
            match ActorSpawnHeader::read_from(&mut r, pm, cache) {
                Ok(spawn) => {
                    actor_guid = spawn.actor_guid;
                    let actor_class = channel_actor_class(cache, level_classes, actor_guid, spawn.archetype_guid)
                        .unwrap_or_default();
                    channels.insert(
                        bunch.ch_index,
                        ChannelInfo {
                            actor_guid,
                            actor_class: actor_class.clone(),
                            archetype_guid: spawn.archetype_guid,
                        },
                    );
                    let mut ev = WireEvent::new(t_ms, dir, "spawn");
                    ev.ch_index = Some(bunch.ch_index);
                    ev.ch_type = Some(ch_type_name.to_string());
                    ev.guid = Some(actor_guid.0);
                    ev.actor_guid = Some(actor_guid.0);
                    ev.actor = non_empty(&actor_class);
                    ev.target = non_empty(&actor_class);
                    ev.class = non_empty(&actor_class);
                    if let (Some(loc), Some(vel)) = (spawn.location, spawn.velocity) {
                        ev.detail = Some(format!(
                            "loc=[{:.1},{:.1},{:.1}] vel=[{:.1},{:.1},{:.1}]",
                            loc.x, loc.y, loc.z, vel.x, vel.y, vel.z
                        ));
                    }
                    append_object_path(&mut ev.detail, cache, actor_guid);
                    events.push(ev);
                }
                Err(e) => {
                    events.push(raw_event(
                        t_ms,
                        dir,
                        bunch,
                        ch_type_name,
                        &bunch.data,
                        &format!("actor spawn decode failed: {e}"),
                    ));
                    return (events, false);
                }
            }
        }

        let mut actor_class = channels
            .get(&bunch.ch_index)
            .map(|c| c.actor_class.clone())
            .unwrap_or_default();
        if actor_class.is_empty()
            && let Some(info) = channels.get_mut(&bunch.ch_index)
            && let Some(class) = channel_actor_class(cache, level_classes, info.actor_guid, info.archetype_guid)
        {
            actor_class = class;
            info.actor_class.clone_from(&actor_class);
        }
        // Full archetype path (e.g. `/Game/Mods/...`) for precise missing-schema
        // classification of the channel's own actor blocks.
        let actor_archetype_path = channels
            .get(&bunch.ch_index)
            .filter(|info| info.archetype_guid.is_valid())
            .and_then(|info| cache.full_path(info.archetype_guid));

        while r.bits_left() >= 2 {
            // Before the server exports the component, clients address it by
            // an inline name relative to the actor on this channel.
            *pm.capture_inline.get_mut() = (dir == WireDir::C2S).then(Vec::new);
            let hdr = match dir {
                WireDir::S2C => ContentBlockHeader::read_from(&mut r, actor_guid, pm, cache),
                WireDir::C2S => ContentBlockHeader::read_from_client(&mut r, actor_guid, pm, cache),
            };
            let inline_target = pm.capture_inline.get_mut().take().and_then(|mut paths| {
                let path = paths.pop()?;
                let mut reader = BitReader::new(&path, path.len()*8).ok()?;
                if reader.read_u32().ok()? != actor_guid.0 { return None; }
                let name = reader.read_fstring().ok()?;
                let class = component_class_for_instance(&name)?;
                Some((format!("{actor_class}/{name}"),class.to_owned()))
            });
            let hdr = match hdr {
                Ok(h) => h,
                Err(e) => {
                    full = false;
                    let mut ev = raw_event(
                        t_ms,
                        dir,
                        bunch,
                        ch_type_name,
                        &bunch.data,
                        &format!("content-block header decode failed: {e}"),
                    );
                    ev.actor = non_empty(&actor_class);
                    events.push(ev);
                    break;
                }
            };
            if hdr.is_deleted_subobject() {
                let mut ev = WireEvent::new(t_ms, dir, "subobject");
                ev.ch_index = Some(bunch.ch_index);
                ev.ch_type = Some(ch_type_name.to_string());
                ev.guid = Some(hdr.target_guid.0);
                ev.actor_guid = Some(actor_guid.0);
                ev.actor = non_empty(&actor_class);
                ev.name = Some("deleted".to_string());
                append_object_path(&mut ev.detail, cache, hdr.target_guid);
                events.push(ev);
                continue;
            }
            let payload_bits = match r.read_int_packed() {
                Ok(b) => b as usize,
                Err(e) => {
                    full = false;
                    events.push(raw_event(
                        t_ms,
                        dir,
                        bunch,
                        ch_type_name,
                        &bunch.data,
                        &format!("content-block length decode failed: {e}"),
                    ));
                    break;
                }
            };
            let payload = match r.read_bits(payload_bits) {
                Ok(p) => p,
                Err(e) => {
                    full = false;
                    events.push(raw_event(
                        t_ms,
                        dir,
                        bunch,
                        ch_type_name,
                        &bunch.data,
                        &format!("content-block payload decode failed: {e}"),
                    ));
                    break;
                }
            };

            // Canonical identities for this block.
            let (target_guid, target_identity, target_class) = if hdr.is_actor {
                (actor_guid, actor_class.clone(), actor_class.clone())
            } else {
                let (identity, class) = inline_target.unwrap_or_else(|| subobject_identity(cache, &actor_class, &hdr));
                (hdr.target_guid, identity, class)
            };
            let is_new_subobject = !hdr.is_actor && seen_subobjects.insert(hdr.target_guid);
            if is_new_subobject {
                let mut ev = WireEvent::new(t_ms, dir, "subobject");
                ev.ch_index = Some(bunch.ch_index);
                ev.ch_type = Some(ch_type_name.to_string());
                ev.guid = Some(hdr.target_guid.0);
                ev.actor_guid = Some(actor_guid.0);
                ev.actor = non_empty(&actor_class);
                ev.target = non_empty(&target_identity);
                ev.class = non_empty(&target_class);
                ev.name = Some(subobject_name(&target_identity));
                append_object_path(&mut ev.detail, cache, hdr.target_guid);
                events.push(ev);
            }

            let mut pr = match BitReader::new(&payload, payload_bits) {
                Ok(pr) => pr,
                Err(e) => {
                    full = false;
                    events.push(raw_event(t_ms, dir, bunch, ch_type_name, &payload, &e));
                    break;
                }
            };

            if hdr.has_rep_layout {
                let resolved = resolve_class(class_cache, if hdr.is_actor { &actor_class } else { &target_class });
                let Some(layout) = &resolved.0 else {
                    full = false;
                    let mut ev = raw_event(
                        t_ms,
                        dir,
                        bunch,
                        ch_type_name,
                        &payload,
                        &passive_decode::missing_schema_reason(
                            "RepLayout",
                            &target_class,
                            hdr.is_actor.then_some(actor_archetype_path.as_deref()).flatten(),
                        ),
                    );
                    ev.guid = Some(target_guid.0);
                    ev.actor_guid = Some(actor_guid.0);
                    ev.actor = non_empty(&actor_class);
                    ev.target = non_empty(&target_identity);
                    events.push(ev);
                    continue;
                };
                let layout = (*layout).clone();
                let vals = values
                    .entry(target_guid)
                    .or_insert_with(|| layout.default_values());
                if vals.len() != layout.properties.len() {
                    *vals = layout.default_values();
                }
                match layout.receive_properties(&mut pr, vals, pm, cache) {
                    Ok(res) => {
                        let mut ev = WireEvent::new(t_ms, dir, "props");
                        ev.ch_index = Some(bunch.ch_index);
                        ev.ch_type = Some(ch_type_name.to_string());
                        ev.guid = Some(target_guid.0);
                        ev.actor_guid = Some(actor_guid.0);
                        ev.actor = non_empty(&actor_class);
                        ev.target = non_empty(&target_identity);
                        ev.class = non_empty(&target_class);
                        for name in &res.changed_properties {
                            let Some(v) = layout.received_wire_value(vals, name) else {
                                continue;
                            };
                            match v {
                                PropValue::Array(items) => {
                                    for (i, item) in items.iter().enumerate() {
                                        ev.props.push((format!("{name}[{i}]"), WireValue::from_prop(item)));
                                    }
                                }
                                _ => ev.props.push((name.clone(), WireValue::from_prop(v))),
                            }
                        }
                        events.push(ev);
                    }
                    Err(e) => {
                        full = false;
                        let mut ev = raw_event(
                            t_ms,
                            dir,
                            bunch,
                            ch_type_name,
                            &payload,
                            &format!("RepLayout decode failed for '{target_class}': {e}"),
                        );
                        ev.guid = Some(target_guid.0);
                        ev.actor_guid = Some(actor_guid.0);
                        ev.actor = non_empty(&actor_class);
                        ev.target = non_empty(&target_identity);
                        ev.class = non_empty(&target_class);
                        events.push(ev);
                    }
                }
            } else {
                let resolved = resolve_class(class_cache, if hdr.is_actor { &actor_class } else { &target_class });
                let recorded = self.recorded_rpcs.get(if hdr.is_actor { &actor_class } else { &target_class });
                let Some(net_cache) = recorded.or(resolved.1.as_ref()) else {
                    full = false;
                    let mut ev = raw_event(
                        t_ms,
                        dir,
                        bunch,
                        ch_type_name,
                        &payload,
                        &passive_decode::missing_schema_reason(
                            "ClassNetCache",
                            &target_class,
                            hdr.is_actor.then_some(actor_archetype_path.as_deref()).flatten(),
                        ),
                    );
                    ev.guid = Some(target_guid.0);
                    ev.actor_guid = Some(actor_guid.0);
                    ev.actor = non_empty(&actor_class);
                    ev.target = non_empty(&target_identity);
                    events.push(ev);
                    continue;
                };
                let mut net_cache = (*net_cache).clone();
                *pm.capture_inline.get_mut() = Some(Vec::new());
                let mut rpc_result = net_cache.decode_rpc_framed(&mut pr, pm, cache, recorded.is_some());
                // The hand-verified stock cache is sparse: real Stock C++ invokes superclass
                // and Blueprint RPCs (e.g. `PlayerControllerBlueprint_C` indexes 35/85/211)
                // that only the generated inherited cache knows. Retry once with that cache.
                if recorded.is_none() && matches!(&rpc_result, Err(e) if e.contains("unknown RPC field_net_index"))
                    && let Ok(mut pr2) = BitReader::new(&payload, payload_bits)
                    && let Some(gen_cache) = gen_net_cache_for(
                        if hdr.is_actor { &actor_class } else { &target_class },
                    )
                    && gen_cache.max_field_index == net_cache.max_field_index
                {
                    *pm.capture_inline.get_mut() = Some(Vec::new());
                    match gen_cache.decode_rpc(&mut pr2, pm, cache) {
                        Ok(rpc) => {
                            net_cache = gen_cache;
                            rpc_result = Ok(rpc);
                        }
                        // Never hide the generated-cache failure behind the stock
                        // "unknown index" error: the index was resolved, so the real
                        // blocker is the parameter decode (reported verbatim here).
                        Err(gen_err) => {
                            let stock_err = match rpc_result {
                                Err(e) => e,
                                Ok(_) => unreachable!("retry guarded by unknown-index Err"),
                            };
                            rpc_result = Err(rpc_retry_error(&stock_err, &gen_err));
                        }
                    }
                }
                let paths = pm.capture_inline.get_mut().take().unwrap_or_default();
                match rpc_result {
                    Ok(rpc) => {
                        let param_names: Vec<String> = net_cache
                            .get_by_index(rpc.field_net_index)
                            .map(|d| d.params.iter().map(|(n, _)| n.clone()).collect())
                            .unwrap_or_default();
                        let mut ev = WireEvent::new(t_ms, dir, "rpc");
                        ev.ch_index = Some(bunch.ch_index);
                        ev.ch_type = Some(ch_type_name.to_string());
                        ev.guid = Some(target_guid.0);
                        ev.actor_guid = Some(actor_guid.0);
                        ev.actor = non_empty(&actor_class);
                        ev.target = non_empty(&target_identity);
                        ev.class = non_empty(&target_class);
                        ev.name = Some(rpc.function_name);
                        if !paths.is_empty() {
                            let refs = paths.into_iter().map(|p| {
                                let path = gameplay::expand_static_outer(cache, p);
                                hex_prefix(&path, path.len())
                            }).collect::<Vec<_>>();
                            ev.detail = Some(format!("inline:{}", refs.join(",")));
                        }
                        for (i, arg) in rpc.args.iter().enumerate() {
                            let pname = param_names.get(i).cloned().unwrap_or_else(|| format!("arg{i}"));
                            // An inventory's static archetype GUID is local to
                            // its session. Keep the recorded value intact for
                            // replay, and expose the exported path for comparisons.
                            if dir == WireDir::S2C && pname == "ItemInfo"
                                && let PropValue::ItemNetInfo(item) = arg
                                && item.item_archetype.0 > 1 && item.item_archetype.0 % 2 == 1
                                && let Some(path) = cache.full_path(item.item_archetype)
                                && path.starts_with('/') && !path.contains(';')
                            {
                                let detail = ev.detail.get_or_insert_with(String::new);
                                let _ = write!(detail,";item_path={path}");
                                let custom = &item.custom_item_data;
                                let refs = custom.records.iter().flat_map(|d| d.objects.iter().chain(&d.classes))
                                    .chain(custom.resources.iter().map(|r| &r.class));
                                for &g in refs {
                                    if g.0 > 1 && g.0 % 2 == 1
                                        && let Some(path) = cache.full_path(g)
                                        && path.starts_with('/') && !path.contains(';')
                                    {
                                        let _ = write!(detail, ";item_ref:{}={path}", g.0);
                                    }
                                }
                            }
                            ev.args.push((pname, WireValue::from_prop(arg)));
                        }
                        if dir == WireDir::C2S {
                            ev.typed_args = Some(rpc.args);
                        }
                        // Initial inventory requests can use inline paths. A survivor
                        // who never equips an item may never send the assigned GUID
                        // back. Preserve the server's export on the response itself.
                        if dir == WireDir::C2S || ev.name.as_deref() == Some("ClientStartReceivingActorItems") {
                            for (param, v) in &ev.args {
                                if dir == WireDir::S2C && param != "forInventory" {
                                    continue;
                                }
                                if let WireValue::Guid(g) = v && *g > 1
                                    && let Some(path) = gameplay::exported_path(cache, NetworkGuid(*g)) {
                                    let meta = ev.detail.get_or_insert_with(String::new);
                                    let _ = write!(meta, ";ref:{g}={}", hex_prefix(&path, path.len()));
                                }
                            }
                        }
                        events.push(ev);
                    }
                    Err(e) => {
                        full = false;
                        let mut ev = raw_event(
                            t_ms,
                            dir,
                            bunch,
                            ch_type_name,
                            &payload,
                            &format!("RPC decode failed for '{target_class}': {e}"),
                        );
                        ev.guid = Some(target_guid.0);
                        ev.actor_guid = Some(actor_guid.0);
                        ev.actor = non_empty(&actor_class);
                        ev.target = non_empty(&target_identity);
                        ev.class = non_empty(&target_class);
                        events.push(ev);
                    }
                }
            }
        }
        (events, full)
    }
}

impl Default for PassiveDecoder {
    fn default() -> Self {
        Self::new()
    }
}

fn raw_event(
    t_ms: u64,
    dir: WireDir,
    bunch: &Bunch,
    ch_type_name: &str,
    data: &[u8],
    error: &str,
) -> WireEvent {
    let mut ev = WireEvent::new(t_ms, dir, "raw_undecoded");
    ev.ch_index = Some(bunch.ch_index);
    ev.ch_type = Some(ch_type_name.to_string());
    ev.error = Some(error.to_string());
    ev.bytes = data.len();
    ev.hex = Some(hex_prefix(data, 48));
    ev
}

fn non_empty(s: &str) -> Option<String> {
    if s.is_empty() { None } else { Some(s.to_string()) }
}

fn subobject_name(identity: &str) -> String {
    identity.rsplit('/').next().unwrap_or(identity).to_string()
}

/// Full UE object path for a static GUID, only when the exported outer chain
/// in `cache` verifiably reaches a package root: every outer must be present,
/// the walk must terminate at the invalid root (no cycle/truncation), and the
/// root segment must be an absolute (`/`-prefixed) package path free of the
/// `;` detail-token separator. Decoded short names alone collide across
/// sublevels (e.g. every `InstancedFoliageActor_0` HISM component), so static
/// spawns/subobjects carry this path as their stable identity instead of
/// their session-local NetGUID.
fn verified_static_object_path(cache: &NetGuidCache, guid: NetworkGuid) -> Option<String> {
    if !guid.is_static() {
        return None;
    }
    let mut chain: Vec<&str> = Vec::new();
    let mut cur = guid;
    while cur.is_valid() {
        if chain.len() >= 16 {
            return None;
        }
        let entry = cache.get(cur)?;
        chain.push(entry.path_name.as_str());
        cur = entry.outer;
    }
    chain.reverse();
    let path = chain.join(".");
    if path.starts_with('/') && !path.contains(';') {
        Some(path)
    } else {
        None
    }
}

/// Appends `;object_path=<verified path>` to an existing detail token stream
/// (creating it when absent); a no-op when no verified static path exists.
fn append_object_path(detail: &mut Option<String>, cache: &NetGuidCache, guid: NetworkGuid) {
    if let Some(path) = verified_static_object_path(cache, guid) {
        let detail = detail.get_or_insert_with(String::new);
        let _ = write!(detail, ";object_path={path}");
    }
}

/// Canonical `(target_identity, target_class)` for one subobject content block.
fn subobject_identity(
    cache: &NetGuidCache,
    actor_class: &str,
    hdr: &ContentBlockHeader,
) -> (String, String) {
    // Instance name from the passive NetGUID cache (e.g. `MyCharacterStatusComponent`).
    let instance_name = cache
        .get(hdr.target_guid)
        .map(|e| e.path_name.clone())
        .unwrap_or_default();
    let class_from_guid = if hdr.subobject_class_guid.is_valid() {
        cache
            .full_path(hdr.subobject_class_guid)
            .map(|p| short_class_name(&p))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let target_class = if !class_from_guid.is_empty() {
        class_from_guid
    } else if let Some(c) = component_class_for_instance(&instance_name) {
        c.to_string()
    } else {
        instance_name.clone()
    };
    let sub_name = if !instance_name.is_empty() {
        instance_name
    } else if !target_class.is_empty() {
        target_class.clone()
    } else {
        format!("subobject_{}", hdr.target_guid.0)
    };
    let identity = if actor_class.is_empty() {
        sub_name
    } else {
        format!("{actor_class}/{sub_name}")
    };
    (identity, target_class)
}

/// `(kind, detail)` for an SNS control datagram (`0x20..=0x25`), for recorded `sns` events.
fn sns_control_detail(raw: &[u8]) -> (&'static str, String) {
    match raw.first() {
        Some(0x20) => ("sns_challenge_request", format!("bytes={}", raw.len())),
        Some(0x21) => match parse_challenge_reply(raw) {
            Some((conn, challenge)) => (
                "sns_challenge_reply",
                format!("client_conn=0x{conn:08x} challenge=0x{challenge:016x}"),
            ),
            None => ("sns_challenge_reply", format!("bytes={}", raw.len())),
        },
        Some(0x22) => ("sns_connect_request", format!("bytes={}", raw.len())),
        Some(0x23) => match parse_connect_ok(raw) {
            Some((client, server)) => (
                "sns_connect_ok",
                format!("client_conn=0x{client:08x} server_conn=0x{server:08x}"),
            ),
            None => ("sns_connect_ok", format!("bytes={}", raw.len())),
        },
        Some(0x24) => ("sns_connection_closed", format!("bytes={}", raw.len())),
        Some(0x25) => ("sns_no_connection", format!("bytes={}", raw.len())),
        _ => ("sns_control", format!("bytes={}", raw.len())),
    }
}

/// Minimal `CMsgSteamSockets_UDP_ConnectRequest` protobuf used only to prime the S2C mirror
/// SNS transport with a session (see [`PassiveDecoder::observe`]); never sent on the wire.
fn synthetic_connect_request() -> Vec<u8> {
    let mut p = vec![crate::sns::msg_id::CONNECT_REQUEST];
    // field 1: fixed32 client_conn_id = 0x5353_4e53 (arbitrary marker)
    p.push(0x0d);
    p.extend_from_slice(&0x5353_4e53u32.to_le_bytes());
    // field 2: fixed64 challenge = 0
    p.push(0x11);
    p.extend_from_slice(&0u64.to_le_bytes());
    // field 3: fixed64 steam_id = 0
    p.push(0x19);
    p.extend_from_slice(&0u64.to_le_bytes());
    // field 5: fixed64 timestamp = 0
    p.push(0x29);
    p.extend_from_slice(&0u64.to_le_bytes());
    // field 8: varint protocol_version = 5
    p.push(0x40);
    p.push(5);
    p
}

/// Rewrites **only** the 2-byte EDF `gamePort` field of a single-packet `A2S_INFO` reply
/// (`FF FF FF FF 'I' … <edf:u8> <gamePort:u16 LE> …`) to `new_port`. Any packet that does not
/// parse as a single-packet `A2S_INFO` with the port EDF bit set is returned unmodified.
pub fn rewrite_a2s_game_port(packet: &[u8], new_port: u16) -> Vec<u8> {
    let mut out = packet.to_vec();
    if packet.len() < 6 || packet[..4] != [0xFF, 0xFF, 0xFF, 0xFF] || packet[4] != b'I' {
        return out;
    }
    let mut pos = 6usize;
    // name, map, folder, game (4 cstrings), u16 appid, u8 players/max/bots, 3 flag bytes,
    // then the version cstring; the next byte is the Extra Data Flag.
    for _ in 0..4 {
        match packet[pos..].iter().position(|&b| b == 0) {
            Some(off) => pos += off + 1,
            None => return out,
        }
    }
    pos += 2 + 3 + 3;
    match packet[pos..].iter().position(|&b| b == 0) {
        Some(off) => pos += off + 1,
        None => return out,
    }
    let Some(&edf) = packet.get(pos) else {
        return out;
    };
    if edf & 0x80 == 0 {
        return out;
    }
    let port_at = pos + 1;
    if port_at + 2 <= out.len() {
        out[port_at..port_at + 2].copy_from_slice(&new_port.to_le_bytes());
    }
    out
}

/// Configuration for [`WireProxy`].
pub struct WireProxyConfig {
    /// Local game-port listen address (clients connect here).
    pub listen: SocketAddr,
    /// Upstream game server address (packets are forwarded here verbatim).
    pub upstream: SocketAddr,
    /// Optional A2S query listen address (single-packet `A2S_INFO` replies get their game
    /// port rewritten to `listen.port()`).
    pub a2s_listen: Option<SocketAddr>,
    /// Optional A2S query upstream address.
    pub a2s_upstream: Option<SocketAddr>,
    pub sink: Arc<dyn WireEventSink>,
    /// Record verbatim datagram events (enables [`replay_trace`]).
    pub record_datagrams: bool,
}

/// Running transparent MITM proxy. Dropping (or [`WireProxy::stop`]) ends all relay threads.
pub struct WireProxy {
    listen_addr: SocketAddr,
    a2s_listen_addr: Option<SocketAddr>,
    stats: Arc<Mutex<DecodeStats>>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

struct PeerSession {
    decoder: PassiveDecoder,
    upstream_sock: UdpSocket,
}

#[derive(Clone)]
struct ProxyCtx {
    upstream: SocketAddr,
    a2s_upstream: Option<SocketAddr>,
    sink: Arc<dyn WireEventSink>,
    record_datagrams: bool,
    stats: Arc<Mutex<DecodeStats>>,
    stop: Arc<AtomicBool>,
    game_port: u16,
}

impl WireProxy {
    /// Binds the listen socket(s) and starts relaying immediately.
    pub fn start(config: WireProxyConfig) -> std::io::Result<Self> {
        let listen_sock = UdpSocket::bind(config.listen)?;
        listen_sock.set_nonblocking(true)?;
        let listen_addr = listen_sock.local_addr()?;
        let a2s_sock = match config.a2s_listen {
            Some(addr) => {
                let s = UdpSocket::bind(addr)?;
                s.set_nonblocking(true)?;
                Some(s)
            }
            None => None,
        };
        let a2s_listen_addr = a2s_sock.as_ref().and_then(|s| s.local_addr().ok());
        let stats = Arc::new(Mutex::new(DecodeStats::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = ProxyCtx {
            upstream: config.upstream,
            a2s_upstream: config.a2s_upstream,
            sink: config.sink,
            record_datagrams: config.record_datagrams,
            stats: Arc::clone(&stats),
            stop: Arc::clone(&stop),
            game_port: listen_addr.port(),
        };
        let mut threads = Vec::new();
        let game_ctx = ctx.clone();
        threads.push(std::thread::spawn(move || {
            game_relay_loop(listen_sock, game_ctx);
        }));
        if let Some(sock) = a2s_sock {
            let a2s_ctx = ctx.clone();
            threads.push(std::thread::spawn(move || a2s_relay_loop(sock, a2s_ctx)));
        }
        Ok(Self {
            listen_addr,
            a2s_listen_addr,
            stats,
            stop,
            threads: Mutex::new(threads),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn a2s_local_addr(&self) -> Option<SocketAddr> {
        self.a2s_listen_addr
    }

    pub fn stats(&self) -> DecodeStats {
        self.stats.lock().map(|g| *g).unwrap_or_default()
    }

    /// Signals all relay threads to exit (they interleave non-blocking polls, so this is prompt).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Stops the relay and joins its threads.
    pub fn join(self) {
        self.stop();
        let handles: Vec<JoinHandle<()>> = self
            .threads
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        for h in handles {
            let _ = h.join();
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn observe_and_record(
    decoder: &mut PassiveDecoder,
    dir: WireDir,
    raw: &[u8],
    sns_peer: SocketAddr,
    ctx: &ProxyCtx,
) {
    let mut stats = DecodeStats::default();
    let mut events = Vec::new();
    decoder.observe(dir, raw, sns_peer, now_ms(), &mut stats, &mut events);
    if let Ok(mut guard) = ctx.stats.lock() {
        guard.add(&stats);
    }
    for ev in &events {
        ctx.sink.record(ev);
    }
}

fn would_block(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::ConnectionReset
}

fn any_addr() -> SocketAddr {
    "0.0.0.0:0".parse().expect("static addr")
}

fn game_relay_loop(listen_sock: UdpSocket, ctx: ProxyCtx) {
    let mut peers: HashMap<SocketAddr, PeerSession> = HashMap::new();
    let mut buf = [0u8; 65_536];
    while !ctx.stop.load(Ordering::SeqCst) {
        match listen_sock.recv_from(&mut buf) {
            Ok((n, client)) => {
                let raw = buf[..n].to_vec();
                let session = peers.entry(client).or_insert_with(|| {
                    let upstream_sock = UdpSocket::bind(any_addr()).expect("bind upstream relay socket");
                    let _ = upstream_sock.connect(ctx.upstream);
                    let _ = upstream_sock.set_nonblocking(true);
                    let mut decoder = PassiveDecoder::new();
                    decoder.record_datagrams = ctx.record_datagrams;
                    PeerSession {
                        decoder,
                        upstream_sock,
                    }
                });
                observe_and_record(&mut session.decoder, WireDir::C2S, &raw, client, &ctx);
                // Forward verbatim — decoding above never alters `raw`.
                let _ = session.upstream_sock.send(&raw);
            }
            Err(ref e) if would_block(e) => {
                // Drain server replies for every known peer, then idle briefly.
                let clients: Vec<SocketAddr> = peers.keys().copied().collect();
                for client in clients {
                    let Some(session) = peers.get_mut(&client) else {
                        continue;
                    };
                    let mut rbuf = [0u8; 65_536];
                    let mut replies = Vec::new();
                    while let Ok(n) = session.upstream_sock.recv(&mut rbuf) {
                        replies.push(rbuf[..n].to_vec());
                    }
                    for raw in &replies {
                        observe_and_record(&mut session.decoder, WireDir::S2C, raw, ctx.upstream, &ctx);
                        let _ = listen_sock.send_to(raw, client);
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

fn a2s_relay_loop(listen_sock: UdpSocket, ctx: ProxyCtx) {
    let Some(upstream) = ctx.a2s_upstream else {
        return;
    };
    let mut peers: HashMap<SocketAddr, UdpSocket> = HashMap::new();
    let mut buf = [0u8; 65_536];
    while !ctx.stop.load(Ordering::SeqCst) {
        match listen_sock.recv_from(&mut buf) {
            Ok((n, client)) => {
                let raw = buf[..n].to_vec();
                let sock = peers.entry(client).or_insert_with(|| {
                    let s = UdpSocket::bind(any_addr()).expect("bind a2s relay socket");
                    let _ = s.connect(upstream);
                    let _ = s.set_nonblocking(true);
                    s
                });
                let _ = sock.send(&raw);
            }
            Err(ref e) if would_block(e) => {
                let clients: Vec<SocketAddr> = peers.keys().copied().collect();
                for client in clients {
                    let Some(sock) = peers.get_mut(&client) else {
                        continue;
                    };
                    let mut rbuf = [0u8; 65_536];
                    while let Ok(n) = sock.recv(&mut rbuf) {
                        let reply = rewrite_a2s_game_port(&rbuf[..n], ctx.game_port);
                        let _ = listen_sock.send_to(&reply, client);
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// Offline re-decode of a recorded `.wire.jsonl` trace: every `"kind":"datagram"` line is fed
/// (in file order) through a fresh [`PassiveDecoder`] and the decoded events are returned.
/// Datagram echo events are suppressed so the output is a clean decoded stream.
pub fn redecode_trace(trace_text: &str) -> Result<(DecodeStats, Vec<WireEvent>), String> {
    redecode_trace_with_packets(trace_text, false)
}

/// Include UE packet boundaries and peer receipt evidence for offline diagnostics.
pub fn redecode_trace_with_packets(trace_text: &str, packets: bool) -> Result<(DecodeStats, Vec<WireEvent>), String> {
    redecode_with_layout(trace_text, packets, None)
}

/// Use only a class dump collected from this connection during recording.
pub fn redecode_with_layout(trace_text: &str, packets: bool, layout: Option<&str>) -> Result<(DecodeStats, Vec<WireEvent>), String> {
    let mut decoder = PassiveDecoder::new();
    if let Some(content) = std::env::var_os("OPENARK_CONTENT_DIR").filter(|path| !path.is_empty()) {
        let supplement = std::env::var_os("OPENARK_CONTENT_SUPPLEMENT").filter(|path| !path.is_empty());
        decoder.set_level_content(Path::new(&content), supplement.as_deref().map(Path::new));
    }
    if let Some(text) = layout {
        decoder.recorded_rpcs = recorded_rpc::caches(&ark_contracts::net_layout::parse(text)?)?;
    }
    decoder.record_datagrams = false;
    decoder.record_packets = packets;
    let mut stats = DecodeStats::default();
    let mut events = Vec::new();
    let mut parsed = 0usize;
    for line in trace_text.lines() {
        let line = line.trim();
        if line.is_empty() || !line.contains("\"kind\":\"datagram\"") {
            continue;
        }
        let dir_tag = extract_json_string_field(line, "dir").ok_or("datagram line missing dir")?;
        let dir = WireDir::from_str_tag(&dir_tag)
            .ok_or_else(|| format!("unknown datagram dir {dir_tag:?}"))?;
        let hex = extract_json_string_field(line, "hex").ok_or("datagram line missing hex")?;
        let bytes = decode_hex(&hex).ok_or("corrupt datagram hex in trace")?;
        let t_ms = parse_json_u64(line, "t_ms").unwrap_or(0);
        let peer = extract_json_string_field(line, "peer")
            .and_then(|p| p.parse::<SocketAddr>().ok())
            .unwrap_or(match dir {
                WireDir::C2S => "127.0.0.1:64298".parse().expect("static addr"),
                WireDir::S2C => "127.0.0.1:7777".parse().expect("static addr"),
            });
        decoder.observe(dir, &bytes, peer, t_ms, &mut stats, &mut events);
        parsed += 1;
    }
    if parsed == 0 {
        return Err("trace contains no recorded datagrams to redecode".to_string());
    }
    Ok((stats, events))
}

/// Extracts a top-level unsigned integer field `"key":123` from one JSONL line.
fn parse_json_u64(line: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let digits: String = line[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Replay one captured connection on loopback, preserving inter-packet timing. Receive
/// during the input stream too: waiting until the end overflows the UDP receive queue.
/// Session-specific challenges can still differ. A sent packet is not proof of a join.
pub fn replay_trace(
    trace_text: &str,
    server: SocketAddr,
    out: &dyn WireEventSink,
) -> Result<DecodeStats, String> {
    if !server.ip().is_loopback() {
        return Err("wire replay requires an isolated loopback server".into());
    }
    let mut packets = Vec::new();
    let mut first = None;
    let mut end_ms = 0;
    let mut client = None;
    let mut original = PassiveDecoder::new();
    original.record_datagrams = false;
    let mut original_events = Vec::new();
    let mut original_stats = DecodeStats::default();
    for line in trace_text.lines().filter(|s| s.contains("\"kind\":\"datagram\"")) {
        let t = parse_json_u64(line, "t_ms").ok_or("missing datagram time")?;
        let offset = t.saturating_sub(*first.get_or_insert(t));
        end_ms = end_ms.max(offset);
        let dir = extract_json_string_field(line, "dir")
            .and_then(|s| WireDir::from_str_tag(&s)).ok_or("invalid datagram direction")?;
        let peer = extract_json_string_field(line, "peer");
        let hex = extract_json_string_field(line, "hex").ok_or("missing datagram hex")?;
        let bytes = decode_hex(&hex).ok_or("corrupt datagram hex in trace")?;
        original_events.clear();
        let addr = peer.as_ref().and_then(|s| s.parse().ok()).unwrap_or(server);
        original.observe(dir, &bytes, addr, t, &mut original_stats, &mut original_events);
        if dir == WireDir::S2C {
            continue;
        }
        if client.get_or_insert(peer.clone()) != &peer {
            return Err("replay requires one client per recording".into());
        }
        packets.push((offset, bytes, original_events.clone()));
    }
    if packets.is_empty() {
        return Err("trace contains no recorded C2S datagrams".into());
    }
    let sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    sock.connect(server).map_err(|e| e.to_string())?;
    let peer = sock.local_addr().map_err(|e| e.to_string())?;
    let mut decoder = PassiveDecoder::new();
    decoder.record_datagrams = true;
    let mut stats = DecodeStats::default();
    let mut events = Vec::new();
    let mut buf = [0u8; 65_536];
    let start = std::time::Instant::now();
    let mut pending = packets.into_iter().peekable();
    let mut replies = 0;
    loop {
        let due = Duration::from_millis(pending.peek().map_or(end_ms.saturating_add(500), |p| p.0));
        let (dir, data, addr) = if let Some(wait) = due.checked_sub(start.elapsed()).filter(|w| !w.is_zero()) {
            sock.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
            match sock.recv(&mut buf) {
                Ok(n) => {
                    replies += 1;
                    (WireDir::S2C, buf[..n].to_vec(), server)
                }
                Err(e) if would_block(&e) || e.kind() == std::io::ErrorKind::TimedOut => continue,
                Err(e) => return Err(format!("receive replay response: {e}")),
            }
        } else if let Some((offset, bytes, expected)) = pending.next() {
            // A fresh connection can assign a different class to the recorded actor channel.
            // Decode against *both* channel maps before sending an action into the clone.
            decoder.observe(WireDir::C2S, &bytes, peer, now_ms(), &mut stats, &mut events);
            if !same_requests(&expected, &events) {
                return Err(format!("input mismatch at {offset}ms: unresolved or changed RPC target; stopped before send"));
            }
            sock.send(&bytes).map_err(|e| format!("send replay input: {e}"))?;
            for event in events.drain(..) {
                out.record(&event);
            }
            continue;
        } else {
            break;
        };
        decoder.observe(dir, &data, addr, now_ms(), &mut stats, &mut events);
        for event in events.drain(..) {
            out.record(&event);
        }
    }
    if replies == 0 {
        return Err("no server replies to recorded input".into());
    }
    Ok(stats)
}

fn same_requests(expected: &[WireEvent], actual: &[WireEvent]) -> bool {
    if expected.iter().chain(actual).any(|e| e.kind == "raw_undecoded") {
        return false;
    }
    fn rpcs(events: &[WireEvent]) -> impl Iterator<Item = &WireEvent> {
        events.iter().filter(|e| e.kind == "rpc")
    }
    rpcs(expected).count() == rpcs(actual).count()
        && rpcs(expected).zip(rpcs(actual)).all(|(a, b)| {
            a.name == b.name && a.target == b.target && a.guid == b.guid && a.args == b.args
        })
}

/// Extracts a top-level string field `"key":"…"` from one JSONL line (replay input parsing;
/// the semantic diff uses the full parser in `wire_diff`).
fn extract_json_string_field(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = line[start..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let cp = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(cp)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    let val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    for pair in bytes.as_chunks::<2>().0 {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

#[cfg(test)]
mod recorded_inputs;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a2s::{A2sState, parse_a2s_info};

    #[test]
    fn optional_packet_rows_preserve_ack_only_receipts_and_ignore_duplicates() {
        let mut client = NetConnection::new_ark_client();
        let mut server = NetConnection::new_ark_server();
        let (_, sent) = client.send_keepalive(1.0);
        server.received_packet(&sent, 1.0).unwrap();
        let (_, ack) = server.flush_net(1.0).pop().unwrap();
        let mut trace = String::new();
        for (dir, bytes) in [(WireDir::C2S, &sent), (WireDir::S2C, &ack), (WireDir::S2C, &ack)] {
            let mut row = WireEvent::new(1000, dir, "datagram");
            row.hex = Some(hex_prefix(bytes, bytes.len()));
            trace.push_str(&row.to_json_line());
            trace.push('\n');
        }
        assert!(redecode_trace(&trace).unwrap().1.is_empty());
        let (_, events) = redecode_trace_with_packets(&trace, true).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "packet");
        assert_eq!(events[1].dir, WireDir::S2C);
        assert!(events[1].to_json_line().contains(r#""args":{"id":0,"acks":[0]}"#));
    }

    #[test]
    fn replay_rejects_reassigned_channels_before_sending() {
        let mut input = WireEvent::new(0, WireDir::C2S, "rpc");
        input.name = Some("ServerUpdateLevelVisibility".into());
        input.target = Some("PlayerControllerBlueprint_C".into());
        let expected = [input.clone()];
        assert!(same_requests(&expected, &[input.clone()]));
        assert!(!same_requests(&expected, &[]));
        input.name = Some("ServerCallAttackTarget".into());
        assert!(!same_requests(&expected, &[input]));
        let unknown = WireEvent::new(0, WireDir::C2S, "raw_undecoded");
        assert!(!same_requests(&[], &[unknown]));
    }

    #[test]
    fn a2s_game_port_rewrite_only_touches_edf_port() {
        let state = A2sState {
            server_name: "Wire Server".into(),
            game_port: 7777,
            ..Default::default()
        };
        let info = state.encode_info();
        assert_eq!(parse_a2s_info(&info).unwrap().game_port, Some(7777));
        let rewritten = rewrite_a2s_game_port(&info, 27015);
        assert_eq!(rewritten.len(), info.len());
        assert_eq!(parse_a2s_info(&rewritten).unwrap().game_port, Some(27015));
        // Non-INFO and garbage packets pass through untouched.
        assert_eq!(rewrite_a2s_game_port(b"hello", 1), b"hello".to_vec());
        assert_eq!(rewrite_a2s_game_port(&info[..5], 1).len(), 5);
    }

    #[test]
    fn exported_layouts_separate_classes_and_reject_non_package_paths() {
        let mut hints = ItemLayouts::default();
        assert_eq!(hints.hint("/Game/A/PrimalItem_WeaponMetalPick.PrimalItem_WeaponMetalPick_C"), Some(true));
        assert_eq!(hints.hint("/Game/A/PrimalItem_WeaponSpyglass.PrimalItem_WeaponSpyglass_C"), Some(false));
        assert_eq!(hints.hint("/Game/../A/A.A_C"), None);
        assert_eq!(hints.hint("/Game/A/A.B_C"), None);
        assert_eq!(hints.hint("/Game/A/A.A_C.Part"), None);
    }

    #[test]
    fn passive_decoder_never_panics_on_garbage() {
        let mut dec = PassiveDecoder::new();
        let mut stats = DecodeStats::default();
        let mut events = Vec::new();
        let peer: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        dec.observe(WireDir::C2S, &[0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3], peer, 1000, &mut stats, &mut events);
        dec.observe(WireDir::S2C, &[], peer, 1001, &mut stats, &mut events);
        dec.observe(WireDir::C2S, &[0xFF, 0xFF, 0xFF, 0xFF, b'T'], peer, 1002, &mut stats, &mut events);
        assert!(events.iter().any(|e| e.kind == "a2s"));
        assert!(stats.total_datagrams >= 3);
    }

    /// Regression for the three real Stock C++ v361.7 handshake bugs that decoded 0% of a real
    /// 1,941-datagram trace: S2C `0x21`/`0x23` controls must never reach the UE4 decoder (they
    /// poisoned `in_packet_id`), C2S data frames carry the server-assigned `to_conn_id` the
    /// mirror session must patch around, and C2S UE payloads carry a `PerPacketTinyToken`
    /// armed by the SNS-wrapped ARK preconnect packet.
    #[test]
    fn real_stock_sns_handshake_controls_conn_id_and_tiny_token() {
        fn sns_data(to_conn: u32, seq: u16, msg_num: u32, payload: &[u8]) -> Vec<u8> {
            let mut pkt = vec![0x80u8];
            pkt.extend_from_slice(&to_conn.to_le_bytes());
            pkt.extend_from_slice(&seq.to_le_bytes());
            pkt.extend_from_slice(&[0x80, 0x00, 0x37]);
            pkt.extend_from_slice(&msg_num.to_le_bytes());
            pkt.extend_from_slice(payload);
            pkt
        }
        fn hex(s: &str) -> Vec<u8> {
            decode_hex(s).expect("fixture hex")
        }

        let c2s_peer: SocketAddr = "127.0.0.1:64298".parse().unwrap();
        let s2c_peer: SocketAddr = "127.0.0.1:7778".parse().unwrap();
        let mut dec = PassiveDecoder::new();
        let mut stats = DecodeStats::default();
        let mut events = Vec::new();

        // S2C ChallengeReply + ConnectOK (sanitized real handshake bytes).
        dec.observe(
            WireDir::S2C,
            &hex("210d5aff7bdb11bfb82dbe366f0338192167657f5b0200002005"),
            s2c_peer,
            1797455014685,
            &mut stats,
            &mut events,
        );
        dec.observe(
            WireDir::S2C,
            &hex("230d5aff7bdb1100000000000000001976db657f5b02000020a94b2d19c682563a0042004805"),
            s2c_peer,
            1797455014723,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.conn_s2c.in_packet_id, -1, "SNS controls must not poison in_packet_id");
        assert!(
            events.iter().any(|e| e.name.as_deref() == Some("sns_connect_ok")
                && e.detail.as_deref().is_some_and(|d| d.contains("server_conn=0x5682c619"))),
            "ConnectOK server_conn_id must be parsed: {events:?}"
        );

        // C2S ConnectRequest builds the mirror session (with its own fake server_conn_id).
        dec.observe(
            WireDir::C2S,
            &hex("220d5aff7bdb11bfb82dbe366f033819000000000000000022002976db657f5b020000301e3a004005"),
            c2s_peer,
            1797455014687,
            &mut stats,
            &mut events,
        );

        // C2S data frame addressed to the REAL server_conn_id 0x5682c619 (not the mirror's):
        // payload is the 156-byte ARK preconnect carrying the tiny token at 0x84 (and a
        // high-bit copy at offset 0).
        let token: u32 = 0x726b4799;
        let mut pre = crate::packet::build_ark_preconnect(0x169);
        pre[0x54] = 1; // has_hmac path -> tiny_token field is read
        pre[0x84..0x88].copy_from_slice(&token.to_le_bytes());
        pre[0..4].copy_from_slice(&(token | 0x8000_0000).to_le_bytes());
        dec.observe(
            WireDir::C2S,
            &sns_data(0x5682c619, 1, 1, &pre),
            c2s_peer,
            1797455014725,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.c2s_tiny_token, Some(token));
        assert!(dec.conn_c2s.using_per_packet_tiny_token);
        assert!(
            events.iter().any(|e| e.kind == "preconnect"),
            "unwrapped preconnect must be recorded: {events:?}"
        );

        // Next C2S UE packet: tiny-token prefix + a real UE packet (keepalive from a client
        // connection). Must decode instead of failing on the token bytes.
        let mut sender = NetConnection::new_ark_client();
        let (_, ue_pkt) = sender.send_keepalive(1.0);
        let mut payload = token.to_le_bytes().to_vec();
        payload.extend_from_slice(&ue_pkt);
        let before = events.len();
        dec.observe(
            WireDir::C2S,
            &sns_data(0x5682c619, 2, 2, &payload),
            c2s_peer,
            1797455014861,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.conn_c2s.in_packet_id, 0, "token-prefixed UE packet must be accepted");
        assert!(
            !events[before..].iter().any(|e| e.kind == "raw_undecoded"),
            "no undecoded C2S events after tiny-token arming: {:?}",
            &events[before..]
        );

        // S2C data after the controls still decodes (packet_id 0, not dropped as a duplicate
        // of the poisoned 3361 the old code recorded from the `0x21` byte).
        let mut s2c_sender = NetConnection::new_ark_server();
        let (_, s2c_pkt) = s2c_sender.send_keepalive(1.0);
        dec.observe(
            WireDir::S2C,
            &sns_data(0xdb7bff5a, 1, 1, &s2c_pkt),
            s2c_peer,
            1797455015020,
            &mut stats,
            &mut events,
        );
        assert_eq!(dec.conn_s2c.in_packet_id, 0);
        assert!(
            !events.iter().any(|e| e.name.as_deref() == Some("sns_wrong_conn_id")),
            "mirrored conn ids must never reject real frames: {events:?}"
        );
        assert!(
            !events.iter().any(|e| e.kind == "raw_undecoded"),
            "clean handshake fixtures must fully decode: {events:?}"
        );
    }

    #[test]
    fn synthetic_connect_request_primes_sns_session() {
        let mut transport = SnsTransport::new(0);
        let peer: SocketAddr = "127.0.0.1:40100".parse().unwrap();
        let inbound = transport.handle_inbound(peer, &synthetic_connect_request(), 1.0);
        assert!(matches!(inbound, SnsInbound::Control { .. }), "{inbound:?}");
        assert!(transport.is_sns_peer(&peer));
    }

    /// Regression (stock trace `run-bWyLH7` lines 8008/8013/8015): after the first SNS
    /// `ConnectionClosed` removes the session, stock retransmits the same 512-byte
    /// zero-padded close frame. Those repeats must stay `sns` events, not UE packets
    /// failing on the missing trailing termination bit; on a session with no SNS
    /// handshake the same bytes must still reach the UE decoder untouched.
    #[test]
    fn repeated_sns_close_frames_are_not_ue_packets() {
        fn close_frame() -> Vec<u8> {
            // Real-frame shape (`240d0018e80725b68288342d27f235b1` + zero padding).
            let mut pkt = decode_hex("240d0018e80725b68288342d27f235b1").unwrap();
            pkt.resize(512, 0);
            pkt
        }
        let c2s_peer: SocketAddr = "127.0.0.1:64298".parse().unwrap();

        // No SNS handshake seen: the frame is not classified as SNS.
        let mut raw_dec = PassiveDecoder::new();
        let mut raw_stats = DecodeStats::default();
        let mut raw_events = Vec::new();
        raw_dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 10, &mut raw_stats, &mut raw_events);
        assert!(
            raw_events.iter().any(|e| e.kind == "raw_undecoded"
                && e.error.as_deref().is_some_and(|err| err.contains("termination"))),
            "raw-session close bytes must reach the UE decoder: {raw_events:?}"
        );

        let mut dec = PassiveDecoder::new();
        let mut stats = DecodeStats::default();
        let mut events = Vec::new();
        // C2S ConnectRequest builds the mirror SNS session (sanitized real handshake).
        dec.observe(
            WireDir::C2S,
            &decode_hex("220d5aff7bdb11bfb82dbe366f033819000000000000000022002976db657f5b020000301e3a004005")
                .unwrap(),
            c2s_peer,
            1797455014687,
            &mut stats,
            &mut events,
        );
        // First close: consumed by the transport (session removed).
        dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 1797455015000, &mut stats, &mut events);
        // Retransmitted closes: no live session, still SNS transport frames.
        dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 1797455015003, &mut stats, &mut events);
        dec.observe(WireDir::C2S, &close_frame(), c2s_peer, 1797455015010, &mut stats, &mut events);

        let closes = events
            .iter()
            .filter(|e| e.kind == "sns" && e.name.as_deref() == Some("sns_connection_closed"))
            .count();
        assert_eq!(closes, 3, "first close plus two classified repeats: {events:?}");
        assert!(
            events.iter().any(|e| e.detail.as_deref()
                .is_some_and(|d| d.contains("(repeat; no live SNS session)"))),
            "repeats must be marked as repeats: {events:?}"
        );
        assert!(
            !events.iter().any(|e| e.kind == "raw_undecoded"),
            "SNS close frames must never reach the UE packet decoder: {events:?}"
        );
        assert_eq!(stats.undecoded_bunches, 0);
    }

    #[test]
    fn wire_value_approx_eq_uses_epsilon() {
        let a = WireValue::Float(27.4);
        let b = WireValue::Float(27.4001);
        let c = WireValue::Float(0.0);
        assert!(a.approx_eq(&b, 1e-2), "27.4001 must be within epsilon of 27.4");
        assert!(!a.approx_eq(&c, 1e-2), "0.0 must diverge from 27.4");
    }

    #[test]
    fn stage149c_class_resolution_patterns() {
        // Component instance-name mapping (real Stock v361.7 trace names).
        assert_eq!(
            component_class_for_instance("HierarchicalInstancedStaticMeshComponent_1"),
            Some("HierarchicalInstancedStaticMeshComponent")
        );
        assert_eq!(
            component_class_for_instance("InstancedStaticMeshComponent_0"),
            Some("InstancedStaticMeshComponent")
        );
        assert_eq!(component_class_for_instance("Digestion_Inventory"), Some("PrimalInventoryComponent"));
        assert_eq!(component_class_for_instance("BaseInventory"), Some("PrimalInventoryComponent"));
        assert_eq!(
            component_class_for_instance("PrimalInventoryBP_StandingTorch_C0"),
            Some("PrimalInventoryComponent")
        );
        // Blueprint actor fallback parents.
        assert_eq!(fallback_parent_class("MatineeActor1_Blueprint_C"), Some("MatineeActor"));
        assert_eq!(
            fallback_parent_class("SupplyCrate_Level15_C"),
            Some("PrimalStructureItemContainer_SupplyCrate")
        );
        assert_eq!(fallback_parent_class("Wall_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Doorframe_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Door_Stone_C"), Some("PrimalStructureDoor"));
        assert_eq!(fallback_parent_class("PrimalItemStructure_Doorframe_Stone_C"), None);
        assert_eq!(fallback_parent_class("Doorframe_Stone_Modded_C"), None);
        assert_eq!(fallback_parent_class("Ceiling_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Floor_Stone_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Thatch_Floor_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Thatch_Ceiling_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("Thatch_Wall_Small_C"), Some("PrimalStructure"));
        assert_eq!(fallback_parent_class("PrimalItemStructure_Thatch_Floor_C"), None);
        assert_eq!(fallback_parent_class("Metal_FloorLamp_C"), None);
        assert_eq!(fallback_parent_class("SimpleBed_C"), Some("PrimalStructureBed"));
        assert_eq!(fallback_parent_class("StandingTorch_C"), Some("PrimalStructureItemContainer"));
        let mut cache = HashMap::new();
        for class in ["SimpleBed_C", "MortarAndPestle_C", "Thatch_Floor_C", "Door_Stone_C", "Doorframe_Stone_C"] {
            assert!(resolve_class(&mut cache, class).0.is_some(), "{class}");
        }
        assert_eq!(fallback_parent_class("DroppedItemTorch_C"), Some("DroppedItem"));
        // Pre-existing patterns unchanged.
        assert_eq!(fallback_parent_class("WeapMetalPick_C"), Some("ShooterWeapon"));
        assert_eq!(fallback_parent_class("Dodo_Character_BP_C"), Some("PrimalDinoCharacter"));
    }

    /// Recorded Stock trace (`run-GyPPd6`/`cpp.trace`): `Turtle_Character_BP_C` (39x),
    /// `BionicRaptor_Character_BP_C` (12x) and `Raptor_Character_BP_C` (12x) hit
    /// "unknown RPC field_net_index 96 in PrimalDinoCharacter". Resolution is verified:
    /// the hand-verified stock `PrimalDinoCharacter` cache only carries indices 121/214,
    /// while the generated inherited cache (via the `PrimalDinoCharacter` fallback parent
    /// for these Blueprint classes, absent from the generated table) resolves 96 to
    /// `PrimalCharacter::PlayHitEffectPoint` at the same `max_field_index` (243), so the
    /// retry runs — and its parameter failure must stay visible instead of being masked
    /// by the stock "unknown index" error.
    #[test]
    fn dino_bp_index96_resolves_in_generated_cache_only() {
        let stock = find_stock_class("PrimalDinoCharacter")
            .expect("stock PrimalDinoCharacter spec")
            .build_class_net_cache();
        assert!(stock.get_by_index(96).is_none(), "stock cache stays sparse at 96");
        assert_eq!(stock.max_field_index, 243);
        for class in [
            "Turtle_Character_BP_C",
            "BionicRaptor_Character_BP_C",
            "Raptor_Character_BP_C",
        ] {
            assert_eq!(fallback_parent_class(class), Some("PrimalDinoCharacter"), "{class}");
            let gen_cache = gen_net_cache_for(class).unwrap_or_else(|| panic!("{class} gen cache"));
            assert_eq!(gen_cache.max_field_index, stock.max_field_index, "{class} retry gate");
            let def = gen_cache.get_by_index(96).unwrap_or_else(|| panic!("{class} index 96"));
            assert_eq!(def.name, "PlayHitEffectPoint", "{class}");
            let params: Vec<&str> = def.params.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(params, ["DamageTaken", "DamageEvent", "PawnInstigator", "DamageCauser"], "{class}");
        }
        // The retry failure is reported, never suppressed behind the stock error.
        let err = rpc_retry_error(
            "unknown RPC field_net_index 96 in PrimalDinoCharacter",
            "FString narrow length 159383553 exceeds cap",
        );
        assert!(err.contains("unknown RPC field_net_index 96"), "{err}");
        assert!(err.contains("generated-cache retry failed"), "{err}");
        assert!(err.contains("FString narrow length 159383553"), "{err}");
    }

    /// Synthetic actor bunch: export block (actor + subobject outer chains),
    /// stably-named (classless static) spawn, then one stable subobject block.
    fn static_actor_bunch(
        ch_index: u32,
        actor_guid: NetworkGuid,
        sub_guid: NetworkGuid,
        cache: &NetGuidCache,
    ) -> Bunch {
        use crate::bitstream::BitWriter;
        let mut pm = PackageMapClient::new();
        let mut w = BitWriter::new();
        pm.write_export_block(&mut w, &[actor_guid, sub_guid], cache, 0);
        ActorSpawnHeader::stably_named(actor_guid).write_to(&mut w, &mut pm, cache);
        ContentBlockHeader::stable_subobject(true, sub_guid, false)
            .write_to(&mut w, &mut pm, cache);
        w.write_int_packed(0);
        let mut bunch = Bunch::new(ch_index, ChannelType::Actor, true, w);
        bunch.open = true;
        bunch.has_guids = true;
        bunch
    }

    /// Regression (run-R7qCUf): 134 stock / 52 Rust foliage subobjects sit on
    /// classless static actors, so decoded names alone (`Hierarchical..._1`
    /// on `InstancedFoliageActor_0`) collide across sublevels. The verified
    /// exported outer chain must ride along as `;object_path=...` on both the
    /// spawn and subobject events, identical across sessions whose static
    /// NetGUID assignments differ (paired captures), and distinct per sublevel.
    #[test]
    fn static_spawn_and_subobject_record_verified_object_path_across_sublevels() {
        use crate::bitstream::Guid;
        const ACTOR_A: &str = "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP:PersistentLevel.InstancedFoliageActor_0";
        const SUB_A: &str = "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP:PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1";
        const ACTOR_B: &str = "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP:PersistentLevel.InstancedFoliageActor_0";
        const SUB_B: &str = "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP:PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1";
        let build = |shift: usize| {
            let mut cache = NetGuidCache::new();
            for i in 0..shift {
                cache.register_static_path(
                    &format!("/Game/Dummy{i}.Dummy{i}_C"),
                    Guid::ZERO,
                );
            }
            let guids = [
                cache.register_static_path(ACTOR_A, Guid::ZERO),
                cache.register_static_path(SUB_A, Guid::ZERO),
                cache.register_static_path(ACTOR_B, Guid::ZERO),
                cache.register_static_path(SUB_B, Guid::ZERO),
            ];
            (cache, guids)
        };
        let decode_pair = |shift: usize| {
            let (cache, guids) = build(shift);
            let mut dec = PassiveDecoder::new();
            let mut events = Vec::new();
            for (slot, ch) in [(0usize, 7u32), (2, 8)] {
                let bunch = static_actor_bunch(ch, guids[slot], guids[slot + 1], &cache);
                let (mut evs, _) = dec.decode_bunch(WireDir::S2C, &bunch, 1000, &[]);
                events.append(&mut evs);
            }
            (events, guids)
        };
        let (events_a, guids_a) = decode_pair(0);
        // Paired capture: dummy registrations shift every static GUID, the
        // stable object paths must not move with them.
        let (events_b, guids_b) = decode_pair(3);
        assert_ne!(guids_a, guids_b, "paired captures must assign different static GUIDs");
        let detail = |events: &[WireEvent], kind: &str, guid: NetworkGuid| {
            events
                .iter()
                .find(|e| e.kind == kind && e.guid == Some(guid.0))
                .unwrap_or_else(|| panic!("{kind} for {guid:?} in {events:?}"))
                .detail
                .clone()
        };
        for (slot, expected_actor, expected_sub) in [
            (
                0usize,
                "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP.PersistentLevel.InstancedFoliageActor_0",
                "/Game/Maps/TheIslandSubMaps/A1_Near_WIP.A1_Near_WIP.PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1",
            ),
            (
                2,
                "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP.PersistentLevel.InstancedFoliageActor_0",
                "/Game/Maps/TheIslandSubMaps/B2_Far_WIP.B2_Far_WIP.PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_1",
            ),
        ] {
            assert_eq!(
                detail(&events_a, "spawn", guids_a[slot]).as_deref(),
                Some(format!(";object_path={expected_actor}").as_str()),
            );
            assert_eq!(
                detail(&events_a, "subobject", guids_a[slot + 1]).as_deref(),
                Some(format!(";object_path={expected_sub}").as_str()),
            );
            assert_eq!(
                detail(&events_b, "spawn", guids_b[slot]),
                detail(&events_a, "spawn", guids_a[slot]),
                "paired spawn path must be GUID-independent",
            );
            assert_eq!(
                detail(&events_b, "subobject", guids_b[slot + 1]),
                detail(&events_a, "subobject", guids_a[slot + 1]),
                "paired subobject path must be GUID-independent",
            );
        }
        // Same decoded names in both sublevels (the collision), different paths.
        let target = |events: &[WireEvent], guid: NetworkGuid| {
            events
                .iter()
                .find(|e| e.kind == "subobject" && e.guid == Some(guid.0))
                .unwrap()
                .target
                .clone()
        };
        assert_eq!(
            target(&events_a, guids_a[1]),
            target(&events_a, guids_a[3]),
            "leaf subobject names collide across sublevels: {events_a:?}",
        );
        assert_ne!(
            detail(&events_a, "subobject", guids_a[1]),
            detail(&events_a, "subobject", guids_a[3]),
        );
    }

    /// Negative cases: an exported entry whose outer was never exported must
    /// record no `object_path` (never guess), and neither must a dynamic GUID
    /// or a path containing the detail-token separator.
    #[test]
    fn static_object_path_requires_a_verified_outer_chain() {
        use crate::bitstream::Guid;
        use crate::netguid::NetGuidEntry;
        let mut cache = NetGuidCache::new();
        // Actor 301's outer 299 is absent from the export chain.
        cache.register_imported(NetGuidEntry {
            guid: NetworkGuid(301),
            outer: NetworkGuid(299),
            path_name: "InstancedFoliageActor_0".into(),
            package_guid: None,
            no_load: false,
        });
        cache.register_imported(NetGuidEntry {
            guid: NetworkGuid(303),
            outer: NetworkGuid(301),
            path_name: "HierarchicalInstancedStaticMeshComponent_1".into(),
            package_guid: None,
            no_load: false,
        });
        assert_eq!(verified_static_object_path(&cache, NetworkGuid(301)), None);
        assert_eq!(verified_static_object_path(&cache, NetworkGuid(303)), None);
        let dyn_guid = cache.assign_dynamic(NetworkGuid::INVALID, "Dodo_Character_BP_C_0");
        assert_eq!(verified_static_object_path(&cache, dyn_guid), None);
        let bad = cache.register_static_path(
            "/Game/Bad;Map.Bad;Map:PersistentLevel.Actor_0",
            Guid::ZERO,
        );
        assert_eq!(verified_static_object_path(&cache, bad), None);

        let bunch = static_actor_bunch(9, NetworkGuid(301), NetworkGuid(303), &cache);
        let mut dec = PassiveDecoder::new();
        let (events, _) = dec.decode_bunch(WireDir::S2C, &bunch, 1000, &[]);
        let spawn = events.iter().find(|e| e.kind == "spawn").expect("spawn event");
        assert_eq!(spawn.detail, None, "missing outer must not invent a path: {events:?}");
        let sub = events
            .iter()
            .find(|e| e.kind == "subobject")
            .expect("subobject event");
        assert_eq!(sub.detail, None, "missing outer must not invent a path: {events:?}");
        assert_eq!(
            sub.target.as_deref(),
            Some("HierarchicalInstancedStaticMeshComponent_1"),
            "decoded leaf identity is still recorded: {events:?}",
        );
    }

    /// Dynamic spawns keep their exact existing `loc`/`vel` detail and gain no
    /// `object_path` token (their NetGUID is session-volatile).
    #[test]
    fn dynamic_spawn_detail_is_preserved_without_object_path() {
        use crate::bitstream::{BitWriter, Guid, Rotator, Vec3};
        let mut cache = NetGuidCache::new();
        let archetype = cache.register_static_path(
            "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C",
            Guid::ZERO,
        );
        let actor = cache.assign_dynamic(NetworkGuid::INVALID, "Dodo_Character_BP_C_0");
        let mut pm = PackageMapClient::new();
        let mut w = BitWriter::new();
        pm.write_export_block(&mut w, &[archetype], &cache, 0);
        ActorSpawnHeader::dynamic(
            actor,
            archetype,
            Vec3 { x: 1.0, y: 2.0, z: 3.0 },
            Rotator::ZERO,
        )
        .write_to(&mut w, &mut pm, &cache);
        let mut bunch = Bunch::new(4, ChannelType::Actor, true, w);
        bunch.open = true;
        bunch.has_guids = true;
        let mut dec = PassiveDecoder::new();
        let (events, _) = dec.decode_bunch(WireDir::S2C, &bunch, 1000, &[]);
        let spawn = events.iter().find(|e| e.kind == "spawn").expect("spawn event");
        assert_eq!(
            spawn.detail.as_deref(),
            Some("loc=[1.0,2.0,3.0] vel=[0.0,0.0,0.0]"),
            "{events:?}",
        );
    }

    #[test]
    fn wire_event_jsonl_round_trips_shape() {
        let mut ev = WireEvent::new(42, WireDir::S2C, "props");
        ev.actor = Some("ShooterCharacter".into());
        ev.target = Some("ShooterCharacter/MyCharacterStatusComponent".into());
        ev.props = vec![("ReplicatedCurrentStatusValues[7]".into(), WireValue::Float(27.4))];
        let line = ev.to_json_line();
        assert!(line.contains("\"dir\":\"S2C\""), "{line}");
        assert!(line.contains("\"ReplicatedCurrentStatusValues[7]\":27.4"), "{line}");
        assert_eq!(
            extract_json_string_field(&line, "target").unwrap(),
            "ShooterCharacter/MyCharacterStatusComponent"
        );
    }
}
