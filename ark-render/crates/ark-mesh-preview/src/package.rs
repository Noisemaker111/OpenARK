//! Cooked UE4.5-ARK packages (file version 404/405, licensee 10): name, import and export tables,
//! and tagged properties with object references resolved to `/Game/...` paths.

use std::path::Path;

pub const PACKAGE_TAG: u32 = 0x9e2a_83c1;

/// A bounds-checked little-endian cursor. Every read past the end is an `Err`.
#[derive(Clone)]
pub struct Reader<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8], pos: usize) -> Self {
        Self { buf, pos }
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        let end = end.ok_or_else(|| format!("read of {n} bytes at {} past {}", self.pos, self.buf.len()))?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    pub fn skip(&mut self, n: usize) -> Result<(), String> {
        self.bytes(n).map(|_| ())
    }

    pub fn u8(&mut self) -> Result<u8, String> {
        Ok(self.bytes(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().map_err(|_| "u16")?))
    }

    pub fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.bytes(4)?.try_into().map_err(|_| "i32")?))
    }

    pub fn u32(&mut self) -> Result<u32, String> {
        Ok(self.i32()? as u32)
    }

    pub fn i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.bytes(8)?.try_into().map_err(|_| "i64")?))
    }

    pub fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub fn vec3(&mut self) -> Result<[f32; 3], String> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    /// An array count, rejected when it cannot fit in what is left (`min_elem` bytes each).
    pub fn count(&mut self, min_elem: usize) -> Result<usize, String> {
        let n = self.i32()?;
        let n = usize::try_from(n).map_err(|_| format!("negative count {n} at {}", self.pos - 4))?;
        if n.saturating_mul(min_elem.max(1)) > self.buf.len() - self.pos {
            return Err(format!("count {n} x {min_elem} exceeds the file at {}", self.pos - 4));
        }
        Ok(n)
    }

    pub fn fstring(&mut self) -> Result<String, String> {
        let n = self.i32()?;
        if n == 0 {
            return Ok(String::new());
        }
        if n > 0 {
            let b = self.bytes(n as usize)?;
            return Ok(String::from_utf8_lossy(&b[..b.len() - 1]).into_owned());
        }
        let b = self.bytes(n.unsigned_abs() as usize * 2)?;
        let wide: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Ok(String::from_utf16_lossy(&wide[..wide.len() - 1]))
    }
}

#[derive(Debug)]
pub struct Import {
    pub class_name: String,
    pub outer: i32,
    pub name: String,
}

#[derive(Debug)]
pub struct Export {
    pub class_index: i32,
    pub super_index: i32,
    pub outer: i32,
    pub name: String,
    pub size: usize,
    pub offset: usize,
}

/// What a package object index points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjRef {
    /// `/Game/...` or `/Script/...` for an import; empty for an object in the same package.
    pub package: String,
    pub name: String,
    pub class: String,
    /// 1-based export index for a same-package object, else 0.
    pub export: usize,
}

pub struct Package {
    pub data: Vec<u8>,
    pub version: i32,
    pub names: Vec<String>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    /// Where the appended bulk data starts.
    pub bulk_start: usize,
}

impl Package {
    pub fn read(path: &Path) -> Result<Self, String> {
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(data).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        let mut r = Reader::new(&data, 0);
        if r.u32()? != PACKAGE_TAG {
            return Err("not a cooked UE4 package".into());
        }
        r.skip(8)?; // legacy and UE3 versions
        let version = r.i32()?;
        r.skip(4)?;
        let custom = r.count(20)?;
        r.skip(custom * 20)?;
        r.skip(4)?; // header size
        r.fstring()?;
        r.skip(4)?; // package flags
        let (name_count, name_offset) = (r.i32()?, r.i32()?);
        let (export_count, export_offset) = (r.i32()?, r.i32()?);
        let (import_count, import_offset) = (r.i32()?, r.i32()?);
        let depends_offset = r.i32()?;
        // The bulk data start offset is the 64-bit value 16 bytes before the name table.
        let at = usize::try_from(name_offset).ok().and_then(|n| n.checked_sub(16)).ok_or("name table offset")?;
        let bulk_start = usize::try_from(Reader::new(&data, at).i64()?).map_err(|_| "negative bulk data offset")?;

        let mut nr = Reader::new(&data, name_offset as usize);
        let mut names = Vec::with_capacity(name_count.max(0) as usize);
        for _ in 0..name_count {
            names.push(nr.fstring()?);
        }
        let name = |i: i32, n: i32| -> String {
            let base = names.get(i as usize).cloned().unwrap_or_default();
            if n > 0 { format!("{base}_{}", n - 1) } else { base }
        };

        let mut ir = Reader::new(&data, import_offset as usize);
        let mut imports = Vec::with_capacity(import_count.max(0) as usize);
        for _ in 0..import_count {
            ir.skip(8)?; // class package
            let class_name = name(ir.i32()?, ir.i32()?);
            let outer = ir.i32()?;
            let object = name(ir.i32()?, ir.i32()?);
            imports.push(Import { class_name, outer, name: object });
        }

        let span = depends_offset - export_offset;
        let stride = if export_count > 0 && span > 0 && span % export_count == 0 { (span / export_count) as usize } else { 68 };
        let mut exports = Vec::with_capacity(export_count.max(0) as usize);
        for i in 0..export_count.max(0) as usize {
            let mut er = Reader::new(&data, export_offset as usize + i * stride);
            let (class_index, super_index, outer) = (er.i32()?, er.i32()?, er.i32()?);
            let object = name(er.i32()?, er.i32()?);
            er.skip(4)?; // object flags
            let (size, offset) = if stride >= 76 { (er.i64()?, er.i64()?) } else { (i64::from(er.i32()?), i64::from(er.i32()?)) };
            exports.push(Export { class_index, super_index, outer, name: object, size: size.max(0) as usize, offset: offset.max(0) as usize });
        }
        Ok(Self { data, version, names, imports, exports, bulk_start })
    }

