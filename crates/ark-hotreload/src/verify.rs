// verify.rs — Fail-closed SHA-256 and Ed25519 payload verification helpers for `ark-hotreload`.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};

/// Domain separator prefixed to SHA-256 hex digests before Ed25519 signing/verification.
pub const SIGNATURE_DOMAIN_PREFIX: &[u8] = b"ark-hotreload-v1:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    Io(String),
    InvalidHex(String),
    Sha256Mismatch { expected: String, actual: String },
    MissingSignature,
    InvalidPublicKey(String),
    InvalidSignatureFormat(String),
    SignatureRejected,
    NotNativePayload,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VerifyError::Io(e) => write!(f, "verification I/O error: {e}"),
            VerifyError::InvalidHex(e) => write!(f, "invalid hex: {e}"),
            VerifyError::Sha256Mismatch { expected, actual } => {
                write!(f, "SHA-256 mismatch: expected {expected}, got {actual}")
            }
            VerifyError::MissingSignature => {
                write!(f, "Ed25519 signature required by policy but none was provided")
            }
            VerifyError::InvalidPublicKey(e) => write!(f, "invalid Ed25519 public key: {e}"),
            VerifyError::InvalidSignatureFormat(e) => {
                write!(f, "invalid Ed25519 signature format: {e}")
            }
            VerifyError::SignatureRejected => write!(f, "Ed25519 signature verification failed"),
            VerifyError::NotNativePayload => {
                write!(f, "payload is not a native PE/ELF/Mach-O image")
            }
        }
    }
}

impl std::error::Error for VerifyError {}

impl From<io::Error> for VerifyError {
    fn from(e: io::Error) -> Self {
        VerifyError::Io(e.to_string())
    }
}

/// Computes raw 32-byte SHA-256 digest.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Computes lowercase 64-character hex SHA-256 digest.
pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&sha256_bytes(data))
}

/// Streams a file in 64 KiB chunks and returns its lowercase 64-char hex SHA-256 digest.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let out = hasher.finalize();
    Ok(hex_encode(&out))
}

