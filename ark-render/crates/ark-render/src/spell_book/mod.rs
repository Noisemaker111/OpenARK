//! Client half of Dino Books (`ark-render`):
//! - Turns Ask 114's `dino_motion` (hands, camera, audio, `fx_timeline`) ON whenever Dino Books are
//!   enabled (`enabled == true`), and leaves zero cost while off (one atomic load).
//! - Detects which held Dino Book (`Metal`/`Fab`/`Tek`) is in the player's hands (`CurrentWeapon`).
//! - Handles book-in-hand clicks: left click = discover/reclaim (`spellbook take`), quick right
//!   click = deploy selected slot (`spellbook cast`), hold right click = radial slot wheel, F7 = open
//!   Layout B book (`Slots` & `Discovered` tabs).
//! - Renders the ground rune (`ark_ui::spell_book::rune`) under the holder's aim, relays it to
//!   nearby players, and runs active cast/discover ground runes + `fx_timeline` emitters/sounds.

pub(crate) mod held_mesh;
mod seals;
pub mod world_fx;

use self::world_fx::{ActiveCastFx, MAX_ACTIVE_CASTS, TriggeredCue, aim_seal, cast_motes, cast_seals, play_spatial_sound, spawn_emitter_at_location};
use ::ark_ui::color::Color;
use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::spell_book::pages::{BookAction, draw_book, draw_cursor, hit_test};
use ::ark_ui::spell_book::motes::{MoteStage, Motes, draw_motes};
use ::ark_ui::spell_book::wheel::{draw_hud_notice, draw_slot_wheel, slot_wheel_hover};
use ::ark_ui::spell_book::{BookModel, BookTab, DinoStats, GlyphDirection, PageLayout, SpellEntry, Swatch};
use ark_contracts::dino_motion::{CastAction, DinoMotionSettings};
use ark_contracts::spell_book::{
    BOOK_ITEM_CLASSES, DEPLOY_SEAL_RADIUS_UU, FLAG_BABY, FLAG_FAVORITE, FLAG_FEMALE, FLAG_IN_BOOK, FLAG_SHINY, SETTINGS_FILE,
    SpellBookMsg, SpellBookSettings, VisualDirection, WireAimRune, WireSpellSummary, decode_server_msg,
    encode_client_aim, encode_client_aim_clear, encode_client_cast, encode_client_take, stage_for_level,
};
use crate::game::field::{AController_ControlRotation, AShooterCharacter_CurrentWeapon, AShooterWeapon_AssociatedPrimalItem};
use crate::hud::canvas::CanvasCtx;
use crate::pings::BookAimHit;
use crate::ue::{player_character, player_location, read};
use core::ffi::c_void;
use game_toolkit::ptr::GamePtr;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WM_INPUT: u32 = 0x00FF;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MOUSEWHEEL: u32 = 0x020A;
const VK_F7: usize = 0x76;
const VK_ESCAPE: usize = 0x1B;
const VK_RETURN: usize = 0x0D;
const VK_BACK: usize = 0x08;
const VK_TAB: usize = 0x09;
const VK_LEFT: usize = 0x25;
const VK_UP: usize = 0x26;
const VK_RIGHT: usize = 0x27;
const VK_DOWN: usize = 0x28;

const LOCAL_RELOAD_POLL: Duration = Duration::from_millis(500);
const RMB_WHEEL_HOLD_MS: u64 = 250;
const AIM_SEND_INTERVAL: Duration = Duration::from_millis(160);
const REMOTE_AIM_TTL: Duration = Duration::from_millis(1_400);
const MOUSE_TO_PX: f32 = 0.7;
const AIM_TRACE_RANGE_CM: f32 = 2_800.0;

#[cfg(windows)]
#[repr(C)]
struct WinPoint {
    x: i32,
    y: i32,
}

#[cfg(windows)]
#[repr(C)]
struct WinRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetClientRect(hwnd: *mut c_void, rect: *mut WinRect) -> i32;
    fn GetCursorPos(pt: *mut WinPoint) -> i32;
    fn ScreenToClient(hwnd: *mut c_void, pt: *mut WinPoint) -> i32;
}

fn client_to_clip(lparam: isize, clip: [f32; 2]) -> [f32; 2] {
    let lx = (lparam & 0xFFFF) as u16 as i16 as f32;
    let ly = ((lparam >> 16) & 0xFFFF) as u16 as i16 as f32;
    #[cfg(windows)]
    {
        let hwnd = crate::focusfix::ark_hwnd();
        if !hwnd.is_null() {
            let mut rc = WinRect { left: 0, top: 0, right: 0, bottom: 0 };
            if unsafe { GetClientRect(hwnd, &mut rc) } != 0 {
                let cw = (rc.right - rc.left) as f32;
                let ch = (rc.bottom - rc.top) as f32;
                if cw > 1.0 && ch > 1.0 {
                    return [
                        (lx * (clip[0] / cw)).clamp(0.0, clip[0].max(1.0)),
                        (ly * (clip[1] / ch)).clamp(0.0, clip[1].max(1.0)),
                    ];
                }
            }
        }
    }
    [lx.clamp(0.0, clip[0].max(1.0)), ly.clamp(0.0, clip[1].max(1.0))]
}

fn seed_cursor(clip: [f32; 2]) -> [f32; 2] {
    #[cfg(windows)]
    {
        let hwnd = crate::focusfix::ark_hwnd();
        if !hwnd.is_null() {
            let mut pt = WinPoint { x: 0, y: 0 };
            if unsafe { GetCursorPos(&mut pt) } != 0 && unsafe { ScreenToClient(hwnd, &mut pt) } != 0 {
                let lp = ((pt.y as i16 as u16 as isize) << 16) | (pt.x as i16 as u16 as isize);
                return client_to_clip(lp, clip);
            }
        }
    }
    [clip[0] * 0.5, clip[1] * 0.5]
}

fn resolve_entry_portrait(entry: &SpellEntry) -> Option<::ark_ui::draw_cmd::TextureRef> {
    if !entry.species_class.is_empty() {
        let tex = crate::map::species_icon::texture(&entry.species_class);
        if tex.native_res() != 0 {
            return Some(tex);
        }
        // Fallback: if the class isn't loaded yet, check the live map tame roster for its full `/Game/...` path.
        let low_cls = entry.species_class.to_ascii_lowercase();
        let low_name = entry.species_name.to_ascii_lowercase();
        let tames = crate::map::tames_snapshot();
        if let Some(t) = tames.iter().find(|t| {
            t.species_path.to_ascii_lowercase().ends_with(&low_cls)
                || (!low_name.is_empty() && t.species_name.eq_ignore_ascii_case(&low_name))
        }) {
            let tex = crate::map::species_icon::texture(&t.species_path);
            if tex.native_res() != 0 {
                return Some(tex);
            }
        }
    }
    None
}

