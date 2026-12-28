//! Live hot-reload and retroactive world apply for ARK server settings (`live-settings.kv`).
mod expand;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod readback;
#[cfg(target_os = "linux")]
mod diag;
#[cfg(target_os = "linux")]
mod retro;

pub use expand::{expand_kv_for_engine, f32_of, format_bool, hidden_engram_change, parse_bool};

#[cfg(target_os = "linux")]
mod runtime {
    use super::diag::write_diag_snapshot;
    use super::expand::{expand_kv_for_engine, hidden_engram_change};
    use super::readback;
    use super::retro::{RetroCounts, RetroPlan, force_net_update, run_actor_passes};
    use ark_contracts::kv::{atomic_write_logged, file_mtime, json_escape};
    use ark_contracts::paths::{LIVE_APPLIED_JSON, LIVE_DIAG_REQ, LIVE_READBACK_JSON, LIVE_RETRO_JSON, LIVE_SETTINGS_KV};
    use ark_server_abi::offsets::{WORLD_AUTH_GAME_MODE, WORLD_GAME_STATE, WORLD_TIME_SECONDS};
    use ark_server_abi::reflect::{self, Setting, Written};
    use ark_server_abi::ue::is_valid_uobj;
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{collect_valid_actors, game_world, get_world_from_actor, persistent_world_settings};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// How long after an apply the first read-back is: ARK's own fetch-and-overwrite took under two seconds.
    const READ_AFTER: Duration = Duration::from_secs(3);
    const READ_AGAIN_EVERY: Duration = Duration::from_secs(20);

    struct State {
        written: Vec<Written>,
        holders: [usize; 2],
        check_at: Option<Instant>,
        last_found: String,
        last_mtime: (u64, u32),
        prev_raw: Option<BTreeMap<String, String>>,
        prev_eff: Option<BTreeMap<String, String>>,
    }

    thread_local! {
        static STATE: RefCell<State> = const {
            RefCell::new(State {
                written: Vec::new(), holders: [0; 2], check_at: None, last_found: String::new(),
                last_mtime: (0, 0), prev_raw: None, prev_eff: None,
            })
        };
    }

    /// Writes `kv` on a replicated actor and sends what it wrote to every player who is on.
    fn apply_and_send(world: usize, actor: usize, kv: &[Setting]) -> Vec<Written> {
        let written = unsafe { reflect::apply_scalar_uprops(actor, kv) };
        let labels: Vec<String> = written.iter().map(|w| w.label.clone()).collect();
        let opened = unsafe { ark_server_abi::netlayout::send_written_to_players(world, actor, &labels) };
        if !opened.is_empty() {
            eprintln!("livemods: {} settings now also reach players who are already on: {}", opened.len(), opened.join(", "));
        }
        force_net_update(actor);
        written
    }

    /// The game mode and the game state, which hold every setting. The map's own `PrimalWorldSettings` has a day speed
    /// and a fall speed of the same names: those are the map's, never ours to write.
    fn holders(world: usize, gm: usize) -> [usize; 2] {
        let gs = reflect::get::<usize>(gm, "GameState")
            .filter(|&p| p >= 0x10000)
            .unwrap_or_else(|| unsafe { *((world + WORLD_GAME_STATE) as *const usize) });
        [gm, gs]
    }

