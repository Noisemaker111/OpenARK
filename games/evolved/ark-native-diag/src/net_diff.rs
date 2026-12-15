//! Offline bit-level network diff oracle (`net-diff`): compact binary (`ARKN`) and JSONL packet
//! trace codec plus a sub-10 ms comparator that pinpoints the exact first divergent sequence,
//! channel, bunch flags, bit offset, hex context, and covering `FRepLayout` property name.

use crate::json::{JsonObj, JsonValue, parse as parse_json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;
use ue_archive::{Reader, Writer};

/// Binary magic for compact `.arknet` packet traces.
pub const NET_TRACE_MAGIC: [u8; 4] = *b"ARKN";
pub const NET_TRACE_VERSION: u16 = 1;

/// Packet direction on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    ServerToClient = 0,
    ClientToServer = 1,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::ServerToClient => "S2C",
            Direction::ClientToServer => "C2S",
        }
    }

    pub fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            0 => Ok(Direction::ServerToClient),
            1 => Ok(Direction::ClientToServer),
            other => Err(format!("unknown packet direction {other}")),
        }
    }

    pub fn from_str_tag(s: &str) -> Result<Self, String> {
        match s {
            "S2C" | "s2c" | "server_to_client" => Ok(Direction::ServerToClient),
            "C2S" | "c2s" | "client_to_server" => Ok(Direction::ClientToServer),
            other => Err(format!("unknown packet direction '{other}'")),
        }
    }
}

/// UE 4.5 `FOutBunch` / `FInBunch` header flags packed into one byte.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BunchFlags(pub u8);

impl BunchFlags {
    pub const CONTROL: u8 = 1 << 0;
    pub const OPEN: u8 = 1 << 1;
    pub const CLOSE: u8 = 1 << 2;
    pub const DORMANT: u8 = 1 << 3;
    pub const RELIABLE: u8 = 1 << 4;
    pub const PARTIAL: u8 = 1 << 5;
    pub const PARTIAL_INITIAL: u8 = 1 << 6;
    pub const PARTIAL_FINAL: u8 = 1 << 7;

    const TABLE: &[(u8, &str)] = &[
        (BunchFlags::CONTROL, "CONTROL"),
        (BunchFlags::OPEN, "OPEN"),
        (BunchFlags::CLOSE, "CLOSE"),
        (BunchFlags::DORMANT, "DORMANT"),
        (BunchFlags::RELIABLE, "RELIABLE"),
        (BunchFlags::PARTIAL, "PARTIAL"),
        (BunchFlags::PARTIAL_INITIAL, "PARTIAL_INITIAL"),
        (BunchFlags::PARTIAL_FINAL, "PARTIAL_FINAL"),
    ];

    pub fn format_names(self) -> String {
        let mut names = Vec::new();
        for &(bit, name) in Self::TABLE {
            if self.0 & bit != 0 {
                names.push(name);
            }
        }
        if names.is_empty() {
            "NONE".to_string()
        } else {
            names.join("|")
        }
    }

    pub fn format_delta(expected: BunchFlags, actual: BunchFlags) -> String {
        let mut parts = Vec::new();
        for &(bit, name) in Self::TABLE {
            let e = expected.0 & bit != 0;
            let a = actual.0 & bit != 0;
            if !e && a {
                parts.push(format!("+{name}"));
            } else if e && !a {
                parts.push(format!("-{name}"));
            }
        }
        parts.join(" ")
    }
}

/// Decoded `FRepLayout` property delta mapped onto a bit range of a bunch payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepPropertyDelta {
    pub handle: u16,
    pub property_name: String,
    pub bit_offset: u32,
    pub bit_len: u32,
    pub value_summary: String,
}

/// One recorded packet/bunch in a network trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PacketRecord {
    pub direction: Direction,
    pub tick: u64,
    pub sequence: u32,
    pub channel: u16,
    pub channel_type: String,
    pub bunch_flags: BunchFlags,
    /// Exact number of valid LSB-first bits in `payload` (matching UE4 `FBitWriter`).
    pub payload_bit_len: u32,
    pub payload: Vec<u8>,
    pub rep_deltas: Vec<RepPropertyDelta>,
}

impl PacketRecord {
    /// Returns the `RepPropertyDelta` whose bit range `[bit_offset, bit_offset + bit_len)` covers `bit`.
    pub fn property_at_bit(&self, bit: u32) -> Option<&RepPropertyDelta> {
        self.rep_deltas
            .iter()
            .find(|d| bit >= d.bit_offset && bit < d.bit_offset.saturating_add(d.bit_len))
    }
}

