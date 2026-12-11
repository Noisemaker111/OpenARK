//! On-demand Linux UE4 reflection SDK dumper writing `<state_dir>/linux-reflect-sdk.json` and `sdk-dump.done`.
use ark_contracts::kv::json_quote;
use std::collections::HashSet;
use std::fmt::Write as FmtWrite;

pub const SDK_DUMP_REQ: &str = "sdk-dump.req";
pub const SDK_DUMP_JSON: &str = "linux-reflect-sdk.json";
pub const SDK_DUMP_DONE: &str = "sdk-dump.done";

/// Canonical user-space pointer check for 64-bit Linux x86_64 heap/static objects.
#[inline]
pub fn is_valid_ptr(ptr: usize) -> bool {
    ptr >= 0x10000 && ptr < 0x0000_8000_0000_0000 && (ptr & 0x7) == 0
}

/// Walks an intrusive UE4 linked list (`UField::Next`, `UProperty::PropertyLinkNext`, `UStruct::SuperStruct`)
/// with strict null/alignment checks, cycle detection, and a hard step ceiling.
pub fn walk_chain_guarded<F>(head: usize, max_steps: usize, mut next_fn: F) -> Vec<usize>
where
    F: FnMut(usize) -> usize,
{
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = head;
    while is_valid_ptr(cur) && out.len() < max_steps && seen.insert(cur) {
        out.push(cur);
        cur = next_fn(cur);
    }
    out
}