    pub fn fname(&self, r: &mut Reader<'_>) -> Result<String, String> {
        let (i, n) = (r.i32()?, r.i32()?);
        let base = self.names.get(i as usize).ok_or_else(|| format!("name index {i} out of range"))?;
        Ok(if n > 0 { format!("{base}_{}", n - 1) } else { base.clone() })
    }

    pub fn resolve(&self, index: i32) -> Option<ObjRef> {
        if index < 0 {
            let im = self.imports.get((-index - 1) as usize)?;
            let mut root = im;
            for _ in 0..16 {
                match self.imports.get((-root.outer - 1).max(0) as usize) {
                    Some(up) if root.outer < 0 => root = up,
                    _ => break,
                }
            }
            let package = if root.name.starts_with('/') { root.name.clone() } else { String::new() };
            return Some(ObjRef { package, name: im.name.clone(), class: im.class_name.clone(), export: 0 });
        }
        let ex = self.exports.get((index - 1).max(0) as usize).filter(|_| index > 0)?;
        let class = self.resolve_class(ex.class_index);
        Some(ObjRef { package: String::new(), name: ex.name.clone(), class, export: index as usize })
    }

    fn resolve_class(&self, class_index: i32) -> String {
        if class_index < 0 {
            self.imports.get((-class_index - 1) as usize).map(|i| i.name.clone()).unwrap_or_default()
        } else {
            self.exports.get((class_index - 1).max(0) as usize).map(|e| e.name.clone()).unwrap_or_default()
        }
    }

    pub fn class_of(&self, export: &Export) -> String {
        self.resolve_class(export.class_index)
    }

    pub fn export_of_class(&self, class: &str) -> Option<&Export> {
        self.exports.iter().find(|e| self.class_of(e) == class)
    }

    /// The tagged properties at the start of `export`, and where its native data begins.
    pub fn properties(&self, export: &Export) -> Result<(Props, usize), String> {
        let end = export.offset.checked_add(export.size).filter(|&e| e <= self.data.len()).ok_or("export past the file")?;
        let mut r = Reader::new(&self.data[..end], export.offset);
        let props = self.tagged(&mut r, 0)?;
        Ok((props, r.pos))
    }

    fn tagged(&self, r: &mut Reader<'_>, depth: u32) -> Result<Props, String> {
        let mut out = Props::default();
        for _ in 0..4096 {
            if r.pos + 8 > r.buf.len() {
                break;
            }
            let name = self.fname(r)?;
            if name == "None" {
                break;
            }
            let kind = self.fname(r)?;
            let size = r.i32()?;
            let index = r.i32()?;
            let size = usize::try_from(size).map_err(|_| format!("negative size for {name}"))?;
            let value = if kind == "BoolProperty" {
                Value::Bool(r.u8()? != 0)
            } else {
                let extra = match kind.as_str() {
                    "StructProperty" | "ByteProperty" | "ArrayProperty" => self.fname(r)?,
                    _ => String::new(),
                };
                let start = r.pos;
                let body = r.bytes(size)?;
                self.value(&r.buf[..start + body.len()], start, &kind, &extra, depth)?
            };
            out.0.push((name, index.max(0) as u32, value));
        }
        Ok(out)
    }

