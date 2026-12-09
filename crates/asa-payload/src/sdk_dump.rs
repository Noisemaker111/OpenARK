// sdk_dump.rs — Opt-in (`ASA_DUMP_SDK=1`) probe-guarded UE 5.8.3 runtime reflection SDK dumper.
// Walks GUObjectArray -> UStruct / UClass / UScriptStruct / FField (FProperty) / UFunction::Func RVA
// using kernel-safe ReadProcessMemory probes and writes compact JSON to `target/asatool-index/sdk-server.json`.
// Zero runtime overhead when `ASA_DUMP_SDK` is unset.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use asa_abi::{globals, json_escape, HostApi};

/// Verified UE 5.8.3 (`ArkAscendedServer.exe`, BuildID 27074209, TS=0x374BDDC8) reflection offsets.
/// Every offset below was verified directly via `asatool` disassembly of CoreUObject & ScriptCore.
pub mod offsets {
    // GUObjectArray (RVA 0x0C2E_CD80)
    pub const FUOBJECT_ITEMS_PER_CHUNK: usize = 65536;
    pub const FUOBJECT_ITEM_SIZE: usize = 0x18;
    pub const FUOBJECT_ITEM_OBJECT: usize = 0x08; // verified: DumpUObjectLimits 0x1618685 & 0x0152B814

    // FNamePool (RVA 0x0C21_6000, Initialized flag RVA 0x0C21_5DD9)
    pub const FNAME_POOL_BLOCKS: usize = 0x10; // block_ptr = *(pool + 0x10 + (idx>>16)*8)
    pub const FNAME_POOL_MAX_BLOCKS: usize = 8192;

    // UObjectBase (sizeof = 0x28)
    pub const UOBJECT_FLAGS: usize = 0x08; // i32
    pub const UOBJECT_INTERNAL_INDEX: usize = 0x0C; // i32
    pub const UOBJECT_CLASS_PRIVATE: usize = 0x10; // UClass* (verified: 0x014E587C)
    pub const UOBJECT_NAME_PRIVATE: usize = 0x18; // FName (ComparisonIndex u32 + Number u32)
    pub const UOBJECT_OUTER_PRIVATE: usize = 0x20; // UObject* (verified: 0x015308DB)

    // UField : UObject (sizeof = 0x30)
    pub const UFIELD_NEXT: usize = 0x28; // UField* (verified: UStruct::AddReferencedObjects 0x01530D55)

    // UStruct : UField (sizeof = 0xB0, verified: UClass::Bind 0x0152B92F)
    pub const USTRUCT_SUPER_STRUCT: usize = 0x40; // UStruct* (verified: 0x01530CC7)
    pub const USTRUCT_CHILDREN: usize = 0x48; // UField* (verified: 0x01530CF3)
    pub const USTRUCT_CHILD_PROPERTIES: usize = 0x50; // FField* (verified: 0x014E5833, 0x0153355E)
    pub const USTRUCT_PROPERTIES_SIZE: usize = 0x58; // i32 (verified: 0x01533550)
    pub const USTRUCT_MIN_ALIGNMENT: usize = 0x5C; // u16 (verified: 0x01533556)

    // UClass : UStruct
    pub const UCLASS_CLASS_FLAGS: usize = 0xDC; // u32 (verified: Class.cpp 0x01530448)

    // UFunction : UStruct
    pub const UFUNCTION_FLAGS: usize = 0xB0; // u32 (verified: UObject::ProcessEvent 0x0161D576)
    pub const UFUNCTION_PARMS_SIZE: usize = 0xB6; // u16 (verified: UObject::ProcessEvent 0x0161D6DF)
    pub const UFUNCTION_RETURN_OFFSET: usize = 0xB8; // u16 (verified: UObject::ProcessEvent 0x0161D88A)
    pub const UFUNCTION_FUNC: usize = 0xD8; // FNativeFuncPtr (verified: UFunction::Invoke 0x01532EE0)

    // FField (UE 5.8.3 compact layout, sizeof = 0x30)
    pub const FFIELD_CLASS_PRIVATE: usize = 0x08; // FFieldClass* (verified: TFieldIterator 0x014F5270)
    pub const FFIELD_NEXT: usize = 0x18; // FField* (verified: 0x014E58D9, 0x014F529F)
    pub const FFIELD_NAME_PRIVATE: usize = 0x20; // FName (verified: 0x014E58D3, 0x015DAB5C)

    // FFieldClass (UE 5.8.3 has vtable at +0x00, Name at +0x08; verified: FFieldClass ctor 0x0154024D..0x0154029D)
    pub const FFIELD_CLASS_NAME: usize = 0x08; // FName
    pub const FFIELD_CLASS_CAST_FLAGS: usize = 0x20; // u64 (verified: 0x014F5274)

    // FProperty : FField (sizeof = 0x70, verified: FObjectProperty::Construct 0x015D426D..0x015D4281)
    pub const FPROPERTY_ARRAY_DIM: usize = 0x30; // i32 (verified: UStruct::ExportText 0x0152DC20)
    pub const FPROPERTY_ELEMENT_SIZE: usize = 0x34; // i32 (verified: 0x015DAB28, 0x0152DC4C)
    pub const FPROPERTY_FLAGS: usize = 0x38; // u64 (verified: 0x014F5295, 0x0161D8D2)
    pub const FPROPERTY_OFFSET_INTERNAL: usize = 0x44; // i32 (verified: 0x0152DC50, 0x0161D859)

    // FProperty subclass payloads at +0x70
    pub const FSTRUCT_PROP_STRUCT: usize = 0x70; // UScriptStruct* (verified: 0x01602666)
    pub const FOBJECT_PROP_CLASS: usize = 0x70; // UClass* (verified: 0x015D4247/81)
    pub const FARRAY_PROP_INNER: usize = 0x70; // FProperty* (verified: 0x015D20E5)
    pub const FBOOL_PROP_FIELD_SIZE: usize = 0x70; // u8
    pub const FBOOL_PROP_BYTE_OFFSET: usize = 0x71; // u8
    pub const FBOOL_PROP_BYTE_MASK: usize = 0x72; // u8
    pub const FBOOL_PROP_FIELD_MASK: usize = 0x73; // u8 (verified: FBoolProperty::GetCPPType 0x015DAAFA)

