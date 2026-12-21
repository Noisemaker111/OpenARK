use super::*;
use crate::players::{self, Player};
use ark_server_abi::abi::{Regs, TAP_DAMAGE, TAP_DIE};
use ark_server_abi::offsets::OBJ_NAME;
use ark_server_abi::reflect;
use ark_server_abi::ue::{WeakPtr, is_valid_uobj, weak_get};
use ark_server_abi::world::{actor_location_yaw, actor_root_location};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;

static INGEST_ACTIVE: AtomicBool = AtomicBool::new(false);

struct KnownPlayer {
    pawn: usize,
    alive: bool,
    last_weapon: usize,
    last_clip: i32,
    last_shot_t: f64,
}

struct LiveState {
    cfg: VigilConfig,
    is_testmap: bool,
    worker: Option<VigilWorker>,
    disabled: bool,
    known: HashMap<String, KnownPlayer>,
    pc_to_steam: HashMap<usize, u64>,
    reply_buf: Vec<AdminReply>,
}

thread_local! {
    static STATE: RefCell<Option<LiveState>> = const { RefCell::new(None) };
}

/// Monotonic OS clock in seconds — continuous across `liblivemods.so` hot-swaps.
fn monotonic_secs() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as f64) + (ts.tv_nsec as f64) * 1e-9
}

fn init_state(dir: &Path) -> LiveState {
    let cfg = load_config(dir);
    let can_run = cfg.ingest_enabled() || cfg.admin_enabled();
    let mut worker = None;
    let mut disabled = !can_run;
    if can_run {
        match VigilWorker::spawn(cfg.clone(), FLUSH_INTERVAL) {
            Ok(w) => {
                eprintln!(
                    "livemods: vigil ready (server={}, endpoint=http://{}, ingest={}, admin={}, shadow=read-only)",
                    cfg.instance_id(),
                    cfg.endpoint,
                    cfg.ingest_enabled(),
                    cfg.admin_enabled(),
                );
                INGEST_ACTIVE.store(cfg.ingest_enabled(), Ordering::Relaxed);
                worker = Some(w);
            }
            Err(e) => {
                eprintln!("livemods: vigil worker spawn failed ({e}); disabled");
                disabled = true;
            }
        }
    }
    LiveState {
        cfg,
        is_testmap: ark_contracts::paths::is_testmap_env(),
        worker,
        disabled,
        known: HashMap::new(),
        pc_to_steam: HashMap::new(),
        reply_buf: Vec::new(),
    }
}

/// Cleanly stops and joins the Vigil background worker before `liblivemods.so` hot-swap.
pub fn deactivate() {
    INGEST_ACTIVE.store(false, Ordering::Relaxed);
    STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(mut st) = guard.take()
            && let Some(mut worker) = st.worker.take()
        {
            worker.shutdown();
        }
    });
}

fn resolve_steam_cached(st: &mut LiveState, gm: usize, p: Player) -> u64 {
    if let Some(&sid) = st.pc_to_steam.get(&p.pc)
        && sid != 0
    {
        return sid;
    }
    let sid = players::steam_id_with_gm(gm, p);
    if sid != 0 {
        st.pc_to_steam.insert(p.pc, sid);
    }
    sid
}

fn resolve_steam_from_pc(st: &mut LiveState, pc: usize) -> u64 {
    if pc == 0 {
        return 0;
    }
    if let Some(&sid) = st.pc_to_steam.get(&pc)
        && sid != 0
    {
        return sid;
    }
    if !unsafe { is_valid_uobj(pc) } || !reflect::is_a(pc, "ShooterPlayerController") {
        return 0;
    }
    let state = reflect::get::<usize>(pc, "PlayerState").unwrap_or(0);
    if state == 0 {
        return 0;
    }
    let sid = players::steam_id(Player { state, pc });
    if sid != 0 {
        st.pc_to_steam.insert(pc, sid);
    }
    sid
}

