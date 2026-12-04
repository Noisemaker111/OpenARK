//! Reads class layouts and virtual method signatures from the PDB's type stream.
use pdb::{FallibleIterator, TypeData, TypeIndex};
use std::collections::HashMap;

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
