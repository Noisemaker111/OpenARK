//! Offline install of Steam Workshop items into a game folder's
//! `ShooterGame/Content/Mods` — the exact layout ARK's own `FSteamWorkshop`
//! produces on its Main Menu and the payload's modsync produces in-game:
//! `<id>/` unpacked (`.z` chunks decoded, `.uncompressed_size` sidecars dropped)
//! plus a final `<id>.mod` descriptor written last.
//!
//! The mod descriptor bytes follow ASE's Workshop `.mod` format: id, empty title,
//! the relative install path, the map names from `mod.info`, the four-byte marker
//! `33 FF 22 FF`, then a final byte or `modmeta.info`. The payload crate
//! (`ark-render/src/modsync.rs::mod_file`) builds the same bytes; this copy exists
//! because the installer cannot link the payload, and both must agree byte for
//! byte, which the round-trip test pins down via the reader below.
//!
//! Sources, in order:
//! 1. already-unpacked mods in another install (full ARK or Tiny): copy, never trust
//!    a half-copied tree — verified by the `<id>/<id>.mod` pair existing;
//! 2. a downloaded-but-unpacked Steam Workshop tree: unpack here;
//! 3. anonymous SteamCMD (`crate::steamcmd`, Path B): one batched
//!    `steamcmd +login anonymous +workshop_download_item 346110 ...` run fetches
//!    every missing mod with no Steam login at all — the path that works for
//!    Tiny players who never downloaded ARK (Steam skips their Workshop
//!    downloads while the app is uninstalled);
//! 4. Steam's cached item manifest + the public SteamPipe CDN: decrypt and unpack
//!    without Steam's client ever scheduling the download.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use steam_content::{Manifest, ManifestFile, SteamRoot, WorkshopItem, WORKSHOP_DEPOT_ID};

const Z_SIGNATURE: u64 = 0x9E2A_83C1;
const UNCOMPRESSED_SUFFIX: &str = ".uncompressed_size";

/// One item to install, after every source has been consulted.
#[derive(Debug, Clone)]
pub struct Plan {
    pub id: u64,
    pub gid: u64,
    /// Advertised GUID hash the joined server requires (empty when unknown).
    pub hash: String,
    pub title: String,
    /// Steam-published download size (0 when unknown).
    pub download_bytes: u64,
    pub source: PlanSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanSource {
    /// Unpacked tree already in `path` (a full install or another Tiny folder).
    CopyFrom(PathBuf),
    /// Steam downloaded tree in `path`, not yet unpacked into a game folder.
    UnpackSteam(PathBuf),
    /// Fetch anonymously via SteamCMD into the SteamCMD folder in `path`
    /// (the tree may not exist yet; one batch run serves every such plan).
    SteamCmd(PathBuf),
    /// Steam cached the item manifest in depotcache; fetch chunks from the CDN.
    SteamPipe,
    /// No way to fetch yet (reported to the player as the Steam step needed).
    Pending(String),
}

/// Everything known about one subscribed item, for status reporting.
#[derive(Debug, Clone)]
pub struct ModStatus {
    pub id: u64,
    pub title: String,
    pub gid: u64,
    /// Steam-published download size (0 when unknown).
    pub download_bytes: u64,
    pub outdated: bool,
    pub downloaded: bool,
    pub installed_in_steam: bool,
    pub installed_locally: bool,
    pub local_bytes: u64,
    pub remote_bytes: u64,
    pub pending_reason: Option<String>,
}

fn dir_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(path);
            } else if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Bytes of the game-folder mod pair (`<id>/` tree + `<id>.mod`), 0 when absent.
pub fn local_mod_bytes(mods_dir: &Path, id: u64) -> u64 {
    let tree = mods_dir.join(id.to_string());
    let descriptor = mods_dir.join(format!("{id}.mod"));
    if !descriptor.is_file() || !tree.join("mod.info").is_file() {
        return 0;
    }
    dir_size(&tree) + std::fs::metadata(&descriptor).map(|m| m.len()).unwrap_or(0)
}

