use crate::{BootedServer, LaunchConfig, diag::DiagRecorder, gameplay_world::GameplayWorld};
use ark_server_net::netguid::NetworkGuid;
use ark_world::World;
use std::{
    fs,
    path::{Path, PathBuf},
};

const SID: u64 = 700777;
const MAP: &str = "TheIsland.ark";

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/persistence");
        fs::create_dir_all(&base).unwrap();
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = base.join(format!(
            "{}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

// Exercise runtime entry points without booting a server, binding sockets or loading player settings.
fn offline(dir: &Path) -> BootedServer {
    let path = dir.join(MAP);
    let mut gameplay = GameplayWorld::new(Default::default());
    let world = if path.is_file() {
        gameplay.load_profiles_and_tribes(dir);
        World::load_save_bytes(&fs::read(&path).unwrap()).unwrap().0
    } else {
        World::new()
    };
    BootedServer {
        launch: LaunchConfig {
            save_out: Some(path),
            ..Default::default()
        },
        mod_runtime: Default::default(),
        engram_index: Default::default(),
        world,
        gameplay,
        physics: Default::default(),
        network: None,
        diag: DiagRecorder::new("TheIsland", "test", "test", 30.0),
        hydration: Default::default(),
        effective_rcon_password: String::new(),
        effective_server_password: None,
        source_save_path: None,
        source_save_bytes_len: 0,
        cold_boot_ms: 0.,
        steam_id: 0,
        standby_aborted: false,
        standby_swap_ms: None,
        bp_classes_loaded: 0,
        bp_functions_loaded: 0,
        bp_static_missing_thunks: 0,
        bp_static_covered_pct: 0.,
        player_starts: Vec::new(),
    }
}

fn join(s: &mut BootedServer, sid: u64) {
    s.gameplay.spawn_player_for_connection(
        &mut s.world,
        7,
        sid,
        "Sam".into(),
        NetworkGuid(10),
        NetworkGuid(11),
        [10., 20., 30.],
    );
}

#[test]
fn saveworld_reports_failed_replace() {
    let dir = Scratch::new();
    let mut s = offline(&dir.0);
    join(&mut s, SID);
    fs::create_dir(dir.0.join(MAP)).unwrap();
    let (reply, exit) = s.execute_rcon_command("SaveWorld");
    assert!(!exit);
    assert!(reply.contains("failed") && reply.contains(MAP), "{reply}");
    assert!(!dir.0.join(format!("{SID}.arkprofile")).exists());
}

#[test]
fn disconnect_saves_world_profile_and_tribe() {
    let dir = Scratch::new();
    let mut s = offline(&dir.0);
    join(&mut s, SID);
    let (tid, _) = s
        .gameplay
        .create_tribe(&mut s.world, 7, "Survivors", "TheIsland")
        .unwrap();
    s.gameplay.players.get_mut(&7).unwrap().status.experience_points = 321.;
    s.on_player_disconnected(7, "test").unwrap();
    drop(s);
    let reloaded = offline(&dir.0);
    let p = reloaded
        .gameplay
        .find_saved_player(&reloaded.world, SID)
        .expect("missing sleeping survivor");
    assert_eq!(p.xp, 321.);
    assert_eq!(p.location, [10., 20., 30.]);
    assert_eq!(reloaded.gameplay.profiles[&SID.to_string()].tribe_id(), Some(tid));
    assert_eq!(
        reloaded.gameplay.tribe_files[&tid].owner_player_data_id(),
        Some(SID as u32)
    );
}

fn files(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|f| {
            let p = f.unwrap().path();
            let data = fs::read(&p).unwrap();
            (p, data)
        })
        .collect()
}

#[cfg(windows)]
fn deny_replace(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap()
}

#[cfg(windows)]
#[test]
fn windows_sharing_violation_restores_previous_generation_and_allows_retry() {
    let dir = Scratch::new();
    let mut s = offline(&dir.0);
    join(&mut s, SID);
    let (tid, _) = s
        .gameplay
        .create_tribe(&mut s.world, 7, "Survivors", "TheIsland")
        .unwrap();
    fs::write(dir.0.join("other.dat"), b"unrelated").unwrap();
    assert_eq!(s.execute_rcon_command("SaveWorld").0, "World Saved");
    let good = files(&dir.0);
    let player = s.gameplay.players.get_mut(&7).unwrap();
    player.status.experience_points = 876.;
    player.movement.location.x = 900.;
    s.gameplay
        .tribe_files
        .get_mut(&tid)
        .unwrap()
        .append_tribe_log("New log")
        .unwrap();
    s.gameplay.profiles.insert(
        "123".into(),
        ark_mods_runtime::profiles::ArkProfile::new_minimal("123", 123, "Other", "Other", None, "TheIsland"),
    );
    for name in [format!("{SID}.arkprofile"), format!("{tid}.arktribe"), MAP.to_owned()] {
        let locked = deny_replace(&dir.0.join(&name));
        let (reply, _) = s.execute_rcon_command("SaveWorld");
        assert!(reply.contains("failed") && reply.contains(&name), "{reply}");
        assert!(s.gameplay.save_requested);
        drop(locked);
        assert!(files(&dir.0) == good, "mixed save after {name} failed");
    }
    let locked = deny_replace(&dir.0.join(MAP));
    assert!(s.on_player_disconnected(7, "test").unwrap_err().contains(MAP));
    assert!(s.gameplay.players.is_empty());
    assert!(s.shutdown_save().unwrap_err().contains(MAP));
    drop(locked);
    assert!(files(&dir.0) == good);
    assert_eq!(s.execute_rcon_command("SaveWorld").0, "World Saved");
    assert!(!s.gameplay.save_requested);
    let reloaded = offline(&dir.0);
    let p = reloaded.gameplay.find_saved_player(&reloaded.world, SID).unwrap();
    assert_eq!((p.xp, p.location[0]), (876., 900.));
    assert_eq!(
        reloaded.gameplay.tribe_files[&tid].tribe_log().last().unwrap(),
        "New log"
    );
    assert_eq!(fs::read(dir.0.join("other.dat")).unwrap(), b"unrelated");
    assert!(dir.0.join("123.arkprofile").exists());
}

#[test]
fn no_output_never_changes_source_siblings() {
    let dir = Scratch::new();
    let mut s = offline(&dir.0);
    join(&mut s, SID);
    s.shutdown_save().unwrap();
    let before = files(&dir.0);
    s.launch.save_file = s.launch.save_out.take();
    s.gameplay.players.get_mut(&7).unwrap().status.experience_points += 40.;
    assert!(s.execute_rcon_command("SaveWorld").0.contains("failed"));
    s.on_player_disconnected(7, "test").unwrap();
    assert_eq!(s.shutdown_save().unwrap(), (None, None));
    assert!(files(&dir.0) == before);
}

#[test]
fn refuse_interrupted_batch_and_unsafe_profile_keys() {
    let dir = Scratch::new();
    let mut s = offline(&dir.0);
    join(&mut s, SID);
    let batch = super::Batch::new(&dir.0).unwrap();
    assert!(super::check_source(&dir.0).is_err());
    assert!(s.shutdown_save().is_err());
    drop(batch);
    let profile = s.gameplay.profiles.remove(&SID.to_string()).unwrap();
    s.gameplay.profiles.insert("../outside".into(), profile);
    assert!(
        s.gameplay
            .write_profiles_to_dir(&dir.0)
            .unwrap_err()
            .contains("invalid")
    );
    assert!(files(&dir.0).is_empty());
}

#[test]
fn live_tribe_rename_keeps_offline_names_and_history_on_repeat() {
    let dir = Scratch::new();
    let mut s = offline(&dir.0);
    let native_id = 76561198000088321;
    join(&mut s, native_id);
    let (tid, _) = s
        .gameplay
        .create_tribe(&mut s.world, 7, "Survivors", "TheIsland")
        .unwrap();
    let original = &s.gameplay.tribe_files[&tid];
    let mut live = super::LiveDispatchers::new();
    crate::live_world_sync::hydrate_live_dispatchers_from_world(
        &s.world,
        &s.gameplay.profiles,
        &s.gameplay.tribe_files,
        &s.gameplay.tribes,
        &mut live,
    );
    live.tribe_social.handle(
        crate::rpc_tribe_social::TribeSocialRequest::RenameTribe {
            caller: u64::from(original.owner_player_data_id().unwrap()),
            new_name: "New name".into(),
        },
        &mut live.tribes,
    );
    let mut expected = original.tribe_log();
    expected.extend(live.tribe_social.tribe_log(tid));
    assert!(expected.len() > original.tribe_log().len());
    for _ in 0..2 {
        let mut batch = super::Batch::new(&dir.0).unwrap();
        super::stage_siblings(&mut batch, &s.gameplay, Some(&live), true).unwrap();
        assert_eq!(batch.publish().unwrap(), 2);
        let bytes = fs::read(dir.0.join(format!("{tid}.arktribe"))).unwrap();
        let saved = ark_mods_runtime::profiles::ArkTribe::read(&bytes).unwrap();
        assert_eq!(saved.tribe_name().as_deref(), Some("New name"));
        assert_eq!(saved.tribe_log(), expected);
        assert_eq!(saved.members_player_names(), original.members_player_names());
        assert_eq!(saved.members_player_data_ids(), original.members_player_data_ids());
    }
}

#[cfg(windows)]
#[test]
fn isolated_clone_cold_rejoin() {
    use crate::live_world_sync::{hydrate_live_dispatchers_from_world, hydrate_player_into_live};
    use crate::net_bridge::combine_item_id;
    use std::process::Command;
    let Some(source) = std::env::var_os("OPENARK_PERSISTENCE_WORLD").map(PathBuf::from) else {
        eprintln!("OPENARK_PERSISTENCE_WORLD absent; private clone test skipped");
        return;
    };
    if let Some(check) = std::env::var_os("OPENARK_RELOAD_DIR") {
        let mut s = offline(Path::new(&check));
        let var = |key| std::env::var(key).unwrap();
        let sid = var("SURVIVOR").parse().unwrap();
        let moved: u64 = var("MOVED").parse().unwrap();
        let qty: u32 = var("COUNT").parse().unwrap();
        let retained: u64 = var("RETAINED").parse().unwrap();
        let w = &s.world;
        let p = s.gameplay.find_saved_player(w, sid).unwrap();
        assert_eq!(p.xp, var("XP").parse::<f32>().unwrap());
        assert_eq!(p.player_data_id, Some(var("PLAYER_ID").parse().unwrap()));
        assert!(!p.items.iter().any(|(item, _, _)| item.id == moved));
        assert!(p.items.iter().any(|(item, _, _)| item.id == retained));
        let matches: Vec<_> = w
            .objects()
            .iter_ids()
            .filter(|&id| {
                w.objects().is_active(id)
                    && w.objects()
                        .get_item_net_id(id, w.names())
                        .is_some_and(|(a, b)| combine_item_id(a, b) == moved)
            })
            .collect();
        assert_eq!(matches.len(), 1);
        let item = matches[0];
        let Some(ark_world::store::SavedObjRef::Index(index)) =
            w.objects().get_obj_ref(item, w.names(), "OwnerInventory")
        else {
            panic!("missing item owner")
        };
        let owner = w.objects().resolve_save_index(index).unwrap();
        assert_eq!(w.objects().full_name(owner, w.names()).unwrap(), var("OWNER"));
        let mut holders = Vec::new();
        for inv in w.objects().iter_ids().filter(|&id| w.objects().is_active(id)) {
            for prop in ["InventoryItems", "EquippedItems"] {
                for r in w.objects().get_obj_ref_array(inv, w.names(), prop).unwrap_or_default() {
                    if let ark_world::SavedObjRef::Index(i) = r
                        && w.objects().resolve_save_index(i) == Some(item)
                    {
                        holders.push((inv, prop));
                    }
                }
            }
        }
        assert_eq!(holders, [(owner, "InventoryItems")], "saved inventory membership");
        assert_eq!(
            w.objects().get_u32(item, w.names(), "ItemQuantity"),
            Some(qty),
            "wrong saved quantity"
        );
        join(&mut s, sid);
        assert_eq!(s.gameplay.players[&7].world_pawn_id, p.existing_pawn_id.unwrap());
        assert!(!s.gameplay.players[&7].inventory.items.iter().any(|it| it.id == moved));
        return;
    }

    let dir = Scratch::new();
    let profiles: Vec<_> = fs::read_dir(source.parent().unwrap())
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "arkprofile"))
        .collect();
    assert_eq!(profiles.len(), 1, "requires a single sibling survivor");
    let profile = &profiles[0];
    let original = fs::read(&source).unwrap();
    let original_profile = fs::read(profile).unwrap();
    let out = dir.0.join(MAP);
    fs::write(&out, &original).unwrap();
    fs::write(dir.0.join(profile.file_name().unwrap()), &original_profile).unwrap();
    let mut s = offline(&dir.0);
    let sid = s.gameplay.profiles.keys().next().unwrap().parse().unwrap();
    let pid = s
        .gameplay
        .find_saved_player(&s.world, sid)
        .unwrap()
        .player_data_id
        .unwrap();
    let mut live = super::LiveDispatchers::new();
    hydrate_live_dispatchers_from_world(
        &s.world,
        &s.gameplay.profiles,
        &s.gameplay.tribe_files,
        &s.gameplay.tribes,
        &mut live,
    );
    join(&mut s, sid);
    hydrate_player_into_live(&s.world, &s.gameplay, 7, sid, &mut live);
    let p = s.gameplay.players.get_mut(&7).unwrap();
    p.status.experience_points += 100.;
    let xp = p.status.experience_points;
    let mut stacks = p.inventory.items.iter().filter(|it| {
        it.quantity > 0 && it.quantity <= it.max_stack && !it.can_spoil() && live.item_world_ids.contains_key(&it.id)
    });
    let moved = stacks.next().unwrap().clone();
    let retained = stacks.next().unwrap().id;
    let target = live
        .container_inventories
        .iter()
        .filter(|(_, inv)| !inv.inv.items.is_empty() && inv.inv.items.iter().all(|i| i.class_name != moved.class_name))
        .min_by_key(|(id, _)| id.index)
        .unwrap()
        .0
        .to_owned();
    let owner = s.world.objects().full_name(target, s.world.names()).unwrap();
    let change = super::super::transfer_live_stack(
        &mut s.gameplay,
        &mut live,
        7,
        target,
        crate::gameplay_world::TransferDirection::Deposit,
        moved.id,
        0,
    )
    .unwrap();
    assert_eq!(change.source_remaining_qty, 0);
    assert_eq!(change.added[0].id, moved.id);
    super::flush(&mut s.world, &mut s.gameplay, &mut live);
    let before = files(&dir.0);
    let locked = deny_replace(&out);
    assert!(s.on_player_disconnected(7, "test").unwrap_err().contains(MAP));
    drop(locked);
    assert!(before == files(&dir.0));
    assert_eq!(s.execute_rcon_command("SaveWorld").0, "World Saved");
    let child = |qty: u32| {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::persistence::tests::isolated_clone_cold_rejoin",
                "--nocapture",
            ])
            .env("OPENARK_RELOAD_DIR", &dir.0)
            .env("SURVIVOR", sid.to_string())
            .env("PLAYER_ID", pid.to_string())
            .env("MOVED", moved.id.to_string())
            .env("RETAINED", retained.to_string())
            .env("OWNER", &owner)
            .env("COUNT", qty.to_string())
            .env("XP", xp.to_string())
            .output()
            .unwrap()
    };
    let rejoin = child(moved.quantity);
    assert!(
        rejoin.status.success() && String::from_utf8_lossy(&rejoin.stdout).contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&rejoin.stderr)
    );
    assert_eq!(s.shutdown_save().unwrap().1, Some(true));
    drop(s);
    let shutdown = child(moved.quantity);
    assert!(
        shutdown.status.success(),
        "{}",
        String::from_utf8_lossy(&shutdown.stderr)
    );
    let wrong = child(moved.quantity + 1);
    assert!(!wrong.status.success() && String::from_utf8_lossy(&wrong.stderr).contains("wrong saved quantity"));
    assert!(fs::read(&source).unwrap() == original);
    assert!(fs::read(profile).unwrap() == original_profile);
    eprintln!(
        "{}-byte clone: locked disconnect rolled back, retry saved, cold rejoin matched, wrong quantity rejected",
        original.len()
    );
}

