//! Case-insensitive UE4/ARK virtual filesystem (`/Game/...`, `/Game/Mods/...`) and binary
//! metadata codecs for `<id>.mod`, `mod.info`, and `modmeta.info`.
//!
//! Layout truth (verified against real ASE Workshop mods and `modsync/modinfo.rs`):
//! - `mod.info`: `FString` folder name, `u32` map count, then `map_count` `FString` map names.
//! - `modmeta.info`: `u32` pair count followed by `pair_count` `(FString key, FString value)`
//!   pairs (or bare k/v pairs without a count prefix in legacy uploads).
//! - `<id>.mod`: `u64` mod id, `FString` display name, `FString` install path
//!   (`../../../ShooterGame/Content/Mods/<id>`), `u32` map count + map `FString`s,
//!   magic `0xFF22_FF33` (`33 ff 22 ff`), `u32` format version (`2`), `u8` has_meta (`0` or `1`),
//!   followed by the `modmeta.info` payload when `has_meta != 0`.

use std::collections::HashMap;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ue_archive::{ArkStr, Reader, Writer};

/// Magic marker separating the `<id>.mod` header from its key/value metadata (`33 ff 22 ff`).
pub const DOT_MOD_META_MAGIC: u32 = 0xFF22_FF33;

/// Maximum map or metadata pair count accepted from untrusted mod headers.
const MAX_MOD_HEADER_ITEMS: usize = 4096;

/// Identity ASE compares on client join (`FModInfo` in `FSteamWorkshop::ConvertIdToModInfo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModIdentity {
    pub id: u64,
    pub version: u8,
    pub guid: [u32; 4],
    pub mod_type: i32,
}

impl ModIdentity {
    /// 32-character uppercase hex GUID (`EGuidFormats::Digits`).
    pub fn guid_hex(&self) -> String {
        format_guid_hex(self.guid)
    }
}

/// Parses a 32-hex-digit UE4 `FGuid` (`EGuidFormats::Digits`: A, B, C, D) into `[u32; 4]`.
pub fn parse_guid_hex(s: &str) -> Option<[u32; 4]> {
    let s = s.trim();
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut g = [0u32; 4];
    for (i, part) in g.iter_mut().enumerate() {
        *part = u32::from_str_radix(&s[i * 8..i * 8 + 8], 16).ok()?;
    }
    Some(g)
}

/// Formats `[u32; 4]` as 32 uppercase hex digits.
pub fn format_guid_hex(g: [u32; 4]) -> String {
    format!("{:08X}{:08X}{:08X}{:08X}", g[0], g[1], g[2], g[3])
}

/// Parsed `mod.info` binary file from a Workshop mod root directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModInfo {
    pub folder_name: ArkStr,
    pub maps: Vec<ArkStr>,
    pub trailing: Vec<u8>,
}

impl ModInfo {
    pub fn folder_name_str(&self) -> String {
        self.folder_name.to_string_lossy()
    }

    pub fn map_names(&self) -> Vec<String> {
        self.maps.iter().map(ArkStr::to_string_lossy).collect()
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let mut r = Reader::new(bytes);
        let folder_name = r.string().map_err(|e| format!("mod.info folder name: {e}"))?;
        let map_count = r.count().map_err(|e| format!("mod.info map count: {e}"))?;
        if map_count > MAX_MOD_HEADER_ITEMS {
            return Err(format!("mod.info map count {map_count} exceeds limit"));
        }
        let mut maps = Vec::with_capacity(map_count);
        for i in 0..map_count {
            maps.push(r.string().map_err(|e| format!("mod.info map[{i}]: {e}"))?);
        }
        let trailing = bytes[r.pos()..].to_vec();
        Ok(Self { folder_name, maps, trailing })
    }

    pub fn write(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.string(&self.folder_name);
        w.count(self.maps.len());
        for m in &self.maps {
            w.string(m);
        }
        w.bytes(&self.trailing);
        w.into_vec()
    }
}

/// Parsed `modmeta.info` key/value table (also embedded at the end of `<id>.mod`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModMeta {
    /// True when serialized with a leading `u32` pair count (standard ARK format).
    pub count_prefixed: bool,
    pub entries: Vec<(ArkStr, ArkStr)>,
    pub trailing: Vec<u8>,
}

impl ModMeta {
    pub fn new(entries: Vec<(ArkStr, ArkStr)>) -> Self {
        Self { count_prefixed: true, entries, trailing: Vec::new() }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if let Some(meta) = Self::try_parse_counted(bytes) {
            return Ok(meta);
        }
        Self::parse_bare(bytes)
    }

    fn try_parse_counted(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let count = r.count().ok()?;
        if count > MAX_MOD_HEADER_ITEMS {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let k = r.string().ok()?;
            let v = r.string().ok()?;
            entries.push((k, v));
        }
        let trailing = bytes[r.pos()..].to_vec();
        Some(Self { count_prefixed: true, entries, trailing })
    }

