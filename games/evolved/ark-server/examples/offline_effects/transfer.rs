//! Offline differential replay for one recorded remote-inventory round trip.
//!
//! Boots only the restored scratch fixture (same boot path as
//! `offline_effects --inventory`). Stdin carries identities derived from the
//! recording by the TypeScript harness, never response data:
//! `container <actorClass> <inventoryClass> <x> <y> <z>` then
//! `item <id1> <id2> <quantity>`. Every transfer goes through the real
//! `rpc_router` -> `PendingRpc` handler; outbound packets are decoded in
//! process and printed as `event` lines like `offline_effects`. Authoritative
//! stack location is printed as `state` lines from the live inventories, and
//! saved ownership is checked from an exported save copy after each move.
use ark_server::net_bridge::{combine_item_id, find_actor_inventory_subobject};
use super::{BootedServer, PLAYER};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::packet::{build_ark_preconnect, NetConnection};
use ark_server_net::replayout::{DecodedRpc, PropValue, RpcContext, RpcDirection};
use ark_server_net::wire_proxy::{DecodeStats, PassiveDecoder, WireDir};
use ark_world::store::{ObjectId, SavedObjRef};
use ark_world::World;
use std::io;

fn item_struct(lo: u32, hi: u32) -> PropValue {
    PropValue::Struct(vec![PropValue::UInt32(lo), PropValue::UInt32(hi)])
}

fn stack_qty(items: &[ark_gameplay::inventory::PrimalItem], id: u64) -> u32 {
    items.iter().filter(|i| i.id == id).map(|i| i.quantity).sum()
}

fn state_line(server: &BootedServer, phase: &str, item_id: u64, container_oid: ObjectId) -> String {
    let player = server.gameplay.players.get(&PLAYER).expect("joined player");
    let own = stack_qty(&player.inventory.items, item_id) + stack_qty(&player.inventory.equipped, item_id);
    let remote_inv = server
        .network
        .as_ref()
        .and_then(|n| n.live.container_inventories.get(&container_oid));
    let (remote, class) = match remote_inv {
        Some(full) => (
            stack_qty(&full.inv.items, item_id) + stack_qty(&full.inv.equipped, item_id),
            full.inv
                .items
                .iter()
                .chain(full.inv.equipped.iter())
                .find(|i| i.id == item_id)
                .map(|i| i.class_name.as_str())
                .unwrap_or("-"),
        ),
        None => (0, "-"),
    };
    let own_class = player
        .inventory
        .items
        .iter()
        .chain(player.inventory.equipped.iter())
        .find(|i| i.id == item_id)
        .map(|i| i.class_name.as_str())
        .unwrap_or("-");
    format!("state {phase} {own} {remote} {own_class} {class}")
}

/// Exactly one active saved copy of the stack, listed once in its owner's
/// bag inventory, with the quantity the live state claims.
fn saved_line(server: &mut BootedServer, phase: &str, key: (u32, u32)) -> Result<String, String> {
    let bytes = server.debug_export_save_bytes();
    let (saved, _) = World::load_save_bytes(&bytes).map_err(|e| e.to_string())?;
    let objects = saved.objects();
    let names = saved.names();
    let mut copies: Vec<ObjectId> = objects
        .iter_ids()
        .filter(|&id| objects.is_active(id) && objects.get_item_net_id(id, names) == Some(key))
        .collect();
    if copies.len() != 1 {
        return Err(format!("saved {phase}: {} active copies of stack", copies.len()));
    }
    let id = copies.pop().unwrap();
    let resolve = |r: SavedObjRef| match r {
        SavedObjRef::Index(i) if i >= 0 => objects.resolve_save_index(i),
        _ => None,
    };
    let owner = objects
        .get_obj_ref(id, names, "OwnerInventory")
        .and_then(resolve)
        .filter(|&o| objects.is_active(o))
        .ok_or("saved stack without inventory owner")?;
    let outer = objects
        .outer_of(owner)
        .filter(|&o| objects.is_active(o))
        .ok_or("saved owner inventory without actor")?;
    let outer_class = names.resolve(objects.class_of(outer).ok_or("saved owner without class")?);
    let mut links = 0usize;
    for inv in objects.iter_ids().filter(|&i| objects.is_active(i)) {
        for prop in ["InventoryItems", "EquippedItems"] {
            for item in objects.get_obj_ref_array(inv, names, prop).unwrap_or_default() {
                if resolve(item) == Some(id) {
                    if inv != owner || prop != "InventoryItems" {
                        return Err(format!("saved {phase}: stack listed outside its bag"));
                    }
                    links += 1;
                }
            }
        }
    }
    let qty = objects.get_u32(id, names, "ItemQuantity").unwrap_or(1);
    Ok(format!("saved {phase} {outer_class} {qty} {links}"))
}

