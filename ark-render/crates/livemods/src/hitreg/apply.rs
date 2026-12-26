//! Synthetic `FHitResult` layout, `OnImpact` ProcessEvent injection, keep-alive/fallback damage replay, and hitreg receipt logging.
use super::judge::{ApplyOutcome, ArrowDamageSnap, Claim, KeptArrow, Verdict, after_kept_impact, clamp_keep_alive, dist};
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

/// Verified Linux ShooterGameServer (v361.7) `UGameplayStatics::ApplyPointDamage`.
const APPLY_POINT_DAMAGE: usize = 0x2639d30;
const APPLY_POINT_DAMAGE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x08, 0x02, 0x00,
    0x00,
];

/// Verified Linux instruction sites inside `AShooterProjectile::DisableAndDestroy` (0xfdf750)
/// and `AShooterProjectile::Destroy` (0xfdfad0) confirming native keep-alive offsets.
const TORN_OFF_LOAD_SITE: usize = 0xfdf777;
const TORN_OFF_LOAD_BYTES: &[u8] = &[0xf3, 0x0f, 0x10, 0x83, 0x00, 0x05, 0x00, 0x00]; // movss xmm0, [rbx+0x500]
const POST_EXP_LOAD_SITE: usize = 0xfdfae3;
const POST_EXP_LOAD_BYTES: &[u8] = &[0xf3, 0x0f, 0x10, 0x83, 0x04, 0x05, 0x00, 0x00]; // movss xmm0, [rbx+0x504]
const POST_EXP_FLAG_SITE: usize = 0xfdfb2d;
const POST_EXP_FLAG_BYTES: &[u8] = &[0xc6, 0x83, 0x0a, 0x06, 0x00, 0x00, 0x01]; // mov byte ptr [rbx+0x60a], 1

thread_local! {
    /// Set while handing a hit to an arrow so our synthetic `ProcessEvent` isn't recorded as a landing.
    pub static APPLYING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug)]
pub struct WeaponConfigLayout {
    pub base: usize,
    pub direct_damage: usize,
    pub direct_impulse: usize,
    pub damage_type: usize,
    pub direct_damage_type: usize,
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
    pub torn_off_lifespan: Option<usize>,
    pub post_explosion_lifespan: Option<usize>,
    pub post_explosion_keep_alive: Option<(usize, u8)>,
    pub weapon_config: Option<WeaponConfigLayout>,
    pub damage_causer: Option<usize>,
    pub my_controller: Option<usize>,
    pub apply_point_damage_ok: bool,
}

pub fn prologues_match() -> bool {
    unsafe {
        prologue_ok(PROCESS_EVENT, PROCESS_EVENT_PROLOGUE)
            && prologue_ok(WEAK_PTR_ASSIGN, WEAK_PTR_ASSIGN_PROLOGUE)
            && prologue_ok(FNAME_INIT_ANSI, FNAME_INIT_ANSI_PROLOGUE)
    }
}

pub fn build_layout(class: usize, func: usize) -> Result<Layout, &'static str> {
    let hit_prop = reflect::property(func, "HitResult");
    if hit_prop == 0 {
        return Err("HitResult");
    }
    let hit = unsafe { *((hit_prop + PROP_OFFSET) as *const i32) } as usize;
    let s = unsafe { *((hit_prop + STRUCT_PROP_STRUCT) as *const usize) };
    let off = |f: &'static str| reflect::struct_field_offset(s, f).ok_or(f);

    let torn_off_lifespan = reflect::struct_field_offset(class, "TornOffLifeSpan")
        .or_else(|| unsafe { prologue_ok(TORN_OFF_LOAD_SITE, TORN_OFF_LOAD_BYTES) }.then_some(0x500));
    let post_explosion_lifespan = reflect::struct_field_offset(class, "PostExplosionKeepAliveLifeSpan")
        .or_else(|| unsafe { prologue_ok(POST_EXP_LOAD_SITE, POST_EXP_LOAD_BYTES) }.then_some(0x504));
    let post_explosion_keep_alive = reflect::struct_bool_spec(class, "bPostExplosionKeepAlive")
        .or_else(|| unsafe { prologue_ok(POST_EXP_FLAG_SITE, POST_EXP_FLAG_BYTES) }.then_some((0x60a, 1)));

    let wc_prop = reflect::property(class, "WeaponConfig");
    let weapon_config = if wc_prop >= 0x10000 {
        let base = unsafe { *((wc_prop + PROP_OFFSET) as *const i32) };
        let wc_struct = unsafe { *((wc_prop + STRUCT_PROP_STRUCT) as *const usize) };
        if base >= 0 && wc_struct >= 0x10000 {
            Some(WeaponConfigLayout {
                base: base as usize,
                direct_damage: reflect::struct_field_offset(wc_struct, "DirectDamage").unwrap_or(0x0c),
                direct_impulse: reflect::struct_field_offset(wc_struct, "DirectImpulse").unwrap_or(0x10),
                damage_type: reflect::struct_field_offset(wc_struct, "DamageType").unwrap_or(0x18),
                direct_damage_type: reflect::struct_field_offset(wc_struct, "DirectDamageType").unwrap_or(0x20),
            })
        } else {
            None
        }
    } else {
        None
    };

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
        torn_off_lifespan,
        post_explosion_lifespan,
        post_explosion_keep_alive,
        weapon_config,
        damage_causer: reflect::struct_field_offset(class, "DamageCauser"),
        my_controller: reflect::struct_field_offset(class, "MyController"),
        apply_point_damage_ok: unsafe { prologue_ok(APPLY_POINT_DAMAGE, APPLY_POINT_DAMAGE_PROLOGUE) },
    })
}

