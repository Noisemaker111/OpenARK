//! Fetch-ahead for the texture-streaming loop (`FStreamingManagerTexture::UpdateStreamingTextures`).
//!
//! Every frame the game walks a slice of all its streaming textures and refreshes a few numbers per
//! texture. `UpdateCachedInfo` reads three objects scattered over the heap and then the clock
//! (`ShouldMipLevelsBeForcedResident`), and a clock read makes the processor finish every read before
//! it, so the loop waits for memory one texture at a time. Stock does ask for the texture early, but
//! only right before using it. This asks for the whole slice first, then runs the game's own loop
//! unchanged: same textures, same order, same results.

use std::sync::atomic::AtomicUsize;

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::ptr::{DefaultUserAddr, GamePtr};
use game_toolkit::warm::{Reads, fetch_rows};

use crate::opt_registry::{self, ids};

const SYM_UPDATE_STREAMING_TEXTURES: &str =
    "?UpdateStreamingTextures@FStreamingManagerTexture@@IEAAXAEAUFStreamingContext@@HH@Z";
/// push rbx; push rbp; push r12; push r13; sub rsp,38h; mov r12,rdx; mov r13,rcx
const PROLOGUE_UPDATE_STREAMING_TEXTURES: &[u8] = &[
    0x40, 0x53, 0x55, 0x41, 0x54, 0x41, 0x55, 0x48, 0x83, 0xec, 0x38, 0x4c, 0x8b, 0xe2, 0x4c, 0x8b, 0xe9,
];

/// `FStreamingManagerTexture`, from the client PDB.
mod manager {
    pub const STREAMING_TEXTURES_DATA: usize = 0x100;
    pub const STREAMING_TEXTURES_NUM: usize = 0x108;
    pub const CURRENT_INDEX: usize = 0x110;
}

/// What `UpdateCachedInfo` reads (`02a3fc90`): rows are `FStreamingTexture` (0xA8 bytes, `Texture` first);
/// in the `UTexture2D` +0x44..0x58, +0x98..0xB4, +0xE0..0xF8 and +0x150; behind it `Resource` (+0x58) at
/// +0x48 and `PlatformData` (+0xF8) at +0x18.
const READS: Reads = Reads { stride: 0xa8, object: &[0x40, 0x80, 0xc0, 0x140], behind: &[(0x58, 0x48), (0xf8, 0x18)] };

type UpdateFn = unsafe extern "system" fn(usize, usize, i32, i32);
static ORIG: AtomicUsize = AtomicUsize::new(0);

/// The rows the game is about to walk: its own arithmetic (`02a47221..02a47247`), with 32-bit wrap.
fn slice(num: i32, current: i32, stage: i32, stages: i32) -> Option<(usize, usize)> {
    let from = if stage == 0 { 0 } else { current };
    let to = stage.wrapping_add(1).wrapping_mul(num).checked_div(stages)?;
    (from >= 0 && from < to && to <= num).then_some((from as usize, to as usize))
}

unsafe extern "system" fn update_streaming_textures(this: usize, context: usize, stage: i32, stages: i32) {
    if opt_registry::is_enabled(ids::CPUFIX_STREAM_FETCH_AHEAD) {
        if let Some(m) = GamePtr::<u8, DefaultUserAddr>::new(this) {
            let rows = m.read_at::<usize>(manager::STREAMING_TEXTURES_DATA).unwrap_or(0);
            let num = m.read_at::<i32>(manager::STREAMING_TEXTURES_NUM).unwrap_or(0);
            let current = m.read_at::<i32>(manager::CURRENT_INDEX).unwrap_or(-1);
            if let Some((from, to)) = slice(num, current, stage, stages) {
                // SAFETY: the game reads these same rows and objects next, on this thread.
                unsafe { fetch_rows(rows, from, to, &READS) };
            }
        }
    }
    let original: UpdateFn = unsafe { transmute_addr(ORIG.load(std::sync::atomic::Ordering::Relaxed)) };
    unsafe { original(this, context, stage, stages) }
}

pub(super) fn install(at: &dyn Fn(&str) -> Option<usize>) {
    let Some(addr) = at(SYM_UPDATE_STREAMING_TEXTURES) else {
        crate::log("cpufix: texture-streaming fetch-ahead skipped (symbol missing)");
        return;
    };
    match unsafe { crate::host::hook_detour(addr, PROLOGUE_UPDATE_STREAMING_TEXTURES, fn_addr(update_streaming_textures as UpdateFn), &ORIG) } {
        Ok(_) => crate::log("cpufix: texture-streaming fetch-ahead installed"),
        Err(e) => crate::log(&format!("cpufix: texture-streaming fetch-ahead skipped ({e})")),
    }
}

#[cfg(test)]
mod tests {
    use super::slice;

    #[test]
    fn covers_exactly_the_rows_the_game_walks() {
        // Five stages over 8,003 textures: every row once, none past the end.
        let (mut current, mut rows) = (0, 0);
        for stage in 0..5 {
            let (from, to) = slice(8003, current, stage, 5).unwrap();
            assert_eq!(from as i32, current);
            rows += to - from;
            current = to as i32;
        }
        assert_eq!((rows, current), (8003, 8003));
    }

    #[test]
    fn nothing_when_the_game_walks_nothing() {
        assert_eq!(slice(0, 0, 0, 5), None);
        assert_eq!(slice(100, 60, 1, 5), None, "the index is already past this stage");
        assert_eq!(slice(100, -1, 1, 5), None);
        assert_eq!(slice(100, 0, 0, 0), None);
        assert_eq!(slice(100, 0, 6, 5), None, "past the end of the array");
    }
}
