//! Non-invasive top-center in-game cluster & client patch activity pill (`server_activity` +
//! local hot-reload / modsync notices). Pure offline-testable `ActivityTracker` state machine
//! with per-kind deduplication, smooth fade-in/fade-out, and safety TTL expiry so no pill ever
//! sticks on screen.

use crate::hud::canvas::{Color, FontKind, palette};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Maximum recent/active notices retained in memory.
pub const MAX_NOTICES: usize = 3;
/// Maximum stacked pills drawn simultaneously at top-center.
pub const MAX_VISIBLE_PILLS: usize = 2;
/// Minimum/maximum allowed notice TTL in milliseconds.
pub const MIN_TTL_MS: u32 = 1_000;
pub const MAX_TTL_MS: u32 = 120_000;
/// Smooth fade-in and fade-out durations (ms).
pub const FADE_IN_MS: u64 = 180;
pub const FADE_OUT_MS: u64 = 750;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActivityKind {
    Mod,
    Settings,
    Payload,
    Server,
    Save,
}

impl ActivityKind {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mod" | "mods" => Self::Mod,
            "settings" | "setting" | "config" => Self::Settings,
            "payload" | "patch" | "client" => Self::Payload,
            "save" | "worldsave" => Self::Save,
            _ => Self::Server,
        }
    }

    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::Settings => "settings",
            Self::Payload => "payload",
            Self::Server => "server",
            Self::Save => "save",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityState {
    Active,
    Done,
    Warn,
}

impl ActivityState {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" | "progress" | "running" => Self::Active,
            "warn" | "warning" | "error" | "fail" | "failed" => Self::Warn,
            _ => Self::Done,
        }
    }

    pub const fn default_ttl_ms(self) -> u32 {
        match self {
            Self::Active => 30_000,
            Self::Done => 4_000,
            Self::Warn => 6_000,
        }
    }

    fn accent_color(self, alpha: f32) -> Color {
        match self {
            Self::Active => Color::hex(0x6CE5FF, alpha),
            Self::Done => Color::hex(0x52E06B, alpha),
            Self::Warn => Color::hex(0xFFB347, alpha),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityNotice {
    pub kind: ActivityKind,
    pub state: ActivityState,
    pub label: String,
    pub born_ms: u64,
    pub ttl_ms: u64,
}

/// Sanitizes an activity label (strips pipe/quote/control chars, max 64 chars).
pub fn sanitize_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '|' | '"' | '\\' | '\t' | '\n' | '\r') && !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect()
}

/// Parses server wire payload `<kind>|<state>|<ttl_ms>|<label>`.
pub fn parse_activity_msg(arg: &str) -> Option<(ActivityKind, ActivityState, u32, String)> {
    let mut parts = arg.splitn(4, '|');
    let kind = ActivityKind::parse(parts.next()?);
    let state = ActivityState::parse(parts.next()?);
    let ttl_raw = parts.next()?.trim().parse::<u32>().ok().unwrap_or(0);
    let ttl_ms = if ttl_raw == 0 {
        state.default_ttl_ms()
    } else {
        ttl_raw.clamp(MIN_TTL_MS, MAX_TTL_MS)
    };
    let label = sanitize_label(parts.next()?);
    if label.is_empty() {
        return None;
    }
    Some((kind, state, ttl_ms, label))
}

/// Pure offline-testable state machine tracking up to [`MAX_NOTICES`] (3) active/recent notices,
/// deduplicating by `ActivityKind`, and safety-expiring stale `Active` entries after `ttl_ms`.
#[derive(Clone, Debug, Default)]
pub struct ActivityTracker {
    notices: Vec<ActivityNotice>,
}

