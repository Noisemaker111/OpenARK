//! Puts new versions of a mod's cooked files into a game that already has the mod loaded.
//!
//! Loading the mod again does nothing: `ULinkerLoad::CreateExport` (client `0x230a930`, Linux
//! server `0x1cc20d0`) asks `StaticFindObjectFast` for each object first and keeps the one in
//! memory, unread. So the new files load beside the old ones, under a package folder of their own
//! ([`stage`]), and [`reload`] copies each changed class default onto the class that is already
//! loaded and onto every live object that still has the old default (Unreal's own rule for a
//! changed default). The classes themselves stay: saves, learned engrams, NetGUIDs and every
//! pointer to them stay valid, and nobody disconnects.
//!
//! What this cannot change in place is a class's shape (its variables, functions, parent or
//! components): live objects are laid out by it. [`reload`] checks every class before it touches
//! any, and refuses the whole update with the reason.
use crate::ptr::GamePtr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `TCHAR`: UTF-16 on Windows, UTF-32 on Linux.
#[cfg(windows)]
pub type WideChar = u16;
#[cfg(not(windows))]
pub type WideChar = u32;

#[cfg(windows)]
fn wide(s: &str) -> Vec<WideChar> {
    s.encode_utf16().chain([0]).collect()
}
#[cfg(not(windows))]
fn wide(s: &str) -> Vec<WideChar> {
    s.chars().map(u32::from).chain([0]).collect()
}

// UObjectBase / UStruct / UClass / UProperty (`openark pdb client fields`); Linux has the same layout.
const OBJ_CLASS: usize = 0x10;
const OBJ_NAME: usize = 0x18;
const OBJ_OUTER: usize = 0x20;
const FIELD_NEXT: usize = 0x28;
const STRUCT_SUPER: usize = 0x30;
const STRUCT_CHILDREN: usize = 0x38;
const STRUCT_SIZE: usize = 0x40;
const STRUCT_SCRIPT: usize = 0x48;
const STRUCT_PROPERTY_LINK: usize = 0x60;
const CLASS_CDO: usize = 0xf8;
const PROP_ARRAY_DIM: usize = 0x30;
const PROP_ELEMENT_SIZE: usize = 0x34;
const PROP_FLAGS: usize = 0x38;
const PROP_OFFSET: usize = 0x4c;
const PROP_LINK_NEXT: usize = 0x50;
const ARRAY_INNER: usize = 0x70;
/// `TArray::ArrayNum`, after the data pointer.
const ARRAY_NUM: usize = 8;
const CPF_TRANSIENT: u64 = 0x2000;

/// `UProperty::Identical` and `UProperty::CopyValuesInternal`: slots 74 and 79 on Windows; the
/// Linux build has one more destructor in front.
pub const IDENTICAL_SLOT: usize = if cfg!(windows) { 74 } else { 75 };
pub const COPY_VALUES_SLOT: usize = if cfg!(windows) { 79 } else { 80 };

type IdenticalFn = extern "C" fn(usize, usize, usize, u32) -> bool;
type CopyValuesFn = extern "C" fn(usize, usize, usize, i32);

/// A `TArray` of pointers the engine fills.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Objects {
    pub data: usize,
    pub num: i32,
    pub max: i32,
}

/// `GetObjectsWithOuter` and `GetObjectsOfClass`: of what, into where, nested or derived too, flags to skip.
pub type ListObjects = extern "C" fn(usize, *mut Objects, bool, u32);

/// The engine functions a reload calls.
#[derive(Clone, Copy)]
pub struct Engine {
    /// `LoadPackage(UPackage*, const TCHAR*, uint32)`.
    pub load_package: extern "C" fn(usize, *const WideChar, u32) -> usize,
    /// `StaticFindObject(UClass*, UObject*, const TCHAR*, bool)`.
    pub find_object: extern "C" fn(usize, usize, *const WideChar, bool) -> usize,
    pub objects_with_outer: ListObjects,
    pub objects_of_class: ListObjects,
    /// `FMemory::Free`.
    pub free: extern "C" fn(usize),
    /// `UObject::StaticClass()`.
    pub object_class: usize,
    /// Text of the `FName` at this address.
    pub name_text: fn(usize) -> String,
}

