//! Automated fight, attack, shoot-reload, weapon/inventory, and creature-aim bench steps.
use super::*;

pub(super) struct Fight {
    pub(super) target: usize,
    pub(super) started: Instant,
    pub(super) last_health: f32,
    /// Server-applied hits (the target's replicated health dropped) and their damage.
    pub(super) applied: u32,
    pub(super) damage: f32,
    pub(super) shots: u32,
    pub(super) holding: Option<Instant>,
    pub(super) last_fire: Option<Instant>,
    pub(super) teleports: u32,
    /// Hit-effect counters when the step began (the hooks count for the whole run).
    pub(super) base: [u32; 3],
    /// Own arrows that struck the target and wait for the server's health drop: when, the
    /// body part's name, and how far from the player.
    pub(super) pending: std::collections::VecDeque<(Instant, String, f32)>,
    /// Each struck arrow's body part, distance in cm, and whether the server applied it.
    pub(super) arrows: Vec<(String, f32, bool)>,
    /// The target's head bone (`FName`), for `head`.
    pub(super) head_bone: Option<u64>,
    /// Recent releases (when, from where, pitch in radians), to time each arrow's flight.
    pub(super) launches: std::collections::VecDeque<(Instant, [f32; 3], f32)>,
    /// The arrows' launch speed and fall (cm/s, cm/s^2) as measured from their own flights,
    /// summed with a count, so far shots are aimed above the target as a player does.
    pub(super) flight: [f32; 3],
    /// The pitch set this tick, for the next release.
    pub(super) pitch: f32,
    /// When an empty weapon was last told to reload.
    pub(super) reloaded: Option<Instant>,
    /// What the player's own arrows struck, by name, with counts.
    pub(super) struck: std::collections::BTreeMap<String, u32>,
    /// The target's last seen position and its smoothed velocity (cm/s), to lead it as a
    /// player does: a Raptor runs several metres while an arrow flies 30 m.
    pub(super) seen: Option<(Instant, [f32; 3])>,
    pub(super) vel: [f32; 3],
    /// The weapon held at the start ("Bow" of `WeapBow_C_0`), taken out again when it
    /// breaks mid-fight.
    pub(super) kind: String,
}

/// An own arrow striking the fight's target, as the hook saw it: the hit's bone `FName`
/// and impact point (names are read on the bench tick, which has the engine).
pub(super) struct OwnImpact {
    pub(super) at: Instant,
    pub(super) bone: [u8; 8],
    pub(super) point: [f32; 3],
    pub(super) on_target: bool,
    pub(super) actor: usize,
}
pub(super) static OWN_IMPACT_LOG: Mutex<Vec<OwnImpact>> = Mutex::new(Vec::new());

/// The creature the `fight` step is hitting, for the hit-effect hooks to match against.
pub(super) static FIGHT_TARGET: AtomicUsize = AtomicUsize::new(0);
/// Client-side counts: our own arrows striking the target (the blood and stuck arrow the
/// player sees, simulated on this machine), the server's projectiles striking it as
/// replicated here, and melee hit effects the server sent (`ClientSpawnMeleeEffects`).
pub(super) static OWN_IMPACTS: AtomicU32 = AtomicU32::new(0);
pub(super) static SERVER_IMPACTS: AtomicU32 = AtomicU32::new(0);
pub(super) static MELEE_FX: AtomicU32 = AtomicU32::new(0);
/// Every projectile impact this game simulated: the server's copies, then the player's own.
pub(super) static SEEN_IMPACTS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
pub(super) static MELEE_FX_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static HIT_HOOKS: OnceLock<bool> = OnceLock::new();

/// `USkinnedMeshComponent::GetBoneName(int32)` and `GetBoneLocation(FName, EBoneSpaces)`;
/// both return through a hidden pointer, and an `FName` goes by value in a register.
pub(super) type GetBoneName = unsafe extern "system" fn(*const u8, *mut [u8; 8], i32) -> *mut [u8; 8];
pub(super) type GetBoneLocation = unsafe extern "system" fn(*const u8, *mut [f32; 3], u64, i32) -> *mut [f32; 3];
pub(super) type MeleeFx = unsafe extern "system" fn(*mut u8, *const c_void, *const c_void);

/// Every projectile impact the game simulates, from `hitreg`'s hook: `own` for the
/// player's own arrows, otherwise the server's copies.
pub fn note_impact(hit: *const u8, actor: usize, own: bool) {
    SEEN_IMPACTS[own as usize].fetch_add(1, Relaxed);
    let target = FIGHT_TARGET.load(Relaxed);
    if target == 0 {
        return;
    }
    if actor == target {
        if own { &OWN_IMPACTS } else { &SERVER_IMPACTS }.fetch_add(1, Relaxed);
    }
    if own {
        // FHitResult: ImpactPoint at +0x20, BoneName at +0x78 (ShooterGame.pdb).
        let point = unsafe { *(hit.add(0x20) as *const [f32; 3]) };
        let bone = unsafe { *(hit.add(0x78) as *const [u8; 8]) };
        if let Ok(mut log) = OWN_IMPACT_LOG.lock() {
            log.push(OwnImpact { at: Instant::now(), bone, point, on_target: actor == target, actor });
        }
    }
}

pub(super) unsafe extern "system" fn melee_fx_hook(this: *mut u8, a: *const c_void, b: *const c_void) {
    MELEE_FX.fetch_add(1, Relaxed);
    unsafe { std::mem::transmute::<usize, MeleeFx>(MELEE_FX_ORIG.load(Acquire))(this, a, b) }
}

/// Hooks the client's melee hit effect once
/// (`AShooterWeapon::ClientSpawnMeleeEffects_Implementation`); projectile impacts come
/// from `hitreg`'s hook. The prologue is this build's.
pub(super) fn install_hit_hooks(e: &Engine) -> bool {
    *HIT_HOOKS.get_or_init(|| {
        const MELEE_FX_PROLOGUE: [u8; 16] = [0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56];
        let Some(fx) = e.melee_fx else {
            say("fight: ClientSpawnMeleeEffects not in the PDB");
            return false;
        };
        match unsafe { crate::host::hook_detour(fx, &MELEE_FX_PROLOGUE, melee_fx_hook as *const () as usize, &MELEE_FX_ORIG) } {
            Ok(_) => true,
            Err(err) => {
                say(&format!("fight: hook at {fx:#x} not installed ({err})"));
                false
            }
        }
    })
}

