// lib.rs — Shared opt-in (`ASA_DUMP_SDK=1`) probe-guarded UE 5.8.3 runtime reflection SDK dumper.
// Parameterized by `(guobject_array_rva, fname_pool_rva, fname_pool_init_rva, output_path, target_name)`
// so both `asa-payload` (server) and `asa-client-prof` (client) share one verified reflection walker
// with zero code duplication and zero overhead when `ASA_DUMP_SDK` is unset.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Verified UE 5.8.3 reflection offsets shared identically across `ArkAscendedServer.exe` (`0x374BDDC8`)
/// and `ArkAscended.exe` (`0x8B49AECB`).
/// Every offset below was verified directly via `asatool` disassembly of CoreUObject & ScriptCore
/// on both binaries.
pub mod offsets {
    // GUObjectArray (`ObjObjects`: Objects +0x00, NumElements +0x08, MaxElements +0x0C, NumChunks +0x10)
    pub const FUOBJECT_ITEMS_PER_CHUNK: usize = 65536;
    pub const FUOBJECT_ITEM_SIZE: usize = 0x18;
    pub const FUOBJECT_ITEM_OBJECT: usize = 0x08; // server 0x1618685 / client 0x01958828 & 0x053D1166

    // FNamePool (`Blocks` at +0x10; server 0x01441520 / client 0x01723E14)
    pub const FNAME_POOL_BLOCKS: usize = 0x10; // block_ptr = *(pool + 0x10 + (idx>>16)*8)
    pub const FNAME_POOL_MAX_BLOCKS: usize = 8192;

    // UObjectBase (sizeof = 0x28)
    pub const UOBJECT_FLAGS: usize = 0x08; // i32
    pub const UOBJECT_INTERNAL_INDEX: usize = 0x0C; // i32
    pub const UOBJECT_CLASS_PRIVATE: usize = 0x10; // UClass* (server 0x014E587C / client 0x0195883E)
    pub const UOBJECT_NAME_PRIVATE: usize = 0x18; // FName (ComparisonIndex u32 + Number u32)
    pub const UOBJECT_OUTER_PRIVATE: usize = 0x20; // UObject* (server 0x015308DB)

    // UField : UObject (sizeof = 0x30)
    pub const UFIELD_NEXT: usize = 0x28; // UField* (server 0x01530D55)

    // UStruct : UField (sizeof = 0xB0)
    pub const USTRUCT_SUPER_STRUCT: usize = 0x40; // UStruct* (server 0x01530CC7)
    pub const USTRUCT_CHILDREN: usize = 0x48; // UField* (server 0x01530CF3)
    pub const USTRUCT_CHILD_PROPERTIES: usize = 0x50; // FField* (server 0x014E5833, 0x0153355E)
    pub const USTRUCT_PROPERTIES_SIZE: usize = 0x58; // i32 (server 0x01533550 / client 0x0182059A)
    pub const USTRUCT_MIN_ALIGNMENT: usize = 0x5C; // u16 (server 0x01533556 / client 0x018205A1)

    // UClass : UStruct
    pub const UCLASS_CLASS_FLAGS: usize = 0xDC; // u32 (server 0x01530448)

    // UFunction : UStruct
    pub const UFUNCTION_FLAGS: usize = 0xB0; // u32 (server 0x0161D576)
    pub const UFUNCTION_PARMS_SIZE: usize = 0xB6; // u16 (server 0x0161D6DF)
    pub const UFUNCTION_RETURN_OFFSET: usize = 0xB8; // u16 (server 0x0161D88A)
    pub const UFUNCTION_FUNC: usize = 0xD8; // FNativeFuncPtr (server 0x01532EE0)

    // FField (UE 5.8.3 compact layout, sizeof = 0x30; client FObjectProperty::Construct 0x018F5ECE..0x018F5EE0)
    pub const FFIELD_CLASS_PRIVATE: usize = 0x08; // FFieldClass*
    pub const FFIELD_NEXT: usize = 0x18; // FField*
    pub const FFIELD_NAME_PRIVATE: usize = 0x20; // FName

