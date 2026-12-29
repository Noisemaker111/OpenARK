//! Client half of Dino Books (`ark-render`):
//! - Turns Ask 114's `dino_motion` (hands, camera, audio, `fx_timeline`) ON whenever Dino Books are
//!   enabled (`enabled == true`), and leaves zero cost while off (one atomic load).
//! - Detects which held Dino Book (`Metal`/`Fab`/`Tek`) is in the player's hands (`CurrentWeapon`).
//! - Draws the dino and its numbers onto the two open pages of the book in the holder's hands
//!   (`ark_ui::spell_book::pages`). Left click = discover/reclaim (`spellbook take`), right click =
//!   set down the dino the pages show (`spellbook cast`), R = turn to the next dino.
//! - Renders the ground rune (`ark_ui::spell_book::rune`) under the holder's aim, relays it to
//!   nearby players, and runs active cast/discover ground runes + `fx_timeline` emitters/sounds.

pub(crate) mod held_mesh;
mod stand;
mod seals;
pub mod world_fx;

use self::world_fx::{ActiveCastFx, MAX_ACTIVE_CASTS, TriggeredCue, aim_seal, cast_motes, cast_seals, play_spatial_sound, spawn_emitter_at_location};
use ::ark_ui::color::Color;
use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::spell_book::motes::{MoteStage, Motes, draw_motes};
use ::ark_ui::spell_book::pages::{draw_card, draw_hud_notice, draw_pages};
use ::ark_ui::spell_book::{BookModel, GlyphDirection, SpellEntry, Swatch};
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
use dino_motion::spell_book::{BookAct, page_corners};
use game_toolkit::ptr::GamePtr;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const VK_R: usize = 0x52;

const LOCAL_RELOAD_POLL: Duration = Duration::from_millis(500);
const AIM_SEND_INTERVAL: Duration = Duration::from_millis(160);
const REMOTE_AIM_TTL: Duration = Duration::from_millis(1_400);
const AIM_TRACE_RANGE_CM: f32 = 2_800.0;

fn resolve_entry_portrait(entry: &SpellEntry, path: Option<&str>) -> Option<::ark_ui::draw_cmd::TextureRef> {
    let tex = crate::map::species_icon::texture(path.unwrap_or(&entry.species_class));
    (tex.native_res() != 0).then_some(tex)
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

/// A linear colour as a page shows it.
fn shown(linear: [f32; 4]) -> ::ark_ui::color::Color {
    let srgb = |v: f32| if v <= 0.003_130_8 { v.max(0.0) * 12.92 } else { 1.055 * v.min(1.0).powf(1.0 / 2.4) - 0.055 };
    ::ark_ui::color::Color::rgba(srgb(linear[0]), srgb(linear[1]), srgb(linear[2]), 1.0)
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
        favorite: w.flags & FLAG_FAVORITE != 0,
        in_book: w.flags & FLAG_IN_BOOK != 0,
        is_shiny: w.flags & FLAG_SHINY != 0,
        color_regions: w.color_ids.map(|id| (id != 0).then_some(Swatch { id, color: stand::color_of(id).map(shown) })),
        lines: w.lines.clone(),
    }
}

struct State {
    /// Each listed dino's class path.
    paths: HashMap<u64, String>,
    /// The shown dino's model on the left page.
    stand: stand::Stand,
    /// Panels beside pinged dinos this player or their tribe has learned.
    cards: Vec<Card>,
    worn_book: held_mesh::Worn,
    seals: seals::Seals,
    others: held_mesh::Others,
    others_holding: HashMap<u64, u8>,
    enabled: bool,
    cfg: SpellBookSettings,
    local_override: Option<SpellBookSettings>,
    local_mtime: Option<SystemTime>,
    last_local_check: Option<Instant>,
    model: BookModel,
    /// The dino the pages show, by spell id, so it stays put when the list changes under it.
    shown: u64,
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
    /// The page sound to play on the next frame, at this pitch.
    page_sound: Option<f32>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            cards: Vec::new(),
            enabled: false,
            worn_book: held_mesh::Worn::default(),
            seals: seals::Seals::default(),
            others: held_mesh::Others::default(),
            others_holding: HashMap::new(),
            cfg: SpellBookSettings::default(),
            local_override: None,
            local_mtime: None,
            last_local_check: None,
            model: BookModel {
                book_tier: 1,
                direction: GlyphDirection::RunicGrimoire,
                entries: Vec::new(),
                selected: 0,
                max_capacity: 3,
                anim_time_s: 0.0,
                turn: 1.0,
                icons: HashMap::new(),
                stand: None,
            },
            paths: HashMap::new(),
            stand: stand::Stand::default(),
            shown: 0,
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
            page_sound: None,
        }
    }
}