/// Recorded packet trace (ordered sequence of bunches/packets).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PacketTrace {
    pub packets: Vec<PacketRecord>,
}

/// Options controlling network trace comparison.
#[derive(Clone, Copy, Debug)]
pub struct NetDiffOptions {
    /// Stop after recording this many divergences (`1` = fail-fast first divergence).
    pub max_diffs: usize,
    /// Ignore `tick` differences when comparing otherwise identical wire sequences.
    pub ignore_tick: bool,
}

impl Default for NetDiffOptions {
    fn default() -> Self {
        Self { max_diffs: 1, ignore_tick: false }
    }
}

/// Exact classification of a packet divergence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetDivergenceKind {
    PacketCount {
        expected_count: usize,
        actual_count: usize,
    },
    Direction {
        expected: Direction,
        actual: Direction,
    },
    Tick {
        expected: u64,
        actual: u64,
    },
    Sequence {
        expected: u32,
        actual: u32,
    },
    Channel {
        expected: u16,
        actual: u16,
    },
    BunchFlags {
        expected: BunchFlags,
        actual: BunchFlags,
        delta: String,
    },
    PayloadBitLen {
        expected: u32,
        actual: u32,
    },
    PayloadBit {
        bit_offset: u32,
        byte_offset: usize,
        bit_in_byte: u8,
        expected_bit: u8,
        actual_bit: u8,
        expected_byte: u8,
        actual_byte: u8,
        hex_context_expected: String,
        hex_context_actual: String,
        property_name: Option<String>,
        property_handle: Option<u16>,
        property_rel_bit: Option<u32>,
        expected_prop_value: Option<String>,
        actual_prop_value: Option<String>,
    },
    RepProperty {
        delta_index: usize,
        expected_handle: Option<u16>,
        actual_handle: Option<u16>,
        property_name: String,
        expected_value: Option<String>,
        actual_value: Option<String>,
        bit_offset: u32,
    },
}

/// One diagnosed divergence between expected and actual packet traces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetDivergence {
    pub packet_index: usize,
    pub direction: Direction,
    pub tick: u64,
    pub sequence: u32,
    pub channel: u16,
    pub channel_type: String,
    pub bunch_flags: BunchFlags,
    pub kind: NetDivergenceKind,
}

/// Complete network diff oracle result.
#[derive(Clone, Debug)]
pub struct NetDiffReport {
    pub expected_packets: usize,
    pub actual_packets: usize,
    pub packets_compared: usize,
    pub bits_compared: u64,
    pub elapsed_ms: f64,
    pub divergences: Vec<NetDivergence>,
}

