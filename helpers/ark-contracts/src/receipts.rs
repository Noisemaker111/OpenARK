//! Shared JSON receipt structs and serializers for arkfix, livemods, gate refusals, and background saves.
use crate::kv::{json_clean, json_escape};

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GateRefusalReceipt<'a> {
    pub kind: &'a str,
    pub hash: &'a str,
    pub reason: &'a str,
}

impl GateRefusalReceipt<'_> {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"kind\":\"{}\",\"hash\":\"{}\",\"reason\":\"{}\"}}\n",
            json_clean(self.kind),
            json_clean(self.hash),
            json_clean(self.reason),
        )
    }
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ArkfixLoadedReceipt<'a> {
    pub sha256: &'a str,
    pub generation: u32,
    pub pid: u32,
    pub hooks: u32,
    pub taps: u32,
    pub hot_swap: bool,
    pub hot_swapped: bool,
    pub swap_ms: f64,
    pub ticks: u64,
    pub at: u64,
    pub error: Option<&'a str>,
}

impl ArkfixLoadedReceipt<'_> {
    pub fn to_json(&self) -> String {
        let ok = self.error.is_none();
        let err_field = match self.error {
            Some(e) => format!(",\"error\":\"{}\"", json_clean(e)),
            None => String::new(),
        };
        format!(
            "{{\"sha256\":\"{}\",\"gen\":{},\"pid\":{},\"ok\":{ok},\"hooks\":{},\"taps\":{},\"hot_swap\":{},\"hot_swapped\":{},\"swap_ms\":{:.2},\"ticks\":{},\"at\":{}{err_field}}}\n",
            self.sha256,
            self.generation,
            self.pid,
            self.hooks,
            self.taps,
            self.hot_swap,
            self.hot_swapped,
            self.swap_ms,
            self.ticks,
            self.at,
        )
    }
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LivemodsLoadedReceipt<'a> {
    pub sha256: &'a str,
    pub generation: u32,
    pub pid: u32,
    pub ok: bool,
    pub load_ms: f64,
    pub ticks: u64,
    pub at: u64,
    pub error: Option<&'a str>,
}

impl LivemodsLoadedReceipt<'_> {
    pub fn to_json(&self) -> String {
        let err_field = match self.error {
            Some(e) => format!(",\"error\":\"{}\"", json_clean(e)),
            None => String::new(),
        };
        format!(
            "{{\"sha256\":\"{}\",\"gen\":{},\"pid\":{},\"ok\":{},\"load_ms\":{:.2},\"ticks\":{},\"at\":{}{err_field}}}\n",
            self.sha256, self.generation, self.pid, self.ok, self.load_ms, self.ticks, self.at,
        )
    }
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ArkfixPingResponse<'a> {
    pub ticks: u64,
    pub pid: u32,
    pub arkfix_gen: u32,
    pub arkfix_sha256: &'a str,
    pub livemods_gen: u32,
    pub livemods_sha256: &'a str,
    pub at: u64,
}

impl ArkfixPingResponse<'_> {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"ticks\":{},\"pid\":{},\"arkfix_gen\":{},\"arkfix_sha256\":\"{}\",\"livemods_gen\":{},\"livemods_sha256\":\"{}\",\"at\":{}}}\n",
            self.ticks, self.pid, self.arkfix_gen, self.arkfix_sha256, self.livemods_gen, self.livemods_sha256, self.at,
        )
    }
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BackgroundSaveReceipt<'a> {
    pub at: u64,
    pub ok: bool,
    pub result: &'a str,
    pub file: &'a str,
    pub bytes: u64,
    pub game_thread_ms: f64,
    pub written_after_ms: f64,
}

impl BackgroundSaveReceipt<'_> {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"at\":{},\"ok\":{},\"result\":\"{}\",\"file\":\"{}\",\"bytes\":{},\"game_thread_ms\":{:.2},\"written_after_ms\":{:.0}}}\n",
            self.at,
            self.ok,
            json_clean(self.result),
            json_escape(self.file),
            self.bytes,
            self.game_thread_ms,
            self.written_after_ms,
        )
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::*;

    #[test]
    fn receipts_roundtrip_through_serde() {
        let r = GateRefusalReceipt {
            kind: "blocklist",
            hash: "abc",
            reason: "denied",
        };
        let json = serde_json::to_string(&r).expect("serialize");
        assert!(json.contains("\"kind\":\"blocklist\""), "{json}");
        let back: GateRefusalReceipt<'_> = serde_json::from_str(&json).expect("deserialize");
        assert_eq!((back.kind, back.hash, back.reason), ("blocklist", "abc", "denied"));
        assert_eq!(
            r.to_json(),
            "{\"kind\":\"blocklist\",\"hash\":\"abc\",\"reason\":\"denied\"}\n"
        );

        let s = BackgroundSaveReceipt {
            at: 5,
            ok: true,
            result: "done",
            file: "map.ark",
            bytes: 10,
            game_thread_ms: 1.25,
            written_after_ms: 2.5,
        };
        let json = serde_json::to_string(&s).expect("serialize");
        let back: BackgroundSaveReceipt<'_> = serde_json::from_str(&json).expect("deserialize");
        assert_eq!((back.at, back.ok, back.result, back.bytes), (5, true, "done", 10));
    }
}
