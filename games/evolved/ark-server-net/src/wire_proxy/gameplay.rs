//! Replay decoded requests on a fresh UE connection. Channel indices and NetGUIDs
//! belong to one connection only. Never choose a candidate by spawn order.
use super::*;
use crate::actor_channel::ActorChannel;
use crate::bitstream::UniqueNetIdRepl;
use crate::control::{ARK_ENGINE_MIN_NET_VERSION, ARK_PROJECT_ID};
use crate::packet::{ARK_BUILD_ID, build_ark_preconnect};
use crate::wire_diff::ParsedEvent;
use std::collections::VecDeque;
use std::time::Instant;

#[path = "step_clock.rs"]
pub mod clock;

#[derive(Clone, Default)]
struct Object {
    class: String,
    spawn_location: Option<[f64; 3]>,
    /// Where it was last said to be.
    at: Option<[f64; 3]>,
    /// How fast it was last said to move, cm a second, and when that was heard, ms.
    going: Option<([f64; 3], u64)>,
    /// Which way it was last said to face, in degrees.
    facing: Option<f64>,
    previous_weapon: Option<u32>,
    channel: Option<u32>,
    component: Option<(u32, String)>,
    keys: HashMap<String, WireValue>,
    /// The path of a component the map itself holds, in lower case.
    path: Option<String>,
    /// The client used it before the server described it, so it knows it by name.
    by_name: bool,
}

impl Object {
    /// Where it is on the screen of who heard of it: the game carries a thing on at its last speed until it hears of it again.
    fn seen_at(&self, ms: u64) -> Option<[f64; 3]> {
        let at = self.at?;
        let Some((speed, heard)) = self.going else { return Some(at) };
        let s = ms.saturating_sub(heard) as f64 / 1000.0;
        Some(std::array::from_fn(|k| at[k] + speed[k] * s))
    }

    /// A placed thing is known by its class and where it stands. What walks or is carried is not.
    fn stays_put(&self) -> bool {
        !["Character", "PlayerPawn", "Weap", "PlayerState", "Controller"].iter().any(|s| self.class.contains(s))
            && !["DinoID1", "LinkedPlayerDataID"].iter().any(|k| self.keys.contains_key(*k))
    }
}

#[derive(Default)]
struct World {
    objects: HashMap<u32, Object>,
    pawn: Option<u32>,
    player_state: Option<u32>,
    /// `(target class, RPC name)` for every S2C RPC observed on this session.
    s2c_rpcs: HashSet<(String, String)>,
    /// Components the client called by actor and name before the server gave them a number.
    by_path: HashSet<(u32, String)>,
    /// Every item the server put in an inventory, in order.
    items: Vec<Item>,
    /// The game's own files the server gave a number, by number and by path in lower case.
    files: HashMap<u32, String>,
    numbers: HashMap<String, u32>,
    /// The creature the shot being sent struck in the recording, and how many ms after it was fired.
    struck: Option<(u32, u64)>,
    /// Where the server last said the player really is, until they step on from there.
    put: Option<[f64; 3]>,
}

struct Item {
    id: (u32, u32),
    class: String,
    inventory: u32,
}