    // FFieldClass (vtable at +0x00, Name at +0x08, CastFlags at +0x20)
    pub const FFIELD_CLASS_NAME: usize = 0x08; // FName
    pub const FFIELD_CLASS_CAST_FLAGS: usize = 0x20; // u64

    // FProperty : FField (sizeof = 0x70; server 0x015D426D / client 0x018F5EF7 & 0x018E0936)
    pub const FPROPERTY_ARRAY_DIM: usize = 0x30; // i32
    pub const FPROPERTY_ELEMENT_SIZE: usize = 0x34; // i32 (client 0x018E0936)
    pub const FPROPERTY_FLAGS: usize = 0x38; // u64
    pub const FPROPERTY_OFFSET_INTERNAL: usize = 0x44; // i32

    // FProperty subclass payloads at +0x70
    pub const FSTRUCT_PROP_STRUCT: usize = 0x70; // UScriptStruct*
    pub const FOBJECT_PROP_CLASS: usize = 0x70; // UClass* (client 0x018F5EF7)
    pub const FARRAY_PROP_INNER: usize = 0x70; // FProperty*
    pub const FBOOL_PROP_FIELD_SIZE: usize = 0x70; // u8
    pub const FBOOL_PROP_BYTE_OFFSET: usize = 0x71; // u8
    pub const FBOOL_PROP_BYTE_MASK: usize = 0x72; // u8
    pub const FBOOL_PROP_FIELD_MASK: usize = 0x73; // u8

    pub const CASTCLASS_FPROPERTY: u64 = 0x8000;
}

/// Target binary specification for `asa_sdk_dump::dump_if_requested(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetDumpConfig {
    /// Target label serialized into JSON (`"server"` | `"client"`).
    pub target_name: &'static str,
    /// Expected PE32+ `TimeDateStamp`.
    pub expected_timestamp: u32,
    /// Expected PE32+ `SizeOfImage`.
    pub expected_image_size: u32,
    /// RVA of `GUObjectArray.ObjObjects` (`Objects` at `+0x00`, `NumElements` at `+0x08`, `NumChunks` at `+0x10`).
    pub guobject_array_rva: u32,
    /// RVA of `FNamePool` (`GNamePool`, `Blocks` table at `+0x10`).
    pub fname_pool_rva: u32,
    /// RVA of `bNamePoolInitialized` byte (`!= 0` once `FNamePool` is constructed).
    pub fname_pool_init_rva: u32,
    /// RVA of `GEngine` / `GWorld` pointer used by the watcher to confirm engine initialization.
    pub readiness_ptr_rva: u32,
    /// Default output file name under `target/asatool-index/` (e.g., `"sdk-server.json"` or `"sdk-client.json"`).
    pub default_output_filename: &'static str,
}

/// Verified UE 5.8.3 dedicated server config (`ArkAscendedServer.exe`, BuildID 27074209, ARK 98.28).
pub const SERVER_98_28_CONFIG: TargetDumpConfig = TargetDumpConfig {
    target_name: "server",
    expected_timestamp: 0x374B_DDC8,
    expected_image_size: 0x0D24_7000,
    guobject_array_rva: 0x0C2E_CD80,
    fname_pool_rva: 0x0C21_6000,
    fname_pool_init_rva: 0x0C21_5DD9,
    readiness_ptr_rva: 0x0C39_4688,
    default_output_filename: "sdk-server.json",
};

/// Verified UE 5.8.3 client config (`ArkAscended.exe`, BuildID 26821536, ARK 98.15).
/// Verified offline via `asatool` disassembly:
/// - `GUObjectArray`: `0x0DA3_F740` (`Objects` `+0x00` @ `0x053D1132`, `NumElements` `+0x08` @ `0x053D1119`, `MaxElements` `+0x0C` @ `0x019587C7`, `NumChunks` `+0x10` @ `0x019592B6`)
/// - `FNamePool`: `0x0DE0_01C0` (`0x01728E19`, `Blocks` `+0x10` @ `0x01723E14`)
/// - `FNamePoolInitialized`: `0x0DDD_B92D` (`0x01728E08`)
/// - `GEngine`: `0x0DEF_5260` (`0x0433A152`)
pub const CLIENT_98_15_CONFIG: TargetDumpConfig = TargetDumpConfig {
    target_name: "client",
    expected_timestamp: 0x8B49_AECB,
    expected_image_size: 0x0EE8_1000,
    guobject_array_rva: 0x0DA3_F740,
    fname_pool_rva: 0x0DE0_01C0,
    fname_pool_init_rva: 0x0DDD_B92D,
    readiness_ptr_rva: 0x0DEF_5260,
    default_output_filename: "sdk-client.json",
};

