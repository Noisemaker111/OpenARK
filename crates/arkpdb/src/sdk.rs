//! Fast cached ARK SDK type index (`.sdkidx`) and `pdbscan sdk` commands (`dump`, `diff`, `search-field`).
use crate::codec::{write_str, write_u32, write_u64, Cursor};
use crate::scan::{hex_short, index_dir, pdb_fingerprint};
use crate::types::{read_raw_tpi, Types};
use pdb::{TypeData, PDB};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const MAGIC: &[u8; 8] = b"ARKSDK01";
const VERSION: u32 = 1;

/// Curated core ARK SDK classes dumped when `pdbscan <client|server> sdk dump` is run
/// without a `--class` filter (~45 classes across engine, gameplay, UI, and networking).
pub const CORE_SDK_CLASSES: &[&str] = &[
    // Engine / Core
    "UObjectBase",
    "UObject",
    "UWorld",
    "ULevel",
    "UEngine",
    "UGameEngine",
    "UGameViewportClient",
    "UPlayer",
    "ULocalPlayer",
    // Actors & Components
    "AActor",
    "APawn",
    "ACharacter",
    "AController",
    "APlayerController",
    "APlayerState",
    "AWorldSettings",
    "AHUD",
    "USceneComponent",
    "UPrimitiveComponent",
    "UCapsuleComponent",
    "USkinnedMeshComponent",
    "USkeletalMeshComponent",
    "UCharacterMovementComponent",
    // ARK Characters, Dinos, World & Game
    "APrimalCharacter",
    "APrimalDinoCharacter",
    "AShooterCharacter",
    "ABasePlayerController",
    "AShooterPlayerController",
    "AShooterPlayerState",
    "AShooterGameMode",
    "AShooterGameState",
    "ADayCycleManager",
    "APrimalWorldSettings",
    "ANPCZoneManager",
    "ABiomeZoneVolume",
    // Stats, Inventory, Items, Weapons & Game Data
    "UPrimalCharacterStatusComponent",
    "UPrimalInventoryComponent",
    "UPrimalItem",
    "UPrimalGameData",
    "AShooterWeapon",
    "FPrimalItemQuality",
    "FTribeData",
    // Structures
    "APrimalStructure",
    "APrimalStructureItemContainer",
    "APrimalStructureBed",
    // UI, HUD, Canvas & Preview
    "AShooterHUD",
    "UCanvas",
    "UPreviewImage",
    "UPrimalUI",
    "UUI_Hub",
    "UUI_Inventory",
    "UUI_MapMarkersEntry",
    // Networking
    "UNetDriver",
    "UNetConnection",
    "UActorChannel",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdkBase {
    pub offset: u32,
    pub class_name: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdkField {
    pub offset: u64,
    pub size: u64,
    pub name: u32,
    pub ty_name: u32,
    pub bit_pos: u8,
    pub bit_len: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdkVMethod {
    pub slot: u32,
    pub name: u32,
    pub signature: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdkClass {
    pub name: u32,
    pub size: u64,
    pub bases_start: u32,
    pub bases_len: u32,
    pub fields_start: u32,
    pub fields_len: u32,
    pub virtuals_start: u32,
    pub virtuals_len: u32,
}

pub struct SdkIndex {
    pub pdb_fp: [u8; 16],
    pub strings: Vec<String>,
    /// Sorted lexicographically by class name (`self.str(c.name)`).
    pub classes: Vec<SdkClass>,
    pub bases: Vec<SdkBase>,
    pub fields: Vec<SdkField>,
    pub virtuals: Vec<SdkVMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedField {
    pub owner: String,
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub ty_name: String,
    pub bitfield: Option<(u8, u8)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedVMethod {
    pub slot: u32,
    pub owner: String,
    pub name: String,
    pub signature: String,
}

#[derive(Clone, Debug)]
pub struct ResolvedClass {
    pub name: String,
    pub size: u64,
    /// Primary inheritance chain from this class up to root base (following offset-0 bases).
    pub inheritance: Vec<String>,
    /// Direct base classes with their byte offsets.
    pub bases: Vec<(u32, String)>,
    pub fields: Vec<ResolvedField>,
    pub virtuals: Vec<ResolvedVMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldHit {
    pub class_name: String,
    pub field_name: String,
    pub offset: u64,
    pub size: u64,
    pub ty_name: String,
    pub bitfield: Option<(u8, u8)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldDiffKind {
    Identical,
    Shifted {
        left_offset: u64,
        right_offset: u64,
        delta: i64,
        left_size: u64,
        right_size: u64,
        left_type: String,
        right_type: String,
    },
    Changed {
        offset: u64,
        left_size: u64,
        right_size: u64,
        left_type: String,
        right_type: String,
        left_bitfield: Option<(u8, u8)>,
        right_bitfield: Option<(u8, u8)>,
    },
    LeftOnly {
        offset: u64,
        size: u64,
        ty_name: String,
        bitfield: Option<(u8, u8)>,
    },
    RightOnly {
        offset: u64,
        size: u64,
        ty_name: String,
        bitfield: Option<(u8, u8)>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDiffEntry {
    pub owner: String,
    pub name: String,
    pub kind: FieldDiffKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VMethodDiffEntry {
    Shifted {
        name: String,
        owner: String,
        left_slot: u32,
        right_slot: u32,
        delta: i64,
    },
    LeftOnly {
        slot: u32,
        owner: String,
        name: String,
        signature: String,
    },
    RightOnly {
        slot: u32,
        owner: String,
        name: String,
        signature: String,
    },
}

#[derive(Clone, Debug)]
pub struct ClassDiff {
    pub class_name: String,
    pub left_label: String,
    pub right_label: String,
    pub left_size: u64,
    pub right_size: u64,
    pub left_inheritance: Vec<String>,
    pub right_inheritance: Vec<String>,
    pub identical_fields: usize,
    pub shifted_fields: usize,
    pub changed_fields: usize,
    pub left_only_fields: usize,
    pub right_only_fields: usize,
    pub fields: Vec<FieldDiffEntry>,
    pub identical_virtuals: usize,
    pub virtuals: Vec<VMethodDiffEntry>,
}

struct Interner {
    map: HashMap<String, u32>,
    strings: Vec<String>,
}

impl Interner {
    fn new() -> Self {
        Self { map: HashMap::new(), strings: Vec::new() }
    }

    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.map.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.map.insert(s.to_string(), id);
        id
    }
}

impl SdkIndex {
    pub fn str(&self, id: u32) -> &str {
        self.strings.get(id as usize).map(String::as_str).unwrap_or("")
    }

    pub fn class_bases(&self, cid: usize) -> &[SdkBase] {
        let c = &self.classes[cid];
        let s = c.bases_start as usize;
        &self.bases[s..s + c.bases_len as usize]
    }

    pub fn class_fields(&self, cid: usize) -> &[SdkField] {
        let c = &self.classes[cid];
        let s = c.fields_start as usize;
        &self.fields[s..s + c.fields_len as usize]
    }

    pub fn class_virtuals(&self, cid: usize) -> &[SdkVMethod] {
        let c = &self.classes[cid];
        let s = c.virtuals_start as usize;
        &self.virtuals[s..s + c.virtuals_len as usize]
    }

    /// Exact binary search lookup for a class/struct name.
    pub fn class_by_name(&self, name: &str) -> Option<usize> {
        self.classes
            .binary_search_by(|c| self.str(c.name).cmp(name))
            .ok()
    }

    /// Lookup a class by exact name, then UE prefix fallback (`A`/`U`/`F`/`S`/`I`).
    pub fn find_class(&self, name: &str) -> Option<usize> {
        if let Some(id) = self.class_by_name(name) {
            return Some(id);
        }
        for prefix in ["A", "U", "F", "S", "I"] {
            let cand = format!("{prefix}{name}");
            if let Some(id) = self.class_by_name(&cand) {
                return Some(id);
            }
        }
        None
    }

    /// Match either a single exact class (or UE prefix fallback) or all classes containing `filter` (case-insensitive).
    pub fn match_classes(&self, filter: &str) -> Vec<usize> {
        if let Some(id) = self.find_class(filter) {
            return vec![id];
        }
        let fl = filter.to_ascii_lowercase();
        let mut out: Vec<usize> = self
            .classes
            .iter()
            .enumerate()
            .filter(|(_, c)| self.str(c.name).to_ascii_lowercase().contains(&fl))
            .map(|(i, _)| i)
            .collect();
        out.sort_by(|&a, &b| {
            let an = self.str(self.classes[a].name);
            let bn = self.str(self.classes[b].name);
            let a_prefix = an.to_ascii_lowercase().starts_with(&fl);
            let b_prefix = bn.to_ascii_lowercase().starts_with(&fl);
            b_prefix.cmp(&a_prefix).then(an.len().cmp(&bn.len())).then(an.cmp(bn))
        });
        out
    }

    /// Reconstruct full class layout (inheritance chain, fields, and vtable slots) from the index.
    pub fn resolve_class(&self, cid: usize, direct_only: bool) -> ResolvedClass {
        let c = &self.classes[cid];
        let name = self.str(c.name).to_string();

        let bases: Vec<(u32, String)> = self
            .class_bases(cid)
            .iter()
            .map(|b| (b.offset, self.str(b.class_name).to_string()))
            .collect();

        // Primary inheritance chain following offset-0 bases.
        let mut inheritance = vec![name.clone()];
        let mut cur = cid;
        let mut chain_seen = HashSet::new();
        chain_seen.insert(cid);
        while let Some(primary) = self.class_bases(cur).iter().find(|b| b.offset == 0) {
            let bname = self.str(primary.class_name);
            inheritance.push(bname.to_string());
            match self.class_by_name(bname) {
                Some(bid) if chain_seen.insert(bid) => cur = bid,
                _ => break,
            }
        }

        // Fields (direct or full inherited).
        let mut fields = Vec::new();
        if direct_only {
            for f in self.class_fields(cid) {
                fields.push(ResolvedField {
                    owner: name.clone(),
                    name: self.str(f.name).to_string(),
                    offset: f.offset,
                    size: f.size,
                    ty_name: self.str(f.ty_name).to_string(),
                    bitfield: (f.bit_len > 0).then_some((f.bit_pos, f.bit_len)),
                });
            }
        } else {
            let mut visited = HashSet::new();
            self.collect_fields(cid, 0, &mut visited, &mut fields);
        }
        fields.sort_by(|a, b| {
            a.offset
                .cmp(&b.offset)
                .then(a.bitfield.map(|x| x.0).unwrap_or(0).cmp(&b.bitfield.map(|x| x.0).unwrap_or(0)))
                .then(a.name.cmp(&b.name))
        });

        // Virtuals across primary base chain (or direct if direct_only).
        let mut vmap: BTreeMap<u32, ResolvedVMethod> = BTreeMap::new();
        if direct_only {
            for m in self.class_virtuals(cid) {
                vmap.insert(
                    m.slot,
                    ResolvedVMethod {
                        slot: m.slot,
                        owner: name.clone(),
                        name: self.str(m.name).to_string(),
                        signature: self.str(m.signature).to_string(),
                    },
                );
            }
        } else {
            let mut vseen = HashSet::new();
            self.collect_virtuals(cid, &mut vseen, &mut vmap);
        }
        let virtuals = vmap.into_values().collect();

        ResolvedClass { name, size: c.size, inheritance, bases, fields, virtuals }
    }

    fn collect_fields(
        &self,
        cid: usize,
        base_off: u64,
        visited: &mut HashSet<(usize, u64)>,
        out: &mut Vec<ResolvedField>,
    ) {
        if !visited.insert((cid, base_off)) {
            return;
        }
        for b in self.class_bases(cid) {
            if let Some(bid) = self.class_by_name(self.str(b.class_name)) {
                self.collect_fields(bid, base_off + b.offset as u64, visited, out);
            }
        }
        let owner = self.str(self.classes[cid].name);
        for f in self.class_fields(cid) {
            out.push(ResolvedField {
                owner: owner.to_string(),
                name: self.str(f.name).to_string(),
                offset: base_off + f.offset,
                size: f.size,
                ty_name: self.str(f.ty_name).to_string(),
                bitfield: (f.bit_len > 0).then_some((f.bit_pos, f.bit_len)),
            });
        }
    }

    fn collect_virtuals(
        &self,
        cid: usize,
        visited: &mut HashSet<usize>,
        out: &mut BTreeMap<u32, ResolvedVMethod>,
    ) {
        if !visited.insert(cid) {
            return;
        }
        for b in self.class_bases(cid) {
            if b.offset == 0 {
                if let Some(bid) = self.class_by_name(self.str(b.class_name)) {
                    self.collect_virtuals(bid, visited, out);
                }
            }
        }
        let owner = self.str(self.classes[cid].name);
        for m in self.class_virtuals(cid) {
            out.insert(
                m.slot,
                ResolvedVMethod {
                    slot: m.slot,
                    owner: owner.to_string(),
                    name: self.str(m.name).to_string(),
                    signature: self.str(m.signature).to_string(),
                },
            );
        }
    }

    /// Instant cross-class field search over all indexed classes.
    /// Supports both `<pattern>` and `<ClassFilter>::<FieldPattern>`.
    pub fn search_fields(&self, pattern: &str, class_filter: Option<&str>) -> Vec<FieldHit> {
        let (eff_class, eff_field) = match (class_filter, pattern.rsplit_once("::")) {
            (None, Some((c, f))) if !c.is_empty() && !f.is_empty() => (Some(c), f),
            (cf, _) => (cf, pattern),
        };
        let fl = eff_field.to_ascii_lowercase();
        let cl = eff_class.map(|c| c.to_ascii_lowercase());

        // Pre-filter unique interned strings once (0 allocations per field scan).
        let mut field_match = vec![0u8; self.strings.len()];
        for (sid, s) in self.strings.iter().enumerate() {
            let sl = s.to_ascii_lowercase();
            if sl == fl {
                field_match[sid] = 3; // exact
            } else if sl.starts_with(&fl) {
                field_match[sid] = 2; // prefix
            } else if sl.contains(&fl) {
                field_match[sid] = 1; // substring
            }
        }

        let mut ranked: Vec<(u8, FieldHit)> = Vec::new();
        for (cid, c) in self.classes.iter().enumerate() {
            let cname = self.str(c.name);
            if let Some(ref clf) = cl {
                if !cname.to_ascii_lowercase().contains(clf.as_str()) {
                    continue;
                }
            }
            for f in self.class_fields(cid) {
                let rank = field_match[f.name as usize];
                if rank == 0 {
                    continue;
                }
                ranked.push((
                    rank,
                    FieldHit {
                        class_name: cname.to_string(),
                        field_name: self.str(f.name).to_string(),
                        offset: f.offset,
                        size: f.size,
                        ty_name: self.str(f.ty_name).to_string(),
                        bitfield: (f.bit_len > 0).then_some((f.bit_pos, f.bit_len)),
                    },
                ));
            }
        }

        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(a.1.class_name.cmp(&b.1.class_name))
                .then(a.1.offset.cmp(&b.1.offset))
                .then(a.1.field_name.cmp(&b.1.field_name))
        });
        ranked.into_iter().map(|(_, h)| h).collect()
    }

    /// Build an `SdkIndex` from an already-parsed [`Types`] table.
    pub fn from_types(t: &Types, pdb_fp: [u8; 16]) -> Self {
        let mut class_defs: Vec<(String, pdb::TypeIndex, u64)> = Vec::new();
        for (cname, &ti) in t.defs() {
            if let Some(TypeData::Class(c)) = t.get(ti) {
                class_defs.push((cname.clone(), ti, c.size));
            }
        }
        class_defs.sort_by(|a, b| a.0.cmp(&b.0));

        let mut interner = Interner::new();
        let mut classes = Vec::with_capacity(class_defs.len());
        let mut bases = Vec::new();
        let mut fields = Vec::new();
        let mut virtuals = Vec::new();

        for (cname, ti, size) in class_defs {
            let name_id = interner.intern(&cname);

            let bases_start = bases.len() as u32;
            for (off, bti) in t.bases(ti) {
                let bname = t.name(bti);
                let bname_id = interner.intern(&bname);
                bases.push(SdkBase { offset: off, class_name: bname_id });
            }
            let bases_len = bases.len() as u32 - bases_start;

            let fields_start = fields.len() as u32;
            for f in t.fields(ti) {
                let fsize = t.size(f.ty).unwrap_or(0);
                let (bit_pos, bit_len) = t.bitfield_info(f.ty).unwrap_or((0, 0));
                let fname_id = interner.intern(&f.name);
                let fty_id = interner.intern(&t.name(f.ty));
                fields.push(SdkField {
                    offset: f.offset,
                    size: fsize,
                    name: fname_id,
                    ty_name: fty_id,
                    bit_pos,
                    bit_len,
                });
            }
            let fields_len = fields.len() as u32 - fields_start;

            let virtuals_start = virtuals.len() as u32;
            for m in t.introduced_virtuals(ti) {
                let args: Vec<String> = m.args.iter().map(|&a| t.name(a)).collect();
                let sig = format!("{} {}({})", t.name(m.ret), m.name, args.join(", "));
                let mname_id = interner.intern(&m.name);
                let sig_id = interner.intern(&sig);
                virtuals.push(SdkVMethod { slot: m.slot, name: mname_id, signature: sig_id });
            }
            let virtuals_len = virtuals.len() as u32 - virtuals_start;

            classes.push(SdkClass {
                name: name_id,
                size,
                bases_start,
                bases_len,
                fields_start,
                fields_len,
                virtuals_start,
                virtuals_len,
            });
        }

        Self { pdb_fp, strings: interner.strings, classes, bases, fields, virtuals }
    }
}

pub fn index_path_for(pdb_path: &Path, pdb_fp: &[u8; 16]) -> PathBuf {
    let stem = pdb_path.file_stem().and_then(|s| s.to_str()).unwrap_or("pdb");
    index_dir().join(format!("{stem}-{}.sdkidx", hex_short(pdb_fp)))
}

/// Load the cached `.sdkidx` for `pdb_path`, or build and persist it automatically on cache miss.
pub fn load_or_build(pdb_path: &Path, rebuild: bool) -> io::Result<SdkIndex> {
    let fp = pdb_fingerprint(pdb_path)?;
    let path = index_path_for(pdb_path, &fp);
    if !rebuild && path.exists() {
        if let Ok(idx) = load_from_file(&path, &fp) {
            return Ok(idx);
        }
    }
    let t0 = Instant::now();
    let idx = build_from_pdb(pdb_path, fp)?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = save_to_file(&idx, &path) {
        eprintln!("[sdk] warning: failed to save cache {}: {e}", path.display());
    } else {
        eprintln!(
            "[sdk] indexed {} classes, {} fields from {} in {:.2}s -> {}",
            idx.classes.len(),
            idx.fields.len(),
            pdb_path.file_name().and_then(|s| s.to_str()).unwrap_or("pdb"),
            t0.elapsed().as_secs_f64(),
            path.display()
        );
    }
    Ok(idx)
}

fn build_from_pdb(pdb_path: &Path, fp: [u8; 16]) -> io::Result<SdkIndex> {
    let file = File::open(pdb_path)?;
    let mut pdb = PDB::open(file).map_err(|e| io::Error::other(format!("open pdb: {e}")))?;
    let raw_tpi = read_raw_tpi(&mut pdb);
    let info = pdb
        .type_information()
        .map_err(|e| io::Error::other(format!("type stream: {e}")))?;
    let types = match raw_tpi {
        Some(bytes) => Types::with_raw_tpi(&info, bytes),
        None => Types::new(&info),
    }
    .map_err(|e| io::Error::other(format!("parse types: {e}")))?;
    Ok(SdkIndex::from_types(&types, fp))
}

pub fn save_to_file(idx: &SdkIndex, path: &Path) -> io::Result<()> {
    let tmp = path.with_extension(format!("sdkidx.tmp.{}", std::process::id()));
    {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        w.write_all(MAGIC)?;
        write_u32(&mut w, VERSION)?;
        w.write_all(&idx.pdb_fp)?;

        write_u32(&mut w, idx.strings.len() as u32)?;
        for s in &idx.strings {
            write_str(&mut w, s)?;
        }

        write_u32(&mut w, idx.classes.len() as u32)?;
        for c in &idx.classes {
            write_u32(&mut w, c.name)?;
            write_u64(&mut w, c.size)?;
            write_u32(&mut w, c.bases_start)?;
            write_u32(&mut w, c.bases_len)?;
            write_u32(&mut w, c.fields_start)?;
            write_u32(&mut w, c.fields_len)?;
            write_u32(&mut w, c.virtuals_start)?;
            write_u32(&mut w, c.virtuals_len)?;
        }

        write_u32(&mut w, idx.bases.len() as u32)?;
        for b in &idx.bases {
            write_u32(&mut w, b.offset)?;
            write_u32(&mut w, b.class_name)?;
        }

        write_u32(&mut w, idx.fields.len() as u32)?;
        for f in &idx.fields {
            write_u64(&mut w, f.offset)?;
            write_u64(&mut w, f.size)?;
            write_u32(&mut w, f.name)?;
            write_u32(&mut w, f.ty_name)?;
            w.write_all(&[f.bit_pos, f.bit_len])?;
        }

        write_u32(&mut w, idx.virtuals.len() as u32)?;
        for m in &idx.virtuals {
            write_u32(&mut w, m.slot)?;
            write_u32(&mut w, m.name)?;
            write_u32(&mut w, m.signature)?;
        }
        w.flush()?;
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load_from_file(path: &Path, expected_fp: &[u8; 16]) -> io::Result<SdkIndex> {
    let data = std::fs::read(path)?;
    let mut c = Cursor::new(&data);
    if c.take(8)? != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad sdkidx magic"));
    }
    if c.u32()? != VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "sdkidx version mismatch"));
    }
    let pdb_fp: [u8; 16] = c.take(16)?.try_into().unwrap();
    if &pdb_fp != expected_fp {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "sdkidx fingerprint mismatch"));
    }

    let nstr = c.u32()? as usize;
    let mut strings = Vec::with_capacity(nstr);
    for _ in 0..nstr {
        strings.push(c.str()?);
    }

    let ncls = c.u32()? as usize;
    let mut classes = Vec::with_capacity(ncls);
    for _ in 0..ncls {
        classes.push(SdkClass {
            name: c.u32()?,
            size: c.u64()?,
            bases_start: c.u32()?,
            bases_len: c.u32()?,
            fields_start: c.u32()?,
            fields_len: c.u32()?,
            virtuals_start: c.u32()?,
            virtuals_len: c.u32()?,
        });
    }

    let nbases = c.u32()? as usize;
    let mut bases = Vec::with_capacity(nbases);
    for _ in 0..nbases {
        bases.push(SdkBase { offset: c.u32()?, class_name: c.u32()? });
    }

    let nfld = c.u32()? as usize;
    let mut fields = Vec::with_capacity(nfld);
    for _ in 0..nfld {
        fields.push(SdkField {
            offset: c.u64()?,
            size: c.u64()?,
            name: c.u32()?,
            ty_name: c.u32()?,
            bit_pos: c.u8()?,
            bit_len: c.u8()?,
        });
    }

    let nvirt = c.u32()? as usize;
    let mut virtuals = Vec::with_capacity(nvirt);
    for _ in 0..nvirt {
        virtuals.push(SdkVMethod { slot: c.u32()?, name: c.u32()?, signature: c.u32()? });
    }

    Ok(SdkIndex { pdb_fp, strings, classes, bases, fields, virtuals })
}

/// Compare full layouts of `class_name` between two `SdkIndex` snapshots (typically client vs server).
pub fn diff_class(
    left: &SdkIndex,
    left_label: &str,
    right: &SdkIndex,
    right_label: &str,
    class_name: &str,
) -> Result<ClassDiff, String> {
    let lid = left
        .find_class(class_name)
        .ok_or_else(|| format!("class {class_name:?} not found in {left_label} PDB"))?;
    let canon = left.str(left.classes[lid].name).to_string();
    let rid = right
        .find_class(&canon)
        .or_else(|| right.find_class(class_name))
        .ok_or_else(|| format!("class {canon:?} not found in {right_label} PDB"))?;

    let lc = left.resolve_class(lid, false);
    let rc = right.resolve_class(rid, false);

    // Map fields by (owner, name), handling any duplicate names cleanly by occurrence index.
    let mut r_by_key: HashMap<(String, String, usize), &ResolvedField> = HashMap::new();
    let mut r_counts: HashMap<(String, String), usize> = HashMap::new();
    for f in &rc.fields {
        let occ = r_counts.entry((f.owner.clone(), f.name.clone())).or_default();
        r_by_key.insert((f.owner.clone(), f.name.clone(), *occ), f);
        *occ += 1;
    }

    let mut l_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut matched_r: HashSet<(String, String, usize)> = HashSet::new();
    let mut entries = Vec::new();
    let mut identical_fields = 0usize;
    let mut shifted_fields = 0usize;
    let mut changed_fields = 0usize;
    let mut left_only_fields = 0usize;
    let mut right_only_fields = 0usize;

    for lf in &lc.fields {
        let occ = {
            let e = l_counts.entry((lf.owner.clone(), lf.name.clone())).or_default();
            let v = *e;
            *e += 1;
            v
        };
        let key = (lf.owner.clone(), lf.name.clone(), occ);
        if let Some(rf) = r_by_key.get(&key) {
            matched_r.insert(key);
            if lf.offset != rf.offset {
                shifted_fields += 1;
                entries.push(FieldDiffEntry {
                    owner: lf.owner.clone(),
                    name: lf.name.clone(),
                    kind: FieldDiffKind::Shifted {
                        left_offset: lf.offset,
                        right_offset: rf.offset,
                        delta: rf.offset as i64 - lf.offset as i64,
                        left_size: lf.size,
                        right_size: rf.size,
                        left_type: lf.ty_name.clone(),
                        right_type: rf.ty_name.clone(),
                    },
                });
            } else if lf.size != rf.size || lf.bitfield != rf.bitfield || lf.ty_name != rf.ty_name {
                changed_fields += 1;
                entries.push(FieldDiffEntry {
                    owner: lf.owner.clone(),
                    name: lf.name.clone(),
                    kind: FieldDiffKind::Changed {
                        offset: lf.offset,
                        left_size: lf.size,
                        right_size: rf.size,
                        left_type: lf.ty_name.clone(),
                        right_type: rf.ty_name.clone(),
                        left_bitfield: lf.bitfield,
                        right_bitfield: rf.bitfield,
                    },
                });
            } else {
                identical_fields += 1;
                entries.push(FieldDiffEntry {
                    owner: lf.owner.clone(),
                    name: lf.name.clone(),
                    kind: FieldDiffKind::Identical,
                });
            }
        } else {
            left_only_fields += 1;
            entries.push(FieldDiffEntry {
                owner: lf.owner.clone(),
                name: lf.name.clone(),
                kind: FieldDiffKind::LeftOnly {
                    offset: lf.offset,
                    size: lf.size,
                    ty_name: lf.ty_name.clone(),
                    bitfield: lf.bitfield,
                },
            });
        }
    }

    let mut r_counts2: HashMap<(String, String), usize> = HashMap::new();
    for rf in &rc.fields {
        let occ = {
            let e = r_counts2.entry((rf.owner.clone(), rf.name.clone())).or_default();
            let v = *e;
            *e += 1;
            v
        };
        let key = (rf.owner.clone(), rf.name.clone(), occ);
        if !matched_r.contains(&key) {
            right_only_fields += 1;
            entries.push(FieldDiffEntry {
                owner: rf.owner.clone(),
                name: rf.name.clone(),
                kind: FieldDiffKind::RightOnly {
                    offset: rf.offset,
                    size: rf.size,
                    ty_name: rf.ty_name.clone(),
                    bitfield: rf.bitfield,
                },
            });
        }
    }

    // Virtual method diff by (owner, name, occurrence).
    let mut rv_map: HashMap<(String, String, usize), &ResolvedVMethod> = HashMap::new();
    let mut rv_cnt: HashMap<(String, String), usize> = HashMap::new();
    for m in &rc.virtuals {
        let occ = rv_cnt.entry((m.owner.clone(), m.name.clone())).or_default();
        rv_map.insert((m.owner.clone(), m.name.clone(), *occ), m);
        *occ += 1;
    }
    let mut lv_cnt: HashMap<(String, String), usize> = HashMap::new();
    let mut matched_rv: HashSet<(String, String, usize)> = HashSet::new();
    let mut identical_virtuals = 0usize;
    let mut vdiffs = Vec::new();
    for lm in &lc.virtuals {
        let occ = {
            let e = lv_cnt.entry((lm.owner.clone(), lm.name.clone())).or_default();
            let v = *e;
            *e += 1;
            v
        };
        let key = (lm.owner.clone(), lm.name.clone(), occ);
        if let Some(rm) = rv_map.get(&key) {
            matched_rv.insert(key);
            if lm.slot == rm.slot {
                identical_virtuals += 1;
            } else {
                vdiffs.push(VMethodDiffEntry::Shifted {
                    name: lm.name.clone(),
                    owner: lm.owner.clone(),
                    left_slot: lm.slot,
                    right_slot: rm.slot,
                    delta: rm.slot as i64 - lm.slot as i64,
                });
            }
        } else {
            vdiffs.push(VMethodDiffEntry::LeftOnly {
                slot: lm.slot,
                owner: lm.owner.clone(),
                name: lm.name.clone(),
                signature: lm.signature.clone(),
            });
        }
    }
    let mut rv_cnt2: HashMap<(String, String), usize> = HashMap::new();
    for rm in &rc.virtuals {
        let occ = {
            let e = rv_cnt2.entry((rm.owner.clone(), rm.name.clone())).or_default();
            let v = *e;
            *e += 1;
            v
        };
        let key = (rm.owner.clone(), rm.name.clone(), occ);
        if !matched_rv.contains(&key) {
            vdiffs.push(VMethodDiffEntry::RightOnly {
                slot: rm.slot,
                owner: rm.owner.clone(),
                name: rm.name.clone(),
                signature: rm.signature.clone(),
            });
        }
    }

    Ok(ClassDiff {
        class_name: canon,
        left_label: left_label.to_string(),
        right_label: right_label.to_string(),
        left_size: lc.size,
        right_size: rc.size,
        left_inheritance: lc.inheritance,
        right_inheritance: rc.inheritance,
        identical_fields,
        shifted_fields,
        changed_fields,
        left_only_fields,
        right_only_fields,
        fields: entries,
        identical_virtuals,
        virtuals: vdiffs,
    })
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn format_dump_text(classes: &[ResolvedClass]) -> String {
    let mut out = String::new();
    for (idx, c) in classes.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "=== {} (size={:#x} / {} bytes) ===", c.name, c.size, c.size);
        if c.inheritance.len() > 1 {
            let _ = writeln!(out, "  Inheritance: {}", c.inheritance.join(" -> "));
        }
        for (boff, bname) in &c.bases {
            let _ = writeln!(out, "  base +{boff:#x} {bname}");
        }
        let _ = writeln!(out, "  Fields ({}):", c.fields.len());
        for f in &c.fields {
            let bf = match f.bitfield {
                Some((pos, len)) => {
                    let mask = ((1u64 << len) - 1) << pos;
                    format!(" [bit {pos}..{} mask={mask:#x}]", pos + len - 1)
                }
                None => String::new(),
            };
            let owner_note = if f.owner == c.name {
                String::new()
            } else {
                format!("  [{}]", f.owner)
            };
            let _ = writeln!(
                out,
                "    +{:#06x}  ({:4} B)  {} {}{bf}{owner_note}",
                f.offset, f.size, f.ty_name, f.name
            );
        }
        if !c.virtuals.is_empty() {
            let _ = writeln!(out, "  Virtuals ({}):", c.virtuals.len());
            for m in &c.virtuals {
                let _ = writeln!(out, "    [{:3}] {}::{}", m.slot, m.owner, m.signature);
            }
        }
    }
    out
}

pub fn format_dump_json(pdb_label: &str, classes: &[ResolvedClass]) -> String {
    let mut out = String::from("{\n");
    let _ = writeln!(out, "  \"pdb\": {},", json_escape(pdb_label));
    let _ = writeln!(out, "  \"class_count\": {},", classes.len());
    out.push_str("  \"classes\": [\n");
    for (ci, c) in classes.iter().enumerate() {
        out.push_str("    {\n");
        let _ = writeln!(out, "      \"name\": {},", json_escape(&c.name));
        let _ = writeln!(out, "      \"size\": {},", c.size);
        let _ = writeln!(out, "      \"size_hex\": \"0x{:x}\",", c.size);
        let inh: Vec<String> = c.inheritance.iter().map(|s| json_escape(s)).collect();
        let _ = writeln!(out, "      \"inheritance\": [{}],", inh.join(", "));
        let bs: Vec<String> = c
            .bases
            .iter()
            .map(|(off, b)| format!("{{\"offset\": {off}, \"name\": {}}}", json_escape(b)))
            .collect();
        let _ = writeln!(out, "      \"bases\": [{}],", bs.join(", "));
        out.push_str("      \"fields\": [\n");
        for (fi, f) in c.fields.iter().enumerate() {
            let bf_json = match f.bitfield {
                Some((pos, len)) => {
                    let mask = ((1u64 << len) - 1) << pos;
                    format!(", \"bit_pos\": {pos}, \"bit_len\": {len}, \"bit_mask\": \"0x{mask:x}\"")
                }
                None => String::new(),
            };
            let comma = if fi + 1 < c.fields.len() { "," } else { "" };
            let _ = writeln!(
                out,
                "        {{\"name\": {}, \"owner\": {}, \"offset\": {}, \"offset_hex\": \"0x{:04x}\", \"size\": {}, \"type\": {}{bf_json}}}{comma}",
                json_escape(&f.name),
                json_escape(&f.owner),
                f.offset,
                f.offset,
                f.size,
                json_escape(&f.ty_name),
            );
        }
        out.push_str("      ],\n");
        out.push_str("      \"virtuals\": [\n");
        for (vi, m) in c.virtuals.iter().enumerate() {
            let comma = if vi + 1 < c.virtuals.len() { "," } else { "" };
            let _ = writeln!(
                out,
                "        {{\"slot\": {}, \"owner\": {}, \"name\": {}, \"signature\": {}}}{comma}",
                m.slot,
                json_escape(&m.owner),
                json_escape(&m.name),
                json_escape(&m.signature),
            );
        }
        out.push_str("      ]\n");
        let comma = if ci + 1 < classes.len() { "," } else { "" };
        let _ = writeln!(out, "    }}{comma}");
    }
    out.push_str("  ]\n}\n");
    out
}

pub fn format_diff_text(d: &ClassDiff, show_all: bool) -> String {
    let mut out = String::new();
    let size_delta = d.right_size as i64 - d.left_size as i64;
    let _ = writeln!(
        out,
        "=== {} ({} vs {}) ===",
        d.class_name, d.left_label, d.right_label
    );
    let _ = writeln!(
        out,
        "  Size: {} = {:#x} ({} B) | {} = {:#x} ({} B) | delta = {:+} B",
        d.left_label, d.left_size, d.left_size, d.right_label, d.right_size, d.right_size, size_delta
    );
    if d.left_inheritance != d.right_inheritance {
        let _ = writeln!(out, "  Inheritance ({}): {}", d.left_label, d.left_inheritance.join(" -> "));
        let _ = writeln!(out, "  Inheritance ({}): {}", d.right_label, d.right_inheritance.join(" -> "));
    } else if d.left_inheritance.len() > 1 {
        let _ = writeln!(out, "  Inheritance: {}", d.left_inheritance.join(" -> "));
    }
    let _ = writeln!(
        out,
        "  Fields: {} identical, {} shifted, {} changed, {} {}-only, {} {}-only",
        d.identical_fields,
        d.shifted_fields,
        d.changed_fields,
        d.left_only_fields,
        d.left_label,
        d.right_only_fields,
        d.right_label
    );

    for e in &d.fields {
        let qual = if e.owner == d.class_name {
            e.name.clone()
        } else {
            format!("{}::{}", e.owner, e.name)
        };
        match &e.kind {
            FieldDiffKind::Identical => {
                if show_all {
                    let _ = writeln!(out, "  [SAME]    {qual}");
                }
            }
            FieldDiffKind::Shifted {
                left_offset,
                right_offset,
                delta,
                left_type,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "  [SHIFT]   {qual:<52} {}: +{:#06x}  ->  {}: +{:#06x} ({delta:+#x})  ({left_type})",
                    d.left_label, left_offset, d.right_label, right_offset
                );
            }
            FieldDiffKind::Changed {
                offset,
                left_size,
                right_size,
                left_type,
                right_type,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "  [CHANGE]  {qual:<52} +{:#06x}  {}: {left_type} ({left_size}B) -> {}: {right_type} ({right_size}B)",
                    offset, d.left_label, d.right_label
                );
            }
            FieldDiffKind::LeftOnly { offset, size, ty_name, .. } => {
                let _ = writeln!(
                    out,
                    "  [{}-ONLY] {qual:<50} +{:#06x}  ({size}B)  {ty_name}",
                    d.left_label.to_ascii_uppercase(),
                    offset
                );
            }
            FieldDiffKind::RightOnly { offset, size, ty_name, .. } => {
                let _ = writeln!(
                    out,
                    "  [{}-ONLY] {qual:<50} +{:#06x}  ({size}B)  {ty_name}",
                    d.right_label.to_ascii_uppercase(),
                    offset
                );
            }
        }
    }

    let _ = writeln!(
        out,
        "  Virtuals: {} identical, {} differences",
        d.identical_virtuals,
        d.virtuals.len()
    );
    for v in &d.virtuals {
        match v {
            VMethodDiffEntry::Shifted { name, owner, left_slot, right_slot, delta } => {
                let _ = writeln!(
                    out,
                    "  [VSHIFT]  {owner}::{name:<44} {}: [{left_slot}] -> {}: [{right_slot}] ({delta:+})",
                    d.left_label, d.right_label
                );
            }
            VMethodDiffEntry::LeftOnly { slot, owner, signature, .. } => {
                let _ = writeln!(
                    out,
                    "  [V-{}]   [{slot:3}] {owner}::{signature}",
                    d.left_label.to_ascii_uppercase()
                );
            }
            VMethodDiffEntry::RightOnly { slot, owner, signature, .. } => {
                let _ = writeln!(
                    out,
                    "  [V-{}]   [{slot:3}] {owner}::{signature}",
                    d.right_label.to_ascii_uppercase()
                );
            }
        }
    }
    out
}

pub fn format_diff_json(d: &ClassDiff) -> String {
    let mut out = String::from("{\n");
    let _ = writeln!(out, "  \"class\": {},", json_escape(&d.class_name));
    let _ = writeln!(out, "  \"left\": {},", json_escape(&d.left_label));
    let _ = writeln!(out, "  \"right\": {},", json_escape(&d.right_label));
    let _ = writeln!(out, "  \"left_size\": {},", d.left_size);
    let _ = writeln!(out, "  \"right_size\": {},", d.right_size);
    let _ = writeln!(out, "  \"size_delta\": {},", d.right_size as i64 - d.left_size as i64);
    let _ = writeln!(out, "  \"identical_fields\": {},", d.identical_fields);
    let _ = writeln!(out, "  \"shifted_fields\": {},", d.shifted_fields);
    let _ = writeln!(out, "  \"changed_fields\": {},", d.changed_fields);
    let _ = writeln!(out, "  \"left_only_fields\": {},", d.left_only_fields);
    let _ = writeln!(out, "  \"right_only_fields\": {},", d.right_only_fields);
    out.push_str("  \"diffs\": [\n");
    let non_ident: Vec<&FieldDiffEntry> = d
        .fields
        .iter()
        .filter(|e| !matches!(e.kind, FieldDiffKind::Identical))
        .collect();
    for (i, e) in non_ident.iter().enumerate() {
        let comma = if i + 1 < non_ident.len() { "," } else { "" };
        match &e.kind {
            FieldDiffKind::Shifted { left_offset, right_offset, delta, left_type, right_type, .. } => {
                let _ = writeln!(
                    out,
                    "    {{\"kind\": \"shifted\", \"owner\": {}, \"name\": {}, \"left_offset\": \"0x{:04x}\", \"right_offset\": \"0x{:04x}\", \"delta\": {}, \"left_type\": {}, \"right_type\": {}}}{comma}",
                    json_escape(&e.owner), json_escape(&e.name), left_offset, right_offset, delta, json_escape(left_type), json_escape(right_type)
                );
            }
            FieldDiffKind::Changed { offset, left_size, right_size, left_type, right_type, .. } => {
                let _ = writeln!(
                    out,
                    "    {{\"kind\": \"changed\", \"owner\": {}, \"name\": {}, \"offset\": \"0x{:04x}\", \"left_size\": {}, \"right_size\": {}, \"left_type\": {}, \"right_type\": {}}}{comma}",
                    json_escape(&e.owner), json_escape(&e.name), offset, left_size, right_size, json_escape(left_type), json_escape(right_type)
                );
            }
            FieldDiffKind::LeftOnly { offset, size, ty_name, .. } => {
                let _ = writeln!(
                    out,
                    "    {{\"kind\": \"left_only\", \"owner\": {}, \"name\": {}, \"offset\": \"0x{:04x}\", \"size\": {}, \"type\": {}}}{comma}",
                    json_escape(&e.owner), json_escape(&e.name), offset, size, json_escape(ty_name)
                );
            }
            FieldDiffKind::RightOnly { offset, size, ty_name, .. } => {
                let _ = writeln!(
                    out,
                    "    {{\"kind\": \"right_only\", \"owner\": {}, \"name\": {}, \"offset\": \"0x{:04x}\", \"size\": {}, \"type\": {}}}{comma}",
                    json_escape(&e.owner), json_escape(&e.name), offset, size, json_escape(ty_name)
                );
            }
            FieldDiffKind::Identical => {}
        }
    }
    out.push_str("  ]\n}\n");
    out
}

pub fn format_search_text(hits: &[FieldHit], limit: usize) -> String {
    let mut out = String::new();
    for h in hits.iter().take(limit) {
        let bf = match h.bitfield {
            Some((pos, len)) => format!(" [bit {pos}..{} mask={:#x}]", pos + len - 1, ((1u64 << len) - 1) << pos),
            None => String::new(),
        };
        let _ = writeln!(
            out,
            "{}::{} (+{:#06x}, {}B, {}){bf}",
            h.class_name, h.field_name, h.offset, h.size, h.ty_name
        );
    }
    if hits.len() > limit {
        let _ = writeln!(
            out,
            "... (+{} more matches; pass --all or --limit N to show more)",
            hits.len() - limit
        );
    }
    out
}

pub fn format_search_json(pattern: &str, hits: &[FieldHit], limit: usize) -> String {
    let shown = hits.len().min(limit);
    let mut out = String::from("{\n");
    let _ = writeln!(out, "  \"pattern\": {},", json_escape(pattern));
    let _ = writeln!(out, "  \"total\": {},", hits.len());
    let _ = writeln!(out, "  \"shown\": {},", shown);
    out.push_str("  \"matches\": [\n");
    for (i, h) in hits.iter().take(limit).enumerate() {
        let bf_json = match h.bitfield {
            Some((pos, len)) => {
                let mask = ((1u64 << len) - 1) << pos;
                format!(", \"bit_pos\": {pos}, \"bit_len\": {len}, \"bit_mask\": \"0x{mask:x}\"")
            }
            None => String::new(),
        };
        let comma = if i + 1 < shown { "," } else { "" };
        let _ = writeln!(
            out,
            "    {{\"class\": {}, \"field\": {}, \"offset\": {}, \"offset_hex\": \"0x{:04x}\", \"size\": {}, \"type\": {}{bf_json}}}{comma}",
            json_escape(&h.class_name),
            json_escape(&h.field_name),
            h.offset,
            h.offset,
            h.size,
            json_escape(&h.ty_name),
        );
    }
    out.push_str("  ]\n}\n");
    out
}

/// Resolve the counterpart PDB (`client` <-> `server`) for `sdk diff`.
pub fn resolve_counterpart_pdb(primary: &Path) -> Option<(PathBuf, &'static str, &'static str)> {
    let fname = primary.file_name()?.to_str()?;
    let is_server = fname.eq_ignore_ascii_case("ShooterGameServer.pdb");
    let target_name = if is_server { "ShooterGame.pdb" } else { "ShooterGameServer.pdb" };
    let (left_lbl, right_lbl) = if is_server { ("server", "client") } else { ("client", "server") };

    // 1. Sibling in same Win64 folder
    if let Some(parent) = primary.parent() {
        let sib = parent.join(target_name);
        if sib.exists() {
            return Some((sib, left_lbl, right_lbl));
        }
    }
    // 2. Environment overrides & standard VPS/Steam locations
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var(if is_server { "ARK_DIR" } else { "ARK_SERVER_DIR" }) {
        if !d.is_empty() {
            roots.push(PathBuf::from(d));
        }
    }
    if let Ok(d) = std::env::var("ARK_DIR") {
        if !d.is_empty() {
            roots.push(PathBuf::from(d));
        }
    }
    for cand in [
        "/srv/ark/winclient/game",
        "/srv/ark/server",
        r"C:\Program Files (x86)\Steam\steamapps\common\ARK",
        r"D:\SteamLibrary\steamapps\common\ARK",
        r"E:\SteamLibrary\steamapps\common\ARK",
    ] {
        roots.push(PathBuf::from(cand));
    }
    for r in roots {
        let p = r.join("ShooterGame").join("Binaries").join("Win64").join(target_name);
        if p.exists() {
            return Some((p, left_lbl, right_lbl));
        }
    }
    None
}

const SDK_USAGE: &str = "usage:
  pdbscan <pdb|client|server> sdk dump [--class <Filter>] [--json] [--out <file>] [--direct] [--rebuild]
  pdbscan <pdb|client|server> sdk diff <ClassName> [--other <pdb|client|server>] [--json] [--all] [--rebuild]
  pdbscan <pdb|client|server> sdk search-field <pattern> [--class <Filter>] [--json] [--limit N] [--all] [--rebuild]";

/// CLI entrypoint for `pdbscan <pdb|client|server> sdk <dump|diff|search-field> ...`.
pub fn cmd_sdk(pdb_path: &Path, rest: &[String], resolve_arg: impl Fn(&str) -> PathBuf) {
    let Some(sub) = rest.first().map(String::as_str) else {
        eprintln!("{SDK_USAGE}");
        std::process::exit(2);
    };
    let args = &rest[1..];
    match sub {
        "dump" => cmd_sdk_dump(pdb_path, args),
        "diff" => cmd_sdk_diff(pdb_path, args, resolve_arg),
        "search-field" | "search" => cmd_sdk_search(pdb_path, args),
        other => {
            eprintln!("unknown sdk subcommand {other:?}\n{SDK_USAGE}");
            std::process::exit(2);
        }
    }
}

fn cmd_sdk_dump(pdb_path: &Path, args: &[String]) {
    let mut filter: Option<String> = None;
    let mut as_json = false;
    let mut out_path: Option<PathBuf> = None;
    let mut direct_only = false;
    let mut rebuild = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--class" | "-c" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    filter = Some(v.clone());
                }
            }
            "--json" => as_json = true,
            "--direct" => direct_only = true,
            "--rebuild" | "--refresh" => rebuild = true,
            "--out" | "-o" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    out_path = Some(PathBuf::from(v));
                }
            }
            s if !s.starts_with('-') && filter.is_none() => filter = Some(s.to_string()),
            other => {
                eprintln!("unknown option {other:?}\n{SDK_USAGE}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let t0 = Instant::now();
    let idx = load_or_build(pdb_path, rebuild).unwrap_or_else(|e| {
        eprintln!("sdk index failed for {}: {e}", pdb_path.display());
        std::process::exit(1);
    });

    let cids: Vec<usize> = match filter.as_deref() {
        Some(f) => {
            let m = idx.match_classes(f);
            if m.is_empty() {
                eprintln!("no class matches {f:?} in {}", pdb_path.display());
                std::process::exit(1);
            }
            m
        }
        None => CORE_SDK_CLASSES
            .iter()
            .filter_map(|name| idx.class_by_name(name))
            .collect(),
    };

    let resolved: Vec<ResolvedClass> = cids
        .iter()
        .map(|&cid| idx.resolve_class(cid, direct_only))
        .collect();
    let label = pdb_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("pdb");
    let text = if as_json {
        format_dump_json(label, &resolved)
    } else {
        format_dump_text(&resolved)
    };

    if let Some(out) = out_path {
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        if let Err(e) = std::fs::write(&out, text.as_bytes()) {
            eprintln!("failed to write {}: {e}", out.display());
            std::process::exit(1);
        }
        eprintln!(
            "wrote {} classes ({} bytes) to {} in {} ms",
            resolved.len(),
            text.len(),
            out.display(),
            t0.elapsed().as_millis()
        );
    } else {
        let _ = io::stdout().write_all(text.as_bytes());
    }
}

fn cmd_sdk_diff(pdb_path: &Path, args: &[String], resolve_arg: impl Fn(&str) -> PathBuf) {
    let mut class_name: Option<String> = None;
    let mut other_pdb: Option<PathBuf> = None;
    let mut as_json = false;
    let mut show_all = false;
    let mut rebuild = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--other" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    other_pdb = Some(resolve_arg(v));
                }
            }
            "--json" => as_json = true,
            "--all" => show_all = true,
            "--rebuild" | "--refresh" => rebuild = true,
            s if !s.starts_with('-') && class_name.is_none() => class_name = Some(s.to_string()),
            other => {
                eprintln!("unknown option {other:?}\n{SDK_USAGE}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let Some(cname) = class_name else {
        eprintln!("{SDK_USAGE}");
        std::process::exit(2);
    };

    let (right_path, left_lbl, right_lbl) = if let Some(p) = other_pdb {
        (p, "left", "right")
    } else {
        resolve_counterpart_pdb(pdb_path).unwrap_or_else(|| {
            eprintln!(
                "could not locate counterpart client/server PDB for {} (pass --other <pdb>)",
                pdb_path.display()
            );
            std::process::exit(1);
        })
    };

    let left_idx = load_or_build(pdb_path, rebuild).unwrap_or_else(|e| {
        eprintln!("sdk index failed for {}: {e}", pdb_path.display());
        std::process::exit(1);
    });
    let right_idx = load_or_build(&right_path, rebuild).unwrap_or_else(|e| {
        eprintln!("sdk index failed for {}: {e}", right_path.display());
        std::process::exit(1);
    });

    let diff = diff_class(&left_idx, left_lbl, &right_idx, right_lbl, &cname).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    let out = if as_json {
        format_diff_json(&diff)
    } else {
        format_diff_text(&diff, show_all)
    };
    let _ = io::stdout().write_all(out.as_bytes());
}

