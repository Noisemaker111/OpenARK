//! Anonymous Steam WebSocket CM + Workshop Web API client (Stage 114.1).
//!
//! Replaces SteamCMD for Tiny's Workshop mods:
//! 1. `POST ISteamRemoteStorage/GetPublishedFileDetails/v1` resolves Workshop mod IDs to
//!    their current SteamPipe manifest GIDs (`hcontent_file`) in one unauthenticated request.
//! 2. `GET ISteamDirectory/GetCMListForConnect/v1/?cellid=0&cmtype=websockets` lists Valve's
//!    public WebSocket CM endpoints.
//! 3. An anonymous WebSocket CM session (`ClientLogon` with `EAccountType::AnonUser`, no Steam
//!    account) fetches the shared depot `346110` decryption key (held in memory only via
//!    [`DepotKey`], never logged or written to disk) and pipelines
//!    `ContentServerDirectory.GetManifestRequestCode#1` for every needed manifest GID in one RTT.
//! 4. Manifests are then fetched from [`crate::Cdn::fetch_manifest`] and chunks stream
//!    unauthenticated from Valve's public CDN.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use sha1::{Digest, Sha1};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    ConnectionDetails, Connector, NativeTlsConnector, NextTimeout, TcpConnector, Transport, TransportAdapter,
    time as ureq_time,
};
use zeroize::Zeroize;

use crate::{DepotKey, Error, Result, WORKSHOP_DEPOT_ID};

const PUBLISHED_FILE_DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const CM_LIST_URL: &str =
    "https://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&cmtype=websockets";

const PROTO_MASK: u32 = 0x8000_0000;
const EMSG_MULTI: u32 = 1;
const EMSG_SERVICE_METHOD_RESPONSE: u32 = 147;
const EMSG_SERVICE_METHOD_CALL_FROM_CLIENT: u32 = 151;
const EMSG_CLIENT_LOGON_RESPONSE: u32 = 751;
const EMSG_CLIENT_GET_DEPOT_DECRYPTION_KEY: u32 = 5438;
const EMSG_CLIENT_GET_DEPOT_DECRYPTION_KEY_RESPONSE: u32 = 5439;
const EMSG_CLIENT_LOGON: u32 = 5514;

/// SteamKit2 `MsgClientLogon.CurrentProtocol`.
const STEAM_PROTOCOL_VERSION: u32 = 65_580;
/// `SteamID(account_id=0, instance=0, type=AnonUser(10), universe=Public(1))`.
const ANON_STEAM_ID: u64 = (1u64 << 56) | (10u64 << 52);
/// Largest WebSocket frame accepted from a Steam CM (manifests/keys/responses are a few KiB).
const MAX_WS_FRAME_BYTES: usize = 8 << 20;
const CM_IO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CM_ATTEMPTS: usize = 4;

/// Metadata for one Workshop item returned by `GetPublishedFileDetails`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedFileDetail {
    pub id: u64,
    pub manifest_gid: u64,
    pub title: String,
    pub file_size: u64,
    pub time_updated: u64,
}

#[derive(Deserialize)]
struct PublishedFileDetailsEnvelope {
    response: Option<PublishedFileDetailsResponse>,
}

#[derive(Deserialize)]
struct PublishedFileDetailsResponse {
    #[serde(default)]
    publishedfiledetails: Vec<PublishedFileDetailRaw>,
}

#[derive(Deserialize)]
struct PublishedFileDetailRaw {
    #[serde(default)]
    publishedfileid: String,
    #[serde(default)]
    result: u32,
    #[serde(default)]
    hcontent_file: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    file_size: serde_json::Value,
    #[serde(default)]
    time_updated: u64,
}

fn json_u64(v: &serde_json::Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}

/// Pure parser for `ISteamRemoteStorage/GetPublishedFileDetails/v1` JSON.
pub fn parse_published_file_details(json: &str, requested_ids: &[u64]) -> Result<Vec<PublishedFileDetail>> {
    let env: PublishedFileDetailsEnvelope = serde_json::from_str(json)
        .map_err(|e| Error::Format(format!("GetPublishedFileDetails JSON: {e}")))?;
    let list = env
        .response
        .map(|r| r.publishedfiledetails)
        .unwrap_or_default();
    let mut by_id: HashMap<u64, PublishedFileDetailRaw> = HashMap::with_capacity(list.len());
    for item in list {
        if let Ok(id) = item.publishedfileid.parse::<u64>() {
            by_id.insert(id, item);
        }
    }
    let mut out = Vec::with_capacity(requested_ids.len());
    for &id in requested_ids {
        let Some(raw) = by_id.get(&id) else {
            return Err(Error::NotFound(format!(
                "Workshop mod {id} missing from GetPublishedFileDetails response"
            )));
        };
        if raw.result != 1 {
            return Err(Error::NotFound(format!(
                "Workshop mod {id} unavailable (EResult {})",
                raw.result
            )));
        }
        let manifest_gid = raw.hcontent_file.parse::<u64>().unwrap_or(0);
        if manifest_gid == 0 {
            return Err(Error::Format(format!(
                "Workshop mod {id} has no SteamPipe manifest (hcontent_file={:?})",
                raw.hcontent_file
            )));
        }
        out.push(PublishedFileDetail {
            id,
            manifest_gid,
            title: raw.title.clone(),
            file_size: json_u64(&raw.file_size),
            time_updated: raw.time_updated,
        });
    }
    Ok(out)
}

