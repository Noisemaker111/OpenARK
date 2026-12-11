//! Splits an ARK SaveVersion 9 (`.ark`) world save into two self-contained,
//! reference-consistent `.ark` files in ~20 ms:
//!
//! - `warm.ark`: untamed wild creatures and their status/harvest components (~95% of
//!   objects, ~35 MB on The Island), pre-loaded by a standby server in the background.
//! - `delta.ark`: every player pawn, tame, structure, inventory, item, foliage actor,
//!   tribute terminal, boss manager, and game/world clock state (~1-5% of objects),
//!   loaded fresh into the already-warmed standby server at switch-over in <1 second
//!   with zero lost player data.
//!
//! Connected components of `ObjectProperty` object-index references are kept together
//! so neither file ever contains a dangling object index.
use ark_contracts::sha256::Sha256;
use std::collections::HashMap;
use std::path::Path;

const SAVE_V9: u16 = 9;

#[derive(Debug, Clone)]
pub struct SplitStats {
    pub total_objects: usize,
    pub warm_objects: usize,
    pub delta_objects: usize,
    pub delta_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffStats {
    pub total_objects: usize,
    pub unchanged_objects: usize,
    pub changed_objects: usize,
    pub added_objects: usize,
    pub deleted_objects: usize,
    pub delta_objects: usize,
    pub delta_bytes: usize,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }
    fn u16(&mut self) -> Result<u16, String> {
        let b = self.data.get(self.pos..self.pos + 2).ok_or("unexpected EOF (u16)")?;
        self.pos += 2;
        Ok(u16::from_le_bytes(b.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32, String> {
        let b = self.data.get(self.pos..self.pos + 4).ok_or("unexpected EOF (i32)")?;
        self.pos += 4;
        Ok(i32::from_le_bytes(b.try_into().unwrap()))
    }
    fn skip(&mut self, n: usize) -> Result<(), String> {
        if self.pos + n > self.data.len() {
            return Err("unexpected EOF (skip)".into());
        }
        self.pos += n;
        Ok(())
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let b = self.data.get(self.pos..self.pos + n).ok_or("unexpected EOF (bytes)")?;
        self.pos += n;
        Ok(b)
    }
    fn fstr(&mut self) -> Result<String, String> {
        let n = self.i32()?;
        if n == 0 {
            return Ok(String::new());
        }
        if n > 0 {
            let len = n as usize;
            let b = self.data.get(self.pos..self.pos + len).ok_or("unexpected EOF (fstr)")?;
            self.pos += len;
            Ok(String::from_utf8_lossy(b.strip_suffix(&[0]).unwrap_or(b)).into_owned())
        } else {
            let chars = (-n) as usize;
            let bytes = chars * 2;
            let b = self.data.get(self.pos..self.pos + bytes).ok_or("unexpected EOF (utf16 fstr)")?;
            self.pos += bytes;
            let u16s: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let trimmed = u16s.strip_suffix(&[0]).unwrap_or(&u16s);
            Ok(String::from_utf16_lossy(trimmed))
        }
    }
    fn fname_idx(&mut self) -> Result<(i32, i32), String> {
        Ok((self.i32()?, self.i32()?))
    }
}

fn name_of(names: &[String], idx: i32) -> &str {
    if idx >= 1 && (idx as usize) <= names.len() {
        &names[idx as usize - 1]
    } else {
        ""
    }
}

struct ObjMeta {
    hdr_start: usize,
    hdr_end: usize,
    poff_pos: usize, // byte offset of `properties_offset` i32 inside `data`
    guid: [u8; 16],
    class_name: String,
    is_item: i32,
    onames: Vec<(String, i32)>,
    from_df: i32,
    df_idx: i32,
    loc_bytes: Option<[u8; 24]>,
    unk: i32,
    prop_start: usize,
    prop_end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ObjIdentity {
    guid: [u8; 16],
    class_name: String,
    is_item: i32,
    onames: Vec<(String, i32)>,
    from_df: i32,
    df_idx: i32,
}

impl ObjMeta {
    fn identity(&self) -> ObjIdentity {
        ObjIdentity {
            guid: self.guid,
            class_name: self.class_name.clone(),
            is_item: self.is_item,
            onames: self.onames.clone(),
            from_df: self.from_df,
            df_idx: self.df_idx,
        }
    }
}

const OWN_PROPS: &[&str] = &[
    "TamerString",
    "TamedOnServerName",
    "TribeName",
    "OwningPlayerID",
    "OwningPlayerName",
    "ImprinterName",
    "bIsTamed",
    "TamedTimeStamp",
    "TamedAtTime",
];

fn is_wild_creature_class(c: &str) -> bool {
    if c.contains("PlayerPawn") {
        return false;
    }
    c.contains("_Character_")
        || c.starts_with("DinoCharacterStatusComponent_")
        || c.starts_with("DinoDeathHarvestingComponent_")
        || c.starts_with("NPCZoneManager")
}

/// Core level singletons that `UWorld::LoadFromFile` needs present during warm-up (for
/// example, wild dinos spawning in Extinction's border/corrupt volumes query
/// `World->GameState->IsTeamIDInvincible`), and that also refresh in-place from `delta`.
fn is_world_singleton_class(c: &str) -> bool {
    c.contains("GameState") || c.contains("GameMode") || c.contains("DayCycle") || c.contains("WorldSettings")
}

/// Which objects go to `warm` and which to `delta` (an object can be in both: the world
/// singletons and everything they reference).
fn classify(objs: &[ObjMeta], owned: &[bool], adj: &[Vec<usize>]) -> (Vec<bool>, Vec<bool>) {
    let n_objs = objs.len();
    // Classify: anything not an untamed wild creature starts in DELTA; flood-fill
    // connected components so ZERO object-index refs cross between warm and delta.
    let mut is_delta: Vec<bool> = (0..n_objs)
        .map(|i| !is_wild_creature_class(&objs[i].class_name) || objs[i].is_item != 0 || owned[i])
        .collect();
    let mut stack: Vec<usize> = (0..n_objs).filter(|&i| is_delta[i]).collect();
    while let Some(u) = stack.pop() {
        for &v in &adj[u] {
            if !is_delta[v] {
                is_delta[v] = true;
                stack.push(v);
            }
        }
    }

    let mut is_warm: Vec<bool> = (0..n_objs).map(|i| !is_delta[i]).collect();
    // Also seed core world singletons (GameState/GameMode/DayCycle/WorldSettings) into warm
    // with their connected components so World->GameState is initialized during warm-up,
    // while keeping them in delta so switch-over refreshes their live state in-place.
    let mut wstack: Vec<usize> = (0..n_objs).filter(|&i| !is_warm[i] && is_world_singleton_class(&objs[i].class_name)).collect();
    for &i in &wstack {
        is_warm[i] = true;
    }
    while let Some(u) = wstack.pop() {
        for &v in &adj[u] {
            if !is_warm[v] {
                is_warm[v] = true;
                wstack.push(v);
            }
        }
    }

    (is_warm, is_delta)
}

/// Fast check (<0.1 ms) for whether `src` begins with the ARK SaveVersion 9 magic header.
pub fn is_v9_save(src: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(src) else { return false };
    let mut hdr = [0u8; 2];
    f.read_exact(&mut hdr).is_ok() && u16::from_le_bytes(hdr) == SAVE_V9
}

/// Binary-diffs a post-warmup save (`new_src`) against a pre-warmup full snapshot (`base_src`)
/// and writes a minimal SaveVersion 9 `delta_out` containing ONLY objects added or modified
/// during warm-up (plus core world singletons and closed `ObjectProperty` connected components).
pub fn diff_save(base_src: &Path, new_src: &Path, delta_out: &Path) -> Result<DiffStats, String> {
    let base_data = std::fs::read(base_src).map_err(|e| format!("read {}: {e}", base_src.display()))?;
    let new_data = std::fs::read(new_src).map_err(|e| format!("read {}: {e}", new_src.display()))?;
    let (delta, stats) = diff_bytes(&base_data, &new_data)?;
    let tmp = delta_out.with_extension("ark.tmp");
    std::fs::write(&tmp, &delta).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, delta_out).map_err(|e| format!("rename {}: {e}", delta_out.display()))?;
    Ok(stats)
}

/// Splits `src` into `warm_out` (wild dinos) and/or `delta_out` (players, tames, structures,
/// items, foliage, game state). Pass `None` for either output to skip serializing it.
/// Returns `Err` if the save is not SaveVersion 9.
pub fn split_save(src: &Path, warm_out: Option<&Path>, delta_out: Option<&Path>) -> Result<SplitStats, String> {
    let data = std::fs::read(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    let (warm, delta, stats) = split_bytes_opts(&data, warm_out.is_some(), delta_out.is_some())?;
    if let (Some(p), Some(buf)) = (warm_out, warm) {
        let tmp = p.with_extension("ark.tmp");
        std::fs::write(&tmp, &buf).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, p).map_err(|e| format!("rename {}: {e}", p.display()))?;
    }
    if let (Some(p), Some(buf)) = (delta_out, delta) {
        let tmp = p.with_extension("ark.tmp");
        std::fs::write(&tmp, &buf).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, p).map_err(|e| format!("rename {}: {e}", p.display()))?;
    }
    Ok(stats)
}

/// What a world save holds, by kind and by class, for checking one save against another.
#[derive(Debug, Default, PartialEq)]
pub struct Census {
    pub objects: usize,
    pub wild_creatures: usize,
    pub tamed_creatures: usize,
    pub player_pawns: usize,
    pub items: usize,
    /// Owned by a player or tribe and neither a creature nor an item: structures, mostly.
    pub owned_other: usize,
    pub by_class: std::collections::BTreeMap<String, usize>,
    /// Tamed creatures only, by class, so two saves show which tame came or went.
    pub tamed_by_class: std::collections::BTreeMap<String, usize>,
}

pub fn census(src: &Path) -> Result<Census, String> {
    let data = std::fs::read(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    census_bytes(&data)
}

pub fn census_bytes(data: &[u8]) -> Result<Census, String> {
    let p = parse(data)?;
    let mut c = Census { objects: p.objs.len(), ..Census::default() };
    for (o, &owned) in p.objs.iter().zip(&p.owned) {
        *c.by_class.entry(o.class_name.clone()).or_default() += 1;
        let creature = o.class_name.contains("_Character_");
        if o.class_name.contains("PlayerPawn") {
            c.player_pawns += 1;
        } else if o.is_item != 0 {
            c.items += 1;
        } else if creature && owned {
            c.tamed_creatures += 1;
            *c.tamed_by_class.entry(o.class_name.clone()).or_default() += 1;
        } else if creature {
            c.wild_creatures += 1;
        } else if owned {
            c.owned_other += 1;
        }
    }
    Ok(c)
}

/// Classes of the objects a split puts in BOTH files. Loading `delta` into the warmed
/// server destroys the live copy of each such actor and spawns it again.
#[cfg(test)]
pub fn overlap_classes(data: &[u8]) -> std::collections::BTreeMap<String, usize> {
    let p = parse(data).expect("parse save");
    let (is_warm, is_delta) = classify(&p.objs, &p.owned, &p.adj);
    let mut out = std::collections::BTreeMap::new();
    for (i, o) in p.objs.iter().enumerate() {
        if is_warm[i] && is_delta[i] {
            *out.entry(o.class_name.clone()).or_default() += 1;
        }
    }
    out
}

#[cfg(test)]
pub fn split_bytes(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>, SplitStats), String> {
    let (warm, delta, stats) = split_bytes_opts(data, true, true)?;
    Ok((warm.unwrap(), delta.unwrap(), stats))
}

/// One pass over a save: every object's header, and from its properties whether a player
/// owns it and which other objects it references by index.
struct Parsed {
    objects_count_pos: usize,
    hib_off: usize,
    name_off: usize,
    prop_off: usize,
    names: Vec<String>,
    objs: Vec<ObjMeta>,
    owned: Vec<bool>,
    adj: Vec<Vec<usize>>,
    patch_sites: Vec<Vec<(usize, usize)>>,
}

fn parse(data: &[u8]) -> Result<Parsed, String> {
    let mut r = Reader::new(data, 0);
    let ver = r.u16()?;
    if ver != SAVE_V9 {
        return Err(format!("unsupported save version {ver} (expected {SAVE_V9})"));
    }
    let hib_off = r.i32()? as usize;
    let _should_hib = r.i32()?;
    let name_off = r.i32()? as usize;
    let prop_off = r.i32()? as usize;
    r.skip(8)?; // game_time, save_count
    let n_df = r.i32()? as usize;
    for _ in 0..n_df {
        let _ = r.fstr()?;
    }
    let n_emb = r.i32()? as usize;
    for _ in 0..n_emb {
        let _ = r.fstr()?;
        let parts = r.i32()? as usize;
        for _ in 0..parts {
            let blobs = r.i32()? as usize;
            for _ in 0..blobs {
                let sz = r.i32()? as usize;
                r.skip(sz * 4)?;
            }
        }
    }
    let n_dfm = r.i32()? as usize;
    for _ in 0..n_dfm {
        let _ = r.i32()?;
        let cnt = r.i32()? as usize;
        for _ in 0..cnt {
            let _ = r.fstr()?;
        }
    }
    let objects_count_pos = r.pos;
    let n_objs = r.i32()? as usize;

    // Parse NameTable at `name_off`.
    let mut nr = Reader::new(data, name_off);
    let n_names = nr.i32()? as usize;
    let mut names = Vec::with_capacity(n_names);
    for _ in 0..n_names {
        names.push(nr.fstr()?);
    }

    // Parse all object headers.
    let mut objs = Vec::with_capacity(n_objs);
    for _ in 0..n_objs {
        let hdr_start = r.pos;
        let guid: [u8; 16] = r.bytes(16)?.try_into().unwrap();
        let (cls_idx, _) = r.fname_idx()?;
        let class_name = name_of(&names, cls_idx).to_string();
        let is_item = r.i32()?;
        let n_onames = r.i32()? as usize;
        let mut onames = Vec::with_capacity(n_onames);
        for _ in 0..n_onames {
            let (on_idx, on_num) = r.fname_idx()?;
            onames.push((name_of(&names, on_idx).to_string(), on_num));
        }
        let from_df = r.i32()?;
        let df_idx = r.i32()?;
        let has_loc = r.i32()?;
        let loc_bytes = if has_loc != 0 {
            Some(r.bytes(24)?.try_into().unwrap())
        } else {
            None
        };
        let poff_pos = r.pos;
        let poff = r.i32()? as usize;
        let unk = r.i32()?;
        let hdr_end = r.pos;
        objs.push(ObjMeta {
            hdr_start,
            hdr_end,
            poff_pos,
            guid,
            class_name,
            is_item,
            onames,
            from_df,
            df_idx,
            loc_bytes,
            unk,
            prop_start: prop_off + poff,
            prop_end: 0,
        });
    }
    if r.pos != hib_off {
        return Err(format!("header table ended at {}, expected hib_off {hib_off}", r.pos));
    }
    for i in 0..n_objs {
        objs[i].prop_end = if i + 1 < n_objs { objs[i + 1].prop_start } else { data.len() };
    }

    // Scan property blobs for ObjectProperty reference patch sites and ownership flags.
    let mut owned = vec![false; n_objs];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_objs];
    // Per object: list of (relative_offset_within_prop_blob, target_old_obj_id)
    let mut patch_sites: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n_objs];

    for idx in 0..n_objs {
        let p0 = objs[idx].prop_start;
        let p1 = objs[idx].prop_end;
        let mut pr = Reader::new(data, p0);
        while pr.pos + 8 <= p1 {
            let (pn_idx, _) = pr.fname_idx()?;
            let pname = name_of(&names, pn_idx);
            if pname == "None" {
                break;
            }
            if OWN_PROPS.contains(&pname) {
                owned[idx] = true;
            }
            let (pt_idx, _) = pr.fname_idx()?;
            let ptype = name_of(&names, pt_idx);
            let size = pr.i32()? as usize;
            let _arr_idx = pr.i32()?;
            match ptype {
                "BoolProperty" => pr.skip(1)?,
                "ByteProperty" => {
                    let (en_idx, _) = pr.fname_idx()?;
                    if name_of(&names, en_idx) == "None" {
                        pr.skip(1)?;
                    } else {
                        pr.skip(8)?;
                    }
                }
                "StructProperty" => {
                    let _ = pr.fname_idx()?;
                    pr.skip(size)?;
                }
                "ArrayProperty" => {
                    let (et_idx, _) = pr.fname_idx()?;
                    let et = name_of(&names, et_idx);
                    let end = pr.pos + size;
                    if et == "ObjectProperty" && size >= 4 {
                        let cnt = pr.i32()? as usize;
                        for _ in 0..cnt {
                            if pr.pos + 4 > end {
                                break;
                            }
                            let ot = pr.i32()?;
                            if ot == 0 && pr.pos + 4 <= end {
                                let rel = pr.pos - p0;
                                let oid = pr.i32()?;
                                if oid >= 0 && (oid as usize) < n_objs {
                                    let target = oid as usize;
                                    patch_sites[idx].push((rel, target));
                                    adj[idx].push(target);
                                    adj[target].push(idx);
                                }
                            } else if ot == 1 {
                                let _ = pr.fstr()?;
                            } else {
                                break;
                            }
                        }
                    }
                    pr.pos = end;
                }
                "ObjectProperty" => {
                    let end = pr.pos + size;
                    if size >= 8 {
                        let ot = pr.i32()?;
                        if ot == 0 {
                            let rel = pr.pos - p0;
                            let oid = pr.i32()?;
                            if oid >= 0 && (oid as usize) < n_objs {
                                let target = oid as usize;
                                patch_sites[idx].push((rel, target));
                                adj[idx].push(target);
                                adj[target].push(idx);
                            }
                        }
                    }
                    pr.pos = end;
                }
                "IntProperty" if pname == "TargetingTeam" && size == 4 => {
                    let team = pr.i32()?;
                    if team >= 50000 {
                        owned[idx] = true;
                    }
                }
                _ => pr.skip(size)?,
            }
        }
    }

    Ok(Parsed { objects_count_pos, hib_off, name_off, prop_off, names, objs, owned, adj, patch_sites })
}

fn build_subset(data: &[u8], parsed: &Parsed, subset: &[usize]) -> Vec<u8> {
    let prefix = &data[..parsed.objects_count_pos];
    let hib_and_names = &data[parsed.hib_off..parsed.prop_off];
    let hib_len = parsed.name_off - parsed.hib_off;

    let mut remap = HashMap::with_capacity(subset.len());
    for (new_id, &old_id) in subset.iter().enumerate() {
        remap.insert(old_id, new_id as i32);
    }
    let hdr_bytes: usize = subset.iter().map(|&i| parsed.objs[i].hdr_end - parsed.objs[i].hdr_start).sum();
    let prop_bytes: usize = subset.iter().map(|&i| parsed.objs[i].prop_end - parsed.objs[i].prop_start).sum();
    let mut out = Vec::with_capacity(prefix.len() + 4 + hdr_bytes + hib_and_names.len() + prop_bytes);
    out.extend_from_slice(prefix);
    out.extend_from_slice(&(subset.len() as i32).to_le_bytes());

    let mut cur_poff: usize = 0;
    for &old_id in subset {
        let o = &parsed.objs[old_id];
        let base = out.len();
        out.extend_from_slice(&data[o.hdr_start..o.hdr_end]);
        let poff_rel = o.poff_pos - o.hdr_start;
        out[base + poff_rel..base + poff_rel + 4].copy_from_slice(&(cur_poff as i32).to_le_bytes());
        cur_poff += o.prop_end - o.prop_start;
    }

    let new_hib_off = out.len();
    let new_name_off = new_hib_off + hib_len;
    out.extend_from_slice(hib_and_names);
    let new_prop_off = out.len();

    // Patch top-level header offsets: +2 hib_off, +10 name_off, +14 prop_off.
    out[2..6].copy_from_slice(&(new_hib_off as i32).to_le_bytes());
    out[10..14].copy_from_slice(&(new_name_off as i32).to_le_bytes());
    out[14..18].copy_from_slice(&(new_prop_off as i32).to_le_bytes());

    for &old_id in subset {
        let o = &parsed.objs[old_id];
        let base = out.len();
        out.extend_from_slice(&data[o.prop_start..o.prop_end]);
        for &(rel, target_old) in &parsed.patch_sites[old_id] {
            let new_target = *remap.get(&target_old).expect("connected component closed");
            out[base + rel..base + rel + 4].copy_from_slice(&new_target.to_le_bytes());
        }
    }
    out
}

fn hash_str(s: &mut Sha256, v: &str) {
    s.update(&(v.len() as u32).to_le_bytes());
    s.update(v.as_bytes());
}

fn hash_identity(s: &mut Sha256, k: &ObjIdentity) {
    s.update(&k.guid);
    hash_str(s, &k.class_name);
    s.update(&k.is_item.to_le_bytes());
    s.update(&(k.onames.len() as u32).to_le_bytes());
    for (name, num) in &k.onames {
        hash_str(s, name);
        s.update(&num.to_le_bytes());
    }
    s.update(&k.from_df.to_le_bytes());
    s.update(&k.df_idx.to_le_bytes());
}

/// Content fingerprint for object `idx` invariant to `poff`, `NameTable` renumbering, and
/// object-table index shifts, while sensitive to any header, location, property, or trailing
/// custom-serialization byte change.
fn canonical_fingerprint(data: &[u8], parsed: &Parsed, idx: usize, keys: &[ObjIdentity]) -> [u8; 32] {
    let o = &parsed.objs[idx];
    let names = &parsed.names;
    let n_objs = parsed.objs.len();
    let mut s = Sha256::new();
    s.update(b"ark-obj-v1\0");
    hash_identity(&mut s, &keys[idx]);
    match &o.loc_bytes {
        Some(loc) => {
            s.update(&[1]);
            s.update(loc);
        }
        None => s.update(&[0]),
    }
    s.update(&o.unk.to_le_bytes());

    let p0 = o.prop_start;
    let p1 = o.prop_end;
    let mut pr = Reader::new(data, p0);
    while pr.pos + 8 <= p1 {
        let Ok((pn_idx, pn_num)) = pr.fname_idx() else { break };
        let pname = name_of(names, pn_idx);
        hash_str(&mut s, pname);
        s.update(&pn_num.to_le_bytes());
        if pname == "None" {
            break;
        }
        let Ok((pt_idx, pt_num)) = pr.fname_idx() else { break };
        let ptype = name_of(names, pt_idx);
        hash_str(&mut s, ptype);
        s.update(&pt_num.to_le_bytes());
        let Ok(size_i32) = pr.i32() else { break };
        let Ok(arr_idx) = pr.i32() else { break };
        let size = size_i32.max(0) as usize;
        s.update(&arr_idx.to_le_bytes());
        match ptype {
            "BoolProperty" => {
                if let Ok(b) = pr.bytes(1) {
                    s.update(b);
                } else {
                    break;
                }
            }
            "ByteProperty" => {
                let Ok((en_idx, en_num)) = pr.fname_idx() else { break };
                let en = name_of(names, en_idx);
                hash_str(&mut s, en);
                s.update(&en_num.to_le_bytes());
                if en == "None" {
                    if let Ok(b) = pr.bytes(1) {
                        s.update(b);
                    } else {
                        break;
                    }
                } else if let Ok((val_idx, val_num)) = pr.fname_idx() {
                    hash_str(&mut s, name_of(names, val_idx));
                    s.update(&val_num.to_le_bytes());
                } else {
                    break;
                }
            }
            "NameProperty" if size == 8 => {
                if let Ok((v_idx, v_num)) = pr.fname_idx() {
                    hash_str(&mut s, name_of(names, v_idx));
                    s.update(&v_num.to_le_bytes());
                } else {
                    break;
                }
            }
            "StructProperty" => {
                let Ok((st_idx, st_num)) = pr.fname_idx() else { break };
                hash_str(&mut s, name_of(names, st_idx));
                s.update(&st_num.to_le_bytes());
                s.update(&size_i32.to_le_bytes());
                if let Ok(b) = pr.bytes(size) {
                    s.update(b);
                } else {
                    break;
                }
            }
            "ObjectProperty" => {
                let end = (pr.pos + size).min(p1);
                if size >= 8
                    && let Ok(ot) = pr.i32()
                {
                    s.update(&ot.to_le_bytes());
                    if ot == 0
                        && let Ok(oid) = pr.i32()
                    {
                        if oid >= 0 && (oid as usize) < n_objs {
                            s.update(&[1]);
                            hash_identity(&mut s, &keys[oid as usize]);
                        } else {
                            s.update(&[0]);
                            s.update(&oid.to_le_bytes());
                        }
                    }
                }
                if pr.pos < end {
                    s.update(&data[pr.pos..end]);
                }
                pr.pos = end;
            }
            "ArrayProperty" => {
                let Ok((et_idx, et_num)) = pr.fname_idx() else { break };
                let et = name_of(names, et_idx);
                hash_str(&mut s, et);
                s.update(&et_num.to_le_bytes());
                let end = (pr.pos + size).min(p1);
                if et == "ObjectProperty" && size >= 4 {
                    if let Ok(cnt) = pr.i32() {
                        s.update(&cnt.to_le_bytes());
                        for _ in 0..cnt.max(0) as usize {
                            if pr.pos + 4 > end {
                                break;
                            }
                            let Ok(ot) = pr.i32() else { break };
                            s.update(&ot.to_le_bytes());
                            if ot == 0 && pr.pos + 4 <= end {
                                if let Ok(oid) = pr.i32() {
                                    if oid >= 0 && (oid as usize) < n_objs {
                                        s.update(&[1]);
                                        hash_identity(&mut s, &keys[oid as usize]);
                                    } else {
                                        s.update(&[0]);
                                        s.update(&oid.to_le_bytes());
                                    }
                                }
                            } else if ot == 1 {
                                if let Ok(path_s) = pr.fstr() {
                                    hash_str(&mut s, &path_s);
                                } else {
                                    break;
                                }
                            } else {
                                break;
                            }
                        }
                    }
                } else if et == "NameProperty" && size >= 4 {
                    if let Ok(cnt) = pr.i32() {
                        s.update(&cnt.to_le_bytes());
                        for _ in 0..cnt.max(0) as usize {
                            if pr.pos + 8 > end {
                                break;
                            }
                            if let Ok((v_idx, v_num)) = pr.fname_idx() {
                                hash_str(&mut s, name_of(names, v_idx));
                                s.update(&v_num.to_le_bytes());
                            } else {
                                break;
                            }
                        }
                    }
                }
                if pr.pos < end {
                    s.update(&data[pr.pos..end]);
                }
                pr.pos = end;
            }
            _ => {
                s.update(&size_i32.to_le_bytes());
                if let Ok(b) = pr.bytes(size) {
                    s.update(b);
                } else {
                    break;
                }
            }
        }
    }
    if pr.pos < p1 {
        s.update(b"tail\0");
        s.update(&data[pr.pos..p1]);
    }
    s.finish_bytes()
}

/// Pure in-memory binary diff of two SaveVersion 9 saves (`base_data` -> `new_data`).
/// Emits a self-contained SaveVersion 9 delta containing only added/changed objects, core world
/// singletons, and their closed `ObjectProperty` connected components.
pub fn diff_bytes(base_data: &[u8], new_data: &[u8]) -> Result<(Vec<u8>, DiffStats), String> {
    let base = parse(base_data)?;
    let new = parse(new_data)?;

    let base_keys: Vec<ObjIdentity> = base.objs.iter().map(ObjMeta::identity).collect();
    let new_keys: Vec<ObjIdentity> = new.objs.iter().map(ObjMeta::identity).collect();

    let mut base_counts: HashMap<&ObjIdentity, usize> = HashMap::with_capacity(base_keys.len());
    for k in &base_keys {
        *base_counts.entry(k).or_default() += 1;
    }
    let mut new_counts: HashMap<&ObjIdentity, usize> = HashMap::with_capacity(new_keys.len());
    for k in &new_keys {
        *new_counts.entry(k).or_default() += 1;
    }

    let mut base_fp: HashMap<&ObjIdentity, [u8; 32]> = HashMap::with_capacity(base_keys.len());
    for (i, k) in base_keys.iter().enumerate() {
        if base_counts[k] == 1 {
            base_fp.insert(k, canonical_fingerprint(base_data, &base, i, &base_keys));
        }
    }

    let n_new = new.objs.len();
    let mut is_delta = vec![false; n_new];
    let mut unchanged_objects = 0usize;
    let mut changed_objects = 0usize;
    let mut added_objects = 0usize;

    for i in 0..n_new {
        let k = &new_keys[i];
        let in_base = base_counts.get(k).copied().unwrap_or(0);
        if is_world_singleton_class(&new.objs[i].class_name) {
            is_delta[i] = true;
            if in_base > 0 {
                changed_objects += 1;
            } else {
                added_objects += 1;
            }
        } else if in_base == 0 {
            is_delta[i] = true;
            added_objects += 1;
        } else if in_base > 1 || new_counts[k] > 1 {
            // Ambiguous duplicate identity: always include safely so no change can ever be missed.
            is_delta[i] = true;
            changed_objects += 1;
        } else {
            let nfp = canonical_fingerprint(new_data, &new, i, &new_keys);
            if base_fp.get(k) != Some(&nfp) {
                is_delta[i] = true;
                changed_objects += 1;
            } else {
                unchanged_objects += 1;
            }
        }
    }

    let deleted_objects = base_keys
        .iter()
        .filter(|k| !new_counts.contains_key(*k))
        .count();

    // Flood-fill ObjectProperty connected components so ZERO references dangle outside delta.ark.
    let mut stack: Vec<usize> = (0..n_new).filter(|&i| is_delta[i]).collect();
    while let Some(u) = stack.pop() {
        for &v in &new.adj[u] {
            if !is_delta[v] {
                is_delta[v] = true;
                stack.push(v);
            }
        }
    }

    let delta_ids: Vec<usize> = (0..n_new).filter(|&i| is_delta[i]).collect();
    let delta = build_subset(new_data, &new, &delta_ids);
    let stats = DiffStats {
        total_objects: n_new,
        unchanged_objects,
        changed_objects,
        added_objects,
        deleted_objects,
        delta_objects: delta_ids.len(),
        delta_bytes: delta.len(),
    };
    Ok((delta, stats))
}

fn split_bytes_opts(data: &[u8], build_warm: bool, build_delta: bool) -> Result<(Option<Vec<u8>>, Option<Vec<u8>>, SplitStats), String> {
    let parsed = parse(data)?;
    let n_objs = parsed.objs.len();

    let (is_warm, is_delta) = classify(&parsed.objs, &parsed.owned, &parsed.adj);
    let warm_ids: Vec<usize> = (0..n_objs).filter(|&i| is_warm[i]).collect();
    let delta_ids: Vec<usize> = (0..n_objs).filter(|&i| is_delta[i]).collect();

    let warm = build_warm.then(|| build_subset(data, &parsed, &warm_ids));
    let delta = build_delta.then(|| build_subset(data, &parsed, &delta_ids));
    let stats = SplitStats {
        total_objects: n_objs,
        warm_objects: warm_ids.len(),
        delta_objects: delta_ids.len(),
        delta_bytes: delta.as_ref().map_or(0, Vec::len),
    };
    Ok((warm, delta, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_fstr(buf: &mut Vec<u8>, s: &str) {
        if s.is_empty() {
            buf.extend_from_slice(&0i32.to_le_bytes());
        } else {
            let len = (s.len() + 1) as i32;
            buf.extend_from_slice(&len.to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
    }

    fn push_fname(buf: &mut Vec<u8>, idx: i32) {
        buf.extend_from_slice(&idx.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
    }

    fn build_synthetic_v9() -> Vec<u8> {
        // Names (1-based):
        // 1: None, 2: ObjectProperty, 3: IntProperty, 4: ArrayProperty
        // 5: Dodo_Character_BP_C, 6: DinoCharacterStatusComponent_BP_Dodo_C
        // 7: PlayerPawnTest_Male_C, 8: ShooterGameState
        // 9: MyCharacterStatusComponent, 10: TargetingTeam, 11: LinkedObjs
        let names = [
            "None",
            "ObjectProperty",
            "IntProperty",
            "ArrayProperty",
            "Dodo_Character_BP_C",
            "DinoCharacterStatusComponent_BP_Dodo_C",
            "PlayerPawnTest_Male_C",
            "ShooterGameState",
            "MyCharacterStatusComponent",
            "TargetingTeam",
            "LinkedObjs",
        ];

        // 6 objects:
        // 0: Wild Dodo -> refs obj 1 (its status component), TargetingTeam=2
        // 1: Wild Dodo status component
        // 2: Tamed Dodo -> refs obj 3 (its status component), TargetingTeam=50001
        // 3: Tamed Dodo status component
        // 4: PlayerPawnTest_Male_C -> ArrayProperty<ObjectProperty> refs obj 2
        // 5: ShooterGameState (core world singleton -> included in BOTH warm and delta)
        let mut prop_blobs: Vec<Vec<u8>> = Vec::new();
        {
            // Obj 0: Wild Dodo
            let mut b = Vec::new();
            push_fname(&mut b, 9); // MyCharacterStatusComponent
            push_fname(&mut b, 2); // ObjectProperty
            b.extend_from_slice(&8i32.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes()); // ot=0 (object id)
            b.extend_from_slice(&1i32.to_le_bytes()); // target=1
            push_fname(&mut b, 10); // TargetingTeam
            push_fname(&mut b, 3); // IntProperty
            b.extend_from_slice(&4i32.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
            b.extend_from_slice(&2i32.to_le_bytes()); // wild team < 50000
            push_fname(&mut b, 1); // None
            prop_blobs.push(b);
        }
        {
            // Obj 1: Wild Dodo status
            let mut b = Vec::new();
            push_fname(&mut b, 1);
            prop_blobs.push(b);
        }
        {
            // Obj 2: Tamed Dodo
            let mut b = Vec::new();
            push_fname(&mut b, 9);
            push_fname(&mut b, 2);
            b.extend_from_slice(&8i32.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
            b.extend_from_slice(&3i32.to_le_bytes()); // target=3
            push_fname(&mut b, 10);
            push_fname(&mut b, 3);
            b.extend_from_slice(&4i32.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
            b.extend_from_slice(&50001i32.to_le_bytes()); // player tribe!
            push_fname(&mut b, 1);
            prop_blobs.push(b);
        }
        {
            // Obj 3: Tamed Dodo status
            let mut b = Vec::new();
            push_fname(&mut b, 1);
            prop_blobs.push(b);
        }
        {
            // Obj 4: PlayerPawn -> ArrayProperty<ObjectProperty> pointing to obj 2
            let mut b = Vec::new();
            push_fname(&mut b, 11); // LinkedObjs
            push_fname(&mut b, 4); // ArrayProperty
            b.extend_from_slice(&12i32.to_le_bytes()); // 4 (count) + 8 (ot + oid)
            b.extend_from_slice(&0i32.to_le_bytes());
            push_fname(&mut b, 2); // elem type ObjectProperty
            b.extend_from_slice(&1i32.to_le_bytes()); // count = 1
            b.extend_from_slice(&0i32.to_le_bytes()); // ot = 0
            b.extend_from_slice(&2i32.to_le_bytes()); // target = 2
            push_fname(&mut b, 1);
            prop_blobs.push(b);
        }
        {
            // Obj 5: ShooterGameState
            let mut b = Vec::new();
            push_fname(&mut b, 1);
            prop_blobs.push(b);
        }

        let classes = [5i32, 6, 5, 6, 7, 8];
        let mut out = Vec::new();
        out.extend_from_slice(&SAVE_V9.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes()); // +2 hib_off placeholder
        out.extend_from_slice(&0i32.to_le_bytes()); // +6 should_hib
        out.extend_from_slice(&0i32.to_le_bytes()); // +10 name_off placeholder
        out.extend_from_slice(&0i32.to_le_bytes()); // +14 prop_off placeholder
        out.extend_from_slice(&[0u8; 8]); // game_time, save_count
        out.extend_from_slice(&0i32.to_le_bytes()); // n_df
        out.extend_from_slice(&0i32.to_le_bytes()); // n_emb
        out.extend_from_slice(&0i32.to_le_bytes()); // n_dfm
        out.extend_from_slice(&(classes.len() as i32).to_le_bytes());

        let mut cur_poff = 0i32;
        for (i, &cls) in classes.iter().enumerate() {
            out.extend_from_slice(&[0u8; 16]); // GUID
            push_fname(&mut out, cls);
            out.extend_from_slice(&0i32.to_le_bytes()); // is_item
            out.extend_from_slice(&0i32.to_le_bytes()); // n_onames
            out.extend_from_slice(&0i32.to_le_bytes()); // from_df
            out.extend_from_slice(&0i32.to_le_bytes()); // df_idx
            out.extend_from_slice(&0i32.to_le_bytes()); // has_loc
            out.extend_from_slice(&cur_poff.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes()); // unk
            cur_poff += prop_blobs[i].len() as i32;
        }

        let hib_off = out.len() as i32;
        out.extend_from_slice(&[0u8; 16]); // empty hibernation footer
        let name_off = out.len() as i32;
        out.extend_from_slice(&(names.len() as i32).to_le_bytes());
        for n in names {
            push_fstr(&mut out, n);
        }
        let prop_off = out.len() as i32;
        for b in prop_blobs {
            out.extend_from_slice(&b);
        }

        out[2..6].copy_from_slice(&hib_off.to_le_bytes());
        out[10..14].copy_from_slice(&name_off.to_le_bytes());
        out[14..18].copy_from_slice(&prop_off.to_le_bytes());
        out
    }

    #[test]
    fn overlap_classes_reports_only_shared_singletons() {
        let save = build_synthetic_v9();
        assert_eq!(overlap_classes(&save), std::collections::BTreeMap::from([("ShooterGameState".to_string(), 1)]));
    }

    #[test]
    fn splits_wild_from_tamed_and_remaps_refs() {
        let save = build_synthetic_v9();
        let (warm, delta, stats) = split_bytes(&save).expect("split synthetic v9");
        assert_eq!(stats.total_objects, 6);
        assert_eq!(stats.warm_objects, 3); // wild dodo + status + ShooterGameState singleton
        assert_eq!(stats.delta_objects, 4); // tamed dodo + status + player pawn + ShooterGameState

        // Re-splitting warm and delta must succeed (proves valid v9 header offsets).
        let (_, _, ws) = split_bytes(&warm).expect("re-parse warm");
        assert_eq!((ws.total_objects, ws.warm_objects, ws.delta_objects), (3, 3, 1));
        let (_, _, ds) = split_bytes(&delta).expect("re-parse delta");
        assert_eq!((ds.total_objects, ds.warm_objects, ds.delta_objects), (4, 1, 4));

        // Verify ObjectProperty remapping inside delta:
        // Tamed Dodo (old 2 -> new 0) must now point to status (old 3 -> new 1);
        // PlayerPawn (old 4 -> new 2) ArrayProperty must now point to Tamed Dodo (old 2 -> new 0).
        let prop_off = i32::from_le_bytes(delta[14..18].try_into().unwrap()) as usize;
        // Delta obj 0 prop blob: 8(name)+8(type)+8(sz+idx)+4(ot=0)+4(oid) -> oid at prop_off + 28
        let tamed_status_ref = i32::from_le_bytes(delta[prop_off + 28..prop_off + 32].try_into().unwrap());
        assert_eq!(tamed_status_ref, 1);
    }

    struct SynthObj {
        guid: [u8; 16],
        class_idx: i32,
        oname_idx: i32,
        loc: Option<[f32; 6]>,
        props: Vec<u8>,
    }

    fn build_custom_v9(names: &[&str], objs: &[SynthObj]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&SAVE_V9.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes()); // +2 hib_off
        out.extend_from_slice(&0i32.to_le_bytes()); // +6 should_hib
        out.extend_from_slice(&0i32.to_le_bytes()); // +10 name_off
        out.extend_from_slice(&0i32.to_le_bytes()); // +14 prop_off
        out.extend_from_slice(&[0u8; 8]); // game_time, save_count
        out.extend_from_slice(&0i32.to_le_bytes()); // n_df
        out.extend_from_slice(&0i32.to_le_bytes()); // n_emb
        out.extend_from_slice(&0i32.to_le_bytes()); // n_dfm
        out.extend_from_slice(&(objs.len() as i32).to_le_bytes());

        let mut cur_poff = 0i32;
        for o in objs {
            out.extend_from_slice(&o.guid);
            push_fname(&mut out, o.class_idx);
            out.extend_from_slice(&0i32.to_le_bytes()); // is_item
            out.extend_from_slice(&1i32.to_le_bytes()); // n_onames = 1
            push_fname(&mut out, o.oname_idx);
            out.extend_from_slice(&0i32.to_le_bytes()); // from_df
            out.extend_from_slice(&0i32.to_le_bytes()); // df_idx
            if let Some(loc) = o.loc {
                out.extend_from_slice(&1i32.to_le_bytes());
                for f in loc {
                    out.extend_from_slice(&f.to_le_bytes());
                }
            } else {
                out.extend_from_slice(&0i32.to_le_bytes());
            }
            out.extend_from_slice(&cur_poff.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes()); // unk
            cur_poff += o.props.len() as i32;
        }

        let hib_off = out.len() as i32;
        out.extend_from_slice(&[0u8; 16]);
        let name_off = out.len() as i32;
        out.extend_from_slice(&(names.len() as i32).to_le_bytes());
        for n in names {
            push_fstr(&mut out, n);
        }
        let prop_off = out.len() as i32;
        for o in objs {
            out.extend_from_slice(&o.props);
        }
        out[2..6].copy_from_slice(&hib_off.to_le_bytes());
        out[10..14].copy_from_slice(&name_off.to_le_bytes());
        out[14..18].copy_from_slice(&prop_off.to_le_bytes());
        out
    }

    fn int_prop_blob(none_idx: i32, prop_idx: i32, int_type_idx: i32, val: i32) -> Vec<u8> {
        let mut b = Vec::new();
        push_fname(&mut b, prop_idx);
        push_fname(&mut b, int_type_idx);
        b.extend_from_slice(&4i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&val.to_le_bytes());
        push_fname(&mut b, none_idx);
        b
    }

    fn obj_ref_prop_blob(none_idx: i32, prop_idx: i32, obj_type_idx: i32, target_oid: i32) -> Vec<u8> {
        let mut b = Vec::new();
        push_fname(&mut b, prop_idx);
        push_fname(&mut b, obj_type_idx);
        b.extend_from_slice(&8i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes()); // ot = 0
        b.extend_from_slice(&target_oid.to_le_bytes());
        push_fname(&mut b, none_idx);
        b
    }

    #[test]
    fn binary_diff_skips_unchanged_actors_and_emits_only_changed_added_and_connected_components() {
        // Names (1-based):
        // 1: None, 2: ObjectProperty, 3: IntProperty
        // 4: StructureWall_C, 5: Dodo_Character_BP_C, 6: DinoCharacterStatusComponent_BP_Dodo_C
        // 7: PlayerPawnTest_Male_C, 8: ShooterGameState, 9: Health, 10: MyStatus
        // 11..17: unique actor names
        let names = [
            "None",
            "ObjectProperty",
            "IntProperty",
            "StructureWall_C",
            "Dodo_Character_BP_C",
            "DinoCharacterStatusComponent_BP_Dodo_C",
            "PlayerPawnTest_Male_C",
            "ShooterGameState",
            "Health",
            "MyStatus",
            "Wall_Unchanged_1",
            "Tame_Unchanged_1",
            "Tame_Unchanged_Status_1",
            "Player_Moved_1",
            "GameState_0",
            "Wall_Deleted_1",
            "Wall_Added_1",
        ];

        let mut none_only = Vec::new();
        push_fname(&mut none_only, 1);

        // Base save: 6 objects:
        // 0: Wall_Unchanged_1 (unchanged)
        // 1: Tame_Unchanged_1 -> refs obj 2 (unchanged)
        // 2: Tame_Unchanged_Status_1 (unchanged)
        // 3: Player_Moved_1 (location will change in new save)
        // 4: GameState_0 (world singleton -> always refreshed)
        // 5: Wall_Deleted_1 (deleted in new save)
        let base_objs = vec![
            SynthObj { guid: [1; 16], class_idx: 4, oname_idx: 11, loc: Some([10.0, 20.0, 30.0, 0.0, 0.0, 0.0]), props: int_prop_blob(1, 9, 3, 1000) },
            SynthObj { guid: [2; 16], class_idx: 5, oname_idx: 12, loc: Some([1.0, 2.0, 3.0, 0.0, 0.0, 0.0]), props: obj_ref_prop_blob(1, 10, 2, 2) },
            SynthObj { guid: [3; 16], class_idx: 6, oname_idx: 13, loc: None, props: int_prop_blob(1, 9, 3, 500) },
            SynthObj { guid: [4; 16], class_idx: 7, oname_idx: 14, loc: Some([50.0, 60.0, 70.0, 0.0, 0.0, 0.0]), props: int_prop_blob(1, 9, 3, 100) },
            SynthObj { guid: [5; 16], class_idx: 8, oname_idx: 15, loc: None, props: none_only.clone() },
            SynthObj { guid: [6; 16], class_idx: 4, oname_idx: 16, loc: Some([99.0, 0.0, 0.0, 0.0, 0.0, 0.0]), props: int_prop_blob(1, 9, 3, 250) },
        ];
        let base = build_custom_v9(&names, &base_objs);

        // Identical save diff: ONLY ShooterGameState should be emitted; all 5 other objects skipped.
        let (same_delta, same_stats) = diff_bytes(&base, &base).expect("diff identical");
        assert_eq!(same_stats.total_objects, 6);
        assert_eq!(same_stats.unchanged_objects, 5);
        assert_eq!(same_stats.delta_objects, 1);
        assert_eq!(same_stats.deleted_objects, 0);
        let same_parsed = parse(&same_delta).expect("re-parse identical delta");
        assert_eq!(same_parsed.objs.len(), 1);
        assert_eq!(same_parsed.objs[0].class_name, "ShooterGameState");

        // Post-warmup save:
        // - Brand new Wall_Added_1 inserted at index 0 (SHIFTS all subsequent object indices by +1!)
        // - Wall_Unchanged_1 at index 1 (unchanged despite shifted index)
        // - Tame_Unchanged_1 at index 2 -> refs obj 3 (unchanged despite ObjectProperty oid 2 -> 3!)
        // - Tame_Unchanged_Status_1 at index 3 (unchanged)
        // - Player_Moved_1 at index 4 (moved to x=55.0 -> changed!)
        // - GameState_0 at index 5 (singleton -> always included)
        // - Wall_Deleted_1 removed (deleted_objects == 1)
        let new_objs = vec![
            SynthObj { guid: [7; 16], class_idx: 4, oname_idx: 17, loc: Some([5.0, 5.0, 5.0, 0.0, 0.0, 0.0]), props: int_prop_blob(1, 9, 3, 1000) },
            SynthObj { guid: [1; 16], class_idx: 4, oname_idx: 11, loc: Some([10.0, 20.0, 30.0, 0.0, 0.0, 0.0]), props: int_prop_blob(1, 9, 3, 1000) },
            SynthObj { guid: [2; 16], class_idx: 5, oname_idx: 12, loc: Some([1.0, 2.0, 3.0, 0.0, 0.0, 0.0]), props: obj_ref_prop_blob(1, 10, 2, 3) },
            SynthObj { guid: [3; 16], class_idx: 6, oname_idx: 13, loc: None, props: int_prop_blob(1, 9, 3, 500) },
            SynthObj { guid: [4; 16], class_idx: 7, oname_idx: 14, loc: Some([55.0, 60.0, 70.0, 0.0, 0.0, 0.0]), props: int_prop_blob(1, 9, 3, 100) },
            SynthObj { guid: [5; 16], class_idx: 8, oname_idx: 15, loc: None, props: none_only },
        ];
        let post = build_custom_v9(&names, &new_objs);

        let (delta, stats) = diff_bytes(&base, &post).expect("diff post-warmup");
        assert_eq!(stats.total_objects, 6);
        assert_eq!(stats.unchanged_objects, 3, "Wall_Unchanged + Tame_Unchanged + its Status must be skipped even after index shift");
        assert_eq!(stats.added_objects, 1, "Wall_Added_1");
        assert_eq!(stats.changed_objects, 2, "Player_Moved_1 + GameState_0");
        assert_eq!(stats.deleted_objects, 1, "Wall_Deleted_1");
        assert_eq!(stats.delta_objects, 3);

        // Round-trip: delta must parse cleanly as a valid SaveVersion 9 save containing only the 3 objects.
        let parsed_delta = parse(&delta).expect("re-parse diff delta");
        let delta_onames: Vec<&str> = parsed_delta.objs.iter().map(|o| o.onames[0].0.as_str()).collect();
        assert_eq!(delta_onames, vec!["Wall_Added_1", "Player_Moved_1", "GameState_0"]);

        // File-level round-trip (`is_v9_save` + `diff_save`).
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("ark-diff-test-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base_p = dir.join("warm.ark");
        let post_p = dir.join("fresh.ark");
        let delta_p = dir.join("delta.ark");
        std::fs::write(&base_p, &base).unwrap();
        std::fs::write(&post_p, &post).unwrap();
        assert!(is_v9_save(&base_p));
        let fstats = diff_save(&base_p, &post_p, &delta_p).expect("diff_save on disk");
        assert_eq!(fstats.delta_objects, 3);
        assert!(is_v9_save(&delta_p));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
