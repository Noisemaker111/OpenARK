// sdk_json.rs — Fast zero-dependency RFC-8259 streaming parser for UE 5.8.3 sdk-server.json dumps.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkField {
    pub name: String,
    pub prop_type: String,
    pub sub_type: String,
    pub offset: i32,
    pub size: i32,
    pub array_dim: i32,
    pub flags: u64,
    pub bool_mask: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkFunc {
    pub name: String,
    pub rva: u32,
    pub flags: u32,
    pub parms_size: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkType {
    pub name: String,
    pub kind: String,
    pub super_name: String,
    pub size: i32,
    pub align: u16,
    pub flags: u32,
    pub fields: Vec<SdkField>,
    pub funcs: Vec<SdkFunc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SdkStats {
    pub live_objects: usize,
    pub classes: usize,
    pub structs: usize,
    pub fields: usize,
    pub ufuncs: usize,
}

#[derive(Debug, Clone)]
pub struct SdkDb {
    pub schema: u32,
    pub target: String,
    pub exe_timestamp: u32,
    pub exe_size: u32,
    pub ue_version: String,
    pub stats: SdkStats,
    pub types: Vec<SdkType>,
    by_name_lower: HashMap<String, usize>,
}

impl SdkDb {
    pub fn empty(target: &str, ue_version: &str) -> Self {
        Self {
            schema: 1,
            target: target.to_owned(),
            exe_timestamp: 0,
            exe_size: 0,
            ue_version: ue_version.to_owned(),
            stats: SdkStats::default(),
            types: Vec::new(),
            by_name_lower: HashMap::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::parse_json(&bytes)
    }

    pub fn parse_json(bytes: &[u8]) -> Result<Self, String> {
        let mut p = JsonCursor::new(bytes);
        let mut schema = 1u32;
        let mut target = String::new();
        let mut exe_timestamp = 0u32;
        let mut exe_size = 0u32;
        let mut ue_version = String::new();
        let mut stats = SdkStats::default();
        let mut has_stats = false;
        let mut types = Vec::new();

        p.expect_byte(b'{')?;
        if p.peek() != Some(b'}') {
            loop {
                let key = p.read_string()?;
                p.expect_byte(b':')?;
                match key.as_str() {
                    "schema" => schema = p.read_u64()? as u32,
                    "target" => target = p.read_string()?,
                    "exe_timestamp" => exe_timestamp = parse_hex_u32(&p.read_string()?),
                    "exe_size" => exe_size = parse_hex_u32(&p.read_string()?),
                    "ue_version" => ue_version = p.read_string()?,
                    "stats" => {
                        stats = p.read_stats_obj()?;
                        has_stats = true;
                    }
                    "types" => types = p.read_types_array()?,
                    _ => p.skip_value()?,
                }
                if p.peek() == Some(b',') {
                    p.pos += 1;
                } else {
                    break;
                }
            }
        }
        p.expect_byte(b'}')?;

        if !has_stats {
            for t in &types {
                if t.kind == "class" {
                    stats.classes += 1;
                } else {
                    stats.structs += 1;
                }
                stats.fields += t.fields.len();
                stats.ufuncs += t.funcs.len();
            }
        }

        let mut by_name_lower = HashMap::with_capacity(types.len());
        for (i, t) in types.iter().enumerate() {
            by_name_lower.insert(t.name.to_ascii_lowercase(), i);
        }

        Ok(Self {
            schema,
            target,
            exe_timestamp,
            exe_size,
            ue_version,
            stats,
            types,
            by_name_lower,
        })
    }

    pub fn get_exact(&self, name: &str) -> Option<&SdkType> {
        let idx = *self.by_name_lower.get(&name.to_ascii_lowercase())?;
        self.types.get(idx)
    }

    /// Return inheritance chain starting at `ty` (`[ty, Super, SuperSuper, ...]`), cycle-safe.
    pub fn super_chain<'a>(&'a self, ty: &'a SdkType) -> Vec<&'a SdkType> {
        let mut chain = vec![ty];
        let mut seen = HashSet::new();
        seen.insert(ty.name.to_ascii_lowercase());
        let mut cur = ty;
        for _ in 0..64 {
            if cur.super_name.is_empty() {
                break;
            }
            let key = cur.super_name.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                break;
            }
            match self.by_name_lower.get(&key).and_then(|&i| self.types.get(i)) {
                Some(parent) => {
                    chain.push(parent);
                    cur = parent;
                }
                None => break,
            }
        }
        chain
    }
}

pub fn parse_hex_u32(raw: &str) -> u32 {
    let clean = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
    u32::from_str_radix(clean, 16).unwrap_or(0)
}

struct JsonCursor<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.b.len() {
            match self.b[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    #[inline]
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.b.get(self.pos).copied()
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        self.skip_ws();
        match self.b.get(self.pos) {
            Some(&c) if c == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(format!(
                "JSON parse error at offset {}: expected '{}', got {:?}",
                self.pos,
                expected as char,
                other.map(|c| *c as char)
            )),
        }
    }

    fn read_string(&mut self) -> Result<String, String> {
        self.expect_byte(b'"')?;
        let start = self.pos;
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c == b'"' {
                let s = std::str::from_utf8(&self.b[start..self.pos])
                    .map_err(|e| format!("invalid utf8 in json string: {e}"))?
                    .to_owned();
                self.pos += 1;
                return Ok(s);
            }
            if c == b'\\' {
                break;
            }
            self.pos += 1;
        }
        let mut out = String::from_utf8_lossy(&self.b[start..self.pos]).into_owned();
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            self.pos += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self.b.get(self.pos).ok_or("EOF in json escape")?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'u' => {
                            let hex = self
                                .b
                                .get(self.pos..self.pos + 4)
                                .ok_or("EOF in \\uXXXX")?;
                            let hex_s = std::str::from_utf8(hex).map_err(|_| "bad \\uXXXX")?;
                            let code = u32::from_str_radix(hex_s, 16)
                                .map_err(|_| "bad hex in \\uXXXX")?;
                            self.pos += 4;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                        other => out.push(other as char),
                    }
                }
                other => out.push(other as char),
            }
        }
        Err("unterminated JSON string".into())
    }

    fn read_i64(&mut self) -> Result<i64, String> {
        self.skip_ws();
        let start = self.pos;
        if self.pos < self.b.len() && self.b[self.pos] == b'-' {
            self.pos += 1;
        }
        while self.pos < self.b.len() && self.b[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.pos]).map_err(|_| "bad int")?;
        s.parse::<i64>()
            .map_err(|e| format!("bad JSON i64 '{s}' at {start}: {e}"))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.b.len() && self.b[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.pos]).map_err(|_| "bad uint")?;
        s.parse::<u64>()
            .map_err(|e| format!("bad JSON u64 '{s}' at {start}: {e}"))
    }

    fn skip_value(&mut self) -> Result<(), String> {
        match self.peek().ok_or("EOF skipping JSON value")? {
            b'"' => {
                let _ = self.read_string()?;
                Ok(())
            }
            b'{' => {
                self.pos += 1;
                if self.peek() != Some(b'}') {
                    loop {
                        let _ = self.read_string()?;
                        self.expect_byte(b':')?;
                        self.skip_value()?;
                        if self.peek() == Some(b',') {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                }
                self.expect_byte(b'}')
            }
            b'[' => {
                self.pos += 1;
                if self.peek() != Some(b']') {
                    loop {
                        self.skip_value()?;
                        if self.peek() == Some(b',') {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                }
                self.expect_byte(b']')
            }
            _ => {
                while self.pos < self.b.len() {
                    match self.b[self.pos] {
                        b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' => break,
                        _ => self.pos += 1,
                    }
                }
                Ok(())
            }
        }
    }

    fn read_stats_obj(&mut self) -> Result<SdkStats, String> {
        self.expect_byte(b'{')?;
        let mut st = SdkStats::default();
        if self.peek() != Some(b'}') {
            loop {
                let key = self.read_string()?;
                self.expect_byte(b':')?;
                match key.as_str() {
                    "live_objects" => st.live_objects = self.read_u64()? as usize,
                    "classes" => st.classes = self.read_u64()? as usize,
                    "structs" => st.structs = self.read_u64()? as usize,
                    "fields" => st.fields = self.read_u64()? as usize,
                    "ufuncs" => st.ufuncs = self.read_u64()? as usize,
                    _ => self.skip_value()?,
                }
                if self.peek() == Some(b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        self.expect_byte(b'}')?;
        Ok(st)
    }

    fn read_types_array(&mut self) -> Result<Vec<SdkType>, String> {
        self.expect_byte(b'[')?;
        let mut out = Vec::with_capacity(24_000);
        if self.peek() != Some(b']') {
            loop {
                out.push(self.read_type_obj()?);
                if self.peek() == Some(b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        self.expect_byte(b']')?;
        Ok(out)
    }

    fn read_type_obj(&mut self) -> Result<SdkType, String> {
        self.expect_byte(b'{')?;
        let mut name = String::new();
        let mut kind = String::new();
        let mut super_name = String::new();
        let mut size = 0i32;
        let mut align = 1u16;
        let mut flags = 0u32;
        let mut fields = Vec::new();
        let mut funcs = Vec::new();

        if self.peek() != Some(b'}') {
            loop {
                let key = self.read_string()?;
                self.expect_byte(b':')?;
                match key.as_str() {
                    "name" => name = self.read_string()?,
                    "kind" => kind = self.read_string()?,
                    "super" => super_name = self.read_string()?,
                    "size" => size = self.read_i64()? as i32,
                    "align" => align = self.read_u64()? as u16,
                    "flags" => flags = self.read_u64()? as u32,
                    "fields" => fields = self.read_fields_array()?,
                    "funcs" => funcs = self.read_funcs_array()?,
                    _ => self.skip_value()?,
                }
                if self.peek() == Some(b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        self.expect_byte(b'}')?;
        Ok(SdkType {
            name,
            kind,
            super_name,
            size,
            align,
            flags,
            fields,
            funcs,
        })
    }

    fn read_fields_array(&mut self) -> Result<Vec<SdkField>, String> {
        self.expect_byte(b'[')?;
        let mut out = Vec::new();
        if self.peek() != Some(b']') {
            loop {
                out.push(self.read_field_obj()?);
                if self.peek() == Some(b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        self.expect_byte(b']')?;
        Ok(out)
    }

    fn read_field_obj(&mut self) -> Result<SdkField, String> {
        self.expect_byte(b'{')?;
        let mut name = String::new();
        let mut prop_type = String::new();
        let mut sub_type = String::new();
        let mut offset = 0i32;
        let mut size = 0i32;
        let mut array_dim = 1i32;
        let mut flags = 0u64;
        let mut bool_mask = -1i32;

        if self.peek() != Some(b'}') {
            loop {
                let key = self.read_string()?;
                self.expect_byte(b':')?;
                match key.as_str() {
                    "name" => name = self.read_string()?,
                    "type" => prop_type = self.read_string()?,
                    "sub" => sub_type = self.read_string()?,
                    "off" => offset = self.read_i64()? as i32,
                    "size" => size = self.read_i64()? as i32,
                    "dim" => array_dim = self.read_i64()? as i32,
                    "flags" => flags = self.read_u64()?,
                    "bit" => bool_mask = self.read_i64()? as i32,
                    _ => self.skip_value()?,
                }
                if self.peek() == Some(b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        self.expect_byte(b'}')?;
        Ok(SdkField {
            name,
            prop_type,
            sub_type,
            offset,
            size,
            array_dim,
            flags,
            bool_mask,
        })
    }

    fn read_funcs_array(&mut self) -> Result<Vec<SdkFunc>, String> {
        self.expect_byte(b'[')?;
        let mut out = Vec::new();
        if self.peek() != Some(b']') {
            loop {
                out.push(self.read_func_obj()?);
                if self.peek() == Some(b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        self.expect_byte(b']')?;
        Ok(out)
    }

    fn read_func_obj(&mut self) -> Result<SdkFunc, String> {
        self.expect_byte(b'{')?;
        let mut name = String::new();
        let mut rva = 0u32;
        let mut flags = 0u32;
        let mut parms_size = 0u16;

        if self.peek() != Some(b'}') {
            loop {
                let key = self.read_string()?;
                self.expect_byte(b':')?;
                match key.as_str() {
                    "name" => name = self.read_string()?,
                    "rva" => rva = parse_hex_u32(&self.read_string()?),
                    "flags" => flags = self.read_u64()? as u32,
                    "parms" => parms_size = self.read_u64()? as u16,
                    _ => self.skip_value()?,
                }
                if self.peek() == Some(b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        self.expect_byte(b'}')?;
        Ok(SdkFunc {
            name,
            rva,
            flags,
            parms_size,
        })
    }
}
