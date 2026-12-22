//! Name tags stop rebuilding the picture settings of the whole view.
//!
//! To place its text, everything the HUD draws in the world (a tame's name tag, a player's, a dropped item's) builds a
//! complete camera view with `ULocalPlayer::CalcSceneView` and uses it once, to turn a place in the world into a place
//! on the screen. Most of that work blends every post-process volume and copies their materials: 2.4 of 28 ms a frame
//! next to 200 tames, thrown away each time.
//!
//! `CalcSceneView` has its own switch to leave that out (its last argument). It still works out the camera, the matrices
//! and the screen rectangle afresh, so the text lands on the same pixels. What else it leaves out: the view extensions,
//! the hidden-component list, the cached frustum, and the screen-percentage rectangle, which does move text. So the first
//! view of each HUD draw stays stock (it sets the frustum), and later ones use the switch only when that first one was not
//! scaled.
//!
//! `ARK_HUD_VIEW_CHECK=1` builds the short view and two stock ones every time and compares everything from the rectangles
//! to the picture settings. Words that differ between the two stock views were never set by the engine; any other
//! difference in the short one counts (must be 0). The game gets a stock one. It logs the counts and both times.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::ptr::GamePtr;

use crate::opt_registry::{self, ids};

const SYM_DRAW_HUD: &str = "?DrawUIHUD@AShooterHUD@@UEAAXPEAVUCanvas@@@Z";
/// mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi; mov eax,5968h
const PROLOGUE_DRAW_HUD: &[u8] = &[0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0xb8, 0x68, 0x59, 0x00, 0x00];
const SYM_VIEW: &str = "?CalcSceneView@ULocalPlayer@@QEAAPEAVFSceneView@@PEAVFSceneViewFamily@@AEAVFVector@@AEAVFRotator@@PEAVFViewport@@PEAVFViewElementDrawer@@W4EStereoscopicPass@@_N6@Z";
/// mov r11,rsp; push rbp; push rsi; push rdi; push r12; push r13; push r14; push r15
const PROLOGUE_VIEW: &[u8] = &[0x4c, 0x8b, 0xdc, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57];

/// `FSceneView` (client PDB).
mod view {
    pub const RECT: usize = 0x30;
    pub const UNSCALED_RECT: usize = 0x40;
    pub const FINAL_SETTINGS: usize = 0x828;
}

type DrawHudFn = unsafe extern "system" fn(usize, usize);
/// This, family, location out, rotation out, viewport, drawer, eye, screenshot, and "leave the picture settings out".
type ViewFn = unsafe extern "system" fn(usize, usize, usize, usize, usize, usize, u32, u8, u8) -> usize;

static DRAW_HUD: AtomicUsize = AtomicUsize::new(0);
static VIEW: AtomicUsize = AtomicUsize::new(0);

/// Whose view it is and where it is drawn: player, viewport, eye, screenshot.
type Of = (usize, usize, u32, u8);

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum Hud {
    /// Not drawing the HUD: every view is stock.
    #[default]
    Outside,
    /// Drawing it, no view built yet.
    Fresh,
    /// The first view of this draw, and whether its rectangle was left unscaled.
    Seen(Of, bool),
}

thread_local! {
    static HUD: Cell<Hud> = const { Cell::new(Hud::Outside) };
}

impl Hud {
    /// Whether a view like this may leave the picture settings out.
    fn may_skip(self, of: Of) -> bool {
        self == Self::Seen(of, true)
    }
}

unsafe extern "system" fn draw_hud(hud: usize, canvas: usize) {
    let stock: DrawHudFn = unsafe { transmute_addr(DRAW_HUD.load(Relaxed)) };
    let on = opt_registry::is_enabled(ids::CPUFIX_HUD_VIEW);
    let before = HUD.replace(if on { Hud::Fresh } else { Hud::Outside });
    // SAFETY: the engine's own call.
    unsafe { stock(hud, canvas) };
    HUD.set(before);
}

unsafe extern "system" fn calc_view(player: usize, family: usize, location: usize, rotation: usize, viewport: usize, drawer: usize, eye: u32, screenshot: u8, skip: u8) -> usize {
    let stock: ViewFn = unsafe { transmute_addr(VIEW.load(Relaxed)) };
    // SAFETY: the engine's own call, with its own switch.
    let build = |skip: u8| unsafe { stock(player, family, location, rotation, viewport, drawer, eye, screenshot, skip) };
    let hud = HUD.get();
    if hud == Hud::Outside || skip != 0 || drawer != 0 {
        return build(skip);
    }
    let of = (player, viewport, eye, screenshot);
    if hud.may_skip(of) {
        return if checking() { check(build) } else { build(1) };
    }
    let made = build(0);
    let rect = |off| GamePtr::<()>::new(made)?.read_at::<[i32; 4]>(off);
    if hud == Hud::Fresh
        && let Some((scaled, whole)) = rect(view::RECT).zip(rect(view::UNSCALED_RECT))
    {
        HUD.set(Hud::Seen(of, scaled == whole));
    }
    made
}

fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARK_HUD_VIEW_CHECK").is_ok_and(|v| v == "1"))
}

const WORDS: usize = (view::FINAL_SETTINGS - view::RECT) / 4;
/// Views whose stock twins teach which words the engine leaves unset, before the short ones are judged.
const LEARN: u64 = 20_000;

