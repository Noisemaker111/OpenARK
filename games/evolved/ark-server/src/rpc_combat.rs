//! Typed server combat RPCs (`Server*` -> `Client*`/`Multicast*` events).
//!
//! Stage 88.44 Track 4: the RPC surface for weapons, projectiles, C4,
//! grapples, consumables, death/respawn, and level-ups, layered on the
//! audited `ark-gameplay` combat model (`combat_full`). Every dispatch
//! returns typed [`CombatClientEvent`]s instead of mutating wire state
//! directly, so the net bridge can serialize them 1:1 later.

use std::collections::{BTreeMap, HashSet};

use ark_gameplay::Vec3;
use ark_gameplay::buffs::BuffTargetKind;
use ark_gameplay::combat::ArmorConfig;
use ark_gameplay::combat_full::{
    BuffKind, CombatTickEnv, Combatant, Consumable, Corpse, DeathBag, ExplosiveDef, GrappleState,
    HitBone, ProjectileState, WeaponDef, WeaponInstance, apply_consumable, buff_def,
    explosive_damage_at,
};
use ark_gameplay::status::{Stat, StatMultipliers, XpRamp};

// ---------------------------------------------------------------------------
// RPCs (client -> server)
// ---------------------------------------------------------------------------

/// One inbound combat RPC.
#[derive(Clone, Debug, PartialEq)]
pub enum CombatServerRpc {
    /// `ServerStartFire` (`AShooterWeapon::StartFire`): fires the held weapon.
    StartFire { player: u64 },
    /// `ServerStopFire`: releases automatic fire (cosmetic hold state).
    StopFire { player: u64 },
    /// Hitscan resolution against a registered target (pellet count from weapon).
    FireHitscan { attacker: u64, target: u64, bone: HitBone },
    /// `ServerFireProjectile`: spawns a gravity-stepped projectile.
    FireProjectile { player: u64, origin: Vec3, direction: Vec3 },
    /// Melee swing (`AShooterWeapon` melee arc) against a registered target.
    MeleeAttack {
        attacker: u64,
        target: u64,
        attacker_yaw_deg: f32,
        bone: HitBone,
    },
    /// Bola thrown at a registered target.
    ThrowBola { attacker: u64, target: u64 },
    /// `StartReload` with the player's reserve ammo count.
    Reload { player: u64, reserve_ammo: u32 },
    /// Plants a C4 charge at `pos` (consumes the held C4 def).
    PlaceC4 { player: u64, charge_id: u64, pos: Vec3 },
    /// Remote C4 detonation.
    DetonateC4 { player: u64, charge_id: u64 },
    /// Grapple fired at `anchor` (from the player's registered position).
    GrappleFire { player: u64, anchor: Vec3 },
    /// Grapple reel-in step.
    GrappleReel { player: u64, dt: f32 },
    GrappleDetach { player: u64 },
    /// Use a consumable item (narcotic/narcoberry/stimberry effects).
    UseConsumable { player: u64, kind: Consumable },
    /// Applies a named buff (food buffs, statuses) to a combatant.
    ApplyBuff { target: u64, kind: BuffKind, causer: u64 },
    /// Cleanses all debuffs from a combatant.
    Cleanse { target: u64 },
    /// `ServerRequestRespawn` (only valid while dead).
    RequestRespawn { player: u64 },
    /// Suicide (`Die` with no killer).
    Suicide { player: u64 },
    /// Level-up stat spend (`ServerLevelUpStat`-family behavior).
    LevelUpStat { player: u64, stat: Stat },
    /// `ServerFireProjectileEx(Origin, ShootDir, Speed, RandomSeed)`.
    FireProjectileEx { player: u64, origin: Vec3, direction: Vec3, speed: f32, random_seed: i32 },
    /// `ServerHit` (chainsaw hit tick).
    Hit { player: u64 },
    /// `ServerPreFire(StartLocation, EndLocation)`.
    PreFire { player: u64, start: Vec3, end: Vec3 },
    /// `ServerNotifyShotOrigin(Origin, Impacts, ShootDirs)`.
    NotifyShotOrigin { player: u64, origin: Vec3, impacts: u32, shoot_dirs: u32 },
    /// `ServerStopWeaponFire` / `ServerStopWeaponAltFire` (weapon Object arg).
    StopWeaponFire { player: u64, alt: bool },
    /// `ServerToggleAccessory`.
    ToggleAccessory { player: u64 },
    /// `ServerActivateWeapon(bActivate, ActivationID)`.
    ActivateWeapon { player: u64, activate: bool, activation_id: i32 },
    /// `ServerCancelActivation`.
    CancelActivation { player: u64 },
    /// `ServerSwitchAmmoType` (cycles the active ammo type on ballista/weapon).
    SwitchAmmoType { player: u64 },
    /// `ServerSetTargeting(bNewTargeting)`.
    SetTargeting { player: u64, targeting: bool },
    /// `ServerSetPullString(bIsPulling)`.
    SetPullString { player: u64, pulling: bool },
    /// `ServerSetCharging(StartTime)`.
    SetCharging { player: u64, start_time: f64 },
    /// `ServerDetonateExplosives` (detonates caller's placed charges).
    DetonateExplosives { player: u64 },
    /// `ServerRequestToggleWeapon(mission/character Object)`.
    RequestToggleWeapon { player: u64 },
    /// `ServerGiveDefaultWeapon`.
    GiveDefaultWeapon { player: u64 },
    /// `ServerClearSwitchingWeapon(bOnlyIfDefaultWeapon, bClientRequestNextWeaponID)`.
    ClearSwitchingWeapon { player: u64, only_if_default: bool, client_request_next: bool },
    /// `ServerBeginShootFX`.
    BeginShootFX { player: u64 },
    /// `ServerTickShootFX`.
    TickShootFX { player: u64 },
    /// `ServerStopShootFX`.
    StopShootFX { player: u64 },
    /// `ServerNotifyShot(Impacts, ShootDirs)` (instant weapon shot report).
    NotifyShot { player: u64, impacts: u32, shoot_dirs: u32 },
}

/// Per-player extended weapon contract state ported from the stock `AShooterWeapon`
/// `Server*` surface (activation, accessory, charge, targeting, shot FX, ammo type).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WeaponContractState {
    pub accessory_active: bool,
    pub activated: bool,
    pub activation_id: i32,
    pub targeting: bool,
    pub pull_string: bool,
    pub charging: bool,
    pub charging_start_time: f64,
    pub default_weapon_count: u32,
    pub switching_cleared: bool,
    pub switching_next_weapon_requests: u32,
    pub shoot_fx_active: bool,
    pub shoot_fx_ticks: u32,
    pub pre_fire: Option<([f32; 3], [f32; 3])>,
    pub last_shot_origin: Option<[f32; 3]>,
    pub shots_notified: u32,
    pub last_impacts: u32,
    pub last_shoot_dirs: u32,
    pub ammo_type_index: u8,
    /// Stock `AShooterWeapon::WeaponAmmoItemTemplate`: the ONE ammo item class
    /// loaded in the weapon (CDO default at equip; changed by ammo-onto-weapon
    /// use / ammo switch). Reserve counting and ConsumeAmmoItem target ONLY it.
    pub loaded_ammo_class: Option<String>,
    /// Rounds the in-flight reload will move from the inventory stack into the
    /// clip (stock `ReloadWeapon` take); consumed from the real stack when the
    /// reload completes (`ConsumeAmmoItem` on reload). 0 = no consume pending.
    pub pending_reload_take: u32,
    /// Ammo class `pending_reload_take` will consume (the class loaded when the
    /// reload started; stock consumes the template current at reload end, which
    /// cannot change mid-reload because switching cancels it — same value).
    pub pending_reload_class: Option<String>,
    pub hit_ticks: u32,
    pub toggle_weapon_requests: u32,
    pub detonated_charges: u32,
    pub last_projectile_speed: Option<f32>,
    pub last_projectile_seed: Option<i32>,
}

