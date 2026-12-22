//! In-game ARK server settings visualizer & in-world boundary overlay (`AShooterHUD::DrawHUD`).
//!
//! Press `F8` to cycle:
//!   Off -> Cliff/Ledge Fall-Damage Preview -> Base Resource Regrow Boundary -> Off
//! While open:
//!   `Left` / `Right` adjusts the previewed setting live (recalculates real meters, damage & timers)
//!   `Up` / `Down` adjusts previewed drop height (Fall mode) or cycles Gentle/Balanced/Lush (Regrow mode)
//!   `Esc` closes the overlay
//!
//! All math and drawing live in `ark-ui::settings_math` + `ark-ui::settings_viz` (the exact same
//! server-verified formulas as the web panel). Reads optional `<exe_dir>/ark-payload/settings-preview.json`
//! for current server values and admin state; never auto-applies changes.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::settings_math::regrow_profile;
use ::ark_ui::settings_viz::{
    FallOverlayModel, RegrowOverlayModel, draw_day_dial_card, draw_fall_overlay,
    draw_regrow_overlay,
};
use serde::Deserialize;

use super::canvas::CanvasCtx;
#[cfg(test)]
use crate::pings::{ProjectedPing, project_world_point};

const PREVIEW_FILE: &str = "settings-preview.json";
const POLL_MS: u128 = 1_500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMode {
    Off,
    Fall,
    Regrow,
}

impl OverlayMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Fall,
            Self::Fall => Self::Regrow,
            Self::Regrow => Self::Off,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct PreviewConfig {
    #[serde(default = "def_fall_now")]
    now_fall_mult: f64,
    #[serde(default = "def_fall_after")]
    after_fall_mult: f64,
    #[serde(default = "def_one")]
    resistance_mult: f64,
    #[serde(default = "def_hp")]
    player_hp: f64,
    #[serde(default = "def_one")]
    now_struct_mult: f64,
    #[serde(default = "def_quarter")]
    after_struct_mult: f64,
    #[serde(default = "def_one")]
    now_player_mult: f64,
    #[serde(default = "def_player_after")]
    after_player_mult: f64,
    #[serde(default = "def_one")]
    now_respawn_mult: f64,
    #[serde(default = "def_quarter")]
    after_respawn_mult: f64,
    #[serde(default)]
    is_admin: bool,
    #[serde(default = "def_ask_fall")]
    ask_fall: String,
    #[serde(default = "def_ask_regrow")]
    ask_regrow: String,
}

fn def_fall_now() -> f64 { 1.4 }
fn def_fall_after() -> f64 { 0.5 }
fn def_one() -> f64 { 1.0 }
fn def_hp() -> f64 { 100.0 }
fn def_quarter() -> f64 { 0.25 }
fn def_player_after() -> f64 { 0.30 }
fn def_ask_fall() -> String { "F8: cycle view · Left/Right: adjust MaxFallSpeed · Up/Down: ledge height".into() }
fn def_ask_regrow() -> String { "F8: cycle view · Up/Down: Gentle / Balanced / Lush · Left/Right: radius".into() }

impl Default for PreviewConfig {
    fn default() -> Self {
        Self {
            now_fall_mult: def_fall_now(),
            after_fall_mult: def_fall_after(),
            resistance_mult: 1.0,
            player_hp: 100.0,
            now_struct_mult: 1.0,
            after_struct_mult: 0.25,
            now_player_mult: 1.0,
            after_player_mult: 0.30,
            now_respawn_mult: 1.0,
            after_respawn_mult: 0.25,
            is_admin: false,
            ask_fall: def_ask_fall(),
            ask_regrow: def_ask_regrow(),
        }
    }
}

struct State {
    mode: OverlayMode,
    cfg: PreviewConfig,
    ledge_drop_m: f64,
    preset_idx: usize,
    polled: Option<Instant>,
    mtime: Option<SystemTime>,
    prev_f8: bool,
    prev_esc: bool,
    prev_left: bool,
    prev_right: bool,
    prev_up: bool,
    prev_down: bool,
}