fn world_pos_yaw(actor: usize) -> Option<([f32; 3], f32)> {
    let rel = actor_location_yaw(actor);
    let yaw = rel.map_or(0.0, |(_, y)| if y.is_finite() { y } else { 0.0 });
    if let Some(v) = actor_root_location(actor) {
        let arr = [v.x, v.y, v.z];
        if arr.iter().all(|c| c.is_finite()) && (arr[0] != 0.0 || arr[1] != 0.0 || arr[2] != 0.0) {
            return Some((arr, yaw));
        }
    }
    rel.filter(|(p, _)| p.iter().all(|c| c.is_finite()))
}

fn view_dir(pc: usize, fallback_yaw: f32) -> [f32; 3] {
    if let Some(rot) = reflect::get::<[f32; 3]>(pc, "ControlRotation")
        && rot[0].is_finite()
        && rot[1].is_finite()
    {
        return rot_to_dir(rot[0], rot[1]);
    }
    rot_to_dir(0.0, fallback_yaw)
}

fn weapon_name_of_pawn(pawn: usize) -> String {
    if pawn == 0 || !unsafe { is_valid_uobj(pawn) } {
        return String::new();
    }
    if let Some(w) = reflect::get::<usize>(pawn, "CurrentWeapon").filter(|&w| w != 0 && unsafe { is_valid_uobj(w) }) {
        let cls = reflect::class_name(w);
        if !cls.is_empty() {
            return cls;
        }
    }
    "fists".to_string()
}

fn damage_type_name(event: usize) -> String {
    if event == 0 {
        return String::new();
    }
    let class = unsafe { *((event + 0x18) as *const usize) };
    if class == 0 {
        return String::new();
    }
    let n = reflect::name(unsafe { *((class + OBJ_NAME) as *const i32) }).unwrap_or_default();
    n.trim_start_matches("DmgType_").trim_end_matches("_C").to_string()
}

fn send_player_reply(p: Player, lines: &[String]) {
    for line in lines {
        let clean: String = line
            .chars()
            .filter(|c| !matches!(c, '\n' | '\r' | '\t') && !c.is_control())
            .take(240)
            .collect();
        let escaped = clean.replace('\\', "\\\\").replace('"', "'");
        if !players::call_on(p.pc, &format!("ClientMessage \"{escaped}\"")) {
            let _ = players::send(p, &format!("vigil_reply {escaped}"));
        }
    }
}