fn now_ms() -> u64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn to_ui_dir(d: VisualDirection) -> GlyphDirection {
    match d {
        VisualDirection::RunicGrimoire => GlyphDirection::RunicGrimoire,
        VisualDirection::AstralStarMap => GlyphDirection::AstralStarMap,
        VisualDirection::PrimalTekRelic => GlyphDirection::PrimalTekRelic,
    }
}

fn wire_to_entry(w: &WireSpellSummary) -> SpellEntry {
    SpellEntry {
        spell_id: w.spell_id,
        species_class: w.species_class.clone(),
        species_name: w.species_name.clone(),
        custom_name: w.custom_name.clone(),
        level: w.level,
        base_level: w.base_level,
        is_female: w.flags & FLAG_FEMALE != 0,
        is_baby: w.flags & FLAG_BABY != 0,
        baby_age: if w.flags & FLAG_BABY != 0 { 0.5 } else { 1.0 },
        imprint_pct: w.imprint_pct,
        favorite: w.flags & FLAG_FAVORITE != 0,
        mating_ready_secs: w.mating_ready_secs,
        health_cur: w.stats.current[0] as f32,
        health_max: w.stats.max[0] as f32,
        stamina_max: w.stats.max[1] as f32,
        weight_max: w.stats.max[5] as f32,
        melee_pct: w.melee_pct as f32,
        in_book: w.flags & FLAG_IN_BOOK != 0,
        is_shiny: w.flags & FLAG_SHINY != 0,
        stat_points: [(0, 0); 6],
        color_regions: w.color_ids.map(|id| (id != 0).then_some(Swatch { id, color: None })),
        saddle_label: None,
        inventory_count: w.items_count,
        buffs_count: 0,
        hotbar_slot: None,
        stats: DinoStats {
            stamina_cur: w.stats.current[1] as f32,
            torpor_cur: w.stats.current[2] as f32,
            torpor_max: w.stats.max[2] as f32,
            oxygen_max: w.stats.max[3] as f32,
            food_cur: w.stats.current[4] as f32,
            food_max: w.stats.max[4] as f32,
            weight_cur: w.stats.current[5] as f32,
            speed_pct: f32::from(w.stats.speed_pct),
        },
    }
}

struct State {
    worn_book: held_mesh::Worn,
    seals: seals::Seals,
    others: held_mesh::Others,
    others_holding: HashMap<u64, u8>,
    enabled: bool,
    open: bool,
    cfg: SpellBookSettings,
    local_override: Option<SpellBookSettings>,
    local_mtime: Option<SystemTime>,
    last_local_check: Option<Instant>,
    model: BookModel,
    selected_slot_id: u64,
    rmb_down_at: Option<Instant>,
    wheel_open: bool,
    wheel_cursor: [f32; 2],
    wheel_hovered: Option<usize>,
    last_aim_hit: Option<BookAimHit>,
    local_aim_rune: Option<WireAimRune>,
    remote_aims: HashMap<u64, (WireAimRune, Instant)>,
    last_aim_sent_at: Option<Instant>,
    last_aim_sent_pos: [f32; 3],
    sent_aim_active: bool,
    discover_hud_text: String,
    discover_hud_until: Option<Instant>,
    active_casts: Vec<ActiveCastFx>,
    pending_sounds: Vec<([f32; 3], String, f32, f32)>,
    pending_wire: Vec<String>,
    last_clip: [f32; 2],
    cursor_px: [f32; 2],
}

impl Default for State {
    fn default() -> Self {
        Self {
            enabled: false,
            worn_book: held_mesh::Worn::default(),
            seals: seals::Seals::default(),
            others: held_mesh::Others::default(),
            others_holding: HashMap::new(),
            open: false,
            cfg: SpellBookSettings::default(),
            local_override: None,
            local_mtime: None,
            last_local_check: None,
            model: BookModel {
                book_name: ark_contracts::spell_book::DEFAULT_BOOK_NAME.into(),
                book_tier: 1,
                direction: GlyphDirection::RunicGrimoire,
                search: String::new(),
                tab: BookTab::Slots,
                entries: Vec::new(),
                selected: 0,
                scroll_offset: 0,
                total_stored: 0,
                max_capacity: 3,
                cooldown_secs: 0,
                status_hint: String::new(),
                anim_time_s: 0.0,
                page_turn_t: 0.0,
                layout: PageLayout::Index,
                portrait: None,
                turn_portrait: None,
            },
            selected_slot_id: 0,
            rmb_down_at: None,
            wheel_open: false,
            wheel_cursor: [0.0, 0.0],
            wheel_hovered: None,
            last_aim_hit: None,
            local_aim_rune: None,
            remote_aims: HashMap::new(),
            last_aim_sent_at: None,
            last_aim_sent_pos: [0.0; 3],
            sent_aim_active: false,
            discover_hud_text: String::new(),
            discover_hud_until: None,
            active_casts: Vec::new(),
            pending_sounds: Vec::new(),
            pending_wire: Vec::new(),
            last_clip: [1920.0, 1080.0],
            cursor_px: [960.0, 540.0],
        }
    }
}

/// ARK's standing eye above the capsule's centre.
const EYE_ABOVE_CENTRE_UU: f32 = 64.0;
static STATE: Mutex<Option<State>> = Mutex::new(None);
static CAN_OPEN: AtomicBool = AtomicBool::new(false);
static HELD_TIER: AtomicU8 = AtomicU8::new(0);
/// The server has the books on, or a cast is still playing. Otherwise every hook exits on one load.
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn ensure_valid_selected_slot(st: &mut State) {
    let still_carried = st.selected_slot_id != 0
        && st.model.entries.iter().any(|e| e.in_book && e.spell_id == st.selected_slot_id);
    if !still_carried {
        st.selected_slot_id = st.model.entries.iter().find(|e| e.in_book).map_or(0, |e| e.spell_id);
    }
}