pub(super) fn fight_counts() -> [u32; 3] {
    [OWN_IMPACTS.load(Relaxed), SERVER_IMPACTS.load(Relaxed), MELEE_FX.load(Relaxed)]
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fight_tick(e: &Engine, r: &mut Run, pc: *mut c_void, secs: f64, reach_cm: f32, hold_s: f32, only: &str, head: bool, from_cm: f32) -> bool {
    let (Some(start), Some(stop)) = (e.start_fire, e.stop_fire) else {
        say("fight: OnStartFire/OnStopFire not in the PDB");
        return true;
    };
    if !install_hit_hooks(e) {
        return true;
    }
    let Some(me) = player_location(pc) else { return false };
    let f = r.fight.get_or_insert_with(|| Fight {
        target: 0,
        started: Instant::now(),
        last_health: 0.0,
        applied: 0,
        damage: 0.0,
        shots: 0,
        holding: None,
        last_fire: None,
        teleports: 0,
        base: fight_counts(),
        pending: Default::default(),
        arrows: Vec::new(),
        head_bone: None,
        launches: Default::default(),
        flight: [0.0; 3],
        pitch: 0.0,
        reloaded: None,
        struck: Default::default(),
        seen: None,
        vel: [0.0; 3],
        kind: weapon_kind(&held_weapon(e, pc).0),
    });
    let all = creatures(e);
    let alive = |t: usize| all.contains(&t) && creature(t as *const u8).is_some_and(|c| c.health > 0.0);
    if f.target == 0 || !alive(f.target) {
        let d2 = |p: [f32; 3]| (0..3).map(|i| (p[i] - me[i]) * (p[i] - me[i])).sum::<f32>();
        let next = all
            .iter()
            .filter(|&&t| only.is_empty() || object_name(e, t as *const u8).to_ascii_lowercase().contains(&only.to_ascii_lowercase()))
            .filter_map(|&t| creature(t as *const u8).filter(|c| c.team < WILD_TEAM_MAX && c.health > 0.0).map(|c| (t, d2(c.at), c.health)))
            .min_by(|x, y| x.1.total_cmp(&y.1));
        // The arrow that killed the old target shows as its last health drop; the others
        // still in flight can't be judged either way and are left out.
        let killed = f.target != 0 && creature(f.target as *const u8).is_some_and(|c| c.health < f.last_health);
        if let Some((_, bone, dist)) = f.pending.pop_front().filter(|_| killed) {
            f.arrows.push((bone, dist, true));
        }
        f.pending.clear();
        f.seen = None;
        f.vel = [0.0; 3];
        if let Some((t, _, health)) = next {
            if f.target != 0 {
                say(&format!("fight: target gone after {} shots; next is {}", f.shots, object_name(e, t as *const u8)));
            }
            f.target = t;
            f.last_health = health;
            f.head_bone = if head { head_bone(e, t as *const u8) } else { None };
        } else if f.target != 0 {
            // Every target is dead (arrows that count kill them fast): the step ends on time.
            say(&format!("fight: no target left after {} shots", f.shots));
            f.target = 0;
        }
        FIGHT_TARGET.store(f.target, Relaxed);
        if let Ok(mut log) = OWN_IMPACT_LOG.lock() {
            log.clear();
        }
    }
    'combat: {
        let Some(c) = (f.target != 0).then(|| creature(f.target as *const u8)).flatten() else {
            if f.holding.take().is_some() {
                unsafe { stop(pc) };
            }
            break 'combat;
        };
        let impacts = OWN_IMPACT_LOG.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
        for i in impacts {
            if let Some(&(at, from, pitch)) = f.launches.iter().rev().find(|l| l.0 < i.at) {
                let t = (i.at - at).as_secs_f32();
                let x = ((i.point[0] - from[0]).powi(2) + (i.point[1] - from[1]).powi(2)).sqrt();
                let v = x / t / pitch.cos();
                let g = 2.0 * (from[2] + v * pitch.sin() * t - i.point[2]) / (t * t);
                if x > 500.0 && (0.1..5.0).contains(&t) && (500.0..20000.0).contains(&v) && (50.0..5000.0).contains(&g) {
                    f.flight = [f.flight[0] + v, f.flight[1] + g, f.flight[2] + 1.0];
                }
            }
            let what = if i.actor == 0 { "nothing".to_string() } else { object_name(e, i.actor as *const u8).trim_end_matches(|c: char| c.is_ascii_digit()).to_string() };
            *f.struck.entry(what).or_default() += 1;
            if !i.on_target {
                continue;
            }
            let bone = fname_string(e, &i.bone);
            let dist = (0..3).map(|k| (i.point[k] - me[k]).powi(2)).sum::<f32>().sqrt();
            f.pending.push_back((i.at, bone, dist));
        }
        if c.health < f.last_health - 0.01 {
            f.applied += 1;
            f.damage += f.last_health - c.health;
            // The server's verdict reaches this client about one round trip after the client's
            // own arrow struck; the oldest struck arrow is the one it answers.
            if let Some((_, bone, dist)) = f.pending.pop_front() {
                f.arrows.push((bone, dist, true));
            }
        }
        f.last_health = c.health;
        while f.pending.front().is_some_and(|p| p.0.elapsed().as_secs_f32() > 2.0) {
            let (_, bone, dist) = f.pending.pop_front().unwrap();
            f.arrows.push((bone, dist, false));
        }
        let gap = ((me[0] - c.at[0]).powi(2) + (me[1] - c.at[1]).powi(2)).sqrt() - c.radius;
        // A target that ran off is followed by one teleport, as a player would run after it; a
        // far-shot fight steps back out once the creature has closed in.
        let ran_off = gap > reach_cm.max(1500.0) && f.last_fire.is_none_or(|t| t.elapsed().as_secs_f64() > 3.0);
        let too_close = from_cm > 0.0 && gap < from_cm * 0.5 && f.last_fire.is_none_or(|t| t.elapsed().as_secs_f64() > 1.0);
        if (ran_off || too_close) && f.holding.is_none() {
            let (dx, dy) = (me[0] - c.at[0], me[1] - c.at[1]);
            let flat = (dx * dx + dy * dy).sqrt().max(1.0);
            let dist = c.radius + 45.0 + if from_cm > 0.0 { (from_cm + reach_cm) * 0.5 } else { reach_cm * 0.5 };
            let _ = console(e, pc, &format!("cheat SetPlayerPos {:.0} {:.0} {:.0}", c.at[0] + dx / flat * dist, c.at[1] + dy / flat * dist, c.at[2] - c.half_height + 100.0));
            f.teleports += 1;
            f.last_fire = Some(Instant::now());
        }
        let now = Instant::now();
        if let Some((t, p)) = f.seen {
            let dt = (now - t).as_secs_f32();
            if dt >= 0.05 {
                for ((v, now_at), was_at) in f.vel.iter_mut().zip(c.at).zip(p) {
                    *v = 0.7 * *v + 0.3 * (now_at - was_at) / dt;
                }
                f.seen = Some((now, c.at));
            }
        } else {
            f.seen = Some((now, c.at));
        }
        let mut aim = f.head_bone.and_then(|b| bone_location(e, f.target as *const u8, b)).unwrap_or(c.at);
        let eye = [me[0], me[1], me[2] + 60.0];
        let speed = if f.flight[2] >= 1.0 { f.flight[0] / f.flight[2] } else { 3000.0 };
        let flight_s = ((aim[0] - eye[0]).powi(2) + (aim[1] - eye[1]).powi(2)).sqrt() / speed;
        for (a, v) in aim.iter_mut().zip(f.vel).take(2) {
            *a += v * flight_s;
        }
        let mut rot = look_at(eye, aim);
        if f.flight[2] >= 1.0 {
            let (v, g) = (f.flight[0] / f.flight[2], f.flight[1] / f.flight[2]);
            let x = ((aim[0] - eye[0]).powi(2) + (aim[1] - eye[1]).powi(2)).sqrt().max(1.0);
            let y = aim[2] - eye[2];
            let d = v.powi(4) - g * (g * x * x + 2.0 * y * v * v);
            // The low arc through the aim point; out of reach, the farthest one (45 degrees).
            rot[0] = if d >= 0.0 { ((v * v - d.sqrt()) / (g * x)).atan().to_degrees() } else { 45.0 };
        }
        f.pitch = rot[0].to_radians();
        let set_rot: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
        unsafe { set_rot(pc, &rot) };
        match f.holding {
            Some(t) if t.elapsed().as_secs_f64() >= hold_s as f64 => {
                unsafe { stop(pc) };
                f.holding = None;
                f.last_fire = Some(Instant::now());
                f.launches.push_back((Instant::now(), [me[0], me[1], me[2] + 60.0], f.pitch));
                if f.launches.len() > 4 {
                    f.launches.pop_front();
                }
            }
            Some(_) => {}
            None if !f.kind.is_empty() && weapon_kind(&held_weapon(e, pc).0) != f.kind => {
                if f.reloaded.is_none_or(|t| t.elapsed().as_secs_f64() >= 3.0) {
                    use_inventory_item(e, pc, &f.kind);
                    f.reloaded = Some(Instant::now());
                }
            }
            // An empty bow fires nothing and the game doesn't always reload it on its own (a
            // weapon equipped before its arrows reached this client), so reload as R does.
            None if held_weapon(e, pc).1 == 0 && current_weapon(pc).is_some_and(|w| unsafe { *((w as *const u8).add(crate::game::field::AShooterWeapon_CurrentAmmo) as *const i32) } > 0) => {
                if let (Some(reload), Some(w)) = (e.start_reload, current_weapon(pc))
                    && f.reloaded.is_none_or(|t| t.elapsed().as_secs_f64() >= 3.0)
                {
                    unsafe { reload(w, false) };
                    f.reloaded = Some(Instant::now());
                }
            }
            None if gap <= reach_cm && gap >= from_cm && f.last_fire.is_none_or(|t| t.elapsed().as_secs_f64() >= 0.9) => {
                unsafe { start(pc) };
                f.holding = Some(Instant::now());
                f.shots += 1;
            }
            None => {}
        }
    }
    r.progress = (Instant::now(), r.ticks);
    if f.started.elapsed().as_secs_f64() < secs || f.holding.is_some() || !f.pending.is_empty() {
        return false;
    }
    let kept = |part: &dyn Fn(&(String, f32, bool)) -> bool| {
        let all: Vec<_> = f.arrows.iter().filter(|a| part(a)).collect();
        format!("{}/{}", all.iter().filter(|a| a.2).count(), all.len())
    };
    let is_head = |a: &(String, f32, bool)| a.0.to_ascii_lowercase().contains("head") || a.0.to_ascii_lowercase().contains("neck") || a.0.to_ascii_lowercase().contains("jaw");
    let mut parts: Vec<String> = f.arrows.iter().map(|a| a.0.clone()).collect();
    parts.sort();
    parts.dedup();
    let by_part: Vec<String> = parts.iter().map(|p| format!("{p} {}", kept(&|a| &a.0 == p))).collect();
    if !f.arrows.is_empty() {
        say(&format!(
            "fight: struck arrows the server applied: all {}, head/neck {}, body {}; under 15 m {}, 15-30 m {}, over 30 m {}; by part: {}; arrows flew at {:.0} cm/s and fell {:.0} cm/s^2 ({} measured)",
            kept(&|_| true),
            kept(&is_head),
            kept(&|a| !is_head(a)),
            kept(&|a| a.1 < 1500.0),
            kept(&|a| (1500.0..3000.0).contains(&a.1)),
            kept(&|a| a.1 >= 3000.0),
            by_part.join(", "),
            f.flight[0] / f.flight[2].max(1.0),
            f.flight[1] / f.flight[2].max(1.0),
            f.flight[2]
        ));
    }
    let (held, clip) = held_weapon(e, pc);
    let ammo = current_weapon(pc).map_or(0, |w| unsafe { *((w as *const u8).add(crate::game::field::AShooterWeapon_CurrentAmmo) as *const i32) });
    let (state, equipped) = current_weapon(pc).map_or((-1, false), |w| {
        use crate::game::field::*;
        let w = w as *const u8;
        let flags = unsafe { *(w.add(AShooterWeapon_bIsEquipped) as *const u32) };
        (unsafe { *(w.add(AShooterWeapon_CurrentState) as *const i32) }, flags & AShooterWeapon_bIsEquipped_MASK != 0)
    });
    let cursor = unsafe { *((pc as *const u8).add(crate::game::field::APlayerController_bShowMouseCursor) as *const u32) } & crate::game::field::APlayerController_bShowMouseCursor_MASK != 0;
    let mode = movement_mode(pc);
    let gates = current_weapon(pc).map_or(String::new(), |w| {
        use crate::game::field::*;
        let w = w as *const u8;
        let bit = |o: usize, m: u32| unsafe { *(w.add(o) as *const u32) } & m != 0;
        format!(
            "in melee swing {}, blueprint check {}, can fire {}",
            bit(AShooterWeapon_bIsInMeleeSwing, AShooterWeapon_bIsInMeleeSwing_MASK),
            unsafe { *w.add(AShooterWeapon_bBPDoClientCheckCanFire) } != 0,
            bit(AShooterWeapon_bCanFire, AShooterWeapon_bCanFire_MASK)
        )
    });
    say(&format!(
        "fight: holding {held} (state {state}, equipped {equipped}, cursor {cursor}, {gates}, movement mode {mode} at {me:?}) with {clip} loaded and {ammo} more; own arrows struck {:?}; impacts this game simulated in the whole run: {} of the player's own arrows, {} of the server's",
        f.struck,
        SEEN_IMPACTS[1].load(Relaxed),
        SEEN_IMPACTS[0].load(Relaxed)
    ));
    let now = fight_counts();
    let [own, server, melee] = [now[0] - f.base[0], now[1] - f.base[1], now[2] - f.base[2]];
    let (shots, applied, damage, teleports) = (f.shots, f.applied, f.damage, f.teleports);
    let target = object_name(e, f.target as *const u8);
    say(&format!(
        "fight: {shots} shots at {target}; the client showed {own} own-arrow hits, {server} server-arrow hits, {melee} melee hit effects; the server applied {applied} hits, {damage:.1} damage ({teleports} teleports)"
    ));
    crate::diag::event(
        "fight_result",
        &format!("{applied} applied of {shots} shots; client blood {own} arrows / {melee} melee"),
        &format!("\"shots\":{shots},\"own_arrow_hits\":{own},\"server_arrow_hits\":{server},\"melee_fx\":{melee},\"applied\":{applied},\"damage\":{damage:.2},\"teleports\":{teleports}"),
    );
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let struck = f.arrows.len();
        let kept = f.arrows.iter().filter(|a| a.2).count();
        let head_struck = f.arrows.iter().filter(|a| is_head(a)).count();
        let head_kept = f.arrows.iter().filter(|a| is_head(a) && a.2).count();
        let _ = writeln!(
            file,
            "result name=fight shots={shots} own_arrow_hits={own} server_arrow_hits={server} melee_fx={melee} applied={applied} damage={damage:.2} struck={struck} struck_applied={kept} head_struck={head_struck} head_applied={head_kept}\n"
        );
    }
    FIGHT_TARGET.store(0, Relaxed);
    r.fight = None;
    true
}

