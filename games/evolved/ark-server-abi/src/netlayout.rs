//! Net layouts as a running server holds them, for module 3 of the native server: every class net
//! cache the connections built (`UNetConnection::NetCache`, `FClassNetCache`), every rep layout the
//! net driver built (`UNetDriver::RepLayoutMap`: parents and commands, for classes and RPC
//! functions) and every NetGUID it assigned (`FNetGUIDCache::ObjectLookup`), written in the form
//! `ark_contracts::net_layout` defines for `arknet`. Layouts from ShooterGameServer.pdb; a rep
//! layout whose `Owner` is not its map key counts as a mismatch and is not written.
use crate::defaults::{ok, rd, Dumper, ENUM_NAMES, PROP_REF};
use crate::offsets::{OBJ_CLASS, STRUCT_PROP_STRUCT};
use ark_contracts::net_layout::{class_line, cmd_line, field_line, guid_line, layout_line, parent_line, ClassCache, Cmd, Field, Guid, Layout, Parent};

/// `UNetDriver::ClientConnections` (`TArray<UNetConnection*>`).
pub const DRIVER_CLIENTS: usize = 0x80;
/// `UNetDriver::GuidCache` (`TSharedPtr<FNetGUIDCache>`; `ObjectLookup` is its first member).
pub const DRIVER_GUID_CACHE: usize = 0xf0;
/// `UNetDriver::RepLayoutMap` (`TMap<TWeakObjectPtr<UObject>, TSharedPtr<FRepLayout>>`).
pub const DRIVER_REP_LAYOUT_MAP: usize = 0x2b0;
/// `UNetConnection::NetCache` (`TSharedPtr<FClassNetCacheMgr>`; `ClassFieldIndices` is its first member).
pub const CONNECTION_NET_CACHE: usize = 0x70;

/// `TSet` element strides: `TPair<K, V>` then `HashNextId` and `HashIndex`, as the server indexes
/// them (`UNetDriver::GetFunctionRepLayout` `shl 5`, `FClassNetCacheMgr::GetClassNetCache` `*24`,
/// `FNetGUIDCache::GetObjectFromNetGUID` `imul 3Ch`).
const REP_LAYOUT_ELEMENT: usize = 32;
const CLASS_CACHE_ELEMENT: usize = 24;
/// `TPair<FNetworkGUID, FNetGuidCacheObject>`: the value is only 4-aligned, so it starts at +4
/// (`Object` weak pointer at +4, `OuterGUID` at +12).
const GUID_ELEMENT: usize = 60;
const GUID_OBJECT: usize = 4;
const GUID_OUTER: usize = 12;

/// The allocated elements of a `TSet`/`TMap` at `set`: `Elements` (`TSparseArray`: data at +0, count at
/// +8) and its `AllocationFlags` (`TBitArray`: 4 inline words at +0x10, secondary words at +0x20,
/// `NumBits` at +0x28).
///
/// # Safety
/// `set` is a live `TSet` whose elements are `stride` bytes.
pub unsafe fn set_elements(set: usize, stride: usize) -> Vec<usize> {
    let data: usize = unsafe { rd(set) };
    let num: i32 = unsafe { rd(set + 8) };
    let bits: i32 = unsafe { rd(set + 0x28) };
    let secondary: usize = unsafe { rd(set + 0x20) };
    let words = if ok(secondary) { secondary } else { set + 0x10 };
    if !ok(data) || !(0..1 << 24).contains(&num) {
        return Vec::new();
    }
    (0..num.min(bits).max(0) as usize)
        .filter(|&i| unsafe { rd::<u32>(words + (i >> 5) * 4) } >> (i & 31) & 1 != 0)
        .map(|i| data + i * stride)
        .collect()
}

/// What the dump wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Written {
    pub text: String,
    pub guids: usize,
    pub classes: usize,
    pub layouts: usize,
    pub cmds: usize,
    pub mismatched: usize,
}