impl NetDiffReport {
    pub fn is_identical(&self) -> bool {
        self.divergences.is_empty()
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let status = if self.is_identical() { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "net-diff [{status}]: compared {} packets ({} bits, expected={} actual={}) in {:.3} ms — {} divergence(s)",
            self.packets_compared,
            self.bits_compared,
            self.expected_packets,
            self.actual_packets,
            self.elapsed_ms,
            self.divergences.len(),
        );
        for d in &self.divergences {
            let _ = writeln!(
                out,
                "  packet #{} [{} tick={} seq={} ch={} ({}) flags=0x{:02x} {}]:",
                d.packet_index,
                d.direction.as_str(),
                d.tick,
                d.sequence,
                d.channel,
                d.channel_type,
                d.bunch_flags.0,
                d.bunch_flags.format_names(),
            );
            match &d.kind {
                NetDivergenceKind::PacketCount { expected_count, actual_count } => {
                    let _ = writeln!(out, "    packet count mismatch: expected {expected_count}, actual {actual_count}");
                }
                NetDivergenceKind::Direction { expected, actual } => {
                    let _ = writeln!(out, "    direction mismatch: expected {}, actual {}", expected.as_str(), actual.as_str());
                }
                NetDivergenceKind::Tick { expected, actual } => {
                    let _ = writeln!(out, "    tick mismatch: expected {expected}, actual {actual}");
                }
                NetDivergenceKind::Sequence { expected, actual } => {
                    let _ = writeln!(out, "    sequence mismatch: expected {expected}, actual {actual}");
                }
                NetDivergenceKind::Channel { expected, actual } => {
                    let _ = writeln!(out, "    channel mismatch: expected {expected}, actual {actual}");
                }
                NetDivergenceKind::BunchFlags { expected, actual, delta } => {
                    let _ = writeln!(
                        out,
                        "    bunch flags mismatch: expected 0x{:02x} ({}) vs actual 0x{:02x} ({}) [{}]",
                        expected.0,
                        expected.format_names(),
                        actual.0,
                        actual.format_names(),
                        delta,
                    );
                }
                NetDivergenceKind::PayloadBitLen { expected, actual } => {
                    let _ = writeln!(out, "    payload bit length mismatch: expected {expected} bits, actual {actual} bits");
                }
                NetDivergenceKind::PayloadBit {
                    bit_offset,
                    byte_offset,
                    bit_in_byte,
                    expected_bit,
                    actual_bit,
                    expected_byte,
                    actual_byte,
                    hex_context_expected,
                    hex_context_actual,
                    property_name,
                    property_handle,
                    property_rel_bit,
                    expected_prop_value,
                    actual_prop_value,
                } => {
                    let _ = writeln!(
                        out,
                        "    first divergent bit: bit_offset={bit_offset} (byte {byte_offset}, bit {bit_in_byte}): expected {expected_bit} (0x{expected_byte:02x}) vs actual {actual_bit} (0x{actual_byte:02x})"
                    );
                    if let Some(prop) = property_name {
                        let handle_str = property_handle.map(|h| format!(" handle={h}")).unwrap_or_default();
                        let rel_str = property_rel_bit.map(|r| format!(" +bit {r}")).unwrap_or_default();
                        let _ = writeln!(out, "    FRepLayout property: {prop}{handle_str}{rel_str}");
                        if expected_prop_value.is_some() || actual_prop_value.is_some() {
                            let _ = writeln!(
                                out,
                                "    property values: expected={} actual={}",
                                expected_prop_value.as_deref().unwrap_or("<none>"),
                                actual_prop_value.as_deref().unwrap_or("<none>"),
                            );
                        }
                    }
                    let _ = writeln!(out, "    expected hex: {hex_context_expected}");
                    let _ = writeln!(out, "    actual   hex: {hex_context_actual}");
                }
                NetDivergenceKind::RepProperty {
                    delta_index,
                    expected_handle,
                    actual_handle,
                    property_name,
                    expected_value,
                    actual_value,
                    bit_offset,
                } => {
                    let _ = writeln!(
                        out,
                        "    FRepLayout delta #{delta_index} mismatch at bit {bit_offset}: property={property_name} handle={expected_handle:?}->{actual_handle:?} value={} -> {}",
                        expected_value.as_deref().unwrap_or("<none>"),
                        actual_value.as_deref().unwrap_or("<none>"),
                    );
                }
            }
        }
        out
    }