fn held_book_tier(pc: *mut c_void, fallback_item_class: &str) -> Option<u8> {
    let ch = GamePtr::<u8>::from_ptr(player_character(pc)?.ptr().cast())?;
    let weapon = ch.read_at::<usize>(AShooterCharacter_CurrentWeapon).and_then(GamePtr::<u8>::new)?;
    let item = weapon.read_at::<usize>(AShooterWeapon_AssociatedPrimalItem).and_then(GamePtr::<c_void>::new)?;
    let cls = crate::agent::ui::class_name(item.addr());
    if let Some(idx) = BOOK_ITEM_CLASSES.iter().position(|&c| c == cls) {
        return Some((idx + 1) as u8);
    }
    if !fallback_item_class.is_empty() && cls == fallback_item_class {
        return Some(1);
    }
    None
}

fn sync_motion_enabled(enabled: bool) {
    if enabled {
        crate::dino_motion::install_hooks();
        crate::dino_motion::configure(DinoMotionSettings { enabled: true, ..DinoMotionSettings::default() });
    } else {
        crate::dino_motion::configure(DinoMotionSettings { enabled: false, ..DinoMotionSettings::default() });
    }
}

fn local_settings_path() -> PathBuf {
    crate::exe_dir().join(SETTINGS_FILE)
}

fn poll_local_settings(st: &mut State, now: Instant) {
    if st.last_local_check.is_some_and(|t| now.duration_since(t) < LOCAL_RELOAD_POLL) {
        return;
    }
    st.last_local_check = Some(now);
    let p = local_settings_path();
    let mt = std::fs::metadata(&p).ok().and_then(|m| m.modified().ok());
    if mt == st.local_mtime {
        return;
    }
    st.local_mtime = mt;
    if let Ok(raw) = std::fs::read_to_string(&p) {
        if let Ok(parsed) = serde_json::from_str::<SpellBookSettings>(&raw) {
            st.model.book_name = parsed.active_name().to_string();
            st.model.direction = to_ui_dir(parsed.glyph.direction);
            st.local_override = Some(parsed);
            crate::log("spellbook: live-reloaded local spell-book.json tweaks");
        }
    }
}

pub fn forget() {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    CAN_OPEN.store(false, Ordering::Release);
    HELD_TIER.store(0, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    crate::dino_motion::configure(DinoMotionSettings { enabled: false, ..DinoMotionSettings::default() });
}

/// Handles `arkmods spellbook <arg>` from the server.
pub fn on_message(arg: &str) {
    let Some(msg) = decode_server_msg(arg) else {
        crate::log(&format!("spellbook: bad message '{arg}'"));
        return;
    };
    let now = now_ms();
    let mut toggle_motion = None;
    let mut show_for_motion = None;
    let mut disc_for_motion = None;

    with(|st| {
        match msg {
            SpellBookMsg::Config { enabled, book_name, direction, engram_level, engram_points, cooldown_secs, max_stored } => {
                let changed = st.enabled != enabled;
                st.enabled = enabled;
                st.cfg.enabled = enabled;
                st.cfg.book_name = book_name.clone();
                st.cfg.glyph.direction = direction;
                st.cfg.engram_level = engram_level;
                st.cfg.engram_points = engram_points;
                st.cfg.rules.cast_cooldown_secs = cooldown_secs;
                st.cfg.rules.book_slots[0] = max_stored;
                if st.local_override.is_none() {
                    st.model.book_name = book_name;
                    st.model.direction = to_ui_dir(direction);
                }
                st.model.max_capacity = max_stored;
                if !enabled {
                    st.open = false;
                    st.wheel_open = false;
                    st.rmb_down_at = None;
                    st.local_aim_rune = None;
                    st.remote_aims.clear();
                    st.others_holding.clear();
                }
                if changed {
                    toggle_motion = Some(enabled);
                    if enabled {
                        st.pending_wire.push("spellbook list".into());
                    }
                }
            }
            SpellBookMsg::ListReset { slots, tier } => {
                st.model.max_capacity = slots;
                st.model.book_tier = tier;
                st.model.entries.clear();
                st.model.total_stored = 0;
                st.model.selected = 0;
            }
            SpellBookMsg::ListAdd(v) => {
                for w in &v {
                    st.model.entries.push(wire_to_entry(w));
                }
                st.model.total_stored = st.model.entries.iter().filter(|e| e.in_book).count();
                ensure_valid_selected_slot(st);
            }
            SpellBookMsg::ListDel(sid) => {
                for e in st.model.entries.iter_mut().filter(|e| e.spell_id == sid) {
                    e.in_book = false;
                }
                st.model.total_stored = st.model.entries.iter().filter(|e| e.in_book).count();
                ensure_valid_selected_slot(st);
            }
            SpellBookMsg::Discover { dino, progress, paused, show_id } => {
                if st.active_casts.iter().any(|c| c.show.is_local_player && (c.show.show_id == show_id || c.show.dino_id == dino)) {
                    held_mesh::learned(progress);
                }
                disc_for_motion = Some((show_id, progress, paused));
                for c in st.active_casts.iter_mut().filter(|c| c.show.show_id == show_id || c.show.dino_id == dino) {
                    c.discover_progress = Some(progress);
                    c.paused = paused;
                }
                if progress >= 1.0 {
                    st.discover_hud_text.clear();
                    st.discover_hud_until = None;
                } else {
                    st.discover_hud_text = if paused {
                        "Discovery paused".into()
                    } else {
                        format!("Discovering {:.0}%", progress * 100.0)
                    };
                    st.discover_hud_until = Some(Instant::now() + Duration::from_secs(2));
                }
            }
            SpellBookMsg::Fx(fx) => {
                let cue = st.local_override.as_ref().unwrap_or(&st.cfg).sounds.cast_sound.clone();
                st.pending_sounds.push((fx.pos, cue, 1.0, 1.0));
                st.active_casts.push(ActiveCastFx::from_wire(&fx, now));
                while st.active_casts.len() > MAX_ACTIVE_CASTS {
                    st.active_casts.remove(0);
                }
            }
            SpellBookMsg::Show(ev) => {
                // The holder's own casts move their hands and book; a cancel names only the show.
                let own = ev.is_local_player || st.active_casts.iter().any(|c| c.show.show_id == ev.show_id && c.show.is_local_player);
                if own {
                    held_mesh::perform(match ev.action {
                        CastAction::DiscoverStart => Some((held_mesh::ActKind::Learn, ev.duration_ms)),
                        CastAction::DiscoverComplete => Some((held_mesh::ActKind::Finish, ev.duration_ms)),
                        CastAction::Reclaim => Some((held_mesh::ActKind::Store, ev.duration_ms)),
                        CastAction::Deploy => Some((held_mesh::ActKind::Place, ev.duration_ms)),
                        CastAction::Cancel => None,
                    });
                }
                match ev.action {
                    CastAction::Cancel => {
                        st.active_casts.retain(|c| c.show.show_id != ev.show_id);
                    }
                    CastAction::DiscoverComplete => {
                        if let Some(c) = st.active_casts.iter_mut().find(|c| c.show.show_id == ev.show_id) {
                            c.show.action = CastAction::DiscoverComplete;
                            c.started_ms = now;
                            c.show.duration_ms = ev.duration_ms.max(1_200);
                            c.discover_progress = None;
                        } else {
                            st.active_casts.push(ActiveCastFx::from_show(&ev, now));
                        }
                        st.discover_hud_text.clear();
                        st.discover_hud_until = None;
                    }
                    CastAction::Deploy | CastAction::Reclaim | CastAction::DiscoverStart => {
                        st.active_casts.retain(|c| c.show.show_id != ev.show_id);
                        st.active_casts.push(ActiveCastFx::from_show(&ev, now));
                        while st.active_casts.len() > MAX_ACTIVE_CASTS {
                            st.active_casts.remove(0);
                        }
                    }
                }
                show_for_motion = Some(ev);
            }
            SpellBookMsg::Held { player_id, tier } => {
                if tier == 0 {
                    st.others_holding.remove(&player_id);
                } else {
                    st.others_holding.insert(player_id, tier);
                }
            }
            SpellBookMsg::Aim(aim) => {
                if aim.caster_id != 0 {
                    if aim.species_class.is_empty() && !aim.unknown {
                        st.remote_aims.remove(&aim.caster_id);
                    } else {
                        st.remote_aims.insert(aim.caster_id, (aim, Instant::now()));
                    }
                }
            }
            SpellBookMsg::Result { ok, text } => {
                st.model.status_hint = text.clone();
                if !ok && text.contains("Clear a slot") {
                    // Jon asked for plain text with NO background box when slots are full.
                    st.discover_hud_text = "Clear a slot in your dino book".into();
                    st.discover_hud_until = Some(Instant::now() + Duration::from_secs(4));
                } else {
                    crate::hud::activity::push_local(
                        crate::hud::activity::ActivityKind::Mod,
                        if ok { crate::hud::activity::ActivityState::Done } else { crate::hud::activity::ActivityState::Warn },
                        3_500,
                        &text,
                    );
                }
            }
        }
        ACTIVE.store(st.enabled || !st.active_casts.is_empty() || !st.remote_aims.is_empty(), Ordering::Release);
    });

    if let Some(on) = toggle_motion {
        sync_motion_enabled(on);
    }
    if let Some(ev) = show_for_motion {
        crate::dino_motion::on_show(&ev);
    }
    if let Some((show_id, progress, paused)) = disc_for_motion {
        crate::dino_motion::on_discover_progress(show_id, progress, paused);
    }
}

/// Drains outbound `arkmods spellbook ...` wire messages to the server on the game tick.
pub fn tick(mut send: impl FnMut(&str)) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let now = Instant::now();
    let msgs = with(|st| {
        poll_local_settings(st, now);
        std::mem::take(&mut st.pending_wire)
    });
    for m in msgs {
        send(&m);
    }
}

