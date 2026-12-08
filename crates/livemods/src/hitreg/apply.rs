//! Synthetic `FHitResult` layout, `OnImpact` ProcessEvent injection, and hitreg receipt logging.
use super::judge::{Claim, Verdict, dist};
use crate::players;
use ark_contracts::kv::{atomic_write_logged, json_clean};
use ark_contracts::paths::{HITREG_JSON, HITREG_JSONL};
use ark_server_abi::offsets::{
    FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE, OBJ_CLASS, PROCESS_EVENT, PROCESS_EVENT_PROLOGUE, PROP_OFFSET,
    SLOT_PROCESS_EVENT, STRUCT_PROP_STRUCT, STRUCT_SUPER, WEAK_PTR_ASSIGN, WEAK_PTR_ASSIGN_PROLOGUE, prologue_ok,
};
use ark_server_abi::reflect;
use ark_server_abi::ue::{WeakPtr, weak_get};
use ark_server_abi::world::find_function;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

thread_local! {
    /// Set while handing a hit to an arrow so our synthetic `ProcessEvent` isn't recorded as a landing.
    pub static APPLYING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub func: usize,
    pub hit: usize,
    pub from_rep: (usize, u8),
    pub blocking: (usize, u8),
    pub time: usize,
    pub location: usize,
    pub normal: usize,
    pub impact_point: usize,
    pub impact_normal: usize,
    pub trace_start: usize,
    pub trace_end: usize,
    pub actor: usize,
    pub component: usize,
    pub bone: usize,
}

pub fn prologues_match() -> bool {
    unsafe {
        prologue_ok(PROCESS_EVENT, PROCESS_EVENT_PROLOGUE)
            && prologue_ok(WEAK_PTR_ASSIGN, WEAK_PTR_ASSIGN_PROLOGUE)
            && prologue_ok(FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE)
    }
}

pub fn build_layout(func: usize) -> Result<Layout, &'static str> {
    let hit_prop = reflect::property(func, "HitResult");
    if hit_prop == 0 {
        return Err("HitResult");
    }
    let hit = unsafe { *((hit_prop + PROP_OFFSET) as *const i32) } as usize;
    let s = unsafe { *((hit_prop + STRUCT_PROP_STRUCT) as *const usize) };
    let off = |f: &'static str| reflect::struct_field_offset(s, f).ok_or(f);
    Ok(Layout {
        func,
        hit,
        from_rep: reflect::struct_bool_spec(func, "bFromReplication").ok_or("bFromReplication")?,
        blocking: reflect::struct_bool_spec(s, "bBlockingHit").ok_or("bBlockingHit")?,
        time: off("Time")?,
        location: off("Location")?,
        normal: off("Normal")?,
        impact_point: off("ImpactPoint")?,
        impact_normal: off("ImpactNormal")?,
        trace_start: off("TraceStart")?,
        trace_end: off("TraceEnd")?,
        actor: off("Actor")?,
        component: off("Component")?,
        bone: off("BoneName")?,
    })
}

fn on_impact_func(a: usize) -> usize {
    let mut cls = unsafe { *((a + OBJ_CLASS) as *const usize) };
    for _ in 0..32 {
        if cls == 0 {
            break;
        }
        let func = find_function(cls, "OnImpact");
        if func != 0 {
            return func;
        }
        cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
    }
    0
}

fn process_on_impact(a: usize, func: usize, params: usize) {
    let vt = unsafe { *(a as *const *const usize) };
    let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
    APPLYING.with(|f| f.set(true));
    process(a, func, params);
    APPLYING.with(|f| f.set(false));
}

pub fn release_held(arrow: WeakPtr, held: &[u8]) {
    let a = weak_get(&arrow);
    let func = if a != 0 { on_impact_func(a) } else { 0 };
    if func == 0 {
        return;
    }
    let mut params = vec![0u64; 0x80];
    unsafe { std::ptr::copy_nonoverlapping(held.as_ptr(), params.as_mut_ptr() as *mut u8, held.len().min(0x400)) };
    process_on_impact(a, func, params.as_mut_ptr() as usize);
}