fn arrow_f32(arrow: usize, off: usize) -> *mut f32 {
    (arrow + off) as *mut f32
}

/// Clamps `TornOffLifeSpan` and `PostExplosionKeepAliveLifeSpan` before `OnImpact` runs on a
/// non-character surface so break-on-impact defers destruction past `PAIR_WINDOW_S`.
pub fn keep_arrow_alive(l: Layout, arrow: usize) -> BeforeImpact {
    let mut before = BeforeImpact::default();
    if arrow < 0x10000 {
        return before;
    }
    before.destroy_on_explode = reflect::get_bool(arrow, "bDestroyOnExplode") == Some(true);
    if let Some(off) = l.torn_off_lifespan {
        let p = arrow_f32(arrow, off);
        unsafe { *p = clamp_keep_alive(*p) };
    }
    if let Some(off) = l.post_explosion_lifespan {
        let p = arrow_f32(arrow, off);
        before.post_explosion_lifespan = Some(unsafe { *p });
        unsafe { *p = clamp_keep_alive(*p) };
    }
    before
}

/// What `keep_arrow_alive` found on the arrow, before the clamp and before `OnImpact`'s break roll.
#[derive(Clone, Copy, Default)]
pub struct BeforeImpact {
    post_explosion_lifespan: Option<f32>,
    destroy_on_explode: bool,
}

/// Runs after `OnImpact` on a kept-alive arrow so it can't be picked up more than once (`after_kept_impact`).
pub fn limit_pickup(l: Layout, arrow: usize, before: BeforeImpact) {
    let (Some(off), Some(stock)) = (l.post_explosion_lifespan, before.post_explosion_lifespan) else {
        return;
    };
    let lifespan = arrow_f32(arrow, off);
    let kept = KeptArrow {
        post_explosion_lifespan: unsafe { *lifespan },
        pickup_item: reflect::get::<usize>(arrow, "PickupItemClass").unwrap_or(0),
    };
    let broke = !before.destroy_on_explode && reflect::get_bool(arrow, "bDestroyOnExplode") == Some(true);
    let after = after_kept_impact(kept, stock, broke);
    unsafe { *lifespan = after.post_explosion_lifespan };
    if after.pickup_item != kept.pickup_item {
        reflect::set(arrow, "PickupItemClass", after.pickup_item);
    }
}

