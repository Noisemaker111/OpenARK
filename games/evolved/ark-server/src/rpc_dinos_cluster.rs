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
    Rejected { reason: String },
}

#[derive(Clone, Debug, Default)]
pub struct DinoClusterRpcDispatcher {
    pub dinos: Vec<DinoRecord>,
    pub pods: HashMap<u64, Cryopod>,
    pub cryo_sickness_until: HashMap<u64, f64>,
    pub cluster: ClusterTransferService,
    pub arena: BossArena,
    pub imprint_params: ImprintParams,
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
        Self { dinos: Vec::new(), pods: HashMap::new(), cryo_sickness_until: HashMap::new(), cluster, arena: BossArena::default(), imprint_params: ImprintParams::default() }
    }
    pub fn add_dino(&mut self, d: DinoRecord) { self.dinos.push(d); }
    pub fn add_pod(&mut self, p: Cryopod) { self.pods.insert(p.id, p); }
    pub fn dino(&self, id: u64) -> Option<&DinoRecord> { self.dinos.iter().find(|d| d.id == id) }
    pub fn dino_mut(&mut self, id: u64) -> Option<&mut DinoRecord> { self.dinos.iter_mut().find(|d| d.id == id) }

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
