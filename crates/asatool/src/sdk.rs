// sdk.rs — Instant (<20 ms) UE 5.8.3 runtime reflection SDK query engine (`asatool class|field|ufunc <server|client|path> <pat>`).
// Reads `target/asatool-index/sdk-{server,client}.json` written by `asa-payload` (`ASA_DUMP_SDK=1`).

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::index::resolve_index_dir;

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

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SdkDb {
    pub schema: u32,
    pub target: String,
    pub exe_timestamp: String,
    pub exe_size: String,
    pub ue_version: String,
    pub types: Vec<SdkType>,
    by_name_lower: HashMap<String, usize>,
}

impl SdkDb {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Err(format!(
                "SDK index not found at {}.\n  To generate it once (~15 s): run server with ASA_DUMP_SDK=1 (writes target/asatool-index/sdk-server.json).",
                path.display()
            ));
        }
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::parse_json(&bytes)
    }

    pub fn parse_json(bytes: &[u8]) -> Result<Self, String> {
        let mut p = JsonCursor::new(bytes);
        let mut schema = 1u32;
        let mut target = String::new();
        let mut exe_timestamp = String::new();
        let mut exe_size = String::new();
        let mut ue_version = String::new();
        let mut types = Vec::new();

        p.expect_byte(b'{')?;
        p.skip_ws();
        if p.peek() != Some(b'}') {
            loop {
                let key = p.read_string()?;
                p.expect_byte(b':')?;
                match key.as_str() {
                    "schema" => schema = p.read_u64()? as u32,
                    "target" => target = p.read_string()?,
                    "exe_timestamp" => exe_timestamp = p.read_string()?,
                    "exe_size" => exe_size = p.read_string()?,
                    "ue_version" => ue_version = p.read_string()?,
                    "types" => types = p.read_types_array()?,
                    _ => p.skip_value()?,
                }
                p.skip_ws();
                if p.peek() == Some(b',') {
                    p.pos += 1;
                } else {
                    break;
                }
            }
        }
        p.expect_byte(b'}')?;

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

    pub fn find_classes(&self, pattern: &str, limit: usize) -> Vec<&SdkType> {
        let pat = pattern.to_ascii_lowercase();
        let mut exact = Vec::new();
        let mut prefix = Vec::new();
        let mut substr = Vec::new();
        for t in &self.types {
            let nl = t.name.to_ascii_lowercase();
            if nl == pat {
                exact.push(t);
            } else if nl.starts_with(&pat) {
                prefix.push(t);
            } else if nl.contains(&pat) {
                substr.push(t);
            }
        }
        exact.extend(prefix);
        exact.extend(substr);
        exact.truncate(limit);
        exact
    }

    /// Query fields by `Class::Field` (walks Class + SuperStruct chain!) or global substring `<pat>`.
    /// Returns `(owner_class_name, defining_class_name, field)`.
    pub fn find_fields<'a>(
        &'a self,
        query: &str,
        limit: usize,
    ) -> Vec<(&'a str, &'a str, &'a SdkField)> {
        let mut out = Vec::new();
        if let Some((cls_q, fld_q)) = query.split_once("::") {
            let fld_lo = fld_q.to_ascii_lowercase();
            let roots: Vec<&SdkType> = if let Some(exact) = self.get_exact(cls_q) {
                vec![exact]
            } else {
                self.find_classes(cls_q, 16)
            };
            for root in roots {
                for ancestor in self.super_chain(root) {
                    for f in &ancestor.fields {
                        if fld_lo.is_empty() || f.name.to_ascii_lowercase().contains(&fld_lo) {
                            out.push((root.name.as_str(), ancestor.name.as_str(), f));
                            if out.len() >= limit {
                                return out;
                            }
                        }
                    }
                }
            }
            return out;
        }

        let pat = query.to_ascii_lowercase();
        // Exact field name hits first, then substring hits
        let mut sub_hits = Vec::new();
        for t in &self.types {
            for f in &t.fields {
                let nl = f.name.to_ascii_lowercase();
                if nl == pat {
                    out.push((t.name.as_str(), t.name.as_str(), f));
                    if out.len() >= limit {
                        return out;
                    }
                } else if nl.contains(&pat) && sub_hits.len() < limit {
                    sub_hits.push((t.name.as_str(), t.name.as_str(), f));
                }
            }
        }
        for hit in sub_hits {
            if out.len() >= limit {
                break;
            }
            out.push(hit);
        }
        out
    }

    /// Query UFunctions by `Class::Func` (walks Class + SuperStruct chain!) or global substring `<pat>`.
    pub fn find_ufuncs<'a>(
        &'a self,
        query: &str,
        limit: usize,
    ) -> Vec<(&'a str, &'a str, &'a SdkFunc)> {
        let mut out = Vec::new();
        if let Some((cls_q, fn_q)) = query.split_once("::") {
            let fn_lo = fn_q.to_ascii_lowercase();
            let roots: Vec<&SdkType> = if let Some(exact) = self.get_exact(cls_q) {
                vec![exact]
            } else {
                self.find_classes(cls_q, 16)
            };
            for root in roots {
                for ancestor in self.super_chain(root) {
                    for u in &ancestor.funcs {
                        if fn_lo.is_empty() || u.name.to_ascii_lowercase().contains(&fn_lo) {
                            out.push((root.name.as_str(), ancestor.name.as_str(), u));
                            if out.len() >= limit {
                                return out;
                            }
                        }
                    }
                }
            }
            return out;
        }

        let pat = query.to_ascii_lowercase();
        let mut sub_hits = Vec::new();
        for t in &self.types {
            for u in &t.funcs {
                let nl = u.name.to_ascii_lowercase();
                if nl == pat {
                    out.push((t.name.as_str(), t.name.as_str(), u));
                    if out.len() >= limit {
                        return out;
                    }
                } else if nl.contains(&pat) && sub_hits.len() < limit {
                    sub_hits.push((t.name.as_str(), t.name.as_str(), u));
                }
            }
        }
        for hit in sub_hits {
            if out.len() >= limit {
                break;
            }
            out.push(hit);
        }
        out
    }
}