/// One `attack` step: each round stands next to the target, faces it, presses and
/// releases fire, then reads the target's health as the server replicated it.
pub(super) struct Attack {
    pub(super) target: usize,
    pub(super) round: u32,
    pub(super) phase: AttackPhase,
    pub(super) at: Instant,
    pub(super) before: f32,
    pub(super) applied: u32,
    pub(super) damage: f32,
    pub(super) rounds_on_dead: u32,
    pub(super) misplaced: u32,
    /// Distance to the target's capsule and where the target stood when fire was pressed:
    /// a miss with the target close and still is the server's, one after it moved is aim.
    pub(super) press_gap: f32,
    pub(super) press_at: [f32; 3],
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum AttackPhase {
    Place,
    Press,
    Release,
    Read,
}

/// Teams below this are wild creatures (ARK's own split: tribes and players are above).
pub(super) const WILD_TEAM_MAX: i32 = 50_000;

/// A creature's location, capsule radius and half height (scaled), team, and health as
/// replicated to this client.
pub(super) struct Creature {
    pub(super) at: [f32; 3],
    pub(super) radius: f32,
    pub(super) half_height: f32,
    pub(super) team: i32,
    pub(super) health: f32,
}

pub(super) fn creature(actor: *const u8) -> Option<Creature> {
    use crate::game::field::*;
    if actor.is_null() {
        return None;
    }
    let rd = |p: *const u8, off: usize| unsafe { *(p.add(off) as *const *const u8) };
    let root = rd(actor, AActor_RootComponent);
    let capsule = rd(actor, ACharacter_CapsuleComponent);
    let status = rd(actor, APrimalCharacter_MyCharacterStatusComponent);
    if root.is_null() || capsule.is_null() {
        return None;
    }
    let scale = unsafe { *(capsule.add(USceneComponent_RelativeScale3D) as *const [f32; 3]) };
    // The status component's copy reaches every client; the character's own field is the
    // fallback for a creature whose component hasn't replicated yet.
    let replicated = if status.is_null() { 0.0 } else { unsafe { *(status.add(UPrimalCharacterStatusComponent_ReplicatedCurrentStatusValues) as *const f32) } };
    let health = if replicated > 0.0 { replicated } else { unsafe { *(actor.add(APrimalCharacter_ReplicatedCurrentHealth) as *const f32) } };
    Some(Creature {
        at: unsafe { *(root.add(USceneComponent_RelativeLocation) as *const [f32; 3]) },
        radius: unsafe { *(capsule.add(UCapsuleComponent_CapsuleRadius) as *const f32) } * scale[0].abs().max(0.01),
        half_height: unsafe { *(capsule.add(UCapsuleComponent_CapsuleHalfHeight) as *const f32) } * scale[2].abs().max(0.01),
        team: unsafe { *(actor.add(AActor_TargetingTeam) as *const i32) },
        health,
    })
}

/// Every creature in the world, as actor addresses (freed copy of the engine's list).
pub(super) fn creatures(e: &Engine) -> Vec<usize> {
    let (Some(get_all), Some(class)) = (e.get_all, e.dino_class) else { return vec![] };
    let world = unsafe { *(e.world as *const *mut c_void) };
    if world.is_null() {
        return vec![];
    }
    let mut arr = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { get_all(world, class(), &mut arr) };
    let out = (0..arr.num.max(0) as usize).map(|i| unsafe { *arr.data.add(i) } as usize).filter(|&a| a != 0).collect();
    if !arr.data.is_null() {
        unsafe { (e.free)(arr.data as *mut c_void) };
    }
    out
}

pub(super) fn creature_mesh(actor: *const u8) -> *const u8 {
    unsafe { *(actor.add(crate::game::field::ACharacter_Mesh) as *const *const u8) }
}

/// The first bone of a creature's skeleton whose name holds "head", as an `FName`.
pub(super) fn head_bone(e: &Engine, actor: *const u8) -> Option<u64> {
    let get_name = e.bone_name?;
    let mesh = creature_mesh(actor);
    if mesh.is_null() {
        return None;
    }
    let bones = unsafe { &*(mesh.add(crate::game::field::USkinnedMeshComponent_SpaceBases) as *const TArray) };
    for i in 0..bones.num.max(0) {
        let mut name = [0u8; 8];
        unsafe { get_name(mesh, &mut name, i) };
        let text = fname_string(e, &name);
        if text.to_ascii_lowercase().contains("head") {
            say(&format!("fight: aiming at bone {text} ({} bones)", bones.num));
            return Some(u64::from_le_bytes(name));
        }
    }
    say("fight: no head bone; aiming at the body");
    None
}

pub(super) fn bone_location(e: &Engine, actor: *const u8, bone: u64) -> Option<[f32; 3]> {
    let get = e.bone_location?;
    let mesh = creature_mesh(actor);
    if mesh.is_null() {
        return None;
    }
    let mut at = [0f32; 3];
    // EBoneSpaces::WorldSpace
    unsafe { get(mesh, &mut at, bone, 0) };
    Some(at)
}

/// An `FName`'s text.
pub(super) fn fname_string(e: &Engine, name: &[u8; 8]) -> String {
    let Some(f) = e.fname_to_string else { return String::new() };
    let mut out = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { f(name.as_ptr() as *const c_void, &mut out) };
    let text = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { (e.free)(out.data as *mut c_void) };
    }
    text
}