/// One outbound combat event (server -> client / multicast).
#[derive(Clone, Debug, PartialEq)]
pub enum CombatClientEvent {
    WeaponFiredMulticast { player: u64, weapon: &'static str, pellets: u32 },
    FireRejected { player: u64, reason: String },
    HitNotify {
        attacker: u64,
        target: u64,
        damage: f32,
        instant_torpor: f32,
        over_time_torpor: f32,
        armor_durability_loss: f32,
    },
    KnockedOut { target: u64, torpor: f32 },
    WokeUp { target: u64 },
    ProjectileSpawned { id: u64, owner: u64, pos: Vec3 },
    ProjectileHit { id: u64, target: u64, damage: f32 },
    ProjectileExpired { id: u64 },
    Explosion { pos: Vec3, damage: f32, radius_cm: f32 },
    ReloadStarted { player: u64, ready_at: f64 },
    ReloadCompleted { player: u64, loaded_ammo: u32 },
    ReloadRejected { player: u64, reason: String },
    C4Placed { player: u64, charge_id: u64, pos: Vec3 },
    C4Detonated { player: u64, charge_id: u64, pos: Vec3 },
    GrappleAttached { player: u64, anchor: Vec3, rope_length_cm: f32 },
    GrappleReeled { player: u64, pos: Vec3 },
    GrappleDetached { player: u64 },
    ConsumableUsed { player: u64, kind: Consumable },
    BuffApplied { target: u64, kind: BuffKind },
    BuffRejected { target: u64, kind: BuffKind },
    Cleansed { target: u64, removed: usize },
    StatusUpdated { player: u64, health: f32, max_health: f32, torpor: f32, stamina: f32 },
    Died { player: u64, tribe_log_entry: String },
    DeathBagSpawned { owner: u64, bag: DeathBag },
    CorpseSpawned { owner: u64 },
    Respawned { player: u64 },
    /// Stage 150-B: authoritative clip/reserve snapshot after fire, reload
    /// start/completion, so clients replicate `CurrentAmmo`-style state
    /// instead of guessing from the multicast alone.
    AmmoUpdated { player: u64, loaded_ammo: u32, reserve_ammo: u32 },
    /// A buff lapsed during [`CombatRpcDispatcher::tick_combatants`].
    BuffExpired { target: u64, class: String },
    /// A structure turret fired (`ClientsFireProjectile` analogue) and the
    /// shot's resolved damage against `target` (0 when the shot missed the
    /// combat registry).
    TurretFired { structure_id: u64, target: u64, damage: f32, ammo_spent: i32 },
    LevelUpApplied { player: u64, stat: Stat, new_level: i32 },
    LevelUpRejected { player: u64, stat: Stat },
}

/// Per-player combat state held by the dispatcher.
#[derive(Clone, Debug)]
pub struct PlayerCombatState {
    pub combatant: Combatant,
    pub weapon: WeaponInstance,
    pub reserve_ammo: u32,
    pub grapple: Option<GrappleState>,
    pub firing: bool,
}

/// A planted C4 charge awaiting remote detonation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedCharge {
    pub id: u64,
    pub owner: u64,
    pub pos: Vec3,
    pub def: ExplosiveDef,
}

/// Stateful dispatcher: registered combatants + weapons + projectiles + C4.
#[derive(Clone, Debug)]
pub struct CombatRpcDispatcher {
    pub players: BTreeMap<u64, PlayerCombatState>,
    pub projectiles: Vec<ProjectileState>,
    pub charges: Vec<PlacedCharge>,
    pub armor_cfg: ArmorConfig,
    pub stat_multipliers: StatMultipliers,
    pub xp_ramp: XpRamp,
    /// Stage 150-B: live corpses/death bags awaiting decay expiry (the world
    /// flush spawns the bag actor from the `DeathBagSpawned` event; this list
    /// owns the lifetime so `tick_decay` can retire them).
    pub corpses: Vec<Corpse>,
    pub death_bags: Vec<DeathBag>,
    /// Extended `AShooterWeapon`/`AShooterWeapon_*` contract state per player.
    pub weapon_contracts: BTreeMap<u64, WeaponContractState>,
    /// Players whose combat-layer respawn just succeeded this packet batch.
    /// The runtime's `ServerRequestRespawn` teleport handler consumes this so
    /// an alive player cannot free-teleport to a bed (stock `on_respawn` is a
    /// no-op while alive, and the teleport must be too).
    pub respawned_pending: HashSet<u64>,
    next_projectile_id: u64,
}

/// Corpse harvest lifetime (matches the 30 min death-bag lifetime).
pub const CORPSE_LIFETIME_SECS: f64 = ark_gameplay::combat_full::DEATH_BAG_LIFETIME_SECS;

fn vec3_finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

impl Default for CombatRpcDispatcher {
    fn default() -> Self {
        Self {
            players: BTreeMap::new(),
            projectiles: Vec::new(),
            charges: Vec::new(),
            armor_cfg: ArmorConfig::default(),
            stat_multipliers: StatMultipliers::official_defaults(),
            xp_ramp: XpRamp::stock_player(50),
            corpses: Vec::new(),
            death_bags: Vec::new(),
            weapon_contracts: BTreeMap::new(),
            respawned_pending: HashSet::new(),
            next_projectile_id: 1,
        }
    }
}

