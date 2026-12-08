//! Crosshair world & live creature pings: raytrace via `GetPlayerViewPoint` +
//! `UWorld::LineTraceSingle` (works on foot, on land mounts, and on flyers), creature/dino
//! identification (`DinoID1`/`DinoID2`, level, species, wild/tamed/alpha), 60–144 Hz live actor
//! following, frustum-safe `SceneView` projection with screen-edge clamping, and crisp
//! ARK-native corner brackets + downward chevron markers.

use crate::game::field::*;
use crate::hud::canvas::{CanvasCtx, Color, FontKind, palette, parse_hex_color};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::map::settings::{self, PingSettings};
use crate::ue::{
    FString, TArray, actor_location, ark_has_focus, is_key_down, pawn_of, player_location, read,
    read_fstring, sym,
};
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
const SYM_HIT_GET_ACTOR: &str = "?GetActor@FHitResult@@QEBAPEAVAActor@@XZ";
const SYM_DINO_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";
const SYM_NAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_GET_ALL_ACTORS: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";

/// `ECollisionChannel::ECC_Visibility` = 2 in ARK's UE4.5 fork.
const ECC_VISIBILITY: i32 = 2;
/// 1 km max crosshair raytrace distance in UE4 cm.
const TRACE_DIST_CM: f32 = 100_000.0;
/// Default ping lifetime in seconds when the server doesn't send an explicit duration.
const DEFAULT_PING_SECS: f32 = 20.0;
/// `FHitResult::ImpactPoint` byte offset (verified in ShooterGame.pdb & `hitreg.rs`).
const HIT_IMPACT_POINT_OFF: usize = 0x20;
/// `FHitResult::Actor` (`TWeakObjectPtr<AActor>`) byte offset (verified in ShooterGame.pdb).
const HIT_ACTOR_WEAK_OFF: usize = 0x60;
/// `APrimalCharacter::bIsDead` (`UChar:1@bit5`, mask `0x20`, verified in ShooterGame.pdb & `widgets.rs`).
const APRIMAL_CHAR_B_IS_DEAD_OFF: usize = 0x08b8;
const APRIMAL_CHAR_B_IS_DEAD_MASK: u8 = 0x20;
/// Teams below this are wild creatures (ARK's split: tribes and players are >= 50,000).
const WILD_TEAM_MAX: i32 = 50_000;
/// Min/max screen-space target corner bracket side length in pixels.
pub const BRACKET_MIN_PX: f32 = 22.0;
pub const BRACKET_MAX_PX: f32 = 140.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreatureKind {
    Wild,
    Tamed,
    Alpha,
}

