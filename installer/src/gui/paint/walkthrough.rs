// Tiny Install walkthrough panel: one step at a time, with its action and Cancel.
use super::super::tiny_walkthrough::{AppPresence, OWNERSHIP_HINT_AFTER, Step, Walkthrough};
use super::*;
use std::sync::atomic::Ordering;

/// Title, body and main button label for a step (`None` = no main button).
pub(super) fn copy(walk: &Walkthrough) -> (&'static str, String, Option<&'static str>) {
    let join = walk.join.is_some();
    match &walk.step {
        Step::Unlock => (
            "Unlock ARK in Steam",
            "Press Open Steam. Steam shows an Install window for ARK: click the blue Install button. \
             ARK will not really download — a few seconds later OpenARK asks Steam to stop. \
             Steam already open? Press Open Steam anyway, then Next."
                .into(),
            Some(if walk.steam_opened() { "Next" } else { "Open Steam" }),
        ),
        Step::StopDownload => (
            "Stop Steam's download",
            "ARK is unlocked. Steam now asks \"Would you like to uninstall ARK: Survival Evolved?\" — click Uninstall. \
             That only removes the download Steam just started (it reserves tens of GB). Your key stays. \
             Don't use Pause: a paused download keeps that space."
                .into(),
            Some("Show Uninstall again"),
        ),
        Step::Install { from_local: true, .. } => (
            "Installing Tiny",
            "Using the ARK already on this PC. Nothing is downloaded and your full game is not changed.".into(),
            None,
        ),
        Step::Install { .. } => ("Installing Tiny", "Downloading ARK's startup files from Steam.".into(), None),
        Step::FreeSpace { bytes } => (
            "Tiny is ready",
            format!(
                "You can delete the full ARK now to free about {} — Tiny keeps working because Steam keeps your key. \
                 Your settings, keybinds and profiles were already copied into Tiny. This is optional.",
                crate::game::format_stream_bytes(*bytes)
            ),
            Some("Uninstall full ARK"),
        ),
        Step::Ready { note } => (
            "Tiny is ready",
            note.map(str::to_string)
                .unwrap_or_else(|| format!("Tiny is installed in {}.", walk.tiny.display())),
            Some(if join { "Join" } else { "Launch ARK" }),
        ),
        Step::Failed(e) => ("Tiny Install stopped", e.clone(), Some("Try again")),
    }
}

/// Status line under the body: what OpenARK is waiting for, or download progress.
fn status(walk: &Walkthrough) -> String {
    let p = &walk.progress;
    match &walk.step {
        // Driven by what Steam has written so far, not by a clock: slow links just wait longer.
        Step::Unlock if walk.steam_opened() => match walk.last {
            Some(s) if s.has_key || s.app != AppPresence::Absent => {
                "Steam unlocked ARK. Getting ARK's file list from Steam…".into()
            }
            _ if walk.waited().is_some_and(|w| w >= OWNERSHIP_HINT_AFTER) => {
                "Still waiting for Install in Steam. If Steam asks you to buy ARK, this Steam account doesn't own it."
                    .into()
            }
            _ => "Waiting for you to click Install in Steam…".into(),
        },
        Step::Unlock => "Press the button to open Steam.".into(),
        Step::StopDownload => match walk.last {
            Some(s) if s.app == AppPresence::Paused => {
                "Steam paused the download but still holds its space. Click Uninstall in Steam.".into()
            }
            _ => "Waiting for you to click Uninstall in Steam…".into(),
        },
        Step::Install { .. } if p.setting_up.load(Ordering::Relaxed) => "Setting up Tiny…".into(),
        Step::Install { .. } => {
            let (done, total) = (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
            if total == 0 {
                "Reading Steam's file list…".into()
            } else {
                format!("{} / {} MB", done / 1_000_000, total.div_ceil(1_000_000))
            }
        }
        Step::FreeSpace { .. } if walk.steam_opened() => "Waiting for Steam to finish uninstalling…".into(),
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    g: *mut GpGraphics,
    hdc: HDC,
    dpi: u32,
    walk: &Walkthrough,
    section: HFONT,
    bold: HFONT,
    body: HFONT,
    small: HFONT,
    view_w: i32,
    view_h: i32,
    button: &mut impl FnMut(ControlId, i32, i32, i32, i32, &str, bool, bool),
) {
    let vw = view_w.max(320);
    let vh = view_h.max(360);
    let s = |n| sc(n, dpi);
    let text = |font, color, x, y, w, h, v: &str| unsafe {
        draw_text_line(hdc, font, color, v, s(x), s(y), s(w), s(h), false)
    };
    let (title, body_text, action) = copy(walk);
    let failed = matches!(walk.step, Step::Failed(_));
    let header = match walk.step.number(walk.from_full) {
        Some((n, of)) => format!("TINY INSTALL  ·  STEP {n} OF {of}"),
        None => "TINY INSTALL".into(),
    };
    text(small, MUTED, 24, 164, (vw - 160).max(120), 22, &header);
    // Step pills.
    if let Some((n, of)) = walk.step.number(walk.from_full) {
        for i in 1..=of as i32 {
            let color = if i <= n as i32 { CYAN } else { 0xff334d58 };
            unsafe { fill_round_rect(g, s(vw - 24 - of as i32 * 24 + (i - 1) * 24), s(172), s(18), s(6), s(3) as f32, color) };
        }
    }
    text(section, if failed { GOLD } else { INK }, 24, 190, vw - 48, 34, title);
    let note = match &walk.step {
        Step::Install { note: Some(n), .. } => Some(*n),
        _ => None,
    };
    let mut y = 232;
    if let Some(n) = note {
        text(bold, CYAN, 24, y, vw - 48, 24, n);
        y += 30;
    }
    unsafe {
        draw_text_wrapped(hdc, body, if failed { GOLD } else { INK }, &body_text, s(24), s(y), s(vw - 48), s(84));
    }
    y += 92;
    let line = status(walk);
    if matches!(walk.step, Step::Install { from_local: false, .. }) {
        let p = &walk.progress;
        let (done, total) = (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        let frac = if total == 0 { 0.0 } else { (done as f64 / total as f64).min(1.0) };
        unsafe {
            fill_round_rect(g, s(24), s(y), s(vw - 48), s(10), s(5) as f32, 0xff1b3540);
            if frac > 0.0 {
                fill_round_rect(g, s(24), s(y), s(((vw - 48) as f64 * frac) as i32).max(s(10)), s(10), s(5) as f32, CYAN);
            }
        }
        y += 18;
    }
    if !line.is_empty() {
        text(small, MUTED, 24, y, vw - 48, 24, &line);
    }
    let by = vh - 200;
    match (action, &walk.step) {
        (Some(label), Step::FreeSpace { .. }) => {
            button(ControlId::TinyWalkGo, 24, by, 200, 46, label, false, true);
            button(ControlId::TinyWalkAlt, 236, by, 150, 46, "Keep both", true, true);
        }
        (Some(label), _) => button(ControlId::TinyWalkGo, 24, by, 250, 46, label, true, true),
        (None, _) => {}
    }
    // Path A's free-space step closes through "Keep both"; Tiny is already installed there.
    match walk.step {
        Step::FreeSpace { .. } => {}
        Step::Ready { .. } => button(ControlId::TinyWalkCancel, vw - 144, by, 120, 46, "Close", false, true),
        _ => {
            let x = if action.is_some() { vw - 144 } else { 24 };
            button(ControlId::TinyWalkCancel, x, by, 120, 46, "Cancel", false, true)
        }
    }
}
