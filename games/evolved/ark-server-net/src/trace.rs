//! Structured JSONL wire-level join & replication tracer (`--net-trace <jsonl>`).
//!
//! Zero-dependency, line-flushed JSONL writer capturing every inbound/outbound UDP datagram,
//! ARK pre-connection handshake, Steam A2S query, `NMT_*` control message, NetGUID export,
//! actor channel open/close, replicated property bunch, RPC, ACK/NAK, and parse warning/error.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Direction of a traced network event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceDir {
    In,
    Out,
    Event,
}

impl TraceDir {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Event => "event",
        }
    }
}

/// One structured JSONL wire trace entry.
#[derive(Clone, Debug, Default)]
pub struct NetTraceRecord {
    pub sim_t: f64,
    pub dir: &'static str,
    pub kind: &'static str,
    pub peer: Option<String>,
    pub conn_id: Option<u32>,
    pub packet_id: Option<i32>,
    pub ch_index: Option<u32>,
    pub ch_type: Option<&'static str>,
    pub ch_seq: Option<i32>,
    pub reliable: Option<bool>,
    pub open: Option<bool>,
    pub close: Option<bool>,
    pub partial: Option<bool>,
    pub name: Option<String>,
    pub bits: Option<usize>,
    pub bytes: Option<usize>,
    pub hex_prefix: Option<String>,
    pub detail: Option<String>,
    pub error: Option<String>,
}

impl NetTraceRecord {
    pub fn new(sim_t: f64, dir: TraceDir, kind: &'static str) -> Self {
        Self {
            sim_t,
            dir: dir.as_str(),
            kind,
            ..Self::default()
        }
    }

    pub fn with_peer(mut self, peer: SocketAddr) -> Self {
        self.peer = Some(peer.to_string());
        self
    }

    pub fn with_conn(mut self, conn_id: u32) -> Self {
        self.conn_id = Some(conn_id);
        self
    }

    pub fn with_packet_id(mut self, packet_id: i32) -> Self {
        self.packet_id = Some(packet_id);
        self
    }

    pub fn with_channel(
        mut self,
        ch_index: u32,
        ch_type: &'static str,
        ch_seq: Option<i32>,
    ) -> Self {
        self.ch_index = Some(ch_index);
        self.ch_type = Some(ch_type);
        self.ch_seq = ch_seq;
        self
    }

