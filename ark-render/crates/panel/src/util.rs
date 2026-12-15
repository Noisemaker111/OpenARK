//! Shared panel utilities: SHA-256 re-exports, UTC timestamps, random tokens, encoding, and ZIP builder.
use rand::RngCore;
use std::path::Path;

pub use ark_contracts::kv::now_unix_s as now_unix;
pub use ark_contracts::sha256::{Sha256, hex_lower as hex};

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(data);
    s.finish_bytes()
}

/// Converts UTC Unix seconds into `(year, month, day)` via Howard Hinnant's civil-date algorithm.
pub fn utc_ymd(unix_secs: i64) -> (i64, i64, i64) {
    let days = unix_secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// UTC time as `YYYYMMDD-HHMMSS`, for file names and audit entries.
pub fn stamp() -> String {
    let s = now_unix() as i64;
    let rem = s.rem_euclid(86_400);
    let (y, m, d) = utc_ymd(s);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Reads a PID file (such as `child.pid` or `supervisor.pid`) and returns `Some(pid)` only
/// when `pid > 0` and `/proc/<pid>` currently exists.
pub fn read_live_pid(path: &Path) -> Option<u32> {
    let p = std::fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()?;
    #[cfg(target_os = "linux")]
    let alive = Path::new(&format!("/proc/{p}")).exists();
    #[cfg(not(target_os = "linux"))]
    let alive = p == std::process::id();
    (p > 0 && alive).then_some(p)
}

pub fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut b);
    hex(&b)
}

/// Easy to read aloud and type on a phone: four groups of lowercase letters and digits.
pub fn random_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.chunks(4)
        .map(|c| c.iter().map(|x| ALPHABET[*x as usize % ALPHABET.len()] as char).collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// Writes a file readable only by the current user (mode 0600 on Unix).
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(text.as_bytes())
}

pub fn read_json_file(path: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<serde_json::Value>(&raw).ok()
}

/// Canonical staging testmap name for a cluster map (`Valguero_P` -> `stage-valguerop`).
pub fn stage_testmap_name(map: &str) -> String {
    let slug: String = map
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!("stage-{slug}")
}

pub fn base64url(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(T[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(T[(n & 63) as usize] as char);
        }
    }
    out
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Builds an uncompressed (STORE) ZIP archive in memory.
pub fn zip_store(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_b = name.as_bytes();
        let name_len = name_b.len() as u16;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x5986u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x5986u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_b);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    let count = files.len() as u16;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_rfc7636_pkce_vector() {
        // RFC 7636 PKCE S256 test vector
        let verifier = b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(base64url(&sha256(verifier)), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn utc_ymd_converts_epoch_and_leap_dates() {
        assert_eq!(utc_ymd(0), (1970, 1, 1));
        assert_eq!(utc_ymd(1_796_601_600), (2026, 12, 7));
        assert_eq!(utc_ymd(1_709_164_800), (2024, 2, 29));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn read_live_pid_accepts_current_process_and_rejects_missing_or_zero() {
        let dir = std::env::temp_dir().join(format!("ark-util-pid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pf = dir.join("child.pid");
        assert_eq!(read_live_pid(&pf), None);
        std::fs::write(&pf, "0\n").unwrap();
        assert_eq!(read_live_pid(&pf), None);
        std::fs::write(&pf, format!("{}\n", std::process::id())).unwrap();
        assert_eq!(read_live_pid(&pf), Some(std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crc32_and_zip_store_valid() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let z = zip_store(&[("hello.txt", b"world")]);
        assert_eq!(&z[0..4], &0x0403_4b50u32.to_le_bytes());
        assert_eq!(&z[z.len() - 22..z.len() - 18], &0x0605_4b50u32.to_le_bytes());
    }

    #[test]
    fn stage_testmap_name_strips_non_alnum() {
        assert_eq!(stage_testmap_name("TheIsland"), "stage-theisland");
        assert_eq!(stage_testmap_name("Valguero_P"), "stage-valguerop");
        assert_eq!(stage_testmap_name("Aberration_P"), "stage-aberrationp");
    }
}