    fn parse_bare(bytes: &[u8]) -> Result<Self, String> {
        let mut r = Reader::new(bytes);
        let mut entries = Vec::new();
        while r.remaining() > 0 && entries.len() < MAX_MOD_HEADER_ITEMS {
            let k = r.string().map_err(|e| format!("modmeta.info key: {e}"))?;
            let v = r.string().map_err(|e| format!("modmeta.info value: {e}"))?;
            entries.push((k, v));
        }
        let trailing = bytes[r.pos()..].to_vec();
        Ok(Self { count_prefixed: false, entries, trailing })
    }

    pub fn write(&self) -> Vec<u8> {
        let mut w = Writer::default();
        if self.count_prefixed {
            w.count(self.entries.len());
        }
        for (k, v) in &self.entries {
            w.string(k);
            w.string(v);
        }
        w.bytes(&self.trailing);
        w.into_vec()
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.to_string_lossy())
    }

    pub fn guid_hex(&self) -> Option<String> {
        self.get("GUID").and_then(|s| parse_guid_hex(&s).map(format_guid_hex))
    }

    pub fn guid_u32x4(&self) -> Option<[u32; 4]> {
        self.get("GUID").and_then(|s| parse_guid_hex(&s))
    }

    pub fn version(&self) -> u8 {
        self.get("Version").and_then(|s| s.trim().parse().ok()).unwrap_or(0)
    }

    pub fn mod_type(&self) -> i32 {
        self.get("ModType").and_then(|s| s.trim().parse().ok()).unwrap_or(0)
    }

    pub fn primal_game_data(&self) -> Option<String> {
        self.get("PrimalGameData").filter(|s| !s.trim().is_empty())
    }

    pub fn game_mod_base_asset(&self) -> Option<String> {
        self.get("GameModBaseAsset").filter(|s| !s.trim().is_empty())
    }
}

/// Parsed `<id>.mod` binary descriptor from `ShooterGame/Content/Mods/<id>.mod`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DotMod {
    pub mod_id: u64,
    pub name: ArkStr,
    pub install_path: ArkStr,
    pub maps: Vec<ArkStr>,
    pub magic: u32,
    pub format_version: u32,
    pub has_meta: u8,
    pub meta: Option<ModMeta>,
    pub trailing: Vec<u8>,
}

impl DotMod {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let mut r = Reader::new(bytes);
        let mod_id = r.u64().map_err(|e| format!(".mod id: {e}"))?;
        let name = r.string().map_err(|e| format!(".mod name: {e}"))?;
        let install_path = r.string().map_err(|e| format!(".mod install_path: {e}"))?;
        let map_count = r.count().map_err(|e| format!(".mod map count: {e}"))?;
        if map_count > MAX_MOD_HEADER_ITEMS {
            return Err(format!(".mod map count {map_count} exceeds limit"));
        }
        let mut maps = Vec::with_capacity(map_count);
        for i in 0..map_count {
            maps.push(r.string().map_err(|e| format!(".mod map[{i}]: {e}"))?);
        }
        let magic = r.u32().map_err(|e| format!(".mod magic: {e}"))?;
        if magic != DOT_MOD_META_MAGIC {
            return Err(format!(".mod bad magic {magic:#010x} (expected {DOT_MOD_META_MAGIC:#010x})"));
        }
        let format_version = r.u32().map_err(|e| format!(".mod format version: {e}"))?;
        let has_meta = r.u8().map_err(|e| format!(".mod has_meta: {e}"))?;
        let (meta, trailing) = if has_meta != 0 {
            let m = ModMeta::parse(&bytes[r.pos()..])?;
            (Some(m), Vec::new())
        } else {
            (None, bytes[r.pos()..].to_vec())
        };
        Ok(Self { mod_id, name, install_path, maps, magic, format_version, has_meta, meta, trailing })
    }

    pub fn write(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u64(self.mod_id);
        w.string(&self.name);
        w.string(&self.install_path);
        w.count(self.maps.len());
        for m in &self.maps {
            w.string(m);
        }
        w.u32(self.magic);
        w.u32(self.format_version);
        w.u8(self.has_meta);
        if self.has_meta != 0
            && let Some(meta) = &self.meta
        {
            w.bytes(&meta.write());
        }
        w.bytes(&self.trailing);
        w.into_vec()
    }

    /// Builds a `<id>.mod` matching ARK's Workshop installer byte-for-byte.
    pub fn from_parts(mod_id: u64, title: &str, maps: &[String], meta: Option<ModMeta>) -> Self {
        let has_meta = u8::from(meta.is_some());
        Self {
            mod_id,
            name: ArkStr::new(title),
            install_path: ArkStr::new(&format!("../../../ShooterGame/Content/Mods/{mod_id}")),
            maps: maps.iter().map(|s| ArkStr::new(s)).collect(),
            magic: DOT_MOD_META_MAGIC,
            format_version: 2,
            has_meta,
            meta,
            trailing: Vec::new(),
        }
    }

    /// Extracts the `ModIdentity` ASE compares on join (`None` if GUID is absent/invalid).
    pub fn identity(&self) -> Option<ModIdentity> {
        let meta = self.meta.as_ref()?;
        let guid = meta.guid_u32x4()?;
        Some(ModIdentity {
            id: self.mod_id,
            version: meta.version(),
            guid,
            mod_type: meta.mod_type(),
        })
    }

    /// Extracts the mod's `PrimalGameData` virtual path if declared in metadata.
    pub fn primal_game_data_path(&self) -> Option<String> {
        self.meta.as_ref().and_then(ModMeta::primal_game_data)
    }

    /// Infers the mod's `/Game/Mods/<FolderName>` alias from `PrimalGameData` or map names.
    pub fn inferred_folder_name(&self) -> Option<String> {
        if let Some(pgd) = self.primal_game_data_path()
            && let Some(folder) = extract_mod_folder_from_vpath(&pgd)
        {
            return Some(folder.to_string());
        }
        self.maps.first().map(ArkStr::to_string_lossy).filter(|s| !s.is_empty())
    }
}