    fn value(&self, buf: &[u8], start: usize, kind: &str, extra: &str, depth: u32) -> Result<Value, String> {
        let mut r = Reader::new(buf, start);
        let size = buf.len() - start;
        Ok(match kind {
            "FloatProperty" => Value::Float(r.f32()?),
            "IntProperty" | "UInt32Property" => Value::Int(i64::from(r.i32()?)),
            "ByteProperty" if size == 8 => Value::Name(self.fname(&mut r)?),
            "ByteProperty" => Value::Int(i64::from(r.u8()?)),
            "NameProperty" => Value::Name(self.fname(&mut r)?),
            "StrProperty" => Value::Str(r.fstring()?),
            "ObjectProperty" => Value::Obj(self.resolve(r.i32()?)),
            "StructProperty" => match extra {
                "Vector" | "Rotator" => Value::Vector(r.vec3()?),
                "LinearColor" => Value::Color([r.f32()?, r.f32()?, r.f32()?, r.f32()?]),
                _ if depth < 8 && self.looks_tagged(&r) => Value::Struct(self.tagged(&mut r, depth + 1)?),
                _ => Value::Other,
            },
            "ArrayProperty" => {
                let n = r.count(0)?;
                let mut items = Vec::new();
                match extra {
                    "StructProperty" if depth < 8 && self.looks_tagged(&r) => {
                        for _ in 0..n {
                            items.push(Value::Struct(self.tagged(&mut r, depth + 1)?));
                        }
                    }
                    "ObjectProperty" => {
                        for _ in 0..n {
                            items.push(Value::Obj(self.resolve(r.i32()?)));
                        }
                    }
                    "NameProperty" => {
                        for _ in 0..n {
                            items.push(Value::Name(self.fname(&mut r)?));
                        }
                    }
                    "StrProperty" => {
                        for _ in 0..n {
                            items.push(Value::Str(r.fstring()?));
                        }
                    }
                    "IntProperty" => {
                        for _ in 0..n {
                            items.push(Value::Int(i64::from(r.i32()?)));
                        }
                    }
                    "ByteProperty" => items.extend(r.bytes(n)?.iter().map(|&b| Value::Int(i64::from(b)))),
                    // Structs with a native layout stay bytes for their owner to read.
                    "StructProperty" => return Ok(Value::Raw(n, buf[r.pos..].to_vec())),
                    _ => {}
                }
                Value::Array(items)
            }
            _ => Value::Other,
        })
    }

    fn looks_tagged(&self, r: &Reader<'_>) -> bool {
        let mut p = r.clone();
        let Ok(name) = self.fname(&mut p) else { return false };
        name == "None" || self.fname(&mut p).is_ok_and(|t| t.ends_with("Property"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Float(f32),
    Int(i64),
    Bool(bool),
    Name(String),
    Str(String),
    Obj(Option<ObjRef>),
    Vector([f32; 3]),
    Color([f32; 4]),
    Array(Vec<Value>),
    Struct(Props),
    /// An array of natively serialized structs: how many, and their bytes.
    Raw(usize, Vec<u8>),
    Other,
}

/// `(name, fixed-array slot, value)` in serialized order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Props(pub Vec<(String, u32, Value)>);

impl Props {
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.iter().find(|(n, i, _)| n == name && *i == 0).map(|(_, _, v)| v)
    }

    pub fn slot(&self, name: &str, index: u32) -> Option<&Value> {
        self.0.iter().find(|(n, i, _)| n == name && *i == index).map(|(_, _, v)| v)
    }

    pub fn obj(&self, name: &str) -> Option<&ObjRef> {
        match self.get(name) {
            Some(Value::Obj(Some(o))) => Some(o),
            _ => None,
        }
    }

    pub fn float(&self, name: &str) -> Option<f32> {
        match self.get(name) {
            Some(Value::Float(v)) => Some(*v),
            Some(Value::Int(v)) => Some(*v as f32),
            _ => None,
        }
    }

    pub fn vector(&self, name: &str) -> Option<[f32; 3]> {
        match self.get(name) {
            Some(Value::Vector(v)) => Some(*v),
            _ => None,
        }
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Some(Value::Str(s) | Value::Name(s)) => Some(s),
            _ => None,
        }
    }

    pub fn array(&self, name: &str) -> &[Value] {
        match self.get(name) {
            Some(Value::Array(a)) => a,
            _ => &[],
        }
    }

    /// `self` (a parent class) overlaid with `child`'s overrides.
    pub fn overlay(&mut self, child: Props) {
        for (name, index, value) in child.0 {
            match self.0.iter_mut().find(|(n, i, _)| *n == name && *i == index) {
                Some(slot) => slot.2 = value,
                None => self.0.push((name, index, value)),
            }
        }
    }
}