const MAX_FIELDS_PER_STRUCT: usize = 4096;
const MAX_CHILDREN_PER_STRUCT: usize = 4096;
const MAX_SUPER_DEPTH: usize = 64;

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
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
    #[cfg(windows)]
    pub fn current_process() -> Self {
        Self {
            proc: unsafe { GetCurrentProcess() },
        }
    }

    #[cfg(not(windows))]
    pub fn current_process() -> Self {
        Self {
            proc: std::ptr::null_mut(),
        }
    }
}

#[inline]
pub fn is_plausible_ptr(ptr: usize) -> bool {
    ptr >= 0x10000 && ptr < 0x0000_7FFF_FFFF_0000 && (ptr & 7) == 0
}

impl MemoryReader for Win32SafeReader {
    #[cfg(windows)]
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

    #[cfg(not(windows))]
    fn read_bytes(&self, _addr: usize, _dst: &mut [u8]) -> bool {
        let _ = self.proc;
        false
    }
}

/// Escape a string for JSON serialization.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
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

#[derive(Debug, Clone)]
pub struct WalkConfig {
    pub exe_base: usize,
    pub exe_size: u32,
    pub exe_timestamp: u32,
    pub guobject_array_addr: usize,
    pub fname_pool_addr: usize,
    pub fname_pool_init_addr: usize,
    pub target_name: String,
}

