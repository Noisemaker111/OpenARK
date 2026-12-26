//! The reload against engine objects laid out in memory as Unreal lays them out.
use super::*;
use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Default)]
struct World {
    blocks: Vec<Vec<u64>>,
    names: Vec<String>,
    paths: HashMap<String, usize>,
    in_package: HashMap<usize, Vec<usize>>,
    of_class: HashMap<usize, Vec<usize>>,
}

thread_local!(static WORLD: RefCell<World> = RefCell::new(World::default()));

fn world<R>(f: impl FnOnce(&mut World) -> R) -> R {
    WORLD.with(|w| f(&mut w.borrow_mut()))
}
fn alloc(bytes: usize) -> usize {
    let mut block = vec![0u64; bytes.div_ceil(8)];
    let at = block.as_mut_ptr() as usize;
    world(|w| w.blocks.push(block));
    at
}
fn put<T: Copy>(at: usize, off: usize, v: T) {
    assert!(GamePtr::<u8>::new(at).unwrap().write_at(off, v));
}
fn text(at: *const WideChar) -> String {
    let unit = |i: usize| u32::from(read::<WideChar>(at as usize, i * size_of::<WideChar>()).unwrap());
    (0..).map(unit).take_while(|&c| c != 0).filter_map(char::from_u32).collect()
}
fn name_text(at: usize) -> String {
    let i = number(at, 0);
    world(|w| w.names.get(i).cloned().unwrap_or_default())
}
fn object(size: usize, class: usize, name: &str, outer: usize) -> usize {
    let o = alloc(size);
    let i = world(|w| {
        w.names.push(name.into());
        w.names.len() - 1
    });
    put(o, OBJ_CLASS, class);
    put(o, OBJ_NAME, i as i32);
    put(o, OBJ_OUTER, outer);
    o
}
extern "C" fn load_package(_: usize, name: *const WideChar, _: u32) -> usize {
    let path = text(name);
    world(|w| w.paths.get(&path).copied().unwrap_or(0))
}
extern "C" fn find_object(_: usize, _: usize, name: *const WideChar, _: bool) -> usize {
    load_package(0, name, 0)
}
fn fill(out: *mut Objects, objs: &[usize]) {
    let data = alloc(objs.len().max(1) * 8);
    objs.iter().enumerate().for_each(|(i, &o)| put(data, i * 8, o));
    put(out as usize, 0, Objects { data, num: objs.len() as i32, max: objs.len() as i32 });
}
extern "C" fn with_outer(package: usize, out: *mut Objects, _: bool, _: u32) {
    fill(out, &world(|w| w.in_package.get(&package).cloned().unwrap_or_default()));
}
extern "C" fn of_class(class: usize, out: *mut Objects, _: bool, _: u32) {
    fill(out, &world(|w| w.of_class.get(&class).cloned().unwrap_or_default()));
}
extern "C" fn free(_: usize) {}
extern "C" fn same8(_: usize, a: usize, b: usize, _: u32) -> bool {
    read::<u64>(a, 0) == read::<u64>(b, 0)
}
extern "C" fn copy8(_: usize, to: usize, from: usize, n: i32) {
    assert_eq!(n, 1);
    put(to, 0, read::<u64>(from, 0).unwrap());
}

const ENGINE: Engine = Engine { load_package, find_object, objects_with_outer: with_outer, objects_of_class: of_class, free, object_class: 0, name_text };
const WEIGHT: usize = 0x100;
const ICON: usize = 0x108;
const OLD_ICON: usize = 0;
/// Parents only have to be equal or not.
const PARENT: usize = 0;

struct Class {
    class: usize,
    cdo: usize,
    package: usize,
}

