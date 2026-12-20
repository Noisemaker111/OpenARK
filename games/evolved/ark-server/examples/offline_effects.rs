//! In-process replay accepts only inputs. A separate, post-replay inspection
//! process can read original item headers without creating a server.
use ark_server::net_bridge::combine_item_id;
use ark_server::{BootedServer, LaunchConfig};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::bitstream::Vec3;
use ark_server_net::packet::{NetConnection, build_ark_preconnect};
use ark_server_net::replayout::{DecodedRpc, PropValue, RpcContext, RpcDirection};
use ark_server_net::server::ClientSession;
use ark_server_net::wire_proxy::{DecodeStats, PassiveDecoder, WireDir};
use ark_world::World;
use std::io::{self, BufRead};

#[path = "offline_effects/inventory.rs"]
mod inventory;
#[path = "offline_effects/movement.rs"]
mod movement;
#[path = "offline_effects/transfer.rs"]
mod transfer;
#[path = "offline_effects/world.rs"]
mod world;

const PLAYER: u32 = 1;
const STEAM_ID: u64 = 76561198000015201;

fn main() -> Result<(), String> {
    if std::env::args_os().nth(1).is_some_and(|v| v == "--inspect-items") {
        return inventory::inspect();
    }
    let save = std::env::current_dir().unwrap().join("fixture.ark");
    let inventory = std::env::args_os().nth(1).is_some_and(|v| v == "--inventory");
    let walking = std::env::args_os().nth(1).is_some_and(|v| v == "--movement");
    let transfer = std::env::args_os().nth(1).is_some_and(|v| v == "--transfer");
    let restored = inventory || walking || transfer;
    if !restored {
        std::fs::File::create_new(&save)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &World::new().export_save_bytes()))
            .map_err(|e| e.to_string())?;
    }
    let mut config = LaunchConfig::parse_args([
        "TheIsland?listen",
        "--bind",
        "127.0.0.1",
        "--no-steam-auth",
        "--no-physics-submaps",
        "--save-file",
        save.to_str().ok_or("invalid scratch path")?,
    ])?;
    // A local Content directory builds TheIsland collision data with the
    // production loader. Keep all settings, saves and cache writes isolated.
    if let Some(content) = std::env::args_os()
        .nth(1)
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_dir())
    {
        config.no_physics_submaps = false;
        config.content_dir = Some(content);
        config.config_dir = Some(save.parent().unwrap().join("config"));
        config.save_out = Some(save.with_file_name("out.ark"));
    }
    let mut supplement = None;
    let mut checkpoint = false;
    if restored {
        config.config_dir = Some(save.with_file_name("config"));
        config.save_out = Some(save.with_file_name("out.ark"));
        config.content_dir = std::env::args_os().nth(2).map(std::path::PathBuf::from);
        if walking && std::env::args_os().nth(3).is_some_and(|path| std::path::Path::new(&path).is_dir()) {
            config.no_physics_submaps = false;
        }
        let mut args = std::env::args().skip(if walking {4} else {3}).peekable();
        if args.peek().is_some_and(|s| s == "--checkpoint") {
            args.next();
            let dir = save.with_file_name("rejoin");
            std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
            config.save_out = Some(dir.join("fixture.ark"));
            checkpoint = true;
        }
        if args.peek().is_some_and(|s| s == "--supplement") {
            args.next();
            let root = std::path::PathBuf::from(args.next().ok_or("missing supplement root")?);
            inventory::validate_supplement(config.content_dir.as_deref().ok_or("missing Content")?, &root)?;
            supplement = Some(root);
        }
        config.active_mods = args
            .map(|v| v.parse().map_err(|_| "invalid mod ID"))
            .collect::<Result<_, _>>()?;
    }
    config.game_port = 0;
    config.query_port = 0;
    config.rcon_enabled = false;
    let mut decoder = PassiveDecoder::new();
    if let Some(content) = config.content_dir.as_deref() {
        decoder.set_level_content(content, supplement.as_deref());
    }
    let mut server = BootedServer::boot_with_cdo_supplement(config, supplement)?;
    if inventory {
        for e in server.diag.events() {
            if let ark_native_diag::boot_diag::DiagPayload::Phase(phase) = &e.payload {
                println!("phase {} {}", phase.name, phase.duration_ms);
            }
        }
    }
    let peer = "127.0.0.1:1".parse().unwrap();
    let mut session = ClientSession::new(PLAYER, peer, 1);
    session.conn = NetConnection::new_ark_server();
    server
        .network
        .as_mut()
        .ok_or("missing network")?
        .udp
        .net
        .clients
        .insert(PLAYER, session);
    let steam_id = if restored {
        inventory::prepare(&mut server, inventory)?
    } else {
        STEAM_ID
    };
    if transfer {
        return transfer::run(server, steam_id, peer);
    }
    server.debug_join_player(PLAYER, steam_id, "Offline")?;
    let net = server.network.as_mut().unwrap();
    let player = net.player_guids[&PLAYER];

    let mut stats = DecodeStats::default();
    decoder.observe(
        WireDir::C2S,
        &build_ark_preconnect(1),
        peer,
        0,
        &mut stats,
        &mut Vec::new(),
    );
    if !restored && !net.player_weapon_guids.contains_key(&PLAYER) {
        net.equip_player_fists(PLAYER, 0.0).ok_or("missing initial weapon")?;
    }
    println!("pawn {}", player.character.0);
    let mut client = NetConnection::new_ark_client();
    let mut receive = |session: &mut ClientSession, millis: u64, packets: Vec<Vec<u8>>| -> Result<(), String> {
        let mut events = Vec::new();
        for bytes in packets {
            if restored {
                client.received_packet(&bytes, millis as f64 / 1000.0)?;
            }
            decoder.observe(WireDir::S2C, &bytes, peer, millis, &mut stats, &mut events);
        }
        if restored {
            for (_, ack) in client.flush_net(millis as f64 / 1000.0) {
                let result = session.conn.received_packet_without_ack(&ack, millis as f64 / 1000.0)?;
                for id in result.acked_packets {
                    session.package_map.on_packet_acked(id);
                }
                for id in result.naked_packets {
                    session.package_map.on_packet_naked(id);
                }
            }
        }
        for event in events {
            if event.kind != "datagram" {
                println!("event {}", event.to_json_line());
            }
        }
        println!("end {millis}");
        Ok(())
    };
    let mut flush = |server: &mut BootedServer, millis: u64| -> Result<(), String> {
        let session = server
            .network
            .as_mut()
            .unwrap()
            .udp
            .net
            .clients
            .get_mut(&PLAYER)
            .unwrap();
        let packets = session.conn.flush_net(millis as f64 / 1000.0);
        receive(session, millis, packets.into_iter().map(|(_, bytes)| bytes).collect())
    };
    flush(&mut server, 0)?;
    if inventory {
        let input = io::read_to_string(io::stdin()).map_err(|e| e.to_string())?;
        let mut rows = input.lines();
        if rows.next() == Some("ServerReceivedPlayerControllerAck") {
            return world::replay(&mut server, rows, receive);
        }
        let (requests, actions) = input.split_once("\nweapons\n").unwrap_or((&input, ""));
        let mut previous = inventory::replay(&mut server, requests.lines(), &mut flush)?;
        let mut cycle = std::time::Instant::now();
        // The joined survivor keeps the same pawn, inventory and connection.
        // No class path, weapon template or replacement stack enters this path.
        for row in actions.lines() {
            if row == "cycle" {
                flush_switch(&mut server, u64::MAX, &mut previous, &mut flush)?;
                // Without world relevancy ticks this adapter only allocates
                // channels. Never compare a wrapped channel as a fresh actor.
                let session = &server.network.as_ref().unwrap().udp.net.clients[&PLAYER];
                if session.channel_to_actor.contains_key(&ark_server_net::packet::MAX_CHANNELS) {
                    return Err("replay exhausted ASE actor channels".into());
                }
                println!("cycle {}", cycle.elapsed().as_nanos());
                cycle = std::time::Instant::now();
                continue;
            }
            let fields: Vec<_> = row.split_ascii_whitespace().collect();
            let [ms, action @ ..] = fields.as_slice() else {
                return Err("bad restored action".into());
            };
            let ms: u64 = ms.parse().map_err(|_| "bad timestamp")?;
            flush_switch(&mut server, ms, &mut previous, &mut flush)?;
            advance_connection(&mut server, ms, &mut previous)?;
            let request = match action {
                ["trigger", name @ ("ServerStartFire" | "ServerStopFire" | "ServerStartReload")] => {
                    WeaponAction::Trigger(name)
                }
                ["projectile", x, y, z, dx, dy, dz] => {
                    let number = |s: &str| s.parse::<f32>().ok().filter(|n| n.is_finite()).ok_or("invalid aim");
                    WeaponAction::Shot(Vec3::new(number(x)?, number(y)?, number(z)?),
                        Vec3::new(number(dx)?, number(dy)?, number(dz)?))
                }
                ["holster"] => WeaponAction::Holster,
                ["view", flag] => WeaponAction::View(flag.parse().map_err(|_| "bad viewing flag")?),
                ["release", "ServerStopFire"] => WeaponAction::Release("ServerStopFire"),
                ["release", "ServerStopSecondaryAction"] => WeaponAction::Release("ServerStopSecondaryAction"),
                [lo, hi] => WeaponAction::Use(lo.parse().map_err(|_| "bad id")?, hi.parse().map_err(|_| "bad id")?),
                _ => return Err("invalid weapon action".into()),
            };
            weapon_action(&mut server, ms, request)?;
            flush(&mut server, ms)?;
        }
        // The recording supplies input timestamps only. Run the actual combat
        // timer at its own deadline, without using the recorded reload response.
        if let Some(deadline) = server.network.as_ref().unwrap().live.combat.players
            .get(&u64::from(PLAYER)).and_then(|s| s.weapon.reload_ready_at)
        {
            let ms = (deadline * 1000.0).ceil() as u64;
            advance_connection(&mut server, ms, &mut previous)?;
            let now = ms as f64 / 1000.0;
            server.debug_step_combat_and_taming(0.0, now, false);
            let net = server.network.as_mut().unwrap();
            ark_server::live_world_sync::emit_queued_client_events(net, PLAYER, now);
            let guid = net.player_weapon_guids[&PLAYER];
            net.udp.net.replicate_actor_for_client(PLAYER, guid, now)?;
            println!("reload {ms}");
            flush(&mut server, ms)?;
        }
        flush_switch(&mut server, u64::MAX, &mut previous, &mut flush)?;
        if checkpoint {
            server.debug_disconnect_and_save(PLAYER)?;
        }
        return Ok(());
    }
    let mut seeded = std::collections::HashSet::new();
    let mut previous = 0;
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let mut fields: Vec<_> = line.split_ascii_whitespace().collect();
        if let ["spawn", values @ ..] = fields.as_slice() {
            movement::spawn(&mut server, values)?;
            continue;
        }
        if let [
            time,
            "ServerMove" | "ServerMoveDual" | "ServerMoveOld" | "ServerSetRunning" | "ServerMoveOnlyRotation",
            ..,
        ] = fields.as_slice()
        {
            let time: u64 = time.parse().map_err(|_| "bad timestamp")?;
            if movement::process(&mut server, &mut fields, time, &mut previous)? {
                flush(&mut server, time)?;
            } else {
                println!("end {time}");
            }
            continue;
        }
        let [time, rpc, lo, hi, path] = fields.as_slice() else {
            return Err("bad replay row".into());
        };
        if *rpc != "ServerRequestInventoryUseItem" {
            return Err("unsupported input".into());
        }
        let time: u64 = time.parse().map_err(|_| "bad timestamp")?;
        let lo: u32 = lo.parse().map_err(|_| "bad id")?;
        let hi: u32 = hi.parse().map_err(|_| "bad id")?;
        let id = combine_item_id(lo, hi);
        flush_switch(&mut server, time, &mut previous, &mut flush)?;
        advance_connection(&mut server, time, &mut previous)?;
        let net = server.network.as_mut().unwrap();
        let (_, class) = path.rsplit_once('.').ok_or("missing item path")?;
        net.resolve_blueprint_class_guid(path).ok_or("invalid item path")?;
        net.resolve_weapon_template(class)
            .ok_or_else(|| format!("unresolved weapon {class}"))?;
        // Never put a lost stack back just because another request mentions it.
        if seeded.insert(id) {
            let item = server.gameplay.make_item(id, class, 1);
            let inventory = &mut server.gameplay.players.get_mut(&PLAYER).unwrap().inventory;
            if inventory.items.iter().any(|i| i.id == id) {
                return Err("replay identity collides with initial inventory".into());
            }
            inventory.items.push(item);
        }
        weapon_action(&mut server, time, WeaponAction::Use(lo, hi))?;
        flush(&mut server, time)?;
    }
    flush_switch(&mut server, u64::MAX, &mut previous, &mut flush)?;
    Ok(())
}

