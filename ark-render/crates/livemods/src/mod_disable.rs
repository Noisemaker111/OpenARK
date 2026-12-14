//! Zero-restart live Workshop mod removal on the Linux dedicated server: resolves both
//! `/Game/Mods/<mod_id>/` and `/Game/Mods/<mod_folder>/` prefixes from `mod.info` / `modmeta.info`,
//! prunes `UPrimalGameData` & CDOs, destroys non-structure mod singletons, deactivates & destroys
//! mod `APrimalBuff`s, updates `FPackageName::ActiveMods` + Steam `A2S_RULES` + `ARKPAYLOAD_i`,
//! and broadcasts `arkmods mod_disable` to connected DLL clients with 0.00 s disconnect.

use std::path::Path;

/// Control file in the map state directory for direct live mod disable requests (one ID per line).
pub const DISABLE_MODS_TXT: &str = "disable-mods.txt";

/// Sanitizes a single mod folder name extracted from `mod.info`, `modmeta.info`, or wire text.
fn sanitize_folder(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/').trim_matches('\\').trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Reads one UE4 length-prefixed `FString` from `data` starting at `*at`.
/// Supports both positive-length ASCII/UTF-8 and negative-length UTF-16LE FStrings.
fn read_ue_fstring(data: &[u8], at: &mut usize) -> Option<String> {
    let hdr = data.get(*at..*at + 4)?;
    let raw_len = i32::from_le_bytes(hdr.try_into().ok()?);
    *at += 4;
    if raw_len == 0 {
        return Some(String::new());
    }
    if raw_len > 0 {
        let n = usize::try_from(raw_len).ok()?;
        let bytes = data.get(*at..*at + n)?;
        *at += n;
        let stripped = bytes.strip_suffix(&[0]).unwrap_or(bytes);
        Some(String::from_utf8_lossy(stripped).into_owned())
    } else {
        let units = usize::try_from(raw_len.checked_neg()?).ok()?;
        let byte_len = units.checked_mul(2)?;
        let bytes = data.get(*at..*at + byte_len)?;
        *at += byte_len;
        let mut u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        if u16s.last() == Some(&0) {
            u16s.pop();
        }
        Some(String::from_utf16_lossy(&u16s))
    }
}

/// Extracts the cooked mod folder name (first length-prefixed `FString`) from `mod.info`
/// (e.g. `2863707757/mod.info` -> `"ReworkedMinimap"`).
pub fn parse_mod_info_folder(info: &[u8]) -> Option<String> {
    let mut at = 0usize;
    let raw = read_ue_fstring(info, &mut at)?;
    sanitize_folder(&raw)
}

fn push_unique_ci(out: &mut Vec<String>, candidate: String) {
    if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&candidate)) {
        out.push(candidate);
    }
}

/// Extracts any `/Game/Mods/<folder>/` folder names referenced inside `modmeta.info`
/// (both structured UE4 key/value `FString` pairs and raw path strings).
pub fn parse_modmeta_folders(meta: &[u8]) -> Vec<String> {
    let mut out = Vec::new();

    // 1. Structured binary `modmeta.info`: u32 count followed by (key, value) FString pairs.
    if meta.len() >= 4 {
        let count = u32::from_le_bytes([meta[0], meta[1], meta[2], meta[3]]) as usize;
        if count <= 1024 {
            let mut at = 4usize;
            for _ in 0..count {
                let Some(_k) = read_ue_fstring(meta, &mut at) else { break };
                let Some(v) = read_ue_fstring(meta, &mut at) else { break };
                extract_game_mods_folders(&v, &mut out);
            }
        }
    }

    // 2. Fallback ASCII/UTF-8 scan (covers plain-text or partially malformed `modmeta.info`).
    let lossy = String::from_utf8_lossy(meta);
    extract_game_mods_folders(&lossy, &mut out);
    out
}

fn extract_game_mods_folders(text: &str, out: &mut Vec<String>) {
    const NEEDLE: &[u8] = b"/game/mods/";
    let bytes = text.as_bytes();
    if bytes.len() < NEEDLE.len() {
        return;
    }
    let mut i = 0usize;
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            let start = i + NEEDLE.len();
            let mut end = start;
            while end < bytes.len() {
                let b = bytes[end];
                if b == b'/' || b == b'\\' || b == 0 || b == b'\r' || b == b'\n' || b == b' ' || b == b'"' || b == b'\'' {
                    break;
                }
                end += 1;
            }
            if end > start
                && let Ok(seg) = std::str::from_utf8(&bytes[start..end])
                && let Some(clean) = sanitize_folder(seg)
            {
                push_unique_ci(out, clean);
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
}

/// Resolves all cooked folder names for `mod_id` from `<mods_dir>/<mod_id>/{mod.info,modmeta.info}`.
pub fn resolve_mod_folders(mods_dir: &Path, mod_id: u64) -> Vec<String> {
    let dir = mods_dir.join(mod_id.to_string());
    let mut folders = Vec::new();
    if let Ok(info) = std::fs::read(dir.join("mod.info"))
        && let Some(folder) = parse_mod_info_folder(&info)
    {
        push_unique_ci(&mut folders, folder);
    }
    if let Ok(meta) = std::fs::read(dir.join("modmeta.info")) {
        for folder in parse_modmeta_folders(&meta) {
            push_unique_ci(&mut folders, folder);
        }
    }
    folders
}

/// Dual-prefix package path matcher covering BOTH `/Game/Mods/<mod_id>/` and every resolved
/// `/Game/Mods/<mod_folder>/` (case-insensitive, zero allocations per match check).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModPrefixMatcher {
    mod_id: u64,
    folders: Vec<String>,
    /// Normalized lowercase prefixes ending with `'/'` (e.g. `"/game/mods/2863707757/"`).
    prefixes: Vec<String>,
}

