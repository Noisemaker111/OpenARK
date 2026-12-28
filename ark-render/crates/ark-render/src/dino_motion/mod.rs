//! Client runtime bridge for Dino Books motion (ask 114).
//!
//! Public interface agreed with ask 95 (`spell_book`):
//! - `on_show(&CastShowEvent)` — plays Deploy / Reclaim / DiscoverStart / DiscoverComplete / Cancel.
//! - `on_discover_progress(show_id, progress_01, paused)` — syncs the server-owned discover clock.
//!
//! Effects default on (`DinoMotionSettings::default().enabled == true`, Ask 124); the runtime
//! gate starts inactive until Dino Books enables it. When disabled or idle (`!is_active()`), the
//! animation hook exits on a single atomic load (0 ms).

pub mod audio_win;
pub mod camera;
pub mod hook;

use dino_motion::discover::{
    SafeCameraOffset, SpeciesProfile, apply_survivor_discover_pose, sample_discover_frame,
};
use dino_motion::hand_grammar::{CastRecipe, apply_cast_to_skeleton, sample_cast};
use dino_motion::math::Transform;
use dino_motion::skeleton::{RigKind, Skeleton, SurvivorRig};
use dino_motion::{CastAction, CastShowEvent, DEPLOY_APPEAR_MS, DISCOVER_MAX_MS, DISCOVER_MIN_MS, DinoMotionSettings};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static LOCAL_OWNER_ID: AtomicU64 = AtomicU64::new(0);

/// Sets the local player survivor actor id so remote casts never mirror onto the local player
/// (or vice versa).
pub fn set_local_owner_id(actor_id: u64) {
    LOCAL_OWNER_ID.store(actor_id, Ordering::Release);
}

#[inline]
pub fn is_local_owner(actor_id: u64) -> bool {
    let local = LOCAL_OWNER_ID.load(Ordering::Relaxed);
    local != 0 && local == actor_id
}

#[derive(Clone, Debug)]
struct LiveShow {
    ev: CastShowEvent,
    recipe: CastRecipe,
    profile: SpeciesProfile,
    started: Instant,
    progress_override: Option<f32>,
    paused: bool,
}

struct State {
    cfg: DinoMotionSettings,
    shows: HashMap<u64, LiveShow>,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(State { cfg: DinoMotionSettings::default(), shows: HashMap::new() })
    })
}

/// Fast zero-cost gate checked at entry of the skeletal-mesh hook (<1 ns when idle).
#[inline]
pub fn is_active() -> bool {
    ENABLED.load(Ordering::Relaxed) && ACTIVE_COUNT.load(Ordering::Relaxed) > 0
}

/// Enables/disables Dino Books motion and updates audio/camera preferences live.
pub fn configure(cfg: DinoMotionSettings) {
    let on = cfg.enabled;
    if let Ok(mut st) = state().lock() {
        st.cfg = cfg;
        if !on {
            st.shows.clear();
            ACTIVE_COUNT.store(0, Ordering::Release);
            audio_win::stop_all();
        }
    }
    ENABLED.store(on, Ordering::Release);
}

/// Installs the synchronous skeletal-mesh & safe camera hooks once when enabled.
pub fn install_hooks() {
    hook::install();
    camera::install();
}

