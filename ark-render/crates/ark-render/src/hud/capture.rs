//! The bench script's `ui-dump`: the `DrawList`s this payload's UI handed `FCanvas` during one
//! `AShooterHUD::DrawHUD`, tagged by who drew them (`draw_hud_hook` names each source before it
//! draws), kept once a step asks for a frame. Unasked it costs an atomic load per frame and per
//! submitted list. Game thread.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};

use ::ark_ui::draw_cmd::DrawList;

static ARMED: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// One HUD frame's submitted lists, in draw order.
pub struct Frame {
    /// HUD frames drawn since the payload loaded, this one included.
    pub frame: u64,
    pub viewport: (f32, f32),
    pub lists: Vec<(&'static str, DrawList)>,
}

struct Capture {
    source: &'static str,
    drawing: Option<Frame>,
    done: Option<Frame>,
}

static CAPTURE: Mutex<Capture> = Mutex::new(Capture { source: "hud", drawing: None, done: None });

/// Start of `DrawHUD`, before any of this payload's UI draws.
pub fn begin_frame(w: f32, h: f32) {
    let frame = FRAMES.fetch_add(1, Relaxed) + 1;
    if !ARMED.load(Acquire) {
        return;
    }
    if let Ok(mut c) = CAPTURE.lock() {
        c.source = "hud";
        c.drawing = Some(Frame { frame, viewport: (w, h), lists: Vec::new() });
    }
}

/// Who draws next (`pings`, `wheel`, `map`, `phone`, `chat`, `reload-card`).
pub fn source(name: &'static str) {
    if ARMED.load(Acquire)
        && let Ok(mut c) = CAPTURE.lock()
    {
        c.source = name;
    }
}

/// Every `CanvasCtx::submit_draw_list`.
pub fn record(list: &DrawList) {
    if list.cmds.is_empty() || !ARMED.load(Acquire) {
        return;
    }
    if let Ok(mut c) = CAPTURE.lock() {
        let c = &mut *c;
        if let Some(f) = c.drawing.as_mut() {
            f.lists.push((c.source, list.clone()));
        }
    }
}

/// End of `DrawHUD`: the frame is whole.
pub fn end_frame() {
    if ARMED.load(Acquire)
        && let Ok(mut c) = CAPTURE.lock()
        && let Some(f) = c.drawing.take()
    {
        c.done = Some(f);
    }
}

/// Starts keeping frames. Returns the frame count now: `take_after` it gives a frame drawn whole after this call.
pub fn arm() -> u64 {
    ARMED.store(true, Release);
    FRAMES.load(Relaxed)
}

pub fn take_after(n: u64) -> Option<Frame> {
    CAPTURE.lock().ok()?.done.take_if(|f| f.frame > n)
}

pub fn disarm() {
    ARMED.store(false, Release);
    if let Ok(mut c) = CAPTURE.lock() {
        c.drawing = None;
        c.done = None;
    }
}