fn apply_book_action(st: &mut State, action: BookAction) -> bool {
    match action {
        BookAction::None => false,
        BookAction::SelectTab(tab) => {
            st.model.tab = tab;
            st.model.selected = 0;
            true
        }
        BookAction::SelectRow(row) => {
            let n = st.model.filtered_indices().len();
            if row < n {
                st.model.selected = row;
                true
            } else {
                false
            }
        }
        BookAction::Step(delta) => {
            let n = st.model.filtered_indices().len();
            if n == 0 {
                return false;
            }
            let next = (st.model.selected as isize + delta).clamp(0, n as isize - 1) as usize;
            st.model.selected = next;
            true
        }
        BookAction::Summon => {
            let filtered = st.model.filtered_indices();
            if let Some(&idx) = filtered.get(st.model.selected)
                && let Some(entry) = st.model.entries.get(idx)
                && entry.in_book
            {
                st.selected_slot_id = entry.spell_id;
                let cmd = encode_client_cast(entry.spell_id, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0);
                st.pending_wire.push(cmd);
                st.open = false;
                return true;
            }
            false
        }
    }
}

fn route_message(st: &mut State, msg: u32, wparam: usize, lparam: isize, can_open: bool, held_tier: u8) -> bool {
    let is_key = matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_CHAR);
    let is_mouse = matches!(
        msg,
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEWHEEL | WM_INPUT
    );
    if !st.enabled || (!is_key && !is_mouse) {
        return false;
    }
    // F7 toggles the full Layout B Dino Book from anywhere in-world.
    if msg == WM_KEYDOWN && wparam == VK_F7 && ((lparam >> 30) & 1 == 0) && (can_open || st.open) {
        st.open = !st.open;
        st.wheel_open = false;
        st.rmb_down_at = None;
        if st.open {
            st.cursor_px = seed_cursor(st.last_clip);
            st.pending_wire.push("spellbook list".into());
        }
        return true;
    }
    // Open book pages consume keyboard AND mouse navigation so clicks never punch or spin the camera.
    if st.open {
        match msg {
            WM_MOUSEMOVE => {
                st.cursor_px = client_to_clip(lparam, st.last_clip);
                return true;
            }
            WM_LBUTTONDOWN => {
                st.cursor_px = client_to_clip(lparam, st.last_clip);
                let action = hit_test(&st.model, st.last_clip[0], st.last_clip[1], st.cursor_px[0], st.cursor_px[1]);
                let _ = apply_book_action(st, action);
                return true;
            }
            WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => return true,
            WM_MOUSEWHEEL => {
                let delta = ((wparam >> 16) & 0xFFFF) as u16 as i16;
                let step = if delta > 0 { -1 } else if delta < 0 { 1 } else { 0 };
                if step != 0 {
                    let _ = apply_book_action(st, BookAction::Step(step));
                }
                return true;
            }
            WM_INPUT => return crate::ue::raw_mouse_delta(lparam).is_some(),
            WM_KEYUP => {
                return matches!(wparam, VK_F7 | VK_ESCAPE | VK_RETURN | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_TAB | VK_BACK);
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(wparam as u32)
                    && !ch.is_control()
                    && st.model.search.len() < 40
                {
                    st.model.search.push(ch);
                    st.model.selected = 0;
                    return true;
                }
                return false;
            }
            WM_KEYDOWN => {
                return match wparam {
                    VK_ESCAPE => {
                        st.open = false;
                        true
                    }
                    VK_BACK => {
                        st.model.search.pop();
                        st.model.selected = 0;
                        true
                    }
                    VK_TAB => {
                        let idx = BookTab::ALL.iter().position(|&t| t == st.model.tab).unwrap_or(0);
                        let _ = apply_book_action(st, BookAction::SelectTab(BookTab::ALL[(idx + 1) % BookTab::ALL.len()]));
                        true
                    }
                    VK_UP | VK_LEFT => {
                        let _ = apply_book_action(st, BookAction::Step(-1));
                        true
                    }
                    VK_DOWN | VK_RIGHT => {
                        let _ = apply_book_action(st, BookAction::Step(1));
                        true
                    }
                    VK_RETURN => {
                        let _ = apply_book_action(st, BookAction::Summon);
                        true
                    }
                    _ => false,
                };
            }
            _ => return false,
        }
    }

    // Book-in-hand mouse controls (only when holding a Dino Book in-world).
    if !can_open || held_tier == 0 {
        st.rmb_down_at = None;
        st.wheel_open = false;
        return false;
    }
    match msg {
        WM_KEYDOWN if wparam == VK_ESCAPE && (st.wheel_open || st.rmb_down_at.is_some()) => {
            st.wheel_open = false;
            st.rmb_down_at = None;
            st.wheel_hovered = None;
            true
        }
        WM_LBUTTONDOWN => {
            if let Some(BookAimHit::Dino { dino_key, .. }) = st.last_aim_hit.as_ref() {
                st.pending_wire.push(encode_client_take(*dino_key));
            }
            true
        }
        WM_LBUTTONUP => true,
        WM_RBUTTONDOWN => {
            st.rmb_down_at = Some(Instant::now());
            st.wheel_open = false;
            st.wheel_cursor = [0.0, 0.0];
            st.wheel_hovered = None;
            true
        }
        WM_INPUT if st.rmb_down_at.is_some() => {
            let held_ms = st.rmb_down_at.map_or(0, |t| t.elapsed().as_millis() as u64);
            if held_ms >= RMB_WHEEL_HOLD_MS {
                st.wheel_open = true;
                if let Some((dx, dy)) = crate::ue::raw_mouse_delta(lparam) {
                    st.wheel_cursor[0] = (st.wheel_cursor[0] + dx as f32 * MOUSE_TO_PX).clamp(-320.0, 320.0);
                    st.wheel_cursor[1] = (st.wheel_cursor[1] + dy as f32 * MOUSE_TO_PX).clamp(-320.0, 320.0);
                    st.wheel_hovered = slot_wheel_hover(st.wheel_cursor[0], st.wheel_cursor[1], st.model.max_capacity.max(1));
                }
                return true;
            }
            false
        }
        WM_RBUTTONUP => {
            let was_wheel = st.wheel_open
                || st.rmb_down_at.is_some_and(|t| t.elapsed().as_millis() as u64 >= RMB_WHEEL_HOLD_MS);
            let hovered = st.wheel_hovered;
            st.rmb_down_at = None;
            st.wheel_open = false;
            st.wheel_hovered = None;
            if was_wheel {
                if let Some(slot_idx) = hovered {
                    let carried: Vec<u64> = st.model.entries.iter().filter(|e| e.in_book).map(|e| e.spell_id).collect();
                    if let Some(&id) = carried.get(slot_idx) {
                        st.selected_slot_id = id;
                    }
                }
            } else {
                ensure_valid_selected_slot(st);
                if st.selected_slot_id != 0 {
                    let (pos, normal, yaw) = match st.last_aim_hit.as_ref() {
                        Some(BookAimHit::Ground { pos, normal, yaw_deg }) => (*pos, *normal, *yaw_deg),
                        _ => ([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0),
                    };
                    st.pending_wire.push(encode_client_cast(st.selected_slot_id, pos, normal, yaw));
                }
            }
            true
        }
        _ => false,
    }
}

