//! Typed server RPC handlers for dino/whistle/breeding/cryopod/boss/cluster
//! (Stage 88.45, Track 5).
//!
//! Mirrors the stock `AShooterPlayerController` / `APrimalDinoCharacter`
//! `Server*` -> `Client*` surface verified in the decompile index:
//! `ServerUploadDino`, `ServerDownloadDino`/`ServerRequestDownloadDino`,
//! `ServerLoadUploadedDinos`, `ServerUploadCurrentCharacterAndItems`,
//! `ServerRequestDownloadPlayerCharacter`, `ServerDownloadTransferredPlayer`,
//! `ClientSetArkTributeLimits`, `ClientUploadedDinosLoaded`,
//! `ClientDownloadDinoRequestFinished`, plus whistle (`OnWhistlePress` /
//! `StartWhistleSelection` / `EndWhistleSelection`) and imprint
//! (`ImprintOnPlayerTarget`) flows. All state lives in
//! [`ark_gameplay::dinos_breeding_cluster`]; this module only translates RPCs
//! into typed client events (no wire encoding).

use ark_gameplay::dinos_breeding_cluster::*;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum DinoClusterRequest {
    Whistle { commander: u64, tribe_id: u64, group: Option<u8>, whistle: Whistle, single_target: Option<u64> },
    SetOrderGroup { dino_id: u64, group: u8 },
    Rename { dino_id: u64, name: String },
    Claim { dino_id: u64, player_id: u64, tribe_id: u64 },
    Unclaim { dino_id: u64 },
    Neuter { dino_id: u64, neutered: bool },
    ToggleMating { dino_id: u64, enabled: bool },
    Imprint { dino_id: u64, player_id: u64, care: ImprintCare, now: f64 },
    CryopodCapture { dino_id: u64, pod_id: u64, now: f64 },
    /// `release_location`/`release_rotation`: explicit thrown impact point.
    /// Legacy call shape without coords is `None`/`None`; the dispatcher /
    /// `live_world_sync` resolves a grounded 250 cm player-forward fallback
    /// (never `[0, 0, 0]`). Use [`DinoClusterRequest::cryopod_release_at`] to
    /// build the explicit form directly.
    CryopodRelease { pod_id: u64, player_id: u64, now: f64, release_location: Option<[f32; 3]>, release_rotation: Option<[f32; 3]> },
    BossTeleport { now: f64 },
    UploadSurvivor { player_id: u64, profile: Vec<u8>, now: f64 },
    UploadDino { key: String, dino_id: u64, now: f64 },
    UploadItem { player_id: u64, item: ItemUpload },
    DownloadSurvivor { player_id: u64, now: f64 },
    DownloadDino { key: String, now: f64 },
    DownloadItems { player_id: u64, now: f64 },
    DownloadTransferredPlayer { player_id: u64, now: f64 },
    LoadUploadedDinos,
    LoadUploadedCharacters,
    SetArkTributeLimits { no_tribute_downloads: bool, allow_element_transfer: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum DinoClusterClientEvent {
    Whistled { dino_id: u64, kind: &'static str },
    OrderGroupSet { dino_id: u64, group: u8 },
    Renamed { dino_id: u64, name: String },
    Claimed { dino_id: u64, player_id: u64, tribe_id: u64 },
    Unclaimed { dino_id: u64 },
    Neutered { dino_id: u64, neutered: bool },
    MatingToggled { dino_id: u64, enabled: bool },
    Imprinted { dino_id: u64, quality: f32 },
    CryopodCaptured { pod_id: u64, dropped_saddle: String },
    CryopodReleased { pod_id: u64, dino_id: u64, spawned_unconscious: bool, release_location: [f32; 3], release_rotation: [f32; 3] },
    BossTeleportStarted { at: f64 },
    UploadedSurvivor { player_id: u64 },
    UploadedDino { key: String },
    UploadedItem { player_id: u64, item_class: String },
    DownloadedSurvivor { player_id: u64, bytes: usize },
    DownloadedDino { key: String, dino_id: u64 },
    DownloadedItems { player_id: u64, count: usize },
    TransferredPlayerDownloaded { player_id: u64 },
    UploadedDinosListing { keys: Vec<String> },
    UploadedCharactersListing { player_ids: Vec<u64> },
    ArkTributeLimits { no_tribute_downloads: bool, allow_element_transfer: bool },
    /// Stage 150-B: mating completed this tick and laid a fertilized egg.
    EggLaid { species: String },
    /// Stage 150-B: an egg finished incubating and hatched into `dino_id`.
    EggHatched { dino_id: u64, species: String },
    /// Stage 150-B: live-bearing mating completed; gestation started.
    GestationStarted { species: String, duration_secs: f32 },
    /// Stage 150-B: gestation completed and a baby was born.
    BabyBorn { dino_id: u64, species: String },
    /// Stage 150-B: a baby reached adulthood (`BabyAge >= 1.0`).
    BabyGrown { dino_id: u64 },
    Rejected { reason: String },
}

/// Incubation period all eggs tick against in [`DinoClusterRpcDispatcher::tick_breeding`].
pub const EGG_INCUBATION_SECS: f32 = 3_600.0;
/// Gestation period for live-bearing species in `tick_breeding`.
pub const GESTATION_SECS: f32 = 3_600.0;
/// Default incubator temperature (inside every stock egg's comfort band).
pub const DEFAULT_INCUBATION_TEMP_C: f32 = 25.0;

fn is_live_bearing(species_lower: &str) -> bool {
    // Live-born mammals ride the gestation path; everything else lays eggs.
    ["equus", "ovis", "megaloceros", "direbear", "dinopithecus", "thylacoleo"]
        .iter()
        .any(|m| species_lower.contains(m))
}

#[derive(Clone, Debug, Default)]
pub struct DinoClusterRpcDispatcher {
    pub dinos: Vec<DinoRecord>,
    pub pods: HashMap<u64, Cryopod>,
    pub cryo_sickness_until: HashMap<u64, f64>,
    pub cluster: ClusterTransferService,
    pub arena: BossArena,
    pub imprint_params: ImprintParams,
    /// Stage 150-B: fertilized eggs laid by mating, ticked every breeding step.
    pub eggs: Vec<FertilizedEgg>,
    /// Stage 150-B: in-progress gestations `(female_id, male_id, gestation)`.
    pub gestations: Vec<(u64, u64, Gestation)>,
    /// Seconds accumulated toward the next 1 Hz breeding step.
    pub breeding_accum_secs: f32,
    /// Incubator temperature for egg ticks; `<= 0` means the default band.
    pub incubation_temp_c: f32,
}

fn reject(reason: DinoClusterError) -> Vec<DinoClusterClientEvent> {
    vec![DinoClusterClientEvent::Rejected { reason: format!("{reason:?}") }]
}

impl DinoClusterRequest {
    /// Explicit-impact cryopod release (Stage 88.48): `Some` coords are the
    /// thrown impact point; the legacy [`Self::CryopodRelease`] with `None`s
    /// needs a fallback resolved by the caller before dispatch.
    pub const fn cryopod_release_at(pod_id: u64, player_id: u64, now: f64, release_location: [f32; 3], release_rotation: [f32; 3]) -> Self {
        Self::CryopodRelease { pod_id, player_id, now, release_location: Some(release_location), release_rotation: Some(release_rotation) }
    }
}

impl DinoClusterRpcDispatcher {
    pub fn new(cluster: ClusterTransferService) -> Self {
        Self { dinos: Vec::new(), pods: HashMap::new(), cryo_sickness_until: HashMap::new(), cluster, arena: BossArena::default(), imprint_params: ImprintParams::default(), eggs: Vec::new(), gestations: Vec::new(), breeding_accum_secs: 0.0, incubation_temp_c: DEFAULT_INCUBATION_TEMP_C }
    }
    pub fn add_dino(&mut self, d: DinoRecord) { self.dinos.push(d); }
    pub fn add_pod(&mut self, p: Cryopod) { self.pods.insert(p.id, p); }
    pub fn dino(&self, id: u64) -> Option<&DinoRecord> { self.dinos.iter().find(|d| d.id == id) }
    pub fn dino_mut(&mut self, id: u64) -> Option<&mut DinoRecord> { self.dinos.iter_mut().find(|d| d.id == id) }

    fn next_baby_id(&self) -> u64 {
        self.dinos.iter().map(|d| d.id).max().unwrap_or(0).saturating_add(1).max(1)
    }

    /// Stage 150-B: one 1 Hz breeding step — mating progress for enabled pairs,
    /// egg incubation/gestation, baby maturation, cryopod charge decay, and
    /// cryo-sickness expiry. Accumulates `dt` internally and returns early
    /// (no events) until a full second has accumulated.
    pub fn tick_breeding(&mut self, dt: f32, now: f64) -> Vec<DinoClusterClientEvent> {
        if dt <= 0.0 {
            return Vec::new();
        }
        self.breeding_accum_secs += dt;
        if self.breeding_accum_secs < 1.0 {
            return Vec::new();
        }
        let step = self.breeding_accum_secs;
        self.breeding_accum_secs = 0.0;
        let mut events = Vec::new();
        let mut rng = ark_gameplay::DeterministicRng::new(now.to_bits() ^ (self.dinos.len() as u64).wrapping_mul(0x9E37_79B9));
        let cfg = MatingConfig::default();

        // --- Mating: enabled females advance with an enabled same-species male.
        let female_idxs: Vec<usize> = self
            .dinos
            .iter()
            .enumerate()
            .filter(|(_, d)| d.sex == Sex::Female && d.enable_mating && !d.neutered && !d.is_baby && d.tamed)
            .map(|(i, _)| i)
            .collect();
        for fi in female_idxs {
            let species = self.dinos[fi].species.clone();
            let male_idx = self.dinos.iter().position(|d| {
                d.sex == Sex::Male && d.species == species && d.enable_mating && !d.neutered && !d.is_baby && d.tamed
            });
            let Some(mi) = male_idx else { continue };
            if mi == fi {
                continue;
            }
            let (f_id, m_id) = (self.dinos[fi].id, self.dinos[mi].id);
            let oviparous = !is_live_bearing(&species.to_ascii_lowercase());
            let (a, b) = if fi < mi {
                let (l, r) = self.dinos.split_at_mut(mi);
                (&mut l[fi], &r[0])
            } else {
                let (l, r) = self.dinos.split_at_mut(fi);
                (&mut r[0], &l[mi])
            };
            let (female, male_ref) = (a, b);
            let male: &DinoRecord = male_ref;
            match tick_mating(female, male, step, now, &cfg, oviparous, GESTATION_SECS, &mut rng) {
                Ok(MatingOutcome::EggReady(egg)) => {
                    events.push(DinoClusterClientEvent::EggLaid { species: egg.species.clone() });
                    self.eggs.push(egg);
                }
                Ok(MatingOutcome::GestationStarted { duration_secs }) => {
                    events.push(DinoClusterClientEvent::GestationStarted { species, duration_secs });
                    self.gestations.push((f_id, m_id, Gestation::new(duration_secs)));
                }
                Ok(MatingOutcome::InProgress { .. }) | Err(_) => {}
            }
        }

        // --- Incubation: in-band eggs progress; out-of-band eggs decay/spoil.
        let temp = if self.incubation_temp_c > 0.0 { self.incubation_temp_c } else { DEFAULT_INCUBATION_TEMP_C };
        let mut i = 0;
        while i < self.eggs.len() {
            let hatched = self.eggs[i].tick_incubation(step, temp, EGG_INCUBATION_SECS, 1.0, 0.01);
            if self.eggs[i].spoiled {
                self.eggs.remove(i);
                continue;
            }
            if hatched {
                let egg = self.eggs.remove(i);
                let baby_id = self.next_baby_id();
                let mut baby = egg.hatch(baby_id, &mut rng);
                // Hatch at the mother's transform when she is still tracked.
                if let Some(mother) = self.dinos.iter().find(|d| d.species == egg.species && d.sex == Sex::Female && d.owner_player_id == egg.owner_player_id) {
                    baby.location = mother.location;
                    baby.rotation = mother.rotation;
                }
                events.push(DinoClusterClientEvent::EggHatched { dino_id: baby_id, species: baby.species.clone() });
                self.dinos.push(baby);
                continue;
            }
            i += 1;
        }

        // --- Gestation → BabyBorn.
        let mut g = 0;
        while g < self.gestations.len() {
            let (f_id, m_id, gest) = &mut self.gestations[g];
            if gest.tick(step, 1.0) {
                let (fid, mid) = (*f_id, *m_id);
                self.gestations.remove(g);
                if let (Some(mother), Some(father)) = (self.dino(fid).cloned(), self.dino(mid).cloned()) {
                    let baby_id = self.next_baby_id();
                    let mut baby = DinoRecord::baby(baby_id, mother.species.clone(), Sex::Female, &mother, &father, &mut rng);
                    baby.location = mother.location;
                    baby.rotation = mother.rotation;
                    events.push(DinoClusterClientEvent::BabyBorn { dino_id: baby_id, species: baby.species.clone() });
                    self.dinos.push(baby);
                }
                continue;
            }
            g += 1;
        }

        // --- Baby maturation.
        let mature_secs = self.imprint_params.total_maturation_time.max(1.0);
        for dino in &mut self.dinos {
            if dino.is_baby && tick_baby_age(dino, step, mature_secs, 1.0) {
                events.push(DinoClusterClientEvent::BabyGrown { dino_id: dino.id });
            }
        }

        // --- Cryopods: charge decays outside a cryofridge.
        for pod in self.pods.values_mut() {
            pod.tick_charge(f64::from(step), false);
        }

        // --- Cryo sickness lapses.
        self.cryo_sickness_until.retain(|_, until| *until > now);

        events
    }

    pub fn handle(&mut self, req: DinoClusterRequest) -> Vec<DinoClusterClientEvent> {
        match req {
            DinoClusterRequest::Whistle { commander, tribe_id, group, whistle, single_target } => {
                let kind = whistle.kind_name();
                let hit = apply_whistle_to_group(&mut self.dinos, commander, tribe_id, group, whistle, single_target);
                if hit.is_empty() { return reject(DinoClusterError::NotOwned); }
                hit.into_iter().map(|dino_id| DinoClusterClientEvent::Whistled { dino_id, kind }).collect()
            }
            DinoClusterRequest::SetOrderGroup { dino_id, group } => match self.dino_mut(dino_id) {
                Some(d) => match d.set_ordering_group(group) {
                    Ok(()) => vec![DinoClusterClientEvent::OrderGroupSet { dino_id, group }],
                    Err(e) => reject(e),
                },
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Rename { dino_id, name } => match self.dino_mut(dino_id) {
                Some(d) => match d.rename(name.clone()) {
                    Ok(()) => vec![DinoClusterClientEvent::Renamed { dino_id, name }],
                    Err(e) => reject(e),
                },
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Claim { dino_id, player_id, tribe_id } => match self.dino_mut(dino_id) {
                Some(d) => { d.claim(player_id, tribe_id); vec![DinoClusterClientEvent::Claimed { dino_id, player_id, tribe_id }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Unclaim { dino_id } => match self.dino_mut(dino_id) {
                Some(d) => { d.unclaim(); vec![DinoClusterClientEvent::Unclaimed { dino_id }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Neuter { dino_id, neutered } => match self.dino_mut(dino_id) {
                Some(d) => { d.set_neutered(neutered); vec![DinoClusterClientEvent::Neutered { dino_id, neutered }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::ToggleMating { dino_id, enabled } => match self.dino_mut(dino_id) {
                Some(d) => { d.apply_whistle(Whistle::EnableMating(enabled), d.owner_player_id); vec![DinoClusterClientEvent::MatingToggled { dino_id, enabled: d.enable_mating }] }
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::Imprint { dino_id, player_id, care, now } => {
                let params = self.imprint_params;
                match self.dino_mut(dino_id) {
                    Some(d) => match apply_imprint_care(d, player_id, care, now, &params) {
                        Ok(q) => vec![DinoClusterClientEvent::Imprinted { dino_id, quality: q }],
                        Err(e) => reject(e),
                    },
                    None => reject(DinoClusterError::NotOwned),
                }
            }
            DinoClusterRequest::CryopodCapture { dino_id, pod_id, now } => {
                let idx = match self.dinos.iter().position(|d| d.id == dino_id) { Some(i) => i, None => return reject(DinoClusterError::NotOwned) };
                let pod = self.pods.entry(pod_id).or_insert_with(|| Cryopod::new(pod_id, 0));
                match capture_dino(&mut self.dinos[idx], pod, now) {
                    Ok(saddle) => vec![DinoClusterClientEvent::CryopodCaptured { pod_id, dropped_saddle: saddle }],
                    Err(e) => reject(e),
                }
            }
            DinoClusterRequest::CryopodRelease { pod_id, player_id, now, release_location, release_rotation } => {
                let until = self.cryo_sickness_until.get(&player_id).copied().unwrap_or(0.0);
                let pod = match self.pods.get_mut(&pod_id) { Some(p) => p, None => return reject(DinoClusterError::PodExpired) };
                // Missing wire coords (legacy path with no fallback resolved
                // upstream): fall back to the snapshot's captured transform
                // so the dino never respawns at `[0, 0, 0]` (Stage 88.48).
                let snap_loc = pod.snapshot.as_ref().map(|s| s.dino.location).unwrap_or([0.0; 3]);
                let snap_rot = pod.snapshot.as_ref().map(|s| s.dino.rotation).unwrap_or([0.0; 3]);
                let loc = release_location.unwrap_or(snap_loc);
                let rot = release_rotation.unwrap_or(snap_rot);
                match release_cryopod_at(pod, until, now, loc, rot) {
                    Ok(rel) => {
                        self.cryo_sickness_until.insert(player_id, rel.player_cryo_sickness_until);
                        let dino_id = rel.dino.id;
                        self.dinos.push(rel.dino);
                        vec![DinoClusterClientEvent::CryopodReleased { pod_id, dino_id, spawned_unconscious: rel.spawned_unconscious, release_location: loc, release_rotation: rot }]
                    }
                    Err(e) => reject(e),
                }
            }
            DinoClusterRequest::BossTeleport { now } => {
                self.arena.start_teleport_countdown(now);
                vec![DinoClusterClientEvent::BossTeleportStarted { at: now + BOSS_TELEPORT_COUNTDOWN_SECS }]
            }
            DinoClusterRequest::UploadSurvivor { player_id, profile, now } => {
                self.cluster.upload_survivor(player_id, profile, now);
                vec![DinoClusterClientEvent::UploadedSurvivor { player_id }]
            }
            DinoClusterRequest::UploadDino { key, dino_id, now } => match self.dino(dino_id).cloned() {
                Some(d) => match self.cluster.upload_dino(&key, d, now) {
                    Ok(()) => vec![DinoClusterClientEvent::UploadedDino { key }],
                    Err(e) => reject(e),
                },
                None => reject(DinoClusterError::NotOwned),
            },
            DinoClusterRequest::UploadItem { player_id, item } => {
                let class = item.item_class.clone();
                match self.cluster.upload_item(player_id, item) {
                    Ok(()) => vec![DinoClusterClientEvent::UploadedItem { player_id, item_class: class }],
                    Err(e) => reject(e),
                }
            }
            DinoClusterRequest::DownloadSurvivor { player_id, now } => match self.cluster.download_survivor(player_id, now) {
                Ok(u) => vec![DinoClusterClientEvent::DownloadedSurvivor { player_id, bytes: u.profile_bytes.len() }],
                Err(e) => reject(e),
            },
            DinoClusterRequest::DownloadDino { key, now } => match self.cluster.download_dino(&key, now) {
                Ok(d) => { let dino_id = d.id; self.dinos.push(d); vec![DinoClusterClientEvent::DownloadedDino { key, dino_id }] }
                Err(e) => reject(e),
            },
            DinoClusterRequest::DownloadItems { player_id, now } => match self.cluster.download_items(player_id, now) {
                Ok(items) => vec![DinoClusterClientEvent::DownloadedItems { player_id, count: items.len() }],
                Err(e) => reject(e),
            },
            DinoClusterRequest::DownloadTransferredPlayer { player_id, now } => match self.cluster.download_survivor(player_id, now) {
                Ok(_) => vec![DinoClusterClientEvent::TransferredPlayerDownloaded { player_id }],
                Err(e) => reject(e),
            },
            DinoClusterRequest::LoadUploadedDinos => {
                let mut keys: Vec<String> = self.cluster.store.dinos.keys().cloned().collect();
                keys.sort();
                vec![DinoClusterClientEvent::UploadedDinosListing { keys }]
            }
            DinoClusterRequest::LoadUploadedCharacters => {
                let mut ids: Vec<u64> = self.cluster.store.survivors.keys().copied().collect();
                ids.sort_unstable();
                vec![DinoClusterClientEvent::UploadedCharactersListing { player_ids: ids }]
            }
            DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads, allow_element_transfer } => {
                self.cluster.config.no_tribute_downloads = no_tribute_downloads;
                self.cluster.config.allow_element_transfer = allow_element_transfer;
                vec![DinoClusterClientEvent::ArkTributeLimits { no_tribute_downloads, allow_element_transfer }]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rex(id: u64) -> DinoRecord {
        let mut d = DinoRecord::new(id, "Rex", Sex::Female);
        d.tamed = true; d.owner_player_id = 7; d.tribe_id = 3; d
    }

    #[test]
    fn whistle_rpc_applies_to_group_only() {
        let mut svc = DinoClusterRpcDispatcher::default();
        let mut d1 = rex(1); d1.ordering_group = 1; svc.add_dino(d1); svc.add_dino(rex(2));
        svc.dino_mut(2).unwrap().ordering_group = 2;
        let ev = svc.handle(DinoClusterRequest::Whistle { commander: 7, tribe_id: 3, group: Some(1), whistle: Whistle::FollowAll, single_target: None });
        assert_eq!(ev, vec![DinoClusterClientEvent::Whistled { dino_id: 1, kind: "FollowAll" }]);
        assert!(svc.dino(1).unwrap().following);
        assert!(!svc.dino(2).unwrap().following);
    }

    #[test]
    fn cryopod_rpc_round_trip_and_sickness() {
        let mut svc = DinoClusterRpcDispatcher::default();
        let mut d = rex(1); d.saddle_item = Some("Saddle_Rex".into());
        svc.add_dino(d);
        svc.add_pod(Cryopod::new(9, 7));
        let ev = svc.handle(DinoClusterRequest::CryopodCapture { dino_id: 1, pod_id: 9, now: 0.0 });
        assert_eq!(ev, vec![DinoClusterClientEvent::CryopodCaptured { pod_id: 9, dropped_saddle: "Saddle_Rex".to_string() }]);
        let ev = svc.handle(DinoClusterRequest::cryopod_release_at(9, 7, 10.0, [150.0, 250.0, -50.0], [0.0, 90.0, 0.0]));
        assert_eq!(ev, vec![DinoClusterClientEvent::CryopodReleased { pod_id: 9, dino_id: 1, spawned_unconscious: false, release_location: [150.0, 250.0, -50.0], release_rotation: [0.0, 90.0, 0.0] }]);
        // `dino()` returns the first (captured) record; the released copy with
        // the exact transform is the last matching entry.
        assert_eq!(svc.dinos.iter().filter(|d| d.id == 1).map(|d| d.location).next_back(), Some([150.0, 250.0, -50.0]));
        // Non-finite impact coords are rejected before the pod is consumed.
        svc.add_pod(Cryopod::new(10, 7));
        let mut d2 = rex(2); d2.location = [10.0, 20.0, 30.0]; svc.add_dino(d2);
        let _ = svc.handle(DinoClusterRequest::CryopodCapture { dino_id: 2, pod_id: 10, now: 0.0 });
        let ev = svc.handle(DinoClusterRequest::cryopod_release_at(10, 7, 20.0, [f32::NAN, 0.0, 0.0], [0.0; 3]));
        assert!(matches!(ev[0], DinoClusterClientEvent::Rejected { .. }), "NaN release rejected: {ev:?}");
        assert!(svc.pods[&10].snapshot.is_some(), "pod not consumed on non-finite reject");
        assert!(approx_svc(svc.cryo_sickness_until[&7], 310.0));
    }
    fn approx_svc(a: f64, b: f64) -> bool { (a - b).abs() < 1e-9 }

    #[test]
    fn cluster_rpc_upload_download_and_limits() {
        let mut svc = DinoClusterRpcDispatcher::default();
        svc.add_dino(rex(1));
        assert!(matches!(svc.handle(DinoClusterRequest::UploadDino { key: "k".into(), dino_id: 1, now: 0.0 })[0], DinoClusterClientEvent::UploadedDino { .. }));
        let ev = svc.handle(DinoClusterRequest::LoadUploadedDinos);
        assert_eq!(ev, vec![DinoClusterClientEvent::UploadedDinosListing { keys: vec!["k".to_string()] }]);
        // Limits gate downloads.
        svc.handle(DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads: true, allow_element_transfer: false });
        let ev = svc.handle(DinoClusterRequest::DownloadDino { key: "k".into(), now: 1.0 });
        assert!(matches!(ev[0], DinoClusterClientEvent::Rejected { .. }));
        svc.handle(DinoClusterRequest::SetArkTributeLimits { no_tribute_downloads: false, allow_element_transfer: true });
        let ev = svc.handle(DinoClusterRequest::DownloadDino { key: "k".into(), now: 1.0 });
        assert_eq!(ev, vec![DinoClusterClientEvent::DownloadedDino { key: "k".to_string(), dino_id: 1 }]);
    }

    #[test]
    fn tick_breeding_hatches_ages_and_drains_cryopod() {
        let mut svc = DinoClusterRpcDispatcher::new(ClusterTransferService::default());
        // Near-hatch egg incubates to a baby on the 1 Hz breeding step.
        svc.eggs.push(FertilizedEgg {
            species: "Rex_C".into(),
            sex: Sex::Female,
            incubation_progress: 0.9999,
            health: 1.0,
            temp_min: 20.0,
            temp_max: 30.0,
            mother_wild_points: [0; 12],
            father_wild_points: [0; 12],
            mother_colors: [0; 6],
            father_colors: [0; 6],
            owner_player_id: 7,
            tribe_id: 3,
            spoiled: false,
        });
        // Baby matures; cryopod charge drains outside a cryofridge.
        let mut baby = rex(9);
        baby.is_baby = true;
        baby.baby_age = 0.999;
        baby.sex = Sex::Male;
        svc.add_dino(baby);
        svc.imprint_params.total_maturation_time = 10.0;
        svc.add_pod(Cryopod::new(5, 7));
        let charge0 = svc.pods[&5].charge_remaining_secs;
        let ev = svc.tick_breeding(1.0, 10.0);
        assert!(ev.iter().any(|e| matches!(e, DinoClusterClientEvent::EggHatched { species, .. } if species == "Rex_C")), "{ev:?}");
        assert!(svc.dinos.iter().any(|d| d.species == "Rex_C" && d.is_baby), "hatched rex baby tracked");
        assert!(ev.iter().any(|e| matches!(e, DinoClusterClientEvent::BabyGrown { dino_id: 9 })), "baby reached adulthood: {ev:?}");
        assert!(!svc.dino(9).unwrap().is_baby);
        assert!(svc.pods[&5].charge_remaining_secs < charge0, "cryopod charge decayed");
        // Sub-second ticks accumulate instead of stepping every call.
        let ev = svc.tick_breeding(0.25, 11.0);
        assert!(ev.is_empty(), "no breeding step below 1 Hz: {ev:?}");
    }

    #[test]
    fn boss_and_imprint_rpc() {
        let mut svc = DinoClusterRpcDispatcher::default();
        let mut baby = rex(5); baby.is_baby = true; baby.baby_age = 0.1; baby.imprint_player_id = 7;
        svc.add_dino(baby);
        svc.imprint_params = ImprintParams { total_maturation_time: 28_800.0, max_cuddle_interval: 28_800.0, ..Default::default() };
        let ev = svc.handle(DinoClusterRequest::Imprint { dino_id: 5, player_id: 7, care: ImprintCare::Cuddle, now: 0.0 });
        assert!(matches!(ev[0], DinoClusterClientEvent::Imprinted { quality, .. } if (quality - 0.5).abs() < 1e-6));
        let ev = svc.handle(DinoClusterRequest::BossTeleport { now: 100.0 });
        assert_eq!(ev, vec![DinoClusterClientEvent::BossTeleportStarted { at: 130.0 }]);
    }
}