impl WalkConfig {
    pub fn from_target(
        exe_base: usize,
        exe_size: u32,
        exe_timestamp: u32,
        cfg: TargetDumpConfig,
    ) -> Self {
        Self {
            exe_base,
            exe_size,
            exe_timestamp,
            guobject_array_addr: exe_base + cfg.guobject_array_rva as usize,
            fname_pool_addr: exe_base + cfg.fname_pool_rva as usize,
            fname_pool_init_addr: exe_base + cfg.fname_pool_init_rva as usize,
            target_name: cfg.target_name.to_owned(),
        }
    }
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
    if init_addr != 0 && mem.read_u8(init_addr)? == 0 {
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
                "ScriptStruct" | "UserDefinedStruct" | "Struct" => {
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

/// Serialize `DumpedSdk` to compact, deterministic JSON (parsed in <20 ms by `asatool` & `ark-sdk-gen`).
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

/// Resolve the output JSON path for a target config.
/// Priority: explicit override -> `ASA_DUMP_SDK_OUT` env var -> `ASATOOL_INDEX_DIR` ->
/// `asa-render/target/asatool-index/<default_output_filename>` in the checkout this crate was built from
/// (or `target/asatool-index/` under the cwd when that checkout is absent).
pub fn resolve_output_path(cfg: &TargetDumpConfig, override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Ok(p) = std::env::var("ASA_DUMP_SDK_OUT") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(dir) = std::env::var("ASATOOL_INDEX_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir).join(cfg.default_output_filename);
        }
    }
    // A payload built on another machine (e.g. a compute worker) runs in the game process
    // where the build checkout does not exist; fall back to `target/` under the cwd.
    let build_target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let target = if build_target.is_dir() {
        build_target
    } else {
        PathBuf::from("target")
    };
    target
        .join("asatool-index")
        .join(cfg.default_output_filename)
}

/// Atomically write a `DumpedSdk` JSON file via temp-file + rename.
pub fn write_atomic_sdk(sdk: &DumpedSdk, out_path: &Path) -> Result<u64, String> {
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

/// Summary of a completed SDK dump.
#[derive(Debug, Clone)]
pub struct DumpSummary {
    pub out_path: PathBuf,
    pub bytes: u64,
    pub types: usize,
    pub fields: usize,
    pub ufuncs: usize,
    pub live_objects: u64,
    pub elapsed_ms: f64,
}

/// Read `(exe_base, exe_size, exe_timestamp)` of the current host executable from its PE32+ header.
#[cfg(windows)]
pub fn detect_current_exe_pe() -> Option<(usize, u32, u32)> {
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    if base == 0 {
        return None;
    }
    let reader = Win32SafeReader::current_process();
    if reader.read_u16(base)? != 0x5A4D {
        return None;
    }
    let e_lfanew = reader.read_u32(base + 0x3C)? as usize;
    if e_lfanew > 0x4000 {
        return None;
    }
    if reader.read_u32(base + e_lfanew)? != 0x0000_4550 {
        return None;
    }
    let timestamp = reader.read_u32(base + e_lfanew + 8)?;
    let size_of_image = reader.read_u32(base + e_lfanew + 24 + 56)?;
    Some((base, size_of_image, timestamp))
}

#[cfg(not(windows))]
pub fn detect_current_exe_pe() -> Option<(usize, u32, u32)> {
    None
}

/// Synchronously walk `GUObjectArray` and write `sdk-<target>.json` atomically.
pub fn dump_now(
    exe_base: usize,
    exe_size: u32,
    exe_timestamp: u32,
    config: TargetDumpConfig,
    output_path: Option<&Path>,
) -> Result<DumpSummary, String> {
    let t0 = std::time::Instant::now();
    let reader = Win32SafeReader::current_process();
    let walk_cfg = WalkConfig::from_target(exe_base, exe_size, exe_timestamp, config);
    let sdk = walk_sdk(&reader, &walk_cfg)?;
    let out_path = resolve_output_path(&config, output_path);
    let bytes = write_atomic_sdk(&sdk, &out_path)?;
    let fields: usize = sdk.types.iter().map(|t| t.fields.len()).sum();
    let ufuncs: usize = sdk.types.iter().map(|t| t.funcs.len()).sum();
    Ok(DumpSummary {
        out_path,
        bytes,
        types: sdk.types.len(),
        fields,
        ufuncs,
        live_objects: sdk.live_objects,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

struct WatcherState {
    config: TargetDumpConfig,
    output_path: Option<PathBuf>,
}

static DUMP_DONE: AtomicBool = AtomicBool::new(false);
static DUMP_STOP: AtomicBool = AtomicBool::new(false);
static WATCH_EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static WATCH_EXE_SIZE: AtomicUsize = AtomicUsize::new(0);
static WATCH_EXE_TS: AtomicUsize = AtomicUsize::new(0);
static WATCH_STATE: Mutex<Option<WatcherState>> = Mutex::new(None);

fn run_live_dump_once(
    exe_base: usize,
    exe_size: u32,
    exe_timestamp: u32,
    config: TargetDumpConfig,
    output_path: Option<&Path>,
    logger: Option<fn(&str)>,
) -> Result<DumpSummary, String> {
    if DUMP_DONE.swap(true, Ordering::AcqRel) {
        return Err("already dumped".into());
    }
    match dump_now(exe_base, exe_size, exe_timestamp, config, output_path) {
        Ok(summary) => {
            if let Some(log) = logger {
                log(&format!(
                    "sdk_dump[{}]: wrote {} types ({} fields, {} ufuncs, {:.2} MB) to {} in {:.1} ms",
                    config.target_name,
                    summary.types,
                    summary.fields,
                    summary.ufuncs,
                    summary.bytes as f64 / (1024.0 * 1024.0),
                    summary.out_path.display(),
                    summary.elapsed_ms
                ));
            }
            Ok(summary)
        }
        Err(e) => {
            DUMP_DONE.store(false, Ordering::Release);
            Err(e)
        }
    }
}

/// Spawn opt-in watcher thread waiting until `readiness_ptr` + `GUObjectArray` stabilize, then dump once.
pub fn install_watcher(
    exe_base: usize,
    exe_size: u32,
    exe_timestamp: u32,
    config: TargetDumpConfig,
    output_path: Option<PathBuf>,
    logger: Option<fn(&str)>,
) {
    WATCH_EXE_BASE.store(exe_base, Ordering::Release);
    WATCH_EXE_SIZE.store(exe_size as usize, Ordering::Release);
    WATCH_EXE_TS.store(exe_timestamp as usize, Ordering::Release);
    DUMP_DONE.store(false, Ordering::Release);
    DUMP_STOP.store(false, Ordering::Release);
    if let Ok(mut guard) = WATCH_STATE.lock() {
        *guard = Some(WatcherState {
            config,
            output_path: output_path.clone(),
        });
    }

    if let Some(log) = logger {
        log(&format!(
            "sdk_dump[{}]: ASA_DUMP_SDK=1 enabled; waiting for readiness ptr (0x{:X}) + GUObjectArray (0x{:X})",
            config.target_name, config.readiness_ptr_rva, config.guobject_array_rva
        ));
    }

    let _ = std::thread::Builder::new()
        .name(format!("asa-sdk-dump-{}", config.target_name))
        .spawn(move || {
            let reader = Win32SafeReader::current_process();
            let ready_addr = exe_base + config.readiness_ptr_rva as usize;
            let num_elems_addr = exe_base + config.guobject_array_rva as usize + 0x08;
            let mut stable_ticks = 0u32;
            let mut last_elems = 0i32;

            while !DUMP_STOP.load(Ordering::Acquire) && !DUMP_DONE.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(1000));
                if DUMP_STOP.load(Ordering::Acquire) {
                    break;
                }
                let ready_ptr = reader.read_usize(ready_addr).unwrap_or(0);
                let elems = reader.read_i32(num_elems_addr).unwrap_or(0);
                if is_plausible_ptr(ready_ptr) && elems >= 10_000 {
                    if (elems - last_elems).abs() < 256 {
                        stable_ticks += 1;
                    } else {
                        stable_ticks = 0;
                    }
                    last_elems = elems;
                    if stable_ticks >= 2 {
                        if let Err(e) = run_live_dump_once(
                            exe_base,
                            exe_size,
                            exe_timestamp,
                            config,
                            output_path.as_deref(),
                            logger,
                        ) {
                            if let Some(log) = logger {
                                log(&format!("sdk_dump[{}]: deferred error: {e}", config.target_name));
                            }
                        }
                        break;
                    }
                }
            }
        });
}

/// One-line entry point for `asa-client-prof` (or any DLL): if `ASA_DUMP_SDK=1` is set and the
/// current process PE identity matches `config`, starts the background reflection dumper watcher.
/// Returns `true` if the watcher was armed, `false` if unset or build mismatched (zero overhead).
pub fn dump_if_requested(config: TargetDumpConfig) -> bool {
    if std::env::var("ASA_DUMP_SDK").ok().as_deref() != Some("1") {
        return false;
    }
    let Some((exe_base, exe_size, exe_timestamp)) = detect_current_exe_pe() else {
        return false;
    };
    if exe_timestamp != config.expected_timestamp || exe_size != config.expected_image_size {
        return false;
    }
    install_watcher(exe_base, exe_size, exe_timestamp, config, None, None);
    true
}

/// Stop the watcher thread and flush a final dump if not yet written.
pub fn shutdown_watcher(logger: Option<fn(&str)>) {
    DUMP_STOP.store(true, Ordering::Release);
    let base = WATCH_EXE_BASE.load(Ordering::Acquire);
    if base != 0 && !DUMP_DONE.load(Ordering::Acquire) {
        let size = WATCH_EXE_SIZE.load(Ordering::Acquire) as u32;
        let ts = WATCH_EXE_TS.load(Ordering::Acquire) as u32;
        let state = WATCH_STATE.lock().ok().and_then(|g| {
            g.as_ref().map(|s| (s.config, s.output_path.clone()))
        });
        if let Some((config, out_path)) = state {
            let _ = run_live_dump_once(base, size, ts, config, out_path.as_deref(), logger);
        }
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
    fn target_configs_hold_verified_server_and_client_identities() {
        assert_eq!(SERVER_98_28_CONFIG.target_name, "server");
        assert_eq!(SERVER_98_28_CONFIG.expected_timestamp, 0x374B_DDC8);
        assert_eq!(SERVER_98_28_CONFIG.guobject_array_rva, 0x0C2E_CD80);
        assert_eq!(SERVER_98_28_CONFIG.fname_pool_rva, 0x0C21_6000);
        assert_eq!(SERVER_98_28_CONFIG.fname_pool_init_rva, 0x0C21_5DD9);
        assert_eq!(SERVER_98_28_CONFIG.default_output_filename, "sdk-server.json");

        assert_eq!(CLIENT_98_15_CONFIG.target_name, "client");
        assert_eq!(CLIENT_98_15_CONFIG.expected_timestamp, 0x8B49_AECB);
        assert_eq!(CLIENT_98_15_CONFIG.expected_image_size, 0x0EE8_1000);
        assert_eq!(CLIENT_98_15_CONFIG.guobject_array_rva, 0x0DA3_F740);
        assert_eq!(CLIENT_98_15_CONFIG.fname_pool_rva, 0x0DE0_01C0);
        assert_eq!(CLIENT_98_15_CONFIG.fname_pool_init_rva, 0x0DDD_B92D);
        assert_eq!(CLIENT_98_15_CONFIG.readiness_ptr_rva, 0x0DEF_5260);
        assert_eq!(CLIENT_98_15_CONFIG.default_output_filename, "sdk-client.json");
    }

    #[test]
    fn walks_synthetic_ue583_reflection_layout_end_to_end_for_client_and_server() {
        for (target_name, ts, size) in [
            ("server", SERVER_98_28_CONFIG.expected_timestamp, SERVER_98_28_CONFIG.expected_image_size),
            ("client", CLIENT_98_15_CONFIG.expected_timestamp, CLIENT_98_15_CONFIG.expected_image_size),
        ] {
            let base = 0x0001_4000_0000usize;
            let mut mem = MockMem::new(base, 0x0030_0000);

            let fname_init = base + 0x1000;
            let fname_pool = base + 0x2000;
            let fname_block0 = base + 0x10000;
            let guobj_array = base + 0x20000;
            let chunks_tbl = base + 0x21000;
            let chunk0 = base + 0x30000;
            let heap = base + 0x1C0000;

            mem.w_u8(fname_init, 1);
            mem.w_usize(fname_pool + offsets::FNAME_POOL_BLOCKS, fname_block0);

            let mut fname_cursor = 2usize;
            let mut intern = |m: &mut MockMem, s: &str| -> u32 {
                let comp_idx = (fname_cursor / 2) as u32;
                let hdr = ((s.len() as u16) << 6) | 0;
                m.w_u16(fname_block0 + fname_cursor, hdr);
                m.w_bytes(fname_block0 + fname_cursor + 2, s.as_bytes());
                let adv = (2 + s.len() + 1) & !1;
                fname_cursor += adv;
                comp_idx
            };

            let n_class = intern(&mut mem, "Class");
            let n_struct = intern(&mut mem, "ScriptStruct");
            let n_function = intern(&mut mem, "Function");
            let n_actor = intern(&mut mem, "Actor");
            let n_mesh_comp = intern(&mut mem, "StaticMeshComponent");
            let n_fvector = intern(&mut mem, "Vector");
            let n_static_mesh = intern(&mut mem, "StaticMesh");
            let n_hidden = intern(&mut mem, "bHiddenInGame");
            let n_loc = intern(&mut mem, "RelativeLocation");
            let n_obj_prop = intern(&mut mem, "ObjectProperty");
            let n_bool_prop = intern(&mut mem, "BoolProperty");
            let n_struct_prop = intern(&mut mem, "StructProperty");
            let n_get_loc = intern(&mut mem, "K2_GetComponentLocation");

            let cls_class = heap + 0x0000;
            let cls_script_struct = heap + 0x0200;
            let cls_function = heap + 0x0400;
            let obj_actor = heap + 0x0600;
            let obj_mesh_comp = heap + 0x0800;
            let obj_fvector = heap + 0x0A00;
            let obj_fn_get_loc = heap + 0x0C00;
            let obj_static_mesh_cls = heap + 0x0E00;

            let fcls_obj = heap + 0x1000;
            let fcls_bool = heap + 0x1100;
            let fcls_struct = heap + 0x1200;

            let prop_sm = heap + 0x2000;
            let prop_hidden = heap + 0x2100;
            let prop_loc = heap + 0x2200;

            mem.w_usize(cls_class + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
            mem.w_u32(cls_class + offsets::UOBJECT_NAME_PRIVATE, n_class);

            mem.w_usize(cls_script_struct + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
            mem.w_u32(cls_script_struct + offsets::UOBJECT_NAME_PRIVATE, n_struct);

            mem.w_usize(cls_function + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
            mem.w_u32(cls_function + offsets::UOBJECT_NAME_PRIVATE, n_function);

            mem.w_usize(obj_static_mesh_cls + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
            mem.w_u32(obj_static_mesh_cls + offsets::UOBJECT_NAME_PRIVATE, n_static_mesh);

            for (addr, nm) in [
                (fcls_obj, n_obj_prop),
                (fcls_bool, n_bool_prop),
                (fcls_struct, n_struct_prop),
            ] {
                mem.w_u32(addr + offsets::FFIELD_CLASS_NAME, nm);
                mem.w_u64(addr + offsets::FFIELD_CLASS_CAST_FLAGS, offsets::CASTCLASS_FPROPERTY | 1);
            }

            mem.w_usize(obj_fvector + offsets::UOBJECT_CLASS_PRIVATE, cls_script_struct);
            mem.w_u32(obj_fvector + offsets::UOBJECT_NAME_PRIVATE, n_fvector);
            mem.w_i32(obj_fvector + offsets::USTRUCT_PROPERTIES_SIZE, 24);
            mem.w_u16(obj_fvector + offsets::USTRUCT_MIN_ALIGNMENT, 8);

            mem.w_usize(obj_fn_get_loc + offsets::UOBJECT_CLASS_PRIVATE, cls_function);
            mem.w_u32(obj_fn_get_loc + offsets::UOBJECT_NAME_PRIVATE, n_get_loc);
            mem.w_u32(obj_fn_get_loc + offsets::UFUNCTION_FLAGS, 0x0400_0401);
            mem.w_u16(obj_fn_get_loc + offsets::UFUNCTION_PARMS_SIZE, 24);
            mem.w_usize(obj_fn_get_loc + offsets::UFUNCTION_FUNC, base + 0x02CF_2FF0);

            mem.w_usize(obj_actor + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
            mem.w_u32(obj_actor + offsets::UOBJECT_NAME_PRIVATE, n_actor);
            mem.w_i32(obj_actor + offsets::USTRUCT_PROPERTIES_SIZE, 0x480);
            mem.w_u16(obj_actor + offsets::USTRUCT_MIN_ALIGNMENT, 8);
            mem.w_usize(obj_actor + offsets::USTRUCT_CHILD_PROPERTIES, prop_loc);
            mem.w_usize(obj_actor + offsets::USTRUCT_CHILDREN, obj_fn_get_loc);

            mem.w_usize(prop_loc + offsets::FFIELD_CLASS_PRIVATE, fcls_struct);
            mem.w_u32(prop_loc + offsets::FFIELD_NAME_PRIVATE, n_loc);
            mem.w_i32(prop_loc + offsets::FPROPERTY_ARRAY_DIM, 1);
            mem.w_i32(prop_loc + offsets::FPROPERTY_ELEMENT_SIZE, 24);
            mem.w_i32(prop_loc + offsets::FPROPERTY_OFFSET_INTERNAL, 0x180);
            mem.w_usize(prop_loc + offsets::FSTRUCT_PROP_STRUCT, obj_fvector);

            mem.w_usize(obj_mesh_comp + offsets::UOBJECT_CLASS_PRIVATE, cls_class);
            mem.w_u32(obj_mesh_comp + offsets::UOBJECT_NAME_PRIVATE, n_mesh_comp);
            mem.w_usize(obj_mesh_comp + offsets::USTRUCT_SUPER_STRUCT, obj_actor);
            mem.w_i32(obj_mesh_comp + offsets::USTRUCT_PROPERTIES_SIZE, 0x800);
            mem.w_u16(obj_mesh_comp + offsets::USTRUCT_MIN_ALIGNMENT, 16);
            mem.w_u32(obj_mesh_comp + offsets::UCLASS_CLASS_FLAGS, 0x0010_0000);
            mem.w_usize(obj_mesh_comp + offsets::USTRUCT_CHILD_PROPERTIES, prop_sm);

            mem.w_usize(prop_sm + offsets::FFIELD_CLASS_PRIVATE, fcls_obj);
            mem.w_usize(prop_sm + offsets::FFIELD_NEXT, prop_hidden);
            mem.w_u32(prop_sm + offsets::FFIELD_NAME_PRIVATE, n_static_mesh);
            mem.w_i32(prop_sm + offsets::FPROPERTY_ARRAY_DIM, 1);
            mem.w_i32(prop_sm + offsets::FPROPERTY_ELEMENT_SIZE, 8);
            mem.w_i32(prop_sm + offsets::FPROPERTY_OFFSET_INTERNAL, 0x728);
            mem.w_usize(prop_sm + offsets::FOBJECT_PROP_CLASS, obj_static_mesh_cls);

            mem.w_usize(prop_hidden + offsets::FFIELD_CLASS_PRIVATE, fcls_bool);
            mem.w_u32(prop_hidden + offsets::FFIELD_NAME_PRIVATE, n_hidden);
            mem.w_i32(prop_hidden + offsets::FPROPERTY_ARRAY_DIM, 1);
            mem.w_i32(prop_hidden + offsets::FPROPERTY_ELEMENT_SIZE, 1);
            mem.w_i32(prop_hidden + offsets::FPROPERTY_OFFSET_INTERNAL, 0x1E5);
            mem.w_u8(prop_hidden + offsets::FBOOL_PROP_BYTE_OFFSET, 0);
            mem.w_u8(prop_hidden + offsets::FBOOL_PROP_FIELD_MASK, 0x08);

            let objs = [obj_actor, obj_mesh_comp, obj_fvector, obj_fn_get_loc];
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
                exe_size: size,
                exe_timestamp: ts,
                guobject_array_addr: guobj_array,
                fname_pool_addr: fname_pool,
                fname_pool_init_addr: fname_init,
                target_name: target_name.into(),
            };

            let sdk = walk_sdk(&mem, &cfg).expect("walk_sdk");
            assert_eq!(sdk.target, target_name);
            assert_eq!(sdk.live_objects, 4);
            assert_eq!(sdk.types.len(), 3);

            let smc = sdk.types.iter().find(|t| t.name == "StaticMeshComponent").unwrap();
            assert_eq!(smc.super_name, "Actor");
            assert_eq!(smc.fields.len(), 2);
            assert_eq!(smc.fields[0].name, "bHiddenInGame");
            assert_eq!(smc.fields[0].offset, 0x1E5);
            assert_eq!(smc.fields[0].bool_mask, 0x0008);
            assert_eq!(smc.fields[1].name, "StaticMesh");
            assert_eq!(smc.fields[1].offset, 0x728);
            assert_eq!(smc.fields[1].sub_type, "StaticMesh");

            let mut json_bytes = Vec::new();
            write_sdk_json(&sdk, &mut json_bytes).expect("write json");
            let json_str = String::from_utf8(json_bytes).unwrap();
            assert!(json_str.contains(&format!("\"target\": \"{target_name}\"")));
            assert!(json_str.contains("\"name\":\"StaticMeshComponent\""));
            assert!(json_str.contains("\"rva\":\"0x02CF2FF0\""));
        }
    }

    #[test]
    fn dump_if_requested_returns_false_when_env_unset() {
        // Test environment does not set ASA_DUMP_SDK=1, so this must be a zero-cost no-op.
        if std::env::var("ASA_DUMP_SDK").ok().as_deref() != Some("1") {
            assert!(!dump_if_requested(CLIENT_98_15_CONFIG));
            assert!(!dump_if_requested(SERVER_98_28_CONFIG));
        }
    }
}
