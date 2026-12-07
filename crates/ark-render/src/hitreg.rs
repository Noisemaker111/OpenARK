//! Arrow hits the player saw: the client half (the judge is crates/livemods/src/hitreg.rs).
//!
//! A bow or crossbow arrow is flown twice. The player's game spawns its own arrow
//! (`AShooterWeapon_Projectile::bSpawnProjectileOnClient`), which strikes the creature
//! where this screen shows it and plays the blood (`AShooterProjectile::OnImpact`); the
//! server gets `ServerFireProjectile` half a round trip later and flies its own arrow
//! against its own copy of the creature, with no lag compensation. A creature that moved,
//! turned its head or is far away is somewhere else on the server by then, so the server's
//! arrow misses and the blood counts for nothing.
//!
//! On our servers the player's game says what its own arrow struck: `arkmods hit <class>
//! <x> <y> <z> <dx> <dy> <dz> <bone>`, the creature's class and position as this client
//! saw it, the impact point relative to the creature (turned by its yaw) and the body
//! part, then where that bone was relative to the creature (`<bx> <by> <bz>`) and where its
//! mesh sat on it (`<mx> <my> <mz>`), so the server can measure how far its own copy of the
//! creature differs, and why. The server decides whether
//! it counts.
use crate::game::field::*;
use core::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub const SYM_ON_IMPACT: &str = "?OnImpact_Implementation@AShooterProjectile@@UEAAXAEBUFHitResult@@_N@Z";
/// This build's `AShooterProjectile::OnImpact_Implementation` prologue.
pub const ON_IMPACT_PROLOGUE: [u8; 16] = [0x44, 0x88, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56];
const SYM_GET_ACTOR: &str = "?GetActor@FHitResult@@QEBAPEAVAActor@@XZ";
const SYM_DINO_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
const SYM_NAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_BONE_LOCATION: &str = "?GetBoneLocation@USkinnedMeshComponent@@QEBA?AVFVector@@VFName@@H@Z";
/// Teams below this are wild creatures (ARK's split: tribes and players are above).
const WILD_TEAM_MAX: i32 = 50_000;

type OnImpact = unsafe extern "system" fn(*mut u8, *const u8, u8);
type GetActor = unsafe extern "system" fn(*const u8) -> *const u8;
type StaticClass = unsafe extern "system" fn() -> *const c_void;
type IsA = unsafe extern "system" fn(*const u8, *const c_void) -> bool;
type NameToString = unsafe extern "system" fn(*const u8, *mut FString);
type Free = unsafe extern "system" fn(*mut c_void);
/// `GetBoneLocation(FName, EBoneSpaces)`: the vector comes back through the hidden pointer.
type BoneLocation = unsafe extern "system" fn(*const u8, *mut [f32; 3], u64, i32) -> *mut [f32; 3];

#[repr(C)]
struct FString {
    data: *mut u16,
    num: i32,
    max: i32,
}

struct Fns {
    get_actor: GetActor,
    dino_class: StaticClass,
    is_a: IsA,
    name_to_string: NameToString,
    free: Free,
    bone_location: BoneLocation,
}

static FNS: OnceLock<Fns> = OnceLock::new();
static ORIG: AtomicUsize = AtomicUsize::new(0);
/// Hits waiting for the next game tick to go to the server.
static OUTBOX: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn install() {
    let at = |n: &str| crate::symbols().and_then(|s| s.rva(n)).map(|r| crate::exe_base() + r as usize);
    let need = [SYM_ON_IMPACT, SYM_GET_ACTOR, SYM_DINO_CLASS, SYM_IS_A, SYM_NAME_TO_STRING, SYM_FREE, SYM_BONE_LOCATION];
    let got: Vec<Option<usize>> = need.iter().map(|n| at(n)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("hitreg: symbol missing: {}", need[i]));
        return;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let _ = FNS.set(unsafe {
        Fns {
            get_actor: std::mem::transmute::<usize, GetActor>(a[1]),
            dino_class: std::mem::transmute::<usize, StaticClass>(a[2]),
            is_a: std::mem::transmute::<usize, IsA>(a[3]),
            name_to_string: std::mem::transmute::<usize, NameToString>(a[4]),
            free: std::mem::transmute::<usize, Free>(a[5]),
            bone_location: std::mem::transmute::<usize, BoneLocation>(a[6]),
        }
    });
    match unsafe { crate::cpufix::install_detour(a[0], &ON_IMPACT_PROLOGUE, on_impact_hook as *const () as usize) } {
        Ok(t) => {
            ORIG.store(t, Relaxed);
            crate::log("hitreg: telling our servers where this player's own arrows strike");
        }
        Err(e) => crate::log(&format!("hitreg: OnImpact not hooked ({e})")),
    }
}