/// Resolve one or more Workshop mod IDs to their current SteamPipe manifest GIDs in one POST.
pub fn get_published_file_details(mod_ids: &[u64]) -> Result<Vec<PublishedFileDetail>> {
    if mod_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut form = format!("itemcount={}", mod_ids.len());
    for (i, id) in mod_ids.iter().enumerate() {
        form.push_str(&format!("&publishedfileids[{i}]={id}"));
    }
    let agent = crate::cdn::http_agent();
    let mut resp = agent
        .post(PUBLISHED_FILE_DETAILS_URL)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(form.as_bytes())
        .map_err(|e| Error::Network(format!("GetPublishedFileDetails: {e}")))?;
    let body = resp
        .body_mut()
        .with_config()
        .limit(4 << 20)
        .read_to_string()
        .map_err(|e| Error::Network(format!("GetPublishedFileDetails body: {e}")))?;
    parse_published_file_details(&body, mod_ids)
}

#[derive(Deserialize)]
struct CmListEnvelope {
    response: Option<CmListResponse>,
}

#[derive(Deserialize)]
struct CmListResponse {
    #[serde(default)]
    serverlist: Vec<CmServer>,
}

#[derive(Deserialize)]
struct CmServer {
    #[serde(default)]
    endpoint: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    load: f64,
}

/// Pure parser for `ISteamDirectory/GetCMListForConnect/v1` WebSocket endpoints.
pub fn parse_websocket_cm_list(json: &str) -> Result<Vec<String>> {
    let env: CmListEnvelope =
        serde_json::from_str(json).map_err(|e| Error::Format(format!("GetCMListForConnect JSON: {e}")))?;
    let mut servers: Vec<CmServer> = env
        .response
        .map(|r| r.serverlist)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.kind == "websockets" && !s.endpoint.is_empty())
        .collect();
    servers.sort_by(|a, b| a.load.partial_cmp(&b.load).unwrap_or(std::cmp::Ordering::Equal));
    let out: Vec<String> = servers.into_iter().map(|s| s.endpoint).collect();
    if out.is_empty() {
        return Err(Error::Network("GetCMListForConnect returned no WebSocket CMs".into()));
    }
    Ok(out)
}

/// Query Valve's public directory for WebSocket CM endpoints (`host:port`).
pub fn discover_websocket_cms() -> Result<Vec<String>> {
    let agent = crate::cdn::http_agent();
    let mut resp = agent
        .get(CM_LIST_URL)
        .call()
        .map_err(|e| Error::Network(format!("GetCMListForConnect: {e}")))?;
    let body = resp
        .body_mut()
        .with_config()
        .limit(1 << 20)
        .read_to_string()
        .map_err(|e| Error::Network(format!("GetCMListForConnect body: {e}")))?;
    parse_websocket_cm_list(&body)
}

// ---------------------------------------------------------------------------
// Minimal TLS + RFC 6455 WebSocket client built on ureq's NativeTlsConnector
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct StealTransportConnector {
    slot: Arc<Mutex<Option<Box<dyn Transport>>>>,
}

impl<In: Transport> Connector<In> for StealTransportConnector {
    type Out = In;

    fn connect(
        &self,
        _details: &ConnectionDetails,
        chained: Option<In>,
    ) -> std::result::Result<Option<Self::Out>, ureq::Error> {
        if let Some(t) = chained {
            if let Ok(mut g) = self.slot.lock() {
                *g = Some(Box::new(t));
            }
        }
        Err(ureq::Error::ConnectionFailed)
    }
}

/// Opens a verified TLS stream to `endpoint` (`host:port`) reusing `ureq`'s platform TLS.
fn open_tls_stream(endpoint: &str) -> Result<TransportAdapter<Box<dyn Transport>>> {
    let slot: Arc<Mutex<Option<Box<dyn Transport>>>> = Arc::new(Mutex::new(None));
    let connector = ()
        .chain(TcpConnector::default())
        .chain(NativeTlsConnector::default())
        .chain(StealTransportConnector { slot: Arc::clone(&slot) });
    let config = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(CM_IO_TIMEOUT))
        .build();
    let agent = ureq::Agent::with_parts(config, connector, DefaultResolver::default());
    let url = format!("https://{endpoint}/cmsocket/");
    let err = agent.get(&url).call();
    if let Some(transport) = slot.lock().ok().and_then(|mut g| g.take()) {
        let mut adapter = TransportAdapter::new(transport, Arc::new(ureq_time::Instant::now));
        adapter.set_timeout(NextTimeout {
            after: ureq_time::Duration::Exact(CM_IO_TIMEOUT),
            reason: ureq::Timeout::Global,
            ..NextTimeout::default()
        });
        return Ok(adapter);
    }
    let detail = match err {
        Err(e) => e.to_string(),
        Ok(_) => "unexpected HTTP response".into(),
    };
    Err(Error::Network(format!("CM TLS connect {endpoint}: {detail}")))
}