    pub const CASTCLASS_FPROPERTY: u64 = 0x8000;
}

const MAX_FIELDS_PER_STRUCT: usize = 4096;
const MAX_CHILDREN_PER_STRUCT: usize = 4096;
const MAX_SUPER_DEPTH: usize = 64;

#[link(name = "kernel32")]
extern "system" {
    fn ReadProcessMemory(
        hProcess: *mut c_void,
        lpBaseAddress: *const c_void,
        lpBuffer: *mut c_void,
        nSize: usize,
        lpNumberOfBytesRead: *mut usize,
    ) -> i32;
}

/// Abstract memory reader so the exact UE 5.8.3 reflection walker is proven offline in unit tests.
pub trait MemoryReader {
    fn read_bytes(&self, addr: usize, dst: &mut [u8]) -> bool;

    fn read_u8(&self, addr: usize) -> Option<u8> {
        let mut b = [0u8; 1];
        self.read_bytes(addr, &mut b).then_some(b[0])
    }
    fn read_u16(&self, addr: usize) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read_bytes(addr, &mut b)
            .then(|| u16::from_le_bytes(b))
    }
    fn read_u32(&self, addr: usize) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b)
            .then(|| u32::from_le_bytes(b))
    }
    fn read_i32(&self, addr: usize) -> Option<i32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b)
            .then(|| i32::from_le_bytes(b))
    }
    fn read_u64(&self, addr: usize) -> Option<u64> {
        let mut b = [0u8; 8];
        self.read_bytes(addr, &mut b)
            .then(|| u64::from_le_bytes(b))
    }
    fn read_usize(&self, addr: usize) -> Option<usize> {
        let mut b = [0u8; std::mem::size_of::<usize>()];
        self.read_bytes(addr, &mut b)
            .then(|| usize::from_le_bytes(b))
    }
}

/// Kernel-probe-guarded reader (`ReadProcessMemory(GetCurrentProcess(), ...)`).
/// Never raises an access violation even if GC unmaps a page concurrently.
pub struct Win32SafeReader {
    proc: *mut c_void,
}

impl Win32SafeReader {
    pub fn current_process() -> Self {
        Self {
            proc: unsafe { crate::win32::GetCurrentProcess() },
        }
    }
}

#[inline]
fn is_plausible_ptr(ptr: usize) -> bool {
    ptr >= 0x10000 && ptr < 0x0000_7FFF_FFFF_0000 && (ptr & 7) == 0
}

