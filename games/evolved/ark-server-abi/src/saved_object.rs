//! Loads one thing out of a world save into the running world, the way the game loads each thing at
//! boot (`UWorld::LoadFromFile`), then reads every saved property back from the live objects.
//!
//! ARK's own cryopod path is not used: it runs the serializer in its `SaveData` mode, which leaves
//! out every property marked `SaveGame` only, the inventory's items among them.

/// One value of a saved property, as the record spells it.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Numbers and plain structs, in the game's own bytes.
    Plain(Vec<u8>),
    Bool(bool),
    Text(String),
    Name(String),
    /// Another part of the record by index; negative is nothing.
    Link(i32),
    /// A class or asset, e.g. `BlueprintGeneratedClass /Game/A/B.B_C`.
    Asset(String),
    List(Vec<Value>),
    Fields(Vec<Property>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    pub name: String,
    pub index: usize,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub class: String,
    pub is_item: bool,
    /// Its own name, then the names of what it stands inside.
    pub names: Vec<String>,
    pub location: Option<[f32; 3]>,
    pub properties: Vec<Property>,
}

const MAX_PARTS: usize = 20_000;
const PLAIN_STRUCTS: [&str; 3] = ["Vector", "Rotator", "LinearColor"];

struct Reader<'a> {
    all: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.all.len()).ok_or_else(|| format!("record ends inside a value at byte {}", self.at))?;
        let out = &self.all[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn count(&mut self) -> Result<usize, String> {
        let at = self.at;
        usize::try_from(self.i32()?).ok().filter(|&n| n <= self.all.len()).ok_or_else(|| format!("bad count at byte {at}"))
    }

    fn text(&mut self) -> Result<String, String> {
        let at = self.at;
        let n = self.i32()?;
        if n == 0 {
            return Ok(String::new());
        }
        let bad = || format!("bad text at byte {at}");
        if n > 0 {
            let raw = self.take(n as usize)?;
            let (&0, body) = raw.split_last().ok_or_else(bad)? else { return Err(bad()) };
            return Ok(body.iter().map(|&b| char::from(b)).collect());
        }
        let units: Vec<u16> = self.take(n.checked_neg().ok_or_else(bad)? as usize * 2)?.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let (&0, body) = units.split_last().ok_or_else(bad)? else { return Err(bad()) };
        String::from_utf16(body).map_err(|_| bad())
    }

    fn link(&mut self) -> Result<Value, String> {
        match self.i32()? {
            0 => Ok(Value::Link(self.i32()?)),
            1 => Ok(Value::Asset(self.text()?)),
            k => Err(format!("unknown link kind {k} at byte {}", self.at)),
        }
    }

    fn properties(&mut self) -> Result<Vec<Property>, String> {
        let mut out = Vec::new();
        loop {
            let name = self.text()?;
            if name == "None" {
                return Ok(out);
            }
            let kind = self.text()?;
            let size = self.count()?;
            let index = self.count()?;
            let value = if kind == "BoolProperty" {
                Value::Bool(self.take(1)?[0] != 0)
            } else {
                let sub = if matches!(kind.as_str(), "StructProperty" | "ArrayProperty" | "ByteProperty") { self.text()? } else { String::new() };
                let from = self.at;
                let v = self.value(&kind, &sub, size).map_err(|e| format!("{name}: {e}"))?;
                if self.at != from + size {
                    return Err(format!("{name}: its value is {} bytes, not {size}", self.at - from));
                }
                v
            };
            out.push(Property { name, index, value });
        }
    }

    fn value(&mut self, kind: &str, sub: &str, size: usize) -> Result<Value, String> {
        Ok(match kind {
            "StrProperty" => Value::Text(self.text()?),
            "NameProperty" => Value::Name(self.text()?),
            "ObjectProperty" => self.link()?,
            "StructProperty" if PLAIN_STRUCTS.contains(&sub) => Value::Plain(self.take(size)?.to_vec()),
            "StructProperty" => Value::Fields(self.properties()?),
            "ArrayProperty" => {
                let n = self.count()?;
                if let Some(width) = plain_width(sub) {
                    return Ok(Value::List(self.take(n * width)?.chunks_exact(width).map(|c| Value::Plain(c.to_vec())).collect()));
                }
                (0..n)
                    .map(|_| match sub {
                        "StructProperty" => Ok(Value::Fields(self.properties()?)),
                        "StrProperty" | "NameProperty" | "ObjectProperty" => self.value(sub, "", 0),
                        _ => Err(format!("array of unknown type {sub}")),
                    })
                    .collect::<Result<_, _>>()
                    .map(Value::List)?
            }
            // A named enum value; the game keeps the number, so it could not be read back.
            _ if plain_width(kind) == Some(size) => Value::Plain(self.take(size)?.to_vec()),
            _ => return Err(format!("unknown property type {kind} {sub} of {size} bytes")),
        })
    }
}

fn plain_width(kind: &str) -> Option<usize> {
    Some(match kind {
        "ByteProperty" | "Int8Property" => 1,
        "Int16Property" | "UInt16Property" => 2,
        "IntProperty" | "UInt32Property" | "FloatProperty" => 4,
        "Int64Property" | "UInt64Property" | "DoubleProperty" => 8,
        _ => return None,
    })
}

/// Reads a record: the thing itself first, then its components, then the items they hold.
pub fn parse_record(bytes: &[u8]) -> Result<Vec<Part>, String> {
    let mut r = Reader { all: bytes, at: 0 };
    let n = r.count()?;
    if n == 0 || n > MAX_PARTS {
        return Err(format!("record of {n} parts"));
    }
    let mut parts = Vec::with_capacity(n);
    let mut starts = Vec::with_capacity(n);
    for _ in 0..n {
        r.take(16)?;
        let class = r.text()?;
        let is_item = r.i32()? != 0;
        let names = (0..r.count()?).map(|_| r.text()).collect::<Result<Vec<_>, _>>()?;
        r.take(8)?;
        let location = if r.i32()? != 0 {
            let six = r.take(24)?;
            Some(std::array::from_fn(|i| f32::from_le_bytes(six[i * 4..i * 4 + 4].try_into().unwrap())))
        } else {
            None
        };
        starts.push(u64::from_le_bytes(r.take(8)?.try_into().unwrap()) as usize);
        if names.is_empty() {
            return Err(format!("a {class} without a name"));
        }
        parts.push(Part { class, is_item, names, location, properties: Vec::new() });
    }
    for (part, start) in parts.iter_mut().zip(starts) {
        r.at = start;
        part.properties = r.properties().map_err(|e| format!("{}: {e}", part.names[0]))?;
    }
    Ok(parts)
}

