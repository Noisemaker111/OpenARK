//! Crosshair world pings: raytrace via `GetPlayerViewPoint` + `UWorld::LineTraceSingle`
//! (works on foot, on land mounts, and on flyers), frustum-safe `SceneView` projection with
//! screen-edge clamping, and crisp `FCanvasTriangleItem` downward chevron markers.

use crate::game::field::*;
use crate::hud::canvas::{CanvasCtx, FontKind, palette, parse_hex_color};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::map::settings::{self, PingSettings};
use crate::ue::{ark_has_focus, is_key_down, pawn_of, player_location, read, sym};
use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const SYM_GET_VIEW_POINT: &str =
    "?GetPlayerViewPoint@AShooterPlayerController@@UEBAXAEAVFVector@@AEAVFRotator@@@Z";
const SYM_GET_PLAYER_CHAR: &str =
    "?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ";
const SYM_GET_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_LINE_TRACE: &str =
    "?LineTraceSingle@UWorld@@QEBA_NAEAUFHitResult@@AEBVFVector@@1W4ECollisionChannel@@AEBUFCollisionQueryParams@@AEBUFCollisionResponseParams@@_NM@Z";
const SYM_QUERY_PARAMS_CTOR: &str = "??0FCollisionQueryParams@@QEAA@VFName@@_NPEBVAActor@@@Z";
const SYM_QUERY_PARAMS_ADD: &str =
    "?AddIgnoredActor@FCollisionQueryParams@@QEAAXPEBVAActor@@@Z";
const SYM_QUERY_PARAMS_DTOR: &str = "??1FCollisionQueryParams@@QEAA@XZ";
const SYM_DEFAULT_RESPONSE: &str = "?DefaultResponseParam@FCollisionResponseParams@@2U1@A";
const SYM_WEAK_PTR_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
const SYM_GET_SHOOTER_HUD: &str = "?GetShooterHUD@AShooterPlayerController@@QEBAPEAVAShooterHUD@@XZ";

/// `ECollisionChannel::ECC_Visibility` = 2 in ARK's UE4.5 fork.
const ECC_VISIBILITY: i32 = 2;
/// 1 km max crosshair raytrace distance in UE4 cm.
const TRACE_DIST_CM: f32 = 100_000.0;
/// Default ping lifetime in seconds when the server doesn't send an explicit duration.
const DEFAULT_PING_SECS: f32 = 20.0;
/// `FHitResult::ImpactPoint` byte offset (verified in ShooterGame.pdb & `hitreg.rs`).
const HIT_IMPACT_POINT_OFF: usize = 0x20;

#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    pub id: u32,
    pub pos: [f32; 3],
    pub by: String,
    pub color_hex: String,
    pub duration_s: f32,
}

#[derive(Clone, Debug)]
pub struct ActivePing {
    pub ping: Ping,
    pub age_s: f32,
}

/// Decodes either the legacy 5-field (`id|x|y|z|by`) or extended 7-field
/// (`id|x|y|z|by|rrggbb|dur_s`) server ping payload.
pub fn decode(arg: &str) -> Option<Ping> {
    let parts: Vec<&str> = arg.split('|').collect();
    if parts.len() < 5 {
        return None;
    }
    let id = parts[0].trim().parse().ok()?;
    let x = parts[1].trim().parse::<f32>().ok()?;
    let y = parts[2].trim().parse::<f32>().ok()?;
    let z = parts[3].trim().parse::<f32>().ok()?;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    let by = parts[4].trim().to_string();
    let color_hex = parts
        .get(5)
        .map(|s| s.trim().trim_start_matches('#'))
        .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or("FFB020")
        .to_ascii_uppercase();
    let duration_s = parts
        .get(6)
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|d| d.is_finite())
        .map(|d| d.clamp(5.0, 60.0))
        .unwrap_or(DEFAULT_PING_SECS);
    Some(Ping { id, pos: [x, y, z], by, color_hex, duration_s })
}

/// Formats `arkmods` client->server ping command (`ping x y z rrggbb dur_s`).
pub fn encode_send_cmd(pos: [f32; 3], color_hex: &str, duration_s: u32) -> String {
    let clean_hex = color_hex.trim().trim_start_matches('#');
    let hex = if clean_hex.len() == 6 && clean_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        clean_hex.to_ascii_lowercase()
    } else {
        "ffb020".to_string()
    };
    let dur = duration_s.clamp(5, 60);
    format!("ping {:.0} {:.0} {:.0} {hex} {dur}", pos[0], pos[1], pos[2])
}