/// What a message's own `ref:` parts say: a number, the actor it is on, and what it is called there.
pub fn referred(detail: &str) -> Vec<(u32, u32, String)> {
    detail.split(';').filter_map(|part| {
        let (id, hex) = part.strip_prefix("ref:")?.split_once('=')?;
        let bytes = (0..hex.len() / 2).map(|k| u8::from_str_radix(hex.get(2 * k..2 * k + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()?;
        let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        let name = bytes.get(8..8 + usize::try_from(word(4)?).ok()?)?.strip_suffix(&[0])?;
        Some((id.parse().ok()?, word(0)?, String::from_utf8(name.to_vec()).ok()?))
    }).collect()
}

/// The pair of numbers an item goes by.
fn item_id(v: &PropValue) -> Option<(u32, u32)> {
    let (PropValue::Struct(pair) | PropValue::Array(pair)) = v else { return None };
    match pair.as_slice() {
        [PropValue::UInt32(a), PropValue::UInt32(b)] => Some((*a, *b)),
        _ => None,
    }
}

impl World {
    fn add_item(&mut self, event: &ParsedEvent) {
        let (Some(WireValue::Guid(inventory)), Some(WireValue::Str(info))) = (event.args.get("forInventory"), event.args.get("ItemInfo")) else { return };
        let number = |key: &str| info.split_once(key)?.1.split([',', ' ']).next()?.parse().ok();
        let (Some(a), Some(b)) = (number("item_id1: "), number("item_id2: ")) else { return };
        let class = event.detail.as_deref().and_then(|d| d.split(';').find_map(|p| p.strip_prefix("item_path="))).unwrap_or_default().to_ascii_lowercase();
        self.items.push(Item { id: (a, b), class, inventory: *inventory });
    }

    /// The item the server under test made where stock made `id`. A server makes up the number of every new item, so the same split
    /// stack has another in each session: it is the next new one of its class in the same inventory. None: it is not a new one.
    fn made_as(&self, id: (u32, u32), live: &World) -> Option<(u32, u32)> {
        let has = |world: &World, id| world.items.iter().any(|i| i.id == id);
        if has(live, id) { return None }
        let it = self.items.iter().find(|i| i.id == id)?;
        let there = self.resolve(it.inventory, live);
        let new = |of: &World, other: &World, inventory: u32| {
            let mut ids: Vec<(u32, u32)> = Vec::new();
            for i in of.items.iter().filter(|i| i.class == it.class && i.inventory == inventory && !has(other, i.id)) {
                if !ids.contains(&i.id) { ids.push(i.id) }
            }
            ids
        };
        let nth = new(self, live, it.inventory).iter().position(|i| *i == id)?;
        new(live, self, there?).get(nth).copied()
    }

    fn observe(&mut self, event: &ParsedEvent, channel: Option<u32>) {
        if event.dir != Some(WireDir::S2C) {
            return;
        }
        if event.kind == "rpc"
            && let Some(name) = &event.name
        {
            let class = event
                .class
                .clone()
                .or_else(|| event.actor.clone())
                .unwrap_or_default();
            self.s2c_rpcs.insert((class, name.clone()));
            if name == "ClientAddActorItem" { self.add_item(event); }
            if name == "ClientAdjustPosition" { self.put = event.args.get("NewLoc").and_then(place); }
            // A server can name a component in the call that first uses it, and never describe it.
            for (id, on, called) in event.detail.as_deref().map(referred).unwrap_or_default() {
                if !self.objects.contains_key(&id) && self.objects.get(&on).is_some_and(|o| o.component.is_none()) {
                    self.objects.insert(id, Object { component: Some((on, called)), ..Default::default() });
                }
            }
        }
        let Some(id) = event.guid else { return };
        if event.kind == "path" {
            if let Some(path) = event.name.as_ref().map(|p| p.to_ascii_lowercase()) {
                self.numbers.insert(path.clone(), id);
                self.files.insert(id, path);
            }
            return;
        }
        if event.kind == "spawn" {
            if let Some(ch) = channel {
                // An actor that comes back into view keeps its number and its components' numbers, and the server does
                // not describe those again. While it is away they resolve to nothing, because their actor does.
                self.objects.retain(|_, o| o.channel != Some(ch));
            }
            self.objects.insert(
                id,
                Object {
                    class: event.class.clone().or_else(|| event.actor.clone()).unwrap_or_default(),
                    channel,
                    spawn_location: event
                        .detail
                        .as_deref()
                        .and_then(|d| d.strip_prefix("loc=[")?.split_once("]"))
                        .and_then(|(loc, _)| {
                            loc.split(',')
                                .map(str::parse)
                                .collect::<Result<Vec<_>, _>>()
                                .ok()?
                                .try_into()
                                .ok()
                        }),
                    ..Default::default()
                },
            );
        }
        if event.kind == "subobject" {
            if event.name.as_deref() == Some("deleted") {
                self.objects.remove(&id);
            } else if event.class.is_none() && self.objects.get(&id).is_some_and(|o| o.component.is_none()) {
                // A dormant actor has no channel, so what it does is sent on the player controller's, under its own number.
                // That says nothing about what it is: it stays the actor it was spawned as.
            } else if let (Some(parent), Some(name)) = (event.actor_guid, event.name.as_ref()) {
                let here = Some((parent, name.clone()));
                self.objects.retain(|_, o| o.component != here);
                self.objects.insert(
                    id,
                    Object {
                        class: event.class.clone().unwrap_or_default(),
                        component: Some((parent, name.clone())),
                        path: event.detail.as_deref().and_then(|d| Some(d.split_once("object_path=")?.1.split(';').next()?.to_ascii_lowercase())),
                        ..Default::default()
                    },
                );
            }
        }
        if let Some(obj) = self.objects.get_mut(&id) {
            if event.kind == "spawn" { obj.at = obj.spawn_location; }
            if let Some(at) = event.props.get("ReplicatedMovement").and_then(moved_to) { obj.at = Some(at); }
            if let Some(speed) = event.props.get("ReplicatedMovement").and_then(going_at) { obj.going = event.t_ms.map(|ms| (speed, ms)); }
            if let Some(yaw) = event.props.get("ReplicatedMovement").and_then(turned_to) { obj.facing = Some(yaw); }
            // What falls asleep stops where it was last seen.
            if event.props.get("bIsSleeping") == Some(&WireValue::Bool(true)) { obj.going = None; }
            for (name, value) in &event.props {
                if matches!(
                    name.as_str(),
                    "DinoID1"
                        | "DinoID2"
                        | "LinkedPlayerDataID"
                        | "bIsSleeping"
                        | "Owner"
                        | "Controller"
                        | "CurrentWeapon"
                ) {
                    if name == "CurrentWeapon"
                        && let Some(WireValue::Guid(old)) = obj.keys.get(name)
                        && *old > 1 && value != &WireValue::Guid(*old)
                    {
                        // A switch can arrive as old -> null -> new in one flush.
                        obj.previous_weapon = Some(*old);
                    }
                    obj.keys.insert(name.clone(), value.clone());
                }
            }
            if obj.class.contains("PlayerController") {
                if let Some(WireValue::Guid(g)) = event.props.get("PlayerState") {
                    self.player_state = Some(*g);
                }
                if let Some(WireValue::Guid(g)) = event.props.get("Pawn") {
                    self.pawn = Some(*g);
                }
                if event.name.as_deref() == Some("ClientRestart")
                    && let Some(WireValue::Guid(g)) = event.args.get("NewPawn")
                {
                    self.pawn = Some(*g);
                }
            }
        }
    }

    /// A component the map or class itself holds (the pawn's movement) can be used by its number without the server ever
    /// describing it; every message on it still says which actor it is on and what it is called there.
    fn name_component(&mut self, e: &ParsedEvent) {
        let (Some(id), Some(actor), Some(target)) = (e.guid, e.actor_guid, e.target.as_deref()) else { return };
        if id == 1 && let Some((_, name)) = target.rsplit_once('/') { self.by_path.insert((actor, name.into())); }
        if id <= 1 || id == actor || self.objects.contains_key(&id) || !self.objects.contains_key(&actor) { return }
        let (Some((_, name)), Some(class)) = (target.rsplit_once('/'), e.class.clone()) else { return };
        self.objects.insert(id, Object { class, component: Some((actor, name.into())), by_name: true, ..Default::default() });
    }

    /// The server closed a channel because its actor has nothing more to say. The client keeps the actor and can still ask
    /// about it, so the channel's next actor does not take its place.
    fn went_dormant(&mut self, ch: u32) {
        for o in self.objects.values_mut().filter(|o| o.channel == Some(ch)) { o.channel = None; }
    }

    /// The actor and name a component goes by, when the server under test has given it no number of its own.
    fn called<'a>(&'a self, id: u32, live: &World) -> Option<(u32, &'a str)> {
        let object = self.objects.get(&id)?;
        let (parent, name) = object.component.as_ref().filter(|c| object.by_name || self.by_path.contains(*c))?;
        let actor = self.resolve(*parent, live)?;
        self.resolve(id, live).is_none().then_some((actor, name.as_str()))
    }

    // The receiving server accepts only these release RPCs on a retiring
    // weapon. Never redirect a delayed release to a newly equipped weapon.
    fn resolve_request(&self, id: u32, live: &World, target: u32, name: &str) -> Option<u32> {
        if id != target || !matches!(name, "ServerStopFire" | "ServerStopAltFire" | "ServerStopSecondaryAction") {
            return self.resolve(id, live);
        }
        let src = self.objects.get(&id)?;
        if !src.class.starts_with("Weap") {
            return self.resolve(id, live);
        }
        let original_pawn = self.pawn?;
        let pawn = live.pawn?;
        let source = self.objects.get(&original_pawn)?;
        let dest = live.objects.get(&pawn)?;
        if source.keys.get("CurrentWeapon") != Some(&WireValue::Guid(id)) {
            return self.resolve(id, live);
        }
        if let Some(mapped) = self.resolve(id, live) {
            return Some(mapped);
        }
        let old = dest.previous_weapon?;
        let retiring = live.objects.get(&old)?;
        (source.class == dest.class && src.class == retiring.class
            // Both pawn links are explicit even when the weapon layout failed to
            // decode. A decoded Owner may veto those links, never override them.
            && src.keys.get("Owner").is_none_or(|v| *v == WireValue::Guid(original_pawn))
            && retiring.keys.get("Owner").is_none_or(|v| *v == WireValue::Guid(pawn))
            && retiring.channel.is_some() && retiring.component.is_none()).then_some(old)
    }

    /// A player aims at the creature they see. A shot that struck one in the recording goes for the thick of the same one's body,
    /// where the server under test has it by the time the shot is there and facing as it faces there: whoever shoots at a walking
    /// creature leads it. One that only passed near a creature passes the same
    /// one as near. A shot at nothing goes where it went.
    /// `when` is the moment of the shot in the recording and here, ms.
    fn aim(&self, live: &World, name: &str, args: &mut [PropValue], when: (u64, u64)) {
        if name != "ServerFireProjectile" { return }
        let [PropValue::Vector(from), PropValue::Vector(way), ..] = args else { return };
        let eye = [from.x, from.y, from.z].map(f64::from);
        let dir = [way.x, way.y, way.z].map(f64::from);
        let in_replay = |id: u32| self.resolve(id, live).and_then(|id| live.objects.get(&id));
        let from_eye = |at: [f64; 3]| (0..3).map(|k| (at[k] - eye[k]).powi(2)).sum::<f64>().sqrt();
        let at_the_body = self.struck.and_then(|(id, took)| {
            let (theirs, ours) = (self.objects.get(&id)?, in_replay(id)?);
            // The recorded shot says how fast it flies: this far in that long.
            let flight = took as f64 * from_eye(ours.seen_at(when.1)?) / from_eye(theirs.seen_at(when.0)?).max(1.0);
            let (at, [ahead, right, up]) = (ours.seen_at(when.1 + flight as u64)?, thick_of(&theirs.class)?);
            // One that never said which way it faces is aimed at through its middle.
            let (sin, cos) = ours.facing.map_or((0.0, 0.0), |yaw| yaw.to_radians().sin_cos());
            Some([at[0] + ahead * cos - right * sin, at[1] + ahead * sin + right * cos, at[2] + up])
        });
        let as_near = || {
            let (_, id, theirs, on) = self.objects.iter().filter(|(_, o)| o.component.is_none() && o.class.contains("Character_BP")).filter_map(|(id, o)| {
                let at = o.seen_at(when.0)?;
                let along: f64 = (0..3).map(|k| (at[k] - eye[k]) * dir[k]).sum();
                let on: [f64; 3] = std::array::from_fn(|k| eye[k] + dir[k] * along);
                let off = (0..3).map(|k| (at[k] - on[k]).powi(2)).sum::<f64>().sqrt();
                (along > 0.0 && off < AIMED_CM).then_some((off, *id, at, on))
            }).min_by(|a, b| a.0.total_cmp(&b.0))?;
            let ours = in_replay(id)?.seen_at(when.1)?;
            Some(std::array::from_fn(|k| on[k] + ours[k] - theirs[k]))
        };
        let Some(target) = at_the_body.or_else(as_near) else { return };
        let to: [f64; 3] = std::array::from_fn(|k| target[k] - eye[k]);
        let far = from_eye(target);
        if far > 0.0 { (way.x, way.y, way.z) = ((to[0] / far) as f32, (to[1] / far) as f32, (to[2] / far) as f32); }
    }

    fn resolve(&self, id: u32, live: &World) -> Option<u32> {
        if id <= 1 {
            return Some(id);
        } // UE null and default-object sentinels
        let Some(src) = self.objects.get(&id) else { return live.numbers.get(self.files.get(&id)?).copied() };
        // A thing the map itself holds, such as the rock someone stands on, goes by the same path in every session.
        if src.path.is_some() {
            return live.unique(|_, o| o.path == src.path);
        }
        if let Some((parent, name)) = &src.component {
            if self.objects.get(parent)?.component.is_some() {
                return None;
            }
            let owner = self.resolve(*parent, live)?;
            return live
                .unique(|_, o| {
                    // One named in a call has no class said.
                    o.component.as_ref().is_some_and(|(p, n)| *p == owner && n == name) && (o.class == src.class || o.class.is_empty() || src.class.is_empty())
                })
                .or_else(|| {
                    live.unique(|_, o| {
                        !src.class.is_empty()
                            && o.class == src.class
                            && o.component.as_ref().is_some_and(|(p, _)| *p == owner)
                    })
                });
        }
        let owned = |world: &World, g: u32| {
            world.pawn == Some(g) || world.objects.get(&g)
            .and_then(|o|o.keys.get("Controller")).is_some_and(|v| matches!(v,WireValue::Guid(c) if world.objects.get(c).is_some_and(|o|o.class.contains("PlayerController"))))
        };
        let equipped = |world: &World, g: u32| {
            world
                .pawn
                .and_then(|p| world.objects.get(&p))
                .and_then(|p| p.keys.get("CurrentWeapon"))
                == Some(&WireValue::Guid(g))
        };
        live.unique(|g, o| {
            if o.component.is_some() || o.class != src.class || src.class.is_empty() {
                return false;
            }
            if src.class.contains("PlayerController") {
                return true;
            }
            if self.player_state == Some(id) {
                return live.player_state == Some(g);
            }
            if owned(self, id) {
                return owned(live, g);
            }
            if equipped(self, id) {
                if equipped(live, g) {
                    return true;
                }
                // The initial weapon can arrive before the pawn delta. Require
                // the exact pawn transform and no conflicting ownership.
                return src.class.starts_with("Weap")
                    && live.pawn.and_then(|p| live.objects.get(&p)).is_some_and(|p| {
                        !p.keys.contains_key("CurrentWeapon")
                            && !o.keys.contains_key("Owner")
                            && p.spawn_location.is_some()
                            && p.spawn_location == o.spawn_location
                    });
            }
            if let Some(WireValue::Guid(owner)) = src.keys.get("Owner")
                && owned(self, *owner)
            {
                return matches!(o.keys.get("Owner"),Some(WireValue::Guid(other)) if owned(live,*other));
            }
            let same = |key: &str| {
                src.keys
                    .get(key)
                    .is_some_and(|v| !matches!(v, WireValue::Int(0) | WireValue::UInt(0)) && Some(v) == o.keys.get(key))
            };
            // Some modded sleeper layouts omit player data. Only a unique,
            // offline pawn with identical XY can substitute. Stock lifts the capsule
            // by 1 cm on load. Never choose the nearest of multiple candidates.
            if src.class.starts_with("PlayerPawn")
                && !owned(live, g)
                && (!src.keys.contains_key("LinkedPlayerDataID") || !o.keys.contains_key("LinkedPlayerDataID"))
            {
                return o.keys.get("bIsSleeping") == Some(&WireValue::Bool(true))
                    && src
                        .spawn_location
                        .zip(o.spawn_location)
                        .is_some_and(|(a, b)| a[..2] == b[..2] && (a[2] - b[2]).abs() <= 1.01);
            }
            if src.stays_put() {
                // The real server numbers structures anew on every start, so StructureID says nothing across recordings.
                // The wire rounds a position to a tenth.
                return o.stays_put()
                    && src
                        .spawn_location
                        .zip(o.spawn_location)
                        .is_some_and(|(a, b)| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.11));
            }
            (same("DinoID1") && same("DinoID2")) || same("LinkedPlayerDataID")
        })
    }

    /// What an object of the recording is, for a reader who has only its number.
    fn describe(&self, id: u32) -> String {
        let Some(o) = self.objects.get(&id) else { return self.files.get(&id).cloned().unwrap_or_else(|| "never described in the recording".into()) };
        match (&o.component, o.spawn_location) {
            (Some((parent, name)), _) => format!("{name} of {}", self.objects.get(parent).map_or("?", |p| p.class.as_str())),
            (None, Some([x, y, z])) => format!("{} at {x:.0},{y:.0},{z:.0}", o.class),
            (None, None) => o.class.clone(),
        }
    }

    /// S2C RPC names recorded on `class` in `source` that this (live) world
    /// has not received yet. Used to keep the recorded reply/input
    /// interleaving at startup: a client ack that followed the server's
    /// spawn+possession burst in the recording must not be sent merely
    /// because the spawn resolved, while later burst bunches are still in
    /// flight or unsent.
    fn missing_rpc_prerequisites(&self, source: &World, class: &str) -> Vec<String> {
        let mut missing: Vec<String> = source
            .s2c_rpcs
            .iter()
            .filter(|(c, _)| c == class)
            .filter(|key| !self.s2c_rpcs.contains(*key))
            .map(|(_, name)| name.clone())
            .collect();
        missing.sort();
        missing.dedup();
        missing
    }

    fn unique(&self, pred: impl Fn(u32, &Object) -> bool) -> Option<u32> {
        let mut found = self.objects.iter().filter(|(k, v)| pred(**k, v));
        let id = *found.next()?.0;
        found.next().is_none().then_some(id)
    }
}

/// How a replay that lost some of what the server sent ends. It says nothing about the server.
pub const LOST_PACKETS: &str = "the replay lost packets on this machine:";

struct Client<'a> {
    socket: UdpSocket,
    server: SocketAddr,
    conn: NetConnection,
    decoder: PassiveDecoder,
    pm: PackageMapClient,
    world: World,
    out: &'a dyn WireEventSink,
    started: Instant,
    challenged: bool,
    welcomed: bool,
    /// Objects of the recording this server never sent.
    given_up: HashSet<u32>,
    answered: Answered,
    /// A moment of the recording, ms, and when it is here.
    moment: (u64, Instant),
    /// Packets not answered yet, and when each is to be.
    unanswered: VecDeque<(Instant, i32)>,
}