/// Extracts `<Folder>` from `/Game/Mods/<Folder>/...`.
pub fn extract_mod_folder_from_vpath(vpath: &str) -> Option<&str> {
    let norm = vpath.trim().trim_start_matches('/');
    let mut parts = norm.split('/');
    let p0 = parts.next()?;
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    if p0.eq_ignore_ascii_case("Game") && p1.eq_ignore_ascii_case("Mods") && !p2.is_empty() {
        Some(p2)
    } else {
        None
    }
}

/// Normalizes a UE4 virtual path to canonical lowercase lookup form:
/// - `\` -> `/`
/// - collapses duplicate `/`
/// - ensures leading `/`
/// - preserves filename/extension (call [`strip_object_suffix`] first for class paths).
pub fn normalize_virtual_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 1);
    out.push('/');
    let mut prev_slash = true;
    for ch in path.trim().chars() {
        let c = if ch == '\\' { '/' } else { ch.to_ascii_lowercase() };
        if c == '/' {
            if !prev_slash {
                out.push('/');
                prev_slash = true;
            }
        } else {
            out.push(c);
            prev_slash = false;
        }
    }
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

/// Strips a UE4 object suffix (`.ObjectName` or `.ClassName_C`) from a virtual path while leaving
/// real file extensions (`.uasset`, `.umap`, `.info`, `.mod`, `.uexp`, `.ubulk`) intact.
pub fn strip_object_suffix(path: &str) -> &str {
    let trimmed = path.trim();
    let last_slash = trimmed.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let file_part = &trimmed[last_slash..];
    if let Some(dot) = file_part.rfind('.') {
        let ext = &file_part[dot + 1..];
        let known_file_ext = matches!(
            ext.to_ascii_lowercase().as_str(),
            "uasset" | "umap" | "uexp" | "ubulk" | "info" | "mod" | "ini" | "txt" | "json" | "bin"
        );
        if !known_file_ext {
            return &trimmed[..last_slash + dot];
        }
    }
    trimmed
}

/// Converts a package path or object path to its extensionless normalized package path
/// (e.g. `/Game/Mods/SPlus/PGD.PGD_C` or `/Game/Mods/SPlus/PGD.uasset` -> `/game/mods/splus/pgd`).
pub fn normalize_package_path(path: &str) -> String {
    let stripped = strip_object_suffix(path);
    let mut norm = normalize_virtual_path(stripped);
    for ext in [".uasset", ".umap"] {
        if let Some(prefix) = norm.strip_suffix(ext) {
            norm = prefix.to_string();
            break;
        }
    }
    norm
}

/// Backing storage for a mounted VFS entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VfsSource {
    Disk(PathBuf),
    Memory(Arc<[u8]>),
}

/// Which layer owns a VFS entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VfsLayer {
    BaseContent,
    SeekFreeContent,
    Mod { mod_id: u64, priority: usize, folder_name: Option<String> },
}

impl VfsLayer {
    /// Lower rank = higher priority. Mods in `-ActiveMods` order (0, 1, 2, ...) win over BaseContent.
    pub fn rank(&self) -> (u8, usize) {
        match self {
            VfsLayer::Mod { priority, .. } => (0, *priority),
            VfsLayer::BaseContent => (1, 0),
            VfsLayer::SeekFreeContent => (2, 0),
        }
    }
}

/// One resolved file entry inside [`VirtualFs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VfsEntry {
    pub virtual_path: String,
    pub layer: VfsLayer,
    pub source: VfsSource,
    pub size_bytes: u64,
}

impl VfsEntry {
    pub fn read_bytes(&self) -> Result<Vec<u8>, String> {
        match &self.source {
            VfsSource::Disk(p) => std::fs::read(p).map_err(|e| format!("{}: {e}", p.display())),
            VfsSource::Memory(b) => Ok(b.to_vec()),
        }
    }
}

