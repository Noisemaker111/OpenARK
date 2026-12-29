//! Unified `AShooterHUD::DrawHUD` owner rendering update toasts, 3D pings, compact minimap, HUD widgets, transparent full
//! map, and the what-changed card after a reload.

pub mod activity;
pub mod ark_ui;
pub use ::ark_ui::tex as ark_ui_tex;
pub mod beacons;
pub mod canvas;
pub mod capture;
pub use ::ark_ui::draw_cmd;
pub mod esp;
pub mod inspect;
pub mod modals;
pub mod reload_card;
pub mod settings_overlay;
pub mod widgets;

use crate::ue::sym;
use core::ffi::c_void;
use std::sync::OnceLock;

const SYM_HUD_VTABLE: &str = "??_7AShooterHUD@@6B@";
const SYM_DRAW_HUD: &str = "?DrawHUD@AShooterHUD@@UEAAXXZ";

type DrawHudFn = unsafe extern "system" fn(*mut c_void);

static ORIG_DRAW_HUD: OnceLock<DrawHudFn> = OnceLock::new();

/// Parses the default-ON gate for the ARK-native Map/Minimap/HUD/Social/Inspect UI.
/// Returns `true` by default; opt out explicitly via `ARK_CUSTOM_MAP_UI=0`/`false`/`off` OR
/// `map_ui = 0`/`false`/`off` in `ark-map-settings.ini` (ignoring `#`/`;` comments).
/// Explicit `ARK_CUSTOM_MAP_UI` env var always overrides `ark-map-settings.ini`.
pub fn parse_custom_map_ui_enabled(env_val: Option<&str>, ini_contents: Option<&str>) -> bool {
    if let Some(v) = env_val {
        let t = v.trim();
        if t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on") {
            return true;
        }
        if t == "0" || t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("off") {
            return false;
        }
    }
    if let Some(raw) = ini_contents {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') || trimmed.starts_with('[') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("map_ui") {
                    let val = v.split(['#', ';']).next().unwrap_or("").trim();
                    if val == "1" || val.eq_ignore_ascii_case("true") || val.eq_ignore_ascii_case("on") {
                        return true;
                    }
                    if val == "0" || val.eq_ignore_ascii_case("false") || val.eq_ignore_ascii_case("off") {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Single runtime gate for the ARK-native Map / Minimap / HUD widgets / Social / Inspect UI.
///
/// ON (`true`) by default. Opt out explicitly with `ARK_CUSTOM_MAP_UI=0` (or `false`/`off`)
/// or `map_ui = 0` in `<exe_dir>/ark-map-settings.ini`.
pub fn custom_map_ui_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let env = std::env::var("ARK_CUSTOM_MAP_UI").ok();
        let ini = std::fs::read_to_string(crate::exe_dir().join("ark-map-settings.ini")).ok();
        parse_custom_map_ui_enabled(env.as_deref(), ini.as_deref())
    })
}

/// Hooks `AShooterHUD::DrawHUD` once through `LoaderHostV1` so toast, pings, and (when opted in)
/// custom minimap/full map share a single hot-swap-safe Game Thread render pass.
pub fn install() {
    ::ark_ui::tex::set_resolver(ark_ui::resolve_ui_tex);
    let _ = canvas::init();
    let map_ui = custom_map_ui_enabled();
    if map_ui {
        widgets::init();
        beacons::install();
    }
    let (Some(vt), Some(draw_hud)) = (sym(SYM_HUD_VTABLE), sym(SYM_DRAW_HUD)) else {
        crate::log("hud: AShooterHUD vtable or DrawHUD symbol missing");
        return;
    };
    let _ = ORIG_DRAW_HUD.set(unsafe { std::mem::transmute::<usize, DrawHudFn>(draw_hud) });
    if unsafe {
        crate::host::hook_vtable_cached(
            vt,
            1200,
            draw_hud,
            draw_hud_hook as DrawHudFn as usize,
        )
    }
    .is_ok()
    {
        if map_ui {
            crate::log("hud: drawing pings, minimap, map, and toasts after AShooterHUD::DrawHUD");
        } else {
            crate::log("hud: drawing pings and toasts after AShooterHUD::DrawHUD (custom map UI gated off)");
        }
    } else {
        crate::log("hud: AShooterHUD::DrawHUD not found in vtable");
    }
}

