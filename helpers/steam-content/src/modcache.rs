//! Mod version identity and the persistent content-addressed mod cache (Stage 59).
//!
//! A server advertises each required mod as `MOD<n>_s = "<id>:<hash>"` in its
//! A2S_RULES, where the hash is the workshop mod's GUID (the `GUID` pair in its
//! `.mod` descriptor / `modmeta.info`) — the same identity ASE compares at join
//! (`FModInfo::GUID`, see the payload's `modsync/modinfo.rs`). Joining therefore
//! never has to guess whether the copy on disk is the right version: compare
//! GUIDs, fetch only on a mismatch.
//!
//! The cache is the downloaded pair keyed by that GUID:
//! `<root>/<id>/<GUID>/<id>/…` plus `<id>.mod`, descriptor last, written by
//! rename from a staging folder so a half-copied pair is never "ready". It
//! survives game-folder moves and reinstalls, so a mod fetched once (SteamCMD,
//! Steam, CDN, or copied from another install) is reused with zero network
//! bytes on every later join; only a changed GUID fetches, once, and is then
//! cached under its own GUID.

use std::path::{Path, PathBuf};

/// One mod a server requires: Workshop id plus its advertised GUID hash
/// (empty when the advertisement carried none, e.g. a live-added mod id).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct AdvertisedMod {
    pub id: u64,
    pub hash: String,
}

impl AdvertisedMod {
    pub fn new(id: u64, hash: &str) -> Self {
        Self { id, hash: hash.trim().to_ascii_uppercase() }
    }

    /// No advertised GUID: presence on disk is the only check (legacy path).
    pub fn bare(id: u64) -> Self {
        Self { id, hash: String::new() }
    }
}

/// Does on-disk GUID `got` satisfy the advertised `want`? An empty `want`
/// (no hash advertised) accepts whatever complete copy is present; otherwise
/// the GUIDs must match (case-insensitive — servers print upper-case hex).
pub fn version_ok(want: &str, got: Option<&str>) -> bool {
    want.is_empty() || got.is_some_and(|g| g.eq_ignore_ascii_case(want))
}

fn valid_guid(s: &str) -> Option<String> {
    let s = s.trim();
    (s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_uppercase())
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
    }
    fn fstring(&mut self) -> Option<String> {
        let len = self.u32()? as i32;
        if len >= 0 {
            let s = self.take(len as usize)?;
            Some(String::from_utf8_lossy(s.strip_suffix(&[0]).unwrap_or(s)).into_owned())
        } else {
            let s = self.take(len.unsigned_abs() as usize * 2)?;
            let w: Vec<u16> = s.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Some(String::from_utf16_lossy(w.strip_suffix(&[0]).unwrap_or(&w)))
        }
    }
}

/// Marker before the `.mod` key/value metadata (bytes 33 ff 22 ff).
const META_MAGIC: u32 = 0xff22_ff33;

/// The `GUID` pair of a `<id>.mod` descriptor, upper-case hex. `None` when the
/// descriptor is unreadable or carries no valid GUID (such a copy cannot be
/// version-checked, so callers treat it as "unknown version").
pub fn dot_mod_guid(bytes: &[u8]) -> Option<String> {
    let mut r = Reader { b: bytes, at: 0 };
    r.take(8)?;
    r.fstring()?;
    r.fstring()?;
    let maps = r.u32()?;
    if maps > 1024 {
        return None;
    }
    for _ in 0..maps {
        r.fstring()?;
    }
    if r.u32()? != META_MAGIC {
        return None;
    }
    r.u32()?;
    r.take(1)?;
    let pairs = r.u32()?;
    if pairs > 1024 {
        return None;
    }
    let mut guid = None;
    for _ in 0..pairs {
        let (k, v) = (r.fstring()?, r.fstring()?);
        if k == "GUID" {
            guid = valid_guid(&v);
        }
    }
    guid
}

/// The `GUID` pair of a `modmeta.info` (`u32` pair count followed by `FString` key/value pairs,
/// matching real ARK `modmeta.info` files; also falls back to bare pairs without a count prefix).
pub fn modmeta_guid(bytes: &[u8]) -> Option<String> {
    let scan_pairs = |start: usize, limit: usize| -> Option<String> {
        let mut r = Reader { b: bytes, at: start };
        let mut count = 0usize;
        while r.at < r.b.len() && count < limit {
            let (k, v) = (r.fstring()?, r.fstring()?);
            if k == "GUID" {
                return valid_guid(&v);
            }
            count += 1;
        }
        None
    };
    if bytes.len() >= 4 {
        let pairs = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if pairs > 0 && pairs <= 1024 {
            if let Some(g) = scan_pairs(4, pairs) {
                return Some(g);
            }
        }
    }
    scan_pairs(0, 1024)
}

/// GUID of the game-folder pair in `mods_dir` (`<id>.mod`), if readable.
pub fn mods_dir_guid(mods_dir: &Path, id: u64) -> Option<String> {
    dot_mod_guid(&std::fs::read(mods_dir.join(format!("{id}.mod"))).ok()?)
}