/// `<stem>_C` in `/Game/Mods/<folder>/<stem>` with a weight, an icon and one function.
fn class(folder: &str, stem: &str, parent: usize, weight: u64, code: &'static [u8]) -> Class {
    let package = object(0x40, 0, stem, 0);
    let class = object(0x200, object(0x40, 0, "BlueprintGeneratedClass", 0), &format!("{stem}_C"), package);
    let table = alloc(100 * 8);
    put(table, IDENTICAL_SLOT * 8, same8 as IdenticalFn);
    put(table, COPY_VALUES_SLOT * 8, copy8 as CopyValuesFn);
    let prop = |kind: &str, name: &str, at: usize, next: usize| {
        let p = object(0x80, object(0x40, 0, kind, 0), name, class);
        put(p, 0, table);
        put(p, PROP_ARRAY_DIM, 1i32);
        put(p, PROP_ELEMENT_SIZE, 8i32);
        put(p, PROP_OFFSET, at as i32);
        put(p, PROP_LINK_NEXT, next);
        p
    };
    let props = prop("FloatProperty", "BaseItemWeight", WEIGHT, prop("ObjectProperty", "ItemIcon", ICON, 0));
    let func = object(0x80, object(0x40, 0, "Function", 0), "ExecuteUbergraph", class);
    put(func, STRUCT_SCRIPT, code.as_ptr());
    put(func, STRUCT_SCRIPT + ARRAY_NUM, code.len() as i32);
    put(class, STRUCT_SUPER, parent);
    put(class, STRUCT_SIZE, 0x110i32);
    put(class, STRUCT_CHILDREN, func);
    put(class, STRUCT_PROPERTY_LINK, props);
    let cdo = instance(class, weight);
    put(class, CLASS_CDO, cdo);
    world(|w| {
        w.paths.insert(format!("/Game/Mods/{folder}/{stem}"), package);
        w.paths.insert(format!("/Game/Mods/{folder}/{stem}.{stem}_C"), class);
        w.in_package.insert(package, vec![class, cdo, func]);
    });
    Class { class, cdo, package }
}
fn instance(class: usize, weight: u64) -> usize {
    let o = object(0x110, class, "Item", 0);
    put(o, WEIGHT, weight);
    put(o, ICON, OLD_ICON);
    world(|w| w.of_class.entry(class).or_default().push(o));
    o
}
fn staged(stems: &[&str]) -> Staged {
    Staged { folder: "new".into(), live_folders: vec!["Books".into(), "95".into()], classes: stems.iter().map(|s| (*s).to_string()).collect() }
}
fn weight(o: usize) -> u64 {
    read(o, WEIGHT).unwrap()
}

#[test]
fn a_changed_default_reaches_the_class_and_live_objects_but_not_an_objects_own_value() {
    let live = class("Books", "Book", PARENT, 5, b"x");
    class("new", "Book", PARENT, 7, b"x");
    let (held, own) = (instance(live.class, 5), instance(live.class, 99));
    let r = reload(&ENGINE, &staged(&["Book"])).unwrap();
    assert_eq!(r, Report { changed: vec!["Book.BaseItemWeight".into()], objects: 1, new_classes: vec![], rebuild: false });
    assert_eq!([weight(live.cdo), weight(held), weight(own)], [7, 7, 99]);
    assert_eq!(pointer(held, OBJ_CLASS), live.class, "the item keeps its class");
    assert_eq!(reload(&ENGINE, &staged(&["Book"])).unwrap(), Report::default(), "a second time changes nothing");
}

#[test]
fn a_new_icon_is_the_staged_texture() {
    let live = class("95", "Book", PARENT, 5, b"x");
    let new = class("new", "Book", PARENT, 5, b"x");
    let texture = object(0x40, 0, "T_Book", object(0x40, 0, "T_Book", 0));
    put(new.cdo, ICON, texture);
    let held = instance(live.class, 5);
    assert_eq!(reload(&ENGINE, &staged(&["Book"])).unwrap().changed, ["Book.ItemIcon"]);
    assert_eq!(pointer(held, ICON), texture);

    put(new.cdo, ICON, new.class);
    assert!(reload(&ENGINE, &staged(&["Book"])).unwrap_err().contains("its own class"));
    assert_eq!(pointer(held, ICON), texture);
}

#[test]
fn only_changed_lists_or_a_new_class_rebuild_the_games_data() {
    let data = object(0x200, 0, "PrimalGameData", 0);
    let live = class("95", "Lists", data, 1, b"x");
    class("new", "Lists", data, 2, b"x");
    class("new", "Added", PARENT, 1, b"x");
    let merged = instance(live.class, 1);
    let r = reload(&ENGINE, &staged(&["Lists", "Added"])).unwrap();
    assert!(r.rebuild);
    assert_eq!((r.new_classes, r.objects), (vec!["Added".to_string()], 0));
    assert_eq!([weight(live.cdo), weight(merged)], [2, 1], "the rebuild replaces the merged data");
}