/// When the recorded game answered what the real server sent: for each packet, when it was sent and when its answer came, both the
/// recording's ms. A game that is loading answers late, and until then the server repeats every name it has said and its line stays
/// full, so a replay that answers everything at once has an easier server than stock had.
#[derive(Clone, Default)]
pub struct Answered(Vec<(u64, u64)>);

impl Answered {
    /// Reads the packets out of a recording decoded with them, and leaves the rest.
    pub fn take(events: &mut Vec<WireEvent>) -> Self {
        let mut sent: Vec<(u64, Option<u64>)> = Vec::new();
        // An answer names its packet by the last 14 bits of its number.
        let mut latest: HashMap<i64, usize> = HashMap::new();
        let short = |v: &WireValue| match v { WireValue::Int(id) => Some(id & 0x3fff), _ => None };
        events.retain(|e| {
            if e.kind != "packet" { return true }
            for (name, v) in &e.args {
                match (e.dir, name.as_str(), v) {
                    (WireDir::S2C, "id", id) => if let Some(id) = short(id) {
                        latest.insert(id, sent.len());
                        sent.push((e.t_ms, None));
                    },
                    (WireDir::C2S, "acks", WireValue::Array(ids)) => for id in ids.iter().filter_map(short) {
                        if let Some(&i) = latest.get(&id) { sent[i].1.get_or_insert(e.t_ms); }
                    },
                    _ => {}
                }
            }
            false
        });
        Self(sent.into_iter().filter_map(|(at, answer)| Some((at, answer?))).collect())
    }

    /// When the recorded game would have answered a packet sent at `at`: with the last one the real server had sent by then.
    fn to(&self, at: u64) -> u64 {
        let before = self.0.partition_point(|(sent, _)| *sent <= at);
        before.checked_sub(1).map_or(at, |i| self.0[i].1.max(at))
    }
}

impl Client<'_> {
    /// Answers what the recorded game would have answered by now, once a frame for all of it.
    fn answer(&mut self) -> Result<(), String> {
        let now = clock::now();
        while let Some((_, id)) = self.unanswered.pop_front_if(|(due, _)| *due <= now) { self.conn.queue_ack(id); }
        self.flush()
    }

    fn observe(&mut self, dir: WireDir, data: &[u8]) -> Result<(), String> {
        let mut events = Vec::new();
        let addr = self.server;
        self.decoder
            .observe(dir, data, addr, clock::ms(), &mut DecodeStats::default(), &mut events);
        for event in events {
            self.out.record(&event);
            if dir == WireDir::S2C && matches!(event.kind.as_str(), "path" | "spawn" | "subobject" | "props" | "rpc") {
                if let Some(g) = event.guid {
                    self.pm.mark_acked(NetworkGuid(g));
                }
                let parsed = ParsedEvent {
                    dir: Some(dir),
                    t_ms: Some(clock::ms()),
                    kind: event.kind,
                    actor: event.actor,
                    class: event.class,
                    guid: event.guid,
                    actor_guid: event.actor_guid,
                    name: event.name,
                    detail: event.detail,
                    props: event.props.into_iter().collect(),
                    args: event.args.into_iter().collect(),
                    ..Default::default()
                };
                self.world.observe(&parsed, event.ch_index);
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        for (_, pkt) in self.conn.flush_net(clock::now().duration_since(self.started).as_secs_f64()) {
            self.socket.send_to(&pkt, self.server).map_err(|e| e.to_string())?;
            self.observe(WireDir::C2S, &pkt)?;
        }
        Ok(())
    }

    fn receive(&mut self, wait_for: Duration) -> Result<(), String> {
        let due = self.unanswered.front().map(|(due, _)| due.saturating_duration_since(clock::now()));
        let wait_for = due.map_or(wait_for, |due| due.min(wait_for));
        let data = if clock::stepped() {
            // Everything the server sent in its ticks so far is already here.
            let Some(data) = clock::received() else {
                if due.is_some_and(|d| d.is_zero()) { return self.answer() }
                return clock::advance(wait_for);
            };
            data
        } else {
            self.socket.set_read_timeout(Some(wait_for.max(Duration::from_micros(1)))).map_err(|e| e.to_string())?;
            let mut buf = vec![0; 65536];
            match self.socket.recv_from(&mut buf) {
                Ok((n, from)) if from == self.server => buf.truncate(n),
                Ok(_) => return Ok(()),
                Err(e) if would_block(&e) || e.kind() == std::io::ErrorKind::TimedOut => return self.answer(),
                Err(e) => return Err(e.to_string()),
            }
            buf
        };
        let data = data.as_slice();
        self.observe(WireDir::S2C, data)?;
        let rx = self.conn.received_packet_without_ack(data, clock::now().duration_since(self.started).as_secs_f64())?;
        if rx.packet_id == self.conn.in_packet_id {
            let (recorded, here) = self.moment;
            let at = recorded + clock::now().saturating_duration_since(here).as_millis() as u64;
            self.unanswered.push_back((clock::now() + Duration::from_millis(self.answered.to(at) - at), rx.packet_id));
        }
        // On this machine a packet is only lost when a socket is full, either way, and then what follows is not what the server did.
        let (lost, unheard) = (self.conn.stats.packets_lost_in, self.conn.stats.packets_lost_out);
        if clock::stepped() && lost + unheard > 0 {
            return Err(format!("{LOST_PACKETS} {lost} of the server's, {unheard} of its own"));
        }
        for (ch, dormant) in &rx.closed_channels {
            if *dormant && !rx.delivered_bunches.iter().any(|b| b.open && b.ch_index == *ch) { self.world.went_dormant(*ch); }
        }
        for b in rx.delivered_bunches.iter().filter(|b| b.ch_index == 0) {
            for m in ControlMessage::decode_bunch(b)? {
                match m {
                    ControlMessage::Challenge { .. } => self.challenged = true,
                    ControlMessage::Welcome { .. } => self.welcomed = true,
                    ControlMessage::Failure { error_msg } => return Err(format!("server rejection: {error_msg}")),
                    _ => {}
                }
            }
        }
        // The game answers once a frame for all it was sent, not once for each packet.
        if clock::more() { Ok(()) } else { self.answer() }
    }

    fn wait_for(&mut self, label: &str, pred: impl Fn(&Self) -> bool) -> Result<(), String> {
        let deadline = clock::now() + Duration::from_secs(15);
        while !pred(self) {
            let Some(remaining) = deadline.checked_duration_since(clock::now()) else {
                return Err(format!(
                    "waiting for {label} ({} live objects)",
                    self.world.objects.len()
                ));
            };
            self.receive(remaining)?;
        }
        Ok(())
    }

    /// `loading` is how long the recorded game took to load the map before it joined. The world goes on meanwhile.
    fn join(&mut self, rig3: bool, name: &str, loading: Duration) -> Result<(), String> {
        let mut pre = build_ark_preconnect(ARK_BUILD_ID);
        // The real game signs this packet; an unsigned one asks our server for its own client's shortcut.
        pre[0x54..0x68].fill(0x5a);
        self.socket.send_to(&pre, self.server).map_err(|e| e.to_string())?;
        self.observe(WireDir::C2S, &pre)?;
        self.conn.send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: ARK_ENGINE_MIN_NET_VERSION,
                remote_network_features: 0,
                checksum_guid: ARK_PROJECT_ID,
                client_checksum: ARK_BUILD_ID,
            }
            .to_bunch(true),
        )?;
        self.flush()?;
        self.wait_for("challenge", |c| c.challenged)?;
        self.conn.send_bunch(
            ControlMessage::Login {
                client_response: "OK".into(),
                request_url: format!("?Name={name}"),
                unique_id: UniqueNetIdRepl::steam(if rig3 { 76561198999000003 } else { 76561198999000001 }),
                flags: 0,
            }
            .to_bunch(false),
        )?;
        self.flush()?;
        self.wait_for("welcome", |c| c.welcomed)?;
        let loaded = self.started + loading;
        while let Some(left) = loaded.checked_duration_since(clock::now()) {
            self.receive(left)?;
        }
        self.conn
            .send_bunch(ControlMessage::Netspeed { net_speed: 100000 }.to_bunch(false))?;
        self.conn
            .send_bunch(ControlMessage::Join { join_token: 0 }.to_bunch(false))?;
        self.flush()
    }
}

