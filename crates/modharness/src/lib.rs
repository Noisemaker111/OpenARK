//! In-process test & reflection harness for warm ARK Linux testmaps (`libmodharness.so`).
//!
//! Loaded automatically by `libarkfix.so` via `ARKFIX_LIVEMODS` (hot-reloaded within 0.5 s
//! whenever the `.so` changes, with zero server restart). Runs on the game thread and serves:
//! - `rcon-exec.req` -> `rcon-exec.res`: real output for `GetAllState`, `GetAll`, `ListDinos`,
//!   `GetAllNumbers`, `ListPlayers`, and any UE4 `StaticExec` / `UGameEngine::Exec` command.
//! - `modtest.req` -> `modtest.res`: scripted mod tests in milliseconds (live mount/reload via
//!   `LoadGameMods`, `UPrimalGameData` inspection, `StaticLoadClass` + CDO reflection,
//!   `UWorld::SpawnActor` + live dino/status reflection + cleanup, wild dino census).
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// Verified Linux ShooterGameServer addresses (from /srv/ark/ShooterGameServer.map + ELF bytes).
const NAMES_PTR: usize = 0x5956f30;
const GENGINE: usize = 0x59958f8;
const ACTIVE_MODS: usize = 0x5957488;
const FMODINFO_SIZE: usize = 0x30;
const GET_GAME_WORLD: usize = 0x2630050;
const SUBSYSTEM_GET: usize = 0x827230;
const SET_MODS: usize = 0x1caeeb0;
const FMEMORY_FREE: usize = 0x1af8e30;
const LOAD_GAME_MODS: usize = 0xe015a0;
const STEAM_CONVERT_IDS: usize = 0x351b6b0;
const LOAD_INSTALLED_MODS: usize = 0x3527b30;
const STATIC_EXEC: usize = 0x1d155d0;
const STATIC_LOAD_CLASS: usize = 0x1d4e950;
const STATIC_FIND_OBJECT: usize = 0x1d4b6f0;
const SPAWN_ACTOR: usize = 0x26f4d40;
const DESTROY_ACTOR: usize = 0x26f5310;
const RESET_LOADERS: usize = 0x1cdf710;
const UOBJECT_RENAME: usize = 0x1d0e920;
/// `FName::FName(FName* out, const char*, EFindName, bool)`, as in crates/livemods/src/mount.rs.
const FNAME_INIT_ANSI: usize = 0x1c89460;

const SLOT_LOAD_GAME_MODS: usize = 0x238;
const SLOT_POST_LOADED_MODS: usize = 0x240;
const SLOT_CONVERT_IDS: usize = 0x18;
const SUBSYSTEM_WORKSHOP: usize = 0x108;

const OBJ_CLASS: usize = 0x10;
const OBJ_NAME: usize = 0x18;
const STRUCT_SUPER: usize = 0x30;
const STRUCT_PROPERTY_LINK: usize = 0x60;
const CLASS_CDO: usize = 0xf8;
const FIELD_NAME: usize = 0x18;
const PROP_ARRAY_DIM: usize = 0x30;
const PROP_OFFSET: usize = 0x4c;
const PROP_LINK_NEXT: usize = 0x50;
const BOOL_BYTE_OFFSET: usize = 0x71;
const BOOL_BYTE_MASK: usize = 0x72;
const WORLD_LEVELS: usize = 0x270;
const LEVEL_ACTORS: usize = 0x88;

const WILD_TEAM_MAX: i32 = 50_000;

#[repr(C)]
struct TArray<T> {
    data: *mut T,
    num: i32,
    max: i32,
}

#[repr(C)]
struct SharedPtr {
    obj: usize,
    rc: *mut i32,
}

#[repr(C)]
struct FVector {
    x: f32,
    y: f32,
    z: f32,
}

#[repr(C)]
struct FRotator {
    pitch: f32,
    yaw: f32,
    roll: f32,
}

/// Verified from ShooterGameServer.pdb (`FActorSpawnParameters`, 72 bytes).
#[repr(C)]
struct FActorSpawnParameters {
    name: [i32; 2],           // +0x00
    template: usize,          // +0x08
    owner: usize,             // +0x10
    instigator: usize,        // +0x18
    override_level: usize,    // +0x20
    flags: u32,               // +0x28: bit0=bNoCollisionFail, bit2=bNoFail
    extra_spawn_data: i32,    // +0x2c
    object_flags: u32,        // +0x30
    _pad34: u32,              // +0x34
    attach_comp: usize,       // +0x38
    attach_bone: [i32; 2],    // +0x40
}