/// Runs on every 100 ms `livemods` pass (10 Hz when players are online; 0 work when empty).
pub fn tick(dir: &Path, gm: usize, on: &[Player], _now: Instant) {
    STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let st = guard.get_or_insert_with(|| init_state(dir));
        if st.disabled {
            return;
        }

        // Deliver any completed async admin command replies on the game thread.
        if let Some(worker) = st.worker.as_ref() {
            st.reply_buf.clear();
            worker.try_drain_replies(&mut st.reply_buf);
            for rep in st.reply_buf.drain(..) {
                if let Some(&p) = on.iter().find(|p| p.pc == rep.pc) {
                    send_player_reply(p, &rep.lines);
                }
            }
        }

        if !st.cfg.ingest_enabled() {
            return;
        }
        if on.is_empty() && st.known.is_empty() {
            return;
        }

        let t = monotonic_secs();
        let mut present: HashSet<String> = HashSet::with_capacity(on.len());
        let mut active_pcs: HashSet<usize> = HashSet::with_capacity(on.len());

        for &p in on {
            active_pcs.insert(p.pc);
            let sid = resolve_steam_cached(st, gm, p);
            let player_name = if sid == 0 && st.is_testmap { players::name(p) } else { String::new() };
            let player_data = if sid == 0 && st.is_testmap { players::player_data_id(p) } else { 0 };
            let Some(pid) = resolve_player_id(sid, st.is_testmap, &player_name, player_data) else {
                continue;
            };
            present.insert(pid.clone());

            let tribe = players::tribe_id(p);
            let team_str = tribe.to_string();
            let is_admin = players::is_admin(p) == Some(true);
            let (survivor, dino) = p.resolve();
            let survivor = survivor.map_or(0, ark_modkit::Survivor::ptr);
            let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
            let is_spectator = reflect::get_bool(p.state, "bIsSpectator").unwrap_or(false)
                || (pawn != 0 && reflect::is_a(pawn, "SpectatorPawn"));
            let dead = survivor == 0 || reflect::get_bool(survivor, "bIsDead").unwrap_or(false);
            let sleeping = survivor != 0 && reflect::get_bool(survivor, "bIsSleeping").unwrap_or(false);
            let alive = !is_spectator && survivor != 0 && !dead && !sleeping;

            let is_new = !st.known.contains_key(&pid);
            if is_new {
                let name = players::name(p);
                if let Some(w) = st.worker.as_ref() {
                    w.try_push(VigilEvent::Join {
                        p: pid.clone(),
                        t,
                        name,
                        team: team_str.clone(),
                    });
                    if alive {
                        w.try_push(VigilEvent::Spawn { p: pid.clone(), t });
                    }
                }
                st.known.insert(
                    pid.clone(),
                    KnownPlayer {
                        pawn: survivor,
                        alive,
                        last_weapon: 0,
                        last_clip: 0,
                        last_shot_t: 0.0,
                    },
                );
            } else if let Some(kp) = st.known.get_mut(&pid) {
                let respawned = (!kp.alive && alive) || (kp.pawn != 0 && survivor != 0 && kp.pawn != survivor);
                kp.alive = alive;
                kp.pawn = survivor;
                if respawned && let Some(w) = st.worker.as_ref() {
                    w.try_push(VigilEvent::Spawn { p: pid.clone(), t });
                }
            }

            let loc_actor = if dino != 0 {
                dino
            } else if survivor != 0 {
                survivor
            } else {
                pawn
            };
            if loc_actor == 0 || !unsafe { is_valid_uobj(loc_actor) } {
                continue;
            }
            let Some((pos, fallback_yaw)) = world_pos_yaw(loc_actor) else {
                continue;
            };
            let dir = view_dir(p.pc, fallback_yaw);

            let cmc = reflect::get::<usize>(loc_actor, "CharacterMovement")
                .filter(|&m| m != 0 && unsafe { is_valid_uobj(m) });
            let vel = cmc
                .and_then(|m| reflect::get::<[f32; 3]>(m, "Velocity"))
                .filter(|v| v.iter().all(|c| c.is_finite()));
            let movement_mode = cmc
                .and_then(|m| reflect::get::<u8>(m, "MovementMode"))
                .unwrap_or(MOVE_NONE);

            let crouch = survivor != 0
                && (reflect::get_bool(survivor, "bIsCrouched").unwrap_or(false)
                    || reflect::get_bool(survivor, "bIsProne").unwrap_or(false));
            let climbing = survivor != 0 && reflect::get_bool(survivor, "bIsClimbing").unwrap_or(false);
            let carried = survivor != 0
                && (reflect::get_bool(survivor, "bIsCarried").unwrap_or(false)
                    || reflect::get::<WeakPtr>(survivor, "CarryingDino").is_some_and(|w| weak_get(&w) != 0));
            let seated = survivor != 0
                && reflect::get::<WeakPtr>(survivor, "SeatingStructure").is_some_and(|w| weak_get(&w) != 0);
            let mounted = dino != 0 || carried || seated;
            let ghost = is_admin
                && survivor != 0
                && reflect::get_bool(survivor, "bActorEnableCollision") == Some(false);

            let (flags, on_ground) = compute_tick_flags(TickFlagInputs {
                alive,
                spectator: is_spectator,
                is_admin,
                crouch,
                climbing,
                mounted,
                ghost,
                movement_mode,
            });

            let ping = reflect::get::<f32>(p.state, "ExactPing")
                .filter(|v| v.is_finite() && *v > 0.0)
                .or_else(|| {
                    reflect::get::<u8>(p.state, "Ping")
                        .filter(|&b| b > 0)
                        .map(|b| f32::from(b) * 4.0)
                });

            if let Some(w) = st.worker.as_ref() {
                w.try_push(VigilEvent::Tick {
                    p: pid.clone(),
                    t,
                    pos,
                    dir,
                    vel,
                    g: on_ground,
                    f: flags,
                    team: team_str,
                    ping,
                });
            }

            // Detect weapon shots via clip decrement on live survivor.
            if alive && survivor != 0 && dino == 0 {
                let cur_w = reflect::get::<usize>(survivor, "CurrentWeapon")
                    .filter(|&w| w != 0 && unsafe { is_valid_uobj(w) })
                    .unwrap_or(0);
                let cur_clip = if cur_w != 0 {
                    reflect::get::<i32>(cur_w, "CurrentAmmoInClip").unwrap_or(0)
                } else {
                    0
                };
                if let Some(kp) = st.known.get_mut(&pid) {
                    if cur_w != 0 && kp.last_weapon == cur_w {
                        let fired = kp.last_clip - cur_clip;
                        if (1..=10).contains(&fired) {
                            let wname = reflect::class_name(cur_w);
                            kp.last_shot_t = t;
                            if let Some(worker) = st.worker.as_ref() {
                                for _ in 0..fired {
                                    worker.try_push(VigilEvent::Shot {
                                        p: pid.clone(),
                                        t,
                                        w: wname.clone(),
                                        dir: Some(dir),
                                    });
                                }
                            }
                        }
                    }
                    kp.last_weapon = cur_w;
                    kp.last_clip = cur_clip;
                }
            }
        }

        // Emit `leave` for players who disconnected since the previous pass.
        let gone: Vec<String> = st
            .known
            .keys()
            .filter(|pid| !present.contains(*pid))
            .cloned()
            .collect();
        for pid in gone {
            st.known.remove(&pid);
            if let Some(w) = st.worker.as_ref() {
                w.try_push(VigilEvent::Leave { p: pid, t });
            }
        }
        st.pc_to_steam.retain(|pc, _| active_pcs.contains(pc));
    });
}

