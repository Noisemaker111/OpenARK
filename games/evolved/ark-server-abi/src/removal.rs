//! How a wild dino leaves the Linux server's world: the stock functions arkfix taps for the removal
//! witness (with their prologues), the stasis and creation clocks stock despawn rules compare, and
//! the caller chain of a tapped call.
//!
//! Stock despawn rules (Windows PDB, same logic on Linux):
//! - `APrimalDinoCharacter::Stasis` (0xa9a170): a dino entering stasis is destroyed once
//!   `TimeSince(OriginalCreationTime) > StasisAutoDestroyInterval` (when that interval is > 0).
//! - `APrimalDinoCharacter::HandleUnstasised` (0xa9a900), only for a conscious, untamed wild dino
//!   with `bAllowAutoUnstasisDestroy`: destroyed when it spawned from a named spawner, has been
//!   stasised past `OutsideOriginalNPCVolumeStasisDestroyInterval` and is outside that volume; when
//!   older than `StasisAutoDestroyInterval`; when stasised past `StasisedDestroyInterval`; or by
//!   chance when more than 1600 wild NPCs are awake. Alphas (Mega*) set the flag false.
//! - `UShooterCharacterMovement::ResolvePenetrationImpl` (Win 0xbbc2b0, Linux 0xd8a590): an awake
//!   wild dino on the server whose `UCharacterMovementComponent::BadFloorPenetrationCount` (Win
//!   +0x3e8, Linux +0x3e0) passed 10 is destroyed when what it is stuck in is no character and no
//!   structure (Win 0xbbcd1d). Seen killing a Lv90 Carno at 98% health beside a fight (Stage 87).
//! - Mods: Shiny! Dinos (Workshop 2016338122) `ShinyCCA_C.PopulateSpawnsOnStart > HandleSpawnEvent >
//!   TransformDino` destroys 6-7 random wild dinos (`K2_DestroyActor`) when it starts or mounts.

/// `UWorld::DestroyActor` (`offsets::DESTROY_ACTOR`): `push rbp; mov rbp,rsp; push r15..rbx; sub rsp,0xf8`.
pub const DESTROY_ACTOR_PROLOGUE: &[u8] =
    &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xf8, 0, 0, 0];
/// `APrimalCharacter::FellOutOfWorld` (vtable slot 226): a wild character falls through to
/// `AActor::FellOutOfWorld`, which destroys it.
pub const FELL_OUT_OF_WORLD: usize = 0xa02050;
/// `push rbp; mov rbp,rsp; push r15,r14,rbx; sub rsp,0x28`.
pub const FELL_OUT_OF_WORLD_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x28];
/// `AActor::SetLifeSpan(float)` (vtable slot 160): stores `InitialLifeSpan` (+0x260) and arms the
/// `LifeSpanExpired` timer that destroys the actor.
pub const SET_LIFE_SPAN: usize = 0x2523970;
/// `push rbp; mov rbp,rsp; push r15,r14,r12,rbx; sub rsp,0x60`.
pub const SET_LIFE_SPAN_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x48, 0x83, 0xec, 0x60];

/// `UShooterCharacterMovement::ResolvePenetrationImpl` (Win 0xbbc2b0): the stuck-in-floor rule.
pub const RESOLVE_PENETRATION: usize = 0xd8a590;
/// `push rbp; mov rbp,rsp; push r15..rbx; sub rsp,0x1a8`.
pub const RESOLVE_PENETRATION_PROLOGUE: &[u8] =
    &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xa8, 0x01, 0, 0];
/// `UCharacterMovementComponent::CharacterOwner` (Win +0x148; `ResolvePenetrationImpl` 0xd8a5bf).
pub const MOVEMENT_CHARACTER_OWNER: usize = 0x140;
/// `UCharacterMovementComponent::BadFloorPenetrationCount` (Win +0x3e8; compared at 0xd8a8b0).
pub const MOVEMENT_BAD_FLOOR_PENETRATIONS: usize = 0x3e0;
/// More bad floor penetrations than this and stock destroys the wild dino.
pub const BAD_FLOOR_PENETRATION_LIMIT: i32 = 10;

/// `(CharacterOwner, BadFloorPenetrationCount)` of a character movement component.
#[cfg(target_os = "linux")]
pub fn bad_floor_penetrations(movement: usize) -> Option<(usize, i32)> {
    if !crate::ue::is_canonical_ptr(movement) {
        return None;
    }
    let owner = unsafe { ((movement + MOVEMENT_CHARACTER_OWNER) as *const usize).read() };
    let count = unsafe { ((movement + MOVEMENT_BAD_FLOOR_PENETRATIONS) as *const i32).read() };
    crate::ue::is_canonical_ptr(owner).then_some((owner, count))
}