/// Moves the world-clock times at `clocks` by `by` seconds.
pub fn shift_clocks(bytes: &mut [u8], clocks: &[usize], by: f64) -> Result<(), String> {
    for &at in clocks {
        let slot = bytes.get_mut(at..at + 8).ok_or_else(|| format!("no time at byte {at}"))?;
        let was = f64::from_le_bytes(slot.try_into().unwrap());
        slot.copy_from_slice(&(was + by).to_le_bytes());
    }
    Ok(())
}

/// How a property's UE4 type affects `FObjectReader` deserialization.
///
/// World saves are written by `FSaveFileObjectWriter` (`UsingSaveOverride() == true`), where
/// `UWeakObjectProperty::SerializeItem` routes through `operator<<(FArchive&, FWeakObjectPtr&)`
/// and writes an 8-byte `(kind=0, index)` object link. `FObjectReader` inherits
/// `FArchive::UsingSaveOverride() == false`, so `UWeakObjectProperty::SerializeItem` reads only
/// a 4-byte `i32` object index. Leaving 8 bytes in the stream leaves 4 unread bytes before the
/// next `FPropertyTag`, desyncing `FObjectReader` and setting `ArIsError = true` for the rest
/// of the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind<S> {
    Other,
    WeakObject,
    WeakObjectArray,
    Struct(S),
    StructArray(S),
}

fn adapt_properties<S: Copy>(
    r: &mut Reader<'_>,
    owner: S,
    lookup: &mut impl FnMut(S, &str) -> FieldKind<S>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    loop {
        let tag_start = r.at;
        let name = r.text()?;
        if name == "None" {
            out.extend_from_slice(&r.all[tag_start..r.at]);
            return Ok(());
        }
        let kind = r.text()?;
        out.extend_from_slice(&r.all[tag_start..r.at]);
        let size = r.count()?;
        let index = r.i32()?;
        let size_out_pos = out.len();
        out.extend_from_slice(&(size as i32).to_le_bytes());
        out.extend_from_slice(&index.to_le_bytes());
        if kind == "BoolProperty" {
            out.extend_from_slice(r.take(1)?);
            continue;
        }
        let sub = if matches!(kind.as_str(), "StructProperty" | "ArrayProperty" | "ByteProperty") {
            let sub_start = r.at;
            let s = r.text()?;
            out.extend_from_slice(&r.all[sub_start..r.at]);
            s
        } else {
            String::new()
        };
        let val_start_in = r.at;
        let val_start_out = out.len();
        match (kind.as_str(), lookup(owner, &name)) {
            ("ObjectProperty", FieldKind::WeakObject) => {
                if size == 4 {
                    out.extend_from_slice(r.take(4)?);
                } else if size == 8 {
                    let link_kind = r.i32()?;
                    let target = r.i32()?;
                    if link_kind != 0 {
                        return Err(format!("{name}: weak object link has non-index kind {link_kind}"));
                    }
                    out.extend_from_slice(&target.to_le_bytes());
                } else {
                    return Err(format!("{name}: weak object link of {size} bytes"));
                }
            }
            ("ArrayProperty", FieldKind::WeakObjectArray) if sub == "ObjectProperty" => {
                let count = r.count()?;
                out.extend_from_slice(&(count as i32).to_le_bytes());
                if size == 4 + count * 4 {
                    out.extend_from_slice(r.take(count * 4)?);
                } else {
                    for i in 0..count {
                        let link_kind = r.i32()?;
                        let target = r.i32()?;
                        if link_kind != 0 {
                            return Err(format!("{name}[{i}]: weak object link has non-index kind {link_kind}"));
                        }
                        out.extend_from_slice(&target.to_le_bytes());
                    }
                }
            }
            ("StructProperty", FieldKind::Struct(inner)) if !PLAIN_STRUCTS.contains(&sub.as_str()) => {
                adapt_properties(r, inner, lookup, out).map_err(|e| format!("{name}.{e}"))?;
            }
            ("ArrayProperty", FieldKind::StructArray(inner)) if sub == "StructProperty" => {
                let count = r.count()?;
                out.extend_from_slice(&(count as i32).to_le_bytes());
                for i in 0..count {
                    adapt_properties(r, inner, lookup, out).map_err(|e| format!("{name}[{i}].{e}"))?;
                }
            }
            _ => {
                out.extend_from_slice(r.take(size)?);
            }
        }
        if r.at != val_start_in + size {
            return Err(format!("{name}: its value is {} bytes, not {size}", r.at - val_start_in));
        }
        let new_size = (out.len() - val_start_out) as i32;
        out[size_out_pos..size_out_pos + 4].copy_from_slice(&new_size.to_le_bytes());
    }
}