pub fn apply_hit(l: Layout, arrow: WeakPtr, target: usize, point: [f32; 3], shooter: [f32; 3], bone: &str) -> bool {
    let a = weak_get(&arrow);
    let mesh = reflect::get::<usize>(target, "Mesh").unwrap_or(0);
    if a == 0 || mesh == 0 {
        return false;
    }
    let func = on_impact_func(a);
    if func == 0 {
        return false;
    }
    let d = [point[0] - shooter[0], point[1] - shooter[1], point[2] - shooter[2]];
    let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1.0);
    let dir = [d[0] / n, d[1] / n, d[2] / n];
    let back = [-dir[0], -dir[1], -dir[2]];
    let _ = players::call_on(a, &format!("K2_SetActorLocation (X={:.1},Y={:.1},Z={:.1}) false", point[0], point[1], point[2]));
    let mut params = vec![0u64; 0x80];
    let base = params.as_mut_ptr() as usize;
    let hit = base + l.hit;
    let put = |off: usize, v: [f32; 3]| unsafe { *((hit + off) as *mut [f32; 3]) = v };
    unsafe {
        *((hit + l.blocking.0) as *mut u8) |= l.blocking.1;
        *((hit + l.time) as *mut f32) = 0.5;
    }
    put(l.location, point);
    put(l.impact_point, point);
    put(l.normal, back);
    put(l.impact_normal, back);
    put(l.trace_start, [point[0] - dir[0] * 100.0, point[1] - dir[1] * 100.0, point[2] - dir[2] * 100.0]);
    put(l.trace_end, [point[0] + dir[0] * 100.0, point[1] + dir[1] * 100.0, point[2] + dir[2] * 100.0]);
    let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_PTR_ASSIGN) };
    assign((hit + l.actor) as *mut WeakPtr, target);
    assign((hit + l.component) as *mut WeakPtr, mesh);
    if bone != "None"
        && let Ok(b) = std::ffi::CString::new(bone)
    {
        let init: extern "C" fn(*mut [i32; 2], *const std::ffi::c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
        init((hit + l.bone) as *mut [i32; 2], b.as_ptr(), 0, 1);
    }
    for flag in ["bHasImpacted", "bExploded"] {
        if let Some((off, mask)) = reflect::bool_spec(a, flag) {
            unsafe { *((a + off) as *mut u8) &= !mask };
        }
    }
    process_on_impact(a, func, base);
    true
}

pub fn write_record(
    dir: &Path,
    counts: &BTreeMap<&'static str, u64>,
    by: &str,
    claim: &Claim,
    gap: (Option<f32>, Option<f32>),
    extra: &str,
    v: Verdict,
    point: [f32; 3],
    shooter: [f32; 3],
    ms: f64,
) {
    let summary = format!(
        "{{{}}}\n",
        counts.iter().map(|(k, n)| format!("\"{k}\":{n}")).collect::<Vec<_>>().join(",")
    );
    atomic_write_logged("livemods", &dir.join(HITREG_JSON), &summary);
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let line = format!(
        "{{\"t\":{unix:.3},\"by\":\"{}\",\"verdict\":\"{}\",\"class\":\"{}\",\"bone\":\"{}\",\"range_cm\":{:.0},\"moved_cm\":{},\"pose_cm\":{}{extra},\"ms\":{ms:.2}}}\n",
        json_clean(by),
        v.key(),
        claim.class,
        claim.bone,
        if point == [0.0; 3] { 0.0 } else { dist(shooter, point) },
        gap.0.map_or("null".into(), |g| format!("{g:.0}")),
        gap.1.map_or("null".into(), |g| format!("{g:.0}")),
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(HITREG_JSONL)) {
        let _ = f.write_all(line.as_bytes());
    }
}