#[test]
fn one_class_that_changed_shape_refuses_the_whole_update_untouched() {
    let live = class("Books", "Book", PARENT, 5, b"x");
    class("new", "Book", PARENT, 7, b"x");
    class("Books", "Coded", PARENT, 5, b"x");
    class("new", "Coded", PARENT, 5, b"y");
    assert!(reload(&ENGINE, &staged(&["Book", "Coded"])).unwrap_err().contains("Coded changed shape"));
    assert_eq!(weight(live.cdo), 5);

    class("Books", "Moved", PARENT, 5, b"x");
    class("new", "Moved", object(0x200, 0, "Other", 0), 5, b"x");
    assert!(reload(&ENGINE, &staged(&["Moved"])).unwrap_err().contains("changed shape"));

    class("Books", "Parts", PARENT, 5, b"x");
    let parts = class("new", "Parts", PARENT, 5, b"x");
    let mesh = object(0x40, 0, "Mesh", parts.cdo);
    world(|w| w.in_package.get_mut(&parts.package).unwrap().push(mesh));
    assert!(reload(&ENGINE, &staged(&["Parts"])).unwrap_err().contains("components"));
    assert!(reload(&ENGINE, &staged(&["Missing"])).unwrap_err().contains("could not load"));
}

#[test]
fn stages_the_real_dino_books_with_their_own_textures_and_the_loaded_classes() {
    const ID: u64 = 999_000_095;
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ark-render/tools/mod/spell-book/dist");
    let files = read_mod(&dist, ID).unwrap();
    let folder = cooked_folder(&files).unwrap();
    assert_eq!(folder, "OpenARKSpellBook");
    let mods = std::env::temp_dir().join(format!("openark-mod-reload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&mods);
    let hash = "0123456789abcdef0123456789abcdef";
    let s = stage(&mods, ID, &folder, hash, &files).unwrap();
    assert_eq!(s.folder, "r0123456789abcde");
    assert_eq!(s.classes.len(), 7, "{:?}", s.classes);
    let file = |stem: &str| std::fs::read(mods.join(&s.folder).join(format!("{stem}.uasset"))).unwrap();
    let has = |b: &[u8], t: &str| b.windows(t.len()).any(|w| w == t.as_bytes());
    let book = file("PrimalItem_DinoBook_Metal");
    assert!(has(&book, "/Game/Mods/r0123456789abcde/T_DinoTome_Metal\0"));
    assert!(!has(&book, "/Game/Mods/OpenARKSpellBook/T_"));
    assert!(has(&file("EngramEntry_DinoBook_Metal"), "/Game/Mods/OpenARKSpellBook/PrimalItem_DinoBook_Metal\0"), "the engram still makes the loaded item");
    assert_eq!(stage(&mods, ID, &folder, hash, &files).unwrap(), s);
    std::fs::create_dir_all(mods.join("731604991")).unwrap();
    remove_stages(&mods, Duration::from_secs(3600));
    assert!(mods.join(&s.folder).exists(), "one another map may be loading stays");
    remove_stages(&mods, Duration::ZERO);
    assert!(!mods.join(&s.folder).exists() && mods.join("731604991").exists());
    let _ = std::fs::remove_dir_all(&mods);
}

#[test]
fn a_reload_is_due_only_for_a_loaded_mod_whose_content_differs() {
    assert_eq!(step(false, None, "b"), Step::NotLoaded);
    assert_eq!(step(true, Some("a"), "a"), Step::Current);
    assert_eq!(step(true, Some("a"), "b"), Step::Reload);
    assert_eq!(step(true, None, "b"), Step::Reload);
    assert!(stage_folder("Short", "0123456789abcdef").is_err());
    assert_eq!(stage_folder("OpenARKSpellBook", "ffffffffffffffffffffffff").unwrap().len(), 16);
}