/// Linux Itanium vtable for `FOutputDevice` (verified against Windows 5-slot PDB vtable + 2nd dtor).
#[repr(C)]
struct OutputDeviceVtable {
    dtor_complete: extern "C" fn(*mut CaptureOutputDevice),
    dtor_deleting: extern "C" fn(*mut CaptureOutputDevice),
    serialize: extern "C" fn(*mut CaptureOutputDevice, *const u32, u8, *const i32),
    flush: extern "C" fn(*mut CaptureOutputDevice),
    tear_down: extern "C" fn(*mut CaptureOutputDevice),
    can_be_used_on_any_thread: extern "C" fn(*const CaptureOutputDevice) -> bool,
}

#[repr(C)]
struct CaptureOutputDevice {
    vtable: *const OutputDeviceVtable,
    b_suppress_event_tag: bool,
    b_auto_emit_line_terminator: bool,
    _pad: [u8; 6],
    lines: Vec<String>,
}

extern "C" fn od_noop(_: *mut CaptureOutputDevice) {}
extern "C" fn od_any_thread(_: *const CaptureOutputDevice) -> bool {
    false
}
extern "C" fn od_serialize(this: *mut CaptureOutputDevice, msg: *const u32, _verb: u8, _cat: *const i32) {
    if this.is_null() || msg.is_null() {
        return;
    }
    let mut s = String::new();
    for i in 0..8192 {
        let c = unsafe { *msg.add(i) };
        if c == 0 {
            break;
        }
        if let Some(ch) = char::from_u32(c) {
            s.push(ch);
        }
    }
    let dev = unsafe { &mut *this };
    if dev.lines.len() < 4000 {
        dev.lines.push(s);
    }
}

static OUTPUT_VTABLE: OutputDeviceVtable = OutputDeviceVtable {
    dtor_complete: od_noop,
    dtor_deleting: od_noop,
    serialize: od_serialize,
    flush: od_noop,
    tear_down: od_noop,
    can_be_used_on_any_thread: od_any_thread,
};

impl CaptureOutputDevice {
    fn new() -> Self {
        Self {
            vtable: &OUTPUT_VTABLE,
            b_suppress_event_tag: true,
            b_auto_emit_line_terminator: true,
            _pad: [0; 6],
            lines: Vec::new(),
        }
    }
}

struct HarnessState {
    dir: PathBuf,
    announced: bool,
    reload_seq: u64,
    cls_cache: HashMap<usize, CachedClass>,
}