/// Every projectile impact this game simulates, the player's own arrows and the server's
/// copies alike; the bench's `fight` step counts them too.
unsafe extern "system" fn on_impact_hook(this: *mut u8, hit: *const u8, from_replication: u8) {
    if let Some(f) = FNS.get().filter(|_| !hit.is_null()) {
        let actor = unsafe { (f.get_actor)(hit) };
        // A projectile this machine has authority over is the one this player fired; the
        // server's copy arrives as a simulated proxy.
        let own = unsafe { *this.add(AActor_Role) } == 3;
        crate::bench::note_impact(hit, actor as usize, own);
        if own
            && !actor.is_null()
            && crate::livemods::speaks()
            && let Some(line) = unsafe { claim(f, actor, hit) }
            && let Ok(mut out) = OUTBOX.lock()
        {
            out.push(line);
        }
    }
    unsafe { std::mem::transmute::<usize, OnImpact>(ORIG.load(Relaxed))(this, hit, from_replication) }
}

unsafe fn claim(f: &Fns, actor: *const u8, hit: *const u8) -> Option<String> {
    if !unsafe { (f.is_a)(actor, (f.dino_class)()) } || unsafe { *(actor.add(AActor_TargetingTeam) as *const i32) } >= WILD_TEAM_MAX {
        return None;
    }
    let root = unsafe { *(actor.add(AActor_RootComponent) as *const *const u8) };
    if root.is_null() {
        return None;
    }
    let at = unsafe { *(root.add(USceneComponent_RelativeLocation) as *const [f32; 3]) };
    let yaw = unsafe { *(root.add(USceneComponent_RelativeRotation + 4) as *const f32) }.to_radians();
    // FHitResult: ImpactPoint at +0x20, BoneName at +0x78 (ShooterGame.pdb).
    let p = unsafe { *(hit.add(0x20) as *const [f32; 3]) };
    let local = to_local([p[0] - at[0], p[1] - at[1], p[2] - at[2]], yaw);
    let class = unsafe { *(actor.add(0x10) as *const *const u8) };
    let class_name = name(f, unsafe { class.add(0x18) });
    let bone = name(f, unsafe { hit.add(0x78) });
    let mut line = format!(
        "hit {class_name} {:.0} {:.0} {:.0} {:.0} {:.0} {:.0} {}",
        at[0], at[1], at[2], local[0], local[1], local[2], if bone.is_empty() { "None" } else { &bone }
    );
    let mesh = unsafe { *(actor.add(ACharacter_Mesh) as *const *const u8) };
    if !bone.is_empty() && bone != "None" && !mesh.is_null() {
        let mut b = [0f32; 3];
        // EBoneSpaces::WorldSpace.
        unsafe { (f.bone_location)(mesh, &mut b, *(hit.add(0x78) as *const u64), 0) };
        let bl = to_local([b[0] - at[0], b[1] - at[1], b[2] - at[2]], yaw);
        // Then where the mesh sits on the creature: a creature the server moved is drawn
        // easing toward it (`Mesh` offset from its capsule), apart from how it is posed.
        let m = unsafe { *(mesh.add(USceneComponent_RelativeLocation) as *const [f32; 3]) };
        line += &format!(" {:.0} {:.0} {:.0} {:.0} {:.0} {:.0}", bl[0], bl[1], bl[2], m[0], m[1], m[2]);
    }
    Some(line)
}

/// A point relative to a creature, turned into its own frame by its yaw (radians).
pub fn to_local(d: [f32; 3], yaw: f32) -> [f32; 3] {
    let (s, c) = yaw.sin_cos();
    [d[0] * c + d[1] * s, -d[0] * s + d[1] * c, d[2]]
}

fn name(f: &Fns, fname: *const u8) -> String {
    let mut out = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { (f.name_to_string)(fname, &mut out) };
    let s = if out.data.is_null() || out.num <= 1 {
        String::new()
    } else {
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(out.data, out.num as usize - 1) })
    };
    if !out.data.is_null() {
        unsafe { (f.free)(out.data as *mut c_void) };
    }
    s.chars().filter(|c| !c.is_whitespace() && *c != '"').collect()
}

/// Game thread, every tick while the joined server speaks our channel: sends the hits.
pub fn tick(send: impl Fn(&str)) {
    let out = OUTBOX.lock().map(|mut o| std::mem::take(&mut *o)).unwrap_or_default();
    for line in out {
        send(&line);
    }
}

/// Forgets hits from a server that is gone.
pub fn forget() {
    if let Ok(mut o) = OUTBOX.lock() {
        o.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::to_local;

    #[test]
    fn local_frame_follows_the_creatures_yaw() {
        // A creature facing +Y (yaw 90): a point 100 cm in +Y is 100 cm ahead of it.
        let l = to_local([0.0, 100.0, 5.0], 90f32.to_radians());
        assert!((l[0] - 100.0).abs() < 1e-3 && l[1].abs() < 1e-3 && l[2] == 5.0);
    }
}
