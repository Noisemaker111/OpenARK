//! Ed25519 signature verification, SHA-256 integrity, and monotonic anti-downgrade checks
//! for signed client payloads.
//!
//! Only payloads signed by Jon's private key (whose 32-byte public key is baked into
//! `signing-pubkey.txt` at compile time) can ever be loaded.

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

/// Signed payload manifest served by `https://gameservers.noisemakerjon.com/api/client/payload/...`
/// and cached alongside every local `payload-v<N>.dll`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub version: u64,
    pub sha256: String,
    pub size: u64,
    pub abi: u32,
    pub min_loader: u32,
    pub built_at: u64,
    pub note: String,
    pub sig: String,
    pub url: String,
}

/// Parses a hex string into exact byte array length `N`.
pub fn decode_hex_array<const N: usize>(s: &str) -> Result<[u8; N], String> {
    let trimmed = s.trim();
    if trimmed.len() != N * 2 {
        return Err(format!("expected {} hex chars, got {}", N * 2, trimmed.len()));
    }
    let mut out = [0u8; N];
    let bytes = trimmed.as_bytes();
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(format!("invalid hex byte 0x{b:02x}")),
        }
    };
    for i in 0..N {
        out[i] = (val(bytes[i * 2])? << 4) | val(bytes[i * 2 + 1])?;
    }
    Ok(out)
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Domain-separated canonical message signed with Ed25519.
/// Rejects newlines in `note` so field boundaries cannot be forged.
pub fn canonical_message(m: &Manifest) -> Result<String, String> {
    if m.note.contains('\n') || m.note.contains('\r') {
        return Err("manifest note contains newline".into());
    }
    if m.sha256.len() != 64 || !m.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("manifest sha256 must be 64 lowercase hex chars".into());
    }
    Ok(format!(
        "ark-render-payload-v1\nversion={}\nsha256={}\nsize={}\nabi={}\nmin_loader={}\nbuilt_at={}\nnote={}\n",
        m.version, m.sha256, m.size, m.abi, m.min_loader, m.built_at, m.note,
    ))
}

/// Verifies Ed25519 signature (strict), ABI compatibility, loader version, and monotonic
/// anti-downgrade floor (`m.version >= min_version`).
pub fn verify_manifest(
    m: &Manifest,
    pubkey_bytes: &[u8; 32],
    min_version: u64,
    loader_version: u32,
    loader_abi: u32,
) -> Result<(), String> {
    if m.version == 0 {
        return Err("payload version 0 is invalid".into());
    }
    if m.abi != loader_abi {
        return Err(format!("payload ABI {} != loader ABI {}", m.abi, loader_abi));
    }
    if m.min_loader > loader_version {
        return Err(format!("payload requires loader v{}, have v{}", m.min_loader, loader_version));
    }
    if m.version < min_version {
        return Err(format!(
            "refused downgrade: payload v{} < minimum allowed v{}",
            m.version, min_version
        ));
    }
    if m.size == 0 || m.size > 64 * 1024 * 1024 {
        return Err(format!("payload size {} out of bounds", m.size));
    }
    let msg = canonical_message(m)?;
    let sig_bytes = decode_hex_array::<64>(&m.sig).map_err(|e| format!("bad signature hex: {e}"))?;
    let vk = VerifyingKey::from_bytes(pubkey_bytes).map_err(|e| format!("bad public key: {e}"))?;
    let sig = Signature::from_bytes(&sig_bytes);
    vk.verify_strict(msg.as_bytes(), &sig)
        .map_err(|_| "Ed25519 signature verification FAILED (not signed by owner key)".to_string())
}

/// Verifies downloaded or cached DLL bytes against an already-verified manifest.
pub fn verify_payload_bytes(m: &Manifest, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 != m.size {
        return Err(format!("payload size mismatch: got {} B, manifest signed {} B", bytes.len(), m.size));
    }
    let got = sha256_hex(bytes);
    if got != m.sha256 {
        return Err(format!("payload SHA-256 mismatch: got {got}, manifest signed {}", m.sha256));
    }
    Ok(())
}

/// Minimal flat JSON object parser (avoids pulling serde_json into the tiny loader DLL).
pub fn parse_manifest_json(raw: &str) -> Result<Manifest, String> {
    let str_field = |k: &str| extract_json_string(raw, k);
    let u64_field = |k: &str| extract_json_u64(raw, k);

    let version = u64_field("version").ok_or("missing version")?;
    let sha256 = str_field("sha256").ok_or("missing sha256")?.to_ascii_lowercase();
    let size = u64_field("size").ok_or("missing size")?;
    let abi = u64_field("abi").ok_or("missing abi")? as u32;
    let min_loader = u64_field("min_loader").unwrap_or(1) as u32;
    let built_at = u64_field("built_at").unwrap_or(0);
    let note = str_field("note").unwrap_or_default();
    let sig = str_field("sig").ok_or("missing sig")?;
    let url = str_field("url").unwrap_or_else(|| format!("/api/client/payload/v/{version}/dll"));

    Ok(Manifest { version, sha256, size, abi, min_loader, built_at, note, sig, url })
}