/// Handles in-game admin-only `vigil <status|players|inspect|label>` commands asynchronously.
pub fn client_command(dir: &Path, gm: usize, p: Player, on: &[Player], text: &str) {
    if !authorize_admin_command(players::is_admin(p)) {
        eprintln!(
            "livemods: vigil: ignored command from non-admin {} ({:#x}): {text}",
            players::name(p),
            p.pc
        );
        return;
    }
    let Some(cmd) = parse_vigil_command(text) else {
        return;
    };
    if matches!(cmd, VigilAdminCmd::Help) {
        send_player_reply(p, &help_lines());
        return;
    }
    STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let st = guard.get_or_insert_with(|| init_state(dir));
        if !st.cfg.admin_enabled() {
            send_player_reply(p, &["[Vigil] disabled: missing /srv/ark/vigil/admin.token".to_string()]);
            return;
        }
        let online: Vec<(u64, String)> = on
            .iter()
            .filter_map(|&op| {
                let sid = resolve_steam_cached(st, gm, op);
                (sid != 0).then(|| (sid, players::name(op)))
            })
            .collect();
        let req = AdminRequest { pc: p.pc, cmd, online };
        let queued = st.worker.as_ref().is_some_and(|w| w.try_push_admin(req));
        if !queued {
            send_player_reply(p, &["[Vigil] busy; try again in a moment".to_string()]);
        }
    });
}

/// Records a legitimate teleport (`tp`) for `p` so Vigil resets movement deltas cleanly.
pub fn on_teleport(p: Player) {
    if !INGEST_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(st) = guard.as_mut() else { return };
        let sid = resolve_steam_from_pc(st, p.pc);
        if sid == 0 {
            return;
        }
        if let Some(w) = st.worker.as_ref() {
            w.try_push(VigilEvent::Tp {
                p: sid.to_string(),
                t: monotonic_secs(),
            });
        }
    });
}