fn read<T: Copy>(at: usize, off: usize) -> Option<T> {
    GamePtr::<u8>::new(at)?.read_at::<T>(off)
}

fn pointer(at: usize, off: usize) -> usize {
    read::<usize>(at, off).unwrap_or(0)
}

/// A count or offset the engine keeps as `int32`.
fn number(at: usize, off: usize) -> usize {
    read::<i32>(at, off).and_then(|n| usize::try_from(n).ok()).unwrap_or(0)
}

/// The linked list starting at `first`, each next item at `next`.
fn list(first: usize, next: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = first;
    while at != 0 && out.len() < 16_384 {
        out.push(at);
        at = pointer(at, next);
    }
    out
}

fn package_of(obj: usize) -> usize {
    list(obj, OBJ_OUTER).last().copied().unwrap_or(0)
}

/// One value of a property; a fixed array has one per element.
#[derive(Clone, Copy)]
struct Slot {
    prop: usize,
    at: usize,
}

impl Slot {
    fn method<F: Copy>(self, slot: usize) -> Option<F> {
        let table = GamePtr::<u8>::new(self.prop)?.vtable()?;
        let code = read::<usize>(table, slot.checked_mul(size_of::<usize>())?)?;
        crate::call::GameFn::<F>::from_addr(code).map(crate::call::GameFn::as_fn)
    }

    fn same(self, a: usize, b: usize) -> Option<bool> {
        Some(self.method::<IdenticalFn>(IDENTICAL_SLOT)?(self.prop, a.checked_add(self.at)?, b.checked_add(self.at)?, 0))
    }

    fn can_copy(self) -> bool {
        self.method::<CopyValuesFn>(COPY_VALUES_SLOT).is_some()
    }

    fn copy(self, to: usize, from: usize) -> bool {
        let (Some(copy), Some(to), Some(from)) = (self.method::<CopyValuesFn>(COPY_VALUES_SLOT), to.checked_add(self.at), from.checked_add(self.at)) else {
            return false;
        };
        copy(self.prop, to, from, 1);
        true
    }
}

impl Engine {
    fn name(&self, obj: usize) -> String {
        if obj == 0 { String::new() } else { (self.name_text)(obj + OBJ_NAME) }
    }

    fn kind(&self, obj: usize) -> String {
        self.name(pointer(obj, OBJ_CLASS))
    }

    fn find(&self, path: &str) -> usize {
        (self.find_object)(self.object_class, 0, wide(path).as_ptr(), false)
    }

    fn collect(&self, of: usize, call: ListObjects) -> Vec<usize> {
        let mut arr = Objects { data: 0, num: 0, max: 0 };
        call(of, &raw mut arr, true, 0);
        let count = usize::try_from(arr.num).unwrap_or(0);
        let out = (0..count).map(|i| pointer(arr.data, i * size_of::<usize>())).filter(|&o| o != 0).collect();
        if arr.data != 0 {
            (self.free)(arr.data);
        }
        out
    }

    fn slots(&self, class: usize) -> Vec<Slot> {
        let mut out = Vec::new();
        for prop in list(pointer(class, STRUCT_PROPERTY_LINK), PROP_LINK_NEXT) {
            if read::<u64>(prop, PROP_FLAGS).is_none_or(|f| f & CPF_TRANSIENT != 0) {
                continue;
            }
            let (at, size) = (number(prop, PROP_OFFSET), number(prop, PROP_ELEMENT_SIZE));
            out.extend((0..number(prop, PROP_ARRAY_DIM).max(1)).map(|i| Slot { prop, at: at + i * size }));
        }
        out
    }