impl CreatureKind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Wild => "wild",
            Self::Tamed => "tamed",
            Self::Alpha => "alpha",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tamed" | "tribe" | "ally" => Self::Tamed,
            "alpha" | "hostile" | "boss" => Self::Alpha,
            _ => Self::Wild,
        }
    }

    /// Restrained ARK-native accent hex (amber-gold for wild, soft sage-green for tamed,
    /// warm coral for alpha/hostile — zero neon!).
    pub fn accent_hex(self) -> &'static str {
        match self {
            Self::Wild => "D9A441",
            Self::Tamed => "62B87A",
            Self::Alpha => "DC7363",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreatureTag {
    pub dino_id1: u32,
    pub dino_id2: u32,
    pub label: String,
    pub kind: CreatureKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreatureBounds {
    pub radius_uu: f32,
    pub half_height_uu: f32,
}

impl Default for CreatureBounds {
    fn default() -> Self {
        Self { radius_uu: 85.0, half_height_uu: 95.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    pub id: u32,
    pub pos: [f32; 3],
    pub by: String,
    pub color_hex: String,
    pub duration_s: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodedPing {
    pub ping: Ping,
    pub creature: Option<CreatureTag>,
}

#[derive(Clone, Debug)]
pub struct ActivePing {
    pub ping: Ping,
    pub age_s: f32,
}

#[derive(Clone, Debug)]
pub struct RenderPing {
    pub active: ActivePing,
    pub creature: Option<CreatureTag>,
    pub bounds: CreatureBounds,
}

/// Decodes either the legacy 5-field (`id|x|y|z|by`), extended 7–9 field, or creature-tagged
/// (`...|dino=<id1>:<id2>|<label>|<wild|tamed|alpha>`) server ping payload.
pub fn decode_full(arg: &str) -> Option<DecodedPing> {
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

    let creature = parts
        .iter()
        .enumerate()
        .skip(5)
        .find_map(|(idx, field)| {
            let ids = field.trim().strip_prefix("dino=")?;
            let (s1, s2) = ids.split_once(':')?;
            let dino_id1 = s1.trim().parse::<u32>().ok()?;
            let dino_id2 = s2.trim().parse::<u32>().ok()?;
            let label = parts
                .get(idx + 1)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("Creature")
                .chars()
                .take(48)
                .collect::<String>();
            let kind = parts
                .get(idx + 2)
                .map(|s| CreatureKind::parse(s))
                .unwrap_or(CreatureKind::Wild);
            Some(CreatureTag { dino_id1, dino_id2, label, kind })
        });

    Some(DecodedPing {
        ping: Ping { id, pos: [x, y, z], by, color_hex, duration_s },
        creature,
    })
}

/// Decodes either the legacy 5-field (`id|x|y|z|by`) or extended 7-field
/// (`id|x|y|z|by|rrggbb|dur_s`) server ping payload.
#[allow(dead_code)]
pub fn decode(arg: &str) -> Option<Ping> {
    decode_full(arg).map(|d| d.ping)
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

/// Formats a backward-compatible creature ping command (`ping x y z rrggbb dur_s dino=id1:id2:kind:lv:name`).
#[allow(clippy::too_many_arguments)]
pub fn encode_creature_send_cmd(
    pos: [f32; 3],
    color_hex: &str,
    duration_s: u32,
    dino_id1: u32,
    dino_id2: u32,
    kind: CreatureKind,
    level: u32,
    display_name: &str,
) -> String {
    let base = encode_send_cmd(pos, color_hex, duration_s);
    let clean_name: String = display_name
        .chars()
        .map(|c| if c == ':' { ' ' } else { c })
        .filter(|c| !matches!(c, '"' | '|' | '\\' | '\t' | '\n' | '\r'))
        .collect::<String>()
        .trim()
        .chars()
        .take(36)
        .collect();
    let final_name = if clean_name.is_empty() { "Creature" } else { clean_name.as_str() };
    format!("{base} dino={dino_id1}:{dino_id2}:{}:{level}:{final_name}", kind.wire())
}

/// Cleans a UE4 dino Blueprint class name (e.g. `Rex_Character_BP_C`, `MegaRaptor_Character_BP_C`)
/// into a readable species name (`Rex`, `Alpha Raptor`).
pub fn clean_species_name(raw: &str) -> String {
    let mut s = raw.trim();
    for suffix in ["_Character_BP_C", "_Character_BP", "Character_BP_C", "_BP_C", "_C"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped;
            break;
        }
    }
    let alpha_prefix = s
        .strip_prefix("Mega")
        .filter(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_uppercase()));
    let owned = if let Some(rest) = alpha_prefix {
        format!("Alpha {rest}")
    } else {
        s.to_string()
    };
    owned
        .replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Classifies a dino into `Wild`, `Tamed`, or `Alpha` using `AActor::TargetingTeam` and species text.
pub fn classify_creature_kind(targeting_team: i32, descriptive: &str, class_name: &str) -> CreatureKind {
    if targeting_team >= WILD_TEAM_MAX {
        return CreatureKind::Tamed;
    }
    let desc_lo = descriptive.to_ascii_lowercase();
    let cls_lo = class_name.to_ascii_lowercase();
    if desc_lo.contains("alpha")
        || cls_lo.starts_with("mega")
        || cls_lo.contains("alpha")
        || cls_lo.contains("boss")
    {
        CreatureKind::Alpha
    } else {
        CreatureKind::Wild
    }
}

/// Builds a concise creature display name (preferring `DescriptiveName`, appending species when a
/// tamed dino has a custom nickname).
pub fn format_creature_display(
    tamed_name: &str,
    descriptive: &str,
    name_tag: &str,
    class_name: &str,
) -> String {
    let species = [descriptive.trim(), name_tag.trim()]
        .into_iter()
        .find(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let cleaned = clean_species_name(class_name);
            (!cleaned.is_empty()).then_some(cleaned)
        })
        .unwrap_or_else(|| "Creature".into());
    let tamed = tamed_name.trim();
    if !tamed.is_empty() && !tamed.eq_ignore_ascii_case(&species) {
        format!("{tamed} ({species})")
    } else {
        species
    }
}

/// Updates a tracked ping's world position from a live actor location when finite.
pub fn apply_live_creature_position(ping: &mut Ping, live_pos: Option<[f32; 3]>) -> bool {
    if let Some(pos) = live_pos.filter(|p| p.iter().all(|v| v.is_finite())) {
        ping.pos = pos;
        true
    } else {
        false
    }
}

/// Projected screen-space bounding box for subtle ARK-native target corner brackets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CreatureBracket {
    pub cx: f32,
    pub cy: f32,
    pub half_w: f32,
    pub half_h: f32,
}

/// Projects a creature's 3D capsule bounds through `ViewProjectionMatrix` into a screen-space
/// corner-bracket box clamped to `[BRACKET_MIN_PX, BRACKET_MAX_PX]` (`22..140 px`) per axis.
pub fn project_creature_bracket(
    world_center: [f32; 3],
    bounds: CreatureBounds,
    vp: &[[f32; 4]; 4],
    clip_x: f32,
    clip_y: f32,
) -> Option<CreatureBracket> {
    if clip_x < 64.0 || clip_y < 64.0 || !world_center.iter().all(|v| v.is_finite()) {
        return None;
    }
    let project_pt = |p: [f32; 3]| -> Option<[f32; 2]> {
        let cx = p[0] * vp[0][0] + p[1] * vp[1][0] + p[2] * vp[2][0] + vp[3][0];
        let cy = p[0] * vp[0][1] + p[1] * vp[1][1] + p[2] * vp[2][1] + vp[3][1];
        let cw = p[0] * vp[0][3] + p[1] * vp[1][3] + p[2] * vp[2][3] + vp[3][3];
        if !cx.is_finite() || !cy.is_finite() || !cw.is_finite() || cw <= 1.0 {
            return None;
        }
        let sx = ((cx / cw) * 0.5 + 0.5) * clip_x;
        let sy = (0.5 - (cy / cw) * 0.5) * clip_y;
        (sx.is_finite() && sy.is_finite()).then_some([sx, sy])
    };

    let [scx, scy] = project_pt(world_center)?;
    let r = bounds.radius_uu.clamp(25.0, 600.0);
    let hh = bounds.half_height_uu.clamp(25.0, 600.0);
    let samples = [
        [world_center[0] + r, world_center[1], world_center[2]],
        [world_center[0] - r, world_center[1], world_center[2]],
        [world_center[0], world_center[1] + r, world_center[2]],
        [world_center[0], world_center[1] - r, world_center[2]],
        [world_center[0], world_center[1], world_center[2] + hh],
        [world_center[0], world_center[1], world_center[2] - hh],
    ];
    let mut min_x = scx;
    let mut max_x = scx;
    let mut min_y = scy;
    let mut max_y = scy;
    for s in samples {
        if let Some([px, py]) = project_pt(s) {
            min_x = min_x.min(px);
            max_x = max_x.max(px);
            min_y = min_y.min(py);
            max_y = max_y.max(py);
        }
    }
    let w = (max_x - min_x).clamp(BRACKET_MIN_PX, BRACKET_MAX_PX);
    let h = (max_y - min_y).clamp(BRACKET_MIN_PX, BRACKET_MAX_PX);
    Some(CreatureBracket { cx: scx, cy: scy, half_w: w * 0.5, half_h: h * 0.5 })
}

/// Draws 4 restrained ARK-native L-shaped target corner brackets (hairline `DrawCmd::Line` ONLY —
/// ZERO solid boxes, ZERO `CircleGlow`).
fn draw_corner_brackets(list: &mut DrawList, b: CreatureBracket, col: Color, shadow: Color) {
    let arm = (b.half_w.min(b.half_h) * 0.48).clamp(5.0, 16.0);
    let x0 = b.cx - b.half_w;
    let x1 = b.cx + b.half_w;
    let y0 = b.cy - b.half_h;
    let y1 = b.cy + b.half_h;
    let segs = [
        // Top-left
        (x0, y0, x0 + arm, y0),
        (x0, y0, x0, y0 + arm),
        // Top-right
        (x1, y0, x1 - arm, y0),
        (x1, y0, x1, y0 + arm),
        // Bottom-left
        (x0, y1, x0 + arm, y1),
        (x0, y1, x0, y1 - arm),
        // Bottom-right
        (x1, y1, x1 - arm, y1),
        (x1, y1, x1, y1 - arm),
    ];
    for &(ax, ay, bx, by) in &segs {
        list.draw_line(ax + 1.0, ay + 1.0, bx + 1.0, by + 1.0, 2.0, shadow);
    }
    for &(ax, ay, bx, by) in &segs {
        list.draw_line(ax, ay, bx, by, 1.6, col);
    }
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
type HitGetActorFn = unsafe extern "system" fn(*const u8) -> *mut c_void;
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type IsAFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
type NameToStringFn = unsafe extern "system" fn(*const u8, *mut FString);
type FreeFn = unsafe extern "system" fn(*mut c_void);
type GetAllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);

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
    hit_get_actor: Option<HitGetActorFn>,
    dino_class: Option<StaticClassFn>,
    is_a: Option<IsAFn>,
    name_to_string: Option<NameToStringFn>,
    free: Option<FreeFn>,
    get_all_actors: Option<GetAllActorsFn>,
}
unsafe impl Send for TraceFns {}
unsafe impl Sync for TraceFns {}

static FNS: OnceLock<TraceFns> = OnceLock::new();

struct LivePingEntry {
    ping: Ping,
    creature: Option<CreatureTag>,
    bounds: CreatureBounds,
    born: Instant,
}

struct State {
    pings: Vec<LivePingEntry>,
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

/// Snapshot of active non-expired pings for rendering on the minimap and full map
/// (creature pings already carry their live 60–144 Hz actor world coordinates).
pub fn active_pings() -> Vec<ActivePing> {
    let Ok(st) = STATE.try_lock() else {
        return Vec::new();
    };
    st.pings
        .iter()
        .filter_map(|e| {
            let age = e.born.elapsed().as_secs_f32();
            (age <= e.ping.duration_s).then(|| ActivePing { ping: e.ping.clone(), age_s: age })
        })
        .collect()
}

/// Looks up optional `(label, kind)` metadata for a creature ping ID (used by minimap & full map).
pub fn creature_summary(ping_id: u32) -> Option<(String, CreatureKind)> {
    let st = STATE.try_lock().ok()?;
    st.pings
        .iter()
        .find(|e| e.ping.id == ping_id)
        .and_then(|e| e.creature.as_ref().map(|c| (c.label.clone(), c.kind)))
}

fn active_render_pings() -> Vec<RenderPing> {
    let Ok(st) = STATE.try_lock() else {
        return Vec::new();
    };
    st.pings
        .iter()
        .filter_map(|e| {
            let age = e.born.elapsed().as_secs_f32();
            (age <= e.ping.duration_s).then(|| RenderPing {
                active: ActivePing { ping: e.ping.clone(), age_s: age },
                creature: e.creature.clone(),
                bounds: e.bounds,
            })
        })
        .collect()
}

/// Resolves the PDB symbols needed for crosshair world & creature raytracing.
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
            hit_get_actor: sym(SYM_HIT_GET_ACTOR).map(|p| std::mem::transmute(p)),
            dino_class: sym(SYM_DINO_CLASS).map(|p| std::mem::transmute(p)),
            is_a: sym(SYM_IS_A).map(|p| std::mem::transmute(p)),
            name_to_string: sym(SYM_NAME_TO_STRING).map(|p| std::mem::transmute(p)),
            free: sym(SYM_FREE).map(|p| std::mem::transmute(p)),
            get_all_actors: sym(SYM_GET_ALL_ACTORS).map(|p| std::mem::transmute(p)),
        }
    });
    crate::log("pings: crosshair UWorld::LineTraceSingle + live creature target brackets ready");
}