/// The hit a floor sweep started inside (`FHitResult`, 0x88 bytes, same layout on Linux: flags +0,
/// Normal +0x14, ImpactPoint +0x20, PenetrationDepth +0x50, Item +0x54, Actor +0x60, Component
/// +0x68 (weak pointers), BodyInstance +0x70, FaceIndex +0x80).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PenetrationHit {
    pub blocking: bool,
    pub start_penetrating: bool,
    pub depth: f32,
    pub normal: [f32; 3],
    pub impact: [f32; 3],
    pub item: i32,
    pub face: i32,
    pub actor: usize,
    pub component: usize,
    pub body: usize,
}

/// Reads the `FHitResult` `ResolvePenetrationImpl` got (rdx), resolving its actor and component.
#[cfg(target_os = "linux")]
pub fn penetration_hit(hit: usize) -> Option<PenetrationHit> {
    use crate::ue::{WeakPtr, weak_get};
    if !crate::ue::is_canonical_ptr(hit) {
        return None;
    }
    let read = |off: usize| unsafe { ((hit + off) as *const u32).read_unaligned() };
    let f = |off: usize| f32::from_bits(read(off));
    let v3 = |off: usize| [f(off), f(off + 4), f(off + 8)];
    let weak = |off: usize| weak_get(&WeakPtr { object_index: read(off) as i32, serial_number: read(off + 4) as i32 });
    Some(PenetrationHit {
        blocking: read(0) & 1 != 0,
        start_penetrating: read(0) & 2 != 0,
        depth: f(0x50),
        normal: v3(0x14),
        impact: v3(0x20),
        item: read(0x54) as i32,
        face: read(0x80) as i32,
        actor: weak(0x60),
        component: weak(0x68),
        body: unsafe { ((hit + 0x70) as *const usize).read_unaligned() },
    })
}

/// `AActor::LastEnterStasisTime` (f64 world seconds; `HandleUnstasised` 0xa9af17 and 0xa9b308).
pub const ACTOR_LAST_ENTER_STASIS_TIME: usize = 0x188;
/// `AActor::OriginalCreationTime` (f64 world seconds, kept in saves; `HandleUnstasised` 0xa9b2c6).
pub const ACTOR_ORIGINAL_CREATION_TIME: usize = 0x228;

/// `(LastEnterStasisTime, OriginalCreationTime)` of an actor, in world seconds.
#[cfg(target_os = "linux")]
pub fn stasis_clocks(actor: usize) -> Option<(f64, f64)> {
    if !crate::ue::is_canonical_ptr(actor) {
        return None;
    }
    let read = |off: usize| unsafe { ((actor + off) as *const f64).read_unaligned() };
    Some((read(ACTOR_LAST_ENTER_STASIS_TIME), read(ACTOR_ORIGINAL_CREATION_TIME)))
}

/// The damage type of an `FDamageEvent` (`DamageTypeClass` at +0x18), e.g. `DmgType_Drowning`.
#[cfg(target_os = "linux")]
pub fn damage_type_name(event: usize) -> String {
    if !crate::ue::is_canonical_ptr(event) {
        return String::new();
    }
    let class = unsafe { ((event + 0x18) as *const usize).read() };
    crate::reflect::obj_name(class).trim_end_matches("_C").to_string()
}

/// True when the 2-7 bytes before `ret` decode as a `call` (`e8 rel32`, or `ff /2` with any
/// ModRM form): a real return address, not a stale code pointer.
pub fn follows_call(ret: usize, byte: impl Fn(usize) -> u8) -> bool {
    let call_rm = |at: usize| byte(at) == 0xff && byte(at + 1) & 0x38 == 0x10;
    byte(ret - 5) == 0xe8 || [2, 3, 4, 6, 7].iter().any(|&n| call_rm(ret - n))
}