/// Metadata recorded for each active mod mounted into [`VirtualFs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountedMod {
    pub mod_id: u64,
    pub priority: usize,
    pub folder_name: Option<String>,
    pub identity: Option<ModIdentity>,
    pub dot_mod: Option<DotMod>,
    pub mod_info: Option<ModInfo>,
    pub mod_meta: Option<ModMeta>,
    pub primal_game_data: Option<String>,
    pub file_count: usize,
    pub root_dir: Option<PathBuf>,
}

/// Summary statistics for a [`VirtualFs`] instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VfsStats {
    pub total_entries: usize,
    pub base_entries: usize,
    pub mod_entries: usize,
    pub mounted_mods: usize,
    pub shadowed_paths: usize,
    pub estimated_heap_bytes: usize,
}

/// Case-insensitive UE4/ARK virtual filesystem spanning base `Content` and ordered `-ActiveMods`.
#[derive(Clone, Debug, Default)]
pub struct VirtualFs {
    /// Lowercased normalized virtual path -> winning highest-priority entry.
    entries: HashMap<String, VfsEntry>,
    /// Lowercased extensionless package path -> lowercased full virtual path (for `.uasset`/`.umap`).
    packages: HashMap<String, String>,
    /// Lowercased path -> lower-priority entries shadowed by the active entry.
    shadowed: HashMap<String, Vec<VfsEntry>>,
    /// Mounted mods in exact `-ActiveMods` order.
    mods: Vec<MountedMod>,
}