impl MemoryReader for Win32SafeReader {
    fn read_bytes(&self, addr: usize, dst: &mut [u8]) -> bool {
        if addr < 0x10000 || addr >= 0x0000_7FFF_FFFF_0000 || dst.is_empty() {
            return false;
        }
        let mut nread: usize = 0;
        let ok = unsafe {
            ReadProcessMemory(
                self.proc,
                addr as *const c_void,
                dst.as_mut_ptr() as *mut c_void,
                dst.len(),
                &mut nread,
            )
        };
        ok != 0 && nread == dst.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpedField {
    pub name: String,
    pub prop_type: String,
    pub sub_type: String,
    pub offset: i32,
    pub size: i32,
    pub array_dim: i32,
    pub flags: u64,
    /// For FBoolProperty: `((byte_offset as u32) << 8) | (field_mask as u32)`, or `-1` if non-bool.
    pub bool_mask: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpedFunc {
    pub name: String,
    pub rva: u32,
    pub flags: u32,
    pub parms_size: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpedType {
    pub name: String,
    pub kind: String, // "class" | "struct"
    pub super_name: String,
    pub size: i32,
    pub align: u16,
    pub flags: u32,
    pub fields: Vec<DumpedField>,
    pub funcs: Vec<DumpedFunc>,
}

#[derive(Debug, Clone)]
pub struct DumpedSdk {
    pub target: String,
    pub exe_timestamp: u32,
    pub exe_size: u32,
    pub live_objects: u64,
    pub types: Vec<DumpedType>,
}

pub struct WalkConfig {
    pub exe_base: usize,
    pub exe_size: u32,
    pub exe_timestamp: u32,
    pub guobject_array_addr: usize,
    pub fname_pool_addr: usize,
    pub fname_pool_init_addr: usize,
    pub target_name: String,
}

fn read_fname<R: MemoryReader>(
    mem: &R,
    pool_addr: usize,
    init_addr: usize,
    comp_idx: u32,
    cache: &mut HashMap<u32, String>,
) -> Option<String> {
    if comp_idx == 0 {
        return None;
    }
    if let Some(s) = cache.get(&comp_idx) {
        return Some(s.clone());
    }
    if mem.read_u8(init_addr)? == 0 {
        return None;
    }
    let block_idx = (comp_idx >> 16) as usize;
    if block_idx >= offsets::FNAME_POOL_MAX_BLOCKS {
        return None;
    }
    let block_ptr = mem.read_usize(pool_addr + offsets::FNAME_POOL_BLOCKS + block_idx * 8)?;
    if block_ptr == 0 {
        return None;
    }
    let off = ((comp_idx & 0xFFFF) as usize) * 2;
    let entry_ptr = block_ptr.checked_add(off)?;
    let header = mem.read_u16(entry_ptr)?;
    let is_wide = (header & 1) != 0;
    let len = ((header >> 6) as usize).min(256);
    if len == 0 {
        return None;
    }
    let data_ptr = entry_ptr + 2;
    let s = if is_wide {
        let mut raw = vec![0u8; len * 2];
        if !mem.read_bytes(data_ptr, &mut raw) {
            return None;
        }
        let u16s: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        let mut raw = vec![0u8; len];
        if !mem.read_bytes(data_ptr, &mut raw) {
            return None;
        }
        String::from_utf8_lossy(&raw).into_owned()
    };
    cache.insert(comp_idx, s.clone());
    Some(s)
}

fn read_uobject_name<R: MemoryReader>(
    mem: &R,
    cfg: &WalkConfig,
    obj: usize,
    cache: &mut HashMap<u32, String>,
) -> Option<String> {
    if obj == 0 {
        return None;
    }
    let idx = mem.read_u32(obj + offsets::UOBJECT_NAME_PRIVATE)?;
    read_fname(mem, cfg.fname_pool_addr, cfg.fname_pool_init_addr, idx, cache)
}

/// Classify a UObject's metaclass by walking `ClassPrivate` -> `SuperStruct` chain.
/// Returns `Some("class")` for UClass subclasses, `Some("struct")` for UScriptStruct/UStruct (excluding UFunction).
fn classify_ustruct_object<R: MemoryReader>(
    mem: &R,
    cfg: &WalkConfig,
    cls_ptr: usize,
    cache: &mut HashMap<u32, String>,
    cls_kind_cache: &mut HashMap<usize, Option<&'static str>>,
) -> Option<&'static str> {
    if let Some(&cached) = cls_kind_cache.get(&cls_ptr) {
        return cached;
    }
    let mut cur = cls_ptr;
    let mut seen = HashSet::new();
    let mut result: Option<&'static str> = None;
    for _ in 0..MAX_SUPER_DEPTH {
        if cur == 0 || !seen.insert(cur) {
            break;
        }
        if let Some(name) = read_uobject_name(mem, cfg, cur, cache) {
            match name.as_str() {
                "Function" | "DelegateFunction" | "SparseDelegateFunction" => {
                    result = None;
                    break;
                }
                "Class" | "BlueprintGeneratedClass" | "WidgetBlueprintGeneratedClass"
                | "AnimBlueprintGeneratedClass" => {
                    result = Some("class");
                    break;
                }
                "ScriptStruct" | "UserDefinedStruct" => {
                    result = Some("struct");
                    break;
                }
                "Struct" => {
                    result = Some("struct");
                    break;
                }
                _ => {}
            }
        }
        cur = mem.read_usize(cur + offsets::USTRUCT_SUPER_STRUCT).unwrap_or(0);
    }
    cls_kind_cache.insert(cls_ptr, result);
    result
}

fn resolve_property_subtype<R: MemoryReader>(
    mem: &R,
    cfg: &WalkConfig,
    prop_ptr: usize,
    prop_type: &str,
    cache: &mut HashMap<u32, String>,
) -> (String, i32) {
    match prop_type {
        "StructProperty" => {
            let sub = mem
                .read_usize(prop_ptr + offsets::FSTRUCT_PROP_STRUCT)
                .and_then(|p| read_uobject_name(mem, cfg, p, cache))
                .unwrap_or_default();
            (sub, -1)
        }
        "ObjectProperty" | "ClassProperty" | "SoftObjectProperty" | "SoftClassProperty"
        | "WeakObjectProperty" | "LazyObjectProperty" | "InterfaceProperty" => {
            let sub = mem
                .read_usize(prop_ptr + offsets::FOBJECT_PROP_CLASS)
                .and_then(|p| read_uobject_name(mem, cfg, p, cache))
                .unwrap_or_default();
            (sub, -1)
        }
        "ArrayProperty" => {
            let sub = mem
                .read_usize(prop_ptr + offsets::FARRAY_PROP_INNER)
                .and_then(|inner| {
                    let fcls = mem.read_usize(inner + offsets::FFIELD_CLASS_PRIVATE)?;
                    let cname_idx = mem.read_u32(fcls + offsets::FFIELD_CLASS_NAME)?;
                    read_fname(
                        mem,
                        cfg.fname_pool_addr,
                        cfg.fname_pool_init_addr,
                        cname_idx,
                        cache,
                    )
                })
                .unwrap_or_default();
            (sub, -1)
        }
        "BoolProperty" => {
            let byte_off = mem
                .read_u8(prop_ptr + offsets::FBOOL_PROP_BYTE_OFFSET)
                .unwrap_or(0);
            let field_mask = mem
                .read_u8(prop_ptr + offsets::FBOOL_PROP_FIELD_MASK)
                .unwrap_or(0xFF);
            let mask_packed = ((byte_off as i32) << 8) | (field_mask as i32);
            (String::new(), mask_packed)
        }
        _ => (String::new(), -1),
    }
}

/// Core reflection walker operating over any `MemoryReader` (live Win32 or offline mock).
pub fn walk_sdk<R: MemoryReader>(mem: &R, cfg: &WalkConfig) -> Result<DumpedSdk, String> {
    let chunks_ptr = mem
        .read_usize(cfg.guobject_array_addr)
        .ok_or("failed to read GUObjectArray.Objects")?;
    let num_elements = mem
        .read_i32(cfg.guobject_array_addr + 0x08)
        .ok_or("failed to read GUObjectArray.NumElements")?;
    let num_chunks = mem
        .read_i32(cfg.guobject_array_addr + 0x10)
        .ok_or("failed to read GUObjectArray.NumChunks")?;

    if chunks_ptr == 0 || num_elements <= 0 || num_chunks <= 0 || num_chunks > 1024 {
        return Err(format!(
            "GUObjectArray not ready (chunks_ptr=0x{chunks_ptr:X} num_elements={num_elements} num_chunks={num_chunks})"
        ));
    }

    let num_chunks = num_chunks as usize;
    let total_elems = (num_elements as usize).min(num_chunks * offsets::FUOBJECT_ITEMS_PER_CHUNK);

    let mut fname_cache: HashMap<u32, String> = HashMap::with_capacity(16384);
    let mut cls_kind_cache: HashMap<usize, Option<&'static str>> = HashMap::with_capacity(256);
    let mut types_by_name: HashMap<String, DumpedType> = HashMap::with_capacity(8192);
    let mut live_objects = 0u64;

    let mut chunk_buf = vec![0u8; offsets::FUOBJECT_ITEMS_PER_CHUNK * offsets::FUOBJECT_ITEM_SIZE];

    for c in 0..num_chunks {
        let base_idx = c * offsets::FUOBJECT_ITEMS_PER_CHUNK;
        if base_idx >= total_elems {
            break;
        }
        let Some(chunk_ptr) = mem.read_usize(chunks_ptr + c * 8) else {
            continue;
        };
        if chunk_ptr == 0 {
            continue;
        }
        let limit = (total_elems - base_idx).min(offsets::FUOBJECT_ITEMS_PER_CHUNK);
        let bytes_needed = limit * offsets::FUOBJECT_ITEM_SIZE;
        if !mem.read_bytes(chunk_ptr, &mut chunk_buf[..bytes_needed]) {
            continue;
        }

        for i in 0..limit {
            let item_off = i * offsets::FUOBJECT_ITEM_SIZE + offsets::FUOBJECT_ITEM_OBJECT;
            let obj = usize::from_le_bytes(chunk_buf[item_off..item_off + 8].try_into().unwrap());
            if obj == 0 {
                continue;
            }
            live_objects += 1;

            let Some(cls_ptr) = mem.read_usize(obj + offsets::UOBJECT_CLASS_PRIVATE) else {
                continue;
            };
            let Some(kind) =
                classify_ustruct_object(mem, cfg, cls_ptr, &mut fname_cache, &mut cls_kind_cache)
            else {
                continue;
            };

            let Some(name) = read_uobject_name(mem, cfg, obj, &mut fname_cache) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }

            let super_ptr = mem
                .read_usize(obj + offsets::USTRUCT_SUPER_STRUCT)
                .unwrap_or(0);
            let super_name = if super_ptr != 0 {
                read_uobject_name(mem, cfg, super_ptr, &mut fname_cache).unwrap_or_default()
            } else {
                String::new()
            };
            let props_size = mem
                .read_i32(obj + offsets::USTRUCT_PROPERTIES_SIZE)
                .unwrap_or(0);
            let min_align = mem
                .read_u16(obj + offsets::USTRUCT_MIN_ALIGNMENT)
                .unwrap_or(1);
            let class_flags = if kind == "class" {
                mem.read_u32(obj + offsets::UCLASS_CLASS_FLAGS).unwrap_or(0)
            } else {
                0
            };

            // Walk UStruct::ChildProperties (FField linked list)
            let mut fields = Vec::new();
            let mut prop = mem
                .read_usize(obj + offsets::USTRUCT_CHILD_PROPERTIES)
                .unwrap_or(0);
            let mut seen_props = HashSet::new();
            while prop != 0 && fields.len() < MAX_FIELDS_PER_STRUCT && seen_props.insert(prop) {
                let next_prop = mem.read_usize(prop + offsets::FFIELD_NEXT).unwrap_or(0);
                if let Some(fcls) = mem.read_usize(prop + offsets::FFIELD_CLASS_PRIVATE) {
                    let cast_flags = mem
                        .read_u64(fcls + offsets::FFIELD_CLASS_CAST_FLAGS)
                        .unwrap_or(0);
                    if (cast_flags & offsets::CASTCLASS_FPROPERTY) != 0 {
                        let pname = mem
                            .read_u32(prop + offsets::FFIELD_NAME_PRIVATE)
                            .and_then(|idx| {
                                read_fname(
                                    mem,
                                    cfg.fname_pool_addr,
                                    cfg.fname_pool_init_addr,
                                    idx,
                                    &mut fname_cache,
                                )
                            })
                            .unwrap_or_default();
                        if !pname.is_empty() {
                            let ptype = mem
                                .read_u32(fcls + offsets::FFIELD_CLASS_NAME)
                                .and_then(|idx| {
                                    read_fname(
                                        mem,
                                        cfg.fname_pool_addr,
                                        cfg.fname_pool_init_addr,
                                        idx,
                                        &mut fname_cache,
                                    )
                                })
                                .unwrap_or_else(|| "Property".into());
                            let array_dim = mem
                                .read_i32(prop + offsets::FPROPERTY_ARRAY_DIM)
                                .unwrap_or(1);
                            let elem_size = mem
                                .read_i32(prop + offsets::FPROPERTY_ELEMENT_SIZE)
                                .unwrap_or(0);
                            let pflags = mem.read_u64(prop + offsets::FPROPERTY_FLAGS).unwrap_or(0);
                            let offset = mem
                                .read_i32(prop + offsets::FPROPERTY_OFFSET_INTERNAL)
                                .unwrap_or(0);
                            let (sub_type, bool_mask) = resolve_property_subtype(
                                mem,
                                cfg,
                                prop,
                                &ptype,
                                &mut fname_cache,
                            );
                            fields.push(DumpedField {
                                name: pname,
                                prop_type: ptype,
                                sub_type,
                                offset,
                                size: elem_size,
                                array_dim,
                                flags: pflags,
                                bool_mask,
                            });
                        }
                    }
                }
                prop = next_prop;
            }
            fields.sort_by_key(|f| (f.offset, f.bool_mask));

            // Walk UStruct::Children (UField linked list of UFunctions)
            let mut funcs = Vec::new();
            let mut child = mem.read_usize(obj + offsets::USTRUCT_CHILDREN).unwrap_or(0);
            let mut seen_children = HashSet::new();
            while child != 0
                && funcs.len() < MAX_CHILDREN_PER_STRUCT
                && seen_children.insert(child)
            {
                let next_child = mem.read_usize(child + offsets::UFIELD_NEXT).unwrap_or(0);
                if let Some(c_cls) = mem.read_usize(child + offsets::UOBJECT_CLASS_PRIVATE) {
                    let c_cls_name =
                        read_uobject_name(mem, cfg, c_cls, &mut fname_cache).unwrap_or_default();
                    if c_cls_name == "Function"
                        || c_cls_name == "DelegateFunction"
                        || c_cls_name == "SparseDelegateFunction"
                    {
                        if let Some(fname) = read_uobject_name(mem, cfg, child, &mut fname_cache) {
                            let fflags = mem.read_u32(child + offsets::UFUNCTION_FLAGS).unwrap_or(0);
                            let parms = mem
                                .read_u16(child + offsets::UFUNCTION_PARMS_SIZE)
                                .unwrap_or(0);
                            let func_ptr =
                                mem.read_usize(child + offsets::UFUNCTION_FUNC).unwrap_or(0);
                            let rva = if func_ptr >= cfg.exe_base
                                && func_ptr < cfg.exe_base.saturating_add(cfg.exe_size as usize)
                            {
                                (func_ptr - cfg.exe_base) as u32
                            } else {
                                0
                            };
                            funcs.push(DumpedFunc {
                                name: fname,
                                rva,
                                flags: fflags,
                                parms_size: parms,
                            });
                        }
                    }
                }
                child = next_child;
            }
            funcs.sort_by(|a, b| a.name.cmp(&b.name));

            let entry = DumpedType {
                name: name.clone(),
                kind: kind.to_string(),
                super_name,
                size: props_size,
                align: min_align,
                flags: class_flags,
                fields,
                funcs,
            };

            // Keep the richest definition if duplicate short names exist
            match types_by_name.get(&name) {
                Some(prev)
                    if prev.fields.len() + prev.funcs.len()
                        >= entry.fields.len() + entry.funcs.len() => {}
                _ => {
                    types_by_name.insert(name, entry);
                }
            }
        }
    }

    let mut types: Vec<DumpedType> = types_by_name.into_values().collect();
    types.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(DumpedSdk {
        target: cfg.target_name.clone(),
        exe_timestamp: cfg.exe_timestamp,
        exe_size: cfg.exe_size,
        live_objects,
        types,
    })
}

/// Serialize `DumpedSdk` to compact, deterministic JSON (parsed in <20 ms by `asatool`).
pub fn write_sdk_json<W: Write>(sdk: &DumpedSdk, w: &mut W) -> std::io::Result<()> {
    let classes = sdk.types.iter().filter(|t| t.kind == "class").count();
    let structs = sdk.types.len() - classes;
    let total_fields: usize = sdk.types.iter().map(|t| t.fields.len()).sum();
    let total_funcs: usize = sdk.types.iter().map(|t| t.funcs.len()).sum();

    writeln!(w, "{{")?;
    writeln!(w, "  \"schema\": 1,")?;
    writeln!(w, "  \"target\": \"{}\",", json_escape(&sdk.target))?;
    writeln!(w, "  \"exe_timestamp\": \"0x{:08X}\",", sdk.exe_timestamp)?;
    writeln!(w, "  \"exe_size\": \"0x{:08X}\",", sdk.exe_size)?;
    writeln!(w, "  \"ue_version\": \"5.8.3\",")?;
    writeln!(
        w,
        "  \"stats\": {{\"live_objects\": {}, \"classes\": {}, \"structs\": {}, \"fields\": {}, \"ufuncs\": {}}},",
        sdk.live_objects, classes, structs, total_fields, total_funcs
    )?;
    writeln!(w, "  \"types\": [")?;

    for (ti, ty) in sdk.types.iter().enumerate() {
        write!(
            w,
            "    {{\"name\":\"{}\",\"kind\":\"{}\",\"super\":\"{}\",\"size\":{},\"align\":{},\"flags\":{},\"fields\":[",
            json_escape(&ty.name),
            json_escape(&ty.kind),
            json_escape(&ty.super_name),
            ty.size,
            ty.align,
            ty.flags
        )?;
        for (fi, f) in ty.fields.iter().enumerate() {
            if fi > 0 {
                write!(w, ",")?;
            }
            write!(
                w,
                "{{\"name\":\"{}\",\"type\":\"{}\",\"sub\":\"{}\",\"off\":{},\"size\":{},\"dim\":{},\"flags\":{},\"bit\":{}}}",
                json_escape(&f.name),
                json_escape(&f.prop_type),
                json_escape(&f.sub_type),
                f.offset,
                f.size,
                f.array_dim,
                f.flags,
                f.bool_mask
            )?;
        }
        write!(w, "],\"funcs\":[")?;
        for (ui, u) in ty.funcs.iter().enumerate() {
            if ui > 0 {
                write!(w, ",")?;
            }
            write!(
                w,
                "{{\"name\":\"{}\",\"rva\":\"0x{:08X}\",\"flags\":{},\"parms\":{}}}",
                json_escape(&u.name),
                u.rva,
                u.flags,
                u.parms_size
            )?;
        }
        let comma = if ti + 1 < sdk.types.len() { "," } else { "" };
        writeln!(w, "]}}{comma}")?;
    }

    writeln!(w, "  ]")?;
    writeln!(w, "}}")
}

fn resolve_default_out_path() -> PathBuf {
    if let Ok(p) = std::env::var("ASA_DUMP_SDK_OUT") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let repo_default = PathBuf::from(r"C:\Users\Jk101\Projects\asa-render\target\asatool-index\sdk-server.json");
    if repo_default.parent().and_then(|p| p.parent()).is_some_and(|t| t.is_dir()) {
        return repo_default;
    }
    PathBuf::from("target")
        .join("asatool-index")
        .join("sdk-server.json")
}

fn write_atomic_sdk(sdk: &DumpedSdk, out_path: &Path) -> Result<u64, String> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    }
    let tmp = out_path.with_extension(format!("json.tmp.{}", std::process::id()));
    let file = File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let mut bw = BufWriter::with_capacity(512 * 1024, file);
    if let Err(e) = write_sdk_json(sdk, &mut bw) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write sdk json: {e}"));
    }
    bw.flush().map_err(|e| format!("flush: {e}"))?;
    drop(bw);
    let sz = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if out_path.exists() {
        let _ = fs::remove_file(out_path);
    }
    fs::rename(&tmp, out_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename: {e}")
    })?;
    Ok(sz)
}