    /// Everything about a class that live objects depend on, as comparable text.
    fn shape(&self, class: usize) -> Vec<String> {
        let mut out = vec![format!("parent {} size {}", pointer(class, STRUCT_SUPER), number(class, STRUCT_SIZE))];
        for prop in list(pointer(class, STRUCT_PROPERTY_LINK), PROP_LINK_NEXT) {
            let (at, size, dim) = (number(prop, PROP_OFFSET), number(prop, PROP_ELEMENT_SIZE), number(prop, PROP_ARRAY_DIM));
            out.push(format!("variable {} {} at {at} size {size}x{dim}", self.kind(prop), self.name(prop)));
        }
        for field in list(pointer(class, STRUCT_CHILDREN), FIELD_NEXT) {
            let kind = self.kind(field);
            let mut line = format!("{kind} {}", self.name(field));
            if kind == "Function" {
                let code = pointer(field, STRUCT_SCRIPT);
                let bytes = (0..number(field, STRUCT_SCRIPT + ARRAY_NUM)).filter_map(|i| read::<u8>(code, i));
                line.push_str(" code ");
                line.extend(bytes.map(|b| format!("{b:02x}")));
            }
            out.push(line);
        }
        out
    }

    /// True when `slot` of `holder` points at an object inside `package`, directly or in an array.
    fn points_into(&self, slot: Slot, holder: usize, package: usize) -> bool {
        let holds_objects = |prop: usize| matches!(self.kind(prop).as_str(), "ObjectProperty" | "ClassProperty");
        let inside = |obj: usize| obj != 0 && package_of(obj) == package;
        if holds_objects(slot.prop) {
            return inside(pointer(holder, slot.at));
        }
        if self.kind(slot.prop) != "ArrayProperty" || !holds_objects(pointer(slot.prop, ARRAY_INNER)) {
            return false;
        }
        let data = pointer(holder, slot.at);
        (0..number(holder, slot.at + ARRAY_NUM)).any(|i| inside(pointer(data, i * size_of::<usize>())))
    }
}

/// What a reload did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// `Class.Variable` for each default that changed.
    pub changed: Vec<String>,
    /// Live objects that got a new value.
    pub objects: usize,
    /// Classes the game has never loaded; the mod's lists load them.
    pub new_classes: Vec<String>,
    /// The mod's lists (its `PrimalGameData`) changed or it has a new class, so the game's merged
    /// data must be built again (`LoadGameMods`). A changed recipe, icon or level needs none.
    pub rebuild: bool,
}

struct Update {
    stem: String,
    live: usize,
    old: usize,
    new: usize,
    slots: Vec<Slot>,
    lists: bool,
}

/// Loads the staged files and copies what changed onto the loaded classes and their live objects.
/// `Err` means nothing was changed. Game thread only.
pub fn reload(engine: &Engine, staged: &Staged) -> Result<Report, String> {
    let mut report = Report::default();
    let mut updates = Vec::new();
    for stem in &staged.classes {
        check(engine, staged, stem, &mut updates, &mut report)?;
    }
    report.rebuild = !report.new_classes.is_empty();
    for u in updates.iter().filter(|u| !u.slots.is_empty()) {
        report.rebuild |= u.lists;
        // The merged data is an instance of the lists' class; the rebuild replaces it whole.
        let objects = if u.lists { Vec::new() } else { engine.collect(u.live, engine.objects_of_class) };
        for obj in objects.into_iter().filter(|&o| o != u.old) {
            let mut touched = false;
            for slot in u.slots.iter().filter(|s| s.same(obj, u.old) == Some(true)) {
                touched |= slot.copy(obj, u.new);
            }
            report.objects += usize::from(touched);
        }
        for slot in &u.slots {
            slot.copy(u.old, u.new);
            let name = format!("{}.{}", u.stem, engine.name(slot.prop));
            if report.changed.last() != Some(&name) {
                report.changed.push(name);
            }
        }
    }
    Ok(report)
}

