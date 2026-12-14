//! Step 3b: class defaults against a running server. A stock server's dump
//! (`ark_contracts::class_defaults`: every content default object's values that differ from its
//! parent's, plus every property its package sets, which the request names) is checked against
//! the packages: each default object's decoded tagged properties, written in the dump's form
//! ([`Package::flatten`]), must hold the identical values. Names, enum names and object paths
//! compare without case (`FName` keeps one spelling per name for the whole process); everything
//! else, float bits included, compares exactly. Strings the dedicated server empties on load
//! ([`cd::CPF_ZERO_ON_DEDICATED_LOAD`]) count apart.
use crate::props::{Props, Tag, Value};
use crate::{Package, PackageIndex};
use ark_contracts::class_defaults::{self as cd, hex, quote};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Property classes whose dumped values are names or paths.
const NAME_KINDS: &[&str] = &["NameProperty", "ByteProperty", "ObjectProperty", "ClassProperty", "InterfaceProperty"];
/// Property classes whose dumped values are object paths.
const OBJECT_KINDS: &[&str] = &["ObjectProperty", "ClassProperty", "InterfaceProperty"];

impl Package {
    /// The path of `i` with `.` between every level; `pkg` is this package's own path (`/Game/...`).
    pub fn path_of(&self, i: PackageIndex, pkg: &str) -> String {
        let mut parts = Vec::new();
        let mut at = i;
        while at != 0 && parts.len() < 64 {
            let (name, outer) = if at < 0 {
                let Some(x) = self.imports.get((-i64::from(at) - 1) as usize) else { return format!("<import {at}>") };
                (x.object_name, x.outer)
            } else {
                let Some(x) = self.exports.get((at - 1) as usize) else { return format!("<export {at}>") };
                (x.object_name, x.outer)
            };
            parts.push(self.name(name));
            if at > 0 && outer == 0 {
                parts.push(pkg.to_string());
            }
            at = outer;
        }
        if parts.is_empty() {
            return "None".into();
        }
        parts.reverse();
        parts.join(".")
    }

    /// A property stream as the dump writes values: `(key, value)` per value, keys under `prefix`.
    pub fn flatten(&self, props: &Props, pkg: &str, prefix: &str, out: &mut Vec<(String, String)>) {
        for p in &props.props {
            let key = if p.index > 0 { format!("{prefix}{}#{}", self.name(p.name), p.index) } else { format!("{prefix}{}", self.name(p.name)) };
            match p.tag {
                Tag::Bool(b) => out.push((key, (b != 0).to_string())),
                _ => self.flat_value(&p.value, key, pkg, out),
            }
        }
    }

    fn flat_value(&self, v: &Value, key: String, pkg: &str, out: &mut Vec<(String, String)>) {
        let text = match v {
            Value::BoolItem(b) => (*b != 0).to_string(),
            Value::Byte(b) => b.to_string(),
            Value::Enum(n) | Value::Name(n) => self.name(*n),
            Value::I8(x) => x.to_string(),
            Value::I16(x) => x.to_string(),
            Value::I32(x) => x.to_string(),
            Value::I64(x) => x.to_string(),
            Value::U16(x) => x.to_string(),
            Value::U32(x) => x.to_string(),
            Value::U64(x) => x.to_string(),
            Value::F32(b) => format!("0x{b:08x}"),
            Value::F64(b) => format!("0x{b:016x}"),
            Value::Str(s) | Value::Asset(s) => quote(&s.to_string_lossy()),
            Value::Object(i) => self.path_of(*i, pkg),
            Value::Binary(b) => format!("bin={}", hex(b)),
            Value::Struct(p) => {
                out.push((key.clone(), "struct".into()));
                return self.flatten(p, pkg, &format!("{key}."), out);
            }
            Value::Array(items) => {
                out.push((key.clone(), format!("n={}", items.len())));
                for (i, item) in items.iter().enumerate() {
                    let k = format!("{key}[{i}]");
                    match item {
                        // 4.5 does not tag struct array elements; raw ones are the struct's saved bytes.
                        Value::Raw(b) => out.push((k, format!("bin={}", hex(b)))),
                        other => self.flat_value(other, k, pkg, out),
                    }
                }
                return;
            }
            Value::Bool | Value::Lazy(_) | Value::Delegate(..) | Value::Multicast(_) | Value::Raw(_) => "?".into(),
        };
        out.push((key, text));
    }
}

/// Why an object a package references does not load on a server with the packages under a
/// Content directory, for the references the server holds as `None`.
pub struct Unloaded {
    root: PathBuf,
    /// The server's native classes, lowercased (the dump's `K` lines).
    classes: HashSet<String>,
    packages: HashMap<String, Option<Package>>,
}