/// Derives the C++ class/struct name (`A`/`U`/`F` prefix) matching Windows PDB names.
/// Blueprint generated classes (`*_C`) keep their raw UE name.
pub fn infer_cpp_name(name: &str, kind: &str, is_actor: bool) -> String {
    if name.is_empty() || name.ends_with("_C") {
        return name.to_string();
    }
    match kind {
        "struct" => format!("F{name}"),
        "class" => {
            if is_actor {
                format!("A{name}")
            } else {
                format!("U{name}")
            }
        }
        _ => name.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflectProperty {
    pub name: String,
    pub prop_class: String,
    pub offset: u32,
    pub elem_size: u32,
    pub array_dim: u32,
    pub bool_byte_offset: Option<u8>,
    pub bool_byte_mask: Option<u8>,
    pub bool_field_mask: Option<u8>,
    pub inner_type: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflectFunction {
    pub name: String,
    pub func_ptr: u64,
    pub flags: u32,
    pub num_parms: u8,
    pub parms_size: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflectClass {
    pub name: String,
    pub cpp_name: String,
    pub kind: String,
    pub super_name: Option<String>,
    pub size: u32,
    pub properties: Vec<ReflectProperty>,
    pub functions: Vec<ReflectFunction>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflectEnum {
    pub name: String,
    pub values: Vec<(String, i64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReflectSdkStats {
    pub classes: usize,
    pub structs: usize,
    pub properties: usize,
    pub functions: usize,
    pub enums: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReflectSdkDump {
    pub generated_at: u64,
    pub dump_ms: f64,
    pub classes: Vec<ReflectClass>,
    pub enums: Vec<ReflectEnum>,
}

impl ReflectSdkDump {
    pub fn stats(&self) -> ReflectSdkStats {
        let mut classes = 0usize;
        let mut structs = 0usize;
        let mut properties = 0usize;
        let mut functions = 0usize;
        for c in &self.classes {
            if c.kind == "struct" {
                structs += 1;
            } else {
                classes += 1;
            }
            properties += c.properties.len();
            functions += c.functions.len();
        }
        ReflectSdkStats { classes, structs, properties, functions, enums: self.enums.len() }
    }

    pub fn to_json(&self) -> String {
        let st = self.stats();
        let mut out = String::with_capacity(self.classes.len().saturating_mul(256) + 1024);
        out.push_str("{\n");
        let _ = writeln!(out, "  \"version\": 1,");
        let _ = writeln!(out, "  \"generated_at\": {},", self.generated_at);
        let _ = writeln!(out, "  \"dump_ms\": {:.2},", self.dump_ms);
        let _ = writeln!(
            out,
            "  \"stats\": {{\"classes\":{},\"structs\":{},\"properties\":{},\"functions\":{},\"enums\":{}}},",
            st.classes, st.structs, st.properties, st.functions, st.enums
        );
        out.push_str("  \"classes\": [\n");
        for (ci, c) in self.classes.iter().enumerate() {
            let comma = if ci + 1 < self.classes.len() { "," } else { "" };
            let super_json = match &c.super_name {
                Some(s) => json_quote(s),
                None => "null".to_string(),
            };
            let _ = write!(
                out,
                "    {{\"name\":{},\"cpp_name\":{},\"kind\":{},\"super_name\":{},\"size\":{},\"properties\":[",
                json_quote(&c.name),
                json_quote(&c.cpp_name),
                json_quote(&c.kind),
                super_json,
                c.size
            );
            for (pi, p) in c.properties.iter().enumerate() {
                if pi > 0 {
                    out.push(',');
                }
                let _ = write!(
                    out,
                    "{{\"name\":{},\"prop_class\":{},\"offset\":{},\"elem_size\":{},\"array_dim\":{}",
                    json_quote(&p.name),
                    json_quote(&p.prop_class),
                    p.offset,
                    p.elem_size,
                    p.array_dim
                );
                if let Some(bo) = p.bool_byte_offset {
                    let _ = write!(out, ",\"bool_byte_offset\":{bo}");
                }
                if let Some(bm) = p.bool_byte_mask {
                    let _ = write!(out, ",\"bool_byte_mask\":{bm}");
                }
                if let Some(fm) = p.bool_field_mask {
                    let _ = write!(out, ",\"bool_field_mask\":{fm}");
                }
                if let Some(ref inner) = p.inner_type {
                    let _ = write!(out, ",\"inner_type\":{}", json_quote(inner));
                }
                out.push('}');
            }
            out.push_str("],\"functions\":[");
            for (fi, f) in c.functions.iter().enumerate() {
                if fi > 0 {
                    out.push(',');
                }
                let _ = write!(
                    out,
                    "{{\"name\":{},\"func_ptr\":{},\"func_hex\":\"0x{:x}\",\"flags\":{},\"num_parms\":{},\"parms_size\":{}}}",
                    json_quote(&f.name),
                    f.func_ptr,
                    f.func_ptr,
                    f.flags,
                    f.num_parms,
                    f.parms_size
                );
            }
            let _ = writeln!(out, "]}}{comma}");
        }
        out.push_str("  ],\n  \"enums\": [\n");
        for (ei, e) in self.enums.iter().enumerate() {
            let comma = if ei + 1 < self.enums.len() { "," } else { "" };
            let _ = write!(out, "    {{\"name\":{},\"values\":[", json_quote(&e.name));
            for (vi, (vname, val)) in e.values.iter().enumerate() {
                if vi > 0 {
                    out.push(',');
                }
                let _ = write!(out, "[{},{}]", json_quote(vname), val);
            }
            let _ = writeln!(out, "]}}{comma}");
        }
        out.push_str("  ]\n}\n");
        out
    }

    pub fn done_receipt_json(&self) -> String {
        let st = self.stats();
        format!(
            "{{\"ok\":true,\"generated_at\":{},\"dump_ms\":{:.2},\"classes\":{},\"structs\":{},\"properties\":{},\"functions\":{},\"enums\":{}}}\n",
            self.generated_at, self.dump_ms, st.classes, st.structs, st.properties, st.functions, st.enums
        )
    }
}

#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use ark_contracts::kv::{atomic_write_logged, now_unix_s};
    use ark_server_abi::offsets::{
        ARRAY_INNER, BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, DEAD_FLAGS, EXE_END, FIELD_NAME, FIELD_NEXT, FUNCTION_FUNC,
        GUOBJECT_CHUNKS, GUOBJECT_NUM, OBJ_CLASS, OBJ_FLAGS, OBJ_NAME, OBJ_OUTER, PROP_ARRAY_DIM, PROP_ELEM_SIZE,
        PROP_LINK_NEXT, PROP_OFFSET, STRUCT_CHILDREN, STRUCT_PROP_STRUCT, STRUCT_PROPERTY_LINK, STRUCT_SUPER,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::read_tarray;
    use ark_server_abi::watch::Changed;
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::Instant;

    /// Verified from Linux `UStruct::Link` (`0x1ccc690`) and `UObject::ProcessEvent` (`0x1d34eac`).
    const STRUCT_PROPERTIES_SIZE: usize = 0x40;
    /// Verified from `UFunction` PDB + Linux `UObject::ProcessEvent` (`0x1d34e53`) + `FUNCTION_FUNC` (`0xa8`).
    const FUNC_FLAGS: usize = 0x90;
    const FUNC_NUM_PARMS: usize = 0x96;
    const FUNC_PARMS_SIZE: usize = 0x98;
    /// Verified from `UBoolProperty` PDB alongside `BOOL_BYTE_OFFSET` (`0x71`) / `BOOL_BYTE_MASK` (`0x72`).
    const BOOL_FIELD_MASK: usize = 0x73;
    /// Verified from `UObjectPropertyBase`, `UClassProperty`, and `UByteProperty` PDB layouts.
    const OBJ_PROP_CLASS: usize = 0x70;
    const CLASS_PROP_META_CLASS: usize = 0x78;
    const BYTE_PROP_ENUM: usize = 0x70;
    /// Verified from Linux `UEnum::GetEnumName` (`0xdf6fba`/`0xdf6fca`: `TArray<FName>`, 8B stride).
    const ENUM_NAMES: usize = 0x40;

    /// `RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed`.
    const DESTROYED_FLAGS: u32 = DEAD_FLAGS | 0x8000 | 0x10000;
    const MAX_UOBJECTS: i32 = 4_000_000;
    const MAX_FIELDS_PER_STRUCT: usize = 4096;
    const MAX_SUPER_DEPTH: usize = 64;
    const MAX_ENUM_VALUES: usize = 4096;

    /// On-demand trigger watched via inotify: zero work when `sdk-dump.req` is absent.
    pub fn tick(dir: &Path, ch: &Changed) {
        if !ch.has(SDK_DUMP_REQ) {
            return;
        }
        let req = dir.join(SDK_DUMP_REQ);
        if std::fs::remove_file(&req).is_err() {
            return;
        }
        let dump = capture_reflection_sdk();
        let st = dump.stats();
        let body = dump.to_json();
        atomic_write_logged("livemods", &dir.join(SDK_DUMP_JSON), &body);
        atomic_write_logged("livemods", &dir.join(SDK_DUMP_DONE), &dump.done_receipt_json());
        eprintln!(
            "livemods: sdk_dump wrote {} classes, {} structs, {} props, {} funcs, {} enums ({} bytes) in {:.1} ms",
            st.classes,
            st.structs,
            st.properties,
            st.functions,
            st.enums,
            body.len(),
            dump.dump_ms
        );
    }

    #[inline]
    fn uobject_at(chunks: usize, idx: i32, num: i32) -> usize {
        if idx < 0 || idx >= num || !is_valid_ptr(chunks) {
            return 0;
        }
        let chunk = unsafe { *((chunks + ((idx as usize) >> 16) * 8) as *const usize) };
        if !is_valid_ptr(chunk) {
            return 0;
        }
        unsafe { *((chunk + ((idx as usize) & 0xffff) * 16) as *const usize) }
    }

    #[inline]
    fn fname_only(obj: usize) -> Option<String> {
        if !is_valid_ptr(obj) {
            return None;
        }
        let idx = unsafe { *((obj + OBJ_NAME) as *const i32) };
        reflect::name(idx)
    }

    fn is_actor_class(cls: usize) -> bool {
        let chain = walk_chain_guarded(cls, MAX_SUPER_DEPTH, |c| unsafe {
            *((c + STRUCT_SUPER) as *const usize)
        });
        chain.into_iter().any(|c| fname_only(c).as_deref() == Some("Actor"))
    }

    fn describe_inner_type(prop: usize, pclass: &str) -> Option<String> {
        match pclass {
            "StructProperty" => {
                let st = unsafe { *((prop + STRUCT_PROP_STRUCT) as *const usize) };
                fname_only(st).map(|n| infer_cpp_name(&n, "struct", false))
            }
            "ObjectProperty" | "WeakObjectProperty" | "LazyObjectProperty" | "AssetObjectProperty" => {
                let cls = unsafe { *((prop + OBJ_PROP_CLASS) as *const usize) };
                fname_only(cls).map(|n| infer_cpp_name(&n, "class", is_actor_class(cls)))
            }
            "ClassProperty" | "AssetClassProperty" => {
                let meta = unsafe { *((prop + CLASS_PROP_META_CLASS) as *const usize) };
                let target = if is_valid_ptr(meta) {
                    meta
                } else {
                    unsafe { *((prop + OBJ_PROP_CLASS) as *const usize) }
                };
                fname_only(target).map(|n| infer_cpp_name(&n, "class", is_actor_class(target)))
            }
            "ByteProperty" => {
                let en = unsafe { *((prop + BYTE_PROP_ENUM) as *const usize) };
                fname_only(en)
            }
            "ArrayProperty" => {
                let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                if !is_valid_ptr(inner) {
                    return None;
                }
                let inner_cls = reflect::class_name(inner);
                if inner_cls.is_empty() {
                    return None;
                }
                match describe_inner_type(inner, &inner_cls) {
                    Some(sub) => Some(format!("{inner_cls}:{sub}")),
                    None => Some(inner_cls),
                }
            }
            _ => None,
        }
    }

    fn read_property(prop: usize, pclass: String) -> Option<ReflectProperty> {
        let pname = reflect::name(unsafe { *((prop + FIELD_NAME) as *const i32) })?;
        if pname.is_empty() || pname == "None" {
            return None;
        }
        let off = unsafe { *((prop + PROP_OFFSET) as *const i32) };
        if off < 0 {
            return None;
        }
        let elem_size = unsafe { *((prop + PROP_ELEM_SIZE) as *const i32) }.max(0) as u32;
        let array_dim = unsafe { *((prop + PROP_ARRAY_DIM) as *const i32) }.max(1) as u32;
        let (bool_byte_offset, bool_byte_mask, bool_field_mask) = if pclass == "BoolProperty" {
            (
                Some(unsafe { *((prop + BOOL_BYTE_OFFSET) as *const u8) }),
                Some(unsafe { *((prop + BOOL_BYTE_MASK) as *const u8) }),
                Some(unsafe { *((prop + BOOL_FIELD_MASK) as *const u8) }),
            )
        } else {
            (None, None, None)
        };
        let inner_type = describe_inner_type(prop, &pclass);
        Some(ReflectProperty {
            name: pname,
            prop_class: pclass,
            offset: off as u32,
            elem_size,
            array_dim,
            bool_byte_offset,
            bool_byte_mask,
            bool_field_mask,
            inner_type,
        })
    }

    fn read_function(func: usize) -> Option<ReflectFunction> {
        let name = reflect::name(unsafe { *((func + FIELD_NAME) as *const i32) })?;
        if name.is_empty() || name == "None" {
            return None;
        }
        let raw_ptr = unsafe { *((func + FUNCTION_FUNC) as *const usize) };
        let adj = unsafe { *((func + FUNCTION_FUNC + 8) as *const usize) };
        let func_ptr = if adj == 0 && raw_ptr >= 0x10000 && raw_ptr < EXE_END {
            raw_ptr as u64
        } else {
            0
        };
        let flags = unsafe { *((func + FUNC_FLAGS) as *const u32) };
        let num_parms = unsafe { *((func + FUNC_NUM_PARMS) as *const u8) };
        let parms_size = unsafe { *((func + FUNC_PARMS_SIZE) as *const u16) };
        Some(ReflectFunction { name, func_ptr, flags, num_parms, parms_size })
    }

    fn read_struct_or_class(obj: usize, kind: &str) -> Option<ReflectClass> {
        let name = fname_only(obj)?;
        if name.is_empty() || name == "None" {
            return None;
        }
        let super_ptr = unsafe { *((obj + STRUCT_SUPER) as *const usize) };
        let super_name = if is_valid_ptr(super_ptr) {
            fname_only(super_ptr).filter(|s| !s.is_empty() && s != "None")
        } else {
            None
        };
        let is_actor = kind == "class" && is_actor_class(obj);
        let cpp_name = infer_cpp_name(&name, kind, is_actor);
        let size = unsafe { *((obj + STRUCT_PROPERTIES_SIZE) as *const i32) }.max(0) as u32;

        let mut properties = Vec::new();
        let mut functions = Vec::new();
        let mut seen_props = HashSet::new();

        // Walk direct Children (own UProperties + UFunctions).
        let children_head = unsafe { *((obj + STRUCT_CHILDREN) as *const usize) };
        for child in walk_chain_guarded(children_head, MAX_FIELDS_PER_STRUCT, |f| unsafe {
            *((f + FIELD_NEXT) as *const usize)
        }) {
            let cflags = unsafe { *((child + OBJ_FLAGS) as *const u32) };
            if (cflags & DESTROYED_FLAGS) != 0 {
                continue;
            }
            let ccls = reflect::class_name(child);
            if ccls == "Function" || ccls == "DelegateFunction" {
                if let Some(rf) = read_function(child) {
                    functions.push(rf);
                }
            } else if ccls.ends_with("Property") {
                if seen_props.insert(child)
                    && let Some(rp) = read_property(child, ccls)
                {
                    properties.push(rp);
                }
            }
        }

        // Also walk PropertyLink for any own UProperty not in Children, stopping once Outer != obj.
        let prop_head = unsafe { *((obj + STRUCT_PROPERTY_LINK) as *const usize) };
        for prop in walk_chain_guarded(prop_head, MAX_FIELDS_PER_STRUCT, |p| unsafe {
            let outer = *((p + OBJ_OUTER) as *const usize);
            if outer != obj {
                0
            } else {
                *((p + PROP_LINK_NEXT) as *const usize)
            }
        }) {
            let outer = unsafe { *((prop + OBJ_OUTER) as *const usize) };
            if outer != obj {
                break;
            }
            if !seen_props.insert(prop) {
                continue;
            }
            let cflags = unsafe { *((prop + OBJ_FLAGS) as *const u32) };
            if (cflags & DESTROYED_FLAGS) != 0 {
                continue;
            }
            let ccls = reflect::class_name(prop);
            if ccls.ends_with("Property")
                && let Some(rp) = read_property(prop, ccls)
            {
                properties.push(rp);
            }
        }

        properties.sort_by(|a, b| a.offset.cmp(&b.offset).then_with(|| a.name.cmp(&b.name)));
        functions.sort_by(|a, b| a.name.cmp(&b.name));

        Some(ReflectClass {
            name,
            cpp_name,
            kind: kind.to_string(),
            super_name,
            size,
            properties,
            functions,
        })
    }

    fn read_enum(obj: usize) -> Option<ReflectEnum> {
        let name = fname_only(obj)?;
        if name.is_empty() || name == "None" {
            return None;
        }
        let (data, num) = unsafe { read_tarray(obj + ENUM_NAMES) };
        if data.is_null() || num == 0 {
            return Some(ReflectEnum { name, values: Vec::new() });
        }
        let count = num.min(MAX_ENUM_VALUES);
        let mut values = Vec::with_capacity(count);
        for i in 0..count {
            let idx = unsafe { *((data as usize + i * 8) as *const i32) };
            if let Some(vname) = reflect::name(idx)
                && !vname.is_empty()
                && vname != "None"
            {
                values.push((vname, i as i64));
            }
        }
        Some(ReflectEnum { name, values })
    }

    fn capture_reflection_sdk() -> ReflectSdkDump {
        let t0 = Instant::now();
        let num = unsafe { *(GUOBJECT_NUM as *const i32) };
        let chunks = unsafe { *(GUOBJECT_CHUNKS as *const usize) };
        let mut classes_by_key: HashMap<(String, String), ReflectClass> = HashMap::new();
        let mut enums_by_name: HashMap<String, ReflectEnum> = HashMap::new();

        if num > 0 && num <= MAX_UOBJECTS && is_valid_ptr(chunks) {
            for idx in 0..num {
                let obj = uobject_at(chunks, idx, num);
                if !is_valid_ptr(obj) {
                    continue;
                }
                let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
                if (flags & DESTROYED_FLAGS) != 0 {
                    continue;
                }
                let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
                if !is_valid_ptr(cls) {
                    continue;
                }
                let Some(meta) = fname_only(cls) else { continue };
                match meta.as_str() {
                    "Class"
                    | "BlueprintGeneratedClass"
                    | "WidgetBlueprintGeneratedClass"
                    | "AnimBlueprintGeneratedClass" => {
                        if let Some(rc) = read_struct_or_class(obj, "class") {
                            let key = (rc.kind.clone(), rc.name.clone());
                            let replace = classes_by_key
                                .get(&key)
                                .is_none_or(|prev| rc.properties.len() > prev.properties.len());
                            if replace {
                                classes_by_key.insert(key, rc);
                            }
                        }
                    }
                    "ScriptStruct" | "UserDefinedStruct" => {
                        if let Some(rc) = read_struct_or_class(obj, "struct") {
                            let key = (rc.kind.clone(), rc.name.clone());
                            let replace = classes_by_key
                                .get(&key)
                                .is_none_or(|prev| rc.properties.len() > prev.properties.len());
                            if replace {
                                classes_by_key.insert(key, rc);
                            }
                        }
                    }
                    "Enum" | "UserDefinedEnum" => {
                        if let Some(re) = read_enum(obj) {
                            let replace = enums_by_name
                                .get(&re.name)
                                .is_none_or(|prev| re.values.len() > prev.values.len());
                            if replace {
                                enums_by_name.insert(re.name.clone(), re);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut classes: Vec<ReflectClass> = classes_by_key.into_values().collect();
        classes.sort_by(|a, b| a.cpp_name.cmp(&b.cpp_name).then_with(|| a.name.cmp(&b.name)));
        let mut enums: Vec<ReflectEnum> = enums_by_name.into_values().collect();
        enums.sort_by(|a, b| a.name.cmp(&b.name));

        ReflectSdkDump {
            generated_at: now_unix_s(),
            dump_ms: t0.elapsed().as_secs_f64() * 1000.0,
            classes,
            enums,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn valid_ptr_rejects_null_low_unaligned_and_noncanonical() {
        assert!(!is_valid_ptr(0));
        assert!(!is_valid_ptr(0x1000));
        assert!(!is_valid_ptr(0x10004)); // unaligned
        assert!(!is_valid_ptr(0xffff_8000_0000_0000)); // kernel space
        assert!(is_valid_ptr(0x0000_7f12_3456_0000));
        assert!(is_valid_ptr(0x0040_0000));
    }

    #[test]
    fn walk_chain_guarded_handles_null_cycles_and_step_cap() {
        // Null / low start returns empty.
        assert!(walk_chain_guarded(0, 16, |_| 0x20000).is_empty());
        assert!(walk_chain_guarded(0x1234, 16, |_| 0x20000).is_empty());

        // Self-loop stops after 1 node.
        assert_eq!(walk_chain_guarded(0x20000, 16, |p| p), vec![0x20000]);

        // 2-node cycle A -> B -> A stops cleanly after [A, B].
        let mut links = HashMap::new();
        links.insert(0x20000, 0x20010);
        links.insert(0x20010, 0x20000);
        assert_eq!(
            walk_chain_guarded(0x20000, 16, |p| links.get(&p).copied().unwrap_or(0)),
            vec![0x20000, 0x20010]
        );

        // Linear chain respects max_steps ceiling.
        assert_eq!(
            walk_chain_guarded(0x30000, 3, |p| p + 0x10),
            vec![0x30000, 0x30010, 0x30020]
        );
    }

    #[test]
    fn infer_cpp_name_prefixes_native_ue_types_and_preserves_blueprints() {
        assert_eq!(infer_cpp_name("PrimalWorldSettings", "class", true), "APrimalWorldSettings");
        assert_eq!(infer_cpp_name("PrimalCharacterStatusComponent", "class", false), "UPrimalCharacterStatusComponent");
        assert_eq!(infer_cpp_name("DinoBaseLevelWeightEntry", "struct", false), "FDinoBaseLevelWeightEntry");
        assert_eq!(infer_cpp_name("Rex_Character_BP_C", "class", true), "Rex_Character_BP_C");
        assert_eq!(infer_cpp_name("", "class", true), "");
    }

    #[test]
    fn json_serialization_and_schema_integrity() {
        let dump = ReflectSdkDump {
            generated_at: 1_733_630_000,
            dump_ms: 142.75,
            classes: vec![
                ReflectClass {
                    name: "PrimalWorldSettings".into(),
                    cpp_name: "APrimalWorldSettings".into(),
                    kind: "class".into(),
                    super_name: Some("WorldSettings".into()),
                    size: 0x1100,
                    properties: vec![
                        ReflectProperty {
                            name: "bUseSingleplayerSettings".into(),
                            prop_class: "BoolProperty".into(),
                            offset: 0x0e28,
                            elem_size: 1,
                            array_dim: 1,
                            bool_byte_offset: Some(0),
                            bool_byte_mask: Some(0x04),
                            bool_field_mask: Some(0x04),
                            inner_type: None,
                        },
                        ReflectProperty {
                            name: "DinosLerpToMaxRandomBaseLevel".into(),
                            prop_class: "FloatProperty".into(),
                            offset: 0x0e30,
                            elem_size: 4,
                            array_dim: 1,
                            bool_byte_offset: None,
                            bool_byte_mask: None,
                            bool_field_mask: None,
                            inner_type: None,
                        },
                    ],
                    functions: vec![ReflectFunction {
                        name: "GetMaxWildLevel".into(),
                        func_ptr: 0x00a1_2340,
                        flags: 0x0402,
                        num_parms: 1,
                        parms_size: 4,
                    }],
                },
                ReflectClass {
                    name: "DinoBaseLevelWeightEntry".into(),
                    cpp_name: "FDinoBaseLevelWeightEntry".into(),
                    kind: "struct".into(),
                    super_name: None,
                    size: 12,
                    properties: vec![ReflectProperty {
                        name: "EntryWeight".into(),
                        prop_class: "FloatProperty".into(),
                        offset: 0,
                        elem_size: 4,
                        array_dim: 1,
                        bool_byte_offset: None,
                        bool_byte_mask: None,
                        bool_field_mask: None,
                        inner_type: None,
                    }],
                    functions: vec![],
                },
            ],
            enums: vec![ReflectEnum {
                name: "EPrimalCharacterStatusValue".into(),
                values: vec![("Health".into(), 0), ("Stamina".into(), 1)],
            }],
        };

        let raw = dump.to_json();
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON output");
        assert_eq!(parsed["version"], 1);
        assert_eq!(parsed["stats"]["classes"], 1);
        assert_eq!(parsed["stats"]["structs"], 1);
        assert_eq!(parsed["stats"]["properties"], 3);
        assert_eq!(parsed["stats"]["functions"], 1);
        assert_eq!(parsed["stats"]["enums"], 1);
        assert_eq!(parsed["classes"][0]["cpp_name"], "APrimalWorldSettings");
        assert_eq!(parsed["classes"][0]["properties"][0]["bool_field_mask"], 4);
        assert_eq!(parsed["classes"][0]["properties"][1]["name"], "DinosLerpToMaxRandomBaseLevel");
        assert_eq!(parsed["classes"][0]["properties"][1]["offset"], 0x0e30);
        assert_eq!(parsed["classes"][0]["functions"][0]["func_hex"], "0xa12340");
        assert_eq!(parsed["enums"][0]["values"][1][0], "Stamina");
        assert_eq!(parsed["enums"][0]["values"][1][1], 1);

        let done: serde_json::Value = serde_json::from_str(&dump.done_receipt_json()).expect("valid done JSON");
        assert_eq!(done["ok"], true);
        assert_eq!(done["classes"], 1);
        assert_eq!(done["structs"], 1);
        assert_eq!(done["properties"], 3);
    }
}