/// Snapshots the arrow's direct-damage config before `OnImpact` can destroy the projectile so
/// `ApplyPointDamage` can still apply the hit if the arrow dies before the claim settles.
pub fn snapshot_arrow_damage(l: Layout, arrow: usize, pawn: usize) -> Option<ArrowDamageSnap> {
    let wc = l.weapon_config?;
    if arrow < 0x10000 {
        return None;
    }
    let cfg = arrow + wc.base;
    let direct_damage = unsafe { *((cfg + wc.direct_damage) as *const i32) } as f32;
    let direct_impulse = unsafe { *((cfg + wc.direct_impulse) as *const f32) };
    let direct_dt = unsafe { *((cfg + wc.direct_damage_type) as *const usize) };
    let base_dt = unsafe { *((cfg + wc.damage_type) as *const usize) };
    let damage_type = if direct_dt >= 0x10000 { direct_dt } else { base_dt };
    let controller = l
        .my_controller
        .map(|o| weak_get(unsafe { &*((arrow + o) as *const WeakPtr) }))
        .filter(|&c| c >= 0x10000)
        .or_else(|| reflect::get::<usize>(pawn, "Controller").filter(|&c| c >= 0x10000))
        .unwrap_or(0);
    let causer = l
        .damage_causer
        .map(|o| weak_get(unsafe { &*((arrow + o) as *const WeakPtr) }))
        .filter(|&c| c >= 0x10000)
        .unwrap_or(pawn);
    let snap = ArrowDamageSnap { direct_damage, direct_impulse, damage_type, controller, causer };
    snap.usable().then_some(snap)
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

fn populate_hit_result(
    l: Layout,
    hit: usize,
    target: usize,
    mesh: usize,
    point: [f32; 3],
    dir: [f32; 3],
    bone: &str,
) {
    let back = [-dir[0], -dir[1], -dir[2]];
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
    if mesh != 0 {
        assign((hit + l.component) as *mut WeakPtr, mesh);
    }
    if bone != "None"
        && let Ok(b) = std::ffi::CString::new(bone)
    {
        let init: extern "C" fn(*mut [i32; 2], *const std::ffi::c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
        init((hit + l.bone) as *mut [i32; 2], b.as_ptr(), 0, 1);
    }
}

pub fn apply_hit(
    l: Layout,
    arrow: WeakPtr,
    snap: Option<ArrowDamageSnap>,
    target: usize,
    pawn: usize,
    point: [f32; 3],
    shooter: [f32; 3],
    bone: &str,
) -> ApplyOutcome {
    let mesh = reflect::get::<usize>(target, "Mesh").unwrap_or(0);
    let d = [point[0] - shooter[0], point[1] - shooter[1], point[2] - shooter[2]];
    let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1.0);
    let dir = [d[0] / n, d[1] / n, d[2] / n];
    let mut params = vec![0u64; 0x80];
    let base = params.as_mut_ptr() as usize;
    let hit = base + l.hit;
    populate_hit_result(l, hit, target, mesh, point, dir, bone);

    let a = weak_get(&arrow);
    if a != 0 && mesh != 0 {
        let func = on_impact_func(a);
        if func != 0 {
            let _ = players::call_on(a, &format!("K2_SetActorLocation (X={:.1},Y={:.1},Z={:.1}) false", point[0], point[1], point[2]));
            for flag in ["bHasImpacted", "bExploded"] {
                if let Some((off, mask)) = reflect::bool_spec(a, flag) {
                    unsafe { *((a + off) as *mut u8) &= !mask };
                }
            }
            if let Some((off, mask)) = l.post_explosion_keep_alive {
                unsafe { *((a + off) as *mut u8) &= !mask };
            }
            process_on_impact(a, func, base);
            return ApplyOutcome::Native;
        }
    }

    if let Some(snap) = snap.filter(ArrowDamageSnap::usable)
        && l.apply_point_damage_ok
        && target >= 0x10000
    {
        let controller = if snap.controller >= 0x10000 {
            snap.controller
        } else {
            reflect::get::<usize>(pawn, "Controller").unwrap_or(0)
        };
        let causer = if snap.causer >= 0x10000 { snap.causer } else { pawn };
        // System V AMD64 ABI verified from Linux UGameplayStatics::ApplyPointDamage (0x2639d30):
        // rdi=DamagedActor, xmm0=BaseDamage, rsi=HitFromDirection*, rdx=HitInfo*,
        // rcx=EventInstigator, r8=DamageCauser, r9=DamageTypeClass, xmm1=Impulse,
        // [rsp+0]=bCheckLineOfSight (false), [rsp+8]=CollisionChannel (0x0f).
        type ApplyPointDamageFn = extern "C" fn(
            usize,
            f32,
            *const [f32; 3],
            *const u8,
            usize,
            usize,
            usize,
            f32,
            bool,
            u8,
        );
        let apply_fn: ApplyPointDamageFn = unsafe { std::mem::transmute(APPLY_POINT_DAMAGE) };
        apply_fn(
            target,
            snap.direct_damage,
            &dir,
            hit as *const u8,
            controller,
            causer,
            snap.damage_type,
            snap.direct_impulse,
            false,
            0x0f,
        );
        return ApplyOutcome::Fallback;
    }

    ApplyOutcome::MissingArrow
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