/// Views built, judged words that differed, and nanoseconds of the short and the stock way.
static TALLY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Words that ever differed between two stock views of the same moment.
static UNSET: [AtomicU64; WORDS.div_ceil(64)] = [const { AtomicU64::new(0) }; WORDS.div_ceil(64)];

fn check(build: impl Fn(u8) -> usize) -> usize {
    let timed = |skip| {
        let started = Instant::now();
        (build(skip), started.elapsed().as_nanos() as u64)
    };
    // All of them end up in the caller's view family, which frees them.
    let ((short, short_ns), (stock, stock_ns), twin) = (timed(1), timed(0), build(0));
    let words = |v: usize| {
        let at = GamePtr::<()>::new(v)?;
        (0..WORDS).map(|i| at.read_at::<u32>(view::RECT + i * 4)).collect::<Option<Vec<_>>>()
    };
    let add = |i: usize, n: u64| TALLY[i].fetch_add(n, Relaxed) + n;
    let (n, a, b) = (add(0, 1), add(2, short_ns), add(3, stock_ns));
    let (Some(short), Some(kept), Some(twin)) = (words(short), words(stock), words(twin)) else {
        return stock;
    };
    let unset = |i: usize| UNSET[i / 64].load(Relaxed) >> (i % 64) & 1 != 0;
    for i in (0..WORDS).filter(|&i| kept[i] != twin[i]) {
        UNSET[i / 64].fetch_or(1 << (i % 64), Relaxed);
    }
    let names = |pick: &dyn Fn(usize) -> bool| (0..WORDS).filter(|&i| pick(i)).map(|i| format!("+{:#x}", view::RECT + i * 4)).collect::<Vec<_>>().join(" ");
    let different = if n > LEARN { names(&|i| short[i] != kept[i] && !unset(i)) } else { String::new() };
    let wrong = add(1, !different.is_empty() as u64);
    if n % 20_000 == 1 || (!different.is_empty() && wrong < 20) {
        crate::log(&format!(
            "cpufix: hud view check: {n} views, {} judged, {wrong} differ; short {:.1} us, stock {:.1} us each; now: [{different}]; unset by the engine: [{}]",
            n.saturating_sub(LEARN),
            a as f64 / n as f64 / 1e3,
            b as f64 / n as f64 / 1e3,
            names(&unset)
        ));
    }
    stock
}

pub(super) fn install(at: &impl Fn(&str) -> Option<usize>) {
    let (Some(hud), Some(view)) = (at(SYM_DRAW_HUD), at(SYM_VIEW)) else {
        crate::log("cpufix: hud view skipped (this build's names are missing)");
        return;
    };
    // SAFETY: whole-instruction prologues of functions with these signatures. Without the HUD hook every view stays stock.
    let hooked = unsafe {
        crate::host::hook_detour(view, PROLOGUE_VIEW, fn_addr(calc_view as ViewFn), &VIEW)
            .and_then(|_| crate::host::hook_detour(hud, PROLOGUE_DRAW_HUD, fn_addr(draw_hud as DrawHudFn), &DRAW_HUD))
    };
    match hooked {
        Ok(_) => crate::log("cpufix: hud view installed"),
        Err(why) => crate::log(&format!("cpufix: hud view skipped ({why})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_later_unscaled_view_of_the_same_kind_may_skip() {
        let of: Of = (1, 2, 0, 0);
        assert!(!Hud::Outside.may_skip(of));
        assert!(!Hud::Fresh.may_skip(of));
        assert!(!Hud::Seen(of, false).may_skip(of));
        assert!(Hud::Seen(of, true).may_skip(of));
        for other in [(9, 2, 0, 0), (1, 9, 0, 0), (1, 2, 1, 0), (1, 2, 0, 1)] {
            assert!(!Hud::Seen(of, true).may_skip(other));
        }
    }

    /// A pretend `CalcSceneView`: remembers its last argument and returns a view whose rectangle is scaled or not.
    #[test]
    fn a_hud_draw_builds_one_stock_view_then_short_ones() {
        thread_local! {
            static ASKED: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(vec![]) };
            static MADE: [u64; 16] = std::array::from_fn(|i| if (6..10).contains(&i) { 0x438_0000_0780 } else { 0 });
        }
        unsafe extern "system" fn stock(_: usize, _: usize, _: usize, _: usize, _: usize, _: usize, _: u32, _: u8, skip: u8) -> usize {
            ASKED.with_borrow_mut(|a| a.push(skip));
            MADE.with(|m| m.as_ptr().expose_provenance())
        }
        VIEW.store(fn_addr(stock as ViewFn), Relaxed);
        let ask = |player: usize, drawer: usize| unsafe { calc_view(player, 0, 0, 0, 2, drawer, 0, 0, 0) };
        ask(1, 0);
        HUD.set(Hud::Fresh);
        for (player, drawer) in [(1, 0), (1, 0), (1, 0), (7, 0), (1, 5)] {
            ask(player, drawer);
        }
        HUD.set(Hud::Outside);
        ask(1, 0);
        assert_eq!(ASKED.take(), [0, 0, 1, 1, 0, 0, 0]);
    }
}
