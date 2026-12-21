//! Crisp non-neon modal & context-menu state machines and `DrawList` renderers:
//! 4-click Skull Suicide confirmation, clickable Bed Wake-Up modal (+ `CachedSpawnPointInfos`
//! fallback), and right-click live-player context menu.

use crate::game::field::*;
use crate::hud::ark_ui::{
    ArkBtnState, ArkUiTex, draw_ark_box, draw_ark_button, draw_ark_divider, draw_ark_header_centered,
    draw_ark_panel, draw_ark_tooltip_frame, tex_ref,
};
use crate::hud::canvas::{Color, FontKind, palette};
use crate::hud::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::hud::esp::LivePlayerEntry;
use crate::map::coords::GpsConfig;
use crate::ue::{FString, TArray, read, read_fstring};
use core::ffi::c_void;

// ---------------------------------------------------------------------------
// 1. 4-Click Skull Suicide Modal (`"Are you sure you want to fucking die?"`)
// ---------------------------------------------------------------------------

pub const SUICIDE_HEADLINE: &str = "Are you sure you want to fucking die?";
pub const SUICIDE_SUBTITLE: &str = "You will drop your inventory at your current location.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuicideModalState {
    pub open: bool,
    pub clicks_left: u8,
}

impl Default for SuicideModalState {
    fn default() -> Self {
        Self { open: false, clicks_left: 4 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuicideOutcome {
    StillConfirming(u8),
    TriggerSuicide,
}

impl SuicideModalState {
    pub fn open_fresh(&mut self) {
        self.open = true;
        self.clicks_left = 4;
    }

    pub fn cancel(&mut self) {
        self.open = false;
        self.clicks_left = 4;
    }

    pub fn confirm_label(&self) -> String {
        format!("Yeah ({})", self.clicks_left.max(1))
    }

    /// Advances the 4-click confirmation (`4 -> 3 -> 2 -> 1 -> TriggerSuicide`).
    pub fn click_confirm(&mut self) -> SuicideOutcome {
        if !self.open {
            return SuicideOutcome::StillConfirming(4);
        }
        if self.clicks_left > 1 {
            self.clicks_left -= 1;
            SuicideOutcome::StillConfirming(self.clicks_left)
        } else {
            self.open = false;
            self.clicks_left = 4;
            SuicideOutcome::TriggerSuicide
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ModalRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ModalRect {
    pub fn contains(&self, mx: f32, my: f32) -> bool {
        mx >= self.x && mx <= self.x + self.w && my >= self.y && my <= self.y + self.h
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SuicideModalHit {
    pub panel: ModalRect,
    pub cancel_btn: ModalRect,
    pub confirm_btn: ModalRect,
}

pub fn draw_suicide_modal(
    list: &mut DrawList,
    state: &SuicideModalState,
    cursor: [f32; 2],
) -> Option<SuicideModalHit> {
    if !state.open {
        return None;
    }
    // Authentic `ConfirmationDialogGeneric` scrim
    list.fill_rect(0.0, 0.0, list.clip_x, list.clip_y, Color::hex(0x00080D, 0.52));

    let w = 456.0;
    let h = 210.0;
    let x = ((list.clip_x - w) * 0.5).floor();
    let y = ((list.clip_y - h) * 0.5).floor();

    // Real ARK translucent cyan-teal glass frame (`Big_Background` + `BorderBg` + `PanelBorderHighlight`)
    draw_ark_panel(list, x, y, w, h, 0.92, true);

    // Centered uppercase `GoBoldRegular30` dialog header over `PanelTabTextGlow` + `SplittingLine`
    draw_ark_header_centered(list, x + w * 0.5, y + 25.0, "CONFIRM SUICIDE", 0.95);
    draw_ark_divider(list, x + 22.0, y + 46.0, w - 44.0);

    // Real ARK `SkullIcon` emblem + prompt copy
    list.draw_ui_icon(x + 24.0, y + 62.0, 42.0, 42.0, palette::DEATH_SKULL, ArkUiTex::SkullIcon);
    list.draw_styled_text(
        x + 78.0,
        y + 71.0,
        SUICIDE_HEADLINE,
        TextStyle::UiSemiBold,
        FontKind::Normal,
        0.90,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        x + 78.0,
        y + 94.0,
        SUICIDE_SUBTITLE,
        TextStyle::HudShadowed,
        FontKind::Small,
        0.78,
        palette::ARK_MUTED_TEXT,
        TextAlign::Left,
        true,
    );

    // 4 ARK confirmation pip segments (`BaseBorderNormal` boxes)
    let remaining = state.clicks_left.clamp(1, 4);
    let clicked = 4 - remaining;
    for i in 0..4u8 {
        let sx = x + 78.0 + i as f32 * 26.0;
        let sy = y + 114.0;
        draw_ark_box(list, sx, sy, 20.0, 8.0, i < clicked);
        if i < clicked {
            list.fill_rect(sx + 2.0, sy + 2.0, 16.0, 4.0, palette::ARK_DANGER_HOVER_RIM);
        } else {
            list.fill_rect(sx + 2.0, sy + 2.0, 16.0, 4.0, palette::ARK_RIM.with_alpha(0.35));
        }
    }

    draw_ark_divider(list, x + 22.0, y + h - 56.0, w - 44.0);

    // Bottom centered ARK buttons: `CANCEL` (`StatsButtonNormal`) and `YEAH (4..1)` (`StatsButton*_Danger`)
    let btn_y = y + h - 44.0;
    let btn_h = 30.0;
    let cancel_btn = ModalRect { x: x + w * 0.5 - 126.0, y: btn_y, w: 112.0, h: btn_h };
    let confirm_btn = ModalRect { x: x + w * 0.5 + 14.0, y: btn_y, w: 124.0, h: btn_h };

    let cancel_st = if cancel_btn.contains(cursor[0], cursor[1]) {
        ArkBtnState::Hover
    } else {
        ArkBtnState::Normal
    };
    draw_ark_button(list, cancel_btn.x, cancel_btn.y, cancel_btn.w, cancel_btn.h, "CANCEL", cancel_st, false, 0.82);

    let confirm_st = if confirm_btn.contains(cursor[0], cursor[1]) {
        ArkBtnState::Hover
    } else {
        ArkBtnState::Normal
    };
    let confirm_lbl = state.confirm_label().to_ascii_uppercase();
    draw_ark_button(
        list,
        confirm_btn.x,
        confirm_btn.y,
        confirm_btn.w,
        confirm_btn.h,
        &confirm_lbl,
        confirm_st,
        true,
        0.82,
    );

    Some(SuicideModalHit {
        panel: ModalRect { x, y, w, h },
        cancel_btn,
        confirm_btn,
    })
}

// ---------------------------------------------------------------------------
// 2. Clickable Beds + `"Wake up at <Bed Name>?"` Modal
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct MapBedPin {
    pub bed_id: i32,
    pub name: String,
    pub world: [f32; 3],
    pub cooldown_s: f32,
    pub is_sleeping_bag: bool,
    pub allowed: bool,
}

impl MapBedPin {
    pub fn is_ready(&self) -> bool {
        self.allowed && self.cooldown_s <= 0.5
    }

    pub fn cooldown_label(&self) -> String {
        if !self.allowed {
            return "Unavailable".into();
        }
        if self.cooldown_s <= 0.5 {
            return "Ready".into();
        }
        let secs = self.cooldown_s.ceil() as u32;
        let m = secs / 60;
        let s = secs % 60;
        if m > 0 {
            format!("Cooldown {m}m {s:02}s")
        } else {
            format!("Cooldown {s}s")
        }
    }
}

/// Parses an optional leading `<seq>/<total> ` chunk prefix (e.g. `"1/1 "` or `"2/3 "`).
fn parse_beds_chunk_header(raw: &str) -> (usize, usize, &str) {
    let trimmed = raw.trim_start();
    let stripped = trimmed
        .strip_prefix("mapbeds ")
        .or_else(|| trimmed.strip_prefix("beds "))
        .unwrap_or(trimmed)
        .trim_start();
    if let Some((head, rest)) = stripped.split_once(char::is_whitespace) {
        if let Some((seq_s, tot_s)) = head.split_once('/') {
            if let (Ok(seq), Ok(tot)) = (seq_s.parse::<usize>(), tot_s.parse::<usize>()) {
                if seq >= 1 && tot >= seq && tot <= 64 {
                    return (seq, tot, rest.trim());
                }
            }
        }
    } else if let Some((seq_s, tot_s)) = stripped.split_once('/') {
        if let (Ok(seq), Ok(tot)) = (seq_s.parse::<usize>(), tot_s.parse::<usize>()) {
            if seq >= 1 && tot >= seq && tot <= 64 {
                return (seq, tot, "");
            }
        }
    }
    (1, 1, stripped.trim())
}

/// Decodes `mapbeds` / `beds` from `livemods`, stripping any `<seq>/<total> ` chunk prefix so
/// Bed #1 is NEVER dropped: accepts both `id|x|y|z|cooldown_s|is_bag|name;...` and
/// `id|name|x|y|z|cooldown_s|is_bag;...`.
pub fn decode_beds_msg(arg: &str) -> Vec<MapBedPin> {
    let (_, _, body) = parse_beds_chunk_header(arg);
    let mut out = Vec::new();
    for entry in body.split(';') {
        let e = entry.trim();
        if e.is_empty() {
            continue;
        }
        let c: Vec<&str> = e.split('|').collect();
        if c.len() < 7 {
            continue;
        }
        let Ok(bed_id) = c[0].trim().parse::<i32>() else {
            continue;
        };
        // Detect whether c[1] is numeric X coordinate or bed name.
        let c1_is_num = c[1].trim().parse::<f32>().is_ok()
            && c[2].trim().parse::<f32>().is_ok()
            && c[3].trim().parse::<f32>().is_ok();
        let (x, y, z, cooldown_s, is_bag, name) = if c1_is_num {
            let (Ok(x), Ok(y), Ok(z)) = (
                c[1].trim().parse::<f32>(),
                c[2].trim().parse::<f32>(),
                c[3].trim().parse::<f32>(),
            ) else {
                continue;
            };
            let cd = c[4].trim().parse::<f32>().unwrap_or(0.0).max(0.0);
            let bag = c[5].trim() == "1" || c[5].trim().eq_ignore_ascii_case("true");
            let nm = c[6].trim().to_string();
            (x, y, z, cd, bag, nm)
        } else {
            let nm = c[1].trim().to_string();
            let (Ok(x), Ok(y), Ok(z)) = (
                c[2].trim().parse::<f32>(),
                c[3].trim().parse::<f32>(),
                c[4].trim().parse::<f32>(),
            ) else {
                continue;
            };
            let cd = c[5].trim().parse::<f32>().unwrap_or(0.0).max(0.0);
            let bag = c[6].trim() == "1" || c[6].trim().eq_ignore_ascii_case("true");
            (x, y, z, cd, bag, nm)
        };
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            continue;
        }
        out.push(MapBedPin {
            bed_id,
            name: if name.is_empty() { format!("Bed #{bed_id}") } else { name },
            world: [x, y, z],
            cooldown_s,
            is_sleeping_bag: is_bag,
            allowed: true,
        });
    }
    out
}

/// Stateful multi-chunk reassembler for `mapbeds <seq>/<total> <entries>` so multi-chunk bed lists
/// commit atomically without dropping Bed #1 or overwriting prior chunks.
#[derive(Clone, Debug, Default)]
pub struct MapBedsAssembler {
    expected_total: usize,
    received: Vec<bool>,
    chunks: Vec<Vec<MapBedPin>>,
}

impl MapBedsAssembler {
    pub fn reset(&mut self) {
        self.expected_total = 0;
        self.received.clear();
        self.chunks.clear();
    }

    pub fn push(&mut self, arg: &str) -> Option<Vec<MapBedPin>> {
        let (seq, total, _) = parse_beds_chunk_header(arg);
        let pins = decode_beds_msg(arg);
        if total <= 1 {
            self.reset();
            return Some(pins);
        }
        if seq == 0 || seq > total || total > 64 {
            return None;
        }
        if seq == 1 || total != self.expected_total {
            self.expected_total = total;
            self.received = vec![false; total];
            self.chunks = vec![Vec::new(); total];
        }
        let idx = seq - 1;
        self.chunks[idx] = pins;
        self.received[idx] = true;
        if self.received.iter().all(|&ok| ok) {
            let mut merged = Vec::new();
            for mut part in self.chunks.drain(..) {
                merged.append(&mut part);
            }
            self.reset();
            Some(merged)
        } else {
            None
        }
    }
}

/// Exact 72-byte `FSpawnPointInfo` layout verified in `ShooterGame.pdb` (Section 4.1).
const FSPAWN_POINT_INFO_SIZE: usize = 72;
const FSP_OFF_ID: usize = 0x00;
const FSP_OFF_NAME: usize = 0x08;
const FSP_OFF_LOC: usize = 0x28;
const FSP_OFF_NEXT_USE: usize = 0x38;
const FSP_OFF_ALLOWED: usize = 0x40;

/// Client-side fallback reader for `AShooterPlayerState::CachedSpawnPointInfos` (`+0x0c90`)
/// so beds show even before `livemods` pushes `mapbeds` or on non-`livemods` servers.
///
/// # Safety
/// Must be called on the Game Thread with valid `AShooterPlayerController*` and `network_time`.
pub unsafe fn read_cached_spawn_points(pc: *mut c_void, network_time: f64) -> Vec<MapBedPin> {
    let mut out = Vec::new();
    if (pc as usize) < 0x10000 {
        return out;
    }
    let ps: *const c_void = unsafe { read(pc, AController_PlayerState) };
    if (ps as usize) < 0x10000 {
        return out;
    }
    let arr = unsafe {
        &*((ps as *const u8).add(AShooterPlayerState_CachedSpawnPointInfos) as *const TArray<u8>)
    };
    if (arr.data as usize) < 0x10000 || arr.num <= 0 || arr.num > 512 {
        return out;
    }
    for i in 0..arr.num as usize {
        let base = unsafe { arr.data.add(i * FSPAWN_POINT_INFO_SIZE) } as *const c_void;
        let bed_id: i32 = unsafe { read(base, FSP_OFF_ID) };
        if bed_id == 0 {
            continue;
        }
        let world: [f32; 3] = unsafe { read(base, FSP_OFF_LOC) };
        if !world.iter().all(|v| v.is_finite()) {
            continue;
        }
        let next_use: f64 = unsafe { read(base, FSP_OFF_NEXT_USE) };
        let allowed_u8: u8 = unsafe { read(base, FSP_OFF_ALLOWED) };
        let name = read_fstring(unsafe { (base as *const u8).add(FSP_OFF_NAME) as *const FString });
        let cooldown_s = if next_use.is_finite() && network_time.is_finite() && next_use > network_time {
            (next_use - network_time) as f32
        } else {
            0.0
        };
        out.push(MapBedPin {
            bed_id,
            name: if name.is_empty() { format!("Bed #{bed_id}") } else { name },
            world,
            cooldown_s,
            is_sleeping_bag: false,
            allowed: allowed_u8 != 0,
        });
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BedWakeModalState {
    pub target: Option<MapBedPin>,
}

impl BedWakeModalState {
    pub fn open_for(&mut self, bed: MapBedPin) {
        self.target = Some(bed);
    }

    pub fn close(&mut self) {
        self.target = None;
    }

    pub fn is_open(&self) -> bool {
        self.target.is_some()
    }

    /// Attempts confirmation; returns `Some("bedwake <bed_id>")` only when bed is ready.
    pub fn confirm(&mut self) -> Option<String> {
        let bed = self.target.as_ref()?;
        if !bed.is_ready() {
            return None;
        }
        let id = bed.bed_id;
        self.target = None;
        Some(format!("bedwake {id}"))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BedWakeModalHit {
    pub panel: ModalRect,
    pub cancel_btn: ModalRect,
    pub confirm_btn: ModalRect,
}

#[allow(dead_code)]
pub fn draw_bed_wake_modal(
    list: &mut DrawList,
    state: &BedWakeModalState,
    gps: GpsConfig,
    cursor: [f32; 2],
) -> Option<BedWakeModalHit> {
    draw_bed_wake_modal_with_mode(list, state, gps, cursor, false)
}

pub fn draw_bed_wake_modal_with_mode(
    list: &mut DrawList,
    state: &BedWakeModalState,
    gps: GpsConfig,
    cursor: [f32; 2],
    teleport_mode: bool,
) -> Option<BedWakeModalHit> {
    let bed = state.target.as_ref()?;

    list.fill_rect(0.0, 0.0, list.clip_x, list.clip_y, Color::hex(0x00080D, 0.48));

    let w = 432.0;
    let h = 204.0;
    let x = ((list.clip_x - w) * 0.5).floor();
    let y = ((list.clip_y - h) * 0.5).floor();

    draw_ark_panel(list, x, y, w, h, 0.92, true);
    draw_ark_header_centered(
        list,
        x + w * 0.5,
        y + 25.0,
        if teleport_mode { "TELEPORT TO BED" } else { "FAST TRAVEL" },
        0.95,
    );
    draw_ark_divider(list, x + 22.0, y + 46.0, w - 44.0);

    let title = if teleport_mode {
        format!("Teleport to {}?", bed.name)
    } else {
        format!("Wake up at {}?", bed.name)
    };
    let (lat, lon) = gps.world_to_lat_lon(bed.world[0], bed.world[1]);
    let kind_lbl = if bed.is_sleeping_bag { "Sleeping Bag (single use)" } else { "Bed" };
    let status = bed.cooldown_label();
    let ready = bed.is_ready();

    // Real ARK bed icon (`IconBedSelected` when ready, `IconBedUnavailable` when on cooldown)
    let bed_tex = if ready { ArkUiTex::IconBedSelected } else { ArkUiTex::IconBedUnavailable };
    list.draw_ui_icon(x + 24.0, y + 62.0, 42.0, 42.0, Color::rgba(1.0, 1.0, 1.0, 1.0), bed_tex);
    list.draw_styled_text(
        x + 78.0,
        y + 70.0,
        &title,
        TextStyle::UiSemiBold,
        FontKind::Normal,
        0.92,
        palette::ARK_UI_TEXT,
        TextAlign::Left,
        true,
    );
    list.draw_styled_text(
        x + 78.0,
        y + 92.0,
        &format!("{kind_lbl}  •  {lat:04.1}, {lon:04.1}"),
        TextStyle::HudShadowed,
        FontKind::Small,
        0.78,
        palette::ARK_MUTED_TEXT,
        TextAlign::Left,
        true,
    );
    let status_col = if ready { palette::ARK_STATUS_GOOD } else { palette::DANGER };
    list.draw_styled_text(
        x + 78.0,
        y + 114.0,
        &status,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.82,
        status_col,
        TextAlign::Left,
        true,
    );

    draw_ark_divider(list, x + 22.0, y + h - 56.0, w - 44.0);

    let btn_y = y + h - 44.0;
    let btn_h = 30.0;
    let cancel_btn = ModalRect { x: x + w * 0.5 - 122.0, y: btn_y, w: 108.0, h: btn_h };
    let confirm_btn = ModalRect { x: x + w * 0.5 + 14.0, y: btn_y, w: 122.0, h: btn_h };

    let cancel_st = if cancel_btn.contains(cursor[0], cursor[1]) {
        ArkBtnState::Hover
    } else {
        ArkBtnState::Normal
    };
    draw_ark_button(list, cancel_btn.x, cancel_btn.y, cancel_btn.w, cancel_btn.h, "CANCEL", cancel_st, false, 0.82);

    let confirm_st = if !ready {
        ArkBtnState::Disabled
    } else if confirm_btn.contains(cursor[0], cursor[1]) {
        ArkBtnState::Hover
    } else {
        ArkBtnState::Normal
    };
    draw_ark_button(
        list,
        confirm_btn.x,
        confirm_btn.y,
        confirm_btn.w,
        confirm_btn.h,
        if !ready {
            "ON COOLDOWN"
        } else if teleport_mode {
            "TELEPORT TO BED"
        } else {
            "WAKE UP"
        },
        confirm_st,
        false,
        0.76,
    );

    Some(BedWakeModalHit {
        panel: ModalRect { x, y, w, h },
        cancel_btn,
        confirm_btn,
    })
}

// ---------------------------------------------------------------------------
// 3. Right-Click Player Context Menu
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerMenuAction {
    InspectLoadout,
    SetWaypoint,
    TrackGuidingArrow,
    ToggleFollow,
    AdminTeleport,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayerContextMenu {
    pub open: bool,
    pub anchor: [f32; 2],
    pub target: Option<LivePlayerEntry>,
}

impl Default for PlayerContextMenu {
    fn default() -> Self {
        Self { open: false, anchor: [0.0, 0.0], target: None }
    }
}

impl PlayerContextMenu {
    pub fn open_at(&mut self, x: f32, y: f32, player: LivePlayerEntry) {
        self.open = true;
        self.anchor = [x, y];
        self.target = Some(player);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.target = None;
    }

    pub fn items(&self, is_admin: bool, is_following: bool) -> Vec<(PlayerMenuAction, &'static str)> {
        let mut items = vec![
            (PlayerMenuAction::InspectLoadout, "Inspect Loadout"),
            (PlayerMenuAction::SetWaypoint, "Set Waypoint"),
            (PlayerMenuAction::TrackGuidingArrow, "Track / Guiding Arrow"),
            (
                PlayerMenuAction::ToggleFollow,
                if is_following { "Stop Following" } else { "Follow on Map" },
            ),
        ];
        if is_admin {
            items.push((PlayerMenuAction::AdminTeleport, "Teleport (Admin)"));
        }
        items
    }
}

#[derive(Clone, Debug)]
pub struct PlayerContextMenuHit {
    pub rows: Vec<(ModalRect, PlayerMenuAction)>,
}

pub fn draw_player_context_menu(
    list: &mut DrawList,
    menu: &PlayerContextMenu,
    is_admin: bool,
    is_following: bool,
    cursor: [f32; 2],
) -> Option<PlayerContextMenuHit> {
    if !menu.open {
        return None;
    }
    let player = menu.target.as_ref()?;
    let items = menu.items(is_admin, is_following);
    let w = 212.0;
    let header_h = 30.0;
    let row_h = 26.0;
    let h = header_h + items.len() as f32 * row_h + 10.0;
    let x = menu.anchor[0].clamp(8.0, (list.clip_x - w - 8.0).max(8.0));
    let y = menu.anchor[1].clamp(8.0, (list.clip_y - h - 8.0).max(8.0));

    // Authentic ARK `ToolTipBg` + `BaseBorderNormal` translucent glass popup
    draw_ark_tooltip_frame(list, x, y, w, h);

    // Header strip with tribe/ally indicator + `SplittingLine`
    let dot_col = if player.is_tribe { palette::TRIBE } else { palette::ALLY };
    list.fill_circle(x + 14.0, y + header_h * 0.5, 4.0, 12, dot_col);
    let hdr = if player.tribe.is_empty() {
        player.name.to_ascii_uppercase()
    } else {
        format!("{} [{}]", player.name.to_ascii_uppercase(), player.tribe)
    };
    list.draw_styled_text(
        x + 25.0,
        y + header_h * 0.5,
        &hdr,
        TextStyle::HeaderGoBold,
        FontKind::Small,
        0.78,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    draw_ark_divider(list, x + 8.0, y + header_h, w - 16.0);

    let mut rows = Vec::with_capacity(items.len());
    for (i, (act, label)) in items.into_iter().enumerate() {
        let ry = y + header_h + 5.0 + i as f32 * row_h;
        let rect = ModalRect { x: x + 5.0, y: ry, w: w - 10.0, h: row_h - 2.0 };
        let hovered = rect.contains(cursor[0], cursor[1]);
        if hovered {
            list.draw_nine_slice(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                4.0,
                Color::rgba(1.0, 1.0, 1.0, 0.95),
                tex_ref(ArkUiTex::StatsBtnHover),
            );
        }
        let fg = if act == PlayerMenuAction::AdminTeleport {
            Color::hex(0xFFD166, 1.0)
        } else if hovered {
            Color::hex(0xE6FBFF, 1.0)
        } else {
            palette::ARK_UI_TEXT
        };
        let row_label: String = if act == PlayerMenuAction::AdminTeleport {
            format!("Teleport to {}", player.name)
        } else {
            label.to_string()
        };
        list.draw_styled_text(
            rect.x + 10.0,
            rect.y + rect.h * 0.5,
            &row_label,
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.78,
            fg,
            TextAlign::Left,
            true,
        );
        rows.push((rect, act));
    }

    Some(PlayerContextMenuHit { rows })
}

// ---------------------------------------------------------------------------
// 4. Right-Click Full-Map Context Menu (Admin Teleport Here + Waypoint + Ping)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapContextAction {
    AdminTeleportHere,
    SetWaypoint,
    PingLocation,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MapContextMenu {
    pub open: bool,
    pub anchor: [f32; 2],
    pub world_xy: [f32; 2],
    pub lat_lon: (f32, f32),
}

impl MapContextMenu {
    pub fn open_at(&mut self, x: f32, y: f32, world_xy: [f32; 2], lat_lon: (f32, f32)) {
        self.open = true;
        self.anchor = [x, y];
        self.world_xy = world_xy;
        self.lat_lon = lat_lon;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn items(&self, is_admin: bool) -> Vec<(MapContextAction, &'static str)> {
        let mut items = Vec::with_capacity(3);
        if is_admin {
            items.push((MapContextAction::AdminTeleportHere, "Teleport Here"));
        }
        items.push((MapContextAction::SetWaypoint, "Set Waypoint"));
        items.push((MapContextAction::PingLocation, "Ping Location"));
        items
    }
}

#[derive(Clone, Debug)]
pub struct MapContextMenuHit {
    pub rows: Vec<(ModalRect, MapContextAction)>,
}

pub fn draw_map_context_menu(
    list: &mut DrawList,
    menu: &MapContextMenu,
    is_admin: bool,
    cursor: [f32; 2],
) -> Option<MapContextMenuHit> {
    if !menu.open {
        return None;
    }
    let items = menu.items(is_admin);
    let w = 196.0;
    let header_h = 26.0;
    let row_h = 26.0;
    let h = header_h + items.len() as f32 * row_h + 8.0;
    let x = menu.anchor[0].clamp(8.0, (list.clip_x - w - 8.0).max(8.0));
    let y = menu.anchor[1].clamp(8.0, (list.clip_y - h - 8.0).max(8.0));

    draw_ark_tooltip_frame(list, x, y, w, h);
    let hdr = format!("{:04.1}, {:04.1}", menu.lat_lon.0, menu.lat_lon.1);
    list.draw_styled_text(
        x + 12.0,
        y + header_h * 0.5,
        &hdr,
        TextStyle::HeaderGoBold,
        FontKind::Small,
        0.76,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    draw_ark_divider(list, x + 8.0, y + header_h, w - 16.0);

    let mut rows = Vec::with_capacity(items.len());
    for (i, (act, label)) in items.into_iter().enumerate() {
        let ry = y + header_h + 4.0 + i as f32 * row_h;
        let rect = ModalRect { x: x + 5.0, y: ry, w: w - 10.0, h: row_h - 2.0 };
        let hovered = rect.contains(cursor[0], cursor[1]);
        if hovered {
            list.draw_nine_slice(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                4.0,
                Color::rgba(1.0, 1.0, 1.0, 0.95),
                tex_ref(ArkUiTex::StatsBtnHover),
            );
        }
        let fg = if act == MapContextAction::AdminTeleportHere {
            Color::hex(0xFFD166, 1.0)
        } else if hovered {
            Color::hex(0xE6FBFF, 1.0)
        } else {
            palette::ARK_UI_TEXT
        };
        list.draw_styled_text(
            rect.x + 10.0,
            rect.y + rect.h * 0.5,
            label,
            TextStyle::UiSemiBold,
            FontKind::Small,
            0.78,
            fg,
            TextAlign::Left,
            true,
        );
        rows.push((rect, act));
    }

    Some(MapContextMenuHit { rows })
}

// ---------------------------------------------------------------------------
// 5. Right-Click Tame Menu (Teleport to me)
// ---------------------------------------------------------------------------

/// Most tames a merged pin's menu lists.
pub const TAME_MENU_MAX_ROWS: usize = 8;

/// One tame under a right-clicked pin.
#[derive(Clone, Debug, PartialEq)]
pub struct TameMenuEntry {
    pub id: u64,
    pub name: String,
    /// e.g. `Blue - Lvl 150 Raptor`.
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TameContextMenu {
    pub open: bool,
    pub anchor: [f32; 2],
    pub tames: Vec<TameMenuEntry>,
}

impl TameContextMenu {
    pub fn open_at(&mut self, x: f32, y: f32, tames: Vec<TameMenuEntry>) {
        self.open = !tames.is_empty();
        self.anchor = [x, y];
        self.tames = tames;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.tames.clear();
    }

    pub fn header(&self) -> String {
        match self.tames.as_slice() {
            [one] => one.title.clone(),
            many => format!("{} tames here", many.len()),
        }
    }

    /// One row per tame: `Teleport to me` for a single pin, `Teleport <name> to me` for a merged one.
    pub fn items(&self) -> Vec<(u64, String)> {
        match self.tames.as_slice() {
            [one] => vec![(one.id, "Teleport to me".to_string())],
            many => many.iter().take(TAME_MENU_MAX_ROWS).map(|t| (t.id, format!("Teleport {} to me", t.name))).collect(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TameContextMenuHit {
    pub rows: Vec<(ModalRect, u64)>,
}

pub fn draw_tame_context_menu(list: &mut DrawList, menu: &TameContextMenu, cursor: [f32; 2]) -> Option<TameContextMenuHit> {
    if !menu.open {
        return None;
    }
    let header = menu.header();
    let items = menu.items();
    let widest = items
        .iter()
        .map(|(_, l)| list.measure_text(l, FontKind::Small, 0.78).0)
        .chain(std::iter::once(list.measure_text(&header, FontKind::Small, 0.76).0))
        .fold(0.0_f32, f32::max);
    let w = (widest + 32.0).clamp(196.0, 420.0);
    let header_h = 26.0;
    let row_h = 26.0;
    let h = header_h + items.len() as f32 * row_h + 8.0;
    let x = menu.anchor[0].clamp(8.0, (list.clip_x - w - 8.0).max(8.0));
    let y = menu.anchor[1].clamp(8.0, (list.clip_y - h - 8.0).max(8.0));

    draw_ark_tooltip_frame(list, x, y, w, h);
    list.draw_styled_text(
        x + 12.0,
        y + header_h * 0.5,
        &header,
        TextStyle::HeaderGoBold,
        FontKind::Small,
        0.76,
        palette::ARK_HEADER_TEXT,
        TextAlign::Left,
        true,
    );
    draw_ark_divider(list, x + 8.0, y + header_h, w - 16.0);

    let mut rows = Vec::with_capacity(items.len());
    for (i, (id, label)) in items.into_iter().enumerate() {
        let ry = y + header_h + 4.0 + i as f32 * row_h;
        let rect = ModalRect { x: x + 5.0, y: ry, w: w - 10.0, h: row_h - 2.0 };
        let hovered = rect.contains(cursor[0], cursor[1]);
        if hovered {
            list.draw_nine_slice(rect.x, rect.y, rect.w, rect.h, 4.0, Color::rgba(1.0, 1.0, 1.0, 0.95), tex_ref(ArkUiTex::StatsBtnHover));
        }
        let fg = if hovered { Color::hex(0xE6FBFF, 1.0) } else { palette::ARK_UI_TEXT };
        list.draw_styled_text(rect.x + 10.0, rect.y + rect.h * 0.5, &label, TextStyle::UiSemiBold, FontKind::Small, 0.78, fg, TextAlign::Left, true);
        rows.push((rect, id));
    }
    Some(TameContextMenuHit { rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tame_menu_offers_teleport_for_one_tame_or_each_tame_of_a_merged_pin() {
        let t = |id: u64, name: &str| TameMenuEntry { id, name: name.into(), title: format!("{name} - Lvl 30 Raptor") };
        let mut menu = TameContextMenu::default();
        menu.open_at(10.0, 10.0, vec![]);
        assert!(!menu.open, "nothing under the cursor opens nothing");
        menu.open_at(10.0, 10.0, vec![t(7, "Blue")]);
        assert_eq!(menu.header(), "Blue - Lvl 30 Raptor");
        assert_eq!(menu.items(), vec![(7, "Teleport to me".to_string())]);
        menu.open_at(10.0, 10.0, (0..11).map(|i| t(i, &format!("T{i}"))).collect());
        assert_eq!(menu.header(), "11 tames here");
        let items = menu.items();
        assert_eq!(items.len(), TAME_MENU_MAX_ROWS);
        assert_eq!(items[2], (2, "Teleport T2 to me".to_string()));
        let mut list = DrawList::new(1920.0, 1080.0);
        let hit = draw_tame_context_menu(&mut list, &menu, [0.0, 0.0]).expect("open menu draws");
        assert_eq!(hit.rows.len(), TAME_MENU_MAX_ROWS);
        menu.close();
        assert!(draw_tame_context_menu(&mut list, &menu, [0.0, 0.0]).is_none());
    }

    #[test]
    fn suicide_modal_requires_four_clicks_and_resets_on_cancel() {
        let mut st = SuicideModalState::default();
        st.open_fresh();
        assert_eq!(st.confirm_label(), "Yeah (4)");
        assert_eq!(st.click_confirm(), SuicideOutcome::StillConfirming(3));
        assert_eq!(st.confirm_label(), "Yeah (3)");
        assert_eq!(st.click_confirm(), SuicideOutcome::StillConfirming(2));
        assert_eq!(st.confirm_label(), "Yeah (2)");

        // Cancelling mid-way resets cleanly to 4!
        st.cancel();
        assert!(!st.open);
        st.open_fresh();
        assert_eq!(st.confirm_label(), "Yeah (4)");

        // Full 4 clicks: 4 -> 3 -> 2 -> 1 -> TriggerSuicide
        assert_eq!(st.click_confirm(), SuicideOutcome::StillConfirming(3));
        assert_eq!(st.click_confirm(), SuicideOutcome::StillConfirming(2));
        assert_eq!(st.click_confirm(), SuicideOutcome::StillConfirming(1));
        assert_eq!(st.confirm_label(), "Yeah (1)");
        assert_eq!(st.click_confirm(), SuicideOutcome::TriggerSuicide);
        assert!(!st.open);
    }

    #[test]
    fn bed_modal_parses_wire_beds_enforces_cooldown_and_emits_bedwake() {
        let beds = decode_beds_msg("101|40000|-25000|300|0|0|Main Base;102|-10000|15000|120|135|1|Volcano Bag");
        assert_eq!(beds.len(), 2);
        assert_eq!(beds[0].name, "Main Base");
        assert!(beds[0].is_ready());
        assert_eq!(beds[0].cooldown_label(), "Ready");

        assert_eq!(beds[1].name, "Volcano Bag");
        assert!(beds[1].is_sleeping_bag);
        assert!(!beds[1].is_ready());
        assert_eq!(beds[1].cooldown_label(), "Cooldown 2m 15s");

        // Cooldown bed refuses wake-up confirmation.
        let mut modal = BedWakeModalState::default();
        modal.open_for(beds[1].clone());
        assert_eq!(modal.confirm(), None);
        assert!(modal.is_open());

        // Ready bed confirms and emits `bedwake 101`.
        modal.open_for(beds[0].clone());
        assert_eq!(modal.confirm(), Some("bedwake 101".into()));
        assert!(!modal.is_open());

        // Server chunked `1/1 ` prefix must NEVER drop Bed #1, and multi-chunk reassembles atomically!
        let prefixed = decode_beds_msg("1/1 101|40000|-25000|300|0|0|Main Base;102|-10000|15000|120|60|1|Bag");
        assert_eq!(prefixed.len(), 2);
        assert_eq!(prefixed[0].bed_id, 101);
        assert_eq!(prefixed[0].name, "Main Base");
        assert_eq!(prefixed[1].bed_id, 102);

        let mut asm = MapBedsAssembler::default();
        assert!(asm.push("1/2 10|100|200|50|0|0|North").is_none());
        let all = asm.push("2/2 20|300|400|60|15|1|South").expect("commits on final chunk");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].bed_id, 10);
        assert_eq!(all[1].bed_id, 20);
        // Empty clearing frame returns empty vec.
        assert_eq!(asm.push("1/1 "), Some(Vec::new()));
    }

    #[test]
    fn context_menu_gates_admin_teleport_and_renders_hitboxes() {
        let mut menu = PlayerContextMenu::default();
        let target = LivePlayerEntry {
            steam_id: 76561198000000002,
            pid: 42,
            name: "Sam".into(),
            tribe: "Apex".into(),
            tribe_id: 50001,
            world: [1000.0, 2000.0, 300.0],
            yaw_deg: 0.0,
            hp_pct: 95.0,
            alive: true,
            riding: false,
            has_shoulder_pet: true,
            is_tribe: true,
            is_ally: false,
            from_local_pawn: false,
        };
        menu.open_at(640.0, 360.0, target);
        assert_eq!(menu.items(false, false).len(), 4);
        assert_eq!(menu.items(true, false).len(), 5);

        let mut list = DrawList::new(1920.0, 1080.0);
        let hit = draw_player_context_menu(&mut list, &menu, true, false, [660.0, 400.0]).unwrap();
        assert_eq!(hit.rows.len(), 5);
        assert_eq!(hit.rows[0].1, PlayerMenuAction::InspectLoadout);
        assert_eq!(hit.rows[4].1, PlayerMenuAction::AdminTeleport);
    }
}