/// Starts, completes, or cancels a Dino Books motion show (called by ask 95's wire handler).
pub fn on_show(ev: &CastShowEvent) {
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let (play_audio, vol, play_cues, species_cue, foley_cue, recipe_opt, prof_opt) = {
        let Ok(mut st) = state().lock() else { return };
        if !st.cfg.enabled {
            return;
        }
        match ev.action {
            // A ping's reading moves neither the survivor nor the camera.
            CastAction::Scan => (false, 0.0, false, None, None, None, None),
            CastAction::Cancel => {
                st.shows.remove(&ev.show_id);
                ACTIVE_COUNT.store(st.shows.len(), Ordering::Release);
                (false, 0.0, false, None, None, None, None)
            }
            CastAction::DiscoverComplete => {
                if let Some(s) = st.shows.get_mut(&ev.show_id) {
                    s.progress_override = Some(0.92);
                    s.paused = false;
                }
                (false, 0.0, false, None, None, None, None)
            }
            CastAction::Deploy | CastAction::Reclaim | CastAction::DiscoverStart => {
                let cap = st.cfg.max_concurrent_shows.clamp(1, 16);
                if st.shows.len() >= cap && !st.shows.contains_key(&ev.show_id) {
                    if let Some((&oldest_id, _)) = st.shows.iter().min_by_key(|(_, s)| s.started) {
                        st.shows.remove(&oldest_id);
                    }
                }
                if ev.is_local_player && ev.caster_id != 0 {
                    LOCAL_OWNER_ID.store(ev.caster_id, Ordering::Release);
                }
                let recipe = CastRecipe::from_seed(ev.seed);
                let prof = SpeciesProfile::infer(&ev.dino_class, ev.dino_radius_uu, ev.variant_enum());
                let c_cue = prof.climax_sound_cue;
                let f_cue = prof.foley_sound_cue;
                st.shows.insert(
                    ev.show_id,
                    LiveShow {
                        ev: ev.clone(),
                        recipe,
                        profile: prof.clone(),
                        started: Instant::now(),
                        progress_override: None,
                        paused: false,
                    },
                );
                ACTIVE_COUNT.store(st.shows.len(), Ordering::Release);
                (
                    st.cfg.audio_enabled,
                    st.cfg.audio_volume,
                    st.cfg.play_species_cues,
                    c_cue,
                    f_cue,
                    Some(recipe),
                    Some(prof),
                )
            }
        }
    };

    if play_audio {
        if let (Some(recipe), Some(prof)) = (recipe_opt, prof_opt) {
            match ev.action {
                CastAction::Deploy | CastAction::Reclaim => {
                    let pcm = dino_motion::audio::synth_cast_stereo(&recipe, ev, vol);
                    audio_win::play_stereo_pcm(pcm);
                }
                CastAction::DiscoverStart => {
                    let dur_s = (ev.duration_ms.clamp(DISCOVER_MIN_MS, DISCOVER_MAX_MS) as f32) * 0.001;
                    let pcm = dino_motion::audio::synth_discover_underscore(&prof, ev, dur_s, vol * 0.72);
                    audio_win::play_stereo_pcm(pcm);
                }
                _ => {}
            }
        }
        if play_cues {
            if let Some(cue) = species_cue {
                audio_win::queue_world_cue(ev.target_pos, cue, vol);
            }
            if let Some(cue) = foley_cue {
                audio_win::queue_world_cue(ev.target_pos, cue, vol * 0.65);
            }
        }
    }
}

/// Syncs server-owned discover clock (`0.0..=1.0`) and pauses/breaks out camera cleanly on hit/walk.
pub fn on_discover_progress(show_id: u64, progress_01: f32, paused: bool) {
    if !is_active() {
        return;
    }
    if let Ok(mut st) = state().lock() {
        if let Some(s) = st.shows.get_mut(&show_id) {
            s.progress_override = Some(progress_01.clamp(0.0, 1.0));
            s.paused = paused;
        }
    }
}