impl CombatRpcDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_player(
        &mut self,
        combatant: Combatant,
        weapon: WeaponDef,
        reserve_ammo: u32,
        max_durability: f32,
    ) {
        let id = combatant.id;
        self.players.insert(
            id,
            PlayerCombatState {
                combatant,
                weapon: WeaponInstance::new(weapon, max_durability),
                reserve_ammo,
                grapple: None,
                firing: false,
            },
        );
    }

    fn status_event(&self, player: u64) -> CombatClientEvent {
        let c = &self.players[&player].combatant;
        CombatClientEvent::StatusUpdated {
            player,
            health: c.status.current_values[Stat::Health.index()],
            max_health: c.status.max_values[Stat::Health.index()],
            torpor: c.status.current_values[Stat::Torpidity.index()],
            stamina: c.status.current_values[Stat::Stamina.index()],
        }
    }

    fn death_events(&mut self, player: u64, killer: &str, now: f64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return Vec::new();
        };
        let Some(outcome) = state.combatant.die(killer, now, killer.is_empty()) else {
            return Vec::new();
        };
        self.corpses.push(outcome.corpse.clone());
        let mut events = vec![
            CombatClientEvent::CorpseSpawned { owner: player },
            CombatClientEvent::Died {
                player,
                tribe_log_entry: outcome.tribe_log_entry,
            },
        ];
        if let Some(bag) = outcome.death_bag {
            self.death_bags.push(bag.clone());
            events.push(CombatClientEvent::DeathBagSpawned { owner: player, bag });
        }
        events
    }

    fn ammo_event(&self, player: u64) -> CombatClientEvent {
        let state = &self.players[&player];
        Self::ammo_event_for(player, state)
    }

    fn ammo_event_for(player: u64, state: &PlayerCombatState) -> CombatClientEvent {
        CombatClientEvent::AmmoUpdated {
            player,
            loaded_ammo: state.weapon.loaded_ammo,
            reserve_ammo: state.reserve_ammo,
        }
    }

    /// Completes any reloads whose time has come; call each tick.
    pub fn tick_reloads(&mut self, now: f64) -> Vec<CombatClientEvent> {
        let mut events = Vec::new();
        for (id, state) in self.players.iter_mut() {
            if state.weapon.tick_reload(now, &mut state.reserve_ammo) {
                events.push(CombatClientEvent::ReloadCompleted {
                    player: *id,
                    loaded_ammo: state.weapon.loaded_ammo,
                });
                events.push(CombatClientEvent::AmmoUpdated {
                    player: *id,
                    loaded_ammo: state.weapon.loaded_ammo,
                    reserve_ammo: state.reserve_ammo,
                });
            }
        }
        events
    }

    /// Stage 150-B: steps every registered combatant through
    /// [`Combatant::tick_combat`] (buff expiry, status drain, torpor-over-time,
    /// exhaustion, KO/wake, death) and translates transitions into typed
    /// events. Dead combatants are skipped by `tick_combat` itself.
    pub fn tick_combatants(&mut self, dt: f32, now: f64) -> Vec<CombatClientEvent> {
        if dt <= 0.0 {
            return Vec::new();
        }
        let mut events = Vec::new();
        let ids: Vec<u64> = self.players.keys().copied().collect();
        for id in ids {
            let out = {
                let state = self.players.get_mut(&id).unwrap();
                // Water state from the combatant position (stock status tick
                // drains oxygen only while submerged): in/near water uses the
                // same `z <= WATER_SURFACE_Z_CM + 120` convention as drinking.
                let surface = crate::gameplay_world::WATER_SURFACE_Z_CM;
                let z = state.combatant.position.z;
                let env = CombatTickEnv {
                    now,
                    dt,
                    inventory_weight: state.combatant.status.current_values[ark_gameplay::status::Stat::Weight.index()],
                    is_swimming: z <= surface + 120.0,
                    is_submerged: z <= surface - 60.0,
                    ..Default::default()
                };
                state.combatant.tick_combat(&env)
            };
            if out.xp_granted > 0.0 {
                let ramp = self.xp_ramp.clone();
                self.players.get_mut(&id).unwrap().combatant.status.add_experience(out.xp_granted, &ramp);
            }
            for class in &out.expired_buffs {
                events.push(CombatClientEvent::BuffExpired { target: id, class: class.clone() });
            }
            if out.fell_unconscious {
                let torpor = self.players[&id].combatant.status.current_values[Stat::Torpidity.index()];
                events.push(CombatClientEvent::KnockedOut { target: id, torpor });
            }
            if out.woke_up {
                events.push(CombatClientEvent::WokeUp { target: id });
            }
            if out.died {
                events.extend(self.death_events(id, "", now));
            } else if out.torpor_dot_applied != 0.0 || out.exhausted_torpor_applied != 0.0 {
                events.push(self.status_event(id));
            }
        }
        events
    }

    /// Retires corpses/death bags past their lifetimes. Returns the owner ids
    /// whose corpse or bag decayed this tick (world actors are removed by the
    /// flush/sync layer when the corresponding spawned markers clear).
    pub fn tick_decay(&mut self, now: f64) -> Vec<u64> {
        let mut decayed = Vec::new();
        let before = self.corpses.len();
        self.corpses.retain(|c| {
            let live = now - c.created_at < CORPSE_LIFETIME_SECS;
            if !live {
                decayed.push(c.owner_id);
            }
            live
        });
        let _ = before;
        self.death_bags.retain(|b| {
            let live = !b.is_expired(now);
            if !live {
                decayed.push(b.owner_id);
            }
            live
        });
        decayed.sort_unstable();
        decayed.dedup();
        decayed
    }

    /// Stage 150-B: applies one turret shot to the registered combatant
    /// (`target_id`, or the dino combatant at `DINO_COMBATANT_ID_OFFSET` +
    /// `target_id` when the caller passed a dino record id). Emits the
    /// multicast `TurretFired` plus the usual hit/KO/death events.
    pub fn apply_turret_hit(&mut self, structure_id: u64, target_id: u64, damage: f32, ammo_spent: i32, now: f64) -> Vec<CombatClientEvent> {
        let resolved = if self.players.contains_key(&target_id) {
            Some(target_id)
        } else if self.players.contains_key(&(crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + target_id)) {
            Some(crate::live_world_sync::DINO_COMBATANT_ID_OFFSET + target_id)
        } else {
            None
        };
        let mut damage_dealt = 0.0f32;
        let mut events = Vec::new();
        if let Some(target) = resolved {
            let dt_cfg = ark_gameplay::combat::DamageTypeConfig::default();
            events = self.apply_hit_to(target, damage, dt_cfg, HitBone::Body, 1.0, false, 0.0, now);
            if let Some(CombatClientEvent::HitNotify { damage: d, .. }) = events.first() {
                damage_dealt = *d;
            }
        }
        events.insert(
            0,
            CombatClientEvent::TurretFired { structure_id, target: target_id, damage: damage_dealt, ammo_spent },
        );
        events
    }

    /// Steps live projectiles; hits registered combatants (sphere test) and
    /// explodes explosive projectiles on the first registered victim in range.
    pub fn tick_projectiles(&mut self, dt: f32, now: f64) -> Vec<CombatClientEvent> {
        let mut events = Vec::new();
        let mut i = 0;
        while i < self.projectiles.len() {
            let proj = &mut self.projectiles[i];
            let prev = proj.step(dt);
            let next = proj.pos;
            let proj_id = proj.id;
            let proj_owner = proj.owner;
            let damage = proj.damage;
            let damage_type = proj.damage_type;
            let explosive = proj.explosive;

            // Find first registered victim hit by this segment (never self-hit the shooter).
            let mut hit_target: Option<u64> = None;
            for (id, state) in self.players.iter() {
                if state.combatant.dead || (proj_owner != 0 && *id == proj_owner) {
                    continue;
                }
                let center = state.combatant.position;
                let torso = Vec3::new(center.x, center.y, center.z + 45.0);
                let radius = state.combatant.radius_cm.max(95.0);
                if ark_gameplay::combat_full::segment_hits_sphere(prev, next, center, radius)
                    .is_some()
                    || ark_gameplay::combat_full::segment_hits_sphere(prev, next, torso, radius)
                        .is_some()
                {
                    hit_target = Some(*id);
                    break;
                }
            }

            if let Some(target) = hit_target {
                self.projectiles[i].alive = false;
                if let Some(def) = explosive {
                    events.push(CombatClientEvent::Explosion {
                        pos: next,
                        damage: def.explosion_damage,
                        radius_cm: def.explosion_radius_cm,
                    });
                    events.extend(self.apply_explosion(def, next, 0, now));
                } else if damage > 0.0 {
                    let events_hit = self.apply_hit_to(
                        target,
                        damage,
                        damage_type,
                        HitBone::Body,
                        1.0,
                        false,
                        0.0,
                        now,
                    );
                    events.push(CombatClientEvent::ProjectileHit {
                        id: proj_id,
                        target,
                        damage,
                    });
                    events.extend(events_hit);
                }
            } else if !self.projectiles[i].alive {
                if let Some(def) = explosive {
                    events.push(CombatClientEvent::Explosion {
                        pos: next,
                        damage: def.explosion_damage,
                        radius_cm: def.explosion_radius_cm,
                    });
                    events.extend(self.apply_explosion(def, next, 0, now));
                } else {
                    events.push(CombatClientEvent::ProjectileExpired { id: proj_id });
                }
            }
            if self.projectiles[i].alive {
                i += 1;
            } else {
                self.projectiles.remove(i);
            }
        }
        events
    }

    /// Applies radial explosive damage to every registered combatant in
    /// range of `pos` (excluding `ignore_owner` when non-zero).
    pub fn apply_explosion(
        &mut self,
        def: ExplosiveDef,
        pos: Vec3,
        ignore_owner: u64,
        now: f64,
    ) -> Vec<CombatClientEvent> {
        let mut events = Vec::new();
        let ids: Vec<u64> = self.players.keys().copied().collect();
        for id in ids {
            if id == ignore_owner {
                continue;
            }
            let dist = {
                let c = &self.players[&id].combatant;
                if c.dead {
                    continue;
                }
                c.position.dist(pos)
            };
            let dmg = explosive_damage_at(&def, dist);
            if dmg <= 0.0 {
                continue;
            }
            let dt_cfg = ark_gameplay::combat::DamageTypeConfig {
                allow_bone_multiplier: false,
                ..Default::default()
            };
            events.extend(self.apply_hit_to(id, dmg, dt_cfg, HitBone::Body, 1.0, false, 0.0, now));
        }
        events
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_hit_to(
        &mut self,
        target: u64,
        base_damage: f32,
        damage_type: ark_gameplay::combat::DamageTypeConfig,
        bone: HitBone,
        attacker_melee_display: f32,
        attacker_mate_boosted: bool,
        attacker_rider_imprint: f32,
        now: f64,
    ) -> Vec<CombatClientEvent> {
        let cfg = self.armor_cfg;
        let Some(state) = self.players.get_mut(&target) else {
            return Vec::new();
        };
        let outcome = state.combatant.apply_hit(
            base_damage,
            damage_type,
            bone,
            attacker_melee_display,
            attacker_mate_boosted,
            attacker_rider_imprint,
            &cfg,
            now,
        );
        let mut events = vec![CombatClientEvent::HitNotify {
            attacker: 0,
            target,
            damage: outcome.damage.final_damage,
            instant_torpor: outcome.damage.instant_torpor,
            over_time_torpor: outcome.damage.over_time_torpor,
            armor_durability_loss: outcome.damage.armor_durability_loss,
        }];
        if outcome.knocked_out {
            events.push(CombatClientEvent::KnockedOut {
                target,
                torpor: state.combatant.status.current_values[Stat::Torpidity.index()],
            });
        }
        if outcome.died {
            events.extend(self.death_events(target, "", now));
        }
        events
    }

    /// Routes one RPC and returns the resulting client events.
    pub fn dispatch(&mut self, rpc: CombatServerRpc, now: f64) -> Vec<CombatClientEvent> {
        match rpc {
            CombatServerRpc::StartFire { player } => self.on_start_fire(player, now),
            CombatServerRpc::StopFire { player } => {
                if let Some(state) = self.players.get_mut(&player) {
                    state.firing = false;
                }
                Vec::new()
            }
            CombatServerRpc::FireHitscan { attacker, target, bone } => {
                self.on_fire_hitscan(attacker, target, bone, now)
            }
            CombatServerRpc::FireProjectile { player, origin, direction } => {
                self.on_fire_projectile(player, origin, direction, now)
            }
            CombatServerRpc::MeleeAttack { attacker, target, attacker_yaw_deg, bone } => {
                self.on_melee(attacker, target, attacker_yaw_deg, bone, now)
            }
            CombatServerRpc::ThrowBola { attacker, target } => self.on_bola(attacker, target, now),
            CombatServerRpc::Reload { player, reserve_ammo } => self.on_reload(player, reserve_ammo, now),
            CombatServerRpc::PlaceC4 { player, charge_id, pos } => {
                self.on_place_c4(player, charge_id, pos)
            }
            CombatServerRpc::DetonateC4 { player, charge_id } => {
                self.on_detonate_c4(player, charge_id, now)
            }
            CombatServerRpc::GrappleFire { player, anchor } => self.on_grapple_fire(player, anchor, now),
            CombatServerRpc::GrappleReel { player, dt } => self.on_grapple_reel(player, dt),
            CombatServerRpc::GrappleDetach { player } => {
                if let Some(state) = self.players.get_mut(&player) {
                    state.grapple = None;
                }
                vec![CombatClientEvent::GrappleDetached { player }]
            }
            CombatServerRpc::UseConsumable { player, kind } => {
                self.on_consumable(player, kind, now)
            }
            CombatServerRpc::ApplyBuff { target, kind, causer } => {
                self.on_apply_buff(target, kind, causer)
            }
            CombatServerRpc::Cleanse { target } => self.on_cleanse(target),
            CombatServerRpc::RequestRespawn { player } => self.on_respawn(player),
            CombatServerRpc::Suicide { player } => self.death_events(player, "", now),
            CombatServerRpc::LevelUpStat { player, stat } => self.on_level_up(player, stat),
            CombatServerRpc::FireProjectileEx { player, origin, direction, speed, random_seed } => {
                self.on_fire_projectile_ex(player, origin, direction, speed, random_seed, now)
            }
            CombatServerRpc::Hit { player } => self.on_chainsaw_hit(player),
            CombatServerRpc::PreFire { player, start, end } => {
                self.on_pre_fire(player, start, end)
            }
            CombatServerRpc::NotifyShotOrigin { player, origin, impacts, shoot_dirs } => {
                self.on_notify_shot_origin(player, origin, impacts, shoot_dirs)
            }
            CombatServerRpc::StopWeaponFire { player, alt } => {
                self.on_stop_weapon_fire(player, alt)
            }
            CombatServerRpc::ToggleAccessory { player } => self.on_toggle_accessory(player),
            CombatServerRpc::ActivateWeapon { player, activate, activation_id } => {
                self.on_activate_weapon(player, activate, activation_id)
            }
            CombatServerRpc::CancelActivation { player } => self.on_cancel_activation(player),
            CombatServerRpc::SwitchAmmoType { player } => self.on_switch_ammo_type(player),
            CombatServerRpc::SetTargeting { player, targeting } => {
                self.on_set_targeting(player, targeting)
            }
            CombatServerRpc::SetPullString { player, pulling } => {
                self.on_set_pull_string(player, pulling)
            }
            CombatServerRpc::SetCharging { player, start_time } => {
                self.on_set_charging(player, start_time)
            }
            CombatServerRpc::DetonateExplosives { player } => {
                self.on_detonate_explosives(player, now)
            }
            CombatServerRpc::RequestToggleWeapon { player } => {
                self.on_request_toggle_weapon(player)
            }
            CombatServerRpc::GiveDefaultWeapon { player } => self.on_give_default_weapon(player),
            CombatServerRpc::ClearSwitchingWeapon { player, only_if_default, client_request_next } => {
                self.on_clear_switching_weapon(player, only_if_default, client_request_next)
            }
            CombatServerRpc::BeginShootFX { player } => self.on_shoot_fx(player, 0),
            CombatServerRpc::TickShootFX { player } => self.on_shoot_fx(player, 1),
            CombatServerRpc::StopShootFX { player } => self.on_shoot_fx(player, 2),
            CombatServerRpc::NotifyShot { player, impacts, shoot_dirs } => {
                self.on_notify_shot(player, impacts, shoot_dirs)
            }
        }
    }

    fn contract_state(&mut self, player: u64) -> &mut WeaponContractState {
        self.weapon_contracts.entry(player).or_default()
    }

    fn contract_ammo_event(&self, player: u64) -> CombatClientEvent {
        match self.players.get(&player) {
            Some(state) => Self::ammo_event_for(player, state),
            None => CombatClientEvent::AmmoUpdated { player, loaded_ammo: 0, reserve_ammo: 0 },
        }
    }

    fn weapon_reject(&self, player: u64, reason: &str) -> Vec<CombatClientEvent> {
        vec![CombatClientEvent::FireRejected { player, reason: reason.to_string() }]
    }

    fn ensure_weapon_player(&mut self, player: u64) -> bool {
        self.players.contains_key(&player)
    }

    fn on_fire_projectile_ex(
        &mut self,
        player: u64,
        origin: Vec3,
        direction: Vec3,
        speed: f32,
        random_seed: i32,
        now: f64,
    ) -> Vec<CombatClientEvent> {
        if !vec3_finite(origin) || !vec3_finite(direction) || !speed.is_finite() || speed <= 0.0 {
            return self.weapon_reject(player, "FireProjectileEx non-finite or non-positive args");
        }
        let Some(state) = self.players.get_mut(&player) else {
            return self.weapon_reject(player, "unknown player");
        };
        if state.combatant.dead || state.combatant.buffs.prevents_attack() {
            return self.weapon_reject(player, "cannot fire");
        }
        let shot = match state.weapon.try_fire(now) {
            Ok(s) => s,
            Err(reject) => return self.weapon_reject(player, &format!("{reject:?}")),
        };
        let def = state.weapon.def;
        let id = self.next_projectile_id;
        self.next_projectile_id += 1;
        self.projectiles.push(
            ProjectileState::spawn(
                id,
                origin,
                direction,
                speed.max(1.0),
                def.gravity_scale,
                def.base_damage,
                def.damage_type,
                def.explosive,
            )
            .with_owner(player),
        );
        let contract = self.contract_state(player);
        contract.last_projectile_speed = Some(speed);
        contract.last_projectile_seed = Some(random_seed);
        let ammo = self.ammo_event(player);
        vec![
            CombatClientEvent::WeaponFiredMulticast { player, weapon: def.name, pellets: shot.pellets },
            CombatClientEvent::ProjectileSpawned { id, owner: player, pos: origin },
            ammo,
        ]
    }

    fn on_chainsaw_hit(&mut self, player: u64) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let state = &self.players[&player];
        if state.combatant.dead || state.combatant.buffs.prevents_attack() {
            return self.weapon_reject(player, "cannot hit");
        }
        let weapon = state.weapon.def.name;
        let contract = self.contract_state(player);
        contract.hit_ticks = contract.hit_ticks.saturating_add(1);
        let ammo = self.contract_ammo_event(player);
        vec![
            CombatClientEvent::WeaponFiredMulticast { player, weapon, pellets: 1 },
            ammo,
        ]
    }

    fn on_pre_fire(&mut self, player: u64, start: Vec3, end: Vec3) -> Vec<CombatClientEvent> {
        if !vec3_finite(start) || !vec3_finite(end) {
            return self.weapon_reject(player, "PreFire non-finite vector");
        }
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        {
            let contract = self.contract_state(player);
            contract.pre_fire = Some(([start.x, start.y, start.z], [end.x, end.y, end.z]));
        }
        vec![self.contract_ammo_event(player)]
    }

    fn on_notify_shot_origin(
        &mut self,
        player: u64,
        origin: Vec3,
        impacts: u32,
        shoot_dirs: u32,
    ) -> Vec<CombatClientEvent> {
        if !vec3_finite(origin) {
            return self.weapon_reject(player, "NotifyShotOrigin non-finite origin");
        }
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let weapon = self.players[&player].weapon.def.name;
        {
            let contract = self.contract_state(player);
            contract.last_shot_origin = Some([origin.x, origin.y, origin.z]);
            contract.last_impacts = impacts;
            contract.last_shoot_dirs = shoot_dirs;
            contract.shots_notified = contract.shots_notified.saturating_add(1);
        }
        let ammo = self.contract_ammo_event(player);
        vec![
            CombatClientEvent::WeaponFiredMulticast { player, weapon, pellets: shoot_dirs.max(1) },
            ammo,
        ]
    }

    fn on_stop_weapon_fire(&mut self, player: u64, alt: bool) -> Vec<CombatClientEvent> {
        if let Some(state) = self.players.get_mut(&player) {
            state.firing = false;
        }
        let contract = self.contract_state(player);
        contract.targeting = false;
        let _ = alt;
        vec![self.contract_ammo_event(player)]
    }

    fn on_toggle_accessory(&mut self, player: u64) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.accessory_active = !contract.accessory_active;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_activate_weapon(&mut self, player: u64, activate: bool, activation_id: i32) -> Vec<CombatClientEvent> {
        if activation_id < 0 {
            return self.weapon_reject(player, "ActivateWeapon negative ActivationID");
        }
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.activated = activate;
        contract.activation_id = activation_id;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_cancel_activation(&mut self, player: u64) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.activated = false;
        contract.activation_id = 0;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_switch_ammo_type(&mut self, player: u64) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.ammo_type_index = contract.ammo_type_index.wrapping_add(1) % 4;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_set_targeting(&mut self, player: u64, targeting: bool) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.targeting = targeting;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_set_pull_string(&mut self, player: u64, pulling: bool) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.pull_string = pulling;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_set_charging(&mut self, player: u64, start_time: f64) -> Vec<CombatClientEvent> {
        if !start_time.is_finite() || start_time < 0.0 {
            return self.weapon_reject(player, "SetCharging non-finite/negative StartTime");
        }
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.charging = true;
        contract.charging_start_time = start_time;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_detonate_explosives(&mut self, player: u64, now: f64) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let ids: Vec<u64> = self
            .charges
            .iter()
            .filter(|c| c.owner == player)
            .map(|c| c.id)
            .collect();
        if ids.is_empty() {
            return self.weapon_reject(player, "no placed explosives owned by player");
        }
        let mut events = Vec::new();
        for id in ids {
            events.extend(self.on_detonate_c4(player, id, now));
        }
        let contract = self.contract_state(player);
        contract.detonated_charges = contract.detonated_charges.saturating_add(1);
        events
    }

    fn on_request_toggle_weapon(&mut self, player: u64) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.toggle_weapon_requests = contract.toggle_weapon_requests.saturating_add(1);
        contract.targeting = !contract.targeting;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_give_default_weapon(&mut self, player: u64) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.default_weapon_count = contract.default_weapon_count.saturating_add(1);
        contract.switching_cleared = true;
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_clear_switching_weapon(
        &mut self,
        player: u64,
        only_if_default: bool,
        client_request_next: bool,
    ) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        contract.switching_cleared = true;
        if client_request_next {
            contract.switching_next_weapon_requests =
                contract.switching_next_weapon_requests.saturating_add(1);
        }
        if only_if_default {
            contract.default_weapon_count = contract.default_weapon_count.max(1);
        }
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_shoot_fx(&mut self, player: u64, action: u8) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let contract = self.contract_state(player);
        match action {
            0 => {
                contract.shoot_fx_active = true;
                contract.shoot_fx_ticks = 0;
            }
            1 => {
                if !contract.shoot_fx_active {
                    return self.weapon_reject(player, "TickShootFX without active FX");
                }
                contract.shoot_fx_ticks = contract.shoot_fx_ticks.saturating_add(1);
            }
            _ => {
                contract.shoot_fx_active = false;
            }
        }
        let ammo = self.contract_ammo_event(player);
        vec![ammo]
    }

    fn on_notify_shot(&mut self, player: u64, impacts: u32, shoot_dirs: u32) -> Vec<CombatClientEvent> {
        if !self.ensure_weapon_player(player) {
            return self.weapon_reject(player, "unknown player");
        }
        let weapon = self.players[&player].weapon.def.name;
        {
            let contract = self.contract_state(player);
            contract.last_impacts = impacts;
            contract.last_shoot_dirs = shoot_dirs;
            contract.shots_notified = contract.shots_notified.saturating_add(1);
        }
        let ammo = self.contract_ammo_event(player);
        vec![
            CombatClientEvent::WeaponFiredMulticast { player, weapon, pellets: shoot_dirs.max(1) },
            ammo,
        ]
    }

    fn on_start_fire(&mut self, player: u64, now: f64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return vec![CombatClientEvent::FireRejected {
                player,
                reason: "unknown player".into(),
            }];
        };
        if state.combatant.dead || state.combatant.buffs.prevents_attack() {
            return vec![CombatClientEvent::FireRejected {
                player,
                reason: "cannot fire".into(),
            }];
        }
        if state.weapon.def.mode == ark_gameplay::combat_full::WeaponMode::Melee {
            return vec![CombatClientEvent::FireRejected {
                player,
                reason: "melee weapon; use MeleeAttack".into(),
            }];
        }
        match state.weapon.try_fire(now) {
            Ok(outcome) => {
                state.firing = true;
                vec![
                    CombatClientEvent::WeaponFiredMulticast {
                        player,
                        weapon: state.weapon.def.name,
                        pellets: outcome.pellets,
                    },
                    self.ammo_event(player),
                ]
            }
            Err(reject) => vec![CombatClientEvent::FireRejected {
                player,
                reason: format!("{reject:?}"),
            }],
        }
    }

    fn on_fire_hitscan(
        &mut self,
        attacker: u64,
        target: u64,
        bone: HitBone,
        now: f64,
    ) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&attacker) else {
            return vec![CombatClientEvent::FireRejected {
                player: attacker,
                reason: "unknown attacker".into(),
            }];
        };
        if state.combatant.dead || state.combatant.buffs.prevents_attack() {
            return vec![CombatClientEvent::FireRejected {
                player: attacker,
                reason: "cannot fire".into(),
            }];
        }
        let shot = match state.weapon.try_fire(now) {
            Ok(s) => s,
            Err(reject) => {
                return vec![CombatClientEvent::FireRejected {
                    player: attacker,
                    reason: format!("{reject:?}"),
                }];
            }
        };
        let mut events = vec![
            CombatClientEvent::WeaponFiredMulticast {
                player: attacker,
                weapon: state.weapon.def.name,
                pellets: shot.pellets,
            },
            Self::ammo_event_for(attacker, state),
        ];
        let damage_type = state.weapon.def.damage_type;
        let melee_display =
            state.combatant.status.display_max(Stat::MeleeDamageMultiplier);
        for _ in 0..shot.pellets {
            let cfg = self.armor_cfg;
            let Some(tstate) = self.players.get_mut(&target) else { break };
            let outcome = tstate.combatant.apply_hit(
                shot.damage_per_pellet,
                damage_type,
                bone,
                melee_display,
                false,
                0.0,
                &cfg,
                now,
            );
            events.push(CombatClientEvent::HitNotify {
                attacker,
                target,
                damage: outcome.damage.final_damage,
                instant_torpor: outcome.damage.instant_torpor,
                over_time_torpor: outcome.damage.over_time_torpor,
                armor_durability_loss: outcome.damage.armor_durability_loss,
            });
            if outcome.knocked_out {
                events.push(CombatClientEvent::KnockedOut {
                    target,
                    torpor: tstate.combatant.status.current_values[Stat::Torpidity.index()],
                });
            }
            if outcome.died {
                events.extend(self.death_events(target, "", now));
                break;
            }
        }
        events
    }

    fn on_fire_projectile(
        &mut self,
        player: u64,
        origin: Vec3,
        direction: Vec3,
        now: f64,
    ) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return vec![CombatClientEvent::FireRejected {
                player,
                reason: "unknown player".into(),
            }];
        };
        if state.combatant.dead || state.combatant.buffs.prevents_attack() {
            return vec![CombatClientEvent::FireRejected {
                player,
                reason: "cannot fire".into(),
            }];
        }
        let shot = match state.weapon.try_fire(now) {
            Ok(s) => s,
            Err(reject) => {
                return vec![CombatClientEvent::FireRejected {
                    player,
                    reason: format!("{reject:?}"),
                }];
            }
        };
        let def = state.weapon.def;
        let id = self.next_projectile_id;
        self.next_projectile_id += 1;
        self.projectiles.push(
            ProjectileState::spawn(
                id,
                origin,
                direction,
                def.projectile_speed_cm_s.max(1.0),
                def.gravity_scale,
                def.base_damage,
                def.damage_type,
                def.explosive,
            )
            .with_owner(player),
        );
        vec![
            CombatClientEvent::WeaponFiredMulticast {
                player,
                weapon: def.name,
                pellets: shot.pellets,
            },
            CombatClientEvent::ProjectileSpawned { id, owner: player, pos: origin },
            self.ammo_event(player),
        ]
    }

    fn on_melee(
        &mut self,
        attacker: u64,
        target: u64,
        attacker_yaw_deg: f32,
        bone: HitBone,
        now: f64,
    ) -> Vec<CombatClientEvent> {
        let (def, attacker_pos, melee_display, mate, imprint) = {
            let Some(state) = self.players.get_mut(&attacker) else {
                return Vec::new();
            };
            if state.combatant.dead || state.combatant.buffs.prevents_attack() {
                return Vec::new();
            }
            if state.weapon.swing(now).is_err() {
                return Vec::new();
            }
            (
                state.weapon.def,
                state.combatant.position,
                state.combatant.status.display_max(Stat::MeleeDamageMultiplier),
                state.combatant.mate_boosted,
                state.combatant.rider_imprint_quality,
            )
        };
        let Some(tstate) = self.players.get(&target) else {
            return Vec::new();
        };
        if !ark_gameplay::combat_full::melee_in_arc(
            &def,
            attacker_pos,
            attacker_yaw_deg,
            tstate.combatant.position,
            tstate.combatant.radius_cm,
        ) {
            return Vec::new();
        }
        let cfg = self.armor_cfg;
        let Some(tstate) = self.players.get_mut(&target) else {
            return Vec::new();
        };
        let outcome = tstate.combatant.apply_hit(
            def.base_damage,
            def.damage_type,
            bone,
            melee_display,
            mate,
            imprint,
            &cfg,
            now,
        );
        let mut events = vec![CombatClientEvent::HitNotify {
            attacker,
            target,
            damage: outcome.damage.final_damage,
            instant_torpor: outcome.damage.instant_torpor,
            over_time_torpor: outcome.damage.over_time_torpor,
            armor_durability_loss: outcome.damage.armor_durability_loss,
        }];
        if outcome.knocked_out {
            events.push(CombatClientEvent::KnockedOut {
                target,
                torpor: tstate.combatant.status.current_values[Stat::Torpidity.index()],
            });
        }
        if outcome.died {
            events.extend(self.death_events(target, "", now));
        }
        events
    }

    fn on_bola(&mut self, attacker: u64, target: u64, now: f64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&attacker) else {
            return Vec::new();
        };
        // Bola ammo/durability: a bola weapon consumes one shot when present.
        let _ = state.weapon.try_fire(now);
        let Some(tstate) = self.players.get_mut(&target) else {
            return Vec::new();
        };
        if tstate.combatant.try_bola(now, attacker) {
            vec![CombatClientEvent::BuffApplied {
                target,
                kind: BuffKind::Bola,
            }]
        } else {
            vec![CombatClientEvent::BuffRejected {
                target,
                kind: BuffKind::Bola,
            }]
        }
    }

    fn on_reload(&mut self, player: u64, reserve_ammo: u32, now: f64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return vec![CombatClientEvent::ReloadRejected {
                player,
                reason: "unknown player".into(),
            }];
        };
        // Caller-supplied reserve overrides the tracked pool for this call.
        state.reserve_ammo = reserve_ammo;
        match state.weapon.start_reload(now, reserve_ammo) {
            Ok(ready_at) => vec![
                CombatClientEvent::ReloadStarted { player, ready_at },
                self.ammo_event(player),
            ],
            Err(reject) => vec![CombatClientEvent::ReloadRejected {
                player,
                reason: format!("{reject:?}"),
            }],
        }
    }

    fn on_place_c4(&mut self, player: u64, charge_id: u64, pos: Vec3) -> Vec<CombatClientEvent> {
        let def = ExplosiveDef::c4();
        self.charges.push(PlacedCharge { id: charge_id, owner: player, pos, def });
        vec![CombatClientEvent::C4Placed { player, charge_id, pos }]
    }

    fn on_detonate_c4(&mut self, player: u64, charge_id: u64, now: f64) -> Vec<CombatClientEvent> {
        let Some(idx) = self.charges.iter().position(|c| c.id == charge_id) else {
            return Vec::new();
        };
        let charge = self.charges.remove(idx);
        let mut events = vec![
            CombatClientEvent::Explosion {
                pos: charge.pos,
                damage: charge.def.explosion_damage,
                radius_cm: charge.def.explosion_radius_cm,
            },
            CombatClientEvent::C4Detonated { player, charge_id, pos: charge.pos },
        ];
        events.extend(self.apply_explosion(charge.def, charge.pos, player, now));
        events
    }

    fn on_grapple_fire(&mut self, player: u64, anchor: Vec3, now: f64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return Vec::new();
        };
        let _ = state.weapon.try_fire(now);
        let rope = anchor.dist(state.combatant.position);
        state.grapple = Some(GrappleState::attach(anchor, state.combatant.position));
        vec![CombatClientEvent::GrappleAttached {
            player,
            anchor,
            rope_length_cm: rope,
        }]
    }

    fn on_grapple_reel(&mut self, player: u64, dt: f32) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return Vec::new();
        };
        let Some(grapple) = state.grapple.as_mut() else {
            return Vec::new();
        };
        let pos = grapple.reel_in(dt);
        state.combatant.position = pos;
        vec![CombatClientEvent::GrappleReeled { player, pos }]
    }

    fn on_consumable(&mut self, player: u64, kind: Consumable, now: f64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return Vec::new();
        };
        if state.combatant.dead {
            return Vec::new();
        }
        apply_consumable(&mut state.combatant.status, &mut state.combatant.torpor_dot, kind, now);
        vec![
            CombatClientEvent::ConsumableUsed { player, kind },
            self.status_event(player),
        ]
    }

    fn on_apply_buff(&mut self, target: u64, kind: BuffKind, causer: u64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&target) else {
            return Vec::new();
        };
        let def = buff_def(kind);
        let target_kind: BuffTargetKind = state.combatant.target_kind();
        if state.combatant.buffs.add_buff(def, target_kind, causer) {
            vec![CombatClientEvent::BuffApplied { target, kind }]
        } else {
            vec![CombatClientEvent::BuffRejected { target, kind }]
        }
    }

    fn on_cleanse(&mut self, target: u64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&target) else {
            return Vec::new();
        };
        let removed = ark_gameplay::combat_full::cleanse_debuffs(&mut state.combatant.buffs);
        vec![CombatClientEvent::Cleansed { target, removed }]
    }

    fn on_respawn(&mut self, player: u64) -> Vec<CombatClientEvent> {
        let Some(state) = self.players.get_mut(&player) else {
            return Vec::new();
        };
        if !state.combatant.dead {
            return Vec::new();
        }
        state.combatant.respawn();
        self.respawned_pending.insert(player);
        vec![
            CombatClientEvent::Respawned { player },
            self.status_event(player),
        ]
    }

    fn on_level_up(&mut self, player: u64, stat: Stat) -> Vec<CombatClientEvent> {
        let ramp = self.xp_ramp.clone();
        let mults = self.stat_multipliers.clone();
        let Some(state) = self.players.get_mut(&player) else {
            return Vec::new();
        };
        if state.combatant.status.apply_level_up(stat, &ramp, &mults) {
            vec![
                CombatClientEvent::LevelUpApplied {
                    player,
                    stat,
                    new_level: state.combatant.status.character_level(),
                },
                self.status_event(player),
            ]
        } else {
            vec![CombatClientEvent::LevelUpRejected { player, stat }]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_gameplay::combat_full::WeaponDef as WD;
    use ark_gameplay::status::{CharacterStatus, StatusSpeciesDefaults, STAT_COUNT};

    fn human(_id: u64) -> CharacterStatus {
        CharacterStatus::new(
            StatusSpeciesDefaults::human_player(),
            [0; STAT_COUNT],
            false,
            &StatMultipliers::official_defaults(),
        )
    }

    fn setup() -> CombatRpcDispatcher {
        let mut d = CombatRpcDispatcher::new();
        let mut a = Combatant::new(1, "Alice", "Player", human(1));
        a.position = Vec3::new(0.0, 0.0, 0.0);
        let mut b = Combatant::new(2, "Bob", "Player", human(2));
        b.position = Vec3::new(100.0, 0.0, 0.0);
        b.armor_pieces.push(ark_gameplay::combat_full::ArmorPiece {
            slot: "Shirt",
            armor: 100.0,
            durability: 120.0,
            max_durability: 120.0,
        });
        d.register_player(a, WD::simple_pistol(), 24, 100.0);
        d.register_player(b, WD::club(), 0, 100.0);
        d
    }

    #[test]
    fn hitscan_armor_then_headshot_and_reload_flow() {
        let mut d = setup();
        // Give Alice a pistol already loaded (constructor gives full mag).
        let events = d.dispatch(
            CombatServerRpc::FireHitscan { attacker: 1, target: 2, bone: HitBone::Head },
            0.0,
        );
        let hit = events.iter().find_map(|e| match e {
            CombatClientEvent::HitNotify { damage, .. } => Some(*damage),
            _ => None,
        });
        // 50 dmg, armor 100 -> 0.5, headshot 3.0 => 75.
        assert_eq!(hit, Some(75.0));
        assert_eq!(d.players[&1].weapon.loaded_ammo, 5);

        let ev = d.dispatch(CombatServerRpc::Reload { player: 1, reserve_ammo: 24 }, 1.0);
        assert!(matches!(ev[0], CombatClientEvent::ReloadStarted { ready_at, .. } if (ready_at - 3.0).abs() < 1e-9));
        let ev = d.tick_reloads(3.0);
        assert!(matches!(ev[0], CombatClientEvent::ReloadCompleted { loaded_ammo: 6, .. }));
        assert_eq!(d.players[&1].reserve_ammo, 23);
    }

    #[test]
    fn melee_bola_consumable_and_respawn_rpc_flow() {
        let mut d = setup();
        // Bob (club, at x=100) faces Alice at yaw 180 (toward -x is 180? atan2(0,-100)=180)
        let ev = d.dispatch(
            CombatServerRpc::MeleeAttack {
                attacker: 2,
                target: 1,
                attacker_yaw_deg: 180.0,
                bone: HitBone::Body,
            },
            0.0,
        );
        assert!(ev.iter().any(|e| matches!(e, CombatClientEvent::HitNotify { damage: 6.0, .. })));

        d.players.get_mut(&1).unwrap().combatant.drag_weight = 100.0;
        let ev = d.dispatch(CombatServerRpc::ThrowBola { attacker: 2, target: 1 }, 0.0);
        assert!(matches!(ev[0], CombatClientEvent::BuffApplied { kind: BuffKind::Bola, .. }));
        assert!(d.players[&1].combatant.buffs.prevents_attack());

        let ev = d.dispatch(CombatServerRpc::Cleanse { target: 1 }, 1.0);
        assert!(matches!(ev[0], CombatClientEvent::Cleansed { removed: 1, .. }));

        let ev = d.dispatch(
            CombatServerRpc::UseConsumable { player: 1, kind: Consumable::Narcotic },
            2.0,
        );
        assert!(matches!(ev[0], CombatClientEvent::ConsumableUsed { .. }));
        assert!(d.players[&1].combatant.torpor_dot.is_active());

        // Alive players cannot respawn (stock `on_respawn` no-op) and must not
        // arm the runtime teleport gate.
        assert!(d.dispatch(CombatServerRpc::RequestRespawn { player: 1 }, 0.0).is_empty());
        assert!(!d.respawned_pending.contains(&1));

        let ev = d.dispatch(CombatServerRpc::Suicide { player: 1 }, 3.0);
        assert!(ev.iter().any(|e| matches!(e, CombatClientEvent::DeathBagSpawned { .. })));
        assert!(d.players[&1].combatant.dead);
        let ev = d.dispatch(CombatServerRpc::RequestRespawn { player: 1 }, 4.0);
        assert!(ev.iter().any(|e| matches!(e, CombatClientEvent::Respawned { .. })));
        assert!(!d.players[&1].combatant.dead);
        assert!(d.respawned_pending.contains(&1), "successful respawn arms the runtime teleport gate");
    }

    #[test]
    fn projectile_grapple_c4_and_levelup_rpc_flow() {
        let mut d = setup();
        d.players.get_mut(&1).unwrap().weapon =
            WeaponInstance::new(WD::bow(), 100.0);
        let ev = d.dispatch(
            CombatServerRpc::FireProjectile {
                player: 1,
                origin: Vec3::new(0.0, 0.0, 0.0),
                direction: Vec3::new(1.0, 0.0, 0.0),
            },
            0.0,
        );
        assert!(ev.iter().any(|e| matches!(e, CombatClientEvent::ProjectileSpawned { .. })));
        // Stage 150-B: fire reports the authoritative clip snapshot.
        assert!(ev.iter().any(|e| matches!(e, CombatClientEvent::AmmoUpdated { player: 1, .. })), "fire emits AmmoUpdated: {ev:?}");
        assert_eq!(d.projectiles.len(), 1);

        // Grapple: attach to (1000,0,0), reel 0.5s at 1000cm/s from Bob? Alice at 0.
        let ev = d.dispatch(
            CombatServerRpc::GrappleFire { player: 1, anchor: Vec3::new(1_000.0, 0.0, 0.0) },
            1.0,
        );
        assert!(matches!(ev[0], CombatClientEvent::GrappleAttached { rope_length_cm, .. } if (rope_length_cm - 1000.0).abs() < 1e-3));
        let ev = d.dispatch(CombatServerRpc::GrappleReel { player: 1, dt: 0.5 }, 1.5);
        assert!(matches!(ev[0], CombatClientEvent::GrappleReeled { pos, .. } if (pos.x - 500.0).abs() < 1e-3));

        // C4 at Bob's position (100,0,0): 1500 dmg full at center.
        let _ = d.dispatch(
            CombatServerRpc::PlaceC4 { player: 1, charge_id: 7, pos: Vec3::new(100.0, 0.0, 0.0) },
            2.0,
        );
        let ev = d.dispatch(CombatServerRpc::DetonateC4 { player: 1, charge_id: 7 }, 2.1);
        let dmg = ev.iter().find_map(|e| match e {
            CombatClientEvent::HitNotify { target: 2, damage, .. } => Some(*damage),
            _ => None,
        });
        // 1500 * armor(100 -> 0.5) * bone 1.0 (explosion disables bone) = 750.
        assert_eq!(dmg, Some(750.0));

        // Level-up: grant XP then spend.
        d.players.get_mut(&1).unwrap().combatant.status.add_experience(100.0, &XpRamp::stock_player(50));
        let ev = d.dispatch(CombatServerRpc::LevelUpStat { player: 1, stat: Stat::Health }, 3.0);
        assert!(ev.iter().any(|e| matches!(e, CombatClientEvent::LevelUpApplied { stat: Stat::Health, .. })));
    }

    #[test]
    fn tick_combatants_torpor_dot_knocks_out_and_turret_hit_applies() {
        let mut d = setup();
        // Stage 150-B: a torpor-over-time pool ticks through tick_combatants
        // into a KO transition with a typed event.
        d.players.get_mut(&2).unwrap().combatant.torpor_dot.add(400.0, 4.0);
        let mut saw_ko = false;
        for step in 0..16 {
            let evs = d.tick_combatants(0.5, f64::from(step) * 0.5);
            saw_ko |= evs.iter().any(|e| matches!(e, CombatClientEvent::KnockedOut { target: 2, .. }));
        }
        assert!(saw_ko, "torpor DoT knocked Bob out via tick_combatants");
        assert!(d.players[&2].combatant.status.flags.unconscious);

        // Turret hit resolves through the same pipeline (armor 100 halves it).
        d.players.get_mut(&2).unwrap().combatant.status.flags.unconscious = false;
        let hp0 = d.players[&2].combatant.status.current_values[Stat::Health.index()];
        let evs = d.apply_turret_hit(77, 2, 20.0, 1, 100.0);
        assert!(matches!(evs[0], CombatClientEvent::TurretFired { structure_id: 77, target: 2, ammo_spent: 1, .. }));
        let hp1 = d.players[&2].combatant.status.current_values[Stat::Health.index()];
        assert!(hp1 < hp0, "turret hit damaged Bob: {hp0} -> {hp1}");

        // Death stores corpse + bag for decay; tick_decay retires both.
        let _ = d.dispatch(CombatServerRpc::Suicide { player: 1 }, 200.0);
        assert_eq!(d.corpses.len(), 1);
        assert_eq!(d.death_bags.len(), 1);
        let decayed = d.tick_decay(200.0 + CORPSE_LIFETIME_SECS + 1.0);
        assert!(decayed.contains(&1), "expired corpse/bag decayed: {decayed:?}");
        assert!(d.corpses.is_empty() && d.death_bags.is_empty());
    }
}