/// Compact distance readout placed beneath the ping chevron (`"48 m"` or `"1.4 km"`).
pub fn format_distance(metres: f32) -> String {
    let m = metres.max(0.0);
    if m >= 1000.0 {
        format!("{:.1} km", m / 1000.0)
    } else {
        format!("{:.0} m", m)
    }
}

/// Computes unit forward vector from UE4 `FRotator(pitch_deg, yaw_deg, roll_deg)`.
pub fn forward_from_rotator(pitch_deg: f32, yaw_deg: f32) -> [f32; 3] {
    let (sp, cp) = pitch_deg.to_radians().sin_cos();
    let (sy, cy) = yaw_deg.to_radians().sin_cos();
    [cp * cy, cp * sy, sp]
}

/// Computes the raytrace end point `max_dist` cm ahead of `start` along `(pitch_deg, yaw_deg)`.
pub fn trace_end(start: [f32; 3], pitch_deg: f32, yaw_deg: f32, max_dist: f32) -> [f32; 3] {
    let f = forward_from_rotator(pitch_deg, yaw_deg);
    [start[0] + f[0] * max_dist, start[1] + f[1] * max_dist, start[2] + f[2] * max_dist]
}

/// Deduplicates non-null actors to ignore during the crosshair ping trace so neither the
/// survivor nor a ridden mount/flyer intercepts the player's own ping ray.
pub fn collect_trace_ignore_actors(pawn: usize, survivor: usize, riding_dino: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(3);
    for a in [pawn, survivor, riding_dino] {
        if a >= 0x10000 && !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// Chooses the final ping world coordinate: uses the raytrace hit when present, and falls back
/// to `player_pos` ONLY when aiming at empty sky with no hit.
pub fn resolve_ping_position(
    trace_hit: Option<[f32; 3]>,
    player_pos: Option<[f32; 3]>,
) -> Option<([f32; 3], bool)> {
    if let Some(p) = trace_hit.filter(|p| p.iter().all(|v| v.is_finite())) {
        return Some((p, true));
    }
    player_pos.filter(|p| p.iter().all(|v| v.is_finite())).map(|p| (p, false))
}

/// Pure UI/input gate for pinging. Deliberately allows riding flyers and dinos!
#[derive(Clone, Copy, Debug, Default)]
pub struct PingGateState {
    pub enabled: bool,
    pub pawn_present: bool,
    pub show_mouse_cursor: bool,
    pub opened_inventory: bool,
    pub opened_hub_ui: bool,
    pub chat_visible: bool,
    pub radial_selector: bool,
    pub ui_consuming_input: bool,
    pub map_interactive_open: bool,
}

pub fn is_ping_blocked(g: PingGateState) -> Option<&'static str> {
    if !g.enabled {
        return Some("pings disabled in settings");
    }
    if !g.pawn_present {
        return Some("no active pawn");
    }
    if g.map_interactive_open {
        return Some("interactive map cursor open");
    }
    if g.ui_consuming_input {
        return Some("ARK UI is consuming input");
    }
    if g.show_mouse_cursor {
        return Some("mouse cursor is showing");
    }
    if g.opened_inventory {
        return Some("inventory is open");
    }
    if g.opened_hub_ui {
        return Some("hub UI is open");
    }
    if g.chat_visible {
        return Some("chat input is open");
    }
    if g.radial_selector {
        return Some("radial menu is open");
    }
    None
}

/// Result of projecting a 3D world point through `FSceneView::ViewProjectionMatrix`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProjectedPing {
    OnScreen { x: f32, y: f32 },
    OffScreenEdge { x: f32, y: f32, angle_rad: f32 },
}