/// Optional test-rig input hook (`exe_dir()/spellbook-test.cmd`, deleted immediately when read)
/// so isolated hidden-desktop playtests (where `GetForegroundWindow()` returns `0`) drive the
/// exact same `route_message` code paths as a focused player window. Zero cost when absent.
fn poll_test_rig_cmd(st: &mut State, held_tier: u8) {
    let p = crate::exe_dir().join("spellbook-test.cmd");
    let Ok(raw) = std::fs::read_to_string(&p) else { return };
    let _ = std::fs::remove_file(&p);
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mut parts = line.split_whitespace();
        let verb = parts.next().unwrap_or("");
        match verb {
            "f7" => {
                let _ = route_message(st, WM_KEYDOWN, VK_F7, 0, true, held_tier);
            }
            "close" => {
                st.open = false;
                st.wheel_open = false;
                st.rmb_down_at = None;
            }
            "click" => {
                if let (Some(xs), Some(ys)) = (parts.next(), parts.next())
                    && let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>())
                {
                    st.cursor_px = [x, y];
                    let action = hit_test(&st.model, st.last_clip[0], st.last_clip[1], x, y);
                    crate::log(&format!("spellbook: test-rig click ({x:.0},{y:.0}) -> {action:?}"));
                    let _ = apply_book_action(st, action);
                }
            }
            "move" => {
                if let (Some(xs), Some(ys)) = (parts.next(), parts.next())
                    && let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>())
                {
                    st.cursor_px = [x, y];
                }
            }
            "tab" => {
                if let Some(name) = parts.next()
                    && let Some(tab) = BookTab::ALL.iter().copied().find(|t| t.label().eq_ignore_ascii_case(name))
                {
                    let _ = apply_book_action(st, BookAction::SelectTab(tab));
                }
            }
            "row" => {
                if let Some(n) = parts.next().and_then(|s| s.parse::<usize>().ok()) {
                    let _ = apply_book_action(st, BookAction::SelectRow(n));
                }
            }
            "summon" => {
                let _ = apply_book_action(st, BookAction::Summon);
            }
            "lmb" => {
                let _ = route_message(st, WM_LBUTTONDOWN, 0, 0, true, held_tier.max(1));
                let _ = route_message(st, WM_LBUTTONUP, 0, 0, true, held_tier.max(1));
            }
            "rmb" => {
                let _ = route_message(st, WM_RBUTTONDOWN, 0, 0, true, held_tier.max(1));
                let _ = route_message(st, WM_RBUTTONUP, 0, 0, true, held_tier.max(1));
            }
            "wheel" => {
                st.wheel_open = true;
                st.wheel_hovered = parts.next().and_then(|s| s.parse::<usize>().ok());
            }
            "wheel-close" => {
                st.wheel_open = false;
                st.rmb_down_at = None;
                st.wheel_hovered = None;
            }
            "status" => {
                let sel_cls = st
                    .model
                    .filtered_indices()
                    .get(st.model.selected)
                    .and_then(|&i| st.model.entries.get(i))
                    .map(|e| e.species_class.as_str())
                    .unwrap_or("");
                crate::log(&format!(
                    "spellbook: state open={} tab={} sel={} entries={} stored={} cap={} held={} wheel={} portrait={} cls={} clip={:.0}x{:.0} aim={:?}",
                    st.open,
                    st.model.tab.label(),
                    st.model.selected,
                    st.model.entries.len(),
                    st.model.total_stored,
                    st.model.max_capacity,
                    held_tier,
                    st.wheel_open,
                    st.model.portrait.map_or(0, |t| t.native_res()),
                    sel_cls,
                    st.last_clip[0],
                    st.last_clip[1],
                    st.local_aim_rune.as_ref().map(|a| (a.unknown, a.yaw_deg, a.pos)),
                ));
            }
            _ => {}
        }
    }
}

