//! Client half of the Spell Book mod (`ark-render`):
//! - Live-reloads local `spell-book.json` tweaks (glyph look, direction, colors, timing, sounds,
//!   book name) without restarting ARK.
//! - Draws the interactive Spell Book (`ark_ui::spell_book`) and all active 3D rising world glyphs
//!   (`world_fx`) on every `AShooterHUD::DrawHUD`.
//! - Routes `arkmods spellbook <cfg|lreset|ladd|ldel|fx|res>` messages from `livemods`.

pub mod world_fx;

use self::world_fx::{ActiveCastFx, MAX_ACTIVE_CASTS, draw_active_casts, play_spatial_sound};
use ::ark_ui::draw_cmd::DrawList;
use ::ark_ui::spell_book::pages::draw_book;
use ::ark_ui::spell_book::{BookModel, BookTab, DinoStats, GlyphDirection, PageLayout, SpellEntry, Swatch};
use ark_contracts::spell_book::{
    FLAG_BABY, FLAG_FAVORITE, FLAG_FEMALE, FLAG_IN_BOOK, SETTINGS_FILE, SpellBookMsg, SpellBookSettings, VisualDirection, WireSpellSummary, decode_server_msg,
    encode_client_cast,
};
use crate::hud::canvas::CanvasCtx;
use crate::game::field::AController_ControlRotation;
use crate::ue::{player_location, read};
use core::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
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
    active_casts: Vec<ActiveCastFx>,
    pending_sounds: Vec<([f32; 3], String)>,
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
                direction: GlyphDirection::RunicGrimoire,
                search: String::new(),
                tab: BookTab::All,
                entries: Vec::new(),
                selected: 0,
                scroll_offset: 0,
                total_stored: 0,
                max_capacity: 3,
                cooldown_secs: 0,
                status_hint: String::new(),
                anim_time_s: 0.0,
                page_turn_t: 0.0,
                layout: PageLayout::Spread,
                portrait: None,
                turn_portrait: None,
            },
            active_casts: Vec::new(),
            pending_sounds: Vec::new(),
            pending_wire: Vec::new(),
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static CAN_OPEN: AtomicBool = AtomicBool::new(false);
/// The server has the books on, or a cast is still playing. Otherwise the per-frame and per-input
/// hooks return on this one load.
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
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
    ACTIVE.store(false, Ordering::Release);
}

/// Handles `arkmods spellbook <arg>` from the server.
pub fn on_message(arg: &str) {
    let Some(msg) = decode_server_msg(arg) else {
        crate::log(&format!("spellbook: bad message '{arg}'"));
        return;
    };
    let now = now_ms();
    with(|st| {
        match msg {
            SpellBookMsg::Config { enabled, book_name, direction, engram_level, engram_points, cooldown_secs, max_stored } => {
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
                }
        }
            SpellBookMsg::ListReset { slots } => {
                st.model.max_capacity = slots;
                st.model.entries.clear();
                st.model.total_stored = 0;
                st.model.selected = 0;
        }
            SpellBookMsg::ListAdd(v) => {
                for w in &v {
                    st.model.entries.push(wire_to_entry(w));
                }
                st.model.total_stored = st.model.entries.iter().filter(|e| e.in_book).count();
        }
            // Deployed: still remembered, no longer carried.
            SpellBookMsg::ListDel(sid) => {
                for e in st.model.entries.iter_mut().filter(|e| e.spell_id == sid) {
                    e.in_book = false;
                }
                st.model.total_stored = st.model.entries.iter().filter(|e| e.in_book).count();
        }
            SpellBookMsg::Discover { progress, paused, .. } => {
                st.model.status_hint = if paused {
                    "Discovery paused".into()
                } else if progress >= 1.0 {
                    String::new()
                } else {
                    format!("Discovering {:.0}%", progress * 100.0)
                };
        }
            SpellBookMsg::Fx(fx) => {
                let cue = st.local_override.as_ref().unwrap_or(&st.cfg).sounds.cast_sound.clone();
                st.pending_sounds.push((fx.pos, cue));
                st.active_casts.push(ActiveCastFx::from_wire(&fx, now));
                while st.active_casts.len() > MAX_ACTIVE_CASTS {
                    st.active_casts.remove(0);
                }
        }
            SpellBookMsg::Result { ok, text } => {
                st.model.status_hint = text.clone();
                crate::hud::activity::push_local(
                    crate::hud::activity::ActivityKind::Mod,
                    if ok { crate::hud::activity::ActivityState::Done } else { crate::hud::activity::ActivityState::Warn },
                    3_500,
                    &text,
                );
        }
        }
        ACTIVE.store(st.enabled || !st.active_casts.is_empty(), Ordering::Release);
    });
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

/// Keyboard handling while in-world (`F7` toggles the Spell Book; arrows/Tab/typing/Enter/Esc control it).
pub fn takes_window_message(msg: u32, wparam: usize, lparam: isize) -> bool {
    if !ACTIVE.load(Ordering::Acquire) || (msg != WM_KEYDOWN && msg != WM_KEYUP && msg != WM_CHAR) {
        return false;
    }
    let can_open = CAN_OPEN.load(Ordering::Acquire) && crate::ue::ark_has_focus();
    with(|st| {
        if !st.enabled {
            return false;
        }
        if msg == WM_KEYDOWN && wparam == VK_F7 && ((lparam >> 30) & 1 == 0) && (can_open || st.open) {
            st.open = !st.open;
            if st.open {
                st.pending_wire.push("spellbook list".into());
            }
            return true;
        }
        if !st.open {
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
        match wparam {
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
                    st.model.page_turn_t = -0.999;
                }
                true
            }
            VK_DOWN | VK_RIGHT => {
                let n = st.model.filtered_indices().len();
                if n > 0 && st.model.selected + 1 < n {
                    st.model.selected += 1;
                    st.model.page_turn_t = 0.001;
                }
                true
            }
            VK_RETURN => {
                let filtered = st.model.filtered_indices();
                if let Some(&idx) = filtered.get(st.model.selected) {
                    if let Some(entry) = st.model.entries.get(idx) {
                        if entry.in_book {
                            let cmd = encode_client_cast(entry.spell_id, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.0);
                            st.pending_wire.push(cmd);
                            st.open = false;
                        }
                    }
                }
                true
            }
            _ => false,
        }
    })
}