/// Encodes arbitrary bytes as lowercase hexadecimal.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decodes a hex string (whitespace trimmed) into raw bytes.
pub fn hex_decode(input: &str) -> Result<Vec<u8>, VerifyError> {
    let s = input.trim();
    if s.len() % 2 != 0 {
        return Err(VerifyError::InvalidHex(format!(
            "odd hex length {}",
            s.len()
        )));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = from_hex_digit(bytes[i])?;
        let lo = from_hex_digit(bytes[i + 1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn from_hex_digit(b: u8) -> Result<u8, VerifyError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(VerifyError::InvalidHex(format!(
            "non-hex byte 0x{b:02x}"
        ))),
    }
}

#[cfg(windows)]
#[link(name = "advapi32")]
extern "system" {
    // RtlGenRandom: the OS CSPRNG behind CryptGenRandom, exported under this name.
    #[link_name = "SystemFunction036"]
    fn rtl_gen_random(buf: *mut u8, len: u32) -> u8;
}

/// Fills `buf` from the operating system CSPRNG (no extra crates, so no lockfile churn).
pub fn os_random(buf: &mut [u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        // SAFETY: `buf` is a valid writable slice of `buf.len()` bytes for the duration of the call.
        let ok = unsafe { rtl_gen_random(buf.as_mut_ptr(), buf.len() as u32) };
        if ok == 0 {
            return Err(io::Error::new(io::ErrorKind::Other, "RtlGenRandom failed"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        File::open("/dev/urandom")?.read_exact(buf)
    }
}

/// Generates a fresh 32-byte Ed25519 secret key seed from the OS CSPRNG.
pub fn generate_secret_key() -> io::Result<[u8; 32]> {
    let mut sk = [0u8; 32];
    os_random(&mut sk)?;
    if sk.iter().all(|&b| b == 0) {
        return Err(io::Error::new(io::ErrorKind::Other, "OS RNG returned all zeros"));
    }
    Ok(sk)
}

/// Parses a 32-byte key given either as 64 hex characters or as a path to a file holding them
/// (what `ark-modsync keygen` writes), so CLIs take `--sign-key ark-live.key` or the raw hex.
pub fn parse_key32_arg(arg: &str) -> Result<[u8; 32], VerifyError> {
    let trimmed = arg.trim();
    let text = if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        trimmed.to_string()
    } else {
        std::fs::read_to_string(trimmed)
            .map_err(|e| VerifyError::Io(format!("reading key file '{trimmed}': {e}")))?
            .trim()
            .to_string()
    };
    let bytes = hex_decode(&text)?;
    if bytes.len() != 32 {
        return Err(VerifyError::InvalidHex(format!(
            "expected 32-byte key (64 hex chars), got {} bytes",
            bytes.len()
        )));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// True when `head` starts like a native loadable image: PE (`MZ`), ELF, or Mach-O (thin or fat).
pub fn is_native_payload_header(head: &[u8]) -> bool {
    const MACHO: [[u8; 4]; 5] = [
        [0xFE, 0xED, 0xFA, 0xCE],
        [0xCE, 0xFA, 0xED, 0xFE],
        [0xFE, 0xED, 0xFA, 0xCF],
        [0xCF, 0xFA, 0xED, 0xFE],
        [0xCA, 0xFE, 0xBA, 0xBE],
    ];
    head.starts_with(b"MZ")
        || head.starts_with(b"\x7fELF")
        || (head.len() >= 4 && MACHO.iter().any(|m| head[..4] == m[..]))
}

/// Constructs the canonical signed message for a payload SHA-256 hex digest.
pub fn canonical_signature_message(sha256_hex: &str) -> Vec<u8> {
    let mut msg = Vec::with_capacity(SIGNATURE_DOMAIN_PREFIX.len() + 64);
    msg.extend_from_slice(SIGNATURE_DOMAIN_PREFIX);
    msg.extend_from_slice(sha256_hex.trim().to_ascii_lowercase().as_bytes());
    msg
}

/// Signs a payload's SHA-256 hex digest with a 32-byte Ed25519 secret key seed.
pub fn sign_payload_digest(secret_key: &[u8; 32], payload_sha256: &str) -> [u8; 64] {
    let signing = SigningKey::from_bytes(secret_key);
    let msg = canonical_signature_message(payload_sha256);
    signing.sign(&msg).to_bytes()
}

/// Derives the 32-byte Ed25519 public verifying key from a 32-byte secret key seed.
pub fn public_key_from_secret(secret_key: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(secret_key)
        .verifying_key()
        .to_bytes()
}

/// Fail-closed verification policy applied to every payload before loading.
#[derive(Debug, Clone, Default)]
pub struct VerifyPolicy {
    /// If `Some`, the payload's SHA-256 must exactly match this 64-char hex digest.
    pub expected_sha256: Option<String>,
    /// If `Some`, a valid Ed25519 signature over `ark-hotreload-v1:<sha256>` is mandatory.
    pub ed25519_public_key: Option<[u8; 32]>,
    /// Reject bytes that are not a native image (PE/ELF/Mach-O) before the active payload is detached,
    /// so a truncated or mislabeled upload never costs an unload + rollback.
    pub require_native_header: bool,
}

impl VerifyPolicy {
    /// Verifies `payload_bytes` against SHA-256 and optional Ed25519 signature.
    /// Returns the verified lowercase 64-char SHA-256 hex digest on success.
    pub fn verify_bytes(
        &self,
        payload_bytes: &[u8],
        signature_bytes: Option<&[u8]>,
    ) -> Result<String, VerifyError> {
        let actual_sha = sha256_hex(payload_bytes);

        if self.require_native_header && !is_native_payload_header(payload_bytes) {
            return Err(VerifyError::NotNativePayload);
        }

        if let Some(expected) = &self.expected_sha256 {
            let norm = expected.trim().to_ascii_lowercase();
            if norm.len() != 64 || hex_decode(&norm).is_err() {
                return Err(VerifyError::InvalidHex(format!(
                    "expected SHA-256 must be 64 hex chars, got '{}'",
                    expected.trim()
                )));
            }
            if actual_sha != norm {
                return Err(VerifyError::Sha256Mismatch {
                    expected: norm,
                    actual: actual_sha,
                });
            }
        }

        if let Some(pub_bytes) = &self.ed25519_public_key {
            let sig_raw = signature_bytes.ok_or(VerifyError::MissingSignature)?;
            let sig_arr = parse_signature_bytes(sig_raw)?;
            let vk = VerifyingKey::from_bytes(pub_bytes)
                .map_err(|e| VerifyError::InvalidPublicKey(e.to_string()))?;
            let sig = Signature::from_bytes(&sig_arr);
            let msg = canonical_signature_message(&actual_sha);
            vk.verify(&msg, &sig)
                .map_err(|_| VerifyError::SignatureRejected)?;
        }

        Ok(actual_sha)
    }
}

/// Accepts either raw 64-byte Ed25519 signature or 128-character hex text (with optional whitespace).
pub fn parse_signature_bytes(raw: &[u8]) -> Result<[u8; 64], VerifyError> {
    if raw.len() == 64 {
        let mut arr = [0u8; 64];
        arr.copy_from_slice(raw);
        return Ok(arr);
    }
    let as_str = std::str::from_utf8(raw)
        .map_err(|e| VerifyError::InvalidSignatureFormat(e.to_string()))?;
    let decoded = hex_decode(as_str)
        .map_err(|e| VerifyError::InvalidSignatureFormat(e.to_string()))?;
    if decoded.len() != 64 {
        return Err(VerifyError::InvalidSignatureFormat(format!(
            "expected 64 signature bytes, got {}",
            decoded.len()
        )));
    }
    let mut arr = [0u8; 64];
    arr.copy_from_slice(&decoded);
    Ok(arr)
}