/// An object's name (`UObjectBase::Name` at +0x18, the same in every UE4 build).
pub(super) fn object_name(e: &Engine, obj: *const u8) -> String {
    let Some(f) = e.fname_to_string else { return String::new() };
    if obj.is_null() {
        return "none".into();
    }
    let mut out = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { f(obj.add(0x18) as *const c_void, &mut out) };
    let name = read_fstring(&out);
    if !out.data.is_null() {
        unsafe { (e.free)(out.data as *mut c_void) };
    }
    name
}

/// Full client-side weapon state snapshot for diagnosing reload/clip desync.
#[derive(Clone, Debug)]
pub(super) struct WeaponSnap {
    pub(super) name: String,
    pub(super) clip: i32,
    pub(super) ammo: i32,
    pub(super) state: u32,
    pub(super) pending_reload: bool,
    pub(super) client_already_reloaded: bool,
    pub(super) client_triggers: bool,
    pub(super) wants_auto_reload: bool,
    pub(super) auto_reload_timer: f32,
    pub(super) last_fire_time: f64,
}

pub(super) fn read_weapon(e: &Engine, pc: *mut c_void) -> Option<WeaponSnap> {
    use crate::game::field::*;
    let f = fields()?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let w = unsafe { *(pawn.add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
    if w.is_null() {
        return None;
    }
    Some(WeaponSnap {
        name: object_name(e, w),
        clip: unsafe { *(w.add(AShooterWeapon_CurrentAmmoInClip) as *const i32) },
        ammo: unsafe { *(w.add(AShooterWeapon_CurrentAmmo) as *const i32) },
        state: unsafe { *(w.add(AShooterWeapon_CurrentState) as *const u32) },
        pending_reload: (unsafe { *(w.add(AShooterWeapon_bPendingReload) as *const u32) } & AShooterWeapon_bPendingReload_MASK) != 0,
        client_already_reloaded: unsafe { *(w.add(AShooterWeapon_bClientAlreadyReloaded) as *const u8) } != 0,
        client_triggers: (unsafe { *(w.add(AShooterWeapon_bClientTriggersHandleFiring) as *const u32) } & AShooterWeapon_bClientTriggersHandleFiring_MASK) != 0,
        wants_auto_reload: (unsafe { *(w.add(AShooterWeapon_bWantsToAutoReload) as *const u8) } & (AShooterWeapon_bWantsToAutoReload_MASK as u8)) != 0,
        auto_reload_timer: unsafe { *(w.add(AShooterWeapon_AutoReloadTimer) as *const f32) },
        last_fire_time: unsafe { *(w.add(AShooterWeapon_LastFireTime) as *const f64) },
    })
}

pub(super) fn press_reload(e: &Engine, pc: *mut c_void) -> bool {
    let (Some(f), Some(on_reload)) = (fields(), e.on_reload) else { return false };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *mut c_void) };
    if pawn.is_null() {
        return false;
    }
    unsafe { on_reload(pawn) };
    true
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SrPhase {
    Place,
    WaitReady,
    KiteSprint,
    KiteStop,
    Fire,
    HoldFire,
    DelayReload,
    WaitReload,
    RecoverUnequip,
    RecoverEquip,
}

pub(super) struct ShootReloadState {
    pub(super) target: usize,
    pub(super) round: u32,
    pub(super) phase: SrPhase,
    pub(super) at: Instant,
    pub(super) round_started: Instant,
    pub(super) misplaced: u32,
    pub(super) clip_before: i32,
    pub(super) ammo_before: i32,
    pub(super) last_fire_before: f64,
    pub(super) last_run_before: f64,
    pub(super) kite_start_pos: [f32; 3],
    pub(super) health_before: f32,
    pub(super) saw_fired: bool,
    pub(super) saw_reloading: bool,
    pub(super) ever_already_reloaded: bool,
    pub(super) stuck_since: Option<Instant>,
    pub(super) stuck_logged: bool,
    pub(super) last_retry_r: Option<Instant>,
    pub(super) retry_r_count: u32,
    pub(super) recover_item_id: u64,
    // Aggregate totals across all rounds.
    pub(super) fired_rounds: u32,
    pub(super) not_fired_rounds: u32,
    pub(super) hits: u32,
    pub(super) server_consumed: u32,
    pub(super) restored_no_reload: u32,
    pub(super) stuck_rounds: u32,
    pub(super) hard_stuck_rounds: u32,
    pub(super) stuck_durations_ms: Vec<u64>,
    pub(super) wait_after_anim_ms: Vec<u64>,
    pub(super) weapon_name: String,
}

/// Minimum time (ms) with clip=0, Idle, reload refused to count as a real stuck episode
/// (filters out normal ~150-350 ms RTT while a legitimate server ReloadWeapon RPC is in flight).
pub(super) const REAL_STUCK_THRESHOLD_MS: u64 = 1000;

/// One tick of `shoot-reload`: fires and reloads rapidly against a wild creature, recording
/// every stuck episode (>=1 s clip=0, Idle, reload refused) and how long the client stays stuck.
pub(super) fn shoot_reload_tick(e: &Engine, r: &mut Run, pc: *mut c_void, count: u32, range_cm: f32, hold_s: f32, reload_delay_s: f32, only: &str, kite: bool) -> bool {
    let (Some(start), Some(stop)) = (e.start_fire, e.stop_fire) else {
        fail(e, r, "shoot-reload: OnStartFire/OnStopFire not in the PDB");
        return false;
    };
    if e.on_reload.is_none() {
        fail(e, r, "shoot-reload: AShooterCharacter::OnReload not in the PDB");
        return false;
    }
    let Some(me) = player_location(pc) else { return false };
    let pawn_ptr = fields().map(|f| unsafe { *((pc as *const u8).add(f.pawn) as *const *mut c_void) }).unwrap_or(std::ptr::null_mut());
    if pawn_ptr.is_null() {
        return false;
    }
    let w_opt = read_weapon(e, pc);
    // While recovering from a hard-stuck weapon by unequipping and re-equipping, weapon may temporarily be Fists/none.
    let recovering = r.shoot_reload.as_ref().is_some_and(|s| matches!(s.phase, SrPhase::RecoverUnequip | SrPhase::RecoverEquip));
    if !recovering && w_opt.is_none() {
        if r.since.elapsed().as_secs() >= 5 {
            fail(e, r, "shoot-reload: no weapon equipped");
        }
        return false;
    }
    let a = r.shoot_reload.get_or_insert_with(|| {
        let w = w_opt.as_ref().unwrap();
        ShootReloadState {
            target: 0,
            round: 0,
            phase: SrPhase::Place,
            at: Instant::now(),
            round_started: Instant::now(),
            misplaced: 0,
            clip_before: w.clip,
            ammo_before: w.ammo,
            last_fire_before: w.last_fire_time,
            last_run_before: 0.0,
            kite_start_pos: [0.0; 3],
            health_before: 0.0,
            saw_fired: false,
            saw_reloading: false,
            ever_already_reloaded: false,
            stuck_since: None,
            stuck_logged: false,
            last_retry_r: None,
            retry_r_count: 0,
            recover_item_id: 0,
            fired_rounds: 0,
            not_fired_rounds: 0,
            hits: 0,
            server_consumed: 0,
            restored_no_reload: 0,
            stuck_rounds: 0,
            hard_stuck_rounds: 0,
            stuck_durations_ms: Vec::new(),
            wait_after_anim_ms: Vec::new(),
            weapon_name: w.name.clone(),
        }
    });
    if !recovering {
        if let Some(ref w) = w_opt {
            a.weapon_name = w.name.clone();
            // Remember the current weapon's AssociatedPrimalItem ID so we can unequip+re-equip after a hard stuck.
            use crate::game::field::*;
            let wp = unsafe { *((pawn_ptr as *const u8).add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
            if !wp.is_null() {
                let item = unsafe { *(wp.add(AShooterWeapon_AssociatedPrimalItem) as *const *const u8) };
                if !item.is_null() {
                    a.recover_item_id = unsafe { *(item.add(UPrimalItem_ItemID) as *const u64) };
                }
            }
        }
    }

    if recovering {
        let since = a.at.elapsed().as_secs_f64();
        let held_name = w_opt.as_ref().map(|w| w.name.as_str()).unwrap_or("none");
        match a.phase {
            SrPhase::RecoverUnequip => {
                if !held_name.eq_ignore_ascii_case(&a.weapon_name) || since >= 2.0 {
                    // Now re-equip the weapon item!
                    if let (Some(f), Some(use_item)) = (fields(), e.use_item) {
                        let inv = unsafe { *((pawn_ptr as *const u8).add(crate::game::field::APrimalCharacter_MyInventoryComponent) as *const *mut c_void) };
                        let _ = f;
                        if !inv.is_null() && a.recover_item_id != 0 {
                            unsafe { use_item(pc, inv, a.recover_item_id) };
                        }
                    }
                    a.phase = SrPhase::RecoverEquip;
                    a.at = Instant::now();
                }
            }
            SrPhase::RecoverEquip => {
                let back = w_opt.as_ref().is_some_and(|w| !w.name.to_ascii_lowercase().contains("fists") && w.name != "none" && w.state == 0);
                if back || since >= 3.0 {
                    a.phase = SrPhase::WaitReady;
                    a.at = Instant::now();
                    a.last_retry_r = None;
                }
            }
            _ => {}
        }
        r.progress = (Instant::now(), r.ticks);
        return false;
    }

    let w = w_opt.unwrap();

    let all = creatures(e);
    let alive = |t: usize| all.contains(&t) && creature(t as *const u8).is_some_and(|c| c.health > 0.0);
    if a.target == 0 || !alive(a.target) {
        let d2 = |p: [f32; 3]| (0..3).map(|i| (p[i] - me[i]) * (p[i] - me[i])).sum::<f32>();
        let next = all
            .iter()
            .filter(|&&t| only.is_empty() || object_name(e, t as *const u8).to_ascii_lowercase().contains(&only.to_ascii_lowercase()))
            .filter_map(|&t| creature(t as *const u8).filter(|c| c.team < WILD_TEAM_MAX && c.health > 0.0).map(|c| (t, d2(c.at))))
            .min_by(|x, y| x.1.total_cmp(&y.1));
        let Some((t, d)) = next else {
            if r.since.elapsed().as_secs() >= 10 {
                fail(e, r, &format!("shoot-reload: no living wild creature matching '{only}'"));
            }
            return false;
        };
        if a.target != 0 {
            say(&format!("shoot-reload: target gone after round {}; switching ({:.0} m away)", a.round, d.sqrt() / 100.0));
        }
        a.target = t;
        a.phase = SrPhase::Place;
        a.at = Instant::now();
    }
    let Some(c) = creature(a.target as *const u8) else { return false };
    let face = |pc: *mut c_void, me: [f32; 3]| {
        let rot = look_at([me[0], me[1], me[2] + 60.0], c.at);
        let f: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
        unsafe { f(pc, &rot) };
    };
    let gap = ((me[0] - c.at[0]).powi(2) + (me[1] - c.at[1]).powi(2)).sqrt() - c.radius;
    let since = a.at.elapsed().as_secs_f64();

    let finish_round = |a: &mut ShootReloadState, w_now: &WeaponSnap, c_now: &Creature, raw_wait_ms: Option<u64>, hard_stuck: bool| -> bool {
        let hit = c_now.health < a.health_before - 0.01;
        let consumed = w_now.ammo < a.ammo_before;
        a.round += 1;
        if a.saw_fired {
            a.fired_rounds += 1;
        } else {
            a.not_fired_rounds += 1;
        }
        if hit {
            a.hits += 1;
        }
        if consumed {
            a.server_consumed += 1;
        }
        if let Some(ms) = raw_wait_ms {
            a.wait_after_anim_ms.push(ms);
        }
        let real_stuck = hard_stuck || raw_wait_ms.is_some_and(|ms| ms >= REAL_STUCK_THRESHOLD_MS);
        let restored = a.saw_fired && !consumed && w_now.clip > 0 && !real_stuck;
        if restored {
            a.restored_no_reload += 1;
        }
        if real_stuck {
            a.stuck_rounds += 1;
            a.stuck_durations_ms.push(raw_wait_ms.unwrap_or(0));
        }
        if hard_stuck {
            a.hard_stuck_rounds += 1;
        }
        let cycle_ms = a.round_started.elapsed().as_millis() as u64;
        crate::diag::event(
            "shoot_reload_round",
            &format!(
                "round {}/{count}: {} fired={} consumed={} hit={} real_stuck={} wait={}ms hard={} restored={} clip={}->{} ammo={}->{} state={} already_reloaded={} retries={} ({cycle_ms}ms)",
                a.round, w_now.name, a.saw_fired, consumed, hit, real_stuck, raw_wait_ms.unwrap_or(0), hard_stuck, restored,
                a.clip_before, w_now.clip, a.ammo_before, w_now.ammo, w_now.state, a.ever_already_reloaded, a.retry_r_count
            ),
            &format!(
                "\"round\":{},\"weapon\":\"{}\",\"kite\":{kite},\"fired\":{},\"consumed\":{},\"hit\":{},\"stuck\":{},\"wait_ms\":{},\"stuck_ms\":{},\"hard_stuck\":{},\"restored\":{},\"clip_before\":{},\"clip_after\":{},\"ammo_before\":{},\"ammo\":{},\"already_reloaded\":{},\"retries\":{},\"cycle_ms\":{}",
                a.round, w_now.name, a.saw_fired, consumed, hit, real_stuck, raw_wait_ms.unwrap_or(0), if real_stuck { raw_wait_ms.unwrap_or(0) } else { 0 }, hard_stuck, restored,
                a.clip_before, w_now.clip, a.ammo_before, w_now.ammo, a.ever_already_reloaded, a.retry_r_count, cycle_ms
            ),
        );
        if a.round >= count {
            let mut durs = a.stuck_durations_ms.clone();
            durs.sort_unstable();
            let mean_ms = if durs.is_empty() { 0.0 } else { durs.iter().sum::<u64>() as f64 / durs.len() as f64 };
            let p50_ms = durs.get(durs.len() / 2).copied().unwrap_or(0);
            let max_ms = durs.last().copied().unwrap_or(0);
            let mut waits = a.wait_after_anim_ms.clone();
            waits.sort_unstable();
            let wait_p50 = waits.get(waits.len() / 2).copied().unwrap_or(0);
            let wait_max = waits.last().copied().unwrap_or(0);
            let pct = if a.round > 0 { a.stuck_rounds as f64 * 100.0 / a.round as f64 } else { 0.0 };
            say(&format!(
                "shoot-reload: {} kite={kite} rounds={} fired={} consumed={} hits={} stuck={}/{} ({pct:.1}%) hard_stuck={} restored={} stuck_ms(mean={mean_ms:.0},p50={p50_ms},max={max_ms}) wait_ms(p50={wait_p50},max={wait_max})",
                a.weapon_name, a.round, a.fired_rounds, a.server_consumed, a.hits, a.stuck_rounds, a.round, a.hard_stuck_rounds, a.restored_no_reload
            ));
            crate::diag::event(
                "shoot_reload_result",
                &format!("{} kite={kite} stuck {}/{} ({pct:.1}%) hard={} restored={} mean={mean_ms:.0}ms max={max_ms}ms", a.weapon_name, a.stuck_rounds, a.round, a.hard_stuck_rounds, a.restored_no_reload),
                &format!(
                    "\"weapon\":\"{}\",\"kite\":{kite},\"rounds\":{},\"fired\":{},\"consumed\":{},\"not_fired\":{},\"hits\":{},\"stuck\":{},\"stuck_pct\":{:.2},\"hard_stuck\":{},\"restored\":{},\"stuck_mean_ms\":{:.0},\"stuck_p50_ms\":{},\"stuck_max_ms\":{},\"wait_p50_ms\":{},\"wait_max_ms\":{}",
                    a.weapon_name, a.round, a.fired_rounds, a.server_consumed, a.not_fired_rounds, a.hits, a.stuck_rounds, pct, a.hard_stuck_rounds, a.restored_no_reload, mean_ms, p50_ms, max_ms, wait_p50, wait_max
                ),
            );
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
                let _ = writeln!(
                    f,
                    "result name=shoot_reload weapon={} kite={kite} rounds={} fired={} consumed={} hits={} stuck={} stuck_pct={:.2} hard_stuck={} restored={} stuck_mean_ms={:.0} stuck_p50_ms={} stuck_max_ms={} wait_p50_ms={} wait_max_ms={}\n",
                    a.weapon_name, a.round, a.fired_rounds, a.server_consumed, a.hits, a.stuck_rounds, pct, a.hard_stuck_rounds, a.restored_no_reload, mean_ms, p50_ms, max_ms, wait_p50, wait_max
                );
            }
            return true;
        }
        false
    };

    match a.phase {
        SrPhase::Place => {
            if gap > 45.0 + range_cm + 200.0 || a.round == 0 {
                let (dx, dy) = (me[0] - c.at[0], me[1] - c.at[1]);
                let flat = (dx * dx + dy * dy).sqrt().max(1.0);
                let dist = c.radius + 45.0 + range_cm;
                let spot = [c.at[0] + dx / flat * dist, c.at[1] + dy / flat * dist, c.at[2] - c.half_height + 100.0];
                let _ = console(e, pc, &format!("cheat SetPlayerPos {:.0} {:.0} {:.0}", spot[0], spot[1], spot[2]));
            }
            a.phase = SrPhase::WaitReady;
            a.at = Instant::now();
            a.last_retry_r = None;
        }
        SrPhase::WaitReady => {
            face(pc, me);
            if gap > 45.0 + range_cm + 250.0 {
                if since >= 1.5 {
                    a.misplaced += 1;
                    if a.misplaced >= 10 {
                        r.shoot_reload = None;
                        fail(e, r, &format!("shoot-reload: still {gap:.0} cm from target after 10 teleports"));
                        return false;
                    }
                    a.phase = SrPhase::Place;
                    a.at = Instant::now();
                }
                r.progress = (Instant::now(), r.ticks);
                return false;
            }
            a.misplaced = 0;
            if w.clip > 0 && w.state == 0 && !w.pending_reload {
                a.phase = if kite { SrPhase::KiteSprint } else { SrPhase::Fire };
                a.at = Instant::now();
            } else if w.clip == 0 && w.state == 0 && !w.pending_reload {
                if w.ammo <= 0 {
                    let round_num = a.round + 1;
                    r.shoot_reload = None;
                    fail(e, r, &format!("shoot-reload: out of ammo before round {round_num}"));
                    return false;
                }
                if a.last_retry_r.is_none_or(|t| t.elapsed().as_millis() >= 400) {
                    press_reload(e, pc);
                    a.last_retry_r = Some(Instant::now());
                }
                if since >= 8.0 {
                    let round_num = a.round + 1;
                    r.shoot_reload = None;
                    fail(e, r, &format!("shoot-reload: weapon stayed empty before round {round_num} (state={} already_reloaded={})", w.state, w.client_already_reloaded));
                    return false;
                }
            } else if since >= 8.0 {
                let round_num = a.round + 1;
                r.shoot_reload = None;
                fail(e, r, &format!("shoot-reload: weapon never returned to Idle before round {round_num} (state={} pending={})", w.state, w.pending_reload));
                return false;
            }
        }
        SrPhase::KiteSprint => {
            // Turn toward the strafe direction and sprint forward for 0.45 s: ARK's
            // APrimalCharacter::IsRunning requires dot(velocity, look_forward) >= RunMinVelocityRotDot,
            // so turning and sprinting forward via MoveForward(1.0) (then snapping back to shoot) is real player kiting.
            if let (Some(set_run), Some(move_fwd)) = (e.set_running, e.move_forward) {
                if since < 0.02 {
                    a.kite_start_pos = me;
                }
                let (dx, dy) = (c.at[0] - me[0], c.at[1] - me[1]);
                let flat = (dx * dx + dy * dy).sqrt().max(1.0);
                let sign = if a.round % 2 == 0 { 1.0f32 } else { -1.0f32 };
                let dir = [-dy / flat * sign, dx / flat * sign, 0.0];
                let yaw = dir[1].atan2(dir[0]).to_degrees();
                let rot = [0.0f32, yaw, 0.0];
                let set_rot: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
                unsafe {
                    set_rot(pc, &rot);
                    set_run(pawn_ptr, true);
                    move_fwd(pawn_ptr, 1.0);
                    if let Some(add_move) = e.add_movement {
                        add_move(pawn_ptr, &dir, 1.0, false);
                    }
                }
                if since >= 0.45 {
                    unsafe { set_run(pawn_ptr, false) };
                    a.last_run_before = unsafe { *((pawn_ptr as *const u8).add(crate::game::field::APrimalCharacter_LastRunningTime) as *const f64) };
                    let moved = ((me[0] - a.kite_start_pos[0]).powi(2) + (me[1] - a.kite_start_pos[1]).powi(2)).sqrt();
                    if a.round < 3 {
                        say(&format!("shoot-reload: kite sprint r{} moved={moved:.0}cm last_run={:.2}", a.round + 1, a.last_run_before));
                    }
                    face(pc, me);
                    a.phase = SrPhase::KiteStop;
                    a.at = Instant::now();
                }
            } else {
                a.phase = SrPhase::Fire;
                a.at = Instant::now();
            }
        }
        SrPhase::KiteStop => {
            // Human stop-to-shoot timings right past the client's 0.25 s sprint cooldown:
            // client CanFire passes locally, while server may still see LastRunningTime < 0.25 s.
            face(pc, me);
            const POST_SPRINT: [f64; 5] = [0.255, 0.27, 0.29, 0.34, 0.42];
            let wait_s = POST_SPRINT[(a.round as usize) % POST_SPRINT.len()];
            if since >= wait_s {
                a.phase = SrPhase::Fire;
                a.at = Instant::now();
            }
        }
        SrPhase::Fire => {
            face(pc, me);
            a.round_started = Instant::now();
            a.clip_before = w.clip;
            a.ammo_before = w.ammo;
            a.last_fire_before = w.last_fire_time;
            a.health_before = c.health;
            a.saw_fired = false;
            a.saw_reloading = false;
            a.ever_already_reloaded = w.client_already_reloaded;
            a.stuck_since = None;
            a.stuck_logged = false;
            a.last_retry_r = None;
            a.retry_r_count = 0;
            unsafe { start(pc) };
            a.phase = SrPhase::HoldFire;
            a.at = Instant::now();
        }
        SrPhase::HoldFire => {
            face(pc, me);
            if w.clip < a.clip_before || (w.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                a.saw_fired = true;
            }
            if since >= hold_s as f64 {
                unsafe { stop(pc) };
                if let Some(w2) = read_weapon(e, pc) {
                    if w2.clip < a.clip_before || (w2.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                        a.saw_fired = true;
                    }
                }
                if reload_delay_s < 0.0 {
                    a.phase = SrPhase::WaitReload;
                    a.at = Instant::now();
                } else if reload_delay_s <= 0.001 {
                    press_reload(e, pc);
                    a.phase = SrPhase::WaitReload;
                    a.at = Instant::now();
                } else {
                    a.phase = SrPhase::DelayReload;
                    a.at = Instant::now();
                }
            }
        }
        SrPhase::DelayReload => {
            face(pc, me);
            if w.clip < a.clip_before || (w.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                a.saw_fired = true;
            }
            if since >= reload_delay_s as f64 {
                press_reload(e, pc);
                a.phase = SrPhase::WaitReload;
                a.at = Instant::now();
            }
        }
        SrPhase::WaitReload => {
            face(pc, me);
            if w.clip < a.clip_before || (w.last_fire_time - a.last_fire_before).abs() > 1e-6 {
                a.saw_fired = true;
            }
            if w.state == 2 || w.pending_reload {
                a.saw_reloading = true;
            }
            if w.client_already_reloaded {
                a.ever_already_reloaded = true;
            }

            // Round done once clip is loaded and weapon is back to Idle.
            if w.clip > 0 && w.state == 0 && !w.pending_reload && (a.saw_fired || since >= 0.45) {
                let raw_wait_ms = a.stuck_since.map(|t| t.elapsed().as_millis() as u64);
                if let Some(ms) = raw_wait_ms {
                    if ms >= REAL_STUCK_THRESHOLD_MS {
                        crate::diag::event(
                            "weapon_stuck_recovered",
                            &format!("round {}: {} unstuck after {ms} ms (clip={} state={} retries={})", a.round + 1, w.name, w.clip, w.state, a.retry_r_count),
                            &format!("\"round\":{},\"weapon\":\"{}\",\"stuck_ms\":{ms},\"clip\":{},\"retries\":{}", a.round + 1, w.name, w.clip, a.retry_r_count),
                        );
                    }
                }
                if finish_round(a, &w, &c, raw_wait_ms, false) {
                    r.shoot_reload = None;
                    return true;
                }
                a.phase = if gap > 45.0 + range_cm + 200.0 {
                    SrPhase::Place
                } else if kite {
                    SrPhase::KiteSprint
                } else {
                    SrPhase::Fire
                };
                a.at = Instant::now();
                r.progress = (Instant::now(), r.ticks);
                return false;
            }

            // Detect stuck: empty clip, Idle (not reloading), and pressing Reload does not start a reload.
            let reload_ended_empty = a.saw_reloading && w.clip == 0 && w.state == 0 && !w.pending_reload;
            let never_started_empty = !a.saw_reloading
                && w.clip == 0
                && w.state == 0
                && !w.pending_reload
                && since >= 0.35
                && (reload_delay_s >= 0.0 || !w.wants_auto_reload || w.auto_reload_timer <= 0.0);

            if reload_ended_empty || never_started_empty {
                if w.ammo <= 0 {
                    let round_num = a.round + 1;
                    r.shoot_reload = None;
                    fail(e, r, &format!("shoot-reload: out of ammo during round {round_num}"));
                    return false;
                }
                if a.last_retry_r.is_none_or(|t| t.elapsed().as_millis() >= 200) {
                    press_reload(e, pc);
                    a.retry_r_count += 1;
                    a.last_retry_r = Some(Instant::now());
                    if let Some(w2) = read_weapon(e, pc) {
                        if w2.clip == 0 && w2.state == 0 && !w2.pending_reload && a.stuck_since.is_none() {
                            a.stuck_since = Some(Instant::now());
                        }
                    }
                }
                if let Some(st) = a.stuck_since {
                    let ms = st.elapsed().as_millis() as u64;
                    // Log once when the wait crosses 1.0 s (real stuck episode, not normal RTT).
                    if ms >= REAL_STUCK_THRESHOLD_MS && !a.stuck_logged {
                        a.stuck_logged = true;
                        crate::diag::event(
                            "weapon_stuck",
                            &format!(
                                "round {}: {} STUCK >=1s (clip=0, state=0, reload refused; already_reloaded={} saw_reloading={} ammo={})",
                                a.round + 1, w.name, w.client_already_reloaded, a.saw_reloading, w.ammo
                            ),
                            &format!(
                                "\"round\":{},\"weapon\":\"{}\",\"already_reloaded\":{},\"saw_reloading\":{},\"ammo\":{}",
                                a.round + 1, w.name, w.client_already_reloaded, a.saw_reloading, w.ammo
                            ),
                        );
                    }
                    if ms >= 6000 {
                        crate::diag::event(
                            "weapon_stuck_timeout",
                            &format!("round {}: {} still stuck after {ms} ms (clip={} state={} already_reloaded={}); unequipping to recover", a.round + 1, w.name, w.clip, w.state, w.client_already_reloaded),
                            &format!("\"round\":{},\"weapon\":\"{}\",\"stuck_ms\":{ms},\"already_reloaded\":{}", a.round + 1, w.name, w.client_already_reloaded),
                        );
                        if finish_round(a, &w, &c, Some(ms), true) {
                            r.shoot_reload = None;
                            return true;
                        }
                        // Unequip & re-equip the weapon to unstick before the next round (as a player must).
                        put_away_weapon(e, pc);
                        a.phase = SrPhase::RecoverUnequip;
                        a.at = Instant::now();
                        r.progress = (Instant::now(), r.ticks);
                        return false;
                    }
                }
            } else if since >= 8.0 {
                let ms = a.stuck_since.map_or((since * 1000.0) as u64, |t| t.elapsed().as_millis() as u64);
                crate::diag::event(
                    "weapon_stuck_timeout",
                    &format!("round {}: {} state={} hung for {ms} ms (clip={} pending={} already_reloaded={})", a.round + 1, w.name, w.state, w.clip, w.pending_reload, w.client_already_reloaded),
                    &format!("\"round\":{},\"weapon\":\"{}\",\"stuck_ms\":{ms},\"state\":{},\"pending\":{},\"already_reloaded\":{}", a.round + 1, w.name, w.state, w.pending_reload, w.client_already_reloaded),
                );
                if finish_round(a, &w, &c, Some(ms), true) {
                    r.shoot_reload = None;
                    return true;
                }
                put_away_weapon(e, pc);
                a.phase = SrPhase::RecoverUnequip;
                a.at = Instant::now();
                r.progress = (Instant::now(), r.ticks);
                return false;
            }
        }
        SrPhase::RecoverUnequip | SrPhase::RecoverEquip => {}
    }
    r.progress = (Instant::now(), r.ticks);
    false
}

/// The player's `EMovementMode` (3 is swimming, where a bow doesn't fire); -1 without a body.
pub(super) fn movement_mode(pc: *mut c_void) -> i32 {
    use crate::game::field::*;
    let Some(f) = fields() else { return -1 };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return -1;
    }
    let cm = unsafe { *(pawn.add(ACharacter_CharacterMovement) as *const *const u8) };
    if cm.is_null() { -1 } else { unsafe { *cm.add(UCharacterMovementComponent_MovementMode) as i32 } }
}

pub(super) fn current_weapon(pc: *mut c_void) -> Option<*mut c_void> {
    let f = fields()?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let w = unsafe { *(pawn.add(crate::game::field::AShooterCharacter_CurrentWeapon) as *const *mut c_void) };
    (!w.is_null()).then_some(w)
}

/// The player's weapon in hand and the ammo loaded in it.
pub(super) fn held_weapon(e: &Engine, pc: *mut c_void) -> (String, i32) {
    use crate::game::field::*;
    let Some(f) = fields() else { return (String::new(), 0) };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return ("none".into(), 0);
    }
    let w = unsafe { *(pawn.add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
    let clip = if w.is_null() { 0 } else { unsafe { *(w.add(AShooterWeapon_CurrentAmmoInClip) as *const i32) } };
    let item = if w.is_null() { std::ptr::null() } else { unsafe { *(w.add(AShooterWeapon_AssociatedPrimalItem) as *const *const u8) } };
    // A broken weapon in hand fires nothing; name it so `equip` takes another.
    if !item.is_null() && e.item_broken.is_some_and(|broken| unsafe { broken(item) }) {
        return (format!("broken {}", object_name(e, w)), clip);
    }
    (object_name(e, w), clip)
}

/// "Bow" for `WeapBow_C_0`; empty for a broken weapon or none.
pub(super) fn weapon_kind(held: &str) -> String {
    held.strip_prefix("Weap").and_then(|s| s.split("_C_").next()).unwrap_or("").to_string()
}

/// Uses an item in the player's inventory whose name holds `name` and that isn't broken
/// (a saved character keeps the worn-out ones of earlier runs); false when there is none yet.
pub(super) fn use_inventory_item(e: &Engine, pc: *mut c_void, name: &str) -> bool {
    use crate::game::field::*;
    let (Some(f), Some(use_item)) = (fields(), e.use_item) else { return false };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return false;
    }
    let inv = unsafe { *(pawn.add(APrimalCharacter_MyInventoryComponent) as *const *mut u8) };
    if inv.is_null() {
        return false;
    }
    let items = unsafe { &*(inv.add(UPrimalInventoryComponent_InventoryItems) as *const TArray) };
    let want = name.to_ascii_lowercase();
    for i in (0..items.num.max(0) as usize).rev() {
        let item = unsafe { *items.data.add(i) } as *const u8;
        let item_name = object_name(e, item);
        if item_name.to_ascii_lowercase().contains(&want) && !e.item_broken.is_some_and(|broken| unsafe { broken(item) }) {
            // Order is the array's; the newest is not always last, so log which one.
            let id = unsafe { *(item.add(UPrimalItem_ItemID) as *const u64) };
            say(&format!("equip: using {item_name}"));
            unsafe { use_item(pc, inv as *mut c_void, id) };
            return true;
        }
    }
    false
}

/// Drags the newest inventory item matching `ammo_name` onto the newest item matching `weapon_name`.
pub(super) fn attach_inventory_ammo(e: &Engine, pc: *mut c_void, ammo_name: &str, weapon_name: &str) -> bool {
    use crate::game::field::*;
    let (Some(f), Some(use_with)) = (fields(), e.use_item_with_item) else { return false };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return false;
    }
    let inv = unsafe { *(pawn.add(APrimalCharacter_MyInventoryComponent) as *const *mut u8) };
    if inv.is_null() {
        return false;
    }
    let items = unsafe { &*(inv.add(UPrimalInventoryComponent_InventoryItems) as *const TArray) };
    let want_ammo = ammo_name.to_ascii_lowercase();
    let want_weapon = weapon_name.to_ascii_lowercase();
    let mut ammo_found: Option<(u64, String)> = None;
    let mut weapon_found: Option<(u64, String)> = None;
    for i in (0..items.num.max(0) as usize).rev() {
        let item = unsafe { *items.data.add(i) } as *const u8;
        let item_name = object_name(e, item);
        let lower = item_name.to_ascii_lowercase();
        let id = unsafe { *(item.add(UPrimalItem_ItemID) as *const u64) };
        if ammo_found.is_none() && lower.contains(&want_ammo) {
            ammo_found = Some((id, item_name));
        } else if weapon_found.is_none() && lower.contains(&want_weapon) {
            weapon_found = Some((id, item_name));
        }
        if ammo_found.is_some() && weapon_found.is_some() {
            break;
        }
    }
    let (Some((aid, aname)), Some((wid, wname))) = (ammo_found, weapon_found) else { return false };
    say(&format!("attach-ammo: applying {aname} -> {wname}"));
    unsafe { use_with(pc, inv as *mut c_void, aid, wid, 0) };
    true
}