/// How long a leaf takes to cross the book.
const PAGE_TURN_SECS: f32 = 0.42;

/// Moves a turning leaf on by `dt` seconds; either direction lands at `0.0`.
fn advance_page_turn(model: &mut BookModel, dt: f32) {
    let t = model.page_turn_t;
    if t != 0.0 {
        let next = t + dt.clamp(0.0, 0.05) / PAGE_TURN_SECS;
        model.page_turn_t = if next >= 1.0 || (t < 0.0 && next >= 0.0) { 0.0 } else { next };
    }
}

/// Called every `AShooterHUD::DrawHUD`: draws all active 3D rising world glyphs (even when the book
/// is closed!) and the open Spell Book UI when open.
pub fn draw_on_hud(ctx: &CanvasCtx, pc: *mut c_void) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let has_pc = game_toolkit::ptr::GamePtr::<c_void>::from_ptr(pc).is_some();
    let in_world = has_pc && crate::livemods::speaks() && crate::pings::wheel_blocked(pc).is_none();
    CAN_OPEN.store(in_world, Ordering::Release);
    let now = now_ms();

    with(|st| {
        // Trigger spatial 3D sounds queued by incoming cast FX.
        let sound_cfg = st.local_override.as_ref().unwrap_or(&st.cfg).sounds.clone();
        for (pos, cue) in st.pending_sounds.drain(..) {
            if has_pc {
                play_spatial_sound(pc, pos, &cue, &sound_cfg);
            }
        }
        // A queued cast gets the ground 5 m in front of the player, the dino facing them.
        if has_pc {
            if let Some(ppos) = player_location(pc) {
                // Safety: `pc` is the live player controller the HUD is drawing for.
                let rotation: [f32; 3] = unsafe { read(pc, AController_ControlRotation) };
                let yaw = if rotation[1].is_finite() { rotation[1] } else { 0.0 };
                let (sy, cy) = yaw.to_radians().sin_cos();
                // The survivor's location is its middle, this far above its feet.
                const SURVIVOR_HALF_HEIGHT: f32 = 90.0;
                let target = [ppos[0] + cy * 500.0, ppos[1] + sy * 500.0, ppos[2] - SURVIVOR_HALF_HEIGHT];
                let facing = (yaw + 360.0) % 360.0 - 180.0;
                for m in &mut st.pending_wire {
                    if m.contains("|0.0,0.0,0.0|") {
                        let aimed = m.replace("|0.0,0.0,0.0|", &format!("|{:.1},{:.1},{:.1}|", target[0], target[1], target[2]));
                        *m = aimed.rsplit_once('|').map_or(aimed.clone(), |(head, _)| format!("{head}|{facing:.1}"));
                    }
                }
            }
        }

        let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
        if !st.active_casts.is_empty()
            && let Some(vp) = ctx.view_projection_matrix()
        {
            let eff = st.local_override.as_ref().unwrap_or(&st.cfg);
            draw_active_casts(
                &mut list,
                &mut st.active_casts,
                vp,
                now,
                st.local_override.as_ref().map(|o| to_ui_dir(o.glyph.direction)),
                eff.glyph.scale,
            );
        }
        if st.open {
            if has_pc && unsafe { crate::map::is_ark_ui_consuming_input(pc) } {
                st.open = false;
            } else {
                let time_s = now as f32 * 0.001;
                let dt = time_s - st.model.anim_time_s;
                advance_page_turn(&mut st.model, dt);
                st.model.anim_time_s = time_s;
                draw_book(&mut list, &st.model);
            }
        }
        if !list.cmds.is_empty() {
            ctx.submit_draw_list(&list);
        }
        ACTIVE.store(st.enabled || !st.active_casts.is_empty(), Ordering::Release);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_messages_populate_book_and_queue_rising_world_fx() {
        forget();
        on_message("cfg 1|Dino Book|runic_grimoire|15|8|1.50|3");
        on_message("lreset 5");
        on_message("ladd 1|Rex_Character_BP_C|Tyrannosaurus Rex|Cinderjaw|284|224|13|100|0|842|1,2,0,4,5,6|14|30000,1500,0,750,4200,310,38420,1920,2800,750,6000,500,108");
        on_message("fx 9|Rex_Character_BP_C|100.0,200.0,300.0|0.0,0.0,1.0|45.0|400.0|2500|runic_grimoire");
        with(|st| {
            assert!(st.enabled);
            assert_eq!((st.model.max_capacity, st.model.total_stored), (5, 1));
            assert_eq!(st.model.entries.len(), 1);
            assert_eq!(st.model.entries[0].custom_name, "Cinderjaw");
            assert_eq!(st.active_casts.len(), 1);
            assert_eq!(st.pending_sounds.len(), 1);
        });
        on_message("ldel 1");
        with(|st| assert_eq!((st.model.entries.len(), st.model.total_stored), (1, 0), "deployed dinos stay discovered"));
        forget();
    }
}