/// Frustum-safe projection using `ViewProjectionMatrix`, preventing the near-plane `±155,000 px`
/// coordinate blowup (`w <= 1.0`) and cleanly clamping off-screen or behind-camera pings onto
/// an inner viewport border with an accurate turn direction angle.
pub fn project_world_point(
    world: [f32; 3],
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
    edge_margin: f32,
) -> Option<ProjectedPing> {
    if clip_x < 64.0 || clip_y < 64.0 || !world.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [x, y, z] = world;
    let cx = x * vp[0][0] + y * vp[1][0] + z * vp[2][0] + vp[3][0];
    let cy = x * vp[0][1] + y * vp[1][1] + z * vp[2][1] + vp[3][1];
    let cw = x * vp[0][3] + y * vp[1][3] + z * vp[2][3] + vp[3][3];
    if !cx.is_finite() || !cy.is_finite() || !cw.is_finite() {
        return None;
    }

    let margin = edge_margin.clamp(16.0, (clip_x.min(clip_y) * 0.4).max(16.0));
    let half_w = clip_x * 0.5;
    let half_h = clip_y * 0.5;

    if cw > 1.0 {
        let ndc_x = cx / cw;
        let ndc_y = cy / cw;
        let sx = (ndc_x * 0.5 + 0.5) * clip_x;
        let sy = (0.5 - ndc_y * 0.5) * clip_y;
        if sx >= margin && sx <= clip_x - margin && sy >= margin && sy <= clip_y - margin {
            return Some(ProjectedPing::OnScreen { x: sx, y: sy });
        }
    }

    // Off-screen or behind camera (`cw <= 1.0`): project direction from screen center onto edge box.
    let (mut dx, mut dy) = if cw > 0.01 {
        (cx / cw, -(cy / cw))
    } else {
        // Invert direction when behind the camera plane so the edge chevron points the turn direction.
        (-cx, cy)
    };
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len < 1e-5 {
        dx = 0.0;
        dy = 1.0;
    } else {
        dx /= len;
        dy /= len;
    }

    let max_x = (half_w - margin).max(1.0);
    let max_y = (half_h - margin).max(1.0);
    let tx = if dx.abs() > 1e-5 { max_x / dx.abs() } else { f32::INFINITY };
    let ty = if dy.abs() > 1e-5 { max_y / dy.abs() } else { f32::INFINITY };
    let t = tx.min(ty);
    let ex = (half_w + dx * t).clamp(margin, clip_x - margin);
    let ey = (half_h + dy * t).clamp(margin, clip_y - margin);
    Some(ProjectedPing::OffScreenEdge { x: ex, y: ey, angle_rad: dy.atan2(dx) })
}

type GetViewPointFn = unsafe extern "system" fn(*const c_void, *mut [f32; 3], *mut [f32; 3]);
type GetPlayerCharFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type LineTraceFn = unsafe extern "system" fn(
    *const c_void,
    *mut u8,
    *const [f32; 3],
    *const [f32; 3],
    i32,
    *const u8,
    *const c_void,
    u8,
    f32,
) -> bool;
type QueryParamsCtorFn = unsafe extern "system" fn(*mut u8, u64, bool, *const c_void) -> *mut u8;
type QueryParamsAddFn = unsafe extern "system" fn(*mut u8, *const c_void);
type QueryParamsDtorFn = unsafe extern "system" fn(*mut u8);
type WeakPtrGetFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type GetShooterHudFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;

struct TraceFns {
    get_view_point: GetViewPointFn,
    get_player_char: Option<GetPlayerCharFn>,
    get_world: GetWorldFn,
    line_trace: LineTraceFn,
    params_ctor: QueryParamsCtorFn,
    params_add: QueryParamsAddFn,
    params_dtor: QueryParamsDtorFn,
    default_response: *const c_void,
    weak_get: Option<WeakPtrGetFn>,
    get_shooter_hud: Option<GetShooterHudFn>,
}
unsafe impl Send for TraceFns {}
unsafe impl Sync for TraceFns {}

static FNS: OnceLock<TraceFns> = OnceLock::new();

struct State {
    pings: Vec<(Ping, Instant)>,
    key_down: bool,
    queued_map_pings: Vec<[f32; 3]>,
}

static STATE: Mutex<State> = Mutex::new(State {
    pings: Vec::new(),
    key_down: false,
    queued_map_pings: Vec::new(),
});
static BENCH_TRIGGER: AtomicBool = AtomicBool::new(false);
static LAST_DRAWN_ID: AtomicU32 = AtomicU32::new(0);
static HUD_FRAMES_UNPROJECTED: AtomicU32 = AtomicU32::new(0);
static BENCH_SENT_AT: Mutex<Option<Instant>> = Mutex::new(None);
static PING_RECEIVED_AT: Mutex<Option<(u32, Instant)>> = Mutex::new(None);

/// Queues a single ping from a bench script (`ping` step).
pub fn request_bench_ping() {
    BENCH_TRIGGER.store(true, Relaxed);
}

/// Queues a world-coordinate ping clicked inside the interactive full map.
pub fn queue_world_ping(pos: [f32; 3]) {
    if pos.iter().all(|v| v.is_finite()) {
        if let Ok(mut st) = STATE.lock() {
            st.queued_map_pings.push(pos);
        }
    }
}

