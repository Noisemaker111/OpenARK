//! Capture all three ASE file types at the same simulation boundary. No
//! detached writers: a SaveWorld reply or a newer save cannot overtake one.
mod batch;
#[cfg(test)]
mod tests;
mod tribes;

use super::{BootedServer, GameplayWorld, PhaseStatus, SaveDiffEvent, World};
use crate::net_bridge::LiveDispatchers;
use batch::Batch;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(super) use batch::check_source;

fn stage_siblings(
    batch: &mut Batch,
    gameplay: &GameplayWorld,
    live: Option<&LiveDispatchers>,
    profiles: bool,
) -> Result<(), String> {
    if profiles {
        let mut keys: Vec<_> = gameplay.profiles.keys().collect();
        keys.sort_unstable();
        for sid in keys {
            if sid.is_empty() {
                return Err("empty profile key".into());
            }
            batch.stage(Path::new(&format!("{sid}.arkprofile")), &gameplay.profiles[sid].write())?;
        }
    }
    tribes::stage(batch, gameplay, live)
}

pub(crate) fn write_siblings(dir: &Path, gameplay: &GameplayWorld, profiles: bool) -> Result<usize, String> {
    let mut batch = Batch::new(dir)?;
    stage_siblings(&mut batch, gameplay, None, profiles)?;
    batch.publish()
}

fn flush(world: &mut World, gameplay: &mut GameplayWorld, live: &mut LiveDispatchers) {
    // The standalone live exporter writes minimal tribes immediately. Here
    // the complete tribe containers join the same batch as their profiles.
    live.tribe_save_dir = None;
    // A disconnect can be saved before the next HUD update. Take both
    // halves of a transfer from the same authoritative simulation state.
    for &cid in gameplay.players.keys() {
        super::mirror_player_inventory(live, gameplay, cid);
    }
    for (&cid, player) in &mut gameplay.players {
        crate::live_world_sync::deposit_death_cache(world, live, cid, player);
        // The previous save can have created an item before the dispatcher
        // first saw its stack. Reuse its object instead of replacing it and
        // orphaning the weapon actor on the next inventory delta.
        for (&key, &oid) in &player.item_world_ids {
            if world.objects().is_active(oid)
                && world.objects().outer_of(oid) == Some(player.world_inventory_id)
            {
                live.item_world_ids.entry(key).or_insert(oid);
            }
        }
    }
    // Early Rust saves linked items directly to a Steam ID. Only consider
    // stacks that left a connected player's inventory since the last flush.
    let mut departed = Vec::new();
    for (cid, baseline) in &live.baseline_inventories {
        let Some(player) = gameplay.players.get(cid) else {
            continue;
        };
        let held: std::collections::HashSet<_> = player
            .inventory
            .items
            .iter()
            .chain(&player.inventory.equipped)
            .map(|it| it.id)
            .collect();
        for key in baseline.items.keys().filter(|key| !held.contains(key)) {
            if let Some(&id) = live.item_world_ids.get(key)
                && world
                    .objects()
                    .get_str(id, world.names(), "OpenArkOwnerSteamId")
                    .and_then(|sid| sid.parse::<u64>().ok())
                    == Some(player.steam_id)
            {
                departed.push(id);
            }
        }
    }
    crate::live_world_sync::flush_live_mutations_to_world(world, live);
    for id in departed {
        // Keep the new OwnerInventory link. The stale Steam ID would let
        // survivor cleanup destroy the stack in its destination container.
        if world
            .objects()
            .outer_of(id)
            .is_some_and(|inv| live.container_inventories.contains_key(&inv))
            && world
                .objects()
                .get_obj_ref(id, world.names(), "OwnerInventory")
                .is_some()
        {
            world.set_prop_str(id, "OpenArkOwnerSteamId", "");
        }
    }
    for (&cid, player) in &mut gameplay.players {
        if live.inventory_world_ids.get(&cid) != Some(&player.world_inventory_id) {
            continue;
        }
        // The dispatcher may just have transferred or spawned a stack. Let
        // persist_all_players retain its real object, including ItemNetID and
        // OwnerInventory, instead of destroying it and making a second copy.
        for item in player.inventory.items.iter().chain(&player.inventory.equipped) {
            if let Some(&id) = live.item_world_ids.get(&item.id)
                && world.objects().outer_of(id) == Some(player.world_inventory_id)
            {
                player.item_world_ids.insert(item.id, id);
            }
        }
    }
}

