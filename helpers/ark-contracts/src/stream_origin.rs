//! Compiler-checked wire & config contract for server-advertised ASE thin-client stream origins.
//!
//! Shared across `crates/livemods` (Linux game server), `crates/panel`, and client DLLs so
//! stock Steam clients and 0.37 GB thin clients join the exact same ASE server seamlessly:
//! - Stock Steam clients never reply `arkmods hello` -> receive zero `stream_origin` RPCs (0 overhead)
//!   and ignore the optional `ARKSTREAM_s` Steam `A2S_RULES` key.
//! - Thin clients auto-discover the origin URL, catalog fingerprint, supported wire codecs
//!   (`texwire`, `zstd`, `lz4`), and pre-packed zero-CPU status with zero manual CLI flags.

use crate::kv::{json_clean, parse_kv};

/// Steam `A2S_RULES` key advertised by `liblivemods.so` when a stream origin is configured.
/// Compact value format: `<url>|<fp_hex>|<codecs_csv>|<prepacked_0_or_1>` (max 250 B for A2S).
pub const STEAM_A2S_STREAM_ORIGIN_KEY: &str = "ARKSTREAM_s";

/// Server-to-client `arkmods` verb for stream-origin handshake pushes.
pub const STREAM_ORIGIN_VERB: &str = "stream_origin";

/// Client-to-server `arkmods` query verb allowing thin clients to re-request the origin on demand.
pub const STREAM_ORIGIN_QUERY_CMD: &str = "arkmods stream_origin?";

/// Environment variables for opt-in zero-config stream-origin advertisement.
pub const ENV_STREAM_ORIGIN_URL: &str = "ARK_STREAM_ORIGIN_URL";
pub const ENV_STREAM_CATALOG_FP: &str = "ARK_STREAM_CATALOG_FP";
pub const ENV_STREAM_CODECS: &str = "ARK_STREAM_CODECS";
pub const ENV_STREAM_PREPACKED: &str = "ARK_STREAM_PREPACKED";

pub const MAX_ORIGIN_URL_LEN: usize = 200;

/// Scheme prefix of a Steam-CDN origin: `steam://depot/<depot>/<gid>`.
pub const STEAM_ORIGIN_PREFIX: &str = "steam://depot/";

/// Folder under the Tiny install root where the installer copies Steam depot manifests
/// (`<depot>_<gid>.manifest`, Steam's `depotcache` naming) before Steam uninstalls ARK.
pub const STEAM_MANIFEST_DIR: &str = "OpenARK/steam";

/// A Steam-CDN origin: Tiny reads chunks of `depot` at manifest `gid` straight from Valve's CDN
/// with the player's own cached depot key. Fixed contract with the installer (Stage 23.2/23.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SteamDepotOrigin {
    pub depot: u32,
    pub gid: u64,
}

impl SteamDepotOrigin {
    /// Parses `steam://depot/<depot>/<gid>` (decimal, both non-zero, optional trailing `/`).
    pub fn parse(raw: &str) -> Option<Self> {
        let rest = raw.trim().trim_end_matches('/').strip_prefix(STEAM_ORIGIN_PREFIX)?;
        let (depot, gid) = rest.split_once('/')?;
        Self::from_parts(depot, gid)
    }

    /// Parses a manifest file name `<depot>_<gid>.manifest`.
    pub fn from_manifest_file_name(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(".manifest")?;
        let (depot, gid) = stem.split_once('_')?;
        Self::from_parts(depot, gid)
    }

    fn from_parts(depot: &str, gid: &str) -> Option<Self> {
        let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(depot) || !digits(gid) {
            return None;
        }
        let depot = depot.parse::<u32>().ok().filter(|&d| d != 0)?;
        let gid = gid.parse::<u64>().ok().filter(|&g| g != 0)?;
        Some(Self { depot, gid })
    }

    pub fn url(&self) -> String {
        format!("{STEAM_ORIGIN_PREFIX}{}/{}", self.depot, self.gid)
    }

    /// `<depot>_<gid>.manifest`, the same name Steam uses in `depotcache`.
    pub fn manifest_file_name(&self) -> String {
        format!("{}_{}.manifest", self.depot, self.gid)
    }
}

/// Validated stream-origin advertisement carried over `A2S_RULES`, `arkmods stream_origin`, and JSON status.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StreamOriginAdvertisement {
    /// Origin base URL (`https://...`, `http://...`, `tcp://...`, or `steam://depot/<depot>/<gid>`),
    /// trimmed with no trailing `/`.
    pub url: String,
    /// 64-bit FNV-1a catalog fingerprint (`0` = unknown, client probes `/healthz`).
    pub catalog_fingerprint: u64,
    /// Ordered codec capabilities advertised by the origin (e.g. `["texwire", "zstd"]`).
    pub codecs: Vec<String>,
    /// True when the origin serves pre-compressed `pack-origin` blocks (zero server compression CPU).
    pub prepacked: bool,
}