/// Snapshot of active non-expired pings for rendering on the minimap and full map.
pub fn active_pings() -> Vec<ActivePing> {
    let Ok(st) = STATE.try_lock() else {
        return Vec::new();
    };
    st.pings
        .iter()
        .filter_map(|(p, got)| {
            let age = got.elapsed().as_secs_f32();
            (age <= p.duration_s).then(|| ActivePing { ping: p.clone(), age_s: age })
        })
        .collect()
}

/// Resolves the PDB symbols needed for crosshair world raytracing.
/// HUD drawing itself is owned by `crate::hud::install()`.
pub fn install() {
    let req = [
        SYM_GET_VIEW_POINT,
        SYM_GET_WORLD,
        SYM_LINE_TRACE,
        SYM_QUERY_PARAMS_CTOR,
        SYM_QUERY_PARAMS_ADD,
        SYM_QUERY_PARAMS_DTOR,
        SYM_DEFAULT_RESPONSE,
    ];
    let got: Vec<Option<usize>> = req.iter().map(|n| sym(n)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("pings: trace symbol missing: {}", req[i]));
        return;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let _ = FNS.set(unsafe {
        TraceFns {
            get_view_point: std::mem::transmute(a[0]),
            get_player_char: sym(SYM_GET_PLAYER_CHAR).map(|p| std::mem::transmute(p)),
            get_world: std::mem::transmute(a[1]),
            line_trace: std::mem::transmute(a[2]),
            params_ctor: std::mem::transmute(a[3]),
            params_add: std::mem::transmute(a[4]),
            params_dtor: std::mem::transmute(a[5]),
            default_response: a[6] as *const c_void,
            weak_get: sym(SYM_WEAK_PTR_GET).map(|p| std::mem::transmute(p)),
            get_shooter_hud: sym(SYM_GET_SHOOTER_HUD).map(|p| std::mem::transmute(p)),
        }
    });
    crate::log("pings: crosshair UWorld::LineTraceSingle + SceneView chevron markers ready");
}

