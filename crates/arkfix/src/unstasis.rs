//! Guard for `AWorldSettings::Tick`'s unstasis sweep (Linux 0x299f5a0), which crashed
//! Ragnarok after a split-save handover (`CRASH sig=11 addr=0x350 rip=0x299f5a7`).
//!
//! `AWorldSettings::UnstasisSet` is six `TSet<AActor*>` of raw pointers, not GC
//! references. Every tick the sweep walks one of them and reads
//! `Actor->StasisCheckComponent->OctreeFlags` (Linux `[[actor+0x150]+0x350]`) with no
//! null or liveness check. Stock ARK only ever adds an actor whose `StasisCheckComponent`
//! is set (`AActor::PostInitializeComponents`, `AActor::Unstasis`) and removes it in
//! `Stasis`/`Destroyed`/`UninitializeComponents`/`APrimalStructure::EndPlay`, so on a
//! stock boot the set holds only live actors. The split-save handover breaks that
//! assumption: `UWorld::LoadFromFile(delta.ark)` runs on a world that has already begun
//! play, and its replace-by-saved-copy path (Linux 0x2994065..0x29940da: `FindObjectByPath`
//! then `UWorld::DestroyActor`) destroys and respawns live actors with
//! `bActorsInitialized` cleared, which stock ARK only ever does before any actor is in the
//! set. An entry left behind points at an actor whose `StasisCheckComponent` the GC has
//! nulled (it is a `UPROPERTY`) or whose memory it freed (jemalloc `dirty_decay_ms:0`
//! hands the page back zeroed), and the next sweep of that set faults on `[0+0x350]`.
//!
//! The guard replaces the two instructions at 0x299f5a0 with a check: the entry's actor
//! must still be the object at its `GUObjectArray` slot, not unreachable or pending kill,
//! with a live `StasisCheckComponent`. A dead entry is skipped, exactly as the sweep skips
//! an actor whose flags need no update, so a stale pointer can never crash the server.
//! The first few skips are logged with the actor's class to name the leak.
use std::sync::atomic::{AtomicU64, Ordering};

/// `mov rsi,[rbx+0x150]` (actor->StasisCheckComponent); `mov r8d,[rsi+0x350]` (its octree flags).
pub(crate) const SITE_ADDR: usize = 0x299f5a0;
pub(crate) const SITE_BYTES: [u8; 14] = [0x48, 0x8b, 0xb3, 0x50, 0x01, 0x00, 0x00, 0x44, 0x8b, 0x86, 0x50, 0x03, 0x00, 0x00];
/// `test r8b,2`: the sweep's next instruction after loading the flags.
const RESUME_ADDR: usize = 0x299f5ae;
/// The sweep's "next element" step (`TConstSetBitIterator::operator++`).
const SKIP_ADDR: usize = 0x299f6a0;

const ACTOR_STASIS_CHECK_COMPONENT: usize = 0x150;
const OBJ_FLAGS: usize = 0x08;
const OBJ_INDEX: usize = 0x0c;
const OBJ_CLASS: usize = 0x10;
const OBJ_NAME: usize = 0x18;
/// `RF_Unreachable | RF_PendingKill`, the bits `FWeakObjectPtr::Get` (0x1d56c00) rejects.
const DEAD_FLAGS: u32 = 0x100 | 0x4000;
/// `GUObjectArray`: chunk table pointer and element count (as `FWeakObjectPtr::Get` reads them).
const OBJ_CHUNKS_ADDR: usize = 0x595b7f0;
const OBJ_NUM_ADDR: usize = 0x595b804;

/// Reads the server's memory; tests substitute a map of fake objects.
pub(crate) trait Mem {
    fn word(&self, addr: usize) -> usize;
    fn dword(&self, addr: usize) -> u32;
}

/// Whether `obj` is registered at its own `GUObjectArray` slot and neither unreachable nor
/// pending kill (what `FWeakObjectPtr::Get` checks).
fn is_live_object(obj: usize, m: &impl Mem) -> bool {
    is_registered(obj, m) && m.dword(obj + OBJ_FLAGS) & DEAD_FLAGS == 0
}