/// A mod counts as installed only when the unpacked tree *and* its descriptor exist.
pub fn local_mod_installed(mods_dir: &Path, id: u64) -> bool {
    local_mod_bytes(mods_dir, id) > 0
}

/// Title from `<mod>.mod` (FString after the eight-byte id), empty when unreadable.
fn read_descriptor_title(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else { return String::new() };
    let Some(len) = bytes.get(8..12).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])) else {
        return String::new();
    };
    let (s, len) = match len {
        1..=1024 => match bytes.get(12..12 + len as usize) {
            Some(b) => (String::from_utf8_lossy(b).into_owned(), len as usize),
            None => return String::new(),
        },
        -512..=-1 => {
            let u16s: Vec<u16> = bytes
                .get(12..12 + (-len * 2) as usize)
                .map(|b| b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
                .unwrap_or_default();
            (String::from_utf16_lossy(&u16s), (-len * 2) as usize)
        }
        _ => return String::new(),
    };
    let _ = len;
    s.chars().filter(|c| !c.is_control()).take(128).collect()
}

/// Mod title from its unpacked `mod.info` (first FString), empty when unreadable.
fn read_info_title(path: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(1040).read_to_end(&mut bytes);
    }
    let Some(len) = bytes.get(..4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])) else {
        return String::new();
    };
    let s = match len {
        1..=1024 => match bytes.get(4..4 + len as usize) {
            Some(b) => String::from_utf8_lossy(b).into_owned(),
            None => return String::new(),
        },
        -512..=-1 => {
            let u16s: Vec<u16> = bytes
                .get(4..4 + (-len * 2) as usize)
                .map(|b| b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
                .unwrap_or_default();
            String::from_utf16_lossy(&u16s)
        }
        _ => return String::new(),
    };
    s.chars().filter(|c| !c.is_control()).take(128).collect()
}

/// Path A (full ARK installed): copy every complete Workshop mod
/// (`<id>/` tree + `<id>.mod`, timestamps kept, descriptor copied last) from the
/// full install into Tiny, so the mods survive the optional full-game uninstall.
/// Incomplete mods (tree or descriptor alone) are skipped, and a mod Tiny already
/// has is kept. Returns the number of mods copied. Exposed as
/// `crate::workshop::copy_mods_to_tiny` beside the walkthrough's settings copy.
pub fn copy_mods_to_tiny(game_dir: &Path, tiny: &Path) -> Result<usize, String> {
    let src_mods = game_dir.join("ShooterGame/Content/Mods");
    if !src_mods.is_dir() {
        return Ok(0);
    }
    let dst_mods = tiny.join("ShooterGame/Content/Mods");
    if same_dir(&src_mods, &dst_mods) {
        return Ok(0);
    }
    let _ = crate::builtin_mods::ensure_installed(&dst_mods);
    let err = |e: std::io::Error| format!("Could not copy your mods: {e}");
    let mut copied = 0usize;
    for entry in std::fs::read_dir(&src_mods).map_err(err)?.flatten() {
        let desc = entry.path();
        if desc.extension().and_then(|v| v.to_str()) != Some("mod") {
            continue;
        }
        let Some(id) = desc.file_stem().and_then(|v| v.to_str()).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let tree = src_mods.join(id.to_string());
        if !tree.join("mod.info").is_file() || local_mod_installed(&dst_mods, id) {
            continue;
        }
        copy_tree_keep_times(&tree, &dst_mods.join(id.to_string())).map_err(err)?;
        // Descriptor lands last, like every other mod install path.
        copy_file_keep_time(&desc, &dst_mods.join(format!("{id}.mod"))).map_err(err)?;
        copied += 1;
    }
    Ok(copied)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn copy_file_keep_time(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    if let Ok(mtime) = std::fs::metadata(src).and_then(|m| m.modified()) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(dst) {
            let _ = f.set_modified(mtime);
        }
    }
    Ok(())
}