fn flush(
    server: &mut BootedServer,
    client: &mut NetConnection,
    decoder: &mut PassiveDecoder,
    stats: &mut DecodeStats,
    clock: u64,
    peer: std::net::SocketAddr,
    phase: &str,
) -> Result<(), String> {
    let session = server
        .network
        .as_mut()
        .unwrap()
        .udp
        .net
        .clients
        .get_mut(&PLAYER)
        .unwrap();
    let packets: Vec<Vec<u8>> = session
        .conn
        .flush_net(clock as f64 / 1000.0)
        .into_iter()
        .map(|(_, bytes)| bytes)
        .collect();
    let mut events = Vec::new();
    for bytes in packets {
        client.received_packet(&bytes, clock as f64 / 1000.0)?;
        decoder.observe(WireDir::S2C, &bytes, peer, clock, stats, &mut events);
    }
    for (_, ack) in client.flush_net(clock as f64 / 1000.0) {
        let result = session.conn.received_packet_without_ack(&ack, clock as f64 / 1000.0)?;
        for id in result.acked_packets {
            session.package_map.on_packet_acked(id);
        }
        for id in result.naked_packets {
            session.package_map.on_packet_naked(id);
        }
    }
    for event in events {
        if event.kind != "datagram" {
            println!("event {}", event.to_json_line());
        }
    }
    println!("end {phase}");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn dispatch(
    server: &mut BootedServer,
    client: &mut NetConnection,
    decoder: &mut PassiveDecoder,
    stats: &mut DecodeStats,
    clock: &mut u64,
    peer: std::net::SocketAddr,
    controller: NetworkGuid,
    phase: &str,
    rpc: &str,
    args: Vec<PropValue>,
) -> Result<(), String> {
    *clock += 1000;
    let handled = {
        let net = server.network.as_mut().unwrap();
        let cache = net
            .udp
            .net
            .net_caches
            .get("ShooterPlayerController")
            .ok_or("missing controller net class")?;
        let index = cache.index_of(rpc).ok_or_else(|| format!("unregistered {rpc}"))?;
        let definition = cache.get_by_index(index).ok_or("missing rpc definition")?;
        net.udp.net.rpc_router.dispatch(
            "ShooterPlayerController",
            &RpcContext {
                connection_id: PLAYER,
                actor_guid: controller,
                target_guid: NetworkGuid::INVALID,
            },
            &DecodedRpc {
                function_name: rpc.into(),
                field_net_index: index,
                reliable: definition.is_reliable(),
                direction: RpcDirection::Server,
                args,
            },
        )?
    };
    if !handled {
        return Err(format!("unrouted {rpc}"));
    }
    server.debug_drain_rpcs(*clock as f64 / 1000.0)?;
    flush(server, client, decoder, stats, *clock, peer, phase)
}

pub fn run(mut server: BootedServer, steam_id: u64, peer: std::net::SocketAddr) -> Result<(), String> {
    let spec = io::read_to_string(io::stdin()).map_err(|e| e.to_string())?;
    let mut lines = spec.lines();
    let container_row = lines.next().ok_or("missing container spec")?;
    let item_row = lines.next().ok_or("missing item spec")?;
    let c: Vec<&str> = container_row.split_whitespace().collect();
    if c.len() != 7 || c[0] != "container" {
        return Err("bad container spec".into());
    }
    let (actor_class, inv_class) = (c[1], c[2]);
    let target: [f32; 3] = [
        c[3].parse().map_err(|_| "bad container x")?,
        c[4].parse().map_err(|_| "bad container y")?,
        c[5].parse().map_err(|_| "bad container z")?,
    ];
    let remote_items: Vec<(u32, u32)> = if c[6] == "-" {
        Vec::new()
    } else {
        c[6].split(',')
            .map(|s| {
                let (a, b) = s.split_once(':').ok_or("bad remote item id")?;
                Ok((
                    a.parse().map_err(|_| "bad remote item id")?,
                    b.parse().map_err(|_| "bad remote item id")?,
                ))
            })
            .collect::<Result<Vec<(u32, u32)>, String>>()?
    };
    let i: Vec<&str> = item_row.split_whitespace().collect();
    if i.len() != 4 || i[0] != "item" {
        return Err("bad item spec".into());
    }
    let (lo, hi, quantity): (u32, u32, i32) = (
        i[1].parse().map_err(|_| "bad item id1")?,
        i[2].parse().map_err(|_| "bad item id2")?,
        i[3].parse().map_err(|_| "bad item quantity")?,
    );

    let key = (lo, hi);
    // The one saved container actor of the recorded class at the recorded
    // location. Ambiguity is a boundary, never a guess.
    let mut matches: Vec<ObjectId> = Vec::new();
    for id in server.world.objects().iter_ids() {
        if !server.world.objects().is_active(id) {
            continue;
        }
        let Some(cls) = server.world.objects().class_of(id) else {
            continue;
        };
        if server.world.names().resolve(cls) != actor_class {
            continue;
        }
        let Some(loc) = server.world.objects().location_of(id) else {
            continue;
        };
        let d = ((loc[0] - target[0]).powi(2) + (loc[1] - target[1]).powi(2) + (loc[2] - target[2]).powi(2)).sqrt();
        if d < 1.0 {
            matches.push(id);
        }
    }
    // Several saved actors can share class and location (stacked placements
    // or duplicate save rows). The recorded container snapshot says which
    // one's saved contents these are; never guess between candidates.
    let saved_ids = |inv_oid: ObjectId| -> Vec<(u32, u32)> {
        let objects = server.world.objects();
        let names = server.world.names();
        objects
            .iter_ids()
            .filter(|&id| objects.is_active(id))
            .filter_map(|id| {
                let key = objects.get_item_net_id(id, names)?;
                let owner = objects.get_obj_ref(id, names, "OwnerInventory")?;
                match owner {
                    SavedObjRef::Index(i) if i >= 0 && objects.resolve_save_index(i) == Some(inv_oid) => Some(key),
                    _ => None,
                }
            })
            .collect()
    };
    // Duplicate save rows of one actor share GUID and inventory (the
    // hydration alias rule); they are one container, canonical first.
    // A saved item the stock snapshot never sent is reported, not hidden:
    // identity requires every recorded item to be present, extras aside.
    let mut named: Vec<(ObjectId, usize)> = Vec::new();
    let mut chosen: Vec<ObjectId> = Vec::new();
    let mut chosen_invs: Vec<ObjectId> = Vec::new();
    for actor_oid in matches {
        let Some((inv_oid, _, _)) = find_actor_inventory_subobject(&server.world, actor_oid) else {
            continue;
        };
        let mut ids = saved_ids(inv_oid);
        ids.sort();
        named.push((actor_oid, ids.len()));
        if remote_items.iter().all(|k| ids.contains(k)) {
            if !chosen_invs.contains(&inv_oid) {
                chosen_invs.push(inv_oid);
            }
            chosen.push(actor_oid);
            for k in &ids {
                if !remote_items.contains(k) {
                    println!("container-extra-saved-item {}:{} actor={}", k.0, k.1, actor_oid.index);
                }
            }
        }
    }
    if chosen_invs.len() == 1 && !chosen.is_empty() {
        chosen.sort_by_key(|o| o.index);
        println!(
            "container-aliases {} one-inventory {}",
            chosen.len(),
            chosen_invs[0].index
        );
    }
    if chosen_invs.len() != 1 {
        let mut detail: Vec<String> = named
            .iter()
            .map(|(oid, n)| format!("{}:items={n}", oid.index))
            .collect();
        for (actor_oid, _) in &named {
            if let Some((inv_oid, _, _)) = find_actor_inventory_subobject(&server.world, *actor_oid) {
                let mut ids = saved_ids(inv_oid);
                ids.sort();
                let mut expected: Vec<(u32, u32)> = remote_items.to_vec();
                expected.sort();
                let missing: Vec<String> = expected
                    .iter()
                    .filter(|k| !ids.contains(k))
                    .map(|k| format!("{}:{}", k.0, k.1))
                    .collect();
                let extra: Vec<String> = ids
                    .iter()
                    .filter(|k| !expected.contains(k))
                    .map(|k| format!("{}:{}", k.0, k.1))
                    .collect();
                let guid = server
                    .world
                    .objects()
                    .guid_of(*actor_oid)
                    .map(|g| g.iter().map(|b| format!("{b:02x}")).collect::<String>())
                    .unwrap_or_default();
                detail.push(format!(
                    "{} inv={} guid={} missing=[{}] extra=[{}]",
                    actor_oid.index,
                    inv_oid.index,
                    guid,
                    missing.join(","),
                    extra.join(",")
                ));
            }
        }
        return Err(format!(
            "boundary: {} matching inventories among {} saved {actor_class} actors at recorded location [{}]",
            chosen_invs.len(),
            named.len(),
            detail.join(", ")
        ));
    }
    let actor_oid = chosen[0];
    let (inv_oid, _inv_leaf, found_inv_class) =
        find_actor_inventory_subobject(&server.world, actor_oid).ok_or("container actor has no inventory subobject")?;
    if found_inv_class != inv_class {
        return Err(format!(
            "boundary: container inventory class {found_inv_class} != recorded {inv_class}"
        ));
    }

    // Same explicit hydration the hydrated-container tests run after boot;
    // the boot path alone leaves live container inventories empty until the
    // production tick loop runs.
    if let Some(net) = server.network.as_mut() {
        let rep = ark_server::live_world_sync::hydrate_live_dispatchers_from_world(
            &server.world,
            &server.gameplay.profiles,
            &server.gameplay.tribe_files,
            &server.gameplay.tribes,
            &mut net.live,
        );
        println!("hydrated {} {}", rep.container_inventories, rep.container_items);
    }
    server.debug_join_player(PLAYER, steam_id, "OfflineTransfer")?;
    let g = server.network.as_ref().unwrap().player_guids[&PLAYER];
    println!("pawn {}", g.character.0);
    println!("inventory {} {}", g.player_controller.0, g.inventory_component.0);

    // Relevancy is viewer placement, not handler input: stand the restored
    // pawn beside the container (the synthetic hydrated test does the same).
    let loc = server
        .world
        .objects()
        .location_of(actor_oid)
        .ok_or("container without location")?;
    {
        let p = server
            .gameplay
            .players
            .get_mut(&PLAYER)
            .ok_or("missing joined player")?;
        p.movement.location.x = loc[0] + 150.0;
        p.movement.location.y = loc[1];
        p.movement.location.z = loc[2] + 100.0;
    }
    server
        .network
        .as_mut()
        .unwrap()
        .sync_nearby_world_actors(&server.world, &server.gameplay);
    let (actor_guid, remote_guid) = {
        let net = server.network.as_ref().unwrap();
        let remote = net
            .world_to_inv_guid
            .get(&actor_oid)
            .copied()
            .or_else(|| {
                net.inv_guid_to_world
                    .iter()
                    .find(|(_, o)| **o == inv_oid)
                    .map(|(g, _)| *g)
            })
            .ok_or("boundary: container inventory has no wire guid after nearby sync")?;
        let actor = net.world_to_net_guid.get(&actor_oid).copied().unwrap_or(remote);
        (actor, remote)
    };
    // Resolve the live container key exactly as the transfer handler does:
    // wire guid -> world id -> hydrated container (or its inventory child).
    let container_key = {
        let net = server.network.as_ref().unwrap();
        let rw = net.resolve_remote_inventory_world_id(remote_guid);
        rw.filter(|o| net.live.container_inventories.contains_key(o))
            .or_else(|| {
                rw.and_then(|o| find_actor_inventory_subobject(&server.world, o))
                    .map(|(oid, _, _)| oid)
                    .filter(|o| net.live.container_inventories.contains_key(o))
            })
            .or_else(|| {
                find_actor_inventory_subobject(&server.world, actor_oid)
                    .map(|(oid, _, _)| oid)
                    .filter(|o| net.live.container_inventories.contains_key(o))
            })
            .or_else(|| net.live.container_inventories.contains_key(&inv_oid).then_some(inv_oid))
    };
    let Some(container_key) = container_key else {
        let net = server.network.as_ref().unwrap();
        let keys: Vec<String> = net
            .live
            .container_inventories
            .keys()
            .take(8)
            .map(|o| o.index.to_string())
            .collect();
        return Err(format!(
            "boundary: container inventory not hydrated in live dispatchers (actor={}, inv={}, containers={}, sample={})",
            actor_oid.index,
            inv_oid.index,
            net.live.container_inventories.len(),
            keys.join(",")
        ));
    };
    println!("container {} {} {}", actor_guid.0, remote_guid.0, container_key.index);

    let mut decoder = PassiveDecoder::new();
    let mut stats = DecodeStats::default();
    decoder.observe(
        WireDir::C2S,
        &build_ark_preconnect(1),
        peer,
        0,
        &mut stats,
        &mut Vec::new(),
    );
    let mut client = NetConnection::new_ark_client();
    let mut clock: u64 = 0;
    macro_rules! do_flush {
        ($phase:expr) => {
            flush(
                &mut server,
                &mut client,
                &mut decoder,
                &mut stats,
                clock,
                peer,
                $phase,
            )
        };
    }
    macro_rules! do_dispatch {
        ($phase:expr, $rpc:expr, $args:expr) => {
            dispatch(
                &mut server,
                &mut client,
                &mut decoder,
                &mut stats,
                &mut clock,
                peer,
                g.player_controller,
                $phase,
                $rpc,
                $args,
            )
        };
    }

    do_flush!("join")?;
    let item_id = combine_item_id(key.0, key.1);
    println!("{}", state_line(&server, "initial", item_id, container_key));

    // Stock opens the container with ServerMultiUse on its inventory comp.
    do_dispatch!(
        "open",
        "ServerMultiUse",
        vec![PropValue::Object(remote_guid), PropValue::Int32(0)]
    )?;
    println!("{}", state_line(&server, "open", item_id, container_key));

    // Wrong-owner control: the remote inventory does not own the stack yet.
    do_dispatch!(
        "control-withdraw-before-deposit",
        "ServerTransferFromRemoteInventory",
        vec![
            PropValue::Object(remote_guid),
            item_struct(key.0, key.1),
            PropValue::Int32(quantity),
            PropValue::Int32(-1),
            PropValue::Bool(false),
        ]
    )?;
    println!(
        "{}",
        state_line(&server, "control-withdraw-before-deposit", item_id, container_key)
    );

    // Unresolvable remote control: no container answers to this guid.
    do_dispatch!(
        "control-unknown-remote",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(NetworkGuid(999_999_937)),
            item_struct(key.0, key.1),
            PropValue::Bool(false),
            PropValue::Int32(quantity),
        ]
    )?;
    println!(
        "{}",
        state_line(&server, "control-unknown-remote", item_id, container_key)
    );

    do_dispatch!(
        "deposit",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(remote_guid),
            item_struct(key.0, key.1),
            PropValue::Bool(false),
            PropValue::Int32(quantity),
        ]
    )?;
    println!("{}", state_line(&server, "deposit", item_id, container_key));
    println!("{}", saved_line(&mut server, "deposit", key)?);

    // The player no longer owns the stack: a second deposit must not move it.
    do_dispatch!(
        "control-deposit-again",
        "ServerTransferToRemoteInventory",
        vec![
            PropValue::Object(remote_guid),
            item_struct(key.0, key.1),
            PropValue::Bool(false),
            PropValue::Int32(quantity),
        ]
    )?;
    println!(
        "{}",
        state_line(&server, "control-deposit-again", item_id, container_key)
    );

    // Diagnostic for the restored-slot echo: the handler replenishes a
    // default hotbar slot only when the restored defaults name this class
    // in a free slot.
    {
        let p = &server.gameplay.players[&PLAYER];
        let slots: Vec<String> = p.hotbar_slots.iter().map(|(id, s)| format!("{id}:{s}")).collect();
        let defaults: Vec<String> = p
            .default_slot_classes
            .iter()
            .map(|c| c.clone().unwrap_or_else(|| "-".into()))
            .collect();
        println!("hotbar slots=[{}] defaults=[{}]", slots.join(","), defaults.join(","));
    }
    do_dispatch!(
        "withdraw",
        "ServerTransferFromRemoteInventory",
        vec![
            PropValue::Object(remote_guid),
            item_struct(key.0, key.1),
            PropValue::Int32(quantity),
            PropValue::Int32(-1),
            PropValue::Bool(false),
        ]
    )?;
    println!("{}", state_line(&server, "withdraw", item_id, container_key));
    println!("{}", saved_line(&mut server, "withdraw", key)?);

    do_dispatch!(
        "control-withdraw-again",
        "ServerTransferFromRemoteInventory",
        vec![
            PropValue::Object(remote_guid),
            item_struct(key.0, key.1),
            PropValue::Int32(quantity),
            PropValue::Int32(-1),
            PropValue::Bool(false),
        ]
    )?;
    println!(
        "{}",
        state_line(&server, "control-withdraw-again", item_id, container_key)
    );
    println!("drained");
    Ok(())
}