impl ModPrefixMatcher {
    pub fn from_id_and_folders(mod_id: u64, folders: &[&str]) -> Self {
        let id_str = mod_id.to_string();
        let mut clean_folders = Vec::new();
        let mut prefixes = vec![format!("/game/mods/{id_str}/")];
        for &raw in folders {
            if let Some(f) = sanitize_folder(raw) {
                if !f.eq_ignore_ascii_case(&id_str) {
                    push_unique_ci(&mut clean_folders, f.clone());
                }
                let p = format!("/game/mods/{}/", f.to_ascii_lowercase());
                if !prefixes.contains(&p) {
                    prefixes.push(p);
                }
            }
        }
        Self { mod_id, folders: clean_folders, prefixes }
    }

    pub fn from_mods_dir(mods_dir: &Path, mod_id: u64) -> Self {
        let resolved = resolve_mod_folders(mods_dir, mod_id);
        let refs: Vec<&str> = resolved.iter().map(String::as_str).collect();
        Self::from_id_and_folders(mod_id, &refs)
    }

    pub fn mod_id(&self) -> u64 {
        self.mod_id
    }

    pub fn primary_folder(&self) -> Option<&str> {
        self.folders.first().map(String::as_str)
    }

    pub fn folders(&self) -> &[String] {
        &self.folders
    }

    pub fn prefixes(&self) -> &[String] {
        &self.prefixes
    }

    /// True iff `package_path` starts with `/Game/Mods/<mod_id>/` or `/Game/Mods/<folder>/`
    /// (ASCII case-insensitive, respecting the trailing `'/'` segment boundary so
    /// `ReworkedMinimap2` does NOT match `ReworkedMinimap`).
    pub fn matches_package(&self, package_path: &str) -> bool {
        let pb = package_path.as_bytes();
        for prefix in &self.prefixes {
            let pre = prefix.as_bytes();
            if pb.len() >= pre.len() && pb[..pre.len()].eq_ignore_ascii_case(pre) {
                return true;
            }
            // Exact match on package root without trailing slash (e.g. "/Game/Mods/ReworkedMinimap").
            let bare = &pre[..pre.len() - 1];
            if pb.len() == bare.len() && pb.eq_ignore_ascii_case(bare) {
                return true;
            }
        }
        false
    }

    /// Formats the client broadcast command (`"mod_disable <mod_id> [<folder>[,<folder2>...]]"`).
    pub fn wire_command(&self) -> String {
        encode_mod_disable_cmd(self.mod_id, &self.folders)
    }
}

/// Encodes the server->client payload sent via `ClientRunLocalConsoleCommand`:
/// `"mod_disable <mod_id>"` or `"mod_disable <mod_id> <folder>[,<folder2>...]"`.
pub fn encode_mod_disable_cmd(mod_id: u64, folders: &[String]) -> String {
    let id_str = mod_id.to_string();
    let mut clean = Vec::new();
    for f in folders {
        if let Some(s) = sanitize_folder(f)
            && !s.eq_ignore_ascii_case(&id_str)
        {
            push_unique_ci(&mut clean, s);
        }
    }
    if clean.is_empty() {
        format!("mod_disable {mod_id}")
    } else {
        format!("mod_disable {mod_id} {}", clean.join(","))
    }
}

/// Decodes the argument portion of `arkmods mod_disable <arg>`.
pub fn parse_mod_disable_arg(arg: &str) -> Option<(u64, Vec<String>)> {
    let mut parts = arg.split_whitespace();
    let mod_id = parts.next()?.parse::<u64>().ok().filter(|&id| id > 0)?;
    let id_str = mod_id.to_string();
    let mut folders = Vec::new();
    for tok in parts {
        for piece in tok.split(',') {
            if let Some(clean) = sanitize_folder(piece)
                && !clean.eq_ignore_ascii_case(&id_str)
            {
                push_unique_ci(&mut folders, clean);
            }
        }
    }
    Some((mod_id, folders))
}

/// Parses an admin/RCON live disable request: `"arkmods disable_mod <mod_id>"`.
pub fn parse_disable_command(text: &str) -> Option<u64> {
    let rest = text.trim().strip_prefix("arkmods ")?;
    let (verb, arg) = rest.split_once(' ')?;
    if verb != "disable_mod" {
        return None;
    }
    arg.split_whitespace().next()?.parse::<u64>().ok().filter(|&id| id > 0)
}