/// Pure platform-independent ping renderer emitting `DrawCmd` primitives into `DrawList`
/// (shared identically between live UE4 `AShooterHUD::DrawHUD` and offline HTML5 preview!).
pub fn draw_pings_to_list(
    list: &mut DrawList,
    pings: &[ActivePing],
    vp: &[[f32; 4]; 4],
    player_pos: Option<[f32; 3]>,
    cfg: &PingSettings,
) -> Vec<(Ping, f32, f32, String)> {
    let mut drawn = Vec::new();
    let scale = cfg.scale.clamp(0.6, 2.0);
    for ap in pings {
        let p = &ap.ping;
        let age = ap.age_s;
        let fade = if p.duration_s - age < 1.5 {
            ((p.duration_s - age) / 1.5).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if fade <= 0.01 {
            continue;
        }
        let Some(proj) = project_world_point(p.pos, vp, list.clip_x, list.clip_y, 38.0) else {
            continue;
        };
        let metres = player_pos.map_or(0.0, |m| {
            ((m[0] - p.pos[0]).powi(2) + (m[1] - p.pos[1]).powi(2) + (m[2] - p.pos[2]).powi(2))
                .sqrt()
                / 100.0
        });
        let dist_text = format_distance(metres);
        let fill = parse_hex_color(&p.color_hex, 0.96 * fade)
            .unwrap_or_else(|| palette::ACCENT_AMBER.with_alpha(0.96 * fade));
        let outline = palette::OUTLINE_DARK.with_alpha(0.88 * fade);
        let text_col = palette::TEXT_PRIMARY.with_alpha(0.98 * fade);
        let dist_col = palette::TEXT_MUTED.with_alpha(0.95 * fade);

        match proj {
            ProjectedPing::OnScreen { x, y } => {
                let bob = (age * 4.5).sin().abs() * 3.5 * scale;
                // Crisp vector ping downward chevron + shadowed text ONLY (ZERO CircleGlow green box!).
                list.draw_ping_arrow(x, y - bob, scale, fill, outline);

                let arrow_top_y = y - bob - 24.0 * scale;
                if !p.by.is_empty() {
                    list.draw_styled_text(
                        x,
                        arrow_top_y - 9.0 * scale,
                        &p.by,
                        TextStyle::UiSemiBold,
                        FontKind::Normal,
                        0.84 * scale,
                        text_col,
                        TextAlign::Center,
                        true,
                    );
                }

                list.draw_styled_text(
                    x,
                    y + 13.0 * scale,
                    &dist_text,
                    TextStyle::HudShadowed,
                    FontKind::Small,
                    0.80 * scale,
                    dist_col,
                    TextAlign::Center,
                    true,
                );
                drawn.push((p.clone(), x, y, dist_text));
            }
            ProjectedPing::OffScreenEdge { x, y, angle_rad } => {
                if cfg.show_offscreen_edge {
                    list.draw_chevron(x, y, angle_rad, 9.0 * scale, fill, outline);
                    let nudge_x = (list.clip_x * 0.5 - x).signum() * 34.0;
                    let nudge_y = (list.clip_y * 0.5 - y).signum() * 14.0;
                    let lx = (x + nudge_x).clamp(48.0, list.clip_x - 48.0);
                    let ly = (y + nudge_y).clamp(24.0, list.clip_y - 24.0);
                    let edge_lbl = if p.by.is_empty() {
                        dist_text.clone()
                    } else {
                        format!("{}  {}", p.by, dist_text)
                    };
                    list.draw_styled_text(
                        lx,
                        ly,
                        &edge_lbl,
                        TextStyle::UiSemiBold,
                        FontKind::Small,
                        0.78 * scale,
                        text_col,
                        TextAlign::Center,
                        true,
                    );
                }
                drawn.push((p.clone(), x, y, dist_text));
            }
        }
    }
    drawn
}

/// Renders all active world pings cleanly onto the active HUD canvas.
///
/// # Safety
/// Called on the Game Thread from `crate::hud::draw_hud_hook`.
pub unsafe fn draw_on_hud(ctx: &CanvasCtx) {
    let cfg = settings::snapshot().ping;
    if !cfg.enabled {
        return;
    }
    let pings = active_pings();
    if pings.is_empty() {
        return;
    }
    let pc: *mut c_void = unsafe { read(ctx.hud, AHUD_PlayerOwner) };
    if (pc as usize) < 0x10000 {
        return;
    }
    let Some(vp) = ctx.view_projection_matrix() else {
        return;
    };
    let me = player_location(pc);
    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
    let drawn = draw_pings_to_list(&mut list, &pings, &vp, me, &cfg);
    ctx.submit_draw_list(&list);

    for (p, x, y, dist_text) in &drawn {
        record_drawn_if_new(p, *x, *y, dist_text);
    }

    if drawn.is_empty() {
        let newest = pings.last().map(|ap| ap.ping.id).unwrap_or(0);
        if newest != 0
            && LAST_DRAWN_ID.load(Relaxed) != newest
            && HUD_FRAMES_UNPROJECTED.fetch_add(1, Relaxed) + 1 == 60
        {
            crate::log("pings: ping received from server but never projected on HUD after 60 frames");
            crate::diag::event("ping_failed", "ping received from server but never projected on HUD", "");
        }
    }
}

fn record_drawn_if_new(p: &Ping, x: f32, y: f32, dist: &str) {
    if LAST_DRAWN_ID.swap(p.id, Relaxed) != p.id {
        HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
        if let Ok(mut rx) = PING_RECEIVED_AT.try_lock() {
            *rx = None;
        }
        crate::log(&format!("pings: drew '{}' ({dist}) at ({x:.0}, {y:.0})", p.by));
        crate::diag::event(
            "ping_drawn",
            &format!("{} {dist}", p.by),
            &format!("\"id\":{},\"x\":{x:.0},\"y\":{y:.0}", p.id),
        );
    }
}

/// Handles server `pinged` / `unping` messages on the game thread.
pub fn on_message(verb: &str, arg: &str) {
    let mut st = STATE.lock().unwrap();
    match verb {
        "pinged" => {
            let Some(p) = decode(arg) else {
                crate::log(&format!("pings: unreadable ping '{arg}'"));
                return;
            };
            crate::diag::event("ping", &p.by, "");
            if let Ok(mut s) = BENCH_SENT_AT.lock() {
                *s = None;
            }
            HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
            if let Ok(mut rx) = PING_RECEIVED_AT.lock() {
                *rx = Some((p.id, Instant::now()));
            }
            st.pings.retain(|(q, _)| q.id != p.id);
            st.pings.push((p, Instant::now()));
        }
        "unping" => {
            if let Ok(id) = arg.trim().parse::<u32>() {
                st.pings.retain(|(q, _)| q.id != id);
            }
        }
        _ => {}
    }
}

unsafe fn read_gate_state(f: &TraceFns, pc: *mut c_void, enabled: bool) -> PingGateState {
    let pawn = pawn_of(pc);
    let cursor: u32 = unsafe { read(pc, APlayerController_bShowMouseCursor) };
    let mut state = PingGateState {
        enabled,
        pawn_present: (pawn as usize) >= 0x10000,
        show_mouse_cursor: (cursor & APlayerController_bShowMouseCursor_MASK) != 0,
        ui_consuming_input: unsafe { crate::map::is_ark_ui_consuming_input(pc) },
        map_interactive_open: crate::map::is_interactive_open(),
        ..Default::default()
    };
    if let Some(get_hud) = f.get_shooter_hud {
        let hud = unsafe { get_hud(pc) };
        if (hud as usize) >= 0x10000 {
            let inv: usize = unsafe { read(hud, AShooterHUD_CurrentOpenedInventory) };
            let hub: usize = unsafe { read(hud, AShooterHUD_CurrentlyOpenedHubUI) };
            let chat: u8 = unsafe { read(hud, AShooterHUD_bChatVisible) };
            let radial: usize = unsafe { read(hud, AShooterHUD_CurrentRadialSelector) };
            state.opened_inventory = inv >= 0x10000;
            state.opened_hub_ui = hub >= 0x10000;
            state.chat_visible = chat != 0;
            state.radial_selector = radial >= 0x10000;
        }
    }
    state
}

/// Runs `GetPlayerViewPoint` + `UWorld::LineTraceSingle` (`ECC_Visibility`) ignoring both the
/// survivor pawn and any mounted dino/flyer pawn.
unsafe fn trace_crosshair(f: &TraceFns, pc: *mut c_void) -> Option<[f32; 3]> {
    let world = unsafe { (f.get_world)(pc) };
    if (world as usize) < 0x10000 {
        return None;
    }
    let mut view_loc = [0f32; 3];
    let mut view_rot = [0f32; 3];
    unsafe { (f.get_view_point)(pc, &mut view_loc, &mut view_rot) };
    if !view_loc.iter().all(|v| v.is_finite()) || !view_rot.iter().all(|v| v.is_finite()) {
        return None;
    }
    let end = trace_end(view_loc, view_rot[0], view_rot[1], TRACE_DIST_CM);

    let pawn = pawn_of(pc) as usize;
    let survivor = f.get_player_char.map(|g| unsafe { g(pc) } as usize).unwrap_or(0);
    let riding_dino = if survivor >= 0x10000 {
        f.weak_get
            .map(|wg| unsafe { wg((survivor + AShooterCharacter_RidingDino) as *const c_void) } as usize)
            .unwrap_or(0)
    } else {
        0
    };
    let ignores = collect_trace_ignore_actors(pawn, survivor, riding_dino);

    #[repr(C, align(16))]
    struct ParamsBuf([u8; 128]);
    #[repr(C, align(16))]
    struct HitBuf([u8; 160]);
    let mut params = ParamsBuf([0u8; 128]);
    let mut hit = HitBuf([0u8; 160]);

    let first_ignore = ignores.first().copied().unwrap_or(0) as *const c_void;
    unsafe { (f.params_ctor)(params.0.as_mut_ptr(), 0, false, first_ignore) };
    for &extra in ignores.iter().skip(1) {
        unsafe { (f.params_add)(params.0.as_mut_ptr(), extra as *const c_void) };
    }
    let hit_ok = unsafe {
        (f.line_trace)(
            world,
            hit.0.as_mut_ptr(),
            &view_loc,
            &end,
            ECC_VISIBILITY,
            params.0.as_ptr(),
            f.default_response,
            0,
            0.0,
        )
    };
    unsafe { (f.params_dtor)(params.0.as_mut_ptr()) };

    if hit_ok {
        let pt: [f32; 3] = unsafe { *(hit.0.as_ptr().add(HIT_IMPACT_POINT_OFF) as *const [f32; 3]) };
        pt.iter().all(|v| v.is_finite()).then_some(pt)
    } else {
        None
    }
}

/// Game thread, every tick while joined to a server speaking our `arkmods` channel.
pub fn tick(pc: *mut c_void, send: impl Fn(&str)) {
    let Some(f) = FNS.get() else { return };
    let cfg = settings::snapshot().ping;

    // Drain any pings clicked inside our interactive full map first.
    let map_pings = {
        let mut st = STATE.lock().unwrap();
        st.pings.retain(|(p, got)| got.elapsed().as_secs_f32() <= p.duration_s + 1.0);
        std::mem::take(&mut st.queued_map_pings)
    };
    for pos in map_pings {
        send(&encode_send_cmd(pos, &cfg.color_hex, cfg.duration_s));
    }

    let down = cfg.enabled && cfg.key_vk > 0 && is_key_down(cfg.key_vk);
    let pressed = {
        let mut st = STATE.lock().unwrap();
        let was = std::mem::replace(&mut st.key_down, down);
        down && !was
    };

    if let Ok(mut sent) = BENCH_SENT_AT.try_lock() {
        if sent.is_some_and(|t| t.elapsed().as_secs() >= 10) {
            *sent = None;
            crate::log("pings: server did not relay ping within 10 s (ping relay not loaded on server?)");
            crate::diag::event(
                "ping_failed",
                "server did not relay ping within 10 s (ping relay not loaded on server?)",
                "",
            );
        }
    }
    if let Ok(mut rx) = PING_RECEIVED_AT.try_lock() {
        if rx.is_some_and(|(id, t)| LAST_DRAWN_ID.load(Relaxed) != id && t.elapsed().as_secs() >= 10) {
            *rx = None;
            crate::log("pings: ping received from server but AShooterHUD::DrawHUD did not draw it within 10 s");
            crate::diag::event("ping_failed", "ping received from server but HUD did not draw it within 10 s", "");
        }
    }

    let bench_req = BENCH_TRIGGER.swap(false, Relaxed);
    if !pressed && !bench_req {
        return;
    }
    if !bench_req && !ark_has_focus() {
        return;
    }

    let gate = unsafe { read_gate_state(f, pc, cfg.enabled || bench_req) };
    if let Some(why) = is_ping_blocked(gate) {
        crate::log(&format!("pings: ping ignored: {why}"));
        if bench_req {
            BENCH_TRIGGER.store(true, Relaxed);
        }
        return;
    }

    let hit = unsafe { trace_crosshair(f, pc) };
    let fallback = player_location(pc);
    if let Some((pos, from_trace)) = resolve_ping_position(hit, fallback) {
        crate::log(&format!(
            "pings: ping at {:.0} {:.0} {:.0} ({})",
            pos[0],
            pos[1],
            pos[2],
            if from_trace { "crosshair trace" } else { "sky fallback" }
        ));
        if bench_req {
            if let Ok(mut sent) = BENCH_SENT_AT.lock() {
                *sent = Some(Instant::now());
            }
        }
        send(&encode_send_cmd(pos, &cfg.color_hex, cfg.duration_s));
    }
}

/// Clears session pings when disconnecting from a server or deactivating for hot-swap.
pub fn forget() {
    LAST_DRAWN_ID.store(0, Relaxed);
    HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
    if let Ok(mut s) = BENCH_SENT_AT.lock() {
        *s = None;
    }
    if let Ok(mut rx) = PING_RECEIVED_AT.lock() {
        *rx = None;
    }
    if let Ok(mut st) = STATE.lock() {
        st.pings.clear();
        st.queued_map_pings.clear();
        st.key_down = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_legacy_five_field_and_extended_seven_field_pings() {
        assert_eq!(
            decode("7|80000|-40000|100|Jon"),
            Some(Ping {
                id: 7,
                pos: [80000.0, -40000.0, 100.0],
                by: "Jon".into(),
                color_hex: "FFB020".into(),
                duration_s: 20.0,
            })
        );
        assert_eq!(
            decode("9|100|200|300|Sam|3da66b|45"),
            Some(Ping {
                id: 9,
                pos: [100.0, 200.0, 300.0],
                by: "Sam".into(),
                color_hex: "3DA66B".into(),
                duration_s: 45.0,
            })
        );
        assert!(decode("7|1|2").is_none());
        assert_eq!(encode_send_cmd([10.4, -20.6, 5.0], "#3DA66B", 30), "ping 10 -21 5 3da66b 30");
        assert_eq!(format_distance(48.2), "48 m");
        assert_eq!(format_distance(1420.0), "1.4 km");
    }

    #[test]
    fn raytrace_ignores_rider_and_mount_and_only_falls_back_on_sky_miss() {
        let ignores = collect_trace_ignore_actors(0x20000, 0x30000, 0x20000);
        assert_eq!(ignores, vec![0x20000, 0x30000]);
        assert!(collect_trace_ignore_actors(0, 0x10, 0).is_empty());

        let fwd = forward_from_rotator(0.0, 90.0);
        assert!(fwd[0].abs() < 1e-5 && (fwd[1] - 1.0).abs() < 1e-5 && fwd[2].abs() < 1e-5);
        let end = trace_end([10.0, 20.0, 30.0], 0.0, 0.0, 1000.0);
        assert!((end[0] - 1010.0).abs() < 1e-3 && (end[1] - 20.0).abs() < 1e-3);

        // Hit wins over player position; miss falls back to player position.
        assert_eq!(
            resolve_ping_position(Some([500.0, 600.0, 700.0]), Some([1.0, 2.0, 3.0])),
            Some(([500.0, 600.0, 700.0], true))
        );
        assert_eq!(
            resolve_ping_position(None, Some([1.0, 2.0, 3.0])),
            Some(([1.0, 2.0, 3.0], false))
        );
    }

    #[test]
    fn gate_allows_riding_and_blocks_open_ui_only() {
        let riding_ok = PingGateState {
            enabled: true,
            pawn_present: true,
            ..Default::default()
        };
        assert_eq!(is_ping_blocked(riding_ok), None);
        assert!(is_ping_blocked(PingGateState { opened_inventory: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { chat_visible: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { map_interactive_open: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { radial_selector: true, ..riding_ok }).is_some());
        assert!(is_ping_blocked(PingGateState { ui_consuming_input: true, ..riding_ok }).is_some());
    }

    #[test]
    fn ping_draw_emits_no_circle_glow_bloom_command() {
        use crate::hud::ark_ui::ArkUiTex;
        use crate::hud::draw_cmd::{DrawCmd, DrawList};

        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        let ping = ActivePing {
            ping: Ping {
                id: 1,
                pos: [0.0, 0.0, 500.0],
                by: "Jon".into(),
                color_hex: "FFB020".into(),
                duration_s: 20.0,
            },
            age_s: 1.0,
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let cfg = crate::map::settings::PingSettings::default();
        let drawn = draw_pings_to_list(&mut list, &[ping], &vp, Some([0.0, 0.0, 0.0]), &cfg);
        assert_eq!(drawn.len(), 1);
        assert!(!list.cmds.is_empty(), "ping should draw marker + label");
        for cmd in &list.cmds {
            match cmd {
                DrawCmd::TexturedQuad { tex, .. }
                | DrawCmd::NineSlice { tex, .. }
                | DrawCmd::Triangle { tex, .. } => {
                    assert_ne!(
                        tex.ark_tex(),
                        Some(ArkUiTex::CircleGlow),
                        "CircleGlow bloom texture must never be emitted for pings"
                    );
                }
                _ => {}
            }
        }
    }

    #[test]
    fn projection_clamps_near_plane_and_behind_camera_without_blowup() {
        // Simple perspective-like VP matrix: cx = x, cy = y, cw = z.
        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
        ];
        // Center point in front of camera (z = 100) -> exact screen center.
        let on = project_world_point([0.0, 0.0, 100.0], &vp, 1920.0, 1080.0, 40.0).unwrap();
        assert_eq!(on, ProjectedPing::OnScreen { x: 960.0, y: 540.0 });

        // Grazing near-plane point (z = 0.005, x = 500) -> previously exploded to +155,000 px!
        let grazing = project_world_point([500.0, 0.0, 0.005], &vp, 1920.0, 1080.0, 40.0).unwrap();
        match grazing {
            ProjectedPing::OffScreenEdge { x, y, .. } => {
                assert!((40.0..=1880.0).contains(&x), "x={x} must clamp inside viewport");
                assert!((40.0..=1040.0).contains(&y), "y={y} must clamp inside viewport");
            }
            other => panic!("expected clamped edge, got {other:?}"),
        }

        // Behind-camera point to the right (x = +100, z = -50) -> clamps to left/right edge without NaN.
        let behind = project_world_point([100.0, 0.0, -50.0], &vp, 1920.0, 1080.0, 40.0).unwrap();
        match behind {
            ProjectedPing::OffScreenEdge { x, y, angle_rad } => {
                assert!((40.0..=1880.0).contains(&x));
                assert!((40.0..=1040.0).contains(&y));
                assert!(angle_rad.is_finite());
            }
            other => panic!("expected OffScreenEdge for behind-camera point, got {other:?}"),
        }
    }
}
