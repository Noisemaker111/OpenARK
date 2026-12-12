//! Reads class layouts and virtual method signatures from the PDB's type stream.
use pdb::{FallibleIterator, TypeData, TypeIndex};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

pub struct Types<'s> {
    finder: pdb::TypeFinder<'s>,
    /// Full (non-forward) definition of each class/struct/enum by name.
    defs: HashMap<String, TypeIndex>,
    /// Expected number of records in the TPI stream, used to validate lazy fallback reads.
    tpi_len: usize,
    /// Optional raw TPI stream (Stream 2) for fallback parsing of `LF_FIELDLIST` records
    /// that use `LF_INDEX` continuations (which `pdb 0.8` misparses by missing the 2-byte `pad0`).
    raw_tpi: OnceLock<Option<RawTpi>>,
}

struct RawTpi {
    data: Vec<u8>,
    /// Map from `TypeIndex.0` -> `(body_offset, body_len)` for `LF_FIELDLIST` (`0x1203`) records.
    field_lists: HashMap<u32, (u32, u16)>,
}

enum ParsedFieldEntry {
    BaseClass { offset: u32, base_class: TypeIndex },
    Member { offset: u64, name: String, ty: TypeIndex },
    Method { name: String, method_type: TypeIndex, vtable_offset: Option<u32> },
    OverloadedMethod { name: String, method_list: TypeIndex },
}

pub struct VMethod {
    pub slot: u32,
    pub name: String,
    pub ret: TypeIndex,
    pub args: Vec<TypeIndex>,
}

pub struct Field {
    pub offset: u64,
    pub name: String,
    pub ty: TypeIndex,
}

#[derive(Clone, Debug)]
pub struct InheritedField {
    pub owner: String,
    pub offset: u64,
    pub size: u64,
    pub name: String,
    pub ty_name: String,
    pub ty: TypeIndex,
    /// (bit_position, bit_length) if this member is a bitfield.
    pub bitfield: Option<(u8, u8)>,
}

impl<'s> Types<'s> {
    pub fn new(info: &'s pdb::TypeInformation<'_>) -> pdb::Result<Self> {
        Self::build(info, None)
    }

    /// Construct from `info` plus the raw TPI stream (MSF Stream 2) bytes so classes with
    /// `LF_INDEX`-chained `LF_FIELDLIST` records (e.g. `APrimalDinoCharacter`) parse without
    /// hitting `pdb 0.8`'s missing `pad0` bug.
    pub fn with_raw_tpi(info: &'s pdb::TypeInformation<'_>, raw_tpi: Vec<u8>) -> pdb::Result<Self> {
        Self::build(info, Some(raw_tpi))
    }

    fn build(info: &'s pdb::TypeInformation<'_>, raw_bytes: Option<Vec<u8>>) -> pdb::Result<Self> {
        let mut finder = info.finder();
        let mut defs = HashMap::new();
        let mut it = info.iter();
        while let Some(t) = it.next()? {
            finder.update(&it);
            match t.parse() {
                Ok(TypeData::Class(c)) if !c.properties.forward_reference() => {
                    defs.insert(c.name.to_string().into_owned(), t.index());
                }
                Ok(TypeData::Union(u)) if !u.properties.forward_reference() => {
                    defs.insert(u.name.to_string().into_owned(), t.index());
                }
                Ok(TypeData::Enumeration(e)) if !e.properties.forward_reference() => {
                    defs.insert(e.name.to_string().into_owned(), t.index());
                }
                _ => {}
            }
        }
        let tpi_len = info.len();
        let raw_tpi = OnceLock::new();
        if let Some(bytes) = raw_bytes {
            let _ = raw_tpi.set(RawTpi::parse(bytes, Some(tpi_len)));
        }
        Ok(Self { finder, defs, tpi_len, raw_tpi })
    }

    /// All full (non-forward) class, union, and enum definitions keyed by name.
    pub fn defs(&self) -> &HashMap<String, TypeIndex> {
        &self.defs
    }

    fn raw_tpi(&self) -> Option<&RawTpi> {
        self.raw_tpi
            .get_or_init(|| load_fallback_raw_tpi(self.tpi_len))
            .as_ref()
    }