fn copy_tree_keep_times(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        std::fs::create_dir_all(dst.join(&rel))?;
        for entry in std::fs::read_dir(src.join(&rel))?.flatten() {
            let rel_path = rel.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                stack.push(rel_path);
            } else {
                copy_file_keep_time(&entry.path(), &dst.join(&rel_path))?;
            }
        }
    }
    Ok(())
}

/// Copy one already-unpacked mod tree + descriptor into `mods_dir` (staged, then swapped).
fn copy_unpacked(src_dir: &Path, src_mods: &Path, mods_dir: &Path, id: u64) -> Result<u64, String> {
    let err = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(mods_dir).map_err(err)?;
    let staging = mods_dir.join(format!(".{id}.copying"));
    let _ = std::fs::remove_dir_all(&staging);
    let desc = src_mods.join(format!("{id}.mod"));
    let bytes = std::fs::read(&desc).map_err(|e| format!("{}: {e}", desc.display()))?;
    copy_tree(&src_dir, &staging)?;
    let dest = mods_dir.join(id.to_string());
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| format!("remove {}: {e}", dest.display()))?;
    }
    std::fs::rename(&staging, &dest).map_err(|e| format!("rename {} -> {}: {e}", staging.display(), dest.display()))?;
    // Descriptor lands last, like every other path here.
    let dest_desc = mods_dir.join(format!("{id}.mod"));
    let tmp = mods_dir.join(format!(".{id}.mod.tmp"));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    let _ = std::fs::remove_file(&dest_desc);
    std::fs::rename(&tmp, &dest_desc).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), dest_desc.display())
    })?;
    Ok(local_mod_bytes(mods_dir, id))
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let dst_dir = dst.join(&rel);
        std::fs::create_dir_all(&dst_dir).map_err(|e| format!("create {}: {e}", dst_dir.display()))?;
        let rd = std::fs::read_dir(src.join(&rel)).map_err(|e| format!("read {}: {e}", src.join(&rel).display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("read {}: {e}", src.join(&rel).display()))?;
            let path = rel.join(entry.file_name());
            let is_dir = entry.file_type().map_err(|e| format!("stat {}: {e}", entry.path().display()))?.is_dir();
            if is_dir {
                stack.push(path);
            } else {
                let to = dst.join(&path);
                std::fs::copy(entry.path(), &to)
                    .map_err(|e| format!("copy {} -> {}: {e}", entry.path().display(), to.display()))?;
            }
        }
    }
    Ok(())
}

/// FString writer matching ASE's format (i32 byte length, NUL-terminated when non-empty).
fn fstring(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.extend_from_slice(&0i32.to_le_bytes());
    } else {
        out.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }
}