static DUMP_DONE: AtomicBool = AtomicBool::new(false);
static DUMP_STOP: AtomicBool = AtomicBool::new(false);
static WATCH_EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static WATCH_EXE_SIZE: AtomicUsize = AtomicUsize::new(0);
static WATCH_EXE_TS: AtomicUsize = AtomicUsize::new(0);

fn run_live_dump_once(exe_base: usize, exe_size: u32, exe_timestamp: u32) -> Result<(), String> {
    if DUMP_DONE.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let t0 = std::time::Instant::now();
    let reader = Win32SafeReader::current_process();
    let cfg = WalkConfig {
        exe_base,
        exe_size,
        exe_timestamp,
        guobject_array_addr: exe_base + globals::GUOBJECT_ARRAY as usize,
        fname_pool_addr: exe_base + globals::FNAME_POOL as usize,
        fname_pool_init_addr: exe_base + globals::FNAME_POOL_INITIALIZED as usize,
        target_name: "server".into(),
    };
    let sdk = match walk_sdk(&reader, &cfg) {
        Ok(s) => s,
        Err(e) => {
            DUMP_DONE.store(false, Ordering::Release);
            return Err(e);
        }
    };
    let out_path = resolve_default_out_path();
    let bytes = write_atomic_sdk(&sdk, &out_path)?;
    let total_fields: usize = sdk.types.iter().map(|t| t.fields.len()).sum();
    let total_funcs: usize = sdk.types.iter().map(|t| t.funcs.len()).sum();
    crate::log(&format!(
        "sdk_dump: wrote {} types ({} fields, {} ufuncs, {:.2} MB) to {} in {:.1} ms",
        sdk.types.len(),
        total_fields,
        total_funcs,
        bytes as f64 / (1024.0 * 1024.0),
        out_path.display(),
        t0.elapsed().as_secs_f64() * 1000.0
    ));
    Ok(())
}