/// The `StasisCheckComponent` the sweep may read for this `UnstasisSet` entry, or 0 to skip it.
pub(crate) fn entry_component(actor: usize, m: &impl Mem) -> usize {
    if !is_live_object(actor, m) {
        return 0;
    }
    let comp = m.word(actor + ACTOR_STASIS_CHECK_COMPONENT);
    if is_live_object(comp, m) { comp } else { 0 }
}

struct Live;
impl Mem for Live {
    fn word(&self, addr: usize) -> usize {
        unsafe { *(addr as *const usize) }
    }
    fn dword(&self, addr: usize) -> u32 {
        unsafe { *(addr as *const u32) }
    }
}

static SKIPPED: AtomicU64 = AtomicU64::new(0);
const LOG_FIRST: u64 = 20;

extern "C" fn guard_entry(actor: usize) -> usize {
    let comp = entry_component(actor, &Live);
    if comp == 0 {
        let n = SKIPPED.fetch_add(1, Ordering::Relaxed);
        if n < LOG_FIRST {
            let what = describe(actor);
            eprintln!("arkfix: unstasis sweep skipped a dead entry #{} ({what})", n + 1);
        }
    }
    comp
}

/// Class and state of a skipped entry, read only where it is still a registered object.
fn describe(actor: usize) -> String {
    if !is_registered(actor, &Live) {
        return format!("actor {actor:#x} freed or reused");
    }
    let flags = Live.dword(actor + OBJ_FLAGS);
    if flags & DEAD_FLAGS != 0 {
        return format!("{} {actor:#x} dead, flags {flags:#x}", class_of(actor));
    }
    format!("{} {actor:#x} has no live StasisCheckComponent", class_of(actor))
}

/// Whether `obj` is the object registered at its own `GUObjectArray` slot.
fn is_registered(obj: usize, m: &impl Mem) -> bool {
    if obj < 0x10000 {
        return false;
    }
    let idx = m.dword(obj + OBJ_INDEX) as i32;
    let num = m.dword(OBJ_NUM_ADDR) as i32;
    let chunks = m.word(OBJ_CHUNKS_ADDR);
    if idx < 0 || idx >= num || chunks == 0 {
        return false;
    }
    let chunk = m.word(chunks + ((idx as usize) >> 16) * 8);
    chunk != 0 && m.word(chunk + ((idx as usize) & 0xffff) * 16) == obj
}

fn class_of(obj: usize) -> String {
    let class = Live.word(obj + OBJ_CLASS);
    if !is_registered(class, &Live) {
        return "?".into();
    }
    crate::fname_to_string(Live.dword(class + OBJ_NAME) as i32).unwrap_or_else(|| "?".into())
}

// Entered by a 5-byte jump written over SITE_BYTES. Only rbx (the actor) is live in a
// caller-saved sense here, and the sweep's own calls clobber every other caller-saved
// register each element, but the stub saves them anyway and steps over the red zone.
std::arch::global_asm!(
    ".globl arkfix_unstasis_guard",
    ".hidden arkfix_unstasis_guard",
    ".type arkfix_unstasis_guard, @function",
    "arkfix_unstasis_guard:",
    "lea rsp, [rsp - 128]",
    "push rax",
    "push rcx",
    "push rdx",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "mov rdi, rbx",
    "call {check}@PLT",
    "mov rsi, rax",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "lea rsp, [rsp + 128]",
    "test rsi, rsi",
    "jz 2f",
    "mov r8d, dword ptr [rsi + 0x350]",
    "jmp qword ptr [rip + 3f]",
    "2:",
    "jmp qword ptr [rip + 4f]",
    ".p2align 3",
    "3:",
    ".quad {resume}",
    "4:",
    ".quad {skip}",
    check = sym guard_entry,
    resume = const RESUME_ADDR,
    skip = const SKIP_ADDR,
);

unsafe extern "C" {
    fn arkfix_unstasis_guard();
}