/// Rewrites a world-save record into the byte layout `FObjectReader` (`UsingSaveOverride() == false`)
/// expects, shrinking `WeakObjectProperty` links from 8 bytes `(0, index)` to 4 bytes `index` and
/// recomputing all affected `FPropertyTag` sizes and part `DataOffset`s.
pub fn adapt_for_object_reader<S: Copy>(
    bytes: &[u8],
    part_structs: &[S],
    mut lookup: impl FnMut(S, &str) -> FieldKind<S>,
) -> Result<Vec<u8>, String> {
    let mut r = Reader { all: bytes, at: 0 };
    let n = r.count()?;
    if n == 0 || n > MAX_PARTS {
        return Err(format!("record of {n} parts"));
    }
    if part_structs.len() != n {
        return Err(format!("expected {n} part schemas, got {}", part_structs.len()));
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..r.at]);
    let mut offset_slots = Vec::with_capacity(n);
    let mut old_starts = Vec::with_capacity(n);
    for _ in 0..n {
        let head_start = r.at;
        r.take(16)?;
        let _class = r.text()?;
        let _is_item = r.i32()?;
        let name_count = r.count()?;
        for _ in 0..name_count {
            let _ = r.text()?;
        }
        r.take(8)?;
        if r.i32()? != 0 {
            r.take(24)?;
        }
        out.extend_from_slice(&bytes[head_start..r.at]);
        offset_slots.push(out.len());
        let old_off = u64::from_le_bytes(r.take(8)?.try_into().unwrap()) as usize;
        if old_off > bytes.len() {
            return Err(format!("part offset {old_off} past end of record ({})", bytes.len()));
        }
        old_starts.push(old_off);
        out.extend_from_slice(&0u64.to_le_bytes());
    }
    for (i, (&old_start, &schema)) in old_starts.iter().zip(part_structs).enumerate() {
        let next_start = old_starts.iter().copied().filter(|&s| s > old_start).min().unwrap_or(bytes.len());
        let new_start = out.len() as u64;
        out[offset_slots[i]..offset_slots[i] + 8].copy_from_slice(&new_start.to_le_bytes());
        r.at = old_start;
        adapt_properties(&mut r, schema, &mut lookup, &mut out).map_err(|e| format!("part {i}: {e}"))?;
        if r.at > next_start {
            return Err(format!("part {i}: properties ran past next part ({} > {next_start})", r.at));
        }
        out.extend_from_slice(&bytes[r.at..next_start]);
    }
    Ok(out)
}

impl Part {
    /// The two halves of an item's or a creature's ID, when it has one.
    pub fn number(&self, name: &str) -> Option<u32> {
        self.properties.iter().find(|p| p.name == name).and_then(|p| match &p.value {
            Value::Plain(b) => Some(u32::from_le_bytes(b.as_slice().try_into().ok()?)),
            _ => None,
        })
    }

    pub fn item_id(&self) -> Option<[u32; 2]> {
        let id = self.properties.iter().find(|p| p.name == "ItemId")?;
        let Value::Fields(f) = &id.value else { return None };
        let half = |n: &str| {
            f.iter().find(|p| p.name == n).and_then(|p| match &p.value {
                Value::Plain(b) => Some(u32::from_le_bytes(b.as_slice().try_into().ok()?)),
                _ => None,
            })
        };
        Some([half("ItemID1").unwrap_or(0), half("ItemID2").unwrap_or(0)]).filter(|id| *id != [0, 0])
    }
}

#[cfg(target_os = "linux")]
pub use live::{bring_back, is_creature_alive};

#[cfg(target_os = "linux")]
mod live {
    use super::{FieldKind, Part, Property, Value, adapt_for_object_reader, parse_record};
    use crate::offsets::*;
    use crate::reflect;
    use crate::ue::{FRotator, FVector, WeakPtr, is_canonical_ptr, is_pending_kill, is_valid_uobj, make_fstring, read_fstring, read_tarray, weak_get};
    use crate::world::{destroy_actor, find_object, find_object_in, for_each_actor_while, item_id_of};
    use std::collections::HashSet;

    const FLAG_NO_COLLISION_FAIL: u32 = 0x01;
    const FLAG_DEFER_BEGIN_PLAY: u32 = 0x20;
    /// `StaticFindObject`'s "in any package".
    const ANY_PACKAGE: usize = usize::MAX;
    const MAX_NAMED: usize = 12;

    /// The native functions and vtable slots this module calls are where they were measured.
    fn engine_matches() -> Result<(), String> {
        for (name, at, bytes) in [
            ("UWorld::SpawnActor", SPAWN_ACTOR, SPAWN_ACTOR_PROLOGUE),
            ("FArchive::FArchive", ARCHIVE_CTOR, ARCHIVE_CTOR_PROLOGUE),
            ("FArchive::~FArchive", ARCHIVE_DTOR, ARCHIVE_DTOR_PROLOGUE),
            ("UObjectSerializer::DeSerializeObject", DESERIALIZE_OBJECT, DESERIALIZE_OBJECT_PROLOGUE),
            ("AActor::UpdateOverlaps", ACTOR_UPDATE_OVERLAPS, ACTOR_UPDATE_OVERLAPS_PROLOGUE),
        ] {
            if !unsafe { prologue_ok(at, bytes) } {
                return Err(format!("{name} is not where this server build should have it"));
            }
        }
        Ok(())
    }