/// The dump for net driver `driver`; `weak` resolves a `TWeakObjectPtr` (index, serial) to its object or 0.
///
/// # Safety
/// `driver` is the live `UNetDriver`, on the game thread.
pub unsafe fn dump(d: &Dumper, driver: usize, weak: &dyn Fn(i32, i32) -> usize) -> Written {
    let mut w = Written::default();
    let at_weak = |a: usize| weak(unsafe { rd(a) }, unsafe { rd(a + 4) });
    let path_or_dash = |o: usize| if ok(o) { unsafe { d.path(o) } } else { "-".into() };
    let guid_cache: usize = unsafe { rd(driver + DRIVER_GUID_CACHE) };
    if ok(guid_cache) {
        for e in unsafe { set_elements(guid_cache, GUID_ELEMENT) } {
            let obj = at_weak(e + GUID_OBJECT);
            let class = if ok(obj) { unsafe { rd::<usize>(obj + OBJ_CLASS) } } else { 0 };
            let g = Guid { guid: unsafe { rd(e) }, outer: unsafe { rd(e + GUID_OUTER) }, path: path_or_dash(obj), class: path_or_dash(class) };
            w.text.push_str(&guid_line(&g));
            w.guids += 1;
        }
    }
    let conns: usize = unsafe { rd(driver + DRIVER_CLIENTS) };
    let n_conns: i32 = unsafe { rd(driver + DRIVER_CLIENTS + 8) };
    let mut seen = std::collections::HashSet::new();
    for i in 0..n_conns.clamp(0, 64) as usize {
        let conn: usize = unsafe { rd(conns + i * 8) };
        let mgr: usize = if ok(conn) { unsafe { rd(conn + CONNECTION_NET_CACHE) } } else { 0 };
        if !ok(mgr) {
            continue;
        }
        for e in unsafe { set_elements(mgr, CLASS_CACHE_ELEMENT) } {
            let cache: usize = unsafe { rd(e + 8) };
            let class = at_weak(e);
            if !ok(cache) || !ok(class) || !seen.insert(class) {
                continue;
            }
            let sup: usize = unsafe { rd(cache + 8) };
            let super_class = if ok(sup) { path_or_dash(at_weak(sup + 0x10)) } else { "-".into() };
            let (fields, n_fields): (usize, i32) = unsafe { (rd(cache + 0x18), rd(cache + 0x20)) };
            let mut c = ClassCache { class: path_or_dash(class), fields_base: unsafe { rd(cache) }, field_count: n_fields, super_class, fields: Vec::new() };
            for f in 0..n_fields.clamp(0, 4096) as usize {
                let field: usize = unsafe { rd(fields + f * 16) };
                let kind = if ok(field) { unsafe { d.name_of(rd(field + OBJ_CLASS)) } } else { String::new() };
                c.fields.push(Field { index: unsafe { rd(fields + f * 16 + 8) }, rpc: kind == "Function", name: unsafe { d.name_of(field) } });
            }
            w.text.push_str(&class_line(&c));
            c.fields.iter().for_each(|f| w.text.push_str(&field_line(f)));
            w.classes += 1;
        }
    }
    for e in unsafe { set_elements(driver + DRIVER_REP_LAYOUT_MAP, REP_LAYOUT_ELEMENT) } {
        let owner = at_weak(e);
        let layout: usize = unsafe { rd(e + 8) };
        if !ok(owner) || !ok(layout) || unsafe { rd::<usize>(layout + 0x50) } != owner {
            w.mismatched += 1;
            continue;
        }
        let function = unsafe { d.name_of(rd(owner + OBJ_CLASS)) } == "Function";
        let mut l = Layout { owner: path_or_dash(owner), function, parents: Vec::new(), cmds: Vec::new() };
        let (parents, n_parents): (usize, i32) = unsafe { (rd(layout), rd(layout + 8)) };
        for p in 0..n_parents.clamp(0, 1 << 16) as usize {
            let a = parents + p * 32;
            l.parents.push(Parent {
                property: unsafe { d.name_of(rd(a)) },
                array_index: unsafe { rd(a + 8) },
                cmd_start: unsafe { rd(a + 0xc) },
                cmd_end: unsafe { rd(a + 0xe) },
                role_swap: unsafe { rd(a + 0x10) },
                condition: unsafe { rd(a + 0x14) },
                flags: unsafe { rd(a + 0x18) },
            });
        }
        let (cmds, n_cmds): (usize, i32) = unsafe { (rd(layout + 0x10), rd(layout + 0x18)) };
        for c in 0..n_cmds.clamp(0, 1 << 16) as usize {
            let a = cmds + c * 24;
            let prop: usize = unsafe { rd(a) };
            let property_class = if ok(prop) { unsafe { d.name_of(rd(prop + OBJ_CLASS)) } } else { "-".into() };
            let detail = unsafe { detail(d, prop, &property_class) };
            l.cmds.push(Cmd {
                kind: unsafe { rd(a + 8) },
                end_cmd: unsafe { rd(a + 0xa) },
                element_size: unsafe { rd(a + 0xc) },
                offset: unsafe { rd(a + 0x10) },
                relative_handle: unsafe { rd(a + 0x14) },
                parent: unsafe { rd(a + 0x16) },
                property_class,
                detail,
            });
        }
        w.text.push_str(&layout_line(&l));
        l.parents.iter().for_each(|p| w.text.push_str(&parent_line(p)));
        l.cmds.iter().for_each(|c| w.text.push_str(&cmd_line(c)));
        w.layouts += 1;
        w.cmds += l.cmds.len();
    }
    w
}