/// GUID of a downloaded workshop tree (SteamCMD or Steam content folder):
/// `modmeta.info` under the first editor folder that carries one.
pub fn workshop_tree_guid(tree: &Path) -> Option<String> {
    ["WindowsNoEditor", "LinuxNoEditor"].iter().find_map(|sub| {
        modmeta_guid(&std::fs::read(tree.join(sub).join("modmeta.info")).ok()?)
    })
}

/// GUID of one item's SteamCMD tree under a SteamCMD folder.
pub fn steamcmd_tree_guid(dir: &Path, id: u64) -> Option<String> {
    workshop_tree_guid(&crate::steamcmd::content_dir(dir, id))
}

/// Persistent cache root: `OPENARK_MOD_CACHE_DIR`, else
/// `%LOCALAPPDATA%\OpenARK\mod-cache`, else a temp folder (mirrors
/// [`crate::steamcmd::steamcmd_dir`]).
pub fn mod_cache_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("OPENARK_MOD_CACHE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("OpenARK").join("mod-cache");
    }
    std::env::temp_dir().join("openark-mod-cache")
}

/// Folder holding one cached version pair: `<root>/<id>/<GUID>/`.
pub fn cache_pair_dir(root: &Path, id: u64, guid: &str) -> PathBuf {
    root.join(id.to_string()).join(guid)
}

/// A cached pair is usable only complete: descriptor plus `mod.info` tree —
/// the same pair test as a game-folder install.
pub fn cache_pair_ready(root: &Path, id: u64, guid: &str) -> bool {
    if guid.is_empty() {
        return false;
    }
    let pair = cache_pair_dir(root, id, guid);
    pair.join(format!("{id}.mod")).is_file() && pair.join(id.to_string()).join("mod.info").is_file()
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((s, d)) = stack.pop() {
        for entry in std::fs::read_dir(&s)?.flatten() {
            let (from, to) = (entry.path(), d.join(entry.file_name()));
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                std::fs::create_dir_all(&to)?;
                stack.push((from, to));
            } else {
                std::fs::copy(&from, &to)?;
            }
        }
    }
    Ok(())
}

/// Copy the complete game-folder pair for `id` from `mods_dir` into the cache
/// under its own GUID (staging folder + rename, descriptor inside last, so an
/// interrupted copy is never mistaken for ready). Already-cached is a no-op.
/// Returns true when the pair is cached afterwards.
pub fn store_cache_pair(mods_dir: &Path, id: u64, root: &Path) -> bool {
    let Some(guid) = mods_dir_guid(mods_dir, id) else { return false };
    if cache_pair_ready(root, id, &guid) {
        return true;
    }
    let tree = mods_dir.join(id.to_string());
    let descriptor = mods_dir.join(format!("{id}.mod"));
    if !tree.join("mod.info").is_file() || !descriptor.is_file() {
        return false;
    }
    let per_id = root.join(id.to_string());
    let staging = per_id.join(format!(".{id}.copying"));
    let dest = cache_pair_dir(root, id, &guid);
    let _ = std::fs::remove_dir_all(&staging);
    let copied = copy_tree(&tree, &staging.join(id.to_string()))
        .and_then(|_| std::fs::copy(&descriptor, staging.join(format!("{id}.mod"))).map(|_| ()))
        .and_then(|_| {
            let _ = std::fs::remove_dir_all(&dest);
            std::fs::rename(&staging, &dest)
        });
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        return false;
    }
    cache_pair_ready(root, id, &guid)
}

