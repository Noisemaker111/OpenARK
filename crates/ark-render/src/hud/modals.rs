//! Crisp non-neon modal & context-menu state machines and `DrawList` renderers:
//! 4-click Skull Suicide confirmation, clickable Bed Wake-Up modal (+ `CachedSpawnPointInfos`
//! fallback), and right-click live-player context menu.

use crate::game::field::*;
use crate::hud::canvas::{Color, FontKind, MarkerShape, palette};
use crate::hud::draw_cmd::DrawList;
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
    // Subtle dark backdrop scrim
    list.fill_rect(0.0, 0.0, list.clip_x, list.clip_y, Color::hex(0x05080D, 0.52));

    let w = 410.0;
    let h = 152.0;
    let x = ((list.clip_x - w) * 0.5).floor();
    let y = ((list.clip_y - h) * 0.5).floor();

    list.fill_rect(x, y, w, h, palette::BG_PANEL.with_alpha(0.97));
    list.stroke_rect(x, y, w, h, 1.0, palette::BORDER);
    // Clean 2 px top danger bar (no neon glow)
    list.fill_rect(x, y, w, 2.0, palette::DANGER);

    // Small crisp skull emblem + headline
    list.draw_marker_shape(x + 28.0, y + 36.0, 10.0, MarkerShape::Skull, palette::DEATH_SKULL, palette::OUTLINE_DARK);
    list.draw_text(x + 48.0, y + 26.0, SUICIDE_HEADLINE, FontKind::Normal, 0.92, palette::TEXT_PRIMARY);
    list.draw_text(x + 48.0, y + 52.0, SUICIDE_SUBTITLE, FontKind::Small, 0.80, palette::TEXT_MUTED);

    // Progress dots (4 subtle squares showing remaining clicks cleanly)
    let remaining = state.clicks_left.clamp(1, 4);
    let clicked = 4 - remaining;
    for i in 0..4u8 {
        let sx = x + 48.0 + i as f32 * 16.0;
        let sy = y + 78.0;
        let col = if i < clicked { palette::DANGER } else { palette::BORDER };
        list.fill_rect(sx, sy, 10.0, 4.0, col);
    }

    let btn_y = y + h - 42.0;
    let btn_h = 28.0;
    let cancel_btn = ModalRect { x: x + w - 216.0, y: btn_y, w: 88.0, h: btn_h };
    let confirm_btn = ModalRect { x: x + w - 120.0, y: btn_y, w: 104.0, h: btn_h };

    let cancel_bg = if cancel_btn.contains(cursor[0], cursor[1]) {
        palette::BG_HOVER
    } else {
        palette::BG_SURFACE
    };
    list.fill_rect(cancel_btn.x, cancel_btn.y, cancel_btn.w, cancel_btn.h, cancel_bg);
    list.stroke_rect(cancel_btn.x, cancel_btn.y, cancel_btn.w, cancel_btn.h, 1.0, palette::BORDER);
    list.draw_text_centered(
        cancel_btn.x + cancel_btn.w * 0.5,
        cancel_btn.y + cancel_btn.h * 0.5,
        "Cancel",
        FontKind::Small,
        0.84,
        palette::TEXT_PRIMARY,
        true,
        true,
    );

    let confirm_bg = if confirm_btn.contains(cursor[0], cursor[1]) {
        palette::DANGER_HOVER
    } else {
        palette::DANGER_BG
    };
    let confirm_lbl = state.confirm_label();
    list.fill_rect(confirm_btn.x, confirm_btn.y, confirm_btn.w, confirm_btn.h, confirm_bg);
    list.stroke_rect(confirm_btn.x, confirm_btn.y, confirm_btn.w, confirm_btn.h, 1.0, palette::DANGER);
    list.draw_text_centered(
        confirm_btn.x + confirm_btn.w * 0.5,
        confirm_btn.y + confirm_btn.h * 0.5,
        &confirm_lbl,
        FontKind::Small,
        0.84,
        palette::TEXT_PRIMARY,
        true,
        true,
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

/// Decodes `mapbeds` / `beds` from `livemods`:
/// accepts both `id|x|y|z|cooldown_s|is_bag|name;...` (blueprint) and `id|name|x|y|z|cooldown_s|is_bag;...`.
pub fn decode_beds_msg(arg: &str) -> Vec<MapBedPin> {
    let mut out = Vec::new();
    for entry in arg.split(';') {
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

pub fn draw_bed_wake_modal(
    list: &mut DrawList,
    state: &BedWakeModalState,
    gps: GpsConfig,
    cursor: [f32; 2],
) -> Option<BedWakeModalHit> {
    let bed = state.target.as_ref()?;

    list.fill_rect(0.0, 0.0, list.clip_x, list.clip_y, Color::hex(0x05080D, 0.48));

    let w = 380.0;
    let h = 148.0;
    let x = ((list.clip_x - w) * 0.5).floor();
    let y = ((list.clip_y - h) * 0.5).floor();

    list.fill_rect(x, y, w, h, palette::BG_PANEL.with_alpha(0.97));
    list.stroke_rect(x, y, w, h, 1.0, palette::BORDER);
    list.fill_rect(x, y, w, 2.0, palette::BED);

    let title = format!("Wake up at {}?", bed.name);
    let (lat, lon) = gps.world_to_lat_lon(bed.world[0], bed.world[1]);
    let kind_lbl = if bed.is_sleeping_bag { "Sleeping Bag (single use)" } else { "Bed" };
    let status = bed.cooldown_label();
    let ready = bed.is_ready();

    list.draw_marker_shape(x + 28.0, y + 36.0, 9.0, MarkerShape::Bed, palette::BED, palette::OUTLINE_DARK);
    list.draw_text(x + 48.0, y + 25.0, &title, FontKind::Normal, 0.90, palette::TEXT_PRIMARY);
    list.draw_text(
        x + 48.0,
        y + 50.0,
        &format!("{kind_lbl}   {lat:04.1}, {lon:04.1}"),
        FontKind::Small,
        0.78,
        palette::TEXT_MUTED,
    );
    let status_col = if ready { palette::TRIBE } else { palette::DANGER };
    list.draw_text(x + 48.0, y + 70.0, &status, FontKind::Small, 0.80, status_col);

    let btn_y = y + h - 42.0;
    let btn_h = 28.0;
    let cancel_btn = ModalRect { x: x + w - 208.0, y: btn_y, w: 86.0, h: btn_h };
    let confirm_btn = ModalRect { x: x + w - 114.0, y: btn_y, w: 98.0, h: btn_h };

    let cancel_bg = if cancel_btn.contains(cursor[0], cursor[1]) {
        palette::BG_HOVER
    } else {
        palette::BG_SURFACE
    };
    list.fill_rect(cancel_btn.x, cancel_btn.y, cancel_btn.w, cancel_btn.h, cancel_bg);
    list.stroke_rect(cancel_btn.x, cancel_btn.y, cancel_btn.w, cancel_btn.h, 1.0, palette::BORDER);
    list.draw_text_centered(
        cancel_btn.x + cancel_btn.w * 0.5,
        cancel_btn.y + cancel_btn.h * 0.5,
        "Cancel",
        FontKind::Small,
        0.82,
        palette::TEXT_PRIMARY,
        true,
        true,
    );

    let (confirm_bg, confirm_border, confirm_fg) = if !ready {
        (palette::BG_SURFACE.with_alpha(0.65), palette::BORDER, palette::TEXT_MUTED)
    } else if confirm_btn.contains(cursor[0], cursor[1]) {
        (palette::BG_ACTIVE, palette::ACCENT_AMBER, palette::TEXT_PRIMARY)
    } else {
        (palette::BG_HOVER, palette::BED, palette::TEXT_PRIMARY)
    };
    list.fill_rect(confirm_btn.x, confirm_btn.y, confirm_btn.w, confirm_btn.h, confirm_bg);
    list.stroke_rect(confirm_btn.x, confirm_btn.y, confirm_btn.w, confirm_btn.h, 1.0, confirm_border);
    list.draw_text_centered(
        confirm_btn.x + confirm_btn.w * 0.5,
        confirm_btn.y + confirm_btn.h * 0.5,
        if ready { "Wake Up" } else { "On Cooldown" },
        FontKind::Small,
        0.80,
        confirm_fg,
        true,
        true,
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
    let w = 186.0;
    let header_h = 26.0;
    let row_h = 24.0;
    let h = header_h + items.len() as f32 * row_h + 6.0;
    let x = menu.anchor[0].clamp(8.0, (list.clip_x - w - 8.0).max(8.0));
    let y = menu.anchor[1].clamp(8.0, (list.clip_y - h - 8.0).max(8.0));

    list.fill_rect(x, y, w, h, palette::BG_PANEL.with_alpha(0.97));
    list.stroke_rect(x, y, w, h, 1.0, palette::BORDER);

    // Header strip with player name + tribe accent dot
    list.fill_rect(x, y, w, header_h, palette::BG_SURFACE);
    list.draw_line(x, y + header_h, x + w, y + header_h, 1.0, palette::BORDER);
    let dot_col = if player.is_tribe { palette::TRIBE } else { palette::ALLY };
    list.fill_circle(x + 12.0, y + header_h * 0.5, 3.5, 10, dot_col);
    let hdr = if player.tribe.is_empty() {
        player.name.clone()
    } else {
        format!("{} [{}]", player.name, player.tribe)
    };
    list.draw_text(x + 22.0, y + 6.0, &hdr, FontKind::Small, 0.80, palette::TEXT_PRIMARY);

    let mut rows = Vec::with_capacity(items.len());
    for (i, (act, label)) in items.into_iter().enumerate() {
        let ry = y + header_h + 3.0 + i as f32 * row_h;
        let rect = ModalRect { x: x + 3.0, y: ry, w: w - 6.0, h: row_h - 2.0 };
        let hovered = rect.contains(cursor[0], cursor[1]);
        if hovered {
            list.fill_rect(rect.x, rect.y, rect.w, rect.h, palette::BG_HOVER);
        }
        let fg = if act == PlayerMenuAction::AdminTeleport {
            palette::ACCENT_AMBER
        } else {
            palette::TEXT_PRIMARY
        };
        list.draw_text(rect.x + 8.0, rect.y + 4.0, label, FontKind::Small, 0.78, fg);
        rows.push((rect, act));
    }

    Some(PlayerContextMenuHit { rows })
}

#[cfg(test)]
mod tests {
    use super::*;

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