struct WsClient<S: Read + Write> {
    stream: S,
    mask_state: u64,
}

impl<S: Read + Write> WsClient<S> {
    fn upgrade(mut stream: S, host: &str, path: &str) -> Result<Self> {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5eed_cafe_1234_5678);
        let key_bytes: [u8; 16] = {
            let a = splitmix64(seed).to_le_bytes();
            let b = splitmix64(seed.wrapping_add(1)).to_le_bytes();
            let mut k = [0u8; 16];
            k[..8].copy_from_slice(&a);
            k[8..].copy_from_slice(&b);
            k
        };
        let ws_key = base64_encode(&key_bytes);
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\
             User-Agent: steam-content/0.1\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|e| Error::Network(format!("WS handshake write to {host}: {e}")))?;

        let mut hdr = Vec::with_capacity(512);
        let mut byte = [0u8; 1];
        while !hdr.ends_with(b"\r\n\r\n") {
            stream
                .read_exact(&mut byte)
                .map_err(|e| Error::Network(format!("WS handshake read from {host}: {e}")))?;
            hdr.push(byte[0]);
            if hdr.len() > 16_384 {
                return Err(Error::Format(format!("WS handshake header from {host} too large")));
            }
        }
        let text = String::from_utf8_lossy(&hdr);
        let status = text.lines().next().unwrap_or("");
        if !status.contains(" 101 ") {
            return Err(Error::Network(format!("WS upgrade rejected by {host}: {status}")));
        }
        let expected_accept = ws_accept_key(&ws_key);
        let got_accept = text.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case("sec-websocket-accept").then(|| v.trim())
        });
        if got_accept != Some(expected_accept.as_str()) {
            return Err(Error::Verify(format!(
                "WS Sec-WebSocket-Accept mismatch from {host}"
            )));
        }
        Ok(Self {
            stream,
            mask_state: splitmix64(seed.wrapping_add(2)),
        })
    }

    fn next_mask(&mut self) -> [u8; 4] {
        self.mask_state = splitmix64(self.mask_state.wrapping_add(0x9e37_79b9_7f4a_7c15));
        (self.mask_state as u32).to_le_bytes()
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let mask = self.next_mask();
        let frame = encode_ws_client_frame(opcode, payload, mask);
        self.stream
            .write_all(&frame)
            .and_then(|()| self.stream.flush())
            .map_err(|e| Error::Network(format!("WS write: {e}")))
    }

    fn send_binary(&mut self, payload: &[u8]) -> Result<()> {
        self.send_frame(0x02, payload)
    }

    fn read_binary(&mut self) -> Result<Vec<u8>> {
        let mut msg = Vec::new();
        let mut in_frag = false;
        loop {
            let (fin, opcode, data) = read_ws_frame(&mut self.stream)?;
            match opcode {
                0x08 => return Err(Error::Network("CM closed WebSocket connection".into())),
                0x09 => {
                    // Ping -> Pong with the same payload.
                    self.send_frame(0x0A, &data)?;
                }
                0x0A => {} // Pong
                0x01 | 0x02 => {
                    msg.clear();
                    msg.extend_from_slice(&data);
                    if fin {
                        return Ok(msg);
                    }
                    in_frag = true;
                }
                0x00 if in_frag => {
                    if msg.len().saturating_add(data.len()) > MAX_WS_FRAME_BYTES {
                        return Err(Error::Format("WS fragmented message exceeds cap".into()));
                    }
                    msg.extend_from_slice(&data);
                    if fin {
                        return Ok(msg);
                    }
                }
                other => {
                    return Err(Error::Format(format!("unexpected WS opcode {other:#x}")));
                }
            }
        }
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn ws_accept_key(ws_key: &str) -> String {
    let mut h = Sha1::new();
    h.update(ws_key.as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest: [u8; 20] = h.finalize().into();
    base64_encode(&digest)
}

fn encode_ws_client_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + payload.len());
    out.push(0x80 | (opcode & 0x0F));
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | (len as u8));
    } else if len <= 0xFFFF {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

fn read_ws_frame(r: &mut impl Read) -> Result<(bool, u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    r.read_exact(&mut hdr)
        .map_err(|e| Error::Network(format!("WS frame header: {e}")))?;
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let len7 = hdr[1] & 0x7F;
    let len: usize = match len7 {
        0..=125 => len7 as usize,
        126 => {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)
                .map_err(|e| Error::Network(format!("WS len16: {e}")))?;
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)
                .map_err(|e| Error::Network(format!("WS len64: {e}")))?;
            let n = u64::from_be_bytes(b);
            if n > MAX_WS_FRAME_BYTES as u64 {
                return Err(Error::Format(format!("WS frame length {n} exceeds cap")));
            }
            n as usize
        }
        _ => unreachable!(),
    };
    if len > MAX_WS_FRAME_BYTES {
        return Err(Error::Format(format!("WS frame length {len} exceeds cap")));
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        r.read_exact(&mut m)
            .map_err(|e| Error::Network(format!("WS mask: {e}")))?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)
        .map_err(|e| Error::Network(format!("WS payload ({len} B): {e}")))?;
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Ok((fin, opcode, payload))
}

