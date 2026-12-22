//! `loadfix.missing_movie`: a start-up movie that isn't there is closed once, not over and over.
//!
//! ARK plays its movie on a loop while the first map loads. Without the file (Tiny ships none) every tick of the drawing
//! thread closes the failed Windows video session and opens the next, until loading ends. Starts that go straight into a
//! map then crashed about one time in three, on memory ARK had already given back, with or without our client (Dec 22
//! 2026). Closing it once and calling the movie done is what ARK does for a movie that doesn't loop.

use std::ffi::c_void;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Acquire;

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::ptr::GamePtr;

const SYM_TICK: &str = "?Tick@FMediaFoundationMovieStreamer@@UEAA_NM@Z";
const SYM_CLOSE: &str = "?CloseMovie@FMediaFoundationMovieStreamer@@AEAAXXZ";
const PROLOGUE_TICK: &[u8] = &[0x48, 0x89, 0x5c, 0x24, 0x10, 0x57, 0x48, 0x83, 0xec, 0x40, 0x48, 0x8b, 0x59, 0x38];

/// `FMediaFoundationMovieStreamer`
const VIDEO_PLAYER: usize = 0x58;
const ALWAYS_LOOP: usize = 0x68;
/// `FVideoPlayer`
const MEDIA_SOURCE: usize = 0x20;
const FINISHED: usize = 0x28;

type TickFn = unsafe extern "system" fn(*mut c_void, f32) -> bool;
type CloseFn = unsafe extern "system" fn(*mut c_void);

static TICK: AtomicUsize = AtomicUsize::new(0);
static CLOSE: AtomicUsize = AtomicUsize::new(0);

/// The movie is over without its file ever having been opened, and ARK would open the same one again.
fn never_opened(streamer: usize) -> Option<bool> {
    let streamer = GamePtr::<c_void>::new(streamer)?;
    let player = GamePtr::<c_void>::new(streamer.read_at::<usize>(VIDEO_PLAYER)?)?;
    Some(streamer.read_at::<u8>(ALWAYS_LOOP)? != 0 && player.read_at::<i32>(FINISHED)? != 0 && player.read_at::<usize>(MEDIA_SOURCE)? == 0)
}

unsafe extern "system" fn tick(this: *mut c_void, seconds: f32) -> bool {
    if never_opened(this.addr()) != Some(true) {
        return unsafe { transmute_addr::<TickFn>(TICK.load(Acquire))(this, seconds) };
    }
    unsafe { transmute_addr::<CloseFn>(CLOSE.load(Acquire))(this) };
    crate::log("loadfix: the start-up movie's file is missing; closed once instead of reopening it until the map is in");
    true
}

pub fn install() {
    let done = crate::ue::sym(SYM_CLOSE).zip(crate::ue::sym(SYM_TICK)).ok_or("not found").and_then(|(close, at)| {
        CLOSE.store(close, std::sync::atomic::Ordering::Release);
        unsafe { crate::host::hook_detour(at, PROLOGUE_TICK, fn_addr(tick as TickFn), &TICK) }
    });
    if let Err(why) = done {
        crate::log(&format!("loadfix: missing start-up movie: off, {why}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(finished: i32, source: usize, looping: u8) -> Option<bool> {
        let (mut player, mut streamer) = ([0usize; 6], [0usize; 14]);
        player[MEDIA_SOURCE / 8] = source;
        player[FINISHED / 8] = finished as usize;
        streamer[VIDEO_PLAYER / 8] = player.as_ptr().expose_provenance();
        streamer[ALWAYS_LOOP / 8] = looping as usize;
        never_opened(streamer.as_ptr().expose_provenance())
    }

    #[test]
    fn only_a_looping_movie_that_never_opened_is_ended() {
        assert_eq!(asks(1, 0, 1), Some(true));
        assert_eq!(asks(0, 0, 1), Some(false), "still opening");
        assert_eq!(asks(1, 0x1000, 1), Some(false), "a real movie that ended loops as before");
        assert_eq!(asks(1, 0, 0), Some(false), "ARK moves on to the next one itself");
        assert_eq!(never_opened([0usize; 14].as_ptr().expose_provenance()), None, "nothing is playing");
    }
}