impl VirtualFs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mounted_mods(&self) -> &[MountedMod] {
        &self.mods
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Inserts one file under `virtual_path`, respecting layer precedence (earlier `-ActiveMods` >
    /// later `-ActiveMods` > `BaseContent` > `SeekFreeContent`).
    pub fn insert(&mut self, virtual_path: &str, layer: VfsLayer, source: VfsSource, size_bytes: u64) {
        let key = normalize_virtual_path(virtual_path);
        let entry = VfsEntry {
            virtual_path: canonical_virtual_display(virtual_path),
            layer,
            source,
            size_bytes,
        };
        let is_pkg = key.ends_with(".uasset") || key.ends_with(".umap");
        let pkg_key = is_pkg.then(|| normalize_package_path(&key));

        match self.entries.get(&key) {
            Some(existing) if existing.layer.rank() <= entry.layer.rank() => {
                // Existing entry has higher or equal priority; record new entry as shadowed.
                self.shadowed.entry(key).or_default().push(entry);
            }
            Some(_) => {
                if let Some(old) = self.entries.insert(key.clone(), entry) {
                    self.shadowed.entry(key.clone()).or_default().push(old);
                }
                if let Some(pk) = pkg_key {
                    self.packages.insert(pk, key);
                }
            }
            None => {
                self.entries.insert(key.clone(), entry);
                if let Some(pk) = pkg_key {
                    self.packages.entry(pk).or_insert(key);
                }
            }
        }
    }

    /// Mounts `ShooterGame/Content` (excluding `Mods/` which are mounted explicitly via
    /// `-ActiveMods`) under `/Game/...`.
    pub fn mount_base_dir(&mut self, content_dir: &Path) -> Result<usize, String> {
        if !content_dir.is_dir() {
            return Err(format!("base content dir not found: {}", content_dir.display()));
        }
        let mut count = 0usize;
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            let dir = content_dir.join(&rel);
            let rd = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            for item in rd.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                if rel.as_os_str().is_empty() && name.eq_ignore_ascii_case("Mods") {
                    continue;
                }
                let next_rel = rel.join(&name);
                let full = item.path();
                if let Ok(meta) = item.metadata() {
                    if meta.is_dir() {
                        stack.push(next_rel);
                    } else if meta.is_file() {
                        let vpath = format!("/Game/{}", path_to_slash(&next_rel));
                        self.insert(&vpath, VfsLayer::BaseContent, VfsSource::Disk(full), meta.len());
                        count += 1;
                    }
                }
            }
        }
        Ok(count)
    }

    /// Mounts `ShooterGame/SeekFreeContent` under `/Game/...` at lower precedence than `Content`.
    pub fn mount_seek_free_dir(&mut self, seek_free_dir: &Path) -> Result<usize, String> {
        if !seek_free_dir.is_dir() {
            return Err(format!("SeekFreeContent dir not found: {}", seek_free_dir.display()));
        }
        let mut count = 0usize;
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            let dir = seek_free_dir.join(&rel);
            let rd = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            for item in rd.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                let next_rel = rel.join(&name);
                let full = item.path();
                if let Ok(meta) = item.metadata() {
                    if meta.is_dir() {
                        stack.push(next_rel);
                    } else if meta.is_file() {
                        let vpath = format!("/Game/{}", path_to_slash(&next_rel));
                        self.insert(&vpath, VfsLayer::SeekFreeContent, VfsSource::Disk(full), meta.len());
                        count += 1;
                    }
                }
            }
        }
        Ok(count)
    }

    /// Mounts ordered `-ActiveMods` from a standard `ShooterGame/Content/Mods` directory
    /// containing `<id>.mod` and `<id>/...`.
    pub fn mount_mods_dir(&mut self, mods_dir: &Path, active_mods: &[u64]) -> Result<Vec<MountedMod>, String> {
        let mut mounted = Vec::with_capacity(active_mods.len());
        for &mod_id in active_mods {
            let mod_dir = mods_dir.join(mod_id.to_string());
            let dot_mod_path = mods_dir.join(format!("{mod_id}.mod"));
            let m = self.mount_single_mod_dir(mod_id, &mod_dir, dot_mod_path.is_file().then_some(dot_mod_path.as_path()))?;
            mounted.push(m);
        }
        Ok(mounted)
    }

    /// Mounts one mod directory (either `<mods>/<id>` or a mod-cache directory `<root>/<id>/<GUID>/<id>`).
    pub fn mount_single_mod_dir(
        &mut self,
        mod_id: u64,
        mod_dir: &Path,
        dot_mod_path: Option<&Path>,
    ) -> Result<MountedMod, String> {
        if !mod_dir.is_dir() {
            return Err(format!("mod {mod_id} directory not found: {}", mod_dir.display()));
        }
        let dot_mod = match dot_mod_path {
            Some(p) if p.is_file() => {
                let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
                Some(DotMod::parse(&bytes)?)
            }
            _ => None,
        };
        let info_path = mod_dir.join("mod.info");
        let mod_info = if info_path.is_file() {
            let bytes = std::fs::read(&info_path).map_err(|e| format!("{}: {e}", info_path.display()))?;
            Some(ModInfo::parse(&bytes)?)
        } else {
            None
        };
        let meta_path = mod_dir.join("modmeta.info");
        let mod_meta = if meta_path.is_file() {
            let bytes = std::fs::read(&meta_path).map_err(|e| format!("{}: {e}", meta_path.display()))?;
            Some(ModMeta::parse(&bytes)?)
        } else {
            dot_mod.as_ref().and_then(|d| d.meta.clone())
        };

        let priority = self.mods.len();
        let primal_game_data = dot_mod
            .as_ref()
            .and_then(DotMod::primal_game_data_path)
            .or_else(|| mod_meta.as_ref().and_then(ModMeta::primal_game_data));
        let folder_name = primal_game_data
            .as_deref()
            .and_then(extract_mod_folder_from_vpath)
            .map(String::from)
            .or_else(|| mod_info.as_ref().map(ModInfo::folder_name_str).filter(|s| !s.is_empty()))
            .or_else(|| dot_mod.as_ref().and_then(DotMod::inferred_folder_name));
        let identity = dot_mod.as_ref().and_then(DotMod::identity).or_else(|| {
            let meta = mod_meta.as_ref()?;
            Some(ModIdentity {
                id: mod_id,
                version: meta.version(),
                guid: meta.guid_u32x4()?,
                mod_type: meta.mod_type(),
            })
        });

        let layer = VfsLayer::Mod { mod_id, priority, folder_name: folder_name.clone() };
        let mut file_count = 0usize;
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            let dir = mod_dir.join(&rel);
            let rd = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            for item in rd.flatten() {
                let name = item.file_name().to_string_lossy().into_owned();
                let next_rel = rel.join(&name);
                let full = item.path();
                if let Ok(meta) = item.metadata() {
                    if meta.is_dir() {
                        stack.push(next_rel);
                    } else if meta.is_file() {
                        let rel_slash = path_to_slash(&next_rel);
                        self.mount_mod_file(&rel_slash, &layer, VfsSource::Disk(full), meta.len());
                        file_count += 1;
                    }
                }
            }
        }

        let mounted = MountedMod {
            mod_id,
            priority,
            folder_name,
            identity,
            dot_mod,
            mod_info,
            mod_meta,
            primal_game_data,
            file_count,
            root_dir: Some(mod_dir.to_path_buf()),
        };
        self.mods.push(mounted.clone());
        Ok(mounted)
    }

    /// Mounts an in-memory mod overlay (useful for synthetic fixtures, unit tests, and streamed assets).
    pub fn mount_memory_mod(
        &mut self,
        mod_id: u64,
        dot_mod: Option<DotMod>,
        mod_info: Option<ModInfo>,
        mod_meta: Option<ModMeta>,
        files: Vec<(String, Vec<u8>)>,
    ) -> MountedMod {
        let priority = self.mods.len();
        let merged_meta = mod_meta.or_else(|| dot_mod.as_ref().and_then(|d| d.meta.clone()));
        let primal_game_data = dot_mod
            .as_ref()
            .and_then(DotMod::primal_game_data_path)
            .or_else(|| merged_meta.as_ref().and_then(ModMeta::primal_game_data));
        let folder_name = primal_game_data
            .as_deref()
            .and_then(extract_mod_folder_from_vpath)
            .map(String::from)
            .or_else(|| mod_info.as_ref().map(ModInfo::folder_name_str).filter(|s| !s.is_empty()))
            .or_else(|| dot_mod.as_ref().and_then(DotMod::inferred_folder_name));
        let identity = dot_mod.as_ref().and_then(DotMod::identity).or_else(|| {
            let meta = merged_meta.as_ref()?;
            Some(ModIdentity {
                id: mod_id,
                version: meta.version(),
                guid: meta.guid_u32x4()?,
                mod_type: meta.mod_type(),
            })
        });

        let layer = VfsLayer::Mod { mod_id, priority, folder_name: folder_name.clone() };
        let file_count = files.len();
        for (rel, bytes) in files {
            let rel_slash = rel.replace('\\', "/").trim_start_matches('/').to_string();
            let size = bytes.len() as u64;
            let shared: Arc<[u8]> = Arc::from(bytes);
            self.mount_mod_file(&rel_slash, &layer, VfsSource::Memory(shared), size);
        }

        let mounted = MountedMod {
            mod_id,
            priority,
            folder_name,
            identity,
            dot_mod,
            mod_info,
            mod_meta: merged_meta,
            primal_game_data,
            file_count,
            root_dir: None,
        };
        self.mods.push(mounted.clone());
        mounted
    }

    fn mount_mod_file(&mut self, rel_slash: &str, layer: &VfsLayer, source: VfsSource, size: u64) {
        let (mod_id, folder_name) = match layer {
            VfsLayer::Mod { mod_id, folder_name, .. } => (*mod_id, folder_name.as_deref()),
            _ => return,
        };
        // Always mount under `/Game/Mods/<mod_id>/<rel>`.
        let by_id = format!("/Game/Mods/{mod_id}/{rel_slash}");
        self.insert(&by_id, layer.clone(), source.clone(), size);

        // Also mount under `/Game/Mods/<folder_name>/<rel>` when folder name differs from numeric ID.
        if let Some(folder) = folder_name
            && !folder.eq_ignore_ascii_case(&mod_id.to_string())
        {
            let by_folder = format!("/Game/Mods/{folder}/{rel_slash}");
            self.insert(&by_folder, layer.clone(), source.clone(), size);
        }

        // If the mod ships a base-content override (`PrimalEarth/...`, `ScorchedEarth/...`, `Maps/...`),
        // also shadow `/Game/<rel>`.
        if is_base_override_rel(rel_slash) {
            let override_path = format!("/Game/{rel_slash}");
            self.insert(&override_path, layer.clone(), source, size);
        }
    }

    /// Case-insensitive O(1) resolution of any UE4 virtual path:
    /// accepts `/Game/Foo/Bar.uasset`, `/Game/Foo/Bar`, `/Game/Foo/Bar.Bar_C`, or `\` separators.
    pub fn resolve(&self, virtual_path: &str) -> Option<&VfsEntry> {
        let exact = normalize_virtual_path(virtual_path);
        if let Some(e) = self.entries.get(&exact) {
            return Some(e);
        }
        let pkg = normalize_package_path(virtual_path);
        if let Some(full_key) = self.packages.get(&pkg) {
            return self.entries.get(full_key);
        }
        None
    }

    /// Reads the raw bytes of the file at `virtual_path`.
    pub fn read_bytes(&self, virtual_path: &str) -> Result<Vec<u8>, String> {
        let entry = self
            .resolve(virtual_path)
            .ok_or_else(|| format!("VFS path not found: {virtual_path}"))?;
        entry.read_bytes()
    }

    /// Returns shadowed (lower-priority) entries for a virtual path.
    pub fn shadowed_entries(&self, virtual_path: &str) -> &[VfsEntry] {
        let key = normalize_virtual_path(virtual_path);
        if let Some(v) = self.shadowed.get(&key) {
            return v;
        }
        let pkg = normalize_package_path(virtual_path);
        if let Some(full) = self.packages.get(&pkg)
            && let Some(v) = self.shadowed.get(full)
        {
            return v;
        }
        &[]
    }

    /// Lists all active entries whose normalized path starts with `prefix` (case-insensitive).
    pub fn list_prefix(&self, prefix: &str) -> Vec<&VfsEntry> {
        let norm = normalize_virtual_path(prefix);
        let mut out: Vec<&VfsEntry> = self
            .entries
            .iter()
            .filter(|(k, _)| k.starts_with(&norm))
            .map(|(_, v)| v)
            .collect();
        out.sort_by(|a, b| a.virtual_path.cmp(&b.virtual_path));
        out
    }

    /// Finds the `PrimalGameData` `.uasset` entry for a mounted mod: uses the declared
    /// `PrimalGameData` metadata path first, falling back to scanning `PrimalGameData*.uasset`
    /// in the mod root.
    pub fn find_mod_pgd_entry(&self, m: &MountedMod) -> Option<&VfsEntry> {
        if let Some(pgd_path) = &m.primal_game_data
            && let Some(e) = self.resolve(pgd_path)
        {
            return Some(e);
        }
        let prefix = format!("/game/mods/{}/", m.mod_id);
        let mut candidates: Vec<&VfsEntry> = self
            .entries
            .iter()
            .filter(|(k, _)| {
                if let Some(rest) = k.strip_prefix(&prefix) {
                    !rest.contains('/') && rest.starts_with("primalgamedata") && rest.ends_with(".uasset")
                } else {
                    false
                }
            })
            .map(|(_, v)| v)
            .collect();
        candidates.sort_by(|a, b| a.virtual_path.cmp(&b.virtual_path));
        candidates.into_iter().next()
    }

    pub fn stats(&self) -> VfsStats {
        let mut base_entries = 0usize;
        let mut mod_entries = 0usize;
        for e in self.entries.values() {
            match e.layer {
                VfsLayer::BaseContent | VfsLayer::SeekFreeContent => base_entries += 1,
                VfsLayer::Mod { .. } => mod_entries += 1,
            }
        }
        VfsStats {
            total_entries: self.entries.len(),
            base_entries,
            mod_entries,
            mounted_mods: self.mods.len(),
            shadowed_paths: self.shadowed.len(),
            estimated_heap_bytes: self.estimated_heap_bytes(),
        }
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        let entries = self.entries.capacity() * (size_of::<String>() + size_of::<VfsEntry>() + 8)
            + self
                .entries
                .iter()
                .map(|(k, v)| {
                    let src = match &v.source {
                        VfsSource::Disk(p) => p.as_os_str().len(),
                        VfsSource::Memory(b) => b.len(),
                    };
                    k.capacity() + v.virtual_path.capacity() + src
                })
                .sum::<usize>();
        let packages = self.packages.capacity() * (size_of::<String>() * 2 + 8)
            + self.packages.iter().map(|(k, v)| k.capacity() + v.capacity()).sum::<usize>();
        let shadowed = self.shadowed.capacity() * (size_of::<String>() + size_of::<Vec<VfsEntry>>() + 8);
        entries + packages + shadowed
    }
}