impl ActivityTracker {
    pub fn push(
        &mut self,
        kind: ActivityKind,
        state: ActivityState,
        ttl_ms: u32,
        label: impl Into<String>,
        now_ms: u64,
    ) -> bool {
        let clean = sanitize_label(&label.into());
        if clean.is_empty() {
            return false;
        }
        let ttl = if ttl_ms == 0 {
            state.default_ttl_ms()
        } else {
            ttl_ms.clamp(MIN_TTL_MS, MAX_TTL_MS)
        };
        // Deduplicate by kind so `active` cleanly transitions to `done`/`warn` in place.
        self.notices.retain(|n| n.kind != kind);
        self.notices.push(ActivityNotice {
            kind,
            state,
            label: clean,
            born_ms: now_ms,
            ttl_ms: u64::from(ttl),
        });
        while self.notices.len() > MAX_NOTICES {
            if let Some(idx) = self.notices.iter().position(|n| n.state != ActivityState::Active) {
                self.notices.remove(idx);
            } else {
                self.notices.remove(0);
            }
        }
        true
    }

    pub fn push_wire(&mut self, arg: &str, now_ms: u64) -> bool {
        let Some((kind, state, ttl_ms, label)) = parse_activity_msg(arg) else {
            return false;
        };
        self.push(kind, state, ttl_ms, label, now_ms)
    }

    pub fn prune(&mut self, now_ms: u64) {
        self.notices.retain(|n| now_ms.saturating_sub(n.born_ms) < n.ttl_ms);
    }

    pub fn clear(&mut self) {
        self.notices.clear();
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.notices.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.notices.is_empty()
    }

    /// Computes smooth fade-in / fade-out opacity `[0.0, 1.0]` for a notice at `now_ms`.
    pub fn alpha_of(notice: &ActivityNotice, now_ms: u64) -> f32 {
        let elapsed = now_ms.saturating_sub(notice.born_ms);
        if elapsed >= notice.ttl_ms {
            return 0.0;
        }
        let fade_in = (elapsed as f32 / FADE_IN_MS as f32).clamp(0.08, 1.0);
        let remaining = notice.ttl_ms - elapsed;
        let fade_out = if remaining < FADE_OUT_MS {
            (remaining as f32 / FADE_OUT_MS as f32).clamp(0.0, 1.0)
        } else {
            1.0
        };
        fade_in.min(fade_out)
    }

    /// Returns up to [`MAX_VISIBLE_PILLS`] (2) active/recent notices (`Active` prioritized first,
    /// then newest `born_ms`), paired with their live fade opacity.
    pub fn visible(&self, now_ms: u64) -> Vec<(&ActivityNotice, f32)> {
        let mut live: Vec<(&ActivityNotice, f32)> = self
            .notices
            .iter()
            .filter_map(|n| {
                let a = Self::alpha_of(n, now_ms);
                (a > 0.01).then_some((n, a))
            })
            .collect();
        live.sort_by(|(a, _), (b, _)| {
            let pa = a.state == ActivityState::Active;
            let pb = b.state == ActivityState::Active;
            pb.cmp(&pa).then_with(|| b.born_ms.cmp(&a.born_ms))
        });
        live.truncate(MAX_VISIBLE_PILLS);
        live
    }

