//! The Shrink Gate (Jon, Dec 20 2026: "gates but instead of a door its a 10x shrinkifier. so i can
//! just walk my dinos in and they get smaller and i get smaller like a shrink room, the gate just goes
//! on a regular frame. have it be higher up in the engrams tier").
//!
//! What it is and how the client half sees it: `ark_contracts::shrink_gate`. This server half:
//! - un-hides the Metal Dinosaur Gate engram at the Shrink Gate's level and cost (game mode and
//!   game state `OverrideEngramEntries`) and renames the item and structure on the server;
//! - remembers which `Gate_Metal_C` already stood on the map the first time it ran (those stay
//!   plain gates), so every one placed after that is a shrink gate;
//! - watches survivors and tames near shrink gates; one that walks all the way through an open gate
//!   (from one side, through the opening, to the other side) flips size: 1/10 of its own scale, or
//!   back to its own scale. Wild dinos and babies never shrink (a baby's growth sets its scale);
//! - keeps the size: a shrunk pawn's scale is put back whenever ARK resets it (dismounting resets a
//!   rider's scale in `AShooterCharacter::ClearRidingDino`), across logouts (the sleeping body is
//!   still in the world), cryopods (same `DinoID`) and server restarts (`shrink-gate.json`).
//!   Death ends it. Riders and carried pawns are left alone while attached; their attachment
//!   decides how they look until they get off;
//! - tells every DLL client the list of shrunk pawns (`shrink reset` + `shrink set`), because actor
//!   scale isn't replicated.
//!
//! Movement speed, jump and carry weight stay stock: a shrunk survivor runs as fast as before.
use ark_contracts::shrink_gate::{PawnKey, SHRINK_FACTOR};
use std::collections::{BTreeMap, HashSet};

/// The state file next to the map's other livemods state.
pub const STATE_FILE: &str = "shrink-gate.json";

/// The opening of a closed `Gate_Metal_C`, in the gate actor's own frame (location and yaw), read
/// on a testmap (Dec 21 2026) from the stock blueprint: its two leaves (`StructureMesh` under
/// `DoorRoot` at (-368, 4, -15), `SecondDoor` under `SecondDoorTransform` at (0, 4, -15), both
/// `SM_Gate_Door`, scale 1.025) each carry one collision box 184 x 10.4 x 639 (`BodySetup.AggGeom`),
/// so together they span local X -373..13 and Z -246..394, and are 10 uu thin along local Y. The
/// gate's own snap point sits at X -180, the same centre. Local Y is the way through.
pub const GATE_CENTER_LOCAL: [f32; 3] = [-180.0, 0.0, 74.0];
pub const GATE_HALF_WIDTH_UU: f32 = 193.0;
pub const GATE_HALF_HEIGHT_UU: f32 = 320.0;
/// How far past the gate's edges and top/bottom a crossing still counts (a capsule's centre passes
/// a little inside the frame, a big dino's centre can sit above a short gate's top).
pub const OPENING_MARGIN_UU: f32 = 60.0;
pub const OPENING_MARGIN_Z_UU: f32 = 250.0;
/// A pawn has left the doorway once its centre is this far from the gate's plane; standing in the
/// doorway and rocking across the plane never flips size.
pub const SETTLE_UU: f32 = 80.0;
/// Pawns this close to a shrink gate (centre to actor) are checked every pass.
pub const WATCH_RADIUS_UU: f32 = 2_500.0;

/// One gate's frame on the server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GateFrame {
    pub at: [f32; 3],
    pub yaw: f32,
}

impl GateFrame {
    /// A world point relative to the opening's centre as `[through, across, up]`: distance in
    /// front of (+) or behind (-) the gate, along its width, and up.
    pub fn local(&self, p: [f32; 3]) -> [f32; 3] {
        let (s, c) = self.yaw.to_radians().sin_cos();
        let d = [p[0] - self.at[0], p[1] - self.at[1], p[2] - self.at[2]];
        let l = [d[0] * c + d[1] * s, -d[0] * s + d[1] * c, d[2]];
        [l[1] - GATE_CENTER_LOCAL[1], l[0] - GATE_CENTER_LOCAL[0], l[2] - GATE_CENTER_LOCAL[2]]
    }