/// A command's detail: an enum byte's name count, a struct's name, else `-`.
unsafe fn detail(d: &Dumper, prop: usize, class: &str) -> String {
    if !ok(prop) {
        return "-".into();
    }
    match class {
        "ByteProperty" => {
            let e: usize = unsafe { rd(prop + PROP_REF) };
            if ok(e) { unsafe { rd::<i32>(e + ENUM_NAMES + 8) }.to_string() } else { "-".into() }
        }
        "StructProperty" => {
            let s: usize = unsafe { rd(prop + STRUCT_PROP_STRUCT) };
            if ok(s) { unsafe { d.name_of(s) } } else { "-".into() }
        }
        _ => "-".into(),
    }
}

/// The dump for the game world's net driver.
///
/// # Safety
/// Only in the server exe, on the game thread.
#[cfg(target_os = "linux")]
pub unsafe fn dump_server() -> Result<Written, String> {
    use crate::offsets::{GUOBJECT_CHUNKS, GUOBJECT_NUM, WORLD_NET_DRIVER};
    use crate::prefetch::object_item;
    let world = crate::world::game_world();
    if !ok(world) {
        return Err("no game world".into());
    }
    let driver: usize = unsafe { rd(world + WORLD_NET_DRIVER) };
    if !ok(driver) {
        return Err("no net driver".into());
    }
    let (chunks, num): (usize, i32) = unsafe { (rd(GUOBJECT_CHUNKS), rd(GUOBJECT_NUM)) };
    let weak = |index: i32, serial: i32| {
        let item = unsafe { object_item(chunks, num, index) };
        if item == 0 || serial == 0 || unsafe { rd::<i32>(item + 8) } != serial {
            return 0;
        }
        unsafe { rd::<usize>(item) }
    };
    let d = Dumper { names: &crate::reflect::name };
    Ok(unsafe { dump(&d, driver, &weak) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::offsets::{OBJ_NAME, OBJ_OUTER};

    const NAMES: &[&str] = &["None", "Class", "Function", "BoolProperty", "ByteProperty", "/Script/Engine", "Actor", "bHidden", "ServerMove", "Role", "EKind", "Package"];

    fn n(s: &str) -> i32 {
        NAMES.iter().position(|x| *x == s).unwrap() as i32
    }

    /// Fake engine memory: blocks that stay put.
    #[derive(Default)]
    struct Heap(Vec<Vec<u64>>);
    impl Heap {
        fn alloc(&mut self, bytes: usize) -> usize {
            self.0.push(vec![0; bytes.div_ceil(8) + 1]);
            self.0.last().unwrap().as_ptr().addr()
        }
        fn obj(&mut self, name: &str, outer: usize, class: usize) -> usize {
            let o = self.alloc(0x80);
            put(o + OBJ_NAME, n(name));
            put(o + OBJ_OUTER, outer);
            put(o + OBJ_CLASS, class);
            o
        }
        /// A `TSet` with every element allocated.
        fn set(&mut self, at: usize, elements: &[Vec<(usize, u64)>], stride: usize) {
            let data = self.alloc(stride * elements.len());
            for (i, e) in elements.iter().enumerate() {
                for &(off, v) in e {
                    put(data + i * stride + off, v);
                }
            }
            put(at, data);
            put(at + 8, elements.len() as i32);
            put(at + 0x10, (1u32 << elements.len()) - 1);
            put(at + 0x28, elements.len() as i32);
        }
    }

    fn put<T: Copy>(at: usize, v: T) {
        unsafe { std::ptr::with_exposed_provenance_mut::<T>(at).write_unaligned(v) }
    }

    #[test]
    fn class_caches_rep_layouts_and_guids_are_written_and_a_wrong_owner_is_refused() {
        let mut h = Heap::default();
        let (class_k, function_k, bool_k, byte_k, package_k) = (h.obj("Class", 0, 0), h.obj("Function", 0, 0), h.obj("BoolProperty", 0, 0), h.obj("ByteProperty", 0, 0), h.obj("Package", 0, 0));
        let script = h.obj("/Script/Engine", 0, package_k);
        let actor = h.obj("Actor", script, class_k);
        let server_move = h.obj("ServerMove", actor, function_k);
        let hidden = h.obj("bHidden", actor, bool_k);
        let role = h.obj("Role", actor, byte_k);
        let ekind = h.obj("EKind", script, 0);
        put(ekind + ENUM_NAMES + 8, 3i32);
        put(role + PROP_REF, ekind);
        // Weak pointers: index 1 -> Actor, 2 -> ServerMove (serial 7 for both).
        let objects = [0, actor, server_move];
        let weak = |i: i32, serial: i32| if serial == 7 { objects.get(i as usize).copied().unwrap_or(0) } else { 0 };
        let w = |i: u64| i | 7 << 32;
        let driver = h.alloc(0x400);
        // One connection, one class cache: Actor, fields base 0, bHidden and ServerMove.
        let fields = h.alloc(32);
        put(fields, hidden);
        put(fields + 16, server_move);
        put(fields + 24, 1i32);
        let cache = h.alloc(0x80);
        put(cache + 0x10, w(1));
        put(cache + 0x18, fields);
        put(cache + 0x20, 2i32);
        let mgr = h.alloc(0x50);
        h.set(mgr, &[vec![(0, w(1)), (8, cache as u64)]], CLASS_CACHE_ELEMENT);
        let conn = h.alloc(0x80);
        put(conn + CONNECTION_NET_CACHE, mgr);
        let conns = h.alloc(8);
        put(conns, conn);
        put(driver + DRIVER_CLIENTS, conns);
        put(driver + DRIVER_CLIENTS + 8, 1i32);
        // Rep layouts: Actor's (one parent, two commands), and one whose owner is not its key.
        let layout = h.alloc(0x58);
        let parents = h.alloc(32);
        put(parents, hidden);
        put(parents + 0xe, 2u16);
        put(parents + 0x10, -1i32);
        let cmds = h.alloc(48);
        put(cmds, hidden);
        put(cmds + 8, 3u8);
        put(cmds + 0xa, 1u16);
        put(cmds + 0x14, 1u16);
        put(cmds + 24, role);
        put(cmds + 24 + 8, 6u8);
        put(cmds + 24 + 0xa, 2u16);
        put(layout, parents);
        put(layout + 8, 1i32);
        put(layout + 0x10, cmds);
        put(layout + 0x18, 2i32);
        put(layout + 0x50, actor);
        let stray = h.alloc(0x58);
        put(stray + 0x50, actor);
        h.set(driver + DRIVER_REP_LAYOUT_MAP, &[vec![(0, w(1)), (8, layout as u64)], vec![(0, w(2)), (8, stray as u64)]], REP_LAYOUT_ELEMENT);
        // NetGUIDs 6 -> Actor (outer 0) and 8 -> ServerMove (outer 6), 60-byte elements.
        let guids = h.alloc(0x50);
        let guid = |g: u32, weak: u64, outer: u32| vec![(0, u64::from(g)), (GUID_OBJECT, weak), (GUID_OUTER, u64::from(outer))];
        h.set(guids, &[guid(6, w(1), 0), guid(8, w(2), 6)], GUID_ELEMENT);
        put(driver + DRIVER_GUID_CACHE, guids);
        let names = |i: i32| NAMES.get(usize::try_from(i).ok()?).map(|s| s.to_string());
        let d = Dumper { names: &names };
        let out = unsafe { dump(&d, driver, &weak) };
        assert_eq!((out.guids, out.classes, out.layouts, out.cmds, out.mismatched), (2, 1, 1, 2, 1));
        assert_eq!(
            out.text.lines().collect::<Vec<_>>(),
            [
                "G\t6\t0\t/Script/Engine.Actor\tClass",
                "G\t8\t6\t/Script/Engine.Actor.ServerMove\tFunction",
                "N\t/Script/Engine.Actor\t0\t2\t-",
                "F\t0\tP\tbHidden",
                "F\t1\tR\tServerMove",
                "L\t/Script/Engine.Actor\tclass\t1\t2",
                "P\tbHidden\t0\t0\t2\t-1\t0\t0x0",
                "D\t3\t1\t0\t0\t1\t0\tBoolProperty\t-",
                "D\t6\t2\t0\t0\t0\t0\tByteProperty\t3",
            ]
        );
        let parsed = ark_contracts::net_layout::parse(&out.text).unwrap();
        assert_eq!(parsed.classes[0].max_index(), 2);
    }
}
