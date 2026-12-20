//! Restore the fixture, then send the recorded requests through the real
//! controller. The original inventory response never reaches the server.
use super::{BootedServer, DecodedRpc, NetworkGuid, PLAYER, PropValue, RpcContext, RpcDirection};
use std::io::{self, BufRead};
use std::path::Path;

#[path = "inventory_timing.rs"]
mod timing;

/// Tiny may have a mod but not its parent blueprint. Only admit missing base
/// packages from the installed game's index. Never replace a mounted package.
pub fn validate_supplement(content: &Path, root: &Path) -> Result<(), String> {
    let index = content.parent().and_then(Path::parent).ok_or("missing game root")?.join("PackageInfo.bin");
    let mut packages = std::collections::HashMap::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let ty = entry.file_type().map_err(|e| e.to_string())?;
            let file = entry.path();
            if ty.is_dir() {
                dirs.push(file);
                continue;
            }
            let rel = file.strip_prefix(root).map_err(|e| e.to_string())?;
            if !ty.is_file() || !file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("uasset"))
                || content.join(rel).exists() {
                return Err("supplement must contain only missing cooked assets".into());
            }
            let path = format!("/GAME/{}", rel.with_extension("").to_string_lossy().replace('\\', "/").to_ascii_uppercase());
            let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
            let guid = ark_package::Package::read(&bytes)?.summary.guid;
            if guid == [0; 16] || packages.insert(path, guid).is_some() {
                return Err("invalid or duplicate supplement package".into());
            }
        }
    }
    if packages.is_empty() {
        return Err("empty package supplement".into());
    }
    let bytes = std::fs::read(index).map_err(|e| e.to_string())?;
    ark_server::net_bridge::visit_package_index(&bytes, |name, guid| {
        if packages.get(name) == Some(&guid) {
            packages.remove(name);
            println!("package {name} {guid:02x?}");
        }
    })?;
    if !packages.is_empty() {
        return Err("package path or GUID does not match installed game".into());
    }
    Ok(())
}

pub fn prepare(server: &mut BootedServer, item_times: bool) -> Result<u64, String> {
    let profiles = &server.gameplay.profiles;
    if profiles.len() != 1 {
        return Err("expected a single isolated survivor profile".into());
    }
    let key = profiles
        .keys()
        .next()
        .unwrap()
        .parse::<u64>()
        .map_err(|_| "invalid profile id")?;
    let saved = server
        .gameplay
        .find_saved_player(&server.world, key)
        .ok_or("profile missing in world")?;
    let player_id = saved.player_data_id.ok_or("missing saved survivor ID")?;
    if saved.existing_inv_id.is_none() || saved.existing_pawn_id.is_none() {
        return Err("unresolved survivor or inventory in save".into());
    }
    println!("survivor {player_id}");
    if item_times {
        timing::report(server, &saved);
    }
    Ok(key)
}

pub fn replay(
    server: &mut BootedServer,
    requests: std::str::Lines<'_>,
    mut flush: impl FnMut(&mut BootedServer, u64) -> Result<(), String>,
) -> Result<u64, String> {
    let g = server.network.as_ref().unwrap().player_guids[&PLAYER];
    let p = &server.gameplay.players[&PLAYER];
    let dispatch = server.network.as_ref().unwrap().live.inventories.get(&PLAYER)
        .ok_or("missing restored inventory for item commands")?;
    if dispatch.inv.items != p.inventory.items || dispatch.inv.equipped != p.inventory.equipped {
        return Err("restored command and snapshot inventories disagree".into());
    }
    println!(
        "inventory {} {} {} {} {}",
        g.player_controller.0,
        g.inventory_component.0,
        p.inventory.equipped.len(),
        p.inventory.items.len(),
        p.saved_engram_items.len()
    );
    let mut clock = 1;
    for line in requests {
        let (bag, first) = line.split_once(' ').ok_or("invalid inventory request")?;
        let net = server.network.as_mut().unwrap();
        let handled = net.udp.net.rpc_router.dispatch(
            "ShooterPlayerController",
            &RpcContext {
                connection_id: PLAYER,
                actor_guid: g.player_controller,
                target_guid: NetworkGuid::INVALID,
            },
            &DecodedRpc {
                function_name: "ServerRequestActorItems".into(),
                field_net_index: 299,
                reliable: true,
                direction: RpcDirection::Server,
                args: vec![
                    PropValue::Object(g.inventory_component),
                    PropValue::Bool(bag.parse().map_err(|_| "invalid inventory flag")?),
                    PropValue::Bool(first.parse().map_err(|_| "invalid spawn flag")?),
                ],
            },
        )?;
        if !handled {
            return Err("unrouted inventory request".into());
        }
        server.debug_drain_rpcs(clock as f64 / 1000.0)?;
        flush(server, clock)?;
        clock += 1;
    }
    for _ in 0..512 {
        let net = server.network.as_mut().unwrap();
        if !net.inventory_snapshot_pending(PLAYER) {
            println!("drained");
            return Ok(clock);
        }
        net.pump_inventory_snapshots();
        clock += 33;
        flush(server, clock)?;
    }
    Err("inventory queue stalled".into())
}

/// Separate invocation after the replay. No save or server is opened.
pub fn inspect() -> Result<(), String> {
    let (_, cache) = ark_server::net_bridge::build_player_controller_net_class();
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let (len, hex) = line.split_once(' ').ok_or("missing snippet")?;
        let len = len.parse().map_err(|_| "bad frame length")?;
        if !hex.is_ascii() || hex.len() % 2 != 0 {
            return Err("bad hex".into());
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "bad hex")?;
        if let Some((inv, p)) = cache.inspect_item_prefix(&bytes, len) {
            println!(
                "{} {} {} {} {} {} {:?}",
                inv.0, p.item_id1, p.item_id2, p.item_quantity, p.custom_item_id, p.slot_index, p.creation_time
            );
        } else {
            println!("unknown");
        }
    }
    Ok(())
}
