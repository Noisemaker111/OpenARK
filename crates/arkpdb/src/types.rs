//! Reads class layouts and virtual method signatures from the PDB's type stream.
use pdb::{FallibleIterator, TypeData, TypeIndex};
use std::collections::{HashMap, HashSet};

pub struct Types<'s> {
    finder: pdb::TypeFinder<'s>,
    /// Full (non-forward) definition of each class/struct/enum by name.
    defs: HashMap<String, TypeIndex>,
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
        Ok(Self { finder, defs })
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

    fn field_list(&self, mut idx: Option<TypeIndex>) -> Vec<TypeData<'s>> {
        let mut out = vec![];
        while let Some(i) = idx {
            match self.get(i) {
                Some(TypeData::FieldList(fl)) => {
                    out.extend(fl.fields);
                    idx = fl.continuation;
                }
                _ => break,
            }
        }
        out
    }

    fn class_fields(&self, class: TypeIndex) -> Vec<TypeData<'s>> {
        match self.get(self.resolve(class)) {
            Some(TypeData::Class(c)) => self.field_list(c.fields),
            _ => vec![],
        }
    }

    pub fn bases(&self, class: TypeIndex) -> Vec<(u32, TypeIndex)> {
        self.class_fields(class)
            .into_iter()
            .filter_map(|f| match f {
                TypeData::BaseClass(b) => Some((b.offset, self.resolve(b.base_class))),
                _ => None,
            })
            .collect()
    }

    pub fn fields(&self, class: TypeIndex) -> Vec<Field> {
        self.class_fields(class)
            .into_iter()
            .filter_map(|f| match f {
                TypeData::Member(m) => Some(Field { offset: m.offset, name: m.name.to_string().into_owned(), ty: m.field_type }),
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
                TypeData::Method(m) => push(&m.name.to_string(), m.method_type, m.vtable_offset),
                TypeData::OverloadedMethod(o) => {
                    if let Some(TypeData::MethodList(l)) = self.get(o.method_list) {
                        for e in l.methods {
                            push(&o.name.to_string(), e.method_type, e.vtable_offset);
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