    /// Renders up to 2 compact, translucent ARK-styled activity pills centered at top of screen
    /// (`y = 14 px`, height `22 px`, `4 px` gap, zero input capture).
    pub fn draw_to_list(&self, list: &mut DrawList, now_ms: u64) {
        let items = self.visible(now_ms);
        if items.is_empty() || list.clip_x < 160.0 {
            return;
        }
        const PILL_H: f32 = 22.0;
        const PILL_GAP: f32 = 4.0;
        const TEXT_SCALE: f32 = 0.76;

        let mut y = 14.0f32;
        for (notice, alpha) in items {
            let (tw, _) = list.measure_text(&notice.label, FontKind::Small, TEXT_SCALE);
            let pill_w = (tw + 30.0).clamp(112.0, (list.clip_x - 40.0).max(112.0));
            let x = (list.clip_x - pill_w) * 0.5;
            let accent = notice.state.accent_color(1.0);

            // Subtle dark translucent glass pill + 1 px soft cyan/green/amber border.
            list.fill_rect(x, y, pill_w, PILL_H, Color::hex(0x021A24, 0.78 * alpha));
            list.stroke_rect(x, y, pill_w, PILL_H, 1.0, accent.with_alpha(0.62 * alpha));

            // Tiny status dot on the left (softly pulsing while `Active`, steady when `Done`/`Warn`).
            let dot_x = x + 11.0;
            let dot_y = y + PILL_H * 0.5;
            let (dot_r, dot_alpha) = if notice.state == ActivityState::Active {
                let wave = 0.5 + 0.5 * (now_ms as f32 * 0.006).sin();
                (2.6 + 0.7 * wave, (0.48 + 0.52 * wave) * alpha)
            } else {
                (2.8, 0.92 * alpha)
            };
            list.fill_circle(dot_x, dot_y, dot_r, 12, accent.with_alpha(dot_alpha));

            list.draw_styled_text(
                x + 20.0,
                dot_y,
                &notice.label,
                TextStyle::UiSemiBold,
                FontKind::Small,
                TEXT_SCALE,
                palette::ARK_UI_TEXT.with_alpha(0.95 * alpha),
                TextAlign::Left,
                true,
            );
            y += PILL_H + PILL_GAP;
        }
    }
}

// ---------------------------------------------------------------------------
// Global thread-safe bridge for server `server_activity` & local client events
// ---------------------------------------------------------------------------

struct GlobalActivity {
    epoch: Instant,
    tracker: Mutex<ActivityTracker>,
}

static GLOBAL: OnceLock<GlobalActivity> = OnceLock::new();

fn global() -> &'static GlobalActivity {
    GLOBAL.get_or_init(|| GlobalActivity {
        epoch: Instant::now(),
        tracker: Mutex::new(ActivityTracker::default()),
    })
}

fn global_now_ms(g: &GlobalActivity) -> u64 {
    g.epoch.elapsed().as_millis() as u64
}

pub fn push_local(kind: ActivityKind, state: ActivityState, ttl_ms: u32, label: &str) {
    let g = global();
    let now = global_now_ms(g);
    if let Ok(mut t) = g.tracker.lock() {
        t.push(kind, state, ttl_ms, label, now);
    }
}

pub fn on_server_message(arg: &str) {
    let g = global();
    let now = global_now_ms(g);
    if let Ok(mut t) = g.tracker.lock() {
        t.push_wire(arg, now);
    }
}

pub fn draw_global_on_list(list: &mut DrawList) {
    let g = global();
    let now = global_now_ms(g);
    if let Ok(mut t) = g.tracker.lock() {
        t.prune(now);
        t.draw_to_list(list, now);
    }
}

