// banner.rs — Bottom-left in-app update/confirm cards (replaces OS OS message dialogs).
// Docked above the footer; never blocks paint, resize, or Alt+F4.

use super::super::ui::{BadgeTone, ButtonStyle, Rect, UiCtx};
use super::super::*;

pub(crate) const CARD_H: i32 = 118;
pub(crate) const CARD_GAP: i32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BannerKind {
    Update,
    Confirm,
    Installing,
    None,
}

/// Which banner (if any) is showing. Confirm wins; installing update next.
pub(crate) fn banner_kind(state: &AppState) -> BannerKind {
    if state.pending_confirm.is_some() {
        BannerKind::Confirm
    } else if state.lib.updating {
        BannerKind::Installing
    } else if let Some(cand) = &state.available_update {
        if !state.update_blocked(&cand.tag) && state.dismissed_update_tag.as_deref() != Some(cand.tag.as_str()) {
            BannerKind::Update
        } else {
            BannerKind::None
        }
    } else {
        BannerKind::None
    }
}

pub(crate) fn banner_visible(state: &AppState) -> bool {
    banner_kind(state) != BannerKind::None
}

/// Logical card rect docked bottom-left above the footer bar.
pub(crate) fn banner_rect(view_w: i32, footer_y: i32) -> Rect {
    let w = (view_w - 32).clamp(260, 340);
    Rect::new(16, footer_y - CARD_H - CARD_GAP, w, CARD_H)
}

/// Extra logical px reserved above the footer while a banner shows, so list
/// rows / home settings never hide behind the card.
pub(crate) fn banner_reserve(state: &AppState) -> i32 {
    if banner_visible(state) {
        CARD_H + CARD_GAP
    } else {
        0
    }
}

pub(super) fn footer_y(vh: i32) -> i32 {
    vh - 46
}

fn size_mb(bytes: u64) -> String {
    if bytes == 0 {
        String::new()
    } else {
        format!(" · {} MB", (bytes + 1024 * 1024 - 1) / (1024 * 1024))
    }
}

pub(super) fn paint(ui: &mut UiCtx, theme: &UiTheme, state: &AppState, vw: i32, vh: i32) {
    let kind = banner_kind(state);
    if kind == BannerKind::None {
        return;
    }
    let card = banner_rect(vw, footer_y(vh));
    let _ = theme;
    match kind {
        BannerKind::Confirm => {
            let action = state.pending_confirm.unwrap();
            ui.card_accent(card, ui.theme.warning);
            ui.status_dot(card.x + 18, card.y + 20, 5, BadgeTone::Warning);
            ui.text_line(
                ui.fonts.section,
                ui.theme.ink,
                Rect::new(card.x + 30, card.y + 6, card.w - 40, 28),
                action.title(),
                false,
            );
            ui.text_wrap(
                ui.fonts.small,
                ui.theme.muted,
                Rect::new(card.x + 16, card.y + 38, card.w - 32, 36),
                "Your Steam game and saves stay untouched.",
            );
            let (ok_r, rest) = card.inset_xy(16, 0).take_left(120, 10);
            let ok_r = Rect::new(ok_r.x, card.y + card.h - 42, ok_r.w, 32);
            let _ = rest;
            ui.button(ControlId::ConfirmOk, ButtonStyle::Danger, ok_r, "Remove", true);
            ui.button(
                ControlId::ConfirmCancel,
                ButtonStyle::Ghost,
                Rect::new(ok_r.right() + 10, ok_r.y, 100, 32),
                "Cancel",
                true,
            );
        }
        BannerKind::Update | BannerKind::Installing => {
            let cand = state.available_update.as_ref();
            let tag = cand.map(|c| c.tag.as_str()).unwrap_or("");
            let installing = kind == BannerKind::Installing;
            ui.card_accent(card, ui.theme.accent);
            ui.status_dot(card.x + 18, card.y + 20, 5, BadgeTone::Accent);
            let header = if cand.is_some_and(|c| c.payload.is_some()) {
                format!("Game patch {tag} — no restart")
            } else if installing {
                format!("Updating to {tag}…")
            } else {
                format!("OpenARK {tag} available")
            };
            ui.text_line(
                ui.fonts.section,
                ui.theme.ink,
                Rect::new(card.x + 30, card.y + 6, card.w - 62, 28),
                &header,
                false,
            );
            if !installing {
                ui.button(
                    ControlId::UpdateDismiss,
                    ButtonStyle::Ghost,
                    Rect::new(card.right() - 36, card.y + 6, 28, 28),
                    "×",
                    true,
                );
            }
            let subtitle = if installing {
                format!("Updating to {tag}…")
            } else {
                let size = cand.map(|c| size_mb(c.size)).unwrap_or_default();
                format!("You have {}{size}", crate::releases::display_version(crate::releases::VERSION))
            };
            ui.text_wrap(
                ui.fonts.small,
                ui.theme.muted,
                Rect::new(card.x + 16, card.y + 38, card.w - 32, 36),
                &subtitle,
            );
            let btn_y = card.y + card.h - 42;
            if installing {
                ui.button(
                    ControlId::UpdateInstall,
                    ButtonStyle::Primary,
                    Rect::new(card.x + 16, btn_y, 120, 32),
                    "Updating…",
                    false,
                );
            } else {
                ui.button(
                    ControlId::UpdateInstall,
                    ButtonStyle::Primary,
                    Rect::new(card.x + 16, btn_y, 120, 32),
                    "Update now",
                    true,
                );
                ui.button(
                    ControlId::UpdateDismiss,
                    ButtonStyle::Ghost,
                    Rect::new(card.x + 146, btn_y, 84, 32),
                    "Later",
                    true,
                );
            }
        }
        BannerKind::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_rect_docks_bottom_left_above_footer() {
        let r = banner_rect(560, 584);
        assert_eq!(r.x, 16);
        assert_eq!(r.w, 340);
        assert_eq!(r.bottom(), 584 - CARD_GAP);
        let narrow = banner_rect(320, 584);
        assert_eq!(narrow.w, 288);
        let wide = banner_rect(900, 700);
        assert_eq!(wide.w, 340);
    }

    // Visibility/dismiss/blocked logic is tested in gui::tests (test_state lives there).
}