/// Return addresses of a tapped call, nearest first: the direct caller, then up the frame-pointer
/// chain. The tap stub leaves the caller's stack untouched above `regs.ret` (the entry `rsp`), and
/// the server keeps frame pointers, so the caller's frame is the first slot above it that holds a
/// saved `rbp` linking two levels further up the stack, each beside a return into loaded code (the
/// exe, or a hook in libarkfix/liblivemods: a frame there must not end the walk).
#[cfg(target_os = "linux")]
pub fn tap_callers(r: &crate::abi::Regs, depth: usize) -> Vec<usize> {
    let mut out = vec![r.ret];
    let entry = std::ptr::addr_of!(r.ret) as usize;
    let (lo, hi) = thread_stack();
    if entry < lo || entry + 16 > hi {
        return out;
    }
    let word = |at: usize| unsafe { (at as *const usize).read() };
    let byte = |at: usize| unsafe { (at as *const u8).read() };
    let code = code_ranges();
    let is_ret = |a: usize| code.iter().any(|&(lo, hi)| a >= lo + 8 && a < hi) && follows_call(a, byte);
    let link = |fp: usize| fp >= lo && fp + 16 <= hi && fp.is_multiple_of(8) && is_ret(word(fp + 8));
    let frame = |fp: usize| link(fp) && { let up = word(fp); up > fp && link(up) };
    let scan_end = (entry + 32 * 1024).min(hi - 16);
    let Some(mut fp) = (entry + 8..scan_end).step_by(8).find(|&s| frame(s)) else { return out };
    while out.len() < depth {
        out.push(word(fp + 8));
        let up = word(fp);
        if up <= fp || !link(up) {
            break;
        }
        fp = up;
    }
    out
}

/// Every executable segment loaded in this process (`dl_iterate_phdr`), read per call because
/// livemods hot-swaps reload libraries.
#[cfg(target_os = "linux")]
fn code_ranges() -> Vec<(usize, usize)> {
    unsafe extern "C" fn each(info: *mut libc::dl_phdr_info, _: libc::size_t, out: *mut libc::c_void) -> libc::c_int {
        let (info, out) = unsafe { (&*info, &mut *out.cast::<Vec<(usize, usize)>>()) };
        for i in 0..usize::from(info.dlpi_phnum) {
            let ph = unsafe { &*info.dlpi_phdr.add(i) };
            if ph.p_type == libc::PT_LOAD && ph.p_flags & libc::PF_X != 0 {
                let start = info.dlpi_addr as usize + ph.p_vaddr as usize;
                out.push((start, start + ph.p_memsz as usize));
            }
        }
        0
    }
    let mut out: Vec<(usize, usize)> = vec![(crate::symbols::EXE_TEXT.start, crate::symbols::EXE_TEXT.end)];
    unsafe { libc::dl_iterate_phdr(Some(each), std::ptr::addr_of_mut!(out).cast()) };
    out
}

/// `FFrame`, one Blueprint function running in the script VM, lives on the native stack: the
/// `FOutputDevice` vtable at +0, `Node` (the `UFunction`) at +0x10, `Object` (its self) at +0x18,
/// `PreviousFrame` at +0x70 (`FFrame::GetStackTrace` 0x1d32ecf) and `CurrentNativeFunction` at
/// +0x88 (`UFunction::Invoke` 0x1cd63ff sets it around every native call a script makes).
pub const FFRAME_NODE: usize = 0x10;
pub const FFRAME_OBJECT: usize = 0x18;
pub const FFRAME_PREVIOUS: usize = 0x70;
pub const FFRAME_NATIVE: usize = 0x88;
/// `FFrame::Serialize`, a slot of the `FFrame` vtable: how the witness recognizes an `FFrame`.
pub const FFRAME_SERIALIZE: usize = 0x1d3_2d20;