fn base64_encode(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = ((c[0] as u32) << 16)
            | ((*c.get(1).unwrap_or(&0) as u32) << 8)
            | (*c.get(2).unwrap_or(&0) as u32);
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Minimal Steam protobuf wire helpers
// ---------------------------------------------------------------------------

fn pb_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn pb_field_varint(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_varint(out, (field as u64) << 3);
    pb_varint(out, v);
}

fn pb_field_fixed64(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_varint(out, ((field as u64) << 3) | 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_field_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    pb_varint(out, ((field as u64) << 3) | 2);
    pb_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct PbReader<'a> {
    b: &'a [u8],
    pos: usize,
}

enum PbValue<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

impl<'a> PbReader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    fn varint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *self
                .b
                .get(self.pos)
                .ok_or_else(|| Error::Format("cm protobuf: truncated varint".into()))?;
            self.pos += 1;
            v |= ((byte & 0x7F) as u64).checked_shl(shift).unwrap_or(0);
            if byte & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Error::Format("cm protobuf: varint too long".into()))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::Format("cm protobuf: length overflow".into()))?;
        let s = self
            .b
            .get(self.pos..end)
            .ok_or_else(|| Error::Format("cm protobuf: truncated field".into()))?;
        self.pos = end;
        Ok(s)
    }

    fn next(&mut self) -> Result<Option<(u32, PbValue<'a>)>> {
        if self.pos >= self.b.len() {
            return Ok(None);
        }
        let tag = self.varint()?;
        let field = (tag >> 3) as u32;
        let val = match tag & 7 {
            0 => PbValue::Int(self.varint()?),
            1 => {
                let s = self.take(8)?;
                PbValue::Int(u64::from_le_bytes(s.try_into().unwrap()))
            }
            2 => {
                let n = self.varint()? as usize;
                PbValue::Bytes(self.take(n)?)
            }
            5 => {
                let s = self.take(4)?;
                PbValue::Int(u32::from_le_bytes(s.try_into().unwrap()) as u64)
            }
            w => return Err(Error::Format(format!("cm protobuf: unsupported wire type {w}"))),
        };
        Ok(Some((field, val)))
    }
}

#[derive(Debug, Default, Clone)]
struct ProtoHeader {
    steamid: u64,
    client_sessionid: i32,
    jobid_source: u64,
    jobid_target: u64,
    target_job_name: String,
    eresult: i32,
    error_message: String,
}

impl ProtoHeader {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(48);
        if self.steamid != 0 {
            pb_field_fixed64(&mut out, 1, self.steamid);
        }
        if self.client_sessionid != 0 {
            pb_field_varint(&mut out, 2, self.client_sessionid as i64 as u64);
        }
        if self.jobid_source != 0 {
            pb_field_fixed64(&mut out, 10, self.jobid_source);
        }
        if self.jobid_target != 0 {
            pb_field_fixed64(&mut out, 11, self.jobid_target);
        }
        if !self.target_job_name.is_empty() {
            pb_field_bytes(&mut out, 12, self.target_job_name.as_bytes());
        }
        out
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut h = Self { eresult: 1, ..Default::default() };
        let mut pb = PbReader::new(bytes);
        while let Some((field, val)) = pb.next()? {
            match (field, val) {
                (1, PbValue::Int(v)) => h.steamid = v,
                (2, PbValue::Int(v)) => h.client_sessionid = v as i32,
                (10, PbValue::Int(v)) => h.jobid_source = v,
                (11, PbValue::Int(v)) => h.jobid_target = v,
                (12, PbValue::Bytes(s)) => h.target_job_name = String::from_utf8_lossy(s).into_owned(),
                (13, PbValue::Int(v)) => h.eresult = v as i32,
                (14, PbValue::Bytes(s)) => h.error_message = String::from_utf8_lossy(s).into_owned(),
                _ => {}
            }
        }
        Ok(h)
    }
}

struct CmMessage {
    emsg: u32,
    header: ProtoHeader,
    body: Vec<u8>,
}