unsafe extern "system" fn draw_hud_hook(hud: *mut c_void) {
    if let Some(orig) = ORIG_DRAW_HUD.get() {
        unsafe { orig(hud) };
    }
    if crate::host::is_deactivated() {
        return;
    }
    if let Some(cf) = canvas::fns() {
        unsafe { crate::hud_toast::draw(hud, cf.draw_text_centered, cf.font_info) };
    }
    let Some(ctx) = (unsafe { canvas::CanvasCtx::from_hud(hud) }) else {
        return;
    };
    // Each source is named before it draws, for a bench script's `ui-dump` (`capture`).
    capture::begin_frame(ctx.clip_x, ctx.clip_y);
    // Poll wheel input first so a middle-mouse press creates the local optimistic ping and renders
    // it on THIS exact frame (zero 1-frame delay); draw the wheel overlay after pings so it stays on top.
    capture::source("wheel");
    crate::wheel::poll_on_hud(&ctx);
    unsafe {
        capture::source("pings");
        crate::pings::draw_on_hud(&ctx);
        capture::source("wheel");
        crate::wheel::draw_overlay(&ctx);
        let pc: *mut c_void = crate::ue::read(hud, crate::game::field::AHUD_PlayerOwner);
        if custom_map_ui_enabled() {
            capture::source("map");
            crate::map::draw_on_hud(&ctx, pc);
            capture::source("phone");
            crate::phone::draw_on_hud(&ctx, pc);
            if crate::spell_book::dino_books_enabled() {
                capture::source("spellbook");
                crate::spell_book::draw_on_hud(&ctx, pc);
            }
        }
    }
    capture::source("chat");
    crate::chat::draw_on_hud(&ctx);
    capture::source("settings-overlay");
    settings_overlay::draw_on_hud(&ctx);
    // Last, so it sits over everything else for the few seconds after a reload.
    capture::source("reload-card");
    reload_card::draw_on_hud(&ctx);
    capture::end_frame();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{UPDATE_CHECKING, UPDATE_IDLE};
    use crate::hud::draw_cmd::DrawList;
    use crate::map::settings::PingSettings;
    use crate::pings::{ActivePing, Ping, PingGateState, draw_pings_to_list, is_ping_blocked};

    #[test]
    fn custom_map_ui_is_on_by_default_and_respects_explicit_opt_out() {
        // Default runtime gate in clean environment is ON.
        assert!(custom_map_ui_enabled());

        // Pure parser checks for default-ON + explicit opt-out (`0`/`false`/`off`).
        assert!(parse_custom_map_ui_enabled(None, None));
        assert!(parse_custom_map_ui_enabled(Some(""), Some("")));
        assert!(!parse_custom_map_ui_enabled(Some("0"), None));
        assert!(!parse_custom_map_ui_enabled(Some("false"), None));
        assert!(!parse_custom_map_ui_enabled(Some("OFF"), None));
        assert!(!parse_custom_map_ui_enabled(Some("0"), Some("map_ui = 1")));
        assert!(!parse_custom_map_ui_enabled(Some("false"), Some("map_ui = true")));
        assert!(!parse_custom_map_ui_enabled(Some("off"), Some("map_ui = 1")));
        assert!(parse_custom_map_ui_enabled(Some("1"), Some("map_ui = 0")));
        assert!(parse_custom_map_ui_enabled(Some("TRUE"), Some("map_ui = off")));
        assert!(parse_custom_map_ui_enabled(Some("on"), Some("map_ui = false")));
        assert!(!parse_custom_map_ui_enabled(None, Some("# map_ui = 1\n; map_ui = true\nmap_ui = 0\n")));
        assert!(!parse_custom_map_ui_enabled(None, Some("[CustomMap]\nmap_ui = false # opt out\n")));
        assert!(!parse_custom_map_ui_enabled(None, Some("map_ui=off")));
        assert!(parse_custom_map_ui_enabled(None, Some("[CustomMap]\nmap_ui = 1\n")));
        assert!(parse_custom_map_ui_enabled(None, Some("# map_ui = 0\nminimap_shape = circle\n")));
    }

    #[test]
    fn toggle_map_intercept_and_tile_gate_respect_enabled_flag() {
        assert!(custom_map_ui_enabled());
        assert!(crate::map::should_intercept_toggle_map(custom_map_ui_enabled(), true));
        assert!(!crate::map::should_intercept_toggle_map(custom_map_ui_enabled(), false));
        assert!(!crate::map::should_intercept_toggle_map(false, true));
        assert!(!crate::map::should_intercept_toggle_map(false, false));

        // Tile fetch gate blocks downloads when custom map UI is opted out.
        assert!(!crate::map::tiles::should_fetch_tiles(false));
        assert!(crate::map::tiles::should_fetch_tiles(true));
        assert_eq!(crate::map::tiles::in_flight_count(), 0);
    }

    #[test]
    fn pings_and_hud_toast_still_render_cleanly_when_custom_map_ui_enabled() {
        assert!(custom_map_ui_enabled());
        assert!(!crate::map::is_interactive_open());

        // Crosshair pings remain unblocked on foot & on flyers when map is closed and minimap locked.
        let gate = PingGateState {
            enabled: true,
            pawn_present: true,
            map_interactive_open: crate::map::is_interactive_open(),
            ..Default::default()
        };
        assert_eq!(is_ping_blocked(gate), None);

        // Downward-arrow ping still emits DrawCmd primitives cleanly.
        let vp = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 16.0 / 9.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let pings = vec![ActivePing {
            ping: Ping {
                id: 1,
                pos: [5000.0, 0.0, 0.0],
                by: "Jon".into(),
                color_hex: "FFB020".into(),
                duration_s: 20.0,
            },
            age_s: 0.5,
        }];
        let mut list = DrawList::new(1920.0, 1080.0);
        let drawn = draw_pings_to_list(&mut list, &pings, &vp, Some([0.0, 0.0, 0.0]), &PingSettings::default());
        assert_eq!(drawn.len(), 1);
        assert!(!list.cmds.is_empty());

        // Top-right update toast still produces live status text cleanly.
        assert_eq!(
            crate::hud_toast::toast_text(UPDATE_CHECKING, false, 8, 0.0).as_deref(),
            Some("Updating JonsPatch...")
        );
        assert_eq!(
            crate::hud_toast::toast_text(UPDATE_IDLE, true, 8, 1.0).as_deref(),
            Some("JonsPatch v8 active")
        );
    }
}