    /// True when a point on the gate's plane (`[0, across, up]`) lies within its opening.
    pub fn in_opening(l: [f32; 3]) -> bool {
        l[1].abs() <= GATE_HALF_WIDTH_UU + OPENING_MARGIN_UU && l[2].abs() <= GATE_HALF_HEIGHT_UU + OPENING_MARGIN_Z_UU
    }
}

/// One pawn's progress through one gate.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Crossing {
    /// The side (sign of `through`) the pawn last stood clear of the doorway on.
    side: Option<bool>,
    /// It has crossed the plane inside the opening since it left `side`.
    through: bool,
    /// Last local position seen.
    last: Option<[f32; 3]>,
}

impl Crossing {
    /// Feeds the pawn's next local position; true when it just walked all the way through.
    pub fn step(&mut self, l: [f32; 3]) -> bool {
        if let Some(p) = self.last {
            if (p[0] > 0.0) != (l[0] > 0.0) && p[0] != l[0] {
                let t = p[0] / (p[0] - l[0]);
                let hit = [0.0, p[1] + (l[1] - p[1]) * t, p[2] + (l[2] - p[2]) * t];
                // Crossing outside the opening (around the frame) cancels a crossing inside it.
                self.through = GateFrame::in_opening(hit);
            }
        }
        self.last = Some(l);
        if l[0].abs() < SETTLE_UU {
            return false;
        }
        let now = l[0] > 0.0;
        match self.side {
            None => {
                self.side = Some(now);
                self.through = false;
                false
            }
            Some(s) if s == now => {
                // Back out on the side it came from: whatever it did in the doorway doesn't count.
                self.through = false;
                false
            }
            Some(_) => {
                let flipped = self.through;
                self.side = Some(now);
                self.through = false;
                flipped
            }
        }
    }
}

/// What the map remembers (`shrink-gate.json`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Registry {
    /// `StructureID`s of the `Gate_Metal_C` that stood on the map before the feature first ran;
    /// `None` until the first full pass took that census.
    pub legacy: Option<HashSet<u32>>,
    /// Shrunk pawns and the scale each one had before it shrank.
    pub shrunk: BTreeMap<PawnKey, f32>,
}

impl Registry {
    pub fn is_shrink_gate(&self, structure_id: u32) -> bool {
        self.legacy.as_ref().is_some_and(|l| !l.contains(&structure_id))
    }

    /// The world scale a pawn should show, if it is shrunk.
    pub fn target(&self, k: PawnKey) -> Option<f32> {
        self.shrunk.get(&k).map(|own| own * SHRINK_FACTOR)
    }

    /// Flips `k`'s size; `own` is its current scale when it isn't shrunk. Returns the new scale.
    pub fn toggle(&mut self, k: PawnKey, own: f32) -> f32 {
        match self.shrunk.remove(&k) {
            Some(was) => was,
            None => {
                let own = if own.is_finite() && own > 0.0 { own } else { 1.0 };
                self.shrunk.insert(k, own);
                own * SHRINK_FACTOR
            }
        }
    }

    /// The `shrink set` list for clients.
    pub fn wire_list(&self) -> Vec<(PawnKey, f32)> {
        self.shrunk.iter().map(|(&k, &own)| (k, own * SHRINK_FACTOR)).collect()
    }

    pub fn to_json(&self) -> String {
        let mut legacy: Vec<u32> = self.legacy.iter().flatten().copied().collect();
        legacy.sort_unstable();
        let shrunk: serde_json::Map<String, serde_json::Value> =
            self.shrunk.iter().map(|(k, own)| (k.wire(), serde_json::json!(own))).collect();
        serde_json::json!({ "legacy_gates": self.legacy.as_ref().map(|_| legacy), "shrunk": shrunk }).to_string()
    }

    pub fn from_json(s: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        let legacy = v.get("legacy_gates").and_then(|l| l.as_array()).map(|a| {
            a.iter().filter_map(|x| x.as_u64()).filter_map(|x| u32::try_from(x).ok()).collect::<HashSet<u32>>()
        });
        let mut shrunk = BTreeMap::new();
        if let Some(m) = v.get("shrunk").and_then(|m| m.as_object()) {
            for (k, own) in m {
                if let (Some(k), Some(own)) = (PawnKey::parse(k), own.as_f64()) {
                    if own.is_finite() && own > 0.0 {
                        shrunk.insert(k, own as f32);
                    }
                }
            }
        }
        Some(Self { legacy, shrunk })
    }
}

