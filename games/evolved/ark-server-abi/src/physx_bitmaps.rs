//! PhysX 3.4's broadphase AABB manager on the Linux server reads every word of three handle
//! bitmaps on every simulation step, whether or not anything changed (Stage 107).
//!
//! `physx::Bp::SimpleAABBManager::updateAABBsAndBP` (Linux 0x3e4d430, exported) walks the added,
//! changed and removed handle maps (`Cm::BitMap`: words at `+0x88/+0x98/+0xa8`, word count with
//! the sign bit as an ownership flag at `+0x90/+0xa0/+0xb0`, `rbx` = the manager). For each it
//! inlines `BitMap::findLast()`, a scan from the top word down to the last non-zero word, then
//! walks words `0..=last`, skipping zero words one at a time. The maps are sized for every bounds
//! handle in the scene (TheIsland 489,617 static bodies, Gen2 3,177,883), and only a few handles
//! change a step, so nearly every word read is zero: `openark vps profile fns <run> --addr
//! updateAABBsAndBP` put 533 of 535 self samples on these six loops (TheIsland default, route
//! run-nq4mpv; 0.97 s of 18.2 game-thread CPU-s on the empty map, run-nqlhn1).
//!
//! Each site below is one whole loop (or a walk's per-word head) and the registers it leaves.
//! arkfix `physx_bitmaps.rs` replaces each with a stub that reads the same words 64 bytes at a
//! time and leaves the same registers: same answer, same handles, same order.

/// `updateAABBsAndBP` itself, for the record (exported, so the symbol table names it).
pub const UPDATE_AABBS_AND_BP: usize = 0x3e4d430;

/// Where a `findLast` scan reads the bitmap and puts its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindLastOut {
    /// `ecx = eax = last + 1` (words to walk), or `ecx = 1, eax = 0` when no word is set.
    Ecx,
    /// `r15d = eax = last + 1`, `ecx = last`, or `r15d = 1, eax = 0, ecx = 0` when no word is set;
    /// with a zero word count `ecx` keeps its value.
    R15,
}

/// One inlined `BitMap::findLast()`: `mov eax, 0x7fffffff; and eax, [rbx+count]; ...` down to the
/// first instruction after it (`resume`). Nothing else branches into `site..resume`.
#[derive(Clone, Copy, Debug)]
pub struct FindLastSite {
    pub name: &'static str,
    pub site: usize,
    pub bytes: &'static [u8],
    pub resume: usize,
    /// `[rbx + count]`: the word count (low 31 bits).
    pub count: usize,
    /// `[rsp + words]`: the word pointer the function keeps on its stack.
    pub words: usize,
    pub out: FindLastOut,
}

