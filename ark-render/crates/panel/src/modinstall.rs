//! Installs a Workshop mod into the server while its maps keep running, which the
//! server's own `-automanagedmods` installer only does at start (it blocks the game
//! thread on SteamCMD). SteamCMD downloads into the workshop folder; this unpacks the
//! `WindowsNoEditor` tree into `Content/Mods/<id>/` (the Linux `ShooterGameServer`
//! binary only ever unpacks `WindowsNoEditor`, never `LinuxNoEditor`; each `.z` is
//! ARK's chunked zlib) and writes `Content/Mods/<id>.mod` last, the same bytes the
//! server's installer writes. A running map with the livemods library picks the mod up
//! once that file appears.
use std::io::Read;
use std::path::{Path, PathBuf};

/// `.z` header: signature, chunk size, then (compressed, uncompressed) totals and one
/// pair per chunk, then the zlib streams.
const Z_SIGNATURE: u64 = 0x9E2A83C1;

pub fn decompress_z(data: &[u8]) -> Result<Vec<u8>, String> {
    let u64_at = |o: usize| data.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or("truncated .z header");
    if u64_at(0)? != Z_SIGNATURE {
        return Err("not an ARK .z file".into());
    }
    let total = u64_at(24)? as usize;
    let mut chunks = vec![];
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
        flate2::read::ZlibDecoder::new(src).read_to_end(&mut out).map_err(|e| e.to_string())?;
        at += c;
    }
    if out.len() != total {
        return Err(format!(".z unpacked to {} bytes, header says {total}", out.len()));
    }
    Ok(out)
}

fn fstring(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.extend_from_slice(&0u32.to_le_bytes());
    } else {
        out.extend_from_slice(&(s.len() as u32 + 1).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }
}

/// The map names in `mod.info`: an FString (the mod's folder name), a count, then that
/// many FStrings.
pub fn mod_info_maps(info: &[u8]) -> Result<Vec<String>, String> {
    let mut at = 0usize;
    let read_u32 = |at: &mut usize| -> Result<u32, String> {
        let v = info.get(*at..*at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or("truncated mod.info")?;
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

/// `<id>.mod` as the server's installer writes it: id, title (empty), install path, map
/// names, a marker, then `modmeta.info` as is.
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

/// Unpacks the downloaded `workshop` folder of mod `id` into `mods_dir` (Content/Mods).
/// Matches `ShooterGameServer`'s own `-automanagedmods`: unpacks `WindowsNoEditor` (the
/// Linux server binary only references `WindowsNoEditor`; `LinuxNoEditor` material shader
/// maps crash `LinkerLoad` on Linux dedicated servers).
pub fn unpack(workshop: &Path, mods_dir: &Path, id: u64) -> Result<usize, String> {
    let src = ["WindowsNoEditor", "LinuxNoEditor"].iter().map(|d| workshop.join(d)).find(|p| p.join("mod.info").exists()).ok_or("the download has no mod.info")?;
    let e = |e: std::io::Error| e.to_string();
    let staging = mods_dir.join(format!(".{id}.unpacking"));
    let _ = std::fs::remove_dir_all(&staging);
    let mut files = 0;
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
                Some(plain) => (rel.join(plain), decompress_z(&data).map_err(|m| format!("{}: {m}", path.display()))?),
                None => (path, data),
            };
            let to = staging.join(&path);
            std::fs::create_dir_all(to.parent().unwrap()).map_err(e)?;
            std::fs::write(to, data).map_err(e)?;
            files += 1;
        }
    }
    let info = std::fs::read(src.join("mod.info")).map_err(e)?;
    let meta = std::fs::read(src.join("modmeta.info")).ok();
    let dot_mod = mod_file(id, &info, meta.as_deref())?;
    let dest = mods_dir.join(id.to_string());
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&staging, &dest).map_err(e)?;
    let tmp = mods_dir.join(format!(".{id}.mod.tmp"));
    std::fs::write(&tmp, dot_mod).map_err(e)?;
    std::fs::rename(&tmp, mods_dir.join(format!("{id}.mod"))).map_err(e)?;
    Ok(files)
}