thread_local! {
    static STATE: RefCell<Option<HarnessState>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_tick_v2(dir: *const c_char, game_mode: usize) {
    if dir.is_null() {
        return;
    }
    let Ok(d) = unsafe { CStr::from_ptr(dir) }.to_str() else { return };
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = guard.get_or_insert_with(|| HarnessState {
            dir: PathBuf::from(d),
            announced: false,
            reload_seq: 0,
            cls_cache: HashMap::with_capacity(512),
        });
        if !st.announced {
            st.announced = true;
            let info = format!(
                "{{\"pid\":{},\"ts\":{},\"version\":\"modharness-1\"}}\n",
                std::process::id(),
                now_unix()
            );
            let _ = write_atomic(&st.dir.join("rcon-exec.ready"), &info);
            let _ = write_atomic(&st.dir.join("modharness.ready"), &info);
            eprintln!("modharness: ready in {} (pid {})", st.dir.display(), std::process::id());
        }
        handle_rcon_exec(st, game_mode);
        handle_modtest(st, game_mode);
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_command_v2(_pc: usize, _text: *const u8) -> bool {
    false
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn write_atomic(path: &Path, body: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

fn to_wide(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).chain([0]).collect()
}

fn fname_text(index: i32) -> Option<String> {
    if index < 0 {
        return None;
    }
    let table = unsafe { *(NAMES_PTR as *const *const *const usize) };
    if table.is_null() {
        return None;
    }
    let chunk = unsafe { *table.add(index as usize >> 14) };
    if chunk.is_null() {
        return None;
    }
    let entry = unsafe { *chunk.add(index as usize & 0x3fff) };
    if entry == 0 {
        return None;
    }
    let wide = unsafe { *(entry as *const i32) } & 1 != 0;
    let mut s = String::new();
    for i in 0..256 {
        let c = if wide {
            unsafe { *((entry + 0x10) as *const u32).add(i) }
        } else {
            unsafe { *((entry + 0x10) as *const u8).add(i) as u32 }
        };
        if c == 0 {
            break;
        }
        s.push(char::from_u32(c)?);
    }
    Some(s)
}

fn obj_name(obj: usize) -> String {
    if obj == 0 {
        return String::new();
    }
    let idx = unsafe { *((obj + OBJ_NAME) as *const i32) };
    let num = unsafe { *((obj + OBJ_NAME + 4) as *const i32) };
    let base = fname_text(idx).unwrap_or_default();
    if num > 0 { format!("{base}_{}", num - 1) } else { base }
}

fn class_name(obj: usize) -> String {
    if obj == 0 {
        return String::new();
    }
    let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    if cls == 0 {
        return String::new();
    }
    fname_text(unsafe { *((cls + OBJ_NAME) as *const i32) }).unwrap_or_default()
}

fn is_a(obj: usize, target: &str) -> bool {
    if obj == 0 {
        return false;
    }
    let mut cur = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    for _ in 0..64 {
        if cur == 0 {
            return false;
        }
        if fname_text(unsafe { *((cur + OBJ_NAME) as *const i32) }).as_deref() == Some(target) {
            return true;
        }
        cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
    }
    false
}

fn find_prop(obj: usize, field: &str) -> Option<(usize, String, usize, i32)> {
    if obj == 0 {
        return None;
    }
    let class = unsafe { *((obj + OBJ_CLASS) as *const usize) };
    if class == 0 {
        return None;
    }
    let mut p = unsafe { *((class + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..8192 {
        if p == 0 {
            return None;
        }
        if fname_text(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref().is_some_and(|n| n.eq_ignore_ascii_case(field)) {
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) };
            if off >= 0 {
                return Some((p, class_name(p), off as usize, dim.max(1)));
            }
            return None;
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    None
}

fn read_fstring_at(addr: usize) -> String {
    let data = unsafe { *(addr as *const *const u32) };
    let num = unsafe { *((addr + 8) as *const i32) };
    if data.is_null() || num <= 1 || num > 8192 {
        return String::new();
    }
    (0..(num - 1) as usize).filter_map(|i| char::from_u32(unsafe { *data.add(i) })).collect()
}

/// Reads ANY reflected UE4 property on `obj` as a human-readable string (supports arrays and bool bitfields).
fn read_prop_string(obj: usize, field: &str) -> Option<String> {
    let (prop, pclass, off, dim) = find_prop(obj, field)?;
    let addr = obj + off;
    match pclass.as_str() {
        "FloatProperty" => {
            if dim > 1 {
                let vals: Vec<String> = (0..dim.min(16) as usize)
                    .map(|i| format!("{:.3}", unsafe { *((addr + i * 4) as *const f32) }))
                    .collect();
                Some(format!("[{}]", vals.join(", ")))
            } else {
                Some(format!("{:.4}", unsafe { *(addr as *const f32) }))
            }
        }
        "DoubleProperty" => Some(format!("{:.4}", unsafe { *(addr as *const f64) })),
        "IntProperty" => Some(format!("{}", unsafe { *(addr as *const i32) })),
        "UInt32Property" => Some(format!("{}", unsafe { *(addr as *const u32) })),
        "UInt16Property" => Some(format!("{}", unsafe { *(addr as *const u16) })),
        "Int16Property" => Some(format!("{}", unsafe { *(addr as *const i16) })),
        "Int64Property" => Some(format!("{}", unsafe { *(addr as *const i64) })),
        "ByteProperty" => Some(format!("{}", unsafe { *(addr as *const u8) })),
        "BoolProperty" => {
            let boff = unsafe { *((prop + BOOL_BYTE_OFFSET) as *const u8) } as usize;
            let mask = unsafe { *((prop + BOOL_BYTE_MASK) as *const u8) };
            Some(if (unsafe { *((addr + boff) as *const u8) } & mask) != 0 { "true".into() } else { "false".into() })
        }
        "StrProperty" => Some(read_fstring_at(addr)),
        "NameProperty" => {
            let idx = unsafe { *(addr as *const i32) };
            Some(fname_text(idx).unwrap_or_else(|| "None".into()))
        }
        "ObjectProperty" | "ClassProperty" | "AssetClassProperty" => {
            let ptr = unsafe { *(addr as *const usize) };
            if ptr == 0 {
                Some("None".into())
            } else {
                Some(format!("{} ({})", obj_name(ptr), class_name(ptr)))
            }
        }
        "ArrayProperty" => {
            let num = unsafe { *((addr + 8) as *const i32) };
            Some(format!("TArray(len={})", num.max(0)))
        }
        other => Some(format!("<{other} @+{off:#x}>")),
    }
}

fn get_ptr(obj: usize, field: &str) -> Option<usize> {
    let (_, _, off, _) = find_prop(obj, field)?;
    let p = unsafe { *((obj + off) as *const usize) };
    (p != 0).then_some(p)
}

fn game_world() -> usize {
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(GET_GAME_WORLD) };
    f(engine)
}

fn root_uobject_class() -> usize {
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let mut cur = unsafe { *((engine + OBJ_CLASS) as *const usize) };
    for _ in 0..32 {
        let super_cls = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        if super_cls == 0 {
            return cur;
        }
        cur = super_cls;
    }
    cur
}

fn active_primal_game_data() -> usize {
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return 0;
    }
    let Some(singleton) = get_ptr(engine, "GameSingleton") else { return 0 };
    get_ptr(singleton, "PrimalGameDataOverride")
        .or_else(|| get_ptr(singleton, "PrimalGameData"))
        .unwrap_or(0)
}

fn active_mod_ids() -> Vec<u64> {
    let a = unsafe { &*(ACTIVE_MODS as *const TArray<u8>) };
    (0..a.num.max(0) as usize)
        .map(|i| unsafe { *(a.data.add(i * FMODINFO_SIZE) as *const u64) })
        .collect()
}

fn for_each_actor(world: usize, mut f: impl FnMut(usize)) {
    if world == 0 {
        return;
    }
    let ldata = unsafe { *((world + WORLD_LEVELS) as *const *const usize) };
    let lnum = unsafe { *((world + WORLD_LEVELS + 8) as *const i32) };
    if ldata.is_null() || lnum <= 0 || lnum > 4096 {
        return;
    }
    for li in 0..lnum as usize {
        let level = unsafe { *ldata.add(li) };
        if level == 0 {
            continue;
        }
        let adata = unsafe { *((level + LEVEL_ACTORS) as *const *const usize) };
        let anum = unsafe { *((level + LEVEL_ACTORS + 8) as *const i32) };
        if adata.is_null() || anum <= 0 || anum > 2_000_000 {
            continue;
        }
        for ai in 0..anum as usize {
            let actor = unsafe { *adata.add(ai) };
            if actor != 0 {
                f(actor);
            }
        }
    }
}

struct CachedClass {
    class_name: String,
    is_dino: bool,
    is_structure: bool,
    is_zone: bool,
    pending_kill: Option<(usize, u8)>,
    is_dead: Option<(usize, u8)>,
    stasised: Option<(usize, u8)>,
    team_off: Option<usize>,
    status_off: Option<usize>,
    zone_enabled: Option<(usize, u8)>,
    zone_desired_off: Option<usize>,
    zone_spawned_off: Option<usize>,
}

fn classify(cache: &mut HashMap<usize, CachedClass>, actor: usize) -> &CachedClass {
    let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
    cache.entry(cls).or_insert_with(|| {
        let bool_of = |f: &str| {
            find_prop(actor, f).map(|(p, _, off, _)| {
                let boff = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) } as usize;
                let mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
                (off + boff, mask)
            })
        };
        let off_of = |f: &str| find_prop(actor, f).map(|(_, _, off, _)| off);
        let is_dino = is_a(actor, "PrimalDinoCharacter");
        let is_structure = !is_dino && is_a(actor, "PrimalStructure");
        let is_zone = !is_dino && !is_structure && is_a(actor, "NPCZoneManager");
        CachedClass {
            class_name: class_name(actor),
            is_dino,
            is_structure,
            is_zone,
            pending_kill: bool_of("bPendingKillPending"),
            is_dead: if is_dino { bool_of("bIsDead") } else { None },
            stasised: if is_dino { bool_of("bStasised") } else { None },
            team_off: if is_dino { off_of("TargetingTeam") } else { None },
            status_off: if is_dino { off_of("MyCharacterStatusComponent") } else { None },
            zone_enabled: if is_zone { bool_of("bEnabled") } else { None },
            zone_desired_off: if is_zone { off_of("MinDesiredNumberOfNPC") } else { None },
            zone_spawned_off: if is_zone { off_of("NumNPCSpawned") } else { None },
        }
    })
}

#[inline]
fn read_bool_spec(obj: usize, spec: Option<(usize, u8)>) -> bool {
    spec.is_some_and(|(o, m)| (unsafe { *((obj + o) as *const u8) } & m) != 0)
}

fn exec_command(cls_cache: &mut HashMap<usize, CachedClass>, cmd: &str, game_mode: usize) -> String {
    let world = game_world();
    let trimmed = cmd.trim();
    let mut parts = trimmed.split_whitespace();
    let verb = parts.next().unwrap_or("").to_ascii_lowercase();
    let arg1 = parts.next().unwrap_or("");
    let arg2 = parts.next().unwrap_or("");

    match verb.as_str() {
        "listplayers" => {
            if let Some(gs) = get_ptr(game_mode, "GameState") {
                if let Some((_, _, off, _)) = find_prop(gs, "PlayerArray") {
                    let data = unsafe { *((gs + off) as *const *const usize) };
                    let num = unsafe { *((gs + off + 8) as *const i32) };
                    if !data.is_null() && num > 0 {
                        let mut out = Vec::new();
                        for i in 0..num.min(256) as usize {
                            let ps = unsafe { *data.add(i) };
                            let name = read_prop_string(ps, "PlayerName").unwrap_or_default();
                            out.push(format!("{i}. {name}"));
                        }
                        return out.join("\n");
                    }
                }
            }
            return "No Players Connected".into();
        }
        "getallnumbers" | "getalltamesnumber" | "getallstructuresnumber" | "getallitemsnumber" => {
            let (mut wild, mut tamed, mut structs, mut actors) = (0u32, 0u32, 0u32, 0u32);
            for_each_actor(world, |a| {
                actors += 1;
                let meta = classify(cls_cache, a);
                if read_bool_spec(a, meta.pending_kill) {
                    return;
                }
                if meta.is_dino {
                    if read_bool_spec(a, meta.is_dead) {
                        return;
                    }
                    let team = meta.team_off.map(|o| unsafe { *((a + o) as *const i32) }).unwrap_or(0);
                    if team >= WILD_TEAM_MAX {
                        tamed += 1;
                    } else {
                        wild += 1;
                    }
                } else if meta.is_structure {
                    structs += 1;
                }
            });
            return match verb.as_str() {
                "getalltamesnumber" => format!("Found {tamed} tamed dinos."),
                "getallstructuresnumber" => format!("Found {structs} structures."),
                _ => format!("Wild dinos: {wild}, Tamed dinos: {tamed}, Structures: {structs}, Total actors: {actors}"),
            };
        }
        "listdinos" => {
            let filter = arg1.to_ascii_lowercase();
            let mut counts: HashMap<String, (u32, u32)> = HashMap::new();
            for_each_actor(world, |a| {
                let meta = classify(cls_cache, a);
                if !meta.is_dino || read_bool_spec(a, meta.pending_kill) || read_bool_spec(a, meta.is_dead) {
                    return;
                }
                if !filter.is_empty() && !meta.class_name.to_ascii_lowercase().contains(&filter) {
                    return;
                }
                let team = meta.team_off.map(|o| unsafe { *((a + o) as *const i32) }).unwrap_or(0);
                let e = counts.entry(meta.class_name.clone()).or_insert((0, 0));
                if team >= WILD_TEAM_MAX {
                    e.1 += 1;
                } else {
                    e.0 += 1;
                }
            });
            let mut rows: Vec<_> = counts.into_iter().collect();
            rows.sort_by(|a, b| (b.1.0 + b.1.1).cmp(&(a.1.0 + a.1.1)));
            let mut lines: Vec<String> = rows
                .into_iter()
                .take(80)
                .map(|(c, (w, t))| format!("{c}: wild={w} tamed={t}"))
                .collect();
            if lines.is_empty() {
                lines.push(format!("0 dinos matched '{filter}'"));
            }
            return lines.join("\n");
        }
        "getallstate" => {
            let filter = arg1.to_ascii_lowercase();
            if filter.is_empty() {
                let mut by_cls: HashMap<String, u32> = HashMap::new();
                for_each_actor(world, |a| {
                    let meta = classify(cls_cache, a);
                    *by_cls.entry(meta.class_name.clone()).or_insert(0) += 1;
                });
                let mut rows: Vec<_> = by_cls.into_iter().collect();
                rows.sort_by(|a, b| b.1.cmp(&a.1));
                return rows
                    .into_iter()
                    .take(40)
                    .map(|(c, n)| format!("{c}: {n}"))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            let mut lines = Vec::new();
            let mut status_lvl_off: HashMap<usize, Option<usize>> = HashMap::new();
            for_each_actor(world, |a| {
                if lines.len() >= 100 {
                    return;
                }
                let meta = classify(cls_cache, a);
                if read_bool_spec(a, meta.pending_kill) || !meta.class_name.to_ascii_lowercase().contains(&filter) {
                    return;
                }
                let nm = obj_name(a);
                let mut extra = String::new();
                if meta.is_dino {
                    let team = meta.team_off.map(|o| unsafe { *((a + o) as *const i32) }).unwrap_or(0);
                    let lvl = meta
                        .status_off
                        .map(|o| unsafe { *((a + o) as *const usize) })
                        .filter(|&sc| sc != 0)
                        .and_then(|sc| {
                            let scls = unsafe { *((sc + OBJ_CLASS) as *const usize) };
                            let loff = *status_lvl_off
                                .entry(scls)
                                .or_insert_with(|| find_prop(sc, "BaseCharacterLevel").map(|(_, _, o, _)| o));
                            loff.map(|o| unsafe { *((sc + o) as *const i32) })
                        })
                        .unwrap_or(1);
                    let st = read_bool_spec(a, meta.stasised);
                    extra = format!(" team={team} lvl={lvl} stasised={st}");
                } else if meta.is_zone {
                    let en = meta.zone_enabled.map_or(true, |s| read_bool_spec(a, Some(s)));
                    let des = meta.zone_desired_off.map(|o| unsafe { *((a + o) as *const i32) }).unwrap_or(0);
                    let sp = meta.zone_spawned_off.map(|o| unsafe { *((a + o) as *const i32) }).unwrap_or(0);
                    extra = format!(" enabled={en} desired={des} spawned={sp}");
                }
                lines.push(format!("{} {nm}{extra}", meta.class_name));
            });
            if lines.is_empty() {
                return format!("0 actors matching '{arg1}'");
            }
            return lines.join("\n");
        }
        "getall" if !arg1.is_empty() && !arg2.is_empty() => {
            let filter = arg1.to_ascii_lowercase();
            let mut lines = Vec::new();
            for_each_actor(world, |a| {
                if lines.len() >= 60 {
                    return;
                }
                let meta = classify(cls_cache, a);
                if !meta.class_name.to_ascii_lowercase().contains(&filter) {
                    return;
                }
                if let Some(val) = read_prop_string(a, arg2) {
                    lines.push(format!("{}.{} = {}", obj_name(a), arg2, val));
                }
            });
            if lines.is_empty() && arg1.starts_with('/') {
                if let Ok(cls) = load_class(arg1) {
                    let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                    if let Some(val) = read_prop_string(cdo, arg2) {
                        lines.push(format!("CDO({}).{} = {}", obj_name(cdo), arg2, val));
                    }
                }
            }
            if !lines.is_empty() {
                return lines.join("\n");
            }
        }
        _ => {}
    }

    // Fallback: call UE4's real `StaticExec(World, Cmd, &CaptureOutputDevice)`.
    let mut dev = CaptureOutputDevice::new();
    let wide = to_wide(trimmed);
    let static_exec: extern "C" fn(usize, *const u32, *mut CaptureOutputDevice) -> bool =
        unsafe { std::mem::transmute(STATIC_EXEC) };
    let handled = static_exec(world, wide.as_ptr(), &mut dev);
    if !dev.lines.is_empty() {
        return dev.lines.join("\n");
    }
    if handled {
        return "(handled by StaticExec with no output)".into();
    }
    format!("(unrecognized command '{trimmed}')")
}

fn handle_rcon_exec(st: &mut HarnessState, game_mode: usize) {
    let req_path = st.dir.join("rcon-exec.req");
    let Ok(raw) = std::fs::read_to_string(&req_path) else { return };
    let _ = std::fs::remove_file(&req_path);
    let id = json_get_str(&raw, "id").unwrap_or_default();
    let cmd = json_get_str(&raw, "cmd").unwrap_or_default();
    let t0 = Instant::now();
    let output = exec_command(&mut st.cls_cache, &cmd, game_mode);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let res = format!(
        "{{\"id\":\"{}\",\"ms\":{:.2},\"output\":\"{}\"}}\n",
        json_escape(&id),
        ms,
        json_escape(&output)
    );
    let _ = write_atomic(&st.dir.join("rcon-exec.res"), &res);
}

fn load_class(path: &str) -> Result<usize, String> {
    let base = root_uobject_class();
    if base == 0 {
        return Err("UObject::StaticClass not available".into());
    }
    let wide = to_wide(path);
    let f: extern "C" fn(usize, usize, *const u32, *const u32, u32, usize) -> usize =
        unsafe { std::mem::transmute(STATIC_LOAD_CLASS) };
    let cls = f(base, 0, wide.as_ptr(), std::ptr::null(), 0, 0);
    if cls == 0 {
        Err(format!("StaticLoadClass returned null for '{path}'"))
    } else {
        Ok(cls)
    }
}

fn unload_package_if_loaded(pkg_path: &str, seq: u64) -> bool {
    let base = root_uobject_class();
    let wide = to_wide(pkg_path);
    let find: extern "C" fn(usize, usize, *const u32, bool) -> usize = unsafe { std::mem::transmute(STATIC_FIND_OBJECT) };
    let pkg = find(base, 0, wide.as_ptr(), false);
    if pkg == 0 {
        return false;
    }
    let reset: extern "C" fn(usize) = unsafe { std::mem::transmute(RESET_LOADERS) };
    reset(pkg);
    let rename: extern "C" fn(usize, *const u32, usize, u32) -> bool = unsafe { std::mem::transmute(UOBJECT_RENAME) };
    let new_name = to_wide(&format!("ModReloaded_{seq}"));
    // REN_DontCreateRedirectors (0x10) | REN_NonTransactional (0x08) | REN_ForceNoResetLoaders (0x04)
    rename(pkg, new_name.as_ptr(), 0, 0x1c)
}

fn mount_mods(wanted: &[u64]) -> Result<f64, String> {
    let engine = unsafe { *(GENGINE as *const usize) };
    if engine == 0 {
        return Err("no engine yet".into());
    }
    let evt = unsafe { *(engine as *const usize) };
    if unsafe { *((evt + SLOT_LOAD_GAME_MODS) as *const usize) } != LOAD_GAME_MODS {
        return Err("LoadGameMods vtable slot mismatch".into());
    }
    let started = Instant::now();
    let get: extern "C" fn(*mut SharedPtr, *const u64) = unsafe { std::mem::transmute(SUBSYSTEM_GET) };
    let set_mods: extern "C" fn(*const TArray<u8>) = unsafe { std::mem::transmute(SET_MODS) };
    let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    // The default subsystem is the SteamEOSComposite wrapper, which hides FSteamWorkshop; ask
    // for "Steam" by name (as crates/livemods/src/mount.rs does).
    let fname_init: extern "C" fn(*mut u64, *const c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
    let mut steam_name = 0u64;
    fname_init(&mut steam_name, c"Steam".as_ptr(), 1, 1);
    let mut sub = SharedPtr { obj: 0, rc: std::ptr::null_mut() };
    get(&mut sub, &steam_name);
    if sub.obj == 0 {
        return Err("no Steam online subsystem".into());
    }
    let convert: extern "C" fn(usize, *const TArray<u64>, *mut TArray<u8>) =
        unsafe { std::mem::transmute(*((*(sub.obj as *const usize)) as *const usize).byte_add(SLOT_CONVERT_IDS)) };
    // Rescan Content/Mods/*.mod on every mount: LoadGameMods takes the PrimalGameData path from
    // the metadata the last scan read, so without this a rebuilt or new mod loads stale data.
    let workshop = unsafe { *((sub.obj + SUBSYSTEM_WORKSHOP) as *const usize) };
    if convert as usize != STEAM_CONVERT_IDS || workshop == 0 {
        release(&sub);
        return Err(format!("cannot rescan mods: ConvertIdsToModInfos is {:#x}, expected Steam's {STEAM_CONVERT_IDS:#x}", convert as usize));
    }
    let rescan: extern "C" fn(usize) = unsafe { std::mem::transmute(LOAD_INSTALLED_MODS) };
    rescan(workshop);
    let ids = TArray { data: wanted.as_ptr() as *mut u64, num: wanted.len() as i32, max: wanted.len() as i32 };
    let mut mods: TArray<u8> = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
    convert(sub.obj, &ids, &mut mods);
    release(&sub);
    let loaded: Vec<u64> = (0..mods.num.max(0) as usize)
        .map(|i| unsafe { *(mods.data.add(i * FMODINFO_SIZE) as *const u64) })
        .collect();
    let res = if loaded != wanted {
        let missing: Vec<String> = wanted.iter().filter(|id| !loaded.contains(id)).map(u64::to_string).collect();
        Err(format!("mod(s) not found in Content/Mods/*.mod: {}", missing.join(",")))
    } else {
        set_mods(&mods);
        let load: extern "C" fn(usize, *const TArray<u8>, bool) -> bool = unsafe { std::mem::transmute(LOAD_GAME_MODS) };
        let post: extern "C" fn(usize) = unsafe { std::mem::transmute(*((evt + SLOT_POST_LOADED_MODS) as *const usize)) };
        let ok = load(engine, &mods, false);
        post(engine);
        if ok { Ok(started.elapsed().as_secs_f64() * 1000.0) } else { Err("LoadGameMods returned false (missing or invalid PrimalGameData)".into()) }
    };
    for i in 0..mods.num.max(0) as usize {
        let title = unsafe { *(mods.data.add(i * FMODINFO_SIZE + 8) as *const usize) };
        if title != 0 {
            free(title);
        }
    }
    if !mods.data.is_null() {
        free(mods.data as usize);
    }
    res
}

fn release(sub: &SharedPtr) {
    if !sub.rc.is_null() {
        unsafe { (*(sub.rc as *const std::sync::atomic::AtomicI32)).fetch_sub(1, std::sync::atomic::Ordering::AcqRel) };
    }
}

fn handle_modtest(st: &mut HarnessState, game_mode: usize) {
    let req_path = st.dir.join("modtest.req");
    let Ok(raw) = std::fs::read_to_string(&req_path) else { return };
    let _ = std::fs::remove_file(&req_path);

    let total_t0 = Instant::now();
    let mut req_id = String::new();
    let mut steps_json = Vec::new();
    let mut all_ok = true;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (op, rest) = line.split_once(' ').unwrap_or((line, ""));
        if op == "id" {
            req_id = rest.trim().to_string();
            continue;
        }
        eprintln!("modharness: running {op} {rest}");
        let step_t0 = Instant::now();
        let outcome: Result<String, String> = match op {
            "mount" => {
                let ids: Vec<u64> = rest
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter_map(|s| s.trim().parse().ok())
                    .collect();
                mount_mods(&ids).map(|ms| format!("mounted [{}] in {ms:.1} ms", ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")))
            }
            "unload" => {
                let mut count = 0usize;
                for pkg in rest.split_whitespace() {
                    st.reload_seq += 1;
                    if unload_package_if_loaded(pkg, st.reload_seq) {
                        count += 1;
                    }
                }
                Ok(format!("unloaded {count} package(s)"))
            }
            "gamedata" => {
                let gd = active_primal_game_data();
                if gd == 0 {
                    Err("no active UPrimalGameData".into())
                } else {
                    let fields = [
                        "ModName",
                        "ModDescription",
                        "MasterItemList",
                        "EngramBlueprintClasses",
                        "AdditionalEngramBlueprintClasses",
                        "Remap_Items",
                        "Remap_NPC",
                        "Remap_NPCSpawnEntries",
                        "Remap_Engrams",
                        "AdditionalStructuresToPlace",
                        "AdditionalDefaultBuffs",
                        "DinoEntries",
                        "AdditionalDinoEntries",
                    ];
                    let mut kv = vec![
                        format!("class={}", class_name(gd)),
                        format!("active_mods=[{}]", active_mod_ids().iter().map(u64::to_string).collect::<Vec<_>>().join(",")),
                    ];
                    for f in fields {
                        if let Some(v) = read_prop_string(gd, f) {
                            kv.push(format!("{f}={v}"));
                        }
                    }
                    Ok(kv.join("; "))
                }
            }
            "inspect" => {
                let mut parts = rest.split_whitespace();
                let path = parts.next().unwrap_or("");
                let props: Vec<&str> = parts.collect();
                load_class(path).map(|cls| {
                    let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                    let mut kv = vec![format!("class={}", obj_name(cls)), format!("cdo={}", obj_name(cdo))];
                    for p in props {
                        let v = read_prop_string(cdo, p).unwrap_or_else(|| "<missing>".into());
                        kv.push(format!("{p}={v}"));
                    }
                    kv.join("; ")
                })
            }
            "spawn" => {
                let mut parts = rest.split_whitespace();
                let path = parts.next().unwrap_or("");
                let props: Vec<&str> = parts.collect();
                let world = game_world();
                if world == 0 {
                    Err("no UWorld".into())
                } else {
                    load_class(path).and_then(|cls| {
                        let loc = FVector { x: 0.0, y: 0.0, z: 25000.0 };
                        let rot = FRotator { pitch: 0.0, yaw: 0.0, roll: 0.0 };
                        let params = FActorSpawnParameters {
                            name: [0, 0],
                            template: 0,
                            owner: 0,
                            instigator: 0,
                            override_level: 0,
                            flags: 0x05, // bNoCollisionFail | bNoFail
                            extra_spawn_data: 0,
                            object_flags: 0x40, // RF_Transient
                            _pad34: 0,
                            attach_comp: 0,
                            attach_bone: [0, 0],
                        };
                        let spawn_fn: extern "C" fn(usize, usize, *const FVector, *const FRotator, *const FActorSpawnParameters) -> usize =
                            unsafe { std::mem::transmute(SPAWN_ACTOR) };
                        let actor = spawn_fn(world, cls, &loc, &rot, &params);
                        if actor == 0 {
                            return Err(format!("SpawnActor returned null for '{path}'"));
                        }
                        let mut kv = vec![format!("actor={}", obj_name(actor)), format!("class={}", class_name(actor))];
                        for p in &props {
                            let val = read_prop_string(actor, p)
                                .or_else(|| get_ptr(actor, "MyCharacterStatusComponent").and_then(|sc| read_prop_string(sc, p)))
                                .unwrap_or_else(|| "<missing>".into());
                            kv.push(format!("{p}={val}"));
                        }
                        if let Some(sc) = get_ptr(actor, "MyCharacterStatusComponent") {
                            if let Some(lvl) = read_prop_string(sc, "BaseCharacterLevel") {
                                kv.push(format!("status.BaseCharacterLevel={lvl}"));
                            }
                            if let Some(maxv) = read_prop_string(sc, "MaxStatusValues") {
                                kv.push(format!("status.MaxStatusValues={maxv}"));
                            }
                        }
                        let destroy_fn: extern "C" fn(usize, usize, bool, bool) -> bool =
                            unsafe { std::mem::transmute(DESTROY_ACTOR) };
                        let destroyed = destroy_fn(world, actor, true, false);
                        kv.push(format!("destroyed={destroyed}"));
                        Ok(kv.join("; "))
                    })
                }
            }
            "census" => Ok(exec_command(&mut st.cls_cache, &format!("listdinos {rest}"), game_mode)),
            "exec" => Ok(exec_command(&mut st.cls_cache, rest, game_mode)),
            other => Err(format!("unknown modtest op '{other}'")),
        };
        let ms = step_t0.elapsed().as_secs_f64() * 1000.0;
        let (ok, detail) = match outcome {
            Ok(d) => (true, d),
            Err(e) => {
                all_ok = false;
                (false, e)
            }
        };
        steps_json.push(format!(
            "{{\"op\":\"{}\",\"ok\":{},\"ms\":{:.2},\"detail\":\"{}\"}}",
            json_escape(op),
            ok,
            ms,
            json_escape(&detail)
        ));
    }

    let total_ms = total_t0.elapsed().as_secs_f64() * 1000.0;
    let body = format!(
        "{{\"id\":\"{}\",\"ok\":{},\"total_ms\":{:.2},\"steps\":[{}]}}\n",
        json_escape(&req_id),
        all_ok,
        total_ms,
        steps_json.join(",")
    );
    let _ = write_atomic(&st.dir.join("modtest.res"), &body);
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn json_get_str(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = json[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            return Some(out);
        }
        if c == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    None
}