fn remap_args(args: &mut [PropValue], remap: &dyn Fn(u32) -> Option<u32>) -> Result<(), String> {
    for arg in args {
        match arg {
            PropValue::Object(g) | PropValue::NetworkGuid(g) => {
                g.0 = remap(g.0).ok_or_else(|| format!("unresolved GUID {}", g.0))?
            }
            PropValue::Array(items) | PropValue::Struct(items) => remap_args(items, remap)?,
            PropValue::ItemNetInfo(item) => {
                item.item_archetype.0 = remap(item.item_archetype.0).ok_or("unresolved item archetype")?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// How far past a creature's middle a shot aimed at it goes, at most, cm: about half the body of the largest anyone shoots at here.
const AIMED_CM: f64 = 150.0;

/// Something the player did that says where they had to be: the thing they reached for, or a shot.
struct Stop {
    /// Which event of the recording it is, and how far the player had walked by then, cm.
    n: usize,
    far: f64,
    /// Where they stood.
    from: Option<[f64; 3]>,
    reached: Reached,
}

/// How far a player can be from the middle of a creature whose bag they open, cm (`UPrimalInventoryComponent`'s own
/// `MaxInventoryAccessDistance`; the size of its body comes on top).
const REACH_CM: f64 = 1000.0;

enum Reached {
    /// A creature, by its number in the recording, and where it was then.
    Creature(u32, [f64; 3]),
    /// Something that stands where it stood in the recording.
    Thing,
    /// Nothing: a shot is aimed from wherever the player is.
    Shot,
}

/// The walk of the replayed player. Creatures roam by chance, so the one the recorded player walked up to can be elsewhere here:
/// whoever wants to reach a creature walks to where it is. One within reach of where the recorded player stood needs no other walk.
/// For one that is not, the walk since the last thing they did bends to it a little with every
/// step, and back the same way to the next thing that stands still. Between them it stays as recorded.
#[derive(Default)]
struct Walk {
    stops: VecDeque<Stop>,
    far: f64,
    last: Option<[f64; 3]>,
    /// How far from the recorded walk they are now.
    aside: [f64; 3],
}

impl Walk {
    fn of<'a>(events: impl Iterator<Item = &'a ParsedEvent>) -> Self {
        let (mut world, mut walk) = (World::default(), Self::default());
        for (n, e) in events.enumerate() {
            world.observe(e, None);
            world.name_component(e);
            if e.dir != Some(WireDir::C2S) || e.kind != "rpc" { continue }
            walk.step_to(e);
            let object = match e.name.as_deref() {
                Some("ServerFireProjectile") => None,
                Some("ServerMultiUse") => e.args.get("ForObject"),
                Some("ServerActorViewRemoteInventory") => e.args.get("InventoryComp"),
                _ => continue,
            };
            let reached = match object {
                None => Reached::Shot,
                Some(WireValue::Guid(id)) => {
                    let id = world.objects.get(id).and_then(|o| o.component.as_ref()).map_or(*id, |c| c.0);
                    if Some(id) == world.pawn { continue }
                    match world.objects.get(&id).filter(|o| o.class.contains("Character_BP")).and_then(|o| o.seen_at(e.t_ms?)) {
                        Some(at) => Reached::Creature(id, at),
                        None => Reached::Thing,
                    }
                }
                Some(_) => continue,
            };
            walk.stops.push_back(Stop { n, far: walk.far, from: walk.last, reached });
        }
        Self { stops: walk.stops, ..Self::default() }
    }

    /// Takes the step a recorded move tells of: how long it is.
    fn step_to(&mut self, e: &ParsedEvent) -> Option<f64> {
        let to = e.name.as_deref().filter(|n| n.starts_with("ServerMove")).and_then(|_| place(e.args.get("ClientLoc")?))?;
        let step = self.last.map_or(0.0, |from| (0..3).map(|k| (to[k] - from[k]).powi(2)).sum::<f64>().sqrt());
        self.far += step;
        self.last = Some(to);
        Some(step)
    }

    /// Bends the move that is event `n` of the recording. `now` is this session's clock, ms.
    fn bend(&mut self, n: usize, e: &ParsedEvent, args: &mut [PropValue], original: &World, live: &mut World, now: u64) {
        while self.stops.front().is_some_and(|s| s.n <= n) { self.stops.pop_front(); }
        let from = self.last;
        let Some(step) = self.step_to(e) else { return };
        // A player the server moved goes on from there.
        if let (Some(put), Some(from), true) = (live.put.take(), from, self.aside != [0.0; 3]) {
            self.aside = std::array::from_fn(|k| put[k] - from[k]);
        }
        let goal = self.stops.front().and_then(|stop| match stop.reached {
            Reached::Creature(id, theirs) => {
                let ours = live.objects.get(&original.resolve(id, live)?)?.seen_at(now)?;
                let off = stop.from.map_or(0.0, |from| (0..3).map(|k| (ours[k] - from[k]).powi(2)).sum::<f64>().sqrt());
                Some((stop.far, if off > REACH_CM { std::array::from_fn(|k| ours[k] - theirs[k]) } else { [0.0; 3] }))
            }
            Reached::Thing => Some((stop.far, [0.0; 3])),
            Reached::Shot => None,
        });
        if let Some((far, goal)) = goal && step > 0.0 {
            let share = (step / (far - self.far + step)).min(1.0);
            self.aside = std::array::from_fn(|k| if share == 1.0 { goal[k] } else { self.aside[k] + (goal[k] - self.aside[k]) * share });
        }
        if self.aside == [0.0; 3] { return }
        // Where the player is comes after how they push, in every kind of move.
        if let Some(PropValue::Vector(at)) = args.iter_mut().rev().find(|a| matches!(a, PropValue::Vector(_))) {
            (at.x, at.y, at.z) = (at.x + self.aside[0] as f32, at.y + self.aside[1] as f32, at.z + self.aside[2] as f32);
        }
    }
}

/// A place given as three numbers.
fn place(v: &WireValue) -> Option<[f64; 3]> {
    let WireValue::Array(v) = v else { return None };
    v.iter().map(|x| match x { WireValue::Float(x) => Some(*x), WireValue::Int(x) => Some(*x as f64), _ => None }).collect::<Option<Vec<_>>>()?.try_into().ok()
}

/// The place in a `ReplicatedMovement`.
fn moved_to(v: &WireValue) -> Option<[f64; 3]> {
    let WireValue::Str(s) = v else { return None };
    let at = s.split_once("location: Vec3 {")?.1.split_once('}')?.0;
    at.split(',').filter_map(|p| p.split_once(':')?.1.trim().parse().ok()).collect::<Vec<f64>>().try_into().ok()
}

fn going_at(v: &WireValue) -> Option<[f64; 3]> {
    let WireValue::Str(s) = v else { return None };
    let speed = s.split_once("linear_velocity: Vec3 {")?.1.split_once('}')?.0;
    speed.split(',').filter_map(|p| p.split_once(':')?.1.trim().parse().ok()).collect::<Vec<f64>>().try_into().ok()
}

fn turned_to(v: &WireValue) -> Option<f64> {
    let WireValue::Str(s) = v else { return None };
    s.split_once("rotation: Rotator {")?.1.split_once("yaw:")?.1.split([',', '}']).next()?.trim().parse().ok()
}

/// The middle of the thickest body of a creature: ahead of, right of and above its own middle, in cm.
fn thick_of(class: &str) -> Option<[f64; 3]> {
    let row = include_str!("bodies.txt").lines().find_map(|l| l.strip_prefix(class)?.strip_prefix(' '))?;
    row.split(' ').filter_map(|n| n.parse().ok()).collect::<Vec<f64>>().try_into().ok()
}

/// The creature a shot fired at `fired` ms struck and how many ms later: the first the server says this player hurt before they
/// fired again.
fn struck_next<'a>(later: impl Iterator<Item = &'a ParsedEvent>, shooter: Option<u32>, fired: u64) -> Option<(u32, u64)> {
    let hit = later.take_while(|e| e.name.as_deref() != Some("ServerFireProjectile")).find(|e| {
        e.dir == Some(WireDir::S2C)
            && e.name.as_deref().is_some_and(|n| n.starts_with("PlayHitEffect"))
            && matches!((e.args.get("PawnInstigator"), shooter), (Some(WireValue::Guid(by)), Some(me)) if *by == me)
    })?;
    Some((hit.guid?, hit.t_ms?.saturating_sub(fired)))
}

fn references(v: &WireValue, ids: &mut Vec<u32>) {
    match v {
        WireValue::Guid(g) => ids.push(*g),
        WireValue::Array(values) => {
            for v in values {
                references(v, ids);
            }
        }
        _ => {}
    }
}

// DEFAULT is followed by an outer chain and serialized names. The first
// non-default outer is the only session-local number in this representation.
fn inline_paths(e: &ParsedEvent, refs: &mut Vec<u32>) -> Result<Vec<(Vec<u8>, usize, u32)>, String> {
    let mut paths = Vec::new();
    if let Some(raw) = e
        .detail
        .as_deref()
        .and_then(|s| s.split(';').next()?.strip_prefix("inline:"))
    {
        for hex in raw.split(',') {
            let bytes = decode_hex(hex).ok_or("invalid inline object bytes")?;
            let mut encoded = 1u32.to_le_bytes().to_vec();
            encoded.extend_from_slice(&bytes);
            let mut reader = BitReader::new(&encoded, encoded.len() * 8)?;
            PackageMapClient::new().read_object_ref(&mut reader)?;
            if reader.bits_left() != 0 {
                return Err("trailing inline object bytes".into());
            }
            let mut offset = 0;
            loop {
                let outer = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
                if outer != 1 {
                    refs.push(outer);
                    paths.push((bytes, offset, outer));
                    break;
                }
                offset += 4;
            }
        }
    }
    if refs.iter().filter(|g| **g == 1).count() != paths.len() {
        return Err("recording discarded inline object paths; redecode the original raw capture".into());
    }
    Ok(paths)
}

impl Client<'_> {
    fn dispatch(
        &mut self,
        original: &World,
        e: &ParsedEvent,
        mut args: Vec<PropValue>,
        diagnostic: bool,
    ) -> Result<Option<Vec<String>>, String> {
        let name = e.name.as_deref().ok_or("unnamed RPC")?;
        let target = e.guid.ok_or("no target")?;
        let owner = e.actor_guid.unwrap_or(target);
        let mut refs = vec![owner];
        if target != 1 && target != owner {
            refs.push(target);
        }
        let inline_component = |world: &World| {
            let actor = original.resolve(owner, world)?;
            let name = e.target.as_deref()?.rsplit_once('/')?.1;
            world.unique(|_, o| {
                o.component.as_ref().is_some_and(|(p, n)| *p == actor && n == name)
                    && Some(&o.class) == e.class.as_ref()
            })
        };
        // What the server under test never gave a number the client goes on calling by its actor and name.
        let unnumbered = |world: &World| {
            let actor = (target == 1 && inline_component(world).is_none()).then(|| original.resolve(owner, world))??;
            world.objects.get(&actor)?.channel?;
            Some((actor, e.target.as_deref()?.rsplit_once('/')?.1.to_string()))
        };
        let unknown = |world: &World| target == 1 && inline_component(world).is_none() && unnumbered(world).is_none();
        for val in e.args.values() {
            references(val, &mut refs);
        }
        let mut paths = inline_paths(e, &mut refs)?;
        let mut exported = HashSet::new();
        for part in e.detail.as_deref().unwrap_or_default().split(';') {
            let Some((id, path)) = part.strip_prefix("ref:").and_then(|s| s.split_once('=')) else {
                continue;
            };
            let id = id.parse::<u32>().map_err(|_| "invalid exported object ID")?;
            if original.objects.contains_key(&id) || !refs.contains(&id) {
                continue;
            }
            if id <= 1 || id == target || id == owner || !paths.is_empty() {
                return Err("ambiguous object reference order".into());
            }
            let mut outer = vec![1];
            let object = ParsedEvent {
                detail: Some(format!("inline:{path}")),
                ..Default::default()
            };
            paths.extend(inline_paths(&object, &mut outer)?);
            refs.retain(|g| *g != id);
            refs.extend_from_slice(&outer[1..]);
            exported.insert(id);
        }
        // `ServerReceivedPlayerControllerAck` is the stock client's answer
        // to the whole post-`Join` spawn/possession burst, not to the spawn
        // alone (stock: 12 PC replies in the same flush, then the ack). The
        // live server may split that burst across packets flushed ticks
        // apart, so resolving the PC GUID is not enough: wait until the live
        // session has actually received the S2C RPCs on this class that
        // preceded the ack in the recording. A clone that never sends one
        // times out below and names it, instead of the ack racing ahead and
        // the following inputs (level visibility etc.) landing before the
        // first reply.
        // A component both sides have by name, such as the player's inventory, needs no number from the server.
        let by_name = |world: &World| original.called(target, world).is_some();
        let ack_gate_class = (name == "ServerReceivedPlayerControllerAck")
            .then(|| e.class.clone().or_else(|| e.actor.clone()).unwrap_or_default());
        let deadline = clock::now()
            + if diagnostic {
                Duration::from_millis(100)
            } else if clock::stepped() {
                // What a server has not sent after two seconds of ticks it is not going to send.
                Duration::from_secs(2)
            } else {
                Duration::from_secs(22)
            };
        let wait_start = clock::now();
        let mut waiting = false;
        loop {
            let missing_rpcs: Vec<String> = match &ack_gate_class {
                Some(class) => self.world.missing_rpc_prerequisites(original, class),
                None => Vec::new(),
            };
            let unresolved: Vec<u32> = refs
                .iter()
                .copied()
                .filter(|g| match original.resolve_request(*g, &self.world, target, name) {
                    // A call goes out on its actor's channel; anything else it names only has to be known.
                    Some(there) => *g == owner && self.world.objects.get(&there).is_none_or(|o| o.channel.is_none()),
                    None => original.called(*g, &self.world).is_none(),
                })
                .collect();
            if unresolved.is_empty()
                && missing_rpcs.is_empty()
                && !unknown(&self.world)
            {
                if waiting {
                    eprintln!("replay-ready {name} elapsed_us={}", clock::now().duration_since(wait_start).as_micros());
                }
                break;
            }
            if !waiting && !clock::stepped() {
                waiting = true;
                eprintln!(
                    "replay-wait {name} unresolved={unresolved:?} prerequisites={missing_rpcs:?} inline={}",
                    unknown(&self.world)
                );
            }
            // One wait per object: a server that never sent it is not asked again for every request that names it.
            let given_up = clock::stepped() && unresolved.iter().any(|g| self.given_up.contains(g));
            let Some(left) = deadline.checked_duration_since(clock::now()).filter(|_| !given_up) else {
                self.given_up.extend(&unresolved);
                // A reply that never came does not stop a real client from going on.
                if clock::stepped() && unresolved.is_empty() && !unknown(&self.world) {
                    break;
                }
                let mut reasons: Vec<String> =
                    unresolved.iter().map(|g| format!("unresolved GUID {g} ({})", original.describe(*g))).collect();
                if let Some(class) = &ack_gate_class {
                    reasons.extend(missing_rpcs.iter().map(|rpc| {
                        format!("missing S2C rpc {class}::{rpc} before {name}")
                    }));
                }
                return Ok(Some(reasons));
            };
            self.receive(left)?;
        }
        let called: Vec<u32> = refs.iter().copied().filter(|g| *g != target && original.called(*g, &self.world).is_some()).collect();
        if called.len() > 1 || (!called.is_empty() && !paths.is_empty()) {
            return Ok(Some(vec!["ambiguous object reference order".into()]));
        }
        let by_path = |(actor, called): (u32, &str)| {
            let mut path = actor.to_le_bytes().to_vec();
            let mut text = crate::bitstream::BitWriter::new();
            text.write_fstring(called);
            path.extend(text.into_bytes());
            path
        };
        if let Some(it) = called.first().and_then(|g| original.called(*g, &self.world)) {
            self.pm.replay_inline.push_back(by_path(it));
        }
        let remap = |g| {
            if exported.contains(&g) || called.contains(&g) {
                Some(1)
            } else {
                original.resolve_request(g, &self.world, target, name)
            }
        };
        for (mut bytes, start, outer) in paths {
            bytes[start..start + 4].copy_from_slice(&remap(outer).ok_or("unresolved inline outer")?.to_le_bytes());
            self.pm.replay_inline.push_back(bytes);
        }
        let actor = remap(owner).ok_or("missing actor")?;
        let named = original.objects.get(&target).filter(|_| by_name(&self.world));
        let unnumbered = unnumbered(&self.world);
        let by_its_name = unnumbered.as_ref().map(|(actor, called)| Object {
            class: e.class.clone().unwrap_or_default(),
            component: Some((*actor, called.clone())),
            ..Default::default()
        });
        let recipient = if let Some((_, called)) = named.and_then(|o| o.component.as_ref()) {
            // The call's arguments are written before its target, and so are their paths.
            self.pm.replay_inline.push_back(by_path((actor, called)));
            Some(1)
        } else if let Some((actor, called)) = &unnumbered {
            self.pm.replay_inline.push_back(by_path((*actor, called)));
            Some(1)
        } else if target == 1 {
            inline_component(&self.world)
        } else {
            remap(target)
        }
        .ok_or("missing component")?;
        let root = self.world.objects.get(&actor).ok_or("no root actor")?;
        let channel = root.channel.ok_or("no open channel")?;
        let object = named.or(by_its_name.as_ref()).or_else(|| self.world.objects.get(&recipient)).ok_or("no live recipient")?;
        if named.is_none() && actor != recipient && object.component.as_ref().map(|p| p.0) != Some(actor) {
            return Err("component not attached to mapped actor".into());
        }
        if self.decoder.state.channels.get(&channel).map(|ch| ch.actor_guid.0) != Some(actor) {
            return Err("channel closed or reassigned".into());
        }
        let said = e.class.clone().unwrap_or_default();
        let class = if object.class.is_empty() { &said } else { &object.class };
        remap_args(&mut args, &remap)?;
        original.aim(&self.world, name, &mut args, (e.t_ms.unwrap_or(0), clock::ms()));
        for arg in &mut args {
            let Some((a, b)) = item_id(arg).and_then(|id| original.made_as(id, &self.world)) else { continue };
            *arg = match arg {
                PropValue::Struct(_) => PropValue::Struct(vec![PropValue::UInt32(a), PropValue::UInt32(b)]),
                _ => PropValue::Array(vec![PropValue::UInt32(a), PropValue::UInt32(b)]),
            };
        }
        let state = &mut self.decoder.state;
        let layout = resolve_class(&mut state.class_cache, &root.class);
        let layout = layout
            .0
            .as_ref()
            .ok_or_else(|| format!("no layout for {}", root.class))?;
        let ch = ActorChannel::new(channel, NetworkGuid(actor), layout);
        let resolved = resolve_class(&mut state.class_cache, class);
        let generated;
        let cache = if let Some(c) = self.decoder.recorded_rpcs.get(class).filter(|c| c.index_of(name).is_some()) {
            c
        } else if let Some(c) = resolved.1.as_ref().filter(|c| c.index_of(name).is_some()) {
            c
        } else {
            generated = gen_net_cache_for(class).ok_or_else(|| format!("no RPC table for {class}"))?;
            &generated
        };
        let (bunch, _) = if actor == recipient {
            ch.build_rpc_bunch(cache, NetworkGuid(actor), name, &args, &mut self.pm, &state.cache)
        } else {
            ch.build_client_subobject_rpc_bunch(cache, NetworkGuid(recipient), name, &args, &mut self.pm, &state.cache)
        }?;
        if !self.pm.replay_inline.is_empty() {
            return Err("unused inline reference".into());
        }
        self.conn.send_bunch(bunch)?;
        self.flush()?;
        Ok(None)
    }
}

/// New session, fresh ACK state, game inputs only. No login tickets, challenges,
/// packet sequences or channel indices are copied from the source recording. `layout` is the recording's own class dump,
/// without which a request to a class only the game files describe cannot be read, and so is never made.
pub fn replay_gameplay(
    text: &str,
    layout: Option<&str>,
    server: SocketAddr,
    out: &dyn WireEventSink,
    rig3: bool,
    diagnostic: bool,
) -> Result<usize, String> {
    let mut answered = Answered::default();
    let events = if text.contains(r#""kind":"datagram""#) {
        let mut raw = redecode_with_layout(text, true, layout)?.1;
        answered = Answered::take(&mut raw);
        typed(raw)
    } else {
        crate::wire_diff::parse_trace(text)?
            .into_iter()
            .map(|e| (e, None))
            .collect()
    };
    replay(events, layout, answered, server, out, rig3, diagnostic)
}

/// `replay_gameplay` for a recording already read with its `layout`.
pub fn replay_events(
    events: Vec<WireEvent>,
    layout: &str,
    answered: Answered,
    server: SocketAddr,
    out: &dyn WireEventSink,
) -> Result<usize, String> {
    replay(typed(events), Some(layout), answered, server, out, false, true)
}

type Recorded = Vec<(ParsedEvent, Option<Vec<PropValue>>)>;

fn typed(raw: Vec<WireEvent>) -> Recorded {
    raw.into_iter()
            .map(|e| {
                let typed = e.typed_args;
                let event = ParsedEvent {
                    t_ms: Some(e.t_ms),
                    dir: Some(e.dir),
                    kind: e.kind,
                    actor: e.actor,
                    class: e.class,
                    guid: e.guid,
                    actor_guid: e.actor_guid,
                    name: e.name,
                    target: e.target,
                    detail: e.detail,
                    props: e.props.into_iter().collect(),
                    args: e.args.into_iter().collect(),
                };
                (event, typed)
            })
            .collect()
}

/// When the recorded player closed their connection. Most recordings stop while they are still in the world.
fn said_goodbye(events: &Recorded) -> Option<u64> {
    events.iter().find(|(e, _)| e.dir == Some(WireDir::C2S) && e.name.as_deref() == Some("sns_connection_closed"))?.0.t_ms
}

fn replay(
    events: Recorded,
    layout: Option<&str>,
    answered: Answered,
    server: SocketAddr,
    out: &dyn WireEventSink,
    rig3: bool,
    diagnostic: bool,
) -> Result<usize, String> {
    if !server.ip().is_loopback() {
        return Err("gameplay replay requires a loopback clone".into());
    }
    let total = events
        .iter()
        .filter(|(e, _)| e.dir == Some(WireDir::C2S) && e.kind == "rpc")
        .count();
    if total == 0 {
        return Err("no decoded player requests".into());
    }
    let socket = match clock::socket(server)? {
        Some(socket) => socket,
        None => UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?,
    };
    let joined = events.iter().find(|(e, _)| e.kind == "control" && e.name.as_deref() == Some("NMT_Join"));
    let loading = joined.and_then(|(e, _)| e.t_ms?.checked_sub(events[0].0.t_ms?)).unwrap_or(0);
    // The world had been going for a while when the recorded game called: the player's `StartTime` is its age in seconds when they joined.
    let joined_at = events.iter().find_map(|(e, _)| match e.props.get("StartTime") {
        Some(WireValue::Int(v)) if e.class.as_deref() == Some("ShooterPlayerState") => u64::try_from(*v).ok(),
        _ => None,
    });
    let called = clock::now() + Duration::from_millis(joined_at.map_or(0, |s| (s * 1000).saturating_sub(loading)));
    while clock::stepped() && let Some(left) = called.checked_duration_since(clock::now()).filter(|l| !l.is_zero()) {
        clock::advance(left)?;
    }
    let mut client = Client {
        socket,
        server,
        conn: NetConnection::new_ark_client(),
        decoder: PassiveDecoder::new(),
        pm: PackageMapClient::new(),
        world: World::default(),
        out,
        started: clock::now(),
        challenged: false,
        welcomed: false,
        given_up: HashSet::new(),
        answered,
        moment: (events[0].0.t_ms.unwrap_or(0), clock::now()),
        unanswered: VecDeque::new(),
    };
    if let Some(text) = layout {
        client.decoder.recorded(text)?;
    }
    // The player goes by the name they had: the first the server calls them by.
    let name = events.iter().find_map(|(e, _)| match e.props.get("PlayerName") {
        Some(WireValue::Str(name)) if e.dir == Some(WireDir::S2C) && !name.is_empty() => Some(name.as_str()),
        _ => None,
    });
    client.join(rig3, name.unwrap_or("Replay"), Duration::from_millis(loading))?;
    let mut original = World::default();
    let mut walk = Walk::of(events.iter().map(|(e, _)| e));
    let mut base = None;
    let mut count = 0;
    let mut skipped = 0;
    let mut unsent = Vec::new();
    let mut waited_for_world = false;
    for (n, (e, typed)) in events.iter().enumerate() {
        original.observe(e, None);
        original.name_component(e);
        if e.dir != Some(WireDir::C2S) || e.kind != "rpc" {
            continue;
        }
        let time = e.t_ms.ok_or("missing request timestamp")?;
        if let Some((first, start)) = base {
            client.moment = (first, start);
            let due: Instant = start + Duration::from_millis(time.saturating_sub(first));
            while let Some(left) = due.checked_duration_since(clock::now()) {
                client.receive(left)?;
            }
        }
        let index = count + skipped + 1;
        let name = e.name.as_deref().unwrap_or("?");
        original.struck = (name == "ServerFireProjectile").then(|| struck_next(events[n + 1..].iter().map(|(e, _)| e), original.pawn, time)).flatten();
        let before_dispatch = clock::now();
        let mut args = match typed {
            Some(raw) => raw.clone(),
            None => crate::replay_args::rpc_args(
                e.class.as_deref().ok_or("missing RPC class")?,
                name,
                &e.args.clone().into_iter().collect::<Vec<_>>(),
                &Some,
            )
            .map_err(|why| format!("stopped at request {index}/{total} {name}: {why}"))?,
        };
        walk.bend(n, e, &mut args, &original, &mut client.world, clock::ms());
        let missing = client
            .dispatch(
                &original,
                e,
                args,
                diagnostic && waited_for_world,
            )
            .map_err(|why| format!("stopped at request {index}/{total} {name}: {why}"))?;
        let delay = clock::now().duration_since(before_dispatch);
        if delay > Duration::from_millis(100) {
            if missing.is_some() {
                waited_for_world = true;
            }
            if let Some((_, start)) = &mut base {
                if !clock::stepped() { eprintln!("replay-clock request={index} name={name} shift_us={}", delay.as_micros()); }
                *start += delay;
            }
        }
        if let Some(reasons) = missing {
            let reason = format!("request {index}/{total} {name}: {}", reasons.join("; "));
            if !diagnostic {
                return Err(format!("stopped at {reason}"));
            }
            if !clock::stepped() {
                eprintln!("gameplay: unresolved {reason}");
            }
            skipped += 1;
            unsent.push(reason);
            continue;
        }
        base.get_or_insert((time, clock::now()));
        count += 1;
    }
    client.wait_for("reliable acknowledgements", |c| !c.conn.has_unacked_reliable())?;
    let goodbye = said_goodbye(&events).zip(base).map(|(at, (first, start))| start + Duration::from_millis(at.saturating_sub(first)));
    let end = goodbye.unwrap_or_else(|| clock::now() + Duration::from_millis(500));
    while let Some(left) = end.checked_duration_since(clock::now()) {
        client.receive(left)?;
    }
    if goodbye.is_some() {
        // What `UNetConnection::Close` sends. The recorded player also closed their Steam session, which this one never had.
        client.conn.close_channel(crate::packet::CONTROL_CHANNEL_INDEX, false)?;
        client.flush()?;
        let heard = clock::now() + Duration::from_millis(100);
        while let Some(left) = heard.checked_duration_since(clock::now()) {
            client.receive(left)?;
        }
    }
    if skipped > 0 {
        return Err(format!("incomplete: sent {count}/{total}, unresolved {skipped}: {}", unsent.iter().take(3).cloned().collect::<Vec<_>>().join(", ")));
    }
    Ok(count)
}

// A partially inline path can still depend on a session-local static export.
// Replace that outer with DEFAULT + its full export chain, preserving the leaf.
pub(super) fn expand_static_outer(cache: &NetGuidCache, mut path: Vec<u8>) -> Vec<u8> {
    for offset in (0..path.len()).step_by(4) {
        let Some(word) = path.get(offset..offset + 4) else {
            break;
        };
        let id = u32::from_le_bytes(word.try_into().unwrap());
        if id == 1 {
            continue;
        }
        if id % 2 == 1
            && let Some(parent) = exported_path(cache, NetworkGuid(id))
        {
            path[offset..offset + 4].copy_from_slice(&1u32.to_le_bytes());
            path.splice(offset + 4..offset + 4, parent);
        }
        break;
    }
    path
}

// Static map objects may never have actor channels. Reconstruct UE's inline
// reference from the recorded export chain, stopping at a dynamic actor.
pub(super) fn exported_path(cache: &NetGuidCache, g: NetworkGuid) -> Option<Vec<u8>> {
    let mut chain = Vec::new();
    let mut cur = g;
    while cur.0 > 1 && (cur.0 % 2 == 1 || chain.is_empty()) {
        if chain.len() == 16 {
            return None;
        }
        let ent = cache.get(cur)?;
        chain.push(ent);
        cur = ent.outer;
    }
    if chain.is_empty() || cur.0 == 1 {
        return None;
    }
    let mut writer = crate::bitstream::BitWriter::new();
    for _ in 1..chain.len() {
        writer.write_u32(1);
    }
    writer.write_u32(cur.0);
    for (i, entry) in chain.into_iter().rev().enumerate() {
        writer.write_fstring(&entry.path_name);
        if i == 0 && cur.0 == 0 {
            writer.write_guid(entry.package_guid?);
        }
    }
    Some(writer.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_is_answered_when_the_recorded_game_answered_one_sent_then() {
        let packet = |t_ms, dir, id: i32, acks: &[i32]| {
            let mut e = WireEvent::new(t_ms, dir, "packet");
            e.args = vec![("id".into(), WireValue::Int(id.into())), ("acks".into(), WireValue::Array(acks.iter().map(|&a| WireValue::Int(a.into())).collect()))];
            e
        };
        // The player answers at once, loads for half a second, then answers all that came meanwhile. Numbers wrap at 14 bits.
        let mut events = vec![
            packet(100, WireDir::S2C, 16383, &[]),
            packet(110, WireDir::C2S, 1, &[16383]),
            packet(133, WireDir::S2C, 16384, &[]),
            WireEvent::new(140, WireDir::S2C, "rpc"),
            packet(400, WireDir::S2C, 16385, &[]),
            packet(633, WireDir::C2S, 2, &[0, 1]),
        ];
        let answered = Answered::take(&mut events);
        assert_eq!(events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["rpc"]);
        assert_eq!([100, 120, 200, 500, 700].map(|at| answered.to(at)), [110, 120, 633, 633, 700]);
        assert_eq!(answered.to(50), 50);
    }

    #[test]
    fn a_player_leaves_when_the_recorded_one_closed_their_connection() {
        let sns = |t_ms, dir, name: &str| {
            let mut e = WireEvent::new(t_ms, dir, "sns");
            e.name = Some(name.into());
            e
        };
        let asked = sns(5, WireDir::C2S, "sns_connect_request");
        assert_eq!(said_goodbye(&typed(vec![asked.clone(), WireEvent::new(9, WireDir::C2S, "rpc")])), None);
        // The server's answer to a goodbye is one too, and a player who hears none says theirs again.
        let left = [(20, WireDir::C2S), (24, WireDir::S2C), (48, WireDir::C2S)].map(|(at, dir)| sns(at, dir, "sns_connection_closed"));
        assert_eq!(said_goodbye(&typed([vec![asked], left.to_vec()].concat())), Some(20));
    }

    fn actor(world: &mut World, id: u32, class: &str, ch: u32) {
        world.observe(
            &ParsedEvent {
                guid: Some(id),
                class: Some(class.into()),
                kind: "spawn".into(),
                dir: Some(WireDir::S2C),
                ..Default::default()
            },
            Some(ch),
        );
    }

    #[test]
    fn role_and_component_follow_new_channels_even_when_old_guid_is_another_actor() {
        let mut src = World::default();
        let mut dst = World::default();
        for (world, pc, pawn, comp) in [(&mut src, 2, 8, 732), (&mut dst, 10, 12, 87)] {
            actor(world, pc, "PlayerControllerBlueprint_C", pc + 1);
            actor(world, pawn, "PlayerPawnTest_Male_C", pawn + 1);
            world.pawn = Some(pawn);
            world.observe(
                &ParsedEvent {
                    dir: Some(WireDir::S2C),
                    guid: Some(comp),
                    actor_guid: Some(pawn),
                    kind: "subobject".into(),
                    name: Some("CharMoveComp".into()),
                    class: Some("CharacterMovementComponent".into()),
                    ..Default::default()
                },
                None,
            );
        }
        actor(&mut dst, 8, "Rex_Character_BP_C", 3);
        assert_eq!(src.resolve(2, &dst), Some(10));
        assert_eq!(src.resolve(8, &dst), Some(12));
        assert_eq!(src.resolve(732, &dst), Some(87));
        actor(&mut dst, 42, "Different_C", 13);
        assert_eq!(src.resolve(732, &dst), None);
    }

    #[test]
    fn release_after_switch_requires_the_previous_weapon_and_its_owner() {
        let mut src = World::default();
        let mut dst = World::default();
        for (world, pawn, weapon) in [(&mut src, 8, 44), (&mut dst, 12, 88)] {
            actor(world, pawn, "PlayerPawnTest_Male_C", 5);
            actor(world, weapon, "WeapFists_C", 17);
            world.pawn = Some(pawn);
            world.objects.get_mut(&pawn).unwrap().keys.insert("CurrentWeapon".into(), WireValue::Guid(weapon));
            world.objects.get_mut(&weapon).unwrap().keys.insert("Owner".into(), WireValue::Guid(pawn));
        }
        for next in [0, 90] {
            let mut e = ParsedEvent { dir: Some(WireDir::S2C), kind: "props".into(), guid: Some(12), ..Default::default() };
            e.props.insert("CurrentWeapon".into(), WireValue::Guid(next));
            dst.observe(&e, Some(5));
        }
        assert_eq!(src.resolve_request(44, &dst, 44, "ServerStopFire"), Some(88));
        assert_eq!(src.resolve_request(44, &dst, 44, "ServerStartFire"), None);
        assert_eq!(src.resolve_request(44, &dst, 99, "ServerStopFire"), None);
        // Metal pick: neither initial weapon layout decoded, but both pawn
        // CurrentWeapon deltas did. Only the previous channel can receive stop.
        src.objects.get_mut(&44).unwrap().keys.remove("Owner");
        dst.objects.get_mut(&88).unwrap().keys.remove("Owner");
        assert_eq!(src.resolve_request(44, &dst, 44, "ServerStopFire"), Some(88));
        assert_eq!(src.resolve_request(44, &dst, 44, "ServerStartFire"), None);
        dst.objects.get_mut(&88).unwrap().keys.insert("Owner".into(), WireValue::Guid(13));
        assert_eq!(src.resolve_request(44, &dst, 44, "ServerStopFire"), None);
        actor(&mut dst, 92, "WeapFists_C", 17);
        assert_eq!(src.resolve_request(44, &dst, 44, "ServerStopFire"), None);
    }

    #[test]
    fn repeated_dino_classes_require_both_persistent_ids_and_a_unique_match() {
        let mut src = World::default();
        let mut dst = World::default();
        for (source, g, id) in [(true, 4, 17), (false, 4, 16), (false, 22, 17)] {
            let world = if source { &mut src } else { &mut dst };
            actor(world, g, "Rex_Character_BP_C", g);
            let keys = &mut world.objects.get_mut(&g).unwrap().keys;
            keys.insert("DinoID1".into(), WireValue::Int(10));
            keys.insert("DinoID2".into(), WireValue::Int(id));
        }
        assert_eq!(src.resolve(4, &dst), Some(22));
        dst.objects.insert(24, dst.objects[&22].clone());
        assert_eq!(src.resolve(4, &dst), None);
    }

    #[test]
    fn a_dormant_actor_heard_on_the_controllers_channel_stays_itself() {
        let mut world = World::default();
        actor(&mut world, 2, "PlayerControllerBlueprint_C", 1);
        actor(&mut world, 1460, "Thatch_Floor_C", 9);
        let heard = ParsedEvent {
            dir: Some(WireDir::S2C),
            kind: "subobject".into(),
            guid: Some(1460),
            actor_guid: Some(2),
            name: Some("subobject_1460".into()),
            ..Default::default()
        };
        world.observe(&heard, Some(1));
        assert_eq!(world.objects[&1460].class, "Thatch_Floor_C");
        assert!(world.objects[&1460].component.is_none());
    }

    #[test]
    fn a_shot_goes_to_the_creature_it_was_aimed_at_wherever_it_has_walked() {
        let (mut src, mut dst) = (World::default(), World::default());
        for (world, g, x) in [(&mut src, 4, "0.0"), (&mut dst, 22, "1000.0")] {
            actor(world, g, "Dodo_Character_BP_C", g);
            let mut said = ParsedEvent { dir: Some(WireDir::S2C), kind: "props".into(), guid: Some(g), ..Default::default() };
            said.props.insert("ReplicatedMovement".into(), WireValue::Str(format!("RepMovement(RepMovement {{ location: Vec3 {{ x: {x}, y: 1000.0, z: 0.0 }}, rotation: Rotator {{ pitch: 0.0 }} }})")));
            said.props.insert("DinoID1".into(), WireValue::Int(10));
            said.props.insert("DinoID2".into(), WireValue::Int(17));
            world.observe(&said, None);
        }
        let v = |x, y| PropValue::Vector(crate::bitstream::Vec3 { x, y, z: 0.0 });
        let shot = |way| { let mut args = vec![v(0.0, 0.0), way]; src.aim(&dst, "ServerFireProjectile", &mut args, (0, 0)); args.remove(1) };
        let half = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(shot(v(0.0, 1.0)), v(half, half));
        assert_eq!(shot(v(0.0, -1.0)), v(0.0, -1.0), "at nothing");
    }

    #[test]
    fn a_shot_that_struck_goes_for_the_body_whichever_way_the_creature_faces() {
        let (mut src, mut dst) = (World::default(), World::default());
        for (world, g) in [(&mut src, 4), (&mut dst, 22)] {
            actor(world, g, "Dodo_Character_BP_C", g);
            let mut said = ParsedEvent { dir: Some(WireDir::S2C), kind: "props".into(), guid: Some(g), ..Default::default() };
            said.props.insert("ReplicatedMovement".into(), WireValue::Str("RepMovement(RepMovement { location: Vec3 { x: 1000.0, y: 0.0, z: 0.0 }, rotation: Rotator { pitch: 0.0, yaw: 90.0, roll: 0.0 } })".into()));
            said.props.insert("DinoID1".into(), WireValue::Int(10));
            said.props.insert("DinoID2".into(), WireValue::Int(17));
            world.observe(&said, None);
        }
        let hit = |guid, by| {
            let mut e = ParsedEvent { dir: Some(WireDir::S2C), kind: "rpc".into(), t_ms: Some(1200), guid: Some(guid), name: Some("PlayHitEffectPoint".into()), ..Default::default() };
            e.args.insert("PawnInstigator".into(), WireValue::Guid(by));
            e
        };
        let fired = ParsedEvent { name: Some("ServerFireProjectile".into()), ..Default::default() };
        assert_eq!(struck_next([hit(9, 7), hit(4, 8)].iter(), Some(8), 1000), Some((4, 200)));
        assert_eq!(struck_next([fired, hit(4, 8)].iter(), Some(8), 1000), None, "the next shot's");
        src.struck = Some((4, 200));
        let v = |x, y, z| PropValue::Vector(crate::bitstream::Vec3 { x, y, z });
        let mut args = vec![v(0.0, 0.0, 0.0), v(1.0, 0.0, 0.0)];
        src.aim(&dst, "ServerFireProjectile", &mut args, (1000, 1000));
        let PropValue::Vector(way) = &args[1] else { panic!() };
        let [ahead, right, up] = thick_of("Dodo_Character_BP_C").unwrap();
        let along = (1000.0 - right) / f64::from(way.x);
        assert!((f64::from(way.y) * along - ahead).abs() < 0.01 && (f64::from(way.z) * along - up).abs() < 0.01, "{way:?}");
        // Here it walks at 50 cm a second and was heard of 0.3 s ago; the shot takes 0.2 s more.
        dst.objects.get_mut(&22).unwrap().going = Some(([0.0, 50.0, 0.0], 700));
        let mut args = vec![v(0.0, 0.0, 0.0), v(1.0, 0.0, 0.0)];
        src.aim(&dst, "ServerFireProjectile", &mut args, (1000, 1000));
        let PropValue::Vector(way) = &args[1] else { panic!() };
        let along = (1000.0 - right) / f64::from(way.x);
        assert!((f64::from(way.y) * along - ahead - 25.0).abs() < 0.1, "{way:?}");
    }

    #[test]
    fn a_player_walks_up_to_the_creature_where_it_is_and_back_to_what_stands_still() {
        let (mut src, mut dst) = (World::default(), World::default());
        let mut events = Vec::new();
        for (world, g, x) in [(&mut src, 4, "1000.0"), (&mut dst, 22, "3000.0")] {
            let mut said = ParsedEvent { dir: Some(WireDir::S2C), kind: "spawn".into(), class: Some("Dodo_Character_BP_C".into()), guid: Some(g), ..Default::default() };
            said.props.insert("ReplicatedMovement".into(), WireValue::Str(format!("RepMovement(RepMovement {{ location: Vec3 {{ x: {x}, y: 0.0, z: 0.0 }} }})")));
            said.props.insert("DinoID1".into(), WireValue::Int(10));
            said.props.insert("DinoID2".into(), WireValue::Int(17));
            world.observe(&said, Some(g));
            if g == 4 { events.push(said); }
        }
        let asks = |name: &str, arg: &str, v| {
            let mut e = ParsedEvent { dir: Some(WireDir::C2S), kind: "rpc".into(), t_ms: Some(1000), name: Some(name.into()), ..Default::default() };
            e.args.insert(arg.into(), v);
            e
        };
        let moves = |x: f64| asks("ServerMove", "ClientLoc", WireValue::Array([x, 0.0, 0.0].map(WireValue::Float).into()));
        events.extend([moves(0.0), moves(500.0), moves(1000.0), asks("ServerMultiUse", "ForObject", WireValue::Guid(4)), moves(1000.0)]);
        events.extend([moves(500.0), moves(0.0), asks("ServerMultiUse", "ForObject", WireValue::Guid(99)), moves(200.0)]);
        let went = |live: &mut World| {
            let mut walk = Walk::of(events.iter());
            let mut went = Vec::new();
            for (n, e) in events.iter().enumerate() {
                let v = |x| PropValue::Vector(crate::bitstream::Vec3 { x, y: 0.0, z: 0.0 });
                let mut args = vec![v(7.0), v(0.0)];
                walk.bend(n, e, &mut args, &src, live, 1000);
                assert_eq!(args[0], v(7.0), "how they push stays");
                let PropValue::Vector(by) = &args[1] else { panic!() };
                if e.name.as_deref() == Some("ServerMove") { went.push(by.x); }
            }
            went
        };
        assert_eq!(went(&mut dst), [0.0, 1000.0, 2000.0, 2000.0, 1000.0, 0.0, 0.0]);
        dst.objects.get_mut(&22).unwrap().at = Some([1900.0, 0.0, 0.0]);
        assert_eq!(went(&mut dst), [0.0; 7], "within reach from where they stood");
    }

    #[test]
    fn a_dormant_actor_outlives_the_channel_it_had() {
        let mut world = World::default();
        actor(&mut world, 1404, "BP_SPlusCraftingStation_C", 202);
        actor(&mut world, 7, "Dodo_Character_BP_C", 203);
        world.went_dormant(202);
        actor(&mut world, 1500, "WeapFists_C", 202);
        actor(&mut world, 1501, "WeapFists_C", 203);
        assert!(world.objects.contains_key(&1404));
        assert!(!world.objects.contains_key(&7), "one that left for good is forgotten");
    }

    #[test]
    fn a_bag_the_server_never_numbered_is_called_by_name() {
        let (mut recorded, mut live) = (World::default(), World::default());
        actor(&mut recorded, 8, "PlayerPawnTest_Male_C", 3);
        actor(&mut live, 50, "PlayerPawnTest_Male_C", 3);
        (recorded.pawn, live.pawn) = (Some(8), Some(50));
        let bag = |name: &str, by_name| Object { class: "PrimalInventoryComponent".into(), component: Some((if by_name { 8 } else { 50 }, name.into())), by_name, ..Default::default() };
        recorded.objects.insert(1062, bag("PrimalInventory1", true));
        assert_eq!(recorded.called(1062, &live), Some((50, "PrimalInventory1")));
        live.objects.insert(60, bag("PrimalInventory1", false));
        assert_eq!(recorded.called(1062, &live), None, "it has a number now");
        assert_eq!(recorded.resolve(1062, &live), Some(60));
    }

    #[test]
    fn a_placed_structure_is_the_one_of_its_class_at_its_place() {
        let mut src = World::default();
        let mut dst = World::default();
        actor(&mut src, 4, "PreservingBin_C", 2);
        for (g, class) in [(8, "PreservingBin_C"), (10, "PreservingBin_C"), (12, "StorageBox_C")] {
            actor(&mut dst, g, class, g);
            dst.objects.get_mut(&g).unwrap().spawn_location = Some([2., 3., if g == 10 { 5. } else { 4. }]);
        }
        assert_eq!(src.resolve(4, &dst), None);
        src.objects.get_mut(&4).unwrap().spawn_location = Some([2., 3., 4.]);
        assert_eq!(src.resolve(4, &dst), Some(8));
        dst.objects.insert(14, dst.objects[&8].clone());
        assert_eq!(src.resolve(4, &dst), None);
        dst.objects.retain(|g, _| *g == 10);
        assert_eq!(src.resolve(4, &dst), None);
    }

    #[test]
    fn sleeper_requires_a_unique_sleeping_pawn_and_respects_conflicting_saved_ids() {
        let mut src = World::default();
        let mut dst = World::default();
        actor(&mut src, 4, "PlayerPawn_Mod_C", 2);
        actor(&mut dst, 8, "PlayerPawn_Mod_C", 3);
        src.objects.get_mut(&4).unwrap().spawn_location = Some([2., 3., 4.]);
        let live = dst.objects.get_mut(&8).unwrap();
        live.spawn_location = Some([2., 3., 3.]);
        live.keys.insert("bIsSleeping".into(), WireValue::Bool(true));
        live.keys.insert("LinkedPlayerDataID".into(), WireValue::UInt(11));
        assert_eq!(src.resolve(4, &dst), Some(8));
        dst.objects.insert(10, dst.objects[&8].clone());
        assert_eq!(src.resolve(4, &dst), None);
        dst.objects.remove(&10);
        src.objects
            .get_mut(&4)
            .unwrap()
            .keys
            .insert("LinkedPlayerDataID".into(), WireValue::UInt(12));
        assert_eq!(src.resolve(4, &dst), None);
    }

    fn s2c_rpc(world: &mut World, guid: u32, class: &str, name: &str) {
        world.observe(
            &ParsedEvent {
                dir: Some(WireDir::S2C),
                kind: "rpc".into(),
                guid: Some(guid),
                actor_guid: Some(guid),
                actor: Some(class.into()),
                class: Some(class.into()),
                name: Some(name.into()),
                ..Default::default()
            },
            None,
        );
    }

    #[test]
    fn ack_gate_waits_for_the_recorded_replies_not_just_the_pc_spawn() {
        // Stock startup: the PC spawn flush carries its Client* replies and
        // only then does the client ack. A live server that splits the
        // burst across flushes must not let the ack (and the inputs behind
        // it) outrun the replies merely because the PC GUID resolves.
        let pc = "PlayerControllerBlueprint_C";
        let replies = [
            "ClientSetHUD",
            "ClientNotifyReconnected",
            "ClientRestart",
            "ClientSetRotation",
            "ClientSetRotation",
            "ClientNotifyAdmin",
            "ClientCapBandwidth",
            "ClientVoiceHandshakeComplete",
            "ClientEnableNetworkVoice",
            "ClientGameStarted",
            "ClientStartOnlineGame",
            "ClientRunLocalConsoleCommand",
        ];
        let mut src = World::default();
        actor(&mut src, 2, pc, 3);
        for name in replies {
            s2c_rpc(&mut src, 2, pc, name);
        }
        // An unrelated class's reply must not gate the PC ack.
        s2c_rpc(&mut src, 8, "PlayerPawnTest_Male_C", "ClientClearTribeRequest");

        let mut dst = World::default();
        actor(&mut dst, 8, pc, 4);
        // The old gate already passes here: spawn alone resolved the PC.
        assert_eq!(src.resolve(2, &dst), Some(8));
        let missing = dst.missing_rpc_prerequisites(&src, pc);
        assert_eq!(missing.len(), 11, "distinct replies before the ack: {missing:?}");
        assert!(missing.contains(&"ClientRestart".to_string()));

        for name in replies {
            s2c_rpc(&mut dst, 8, pc, name);
        }
        assert!(dst.missing_rpc_prerequisites(&src, pc).is_empty());
    }

    #[test]
    fn partially_inline_map_path_matches_the_full_export() {
        let mut cache = NetGuidCache::new();
        let package = crate::bitstream::Guid::ZERO;
        let level = cache.register_static_path("/Game/Map.Map:PersistentLevel", package);
        let full = cache.register_static_path("/Game/Map.Map:PersistentLevel.Ground.Collision", package);
        let mut w = crate::bitstream::BitWriter::new();
        w.write_u32(1);
        w.write_u32(level.0);
        w.write_fstring("Ground");
        w.write_fstring("Collision");
        assert_eq!(
            expand_static_outer(&cache, w.into_bytes()),
            exported_path(&cache, full).unwrap()
        );
    }

    #[test]
    fn a_new_item_goes_by_the_number_this_server_gave_it() {
        let add = |inventory: u32, id: (u32, u32)| ParsedEvent {
            dir: Some(WireDir::S2C),
            kind: "rpc".into(),
            name: Some("ClientAddActorItem".into()),
            detail: Some(format!(";item_path=/Game/Wood.Wood_C;ref:{inventory}=080000000400000042616700")),
            args: [
                ("forInventory".to_string(), WireValue::Guid(inventory)),
                ("ItemInfo".to_string(), WireValue::Str(format!("ItemNetInfo(ItemNetInfo {{ item_id1: {}, item_id2: {}, item_quantity: 1 }})", id.0, id.1))),
            ].into(),
            ..Default::default()
        };
        let world = |inventory: u32, ids: &[(u32, u32)]| {
            let mut w = World::default();
            w.objects.insert(8, Object { class: "PlayerControllerBlueprint_C".into(), channel: Some(1), ..Default::default() });
            for id in ids { w.observe(&add(inventory, *id), None); }
            w
        };
        assert_eq!(referred(";ref:20=080000000400000042616700"), [(20, 8, "Bag".to_string())]);
        let (stock, ours) = (world(20, &[(1, 1), (5, 5), (6, 6)]), world(30, &[(1, 1), (7, 7), (9, 9)]));
        assert_eq!(stock.made_as((1, 1), &ours), None, "a saved item keeps its number");
        assert_eq!(stock.made_as((5, 5), &ours), Some((7, 7)));
        assert_eq!(stock.made_as((6, 6), &ours), Some((9, 9)));
        assert_eq!(stock.made_as((6, 6), &world(30, &[(1, 1), (7, 7)])), None, "one this server never made");
    }

    #[test]
    fn inline_object_cannot_be_reconstructed_from_a_bare_default_guid() {
        assert!(inline_paths(&ParsedEvent::default(), &mut vec![1]).is_err());
        let mut w = crate::bitstream::BitWriter::new();
        w.write_u32(1);
        w.write_u32(12);
        w.write_fstring("MyInventory");
        let mut pm = PackageMapClient::new();
        *pm.capture_inline.get_mut() = Some(Vec::new());
        let mut r = BitReader::new(w.as_bytes(), w.num_bits()).unwrap();
        assert_eq!(pm.read_object_ref(&mut r).unwrap(), NetworkGuid::DEFAULT);
        let path = pm.capture_inline.get_mut().take().unwrap().pop().unwrap();
        let mut refs = vec![1];
        let e = ParsedEvent {
            detail: Some(format!("inline:{}", hex_prefix(&path, path.len()))),
            ..Default::default()
        };
        assert_eq!(inline_paths(&e, &mut refs).unwrap()[0].2, 12);
        assert_eq!(refs, vec![1, 12]);
    }
}