    pub fn to_json(&self) -> String {
        let mut divs = String::from("[");
        for (i, d) in self.divergences.iter().enumerate() {
            if i > 0 {
                divs.push(',');
            }
            let mut obj = JsonObj::new();
            obj.u64("packet_index", d.packet_index as u64)
                .str("direction", d.direction.as_str())
                .u64("tick", d.tick)
                .u64("sequence", d.sequence as u64)
                .u64("channel", d.channel as u64)
                .str("channel_type", &d.channel_type)
                .u64("bunch_flags", d.bunch_flags.0 as u64)
                .str("bunch_flags_names", &d.bunch_flags.format_names());
            match &d.kind {
                NetDivergenceKind::PacketCount { expected_count, actual_count } => {
                    obj.str("kind", "packet_count")
                        .u64("expected_count", *expected_count as u64)
                        .u64("actual_count", *actual_count as u64);
                }
                NetDivergenceKind::Direction { expected, actual } => {
                    obj.str("kind", "direction")
                        .str("expected", expected.as_str())
                        .str("actual", actual.as_str());
                }
                NetDivergenceKind::Tick { expected, actual } => {
                    obj.str("kind", "tick").u64("expected", *expected).u64("actual", *actual);
                }
                NetDivergenceKind::Sequence { expected, actual } => {
                    obj.str("kind", "sequence")
                        .u64("expected", *expected as u64)
                        .u64("actual", *actual as u64);
                }
                NetDivergenceKind::Channel { expected, actual } => {
                    obj.str("kind", "channel")
                        .u64("expected", *expected as u64)
                        .u64("actual", *actual as u64);
                }
                NetDivergenceKind::BunchFlags { expected, actual, delta } => {
                    obj.str("kind", "bunch_flags")
                        .u64("expected", expected.0 as u64)
                        .str("expected_names", &expected.format_names())
                        .u64("actual", actual.0 as u64)
                        .str("actual_names", &actual.format_names())
                        .str("delta", delta);
                }
                NetDivergenceKind::PayloadBitLen { expected, actual } => {
                    obj.str("kind", "payload_bit_len")
                        .u64("expected", *expected as u64)
                        .u64("actual", *actual as u64);
                }
                NetDivergenceKind::PayloadBit {
                    bit_offset,
                    byte_offset,
                    bit_in_byte,
                    expected_bit,
                    actual_bit,
                    expected_byte,
                    actual_byte,
                    hex_context_expected,
                    hex_context_actual,
                    property_name,
                    property_handle,
                    property_rel_bit,
                    expected_prop_value,
                    actual_prop_value,
                } => {
                    obj.str("kind", "payload_bit")
                        .u64("bit_offset", *bit_offset as u64)
                        .u64("byte_offset", *byte_offset as u64)
                        .u64("bit_in_byte", *bit_in_byte as u64)
                        .u64("expected_bit", *expected_bit as u64)
                        .u64("actual_bit", *actual_bit as u64)
                        .u64("expected_byte", *expected_byte as u64)
                        .u64("actual_byte", *actual_byte as u64)
                        .str("hex_context_expected", hex_context_expected)
                        .str("hex_context_actual", hex_context_actual)
                        .opt_str("property_name", property_name.as_deref())
                        .opt_u64("property_handle", property_handle.map(u64::from))
                        .opt_u64("property_rel_bit", property_rel_bit.map(u64::from))
                        .opt_str("expected_prop_value", expected_prop_value.as_deref())
                        .opt_str("actual_prop_value", actual_prop_value.as_deref());
                }
                NetDivergenceKind::RepProperty {
                    delta_index,
                    expected_handle,
                    actual_handle,
                    property_name,
                    expected_value,
                    actual_value,
                    bit_offset,
                } => {
                    obj.str("kind", "rep_property")
                        .u64("delta_index", *delta_index as u64)
                        .opt_u64("expected_handle", expected_handle.map(u64::from))
                        .opt_u64("actual_handle", actual_handle.map(u64::from))
                        .str("property_name", property_name)
                        .opt_str("expected_value", expected_value.as_deref())
                        .opt_str("actual_value", actual_value.as_deref())
                        .u64("bit_offset", *bit_offset as u64);
                }
            }
            divs.push_str(&obj.finish());
        }
        divs.push(']');

        let mut root = JsonObj::new();
        root.str("schema", "ark-net-diff/v1")
            .bool("pass", self.is_identical())
            .u64("expected_packets", self.expected_packets as u64)
            .u64("actual_packets", self.actual_packets as u64)
            .u64("packets_compared", self.packets_compared as u64)
            .u64("bits_compared", self.bits_compared)
            .f64("elapsed_ms", (self.elapsed_ms * 1000.0).round() / 1000.0)
            .raw("divergences", &divs);
        root.finish()
    }
}

/// Compares two packet traces at bit granularity.
pub fn diff_traces(expected: &PacketTrace, actual: &PacketTrace, opts: &NetDiffOptions) -> NetDiffReport {
    let started = Instant::now();
    let limit = opts.max_diffs.max(1);
    let mut divergences = Vec::new();
    let shared = expected.packets.len().min(actual.packets.len());
    let mut packets_compared = 0usize;
    let mut bits_compared = 0u64;

    for idx in 0..shared {
        let exp = &expected.packets[idx];
        let act = &actual.packets[idx];
        packets_compared += 1;

        if let Some(kind) = compare_packet(exp, act, opts, &mut bits_compared) {
            divergences.push(NetDivergence {
                packet_index: idx,
                direction: exp.direction,
                tick: exp.tick,
                sequence: exp.sequence,
                channel: exp.channel,
                channel_type: exp.channel_type.clone(),
                bunch_flags: exp.bunch_flags,
                kind,
            });
            if divergences.len() >= limit {
                break;
            }
        }
    }

    if divergences.len() < limit && expected.packets.len() != actual.packets.len() {
        let first_extra = shared;
        let sample = expected.packets.get(first_extra).or_else(|| actual.packets.get(first_extra));
        let (dir, tick, seq, ch, ch_type, flags) = match sample {
            Some(p) => (p.direction, p.tick, p.sequence, p.channel, p.channel_type.clone(), p.bunch_flags),
            None => (Direction::ServerToClient, 0, 0, 0, String::new(), BunchFlags(0)),
        };
        divergences.push(NetDivergence {
            packet_index: first_extra,
            direction: dir,
            tick,
            sequence: seq,
            channel: ch,
            channel_type: ch_type,
            bunch_flags: flags,
            kind: NetDivergenceKind::PacketCount {
                expected_count: expected.packets.len(),
                actual_count: actual.packets.len(),
            },
        });
    }

    NetDiffReport {
        expected_packets: expected.packets.len(),
        actual_packets: actual.packets.len(),
        packets_compared,
        bits_compared,
        elapsed_ms: started.elapsed().as_secs_f64() * 1_000.0,
        divergences,
    }
}