/// Downloads any missing Workshop mods in `ids` with SteamCMD (app 346110) and unpacks
/// them into `ShooterGame/Content/Mods/<id>/` + atomic `<id>.mod`, while maps keep running.
pub async fn ensure_installed(c: &crate::config::Config, ids: &[u64]) -> Result<(), String> {
    let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
    std::fs::create_dir_all(&mods_dir).map_err(|e| e.to_string())?;
    let missing: Vec<u64> = ids.iter().copied().filter(|id| !mods_dir.join(format!("{id}.mod")).exists()).collect();
    if missing.is_empty() {
        return Ok(());
    }
    if missing.iter().any(|id| id.to_string() == crate::config::DINO_BOOKS_MOD_ID) {
        return Err("Dino Books is not on the Workshop: copy ark-render/tools/mod/spell-book/dist into Content/Mods".into());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| c.ark_dir.clone());
    let workshop_root = home.join("Steam/steamapps/workshop/content/346110");
    let mut args: Vec<String> = vec!["+login".into(), "anonymous".into()];
    for &id in &missing {
        args.push("+workshop_download_item".into());
        args.push("346110".into());
        args.push(id.to_string());
    }
    args.push("+quit".into());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::server::job_log(format!("downloading Workshop mod(s) {} via SteamCMD", missing.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")));
    crate::server::run_logged(&c.steamcmd, &arg_refs, None).await?;
    for id in missing {
        let src = workshop_root.join(id.to_string());
        let dst = mods_dir.clone();
        let files = tokio::task::spawn_blocking(move || unpack(&src, &dst, id))
            .await
            .map_err(|e| e.to_string())??;
        crate::server::job_log(format!("unpacked mod {id} ({files} files); running maps will mount it now"));
    }
    Ok(())
}

/// Writes `live-mods.txt` atomically for `map` (one Workshop ID per line, load order).
pub fn write_live_mods(c: &crate::config::Config, map: &str, ids: &[String]) -> Result<(), String> {
    let path = c.live_mods_file(map);
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let mut body = ids.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    let tmp = path.with_extension("txt.tmp");
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_same_mod_file_as_the_servers_installer() {
        // Awesome SpyGlass (1404697612): the layout of the .mod the server's
        // -automanagedmods wrote (VPS, 2026-12-05), read off its bytes; `ark mods unpack`
        // compares a whole install against the real file.
        let mut info = vec![];
        fstring(&mut info, "AwesomeSpyglass");
        info.extend_from_slice(&1u32.to_le_bytes());
        fstring(&mut info, "AwesomeSpyglass");
        info.extend_from_slice(&[0x30, 0x7c, 0x47, 0x96, 0x1c, 0x1e, 0xd8, 0x08]);
        let meta = b"\x05\x00\x00\x00\x08\x00\x00\x00ModType\x00".to_vec();
        let mut expected = vec![0x0c, 0xfc, 0xb9, 0x53, 0, 0, 0, 0, 0, 0, 0, 0, 0x2d, 0, 0, 0];
        expected.extend_from_slice(b"../../../ShooterGame/Content/Mods/1404697612\0");
        expected.extend_from_slice(&[1, 0, 0, 0, 0x10, 0, 0, 0]);
        expected.extend_from_slice(b"AwesomeSpyglass\0");
        expected.extend_from_slice(&[0x33, 0xff, 0x22, 0xff, 0x02, 0, 0, 0, 0x01]);
        expected.extend_from_slice(&meta);
        assert_eq!(mod_file(1404697612, &info, Some(&meta)).unwrap(), expected);
    }

    #[test]
    fn reads_a_chunked_z_file() {
        use std::io::Write;
        let plain: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let mut z = Z_SIGNATURE.to_le_bytes().to_vec();
        z.extend_from_slice(&131072u64.to_le_bytes());
        let chunks: Vec<Vec<u8>> = plain
            .chunks(131072)
            .map(|c| {
                let mut e = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
                e.write_all(c).unwrap();
                e.finish().unwrap()
            })
            .collect();
        z.extend_from_slice(&(chunks.iter().map(Vec::len).sum::<usize>() as u64).to_le_bytes());
        z.extend_from_slice(&(plain.len() as u64).to_le_bytes());
        for (c, p) in chunks.iter().zip(plain.chunks(131072)) {
            z.extend_from_slice(&(c.len() as u64).to_le_bytes());
            z.extend_from_slice(&(p.len() as u64).to_le_bytes());
        }
        for c in &chunks {
            z.extend_from_slice(c);
        }
        assert_eq!(decompress_z(&z).unwrap(), plain);
    }
}