/// One walk's per-word head: `mov rax, [rsp+words]; mov r12d, [rax+r14*4]; test r12d, r12d;
/// je zero`. A set word continues at `process`; a zero word at `zero` (`inc r14`, compare with the
/// end, loop back to `site`, else fall to `exit`). At `exit`: `r14 = end`, `r12d = 0`, and for the
/// walks whose end sits at `[rsp+0x40]`, `eax = end`.
#[derive(Clone, Copy, Debug)]
pub struct WalkSite {
    pub name: &'static str,
    pub site: usize,
    pub bytes: &'static [u8],
    pub process: usize,
    pub zero: usize,
    pub exit: usize,
    pub words: usize,
    /// Where the walk's end (exclusive word index) is: `[rsp + 0x40]` or `r15d`.
    pub end: WalkEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkEnd {
    Rsp40,
    R15,
}

/// `[rsp + WALK_END_RSP]`: where the added and removed walks keep their end (`findLast`'s answer).
pub const WALK_END_RSP: usize = 0x40;

pub const FIND_LAST_ADDED: FindLastSite = FindLastSite {
    name: "added findLast",
    site: 0x3e4d539,
    bytes: &[
        0xb8, 0xff, 0xff, 0xff, 0x7f, 0x23, 0x83, 0x90, 0x00, 0x00, 0x00, 0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84,
        0x00, 0x00, 0x00, 0x00, 0x00, 0xb9, 0x01, 0x00, 0x00, 0x00, 0x85, 0xc0, 0x74, 0x18, 0xff, 0xc8, 0x89, 0xc1,
        0x48, 0x8b, 0x54, 0x24, 0x48, 0x83, 0x3c, 0x8a, 0x00, 0x74, 0xe8, 0x25, 0xff, 0xff, 0xff, 0x07, 0xff, 0xc0,
        0x89, 0xc1,
    ],
    resume: 0x3e4d571,
    count: 0x90,
    words: 0x48,
    out: FindLastOut::Ecx,
};

pub const FIND_LAST_CHANGED: FindLastSite = FindLastSite {
    name: "changed findLast",
    site: 0x3e4d692,
    bytes: &[
        0xb8, 0xff, 0xff, 0xff, 0x7f, 0x23, 0x83, 0xb0, 0x00, 0x00, 0x00, 0x41, 0xbf, 0x01, 0x00, 0x00, 0x00, 0x66,
        0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x85, 0xc0, 0x74, 0x19, 0xff, 0xc8,
        0x89, 0xc1, 0x48, 0x8b, 0x54, 0x24, 0x38, 0x83, 0x3c, 0x8a, 0x00, 0x74, 0xed, 0x25, 0xff, 0xff, 0xff, 0x07,
        0xff, 0xc0, 0x41, 0x89, 0xc7,
    ],
    resume: 0x3e4d6cd,
    count: 0xb0,
    words: 0x38,
    out: FindLastOut::R15,
};

pub const FIND_LAST_REMOVED: FindLastSite = FindLastSite {
    name: "removed findLast",
    site: 0x3e4db75,
    bytes: &[
        0xb8, 0xff, 0xff, 0xff, 0x7f, 0x23, 0x83, 0xa0, 0x00, 0x00, 0x00, 0xb9, 0x01, 0x00, 0x00, 0x00, 0x85, 0xc0,
        0x74, 0x18, 0xff, 0xc8, 0x89, 0xc1, 0x48, 0x8b, 0x54, 0x24, 0x48, 0x83, 0x3c, 0x8a, 0x00, 0x74, 0xe8, 0x25,
        0xff, 0xff, 0xff, 0x07, 0xff, 0xc0, 0x89, 0xc1,
    ],
    resume: 0x3e4dba1,
    count: 0xa0,
    words: 0x48,
    out: FindLastOut::Ecx,
};

pub const WALK_ADDED: WalkSite = WalkSite {
    name: "added walk",
    site: 0x3e4d580,
    bytes: &[0x48, 0x8b, 0x44, 0x24, 0x48, 0x46, 0x8b, 0x24, 0xb0, 0x45, 0x85, 0xe4, 0x74, 0x7c],
    process: 0x3e4d58e,
    zero: 0x3e4d60a,
    exit: 0x3e4d61a,
    words: 0x48,
    end: WalkEnd::Rsp40,
};

pub const WALK_CHANGED: WalkSite = WalkSite {
    name: "changed walk",
    site: 0x3e4d700,
    bytes: &[0x48, 0x8b, 0x44, 0x24, 0x38, 0x46, 0x8b, 0x24, 0xb0, 0x45, 0x85, 0xe4, 0x0f, 0x84, 0xff, 0x00, 0x00, 0x00],
    process: 0x3e4d712,
    zero: 0x3e4d811,
    exit: 0x3e4d81d,
    words: 0x38,
    end: WalkEnd::R15,
};

pub const WALK_REMOVED: WalkSite = WalkSite {
    name: "removed walk",
    site: 0x3e4dbb0,
    bytes: &[0x48, 0x8b, 0x44, 0x24, 0x48, 0x46, 0x8b, 0x24, 0xb0, 0x45, 0x85, 0xe4, 0x74, 0x7c],
    process: 0x3e4dbbe,
    zero: 0x3e4dc3a,
    exit: 0x3e4dc4a,
    words: 0x48,
    end: WalkEnd::Rsp40,
};

/// `BitMap::findLast()` as compiled into the sites: the number of words to walk (`last + 1`), or 1
/// when no word is set. `count` is the raw field (sign bit = ownership flag, masked off).
pub fn find_last_words(words: &[u32], count: u32) -> u32 {
    let n = (count & 0x7fff_ffff) as usize;
    match words[..n].iter().rposition(|&w| w != 0) {
        Some(i) => ((i as u32) & 0x07ff_ffff) + 1,
        None => 1,
    }
}

/// The walk's next set word at or after `from`, before `end`, or `end` when none is.
pub fn next_set_word(words: &[u32], from: u32, end: u32) -> u32 {
    (from..end).find(|&i| words[i as usize] != 0).unwrap_or(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_site_ends_where_the_next_instruction_starts() {
        for s in [FIND_LAST_ADDED, FIND_LAST_CHANGED, FIND_LAST_REMOVED] {
            assert_eq!(s.site + s.bytes.len(), s.resume, "{}", s.name);
            // `mov eax, 0x7fffffff; and eax, [rbx + count]`
            assert_eq!(&s.bytes[..7], &[0xb8, 0xff, 0xff, 0xff, 0x7f, 0x23, 0x83]);
            assert_eq!(s.bytes[7] as usize, s.count);
        }
        for w in [WALK_ADDED, WALK_CHANGED, WALK_REMOVED] {
            assert_eq!(w.site + w.bytes.len(), w.process, "{}", w.name);
            assert_eq!(&w.bytes[..4], &[0x48, 0x8b, 0x44, 0x24]);
            assert_eq!(w.bytes[4] as usize, w.words);
            assert!(w.zero > w.process && w.exit > w.zero, "{}", w.name);
        }
    }

    #[test]
    fn find_last_matches_the_compiled_loop() {
        assert_eq!(find_last_words(&[], 0), 1);
        assert_eq!(find_last_words(&[0, 0, 0], 3), 1);
        assert_eq!(find_last_words(&[1, 0, 0], 3), 1);
        assert_eq!(find_last_words(&[0, 0, 8], 3), 3);
        // The sign bit is PhysX's "memory not owned" flag, not part of the count.
        assert_eq!(find_last_words(&[0, 5, 0], 0x8000_0003), 2);
        assert_eq!(next_set_word(&[0, 0, 4, 0], 0, 4), 2);
        assert_eq!(next_set_word(&[0, 0, 4, 0], 3, 4), 4);
    }
}