fn compare_packet(
    exp: &PacketRecord,
    act: &PacketRecord,
    opts: &NetDiffOptions,
    bits_compared: &mut u64,
) -> Option<NetDivergenceKind> {
    if exp.direction != act.direction {
        return Some(NetDivergenceKind::Direction { expected: exp.direction, actual: act.direction });
    }
    if !opts.ignore_tick && exp.tick != act.tick {
        return Some(NetDivergenceKind::Tick { expected: exp.tick, actual: act.tick });
    }
    if exp.sequence != act.sequence {
        return Some(NetDivergenceKind::Sequence { expected: exp.sequence, actual: act.sequence });
    }
    if exp.channel != act.channel {
        return Some(NetDivergenceKind::Channel { expected: exp.channel, actual: act.channel });
    }
    if exp.bunch_flags != act.bunch_flags {
        return Some(NetDivergenceKind::BunchFlags {
            expected: exp.bunch_flags,
            actual: act.bunch_flags,
            delta: BunchFlags::format_delta(exp.bunch_flags, act.bunch_flags),
        });
    }
    if exp.payload_bit_len != act.payload_bit_len {
        return Some(NetDivergenceKind::PayloadBitLen {
            expected: exp.payload_bit_len,
            actual: act.payload_bit_len,
        });
    }

    let bit_len = exp.payload_bit_len;
    if let Some((bit_offset, byte_offset, bit_in_byte, exp_byte, act_byte)) =
        find_first_bit_diff(&exp.payload, &act.payload, bit_len)
    {
        *bits_compared += u64::from(bit_offset) + 1;
        let exp_bit = (exp_byte >> bit_in_byte) & 1;
        let act_bit = (act_byte >> bit_in_byte) & 1;
        let exp_prop = exp.property_at_bit(bit_offset);
        let act_prop = act.property_at_bit(bit_offset);
        let covering = exp_prop.or(act_prop);
        return Some(NetDivergenceKind::PayloadBit {
            bit_offset,
            byte_offset,
            bit_in_byte,
            expected_bit: exp_bit,
            actual_bit: act_bit,
            expected_byte: exp_byte,
            actual_byte: act_byte,
            hex_context_expected: format_hex_context(&exp.payload, byte_offset),
            hex_context_actual: format_hex_context(&act.payload, byte_offset),
            property_name: covering.map(|p| p.property_name.clone()),
            property_handle: covering.map(|p| p.handle),
            property_rel_bit: covering.map(|p| bit_offset.saturating_sub(p.bit_offset)),
            expected_prop_value: exp_prop.map(|p| p.value_summary.clone()),
            actual_prop_value: act_prop.map(|p| p.value_summary.clone()),
        });
    }
    *bits_compared += u64::from(bit_len);

    // Check decoded FRepLayout deltas even when raw bits were identical or omitted.
    let shared_deltas = exp.rep_deltas.len().min(act.rep_deltas.len());
    for i in 0..shared_deltas {
        let ed = &exp.rep_deltas[i];
        let ad = &act.rep_deltas[i];
        if ed != ad {
            return Some(NetDivergenceKind::RepProperty {
                delta_index: i,
                expected_handle: Some(ed.handle),
                actual_handle: Some(ad.handle),
                property_name: ed.property_name.clone(),
                expected_value: Some(ed.value_summary.clone()),
                actual_value: Some(ad.value_summary.clone()),
                bit_offset: ed.bit_offset,
            });
        }
    }
    if exp.rep_deltas.len() != act.rep_deltas.len() {
        let extra_e = exp.rep_deltas.get(shared_deltas);
        let extra_a = act.rep_deltas.get(shared_deltas);
        let name = extra_e
            .or(extra_a)
            .map(|d| d.property_name.clone())
            .unwrap_or_else(|| "<missing>".into());
        let bit_offset = extra_e.or(extra_a).map_or(0, |d| d.bit_offset);
        return Some(NetDivergenceKind::RepProperty {
            delta_index: shared_deltas,
            expected_handle: extra_e.map(|d| d.handle),
            actual_handle: extra_a.map(|d| d.handle),
            property_name: name,
            expected_value: extra_e.map(|d| d.value_summary.clone()),
            actual_value: extra_a.map(|d| d.value_summary.clone()),
            bit_offset,
        });
    }

    None
}

