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

use crate::actor_channel::{ActorSpawnHeader, ContentBlockHeader};
use crate::bitstream::BitReader;
use crate::control::ControlMessage;
use crate::gen_layouts::find_gen_class;
use crate::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use crate::packet::{Bunch, ChannelType, NetConnection, parse_ark_preconnect};
use crate::replayout::{ClassNetCache, PropValue, RepLayout};
use crate::sns::{SnsInbound, SnsTransport};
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
    if instance_name.contains("CharacterStatusComponent") {
        Some("PrimalCharacterStatusComponent")
    } else if instance_name.contains("InventoryComponent") {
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

/// Passive per-connection UE 4.5 decoder: turns copied wire datagrams (either direction) into
/// semantic [`WireEvent`]s without ever touching the forwarded stream.
pub struct PassiveDecoder {
    state: DecoderState,
    pm_c2s: PackageMapClient,
    pm_s2c: PackageMapClient,
    conn_c2s: NetConnection,
    conn_s2c: NetConnection,
    sns_c2s: SnsTransport,
    sns_s2c: SnsTransport,
    sns_s2c_primed_for: Option<SocketAddr>,
    pub record_datagrams: bool,
}

impl PassiveDecoder {
    pub fn new() -> Self {
        Self {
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
            sns_s2c_primed_for: None,
            record_datagrams: true,
        }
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
        if parse_ark_preconnect(raw).is_some() {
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
        // SNS unwrap. The C2S direction is client-initiated, so the server-side transport
        // builds its session from the client's own ConnectRequest. The S2C direction is
        // server-initiated (no session would ever be created by `handle_inbound`), so we prime
        // a mirror transport with a synthetic ConnectRequest and patch the *sniffed copy's*
        // `to_conn_id` to the mirror session's id; the forwarded bytes are never touched.
        let inbound = match dir {
            WireDir::C2S => self.sns_c2s.handle_inbound(sns_peer, raw, now_secs),
            WireDir::S2C => self.sniff_s2c_sns(sns_peer, raw, now_secs),
        };
        match inbound {
            SnsInbound::PassThroughRaw => {
                stats.raw_datagrams += 1;
                self.feed_ue(dir, raw, t_ms, stats, events);
            }
            SnsInbound::Control { kind, detail, .. } => {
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

    /// S2C SNS sniffing via the primed mirror transport (see [`Self::observe`]).
    fn sniff_s2c_sns(&mut self, upstream_peer: SocketAddr, raw: &[u8], now_secs: f64) -> SnsInbound {
        if raw.is_empty() || (raw[0] & 0x80) == 0 {
            return SnsInbound::PassThroughRaw;
        }
        if self.sns_s2c_primed_for != Some(upstream_peer) {
            let _ = self
                .sns_s2c
                .handle_inbound(upstream_peer, &synthetic_connect_request(), now_secs);
            self.sns_s2c_primed_for = Some(upstream_peer);
        }
        let Some(sess) = self.sns_s2c.session(&upstream_peer) else {
            return SnsInbound::PassThroughRaw;
        };
        let want_conn = sess.server_conn_id;
        let mut patched = raw.to_vec();
        if patched.len() >= 5 {
            patched[1..5].copy_from_slice(&want_conn.to_le_bytes());
        }
        self.sns_s2c.handle_inbound(upstream_peer, &patched, now_secs)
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
        let result = match dir {
            WireDir::C2S => self.conn_c2s.received_packet(payload, now_secs),
            WireDir::S2C => self.conn_s2c.received_packet(payload, now_secs),
        };
        match result {
            Ok(res) => {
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
        if bunch.has_guids && let Err(e) = pm.read_export_block(&mut r, cache) {
            events.push(raw_event(
                t_ms,
                dir,
                bunch,
                ch_type_name,
                &bunch.data,
                &format!("NetGUID export block decode failed: {e}"),
            ));
            return (events, false);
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
                    let actor_class = spawn
                        .archetype_guid
                        .is_valid()
                        .then(|| cache.full_path(spawn.archetype_guid))
                        .flatten()
                        .map(|p| short_class_name(&p))
                        .unwrap_or_default();
                    channels.insert(
                        bunch.ch_index,
                        ChannelInfo {
                            actor_guid,
                            actor_class: actor_class.clone(),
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

        let actor_class = channels
            .get(&bunch.ch_index)
            .map(|c| c.actor_class.clone())
            .unwrap_or_default();

        while r.bits_left() >= 2 {
            let hdr = match dir {
                WireDir::S2C => ContentBlockHeader::read_from(&mut r, actor_guid, pm, cache),
                WireDir::C2S => ContentBlockHeader::read_from_client(&mut r, actor_guid, pm, cache),
            };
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
                let (identity, class) = subobject_identity(cache, &actor_class, &hdr);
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
                        &format!("no RepLayout for class '{target_class}'"),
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
                            let Some(v) = layout.get_by_name(vals, name) else {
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
                        events.push(ev);
                    }
                }
            } else {
                let resolved = resolve_class(class_cache, if hdr.is_actor { &actor_class } else { &target_class });
                let Some(net_cache) = &resolved.1 else {
                    full = false;
                    let mut ev = raw_event(
                        t_ms,
                        dir,
                        bunch,
                        ch_type_name,
                        &payload,
                        &format!("no ClassNetCache for class '{target_class}'"),
                    );
                    ev.guid = Some(target_guid.0);
                    ev.actor_guid = Some(actor_guid.0);
                    ev.actor = non_empty(&actor_class);
                    ev.target = non_empty(&target_identity);
                    events.push(ev);
                    continue;
                };
                let net_cache = (*net_cache).clone();
                match net_cache.decode_rpc(&mut pr, pm, cache) {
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
                        for (i, arg) in rpc.args.iter().enumerate() {
                            let pname = param_names.get(i).cloned().unwrap_or_else(|| format!("arg{i}"));
                            ev.args.push((pname, WireValue::from_prop(arg)));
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

/// Replays the recorded C2S datagram stream of a `.wire.jsonl` trace against a server over
/// loopback UDP (headless, no `ShooterGame.exe` boot), decoding the server's S2C reaction into
/// `out` events. Sends every recorded C2S datagram verbatim in order; the send is paced at ~1 ms
/// per datagram so even long traces finish well inside 5 seconds of wall time. Returns the
/// decode stats gathered over the replay session.
pub fn replay_trace(
    trace_text: &str,
    server: SocketAddr,
    out: &dyn WireEventSink,
) -> Result<DecodeStats, String> {
    let mut datagrams: Vec<Vec<u8>> = Vec::new();
    for line in trace_text.lines() {
        let line = line.trim();
        if line.is_empty() || !line.contains("\"kind\":\"datagram\"") || !line.contains("\"dir\":\"C2S\"") {
            continue;
        }
        if let Some(hex) = extract_json_string_field(line, "hex") {
            let bytes = decode_hex(&hex).ok_or_else(|| "corrupt datagram hex in trace".to_string())?;
            datagrams.push(bytes);
        }
    }
    if datagrams.is_empty() {
        return Err(
            "trace contains no recorded C2S datagrams (record with datagrams enabled to replay)"
                .to_string(),
        );
    }
    let sock = UdpSocket::bind(any_addr()).map_err(|e| format!("bind replay socket: {e}"))?;
    sock.connect(server)
        .map_err(|e| format!("connect replay socket to {server}: {e}"))?;
    sock.set_nonblocking(true)
        .map_err(|e| format!("set replay socket nonblocking: {e}"))?;
    let mut decoder = PassiveDecoder::new();
    decoder.record_datagrams = false;
    let mut stats = DecodeStats::default();
    let peer = sock.local_addr().unwrap_or_else(|_| any_addr());
    let send_deadline = std::time::Instant::now() + Duration::from_secs(5);
    for pkt in &datagrams {
        let _ = sock.send(pkt);
        std::thread::sleep(Duration::from_millis(1));
        if std::time::Instant::now() > send_deadline {
            break;
        }
    }
    // Drain whatever the server sends back within a short bounded window.
    let drain_deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut buf = [0u8; 65_536];
    while std::time::Instant::now() < drain_deadline {
        match sock.recv(&mut buf) {
            Ok(n) => {
                let raw = buf[..n].to_vec();
                let mut events = Vec::new();
                let mut st = DecodeStats::default();
                decoder.observe(WireDir::S2C, &raw, peer, now_ms(), &mut st, &mut events);
                stats.add(&st);
                for ev in &events {
                    out.record(ev);
                }
            }
            Err(ref e) if would_block(e) => std::thread::sleep(Duration::from_millis(2)),
            Err(_) => break,
        }
    }
    Ok(stats)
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
mod tests {
    use super::*;
    use crate::a2s::{A2sState, parse_a2s_info};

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

    #[test]
    fn synthetic_connect_request_primes_sns_session() {
        let mut transport = SnsTransport::new(0);
        let peer: SocketAddr = "127.0.0.1:40100".parse().unwrap();
        let inbound = transport.handle_inbound(peer, &synthetic_connect_request(), 1.0);
        assert!(matches!(inbound, SnsInbound::Control { .. }), "{inbound:?}");
        assert!(transport.is_sns_peer(&peer));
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