/// Map names from `mod.info`: name FString, count, then that many FStrings.
pub fn mod_info_maps(info: &[u8]) -> Result<Vec<String>, String> {
    fn read_u32(info: &[u8], at: &mut usize) -> Result<u32, String> {
        let bytes = info.get(*at..*at + 4).ok_or_else(|| "truncated mod.info".to_string())?;
        *at += 4;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
    fn read_str(info: &[u8], at: &mut usize) -> Result<String, String> {
        let n = read_u32(info, at)? as usize;
        let raw = info
            .get(*at..*at + n)
            .ok_or_else(|| "truncated mod.info".to_string())?;
        *at += n;
        Ok(String::from_utf8_lossy(raw.strip_suffix(&[0]).unwrap_or(raw)).into_owned())
    }
    let mut at = 0usize;
    let _name = read_str(info, &mut at)?;
    let n = read_u32(info, &mut at)?;
    (0..n).map(|_| read_str(info, &mut at)).collect()
}

/// Build `<id>.mod`, byte-for-byte like ASE's Workshop installer (and the payload's
/// `modsync::mod_file`): id, empty title, relative install path, map names, marker
/// `33 FF 22 FF 02 00 00 00`, then optional `modmeta.info`.
pub fn descriptor(id: u64, info: &[u8], meta: Option<&[u8]>) -> Result<Vec<u8>, String> {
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

/// Decompress an ARK `.z` chunked-zlib file (byte-compatible with the payload's
/// `modsync::decompress_z` and the panel's `decompress_z`).
pub fn decompress_z(data: &[u8]) -> Result<Vec<u8>, String> {
    let u64_at = |o: usize| {
        data.get(o..o + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            .ok_or_else(|| "truncated .z header".to_string())
    };
    if u64_at(0)? != Z_SIGNATURE {
        return Err("not an ARK .z file".into());
    }
    let total = u64_at(24)? as usize;
    let mut chunks = Vec::new();
    let (mut at, mut sum) = (32usize, 0usize);
    while sum < total {
        let c = u64_at(at)? as usize;
        let u = u64_at(at + 8)? as usize;
        if u == 0 {
            return Err("empty .z chunk".into());
        }
        chunks.push(c);
        sum += u;
        at += 16;
    }
    let mut out = Vec::with_capacity(total);
    for c in chunks {
        let src = data
            .get(at..at + c)
            .ok_or_else(|| "truncated .z chunk".to_string())?;
        let decoded = miniz_oxide::inflate::decompress_to_vec_zlib(src).map_err(|e| format!("zlib: {e:?}"))?;
        out.extend_from_slice(&decoded);
        at += c;
    }
    if out.len() != total {
        return Err(format!(".z unpacked to {} bytes, header says {total}", out.len()));
    }
    Ok(out)
}

/// Unpack a Steam Workshop tree (`<id>/WindowsNoEditor|LinuxNoEditor`) into
/// `mods_dir/<id>/`, writing `<id>.mod` last. `.z` files are decoded in memory;
/// `.uncompressed_size` sidecars are dropped. Returns files written.
pub fn unpack_tree(src: &Path, mods_dir: &Path, id: u64) -> Result<usize, String> {
    let err = |e: std::io::Error| e.to_string();
    let src = ["WindowsNoEditor", "LinuxNoEditor"]
        .iter()
        .map(|d| src.join(d))
        .find(|p| p.join("mod.info").is_file())
        .ok_or_else(|| "the download has no mod.info".to_string())?;
    std::fs::create_dir_all(mods_dir).map_err(err)?;
    let staging = mods_dir.join(format!(".{id}.unpacking"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(err)?;
    let mut files = 0usize;
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for entry in std::fs::read_dir(src.join(&rel)).map_err(err)? {
            let entry = entry.map_err(err)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = rel.join(&name);
            if entry.file_type().map_err(err)?.is_dir() {
                stack.push(path);
                continue;
            }
            if name.ends_with(UNCOMPRESSED_SUFFIX) {
                continue;
            }
            let raw = std::fs::read(entry.path()).map_err(err)?;
            let (path, data) = match name.strip_suffix(".z") {
                Some(plain) => (
                    rel.join(plain),
                    decompress_z(&raw).map_err(|m| format!("{}: {m}", path.display()))?,
                ),
                None => (path, raw),
            };
            let to = staging.join(&path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(err)?;
            }
            std::fs::write(&to, data).map_err(err)?;
            files += 1;
        }
    }
    let info = match std::fs::read(src.join("mod.info")) {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e.to_string());
        }
    };
    let meta = std::fs::read(src.join("modmeta.info")).ok();
    let dot_mod = match descriptor(id, &info, meta.as_deref()) {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    let dest = mods_dir.join(id.to_string());
    if dest.exists() {
        if let Err(e) = std::fs::remove_dir_all(&dest) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e.to_string());
        }
    }
    if let Err(e) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e.to_string());
    }
    let dot_mod_path = mods_dir.join(format!("{id}.mod"));
    let tmp = mods_dir.join(format!(".{id}.mod.tmp"));
    std::fs::write(&tmp, dot_mod).map_err(err)?;
    let _ = std::fs::remove_file(&dot_mod_path);
    std::fs::rename(&tmp, &dot_mod_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok(files)
}

/// Depot-relative path of a mod file inside its manifest
/// (`WindowsNoEditor/...` or `LinuxNoEditor/...`).
fn mod_rel(name: &str) -> Option<PathBuf> {
    let norm = name.replace('\\', "/");
    let rest = norm
        .strip_prefix("WindowsNoEditor/")
        .or_else(|| norm.strip_prefix("LinuxNoEditor/"))?;
    if rest.is_empty() || rest.split('/').any(|p| p == ".." || p.contains(':')) {
        return None;
    }
    Some(PathBuf::from(rest))
}

