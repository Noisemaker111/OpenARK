//! Which thread holds FPS back: keeps one of them busy a little longer each frame and lets `perf-loop record --ab limit`
//! see how much of that the frame time takes over. A thread the frame waits for passes all of it on; one with room, none.
//!
//! Only with `ARK_SPIN` in the environment. The thread and the time come from the override file, so they change live.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use game_toolkit::call::{fn_addr, transmute_addr};

use crate::opt_registry::{OptOverrideConfig, override_file_path};

/// Once a frame on the drawing thread.
const SYM_DRAW: &str = "?InitDynamicShadows@FDeferredShadingSceneRenderer@@AEAAXAEAVFRHICommandListImmediate@@@Z";
/// mov r11,rsp; push rbp; push rbx; push rdi; push r15; lea rbp,[r11-5Fh]; sub rsp,0F8h
const PROLOGUE_DRAW: &[u8] = &[0x4c, 0x8b, 0xdc, 0x55, 0x53, 0x57, 0x41, 0x57, 0x49, 0x8d, 0x6b, 0xa1, 0x48, 0x81, 0xec, 0xf8, 0x00, 0x00, 0x00];
/// Once a frame on the thread that hands the drawing to Direct3D.
const SYM_SUBMIT: &str = "?RHIEndDrawingViewport@FD3D11DynamicRHI@@UEAAXPEAVFRHIViewport@@_N1@Z";
/// mov [rsp+18h],rbx; mov [rsp+20h],rbp; push rsi; push rdi; push r12; push r14
const PROLOGUE_SUBMIT: &[u8] = &[0x48, 0x89, 0x5c, 0x24, 0x18, 0x48, 0x89, 0x6c, 0x24, 0x20, 0x56, 0x57, 0x41, 0x54, 0x41, 0x56];

/// The sky plug-in's drawing: left out altogether, to see what its stop costs.
const SYM_SKY: &str = "?RenderFrame@FTrueSkyPlugin@@QEAAXAEAVFPostOpaqueRenderParameters@@@Z";
/// mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi; sub rsp,3F8h
const PROLOGUE_SKY: &[u8] = &[0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0xf8, 0x03, 0x00, 0x00];

type DrawFn = unsafe extern "system" fn(usize, usize);
type SubmitFn = unsafe extern "system" fn(usize, usize, u8, u8);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Thread {
    Main = 1,
    Draw = 2,
    Submit = 3,
    /// Not a thread: the sky isn't drawn.
    NoSky = 4,
}

static WHO: AtomicU32 = AtomicU32::new(0);
static NANOS: AtomicU64 = AtomicU64::new(0);
static DRAW: AtomicUsize = AtomicUsize::new(0);
static SUBMIT: AtomicUsize = AtomicUsize::new(0);
static SKY: AtomicUsize = AtomicUsize::new(0);

pub fn here(thread: Thread) {
    if WHO.load(Relaxed) == thread as u32 {
        let (began, long) = (Instant::now(), Duration::from_nanos(NANOS.load(Relaxed)));
        while began.elapsed() < long {
            std::hint::spin_loop();
        }
    }
}

unsafe extern "system" fn draw(this: usize, list: usize) {
    here(Thread::Draw);
    unsafe { transmute_addr::<DrawFn>(DRAW.load(Relaxed))(this, list) }
}

unsafe extern "system" fn submit(this: usize, viewport: usize, present: u8, lock: u8) {
    here(Thread::Submit);
    unsafe { transmute_addr::<SubmitFn>(SUBMIT.load(Relaxed))(this, viewport, present, lock) }
}

unsafe extern "system" fn sky(this: usize, what: usize) {
    if WHO.load(Relaxed) != Thread::NoSky as u32 {
        unsafe { transmute_addr::<DrawFn>(SKY.load(Relaxed))(this, what) }
    }
}

/// `draw:1.0`: the thread and milliseconds a frame.
fn parse(spec: &str) -> Option<(Thread, u64)> {
    let (who, ms) = spec.split_once(':')?;
    let who = [("main", Thread::Main), ("draw", Thread::Draw), ("submit", Thread::Submit), ("no-sky", Thread::NoSky)].into_iter().find(|(n, _)| *n == who)?.1;
    ms.parse::<f64>().ok().filter(|ms| (0.0..=20.0).contains(ms)).map(|ms| (who, (ms * 1e6) as u64))
}

pub fn install() {
    if std::env::var_os("ARK_SPIN").is_none() {
        return;
    }
    let hook = |name: &str, bytes, ours, old| crate::ue::sym(name).ok_or("not found").and_then(|at| unsafe { crate::host::hook_detour(at, bytes, ours, old) });
    let hooked = hook(SYM_DRAW, PROLOGUE_DRAW, fn_addr(draw as DrawFn), &DRAW).and_then(|_| hook(SYM_SUBMIT, PROLOGUE_SUBMIT, fn_addr(submit as SubmitFn), &SUBMIT))
        .and_then(|_| hook(SYM_SKY, PROLOGUE_SKY, fn_addr(sky as DrawFn), &SKY));
    crate::log(&format!("diag: thread to hold back comes from the override file: {hooked:?}"));
    let Some(file) = std::env::current_exe().ok().and_then(|e| Some(override_file_path(e.parent()?))) else { return };
    std::thread::spawn(move || {
        loop {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let (who, nanos) = OptOverrideConfig::parse_override_file_text(&text).get("ARK_SPIN").and_then(|s| parse(s)).map_or((0, 0), |(who, n)| (who as u32, n));
            NANOS.store(nanos, Relaxed);
            WHO.store(who, Relaxed);
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_and_a_sane_time() {
        assert_eq!(parse("draw:1.5"), Some((Thread::Draw, 1_500_000)));
        assert_eq!(parse("main:0"), Some((Thread::Main, 0)));
        for bad in ["", "draw", "card:1", "draw:-1", "draw:1000", "draw:NaN"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