/// Spawn opt-in watcher thread when `ASA_DUMP_SDK=1`. Waits until `GWorld` + `GUObjectArray` are populated, then dumps once.
pub fn install(h: &HostApi) {
    WATCH_EXE_BASE.store(h.exe_base, Ordering::Release);
    WATCH_EXE_SIZE.store(h.exe_size as usize, Ordering::Release);
    WATCH_EXE_TS.store(h.exe_timestamp as usize, Ordering::Release);
    DUMP_DONE.store(false, Ordering::Release);
    DUMP_STOP.store(false, Ordering::Release);

    let exe_base = h.exe_base;
    let exe_size = h.exe_size;
    let exe_ts = h.exe_timestamp;
    crate::log("sdk_dump: ASA_DUMP_SDK=1 enabled; waiting for GWorld + GUObjectArray");

    let _ = std::thread::Builder::new()
        .name("asa-sdk-dump".into())
        .spawn(move || {
            let reader = Win32SafeReader::current_process();
            let gworld_addr = exe_base + globals::GWORLD as usize;
            let num_elems_addr = exe_base + globals::GUOBJECT_ARRAY as usize + 0x08;
            let mut stable_ticks = 0u32;
            let mut last_elems = 0i32;

            while !DUMP_STOP.load(Ordering::Acquire) && !DUMP_DONE.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(1000));
                if DUMP_STOP.load(Ordering::Acquire) {
                    break;
                }
                let gworld = reader.read_usize(gworld_addr).unwrap_or(0);
                let elems = reader.read_i32(num_elems_addr).unwrap_or(0);
                if is_plausible_ptr(gworld) && elems >= 10_000 {
                    if (elems - last_elems).abs() < 256 {
                        stable_ticks += 1;
                    } else {
                        stable_ticks = 0;
                    }
                    last_elems = elems;
                    if stable_ticks >= 2 {
                        if let Err(e) = run_live_dump_once(exe_base, exe_size, exe_ts) {
                            crate::log(&format!("sdk_dump: deferred error: {e}"));
                        }
                        break;
                    }
                }
            }
        });
}

