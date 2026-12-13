//! Turns a Steam Workshop download tree (`<id>/WindowsNoEditor|LinuxNoEditor`, from Steam
//! or anonymous SteamCMD) into an installed `Content/Mods/<id>` + `<id>.mod`, the way ARK's
//! own `FSteamWorkshop` does on the main menu.
use std::io::Read;
use std::path::{Path, PathBuf};

/// `.z` chunked-zlib header signature used by ARK's Steam Workshop uploads.
pub(super) const Z_SIGNATURE: u64 = 0x9E2A83C1;

/// Decompresses an ARK `.z` chunked-zlib file (byte-for-byte compatible with
/// `crates/panel/src/modinstall.rs::decompress_z`).
pub fn decompress_z(data: &[u8]) -> Result<Vec<u8>, String> {
    let u64_at = |o: usize| {
        data.get(o..o + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            .ok_or("truncated .z header")
    };
    if u64_at(0)? != Z_SIGNATURE {
        return Err("not an ARK .z file".into());
    }
    let total = u64_at(24)? as usize;
    let mut chunks = Vec::new();
    let (mut at, mut sum) = (32usize, 0usize);
    while sum < total {
        let (c, u) = (u64_at(at)? as usize, u64_at(at + 8)? as usize);
        if u == 0 {
            return Err("empty .z chunk".into());
        }
        chunks.push(c);
        sum += u;
        at += 16;
    }
    let mut out = Vec::with_capacity(total);
    for c in chunks {
        let src = data.get(at..at + c).ok_or("truncated .z chunk")?;
        flate2::read::ZlibDecoder::new(src)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
        at += c;
    }
    if out.len() != total {
        return Err(format!(".z unpacked to {} bytes, header says {total}", out.len()));
    }
    Ok(out)
}

pub(super) fn fstring(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.extend_from_slice(&0u32.to_le_bytes());
    } else {
        out.extend_from_slice(&(s.len() as u32 + 1).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }
}

/// Parses the map names from `mod.info`: an FString (the mod's folder name), a count, then
/// that many FStrings.
pub fn mod_info_maps(info: &[u8]) -> Result<Vec<String>, String> {
    let mut at = 0usize;
    let read_u32 = |at: &mut usize| -> Result<u32, String> {
        let v = info
            .get(*at..*at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .ok_or("truncated mod.info")?;
        *at += 4;
        Ok(v)
    };
    let read_str = |at: &mut usize| -> Result<String, String> {
        let n = read_u32(at)? as usize;
        let s = info.get(*at..*at + n).ok_or("truncated mod.info")?;
        *at += n;
        Ok(String::from_utf8_lossy(s.strip_suffix(&[0]).unwrap_or(s)).into_owned())
    };
    let _name = read_str(&mut at)?;
    let n = read_u32(&mut at)?;
    (0..n).map(|_| read_str(&mut at)).collect()
}

/// Builds `<id>.mod` matching ARK's own Workshop installer byte-for-byte: id, empty title,
/// relative install path, map names, marker, then optional `modmeta.info`.
pub fn mod_file(id: u64, info: &[u8], meta: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let mut out = id.to_le_bytes().to_vec();
    fstring(&mut out, "");
    fstring(&mut out, &format!("../../../ShooterGame/Content/Mods/{id}"));
    let maps = mod_info_maps(info)?;
    out.extend_from_slice(&(maps.len() as u32).to_le_bytes());
    for m in &maps {
        fstring(&mut out, m);
    }
    out.extend_from_slice(&[0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00]);
    match meta {
        Some(m) => {
            out.push(1);
            out.extend_from_slice(m);
        }
        None => out.push(0),
    }
    Ok(out)
}

/// Unpacks a Steam Workshop mod folder (`<steamapps>/workshop/content/346110/<id>`) into
/// `mods_dir/<id>/` and writes `mods_dir/<id>.mod` last via Windows-safe staging + replace.
pub fn unpack_workshop_mod(workshop_mod_dir: &Path, mods_dir: &Path, id: u64) -> Result<usize, String> {
    let src = ["WindowsNoEditor", "LinuxNoEditor"]
        .iter()
        .map(|d| workshop_mod_dir.join(d))
        .find(|p| p.join("mod.info").is_file())
        .ok_or("the download has no mod.info")?;
    let e = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(mods_dir).map_err(e)?;
    let staging = mods_dir.join(format!(".{id}.unpacking"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(e)?;

    let write_tree = || -> Result<usize, String> {
        let mut files = 0usize;
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            for entry in std::fs::read_dir(src.join(&rel)).map_err(e)? {
                let entry = entry.map_err(e)?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = rel.join(&name);
                if entry.file_type().map_err(e)?.is_dir() {
                    stack.push(path);
                    continue;
                }
                if name.ends_with(".uncompressed_size") {
                    continue;
                }
                let data = std::fs::read(entry.path()).map_err(e)?;
                let (path, data) = match name.strip_suffix(".z") {
                    Some(plain) => (
                        rel.join(plain),
                        decompress_z(&data).map_err(|m| format!("{}: {m}", path.display()))?,
                    ),
                    None => (path, data),
                };
                let to = staging.join(&path);
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(e)?;
                }
                std::fs::write(to, data).map_err(e)?;
                files += 1;
            }
        }
        Ok(files)
    };

    let files = match write_tree() {
        Ok(n) => n,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err);
        }
    };

    let info = match std::fs::read(src.join("mod.info")) {
        Ok(b) => b,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err.to_string());
        }
    };
    let meta = std::fs::read(src.join("modmeta.info")).ok();
    let dot_mod = match mod_file(id, &info, meta.as_deref()) {
        Ok(b) => b,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err);
        }
    };

    let dest = mods_dir.join(id.to_string());
    if dest.exists() {
        if let Err(err) = std::fs::remove_dir_all(&dest) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err.to_string());
        }
    }
    if let Err(err) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err.to_string());
    }

    let dot_mod_path = mods_dir.join(format!("{id}.mod"));
    let tmp = mods_dir.join(format!(".{id}.mod.tmp"));
    std::fs::write(&tmp, dot_mod).map_err(e)?;
    if dot_mod_path.exists() {
        let _ = std::fs::remove_file(&dot_mod_path);
    }
    if let Err(err) = std::fs::rename(&tmp, &dot_mod_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(files)
}