/// Fast slice equality for full bytes + masked tail byte, returning the exact LSB-first first
/// differing bit index `(bit_offset, byte_offset, bit_in_byte, exp_byte, act_byte)`.
fn find_first_bit_diff(a: &[u8], b: &[u8], bit_len: u32) -> Option<(u32, usize, u8, u8, u8)> {
    if bit_len == 0 {
        return None;
    }
    let full_bytes = (bit_len / 8) as usize;
    let rem_bits = (bit_len % 8) as u8;

    let a_full = a.get(..full_bytes);
    let b_full = b.get(..full_bytes);
    if let (Some(af), Some(bf)) = (a_full, b_full) {
        if af != bf {
            for i in 0..full_bytes {
                let xor = af[i] ^ bf[i];
                if xor != 0 {
                    let bit_in_byte = xor.trailing_zeros() as u8;
                    return Some(((i as u32) * 8 + u32::from(bit_in_byte), i, bit_in_byte, af[i], bf[i]));
                }
            }
        }
    } else {
        for i in 0..full_bytes {
            let av = a.get(i).copied().unwrap_or(0);
            let bv = b.get(i).copied().unwrap_or(0);
            let xor = av ^ bv;
            if xor != 0 {
                let bit_in_byte = xor.trailing_zeros() as u8;
                return Some(((i as u32) * 8 + u32::from(bit_in_byte), i, bit_in_byte, av, bv));
            }
        }
    }

    if rem_bits > 0 {
        let mask = (1u8 << rem_bits) - 1;
        let av = a.get(full_bytes).copied().unwrap_or(0);
        let bv = b.get(full_bytes).copied().unwrap_or(0);
        let xor = (av ^ bv) & mask;
        if xor != 0 {
            let bit_in_byte = xor.trailing_zeros() as u8;
            return Some((
                (full_bytes as u32) * 8 + u32::from(bit_in_byte),
                full_bytes,
                bit_in_byte,
                av,
                bv,
            ));
        }
    }
    None
}

/// Formats a ±8 byte hex window around `focus_byte`, highlighting `focus_byte` in `>>XX<<`.
fn format_hex_context(payload: &[u8], focus_byte: usize) -> String {
    if payload.is_empty() {
        return "<empty>".to_string();
    }
    let start = focus_byte.saturating_sub(8);
    let end = (focus_byte + 9).min(payload.len());
    let mut out = String::new();
    let _ = write!(out, "[+0x{start:04x}]");
    for (idx, &byte) in payload.iter().enumerate().take(end).skip(start) {
        out.push(' ');
        if idx == focus_byte {
            let _ = write!(out, ">>{byte:02x}<<");
        } else {
            let _ = write!(out, "{byte:02x}");
        }
    }
    out
}

fn intern_str<'a>(s: &'a str, strings: &mut Vec<&'a str>, map: &mut HashMap<&'a str, u32>) -> u32 {
    if let Some(&id) = map.get(s) {
        id
    } else {
        let id = strings.len() as u32;
        strings.push(s);
        map.insert(s, id);
        id
    }
}

/// Encodes a [`PacketTrace`] into the compact binary `ARKN` format.
pub fn encode_binary(trace: &PacketTrace) -> Vec<u8> {
    let mut strings: Vec<&str> = Vec::new();
    let mut intern_map: HashMap<&str, u32> = HashMap::new();

    // Pre-collect string table indices.
    let mut pkt_ch_ids = Vec::with_capacity(trace.packets.len());
    let mut delta_ids = Vec::new();
    for p in &trace.packets {
        pkt_ch_ids.push(intern_str(&p.channel_type, &mut strings, &mut intern_map));
        for d in &p.rep_deltas {
            let p_id = intern_str(&d.property_name, &mut strings, &mut intern_map);
            let v_id = intern_str(&d.value_summary, &mut strings, &mut intern_map);
            delta_ids.push((p_id, v_id));
        }
    }

    let mut w = Writer::default();
    w.bytes(&NET_TRACE_MAGIC);
    w.u16(NET_TRACE_VERSION);
    w.u16(0); // reserved flags
    w.u32(strings.len() as u32);
    for s in &strings {
        w.u32(s.len() as u32);
        w.bytes(s.as_bytes());
    }
    w.u32(trace.packets.len() as u32);

    let mut delta_cursor = 0usize;
    for (p, &ch_str_id) in trace.packets.iter().zip(&pkt_ch_ids) {
        w.u8(p.direction as u8);
        w.u8(p.bunch_flags.0);
        w.u16(p.channel);
        w.u32(ch_str_id);
        w.u64(p.tick);
        w.u32(p.sequence);
        w.u32(p.payload_bit_len);
        w.u32(p.payload.len() as u32);
        w.bytes(&p.payload);
        w.u32(p.rep_deltas.len() as u32);
        for d in &p.rep_deltas {
            let (prop_id, val_id) = delta_ids[delta_cursor];
            delta_cursor += 1;
            w.u16(d.handle);
            w.u32(prop_id);
            w.u32(d.bit_offset);
            w.u32(d.bit_len);
            w.u32(val_id);
        }
    }
    w.into_vec()
}