fn advance_connection(server: &mut BootedServer, ms: u64, previous: &mut u64) -> Result<(), String> {
    let elapsed = ms.checked_sub(*previous).ok_or("replay clock went backwards")?;
    if elapsed > 0 {
        let net = server.network.as_mut().ok_or("missing replay network")?;
        let session = net.udp.net.clients.get_mut(&PLAYER).ok_or("missing replay connection")?;
        session.conn.tick_bandwidth(elapsed as f64 / 1000.0);
    }
    *previous = ms;
    Ok(())
}

// Run the same timer as a normal server frame, without sleeping or taking
// the reference server's response times as input.
fn flush_switch(
    server: &mut BootedServer,
    through: u64,
    previous: &mut u64,
    flush: &mut impl FnMut(&mut BootedServer, u64) -> Result<(), String>,
) -> Result<(), String> {
    let Some(deadline) = server.debug_weapon_switch_deadline(PLAYER) else { return Ok(()) };
    let ms = (deadline * 1000.0).ceil() as u64;
    if ms > through {
        return Ok(());
    }
    advance_connection(server, ms, previous)?;
    server.debug_drain_rpcs(ms as f64 / 1000.0)?;
    if server.debug_weapon_switch_deadline(PLAYER).is_some() {
        return Err("weapon switch timer did not complete".into());
    }
    println!("timer {ms}");
    flush(server, ms)
}