fn encode_proto_msg(emsg: u32, header: &ProtoHeader, body: &[u8]) -> Vec<u8> {
    let hdr_bytes = header.encode();
    let mut out = Vec::with_capacity(8 + hdr_bytes.len() + body.len());
    out.extend_from_slice(&(emsg | PROTO_MASK).to_le_bytes());
    out.extend_from_slice(&(hdr_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&hdr_bytes);
    out.extend_from_slice(body);
    out
}

fn decode_cm_packet(raw: &[u8], out: &mut VecDeque<CmMessage>) -> Result<()> {
    if raw.len() < 8 {
        return Ok(());
    }
    let raw_emsg = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let is_proto = (raw_emsg & PROTO_MASK) != 0;
    let emsg = raw_emsg & !PROTO_MASK;
    if !is_proto {
        // Non-proto CM broadcasts (rare) are ignored by this client.
        return Ok(());
    }
    let hdr_len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    let body_start = 8usize.saturating_add(hdr_len);
    if body_start > raw.len() {
        return Err(Error::Format(format!(
            "CM emsg {emsg} header length {hdr_len} exceeds packet ({} B)",
            raw.len()
        )));
    }
    let header = ProtoHeader::decode(&raw[8..body_start])?;
    let body = &raw[body_start..];
    if emsg == EMSG_MULTI {
        let mut size_unzipped = 0u32;
        let mut msg_body: &[u8] = &[];
        let mut pb = PbReader::new(body);
        while let Some((field, val)) = pb.next()? {
            match (field, val) {
                (1, PbValue::Int(v)) => size_unzipped = v as u32,
                (2, PbValue::Bytes(s)) => msg_body = s,
                _ => {}
            }
        }
        let owned;
        let stream_bytes: &[u8] = if size_unzipped > 0 {
            owned = gunzip(msg_body, size_unzipped as usize)?;
            &owned
        } else {
            msg_body
        };
        let mut pos = 0usize;
        while pos + 4 <= stream_bytes.len() {
            let sub_len = u32::from_le_bytes([
                stream_bytes[pos],
                stream_bytes[pos + 1],
                stream_bytes[pos + 2],
                stream_bytes[pos + 3],
            ]) as usize;
            pos += 4;
            let Some(sub) = stream_bytes.get(pos..pos + sub_len) else {
                break;
            };
            pos += sub_len;
            decode_cm_packet(sub, out)?;
        }
        return Ok(());
    }
    out.push_back(CmMessage {
        emsg,
        header,
        body: body.to_vec(),
    });
    Ok(())
}

/// Minimal RFC 1952 gzip decompression using `miniz_oxide` (no extra crate).
fn gunzip(data: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    if data.len() < 18 || data[0] != 0x1F || data[1] != 0x8B || data[2] != 0x08 {
        return Err(Error::Format("CM Multi payload is not valid gzip".into()));
    }
    let flg = data[3];
    let mut pos = 10usize;
    if (flg & 0x04) != 0 {
        // FEXTRA
        if pos + 2 > data.len() {
            return Err(Error::Format("gzip truncated FEXTRA".into()));
        }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos = pos.saturating_add(2 + xlen);
    }
    if (flg & 0x08) != 0 {
        // FNAME
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if (flg & 0x10) != 0 {
        // FCOMMENT
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if (flg & 0x02) != 0 {
        // FHCRC
        pos += 2;
    }
    if pos + 8 > data.len() {
        return Err(Error::Format("gzip header exceeds buffer".into()));
    }
    let deflated = &data[pos..data.len() - 8];
    let limit = expected_len.max(MAX_WS_FRAME_BYTES);
    miniz_oxide::inflate::decompress_to_vec_with_limit(deflated, limit)
        .map_err(|e| Error::Format(format!("CM Multi gunzip failed: {e:?}")))
}

// ---------------------------------------------------------------------------
// Anonymous Steam CM Session
// ---------------------------------------------------------------------------

/// Live anonymous WebSocket CM session (no Steam account required).
pub struct AnonCmSession {
    ws: WsClient<TransportAdapter<Box<dyn Transport>>>,
    steamid: u64,
    session_id: i32,
    next_job_id: u64,
    inbox: VecDeque<CmMessage>,
}

impl AnonCmSession {
    /// Discover public WebSocket CMs, connect, and log on anonymously.
    pub fn connect() -> Result<Self> {
        let cms = discover_websocket_cms()?;
        Self::connect_endpoints(&cms)
    }

    /// Connect to the first working WebSocket CM in `endpoints` and log on anonymously.
    pub fn connect_endpoints(endpoints: &[String]) -> Result<Self> {
        if endpoints.is_empty() {
            return Err(Error::Network("no WebSocket CM endpoints".into()));
        }
        let mut errors = Vec::new();
        for ep in endpoints.iter().take(MAX_CM_ATTEMPTS) {
            match Self::connect_one(ep) {
                Ok(sess) => return Ok(sess),
                Err(e) => errors.push(format!("{ep}: {e}")),
            }
        }
        Err(Error::Network(format!(
            "anonymous Steam CM logon failed across {} hosts: {}",
            errors.len(),
            errors.join("; ")
        )))
    }

    fn connect_one(endpoint: &str) -> Result<Self> {
        let tls = open_tls_stream(endpoint)?;
        let ws = WsClient::upgrade(tls, endpoint, "/cmsocket/")?;
        let mut sess = Self {
            ws,
            steamid: ANON_STEAM_ID,
            session_id: 0,
            next_job_id: 1,
            inbox: VecDeque::new(),
        };
        sess.logon_anonymous()?;
        Ok(sess)
    }

    fn alloc_job_id(&mut self) -> u64 {
        let id = self.next_job_id;
        self.next_job_id += 1;
        id
    }

    fn send(&mut self, emsg: u32, header: &ProtoHeader, body: &[u8]) -> Result<()> {
        let packet = encode_proto_msg(emsg, header, body);
        self.ws.send_binary(&packet)
    }

    fn next_message(&mut self) -> Result<CmMessage> {
        loop {
            if let Some(m) = self.inbox.pop_front() {
                return Ok(m);
            }
            let frame = self.ws.read_binary()?;
            decode_cm_packet(&frame, &mut self.inbox)?;
        }
    }

    fn logon_anonymous(&mut self) -> Result<()> {
        let hdr = ProtoHeader {
            steamid: ANON_STEAM_ID,
            client_sessionid: 0,
            ..Default::default()
        };
        let mut body = Vec::new();
        pb_field_varint(&mut body, 1, STEAM_PROTOCOL_VERSION as u64);
        pb_field_bytes(&mut body, 50, b"english");
        self.send(EMSG_CLIENT_LOGON, &hdr, &body)?;
        for _ in 0..32 {
            let msg = self.next_message()?;
            if msg.emsg == EMSG_CLIENT_LOGON_RESPONSE {
                let mut eresult = 0i32;
                let mut pb = PbReader::new(&msg.body);
                while let Some((field, val)) = pb.next()? {
                    if let (1, PbValue::Int(v)) = (field, val) {
                        eresult = v as i32;
                    }
                }
                if eresult != 1 {
                    return Err(Error::Network(format!(
                        "anonymous CM logon rejected (EResult {eresult})"
                    )));
                }
                if msg.header.steamid != 0 {
                    self.steamid = msg.header.steamid;
                }
                self.session_id = msg.header.client_sessionid;
                return Ok(());
            }
        }
        Err(Error::Network("CM did not send ClientLogOnResponse".into()))
    }

    /// Fetch the anonymous decryption key for `depot_id` (e.g. Workshop depot `346110`).
    /// Key bytes are returned in a [`DepotKey`] (zeroized on drop, never logged).
    pub fn get_depot_decryption_key(&mut self, app_id: u32, depot_id: u32) -> Result<DepotKey> {
        let job_id = self.alloc_job_id();
        let hdr = ProtoHeader {
            steamid: self.steamid,
            client_sessionid: self.session_id,
            jobid_source: job_id,
            ..Default::default()
        };
        let mut body = Vec::new();
        pb_field_varint(&mut body, 1, depot_id as u64);
        pb_field_varint(&mut body, 2, app_id as u64);
        self.send(EMSG_CLIENT_GET_DEPOT_DECRYPTION_KEY, &hdr, &body)?;
        for _ in 0..64 {
            let msg = self.next_message()?;
            if msg.emsg == EMSG_CLIENT_GET_DEPOT_DECRYPTION_KEY_RESPONSE
                && (msg.header.jobid_target == job_id || msg.header.jobid_target == 0)
            {
                let (mut eresult, mut key_bytes) = (0i32, Vec::new());
                let mut pb = PbReader::new(&msg.body);
                while let Some((field, val)) = pb.next()? {
                    match (field, val) {
                        (1, PbValue::Int(v)) => eresult = v as i32,
                        (3, PbValue::Bytes(s)) => key_bytes = s.to_vec(),
                        _ => {}
                    }
                }
                if eresult != 1 {
                    key_bytes.zeroize();
                    return Err(Error::NotFound(format!(
                        "depot {depot_id} anonymous key denied (EResult {eresult})"
                    )));
                }
                if key_bytes.len() != 32 {
                    let n = key_bytes.len();
                    key_bytes.zeroize();
                    return Err(Error::Format(format!(
                        "depot {depot_id} key length {n} != 32"
                    )));
                }
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&key_bytes);
                key_bytes.zeroize();
                let key = DepotKey::from_bytes(arr);
                arr.zeroize();
                return Ok(key);
            }
        }
        Err(Error::Network(format!(
            "timed out waiting for depot {depot_id} decryption key"
        )))
    }

    /// Pipeline `ContentServerDirectory.GetManifestRequestCode#1` for every GID in `gids`
    /// over this session and return `{ manifest_gid -> request_code }`.
    pub fn get_manifest_request_codes(
        &mut self,
        app_id: u32,
        depot_id: u32,
        gids: &[u64],
    ) -> Result<HashMap<u64, u64>> {
        if gids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut pending: HashMap<u64, u64> = HashMap::with_capacity(gids.len());
        for &gid in gids {
            if pending.values().any(|&g| g == gid) {
                continue;
            }
            let job_id = self.alloc_job_id();
            let hdr = ProtoHeader {
                steamid: self.steamid,
                client_sessionid: self.session_id,
                jobid_source: job_id,
                target_job_name: "ContentServerDirectory.GetManifestRequestCode#1".into(),
                ..Default::default()
            };
            let mut body = Vec::new();
            pb_field_varint(&mut body, 1, app_id as u64);
            pb_field_varint(&mut body, 2, depot_id as u64);
            pb_field_varint(&mut body, 3, gid);
            self.send(EMSG_SERVICE_METHOD_CALL_FROM_CLIENT, &hdr, &body)?;
            pending.insert(job_id, gid);
        }

        let mut codes: HashMap<u64, u64> = HashMap::with_capacity(pending.len());
        let mut received = 0usize;
        while !pending.is_empty() && received < 256 {
            let msg = self.next_message()?;
            received += 1;
            if msg.emsg != EMSG_SERVICE_METHOD_RESPONSE {
                continue;
            }
            let Some(gid) = pending.remove(&msg.header.jobid_target) else {
                continue;
            };
            if msg.header.eresult != 1 {
                return Err(Error::Network(format!(
                    "GetManifestRequestCode(depot {depot_id}, gid {gid}) failed (EResult {}, {})",
                    msg.header.eresult, msg.header.error_message
                )));
            }
            let mut code = 0u64;
            let mut pb = PbReader::new(&msg.body);
            while let Some((field, val)) = pb.next()? {
                if let (1, PbValue::Int(v)) = (field, val) {
                    code = v;
                }
            }
            if code == 0 {
                return Err(Error::Format(format!(
                    "GetManifestRequestCode(depot {depot_id}, gid {gid}) returned code 0"
                )));
            }
            codes.insert(gid, code);
        }
        if !pending.is_empty() {
            let missing: Vec<u64> = pending.values().copied().collect();
            return Err(Error::Network(format!(
                "missing manifest request codes for depot {depot_id} gids {missing:?}"
            )));
        }
        Ok(codes)
    }
}

/// One-shot anonymous CM round-trip: returns the shared depot `346110` decryption key plus
/// manifest request codes for every requested Workshop manifest GID.
pub fn fetch_workshop_depot_access(gids: &[u64]) -> Result<(DepotKey, HashMap<u64, u64>)> {
    let mut cm = AnonCmSession::connect()?;
    let key = cm.get_depot_decryption_key(WORKSHOP_DEPOT_ID, WORKSHOP_DEPOT_ID)?;
    let codes = cm.get_manifest_request_codes(WORKSHOP_DEPOT_ID, WORKSHOP_DEPOT_ID, gids)?;
    Ok((key, codes))
}

/// Fetch only the anonymous depot `346110` decryption key (used for lazy chunk reads when
/// manifests are already cached on disk).
pub fn fetch_workshop_depot_key() -> Result<DepotKey> {
    let mut cm = AnonCmSession::connect()?;
    cm.get_depot_decryption_key(WORKSHOP_DEPOT_ID, WORKSHOP_DEPOT_ID)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_published_file_details_and_rejects_missing_or_error() {
        let json = r#"{"response":{"result":1,"resultcount":2,"publishedfiledetails":[
            {"publishedfileid":"731604991","result":1,"hcontent_file":"5355359079067795796","title":"Structures Plus (S+)","file_size":"61000000","time_updated":1700000000},
            {"publishedfileid":"1428596566","result":1,"hcontent_file":"8181818181818181818","title":"Auto Engrams!","file_size":1800000,"time_updated":1600000000}
        ]}}"#;
        let got = parse_published_file_details(json, &[731604991, 1428596566]).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].manifest_gid, 5355359079067795796);
        assert_eq!(got[0].file_size, 61_000_000);
        assert_eq!(got[1].manifest_gid, 8181818181818181818);
        assert_eq!(got[1].file_size, 1_800_000);

        let err = parse_published_file_details(json, &[999]).unwrap_err().to_string();
        assert!(err.contains("999"), "{err}");

        let bad = r#"{"response":{"publishedfiledetails":[{"publishedfileid":"42","result":9,"hcontent_file":"0"}]}}"#;
        let err = parse_published_file_details(bad, &[42]).unwrap_err().to_string();
        assert!(err.contains("42") && err.contains("9"), "{err}");
    }

    #[test]
    fn parses_websocket_cm_list_sorted_by_load() {
        let json = r#"{"response":{"serverlist":[
            {"endpoint":"tcp.example:27017","type":"netfilter","load":1.0},
            {"endpoint":"busy.example:27020","type":"websockets","load":80.0},
            {"endpoint":"light.example:443","type":"websockets","load":12.5}
        ]}}"#;
        assert_eq!(
            parse_websocket_cm_list(json).unwrap(),
            vec!["light.example:443", "busy.example:27020"]
        );
    }

    #[test]
    fn websocket_frame_encode_decode_round_trips_sizes() {
        for len in [0usize, 5, 125, 126, 300, 70_000] {
            let payload: Vec<u8> = (0..len).map(|i| (i * 13) as u8).collect();
            let frame = encode_ws_client_frame(0x02, &payload, [0x12, 0x34, 0x56, 0x78]);
            let mut cur = std::io::Cursor::new(frame);
            let (fin, op, got) = read_ws_frame(&mut cur).unwrap();
            assert!(fin && op == 0x02 && got == payload, "len={len}");
        }
        // RFC 6455 section 1.3 test vector for Sec-WebSocket-Accept.
        assert_eq!(ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn decodes_plain_and_gzipped_cm_multi_packets() {
        let inner1 = encode_proto_msg(
            EMSG_CLIENT_LOGON_RESPONSE,
            &ProtoHeader { steamid: 77, client_sessionid: 9, ..Default::default() },
            &[8, 1],
        );
        let inner2 = encode_proto_msg(
            EMSG_SERVICE_METHOD_RESPONSE,
            &ProtoHeader { jobid_target: 5, eresult: 1, ..Default::default() },
            &[8, 42],
        );
        let mut concat = Vec::new();
        for sub in [&inner1, &inner2] {
            concat.extend_from_slice(&(sub.len() as u32).to_le_bytes());
            concat.extend_from_slice(sub);
        }
        // Plain (uncompressed) Multi
        let mut multi_body = Vec::new();
        pb_field_bytes(&mut multi_body, 2, &concat);
        let multi = encode_proto_msg(EMSG_MULTI, &ProtoHeader::default(), &multi_body);
        let mut q = VecDeque::new();
        decode_cm_packet(&multi, &mut q).unwrap();
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].emsg, EMSG_CLIENT_LOGON_RESPONSE);
        assert_eq!(q[0].header.steamid, 77);
        assert_eq!(q[1].emsg, EMSG_SERVICE_METHOD_RESPONSE);
        assert_eq!(q[1].header.jobid_target, 5);

        // Gzipped Multi
        let deflated = miniz_oxide::deflate::compress_to_vec(&concat, 6);
        let mut gz = vec![0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0, 0xFF];
        gz.extend_from_slice(&deflated);
        gz.extend_from_slice(&[0u8; 8]); // crc + isize
        let mut gz_body = Vec::new();
        pb_field_varint(&mut gz_body, 1, concat.len() as u64);
        pb_field_bytes(&mut gz_body, 2, &gz);
        let gz_multi = encode_proto_msg(EMSG_MULTI, &ProtoHeader::default(), &gz_body);
        let mut q2 = VecDeque::new();
        decode_cm_packet(&gz_multi, &mut q2).unwrap();
        assert_eq!(q2.len(), 2);
        assert_eq!(q2[1].body, vec![8, 42]);
    }

    /// Live Valve SteamPipe probe: anonymous CM logon -> depot 346110 key -> manifest request
    /// codes -> CDN manifest fetch + parse -> `mod.info` chunk decrypt for live mods.
    /// `cargo.exe test --lib --profile fast -p steam-content live_workshop_cdn_manifest -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_workshop_cdn_manifest_and_chunk_probe() {
        let ids = [562231559u64, 1428596566, 731604991]; // Bright Torches, Auto Engrams, S+
        let t0 = std::time::Instant::now();
        let details = get_published_file_details(&ids).expect("GetPublishedFileDetails");
        let t_api = t0.elapsed().as_secs_f64() * 1000.0;
        let gids: Vec<u64> = details.iter().map(|d| d.manifest_gid).collect();
        let (key, codes) = fetch_workshop_depot_access(&gids).expect("anonymous CM session");
        let t_cm = t0.elapsed().as_secs_f64() * 1000.0;
        let cdn = crate::Cdn::discover().expect("CDN discover");
        for d in &details {
            let code = codes[&d.manifest_gid];
            let raw = cdn
                .fetch_manifest(WORKSHOP_DEPOT_ID, d.manifest_gid, code)
                .expect("fetch_manifest");
            let m = crate::Manifest::parse(&raw, Some(&key)).expect("Manifest::parse");
            assert_eq!(m.depot_id, WORKSHOP_DEPOT_ID);
            assert_eq!(m.gid, d.manifest_gid);
            let info = m.file("WindowsNoEditor/mod.info").expect("WindowsNoEditor/mod.info");
            let info_bytes = cdn
                .read_range(WORKSHOP_DEPOT_ID, &key, info, 0, info.size)
                .expect("read mod.info");
            assert!(!info_bytes.is_empty());
            println!(
                "mod {} ({}): gid={}, files={}, mod.info={} B",
                d.id,
                d.title,
                d.manifest_gid,
                m.files.len(),
                info_bytes.len()
            );
        }
        println!(
            "LIVE OK: api={t_api:.0} ms, cm+key+codes={:.0} ms, total={:.0} ms",
            t_cm - t_api,
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }
}