#[test]
fn legacy_deposit_and_new_stack_each_have_one_owner_after_repeated_save() {
    use crate::live_world_sync::{hydrate_live_dispatchers_from_world, hydrate_player_into_live};
    use crate::net_bridge::combine_item_id;
    use ark_gameplay::inventory::{ContainerSpoilPreset, PrimalItem};
    use ark_gameplay::inventory_ops::FullInventory;

    let dir = Scratch::new();
    let mut s = offline(&dir.0);
    join(&mut s, SID);
    let stack = |id| PrimalItem::resource(id, "PrimalItemResource_Stone_C", 7, 100, 0.5);
    s.gameplay.players.get_mut(&7).unwrap().inventory.items.push(stack(710));
    s.gameplay.persist_all_players(&mut s.world, "TheIsland");
    let mut live = super::LiveDispatchers::new();
    hydrate_live_dispatchers_from_world(
        &s.world,
        &s.gameplay.profiles,
        &s.gameplay.tribe_files,
        &s.gameplay.tribes,
        &mut live,
    );
    hydrate_player_into_live(&s.world, &s.gameplay, 7, SID, &mut live);
    let dest = s.world.spawn_actor("PrimalInventoryBP_Container_C", [0.; 6]);
    live.container_inventories.insert(
        dest,
        FullInventory::new(100, 1000., ContainerSpoilPreset::PlayerOrGround),
    );
    let moved = super::super::transfer_live_stack(
        &mut s.gameplay,
        &mut live,
        7,
        dest,
        crate::gameplay_world::TransferDirection::Deposit,
        710,
        0,
    )
    .unwrap();
    assert_eq!(moved.added[0].id, 710);
    s.gameplay.players.get_mut(&7).unwrap().inventory.items.push(stack(711));
    for _ in 0..2 {
        super::flush(&mut s.world, &mut s.gameplay, &mut live);
        assert_eq!(s.execute_rcon_command("SaveWorld").0, "World Saved");
    }
    let r = offline(&dir.0);
    let w = &r.world;
    let player = r.gameplay.find_saved_player(w, SID).unwrap();
    assert_eq!(
        player
            .items
            .iter()
            .filter(|(it, _, _)| it.id == 711 && it.quantity == 7)
            .count(),
        1
    );
    assert!(!player.items.iter().any(|(it, _, _)| it.id == 710));
    let mut owners = Vec::new();
    for id in w.objects().iter_ids() {
        let item = w
            .objects()
            .get_item_net_id(id, w.names())
            .map(|(a, b)| combine_item_id(a, b))
            .or_else(|| w.objects().get_str(id, w.names(), "OpenArkItemId")?.parse().ok());
        if let Some(item @ (710 | 711)) = item {
            let Some(ark_world::store::SavedObjRef::Index(index)) =
                w.objects().get_obj_ref(id, w.names(), "OwnerInventory")
            else {
                panic!("lost owner for {item}")
            };
            let inv = w.objects().resolve_save_index(index).unwrap();
            owners.push((item, inv == player.existing_inv_id.unwrap()));
        }
    }
    owners.sort_unstable();
    assert_eq!(owners, vec![(710, false), (711, true)]);
}
