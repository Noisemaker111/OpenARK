//! Client half of Dino Books (`ark-render`):
//! - Turns Ask 114's `dino_motion` (hands, camera, audio, `fx_timeline`) ON whenever Dino Books are
//!   enabled (`enabled == true`), and leaves zero cost while off (one atomic load).
//! - Detects which held Dino Book (`Metal`/`Fab`/`Tek`) is in the player's hands (`CurrentWeapon`).
//! - Handles book-in-hand clicks: left click = discover/reclaim (`spellbook take`), quick right
//!   click = deploy selected slot (`spellbook cast`), hold right click = radial slot wheel, F7 = open
//!   Layout B book (`Slots` & `Discovered` tabs).
//! - Renders the ground rune (`ark_ui::spell_book::rune`) under the holder's aim, relays it to
//!   nearby players, and runs active cast/discover ground runes + `fx_timeline` emitters/sounds.

pub mod world_fx;

use self::world_fx::{ActiveCastFx, MAX_ACTIVE_CASTS, TriggeredCue, draw_active_casts, draw_aim_rune, play_spatial_sound, spawn_emitter_at_location};
use ::ark_ui::color::Color;
use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::spell_book::pages::draw_book;
use ::ark_ui::spell_book::wheel::{draw_hud_notice, draw_slot_wheel, slot_wheel_hover};
use ::ark_ui::spell_book::{BookModel, BookTab, DinoStats, GlyphDirection, PageLayout, SpellEntry, Swatch};
use ark_contracts::dino_motion::{CastAction, DinoMotionSettings};
use ark_contracts::spell_book::{
    BOOK_ITEM_CLASSES, FLAG_BABY, FLAG_FAVORITE, FLAG_FEMALE, FLAG_IN_BOOK, FLAG_SHINY, SETTINGS_FILE,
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
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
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
}

impl Default for State {
    fn default() -> Self {
        Self {
            enabled: false,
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
        }
    }
}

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

/// Handles `F7` book pages plus held-book clicks (left = discover/reclaim, right = deploy,
/// hold right = radial slot picker wheel).
pub fn takes_window_message(msg: u32, wparam: usize, lparam: isize) -> bool {
    if !ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let is_key = matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_CHAR);
    let is_mouse = matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_INPUT);
    if !is_key && !is_mouse {
        return false;
    }
    let can_open = CAN_OPEN.load(Ordering::Acquire) && crate::ue::ark_has_focus();
    let held_tier = HELD_TIER.load(Ordering::Acquire);

    with(|st| {
        if !st.enabled {
            return false;
        }
        // F7 toggles the full Layout B Dino Book from anywhere in-world.
        if msg == WM_KEYDOWN && wparam == VK_F7 && ((lparam >> 30) & 1 == 0) && (can_open || st.open) {
            st.open = !st.open;
            st.wheel_open = false;
            st.rmb_down_at = None;
            if st.open {
                st.pending_wire.push("spellbook list".into());
            }
            return true;
        }
        // Open book pages eat keyboard navigation.
        if st.open {
            if !is_key {
                return false;
            }
            if msg == WM_KEYUP {
                return matches!(wparam, VK_F7 | VK_ESCAPE | VK_RETURN | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_TAB | VK_BACK);
            }
            if msg == WM_CHAR {
                if let Some(ch) = char::from_u32(wparam as u32) {
                    if !ch.is_control() && st.model.search.len() < 40 {
                        st.model.search.push(ch);
                        st.model.selected = 0;
                        return true;
                    }
                }
                return false;
            }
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
                    st.model.tab = BookTab::ALL[(idx + 1) % BookTab::ALL.len()];
                    st.model.selected = 0;
                    true
                }
                VK_UP | VK_LEFT => {
                    if st.model.selected > 0 {
                        st.model.selected -= 1;
                    }
                    true
                }
                VK_DOWN | VK_RIGHT => {
                    let n = st.model.filtered_indices().len();
                    if n > 0 && st.model.selected + 1 < n {
                        st.model.selected += 1;
                    }
                    true
                }
                VK_RETURN => {
                    let filtered = st.model.filtered_indices();
                    if let Some(&idx) = filtered.get(st.model.selected) {
                        if let Some(entry) = st.model.entries.get(idx) {
                            if entry.in_book {
                                st.selected_slot_id = entry.spell_id;
                                let cmd = encode_client_cast(entry.spell_id, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0);
                                st.pending_wire.push(cmd);
                                st.open = false;
                            }
                        }
                    }
                    true
                }
                _ => false,
            };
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
    })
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
                radius_uu: 260.0 * st.cfg.glyph.scale.clamp(0.4, 3.0),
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
        let held_tier = if in_world && st.enabled {
            held_book_tier(pc, &st.cfg.item_class).unwrap_or(0)
        } else {
            0
        };
        HELD_TIER.store(held_tier, Ordering::Release);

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
        if let Some(vp) = ctx.view_projection_matrix() {
            if let Some(ref aim) = st.local_aim_rune {
                draw_aim_rune(&mut list, aim, vp, time_s, 0.78);
            }
            for (aim, _) in st.remote_aims.values() {
                draw_aim_rune(&mut list, aim, vp, time_s, 0.68);
            }
            if !st.active_casts.is_empty() {
                let eff = st.local_override.as_ref().unwrap_or(&st.cfg);
                let cues = draw_active_casts(&mut list, &mut st.active_casts, vp, now, eff.glyph.scale);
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
                draw_book(&mut list, &st.model);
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

    #[test]
    fn server_messages_populate_slots_discovered_and_active_ground_rune() {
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
}