/// The Blueprint calls behind a tapped call, innermost first, as `Class.Function`, with the native
/// function the innermost one called: `Dino_BP_C.ExecuteUbergraph_Dino_BP > K2_DestroyActor`.
/// Empty when no script is running. The frames are found by their vtable on the stack above the
/// tap and followed through `PreviousFrame`; every pointer is checked with a non-faulting read.
/// The innermost frame is the first one inside a native call (`CurrentNativeFunction` set): a
/// script function that already returned leaves a stale `FFrame` in `UObject::CallFunction`'s
/// frame, with `CurrentNativeFunction` restored to null.
#[cfg(target_os = "linux")]
pub fn script_callers(r: &crate::abi::Regs, depth: usize) -> Vec<String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static VTABLE: AtomicUsize = AtomicUsize::new(0);
    let entry = std::ptr::addr_of!(r.ret) as usize;
    let (lo, hi) = thread_stack();
    if entry < lo || entry + 16 > hi {
        return Vec::new();
    }
    let word = |at: usize| unsafe { (at as *const usize).read() };
    let is_vtable = |w: usize| match VTABLE.load(Ordering::Relaxed) {
        0 => {
            let hit = crate::ue::is_canonical_ptr(w)
                && peek::<6>(w).is_some_and(|slots| slots.contains(&FFRAME_SERIALIZE));
            if hit {
                VTABLE.store(w, Ordering::Relaxed);
            }
            hit
        }
        known => w == known,
    };
    let in_stack = |f: usize| f >= entry && f + FFRAME_NATIVE + 8 <= hi && f.is_multiple_of(8);
    let function = |f: usize| {
        let node = word(f + FFRAME_NODE);
        matches!(peek_class_name(node).as_deref(), Some("Function" | "DelegateFunction")).then_some(node)
    };
    let native = |f: usize| {
        let n = word(f + FFRAME_NATIVE);
        (peek_class_name(n).as_deref() == Some("Function")).then_some(n)
    };
    let scan_end = (entry + 64 * 1024).min(hi - FFRAME_NATIVE - 8);
    let frames: Vec<usize> = (entry..scan_end).step_by(8).filter(|&f| is_vtable(word(f)) && function(f).is_some()).take(16).collect();
    let Some(mut f) = frames.iter().copied().find(|&f| native(f).is_some()).or(frames.first().copied()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while out.len() < depth {
        let Some(node) = function(f) else { break };
        let object = word(f + FFRAME_OBJECT);
        let class = peek_class_name(object).unwrap_or_else(|| "?".into());
        let mut call = format!("{class}.{}", crate::reflect::obj_name(node));
        if out.is_empty()
            && let Some(n) = native(f)
        {
            call = format!("{call} > {}", crate::reflect::obj_name(n));
        }
        out.push(call);
        let up = word(f + FFRAME_PREVIOUS);
        if up <= f || !in_stack(up) || !is_vtable(word(up)) {
            break;
        }
        f = up;
    }
    out
}

/// `N` words at `at` without faulting: `process_vm_readv` on this process returns `EFAULT` for an
/// unmapped address where a plain read would crash the server.
#[cfg(target_os = "linux")]
fn peek<const N: usize>(at: usize) -> Option<[usize; N]> {
    let mut out = [0usize; N];
    let local = libc::iovec { iov_base: out.as_mut_ptr().cast(), iov_len: N * 8 };
    let remote = libc::iovec { iov_base: at as *mut libc::c_void, iov_len: N * 8 };
    let n = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
    (n == (N * 8) as isize).then_some(out)
}

/// The class name of a pointer that may not be a `UObject`, read without faulting.
#[cfg(target_os = "linux")]
fn peek_class_name(obj: usize) -> Option<String> {
    use crate::offsets::{OBJ_CLASS, OBJ_NAME};
    if !crate::ue::is_canonical_ptr(obj) {
        return None;
    }
    let [class] = peek::<1>(obj + OBJ_CLASS)?;
    if !crate::ue::is_canonical_ptr(class) {
        return None;
    }
    let [name] = peek::<1>(class + OBJ_NAME)?;
    crate::reflect::name(name as u32 as i32)
}

/// This thread's stack `[lo, hi)`, read once per thread (`pthread_getattr_np` walks
/// `/proc/self/maps` for the main thread).
#[cfg(target_os = "linux")]
fn thread_stack() -> (usize, usize) {
    thread_local! {
        static BOUNDS: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
    }
    BOUNDS.with(|b| {
        if let Some(v) = b.get() {
            return v;
        }
        let mut attr: libc::pthread_attr_t = unsafe { std::mem::zeroed() };
        let (mut base, mut size): (*mut libc::c_void, libc::size_t) = (std::ptr::null_mut(), 0);
        let v = unsafe {
            if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
                (0, 0)
            } else {
                libc::pthread_attr_getstack(&attr, &mut base, &mut size);
                libc::pthread_attr_destroy(&mut attr);
                (base as usize, base as usize + size)
            }
        };
        b.set(Some(v));
        v
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_call_accepts_call_forms_only() {
        // `insn` ends right at the return address 0x1000; every other byte is a nop.
        let ret = 0x1000;
        let code = |insn: &'static [u8]| move |at: usize| insn.get((at + insn.len()).wrapping_sub(ret)).copied().unwrap_or(0x90);
        assert!(follows_call(ret, code(&[0xe8, 1, 2, 3, 4])), "call rel32");
        assert!(follows_call(ret, code(&[0xff, 0x90, 0x18, 0x05, 0, 0])), "call [rax+0x518]");
        assert!(follows_call(ret, code(&[0xff, 0xd0])), "call rax");
        assert!(follows_call(ret, code(&[0x41, 0xff, 0xd0])), "call r8");
        assert!(!follows_call(ret, code(&[0xff, 0xe0])), "jmp rax is /4, not a call");
        assert!(!follows_call(ret, code(&[0x48, 0x89, 0xe5])), "mov rbp,rsp");
    }
}