/// Loads one staged class and works out what differs from the loaded one. Changes no live object.
fn check(engine: &Engine, staged: &Staged, stem: &str, updates: &mut Vec<Update>, report: &mut Report) -> Result<(), String> {
    let path = |folder: &str| format!("/Game/Mods/{folder}/{stem}.{stem}_C");
    let package = (engine.load_package)(0, wide(&format!("/Game/Mods/{}/{stem}", staged.folder)).as_ptr(), 0);
    let fresh = engine.find(&path(&staged.folder));
    let new = pointer(fresh, CLASS_CDO);
    if package == 0 || new == 0 {
        return Err(format!("the game could not load the new {stem}"));
    }
    let mut loaded: Vec<usize> = staged.live_folders.iter().map(|f| engine.find(&path(f))).filter(|&c| c != 0).collect();
    loaded.dedup();
    if loaded.is_empty() {
        report.new_classes.push(stem.to_string());
        return Ok(());
    }
    let is_part = |&o: &usize| pointer(o, OBJ_OUTER) == new || engine.kind(o) == "SimpleConstructionScript";
    if let Some(part) = engine.collect(package, engine.objects_with_outer).into_iter().find(is_part) {
        return Err(format!("{stem} has components ({}), which live objects are built from", engine.name(part)));
    }
    let want = engine.shape(fresh);
    let lists = list(fresh, STRUCT_SUPER).into_iter().any(|c| engine.name(c) == "PrimalGameData");
    for live in loaded {
        let have = engine.shape(live);
        if have != want {
            let differs = want.iter().zip(&have).find(|(a, b)| a != b).map_or("how many variables or functions it has", |(a, _)| a);
            return Err(format!("{stem} changed shape ({differs})"));
        }
        let old = pointer(live, CLASS_CDO);
        if old == 0 {
            return Err(format!("{stem} has no class defaults in memory"));
        }
        let mut slots = Vec::new();
        for slot in engine.slots(live) {
            let name = || format!("{stem}.{}", engine.name(slot.prop));
            if slot.same(old, new).filter(|_| slot.can_copy()).ok_or_else(|| format!("{} cannot be compared", name()))? {
                continue;
            }
            if engine.points_into(slot, new, package) {
                return Err(format!("{} points at its own class", name()));
            }
            slots.push(slot);
        }
        updates.push(Update { stem: stem.to_string(), live, old, new, slots, lists });
    }
    Ok(())
}

/// The new files on disk under a folder of their own, ready for [`reload`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    pub folder: String,
    /// The folders the loaded copy may be under: the cooked folder name and the mod id.
    pub live_folders: Vec<String>,
    /// Packages with a Blueprint class.
    pub classes: Vec<String>,
}

const STAGE_MARK: &str = ".openark-live";
const CLASS_KIND: &[u8] = b"BlueprintGeneratedClass";

/// `/Game/Mods/<folder>` in the cooked files is replaced in place, so the staged folder's name is
/// exactly as long. It comes from the content, so another version never finds this one in memory.
fn stage_folder(folder: &str, hash: &str) -> Result<String, String> {
    if folder.len() < 8 || hash.len() < 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("mod folder '{folder}' is too short to stage beside itself"));
    }
    Ok(format!("r{hash:0<width$}", width = folder.len()).chars().take(folder.len()).collect())
}

fn replace_all(data: &mut [u8], from: &[u8], to: &[u8]) {
    let mut at = 0;
    while let Some(i) = data[at..].windows(from.len()).position(|w| w == from) {
        data[at + i..at + i + to.len()].copy_from_slice(to);
        at += i + to.len();
    }
}