impl StreamOriginAdvertisement {
    /// Validates and normalizes an origin advertisement; returns `None` on invalid/unsafe URLs.
    pub fn new(raw_url: &str, catalog_fingerprint: u64, raw_codecs: &[&str], prepacked: bool) -> Option<Self> {
        let url = sanitize_origin_url(raw_url)?;
        let mut codecs = normalize_codecs(raw_codecs);
        if codecs.is_empty() {
            codecs.push("zstd".into());
        }
        Some(Self {
            url,
            catalog_fingerprint,
            codecs,
            prepacked,
        })
    }

    pub fn fingerprint_hex(&self) -> String {
        format!("{:016x}", self.catalog_fingerprint)
    }

    pub fn codecs_csv(&self) -> String {
        self.codecs.join(",")
    }

    pub fn supports_texwire(&self) -> bool {
        self.codecs.iter().any(|c| c == "texwire")
    }

    /// Encodes the compact pipe payload `<url>|<fp_hex>|<codecs_csv>|<0|1>` used in both
    /// `ARKSTREAM_s` (`A2S_RULES`) and `stream_origin <payload>`.
    pub fn encode_payload(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.url,
            self.fingerprint_hex(),
            self.codecs_csv(),
            u8::from(self.prepacked)
        )
    }

    /// Decodes a compact `<url>|<fp_hex>|<codecs_csv>|<0|1>` payload.
    pub fn decode_payload(payload: &str) -> Option<Self> {
        let mut parts = payload.trim().split('|');
        let raw_url = parts.next()?.trim();
        let raw_fp = parts.next().unwrap_or("0").trim();
        let raw_codecs = parts.next().unwrap_or("zstd").trim();
        let raw_prepacked = parts.next().unwrap_or("0").trim();
        if parts.next().is_some() {
            return None;
        }
        let url = sanitize_origin_url(raw_url)?;
        let fp = parse_fingerprint_hex(raw_fp)?;
        let codec_list: Vec<&str> = raw_codecs.split(',').collect();
        let mut codecs = normalize_codecs(&codec_list);
        if codecs.is_empty() {
            codecs.push("zstd".into());
        }
        let prepacked = matches!(raw_prepacked, "1" | "true" | "yes");
        Some(Self {
            url,
            catalog_fingerprint: fp,
            codecs,
            prepacked,
        })
    }

    /// Encodes the `ClientRunLocalConsoleCommand` payload sent via `players::send` (`arkmods` prefix
    /// is prepended by `players::send`, matching `mapmeta`, `server_activity`, etc.).
    pub fn encode_wire_cmd(&self) -> String {
        format!("{STREAM_ORIGIN_VERB} {}", self.encode_payload())
    }

    /// Decodes a server-to-client command (`stream_origin ...` or `arkmods stream_origin ...`).
    pub fn decode_wire_cmd(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix("arkmods ").unwrap_or(trimmed);
        let payload = rest.strip_prefix(STREAM_ORIGIN_VERB)?.strip_prefix(' ')?;
        Self::decode_payload(payload)
    }

    /// Parses a `stream-origin.kv` file (`url=...`, optional `fingerprint=...`, `codecs=...`, `prepacked=...`).
    pub fn from_kv(text: &str) -> Option<Self> {
        let map = parse_kv(text);
        let raw_url = map.get("url").or_else(|| map.get("origin_url"))?;
        let fp = map
            .get("fingerprint")
            .or_else(|| map.get("catalog_fingerprint"))
            .and_then(|s| parse_fingerprint_hex(s))
            .unwrap_or(0);
        let codecs_raw: Vec<&str> = map
            .get("codecs")
            .map(|s| s.split(',').collect())
            .unwrap_or_else(|| vec!["texwire", "zstd"]);
        let prepacked = map
            .get("prepacked")
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        Self::new(raw_url, fp, &codecs_raw, prepacked)
    }

    /// Formats a clean JSON object fragment for `stream-origin.json` and `live-mods.json`.
    pub fn to_json(&self) -> String {
        let codecs_json = self
            .codecs
            .iter()
            .map(|c| format!("\"{}\"", json_clean(c)))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"url\":\"{}\",\"catalog_fingerprint\":\"{}\",\"codecs\":[{}],\"prepacked\":{}}}",
            json_clean(&self.url),
            self.fingerprint_hex(),
            codecs_json,
            self.prepacked
        )
    }
}

/// Validates and sanitizes an origin URL (`http://`, `https://`, `tcp://`, or the strict
/// `steam://depot/<depot>/<gid>` form). Rejects whitespace, control chars, wire delimiters
/// (`|`, `;`, `"`, `\`), or oversized URLs.
pub fn sanitize_origin_url(raw: &str) -> Option<String> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() || s.len() > MAX_ORIGIN_URL_LEN {
        return None;
    }
    if s.starts_with("steam://") {
        return SteamDepotOrigin::parse(s).map(|o| o.url());
    }
    let after_scheme = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .or_else(|| s.strip_prefix("tcp://"))?;
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return None;
    }
    if s.chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '|' | ';' | '"' | '\'' | '\\'))
    {
        return None;
    }
    Some(s.to_string())
}