/// Client confirmation reply: `"arkmods mod_disabled <mod_id> <widgets_removed> <ms>"`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientDisableAck {
    pub mod_id: u64,
    pub widgets_removed: u32,
    pub ms: f64,
}

pub fn parse_mod_disabled_reply(text: &str) -> Option<ClientDisableAck> {
    let rest = text.trim().strip_prefix("arkmods ")?;
    let (verb, arg) = rest.split_once(' ')?;
    if verb != "mod_disabled" {
        return None;
    }
    let mut parts = arg.split_whitespace();
    let mod_id = parts.next()?.parse::<u64>().ok().filter(|&id| id > 0)?;
    let widgets_removed = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let ms = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    Some(ClientDisableAck { mod_id, widgets_removed, ms })
}

/// Safe classification for live actors during zero-restart mod removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorTeardownAction {
    /// Actor does not belong to the removed mod — never touch.
    Ignore,
    /// `APrimalBuff` belonging to the removed mod — call virtual `Deactivate()` + `DestroyActor()`.
    DeactivateBuff,
    /// Non-structure, non-character/tame singleton/manager actor (e.g. `RM_CCA_Save_C`) — `DestroyActor()`.
    DestroySingleton,
    /// Protected player/world asset (structures, tames/dinos, characters, pawns, controllers,
    /// game mode/state, world settings) — strictly NEVER destroyed.
    SkipProtected,
}

/// Reflection flags describing an actor candidate during mod teardown.
#[derive(Debug, Clone, Copy, Default)]
pub struct ActorKindFlags {
    pub matches_mod: bool,
    pub is_primal_buff: bool,
    pub is_primal_structure: bool,
    pub is_primal_character: bool,
    pub is_pawn: bool,
    pub is_controller: bool,
    pub is_player_state: bool,
    pub is_game_mode_or_state: bool,
    pub is_world_settings: bool,
}

/// Pure, offline-tested policy ensuring zero-restart mod removal only destroys buffs and
/// non-structure manager/singleton actors, strictly protecting all player structures, tames,
/// characters, items, controllers, and core world singletons.
pub fn classify_actor_for_teardown(flags: ActorKindFlags) -> ActorTeardownAction {
    if !flags.matches_mod {
        return ActorTeardownAction::Ignore;
    }
    if flags.is_primal_buff {
        return ActorTeardownAction::DeactivateBuff;
    }
    if flags.is_primal_structure
        || flags.is_primal_character
        || flags.is_pawn
        || flags.is_controller
        || flags.is_player_state
        || flags.is_game_mode_or_state
        || flags.is_world_settings
    {
        return ActorTeardownAction::SkipProtected;
    }
    ActorTeardownAction::DestroySingleton
}

/// Summary receipt returned after executing zero-restart live mod removal on the game thread.
#[derive(Debug, Clone, Default)]
pub struct DisableReport {
    pub mod_id: u64,
    pub folder: Option<String>,
    pub pgd_default_buffs_pruned: usize,
    pub pgd_singletons_pruned: usize,
    pub pgd_other_pruned: usize,
    pub cdo_buffs_pruned: usize,
    pub singletons_destroyed: usize,
    pub singletons_skipped_protected: usize,
    pub buffs_deactivated: usize,
    pub buffs_destroyed: usize,
    pub stray_pawn_buffs_pruned: usize,
    pub active_mods_updated: bool,
    pub session_refreshed: bool,
    pub clients_notified: usize,
    pub elapsed_ms: f64,
}