pub(crate) fn install() -> Result<(), String> {
    unsafe { crate::hotswap::attach_hook_replace(SITE_ADDR, &SITE_BYTES, arkfix_unstasis_guard as *const () as usize) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A fake heap: an object array with one chunk, and objects as word maps.
    struct Fake {
        words: HashMap<usize, usize>,
    }
    impl Mem for Fake {
        fn word(&self, addr: usize) -> usize {
            *self.words.get(&addr).unwrap_or(&0)
        }
        fn dword(&self, addr: usize) -> u32 {
            *self.words.get(&addr).unwrap_or(&0) as u32
        }
    }
    const CHUNKS: usize = 0x7000_0000;
    const CHUNK0: usize = 0x7100_0000;

    impl Fake {
        fn new() -> Self {
            let mut words = HashMap::new();
            words.insert(OBJ_CHUNKS_ADDR, CHUNKS);
            words.insert(OBJ_NUM_ADDR, 100);
            words.insert(CHUNKS, CHUNK0);
            Fake { words }
        }
        fn object(&mut self, at: usize, idx: usize, flags: u32) {
            self.words.insert(at + OBJ_INDEX, idx);
            self.words.insert(at + OBJ_FLAGS, flags as usize);
            self.words.insert(CHUNK0 + idx * 16, at);
        }
        fn actor(&mut self, at: usize, idx: usize, comp: usize) {
            self.object(at, idx, 0);
            self.words.insert(at + ACTOR_STASIS_CHECK_COMPONENT, comp);
        }
    }

    #[test]
    fn live_actor_with_component_is_swept() {
        let mut m = Fake::new();
        m.object(0x20_000, 2, 0);
        m.actor(0x10_000, 1, 0x20_000);
        assert_eq!(entry_component(0x10_000, &m), 0x20_000);
    }

    /// The Ragnarok crash: the actor is still registered but its StasisCheckComponent is
    /// null. The stock sweep reads [0+0x350] and faults; the guard skips the entry.
    #[test]
    fn null_stasis_check_component_is_skipped() {
        let mut m = Fake::new();
        m.actor(0x10_000, 1, 0);
        assert_eq!(entry_component(0x10_000, &m), 0);
    }

    /// An actor freed after it was destroyed without leaving the set: jemalloc hands the
    /// page back zeroed, so its index reads 0 and slot 0 holds some other object.
    #[test]
    fn freed_actor_is_skipped() {
        let mut m = Fake::new();
        m.object(0x30_000, 0, 0);
        assert_eq!(entry_component(0x10_000, &m), 0);
        // Reused by another object at a different slot: still not this entry's actor.
        m.words.insert(0x10_000 + OBJ_INDEX, 5);
        m.words.insert(CHUNK0 + 5 * 16, 0x50_000);
        assert_eq!(entry_component(0x10_000, &m), 0);
    }

    #[test]
    fn pending_kill_or_unreachable_actor_is_skipped() {
        for flags in [0x4000u32, 0x100] {
            let mut m = Fake::new();
            m.object(0x20_000, 2, 0);
            m.actor(0x10_000, 1, 0x20_000);
            m.words.insert(0x10_000 + OBJ_FLAGS, flags as usize);
            assert_eq!(entry_component(0x10_000, &m), 0, "flags {flags:#x}");
        }
    }

    #[test]
    fn dead_component_is_skipped() {
        let mut m = Fake::new();
        m.object(0x20_000, 2, 0x4000);
        m.actor(0x10_000, 1, 0x20_000);
        assert_eq!(entry_component(0x10_000, &m), 0);
    }

    #[test]
    fn out_of_range_index_is_skipped() {
        let mut m = Fake::new();
        m.actor(0x10_000, 1, 0x20_000);
        m.words.insert(0x10_000 + OBJ_INDEX, 0xffff_ffff);
        assert_eq!(entry_component(0x10_000, &m), 0);
        m.words.insert(0x10_000 + OBJ_INDEX, 100);
        assert_eq!(entry_component(0x10_000, &m), 0);
    }

    /// The bytes the guard replaces are the two loads from the crash disassembly, and the
    /// resume point is the instruction right after them.
    #[test]
    fn site_is_the_two_crash_loads() {
        assert_eq!(&SITE_BYTES[..7], &[0x48, 0x8b, 0xb3, 0x50, 0x01, 0x00, 0x00]); // mov rsi,[rbx+0x150]
        assert_eq!(&SITE_BYTES[7..], &[0x44, 0x8b, 0x86, 0x50, 0x03, 0x00, 0x00]); // mov r8d,[rsi+0x350]
        assert_eq!(RESUME_ADDR, SITE_ADDR + SITE_BYTES.len());
        assert!(SKIP_ADDR > RESUME_ADDR);
    }
}