impl Unloaded {
    pub const CASE_DIFFERS: &'static str = "its path's case differs from the file on disk";
    pub const NO_PACKAGE: &'static str = "no such package";
    pub const NO_EXPORT: &'static str = "no such export in its package";
    pub const NOT_FOR_SERVER: &'static str = "its export (or an outer) is marked not for server";
    /// TheIsland's level script holds `TrueSkySequenceActor_0` as None: the Linux server binary has
    /// no TrueSky classes, though a `/Script/TrueSkyPlugin` package is there.
    pub const NO_CLASS: &'static str = "its class (or an outer's) is a native class the server does not have";
    // DEAD-END: listing actor classes with bPreventOnDedicatedServer (`AActor::BeginPlay` destroys
    // them; 491 on TheIsland) explained nothing: at the first-tick dump those actors still exist (the
    // level script's DirectionalLight reference resolves).

    /// `classes`: the dump's native classes.
    pub fn new(content: &Path, classes: &[String]) -> Self {
        Self { root: content.to_path_buf(), classes: classes.iter().map(|s| s.to_ascii_lowercase()).collect(), packages: HashMap::new() }
    }

    /// The reason `path` (`/Game/<package>.<object>[.<subobject>...]`) does not load, or `None` when
    /// nothing in the packages stops it (script objects always load).
    pub fn why(&mut self, path: &str) -> Option<&'static str> {
        let rest = path.strip_prefix("/Game/")?;
        let (pkg, objects) = rest.split_once('.').unwrap_or((rest, ""));
        // The Linux server opens the path as written (checked by name here, so a case-insensitive
        // file system answers the same).
        let Some(file) = self.find(pkg, true) else {
            return Some(if self.find(pkg, false).is_some() { Self::CASE_DIFFERS } else { Self::NO_PACKAGE });
        };
        let p = self.packages.entry(pkg.to_ascii_lowercase()).or_insert_with(|| std::fs::read(&file).ok().and_then(|b| Package::read(&b).ok()));
        let p = p.as_ref()?;
        let mut outer: PackageIndex = 0;
        for name in objects.split('.').filter(|n| !n.is_empty()) {
            let Some(i) = p.exports.iter().position(|e| e.outer == outer && p.name(e.object_name).eq_ignore_ascii_case(name)) else {
                return Some(Self::NO_EXPORT);
            };
            let e = &p.exports[i];
            if e.not_for_server != 0 {
                return Some(Self::NOT_FOR_SERVER);
            }
            // A native class the server lacks (an empty list cannot tell).
            let class = p.path_of(e.class, "");
            if class.starts_with("/Script/") && !self.classes.is_empty() && !self.classes.contains(&class.to_ascii_lowercase()) {
                return Some(Self::NO_CLASS);
            }
            outer = i as PackageIndex + 1;
        }
        None
    }

    /// The package file (`.uasset` or `.umap`) `pkg` names under the root, each path part matched
    /// by its exact name or without case.
    fn find(&self, pkg: &str, exact: bool) -> Option<PathBuf> {
        let same = |a: &str, b: &str| if exact { a == b } else { a.eq_ignore_ascii_case(b) };
        let parts: Vec<&str> = pkg.split('/').collect();
        let mut at = self.root.clone();
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            at = std::fs::read_dir(&at).ok()?.flatten().map(|e| e.path()).find(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if last {
                    [".uasset", ".umap"].iter().any(|ext| name.strip_suffix(ext).is_some_and(|stem| same(stem, part))) && p.is_file()
                } else {
                    same(&name, part) && p.is_dir()
                }
            })?;
        }
        Some(at)
    }
}

/// The top-level value a key belongs to: up to its first `.` or `[` (`Name` or `Name#i`).
fn top(key: &str) -> &str {
    key.find(['.', '[']).map_or(key, |i| &key[..i])
}

/// The property a key belongs to: its top-level value without the static-array index.
fn prop(key: &str) -> &str {
    let t = top(key);
    t.find('#').map_or(t, |i| &t[..i])
}

/// One value that differs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    pub key: String,
    pub package: String,
    /// `<none>` when the server holds no value at this key.
    pub server: String,
    /// The server's property class and flags (empty and 0 with no server value).
    pub kind: String,
    pub flags: u64,
}