/// Handles `F7` book pages (keyboard + mouse) plus held-book clicks (left = discover/reclaim,
/// right = deploy, hold right = radial slot picker wheel).
pub fn takes_window_message(msg: u32, wparam: usize, lparam: isize) -> bool {
    if !ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let is_key = matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_CHAR);
    let is_mouse = matches!(
        msg,
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MOUSEWHEEL | WM_INPUT
    );
    if !is_key && !is_mouse {
        return false;
    }
    let can_open = CAN_OPEN.load(Ordering::Acquire) && crate::ue::ark_has_focus();
    let held_tier = HELD_TIER.load(Ordering::Acquire);
    with(|st| route_message(st, msg, wparam, lparam, can_open, held_tier))
}

fn update_aim_rune(st: &mut State, pc: *mut c_void, held_tier: u8, now_inst: Instant) {
    if held_tier == 0 || st.open {
        st.last_aim_hit = None;
        st.local_aim_rune = None;
        if st.sent_aim_active {
            st.pending_wire.push(encode_client_aim_clear());
            st.sent_aim_active = false;
        }
        return;
    }
    let hit = crate::pings::trace_book_aim(pc, AIM_TRACE_RANGE_CM);
    let next_rune = match hit.as_ref() {
        Some(BookAimHit::Dino { dino_key, pos, normal, yaw_deg, species_class, level, is_shiny, is_tribe_or_own }) if *is_tribe_or_own => {
            let discovered = st.model.entries.iter().any(|e| e.spell_id == *dino_key);
            if discovered {
                Some(WireAimRune {
                    caster_id: 0,
                    unknown: false,
                    progress: 1.0,
                    species_class: species_class.clone(),
                    stage: stage_for_level(*level),
                    shiny: *is_shiny,
                    pos: *pos,
                    normal: *normal,
                    yaw_deg: *yaw_deg,
                    radius_uu: 220.0 * st.cfg.glyph.scale.clamp(0.4, 3.0),
                })
            } else {
                let active_p = st.active_casts.iter().find(|c| c.show.dino_id == *dino_key).map_or(0.0, |c| c.discover_progress.unwrap_or(0.0));
                Some(WireAimRune {
                    caster_id: 0,
                    unknown: true,
                    progress: active_p,
                    species_class: String::new(),
                    stage: 1,
                    shiny: false,
                    pos: *pos,
                    normal: *normal,
                    yaw_deg: *yaw_deg,
                    radius_uu: 210.0 * st.cfg.glyph.scale.clamp(0.4, 3.0),
                })
            }
        }
        Some(BookAimHit::Ground { pos, normal, yaw_deg }) => {
            ensure_valid_selected_slot(st);
            st.model.entries.iter().find(|e| e.in_book && e.spell_id == st.selected_slot_id).map(|e| WireAimRune {
                caster_id: 0,
                unknown: false,
                progress: 1.0,
                species_class: e.species_class.clone(),
                stage: stage_for_level(e.level),
                shiny: e.is_shiny,
                pos: *pos,
                normal: *normal,
                yaw_deg: *yaw_deg,
                radius_uu: DEPLOY_SEAL_RADIUS_UU * st.cfg.glyph.scale.clamp(0.4, 3.0),
            })
        }
        _ => None,
    };
    st.last_aim_hit = hit;
    if let Some(ref aim) = next_rune {
        let moved = (0..3).map(|i| (aim.pos[i] - st.last_aim_sent_pos[i]).powi(2)).sum::<f32>().sqrt() > 25.0;
        let stale = st.last_aim_sent_at.is_none_or(|t| now_inst.duration_since(t) >= AIM_SEND_INTERVAL);
        if stale && (moved || !st.sent_aim_active) {
            st.pending_wire.push(encode_client_aim(aim));
            st.last_aim_sent_at = Some(now_inst);
            st.last_aim_sent_pos = aim.pos;
            st.sent_aim_active = true;
        }
    } else if st.sent_aim_active {
        st.pending_wire.push(encode_client_aim_clear());
        st.sent_aim_active = false;
    }
    st.local_aim_rune = next_rune;
}

/// The holder's eye and camera (forward, right, up).
fn eye_basis(pc: *mut c_void) -> Option<([f32; 3], [[f32; 3]; 3])> {
    let at = player_location(pc)?;
    let rotation: [f32; 3] = unsafe { read(pc, AController_ControlRotation) };
    let [pitch, yaw] = [rotation[0], rotation[1]].map(|v| if v.is_finite() { v.to_radians() } else { 0.0 });
    let (sp, cp) = pitch.sin_cos();
    let (sy, cy) = yaw.sin_cos();
    let basis = [[cp * cy, cp * sy, sp], [-sy, cy, 0.0], [-sp * cy, -sp * sy, cp]];
    Some(([at[0], at[1], at[2] + EYE_ABOVE_CENTRE_UU], basis))
}