/// Called from `asa_payload_shutdown`: stops watcher and dumps immediately if not yet dumped.
pub fn shutdown() {
    DUMP_STOP.store(true, Ordering::Release);
    let base = WATCH_EXE_BASE.load(Ordering::Acquire);
    if base != 0 && !DUMP_DONE.load(Ordering::Acquire) {
        let size = WATCH_EXE_SIZE.load(Ordering::Acquire) as u32;
        let ts = WATCH_EXE_TS.load(Ordering::Acquire) as u32;
        let _ = run_live_dump_once(base, size, ts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In-memory synthetic UE 5.8.3 address space for offline end-to-end walker verification.
    struct MockMem {
        base: usize,
        buf: Vec<u8>,
    }

    impl MockMem {
        fn new(base: usize, size: usize) -> Self {
            Self {
                base,
                buf: vec![0u8; size],
            }
        }
        fn w_u8(&mut self, addr: usize, v: u8) {
            self.buf[addr - self.base] = v;
        }
        fn w_u16(&mut self, addr: usize, v: u16) {
            self.buf[addr - self.base..addr - self.base + 2].copy_from_slice(&v.to_le_bytes());
        }
        fn w_u32(&mut self, addr: usize, v: u32) {
            self.buf[addr - self.base..addr - self.base + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn w_i32(&mut self, addr: usize, v: i32) {
            self.buf[addr - self.base..addr - self.base + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn w_u64(&mut self, addr: usize, v: u64) {
            self.buf[addr - self.base..addr - self.base + 8].copy_from_slice(&v.to_le_bytes());
        }
        fn w_usize(&mut self, addr: usize, v: usize) {
            self.buf[addr - self.base..addr - self.base + 8].copy_from_slice(&v.to_le_bytes());
        }
        fn w_bytes(&mut self, addr: usize, b: &[u8]) {
            self.buf[addr - self.base..addr - self.base + b.len()].copy_from_slice(b);
        }
    }

    impl MemoryReader for MockMem {
        fn read_bytes(&self, addr: usize, dst: &mut [u8]) -> bool {
            if addr < self.base {
                return false;
            }
            let off = addr - self.base;
            if off + dst.len() > self.buf.len() {
                return false;
            }
            dst.copy_from_slice(&self.buf[off..off + dst.len()]);
            true
        }
    }

    #[test]
    fn walks_synthetic_ue583_reflection_layout_end_to_end() {
        let base = 0x0001_4000_0000usize;
        let mut mem = MockMem::new(base, 0x0030_0000);

        let fname_init = base + 0x1000;
        let fname_pool = base + 0x2000;
        let fname_block0 = base + 0x10000;
        let guobj_array = base + 0x20000;
        let chunks_tbl = base + 0x21000;
        let chunk0 = base + 0x30000; // 65536 * 0x18 = 0x180000 bytes -> 0x30000..0x1B0000
        let heap = base + 0x1C0000;

        mem.w_u8(fname_init, 1);
        mem.w_usize(fname_pool + offsets::FNAME_POOL_BLOCKS, fname_block0);

        // Helper to intern ASCII FName into block 0
        let mut fname_cursor = 2usize; // start at word index 1 (offset 2) so comp_idx != 0
        let mut intern = |m: &mut MockMem, s: &str| -> u32 {
            let comp_idx = (fname_cursor / 2) as u32;
            let hdr = ((s.len() as u16) << 6) | 0; // narrow ASCII
            m.w_u16(fname_block0 + fname_cursor, hdr);
            m.w_bytes(fname_block0 + fname_cursor + 2, s.as_bytes());
            let adv = (2 + s.len() + 1) & !1;
            fname_cursor += adv;
            comp_idx
        };

        let n_class = intern(&mut mem, "Class");
        let n_struct = intern(&mut mem, "ScriptStruct");
        let n_function = intern(&mut mem, "Function");
        let n_actor = intern(&mut mem, "AActor");
        let n_dino = intern(&mut mem, "APrimalDinoCharacter");
        let n_fvector = intern(&mut mem, "FVector");
        let n_team = intern(&mut mem, "TargetingTeam");
        let n_tamed = intern(&mut mem, "bIsTamed");
        let n_loc = intern(&mut mem, "RelativeLocation");
        let n_int_prop = intern(&mut mem, "IntProperty");
        let n_bool_prop = intern(&mut mem, "BoolProperty");
        let n_struct_prop = intern(&mut mem, "StructProperty");
        let n_get_loc = intern(&mut mem, "K2_GetActorLocation");

        // Allocate objects on synthetic heap
        let cls_class = heap + 0x0000; // UClass::StaticClass
        let cls_script_struct = heap + 0x0200; // UScriptStruct::StaticClass
        let cls_function = heap + 0x0400; // UFunction::StaticClass
        let obj_actor = heap + 0x0600; // AActor UClass
        let obj_dino = heap + 0x0800; // APrimalDinoCharacter UClass
        let obj_fvector = heap + 0x0A00; // FVector UScriptStruct
        let obj_fn_get_loc = heap + 0x0C00; // UFunction K2_GetActorLocation

        let fcls_int = heap + 0x1000;
        let fcls_bool = heap + 0x1100;
        let fcls_struct = heap + 0x1200;

        let prop_team = heap + 0x2000;
        let prop_tamed = heap + 0x2100;
        let prop_loc = heap + 0x2200;

        // Wire metaclasses
        mem.w_usize(cls_class + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
        mem.w_u32(cls_class + offsets::UOBJECT_NAME_PRIVATE, n_class);

        mem.w_usize(cls_script_struct + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
        mem.w_u32(cls_script_struct + offsets::UOBJECT_NAME_PRIVATE, n_struct);

        mem.w_usize(cls_function + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
        mem.w_u32(cls_function + offsets::UOBJECT_NAME_PRIVATE, n_function);

        // Wire FFieldClass descriptors (Name at +0x08, CastFlags at +0x20)
        for (addr, nm) in [
            (fcls_int, n_int_prop),
            (fcls_bool, n_bool_prop),
            (fcls_struct, n_struct_prop),
        ] {
            mem.w_u32(addr + offsets::FFIELD_CLASS_NAME, nm);
            mem.w_u64(addr + offsets::FFIELD_CLASS_CAST_FLAGS, offsets::CASTCLASS_FPROPERTY | 1);
        }

        // Wire FVector UScriptStruct
        mem.w_usize(obj_fvector + offsets::UOBJECT_CLASS_PRIVATE, cls_script_struct);
        mem.w_u32(obj_fvector + offsets::UOBJECT_NAME_PRIVATE, n_fvector);
        mem.w_i32(obj_fvector + offsets::USTRUCT_PROPERTIES_SIZE, 24);
        mem.w_u16(obj_fvector + offsets::USTRUCT_MIN_ALIGNMENT, 8);

        // Wire UFunction K2_GetActorLocation on AActor (Func RVA = 0x0012_3450)
        mem.w_usize(obj_fn_get_loc + offsets::UOBJECT_CLASS_PRIVATE, cls_function);
        mem.w_u32(obj_fn_get_loc + offsets::UOBJECT_NAME_PRIVATE, n_get_loc);
        mem.w_u32(obj_fn_get_loc + offsets::UFUNCTION_FLAGS, 0x0400_0401);
        mem.w_u16(obj_fn_get_loc + offsets::UFUNCTION_PARMS_SIZE, 24);
        mem.w_usize(obj_fn_get_loc + offsets::UFUNCTION_FUNC, base + 0x0012_3450);

        // Wire AActor UClass with RelativeLocation StructProperty + K2_GetActorLocation UFunction
        mem.w_usize(obj_actor + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
        mem.w_u32(obj_actor + offsets::UOBJECT_NAME_PRIVATE, n_actor);
        mem.w_i32(obj_actor + offsets::USTRUCT_PROPERTIES_SIZE, 0x2A0);
        mem.w_u16(obj_actor + offsets::USTRUCT_MIN_ALIGNMENT, 8);
        mem.w_usize(obj_actor + offsets::USTRUCT_CHILD_PROPERTIES, prop_loc);
        mem.w_usize(obj_actor + offsets::USTRUCT_CHILDREN, obj_fn_get_loc);

        mem.w_usize(prop_loc + offsets::FFIELD_CLASS_PRIVATE, fcls_struct);
        mem.w_u32(prop_loc + offsets::FFIELD_NAME_PRIVATE, n_loc);
        mem.w_i32(prop_loc + offsets::FPROPERTY_ARRAY_DIM, 1);
        mem.w_i32(prop_loc + offsets::FPROPERTY_ELEMENT_SIZE, 24);
        mem.w_i32(prop_loc + offsets::FPROPERTY_OFFSET_INTERNAL, 0x130);
        mem.w_usize(prop_loc + offsets::FSTRUCT_PROP_STRUCT, obj_fvector);

        // Wire APrimalDinoCharacter : AActor with TargetingTeam (+0x1080) and bIsTamed (+0x1084 bit 0x04)
        mem.w_usize(obj_dino + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
        mem.w_u32(obj_dino + offsets::UOBJECT_NAME_PRIVATE, n_dino);
        mem.w_usize(obj_dino + offsets::USTRUCT_SUPER_STRUCT, obj_actor);
        mem.w_i32(obj_dino + offsets::USTRUCT_PROPERTIES_SIZE, 0x2400);
        mem.w_u16(obj_dino + offsets::USTRUCT_MIN_ALIGNMENT, 16);
        mem.w_u32(obj_dino + offsets::UCLASS_CLASS_FLAGS, 0x0010_0000);
        mem.w_usize(obj_dino + offsets::USTRUCT_CHILD_PROPERTIES, prop_team);

        mem.w_usize(prop_team + offsets::FFIELD_CLASS_PRIVATE, fcls_int);
        mem.w_usize(prop_team + offsets::FFIELD_NEXT, prop_tamed);
        mem.w_u32(prop_team + offsets::FFIELD_NAME_PRIVATE, n_team);
        mem.w_i32(prop_team + offsets::FPROPERTY_ARRAY_DIM, 1);
        mem.w_i32(prop_team + offsets::FPROPERTY_ELEMENT_SIZE, 4);
        mem.w_i32(prop_team + offsets::FPROPERTY_OFFSET_INTERNAL, 0x1080);

        mem.w_usize(prop_tamed + offsets::FFIELD_CLASS_PRIVATE, fcls_bool);
        mem.w_u32(prop_tamed + offsets::FFIELD_NAME_PRIVATE, n_tamed);
        mem.w_i32(prop_tamed + offsets::FPROPERTY_ARRAY_DIM, 1);
        mem.w_i32(prop_tamed + offsets::FPROPERTY_ELEMENT_SIZE, 1);
        mem.w_i32(prop_tamed + offsets::FPROPERTY_OFFSET_INTERNAL, 0x1084);
        mem.w_u8(prop_tamed + offsets::FBOOL_PROP_BYTE_OFFSET, 0);
        mem.w_u8(prop_tamed + offsets::FBOOL_PROP_FIELD_MASK, 0x04);

        // Populate GUObjectArray with 4 objects
        let objs = [obj_actor, obj_dino, obj_fvector, obj_fn_get_loc];
        mem.w_usize(guobj_array, chunks_tbl);
        mem.w_i32(guobj_array + 0x08, objs.len() as i32);
        mem.w_i32(guobj_array + 0x0C, 65536);
        mem.w_i32(guobj_array + 0x10, 1);
        mem.w_i32(guobj_array + 0x14, 1);
        mem.w_usize(chunks_tbl, chunk0);
        for (i, &o) in objs.iter().enumerate() {
            mem.w_usize(
                chunk0 + i * offsets::FUOBJECT_ITEM_SIZE + offsets::FUOBJECT_ITEM_OBJECT,
                o,
            );
        }

        let cfg = WalkConfig {
            exe_base: base,
            exe_size: 0x0D24_7000,
            exe_timestamp: 0x374B_DDC8,
            guobject_array_addr: guobj_array,
            fname_pool_addr: fname_pool,
            fname_pool_init_addr: fname_init,
            target_name: "server".into(),
        };

        let sdk = walk_sdk(&mem, &cfg).expect("walk_sdk");
        assert_eq!(sdk.live_objects, 4);
        assert_eq!(sdk.types.len(), 3); // AActor, APrimalDinoCharacter, FVector (UFunction excluded from types)

        let dino = sdk
            .types
            .iter()
            .find(|t| t.name == "APrimalDinoCharacter")
            .unwrap();
        assert_eq!(dino.kind, "class");
        assert_eq!(dino.super_name, "AActor");
        assert_eq!(dino.size, 0x2400);
        assert_eq!(dino.fields.len(), 2);
        assert_eq!(dino.fields[0].name, "TargetingTeam");
        assert_eq!(dino.fields[0].offset, 0x1080);
        assert_eq!(dino.fields[0].size, 4);
        assert_eq!(dino.fields[1].name, "bIsTamed");
        assert_eq!(dino.fields[1].offset, 0x1084);
        assert_eq!(dino.fields[1].bool_mask, 0x0004);

        let actor = sdk.types.iter().find(|t| t.name == "AActor").unwrap();
        assert_eq!(actor.fields[0].sub_type, "FVector");
        assert_eq!(actor.funcs.len(), 1);
        assert_eq!(actor.funcs[0].name, "K2_GetActorLocation");
        assert_eq!(actor.funcs[0].rva, 0x0012_3450);

        // Verify JSON serialization is valid & contains expected keys
        let mut json_bytes = Vec::new();
        write_sdk_json(&sdk, &mut json_bytes).expect("write json");
        let json_str = String::from_utf8(json_bytes).unwrap();
        assert!(json_str.contains("\"name\":\"APrimalDinoCharacter\""));
        assert!(json_str.contains("\"name\":\"TargetingTeam\""));
        assert!(json_str.contains("\"rva\":\"0x00123450\""));
    }
}