impl State {
    const fn new_uninit() -> Option<Self> {
        None
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(State::new_uninit());

const REGROW_PRESETS: &[(f64, f64, f64, &str)] = &[
    (0.50, 0.50, 0.50, "Gentle: 25 m yard · 2x faster regrowth"),
    (0.25, 0.30, 0.25, "Balanced: 12.5 m yard · 4x faster regrowth"),
    (0.12, 0.15, 0.15, "Lush: 6 m yard · 6.7x faster regrowth"),
];

fn dir() -> PathBuf {
    crate::exe_dir().join("ark-payload")
}

#[cfg(windows)]
fn key_down(vk: i32) -> bool {
    unsafe extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }
    (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0
}

#[cfg(not(windows))]
fn key_down(_vk: i32) -> bool {
    false
}

/// Projects a horizontal world-space square of half-width `half_cm` centered at `center_world`
/// onto screen space, returning a 4-vertex polygon if at least 2 corners project cleanly.
#[cfg(test)]
pub fn project_ground_square(
    center_world: [f32; 3],
    half_cm: f32,
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
) -> Option<Vec<[f32; 2]>> {
    let corners = [
        [center_world[0] - half_cm, center_world[1] - half_cm, center_world[2]],
        [center_world[0] + half_cm, center_world[1] - half_cm, center_world[2]],
        [center_world[0] + half_cm, center_world[1] + half_cm, center_world[2]],
        [center_world[0] - half_cm, center_world[1] + half_cm, center_world[2]],
    ];
    let mut out = Vec::with_capacity(4);
    let mut on_screen = 0usize;
    for c in corners {
        match project_world_point(c, vp, clip_x, clip_y, 24.0)? {
            ProjectedPing::OnScreen { x, y } => {
                on_screen += 1;
                out.push([x, y]);
            }
            ProjectedPing::OffScreenEdge { x, y, .. } => {
                out.push([x, y]);
            }
        }
    }
    (on_screen >= 2).then_some(out)
}

fn fallback_poly(clip_x: f32, clip_y: f32, scale: f32) -> Vec<[f32; 2]> {
    let cx = clip_x * 0.34;
    let cy = clip_y * 0.60;
    let rx = 380.0 * scale;
    let ry = 170.0 * scale;
    vec![
        [cx - rx, cy],
        [cx, cy - ry],
        [cx + rx, cy],
        [cx, cy + ry],
    ]
}

fn poll_config(st: &mut State) {
    let now = Instant::now();
    if st.polled.is_some_and(|t| now.duration_since(t).as_millis() < POLL_MS) {
        return;
    }
    st.polled = Some(now);
    let p = dir().join(PREVIEW_FILE);
    let Ok(meta) = std::fs::metadata(&p) else { return };
    let Ok(mt) = meta.modified() else { return };
    if st.mtime == Some(mt) {
        return;
    }
    if let Ok(text) = std::fs::read_to_string(&p) {
        if let Ok(parsed) = serde_json::from_str::<PreviewConfig>(&text) {
            st.cfg = parsed;
            st.mtime = Some(mt);
        }
    }
}

fn handle_input(st: &mut State) {
    let f8 = key_down(0x77); // VK_F8
    if f8 && !st.prev_f8 {
        st.mode = st.mode.next();
    }
    st.prev_f8 = f8;

    let esc = key_down(0x1B);
    if esc && !st.prev_esc && st.mode != OverlayMode::Off {
        st.mode = OverlayMode::Off;
    }
    st.prev_esc = esc;

    if st.mode == OverlayMode::Off {
        st.prev_left = false;
        st.prev_right = false;
        st.prev_up = false;
        st.prev_down = false;
        return;
    }

    let left = key_down(0x25);
    let right = key_down(0x27);
    let up = key_down(0x26);
    let down = key_down(0x28);

    match st.mode {
        OverlayMode::Fall => {
            if left && !st.prev_left {
                st.cfg.after_fall_mult = (st.cfg.after_fall_mult - 0.1).max(0.1);
            }
            if right && !st.prev_right {
                st.cfg.after_fall_mult = (st.cfg.after_fall_mult + 0.1).min(4.0);
            }
            if up && !st.prev_up {
                st.ledge_drop_m = (st.ledge_drop_m + 3.0).min(80.0);
            }
            if down && !st.prev_down {
                st.ledge_drop_m = (st.ledge_drop_m - 3.0).max(3.0);
            }
        }
        OverlayMode::Regrow => {
            if left && !st.prev_left {
                st.cfg.after_struct_mult = (st.cfg.after_struct_mult - 0.05).max(0.05);
            }
            if right && !st.prev_right {
                st.cfg.after_struct_mult = (st.cfg.after_struct_mult + 0.05).min(2.0);
            }
            if up && !st.prev_up {
                st.preset_idx = (st.preset_idx + REGROW_PRESETS.len() - 1) % REGROW_PRESETS.len();
                let (s, pl, r, lbl) = REGROW_PRESETS[st.preset_idx];
                st.cfg.after_struct_mult = s;
                st.cfg.after_player_mult = pl;
                st.cfg.after_respawn_mult = r;
                st.cfg.ask_regrow = lbl.into();
            }
            if down && !st.prev_down {
                st.preset_idx = (st.preset_idx + 1) % REGROW_PRESETS.len();
                let (s, pl, r, lbl) = REGROW_PRESETS[st.preset_idx];
                st.cfg.after_struct_mult = s;
                st.cfg.after_player_mult = pl;
                st.cfg.after_respawn_mult = r;
                st.cfg.ask_regrow = lbl.into();
            }
        }
        OverlayMode::Off => {}
    }

    st.prev_left = left;
    st.prev_right = right;
    st.prev_up = up;
    st.prev_down = down;
}

pub fn draw_on_hud(ctx: &CanvasCtx) {
    let Ok(mut guard) = STATE.lock() else { return };
    let st = guard.get_or_insert_with(|| State {
        mode: OverlayMode::Off,
        cfg: PreviewConfig::default(),
        ledge_drop_m: 18.5,
        preset_idx: 1,
        polled: None,
        mtime: None,
        prev_f8: false,
        prev_esc: false,
        prev_left: false,
        prev_right: false,
        prev_up: false,
        prev_down: false,
    });
    handle_input(st);
    if st.mode == OverlayMode::Off {
        return;
    }
    poll_config(st);

    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
    match st.mode {
        OverlayMode::Off => return,
        OverlayMode::Fall => {
            let m = FallOverlayModel {
                ledge_drop_m: st.ledge_drop_m,
                ledge_screen: [ctx.clip_x * 0.28, ctx.clip_y * 0.59],
                player_hp: st.cfg.player_hp,
                now_fall_mult: st.cfg.now_fall_mult,
                after_fall_mult: st.cfg.after_fall_mult,
                resistance_mult: st.cfg.resistance_mult,
                is_admin: st.cfg.is_admin,
                ask_text: st.cfg.ask_fall.clone(),
            };
            draw_fall_overlay(&mut list, &m);
        }
        OverlayMode::Regrow => {
            let now_p = regrow_profile(st.cfg.now_struct_mult, 1.0, st.cfg.now_player_mult, st.cfg.now_respawn_mult);
            let after_p = regrow_profile(st.cfg.after_struct_mult, 1.0, st.cfg.after_player_mult, st.cfg.after_respawn_mult);
            let now_poly = fallback_poly(ctx.clip_x, ctx.clip_y, 1.0);
            let ratio = ((after_p.tree.core_radius_m / now_p.tree.core_radius_m.max(1.0)) as f32).clamp(0.14, 1.35);
            let after_poly = fallback_poly(ctx.clip_x, ctx.clip_y, ratio);
            let m = RegrowOverlayModel {
                now_struct_mult: st.cfg.now_struct_mult,
                after_struct_mult: st.cfg.after_struct_mult,
                now_player_mult: st.cfg.now_player_mult,
                after_player_mult: st.cfg.after_player_mult,
                now_respawn_mult: st.cfg.now_respawn_mult,
                after_respawn_mult: st.cfg.after_respawn_mult,
                is_admin: st.cfg.is_admin,
                ask_text: st.cfg.ask_regrow.clone(),
                now_world_poly: now_poly,
                after_world_poly: after_poly,
                regrow_pins: vec![
                    ([ctx.clip_x * 0.14, ctx.clip_y * 0.63], format!("Trees ({:.0}-{:.0}m)", after_p.tree.respawn_min_minutes, after_p.tree.respawn_max_minutes)),
                    ([ctx.clip_x * 0.44, ctx.clip_y * 0.46], format!("Rocks ({:.0}-{:.0}m)", after_p.rock.respawn_min_minutes, after_p.rock.respawn_max_minutes)),
                ],
            };
            draw_regrow_overlay(&mut list, &m);
            draw_day_dial_card(&mut list, 36.0, 36.0, 0.7, 2.0, 0.7, 2.0);
        }
    }
    ctx.submit_draw_list(&list);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_cycles_off_fall_regrow_off() {
        assert_eq!(OverlayMode::Off.next(), OverlayMode::Fall);
        assert_eq!(OverlayMode::Fall.next(), OverlayMode::Regrow);
        assert_eq!(OverlayMode::Regrow.next(), OverlayMode::Off);
    }

    #[test]
    fn preview_config_defaults_to_non_admin_safe_values() {
        let cfg = PreviewConfig::default();
        assert!(!cfg.is_admin);
        assert!(cfg.now_fall_mult > 0.0);
        assert!(cfg.after_fall_mult > 0.0);
    }

    #[test]
    fn project_ground_square_returns_four_vertices_when_in_view() {
        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1000.0],
        ];
        let poly = project_ground_square([0.0, 0.0, 0.0], 200.0, &vp, 1920.0, 1080.0).unwrap();
        assert_eq!(poly.len(), 4);
    }
}