    /// Calls the no-argument virtual at byte `slot` of `obj`'s vtable.
    ///
    /// # Safety
    /// `obj` is a live object whose class has that slot, on the game thread.
    unsafe fn vcall(obj: usize, slot: usize) -> usize {
        let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*((*(obj as *const usize) + slot) as *const usize)) };
        f(obj)
    }

    /// Whether the world already has this creature, asleep or awake. (The game's own `IsDinoDuped`
    /// says no to everything on a server with `bEnableVictoryCoreDupeCheck` off.)
    pub fn is_creature_alive(world: usize, id: [u32; 2]) -> bool {
        let mut alive = false;
        for_each_actor_while(world, |a| {
            alive = unsafe { is_valid_uobj(a) }
                && reflect::is_a(a, "PrimalDinoCharacter")
                && reflect::get::<u32>(a, "DinoID1") == Some(id[0])
                && reflect::get::<u32>(a, "DinoID2") == Some(id[1])
                && reflect::get_bool(a, "bIsDead") != Some(true);
            !alive
        });
        alive
    }

    /// `FObjectReader` over a byte array, in `SaveGame` mode as the world loader makes it.
    #[repr(C, align(16))]
    struct ObjectReader([u8; READER_SIZE]);

    #[repr(C)]
    struct ByteArray {
        data: *const u8,
        num: i32,
        max: i32,
    }

    impl ObjectReader {
        fn put<T: Copy>(&mut self, at: usize, v: T) {
            unsafe { self.0.as_mut_ptr().add(at).cast::<T>().write_unaligned(v) }
        }
    }

    /// Runs the game's own loader over the record. `actor` becomes its first part.
    fn deserialize(actor: usize, record: &[u8], name_in_map: &str) -> Result<(), String> {
        let bytes = ByteArray { data: record.as_ptr(), num: record.len() as i32, max: record.len() as i32 };
        let mut reader = ObjectReader([0; READER_SIZE]);
        let ctor: extern "C" fn(*mut ObjectReader) = unsafe { std::mem::transmute(ARCHIVE_CTOR) };
        ctor(&mut reader);
        reader.put(0, OBJECT_READER_VTABLE);
        reader.put(READER_IS_LOADING, 1u8);
        reader.put(READER_IS_SAVE_GAME, 1u8);
        reader.put(READER_IS_SAVE_DATA, 0u8);
        for off in READER_CLEARED {
            reader.put(off, 0u8);
        }
        reader.put(READER_OFFSET, 0i64);
        reader.put(READER_BYTES, &raw const bytes as usize);
        let (_wide, mut name) = make_fstring(name_in_map);
        let load: extern "C" fn(*mut ObjectReader, usize, usize, *mut crate::ue::FString, usize) -> bool = unsafe { std::mem::transmute(DESERIALIZE_OBJECT) };
        let done = load(&mut reader, 0, actor, &mut name, actor);
        let failed = reader.0[READER_IS_ERROR] != 0;
        let dtor: extern "C" fn(*mut ObjectReader) = unsafe { std::mem::transmute(ARCHIVE_DTOR) };
        dtor(&mut reader);
        if !done || failed {
            return Err("the game's loader stopped inside the record".into());
        }
        Ok(())
    }

    /// The world's "loading a save" flags, put back however the load ends.
    struct Loading([u8; 2]);

    impl Loading {
        fn begin() -> Self {
            unsafe {
                let was = [*(WORLD_IS_SAVE_GAME as *const u8), *(WORLD_IS_LOADING_SAVE_GAME as *const u8)];
                *(WORLD_IS_SAVE_GAME as *mut u8) = 1;
                *(WORLD_IS_LOADING_SAVE_GAME as *mut u8) = 1;
                Self(was)
            }
        }
        /// The game clears the first flag before the last step of a load.
        fn last_step(&self) {
            unsafe { *(WORLD_IS_SAVE_GAME as *mut u8) = 0 }
        }
    }

    impl Drop for Loading {
        fn drop(&mut self) {
            unsafe {
                *(WORLD_IS_SAVE_GAME as *mut u8) = self.0[0];
                *(WORLD_IS_LOADING_SAVE_GAME as *mut u8) = self.0[1];
            }
        }
    }

    fn class_named(name: &str) -> Result<usize, String> {
        let found = find_object_in(ANY_PACKAGE, name);
        if found != 0 && reflect::is_a(found, "Class") { Ok(found) } else { Err(format!("{name} is not loaded on this map")) }
    }

    /// What must hold before anything is made: every class is there, no item name is taken, and no
    /// item of the record still exists somewhere, so none can end up doubled.
    fn nothing_in_the_way(parts: &[Part], transient: usize) -> Result<(), String> {
        let mut ids: HashSet<[u32; 2]> = HashSet::new();
        for p in parts {
            class_named(&p.class)?;
            if !p.is_item {
                continue;
            }
            if find_object_in(transient, &p.names[0]) != 0 {
                return Err(format!("an item on the map is already called {}; try again", p.names[0]));
            }
            if let Some(id) = p.item_id()
                && !ids.insert(id)
            {
                return Err(format!("two of its items have the same ID {}:{}", id[0], id[1]));
            }
        }
        if ids.is_empty() {
            return Ok(());
        }
        for obj in unsafe { crate::defaults::live_objects() } {
            if reflect::is_a(obj, "PrimalItem")
                && let Some(id) = item_id_of(obj)
                && ids.contains(&id)
            {
                return Err(format!("its {} ({}:{}) still exists on the map; it would be doubled", reflect::class_name(obj), id[0], id[1]));
            }
        }
        Ok(())
    }

    /// The live object for each part, found where the loader puts them.
    fn live_parts(parts: &[Part], actor: usize, transient: usize) -> Result<Vec<usize>, String> {
        let mut out = vec![actor];
        for p in &parts[1..] {
            let obj = find_object_in(if p.is_item { transient } else { actor }, &p.names[0]);
            if obj == 0 {
                return Err(format!("{} did not come back", p.names[0]));
            }
            if reflect::class_name(obj) != p.class {
                return Err(format!("{} came back as a {}, not a {}", p.names[0], reflect::class_name(obj), p.class));
            }
            out.push(obj);
        }
        Ok(out)
    }

    fn name_text(at: usize) -> String {
        let [index, number] = unsafe { *(at as *const [i32; 2]) };
        let base = reflect::name(index).unwrap_or_default();
        if number > 0 { format!("{base}_{}", number - 1) } else { base }
    }

    /// Compares one saved value with the live property `prop` at `at`; `Err` says how they differ.
    fn same_value(prop: usize, at: usize, want: &Value, parts: &[usize]) -> Result<(), String> {
        let kind = reflect::class_name(prop);
        let text = |got: String, want: &str| if got == want { Ok(()) } else { Err(format!("\"{want}\" is now \"{got}\"")) };
        match want {
            Value::Plain(b) => {
                let got = unsafe { std::slice::from_raw_parts(at as *const u8, b.len()) };
                if got == b.as_slice() { Ok(()) } else { Err(format!("{} is now {}", plain_text(&kind, b), plain_text(&kind, got))) }
            }
            Value::Bool(b) => {
                let (off, mask) = unsafe { (*((prop + BOOL_BYTE_OFFSET) as *const u8), *((prop + BOOL_BYTE_MASK) as *const u8)) };
                let got = unsafe { *((at + off as usize) as *const u8) } & mask != 0;
                if got == *b { Ok(()) } else { Err(format!("{b} is now {got}")) }
            }
            Value::Text(s) => text(unsafe { read_fstring(at) }, s),
            Value::Name(s) => text(name_text(at), s),
            Value::Link(_) | Value::Asset(_) => {
                let got = if kind == "WeakObjectProperty" { weak_get(&unsafe { *(at as *const WeakPtr) }) } else { unsafe { *(at as *const usize) } };
                match want {
                    Value::Link(i) => {
                        let should = usize::try_from(*i).ok().and_then(|i| parts.get(i)).copied().unwrap_or(0);
                        if got == should { Ok(()) } else { Err("it links to something else".into()) }
                    }
                    Value::Asset(path) => {
                        let leaf = path.rsplit(['.', '/', ' ']).next().unwrap_or(path);
                        text(if got == 0 { String::new() } else { reflect::obj_name(got) }, leaf)
                    }
                    _ => unreachable!(),
                }
            }
            Value::List(items) => {
                let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                let (data, num) = unsafe { read_tarray(at) };
                if num != items.len() {
                    return Err(format!("{} entries are now {num}", items.len()));
                }
                let width = unsafe { *((inner + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
                items.iter().enumerate().try_for_each(|(i, v)| same_value(inner, data as usize + i * width, v, parts).map_err(|e| format!("[{i}] {e}")))
            }
            Value::Fields(fields) => {
                let ustruct = unsafe { *((prop + STRUCT_PROP_STRUCT) as *const usize) };
                fields.iter().try_for_each(|f| same_property(ustruct, at, f, parts))
            }
        }
    }

    fn plain_text(kind: &str, b: &[u8]) -> String {
        match (kind, b.len()) {
            ("FloatProperty", 4) => f32::from_le_bytes(b.try_into().unwrap()).to_string(),
            ("DoubleProperty", 8) => f64::from_le_bytes(b.try_into().unwrap()).to_string(),
            (_, 1) => b[0].to_string(),
            (_, 2) => i16::from_le_bytes(b.try_into().unwrap()).to_string(),
            (_, 4) => i32::from_le_bytes(b.try_into().unwrap()).to_string(),
            _ => format!("{b:02x?}"),
        }
    }

    fn same_property(ustruct: usize, base: usize, p: &Property, parts: &[usize]) -> Result<(), String> {
        let prop = reflect::property(ustruct, &p.name);
        if !is_canonical_ptr(prop) {
            return Err(format!("{}: this server has no such property", p.name));
        }
        let (off, dim, width) =
            unsafe { (*((prop + PROP_OFFSET) as *const i32) as usize, *((prop + PROP_ARRAY_DIM) as *const i32), *((prop + PROP_ELEM_SIZE) as *const i32)) };
        if p.index >= dim.max(1) as usize {
            return Err(format!("{}: no entry {}", p.name, p.index));
        }
        let entry = if dim > 1 { format!("{}[{}]", p.name, p.index) } else { p.name.clone() };
        same_value(prop, base + off + p.index * width.max(0) as usize, &p.value, parts).map_err(|e| format!("{entry}: {e}"))
    }

    /// Every saved property that does not read the same from the live objects.
    fn differences(parts: &[Part], live: &[usize]) -> Vec<String> {
        let mut out = Vec::new();
        for (part, &obj) in parts.iter().zip(live) {
            let class = reflect::obj_class(obj);
            for p in &part.properties {
                if let Err(e) = same_property(class, obj, p, live) {
                    out.push(format!("{} {e}", part.class));
                }
            }
        }
        out
    }

    /// Puts the recorded actor into `world` at `at`, whole or not at all. Returns the actor and the
    /// properties the game itself changed while starting it up.
    ///
    /// # Safety
    /// Game thread, between ticks; `world` is the live world.
    pub unsafe fn bring_back(world: usize, record: &[u8], at: [f32; 3], yaw: f32) -> Result<(usize, Vec<String>), String> {
        engine_matches()?;
        let parts = parse_record(record)?;
        let class = class_named(&parts[0].class)?;
        if !reflect::is_a(crate::world::class_cdo(class), "Actor") {
            return Err(format!("{} is not a thing that stands in the world", parts[0].class));
        }
        let transient = find_object("/Engine/Transient");
        if transient == 0 {
            return Err("the game's transient package was not found".into());
        }
        nothing_in_the_way(&parts, transient)?;

        let loading = Loading::begin();
        let mut params = crate::ue::FActorSpawnParameters::no_fail(8);
        params.flags = FLAG_NO_COLLISION_FAIL | FLAG_DEFER_BEGIN_PLAY;
        let spawn: extern "C" fn(usize, usize, *const FVector, *const FRotator, *const crate::ue::FActorSpawnParameters) -> usize =
            unsafe { std::mem::transmute(SPAWN_ACTOR) };
        let actor = spawn(world, class, &FVector { x: at[0], y: at[1], z: at[2] }, &FRotator { pitch: 0.0, yaw, roll: 0.0 }, &params);
        if actor == 0 {
            return Err(format!("the game would not make a {}", parts[0].class));
        }
        match unsafe { load_into(actor, record, &parts, transient, &loading) } {
            Ok(changed) => Ok((actor, changed)),
            Err(e) => {
                drop(loading);
                if unsafe { is_valid_uobj(actor) } {
                    destroy_actor(world, actor);
                }
                Err(e)
            }
        }
    }

    fn field_kind(ustruct: usize, name: &str) -> FieldKind<usize> {
        if !is_canonical_ptr(ustruct) {
            return FieldKind::Other;
        }
        let prop = reflect::property(ustruct, name);
        if !is_canonical_ptr(prop) {
            return FieldKind::Other;
        }
        match reflect::class_name(prop).as_str() {
            "WeakObjectProperty" => FieldKind::WeakObject,
            "StructProperty" => {
                let s = unsafe { *((prop + STRUCT_PROP_STRUCT) as *const usize) };
                if is_canonical_ptr(s) { FieldKind::Struct(s) } else { FieldKind::Other }
            }
            "ArrayProperty" => {
                let inner = unsafe { *((prop + ARRAY_INNER) as *const usize) };
                if !is_canonical_ptr(inner) {
                    return FieldKind::Other;
                }
                match reflect::class_name(inner).as_str() {
                    "WeakObjectProperty" => FieldKind::WeakObjectArray,
                    "StructProperty" => {
                        let s = unsafe { *((inner + STRUCT_PROP_STRUCT) as *const usize) };
                        if is_canonical_ptr(s) { FieldKind::StructArray(s) } else { FieldKind::Other }
                    }
                    _ => FieldKind::Other,
                }
            }
            _ => FieldKind::Other,
        }
    }

    /// The steps `UWorld::LoadFromFile` takes with one actor once it is spawned.
    unsafe fn load_into(actor: usize, record: &[u8], parts: &[Part], transient: usize, loading: &Loading) -> Result<Vec<String>, String> {
        let sleeps = unsafe { *((actor + ACTOR_STASIS_CHECK_COMPONENT) as *const usize) } != 0;
        if sleeps {
            unsafe { vcall(actor, SLOT_STASIS) };
        }
        let classes: Vec<usize> = parts.iter().map(|p| class_named(&p.class)).collect::<Result<_, _>>()?;
        let adapted = adapt_for_object_reader(record, &classes, field_kind)?;
        deserialize(actor, &adapted, &parts[0].names[0])?;
        let live = live_parts(parts, actor, transient)?;
        let wrong = differences(parts, &live);
        if !wrong.is_empty() {
            return Err(format!("{} propert(ies) did not load as saved: {}", wrong.len(), wrong.iter().take(MAX_NAMED).cloned().collect::<Vec<_>>().join("; ")));
        }
        for &obj in live.iter().rev() {
            if !unsafe { is_pending_kill(obj) } && unsafe { vcall(obj, SLOT_ALL_OUTERS_VALID) } & 0xff != 0 {
                unsafe { vcall(obj, SLOT_LOADED_FROM_SAVE_GAME) };
            }
        }
        let gone = || Err("the game removed it while loading: it is listed as uploaded, or its kind is retired".to_string());
        if unsafe { is_pending_kill(actor) } {
            return gone();
        }
        unsafe {
            *((actor + ACTOR_FLAGS_208) as *mut u64) |= ACTOR_LOADED_FROM_SAVE_GAME;
            if sleeps {
                vcall(actor, SLOT_UNSTASIS);
            }
            vcall(actor, SLOT_BEGIN_PLAY);
        }
        if unsafe { is_pending_kill(actor) } {
            return gone();
        }
        let overlaps: extern "C" fn(usize, bool) = unsafe { std::mem::transmute(ACTOR_UPDATE_OVERLAPS) };
        overlaps(actor, true);
        loading.last_step();
        unsafe { vcall(actor, SLOT_FINAL_LOADED_FROM_SAVE_GAME) };
        if unsafe { is_pending_kill(actor) } {
            return gone();
        }
        // An item that merged into another while the inventory started up is no longer there to read.
        if let Some((p, _)) = parts.iter().zip(&live).find(|&(_, &o)| unsafe { is_pending_kill(o) }) {
            return Err(format!("{} was removed while starting up", p.names[0]));
        }
        Ok(differences(parts, &live))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(b: &mut Vec<u8>, s: &str) {
        b.extend((s.len() as i32 + 1).to_le_bytes());
        b.extend(s.as_bytes());
        b.push(0);
    }

    fn tag(b: &mut Vec<u8>, name: &str, kind: &str, size: i32, index: i32) {
        text(b, name);
        text(b, kind);
        b.extend(size.to_le_bytes());
        b.extend(index.to_le_bytes());
    }

    /// A creature with one component that lists one item, in the form the restore command writes.
    fn record() -> (Vec<u8>, usize) {
        let mut b = 3i32.to_le_bytes().to_vec();
        let mut starts = Vec::new();
        for (class, item, names, stands) in [
            ("Argent_Character_BP_C", 0, vec!["Argent_1"], true),
            ("DinoTamedInventoryComponent_Argent_C", 0, vec!["Inv_0", "Argent_1"], false),
            ("PrimalItemArmor_ArgentavisSaddle_C", 1, vec!["Saddle_7"], false),
        ] {
            b.extend([7u8; 16]);
            text(&mut b, class);
            b.extend(i32::to_le_bytes(item));
            b.extend((names.len() as i32).to_le_bytes());
            names.iter().for_each(|n| text(&mut b, n));
            b.extend([0u8; 8]);
            b.extend(i32::from(stands).to_le_bytes());
            if stands {
                [1f32, 2., 3., 0., 90., 0.].iter().for_each(|f| b.extend(f.to_le_bytes()));
            }
            starts.push(b.len());
            b.extend([0u8; 8]);
        }
        let begin = |b: &mut Vec<u8>, i: usize| {
            let at = b.len() as u64;
            b[starts[i]..starts[i] + 8].copy_from_slice(&at.to_le_bytes());
        };
        begin(&mut b, 0);
        tag(&mut b, "DinoID1", "UInt32Property", 4, 0);
        b.extend(217_315_465u32.to_le_bytes());
        tag(&mut b, "bIsBaby", "BoolProperty", 0, 0);
        b.push(1);
        tag(&mut b, "ColorSetIndices", "ByteProperty", 1, 3);
        text(&mut b, "None");
        b.push(33);
        tag(&mut b, "TamedAtTime", "DoubleProperty", 8, 0);
        let clock = b.len();
        b.extend(1000.5f64.to_le_bytes());
        text(&mut b, "None");
        begin(&mut b, 1);
        tag(&mut b, "InventoryItems", "ArrayProperty", 12, 0);
        text(&mut b, "ObjectProperty");
        b.extend(1i32.to_le_bytes());
        b.extend(0i32.to_le_bytes());
        b.extend(2i32.to_le_bytes());
        text(&mut b, "None");
        begin(&mut b, 2);
        let mut id = Vec::new();
        tag(&mut id, "ItemID1", "UInt32Property", 4, 0);
        id.extend(5u32.to_le_bytes());
        tag(&mut id, "ItemID2", "UInt32Property", 4, 0);
        id.extend(6u32.to_le_bytes());
        text(&mut id, "None");
        tag(&mut b, "ItemId", "StructProperty", id.len() as i32, 0);
        text(&mut b, "ItemNetID");
        b.extend(id);
        text(&mut b, "None");
        (b, clock)
    }

    #[test]
    fn a_record_reads_back_with_its_item_link_and_moved_clock() {
        let (mut b, clock) = record();
        shift_clocks(&mut b, &[clock], 20.0).unwrap();
        let parts = parse_record(&b).unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].location, Some([1.0, 2.0, 3.0]));
        assert_eq!(parts[0].number("DinoID1"), Some(217_315_465));
        assert_eq!(parts[0].properties[1].value, Value::Bool(true));
        assert_eq!((parts[0].properties[2].index, &parts[0].properties[2].value), (3, &Value::Plain(vec![33])));
        assert_eq!(parts[0].properties[3].value, Value::Plain(1020.5f64.to_le_bytes().to_vec()));
        assert_eq!(parts[1].names, ["Inv_0", "Argent_1"]);
        assert_eq!(parts[1].properties[0].value, Value::List(vec![Value::Link(2)]));
        assert!(parts[2].is_item);
        assert_eq!(parts[2].item_id(), Some([5, 6]));
    }

    #[test]
    fn a_record_cut_short_or_with_an_unknown_type_is_named_not_skipped() {
        let (b, _) = record();
        for n in 0..b.len() {
            assert!(parse_record(&b[..n]).is_err(), "cut at {n}");
        }
        let mut odd = b.clone();
        let at = odd.windows(14).position(|w| w == b"UInt32Property").unwrap();
        odd[at..at + 14].copy_from_slice(b"UInt99Property");
        let e = parse_record(&odd).unwrap_err();
        assert!(e.contains("DinoID1") && e.contains("UInt99Property"), "{e}");
    }

    /// Simulates `FObjectReader` + `UStruct::SerializeTaggedProperties` (no seek past `Tag.Size`):
    /// reads 4 bytes for `WeakObjectProperty` and 8 bytes for `ObjectProperty`, and fails if any
    /// property desyncs the stream.
    fn simulate_object_reader(
        bytes: &[u8],
        schemas: &[&str],
        lookup: &mut impl FnMut(&str, &str) -> FieldKind<&'static str>,
    ) -> Result<Vec<(usize, Vec<(String, i32)>)>, String> {
        let mut r = Reader { all: bytes, at: 0 };
        let n = r.count()?;
        let mut starts = Vec::with_capacity(n);
        for _ in 0..n {
            r.take(16)?;
            let _ = r.text()?;
            let _ = r.i32()?;
            for _ in 0..r.count()? {
                let _ = r.text()?;
            }
            r.take(8)?;
            if r.i32()? != 0 {
                r.take(24)?;
            }
            starts.push(u64::from_le_bytes(r.take(8)?.try_into().unwrap()) as usize);
        }
        fn read_props(
            r: &mut Reader<'_>,
            schema: &str,
            lookup: &mut impl FnMut(&str, &str) -> FieldKind<&'static str>,
            weak_targets: &mut Vec<(String, i32)>,
        ) -> Result<(), String> {
            loop {
                let name = r.text()?;
                if name == "None" {
                    return Ok(());
                }
                let kind = r.text()?;
                let size = r.count()?;
                let _index = r.count()?;
                if kind == "BoolProperty" {
                    r.take(1)?;
                    continue;
                }
                let sub = if matches!(kind.as_str(), "StructProperty" | "ArrayProperty" | "ByteProperty") { r.text()? } else { String::new() };
                match (kind.as_str(), lookup(schema, &name)) {
                    ("ObjectProperty", FieldKind::WeakObject) => {
                        // FObjectReader (`UsingSaveOverride() == false`): reads 4 bytes ONLY.
                        let idx = r.i32()?;
                        weak_targets.push((name, idx));
                    }
                    ("ArrayProperty", FieldKind::WeakObjectArray) if sub == "ObjectProperty" => {
                        let count = r.count()?;
                        for i in 0..count {
                            let idx = r.i32()?;
                            weak_targets.push((format!("{name}[{i}]"), idx));
                        }
                    }
                    ("StructProperty", FieldKind::Struct(inner)) if !PLAIN_STRUCTS.contains(&sub.as_str()) => {
                        read_props(r, inner, lookup, weak_targets)?;
                    }
                    ("ArrayProperty", FieldKind::StructArray(inner)) if sub == "StructProperty" => {
                        let count = r.count()?;
                        for _ in 0..count {
                            read_props(r, inner, lookup, weak_targets)?;
                        }
                    }
                    _ => {
                        r.take(size)?;
                    }
                }
            }
        }
        let mut results = Vec::new();
        // `UObjectSerializer::DeSerializeObject` deserializes parts in reverse order (`n-1` down to `0`).
        for i in (0..n).rev() {
            r.at = starts[i];
            let mut weak_targets = Vec::new();
            read_props(&mut r, schemas[i], lookup, &mut weak_targets).map_err(|e| format!("part {i}: {e}"))?;
            let next_start = starts.iter().copied().filter(|&s| s > starts[i]).min().unwrap_or(bytes.len());
            let trailing = next_start - r.at;
            if trailing != 4 && trailing != 8 {
                return Err(format!("part {i}: unexpected trailing length {trailing}"));
            }
            results.push((i, weak_targets));
        }
        Ok(results)
    }

    #[test]
    fn adapt_for_object_reader_shrinks_weak_object_links_for_multi_part_creature_with_items() {
        let mut b = 5i32.to_le_bytes().to_vec();
        let mut starts = Vec::new();
        for (class, item, names, stands) in [
            ("Argent_Character_BP_C", 0, vec!["Argent_1"], true),
            ("DinoCharacterStatusComponent_BP_Argent_C", 0, vec!["Status_0", "Argent_1"], false),
            ("DinoTamedInventoryComponent_Argent_C", 0, vec!["Inv_0", "Argent_1"], false),
            ("PrimalItemArmor_ArgentavisSaddle_C", 1, vec!["Saddle_1000"], false),
            ("PrimalItemConsumable_RawMeat_C", 1, vec!["Meat_1001"], false),
        ] {
            b.extend([7u8; 16]);
            text(&mut b, class);
            b.extend(i32::to_le_bytes(item));
            b.extend((names.len() as i32).to_le_bytes());
            names.iter().for_each(|n| text(&mut b, n));
            b.extend([0u8; 8]);
            b.extend(i32::from(stands).to_le_bytes());
            if stands {
                [1f32, 2., 3., 0., 90., 0.].iter().for_each(|f| b.extend(f.to_le_bytes()));
            }
            starts.push(b.len());
            b.extend([0u8; 8]);
        }
        let begin = |b: &mut Vec<u8>, i: usize| {
            let at = b.len() as u64;
            b[starts[i]..starts[i] + 8].copy_from_slice(&at.to_le_bytes());
        };
        begin(&mut b, 0);
        tag(&mut b, "MyCharacterStatusComponent", "ObjectProperty", 8, 0);
        b.extend(0i32.to_le_bytes());
        b.extend(1i32.to_le_bytes());
        tag(&mut b, "MyInventoryComponent", "ObjectProperty", 8, 0);
        b.extend(0i32.to_le_bytes());
        b.extend(2i32.to_le_bytes());
        text(&mut b, "None");
        b.extend([0, 0, 0, 0, 1, 0, 0, 0]);
        begin(&mut b, 1);
        tag(&mut b, "BaseCharacterLevel", "IntProperty", 4, 0);
        b.extend(261i32.to_le_bytes());
        text(&mut b, "None");
        b.extend([0u8; 4]);
        begin(&mut b, 2);
        tag(&mut b, "InventoryItems", "ArrayProperty", 20, 0);
        text(&mut b, "ObjectProperty");
        b.extend(2i32.to_le_bytes());
        b.extend(0i32.to_le_bytes());
        b.extend(3i32.to_le_bytes());
        b.extend(0i32.to_le_bytes());
        b.extend(4i32.to_le_bytes());
        text(&mut b, "None");
        b.extend([0u8; 4]);
        for (part_idx, qty) in [(3usize, 1i32), (4usize, 20i32)] {
            begin(&mut b, part_idx);
            let mut id = Vec::new();
            tag(&mut id, "ItemID1", "UInt32Property", 4, 0);
            id.extend((part_idx as u32).to_le_bytes());
            tag(&mut id, "ItemID2", "UInt32Property", 4, 0);
            id.extend(99u32.to_le_bytes());
            text(&mut id, "None");
            tag(&mut b, "ItemId", "StructProperty", id.len() as i32, 0);
            text(&mut b, "ItemNetID");
            b.extend(id);
            tag(&mut b, "OwnerInventory", "ObjectProperty", 8, 0);
            b.extend(0i32.to_le_bytes());
            b.extend(2i32.to_le_bytes());
            tag(&mut b, "ItemQuantity", "IntProperty", 4, 0);
            b.extend(qty.to_le_bytes());
            text(&mut b, "None");
            b.extend([0u8; 4]);
        }

        let schemas = ["Dino", "Status", "Inventory", "Item", "Item"];
        let mut lookup = |cls: &str, prop: &str| match (cls, prop) {
            ("Item", "OwnerInventory") => FieldKind::WeakObject,
            ("Item", "ItemId") => FieldKind::Struct("ItemNetID"),
            _ => FieldKind::Other,
        };

        assert!(simulate_object_reader(&b, &schemas, &mut lookup).is_err());

        let adapted = adapt_for_object_reader(&b, &schemas, &mut lookup).unwrap();
        assert_eq!(adapted.len(), b.len() - 8);
        let decoded = simulate_object_reader(&adapted, &schemas, &mut lookup).unwrap();
        assert_eq!(decoded.len(), 5);
        assert_eq!(decoded[0], (4, vec![("OwnerInventory".to_string(), 2)]));
        assert_eq!(decoded[1], (3, vec![("OwnerInventory".to_string(), 2)]));
    }

    #[test]
    fn adapt_for_object_reader_handles_real_lost_dino_record() {
        let req = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../openark-mod-check/lost_dino.req")).unwrap();
        let body = &req[req.windows(2).position(|w| w == b"\n\n").unwrap() + 2..];
        let parts = parse_record(body).unwrap();
        assert_eq!(parts.len(), 23);
        let schemas: Vec<&str> = parts.iter().map(|p| if p.is_item { "Item" } else { "Other" }).collect();
        let mut lookup = |cls: &str, prop: &str| match (cls, prop) {
            ("Item", "OwnerInventory") => FieldKind::WeakObject,
            ("Item", "ItemId") => FieldKind::Struct("ItemNetID"),
            _ => FieldKind::Other,
        };
        assert!(simulate_object_reader(body, &schemas, &mut lookup).is_err());
        let adapted = adapt_for_object_reader(body, &schemas, &mut lookup).unwrap();
        let item_count = parts.iter().filter(|p| p.is_item).count();
        assert_eq!(item_count, 20);
        assert_eq!(adapted.len(), body.len() - item_count * 4);
        let decoded = simulate_object_reader(&adapted, &schemas, &mut lookup).unwrap();
        assert_eq!(decoded.len(), 23);
        for (part_idx, weak_links) in decoded.iter().take(item_count) {
            assert_eq!(weak_links.as_slice(), &[("OwnerInventory".to_string(), 2)], "part {part_idx}");
        }
    }
}