/// Install the cached pair for (`id`, `guid`) into `mods_dir` (staging +
/// rename, descriptor written last like every other install path). Pure local
/// file copy — no network. Returns true when the pair landed complete.
pub fn install_cache_pair(root: &Path, id: u64, guid: &str, mods_dir: &Path) -> bool {
    if !cache_pair_ready(root, id, guid) {
        return false;
    }
    let pair = cache_pair_dir(root, id, guid);
    let staging = mods_dir.join(format!(".{id}.copying"));
    let dest_tree = mods_dir.join(id.to_string());
    let dest_desc = mods_dir.join(format!("{id}.mod"));
    if std::fs::create_dir_all(mods_dir).is_err() {
        return false;
    }
    let _ = std::fs::remove_dir_all(&staging);
    let copied = copy_tree(&pair.join(id.to_string()), &staging.join(id.to_string()))
        .and_then(|_| {
            let _ = std::fs::remove_dir_all(&dest_tree);
            std::fs::rename(staging.join(id.to_string()), &dest_tree)
        })
        .and_then(|_| std::fs::write(mods_dir.join(format!(".{id}.mod.tmp")), std::fs::read(pair.join(format!("{id}.mod"))).unwrap_or_default()))
        .and_then(|_| std::fs::rename(mods_dir.join(format!(".{id}.mod.tmp")), &dest_desc));
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        return false;
    }
    let _ = std::fs::remove_dir_all(&staging);
    dest_desc.is_file() && dest_tree.join("mod.info").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Content/Mods/1428596566.mod` (Auto Engrams!) from a real install.
    const GUID: &str = "3B9811E442673A835CFFB4ABA96D186D";

    fn fstring(b: &mut Vec<u8>, s: &str) {
        b.extend(((s.len() + 1) as u32).to_le_bytes());
        b.extend(s.as_bytes());
        b.push(0);
    }

    fn dot_mod(id: u64, guid: &str) -> Vec<u8> {
        let mut b = id.to_le_bytes().to_vec();
        fstring(&mut b, "Some Mod");
        fstring(&mut b, &format!("../../../ShooterGame/Content/Mods/{id}"));
        b.extend(1u32.to_le_bytes());
        fstring(&mut b, "SomeMod");
        b.extend(META_MAGIC.to_le_bytes());
        b.extend(2u32.to_le_bytes());
        b.push(1);
        b.extend(2u32.to_le_bytes());
        fstring(&mut b, "Version");
        fstring(&mut b, "2");
        fstring(&mut b, "GUID");
        fstring(&mut b, guid);
        b
    }

    fn modmeta(guid: &str) -> Vec<u8> {
        let mut b = Vec::new();
        fstring(&mut b, "ModType");
        fstring(&mut b, "1");
        fstring(&mut b, "GUID");
        fstring(&mut b, guid);
        b
    }

    #[test]
    fn reads_guid_from_descriptor_and_modmeta() {
        assert_eq!(dot_mod_guid(&dot_mod(1428596566, GUID)).as_deref(), Some(GUID));
        assert_eq!(dot_mod_guid(&dot_mod(7, "3b9811e442673a835cffb4aba96d186d")).as_deref(), Some(GUID));
        assert_eq!(dot_mod_guid(&dot_mod(7, "nothex")), None);
        assert_eq!(dot_mod_guid(&[1, 2, 3]), None);
        assert_eq!(modmeta_guid(&modmeta(GUID)).as_deref(), Some(GUID));
        // Real ARK modmeta.info begins with a u32 pair count before the FString pairs.
        let mut counted = 2u32.to_le_bytes().to_vec();
        counted.extend_from_slice(&modmeta(GUID));
        assert_eq!(modmeta_guid(&counted).as_deref(), Some(GUID));
        assert_eq!(modmeta_guid(&modmeta("nope")), None);
        assert_eq!(modmeta_guid(b""), None);
    }

    #[test]
    fn version_ok_accepts_unknown_want_and_requires_guid_match_otherwise() {
        assert!(version_ok("", None));
        assert!(version_ok("", Some(GUID)));
        assert!(version_ok(GUID, Some(GUID)));
        assert!(version_ok(&GUID.to_lowercase(), Some(GUID)));
        assert!(!version_ok(GUID, Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")));
        assert!(!version_ok(GUID, None), "a known hash with no readable GUID must refetch");
    }

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("openark-modcache-{tag}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn write_pair(mods_dir: &Path, id: u64) {
        std::fs::create_dir_all(mods_dir.join(id.to_string()).join("Sub")).unwrap();
        std::fs::write(mods_dir.join(id.to_string()).join("mod.info"), b"info").unwrap();
        std::fs::write(mods_dir.join(id.to_string()).join("Sub").join("a.uasset"), b"\x01\x02").unwrap();
        std::fs::write(mods_dir.join(format!("{id}.mod")), dot_mod(id, GUID)).unwrap();
    }

    #[test]
    fn store_then_install_round_trips_without_the_original() {
        let root = temp_root("roundtrip");
        let src = root.join("game1");
        let dst = root.join("game2");
        let cache = root.join("cache");
        write_pair(&src, 1428596566);
        assert!(store_cache_pair(&src, 1428596566, &cache));
        assert!(cache_pair_ready(&cache, 1428596566, GUID));
        assert!(!cache_pair_ready(&cache, 1428596566, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
        // Second "install" (another game folder) comes only from the cache.
        assert!(install_cache_pair(&cache, 1428596566, GUID, &dst));
        assert_eq!(mods_dir_guid(&dst, 1428596566).as_deref(), Some(GUID));
        assert!(dst.join("1428596566").join("Sub").join("a.uasset").is_file());
        assert!(!install_cache_pair(&cache, 1428596566, "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB", &dst));
        // Storing again is a no-op success; an unguided pair never caches.
        assert!(store_cache_pair(&src, 1428596566, &cache));
        let bare = root.join("game3");
        std::fs::create_dir_all(bare.join("7")).unwrap();
        std::fs::write(bare.join("7").join("mod.info"), b"i").unwrap();
        std::fs::write(bare.join("7.mod"), b"junk").unwrap();
        assert!(!store_cache_pair(&bare, 7, &cache));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn workshop_tree_guid_reads_modmeta_under_either_editor_folder() {
        let root = temp_root("tree");
        let tree = root.join("731604991");
        std::fs::create_dir_all(tree.join("LinuxNoEditor")).unwrap();
        std::fs::write(tree.join("LinuxNoEditor").join("modmeta.info"), modmeta("E3E2E41644CFFFCC8E42AA8B8D748948")).unwrap();
        assert_eq!(workshop_tree_guid(&tree).as_deref(), Some("E3E2E41644CFFFCC8E42AA8B8D748948"));
        assert_eq!(workshop_tree_guid(&root.join("absent")), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
