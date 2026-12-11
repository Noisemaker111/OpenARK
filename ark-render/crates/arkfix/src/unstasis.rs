//! Unstasis sweep guard at 0x299f5a0 skipping dead or freed UnstasisSet entries after handover delta loads.
use ark_server_abi::offsets::{
    ACTOR_STASIS_CHECK_COMPONENT, DEAD_FLAGS, GUOBJECT_CHUNKS, GUOBJECT_NUM, OBJ_CLASS, OBJ_FLAGS, OBJ_INDEX, OBJ_NAME,
};
use ark_server_abi::reflect::name as fname_name;
use std::sync::atomic::{AtomicU64, Ordering};

/// `mov rsi,[rbx+0x150]` (actor->StasisCheckComponent); `mov r8d,[rsi+0x350]` (its octree flags).
pub(crate) const SITE_ADDR: usize = 0x299f5a0;
pub(crate) const SITE_BYTES: [u8; 14] = [0x48, 0x8b, 0xb3, 0x50, 0x01, 0x00, 0x00, 0x44, 0x8b, 0x86, 0x50, 0x03, 0x00, 0x00];
const RESUME_ADDR: usize = 0x299f5ae;
const SKIP_ADDR: usize = 0x299f6a0;

pub(crate) trait Mem {
    fn word(&self, addr: usize) -> usize;
    fn dword(&self, addr: usize) -> u32;
}

fn is_live_object(obj: usize, m: &impl Mem) -> bool {
    is_registered(obj, m) && m.dword(obj + OBJ_FLAGS) & DEAD_FLAGS == 0
}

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

fn is_registered(obj: usize, m: &impl Mem) -> bool {
    if obj < 0x10000 {
        return false;
    }
    let idx = m.dword(obj + OBJ_INDEX) as i32;
    let num = m.dword(GUOBJECT_NUM) as i32;
    let chunks = m.word(GUOBJECT_CHUNKS);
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
    fname_name(Live.dword(class + OBJ_NAME) as i32).unwrap_or_else(|| "?".into())
}

// Entered by a 5-byte jump written over SITE_BYTES; rbx holds the actor pointer.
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
            words.insert(GUOBJECT_CHUNKS, CHUNKS);
            words.insert(GUOBJECT_NUM, 100);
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

    #[test]
    fn null_stasis_check_component_is_skipped() {
        let mut m = Fake::new();
        m.actor(0x10_000, 1, 0);
        assert_eq!(entry_component(0x10_000, &m), 0);
    }

    #[test]
    fn freed_actor_is_skipped() {
        let mut m = Fake::new();
        m.object(0x30_000, 0, 0);
        assert_eq!(entry_component(0x10_000, &m), 0);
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
}