/// Pure platform-independent ping renderer emitting `DrawCmd` primitives into `DrawList`
/// (shared identically between live UE4 `AShooterHUD::DrawHUD` and offline tests).
/// Ground pings render a crisp downward chevron; creature pings render restrained ARK-native
/// target corner brackets + compact downward chevron + species/level/distance (ZERO solid boxes,
/// ZERO `CircleGlow`).
pub fn draw_render_pings_to_list(
    list: &mut DrawList,
    pings: &[RenderPing],
    vp: &[[f32; 4]; 4],
    player_pos: Option<[f32; 3]>,
    cfg: &PingSettings,
) -> Vec<(Ping, f32, f32, String)> {
    let mut drawn = Vec::new();
    let scale = cfg.scale.clamp(0.6, 2.0);
    for rp in pings {
        let p = &rp.active.ping;
        let age = rp.active.age_s;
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
        let accent_hex = rp
            .creature
            .as_ref()
            .map_or(p.color_hex.as_str(), |c| c.kind.accent_hex());
        let fill = parse_hex_color(accent_hex, 0.94 * fade)
            .unwrap_or_else(|| palette::ACCENT_AMBER.with_alpha(0.94 * fade));
        let outline = palette::OUTLINE_DARK.with_alpha(0.85 * fade);
        let text_col = palette::TEXT_PRIMARY.with_alpha(0.96 * fade);
        let dist_col = palette::TEXT_MUTED.with_alpha(0.92 * fade);

        match proj {
            ProjectedPing::OnScreen { x, y } => {
                if let Some(creature) = &rp.creature {
                    let bracket = project_creature_bracket(p.pos, rp.bounds, vp, list.clip_x, list.clip_y)
                        .unwrap_or(CreatureBracket { cx: x, cy: y, half_w: 18.0, half_h: 18.0 });
                    draw_corner_brackets(
                        list,
                        bracket,
                        fill.with_alpha(0.88 * fade),
                        Color::hex(0x00080D, 0.62 * fade),
                    );
                    let bob = (age * 3.8).sin().abs() * 2.5 * scale;
                    let top_y = bracket.cy - bracket.half_h;
                    list.draw_ping_arrow(bracket.cx, top_y - 3.0 - bob, 0.78 * scale, fill, outline);
                    let hdr = format!("{}  {}", creature.label, dist_text);
                    list.draw_styled_text(
                        bracket.cx,
                        top_y - 22.0 * scale - bob,
                        &hdr,
                        TextStyle::UiSemiBold,
                        FontKind::Small,
                        0.82 * scale,
                        text_col,
                        TextAlign::Center,
                        true,
                    );
                    if !p.by.is_empty() {
                        list.draw_styled_text(
                            bracket.cx,
                            bracket.cy + bracket.half_h + 11.0 * scale,
                            &p.by,
                            TextStyle::HudShadowed,
                            FontKind::Small,
                            0.68 * scale,
                            dist_col,
                            TextAlign::Center,
                            true,
                        );
                    }
                    drawn.push((p.clone(), bracket.cx, bracket.cy, dist_text));
                } else {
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
            }
            ProjectedPing::OffScreenEdge { x, y, angle_rad } => {
                if cfg.show_offscreen_edge {
                    list.draw_chevron(x, y, angle_rad, 9.0 * scale, fill, outline);
                    let nudge_x = (list.clip_x * 0.5 - x).signum() * 34.0;
                    let nudge_y = (list.clip_y * 0.5 - y).signum() * 14.0;
                    let lx = (x + nudge_x).clamp(48.0, list.clip_x - 48.0);
                    let ly = (y + nudge_y).clamp(24.0, list.clip_y - 24.0);
                    let edge_lbl = if let Some(creature) = &rp.creature {
                        format!("{}  {}", creature.label, dist_text)
                    } else if p.by.is_empty() {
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

/// Backward-compatible wrapper rendering plain `ActivePing` slices into `DrawList`.
#[allow(dead_code)]
pub fn draw_pings_to_list(
    list: &mut DrawList,
    pings: &[ActivePing],
    vp: &[[f32; 4]; 4],
    player_pos: Option<[f32; 3]>,
    cfg: &PingSettings,
) -> Vec<(Ping, f32, f32, String)> {
    let wrapped: Vec<RenderPing> = pings
        .iter()
        .map(|ap| RenderPing {
            active: ap.clone(),
            creature: None,
            bounds: CreatureBounds::default(),
        })
        .collect();
    draw_render_pings_to_list(list, &wrapped, vp, player_pos, cfg)
}

unsafe fn read_actor_bounds(actor: *const c_void) -> CreatureBounds {
    let mut bounds = CreatureBounds::default();
    if (actor as usize) < 0x10000 {
        return bounds;
    }
    let cap: *const c_void = unsafe { read(actor, ACharacter_CapsuleComponent) };
    if (cap as usize) >= 0x10000 {
        let r: f32 = unsafe { read(cap, UCapsuleComponent_CapsuleRadius) };
        let hh: f32 = unsafe { read(cap, UCapsuleComponent_CapsuleHalfHeight) };
        let scale: [f32; 3] = unsafe { read(cap, USceneComponent_RelativeScale3D) };
        let sx = if scale[0].is_finite() { scale[0].abs().clamp(0.1, 10.0) } else { 1.0 };
        let sz = if scale[2].is_finite() { scale[2].abs().clamp(0.1, 10.0) } else { 1.0 };
        if r.is_finite() && r > 1.0 {
            bounds.radius_uu = (r * sx).clamp(25.0, 600.0);
        }
        if hh.is_finite() && hh > 1.0 {
            bounds.half_height_uu = (hh * sz).clamp(25.0, 600.0);
        }
    }
    bounds
}

/// Game-thread 60–144 Hz creature position & bounds sync: updates EVERY active creature ping
/// straight from the matching live replicated `APrimalDinoCharacter` in `UWorld` (zero work when
/// no creature ping is active, zero cached raw actor pointers across frames).
unsafe fn sync_live_creatures(pc: *mut c_void) {
    let has_creatures = STATE
        .try_lock()
        .is_ok_and(|st| st.pings.iter().any(|e| e.creature.is_some()));
    if !has_creatures || (pc as usize) < 0x10000 {
        return;
    }
    let Some(f) = FNS.get() else { return };
    let (Some(dino_cls_fn), Some(get_all), Some(free_fn)) = (f.dino_class, f.get_all_actors, f.free) else {
        return;
    };
    let world = unsafe { (f.get_world)(pc) };
    if (world as usize) < 0x10000 {
        return;
    }
    let cls = unsafe { dino_cls_fn() };
    if (cls as usize) < 0x10000 {
        return;
    }

    let mut arr = TArray::<*mut c_void>::empty();
    unsafe { get_all(world, cls, &mut arr) };
    if (arr.data as usize) < 0x10000 || arr.num <= 0 || arr.num > 4096 {
        if (arr.data as usize) >= 0x10000 {
            unsafe { free_fn(arr.data.cast()) };
        }
        return;
    }

    struct LiveDino {
        id1: u32,
        id2: u32,
        pos: [f32; 3],
        bounds: CreatureBounds,
        dead: bool,
    }

    let mut dinos = Vec::with_capacity(arr.num as usize);
    for i in 0..arr.num as usize {
        let actor = unsafe { *arr.data.add(i) };
        if (actor as usize) < 0x10000 {
            continue;
        }
        let Some(pos) = actor_location(actor).filter(|p| p.iter().all(|v| v.is_finite())) else {
            continue;
        };
        let id1 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID1) } as u32;
        let id2 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID2) } as u32;
        let dead = (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0;
        let bounds = unsafe { read_actor_bounds(actor) };
        dinos.push(LiveDino { id1, id2, pos, bounds, dead });
    }
    unsafe { free_fn(arr.data.cast()) };

    if let Ok(mut st) = STATE.lock() {
        st.pings.retain_mut(|entry| {
            let Some(tag) = &entry.creature else {
                return true;
            };
            let matched = if tag.dino_id1 != 0 || tag.dino_id2 != 0 {
                dinos.iter().find(|d| d.id1 == tag.dino_id1 && d.id2 == tag.dino_id2)
            } else {
                dinos
                    .iter()
                    .filter(|d| !d.dead)
                    .min_by(|a, b| {
                        let da = (a.pos[0] - entry.ping.pos[0]).powi(2)
                            + (a.pos[1] - entry.ping.pos[1]).powi(2)
                            + (a.pos[2] - entry.ping.pos[2]).powi(2);
                        let db = (b.pos[0] - entry.ping.pos[0]).powi(2)
                            + (b.pos[1] - entry.ping.pos[1]).powi(2)
                            + (b.pos[2] - entry.ping.pos[2]).powi(2);
                        da.total_cmp(&db)
                    })
                    .filter(|d| {
                        let d2 = (d.pos[0] - entry.ping.pos[0]).powi(2)
                            + (d.pos[1] - entry.ping.pos[1]).powi(2)
                            + (d.pos[2] - entry.ping.pos[2]).powi(2);
                        d2 <= 650.0 * 650.0
                    })
            };
            if let Some(d) = matched {
                if d.dead {
                    return false;
                }
                apply_live_creature_position(&mut entry.ping, Some(d.pos));
                entry.bounds = d.bounds;
            }
            true
        });
    }
}

/// Renders all active world & creature pings cleanly onto the active HUD canvas.
///
/// # Safety
/// Called on the Game Thread from `crate::hud::draw_hud_hook`.
pub unsafe fn draw_on_hud(ctx: &CanvasCtx) {
    let cfg = settings::snapshot().ping;
    if !cfg.enabled {
        return;
    }
    let pc: *mut c_void = unsafe { read(ctx.hud, AHUD_PlayerOwner) };
    if (pc as usize) < 0x10000 {
        return;
    }
    unsafe { sync_live_creatures(pc) };
    let pings = active_render_pings();
    if pings.is_empty() {
        return;
    }
    let Some(vp) = ctx.view_projection_matrix() else {
        return;
    };
    let me = player_location(pc);
    let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
    let drawn = draw_render_pings_to_list(&mut list, &pings, &vp, me, &cfg);
    ctx.submit_draw_list(&list);

    for (p, x, y, dist_text) in &drawn {
        record_drawn_if_new(p, *x, *y, dist_text);
    }

    if drawn.is_empty() {
        let newest = pings.last().map(|ap| ap.active.ping.id).unwrap_or(0);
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
            let Some(dp) = decode_full(arg) else {
                crate::log(&format!("pings: unreadable ping '{arg}'"));
                return;
            };
            // In-place update for server creature position refreshes (keeps original expiry timer!).
            if let Some(existing) = st.pings.iter_mut().find(|e| e.ping.id == dp.ping.id) {
                existing.ping.pos = dp.ping.pos;
                existing.ping.color_hex = dp.ping.color_hex;
                existing.ping.duration_s = dp.ping.duration_s;
                if dp.creature.is_some() {
                    existing.creature = dp.creature;
                }
                return;
            }
            crate::diag::event("ping", &dp.ping.by, "");
            if let Ok(mut s) = BENCH_SENT_AT.lock() {
                *s = None;
            }
            HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
            if let Ok(mut rx) = PING_RECEIVED_AT.lock() {
                *rx = Some((dp.ping.id, Instant::now()));
            }
            st.pings.push(LivePingEntry {
                ping: dp.ping,
                creature: dp.creature,
                bounds: CreatureBounds::default(),
                born: Instant::now(),
            });
        }
        "unping" => {
            if let Ok(id) = arg.trim().parse::<u32>() {
                st.pings.retain(|e| e.ping.id != id);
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

struct TracedCreature {
    dino_id1: u32,
    dino_id2: u32,
    kind: CreatureKind,
    level: u32,
    display: String,
    center: [f32; 3],
}

unsafe fn read_safe_fstring(base: *const c_void, off: usize) -> String {
    let fs = unsafe { &*((base as *const u8).add(off) as *const FString) };
    if (fs.data as usize) >= 0x10000 && fs.num > 1 && fs.num <= 128 && fs.max >= fs.num && fs.max <= 512 {
        read_fstring(fs)
    } else {
        String::new()
    }
}

unsafe fn read_fname(f: &TraceFns, fname: *const u8) -> String {
    let (Some(to_str), Some(free_fn)) = (f.name_to_string, f.free) else {
        return String::new();
    };
    let mut out = FString::empty();
    unsafe { to_str(fname, &mut out) };
    let s = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { free_fn(out.data.cast()) };
    }
    s
}

unsafe fn inspect_hit_creature(f: &TraceFns, hit_buf: *const u8, fallback_pos: [f32; 3]) -> Option<TracedCreature> {
    let (Some(dino_cls_fn), Some(is_a)) = (f.dino_class, f.is_a) else {
        return None;
    };
    let actor = if let Some(get_actor) = f.hit_get_actor {
        unsafe { get_actor(hit_buf) }
    } else if let Some(wg) = f.weak_get {
        unsafe { wg(hit_buf.add(HIT_ACTOR_WEAK_OFF).cast()) }
    } else {
        std::ptr::null_mut()
    };
    if (actor as usize) < 0x10000 {
        return None;
    }
    let dino_cls = unsafe { dino_cls_fn() };
    if (dino_cls as usize) < 0x10000 || !unsafe { is_a(actor, dino_cls) } {
        return None;
    }
    // Never lock onto an already-dead corpse.
    if (unsafe { read::<u8>(actor, APRIMAL_CHAR_B_IS_DEAD_OFF) } & APRIMAL_CHAR_B_IS_DEAD_MASK) != 0 {
        return None;
    }
    let dino_id1 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID1) } as u32;
    let dino_id2 = unsafe { read::<i32>(actor, APrimalDinoCharacter_DinoID2) } as u32;
    let team: i32 = unsafe { read(actor, AActor_TargetingTeam) };
    let desc = unsafe { read_safe_fstring(actor, APrimalCharacter_DescriptiveName) };
    let tamed_name = if team >= WILD_TEAM_MAX {
        unsafe { read_safe_fstring(actor, APrimalDinoCharacter_TamedName) }
    } else {
        String::new()
    };
    let name_tag = unsafe { read_fname(f, (actor as *const u8).add(APrimalDinoCharacter_DinoNameTag)) };
    let class_ptr: *const u8 = unsafe { read(actor, 0x10) };
    let class_name = if (class_ptr as usize) >= 0x10000 {
        unsafe { read_fname(f, class_ptr.add(0x18)) }
    } else {
        String::new()
    };
    let kind = classify_creature_kind(team, &desc, &class_name);
    let display = format_creature_display(&tamed_name, &desc, &name_tag, &class_name);

    let status: *const c_void = unsafe { read(actor, APrimalDinoCharacter_MyCharacterStatusComponent) };
    let level = if (status as usize) >= 0x10000 {
        let base = unsafe { read::<i32>(status, UPrimalCharacterStatusComponent_BaseCharacterLevel) }.max(0) as u32;
        let extra = unsafe { read::<u16>(status, UPrimalCharacterStatusComponent_ExtraCharacterLevel) } as u32;
        base.saturating_add(extra)
    } else {
        0
    };
    let center = actor_location(actor)
        .filter(|p| p.iter().all(|v| v.is_finite()))
        .unwrap_or(fallback_pos);

    Some(TracedCreature { dino_id1, dino_id2, kind, level, display, center })
}

/// Runs `GetPlayerViewPoint` + `UWorld::LineTraceSingle` (`ECC_Visibility`) ignoring both the
/// survivor pawn and any mounted dino/flyer pawn, returning hit point + optional live creature.
unsafe fn trace_crosshair(f: &TraceFns, pc: *mut c_void) -> (Option<[f32; 3]>, Option<TracedCreature>) {
    let world = unsafe { (f.get_world)(pc) };
    if (world as usize) < 0x10000 {
        return (None, None);
    }
    let mut view_loc = [0f32; 3];
    let mut view_rot = [0f32; 3];
    unsafe { (f.get_view_point)(pc, &mut view_loc, &mut view_rot) };
    if !view_loc.iter().all(|v| v.is_finite()) || !view_rot.iter().all(|v| v.is_finite()) {
        return (None, None);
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
        let valid_pt = pt.iter().all(|v| v.is_finite()).then_some(pt);
        let creature = valid_pt.and_then(|p| unsafe { inspect_hit_creature(f, hit.0.as_ptr(), p) });
        (valid_pt, creature)
    } else {
        (None, None)
    }
}

/// Game thread, every tick while joined to a server speaking our `arkmods` channel.
pub fn tick(pc: *mut c_void, send: impl Fn(&str)) {
    let Some(f) = FNS.get() else { return };
    let cfg = settings::snapshot().ping;

    // Drain any pings clicked inside our interactive full map first.
    let map_pings = {
        let mut st = STATE.lock().unwrap();
        st.pings.retain(|e| e.born.elapsed().as_secs_f32() <= e.ping.duration_s + 1.0);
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

    let (hit, creature) = unsafe { trace_crosshair(f, pc) };
    if let Some(c) = creature {
        crate::log(&format!(
            "pings: creature ping Lv {} {} ({}) id={}:{} at {:.0} {:.0} {:.0}",
            c.level,
            c.display,
            c.kind.wire(),
            c.dino_id1,
            c.dino_id2,
            c.center[0],
            c.center[1],
            c.center[2],
        ));
        if bench_req {
            if let Ok(mut sent) = BENCH_SENT_AT.lock() {
                *sent = Some(Instant::now());
            }
        }
        send(&encode_creature_send_cmd(
            c.center,
            c.kind.accent_hex(),
            cfg.duration_s,
            c.dino_id1,
            c.dino_id2,
            c.kind,
            c.level,
            &c.display,
        ));
        return;
    }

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

    #[test]
    fn creature_ping_wire_codec_species_clean_and_live_follow_override() {
        // Backward-compatible plain ground ping still decodes with `creature: None`.
        let ground = decode_full("5|100|200|300|Jon|ffb020|20|76561198000000001|default").unwrap();
        assert_eq!(ground.ping.id, 5);
        assert!(ground.creature.is_none());

        // Creature ping decodes DinoID1/DinoID2, label, and kind cleanly.
        let wild_wire = "12|8400|-2100|310|Jon|d9a441|25|76561198000000001|creature|dino=111222:333444|Lv 145 Rex|wild";
        let decoded = decode_full(wild_wire).unwrap();
        assert_eq!(decoded.ping.id, 12);
        assert_eq!(decoded.ping.pos, [8400.0, -2100.0, 310.0]);
        assert_eq!(
            decoded.creature,
            Some(CreatureTag {
                dino_id1: 111222,
                dino_id2: 333444,
                label: "Lv 145 Rex".into(),
                kind: CreatureKind::Wild,
            })
        );

        // Client -> server command encoding preserves spaces and strips unsafe delimiters.
        let cmd = encode_creature_send_cmd(
            [8400.4, -2100.6, 310.0],
            CreatureKind::Alpha.accent_hex(),
            25,
            111222,
            333444,
            CreatureKind::Alpha,
            150,
            "Alpha: Rex|\"bad",
        );
        assert_eq!(cmd, "ping 8400 -2101 310 dc7363 25 dino=111222:333444:alpha:150:Alpha  Rexbad");

        // Species cleanup & classification.
        assert_eq!(clean_species_name("Rex_Character_BP_C"), "Rex");
        assert_eq!(clean_species_name("MegaRaptor_Character_BP_C"), "Alpha Raptor");
        assert_eq!(clean_species_name("Direbear_Character_BP_C"), "Direbear");
        assert_eq!(classify_creature_kind(0, "Rex", "Rex_Character_BP_C"), CreatureKind::Wild);
        assert_eq!(classify_creature_kind(50_001, "Rex", "Rex_Character_BP_C"), CreatureKind::Tamed);
        assert_eq!(classify_creature_kind(0, "Alpha Raptor", "MegaRaptor_Character_BP_C"), CreatureKind::Alpha);
        assert_eq!(format_creature_display("Fluffy", "Rex", "Rex", "Rex_Character_BP_C"), "Fluffy (Rex)");
        assert_eq!(format_creature_display("", "Pteranodon", "Ptero", "Ptero_Character_BP_C"), "Pteranodon");

        // Live actor position follow override moves ping cleanly and rejects NaN.
        let mut live_ping = decoded.ping.clone();
        assert!(apply_live_creature_position(&mut live_ping, Some([9100.0, -1800.0, 420.0])));
        assert_eq!(live_ping.pos, [9100.0, -1800.0, 420.0]);
        assert!(!apply_live_creature_position(&mut live_ping, Some([f32::NAN, 0.0, 0.0])));
        assert_eq!(live_ping.pos, [9100.0, -1800.0, 420.0]);
    }

    #[test]
    fn creature_corner_brackets_clamp_bounds_and_emit_zero_solid_boxes_or_circle_glow() {
        use crate::hud::ark_ui::ArkUiTex;
        use crate::hud::draw_cmd::{DrawCmd, DrawList};

        // Pinhole VP: +X forward, +Y right, +Z up (same convention as UE4 / beacons::tests::mock_vp).
        let f = 1.0f32;
        let fy = 16.0 / 9.0;
        let vp = [
            [0.0, 0.0, 0.0, 1.0],
            [f, 0.0, 0.0, 0.0],
            [0.0, fy, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];

        // Very close giant dino -> clamped strictly to <= BRACKET_MAX_PX (140 px).
        let huge = project_creature_bracket(
            [150.0, 0.0, 0.0],
            CreatureBounds { radius_uu: 400.0, half_height_uu: 500.0 },
            &vp,
            1920.0,
            1080.0,
        )
        .unwrap();
        assert!(huge.half_w * 2.0 <= BRACKET_MAX_PX + 1e-3);
        assert!(huge.half_h * 2.0 <= BRACKET_MAX_PX + 1e-3);
        assert!(huge.half_w * 2.0 >= BRACKET_MIN_PX - 1e-3);
        assert!(huge.half_h * 2.0 >= BRACKET_MIN_PX - 1e-3);

        // Very far tiny dino -> clamped strictly to >= BRACKET_MIN_PX (22 px).
        let tiny = project_creature_bracket(
            [80_000.0, 0.0, 0.0],
            CreatureBounds { radius_uu: 30.0, half_height_uu: 30.0 },
            &vp,
            1920.0,
            1080.0,
        )
        .unwrap();
        assert!((tiny.half_w * 2.0 - BRACKET_MIN_PX).abs() < 1e-3);
        assert!((tiny.half_h * 2.0 - BRACKET_MIN_PX).abs() < 1e-3);

        // Rendering a creature ping emits crisp corner bracket lines + chevron + label,
        // and ZERO solid Rect boxes and ZERO CircleGlow textures!
        let rp = RenderPing {
            active: ActivePing {
                ping: Ping {
                    id: 42,
                    pos: [8000.0, 200.0, 100.0],
                    by: "Jon".into(),
                    color_hex: "D9A441".into(),
                    duration_s: 25.0,
                },
                age_s: 1.0,
            },
            creature: Some(CreatureTag {
                dino_id1: 10,
                dino_id2: 20,
                label: "Lv 145 Rex".into(),
                kind: CreatureKind::Wild,
            }),
            bounds: CreatureBounds { radius_uu: 180.0, half_height_uu: 220.0 },
        };
        let mut list = DrawList::new(1920.0, 1080.0);
        let cfg = crate::map::settings::PingSettings::default();
        let drawn = draw_render_pings_to_list(&mut list, &[rp], &vp, Some([0.0, 0.0, 0.0]), &cfg);
        assert_eq!(drawn.len(), 1);
        let line_count = list.cmds.iter().filter(|c| matches!(c, DrawCmd::Line { .. })).count();
        assert_eq!(line_count, 16, "4 corner brackets = 8 shadow lines + 8 crisp accent lines");
        assert!(
            list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text.contains("Lv 145 Rex"))),
            "creature label must be drawn"
        );
        for cmd in &list.cmds {
            assert!(!matches!(cmd, DrawCmd::Rect { .. }), "creature highlight must NEVER draw solid Rect boxes");
            if let DrawCmd::TexturedQuad { tex, .. } | DrawCmd::NineSlice { tex, .. } | DrawCmd::Triangle { tex, .. } = cmd {
                assert_ne!(tex.ark_tex(), Some(ArkUiTex::CircleGlow), "CircleGlow must NEVER be emitted");
            }
        }
    }
}