/// Uses the item behind the weapon in hand again, which puts it away (fists come out).
pub(super) fn put_away_weapon(e: &Engine, pc: *mut c_void) {
    use crate::game::field::*;
    let (Some(f), Some(use_item)) = (fields(), e.use_item) else { return };
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return;
    }
    let w = unsafe { *(pawn.add(AShooterCharacter_CurrentWeapon) as *const *const u8) };
    let inv = unsafe { *(pawn.add(APrimalCharacter_MyInventoryComponent) as *const *mut c_void) };
    let item = if w.is_null() { std::ptr::null() } else { unsafe { *(w.add(AShooterWeapon_AssociatedPrimalItem) as *const *const u8) } };
    if item.is_null() || inv.is_null() {
        return;
    }
    say(&format!("equip: putting away {}", object_name(e, w)));
    unsafe { use_item(pc, inv, *(item.add(UPrimalItem_ItemID) as *const u64)) };
}

pub(super) fn player_location(pc: *mut c_void) -> Option<[f32; 3]> {
    let f = fields()?;
    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };
    if pawn.is_null() {
        return None;
    }
    let root = unsafe { *(pawn.add(f.root_component) as *const *const u8) };
    (!root.is_null()).then(|| unsafe { *(root.add(f.relative_location) as *const [f32; 3]) })
}