impl DisableReport {
    pub fn summary(&self) -> String {
        format!(
            "mod {} (folder={}) disabled in {:.2} ms: pgd_buffs={} pgd_singletons={} pgd_other={} cdo_buffs={} singletons_destroyed={} protected_skipped={} buffs_deactivated={} buffs_destroyed={} stray_pawn_buffs={} active_mods={} session={} clients={}",
            self.mod_id,
            self.folder.as_deref().unwrap_or("-"),
            self.elapsed_ms,
            self.pgd_default_buffs_pruned,
            self.pgd_singletons_pruned,
            self.pgd_other_pruned,
            self.cdo_buffs_pruned,
            self.singletons_destroyed,
            self.singletons_skipped_protected,
            self.buffs_deactivated,
            self.buffs_destroyed,
            self.stray_pawn_buffs_pruned,
            self.active_mods_updated,
            self.session_refreshed,
            self.clients_notified,
        )
    }
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_server_abi::offsets::{
        ARRAY_INNER, CLASS_CDO, FIELD_NAME, PROP_ELEM_SIZE, PROP_LINK_NEXT, PROP_OFFSET, STRUCT_PROPERTY_LINK,
        STRUCT_SUPER,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{is_canonical_ptr, is_pending_kill, is_valid_uobj, read_tarray};
    use ark_server_abi::world::{
        active_primal_game_data, deactivate_primal_buff, destroy_actor, find_object, for_each_actor, game_world,
        outermost_package_name, set_active_mods, update_published_session,
    };
    use std::collections::{HashMap, HashSet};
    use std::time::Instant;

    /// Returns true if `cls` (or any non-`/Script/` blueprint super class) lives inside a
    /// package matched by `matcher`. Cached per `UClass*` pointer for O(1) actor scans.
    fn class_matches_mod(cls: usize, matcher: &ModPrefixMatcher, cache: &mut HashMap<usize, bool>) -> bool {
        if !is_canonical_ptr(cls) {
            return false;
        }
        if let Some(&hit) = cache.get(&cls) {
            return hit;
        }
        let mut matched = false;
        let mut cur = cls;
        for _ in 0..32 {
            if !is_canonical_ptr(cur) {
                break;
            }
            if let Some(pkg) = outermost_package_name(cur) {
                if pkg.starts_with("/Script/") {
                    break;
                }
                if matcher.matches_package(&pkg) {
                    matched = true;
                    break;
                }
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        cache.insert(cls, matched);
        matched
    }

    /// Resolves a `TArray<UObject*>` / `TArray<UClass*>` property offset on `obj`, verifying that
    /// it is an `ArrayProperty` whose inner element size is exactly `size_of::<usize>()` (8 B).
    fn ptr_tarray_offset(obj: usize, field: &'static str) -> Option<usize> {
        let cls = reflect::obj_class(obj);
        if !is_canonical_ptr(cls) {
            return None;
        }
        let mut p = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..8192 {
            if !is_canonical_ptr(p) {
                return None;
            }
            if reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
                if reflect::class_name(p) != "ArrayProperty" {
                    return None;
                }
                let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
                let inner = unsafe { *((p + ARRAY_INNER) as *const usize) };
                if off < 0 || !is_canonical_ptr(inner) {
                    return None;
                }
                let elem_size = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) };
                return (elem_size == std::mem::size_of::<usize>() as i32).then_some(off as usize);
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        None
    }

    /// Compacts a flat `TArray<UClass*>` (`elem_is_class = true`) or `TArray<UObject*>`
    /// (`elem_is_class = false`) in-place, removing elements matching `matcher`.
    /// Never frees the backing `TArray::Data` allocation so UE4's `ArrayMax` stays intact.
    fn prune_ptr_tarray(
        obj: usize,
        field: &'static str,
        matcher: &ModPrefixMatcher,
        cache: &mut HashMap<usize, bool>,
        elem_is_class: bool,
    ) -> usize {
        if !is_canonical_ptr(obj) {
            return 0;
        }
        let Some(off) = ptr_tarray_offset(obj, field) else {
            return 0;
        };
        let arr_addr = obj + off;
        let (data, num) = unsafe { read_tarray(arr_addr) };
        if data.is_null() || num == 0 {
            return 0;
        }
        let ptrs = data as *mut usize;
        let mut write_idx = 0usize;
        let mut removed = 0usize;
        for read_idx in 0..num {
            let elem = unsafe { *ptrs.add(read_idx) };
            let target_cls = if elem_is_class {
                elem
            } else if is_canonical_ptr(elem) {
                reflect::obj_class(elem)
            } else {
                0
            };
            if class_matches_mod(target_cls, matcher, cache) {
                removed += 1;
            } else {
                if write_idx != read_idx {
                    unsafe { *ptrs.add(write_idx) = elem };
                }
                write_idx += 1;
            }
        }
        if removed > 0 {
            unsafe { *((arr_addr + 8) as *mut i32) = write_idx as i32 };
        }
        removed
    }

    /// Prunes matching buff classes from `UPrimalGameData::AdditionalDefaultBuffs`
    /// (`TArray<FBuffAddition>` where each entry has `ForClass` and `BuffAdditions: TArray<UClass*>`).
    /// Compacts only the inner `BuffAdditions` pointer arrays — never `memmove`s `FBuffAddition`
    /// structs so inner heap allocations cannot leak or double-free.
    fn prune_pgd_additional_default_buffs(
        pgd: usize,
        matcher: &ModPrefixMatcher,
        cache: &mut HashMap<usize, bool>,
    ) -> usize {
        if !is_canonical_ptr(pgd) {
            return 0;
        }
        let Some((arr_off, elem_size, inner_ustruct)) = reflect::struct_array_info(pgd, "AdditionalDefaultBuffs") else {
            return 0;
        };
        let Some(buffs_off) = reflect::struct_field_offset(inner_ustruct, "BuffAdditions") else {
            return 0;
        };
        let for_class_off = reflect::struct_field_offset(inner_ustruct, "ForClass");
        if buffs_off + 16 > elem_size {
            return 0;
        }
        let (data, num) = unsafe { read_tarray(pgd + arr_off) };
        if data.is_null() || num == 0 {
            return 0;
        }
        let mut pruned = 0usize;
        for i in 0..num {
            let entry_base = (data as usize) + i * elem_size;
            let for_class_matches = for_class_off
                .map(|fo| unsafe { *((entry_base + fo) as *const usize) })
                .is_some_and(|fc| class_matches_mod(fc, matcher, cache));
            let inner_arr_addr = entry_base + buffs_off;
            let (bdata, bnum) = unsafe { read_tarray(inner_arr_addr) };
            if bdata.is_null() || bnum == 0 {
                continue;
            }
            if for_class_matches {
                pruned += bnum;
                unsafe { *((inner_arr_addr + 8) as *mut i32) = 0 };
                continue;
            }
            let ptrs = bdata as *mut usize;
            let mut write_idx = 0usize;
            for read_idx in 0..bnum {
                let buff_cls = unsafe { *ptrs.add(read_idx) };
                if class_matches_mod(buff_cls, matcher, cache) {
                    pruned += 1;
                } else {
                    if write_idx != read_idx {
                        unsafe { *ptrs.add(write_idx) = buff_cls };
                    }
                    write_idx += 1;
                }
            }
            if write_idx != bnum {
                unsafe { *((inner_arr_addr + 8) as *mut i32) = write_idx as i32 };
            }
        }
        pruned
    }

    /// Prunes matching `DefaultBuffs` from player pawn CDOs (`PlayerPawnTest_Male_C`,
    /// `PlayerPawnTest_Female_C`, and any currently connected players' pawn CDOs).
    fn prune_character_cdos(
        on: &[Player],
        matcher: &ModPrefixMatcher,
        cache: &mut HashMap<usize, bool>,
    ) -> usize {
        let mut cdos = HashSet::new();
        for path in [
            "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.Default__PlayerPawnTest_Male_C",
            "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Female.Default__PlayerPawnTest_Female_C",
        ] {
            let obj = find_object(path);
            if is_canonical_ptr(obj) {
                cdos.insert(obj);
            }
        }
        for &p in on {
            let (survivor, dino) = p.resolve();
            let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
            for pawn in [survivor, dino] {
                if unsafe { is_valid_uobj(pawn) } {
                    let cls = reflect::obj_class(pawn);
                    if is_canonical_ptr(cls) {
                        let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                        if is_canonical_ptr(cdo) {
                            cdos.insert(cdo);
                        }
                    }
                }
            }
        }
        let mut pruned = 0usize;
        for cdo in cdos {
            pruned += prune_ptr_tarray(cdo, "DefaultBuffs", matcher, cache, true);
        }
        pruned
    }

    /// Defensive sweep over connected players' pawns' `Buffs` array in case any mod buff
    /// pointer survived `Deactivate()` + `DestroyActor()`.
    fn sweep_connected_pawn_buffs(
        world: usize,
        on: &[Player],
        matcher: &ModPrefixMatcher,
        cache: &mut HashMap<usize, bool>,
    ) -> usize {
        let mut removed = 0usize;
        for &p in on {
            let (survivor, dino) = p.resolve();
            let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
            for pawn in [survivor, dino] {
                if !unsafe { is_valid_uobj(pawn) } {
                    continue;
                }
                let Some(off) = ptr_tarray_offset(pawn, "Buffs") else {
                    continue;
                };
                let arr_addr = pawn + off;
                let (data, num) = unsafe { read_tarray(arr_addr) };
                if data.is_null() || num == 0 {
                    continue;
                }
                let ptrs = data as *mut usize;
                let mut stray: Vec<usize> = Vec::new();
                let mut write_idx = 0usize;
                for read_idx in 0..num {
                    let buff = unsafe { *ptrs.add(read_idx) };
                    let matches = is_canonical_ptr(buff) && class_matches_mod(reflect::obj_class(buff), matcher, cache);
                    if matches {
                        stray.push(buff);
                        removed += 1;
                    } else {
                        if write_idx != read_idx {
                            unsafe { *ptrs.add(write_idx) = buff };
                        }
                        write_idx += 1;
                    }
                }
                if write_idx != num {
                    unsafe { *((arr_addr + 8) as *mut i32) = write_idx as i32 };
                }
                for buff in stray {
                    if unsafe { is_valid_uobj(buff) } {
                        let _ = deactivate_primal_buff(buff);
                        if !unsafe { is_pending_kill(buff) } {
                            let _ = destroy_actor(world, buff);
                        }
                    }
                }
            }
        }
        removed
    }

    /// Executes the complete zero-restart server teardown for `mod_id` on the game thread:
    /// 1. Prune `UPrimalGameData` (`AdditionalDefaultBuffs`, `ServerExtraWorldSingletonActorClasses`, etc.) & CDOs.
    /// 2. Destroy non-structure mod singleton/manager actors FIRST (strictly skipping structures/tames/characters).
    /// 3. Deactivate (`APrimalBuff::Deactivate` slot 331) & destroy all live mod `APrimalBuff`s.
    /// 4. Update `FPackageName::ActiveMods` via `SetMods`, refresh Steam session keys, and re-assert `ARKPAYLOAD_i`.
    /// 5. Broadcast `arkmods mod_disable <mod_id> <folder>` to all connected DLL clients.
    pub fn disable_mod_live(
        gm: usize,
        mod_id: u64,
        mods_dir: &Path,
        remaining_wanted: &[u64],
        capable: &HashSet<Player>,
        on: &[Player],
    ) -> Result<(DisableReport, String), String> {
        let started = Instant::now();
        let world = game_world();
        if !is_canonical_ptr(world) {
            return Err("no active UWorld yet".into());
        }
        let matcher = ModPrefixMatcher::from_mods_dir(mods_dir, mod_id);
        let display_name = matcher
            .primary_folder()
            .map(String::from)
            .unwrap_or_else(|| format!("mod {mod_id}"));
        crate::broadcast_activity_to(
            capable,
            "mod",
            "active",
            10_000,
            &format!("Removing {display_name}..."),
        );
        let mut class_cache: HashMap<usize, bool> = HashMap::new();
        let mut report = DisableReport {
            mod_id,
            folder: matcher.primary_folder().map(String::from),
            ..DisableReport::default()
        };

        // 1. Prune PrimalGameData & character CDOs FIRST so nothing re-attaches during teardown.
        let pgd = active_primal_game_data();
        if is_canonical_ptr(pgd) {
            report.pgd_default_buffs_pruned = prune_pgd_additional_default_buffs(pgd, &matcher, &mut class_cache);
            report.pgd_singletons_pruned =
                prune_ptr_tarray(pgd, "ServerExtraWorldSingletonActorClasses", &matcher, &mut class_cache, true);
            for extra_field in [
                "AdditionalEngramBlueprintClasses",
                "AdditionalStructuresToPlace",
                "AdditionalDinoEntries",
            ] {
                report.pgd_other_pruned += prune_ptr_tarray(pgd, extra_field, &matcher, &mut class_cache, true);
            }
        }
        report.cdo_buffs_pruned = prune_character_cdos(on, &matcher, &mut class_cache);

        // 2. Single linear actor scan into separate singleton & buff buckets (never mutate during iteration).
        let mut singletons: Vec<usize> = Vec::new();
        let mut buffs: Vec<usize> = Vec::new();
        for_each_actor(world, |actor| {
            if !unsafe { is_valid_uobj(actor) } {
                return;
            }
            let cls = reflect::obj_class(actor);
            if !class_matches_mod(cls, &matcher, &mut class_cache) {
                return;
            }
            let flags = ActorKindFlags {
                matches_mod: true,
                is_primal_buff: reflect::is_a(actor, "PrimalBuff"),
                is_primal_structure: reflect::is_a(actor, "PrimalStructure"),
                is_primal_character: reflect::is_a(actor, "PrimalCharacter"),
                is_pawn: reflect::is_a(actor, "Pawn"),
                is_controller: reflect::is_a(actor, "Controller"),
                is_player_state: reflect::is_a(actor, "PlayerState"),
                is_game_mode_or_state: reflect::is_a(actor, "GameMode") || reflect::is_a(actor, "GameState"),
                is_world_settings: reflect::is_a(actor, "WorldSettings"),
            };
            match classify_actor_for_teardown(flags) {
                ActorTeardownAction::DestroySingleton => singletons.push(actor),
                ActorTeardownAction::DeactivateBuff => buffs.push(actor),
                ActorTeardownAction::SkipProtected => {
                    report.singletons_skipped_protected += 1;
                    eprintln!(
                        "livemods: mod_disable {mod_id}: skipping protected actor {} ({:#x})",
                        reflect::class_name(actor),
                        actor
                    );
                }
                ActorTeardownAction::Ignore => {}
            }
        });

        // 2a. Destroy mod singleton/manager actors FIRST (e.g. RM_CCA_Save_C) so they cannot re-add buffs.
        for actor in singletons {
            if unsafe { is_valid_uobj(actor) } {
                let cname = reflect::class_name(actor);
                if destroy_actor(world, actor) {
                    report.singletons_destroyed += 1;
                    eprintln!("livemods: mod_disable {mod_id}: destroyed singleton {cname} ({actor:#x})");
                }
            }
        }

        // 3. Cleanly deactivate & destroy all live mod APrimalBuffs.
        for buff in buffs {
            if !unsafe { is_valid_uobj(buff) } {
                continue;
            }
            if deactivate_primal_buff(buff) {
                report.buffs_deactivated += 1;
            }
            if !unsafe { is_pending_kill(buff) } && destroy_actor(world, buff) {
                report.buffs_destroyed += 1;
            }
        }
        report.stray_pawn_buffs_pruned = sweep_connected_pawn_buffs(world, on, &matcher, &mut class_cache);

        // 4. Update FPackageName::ActiveMods, refresh Steam A2S_RULES, and re-assert ARKPAYLOAD_i.
        set_active_mods(remaining_wanted)?;
        report.active_mods_updated = true;

        match update_published_session(gm) {
            Ok(()) => report.session_refreshed = true,
            Err(why) => eprintln!("livemods: mod_disable {mod_id}: UpdatePublishedSession skipped ({why})"),
        }
        let _ = crate::payload_ver::force_refresh();
        crate::mod_rules::force_refresh();

        // 5. Broadcast client widget detach command to all connected DLL clients.
        let wire_cmd = matcher.wire_command();
        for &p in capable {
            if players::send(p, &wire_cmd) {
                report.clients_notified += 1;
            } else {
                eprintln!("livemods: mod_disable {mod_id}: couldn't send '{wire_cmd}' to {}", players::name(p));
            }
        }
        crate::broadcast_activity_to(
            capable,
            "mod",
            "done",
            4_000,
            &format!("Mod {mod_id} removed"),
        );

        report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        eprintln!("livemods: {}", report.summary());
        Ok((report, wire_cmd))
    }
}

#[cfg(target_os = "linux")]
pub use live::disable_mod_live;

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fstring(buf: &mut Vec<u8>, s: &str) {
        if s.is_empty() {
            buf.extend_from_slice(&0i32.to_le_bytes());
        } else {
            buf.extend_from_slice(&(s.len() as i32 + 1).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
    }

    fn write_utf16_fstring(buf: &mut Vec<u8>, s: &str) {
        let mut units: Vec<u16> = s.encode_utf16().collect();
        units.push(0);
        buf.extend_from_slice(&(-(units.len() as i32)).to_le_bytes());
        for u in units {
            buf.extend_from_slice(&u.to_le_bytes());
        }
    }

    #[test]
    fn extracts_folder_from_mod_info_and_modmeta_for_better_map() {
        // Synthetic 2863707757 Better Map mod.info (ASCII FString).
        let mut info = Vec::new();
        write_fstring(&mut info, "ReworkedMinimap");
        info.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut info, "ReworkedMinimap");
        assert_eq!(parse_mod_info_folder(&info).as_deref(), Some("ReworkedMinimap"));

        // UTF-16LE FString support.
        let mut info_wide = Vec::new();
        write_utf16_fstring(&mut info_wide, "ReworkedMinimap");
        assert_eq!(parse_mod_info_folder(&info_wide).as_deref(), Some("ReworkedMinimap"));

        // Truncated or malformed buffers fail closed.
        assert_eq!(parse_mod_info_folder(&[]), None);
        assert_eq!(parse_mod_info_folder(&[0x99, 0x00, 0x00, 0x00, b'a']), None);

        // Synthetic 2863707757 modmeta.info with PrimalGameData path.
        let mut meta = Vec::new();
        meta.extend_from_slice(&2u32.to_le_bytes());
        write_fstring(&mut meta, "ModType");
        write_fstring(&mut meta, "1");
        write_fstring(&mut meta, "PrimalGameData");
        write_fstring(&mut meta, "/Game/Mods/ReworkedMinimap/PrimalGameDataBP_BetterMap");
        assert_eq!(parse_modmeta_folders(&meta), vec!["ReworkedMinimap".to_string()]);
    }

    #[test]
    fn dual_prefix_matcher_matches_id_and_folder_and_rejects_unrelated() {
        let m = ModPrefixMatcher::from_id_and_folders(2863707757, &["ReworkedMinimap"]);
        assert_eq!(m.mod_id(), 2863707757);
        assert_eq!(m.primary_folder(), Some("ReworkedMinimap"));

        // Matches numeric mod_id path and cooked folder path (case-insensitive).
        assert!(m.matches_package("/Game/Mods/2863707757/Buff_RM"));
        assert!(m.matches_package("/game/mods/2863707757/PrimalGameDataBP_BetterMap"));
        assert!(m.matches_package("/Game/Mods/ReworkedMinimap/Buff_RM"));
        assert!(m.matches_package("/Game/Mods/ReworkedMinimap/UI/MinimapOverlay"));
        assert!(m.matches_package("/GAME/MODS/REWORKEDMINIMAP/RM_CCA_Save"));
        assert!(m.matches_package("/Game/Mods/ReworkedMinimap"));

        // Rejects sibling folder sharing prefix, other mods, base game, and native /Script/.
        assert!(!m.matches_package("/Game/Mods/ReworkedMinimap2/Buff_Other"));
        assert!(!m.matches_package("/Game/Mods/28637077570/Buff_Other"));
        assert!(!m.matches_package("/Game/Mods/1404697612/Buff_Spyglass"));
        assert!(!m.matches_package("/Game/Mods/AwesomeSpyglass/Buff_Spyglass"));
        assert!(!m.matches_package("/Game/PrimalEarth/CoreBlueprints/Buff_Base"));
        assert!(!m.matches_package("/Script/ShooterGame"));
        assert!(!m.matches_package(""));
    }

    #[test]
    fn resolves_prefixes_from_mods_directory_on_disk() {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("livemods-mod-disable-{ns}"));
        let mod_dir = root.join("2863707757");
        std::fs::create_dir_all(&mod_dir).unwrap();

        let mut info = Vec::new();
        write_fstring(&mut info, "ReworkedMinimap");
        std::fs::write(mod_dir.join("mod.info"), &info).unwrap();

        let mut meta = Vec::new();
        meta.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut meta, "PrimalGameData");
        write_fstring(&mut meta, "/Game/Mods/ReworkedMinimap/PrimalGameDataBP_BetterMap");
        std::fs::write(mod_dir.join("modmeta.info"), &meta).unwrap();

        let m = ModPrefixMatcher::from_mods_dir(&root, 2863707757);
        assert_eq!(m.primary_folder(), Some("ReworkedMinimap"));
        assert_eq!(m.wire_command(), "mod_disable 2863707757 ReworkedMinimap");
        assert!(m.matches_package("/Game/Mods/ReworkedMinimap/Buff_POI_Tracker"));
        assert!(m.matches_package("/Game/Mods/2863707757/RM_CCA_Save"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn actor_classifier_destroys_only_buffs_and_singletons_and_protects_player_assets() {
        // Unrelated actor -> Ignore
        assert_eq!(
            classify_actor_for_teardown(ActorKindFlags { matches_mod: false, is_primal_buff: true, ..Default::default() }),
            ActorTeardownAction::Ignore
        );

        // Mod APrimalBuff (e.g. Buff_RM_C, Buff_POI_Tracker_C) -> DeactivateBuff
        assert_eq!(
            classify_actor_for_teardown(ActorKindFlags { matches_mod: true, is_primal_buff: true, ..Default::default() }),
            ActorTeardownAction::DeactivateBuff
        );

        // Mod singleton manager (e.g. RM_CCA_Save_C: plain AActor) -> DestroySingleton
        assert_eq!(
            classify_actor_for_teardown(ActorKindFlags { matches_mod: true, ..Default::default() }),
            ActorTeardownAction::DestroySingleton
        );

        // Player-placed structure -> SkipProtected
        assert_eq!(
            classify_actor_for_teardown(ActorKindFlags { matches_mod: true, is_primal_structure: true, ..Default::default() }),
            ActorTeardownAction::SkipProtected
        );

        // Tame / dino / survivor character -> SkipProtected
        assert_eq!(
            classify_actor_for_teardown(ActorKindFlags { matches_mod: true, is_primal_character: true, is_pawn: true, ..Default::default() }),
            ActorTeardownAction::SkipProtected
        );

        // Controller / PlayerState / GameMode / WorldSettings -> SkipProtected
        for flags in [
            ActorKindFlags { matches_mod: true, is_pawn: true, ..Default::default() },
            ActorKindFlags { matches_mod: true, is_controller: true, ..Default::default() },
            ActorKindFlags { matches_mod: true, is_player_state: true, ..Default::default() },
            ActorKindFlags { matches_mod: true, is_game_mode_or_state: true, ..Default::default() },
            ActorKindFlags { matches_mod: true, is_world_settings: true, ..Default::default() },
        ] {
            assert_eq!(classify_actor_for_teardown(flags), ActorTeardownAction::SkipProtected);
        }
    }

    #[test]
    fn wire_codec_roundtrips_mod_disable_and_acks() {
        let cmd = encode_mod_disable_cmd(2863707757, &["ReworkedMinimap".into()]);
        assert_eq!(cmd, "mod_disable 2863707757 ReworkedMinimap");
        let rest = cmd.strip_prefix("mod_disable ").unwrap();
        assert_eq!(parse_mod_disable_arg(rest), Some((2863707757, vec!["ReworkedMinimap".into()])));

        let cmd_no_folder = encode_mod_disable_cmd(2863707757, &[]);
        assert_eq!(cmd_no_folder, "mod_disable 2863707757");
        assert_eq!(parse_mod_disable_arg("2863707757"), Some((2863707757, vec![])));

        let cmd_multi = encode_mod_disable_cmd(2863707757, &["ReworkedMinimap".into(), "BetterMapUI".into()]);
        assert_eq!(cmd_multi, "mod_disable 2863707757 ReworkedMinimap,BetterMapUI");
        assert_eq!(
            parse_mod_disable_arg("2863707757 ReworkedMinimap,BetterMapUI"),
            Some((2863707757, vec!["ReworkedMinimap".into(), "BetterMapUI".into()]))
        );

        assert_eq!(parse_mod_disable_arg("0 ReworkedMinimap"), None);
        assert_eq!(parse_mod_disable_arg("notanumber"), None);

        assert_eq!(parse_disable_command("arkmods disable_mod 2863707757"), Some(2863707757));
        assert_eq!(parse_disable_command("arkmods disable_mod 0"), None);
        assert_eq!(parse_disable_command("arkmods hello v8"), None);

        assert_eq!(
            parse_mod_disabled_reply("arkmods mod_disabled 2863707757 4 0.42"),
            Some(ClientDisableAck { mod_id: 2863707757, widgets_removed: 4, ms: 0.42 })
        );
        assert_eq!(parse_mod_disabled_reply("arkmods mounted 120.0"), None);
    }
}