/// Parses a 64-bit hex fingerprint (`0x` optional, empty or `0` -> `0`).
pub fn parse_fingerprint_hex(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return Some(0);
    }
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if hex.is_empty() || hex.len() > 16 {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

fn normalize_codecs(raw: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let c = item.trim().to_ascii_lowercase();
        let allowed = matches!(c.as_str(), "texwire" | "zstd" | "lz4" | "raw");
        if allowed && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_and_a2s_payload_roundtrip_and_sanitization() {
        let adv = StreamOriginAdvertisement::new(
            "https://ase-origin.noisemakerjon.com/",
            0x0123_4567_89ab_cdef,
            &["texwire", "zstd", "TEXWIRE", "bogus"],
            true,
        )
        .unwrap();
        assert_eq!(adv.url, "https://ase-origin.noisemakerjon.com");
        assert_eq!(adv.codecs, vec!["texwire", "zstd"]);
        assert!(adv.supports_texwire());

        let cmd = adv.encode_wire_cmd();
        assert_eq!(
            cmd,
            "stream_origin https://ase-origin.noisemakerjon.com|0123456789abcdef|texwire,zstd|1"
        );
        assert_eq!(StreamOriginAdvertisement::decode_wire_cmd(&cmd), Some(adv.clone()));
        assert_eq!(
            StreamOriginAdvertisement::decode_wire_cmd(&format!("arkmods {cmd}")),
            Some(adv.clone())
        );
        assert_eq!(
            StreamOriginAdvertisement::decode_payload(&adv.encode_payload()),
            Some(adv)
        );
    }

    #[test]
    fn rejects_invalid_or_injection_urls() {
        assert_eq!(sanitize_origin_url(""), None);
        assert_eq!(sanitize_origin_url("ftp://bad.host"), None);
        assert_eq!(sanitize_origin_url("http://127.0.0.1:8792|inject"), None);
        assert_eq!(sanitize_origin_url("http://127.0.0.1:8792\nquit"), None);
        assert_eq!(sanitize_origin_url("https://host with spaces"), None);
        assert_eq!(
            sanitize_origin_url("tcp://203.0.113.166:17780/"),
            Some("tcp://203.0.113.166:17780".into())
        );
    }

    #[test]
    fn steam_depot_origin_parses_and_roundtrips() {
        let o = SteamDepotOrigin::parse("steam://depot/346111/6154025194991279746/").unwrap();
        assert_eq!(o, SteamDepotOrigin { depot: 346_111, gid: 6_154_025_194_991_279_746 });
        assert_eq!(o.url(), "steam://depot/346111/6154025194991279746");
        assert_eq!(o.manifest_file_name(), "346111_6154025194991279746.manifest");
        assert_eq!(SteamDepotOrigin::from_manifest_file_name(&o.manifest_file_name()), Some(o));
        for bad in [
            "steam://depot/346111",
            "steam://depot/346111/",
            "steam://depot/0/5",
            "steam://depot/346111/0",
            "steam://depot/346111/12/3",
            "steam://depot/-1/5",
            "steam://depot/346111/x5",
            "steam://depot/346111/99999999999999999999",
            "steam://app/346110/5",
        ] {
            assert_eq!(SteamDepotOrigin::parse(bad), None, "{bad}");
        }
        assert_eq!(SteamDepotOrigin::from_manifest_file_name("346111_5.manifest.part"), None);
        assert_eq!(
            sanitize_origin_url("steam://depot/346111/6154025194991279746"),
            Some("steam://depot/346111/6154025194991279746".into())
        );
        assert_eq!(sanitize_origin_url("steam://depot/346111/6154|x"), None);
        let adv = StreamOriginAdvertisement::new("steam://depot/346111/42", 0, &["zstd"], false).unwrap();
        assert_eq!(StreamOriginAdvertisement::decode_payload(&adv.encode_payload()), Some(adv));
    }

    #[test]
    fn parses_kv_and_emits_valid_json() {
        let kv = "url=http://203.0.113.166:8792\nfingerprint=deadbeef01020304\ncodecs=texwire,zstd\nprepacked=true\n";
        let adv = StreamOriginAdvertisement::from_kv(kv).unwrap();
        assert_eq!(adv.url, "http://203.0.113.166:8792");
        assert_eq!(adv.catalog_fingerprint, 0xdead_beef_0102_0304);
        assert_eq!(adv.codecs, vec!["texwire", "zstd"]);
        assert!(adv.prepacked);
        let j: serde_json::Value = serde_json::from_str(&adv.to_json()).unwrap();
        assert_eq!(j["url"], "http://203.0.113.166:8792");
        assert_eq!(j["catalog_fingerprint"], "deadbeef01020304");
        assert_eq!(j["prepacked"], true);
    }
}