/// Writes `files` (name and content, as in `Content/Mods/<id>/`) under a folder of their own in
/// `mods_dir`. Class references keep naming the loaded mod; textures and other plain assets name
/// the staged copy, so a changed icon is a new texture.
pub fn stage(mods_dir: &Path, id: u64, folder: &str, hash: &str, files: &[(String, Vec<u8>)]) -> Result<Staged, String> {
    let staged_folder = stage_folder(folder, hash)?;
    if let Some((name, _)) = files.iter().find(|(n, _)| n.ends_with(".umap") || n.contains(['/', '\\'])) {
        return Err(format!("{name}: only a flat mod of assets reloads in place"));
    }
    let assets: Vec<(&str, &Vec<u8>)> = files.iter().filter_map(|(n, b)| Some((n.strip_suffix(".uasset")?, b))).collect();
    let has_class = |b: &[u8]| b.windows(CLASS_KIND.len()).any(|w| w == CLASS_KIND);
    let (classes, plain): (Vec<_>, Vec<_>) = assets.iter().copied().partition(|(_, b)| has_class(b));
    let dir = mods_dir.join(&staged_folder);
    // Maps on one machine share `Content/Mods`: another may be loading the same staged file.
    let write = |name: &str, body: &[u8]| {
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, dir.join(name))).map_err(|e| format!("stage {name}: {e}"))
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("stage {}: {e}", dir.display()))?;
    write(STAGE_MARK, &[])?;
    for (stem, body) in &assets {
        let name = format!("{stem}.uasset");
        let mut body = (*body).clone();
        for (other, _) in plain.iter().filter(|(o, _)| o != stem) {
            // Names in a cooked file end in NUL, so T_Book never matches T_Book2.
            replace_all(&mut body, format!("/Game/Mods/{folder}/{other}\0").as_bytes(), format!("/Game/Mods/{staged_folder}/{other}\0").as_bytes());
        }
        // Already there from an earlier try, and the game may have it open.
        if std::fs::read(dir.join(&name)).is_ok_and(|have| have == body) {
            continue;
        }
        write(&name, &body)?;
    }
    Ok(Staged {
        folder: staged_folder,
        live_folders: vec![folder.to_string(), id.to_string()],
        classes: classes.iter().map(|(s, _)| (*s).to_string()).collect(),
    })
}

/// Reads `Content/Mods/<id>/` for [`stage`].
pub fn read_mod(mods_dir: &Path, id: u64) -> Result<Vec<(String, Vec<u8>)>, String> {
    let dir = mods_dir.join(id.to_string());
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for path in entries.flatten().map(|e| e.path()) {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if path.is_dir() {
            return Err(format!("{name}/: only a flat mod of assets reloads in place"));
        }
        out.push((name, std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?));
    }
    out.sort();
    Ok(out)
}

/// The cooked folder name: the first string of `mod.info`.
pub fn cooked_folder(files: &[(String, Vec<u8>)]) -> Option<String> {
    let info = &files.iter().find(|(n, _)| n == "mod.info")?.1;
    let (len, rest) = info.split_first_chunk::<4>()?;
    let text = rest.get(..usize::try_from(i32::from_le_bytes(*len)).ok()?)?.strip_suffix(&[0])?;
    let ok = !text.is_empty() && text.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    ok.then(|| String::from_utf8_lossy(text).into_owned())
}

/// Removes folders staged at least `age` ago. A client only does so at start-up: a texture in use
/// reads its larger sizes from the staged file for as long as the game runs.
pub fn remove_stages(mods_dir: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(mods_dir) else { return };
    let old = |p: &PathBuf| {
        let made = std::fs::metadata(p.join(STAGE_MARK)).and_then(|m| m.modified()).ok();
        made.is_some_and(|t| t.elapsed().unwrap_or_default() >= age)
    };
    let stages: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(old).collect();
    for dir in stages {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Where one mod stands: what is on disk against what the running game shows.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    NotLoaded,
    Current,
    Reload,
}

/// `shown` is the content the game shows, `None` when nothing recorded it (then a reload compares
/// every value and changes only what differs).
pub fn step(loaded: bool, shown: Option<&str>, disk: &str) -> Step {
    match shown {
        _ if !loaded => Step::NotLoaded,
        Some(s) if s == disk => Step::Current,
        _ => Step::Reload,
    }
}

#[cfg(test)]
mod tests;
