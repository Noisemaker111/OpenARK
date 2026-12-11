// embedded.rs — Compiled-in compressed payloads with fail-closed SHA-256 verification on extraction.

use crate::manifest::sha256_bytes;
use flate2::read::DeflateDecoder;
use std::io::Read;

#[derive(Debug, Clone, Copy)]
pub struct EmbeddedPayload {
    pub rel_path: &'static str,
    pub sha256: &'static str,
    pub raw_len: u64,
    pub deflated: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/embedded_payloads.rs"));

pub fn has_embedded_payloads() -> bool {
    !EMBEDDED_PAYLOADS.is_empty()
}

pub fn list_embedded() -> &'static [EmbeddedPayload] {
    EMBEDDED_PAYLOADS
}

pub fn find_embedded(rel_path: &str) -> Option<&'static EmbeddedPayload> {
    let want = rel_path.replace('\\', "/");
    EMBEDDED_PAYLOADS
        .iter()
        .find(|e| e.rel_path.eq_ignore_ascii_case(&want))
}

/// Decompresses an embedded payload and verifies its exact byte length and SHA-256 digest (fail-closed).
pub fn extract_verified(entry: &EmbeddedPayload) -> Result<Vec<u8>, String> {
    let mut decoder = DeflateDecoder::new(entry.deflated);
    let mut out = Vec::with_capacity(entry.raw_len as usize);
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("Failed decompressing embedded payload {}: {e}", entry.rel_path))?;

    if out.len() as u64 != entry.raw_len {
        return Err(format!(
            "Embedded payload {} length mismatch (expected {} B, got {} B)",
            entry.rel_path,
            entry.raw_len,
            out.len()
        ));
    }

    let actual_sha = sha256_bytes(&out);
    if actual_sha != entry.sha256 {
        return Err(format!(
            "Embedded payload {} SHA-256 mismatch (expected {}, got {})",
            entry.rel_path, entry.sha256, actual_sha
        ));
    }
    Ok(out)
}