    pub fn get(&self, i: TypeIndex) -> Option<TypeData<'s>> {
        self.finder.find(i).ok()?.parse().ok()
    }

    /// Name and value of each enumerator of an enum, in declaration order.
    pub fn enumerators(&self, e: TypeIndex) -> Vec<(String, i64)> {
        let Some(TypeData::Enumeration(en)) = self.get(e) else { return Vec::new() };
        let mut out = Vec::new();
        if let Some(TypeData::FieldList(fl)) = self.get(en.fields) {
            for f in fl.fields {
                if let TypeData::Enumerate(v) = f {
                    let n = match v.value {
                        pdb::Variant::U8(x) => x as i64,
                        pdb::Variant::U16(x) => x as i64,
                        pdb::Variant::U32(x) => x as i64,
                        pdb::Variant::U64(x) => x as i64,
                        pdb::Variant::I8(x) => x as i64,
                        pdb::Variant::I16(x) => x as i64,
                        pdb::Variant::I32(x) => x as i64,
                        pdb::Variant::I64(x) => x,
                    };
                    out.push((v.name.to_string().into_owned(), n));
                }
            }
        }
        out
    }

    pub fn def(&self, name: &str) -> Option<TypeIndex> {
        self.defs.get(name).copied()
    }

    /// Follows a forward reference to the full definition.
    pub fn resolve(&self, i: TypeIndex) -> TypeIndex {
        let name = match self.get(i) {
            Some(TypeData::Class(c)) if c.properties.forward_reference() => c.name.to_string().into_owned(),
            Some(TypeData::Union(u)) if u.properties.forward_reference() => u.name.to_string().into_owned(),
            Some(TypeData::Enumeration(e)) if e.properties.forward_reference() => e.name.to_string().into_owned(),
            _ => return i,
        };
        self.def(&name).unwrap_or(i)
    }

    pub fn size(&self, i: TypeIndex) -> Option<u64> {
        match self.get(self.resolve(i))? {
            TypeData::Class(c) => Some(c.size),
            TypeData::Union(u) => Some(u.size),
            TypeData::Enumeration(e) => self.size(e.underlying_type),
            TypeData::Pointer(_) => Some(8),
            TypeData::Modifier(m) => self.size(m.underlying_type),
            TypeData::Bitfield(b) => self.size(b.underlying_type),
            TypeData::Primitive(p) => {
                use pdb::PrimitiveKind as K;
                if p.indirection.is_some() {
                    return Some(8);
                }
                Some(match p.kind {
                    K::Void => 0,
                    K::Char | K::UChar | K::RChar | K::I8 | K::U8 | K::Bool8 => 1,
                    K::WChar | K::RChar16 | K::Short | K::UShort | K::I16 | K::U16 | K::Bool16 => 2,
                    K::Long | K::ULong | K::I32 | K::U32 | K::F32 | K::Bool32 | K::RChar32 | K::HRESULT => 4,
                    _ => 8,
                })
            }
            TypeData::Array(a) => a.dimensions.last().map(|&d| d as u64),
            _ => None,
        }
    }

    pub fn bitfield_info(&self, i: TypeIndex) -> Option<(u8, u8)> {
        match self.get(self.resolve(i))? {
            TypeData::Bitfield(b) => Some((b.position, b.length)),
            _ => None,
        }
    }

    /// If `i` is a pointer or reference to a class/struct, returns that class's name.
    pub fn pointee_class(&self, i: TypeIndex) -> Option<String> {
        match self.get(i)? {
            TypeData::Pointer(p) => self.bare_class_name(p.underlying_type),
            TypeData::Modifier(m) => self.pointee_class(m.underlying_type),
            _ => None,
        }
    }

    fn bare_class_name(&self, i: TypeIndex) -> Option<String> {
        match self.get(self.resolve(i))? {
            TypeData::Class(c) => Some(c.name.to_string().into_owned()),
            TypeData::Modifier(m) => self.bare_class_name(m.underlying_type),
            _ => None,
        }
    }

    pub fn name(&self, i: TypeIndex) -> String {
        match self.get(i) {
            Some(TypeData::Primitive(p)) => {
                let base = format!("{:?}", p.kind);
                if p.indirection.is_some() { format!("{base}*") } else { base }
            }
            Some(TypeData::Class(c)) => c.name.to_string().into_owned(),
            Some(TypeData::Union(u)) => u.name.to_string().into_owned(),
            Some(TypeData::Enumeration(e)) => e.name.to_string().into_owned(),
            Some(TypeData::Pointer(p)) => {
                let r = p.attributes.is_reference();
                format!("{}{}", self.name(p.underlying_type), if r { "&" } else { "*" })
            }
            Some(TypeData::Modifier(m)) => {
                format!("{}{}", if m.constant { "const " } else { "" }, self.name(m.underlying_type))
            }
            Some(TypeData::Bitfield(b)) => format!("{}:{}@bit{}", self.name(b.underlying_type), b.length, b.position),
            Some(TypeData::Array(a)) => format!("{}[{:?}]", self.name(a.element_type), a.dimensions),
            Some(TypeData::Procedure(_)) | Some(TypeData::MemberFunction(_)) => "fn".into(),
            Some(other) => format!("{other:?}").chars().take(40).collect(),
            None => format!("<{}>", i.0),
        }
    }

    fn field_list(&self, mut idx: Option<TypeIndex>) -> Vec<ParsedFieldEntry> {
        let mut out = vec![];
        let mut seen = HashSet::new();
        while let Some(i) = idx {
            if !seen.insert(i) {
                break;
            }
            match self.get(i) {
                Some(TypeData::FieldList(fl)) => {
                    for entry in fl.fields {
                        match entry {
                            TypeData::BaseClass(b) => out.push(ParsedFieldEntry::BaseClass {
                                offset: b.offset,
                                base_class: b.base_class,
                            }),
                            TypeData::Member(m) => out.push(ParsedFieldEntry::Member {
                                offset: m.offset,
                                name: m.name.to_string().into_owned(),
                                ty: m.field_type,
                            }),
                            TypeData::Method(m) => out.push(ParsedFieldEntry::Method {
                                name: m.name.to_string().into_owned(),
                                method_type: m.method_type,
                                vtable_offset: m.vtable_offset,
                            }),
                            TypeData::OverloadedMethod(o) => {
                                out.push(ParsedFieldEntry::OverloadedMethod {
                                    name: o.name.to_string().into_owned(),
                                    method_list: o.method_list,
                                })
                            }
                            _ => {}
                        }
                    }
                    idx = fl.continuation;
                }
                None => {
                    // `pdb 0.8` fails to parse `LF_FIELDLIST` records that contain `LF_INDEX`
                    // continuations because it omits the 2-byte `pad0` field in `lfIndex`.
                    // Fall back to our raw CodeView parser on Stream 2 for those records.
                    if let Some((entries, cont)) =
                        self.raw_tpi().and_then(|rt| rt.parse_field_list(i))
                    {
                        out.extend(entries);
                        idx = cont;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        out
    }

    fn class_fields(&self, class: TypeIndex) -> Vec<ParsedFieldEntry> {
        match self.get(self.resolve(class)) {
            Some(TypeData::Class(c)) => self.field_list(c.fields),
            _ => vec![],
        }
    }

    pub fn bases(&self, class: TypeIndex) -> Vec<(u32, TypeIndex)> {
        self.class_fields(class)
            .into_iter()
            .filter_map(|f| match f {
                ParsedFieldEntry::BaseClass { offset, base_class } => {
                    Some((offset, self.resolve(base_class)))
                }
                _ => None,
            })
            .collect()
    }

    pub fn fields(&self, class: TypeIndex) -> Vec<Field> {
        self.class_fields(class)
            .into_iter()
            .filter_map(|f| match f {
                ParsedFieldEntry::Member { offset, name, ty } => Some(Field { offset, name, ty }),
                _ => None,
            })
            .collect()
    }

    /// All fields of `class` including inherited base-class fields, sorted by offset.
    pub fn all_fields(&self, class: TypeIndex) -> Vec<InheritedField> {
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        self.collect_fields(self.resolve(class), 0, &mut visited, &mut out);
        out.sort_by_key(|f| (f.offset, f.bitfield.map(|b| b.0).unwrap_or(0)));
        out
    }

    fn collect_fields(&self, class: TypeIndex, base_off: u64, visited: &mut HashSet<(TypeIndex, u64)>, out: &mut Vec<InheritedField>) {
        if !visited.insert((class, base_off)) {
            return;
        }
        let owner = self.name(class);
        for (boff, base_ty) in self.bases(class) {
            self.collect_fields(base_ty, base_off + boff as u64, visited, out);
        }
        for f in self.fields(class) {
            let size = self.size(f.ty).unwrap_or(0);
            let bitfield = self.bitfield_info(f.ty);
            out.push(InheritedField {
                owner: owner.clone(),
                offset: base_off + f.offset,
                size,
                name: f.name,
                ty_name: self.name(f.ty),
                ty: f.ty,
                bitfield,
            });
        }
    }

    /// All virtual methods across `class` and its primary base chain, keyed by vtable slot.
    pub fn all_virtuals(&self, class: TypeIndex) -> HashMap<u32, String> {
        let mut out = HashMap::new();
        let mut visited = HashSet::new();
        self.collect_virtuals(self.resolve(class), &mut visited, &mut out);
        out
    }

    fn collect_virtuals(&self, class: TypeIndex, visited: &mut HashSet<TypeIndex>, out: &mut HashMap<u32, String>) {
        if !visited.insert(class) {
            return;
        }
        for (boff, base_ty) in self.bases(class) {
            if boff == 0 {
                self.collect_virtuals(base_ty, visited, out);
            }
        }
        let cname = self.name(class);
        for m in self.introduced_virtuals(class) {
            out.insert(m.slot, format!("{cname}::{}", m.name));
        }
    }

    /// Returns `base_name` plus every class in the PDB that inherits from it (directly or transitively).
    pub fn derived_classes(&self, base_name: &str) -> HashSet<String> {
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for (cname, &idx) in &self.defs {
            for (_, bidx) in self.bases(idx) {
                let bname = self.name(bidx);
                children.entry(bname).or_default().push(cname.clone());
            }
        }
        let mut result = HashSet::new();
        let mut stack = vec![base_name.to_string()];
        while let Some(cur) = stack.pop() {
            if result.insert(cur.clone()) {
                if let Some(subs) = children.get(&cur) {
                    for s in subs {
                        stack.push(s.clone());
                    }
                }
            }
        }
        result
    }

    /// Searches direct fields of all defined classes whose name contains `needle` (case-insensitive).
    pub fn search_fields(&self, needle: &str) -> Vec<(String, Field, Option<(u8, u8)>, u64)> {
        let nl = needle.to_ascii_lowercase();
        let mut out = Vec::new();
        for (cname, &idx) in &self.defs {
            if !matches!(self.get(idx), Some(TypeData::Class(_))) {
                continue;
            }
            for f in self.fields(idx) {
                if f.name.to_ascii_lowercase().contains(&nl) {
                    let bf = self.bitfield_info(f.ty);
                    let sz = self.size(f.ty).unwrap_or(0);
                    out.push((cname.clone(), f, bf, sz));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.offset.cmp(&b.1.offset)));
        out
    }

    /// Lookup a class definition, trying exact match then UE prefix fallback (A/U/F/S/I).
    pub fn find_class(&self, name: &str) -> Option<(String, TypeIndex)> {
        if let Some(idx) = self.def(name) {
            return Some((name.to_string(), idx));
        }
        for prefix in ["A", "U", "F", "S", "I"] {
            let cand = format!("{prefix}{name}");
            if let Some(idx) = self.def(&cand) {
                return Some((cand, idx));
            }
        }
        None
    }

    /// Virtual methods this class introduces (overrides reuse the base's slot).
    pub fn introduced_virtuals(&self, class: TypeIndex) -> Vec<VMethod> {
        let mut out = vec![];
        let mut push = |name: &str, mt: TypeIndex, off: Option<u32>| {
            let Some(off) = off else { return };
            if let Some(TypeData::MemberFunction(f)) = self.get(mt) {
                let args = match self.get(f.argument_list) {
                    Some(TypeData::ArgumentList(a)) => a.arguments,
                    _ => vec![],
                };
                out.push(VMethod { slot: off / 8, name: name.to_string(), ret: f.return_type, args });
            }
        };
        for f in self.class_fields(class) {
            match f {
                ParsedFieldEntry::Method { name, method_type, vtable_offset } => {
                    push(&name, method_type, vtable_offset)
                }
                ParsedFieldEntry::OverloadedMethod { name, method_list } => {
                    if let Some(TypeData::MethodList(l)) = self.get(method_list) {
                        for e in l.methods {
                            push(&name, e.method_type, e.vtable_offset);
                        }
                    }
                }
                _ => {}
            }
        }
        out.sort_by_key(|m| m.slot);
        out
    }
}

/// Read the raw TPI stream (MSF Stream 2) from an open PDB for use with [`Types::with_raw_tpi`].
pub fn read_raw_tpi<'s, S: pdb::Source<'s> + 's>(pdb: &mut pdb::PDB<'s, S>) -> Option<Vec<u8>> {
    pdb.raw_stream(pdb::StreamIndex(2))
        .ok()
        .flatten()
        .map(|s| s.as_slice().to_vec())
}

/// Lazy fallback when [`Types::new`] encounters a `LF_INDEX`-chained `LF_FIELDLIST` without
/// having received the raw TPI stream from the caller (e.g. `ark-render/build.rs`).
fn load_fallback_raw_tpi(expected_len: usize) -> Option<RawTpi> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("ARK_DIR") {
        if !d.is_empty() {
            dirs.push(PathBuf::from(d));
        }
    }
    for cand in [
        "/srv/ark/winclient/game",
        "/srv/ark/server",
        r"C:\Program Files (x86)\Steam\steamapps\common\ARK",
        r"D:\SteamLibrary\steamapps\common\ARK",
        r"E:\SteamLibrary\steamapps\common\ARK",
    ] {
        dirs.push(PathBuf::from(cand));
    }
    for dir in dirs {
        for pdb_name in ["ShooterGame.pdb", "ShooterGameServer.pdb"] {
            let p = dir.join("ShooterGame").join("Binaries").join("Win64").join(pdb_name);
            let Ok(file) = std::fs::File::open(&p) else { continue };
            let Ok(mut pdb) = pdb::PDB::open(file) else { continue };
            let Some(bytes) = read_raw_tpi(&mut pdb) else { continue };
            if let Some(rt) = RawTpi::parse(bytes, Some(expected_len)) {
                return Some(rt);
            }
        }
    }
    None
}

impl RawTpi {
    fn parse(data: Vec<u8>, expected_count: Option<usize>) -> Option<Self> {
        if data.len() < 16 {
            return None;
        }
        let header_size = u32::from_le_bytes(data[4..8].try_into().ok()?) as usize;
        let min_idx = u32::from_le_bytes(data[8..12].try_into().ok()?);
        let max_idx = u32::from_le_bytes(data[12..16].try_into().ok()?);
        if max_idx < min_idx || header_size > data.len() {
            return None;
        }
        let count = (max_idx - min_idx) as usize;
        if let Some(exp) = expected_count {
            if count != exp {
                return None;
            }
        }
        let mut field_lists = HashMap::new();
        let mut pos = header_size;
        let mut idx = min_idx;
        while idx < max_idx && pos + 2 <= data.len() {
            let rec_len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            let body_start = pos + 2;
            if body_start + rec_len > data.len() {
                break;
            }
            if rec_len >= 2 {
                let kind = u16::from_le_bytes([data[body_start], data[body_start + 1]]);
                if kind == 0x1203 {
                    // LF_FIELDLIST
                    field_lists.insert(idx, (body_start as u32, rec_len as u16));
                }
            }
            pos = body_start + rec_len;
            idx += 1;
        }
        Some(Self { data, field_lists })
    }

    fn parse_field_list(&self, ti: TypeIndex) -> Option<(Vec<ParsedFieldEntry>, Option<TypeIndex>)> {
        let &(off, len) = self.field_lists.get(&ti.0)?;
        let body = self.data.get(off as usize..off as usize + len as usize)?;
        Some(parse_raw_field_list(body))
    }
}

fn read_u16(b: &[u8], pos: &mut usize) -> Option<u16> {
    let s = b.get(*pos..*pos + 2)?;
    *pos += 2;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(b: &[u8], pos: &mut usize) -> Option<u32> {
    let s = b.get(*pos..*pos + 4)?;
    *pos += 4;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64(b: &[u8], pos: &mut usize) -> Option<u64> {
    let s = b.get(*pos..*pos + 8)?;
    *pos += 8;
    Some(u64::from_le_bytes(s.try_into().ok()?))
}

fn read_cv_numeric(b: &[u8], pos: &mut usize) -> Option<u64> {
    let leaf = read_u16(b, pos)?;
    if leaf < 0x8000 {
        return Some(leaf as u64);
    }
    match leaf {
        0x8000 => {
            let v = *b.get(*pos)? as u64;
            *pos += 1;
            Some(v)
        }
        0x8001 | 0x8002 => read_u16(b, pos).map(|v| v as u64),
        0x8003 | 0x8004 => read_u32(b, pos).map(|v| v as u64),
        0x8009 | 0x800a => read_u64(b, pos),
        _ => None,
    }
}

fn read_cv_string(leaf: u16, b: &[u8], pos: &mut usize) -> Option<String> {
    if leaf > 0x1500 {
        let start = *pos;
        let nul = b[start..].iter().position(|&c| c == 0)?;
        let s = String::from_utf8_lossy(&b[start..start + nul]).into_owned();
        *pos = start + nul + 1;
        Some(s)
    } else {
        let len = *b.get(*pos)? as usize;
        *pos += 1;
        let s = String::from_utf8_lossy(b.get(*pos..*pos + len)?).into_owned();
        *pos += len;
        Some(s)
    }
}

fn parse_raw_field_list(body: &[u8]) -> (Vec<ParsedFieldEntry>, Option<TypeIndex>) {
    let mut out = Vec::new();
    let mut continuation = None;
    if body.len() < 2 || u16::from_le_bytes([body[0], body[1]]) != 0x1203 {
        return (out, continuation);
    }
    let mut pos = 2usize;
    while pos + 2 <= body.len() {
        let Some(leaf) = read_u16(body, &mut pos) else { break };
        match leaf {
            // LF_INDEX: leaf(2) + pad0(2) + TypeIndex(4)
            0x1404 => {
                let Some(_pad0) = read_u16(body, &mut pos) else { break };
                let Some(ti) = read_u32(body, &mut pos) else { break };
                continuation = Some(TypeIndex(ti));
            }
            // LF_BCLASS | LF_BINTERFACE
            0x1400 | 0x151a => {
                let Some(_attr) = read_u16(body, &mut pos) else { break };
                let Some(base_ti) = read_u32(body, &mut pos) else { break };
                let Some(offset) = read_cv_numeric(body, &mut pos) else { break };
                out.push(ParsedFieldEntry::BaseClass {
                    offset: offset as u32,
                    base_class: TypeIndex(base_ti),
                });
            }
            // LF_VBCLASS | LF_IVBCLASS
            0x1401 | 0x1402 => {
                if read_u16(body, &mut pos).is_none()
                    || read_u32(body, &mut pos).is_none()
                    || read_u32(body, &mut pos).is_none()
                    || read_cv_numeric(body, &mut pos).is_none()
                    || read_cv_numeric(body, &mut pos).is_none()
                {
                    break;
                }
            }
            // LF_MEMBER | LF_MEMBER_ST
            0x150d | 0x1405 => {
                let Some(_attr) = read_u16(body, &mut pos) else { break };
                let Some(ty) = read_u32(body, &mut pos) else { break };
                let Some(offset) = read_cv_numeric(body, &mut pos) else { break };
                let Some(name) = read_cv_string(leaf, body, &mut pos) else { break };
                out.push(ParsedFieldEntry::Member { offset, name, ty: TypeIndex(ty) });
            }
            // LF_STMEMBER | LF_STMEMBER_ST
            0x150e | 0x1406 => {
                if read_u16(body, &mut pos).is_none()
                    || read_u32(body, &mut pos).is_none()
                    || read_cv_string(leaf, body, &mut pos).is_none()
                {
                    break;
                }
            }
            // LF_METHOD | LF_METHOD_ST
            0x150f | 0x1407 => {
                let Some(_count) = read_u16(body, &mut pos) else { break };
                let Some(mlist) = read_u32(body, &mut pos) else { break };
                let Some(name) = read_cv_string(leaf, body, &mut pos) else { break };
                out.push(ParsedFieldEntry::OverloadedMethod {
                    name,
                    method_list: TypeIndex(mlist),
                });
            }
            // LF_ONEMETHOD | LF_ONEMETHOD_ST
            0x1511 | 0x140b => {
                let Some(attr) = read_u16(body, &mut pos) else { break };
                let Some(mtype) = read_u32(body, &mut pos) else { break };
                let mprop = (attr >> 2) & 0x7;
                let vtable_offset = if matches!(mprop, 4 | 6) {
                    let Some(v) = read_u32(body, &mut pos) else { break };
                    Some(v)
                } else {
                    None
                };
                let Some(name) = read_cv_string(leaf, body, &mut pos) else { break };
                out.push(ParsedFieldEntry::Method {
                    name,
                    method_type: TypeIndex(mtype),
                    vtable_offset,
                });
            }
            // LF_NESTTYPE | LF_NESTTYPE_ST | LF_NESTTYPEEX | LF_NESTTYPEEX_ST
            0x1510 | 0x1408 | 0x1512 | 0x140d => {
                if read_u16(body, &mut pos).is_none()
                    || read_u32(body, &mut pos).is_none()
                    || read_cv_string(leaf, body, &mut pos).is_none()
                {
                    break;
                }
            }
            // LF_VFUNCTAB
            0x1409 => {
                if read_u16(body, &mut pos).is_none() || read_u32(body, &mut pos).is_none() {
                    break;
                }
            }
            // LF_VFUNCOFF
            0x140c => {
                if read_u16(body, &mut pos).is_none()
                    || read_u32(body, &mut pos).is_none()
                    || read_u32(body, &mut pos).is_none()
                {
                    break;
                }
            }
            // LF_ENUMERATE | LF_ENUMERATE_ST
            0x1502 | 0x0403 => {
                if read_u16(body, &mut pos).is_none()
                    || read_cv_numeric(body, &mut pos).is_none()
                    || read_cv_string(leaf, body, &mut pos).is_none()
                {
                    break;
                }
            }
            _ => break,
        }
        // CodeView sub-record alignment padding (0xf0..=0xff).
        while pos < body.len() && body[pos] >= 0xf0 {
            let pad = body[pos];
            let step = if pad > 0xf0 { (pad & 0x0f) as usize } else { 1 };
            pos = pos.saturating_add(step);
        }
    }
    (out, continuation)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_u16(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    fn push_u32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    #[test]
    fn raw_field_list_parses_lf_index_with_pad0() {
        let mut body = Vec::new();
        push_u16(&mut body, 0x1203); // LF_FIELDLIST
        // LF_BCLASS: attr=3, base=0x1001, offset=0
        push_u16(&mut body, 0x1400);
        push_u16(&mut body, 3);
        push_u32(&mut body, 0x1001);
        push_u16(&mut body, 0);
        // Padding to 4-byte boundary (2 bytes: 0xf2 0xf1)
        body.extend_from_slice(&[0xf2, 0xf1]);
        // LF_MEMBER: attr=3, ty=0x0040, offset=0x1234, name="DinoNameTag\0"
        push_u16(&mut body, 0x150d);
        push_u16(&mut body, 3);
        push_u32(&mut body, 0x0040);
        push_u16(&mut body, 0x1234);
        body.extend_from_slice(b"DinoNameTag\0");
        // LF_ONEMETHOD (intro virtual: mprop=4 -> attr = 4 << 2 = 0x10), vtable_offset=0x18
        push_u16(&mut body, 0x1511);
        push_u16(&mut body, 0x0010);
        push_u32(&mut body, 0x2002);
        push_u32(&mut body, 0x18);
        body.extend_from_slice(b"GetDino\0");
        // LF_INDEX: leaf=0x1404, pad0=0x0000, continuation=0x0005_1234
        push_u16(&mut body, 0x1404);
        push_u16(&mut body, 0x0000);
        push_u32(&mut body, 0x0005_1234);

        let (entries, cont) = parse_raw_field_list(&body);
        assert_eq!(cont, Some(TypeIndex(0x0005_1234)));
        assert_eq!(entries.len(), 3);
        match &entries[0] {
            ParsedFieldEntry::BaseClass { offset, base_class } => {
                assert_eq!(*offset, 0);
                assert_eq!(*base_class, TypeIndex(0x1001));
            }
            _ => panic!("expected BaseClass"),
        }
        match &entries[1] {
            ParsedFieldEntry::Member { offset, name, ty } => {
                assert_eq!(*offset, 0x1234);
                assert_eq!(name, "DinoNameTag");
                assert_eq!(*ty, TypeIndex(0x0040));
            }
            _ => panic!("expected Member"),
        }
        match &entries[2] {
            ParsedFieldEntry::Method { name, method_type, vtable_offset } => {
                assert_eq!(name, "GetDino");
                assert_eq!(*method_type, TypeIndex(0x2002));
                assert_eq!(*vtable_offset, Some(0x18));
            }
            _ => panic!("expected Method"),
        }
    }
}