/// Download one SteamPipe mod manifest from the CDN into `mods_dir`, then unpack
/// it like a Steam-downloaded tree. Progress goes to the callback in bytes.
pub fn install_from_cdn(
    cdn: &steam_content::Cdn,
    steam: &SteamRoot,
    mods_dir: &Path,
    id: u64,
    gid: u64,
    on_progress: &dyn Fn(u64),
) -> Result<u64, String> {
    let key = steam
        .depot_key(WORKSHOP_DEPOT_ID)
        .map_err(|e| format!("Steam hasn't unlocked ARK's mods on this PC ({e})."))?;
    let bytes = steam
        .cached_workshop_manifest(WORKSHOP_DEPOT_ID, gid)
        .map_err(|e| {
            format!(
                "Steam hasn't cached mod {id}'s file list ({e}). Start ARK's download in Steam \
                 (steam://install/346110) until it begins, then run `OpenARK.exe mods install` again."
            )
        })?;
    let manifest = Manifest::parse(&bytes, Some(&key)).map_err(|e| format!("mod {id}: unreadable file list ({e})"))?;
    if manifest.depot_id != WORKSHOP_DEPOT_ID || manifest.gid != gid {
        return Err(format!("mod {id}: file list doesn't match"));
    }
    let staging = mods_dir.join(format!(".{id}.cdn"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let mut done = 0u64;
    let result = (|| {
        for file in manifest.files.iter().filter(|f: &&ManifestFile| !f.is_dir()) {
            let Some(rel) = mod_rel(&file.name) else { continue };
            let dest = staging.join(&rel);
            cdn.download_file(WORKSHOP_DEPOT_ID, &key, file, &dest, 4)
                .map_err(|e| format!("mod {id}: download failed ({e})"))?;
            done = done.saturating_add(file.size);
            on_progress(done);
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let src_root = staging.clone();
    let unpacked = unpack_tree(&src_root, mods_dir, id);
    let _ = std::fs::remove_dir_all(&staging);
    unpacked.map(|_| local_mod_bytes(mods_dir, id))
}

/// Choose where each wanted item comes from. `copies` are other installs'
/// `Content/Mods` folders (full ARK first, then Tiny before this run).
/// `include_subscribed` adds every subscribed item (the `mods install`
/// behaviour); a join passes false so it only fetches the joined server's
/// mods, at the versions the server advertises (Stage 59). A copy counts as
/// present only when its descriptor GUID matches the advertised hash (an
/// empty hash keeps the presence-only rule); the persistent mod cache is
/// consulted before any download, so a version fetched once is never
/// fetched again. `cache_root` is that cache (`modcache::mod_cache_root()` in
/// real use; a temp dir in tests, which never read the player's own cache).
pub fn plan(
    steam: &SteamRoot,
    target_mods: &Path,
    copies: &[PathBuf],
    sizes: &BTreeMap<u64, (String, u64)>,
    server_mods: &[steam_content::modcache::AdvertisedMod],
    include_subscribed: bool,
    cache_root: &Path,
) -> Vec<Plan> {
    let items = if include_subscribed {
        steam.workshop_items(steam_content::ASE_APP_ID).unwrap_or_default()
    } else {
        Vec::new()
    };
    // Subscribed items (when asked) plus the joined server's required mods (a friend
    // need not subscribe; gid 0 = unknown manifest, which only the CDN source needs).
    let mut wanted: Vec<(u64, u64, String)> = items.iter().map(|i| (i.id, i.current_gid(), String::new())).collect();
    for m in server_mods {
        match wanted.iter_mut().find(|(id, _, _)| *id == m.id) {
            Some(w) => {
                if !m.hash.is_empty() {
                    w.2 = m.hash.clone();
                }
            }
            None => wanted.push((m.id, 0, m.hash.clone())),
        }
    }
    wanted
        .into_iter()
        // Built-in mods are written by `ensure_installed`; Steam has none of them.
        .filter(|(id, _, _)| !crate::builtin_mods::is_builtin(*id))
        .map(|(id, gid, hash)| {
            let (title, download_bytes) = sizes.get(&id).cloned().unwrap_or_default();
            let ready_at = |dir: &Path| {
                local_mod_installed(dir, id)
                    && steam_content::modcache::version_ok(&hash, steam_content::modcache::mods_dir_guid(dir, id).as_deref())
            };
            let source = if ready_at(target_mods) {
                PlanSource::CopyFrom(target_mods.to_path_buf())
            } else if let Some(src) = copies.iter().find(|c| ready_at(c)) {
                PlanSource::CopyFrom(src.clone())
            } else if steam_content::modcache::cache_pair_ready(cache_root, id, &hash) {
                PlanSource::CopyFrom(steam_content::modcache::cache_pair_dir(cache_root, id, &hash))
            } else if let Some(dir) = steam
                .workshop_content_dir(steam_content::ASE_APP_ID, id)
                .filter(|d| steam_content::modcache::version_ok(&hash, steam_content::modcache::workshop_tree_guid(d).as_deref()))
            {
                PlanSource::UnpackSteam(dir)
            } else {
                // Path B: anonymous SteamCMD needs no subscription, no cached
                // manifest and no depot key, so it precedes the CDN source and
                // leaves nothing pending for subscribed items.
                PlanSource::SteamCmd(crate::steamcmd::steamcmd_dir())
            };
            Plan { id, gid, hash, title, download_bytes, source }
        })
        .collect()
}

/// Full status rows: subscribed items merged with local installs and Steam sizes.
pub fn statuses(
    steam: &SteamRoot,
    target_mods: &Path,
    _steam_dir: Option<&Path>,
    sizes: &BTreeMap<u64, (String, u64)>,
) -> Vec<ModStatus> {
    let items = steam.workshop_items(steam_content::ASE_APP_ID).unwrap_or_default();
    let mut seen: Vec<u64> = items.iter().map(|i| i.id).collect();
    let mut ids: Vec<u64> = Vec::new();
    for item in &items {
        ids.push(item.id);
    }
    if let Ok(rd) = std::fs::read_dir(target_mods) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".mod").and_then(|s| s.parse::<u64>().ok()) else { continue };
            if !seen.contains(&id) {
                seen.push(id);
                ids.push(id);
            }
        }
    }
    ids.sort();
    let by_id: BTreeMap<u64, &WorkshopItem> = items.iter().map(|i| (i.id, i)).collect();
    ids.iter()
        .map(|&id| {
            let item = by_id.get(&id).copied();
            let (title, download_bytes) = sizes.get(&id).cloned().unwrap_or_default();
            let local_bytes = local_mod_bytes(target_mods, id);
            let title = if !title.is_empty() {
                title
            } else if local_bytes > 0 {
                // `.mod` descriptors carry an empty title; the name lives in mod.info.
                let t = read_info_title(&target_mods.join(id.to_string()).join("mod.info"));
                let t = if t.is_empty() { read_descriptor_title(&target_mods.join(format!("{id}.mod"))) } else { t };
                if t.is_empty() { format!("Workshop item {id}") } else { t }
            } else {
                format!("Workshop item {id}")
            };
            let installed_in_steam = item.map(|i| i.downloaded()).unwrap_or(false);
            // Anonymous SteamCMD (Path B) can fetch any subscribed item, so a
            // mod Steam never downloaded is no longer pending: it downloads
            // on `mods install` / Join with no login and no ARK install.
            let pending_reason = None;
            let _ = &item;
            ModStatus {
                id,
                title,
                gid: item.map(|i| i.current_gid()).unwrap_or(0),
                download_bytes,
                outdated: item.map(|i| i.outdated()).unwrap_or(false),
                downloaded: installed_in_steam,
                installed_in_steam,
                installed_locally: local_bytes > 0,
                local_bytes,
                remote_bytes: if installed_in_steam { item.map(|i| i.installed_size).unwrap_or(0) } else { 0 },
                pending_reason,
            }
        })
        .collect()
}

/// Seed the persistent mod cache from a landed pair (best-effort: a mod
/// without a readable GUID simply is not cached and keeps the old rules).
fn seed_cache(target_mods: &Path, id: u64) {
    let _ = steam_content::modcache::store_cache_pair(target_mods, id, &steam_content::modcache::mod_cache_root());
}

/// Install one mod from its plan source. Returns the installed local size.
/// Every landed pair is seeded into the persistent mod cache, so the next
/// folder or version decides from cache before any network.
pub fn install_one(
    plan: &Plan,
    steam: &SteamRoot,
    target_mods: &Path,
    on_progress: &dyn Fn(u64),
) -> Result<u64, String> {
    let result = match &plan.source {
        PlanSource::CopyFrom(dir) => {
            if dir == target_mods {
                Ok(local_mod_bytes(target_mods, plan.id))
            } else {
                let src_dir = dir.join(plan.id.to_string());
                copy_unpacked(&src_dir, dir, target_mods, plan.id)
            }
        }
        PlanSource::UnpackSteam(dir) => unpack_tree(dir, target_mods, plan.id).map(|_| local_mod_bytes(target_mods, plan.id)),
        PlanSource::SteamCmd(dir) => {
            let wanted = [(plan.id, plan.hash.clone())];
            let trees = crate::steamcmd::download_batch_versions(dir, &wanted, &|_| {}).map_err(|e| format!("mod {}: {e}", plan.id))?;
            match trees.get(&plan.id) {
                Some(tree) => unpack_tree(tree, target_mods, plan.id).map(|_| local_mod_bytes(target_mods, plan.id)),
                None => Err(format!("SteamCMD did not download mod {} (no Success line).", plan.id)),
            }
        }
        PlanSource::SteamPipe => {
            let cdn = steam_content::Cdn::discover().map_err(|e| format!("Steam's download servers are unreachable ({e})."))?;
            install_from_cdn(&cdn, steam, target_mods, plan.id, plan.gid, on_progress)
        }
        PlanSource::Pending(reason) => Err(reason.clone()),
    };
    if result.is_ok() {
        seed_cache(target_mods, plan.id);
    }
    result
}

/// Result of one `install_missing` run, shared by `mods install` and GUI Join.
#[derive(Debug, Default)]
pub struct InstallOutcome {
    /// (id, installed local bytes, source label)
    pub installed: Vec<(u64, u64, String)>,
    pub already_installed: Vec<u64>,
    /// (id, reason)
    pub pending: Vec<(u64, String)>,
    /// (id, error)
    pub errors: Vec<(u64, String)>,
    /// Bytes the SteamPipe path reported downloading (SteamCMD reports per-mod
    /// completion instead; its published sizes ride in the outcome rows).
    pub downloaded_bytes: u64,
}

pub fn source_label(source: &PlanSource) -> String {
    match source {
        PlanSource::CopyFrom(_) => "copied from the other install".into(),
        PlanSource::UnpackSteam(_) => "unpacked from Steam's download".into(),
        PlanSource::SteamCmd(_) => "downloaded anonymously from Steam Workshop".into(),
        PlanSource::SteamPipe => "downloaded from Steam".into(),
        PlanSource::Pending(_) => "pending".into(),
    }
}

/// Install every subscribed mod that is missing from `target_mods`: copy /
/// unpack / CDN per mod, and one batched anonymous SteamCMD run for all
/// Path B mods first (one `Success.` line of progress per mod via `on_event`).
pub fn install_missing(
    steam: &SteamRoot,
    target_mods: &Path,
    copies: &[PathBuf],
    sizes: &BTreeMap<u64, (String, u64)>,
    server_mods: &[steam_content::modcache::AdvertisedMod],
    include_subscribed: bool,
    on_event: &dyn Fn(String),
) -> InstallOutcome {
    let mut out = InstallOutcome::default();
    if server_mods.iter().any(|m| crate::builtin_mods::is_builtin(m.id)) {
        match crate::builtin_mods::ensure_installed(target_mods) {
            Ok(_) => out.already_installed.push(crate::builtin_mods::DINO_BOOKS_MOD_ID),
            Err(e) => out.errors.push((crate::builtin_mods::DINO_BOOKS_MOD_ID, e)),
        }
    }
    let plans = plan(steam, target_mods, copies, sizes, server_mods, include_subscribed, &steam_content::modcache::mod_cache_root());
    // Path B batch: a single SteamCMD process for every missing anonymous mod.
    let mut batch_error: Option<String> = None;
    let mut batch_trees: BTreeMap<u64, PathBuf> = BTreeMap::new();
    let steamcmd_plans: Vec<&Plan> = plans.iter().filter(|p| matches!(p.source, PlanSource::SteamCmd(_))).collect();
    if !steamcmd_plans.is_empty() {
        let dir = match &steamcmd_plans[0].source {
            PlanSource::SteamCmd(d) => d.clone(),
            _ => unreachable!(),
        };
        let ids: Vec<u64> = steamcmd_plans.iter().map(|p| p.id).collect();
        let wanted: Vec<(u64, String)> = steamcmd_plans.iter().map(|p| (p.id, p.hash.clone())).collect();
        let total: u64 = steamcmd_plans.iter().map(|p| p.download_bytes).sum();
        on_event(format!(
            "Downloading {} mod{} anonymously from Steam Workshop{}...",
            ids.len(),
            if ids.len() == 1 { "" } else { "s" },
            if total > 0 { format!(" ({:.1} MB)", total as f64 / 1_000_000.0) } else { String::new() }
        ));
        let done = std::sync::atomic::AtomicUsize::new(0);
        match crate::steamcmd::download_batch_versions(&dir, &wanted, &|id| {
            let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            on_event(format!("downloaded mod {id} ({n}/{})", ids.len()));
        }) {
            Ok(trees) => batch_trees = trees,
            Err(e) => batch_error = Some(e),
        }
    }
    for plan in &plans {
        match &plan.source {
            PlanSource::Pending(reason) => out.pending.push((plan.id, reason.clone())),
            PlanSource::CopyFrom(dir) if dir == target_mods => {
                // Already the right version here; seed the cache once so a
                // later folder move or reinstall reuses it with no network.
                seed_cache(target_mods, plan.id);
                out.already_installed.push(plan.id)
            }
            PlanSource::SteamCmd(dir) => {
                let label = source_label(&plan.source);
                match batch_trees.get(&plan.id) {
                    Some(tree) => match unpack_tree(tree, target_mods, plan.id) {
                        Ok(_) => {
                            seed_cache(target_mods, plan.id);
                            out.installed.push((plan.id, local_mod_bytes(target_mods, plan.id), label))
                        }
                        Err(e) => out.errors.push((plan.id, e)),
                    },
                    None => {
                        let _ = dir;
                        let reason = batch_error
                            .clone()
                            .unwrap_or_else(|| format!("SteamCMD did not download mod {} (no Success line).", plan.id));
                        out.errors.push((plan.id, reason));
                    }
                }
            }
            source => {
                let label = source_label(source);
                let expected = if plan.download_bytes > 0 {
                    format!(" ({:.1} MB)", plan.download_bytes as f64 / 1_000_000.0)
                } else {
                    String::new()
                };
                on_event(format!("Installing mod {} {}{}...", plan.id, plan.title, expected));
                let last = std::sync::atomic::AtomicU64::new(0);
                let result = install_one(plan, steam, target_mods, &|done: u64| {
                    last.store(done, std::sync::atomic::Ordering::Relaxed);
                });
                out.downloaded_bytes = out.downloaded_bytes.saturating_add(last.load(std::sync::atomic::Ordering::Relaxed));
                match result {
                    Ok(bytes) => out.installed.push((plan.id, bytes, label)),
                    Err(e) => out.errors.push((plan.id, e)),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    include!("workshop_install_tests.rs");
}