/// Decodes a compact binary `ARKN` trace.
pub fn decode_binary(bytes: &[u8]) -> Result<PacketTrace, String> {
    let mut r = Reader::new(bytes);
    let magic = r.bytes(4)?;
    if magic != NET_TRACE_MAGIC {
        return Err("invalid net trace magic (expected ARKN)".into());
    }
    let version = r.u16()?;
    if version != NET_TRACE_VERSION {
        return Err(format!("unsupported net trace version {version}"));
    }
    let _flags = r.u16()?;
    let str_count = r.u32()? as usize;
    let mut strings = Vec::with_capacity(str_count.min(4096));
    for _ in 0..str_count {
        let len = r.u32()? as usize;
        let raw = r.bytes(len)?;
        let s = std::str::from_utf8(raw).map_err(|e| format!("invalid UTF-8 in string table: {e}"))?;
        strings.push(s.to_string());
    }
    let lookup = |id: u32| -> Result<String, String> {
        strings
            .get(id as usize)
            .cloned()
            .ok_or_else(|| format!("string table id {id} out of bounds"))
    };

    let pkt_count = r.u32()? as usize;
    let mut packets = Vec::with_capacity(pkt_count.min(65536));
    for _ in 0..pkt_count {
        let direction = Direction::from_u8(r.u8()?)?;
        let bunch_flags = BunchFlags(r.u8()?);
        let channel = r.u16()?;
        let channel_type = lookup(r.u32()?)?;
        let tick = r.u64()?;
        let sequence = r.u32()?;
        let payload_bit_len = r.u32()?;
        let payload_len = r.u32()? as usize;
        let payload = r.bytes(payload_len)?.to_vec();
        let delta_count = r.u32()? as usize;
        let mut rep_deltas = Vec::with_capacity(delta_count.min(1024));
        for _ in 0..delta_count {
            let handle = r.u16()?;
            let property_name = lookup(r.u32()?)?;
            let bit_offset = r.u32()?;
            let bit_len = r.u32()?;
            let value_summary = lookup(r.u32()?)?;
            rep_deltas.push(RepPropertyDelta { handle, property_name, bit_offset, bit_len, value_summary });
        }
        packets.push(PacketRecord {
            direction,
            tick,
            sequence,
            channel,
            channel_type,
            bunch_flags,
            payload_bit_len,
            payload,
            rep_deltas,
        });
    }
    Ok(PacketTrace { packets })
}

/// Encodes a [`PacketTrace`] as newline-delimited JSON (`.jsonl`).
pub fn encode_jsonl(trace: &PacketTrace) -> String {
    let mut out = String::new();
    for p in &trace.packets {
        let mut deltas = String::from("[");
        for (i, d) in p.rep_deltas.iter().enumerate() {
            if i > 0 {
                deltas.push(',');
            }
            let mut dobj = JsonObj::new();
            dobj.u64("handle", d.handle as u64)
                .str("property", &d.property_name)
                .u64("bit_offset", d.bit_offset as u64)
                .u64("bit_len", d.bit_len as u64)
                .str("value", &d.value_summary);
            deltas.push_str(&dobj.finish());
        }
        deltas.push(']');

        let mut obj = JsonObj::new();
        obj.str("dir", p.direction.as_str())
            .u64("tick", p.tick)
            .u64("seq", p.sequence as u64)
            .u64("channel", p.channel as u64)
            .str("channel_type", &p.channel_type)
            .u64("flags", p.bunch_flags.0 as u64)
            .u64("bit_len", p.payload_bit_len as u64)
            .str("payload_hex", &encode_hex(&p.payload))
            .raw("rep_deltas", &deltas);
        out.push_str(&obj.finish());
        out.push('\n');
    }
    out
}