pub fn clear_global() {
    if let Some(g) = GLOBAL.get()
        && let Ok(mut t) = g.tracker.lock()
    {
        t.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::draw_cmd::DrawCmd;

    #[test]
    fn parses_wire_messages_and_rejects_empty_labels() {
        let (k, s, ttl, lbl) =
            parse_activity_msg("mod|active|30000|Installing Ultra Stacks...").expect("valid wire");
        assert_eq!(k, ActivityKind::Mod);
        assert_eq!(s, ActivityState::Active);
        assert_eq!(ttl, 30_000);
        assert_eq!(lbl, "Installing Ultra Stacks...");

        // Default TTLs when 0 is passed.
        let (_, s_done, ttl_done, _) = parse_activity_msg("settings|done|0|Live settings updated").unwrap();
        assert_eq!(s_done, ActivityState::Done);
        assert_eq!(ttl_done, 4_000);

        let (_, s_warn, ttl_warn, _) = parse_activity_msg("server|warn|0|Mod update failed").unwrap();
        assert_eq!(s_warn, ActivityState::Warn);
        assert_eq!(ttl_warn, 6_000);

        // Empty or malformed messages rejected cleanly.
        assert!(parse_activity_msg("mod|done|4000|   ").is_none());
        assert!(parse_activity_msg("mod|done").is_none());
    }

    #[test]
    fn deduplicates_by_kind_transitions_active_to_done_and_auto_expires_with_fade() {
        let mut tr = ActivityTracker::default();
        assert!(tr.push_wire("mod|active|30000|Installing Ultra Stacks...", 1_000));
        assert_eq!(tr.len(), 1);
        assert_eq!(tr.visible(1_200)[0].0.state, ActivityState::Active);

        // Same kind (`mod`) replaces `active` with `done` in-place (no duplicate pill!).
        assert!(tr.push_wire("mod|done|4000|Ultra Stacks live", 5_000));
        assert_eq!(tr.len(), 1);
        assert_eq!(tr.visible(5_200)[0].0.state, ActivityState::Done);
        assert_eq!(tr.visible(5_200)[0].0.label, "Ultra Stacks live");

        // Smooth fade-in at +90 ms (~0.5 alpha), full opacity at +1000 ms, smooth fade-out near TTL.
        let a_in = ActivityTracker::alpha_of(tr.visible(5_090)[0].0, 5_090);
        assert!((a_in - 0.5).abs() < 0.05, "expected ~0.5 fade-in, got {a_in}");
        let a_mid = ActivityTracker::alpha_of(tr.visible(6_000)[0].0, 6_000);
        assert!((a_mid - 1.0).abs() < 1e-4);
        let a_out = ActivityTracker::alpha_of(tr.visible(8_625)[0].0, 8_625);
        assert!(a_out > 0.3 && a_out < 0.7, "expected mid fade-out, got {a_out}");

        // Auto-expires cleanly at born_ms + ttl_ms = 9_000.
        tr.prune(9_000);
        assert!(tr.is_empty());

        // Stale `active` pill ALSO safety-expires after its TTL so nothing ever gets stuck!
        assert!(tr.push(ActivityKind::Payload, ActivityState::Active, 15_000, "Updating game patch...", 10_000));
        assert_eq!(tr.visible(24_900).len(), 1);
        tr.prune(25_000);
        assert!(tr.is_empty());
    }

    #[test]
    fn stacks_at_most_two_pills_centered_at_top_with_active_priority() {
        let mut tr = ActivityTracker::default();
        tr.push(ActivityKind::Settings, ActivityState::Done, 4_000, "Server settings updated", 1_000);
        tr.push(ActivityKind::Server, ActivityState::Done, 4_000, "Server patch live (0s disconnect)", 1_100);
        tr.push(ActivityKind::Payload, ActivityState::Active, 15_000, "Updating game patch to v12...", 1_200);
        tr.push(ActivityKind::Mod, ActivityState::Done, 4_000, "Mod 761535755 live", 1_300);

        // Retains at most MAX_NOTICES (3) and renders at most MAX_VISIBLE_PILLS (2), prioritizing Active.
        assert_eq!(tr.len(), MAX_NOTICES);
        let vis = tr.visible(1_500);
        assert_eq!(vis.len(), MAX_VISIBLE_PILLS);
        assert_eq!(vis[0].0.kind, ActivityKind::Payload);
        assert_eq!(vis[0].0.state, ActivityState::Active);

        let mut list = DrawList::new(1920.0, 1080.0);
        tr.draw_to_list(&mut list, 1_500);
        let texts: Vec<&str> = list
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[0], "Updating game patch to v12...");

        // First pill is centered near top (`y = 14 px`, `h = 22 px`).
        let first_rect = list.cmds.iter().find_map(|c| match c {
            DrawCmd::Rect { x, y, w, h, .. } if (*h - 22.0).abs() < 0.1 => Some((*x, *y, *w, *h)),
            _ => None,
        });
        let (x, y, w, _) = first_rect.expect("activity pill rect");
        assert!((y - 14.0).abs() < 0.1);
        assert!(((x + w * 0.5) - 960.0).abs() < 1.0, "pill must be horizontally centered");
    }
}