impl BootedServer {
    pub(super) fn capture_save(&mut self, disconnect: Option<u32>) {
        if let Some(net) = &mut self.network {
            flush(&mut self.world, &mut self.gameplay, &mut net.live);
        }
        if let Some(cid) = disconnect {
            self.gameplay.despawn_player_for_connection(&mut self.world, cid);
            if let Some(net) = &mut self.network {
                net.live.inventories.remove(&cid);
                net.live.inventory_world_ids.remove(&cid);
                net.live.baseline_inventories.remove(&cid);
            }
        }
        self.gameplay
            .persist_all_players(&mut self.world, &self.launch.map_name);
        self.gameplay.persist_day_cycle(&mut self.world);
    }

    fn publish_save(&self, out: &Path, bytes: &[u8]) -> Result<(), String> {
        let name = out
            .file_name()
            .ok_or_else(|| format!("invalid save path {}", out.display()))?;
        let dir = out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut batch = Batch::new(dir)?;
        stage_siblings(&mut batch, &self.gameplay, self.network.as_ref().map(|n| &n.live), true)?;
        batch.stage(Path::new(name), bytes)?;
        batch.publish()?;
        Ok(())
    }

    pub(super) fn save_progress(&mut self, disconnect: Option<u32>) -> Result<(), String> {
        self.capture_save(disconnect);
        let Some(out) = &self.launch.save_out else {
            // A load-only clone must never write siblings into its input directory.
            return if disconnect.is_some() {
                Ok(())
            } else {
                Err("no --save-out configured".into())
            };
        };
        let result = self.publish_save(out, &self.export_stock_compatible_save_bytes());
        self.gameplay.save_requested = result.is_err();
        if let Err(e) = &result {
            eprintln!("SaveWorld failed, retry pending: {e}");
        }
        result
    }

    pub(super) fn shutdown_save(&mut self) -> Result<(Option<usize>, Option<bool>), String> {
        let Some(out) = self.launch.save_out.clone() else {
            return Ok((None, None));
        };
        let start = Instant::now();
        self.capture_save(None);
        let bytes = self.export_stock_compatible_save_bytes();
        let verify = Instant::now();
        let parsed = ark_save::read(&bytes).map_err(|e| format!("re-parse {}: {e}", out.display()))?;
        let objects = parsed.objects.len();
        let rewritten = ark_save::write(&parsed);
        drop(parsed);
        let diff = if bytes == rewritten {
            SaveDiffEvent {
                save_path: out.display().to_string(),
                bytes_checked: bytes.len() as u64,
                byte_identical: true,
                objects_checked: objects as u64,
                diff_count: 0,
                first_diff_offset: None,
                duration_ms: verify.elapsed().as_secs_f64() * 1_000.,
                detail: None,
            }
        } else {
            SaveDiffEvent::from_save_bytes(out.display().to_string(), &bytes, &rewritten)?
        };
        let identical = diff.byte_identical && diff.diff_count == 0;
        self.diag.record_save_diff(diff);
        if !identical {
            return Err(format!("round-trip mismatch before replacing {}", out.display()));
        }
        self.publish_save(&out, &bytes)?;
        self.diag.record_phase(
            "save_export",
            PhaseStatus::Ok,
            start.elapsed().as_secs_f64() * 1_000.,
            Some(format!(
                "path={} bytes={} objs={objects} reparse_byte_identical={identical}",
                out.display(),
                bytes.len()
            )),
            Some(self.world.memory_breakdown().total_mib()),
            Some(self.world.objects().len() as u64),
        );
        Ok((Some(bytes.len()), Some(identical)))
    }
}

// The loopback smoke client explicitly tests SaveWorld even on a blank
// invocation. Give it a real disposable destination when none was requested.
pub(super) struct SmokeOutput(PathBuf);
impl SmokeOutput {
    pub(super) fn configure(launch: &mut super::LaunchConfig) -> Result<Option<Self>, String> {
        if !launch.smoke_client || launch.save_out.is_some() {
            return Ok(None);
        }
        let dir = std::env::temp_dir().join(format!("ark-smoke-{}-{}", std::process::id(), super::now_unix_ms()));
        std::fs::create_dir(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        launch.save_out = Some(dir.join("smoke.ark"));
        Ok(Some(Self(dir)))
    }
}
impl Drop for SmokeOutput {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            eprintln!("smoke save cleanup {}: {e}", self.0.display());
        }
    }
}
