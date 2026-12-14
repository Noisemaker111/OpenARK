//! A Win64 file a live update rewrote, recorded in whichever install receipt owns it (full:
//! `Win64/.ark-patcher-state.json`, keys relative to Win64; Tiny: `.ark-patcher-stream.json` three
//! levels up, keys from the Tiny root), so the app's integrity check before Join accepts it.
//! Same rule as `installer/src/payload_release.rs` `record_in_receipt` and `tools/dev.ts`
//! `recordInReceipt`: the JSON is edited in place, a file no receipt lists is left alone.
use std::path::Path;

const RECEIPTS: [&str; 2] = [".ark-patcher-state.json", ".ark-patcher-stream.json"];

pub fn record(win64: &Path, name: &str, bytes: &[u8]) -> Result<bool, String> {
    let full = win64.join(RECEIPTS[0]);
    let tiny = win64.ancestors().nth(3).map(|r| r.join(RECEIPTS[1]));
    let lower = name.to_ascii_lowercase();
    let suffix = format!("binaries/win64/{lower}");
    for path in std::iter::once(full).chain(tiny) {
        let Ok(raw) = std::fs::read(&path) else { continue };
        let mut v: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| format!("receipt {} unreadable: {e}", path.display()))?;
        let Some(files) = v.get_mut("files").and_then(|f| f.as_object_mut()) else { continue };
        let Some(entry) = files.iter_mut().find_map(|(k, e)| {
            let k = k.to_ascii_lowercase();
            (k == lower || k.ends_with(&suffix)).then_some(e)
        }) else {
            continue;
        };
        entry["sha256"] = super::sha256_hex(bytes).into();
        entry["bytes"] = (bytes.len() as u64).into();
        let json = serde_json::to_string_pretty(&v).map_err(|e| format!("receipt {}: {e}", path.display()))?;
        super::write_atomic(&path, format!("{json}\n").as_bytes())?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_the_new_hash_in_the_tiny_receipt_and_keeps_unknown_fields() {
        let root = std::env::temp_dir().join(format!("live-receipt-{}", std::process::id()));
        let win64 = root.join("ShooterGame").join("Binaries").join("Win64");
        std::fs::create_dir_all(&win64).unwrap();
        let receipt = root.join(RECEIPTS[1]);
        std::fs::write(&receipt, r#"{"extra":7,"files":{"ShooterGame/Binaries/Win64/ark_symbols.bin":{"sha256":"old","bytes":1,"kept":true}}}"#).unwrap();
        assert!(record(&win64, "ark_symbols.bin", b"abc").unwrap());
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&receipt).unwrap()).unwrap();
        let e = &v["files"]["ShooterGame/Binaries/Win64/ark_symbols.bin"];
        assert_eq!(e["sha256"], super::super::sha256_hex(b"abc"));
        assert_eq!((e["bytes"].as_u64(), e["kept"].as_bool(), v["extra"].as_u64()), (Some(3), Some(true), Some(7)));
        assert!(!record(&win64, "other.bin", b"x").unwrap(), "a file no receipt lists is left alone");
        let _ = std::fs::remove_dir_all(&root);
    }
}