fn canonical_virtual_display(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 1);
    out.push('/');
    let mut prev_slash = true;
    for ch in path.trim().chars() {
        let c = if ch == '\\' { '/' } else { ch };
        if c == '/' {
            if !prev_slash {
                out.push('/');
                prev_slash = true;
            }
        } else {
            out.push(c);
            prev_slash = false;
        }
    }
    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

fn path_to_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn is_base_override_rel(rel_slash: &str) -> bool {
    let first = rel_slash.split('/').next().unwrap_or("");
    matches!(
        first.to_ascii_lowercase().as_str(),
        "primalearth" | "scorchedearth" | "aberration" | "extinction" | "genesis" | "genesis2" | "maps"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real `Content/Mods/1428596566.mod` (Auto Engrams!) captured from ASE install.
    const AUTO_ENGRAMS_HEX: &str = "56a72655000000000e0000004175746f20456e6772616d7321002d0000002e2e2f2e2e2f2e2e2f53686f6f74657247616d652f436f6e74656e742f4d6f64732f3134323835393635363600010000000c0000004175746f456e6772616d730033ff22ff020000000105000000080000004d6f6454797065000200000031001100000047616d654d6f644261736541737365740005000000544f444f000f0000005072696d616c47616d654461746100350000002f47616d652f4d6f64732f4175746f456e6772616d732f5072696d616c47616d65446174615f42505f4175746f456e6772616d73000800000056657273696f6e0002000000320005000000475549440021000000334239383131453434323637334138333543464642344142413936443138364400";

    fn decode_hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn real_dot_mod_parses_and_roundtrips_byte_identically() {
        let raw = decode_hex(AUTO_ENGRAMS_HEX);
        let dm = DotMod::parse(&raw).unwrap();
        assert_eq!(dm.mod_id, 1428596566);
        assert_eq!(dm.name.to_string_lossy(), "Auto Engrams!");
        assert_eq!(dm.maps.len(), 1);
        assert_eq!(dm.maps[0].to_string_lossy(), "AutoEngrams");
        assert_eq!(
            dm.primal_game_data_path().as_deref(),
            Some("/Game/Mods/AutoEngrams/PrimalGameData_BP_AutoEngrams")
        );
        assert_eq!(dm.inferred_folder_name().as_deref(), Some("AutoEngrams"));
        let id = dm.identity().unwrap();
        assert_eq!(id.id, 1428596566);
        assert_eq!(id.version, 2);
        assert_eq!(id.mod_type, 1);
        assert_eq!(id.guid, [0x3B98_11E4, 0x4267_3A83, 0x5CFF_B4AB, 0xA96D_186D]);
        assert_eq!(id.guid_hex(), "3B9811E442673A835CFFB4ABA96D186D");
        assert_eq!(dm.write(), raw, "DotMod round-trip must be byte-identical");
    }

    #[test]
    fn mod_info_and_mod_meta_roundtrip_both_counted_and_bare() {
        let info = ModInfo {
            folder_name: ArkStr::new("StructuresPlusMod"),
            maps: vec![ArkStr::new("StructuresPlusMod")],
            trailing: vec![],
        };
        let bytes = info.write();
        assert_eq!(ModInfo::parse(&bytes).unwrap(), info);

        let meta = ModMeta::new(vec![
            (ArkStr::new("ModType"), ArkStr::new("1")),
            (ArkStr::new("PrimalGameData"), ArkStr::new("/Game/Mods/StructuresPlusMod/PrimalGameData_StructuresPlus")),
            (ArkStr::new("Version"), ArkStr::new("1")),
            (ArkStr::new("GUID"), ArkStr::new("E3E2E41644CFFFCC8E42AA8B8D748948")),
        ]);
        let mb = meta.write();
        let parsed = ModMeta::parse(&mb).unwrap();
        assert_eq!(parsed, meta);
        assert_eq!(parsed.write(), mb);
        assert_eq!(parsed.guid_hex().as_deref(), Some("E3E2E41644CFFFCC8E42AA8B8D748948"));

        // Bare (no leading count) format also round-trips cleanly.
        let bare = ModMeta { count_prefixed: false, entries: meta.entries.clone(), trailing: vec![] };
        let bare_bytes = bare.write();
        let parsed_bare = ModMeta::parse(&bare_bytes).unwrap();
        assert!(!parsed_bare.count_prefixed);
        assert_eq!(parsed_bare.write(), bare_bytes);
    }

    #[test]
    fn vfs_case_insensitive_resolution_and_active_mods_overlay_precedence() {
        let mut vfs = VirtualFs::new();
        vfs.insert(
            "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset",
            VfsLayer::BaseContent,
            VfsSource::Memory(Arc::from(b"base-pgd".as_slice())),
            8,
        );
        vfs.insert(
            "/Game/PrimalEarth/Items/PrimalItem_Torch.uasset",
            VfsLayer::BaseContent,
            VfsSource::Memory(Arc::from(b"base-torch".as_slice())),
            10,
        );

        let meta_splus = ModMeta::new(vec![
            (ArkStr::new("PrimalGameData"), ArkStr::new("/Game/Mods/StructuresPlusMod/PrimalGameData_StructuresPlus")),
            (ArkStr::new("GUID"), ArkStr::new("E3E2E41644CFFFCC8E42AA8B8D748948")),
        ]);
        let dm_splus = DotMod::from_parts(731604991, "Structures Plus", &["StructuresPlusMod".into()], Some(meta_splus));
        vfs.mount_memory_mod(
            731604991,
            Some(dm_splus),
            None,
            None,
            vec![
                ("PrimalGameData_StructuresPlus.uasset".into(), b"splus-pgd".to_vec()),
                ("PrimalEarth/Items/PrimalItem_Torch.uasset".into(), b"splus-torch".to_vec()),
            ],
        );

        let meta_shiny = ModMeta::new(vec![
            (ArkStr::new("PrimalGameData"), ArkStr::new("/Game/Mods/Shiny/PrimalGameDataBP_Shiny")),
            (ArkStr::new("GUID"), ArkStr::new("DD4D7E4644683DC398CD0992E604DC71")),
        ]);
        let dm_shiny = DotMod::from_parts(2016338122, "Shiny! Dinos", &["Shiny".into()], Some(meta_shiny));
        vfs.mount_memory_mod(
            2016338122,
            Some(dm_shiny),
            None,
            None,
            vec![
                ("PrimalGameDataBP_Shiny.uasset".into(), b"shiny-pgd".to_vec()),
                ("PrimalEarth/Items/PrimalItem_Torch.uasset".into(), b"shiny-torch".to_vec()),
            ],
        );

        // Case-insensitive & object-suffix stripping & extensionless lookup.
        assert_eq!(
            vfs.read_bytes("/GAME/Mods/structuresplusmod/PRIMALGAMEDATA_STRUCTURESPLUS.PrimalGameData_StructuresPlus_C").unwrap(),
            b"splus-pgd"
        );
        assert_eq!(vfs.read_bytes("/game/mods/731604991/PrimalGameData_StructuresPlus").unwrap(), b"splus-pgd");
        assert_eq!(vfs.read_bytes("\\Game\\Mods\\SHINY\\PrimalGameDataBP_Shiny.uasset").unwrap(), b"shiny-pgd");

        // Precedence: first mod in -ActiveMods (731604991) wins over second mod (2016338122) and base Content!
        assert_eq!(vfs.read_bytes("/Game/PrimalEarth/Items/PrimalItem_Torch").unwrap(), b"splus-torch");
        let shadows = vfs.shadowed_entries("/Game/PrimalEarth/Items/PrimalItem_Torch");
        assert_eq!(shadows.len(), 2, "base and second mod both recorded as shadowed");

        // Base file untouched by mods still resolves.
        assert_eq!(vfs.read_bytes("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP").unwrap(), b"base-pgd");
    }
}
