// uobject_census.rs — Safe live UE 5.8.3 GUObjectArray + FNamePool UClass census (verified via disassembly).

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use asa_abi::{globals, json_escape};

use crate::win32::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT};

const ITEMS_PER_CHUNK: usize = 65536;
const UOBJECT_ITEM_SIZE: usize = 0x18;

fn is_readable_ptr(ptr: usize, bytes: usize) -> bool {
    if ptr < 0x10000 || (ptr & 0xFFFF_0000_0000_0000) != 0 {
        return false;
    }
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { zeroed() };
    if unsafe {
        VirtualQuery(
            ptr as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    } == 0
    {
        return false;
    }
    if mbi.State != MEM_COMMIT {
        return false;
    }
    let p = mbi.Protect & 0xFF;
    let readable = matches!(p, 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80);
    if !readable {
        return false;
    }
    let end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
    ptr.saturating_add(bytes) <= end
}

/// Resolve an FName ComparisonIndex via UE 5.8.3 FNamePool (0xC216000) verified layout:
///   block_ptr = *(u64*)(FNamePool + 0x10 + (idx >> 16) * 8)
///   entry_ptr = block_ptr + ((idx & 0xFFFF) * 2)
///   header = *(u16*)entry_ptr; is_wide = (header & 1) != 0; len = header >> 6; data = entry_ptr + 2
pub fn resolve_fname(exe_base: usize, comp_idx: u32) -> Option<String> {
    if exe_base == 0 || comp_idx == 0 {
        return None;
    }
    let init_flag = (exe_base + globals::FNAME_POOL_INITIALIZED as usize) as *const u8;
    if !is_readable_ptr(init_flag as usize, 1) || unsafe { *init_flag } == 0 {
        return None;
    }
    let pool = exe_base + globals::FNAME_POOL as usize;
    let block_idx = (comp_idx >> 16) as usize;
    if block_idx >= 8192 {
        return None;
    }
    let block_slot = pool + 0x10 + block_idx * 8;
    if !is_readable_ptr(block_slot, 8) {
        return None;
    }
    let block_ptr = unsafe { *(block_slot as *const usize) };
    if block_ptr == 0 {
        return None;
    }
    let off = ((comp_idx & 0xFFFF) as usize) * 2;
    let entry_ptr = block_ptr.checked_add(off)?;
    if !is_readable_ptr(entry_ptr, 4) {
        return None;
    }
    let header = unsafe { *(entry_ptr as *const u16) };
    let is_wide = (header & 1) != 0;
    let len = ((header >> 6) as usize).min(256);
    if len == 0 {
        return None;
    }
    let data_ptr = entry_ptr + 2;
    let byte_len = if is_wide { len * 2 } else { len };
    if !is_readable_ptr(data_ptr, byte_len) {
        return None;
    }
    if is_wide {
        let slice = unsafe { std::slice::from_raw_parts(data_ptr as *const u16, len) };
        Some(String::from_utf16_lossy(slice))
    } else {
        let slice = unsafe { std::slice::from_raw_parts(data_ptr as *const u8, len) };
        Some(String::from_utf8_lossy(slice).into_owned())
    }
}

pub struct CensusReport {
    pub num_chunks: u32,
    pub max_elements: u32,
    pub live_objects: u64,
    pub null_slots: u64,
    pub uobject_array_bytes: u64,
    pub fname_pool_blocks: u64,
    pub fname_pool_bytes: u64,
    pub total_shallow_bytes: u64,
    pub top_classes: Vec<(String, u64, u32, u64)>, // (name, count, props_size, shallow_bytes)
    pub sample_static_mesh_actors: Vec<String>,
}

/// Measure exact FNamePool (`0xC216000`) allocated block count and committed bytes.
pub fn measure_fname_pool(exe_base: usize) -> (u64, u64) {
    if exe_base == 0 {
        return (0, 0);
    }
    let init_flag = (exe_base + globals::FNAME_POOL_INITIALIZED as usize) as *const u8;
    if !is_readable_ptr(init_flag as usize, 1) || unsafe { *init_flag } == 0 {
        return (0, 0);
    }
    let pool = exe_base + globals::FNAME_POOL as usize;
    let mut blocks = 0u64;
    let mut bytes = 0u64;
    for b in 0..8192usize {
        let slot = pool + 0x10 + b * 8;
        if !is_readable_ptr(slot, 8) {
            break;
        }
        let ptr = unsafe { *(slot as *const usize) };
        if ptr == 0 {
            continue;
        }
        blocks += 1;
        // Each UE5 FNameEntryAllocator block is 65536 * 2 = 131072 bytes (128 KB).
        bytes += 131_072;
    }
    (blocks, bytes)
}

/// Snapshot GUObjectArray (0xC2ECD80) and count every live UObject grouped by its UClass FName + PropertiesSize.
pub fn run_census(exe_base: usize) -> Option<CensusReport> {
    if exe_base == 0 {
        return None;
    }
    let arr = exe_base + globals::GUOBJECT_ARRAY as usize;
    if !is_readable_ptr(arr, 0x20) {
        return None;
    }
    let chunks_ptr = unsafe { *(arr as *const usize) };
    let num_elements = unsafe { *((arr + 0x08) as *const i32) };
    let max_elements = unsafe { *((arr + 0x0C) as *const i32) };
    let num_chunks = unsafe { *((arr + 0x10) as *const i32) };
    let max_chunks = unsafe { *((arr + 0x14) as *const i32) };
    if chunks_ptr == 0
        || num_elements <= 0
        || num_chunks <= 0
        || num_chunks > max_chunks.max(1024)
        || num_chunks > 1024
    {
        return None;
    }
    let num_chunks = num_chunks as usize;
    let total_elems = (num_elements as usize).min(num_chunks * ITEMS_PER_CHUNK);
    if !is_readable_ptr(chunks_ptr, num_chunks * 8) {
        return None;
    }

    let mut live_objects = 0u64;
    let mut null_slots = 0u64;
    let mut by_class_ptr: HashMap<usize, u64> = HashMap::with_capacity(4096);
    let mut sample_sma_objs: Vec<usize> = Vec::new();
    let mut sma_cls_ptr: usize = 0;

    for c in 0..num_chunks {
        let base_idx = c * ITEMS_PER_CHUNK;
        if base_idx >= total_elems {
            break;
        }
        let chunk = unsafe { *((chunks_ptr + c * 8) as *const usize) };
        if chunk == 0 || !is_readable_ptr(chunk, ITEMS_PER_CHUNK * UOBJECT_ITEM_SIZE) {
            continue;
        }
        let limit = (total_elems - base_idx).min(ITEMS_PER_CHUNK);
        for i in 0..limit {
            // Verified via UE 5.8.3 DumpUObjectLimits (0x1618685):
            // FUObjectItem (0x18B) stores UObjectBase* Object at offset +0x08!
            let obj = unsafe { *((chunk + i * UOBJECT_ITEM_SIZE + 0x08) as *const usize) };
            if obj == 0 {
                null_slots += 1;
                continue;
            }
            live_objects += 1;
            // Fast canonical user-mode pointer check + alignment before reading ClassPrivate (+0x10)
            if obj > 0x10000 && obj < 0x0000_7FFF_FFFF_0000 && (obj & 7) == 0 {
                let cls = unsafe { *((obj + 0x10) as *const usize) };
                if cls > 0x10000 && cls < 0x0000_7FFF_FFFF_0000 && (cls & 7) == 0 {
                    let cnt = by_class_ptr.entry(cls).or_insert(0);
                    *cnt += 1;
                    if sma_cls_ptr == 0 && *cnt == 100 && is_readable_ptr(cls, 0x28) {
                        let fidx = unsafe { *((cls + 0x18) as *const u32) };
                        if resolve_fname(exe_base, fidx).as_deref() == Some("StaticMeshActor") {
                            sma_cls_ptr = cls;
                        }
                    }
                    if cls == sma_cls_ptr && sample_sma_objs.len() < 30 && (*cnt % 500 == 1) {
                        sample_sma_objs.push(obj);
                    }
                }
            }
        }
    }

    let mut sample_static_mesh_actors = Vec::new();
    for obj in sample_sma_objs {
        if is_readable_ptr(obj, 0x28) {
            let name_idx = unsafe { *((obj + 0x18) as *const u32) };
            let outer = unsafe { *((obj + 0x20) as *const usize) };
            let name = resolve_fname(exe_base, name_idx).unwrap_or_default();
            let mut chain = name;
            let mut cur = outer;
            for _ in 0..3 {
                if cur > 0x10000 && cur < 0x0000_7FFF_FFFF_0000 && (cur & 7) == 0 && is_readable_ptr(cur, 0x28) {
                    let oname = resolve_fname(exe_base, unsafe { *((cur + 0x18) as *const u32) }).unwrap_or_default();
                    chain = format!("{oname}::{chain}");
                    cur = unsafe { *((cur + 0x20) as *const usize) };
                } else {
                    break;
                }
            }
            sample_static_mesh_actors.push(chain);
        }
    }

    // Resolve each unique UClass* -> NamePrivate (+0x18) & UStruct::PropertiesSize (+0x58)
    let mut by_name: HashMap<String, (u64, u32, u64)> = HashMap::with_capacity(by_class_ptr.len());
    let mut total_shallow_bytes = 0u64;
    for (cls_ptr, cnt) in by_class_ptr {
        let (name, props_sz) = if is_readable_ptr(cls_ptr, 0x60) {
            let fname_idx = unsafe { *((cls_ptr + 0x18) as *const u32) };
            let raw_ps = unsafe { *((cls_ptr + 0x58) as *const i32) };
            let ps = if raw_ps >= 0x28 && raw_ps <= 0x10_0000 {
                raw_ps as u32
            } else {
                0
            };
            (
                resolve_fname(exe_base, fname_idx).unwrap_or_else(|| format!("cls@0x{cls_ptr:X}")),
                ps,
            )
        } else {
            (format!("unreadable@0x{cls_ptr:X}"), 0)
        };
        let shallow = cnt.saturating_mul(props_sz as u64);
        total_shallow_bytes += shallow;
        let e = by_name.entry(name).or_insert((0, props_sz, 0));
        e.0 += cnt;
        if e.1 == 0 {
            e.1 = props_sz;
        }
        e.2 += shallow;
    }

    let mut top_classes: Vec<(String, u64, u32, u64)> = by_name
        .into_iter()
        .map(|(n, (c, ps, sh))| (n, c, ps, sh))
        .collect();
    top_classes.sort_unstable_by(|a, b| b.3.cmp(&a.3).then_with(|| b.1.cmp(&a.1)));
    top_classes.truncate(80);

    let (fname_pool_blocks, fname_pool_bytes) = measure_fname_pool(exe_base);
    let uobject_array_bytes = (num_chunks as u64) * (ITEMS_PER_CHUNK as u64) * (UOBJECT_ITEM_SIZE as u64);

    Some(CensusReport {
        num_chunks: num_chunks as u32,
        max_elements: max_elements.max(0) as u32,
        live_objects,
        null_slots,
        uobject_array_bytes,
        fname_pool_blocks,
        fname_pool_bytes,
        total_shallow_bytes,
        top_classes,
        sample_static_mesh_actors,
    })
}

pub fn format_census_json(c: &CensusReport) -> String {
    let mut s = String::with_capacity(4096);
    s.push_str("  \"uobject_census\": {\n");
    s.push_str(&format!("    \"num_chunks\": {},\n", c.num_chunks));
    s.push_str(&format!("    \"max_elements\": {},\n", c.max_elements));
    s.push_str(&format!("    \"live_objects\": {},\n", c.live_objects));
    s.push_str(&format!("    \"null_slots\": {},\n", c.null_slots));
    s.push_str(&format!("    \"uobject_array_bytes\": {},\n", c.uobject_array_bytes));
    s.push_str(&format!("    \"fname_pool_blocks\": {},\n", c.fname_pool_blocks));
    s.push_str(&format!("    \"fname_pool_bytes\": {},\n", c.fname_pool_bytes));
    s.push_str(&format!("    \"total_shallow_bytes\": {},\n", c.total_shallow_bytes));
    s.push_str("    \"sample_static_mesh_actors\": [\n");
    for (i, nm) in c.sample_static_mesh_actors.iter().enumerate() {
        let comma = if i + 1 < c.sample_static_mesh_actors.len() { "," } else { "" };
        s.push_str(&format!("      \"{}\"{comma}\n", json_escape(nm)));
    }
    s.push_str("    ],\n");
    s.push_str("    \"top_classes\": [\n");
    for (i, (name, cnt, ps, sh)) in c.top_classes.iter().enumerate() {
        let comma = if i + 1 < c.top_classes.len() { "," } else { "" };
        s.push_str(&format!(
            "      {{\"class\": \"{}\", \"count\": {cnt}, \"props_size\": {ps}, \"shallow_bytes\": {sh}}}{comma}\n",
            json_escape(name)
        ));
    }
    s.push_str("    ]\n  }");
    s
}