/// Decodes a JSONL packet trace.
pub fn decode_jsonl(text: &str) -> Result<PacketTrace, String> {
    let mut packets = Vec::new();
    for (line_no, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = parse_json(trimmed).map_err(|e| format!("line {}: {e}", line_no + 1))?;
        let direction = Direction::from_str_tag(
            val.get_str("dir").ok_or_else(|| format!("line {}: missing 'dir'", line_no + 1))?,
        )?;
        let tick = val.get_u64("tick").unwrap_or(0);
        let sequence = val
            .get_u64("seq")
            .ok_or_else(|| format!("line {}: missing 'seq'", line_no + 1))? as u32;
        let channel = val.get_u64("channel").unwrap_or(0) as u16;
        let channel_type = val.get_str("channel_type").unwrap_or("Actor").to_string();
        let bunch_flags = BunchFlags(val.get_u64("flags").unwrap_or(0) as u8);
        let payload = decode_hex(val.get_str("payload_hex").unwrap_or(""))
            .map_err(|e| format!("line {}: bad payload_hex: {e}", line_no + 1))?;
        let payload_bit_len = val
            .get_u64("bit_len")
            .map(|v| v as u32)
            .unwrap_or((payload.len() * 8) as u32);
        let mut rep_deltas = Vec::new();
        if let Some(arr) = val.get("rep_deltas").and_then(JsonValue::as_array) {
            for item in arr {
                rep_deltas.push(RepPropertyDelta {
                    handle: item.get_u64("handle").unwrap_or(0) as u16,
                    property_name: item.get_str("property").unwrap_or("").to_string(),
                    bit_offset: item.get_u64("bit_offset").unwrap_or(0) as u32,
                    bit_len: item.get_u64("bit_len").unwrap_or(0) as u32,
                    value_summary: item.get_str("value").unwrap_or("").to_string(),
                });
            }
        }
        packets.push(PacketRecord {
            direction,
            tick,
            sequence,
            channel,
            channel_type,
            bunch_flags,
            payload_bit_len,
            payload,
            rep_deltas,
        });
    }
    Ok(PacketTrace { packets })
}

/// Auto-detects compact binary (`ARKN`) vs JSONL and loads a [`PacketTrace`] from disk.
pub fn load_trace(path: &Path) -> Result<PacketTrace, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.starts_with(&NET_TRACE_MAGIC) {
        decode_binary(&bytes)
    } else {
        let text = std::str::from_utf8(&bytes).map_err(|e| format!("{} is not valid UTF-8 JSONL: {e}", path.display()))?;
        decode_jsonl(text)
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err("odd hex length".into());
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let b = hex.as_bytes();
    for i in (0..b.len()).step_by(2) {
        let pair = std::str::from_utf8(&b[i..i + 2]).map_err(|_| "non-ascii hex")?;
        let byte = u8::from_str_radix(pair, 16).map_err(|_| format!("invalid hex byte '{pair}'"))?;
        out.push(byte);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pkt(seq: u32) -> PacketRecord {
        PacketRecord {
            direction: Direction::ServerToClient,
            tick: 10,
            sequence: seq,
            channel: 2,
            channel_type: "Actor".into(),
            bunch_flags: BunchFlags(BunchFlags::RELIABLE | BunchFlags::OPEN),
            payload_bit_len: 13,
            payload: vec![0b1010_0101, 0b0001_0011],
            rep_deltas: vec![RepPropertyDelta {
                handle: 5,
                property_name: "Actor.bHidden".into(),
                bit_offset: 8,
                bit_len: 5,
                value_summary: "false".into(),
            }],
        }
    }

    #[test]
    fn catches_header_and_packet_count_mismatches() {
        let a = PacketTrace { packets: vec![sample_pkt(1), sample_pkt(2)] };
        let mut b = a.clone();
        b.packets[0].channel = 9;
        let rep = diff_traces(&a, &b, &NetDiffOptions::default());
        assert!(matches!(rep.divergences[0].kind, NetDivergenceKind::Channel { expected: 2, actual: 9 }));

        let short = PacketTrace { packets: vec![sample_pkt(1)] };
        let rep2 = diff_traces(&a, &short, &NetDiffOptions::default());
        assert!(matches!(
            rep2.divergences[0].kind,
            NetDivergenceKind::PacketCount { expected_count: 2, actual_count: 1 }
        ));
    }

    #[test]
    fn bit_diff_detects_bit_in_partial_final_byte_and_ignores_padding() {
        let a = PacketTrace { packets: vec![sample_pkt(1)] };
        let mut b = a.clone();
        // Bit 12 (byte 1, bit 4) is inside payload_bit_len=13
        b.packets[0].payload[1] ^= 1 << 4;
        let rep = diff_traces(&a, &b, &NetDiffOptions::default());
        match &rep.divergences[0].kind {
            NetDivergenceKind::PayloadBit { bit_offset, byte_offset, bit_in_byte, property_name, .. } => {
                assert_eq!((*bit_offset, *byte_offset, *bit_in_byte), (12, 1, 4));
                assert_eq!(property_name.as_deref(), Some("Actor.bHidden"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