pub fn serialize_manifest_json(m: &Manifest) -> String {
    format!(
        "{{\"version\":{},\"sha256\":\"{}\",\"size\":{},\"abi\":{},\"min_loader\":{},\"built_at\":{},\"note\":\"{}\",\"sig\":\"{}\",\"url\":\"{}\"}}\n",
        m.version,
        json_escape(&m.sha256),
        m.size,
        m.abi,
        m.min_loader,
        m.built_at,
        json_escape(&m.note),
        json_escape(&m.sig),
        json_escape(&m.url),
    )
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Finds `"key":` outside of JSON string values and returns the slice starting after `:`.
fn find_json_value<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let b = raw.as_bytes();
    let mut i = 0usize;
    let mut in_str = false;
    while i < b.len() {
        if in_str {
            if b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b[i] == b'"' {
            if raw[i..].starts_with(&needle) {
                let mut j = i + needle.len();
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < b.len() && b[j] == b':' {
                    j += 1;
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    return Some(&raw[j..]);
                }
            }
            in_str = true;
            i += 1;
            continue;
        }
        i += 1;
    }
    None
}

pub(crate) fn extract_json_u64(raw: &str, key: &str) -> Option<u64> {
    let rest = find_json_value(raw, key)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() { None } else { digits.parse().ok() }
}

pub(crate) fn extract_json_string(raw: &str, key: &str) -> Option<String> {
    let rest = find_json_value(raw, key)?;
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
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
                    let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

pub(crate) fn extract_json_u64_array(raw: &str, key: &str) -> Vec<u64> {
    let Some(rest) = find_json_value(raw, key) else { return Vec::new() };
    let Some(body) = rest.strip_prefix('[') else { return Vec::new() };
    let Some(end) = body.find(']') else { return Vec::new() };
    body[..end].split(',').filter_map(|s| s.trim().parse::<u64>().ok()).collect()
}

/// Baked-in Ed25519 public key from `crates/ark-loader/signing-pubkey.txt`.
pub fn baked_pubkey() -> Result<[u8; 32], String> {
    let raw = include_str!("../signing-pubkey.txt");
    decode_hex_array::<32>(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn make_signed(sk: &SigningKey, version: u64, payload: &[u8]) -> Manifest {
        let mut m = Manifest {
            version,
            sha256: sha256_hex(payload),
            size: payload.len() as u64,
            abi: 1,
            min_loader: 1,
            built_at: 1796670000,
            note: "test build".into(),
            sig: String::new(),
            url: format!("/api/client/payload/v/{version}/dll"),
        };
        let msg = canonical_message(&m).unwrap();
        let sig = sk.sign(msg.as_bytes());
        m.sig = sig.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        m
    }

    #[test]
    fn valid_signature_passes_and_tampering_or_downgrade_fails() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let dll = b"MZ-fake-payload-v2-bytes";

        let m = make_signed(&sk, 2, dll);
        let json = serialize_manifest_json(&m);
        let parsed = parse_manifest_json(&json).unwrap();
        assert_eq!(parsed, m);

        // Valid v2 passes with min_version=1 or 2.
        assert!(verify_manifest(&parsed, &pk, 1, 1, 1).is_ok());
        assert!(verify_manifest(&parsed, &pk, 2, 1, 1).is_ok());
        assert!(verify_payload_bytes(&parsed, dll).is_ok());

        // Downgrade refused (min_version=3 > v2).
        let err = verify_manifest(&parsed, &pk, 3, 1, 1).unwrap_err();
        assert!(err.contains("downgrade"), "{err}");

        // Wrong signing key refused.
        let other_pk = SigningKey::from_bytes(&[9u8; 32]).verifying_key().to_bytes();
        let err = verify_manifest(&parsed, &other_pk, 1, 1, 1).unwrap_err();
        assert!(err.contains("FAILED"), "{err}");

        // 1-bit tampered manifest note refused.
        let mut tampered_m = parsed.clone();
        tampered_m.note = "evil build".into();
        assert!(verify_manifest(&tampered_m, &pk, 1, 1, 1).is_err());

        // 1-bit tampered DLL refused.
        let mut tampered_dll = dll.to_vec();
        tampered_dll[5] ^= 1;
        let err = verify_payload_bytes(&parsed, &tampered_dll).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "{err}");
    }
}
