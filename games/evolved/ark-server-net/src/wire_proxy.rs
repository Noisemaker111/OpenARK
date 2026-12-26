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
mod recorded_layout;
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
    placed: &HashMap<String, String>,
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
    if let Some(class) = cache.full_path(actor).and_then(|path| placed.get(&path.to_ascii_lowercase())) {
        return Some(class.clone());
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
    /// The class of each thing the map holds, by its path in lower case, as the recording's server had it.
    placed: HashMap<String, String>,
}

// The wire has no presence flag for item stats. Cache the class decision per
// connection by full export path, independently of the peer's numerical GUIDs.
#[derive(Default)]
struct ItemLayouts {
    cooked: ark_package::item_cdo::ItemCdoCache,
    decisions: HashMap<String, Option<bool>>,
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
        *self.decisions.entry(path.to_owned()).or_insert_with(|| {
            self.cooked.mod_roots.clear();
            if let Some((folder,_)) = package.strip_prefix("/Game/Mods/").and_then(|p| p.split_once('/'))
                && let Some(Some(dir)) = self.mods.get(&folder.to_ascii_lowercase())
            {
                self.cooked.mod_roots.push(dir.clone());
            }
            let cooked = self.cooked.exported_item_stats(package, class);
            // A score is never a guess: an item its own file does not settle stays unreadable.
            if SCORING.get().is_some() { return cooked; }
            Some(cooked.unwrap_or_else(|| ark_package::item_cdo::heuristic_use_item_stats_for_class(class)))
        })
    }
}

static SCORING: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Every decoder made from here on reads item layouts from these game files and never guesses one, and names the files and map
/// objects a message points at (`path` events).
pub fn score_with(content: &Path) {
    let _ = SCORING.set(content.to_path_buf());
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
    /// Reads everything by the real server's own layouts, as they were in the recorded session.
    fn recorded(&mut self, layout: &str) -> Result<(), String> {
        let dump = ark_contracts::net_layout::parse(layout)?;
        self.recorded_rpcs = recorded_rpc::caches(&dump)?;
        recorded_layout::seed(&mut self.state, &dump);
        Ok(())
    }

    pub fn new() -> Self {
        Self {
            recorded_rpcs: HashMap::new(),
            item_layouts: {
                let mut layouts = ItemLayouts::default();
                let named = std::env::var_os("OPENARK_CONTENT_DIR").filter(|r| !r.is_empty()).map(std::path::PathBuf::from);
                if let Some(root) = SCORING.get().cloned().or(named) {
                    layouts.mods = ark_package::item_cdo::ItemCdoCache::recording_roots(&root);
                    layouts.cooked.content_roots.push(root);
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
            placed,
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
                    let Some(path) = cache.full_path(guid) else { continue };
                    if let Some(stats) = self.item_layouts.hint(&path) {
                        pm.set_item_stats_hint(guid, stats);
                    }
                    if SCORING.get().is_some() {
                        let mut ev = WireEvent::new(t_ms, dir, "path");
                        ev.guid = Some(guid.0);
                        ev.name = Some(path);
                        events.push(ev);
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
                    let actor_class = channel_actor_class(cache, placed, level_classes, actor_guid, spawn.archetype_guid)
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
            && let Some(class) = channel_actor_class(cache, placed, level_classes, info.actor_guid, info.archetype_guid)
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
            } else if payload_bits == 0 {
                // A block with nothing in it only says its component is there, as a creature's does when it has no value of its own.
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
                let generated;
                let mut net_cache = net_cache;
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
                            generated = gen_cache;
                            net_cache = &generated;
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


mod proxy;
pub use proxy::*;

#[cfg(test)]
mod recorded_inputs;
#[cfg(test)]
mod tests;