/// What checking one default object found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Check {
    pub identical: usize,
    pub differ: Vec<Diff>,
    /// Package strings the server holds empty because its dedicated-server load empties them
    /// ([`cd::CPF_ZERO_ON_DEDICATED_LOAD`]): stock behaviour, not a reader difference.
    pub zeroed: usize,
    /// Enum values the package stores as `None`, which the server holds as the enum's last value
    /// (`..._MAX`): `UByteProperty::SerializeItem` (server `0x1fb8b00`) stores `FindEnumIndex` of the
    /// name and turns an index past the enum's names (a name it lacks) into the last one. Stock.
    pub enum_max: usize,
    /// `NetDormancy` stored as `DORM_Awake` that the server holds as `DORM_DormantAll`:
    /// `AActor::PostLoad` (server `0x2468e60`, and `PostInitProperties`) makes an awake actor class
    /// start dormant when its virtual at vtable `+0x888` says so (true for `APrimalStructure`). Stock.
    pub dormant: usize,
    /// Object references the server holds as `None` because the object does not load there, with
    /// the reason the caller's resolver found (`(key, reason)`): stock behaviour, not a reader
    /// difference.
    pub unloaded: Vec<(String, &'static str)>,
    /// Not compared: `?` on either side, or a struct the server holds with members that are not
    /// plain numbers (so it has no saved bytes to compare).
    pub skipped: usize,
    /// Package values of properties (or struct members) the server's class (or struct) does not
    /// have, so its loader skips them. The server writes every property the request names, so a
    /// package property with no server value is one of these.
    pub not_on_server: Vec<String>,
    /// Top-level server values (static-array elements apart) of properties the package does not
    /// set at all: they differ from the parent's after load. `(key, class, flags)`.
    pub server_only: Vec<(String, String, u64)>,
}

/// One default object's package values (`Package::flatten`) against the server's, which hold every
/// property the package sets (the request named them). Keys match without case, like `FName`s.
/// `unloaded` answers why an object path does not load on the server (`None` when it should), for
/// references the server holds as `None`.
pub fn check(pkg: &[(String, String)], server: &cd::Object, unloaded: &mut dyn FnMut(&str) -> Option<&'static str>) -> Check {
    let mut c = Check::default();
    let lower: Vec<String> = server.values.iter().map(|v| v.key.to_ascii_lowercase()).collect();
    let by_key: HashMap<&str, &cd::Value> = lower.iter().map(String::as_str).zip(&server.values).collect();
    let server_tops: HashSet<&str> = lower.iter().map(|k| top(k)).collect();
    let mut pkg_props = HashSet::new();
    for (key, v) in pkg {
        let k = key.to_ascii_lowercase();
        let t = top(&k);
        pkg_props.insert(prop(&k).to_string());
        let Some(s) = by_key.get(k.as_str()) else {
            // A struct member the server's struct lacks sits under a struct the server holds.
            let member_of = k.rfind('.').map(|i| &k[..i]).filter(|p| by_key.get(p).is_some_and(|s| s.kind == "StructProperty"));
            if !server_tops.contains(t) {
                if k == t {
                    c.not_on_server.push(key.clone());
                }
            } else if member_of.is_some() {
                c.not_on_server.push(key.clone());
            } else {
                c.differ.push(Diff { key: key.clone(), package: v.clone(), server: "<none>".into(), kind: String::new(), flags: 0 });
            }
            continue;
        };
        if v == "struct" {
            continue;
        }
        if v == "?" || s.value == "?" {
            c.skipped += 1;
            continue;
        }
        if s.kind == "StrProperty" && s.flags & cd::CPF_ZERO_ON_DEDICATED_LOAD != 0 && s.value == "\"\"" && v.starts_with('"') {
            if v == "\"\"" {
                c.identical += 1;
            } else {
                c.zeroed += 1;
            }
            continue;
        }
        if s.kind == "ByteProperty" && v == "None" && s.value.ends_with("_MAX") {
            c.enum_max += 1;
            continue;
        }
        if k == "netdormancy" && v == "DORM_Awake" && s.value == "DORM_DormantAll" {
            c.dormant += 1;
            continue;
        }
        let same = if let Some(bytes) = v.strip_prefix("bin=") {
            match s.value.split_once(" bin=") {
                Some((_, sb)) => sb == bytes,
                None => {
                    c.skipped += 1;
                    continue;
                }
            }
        } else if NAME_KINDS.contains(&s.kind.as_str()) {
            v.eq_ignore_ascii_case(&s.value)
        } else {
            *v == s.value
        };
        if same {
            c.identical += 1;
        } else if let Some(why) = (OBJECT_KINDS.contains(&s.kind.as_str()) && s.value == "None").then(|| unloaded(v)).flatten() {
            c.unloaded.push((key.clone(), why));
        } else {
            c.differ.push(Diff { key: key.clone(), package: v.clone(), server: s.value.clone(), kind: s.kind.clone(), flags: s.flags });
        }
    }
    for (k, v) in lower.iter().zip(&server.values) {
        if k == top(k) && !pkg_props.contains(prop(k)) {
            c.server_only.push((v.key.clone(), v.kind.clone(), v.flags));
        }
    }
    c
}