fn cmd_sdk_search(pdb_path: &Path, args: &[String]) {
    let mut pattern: Option<String> = None;
    let mut class_filter: Option<String> = None;
    let mut as_json = false;
    let mut limit = 200usize;
    let mut rebuild = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--class" | "-c" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    class_filter = Some(v.clone());
                }
            }
            "--json" => as_json = true,
            "--all" => limit = usize::MAX,
            "--rebuild" | "--refresh" => rebuild = true,
            "--limit" | "-n" => {
                i += 1;
                if let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) {
                    limit = v;
                }
            }
            s if !s.starts_with('-') && pattern.is_none() => pattern = Some(s.to_string()),
            other => {
                eprintln!("unknown option {other:?}\n{SDK_USAGE}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let Some(pat) = pattern else {
        eprintln!("{SDK_USAGE}");
        std::process::exit(2);
    };

    let idx = load_or_build(pdb_path, rebuild).unwrap_or_else(|e| {
        eprintln!("sdk index failed for {}: {e}", pdb_path.display());
        std::process::exit(1);
    });
    let hits = idx.search_fields(&pat, class_filter.as_deref());
    let out = if as_json {
        format_search_json(&pat, &hits, limit)
    } else if hits.is_empty() {
        format!("no fields matching {pat:?}\n")
    } else {
        format_search_text(&hits, limit)
    };
    let _ = io::stdout().write_all(out.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_index(fp: [u8; 16], extra_offset: u64, include_client_only: bool) -> SdkIndex {
        let mut interner = Interner::new();
        let uobj = interner.intern("UObject");
        let base = interner.intern("APrimalCharacter");
        let derived = interner.intern("AShooterCharacter");
        let f_status = interner.intern("MyCharacterStatusComponent");
        let f_player = interner.intern("PlayerName");
        let f_hud = interner.intern("ClientOnlyHUDRef");
        let ty_ptr = interner.intern("UPrimalCharacterStatusComponent*");
        let ty_str = interner.intern("FString");
        let ty_hud = interner.intern("AShooterHUD*");
        let m_tick = interner.intern("Tick");
        let sig_tick = interner.intern("Void Tick(F32)");

        let mut fields = vec![
            SdkField {
                offset: 0x0cf0,
                size: 8,
                name: f_status,
                ty_name: ty_ptr,
                bit_pos: 0,
                bit_len: 0,
            },
            SdkField {
                offset: 0x1530 + extra_offset,
                size: 16,
                name: f_player,
                ty_name: ty_str,
                bit_pos: 0,
                bit_len: 0,
            },
        ];
        if include_client_only {
            fields.push(SdkField {
                offset: 0x1800,
                size: 8,
                name: f_hud,
                ty_name: ty_hud,
                bit_pos: 0,
                bit_len: 0,
            });
        }
        let derived_flen = if include_client_only { 2 } else { 1 };

        // Classes must be sorted by class name: APrimalCharacter < AShooterCharacter < UObject
        let classes = vec![
            SdkClass {
                name: base,
                size: 0x11b0,
                bases_start: 0,
                bases_len: 1,
                fields_start: 0,
                fields_len: 1,
                virtuals_start: 0,
                virtuals_len: 1,
            },
            SdkClass {
                name: derived,
                size: 0x1d80 + extra_offset,
                bases_start: 1,
                bases_len: 1,
                fields_start: 1,
                fields_len: derived_flen,
                virtuals_start: 1,
                virtuals_len: 0,
            },
            SdkClass {
                name: uobj,
                size: 0x28,
                bases_start: 2,
                bases_len: 0,
                fields_start: 1 + derived_flen,
                fields_len: 0,
                virtuals_start: 1,
                virtuals_len: 0,
            },
        ];
        let bases = vec![
            SdkBase { offset: 0, class_name: uobj },
            SdkBase { offset: 0, class_name: base },
        ];
        let virtuals = vec![SdkVMethod { slot: 12, name: m_tick, signature: sig_tick }];

        SdkIndex { pdb_fp: fp, strings: interner.strings, classes, bases, fields, virtuals }
    }

    #[test]
    fn sdkidx_roundtrip_and_fingerprint_validation() {
        let fp = [0xabu8; 16];
        let idx = sample_index(fp, 0, true);
        let tmp = std::env::temp_dir().join(format!("arkpdb_sdk_test_{}.sdkidx", std::process::id()));
        save_to_file(&idx, &tmp).expect("save sdkidx");

        let loaded = load_from_file(&tmp, &fp).expect("load matching sdkidx");
        assert_eq!(loaded.classes.len(), 3);
        assert_eq!(loaded.fields.len(), 3);

        let cid = loaded.find_class("ShooterCharacter").expect("prefix fallback");
        let resolved = loaded.resolve_class(cid, false);
        assert_eq!(resolved.name, "AShooterCharacter");
        assert_eq!(resolved.inheritance, vec!["AShooterCharacter", "APrimalCharacter", "UObject"]);
        assert_eq!(resolved.fields.len(), 3);
        assert_eq!(resolved.fields[0].name, "MyCharacterStatusComponent");
        assert_eq!(resolved.fields[0].owner, "APrimalCharacter");
        assert_eq!(resolved.virtuals.len(), 1);
        assert_eq!(resolved.virtuals[0].slot, 12);

        // Wrong fingerprint must fail
        let bad_fp = [0x11u8; 16];
        assert!(load_from_file(&tmp, &bad_fp).is_err());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn search_fields_ranks_exact_and_supports_class_filter() {
        let idx = sample_index([1u8; 16], 0, true);
        let hits = idx.search_fields("PlayerName", None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].class_name, "AShooterCharacter");
        assert_eq!(hits[0].offset, 0x1530);

        let scoped = idx.search_fields("APrimalCharacter::Status", None);
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].field_name, "MyCharacterStatusComponent");
    }

    #[test]
    fn diff_class_detects_shifted_and_client_only_fields() {
        let client = sample_index([1u8; 16], 0, true);
        let server = sample_index([2u8; 16], 0x18, false);
        let d = diff_class(&client, "client", &server, "server", "AShooterCharacter").expect("diff");
        assert_eq!(d.identical_fields, 1);
        assert_eq!(d.shifted_fields, 1);
        assert_eq!(d.left_only_fields, 1);
        assert_eq!(d.right_only_fields, 0);
        assert_eq!(d.right_size - d.left_size, 0x18);

        let txt = format_diff_text(&d, false);
        assert!(txt.contains("[SHIFT]"));
        assert!(txt.contains("+0x18"));
        assert!(txt.contains("[CLIENT-ONLY]"));
        assert!(txt.contains("ClientOnlyHUDRef"));

        let js = format_diff_json(&d);
        assert!(js.contains("\"shifted_fields\": 1"));
        assert!(js.contains("\"left_only_fields\": 1"));
    }

    #[test]
    fn json_escape_handles_special_chars() {
        assert_eq!(json_escape("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    }
}
