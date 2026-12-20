//! Local companion for tools/survivor-return.ts. Never load the original
//! save into a running server. Inspect a published copy in a fresh process.
use ark_server_net::rcon::rcon_client_command;
use ark_world::{World, store::SavedObjRef};
use std::{net::Ipv4Addr, time::Duration};

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [action, port] = args.as_slice()
        && action == "shutdown"
    {
        let port = port.parse::<u16>().map_err(|_| "invalid local port")?;
        let reply = rcon_client_command(
            (Ipv4Addr::LOCALHOST, port).into(),
            "openark-native-rcon",
            "DoExit",
            Duration::from_secs(12),
        )?;
        if reply.trim() != "Exiting..." {
            return Err("clone declined graceful shutdown".into());
        }
        return Ok(());
    }
    let [file, item] = args.as_slice() else {
        return Err("expected save and item ID".into());
    };
    let (lo, hi) = item.split_once(':').ok_or("missing item ID")?;
    let key = (
        lo.parse().map_err(|_| "invalid ID")?,
        hi.parse().map_err(|_| "invalid ID")?,
    );
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let (world, _) = World::load_save_bytes(&bytes).map_err(|e| e.to_string())?;
    let objects = world.objects();
    let names = world.names();
    let mut matches = objects
        .iter_ids()
        .filter(|&id| objects.is_active(id) && objects.get_item_net_id(id, names) == Some(key));
    let id = matches.next().ok_or("stack absent from saved world")?;
    if matches.next().is_some() {
        return Err("multiple active copies of stack".into());
    }
    let resolve = |r| match r {
        SavedObjRef::Index(i) if i >= 0 => objects.resolve_save_index(i),
        _ => None,
    };
    let owner = objects
        .get_obj_ref(id, names, "OwnerInventory")
        .and_then(resolve)
        .filter(|&o| objects.is_active(o))
        .ok_or("missing inventory owner")?;
    let parent = objects
        .outer_of(owner)
        .filter(|&o| objects.is_active(o))
        .ok_or("missing actor")?;
    let class = names.resolve(objects.class_of(parent).ok_or("missing owner class")?);
    let mut links = 0;
    for inv in objects.iter_ids().filter(|&obj| objects.is_active(obj)) {
        for prop in ["InventoryItems", "EquippedItems"] {
            for item in objects.get_obj_ref_array(inv, names, prop).unwrap_or_default() {
                if resolve(item) == Some(id) {
                    if inv != owner || prop != "InventoryItems" {
                        return Err("stack listed in another inventory or equipped".into());
                    }
                    links += 1;
                }
            }
        }
    }
    if links != 1 {
        return Err("expected exactly one inventory membership".into());
    }
    let qty = objects.get_u32(id, names, "ItemQuantity").unwrap_or(1);
    let actor = objects
        .names_of(parent)
        .and_then(|n| n.first())
        .ok_or("missing owner name")?;
    let structure = ark_server::live_world_sync::saved_inventory_actor_key(&world, parent).unwrap_or_default();
    println!("{class} {} {qty} {links} {structure}", names.resolve(*actor));
    Ok(())
}