    /// Reads every written setting back from the game's memory: once a few seconds after an apply, then all the time, so
    /// anything that writes over them later shows.
    fn read_back(dir: &Path, world: usize, gm: usize) {
        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            let now = Instant::now();
            let Some(due) = st.check_at.filter(|&t| now >= t) else { return };
            st.check_at = Some(due.max(now) + READ_AGAIN_EVERY);
            if holders(world, gm) != st.holders {
                return;
            }
            let found = readback::judge(&st.written, st.prev_raw.as_ref(), |w| unsafe { w.differs() });
            atomic_write_logged("livemods", &dir.join(LIVE_READBACK_JSON), &found.to_json(st.last_mtime));
            let line = found.summary();
            if line != st.last_found {
                eprintln!("livemods: {line}");
                st.last_found = line;
            }
        });
    }

    /// The world and its game mode, once both are there.
    fn world_and_mode(gm_hint: usize) -> Option<(usize, usize)> {
        let world = if gm_hint != 0 { unsafe { get_world_from_actor(gm_hint) } } else { game_world() };
        if world < 0x10000 {
            return None;
        }
        let gm = if gm_hint != 0 { gm_hint } else { unsafe { *((world + WORLD_AUTH_GAME_MODE) as *const usize) } };
        unsafe { is_valid_uobj(gm) }.then_some((world, gm))
    }

    pub fn tick(dir: &Path, gm_hint: usize, ch: &Changed) {
        if !ch.has(LIVE_SETTINGS_KV) && !ch.has(LIVE_DIAG_REQ) {
            if STATE.with(|c| c.borrow().check_at.is_some_and(|t| Instant::now() >= t))
                && let Some((world, gm)) = world_and_mode(gm_hint)
            {
                read_back(dir, world, gm);
            }
            return;
        }
        let kv_path = dir.join(LIVE_SETTINGS_KV);
        let diag_req = dir.join(LIVE_DIAG_REQ);

        let (kv_changed, mtime, force_diag) = STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            let want_req = diag_req.exists();
            let mt = file_mtime(&kv_path);
            let changed = match mt {
                Some(m) if m != st.last_mtime => {
                    st.last_mtime = m;
                    true
                }
                _ => false,
            };
            (changed, mt.unwrap_or((0, 0)), want_req)
        });

        if !kv_changed && !force_diag {
            return;
        }
        if force_diag {
            let _ = std::fs::remove_file(&diag_req);
        }

        let Some((world, gm)) = world_and_mode(gm_hint) else { return };

        if !kv_changed && force_diag {
            let gs = unsafe { *((world + WORLD_GAME_STATE) as *const usize) };
            let (ws, _) = unsafe { persistent_world_settings(world) };
            let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
            let actors = collect_valid_actors(world);
            write_diag_snapshot(dir, gm, gs, ws, world_time, &actors);
            return;
        }

        let Ok(text) = std::fs::read_to_string(&kv_path) else { return };
        let mut raw: BTreeMap<String, String> = BTreeMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            if !k.is_empty() && !v.is_empty() {
                raw.insert(k.to_ascii_lowercase(), v.to_string());
            }
        }

        let (kv, effective) = expand_kv_for_engine(&raw);
        let mut applied = Vec::new();
        let mut retro = RetroCounts::default();
        let mut engrams: Option<ark_server_abi::engrams::HideReport> = None;

        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.holders = holders(world, gm);
            let gs = st.holders[1];

            let mut written = unsafe { reflect::apply_scalar_uprops(gm, &kv) };
            if gs != 0 {
                written.extend(apply_and_send(world, gs, &kv));
                retro.game_state_synced = true;
            }
            for w in written.iter().filter(|w| w.taken) {
                if !applied.contains(&w.label) {
                    applied.push(w.label.clone());
                }
            }
            st.written = written;
            st.check_at = Some(Instant::now() + READ_AFTER);

            let gm_spoil_mult = reflect::get::<f32>(gm, "GlobalSpoilingTimeMultiplier");
            let plan = RetroPlan::build(st.prev_raw.as_ref(), st.prev_eff.as_ref(), &raw, &effective, gm_spoil_mult);
            let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };

            if plan.needs_actor_walk() || force_diag {
                let actors = collect_valid_actors(world);
                if plan.needs_actor_walk() {
                    run_actor_passes(&actors, world_time, &plan, &mut retro);
                }
                if force_diag {
                    write_diag_snapshot(dir, gm, gs, unsafe { persistent_world_settings(world) }.0, world_time, &actors);
                }
            }
            if plan.unlock_engrams {
                crate::auto_engrams::force_resync();
            }
            if gs != 0
                && let Some((hide, unhide)) = hidden_engram_change(st.prev_raw.as_ref(), &raw)
            {
                match unsafe { ark_server_abi::engrams::apply_hidden_engrams(gs, &hide, &unhide) } {
                    Ok(r) => {
                        eprintln!("livemods: hidden engrams {r:?}");
                        engrams = Some(r);
                    }
                    Err(e) => eprintln!("livemods: hidden engrams not applied: {e}"),
                }
            }

            st.prev_raw = Some(raw);
            st.prev_eff = Some(effective);
        });

        let list_json: Vec<String> = applied.iter().map(|s| format!("\"{}\"", json_escape(s))).collect();
        let receipt = format!(
            "{{\"mtime_s\":{},\"mtime_ns\":{},\"count\":{},\"applied\":[{}],\"retro\":{{\"game_state_synced\":{},\"players_rescaled\":{},\"tamed_dinos_rescaled\":{},\"wild_dinos_rescaled\":{},\"spoil_items_recalced\":{},\"stacks_updated\":{},\"stacks_split\":{},\"babies_rescaled\":{},\"mating_rescaled\":{},\"dropped_items_rescaled\":{},\"corpses_rescaled\":{},\"fuel_containers_rescaled\":{},\"spawners_scaled\":{},\"engrams_unlocked\":{},\"xp_caps_updated\":{}}},\"hidden_engrams\":{}}}\n",
            mtime.0,
            mtime.1,
            applied.len(),
            list_json.join(","),
            retro.game_state_synced,
            retro.players_rescaled,
            retro.tamed_dinos_rescaled,
            retro.wild_dinos_rescaled,
            retro.spoil_items_recalced,
            retro.stacks_updated,
            retro.stacks_split,
            retro.babies_rescaled,
            retro.mating_rescaled,
            retro.dropped_items_rescaled,
            retro.corpses_rescaled,
            retro.fuel_containers_rescaled,
            retro.spawners_scaled,
            retro.engrams_unlocked,
            retro.xp_caps_updated,
            engrams.map_or_else(
                || "null".to_string(),
                |r| format!(
                    "{{\"resolved\":{},\"missing\":{},\"hidden\":{},\"already\":{},\"unhidden\":{},\"prereqs_cleared\":{}}}",
                    r.resolved, r.missing, r.hidden, r.already, r.unhidden, r.prereqs_cleared
                ),
            ),
        );
        for name in [LIVE_RETRO_JSON, LIVE_APPLIED_JSON] {
            atomic_write_logged("livemods", &dir.join(name), &receipt);
        }
        eprintln!(
            "livemods: live-settings applied {} props (gs={} players={} tames={} wild={} spoil={} stacks={} split={} babies={} mating={} dropped={} corpses={} fuel={} spawners={} xp={} engrams={})",
            applied.len(),
            retro.game_state_synced,
            retro.players_rescaled,
            retro.tamed_dinos_rescaled,
            retro.wild_dinos_rescaled,
            retro.spoil_items_recalced,
            retro.stacks_updated,
            retro.stacks_split,
            retro.babies_rescaled,
            retro.mating_rescaled,
            retro.dropped_items_rescaled,
            retro.corpses_rescaled,
            retro.fuel_containers_rescaled,
            retro.spawners_scaled,
            retro.xp_caps_updated,
            retro.engrams_unlocked,
        );
    }
}

#[cfg(target_os = "linux")]
pub use runtime::tick;