/// A camera-centimetre point (forward, right, up) in the world.
fn world_of(eye: [f32; 3], basis: [[f32; 3]; 3], view: [f32; 3]) -> [f32; 3] {
    core::array::from_fn(|i| eye[i] + basis[0][i] * view[0] + basis[1][i] * view[1] + basis[2][i] * view[2])
}

/// The light of the holder's running act: off the open pages, in the casting palm, out of the snap.
fn hand_motes(pc: *mut c_void, color: [f32; 3], reading: Option<[f32; 3]>, time_s: f32) -> Option<Motes> {
    let light = ::dino_motion::spell_book::book_light(held_mesh::current_act()?);
    let (eye, basis) = eye_basis(pc)?;
    let [_, right, up] = basis;
    let stage = MoteStage::Hands {
        right,
        up,
        palm: world_of(eye, basis, light.palm),
        ahead: basis[0],
        open: light.open,
        channel: light.channel,
        cast: light.cast,
        snap: light.snap,
        reading,
    };
    Some(Motes { stage, pos: world_of(eye, basis, light.pages), radius_uu: 10.0, color, seed: 3, time_s })
}

/// Called every `AShooterHUD::DrawHUD`.
pub fn draw_on_hud(ctx: &CanvasCtx, pc: *mut c_void) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let has_pc = GamePtr::<c_void>::from_ptr(pc).is_some();
    let in_world = has_pc && crate::livemods::speaks() && crate::pings::wheel_blocked(pc).is_none();
    CAN_OPEN.store(in_world, Ordering::Release);
    let now = now_ms();
    let now_inst = Instant::now();

    if has_pc && crate::dino_motion::is_active() {
        crate::dino_motion::audio_win::flush_world_cues(pc);
    }

    with(|st| {
        st.last_clip = [ctx.clip_x, ctx.clip_y];
        let held_tier = if in_world && st.enabled {
            held_book_tier(pc, &st.cfg.item_class).unwrap_or(0)
        } else {
            0
        };
        HELD_TIER.store(held_tier, Ordering::Release);
        if held_tier > 0 {
            held_mesh::apply(pc, &mut st.worn_book);
        }
        if has_pc && in_world {
            st.others.apply(pc, &st.others_holding);
        }

        if st.enabled {
            poll_test_rig_cmd(st, held_tier);
        }

        // Open radial slot picker automatically if player has held RMB past 250 ms.
        if held_tier > 0 && st.rmb_down_at.is_some_and(|t| t.elapsed().as_millis() as u64 >= RMB_WHEEL_HOLD_MS) {
            st.wheel_open = true;
        }

        if in_world && st.enabled {
            update_aim_rune(st, pc, held_tier, now_inst);
        } else {
            st.local_aim_rune = None;
            st.last_aim_hit = None;
        }

        let sound_cfg = st.local_override.as_ref().unwrap_or(&st.cfg).sounds.clone();
        for (pos, cue, vol, pitch) in st.pending_sounds.drain(..) {
            if has_pc {
                play_spatial_sound(pc, pos, &cue, &sound_cfg, vol, pitch);
            }
        }

        // Fill fallback 5 m ahead point for book-UI Enter summons.
        if has_pc
            && let Some(ppos) = player_location(pc)
        {
            let rotation: [f32; 3] = unsafe { read(pc, AController_ControlRotation) };
            let yaw = if rotation[1].is_finite() { rotation[1] } else { 0.0 };
            let (sy, cy) = yaw.to_radians().sin_cos();
            let target = [ppos[0] + cy * 500.0, ppos[1] + sy * 500.0, ppos[2] - 90.0];
            let facing = (yaw + 360.0) % 360.0 - 180.0;
            for m in &mut st.pending_wire {
                if m.contains("|0.0,0.0,0.0|") {
                    let aimed = m.replace("|0.0,0.0,0.0|", &format!("|{:.1},{:.1},{:.1}|", target[0], target[1], target[2]));
                    *m = aimed.rsplit_once('|').map_or(aimed.clone(), |(head, _)| format!("{head}|{facing:.1}"));
                }
            }
        }

        st.remote_aims.retain(|_, (_, at)| now_inst.duration_since(*at) < REMOTE_AIM_TTL);

        let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
        let time_s = now as f32 * 0.001;
        let mut wanted = Vec::new();
        if let Some(ref aim) = st.local_aim_rune {
            wanted.push(aim_seal((1, 0), aim, time_s, 0.8));
        }
        for (caster, (aim, _)) in &st.remote_aims {
            wanted.push(aim_seal((2, *caster), aim, time_s, 0.6));
        }
        if !st.active_casts.is_empty() {
            let eff = st.local_override.as_ref().unwrap_or(&st.cfg);
            let cues = cast_seals(&mut st.active_casts, now, eff.glyph.scale, &mut wanted);
            if has_pc {
                for cue in cues {
                    match cue {
                        TriggeredCue::Emitter { pos, rot, path, scale } => {
                            spawn_emitter_at_location(pc, path, pos, rot, scale);
                        }
                        TriggeredCue::Sound { pos, path, volume, pitch } => {
                            play_spatial_sound(pc, pos, path, &sound_cfg, volume, pitch);
                        }
                    }
                }
            }
        }
        if has_pc {
            st.seals.sync(pc, &wanted);
        }
        if let Some(vp) = ctx.view_projection_matrix() {
            // Light in the world is hidden by what stands in front of it; the holder's own hands are not.
            let sight = if has_pc { crate::pings::sight(pc) } else { None };
            let seen = |p: [f32; 3]| sight.as_ref().is_none_or(|sees| sees(p));
            // About where the held book is: ahead of and below the eye, a little right.
            let book = if has_pc { eye_basis(pc).map(|(eye, basis)| world_of(eye, basis, [34.0, 11.0, -9.0])) } else { None };
            if let (Some(aim), Some(from)) = (&st.local_aim_rune, book) {
                let seal = aim_seal((1, 0), aim, time_s, 1.0);
                let color = if aim.unknown { [0.6, 0.5, 1.0] } else { seal.color.map(|v| v.powf(1.0 / 2.2)) };
                let stage = MoteStage::Aim { from };
                draw_motes(&mut list, &Motes { stage, pos: aim.pos, radius_uu: seal.radius_uu, color, seed: 1, time_s }, vp, &seen);
            }
            let scale = st.local_override.as_ref().unwrap_or(&st.cfg).glyph.scale;
            for motes in cast_motes(&st.active_casts, now, scale, book) {
                draw_motes(&mut list, &motes, vp, &seen);
            }
            // The holder's own learn draws what it reads from the dino into the pages.
            let reading = st.active_casts.iter().find(|c| c.show.is_local_player && c.show.action == CastAction::DiscoverStart);
            let reading = reading.map(|c| [c.show.target_pos[0], c.show.target_pos[1], c.show.target_pos[2] + 120.0]);
            if has_pc && let Some(motes) = hand_motes(pc, [0.35, 0.8, 1.0], reading, time_s) {
                draw_motes(&mut list, &motes, vp, &|_| true);
            }
        }

        if st.wheel_open && held_tier > 0 && !st.open {
            let carried: Vec<&SpellEntry> = st.model.entries.iter().filter(|e| e.in_book).collect();
            draw_slot_wheel(
                &mut list,
                &carried,
                st.selected_slot_id,
                st.wheel_hovered,
                held_tier,
                st.model.max_capacity.max(1),
                time_s,
            );
        }

        if let Some(until) = st.discover_hud_until {
            if now_inst >= until {
                st.discover_hud_until = None;
                st.discover_hud_text.clear();
            } else if !st.open && !st.discover_hud_text.is_empty() {
                let col = if st.discover_hud_text.contains("Clear a slot") {
                    Color::hex(0xFFE08A, 1.0)
                } else {
                    Color::hex(0xE8FAFF, 1.0)
                };
                draw_hud_notice(&mut list, &st.discover_hud_text, 0.72, col);
            }
        }

        if st.open {
            if has_pc && unsafe { crate::map::is_ark_ui_consuming_input(pc) } {
                st.open = false;
            } else {
                st.model.anim_time_s = time_s;
                st.model.portrait = if has_pc {
                    let filtered = st.model.filtered_indices();
                    let at = st.model.selected.min(filtered.len().saturating_sub(1));
                    filtered
                        .get(at)
                        .and_then(|&i| st.model.entries.get(i))
                        .and_then(resolve_entry_portrait)
                } else {
                    None
                };
                draw_book(&mut list, &st.model);
                draw_cursor(&mut list, st.cursor_px[0], st.cursor_px[1]);
            }
        }
        if !list.cmds.is_empty() {
            ctx.submit_draw_list(&list);
        }
        ACTIVE.store(st.enabled || !st.active_casts.is_empty() || !st.remote_aims.is_empty(), Ordering::Release);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Both tests exercise the process-global `STATE` singleton; serialize them.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn server_messages_populate_slots_discovered_and_active_ground_rune() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        forget();
        on_message("cfg 1|Dino Book|runic_grimoire|15|8|1.50|3");
        on_message("lreset 5|2");
        on_message("ladd 1|Rex_Character_BP_C|Tyrannosaurus Rex|Cinderjaw|284|224|29|100|0|842|1,2,0,4,5,6|14|30000,1500,0,750,4200,310,38420,1920,2800,750,6000,500,108");
        on_message("fx 9|Rex_Character_BP_C|100.0,200.0,300.0|0.0,0.0,1.0|45.0|400.0|2500|runic_grimoire");
        with(|st| {
            assert!(st.enabled);
            assert_eq!((st.model.max_capacity, st.model.book_tier, st.model.total_stored), (5, 2, 1));
            assert_eq!(st.model.layout, PageLayout::Index);
            assert_eq!(st.model.tab, BookTab::Slots);
            assert!(st.model.entries[0].is_shiny);
            assert_eq!(st.selected_slot_id, 1);
            assert_eq!(st.active_casts.len(), 1);
            assert_eq!(st.pending_sounds.len(), 1);
        });
        on_message("ldel 1");
        with(|st| {
            assert_eq!((st.model.entries.len(), st.model.total_stored, st.selected_slot_id), (1, 0, 0));
        });
        on_message("res err|Clear a slot in your dino book");
        with(|st| assert_eq!(st.discover_hud_text, "Clear a slot in your dino book"));
        forget();
    }

    #[test]
    fn mouse_clicks_switch_tabs_select_rows_and_summon_from_f7_book() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        forget();
        on_message("cfg 1|Dino Book|runic_grimoire|15|8|1.50|3");
        on_message("lreset 5|2");
        on_message("ladd 1|Rex_Character_BP_C|Rex|Alpha|250|224|8|100|0|100|0,0,0,0,0,0|0|1000,100,0,100,100,100,1000,100,100,100,100,100,100");
        on_message("ladd 2|Dodo_Character_BP_C|Dodo|Pip|50|40|0|0|0|100|0,0,0,0,0,0|0|100,100,0,100,100,100,100,100,100,100,100,100,100");
        with(|st| {
            st.last_clip = [1920.0, 1080.0];
            assert!(route_message(st, WM_KEYDOWN, VK_F7, 0, true, 0));
            assert!(st.open);
            st.pending_wire.clear();
            let lp = |x: i16, y: i16| ((y as u16 as isize) << 16) | (x as u16 as isize);
            // Click Discovered tab (index 1: x=1087..1189, y=52..110).
            assert!(route_message(st, WM_LBUTTONDOWN, 0, lp(1135, 72), true, 0));
            assert_eq!(st.model.tab, BookTab::Discovered);
            // Click row 1 (Dodo, not carried in book).
            assert!(route_message(st, WM_LBUTTONDOWN, 0, lp(400, 350), true, 0));
            assert_eq!(st.model.selected, 1);
            // Click Summon on discovered-only Dodo -> no cast queued.
            assert!(route_message(st, WM_LBUTTONDOWN, 0, lp(1300, 930), true, 0));
            assert!(st.pending_wire.is_empty());
            // Click Slots tab -> resets selection to carried Rex (slot 0).
            assert!(route_message(st, WM_LBUTTONDOWN, 0, lp(1020, 72), true, 0));
            assert_eq!((st.model.tab, st.model.selected), (BookTab::Slots, 0));
            // Click Summon button -> queues cast and closes book.
            assert!(route_message(st, WM_LBUTTONDOWN, 0, lp(1300, 930), true, 0));
            assert!(!st.open);
            assert!(st.pending_wire.iter().any(|m| m.starts_with("spellbook cast 1|")));
        });
        forget();
    }
}