/// Pitch and yaw (degrees) from `from` to `to`.
pub(super) fn look_at(from: [f32; 3], to: [f32; 3]) -> [f32; 3] {
    let (dx, dy, dz) = (to[0] - from[0], to[1] - from[1], to[2] - from[2]);
    let flat = (dx * dx + dy * dy).sqrt();
    [dz.atan2(flat).to_degrees(), dy.atan2(dx).to_degrees(), 0.0]
}

/// One tick of an `attack` step; true when every round is done.
pub(super) fn attack_tick(e: &Engine, r: &mut Run, pc: *mut c_void, count: u32, range_cm: f32, hold_s: f32, only: &str) -> bool {
    let (Some(start), Some(stop)) = (e.start_fire, e.stop_fire) else {
        say("attack: OnStartFire/OnStopFire not in the PDB");
        return true;
    };
    let Some(me) = player_location(pc) else { return false };
    let a = r.attack.get_or_insert_with(|| Attack {
        target: 0,
        round: 0,
        phase: AttackPhase::Place,
        at: Instant::now(),
        before: 0.0,
        applied: 0,
        damage: 0.0,
        rounds_on_dead: 0,
        misplaced: 0,
        press_gap: 0.0,
        press_at: [0.0; 3],
    });
    let all = creatures(e);
    // A target that died or left relevancy is replaced by the nearest living wild creature.
    let alive = |t: usize| all.contains(&t) && creature(t as *const u8).is_some_and(|c| c.health > 0.0);
    if a.target == 0 || !alive(a.target) {
        let d2 = |p: [f32; 3]| (0..3).map(|i| (p[i] - me[i]) * (p[i] - me[i])).sum::<f32>();
        let next = all
            .iter()
            .filter(|&&t| only.is_empty() || object_name(e, t as *const u8).to_ascii_lowercase().contains(&only.to_ascii_lowercase()))
            .filter_map(|&t| creature(t as *const u8).filter(|c| c.team < WILD_TEAM_MAX && c.health > 0.0).map(|c| (t, d2(c.at))))
            .min_by(|x, y| x.1.total_cmp(&y.1));
        let Some((t, d)) = next else { return false };
        if a.target != 0 {
            say(&format!("attack: target gone after round {}; next nearest wild creature {:.0} m away", a.round, d.sqrt() / 100.0));
        }
        a.target = t;
        a.phase = AttackPhase::Place;
    }
    let Some(c) = creature(a.target as *const u8) else { return false };
    let face = |pc: *mut c_void, me: [f32; 3]| {
        let rot = look_at([me[0], me[1], me[2] + 60.0], c.at);
        let f: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
        unsafe { f(pc, &rot) };
    };
    let since = a.at.elapsed().as_secs_f64();
    match a.phase {
        AttackPhase::Place => {
            let (dx, dy) = (me[0] - c.at[0], me[1] - c.at[1]);
            let flat = (dx * dx + dy * dy).sqrt().max(1.0);
            let dist = c.radius + 45.0 + range_cm;
            let spot = [c.at[0] + dx / flat * dist, c.at[1] + dy / flat * dist, c.at[2] - c.half_height + 100.0];
            let _ = console(e, pc, &format!("cheat SetPlayerPos {:.0} {:.0} {:.0}", spot[0], spot[1], spot[2]));
            a.phase = AttackPhase::Press;
            a.at = Instant::now();
        }
        AttackPhase::Press => {
            // Swing only once the teleport has landed next to the target; a target that
            // moved off meanwhile gets the player placed again. The gap is from the player's
            // centre (45 cm of it the player's own body); a punch reaches about 1.1 m of it.
            let gap = ((me[0] - c.at[0]).powi(2) + (me[1] - c.at[1]).powi(2)).sqrt() - c.radius;
            if gap > 45.0 + range_cm + 30.0 {
                if since >= 1.5 {
                    a.misplaced += 1;
                    if a.misplaced >= 10 {
                        r.attack = None;
                        fail(e, r, &format!("attack: still {gap:.0} cm from the target after 10 teleports (are cheats on?)"));
                        return false;
                    }
                    a.phase = AttackPhase::Place;
                }
                r.progress = (Instant::now(), r.ticks);
                return false;
            }
            a.misplaced = 0;
            face(pc, me);
            a.before = c.health;
            a.press_gap = gap;
            a.press_at = c.at;
            unsafe { start(pc) };
            a.phase = AttackPhase::Release;
            a.at = Instant::now();
        }
        AttackPhase::Release if since >= hold_s as f64 => {
            face(pc, me);
            unsafe { stop(pc) };
            a.phase = AttackPhase::Read;
            a.at = Instant::now();
        }
        AttackPhase::Read if since >= 1.6 => {
            let after = c.health;
            let hit = after < a.before - 0.01;
            a.round += 1;
            if hit {
                a.applied += 1;
                a.damage += a.before - after;
            }
            if after <= 0.0 {
                a.rounds_on_dead += 1;
            }
            let moved = ((c.at[0] - a.press_at[0]).powi(2) + (c.at[1] - a.press_at[1]).powi(2)).sqrt();
            let (weapon, clip) = held_weapon(e, pc);
            let target = object_name(e, a.target as *const u8);
            crate::diag::event(
                "attack_round",
                &format!(
                    "round {}: {target} health {:.1} -> {:.1}{} ({weapon}, {clip} loaded; {:.0} cm away at the press, moved {moved:.0} cm by the read)",
                    a.round,
                    a.before,
                    after,
                    if hit { "" } else { " (not applied)" },
                    a.press_gap
                ),
                &format!(
                    "\"round\":{},\"before\":{:.2},\"after\":{:.2},\"applied\":{hit},\"press_gap_cm\":{:.0},\"moved_cm\":{moved:.0},\"team\":{}",
                    a.round, a.before, after, a.press_gap, c.team
                ),
            );
            if a.round >= count {
                let (applied, damage) = (a.applied, a.damage);
                say(&format!("attack: {applied} of {count} attacks applied by the server, {damage:.1} damage in all"));
                crate::diag::event(
                    "attack_result",
                    &format!("{applied}/{count} applied"),
                    &format!("\"attempts\":{count},\"applied\":{applied},\"damage\":{damage:.2}"),
                );
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
                    let _ = writeln!(f, "result name=attack attempts={count} applied={applied} damage={damage:.2}\n");
                }
                r.attack = None;
                return true;
            }
            a.phase = AttackPhase::Place;
            a.at = Instant::now();
        }
        _ => {}
    }
    // Every round is progress; a stall here is a broken step, not a slow fight.
    r.progress = (Instant::now(), r.ticks);
    false
}
