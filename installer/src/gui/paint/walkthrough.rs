// Tiny Install walkthrough panel: one step at a time, with its action and Cancel.
use super::super::tiny_walkthrough::{AppPresence, OWNERSHIP_HINT_AFTER, Step, Walkthrough};
use super::super::ui::{ButtonStyle, Rect, UiCtx};
use super::*;

/// Bottom-anchored action row: buttons sit just above the footer at any
/// window height (the old fixed `vh - 200` stranded them mid-window on
/// tall/resized windows). Returns (main, alt, cancel) rects.
pub(super) fn walkthrough_actions(vw: i32, vh: i32, free_space: bool, has_action: bool) -> (Option<Rect>, Option<Rect>, Rect) {
    let by = vh - 104;
    let cancel = Rect::new(vw - 144, by, 120, 46);
    if !has_action {
        return (None, None, Rect::new(24, by, 120, 46));
    }
    if free_space {
        (
            Some(Rect::new(24, by, 200, 46)),
            Some(Rect::new(236, by, 150, 46)),
            cancel,
        )
    } else {
        (Some(Rect::new(24, by, 250, 46)), None, cancel)
    }
}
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

pub(super) fn paint(g: *mut GpGraphics, hdc: HDC, dpi: u32, walk: &Walkthrough, ui: &mut UiCtx, view_w: i32, view_h: i32) {
    let theme = *ui.theme;
    let fonts = *ui.fonts;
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
    text(fonts.small, theme.muted, 24, 164, (vw - 160).max(120), 22, &header);
    // Step pills.
    if let Some((n, of)) = walk.step.number(walk.from_full) {
        for i in 1..=of as i32 {
            let color = if i <= n as i32 { theme.accent } else { 0xff334d58 };
            unsafe { fill_round_rect(g, s(vw - 24 - of as i32 * 24 + (i - 1) * 24), s(172), s(18), s(6), s(3) as f32, color) };
        }
    }
    text(fonts.section, if failed { theme.warning } else { theme.ink }, 24, 190, vw - 48, 34, title);
    let note = match &walk.step {
        Step::Install { note: Some(n), .. } => Some(*n),
        _ => None,
    };
    let mut y = 232;
    if let Some(n) = note {
        text(fonts.bold, theme.accent, 24, y, vw - 48, 24, n);
        y += 30;
    }
    unsafe {
        draw_text_wrapped(hdc, fonts.body, if failed { theme.warning } else { theme.ink }, &body_text, s(24), s(y), s(vw - 48), s(84));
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
                fill_round_rect(g, s(24), s(y), s(((vw - 48) as f64 * frac) as i32).max(s(10)), s(10), s(5) as f32, theme.accent);
            }
        }
        y += 18;
    }
    if !line.is_empty() {
        text(fonts.small, theme.muted, 24, y, vw - 48, 24, &line);
    }
    let free_space = matches!(walk.step, Step::FreeSpace { .. });
    let (go_rect, alt_rect, cancel_rect) = walkthrough_actions(vw, vh, free_space, action.is_some());
    match (action, go_rect, alt_rect) {
        (Some(label), Some(go), Some(alt)) => {
            ui.button(ControlId::TinyWalkGo, ButtonStyle::Secondary, go, label, true);
            ui.button(ControlId::TinyWalkAlt, ButtonStyle::Primary, alt, "Keep both", true);
        }
        (Some(label), Some(go), None) => {
            ui.button(ControlId::TinyWalkGo, ButtonStyle::Primary, go, label, true);
        }
        _ => {}
    }
    // Path A's free-space step closes through "Keep both"; Tiny is already installed there.
    match walk.step {
        Step::FreeSpace { .. } => {}
        Step::Ready { .. } => {
            ui.button(ControlId::TinyWalkCancel, ButtonStyle::Ghost, cancel_rect, "Close", true);
        }
        _ => {
            ui.button(ControlId::TinyWalkCancel, ButtonStyle::Ghost, cancel_rect, "Cancel", true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walkthrough_actions_anchor_to_bottom_at_any_height() {
        for vh in [630, 760, 1000] {
            let (go, alt, cancel) = walkthrough_actions(560, vh, false, true);
            let go = go.expect("main action");
            assert_eq!(go.bottom(), vh - 104 + 46, "buttons must hug the footer, not vh-200");
            assert_eq!(go.y, vh - 104);
            assert!(alt.is_none());
            assert_eq!(cancel.bottom(), go.bottom());
            assert!(cancel.x > go.right(), "cancel overlaps main action");
            let (go2, alt2, _) = walkthrough_actions(560, vh, true, true);
            assert!(alt2.is_some_and(|a| a.x >= go2.unwrap().right()));
            let (none, _, cancel3) = walkthrough_actions(560, vh, false, false);
            assert!(none.is_none());
            assert_eq!(cancel3.x, 24);
        }
        // Wider window: same bottom anchor, no overlap.
        let (go, _, cancel) = walkthrough_actions(900, 760, false, true);
        assert!(cancel.x > go.unwrap().right());
    }
}
