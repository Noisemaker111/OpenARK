//! In-process RCON command emulator and UE4 `StaticExec` output capture device (`rcon-exec.req`).
use ark_server_abi::offsets::{BOOL_BYTE_MASK, BOOL_BYTE_OFFSET, CLASS_CDO, OBJ_CLASS, STATIC_EXEC, WILD_TEAM_MAX};
use ark_server_abi::reflect;
use ark_server_abi::ue::to_wide;
use ark_server_abi::world::{for_each_actor, game_world, load_class};
use std::collections::HashMap;

/// Linux Itanium vtable for `FOutputDevice` (Windows 5-slot vtable + second deleting destructor).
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

pub struct CachedClass {
    pub class_name: String,
    pub is_dino: bool,
    pub is_structure: bool,
    pub is_zone: bool,
    pub pending_kill: Option<(usize, u8)>,
    pub is_dead: Option<(usize, u8)>,
    pub stasised: Option<(usize, u8)>,
    pub team_off: Option<usize>,
    pub status_off: Option<usize>,
    pub zone_enabled: Option<(usize, u8)>,
    pub zone_desired_off: Option<usize>,
    pub zone_spawned_off: Option<usize>,
}

fn classify(cache: &mut HashMap<usize, CachedClass>, actor: usize) -> &CachedClass {
    let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
    cache.entry(cls).or_insert_with(|| {
        let bool_of = |f: &str| {
            reflect::find_prop_ci(actor, f).map(|(p, _, off, _)| {
                let boff = unsafe { *((p + BOOL_BYTE_OFFSET) as *const u8) } as usize;
                let mask = unsafe { *((p + BOOL_BYTE_MASK) as *const u8) };
                (off + boff, mask)
            })
        };
        let off_of = |f: &str| reflect::find_prop_ci(actor, f).map(|(_, _, off, _)| off);
        let is_dino = reflect::is_a(actor, "PrimalDinoCharacter");
        let is_structure = !is_dino && reflect::is_a(actor, "PrimalStructure");
        let is_zone = !is_dino && !is_structure && reflect::is_a(actor, "NPCZoneManager");
        CachedClass {
            class_name: reflect::class_name(actor),
            is_dino,
            is_structure,
            is_zone,
            pending_kill: bool_of("bPendingKillPending"),
            is_dead: if is_dino { bool_of("bIsDead") } else { None },
            stasised: if is_dino { bool_of("bStasised") } else { None },
            team_off: if is_dino { off_of("TargetingTeam") } else { None },
            status_off: if is_dino {
                off_of("MyCharacterStatusComponent")
            } else {
                None
            },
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

pub fn get_ptr(obj: usize, field: &str) -> Option<usize> {
    let (_, _, off, _) = reflect::find_prop_ci(obj, field)?;
    let p = unsafe { *((obj + off) as *const usize) };
    (p != 0).then_some(p)
}

pub fn exec_command(cls_cache: &mut HashMap<usize, CachedClass>, cmd: &str, game_mode: usize) -> String {
    let world = game_world();
    let trimmed = cmd.trim();
    let mut parts = trimmed.split_whitespace();
    let verb = parts.next().unwrap_or("").to_ascii_lowercase();
    let arg1 = parts.next().unwrap_or("");
    let arg2 = parts.next().unwrap_or("");

    match verb.as_str() {
        "listplayers" => {
            if let Some(gs) = get_ptr(game_mode, "GameState")
                && let Some((_, _, off, _)) = reflect::find_prop_ci(gs, "PlayerArray")
            {
                let data = unsafe { *((gs + off) as *const *const usize) };
                let num = unsafe { *((gs + off + 8) as *const i32) };
                if !data.is_null() && num > 0 {
                    let mut out = Vec::new();
                    for i in 0..num.min(256) as usize {
                        let ps = unsafe { *data.add(i) };
                        let name = reflect::read_prop_string(ps, "PlayerName").unwrap_or_default();
                        out.push(format!("{i}. {name}"));
                    }
                    return out.join("\n");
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
                let nm = reflect::obj_name(a);
                let mut extra = String::new();
                if meta.is_dino {
                    let team = meta.team_off.map(|o| unsafe { *((a + o) as *const i32) }).unwrap_or(0);
                    let lvl = meta
                        .status_off
                        .map(|o| unsafe { *((a + o) as *const usize) })
                        .filter(|&sc| sc != 0)
                        .and_then(|sc| {
                            let scls = unsafe { *((sc + OBJ_CLASS) as *const usize) };
                            let loff = *status_lvl_off.entry(scls).or_insert_with(|| {
                                reflect::find_prop_ci(sc, "BaseCharacterLevel").map(|(_, _, o, _)| o)
                            });
                            loff.map(|o| unsafe { *((sc + o) as *const i32) })
                        })
                        .unwrap_or(1);
                    let st = read_bool_spec(a, meta.stasised);
                    extra = format!(" team={team} lvl={lvl} stasised={st}");
                } else if meta.is_zone {
                    let en = meta.zone_enabled.map_or(true, |s| read_bool_spec(a, Some(s)));
                    let des = meta
                        .zone_desired_off
                        .map(|o| unsafe { *((a + o) as *const i32) })
                        .unwrap_or(0);
                    let sp = meta
                        .zone_spawned_off
                        .map(|o| unsafe { *((a + o) as *const i32) })
                        .unwrap_or(0);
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
                if let Some(val) = reflect::read_prop_string(a, arg2) {
                    lines.push(format!("{}.{} = {}", reflect::obj_name(a), arg2, val));
                }
            });
            if lines.is_empty() && arg1.starts_with('/') {
                if let Ok(cls) = load_class(arg1) {
                    let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                    if let Some(val) = reflect::read_prop_string(cdo, arg2) {
                        lines.push(format!("CDO({}).{} = {}", reflect::obj_name(cdo), arg2, val));
                    }
                }
            }
            if !lines.is_empty() {
                return lines.join("\n");
            }
        }
        _ => {}
    }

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