enum WeaponAction<'a> {
    Use(u32, u32),
    Holster,
    View(bool),
    Release(&'static str),
    Trigger(&'a str),
    Shot(Vec3, Vec3),
}

fn weapon_action(server: &mut BootedServer, time: u64, request: WeaponAction<'_>) -> Result<(), String> {
    if matches!(request, WeaponAction::Release(_)) && server.debug_weapon_switch_deadline(PLAYER).is_none() {
        return Err("release outside outgoing weapon lifetime".into());
    }
    let net = server.network.as_mut().unwrap();
    let player = net.player_guids[&PLAYER];
    let projectile = matches!(request, WeaponAction::Trigger(_) | WeaponAction::Shot(..));
    let (class, actor, name, args) = match request {
        WeaponAction::Trigger(_) | WeaponAction::Shot(..) => {
            let weapon = *net.player_weapon_guids.get(&PLAYER).ok_or("missing equipped weapon")?;
            let class = net.udp.net.actors.get(&weapon).ok_or("missing weapon actor")?.class_name.as_str();
            match request {
                WeaponAction::Trigger(name) => (class, weapon, name, vec![]),
                WeaponAction::Shot(origin, dir) => (class, weapon, "ServerFireProjectile",
                    vec![PropValue::Vector(origin), PropValue::Vector(dir)]),
                _ => unreachable!(),
            }
        }
        WeaponAction::Use(lo, hi) => (
            "ShooterPlayerController",
            player.player_controller,
            "ServerRequestInventoryUseItem",
            vec![
                PropValue::Object(player.inventory_component),
                PropValue::Struct(vec![PropValue::UInt32(lo), PropValue::UInt32(hi)]),
            ],
        ),
        WeaponAction::Holster => ("ShooterCharacter", player.character, "ServerGiveDefaultWeapon", vec![]),
        WeaponAction::Release(name) => (
            "ShooterWeapon",
            *net.player_weapon_guids.get(&PLAYER).ok_or("missing outgoing weapon")?,
            name,
            vec![],
        ),
        WeaponAction::View(flag) => (
            "ShooterCharacter",
            player.character,
            "ServerSetViewingInventory",
            vec![PropValue::Bool(flag)],
        ),
    };
    let cache = net.udp.net.net_caches.get(class).ok_or("missing weapon action class")?;
    let index = cache.index_of(name).ok_or_else(|| format!("unregistered {name}"))?;
    let definition = cache.get_by_index(index).ok_or("missing weapon action definition")?;
    let handled = net.udp.net.rpc_router.dispatch(
        class,
        &RpcContext {
            connection_id: PLAYER,
            actor_guid: actor,
            target_guid: NetworkGuid::INVALID,
        },
        &DecodedRpc {
            function_name: name.into(),
            field_net_index: index,
            reliable: definition.is_reliable(),
            direction: RpcDirection::Server,
            args,
        },
    )?;
    if !handled {
        return Err(format!("unrouted {name}"));
    }
    let now = time as f64 / 1000.0;
    server.debug_drain_rpcs(now)?;
    if projectile {
        server.network.as_mut().unwrap().udp.net.replicate_actor_for_client(PLAYER, actor, now)?;
    }
    if matches!(request, WeaponAction::View(_)) {
        // The normal tick sends the changed pawn property. This replay
        // advances packet time only and has no world replication loop.
        server
            .network
            .as_mut()
            .unwrap()
            .udp
            .net
            .replicate_actor_for_client(PLAYER, player.character, now)?;
    }
    Ok(())
}