/// ARK's standing eye above the capsule's centre.
const EYE_ABOVE_CENTRE_UU: f32 = 64.0;
static STATE: Mutex<Option<State>> = Mutex::new(None);
static CAN_USE: AtomicBool = AtomicBool::new(false);
static HELD_TIER: AtomicU8 = AtomicU8::new(0);
/// The server has the books on, or a cast is still playing. Otherwise every hook exits on one load.
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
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
            st.model.direction = to_ui_dir(parsed.glyph.direction);
            st.local_override = Some(parsed);
            crate::log("spellbook: live-reloaded local spell-book.json tweaks");
        }
    }
}

pub fn forget() {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(st) = state.as_mut() {
        st.stand.rest();
    }
    *state = None;
    CAN_USE.store(false, Ordering::Release);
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
                    st.model.direction = to_ui_dir(direction);
                }
                st.model.max_capacity = max_stored;
                if !enabled {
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
                st.paths.clear();
                st.model.max_capacity = slots;
                st.model.book_tier = tier;
                st.model.entries.clear();
                st.model.selected = 0;
            }
            SpellBookMsg::ListAdd(v) => {
                for w in &v {
                    st.paths.insert(w.spell_id, w.species_path.clone());
                    st.model.entries.push(wire_to_entry(w));
                }
                st.model.settle(st.shown);
            }
            SpellBookMsg::ListDel(sid) => {
                for e in st.model.entries.iter_mut().filter(|e| e.spell_id == sid) {
                    e.in_book = false;
                }
                st.model.settle(st.shown);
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
                    // How far along it is shows round the dino; only a stop needs words.
                    st.discover_hud_text = if paused { "Discovery paused".into() } else { String::new() };
                    st.discover_hud_until = paused.then(|| Instant::now() + Duration::from_secs(2));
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
                if own && ev.action == CastAction::Scan {
                    st.page_sound = Some(1.6);
                } else if own {
                    held_mesh::perform(match ev.action {
                        CastAction::DiscoverStart => Some((held_mesh::ActKind::Learn, ev.duration_ms)),
                        CastAction::DiscoverComplete => Some((held_mesh::ActKind::Finish, ev.duration_ms)),
                        CastAction::Reclaim => Some((held_mesh::ActKind::Store, ev.duration_ms)),
                        CastAction::Deploy => Some((held_mesh::ActKind::Place, ev.duration_ms)),
                        CastAction::Cancel | CastAction::Scan => None,
                    });
                }
                match ev.action {
                    CastAction::Cancel => {
                        st.active_casts.retain(|c| c.show.show_id != ev.show_id);
                    }
                    CastAction::DiscoverComplete => {
                        if let Some(c) = st.active_casts.iter_mut().find(|c| c.show.show_id == ev.show_id) {
                            c.show.action = CastAction::DiscoverComplete;
                            c.paused = false;
                            c.started_ms = now;
                            c.show.duration_ms = ev.duration_ms.max(1_200);
                            c.discover_progress = None;
                        } else {
                            st.active_casts.push(ActiveCastFx::from_show(&ev, now));
                        }
                        st.discover_hud_text.clear();
                        st.discover_hud_until = None;
                    }
                    CastAction::Deploy | CastAction::Reclaim | CastAction::DiscoverStart | CastAction::Scan => {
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
            SpellBookMsg::Card { dino, title, sub, lines } => {
                // It stands as long as the viewer's ping of that dino does.
                if let Some(hint) = crate::pings::dino_ping_pos(dino) {
                    let lasts = Duration::from_secs(u64::from(crate::map::settings::snapshot().ping.duration_s));
                    st.cards.retain(|c| c.dino != dino);
                    st.cards.push(Card { dino, title, sub, lines, until: Instant::now() + lasts, hint, follow: None });
                    st.page_sound = Some(1.0);
                }
            }
            SpellBookMsg::Result { ok, text } => {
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
        ACTIVE.store(st.enabled || !st.active_casts.is_empty() || !st.remote_aims.is_empty() || !st.cards.is_empty(), Ordering::Release);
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

/// A learned dino's panel, as the server sent it for this viewer's book.
struct Card {
    dino: u64,
    title: String,
    sub: String,
    lines: Vec<::ark_ui::spell_book::Line>,
    until: Instant,
    /// Where it was pinged, to find it by.
    hint: [f32; 3],
    follow: Option<[i32; 2]>,
}

/// Draws each panel beside its dino where the dino stands now.
fn draw_cards(cards: &mut Vec<Card>, pc: *mut c_void, list: &mut DrawList, vp: &[[f32; 4]; 4], now: Instant) {
    cards.retain(|c| c.until > now);
    for c in cards {
        let Some((at, radius_uu, half_height_uu)) = crate::pings::dino_body(pc, c.dino, &mut c.follow, c.hint) else { continue };
        let bounds = crate::pings::CreatureBounds { radius_uu, half_height_uu };
        let Some(b) = crate::pings::project_creature_bracket(at, bounds, vp, list.clip_x, list.clip_y) else { continue };
        let fade = (c.until - now).as_secs_f32().min(1.0);
        draw_card(list, &c.title, &c.sub, &c.lines, [b.cx, b.cy, b.half_w, b.half_h], fade);
    }
}

/// The tier of the book in this player's hands, 0 without one.
pub fn held_tier() -> u8 {
    HELD_TIER.load(Ordering::Acquire)
}

/// Parses the default-OFF gate for Dino Books (`ARK_DINO_BOOKS`).
/// Returns `false` by default; opt in explicitly via `ARK_DINO_BOOKS=1`/`true`/`on`.
pub fn parse_dino_books_enabled(env_val: Option<&str>) -> bool {
    if let Some(v) = env_val {
        let t = v.trim();
        if t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on") {
            return true;
        }
    }
    false
}

/// Single runtime gate for the Dino Books client hooks, UI, and built-in mod staging.
///
/// OFF (`false`) by default. Opt in explicitly with `ARK_DINO_BOOKS=1` (or `true`/`on`).
pub fn dino_books_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| parse_dino_books_enabled(std::env::var("ARK_DINO_BOOKS").ok().as_deref()))
}

/// Whether the server runs the Dino Books and the client gate is enabled.
pub fn books_on() -> bool {
    dino_books_enabled() && with(|st| st.enabled)
}

/// Drains outbound `arkmods spellbook ...` wire messages to the server on the game tick.
pub fn tick(mut send: impl FnMut(&str)) {
    if !dino_books_enabled() || !ACTIVE.load(Ordering::Acquire) {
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

/// Turns to the next dino in the book.
fn turn_to_next(st: &mut State) {
    let Some(shown) = st.model.turn_to_next() else { return };
    st.shown = shown;
    held_mesh::turn_page();
    st.page_sound = Some(1.3);
}

fn route_message(st: &mut State, msg: u32, wparam: usize, lparam: isize, can_use: bool, held_tier: u8) -> bool {
    if !st.enabled || !can_use || held_tier == 0 {
        return false;
    }
    match msg {
        WM_KEYDOWN if wparam == VK_R => {
            // Bit 30: the key was already down, so this is Windows repeating it.
            if (lparam >> 30) & 1 == 0 {
                turn_to_next(st);
            }
            true
        }
        WM_KEYUP => wparam == VK_R,
        WM_LBUTTONDOWN => {
            if let Some(BookAimHit::Dino { dino_key, .. }) = st.last_aim_hit.as_ref() {
                st.pending_wire.push(encode_client_take(*dino_key));
            }
            true
        }
        WM_RBUTTONDOWN => {
            if let Some(id) = st.model.shown_carried().map(|e| e.spell_id) {
                let (pos, normal, yaw) = match st.last_aim_hit.as_ref() {
                    Some(BookAimHit::Ground { pos, normal, yaw_deg }) => (*pos, *normal, *yaw_deg),
                    _ => ([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0),
                };
                st.pending_wire.push(encode_client_cast(id, pos, normal, yaw));
            }
            true
        }
        WM_LBUTTONUP | WM_RBUTTONUP => true,
        _ => false,
    }
}

/// Optional test-rig input hook (`exe_dir()/spellbook-test.cmd`, deleted as soon as it is read) so
/// hidden-desktop playtests, where no window has the focus, drive the same `route_message` paths a
/// player does. Costs nothing when absent.
fn poll_test_rig_cmd(st: &mut State, held_tier: u8) {
    let p = crate::exe_dir().join("spellbook-test.cmd");
    let Ok(raw) = std::fs::read_to_string(&p) else { return };
    let _ = std::fs::remove_file(&p);
    for verb in raw.split_whitespace() {
        let mut press = |msg, key| {
            let _ = route_message(st, msg, key, 0, true, held_tier);
        };
        match verb {
            "next" => press(WM_KEYDOWN, VK_R),
            "lmb" => press(WM_LBUTTONDOWN, 0),
            "rmb" => press(WM_RBUTTONDOWN, 0),
            "status" => crate::log(&format!(
                "spellbook: held={held_tier} shown={}/{} cap={} pictures={} aim={:?}",
                st.model.selected,
                st.model.entries.len(),
                st.model.max_capacity,
                st.model.icons.len(),
                st.local_aim_rune.as_ref().map(|a| (a.unknown, a.yaw_deg, a.pos)),
            )),
            _ => {}
        }
    }
}

/// The held book's clicks (left = discover/reclaim, right = set down) and R (next dino).
pub fn takes_window_message(msg: u32, wparam: usize, lparam: isize) -> bool {
    if !dino_books_enabled() || !ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    if !matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP) {
        return false;
    }
    let can_use = CAN_USE.load(Ordering::Acquire) && crate::ue::ark_has_focus();
    let held_tier = HELD_TIER.load(Ordering::Acquire);
    with(|st| route_message(st, msg, wparam, lparam, can_use, held_tier))
}

fn update_aim_rune(st: &mut State, pc: *mut c_void, held_tier: u8, now_inst: Instant) {
    if held_tier == 0 {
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
            st.model.shown_carried().map(|e| WireAimRune {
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
    // A book only being read gives off nothing: motes would cross its pages.
    let act = held_mesh::current_act().filter(|a| !matches!(a, BookAct::Read { .. }))?;
    let light = ::dino_motion::spell_book::book_light(act);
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

/// A world point on screen; `None` behind the eye.
fn on_screen(m: &[[f32; 4]; 4], clip: [f32; 2], p: [f32; 3]) -> Option<[f32; 2]> {
    let at = |c: usize| p[0] * m[0][c] + p[1] * m[1][c] + p[2] * m[2][c] + m[3][c];
    let w = at(3);
    (w > 1.0).then(|| [(at(0) / w * 0.5 + 0.5) * clip[0], (0.5 - at(1) / w * 0.5) * clip[1]])
}

/// Writes the two pages onto the book where it is this frame.
fn draw_held_pages(st: &mut State, pc: *mut c_void, list: &mut DrawList, vp: &[[f32; 4]; 4], time_s: f32) {
    let Some(at) = held_mesh::current_act().and_then(page_corners) else { return };
    let clip = [list.clip_x, list.clip_y];
    let quad = |page: [[f32; 3]; 4]| {
        let mut screen = [[0.0; 2]; 4];
        for (to, from) in screen.iter_mut().zip(page) {
            *to = on_screen(vp, clip, st.worn_book.world_of(from)?)?;
        }
        Some(screen)
    };
    let (Some(left), Some(right)) = (quad(at.left), quad(at.right)) else { return };
    let n = st.model.entries.len();
    st.model.turn = at.turn;
    st.model.anim_time_s = time_s;
    // The boxes picture every carried dino and the pages the shown one and the one a leaf leaves.
    st.model.icons = st
        .model
        .entries
        .iter()
        .enumerate()
        .filter(|(i, e)| e.in_book || *i == st.model.selected || (at.turn < 1.0 && n > 1 && *i == (st.model.selected + n - 1) % n))
        .filter_map(|(_, e)| Some((e.spell_id, resolve_entry_portrait(e, st.paths.get(&e.spell_id).map(String::as_str))?)))
        .collect();
    st.model.stand = st.model.entries.get(st.model.selected).and_then(|e| st.stand.picture(pc, e.spell_id, st.paths.get(&e.spell_id)?, e.color_regions.map(|c| c.map_or(0, |c| c.id))));
    let start = list.cmds.len();
    draw_pages(list, &st.model, [left, right]);
    // The writing comes up as the covers part.
    list.fade_from(start, ((at.open - 0.6) / 0.4).clamp(0.0, 1.0));
}

/// Called every `AShooterHUD::DrawHUD`.
pub fn draw_on_hud(ctx: &CanvasCtx, pc: *mut c_void) {
    if !dino_books_enabled() || !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let has_pc = GamePtr::<c_void>::from_ptr(pc).is_some();
    let in_world = has_pc && crate::livemods::speaks() && crate::pings::wheel_blocked(pc).is_none();
    CAN_USE.store(in_world, Ordering::Release);
    let now = now_ms();
    let now_inst = Instant::now();

    if has_pc && crate::dino_motion::is_active() {
        crate::dino_motion::audio_win::flush_world_cues(pc);
    }

    with(|st| {
        // The book stays up behind a menu, so closing one does not wake it again.
        let carried = if has_pc && st.enabled { held_book_tier(pc, &st.cfg.item_class).unwrap_or(0) } else { 0 };
        let held_tier = if in_world { carried } else { 0 };
        HELD_TIER.store(held_tier, Ordering::Release);
        let woke = carried > 0 && held_mesh::current_act().is_none();
        held_mesh::in_hand(carried > 0);
        if woke {
            st.page_sound = Some(1.0);
        }
        if carried > 0 {
            held_mesh::apply(pc, &mut st.worn_book);
        }
        if has_pc && in_world {
            st.others.apply(pc, &st.others_holding);
        }

        if st.enabled {
            poll_test_rig_cmd(st, held_tier);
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

        if let Some(pitch) = st.page_sound.take()
            && let Some(at) = player_location(pc)
        {
            play_spatial_sound(pc, at, &sound_cfg.page_turn_sound, &sound_cfg, 1.0, pitch);
        }

        // A dino set down while aiming at nothing lands 5 m ahead.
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
            wanted.extend(aim_seal((1, 0), aim, time_s, 0.8));
        }
        for (caster, (aim, _)) in &st.remote_aims {
            wanted.extend(aim_seal((2, *caster), aim, time_s, 0.6));
        }
        if has_pc {
            for c in st.active_casts.iter_mut().filter(|c| matches!(c.show.action, CastAction::DiscoverStart | CastAction::DiscoverComplete | CastAction::Scan)) {
                c.body = crate::pings::dino_body(pc, c.show.dino_id, &mut c.follow, c.show.target_pos);
            }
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
            if let (Some(aim), Some(from)) = (&st.local_aim_rune, book)
                && let Some(seal) = aim_seal((1, 0), aim, time_s, 1.0)
            {
                let color = seal.color.map(|v| v.powf(1.0 / 2.2));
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
            if has_pc && let Some(motes) = hand_motes(pc, world_fx::READING, reading, time_s) {
                draw_motes(&mut list, &motes, vp, &|_| true);
            }
        }

        if held_tier > 0
            && let Some(vp) = ctx.view_projection_matrix()
        {
            draw_held_pages(st, pc, &mut list, &vp, time_s);
        } else {
            st.stand.rest();
        }

        if has_pc && let Some(vp) = ctx.view_projection_matrix() {
            draw_cards(&mut st.cards, pc, &mut list, &vp, now_inst);
        }

        if let Some(until) = st.discover_hud_until {
            if now_inst >= until {
                st.discover_hud_until = None;
                st.discover_hud_text.clear();
            } else if !st.discover_hud_text.is_empty() {
                let col = if st.discover_hud_text.contains("Clear a slot") {
                    Color::hex(0xFFE08A, 1.0)
                } else {
                    Color::hex(0xE8FAFF, 1.0)
                };
                draw_hud_notice(&mut list, &st.discover_hud_text, 0.72, col);
            }
        }

        if !list.cmds.is_empty() {
            ctx.submit_draw_list(&list);
        }
        ACTIVE.store(st.enabled || !st.active_casts.is_empty() || !st.remote_aims.is_empty() || !st.cards.is_empty(), Ordering::Release);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Both tests exercise the process-global `STATE` singleton; serialize them.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn add(id: u64, species: &str) -> String {
        format!("ladd {id}|{species}_Character_BP_C|{species}|Pip|50|40|8|0|0|100|0,0,0,0,0,0|0|100,100,0,100,100,100,100,100,100,100,100,100,100")
    }

    #[test]
    fn server_messages_put_carried_dinos_first_and_keep_the_pages_where_they_were() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        forget();
        on_message("cfg 1|Dino Book|runic_grimoire|15|8|1.50|3");
        on_message("lreset 5|2");
        on_message("ladd 1|Rex_Character_BP_C|Tyrannosaurus Rex|Cinderjaw|284|224|29|100|0|842|1,2,0,4,5,6|14|30000,1500,0,750,4200,310,38420,1920,2800,750,6000,500,108");
        on_message("fx 9|Rex_Character_BP_C|100.0,200.0,300.0|0.0,0.0,1.0|45.0|400.0|2500|runic_grimoire");
        with(|st| {
            assert!(st.enabled);
            assert_eq!((st.model.max_capacity, st.model.book_tier), (5, 2));
            assert!(st.model.entries[0].is_shiny);
            assert_eq!(st.active_casts.len(), 1);
            assert_eq!(st.pending_sounds.len(), 1);
        });
        on_message(&add(2, "Dodo"));
        with(|st| turn_to_next(st));
        // The Rex is let go of: it drops behind the Dodo, which the pages still show.
        on_message("ldel 1");
        with(|st| assert_eq!(st.model.entries.iter().map(|e| (e.spell_id, e.in_book)).collect::<Vec<_>>(), [(2, true), (1, false)]));
        with(|st| assert_eq!(st.model.shown_carried().map(|e| e.spell_id), Some(2)));
        on_message("res err|Clear a slot in your dino book");
        with(|st| assert_eq!(st.discover_hud_text, "Clear a slot in your dino book"));
        forget();
    }

    #[test]
    fn dino_books_is_off_by_default_and_requires_explicit_opt_in() {
        assert!(!dino_books_enabled());
        assert!(!parse_dino_books_enabled(None));
        assert!(!parse_dino_books_enabled(Some("")));
        assert!(!parse_dino_books_enabled(Some("0")));
        assert!(!parse_dino_books_enabled(Some("false")));
        assert!(!parse_dino_books_enabled(Some("off")));
        assert!(parse_dino_books_enabled(Some("1")));
        assert!(parse_dino_books_enabled(Some("true")));
        assert!(parse_dino_books_enabled(Some("ON")));
    }

    #[test]
    fn r_turns_the_page_and_right_click_sets_down_only_the_dino_it_shows() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        forget();
        on_message("cfg 1|Dino Book|runic_grimoire|15|8|1.50|3");
        on_message("lreset 5|2");
        on_message(&add(1, "Rex"));
        on_message(&add(2, "Dodo"));
        with(|st| {
            st.pending_wire.clear();
            // With no book in hand the keys stay the game's.
            assert!(!route_message(st, WM_KEYDOWN, VK_R, 0, true, 0));
            assert!(!route_message(st, WM_RBUTTONDOWN, 0, 0, true, 0));
            assert!(route_message(st, WM_KEYDOWN, VK_R, 0, true, 2));
            assert_eq!(st.model.selected, 1);
            // A held key repeating does not riffle through the book.
            assert!(route_message(st, WM_KEYDOWN, VK_R, 1 << 30, true, 2));
            assert_eq!(st.model.selected, 1);
            assert!(route_message(st, WM_RBUTTONDOWN, 0, 0, true, 2));
            assert!(st.pending_wire.iter().any(|m| m.starts_with("spellbook cast 2|")), "{:?}", st.pending_wire);
            st.model.entries[1].in_book = false;
            st.pending_wire.clear();
            assert!(route_message(st, WM_RBUTTONDOWN, 0, 0, true, 2));
            assert!(st.pending_wire.is_empty());
        });
        forget();
    }
}