/// Scales differ enough to set again (ARK reset it, or it was never applied).
pub fn needs_scale(current: f32, target: f32) -> bool {
    !current.is_finite() || (current - target).abs() > target.abs() * 0.01 + 1e-4
}

#[cfg(target_os = "linux")]
pub use live::{sync_player, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_contracts::shrink_gate::{
        DEFAULT_LEVEL, DEFAULT_POINTS, DESCRIPTION, DISPLAY_NAME, ENGRAM_CLASS, encode_full, encode_gate,
    };
    use ark_server_abi::engrams::set_engram_override;
    use ark_server_abi::offsets::WILD_TEAM_MAX;
    use ark_server_abi::reflect;
    use ark_server_abi::reflect_call::{ReflectValue, call_ufunc};
    use ark_server_abi::ue::{is_canonical_ptr, is_valid_uobj, write_ue_fstring};
    use ark_server_abi::world::{actor_location_yaw, for_each_actor_slice, game_world, get_world_from_actor, load_class};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::{Duration, Instant};

    const GATE_CLASS_PATH: &str = "/Game/PrimalEarth/Structures/Metal/Gate_Metal.Gate_Metal_C";
    const ITEM_CLASS_PATH: &str =
        "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Metal/PrimalItemStructure_MetalGate.PrimalItemStructure_MetalGate_C";
    /// A new pass over the world's actors (finding gates and pawns near them) starts this often.
    const SCAN_INTERVAL: Duration = Duration::from_secs(1);
    const ACTORS_PER_TICK: usize = 16_384;
    /// The engram entry and names are re-checked this often (a live settings apply re-hides
    /// engrams from the panel's list, which still names this one).
    const ENGRAM_INTERVAL: Duration = Duration::from_secs(5);

    #[derive(Default)]
    struct Live {
        loaded: bool,
        reg: Registry,
        gate_class: usize,
        cursor: Option<(usize, usize)>,
        scan_started: Option<Instant>,
        /// Being built by the current scan.
        scan_gates: Vec<(usize, u32)>,
        scan_all_gates: Vec<u32>,
        scan_pawns: Vec<usize>,
        /// From the last finished scan.
        gates: Vec<usize>,
        watched: Vec<usize>,
        tracks: HashMap<(usize, usize), Crossing>,
        engram_at: Option<Instant>,
        /// Last engram apply error (empty: fine), so each change is logged once.
        engram_status: String,
        /// The list last sent to clients (`None`: send the next pass).
        sent: Option<Vec<(PawnKey, f32)>>,
    }

    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }

    fn load(dir: &Path) -> Registry {
        match std::fs::read_to_string(dir.join(STATE_FILE)) {
            Ok(s) => Registry::from_json(&s).unwrap_or_else(|| {
                eprintln!("shrinkgate: {STATE_FILE} unreadable; starting over (gates on the map now stay plain)");
                Registry::default()
            }),
            Err(_) => Registry::default(),
        }
    }

    fn save(dir: &Path, reg: &Registry) {
        ark_contracts::kv::atomic_write_logged("shrinkgate", &dir.join(STATE_FILE), &reg.to_json());
    }

    fn alive(a: usize) -> bool {
        let valid = unsafe { is_valid_uobj(a) };
        valid
            && reflect::get_bool(a, "bIsDead") != Some(true)
            && reflect::get_bool(a, "bPendingKillPending") != Some(true)
    }

    /// The pawn's name in the registry, when it is one that can shrink.
    fn key_of(a: usize) -> Option<PawnKey> {
        if reflect::is_a(a, "ShooterCharacter") {
            let id = reflect::get::<u64>(a, "LinkedPlayerDataID")?;
            return (id != 0).then_some(PawnKey::Player(id));
        }
        if reflect::is_a(a, "PrimalDinoCharacter") {
            if reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) < WILD_TEAM_MAX || reflect::get_bool(a, "bIsBaby") == Some(true) {
                return None;
            }
            let (id1, id2) = (reflect::get::<u32>(a, "DinoID1")?, reflect::get::<u32>(a, "DinoID2")?);
            return (id1 != 0 || id2 != 0).then(|| PawnKey::dino(id1, id2));
        }
        None
    }

    fn root(a: usize) -> Option<usize> {
        reflect::get::<usize>(a, "RootComponent").filter(|&r| unsafe { is_valid_uobj(r) })
    }

    /// Riding, carried or otherwise attached: the attachment decides its world scale.
    fn attached(a: usize) -> bool {
        root(a).and_then(|r| reflect::get::<usize>(r, "AttachParent")).is_some_and(|p| p != 0)
    }

    fn scale_of(a: usize) -> Option<f32> {
        let r = root(a)?;
        reflect::get::<[f32; 3]>(r, "RelativeScale3D").map(|s| s[2])
    }

    fn set_scale(a: usize, s: f32) -> bool {
        let v = ReflectValue::Array(vec![ReflectValue::Float(f64::from(s)); 3]);
        match call_ufunc(a, "SetActorScale3D", &[], &[v]) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("shrinkgate: SetActorScale3D on {a:#x}: {e}");
                false
            }
        }
    }

    fn name_of(a: usize) -> String {
        let n = reflect::get_fstring(a, "TamedName").filter(|s| !s.trim().is_empty());
        n.or_else(|| reflect::get_fstring(a, "PlayerName").filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| reflect::class_name(a))
    }

    /// Puts a shrunk pawn's scale back where ARK reset it; forgets pawns that died.
    fn enforce(reg: &mut Registry, a: usize) -> bool {
        let Some(k) = key_of(a) else { return false };
        let Some(target) = reg.target(k) else { return false };
        if unsafe { is_valid_uobj(a) } && reflect::get_bool(a, "bIsDead") == Some(true) {
            reg.shrunk.remove(&k);
            eprintln!("shrinkgate: {} {} died; back to normal size next life", k.wire(), name_of(a));
            return true;
        }
        if !attached(a) && scale_of(a).is_some_and(|s| needs_scale(s, target)) {
            set_scale(a, target);
        }
        false
    }

    fn apply_engram(gm: usize) -> Result<bool, String> {
        let gs = reflect::get::<usize>(gm, "GameState").filter(|&g| unsafe { is_valid_uobj(g) }).ok_or("no game state")?;
        let a = unsafe { set_engram_override(gm, ENGRAM_CLASS, false, DEFAULT_POINTS, DEFAULT_LEVEL) }?;
        let b = unsafe { set_engram_override(gs, ENGRAM_CLASS, false, DEFAULT_POINTS, DEFAULT_LEVEL) }?;
        Ok(a || b)
    }

    /// Server-side names, for the tribe log and anything else the server words itself.
    fn rename_on_server(gate_class: usize) {
        let cdo_of = |cls: usize| ark_server_abi::world::class_cdo(cls);
        let write = |obj: usize, field: &'static str, text: &str| {
            if let Some(off) = reflect::offset(obj, field) {
                if reflect::get_fstring(obj, field).as_deref() != Some(text) {
                    if let Err(e) = unsafe { write_ue_fstring(obj + off, text) } {
                        eprintln!("shrinkgate: rename {field}: {e}");
                    }
                }
            }
        };
        if let Ok(item) = load_class(ITEM_CLASS_PATH) {
            // Class defaults aren't "valid" live objects to `is_valid_uobj`; a canonical pointer is enough.
            let cdo = cdo_of(item);
            if is_canonical_ptr(cdo) {
                write(cdo, "DescriptiveNameBase", DISPLAY_NAME);
                write(cdo, "ItemDescription", DESCRIPTION);
            }
        }
        let cdo = cdo_of(gate_class);
        if is_canonical_ptr(cdo) {
            write(cdo, "DescriptiveName", DISPLAY_NAME);
        }
    }

    fn broadcast(l: &mut Live, capable: &HashSet<Player>) {
        let list = l.reg.wire_list();
        if l.sent.as_ref() == Some(&list) {
            return;
        }
        for &p in capable {
            for m in encode_full(&list) {
                players::send(p, &m);
            }
        }
        l.sent = Some(list);
    }

    /// A client that just said hello: the gate's engram and the shrunk pawns.
    pub fn sync_player(p: Player) {
        LIVE.with(|cell| {
            let l = cell.borrow();
            if !l.loaded {
                return;
            }
            players::send(p, &encode_gate(DEFAULT_LEVEL, DEFAULT_POINTS));
            for m in encode_full(&l.reg.wire_list()) {
                players::send(p, &m);
            }
        });
    }

    fn flip(l: &mut Live, dir: &Path, on: &[Player], pawn: usize, gate_id: u32) {
        let Some(k) = key_of(pawn) else { return };
        let now = if attached(pawn) { None } else { scale_of(pawn) };
        let shrinking = !l.reg.shrunk.contains_key(&k);
        let from = now.or_else(|| l.reg.target(k)).unwrap_or(1.0);
        let to = l.reg.toggle(k, now.unwrap_or(1.0));
        let applied = !attached(pawn) && set_scale(pawn, to);
        eprintln!(
            "shrinkgate: {} {} walked through shrink gate {gate_id}: scale {from:.4} -> {to:.4}{}",
            k.wire(),
            name_of(pawn),
            if applied { "" } else { " (attached: applies when it gets off)" }
        );
        save(dir, &l.reg);
        if let PawnKey::Player(id) = k {
            if let Some(p) = on.iter().find(|p| players::player_data_id(**p) as u64 == id) {
                let text = if shrinking {
                    "Shrink Gate: you're 10x smaller. Walk back through to grow."
                } else {
                    "Shrink Gate: back to normal size."
                };
                crate::skin_wardrobe::send_hud_notice(p.pc, text, 5.0);
            }
        }
    }

    pub fn tick(dir: &Path, gm: usize, on: &[Player], capable: &HashSet<Player>) {
        LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            let now = Instant::now();
            if !l.loaded {
                let Ok(cls) = load_class(GATE_CLASS_PATH) else { return };
                l.reg = load(dir);
                l.gate_class = cls;
                l.loaded = true;
                eprintln!(
                    "shrinkgate: on ({} shrunk pawn(s); {})",
                    l.reg.shrunk.len(),
                    match &l.reg.legacy {
                        Some(g) => format!("{} older metal gate(s) stay plain", g.len()),
                        None => "first run: the gates on the map now stay plain".into(),
                    }
                );
                for &p in capable {
                    players::send(p, &encode_gate(DEFAULT_LEVEL, DEFAULT_POINTS));
                }
            }
            if l.engram_at.is_none_or(|t| now.duration_since(t) >= ENGRAM_INTERVAL) {
                l.engram_at = Some(now);
                let res = apply_engram(gm);
                let status = match &res {
                    Ok(_) => String::new(),
                    Err(e) => e.clone(),
                };
                if res == Ok(true) || status != l.engram_status {
                    match &res {
                        Ok(_) => eprintln!("shrinkgate: Shrink Gate engram shown at level {DEFAULT_LEVEL}, {DEFAULT_POINTS} points"),
                        Err(e) => eprintln!("shrinkgate: engram: {e}"),
                    }
                }
                l.engram_status = status;
                rename_on_server(l.gate_class);
            }

            // Slow scan: shrink gates, the pawns near them, and every shrunk pawn's scale.
            let world = if unsafe { is_valid_uobj(gm) } { unsafe { get_world_from_actor(gm) } } else { game_world() };
            let cursor = match l.cursor {
                Some(c) => Some(c),
                None if l.scan_started.is_some_and(|t| now.duration_since(t) < SCAN_INTERVAL) => None,
                None => {
                    l.scan_started = Some(now);
                    l.scan_gates.clear();
                    l.scan_all_gates.clear();
                    l.scan_pawns.clear();
                    Some((0, 0))
                }
            };
            let mut dirty = false;
            if let Some(cursor) = cursor {
                let gate_class = l.gate_class;
                let Live { reg, scan_gates, scan_all_gates, scan_pawns, .. } = &mut *l;
                let next = for_each_actor_slice(world, cursor, ACTORS_PER_TICK, |a| {
                    if !unsafe { is_valid_uobj(a) } {
                        return;
                    }
                    if reflect::obj_class(a) == gate_class {
                        if reflect::get_bool(a, "bPendingKillPending") == Some(true) {
                            return;
                        }
                        let id = reflect::get::<u32>(a, "StructureID").unwrap_or(0);
                        scan_all_gates.push(id);
                        if reg.is_shrink_gate(id) {
                            scan_gates.push((a, id));
                        }
                    } else if reflect::is_a(a, "PrimalCharacter") {
                        dirty |= enforce(reg, a);
                        if key_of(a).is_some() && alive(a) {
                            scan_pawns.push(a);
                        }
                    }
                });
                l.cursor = next;
                if next.is_none() {
                    if l.reg.legacy.is_none() {
                        let legacy: HashSet<u32> = l.scan_all_gates.iter().copied().collect();
                        eprintln!("shrinkgate: first census: {} metal gate(s) already on the map stay plain", legacy.len());
                        l.reg.legacy = Some(legacy);
                        dirty = true;
                    }
                    l.gates = l.scan_gates.iter().map(|&(a, _)| a).collect();
                    let gate_spots: Vec<[f32; 3]> = l.gates.iter().filter_map(|&g| actor_location_yaw(g).map(|(p, _)| p)).collect();
                    let near = |p: [f32; 3]| {
                        gate_spots.iter().any(|g| {
                            let d = [p[0] - g[0], p[1] - g[1], p[2] - g[2]];
                            d[0] * d[0] + d[1] * d[1] + d[2] * d[2] <= WATCH_RADIUS_UU * WATCH_RADIUS_UU
                        })
                    };
                    let pawns = std::mem::take(&mut l.scan_pawns);
                    l.watched = pawns.into_iter().filter(|&a| actor_location_yaw(a).is_some_and(|(p, _)| near(p))).collect();
                    let (gates, watched) = (l.gates.clone(), l.watched.clone());
                    l.tracks.retain(|(p, g), _| watched.contains(p) && gates.contains(g));
                }
            }

            // Every pass: survivors (and what they ride) plus the pawns near gates walk the gates.
            let mut pawns: Vec<usize> = l.watched.clone();
            for &p in on {
                let (surv, dino) = ark_server_abi::survivor::resolve_survivor(p.pc);
                for a in [surv, dino] {
                    if a != 0 && !pawns.contains(&a) {
                        pawns.push(a);
                    }
                }
            }
            let gates = l.gates.clone();
            for &pawn in &pawns {
                if !alive(pawn) {
                    continue;
                }
                dirty |= enforce(&mut l.reg, pawn);
                let Some((pos, _)) = actor_location_yaw(pawn) else { continue };
                for &g in &gates {
                    if !unsafe { is_valid_uobj(g) } {
                        continue;
                    }
                    let Some((at, yaw)) = actor_location_yaw(g) else { continue };
                    let lp = GateFrame { at, yaw }.local(pos);
                    if lp[1].abs() > WATCH_RADIUS_UU || lp[0].abs() > WATCH_RADIUS_UU {
                        l.tracks.remove(&(pawn, g));
                        continue;
                    }
                    if l.tracks.entry((pawn, g)).or_default().step(lp) {
                        let id = reflect::get::<u32>(g, "StructureID").unwrap_or(0);
                        flip(&mut l, dir, on, pawn, id);
                        dirty = true;
                    }
                }
            }
            if dirty {
                save(dir, &l.reg);
            }
            broadcast(&mut l, capable);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(c: &mut Crossing, xs: &[(f32, f32)]) -> usize {
        xs.iter().filter(|&&(x, y)| c.step([x, y, 0.0])).count()
    }

    #[test]
    fn walking_through_the_opening_flips_once_each_way() {
        let mut c = Crossing::default();
        // Approach from -X, pass through the middle, walk off on +X.
        assert_eq!(walk(&mut c, &[(-400.0, 0.0), (-150.0, 10.0), (-20.0, 10.0), (30.0, 5.0), (200.0, 0.0), (600.0, 0.0)]), 1);
        // And back.
        assert_eq!(walk(&mut c, &[(150.0, 0.0), (-150.0, 0.0), (-500.0, 0.0)]), 1);
    }

    #[test]
    fn a_fast_pawn_skipping_the_doorway_between_samples_still_counts() {
        let mut c = Crossing::default();
        assert_eq!(walk(&mut c, &[(-300.0, 0.0), (300.0, 0.0)]), 1);
    }

    #[test]
    fn rocking_in_the_doorway_or_backing_out_never_flips() {
        let mut c = Crossing::default();
        assert_eq!(walk(&mut c, &[(-300.0, 0.0), (-10.0, 0.0), (10.0, 0.0), (-10.0, 0.0), (40.0, 0.0), (-300.0, 0.0)]), 0);
        // Across the plane and back out the same side: no flip.
        assert_eq!(walk(&mut c, &[(-300.0, 0.0), (60.0, 0.0), (-300.0, 0.0)]), 0);
    }

    #[test]
    fn walking_around_the_frame_does_not_count() {
        let mut c = Crossing::default();
        let wide = GATE_HALF_WIDTH_UU + OPENING_MARGIN_UU + 100.0;
        assert_eq!(walk(&mut c, &[(-300.0, wide), (300.0, wide), (300.0, 0.0)]), 0);
        // Through the opening, then around the frame back to the start side, then through again.
        let mut c = Crossing::default();
        assert_eq!(walk(&mut c, &[(-300.0, 0.0), (300.0, 0.0), (300.0, wide), (-300.0, wide), (-300.0, 0.0), (300.0, 0.0)]), 2);
    }

    #[test]
    fn over_the_top_does_not_count_but_a_tall_dino_through_the_opening_does() {
        let mut c = Crossing::default();
        let high = GATE_HALF_HEIGHT_UU + OPENING_MARGIN_Z_UU + 50.0;
        assert_eq!(c.step([-300.0, 0.0, high]) as u8 + c.step([300.0, 0.0, high]) as u8, 0);
        let mut c = Crossing::default();
        let tall = GATE_HALF_HEIGHT_UU + OPENING_MARGIN_Z_UU - 10.0;
        assert_eq!(c.step([-300.0, 0.0, tall]) as u8 + c.step([300.0, 0.0, tall]) as u8, 1);
    }

    #[test]
    fn gate_frame_measures_through_across_and_up_from_the_opening() {
        // Yaw 0: through = world Y, across = world X from the opening's centre at actor X -180.
        let g = GateFrame { at: [1000.0, 2000.0, 300.0], yaw: 0.0 };
        let l = g.local([820.0, 2150.0, 374.0]);
        assert!(l.iter().zip([150.0, 0.0, 0.0]).all(|(a, b)| (a - b).abs() < 1e-3), "{l:?}");
        // Yaw 90: the gate's local X points along world +Y, its local Y along world -X.
        let g = GateFrame { at: [0.0, 0.0, 0.0], yaw: 90.0 };
        let l = g.local([-100.0, -180.0, 74.0]);
        assert!(l.iter().zip([100.0, 0.0, 0.0]).all(|(a, b)| (a - b).abs() < 1e-3), "{l:?}");
    }

    #[test]
    fn registry_toggles_keeps_own_scale_and_round_trips() {
        let mut r = Registry::default();
        assert!(!r.is_shrink_gate(5), "before the first census nothing is a shrink gate");
        r.legacy = Some([5u32].into_iter().collect());
        assert!(!r.is_shrink_gate(5) && r.is_shrink_gate(6));
        let rex = PawnKey::dino(1, 2);
        assert!((r.toggle(rex, 1.2) - 0.12).abs() < 1e-6);
        assert_eq!(r.target(rex), Some(1.2 * SHRINK_FACTOR));
        assert!((r.toggle(PawnKey::Player(9), f32::NAN) - 0.1).abs() < 1e-6, "a bad scale counts as 1");
        let back = Registry::from_json(&r.to_json()).unwrap();
        assert_eq!(back, r);
        assert_eq!(r.toggle(rex, 0.12), 1.2, "walking back restores its own scale");
        assert_eq!(r.target(rex), None);
        assert_eq!(Registry::from_json("{}").unwrap(), Registry::default());
        assert!(Registry::from_json("nope").is_none());
    }

    #[test]
    fn scale_check_tolerates_float_noise_only() {
        assert!(!needs_scale(0.1, 0.1));
        assert!(!needs_scale(0.1000004, 0.1));
        assert!(needs_scale(1.0, 0.1));
        assert!(needs_scale(f32::NAN, 0.1));
    }
}