/// Optional shot tap from `hitreg` for bow/crossbow arrow claims not already emitted by clip delta.
pub fn on_hitreg_claim(p: Player, weapon_hint: &str) {
    if !INGEST_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(st) = guard.as_mut() else { return };
        let sid = resolve_steam_from_pc(st, p.pc);
        if sid == 0 {
            return;
        }
        let pid = sid.to_string();
        let t = monotonic_secs();
        if let Some(kp) = st.known.get_mut(&pid) {
            if (t - kp.last_shot_t).abs() < 0.15 {
                return;
            }
            kp.last_shot_t = t;
        }
        let dir = view_dir(p.pc, 0.0);
        if let Some(w) = st.worker.as_ref() {
            w.try_push(VigilEvent::Shot {
                p: pid,
                t,
                w: weapon_hint.to_string(),
                dir: Some(dir),
            });
        }
    });
}

/// Receives `TAP_DAMAGE` and `TAP_DIE` from `livemods_tap_v1` to emit PvP `hit` and `kill` events.
pub fn on_tap(kind: u32, r: &Regs) {
    if !INGEST_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if kind != TAP_DAMAGE && kind != TAP_DIE {
        return;
    }
    let victim = r.rdi;
    if victim == 0 || !unsafe { is_valid_uobj(victim) } || !reflect::is_a(victim, "ShooterCharacter") {
        return;
    }
    let attacker_pc = r.rdx;
    if attacker_pc == 0
        || !unsafe { is_valid_uobj(attacker_pc) }
        || !reflect::is_a(attacker_pc, "ShooterPlayerController")
    {
        return;
    }
    let victim_pc = reflect::get::<usize>(victim, "Controller").unwrap_or(0);
    if victim_pc == 0 || victim_pc == attacker_pc {
        return;
    }

    STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(st) = guard.as_mut() else { return };
        let attacker_sid = resolve_steam_from_pc(st, attacker_pc);
        let victim_sid = resolve_steam_from_pc(st, victim_pc);
        if attacker_sid == 0 || victim_sid == 0 || attacker_sid == victim_sid {
            return;
        }
        let (att_survivor, att_dino) = ark_server_abi::survivor::resolve(attacker_pc);
        let att_survivor = att_survivor.map_or(0, ark_modkit::Survivor::ptr);
        let riding_dino = att_dino != 0;
        let raw_weapon = if riding_dino {
            String::new()
        } else {
            weapon_name_of_pawn(att_survivor)
        };
        let dmg_type = damage_type_name(r.rsi);
        let t = monotonic_secs();

        if kind == TAP_DAMAGE {
            let amount = r.xmm[0][0];
            if !(amount > 0.0) {
                return;
            }
            let Some(wname) = classify_weapon_for_hit(&raw_weapon, &dmg_type, riding_dino) else {
                return;
            };
            let dist = match (
                world_pos_yaw(if att_survivor != 0 { att_survivor } else { victim }),
                world_pos_yaw(victim),
            ) {
                (Some((a, _)), Some((b, _))) => {
                    let dx = a[0] - b[0];
                    let dy = a[1] - b[1];
                    let dz = a[2] - b[2];
                    (dx * dx + dy * dy + dz * dz).sqrt()
                }
                _ => 0.0,
            };
            if let Some(worker) = st.worker.as_ref() {
                worker.try_push(VigilEvent::Hit {
                    p: attacker_sid.to_string(),
                    v: victim_sid.to_string(),
                    t,
                    w: wname,
                    dmg: amount,
                    dist,
                    hg: None,
                });
            }
        } else if kind == TAP_DIE {
            let wname = classify_weapon_for_hit(&raw_weapon, &dmg_type, riding_dino)
                .unwrap_or_else(|| if dmg_type.is_empty() { "unknown".into() } else { dmg_type });
            if let Some(worker) = st.worker.as_ref() {
                worker.try_push(VigilEvent::Kill {
                    p: attacker_sid.to_string(),
                    v: victim_sid.to_string(),
                    t,
                    w: wname,
                });
            }
        }
    });
}