    pub fn with_flags(mut self, reliable: bool, open: bool, close: bool, partial: bool) -> Self {
        self.reliable = Some(reliable);
        self.open = Some(open);
        self.close = Some(close);
        self.partial = Some(partial);
        self
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn with_bits(mut self, bits: usize) -> Self {
        self.bits = Some(bits);
        self
    }

    pub fn with_bytes(mut self, bytes: usize) -> Self {
        self.bytes = Some(bytes);
        self
    }

    pub fn with_hex_prefix(mut self, raw: &[u8], max_bytes: usize) -> Self {
        self.hex_prefix = Some(hex_prefix(raw, max_bytes));
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(error.into());
        self
    }

    /// Serializes this record into one compact single-line JSON object.
    pub fn to_json_line(&self, unix_ms: u64) -> String {
        let mut s = String::with_capacity(256);
        let _ = write!(
            s,
            "{{\"t_ms\":{unix_ms},\"sim_t\":{:.4},\"dir\":\"{}\",\"kind\":\"{}\"",
            self.sim_t, self.dir, self.kind
        );
        if let Some(ref peer) = self.peer {
            s.push_str(",\"peer\":\"");
            push_json_escaped(&mut s, peer);
            s.push('"');
        }
        if let Some(cid) = self.conn_id {
            let _ = write!(s, ",\"conn_id\":{cid}");
        }
        if let Some(pid) = self.packet_id {
            let _ = write!(s, ",\"packet_id\":{pid}");
        }
        if let Some(ch) = self.ch_index {
            let _ = write!(s, ",\"ch_index\":{ch}");
        }
        if let Some(ct) = self.ch_type {
            let _ = write!(s, ",\"ch_type\":\"{ct}\"");
        }
        if let Some(seq) = self.ch_seq {
            let _ = write!(s, ",\"ch_seq\":{seq}");
        }
        if let Some(v) = self.reliable {
            let _ = write!(s, ",\"reliable\":{v}");
        }
        if let Some(v) = self.open {
            let _ = write!(s, ",\"open\":{v}");
        }
        if let Some(v) = self.close {
            let _ = write!(s, ",\"close\":{v}");
        }
        if let Some(v) = self.partial {
            let _ = write!(s, ",\"partial\":{v}");
        }
        if let Some(ref name) = self.name {
            s.push_str(",\"name\":\"");
            push_json_escaped(&mut s, name);
            s.push('"');
        }
        if let Some(bits) = self.bits {
            let _ = write!(s, ",\"bits\":{bits}");
        }
        if let Some(bytes) = self.bytes {
            let _ = write!(s, ",\"bytes\":{bytes}");
        }
        if let Some(ref hex) = self.hex_prefix {
            s.push_str(",\"hex\":\"");
            s.push_str(hex);
            s.push('"');
        }
        if let Some(ref detail) = self.detail {
            s.push_str(",\"detail\":\"");
            push_json_escaped(&mut s, detail);
            s.push('"');
        }
        if let Some(ref error) = self.error {
            s.push_str(",\"error\":\"");
            push_json_escaped(&mut s, error);
            s.push('"');
        }
        s.push('}');
        s
    }
}

/// Thread-safe, tick-flushed JSONL wire trace sink (64 KiB buffered so high-rate
/// packet/RPC bursts do not trigger per-line OS write syscalls on the tick thread).
pub struct NetTraceWriter {
    writer: Mutex<BufWriter<File>>,
    dirty: std::sync::atomic::AtomicBool,
}

impl NetTraceWriter {
    /// Creates (or truncates) `path` and opens a buffered JSONL writer.
    pub fn create(path: &Path) -> Result<Arc<Self>, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create net-trace dir {}: {e}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|e| format!("open net-trace {}: {e}", path.display()))?;
        Ok(Arc::new(Self {
            writer: Mutex::new(BufWriter::with_capacity(64 * 1024, file)),
            dirty: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    /// Buffers one trace record; callers flush once per server tick via [`Self::flush`].
    pub fn record(&self, rec: &NetTraceRecord) {
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let line = rec.to_json_line(unix_ms);
        if let Ok(mut guard) = self.writer.lock() {
            let _ = writeln!(guard, "{line}");
            self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Flushes buffered trace records to disk if any were written since the last flush.
    pub fn flush(&self) {
        if self.dirty.swap(false, std::sync::atomic::Ordering::AcqRel)
            && let Ok(mut guard) = self.writer.lock()
        {
            let _ = guard.flush();
        }
    }
}

/// Formats up to `max_bytes` of `raw` as lowercase hex.
pub fn hex_prefix(raw: &[u8], max_bytes: usize) -> String {
    let take = raw.len().min(max_bytes);
    let mut out = String::with_capacity(take * 2);
    for &b in &raw[..take] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Classifies non-UE4 raw datagrams (e.g., SteamNetworkingSockets encrypted frames) for diagnostics.
pub fn sniff_non_ue_datagram(raw: &[u8]) -> Option<&'static str> {
    if raw.len() == 512 && raw[0] == 0x20 {
        return Some("steam_networking_sockets_challenge_request_0x20");
    }
    if raw.len() >= 4 && raw[..4] == [0xFF, 0xFF, 0xFF, 0xFF] {
        return Some("source_query_or_oob_ffffffff");
    }
    None
}

fn push_json_escaped(out: &mut String, s: &str) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_record_formats_valid_escaped_jsonl() {
        let rec = NetTraceRecord::new(1.25, TraceDir::In, "control")
            .with_conn(3)
            .with_packet_id(7)
            .with_channel(0, "Control", Some(2))
            .with_flags(true, false, false, false)
            .with_name("NMT_Login")
            .with_bits(320)
            .with_detail("url=\"/Game/Maps/TheIsland\"\nline2")
            .with_hex_prefix(&[0xDE, 0xAD, 0xBE, 0xEF], 8);
        let line = rec.to_json_line(1700000000000);
        assert!(line.starts_with("{\"t_ms\":1700000000000,\"sim_t\":1.2500,\"dir\":\"in\",\"kind\":\"control\""));
        assert!(line.contains("\"name\":\"NMT_Login\""));
        assert!(line.contains("\"hex\":\"deadbeef\""));
        assert!(line.contains("\\\"/Game/Maps/TheIsland\\\"\\nline2"));
        assert!(line.ends_with('}'));
    }
}