/// Returns the safe-in-world camera offset for the local player's active discover scene, or `None`.
pub fn current_camera_offset() -> Option<SafeCameraOffset> {
    if !is_active() {
        return None;
    }
    let Ok(st) = state().lock() else { return None };
    if !st.cfg.camera_motion_enabled || st.cfg.camera_intensity <= 0.01 {
        return None;
    }
    let k = st.cfg.camera_intensity.clamp(0.0, 1.0);
    for s in st.shows.values() {
        // The dino's weight hitting the ground.
        if s.ev.is_local_player && s.ev.action == CastAction::Deploy {
            let since = s.started.elapsed().as_secs_f32() - DEPLOY_APPEAR_MS as f32 * 0.001;
            if (0.0..0.45).contains(&since) {
                return Some(SafeCameraOffset {
                    yaw_deg: 0.0,
                    pitch_deg: -1.6 * k * (1.0 - since / 0.45) * (since * 30.0).cos(),
                    fov_delta_deg: 0.0,
                    offset_local_uu: Default::default(),
                    shake_amp: k * (1.0 - since / 0.45),
                });
            }
        }
        if s.ev.is_local_player && s.ev.action == CastAction::DiscoverStart && !s.paused {
            let p = s.progress_override.unwrap_or_else(|| {
                let dur = s.ev.duration_ms.max(1000) as f32;
                (s.started.elapsed().as_millis() as f32 / dur).clamp(0.0, 1.0)
            });
            let f = sample_discover_frame(&s.profile, &s.ev, p);
            return Some(SafeCameraOffset {
                yaw_deg: f.camera.yaw_deg * k,
                pitch_deg: f.camera.pitch_deg * k,
                fov_delta_deg: f.camera.fov_delta_deg * k,
                offset_local_uu: f.camera.offset_local_uu * k,
                shake_amp: f.camera.shake_amp * k,
            });
        }
    }
    None
}

/// Evaluates and blends active cast/discover poses onto a survivor's `local_atoms`.
/// Prunes finished shows lazily so `ACTIVE_COUNT` drops straight back to `0`.
pub fn apply_to_survivor_atoms(
    caster_actor_id: u64,
    is_local_owner: bool,
    rig_kind: RigKind,
    skel: &Skeleton,
    rig: &SurvivorRig,
    ref_cs: &[Transform],
    local_atoms: &mut [Transform],
) -> bool {
    if !is_active() {
        return false;
    }
    let Ok(mut st) = state().lock() else { return false };
    let now = Instant::now();
    st.shows.retain(|_, s| match s.ev.action {
        CastAction::Deploy | CastAction::Reclaim => {
            now.saturating_duration_since(s.started).as_millis() < u128::from(s.ev.duration_ms.max(400))
        }
        CastAction::DiscoverStart | CastAction::DiscoverComplete => {
            now.saturating_duration_since(s.started).as_secs() < 90
        }
        CastAction::Cancel | CastAction::Scan => false,
    });
    ACTIVE_COUNT.store(st.shows.len(), Ordering::Release);

    let Some(s) = st.shows.values().find(|s| {
        (s.ev.caster_id != 0 && s.ev.caster_id == caster_actor_id)
            || (s.ev.is_local_player && is_local_owner)
    }) else {
        return false;
    };
    let elapsed_s = now.saturating_duration_since(s.started).as_secs_f32();
    match s.ev.action {
        CastAction::Deploy | CastAction::Reclaim => {
            let dur_s = (s.ev.duration_ms.max(400) as f32) * 0.001;
            let t = (elapsed_s / dur_s).clamp(0.0, 1.0);
            let sample = sample_cast(&s.recipe, &s.ev, t, rig_kind);
            apply_cast_to_skeleton(skel, rig, ref_cs, local_atoms, &sample);
            true
        }
        CastAction::DiscoverStart | CastAction::DiscoverComplete => {
            if s.paused {
                return false;
            }
            let p = s.progress_override.unwrap_or_else(|| {
                let dur_s = (s.ev.duration_ms.max(1000) as f32) * 0.001;
                (elapsed_s / dur_s).clamp(0.0, 1.0)
            });
            let df = sample_discover_frame(&s.profile, &s.ev, p);
            apply_survivor_discover_pose(skel, rig, ref_cs, local_atoms, &df, &s.profile, rig_kind, elapsed_s);
            true
        }
        CastAction::Cancel | CastAction::Scan => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_and_idle_stay_zero_cost() {
        configure(DinoMotionSettings { enabled: false, ..DinoMotionSettings::default() });
        assert!(!is_active());
        assert!(current_camera_offset().is_none());
        // Even with effects enabled by default, zero active shows stays idle.
        configure(DinoMotionSettings::default());
        assert!(!is_active());
        assert!(current_camera_offset().is_none());
    }
}