/// Resolve `server` -> `target/asatool-index/sdk-server.json`, `client` -> `sdk-client.json`, or explicit JSON path.
pub fn resolve_sdk_target(arg: &str) -> PathBuf {
    if arg.eq_ignore_ascii_case("server") {
        if let Ok(v) = env::var("ASA_SERVER_SDK") {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
        resolve_index_dir().join("sdk-server.json")
    } else if arg.eq_ignore_ascii_case("client") {
        if let Ok(v) = env::var("ASA_CLIENT_SDK") {
            if !v.trim().is_empty() {
                return PathBuf::from(v);
            }
        }
        resolve_index_dir().join("sdk-client.json")
    } else {
        PathBuf::from(arg)
    }
}

fn format_field_type(f: &SdkField) -> String {
    let base = if f.sub_type.is_empty() {
        f.prop_type.clone()
    } else {
        format!("{}<{}>", f.prop_type, f.sub_type)
    };
    if f.array_dim > 1 {
        format!("{base}[{}]", f.array_dim)
    } else {
        base
    }
}

fn format_bool_suffix(f: &SdkField) -> String {
    if f.bool_mask >= 0 {
        let byte_off = (f.bool_mask >> 8) & 0xFF;
        let mask = f.bool_mask & 0xFF;
        if mask == 0xFF {
            " (native bool)".into()
        } else {
            format!(" (bitmask=0x{mask:02X}, byte+0x{byte_off:X})")
        }
    } else {
        String::new()
    }
}

fn format_func_flags(flags: u32) -> String {
    let mut tags = Vec::new();
    if (flags & 0x0000_0400) != 0 {
        tags.push("Native");
    }
    if (flags & 0x0000_0800) != 0 {
        tags.push("Event");
    }
    if (flags & 0x0000_0040) != 0 {
        tags.push("Net");
    }
    if (flags & 0x0020_0000) != 0 {
        tags.push("NetServer");
    }
    if (flags & 0x0100_0000) != 0 {
        tags.push("NetClient");
    }
    if (flags & 0x0000_4000) != 0 {
        tags.push("NetMulticast");
    }
    if (flags & 0x0400_0000) != 0 {
        tags.push("BP");
    }
    if (flags & 0x1000_0000) != 0 {
        tags.push("Pure");
    }
    if (flags & 0x0000_2000) != 0 {
        tags.push("Static");
    }
    if (flags & 0x0000_0200) != 0 {
        tags.push("Exec");
    }
    if tags.is_empty() {
        format!("0x{flags:08X}")
    } else {
        format!("0x{flags:08X} [{}]", tags.join("|"))
    }
}

pub fn run_sdk_class(sdk_path: &Path, pattern: &str, limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let db = SdkDb::load(sdk_path)?;
    let matches = db.find_classes(pattern, limit);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    if matches.is_empty() {
        println!("=== SDK CLASS [{pattern}] (0 matches, {ms:.1} ms) ===");
        return Ok(());
    }

    // If first match is exact (or unique), print its full layout + inheritance chain
    let exact_hit = matches.len() == 1 || matches[0].name.eq_ignore_ascii_case(pattern);
    if exact_hit {
        let ty = matches[0];
        let chain: Vec<&str> = db.super_chain(ty).into_iter().map(|c| c.name.as_str()).collect();
        println!(
            "=== SDK {} {} (size=0x{:X} ({}B), align={}, {ms:.1} ms) ===",
            ty.kind.to_ascii_uppercase(),
            ty.name,
            ty.size,
            ty.size,
            ty.align
        );
        println!("  chain: {}", chain.join(" : "));
        println!("  own fields ({}):", ty.fields.len());
        for f in &ty.fields {
            println!(
                "    +0x{:04X} ({:<5}) sz={:<4} {:<32} {}{}",
                f.offset,
                f.offset,
                f.size,
                format_field_type(f),
                f.name,
                format_bool_suffix(f)
            );
        }
        if !ty.funcs.is_empty() {
            println!("  own ufuncs ({}):", ty.funcs.len());
            for u in &ty.funcs {
                let rva_str = if u.rva != 0 {
                    format!("0x{:08X}", u.rva)
                } else {
                    "script/none".into()
                };
                println!(
                    "    {:<42} rva={:<12} parms={:<4} {}",
                    u.name,
                    rva_str,
                    u.parms_size,
                    format_func_flags(u.flags)
                );
            }
        }
        if matches.len() > 1 {
            println!(
                "  (+{} other substring matches; pass a narrower pattern to inspect)",
                matches.len() - 1
            );
        }
        return Ok(());
    }

    println!(
        "=== SDK CLASS [{pattern}] (showing {}, {ms:.1} ms) ===",
        matches.len()
    );
    for t in matches {
        println!(
            "  {:<6} {:<42} super={:<28} size=0x{:04X} fields={:<4} funcs={}",
            t.kind,
            t.name,
            if t.super_name.is_empty() { "-" } else { &t.super_name },
            t.size,
            t.fields.len(),
            t.funcs.len()
        );
    }
    Ok(())
}

pub fn run_sdk_field(sdk_path: &Path, query: &str, limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let db = SdkDb::load(sdk_path)?;
    let hits = db.find_fields(query, limit);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    println!("=== SDK FIELD [{query}] ({} shown, {ms:.1} ms) ===", hits.len());
    for (root, owner, f) in hits {
        let inh = if root != owner {
            format!(" [inherited from {owner}]")
        } else {
            String::new()
        };
        println!(
            "  {}::{}  +0x{:04X} ({})  sz={}  {}{}{}",
            root,
            f.name,
            f.offset,
            f.offset,
            f.size,
            format_field_type(f),
            format_bool_suffix(f),
            inh
        );
    }
    Ok(())
}

pub fn run_sdk_ufunc(sdk_path: &Path, query: &str, limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let db = SdkDb::load(sdk_path)?;
    let hits = db.find_ufuncs(query, limit);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;

    println!("=== SDK UFUNC [{query}] ({} shown, {ms:.1} ms) ===", hits.len());
    for (root, owner, u) in hits {
        let inh = if root != owner {
            format!(" [inherited from {owner}]")
        } else {
            String::new()
        };
        let rva_str = if u.rva != 0 {
            format!("0x{:08X}", u.rva)
        } else {
            "script/none".into()
        };
        println!(
            "  {}::{}  rva={}  parms={}  {}{}",
            root,
            u.name,
            rva_str,
            u.parms_size,
            format_func_flags(u.flags),
            inh
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Fast zero-dependency streaming RFC-8259 JSON cursor
// ---------------------------------------------------------------------------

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
        // Fast path: scan for closing quote without escapes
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
        // Slow path: handle escape sequences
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
            .map_err(|e| format!("bad JSON i64 '{s}' at {}: {e}", start))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.b.len() && self.b[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.pos]).map_err(|_| "bad uint")?;
        s.parse::<u64>()
            .map_err(|e| format!("bad JSON u64 '{s}' at {}: {e}", start))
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

    fn read_types_array(&mut self) -> Result<Vec<SdkType>, String> {
        self.expect_byte(b'[')?;
        let mut out = Vec::with_capacity(4096);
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
                    "rva" => {
                        let s = self.read_string()?;
                        let clean = s.trim_start_matches("0x").trim_start_matches("0X");
                        rva = u32::from_str_radix(clean, 16).unwrap_or(0);
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SDK_JSON: &str = r#"{
  "schema": 1,
  "target": "server",
  "exe_timestamp": "0x374BDDC8",
  "exe_size": "0x0D247000",
  "ue_version": "5.8.3",
  "stats": {"live_objects": 42000, "classes": 2, "structs": 1, "fields": 3, "ufuncs": 2},
  "types": [
    {"name":"AActor","kind":"class","super":"UObject","size":672,"align":8,"flags":0,"fields":[{"name":"LastRenderTime","type":"FloatProperty","sub":"","off":320,"size":4,"dim":1,"flags":1,"bit":-1}],"funcs":[{"name":"K2_GetActorLocation","rva":"0x02612340","flags":67109889,"parms":24}]},
    {"name":"APrimalDinoCharacter","kind":"class","super":"AActor","size":9216,"align":16,"flags":1048576,"fields":[{"name":"TargetingTeam","type":"IntProperty","sub":"","off":4224,"size":4,"dim":1,"flags":0,"bit":-1},{"name":"bIsTamed","type":"BoolProperty","sub":"","off":4228,"size":1,"dim":1,"flags":0,"bit":4}],"funcs":[{"name":"ServerTameDino","rva":"0x05A12200","flags":2098240,"parms":16}]},
    {"name":"FVector","kind":"struct","super":"","size":24,"align":8,"flags":0,"fields":[],"funcs":[]}
  ]
}"#;

    #[test]
    fn parses_sdk_json_and_resolves_inherited_fields_and_ufuncs() {
        let db = SdkDb::parse_json(SAMPLE_SDK_JSON.as_bytes()).expect("parse sdk json");
        assert_eq!(db.schema, 1);
        assert_eq!(db.ue_version, "5.8.3");
        assert_eq!(db.types.len(), 3);

        // Class lookup + inheritance chain
        let dino = db.get_exact("aprimAldinocharacter").expect("case-insensitive class");
        let chain: Vec<&str> = db.super_chain(dino).iter().map(|c| c.name.as_str()).collect();
        assert_eq!(chain, vec!["APrimalDinoCharacter", "AActor"]);

        // Own field lookup via Class::Field
        let team = db.find_fields("APrimalDinoCharacter::TargetingTeam", 10);
        assert_eq!(team.len(), 1);
        assert_eq!(team[0].0, "APrimalDinoCharacter");
        assert_eq!(team[0].1, "APrimalDinoCharacter");
        assert_eq!(team[0].2.offset, 4224);

        // Inherited field lookup via Class::Field (LastRenderTime lives on AActor)
        let lrt = db.find_fields("APrimalDinoCharacter::LastRenderTime", 10);
        assert_eq!(lrt.len(), 1);
        assert_eq!(lrt[0].0, "APrimalDinoCharacter");
        assert_eq!(lrt[0].1, "AActor");
        assert_eq!(lrt[0].2.offset, 320);

        // Global field substring search + bool bitmask formatting
        let tamed = db.find_fields("istamed", 10);
        assert_eq!(tamed.len(), 1);
        assert_eq!(format_bool_suffix(tamed[0].2), " (bitmask=0x04, byte+0x0)");

        // Inherited UFunction lookup via Class::Func
        let ufn = db.find_ufuncs("APrimalDinoCharacter::GetActorLocation", 10);
        assert_eq!(ufn.len(), 1);
        assert_eq!(ufn[0].1, "AActor");
        assert_eq!(ufn[0].2.rva, 0x0261_2340);

        // Global UFunction lookup
        let tame_fn = db.find_ufuncs("ServerTame", 10);
        assert_eq!(tame_fn.len(), 1);
        assert_eq!(tame_fn[0].2.rva, 0x05A1_2200);
        assert!(format_func_flags(tame_fn[0].2.flags).contains("NetServer"));
    }

    #[test]
    fn parses_large_sdk_quickly() {
        let mut json = String::from(
            r#"{"schema":1,"target":"server","exe_timestamp":"0x374BDDC8","exe_size":"0x0D247000","ue_version":"5.8.3","types":["#,
        );
        for i in 0..1000usize {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!(
                r#"{{"name":"UClass_{i}","kind":"class","super":"UObject","size":256,"align":8,"flags":0,"fields":["#
            ));
            for j in 0..10usize {
                if j > 0 {
                    json.push(',');
                }
                json.push_str(&format!(
                    r#"{{"name":"Prop_{i}_{j}","type":"IntProperty","sub":"","off":{},"size":4,"dim":1,"flags":0,"bit":-1}}"#,
                    40 + j * 4
                ));
            }
            json.push_str(r#"],"funcs":[{"name":"Fn_Test","rva":"0x01234560","flags":1024,"parms":8}]}"#);
        }
        json.push_str("]}");

        let db = SdkDb::parse_json(json.as_bytes()).expect("parse 1k classes / 10k fields");
        assert_eq!(db.types.len(), 1000);
        let hit = db.find_fields("UClass_777::Prop_777_5", 5);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].2.offset, 60);
    }
}
